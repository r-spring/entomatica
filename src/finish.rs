//! One step that brings a worktree task's work into the project and tidies up after it, with the
//! checks and the list of changes that go with it.
//!
//! The order of the steps, the test for files that look like secrets and the commit message
//! follow `src/finish.ts` (`SECRET`, `scriptedCommitMessage`, `updateLocal`)
//! and `Board.completeSteps` in `src/board.ts`. How a check is run and what
//! is kept of it follows `src/checks.ts`. Both are from r-spring/entomatical
//! `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE file). The code is new.
//! What the original did and this does not: it starts no model to resolve a conflict, never
//! stops a session, runs nothing out of sight, opens no pull request, and pushes only when the
//! user says so on the command line. Asked to push, it fetches the remote's branch first and
//! tries a refused push again, as the original's `integrate` did, with every merge made in the
//! task's folder and the project folder only ever moved forward.
use crate::board::Board;
use crate::session::{attached, branched, clear_leftover, folder, git, plain, said, settled};
use crate::{faults, home, program};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read, Write};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Push the project's branch to where it follows, after the work is in it.
    pub push: bool,
    /// The message for the commit of what was loose. Without one it is the task's title and the
    /// files that changed.
    pub message: Option<String>,
    pub skip_checks: bool,
    /// Per-check timeout in seconds (`1..=86400`). `None` uses the board pref
    /// `ui.check_timeout_secs` if set, otherwise waits without a timeout.
    pub timeout_secs: Option<u64>,
    /// Ask a running or starting task to stop cleanly and wait briefly before finishing.
    /// Never force-kills.
    pub stop_running: bool,
    /// When `push` is set and pushing the project branch is rejected (protected branch or
    /// non-fast-forward), push the task branch and open a pull request instead.
    pub pr_on_reject: bool,
    /// Print every stage, git command, exit code, stdout/stderr, and helper cleanup action.
    pub verbose: bool,
    /// Find and end leftover helper processes referencing this task's worktree before git steps
    /// and before removing the worktree. Shared relays and editors are never killed.
    pub kill_helpers: bool,
    /// Keep the task's worktree folder and branch after Finish succeeds instead of removing and
    /// pruning them. Overrides the board's `ui.prune-worktree-on-finish` setting for this run.
    pub keep_worktree: bool,
    /// Optional human review verdict (`"pass"` or `"fail"`) for LongHoriZen outcome capture.
    pub verdict: Option<String>,
    /// Optional concise review evidence for LongHoriZen outcome capture.
    pub evidence: Option<String>,
}

/// Board preference controlling whether Finish ends leftover helper processes, deletes the task's
/// worktree and merged branch, and runs `git worktree prune` after commit/merge/push succeed.
/// Defaults to on (`true`); set to `"false"`, `"0"`, or `"off"` to keep finished worktrees.
pub const PRUNE_WORKTREE_PREF: &str = "ui.prune-worktree-on-finish";

/// Whether Finish should remove and prune the task's worktree and branch after landing its work.
/// On by default unless the board preference `ui.prune-worktree-on-finish` is explicitly disabled.
pub fn prune_worktree_on_finish(db: &Board) -> bool {
    match db.pref(PRUNE_WORKTREE_PREF).ok().flatten() {
        Some(raw) => {
            let trimmed = raw.trim();
            !(trimmed.eq_ignore_ascii_case("false")
                || trimmed == "0"
                || trimmed.eq_ignore_ascii_case("off"))
        }
        None => true,
    }
}

/// A user-defined check preset loaded from `<project>/.entomatica/checks.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckPreset {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub description: String,
}

// The end of a check's output that is kept when it fails.
const KEPT: usize = 8 << 10;
const MOST_FILES: usize = 500;
const MAX_CHECK_TIMEOUT_SECS: u64 = 86_400;
const MAX_CATALOGUE_BYTES: u64 = 64 * 1024;
const DEFAULT_STOP_WAIT_MS: u64 = 30_000;
const DEFAULT_FINISH_LOCK_MS: u64 = 30_000;

pub(crate) struct FinishLock {
    _file: fs::File,
}

fn finish_lock_wait_ms() -> u64 {
    std::env::var("ENTOMATICA_FINISH_LOCK_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_FINISH_LOCK_MS)
}

pub(crate) fn acquire_finish_lock(state_dir: &Path) -> Result<FinishLock> {
    let path = state_dir.join("finish.lock");
    if let Ok(meta) = path.symlink_metadata() {
        ensure!(
            !is_symlink_or_reparse(&meta) && meta.is_file(),
            "Invalid finish lock at {}",
            plain(&path).display()
        );
    }
    let file = fs::OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open(&path)
        .with_context(|| format!("Could not open finish lock {}", plain(&path).display()))?;
    let wait_ms = finish_lock_wait_ms();
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    let mut waited = false;
    loop {
        match file.try_lock() {
            Ok(()) => {
                if waited {
                    vlog("acquired board finish lock after waiting for another Finish");
                }
                return Ok(FinishLock { _file: file });
            }
            Err(fs::TryLockError::WouldBlock) => {
                if !waited {
                    vlog("waiting for another Finish on this board to complete");
                    waited = true;
                }
                if Instant::now() >= deadline {
                    bail!(
                        "Another Finish is already running on this board (waited {wait_ms}ms). Wait for it to finish, then try again"
                    );
                }
                thread::sleep(Duration::from_millis(100));
            }
            Err(fs::TryLockError::Error(err)) => {
                return Err(err)
                    .with_context(|| format!("Could not lock {}", plain(&path).display()));
            }
        }
    }
}

std::thread_local! {
    static VERBOSE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

struct VerboseGuard(bool);

impl VerboseGuard {
    fn enter(on: bool) -> Self {
        let prev = VERBOSE.with(|flag| flag.replace(on));
        Self(prev)
    }
}

impl Drop for VerboseGuard {
    fn drop(&mut self) {
        VERBOSE.with(|flag| flag.set(self.0));
    }
}

fn verbose_on() -> bool {
    VERBOSE.with(std::cell::Cell::get)
}

fn vlog(msg: &str) {
    if !verbose_on() {
        return;
    }
    let _ = writeln!(io::stdout(), "[finish] {msg}");
    let _ = io::stdout().flush();
}

fn git_out(cwd: &Path, args: &[&str]) -> Result<std::process::Output> {
    let on = verbose_on();
    if on {
        vlog(&format!("$ git {}  (in {})", args.join(" "), plain(cwd).display()));
    }
    let out = git(cwd).args(args).output()?;
    if on {
        let code = out
            .status
            .code()
            .map_or_else(|| "signal".to_owned(), |c| c.to_string());
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        vlog(&format!("  exit {code}"));
        for line in stdout.lines() {
            vlog(&format!("  stdout: {line}"));
        }
        for line in stderr.lines() {
            vlog(&format!("  stderr: {line}"));
        }
    }
    Ok(out)
}

fn norm_win_path(raw: &str) -> String {
    raw.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase()
}

fn is_path_boundary(ch: Option<char>) -> bool {
    match ch {
        None => true,
        Some(c) => matches!(c, '/' | '\\' | '"' | '\'' | ' ' | '\t' | '\r' | '\n' | ';' | ','),
    }
}

/// Does a process command line (or cwd) reference this task's exact worktree folder, respecting a
/// trailing boundary so `worktrees/1` never matches `worktrees/11`?
fn matches_worktree_target(text: &str, worktree_norm: &str) -> bool {
    if worktree_norm.is_empty() {
        return false;
    }
    let hay = text.replace('\\', "/").to_ascii_lowercase();
    let mut from = 0;
    while let Some(rel) = hay[from..].find(worktree_norm) {
        let start = from + rel;
        let end = start + worktree_norm.len();
        let before = hay[..start].chars().next_back();
        let after = hay[end..].chars().next();
        let before_ok = match before {
            None => true,
            Some(c) => matches!(c, '"' | '\'' | ' ' | '\t' | '\r' | '\n' | '=' | ':' | ';' | ','),
        };
        if before_ok && is_path_boundary(after) {
            return true;
        }
        // Allow drive-relative or substring match only right after a valid separator; advance.
        from = end;
    }
    false
}

/// Never kill editors, terminal hosts, system processes, or shared multi-task relays.
fn is_excluded_helper_name(name: &str) -> bool {
    let base = name
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or(name)
        .to_ascii_lowercase();
    let stem = base.strip_suffix(".exe").unwrap_or(&base);
    matches!(
        stem,
        "code"
            | "code - insiders"
            | "antigravity"
            | "cursor"
            | "explorer"
            | "windowsterminal"
            | "wt"
            | "openconsole"
            | "conhost"
            | "csrss"
            | "services"
            | "svchost"
            | "wininit"
            | "lsass"
            | "entomatica"
            | "entomatica-claude"
            | "entomatica-codex"
            | "entomatica-grok"
            | "entomatical-claude"
            | "entomatical-codex"
    )
}

#[cfg(unix)]
fn unix_ancestors() -> std::collections::HashSet<u32> {
    let mut skip = std::collections::HashSet::new();
    let mut pid = std::process::id();
    while pid > 1 && skip.insert(pid) {
        #[cfg(target_os = "linux")]
        {
            let Ok(text) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
                break;
            };
            let Some(pos) = text.rfind(')') else {
                break;
            };
            let ppid = text[pos + 1..]
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            pid = ppid;
        }
        #[cfg(not(target_os = "linux"))]
        {
            break;
        }
    }
    skip
}

fn kill_pid_tree(pid: u32) {
    #[cfg(windows)]
    {
        let system = std::env::var_os("SystemRoot")
            .map(|r| std::path::PathBuf::from(r).join("System32").join("taskkill.exe"));
        let taskkill = system
            .filter(|p| p.is_file())
            .or_else(|| program::find(OsStr::new("taskkill")).ok());
        if let Some(taskkill) = taskkill {
            let mut cmd = Command::new(taskkill);
            let _ = program::windowless(&mut cmd)
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    #[cfg(unix)]
    {
        if let Ok(p) = libc::pid_t::try_from(pid) {
            unsafe {
                libc::kill(p, libc::SIGTERM);
            }
            thread::sleep(Duration::from_millis(150));
            unsafe {
                libc::kill(p, libc::SIGKILL);
            }
        }
    }
}

fn cleanup_worktree_helpers(project: &Path, id: u32, done: &mut Vec<String>) -> usize {
    let wt = plain(&folder(project, id));
    let wt_canon = wt.canonicalize().map_or_else(|_| wt.clone(), |p| plain(&p));
    let wt_norm = norm_win_path(&wt_canon.to_string_lossy());
    if wt_norm.is_empty() {
        return 0;
    }
    vlog(&format!("checking helper processes referencing {wt_norm}"));
    let mut killed = Vec::new();
    #[cfg(windows)]
    {
        let mut skip = vec![std::process::id()];
        if let Some(parent) = program::parent_id() {
            skip.push(parent);
        }
        let skip_arg = skip
            .iter()
            .map(u32::to_string)
            .collect::<Vec<_>>()
            .join(",");
        let shell = program::find(OsStr::new("pwsh"))
            .or_else(|_| program::find(OsStr::new("powershell")));
        if let Ok(shell_path) = shell {
            let script = "$ErrorActionPreference='SilentlyContinue'; \
$skip=@(); if($env:ENTOMATICA_SKIP_PIDS){$skip=$env:ENTOMATICA_SKIP_PIDS.Split(',')}; \
Get-CimInstance Win32_Process | ForEach-Object { \
$pidStr=[string]$_.ProcessId; \
if($skip -contains $pidStr){return}; \
[pscustomobject]@{pid=[int]$_.ProcessId;parent=[int]$_.ParentProcessId;name=[string]$_.Name;cmd=[string]$_.CommandLine} \
} | ConvertTo-Json -Compress";
            let mut cmd = Command::new(shell_path);
            let out = program::windowless(&mut cmd)
                .env("ENTOMATICA_SKIP_PIDS", &skip_arg)
                .args(["-NoProfile", "-NonInteractive", "-Command", script])
                .stdin(Stdio::null())
                .output();
            match out {
                Ok(out) if out.status.success() => {
                    let parsed: Value = serde_json::from_slice(&out.stdout).unwrap_or(Value::Null);
                    let rows: Vec<&Value> = match &parsed {
                        Value::Array(items) => items.iter().collect(),
                        Value::Object(_) => vec![&parsed],
                        _ => Vec::new(),
                    };
                    let mut parents = std::collections::HashMap::new();
                    for row in &rows {
                        if let (Some(pid), Some(ppid)) = (
                            row.get("pid").and_then(Value::as_u64),
                            row.get("parent").and_then(Value::as_u64),
                        ) {
                            parents.insert(pid as u32, ppid as u32);
                        }
                    }
                    let mut skip_set: std::collections::HashSet<u32> = skip.into_iter().collect();
                    let mut cur = program::parent_id();
                    while let Some(p) = cur {
                        if p <= 4 || !skip_set.insert(p) {
                            break;
                        }
                        cur = parents.get(&p).copied();
                    }
                    for row in rows {
                        let Some(pid) = row.get("pid").and_then(Value::as_u64).map(|n| n as u32) else {
                            continue;
                        };
                        if pid <= 4 || skip_set.contains(&pid) {
                            continue;
                        }
                        let name = row.get("name").and_then(Value::as_str).unwrap_or("");
                        let cmdline = row.get("cmd").and_then(Value::as_str).unwrap_or("");
                        if is_excluded_helper_name(name) {
                            continue;
                        }
                        if matches_worktree_target(cmdline, &wt_norm) {
                            vlog(&format!("ending orphan helper pid {pid} ({name}): {cmdline}"));
                            kill_pid_tree(pid);
                            killed.push(format!("{name}#{pid}"));
                        }
                    }
                }
                Ok(out) => {
                    vlog(&format!(
                        "helper scan exited {:?}: {}",
                        out.status.code(),
                        said(&out)
                    ));
                }
                Err(err) => {
                    vlog(&format!("helper scan could not run: {err}"));
                }
            }
        } else {
            vlog("helper scan skipped: PowerShell not found");
        }
    }
    #[cfg(all(unix, target_os = "linux"))]
    {
        let skip = unix_ancestors();
        if let Ok(entries) = fs::read_dir("/proc") {
            for entry in entries.flatten() {
                let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                    continue;
                };
                if skip.contains(&pid) {
                    continue;
                }
                let comm = fs::read_to_string(format!("/proc/{pid}/comm"))
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                if is_excluded_helper_name(&comm) {
                    continue;
                }
                let cmdline = fs::read(format!("/proc/{pid}/cmdline"))
                    .map(|b| String::from_utf8_lossy(&b).replace('\0', " "))
                    .unwrap_or_default();
                let cwd = fs::read_link(format!("/proc/{pid}/cwd"))
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default();
                if matches_worktree_target(&cmdline, &wt_norm)
                    || matches_worktree_target(&cwd, &wt_norm)
                {
                    vlog(&format!("ending orphan helper pid {pid} ({comm}): {cmdline}"));
                    kill_pid_tree(pid);
                    killed.push(format!("{comm}#{pid}"));
                }
            }
        }
    }
    #[cfg(all(unix, not(target_os = "linux")))]
    {
        let _ = (done, unix_ancestors);
        vlog("helper scan skipped: unsupported unix target");
    }
    if killed.is_empty() {
        vlog("no leftover worktree helper processes found");
    } else {
        done.push(format!("ended {} helper process(es): {}", killed.len(), killed.join(", ")));
    }
    killed.len()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs())
}

// What git answers, where having no answer is an answer too.
pub(crate) fn ask(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = git(cwd).args(args).output().ok()?;
    out.status.success().then(|| {
        String::from_utf8_lossy(&out.stdout)
            .trim_end_matches(['\r', '\n'])
            .to_owned()
    })
}

// Is a merge, a rebase or a pick under way in this checkout?
pub(crate) fn midway(cwd: &Path) -> bool {
    ["MERGE_HEAD", "REBASE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"]
        .iter()
        .any(|name| ask(cwd, &["rev-parse", "-q", "--verify", name]).is_some())
}

/// Does a file's name say it holds a secret? Such a file is never committed for the user.
pub fn secret_like(path: &str) -> bool {
    let path = path.replace('\\', "/").to_ascii_lowercase();
    let name = path.rsplit('/').next().unwrap_or_default();
    if [".example", ".sample", ".template"]
        .iter()
        .any(|safe| name.ends_with(safe))
    {
        return false;
    }
    let keyed = name.rsplit_once('.').is_some_and(|(stem, ending)| {
        !stem.is_empty() && matches!(ending, "pem" | "key" | "p12" | "pfx" | "keystore" | "kdbx")
    });
    let identity = ["id_rsa", "id_dsa", "id_ecdsa", "id_ed25519"]
        .iter()
        .any(|key| name == *key || name.strip_suffix(".pub") == Some(key));
    name == ".env"
        || name.starts_with(".env.")
        || keyed
        || identity
        || path == ".ssh/config"
        || path.ends_with("/.ssh/config")
        || matches!(
            name,
            "credentials"
                | ".credentials"
                | "credentials.json"
                | ".credentials.json"
                | ".git-credentials"
                | "auth.json"
                | "secrets.json"
                | "secrets.yaml"
                | "secrets.yml"
                | ".netrc"
                | ".npmrc"
                | ".pypirc"
        )
        || (name.contains("service-account") && name.ends_with(".json"))
}

// What is not committed in a checkout: git's two-letter state and the path, for each file.
pub(crate) fn loose(cwd: &Path) -> Result<Vec<(String, String)>> {
    let out = git(cwd)
        .args(["status", "--porcelain=v1", "-z", "--untracked-files=all"])
        .output()?;
    ensure!(
        out.status.success(),
        "Git could not read what has changed in {}\n{}",
        plain(cwd).display(),
        said(&out)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    let mut entries = text.split('\0');
    let mut all = Vec::new();
    while let Some(entry) = entries.next() {
        if entry.len() < 4 || !entry.is_char_boundary(3) {
            continue;
        }
        let (state, path) = entry.split_at(3);
        // A renamed file is followed by the name it had.
        if state.contains(['R', 'C']) {
            entries.next();
        }
        all.push((state[..2].to_owned(), path.to_owned()));
    }
    Ok(all)
}

/// The message for a commit of what was loose: the task's title, with " (turn N)" when a
/// delivery follows the task's Nth turn, and the files.
pub(crate) fn message(title: &str, files: &[String], turns: u32) -> String {
    let turn = if turns > 0 { format!(" (turn {turns})") } else { String::new() };
    let subject: String = title.split_whitespace().collect::<Vec<_>>().join(" ");
    let subject: String = subject.chars().take(72 - turn.chars().count()).collect();
    let subject = subject.trim_end_matches('.').trim();
    let subject = if subject.is_empty() { "Finish task" } else { subject };
    let subject = format!("{subject}{turn}");
    if files.is_empty() {
        return subject;
    }
    let shown = files.iter().take(12).cloned().collect::<Vec<_>>().join(", ");
    let more = match files.len().saturating_sub(12) {
        0 => String::new(),
        n => format!(", and {n} more"),
    };
    format!("{subject}\n\nChanged ({}): {shown}{more}", files.len())
}

/// The commands that say whether a task's work is acceptable.
pub fn commands(db: &Board, id: u32) -> Result<Vec<String>> {
    Ok(db
        .fact(id, "checks")?
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default())
}

/// The configured per-check timeout in seconds from board pref `ui.check_timeout_secs`
/// (`1..=86400`). Returns `None` when absent or invalid.
pub fn check_timeout_secs(db: &Board) -> Option<u64> {
    db.pref("ui.check_timeout_secs")
        .ok()
        .flatten()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&secs| (1..=MAX_CHECK_TIMEOUT_SECS).contains(&secs))
}

fn is_symlink_or_reparse(meta: &fs::Metadata) -> bool {
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}

/// Load user-defined check presets from `<project>/.entomatica/checks.json`.
/// Returns `Ok(vec![])` if absent. Rejects symlinks, files over 64 KiB, and empty names/commands.
/// Presets are strictly user-set and user-run only.
pub fn load_catalogue(project: &Path) -> Result<Vec<CheckPreset>> {
    let dir = project.join(".entomatica");
    let dir_meta = match fs::symlink_metadata(&dir) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(err).with_context(|| format!("Could not inspect {}", plain(&dir).display()));
        }
    };
    ensure!(
        !is_symlink_or_reparse(&dir_meta) && dir_meta.file_type().is_dir(),
        "{} must be a regular directory (not a symlink)",
        plain(&dir).display()
    );
    let path = dir.join("checks.json");
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => {
            return Err(err).with_context(|| format!("Could not inspect {}", plain(&path).display()));
        }
    };
    ensure!(
        !is_symlink_or_reparse(&meta) && meta.file_type().is_file(),
        ".entomatica/checks.json must be a regular file (not a symlink)"
    );
    let canon_dir = dir
        .canonicalize()
        .context("Could not resolve .entomatica directory")?;
    let canon_file = path
        .canonicalize()
        .context("Could not resolve .entomatica/checks.json")?;
    ensure!(
        canon_file.parent() == Some(canon_dir.as_path()),
        ".entomatica/checks.json must stay inside .entomatica"
    );
    ensure!(
        meta.len() <= MAX_CATALOGUE_BYTES,
        ".entomatica/checks.json exceeds 64 KiB limit ({} bytes)",
        meta.len()
    );
    let mut buf = Vec::new();
    fs::File::open(&path)
        .with_context(|| format!("Could not open {}", plain(&path).display()))?
        .take(MAX_CATALOGUE_BYTES + 1)
        .read_to_end(&mut buf)
        .with_context(|| format!("Could not read {}", plain(&path).display()))?;
    ensure!(
        buf.len() as u64 <= MAX_CATALOGUE_BYTES,
        ".entomatica/checks.json exceeds 64 KiB limit"
    );
    let presets: Vec<CheckPreset> =
        serde_json::from_slice(&buf).context("Invalid JSON in .entomatica/checks.json")?;
    for (idx, preset) in presets.iter().enumerate() {
        ensure!(
            !preset.name.trim().is_empty(),
            "Check preset #{} has an empty name",
            idx + 1
        );
        ensure!(
            !preset.command.trim().is_empty(),
            "Check preset '{}' has an empty command",
            preset.name.trim()
        );
    }
    Ok(presets)
}

// A check is one line for the system's own shell, found by its full path and never in the folder
// the check runs in.
fn shell(command: &str) -> Result<Command> {
    #[cfg(windows)]
    {
        let found = program::find(OsStr::new("pwsh"))
            .or_else(|_| program::find(OsStr::new("powershell")))
            .context("PowerShell was not found to run the check in")?;
        let mut shell = Command::new(found);
        shell.args(["-NoProfile", "-NonInteractive", "-Command", command]);
        Ok(shell)
    }
    #[cfg(not(windows))]
    {
        let found = program::find(OsStr::new("sh")).context("sh was not found to run the check in")?;
        let mut shell = Command::new(found);
        shell.args(["-c", command]);
        Ok(shell)
    }
}

// Run one check where the user can watch it. Its output is shown as it comes, and the end of it
// is kept. Returns its exit code, that kept end and how long it took.
fn run_one(command: &str, cwd: &Path, timeout_secs: Option<u64>) -> Result<(Option<i32>, String, f64)> {
    if let Some(secs) = timeout_secs {
        ensure!(
            (1..=MAX_CHECK_TIMEOUT_SECS).contains(&secs),
            "Check timeout must be between 1 and {MAX_CHECK_TIMEOUT_SECS} seconds (got {secs})"
        );
    }
    let started = Instant::now();
    let mut shell = shell(command)?;
    let mut child = program::windowless(&mut shell)
        .current_dir(plain(cwd))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("Could not start the check: {command}"))?;
    let kept = Arc::new(Mutex::new(Vec::<u8>::new()));
    let copy = |mut from: Box<dyn Read + Send>, errors: bool| {
        let kept = Arc::clone(&kept);
        thread::spawn(move || {
            let mut buffer = [0u8; 8192];
            loop {
                match from.read(&mut buffer) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        if errors {
                            let _ = io::stderr().write_all(&buffer[..n]);
                        } else {
                            let mut out = io::stdout();
                            let _ = out.write_all(&buffer[..n]);
                            let _ = out.flush();
                        }
                        if let Ok(mut kept) = kept.lock() {
                            kept.extend_from_slice(&buffer[..n]);
                            let over = kept.len().saturating_sub(KEPT);
                            kept.drain(..over);
                        }
                    }
                }
            }
        })
    };
    let readers: Vec<_> = [
        child.stdout.take().map(|out| copy(Box::new(out), false)),
        child.stderr.take().map(|err| copy(Box::new(err), true)),
    ]
    .into_iter()
    .flatten()
    .collect();
    let status = match timeout_secs {
        None => child.wait()?,
        Some(secs) => {
            let deadline = started + Duration::from_secs(secs);
            loop {
                if let Some(status) = child.try_wait()? {
                    break status;
                }
                if Instant::now() >= deadline {
                    program::end_tree(&mut child, false);
                    let _ = child.wait();
                    bail!("Check timed out after {secs}s: {command}");
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    };
    for reader in readers {
        let _ = reader.join();
    }
    let end = kept
        .lock()
        .map(|kept| String::from_utf8_lossy(&kept).into_owned())
        .unwrap_or_default();
    Ok((status.code(), end, started.elapsed().as_secs_f64()))
}

/// Run the given checks in `cwd` with an optional per-check timeout in seconds (`1..=86400`),
/// recording results on the board. On timeout the check process is killed and an error is returned.
pub fn run_checks_on(
    db: &Board,
    id: u32,
    cwd: &Path,
    checks: &[String],
    timeout_secs: Option<u64>,
) -> Result<bool> {
    home::require(db)?;
    // What was tested: the commit the folder was on, and whether it held work not yet committed.
    let rev = ask(cwd, &["rev-parse", "--short", "HEAD"]).filter(|rev| !rev.is_empty());
    let uncommitted = ask(cwd, &["status", "--porcelain"]).is_some_and(|said| !said.trim().is_empty());
    let mut ran = Vec::new();
    let mut failed = None;
    for (n, command) in checks.iter().enumerate() {
        println!("Check {} of {}: {command}", n + 1, checks.len());
        let started = Instant::now();
        let (code, end, seconds) = match run_one(command, cwd, timeout_secs) {
            Ok(out) => out,
            Err(err) => {
                let seconds = started.elapsed().as_secs_f64();
                let why = format!("Check {} failed: {err:#}", n + 1);
                let timed_out = format!("{err:#}").contains("timed out");
                ran.push(json!({
                    "command": command,
                    "code": Value::Null,
                    "ok": false,
                    "timed_out": timed_out,
                    "seconds": (seconds * 10.0).round() / 10.0,
                    "tail": why,
                }));
                db.set_fact(
                    id,
                    "checks.results",
                    &json!({ "at": now(), "passed": false, "of": checks.len(), "ran": ran, "rev": rev, "uncommitted": uncommitted })
                        .to_string(),
                )?;
                db.set_fact(id, "checks.state", "failed")?;
                db.record(id, "checks", &why)?;
                println!("{why}");
                return Err(err);
            }
        };
        let ok = code == Some(0);
        // What a failed check said last is what the person or the session needs to fix it.
        let tail: String = if ok {
            String::new()
        } else {
            let lines: Vec<&str> = end.lines().collect();
            lines[lines.len().saturating_sub(30)..].join("\n")
        };
        ran.push(json!({
            "command": command,
            "code": code,
            "ok": ok,
            "seconds": (seconds * 10.0).round() / 10.0,
            "tail": tail,
        }));
        if !ok {
            failed = Some(match code {
                Some(code) => format!("Check {} failed: {command} exited with {code}", n + 1),
                None => format!("Check {} failed: {command} was stopped", n + 1),
            });
            break;
        }
    }
    let passed = failed.is_none();
    db.set_fact(
        id,
        "checks.results",
        &json!({ "at": now(), "passed": passed, "of": checks.len(), "ran": ran, "rev": rev, "uncommitted": uncommitted })
            .to_string(),
    )?;
    db.set_fact(id, "checks.state", if passed { "passed" } else { "failed" })?;
    match &failed {
        None => {
            db.record(id, "checks", "passed")?;
            println!("Every check passed.");
        }
        Some(why) => {
            db.record(id, "checks", why)?;
            println!("{why}");
        }
    }
    Ok(passed)
}

/// Run task `id`'s stored checks in `folder` with an optional per-check timeout in seconds.
pub fn run_checks_with_timeout(
    db: &mut Board,
    id: u32,
    folder: &Path,
    timeout_secs: Option<u64>,
) -> Result<bool> {
    let checks = commands(db, id)?;
    ensure!(
        !checks.is_empty(),
        "Task #{id} has no checks. Give it one with  entomatica edit {id} --check \"COMMAND\""
    );
    run_checks_on(db, id, folder, &checks, timeout_secs)
}

// Where a task's work is: its own folder, or the project's.
fn place(db: &mut Board, id: u32) -> Result<std::path::PathBuf> {
    let task = db.task(id)?;
    if !task.isolated {
        return Ok(db.project.clone());
    }
    ensure!(
        folder(&db.project, id).try_exists()?,
        "Task #{id} has no folder. It has not been started, or its folder was removed"
    );
    attached(&db.project, id, &format!("entomatica/{id}"))
}

/// Run a task's checks where its work is, honoring board pref `ui.check_timeout_secs` if set.
pub fn check(db: &mut Board, id: u32) -> Result<bool> {
    let checks = commands(db, id)?;
    ensure!(
        !checks.is_empty(),
        "Task #{id} has no checks. Give it one with  entomatica edit {id} --check \"COMMAND\""
    );
    let cwd = place(db, id)?;
    let timeout = check_timeout_secs(db);
    run_checks_on(db, id, &cwd, &checks, timeout)
}

/// The files a task changed: on its branch since it left the project's branch, and not yet
/// committed where it works.
pub fn changes(db: &mut Board, id: u32) -> Result<Value> {
    let task = db.task(id)?;
    let project = db.project.clone();
    let listed = |cwd: &Path| -> Vec<Value> {
        loose(cwd)
            .unwrap_or_default()
            .into_iter()
            .take(MOST_FILES)
            .map(|(state, path)| json!({ "state": state.trim(), "path": path }))
            .collect()
    };
    if !task.isolated {
        // A task in the project folder has no branch of its own to compare. What is loose there
        // may be anybody's.
        return Ok(json!({
            "id": id,
            "isolated": false,
            "loose": listed(&project),
        }));
    }
    let branch = format!("entomatica/{id}");
    let onto = ask(&project, &["symbolic-ref", "--short", "HEAD"]);
    let has_branch = branched(&project, &branch);
    let has_folder = folder(&project, id).try_exists()?;
    let mut files = Vec::new();
    let (mut ahead, mut behind) = (0u64, 0u64);
    if let (true, Some(onto)) = (has_branch, &onto) {
        if let Some(base) = ask(&project, &["merge-base", onto, &branch]) {
            // With -z each file is: added, tab, removed, tab, path, and a zero byte.
            let counts = git(&project)
                .args(["diff", "--numstat", "--no-renames", "-z", &base, &branch])
                .output()?;
            let states = git(&project)
                .args(["diff", "--name-status", "--no-renames", "-z", &base, &branch])
                .output()?;
            let states = String::from_utf8_lossy(&states.stdout).into_owned();
            let mut state_of = std::collections::HashMap::new();
            let mut parts = states.split('\0');
            while let (Some(state), Some(path)) = (parts.next(), parts.next()) {
                state_of.insert(path.to_owned(), state.to_owned());
            }
            for entry in String::from_utf8_lossy(&counts.stdout).split('\0') {
                let mut fields = entry.splitn(3, '\t');
                let (Some(added), Some(removed), Some(path)) =
                    (fields.next(), fields.next(), fields.next())
                else {
                    continue;
                };
                files.push(json!({
                    "path": path,
                    "state": state_of.get(path).map_or("M", String::as_str),
                    // A file that is not text has no lines to count.
                    "added": added.parse::<u64>().ok(),
                    "removed": removed.parse::<u64>().ok(),
                }));
            }
        }
        if let Some(counts) = ask(
            &project,
            &["rev-list", "--left-right", "--count", &format!("{onto}...{branch}")],
        ) {
            let mut sides = counts.split_whitespace().map(|n| n.parse::<u64>().unwrap_or(0));
            behind = sides.next().unwrap_or(0);
            ahead = sides.next().unwrap_or(0);
        }
    }
    let total = files.len();
    files.truncate(MOST_FILES);
    Ok(json!({
        "id": id,
        "isolated": true,
        "branch": branch,
        "onto": onto,
        "has_branch": has_branch,
        "has_folder": has_folder,
        "ahead": ahead,
        "behind": behind,
        "files": files,
        "total": total,
        "loose": if has_folder { listed(&folder(&project, id)) } else { Vec::new() },
    }))
}

// The branch on a remote that the project's branch follows: the remote, and the branch's full
// name there.
pub(crate) fn follows(project: &Path, onto: &str) -> Result<(String, String)> {
    let remote = ask(project, &["config", "--get", &format!("branch.{onto}.remote")])
        .filter(|remote| !remote.is_empty() && remote != ".")
        .with_context(|| {
            format!("{onto} follows no branch on a remote. Set one with  git push -u REMOTE {onto}")
        })?;
    let theirs = ask(project, &["config", "--get", &format!("branch.{onto}.merge")])
        .filter(|name| name.starts_with("refs/heads/"))
        .with_context(|| format!("{onto} follows no branch on {remote}"))?;
    Ok((remote, theirs))
}

// Fetch that branch into the task's folder and return the commit it is at.
pub(crate) fn fetch(worktree: &Path, remote: &str, theirs: &str, name: &str) -> Result<String> {
    let args: Vec<&str> = if verbose_on() {
        vec!["fetch", "--", remote, theirs]
    } else {
        vec!["fetch", "-q", "--", remote, theirs]
    };
    let fetched = git_out(worktree, &args)?;
    ensure!(
        fetched.status.success(),
        "Git could not fetch {name}. Without --push, finish asks the remote for nothing\n{}",
        said(&fetched)
    );
    ask(worktree, &["rev-parse", "-q", "--verify", "FETCH_HEAD^{commit}"])
        .with_context(|| format!("Git fetched nothing for {name}"))
}

/// What came of merging a line of work into a task's branch.
pub(crate) enum Merged {
    /// The branch had it already.
    Already,
    Merged,
    /// Both changed the same places: the files, and what git said. The merge was undone.
    Clash(String, String),
    /// The two branches share no common ancestor (`refusing to merge unrelated histories`).
    UnrelatedHistories(String),
    /// Git refused the merge for a reason other than a content conflict.
    Failed(String),
}

/// Merge a line of work into the task's branch, in the task's folder. A conflict is undone, so
/// the folder is left as it was. Finish and a delivery both bring the project's branch in so.
pub(crate) fn merge(worktree: &Path, what: &str, name: &str, branch: &str) -> Result<Merged> {
    if ask(worktree, &["merge-base", "--is-ancestor", what, "HEAD"]).is_some() {
        vlog(&format!("{branch} already contains {name}"));
        return Ok(Merged::Already);
    }
    if ask(worktree, &["merge-base", what, "HEAD"]).is_none() {
        vlog(&format!("{name} and {branch} have no common merge-base (unrelated histories)"));
        return Ok(Merged::UnrelatedHistories(format!(
            "fatal: refusing to merge unrelated histories ({name} and {branch} share no common base commit)"
        )));
    }
    let msg = format!("Merge {name} into {branch}");
    let merged = git_out(worktree, &["merge", "--no-edit", "-m", &msg, what])?;
    if merged.status.success() {
        return Ok(Merged::Merged);
    }
    let clash = ask(worktree, &["diff", "--name-only", "--diff-filter=U"])
        .unwrap_or_default()
        .lines()
        .collect::<Vec<_>>()
        .join(", ");
    let out = said(&merged);
    if midway(worktree) {
        git_out(worktree, &["merge", "--abort"])?;
    }
    if out.to_ascii_lowercase().contains("unrelated histories") {
        return Ok(Merged::UnrelatedHistories(out));
    }
    if !clash.is_empty() || out.contains("CONFLICT") {
        return Ok(Merged::Clash(clash, out));
    }
    Ok(Merged::Failed(out))
}

// Finish's own merge: a clash, unrelated history, or other git error stops it in its own words.
// Returns whether there was anything to merge.
fn merge_in(
    worktree: &Path,
    what: &str,
    name: &str,
    branch: &str,
    landed: bool,
    done: &mut Vec<String>,
) -> Result<bool> {
    let shown = plain(worktree);
    let (clash, said) = match merge(worktree, what, name, branch)? {
        Merged::Already => return Ok(false),
        Merged::Merged => {
            done.push(format!("merged {name} into {branch}"));
            return Ok(true);
        }
        Merged::UnrelatedHistories(said) => {
            bail!(
                "{name} and {branch} have unrelated Git histories (no shared base commit), so Finish cannot merge or fast-forward push to {name}. Finish locally without --push, or reconcile the local and remote branches first.\n{said}"
            );
        }
        Merged::Failed(said) => {
            bail!(
                "Git could not merge {name} into {branch} in {} (not a content conflict). The project folder was not touched.\n{said}",
                shown.display()
            );
        }
        Merged::Clash(clash, said) => (clash, said),
    };
    let clash = if clash.is_empty() { String::new() } else { format!(": {clash}") };
    if landed {
        bail!(
            "{name} moved while this was under way, and it and {branch} changed the same places{clash}. The work is in the project's branch here and was not pushed. Merge {name} into {branch} in {}, then finish again\n{}",
            shown.display(),
            said
        );
    }
    bail!(
        "{name} and {branch} changed the same places{clash}. The project folder was not touched, and the task's folder is as it was. Merge {name} into {branch} in {} (the task's own session can do it), then finish again\n{}",
        shown.display(),
        said
    );
}

// Say what a push is about to send: everything the project's branch has that the remote lacks
// goes with it, whoever made it.
fn announce(project: &Path, tip: &str, onto: &str, name: &str) {
    let range = format!("{tip}..{onto}");
    let Some(list) = ask(project, &["log", "--oneline", "--no-decorate", "-n", "21", &range]) else {
        return;
    };
    let lines: Vec<&str> = list.lines().collect();
    if lines.is_empty() {
        return;
    }
    println!("Pushing to {name}:");
    for line in lines.iter().take(20) {
        println!("  {line}");
    }
    if lines.len() > 20 {
        println!("  and more");
    }
}

// Push the project's branch to the branch it follows. A refusal comes back in git's own words.
fn push(project: &Path, onto: &str, remote: &str, theirs: &str) -> Result<Result<(), String>> {
    let refspec = format!("refs/heads/{onto}:{theirs}");
    let args: Vec<&str> = if verbose_on() {
        vec!["push", "--", remote, &refspec]
    } else {
        vec!["push", "-q", "--", remote, &refspec]
    };
    let pushed = git_out(project, &args)?;
    Ok(if pushed.status.success() { Ok(()) } else { Err(said(&pushed)) })
}

// How often a push is tried before Finish gives up on a remote that keeps moving.
const PUSHES: u32 = 3;

/// Who brings a task's work into the project: Finish, or a delivery between turns. They share
/// their steps, and differ in what they do with a new file that looks like a secret and in what
/// they say.
#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Bringing {
    Finish,
    Delivery,
}

/// What a commit of the work that was loose took in, and the new files that look like secrets,
/// which a delivery leaves uncommitted where they are.
#[derive(Default)]
pub(crate) struct Committed {
    pub files: Vec<String>,
    pub skipped: Vec<String>,
}

/// The project folder can take the task's branch: it is on a branch that is not the task's, no
/// merge is under way there, and the task's branch is there. Returns the project's branch.
pub(crate) fn ready(project: &Path, id: u32, branch: &str) -> Result<String> {
    let onto = ask(project, &["symbolic-ref", "--short", "HEAD"])
        .context("The project folder is not on a branch")?;
    ensure!(
        onto != branch,
        "The project folder is on the task's own branch, {branch}"
    );
    ensure!(
        !midway(project),
        "A merge is under way in the project folder. Finish or abort it first"
    );
    ensure!(
        branched(project, branch),
        "Task #{id} has no branch. It has not been started, or its work was discarded. Mark it done with  entomatica done {id}"
    );
    Ok(onto)
}

/// Whether the project's branch has every commit of the task's branch already.
pub(crate) fn contains(project: &Path, onto: &str, branch: &str) -> bool {
    ask(project, &["merge-base", "--is-ancestor", branch, onto]).is_some()
}

// The files the index holds changes to, against the commit the folder is on, and with `added`
// only the new ones.
fn staged(worktree: &Path, added: bool) -> Result<Vec<String>> {
    let mut args = vec!["diff", "--cached", "--name-only", "--no-renames", "-z"];
    if added {
        args.push("--diff-filter=A");
    }
    let out = git(worktree).args(&args).output()?;
    ensure!(
        out.status.success(),
        "Git could not read what is staged in {}\n{}",
        plain(worktree).display(),
        said(&out)
    );
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\0')
        .filter(|path| !path.is_empty())
        .map(str::to_owned)
        .collect())
}

// Take these files out of the index again, as they are named and with no pattern in them. The
// files themselves are not touched.
fn unstage(worktree: &Path, paths: &[String]) -> Result<()> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut child = git(worktree)
        .env("GIT_LITERAL_PATHSPECS", "1")
        .args(["reset", "-q", "--pathspec-from-file=-", "--pathspec-file-nul"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some(mut input) = child.stdin.take() {
        input.write_all(paths.join("\0").as_bytes())?;
    }
    let out = child.wait_with_output()?;
    ensure!(
        out.status.success(),
        "Git could not unstage {}\n{}",
        paths.join(", "),
        said(&out)
    );
    Ok(())
}

/// True if `path` in `worktree` is a regular text file containing raw Git conflict markers.
pub(crate) fn has_conflict_markers(worktree: &Path, rel: &str) -> bool {
    let full = worktree.join(rel);
    let Ok(bytes) = fs::read(&full) else {
        return false;
    };
    if bytes.len() > 8 * 1024 * 1024 || bytes.contains(&0) {
        return false;
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut saw_start = false;
    let mut saw_sep = false;
    for line in text.lines() {
        if line.starts_with("<<<<<<< ") || line == "<<<<<<<" {
            saw_start = true;
        } else if saw_start && line == "=======" {
            saw_sep = true;
        } else if saw_start && saw_sep && (line.starts_with(">>>>>>> ") || line == ">>>>>>>") {
            return true;
        }
    }
    false
}

/// Remove any saved finish-recovery refs for task `id` once Finish succeeds.
pub(crate) fn cleanup_recovery_refs(project: &Path, id: u32) {
    let prefix = format!("refs/entomatica/finish-recovery/{id}");
    let Some(list) = ask(project, &["for-each-ref", "--format=%(refname)", &prefix]) else {
        return;
    };
    for refname in list.lines().map(str::trim).filter(|s| !s.is_empty()) {
        let _ = git(project).args(["update-ref", "-d", refname]).output();
    }
}

/// Commit what is loose in the task's folder on the task's branch. A file that still holds a
/// conflict stops it. A new file that looks like a secret stops Finish, and a delivery leaves it
/// uncommitted and names it, or stops with nothing committed when it cannot; a new file somebody
/// staged on purpose is committed as Finish would. If a delivery fails before its commit exists,
/// the index is put back as it was, so that what it staged is unstaged again and what was staged
/// before stays staged: the task's session may still be at work there.
pub(crate) fn commit_loose(
    worktree: &Path,
    how: Bringing,
    message: impl FnOnce(&[String]) -> String,
) -> Result<Committed> {
    let shown = plain(worktree);
    let non_merge_midway = ["REBASE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"]
        .iter()
        .any(|name| ask(worktree, &["rev-parse", "-q", "--verify", name]).is_some());
    let merging = ask(worktree, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_some();
    ensure!(
        !non_merge_midway && (!merging || how == Bringing::Finish),
        "A merge is under way in the task's folder, {}. Finish or abort it there first",
        shown.display()
    );
    let changed = loose(worktree)?;
    if changed.is_empty() && !merging {
        return Ok(Committed::default());
    }
    let unmerged: Vec<&str> = changed
        .iter()
        .filter(|(state, _)| matches!(state.as_str(), "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU"))
        .map(|(_, path)| path.as_str())
        .collect();
    ensure!(
        unmerged.is_empty(),
        "These files in {} still hold a conflict: {}",
        shown.display(),
        unmerged.join(", ")
    );
    if merging {
        let marked: Vec<&str> = changed
            .iter()
            .filter(|(state, path)| !state.contains('D') && has_conflict_markers(worktree, path))
            .map(|(_, path)| path.as_str())
            .collect();
        ensure!(
            marked.is_empty(),
            "These files in {} still contain conflict markers: {}",
            shown.display(),
            marked.join(", ")
        );
    }
    if how == Bringing::Finish {
        let secrets: Vec<&str> = changed
            .iter()
            .filter(|(state, path)| (state == "??" || state.starts_with('A')) && secret_like(path))
            .map(|(_, path)| path.as_str())
            .collect();
        ensure!(
            secrets.is_empty(),
            "These new files in {} look like they hold secrets, and are not committed for you: {}. Remove them, add them to .gitignore, or commit them yourself",
            shown.display(),
            secrets.join(", ")
        );
    }
    // For a delivery: the index as it is, to put back if anything fails before the commit
    // exists, and the new files somebody staged on purpose, which are committed as they are.
    let (kept, before) = if how == Bringing::Delivery {
        let tree = git(worktree).args(["write-tree"]).output()?;
        ensure!(
            tree.status.success(),
            "Git could not note what is staged in {}, so nothing was delivered\n{}",
            shown.display(),
            said(&tree)
        );
        (String::from_utf8_lossy(&tree.stdout).trim().to_owned(), staged(worktree, true)?)
    } else {
        (String::new(), Vec::new())
    };
    let made = (|| -> Result<Committed> {
        let added = git_out(worktree, &["add", "-A"])?;
        ensure!(added.status.success(), "Git could not stage the changes\n{}", said(&added));
        let mut skipped = Vec::new();
        if how == Bringing::Delivery {
            let secret = || -> Result<Vec<String>> {
                Ok(staged(worktree, true)?
                    .into_iter()
                    .filter(|path| secret_like(path) && !before.contains(path))
                    .collect())
            };
            skipped = secret()?;
            unstage(worktree, &skipped)?;
            let left = secret()?;
            ensure!(
                left.is_empty(),
                "Git could not leave out {}, which look like they hold secrets, so nothing was committed",
                left.join(", ")
            );
        }
        let files: Vec<String> = ask(worktree, &["diff", "--cached", "--name-only", "-z"])
            .unwrap_or_default()
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect();
        if files.is_empty() && !merging {
            ensure!(
                how == Bringing::Delivery,
                "Nothing could be committed: what changed in {} is inside a folder git treats as a project of its own",
                shown.display()
            );
            return Ok(Committed { files, skipped });
        }
        let committed = if merging {
            let args: Vec<&str> = if verbose_on() {
                vec!["commit", "--no-edit"]
            } else {
                vec!["commit", "-q", "--no-edit"]
            };
            git_out(worktree, &args)?
        } else {
            let text = message(&files);
            let commit_args: Vec<&str> = if verbose_on() {
                vec!["commit", "-m", text.trim()]
            } else {
                vec!["commit", "-q", "-m", text.trim()]
            };
            git_out(worktree, &commit_args)?
        };
        match how {
            Bringing::Finish => ensure!(
                committed.status.success(),
                "Git could not commit. What was staged is still staged in {}\n{}",
                shown.display(),
                said(&committed)
            ),
            Bringing::Delivery => ensure!(
                committed.status.success(),
                "Git could not commit in {}, so nothing was delivered\n{}",
                shown.display(),
                said(&committed)
            ),
        }
        Ok(Committed { files, skipped })
    })();
    // The index goes back to what it held, part-staged files and all. The files are not touched.
    if let (Err(error), Bringing::Delivery) = (&made, how) {
        let back = git(worktree).args(["read-tree", &kept]).output();
        if !back.is_ok_and(|out| out.status.success()) {
            return Err(anyhow::anyhow!(
                "{error:#}\nGit could not put back what was staged in {} before the delivery. See what is staged there with  git status",
                shown.display()
            ));
        }
    }
    made
}

fn same_repo_path(a: &str, b: &str) -> bool {
    let a = a.replace('\\', "/");
    let b = b.replace('\\', "/");
    #[cfg(windows)]
    {
        a.eq_ignore_ascii_case(&b)
    }
    #[cfg(not(windows))]
    {
        a == b
    }
}

fn normalize_crlf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// True when an untracked regular file at `rel_path` in `project` has identical content
/// (byte-for-byte, or CRLF-normalized for non-binary text) to the blob on `branch`.
/// Adapted from `matchesBlob` in `src/finish-untracked.ts`
/// (r-spring/entomatical `development/entomatica` at 1a7e7f0, GNU GPL v3).
fn untracked_matches_branch(project: &Path, branch: &str, rel_path: &str) -> bool {
    let rel = rel_path.replace('\\', "/");
    if rel.is_empty() || Path::new(&rel).is_absolute() {
        return false;
    }
    if rel
        .split('/')
        .any(|p| p.is_empty() || p == "." || p == ".." || p.eq_ignore_ascii_case(".git"))
    {
        return false;
    }
    let full = project.join(&rel);
    let Ok(meta) = fs::symlink_metadata(&full) else {
        return false;
    };
    if is_symlink_or_reparse(&meta) || !meta.is_file() {
        return false;
    }
    let Ok(root_canon) = project.canonicalize() else {
        return false;
    };
    let Ok(parent_canon) = full.parent().and_then(|p| p.canonicalize().ok()).ok_or(()) else {
        return false;
    };
    if !parent_canon.starts_with(&root_canon) {
        return false;
    }
    let spec = format!("{branch}:{rel}");
    if ask(project, &["cat-file", "-t", &spec]).as_deref() != Some("blob") {
        return false;
    }
    let Ok(blob_out) = git(project).args(["cat-file", "blob", &spec]).output() else {
        return false;
    };
    if !blob_out.status.success() {
        return false;
    }
    let Ok(disk_bytes) = fs::read(&full) else {
        return false;
    };
    if disk_bytes == blob_out.stdout {
        return true;
    }
    if !disk_bytes.contains(&0) && !blob_out.stdout.contains(&0) {
        return normalize_crlf(&disk_bytes) == normalize_crlf(&blob_out.stdout);
    }
    false
}

/// Move the project's branch up to the task's in the project folder, by a fast-forward that
/// never replaces an ignored file. Uncommitted changes there to files the task changed stop it
/// first, by name — except an untracked file whose content is identical to what the task branch
/// adds (backed up until the fast-forward succeeds, restored if anything fails). Never stashes,
/// resets, commits or discards differing work there. Returns the commit it is at, short, and how
/// many files changed.
pub(crate) fn forward(project: &Path, onto: &str, branch: &str, how: Bringing) -> Result<(String, usize)> {
    let (folder, nothing) = match how {
        Bringing::Finish => ("project folder", "the project folder was not touched"),
        Bringing::Delivery => ("main folder", "nothing was delivered"),
    };
    let names = |args: &[&str]| -> Vec<String> {
        ask(project, args)
            .unwrap_or_default()
            .split('\0')
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
            .collect()
    };
    ensure!(
        ask(project, &["symbolic-ref", "--short", "HEAD"]).as_deref() == Some(onto),
        "The {folder} is no longer on {onto}, so {nothing}"
    );
    ensure!(
        !midway(project),
        "A merge is under way in the {folder}, so {nothing}. Finish or abort it there first"
    );
    let changing = names(&["diff", "--name-only", "--no-renames", "-z", "HEAD", branch]);
    let mut overlap = Vec::new();
    let mut matching_untracked = Vec::new();
    for (state, path) in loose(project)? {
        if !changing.iter().any(|c| same_repo_path(c, &path)) {
            continue;
        }
        if how == Bringing::Finish && state == "??" && untracked_matches_branch(project, branch, &path) {
            matching_untracked.push(path);
        } else {
            overlap.push(path);
        }
    }
    ensure!(
        overlap.is_empty(),
        "The {folder} has uncommitted changes to files this task changed, so {nothing}: {}",
        overlap.join(", ")
    );
    let before = ask(project, &["rev-parse", "HEAD"]).context("The project folder has no commit")?;
    let mut backup_dir: Option<std::path::PathBuf> = None;
    let mut moved_aside: Vec<(std::path::PathBuf, std::path::PathBuf)> = Vec::new();
    if !matching_untracked.is_empty() {
        let git_dir = ask(project, &["rev-parse", "--absolute-git-dir"])
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| project.join(".git"));
        let bdir = git_dir.join(format!(
            "entomatica-finish-backup-{}-{}",
            std::process::id(),
            now()
        ));
        fs::create_dir_all(&bdir)?;
        backup_dir = Some(bdir.clone());
        for rel in &matching_untracked {
            let src = project.join(rel);
            let dst = bdir.join(rel);
            if let Some(parent) = dst.parent() {
                fs::create_dir_all(parent)?;
            }
            if let Err(err) = fs::rename(&src, &dst) {
                for (orig, saved) in moved_aside.iter().rev() {
                    let _ = fs::rename(saved, orig);
                }
                let _ = fs::remove_dir_all(&bdir);
                return Err(err).with_context(|| {
                    format!("Could not set aside identical untracked file {rel} before fast-forward")
                });
            }
            moved_aside.push((src, dst));
        }
        vlog(&format!(
            "set aside {} identical untracked file(s) in {folder} before fast-forward: {}",
            matching_untracked.len(),
            matching_untracked.join(", ")
        ));
    }
    let ff_args: Vec<&str> = if verbose_on() {
        vec!["merge", "--ff-only", "--no-overwrite-ignore", branch]
    } else {
        vec!["merge", "--ff-only", "--no-overwrite-ignore", "-q", branch]
    };
    let moved = git_out(project, &ff_args)?;
    if !moved.status.success() {
        for (orig, saved) in moved_aside.iter().rev() {
            let _ = fs::rename(saved, orig);
        }
        if let Some(bdir) = &backup_dir {
            let _ = fs::remove_dir_all(bdir);
        }
        match how {
            Bringing::Finish => bail!(
                "Git could not move {onto} up to {branch} in the project folder, which is as it was\n{}",
                said(&moved)
            ),
            Bringing::Delivery => bail!(
                "Git would not move {onto} up to {branch} in the main folder, so nothing was delivered\n{}",
                said(&moved)
            ),
        }
    }
    if let Some(bdir) = &backup_dir {
        let _ = fs::remove_dir_all(bdir);
    }
    let head = ask(project, &["rev-parse", "--short", "HEAD"]).unwrap_or_default();
    let files = names(&["diff", "--name-only", "--no-renames", "-z", &before, "HEAD"]).len();
    Ok((head, files))
}

fn stop_wait_ms() -> u64 {
    std::env::var("ENTOMATICA_FINISH_STOP_MS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .unwrap_or(DEFAULT_STOP_WAIT_MS)
}

fn stop_if_running(
    db: &mut Board,
    id: u32,
    stage: &mut &'static str,
    done: &mut Vec<String>,
) -> Result<()> {
    let state = db.task(id)?.state;
    if !matches!(state.as_str(), "starting" | "running") {
        return Ok(());
    }
    *stage = "stopping the running session";
    db.ask_stop(id)
        .with_context(|| format!("Could not ask task #{id} to stop cleanly"))?;
    let wait_ms = stop_wait_ms();
    let deadline = Instant::now() + Duration::from_millis(wait_ms);
    loop {
        let now_state = db.task(id)?.state;
        if !matches!(now_state.as_str(), "starting" | "running") {
            done.push(format!("stopped task #{id}"));
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!(
                "Task #{id} is still {now_state} after asking it to stop cleanly and waiting {wait_ms}ms. Wait for it to stop or stop it in its own window, then finish again"
            );
        }
        thread::sleep(Duration::from_millis(50));
    }
}

fn is_non_ff_rejection(why: &str) -> bool {
    let t = why.to_ascii_lowercase();
    t.contains("non-fast-forward")
        || t.contains("fetch first")
        || t.contains("tip of your current branch is behind")
}

fn is_push_reject_for_pr(why: &str) -> bool {
    crate::pr::is_protected_branch_push_error(why) || is_non_ff_rejection(why)
}

fn open_pr_on_reject(
    project: &Path,
    task_title: &str,
    branch: &str,
    remote: &str,
    theirs: &str,
    why: &str,
) -> Result<crate::pr::CreatedPr> {
    let base = theirs.strip_prefix("refs/heads/").unwrap_or(theirs).to_owned();
    let client = crate::pr::Client::detect(project, remote, None, crate::pr::Tools::default())
        .with_context(|| {
            format!("Push to {remote}/{base} was rejected and PR fallback could not detect a supported host: {why}")
        })?;
    let title = {
        let t = task_title.split_whitespace().collect::<Vec<_>>().join(" ");
        if t.is_empty() { branch.to_owned() } else { t }
    };
    let body = format!(
        "Opened automatically by Entomatica because pushing `{base}` to `{remote}` was rejected.\n\nBranch: `{branch}`"
    );
    client.create(&crate::pr::CreateOptions {
        head: branch.to_owned(),
        base: Some(base),
        title,
        body,
        draft: false,
        push: true,
    })
}

fn record_pr_fallback(
    db: &Board,
    id: u32,
    branch: &str,
    remote: &str,
    name: &str,
    pr: &crate::pr::CreatedPr,
    done: &mut Vec<String>,
) -> Result<String> {
    let term = pr.host.short_term();
    let note = if pr.existing {
        format!("opened existing {term} {} instead of direct push to {name}", pr.url)
    } else {
        format!("opened {term} {} instead of direct push to {name}", pr.url)
    };
    db.record(id, "pr", &format!("{term} {}", pr.url))?;
    done.push(format!("pushed {branch} to {remote}/{branch} and {note}"));
    Ok(format!(", and {note}"))
}

fn is_transient_remove_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    lower.contains("permission denied")
        || lower.contains("access is denied")
        || lower.contains("directory not empty")
        || lower.contains("being used by another process")
        || lower.contains("failed to delete")
        || lower.contains("ebusy")
        || lower.contains("unlink")
}

fn remove_worktree_resilient(
    project: &Path,
    id: u32,
    branch: &str,
    onto: &str,
    done: &mut Vec<String>,
) -> Result<()> {
    let wt_path = folder(project, id);
    let wt_rel = format!(".entomatica/worktrees/{id}");
    // Verify there are no uncommitted tracked/untracked files before considering `--force`
    // for gitignored/read-only artifacts that plain `worktree remove` rejects.
    let clean_worktree = wt_path.join(".git").symlink_metadata().is_ok()
        && loose(&wt_path).map(|l| l.is_empty()).unwrap_or(false);
    let killed = cleanup_worktree_helpers(project, id, done);
    if killed > 0 {
        thread::sleep(Duration::from_millis(350));
    }
    let delays_ms = [0u64, 350, 800];
    let mut last_err = String::new();
    for (attempt, delay) in delays_ms.iter().enumerate() {
        if *delay > 0 {
            vlog(&format!(
                "retrying worktree removal for #{id} (attempt {}/{}) after {delay}ms",
                attempt + 1,
                delays_ms.len()
            ));
            let again = cleanup_worktree_helpers(project, id, done);
            thread::sleep(Duration::from_millis(if again > 0 { (*delay).max(350) } else { *delay }));
        }
        let has_git_link = wt_path.join(".git").symlink_metadata().is_ok();
        if has_git_link {
            let mut removed = git_out(project, &["worktree", "remove", "--", &wt_rel])?;
            if removed.status.success() {
                last_err.clear();
                break;
            }
            let msg = said(&removed);
            if clean_worktree
                && msg
                    .to_ascii_lowercase()
                    .contains("use --force to delete it")
            {
                vlog("worktree has no uncommitted non-ignored work; retrying git worktree remove --force");
                removed = git_out(project, &["worktree", "remove", "--force", "--", &wt_rel])?;
                if removed.status.success() {
                    last_err.clear();
                    break;
                }
                last_err = said(&removed);
            } else {
                last_err = msg;
            }
        }
        // Git forgets the worktree even when it could not delete all of it, and refuses to try
        // again. The rest is deleted here; a transient lock error retries on the next attempt so
        // helper cleanup and backoff still run.
        match clear_leftover(project, id, branch) {
            Ok(true) => {
                last_err.clear();
                break;
            }
            Ok(false) => {
                if !has_git_link {
                    break;
                }
            }
            Err(err) => {
                let err_text = format!("{err:#}");
                let transient_lock = err_text.contains("could not be deleted")
                    || is_transient_remove_error(&err_text);
                if transient_lock && attempt + 1 < delays_ms.len() {
                    vlog(&format!("leftover folder still locked on attempt {}: {err_text}", attempt + 1));
                    last_err = err_text;
                    continue;
                }
                if last_err.is_empty() {
                    return Err(err).with_context(|| {
                        format!("The work is in {onto}. Git could not delete all of the task's folder. If a program has it open, close that first")
                    });
                }
                return Err(err).with_context(|| {
                    format!(
                        "The work is in {onto}. Git could not delete all of the task's folder. If a program has it open, close that first\n{last_err}\n"
                    )
                });
            }
        }
        if !is_transient_remove_error(&last_err) {
            break;
        }
    }
    if !last_err.is_empty() && wt_path.try_exists().unwrap_or(true) {
        bail!(
            "The work is in {onto}. Git kept the task's folder, {}: close what has it open, then finish again\n{}",
            plain(&wt_path).display(),
            last_err
        );
    }
    if let Ok(pruned) = git_out(project, &["worktree", "prune"]) {
        if !pruned.status.success() {
            vlog(&format!("git worktree prune warning: {}", said(&pruned)));
        }
    }
    Ok(())
}

fn steps(
    db: &mut Board,
    id: u32,
    o: &Options,
    stage: &mut &'static str,
    done: &mut Vec<String>,
) -> Result<String> {
    if o.stop_running {
        vlog(&format!("stage: stopping running session for #{id}"));
        stop_if_running(db, id, stage, done)?;
    }
    let branch = settled(db, id)?;
    let task = db.task(id)?;
    let project = db.project.clone();
    if o.kill_helpers {
        *stage = "ending leftover helper processes";
        let killed = cleanup_worktree_helpers(&project, id, done);
        if killed > 0 {
            thread::sleep(Duration::from_millis(300));
        }
        *stage = "checking the task";
    }
    let onto = ready(&project, id, &branch)?;
    vlog(&format!("branch={branch} onto={onto} project={}", plain(&project).display()));
    let checks = if o.skip_checks { Vec::new() } else { commands(db, id)? };
    let check_timeout = o.timeout_secs.or_else(|| check_timeout_secs(db));
    if !checks.is_empty() {
        home::require(db)?;
    }
    // Where a push would go is settled before anything is changed. Vault-backed boards merge locally only.
    let vault_dest = crate::vault::load_config(db)?;
    if o.push && vault_dest.is_some() {
        println!("Skipping --push because a vault destination is configured for this board.");
    }
    let upstream = if o.push && vault_dest.is_none() { Some(follows(&project, &onto)?) } else { None };
    let name = upstream.as_ref().map(|(remote, theirs)| {
        format!("{remote}/{}", theirs.trim_start_matches("refs/heads/"))
    });
    let mut head = String::new();
    let mut to = String::new();
    let wt_folder = folder(&project, id);
    let mut has_folder = wt_folder.try_exists()?;
    // An earlier Finish may have landed the work and then been kept from deleting the whole folder.
    // What it left goes now, when the branch holds all of it.
    if has_folder && contains(&project, &onto, &branch) && clear_leftover(&project, id, &branch)? {
        has_folder = false;
        done.push("cleared the folder an earlier Finish left behind".to_owned());
    }
    ensure!(
        has_folder || checks.is_empty(),
        "Task #{id} has checks and no folder to run them in. Start it once more, or finish it with --skip-checks"
    );
    let mut worktree_opt = None;
    if has_folder {
        let worktree = attached(&project, id, &branch)?;
        *stage = "committing the work";
        let given = o.message.clone().filter(|m| !m.trim().is_empty());
        let committed = commit_loose(&worktree, Bringing::Finish, |files| {
            given.unwrap_or_else(|| message(&task.title, files, 0))
        })?;
        let files = committed.files;
        if !files.is_empty() {
            done.push(format!(
                "committed {} file{} on {branch}",
                files.len(),
                if files.len() == 1 { "" } else { "s" }
            ));
        }
        worktree_opt = Some(worktree);
    }

    // Fast path: every commit on `entomatica/<id>` is already in `onto` (for instance, the session
    // already merged & fast-forwarded `main`, or an earlier Finish merged and only push/cleanup
    // remained). Avoid creating a redundant empty merge commit on `main`.
    let mut need_merge_loop = true;
    if contains(&project, &onto, &branch) {
        if let Some(worktree) = worktree_opt.as_ref() {
            if !checks.is_empty() {
                *stage = "running the checks";
                ensure!(
                    run_checks_on(db, id, worktree, &checks, check_timeout)?,
                    "A check failed. The project folder was not touched. Its output is above and in  entomatica show {id}"
                );
                done.push("the checks passed".to_owned());
            }
        }
        head = ask(&project, &["rev-parse", "--short", "HEAD"]).unwrap_or_default();
        if let (Some((remote, theirs)), Some(name)) = (&upstream, &name) {
            *stage = "pushing";
            let tip = fetch(&project, remote, theirs, name)?;
            if ask(&project, &["merge-base", &tip, &onto]).is_none() {
                bail!(
                    "{name} and {onto} have unrelated Git histories (no shared base commit), so Finish cannot push {onto} to {name}. Task #{id}'s work is already in local {onto} at {head}: run Finish locally without --push to clean up the worktree and mark it done, or reconcile {onto} and {name} first."
                );
            }
            if ask(&project, &["merge-base", "--is-ancestor", &onto, &tip]).is_some() {
                vlog(&format!("{branch} is already in {onto} at {head}, and {onto} is already on {name}"));
                done.push(format!("{branch} was already in {onto} at {head}"));
                done.push(format!("{onto} is already on {name}"));
                to = format!(", already on {name}");
                need_merge_loop = false;
            } else if ask(&project, &["merge-base", "--is-ancestor", &tip, &onto]).is_some() {
                vlog(&format!("{branch} is already in {onto} at {head}; pushing {onto} directly to {name}"));
                done.push(format!("{branch} was already in {onto} at {head}"));
                announce(&project, &tip, &onto, name);
                match push(&project, &onto, remote, theirs)? {
                    Ok(()) => {
                        done.push(format!("pushed {onto} to {name}"));
                        to = format!(", and pushed to {name}");
                        need_merge_loop = false;
                    }
                    Err(why) => {
                        if crate::pr::is_protected_branch_push_error(&why) {
                            if o.pr_on_reject {
                                let pr = open_pr_on_reject(&project, &task.title, &branch, remote, theirs, &why)?;
                                to = record_pr_fallback(db, id, &branch, remote, name, &pr, done)?;
                                need_merge_loop = false;
                            } else {
                                let s = crate::pr::protected_branch_suggestion(remote, theirs, &branch);
                                bail!("{} {onto} here has the work.\n{why}", s.text());
                            }
                        } else if worktree_opt.is_none() || !is_non_ff_rejection(&why) {
                            if o.pr_on_reject && is_push_reject_for_pr(&why) {
                                let pr = open_pr_on_reject(&project, &task.title, &branch, remote, theirs, &why)?;
                                to = record_pr_fallback(db, id, &branch, remote, name, &pr, done)?;
                                need_merge_loop = false;
                            } else {
                                bail!("{name} refused the push. {onto} here has the work, and it was not pushed\n{why}");
                            }
                        } else {
                            // Remote moved right before push: fall through to the merge+retry loop.
                            println!("{name} did not take the push. Looking at what it has now.");
                        }
                    }
                }
            } else if worktree_opt.is_none() {
                let why = format!(
                    "{name} has commits not in {onto} here. {onto} here has the work, and it was not pushed. Bring the remote's changes in with git pull, then push"
                );
                if o.pr_on_reject {
                    let pr = open_pr_on_reject(&project, &task.title, &branch, remote, theirs, &why)?;
                    to = record_pr_fallback(db, id, &branch, remote, name, &pr, done)?;
                    need_merge_loop = false;
                } else {
                    bail!("{why}");
                }
            }
            // Otherwise remote has newer commits on a shared history and we have a worktree:
            // fall through to the standard merge-in-worktree + push loop below.
        } else {
            vlog(&format!("{branch} is already in {onto} at {head}; skipping redundant merge"));
            done.push(format!("{branch} was already in {onto} at {head}"));
            need_merge_loop = false;
        }
    }

    if need_merge_loop {
        if let Some(worktree) = worktree_opt {
            // The lines of work meet in the task's folder, so that a conflict never reaches the
            // project folder. With a push asked for, what the remote has is fetched and merged there
            // too, and a push refused because somebody else pushed first is tried again.
            let mut refused: Option<String> = None;
            let mut pushes = 0;
            loop {
                *stage = "merging the project's branch into the task's";
                let landed = refused.is_some();
                let mut merged = merge_in(&worktree, &onto, &onto, &branch, landed, done)?;
                let mut tip = String::new();
                if let (Some((remote, theirs)), Some(name)) = (&upstream, &name) {
                    tip = fetch(&worktree, remote, theirs, name)?;
                    merged |= merge_in(&worktree, &tip, name, &branch, landed, done)?;
                }
                if let Some(why) = refused.take() {
                    if !merged {
                        // The remote has nothing new, so the push was not refused for being late.
                        *stage = "pushing";
                        if o.pr_on_reject && is_push_reject_for_pr(&why) {
                            if let (Some((remote, theirs)), Some(name)) = (&upstream, &name) {
                                let pr = open_pr_on_reject(&project, &task.title, &branch, remote, theirs, &why)?;
                                to = record_pr_fallback(db, id, &branch, remote, name, &pr, done)?;
                                break;
                            }
                        }
                        bail!("{why}");
                    }
                }

                if !checks.is_empty() {
                    *stage = "running the checks";
                    ensure!(
                        run_checks_on(db, id, &worktree, &checks, check_timeout)?,
                        "A check failed. {} Its output is above and in  entomatica show {id}",
                        if landed {
                            "What the remote added was not brought into the project folder, and nothing was pushed."
                        } else {
                            "The project folder was not touched."
                        }
                    );
                    done.push("the checks passed".to_owned());
                }

                *stage = "bringing the work into the project";
                head = forward(&project, &onto, &branch, Bringing::Finish)?.0;
                db.record(id, "merge", &format!("{branch} into {onto} at {head}"))?;
                done.push(format!("{branch} is in {onto} at {head}"));

                let (Some((remote, theirs)), Some(name)) = (&upstream, &name) else {
                    break;
                };
                *stage = "pushing";
                announce(&project, &tip, &onto, name);
                match push(&project, &onto, remote, theirs)? {
                    Ok(()) => {
                        done.push(format!("pushed {onto} to {name}"));
                        to = format!(", and pushed to {name}");
                        break;
                    }
                    Err(why) => {
                        if crate::pr::is_protected_branch_push_error(&why) {
                            if o.pr_on_reject {
                                let pr = open_pr_on_reject(&project, &task.title, &branch, remote, theirs, &why)?;
                                to = record_pr_fallback(db, id, &branch, remote, name, &pr, done)?;
                                break;
                            }
                            let s = crate::pr::protected_branch_suggestion(remote, theirs, &branch);
                            bail!("{} {onto} here has the work.\n{why}", s.text());
                        }
                        pushes += 1;
                        let msg = format!(
                            "{name} refused the push. {onto} here has the work, and it was not pushed\n{why}"
                        );
                        if pushes >= PUSHES {
                            if o.pr_on_reject && is_non_ff_rejection(&why) {
                                let pr = open_pr_on_reject(&project, &task.title, &branch, remote, theirs, &why)?;
                                to = record_pr_fallback(db, id, &branch, remote, name, &pr, done)?;
                                break;
                            }
                            bail!("{msg}");
                        }
                        println!("{name} did not take the push. Looking at what it has now.");
                        refused = Some(msg);
                    }
                }
            }
        } else {
            // Only the branch is left. It is merged where the project is, and a conflict is undone.
            *stage = "bringing the work into the project";
            let landed = git(&project).args(["merge", "--no-edit", &branch]).output()?;
            if !landed.status.success() {
                if midway(&project) {
                    git(&project).args(["merge", "--abort"]).output()?;
                }
                bail!(
                    "Git could not merge {branch} into {onto}. The project folder is as it was\n{}",
                    said(&landed)
                );
            }
            head = ask(&project, &["rev-parse", "--short", "HEAD"]).unwrap_or_default();
            db.record(id, "merge", &format!("{branch} into {onto} at {head}"))?;
            done.push(format!("{branch} is in {onto} at {head}"));
            if let (Some((remote, theirs)), Some(name)) = (&upstream, &name) {
                *stage = "pushing";
                let tip = fetch(&project, remote, theirs, name)?;
                if ask(&project, &["merge-base", &tip, "HEAD"]).is_none() {
                    bail!(
                        "{name} and {onto} have unrelated Git histories (no shared base commit), so Finish cannot push {onto} to {name}. {onto} here has the work at {head}."
                    );
                }
                if ask(&project, &["merge-base", "--is-ancestor", &tip, "HEAD"]).is_none() {
                    let why = format!(
                        "{name} has commits not in {onto} here. {onto} here has the work, and it was not pushed. Bring the remote's changes in with git pull, then push"
                    );
                    if o.pr_on_reject {
                        let pr = open_pr_on_reject(&project, &task.title, &branch, remote, theirs, &why)?;
                        to = record_pr_fallback(db, id, &branch, remote, name, &pr, done)?;
                    } else {
                        bail!("{why}");
                    }
                } else {
                    announce(&project, &tip, &onto, name);
                    if let Err(why) = push(&project, &onto, remote, theirs)? {
                        if o.pr_on_reject && is_push_reject_for_pr(&why) {
                            let pr = open_pr_on_reject(&project, &task.title, &branch, remote, theirs, &why)?;
                            to = record_pr_fallback(db, id, &branch, remote, name, &pr, done)?;
                        } else if crate::pr::is_protected_branch_push_error(&why) {
                            let s = crate::pr::protected_branch_suggestion(remote, theirs, &branch);
                            bail!("{} {onto} here has the work.\n{why}", s.text());
                        } else {
                            bail!(
                                "{name} refused the push. {onto} here has the work, and it was not pushed. Bring the remote's changes in with git pull, then push\n{why}"
                            );
                        }
                    } else {
                        done.push(format!("pushed {onto} to {name}"));
                        to = format!(", and pushed to {name}");
                    }
                }
            }
        }
    }

    let cleanup_worktree = !o.keep_worktree && prune_worktree_on_finish(db);
    if cleanup_worktree {
        *stage = "removing the task's folder and branch";
        if has_folder {
            remove_worktree_resilient(&project, id, &branch, &onto, done)?;
        }
        let deleted = git_out(&project, &["branch", "-d", "--", &branch])?;
        ensure!(
            deleted.status.success(),
            "The work is in {onto} and the folder is removed. Git kept the branch {branch}\n{}",
            said(&deleted)
        );
        done.push("removed its folder and branch, and pruned worktrees".to_owned());
    } else {
        vlog(&format!("keeping worktree and branch for #{id} (keep_worktree={}, pref={})", o.keep_worktree, prune_worktree_on_finish(db)));
        done.push("kept its folder and branch".to_owned());
    }

    *stage = "marking the task done";
    cleanup_recovery_refs(&project, id);
    db.change(id, "finish")?;
    db.record(id, "finish", &format!("{branch} into {onto} at {head}{to}"))?;
    let cleanup_note = if cleanup_worktree {
        "Its folder and branch are removed and worktrees pruned."
    } else {
        "Its folder and branch were kept."
    };
    Ok(format!(
        "Finished #{id}. {branch} is in {onto} at {head}{to}. {cleanup_note}{}",
        if o.push && vault_dest.is_none() { "" } else { " Nothing was pushed." }
    ))
}

/// Finish a worktree task in one step: commit what is loose in its folder, merge the project's
/// branch into the task's branch there, run its checks, bring the result into the project's
/// branch, remove the folder and branch, and mark the task done. A failure says which step it
/// stopped in and what was already done, and is kept for the task and in the record of errors.
pub fn finish(db: &mut Board, id: u32, o: &Options) -> Result<()> {
    let _verbose = VerboseGuard::enter(o.verbose);
    vlog(&format!(
        "starting finish for #{id} (push={}, stop={}, kill_helpers={}, skip_checks={})",
        o.push, o.stop_running, o.kill_helpers, o.skip_checks
    ));
    // Asked twice, the second time changes nothing and leaves what the first one recorded.
    let task = db.task(id)?;
    let pre_worktree = task.isolated.then(|| folder(&db.project, id));
    if task.isolated
        && task.state == "done"
        && !branched(&db.project, &format!("entomatica/{id}"))
        && !folder(&db.project, id).try_exists()?
    {
        bail!("Task #{id} is done, and none of its work is left to bring in");
    }
    let mut stage = "checking the task";
    let mut done = Vec::new();
    let _finish_lock = match acquire_finish_lock(db.state_dir()) {
        Ok(lock) => lock,
        Err(error) => {
            let next = crate::limits::rules::finish_next_steps(id, stage, &format!("{error:#}")).join("\n");
            let text = format!("Finish stopped while {stage}: {error:#}\nNothing was changed.\n{next}");
            faults::note(db, "finish", Some(id), stage, &text);
            bail!("{text}");
        }
    };
    match steps(db, id, o, &mut stage, &mut done) {
        Ok(text) => {
            let _ = db.set_fact(
                id,
                "finish",
                &json!({ "ok": true, "at": now(), "text": text }).to_string(),
            );
            println!("{text}");
            // Opt-in LongHoriZen outcome capture: warn only, never fail Finish.
            crate::horizon::capture_outcome_warn(
                db,
                id,
                "finished",
                o.verdict.as_deref(),
                o.evidence.as_deref(),
                pre_worktree.as_deref(),
            );
            // Opt-in context write-back (F85 Obsidian, F64 Asana): warn only, never fail Finish.
            context_write_back(db, id);
            // F125 encrypted vault upload when configured on a trusted board.
            match crate::vault::load_config(db) {
                Ok(Some(dest)) => {
                    let onto = ask(&db.project, &["symbolic-ref", "--short", "HEAD"]).unwrap_or_default();
                    let head = ask(&db.project, &["rev-parse", "HEAD"]).unwrap_or_default();
                    let mut rec = crate::vault::VaultRecord::pending(
                        &dest,
                        &onto,
                        &head,
                        &crate::context_store::utc_now_iso(),
                    );
                    if let Err(err) = db.set_fact(id, "vault", &serde_json::to_string(&rec)?) {
                        eprintln!("Vault upload skipped: could not record pending state: {err:#}");
                        return Err(err);
                    }
                    let upload_result = crate::vault::execute_upload_with(
                        db,
                        &dest,
                        &mut rec,
                        crate::vault::RunMode::Visible,
                        &crate::context_store::utc_now_iso(),
                        |in_flight| db.set_fact(id, "vault", &serde_json::to_string(in_flight)?),
                    );
                    let _ = db.set_fact(id, "vault", &serde_json::to_string(&rec).unwrap_or_default());
                    match upload_result {
                        Ok(_) => println!("{}", crate::vault::format_status(&rec)),
                        Err(err) => eprintln!("Vault upload skipped or failed: {err:#}"),
                    }
                }
                Ok(None) => {}
                Err(err) => {
                    bail!("Finish merged locally, but vault configuration is invalid: {err:#}");
                }
            }
            Ok(())
        }
        Err(error) => {
            let already = if done.is_empty() {
                "Nothing was changed.".to_owned()
            } else {
                format!("Already done: {}.", done.join("; "))
            };
            let next = crate::limits::rules::finish_next_steps(id, stage, &format!("{error:#}")).join("\n");
            let text = format!("Finish stopped while {stage}: {error:#}\n{already}\n{next}");
            // A task that does not exist has nowhere to keep this.
            if db.task(id).is_ok() {
                let _ = db.set_fact(
                    id,
                    "finish",
                    &json!({ "ok": false, "at": now(), "stage": stage, "text": text }).to_string(),
                );
                let _ = db.record(id, "finish", &format!("stopped while {stage}"));
            }
            faults::note(db, "finish", Some(id), stage, &text);
            bail!("{text}")
        }
    }
}

/// Opt-in completion write-back for linked Obsidian notes (F85) or Asana tasks (F64).
/// Failures warn and never block Finish or Done.
pub(crate) fn context_write_back(db: &mut Board, id: u32) {
    let raw = match db.fact(id, "context") {
        Ok(Some(v)) => v,
        _ => return,
    };
    let link: crate::context_store::ContextLink = match serde_json::from_str(&raw) {
        Ok(l) => l,
        Err(err) => {
            eprintln!("Context write-back skipped for #{id}: invalid link ({err})");
            return;
        }
    };
    let task = match db.task(id) {
        Ok(t) => t,
        Err(_) => return,
    };
    let last_reply = db
        .turns(id, 1)
        .ok()
        .and_then(|turns| turns.into_iter().last().map(|u| u.reply))
        .filter(|r| !r.is_empty());
    let branch = task.isolated.then(|| format!("entomatica/{id}"));
    let target_branch = ask(&db.project, &["symbolic-ref", "--short", "HEAD"]);
    let summary = crate::context_store::CompletionSummary {
        task_id: id,
        title: task.title,
        branch,
        target_branch,
        last_reply,
        timestamp_utc: crate::context_store::utc_now_iso(),
    };
    match link {
        crate::context_store::ContextLink::Obsidian { folder, note, write_back } => {
            if !write_back {
                return;
            }
            let obs = crate::context_store::ObsidianLink { folder, note };
            if let Err(err) = crate::context_store::append_obsidian_summary(&obs, &summary, true) {
                eprintln!("Obsidian write-back warning for #{id}: {err:#}");
            }
        }
        crate::context_store::ContextLink::Asana { task_gid, write_back, .. } => {
            if !write_back {
                return;
            }
            let sources = [
                crate::context_store::TokenSource::default_env(),
                crate::context_store::TokenSource::secret_get("ASANA_TOKEN"),
            ];
            let token = match crate::context_store::resolve_asana_token(&sources) {
                Ok(t) => t,
                Err(err) => {
                    eprintln!("Asana write-back skipped for #{id}: {err:#}");
                    return;
                }
            };
            let client = match crate::context_store::AsanaClient::new(token) {
                Ok(c) => c,
                Err(err) => {
                    eprintln!("Asana write-back skipped for #{id}: {err:#}");
                    return;
                }
            };
            if let Err(err) = client.post_completion_note(&task_gid, &summary, true) {
                eprintln!("Asana write-back warning for #{id}: {err:#}");
            }
        }
    }
}

// Why a task cannot be closed, or None when it can: the conditions in the order they are asked.
// Returns the project's branch and the task's folder when it can.
fn closable(db: &mut Board, id: u32) -> Result<std::result::Result<(String, std::path::PathBuf), String>> {
    let task = db.task(id)?;
    if !task.isolated {
        return Ok(Err("it works in the project folder itself, so it has no folder or branch of its own to remove".to_owned()));
    }
    if task.state != "review" {
        return Ok(Err(format!(
            "it is {}, and only a task in Review whose session has ended is closed this way",
            match task.state.as_str() {
                "starting" | "running" => "in a session",
                "interrupted" => "in a session that was lost and not resolved",
                other => other,
            }
        )));
    }
    let all: Vec<(u32, Option<u32>, String)> = db
        .snapshot()?
        .tasks
        .iter()
        .map(|t| (t.id, t.parent, t.state.clone()))
        .collect();
    if let Some((below, state, _)) = crate::board::delegation::descendants(&all, id)
        .into_iter()
        .find(|(_, state, _)| state != "done")
    {
        return Ok(Err(format!("task #{below} below it is {state}, not done")));
    }
    let project = db.project.clone();
    let branch = format!("entomatica/{id}");
    if !folder(&project, id).try_exists()? {
        return Ok(Err("its folder is not there".to_owned()));
    }
    let worktree = match attached(&project, id, &branch) {
        Ok(worktree) => worktree,
        Err(error) => return Ok(Err(format!("its folder is not the task's own checkout: {error:#}"))),
    };
    let unclean = loose(&worktree)?;
    if !unclean.is_empty() {
        let names: Vec<&str> = unclean.iter().take(5).map(|(_, path)| path.as_str()).collect();
        return Ok(Err(format!(
            "its folder has changes that are not committed (files git does not track count): {}{}",
            names.join(", "),
            if unclean.len() > 5 { ", ..." } else { "" }
        )));
    }
    let onto = match ready(&project, id, &branch) {
        Ok(onto) => onto,
        Err(error) => return Ok(Err(format!("{error:#}").trim_end_matches('.').to_owned())),
    };
    if !contains(&project, &onto, &branch) {
        return Ok(Err(format!("its branch {branch} has commits that are not in {onto}")));
    }
    Ok(Ok((onto, worktree)))
}

/// Close a worktree task whose work is in the project's branch already: remove its folder and its
/// branch and mark it done. It is Finish's case of work merged already and nothing else: it never
/// commits, merges or pushes, and it never changes the project's folder. Each condition that fails
/// is named, and nothing is changed. Returns what to print.
///
/// The conditions follow `finishLanded` and the `finish` refusals of
/// `src/board.ts` and `src/orchestrator.ts` (r-spring/entomatical
/// `development/entomatica` at 1a7e7f0, GNU GPL version 3). Changed: the work need be in the
/// project's branch only, not on a remote as well; a task whose folder is gone is refused.
pub fn close(db: &mut Board, id: u32) -> Result<String> {
    let refuse = |why: String| anyhow::anyhow!("close: nothing was changed: {why}. Finish on task #{id} is the user's");
    let (onto, worktree) = match closable(db, id)? {
        Ok(found) => found,
        Err(why) => return Err(refuse(why)),
    };
    let pre_worktree = Some(worktree);
    let project = db.project.clone();
    let branch = format!("entomatica/{id}");
    cleanup_worktree_helpers(&project, id, &mut Vec::new());
    // Without --force, git keeps a folder that something was written into since the look above,
    // and the branch then stays as well.
    let removed = git(&project)
        .args(["worktree", "remove", "--"])
        .arg(format!(".entomatica/worktrees/{id}"))
        .output()?;
    if !removed.status.success() && !clear_leftover(&project, id, &branch)? {
        return Err(refuse(format!(
            "git kept its folder, {}\n{}",
            plain(&folder(&project, id)).display(),
            said(&removed)
        )));
    }
    let _ = git(&project).args(["worktree", "prune"]).output();
    // Only a branch whose every commit is in the branch the project is on goes with -d.
    let deleted = git(&project).args(["branch", "-d", "--", &branch]).output()?;
    ensure!(
        deleted.status.success(),
        "close: its folder was removed, and git kept the branch {branch}. Nothing was committed or merged\n{}",
        said(&deleted)
    );
    db.change(id, "finish")?;
    db.record(id, "close", &format!("{branch} was in {onto} already; its folder and branch were removed"))?;
    crate::horizon::capture_outcome_warn(db, id, "finished", None, None, pre_worktree.as_deref());
    Ok(format!(
        "Closed #{id}: its work was in {onto} already, so only its folder and branch were removed. Nothing was committed, merged or pushed."
    ))
}

#[cfg(test)]
mod opt_tests {
    use super::*;
    use crate::board::Fields;
    use std::env;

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

    fn temp_board() -> (tempfile::TempDir, std::path::PathBuf, Board, EnvGuard) {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let project = root.join("project");
        let home = root.join("home");
        fs::create_dir_all(&project).unwrap();
        fs::create_dir_all(&home).unwrap();
        let guard = EnvGuard::set("ENTOMATICA_HOME", home.as_os_str());
        Board::init(&project, 4).unwrap();
        let db = Board::open(&project).unwrap();
        home::trust(&db).unwrap();
        (tmp, project, db, guard)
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
        let err = finish(&mut db, id, &Options::default()).expect_err("wrong branch must stop Finish");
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
}
