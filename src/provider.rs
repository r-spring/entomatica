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
pub const REMOTE_LOGIN_ENV: &str = "ENTOMATICA_REMOTE_LOGIN";

struct ProviderSpec {
    name: &'static str, bin: &'static str, home_rel: &'static [&'static str],
    env_dir: &'static str, env_keys: &'static [&'static str], panel_perm: bool,
    login: &'static [&'static str], login_remote: &'static [&'static str], logout: &'static [&'static str],
    perms: &'static [(&'static str, &'static str, &'static str)],
}

const SPECS: &[ProviderSpec] = &[
    ProviderSpec {
        name: "claude", bin: "claude", home_rel: &[".local", "bin"],
        env_dir: "CLAUDE_CONFIG_DIR", env_keys: &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "CLAUDE_CODE_OAUTH_TOKEN"],
        panel_perm: true, login: &["auth", "login"], login_remote: &["auth", "login"], logout: &["auth", "logout"],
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
        panel_perm: true, login: &["login"], login_remote: &["login", "--device-auth"], logout: &["logout"],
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
        panel_perm: false, login: &["login"], login_remote: &["login", "--device-auth"], logout: &["logout"],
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
        env_dir: "", env_keys: &[], panel_perm: false, login: &["login"], login_remote: &["login", "--no-browser"], logout: &["logout"],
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
/// Whether a session can run with Ultracode on a model that takes these efforts (Claude models supporting `xhigh`).
pub fn takes_ultracode(provider: &str, efforts: &[String]) -> bool {
    provider == "claude" && efforts.iter().any(|e| e == "xhigh")
}
pub fn one_sign_in(provider: &str, place: &str, account: &str) -> Result<()> {
    let acct = account.trim();
    if place != "panel" || acct.is_empty() || !matches!(provider, "codex" | "grok") { return Ok(()); }
    let (display, panel) = if provider == "codex" { ("Codex", "Codex's panel") } else { ("Grok", "Grok's panel") };
    bail!(
        "{panel} runs on the one {display} sign-in its editor window has, so a task in it cannot use the account {acct}. \
         Clear the account with  --account \"\"  or open the task in a terminal with  --place held"
    );
}
pub(crate) fn sign_in(p: &str) -> (&'static str, &'static [&'static str]) { spec(p).map_or(("", &[]), |s| (s.env_dir, s.env_keys)) }
pub fn claude_settings(db: &Board, task: &Task, panel: bool) -> Result<PathBuf> { Ok(claude_settings_with_model(db, task, panel)?.0) }
pub(crate) fn claude_panel_settings(db: &Board, task: &Task) -> Result<(PathBuf, Option<String>)> { claude_settings_with_model(db, task, true) }

pub fn engine() -> Result<PathBuf> {
    let me = env::current_exe()?;
    if me.file_stem() == Some(OsStr::new("entomatica")) { return Ok(me); }
    let beside = me.with_file_name(if cfg!(windows) { "entomatica.exe" } else { "entomatica" });
    ensure!(path::is_executable_file(&beside), "entomatica was not found beside {}", me.display());
    Ok(beside)
}

fn uuid() -> Result<String> {
    let mut b = [0u8; 16];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("No random numbers available: {e}"))?;
    b[6] = (b[6] & 0x0f) | 0x40; b[8] = (b[8] & 0x3f) | 0x80;
    let h = hash::encode_lower_hex(&b);
    Ok(format!("{}-{}-{}-{}-{}", &h[..8], &h[8..12], &h[12..16], &h[16..20], &h[20..]))
}

#[cfg(unix)]
fn parse_semver_key(name: &str) -> (u64, u64, u64, String) {
    let s = name.strip_prefix('v').or_else(|| name.strip_prefix('V')).unwrap_or(name);
    let mut parts = s.split('.').map(|p| {
        let digits: String = p.chars().take_while(|c| c.is_ascii_digit()).collect();
        digits.parse::<u64>().unwrap_or(0)
    });
    let maj = parts.next().unwrap_or(0);
    let min = parts.next().unwrap_or(0);
    let pat = parts.next().unwrap_or(0);
    (maj, min, pat, name.to_owned())
}

#[cfg(unix)]
fn sorted_version_subdirs(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    let mut items: Vec<((u64, u64, u64, String), PathBuf)> = entries
        .flatten()
        .filter_map(|e| {
            let p = e.path();
            if !p.is_dir() { return None; }
            let name = e.file_name().to_str()?.to_owned();
            Some((parse_semver_key(&name), p))
        })
        .collect();
    items.sort_by(|a, b| b.0.cmp(&a.0));
    items.into_iter().take(32).map(|(_, p)| p).collect()
}

#[cfg(unix)]
fn push_nvm_candidates(out: &mut Vec<PathBuf>, home_dir: Option<&Path>, exe: &str) {
    if let Some(nvm_bin) = env::var_os("NVM_BIN").filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute()) {
        out.push(nvm_bin.join(exe));
    }
    let nvm_dir = env::var_os("NVM_DIR")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| home_dir.map(|h| h.join(".nvm")));
    let Some(nvm_dir) = nvm_dir else { return };
    let versions_dir = nvm_dir.join("versions").join("node");
    if let Ok(raw) = fs::read_to_string(nvm_dir.join("alias").join("default")) {
        let alias = raw.trim();
        if !alias.is_empty() && !alias.contains(['/', '\\']) && !alias.contains("..") {
            out.push(versions_dir.join(alias).join("bin").join(exe));
            if !alias.starts_with('v') {
                out.push(versions_dir.join(format!("v{alias}")).join("bin").join(exe));
            }
        }
    }
    for ver_dir in sorted_version_subdirs(&versions_dir) {
        out.push(ver_dir.join("bin").join(exe));
    }
}

#[cfg(unix)]
fn push_fnm_candidates(out: &mut Vec<PathBuf>, home_dir: Option<&Path>, exe: &str) {
    let mut fnm_dirs = Vec::new();
    if let Some(d) = env::var_os("FNM_DIR").filter(|v| !v.is_empty()).map(PathBuf::from).filter(|p| p.is_absolute()) {
        fnm_dirs.push(d);
    }
    if let Some(h) = home_dir {
        fnm_dirs.push(h.join(".local").join("share").join("fnm"));
        fnm_dirs.push(h.join(".fnm"));
    }
    for fnm_dir in fnm_dirs {
        out.push(fnm_dir.join("aliases").join("default").join("bin").join(exe));
        for ver_dir in sorted_version_subdirs(&fnm_dir.join("node-versions")) {
            out.push(ver_dir.join("installation").join("bin").join(exe));
        }
    }
}

pub(crate) fn fallback_candidates(provider: &str) -> Vec<PathBuf> {
    let Some(s) = spec(provider) else { return Vec::new() };
    let exe = if cfg!(windows) { format!("{}.exe", s.bin) } else { s.bin.to_owned() };
    let mut known = Vec::new();
    let user = home::user().ok();
    if let Some(ref home_dir) = user {
        if !s.home_rel.is_empty() {
            known.push(s.home_rel.iter().fold(home_dir.clone(), |acc, seg| acc.join(seg)).join(&exe));
        }
        #[cfg(unix)]
        {
            if provider == "antigravity" {
                known.push(home_dir.join(".gemini").join("antigravity-cli").join("bin").join(&exe));
            }
            if provider == "claude" {
                known.push(home_dir.join(".claude").join("local").join(&exe));
            }
            for rel in [
                &[".local", "bin"][..],
                &[".npm-global", "bin"][..],
                &[".volta", "bin"][..],
                &[".bun", "bin"][..],
                &[".cargo", "bin"][..],
                &[".local", "share", "pnpm"][..],
                &[".local", "share", "mise", "shims"][..],
                &[".asdf", "shims"][..],
                &[".nix-profile", "bin"][..],
            ] {
                known.push(rel.iter().fold(home_dir.clone(), |acc, seg| acc.join(seg)).join(&exe));
            }
        }
    }
    #[cfg(unix)]
    {
        push_nvm_candidates(&mut known, user.as_deref(), &exe);
        push_fnm_candidates(&mut known, user.as_deref(), &exe);
        known.push(Path::new("/").join("home").join("linuxbrew").join(".linuxbrew").join("bin").join(&exe));
        for sys in ["/snap/bin", "/usr/local/bin", "/usr/bin"] {
            known.push(PathBuf::from(sys).join(&exe));
        }
    }
    #[cfg(windows)]
    if provider == "antigravity" {
        if let Some(local) = env::var_os("LOCALAPPDATA") { known.push(PathBuf::from(local).join("agy").join("bin").join(&exe)); }
    }
    let mut deduped = Vec::with_capacity(known.len());
    for p in known {
        if !deduped.contains(&p) {
            deduped.push(p);
        }
    }
    deduped
}

pub fn located(provider: &str) -> Result<PathBuf> {
    let s = spec(provider).with_context(|| format!("Unknown provider {provider}"))?;
    if let Ok(found) = program::find(OsStr::new(s.bin)) { return Ok(found); }
    fallback_candidates(provider)
        .into_iter()
        .find(|p| path::is_executable_file(p))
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
    let user_settings = task.permission.is_empty().then(|| claude_settings_json(&task.account)).flatten();
    let eff_perm = claude_effective_permission(task, user_settings.as_ref());
    let guard = crate::fence::guard_for(eff_perm, db.pref(crate::fence::GUARD_PREF)?.as_deref());
    if guard { settings["env"][crate::fence::GUARD_ENV] = json!("1"); }
    if task.isolated || guard {
        if let Some(before) = settings["hooks"]["PreToolUse"].as_array_mut() {
            let mut cmd_args = vec!["fence", "--task", &id];
            if !task.isolated { cmd_args.push("--no-worktree"); }
            before.push(json!({ "matcher": "Bash|PowerShell|Monitor", "hooks": [asks(&cmd_args)] }));
        }
    }
    if crate::hooks::subagent_roles(&db.project)? {
        for (ev, kind) in [("SubagentStart", "subagent-brief"), ("SubagentStop", "receipt-gate")] {
            if let Some(list) = settings["hooks"][ev].as_array_mut() { list.push(json!({ "hooks": [asks(&["hook", kind])] })); }
        }
    }
    // Ultracode has no CLI flag of its own (`--effort ultracode` would alter effort too); in
    // settings.json it applies to terminal and panel alike without touching effort.
    // Adapted from `writeHooks` in src/board.ts (r-spring/entomatical at 4ebfa50b, GNU GPL v3),
    // extended so `off` can also override a user setting.
    if !task.ultracode.is_empty() { settings["ultracode"] = json!(task.ultracode == "on"); }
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
fn in_wsl(distro: Option<&str>, args: &[String], unset: &[String]) -> Result<crate::wsl::WslCommandSpec> {
    let unset_refs: Vec<&str> = unset.iter().map(String::as_str).collect();
    let mut spec = crate::wsl::wsl_codex_command_unsetting(
        distro.unwrap_or("default"), args, None, program::find(OsStr::new("wsl")).ok().as_deref(), &unset_refs,
    )?;
    if distro.is_none() { spec.args.drain(..2); }
    Ok(spec)
}
pub fn claude_permission(word: &str) -> Result<Option<&'static str>> {
    Ok(Some(match word {
        "" => return Ok(None), "ask" => "manual", "edits" => "acceptEdits", "auto" => "auto", "bypass" => "bypassPermissions", "plan" => "plan",
        other => bail!("Unknown permission {other}. Use one of: {}", PERMISSIONS.join(", ")),
    }))
}
fn claude_settings_json(account: &str) -> Option<Value> {
    home::claude_dir(account)
        .and_then(|d| fs::read_to_string(d.join("settings.json")).ok())
        .and_then(|t| serde_json::from_str::<Value>(text::strip_bom(&t)).ok())
}
fn claude_effective_permission<'a>(task: &'a Task, settings: Option<&'a Value>) -> &'a str {
    if !task.permission.is_empty() { return &task.permission; }
    match settings.and_then(|s| s["permissions"]["defaultMode"].as_str()).unwrap_or_default() {
        "bypassPermissions" => "bypass",
        "acceptEdits" => "edits",
        "manual" | "default" => "ask",
        other => other,
    }
}
fn offers_bypass(task: &Task) -> bool {
    let Some(s) = claude_settings_json(&task.account) else { return false };
    let mode = claude_effective_permission(task, Some(&s));
    #[cfg(unix)] let is_root = unsafe { libc::geteuid() == 0 }; // SAFETY: read-only syscall.
    #[cfg(not(unix))] let is_root = false;
    s["skipDangerousModePermissionPrompt"] == true && !matches!(mode, "plan" | "bypass" | "bypassPermissions") && !is_root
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

#[allow(clippy::type_complexity)]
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
    for k in ["ENTOMATICA_TASK", "ENTOMATICA_ATTEMPT", "ENTOMATICA_PROJECT", REMOTE_LOGIN_ENV, "CLAUDECODE"] { cmd.env_remove(k); }
    Ok(())
}

fn remote_login_from(mut get: impl FnMut(&str) -> Option<String>) -> bool {
    if let Some(raw) = get(REMOTE_LOGIN_ENV) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return text::parse_bool_pref(trimmed).unwrap_or(true);
        }
    }
    if ["SSH_CONNECTION", "SSH_CLIENT", "SSH_TTY"]
        .into_iter()
        .any(|k| get(k).is_some_and(|v| !v.trim().is_empty()))
    {
        return true;
    }
    ["CODESPACES", "REMOTE_CONTAINERS"].into_iter().any(|k| {
        get(k).is_some_and(|v| {
            let trimmed = v.trim();
            !trimmed.is_empty() && text::parse_bool_pref(trimmed).unwrap_or(true)
        })
    })
}

pub fn is_remote_login() -> bool {
    remote_login_from(|k| env::var(k).ok())
}

pub fn signing_for(provider: &str, out: bool, folder: &str, remote: bool) -> Vec<String> {
    let base: &[&str] = match (spec(provider), out, remote) {
        (Some(s), true, _) => s.logout,
        (Some(s), false, true) => s.login_remote,
        (Some(s), false, false) => s.login,
        (None, true, _) => &["logout"],
        (None, false, _) => &["login"],
    };
    let mut words: Vec<String> = base.iter().map(|&w| w.to_owned()).collect();
    let named = Path::new(folder).file_name().and_then(OsStr::to_str).unwrap_or_default();
    if provider == "claude" && !out && named.contains('@') { words.extend(["--email".into(), named.to_owned()]); }
    words
}

pub fn identity(db: &Board, task: u32, attempt: u32) -> Vec<(String, String)> {
    vec![("ENTOMATICA_TASK".into(), task.to_string()), ("ENTOMATICA_ATTEMPT".into(), attempt.to_string()), ("ENTOMATICA_PROJECT".into(), forward(&db.project))]
}

#[allow(clippy::type_complexity)]
pub fn environment(db: &Board, task: &Task) -> Result<(Vec<(String, String)>, Vec<String>)> {
    let mut set = identity(db, task.id, task.attempt);
    ensure!(task.account.is_empty() || !sign_in(&task.provider).0.is_empty(), "{} has one sign-in for the whole computer. Clear this task's account", task.provider);
    let (signed, mut unset) = sign_in_env(&task.provider, &task.account)?;
    set.extend(signed);
    if task.provider == "claude" && !unset.iter().any(|k| k == "CLAUDECODE") {
        unset.push("CLAUDECODE".to_owned());
    }
    Ok((set, unset))
}

/// Leading slash commands for an Antigravity first prompt (`/goal`, `/swarm`, or `/goal /swarm `),
/// omitting any command already at the start of `prompt`.
pub fn agy_mode_prefix_for(goal: bool, swarm: bool, prompt: &str) -> String {
    let (mut leading, mut rest) = (Vec::new(), prompt.trim_start());
    while rest.starts_with('/') {
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        leading.push(rest[..end].to_ascii_lowercase());
        rest = rest[end..].trim_start();
    }
    let mut parts = Vec::new();
    if goal && !leading.iter().any(|c| c == "/goal") { parts.push("/goal"); }
    if swarm && !leading.iter().any(|c| c == "/swarm") { parts.push("/swarm"); }
    if parts.is_empty() { String::new() } else { format!("{} ", parts.join(" ")) }
}

pub fn plan(db: &Board, task: &Task, shown: Shown) -> Result<Plan> {
    plan_with_resume(db, task, shown, None)
}

pub fn plan_with_resume(db: &Board, task: &Task, shown: Shown, resume_prompt: Option<&str>) -> Result<Plan> {
    ensure!(!task.provider.is_empty(), "Task #{} has no provider. Set one with  entomatica edit {} --provider claude,  or name a program after --", task.id, task.id);
    ensure!(task.permission.is_empty() || PERMISSIONS.contains(&task.permission.as_str()), "Unknown permission {}. Use one of: {}", task.permission, PERMISSIONS.join(", "));
    let supported = permissions(&task.provider);
    if !task.permission.is_empty() && !supported.is_empty() {
        ensure!(supported.iter().any(|(w, ..)| *w == task.permission), "Permission {} is not supported for {}. Use one of: {}",
            task.permission, task.provider, supported.iter().map(|(w, ..)| *w).collect::<Vec<_>>().join(", "));
    }
    let (mut env, unset) = environment(db, task)?;
    if task.provider == "claude" {
        let user_settings = task.permission.is_empty().then(|| claude_settings_json(&task.account)).flatten();
        let eff_perm = claude_effective_permission(task, user_settings.as_ref());
        if crate::fence::guard_for(eff_perm, db.pref(crate::fence::GUARD_PREF)?.as_deref()) {
            env.push((crate::fence::GUARD_ENV.to_owned(), "1".to_owned()));
        }
    }
    let (prompt, resume) = (task.prompt.trim(), !task.session.is_empty());
    let resume_prompt = resume_prompt.map(str::trim).filter(|s| !s.is_empty());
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
            else if let Some(rp) = resume_prompt.filter(|_| resume) { args.extend(["--".into(), worded(rp)]); }
            located("claude")?
        }
        "codex" => {
            ensure!(!task.goal_mode, "Codex Goal mode requires Codex's panel (--place panel)");
            let wsl = codex_wsl(db.pref(CODEX_WSL_PREF)?.as_deref());
            let distro = wsl.as_ref().and_then(Option::as_deref);
            if resume { crate::wsl::check_wsl_resumable(db.fact(task.id, "transcript.path")?.as_deref(), wsl.is_some())?; args.push("resume".into()); }
            push_opt(&mut args, "-m", &task.model);
            if !task.effort.is_empty() { args.extend(["-c".into(), format!("model_reasoning_effort=\"{}\"", toml_escaped(&task.effort))]); }
            if let Some((a, s, r)) = codex_limits(&task.permission) {
                args.extend(["-a".into(), a.into(), "-s".into(), s.into(), "-c".into(), format!("approvals_reviewer=\"{r}\"")]);
            }
            let raw_eng = plain(&engine()?);
            let eng = if wsl.is_some() { crate::wsl::to_wsl(&raw_eng.to_string_lossy(), distro)? } else { forward(&raw_eng) };
            let cmd = if wsl.is_some() || !cfg!(windows) {
                format!("{} hook codex", text::posix_single_quote(&eng))
            } else {
                ensure!(!eng.chars().any(|c| c.is_control() || matches!(c, '"' | '%' | '!')), "Engine path cannot be safely quoted for Codex hooks on Windows: {eng}");
                format!("\"{eng}\" hook codex")
            };
            let line = toml_escaped(&cmd);
            for ev in ["SessionStart", "UserPromptSubmit", "PostToolUse", "PostToolUseFailure", "PermissionRequest", "Stop", "StopFailure", "Interrupt"] {
                args.extend(["-c".into(), format!("hooks.{ev}=[{{matcher=\"*\",hooks=[{{type=\"command\",command=\"{line}\"}}]}}]")]);
            }
            if resume {
                args.extend(["-c".into(), "tui.resume_cwd=\"current\"".into()]);
                if let Some(rp) = resume_prompt {
                    let p = if wsl.is_some() { crate::wsl::translate_attachment_text(rp, distro.unwrap_or_default()) } else { rp.to_owned() };
                    args.extend(["--".into(), task.session.clone(), worded(&p)]);
                } else {
                    args.push(task.session.clone());
                }
            }
            if !prompt.is_empty() && !resume {
                let p = if wsl.is_some() { crate::wsl::translate_attachment_text(prompt, distro.unwrap_or_default()) } else { prompt.to_owned() };
                args.extend(["--".into(), worded(&p)]);
            }
            match &wsl {
                Some(d) => {
                    let s = in_wsl(d.as_deref(), &args, &unset)?;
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
            else if let Some(rp) = resume_prompt.filter(|_| resume) { args.extend(["--".into(), worded(rp)]); }
            located("grok")?
        }
        "antigravity" => {
            if resume { push_eq(&mut args, "--conversation", &task.session); }
            let is_orch = models::is_antigravity_orchestrator(&task.model);
            push_eq(&mut args, "--model", &task.model);
            if !is_orch { push_eq(&mut args, "--effort", &task.effort); }
    if let Some(orch) = task.agy_orchestrator.as_ref().filter(|_| is_orch) {
        if let Some(settings) = models::antigravity_orchestrator_settings(&task.model, orch, models::kept().unwrap_or_default().get("antigravity"))? {
            args.push(format!("--settings={settings}"));
        }
    }
            match task.permission.as_str() {
                "" => {}
                "edits" => args.push("--mode=accept-edits".into()),
                "auto" => args.push("--mode=auto".into()),
                "plan" => args.push("--mode=plan".into()),
                "bypass" => args.push("--dangerously-skip-permissions".into()),
                other => bail!("Permission {other} is not supported for antigravity. Use one of: edits, plan, auto, bypass"),
            }
            if !prompt.is_empty() && !resume {
                let prefix = agy_mode_prefix_for(task.goal_mode, task.swarm_mode, prompt);
                args.push(format!("--prompt-interactive={prefix}{prompt}"));
            } else if let Some(rp) = resume_prompt.filter(|_| resume) {
                args.push(format!("--prompt-interactive={rp}"));
            }
            located("antigravity")?
        }
        other => bail!("Unknown provider {other}. Use one of: {}, or name a program after --", PROVIDERS.join(", ")),
    };
    ensure!(fits_command_line(&program.to_string_lossy(), &args, cfg!(windows)), "This prompt is too long for {}'s command line. {}", task.provider,
        if task.provider == "claude" { "Start the task with  --place held  so that it is typed in" } else { "Put the long part in a file in the project, and name that file in the prompt" });
    Ok(Plan { program, args, env, unset, session })
}

/// Whether the system starts a program with these arguments. Windows takes a line of 32,767 UTF-16
/// units, with the quotes and backslashes that are added to it; some are left for what a wrapper adds.
/// Linux takes 128 KiB an argument, and far more in all.
fn fits_command_line(program: &str, args: &[String], windows: bool) -> bool {
    if !windows { return args.iter().all(|a| a.len() < 128 * 1024) && args.iter().map(|a| a.len() + 9).sum::<usize>() < 1024 * 1024; }
    let units = |a: &str| {
        let (mut n, mut slashes) = (a.encode_utf16().count() + 3, 0);
        for c in a.chars() { match c { '\\' => slashes += 1, '"' => { n += slashes + 1; slashes = 0; } _ => slashes = 0 } }
        n + slashes
    };
    units(program) + args.iter().map(|a| units(a)).sum::<usize>() < 32_000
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

        let err = db.add(Some("Bad codex goal"), true, false, &Fields {
            provider: Some("codex".into()), place: Some("terminal".into()), goal_mode: Some(true), ..Fields::default()
        }).unwrap_err().to_string();
        assert!(err.contains("--place panel"), "{err}");

        let codex_id = db.add(Some("Codex goal"), true, false, &Fields {
            provider: Some("codex".into()), place: Some("panel".into()), goal_mode: Some(true), ..Fields::default()
        }).unwrap();
        let codex_task = db.task(codex_id).unwrap();
        assert!(codex_task.goal_mode && !codex_task.swarm_mode);

        let agy_id = db.add(Some("Agy goal+swarm+orch"), true, false, &Fields {
            provider: Some("antigravity".into()), model: Some("gemini-pro-orchestrator-neon".into()),
            effort: Some("high".into()), place: Some("panel".into()), goal_mode: Some(true), swarm_mode: Some(true),
            agy_orchestrator: Some(Some(json!({ "plannerEffort": "xhigh", "executor": "gemini-helium", "executorEffort": "medium" }))),
            ..Fields::default()
        }).unwrap();
        let agy_task = db.task(agy_id).unwrap();
        assert!(agy_task.goal_mode && agy_task.swarm_mode && agy_task.effort.is_empty());
        assert_eq!(agy_task.agy_orchestrator, Some(json!({ "plannerEffort": "xhigh", "executor": "gemini-helium", "executorEffort": "medium" })));

        db.edit(agy_id, None, &Fields { provider: Some("claude".into()), model: Some("opus".into()), ..Fields::default() }).unwrap();
        let edited = db.task(agy_id).unwrap();
        assert!(!edited.goal_mode && !edited.swarm_mode && edited.agy_orchestrator.is_none());
    }

    // Windows counts UTF-16 units and the quotes it adds. Linux counts bytes, 128 KiB an argument.
    #[test]
    fn a_prompt_is_too_long_only_where_the_system_says_so() {
        let fits = |arg: String, windows: bool| fits_command_line("C:/bin/claude.exe", &[arg], windows);
        assert!(fits("\u{6728}".repeat(12_000), true) && fits("a".repeat(100_000), false));
        assert!(!fits("a".repeat(33_000), true) && !fits("a".repeat(140_000), false));
        assert!(!fits("\" ".repeat(12_000), true), "every quote is written as two characters");
    }

    #[cfg(unix)]
    #[test]
    fn linux_fallback_candidates_cover_nvm_fnm_mise_asdf_pnpm_nix_snap_and_usr_bin() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let prev_home = env::var_os("HOME");
        let prev_nvm = env::var_os("NVM_DIR");
        let prev_nvm_bin = env::var_os("NVM_BIN");
        let prev_fnm = env::var_os("FNM_DIR");
        let tmp = tempfile::tempdir().unwrap();
        let fake_home = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(fake_home.join(".nvm/versions/node/v20.11.0/bin")).unwrap();
        fs::create_dir_all(fake_home.join(".nvm/versions/node/v22.14.0/bin")).unwrap();
        fs::create_dir_all(fake_home.join(".local/share/fnm/node-versions/v22.1.0/installation/bin")).unwrap();

        env::set_var("HOME", &fake_home);
        env::remove_var("NVM_DIR");
        env::remove_var("NVM_BIN");
        env::remove_var("FNM_DIR");

        let candidates = fallback_candidates("codex");
        match prev_home { Some(v) => env::set_var("HOME", v), None => env::remove_var("HOME") }
        match prev_nvm { Some(v) => env::set_var("NVM_DIR", v), None => env::remove_var("NVM_DIR") }
        match prev_nvm_bin { Some(v) => env::set_var("NVM_BIN", v), None => env::remove_var("NVM_BIN") }
        match prev_fnm { Some(v) => env::set_var("FNM_DIR", v), None => env::remove_var("FNM_DIR") }

        let idx_v22 = candidates.iter().position(|p| p == &fake_home.join(".nvm/versions/node/v22.14.0/bin/codex"));
        let idx_v20 = candidates.iter().position(|p| p == &fake_home.join(".nvm/versions/node/v20.11.0/bin/codex"));
        assert!(idx_v22.is_some() && idx_v20.is_some() && idx_v22 < idx_v20, "nvm semver ordering");
        for expected in [
            fake_home.join(".local/bin/codex"),
            fake_home.join(".local/share/pnpm/codex"),
            fake_home.join(".local/share/mise/shims/codex"),
            fake_home.join(".asdf/shims/codex"),
            fake_home.join(".nix-profile/bin/codex"),
            fake_home.join(".local/share/fnm/aliases/default/bin/codex"),
            fake_home.join(".local/share/fnm/node-versions/v22.1.0/installation/bin/codex"),
            PathBuf::from("/snap/bin/codex"),
            PathBuf::from("/usr/local/bin/codex"),
            PathBuf::from("/usr/bin/codex"),
        ] {
            assert!(candidates.contains(&expected), "missing candidate {}", expected.display());
        }
    }

    #[cfg(unix)]
    #[test]
    fn plan_with_resume_passes_prompt_only_when_resuming_existing_sessions() {
        use std::os::unix::fs::PermissionsExt;
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let (home_dir, bin_dir, project) = (root.join("home"), root.join("bin"), root.join("repo"));
        fs::create_dir_all(&home_dir).unwrap();
        fs::create_dir_all(&bin_dir).unwrap();
        fs::create_dir_all(&project).unwrap();
        for name in ["claude", "codex", "grok", "agy"] {
            let p = bin_dir.join(name);
            fs::write(&p, "#!/bin/sh\nexit 0\n").unwrap();
            let mut perms = fs::metadata(&p).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&p, perms).unwrap();
        }
        let prev_home = env::var_os("ENTOMATICA_HOME");
        let prev_path = env::var_os("PATH");
        env::set_var("ENTOMATICA_HOME", &home_dir);
        env::set_var("PATH", &bin_dir);
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            Board::init(&project, 4).unwrap();
            let mut db = Board::open(&project).unwrap();
            let add_task = |db: &mut Board, prov: &str, sess: &str, goal: bool, swarm: bool| {
                let id = db.add(Some("Resume task"), true, false, &Fields {
                    provider: Some(prov.into()),
                    place: Some("held".into()),
                    prompt: Some("Initial work".into()),
                    goal_mode: Some(goal),
                    swarm_mode: Some(swarm),
                    ..Fields::default()
                }).unwrap();
                if !sess.is_empty() { db.set_session(id, sess).unwrap(); }
                db.task(id).unwrap()
            };

            let grok = add_task(&mut db, "grok", "grok-sess-1", false, false);
            assert!(!plan(&db, &grok, Shown::Held).unwrap().args.iter().any(|a| a == "--"));
            let g_res = plan_with_resume(&db, &grok, Shown::Held, Some("Resume.")).unwrap().args;
            assert_eq!(g_res.windows(2).find(|w| w[0] == "--resume").map(|w| w[1].as_str()), Some("grok-sess-1"));
            assert_eq!(&g_res[g_res.len() - 2..], &["--", "Resume. "]);

            let agy = add_task(&mut db, "antigravity", "agy-sess-1", true, true);
            assert!(!plan(&db, &agy, Shown::Held).unwrap().args.iter().any(|a| a.starts_with("--prompt-interactive")));
            let a_res = plan_with_resume(&db, &agy, Shown::Held, Some("Resume.")).unwrap().args;
            assert!(a_res.contains(&"--conversation=agy-sess-1".to_owned()), "{a_res:?}");
            assert!(a_res.contains(&"--prompt-interactive=Resume.".to_owned()), "{a_res:?}");
            assert!(!a_res.iter().any(|a| a.contains("/goal") || a.contains("/swarm")), "{a_res:?}");

            // A fresh task without a session ignores resume_prompt and uses its own initial prompt.
            let fresh_grok = add_task(&mut db, "grok", "", false, false);
            let fg_args = plan_with_resume(&db, &fresh_grok, Shown::Held, Some("Resume.")).unwrap().args;
            assert_eq!(&fg_args[fg_args.len() - 2..], &["--", "Initial work"]);
        }));
        match prev_home { Some(v) => env::set_var("ENTOMATICA_HOME", v), None => env::remove_var("ENTOMATICA_HOME") }
        match prev_path { Some(v) => env::set_var("PATH", v), None => env::remove_var("PATH") }
        if let Err(p) = outcome { std::panic::resume_unwind(p); }
    }

    #[test]
    fn signing_for_remote_uses_headless_provider_flags() {
        assert_eq!(signing_for("claude", false, "/tmp/plain", false), ["auth", "login"]);
        assert_eq!(signing_for("claude", false, "/tmp/plain", true), ["auth", "login"]);
        assert_eq!(signing_for("claude", false, "/tmp/alice@example.com", true), ["auth", "login", "--email", "alice@example.com"]);
        assert_eq!(signing_for("claude", true, "/tmp/alice@example.com", true), ["auth", "logout"]);

        assert_eq!(signing_for("codex", false, "", false), ["login"]);
        assert_eq!(signing_for("codex", false, "", true), ["login", "--device-auth"]);
        assert_eq!(signing_for("codex", true, "", true), ["logout"]);

        assert_eq!(signing_for("grok", false, "", false), ["login"]);
        assert_eq!(signing_for("grok", false, "", true), ["login", "--device-auth"]);
        assert_eq!(signing_for("grok", true, "", true), ["logout"]);

        assert_eq!(signing_for("antigravity", false, "", false), ["login"]);
        assert_eq!(signing_for("antigravity", false, "", true), ["login", "--no-browser"]);
        assert_eq!(signing_for("antigravity", true, "", true), ["logout"]);
    }

    #[test]
    fn remote_login_detection_honors_env_and_overrides() {
        let check = |pairs: &[(&str, &str)]| {
            remote_login_from(|key| {
                pairs.iter().find(|(k, _)| *k == key).map(|(_, v)| (*v).to_owned())
            })
        };
        assert!(!check(&[]));
        assert!(check(&[("SSH_CONNECTION", "10.0.0.1 1234 10.0.0.2 22")]));
        assert!(check(&[("SSH_CLIENT", "10.0.0.1 1234 22")]));
        assert!(check(&[("SSH_TTY", "/dev/pts/1")]));
        assert!(check(&[("CODESPACES", "true")]));
        assert!(check(&[("REMOTE_CONTAINERS", "true")]));
        assert!(check(&[("ENTOMATICA_REMOTE_LOGIN", "1")]));
        assert!(!check(&[("ENTOMATICA_REMOTE_LOGIN", "0"), ("SSH_CONNECTION", "10.0.0.1 1234 10.0.0.2 22")]));
        assert!(!check(&[("CODESPACES", "false")]));
    }
}
