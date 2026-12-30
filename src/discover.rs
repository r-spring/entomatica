//! Read-only discovery of external agent sessions running in a repository that were not started
//! by the board, plus tombstone filtering so deleted or dismissed sessions never reappear.
//!
//! Covers F17 (Claude + tombstones), F33 (Codex via `/proc`), and F139 (Grok & Antigravity).
//!
//! Attribution: adapted from `r-spring/entomatical` (`development/entomatica` at revision `1a7e7f0`,
//! GNU GPL version 3 per `LICENSE`): `src/sessions.ts`, `src/codex.ts`, `src/acpSessions.ts`,
//! `src/board.ts`.
//!
//! Changes in Rust: strictly read-only on all provider folders; Antigravity SQLite reads use
//! `?immutable=1` or a mtime/size-cached private temp WAL replay copy (cleaned up on drop) so zero
//! `-shm`/`-wal` sidecars are created in provider folders.

use crate::util::fsx::{atomic_write, read_capped, read_tail_lines};
use crate::util::hash::random_hex;
use crate::util::path::{forward, is_symlink_or_reparse, strip_verbatim};
use crate::util::text::{json_str, json_str_any, json_u64, percent_decode, percent_encode};
use crate::util::time::now_u64;
use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant, UNIX_EPOCH};

pub const MAX_TOMBSTONES: usize = 1000;
pub const MAX_SCAN_ENTRIES: usize = 2000;
const MAX_PROC_PIDS: usize = 65_536;
const PROC_SCAN_BUDGET: Duration = Duration::from_millis(750);
const GROK_TAIL_BYTES: usize = 256 * 1024;
const CODEX_META_CAP: u64 = 256 * 1024;
const MAX_JSON_BYTES: usize = 4 << 20;
const MAX_WAL_COPY_BYTES: u64 = 128 << 20;
const AGY_WAIT_RECENT_SECS: u64 = 72 * 3600;
const MAX_SUMMARY_CACHE_ENTRIES: usize = 16;
const MAX_DISK_CACHE_ENTRIES: usize = 2048;
const MAX_AGY_TREE_DEPTH: usize = 8;
const MAX_AGY_TREE_NODES: usize = 512;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FoundProvider { Claude, Codex, Grok, Antigravity }

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FoundStatus { Running, NeedsInput, Review }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundSession {
    pub provider: FoundProvider, pub session_id: String, pub pid: u32, pub cwd: PathBuf, pub status: FoundStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub config_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub transcript: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")] pub proc_start: Option<String>,
}

impl FoundSession {
    fn new(provider: FoundProvider, session_id: String, pid: u32, cwd: PathBuf, status: FoundStatus) -> Self {
        Self { provider, session_id, pid, cwd, status, account: None, config_dir: None, title: None, transcript: None, kind: None, proc_start: None }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoverReport {
    pub sessions: Vec<FoundSession>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")] pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")] pub warnings: Vec<String>,
}

/// Persisted tombstone set for deleted or dismissed session IDs (F17) with O(1) lookup.
#[derive(Debug, Clone, Default, Serialize)]
pub struct Tombstones { ids: Vec<String>, #[serde(skip)] index: HashSet<String> }

impl PartialEq for Tombstones { fn eq(&self, other: &Self) -> bool { self.ids == other.ids } }
impl Eq for Tombstones {}

impl<'de> Deserialize<'de> for Tombstones {
    fn deserialize<D: Deserializer<'de>>(d: D) -> std::result::Result<Self, D::Error> {
        #[derive(Deserialize)] struct Raw { #[serde(default)] ids: Vec<String> }
        let mut out = Self::new();
        for id in Raw::deserialize(d)?.ids { out.dismiss(&id); }
        Ok(out)
    }
}

impl Tombstones {
    pub fn new() -> Self { Self::default() }

    pub fn dismiss(&mut self, session_id: &str) {
        let id = session_id.trim();
        if id.is_empty() { return; }
        if !self.index.insert(id.to_owned()) { self.ids.retain(|x| x != id); }
        self.ids.push(id.to_owned());
        if self.ids.len() > MAX_TOMBSTONES {
            let excess = self.ids.len() - MAX_TOMBSTONES;
            for evicted in self.ids.drain(0..excess) { self.index.remove(&evicted); }
        }
    }

    pub fn contains(&self, session_id: &str) -> bool { self.index.contains(session_id) }
    pub fn len(&self) -> usize { self.ids.len() }
    pub fn is_empty(&self) -> bool { self.ids.is_empty() }
    pub fn iter(&self) -> impl Iterator<Item = &str> { self.ids.iter().map(String::as_str) }

    pub fn load(path: &Path) -> Result<Self> {
        match fs::read_to_string(path) {
            Ok(text) => Self::parse_json_str(&text).with_context(|| format!("parse tombstones {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::new()),
            Err(e) => Err(e).with_context(|| format!("read tombstones {}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        atomic_write(path, serde_json::to_string(&self.ids)?.as_bytes())
            .with_context(|| format!("save tombstones {}", path.display()))
    }

    pub fn parse_json_str(raw: &str) -> Result<Self> {
        let list: Vec<String> = serde_json::from_str(raw).context("parse tombstones JSON")?;
        let mut set = Self::new();
        for id in list { set.dismiss(&id); }
        Ok(set)
    }

    pub fn from_json_str(raw: &str) -> Self {
        Self::parse_json_str(raw).unwrap_or_else(|e| { eprintln!("entomatica: warning: corrupt tombstones JSON ignored: {e:#}"); Self::new() })
    }

    pub fn to_json_string(&self) -> Result<String> { Ok(serde_json::to_string(&self.ids)?) }
}

pub fn filter_discovered(sessions: Vec<FoundSession>, board_sessions: &HashSet<String>, tombstones: &Tombstones) -> Vec<FoundSession> {
    sessions.into_iter().filter(|s| !board_sessions.contains(&s.session_id) && !tombstones.contains(&s.session_id)).collect()
}

#[derive(Debug, Clone, Default)]
pub struct DiscoverConfig {
    pub claude_dirs: Vec<PathBuf>, pub codex_homes: Vec<PathBuf>, pub grok_homes: Vec<PathBuf>,
    pub agy_stores: Vec<PathBuf>, pub proc_dir: Option<PathBuf>, pub own_pids: HashSet<u32>,
}

impl DiscoverConfig {
    pub fn for_machine() -> Self {
        let mut cfg = Self::default();
        let home = user_home();
        if let Some(ref home) = home {
            let env_or = |var, sub: &str| env::var_os(var).filter(|v| !v.is_empty()).map(PathBuf::from).unwrap_or_else(|| home.join(sub));
            cfg.claude_dirs.push(env_or("CLAUDE_CONFIG_DIR", ".claude"));
            collect_subdirs(&home.join(".claude-accounts"), &mut cfg.claude_dirs);
            cfg.codex_homes.push(env_or("CODEX_HOME", ".codex"));
            collect_subdirs(&home.join(".codex-accounts"), &mut cfg.codex_homes);
            cfg.grok_homes.push(env_or("GROK_HOME", ".grok"));
            collect_subdirs(&home.join(".grok-accounts"), &mut cfg.grok_homes);
            cfg.agy_stores.extend([home.join(".gemini").join("antigravity"), home.join(".gemini").join("antigravity-cli")]);
        }
        let ento_home = crate::home::dir().ok().or_else(|| home.as_ref().map(|h| h.join(".entomatica")));
        if let Some(ref eh) = ento_home {
            collect_subdirs(&eh.join("sign-ins").join("claude"), &mut cfg.claude_dirs);
            collect_subdirs(&eh.join("sign-ins").join("codex"), &mut cfg.codex_homes);
            collect_subdirs(&eh.join("sign-ins").join("grok"), &mut cfg.grok_homes);
        }
        #[cfg(target_os = "linux")] { cfg.proc_dir = Some(PathBuf::from("/proc")); }
        cfg.own_pids.insert(std::process::id());
        cfg
    }
}

pub fn discover_sessions(repo: &Path, config: &DiscoverConfig, board_sessions: &HashSet<String>, tombstones: &Tombstones) -> DiscoverReport {
    discover_sessions_inner(repo, config, board_sessions, tombstones, is_process_alive, true)
}

pub fn discover_sessions_with_liveness<F: Fn(u32) -> bool + Sync>(
    repo: &Path, config: &DiscoverConfig, board_sessions: &HashSet<String>, tombstones: &Tombstones, is_alive: F,
) -> DiscoverReport {
    discover_sessions_inner(repo, config, board_sessions, tombstones, is_alive, false)
}

fn discover_sessions_inner<F: Fn(u32) -> bool + Sync>(
    repo: &Path, config: &DiscoverConfig, board_sessions: &HashSet<String>, tombstones: &Tombstones, is_alive: F, verify_pid: bool,
) -> DiscoverReport {
    let matcher = RepoMatcher::new(repo);
    let agy_workers = crate::agy_swarm::worker_index(&config.agy_stores);
    let (mut r_claude, mut r_grok, mut r_agy, mut r_proc, mut r_codex) = (
        DiscoverReport::default(), DiscoverReport::default(), DiscoverReport::default(), DiscoverReport::default(), DiscoverReport::default(),
    );
    let (b_claude, b_grok, b_agy, b_proc, b_codex) = std::thread::scope(|s| {
        let h_claude = s.spawn(|| scan_claude(&matcher, config, &is_alive, verify_pid, &mut r_claude));
        let h_grok = s.spawn(|| scan_grok_active_sessions(&matcher, config, &is_alive, verify_pid, &mut HashSet::new(), &mut r_grok));
        let h_agy = s.spawn(|| scan_antigravity_stores(&matcher, config, &is_alive, &agy_workers, &mut HashSet::new(), &mut r_agy));
        let h_proc = s.spawn(|| scan_proc(&matcher, config, &agy_workers, &mut HashSet::new(), &mut HashSet::new(), &mut r_proc));
        let h_codex = s.spawn(|| if config.proc_dir.is_none() { scan_codex_rollouts(&matcher, config, verify_pid, &mut r_codex) } else { Vec::new() });
        (
            h_claude.join().unwrap_or_default(), h_grok.join().unwrap_or_default(), h_agy.join().unwrap_or_default(),
            h_proc.join().unwrap_or_default(), h_codex.join().unwrap_or_default(),
        )
    });

    let (mut report, mut seen) = (DiscoverReport::default(), HashSet::<(FoundProvider, String)>::new());
    for sub in [r_claude, r_grok, r_agy, r_proc, r_codex] {
        report.truncated |= sub.truncated;
        report.warnings.extend(sub.warnings);
    }
    for batch in [b_claude, b_grok, b_proc, b_agy, b_codex] {
        for item in batch { if seen.insert((item.provider, item.session_id.clone())) { report.sessions.push(item); } }
    }

    report.sessions = filter_discovered(report.sessions, board_sessions, tombstones);
    report.sessions.sort_by(|a, b| a.pid.cmp(&b.pid).then_with(|| a.session_id.cmp(&b.session_id)));
    report
}

struct RepoMatcher { root: String, meta: [String; 2], worktrees: [String; 4] }

impl RepoMatcher {
    fn new(repo: &Path) -> Self {
        let (old, new) = (repo.join(".entomatical"), repo.join(".entomatica"));
        Self {
            root: norm_path(repo),
            meta: [norm_path(&old), norm_path(&new)],
            worktrees: [norm_path(&old.join("wt")), norm_path(&old.join("worktrees")), norm_path(&new.join("wt")), norm_path(&new.join("worktrees"))],
        }
    }
    fn matches(&self, cwd: &Path) -> bool {
        let c = norm_path(cwd);
        if !key_inside(&self.root, &c) { return false; }
        for (i, m) in self.meta.iter().enumerate() {
            if key_inside(m, &c) { return key_inside(&self.worktrees[i * 2], &c) || key_inside(&self.worktrees[i * 2 + 1], &c); }
        }
        true
    }
}

pub fn in_repo(repo: &Path, cwd: &Path) -> bool { RepoMatcher::new(repo).matches(cwd) }
pub fn path_inside(root: &Path, candidate: &Path) -> bool { key_inside(&norm_path(root), &norm_path(candidate)) }

fn key_inside(root: &str, cand: &str) -> bool {
    if root.is_empty() || cand.is_empty() { return false; }
    if cand == root { return true; }
    if root == "/" { return cand.starts_with('/'); }
    cand.starts_with(root) && cand.as_bytes().get(root.len()) == Some(&b'/')
}

pub(crate) fn same_norm_path(a: &Path, b: &Path) -> bool {
    norm_path(a) == norm_path(b)
}

fn norm_path(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let fwd = forward(&strip_verbatim(&resolved));
    let t = if fwd.len() > 1 { fwd.trim_end_matches('/') } else { fwd.as_str() };
    let b = t.as_bytes();
    if cfg!(windows) || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':') { t.to_ascii_lowercase() } else { t.to_owned() }
}

fn live_pid<F: Fn(u32) -> bool>(v: &Value, own: &HashSet<u32>, is_alive: &F) -> Option<u32> {
    json_u64(v, "pid").and_then(|n| u32::try_from(n).ok()).filter(|&p| p > 0 && !own.contains(&p) && is_alive(p))
}

#[cfg(any(windows, test))]
pub(crate) fn is_pid_recycled_windows(proc_filetime: u64, session_started_raw: u64) -> bool {
    const EPOCH_DIFF_SECS: u64 = 11_644_473_600;
    let proc_secs = (proc_filetime / 10_000_000).saturating_sub(EPOCH_DIFF_SECS);
    let session_secs = if session_started_raw > 10_000_000_000 { session_started_raw / 1000 } else { session_started_raw };
    proc_secs > session_secs.saturating_add(60)
}

#[cfg(any(target_os = "linux", test))]
pub(crate) fn is_pid_recycled_linux(proc_secs: u64, session_started_raw: u64) -> bool {
    let session_secs = if session_started_raw > 10_000_000_000 { session_started_raw / 1000 } else { session_started_raw };
    proc_secs > session_secs.saturating_add(60)
}

#[cfg(target_os = "linux")]
fn linux_proc_start_secs(start_ticks: u64) -> Option<u64> {
    // SAFETY: reads constant clock ticks per second from the OS.
    let clk_tck = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok().filter(|&t| t > 0).unwrap_or(100);
    static BOOT: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
    let btime = (*BOOT.get_or_init(|| {
        fs::read_to_string("/proc/stat").ok()?.lines().find_map(|l| l.strip_prefix("btime ")?.trim().parse::<u64>().ok())
    }))?;
    Some(btime.saturating_add(start_ticks / clk_tck))
}

fn pid_not_recycled(pid: u32, started_at: Option<u64>, proc_start: Option<&str>, verify_pid: bool) -> bool {
    if !verify_pid { return true; }
    #[cfg(windows)]
    {
        let _ = proc_start;
        // User-owned agent processes always expose limited process times; SYSTEM/protected recycled PIDs return None.
        let Some(ft) = crate::program::process_start(pid) else { return false };
        if let Some(st) = started_at { if is_pid_recycled_windows(ft, st) { return false; } }
        true
    }
    #[cfg(target_os = "linux")]
    {
        // User-owned agent processes always expose /proc/<pid>/stat; missing or another user's PID returns None.
        let Some(actual) = crate::program::process_start(pid) else { return false };
        if let Some(expected) = proc_start.and_then(|s| s.parse::<u64>().ok()) {
            if actual != expected { return false; }
        }
        if let Some(st) = started_at {
            if let Some(proc_secs) = linux_proc_start_secs(actual) {
                if is_pid_recycled_linux(proc_secs, st) { return false; }
            }
        }
        true
    }
    #[cfg(not(any(windows, target_os = "linux")))]
    { let _ = (pid, started_at, proc_start); true }
}

// ---- Claude discovery (F17) ---------------------------------------------------------------------

fn scan_claude<F: Fn(u32) -> bool>(repo: &RepoMatcher, cfg: &DiscoverConfig, is_alive: &F, verify_pid: bool, report: &mut DiscoverReport) -> Vec<FoundSession> {
    let mut out = Vec::new();
    for dir in &cfg.claude_dirs {
        let sdir = dir.join("sessions");
        let Ok(entries) = fs::read_dir(&sdir) else { continue };
        let account = dir_account_label(dir, ".claude");
        for (scanned, entry) in entries.flatten().enumerate() {
            if scanned >= MAX_SCAN_ENTRIES {
                report.truncated = true;
                report.warnings.push(format!("Claude session scan truncated at {MAX_SCAN_ENTRIES} entries in {}", sdir.display()));
                break;
            }
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") { continue; }
            let mut checked_pid = None;
            if let Some(file_pid) = path.file_stem().and_then(|s| s.to_str()).and_then(|s| s.parse::<u32>().ok()) {
                if file_pid == 0 || cfg.own_pids.contains(&file_pid) || !is_alive(file_pid) { continue; }
                checked_pid = Some(file_pid);
            }
            let Some(v) = read_json(&path) else { continue };
            let Some(pid) = (match json_u64(&v, "pid").and_then(|n| u32::try_from(n).ok()) {
                Some(p) if checked_pid == Some(p) => Some(p),
                Some(p) if p > 0 && !cfg.own_pids.contains(&p) && is_alive(p) => Some(p),
                _ => None,
            }) else { continue };
            let started_at = json_u64(&v, "startedAt");
            let proc_start_raw = v.get("procStart").and_then(Value::as_str).filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
            if !pid_not_recycled(pid, started_at, proc_start_raw, verify_pid) { continue; }
            let Some(sid) = v.get("sessionId").and_then(Value::as_str).filter(|s| valid_session_id(s)) else { continue };
            let Some(cwd_str) = v.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
            let cwd = PathBuf::from(cwd_str);
            if !repo.matches(&cwd) { continue; }
            let status = match v.get("status").and_then(Value::as_str) { Some("busy") => FoundStatus::Running, Some("waiting") => FoundStatus::NeedsInput, _ => FoundStatus::Review };
            let mut s = FoundSession::new(FoundProvider::Claude, sid.to_owned(), pid, cwd, status);
            s.account = account.clone(); s.config_dir = Some(dir.clone());
            s.title = v.get("name").and_then(Value::as_str).filter(|n| !n.is_empty() && v.get("nameSource").and_then(Value::as_str) != Some("derived")).map(str::to_owned);
            s.kind = v.get("kind").and_then(Value::as_str).filter(|k| !k.is_empty()).map(str::to_owned);
            s.proc_start = proc_start_raw.map(str::to_owned);
            s.transcript = claude_transcript_path(dir, cwd_str, sid).filter(|p| p.is_file());
            out.push(s);
        }
    }
    out
}

pub fn claude_transcript_path(config_dir: &Path, cwd: &str, session_id: &str) -> Option<PathBuf> {
    if !valid_session_id(session_id) { return None; }
    let sanitized: String = cwd.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    claude_transcript_in(&config_dir.join("projects").join(sanitized), session_id)
}

pub fn claude_transcript_in(project: &Path, session_id: &str) -> Option<PathBuf> {
    valid_session_id(session_id).then(|| project.join(format!("{session_id}.jsonl")))
}

// ---- Shared Linux /proc walker (Codex F33, Grok F139, Antigravity F139) -------------------------

fn classify_proc(comm: &str, args: &[std::borrow::Cow<'_, str>]) -> Option<FoundProvider> {
    if comm == "codex" { return Some(FoundProvider::Codex); }
    if comm.starts_with("grok") { return Some(FoundProvider::Grok); }
    if comm == "agy" || comm == "antigravity" { return Some(FoundProvider::Antigravity); }
    fn base_of(s: &str) -> &str { s.rsplit(['/', '\\']).next().unwrap_or(s) }
    if matches!(comm, "node" | "bun" | "deno" | "env") || comm.len() >= 15 {
        for arg in args.iter().skip(1).take(3) {
            let b = base_of(arg);
            if b == "codex" || b == "codex.js" || arg.contains("/@openai/codex/") { return Some(FoundProvider::Codex); }
            if b == "grok" || b == "grok.js" || b.starts_with("grok-") { return Some(FoundProvider::Grok); }
            if b == "agy" || b == "antigravity" { return Some(FoundProvider::Antigravity); }
        }
        if let Some(first) = args.first() {
            let b = base_of(first);
            if b == "codex" { return Some(FoundProvider::Codex); }
            if b.starts_with("grok") { return Some(FoundProvider::Grok); }
            if b == "agy" || b == "antigravity" { return Some(FoundProvider::Antigravity); }
        }
    }
    None
}

fn is_codex_non_interactive(args: &[std::borrow::Cow<'_, str>]) -> bool {
    if args.is_empty() || args.iter().any(|a| a == "app-server") { return true; }
    fn base_of(s: &str) -> &str { s.rsplit(['/', '\\']).next().unwrap_or(s) }
    let mut i = 0;
    if base_of(&args[i]) == "env" {
        i += 1;
        while i < args.len() && (args[i].starts_with('-') || args[i].contains('=')) { i += 1; }
    }
    if i >= args.len() { return true; }
    let prog = base_of(&args[i]);
    i += 1;
    if matches!(prog, "node" | "bun" | "deno") {
        while i < args.len() && args[i].starts_with('-') { i += 1; }
        // Advance past the JS entrypoint script (e.g. .../codex.js).
        if i < args.len() { i += 1; }
    }
    matches!(args.get(i).map(|s| s.as_ref()), Some("exec" | "review"))
}

fn is_agy_daemon(args: &[std::borrow::Cow<'_, str>]) -> bool {
    fn base_of(s: &str) -> &str { s.rsplit(['/', '\\']).next().unwrap_or(s) }
    args.iter().any(|a| {
        let s = a.as_ref();
        matches!(s, "--hub" | "--daemon" | "daemon")
            || s.starts_with("--hub-port")
            || {
                let b = base_of(s);
                b == "language_server" || b.starts_with("language_server_")
            }
    })
}

fn scan_proc(
    repo: &RepoMatcher, cfg: &DiscoverConfig, agy_workers: &HashMap<String, crate::agy_swarm::SwarmWorkerLink>,
    grok_seen: &mut HashSet<String>, agy_seen: &mut HashSet<String>, report: &mut DiscoverReport,
) -> Vec<FoundSession> {
    let Some(proc_dir) = cfg.proc_dir.as_deref() else { return Vec::new() };
    let Ok(entries) = fs::read_dir(proc_dir) else { return Vec::new() };
    let roots: Vec<PathBuf> = cfg.codex_homes.iter().map(|h| h.join("sessions")).collect();
    let fallback = proc_dir != Path::new("/proc");
    let started = Instant::now();
    let (mut codex_procs, mut out, mut pids_seen) = (Vec::new(), Vec::new(), 0usize);
    type AgyStoreFilter = (Arc<Vec<AgySummaryRow>>, HashSet<String>);
    let mut agy_store_cache: HashMap<PathBuf, Option<AgyStoreFilter>> = HashMap::new();

    for entry in entries.flatten() {
        let Some(pid_name) = entry.file_name().to_str().map(str::to_owned) else { continue };
        let Ok(pid) = pid_name.parse::<u32>() else { continue };
        if pid == 0 { continue; }
        if out.len() + codex_procs.len() >= MAX_SCAN_ENTRIES {
            report.truncated = true;
            report.warnings.push(format!("/proc scan truncated at {MAX_SCAN_ENTRIES} matched sessions in {}", proc_dir.display()));
            break;
        }
        if pids_seen >= MAX_PROC_PIDS || (!fallback && pids_seen > 0 && pids_seen % 512 == 0 && started.elapsed() >= PROC_SCAN_BUDGET) {
            report.truncated = true;
            report.warnings.push(format!("/proc scan reached budget after {pids_seen} PIDs in {}", proc_dir.display()));
            break;
        }
        pids_seen += 1;
        if cfg.own_pids.contains(&pid) { continue; }
        let pdir = entry.path();
        let Some(comm) = read_trimmed(&pdir.join("comm")) else { continue };
        let raw_cmd = fs::read(pdir.join("cmdline")).unwrap_or_default();
        let args: Vec<_> = raw_cmd.split(|&b| b == 0).filter(|s| !s.is_empty()).map(String::from_utf8_lossy).collect();
        let Some(kind) = classify_proc(&comm, &args) else { continue };
        if kind == FoundProvider::Codex && is_codex_non_interactive(&args) { continue; }
        if kind == FoundProvider::Antigravity && is_agy_daemon(&args) { continue; }
        let Some(cwd) = read_proc_link(&pdir.join("cwd"), fallback) else { continue };
        if !repo.matches(&cwd) { continue; }
        if kind == FoundProvider::Codex {
            let ticks = read_proc_start_ticks(&pdir, &pid_name);
            let rollouts = ticks.as_ref().and_then(|_| writable_codex_rollouts(&pdir, &roots, fallback));
            codex_procs.push(CodexProc { pid, cwd, start_ticks: ticks, rollouts });
            continue;
        }
        let Ok(fds) = fs::read_dir(pdir.join("fd")) else { continue };
        for fd in fds.flatten() {
            let Some(target) = read_proc_link(&fd.path(), fallback) else { continue };
            if kind == FoundProvider::Grok {
                let Some((id, sdir, home)) = parse_grok_events_path(&target) else { continue };
                if !grok_seen.insert(id.clone()) { continue; }
                let hist = sdir.join("chat_history.jsonl");
                let mut s = FoundSession::new(FoundProvider::Grok, id, pid, cwd.clone(), grok_status(Some(&target), Some(&hist)));
                s.account = dir_account_label(&home, ".grok"); s.config_dir = Some(home);
                s.title = read_grok_summary_title(&sdir); s.transcript = hist.is_file().then_some(hist).or(Some(target));
                s.proc_start = read_proc_start_ticks(&pdir, &pid_name);
                out.push(s);
            } else if let Some((cid, store)) = parse_agy_conv_path(&target) {
                if !agy_seen.insert(cid.clone()) { continue; }
                let is_worker = agy_workers.contains_key(&cid)
                    || (!cfg.agy_stores.contains(&store)
                        && crate::agy_swarm::coordinator_of(std::slice::from_ref(&store), &cid).is_some());
                if is_worker { continue; }
                let mut agy_title = None;
                let mut agy_row_state: Option<(bool, bool, bool)> = None;
                if let Some((rows, child_ids)) = agy_store_cache
                    .entry(store.clone())
                    .or_insert_with(|| load_agy_store_filter(&store))
                    .as_ref()
                {
                    if child_ids.contains(&cid) { continue; }
                    if let Some(row) = rows.iter().find(|r| r.id == cid) {
                        if row.killed || row.non_top_level || row.parent.is_some() { continue; }
                        if !row.workspaces.is_empty() && !row.workspaces.iter().any(|p| repo.matches(p)) { continue; }
                        agy_title = row.title.clone();
                        agy_row_state = Some((row.busy, row.waiting, row.explicit_idle));
                    }
                }
                let tx = agy_transcript_file(&store, &cid);
                let swarm_sum = crate::agy_swarm::load_summary(&store, &cid);
                let status = match &swarm_sum {
                    Some(sum) if sum.state == "needs_user" => FoundStatus::NeedsInput,
                    Some(sum) if crate::agy_swarm::is_active(sum) => FoundStatus::Running,
                    _ => match agy_row_state {
                        Some((_, true, _)) => FoundStatus::NeedsInput,
                        Some((true, false, _)) => FoundStatus::Running,
                        Some((false, false, explicit_idle)) => {
                            let tx_st = tx.as_deref().and_then(agy_transcript_status);
                            match tx_st {
                                Some(FoundStatus::Running)
                                    if explicit_idle && !tx.as_deref().is_some_and(|p| is_recent_file(p, now_u64(), 15)) => FoundStatus::Review,
                                Some(st) => st,
                                None => FoundStatus::Review,
                            }
                        }
                        None => tx.as_deref().and_then(agy_transcript_status).unwrap_or(FoundStatus::Running),
                    },
                };
                let mut s = FoundSession::new(FoundProvider::Antigravity, cid, pid, cwd.clone(), status);
                s.config_dir = Some(store); s.title = agy_title; s.transcript = tx; s.kind = Some("cli".to_owned()); s.proc_start = read_proc_start_ticks(&pdir, &pid_name);
                out.push(s);
            }
        }
    }
    out.extend(finalize_codex_procs(codex_procs, cfg, report));
    out
}

struct CodexProc { pid: u32, cwd: PathBuf, start_ticks: Option<String>, rollouts: Option<Vec<PathBuf>> }

fn finalize_codex_procs(procs: Vec<CodexProc>, cfg: &DiscoverConfig, report: &mut DiscoverReport) -> Vec<FoundSession> {
    let (mut claims, mut incomplete) = (HashMap::<String, usize>::new(), HashSet::<String>::new());
    for p in &procs {
        if p.start_ticks.is_none() || p.rollouts.is_none() { incomplete.insert(norm_path(&p.cwd)); }
        for f in p.rollouts.iter().flatten() { if let Some(tid) = codex_thread_id(f) { *claims.entry(tid).or_insert(0) += 1; } }
    }
    let (mut out, mut suppressed) = (Vec::new(), 0usize);
    for p in procs {
        if incomplete.contains(&norm_path(&p.cwd)) { suppressed += 1; continue; }
        let Some(file) = p.rollouts.as_ref().filter(|f| f.len() == 1).map(|f| &f[0]) else { continue };
        let Some(tid) = codex_thread_id(file).filter(|id| claims.get(id).copied() == Some(1)) else { continue };
        let Some(meta) = read_codex_first_meta(file) else { continue };
        if meta.get("source").and_then(Value::as_str) != Some("cli") || meta.get("id").and_then(Value::as_str) != Some(tid.as_str())
            || !meta.get("cwd").and_then(Value::as_str).is_some_and(|c| norm_path(Path::new(c)) == norm_path(&p.cwd))
        { continue; }
        let home = cfg.codex_homes.iter().find(|h| path_inside(&h.join("sessions"), file)).cloned();
        let mut s = FoundSession::new(FoundProvider::Codex, tid, p.pid, p.cwd, codex_rollout_status(file));
        s.account = home.as_deref().and_then(|h| dir_account_label(h, ".codex"));
        s.config_dir = home; s.transcript = Some(file.clone()); s.proc_start = p.start_ticks;
        out.push(s);
    }
    if suppressed > 0 { report.warnings.push(format!("Codex discovery suppressed {suppressed} session(s) due to incomplete /proc metadata")); }
    out
}

fn writable_codex_rollouts(pdir: &Path, roots: &[PathBuf], fallback: bool) -> Option<Vec<PathBuf>> {
    let mut found = Vec::new();
    for entry in fs::read_dir(pdir.join("fd")).ok()?.flatten() {
        let Some(fd) = entry.file_name().to_str().map(str::to_owned) else { continue };
        let Some(target) = read_proc_link(&entry.path(), fallback) else { continue };
        let name = target.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if !name.starts_with("rollout-") || !name.ends_with(".jsonl") || !roots.iter().any(|r| path_inside(r, &target)) { continue; }
        let Some(oct) = fs::read_to_string(pdir.join("fdinfo").join(fd)).ok().and_then(|s| s.lines().find_map(|l| l.strip_prefix("flags:")).map(|f| f.trim().to_owned())) else { continue };
        if u32::from_str_radix(&oct, 8).is_ok_and(|f| matches!(f & 3, 1 | 2)) && !found.contains(&target) { found.push(target); }
    }
    Some(found)
}

fn codex_thread_id(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let id = if stem.len() >= 36 { &stem[stem.len() - 36..] } else { stem };
    valid_session_id(id).then(|| id.to_owned())
}

fn read_codex_first_meta(file: &Path) -> Option<Value> {
    let mut line = String::new();
    BufReader::new(File::open(file).ok()?.take(CODEX_META_CAP)).read_line(&mut line).ok()?;
    let rec: Value = serde_json::from_str(line.trim()).ok()?;
    (rec.get("type").and_then(Value::as_str) == Some("session_meta")).then(|| rec.get("payload").cloned()).flatten()
}

fn codex_rollout_status(file: &Path) -> FoundStatus {
    for line in tail_lines(file, GROK_TAIL_BYTES).into_iter().flatten().rev() {
        if let Ok(v) = serde_json::from_str::<Value>(&line) {
            if v.get("type").and_then(Value::as_str) == Some("event_msg") {
                match v.pointer("/payload/type").and_then(Value::as_str) {
                    Some("task_complete" | "turn_aborted") => return FoundStatus::Review,
                    Some("task_started") => return FoundStatus::Running,
                    _ => {}
                }
            }
        }
    }
    FoundStatus::Review
}

/// Non-Linux (Windows) active Codex rollout scanner: inspects recent rollouts in today's and
/// yesterday's `CODEX_HOME/sessions/YYYY/MM/DD` directories when a live Codex process exists.
#[cfg(windows)]
fn scan_codex_rollouts(repo: &RepoMatcher, cfg: &DiscoverConfig, verify_pid: bool, _report: &mut DiscoverReport) -> Vec<FoundSession> {
    const RECENT_SECS: u64 = 600;
    if !verify_pid { return Vec::new(); }
    let Some(codex_pid) = crate::program::everyone_named().into_iter()
        .find(|(p, _, exe)| !cfg.own_pids.contains(p) && exe.to_ascii_lowercase().starts_with("codex"))
        .map(|(p, _, _)| p)
    else { return Vec::new() };
    let now = now_u64();
    let days = [crate::history::day(now), crate::history::day(now.saturating_sub(86_400))];
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for home in &cfg.codex_homes {
        let account = dir_account_label(home, ".codex");
        for day in &days {
            let dir = home.join("sessions").join(day.replace('-', "/"));
            let Ok(entries) = fs::read_dir(&dir) else { continue };
            for entry in entries.flatten().take(MAX_SCAN_ENTRIES) {
                let path = entry.path();
                let name = path.file_name().and_then(|n| n.to_str()).unwrap_or_default();
                if !name.starts_with("rollout-") || !name.ends_with(".jsonl") || !is_recent_file(&path, now, RECENT_SECS) { continue; }
                let Some(tid) = codex_thread_id(&path) else { continue };
                if !seen.insert(tid.clone()) { continue; }
                let Some(meta) = read_codex_first_meta(&path) else { continue };
                if meta.get("parent_thread_id").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
                    || meta.pointer("/source/subagent").is_some_and(|v| !v.is_null())
                { continue; }
                let Some(cwd_str) = meta.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
                let cwd = PathBuf::from(cwd_str);
                if !repo.matches(&cwd) { continue; }
                let status = codex_rollout_status(&path);
                if status != FoundStatus::Running { continue; }
                let mut s = FoundSession::new(FoundProvider::Codex, tid.clone(), codex_pid, cwd, status);
                s.account = account.clone();
                s.config_dir = Some(home.clone());
                s.transcript = Some(path);
                s.kind = meta.get("source").and_then(Value::as_str).map(str::to_owned);
                s.title = read_codex_index_title(home, &tid);
                out.push(s);
            }
        }
    }
    out
}

#[cfg(not(windows))]
fn scan_codex_rollouts(_repo: &RepoMatcher, _cfg: &DiscoverConfig, _verify_pid: bool, _report: &mut DiscoverReport) -> Vec<FoundSession> {
    Vec::new()
}

#[cfg(windows)]
fn read_codex_index_title(home: &Path, thread_id: &str) -> Option<String> {
    let idx = home.join("session_index.jsonl");
    for line in tail_lines(&idx, GROK_TAIL_BYTES)?.into_iter().rev() {
        let Ok(v) = serde_json::from_str::<Value>(&line) else { continue };
        if v.get("id").and_then(Value::as_str) == Some(thread_id) {
            if let Some(t) = json_str_any(&v, &["thread_name", "title"]).filter(|s| !s.is_empty()) {
                return Some(t.to_owned());
            }
        }
    }
    None
}

// ---- Grok discovery (F139) ----------------------------------------------------------------------

fn scan_grok_active_sessions<F: Fn(u32) -> bool>(repo: &RepoMatcher, cfg: &DiscoverConfig, is_alive: &F, verify_pid: bool, seen: &mut HashSet<String>, report: &mut DiscoverReport) -> Vec<FoundSession> {
    let mut out = Vec::new();
    for home in &cfg.grok_homes {
        let active = home.join("active_sessions.json");
        let Some(Value::Array(items)) = read_json(&active) else { continue };
        let account = dir_account_label(home, ".grok");
        if items.len() > MAX_SCAN_ENTRIES {
            report.truncated = true;
            report.warnings.push(format!("Grok active_sessions scan truncated at {MAX_SCAN_ENTRIES} entries in {}", active.display()));
        }
        let mut decoded_dirs: Option<HashMap<String, Vec<PathBuf>>> = None;
        for item in items.into_iter().take(MAX_SCAN_ENTRIES) {
            let Some(id) = item.get("session_id").and_then(Value::as_str).filter(|s| valid_session_id(s)) else { continue };
            let Some(pid) = live_pid(&item, &cfg.own_pids, is_alive) else { continue };
            if !pid_not_recycled(pid, json_u64(&item, "started_at"), None, verify_pid) { continue; }
            let Some(cwd_str) = item.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty()) else { continue };
            let cwd = PathBuf::from(cwd_str);
            if !repo.matches(&cwd) || !seen.insert(id.to_owned()) { continue; }
            let sdir = find_grok_session_dir(home, cwd_str, id, &mut decoded_dirs);
            let (ev, hist) = (sdir.as_ref().map(|d| d.join("events.jsonl")), sdir.as_ref().map(|d| d.join("chat_history.jsonl")));
            let mut s = FoundSession::new(FoundProvider::Grok, id.to_owned(), pid, cwd, grok_status(ev.as_deref(), hist.as_deref()));
            s.account = account.clone(); s.config_dir = Some(home.clone());
            s.title = sdir.as_ref().and_then(|d| read_grok_summary_title(d));
            s.transcript = hist.filter(|p| p.is_file()).or_else(|| ev.filter(|p| p.is_file()));
            out.push(s);
        }
    }
    out
}

fn find_grok_session_dir(
    home: &Path, cwd: &str, id: &str, cache: &mut Option<HashMap<String, Vec<PathBuf>>>,
) -> Option<PathBuf> {
    let root = home.join("sessions");
    let exact = root.join(percent_encode(cwd)).join(id);
    if exact.is_dir() { return Some(exact); }
    let map = cache.get_or_insert_with(|| {
        let mut m: HashMap<String, Vec<PathBuf>> = HashMap::new();
        for e in fs::read_dir(&root).into_iter().flatten().flatten() {
            if !e.file_type().is_ok_and(|t| t.is_dir()) { continue; }
            let Some(name) = e.file_name().to_str().map(str::to_owned) else { continue };
            m.entry(norm_path(Path::new(&percent_decode(&name)))).or_default().push(e.path());
        }
        m
    });
    let want = norm_path(Path::new(cwd));
    map.get(&want)?.iter().map(|d| d.join(id)).find(|p| p.is_dir())
}

fn parse_grok_events_path(path: &Path) -> Option<(String, PathBuf, PathBuf)> {
    if path.file_name()?.to_str()? != "events.jsonl" { return None; }
    let sdir = path.parent()?;
    let id = sdir.file_name()?.to_str().filter(|s| valid_session_id(s))?;
    let sessions_dir = sdir.parent()?.parent()?;
    if sessions_dir.file_name()?.to_str()? != "sessions" { return None; }
    Some((id.to_owned(), sdir.to_path_buf(), sessions_dir.parent()?.to_path_buf()))
}

fn read_grok_summary_title(sdir: &Path) -> Option<String> {
    json_str(&read_json(&sdir.join("summary.json"))?, "session_summary").map(str::to_owned)
}

fn grok_status(events_file: Option<&Path>, history_file: Option<&Path>) -> FoundStatus {
    if let Some(lines) = events_file.and_then(|p| tail_lines(p, GROK_TAIL_BYTES)) {
        for line in lines.iter().rev() {
            let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
            match v.get("type").and_then(Value::as_str).unwrap_or_default() {
                "turn_ended" => return FoundStatus::Review,
                "permission_requested" => return FoundStatus::NeedsInput,
                "phase_changed" if v.get("phase").and_then(Value::as_str) == Some("permission_prompt") => return FoundStatus::NeedsInput,
                "tool_started" => {
                    let tool = json_str_any(&v, &["tool_name", "tool", "name"]).unwrap_or_default();
                    return if matches!(tool, "ask_user_question" | "ask_question" | "exit_plan_mode") { FoundStatus::NeedsInput } else { FoundStatus::Running };
                }
                "turn_started" | "loop_started" | "tool_completed" | "first_token" | "permission_resolved" | "phase_changed" => return FoundStatus::Running,
                _ => {}
            }
        }
    }
    if let Some(v) = history_file.and_then(|p| tail_lines(p, GROK_TAIL_BYTES)).and_then(|mut l| l.pop()).and_then(|s| serde_json::from_str::<Value>(&s).ok()) {
        if v.get("type").and_then(Value::as_str) == Some("assistant") && v.get("tool_calls").and_then(Value::as_array).is_none_or(Vec::is_empty) {
            return FoundStatus::Review;
        }
    }
    FoundStatus::Running
}

// ---- Antigravity discovery (F139 — read-only, mtime/size-cached WAL copy) -----------------------

fn scan_antigravity_stores<F: Fn(u32) -> bool>(
    repo: &RepoMatcher, cfg: &DiscoverConfig, is_alive: &F,
    agy_workers: &HashMap<String, crate::agy_swarm::SwarmWorkerLink>,
    seen: &mut HashSet<String>, report: &mut DiscoverReport,
) -> Vec<FoundSession> {
    let (mut out, now) = (Vec::new(), now_u64());
    for store in &cfg.agy_stores {
        let Some(pid) = agy_daemon_pid(store, &cfg.own_pids, is_alive) else { continue };
        let db = store.join("conversation_summaries.db");
        let items = if db.is_file() {
            agy_summaries_immutable(store, &db, repo, pid, now, agy_workers, report)
        } else {
            agy_last_conversations_fallback(store, repo, pid, now, agy_workers)
        };
        for item in items { if seen.insert(item.session_id.clone()) { out.push(item); } }
    }
    out
}

fn agy_daemon_pid<F: Fn(u32) -> bool>(store: &Path, own: &HashSet<u32>, is_alive: &F) -> Option<u32> {
    if let Some(pid) = read_trimmed(&store.join("antigravity-cli-daemon.pid")).and_then(|t| t.parse::<u32>().ok()).filter(|&p| p > 0 && !own.contains(&p) && is_alive(p)) {
        return Some(pid);
    }
    let mut hubs: Vec<_> = fs::read_dir(store.join("daemon")).into_iter().flatten().flatten().filter_map(|e| {
        let name = e.file_name().to_str()?.to_owned();
        (name.starts_with("hub_") && name.ends_with(".json")).then(|| {
            let mt = e.metadata().ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
            Some((mt, e.path()))
        }).flatten()
    }).collect();
    hubs.sort_by_key(|a| std::cmp::Reverse(a.0));
    hubs.into_iter().find_map(|(_, f)| live_pid(&read_json(&f)?, own, is_alive))
}

struct TempDirGuard(PathBuf);
impl Drop for TempDirGuard { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

struct ImmutableSqlite { conn: Connection, _temp_dir: Option<TempDirGuard> }

fn wal_sidecar_path(db: &Path) -> PathBuf { let mut os = db.as_os_str().to_os_string(); os.push("-wal"); PathBuf::from(os) }
fn meta_stamp(m: &fs::Metadata) -> (Option<u128>, u64) { (m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()), m.len()) }

fn sweep_stale_wal_temp_dirs() {
    static SWEPT: OnceLock<()> = OnceLock::new();
    SWEPT.get_or_init(|| {
        let Ok(entries) = fs::read_dir(env::temp_dir()) else { return };
        let me = std::process::id();
        #[cfg(unix)]
        let my_uid = unsafe { libc::geteuid() }; // SAFETY: geteuid has no preconditions.
        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(s) = name.to_str() else { continue };
            let Some(rest) = s.strip_prefix("entomatica-sqlite-") else { continue };
            let Some((pid_s, _)) = rest.split_once('-') else { continue };
            let Ok(pid) = pid_s.parse::<u32>() else { continue };
            if pid == me || is_process_alive(pid) { continue; }
            let path = entry.path();
            if is_symlink_or_reparse(&path) { continue; }
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            if !meta.is_dir() { continue; }
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                if meta.uid() != my_uid { continue; }
            }
            let _ = fs::remove_dir_all(&path);
        }
    });
}

fn create_private_temp_dir(prefix: &str) -> Option<PathBuf> {
    let suffix = random_hex(8).ok()?;
    let path = env::temp_dir().join(format!("{prefix}-{}-{suffix}", std::process::id()));
    #[cfg(unix)] { use std::os::unix::fs::DirBuilderExt; fs::DirBuilder::new().mode(0o700).create(&path).ok()?; }
    #[cfg(not(unix))] { fs::create_dir(&path).ok()?; }
    Some(path)
}

fn open_immutable_conn(path: &Path) -> Option<Connection> {
    Connection::open_with_flags(sqlite_immutable_uri(path), OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_URI | OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()
}

/// Opens an Antigravity SQLite DB read-only. When a non-empty `-wal` exists, copies `.db` + `-wal`
/// into an ephemeral private temp dir (reclaimed immediately on drop rather than cached in a static)
/// with a size cap and torn-read retry so zero `-shm`/`-wal` sidecars are created in provider dirs
/// and zero temp copies leak at process exit.
fn open_sqlite_immutable(path: &Path, report: &mut DiscoverReport) -> Option<ImmutableSqlite> {
    sweep_stale_wal_temp_dirs();
    let wal_path = wal_sidecar_path(path);
    if let Some(wm) = fs::metadata(&wal_path).ok().filter(|m| m.is_file() && m.len() > 0) {
        let db_len = fs::metadata(path).ok().map_or(0, |m| m.len());
        if db_len.saturating_add(wm.len()) > MAX_WAL_COPY_BYTES {
            report.warnings.push(format!("Antigravity SQLite WAL copy skipped: {} + -wal exceeds {} MiB", path.display(), MAX_WAL_COPY_BYTES >> 20));
            return None;
        }
        for attempt in 0..2 {
            let before_db = fs::metadata(path).ok().map(|m| meta_stamp(&m));
            let before_wal = fs::metadata(&wal_path).ok().map(|m| meta_stamp(&m));
            let Some(dir_path) = create_private_temp_dir("entomatica-sqlite") else {
                report.warnings.push(format!("Antigravity SQLite WAL copy skipped: failed to create temp dir for {}", path.display()));
                return None;
            };
            let (guard, copy_db) = (TempDirGuard(dir_path.clone()), dir_path.join(path.file_name()?));
            if let Err(err) = fs::copy(path, &copy_db).and_then(|_| fs::copy(&wal_path, wal_sidecar_path(&copy_db))) {
                if attempt == 0 { continue; }
                report.warnings.push(format!("Antigravity SQLite WAL copy failed for {}: {err}", path.display()));
                return None;
            }
            if attempt == 0 && (before_db != fs::metadata(path).ok().map(|m| meta_stamp(&m)) || before_wal != fs::metadata(&wal_path).ok().map(|m| meta_stamp(&m))) { continue; }
            let rw = match Connection::open_with_flags(&copy_db, OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX) {
                Ok(c) => c,
                Err(err) if attempt == 0 => { let _ = err; continue; }
                Err(err) => { report.warnings.push(format!("Antigravity SQLite WAL copy open failed for {}: {err}", path.display())); return None; }
            };
            if rw.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);").is_ok() {
                drop(rw);
                if let Some(conn) = open_immutable_conn(&copy_db) { return Some(ImmutableSqlite { conn, _temp_dir: Some(guard) }); }
            } else { return Some(ImmutableSqlite { conn: rw, _temp_dir: Some(guard) }); }
        }
        return None;
    }
    Some(ImmutableSqlite { conn: open_immutable_conn(path)?, _temp_dir: None })
}

fn sqlite_immutable_uri(path: &Path) -> String {
    let fwd = forward(&strip_verbatim(path));
    let mut parts = Vec::new();
    for (idx, seg) in fwd.split('/').enumerate() {
        let is_win_drive = idx == 0 && seg.len() == 2 && seg.as_bytes()[0].is_ascii_alphabetic() && seg.as_bytes()[1] == b':';
        if is_win_drive { parts.push(seg.to_owned()); } else { parts.push(percent_encode(seg)); }
    }
    let enc = parts.join("/");
    if enc.starts_with('/') { format!("file://{enc}?immutable=1") } else { format!("file:///{enc}?immutable=1") }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct AgySummaryStamp {
    db_mtime: Option<u128>, db_len: u64, db_change_counter: Option<u32>,
    wal_mtime: Option<u128>, wal_len: u64,
}

#[derive(Clone, Debug)]
struct AgySummaryRow {
    id: String, title: Option<String>, busy: bool, waiting: bool, killed: bool,
    explicit_idle: bool, non_top_level: bool, is_cli: bool, parent: Option<String>, workspaces: Vec<PathBuf>,
    preview: String, last_modified: Option<i64>, last_user_input: Option<i64>,
}

#[derive(Clone, Debug)]
pub(crate) struct AgySummaryState {
    pub explicit_idle: bool,
    pub busy: bool,
    pub waiting: bool,
    pub killed: bool,
    pub last_user_input: Option<i64>,
}

#[derive(Clone, Debug)]
pub(crate) struct AgySummaryPrompt {
    pub id: String,
    pub preview: String,
    pub workspaces: Vec<PathBuf>,
    pub last_modified: Option<i64>,
    pub last_user_input: Option<i64>,
}

#[derive(Clone, Debug)]
pub(crate) struct AgyChildInfo {
    pub id: String,
    pub title: Option<String>,
    pub busy: bool,
    pub waiting: bool,
    pub killed: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct AgyDiskLink {
    active: bool,
    killed: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct AgyDiskStamp {
    members: Option<(Option<u128>, u64)>,
    subagents_dir: Option<Option<u128>>,
    subagents_files: Vec<(String, Option<u128>, u64)>,
}

struct CachedAgyDisk {
    stamp: AgyDiskStamp,
    links: Arc<Vec<(String, AgyDiskLink)>>,
}

struct CachedAgySummaries { stamp: AgySummaryStamp, rows: Arc<Vec<AgySummaryRow>>, truncated: bool }

static AGY_SUMMARY_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedAgySummaries>>> = OnceLock::new();
static AGY_DISK_CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedAgyDisk>>> = OnceLock::new();

fn dir_mtime_nanos(path: &Path) -> Option<Option<u128>> {
    let meta = fs::symlink_metadata(path).ok()?;
    if is_symlink_or_reparse(path) || !meta.is_dir() { return None; }
    Some(meta.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_nanos()))
}

fn agy_disk_stamp(sys_dir: &Path) -> AgyDiskStamp {
    let members_path = sys_dir.join("swarm").join("members.json");
    let members = fs::symlink_metadata(&members_path).ok()
        .filter(|m| !is_symlink_or_reparse(&members_path) && m.is_file())
        .map(|m| meta_stamp(&m));
    let sub_dir = sys_dir.join("subagents");
    let subagents_dir = dir_mtime_nanos(&sub_dir);
    let mut subagents_files = Vec::new();
    if subagents_dir.is_some() {
        for entry in fs::read_dir(&sub_dir).into_iter().flatten().flatten().take(MAX_SCAN_ENTRIES) {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") { continue; }
            if let Ok(meta) = fs::symlink_metadata(&path) {
                if meta.is_file() && !is_symlink_or_reparse(&path) {
                    let name = entry.file_name().to_string_lossy().into_owned();
                    let (mt, len) = meta_stamp(&meta);
                    subagents_files.push((name, mt, len));
                }
            }
        }
        subagents_files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    }
    AgyDiskStamp { members, subagents_dir, subagents_files }
}

fn merge_disk_link(map: &mut HashMap<String, AgyDiskLink>, child_id: String, link: AgyDiskLink) {
    let slot = map.entry(child_id).or_insert(link);
    if link.killed {
        slot.killed = true;
        slot.active = false;
    } else if !slot.killed {
        slot.active |= link.active;
    }
}

fn agy_disk_children(store: &Path, parent_conv: &str) -> Arc<Vec<(String, AgyDiskLink)>> {
    if !valid_session_id(parent_conv) { return Arc::new(Vec::new()); }
    let sys_dir = store.join("brain").join(parent_conv).join(".system_generated");
    let stamp = agy_disk_stamp(&sys_dir);
    if stamp.members.is_none() && stamp.subagents_dir.is_none() {
        return Arc::new(Vec::new());
    }
    let cache = AGY_DISK_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().ok().and_then(|g| g.get(&sys_dir).filter(|e| e.stamp == stamp).map(|e| Arc::clone(&e.links))) {
        return hit;
    }
    let mut links: HashMap<String, AgyDiskLink> = HashMap::new();
    if stamp.members.is_some() {
        if let Some(members) = read_json(&sys_dir.join("swarm").join("members.json")).and_then(|v| v.get("members").and_then(Value::as_object).cloned()) {
            for (_, v) in members {
                if v.get("role").and_then(Value::as_str).is_some_and(|r| r.eq_ignore_ascii_case("coordinator")) { continue; }
                let Some(cid) = v.get("conversation_id").and_then(Value::as_str).map(str::trim).filter(|s| valid_session_id(s) && *s != parent_conv) else { continue };
                let phase = v.get("phase").and_then(Value::as_str).unwrap_or_default().trim();
                let desired = v.get("desired_state").and_then(Value::as_str).unwrap_or_default().trim();
                let wake_mode = v.get("wake_mode").and_then(Value::as_str).unwrap_or_default().trim();
                let killed = v.get("killed") == Some(&Value::Bool(true))
                    || phase.eq_ignore_ascii_case("KILLED")
                    || desired.eq_ignore_ascii_case("KILLED")
                    || phase.eq_ignore_ascii_case("STOPPED");
                let parked = phase.eq_ignore_ascii_case("WAITING")
                    || (phase.eq_ignore_ascii_case("RUNNING") && matches!(wake_mode, "mentions" | "anything"));
                let active = !killed && !parked && phase.eq_ignore_ascii_case("RUNNING") && (wake_mode.is_empty() || wake_mode == "working");
                merge_disk_link(&mut links, cid.to_owned(), AgyDiskLink { active, killed });
            }
        }
    }
    if stamp.subagents_dir.is_some() {
        let sub_dir = sys_dir.join("subagents");
        for (name, _, _) in &stamp.subagents_files {
            let sub_path = sub_dir.join(name);
            let Some(v) = read_json(&sub_path) else { continue };
            let cid = v.get("conversationId").and_then(Value::as_str).map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| sub_path.file_stem().and_then(|s| s.to_str()))
                .filter(|s| valid_session_id(s) && *s != parent_conv);
            let Some(cid) = cid else { continue };
            let killed = v.get("state").and_then(Value::as_str) == Some("SUBAGENT_STATE_KILLED");
            merge_disk_link(&mut links, cid.to_owned(), AgyDiskLink { active: false, killed });
        }
    }
    let mut out: Vec<(String, AgyDiskLink)> = links.into_iter().collect();
    out.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let arc = Arc::new(out);
    if let Ok(mut g) = cache.lock() {
        if g.len() >= MAX_DISK_CACHE_ENTRIES { g.clear(); }
        g.insert(sys_dir, CachedAgyDisk { stamp, links: Arc::clone(&arc) });
    }
    arc
}

fn sqlite_change_counter(path: &Path) -> Option<u32> {
    let mut buf = [0u8; 28];
    let mut f = File::open(path).ok()?;
    f.read_exact(&mut buf).ok()?;
    Some(u32::from_be_bytes([buf[24], buf[25], buf[26], buf[27]]))
}

fn agy_summary_stamp(db: &Path) -> AgySummaryStamp {
    let (db_mtime, db_len) = fs::metadata(db).ok().map(|m| meta_stamp(&m)).unwrap_or((None, 0));
    let (wal_mtime, wal_len) = fs::metadata(wal_sidecar_path(db)).ok().filter(|m| m.is_file()).map(|m| meta_stamp(&m)).unwrap_or((None, 0));
    AgySummaryStamp { db_mtime, db_len, db_change_counter: sqlite_change_counter(db), wal_mtime, wal_len }
}

fn load_agy_summaries(db: &Path, report: &mut DiscoverReport) -> Option<(Arc<Vec<AgySummaryRow>>, bool)> {
    let stamp = agy_summary_stamp(db);
    let cache = AGY_SUMMARY_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(hit) = cache.lock().ok().and_then(|g| g.get(db).filter(|e| e.stamp == stamp).map(|e| (Arc::clone(&e.rows), e.truncated))) {
        return Some(hit);
    }
    let sqlite = open_sqlite_immutable(db, report)?;
    let mut extra_parents: HashMap<String, String> = HashMap::new();
    if let Ok(mut ps) = sqlite.conn.prepare("SELECT conversation_id, parent_id FROM conversation_parents LIMIT ?1") {
        let cap = (MAX_SCAN_ENTRIES * 2) as i64;
        if let Ok(iter) = ps.query_map([cap], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))) {
            for (cid, pid) in iter.flatten() {
                if valid_session_id(&cid) && valid_session_id(&pid) && cid != pid { extra_parents.insert(cid, pid); }
            }
        }
    }
    let mut stmt = sqlite.conn.prepare(
        "SELECT conversation_id, title, status, COALESCE(not_fully_idle, 0), workspace_uris, \
                COALESCE(killed, 0), COALESCE(has_waiting_steps, 0), \
                COALESCE(NULLIF(parent_conversation_id, ''), NULLIF(spawner_conversation_id, ''), ''), \
                COALESCE(preview, ''), COALESCE(last_modified_time, ''), COALESCE(last_user_input_time, ''), \
                COALESCE(non_top_level, 0), COALESCE(source, ''), COALESCE(app_data_dir, '') \
         FROM conversation_summaries LIMIT ?1",
    ).or_else(|_| sqlite.conn.prepare(
        "SELECT conversation_id, title, status, COALESCE(not_fully_idle, 0), workspace_uris, \
                COALESCE(killed, 0), COALESCE(has_waiting_steps, 0), \
                COALESCE(NULLIF(parent_conversation_id, ''), NULLIF(spawner_conversation_id, ''), ''), \
                COALESCE(preview, ''), COALESCE(last_modified_time, ''), COALESCE(last_user_input_time, ''), \
                0, '', '' \
         FROM conversation_summaries LIMIT ?1",
    )).or_else(|_| sqlite.conn.prepare(
        "SELECT conversation_id, title, status, COALESCE(not_fully_idle, 0), workspace_uris, \
                COALESCE(killed, 0), COALESCE(has_waiting_steps, 0), \
                COALESCE(NULLIF(parent_conversation_id, ''), NULLIF(spawner_conversation_id, ''), ''), \
                '', '', '', \
                COALESCE(non_top_level, 0), COALESCE(source, ''), COALESCE(app_data_dir, '') \
         FROM conversation_summaries LIMIT ?1",
    )).or_else(|_| sqlite.conn.prepare(
        "SELECT conversation_id, title, status, COALESCE(not_fully_idle, 0), workspace_uris, \
                COALESCE(killed, 0), COALESCE(has_waiting_steps, 0), \
                COALESCE(NULLIF(parent_conversation_id, ''), NULLIF(spawner_conversation_id, ''), ''), \
                '', '', '', 0, '', '' \
         FROM conversation_summaries LIMIT ?1",
    )).or_else(|_| sqlite.conn.prepare(
        "SELECT conversation_id, title, status, COALESCE(not_fully_idle, 0), workspace_uris, \
                COALESCE(killed, 0), 0, COALESCE(parent_conversation_id, ''), '', '', '', 0, '', '' \
         FROM conversation_summaries LIMIT ?1",
    )).or_else(|_| sqlite.conn.prepare(
        "SELECT conversation_id, title, status, 0, workspace_uris, 0, 0, '', '', '', '', 0, '', '' \
         FROM conversation_summaries LIMIT ?1",
    )).ok()?;
    struct RawAgyRow {
        id: String, title: String, status_str: String, not_idle: i64, uris_json: String,
        killed_i: i64, waiting_i: i64, raw_parent: String, preview: String, raw_mod: String,
        raw_input: String, non_top_level_i: i64, source: String, app_data_dir: String,
    }
    let limit = (MAX_SCAN_ENTRIES + 1) as i64;
    let rows = stmt.query_map([limit], |r| Ok(RawAgyRow {
        id: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
        title: r.get::<_, Option<String>>(1)?.unwrap_or_default(),
        status_str: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
        not_idle: r.get::<_, Option<i64>>(3)?.unwrap_or(0),
        uris_json: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
        killed_i: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
        waiting_i: r.get::<_, Option<i64>>(6)?.unwrap_or(0),
        raw_parent: r.get::<_, Option<String>>(7)?.unwrap_or_default(),
        preview: r.get::<_, Option<String>>(8)?.unwrap_or_default(),
        raw_mod: r.get::<_, Option<String>>(9)?.unwrap_or_default(),
        raw_input: r.get::<_, Option<String>>(10)?.unwrap_or_default(),
        non_top_level_i: r.get::<_, Option<i64>>(11)?.unwrap_or(0),
        source: r.get::<_, Option<String>>(12)?.unwrap_or_default(),
        app_data_dir: r.get::<_, Option<String>>(13)?.unwrap_or_default(),
    })).ok()?;

    let (mut parsed, mut truncated) = (Vec::new(), false);
    for (scanned, raw) in rows.flatten().enumerate() {
        if scanned >= MAX_SCAN_ENTRIES { truncated = true; break; }
        if !valid_session_id(&raw.id) { continue; }
        let parent = (!raw.raw_parent.trim().is_empty() && raw.raw_parent.trim() != raw.id && valid_session_id(raw.raw_parent.trim()))
            .then(|| raw.raw_parent.trim().to_owned())
            .or_else(|| extra_parents.remove(&raw.id));
        let workspaces: Vec<PathBuf> = serde_json::from_str::<Vec<String>>(&raw.uris_json).unwrap_or_default().into_iter().filter_map(|u| parse_workspace_uri(&u)).collect();
        let up = raw.status_str.to_ascii_uppercase();
        let killed = raw.killed_i != 0;
        let waiting = !killed && (raw.waiting_i != 0 || up.contains("WAIT"));
        let busy = !killed && (waiting || raw.not_idle != 0 || up.contains("RUNNING") || up.contains("BUSY") || up.contains("CANCELING"));
        let explicit_idle = !killed && !busy && !waiting && up.contains("IDLE");
        let non_top_level = raw.non_top_level_i != 0;
        let is_cli = raw.source.eq_ignore_ascii_case("CORTEX_TRAJECTORY_SOURCE_CLI") || raw.app_data_dir.eq_ignore_ascii_case("antigravity-cli");
        let last_modified = crate::util::time::parse_iso8601_secs(&raw.raw_mod);
        let last_user_input = crate::util::time::parse_iso8601_secs(&raw.raw_input);
        parsed.push(AgySummaryRow {
            id: raw.id, title: (!raw.title.trim().is_empty()).then(|| raw.title.trim().to_owned()), busy, waiting, killed,
            explicit_idle, non_top_level, is_cli, parent, workspaces, preview: raw.preview, last_modified, last_user_input,
        });
    }
    // Include any conversation_parents edges whose child was not in the summaries table slice.
    for (cid, pid) in extra_parents {
        if parsed.len() >= MAX_SCAN_ENTRIES { break; }
        if !parsed.iter().any(|r| r.id == cid) {
            parsed.push(AgySummaryRow {
                id: cid, title: None, busy: false, waiting: false, killed: false,
                explicit_idle: false, non_top_level: true, is_cli: false, parent: Some(pid), workspaces: Vec::new(),
                preview: String::new(), last_modified: None, last_user_input: None,
            });
        }
    }
    let rows = Arc::new(parsed);
    if let Ok(mut g) = cache.lock() { if g.len() >= MAX_SUMMARY_CACHE_ENTRIES { g.clear(); } g.insert(db.to_path_buf(), CachedAgySummaries { stamp, rows: Arc::clone(&rows), truncated }); }
    Some((rows, truncated))
}

fn load_agy_store_filter(store: &Path) -> Option<(Arc<Vec<AgySummaryRow>>, HashSet<String>)> {
    let db = store.join("conversation_summaries.db");
    if !db.is_file() { return None; }
    let mut ignored = DiscoverReport::default();
    let (rows, _) = load_agy_summaries(&db, &mut ignored)?;
    let mut child_ids = HashSet::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: std::collections::VecDeque<(String, usize)> = rows.iter()
        .map(|r| { visited.insert(r.id.clone()); (r.id.clone(), 0usize) })
        .collect();
    while let Some((cur, depth)) = queue.pop_front() {
        if depth >= MAX_AGY_TREE_DEPTH || visited.len() >= MAX_SCAN_ENTRIES * 2 { continue; }
        for (cid, link) in agy_disk_children(store, &cur).iter() {
            child_ids.insert(cid.clone());
            if link.killed { continue; }
            if visited.len() < MAX_SCAN_ENTRIES * 2 && visited.insert(cid.clone()) {
                queue.push_back((cid.clone(), depth + 1));
            }
        }
    }
    Some((rows, child_ids))
}

/// Returns the parent conversation ID recorded in `conversation_summaries.db` (or
/// `conversation_parents`) for `session`, if any.
pub(crate) fn agy_parent_of(stores: &[PathBuf], session: &str) -> Option<String> {
    if !valid_session_id(session) { return None; }
    for store in stores {
        let db = store.join("conversation_summaries.db");
        if !db.is_file() { continue; }
        let mut ignored = DiscoverReport::default();
        let Some((rows, _)) = load_agy_summaries(&db, &mut ignored) else { continue };
        if let Some(parent) = rows.iter().find(|r| r.id == session).and_then(|r| r.parent.clone()) {
            return Some(parent);
        }
    }
    None
}

/// Read-only cached conversation summary previews from `conversation_summaries.db`, used by
/// `agy.rs` as a fallback when a retried session's `transcript.jsonl` no longer starts at step 0.
pub(crate) fn agy_summary_prompts_for(store: &Path) -> Vec<AgySummaryPrompt> {
    let db = store.join("conversation_summaries.db");
    if !db.is_file() { return Vec::new(); }
    let mut ignored = DiscoverReport::default();
    let Some((rows, _)) = load_agy_summaries(&db, &mut ignored) else { return Vec::new() };
    rows.iter().map(|r| AgySummaryPrompt {
        id: r.id.clone(),
        preview: r.preview.clone(),
        workspaces: r.workspaces.clone(),
        last_modified: r.last_modified,
        last_user_input: r.last_user_input,
    }).collect()
}

/// Read-only cached summary state for one conversation in `store/conversation_summaries.db`.
pub(crate) fn agy_summary_state_for(store: &Path, session: &str) -> Option<AgySummaryState> {
    if !valid_session_id(session) { return None; }
    let db = store.join("conversation_summaries.db");
    if !db.is_file() { return None; }
    let mut ignored = DiscoverReport::default();
    let (rows, _) = load_agy_summaries(&db, &mut ignored)?;
    let row = rows.iter().find(|r| r.id == session)?;
    Some(AgySummaryState {
        explicit_idle: row.explicit_idle,
        busy: row.busy,
        waiting: row.waiting,
        killed: row.killed,
        last_user_input: row.last_user_input,
    })
}

/// Reads the trailing transcript status and mtime (Unix seconds) for one Antigravity conversation.
pub(crate) fn agy_transcript_status_of(store: &Path, session: &str) -> Option<(FoundStatus, u64)> {
    let tx = agy_transcript_file(store, session)?;
    let mtime = fs::metadata(&tx).ok()?.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_secs();
    agy_transcript_status(&tx).map(|st| (st, mtime))
}

/// Read-only cached `(children_by_parent, status_by_id)` from `conversation_summaries.db` and
/// `conversation_parents`, used by `agents.rs` to surface subagents, swarm workers, and workflow
/// child agents.
pub(crate) fn agy_summary_index_for(store: &Path) -> (HashMap<String, Vec<AgyChildInfo>>, HashMap<String, AgyChildInfo>) {
    let db = store.join("conversation_summaries.db");
    if !db.is_file() { return (HashMap::new(), HashMap::new()); }
    let mut ignored = DiscoverReport::default();
    let Some((rows, _)) = load_agy_summaries(&db, &mut ignored) else { return (HashMap::new(), HashMap::new()) };
    let (mut by_parent, mut by_id): (HashMap<String, Vec<AgyChildInfo>>, HashMap<String, AgyChildInfo>) = (HashMap::new(), HashMap::new());
    for row in rows.iter() {
        let info = AgyChildInfo {
            id: row.id.clone(), title: row.title.clone(), busy: row.busy, waiting: row.waiting, killed: row.killed,
        };
        by_id.insert(row.id.clone(), info.clone());
        if let Some(parent) = &row.parent {
            by_parent.entry(parent.clone()).or_default().push(info);
        }
    }
    (by_parent, by_id)
}

/// Returns true if an Antigravity conversation has any live non-killed child/swarm worker on disk
/// (`swarm/members.json`, `subagents/*.json`) or in `conversation_summaries.db`.
/// Parked swarm workers (`phase == "WAITING"` or `wake_mode` in `mentions`/`anything`) count as
/// active only when SQLite reports `!killed && (busy || waiting)`. Killed parents never revive.
pub(crate) fn agy_has_active_work_in(stores: &[PathBuf], session: &str) -> bool {
    if !valid_session_id(session) { return false; }
    for store in stores {
        let (by_parent, by_id) = agy_summary_index_for(store);
        if by_id.get(session).is_some_and(|r| r.killed) { continue; }
        if crate::agy_swarm::load_summary(store, session).is_some_and(|s| crate::agy_swarm::is_active(&s)) {
            return true;
        }
        let mut seen = HashSet::from([session.to_owned()]);
        let mut queue = std::collections::VecDeque::from([(session.to_owned(), 0usize)]);
        while let Some((cur, depth)) = queue.pop_front() {
            if depth >= MAX_AGY_TREE_DEPTH || seen.len() >= MAX_AGY_TREE_NODES { continue; }
            let mut merged: HashMap<String, AgyDiskLink> = HashMap::new();
            for (cid, link) in agy_disk_children(store, &cur).iter() {
                merge_disk_link(&mut merged, cid.clone(), *link);
            }
            if let Some(kids) = by_parent.get(&cur) {
                for kid in kids {
                    if !kid.killed {
                        merge_disk_link(&mut merged, kid.id.clone(), AgyDiskLink { active: false, killed: false });
                    } else {
                        merge_disk_link(&mut merged, kid.id.clone(), AgyDiskLink { active: false, killed: true });
                    }
                }
            }
            for (cid, link) in merged {
                if cid == session { continue; }
                let db_row = by_id.get(&cid);
                if link.killed || db_row.is_some_and(|r| r.killed) { continue; }
                if db_row.is_some_and(|r| r.busy || r.waiting) || link.active { return true; }
                if seen.len() < MAX_AGY_TREE_NODES && seen.insert(cid.clone()) {
                    queue.push_back((cid, depth + 1));
                }
            }
        }
    }
    false
}

fn agy_summaries_immutable(
    store: &Path, db: &Path, repo: &RepoMatcher, pid: u32, now: u64,
    agy_workers: &HashMap<String, crate::agy_swarm::SwarmWorkerLink>, report: &mut DiscoverReport,
) -> Vec<FoundSession> {
    let Some((rows, truncated)) = load_agy_summaries(db, report) else { return Vec::new() };
    if truncated {
        report.truncated = true;
        report.warnings.push(format!("Antigravity summaries scan truncated at {MAX_SCAN_ENTRIES} entries in {}", db.display()));
    }
    let row_by_id: HashMap<&str, &AgySummaryRow> = rows.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut parent_of: HashMap<String, String> = rows.iter()
        .filter_map(|r| Some((r.id.clone(), r.parent.clone()?)))
        .collect();
    for (worker_id, link) in agy_workers {
        if link.store == store {
            parent_of.entry(worker_id.clone()).or_insert_with(|| link.coordinator_id.clone());
        }
    }
    let mut disk_links: HashMap<String, AgyDiskLink> = HashMap::new();
    let mut visited: HashSet<String> = HashSet::new();
    let mut queue: std::collections::VecDeque<(String, usize)> = rows.iter()
        .map(|r| { visited.insert(r.id.clone()); (r.id.clone(), 0usize) })
        .collect();
    while let Some((cur, depth)) = queue.pop_front() {
        if depth >= MAX_AGY_TREE_DEPTH || visited.len() >= MAX_SCAN_ENTRIES * 2 { continue; }
        for (cid, link) in agy_disk_children(store, &cur).iter() {
            merge_disk_link(&mut disk_links, cid.clone(), *link);
            // Keep parent_of edge even if parent/child is killed so workers never leak as top-level sessions.
            parent_of.entry(cid.clone()).or_insert_with(|| cur.clone());
            if link.killed || row_by_id.get(cid.as_str()).is_some_and(|r| r.killed) { continue; }
            if visited.len() < MAX_SCAN_ENTRIES * 2 && visited.insert(cid.clone()) {
                queue.push_back((cid.clone(), depth + 1));
            }
        }
    }
    let (mut active_ancestors, mut waiting_ancestors) = (HashSet::<String>::new(), HashSet::<String>::new());
    let mut active_nodes: HashMap<String, (bool, bool)> = HashMap::new();
    for row in rows.iter() {
        if row.killed || disk_links.get(&row.id).is_some_and(|l| l.killed) { continue; }
        if row.busy || row.waiting {
            active_nodes.insert(row.id.clone(), (row.busy, row.waiting));
        }
    }
    for (cid, link) in &disk_links {
        if link.killed || !link.active || row_by_id.get(cid.as_str()).is_some_and(|r| r.killed) { continue; }
        let entry = active_nodes.entry(cid.clone()).or_insert((false, false));
        entry.0 = true;
    }
    for (cid, (busy, waiting)) in active_nodes {
        let mut seen = HashSet::from([cid.clone()]);
        let mut cur = parent_of.get(&cid).map(String::as_str);
        while let Some(p) = cur {
            if !seen.insert(p.to_owned()) { break; }
            if row_by_id.get(p).is_some_and(|r| r.killed) || disk_links.get(p).is_some_and(|l| l.killed) { break; }
            if busy { active_ancestors.insert(p.to_owned()); }
            if waiting { waiting_ancestors.insert(p.to_owned()); active_ancestors.insert(p.to_owned()); }
            cur = parent_of.get(p).map(String::as_str);
        }
    }
    let is_cli_store = store.file_name().is_some_and(|n| n == "antigravity-cli");
    let mut out = Vec::new();
    for row in rows.iter() {
        if row.killed || row.non_top_level || parent_of.contains_key(&row.id) || agy_workers.contains_key(&row.id) || row.workspaces.is_empty() || (!is_cli_store && row.is_cli) { continue; }
        let Some(cwd) = row.workspaces.iter().find(|p| repo.matches(p)).cloned() else { continue };
        let tx = agy_transcript_file(store, &row.id);
        let swarm_sum = crate::agy_swarm::load_summary(store, &row.id);
        let busy = row.busy
            || active_ancestors.contains(&row.id)
            || swarm_sum.as_ref().is_some_and(crate::agy_swarm::is_active);
        let waiting = row.waiting
            || waiting_ancestors.contains(&row.id)
            || swarm_sum.as_ref().is_some_and(|s| s.state == "needs_user")
            || (!busy && tx.as_deref().is_some_and(|t| is_recent_file(t, now, AGY_WAIT_RECENT_SECS) && agy_transcript_status(t) == Some(FoundStatus::NeedsInput)));
        if !busy && !waiting { continue; }
        let mut s = FoundSession::new(FoundProvider::Antigravity, row.id.clone(), pid, cwd, if waiting { FoundStatus::NeedsInput } else { FoundStatus::Running });
        s.config_dir = Some(store.to_path_buf()); s.title = row.title.clone(); s.transcript = tx;
        s.kind = Some(if is_cli_store || row.is_cli { "cli" } else { "panel" }.to_owned());
        out.push(s);
    }
    out
}

fn agy_last_conversations_fallback(
    store: &Path, repo: &RepoMatcher, pid: u32, now: u64,
    agy_workers: &HashMap<String, crate::agy_swarm::SwarmWorkerLink>,
) -> Vec<FoundSession> {
    let Some(Value::Object(map)) = read_json(&store.join("cache").join("last_conversations.json")) else { return Vec::new() };
    map.into_iter().filter_map(|(folder, val)| {
        let id = val.as_str().filter(|s| valid_session_id(s))?;
        if agy_workers.contains_key(id) { return None; }
        let cwd = PathBuf::from(&folder);
        if !repo.matches(&cwd) { return None; }
        let tx = agy_transcript_file(store, id)?;
        let swarm_sum = crate::agy_swarm::load_summary(store, id);
        if swarm_sum.is_none() && !is_recent_file(&tx, now, AGY_WAIT_RECENT_SECS) { return None; }
        let status = match &swarm_sum {
            Some(sum) if sum.state == "needs_user" => FoundStatus::NeedsInput,
            Some(sum) if crate::agy_swarm::is_active(sum) => FoundStatus::Running,
            Some(_) => return None,
            None => agy_transcript_status(&tx).unwrap_or(FoundStatus::Review),
        };
        matches!(status, FoundStatus::Running | FoundStatus::NeedsInput).then(|| {
            let mut s = FoundSession::new(FoundProvider::Antigravity, id.to_owned(), pid, cwd, status);
            s.config_dir = Some(store.to_path_buf()); s.transcript = Some(tx);
            s.kind = Some(if store.file_name().is_some_and(|n| n == "antigravity-cli") { "cli" } else { "panel" }.to_owned());
            s
        })
    }).collect()
}

fn parse_agy_conv_path(path: &Path) -> Option<(String, PathBuf)> {
    let name = path.file_name()?.to_str()?;
    let parent = path.parent()?;
    let id = match parent.file_name()?.to_str()? {
        "conversations" => name.strip_suffix(".db")?,
        "presence" => name.strip_suffix(".lock")?,
        _ => return None,
    };
    if !valid_session_id(id) { return None; }
    Some((id.to_owned(), parent.parent()?.to_path_buf()))
}

fn agy_transcript_file(store: &Path, id: &str) -> Option<PathBuf> {
    let p = store.join("brain").join(id).join(".system_generated").join("logs").join("transcript.jsonl");
    p.is_file().then_some(p)
}

fn agy_transcript_status(path: &Path) -> Option<FoundStatus> {
    for line in tail_lines(path, GROK_TAIL_BYTES)?.iter().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else { continue };
        let waiting = match v.get("status") { Some(Value::Number(n)) => n.as_i64() == Some(9), Some(Value::String(s)) => s.to_ascii_uppercase().contains("WAIT"), _ => false };
        if waiting { return Some(FoundStatus::NeedsInput); }
        match v.get("type").and_then(Value::as_str) {
            Some("PLANNER_RESPONSE") if v.get("tool_calls").and_then(Value::as_array).is_none_or(Vec::is_empty) => return Some(FoundStatus::Review),
            Some("USER_INPUT" | "PLANNER_RESPONSE") => return Some(FoundStatus::Running),
            Some("ERROR_MESSAGE") => return Some(FoundStatus::Review),
            _ => {}
        }
    }
    None
}

fn parse_workspace_uri(raw: &str) -> Option<PathBuf> {
    let s = raw.trim();
    if s.is_empty() { return None; }
    if let Some(rest) = s.get(..7).filter(|h| h.eq_ignore_ascii_case("file://")).map(|_| &s[7..]) {
        let tail = if let Some(after) = rest.get(..9).filter(|h| h.eq_ignore_ascii_case("localhost")).map(|_| &rest[9..]) {
            if after.starts_with('/') { after } else { return None; }
        } else {
            rest
        };
        if let Some(path_part) = tail.strip_prefix('/') {
            let dec = percent_decode(path_part);
            let b = dec.as_bytes();
            return Some(if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' { PathBuf::from(dec) } else { PathBuf::from(format!("/{dec}")) });
        }
    }
    Some(PathBuf::from(s))
}

// ---- OS & filesystem helpers --------------------------------------------------------------------

pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 { return false; }
    #[cfg(unix)] {
        let Ok(pid) = libc::pid_t::try_from(pid) else { return false };
        // SAFETY: signal 0 performs only an existence/permission check.
        let exists = (unsafe { libc::kill(pid, 0) == 0 }) || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM);
        if !exists { return false; }
        #[cfg(target_os = "linux")]
        if let Ok(text) = fs::read_to_string(format!("/proc/{pid}/stat")) {
            if let Some(state) = text.rsplit_once(')').and_then(|(_, rest)| rest.split_whitespace().next()) {
                if matches!(state, "Z" | "X") { return false; }
            }
        }
        true
    }
    #[cfg(windows)] {
        use std::ffi::c_void;
        const SYNCHRONIZE: u32 = 0x0010_0000;
        const WAIT_TIMEOUT: u32 = 0x0000_0102;
        const ERROR_ACCESS_DENIED: u32 = 5;
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
            fn WaitForSingleObject(handle: *mut c_void, millis: u32) -> u32;
            fn GetLastError() -> u32;
            fn CloseHandle(handle: *mut c_void) -> i32;
        }
        // SAFETY: standard Win32 handle poll with 0ms timeout; handle closed whenever non-null.
        unsafe {
            let h = OpenProcess(SYNCHRONIZE, 0, pid);
            if h.is_null() { return GetLastError() == ERROR_ACCESS_DENIED; }
            let alive = WaitForSingleObject(h, 0) == WAIT_TIMEOUT;
            CloseHandle(h);
            alive
        }
    }
    #[cfg(not(any(unix, windows)))] { let _ = pid; false }
}

pub(crate) fn user_home() -> Option<PathBuf> { crate::util::path::user_home() }

fn read_json(path: &Path) -> Option<Value> {
    let meta = fs::symlink_metadata(path).ok()?;
    if is_symlink_or_reparse(path) || !meta.is_file() || meta.len() > MAX_JSON_BYTES as u64 { return None; }
    let buf = read_capped(path, MAX_JSON_BYTES + 1).ok()?;
    (buf.len() <= MAX_JSON_BYTES).then(|| serde_json::from_slice(&buf).ok()).flatten()
}

fn collect_subdirs(root: &Path, into: &mut Vec<PathBuf>) {
    let mut dirs: Vec<_> = fs::read_dir(root).into_iter().flatten().flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()) && e.file_name().to_str().is_some_and(|n| !n.starts_with('.') && !n.to_ascii_lowercase().ends_with(".lock")))
        .map(|e| e.path()).collect();
    dirs.sort();
    into.extend(dirs);
}

fn dir_account_label(dir: &Path, default_name: &str) -> Option<String> { dir.file_name()?.to_str().filter(|&n| n != default_name).map(str::to_owned) }
fn valid_session_id(s: &str) -> bool { !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_') }
fn read_trimmed(path: &Path) -> Option<String> { fs::read_to_string(path).ok().map(|s| s.trim().to_owned()) }

fn read_proc_link(path: &Path, fallback: bool) -> Option<PathBuf> {
    let clean = |p: PathBuf| -> PathBuf {
        let s = p.to_string_lossy();
        if let Some(stripped) = s.strip_suffix(" (deleted)") {
            PathBuf::from(stripped)
        } else {
            p
        }
    };
    if let Ok(t) = fs::read_link(path) { return Some(clean(t)); }
    fallback.then(|| fs::read_to_string(path).ok()).flatten().map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).map(|s| clean(PathBuf::from(s)))
}

fn read_proc_start_ticks(pdir: &Path, pid_str: &str) -> Option<String> {
    let stat = fs::read_to_string(pdir.join("stat")).ok()?;
    let close = stat.rfind(')')?;
    if !stat.starts_with(&format!("{pid_str} (")) { return None; }
    stat[close + 1..].split_whitespace().nth(19).filter(|t| t.bytes().all(|b| b.is_ascii_digit())).map(str::to_owned)
}

fn tail_lines(path: &Path, max_bytes: usize) -> Option<Vec<String>> {
    let v: Vec<String> = read_tail_lines(path, max_bytes).ok()?.into_iter().map(|l| l.trim().to_owned()).filter(|l| !l.is_empty()).collect();
    (!v.is_empty()).then_some(v)
}

fn is_recent_file(path: &Path, now_secs: u64, window_secs: u64) -> bool {
    fs::metadata(path).ok().and_then(|m| m.modified().ok()).and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .is_some_and(|d| now_secs.saturating_sub(d.as_secs()) <= window_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_pid_recycled_guard_catches_newer_process() {
        const EPOCH_DIFF: u64 = 11_644_473_600;
        let session_secs = 1_766_850_000u64;
        let same_ft = (session_secs + EPOCH_DIFF) * 10_000_000;
        let recycled_ft = (session_secs + 300 + EPOCH_DIFF) * 10_000_000;
        assert!(!is_pid_recycled_windows(same_ft, session_secs * 1000));
        assert!(is_pid_recycled_windows(recycled_ft, session_secs * 1000));
    }

    #[test]
    fn linux_pid_recycled_guard_catches_newer_process() {
        let session_secs = 1_766_850_000u64;
        assert!(!is_pid_recycled_linux(session_secs, session_secs));
        assert!(!is_pid_recycled_linux(session_secs + 60, session_secs * 1000));
        assert!(is_pid_recycled_linux(session_secs + 61, session_secs));
        assert!(is_pid_recycled_linux(session_secs + 300, session_secs * 1000));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_pid_not_recycled_rejects_missing_and_stale_sessions() {
        assert!(!pid_not_recycled(u32::MAX / 2, None, None, true));
        let me = std::process::id();
        let now_secs = now_u64();
        // Current process is alive and started near now -> not recycled for current timestamp.
        assert!(pid_not_recycled(me, Some(now_secs), None, true));
        // Current process started long after an old session's startedAt -> recycled!
        assert!(!pid_not_recycled(me, Some(now_secs.saturating_sub(3600)), None, true));
        // Mismatched proc_start ticks -> recycled!
        assert!(!pid_not_recycled(me, None, Some("1"), true));
    }

    #[test]
    fn classify_proc_matches_antigravity_and_filters_codex_subcommands() {
        fn cows<'a>(xs: &[&'a str]) -> Vec<std::borrow::Cow<'a, str>> {
            xs.iter().map(|s| std::borrow::Cow::Borrowed(*s)).collect()
        }
        assert_eq!(classify_proc("antigravity", &cows(&["/usr/bin/antigravity"])), Some(FoundProvider::Antigravity));
        assert_eq!(classify_proc("agy", &cows(&["/usr/bin/agy"])), Some(FoundProvider::Antigravity));
        assert!(is_codex_non_interactive(&cows(&["codex", "exec", "fix"])));
        assert!(is_codex_non_interactive(&cows(&["codex", "review"])));
        assert!(is_codex_non_interactive(&cows(&["node", "/usr/lib/node_modules/@openai/codex/bin/codex.js", "exec", "fix"])));
        assert!(is_codex_non_interactive(&cows(&["node", "--no-warnings", "/opt/codex.js", "review"])));
        assert!(is_codex_non_interactive(&cows(&["env", "FOO=1", "node", "/opt/codex.js", "exec"])));
        assert!(!is_codex_non_interactive(&cows(&["node", "/usr/lib/node_modules/@openai/codex/bin/codex.js"])));
        assert!(!is_codex_non_interactive(&cows(&["codex", "--model", "o3"])));
    }

    #[test]
    fn is_agy_daemon_filters_hub_daemon_and_language_server() {
        fn cows<'a>(xs: &[&'a str]) -> Vec<std::borrow::Cow<'a, str>> {
            xs.iter().map(|s| std::borrow::Cow::Borrowed(*s)).collect()
        }
        assert!(is_agy_daemon(&cows(&["/usr/bin/agy", "--hub", "--hub-port=33283", "--app_data_dir=antigravity"])));
        assert!(is_agy_daemon(&cows(&["agy", "--hub-port=1234"])));
        assert!(is_agy_daemon(&cows(&["agy", "--daemon"])));
        assert!(is_agy_daemon(&cows(&["agy", "daemon"])));
        assert!(is_agy_daemon(&cows(&["/opt/antigravity/language_server_linux_x64"])));
        assert!(!is_agy_daemon(&cows(&["agy"])));
        assert!(!is_agy_daemon(&cows(&["agy", "--model=gemini-4-neon"])));
        assert!(!is_agy_daemon(&cows(&["agy", "--conversation=11111111-1111-4111-8111-111111111111"])));
    }

    #[test]
    fn for_machine_uses_entomatica_home_for_managed_sign_ins() {
        let _lock = crate::TEST_ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let eh = tmp.path().canonicalize().unwrap().join("ento-home");
        let claude_acc = eh.join("sign-ins").join("claude").join("work");
        let codex_acc = eh.join("sign-ins").join("codex").join("work");
        let grok_acc = eh.join("sign-ins").join("grok").join("work");
        for d in [&claude_acc, &codex_acc, &grok_acc] { fs::create_dir_all(d).unwrap(); }
        let prev = env::var_os("ENTOMATICA_HOME");
        env::set_var("ENTOMATICA_HOME", &eh);
        let cfg = DiscoverConfig::for_machine();
        match prev { Some(v) => env::set_var("ENTOMATICA_HOME", v), None => env::remove_var("ENTOMATICA_HOME") }
        assert!(cfg.claude_dirs.contains(&claude_acc), "{:?}", cfg.claude_dirs);
        assert!(cfg.codex_homes.contains(&codex_acc), "{:?}", cfg.codex_homes);
        assert!(cfg.grok_homes.contains(&grok_acc), "{:?}", cfg.grok_homes);
    }

    #[test]
    fn parse_agy_conv_path_matches_db_and_presence_lock() {
        let db = Path::new("/tmp/store/conversations/11111111-1111-4111-8111-111111111111.db");
        let lk = Path::new("/tmp/store/presence/22222222-2222-4222-8222-222222222222.lock");
        let other = Path::new("/tmp/store/other/33333333-3333-4333-8333-333333333333.lock");
        assert_eq!(parse_agy_conv_path(db), Some(("11111111-1111-4111-8111-111111111111".into(), PathBuf::from("/tmp/store"))));
        assert_eq!(parse_agy_conv_path(lk), Some(("22222222-2222-4222-8222-222222222222".into(), PathBuf::from("/tmp/store"))));
        assert_eq!(parse_agy_conv_path(other), None);
        assert_eq!(parse_agy_conv_path(Path::new("/tmp/store/presence/bad..id.lock")), None);
    }

    #[test]
    fn scan_proc_discovers_idle_agy_with_presence_lock_as_review() {
        let tmp = tempfile::tempdir().unwrap();
        let proj = tmp.path().join("repo");
        fs::create_dir_all(&proj).unwrap();
        let store = tmp.path().join("user").join(".gemini").join("antigravity-cli");
        fs::create_dir_all(&store).unwrap();
        let uri_of = |p: &Path| {
            let s = p.to_string_lossy().replace('\\', "/");
            if s.starts_with('/') { format!("file://{s}") } else { format!("file:///{s}") }
        };
        let cid = "44444444-4444-4444-8444-444444444444";
        let conn = Connection::open(store.join("conversation_summaries.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries (
                conversation_id TEXT PRIMARY KEY,
                title TEXT NOT NULL DEFAULT '',
                status TEXT NOT NULL DEFAULT '',
                not_fully_idle INTEGER NOT NULL DEFAULT 0,
                workspace_uris TEXT NOT NULL DEFAULT '[]',
                killed INTEGER NOT NULL DEFAULT 0,
                has_waiting_steps INTEGER NOT NULL DEFAULT 0,
                parent_conversation_id TEXT NOT NULL DEFAULT '',
                spawner_conversation_id TEXT NOT NULL DEFAULT '',
                non_top_level INTEGER NOT NULL DEFAULT 0,
                source TEXT NOT NULL DEFAULT '',
                app_data_dir TEXT NOT NULL DEFAULT ''
            );",
        ).unwrap();
        conn.execute(
            "INSERT INTO conversation_summaries VALUES (?1,'Idle CLI','CASCADE_RUN_STATUS_IDLE',0,?2,0,0,'','',0,'CORTEX_TRAJECTORY_SOURCE_CLI','antigravity-cli')",
            rusqlite::params![cid, serde_json::to_string(&[uri_of(&proj)]).unwrap()],
        ).unwrap();
        drop(conn);
        let tr = store.join("brain").join(cid).join(".system_generated").join("logs").join("transcript.jsonl");
        fs::create_dir_all(tr.parent().unwrap()).unwrap();
        fs::write(&tr, format!("{}\n", serde_json::json!({ "type": "PLANNER_RESPONSE", "status": "DONE", "content": "Done." }))).unwrap();

        let proc_dir = tmp.path().join("fake-proc");
        let pdir = proc_dir.join("9100");
        fs::create_dir_all(pdir.join("fd")).unwrap();
        fs::write(pdir.join("comm"), "agy\n").unwrap();
        fs::write(pdir.join("cmdline"), b"agy\0").unwrap();
        fs::write(pdir.join("cwd"), proj.to_string_lossy().as_bytes()).unwrap();
        fs::write(pdir.join("fd").join("3"), store.join("presence").join(format!("{cid}.lock")).to_string_lossy().as_bytes()).unwrap();

        let mut cfg = DiscoverConfig::default();
        cfg.agy_stores.push(store);
        cfg.proc_dir = Some(proc_dir);
        let report = discover_sessions_with_liveness(&proj, &cfg, &HashSet::new(), &Tombstones::new(), |_| false);
        assert_eq!(report.sessions.len(), 1);
        assert_eq!(report.sessions[0].session_id, cid);
        assert_eq!(report.sessions[0].status, FoundStatus::Review);
        assert_eq!(report.sessions[0].kind.as_deref(), Some("cli"));
        assert_eq!(report.sessions[0].title.as_deref(), Some("Idle CLI"));
    }
}
