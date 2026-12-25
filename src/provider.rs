//! How each provider's own command-line program is started for a task. The flags were read from
//! each program's `--help` on 2026-12-19 (claude, codex, grok, agy). The mapping of the board's
//! permission words onto each provider, and which sign-in variables are cleared for a task with an
//! account, follow `src/board.ts`, `src/codex.ts` and `src/acp.ts`
//! (r-spring/entomatical `development/entomatica` at 1a7e7f0, GNU GPL version 3 by its LICENSE
//! file). The code is new.
//! Changed: plans direct CLI invocations without hidden processes, writes per-session Claude
//! `--settings` (including `ENTOMATICA_BYPASS_GUARD` and sub-agent hooks via
//! `subagent_hooks::write_scoped_settings`), supports optional WSL Codex launches, escapes Codex
//! `-c` TOML strings, and falls back to on-request and read-only on unknown `codex_limits`
//! permission words. Also says who reviews a Codex approval, names each provider's permissions as
//! that provider does, and lets a Claude session in a terminal be put in Bypass permissions later.
use crate::board::{Board, Task};
use crate::session::plain;
use crate::{home, models, program};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};

pub const PROVIDERS: [&str; 4] = ["claude", "codex", "grok", "antigravity"];
/// How much a session may do without asking. Empty leaves the provider's own setting alone.
pub const PERMISSIONS: [&str; 5] = ["ask", "edits", "auto", "bypass", "plan"];
/// Claude Code's option that makes Bypass permissions a mode the user may switch to. It turns
/// nothing on. Its panel passes it while the editor's own setting allows the mode.
pub(crate) const ALLOWS_BYPASS: &str = "--allow-dangerously-skip-permissions";

pub struct Plan {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub unset: Vec<String>,
    /// The name the provider will know this conversation by, when the command has to choose it
    /// because the provider's program does not report one.
    pub session: Option<String>,
}

/// How the session is being shown, which decides how the first prompt reaches the program.
#[derive(Clone, Copy, PartialEq)]
pub enum Shown {
    /// In the user's own terminal: the prompt has to travel on the command line.
    Terminal,
    /// In a terminal the command holds: the prompt can be typed in once the program is ready.
    Held,
}

/// This command's own program, for a hook to call back into.
pub fn engine() -> Result<PathBuf> {
    let me = env::current_exe()?;
    if me.file_stem() == Some(OsStr::new("entomatica")) {
        return Ok(me);
    }
    let beside = me.with_file_name(if cfg!(windows) {
        "entomatica.exe"
    } else {
        "entomatica"
    });
    ensure!(
        beside.is_file(),
        "entomatica was not found beside {}",
        me.display()
    );
    Ok(beside)
}

fn forward(path: &Path) -> String {
    plain(path).to_string_lossy().replace('\\', "/")
}

fn uuid() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("No random numbers available: {e}"))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

fn locate(name: &str, known: &[PathBuf]) -> Result<PathBuf> {
    if let Ok(found) = program::find(OsStr::new(name)) {
        return Ok(found);
    }
    known
        .iter()
        .find(|p| p.is_file())
        .cloned()
        .with_context(|| format!("{name} was not found on PATH. Install it, or start the task with  -- PROGRAM"))
}

/// Where a provider's own program is: by its name on the PATH, then in the provider's usual
/// install folder.
pub fn located(provider: &str) -> Result<PathBuf> {
    let user = home::user()?;
    match provider {
        "claude" => locate("claude", &[user.join(".local").join("bin").join(exe("claude"))]),
        "codex" => locate("codex", &[]),
        "grok" => locate("grok", &[user.join(".grok").join("bin").join(exe("grok"))]),
        "antigravity" => {
            let mut known = vec![user.join(".gemini").join("bin").join(exe("agy"))];
            if let Some(local) = env::var_os("LOCALAPPDATA") {
                known.push(PathBuf::from(local).join("agy").join("bin").join(exe("agy")));
            }
            locate("agy", &known)
        }
        other => bail!("Unknown provider {other}"),
    }
}

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    }
}

// The words a hook's command line may carry on a shell that is not ours to choose.
fn shell_quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

/// The settings file that makes a Claude session report to the board. It is passed for this one
/// session with `--settings`. Nothing is written into the provider's own folders.
pub fn claude_settings(db: &Board, task: &Task, panel: bool) -> Result<PathBuf> {
    Ok(claude_settings_with_model(db, task, panel)?.0)
}

/// Same as [`claude_settings`] for a Claude panel session, also returning the resolved model id
/// so `entomatica-claude` can pass `--model` on the command line without resolving twice.
pub(crate) fn claude_panel_settings(db: &Board, task: &Task) -> Result<(PathBuf, Option<String>)> {
    claude_settings_with_model(db, task, true)
}

fn claude_settings_with_model(db: &Board, task: &Task, panel: bool) -> Result<(PathBuf, Option<String>)> {
    let engine = engine()?;
    let project = forward(&db.project);
    // Windows gets the program and its arguments as a list, so no shell reads the paths. Elsewhere
    // the hook is one line for sh.
    let asks = |words: &[&str]| {
        let mut all = vec!["--project".to_owned(), project.clone()];
        all.extend(words.iter().map(|word| (*word).to_owned()));
        if cfg!(windows) {
            json!({ "type": "command", "command": forward(&engine), "args": all })
        } else {
            let mut line = shell_quoted(&engine.to_string_lossy());
            for word in &all {
                line.push(' ');
                line.push_str(&shell_quoted(word));
            }
            json!({ "type": "command", "command": line })
        }
    };
    let (id, attempt) = (task.id.to_string(), task.attempt.to_string());
    let hook = asks(&["hook", "claude", "--task", &id, "--attempt", &attempt]);
    let each = json!([{ "hooks": [hook] }]);
    let all = json!([{ "matcher": "*", "hooks": [hook] }]);
    let mut settings = json!({
        "env": {
            "ENTOMATICA_TASK": task.id.to_string(),
            "ENTOMATICA_ATTEMPT": task.attempt.to_string(),
            "ENTOMATICA_PROJECT": project,
        },
        "hooks": {
            "SessionStart": each,
            "UserPromptSubmit": each,
            "PreToolUse": [{ "matcher": "AskUserQuestion|ExitPlanMode", "hooks": [hook] }],
            "PostToolUse": all,
            "PostToolUseFailure": all,
            "PermissionRequest": all,
            "Notification": [{
                "matcher": "permission_prompt|elicitation_dialog|elicitation_url_dialog",
                "hooks": [hook]
            }],
            "Stop": each,
            "StopFailure": each,
            "SubagentStart": each,
            "SubagentStop": each,
        },
    });
    // A session in a task's own worktree is asked about each shell command before it runs: the
    // project's own folder moves forward only by a fast-forward. A guarded Bypass task (F185) also
    // gets the fence hook (with --no-worktree when it runs in the main folder).
    let guard = crate::fence::guard_for(
        &task.permission,
        db.pref(crate::fence::GUARD_PREF)?.as_deref(),
    );
    if guard {
        // Exported here so panel tasks (which load only claude_settings via __plan) enforce the
        // Safe Bypass guardrail too.
        settings["env"][crate::fence::GUARD_ENV] = json!("1");
    }
    if task.isolated || guard {
        if let Some(before) = settings["hooks"]["PreToolUse"].as_array_mut() {
            let mut cmd_args = vec!["fence", "--task", &id];
            if !task.isolated {
                cmd_args.push("--no-worktree");
            }
            before.push(json!({ "matcher": "Bash|PowerShell", "hooks": [asks(&cmd_args)] }));
        }
    }
    // F96: a project that keeps its own sub-agent roles has each sub-agent briefed at its start
    // and its reply checked at its end, beside the board's own report of both.
    if crate::hooks::subagent_roles(&db.project)? {
        for (event, kind) in [("SubagentStart", "subagent-brief"), ("SubagentStop", "receipt-gate")] {
            if let Some(list) = settings["hooks"][event].as_array_mut() {
                list.push(json!({ "hooks": [asks(&["hook", kind])] }));
            }
        }
    }
    // Ultracode has no flag of its own: `--effort ultracode` would set the effort as well. In the
    // file it leaves the effort as it is, in a terminal and in the panel alike (Claude Code 2.1.284
    // and later). A task told neither leaves it to the user's own settings. The original app does
    // the same (`writeHooks` in src/board.ts, r-spring/entomatical at 4ebfa50b, GNU GPL v3), where
    // it can only be turned on.
    if !task.ultracode.is_empty() {
        settings["ultracode"] = json!(task.ultracode == "on");
    }
    // The editor's panel passes its own flags, so there the model and effort travel in the file
    // (and `entomatica-claude` also forwards `--model` and `--effort` on the command line).
    let mut resolved_model = None;
    if panel {
        if !task.model.is_empty() {
            let allow_unlisted = db.fact(task.id, "allow_unlisted")?.as_deref() == Some("1");
            let model = models::started_checked(db, task, allow_unlisted)?.0;
            settings["model"] = json!(&model);
            if !model.is_empty() {
                resolved_model = Some(model);
            }
        }
        if !task.effort.is_empty() {
            settings["effortLevel"] = json!(task.effort);
        }
    }
    let file = db.state_dir().join("sessions").join(format!("task-{}.claude.json", task.id));
    crate::subagent_hooks::write_scoped_settings(&file, &home::user()?, &settings)?;
    // The ordinary drive path: a program given a \\?\ path may not take it for a file.
    Ok((plain(&file), resolved_model))
}

/// The board preference that runs a Codex task's program inside WSL on Windows (F61): `true`
/// (or `on`, `yes`, `1`) for WSL's default distribution, or a distribution's name. Absent,
/// empty, `false`, `off`, `no` or `0` leaves Codex on Windows, started exactly as before.
pub const CODEX_WSL_PREF: &str = "ui.codex.wsl";

/// What the preference says: None for Codex on Windows, Some(None) for WSL's default
/// distribution, Some(Some(name)) for a named one. Elsewhere than Windows it is never WSL.
pub(crate) fn codex_wsl(pref: Option<&str>) -> Option<Option<String>> {
    if !cfg!(windows) {
        return None;
    }
    let value = pref?.trim();
    match value.to_ascii_lowercase().as_str() {
        "" | "false" | "off" | "no" | "0" => None,
        "true" | "on" | "yes" | "1" => Some(None),
        _ => Some(Some(value.to_owned())),
    }
}

// Codex's arguments, run by WSL's own program in the distribution named, or in the default one.
// The session starts in the task's folder, which WSL maps by itself, and is shown in the same
// terminal as any other: it is given no console of its own, which would hide it from the user.
fn in_wsl(distro: Option<&str>, args: &[String]) -> Result<crate::wsl::WslCommandSpec> {
    const ANY: &str = "default";
    let exe = program::find(OsStr::new("wsl")).ok();
    let mut spec = crate::wsl::wsl_codex_command(distro.unwrap_or(ANY), args, None, exe.as_deref())?;
    if distro.is_none() {
        // `-d default` names no distribution: WSL's default runs without one.
        spec.args.drain(..2);
    }
    Ok(spec)
}

pub fn claude_permission(word: &str) -> Result<Option<&'static str>> {
    Ok(Some(match word {
        "" => return Ok(None),
        "ask" => "manual",
        "edits" => "acceptEdits",
        "auto" => "auto",
        "bypass" => "bypassPermissions",
        "plan" => "plan",
        other => bail!("Unknown permission {other}. Use one of: {}", PERMISSIONS.join(", ")),
    }))
}

// Whether Shift+Tab in a Claude session in a terminal goes to Bypass permissions too. Claude Code
// lets nobody into that mode in a session that was started without it (its permission-modes page and
// 2.1.358, read 2026-12-25). The option is left out where it would do more than offer the mode:
// - this sign-in has not accepted Claude Code's warning about the mode, which would then stand in
//   front of every start. Starting one task in Bypass asks it, once;
// - the session starts in Plan, which lets edits and commands through in a terminal that allows it;
// - it runs as root, where Claude Code does not start with the option.
fn offers_bypass(task: &Task) -> bool {
    let Some(settings) = home::claude_dir(&task.account)
        .and_then(|dir| fs::read_to_string(dir.join("settings.json")).ok())
        .and_then(|text| serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')).ok())
    else {
        return false;
    };
    let mode = match task.permission.as_str() {
        "" => settings["permissions"]["defaultMode"].as_str().unwrap_or_default(),
        set => set,
    };
    settings["skipDangerousModePermissionPrompt"] == true && !matches!(mode, "plan" | "bypass") && !root()
}

#[cfg(unix)]
fn root() -> bool {
    // SAFETY: takes nothing, changes nothing and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

#[cfg(not(unix))]
fn root() -> bool {
    false
}

/// What a board permission word means to Codex, in a terminal and in its panel alike: the
/// approval policy, the sandbox, and who reviews an approval. The reviewer is always said, since
/// Codex may otherwise start on its automatic one. None leaves Codex's own settings alone.
pub fn codex_limits(word: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match word {
        "" => None,
        "edits" => Some(("on-request", "workspace-write", "user")),
        "auto" => Some(("on-request", "workspace-write", "auto_review")),
        "bypass" => Some(("never", "danger-full-access", "user")),
        _ => Some(("on-request", "read-only", "user")),
    }
}

/// The permissions a provider offers, in its own names: the board's word, the name, and what it
/// does. There is one for each different thing a session can be started with, so Codex has no
/// Plan (it would start as Read only does), and Antigravity no word for its standard mode, which
/// is what it starts in when told nothing. Read on 2026-12-24 from Claude Code 2.1.358 and its
/// panel's mode menu, Codex 0.177.4 and its panel's permissions menu, Grok 1.0.116 and its user
/// guide, and `agy` 1.6.4.
pub fn permissions(provider: &str) -> &'static [(&'static str, &'static str, &'static str)] {
    match provider {
        "claude" => &[
            ("ask", "Manual", "Asks before edits and most commands"),
            ("edits", "Accept edits", "Edits and deletes project files without asking"),
            ("plan", "Plan", "Explores and presents a plan before editing"),
            ("auto", "Auto", "Runs what it judges lower-risk, blocks the rest, rarely asks"),
            ("bypass", "Bypass permissions", "Runs even dangerous commands without asking"),
        ],
        "codex" => &[
            ("ask", "Read only", "Reads files, and asks before it changes anything"),
            ("edits", "Ask for approval", "Works in its folder, and asks to edit external files and use the internet"),
            ("auto", "Approve for me", "Works in its folder. Codex reviews approvals itself, and only asks for actions detected as potentially unsafe"),
            ("bypass", "Full access", "Unrestricted access to the internet and any file on your computer"),
        ],
        "grok" => &[
            ("ask", "Ask", "Asks before each edit and command. Reading runs without asking"),
            ("edits", "Accept edits", "Edits files without asking, and asks before commands"),
            ("plan", "Plan", "Plans first, and edits only its plan file"),
            ("auto", "Auto-review", "Runs work its safety check allows. Other calls are blocked or brought to you"),
            ("bypass", "Always-approve", "Runs tool calls without asking"),
        ],
        "antigravity" => &[
            ("edits", "Accept edits", "Approves file edits, and asks before commands"),
            ("plan", "Plan", "Researches and plans without making changes"),
            ("auto", "Auto", "Approves edits and safe commands, and asks before irreversible actions"),
            ("bypass", "Skip permissions", "Approves every tool request without asking"),
        ],
        _ => &[],
    }
}

/// Whether a provider's own panel starts on the task's permission. Antigravity's and Grok's use
/// the mode picked in the panel.
pub fn panel_takes_permission(provider: &str) -> bool {
    matches!(provider, "claude" | "codex")
}

/// Whether a session can run with Ultracode on a model that takes these efforts. Only Claude Code
/// has it, and only on a model that takes `xhigh` (its documentation says so, and 2.1.358 asked
/// about each model it lists agreed, 2026-12-25). On any other it is told and does nothing.
pub fn takes_ultracode(provider: &str, efforts: &[String]) -> bool {
    provider == "claude" && efforts.iter().any(|effort| effort == "xhigh")
}

// Escape a value for inclusion inside a TOML basic string ("...").
fn toml_escaped(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\u{08}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\u{0c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// The folder variable that points a provider's program at one sign-in, and the variables that
/// would let a key from the environment answer in place of that sign-in.
pub(crate) fn sign_in(provider: &str) -> (&'static str, &'static [&'static str]) {
    match provider {
        "claude" => (
            "CLAUDE_CONFIG_DIR",
            &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"],
        ),
        "codex" => ("CODEX_HOME", &["OPENAI_API_KEY", "CODEX_API_KEY"]),
        "grok" => ("GROK_HOME", &["XAI_API_KEY", "GROK_DEPLOYMENT_KEY"]),
        _ => ("", &[]),
    }
}

/// What to set and what to take away so that a provider's program answers as one named sign-in.
/// With no name the provider's own sign-in answers, and nothing is changed.
pub fn sign_in_env(provider: &str, account: &str) -> Result<(Vec<(String, String)>, Vec<String>)> {
    let (mut set, mut unset) = (Vec::new(), Vec::new());
    if account.is_empty() {
        return Ok((set, unset));
    }
    let (variable, keys) = sign_in(provider);
    ensure!(
        !variable.is_empty(),
        "{provider} has one sign-in for the whole computer, so it takes no account"
    );
    let account = home::account(account, provider)?;
    if account.dir.is_empty() {
        unset.push(variable.to_owned());
    } else {
        set.push((variable.to_owned(), account.dir));
    }
    // A named sign-in answers for itself, never a key that happens to be set.
    unset.extend(keys.iter().map(|k| (*k).to_owned()));
    Ok((set, unset))
}

/// Point a program that is about to be started at one sign-in, and take away what would make it
/// a task's session. It is run for the user, whatever session it was asked from.
pub(crate) fn as_sign_in(command: &mut std::process::Command, provider: &str, account: &str) -> Result<()> {
    let (set, unset) = sign_in_env(provider, account)?;
    for name in unset {
        command.env_remove(name);
    }
    for (name, value) in set {
        command.env(name, value);
    }
    for name in ["ENTOMATICA_TASK", "ENTOMATICA_ATTEMPT", "ENTOMATICA_PROJECT", "CLAUDECODE"] {
        command.env_remove(name);
    }
    Ok(())
}

/// What a provider's own program is told to sign in or to sign out, read from each program's
/// `--help` on 2026-12-20 (claude, codex, grok, agy). Claude is given the address a sign-in's
/// folder is named for, when it is named for one, so that its sign-in page starts with it.
pub fn signing(provider: &str, out: bool, folder: &str) -> Vec<String> {
    let mut words: Vec<String> = match (provider, out) {
        ("claude", false) => vec!["auth", "login"],
        ("claude", true) => vec!["auth", "logout"],
        (_, false) => vec!["login"],
        (_, true) => vec!["logout"],
    }
    .into_iter()
    .map(str::to_owned)
    .collect();
    let named_for = Path::new(folder).file_name().and_then(OsStr::to_str).unwrap_or_default();
    if provider == "claude" && !out && named_for.contains('@') {
        words.extend(["--email".to_owned(), named_for.to_owned()]);
    }
    words
}

/// What every session the command starts is told about itself, whatever program it runs, so that
/// the program and the hooks it runs can find the board and name their task.
pub fn identity(db: &Board, task: u32, attempt: u32) -> Vec<(String, String)> {
    vec![
        ("ENTOMATICA_TASK".to_owned(), task.to_string()),
        ("ENTOMATICA_ATTEMPT".to_owned(), attempt.to_string()),
        ("ENTOMATICA_PROJECT".to_owned(), forward(&db.project)),
    ]
}

/// The environment for a task that runs its own provider: who it is, and which sign-in it uses.
pub fn environment(db: &Board, task: &Task) -> Result<(Vec<(String, String)>, Vec<String>)> {
    let mut set = identity(db, task.id, task.attempt);
    ensure!(
        task.account.is_empty() || !sign_in(&task.provider).0.is_empty(),
        "{} has one sign-in for the whole computer. Clear this task's account",
        task.provider
    );
    // A task with an account runs on that account, never on a key that happens to be set.
    let (signed, unset) = sign_in_env(&task.provider, &task.account)?;
    set.extend(signed);
    Ok((set, unset))
}

/// Leading slash commands for an Antigravity first prompt (`/goal`, `/swarm`, or `/goal /swarm `),
/// omitting any command already at the start of `prompt`.
pub fn agy_mode_prefix_for(goal: bool, swarm: bool, prompt: &str) -> String {
    let mut leading: Vec<String> = Vec::new();
    let mut rest = prompt.trim_start();
    while rest.starts_with('/') {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        leading.push(rest[..end].to_ascii_lowercase());
        rest = rest[end..].trim_start();
    }
    let mut parts = Vec::new();
    if goal && !leading.iter().any(|c| c == "/goal") {
        parts.push("/goal");
    }
    if swarm && !leading.iter().any(|c| c == "/swarm") {
        parts.push("/swarm");
    }
    if parts.is_empty() {
        String::new()
    } else {
        format!("{} ", parts.join(" "))
    }
}

/// What to run for this task. `task.attempt` must already be the attempt being started.
pub fn plan(db: &Board, task: &Task, shown: Shown) -> Result<Plan> {
    ensure!(
        !task.provider.is_empty(),
        "Task #{} has no provider. Set one with  entomatica edit {} --provider claude,  or name a program after --",
        task.id,
        task.id
    );
    ensure!(
        task.permission.is_empty() || PERMISSIONS.contains(&task.permission.as_str()),
        "Unknown permission {}. Use one of: {}",
        task.permission,
        PERMISSIONS.join(", ")
    );
    let (mut env, unset) = environment(db, task)?;
    // Only Claude registers the `PreToolUse` fence hook that reads `GUARD_ENV`. Non-Claude
    // providers do not currently enforce it.
    if task.provider == "claude"
        && crate::fence::guard_for(
            &task.permission,
            db.pref(crate::fence::GUARD_PREF)?.as_deref(),
        )
    {
        env.push((crate::fence::GUARD_ENV.to_owned(), "1".to_owned()));
    }
    let prompt = task.prompt.trim();
    let resume = !task.session.is_empty();
    let mut args: Vec<String> = Vec::new();
    let mut session = None;
    // A first prompt on the command line must not be read as an option or a subcommand.
    let worded = |text: &str| -> String {
        if text.contains(char::is_whitespace) {
            text.to_owned()
        } else {
            format!("{text} ")
        }
    };
    let program = match task.provider.as_str() {
        "claude" => {
            // The conversation's name is learned from its own start report, so that a start which
            // never got that far is not resumed later. A new one is given the task's title only
            // when someone typed it. Otherwise Claude Code titles it, and the task follows.
            if resume {
                args.extend(["--resume".into(), task.session.clone()]);
            } else if task.named {
                args.extend(["--name".into(), task.title.clone()]);
            }
            args.extend([
                "--settings".into(),
                claude_settings(db, task, false)?.to_string_lossy().into_owned(),
            ]);
            if !task.model.is_empty() {
                args.extend(["--model".into(), task.model.clone()]);
            }
            if !task.effort.is_empty() {
                args.extend(["--effort".into(), task.effort.clone()]);
            }
            if let Some(mode) = claude_permission(&task.permission)? {
                args.extend(["--permission-mode".into(), mode.into()]);
            }
            if offers_bypass(task) {
                args.push(ALLOWS_BYPASS.into());
            }
            // A held Claude session has its prompt pasted in by its own start hook, so that no
            // prompt is cut short by a command line or read as an option.
            if !prompt.is_empty() && !resume && shown == Shown::Terminal {
                args.extend(["--".into(), worded(prompt)]);
            }
            located("claude")?
        }
        "codex" => {
            ensure!(
                !task.goal_mode,
                "Codex Goal mode requires Codex's panel (--place panel)"
            );
            // F61, F186: in WSL, when the board says so on Windows. Nothing below changes for
            // Codex on Windows itself.
            let wsl = codex_wsl(db.pref(CODEX_WSL_PREF)?.as_deref());
            let distro = wsl.as_ref().and_then(Option::as_deref);
            if resume {
                let recorded = db.fact(task.id, "transcript.path")?;
                crate::wsl::check_wsl_resumable(recorded.as_deref(), wsl.is_some())?;
                args.push("resume".into());
            }
            if !task.model.is_empty() {
                args.extend(["-m".into(), task.model.clone()]);
            }
            if !task.effort.is_empty() {
                args.extend([
                    "-c".into(),
                    format!("model_reasoning_effort=\"{}\"", toml_escaped(&task.effort)),
                ]);
            }
            if let Some((approval, sandbox, reviewer)) = codex_limits(&task.permission) {
                args.extend(["-a".into(), approval.into(), "-s".into(), sandbox.into()]);
                args.extend(["-c".into(), format!("approvals_reviewer=\"{reviewer}\"")]);
            }
            // One fixed line for every task, so that Codex asks the user to trust it once. The
            // task is named by the session's environment, not by the line. Codex in WSL calls
            // this command by the path WSL knows it by.
            let mut engine = forward(&engine()?);
            if wsl.is_some() {
                engine = crate::wsl::to_wsl(&engine, distro)?;
            }
            let cmd = if engine.contains(|c: char| {
                c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\' | '\'' | '$' | '`' | ';')
            }) {
                let quoted = engine.replace('\\', "\\\\").replace('"', "\\\"");
                format!("\"{quoted}\" hook codex")
            } else {
                format!("{engine} hook codex")
            };
            let line = toml_escaped(&cmd);
            for event in [
                "SessionStart",
                "UserPromptSubmit",
                "PostToolUse",
                "PermissionRequest",
                "Stop",
                "Interrupt",
            ] {
                args.extend([
                    "-c".into(),
                    format!("hooks.{event}=[{{matcher=\"*\",hooks=[{{type=\"command\",command=\"{line}\"}}]}}]"),
                ]);
            }
            if resume {
                args.extend(["-c".into(), "tui.resume_cwd=\"current\"".into(), task.session.clone()]);
            }
            if !prompt.is_empty() && !resume {
                if wsl.is_some() {
                    // An attached file is named by the path WSL knows it by.
                    let mapped = crate::wsl::translate_attachment_text(prompt, distro.unwrap_or_default());
                    args.extend(["--".into(), worded(&mapped)]);
                } else {
                    args.extend(["--".into(), worded(prompt)]);
                }
            }
            match &wsl {
                Some(distro) => {
                    let spec = in_wsl(distro.as_deref(), &args)?;
                    args = spec.args;
                    // The session's own variables cross into WSL; folders as WSL paths.
                    let present: std::collections::HashSet<String> = env.iter().map(|(name, _)| name.clone()).collect();
                    let crossing = crate::wsl::wsl_env(
                        env::var("WSLENV").ok().as_deref(),
                        &present,
                        &["ENTOMATICA_PROJECT", "CODEX_HOME"],
                        &["ENTOMATICA_TASK", "ENTOMATICA_ATTEMPT"],
                    );
                    env.push(("WSLENV".to_owned(), crossing));
                    spec.program
                }
                None => located("codex")?,
            }
        }
        "grok" => {
            if resume {
                args.extend(["--resume".into(), task.session.clone()]);
            } else {
                let id = uuid()?;
                args.extend(["--session-id".into(), id.clone()]);
                session = Some(id);
            }
            if !task.model.is_empty() {
                args.extend(["--model".into(), task.model.clone()]);
            }
            if !task.effort.is_empty() {
                args.extend(["--reasoning-effort".into(), task.effort.clone()]);
            }
            let mode = match task.permission.as_str() {
                "" => None,
                "ask" => Some("default"),
                "edits" => Some("acceptEdits"),
                "auto" => Some("auto"),
                "plan" => Some("plan"),
                _ => Some("bypassPermissions"),
            };
            if let Some(mode) = mode {
                args.extend(["--permission-mode".into(), mode.into()]);
            }
            if !prompt.is_empty() && !resume {
                args.extend(["--".into(), worded(prompt)]);
            }
            located("grok")?
        }
        "antigravity" => {
            if resume {
                args.push(format!("--conversation={}", task.session));
            }
            let is_orch = models::is_antigravity_orchestrator(&task.model);
            if !task.model.is_empty() {
                args.push(format!("--model={}", task.model));
            }
            if !task.effort.is_empty() && !is_orch {
                args.push(format!("--effort={}", task.effort));
            }
            if is_orch {
                if let Some(orch) = task.agy_orchestrator.as_ref() {
                    let kept = models::kept().unwrap_or_default();
                    if let Some(settings) = models::antigravity_orchestrator_settings(
                        &task.model,
                        orch,
                        kept.get("antigravity"),
                    )? {
                        args.push(format!("--settings={settings}"));
                    }
                }
            }
            match task.permission.as_str() {
                "" | "ask" => {}
                "edits" => args.push("--mode=accept-edits".into()),
                "auto" => args.push("--mode=auto".into()),
                "plan" => args.push("--mode=plan".into()),
                _ => args.push("--dangerously-skip-permissions".into()),
            }
            if !prompt.is_empty() && !resume {
                let prefix = agy_mode_prefix_for(task.goal_mode, task.swarm_mode, prompt);
                args.push(format!("--prompt-interactive={prefix}{prompt}"));
            }
            located("antigravity")?
        }
        other => bail!(
            "Unknown provider {other}. Use one of: {}, or name a program after --",
            PROVIDERS.join(", ")
        ),
    };
    // Windows refuses a command line longer than 32,767 characters.
    let length: usize = args.iter().map(|a| a.len() + 3).sum();
    ensure!(
        length < 30_000,
        "This prompt is too long for {}'s command line. Start the task with  --place held  so that it is typed in",
        task.provider
    );
    Ok(Plan {
        program,
        args,
        env,
        unset,
        session,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::board::Fields;

    #[test]
    fn agy_mode_prefix_supports_goal_swarm_and_both_without_duplicating() {
        assert_eq!(agy_mode_prefix_for(false, false, "Fix it"), "");
        assert_eq!(agy_mode_prefix_for(true, false, "Fix it"), "/goal ");
        assert_eq!(agy_mode_prefix_for(false, true, "Fix it"), "/swarm ");
        assert_eq!(agy_mode_prefix_for(true, true, "Fix it"), "/goal /swarm ");
        assert_eq!(agy_mode_prefix_for(true, true, "/goal Fix it"), "/swarm ");
        assert_eq!(agy_mode_prefix_for(true, true, "/swarm /goal Fix it"), "");
    }

    #[test]
    fn board_validates_codex_goal_antigravity_goal_and_swarm_and_orchestrator() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().canonicalize().unwrap();
        Board::init(&project, 4).unwrap();
        let mut db = Board::open(&project).unwrap();

        // Codex Goal requires Codex's panel.
        let err = db
            .add(
                Some("Bad codex goal"),
                true,
                false,
                &Fields {
                    provider: Some("codex".into()),
                    place: Some("terminal".into()),
                    goal_mode: Some(true),
                    ..Fields::default()
                },
            )
            .unwrap_err()
            .to_string();
        assert!(err.contains("--place panel"), "{err}");

        let codex_id = db
            .add(
                Some("Codex goal"),
                true,
                false,
                &Fields {
                    provider: Some("codex".into()),
                    place: Some("panel".into()),
                    goal_mode: Some(true),
                    ..Fields::default()
                },
            )
            .unwrap();
        let codex_task = db.task(codex_id).unwrap();
        assert!(codex_task.goal_mode);
        assert!(!codex_task.swarm_mode);

        // Antigravity supports Goal + Swarm simultaneously plus Orchestrator overrides,
        // and clears standalone effort on Orchestrator models.
        let agy_id = db
            .add(
                Some("Agy goal+swarm+orch"),
                true,
                false,
                &Fields {
                    provider: Some("antigravity".into()),
                    model: Some("gemini-pro-orchestrator-neon".into()),
                    effort: Some("high".into()),
                    place: Some("panel".into()),
                    goal_mode: Some(true),
                    swarm_mode: Some(true),
                    agy_orchestrator: Some(Some(json!({
                        "plannerEffort": "xhigh",
                        "executor": "gemini-helium",
                        "executorEffort": "medium"
                    }))),
                    ..Fields::default()
                },
            )
            .unwrap();
        let agy_task = db.task(agy_id).unwrap();
        assert!(agy_task.goal_mode);
        assert!(agy_task.swarm_mode);
        assert!(agy_task.effort.is_empty());
        assert_eq!(
            agy_task.agy_orchestrator,
            Some(json!({
                "plannerEffort": "xhigh",
                "executor": "gemini-helium",
                "executorEffort": "medium"
            }))
        );

        // Editing provider to claude clears goal, swarm, and orchestrator facts cleanly.
        db.edit(
            agy_id,
            None,
            &Fields {
                provider: Some("claude".into()),
                model: Some("opus".into()),
                ..Fields::default()
            },
        )
        .unwrap();
        let edited = db.task(agy_id).unwrap();
        assert!(!edited.goal_mode);
        assert!(!edited.swarm_mode);
        assert!(edited.agy_orchestrator.is_none());
    }
}
