//! One-click workspace setup (F126), explicit-confirmation Park & Sweep plans (F225), and
//! ergonomic status-line & CLI alias helpers (F70 / F187).
//!
//! Adapted in design and safety rules from `src/workspace-setup.ts`, `src/park-sweep.ts`, and
//! `src/status-line.ts` (`r-spring/entomatical`, branch `development/entomatica` at
//! `1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee`, GNU GPL version 3 per `LICENSE`).
//! Changed: standalone Rust for Windows/Linux (`CREATE_NO_WINDOW`), keeps `.entomatica/` strictly
//! separate from Entomatical, and enforces enumerate-then-act confirmation tokens.

use crate::board::Board;
use crate::util::fsx::{read_capped, write_json_atomic};
use crate::util::hash::fnv1a_hex;
use crate::util::path::{is_symlink_or_reparse, norm_key};
use crate::util::proc::{git_ok, git_stdout};
use crate::util::sql::open_wal_db;
use crate::util::text::{first_line, strip_bom};
use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const DEFAULT_BOARD_LIMIT: u32 = 4;
const DEFAULT_DEAD_STALE_SECS: i64 = 7 * 24 * 60 * 60;
const MAX_SETTINGS_BYTES: usize = 1 << 20;
const MAX_DIR_WALK_ENTRIES: usize = 50_000;

fn canonical_key(path: &Path) -> String {
    let k = norm_key(path);
    if cfg!(target_os = "macos") { k.to_ascii_lowercase() } else { k }
}

fn fnv1a_token(items: &[String]) -> String {
    let mut buf = Vec::new();
    for item in items { buf.extend_from_slice(item.as_bytes()); buf.push(0x1e); }
    fnv1a_hex(&buf)
}

/// Walks a directory once (bounded by `MAX_DIR_WALK_ENTRIES`) returning `(bytes, entries, max_mtime_secs)`
/// without following symlinks/reparse points.
fn dir_stats(root: &Path) -> (u64, u64, u64) {
    let (mut bytes, mut count, mut max_mtime, mut visited) = (0u64, 0u64, 0u64, 0usize);
    let mut stack = vec![root.to_path_buf()];
    while let Some(path) = stack.pop() {
        if visited >= MAX_DIR_WALK_ENTRIES { break; }
        visited += 1;
        let Ok(meta) = fs::symlink_metadata(&path) else { continue };
        if is_symlink_or_reparse(&path) { continue; }
        if let Ok(m) = meta.modified().and_then(|t| t.duration_since(UNIX_EPOCH).map_err(|_| std::io::Error::other("pre-epoch"))) {
            max_mtime = max_mtime.max(m.as_secs());
        }
        if meta.is_file() {
            bytes = bytes.saturating_add(meta.len());
            count = count.saturating_add(1);
        } else if meta.is_dir() {
            // Skip descending into known huge generated build/dependency dirs to avoid redundant multi-second walks.
            let skip_descend = path != root && path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                matches!(n, "target" | "node_modules" | ".venv" | "venv" | "__pycache__" | ".next" | "dist")
            });
            if skip_descend {
                count = count.saturating_add(1);
                continue;
            }
            if let Ok(entries) = fs::read_dir(&path) {
                for e in entries.flatten() {
                    if visited + stack.len() >= MAX_DIR_WALK_ENTRIES { break; }
                    stack.push(e.path());
                }
            }
        }
    }
    (bytes, count, max_mtime)
}

fn is_managed_task_branch(name: &str) -> bool {
    name.strip_prefix("entomatica/")
        .or_else(|| name.strip_prefix("task/"))
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn parse_worktree_task_id(name: &str) -> Option<u32> {
    let raw = name.strip_prefix("task-").unwrap_or(name);
    (!raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit())).then(|| raw.parse::<u32>().ok()).flatten()
}

/// Collects up to `cap` regular files (relative paths) inside an unregistered directory, ignoring `.git`.
fn sample_regular_files(root: &Path, cap: usize) -> (Vec<String>, bool) {
    let mut found = Vec::new();
    let mut more = false;
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, prefix)) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        let mut items: Vec<_> = entries.flatten().collect();
        items.sort_by_key(|e| e.file_name());
        for entry in items {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if prefix.is_empty() && name == ".git" { continue; }
            if is_symlink_or_reparse(&path) { continue; }
            let Ok(meta) = fs::symlink_metadata(&path) else { continue };
            let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            if meta.is_file() {
                if found.len() >= cap { more = true; return (found, more); }
                found.push(rel);
            } else if meta.is_dir() {
                stack.push((path, rel));
            }
        }
    }
    (found, more)
}

// ---- F126: One-click workspace setup ------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupOptions {
    pub remote_url: Option<String>, pub init_board: bool, pub board_limit: u32,
    pub create_workspace_file: bool, pub ensure_vscode_exclude: bool,
}
impl Default for SetupOptions {
    fn default() -> Self { Self { remote_url: None, init_board: true, board_limit: DEFAULT_BOARD_LIMIT, create_workspace_file: true, ensure_vscode_exclude: true } }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteOutcome { NoneRequested, Added(String), KeptExisting(String), SkippedTrackedByOuterRepo }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupReport {
    pub dir: PathBuf, pub workspace_file: Option<PathBuf>, pub created_workspace_file: bool,
    pub updated_search_exclude: bool, pub git_initialized: bool, pub existing_git_repo: bool,
    pub remote: RemoteOutcome, pub board_initialized: bool, pub existing_board: bool, pub notes: Vec<String>,
}

pub fn sanitize_remote_url(raw: &str) -> Result<Option<String>> {
    let t = raw.trim();
    if t.is_empty() { return Ok(None); }
    ensure!(!t.starts_with('-'), "Remote URL must not start with '-'");
    ensure!(!t.bytes().any(|b| b < 0x20 || b == 0x7f), "Remote URL contains invalid control characters");
    ensure!(!t.contains("::"), "Remote URL must not use git remote helper syntax ('::')");
    if let Some((scheme, _)) = t.split_once("://") {
        let low = scheme.to_ascii_lowercase();
        ensure!(
            matches!(low.as_str(), "https" | "http" | "ssh" | "git" | "file"),
            "Unsupported git remote URL scheme {scheme:?}; use https, http, ssh, git, or file"
        );
        return Ok(Some(t.to_owned()));
    }
    if let Some((left, right)) = t.split_once(':') {
        let win_drive = left.len() == 1 && left.as_bytes()[0].is_ascii_alphabetic()
            && (right.starts_with('\\') || right.starts_with('/'));
        let scp_style = !left.is_empty() && !left.contains('/') && !left.contains('\\')
            && !left.contains(char::is_whitespace) && !right.is_empty();
        ensure!(win_drive || scp_style, "Unsupported git remote URL {t:?}");
    }
    Ok(Some(t.to_owned()))
}

fn ensure_search_exclude(dir: &Path) -> Result<(bool, Option<String>)> {
    let vscode_dir = dir.join(".vscode");
    ensure!(!is_symlink_or_reparse(&vscode_dir), "Refusing symlink or reparse point at {}", vscode_dir.display());
    let file = vscode_dir.join("settings.json");
    let mut data = Map::new();
    match fs::symlink_metadata(&file) {
        Ok(meta) => {
            ensure!(!is_symlink_or_reparse(&file) && meta.is_file(), "Refusing non-regular file or symlink at {}", file.display());
            ensure!(meta.len() <= MAX_SETTINGS_BYTES as u64, "{} exceeds {} bytes", file.display(), MAX_SETTINGS_BYTES);
            let bytes = read_capped(&file, MAX_SETTINGS_BYTES + 1).with_context(|| format!("reading {}", file.display()))?;
            ensure!(bytes.len() <= MAX_SETTINGS_BYTES, "{} exceeds {} bytes", file.display(), MAX_SETTINGS_BYTES);
            let raw = String::from_utf8(bytes).with_context(|| format!("{} is not valid UTF-8", file.display()))?;
            match serde_json::from_str::<Value>(strip_bom(&raw)) {
                Ok(Value::Object(map)) => data = map,
                Ok(_) => return Ok((false, Some("kept existing .vscode/settings.json unchanged (root is not an object)".to_owned()))),
                Err(_) => return Ok((false, Some("kept existing .vscode/settings.json unchanged (not strict JSON)".to_owned()))),
            }
        }
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("inspecting {}", file.display())),
    }
    let mut exclude = match data.get("search.exclude") {
        None => Map::new(),
        Some(Value::Object(map)) => map.clone(),
        Some(_) => return Ok((false, Some("kept existing search.exclude unchanged (not an object)".to_owned()))),
    };
    // Set either way, it is the user's own choice.
    if exclude.contains_key("**/.entomatica") { return Ok((false, None)); }
    exclude.insert("**/.entomatica".to_owned(), Value::Bool(true));
    data.insert("search.exclude".to_owned(), Value::Object(exclude));
    fs::create_dir_all(&vscode_dir)?;
    ensure!(!is_symlink_or_reparse(&vscode_dir) && !is_symlink_or_reparse(&file), "Refusing symlink at {}", file.display());
    write_json_atomic(&file, &Value::Object(data), true)?;
    Ok((true, None))
}

fn find_or_plan_workspace_file(dir: &Path) -> Result<(PathBuf, bool)> {
    let base = dir.file_name().and_then(|n| n.to_str()).filter(|s| !s.is_empty()).unwrap_or("workspace");
    let own = dir.join(format!("{base}.code-workspace"));
    if own.exists() { return Ok((own, true)); }
    let mut existing = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name().to_str().is_some_and(|n| n.ends_with(".code-workspace")) { existing.push(entry.path()); }
    }
    Ok(if existing.len() == 1 { (existing.remove(0), true) } else { (own, false) })
}

fn init_board_dir(dir: &Path, limit: u32) -> Result<bool> {
    let (state, db_path) = (dir.join(".entomatica"), dir.join(".entomatica").join("board.sqlite3"));
    if db_path.exists() { return Ok(false); }
    if !state.exists() { Board::init(dir, limit.max(1))?; return Ok(true); }
    ensure!(!is_symlink_or_reparse(&state), "Refusing symlink or reparse point at {}", state.display());
    let ignore = state.join(".gitignore");
    ensure!(!is_symlink_or_reparse(&ignore), "Refusing symlink or reparse point at {}", ignore.display());
    match OpenOptions::new().write(true).create_new(true).open(&ignore) {
        Ok(mut f) => f.write_all(b"*\n")?,
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e).with_context(|| format!("creating {}", ignore.display())),
    }
    let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
    let tmp = state.join(format!("board.sqlite3.tmp-{}-{nanos}", std::process::id()));
    let cleanup = |p: &Path| {
        for suf in ["", "-wal", "-shm"] {
            let mut os = p.as_os_str().to_owned();
            os.push(suf);
            let _ = fs::remove_file(PathBuf::from(os));
        }
    };
    let res = open_wal_db(&tmp, 5_000).and_then(|c| c.execute_batch(&format!(
        "BEGIN IMMEDIATE; PRAGMA application_id = {}; {} PRAGMA user_version = {}; INSERT INTO settings(id, capacity) VALUES (1, {}); COMMIT; PRAGMA wal_checkpoint(TRUNCATE);",
        crate::board::APP_ID, crate::board::BOARD_SCHEMA, crate::board::FORMAT, limit.max(1)
    )).context("initializing Entomatica board schema"));
    if let Err(err) = res { cleanup(&tmp); return Err(err); }
    if db_path.exists() { cleanup(&tmp); return Ok(false); }
    if let Err(err) = fs::rename(&tmp, &db_path) {
        cleanup(&tmp);
        if db_path.exists() { return Ok(false); }
        return Err(err).with_context(|| format!("renaming {} to {}", tmp.display(), db_path.display()));
    }
    Ok(true)
}

pub fn setup_workspace(dir: &Path, remote_url: Option<&str>, init_board: bool) -> Result<SetupReport> {
    let opts = SetupOptions {
        remote_url: remote_url.map(sanitize_remote_url).transpose()?.flatten(),
        init_board,
        ..SetupOptions::default()
    };
    setup_workspace_with_options(dir, &opts)
}

pub fn setup_workspace_with_options(dir: &Path, opts: &SetupOptions) -> Result<SetupReport> {
    ensure!(dir.is_dir(), "{} does not exist or is not a directory", dir.display());
    let clean_remote = opts.remote_url.as_deref().map(sanitize_remote_url).transpose()?.flatten();
    let (mut notes, mut workspace_file, mut created_workspace_file) = (Vec::new(), None, false);

    if opts.create_workspace_file {
        let (ws, exists) = find_or_plan_workspace_file(dir)?;
        if !exists {
            ensure!(!is_symlink_or_reparse(&ws), "Refusing symlink or reparse point at {}", ws.display());
            match OpenOptions::new().write(true).create_new(true).open(&ws) {
                Ok(mut f) => {
                    f.write_all(b"{\n\t\"folders\": [\n\t\t{\n\t\t\t\"path\": \".\"\n\t\t}\n\t],\n\t\"settings\": {}\n}\n")?;
                    created_workspace_file = true;
                    if let Some(name) = ws.file_name().and_then(|n| n.to_str()) { notes.push(format!("created {name}")); }
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e).with_context(|| format!("creating {}", ws.display())),
            }
        }
        workspace_file = Some(ws);
    }

    let mut updated_search_exclude = false;
    if opts.ensure_vscode_exclude {
        let (changed, note) = ensure_search_exclude(dir)?;
        updated_search_exclude = changed;
        if changed { notes.push("excluded **/.entomatica from VS Code search".to_owned()); }
        if let Some(n) = note { notes.push(n); }
    }

    let (mut git_initialized, mut existing_git_repo, mut tracked_by_outer) = (false, false, false);
    if let Ok(top_str) = git_stdout(dir, &["rev-parse", "--show-toplevel"]) {
        let top_dir = PathBuf::from(top_str.trim());
        if canonical_key(&top_dir) == canonical_key(dir) {
            existing_git_repo = true;
            notes.push("kept existing git repository and history".to_owned());
        } else if git_stdout(dir, &["ls-files", "--", "."]).is_ok_and(|s| s.trim().is_empty()) {
            git_stdout(dir, &["init", "-b", "main"])?;
            git_initialized = true;
            notes.push(format!("initialized standalone git repository (outer {} tracks none of its files)",
                top_dir.file_name().and_then(|n| n.to_str()).unwrap_or("repo")));
        } else {
            existing_git_repo = true;
            tracked_by_outer = true;
            notes.push(format!("folder is already tracked by outer git repository {}; skipped git init and remote changes", top_dir.display()));
        }
    } else {
        git_stdout(dir, &["init", "-b", "main"])?;
        git_initialized = true;
        notes.push("initialized local git repository on branch main".to_owned());
    }

    let remote = if tracked_by_outer {
        RemoteOutcome::SkippedTrackedByOuterRepo
    } else if let Some(url) = clean_remote {
        if git_stdout(dir, &["remote"]).unwrap_or_default().lines().any(|r| r.trim() == "origin") {
            let current = git_stdout(dir, &["remote", "get-url", "origin"]).unwrap_or_default().trim().to_owned();
            notes.push(format!("kept existing origin remote ({current}); never overwritten"));
            RemoteOutcome::KeptExisting(current)
        } else {
            git_stdout(dir, &["remote", "add", "--", "origin", &url])?;
            notes.push(format!("added remote origin ({url}); nothing was pushed"));
            RemoteOutcome::Added(url)
        }
    } else {
        RemoteOutcome::NoneRequested
    };

    let (mut board_initialized, mut existing_board) = (false, false);
    if opts.init_board {
        if dir.join(".entomatica").join("board.sqlite3").exists() {
            existing_board = true;
            notes.push("kept existing .entomatica board".to_owned());
        } else if init_board_dir(dir, opts.board_limit)? {
            board_initialized = true;
            notes.push("initialized .entomatica board".to_owned());
        }
    }

    Ok(SetupReport {
        dir: dir.to_path_buf(), workspace_file, created_workspace_file, updated_search_exclude,
        git_initialized, existing_git_repo, remote, board_initialized, existing_board, notes,
    })
}

// ---- F225: Explicit-confirmation Park & Sweep plans ---------------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEntry {
    pub id: u32, pub title: String, pub state: String,
    #[serde(default)] pub group: String, #[serde(default)] pub place: String, #[serde(default)] pub isolated: bool,
    #[serde(default)] pub pid: Option<u32>, #[serde(default)] pub held: bool, #[serde(default)] pub session: String,
    #[serde(default)] pub worktree: Option<PathBuf>, #[serde(default)] pub branch: Option<String>,
    #[serde(default)] pub updated_at: i64, #[serde(default)] pub adopted: bool,
    #[serde(default)] pub completing: bool, #[serde(default)] pub cancelled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParkOptions { pub include_waiting: bool }
impl Default for ParkOptions { fn default() -> Self { Self { include_waiting: true } } }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParkCandidate { pub id: u32, pub title: String, pub state: String, pub place: String, pub pid: Option<u32>, pub reason: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParkSkipped { pub id: u32, pub title: String, pub reason: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParkPlan { pub to_park: Vec<ParkCandidate>, pub skipped: Vec<ParkSkipped>, pub confirmation_token: String }

impl ParkPlan {
    pub fn is_empty(&self) -> bool { self.to_park.is_empty() }

    pub fn summary_text(&self) -> String {
        if self.to_park.is_empty() && self.skipped.is_empty() { return "No active sessions to park.".to_owned(); }
        let mut out = vec![format!(
            "Park plan ({} session{} to stop, {} skipped). Nothing has been stopped yet.",
            self.to_park.len(), if self.to_park.len() == 1 { "" } else { "s" }, self.skipped.len()
        )];
        for c in &self.to_park {
            let pid = c.pid.map_or_else(String::new, |p| format!(" pid:{p}"));
            out.push(format!("  stop #{} \"{}\" [{} · {}{pid}] ({})", c.id, c.title, c.state, c.place, c.reason));
        }
        for s in &self.skipped { out.push(format!("  skip #{} \"{}\" ({})", s.id, s.title, s.reason)); }
        if !self.to_park.is_empty() {
            out.push(format!("Re-run with --confirm {} to stop these sessions.", self.confirmation_token));
        }
        out.join("\n")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmAction { pub confirmed: bool, pub token: String, pub allow_unmerged_branches: bool }

impl ConfirmAction {
    pub fn yes(token: impl Into<String>) -> Self { Self { confirmed: true, token: token.into(), allow_unmerged_branches: false } }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParkExecutionReport { pub parked_ids: Vec<u32>, pub errors: Vec<(u32, String)> }

impl ParkExecutionReport {
    pub fn summary_text(&self) -> String {
        let mut out: Vec<String> = self.parked_ids.iter().map(|id| format!("Asked #{id} to stop")).collect();
        out.extend(self.errors.iter().map(|(id, e)| format!("Could not stop #{id}: {e}")));
        if out.is_empty() { out.push("No active sessions to park.".to_owned()); }
        out.join("\n")
    }
}

pub fn park_plan(tasks: &[TaskEntry], opts: &ParkOptions) -> ParkPlan {
    let (mut to_park, mut skipped, mut tok_entries) = (Vec::new(), Vec::new(), Vec::new());
    for t in tasks {
        if t.state == "done" { continue; }
        let is_running = matches!(t.state.as_str(), "running" | "starting");
        let is_waiting = opts.include_waiting && (t.group == "needs-input" || t.state == "interrupted");
        if !is_running && !is_waiting { continue; }
        if t.completing || t.adopted {
            skipped.push(ParkSkipped {
                id: t.id, title: t.title.clone(),
                reason: (if t.completing { "finish in progress" } else { "adopted external session" }).to_owned(),
            });
            continue;
        }
        let reason = if is_running { "active running session" } else if t.state == "interrupted" { "interrupted session" } else { "waiting for input" };
        let place = if t.place.is_empty() { "terminal".to_owned() } else { t.place.clone() };
        tok_entries.push((t.id, format!("park:{}:{}:{}:{}:{}", t.id, t.state, t.pid.unwrap_or(0), place, t.session)));
        to_park.push(ParkCandidate { id: t.id, title: t.title.clone(), state: t.state.clone(), place, pid: t.pid, reason: reason.to_owned() });
    }
    to_park.sort_by_key(|c| c.id);
    skipped.sort_by_key(|s| s.id);
    tok_entries.sort_by_key(|(id, _)| *id);
    let confirmation_token = fnv1a_token(&tok_entries.into_iter().map(|(_, k)| k).collect::<Vec<_>>());
    ParkPlan { to_park, skipped, confirmation_token }
}

pub fn execute_park_plan<F: FnMut(&ParkCandidate) -> Result<()>>(plan: &ParkPlan, confirmation: &ConfirmAction, mut stop_fn: F) -> Result<ParkExecutionReport> {
    ensure!(confirmation.confirmed, "Refused to park sessions without explicit user confirmation (pass --confirm {})", plan.confirmation_token);
    ensure!(confirmation.token == plan.confirmation_token, "Confirmation token mismatch: re-enumerate the park plan before confirming");
    let mut report = ParkExecutionReport::default();
    for c in &plan.to_park {
        match stop_fn(c) {
            Ok(()) => report.parked_ids.push(c.id),
            Err(e) => report.errors.push((c.id, format!("{e:#}"))),
        }
    }
    Ok(report)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepOptions { pub now_secs: i64, pub stale_secs: i64 }
impl Default for SweepOptions { fn default() -> Self { Self { now_secs: 0, stale_secs: DEFAULT_DEAD_STALE_SECS } } }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrphanWorktree { pub name: String, pub path: PathBuf, pub bytes: u64, pub reason: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrphanBranch { pub name: String, pub merged_into_head: bool, pub reason: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeadTaskCandidate { pub id: u32, pub title: String, pub state: String, pub reason: String, pub detail: String }

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepPlan {
    pub orphan_worktrees: Vec<OrphanWorktree>, pub orphan_branches: Vec<OrphanBranch>,
    pub dead_tasks: Vec<DeadTaskCandidate>, pub total_worktree_bytes: u64, pub confirmation_token: String,
}

impl SweepPlan {
    pub fn has_deletable_targets(&self) -> bool { !self.orphan_worktrees.is_empty() || !self.orphan_branches.is_empty() }

    pub fn summary_text(&self) -> String {
        if !self.has_deletable_targets() && self.dead_tasks.is_empty() {
            return "No orphan worktrees, orphan branches, or stale tasks found.".to_owned();
        }
        let mut out = vec![format!(
            "Sweep plan ({} orphan worktree{}, {} bytes; {} orphan branch{}; {} stale/dead task{}). Nothing has been deleted yet.",
            self.orphan_worktrees.len(), if self.orphan_worktrees.len() == 1 { "" } else { "s" }, self.total_worktree_bytes,
            self.orphan_branches.len(), if self.orphan_branches.len() == 1 { "" } else { "es" },
            self.dead_tasks.len(), if self.dead_tasks.len() == 1 { "" } else { "s" },
        )];
        for wt in &self.orphan_worktrees { out.push(format!("  remove dir  {} ({} bytes) — {}", wt.path.display(), wt.bytes, wt.reason)); }
        for br in &self.orphan_branches {
            let st = if br.merged_into_head { "merged" } else { "UNMERGED (requires --allow-unmerged)" };
            out.push(format!("  delete branch {} [{st}] — {}", br.name, br.reason));
        }
        for d in &self.dead_tasks { out.push(format!("  review task #{} \"{}\" [{}]: {}", d.id, d.title, d.reason, d.detail)); }
        if self.has_deletable_targets() {
            out.push(format!("Re-run with --confirm {} to remove the listed orphan worktrees and merged branches.", self.confirmation_token));
        }
        out.join("\n")
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepExecutionReport {
    pub removed_worktrees: Vec<PathBuf>, pub deleted_branches: Vec<String>,
    pub skipped_unmerged_branches: Vec<String>, pub errors: Vec<String>,
}

impl SweepExecutionReport {
    pub fn summary_text(&self) -> String {
        let mut out: Vec<String> = self.removed_worktrees.iter().map(|p| format!("Removed {}", p.display())).collect();
        out.extend(self.deleted_branches.iter().map(|n| format!("Deleted branch {n}")));
        out.extend(self.skipped_unmerged_branches.iter().map(|n| format!("Kept branch {n}: it has work that is not merged (--allow-unmerged deletes it)")));
        out.extend(self.errors.iter().cloned());
        if out.is_empty() { out.push("Nothing to remove.".to_owned()); }
        out.join("\n")
    }
}

pub fn sweep_plan(repo_dir: &Path, tasks: &[TaskEntry], opts: &SweepOptions) -> Result<SweepPlan> {
    let wt_root = repo_dir.join(".entomatica").join("worktrees");
    let (mut known_wt, mut known_br) = (HashSet::new(), HashSet::new());
    for t in tasks {
        if let Some(wt) = &t.worktree {
            known_wt.insert(canonical_key(&if wt.is_absolute() { wt.clone() } else { repo_dir.join(wt) }));
        }
        if t.isolated {
            known_wt.insert(canonical_key(&wt_root.join(t.id.to_string())));
            known_wt.insert(canonical_key(&wt_root.join(format!("task-{}", t.id))));
            known_br.insert(format!("entomatica/{}", t.id));
            known_br.insert(format!("task/{}", t.id));
        }
        if let Some(br) = t.branch.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            known_br.insert(br.to_owned());
        }
    }

    // An empty folder of a finished task holds nothing: a program was still in it when Finish deleted the rest.
    let finished: HashSet<String> = tasks.iter().filter(|t| t.isolated && t.state == "done" && !t.completing)
        .map(|t| canonical_key(&wt_root.join(t.id.to_string()))).collect();
    let mut orphan_worktrees = Vec::new();
    let mut wt_token_meta: HashMap<String, (u64, u64)> = HashMap::new();
    if fs::symlink_metadata(&wt_root).is_ok_and(|m| m.is_dir()) && !is_symlink_or_reparse(&wt_root) {
        let mut entries: Vec<_> = fs::read_dir(&wt_root)?.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            if is_symlink_or_reparse(&path) || !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) { continue; }
            let name = entry.file_name().to_string_lossy().into_owned();
            let key = canonical_key(&path);
            let emptied = finished.contains(&key) && fs::read_dir(&path).is_ok_and(|mut d| d.next().is_none());
            if name != "_spare" && (emptied || !known_wt.contains(&key)) {
                let (bytes, count, max_mtime) = dir_stats(&path);
                wt_token_meta.insert(key, (count, max_mtime));
                let reason = if emptied { "empty folder left by a finished task" } else { "worktree directory has no active task on the board" };
                orphan_worktrees.push(OrphanWorktree { name, path, bytes, reason: reason.to_owned() });
            }
        }
    }

    let mut orphan_branches = Vec::new();
    let mut branch_oids: HashMap<String, String> = HashMap::new();
    if git_ok(repo_dir, &["rev-parse", "--git-dir"]) {
        let current = git_stdout(repo_dir, &["symbolic-ref", "--short", "HEAD"]).ok().map(|s| s.trim().to_owned());
        let merged: HashSet<String> = git_stdout(repo_dir, &["branch", "--merged", "HEAD", "--format=%(refname:short)"])
            .map(|out| out.lines().map(|l| l.trim().to_owned()).filter(|s| !s.is_empty()).collect())
            .unwrap_or_default();
        if let Ok(branches) = git_stdout(repo_dir, &["branch", "--format=%(refname:short)\t%(objectname)"]) {
            for line in branches.lines().map(str::trim).filter(|s| !s.is_empty()) {
                let (name, oid) = line.split_once('\t').unwrap_or((line, ""));
                if !is_managed_task_branch(name) || current.as_deref() == Some(name) || known_br.contains(name) { continue; }
                branch_oids.insert(name.to_owned(), oid.trim().to_owned());
                orphan_branches.push(OrphanBranch {
                    name: name.to_owned(), merged_into_head: merged.contains(name),
                    reason: "branch has no active task on the board".to_owned(),
                });
            }
        }
    }

    let mut dead_tasks = Vec::new();
    for t in tasks {
        if matches!(t.state.as_str(), "done" | "running" | "starting") || t.completing { continue; }
        let dead = if t.cancelled {
            Some(("cancelled", "Cancelled task remaining on board".to_owned()))
        } else if t.state == "interrupted" {
            Some(("interrupted", "Session lost its owner; inspect then run entomatica resolve".to_owned()))
        } else if t.isolated && !t.adopted && t.worktree.as_ref().is_some_and(|wt| !(if wt.is_absolute() { wt.clone() } else { repo_dir.join(wt) }).exists()) {
            Some(("missing-worktree", format!("Worktree directory is missing on disk ({})", t.worktree.as_ref().unwrap().display())))
        } else if (t.state == "review" || t.group == "needs-input") && t.session.is_empty() && !t.isolated
            && opts.now_secs > 0 && t.updated_at > 0 && opts.now_secs.saturating_sub(t.updated_at) >= opts.stale_secs
        {
            Some(("abandoned-stale", "Inactive record with no session or worktree".to_owned()))
        } else { None };
        if let Some((reason, detail)) = dead {
            dead_tasks.push(DeadTaskCandidate { id: t.id, title: t.title.clone(), state: t.state.clone(), reason: reason.to_owned(), detail });
        }
    }

    let total_worktree_bytes = orphan_worktrees.iter().fold(0u64, |acc, w| acc.saturating_add(w.bytes));
    let mut tok_parts: Vec<String> = orphan_worktrees.iter().map(|w| {
        let key = canonical_key(&w.path);
        let (cnt, mtime) = wt_token_meta.get(&key).copied().unwrap_or((0, 0));
        format!("wt:{key}:{}:{cnt}:{mtime}", w.bytes)
    }).collect();
    tok_parts.extend(orphan_branches.iter().map(|b| {
        let oid = branch_oids.get(&b.name).map(String::as_str).unwrap_or("");
        format!("br:{}:{}:{oid}", b.name, b.merged_into_head)
    }));
    Ok(SweepPlan { orphan_worktrees, orphan_branches, dead_tasks, total_worktree_bytes, confirmation_token: fnv1a_token(&tok_parts) })
}

pub fn execute_sweep_plan(repo_dir: &Path, plan: &SweepPlan, confirmation: &ConfirmAction) -> Result<SweepExecutionReport> {
    execute_sweep_plan_forced(repo_dir, plan, confirmation, false)
}

pub fn execute_sweep_plan_forced(repo_dir: &Path, plan: &SweepPlan, confirmation: &ConfirmAction, force_dirty: bool) -> Result<SweepExecutionReport> {
    ensure!(confirmation.confirmed, "Refused to sweep orphan worktrees or branches without explicit user confirmation (pass --confirm {})", plan.confirmation_token);
    ensure!(confirmation.token == plan.confirmation_token, "Confirmation token mismatch: re-enumerate the sweep plan before confirming");

    let mut report = SweepExecutionReport::default();
    let wt_root = repo_dir.join(".entomatica").join("worktrees");
    let wt_root_safe = fs::symlink_metadata(&wt_root).is_ok_and(|m| m.is_dir()) && !is_symlink_or_reparse(&wt_root);
    let wt_root_key = canonical_key(&wt_root);
    let in_git = git_ok(repo_dir, &["rev-parse", "--git-dir"]);
    let registered: Result<HashSet<String>, String> = if in_git {
        git_stdout(repo_dir, &["worktree", "list", "--porcelain"])
            .map(|out| out.lines().filter_map(|l| l.strip_prefix("worktree ")).map(|p| canonical_key(Path::new(p.trim()))).collect())
            .map_err(|e| format!("Could not list git worktrees: {e:#}"))
    } else { Ok(HashSet::new()) };

    for wt in &plan.orphan_worktrees {
        match fs::symlink_metadata(&wt.path) {
            Ok(_) => {}
            Err(e) if e.kind() == ErrorKind::NotFound => continue,
            Err(e) => { report.errors.push(format!("Could not inspect {}: {e}", wt.path.display())); continue; }
        }
        if !wt_root_safe { report.errors.push(format!("Refused to remove {}: {} is missing or a symlink", wt.path.display(), wt_root.display())); continue; }
        if is_symlink_or_reparse(&wt.path) { report.errors.push(format!("Refused to remove {}: path is a symlink or reparse point", wt.path.display())); continue; }
        let key = canonical_key(&wt.path);
        if !(key.starts_with(&format!("{wt_root_key}/")) && key.len() > wt_root_key.len() + 1) {
            report.errors.push(format!("Refused to remove {}: outside {}", wt.path.display(), wt_root.display()));
            continue;
        }
        let reg = match &registered { Ok(s) => s, Err(e) => { report.errors.push(format!("Refused to remove {}: {e}", wt.path.display())); continue; } };
        if reg.contains(&key) {
            match crate::session::release_links(&wt.path, false) {
                Ok(changed) if changed.is_empty() => {}
                Ok(changed) => { report.errors.push(format!("Kept {}, which holds changes that are not committed: {}", wt.path.display(), changed.join(", "))); continue; }
                Err(e) => { report.errors.push(format!("Kept {}: {e:#}", wt.path.display())); continue; }
            }
            match git_stdout(repo_dir, &["worktree", "remove", "--", &wt.path.to_string_lossy()]) {
                Ok(_) if !wt.path.exists() => report.removed_worktrees.push(wt.path.clone()),
                Ok(_) => report.errors.push(format!("git worktree remove finished but {} still exists", wt.path.display())),
                Err(e) => report.errors.push(format!("Kept {}, which git would not remove: {e:#}", wt.path.display())),
            }
            continue;
        }
        if !force_dirty {
            // If this matches a numeric task worktree with an existing branch, verify via clear_leftover first.
            if in_git {
                if let Some(id) = parse_worktree_task_id(&wt.name) {
                    if canonical_key(&crate::session::folder(repo_dir, id)) == key {
                        let matching_branch = [format!("entomatica/{id}"), format!("task/{id}")].into_iter()
                            .find(|b| crate::session::branched(repo_dir, b));
                        if let Some(br) = matching_branch {
                            match crate::session::clear_leftover(repo_dir, id, &br) {
                                Ok(true) if wt.path.exists() => { report.errors.push(format!("Kept {}, which is empty: a program is still in it. End that program, then sweep again", wt.path.display())); continue; }
                                Ok(true) => { report.removed_worktrees.push(wt.path.clone()); continue; }
                                Ok(false) => {}
                                Err(e) => { report.errors.push(format!("Kept {}: {e:#}", wt.path.display())); continue; }
                            }
                        }
                    }
                }
            }
            // Otherwise verify unregistered directory has no uncommitted/untracked/unsaved files.
            let mut clean_git_wt = false;
            if wt.path.join(".git").symlink_metadata().is_ok() {
                if let Ok(st) = git_stdout(&wt.path, &["status", "--porcelain=v1", "-z", "--untracked-files=all"]) {
                    if st.is_empty() {
                        clean_git_wt = true;
                    } else {
                        let dirty: Vec<String> = st.split('\0').filter(|e| e.len() > 3 && e.is_char_boundary(3)).take(5).map(|e| e[3..].to_owned()).collect();
                        report.errors.push(format!("Kept {}: unregistered worktree has uncommitted/untracked files ({})", wt.path.display(), dirty.join(", ")));
                        continue;
                    }
                }
            }
            if !clean_git_wt {
                let (files, more) = sample_regular_files(&wt.path, 5);
                if !files.is_empty() {
                    report.errors.push(format!("Kept {}: unregistered folder has unsaved files ({}{}); move them or remove it manually", wt.path.display(), files.join(", "), if more { ", ..." } else { "" }));
                    continue;
                }
            }
        }
        match fs::remove_dir_all(&wt.path) {
            Ok(()) => {
                if in_git { if let Err(e) = git_stdout(repo_dir, &["worktree", "prune"]) { report.errors.push(format!("git worktree prune failed after removing {}: {e:#}", wt.path.display())); } }
                report.removed_worktrees.push(wt.path.clone());
            }
            Err(e) => report.errors.push(format!("Could not remove {}: {e}", wt.path.display())),
        }
    }

    for br in &plan.orphan_branches {
        if !br.merged_into_head && !confirmation.allow_unmerged_branches { report.skipped_unmerged_branches.push(br.name.clone()); continue; }
        match git_stdout(repo_dir, &["branch", if br.merged_into_head { "-d" } else { "-D" }, "--", &br.name]) {
            Ok(_) => report.deleted_branches.push(br.name.clone()),
            Err(e) => report.errors.push(format!("Could not delete branch {}: {e:#}", br.name)),
        }
    }
    Ok(report)
}

// ---- F70 / F187: Status-line formatter & CLI alias resolver -------------------------------------

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusLineInput {
    pub id: u32, pub title: String, pub state: String, #[serde(default)] pub group: String, pub since: i64,
    #[serde(default)] pub checks: Option<String>, #[serde(default)] pub asks: Option<bool>,
    #[serde(default)] pub quiet_minutes: Option<u64>, #[serde(default)] pub repeating: Option<String>,
    #[serde(default)] pub doing: Option<String>, #[serde(default)] pub last_reply: Option<String>,
    #[serde(default)] pub chips: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveHeartbeat { pub cmd_started_at: Option<i64>, pub last_output_at: Option<i64>, pub subagents_done: u32, pub subagents_total: u32 }

fn clip_inline(text: &str, max_chars: usize) -> String {
    let first = first_line(text).replace('"', "'");
    if first.chars().count() <= max_chars { first } else { format!("{}…", first.chars().take(max_chars.saturating_sub(1)).collect::<String>()) }
}

pub fn format_compact_duration(secs: u64) -> String {
    if secs < 60 { return format!("{secs}s"); }
    let (m, s) = (secs / 60, secs % 60);
    if m < 60 { return if s > 0 { format!("{m}m{s}s") } else { format!("{m}m") }; }
    let (h, rm) = (m / 60, m % 60);
    if rm > 0 { format!("{h}h{rm}m") } else { format!("{h}h") }
}

pub fn format_relative_age(since_secs: i64, now_secs: i64) -> String {
    if since_secs <= 0 || now_secs <= 0 { return "-".to_owned(); }
    match now_secs.saturating_sub(since_secs).max(0) as u64 {
        0..=59 => "now".to_owned(),
        d @ 60..=3_599 => format!("{}m", d / 60),
        d @ 3_600..=86_399 => format!("{}h", d / 3_600),
        d => format!("{}d", d / 86_400),
    }
}

pub fn format_live_heartbeat(hb: &LiveHeartbeat, now_secs: i64) -> String {
    let mut parts = Vec::new();
    if let Some(started) = hb.cmd_started_at {
        parts.push(format!("cmd {}", format_compact_duration(now_secs.saturating_sub(started).max(0) as u64)));
        if let Some(out_at) = hb.last_output_at {
            parts.push(format!("output {} ago", format_compact_duration(now_secs.saturating_sub(out_at).max(0) as u64)));
        }
    }
    if hb.subagents_total > 0 {
        parts.push(format!("{}/{} subagents", hb.subagents_done.min(hb.subagents_total), hb.subagents_total));
    }
    parts.join(" · ")
}

pub fn format_status_line(input: &StatusLineInput, now_secs: i64) -> String {
    let label = if !input.group.is_empty() { &input.group } else if !input.state.is_empty() { &input.state } else { "queued" };
    let checks = input.checks.as_deref().filter(|c| !c.trim().is_empty()).unwrap_or("none");
    let asks = match input.asks { Some(true) => "yes", Some(false) => "no", None => "-" };
    let quiet = input.quiet_minutes.map_or_else(|| "-".to_owned(), |m| format!("{m}m"));

    let mut out = format!("#{:<4} {:<11} {:>5}  checks:{:<7}  asks:{:<3}  quiet:{:<4}",
        input.id, label, format_relative_age(input.since, now_secs), checks, asks, quiet);
    if let Some(r) = input.repeating.as_deref().filter(|s| !s.trim().is_empty()) { out.push_str(&format!("  repeating:\"{}\"", clip_inline(r, 40))); }
    if let Some(d) = input.doing.as_deref().filter(|s| !s.trim().is_empty()) { out.push_str(&format!("  doing:\"{}\"", clip_inline(d, 80))); }
    let chips: Vec<String> = input.chips.iter().map(|c| clip_inline(c, 32)).filter(|c| !c.is_empty()).collect();
    if !chips.is_empty() { out.push_str(&format!("  [{}]", chips.join(", "))); }
    out.push_str(&format!("  \"{}\"", clip_inline(&input.title, 80)));
    if let Some(l) = input.last_reply.as_deref().filter(|s| !s.trim().is_empty()) { out.push_str(&format!("  last:\"{}\"", clip_inline(l, 120))); }
    out
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CliAlias { Focus { id: u32 }, Rename { id: u32, title: String }, StatusLine { id: Option<u32>, json: bool } }

fn parse_task_id(raw: &str) -> Result<u32> {
    let id: u32 = raw.trim().trim_start_matches('#').parse().with_context(|| format!("Invalid task id: {raw:?}"))?;
    ensure!(id > 0, "Task id must be a positive number");
    Ok(id)
}

pub fn resolve_cli_alias(verb: &str, args: &[String]) -> Result<Option<CliAlias>> {
    match verb {
        "focus" => {
            ensure!(args.len() == 1, "Use focus ID");
            Ok(Some(CliAlias::Focus { id: parse_task_id(&args[0])? }))
        }
        "rename" => {
            ensure!(args.len() >= 2, "Use rename ID --title TITLE (or rename ID TITLE)");
            let id = parse_task_id(&args[0])?;
            let title = match args[1].as_str() {
                "--title" => { ensure!(args.len() == 3, "Use rename ID --title TITLE"); args[2].trim().to_owned() }
                "--" => { ensure!(args.len() >= 3, "Use rename ID -- TITLE"); args[2..].join(" ").trim().to_owned() }
                s if s.starts_with('-') => bail!("Unknown option for rename: {s}"),
                _ => args[1..].join(" ").trim().to_owned(),
            };
            ensure!(!title.is_empty(), "Provide a non-empty title for rename");
            Ok(Some(CliAlias::Rename { id, title }))
        }
        "status-line" => {
            let (mut id, mut json) = (None, false);
            for arg in args {
                if arg == "--json" { json = true; }
                else if arg.starts_with('-') { bail!("Unknown option for status-line: {arg}"); }
                else { ensure!(id.is_none(), "Use status-line [ID] [--json]"); id = Some(parse_task_id(arg)?); }
            }
            Ok(Some(CliAlias::StatusLine { id, json }))
        }
        _ => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_of_the_users_own_about_search_is_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        fs::create_dir(root.join(".vscode")).unwrap();
        let (file, own) = (root.join(".vscode/settings.json"), "{ \"search.exclude\": { \"**/.entomatica\": false } }");
        fs::write(&file, own).unwrap();
        assert!(!ensure_search_exclude(&root).unwrap().0);
        assert_eq!(fs::read_to_string(&file).unwrap(), own);
    }
}
