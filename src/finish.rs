//! One step that brings a worktree task's work into the project and tidies up after it, with the
//! checks and the list of changes that go with it.
//!
//! Adapted from `src/finish.ts` (`SECRET`, `scriptedCommitMessage`, `updateLocal`),
//! `Board.completeSteps` in `src/board.ts`, and `src/checks.ts` from r-spring/entomatical
//! `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE file). The code is new.
//! Changed: starts no model to resolve conflicts, never stops a session unless asked, runs nothing
//! out of sight, opens no PR unless `--pr-on-reject`, and pushes only when `--push` is passed.
use crate::board::Board;
use crate::session::{attached, attached_or_away, branched, clear_leftover, come_home, drop_flag, folder, git_dir_fast, merge_in_project, own_folder, plain, release_links, said, settled, Git};
pub(crate) use crate::session::midway;
use crate::util::{fsx, path as upath, text as utext, time as utime};
use crate::{faults, home, program};
use anyhow::{bail, ensure, Context, Result};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub push: bool, pub message: Option<String>, pub skip_checks: bool, pub timeout_secs: Option<u64>,
    pub stop_running: bool, pub pr_on_reject: bool, pub verbose: bool, pub kill_helpers: bool,
    pub keep_worktree: bool, pub verdict: Option<String>, pub evidence: Option<String>,
}

pub const PRUNE_WORKTREE_PREF: &str = "ui.prune-worktree-on-finish";
pub fn prune_worktree_on_finish(db: &Board) -> bool {
    db.pref(PRUNE_WORKTREE_PREF).ok().flatten().and_then(|r| utext::parse_bool_pref(&r)).unwrap_or(true)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckPreset { pub name: String, pub command: String, #[serde(default)] pub description: String }

const KEPT: usize = 8 << 10;
const MOST_FILES: usize = 500;
const MAX_CHECK_TIMEOUT_SECS: u64 = 86_400;
const MAX_CATALOGUE_BYTES: u64 = 64 * 1024;
const DEFAULT_STOP_WAIT_MS: u64 = 30_000;
const DEFAULT_FINISH_LOCK_MS: u64 = 30_000;
const PUSHES: u32 = 3;

fn env_ms(var: &str, default: u64) -> u64 { std::env::var(var).ok().and_then(|v| v.trim().parse().ok()).unwrap_or(default) }
fn verbose_on() -> bool { VERBOSE.with(std::cell::Cell::get) }
fn vlog(msg: &str) { if verbose_on() { let _ = writeln!(io::stdout(), "[finish] {msg}"); let _ = io::stdout().flush(); } }
std::thread_local! { static VERBOSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) }; }
struct VerboseGuard(bool);
impl VerboseGuard { fn enter(on: bool) -> Self { Self(VERBOSE.with(|f| f.replace(on))) } }
impl Drop for VerboseGuard { fn drop(&mut self) { VERBOSE.with(|f| f.set(self.0)); } }
pub(crate) struct FinishLock { _file: fs::File }
pub(crate) fn acquire_finish_lock(state_dir: &Path) -> Result<FinishLock> {
    let path = state_dir.join("finish.lock");
    if let Ok(m) = path.symlink_metadata() { ensure!(!upath::is_symlink_or_reparse(&path) && m.is_file(), "Invalid finish lock at {}", plain(&path).display()); }
    let file = fsx::open_private_options().create(true).read(true).write(true).open(&path)
        .with_context(|| format!("Could not open finish lock {}", plain(&path).display()))?;
    let wait_ms = env_ms("ENTOMATICA_FINISH_LOCK_MS", DEFAULT_FINISH_LOCK_MS);
    let (deadline, mut waited) = (Instant::now() + Duration::from_millis(wait_ms), false);
    loop {
        match file.try_lock() {
            Ok(()) => { if waited { vlog("acquired board finish lock after waiting"); } return Ok(FinishLock { _file: file }); }
            Err(fs::TryLockError::WouldBlock) => {
                if !std::mem::replace(&mut waited, true) { vlog("waiting for another Finish on this board"); }
                ensure!(Instant::now() < deadline, "Another Finish is already running on this board (waited {wait_ms}ms). Wait for it to finish, then try again");
                thread::sleep(Duration::from_millis(100));
            }
            Err(fs::TryLockError::Error(e)) => return Err(e).with_context(|| format!("Could not lock {}", plain(&path).display())),
        }
    }
}

fn git_out(cwd: &Path, args: &[&str]) -> Result<Output> {
    let on = verbose_on();
    if on { vlog(&format!("$ git {}  (in {})", args.join(" "), plain(cwd).display())); }
    let out = Git::new(cwd).out(args)?;
    if on {
        vlog(&format!("  exit {}", out.status.code().map_or_else(|| "signal".into(), |c| c.to_string())));
        for (lbl, buf) in [("stdout", &out.stdout), ("stderr", &out.stderr)] {
            for line in String::from_utf8_lossy(buf).lines() { vlog(&format!("  {lbl}: {line}")); }
        }
    }
    Ok(out)
}

pub(crate) fn ask(cwd: &Path, args: &[&str]) -> Option<String> { Git::new(cwd).ask(args) }
fn git_nul(g: &Git, args: &[&str]) -> Vec<String> { g.ask(args).unwrap_or_default().split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect() }
fn norm_win_path(raw: &str) -> String {
    let s = raw.replace('\\', "/");
    let trimmed = s.trim_end_matches('/');
    if cfg!(any(windows, target_os = "macos")) { trimmed.to_ascii_lowercase() } else { trimmed.to_owned() }
}

fn matches_worktree_target(text: &str, worktree_norm: &str) -> bool {
    if worktree_norm.is_empty() { return false; }
    let hay = {
        let s = text.replace('\\', "/");
        if cfg!(any(windows, target_os = "macos")) { s.to_ascii_lowercase() } else { s }
    };
    let mut from = 0;
    while let Some(rel) = hay[from..].find(worktree_norm) {
        let (s, e) = (from + rel, from + rel + worktree_norm.len());
        if hay[..s].chars().next_back().is_none_or(|c| "\"' \t\r\n=:;,".contains(c))
            && hay[e..].chars().next().is_none_or(|c| "/\\\"' \t\r\n;,".contains(c)) { return true; }
        from = e;
    }
    false
}

fn is_excluded_helper_name(name: &str) -> bool {
    let base = name.replace('\\', "/").rsplit('/').next().unwrap_or(name).to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    // Linux gives only the first 15 letters of a program's name.
    const CUT: usize = 15;
    ["code", "code - insiders", "code-insiders", "claude", "codex", "grok", "agy", "antigravity", "cursor", "explorer", "windowsterminal", "wt",
        "openconsole", "conhost", "csrss", "services", "svchost", "wininit", "lsass",
        "alacritty", "kitty", "wezterm", "wezterm-gui", "ghostty", "foot", "konsole",
        "gnome-terminal", "gnome-terminal-server", "xfce4-terminal", "xterm", "tilix", "terminator",
        "urxvt", "st", "tmux", "screen", "zellij", "nvim", "vim", "emacs", "codium", "vscodium",
        "zed", "hx", "systemd", "dbus-daemon", "ssh-agent", "gpg-agent", "sshd",
        "entomatica", "entomatica-claude", "entomatica-codex", "entomatica-grok",
        "entomatical-claude", "entomatical-codex", "entomatical-grok"]
        .iter().any(|n| *n == base || (base.len() == CUT && n.starts_with(base)))
}

pub(crate) fn kill_pid_tree(pid: u32) {
    if pid <= 1 { return; }
    #[cfg(windows)]
    program::taskkill(pid, true);
    #[cfg(unix)]
    if let Ok(p) = libc::pid_t::try_from(pid) {
        let root_start = program::started_at(p);
        let mut desc = program::family(pid);
        let alive = |dp: libc::pid_t, st: Option<u64>| match st {
            Some(expected) => program::started_at(dp) == Some(expected),
            // SAFETY: signal 0 probes existence only.
            None => unsafe { libc::kill(dp, 0) == 0 },
        };
        let is_group_leader = unsafe { libc::getpgid(p) } == p;
        let group_safe = || is_group_leader && root_start.is_none_or(|st| program::started_at(p).is_none_or(|actual| actual == st));
        if alive(p, root_start) {
            // SAFETY: verified live PID (and start time on Linux).
            unsafe {
                if group_safe() { libc::kill(-p, libc::SIGTERM); }
                libc::kill(p, libc::SIGTERM);
            }
        }
        for &(dp, st) in &desc {
            if alive(dp, st) {
                // SAFETY: verified live descendant PID.
                unsafe { libc::kill(dp, libc::SIGTERM); }
            }
        }
        let deadline = Instant::now() + Duration::from_millis(150);
        while Instant::now() < deadline
            && (alive(p, root_start)
                || desc.iter().any(|&(dp, st)| alive(dp, st))
                || (group_safe() && unsafe { libc::kill(-p, 0) == 0 }))
        {
            thread::sleep(Duration::from_millis(10));
        }
        let mut extra = Vec::new();
        if alive(p, root_start) { extra.extend(program::family(pid)); }
        for &(dp, st) in &desc {
            if alive(dp, st) {
                if let Ok(u) = u32::try_from(dp) { extra.extend(program::family(u)); }
            }
        }
        for item in extra { if !desc.contains(&item) { desc.push(item); } }
        if group_safe() {
            // SAFETY: PGID still belongs to the original group even if the leader exited.
            unsafe { libc::kill(-p, libc::SIGKILL); }
        }
        if alive(p, root_start) {
            // SAFETY: re-verified live PID.
            unsafe { libc::kill(p, libc::SIGKILL); }
        }
        for &(dp, st) in &desc {
            if alive(dp, st) {
                // SAFETY: re-verified live descendant PID.
                unsafe { libc::kill(dp, libc::SIGKILL); }
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn linux_proc_stat(pid: u32) -> Option<(u32, u64)> {
    let text = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let mut f = text.rsplit_once(')')?.1.split_whitespace();
    let state = f.next()?;
    if matches!(state, "Z" | "X") { return None; }
    let ppid: u32 = f.next()?.parse().ok()?;
    let start: u64 = f.nth(17)?.parse().ok()?;
    Some((ppid, start))
}

#[cfg(any(windows, target_os = "linux"))]
fn is_interactive_shell_name(name: &str) -> bool {
    let base = name.replace('\\', "/").rsplit('/').next().unwrap_or(name).to_ascii_lowercase();
    matches!(base.strip_suffix(".exe").unwrap_or(&base), "sh" | "bash" | "zsh" | "fish" | "dash" | "ksh" | "csh" | "tcsh" | "nu" | "pwsh" | "powershell" | "cmd")
}

/// Is this a provider's own program? Its session is the user's to end, and so is what it runs.
#[cfg(any(windows, target_os = "linux"))]
fn is_provider_program(name: &str, cmd: &str) -> bool {
    let base = name.replace('\\', "/").rsplit('/').next().unwrap_or(name).to_ascii_lowercase();
    let base = base.strip_suffix(".exe").unwrap_or(&base);
    let cmd = cmd.replace('\\', "/").to_ascii_lowercase();
    ["claude", "codex", "grok", "agy", "antigravity"].contains(&base) || base.starts_with("entomatica")
        || (matches!(base, "node" | "bun" | "deno")
            && ["/@anthropic-ai/claude-code/", "/@openai/codex/", "/@xai/grok", "/grok-cli/", "/@google/antigravity"]
                .iter().any(|p| cmd.contains(p)))
}

#[cfg(target_os = "linux")]
fn in_provider_tree(pid: u32, providers: &std::collections::HashSet<u32>, parents: &HashMap<u32, u32>) -> bool {
    let (mut seen, mut cur) = (std::collections::HashSet::new(), Some(pid));
    while let Some(p) = cur.filter(|p| seen.insert(*p)) {
        if providers.contains(&p) { return true; }
        cur = parents.get(&p).copied();
    }
    false
}

#[cfg(target_os = "linux")]
fn kill_pid_verified(pid: u32, start_time: u64) {
    if pid <= 1 { return; }
    if let Ok(p) = libc::pid_t::try_from(pid) {
        if linux_proc_stat(pid).is_some_and(|(_, s)| s == start_time) {
            let desc = program::family(pid);
            // SAFETY: verified live PID and descendants by start time.
            unsafe { libc::kill(p, libc::SIGTERM); }
            for &(dp, st) in &desc {
                if st.is_some_and(|s| program::started_at(dp) == Some(s)) {
                    unsafe { libc::kill(dp, libc::SIGTERM); }
                }
            }
            let deadline = Instant::now() + Duration::from_millis(150);
            while Instant::now() < deadline && (linux_proc_stat(pid).is_some_and(|(_, s)| s == start_time)
                || desc.iter().any(|&(dp, st)| st.is_some_and(|s| program::started_at(dp) == Some(s))))
            {
                thread::sleep(Duration::from_millis(10));
            }
            if linux_proc_stat(pid).is_some_and(|(_, s)| s == start_time) {
                unsafe { libc::kill(p, libc::SIGKILL); }
            }
            for &(dp, st) in &desc {
                if st.is_some_and(|s| program::started_at(dp) == Some(s)) {
                    unsafe { libc::kill(dp, libc::SIGKILL); }
                }
            }
        }
    }
}

fn cleanup_worktree_helpers(project: &Path, id: u32, done: &mut Vec<String>) -> usize {
    let wt = plain(&folder(project, id));
    let wt_norm = norm_win_path(&wt.canonicalize().map_or(wt, |p| plain(&p)).to_string_lossy());
    if wt_norm.is_empty() { return 0; }
    vlog(&format!("checking helper processes referencing {wt_norm}"));
    let mut killed = Vec::new();
    #[cfg(windows)]
    {
        let rows = program::everyone_named();
        let parents: HashMap<u32, u32> = rows.iter().map(|&(pid, parent, _)| (pid, parent)).collect();
        let mut skip_set = std::collections::HashSet::new();
        let me = std::process::id();
        let mut cur = Some(me);
        while let Some(p) = cur {
            if p <= 4 || !skip_set.insert(p) { break; }
            cur = parents.get(&p).copied().or_else(|| if p == me { program::parent_id() } else { None });
        }
        // Other than the session Finish was run from, if any.
        let mut cmdlines: HashMap<u32, String> = HashMap::new();
        let mut providers = std::collections::HashSet::new();
        for (pid, _, name) in &rows {
            let pid = *pid;
            if pid <= 4 || skip_set.contains(&pid) { continue; }
            let base = name.to_ascii_lowercase();
            let is_provider = if matches!(base.strip_suffix(".exe").unwrap_or(&base), "node" | "bun") {
                let c = program::windows_cmdline(pid).unwrap_or_default();
                let hit = is_provider_program(name, &c);
                cmdlines.insert(pid, c);
                hit
            } else {
                is_provider_program(name, "")
            };
            if is_provider { providers.insert(pid); }
        }
        let in_live_session = |pid: u32| {
            let (mut seen, mut cur) = (std::collections::HashSet::new(), Some(pid));
            while let Some(p) = cur.filter(|p| seen.insert(*p)) {
                if providers.contains(&p) { return true; }
                cur = parents.get(&p).copied();
            }
            false
        };
        for (pid, _parent, name) in rows {
            if pid <= 4 || skip_set.contains(&pid) || is_excluded_helper_name(&name) { continue; }
            let cmd = cmdlines.remove(&pid).or_else(|| program::windows_cmdline(pid)).unwrap_or_default();
            // A server started in the folder need not name it, and Windows keeps the folder while it runs.
            let hit = matches_worktree_target(&cmd, &wt_norm) || (!is_interactive_shell_name(&name) && !in_live_session(pid)
                && program::windows_cwd(pid).is_some_and(|cwd| matches_worktree_target(&cwd, &wt_norm)));
            if hit {
                vlog(&format!("ending orphan helper pid {pid} ({name}): {cmd}"));
                kill_pid_tree(pid);
                killed.push(format!("{name}#{pid}"));
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        struct LinuxProc { pid: u32, start_time: u64, comm: String, exe_name: String, cmdline: String }
        // SAFETY: geteuid has no preconditions.
        let me = unsafe { libc::geteuid() };
        let (mut skip, mut pid) = (std::collections::HashSet::from([1u32]), std::process::id());
        while pid > 1 && skip.insert(pid) {
            let Some((ppid, _)) = linux_proc_stat(pid) else { break };
            pid = ppid;
        }
        let mut parents: HashMap<u32, u32> = HashMap::new();
        let mut providers: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut rows: Vec<LinuxProc> = Vec::new();
        for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else { continue };
            if pid <= 1 { continue; }
            if fs::metadata(format!("/proc/{pid}")).is_ok_and(|m| m.uid() != me) { continue; }
            let Some((ppid, start_time)) = linux_proc_stat(pid) else { continue };
            parents.insert(pid, ppid);
            if skip.contains(&pid) { continue; }
            let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_owned();
            let exe_name = fs::read_link(format!("/proc/{pid}/exe"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().trim_end_matches(" (deleted)").to_owned()))
                .unwrap_or_default();
            let cmdline = fs::read(format!("/proc/{pid}/cmdline")).map(|b| String::from_utf8_lossy(&b).replace('\0', " ")).unwrap_or_default();
            if is_provider_program(&comm, &cmdline) || (!exe_name.is_empty() && is_provider_program(&exe_name, &cmdline)) {
                providers.insert(pid);
            }
            rows.push(LinuxProc { pid, start_time, comm, exe_name, cmdline });
        }
        for row in rows {
            if is_excluded_helper_name(&row.comm)
                || (!row.exe_name.is_empty() && is_excluded_helper_name(&row.exe_name))
                || in_provider_tree(row.pid, &providers, &parents)
            { continue; }
            let cwd = fs::read_link(format!("/proc/{}/cwd", row.pid)).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            let is_shell = is_interactive_shell_name(&row.comm) || (!row.exe_name.is_empty() && is_interactive_shell_name(&row.exe_name));
            let cmd_hit = matches_worktree_target(&row.cmdline, &wt_norm);
            let cwd_hit = !is_shell && matches_worktree_target(&cwd, &wt_norm);
            if cmd_hit || cwd_hit {
                vlog(&format!("ending orphan helper pid {} ({}): {}", row.pid, row.comm, row.cmdline));
                kill_pid_verified(row.pid, row.start_time);
                killed.push(format!("{}#{}", row.comm, row.pid));
            }
        }
    }
    if !killed.is_empty() { done.push(format!("ended {} helper process(es): {}", killed.len(), killed.join(", "))); }
    killed.len()
}

/// Does a file's name say it holds a secret? Such a file is never committed for the user.
pub fn secret_like(path: &str) -> bool {
    let path = path.replace('\\', "/").to_ascii_lowercase();
    let name = path.rsplit('/').next().unwrap_or_default();
    if [".example", ".sample", ".template"].iter().any(|s| name.ends_with(s)) { return false; }
    let keyed = name.rsplit_once('.').is_some_and(|(s, e)| !s.is_empty() && matches!(e, "pem" | "key" | "p12" | "pfx" | "keystore" | "kdbx"));
    let identity = ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"].iter().any(|k| name == *k || name.strip_suffix(".pub") == Some(k));
    name == ".env" || name.starts_with(".env.") || keyed || identity || path == ".ssh/config" || path.ends_with("/.ssh/config")
        || matches!(name, "credentials" | ".credentials" | "credentials.json" | ".credentials.json" | ".git-credentials" | "auth.json" | "secrets.json" | "secrets.yaml" | "secrets.yml" | ".netrc" | ".npmrc" | ".pypirc")
        || (name.contains("service-account") && name.ends_with(".json"))
}

pub(crate) fn loose(cwd: &Path) -> Result<Vec<(String, String)>> {
    let out = Git::new(cwd).out(&["status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
    ensure!(out.status.success(), "Git could not read what has changed in {}\n{}", plain(cwd).display(), said(&out));
    let text = String::from_utf8_lossy(&out.stdout);
    let (mut entries, mut all) = (text.split('\0'), Vec::new());
    while let Some(entry) = entries.next() {
        if entry.len() < 4 || !entry.is_char_boundary(3) { continue; }
        let (state, path) = entry.split_at(3);
        if state.contains(['R', 'C']) { entries.next(); }
        all.push((state[..2].to_owned(), path.to_owned()));
    }
    Ok(all)
}

pub(crate) fn message(title: &str, files: &[String], turns: u32) -> String {
    let turn = if turns > 0 { format!(" (turn {turns})") } else { String::new() };
    let subj: String = title.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(72 - turn.chars().count()).collect();
    let subj = format!("{}{turn}", match subj.trim_end_matches('.').trim() { "" => "Finish task", s => s });
    if files.is_empty() { return subj; }
    let shown = files.iter().take(12).cloned().collect::<Vec<_>>().join(", ");
    let more = match files.len().saturating_sub(12) { 0 => String::new(), n => format!(", and {n} more") };
    format!("{subj}\n\nChanged ({}): {shown}{more}", files.len())
}

pub fn commands(db: &Board, id: u32) -> Result<Vec<String>> { Ok(db.fact(id, "checks")?.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()) }
pub fn check_timeout_secs(db: &Board) -> Option<u64> { db.pref("ui.check_timeout_secs").ok().flatten().and_then(|v| v.trim().parse().ok()).filter(|s| (1..=MAX_CHECK_TIMEOUT_SECS).contains(s)) }

/// Parses `.entomatica/checks.json` in either the canonical JSON object form
/// `{"name": {"run": "...", "what": "..."}}` or the backward-compatible array form
/// `[{"name": "...", "command": "...", "description": "..."}]`.
pub(crate) fn parse_checks_json(bytes: &[u8]) -> Result<Vec<CheckPreset>> {
    let text = std::str::from_utf8(bytes).context("Invalid UTF-8 in .entomatica/checks.json")?;
    let val: Value = serde_json::from_str(utext::strip_bom(text)).context("Invalid JSON in .entomatica/checks.json")?;
    let push = |presets: &mut Vec<CheckPreset>, idx: usize, name: String, item: Value, cmd_keys: [&str; 2], desc_keys: [&str; 2], ctx: String| -> Result<()> {
        let obj = item.as_object().with_context(|| format!("{ctx} in .entomatica/checks.json must be a JSON object"))?;
        let pick = |ks: [&str; 2]| ks.into_iter().find_map(|k| obj.get(k).and_then(Value::as_str)).unwrap_or("").to_owned();
        let (command, description) = (pick(cmd_keys), pick(desc_keys));
        ensure!(!name.trim().is_empty(), "Check preset #{} has an empty name", idx + 1);
        ensure!(!command.trim().is_empty(), "Check preset '{}' has an empty command", name.trim());
        presets.push(CheckPreset { name, command, description });
        Ok(())
    };
    let mut presets = Vec::new();
    match val {
        Value::Array(items) => for (idx, item) in items.into_iter().enumerate() {
            let name = item.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
            push(&mut presets, idx, name, item, ["command", "run"], ["description", "what"], format!("Check preset #{}", idx + 1))?;
        },
        Value::Object(map) => {
            let mut entries: Vec<(String, Value)> = map.into_iter().collect();
            entries.sort_by(|a, b| a.0.cmp(&b.0));
            for (idx, (name, item)) in entries.into_iter().enumerate() {
                let ctx = format!("Check preset '{name}'");
                push(&mut presets, idx, name, item, ["run", "command"], ["what", "description"], ctx)?;
            }
        }
        _ => bail!("Invalid JSON in .entomatica/checks.json: expected a JSON object or array of check presets"),
    }
    Ok(presets)
}

pub fn load_catalogue(project: &Path) -> Result<Vec<CheckPreset>> {
    let dir = project.join(".entomatica");
    let dm = match fs::symlink_metadata(&dir) { Ok(m) => m, Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()), Err(e) => return Err(e).with_context(|| format!("Could not inspect {}", plain(&dir).display())) };
    ensure!(!upath::is_symlink_or_reparse(&dir) && dm.file_type().is_dir(), "{} must be a regular directory (not a symlink)", plain(&dir).display());
    let path = dir.join("checks.json");
    let meta = match fs::symlink_metadata(&path) { Ok(m) => m, Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()), Err(e) => return Err(e).with_context(|| format!("Could not inspect {}", plain(&path).display())) };
    ensure!(!upath::is_symlink_or_reparse(&path) && meta.file_type().is_file(), ".entomatica/checks.json must be a regular file (not a symlink)");
    ensure!(path.canonicalize()?.parent() == Some(dir.canonicalize()?.as_path()), ".entomatica/checks.json must stay inside .entomatica");
    ensure!(meta.len() <= MAX_CATALOGUE_BYTES, ".entomatica/checks.json exceeds 64 KiB limit ({} bytes)", meta.len());
    let buf = fsx::read_capped(&path, MAX_CATALOGUE_BYTES as usize + 1)?;
    ensure!(buf.len() as u64 <= MAX_CATALOGUE_BYTES, ".entomatica/checks.json exceeds 64 KiB limit");
    parse_checks_json(&buf)
}

fn shell(command: &str) -> Result<Command> {
    #[cfg(windows)]
    let exe = program::find(OsStr::new("pwsh")).or_else(|_| program::find(OsStr::new("powershell"))).context("PowerShell was not found to run the check in")?;
    #[cfg(not(windows))]
    let exe = program::find(OsStr::new("sh"))
        .or_else(|_| {
            let bin_sh = PathBuf::from("/bin/sh");
            if upath::is_executable_file(&bin_sh) { Ok(bin_sh) } else { anyhow::bail!("sh was not found") }
        })
        .context("sh was not found to run the check in")?;
    let mut s = Command::new(exe);
    #[cfg(windows)]
    s.args(["-NoProfile", "-NonInteractive", "-Command", command]);
    #[cfg(not(windows))]
    s.args(["-c", command]);
    Ok(s)
}

fn run_one(command: &str, cwd: &Path, timeout_secs: Option<u64>) -> Result<(Option<i32>, String, f64)> {
    const MAX_CHECK_FORWARD_BYTES: usize = 64 << 20;
    if let Some(s) = timeout_secs { ensure!((1..=MAX_CHECK_TIMEOUT_SECS).contains(&s), "Check timeout must be between 1 and {MAX_CHECK_TIMEOUT_SECS} seconds (got {s})"); }
    let started = Instant::now();
    let mut cmd = shell(command)?;
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    let mut child = program::windowless(&mut cmd).current_dir(plain(cwd)).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().with_context(|| format!("Could not start the check: {command}"))?;
    let kept = Arc::new(Mutex::new(Vec::<u8>::new()));
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let copy = |mut from: Box<dyn Read + Send>, is_err: bool, tx: mpsc::Sender<()>| {
        let kept = Arc::clone(&kept);
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            let mut total = 0usize;
            while let Ok(n @ 1..) = from.read(&mut buf) {
                if total < MAX_CHECK_FORWARD_BYTES {
                    let take = n.min(MAX_CHECK_FORWARD_BYTES - total);
                    if is_err { let _ = io::stderr().write_all(&buf[..take]); } else { let mut o = io::stdout(); let _ = o.write_all(&buf[..take]); let _ = o.flush(); }
                    total = total.saturating_add(take);
                }
                if let Ok(mut k) = kept.lock() { k.extend_from_slice(&buf[..n]); let over = k.len().saturating_sub(KEPT); k.drain(..over); }
            }
            let _ = tx.send(());
        });
    };
    let mut reader_count = 0usize;
    if let Some(o) = child.stdout.take() { copy(Box::new(o), false, done_tx.clone()); reader_count += 1; }
    if let Some(e) = child.stderr.take() { copy(Box::new(e), true, done_tx.clone()); reader_count += 1; }
    drop(done_tx);
    let wait_res: Result<std::process::ExitStatus> = match timeout_secs {
        None => child.wait().map_err(Into::into),
        Some(secs) => {
            let deadline = started + Duration::from_secs(secs);
            loop {
                match child.try_wait() {
                    Ok(Some(st)) => break Ok(st),
                    Ok(None) if Instant::now() >= deadline => { program::end_tree(&mut child, true); let _ = child.wait(); break Err(anyhow::anyhow!("Check timed out after {secs}s: {command}")); }
                    Ok(None) => thread::sleep(Duration::from_millis(25)),
                    Err(e) => { program::end_tree(&mut child, true); let _ = child.wait(); break Err(e.into()); }
                }
            }
        }
    };
    // Bounded drain wait so an escaped grandchild keeping stdio open cannot defeat timeouts.
    let drain_deadline = Instant::now() + Duration::from_secs(5);
    for _ in 0..reader_count {
        let rem = drain_deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() || done_rx.recv_timeout(rem).is_err() { break; }
    }
    let status = wait_res?;
    Ok((status.code(), kept.lock().map(|k| String::from_utf8_lossy(&k).into_owned()).unwrap_or_default(), started.elapsed().as_secs_f64()))
}

fn save_checks(db: &Board, id: u32, of: usize, ran: &[Value], rev: Option<&str>, uncommitted: bool, failed: Option<&str>) -> Result<()> {
    let passed = failed.is_none();
    db.set_fact(id, "checks.results", &json!({"at": utime::now_u64(), "passed": passed, "of": of, "ran": ran, "rev": rev, "uncommitted": uncommitted}).to_string())?;
    db.set_fact(id, "checks.state", if passed { "passed" } else { "failed" })?;
    db.record(id, "checks", failed.unwrap_or("passed"))?;
    println!("{}", failed.unwrap_or("Every check passed."));
    Ok(())
}

fn round1(secs: f64) -> f64 { (secs * 10.0).round() / 10.0 }

pub fn run_checks_on(db: &Board, id: u32, cwd: &Path, checks: &[String], timeout_secs: Option<u64>) -> Result<bool> {
    home::require(db)?;
    let g = Git::new(cwd);
    let (rev, uncommitted) = (g.ask(&["rev-parse", "--short", "HEAD"]).filter(|r| !r.is_empty()), g.ask(&["status", "--porcelain"]).is_some_and(|s| !s.trim().is_empty()));
    let (mut ran, mut failed) = (Vec::new(), None);
    for (n, command) in checks.iter().enumerate() {
        println!("Check {} of {}: {command}", n + 1, checks.len());
        let started = Instant::now();
        let (code, end, seconds) = match run_one(command, cwd, timeout_secs) {
            Ok(out) => out,
            Err(err) => {
                let why = format!("Check {} failed: {err:#}", n + 1);
                ran.push(json!({"command": command, "code": Value::Null, "ok": false, "timed_out": format!("{err:#}").contains("timed out"), "seconds": round1(started.elapsed().as_secs_f64()), "tail": why}));
                save_checks(db, id, checks.len(), &ran, rev.as_deref(), uncommitted, Some(&why))?;
                return Err(err);
            }
        };
        let ok = code == Some(0);
        let tail = if ok { String::new() } else { let l: Vec<&str> = end.lines().collect(); l[l.len().saturating_sub(30)..].join("\n") };
        ran.push(json!({"command": command, "code": code, "ok": ok, "seconds": round1(seconds), "tail": tail}));
        if !ok {
            failed = Some(code.map_or_else(|| format!("Check {} failed: {command} was stopped", n + 1), |c| format!("Check {} failed: {command} exited with {c}", n + 1)));
            break;
        }
    }
    save_checks(db, id, checks.len(), &ran, rev.as_deref(), uncommitted, failed.as_deref())?;
    Ok(failed.is_none())
}

pub fn run_checks_with_timeout(db: &mut Board, id: u32, folder: &Path, timeout_secs: Option<u64>) -> Result<bool> {
    let checks = commands(db, id)?;
    ensure!(!checks.is_empty(), "Task #{id} has no checks. Give it one with  entomatica edit {id} --check \"COMMAND\"");
    run_checks_on(db, id, folder, &checks, timeout_secs)
}
pub fn check(db: &mut Board, id: u32) -> Result<bool> {
    let (checks, task) = (commands(db, id)?, db.task(id)?);
    ensure!(!checks.is_empty(), "Task #{id} has no checks. Give it one with  entomatica edit {id} --check \"COMMAND\"");
    let cwd = if !task.isolated { db.project.clone() } else {
        ensure!(folder(&db.project, id).try_exists()?, "Task #{id} has no folder. It has not been started, or its folder was removed");
        own_folder(&db.project, id)?
    };
    run_checks_on(db, id, &cwd, &checks, check_timeout_secs(db))
}

/// Parse stdout from `git diff --raw --numstat --no-renames -z` into
/// `(state, path, added, removed)` rows in numstat order.
pub(crate) fn parse_diff_raw_numstat_z(stdout: &[u8]) -> Vec<(String, String, Option<u64>, Option<u64>)> {
    let text = String::from_utf8_lossy(stdout);
    let mut parts = text.split('\0');
    let mut state_of: HashMap<&str, &str> = HashMap::new();
    let mut out = Vec::new();
    while let Some(entry) = parts.next() {
        if entry.is_empty() { continue; }
        if entry.starts_with(':') {
            if let Some(path) = parts.next() { state_of.insert(path, entry.rsplit(' ').next().unwrap_or("M")); }
        } else {
            let mut f = entry.splitn(3, '\t');
            if let (Some(a), Some(r), Some(p)) = (f.next(), f.next(), f.next()) {
                out.push((state_of.get(p).copied().unwrap_or("M").to_owned(), p.to_owned(), a.parse::<u64>().ok(), r.parse::<u64>().ok()));
            }
        }
    }
    out
}

pub fn changes(db: &mut Board, id: u32) -> Result<Value> {
    let (task, project) = (db.task(id)?, db.project.clone());
    let listed = |cwd: &Path| -> Vec<Value> { loose(cwd).unwrap_or_default().into_iter().take(MOST_FILES).map(|(s, p)| json!({"state": s.trim(), "path": p})).collect() };
    if !task.isolated { return Ok(json!({"id": id, "isolated": false, "loose": listed(&project)})); }
    let (g, branch) = (Git::new(&project), format!("entomatica/{id}"));
    let (onto, has_branch, has_folder) = (g.ask(&["symbolic-ref", "--short", "HEAD"]), branched(&project, &branch), folder(&project, id).try_exists()?);
    let (mut files, mut ahead, mut behind) = (Vec::new(), 0u64, 0u64);
    if let (true, Some(onto)) = (has_branch, &onto) {
        if let Some(base) = g.ask(&["merge-base", onto, &branch]) {
            let diff = g.out(&["diff", "--raw", "--numstat", "--no-renames", "-z", &base, &branch])?;
            for (state, path, added, removed) in parse_diff_raw_numstat_z(&diff.stdout) {
                files.push(json!({"path": path, "state": state, "added": added, "removed": removed}));
            }
        }
        if let Some(c) = g.ask(&["rev-list", "--left-right", "--count", &format!("{onto}...{branch}")]) {
            let mut sides = c.split_whitespace().map(|n| n.parse::<u64>().unwrap_or(0));
            (behind, ahead) = (sides.next().unwrap_or(0), sides.next().unwrap_or(0));
        }
    }
    let total = files.len();
    files.truncate(MOST_FILES);
    Ok(json!({"id": id, "isolated": true, "branch": branch, "onto": onto, "has_branch": has_branch, "has_folder": has_folder, "ahead": ahead, "behind": behind, "files": files, "total": total, "loose": if has_folder { listed(&folder(&project, id)) } else { Vec::new() }}))
}

pub(crate) fn follows(project: &Path, onto: &str) -> Result<(String, String)> {
    let g = Git::new(project);
    let remote = g.ask(&["config", "--get", &format!("branch.{onto}.remote")]).filter(|r| !r.is_empty() && r != ".")
        .with_context(|| format!("{onto} follows no branch on a remote. Set one with  git push -u REMOTE {onto}"))?;
    let theirs = g.ask(&["config", "--get", &format!("branch.{onto}.merge")]).filter(|n| n.starts_with("refs/heads/"))
        .with_context(|| format!("{onto} follows no branch on {remote}"))?;
    Ok((remote, theirs))
}

pub(crate) fn fetch(worktree: &Path, remote: &str, theirs: &str, name: &str) -> Result<String> {
    let fetched = if verbose_on() { git_out(worktree, &["fetch", "--", remote, theirs])? } else { git_out(worktree, &["fetch", "-q", "--", remote, theirs])? };
    ensure!(fetched.status.success(), "Git could not fetch {name}. Without --push, finish asks the remote for nothing\n{}", said(&fetched));
    ask(worktree, &["rev-parse", "-q", "--verify", "FETCH_HEAD^{commit}"]).with_context(|| format!("Git fetched nothing for {name}"))
}

#[allow(clippy::enum_variant_names)]
pub(crate) enum Merged { Already, Merged, Clash(String, String), UnrelatedHistories(String), Failed(String) }

pub(crate) fn merge(worktree: &Path, what: &str, name: &str, branch: &str) -> Result<Merged> {
    let g = Git::new(worktree);
    if g.ok(&["merge-base", "--is-ancestor", what, "HEAD"]) { return Ok(Merged::Already); }
    if !g.ok(&["merge-base", what, "HEAD"]) { return Ok(Merged::UnrelatedHistories(format!("fatal: refusing to merge unrelated histories ({name} and {branch} share no common base commit)"))); }
    let merged = git_out(worktree, &["merge", "--ff", "--no-edit", "-m", &format!("Merge {name} into {branch}"), what])?;
    if merged.status.success() { return Ok(Merged::Merged); }
    let (clash, out) = (git_nul(&g, &["diff", "--name-only", "--diff-filter=U", "-z"]).join(", "), said(&merged));
    if midway(worktree) { let _ = git_out(worktree, &["merge", "--abort"]); }
    if out.to_ascii_lowercase().contains("unrelated histories") { return Ok(Merged::UnrelatedHistories(out)); }
    if !clash.is_empty() || out.contains("CONFLICT") { return Ok(Merged::Clash(clash, out)); }
    Ok(Merged::Failed(out))
}

fn merge_in(worktree: &Path, what: &str, name: &str, branch: &str, landed: bool, done: &mut Vec<String>) -> Result<bool> {
    let shown = plain(worktree);
    let (clash, out) = match merge(worktree, what, name, branch)? {
        Merged::Already => return Ok(false),
        Merged::Merged => { done.push(format!("merged {name} into {branch}")); return Ok(true); }
        Merged::UnrelatedHistories(s) => bail!("{name} and {branch} have unrelated Git histories (no shared base commit), so Finish cannot merge or fast-forward push to {name}. Finish locally without --push, or reconcile the local and remote branches first.\n{s}"),
        Merged::Failed(s) => bail!("Git could not merge {name} into {branch} in {} (not a content conflict). The project folder was not touched.\n{s}", shown.display()),
        Merged::Clash(c, s) => (c, s),
    };
    let clash = if clash.is_empty() { String::new() } else { format!(": {clash}") };
    if landed { bail!("{name} moved while this was under way, and it and {branch} changed the same places{clash}. The work is in the project's branch here and was not pushed. Merge {name} into {branch} in {}, then finish again\n{out}", shown.display()); }
    bail!("{name} and {branch} changed the same places{clash}. The project folder was not touched, and the task's folder is as it was. Merge {name} into {branch} in {} (the task's own session can do it), then finish again\n{out}", shown.display())
}

fn announce(project: &Path, tip: &str, onto: &str, name: &str) {
    let Some(list) = ask(project, &["log", "--oneline", "--no-decorate", "-n", "21", &format!("{tip}..{onto}")]) else { return };
    let lines: Vec<&str> = list.lines().collect();
    if lines.is_empty() { return; }
    println!("Pushing to {name}:");
    for line in lines.iter().take(20) { println!("  {line}"); }
    if lines.len() > 20 { println!("  and more"); }
}
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Bringing { Finish, Delivery }
#[derive(Default)]
pub(crate) struct Committed { pub files: Vec<String>, pub skipped: Vec<String> }
pub(crate) fn ready(project: &Path, id: u32, branch: &str) -> Result<String> {
    let onto = ask(project, &["symbolic-ref", "--short", "HEAD"]).context("The project folder is not on a branch")?;
    ensure!(onto != branch, "The project folder is on the task's own branch, {branch}");
    ensure!(!midway(project), "A merge is under way in the project folder. Finish or abort it first");
    ensure!(branched(project, branch), "Task #{id} has no branch. It has not been started, or its work was discarded. Mark it done with  entomatica done {id}");
    Ok(onto)
}
pub(crate) fn contains(project: &Path, onto: &str, branch: &str) -> bool { Git::new(project).ok(&["merge-base", "--is-ancestor", branch, onto]) }
fn staged_added(worktree: &Path) -> Result<Vec<String>> {
    let out = Git::new(worktree).out(&["diff", "--cached", "--name-only", "--no-renames", "-z", "--diff-filter=A"])?;
    ensure!(out.status.success(), "Git could not read what is staged in {}\n{}", plain(worktree).display(), said(&out));
    Ok(String::from_utf8_lossy(&out.stdout).split('\0').filter(|p| !p.is_empty()).map(str::to_owned).collect())
}
fn on_paths(dir: &Path, args: &[&str], paths: &[String]) -> Result<Output> {
    let mut child = Git::new(dir).cmd().env("GIT_LITERAL_PATHSPECS", "1")
        .args(args).args(["--pathspec-from-file=-", "--pathspec-file-nul"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    if let Some(mut i) = child.stdin.take() { i.write_all(paths.join("\0").as_bytes())?; }
    Ok(child.wait_with_output()?)
}
fn unstage(worktree: &Path, paths: &[String]) -> Result<()> {
    if paths.is_empty() { return Ok(()); }
    let out = on_paths(worktree, &["reset", "-q"], paths)?;
    ensure!(out.status.success(), "Git could not unstage {}\n{}", paths.join(", "), said(&out));
    Ok(())
}

/// A checkout's index as it is now, to put back whole: `read-tree` would bring back what is staged and
/// drop the marks on files kept out on purpose (skip-worktree), which the next commit then takes.
struct KeptIndex { path: PathBuf, was: Option<(Vec<u8>, std::time::SystemTime)> }
impl KeptIndex {
    fn of(g: &Git) -> Result<Self> {
        let path = PathBuf::from(g.read(&["rev-parse", "--path-format=absolute", "--git-path", "index"])?);
        let was = match fs::read(&path) {
            Ok(bytes) => Some((bytes, fs::metadata(&path)?.modified()?)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| format!("Could not note what is staged in {}", plain(&path).display())),
        };
        Ok(Self { path, was })
    }
    fn put_back(&self) -> io::Result<()> {
        let Some((bytes, at)) = &self.was else {
            return match fs::remove_file(&self.path) { Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e), _ => Ok(()) };
        };
        // Git's own way to change it: whoever makes index.lock may, and the time tells git which files to read again.
        let lock = self.path.with_extension("lock");
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&lock)?;
        let done = file.write_all(bytes).and_then(|()| file.set_modified(*at));
        drop(file);
        done.and_then(|()| fs::rename(&lock, &self.path)).inspect_err(|_| { let _ = fs::remove_file(&lock); })
    }
}

/// True if `rel` in `worktree` is a regular text file containing raw Git conflict markers.
pub(crate) fn has_conflict_markers(worktree: &Path, rel: &str) -> bool {
    const MAX_MARKER_BYTES: usize = 8 * 1024 * 1024;
    let path = worktree.join(rel);
    let Ok(meta) = fs::symlink_metadata(&path) else { return false };
    if upath::is_symlink_or_reparse(&path) || !meta.is_file() || meta.len() > MAX_MARKER_BYTES as u64 {
        return false;
    }
    let Ok(bytes) = fsx::read_capped(&path, MAX_MARKER_BYTES + 1) else { return false };
    if bytes.len() > MAX_MARKER_BYTES || bytes.contains(&0) { return false; }
    let (mut saw_start, mut saw_sep) = (false, false);
    for line in String::from_utf8_lossy(&bytes).lines() {
        if line.starts_with("<<<<<<< ") || line == "<<<<<<<" { saw_start = true; }
        else if saw_start && line == "=======" { saw_sep = true; }
        else if saw_start && saw_sep && (line.starts_with(">>>>>>> ") || line == ">>>>>>>") { return true; }
    }
    false
}

/// Remove any saved finish-recovery refs for task `id` once Finish succeeds.
pub(crate) fn cleanup_recovery_refs(project: &Path, id: u32) {
    let g = Git::new(project);
    let Some(list) = g.ask(&["for-each-ref", "--format=%(refname)", &format!("refs/entomatica/finish-recovery/{id}")]) else { return };
    for refname in list.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let _ = g.out(&["update-ref", "-d", refname]);
    }
}

fn midway_state(worktree: &Path, g: &Git) -> (bool, bool) {
    if let Some(gdir) = git_dir_fast(worktree) {
        let non_merge = ["REBASE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD", "rebase-merge", "rebase-apply"]
            .iter().any(|name| gdir.join(name).exists());
        let merging = gdir.join("MERGE_HEAD").exists();
        return (non_merge, merging);
    }
    let non_merge = ["REBASE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"]
        .iter().any(|name| g.ask(&["rev-parse", "-q", "--verify", name]).is_some());
    let merging = g.ask(&["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_some();
    (non_merge, merging)
}

/// A new folder that is a Git project of its own, of which git commits a pointer and none of the files.
/// A submodule that `.gitmodules` names is meant that way.
fn nested_project(worktree: &Path, state: &str, path: &str, submodules: &std::collections::HashSet<String>) -> bool {
    if state == "??" { return path.ends_with('/'); }
    if !state.contains('A') || worktree.join(path).join(".git").symlink_metadata().is_err() { return false; }
    !submodules.contains(path)
}

pub(crate) fn commit_loose(worktree: &Path, how: Bringing, message: impl FnOnce(&[String]) -> String) -> Result<Committed> {
    let (shown, g) = (plain(worktree), Git::new(worktree));
    let (non_merge_midway, merging) = midway_state(worktree, &g);
    ensure!(!non_merge_midway && (!merging || how == Bringing::Finish), "A merge is under way in the task's folder, {}. Finish or abort it there first", shown.display());
    let changed = loose(worktree)?;
    if changed.is_empty() && !merging { return Ok(Committed::default()); }
    let unmerged: Vec<&str> = changed.iter().filter(|(s, _)| matches!(s.as_str(), "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU")).map(|(_, p)| p.as_str()).collect();
    ensure!(unmerged.is_empty(), "These files in {} still hold a conflict: {}", shown.display(), unmerged.join(", "));
    let marked: Vec<&str> = changed.iter().filter(|(s, p)| !s.contains('D') && has_conflict_markers(worktree, p)).map(|(_, p)| p.as_str()).collect();
    ensure!(marked.is_empty(), "These files in {} still contain conflict markers: {}", shown.display(), marked.join(", "));
    let needs_submodules = changed.iter().any(|(s, p)| s != "??" && s.contains('A') && worktree.join(p).join(".git").symlink_metadata().is_ok());
    let submodules: std::collections::HashSet<String> = if needs_submodules {
        g.ask(&["config", "-f", ".gitmodules", "--get-regexp", r"^submodule\..*\.path$"]).unwrap_or_default()
            .lines().filter_map(|l| l.split_once(' ').map(|(_, p)| p.to_owned())).collect()
    } else { std::collections::HashSet::new() };
    let nested: Vec<&str> = changed.iter().filter(|(s, p)| nested_project(worktree, s, p, &submodules)).map(|(_, p)| p.trim_end_matches('/')).collect();
    ensure!(nested.is_empty(), "These new folders in {} are Git projects of their own, and Git would commit only a pointer to each and none of its files: {}. Move them out, add them to .gitignore, or delete the .git inside to commit their files", shown.display(), nested.join(", "));
    if how == Bringing::Finish {
        let secrets: Vec<&str> = changed.iter().filter(|(s, p)| (s == "??" || s.contains(['A', 'R', 'C'])) && secret_like(p)).map(|(_, p)| p.as_str()).collect();
        ensure!(secrets.is_empty(), "These new files in {} look like they hold secrets, and are not committed for you: {}. Remove them, add them to .gitignore, or commit them yourself", shown.display(), secrets.join(", "));
    }
    let kept = KeptIndex::of(&g)?;
    let before = staged_added(worktree)?;
    let made = (|| -> Result<Committed> {
        let added = git_out(worktree, &["add", "-A"])?;
        ensure!(added.status.success(), "Git could not stage the changes\n{}", said(&added));
        let mut skipped = Vec::new();
        if how == Bringing::Finish {
            let staged_secrets: Vec<String> = staged_added(worktree)?.into_iter().filter(|p| secret_like(p)).collect();
            ensure!(staged_secrets.is_empty(), "These new files in {} look like they hold secrets, and are not committed for you: {}. Remove them, add them to .gitignore, or commit them yourself", shown.display(), staged_secrets.join(", "));
        } else {
            let find_s = || -> Result<Vec<String>> { Ok(staged_added(worktree)?.into_iter().filter(|p| secret_like(p) && !before.contains(p)).collect()) };
            skipped = find_s()?;
            unstage(worktree, &skipped)?;
            let left = find_s()?;
            ensure!(left.is_empty(), "Git could not leave out {}, which look like they hold secrets, so nothing was committed", left.join(", "));
        }
        let files = git_nul(&g, &["diff", "--cached", "--name-only", "-z"]);
        if files.is_empty() && !merging {
            // Nothing is left either when a new file was staged and then deleted.
            ensure!(how == Bringing::Delivery || loose(worktree)?.is_empty(), "Nothing could be committed: what changed in {} is inside a folder git treats as a project of its own", shown.display());
            return Ok(Committed { files, skipped });
        }
        let committed = if merging {
            if verbose_on() { git_out(worktree, &["commit", "--no-edit"])? } else { git_out(worktree, &["commit", "-q", "--no-edit"])? }
        } else {
            let text = message(&files);
            if verbose_on() { git_out(worktree, &["commit", "-m", text.trim()])? } else { git_out(worktree, &["commit", "-q", "-m", text.trim()])? }
        };
        ensure!(committed.status.success(), "{}\n{}", match how {
            Bringing::Finish => format!("Git could not commit. What was staged is still staged in {}", shown.display()),
            Bringing::Delivery => format!("Git could not commit in {}, so nothing was delivered", shown.display()),
        }, said(&committed));
        Ok(Committed { files, skipped })
    })();
    if let Err(error) = &made {
        if how == Bringing::Delivery || format!("{error:#}").contains("look like they hold secrets") {
            if let Err(e) = kept.put_back() {
                return Err(anyhow::anyhow!("{error:#}\nWhat was staged in {} could not be put back ({e}). See what is staged there with  git status", shown.display()));
            }
        }
    }
    made
}

fn same_repo_path(a: &str, b: &str) -> bool {
    let (a, b) = (a.replace('\\', "/"), b.replace('\\', "/"));
    if cfg!(windows) { a.eq_ignore_ascii_case(&b) } else { a == b }
}
fn normalize_crlf(bytes: &[u8]) -> Vec<u8> {
    let (mut out, mut i) = (Vec::with_capacity(bytes.len()), 0);
    while i < bytes.len() {
        if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') { out.push(b'\n'); i += 2; } else { out.push(bytes[i]); i += 1; }
    }
    out
}

/// Checks a batch of untracked regular files against blobs on `branch` in a single `git cat-file --batch` call.
/// Adapted from `matchesBlob` in `src/finish-untracked.ts` (r-spring/entomatical 1a7e7f0, GPL v3).
fn batch_untracked_matches_branch(project: &Path, branch: &str, candidates: &[String]) -> Vec<bool> {
    const MAX_MATCH_BYTES: usize = 32 * 1024 * 1024;
    let mut results = vec![false; candidates.len()];
    if candidates.is_empty() { return results; }
    let Ok(rc) = project.canonicalize() else { return results };
    let mut valid: Vec<(usize, String, PathBuf)> = Vec::new();
    for (idx, rel_path) in candidates.iter().enumerate() {
        let rel = rel_path.replace('\\', "/");
        if rel.is_empty() || rel.contains(['\n', '\r', '\0']) || Path::new(&rel).is_absolute()
            || rel.split('/').any(|p| p.is_empty() || p == "." || p == ".." || p.eq_ignore_ascii_case(".git"))
        { continue; }
        let full = project.join(&rel);
        let Ok(meta) = fs::symlink_metadata(&full) else { continue };
        if !meta.is_file() || upath::is_symlink_or_reparse(&full) || meta.len() > MAX_MATCH_BYTES as u64 { continue; }
        let Some(pc) = full.parent().and_then(|p| p.canonicalize().ok()) else { continue };
        if !pc.starts_with(&rc) { continue; }
        valid.push((idx, rel, full));
    }
    if valid.is_empty() { return results; }
    let Ok(mut child) = Git::new(project).cmd().args(["cat-file", "--batch"])
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else { return results };
    let mut stdin_buf = String::new();
    for (_, rel, _) in &valid {
        stdin_buf.push_str(branch);
        stdin_buf.push(':');
        stdin_buf.push_str(rel);
        stdin_buf.push('\n');
    }
    let writer = child.stdin.take().map(|mut pipe| thread::spawn(move || { let _ = pipe.write_all(stdin_buf.as_bytes()); }));
    if let Some(stdout) = child.stdout.take() {
        let mut reader = BufReader::new(stdout);
        let mut header = String::new();
        for (idx, _, full) in &valid {
            header.clear();
            let Ok(n) = reader.read_line(&mut header) else { break };
            if n == 0 { break; }
            let trimmed = header.trim_end_matches(['\r', '\n']);
            if trimmed.ends_with(" missing") { continue; }
            let mut parts = trimmed.split_whitespace();
            let (_oid, Some(kind), Some(size_s)) = (parts.next(), parts.next(), parts.next()) else { break };
            let Ok(size) = size_s.parse::<usize>() else { break };
            if kind != "blob" || size > MAX_MATCH_BYTES {
                if io::copy(&mut (&mut reader).take((size as u64).saturating_add(1)), &mut io::sink()).is_err() { break; }
                continue;
            }
            let mut blob = vec![0u8; size];
            if reader.read_exact(&mut blob).is_err() { break; }
            let mut nl = [0u8; 1];
            if reader.read_exact(&mut nl).is_err() { break; }
            if let Ok(disk) = fsx::read_capped(full, MAX_MATCH_BYTES + 1) {
                if disk.len() <= MAX_MATCH_BYTES
                    && (disk == blob || (!disk.contains(&0) && !blob.contains(&0) && normalize_crlf(&disk) == normalize_crlf(&blob)))
                {
                    results[*idx] = true;
                }
            }
        }
    }
    if let Some(h) = writer { let _ = h.join(); }
    let _ = child.wait();
    results
}

/// The project folder before a merge there, to undo one that a file another program has open stopped
/// part of the way: git then leaves the files it had already written.
pub(crate) struct Undo { head: Option<String>, target: String, changed: Vec<String>, added: Vec<String>, there: Vec<String>, loose: Vec<String>, new_dirs: Vec<PathBuf> }
impl Undo {
    /// `target` is the commit or tree the merge should end with.
    pub(crate) fn note(project: &Path, target: &str) -> Result<Self> {
        let g = Git::new(project);
        let list = |filter: &str| git_nul(&g, &["diff", "--name-only", "--no-renames", "-z", filter, "HEAD", target]);
        let (changed, added) = (list("--diff-filter=a"), list("--diff-filter=A"));
        let there = added.iter().filter(|p| project.join(p).symlink_metadata().is_ok()).cloned().collect();
        let mut new_dirs: Vec<PathBuf> = added.iter().flat_map(|p| Path::new(p).ancestors().skip(1).filter(|d| !d.as_os_str().is_empty()).map(|d| project.join(d)).collect::<Vec<_>>())
            .filter(|d| d.symlink_metadata().is_err()).collect();
        new_dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
        new_dirs.dedup();
        Ok(Self { head: g.ask(&["rev-parse", "HEAD"]), target: target.to_owned(), changed, added, there, loose: loose(project)?.into_iter().map(|(_, p)| p).collect(), new_dirs })
    }

    /// Put back what the merge had changed, and only that: a file is touched when it is gone or is
    /// exactly what the merge writes. Says how the folder is now.
    pub(crate) fn back(&self, project: &Path) -> String {
        let g = Git::new(project);
        if g.ask(&["rev-parse", "HEAD"]) != self.head { return "has moved on".into(); }
        let new_here = || self.added.iter().filter(|p| !self.there.contains(p) && project.join(p).symlink_metadata().is_ok()).cloned().collect::<Vec<String>>();
        let half = || -> Result<Vec<String>> { Ok(loose(project)?.into_iter().map(|(_, p)| p).filter(|p| self.changed.contains(p) && !self.loose.contains(p)).collect()) };
        let ours = |paths: Vec<String>| -> Vec<String> {
            let same = batch_untracked_matches_branch(project, &self.target, &paths);
            paths.into_iter().zip(same).filter(|(p, same)| *same || project.join(p).symlink_metadata().is_err()).map(|(p, _)| p).collect()
        };
        for path in ours(new_here()) { let _ = fs::remove_file(project.join(path)); }
        for dir in &self.new_dirs { let _ = fs::remove_dir(dir); }
        let restore = half().map(ours).unwrap_or_default();
        if !restore.is_empty() { let _ = on_paths(project, &["checkout", "-q", "HEAD"], &restore); }
        match half() {
            Ok(mut left) => {
                left.extend(new_here());
                if left.is_empty() { "is as it was".into() } else { format!("is not all as it was: git had begun, and left these changed: {}", left.join(", ")) }
            }
            Err(_) => "may not be as it was: see  git status  there".into(),
        }
    }
}

pub(crate) fn forward(project: &Path, onto: &str, branch: &str, how: Bringing) -> Result<(String, usize)> {
    let (lbl, nothing) = match how { Bringing::Finish => ("project folder", "the project folder was not touched"), Bringing::Delivery => ("main folder", "nothing was delivered") };
    let g = Git::new(project);
    ensure!(g.ask(&["symbolic-ref", "--short", "HEAD"]).as_deref() == Some(onto), "The {lbl} is no longer on {onto}, so {nothing}");
    ensure!(!midway(project), "A merge is under way in the {lbl}, so {nothing}. Finish or abort it there first");
    let changing = git_nul(&g, &["diff", "--name-only", "--no-renames", "-z", "HEAD", branch]);
    let (mut overlap, mut untracked_overlap) = (Vec::new(), Vec::new());
    for (st, path) in loose(project)? {
        if !changing.iter().any(|c| same_repo_path(c, &path)) { continue; }
        if how == Bringing::Finish && st == "??" { untracked_overlap.push(path); } else { overlap.push(path); }
    }
    let mut matching = Vec::new();
    if !untracked_overlap.is_empty() {
        let matched = batch_untracked_matches_branch(project, branch, &untracked_overlap);
        for (path, is_match) in untracked_overlap.into_iter().zip(matched) {
            if is_match { matching.push(path); } else { overlap.push(path); }
        }
    }
    ensure!(overlap.is_empty(), "The {lbl} has uncommitted changes to files this task changed, so {nothing}: {}", overlap.join(", "));
    let before = g.ask(&["rev-parse", "HEAD"]).context("The project folder has no commit")?;
    let undo = Undo::note(project, branch)?;
    let (mut backup_dir, mut moved) = (None::<PathBuf>, Vec::<(PathBuf, PathBuf)>::new());
    let move_file = |from: &Path, to: &Path| -> io::Result<()> {
        match fs::rename(from, to) {
            Ok(()) => Ok(()),
            #[cfg(unix)]
            Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
                fn copy_entry(src: &Path, dst: &Path) -> io::Result<()> {
                    let meta = fs::symlink_metadata(src)?;
                    if meta.file_type().is_symlink() {
                        std::os::unix::fs::symlink(fs::read_link(src)?, dst)?;
                    } else if meta.is_dir() {
                        fs::create_dir_all(dst)?;
                        for entry in fs::read_dir(src)? {
                            let entry = entry?;
                            copy_entry(&entry.path(), &dst.join(entry.file_name()))?;
                        }
                    } else {
                        fs::copy(src, dst)?;
                        let _ = fs::set_permissions(dst, meta.permissions());
                    }
                    Ok(())
                }
                copy_entry(from, to)?;
                if fs::symlink_metadata(from)?.is_dir() { fs::remove_dir_all(from) } else { fs::remove_file(from) }
            }
            Err(e) => Err(e),
        }
    };
    let restore = |mv: &[(PathBuf, PathBuf)], bd: Option<&PathBuf>| { for (o, s) in mv.iter().rev() { let _ = move_file(s, o); } if let Some(d) = bd { let _ = fs::remove_dir_all(d); } };
    if !matching.is_empty() {
        let gdir = git_dir_fast(project).or_else(|| g.ask(&["rev-parse", "--absolute-git-dir"]).map(PathBuf::from)).unwrap_or_else(|| project.join(".git"));
        let bdir = gdir.join(format!("entomatica-finish-backup-{}-{}", std::process::id(), utime::now_u64()));
        fs::create_dir_all(&bdir)?;
        backup_dir = Some(bdir.clone());
        for rel in &matching {
            let (src, dst) = (project.join(rel), bdir.join(rel));
            if let Some(p) = dst.parent() { fs::create_dir_all(p)?; }
            if let Err(err) = move_file(&src, &dst) { restore(&moved, backup_dir.as_ref()); return Err(err).with_context(|| format!("Could not set aside identical untracked file {rel} before fast-forward")); }
            moved.push((src, dst));
        }
    }
    let res = if verbose_on() { git_out(project, &["merge", "--ff-only", "--no-overwrite-ignore", branch])? } else { git_out(project, &["merge", "--ff-only", "--no-overwrite-ignore", "-q", branch])? };
    if !res.status.success() {
        restore(&moved, backup_dir.as_ref());
        let now = undo.back(project);
        bail!("Git {} move {onto} up to {branch} in the {lbl}, {}which {now}\n{}", match how { Bringing::Finish => "could not", Bringing::Delivery => "would not" }, match how { Bringing::Finish => "", Bringing::Delivery => "so nothing was delivered, and " }, said(&res));
    }
    if let Some(d) = &backup_dir { let _ = fs::remove_dir_all(d); }
    Ok((g.ask(&["rev-parse", "--short", "HEAD"]).unwrap_or_default(), git_nul(&g, &["diff", "--name-only", "--no-renames", "-z", &before, "HEAD"]).len()))
}

fn stop_if_running(db: &mut Board, id: u32, stage: &mut &'static str, done: &mut Vec<String>) -> Result<()> {
    let state_of = |db: &Board| db.conn().query_row("SELECT state FROM tasks WHERE id=?1", [id], |r| r.get::<_, String>(0)).optional()?.context("Unknown task");
    if !matches!(state_of(db)?.as_str(), "starting" | "running") { return Ok(()); }
    *stage = "stopping the running session";
    db.ask_stop(id).with_context(|| format!("Could not ask task #{id} to stop cleanly"))?;
    let wait_ms = env_ms("ENTOMATICA_FINISH_STOP_MS", DEFAULT_STOP_WAIT_MS);
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let mut backoff_ms = 50u64;
    loop {
        let now_state = state_of(db)?;
        if !matches!(now_state.as_str(), "starting" | "running") { done.push(format!("stopped task #{id}")); return Ok(()); }
        let rem = deadline.saturating_duration_since(Instant::now());
        ensure!(!rem.is_zero(), "Task #{id} is still {now_state} after asking it to stop cleanly and waiting {wait_ms}ms. Wait for it to stop or stop it in its own window, then finish again");
        thread::sleep(Duration::from_millis(backoff_ms).min(rem));
        backoff_ms = (backoff_ms.saturating_mul(3) / 2).min(250);
    }
}

fn is_non_ff_rejection(why: &str) -> bool {
    let t = why.to_ascii_lowercase();
    t.contains("non-fast-forward") || t.contains("fetch first") || t.contains("tip of your current branch is behind")
}
fn is_push_reject_for_pr(why: &str) -> bool { crate::pr::is_protected_branch_push_error(why) || is_non_ff_rejection(why) }

struct PushCtx<'a> {
    project: &'a Path, id: u32, title: &'a str, branch: &'a str, onto: &'a str,
    remote: &'a str, theirs: &'a str, name: &'a str, pr_on_reject: bool,
}
enum PushStep { Done(String), Retry(String) }
#[derive(Clone, Copy)]
enum RetryMode { Never, NonFfOnly, Always }

impl PushCtx<'_> {
    fn open_pr(&self, db: &Board, why: &str, done: &mut Vec<String>) -> Result<String> {
        let base = self.theirs.strip_prefix("refs/heads/").unwrap_or(self.theirs).to_owned();
        let client = crate::pr::Client::detect(self.project, self.remote, None, crate::pr::Tools::default())
            .with_context(|| format!("Push to {}/{base} was rejected and PR fallback could not detect a supported host: {why}", self.remote))?;
        let t = self.title.split_whitespace().collect::<Vec<_>>().join(" ");
        let pr = client.create(&crate::pr::CreateOptions {
            head: self.branch.to_owned(), base: Some(base.clone()), title: if t.is_empty() { self.branch.to_owned() } else { t },
            body: format!("Opened automatically by Entomatica because pushing `{base}` to `{}` was rejected.\n\nBranch: `{}`", self.remote, self.branch),
            draft: false, push: true,
        })?;
        let term = pr.host.short_term();
        let note = format!("opened {}{term} {} instead of direct push to {}", if pr.existing { "existing " } else { "" }, pr.url, self.name);
        db.record(self.id, "pr", &format!("{term} {}", pr.url))?;
        done.push(format!("pushed {} to {}/{} and {note}", self.branch, self.remote, self.branch));
        Ok(format!(", and {note}"))
    }

    fn push_or_pr(&self, db: &Board, tip: &str, retry: RetryMode, pull_hint: &str, done: &mut Vec<String>) -> Result<PushStep> {
        announce(self.project, tip, self.onto, self.name);
        let refspec = format!("refs/heads/{}:{}", self.onto, self.theirs);
        let pushed = if verbose_on() { git_out(self.project, &["push", "--", self.remote, &refspec])? } else { git_out(self.project, &["push", "-q", "--", self.remote, &refspec])? };
        if pushed.status.success() {
            done.push(format!("pushed {} to {}", self.onto, self.name));
            return Ok(PushStep::Done(format!(", and pushed to {}", self.name)));
        }
        let why = said(&pushed);
        if crate::pr::is_protected_branch_push_error(&why) {
            if self.pr_on_reject { return Ok(PushStep::Done(self.open_pr(db, &why, done)?)); }
            bail!("{} {} here has the work.\n{why}", crate::pr::protected_branch_suggestion(self.remote, self.theirs, self.branch).text(), self.onto);
        }
        let msg = format!("{} refused the push. {} here has the work, and it was not pushed{pull_hint}\n{why}", self.name, self.onto);
        if matches!(retry, RetryMode::Always) || (matches!(retry, RetryMode::NonFfOnly) && is_non_ff_rejection(&why)) {
            println!("{} did not take the push. Looking at what it has now.", self.name);
            return Ok(PushStep::Retry(msg));
        }
        if self.pr_on_reject && is_push_reject_for_pr(&why) { return Ok(PushStep::Done(self.open_pr(db, &why, done)?)); }
        bail!("{msg}")
    }

    fn behind_or_pr(&self, db: &Board, done: &mut Vec<String>) -> Result<String> {
        let why = format!("{} has commits not in {} here. {} here has the work, and it was not pushed. Bring the remote's changes in with git pull, then push", self.name, self.onto, self.onto);
        if self.pr_on_reject { self.open_pr(db, &why, done) } else { bail!("{why}") }
    }
}

fn is_transient_remove_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    ["permission denied", "access is denied", "directory not empty", "being used by another process", "failed to delete", "ebusy", "unlink"].iter().any(|k| lower.contains(k))
}

fn remove_worktree_resilient(project: &Path, id: u32, branch: &str, onto: &str, kill_helpers: bool, done: &mut Vec<String>) -> Result<()> {
    let (wt_path, wt_rel) = (folder(project, id), format!(".entomatica/worktrees/{id}"));
    if kill_helpers && cleanup_worktree_helpers(project, id, done) > 0 { thread::sleep(Duration::from_millis(350)); }
    let mut last_err = String::new();
    let delays_ms = [0u64, 350, 800];
    for (i, &delay) in delays_ms.iter().enumerate() {
        if delay > 0 {
            vlog(&format!("retrying worktree removal for #{id} (attempt {}/{}) after {delay}ms", i + 1, delays_ms.len()));
            let again = if kill_helpers { cleanup_worktree_helpers(project, id, done) } else { 0 };
            thread::sleep(Duration::from_millis(if again > 0 { delay.max(350) } else { delay }));
        }
        let has_git_link = wt_path.join(".git").symlink_metadata().is_ok();
        if has_git_link {
            #[cfg(test)]
            opt_tests::before_removal();
            // Never with --force: git asks for it only when the folder holds something not committed,
            // which is then something saved since Finish committed the work.
            let mut late = release_links(&wt_path, false)?;
            if late.is_empty() {
                let removed = git_out(project, &["worktree", "remove", "--", &wt_rel])?;
                if removed.status.success() { last_err.clear(); break; }
                last_err = said(&removed);
                late = loose(&wt_path).unwrap_or_default().into_iter().map(|(_, p)| p).collect();
            }
            ensure!(late.is_empty(), "The work is in {onto}. These files in {} were saved after Finish committed the work, so the folder was kept: {}{}", plain(&wt_path).display(),
                late.iter().take(5).cloned().collect::<Vec<_>>().join(", "), if late.len() > 5 { ", ..." } else { "" });
        }
        match clear_leftover(project, id, branch) {
            Ok(true) => { last_err.clear(); break; }
            Ok(false) if !has_git_link => break,
            Ok(false) => {}
            Err(err) => {
                let err_text = format!("{err:#}");
                if (err_text.contains("could not be deleted") || is_transient_remove_error(&err_text)) && i + 1 < delays_ms.len() {
                    vlog(&format!("leftover folder still locked on attempt {}: {err_text}", i + 1));
                    last_err = err_text;
                    continue;
                }
                let ctx = if last_err.is_empty() {
                    format!("The work is in {onto}. Git could not delete all of the task's folder. If a program has it open, close that first")
                } else {
                    format!("The work is in {onto}. Git could not delete all of the task's folder. If a program has it open, close that first\n{last_err}\n")
                };
                return Err(err).context(ctx);
            }
        }
        if !is_transient_remove_error(&last_err) { break; }
    }
    if !last_err.is_empty() && wt_path.try_exists().unwrap_or(true) {
        bail!("The work is in {onto}. Git kept the task's folder, {}: close what has it open, then finish again\n{last_err}", plain(&wt_path).display());
    }
    let _ = git_out(project, &["worktree", "prune"]);
    if let Some(note) = kept_empty(&wt_path) { done.push(note); }
    Ok(())
}

/// Windows keeps a folder that a program is in, even when all in it is deleted. Say so.
fn kept_empty(worktree: &Path) -> Option<String> {
    worktree.try_exists().unwrap_or(false).then(|| format!("left the empty folder {}, because a program is still in it. After that program ends,  entomatica sweep  removes it", plain(worktree).display()))
}

/// Did these very checks pass on the commit the branch is at now?
fn passed_on_tip(db: &Board, id: u32, project: &Path, branch: &str, checks: &[String]) -> Result<bool> {
    let Some(last) = db.fact(id, "checks.results")?.and_then(|t| serde_json::from_str::<Value>(&t).ok()) else { return Ok(false) };
    let (rev, tip) = (last["rev"].as_str().unwrap_or_default(), ask(project, &["rev-parse", &format!("refs/heads/{branch}")]).unwrap_or_default());
    let ran: Vec<&str> = last["ran"].as_array().into_iter().flatten().filter_map(|r| r["command"].as_str()).collect();
    Ok(last["passed"] == true && last["uncommitted"] == false && !rev.is_empty() && tip.starts_with(rev) && ran == checks)
}

fn steps(db: &mut Board, id: u32, o: &Options, stage: &mut &'static str, done: &mut Vec<String>) -> Result<(String, Option<crate::vault::VaultDestination>)> {
    if o.stop_running { vlog(&format!("stage: stopping running session for #{id}")); stop_if_running(db, id, stage, done)?; }
    let (branch, task, project) = (settled(db, id)?, db.task(id)?, db.project.clone());
    if o.kill_helpers {
        *stage = "ending leftover helper processes";
        if cleanup_worktree_helpers(&project, id, done) > 0 { thread::sleep(Duration::from_millis(300)); }
        *stage = "checking the task";
    }
    let (onto, checks, check_timeout) = (ready(&project, id, &branch)?, if o.skip_checks { Vec::new() } else { commands(db, id)? }, o.timeout_secs.or_else(|| check_timeout_secs(db)));
    vlog(&format!("branch={branch} onto={onto} project={}", plain(&project).display()));
    if !checks.is_empty() { home::require(db)?; }
    let vault_dest = crate::vault::load_config(db)?;
    if o.push && vault_dest.is_some() { println!("Skipping --push because a vault destination is configured for this board."); }
    let upstream = if o.push && vault_dest.is_none() { Some(follows(&project, &onto)?) } else { None };
    let name = upstream.as_ref().map(|(r, t)| format!("{r}/{}", t.trim_start_matches("refs/heads/")));
    let pctx = upstream.as_ref().zip(name.as_ref()).map(|((remote, theirs), name)| PushCtx {
        project: &project, id, title: &task.title, branch: &branch, onto: &onto, remote, theirs, name, pr_on_reject: o.pr_on_reject,
    });
    let (mut head, mut to, mut has_folder) = (String::new(), String::new(), folder(&project, id).try_exists()?);
    let mut already_in_onto = contains(&project, &onto, &branch);
    if has_folder && already_in_onto && clear_leftover(&project, id, &branch)? {
        has_folder = false;
        done.push("cleared the folder an earlier Finish left behind".into());
    }
    let checks = if !has_folder && already_in_onto && !checks.is_empty() && passed_on_tip(db, id, &project, &branch, &checks)? {
        done.push("the checks had passed on this commit already".into());
        Vec::new()
    } else { checks };
    ensure!(has_folder || checks.is_empty(), "Task #{id} has checks and no folder to run them in. Start it once more, or finish it with --skip-checks");
    // A session that works on a pull request leaves its folder on that branch, with all of it committed.
    // That branch stays, and only the task's own is brought in.
    let mut away = None;
    let worktree_opt = if has_folder {
        let (wt, other) = attached_or_away(&project, id, &branch)?;
        away = other;
        if let Some(other) = &away { vlog(&other.note()); }
        *stage = "committing the work";
        let given = o.message.clone().filter(|m| !m.trim().is_empty());
        let had_merge = git_dir_fast(&wt).is_some_and(|d| d.join("MERGE_HEAD").exists());
        let committed = commit_loose(&wt, Bringing::Finish, |f| given.unwrap_or_else(|| message(&task.title, f, 0)))?;
        if !committed.files.is_empty() || had_merge {
            if !committed.files.is_empty() { done.push(format!("committed {} file{} on {branch}", committed.files.len(), if committed.files.len() == 1 { "" } else { "s" })); }
            already_in_onto = contains(&project, &onto, &branch);
        }
        Some(wt)
    } else { None };
    let (g_proj, mut need_merge) = (Git::new(&project), true);
    let mut seat = away.as_ref().and_then(|a| a.on.clone()).unwrap_or_else(|| branch.clone());
    if already_in_onto {
        if let Some(wt) = worktree_opt.as_ref().filter(|_| !checks.is_empty()) {
            *stage = "running the checks";
            ensure!(run_checks_on(db, id, wt, &checks, check_timeout)?, "A check failed. The project folder was not touched. Its output is above and in  entomatica show {id}");
            done.push("the checks passed".into());
        }
        head = g_proj.ask(&["rev-parse", "--short", "HEAD"]).unwrap_or_default();
        if let Some(p) = &pctx {
            *stage = "pushing";
            let tip = fetch(&project, p.remote, p.theirs, p.name)?;
            ensure!(g_proj.ok(&["merge-base", &tip, &onto]), "{} and {onto} have unrelated Git histories (no shared base commit), so Finish cannot push {onto} to {}. Task #{id}'s work is already in local {onto} at {head}: run Finish locally without --push to clean up the worktree and mark it done, or reconcile {onto} and {} first.", p.name, p.name, p.name);
            if g_proj.ok(&["merge-base", "--is-ancestor", &onto, &tip]) {
                done.extend([format!("{branch} was already in {onto} at {head}"), format!("{onto} is already on {}", p.name)]);
                (to, need_merge) = (format!(", already on {}", p.name), false);
            } else if g_proj.ok(&["merge-base", "--is-ancestor", &tip, &onto]) {
                done.push(format!("{branch} was already in {onto} at {head}"));
                let retry = if worktree_opt.is_some() { RetryMode::NonFfOnly } else { RetryMode::Never };
                if let PushStep::Done(t) = p.push_or_pr(db, &tip, retry, "", done)? { (to, need_merge) = (t, false); }
            } else if worktree_opt.is_none() { (to, need_merge) = (p.behind_or_pr(db, done)?, false); }
        } else { done.push(format!("{branch} was already in {onto} at {head}")); need_merge = false; }
    }
    let record_land = |db: &Board, head: &str, done: &mut Vec<String>| -> Result<()> {
        db.record(id, "merge", &format!("{branch} into {onto} at {head}"))?;
        done.push(format!("{branch} is in {onto} at {head}"));
        Ok(())
    };
    if need_merge {
        if let Some(worktree) = worktree_opt {
            if let Some(other) = &away {
                *stage = "switching the task's folder to its own branch";
                come_home(&worktree, &branch, other)?;
                seat.clone_from(&branch);
            }
            let (mut refused, mut pushes) = (None::<String>, 0u32);
            loop {
                *stage = "merging the project's branch into the task's";
                let landed = refused.is_some();
                let mut merged = merge_in(&worktree, &onto, &onto, &branch, landed, done)?;
                let mut tip = String::new();
                if let Some(p) = &pctx { tip = fetch(&worktree, p.remote, p.theirs, p.name)?; merged |= merge_in(&worktree, &tip, p.name, &branch, landed, done)?; }
                if let Some(why) = refused.take().filter(|_| !merged) {
                    *stage = "pushing";
                    if o.pr_on_reject && is_push_reject_for_pr(&why) { if let Some(p) = &pctx { to = p.open_pr(db, &why, done)?; break; } }
                    bail!("{why}");
                }
                if !checks.is_empty() {
                    *stage = "running the checks";
                    ensure!(run_checks_on(db, id, &worktree, &checks, check_timeout)?, "A check failed. {} Its output is above and in  entomatica show {id}",
                        if landed { "What the remote added was not brought into the project folder, and nothing was pushed." } else { "The project folder was not touched." });
                    done.push("the checks passed".into());
                }
                *stage = "bringing the work into the project";
                head = forward(&project, &onto, &branch, Bringing::Finish)?.0;
                record_land(db, &head, done)?;
                let Some(p) = &pctx else { break };
                *stage = "pushing";
                pushes += 1;
                match p.push_or_pr(db, &tip, if pushes < PUSHES { RetryMode::Always } else { RetryMode::Never }, "", done)? {
                    PushStep::Done(t) => { to = t; break; }
                    PushStep::Retry(msg) => refused = Some(msg),
                }
            }
        } else {
            *stage = "bringing the work into the project";
            merge_in_project(&project, &branch, &onto)?;
            head = g_proj.ask(&["rev-parse", "--short", "HEAD"]).unwrap_or_default();
            record_land(db, &head, done)?;
            if let Some(p) = &pctx {
                *stage = "pushing";
                let tip = fetch(&project, p.remote, p.theirs, p.name)?;
                ensure!(g_proj.ok(&["merge-base", &tip, "HEAD"]), "{} and {onto} have unrelated Git histories (no shared base commit), so Finish cannot push {onto} to {}. {onto} here has the work at {head}.", p.name, p.name);
                to = if !g_proj.ok(&["merge-base", "--is-ancestor", &tip, "HEAD"]) { p.behind_or_pr(db, done)? }
                    else if let PushStep::Done(t) = p.push_or_pr(db, &tip, RetryMode::Never, ". Bring the remote's changes in with git pull, then push", done)? { t }
                    else { String::new() };
            }
        }
    }
    let cleanup = !o.keep_worktree && prune_worktree_on_finish(db);
    if cleanup {
        *stage = "removing the task's folder and branch";
        if has_folder { crate::horizon::keep_diff_stats(db, id, &folder(&project, id)); remove_worktree_resilient(&project, id, &seat, &onto, o.kill_helpers, done)?; }
        let deleted = git_out(&project, &["branch", drop_flag(&project, &branch), "--", &branch])?;
        ensure!(deleted.status.success(), "The work is in {onto} and the folder is removed. Git kept the branch {branch}\n{}", said(&deleted));
        done.push("removed its folder and branch, and pruned worktrees".into());
    } else { done.push("kept its folder and branch".into()); }
    *stage = "marking the task done";
    cleanup_recovery_refs(&project, id);
    db.change(id, "finish")?;
    db.record(id, "finish", &format!("{branch} into {onto} at {head}{to}"))?;
    let mut note = if cleanup { "Its folder and branch are removed and worktrees pruned." } else { "Its folder and branch were kept." }.to_owned();
    if let Some(other) = &away { note = format!("{note} {}.", other.note()); }
    Ok((format!("Finished #{id}. {branch} is in {onto} at {head}{to}. {note}{}", if o.push && vault_dest.is_none() { "" } else { " Nothing was pushed." }), vault_dest))
}

pub fn finish(db: &mut Board, id: u32, o: &Options) -> Result<()> {
    let _verbose = VerboseGuard::enter(o.verbose);
    home::require(db)?;
    let task = db.task(id)?;
    let pre_worktree = task.isolated.then(|| folder(&db.project, id));
    if task.isolated && task.state == "done" && !branched(&db.project, &format!("entomatica/{id}")) && !folder(&db.project, id).try_exists()? {
        bail!("Task #{id} is done, and none of its work is left to bring in");
    }
    let (mut stage, mut done) = ("checking the task", Vec::new());
    let finish_err = |db: &mut Board, stage: &str, already: &str, record: bool, err: &anyhow::Error| -> anyhow::Error {
        let text = format!("Finish stopped while {stage}: {err:#}\n{already}\n{}", crate::limits::rules::finish_next_steps(id, stage, &format!("{err:#}")).join("\n"));
        if record && db.conn().query_row("SELECT 1 FROM tasks WHERE id=?1", [id], |_| Ok(())).optional().ok().flatten().is_some() {
            let _ = db.set_fact(id, "finish", &json!({"ok": false, "at": utime::now_u64(), "stage": stage, "text": text}).to_string());
            let _ = db.record(id, "finish", &format!("stopped while {stage}"));
        }
        faults::note(db, "finish", Some(id), stage, &text);
        anyhow::anyhow!("{text}")
    };
    let _finish_lock = acquire_finish_lock(db.state_dir()).map_err(|e| finish_err(db, stage, "Nothing was changed.", false, &e))?;
    let (text, vault_dest) = match steps(db, id, o, &mut stage, &mut done) {
        Ok(ok) => ok,
        Err(e) => {
            let already = if done.is_empty() { "Nothing was changed.".into() } else { format!("Already done: {}.", done.join("; ")) };
            return Err(finish_err(db, stage, &already, true, &e));
        }
    };
    let _ = db.set_fact(id, "finish", &json!({"ok": true, "at": utime::now_u64(), "text": text}).to_string());
    println!("{text}");
    crate::horizon::capture_outcome_warn(db, id, "finished", o.verdict.as_deref(), o.evidence.as_deref(), pre_worktree.as_deref());
    // The checks of tasks finished earlier have ended by now. Without gh or a network they wait for the next time.
    let _ = crate::horizon::read_remote_checks_for_finish(db);
    context_write_back(db, id);
    if let Some(dest) = vault_dest {
        let g = Git::new(&db.project);
        let mut rec = crate::vault::VaultRecord::pending(&dest, g.ask(&["symbolic-ref", "--short", "HEAD"]).unwrap_or_default(), g.ask(&["rev-parse", "HEAD"]).unwrap_or_default(), crate::context_store::utc_now_iso());
        db.set_fact(id, "vault", &serde_json::to_string(&rec)?)?;
        let res = crate::vault::execute_upload_with(db, &dest, &mut rec, crate::vault::RunMode::Visible, &crate::context_store::utc_now_iso(), |f| db.set_fact(id, "vault", &serde_json::to_string(f)?));
        let _ = db.set_fact(id, "vault", &serde_json::to_string(&rec).unwrap_or_default());
        match res { Ok(_) => println!("{}", crate::vault::format_status(&rec)), Err(e) => eprintln!("Vault upload skipped or failed: {e:#}") }
    }
    Ok(())
}

pub(crate) fn context_write_back(db: &mut Board, id: u32) {
    if let Err(e) = home::require(db) { eprintln!("Context write-back skipped for #{id}: {e:#}"); return; }
    let Ok(Some(raw)) = db.fact(id, "context") else { return };
    let Ok(link) = serde_json::from_str::<crate::context_store::ContextLink>(&raw).map_err(|e| eprintln!("Context write-back skipped for #{id}: invalid link ({e})")) else { return };
    let Ok(task) = db.task(id) else { return };
    let summary = crate::context_store::CompletionSummary {
        task_id: id, title: task.title, branch: task.isolated.then(|| format!("entomatica/{id}")),
        target_branch: ask(&db.project, &["symbolic-ref", "--short", "HEAD"]),
        last_reply: db.turns(id, 1).ok().and_then(|t| t.into_iter().last().map(|u| u.reply)).filter(|r| !r.is_empty()),
        timestamp_utc: crate::context_store::utc_now_iso(),
    };
    match link {
        crate::context_store::ContextLink::Obsidian { folder, note, write_back: true } => {
            if let Err(e) = crate::context_store::append_obsidian_summary(&crate::context_store::ObsidianLink { folder, note }, &summary, true) { eprintln!("Obsidian write-back warning for #{id}: {e:#}"); }
        }
        crate::context_store::ContextLink::Asana { task_gid, write_back: true, .. } => {
            let sources = crate::context_store::TokenSource::default_sources();
            let Ok(tok) = crate::context_store::resolve_asana_token(&sources).map_err(|e| eprintln!("Asana write-back skipped for #{id}: {e:#}")) else { return };
            let Ok(client) = crate::context_store::AsanaClient::new(tok).map_err(|e| eprintln!("Asana write-back skipped for #{id}: {e:#}")) else { return };
            if let Err(e) = client.post_completion_note(&task_gid, &summary, true) { eprintln!("Asana write-back warning for #{id}: {e:#}"); }
        }
        _ => {}
    }
}

fn closable(db: &mut Board, id: u32) -> Result<std::result::Result<(String, PathBuf), String>> {
    let task = db.task(id)?;
    if !task.isolated { return Ok(Err("it works in the project folder itself, so it has no folder or branch of its own to remove".into())); }
    if task.state != "review" {
        return Ok(Err(format!("it is {}, and only a task in Review whose session has ended is closed this way", match task.state.as_str() {
            "starting" | "running" => "in a session", "interrupted" => "in a session that was lost and not resolved", other => other,
        })));
    }
    let all: Vec<(u32, Option<u32>, String)> = {
        let mut q = db.conn().prepare("SELECT id,parent,state FROM tasks")?;
        let rows = q.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    if let Some((below, state, _)) = crate::board::delegation::descendants(&all, id).into_iter().find(|(_, s, _)| s != "done") { return Ok(Err(format!("task #{below} below it is {state}, not done"))); }
    let (project, branch) = (db.project.clone(), format!("entomatica/{id}"));
    if !folder(&project, id).try_exists()? { return Ok(Err("its folder is not there".into())); }
    let worktree = match attached(&project, id, &branch) { Ok(w) => w, Err(e) => return Ok(Err(format!("its folder is not the task's own checkout: {e:#}"))) };
    let unclean = loose(&worktree)?;
    if !unclean.is_empty() {
        let names: Vec<&str> = unclean.iter().take(5).map(|(_, p)| p.as_str()).collect();
        return Ok(Err(format!("its folder has changes that are not committed (files git does not track count): {}{}", names.join(", "), if unclean.len() > 5 { ", ..." } else { "" })));
    }
    let onto = match ready(&project, id, &branch) { Ok(o) => o, Err(e) => return Ok(Err(format!("{e:#}").trim_end_matches('.').to_owned())) };
    if !contains(&project, &onto, &branch) { return Ok(Err(format!("its branch {branch} has commits that are not in {onto}"))); }
    Ok(Ok((onto, worktree)))
}

/// Close a worktree task whose work is already in the project's branch.
/// Adapted from `finishLanded`/`finish` in `src/board.ts` & `src/orchestrator.ts` (r-spring/entomatical 1a7e7f0, GPL v3).
pub fn close(db: &mut Board, id: u32) -> Result<String> {
    let refuse = |why: String| anyhow::anyhow!("close: nothing was changed: {why}. Finish on task #{id} is the user's");
    let _finish_lock = acquire_finish_lock(db.state_dir()).map_err(|e| refuse(format!("{e:#}")))?;
    let (onto, worktree) = match closable(db, id)? { Ok(f) => f, Err(why) => return Err(refuse(why)) };
    let (project, branch) = (db.project.clone(), format!("entomatica/{id}"));
    crate::horizon::keep_diff_stats(db, id, &worktree);
    let removed = crate::session::remove_worktree(&project, id, false)?;
    if !removed.status.success() && !clear_leftover(&project, id, &branch)? {
        return Err(refuse(format!("git kept its folder, {}\n{}", plain(&folder(&project, id)).display(), said(&removed))));
    }
    let deleted = Git::new(&project).out(&["branch", drop_flag(&project, &branch), "--", &branch])?;
    ensure!(deleted.status.success(), "close: its folder was removed, and git kept the branch {branch}. Nothing was committed or merged\n{}", said(&deleted));
    db.change(id, "finish")?;
    db.record(id, "close", &format!("{branch} was in {onto} already; its folder and branch were removed"))?;
    crate::horizon::capture_outcome_warn(db, id, "finished", None, None, Some(worktree.as_path()));
    let left = kept_empty(&folder(&project, id)).map_or_else(String::new, |n| format!(" It {n}."));
    Ok(format!("Closed #{id}: its work was in {onto} already, so only its folder and branch were removed. Nothing was committed, merged or pushed.{left}"))
}

#[cfg(test)]
mod opt_tests {
    use super::*;
    use crate::board::Fields;
    use crate::session::git;
    use std::env;

    std::thread_local! { static BEFORE_REMOVAL: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) }; }
    // Runs what a test does at the last moment before git is asked to remove a task's folder.
    pub(super) fn before_removal() {
        if let Some(act) = BEFORE_REMOVAL.with(|b| b.borrow_mut().take()) { act(); }
    }

    struct EnvGuard {
        key: &'static str,
        prev: Option<std::ffi::OsString>,
    }

    impl EnvGuard {
        fn set(key: &'static str, val: &std::ffi::OsStr) -> Self {
            let prev = env::var_os(key);
            env::set_var(key, val);
            Self { key, prev }
        }
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            match &self.prev {
                Some(v) => env::set_var(self.key, v),
                None => env::remove_var(self.key),
            }
        }
    }

    fn temp_board() -> (tempfile::TempDir, std::path::PathBuf, Board, (EnvGuard, EnvGuard)) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let project = root.join("project");
        let home = root.join("home");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&home).unwrap();
        let task_guard = EnvGuard { key: "ENTOMATICA_TASK", prev: env::var_os("ENTOMATICA_TASK") };
        env::remove_var("ENTOMATICA_TASK");
        let guard = EnvGuard::set("ENTOMATICA_HOME", home.as_os_str());
        Board::init(&project, 4).unwrap();
        let db = Board::open(&project).unwrap();
        home::trust(&db).unwrap();
        (tmp, project, db, (guard, task_guard))
    }

    #[test]
    fn options_defaults_preserve_existing_behavior() {
        let o = Options::default();
        assert!(!o.push);
        assert!(o.message.is_none());
        assert!(!o.skip_checks);
        assert!(o.timeout_secs.is_none());
        assert!(!o.stop_running);
        assert!(!o.pr_on_reject);
        assert!(!o.verbose);
        assert!(!o.kill_helpers);
        assert!(!o.keep_worktree);
    }

    #[test]
    fn prune_worktree_on_finish_defaults_true_and_respects_opt_out() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, _project, db, _env) = temp_board();
        assert!(prune_worktree_on_finish(&db));
        for raw in ["false", "FALSE", "0", "off", " Off "] {
            db.set_pref(PRUNE_WORKTREE_PREF, raw).unwrap();
            assert!(!prune_worktree_on_finish(&db), "expected false for {raw:?}");
        }
        for raw in ["true", "1", "on", ""] {
            db.set_pref(PRUNE_WORKTREE_PREF, raw).unwrap();
            assert!(prune_worktree_on_finish(&db), "expected true for {raw:?}");
        }
    }

    #[test]
    fn worktree_target_matching_respects_boundaries_and_exclusions() {
        let wt = norm_win_path(r"C:\repo\.entomatica\worktrees\1");
        assert!(matches_worktree_target(r#"node "C:\repo\.entomatica\worktrees\1\server.js""#, &wt));
        assert!(matches_worktree_target(r#"pwsh -WorkingDirectory C:/repo/.entomatica/worktrees/1"#, &wt));
        assert!(!matches_worktree_target(r#"node "C:\repo\.entomatica\worktrees\11\server.js""#, &wt));
        assert!(!matches_worktree_target(r#"node "C:\repo\.entomatica\worktrees\10""#, &wt));
        assert!(is_excluded_helper_name("Code.exe"));
        assert!(is_excluded_helper_name("Antigravity.exe"));
        assert!(is_excluded_helper_name("entomatica-codex.exe"));
        assert!(is_excluded_helper_name("entomatica-grok"));
        assert!(!is_excluded_helper_name("node.exe"));
    }

    #[test]
    fn check_timeout_pref_bounds() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, _project, db, _env) = temp_board();
        assert_eq!(check_timeout_secs(&db), None);
        for (raw, expected) in [
            ("1", Some(1)),
            (" 42 ", Some(42)),
            ("86400", Some(86_400)),
            ("0", None),
            ("86401", None),
            ("-5", None),
            ("abc", None),
            ("", None),
        ] {
            db.set_pref("ui.check_timeout_secs", raw).unwrap();
            assert_eq!(check_timeout_secs(&db), expected, "raw={raw:?}");
        }
    }

    #[test]
    fn check_timeout_kills_hung_command_and_records_failure() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        let id = db.add(Some("hung check"), true, true, &Fields::default()).unwrap();
        #[cfg(windows)]
        let hung = "Start-Sleep -Seconds 30";
        #[cfg(not(windows))]
        let hung = "sleep 30";
        let err = run_checks_on(&db, id, &project, &[hung.to_owned()], Some(1))
            .expect_err("expected timeout error");
        let msg = format!("{err:#}");
        assert!(msg.contains("timed out"), "unexpected error: {msg}");
        assert_eq!(db.fact(id, "checks.state").unwrap().as_deref(), Some("failed"));
        let results: Value =
            serde_json::from_str(&db.fact(id, "checks.results").unwrap().unwrap()).unwrap();
        assert_eq!(results["passed"], false);
        assert_eq!(results["ran"][0]["timed_out"], true);
    }

    #[test]
    fn catalogue_loads_valid_and_returns_empty_when_absent() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().canonicalize().unwrap();
        assert_eq!(load_catalogue(&project).unwrap(), Vec::new());

        let dir = project.join(".entomatica");
        fs::create_dir_all(&dir).unwrap();
        assert_eq!(load_catalogue(&project).unwrap(), Vec::new());

        let json = serde_json::json!([
            { "name": "fmt", "command": "cargo fmt --check", "description": "Check formatting" },
            { "name": "lint", "command": "cargo clippy" }
        ]);
        fs::write(dir.join("checks.json"), json.to_string()).unwrap();
        let presets = load_catalogue(&project).unwrap();
        assert_eq!(
            presets,
            vec![
                CheckPreset {
                    name: "fmt".to_owned(),
                    command: "cargo fmt --check".to_owned(),
                    description: "Check formatting".to_owned(),
                },
                CheckPreset {
                    name: "lint".to_owned(),
                    command: "cargo clippy".to_owned(),
                    description: String::new(),
                },
            ]
        );
    }

    #[test]
    fn catalogue_rejects_oversize_and_empty_fields() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().canonicalize().unwrap();
        let dir = project.join(".entomatica");
        fs::create_dir_all(&dir).unwrap();
        let file = dir.join("checks.json");

        let big = format!("[{}]", " ".repeat(MAX_CATALOGUE_BYTES as usize + 1));
        fs::write(&file, big).unwrap();
        assert!(format!("{:#}", load_catalogue(&project).unwrap_err()).contains("64 KiB"));

        fs::write(&file, r#"[{"name":"empty","command":"   "}]"#).unwrap();
        assert!(format!("{:#}", load_catalogue(&project).unwrap_err()).contains("empty command"));

        fs::write(&file, r#"[{"name":" ","command":"echo ok"}]"#).unwrap();
        assert!(format!("{:#}", load_catalogue(&project).unwrap_err()).contains("empty name"));
    }

    #[test]
    fn catalogue_rejects_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().canonicalize().unwrap();
        let dir = project.join(".entomatica");
        fs::create_dir_all(&dir).unwrap();
        let target = project.join("outside.json");
        fs::write(&target, r#"[{"name":"ext","command":"echo ok"}]"#).unwrap();
        let link = dir.join("checks.json");
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(&target, &link);
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_file(&target, &link);
        if made.is_err() {
            // Skip when Windows lacks symlink privilege for unprivileged test runners.
            return;
        }
        let err = load_catalogue(&project).expect_err("symlink must be rejected");
        assert!(format!("{err:#}").contains("symlink"), "unexpected error: {err:#}");
    }

    #[test]
    fn stop_running_requests_clean_stop_and_bails_on_timeout() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, _project, mut db, _env) = temp_board();
        let _stop_env = EnvGuard::set("ENTOMATICA_FINISH_STOP_MS", std::ffi::OsStr::new("200"));
        let id = db.add(Some("still running"), true, true, &Fields::default()).unwrap();
        let claim = db.claim(Some(id)).unwrap();
        db.listens(&claim, "terminal").unwrap();
        db.running(&claim, 12345, false).unwrap();

        let err = finish(
            &mut db,
            id,
            &Options {
                stop_running: true,
                ..Options::default()
            },
        )
        .expect_err("expected bail when running task does not stop");
        let msg = format!("{err:#}");
        assert!(msg.contains("still running"), "unexpected error: {msg}");
        assert!(db.task(id).unwrap().stopped, "ask_stop should have set stopped=1");
    }

    #[test]
    fn push_reject_classifier_guards_secret_and_non_ff() {
        assert!(is_push_reject_for_pr("remote: error: GH006: Protected branch update failed"));
        assert!(is_push_reject_for_pr("! [rejected] main -> main (non-fast-forward)"));
        assert!(is_push_reject_for_pr("! [rejected] main -> main (fetch first)"));
        assert!(!is_push_reject_for_pr("remote: error: GH013: Repository rule violations found for secret scanning"));
        assert!(!is_push_reject_for_pr("remote: error: refusing to update checked out branch (denyCurrentBranch)"));
    }

    fn git_ok(dir: &Path, args: &[&str]) -> String {
        let out = git(dir).args(args).output().unwrap();
        assert!(
            out.status.success(),
            "git {:?} in {} failed:\n{}",
            args,
            dir.display(),
            said(&out)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    fn init_git_repo(dir: &Path) {
        git_ok(dir, &["init", "-q", "-b", "main"]);
        git_ok(dir, &["config", "user.name", "Test"]);
        git_ok(dir, &["config", "user.email", "test@example.invalid"]);
        fs::write(dir.join("base.txt"), "base\n").unwrap();
        git_ok(dir, &["add", "."]);
        git_ok(dir, &["commit", "-qm", "init"]);
    }

    #[test]
    fn unrelated_histories_reported_honestly_and_already_landed_finishes_locally() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);

        // Bare remote whose `main` holds an unrelated orphan commit (like a squashed public release).
        let remote_bare = tmp.path().join("origin.git");
        git_ok(tmp.path(), &["init", "-q", "--bare", "-b", "main", remote_bare.to_str().unwrap()]);
        let orphan_src = tmp.path().join("orphan");
        fs::create_dir_all(&orphan_src).unwrap();
        git_ok(&orphan_src, &["init", "-q", "-b", "main"]);
        git_ok(&orphan_src, &["config", "user.name", "Test"]);
        git_ok(&orphan_src, &["config", "user.email", "test@example.invalid"]);
        fs::write(orphan_src.join("release.txt"), "squashed\n").unwrap();
        git_ok(&orphan_src, &["add", "."]);
        git_ok(&orphan_src, &["commit", "-qm", "Initial public release"]);
        git_ok(&orphan_src, &["remote", "add", "origin", remote_bare.to_str().unwrap()]);
        git_ok(&orphan_src, &["push", "-q", "origin", "main"]);

        git_ok(&project, &["remote", "add", "origin", remote_bare.to_str().unwrap()]);
        git_ok(&project, &["fetch", "-q", "origin", "main"]);
        git_ok(&project, &["config", "branch.main.remote", "origin"]);
        git_ok(&project, &["config", "branch.main.merge", "refs/heads/main"]);

        let id = db.add(Some("Already landed"), true, true, &Fields::default()).unwrap();
        let claim = db.claim(Some(id)).unwrap();
        let wt = crate::session::checkout(&project, &claim).unwrap();
        db.finished(&claim, Some(0)).unwrap();
        drop(claim);

        fs::write(wt.join("feature.txt"), "done\n").unwrap();
        git_ok(&wt, &["add", "."]);
        git_ok(&wt, &["commit", "-qm", "Add feature"]);
        // Land into main ahead of Finish, then advance main by one more commit.
        git_ok(&project, &["merge", "--ff-only", &format!("entomatica/{id}")]);
        fs::write(project.join("later.txt"), "later\n").unwrap();
        git_ok(&project, &["add", "."]);
        git_ok(&project, &["commit", "-qm", "Later main commit"]);
        let main_before = git_ok(&project, &["rev-parse", "main"]);

        // Push fails honestly with unrelated histories (never claiming "changed the same places").
        let err = finish(
            &mut db,
            id,
            &Options { push: true, ..Options::default() },
        )
        .expect_err("push to unrelated remote history must fail");
        let msg = format!("{err:#}");
        assert!(msg.contains("unrelated Git histories"), "unexpected error: {msg}");
        assert!(!msg.contains("changed the same places"), "misdiagnosed as conflict: {msg}");

        // Local finish succeeds via already-landed fast path without adding a junk merge commit.
        finish(&mut db, id, &Options::default()).expect("local finish should succeed");
        assert_eq!(git_ok(&project, &["rev-parse", "main"]), main_before);
        assert!(!folder(&project, id).exists(), "worktree should be removed");
        assert!(!branched(&project, &format!("entomatica/{id}")), "branch should be deleted");
        assert_eq!(db.task(id).unwrap().state, "done");
    }

    #[test]
    fn switched_branch_worktree_reports_actual_branch_and_force_discard_works() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);

        let id = db.add(Some("Switched branch"), true, true, &Fields::default()).unwrap();
        let claim = db.claim(Some(id)).unwrap();
        let wt = crate::session::checkout(&project, &claim).unwrap();
        db.finished(&claim, Some(0)).unwrap();
        drop(claim);

        git_ok(&wt, &["checkout", "-qb", "public-release"]);
        fs::write(wt.join("loose.txt"), "loose\n").unwrap();
        let err = finish(&mut db, id, &Options::default()).expect_err("loose work on another branch must stop Finish");
        let msg = format!("{err:#}");
        assert!(
            msg.contains("public-release") && msg.contains(&format!("checkout entomatica/{id}")),
            "expected actionable branch hint, got: {msg}"
        );

        // Force discard still cleans up a worktree checked out on another branch of this repo.
        crate::session::discard(&mut db, id, true).expect("discard --force should remove switched worktree");
        assert!(!folder(&project, id).exists());
        assert!(!branched(&project, &format!("entomatica/{id}")));
    }

    #[test]
    fn forward_handles_identical_untracked_file_and_blocks_differing_file() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);

        let id = db.add(Some("Handoff file"), true, true, &Fields::default()).unwrap();
        let claim = db.claim(Some(id)).unwrap();
        let wt = crate::session::checkout(&project, &claim).unwrap();
        db.finished(&claim, Some(0)).unwrap();
        drop(claim);

        fs::write(wt.join("handoff.md"), "same content\n").unwrap();
        git_ok(&wt, &["add", "."]);
        git_ok(&wt, &["commit", "-qm", "Add handoff"]);

        // Differing untracked file in project folder must still block Finish.
        fs::write(project.join("handoff.md"), "different local notes\n").unwrap();
        let err = finish(&mut db, id, &Options::default()).expect_err("differing untracked file must block");
        assert!(format!("{err:#}").contains("handoff.md"));
        assert_eq!(fs::read_to_string(project.join("handoff.md")).unwrap(), "different local notes\n");

        // Identical untracked file (even with CRLF) succeeds cleanly without data loss.
        fs::write(project.join("handoff.md"), "same content\r\n").unwrap();
        finish(&mut db, id, &Options::default()).expect("identical untracked file should finish cleanly");
        assert_eq!(db.task(id).unwrap().state, "done");
        assert_eq!(fs::read_to_string(project.join("handoff.md")).unwrap().replace("\r\n", "\n"), "same content\n");
    }

    // What `git worktree remove` leaves when a program has a file in `target` open: the root's own
    // files and git's record are gone, and the rest is there.
    fn half_removed(project: &Path, wt: &Path) {
        let record = git_ok(wt, &["rev-parse", "--absolute-git-dir"]);
        fs::remove_file(wt.join(".git")).unwrap();
        fs::remove_file(wt.join(".gitignore")).unwrap();
        fs::remove_dir_all(record.trim()).unwrap();
        assert!(!git_ok(project, &["worktree", "list"]).contains("worktrees/"));
    }

    fn landed_task(project: &Path, db: &mut Board) -> (u32, std::path::PathBuf) {
        let id = db.add(Some("Half removed"), true, true, &Fields::default()).unwrap();
        let claim = db.claim(Some(id)).unwrap();
        let wt = crate::session::checkout(project, &claim).unwrap();
        db.finished(&claim, Some(0)).unwrap();
        fs::create_dir_all(wt.join("src")).unwrap();
        fs::write(wt.join(".gitignore"), "/target/\n").unwrap();
        fs::write(wt.join("src/work.txt"), "work\n").unwrap();
        git_ok(&wt, &["add", "."]);
        git_ok(&wt, &["commit", "-qm", "Work"]);
        fs::create_dir_all(wt.join("target")).unwrap();
        fs::write(wt.join("target/built.bin"), "built").unwrap();
        git_ok(project, &["merge", "--ff-only", &format!("entomatica/{id}")]);
        (id, wt)
    }

    #[test]
    fn finish_and_resume_clear_a_half_removed_folder_the_branch_holds() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);

        // Resume makes the folder again from the branch.
        let (id, wt) = landed_task(&project, &mut db);
        half_removed(&project, &wt);
        db.change(id, "requeue").unwrap();
        let claim = db.claim(Some(id)).unwrap();
        assert_eq!(crate::session::checkout(&project, &claim).unwrap(), wt);
        db.finished(&claim, Some(0)).unwrap();
        assert!(wt.join("src/work.txt").exists() && !wt.join("target").exists());

        // Finish deletes it, also when the .git link outlived the record it names.
        let link = fs::read(wt.join(".git")).unwrap();
        half_removed(&project, &wt);
        fs::write(wt.join(".git"), link).unwrap();
        finish(&mut db, id, &Options::default()).expect("the leftover folder should not stop Finish");
        assert!(!wt.exists());
        assert_eq!(db.task(id).unwrap().state, "done");
    }

    // A task made from a pull request: its session works on that branch in the task's folder.
    fn task_on_a_pull_request(project: &Path, db: &mut Board) -> (u32, std::path::PathBuf) {
        let id = db.add(Some("Tackle PR #18"), true, true, &Fields::default()).unwrap();
        let claim = db.claim(Some(id)).unwrap();
        let wt = crate::session::checkout(project, &claim).unwrap();
        db.finished(&claim, Some(0)).unwrap();
        git_ok(&wt, &["checkout", "-q", "-b", "pr18-work"]);
        fs::write(wt.join(".gitignore"), "/index.jsonl\n").unwrap();
        fs::write(wt.join("fix.txt"), "fix\n").unwrap();
        git_ok(&wt, &["add", "."]);
        git_ok(&wt, &["commit", "-qm", "Fix the pull request"]);
        fs::write(wt.join("index.jsonl"), "made\n").unwrap();
        (id, wt)
    }

    #[test]
    fn finish_and_resume_accept_a_folder_left_on_a_pull_requests_branch() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = task_on_a_pull_request(&project, &mut db);
        let (work, main) = (git_ok(&project, &["rev-parse", "pr18-work"]), git_ok(&project, &["rev-parse", "HEAD"]));

        // Resume goes on where the session was.
        db.change(id, "requeue").unwrap();
        let claim = db.claim(Some(id)).unwrap();
        assert_eq!(crate::session::checkout(&project, &claim).unwrap(), wt);
        db.finished(&claim, Some(0)).unwrap();
        assert_eq!(git_ok(&wt, &["symbolic-ref", "--short", "HEAD"]).trim(), "pr18-work");

        // What is not committed there still stops Finish, and stays.
        fs::write(wt.join("loose.txt"), "loose\n").unwrap();
        let error = format!("{:#}", finish(&mut db, id, &Options::default()).unwrap_err());
        assert!(error.contains("'pr18-work'") && error.contains("1 uncommitted change") && error.contains("Commit what is loose"), "{error}");
        assert!(wt.join("loose.txt").exists());
        fs::remove_file(wt.join("loose.txt")).unwrap();

        finish(&mut db, id, &Options::default()).expect("a clean folder on another branch should not stop Finish");
        assert_eq!(db.task(id).unwrap().state, "done");
        assert!(!wt.exists() && !project.join("fix.txt").exists());
        assert_eq!(git_ok(&project, &["rev-parse", "pr18-work"]), work);
        assert_eq!(git_ok(&project, &["rev-parse", "HEAD"]), main);
        let said = db.fact(id, "finish").unwrap().unwrap();
        assert!(said.contains("pr18-work, which is kept and was not merged") && said.contains("on no remote"), "{said}");
    }

    #[test]
    fn finish_brings_in_the_tasks_own_commits_from_a_folder_on_another_branch() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = task_on_a_pull_request(&project, &mut db);
        fs::remove_file(wt.join("index.jsonl")).unwrap();
        git_ok(&wt, &["checkout", "-q", &format!("entomatica/{id}")]);
        fs::write(wt.join("own.txt"), "own\n").unwrap();
        git_ok(&wt, &["add", "."]);
        git_ok(&wt, &["commit", "-qm", "Own work"]);
        git_ok(&wt, &["checkout", "-q", "pr18-work"]);
        fs::write(wt.join("index.jsonl"), "made\n").unwrap();

        // Only the other branch ignores this file. It is not taken for the task's work.
        let error = format!("{:#}", finish(&mut db, id, &Options::default()).unwrap_err());
        assert!(error.contains("index.jsonl"), "{error}");
        assert_eq!(git_ok(&wt, &["symbolic-ref", "--short", "HEAD"]).trim(), "pr18-work");
        fs::remove_file(wt.join("index.jsonl")).unwrap();

        finish(&mut db, id, &Options::default()).unwrap();
        assert!(!wt.exists() && project.join("own.txt").exists() && !project.join("fix.txt").exists());
        assert!(!git_ok(&project, &["rev-parse", "pr18-work"]).trim().is_empty());
    }

    #[test]
    fn finish_never_drops_commits_that_no_branch_holds() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = task_on_a_pull_request(&project, &mut db);
        git_ok(&wt, &["checkout", "-q", "--detach"]);
        fs::write(wt.join("fix.txt"), "more\n").unwrap();
        git_ok(&wt, &["commit", "-qam", "On no branch"]);
        let error = format!("{:#}", finish(&mut db, id, &Options::default()).unwrap_err());
        assert!(error.contains("detached HEAD") && error.contains("switch -c"), "{error}");
        assert!(wt.exists());

        // At a commit that a branch holds there is nothing to lose.
        git_ok(&wt, &["checkout", "-q", "--detach", "pr18-work"]);
        finish(&mut db, id, &Options::default()).unwrap();
        assert!(!wt.exists());
    }

    #[test]
    fn a_half_removed_folder_with_unsaved_files_is_never_deleted() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = landed_task(&project, &mut db);
        half_removed(&project, &wt);

        for (name, text) in [("src/work.txt", "changed\n"), ("src/new.txt", "new\n")] {
            let before = fs::read(wt.join(name)).ok();
            fs::write(wt.join(name), text).unwrap();
            for force in [false, true] {
                let error = crate::session::discard(&mut db, id, force).unwrap_err();
                assert!(format!("{error:#}").contains(name), "{error:#}");
            }
            let error = finish(&mut db, id, &Options::default()).unwrap_err();
            assert!(format!("{error:#}").contains(name), "{error:#}");
            assert_eq!(fs::read_to_string(wt.join(name)).unwrap(), text);
            assert!(wt.join("target/built.bin").exists());
            match before {
                Some(before) => fs::write(wt.join(name), before).unwrap(),
                None => fs::remove_file(wt.join(name)).unwrap(),
            }
        }
        assert_eq!(git_ok(&project, &["status", "--porcelain", "--untracked-files=no"]).trim(), "");
    }

    // A shell whose current folder is the task's keeps that folder, and nothing in it, from going.
    #[cfg(windows)]
    #[test]
    fn finish_passes_an_empty_folder_a_shell_is_in() {
        use std::os::windows::fs::OpenOptionsExt;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = landed_task(&project, &mut db);
        let _held = fs::OpenOptions::new()
            .read(true)
            .share_mode(3)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(&wt)
            .unwrap();
        finish(&mut db, id, &Options::default()).expect("an empty folder should not stop Finish");
        assert!(wt.exists(), "the folder should have been held");
        assert_eq!(db.task(id).unwrap().state, "done");
    }

    // Git passes over a path too long for it with a warning, so it must not be taken for saved.
    #[cfg(windows)]
    #[test]
    fn finish_keeps_a_new_file_whose_path_is_too_long_for_git() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        // The setting is off by default, and one in the user's own configuration would turn it on.
        let none = project.parent().unwrap().join("no-config");
        fs::write(&none, "").unwrap();
        let _global = EnvGuard::set("GIT_CONFIG_GLOBAL", plain(&none).as_os_str());
        let _system = EnvGuard::set("GIT_CONFIG_NOSYSTEM", std::ffi::OsStr::new("1"));
        let (id, wt) = landed_task(&project, &mut db);
        let deep = wt.join("d".repeat(90)).join("e".repeat(90)).join("f".repeat(90));
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("mine.txt"), "mine").unwrap();
        assert!(loose(&wt).unwrap().is_empty(), "git should not have seen the file");
        let error = finish(&mut db, id, &Options::default()).unwrap_err();
        assert!(format!("{error:#}").contains("mine.txt"), "{error:#}");
        assert_eq!(fs::read_to_string(deep.join("mine.txt")).unwrap(), "mine");
    }

    // The failure itself: git gives up part of the way because a program has a file open.
    #[cfg(windows)]
    #[test]
    fn finish_deletes_the_rest_when_an_open_file_stopped_git() {
        use std::os::windows::fs::OpenOptionsExt;
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = landed_task(&project, &mut db);
        let open = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(wt.join("target/built.bin"))
            .unwrap();

        let error = finish(&mut db, id, &Options::default()).expect_err("the file is still open");
        assert!(format!("{error:#}").contains("still has something in it open"), "{error:#}");
        assert!(!wt.join(".git").exists(), "git should have let go of the folder");

        drop(open);
        finish(&mut db, id, &Options::default()).expect("Finish again should complete the cleanup");
        assert!(!wt.exists());
        assert_eq!(db.task(id).unwrap().state, "done");
    }

    #[test]
    fn finish_with_kill_helpers_reports_checking_stage_and_done_hint_when_no_branch() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let id = db.add(Some("Never started"), true, true, &Fields::default()).unwrap();

        let err = finish(
            &mut db,
            id,
            &Options {
                kill_helpers: true,
                ..Options::default()
            },
        )
        .expect_err("task without branch must fail Finish");
        let text = format!("{err:#}");
        assert!(text.contains("Finish stopped while checking the task:"), "{text}");
        assert!(!text.contains("ending leftover helper processes"), "{text}");
        assert!(text.contains(&format!("entomatica done {id}")), "{text}");
        assert!(!text.contains(&format!("then run  entomatica finish {id}  again")), "{text}");
    }

    #[cfg(windows)]
    #[test]
    fn finish_retries_transient_lock_on_half_removed_worktree() {
        use std::os::windows::fs::OpenOptionsExt;
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = landed_task(&project, &mut db);
        let target_file = wt.join("target/built.bin");
        let open = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&target_file)
            .unwrap();
        // Hold the file longer than one clear_leftover pass (~1.15s) so only the outer retry clears it.
        let releaser = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(1400));
            drop(open);
        });

        finish(&mut db, id, &Options::default())
            .expect("outer retry should clear a transiently locked half-removed worktree");
        releaser.join().unwrap();
        assert!(!wt.exists());
        assert_eq!(db.task(id).unwrap().state, "done");
    }

    // A task whose session has ended, in Review, with a folder of its own.
    fn ended_task(project: &Path, db: &mut Board, title: &str) -> (u32, PathBuf) {
        let id = db.add(Some(title), true, true, &Fields::default()).unwrap();
        let claim = db.claim(Some(id)).unwrap();
        let wt = crate::session::checkout(project, &claim).unwrap();
        db.finished(&claim, Some(0)).unwrap();
        (id, wt)
    }

    fn save(dir: &Path, name: &str, text: &str) {
        let file = dir.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, text).unwrap();
    }

    fn commit(dir: &Path, name: &str, text: &str) {
        save(dir, name, text);
        git_ok(dir, &["add", "-f", "--", name]);
        git_ok(dir, &["commit", "-qm", &format!("Save {name}")]);
    }

    #[test]
    fn a_file_saved_while_finish_removes_the_folder_is_kept() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = ended_task(&project, &mut db, "Saved late");
        commit(&wt, "work.txt", "work\n");
        let late = wt.join("late.txt");
        BEFORE_REMOVAL.with(|b| *b.borrow_mut() = Some(Box::new({ let late = late.clone(); move || fs::write(late, "late\n").unwrap() })));

        let error = finish(&mut db, id, &Options::default()).expect_err("a file saved meanwhile must stop the removal");
        assert_eq!(fs::read_to_string(&late).unwrap(), "late\n");
        assert!(format!("{error:#}").contains("late.txt"), "{error:#}");

        finish(&mut db, id, &Options::default()).expect("Finish again should bring the late file in");
        assert!(!wt.exists());
        assert_eq!(git_ok(&project, &["show", "main:late.txt"]), "late");
    }

    #[test]
    fn a_secret_marked_with_intent_to_add_is_not_committed() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = ended_task(&project, &mut db, "Intent to add");
        save(&wt, "work.txt", "work\n");
        save(&wt, ".env", "KEY=1\n");
        git_ok(&wt, &["add", "-N", ".env"]);

        let error = finish(&mut db, id, &Options::default()).expect_err("Finish must not commit .env");
        assert!(format!("{error:#}").contains(".env"), "{error:#}");
        let delivered = commit_loose(&wt, Bringing::Delivery, |_| "Deliver".into()).unwrap();
        assert_eq!((delivered.files, delivered.skipped), (vec!["work.txt".to_owned()], vec![".env".to_owned()]));
        assert_eq!(git_ok(&project, &["log", "--all", "--format=%h", "--", ".env"]), "");
        assert_eq!(fs::read_to_string(wt.join(".env")).unwrap(), "KEY=1\n");
    }

    // Git for Windows takes a junction for an ordinary folder and deletes what it leads to.
    #[cfg(windows)]
    #[test]
    fn a_junction_in_the_folder_goes_and_what_it_leads_to_stays() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        commit(&project, ".gitignore", "node_modules/\n");
        save(&project, "node_modules/dep/index.js", "theirs");
        let outside = project.parent().unwrap().join("assets");
        save(&outside, "logo.txt", "logo\n");
        let link = |wt: &Path, name: &str, to: &Path| {
            let made = Command::new("cmd").args(["/d", "/c", "mklink", "/J"]).arg(plain(&wt.join(name))).arg(plain(to)).output().unwrap();
            assert!(made.status.success(), "{}", said(&made));
        };
        let kept = || (fs::read_to_string(project.join("node_modules/dep/index.js")).ok(), fs::read_to_string(outside.join("logo.txt")).ok());
        let whole = (Some("theirs".to_owned()), Some("logo\n".to_owned()));

        let (id, wt) = ended_task(&project, &mut db, "Linked");
        commit(&wt, "work.txt", "work\n");
        link(&wt, "node_modules", &project.join("node_modules"));
        // One git does not ignore: its files are committed as the task's own.
        link(&wt, "assets", &outside);
        finish(&mut db, id, &Options::default()).expect("a junction should not stop Finish");
        assert!(!wt.exists());
        assert_eq!(kept(), whole, "after finish");
        assert_eq!(git_ok(&project, &["show", "main:assets/logo.txt"]), "logo");

        let (id, wt) = ended_task(&project, &mut db, "Closed");
        link(&wt, "node_modules", &project.join("node_modules"));
        close(&mut db, id).unwrap();
        assert!(!wt.exists());
        assert_eq!(kept(), whole, "after close");

        let (id, wt) = ended_task(&project, &mut db, "Discarded");
        link(&wt, "node_modules", &project.join("node_modules"));
        save(&wt, "loose.txt", "loose\n");
        crate::session::discard(&mut db, id, true).unwrap();
        assert!(!wt.exists());
        assert_eq!(kept(), whole, "after discard --force");
    }

    #[test]
    fn a_pushed_branch_behind_its_remote_copy_is_still_removed() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let bare = tmp.path().join("origin.git");
        git_ok(tmp.path(), &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()]);
        git_ok(&project, &["remote", "add", "origin", bare.to_str().unwrap()]);
        let pushed_then_more = |db: &mut Board, title: &str| {
            let (id, wt) = ended_task(&project, db, title);
            commit(&wt, &format!("{title}-a.txt"), "a\n");
            git_ok(&wt, &["push", "-q", "-u", "origin", &format!("entomatica/{id}")]);
            commit(&wt, &format!("{title}-b.txt"), "b\n");
            id
        };

        let id = pushed_then_more(&mut db, "finished");
        finish(&mut db, id, &Options::default()).expect("the work is in main, so the branch can go");
        assert!(!branched(&project, &format!("entomatica/{id}")));
        assert_eq!(db.task(id).unwrap().state, "done");

        let id = pushed_then_more(&mut db, "closed");
        git_ok(&project, &["merge", "-q", "--ff-only", &format!("entomatica/{id}")]);
        close(&mut db, id).expect("the work is in main, so the branch can go");
        assert!(!branched(&project, &format!("entomatica/{id}")));
    }

    #[test]
    fn a_git_project_inside_the_folder_is_not_committed_as_a_bare_pointer() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = ended_task(&project, &mut db, "Nested project");
        fs::create_dir_all(wt.join("app")).unwrap();
        init_git_repo(&wt.join("app"));
        let main = git_ok(&project, &["rev-parse", "main"]);

        // Loose, and then staged by the session itself.
        for staged in [false, true] {
            if staged { git_ok(&wt, &["add", "app"]); }
            let status = git_ok(&wt, &["status", "--porcelain"]);
            let error = finish(&mut db, id, &Options::default()).expect_err("only a pointer to app would be committed");
            assert!(format!("{error:#}").contains("app"), "{error:#}");
            assert_eq!(git_ok(&project, &["rev-parse", "main"]), main, "main must not claim the work");
            assert_eq!(git_ok(&wt, &["status", "--porcelain"]), status);
        }
        assert_eq!(fs::read_to_string(wt.join("app/base.txt")).unwrap(), "base\n");
    }

    #[test]
    fn a_file_staged_and_then_deleted_does_not_stop_finish() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = ended_task(&project, &mut db, "Staged then deleted");
        commit(&wt, "work.txt", "work\n");
        save(&wt, "tmp.txt", "x\n");
        git_ok(&wt, &["add", "tmp.txt"]);
        fs::remove_file(wt.join("tmp.txt")).unwrap();
        finish(&mut db, id, &Options::default()).expect("nothing is left to commit");
        assert_eq!(db.task(id).unwrap().state, "done");
    }

    #[test]
    fn a_fast_forward_only_git_setting_does_not_stop_finish() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        git_ok(&project, &["config", "merge.ff", "only"]);
        let (id, wt) = ended_task(&project, &mut db, "Main moved on");
        commit(&wt, "work.txt", "work\n");
        commit(&project, "later.txt", "later\n");
        finish(&mut db, id, &Options::default()).expect("Finish merges main into the task's branch itself");
        assert!(project.join("work.txt").exists() && project.join("later.txt").exists());

        // The same with only the branch left, which is merged in the project folder.
        let (id, wt) = ended_task(&project, &mut db, "Only the branch");
        commit(&wt, "more.txt", "more\n");
        git_ok(&project, &["worktree", "remove", "--", wt.to_str().unwrap().trim_start_matches(r"\\?\")]);
        commit(&project, "latest.txt", "latest\n");
        finish(&mut db, id, &Options::default()).expect("the branch alone should merge too");
        assert!(project.join("more.txt").exists());
    }

    #[test]
    fn an_ignored_file_in_the_project_folder_is_never_replaced() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        commit(&project, ".gitignore", "local.cfg\n");
        // With the project's branch where it was, and moved on.
        for moved in [false, true] {
            let (id, wt) = ended_task(&project, &mut db, "Adds an ignored file");
            commit(&wt, "local.cfg", "the task's\n");
            fs::write(project.join("local.cfg"), "mine\n").unwrap();
            if moved { commit(&project, "later.txt", "later\n"); }
            for folder_there in [true, false] {
                if !folder_there { git_ok(&project, &["worktree", "remove", "--", wt.to_str().unwrap().trim_start_matches(r"\\?\")]); }
                else {
                    let merged = crate::session::merge_with_review(&mut db, id, None, None);
                    assert_eq!(fs::read_to_string(project.join("local.cfg")).unwrap(), "mine\n", "merge, moved {moved}");
                    assert!(format!("{:#}", merged.unwrap_err()).contains("local.cfg"));
                }
                let finished = finish(&mut db, id, &Options::default());
                assert_eq!(fs::read_to_string(project.join("local.cfg")).unwrap(), "mine\n", "finish, moved {moved}, folder {folder_there}");
                assert!(format!("{:#}", finished.unwrap_err()).contains("local.cfg"));
            }
            assert!(!midway(&project));
        }
    }

    #[test]
    fn a_failed_commit_keeps_the_marks_on_files_kept_out_on_purpose() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        commit(&project, "config.txt", "shared\n");
        let (_, wt) = ended_task(&project, &mut db, "Kept out");
        git_ok(&wt, &["update-index", "--skip-worktree", "config.txt"]);
        save(&wt, "config.txt", "mine only\n");
        save(&wt, "work.txt", "work\n");
        let hooks_tmp = tempfile::Builder::new().prefix("ento-hook-test-").tempdir_in(env::current_exe().unwrap().parent().unwrap()).unwrap();
        let hooks = hooks_tmp.path().join("hooks");
        save(&hooks, "pre-commit", "#!/bin/sh\nexit 1\n");
        #[cfg(unix)]
        fs::set_permissions(hooks.join("pre-commit"), std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        git_ok(&project, &["config", "core.hooksPath", hooks.to_str().unwrap()]);
        let before = git_ok(&wt, &["ls-files", "-v"]);

        assert!(commit_loose(&wt, Bringing::Delivery, |_| "Deliver".into()).is_err(), "the hook should have refused");
        assert_eq!(git_ok(&wt, &["ls-files", "-v"]), before);
        fs::remove_file(hooks.join("pre-commit")).unwrap();
        let again = commit_loose(&wt, Bringing::Delivery, |_| "Deliver".into()).unwrap();
        assert_eq!(again.files, ["work.txt"]);
        assert_eq!(git_ok(&wt, &["show", "HEAD:config.txt"]), "shared");
    }

    // A program that has a file open stops git part of the way through moving the project's files.
    #[cfg(windows)]
    #[test]
    fn a_merge_an_open_file_stopped_leaves_the_project_folder_as_it_was() {
        use std::os::windows::fs::OpenOptionsExt;
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        for name in ["a.txt", "gone.txt", "z.txt"] { commit(&project, name, "before\n"); }
        // By Finish, and by merge with the project's branch where it was and moved on.
        for (by_finish, moved) in [(true, false), (false, false), (false, true)] {
            for name in ["a.txt", "gone.txt", "z.txt"] { commit(&project, name, &format!("before {by_finish} {moved}\n")); }
            let (id, wt) = ended_task(&project, &mut db, "Stopped half way");
            for name in ["a.txt", "new/deep.txt", "z.txt"] { commit(&wt, name, &format!("after {by_finish} {moved}\n")); }
            git_ok(&wt, &["rm", "-q", "gone.txt"]);
            git_ok(&wt, &["commit", "-qm", "Remove"]);
            if moved { commit(&project, "later.txt", "later\n"); }
            save(&project, "mine.txt", "loose\n");
            let (head, status) = (git_ok(&project, &["rev-parse", "HEAD"]), git_ok(&project, &["status", "--porcelain"]));
            let bring = |db: &mut Board| if by_finish { finish(db, id, &Options::default()) } else { crate::session::merge_with_review(db, id, None, None) };

            let open = fs::OpenOptions::new().read(true).share_mode(1).open(project.join("z.txt")).unwrap();
            let error = bring(&mut db).expect_err("z.txt is open");
            assert!(format!("{error:#}").contains("as it was"), "{error:#}");
            assert_eq!(git_ok(&project, &["status", "--porcelain"]), status, "finish {by_finish}, moved {moved}");
            assert_eq!(git_ok(&project, &["rev-parse", "HEAD"]), head);
            assert!(!project.join("new").exists() && project.join("gone.txt").exists());
            drop(open);

            bring(&mut db).expect("with the file closed it goes through");
            assert!(project.join("new/deep.txt").exists() && !project.join("gone.txt").exists());
            assert_eq!(fs::read_to_string(project.join("mine.txt")).unwrap(), "loose\n");
            fs::remove_dir_all(project.join("new")).unwrap();
            git_ok(&project, &["commit", "-qam", "Ready for the next"]);
        }
    }

    #[test]
    fn finish_again_after_the_checks_passed_and_the_folder_went() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        for passed in [true, false] {
            let (id, wt) = if passed { landed_task(&project, &mut db) } else {
                let (id, wt) = ended_task(&project, &mut db, "Never checked");
                commit(&wt, "unchecked.txt", "x\n");
                git_ok(&project, &["merge", "-q", "--ff-only", &format!("entomatica/{id}")]);
                (id, wt)
            };
            db.set_fact(id, "checks", r#"["exit 0"]"#).unwrap();
            if passed {
                assert!(check(&mut db, id).unwrap());
                half_removed(&project, &wt);
            } else { git_ok(&project, &["worktree", "remove", "--", &format!(".entomatica/worktrees/{id}")]); }
            let again = finish(&mut db, id, &Options::default());
            if passed {
                again.expect("its checks passed on this very commit");
                assert_eq!(db.task(id).unwrap().state, "done");
            } else { assert!(format!("{:#}", again.unwrap_err()).contains("--skip-checks")); }
        }
    }

    #[test]
    fn a_child_a_check_leaves_running_does_not_hold_finish() {
        let (_lock, dir) = (crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner()), tempfile::tempdir().unwrap());
        let leaves = if cfg!(windows) { "Start-Process -NoNewWindow ping.exe -ArgumentList '-n','40','127.0.0.1'" } else { "sleep 40 &" };
        let started = Instant::now();
        assert_eq!(run_one(leaves, dir.path(), Some(35)).unwrap().0, Some(0));
        assert!(started.elapsed() < Duration::from_secs(25), "{:?}", started.elapsed());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_check_that_times_out_takes_its_children_with_it() {
        let dir = tempfile::tempdir().unwrap();
        run_one("sleep 60 & echo $! > child; wait", dir.path(), Some(1)).expect_err("it should time out");
        let child: u32 = fs::read_to_string(dir.path().join("child")).unwrap().trim().parse().unwrap();
        let state = || fs::read_to_string(format!("/proc/{child}/stat")).ok().and_then(|t| t[t.rfind(')')? + 1..].split_whitespace().next().map(str::to_owned));
        let deadline = Instant::now() + Duration::from_secs(5);
        while state().is_some_and(|s| s != "Z") {
            assert!(Instant::now() < deadline, "the check's child is still running");
            thread::sleep(Duration::from_millis(50));
        }
    }

    #[cfg(any(windows, target_os = "linux"))]
    #[test]
    fn finish_ends_a_server_that_only_runs_in_the_folder() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = ended_task(&project, &mut db, "Left a server running");
        commit(&wt, "work.txt", "work\n");
        // Its command line does not name the folder.
        let start = |dir: &Path| {
            let mut c = if cfg!(windows) { Command::new("ping") } else { Command::new("sleep") };
            c.args(if cfg!(windows) { &["-n", "120", "127.0.0.1"][..] } else { &["120"][..] });
            program::windowless(&mut c).current_dir(plain(dir)).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()
        };
        let (mut inside, mut outside) = (start(&wt), start(&project));
        let ended = finish(&mut db, id, &Options { kill_helpers: true, ..Options::default() });
        let (inside_ended, outside_ended) = (inside.try_wait().unwrap().is_some(), outside.try_wait().unwrap().is_some());
        for c in [&mut inside, &mut outside] { let _ = c.kill(); let _ = c.wait(); }
        ended.expect("Finish should end the server and remove the folder");
        assert!(inside_ended, "the server in the task's folder was left running");
        assert!(!outside_ended, "a program outside the task's folder was ended");
        assert!(!wt.exists());
    }

    // Linux gives only the first 15 letters of a program's name.
    #[test]
    fn helpers_are_left_alone_when_linux_cuts_their_names() {
        for name in ["entomatica-claude", "entomatica-codex", "entomatica-grok", "entomatical-claude", "entomatical-codex"] {
            assert!(is_excluded_helper_name(name) && is_excluded_helper_name(&name[..15]), "{name}");
        }
        for name in ["entomatica-cla", "entomatica-clean", "node", "sleep"] { assert!(!is_excluded_helper_name(name), "{name}"); }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_helper_exclusions_and_case_sensitive_paths() {
        for name in ["alacritty", "kitty", "wezterm-gui", "gnome-terminal-server", "tmux", "zellij", "nvim", "emacs", "codium", "zed", "systemd", "dbus-daemon", "ssh-agent", "gpg-agent", "sshd", "entomatical-grok", "code-insiders", "claude", "codex", "grok", "agy"] {
            assert!(is_excluded_helper_name(name), "{name}");
        }
        assert!(is_provider_program("claude", ""));
        assert!(is_provider_program("node", "/usr/bin/node /usr/lib/node_modules/@anthropic-ai/claude-code/cli.js"));
        assert!(is_provider_program("bun", "/home/u/.bun/bin/bun /opt/@openai/codex/bin/codex.js"));
        assert!(!is_provider_program("node", "node server.js"));
        let parents = HashMap::from([(200, 100), (300, 200), (400, 1)]);
        let providers = std::collections::HashSet::from([100]);
        assert!(in_provider_tree(100, &providers, &parents));
        assert!(in_provider_tree(200, &providers, &parents));
        assert!(in_provider_tree(300, &providers, &parents));
        assert!(!in_provider_tree(400, &providers, &parents));
        assert!(matches_worktree_target("/work/Repo/.entomatica/worktrees/1", "/work/Repo/.entomatica/worktrees/1"));
        assert!(!matches_worktree_target("/work/repo/.entomatica/worktrees/1", "/work/Repo/.entomatica/worktrees/1"));
    }

    #[test]
    fn a_delivery_waits_for_finish_on_the_same_board() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let (_tmp, project, mut db, _env) = temp_board();
        init_git_repo(&project);
        let (id, wt) = ended_task(&project, &mut db, "Delivered meanwhile");
        save(&wt, "work.txt", "work\n");
        let _short = EnvGuard::set("ENTOMATICA_FINISH_LOCK_MS", OsStr::new("200"));
        let held = acquire_finish_lock(db.state_dir()).unwrap();
        let error = crate::deliver::deliver(&mut db, id, crate::board::Asked::Now).unwrap_err();
        assert!(format!("{error:#}").contains("Another Finish"), "{error:#}");
        assert_eq!(git_ok(&wt, &["status", "--porcelain"]), "?? work.txt");
        drop(held);
        crate::deliver::deliver(&mut db, id, crate::board::Asked::Now).unwrap();
        assert!(project.join("work.txt").exists());
    }
}
