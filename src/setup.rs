//! One-click workspace setup (F126), explicit-confirmation Park & Sweep plans (F225), and
//! ergonomic status-line & CLI alias helpers (F70 / F187).
//!
//! Adapted in design and safety rules from:
//!   - `src/workspace-setup.ts` (F126 workspace file, search.exclude, git init, safe remote handling)
//!   - `src/park-sweep.ts` (F225 safe active-session park & orphan sweep planning)
//!   - `src/status-line.ts` (F70 fixed-order status line & heartbeat formatting)
//! (r-spring/entomatical `development/entomatica` at 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee,
//! GNU GPL version 3 by its LICENSE file).
//! Changed: implemented in standalone Rust for Windows and Linux (`CREATE_NO_WINDOW` on Windows
//! captured children), keeps Entomatica's `.entomatica/` state strictly separate from Entomatical,
//! and enforces enumerate-then-act confirmation tokens before any stop or delete may run.

use anyhow::{bail, ensure, Context, Result};
use rusqlite::Connection;
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

const DEFAULT_BOARD_LIMIT: u32 = 4;
const DEFAULT_DEAD_STALE_SECS: i64 = 7 * 24 * 60 * 60;

// ---- Windows & Linux safe subprocess execution --------------------------------------------------

fn windowless(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// Run `git` inside `dir` without opening a console window on Windows and without inheriting
/// outer-repo `GIT_*` environment variables.
fn git_cmd(dir: &Path) -> Command {
    let mut cmd = Command::new("git");
    windowless(&mut cmd);
    for key in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_OBJECT_DIRECTORY",
        "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    ] {
        cmd.env_remove(key);
    }
    cmd.current_dir(dir);
    cmd
}

fn git_stdout(dir: &Path, args: &[&str]) -> Result<String> {
    let out = git_cmd(dir)
        .args(args)
        .output()
        .with_context(|| format!("running git {}", args.join(" ")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
        bail!(
            "git {} failed: {}",
            args.first().copied().unwrap_or(""),
            if stderr.is_empty() {
                format!("exit {}", out.status)
            } else {
                stderr
            }
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    git_cmd(dir)
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn canonical_key(path: &Path) -> String {
    let resolved = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let raw = resolved.to_string_lossy().replace('\\', "/");
    let stripped = raw.strip_prefix("//?/").unwrap_or(&raw).trim_end_matches('/');
    if cfg!(windows) || cfg!(target_os = "macos") {
        stripped.to_ascii_lowercase()
    } else {
        stripped.to_owned()
    }
}

fn fnv1a_token(items: &[String]) -> String {
    let mut sum: u64 = 0xcbf2_9ce4_8422_2325;
    for item in items {
        for b in item.bytes() {
            sum ^= u64::from(b);
            sum = sum.wrapping_mul(0x0000_0100_0000_01b3);
        }
        sum ^= 0x1e;
        sum = sum.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{sum:016x}")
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

fn dir_size_bytes(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if is_symlink_or_reparse(&meta) {
        return 0;
    }
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0_u64;
    let Ok(entries) = fs::read_dir(path) else {
        return 0;
    };
    for entry in entries.flatten() {
        total = total.saturating_add(dir_size_bytes(&entry.path()));
    }
    total
}

// ---- F126: One-click workspace setup ------------------------------------------------------------

/// Options controlling [`setup_workspace_with_options`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupOptions {
    pub remote_url: Option<String>,
    pub init_board: bool,
    pub board_limit: u32,
    pub create_workspace_file: bool,
    pub ensure_vscode_exclude: bool,
}

impl Default for SetupOptions {
    fn default() -> Self {
        Self {
            remote_url: None,
            init_board: true,
            board_limit: DEFAULT_BOARD_LIMIT,
            create_workspace_file: true,
            ensure_vscode_exclude: true,
        }
    }
}

/// Outcome of configuring the `origin` remote during workspace setup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteOutcome {
    NoneRequested,
    Added(String),
    KeptExisting(String),
    SkippedTrackedByOuterRepo,
}

/// Structured summary of what [`setup_workspace`] checked and created.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupReport {
    pub dir: PathBuf,
    pub workspace_file: Option<PathBuf>,
    pub created_workspace_file: bool,
    pub updated_search_exclude: bool,
    pub git_initialized: bool,
    pub existing_git_repo: bool,
    pub remote: RemoteOutcome,
    pub board_initialized: bool,
    pub existing_board: bool,
    pub notes: Vec<String>,
}

/// Validate and normalize an optional remote URL, rejecting leading dashes (git flag injection)
/// and control characters.
pub fn sanitize_remote_url(raw: &str) -> Result<Option<String>> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    ensure!(
        !trimmed.starts_with('-'),
        "Remote URL must not start with '-'"
    );
    ensure!(
        !trimmed.bytes().any(|b| b < 0x20 || b == 0x7f),
        "Remote URL contains invalid control characters"
    );
    Ok(Some(trimmed.to_owned()))
}

fn ensure_search_exclude(dir: &Path) -> Result<(bool, Option<String>)> {
    let vscode_dir = dir.join(".vscode");
    let settings_file = vscode_dir.join("settings.json");
    let mut data = serde_json::Map::new();
    if settings_file.exists() {
        let raw = fs::read_to_string(&settings_file)
            .with_context(|| format!("reading {}", settings_file.display()))?;
        let cleaned = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        let parsed: serde_json::Value = match serde_json::from_str(cleaned) {
            Ok(v) => v,
            Err(_) => {
                return Ok((
                    false,
                    Some("kept existing .vscode/settings.json unchanged (not strict JSON)".to_owned()),
                ));
            }
        };
        match parsed {
            serde_json::Value::Object(map) => data = map,
            _ => {
                return Ok((
                    false,
                    Some("kept existing .vscode/settings.json unchanged (root is not an object)".to_owned()),
                ));
            }
        }
    }
    let mut exclude = match data.get("search.exclude") {
        None => serde_json::Map::new(),
        Some(serde_json::Value::Object(map)) => map.clone(),
        Some(_) => {
            return Ok((
                false,
                Some("kept existing search.exclude unchanged (not an object)".to_owned()),
            ));
        }
    };
    if exclude.get("**/.entomatica").and_then(|v| v.as_bool()) == Some(true) {
        return Ok((false, None));
    }
    exclude.insert("**/.entomatica".to_owned(), serde_json::Value::Bool(true));
    data.insert(
        "search.exclude".to_owned(),
        serde_json::Value::Object(exclude),
    );
    fs::create_dir_all(&vscode_dir)?;
    let mut text = serde_json::to_string_pretty(&serde_json::Value::Object(data))?;
    text.push('\n');
    fs::write(&settings_file, text)?;
    Ok((true, None))
}

fn find_or_plan_workspace_file(dir: &Path) -> Result<(PathBuf, bool)> {
    let base = dir
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("workspace");
    let own = dir.join(format!("{base}.code-workspace"));
    if own.exists() {
        return Ok((own, true));
    }
    let mut existing = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if entry
            .file_name()
            .to_str()
            .is_some_and(|n| n.ends_with(".code-workspace"))
        {
            existing.push(entry.path());
        }
    }
    if existing.len() == 1 {
        return Ok((existing.remove(0), true));
    }
    Ok((own, false))
}

fn cleanup_temp_db(tmp_path: &Path) {
    let _ = fs::remove_file(tmp_path);
    let mut wal = tmp_path.as_os_str().to_owned();
    wal.push("-wal");
    let _ = fs::remove_file(PathBuf::from(wal));
    let mut shm = tmp_path.as_os_str().to_owned();
    shm.push("-shm");
    let _ = fs::remove_file(PathBuf::from(shm));
}

fn init_board_dir(dir: &Path, limit: u32) -> Result<bool> {
    let state = dir.join(".entomatica");
    let db_path = state.join("board.sqlite3");
    if db_path.exists() {
        return Ok(false);
    }
    fs::create_dir_all(&state)
        .with_context(|| format!("creating {}", state.display()))?;
    let ignore = state.join(".gitignore");
    if !ignore.exists() {
        let mut f = File::create(&ignore)?;
        f.write_all(b"*\n")?;
    }
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp_path = state.join(format!(
        "board.sqlite3.tmp-{}-{nanos}",
        std::process::id()
    ));
    let init_res = (|| -> Result<()> {
        let conn = Connection::open(&tmp_path)
            .with_context(|| format!("opening {}", tmp_path.display()))?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        conn.execute_batch("PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL;")
            .context("configuring Entomatica board pragmas")?;
        conn.execute_batch(&format!(
            "BEGIN IMMEDIATE;
             PRAGMA application_id = {};
             {}
             PRAGMA user_version = {};
             INSERT INTO settings(id, capacity) VALUES (1, {});
             COMMIT;
             PRAGMA wal_checkpoint(TRUNCATE);",
            crate::board::APP_ID,
            crate::board::BOARD_SCHEMA,
            crate::board::FORMAT,
            limit.max(1)
        ))
        .context("initializing Entomatica board schema")?;
        drop(conn);
        Ok(())
    })();
    if let Err(err) = init_res {
        cleanup_temp_db(&tmp_path);
        return Err(err);
    }
    if db_path.exists() {
        cleanup_temp_db(&tmp_path);
        return Ok(false);
    }
    if let Err(err) = fs::rename(&tmp_path, &db_path) {
        cleanup_temp_db(&tmp_path);
        if db_path.exists() {
            return Ok(false);
        }
        return Err(err).with_context(|| {
            format!(
                "renaming {} to {}",
                tmp_path.display(),
                db_path.display()
            )
        });
    }
    Ok(true)
}

/// F126: One-click workspace setup. Safely initializes Git (`main`), optionally configures an
/// `origin` remote without ever overwriting an existing remote or history, creates a
/// `.code-workspace` file and `.vscode/settings.json` search exclude if missing, and optionally
/// initializes `.entomatica/board.sqlite3`.
pub fn setup_workspace(
    dir: &Path,
    remote_url: Option<&str>,
    init_board: bool,
) -> Result<SetupReport> {
    let opts = SetupOptions {
        remote_url: match remote_url {
            Some(r) => sanitize_remote_url(r)?,
            None => None,
        },
        init_board,
        ..SetupOptions::default()
    };
    setup_workspace_with_options(dir, &opts)
}

/// Extended entry point for F126 workspace setup.
pub fn setup_workspace_with_options(dir: &Path, opts: &SetupOptions) -> Result<SetupReport> {
    ensure!(
        dir.exists() && dir.is_dir(),
        "{} does not exist or is not a directory",
        dir.display()
    );
    let clean_remote = match opts.remote_url.as_deref() {
        Some(raw) => sanitize_remote_url(raw)?,
        None => None,
    };

    let mut notes = Vec::new();
    let mut workspace_file = None;
    let mut created_workspace_file = false;
    if opts.create_workspace_file {
        let (ws_path, exists) = find_or_plan_workspace_file(dir)?;
        if !exists {
            let body = "{\n\t\"folders\": [\n\t\t{\n\t\t\t\"path\": \".\"\n\t\t}\n\t],\n\t\"settings\": {}\n}\n";
            fs::write(&ws_path, body)?;
            created_workspace_file = true;
            if let Some(name) = ws_path.file_name().and_then(|n| n.to_str()) {
                notes.push(format!("created {name}"));
            }
        }
        workspace_file = Some(ws_path);
    }

    let mut updated_search_exclude = false;
    if opts.ensure_vscode_exclude {
        let (changed, note) = ensure_search_exclude(dir)?;
        updated_search_exclude = changed;
        if changed {
            notes.push("excluded **/.entomatica from VS Code search".to_owned());
        }
        if let Some(n) = note {
            notes.push(n);
        }
    }

    // Check existing Git status carefully: never overwrite history or remotes.
    let mut git_initialized = false;
    let mut existing_git_repo = false;
    let mut tracked_by_outer = false;

    let top = git_stdout(dir, &["rev-parse", "--show-toplevel"])
        .ok()
        .map(PathBuf::from);
    if let Some(top_dir) = top {
        if canonical_key(&top_dir) == canonical_key(dir) {
            existing_git_repo = true;
            notes.push("kept existing git repository and history".to_owned());
        } else {
            // Subfolder of an outer repository (F126 rule, 10 Dec 2026):
            // if outer tracks none of its files, set up as its own repository.
            let tracked = git_stdout(dir, &["ls-files", "--", "."]).unwrap_or_default();
            if tracked.trim().is_empty() {
                git_stdout(dir, &["init", "-b", "main"])?;
                git_initialized = true;
                notes.push(format!(
                    "initialized standalone git repository (outer {} tracks none of its files)",
                    top_dir
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("repo")
                ));
            } else {
                existing_git_repo = true;
                tracked_by_outer = true;
                notes.push(format!(
                    "folder is already tracked by outer git repository {}; skipped git init and remote changes",
                    top_dir.display()
                ));
            }
        }
    } else {
        git_stdout(dir, &["init", "-b", "main"])?;
        git_initialized = true;
        notes.push("initialized local git repository on branch main".to_owned());
    }

    // Configure optional remote safely — NEVER overwrite an existing origin remote or auto-push.
    let remote = if tracked_by_outer {
        RemoteOutcome::SkippedTrackedByOuterRepo
    } else if let Some(url) = clean_remote {
        let remotes = git_stdout(dir, &["remote"]).unwrap_or_default();
        if remotes.lines().any(|r| r.trim() == "origin") {
            let current = git_stdout(dir, &["remote", "get-url", "origin"]).unwrap_or_default();
            notes.push(format!(
                "kept existing origin remote ({}); never overwritten",
                current
            ));
            RemoteOutcome::KeptExisting(current)
        } else {
            git_stdout(dir, &["remote", "add", "--", "origin", &url])?;
            notes.push(format!("added remote origin ({url}); nothing was pushed"));
            RemoteOutcome::Added(url)
        }
    } else {
        RemoteOutcome::NoneRequested
    };

    let mut board_initialized = false;
    let mut existing_board = false;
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
        dir: dir.to_path_buf(),
        workspace_file,
        created_workspace_file,
        updated_search_exclude,
        git_initialized,
        existing_git_repo,
        remote,
        board_initialized,
        existing_board,
        notes,
    })
}

// ---- F225: Explicit-confirmation Park & Sweep plans ---------------------------------------------

/// Lightweight view of a board task used by [`park_plan`] and [`sweep_plan`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskEntry {
    pub id: u32,
    pub title: String,
    pub state: String,
    #[serde(default)]
    pub group: String,
    #[serde(default)]
    pub place: String,
    #[serde(default)]
    pub isolated: bool,
    #[serde(default)]
    pub pid: Option<u32>,
    #[serde(default)]
    pub held: bool,
    #[serde(default)]
    pub session: String,
    #[serde(default)]
    pub worktree: Option<PathBuf>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub adopted: bool,
    #[serde(default)]
    pub completing: bool,
    #[serde(default)]
    pub cancelled: bool,
}

/// Options for [`park_plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParkOptions {
    /// Also include tasks currently waiting in `needs-input` (default `true`).
    pub include_waiting: bool,
}

impl Default for ParkOptions {
    fn default() -> Self {
        Self {
            include_waiting: true,
        }
    }
}

/// One active task proposed to be parked (stopped) upon user confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParkCandidate {
    pub id: u32,
    pub title: String,
    pub state: String,
    pub place: String,
    pub pid: Option<u32>,
    pub reason: String,
}

/// One active task deliberately skipped by [`park_plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParkSkipped {
    pub id: u32,
    pub title: String,
    pub reason: String,
}

/// Enumerated read-only plan of active sessions to park. Executing it requires explicit
/// confirmation matching `confirmation_token`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParkPlan {
    pub to_park: Vec<ParkCandidate>,
    pub skipped: Vec<ParkSkipped>,
    pub confirmation_token: String,
}

impl ParkPlan {
    pub fn is_empty(&self) -> bool {
        self.to_park.is_empty()
    }

    pub fn summary_text(&self) -> String {
        if self.to_park.is_empty() && self.skipped.is_empty() {
            return "No active sessions to park.".to_owned();
        }
        let mut out = Vec::new();
        out.push(format!(
            "Park plan ({} session{} to stop, {} skipped). Nothing has been stopped yet.",
            self.to_park.len(),
            if self.to_park.len() == 1 { "" } else { "s" },
            self.skipped.len()
        ));
        for c in &self.to_park {
            let pid = c
                .pid
                .map(|p| format!(" pid:{p}"))
                .unwrap_or_default();
            out.push(format!(
                "  stop #{} \"{}\" [{} · {}{}] ({})",
                c.id, c.title, c.state, c.place, pid, c.reason
            ));
        }
        for s in &self.skipped {
            out.push(format!("  skip #{} \"{}\" ({})", s.id, s.title, s.reason));
        }
        if !self.to_park.is_empty() {
            out.push(format!(
                "Re-run with --confirm {} to stop these sessions.",
                self.confirmation_token
            ));
        }
        out.join("\n")
    }
}

/// Explicit confirmation object required before executing a [`ParkPlan`] or [`SweepPlan`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfirmAction {
    pub confirmed: bool,
    pub token: String,
    /// For [`execute_sweep_plan`]: allow deleting unmerged orphan branches (`git branch -D`).
    /// Defaults to `false` (only merged branches are deleted with `git branch -d`).
    pub allow_unmerged_branches: bool,
}

impl ConfirmAction {
    pub fn yes(token: impl Into<String>) -> Self {
        Self {
            confirmed: true,
            token: token.into(),
            allow_unmerged_branches: false,
        }
    }
}

/// Result of executing a confirmed [`ParkPlan`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParkExecutionReport {
    pub parked_ids: Vec<u32>,
    pub errors: Vec<(u32, String)>,
}

impl ParkExecutionReport {
    pub fn summary_text(&self) -> String {
        let mut out: Vec<String> = self.parked_ids.iter().map(|id| format!("Asked #{id} to stop")).collect();
        out.extend(self.errors.iter().map(|(id, error)| format!("Could not stop #{id}: {error}")));
        if out.is_empty() {
            out.push("No active sessions to park.".to_owned());
        }
        out.join("\n")
    }
}

/// F225: Read-only enumeration of running/waiting sessions that would be parked. NEVER stops any
/// session on its own.
pub fn park_plan(tasks: &[TaskEntry], opts: &ParkOptions) -> ParkPlan {
    let mut to_park = Vec::new();
    let mut skipped = Vec::new();
    let mut token_entries: Vec<(u32, String)> = Vec::new();

    for t in tasks {
        if t.state == "done" {
            continue;
        }
        let is_running = t.state == "running" || t.state == "starting";
        let is_waiting = opts.include_waiting && (t.group == "needs-input" || t.state == "interrupted");
        if !is_running && !is_waiting {
            continue;
        }
        if t.completing {
            skipped.push(ParkSkipped {
                id: t.id,
                title: t.title.clone(),
                reason: "finish in progress".to_owned(),
            });
            continue;
        }
        if t.adopted {
            skipped.push(ParkSkipped {
                id: t.id,
                title: t.title.clone(),
                reason: "adopted external session".to_owned(),
            });
            continue;
        }
        let reason = if is_running {
            "active running session"
        } else if t.state == "interrupted" {
            "interrupted session"
        } else {
            "waiting for input"
        };
        let place = if t.place.is_empty() {
            "terminal".to_owned()
        } else {
            t.place.clone()
        };
        token_entries.push((
            t.id,
            format!(
                "park:{}:{}:{}:{}:{}",
                t.id,
                t.state,
                t.pid.unwrap_or(0),
                place,
                t.session
            ),
        ));
        to_park.push(ParkCandidate {
            id: t.id,
            title: t.title.clone(),
            state: t.state.clone(),
            place,
            pid: t.pid,
            reason: reason.to_owned(),
        });
    }

    to_park.sort_by_key(|c| c.id);
    skipped.sort_by_key(|s| s.id);
    token_entries.sort_by_key(|(id, _)| *id);
    let keys: Vec<String> = token_entries.into_iter().map(|(_, k)| k).collect();
    let confirmation_token = fnv1a_token(&keys);

    ParkPlan {
        to_park,
        skipped,
        confirmation_token,
    }
}

/// Execute a previously enumerated [`ParkPlan`] ONLY when explicit user confirmation matches the
/// plan's exact `confirmation_token`.
pub fn execute_park_plan<F>(
    plan: &ParkPlan,
    confirmation: &ConfirmAction,
    mut stop_fn: F,
) -> Result<ParkExecutionReport>
where
    F: FnMut(&ParkCandidate) -> Result<()>,
{
    ensure!(
        confirmation.confirmed,
        "Refused to park sessions without explicit user confirmation (pass --confirm {})",
        plan.confirmation_token
    );
    ensure!(
        confirmation.token == plan.confirmation_token,
        "Confirmation token mismatch: re-enumerate the park plan before confirming"
    );
    let mut report = ParkExecutionReport::default();
    for candidate in &plan.to_park {
        match stop_fn(candidate) {
            Ok(()) => report.parked_ids.push(candidate.id),
            Err(err) => report.errors.push((candidate.id, format!("{err:#}"))),
        }
    }
    Ok(report)
}

/// Options for [`sweep_plan`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepOptions {
    pub now_secs: i64,
    pub stale_secs: i64,
}

impl Default for SweepOptions {
    fn default() -> Self {
        Self {
            now_secs: 0,
            stale_secs: DEFAULT_DEAD_STALE_SECS,
        }
    }
}

/// One unowned worktree directory under `<repo>/.entomatica/worktrees/` enumerated for confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrphanWorktree {
    pub name: String,
    pub path: PathBuf,
    pub bytes: u64,
    pub reason: String,
}

/// One unowned task branch (`entomatica/*` or `task/*`) enumerated for confirmation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OrphanBranch {
    pub name: String,
    pub merged_into_head: bool,
    pub reason: String,
}

/// One dead or stale non-active task record flagged for user review (never auto-deleted).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeadTaskCandidate {
    pub id: u32,
    pub title: String,
    pub state: String,
    pub reason: String,
    pub detail: String,
}

/// Enumerated read-only plan of orphan worktrees, orphan task branches, and dead/stale tasks.
/// Executing cleanup requires explicit confirmation matching `confirmation_token`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepPlan {
    pub orphan_worktrees: Vec<OrphanWorktree>,
    pub orphan_branches: Vec<OrphanBranch>,
    pub dead_tasks: Vec<DeadTaskCandidate>,
    pub total_worktree_bytes: u64,
    pub confirmation_token: String,
}

impl SweepPlan {
    pub fn has_deletable_targets(&self) -> bool {
        !self.orphan_worktrees.is_empty() || !self.orphan_branches.is_empty()
    }

    pub fn summary_text(&self) -> String {
        if !self.has_deletable_targets() && self.dead_tasks.is_empty() {
            return "No orphan worktrees, orphan branches, or stale tasks found.".to_owned();
        }
        let mut out = Vec::new();
        out.push(format!(
            "Sweep plan ({} orphan worktree{}, {} bytes; {} orphan branch{}; {} stale/dead task{}). Nothing has been deleted yet.",
            self.orphan_worktrees.len(),
            if self.orphan_worktrees.len() == 1 { "" } else { "s" },
            self.total_worktree_bytes,
            self.orphan_branches.len(),
            if self.orphan_branches.len() == 1 { "" } else { "es" },
            self.dead_tasks.len(),
            if self.dead_tasks.len() == 1 { "" } else { "s" },
        ));
        for wt in &self.orphan_worktrees {
            out.push(format!(
                "  remove dir  {} ({} bytes) — {}",
                wt.path.display(),
                wt.bytes,
                wt.reason
            ));
        }
        for br in &self.orphan_branches {
            let status = if br.merged_into_head {
                "merged"
            } else {
                "UNMERGED (requires --allow-unmerged)"
            };
            out.push(format!("  delete branch {} [{}] — {}", br.name, status, br.reason));
        }
        for dead in &self.dead_tasks {
            out.push(format!(
                "  review task #{} \"{}\" [{}]: {}",
                dead.id, dead.title, dead.reason, dead.detail
            ));
        }
        if self.has_deletable_targets() {
            out.push(format!(
                "Re-run with --confirm {} to remove the listed orphan worktrees and merged branches.",
                self.confirmation_token
            ));
        }
        out.join("\n")
    }
}

/// Result of executing a confirmed [`SweepPlan`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepExecutionReport {
    pub removed_worktrees: Vec<PathBuf>,
    pub deleted_branches: Vec<String>,
    pub skipped_unmerged_branches: Vec<String>,
    pub errors: Vec<String>,
}

impl SweepExecutionReport {
    pub fn summary_text(&self) -> String {
        let mut out: Vec<String> = Vec::new();
        out.extend(self.removed_worktrees.iter().map(|path| format!("Removed {}", path.display())));
        out.extend(self.deleted_branches.iter().map(|name| format!("Deleted branch {name}")));
        out.extend(self.skipped_unmerged_branches.iter().map(|name| {
            format!("Kept branch {name}: it has work that is not merged (--allow-unmerged deletes it)")
        }));
        out.extend(self.errors.iter().cloned());
        if out.is_empty() {
            out.push("Nothing to remove.".to_owned());
        }
        out.join("\n")
    }
}

/// F225: Read-only enumeration of orphan `.entomatica/worktrees/*` folders, orphan `entomatica/*` or
/// `task/*` git branches, and stale/dead non-active task records. NEVER removes any files or
/// branches on its own.
pub fn sweep_plan(
    repo_dir: &Path,
    tasks: &[TaskEntry],
    opts: &SweepOptions,
) -> Result<SweepPlan> {
    let mut orphan_worktrees = Vec::new();
    let mut orphan_branches = Vec::new();
    let mut dead_tasks = Vec::new();

    // Known worktree paths and branch names owned by tasks (including `done` tasks so their
    // leftover worktrees/branches are never treated as unowned orphans).
    let mut known_wt_keys: HashSet<String> = HashSet::new();
    let mut known_branches: HashSet<String> = HashSet::new();
    for t in tasks {
        if let Some(wt) = &t.worktree {
            let full = if wt.is_absolute() {
                wt.clone()
            } else {
                repo_dir.join(wt)
            };
            known_wt_keys.insert(canonical_key(&full));
        }
        if t.isolated {
            // Also recognize standard Entomatica worktree & branch naming by task ID.
            known_wt_keys.insert(canonical_key(
                &repo_dir.join(".entomatica").join("worktrees").join(t.id.to_string()),
            ));
            known_wt_keys.insert(canonical_key(
                &repo_dir
                    .join(".entomatica")
                    .join("worktrees")
                    .join(format!("task-{}", t.id)),
            ));
            known_branches.insert(format!("entomatica/{}", t.id));
            known_branches.insert(format!("task/{}", t.id));
        }
        if let Some(br) = &t.branch {
            if !br.trim().is_empty() {
                known_branches.insert(br.trim().to_owned());
            }
        }
    }

    // 1. Scan <repo>/.entomatica/worktrees/* (never touches Entomatical's .entomatical/, never follows symlinks).
    let wt_root = repo_dir.join(".entomatica").join("worktrees");
    if let Ok(root_meta) = fs::symlink_metadata(&wt_root) {
        if !is_symlink_or_reparse(&root_meta) && root_meta.is_dir() {
            let mut entries: Vec<_> = fs::read_dir(&wt_root)?
                .flatten()
                .collect();
            entries.sort_by_key(|e| e.file_name());
            for entry in entries {
                let path = entry.path();
                let Ok(meta) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if is_symlink_or_reparse(&meta) || !meta.is_dir() {
                    continue;
                }
                let name = entry.file_name().to_string_lossy().to_string();
                if name == "_spare" {
                    continue;
                }
                if !known_wt_keys.contains(&canonical_key(&path)) {
                    let bytes = dir_size_bytes(&path);
                    orphan_worktrees.push(OrphanWorktree {
                        name,
                        path,
                        bytes,
                        reason: "worktree directory has no active task on the board".to_owned(),
                    });
                }
            }
        }
    }

    // 2. Scan local task branches (`entomatica/*` or `task/*`) if `repo_dir` is a git repository.
    if git_ok(repo_dir, &["rev-parse", "--git-dir"]) {
        let current_branch = git_stdout(repo_dir, &["symbolic-ref", "--short", "HEAD"]).ok();
        let has_head = git_ok(repo_dir, &["rev-parse", "--verify", "HEAD"]);
        if let Ok(branches_out) = git_stdout(repo_dir, &["branch", "--format=%(refname:short)"]) {
            for line in branches_out.lines() {
                let name = line.trim();
                if name.is_empty() {
                    continue;
                }
                if !(name.starts_with("entomatica/") || name.starts_with("task/")) {
                    continue;
                }
                if current_branch.as_deref() == Some(name) {
                    continue;
                }
                if known_branches.contains(name) {
                    continue;
                }
                let merged_into_head = has_head
                    && git_ok(repo_dir, &["merge-base", "--is-ancestor", name, "HEAD"]);
                orphan_branches.push(OrphanBranch {
                    name: name.to_owned(),
                    merged_into_head,
                    reason: "branch has no active task on the board".to_owned(),
                });
            }
        }
    }

    // 3. Identify dead / stale non-active task records (read-only flags, matching park-sweep.ts).
    for t in tasks {
        if t.state == "done" || t.state == "running" || t.state == "starting" || t.completing {
            continue;
        }
        if t.cancelled {
            dead_tasks.push(DeadTaskCandidate {
                id: t.id,
                title: t.title.clone(),
                state: t.state.clone(),
                reason: "cancelled".to_owned(),
                detail: "Cancelled task remaining on board".to_owned(),
            });
            continue;
        }
        if t.state == "interrupted" {
            dead_tasks.push(DeadTaskCandidate {
                id: t.id,
                title: t.title.clone(),
                state: t.state.clone(),
                reason: "interrupted".to_owned(),
                detail: "Session lost its owner; inspect then run entomatica resolve".to_owned(),
            });
            continue;
        }
        if t.isolated && !t.adopted {
            if let Some(wt) = &t.worktree {
                let full = if wt.is_absolute() {
                    wt.clone()
                } else {
                    repo_dir.join(wt)
                };
                if !full.exists() {
                    dead_tasks.push(DeadTaskCandidate {
                        id: t.id,
                        title: t.title.clone(),
                        state: t.state.clone(),
                        reason: "missing-worktree".to_owned(),
                        detail: format!("Worktree directory is missing on disk ({})", wt.display()),
                    });
                    continue;
                }
            }
        }
        if (t.state == "review" || t.group == "needs-input")
            && t.session.is_empty()
            && !t.isolated
            && opts.now_secs > 0
            && t.updated_at > 0
            && opts.now_secs.saturating_sub(t.updated_at) >= opts.stale_secs
        {
            dead_tasks.push(DeadTaskCandidate {
                id: t.id,
                title: t.title.clone(),
                state: t.state.clone(),
                reason: "abandoned-stale".to_owned(),
                detail: "Inactive record with no session or worktree".to_owned(),
            });
        }
    }

    let total_worktree_bytes = orphan_worktrees
        .iter()
        .fold(0_u64, |acc, w| acc.saturating_add(w.bytes));

    let mut token_parts = Vec::new();
    for wt in &orphan_worktrees {
        token_parts.push(format!("wt:{}:{}", canonical_key(&wt.path), wt.bytes));
    }
    for br in &orphan_branches {
        token_parts.push(format!("br:{}:{}", br.name, br.merged_into_head));
    }
    let confirmation_token = fnv1a_token(&token_parts);

    Ok(SweepPlan {
        orphan_worktrees,
        orphan_branches,
        dead_tasks,
        total_worktree_bytes,
        confirmation_token,
    })
}

/// Execute a previously enumerated [`SweepPlan`] ONLY when explicit user confirmation matches the
/// plan's exact `confirmation_token`. Strictly confines filesystem removal to
/// `<repo_dir>/.entomatica/worktrees/` and skips unmerged branches unless `allow_unmerged_branches` is
/// explicitly set.
pub fn execute_sweep_plan(
    repo_dir: &Path,
    plan: &SweepPlan,
    confirmation: &ConfirmAction,
) -> Result<SweepExecutionReport> {
    ensure!(
        confirmation.confirmed,
        "Refused to sweep orphan worktrees or branches without explicit user confirmation (pass --confirm {})",
        plan.confirmation_token
    );
    ensure!(
        confirmation.token == plan.confirmation_token,
        "Confirmation token mismatch: re-enumerate the sweep plan before confirming"
    );

    let mut report = SweepExecutionReport::default();
    let wt_root = repo_dir.join(".entomatica").join("worktrees");
    let wt_root_meta = fs::symlink_metadata(&wt_root).ok();
    let wt_root_safe = wt_root_meta
        .as_ref()
        .is_some_and(|m| !is_symlink_or_reparse(m) && m.is_dir());
    let wt_root_key = canonical_key(&wt_root);
    let in_git_repo = git_ok(repo_dir, &["rev-parse", "--git-dir"]);
    let registered_worktrees: Result<HashSet<String>, String> = if in_git_repo {
        match git_stdout(repo_dir, &["worktree", "list", "--porcelain"]) {
            Ok(out) => Ok(out
                .lines()
                .filter_map(|l| l.strip_prefix("worktree "))
                .map(|p| canonical_key(Path::new(p.trim())))
                .collect()),
            Err(err) => Err(format!("Could not list git worktrees: {err:#}")),
        }
    } else {
        Ok(HashSet::new())
    };

    for wt in &plan.orphan_worktrees {
        let meta = match fs::symlink_metadata(&wt.path) {
            Ok(m) => m,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                report.errors.push(format!(
                    "Could not inspect {}: {err}",
                    wt.path.display()
                ));
                continue;
            }
        };
        if !wt_root_safe {
            report.errors.push(format!(
                "Refused to remove {}: {} is missing or a symlink",
                wt.path.display(),
                wt_root.display()
            ));
            continue;
        }
        if is_symlink_or_reparse(&meta) {
            report.errors.push(format!(
                "Refused to remove {}: path is a symlink or reparse point",
                wt.path.display()
            ));
            continue;
        }
        let target_key = canonical_key(&wt.path);
        let inside_wt_root = target_key.starts_with(&format!("{wt_root_key}/"))
            && target_key.len() > wt_root_key.len() + 1;
        if !inside_wt_root {
            report.errors.push(format!(
                "Refused to remove {}: outside {}",
                wt.path.display(),
                wt_root.display()
            ));
            continue;
        }
        let registered = match &registered_worktrees {
            Ok(set) => set,
            Err(err) => {
                report.errors.push(format!(
                    "Refused to remove {}: {err}",
                    wt.path.display()
                ));
                continue;
            }
        };
        if registered.contains(&target_key) {
            // Registered git worktree: git removes it, without `--force`, so one with work that is
            // not committed is kept. Never fall back to fs::remove_dir_all if git refuses.
            match git_stdout(
                repo_dir,
                &[
                    "worktree",
                    "remove",
                    "--",
                    &wt.path.to_string_lossy(),
                ],
            ) {
                Ok(_) if !wt.path.exists() => {
                    report.removed_worktrees.push(wt.path.clone());
                }
                Ok(_) => {
                    report.errors.push(format!(
                        "git worktree remove finished but {} still exists",
                        wt.path.display()
                    ));
                }
                Err(err) => {
                    report.errors.push(format!(
                        "Kept {}, which git would not remove: {err:#}",
                        wt.path.display()
                    ));
                }
            }
            continue;
        }
        match fs::remove_dir_all(&wt.path) {
            Ok(()) => {
                if in_git_repo {
                    if let Err(err) = git_stdout(repo_dir, &["worktree", "prune"]) {
                        report.errors.push(format!(
                            "git worktree prune failed after removing {}: {err:#}",
                            wt.path.display()
                        ));
                    }
                }
                report.removed_worktrees.push(wt.path.clone());
            }
            Err(err) => report.errors.push(format!(
                "Could not remove {}: {err}",
                wt.path.display()
            )),
        }
    }

    for br in &plan.orphan_branches {
        if !br.merged_into_head && !confirmation.allow_unmerged_branches {
            report.skipped_unmerged_branches.push(br.name.clone());
            continue;
        }
        let flag = if br.merged_into_head { "-d" } else { "-D" };
        match git_stdout(repo_dir, &["branch", flag, "--", &br.name]) {
            Ok(_) => report.deleted_branches.push(br.name.clone()),
            Err(err) => report
                .errors
                .push(format!("Could not delete branch {}: {err:#}", br.name)),
        }
    }

    Ok(report)
}

// ---- F70 / F187: Ergonomic status-line formatter & CLI alias resolver ---------------------------

/// Input fields for [`format_status_line`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusLineInput {
    pub id: u32,
    pub title: String,
    pub state: String,
    #[serde(default)]
    pub group: String,
    pub since: i64,
    #[serde(default)]
    pub checks: Option<String>,
    #[serde(default)]
    pub asks: Option<bool>,
    #[serde(default)]
    pub quiet_minutes: Option<u64>,
    #[serde(default)]
    pub repeating: Option<String>,
    #[serde(default)]
    pub doing: Option<String>,
    #[serde(default)]
    pub last_reply: Option<String>,
    #[serde(default)]
    pub chips: Vec<String>,
}

/// Live heartbeat timing data for [`format_live_heartbeat`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LiveHeartbeat {
    pub cmd_started_at: Option<i64>,
    pub last_output_at: Option<i64>,
    pub subagents_done: u32,
    pub subagents_total: u32,
}

fn clip_inline(text: &str, max_chars: usize) -> String {
    let first = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
        .replace('"', "'");
    if first.chars().count() <= max_chars {
        first
    } else {
        let mut out: String = first.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

/// Compact duration (`42s`, `4m12s`, `1h5m`) matching `src/status-line.ts`.
pub fn format_compact_duration(secs: u64) -> String {
    if secs < 60 {
        return format!("{secs}s");
    }
    let total_min = secs / 60;
    let rem_sec = secs % 60;
    if total_min < 60 {
        return if rem_sec > 0 {
            format!("{total_min}m{rem_sec}s")
        } else {
            format!("{total_min}m")
        };
    }
    let hr = total_min / 60;
    let rem_min = total_min % 60;
    if rem_min > 0 {
        format!("{hr}h{rem_min}m")
    } else {
        format!("{hr}h")
    }
}

/// Compact relative age (`now`, `5m`, `2h`, `3d`) for fixed-column status lines.
pub fn format_relative_age(since_secs: i64, now_secs: i64) -> String {
    if since_secs <= 0 || now_secs <= 0 {
        return "-".to_owned();
    }
    let diff = now_secs.saturating_sub(since_secs).max(0) as u64;
    if diff < 60 {
        "now".to_owned()
    } else if diff < 3600 {
        format!("{}m", diff / 60)
    } else if diff < 86_400 {
        format!("{}h", diff / 3600)
    } else {
        format!("{}d", diff / 86_400)
    }
}

/// Compact live heartbeat line (`cmd 4m12s · output 3s ago · 12/30 subagents`).
pub fn format_live_heartbeat(hb: &LiveHeartbeat, now_secs: i64) -> String {
    let mut parts = Vec::new();
    if let Some(started) = hb.cmd_started_at {
        let elapsed = now_secs.saturating_sub(started).max(0) as u64;
        parts.push(format!("cmd {}", format_compact_duration(elapsed)));
        if let Some(output_at) = hb.last_output_at {
            let ago = now_secs.saturating_sub(output_at).max(0) as u64;
            parts.push(format!("output {} ago", format_compact_duration(ago)));
        }
    }
    if hb.subagents_total > 0 {
        let done = hb.subagents_done.min(hb.subagents_total);
        parts.push(format!("{done}/{} subagents", hb.subagents_total));
    }
    parts.join(" · ")
}

/// F70: Fixed-order, scannable single-line status formatter for a task.
pub fn format_status_line(input: &StatusLineInput, now_secs: i64) -> String {
    let label = if !input.group.is_empty() {
        input.group.as_str()
    } else if !input.state.is_empty() {
        input.state.as_str()
    } else {
        "queued"
    };
    let age = format_relative_age(input.since, now_secs);
    let checks = input
        .checks
        .as_deref()
        .filter(|c| !c.trim().is_empty())
        .unwrap_or("none");
    let asks = match input.asks {
        Some(true) => "yes",
        Some(false) => "no",
        None => "-",
    };
    let quiet = match input.quiet_minutes {
        Some(m) => format!("{m}m"),
        None => "-".to_owned(),
    };

    let mut out = format!(
        "#{:<4} {:<11} {:>5}  checks:{:<7}  asks:{:<3}  quiet:{:<4}",
        input.id, label, age, checks, asks, quiet
    );

    if let Some(rep) = input.repeating.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("  repeating:\"{}\"", clip_inline(rep, 40)));
    }
    if let Some(doing) = input.doing.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("  doing:\"{}\"", clip_inline(doing, 80)));
    }
    if !input.chips.is_empty() {
        let joined: Vec<String> = input
            .chips
            .iter()
            .map(|c| clip_inline(c, 32))
            .filter(|c| !c.is_empty())
            .collect();
        if !joined.is_empty() {
            out.push_str(&format!("  [{}]", joined.join(", ")));
        }
    }
    out.push_str(&format!("  \"{}\"", clip_inline(&input.title, 80)));
    if let Some(last) = input.last_reply.as_deref().filter(|s| !s.trim().is_empty()) {
        out.push_str(&format!("  last:\"{}\"", clip_inline(last, 120)));
    }
    out
}

/// F187 ergonomic CLI aliases that mirror the board's visible verbs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum CliAlias {
    /// `focus ID` -> attach to a held session or show/focus the task.
    Focus { id: u32 },
    /// `rename ID [--title] TITLE` -> delegates to `edit ID --title TITLE`.
    Rename { id: u32, title: String },
    /// `status-line [ID] [--json]` -> prints fixed-order status lines for one or all tasks.
    StatusLine { id: Option<u32>, json: bool },
}

fn parse_task_id(raw: &str) -> Result<u32> {
    let cleaned = raw.trim().trim_start_matches('#');
    let id: u32 = cleaned
        .parse()
        .with_context(|| format!("Invalid task id: {raw:?}"))?;
    ensure!(id > 0, "Task id must be a positive number");
    Ok(id)
}

/// Parse ergonomic F187 CLI verbs (`focus`, `rename`, `status-line`) into typed [`CliAlias`]
/// intents. Returns `Ok(None)` for verbs this helper does not own.
pub fn resolve_cli_alias(verb: &str, args: &[String]) -> Result<Option<CliAlias>> {
    match verb {
        "focus" => {
            ensure!(args.len() == 1, "Use focus ID");
            Ok(Some(CliAlias::Focus {
                id: parse_task_id(&args[0])?,
            }))
        }
        "rename" => {
            ensure!(
                args.len() >= 2,
                "Use rename ID --title TITLE (or rename ID TITLE)"
            );
            let id = parse_task_id(&args[0])?;
            let title = if args[1] == "--title" {
                ensure!(args.len() == 3, "Use rename ID --title TITLE");
                args[2].trim().to_owned()
            } else if args[1] == "--" {
                ensure!(args.len() >= 3, "Use rename ID -- TITLE");
                args[2..].join(" ").trim().to_owned()
            } else if args[1].starts_with('-') {
                bail!("Unknown option for rename: {}", args[1]);
            } else {
                args[1..].join(" ").trim().to_owned()
            };
            ensure!(!title.is_empty(), "Provide a non-empty title for rename");
            Ok(Some(CliAlias::Rename { id, title }))
        }
        "status-line" => {
            let mut id = None;
            let mut json = false;
            for arg in args {
                if arg == "--json" {
                    json = true;
                } else if arg.starts_with('-') {
                    bail!("Unknown option for status-line: {arg}");
                } else {
                    ensure!(id.is_none(), "Use status-line [ID] [--json]");
                    id = Some(parse_task_id(arg)?);
                }
            }
            Ok(Some(CliAlias::StatusLine { id, json }))
        }
        _ => Ok(None),
    }
}
