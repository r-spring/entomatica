//! One step that brings a worktree task's work into the project and tidies up after it, with the
//! checks and the list of changes that go with it.
//!
//! Adapted from `src/finish.ts` (`SECRET`, `scriptedCommitMessage`, `updateLocal`),
//! `Board.completeSteps` in `src/board.ts`, and `src/checks.ts` from r-spring/entomatical
//! `development/entomatica` at 1a7e7f0 (GNU GPL version 3, by its LICENSE file). The code is new.
//! Changed: starts no model to resolve conflicts, never stops a session unless asked, runs nothing
//! out of sight, opens no PR unless `--pr-on-reject`, and pushes only when `--push` is passed.
use crate::board::Board;
use crate::session::{attached, branched, clear_leftover, folder, git_dir_fast, plain, said, settled, Git};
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
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::{Arc, Mutex};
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
    let file = fs::OpenOptions::new().create(true).read(true).write(true).open(&path)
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
fn norm_win_path(raw: &str) -> String { raw.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase() }

fn matches_worktree_target(text: &str, worktree_norm: &str) -> bool {
    if worktree_norm.is_empty() { return false; }
    let (hay, mut from) = (text.replace('\\', "/").to_ascii_lowercase(), 0);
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
    matches!(base.strip_suffix(".exe").unwrap_or(&base),
        "code" | "code - insiders" | "antigravity" | "cursor" | "explorer" | "windowsterminal" | "wt"
            | "openconsole" | "conhost" | "csrss" | "services" | "svchost" | "wininit" | "lsass"
            | "entomatica" | "entomatica-claude" | "entomatica-codex" | "entomatica-grok" | "entomatical-claude" | "entomatical-codex")
}

pub(crate) fn kill_pid_tree(pid: u32) {
    #[cfg(windows)]
    if let Some(tk) = std::env::var_os("SystemRoot").map(|r| PathBuf::from(r).join("System32").join("taskkill.exe")).filter(|p| p.is_file()).or_else(|| program::find(OsStr::new("taskkill")).ok()) {
        let mut cmd = Command::new(tk);
        let _ = program::windowless(&mut cmd).args(["/PID", &pid.to_string(), "/T", "/F"]).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).status();
    }
    #[cfg(unix)]
    if let Ok(p) = libc::pid_t::try_from(pid) {
        unsafe { libc::kill(p, libc::SIGTERM); }
        thread::sleep(Duration::from_millis(150));
        unsafe { libc::kill(p, libc::SIGKILL); }
    }
}

fn cleanup_worktree_helpers(project: &Path, id: u32, done: &mut Vec<String>) -> usize {
    let wt = plain(&folder(project, id));
    let wt_norm = norm_win_path(&wt.canonicalize().map_or(wt, |p| plain(&p)).to_string_lossy());
    if wt_norm.is_empty() { return 0; }
    vlog(&format!("checking helper processes referencing {wt_norm}"));
    let mut killed = Vec::new();
    let mut kill_match = |pid: u32, name: &str, cmdline: &str| {
        vlog(&format!("ending orphan helper pid {pid} ({name}): {cmdline}"));
        kill_pid_tree(pid);
        killed.push(format!("{name}#{pid}"));
    };
    #[cfg(windows)]
    if let Ok(shell_path) = program::find(OsStr::new("pwsh")).or_else(|_| program::find(OsStr::new("powershell"))) {
        #[derive(Deserialize)] struct ProcRow { pid: u32, parent: u32, #[serde(default)] name: String, #[serde(default)] cmd: String }
        #[derive(Deserialize)] #[serde(untagged)] enum Rows { Many(Vec<ProcRow>), One(ProcRow) }
        let mut skip = vec![std::process::id()];
        if let Some(p) = program::parent_id() { skip.push(p); }
        let skip_arg = skip.iter().map(u32::to_string).collect::<Vec<_>>().join(",");
        let script = "$ErrorActionPreference='SilentlyContinue';$skip=@();if($env:ENTOMATICA_SKIP_PIDS){$skip=$env:ENTOMATICA_SKIP_PIDS.Split(',')};Get-CimInstance Win32_Process|ForEach-Object{if($skip -contains [string]$_.ProcessId){return};[pscustomobject]@{pid=[int]$_.ProcessId;parent=[int]$_.ParentProcessId;name=[string]$_.Name;cmd=[string]$_.CommandLine}}|ConvertTo-Json -Compress";
        let mut cmd = Command::new(shell_path);
        if let Ok(out) = program::windowless(&mut cmd).env("ENTOMATICA_SKIP_PIDS", &skip_arg).args(["-NoProfile", "-NonInteractive", "-Command", script]).stdin(Stdio::null()).output() {
            if out.status.success() {
                let rows = match serde_json::from_slice::<Rows>(&out.stdout) { Ok(Rows::Many(v)) => v, Ok(Rows::One(r)) => vec![r], Err(_) => Vec::new() };
                let parents: HashMap<u32, u32> = rows.iter().map(|r| (r.pid, r.parent)).collect();
                let mut skip_set: std::collections::HashSet<u32> = skip.into_iter().collect();
                let mut cur = program::parent_id();
                while let Some(p) = cur { if p <= 4 || !skip_set.insert(p) { break; } cur = parents.get(&p).copied(); }
                for r in rows {
                    if r.pid > 4 && !skip_set.contains(&r.pid) && !is_excluded_helper_name(&r.name) && matches_worktree_target(&r.cmd, &wt_norm) { kill_match(r.pid, &r.name, &r.cmd); }
                }
            }
        }
    }
    #[cfg(target_os = "linux")]
    {
        let (mut skip, mut pid) = (std::collections::HashSet::new(), std::process::id());
        while pid > 1 && skip.insert(pid) {
            let Some(t) = fs::read_to_string(format!("/proc/{pid}/stat")).ok() else { break };
            pid = t.rfind(')').and_then(|i| t[i + 1..].split_whitespace().nth(1)).and_then(|s| s.parse().ok()).unwrap_or(0);
        }
        for entry in fs::read_dir("/proc").into_iter().flatten().flatten() {
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse::<u32>().ok()).filter(|p| !skip.contains(p)) else { continue };
            let comm = fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_owned();
            if is_excluded_helper_name(&comm) { continue; }
            let cmdline = fs::read(format!("/proc/{pid}/cmdline")).map(|b| String::from_utf8_lossy(&b).replace('\0', " ")).unwrap_or_default();
            let cwd = fs::read_link(format!("/proc/{pid}/cwd")).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
            if matches_worktree_target(&cmdline, &wt_norm) || matches_worktree_target(&cwd, &wt_norm) { kill_match(pid, &comm, &cmdline); }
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

pub fn load_catalogue(project: &Path) -> Result<Vec<CheckPreset>> {
    let dir = project.join(".entomatica");
    let dm = match fs::symlink_metadata(&dir) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("Could not inspect {}", plain(&dir).display())),
    };
    ensure!(!upath::is_symlink_or_reparse(&dir) && dm.file_type().is_dir(), "{} must be a regular directory (not a symlink)", plain(&dir).display());
    let path = dir.join("checks.json");
    let meta = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("Could not inspect {}", plain(&path).display())),
    };
    ensure!(!upath::is_symlink_or_reparse(&path) && meta.file_type().is_file(), ".entomatica/checks.json must be a regular file (not a symlink)");
    ensure!(path.canonicalize()?.parent() == Some(dir.canonicalize()?.as_path()), ".entomatica/checks.json must stay inside .entomatica");
    ensure!(meta.len() <= MAX_CATALOGUE_BYTES, ".entomatica/checks.json exceeds 64 KiB limit ({} bytes)", meta.len());
    let buf = fsx::read_capped(&path, MAX_CATALOGUE_BYTES as usize + 1)?;
    ensure!(buf.len() as u64 <= MAX_CATALOGUE_BYTES, ".entomatica/checks.json exceeds 64 KiB limit");
    let presets: Vec<CheckPreset> = serde_json::from_slice(&buf).context("Invalid JSON in .entomatica/checks.json")?;
    for (idx, p) in presets.iter().enumerate() {
        ensure!(!p.name.trim().is_empty(), "Check preset #{} has an empty name", idx + 1);
        ensure!(!p.command.trim().is_empty(), "Check preset '{}' has an empty command", p.name.trim());
    }
    Ok(presets)
}

fn shell(command: &str) -> Result<Command> {
    #[cfg(windows)]
    let exe = program::find(OsStr::new("pwsh")).or_else(|_| program::find(OsStr::new("powershell"))).context("PowerShell was not found to run the check in")?;
    #[cfg(not(windows))]
    let exe = program::find(OsStr::new("sh")).context("sh was not found to run the check in")?;
    let mut s = Command::new(exe);
    #[cfg(windows)]
    s.args(["-NoProfile", "-NonInteractive", "-Command", command]);
    #[cfg(not(windows))]
    s.args(["-c", command]);
    Ok(s)
}

fn run_one(command: &str, cwd: &Path, timeout_secs: Option<u64>) -> Result<(Option<i32>, String, f64)> {
    if let Some(s) = timeout_secs { ensure!((1..=MAX_CHECK_TIMEOUT_SECS).contains(&s), "Check timeout must be between 1 and {MAX_CHECK_TIMEOUT_SECS} seconds (got {s})"); }
    let started = Instant::now();
    let mut cmd = shell(command)?;
    let mut child = program::windowless(&mut cmd).current_dir(plain(cwd)).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .spawn().with_context(|| format!("Could not start the check: {command}"))?;
    let kept = Arc::new(Mutex::new(Vec::<u8>::new()));
    let copy = |mut from: Box<dyn Read + Send>, is_err: bool| {
        let kept = Arc::clone(&kept);
        thread::spawn(move || {
            let mut buf = [0u8; 8192];
            while let Ok(n @ 1..) = from.read(&mut buf) {
                if is_err { let _ = io::stderr().write_all(&buf[..n]); } else { let mut o = io::stdout(); let _ = o.write_all(&buf[..n]); let _ = o.flush(); }
                if let Ok(mut k) = kept.lock() { k.extend_from_slice(&buf[..n]); let over = k.len().saturating_sub(KEPT); k.drain(..over); }
            }
        })
    };
    let readers: Vec<_> = [child.stdout.take().map(|o| copy(Box::new(o), false)), child.stderr.take().map(|e| copy(Box::new(e), true))].into_iter().flatten().collect();
    let wait_res: Result<std::process::ExitStatus> = match timeout_secs {
        None => child.wait().map_err(Into::into),
        Some(secs) => {
            let deadline = started + Duration::from_secs(secs);
            loop {
                match child.try_wait() {
                    Ok(Some(st)) => break Ok(st),
                    Ok(None) if Instant::now() >= deadline => { program::end_tree(&mut child, false); let _ = child.wait(); break Err(anyhow::anyhow!("Check timed out after {secs}s: {command}")); }
                    Ok(None) => thread::sleep(Duration::from_millis(25)),
                    Err(e) => { program::end_tree(&mut child, false); let _ = child.wait(); break Err(e.into()); }
                }
            }
        }
    };
    for r in readers { let _ = r.join(); }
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
        attached(&db.project, id, &format!("entomatica/{id}"))?
    };
    run_checks_on(db, id, &cwd, &checks, check_timeout_secs(db))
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
            let (counts, states) = (g.out(&["diff", "--numstat", "--no-renames", "-z", &base, &branch])?, g.out(&["diff", "--name-status", "--no-renames", "-z", &base, &branch])?);
            let st_txt = String::from_utf8_lossy(&states.stdout);
            let (mut state_of, mut parts) = (HashMap::new(), st_txt.split('\0'));
            while let (Some(st), Some(p)) = (parts.next(), parts.next()) { state_of.insert(p, st); }
            for entry in String::from_utf8_lossy(&counts.stdout).split('\0') {
                let mut f = entry.splitn(3, '\t');
                if let (Some(a), Some(r), Some(p)) = (f.next(), f.next(), f.next()) {
                    files.push(json!({"path": p, "state": state_of.get(p).copied().unwrap_or("M"), "added": a.parse::<u64>().ok(), "removed": r.parse::<u64>().ok()}));
                }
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

pub(crate) enum Merged { Already, Merged, Clash(String, String), UnrelatedHistories(String), Failed(String) }

pub(crate) fn merge(worktree: &Path, what: &str, name: &str, branch: &str) -> Result<Merged> {
    let g = Git::new(worktree);
    if g.ok(&["merge-base", "--is-ancestor", what, "HEAD"]) { return Ok(Merged::Already); }
    if !g.ok(&["merge-base", what, "HEAD"]) { return Ok(Merged::UnrelatedHistories(format!("fatal: refusing to merge unrelated histories ({name} and {branch} share no common base commit)"))); }
    let merged = git_out(worktree, &["merge", "--no-edit", "-m", &format!("Merge {name} into {branch}"), what])?;
    if merged.status.success() { return Ok(Merged::Merged); }
    let (clash, out) = (g.ask(&["diff", "--name-only", "--diff-filter=U"]).unwrap_or_default().lines().collect::<Vec<_>>().join(", "), said(&merged));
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
fn unstage(worktree: &Path, paths: &[String]) -> Result<()> {
    if paths.is_empty() { return Ok(()); }
    let mut child = Git::new(worktree).cmd().env("GIT_LITERAL_PATHSPECS", "1")
        .args(["reset", "-q", "--pathspec-from-file=-", "--pathspec-file-nul"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn()?;
    if let Some(mut i) = child.stdin.take() { i.write_all(paths.join("\0").as_bytes())?; }
    let out = child.wait_with_output()?;
    ensure!(out.status.success(), "Git could not unstage {}\n{}", paths.join(", "), said(&out));
    Ok(())
}

/// True if `rel` in `worktree` is a regular text file containing raw Git conflict markers.
pub(crate) fn has_conflict_markers(worktree: &Path, rel: &str) -> bool {
    let Ok(bytes) = fs::read(worktree.join(rel)) else { return false };
    if bytes.len() > 8 * 1024 * 1024 || bytes.contains(&0) { return false; }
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

pub(crate) fn commit_loose(worktree: &Path, how: Bringing, message: impl FnOnce(&[String]) -> String) -> Result<Committed> {
    let (shown, g) = (plain(worktree), Git::new(worktree));
    let non_merge_midway = ["REBASE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"]
        .iter().any(|name| g.ask(&["rev-parse", "-q", "--verify", name]).is_some());
    let merging = g.ask(&["rev-parse", "-q", "--verify", "MERGE_HEAD"]).is_some();
    ensure!(!non_merge_midway && (!merging || how == Bringing::Finish), "A merge is under way in the task's folder, {}. Finish or abort it there first", shown.display());
    let changed = loose(worktree)?;
    if changed.is_empty() && !merging { return Ok(Committed::default()); }
    let unmerged: Vec<&str> = changed.iter().filter(|(s, _)| matches!(s.as_str(), "DD" | "AU" | "UD" | "UA" | "DU" | "AA" | "UU")).map(|(_, p)| p.as_str()).collect();
    ensure!(unmerged.is_empty(), "These files in {} still hold a conflict: {}", shown.display(), unmerged.join(", "));
    if merging {
        let marked: Vec<&str> = changed.iter().filter(|(s, p)| !s.contains('D') && has_conflict_markers(worktree, p)).map(|(_, p)| p.as_str()).collect();
        ensure!(marked.is_empty(), "These files in {} still contain conflict markers: {}", shown.display(), marked.join(", "));
    }
    if how == Bringing::Finish {
        let secrets: Vec<&str> = changed.iter().filter(|(s, p)| (s == "??" || s.starts_with('A')) && secret_like(p)).map(|(_, p)| p.as_str()).collect();
        ensure!(secrets.is_empty(), "These new files in {} look like they hold secrets, and are not committed for you: {}. Remove them, add them to .gitignore, or commit them yourself", shown.display(), secrets.join(", "));
    }
    let (kept, before) = if how == Bringing::Delivery {
        let tree = g.out(&["write-tree"])?;
        ensure!(tree.status.success(), "Git could not note what is staged in {}, so nothing was delivered\n{}", shown.display(), said(&tree));
        (String::from_utf8_lossy(&tree.stdout).trim().to_owned(), staged_added(worktree)?)
    } else { (String::new(), Vec::new()) };
    let made = (|| -> Result<Committed> {
        let added = git_out(worktree, &["add", "-A"])?;
        ensure!(added.status.success(), "Git could not stage the changes\n{}", said(&added));
        let mut skipped = Vec::new();
        if how == Bringing::Delivery {
            let find_s = || -> Result<Vec<String>> { Ok(staged_added(worktree)?.into_iter().filter(|p| secret_like(p) && !before.contains(p)).collect()) };
            skipped = find_s()?;
            unstage(worktree, &skipped)?;
            let left = find_s()?;
            ensure!(left.is_empty(), "Git could not leave out {}, which look like they hold secrets, so nothing was committed", left.join(", "));
        }
        let files = git_nul(&g, &["diff", "--cached", "--name-only", "-z"]);
        if files.is_empty() && !merging {
            ensure!(how == Bringing::Delivery, "Nothing could be committed: what changed in {} is inside a folder git treats as a project of its own", shown.display());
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
    if let (Err(error), Bringing::Delivery) = (&made, how) {
        if !g.ok(&["read-tree", &kept]) {
            return Err(anyhow::anyhow!("{error:#}\nGit could not put back what was staged in {} before the delivery. See what is staged there with  git status", shown.display()));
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

/// True when an untracked regular file matches the blob on `branch` (exact or CRLF-normalized).
/// Adapted from `matchesBlob` in `src/finish-untracked.ts` (r-spring/entomatical 1a7e7f0, GPL v3).
fn untracked_matches_branch(project: &Path, branch: &str, rel_path: &str) -> bool {
    let rel = rel_path.replace('\\', "/");
    if rel.is_empty() || Path::new(&rel).is_absolute() || rel.split('/').any(|p| p.is_empty() || p == "." || p == ".." || p.eq_ignore_ascii_case(".git")) { return false; }
    let full = project.join(&rel);
    if !fs::symlink_metadata(&full).is_ok_and(|m| m.is_file()) || upath::is_symlink_or_reparse(&full) { return false; }
    let (Ok(rc), Some(pc)) = (project.canonicalize(), full.parent().and_then(|p| p.canonicalize().ok())) else { return false };
    if !pc.starts_with(&rc) { return false; }
    let (g, spec) = (Git::new(project), format!("{branch}:{rel}"));
    if g.ask(&["cat-file", "-t", &spec]).as_deref() != Some("blob") { return false; }
    let (Ok(blob), Ok(disk)) = (g.out(&["cat-file", "blob", &spec]), fs::read(&full)) else { return false };
    blob.status.success() && (disk == blob.stdout || (!disk.contains(&0) && !blob.stdout.contains(&0) && normalize_crlf(&disk) == normalize_crlf(&blob.stdout)))
}

pub(crate) fn forward(project: &Path, onto: &str, branch: &str, how: Bringing) -> Result<(String, usize)> {
    let (lbl, nothing) = match how { Bringing::Finish => ("project folder", "the project folder was not touched"), Bringing::Delivery => ("main folder", "nothing was delivered") };
    let g = Git::new(project);
    ensure!(g.ask(&["symbolic-ref", "--short", "HEAD"]).as_deref() == Some(onto), "The {lbl} is no longer on {onto}, so {nothing}");
    ensure!(!midway(project), "A merge is under way in the {lbl}, so {nothing}. Finish or abort it there first");
    let changing = git_nul(&g, &["diff", "--name-only", "--no-renames", "-z", "HEAD", branch]);
    let (mut overlap, mut matching) = (Vec::new(), Vec::new());
    for (st, path) in loose(project)? {
        if !changing.iter().any(|c| same_repo_path(c, &path)) { continue; }
        if how == Bringing::Finish && st == "??" && untracked_matches_branch(project, branch, &path) { matching.push(path); } else { overlap.push(path); }
    }
    ensure!(overlap.is_empty(), "The {lbl} has uncommitted changes to files this task changed, so {nothing}: {}", overlap.join(", "));
    let before = g.ask(&["rev-parse", "HEAD"]).context("The project folder has no commit")?;
    let (mut backup_dir, mut moved) = (None::<PathBuf>, Vec::<(PathBuf, PathBuf)>::new());
    let restore = |mv: &[(PathBuf, PathBuf)], bd: Option<&PathBuf>| { for (o, s) in mv.iter().rev() { let _ = fs::rename(s, o); } if let Some(d) = bd { let _ = fs::remove_dir_all(d); } };
    if !matching.is_empty() {
        let gdir = git_dir_fast(project).or_else(|| g.ask(&["rev-parse", "--absolute-git-dir"]).map(PathBuf::from)).unwrap_or_else(|| project.join(".git"));
        let bdir = gdir.join(format!("entomatica-finish-backup-{}-{}", std::process::id(), utime::now_u64()));
        fs::create_dir_all(&bdir)?;
        backup_dir = Some(bdir.clone());
        for rel in &matching {
            let (src, dst) = (project.join(rel), bdir.join(rel));
            if let Some(p) = dst.parent() { fs::create_dir_all(p)?; }
            if let Err(err) = fs::rename(&src, &dst) { restore(&moved, backup_dir.as_ref()); return Err(err).with_context(|| format!("Could not set aside identical untracked file {rel} before fast-forward")); }
            moved.push((src, dst));
        }
    }
    let res = if verbose_on() { git_out(project, &["merge", "--ff-only", "--no-overwrite-ignore", branch])? } else { git_out(project, &["merge", "--ff-only", "--no-overwrite-ignore", "-q", branch])? };
    if !res.status.success() {
        restore(&moved, backup_dir.as_ref());
        bail!("Git {} move {onto} up to {branch} in the {lbl}, {}\n{}", match how { Bringing::Finish => "could not", Bringing::Delivery => "would not" }, match how { Bringing::Finish => "which is as it was", Bringing::Delivery => "so nothing was delivered" }, said(&res));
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
    loop {
        let now_state = state_of(db)?;
        if !matches!(now_state.as_str(), "starting" | "running") { done.push(format!("stopped task #{id}")); return Ok(()); }
        ensure!(Instant::now() < deadline, "Task #{id} is still {now_state} after asking it to stop cleanly and waiting {wait_ms}ms. Wait for it to stop or stop it in its own window, then finish again");
        thread::sleep(Duration::from_millis(50));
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
    let clean = wt_path.join(".git").symlink_metadata().is_ok() && loose(&wt_path).is_ok_and(|l| l.is_empty());
    if kill_helpers && cleanup_worktree_helpers(project, id, done) > 0 { thread::sleep(Duration::from_millis(350)); }
    let mut last_err = String::new();
    let delays_ms = [0u64, 350, 800];
    for (i, &delay) in delays_ms.iter().enumerate() {
        if delay > 0 {
            vlog(&format!("retrying worktree removal for #{id} (attempt {}/{}) after {delay}ms", i + 1, delays_ms.len()));
            let again = cleanup_worktree_helpers(project, id, done);
            thread::sleep(Duration::from_millis(if again > 0 { delay.max(350) } else { delay }));
        }
        let has_git_link = wt_path.join(".git").symlink_metadata().is_ok();
        if has_git_link {
            let mut removed = git_out(project, &["worktree", "remove", "--", &wt_rel])?;
            if removed.status.success() { last_err.clear(); break; }
            let msg = said(&removed);
            if clean && msg.to_ascii_lowercase().contains("use --force to delete it") {
                vlog("worktree has no uncommitted non-ignored work; retrying git worktree remove --force");
                removed = git_out(project, &["worktree", "remove", "--force", "--", &wt_rel])?;
                if removed.status.success() { last_err.clear(); break; }
                last_err = said(&removed);
            } else { last_err = msg; }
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
    Ok(())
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
    if has_folder && contains(&project, &onto, &branch) && clear_leftover(&project, id, &branch)? {
        has_folder = false;
        done.push("cleared the folder an earlier Finish left behind".into());
    }
    ensure!(has_folder || checks.is_empty(), "Task #{id} has checks and no folder to run them in. Start it once more, or finish it with --skip-checks");
    let worktree_opt = if has_folder {
        let wt = attached(&project, id, &branch)?;
        *stage = "committing the work";
        let given = o.message.clone().filter(|m| !m.trim().is_empty());
        let committed = commit_loose(&wt, Bringing::Finish, |f| given.unwrap_or_else(|| message(&task.title, f, 0)))?;
        if !committed.files.is_empty() { done.push(format!("committed {} file{} on {branch}", committed.files.len(), if committed.files.len() == 1 { "" } else { "s" })); }
        Some(wt)
    } else { None };
    let (g_proj, mut need_merge) = (Git::new(&project), true);
    if contains(&project, &onto, &branch) {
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
            let landed = g_proj.out(&["merge", "--no-edit", &branch])?;
            if !landed.status.success() {
                if midway(&project) { let _ = g_proj.out(&["merge", "--abort"]); }
                bail!("Git could not merge {branch} into {onto}. The project folder is as it was\n{}", said(&landed));
            }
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
        if has_folder { remove_worktree_resilient(&project, id, &branch, &onto, o.kill_helpers, done)?; }
        let deleted = git_out(&project, &["branch", "-d", "--", &branch])?;
        ensure!(deleted.status.success(), "The work is in {onto} and the folder is removed. Git kept the branch {branch}\n{}", said(&deleted));
        done.push("removed its folder and branch, and pruned worktrees".into());
    } else { done.push("kept its folder and branch".into()); }
    *stage = "marking the task done";
    cleanup_recovery_refs(&project, id);
    db.change(id, "finish")?;
    db.record(id, "finish", &format!("{branch} into {onto} at {head}{to}"))?;
    let note = if cleanup { "Its folder and branch are removed and worktrees pruned." } else { "Its folder and branch were kept." };
    Ok((format!("Finished #{id}. {branch} is in {onto} at {head}{to}. {note}{}", if o.push && vault_dest.is_none() { "" } else { " Nothing was pushed." }), vault_dest))
}

pub fn finish(db: &mut Board, id: u32, o: &Options) -> Result<()> {
    let _verbose = VerboseGuard::enter(o.verbose);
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
    context_write_back(db, id);
    if let Some(dest) = vault_dest {
        let g = Git::new(&db.project);
        let mut rec = crate::vault::VaultRecord::pending(&dest, &g.ask(&["symbolic-ref", "--short", "HEAD"]).unwrap_or_default(), &g.ask(&["rev-parse", "HEAD"]).unwrap_or_default(), &crate::context_store::utc_now_iso());
        db.set_fact(id, "vault", &serde_json::to_string(&rec)?)?;
        let res = crate::vault::execute_upload_with(db, &dest, &mut rec, crate::vault::RunMode::Visible, &crate::context_store::utc_now_iso(), |f| db.set_fact(id, "vault", &serde_json::to_string(f)?));
        let _ = db.set_fact(id, "vault", &serde_json::to_string(&rec).unwrap_or_default());
        match res { Ok(_) => println!("{}", crate::vault::format_status(&rec)), Err(e) => eprintln!("Vault upload skipped or failed: {e:#}") }
    }
    Ok(())
}

pub(crate) fn context_write_back(db: &mut Board, id: u32) {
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
            let sources = [crate::context_store::TokenSource::default_env(), crate::context_store::TokenSource::secret_get("ASANA_TOKEN")];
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
    let (onto, worktree) = match closable(db, id)? { Ok(f) => f, Err(why) => return Err(refuse(why)) };
    let (project, branch) = (db.project.clone(), format!("entomatica/{id}"));
    let mut removed = crate::session::remove_worktree(&project, id, false)?;
    if !removed.status.success() {
        if cleanup_worktree_helpers(&project, id, &mut Vec::new()) > 0 { thread::sleep(Duration::from_millis(350)); removed = crate::session::remove_worktree(&project, id, false)?; }
        if !removed.status.success() && !clear_leftover(&project, id, &branch)? {
            return Err(refuse(format!("git kept its folder, {}\n{}", plain(&folder(&project, id)).display(), said(&removed))));
        }
    }
    let deleted = Git::new(&project).out(&["branch", "-d", "--", &branch])?;
    ensure!(deleted.status.success(), "close: its folder was removed, and git kept the branch {branch}. Nothing was committed or merged\n{}", said(&deleted));
    db.change(id, "finish")?;
    db.record(id, "close", &format!("{branch} was in {onto} already; its folder and branch were removed"))?;
    crate::horizon::capture_outcome_warn(db, id, "finished", None, None, Some(worktree.as_path()));
    Ok(format!("Closed #{id}: its work was in {onto} already, so only its folder and branch were removed. Nothing was committed, merged or pushed."))
}

#[cfg(test)]
mod opt_tests {
    use super::*;
    use crate::board::Fields;
    use crate::session::git;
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
