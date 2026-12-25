//! How each provider's own CLI program is started for a task (flags read from `--help` on
//! 2026-12-19: claude, codex, grok, agy). Permission mappings and sign-in env clearing follow
//! `src/board.ts`, `src/codex.ts`, and `src/acp.ts` (r-spring/entomatical `development/entomatica`
//! at 1a7e7f0, GNU GPL version 3 by its LICENSE file). The code is new: direct CLI plans, scoped
//! Claude `--settings`, optional WSL Codex launches with POSIX single-quoted hook paths, escaped
//! Codex TOML `-c` values, and explicit bypass matching so unknown modes fail safe.

use crate::board::{Board, Task};
use crate::session::plain;
use crate::util::{hash, path, text};
use crate::{home, models, program};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{env, ffi::OsStr, fs, path::{Path, PathBuf}};

pub const PROVIDERS: [&str; 4] = ["claude", "codex", "grok", "antigravity"];
pub const PERMISSIONS: [&str; 5] = ["ask", "edits", "auto", "bypass", "plan"];
pub(crate) const ALLOWS_BYPASS: &str = "--allow-dangerously-skip-permissions";
pub const CODEX_WSL_PREF: &str = "ui.codex.wsl";

struct ProviderSpec {
    name: &'static str, bin: &'static str, home_rel: &'static [&'static str],
    env_dir: &'static str, env_keys: &'static [&'static str], panel_perm: bool,
    login: &'static [&'static str], logout: &'static [&'static str],
    perms: &'static [(&'static str, &'static str, &'static str)],
}

const SPECS: &[ProviderSpec] = &[
    ProviderSpec {
        name: "claude", bin: "claude", home_rel: &[".local", "bin"],
        env_dir: "CLAUDE_CONFIG_DIR", env_keys: &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"],
        panel_perm: true, login: &["auth", "login"], logout: &["auth", "logout"],
        perms: &[
            ("ask", "Manual", "Asks before edits and most commands"),
            ("edits", "Accept edits", "Edits and deletes project files without asking"),
            ("plan", "Plan", "Explores and presents a plan before editing"),
            ("auto", "Auto", "Runs what it judges lower-risk, blocks the rest, rarely asks"),
            ("bypass", "Bypass permissions", "Runs even dangerous commands without asking"),
        ],
    },
    ProviderSpec {
        name: "codex", bin: "codex", home_rel: &[],
        env_dir: "CODEX_HOME", env_keys: &["OPENAI_API_KEY", "CODEX_API_KEY"],
        panel_perm: true, login: &["login"], logout: &["logout"],
        perms: &[
            ("ask", "Read only", "Reads files, and asks before it changes anything"),
            ("edits", "Ask for approval", "Works in its folder, and asks to edit external files and use the internet"),
            ("auto", "Approve for me", "Works in its folder. Codex reviews approvals itself, and only asks for actions detected as potentially unsafe"),
            ("bypass", "Full access", "Unrestricted access to the internet and any file on your computer"),
        ],
    },
    ProviderSpec {
        name: "grok", bin: "grok", home_rel: &[".grok", "bin"],
        env_dir: "GROK_HOME", env_keys: &["XAI_API_KEY", "GROK_DEPLOYMENT_KEY"],
        panel_perm: false, login: &["login"], logout: &["logout"],
        perms: &[
            ("ask", "Ask", "Asks before each edit and command. Reading runs without asking"),
            ("edits", "Accept edits", "Edits files without asking, and asks before commands"),
            ("plan", "Plan", "Plans first, and edits only its plan file"),
            ("auto", "Auto-review", "Runs work its safety check allows. Other calls are blocked or brought to you"),
            ("bypass", "Always-approve", "Runs tool calls without asking"),
        ],
    },
    ProviderSpec {
        name: "antigravity", bin: "agy", home_rel: &[".gemini", "bin"],
        env_dir: "", env_keys: &[], panel_perm: false, login: &["login"], logout: &["logout"],
        perms: &[
            ("edits", "Accept edits", "Approves file edits, and asks before commands"),
            ("plan", "Plan", "Researches and plans without making changes"),
            ("auto", "Auto", "Approves edits and safe commands, and asks before irreversible actions"),
            ("bypass", "Skip permissions", "Approves every tool request without asking"),
        ],
    },
];

pub struct Plan { pub program: PathBuf, pub args: Vec<String>, pub env: Vec<(String, String)>, pub unset: Vec<String>, pub session: Option<String> }
#[derive(Clone, Copy, PartialEq)]
pub enum Shown { Terminal, Held }

fn spec(p: &str) -> Option<&'static ProviderSpec> { SPECS.iter().find(|s| s.name == p) }
fn forward(p: &Path) -> String { path::forward(&plain(p)) }
fn push_opt(args: &mut Vec<String>, flag: &str, val: &str) { if !val.is_empty() { args.extend([flag.to_owned(), val.to_owned()]); } }
fn push_eq(args: &mut Vec<String>, flag: &str, val: &str) { if !val.is_empty() { args.push(format!("{flag}={val}")); } }
pub fn permissions(p: &str) -> &'static [(&'static str, &'static str, &'static str)] { spec(p).map_or(&[], |s| s.perms) }
pub fn panel_takes_permission(p: &str) -> bool { spec(p).is_some_and(|s| s.panel_perm) }
pub(crate) fn sign_in(p: &str) -> (&'static str, &'static [&'static str]) { spec(p).map_or(("", &[]), |s| (s.env_dir, s.env_keys)) }
pub fn claude_settings(db: &Board, task: &Task, panel: bool) -> Result<PathBuf> { Ok(claude_settings_with_model(db, task, panel)?.0) }
pub(crate) fn claude_panel_settings(db: &Board, task: &Task) -> Result<(PathBuf, Option<String>)> { claude_settings_with_model(db, task, true) }

pub fn engine() -> Result<PathBuf> {
    let me = env::current_exe()?;
    if me.file_stem() == Some(OsStr::new("entomatica")) { return Ok(me); }
    let beside = me.with_file_name(if cfg!(windows) { "entomatica.exe" } else { "entomatica" });
    ensure!(beside.is_file(), "entomatica was not found beside {}", me.display());
    Ok(beside)
}

fn uuid() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("No random numbers available: {e}"))?;
    b[6] = (b[6] & 0x0f) | 0x40; b[8] = (b[8] & 0x3f) | 0x80;
    let h = hash::encode_lower_hex(&b);
    Ok(format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]))
}

pub fn located(provider: &str) -> Result<PathBuf> {
    let s = spec(provider).with_context(|| format!("Unknown provider {provider}"))?;
    if let Ok(found) = program::find(OsStr::new(s.bin)) { return Ok(found); }
    let exe = if cfg!(windows) { format!("{}.exe", s.bin) } else { s.bin.to_owned() };
    let mut known = Vec::new();
    if !s.home_rel.is_empty() { known.push(s.home_rel.iter().fold(home::user()?, |acc, seg| acc.join(seg)).join(&exe)); }
    if provider == "antigravity" {
        if let Some(local) = env::var_os("LOCALAPPDATA") { known.push(PathBuf::from(local).join("agy").join("bin").join(&exe)); }
    }
    known.into_iter().find(|p| p.is_file())
        .with_context(|| format!("{} was not found on PATH. Install it, or start the task with  -- PROGRAM", s.bin))
}

fn claude_settings_with_model(db: &Board, task: &Task, panel: bool) -> Result<(PathBuf, Option<String>)> {
    let (eng, project) = (engine()?, forward(&db.project));
    let asks = |words: &[&str]| {
        let mut all = vec!["--project".to_owned(), project.clone()];
        all.extend(words.iter().map(|&w| w.to_owned()));
        if cfg!(windows) {
            json!({ "type": "command", "command": forward(&eng), "args": all })
        } else {
            let line = std::iter::once(eng.to_string_lossy().into_owned()).chain(all)
                .map(|w| text::posix_single_quote(&w)).collect::<Vec<_>>().join(" ");
            json!({ "type": "command", "command": line })
        }
    };
    let (id, attempt) = (task.id.to_string(), task.attempt.to_string());
    let hook = asks(&["hook", "claude", "--task", &id, "--attempt", &attempt]);
    let (each, all) = (json!([{ "hooks": [hook] }]), json!([{ "matcher": "*", "hooks": [hook] }]));
    let mut settings = json!({
        "env": { "ENTOMATICA_TASK": &id, "ENTOMATICA_ATTEMPT": &attempt, "ENTOMATICA_PROJECT": &project },
        "hooks": {
            "SessionStart": each, "UserPromptSubmit": each,
            "PreToolUse": [{ "matcher": "AskUserQuestion|ExitPlanMode", "hooks": [hook] }],
            "PostToolUse": all, "PostToolUseFailure": all, "PermissionRequest": all,
            "Notification": [{ "matcher": "permission_prompt|elicitation_dialog|elicitation_url_dialog", "hooks": [hook] }],
            "Stop": each, "StopFailure": each, "SubagentStart": each, "SubagentStop": each,
        },
    });
    let guard = crate::fence::guard_for(&task.permission, db.pref(crate::fence::GUARD_PREF)?.as_deref());
    if guard { settings["env"][crate::fence::GUARD_ENV] = json!("1"); }
    if task.isolated || guard {
        if let Some(before) = settings["hooks"]["PreToolUse"].as_array_mut() {
            let mut cmd_args = vec!["fence", "--task", &id];
            if !task.isolated { cmd_args.push("--no-worktree"); }
            before.push(json!({ "matcher": "Bash|PowerShell", "hooks": [asks(&cmd_args)] }));
        }
    }
    if crate::hooks::subagent_roles(&db.project)? {
        for (ev, kind) in [("SubagentStart", "subagent-brief"), ("SubagentStop", "receipt-gate")] {
            if let Some(list) = settings["hooks"][ev].as_array_mut() { list.push(json!({ "hooks": [asks(&["hook", kind])] })); }
        }
    }
    let mut resolved_model = None;
    if panel {
        if !task.model.is_empty() {
            let allow = db.fact(task.id, "allow_unlisted")?.as_deref() == Some("1");
            let model = models::started_checked(db, task, allow)?.0;
            settings["model"] = json!(&model);
            if !model.is_empty() { resolved_model = Some(model); }
        }
        if !task.effort.is_empty() { settings["effortLevel"] = json!(task.effort); }
    }
    let file = db.state_dir().join("sessions").join(format!("task-{}.claude.json", task.id));
    crate::subagent_hooks::write_scoped_settings(&file, &home::user()?, &settings)?;
    Ok((plain(&file), resolved_model))
}

pub(crate) fn codex_wsl(pref: Option<&str>) -> Option<Option<String>> {
    let v = if cfg!(windows) { pref.map(str::trim).filter(|s| !s.is_empty())? } else { return None };
    match text::parse_bool_pref(v) { Some(false) => None, Some(true) => Some(None), None => Some(Some(v.to_owned())) }
}
fn in_wsl(distro: Option<&str>, args: &[String]) -> Result<crate::wsl::WslCommandSpec> {
    let mut spec = crate::wsl::wsl_codex_command(distro.unwrap_or("default"), args, None, program::find(OsStr::new("wsl")).ok().as_deref())?;
    if distro.is_none() { spec.args.drain(..2); }
    Ok(spec)
}
pub fn claude_permission(word: &str) -> Result<Option<&'static str>> {
    Ok(Some(match word {
        "" => return Ok(None), "ask" => "manual", "edits" => "acceptEdits", "auto" => "auto", "bypass" => "bypassPermissions", "plan" => "plan",
        other => bail!("Unknown permission {other}. Use one of: {}", PERMISSIONS.join(", ")),
    }))
}
fn offers_bypass(task: &Task) -> bool {
    let Some(s) = home::claude_dir(&task.account).and_then(|d| fs::read_to_string(d.join("settings.json")).ok())
        .and_then(|t| serde_json::from_str::<Value>(text::strip_bom(&t)).ok()) else { return false };
    let mode = if task.permission.is_empty() { s["permissions"]["defaultMode"].as_str().unwrap_or_default() } else { &task.permission };
    #[cfg(unix)] let is_root = unsafe { libc::geteuid() == 0 }; // SAFETY: read-only syscall.
    #[cfg(not(unix))] let is_root = false;
    s["skipDangerousModePermissionPrompt"] == true && !matches!(mode, "plan" | "bypass") && !is_root
}
pub fn codex_limits(word: &str) -> Option<(&'static str, &'static str, &'static str)> {
    match word {
        "" => None, "edits" => Some(("on-request", "workspace-write", "user")), "auto" => Some(("on-request", "workspace-write", "auto_review")),
        "bypass" => Some(("never", "danger-full-access", "user")), _ => Some(("on-request", "read-only", "user")),
    }
}

fn toml_escaped(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"), '"' => out.push_str("\\\""), '\u{08}' => out.push_str("\\b"),
            '\t' => out.push_str("\\t"), '\n' => out.push_str("\\n"), '\u{0c}' => out.push_str("\\f"),
            '\r' => out.push_str("\\r"), c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)), c => out.push(c),
        }
    }
    out
}

pub fn sign_in_env(provider: &str, account: &str) -> Result<(Vec<(String, String)>, Vec<String>)> {
    let (mut set, mut unset) = (Vec::new(), Vec::new());
    if account.is_empty() { return Ok((set, unset)); }
    let (var, keys) = sign_in(provider);
    ensure!(!var.is_empty(), "{provider} has one sign-in for the whole computer, so it takes no account");
    let acct = home::account(account, provider)?;
    if acct.dir.is_empty() { unset.push(var.to_owned()); } else { set.push((var.to_owned(), acct.dir)); }
    unset.extend(keys.iter().map(|&k| k.to_owned()));
    Ok((set, unset))
}

pub(crate) fn as_sign_in(cmd: &mut std::process::Command, provider: &str, account: &str) -> Result<()> {
    let (set, unset) = sign_in_env(provider, account)?;
    for k in unset { cmd.env_remove(k); }
    for (k, v) in set { cmd.env(k, v); }
    for k in ["ENTOMATICA_TASK", "ENTOMATICA_ATTEMPT", "ENTOMATICA_PROJECT", "CLAUDECODE"] { cmd.env_remove(k); }
    Ok(())
}

pub fn signing(provider: &str, out: bool, folder: &str) -> Vec<String> {
    let base: &[&str] = match (spec(provider), out) {
        (Some(s), false) => s.login, (Some(s), true) => s.logout, (None, false) => &["login"], (None, true) => &["logout"],
    };
    let mut words: Vec<String> = base.iter().map(|&w| w.to_owned()).collect();
    let named = Path::new(folder).file_name().and_then(OsStr::to_str).unwrap_or_default();
    if provider == "claude" && !out && named.contains('@') { words.extend(["--email".into(), named.to_owned()]); }
    words
}

pub fn identity(db: &Board, task: u32, attempt: u32) -> Vec<(String, String)> {
    vec![("ENTOMATICA_TASK".into(), task.to_string()), ("ENTOMATICA_ATTEMPT".into(), attempt.to_string()), ("ENTOMATICA_PROJECT".into(), forward(&db.project))]
}

pub fn environment(db: &Board, task: &Task) -> Result<(Vec<(String, String)>, Vec<String>)> {
    let mut set = identity(db, task.id, task.attempt);
    ensure!(task.account.is_empty() || !sign_in(&task.provider).0.is_empty(), "{} has one sign-in for the whole computer. Clear this task's account", task.provider);
    let (signed, unset) = sign_in_env(&task.provider, &task.account)?;
    set.extend(signed);
    Ok((set, unset))
}

pub fn plan(db: &Board, task: &Task, shown: Shown) -> Result<Plan> {
    ensure!(!task.provider.is_empty(), "Task #{} has no provider. Set one with  entomatica edit {} --provider claude,  or name a program after --", task.id, task.id);
    ensure!(task.permission.is_empty() || PERMISSIONS.contains(&task.permission.as_str()), "Unknown permission {}. Use one of: {}", task.permission, PERMISSIONS.join(", "));
    let (mut env, unset) = environment(db, task)?;
    if task.provider == "claude" && crate::fence::guard_for(&task.permission, db.pref(crate::fence::GUARD_PREF)?.as_deref()) {
        env.push((crate::fence::GUARD_ENV.to_owned(), "1".to_owned()));
    }
    let (prompt, resume) = (task.prompt.trim(), !task.session.is_empty());
    let (mut args, mut session): (Vec<String>, Option<String>) = (Vec::new(), None);
    let worded = |t: &str| if t.contains(char::is_whitespace) { t.to_owned() } else { format!("{t} ") };
    let program = match task.provider.as_str() {
        "claude" => {
            if resume { push_opt(&mut args, "--resume", &task.session); } else if task.named { push_opt(&mut args, "--name", &task.title); }
            args.extend(["--settings".into(), claude_settings(db, task, false)?.to_string_lossy().into_owned()]);
            push_opt(&mut args, "--model", &task.model);
            push_opt(&mut args, "--effort", &task.effort);
            if let Some(m) = claude_permission(&task.permission)? { push_opt(&mut args, "--permission-mode", m); }
            if offers_bypass(task) { args.push(ALLOWS_BYPASS.into()); }
            if !prompt.is_empty() && !resume && shown == Shown::Terminal { args.extend(["--".into(), worded(prompt)]); }
            located("claude")?
        }
        "codex" => {
            let wsl = codex_wsl(db.pref(CODEX_WSL_PREF)?.as_deref());
            let distro = wsl.as_ref().and_then(Option::as_deref);
            if resume { crate::wsl::check_wsl_resumable(db.fact(task.id, "transcript.path")?.as_deref(), wsl.is_some())?; args.push("resume".into()); }
            push_opt(&mut args, "-m", &task.model);
            if !task.effort.is_empty() { args.extend(["-c".into(), format!("model_reasoning_effort=\"{}\"", toml_escaped(&task.effort))]); }
            if let Some((a, s, r)) = codex_limits(&task.permission) {
                args.extend(["-a".into(), a.into(), "-s".into(), s.into(), "-c".into(), format!("approvals_reviewer=\"{r}\"")]);
            }
            let mut eng = forward(&engine()?);
            if wsl.is_some() { eng = crate::wsl::to_wsl(&eng, distro)?; }
            let cmd = if wsl.is_some() { format!("{} hook codex", text::posix_single_quote(&eng)) }
                else if eng.contains(|c: char| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\' | '\'' | '$' | '`' | ';')) { format!("\"{}\" hook codex", eng.replace('\\', "\\\\").replace('"', "\\\"")) }
                else { format!("{eng} hook codex") };
            let line = toml_escaped(&cmd);
            for ev in ["SessionStart", "UserPromptSubmit", "PostToolUse", "PermissionRequest", "Stop", "Interrupt"] {
                args.extend(["-c".into(), format!("hooks.{ev}=[{{matcher=\"*\",hooks=[{{type=\"command\",command=\"{line}\"}}]}}]")]);
            }
            if resume { args.extend(["-c".into(), "tui.resume_cwd=\"current\"".into(), task.session.clone()]); }
            if !prompt.is_empty() && !resume {
                let p = if wsl.is_some() { crate::wsl::translate_attachment_text(prompt, distro.unwrap_or_default()) } else { prompt.to_owned() };
                args.extend(["--".into(), worded(&p)]);
            }
            match &wsl {
                Some(d) => {
                    let s = in_wsl(d.as_deref(), &args)?;
                    args = s.args;
                    let present: std::collections::HashSet<String> = env.iter().map(|(k, _)| k.clone()).collect();
                    env.push(("WSLENV".into(), crate::wsl::wsl_env(env::var("WSLENV").ok().as_deref(), &present, &["ENTOMATICA_PROJECT", "CODEX_HOME"], &["ENTOMATICA_TASK", "ENTOMATICA_ATTEMPT"])));
                    s.program
                }
                None => located("codex")?,
            }
        }
        "grok" => {
            if resume { push_opt(&mut args, "--resume", &task.session); } else { let id = uuid()?; push_opt(&mut args, "--session-id", &id); session = Some(id); }
            push_opt(&mut args, "--model", &task.model);
            push_opt(&mut args, "--reasoning-effort", &task.effort);
            if let Some(m) = match task.permission.as_str() { "ask" => Some("default"), "edits" => Some("acceptEdits"), "auto" => Some("auto"), "plan" => Some("plan"), "bypass" => Some("bypassPermissions"), _ => None } {
                push_opt(&mut args, "--permission-mode", m);
            }
            if !prompt.is_empty() && !resume { args.extend(["--".into(), worded(prompt)]); }
            located("grok")?
        }
        "antigravity" => {
            if resume { push_eq(&mut args, "--conversation", &task.session); }
            push_eq(&mut args, "--model", &task.model);
            push_eq(&mut args, "--effort", &task.effort);
            if let Some(f) = match task.permission.as_str() { "edits" => Some("--mode=accept-edits"), "auto" => Some("--mode=auto"), "plan" => Some("--mode=plan"), "bypass" => Some("--dangerously-skip-permissions"), _ => None } {
                args.push(f.into());
            }
            if !prompt.is_empty() && !resume { push_eq(&mut args, "--prompt-interactive", prompt); }
            located("antigravity")?
        }
        other => bail!("Unknown provider {other}. Use one of: {}, or name a program after --", PROVIDERS.join(", ")),
    };
    let length: usize = args.iter().map(|a| a.len() + 3).sum();
    ensure!(length < 30_000, "This prompt is too long for {}'s command line. Start the task with  --place held  so that it is typed in", task.provider);
    Ok(Plan { program, args, env, unset, session })
}
