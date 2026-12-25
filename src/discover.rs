//! Read-only discovery of external agent sessions running in a repository that were not started
//! by the board, plus tombstone filtering so deleted or dismissed sessions never reappear.
//!
//! Covers:
//! - F17 (Found Claude sessions + dismissed/deleted session tombstones)
//! - F33 (Found Codex sessions via Linux `/proc` rollout ownership)
//! - F139 (Found Grok and Antigravity sessions via active-session files, stores, and `/proc`)
//!
//! Attribution: discovery rules, repo containment, and tombstone caps are adapted from
//! `r-spring/entomatical` (`r-spring/entomatical`, branch `development/entomatica` at revision
//! `1a7e7f0`, licensed under GNU GPL version 3 per `LICENSE`):
//! - `src/sessions.ts` (`liveSessions`, `inRepo`, `inside`, `statusOf`)
//! - `src/codex.ts` (`codexProcesses`, `liveCodexSessions`, `writableRollouts`)
//! - `src/acpSessions.ts` (`acpOpenFiles`, `windowsAcpOpenFiles`, `liveAcpSessions`, `grokEventStatus`)
//! - `src/board.ts` (`dismissed`, `rememberDismissed`, `DISMISSED_MAX = 1000`)
//!
//! Summary of changes: clean standalone Rust implementation; strictly read-only on all provider
//! directories (`~/.claude`, `~/.codex`, `~/.grok`, `~/.gemini`). Antigravity SQLite summary
//! reads use `?immutable=1` URI flags so SQLite never creates `-shm` or `-wal` sidecar files in
//! provider folders; when a non-empty `-wal` sidecar exists, `.db` and `.db-wal` are copied to a
//! private temp dir (cleaned up on drop) so live WAL commits are visible. Every scan is bounded
//! with explicit truncation warnings.

use anyhow::{Context, Result};
use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_temp_seq() -> u64 {
    TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
}

/// Maximum number of dismissed session IDs retained in a tombstone set (matches F17).
pub const MAX_TOMBSTONES: usize = 1000;
/// Maximum directory entries scanned per provider directory before emitting a truncation warning.
pub const MAX_SCAN_ENTRIES: usize = 2000;
/// Maximum bytes read from the tail of a Grok events/history file for status inference.
const GROK_TAIL_BYTES: u64 = 256 * 1024;
/// Maximum bytes read from the first line of a Codex rollout for `session_meta`.
const CODEX_META_CAP: u64 = 256 * 1024;
/// Recent window for Antigravity idle-but-waiting detection (72 hours, matching `acpSessions.ts`).
const AGY_WAIT_RECENT_SECS: u64 = 72 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FoundProvider {
    Claude,
    Codex,
    Grok,
    Antigravity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FoundStatus {
    Running,
    NeedsInput,
    Review,
}

/// One external live session discovered in a repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundSession {
    pub provider: FoundProvider,
    pub session_id: String,
    pub pid: u32,
    pub cwd: PathBuf,
    pub status: FoundStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_dir: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proc_start: Option<String>,
}

/// Result of a read-only discovery scan across all configured providers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoverReport {
    pub sessions: Vec<FoundSession>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

/// Persisted tombstone set for deleted or dismissed session IDs (F17).
/// Stored only in Entomatica's own board state (never inside any provider folder).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstones {
    #[serde(default)]
    ids: Vec<String>,
}

impl Tombstones {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record a session ID so it never reappears as a found session.
    /// Re-inserting an ID refreshes its recency; oldest entries evict above `MAX_TOMBSTONES`.
    pub fn dismiss(&mut self, session_id: &str) {
        let id = session_id.trim();
        if id.is_empty() {
            return;
        }
        self.ids.retain(|existing| existing != id);
        self.ids.push(id.to_owned());
        if self.ids.len() > MAX_TOMBSTONES {
            let excess = self.ids.len() - MAX_TOMBSTONES;
            self.ids.drain(0..excess);
        }
    }

    pub fn contains(&self, session_id: &str) -> bool {
        self.ids.iter().any(|existing| existing == session_id)
    }

    pub fn len(&self) -> usize {
        self.ids.len()
    }

    pub fn is_empty(&self) -> bool {
        self.ids.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &str> {
        self.ids.iter().map(String::as_str)
    }

    /// Load a tombstone JSON array file (`dismissed.json`). Missing files return an empty set.
    pub fn load(path: &Path) -> Result<Self> {
        let text = match fs::read_to_string(path) {
            Ok(s) => s,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::new()),
            Err(e) => return Err(e).with_context(|| format!("read tombstones {}", path.display())),
        };
        Self::parse_json_str(&text)
            .with_context(|| format!("parse tombstones {}", path.display()))
    }

    /// Atomically write the tombstone list as a JSON array into Entomatica's own state directory.
    pub fn save(&self, path: &Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = path.with_extension(format!("{}.{}.tmp", std::process::id(), next_temp_seq()));
        fs::write(&tmp, serde_json::to_string(&self.ids)?)?;
        if let Err(err) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(err).with_context(|| format!("save tombstones {}", path.display()));
        }
        Ok(())
    }

    /// Parse tombstones from a JSON array string, returning an error on corrupt JSON.
    pub fn parse_json_str(raw: &str) -> Result<Self> {
        let list: Vec<String> = serde_json::from_str(raw).context("parse tombstones JSON")?;
        let mut set = Self::new();
        for id in list {
            set.dismiss(&id);
        }
        Ok(set)
    }

    /// Parse from a JSON array string (e.g. stored in SQLite board `prefs`).
    /// Kept infallible for compatibility with callers; logs corruption to stderr.
    /// Prefer `parse_json_str` when the caller can propagate errors.
    pub fn from_json_str(raw: &str) -> Self {
        match Self::parse_json_str(raw) {
            Ok(set) => set,
            Err(err) => {
                eprintln!("entomatica: warning: corrupt tombstones JSON ignored: {err:#}");
                Self::new()
            }
        }
    }

    pub fn to_json_string(&self) -> Result<String> {
        Ok(serde_json::to_string(&self.ids)?)
    }
}

/// Filter discovered sessions, removing any already owned by the board or tombstoned.
pub fn filter_discovered(
    sessions: Vec<FoundSession>,
    board_sessions: &HashSet<String>,
    tombstones: &Tombstones,
) -> Vec<FoundSession> {
    sessions
        .into_iter()
        .filter(|s| !board_sessions.contains(&s.session_id) && !tombstones.contains(&s.session_id))
        .collect()
}

/// Provider folders and process filters supplied to `discover_sessions`.
#[derive(Debug, Clone, Default)]
pub struct DiscoverConfig {
    /// Claude config dirs (e.g. `~/.claude` and `~/.claude-accounts/*`).
    pub claude_dirs: Vec<PathBuf>,
    /// Codex homes (e.g. `~/.codex` and `~/.codex-accounts/*`).
    pub codex_homes: Vec<PathBuf>,
    /// Grok homes (e.g. `~/.grok` and `~/.grok-accounts/*`).
    pub grok_homes: Vec<PathBuf>,
    /// Antigravity store dirs (e.g. `~/.gemini/antigravity` and `~/.gemini/antigravity-cli`).
    pub agy_stores: Vec<PathBuf>,
    /// Process directory for Linux `/proc` scans (`Some("/proc")` on Linux, `None` on Windows).
    pub proc_dir: Option<PathBuf>,
    /// PIDs owned by the board itself (never reported as external found sessions).
    pub own_pids: HashSet<u32>,
}

impl DiscoverConfig {
    /// Build default read-only discovery roots for the current user's machine.
    pub fn for_machine() -> Self {
        let mut cfg = Self::default();
        let home = user_home();
        if let Some(home) = home {
            cfg.claude_dirs.push(home.join(".claude"));
            collect_subdirs(&home.join(".claude-accounts"), &mut cfg.claude_dirs);

            let codex_default = env::var_os("CODEX_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".codex"));
            cfg.codex_homes.push(codex_default);
            collect_subdirs(&home.join(".codex-accounts"), &mut cfg.codex_homes);

            let grok_default = env::var_os("GROK_HOME")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
                .unwrap_or_else(|| home.join(".grok"));
            cfg.grok_homes.push(grok_default);
            collect_subdirs(&home.join(".grok-accounts"), &mut cfg.grok_homes);

            cfg.agy_stores.push(home.join(".gemini").join("antigravity"));
            cfg.agy_stores
                .push(home.join(".gemini").join("antigravity-cli"));
        }
        #[cfg(target_os = "linux")]
        {
            cfg.proc_dir = Some(PathBuf::from("/proc"));
        }
        cfg.own_pids.insert(std::process::id());
        cfg
    }
}

/// Scan all configured providers read-only for external sessions running in `repo`.
pub fn discover_sessions(
    repo: &Path,
    config: &DiscoverConfig,
    board_sessions: &HashSet<String>,
    tombstones: &Tombstones,
) -> DiscoverReport {
    discover_sessions_with_liveness(repo, config, board_sessions, tombstones, is_process_alive)
}

/// Same as `discover_sessions`, with an injectable PID liveness check for deterministic tests.
pub fn discover_sessions_with_liveness<F>(
    repo: &Path,
    config: &DiscoverConfig,
    board_sessions: &HashSet<String>,
    tombstones: &Tombstones,
    is_alive: F,
) -> DiscoverReport
where
    F: Fn(u32) -> bool,
{
    let mut report = DiscoverReport::default();
    let mut seen: HashSet<(FoundProvider, String)> = HashSet::new();

    let mut push_unique = |item: FoundSession, report: &mut DiscoverReport| {
        if seen.insert((item.provider, item.session_id.clone())) {
            report.sessions.push(item);
        }
    };

    for item in scan_claude(repo, config, &is_alive, &mut report) {
        push_unique(item, &mut report);
    }
    let mut grok_seen_ids = HashSet::new();
    for item in scan_grok_active_sessions(repo, config, &is_alive, &mut grok_seen_ids, &mut report) {
        push_unique(item, &mut report);
    }
    let mut agy_seen_ids = HashSet::new();
    for item in scan_antigravity_stores(repo, config, &is_alive, &mut agy_seen_ids, &mut report) {
        push_unique(item, &mut report);
    }
    for item in scan_proc(repo, config, &mut grok_seen_ids, &mut agy_seen_ids, &mut report) {
        push_unique(item, &mut report);
    }

    report.sessions = filter_discovered(report.sessions, board_sessions, tombstones);
    report
        .sessions
        .sort_by(|a, b| a.pid.cmp(&b.pid).then_with(|| a.session_id.cmp(&b.session_id)));
    report
}

/// True when `cwd` is inside `repo` (excluding board metadata dirs except task worktrees).
pub fn in_repo(repo: &Path, cwd: &Path) -> bool {
    if !path_inside(repo, cwd) {
        return false;
    }
    for meta in [".entomatical", ".entomatica"] {
        let board_dir = repo.join(meta);
        if path_inside(&board_dir, cwd) {
            let wt_old = board_dir.join("wt");
            let wt_new = board_dir.join("worktrees");
            return path_inside(&wt_old, cwd) || path_inside(&wt_new, cwd);
        }
    }
    true
}

/// True when `candidate` equals `root` or lies underneath `root` on path boundaries.
pub fn path_inside(root: &Path, candidate: &Path) -> bool {
    let r = norm_path(root);
    let c = norm_path(candidate);
    if r.is_empty() || c.is_empty() {
        return false;
    }
    if c == r {
        return true;
    }
    if r == "/" {
        return c.starts_with('/');
    }
    c.starts_with(&r) && c.as_bytes().get(r.len()) == Some(&b'/')
}

fn norm_path(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let mut s = stripped.replace('\\', "/");
    while s.len() > 1 && s.ends_with('/') {
        s.pop();
    }
    // Lowercase Windows drive-letter paths (and on Windows, all paths) for stable comparison.
    let win_drive = s.len() >= 2 && s.as_bytes()[0].is_ascii_alphabetic() && s.as_bytes()[1] == b':';
    if cfg!(windows) || win_drive {
        s = s.to_ascii_lowercase();
    }
    s
}

// ---------------------------------------------------------------------------------------------
// Claude discovery (F17)

fn scan_claude<F: Fn(u32) -> bool>(
    repo: &Path,
    config: &DiscoverConfig,
    is_alive: &F,
    report: &mut DiscoverReport,
) -> Vec<FoundSession> {
    let mut out = Vec::new();
    for dir in &config.claude_dirs {
        let sessions_dir = dir.join("sessions");
        let Ok(entries) = fs::read_dir(&sessions_dir) else {
            continue;
        };
        let account = dir_account_label(dir, ".claude");
        let mut scanned = 0usize;
        for entry in entries.flatten() {
            if scanned >= MAX_SCAN_ENTRIES {
                report.truncated = true;
                report.warnings.push(format!(
                    "Claude session scan truncated at {MAX_SCAN_ENTRIES} entries in {}",
                    sessions_dir.display()
                ));
                break;
            }
            scanned += 1;
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Ok(raw) = fs::read(&path) else {
                continue;
            };
            let Ok(v) = serde_json::from_slice::<Value>(&raw) else {
                continue;
            };
            let Some(pid) = v.get("pid").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()) else {
                continue;
            };
            if pid == 0 || config.own_pids.contains(&pid) || !is_alive(pid) {
                continue;
            }
            let Some(session_id) = v.get("sessionId").and_then(Value::as_str).filter(|s| valid_session_id(s)) else {
                continue;
            };
            let Some(cwd_str) = v.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                continue;
            };
            let cwd = PathBuf::from(cwd_str);
            if !in_repo(repo, &cwd) {
                continue;
            }
            let status = match v.get("status").and_then(Value::as_str) {
                Some("busy") => FoundStatus::Running,
                Some("waiting") => FoundStatus::NeedsInput,
                _ => FoundStatus::Review,
            };
            let name_source = v.get("nameSource").and_then(Value::as_str);
            let title = v
                .get("name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && name_source != Some("derived"))
                .map(str::to_owned);
            let kind = v
                .get("kind")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let proc_start = v
                .get("procStart")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()))
                .map(str::to_owned);
            let transcript = claude_transcript_path(dir, cwd_str, session_id)
                .filter(|p| p.is_file());

            out.push(FoundSession {
                provider: FoundProvider::Claude,
                session_id: session_id.to_owned(),
                pid,
                cwd,
                status,
                account: account.clone(),
                config_dir: Some(dir.clone()),
                title,
                transcript,
                kind,
                proc_start,
            });
        }
    }
    out
}

/// Where Claude Code keeps the transcript of one conversation started in `cwd`: worked out from
/// the names alone, nothing is listed or read. None for a session id that is not plain.
pub fn claude_transcript_path(config_dir: &Path, cwd: &str, session_id: &str) -> Option<PathBuf> {
    if !valid_session_id(session_id) {
        return None;
    }
    let sanitized: String = cwd
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    claude_transcript_in(&config_dir.join("projects").join(sanitized), session_id)
}

/// The same file in one folder of `projects`. None for a session id that is not plain.
pub fn claude_transcript_in(project: &Path, session_id: &str) -> Option<PathBuf> {
    valid_session_id(session_id).then(|| project.join(format!("{session_id}.jsonl")))
}

// ---------------------------------------------------------------------------------------------
// Shared Linux /proc pass for Codex (F33), Grok (F139), and Antigravity (F139)

fn scan_proc(
    repo: &Path,
    config: &DiscoverConfig,
    grok_seen_ids: &mut HashSet<String>,
    agy_seen_ids: &mut HashSet<String>,
    report: &mut DiscoverReport,
) -> Vec<FoundSession> {
    let Some(proc_dir) = config.proc_dir.as_deref() else {
        return Vec::new();
    };
    let Ok(entries) = fs::read_dir(proc_dir) else {
        return Vec::new();
    };
    let session_roots: Vec<PathBuf> = config
        .codex_homes
        .iter()
        .map(|h| h.join("sessions"))
        .collect();
    let allow_file_link_fallback = proc_dir != Path::new("/proc");

    let mut codex_procs = Vec::new();
    let mut out = Vec::new();
    let mut scanned = 0usize;
    for entry in entries.flatten() {
        let Some(pid_name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let Ok(pid) = pid_name.parse::<u32>() else {
            continue;
        };
        if pid == 0 {
            continue;
        }
        // Count numeric PIDs only so non-PID /proc entries (self, sys, meminfo) never crowd out PIDs.
        if scanned >= MAX_SCAN_ENTRIES {
            report.truncated = true;
            report.warnings.push(format!(
                "/proc scan truncated at {MAX_SCAN_ENTRIES} PID entries in {}",
                proc_dir.display()
            ));
            break;
        }
        scanned += 1;
        if config.own_pids.contains(&pid) {
            continue;
        }
        let pdir = entry.path();
        let Some(comm) = read_trimmed(&pdir.join("comm")) else {
            continue;
        };
        if comm == "codex" {
            let cmdline = fs::read_to_string(pdir.join("cmdline")).unwrap_or_default();
            let args: Vec<&str> = cmdline.split('\0').filter(|s| !s.is_empty()).collect();
            if args.is_empty()
                || args.contains(&"app-server")
                || matches!(args.get(1).copied(), Some("exec" | "review"))
            {
                continue;
            }
            let Some(cwd) = read_proc_link(&pdir.join("cwd"), allow_file_link_fallback) else {
                continue;
            };
            if !in_repo(repo, &cwd) {
                continue;
            }
            let ticks = read_proc_start_ticks(&pdir, &pid_name);
            let rollouts = ticks.as_ref().and_then(|_| {
                writable_codex_rollouts(&pdir, &session_roots, allow_file_link_fallback)
            });
            codex_procs.push(CodexProc {
                pid,
                cwd,
                start_ticks: ticks,
                rollouts,
            });
        } else if comm.starts_with("grok") {
            let Some(cwd) = read_proc_link(&pdir.join("cwd"), allow_file_link_fallback) else {
                continue;
            };
            if !in_repo(repo, &cwd) {
                continue;
            }
            let Ok(fds) = fs::read_dir(pdir.join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                let Some(target) = read_proc_link(&fd.path(), allow_file_link_fallback) else {
                    continue;
                };
                let Some((session_id, session_dir, grok_home)) = parse_grok_events_path(&target)
                else {
                    continue;
                };
                if !grok_seen_ids.insert(session_id.clone()) {
                    continue;
                }
                let history_file = session_dir.join("chat_history.jsonl");
                let title = read_grok_summary_title(&session_dir);
                let status = grok_status(Some(&target), Some(&history_file));
                let account = dir_account_label(&grok_home, ".grok");
                out.push(FoundSession {
                    provider: FoundProvider::Grok,
                    session_id,
                    pid,
                    cwd: cwd.clone(),
                    status,
                    account,
                    config_dir: Some(grok_home),
                    title,
                    transcript: history_file
                        .is_file()
                        .then_some(history_file)
                        .or(Some(target)),
                    kind: None,
                    proc_start: read_proc_start_ticks(&pdir, &pid_name),
                });
            }
        } else if comm == "agy" {
            let Some(cwd) = read_proc_link(&pdir.join("cwd"), allow_file_link_fallback) else {
                continue;
            };
            if !in_repo(repo, &cwd) {
                continue;
            }
            let Ok(fds) = fs::read_dir(pdir.join("fd")) else {
                continue;
            };
            for fd in fds.flatten() {
                let Some(target) = read_proc_link(&fd.path(), allow_file_link_fallback) else {
                    continue;
                };
                let Some((cid, store_dir)) = parse_agy_conv_path(&target) else {
                    continue;
                };
                if !agy_seen_ids.insert(cid.clone()) {
                    continue;
                }
                let transcript = agy_transcript_file(&store_dir, &cid);
                let status = transcript
                    .as_deref()
                    .and_then(agy_transcript_status)
                    .unwrap_or(FoundStatus::Running);
                out.push(FoundSession {
                    provider: FoundProvider::Antigravity,
                    session_id: cid,
                    pid,
                    cwd: cwd.clone(),
                    status,
                    account: None,
                    config_dir: Some(store_dir),
                    title: None,
                    transcript,
                    kind: None,
                    proc_start: read_proc_start_ticks(&pdir, &pid_name),
                });
            }
        }
    }

    out.extend(finalize_codex_procs(codex_procs, config, report));
    out
}

// ---------------------------------------------------------------------------------------------
// Codex discovery (F33 — Linux /proc or test proc_dir fixture)

struct CodexProc {
    pid: u32,
    cwd: PathBuf,
    start_ticks: Option<String>,
    rollouts: Option<Vec<PathBuf>>,
}

fn finalize_codex_procs(
    procs: Vec<CodexProc>,
    config: &DiscoverConfig,
    report: &mut DiscoverReport,
) -> Vec<FoundSession> {
    let mut claims: HashMap<String, usize> = HashMap::new();
    let mut incomplete_cwds: HashSet<String> = HashSet::new();
    for p in &procs {
        if p.start_ticks.is_none() || p.rollouts.is_none() {
            incomplete_cwds.insert(norm_path(&p.cwd));
        }
        if let Some(files) = &p.rollouts {
            for f in files {
                if let Some(tid) = codex_thread_id_from_filename(f) {
                    *claims.entry(tid).or_insert(0) += 1;
                }
            }
        }
    }

    let mut out = Vec::new();
    let mut suppressed_incomplete = 0usize;
    for p in procs {
        if incomplete_cwds.contains(&norm_path(&p.cwd)) {
            suppressed_incomplete += 1;
            continue;
        }
        let Some(files) = p.rollouts.as_ref().filter(|f| f.len() == 1) else {
            continue;
        };
        let file = &files[0];
        let Some(thread_id) = codex_thread_id_from_filename(file) else {
            continue;
        };
        if claims.get(&thread_id).copied().unwrap_or(0) != 1 {
            continue;
        }
        let Some(meta) = read_codex_first_meta(file) else {
            continue;
        };
        let source_ok = meta.get("source").and_then(Value::as_str) == Some("cli");
        let id_ok = meta.get("id").and_then(Value::as_str) == Some(thread_id.as_str());
        let cwd_ok = meta
            .get("cwd")
            .and_then(Value::as_str)
            .is_some_and(|m_cwd| norm_path(Path::new(m_cwd)) == norm_path(&p.cwd));
        if !source_ok || !id_ok || !cwd_ok {
            continue;
        }
        let home = config
            .codex_homes
            .iter()
            .find(|h| path_inside(&h.join("sessions"), file))
            .cloned();
        let account = home.as_deref().and_then(|h| dir_account_label(h, ".codex"));
        let status = codex_rollout_status(file);
        out.push(FoundSession {
            provider: FoundProvider::Codex,
            session_id: thread_id,
            pid: p.pid,
            cwd: p.cwd,
            status,
            account,
            config_dir: home,
            title: None,
            transcript: Some(file.clone()),
            kind: None,
            proc_start: p.start_ticks,
        });
    }
    if suppressed_incomplete > 0 {
        report.warnings.push(format!(
            "Codex discovery suppressed {suppressed_incomplete} session(s) due to incomplete /proc metadata"
        ));
    }
    out
}

fn writable_codex_rollouts(
    proc_pid_dir: &Path,
    session_roots: &[PathBuf],
    allow_file_link_fallback: bool,
) -> Option<Vec<PathBuf>> {
    let entries = fs::read_dir(proc_pid_dir.join("fd")).ok()?;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let fd_name = entry.file_name();
        let Some(fd_str) = fd_name.to_str() else {
            continue;
        };
        let Some(target) = read_proc_link(&entry.path(), allow_file_link_fallback) else {
            continue;
        };
        let name = target.file_name().and_then(|n| n.to_str()).unwrap_or_default();
        if !name.starts_with("rollout-") || !name.ends_with(".jsonl") {
            continue;
        }
        if !session_roots.iter().any(|root| path_inside(root, &target)) {
            continue;
        }
        let Ok(fdinfo) = fs::read_to_string(proc_pid_dir.join("fdinfo").join(fd_str)) else {
            continue;
        };
        let Some(flags_oct) = fdinfo
            .lines()
            .find_map(|line| line.strip_prefix("flags:"))
            .map(str::trim)
        else {
            continue;
        };
        let Ok(flags) = u32::from_str_radix(flags_oct, 8) else {
            continue;
        };
        let access_mode = flags & 3;
        // O_WRONLY (1) or O_RDWR (2)
        if access_mode != 1 && access_mode != 2 {
            continue;
        }
        if !found.contains(&target) {
            found.push(target);
        }
    }
    Some(found)
}

fn codex_thread_id_from_filename(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    let id = if stem.len() >= 36 {
        &stem[stem.len() - 36..]
    } else {
        stem
    };
    valid_session_id(id).then(|| id.to_owned())
}

fn read_codex_first_meta(file: &Path) -> Option<Value> {
    let f = File::open(file).ok()?;
    let mut line = String::new();
    BufReader::new(f.take(CODEX_META_CAP))
        .read_line(&mut line)
        .ok()?;
    let rec: Value = serde_json::from_str(line.trim()).ok()?;
    (rec.get("type").and_then(Value::as_str) == Some("session_meta"))
        .then(|| rec.get("payload").cloned())
        .flatten()
}

fn codex_rollout_status(file: &Path) -> FoundStatus {
    let Some(lines) = read_tail_lines(file, GROK_TAIL_BYTES) else {
        return FoundStatus::Review;
    };
    for line in lines.iter().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) == Some("event_msg") {
            match v
                .get("payload")
                .and_then(|p| p.get("type"))
                .and_then(Value::as_str)
            {
                Some("task_complete" | "turn_aborted") => return FoundStatus::Review,
                Some("task_started") => return FoundStatus::Running,
                _ => {}
            }
        }
    }
    FoundStatus::Review
}

// ---------------------------------------------------------------------------------------------
// Grok discovery (F139)

fn scan_grok_active_sessions<F: Fn(u32) -> bool>(
    repo: &Path,
    config: &DiscoverConfig,
    is_alive: &F,
    seen_ids: &mut HashSet<String>,
    report: &mut DiscoverReport,
) -> Vec<FoundSession> {
    let mut out = Vec::new();

    // Read `<grok_home>/active_sessions.json` (works on Windows and Linux).
    for home in &config.grok_homes {
        let active_path = home.join("active_sessions.json");
        let Ok(raw) = fs::read(&active_path) else {
            continue;
        };
        let Ok(Value::Array(items)) = serde_json::from_slice::<Value>(&raw) else {
            continue;
        };
        let account = dir_account_label(home, ".grok");
        if items.len() > MAX_SCAN_ENTRIES {
            report.truncated = true;
            report.warnings.push(format!(
                "Grok active_sessions scan truncated at {MAX_SCAN_ENTRIES} entries in {}",
                active_path.display()
            ));
        }
        for item in items.into_iter().take(MAX_SCAN_ENTRIES) {
            let Some(id) = item
                .get("session_id")
                .and_then(Value::as_str)
                .filter(|s| valid_session_id(s))
            else {
                continue;
            };
            let Some(pid) = item
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|n| u32::try_from(n).ok())
            else {
                continue;
            };
            let Some(cwd_str) = item.get("cwd").and_then(Value::as_str).filter(|s| !s.is_empty()) else {
                continue;
            };
            if pid == 0 || config.own_pids.contains(&pid) || !is_alive(pid) {
                continue;
            }
            let cwd = PathBuf::from(cwd_str);
            if !in_repo(repo, &cwd) || !seen_ids.insert(id.to_owned()) {
                continue;
            }
            let session_dir = find_grok_session_dir(home, cwd_str, id);
            let events_file = session_dir.as_ref().map(|d| d.join("events.jsonl"));
            let history_file = session_dir.as_ref().map(|d| d.join("chat_history.jsonl"));
            let title = session_dir.as_ref().and_then(|d| read_grok_summary_title(d));
            let status = grok_status(events_file.as_deref(), history_file.as_deref());

            out.push(FoundSession {
                provider: FoundProvider::Grok,
                session_id: id.to_owned(),
                pid,
                cwd,
                status,
                account: account.clone(),
                config_dir: Some(home.clone()),
                title,
                transcript: history_file.filter(|p| p.is_file()).or(events_file.filter(|p| p.is_file())),
                kind: None,
                proc_start: None,
            });
        }
    }

    out
}

fn find_grok_session_dir(grok_home: &Path, cwd: &str, session_id: &str) -> Option<PathBuf> {
    let sessions_root = grok_home.join("sessions");
    let encoded = percent_encode_component(cwd);
    let exact = sessions_root.join(&encoded).join(session_id);
    if exact.is_dir() {
        return Some(exact);
    }
    let want = norm_path(Path::new(cwd));
    let entries = fs::read_dir(&sessions_root).ok()?;
    for entry in entries.flatten() {
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let decoded = percent_decode(&name);
        if norm_path(Path::new(&decoded)) == want {
            let candidate = entry.path().join(session_id);
            if candidate.is_dir() {
                return Some(candidate);
            }
        }
    }
    None
}

fn parse_grok_events_path(path: &Path) -> Option<(String, PathBuf, PathBuf)> {
    if path.file_name()?.to_str()? != "events.jsonl" {
        return None;
    }
    let session_dir = path.parent()?;
    let id = session_dir.file_name()?.to_str()?;
    if !valid_session_id(id) {
        return None;
    }
    let cwd_dir = session_dir.parent()?;
    let sessions_dir = cwd_dir.parent()?;
    if sessions_dir.file_name()?.to_str()? != "sessions" {
        return None;
    }
    let grok_home = sessions_dir.parent()?;
    Some((
        id.to_owned(),
        session_dir.to_path_buf(),
        grok_home.to_path_buf(),
    ))
}

fn read_grok_summary_title(session_dir: &Path) -> Option<String> {
    let raw = fs::read(session_dir.join("summary.json")).ok()?;
    let v: Value = serde_json::from_slice(&raw).ok()?;
    v.get("session_summary")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

fn grok_status(events_file: Option<&Path>, history_file: Option<&Path>) -> FoundStatus {
    if let Some(ev) = events_file {
        if let Some(lines) = read_tail_lines(ev, GROK_TAIL_BYTES) {
            for line in lines.iter().rev() {
                let Ok(v) = serde_json::from_str::<Value>(line) else {
                    continue;
                };
                let t = v.get("type").and_then(Value::as_str).unwrap_or_default();
                match t {
                    "turn_ended" => return FoundStatus::Review,
                    "phase_changed"
                        if v.get("phase").and_then(Value::as_str) == Some("permission_prompt") =>
                    {
                        return FoundStatus::NeedsInput;
                    }
                    "permission_requested" => return FoundStatus::NeedsInput,
                    "tool_started" => {
                        let tool = v
                            .get("tool_name")
                            .or_else(|| v.get("tool"))
                            .or_else(|| v.get("name"))
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        if matches!(
                            tool,
                            "ask_user_question" | "ask_question" | "exit_plan_mode"
                        ) {
                            return FoundStatus::NeedsInput;
                        }
                        return FoundStatus::Running;
                    }
                    "turn_started"
                    | "loop_started"
                    | "tool_completed"
                    | "first_token"
                    | "permission_resolved"
                    | "phase_changed" => return FoundStatus::Running,
                    _ => {}
                }
            }
        }
    }
    if let Some(hist) = history_file {
        if let Some(lines) = read_tail_lines(hist, GROK_TAIL_BYTES) {
            if let Some(last) = lines.iter().rev().find(|l| !l.trim().is_empty()) {
                if let Ok(v) = serde_json::from_str::<Value>(last) {
                    let is_assistant = v.get("type").and_then(Value::as_str) == Some("assistant");
                    let has_tools = v
                        .get("tool_calls")
                        .and_then(Value::as_array)
                        .is_some_and(|a| !a.is_empty());
                    if is_assistant && !has_tools {
                        return FoundStatus::Review;
                    }
                }
            }
        }
    }
    FoundStatus::Running
}

// ---------------------------------------------------------------------------------------------
// Antigravity discovery (F139 — strictly read-only, zero sidecar files created!)

fn scan_antigravity_stores<F: Fn(u32) -> bool>(
    repo: &Path,
    config: &DiscoverConfig,
    is_alive: &F,
    seen_ids: &mut HashSet<String>,
    report: &mut DiscoverReport,
) -> Vec<FoundSession> {
    let mut out = Vec::new();
    let now_secs = now_unix_secs();

    // Store-based discovery (Windows and Linux): requires a live Antigravity daemon/hub PID.
    for store in &config.agy_stores {
        let Some(pid) = agy_daemon_pid(store, &config.own_pids, is_alive) else {
            continue;
        };
        let db_path = store.join("conversation_summaries.db");
        if db_path.is_file() {
            for item in agy_summaries_immutable(store, &db_path, repo, pid, now_secs, report) {
                if seen_ids.insert(item.session_id.clone()) {
                    out.push(item);
                }
            }
        } else {
            // Fallback when only `cache/last_conversations.json` + transcripts exist.
            for item in agy_last_conversations_fallback(store, repo, pid, now_secs) {
                if seen_ids.insert(item.session_id.clone()) {
                    out.push(item);
                }
            }
        }
    }

    out
}

fn agy_daemon_pid<F: Fn(u32) -> bool>(
    store: &Path,
    own_pids: &HashSet<u32>,
    is_alive: &F,
) -> Option<u32> {
    if let Some(text) = read_trimmed(&store.join("antigravity-cli-daemon.pid")) {
        if let Ok(pid) = text.parse::<u32>() {
            if pid > 0 && !own_pids.contains(&pid) && is_alive(pid) {
                return Some(pid);
            }
        }
    }
    let daemon_dir = store.join("daemon");
    let mut hubs: Vec<(u64, PathBuf)> = fs::read_dir(&daemon_dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_str()?.to_owned();
            if !(name.starts_with("hub_") && name.ends_with(".json")) {
                return None;
            }
            let mtime = e
                .metadata()
                .ok()?
                .modified()
                .ok()?
                .duration_since(UNIX_EPOCH)
                .ok()?
                .as_secs();
            Some((mtime, e.path()))
        })
        .collect();
    hubs.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, file) in hubs {
        let Ok(raw) = fs::read(&file) else {
            continue;
        };
        let Ok(v) = serde_json::from_slice::<Value>(&raw) else {
            continue;
        };
        if let Some(pid) = v.get("pid").and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()) {
            if pid > 0 && !own_pids.contains(&pid) && is_alive(pid) {
                return Some(pid);
            }
        }
    }
    None
}

struct TempDirGuard(PathBuf);

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct ImmutableSqlite {
    conn: Connection,
    // Declared after `conn` so SQLite closes handles before temp dir removal (required on Windows).
    _temp_dir: Option<TempDirGuard>,
}

fn wal_sidecar_path(db_path: &Path) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push("-wal");
    PathBuf::from(os)
}

fn create_private_temp_dir(prefix: &str) -> Option<PathBuf> {
    let path = env::temp_dir().join(format!("{prefix}-{}-{}", std::process::id(), next_temp_seq()));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(&path).ok()?;
    }
    #[cfg(not(unix))]
    {
        fs::create_dir(&path).ok()?;
    }
    Some(path)
}

/// Open a SQLite file without modifying provider directories.
/// If `<db>-wal` exists and is non-empty, copies `.db` and `.db-wal` into a private temp dir
/// (cleaned up on drop) so committed WAL frames are visible without touching the provider folder.
/// Otherwise opens directly with `?immutable=1` so SQLite creates zero `-shm` / `-wal` sidecars.
fn open_sqlite_immutable(path: &Path, report: &mut DiscoverReport) -> Option<ImmutableSqlite> {
    let wal_path = wal_sidecar_path(path);
    let has_wal = fs::metadata(&wal_path).is_ok_and(|m| m.is_file() && m.len() > 0);
    if has_wal {
        let dir = match create_private_temp_dir("entomatica-sqlite") {
            Some(d) => d,
            None => {
                report.warnings.push(format!(
                    "Antigravity SQLite WAL copy skipped: failed to create temp dir for {}",
                    path.display()
                ));
                return None;
            }
        };
        let guard = TempDirGuard(dir.clone());
        let file_name = path.file_name()?;
        let copy_db = dir.join(file_name);
        let copy_wal = wal_sidecar_path(&copy_db);
        if let Err(err) = fs::copy(path, &copy_db).and_then(|_| fs::copy(&wal_path, &copy_wal)) {
            report.warnings.push(format!(
                "Antigravity SQLite WAL copy failed for {}: {err}",
                path.display()
            ));
            return None;
        }
        // Open the private copy read-write (not immutable) so SQLite replays `-wal` frames.
        let conn = match Connection::open_with_flags(
            &copy_db,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            Ok(c) => c,
            Err(err) => {
                report.warnings.push(format!(
                    "Antigravity SQLite WAL copy open failed for {}: {err}",
                    path.display()
                ));
                return None;
            }
        };
        return Some(ImmutableSqlite {
            conn,
            _temp_dir: Some(guard),
        });
    }

    let uri = sqlite_immutable_uri(path);
    let conn = Connection::open_with_flags(
        uri,
        OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_URI
            | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    Some(ImmutableSqlite {
        conn,
        _temp_dir: None,
    })
}

fn sqlite_immutable_uri(path: &Path) -> String {
    let raw = path.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    let forward = stripped.replace('\\', "/");
    let mut encoded = String::with_capacity(forward.len() + 24);
    for ch in forward.chars() {
        match ch {
            '%' => encoded.push_str("%25"),
            '?' => encoded.push_str("%3F"),
            '#' => encoded.push_str("%23"),
            ' ' => encoded.push_str("%20"),
            other => encoded.push(other),
        }
    }
    if encoded.starts_with('/') {
        format!("file://{encoded}?immutable=1")
    } else {
        format!("file:///{encoded}?immutable=1")
    }
}

fn agy_summaries_immutable(
    store: &Path,
    db_path: &Path,
    repo: &Path,
    pid: u32,
    now_secs: u64,
    report: &mut DiscoverReport,
) -> Vec<FoundSession> {
    let Some(sqlite) = open_sqlite_immutable(db_path, report) else {
        return Vec::new();
    };
    let conn = &sqlite.conn;
    let sql_full = "SELECT conversation_id, title, status, not_fully_idle, killed, parent_conversation_id, workspace_uris FROM conversation_summaries";
    let sql_min = "SELECT conversation_id, title, status, 0, 0, '', workspace_uris FROM conversation_summaries";
    let mut stmt = match conn.prepare(sql_full).or_else(|_| conn.prepare(sql_min)) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    let rows = match stmt.query_map([], |row| {
        Ok((
            row.get::<_, Option<String>>(0)?.unwrap_or_default(),
            row.get::<_, Option<String>>(1)?.unwrap_or_default(),
            row.get::<_, Option<String>>(2)?.unwrap_or_default(),
            row.get::<_, Option<i64>>(3)?.unwrap_or(0),
            row.get::<_, Option<i64>>(4)?.unwrap_or(0),
            row.get::<_, Option<String>>(5)?.unwrap_or_default(),
            row.get::<_, Option<String>>(6)?.unwrap_or_default(),
        ))
    }) {
        Ok(r) => r,
        Err(_) => return Vec::new(),
    };

    let mut out = Vec::new();
    let mut scanned = 0usize;
    for row in rows.flatten() {
        if scanned >= MAX_SCAN_ENTRIES {
            report.truncated = true;
            report.warnings.push(format!(
                "Antigravity summaries scan truncated at {MAX_SCAN_ENTRIES} entries in {}",
                db_path.display()
            ));
            break;
        }
        scanned += 1;
        let (id, title, status_str, not_fully_idle, killed, parent_id, uris_json) = row;
        if !valid_session_id(&id) || killed != 0 || !parent_id.is_empty() {
            continue;
        }
        let uris: Vec<String> = serde_json::from_str(&uris_json).unwrap_or_default();
        let matched_cwd = uris
            .iter()
            .filter_map(|u| parse_workspace_uri(u))
            .find(|p| in_repo(repo, p));
        let Some(cwd) = matched_cwd else {
            continue;
        };
        let busy = not_fully_idle != 0 || is_agy_busy_status(&status_str);
        let transcript = agy_transcript_file(store, &id);
        let waiting = if !busy {
            transcript.as_deref().is_some_and(|t| {
                is_recent_file(t, now_secs, AGY_WAIT_RECENT_SECS)
                    && agy_transcript_status(t) == Some(FoundStatus::NeedsInput)
            })
        } else {
            false
        };
        if !busy && !waiting {
            continue;
        }
        let status = if waiting {
            FoundStatus::NeedsInput
        } else {
            FoundStatus::Running
        };
        out.push(FoundSession {
            provider: FoundProvider::Antigravity,
            session_id: id,
            pid,
            cwd,
            status,
            account: None,
            config_dir: Some(store.to_path_buf()),
            title: (!title.trim().is_empty()).then(|| title.trim().to_owned()),
            transcript,
            kind: None,
            proc_start: None,
        });
    }
    out
}

fn agy_last_conversations_fallback(
    store: &Path,
    repo: &Path,
    pid: u32,
    now_secs: u64,
) -> Vec<FoundSession> {
    let raw = match fs::read(store.join("cache").join("last_conversations.json")) {
        Ok(b) => b,
        Err(_) => return Vec::new(),
    };
    let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(&raw) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (folder, val) in map {
        let Some(id) = val.as_str().filter(|s| valid_session_id(s)) else {
            continue;
        };
        let cwd = PathBuf::from(&folder);
        if !in_repo(repo, &cwd) {
            continue;
        }
        let Some(transcript) = agy_transcript_file(store, id) else {
            continue;
        };
        if !is_recent_file(&transcript, now_secs, AGY_WAIT_RECENT_SECS) {
            continue;
        }
        let status = agy_transcript_status(&transcript).unwrap_or(FoundStatus::Review);
        if matches!(status, FoundStatus::Running | FoundStatus::NeedsInput) {
            out.push(FoundSession {
                provider: FoundProvider::Antigravity,
                session_id: id.to_owned(),
                pid,
                cwd,
                status,
                account: None,
                config_dir: Some(store.to_path_buf()),
                title: None,
                transcript: Some(transcript),
                kind: None,
                proc_start: None,
            });
        }
    }
    out
}

fn parse_agy_conv_path(path: &Path) -> Option<(String, PathBuf)> {
    let name = path.file_name()?.to_str()?;
    let id = name.strip_suffix(".db")?;
    if !valid_session_id(id) {
        return None;
    }
    let conv_dir = path.parent()?;
    if conv_dir.file_name()?.to_str()? != "conversations" {
        return None;
    }
    Some((id.to_owned(), conv_dir.parent()?.to_path_buf()))
}

fn agy_transcript_file(store: &Path, id: &str) -> Option<PathBuf> {
    let p = store
        .join("brain")
        .join(id)
        .join(".system_generated")
        .join("logs")
        .join("transcript.jsonl");
    p.is_file().then_some(p)
}

fn agy_transcript_status(path: &Path) -> Option<FoundStatus> {
    let lines = read_tail_lines(path, GROK_TAIL_BYTES)?;
    for line in lines.iter().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let waiting = match v.get("status") {
            Some(Value::Number(n)) => n.as_i64() == Some(9),
            Some(Value::String(s)) => s.to_ascii_uppercase().contains("WAIT"),
            _ => false,
        };
        if waiting {
            return Some(FoundStatus::NeedsInput);
        }
        match v.get("type").and_then(Value::as_str) {
            Some("PLANNER_RESPONSE")
                if v.get("tool_calls")
                    .and_then(Value::as_array)
                    .is_none_or(Vec::is_empty) =>
            {
                return Some(FoundStatus::Review);
            }
            Some("USER_INPUT" | "PLANNER_RESPONSE") => return Some(FoundStatus::Running),
            Some("ERROR_MESSAGE") => return Some(FoundStatus::Review),
            _ => {}
        }
    }
    None
}

fn is_agy_busy_status(status: &str) -> bool {
    let up = status.to_ascii_uppercase();
    up.contains("RUNNING") || up.contains("BUSY") || up.contains("CANCELING")
}

fn parse_workspace_uri(raw: &str) -> Option<PathBuf> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    if let Some(rest) = s
        .strip_prefix("file:///")
        .or_else(|| s.strip_prefix("FILE:///"))
    {
        let decoded = percent_decode(rest);
        // On Windows `file:///C:/repo` -> `C:/repo`; on Unix `file:///home/u/repo` -> `/home/u/repo`.
        let is_win_drive = decoded.len() >= 2
            && decoded.as_bytes()[0].is_ascii_alphabetic()
            && decoded.as_bytes()[1] == b':';
        if is_win_drive {
            return Some(PathBuf::from(decoded));
        }
        return Some(PathBuf::from(format!("/{decoded}")));
    }
    Some(PathBuf::from(s))
}

// ---------------------------------------------------------------------------------------------
// OS and filesystem helpers (strictly read-only, zero subprocesses)

/// Check whether `pid` is currently alive without spawning any subprocess or console window.
pub fn is_process_alive(pid: u32) -> bool {
    if pid == 0 {
        return false;
    }
    #[cfg(unix)]
    {
        let Ok(pid) = libc::pid_t::try_from(pid) else {
            return false;
        };
        // SAFETY: signal 0 performs only an existence/permission check.
        let rc = unsafe { libc::kill(pid, 0) };
        if rc == 0 {
            return true;
        }
        std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM)
    }
    #[cfg(windows)]
    {
        use std::ffi::c_void;
        const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
        const STILL_ACTIVE: u32 = 259;
        const ERROR_ACCESS_DENIED: u32 = 5;
        #[link(name = "kernel32")]
        extern "system" {
            fn OpenProcess(access: u32, inherit: i32, pid: u32) -> *mut c_void;
            fn GetExitCodeProcess(handle: *mut c_void, code: *mut u32) -> i32;
            fn GetLastError() -> u32;
            fn CloseHandle(handle: *mut c_void) -> i32;
        }
        // SAFETY: standard Win32 process query; handle is always closed when non-null.
        unsafe {
            let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
            if handle.is_null() {
                return GetLastError() == ERROR_ACCESS_DENIED;
            }
            let mut code: u32 = 0;
            let ok = GetExitCodeProcess(handle, &mut code) != 0;
            CloseHandle(handle);
            ok && code == STILL_ACTIVE
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
        false
    }
}

pub(crate) fn user_home() -> Option<PathBuf> {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env::var_os(key).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn collect_subdirs(root: &Path, into: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|n| !n.starts_with('.') && !n.to_ascii_lowercase().ends_with(".lock"))
        })
        .map(|e| e.path())
        .collect();
    dirs.sort();
    into.extend(dirs);
}

fn dir_account_label(dir: &Path, default_name: &str) -> Option<String> {
    let name = dir.file_name()?.to_str()?;
    (name != default_name).then(|| name.to_owned())
}

fn valid_session_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path).ok().map(|s| s.trim().to_owned())
}

fn read_proc_link(path: &Path, allow_file_fallback: bool) -> Option<PathBuf> {
    if let Ok(target) = fs::read_link(path) {
        return Some(target);
    }
    if allow_file_fallback {
        let text = fs::read_to_string(path).ok()?;
        let trimmed = text.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    None
}

fn read_proc_start_ticks(proc_pid_dir: &Path, pid_str: &str) -> Option<String> {
    let stat = fs::read_to_string(proc_pid_dir.join("stat")).ok()?;
    let close = stat.rfind(')')?;
    if !stat.starts_with(&format!("{pid_str} (")) {
        return None;
    }
    let fields: Vec<&str> = stat[close + 1..].split_whitespace().collect();
    let ticks = *fields.get(19)?;
    ticks.bytes().all(|b| b.is_ascii_digit()).then(|| ticks.to_owned())
}

fn read_tail_lines(path: &Path, max_bytes: u64) -> Option<Vec<String>> {
    let mut file = File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    let to_read = len.min(max_bytes);
    let start = len - to_read;
    if start > 0 {
        file.seek(SeekFrom::Start(start)).ok()?;
    }
    let mut bytes = Vec::with_capacity(to_read as usize);
    file.take(to_read).read_to_end(&mut bytes).ok()?;
    let slice = if start > 0 {
        let nl = bytes.iter().position(|&b| b == b'\n')?;
        &bytes[nl + 1..]
    } else {
        &bytes[..]
    };
    let text = String::from_utf8_lossy(slice);
    Some(
        text.lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_owned)
            .collect(),
    )
}

fn is_recent_file(path: &Path, now_secs: u64, window_secs: u64) -> bool {
    let Ok(meta) = fs::metadata(path) else {
        return false;
    };
    let Ok(mtime) = meta.modified() else {
        return false;
    };
    let Ok(secs) = mtime.duration_since(UNIX_EPOCH).map(|d| d.as_secs()) else {
        return false;
    };
    now_secs.saturating_sub(secs) <= window_secs
}

fn now_unix_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

fn percent_encode_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for byte in input.as_bytes() {
        let safe = byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~');
        if safe {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
