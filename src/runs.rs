//! Governed orchestrator runs (F73, F74, F75, F76, F111, F112, F114), kept in their own SQLite file
//! `<state_dir>/runs.sqlite3` so the live `board.sqlite3` schema is never touched.
//!
//! - Plan approval (F76) is Robert's alone (`caller == None`). It sets the caps (`max_open`,
//!   `max_total`, `max_depth`, `max_running`), the check catalogue, the allow/deny policy and the
//!   pressure-watcher policy, which is off unless he ticks it. Nothing is approved implicitly.
//! - Lifecycle (F75): `pause`, `resume`, `stop`, `archive`. Every transition is one transaction and is
//!   journalled by trigger. No transition removes a task, a branch or a worktree: a trigger refuses
//!   deleting a task or changing a branch/worktree once set.
//! - Pressure watchers (F73): `watcher_trigger_spec` only prepares a visible task spec (the brief plus
//!   an assignment block) within the caps; the caller opens the card and records it with
//!   `assign_watcher`. Stop, or an interrupted watcher, returns watched cards to the root and
//!   suspends watchers until `resume`.
//! - Standing roles (F74): `judge` and `scribe` wait on board messages (one open each); `research`
//!   is read-only and refuses any permission but `plan`.
//! - Governance (F111): capability profile reference, execution leases, assignments and
//!   revision-bound submissions.
//! - Integration (F112): `readiness` gates Finish; push is a separate explicit choice and is never
//!   implied. `begin_op`/`complete_op`/`fail_op`/`pending_ops` journal integration for reload.
//! - Evidence (F114): `export_evidence` copies named files from inside a base folder and writes
//!   `manifest.json` with their SHA-256, the run metadata and per-role measurements.
//!
//! The append-only `run_journal` refuses UPDATE and DELETE.
//!
//! SOURCE: run caps, standing roles, Stop/Archive run, watcher prompt and governed-run readiness of
//! src/orchestrator.ts; evidence manifest and role measures of
//! src/run-record.ts; revision-bound checks of
//! src/checks.ts; the watcher rules of
//! docs/orchestrator/WATCHER.md (r-spring/entomatical, branch
//! development/entomatica, revision 1a7e7f0ddf4123ba2666c5cd457722b2ecf9cbee, GNU GPL version 3 by
//! its LICENSE file). Changes: rewritten in Rust over a dedicated SQLite file; card state is recorded
//! by the caller; points budgets, follow-up counting, plan files and the board's own session
//! launching are left out; leases, assignments, submissions and the operation journal are tables;
//! hashing is the caller's `hash_fn`.

use crate::council;
use anyhow::{bail, Context, Result};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Component, Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const RUNS_FILE: &str = "runs.sqlite3";
/// Where an optional watcher brief lives in a project; the caller reads it and passes its text.
pub const WATCHER_BRIEF_PATH: &str = "docs/watcher-brief.md";
pub use crate::plans::HashFn;

const SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS run (
        id INTEGER PRIMARY KEY,
        root INTEGER NOT NULL,
        title TEXT NOT NULL,
        profile TEXT,
        state TEXT NOT NULL CHECK(state IN ('planned','active','paused','stopped','archived')),
        watchers_suspended INTEGER NOT NULL DEFAULT 0 CHECK(watchers_suspended IN (0,1)),
        created INTEGER NOT NULL,
        updated INTEGER NOT NULL
    ) STRICT;
    CREATE TRIGGER IF NOT EXISTS run_kept BEFORE DELETE ON run
        BEGIN SELECT RAISE(ABORT, 'a run is archived, never deleted'); END;
    CREATE TABLE IF NOT EXISTS run_plan (
        run INTEGER PRIMARY KEY REFERENCES run(id),
        approved_by TEXT NOT NULL CHECK(approved_by = 'user'),
        approved_at INTEGER NOT NULL,
        max_open INTEGER NOT NULL CHECK(max_open > 0),
        max_total INTEGER NOT NULL CHECK(max_total > 0),
        max_depth INTEGER NOT NULL CHECK(max_depth BETWEEN 1 AND 8),
        max_running INTEGER NOT NULL CHECK(max_running > 0),
        checks TEXT NOT NULL,
        allow TEXT NOT NULL,
        deny TEXT NOT NULL,
        pressure_watchers INTEGER NOT NULL CHECK(pressure_watchers IN (0,1)),
        pending_threshold INTEGER NOT NULL CHECK(pending_threshold > 0),
        max_watchers INTEGER NOT NULL CHECK(max_watchers >= 0),
        per_watcher_cap INTEGER NOT NULL CHECK(per_watcher_cap > 0)
    ) STRICT;
    CREATE TRIGGER IF NOT EXISTS run_plan_kept BEFORE DELETE ON run_plan
        BEGIN SELECT RAISE(ABORT, 'an approval is kept'); END;
    CREATE TABLE IF NOT EXISTS run_task (
        run INTEGER NOT NULL REFERENCES run(id),
        card INTEGER NOT NULL,
        parent INTEGER,
        depth INTEGER NOT NULL,
        role TEXT NOT NULL CHECK(role IN ('root','worker','watcher','judge','scribe','research')),
        permission TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('open','running','interrupted','review','done','cancelled')),
        branch TEXT,
        worktree TEXT,
        watched_by INTEGER,
        PRIMARY KEY(run, card)
    ) STRICT;
    CREATE TRIGGER IF NOT EXISTS run_task_kept BEFORE DELETE ON run_task
        BEGIN SELECT RAISE(ABORT, 'a run never drops a task'); END;
    CREATE TRIGGER IF NOT EXISTS run_task_keeps_branch BEFORE UPDATE OF branch, worktree ON run_task
        WHEN (OLD.branch IS NOT NULL AND OLD.branch IS NOT NEW.branch)
          OR (OLD.worktree IS NOT NULL AND OLD.worktree IS NOT NEW.worktree)
        BEGIN SELECT RAISE(ABORT, 'a run never drops a branch or worktree'); END;
    CREATE TABLE IF NOT EXISTS run_check (
        id INTEGER PRIMARY KEY,
        run INTEGER NOT NULL REFERENCES run(id),
        card INTEGER NOT NULL,
        name TEXT NOT NULL,
        commit_sha TEXT NOT NULL,
        passed INTEGER NOT NULL CHECK(passed IN (0,1)),
        at INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS run_lease (
        resource TEXT PRIMARY KEY,
        run INTEGER NOT NULL REFERENCES run(id),
        card INTEGER NOT NULL,
        acquired INTEGER NOT NULL,
        heartbeat INTEGER NOT NULL,
        expires INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE IF NOT EXISTS run_assignment (
        run INTEGER NOT NULL REFERENCES run(id),
        card INTEGER NOT NULL,
        goal TEXT NOT NULL,
        files TEXT NOT NULL,
        acceptance TEXT NOT NULL,
        at INTEGER NOT NULL,
        PRIMARY KEY(run, card)
    ) STRICT;
    CREATE TABLE IF NOT EXISTS run_submission (
        id INTEGER PRIMARY KEY,
        run INTEGER NOT NULL REFERENCES run(id),
        card INTEGER NOT NULL,
        commit_sha TEXT NOT NULL,
        files TEXT NOT NULL,
        summary TEXT NOT NULL,
        submitted_at INTEGER NOT NULL
    ) STRICT;
    CREATE TRIGGER IF NOT EXISTS run_submission_fixed BEFORE UPDATE ON run_submission
        BEGIN SELECT RAISE(ABORT, 'a submission is fixed'); END;
    CREATE TRIGGER IF NOT EXISTS run_submission_kept BEFORE DELETE ON run_submission
        BEGIN SELECT RAISE(ABORT, 'a submission is kept'); END;
    CREATE TABLE IF NOT EXISTS run_op (
        id INTEGER PRIMARY KEY,
        run INTEGER NOT NULL REFERENCES run(id),
        kind TEXT NOT NULL,
        payload TEXT NOT NULL,
        state TEXT NOT NULL CHECK(state IN ('pending','done','failed')),
        started INTEGER NOT NULL,
        ended INTEGER,
        error TEXT
    ) STRICT;
    CREATE TRIGGER IF NOT EXISTS run_op_once BEFORE UPDATE OF state ON run_op WHEN OLD.state <> 'pending'
        BEGIN SELECT RAISE(ABORT, 'an operation ends once'); END;
    CREATE TABLE IF NOT EXISTS run_journal (
        seq INTEGER PRIMARY KEY AUTOINCREMENT,
        run INTEGER NOT NULL,
        at INTEGER NOT NULL,
        event TEXT NOT NULL,
        detail TEXT NOT NULL
    ) STRICT;
    CREATE TRIGGER IF NOT EXISTS run_journal_fixed BEFORE UPDATE ON run_journal
        BEGIN SELECT RAISE(ABORT, 'the run journal is append-only'); END;
    CREATE TRIGGER IF NOT EXISTS run_journal_kept BEFORE DELETE ON run_journal
        BEGIN SELECT RAISE(ABORT, 'the run journal is append-only'); END;
    CREATE TRIGGER IF NOT EXISTS run_state_journal AFTER UPDATE OF state ON run WHEN OLD.state IS NOT NEW.state
        BEGIN INSERT INTO run_journal(run, at, event, detail)
              VALUES (NEW.id, NEW.updated, 'state', OLD.state || ' -> ' || NEW.state); END;
    CREATE TRIGGER IF NOT EXISTS run_task_journal AFTER UPDATE OF state ON run_task WHEN OLD.state IS NOT NEW.state
        BEGIN INSERT INTO run_journal(run, at, event, detail)
              VALUES (NEW.run, unixepoch(), 'task', 'card ' || NEW.card || ': ' || OLD.state || ' -> ' || NEW.state); END;
    CREATE TRIGGER IF NOT EXISTS run_op_journal AFTER INSERT ON run_op
        BEGIN INSERT INTO run_journal(run, at, event, detail)
              VALUES (NEW.run, NEW.started, 'op', 'begin ' || NEW.id || ' ' || NEW.kind); END;
    CREATE TRIGGER IF NOT EXISTS run_op_end_journal AFTER UPDATE OF state ON run_op
        BEGIN INSERT INTO run_journal(run, at, event, detail)
              VALUES (NEW.run, COALESCE(NEW.ended, unixepoch()), 'op', NEW.state || ' ' || NEW.id || ' ' || NEW.kind); END;
    CREATE INDEX IF NOT EXISTS run_check_rev ON run_check(run, card, name, commit_sha);
    CREATE INDEX IF NOT EXISTS run_lease_run ON run_lease(run);
    CREATE INDEX IF NOT EXISTS run_task_card ON run_task(card);
    CREATE INDEX IF NOT EXISTS run_submission_card ON run_submission(run, card, id);
    CREATE INDEX IF NOT EXISTS run_journal_run ON run_journal(run);
    CREATE INDEX IF NOT EXISTS run_op_state ON run_op(run, state);
    CREATE INDEX IF NOT EXISTS run_lease_expires ON run_lease(expires);
";

/// Opens `<state_dir>/runs.sqlite3` (WAL, busy timeout, foreign keys) with every table in place.
pub fn open(state_dir: &Path) -> Result<Connection> {
    std::fs::create_dir_all(state_dir).with_context(|| format!("creating {}", state_dir.display()))?;
    let conn = Connection::open(state_dir.join(RUNS_FILE))?;
    conn.busy_timeout(std::time::Duration::from_secs(5))?;
    let mode: String = conn.query_row("PRAGMA journal_mode", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        conn.query_row("PRAGMA journal_mode=WAL", [], |_| Ok(()))?;
    }
    conn.execute_batch("PRAGMA foreign_keys=ON;")?;
    ensure(&conn)?;
    Ok(conn)
}

/// Adds the run and council tables to any connection. Safe to call more than once.
pub fn ensure(conn: &Connection) -> Result<()> {
    conn.execute_batch(SCHEMA)?;
    council::ensure(conn)
}

pub(crate) fn immediate_tx(conn: &Connection) -> Result<Transaction<'_>> {
    Ok(Transaction::new_unchecked(conn, TransactionBehavior::Immediate)?)
}

pub(crate) fn now_secs() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub(crate) fn journal(conn: &Connection, run: i64, event: &str, detail: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO run_journal(run, at, event, detail) VALUES (?1, ?2, ?3, ?4)",
        params![run, now_secs(), event, detail],
    )?;
    Ok(())
}

fn user_only(caller: Option<i64>, what: &str) -> Result<()> {
    match caller {
        None => Ok(()),
        Some(card) => bail!("Only Robert can {what}; card {card} cannot"),
    }
}

// ---------------------------------------------------------------------------------------------
// Types

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RunState {
    Planned,
    Active,
    Paused,
    Stopped,
    Archived,
}

impl RunState {
    pub fn as_str(self) -> &'static str {
        match self {
            RunState::Planned => "planned",
            RunState::Active => "active",
            RunState::Paused => "paused",
            RunState::Stopped => "stopped",
            RunState::Archived => "archived",
        }
    }
    fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "planned" => RunState::Planned,
            "active" => RunState::Active,
            "paused" => RunState::Paused,
            "stopped" => RunState::Stopped,
            "archived" => RunState::Archived,
            _ => bail!("unknown run state {s:?}"),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Root,
    Worker,
    Watcher,
    Judge,
    Scribe,
    Research,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Root => "root",
            Role::Worker => "worker",
            Role::Watcher => "watcher",
            Role::Judge => "judge",
            Role::Scribe => "scribe",
            Role::Research => "research",
        }
    }
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "root" => Role::Root,
            "worker" => Role::Worker,
            "watcher" => Role::Watcher,
            "judge" => Role::Judge,
            "scribe" => Role::Scribe,
            "research" => Role::Research,
            _ => bail!("role must be worker, judge, scribe or research, not {s:?}"),
        })
    }
}

pub const ROLES: [Role; 6] = [Role::Root, Role::Worker, Role::Watcher, Role::Judge, Role::Scribe, Role::Research];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskState {
    Open,
    Running,
    Interrupted,
    Review,
    Done,
    Cancelled,
}

impl TaskState {
    pub fn as_str(self) -> &'static str {
        match self {
            TaskState::Open => "open",
            TaskState::Running => "running",
            TaskState::Interrupted => "interrupted",
            TaskState::Review => "review",
            TaskState::Done => "done",
            TaskState::Cancelled => "cancelled",
        }
    }
}

/// What a standing role is (F74).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct RoleSpec {
    pub role: Role,
    /// Waits on board messages between assignments instead of ending.
    pub waits_on_board: bool,
    /// The only permission the role accepts, when it is fixed.
    pub permission: Option<&'static str>,
    /// At most one open card of this role per run.
    pub single: bool,
}

pub fn role_spec(role: Role) -> RoleSpec {
    let (waits_on_board, permission, single) = match role {
        Role::Judge | Role::Scribe => (true, None, true),
        Role::Research => (false, Some("plan"), false),
        Role::Root | Role::Worker | Role::Watcher => (false, None, false),
    };
    RoleSpec { role, waits_on_board, permission, single }
}

/// Refuses a permission wider than the role allows (research is read-only: `plan`).
pub fn validate_role(role: Role, permission: &str) -> Result<()> {
    if permission.trim().is_empty() {
        bail!("A card needs a permission mode");
    }
    if let Some(only) = role_spec(role).permission {
        if permission != only {
            bail!("A {} card is read-only: permission must be {only}, not {permission}", role.as_str());
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Caps {
    pub max_open: u32,
    pub max_total: u32,
    pub max_depth: u32,
    pub max_running: u32,
}

impl Default for Caps {
    fn default() -> Self {
        Caps { max_open: 4, max_total: 100, max_depth: 4, max_running: 4 }
    }
}

/// Pressure watchers (F73). Off unless Robert turns them on in the plan approval.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatcherPolicy {
    pub enabled: bool,
    /// A watcher opens when more than this many children wait on the root.
    pub pending_threshold: u32,
    pub max_watchers: u32,
    pub per_watcher_cap: u32,
}

impl Default for WatcherPolicy {
    fn default() -> Self {
        WatcherPolicy { enabled: false, pending_threshold: 3, max_watchers: 3, per_watcher_cap: 4 }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlanApproval {
    pub caps: Caps,
    /// Check names that must pass at the exact candidate revision.
    pub checks: Vec<String>,
    pub allow: Vec<String>,
    pub deny: Vec<String>,
    /// `pressure_watchers` in the approval form.
    pub watchers: WatcherPolicy,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Run {
    pub id: i64,
    pub root: i64,
    pub title: String,
    pub profile: Option<String>,
    pub state: RunState,
    pub watchers_suspended: bool,
    pub created: i64,
    pub updated: i64,
    pub plan: Option<PlanApproval>,
    pub approved_at: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Task {
    pub card: i64,
    pub parent: Option<i64>,
    pub depth: u32,
    pub role: String,
    pub permission: String,
    pub state: String,
    pub branch: Option<String>,
    pub worktree: Option<String>,
    pub watched_by: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct TaskSpec {
    pub card: i64,
    pub parent: i64,
    pub role: Role,
    pub permission: String,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub worktree: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Runs and plans

/// Opens a run for a root card. It waits in `planned` until Robert approves its plan.
pub fn create_run(conn: &Connection, root: i64, title: &str, profile: Option<&str>) -> Result<i64> {
    if title.trim().is_empty() {
        bail!("A run needs a title");
    }
    if let Some(p) = profile {
        if p.trim().is_empty() || p.len() > 200 {
            bail!("A capability profile reference must be 1-200 characters");
        }
    }
    let now = now_secs();
    let tx = immediate_tx(conn)?;
    tx.execute(
        "INSERT INTO run(root, title, profile, state, created, updated) VALUES (?1, ?2, ?3, 'planned', ?4, ?4)",
        params![root, title.trim(), profile, now],
    )?;
    let id = tx.last_insert_rowid();
    tx.execute(
        "INSERT INTO run_task(run, card, parent, depth, role, permission, state) VALUES (?1, ?2, NULL, 0, 'root', 'default', 'running')",
        params![id, root],
    )?;
    journal(&tx, id, "create", &format!("root card {root}"))?;
    tx.commit()?;
    Ok(id)
}

pub fn run(conn: &Connection, id: i64) -> Result<Run> {
    let (root, title, profile, state, suspended, created, updated): (i64, String, Option<String>, String, bool, i64, i64) = conn
        .query_row(
            "SELECT root, title, profile, state, watchers_suspended, created, updated FROM run WHERE id = ?1",
            [id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
        )
        .optional()?
        .with_context(|| format!("No run {id}"))?;
    let plan = conn
        .query_row(
            "SELECT approved_at, max_open, max_total, max_depth, max_running, checks, allow, deny,
                    pressure_watchers, pending_threshold, max_watchers, per_watcher_cap
             FROM run_plan WHERE run = ?1",
            [id],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    Caps { max_open: r.get(1)?, max_total: r.get(2)?, max_depth: r.get(3)?, max_running: r.get(4)? },
                    r.get::<_, String>(5)?,
                    r.get::<_, String>(6)?,
                    r.get::<_, String>(7)?,
                    WatcherPolicy {
                        enabled: r.get(8)?,
                        pending_threshold: r.get(9)?,
                        max_watchers: r.get(10)?,
                        per_watcher_cap: r.get(11)?,
                    },
                ))
            },
        )
        .optional()?;
    let (approved_at, plan) = match plan {
        Some((at, caps, checks, allow, deny, watchers)) => (
            Some(at),
            Some(PlanApproval {
                caps,
                checks: serde_json::from_str(&checks)?,
                allow: serde_json::from_str(&allow)?,
                deny: serde_json::from_str(&deny)?,
                watchers,
            }),
        ),
        None => (None, None),
    };
    Ok(Run { id, root, title, profile, state: RunState::parse(&state)?, watchers_suspended: suspended, created, updated, plan, approved_at })
}

fn approved(r: &Run) -> Result<&PlanApproval> {
    r.plan.as_ref().with_context(|| format!("Run {} has no approved plan", r.id))
}

fn require_active(r: &Run) -> Result<&PlanApproval> {
    let plan = approved(r)?;
    if r.state != RunState::Active {
        bail!("Run {} is {}: refused until Robert resumes it", r.id, r.state.as_str());
    }
    Ok(plan)
}

/// Robert's explicit plan approval (F76). `caller` must be `None`; an agent can never approve.
/// Approving again while the run is active or paused replaces the caps and policies.
pub fn approve_plan(conn: &Connection, run_id: i64, caller: Option<i64>, plan: &PlanApproval) -> Result<()> {
    user_only(caller, "approve a run's plan")?;
    let c = plan.caps;
    if c.max_open == 0 || c.max_total == 0 || c.max_running == 0 || !(1..=8).contains(&c.max_depth) {
        bail!("Caps must be positive and max_depth 1-8");
    }
    if c.max_running > c.max_open || c.max_open > c.max_total {
        bail!("Caps must satisfy max_running <= max_open <= max_total");
    }
    for (i, name) in plan.checks.iter().enumerate() {
        if name.trim().is_empty() || name.len() > 120 {
            bail!("A check name must be 1-120 characters");
        }
        if plan.checks[..i].contains(name) {
            bail!("Check {name:?} is listed twice");
        }
    }
    let w = plan.watchers;
    if w.pending_threshold == 0 || w.per_watcher_cap == 0 {
        bail!("pending_threshold and per_watcher_cap must be at least 1");
    }
    if w.enabled && w.max_watchers == 0 {
        bail!("Watchers on needs max_watchers of at least 1");
    }
    let now = now_secs();
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    if matches!(r.state, RunState::Stopped | RunState::Archived) {
        bail!("Run {run_id} is {}: its plan cannot be approved", r.state.as_str());
    }
    tx.execute(
        "INSERT INTO run_plan(run, approved_by, approved_at, max_open, max_total, max_depth, max_running, checks, allow, deny,
                              pressure_watchers, pending_threshold, max_watchers, per_watcher_cap)
         VALUES (?1, 'user', ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)
         ON CONFLICT(run) DO UPDATE SET approved_at = excluded.approved_at, max_open = excluded.max_open,
             max_total = excluded.max_total, max_depth = excluded.max_depth, max_running = excluded.max_running,
             checks = excluded.checks, allow = excluded.allow, deny = excluded.deny,
             pressure_watchers = excluded.pressure_watchers, pending_threshold = excluded.pending_threshold,
             max_watchers = excluded.max_watchers, per_watcher_cap = excluded.per_watcher_cap",
        params![
            run_id,
            now,
            c.max_open,
            c.max_total,
            c.max_depth,
            c.max_running,
            serde_json::to_string(&plan.checks)?,
            serde_json::to_string(&plan.allow)?,
            serde_json::to_string(&plan.deny)?,
            w.enabled,
            w.pending_threshold,
            w.max_watchers,
            w.per_watcher_cap
        ],
    )?;
    if r.state == RunState::Planned {
        tx.execute("UPDATE run SET state = 'active', updated = ?2 WHERE id = ?1", params![run_id, now])?;
    }
    journal(
        &tx,
        run_id,
        "approve",
        &format!(
            "by user; caps {}/{}/{}/{}; {} checks; watchers {}",
            c.max_open,
            c.max_total,
            c.max_depth,
            c.max_running,
            plan.checks.len(),
            if w.enabled { "on" } else { "off" }
        ),
    )?;
    tx.commit()?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Tasks

fn task_row(r: &rusqlite::Row) -> rusqlite::Result<Task> {
    Ok(Task {
        card: r.get(0)?,
        parent: r.get(1)?,
        depth: r.get(2)?,
        role: r.get(3)?,
        permission: r.get(4)?,
        state: r.get(5)?,
        branch: r.get(6)?,
        worktree: r.get(7)?,
        watched_by: r.get(8)?,
    })
}

const TASK_COLS: &str = "card, parent, depth, role, permission, state, branch, worktree, watched_by";

pub fn tasks(conn: &Connection, run_id: i64) -> Result<Vec<Task>> {
    let mut st = conn.prepare(&format!("SELECT {TASK_COLS} FROM run_task WHERE run = ?1 ORDER BY card"))?;
    let rows = st.query_map([run_id], task_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub fn task(conn: &Connection, run_id: i64, card: i64) -> Result<Task> {
    conn.query_row(&format!("SELECT {TASK_COLS} FROM run_task WHERE run = ?1 AND card = ?2"), params![run_id, card], task_row)
        .optional()?
        .with_context(|| format!("Card {card} is not in run {run_id}"))
}

/// The most recent run containing `card`, if any. Fails closed on database errors.
pub fn run_for_card_checked(conn: &Connection, card: i64) -> Result<Option<i64>> {
    Ok(conn
        .query_row(
            "SELECT run FROM run_task WHERE card = ?1 ORDER BY run DESC LIMIT 1",
            params![card],
            |r| r.get(0),
        )
        .optional()?)
}

fn count(conn: &Connection, sql: &str, run_id: i64) -> Result<u32> {
    Ok(conn.query_row(sql, [run_id], |r| r.get(0))?)
}

fn open_children(conn: &Connection, run_id: i64) -> Result<u32> {
    count(conn, "SELECT COUNT(*) FROM run_task WHERE run = ?1 AND role <> 'root' AND state NOT IN ('done','cancelled')", run_id)
}

fn check_room(conn: &Connection, run_id: i64, caps: &Caps) -> Result<()> {
    if open_children(conn, run_id)? >= caps.max_open {
        bail!("max_open cap ({}) reached", caps.max_open);
    }
    let total = count(conn, "SELECT COUNT(*) FROM run_task WHERE run = ?1 AND role <> 'root'", run_id)?;
    if total >= caps.max_total {
        bail!("max_total cap ({}) reached", caps.max_total);
    }
    Ok(())
}

/// Records a child card the run opened, inside the approved caps and role rules.
pub fn add_task(conn: &Connection, run_id: i64, spec: &TaskSpec) -> Result<()> {
    match spec.role {
        Role::Root => bail!("A run has one root"),
        Role::Watcher => bail!("Watchers are opened through watcher_trigger_spec and assign_watcher"),
        _ => {}
    }
    validate_role(spec.role, &spec.permission)?;
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    let plan = require_active(&r)?;
    let parent = task(&tx, run_id, spec.parent)?;
    let depth = parent.depth + 1;
    if depth > plan.caps.max_depth {
        bail!("max_depth cap ({}) reached", plan.caps.max_depth);
    }
    check_room(&tx, run_id, &plan.caps)?;
    if role_spec(spec.role).single {
        let open: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM run_task WHERE run = ?1 AND role = ?2 AND state NOT IN ('done','cancelled'))",
            params![run_id, spec.role.as_str()],
            |r| r.get(0),
        )?;
        if open {
            bail!("A {} already stands in this run", spec.role.as_str());
        }
    }
    tx.execute(
        "INSERT INTO run_task(run, card, parent, depth, role, permission, state, branch, worktree)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 'open', ?7, ?8)",
        params![run_id, spec.card, spec.parent, depth, spec.role.as_str(), spec.permission, spec.branch, spec.worktree],
    )
    .with_context(|| format!("Card {} is already in run {run_id}", spec.card))?;
    journal(&tx, run_id, "add", &format!("card {} ({}) under {}", spec.card, spec.role.as_str(), spec.parent))?;
    tx.commit()?;
    Ok(())
}

/// Sets a branch or worktree that was not known yet. A set value never changes.
pub fn bind(conn: &Connection, run_id: i64, card: i64, branch: Option<&str>, worktree: Option<&str>) -> Result<()> {
    let tx = immediate_tx(conn)?;
    task(&tx, run_id, card)?;
    tx.execute(
        "UPDATE run_task SET branch = COALESCE(branch, ?3), worktree = COALESCE(worktree, ?4) WHERE run = ?1 AND card = ?2",
        params![run_id, card, branch, worktree],
    )?;
    tx.commit()?;
    Ok(())
}

/// Moves a card's recorded state. `running` respects `max_running` and an active run; a watcher
/// that ends or is interrupted returns its cards to the root (interrupted also suspends watchers).
pub fn set_task_state(conn: &Connection, run_id: i64, card: i64, state: TaskState) -> Result<()> {
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    if r.state == RunState::Archived {
        bail!("Run {run_id} is archived: tasks cannot change");
    }
    let t = task(&tx, run_id, card)?;
    if t.state == "done" && state != TaskState::Done {
        bail!("Card {card} is already done");
    }
    if t.state == "cancelled" && state != TaskState::Cancelled {
        bail!("Card {card} was cancelled");
    }
    if state == TaskState::Running && t.state != "running" && t.role != "root" {
        let plan = require_active(&r)?;
        let running = count(&tx, "SELECT COUNT(*) FROM run_task WHERE run = ?1 AND role <> 'root' AND state = 'running'", run_id)?;
        if running >= plan.caps.max_running {
            bail!("max_running cap ({}) reached", plan.caps.max_running);
        }
    }
    tx.execute("UPDATE run_task SET state = ?3 WHERE run = ?1 AND card = ?2", params![run_id, card, state.as_str()])?;
    if t.role == "watcher" && matches!(state, TaskState::Done | TaskState::Cancelled | TaskState::Interrupted) {
        tx.execute("UPDATE run_task SET watched_by = NULL WHERE run = ?1 AND watched_by = ?2", params![run_id, card])?;
        if state == TaskState::Interrupted {
            tx.execute("UPDATE run SET watchers_suspended = 1 WHERE id = ?1", [run_id])?;
            journal(&tx, run_id, "watchers", &format!("suspended: watcher {card} interrupted"))?;
        }
    }
    tx.commit()?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Lifecycle (F75)

fn transition(tx: &Transaction<'_>, run_id: i64, to: RunState, extra: impl FnOnce(&Connection) -> Result<()>) -> Result<()> {
    tx.execute("UPDATE run SET state = ?2, updated = ?3 WHERE id = ?1", params![run_id, to.as_str(), now_secs()])?;
    extra(tx)?;
    Ok(())
}

/// Pauses an active run: no new cards, leases or integrations until Robert resumes it. Anyone may
/// pause (the board does when a budget runs out). Cards and their worktrees are untouched.
pub fn pause(conn: &Connection, run_id: i64) -> Result<()> {
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    if r.state != RunState::Active {
        bail!("Run {run_id} is {}, not active", r.state.as_str());
    }
    transition(&tx, run_id, RunState::Paused, |_| Ok(()))?;
    tx.commit()?;
    Ok(())
}

/// Resumes a paused or stopped run and lifts watcher suspension. Robert only.
pub fn resume(conn: &Connection, run_id: i64, caller: Option<i64>) -> Result<()> {
    user_only(caller, "resume a run")?;
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    approved(&r)?;
    if !matches!(r.state, RunState::Paused | RunState::Stopped) {
        bail!("Run {run_id} is {}: only a paused or stopped run resumes", r.state.as_str());
    }
    transition(&tx, run_id, RunState::Active, |tx| {
        tx.execute("UPDATE run SET watchers_suspended = 0 WHERE id = ?1", [run_id])?;
        Ok(())
    })?;
    tx.commit()?;
    Ok(())
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct StopOutcome {
    pub interrupted: Vec<i64>,
    pub returned_to_root: Vec<i64>,
}

fn cards(conn: &Connection, sql: &str, run_id: i64) -> Result<Vec<i64>> {
    let mut st = conn.prepare(sql)?;
    let rows = st.query_map([run_id], |r| r.get(0))?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn return_watched(conn: &Connection, run_id: i64) -> Result<Vec<i64>> {
    let back = cards(conn, "SELECT card FROM run_task WHERE run = ?1 AND watched_by IS NOT NULL ORDER BY card", run_id)?;
    conn.execute("UPDATE run_task SET watched_by = NULL WHERE run = ?1 AND watched_by IS NOT NULL", [run_id])?;
    conn.execute("UPDATE run SET watchers_suspended = 1 WHERE id = ?1", [run_id])?;
    Ok(back)
}

/// Stops a run: running children are recorded interrupted, watched cards go back to the root and
/// watchers are suspended. Branches, worktrees and tasks are kept. Anyone may stop.
pub fn stop(conn: &Connection, run_id: i64) -> Result<StopOutcome> {
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    if matches!(r.state, RunState::Stopped | RunState::Archived) {
        bail!("Run {run_id} is already {}", r.state.as_str());
    }
    let mut out = StopOutcome::default();
    transition(&tx, run_id, RunState::Stopped, |tx| {
        out.interrupted =
            cards(tx, "SELECT card FROM run_task WHERE run = ?1 AND role <> 'root' AND state = 'running' ORDER BY card", run_id)?;
        tx.execute("UPDATE run_task SET state = 'interrupted' WHERE run = ?1 AND role <> 'root' AND state = 'running'", [run_id])?;
        out.returned_to_root = return_watched(tx, run_id)?;
        journal(tx, run_id, "stop", &format!("{} interrupted, {} returned to root", out.interrupted.len(), out.returned_to_root.len()))
    })?;
    tx.commit()?;
    Ok(out)
}

/// Archives a stopped run, or one whose children are all done or cancelled. Robert only. The
/// record, branches and worktrees stay; archive only closes the run.
pub fn archive(conn: &Connection, run_id: i64, caller: Option<i64>) -> Result<()> {
    user_only(caller, "archive a run")?;
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    if r.state == RunState::Archived {
        bail!("Run {run_id} is already archived");
    }
    if r.state != RunState::Stopped {
        let open = open_children(&tx, run_id)?;
        if open > 0 {
            bail!("Run {run_id} has {open} open card(s): stop it or finish them first");
        }
    }
    transition(&tx, run_id, RunState::Archived, |_| Ok(()))?;
    tx.commit()?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Pressure watchers (F73)

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WatcherSpec {
    pub run: i64,
    pub root: i64,
    pub parent: i64,
    pub cards: Vec<i64>,
    pub role: &'static str,
    /// Always true: the caller opens a visible card.
    pub visible: bool,
    pub title: String,
    pub prompt: String,
}

/// Strips a leading `---` front-matter block from a brief.
fn brief_body(brief: &str) -> &str {
    let b = brief.trim_start_matches('\u{feff}');
    if let Some(rest) = b.strip_prefix("---\n").or_else(|| b.strip_prefix("---\r\n")) {
        let mut at = 0;
        for line in rest.split_inclusive('\n') {
            at += line.len();
            if line.trim_end() == "---" {
                return rest[at..].trim();
            }
        }
    }
    b.trim()
}

/// The watcher's prompt: the brief's rules, then the assignment block.
pub fn watcher_prompt(brief: &str, cards: &[i64], root: i64, plan: &PlanApproval) -> String {
    let ids = cards.iter().map(i64::to_string).collect::<Vec<_>>().join(", ");
    let list = |xs: &[String]| if xs.is_empty() { "none".to_string() } else { xs.join(", ") };
    let body = brief_body(brief);
    let body = if body.is_empty() {
        "Supervise only the existing cards below. Inspect each result and its checks; follow up within the run limits. \
         Report every outcome and mark yourself ready only after all assigned cards are Done, cancelled or handed back. \
         Never push, finish the root, change run limits or open other cards."
    } else {
        body
    };
    format!(
        "{body}\n\n---\n\n## Your assignment\n\n- Cards: {ids}\n- Root: {root}\n- Run policy allow: {}\n- Run policy deny: {}\n\
         - Caps: at most {} cards per watcher; never open coordinators or more watchers\n",
        list(&plan.allow),
        list(&plan.deny),
        plan.watchers.per_watcher_cap
    )
}

fn watchable(conn: &Connection, r: &Run, plan: &PlanApproval) -> Result<Option<&'static str>> {
    if !plan.watchers.enabled {
        return Ok(Some("pressure watchers are off for this run"));
    }
    if r.watchers_suspended {
        return Ok(Some("watchers are suspended until Robert resumes the run"));
    }
    if r.state != RunState::Active {
        return Ok(Some("the run is not active"));
    }
    let open_watchers =
        count(conn, "SELECT COUNT(*) FROM run_task WHERE run = ?1 AND role = 'watcher' AND state NOT IN ('done','cancelled')", r.id)?;
    if open_watchers >= plan.watchers.max_watchers {
        return Ok(Some("max_watchers reached"));
    }
    if check_room(conn, r.id, &plan.caps).is_err() {
        return Ok(Some("run caps reached"));
    }
    Ok(None)
}

/// Prepares a visible watcher task when watchers are on, not suspended, the run is active, more
/// than `pending_threshold` of the given children wait on the root, and the caps allow. `None`
/// otherwise. It never opens anything itself.
pub fn watcher_trigger_spec(conn: &Connection, run_id: i64, pending: &[i64], brief: &str) -> Result<Option<WatcherSpec>> {
    let r = run(conn, run_id)?;
    let Some(plan) = r.plan.as_ref() else { return Ok(None) };
    if watchable(conn, &r, plan)?.is_some() {
        return Ok(None);
    }
    let all = tasks(conn, run_id)?;
    let mut candidates: Vec<i64> = Vec::new();
    for &c in pending {
        if candidates.contains(&c) {
            continue;
        }
        if all.iter().any(|t| {
            t.card == c
                && t.parent == Some(r.root)
                && t.role == "worker"
                && t.watched_by.is_none()
                && !matches!(t.state.as_str(), "done" | "cancelled")
        }) {
            candidates.push(c);
        }
    }
    if candidates.len() <= plan.watchers.pending_threshold as usize {
        return Ok(None);
    }
    let cards: Vec<i64> = candidates.into_iter().take(plan.watchers.per_watcher_cap as usize).collect();
    Ok(Some(WatcherSpec {
        prompt: watcher_prompt(brief, &cards, r.root, plan),
        title: format!("Watcher for run {run_id}"),
        run: run_id,
        root: r.root,
        parent: r.root,
        cards,
        role: "watcher",
        visible: true,
    }))
}

/// Records the visible watcher card the caller opened and hands it its cards.
pub fn assign_watcher(conn: &Connection, run_id: i64, watcher: i64, permission: &str, cards: &[i64]) -> Result<()> {
    validate_role(Role::Watcher, permission)?;
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    let plan = approved(&r)?;
    if let Some(why) = watchable(&tx, &r, plan)? {
        bail!("No watcher: {why}");
    }
    if cards.is_empty() || cards.len() > plan.watchers.per_watcher_cap as usize {
        bail!("A watcher takes 1-{} cards", plan.watchers.per_watcher_cap);
    }
    tx.execute(
        "INSERT INTO run_task(run, card, parent, depth, role, permission, state) VALUES (?1, ?2, ?3, 1, 'watcher', ?4, 'open')",
        params![run_id, watcher, r.root, permission],
    )
    .with_context(|| format!("Card {watcher} is already in run {run_id}"))?;
    for c in cards {
        let n = tx.execute(
            "UPDATE run_task SET watched_by = ?3 WHERE run = ?1 AND card = ?2 AND role = 'worker' AND watched_by IS NULL
               AND state NOT IN ('done','cancelled')",
            params![run_id, c, watcher],
        )?;
        if n == 0 {
            bail!("Card {c} cannot be watched (not an open worker of this run, or already watched)");
        }
    }
    journal(&tx, run_id, "watcher", &format!("card {watcher} watches {cards:?}"))?;
    tx.commit()?;
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Reload recovery (F76)

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Recovery {
    pub interrupted: Vec<i64>,
    pub revived: Vec<i64>,
    pub returned_to_root: Vec<i64>,
    pub watchers_suspended: bool,
    pub pending_ops: Vec<Op>,
}

/// Reconciles recorded task states with the sessions that are actually live after a reload:
/// running but not live becomes interrupted; interrupted but live becomes running. An interrupted
/// watcher returns its cards and suspends watchers. Never changes the run state, approvals,
/// branches or worktrees. Pending integration operations are returned for the caller to redo.
pub fn recover_on_reload(conn: &Connection, run_id: i64, live: &[i64]) -> Result<Recovery> {
    let mut out = Recovery::default();
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    for t in tasks(&tx, run_id)? {
        let is_live = live.contains(&t.card);
        if t.state == "running" && !is_live {
            tx.execute("UPDATE run_task SET state = 'interrupted' WHERE run = ?1 AND card = ?2", params![run_id, t.card])?;
            out.interrupted.push(t.card);
            if t.role == "watcher" {
                out.watchers_suspended = true;
            }
        } else if t.state == "interrupted" && is_live && r.state == RunState::Active {
            tx.execute("UPDATE run_task SET state = 'running' WHERE run = ?1 AND card = ?2", params![run_id, t.card])?;
            out.revived.push(t.card);
        }
    }
    if out.watchers_suspended {
        out.returned_to_root = return_watched(&tx, run_id)?;
    }
    out.pending_ops = pending_ops(&tx, run_id)?;
    journal(
        &tx,
        run_id,
        "recover",
        &format!(
            "{} interrupted, {} revived, {} returned, {} pending ops",
            out.interrupted.len(),
            out.revived.len(),
            out.returned_to_root.len(),
            out.pending_ops.len()
        ),
    )?;
    tx.commit()?;
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Checks, leases, assignments, submissions (F111)

/// Records one catalogue check result at an exact revision.
pub fn record_check(conn: &Connection, run_id: i64, card: i64, name: &str, commit_sha: &str, passed: bool) -> Result<()> {
    council::valid_commit(commit_sha)?;
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    let plan = approved(&r)?;
    if !plan.checks.iter().any(|c| c == name) {
        bail!("{name:?} is not in run {run_id}'s check catalogue");
    }
    task(&tx, run_id, card)?;
    tx.execute(
        "INSERT INTO run_check(run, card, name, commit_sha, passed, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![run_id, card, name, commit_sha, passed, now_secs()],
    )?;
    tx.commit()?;
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Lease {
    pub resource: String,
    pub run: i64,
    pub card: i64,
    pub acquired: i64,
    pub heartbeat: i64,
    pub expires: i64,
}

/// The lease name for a card's assignment.
pub fn assignment_resource(card: i64) -> String {
    format!("assignment:{card}")
}

fn lease_row(r: &rusqlite::Row) -> rusqlite::Result<Lease> {
    Ok(Lease { resource: r.get(0)?, run: r.get(1)?, card: r.get(2)?, acquired: r.get(3)?, heartbeat: r.get(4)?, expires: r.get(5)? })
}

pub fn lease(conn: &Connection, resource: &str) -> Result<Option<Lease>> {
    Ok(conn
        .query_row("SELECT resource, run, card, acquired, heartbeat, expires FROM run_lease WHERE resource = ?1", [resource], lease_row)
        .optional()?)
}

pub fn leases(conn: &Connection, run_id: i64) -> Result<Vec<Lease>> {
    let mut st =
        conn.prepare("SELECT resource, run, card, acquired, heartbeat, expires FROM run_lease WHERE run = ?1 ORDER BY resource")?;
    let rows = st.query_map([run_id], lease_row)?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// Acquires an execution lease. Refused while another card holds it unexpired; an expired lease
/// is taken over and journalled. Only in an active run.
pub fn acquire_lease(conn: &Connection, run_id: i64, card: i64, resource: &str, ttl_secs: i64, now: i64) -> Result<Lease> {
    if resource.trim().is_empty() || ttl_secs <= 0 {
        bail!("A lease needs a resource and a positive time to live");
    }
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    require_active(&r)?;
    let t = task(&tx, run_id, card)?;
    if matches!(t.state.as_str(), "done" | "cancelled") {
        bail!("Card {card} is {}", t.state);
    }
    if let Some(held) = lease(&tx, resource)? {
        if held.card != card && held.expires > now {
            bail!("{resource} is leased by card {} until {}", held.card, held.expires);
        }
        if held.card != card {
            journal(&tx, held.run, "lease", &format!("{resource} expired for card {}", held.card))?;
        }
        tx.execute("DELETE FROM run_lease WHERE resource = ?1", [resource])?;
    }
    tx.execute(
        "INSERT INTO run_lease(resource, run, card, acquired, heartbeat, expires) VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
        params![resource, run_id, card, now, now.saturating_add(ttl_secs)],
    )?;
    journal(&tx, run_id, "lease", &format!("{resource} acquired by card {card}"))?;
    let out = lease(&tx, resource)?.context("lease vanished")?;
    tx.commit()?;
    Ok(out)
}

fn owned(conn: &Connection, resource: &str, card: i64) -> Result<Lease> {
    let l = lease(conn, resource)?.with_context(|| format!("{resource} is not leased"))?;
    if l.card != card {
        bail!("{resource} is leased by card {}, not {card}", l.card);
    }
    Ok(l)
}

/// Extends a live lease its owner holds.
pub fn heartbeat(conn: &Connection, resource: &str, card: i64, ttl_secs: i64, now: i64) -> Result<Lease> {
    let tx = immediate_tx(conn)?;
    let l = owned(&tx, resource, card)?;
    if l.expires <= now {
        bail!("{resource} expired at {}; acquire it again", l.expires);
    }
    let n = tx.execute(
        "UPDATE run_lease SET heartbeat = ?2, expires = ?3 WHERE resource = ?1 AND card = ?4 AND expires > ?2",
        params![resource, now, now.saturating_add(ttl_secs.max(1)), card],
    )?;
    if n != 1 {
        bail!("{resource} is no longer held unexpired by card {card}");
    }
    let out = lease(&tx, resource)?.context("lease vanished")?;
    tx.commit()?;
    Ok(out)
}

pub fn release_lease(conn: &Connection, resource: &str, card: i64) -> Result<()> {
    let tx = immediate_tx(conn)?;
    let l = owned(&tx, resource, card)?;
    let n = tx.execute("DELETE FROM run_lease WHERE resource = ?1 AND card = ?2", params![resource, card])?;
    if n != 1 {
        bail!("{resource} is no longer held by card {card}");
    }
    journal(&tx, l.run, "lease", &format!("{resource} released by card {card}"))?;
    tx.commit()?;
    Ok(())
}

/// Removes every lease that expired at or before `now`, returning them.
pub fn expire_leases(conn: &Connection, now: i64) -> Result<Vec<Lease>> {
    let tx = immediate_tx(conn)?;
    let gone: Vec<Lease> = {
        let mut st = tx.prepare("SELECT resource, run, card, acquired, heartbeat, expires FROM run_lease WHERE expires <= ?1")?;
        let rows = st.query_map([now], lease_row)?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for l in &gone {
        tx.execute("DELETE FROM run_lease WHERE resource = ?1", [&l.resource])?;
        journal(&tx, l.run, "lease", &format!("{} expired for card {}", l.resource, l.card))?;
    }
    tx.commit()?;
    Ok(gone)
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Assignment {
    pub goal: String,
    /// Paths the card may change; a path ending in `/` covers its folder. Empty means unrestricted.
    pub files: Vec<String>,
    pub acceptance: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Submission {
    pub commit_sha: String,
    pub files: Vec<String>,
    pub summary: String,
    pub submitted_at: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SubmissionRow {
    pub id: i64,
    pub card: i64,
    pub commit_sha: String,
    pub files: Vec<String>,
    pub summary: String,
    pub submitted_at: i64,
}

/// Delegates path rules to [`crate::plans::safe_rel`] and preserves the `Result<&Path>` return,
/// `Component::Normal` check, and error format used by `runs.rs`.
fn safe_rel(rel: &str) -> Result<&Path> {
    let p = Path::new(rel);
    if !crate::plans::safe_rel(rel)
        || p.is_absolute()
        || !p.components().all(|c| matches!(c, Component::Normal(_)))
    {
        bail!("{rel:?} is not a safe relative path");
    }
    Ok(p)
}

/// Gives a card its structured assignment.
pub fn assign(conn: &Connection, run_id: i64, card: i64, a: &Assignment) -> Result<()> {
    if a.goal.trim().is_empty() {
        bail!("An assignment needs a goal");
    }
    for f in &a.files {
        safe_rel(f.trim_end_matches('/'))?;
    }
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    require_active(&r)?;
    task(&tx, run_id, card)?;
    tx.execute(
        "INSERT INTO run_assignment(run, card, goal, files, acceptance, at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(run, card) DO UPDATE SET goal = excluded.goal, files = excluded.files,
             acceptance = excluded.acceptance, at = excluded.at",
        params![run_id, card, a.goal.trim(), serde_json::to_string(&a.files)?, serde_json::to_string(&a.acceptance)?, now_secs()],
    )?;
    tx.commit()?;
    Ok(())
}

pub fn assignment(conn: &Connection, run_id: i64, card: i64) -> Result<Option<Assignment>> {
    let row: Option<(String, String, String)> = conn
        .query_row(
            "SELECT goal, files, acceptance FROM run_assignment WHERE run = ?1 AND card = ?2",
            params![run_id, card],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    match row {
        Some((goal, files, acceptance)) => {
            Ok(Some(Assignment { goal, files: serde_json::from_str(&files)?, acceptance: serde_json::from_str(&acceptance)? }))
        }
        None => Ok(None),
    }
}

/// Records a revision-bound submission against the card's assignment and moves it to review.
pub fn submit(conn: &Connection, run_id: i64, card: i64, s: &Submission) -> Result<i64> {
    council::valid_commit(&s.commit_sha)?;
    if s.summary.trim().is_empty() {
        bail!("A submission needs a summary");
    }
    for f in &s.files {
        safe_rel(f)?;
    }
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    if matches!(r.state, RunState::Stopped | RunState::Archived) {
        bail!("Run {run_id} is {}", r.state.as_str());
    }
    let a = assignment(&tx, run_id, card)?.with_context(|| format!("Card {card} has no assignment"))?;
    for f in &s.files {
        let inside = a.files.is_empty()
            || a.files.iter().any(|allowed| if allowed.ends_with('/') { f.starts_with(allowed.as_str()) } else { f == allowed });
        if !inside {
            bail!("{f} is outside card {card}'s assignment");
        }
    }
    let t = task(&tx, run_id, card)?;
    tx.execute(
        "INSERT INTO run_submission(run, card, commit_sha, files, summary, submitted_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![run_id, card, s.commit_sha, serde_json::to_string(&s.files)?, s.summary.trim(), s.submitted_at],
    )?;
    let id = tx.last_insert_rowid();
    if matches!(t.state.as_str(), "open" | "running" | "interrupted") {
        tx.execute("UPDATE run_task SET state = 'review' WHERE run = ?1 AND card = ?2", params![run_id, card])?;
    }
    journal(&tx, run_id, "submit", &format!("card {card} at {}", &s.commit_sha[..12]))?;
    tx.commit()?;
    Ok(id)
}

pub fn submissions(conn: &Connection, run_id: i64) -> Result<Vec<SubmissionRow>> {
    let mut st =
        conn.prepare("SELECT id, card, commit_sha, files, summary, submitted_at FROM run_submission WHERE run = ?1 ORDER BY id")?;
    let rows = st.query_map([run_id], |r| {
        Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?, r.get::<_, i64>(5)?))
    })?;
    let mut out = Vec::new();
    for row in rows {
        let (id, card, commit_sha, files, summary, submitted_at) = row?;
        out.push(SubmissionRow { id, card, commit_sha, files: serde_json::from_str(&files)?, summary, submitted_at });
    }
    Ok(out)
}

// ---------------------------------------------------------------------------------------------
// Readiness and the integration journal (F112)

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct ReadinessInput {
    pub card: i64,
    pub commit_sha: String,
    /// The working tree at `commit_sha` has no changes.
    pub clean: bool,
    /// Robert's separate push choice; never implied by readiness.
    #[serde(default)]
    pub push: bool,
    #[serde(default)]
    pub caller: Option<i64>,
    pub now: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Readiness {
    pub ready: bool,
    pub blockers: Vec<String>,
    /// True only when ready and Robert asked to push.
    pub push: bool,
    pub council: Option<council::Outcome>,
}

/// The Finish gate. Read-only: it records nothing and approves nothing.
pub fn readiness(conn: &Connection, run_id: i64, input: &ReadinessInput) -> Result<Readiness> {
    let r = run(conn, run_id)?;
    let mut b = Vec::new();
    let sha = input.commit_sha.as_str();
    if council::valid_commit(sha).is_err() {
        b.push(format!("{sha:?} is not a full commit hash"));
    }
    let short = &sha[..sha.len().min(12)];
    if r.state != RunState::Active {
        b.push(format!("run is {}", r.state.as_str()));
    }
    match &r.plan {
        None => b.push("plan not approved".into()),
        Some(plan) if plan.checks.is_empty() => b.push("the plan names no checks: validation is unknown".into()),
        Some(plan) => {
            for name in &plan.checks {
                let latest: Option<bool> = conn
                    .query_row(
                        "SELECT passed FROM run_check WHERE run = ?1 AND card = ?2 AND name = ?3 AND commit_sha = ?4
                         ORDER BY id DESC LIMIT 1",
                        params![run_id, input.card, name, sha],
                        |row| row.get(0),
                    )
                    .optional()?;
                match latest {
                    Some(true) => {}
                    Some(false) => b.push(format!("check {name} failed at {short}")),
                    None => b.push(format!("check {name} has not run at {short}")),
                }
            }
        }
    }
    let mut is_root = false;
    match task(conn, run_id, input.card) {
        Err(e) => b.push(e.to_string()),
        Ok(t) => {
            if t.state == "cancelled" {
                b.push(format!("card {} is cancelled", input.card));
            }
            if t.role == "root" {
                is_root = true;
                let open = cards(
                    conn,
                    "SELECT card FROM run_task WHERE run = ?1 AND role <> 'root' AND state NOT IN ('done','cancelled') ORDER BY card",
                    run_id,
                )?;
                if !open.is_empty() {
                    b.push(format!("{} card(s) of the run still open: {open:?}", open.len()));
                }
            } else {
                let latest: Option<String> = conn
                    .query_row(
                        "SELECT commit_sha FROM run_submission WHERE run = ?1 AND card = ?2 ORDER BY id DESC LIMIT 1",
                        params![run_id, input.card],
                        |row| row.get(0),
                    )
                    .optional()?;
                match latest {
                    None => b.push(format!("card {} has no submission", input.card)),
                    Some(s) if s != sha => b.push(format!("latest submission is {}, not {short}", &s[..s.len().min(12)])),
                    Some(_) => {}
                }
            }
        }
    }
    let own_res = assignment_resource(input.card);
    for l in leases(conn, run_id)? {
        if l.card != input.card
            && l.expires > input.now
            && (is_root || l.resource == own_res || !l.resource.starts_with("assignment:"))
        {
            b.push(format!("card {} still holds lease {}", l.card, l.resource));
        }
    }
    if !input.clean {
        b.push("working tree is not clean".into());
    }
    let pending = pending_ops(conn, run_id)?.len();
    if pending > 0 {
        b.push(format!("{pending} integration operation(s) pending recovery"));
    }
    let council = if council::configured(conn, run_id)? {
        let o = council::reconcile(conn, run_id)?;
        if o.commit_sha.as_deref() != Some(sha) {
            b.push(format!("the council has not reviewed {short}"));
        } else if o.verdict != Some(council::Verdict::Pass) {
            b.push(format!("council verdict is {}", o.verdict.map_or("pending", |v| v.as_str())));
        }
        Some(o)
    } else {
        None
    };
    if input.push && input.caller.is_some() {
        b.push("push is Robert's choice alone".into());
    }
    let ready = b.is_empty();
    Ok(Readiness { ready, push: ready && input.push, blockers: b, council })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Op {
    pub id: i64,
    pub kind: String,
    pub payload: String,
    pub state: String,
    pub started: i64,
    pub ended: Option<i64>,
    pub error: Option<String>,
}

/// Starts a journalled integration operation; only in an active run.
pub fn begin_op(conn: &Connection, run_id: i64, kind: &str, payload: &str) -> Result<i64> {
    if kind.trim().is_empty() {
        bail!("An operation needs a kind");
    }
    let tx = immediate_tx(conn)?;
    let r = run(&tx, run_id)?;
    require_active(&r)?;
    tx.execute(
        "INSERT INTO run_op(run, kind, payload, state, started) VALUES (?1, ?2, ?3, 'pending', ?4)",
        params![run_id, kind, payload, now_secs()],
    )?;
    let id = tx.last_insert_rowid();
    tx.commit()?;
    Ok(id)
}

fn end_op(conn: &Connection, id: i64, state: &str, error: Option<&str>) -> Result<()> {
    let n = conn.execute(
        "UPDATE run_op SET state = ?2, ended = ?3, error = ?4 WHERE id = ?1 AND state = 'pending'",
        params![id, state, now_secs(), error],
    )?;
    if n == 0 {
        bail!("Operation {id} is not pending");
    }
    Ok(())
}

pub fn complete_op(conn: &Connection, id: i64) -> Result<()> {
    end_op(conn, id, "done", None)
}

pub fn fail_op(conn: &Connection, id: i64, error: &str) -> Result<()> {
    end_op(conn, id, "failed", Some(error))
}

pub fn pending_ops(conn: &Connection, run_id: i64) -> Result<Vec<Op>> {
    let mut st = conn.prepare(
        "SELECT id, kind, payload, state, started, ended, error FROM run_op WHERE run = ?1 AND state = 'pending' ORDER BY id",
    )?;
    let rows = st.query_map([run_id], |r| {
        Ok(Op { id: r.get(0)?, kind: r.get(1)?, payload: r.get(2)?, state: r.get(3)?, started: r.get(4)?, ended: r.get(5)?, error: r.get(6)? })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

// ---------------------------------------------------------------------------------------------
// Report (F76) and evidence (F114)

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct RoleMeasure {
    pub role: &'static str,
    pub total: u32,
    pub open: u32,
    pub running: u32,
    pub review: u32,
    pub interrupted: u32,
    pub done: u32,
    pub cancelled: u32,
    pub submissions: u32,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct CheckCounts {
    pub passed: u32,
    pub failed: u32,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RunReport {
    pub run: Run,
    pub tasks: Vec<Task>,
    pub checks: CheckCounts,
    pub leases: Vec<Lease>,
    pub submissions: Vec<SubmissionRow>,
    pub council: Option<council::Outcome>,
    pub roles: Vec<RoleMeasure>,
    pub pending_ops: Vec<Op>,
    pub journal_entries: u32,
}

pub fn role_measures(tasks: &[Task], subs: &[SubmissionRow]) -> Vec<RoleMeasure> {
    ROLES
        .iter()
        .map(|role| {
            let mut m = RoleMeasure { role: role.as_str(), ..Default::default() };
            for t in tasks.iter().filter(|t| t.role == role.as_str()) {
                m.total += 1;
                match t.state.as_str() {
                    "open" => m.open += 1,
                    "running" => m.running += 1,
                    "review" => m.review += 1,
                    "interrupted" => m.interrupted += 1,
                    "done" => m.done += 1,
                    _ => m.cancelled += 1,
                }
                m.submissions += subs.iter().filter(|s| s.card == t.card).count() as u32;
            }
            m
        })
        .collect()
}

pub fn report(conn: &Connection, run_id: i64) -> Result<RunReport> {
    let run = run(conn, run_id)?;
    let tasks = tasks(conn, run_id)?;
    let (passed, failed): (u32, u32) = conn.query_row(
        "SELECT COALESCE(SUM(passed), 0), COALESCE(SUM(1 - passed), 0) FROM run_check WHERE run = ?1",
        [run_id],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    let submissions = submissions(conn, run_id)?;
    let council = if council::configured(conn, run_id)? { Some(council::reconcile(conn, run_id)?) } else { None };
    Ok(RunReport {
        roles: role_measures(&tasks, &submissions),
        checks: CheckCounts { passed, failed },
        leases: leases(conn, run_id)?,
        pending_ops: pending_ops(conn, run_id)?,
        journal_entries: count(conn, "SELECT COUNT(*) FROM run_journal WHERE run = ?1", run_id)?,
        run,
        tasks,
        submissions,
        council,
    })
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Artifact {
    pub path: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EvidenceManifest {
    pub v: u32,
    pub run: Run,
    pub exported_at: i64,
    pub artifacts: Vec<Artifact>,
    pub roles: Vec<RoleMeasure>,
    pub checks: CheckCounts,
    pub submissions: Vec<SubmissionRow>,
    pub council: Option<council::Outcome>,
}

fn resolve_path(p: &Path) -> Result<PathBuf> {
    let abs = if p.is_absolute() { p.to_path_buf() } else { std::env::current_dir()?.join(p) };
    let mut cur = abs.as_path();
    let mut tail = Vec::new();
    while std::fs::symlink_metadata(cur).is_err() {
        if let Some(name) = cur.file_name() {
            tail.push(name.to_os_string());
        }
        match cur.parent() {
            Some(parent) if parent != cur => cur = parent,
            _ => break,
        }
    }
    let mut out = if std::fs::symlink_metadata(cur).is_ok() {
        cur.canonicalize().with_context(|| format!("reading {}", cur.display()))?
    } else {
        cur.to_path_buf()
    };
    for seg in tail.into_iter().rev() {
        if seg == ".." {
            out.pop();
        } else if seg != "." {
            out.push(seg);
        }
    }
    Ok(out)
}

fn path_starts_with(path: &Path, prefix: &Path) -> bool {
    if cfg!(windows) {
        let mut pi = path.components().map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase());
        for pre in prefix.components().map(|c| c.as_os_str().to_string_lossy().to_ascii_lowercase()) {
            if pi.next().as_deref() != Some(pre.as_str()) {
                return false;
            }
        }
        true
    } else {
        path.starts_with(prefix)
    }
}

fn write_new(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .with_context(|| format!("creating {} (refusing to overwrite)", path.display()))?;
    f.write_all(bytes).with_context(|| format!("writing {}", path.display()))
}

/// Copies `source_files` (safe relative paths that must resolve inside `base`, so `..`, absolute
/// paths, internal dirs and symlinks that escape are refused) into `<out_dir>/artifacts/` and
/// writes `<out_dir>/manifest.json`. `out_dir` must not overlap `base`; existing files are never
/// overwritten.
pub fn export_evidence(
    conn: &Connection,
    run_id: i64,
    base: &Path,
    source_files: &[&str],
    out_dir: &Path,
    hash_fn: HashFn,
) -> Result<EvidenceManifest> {
    let rep = report(conn, run_id)?;
    let manifest_path = out_dir.join("manifest.json");
    if manifest_path.exists() {
        bail!("{} already exists; evidence is never overwritten", manifest_path.display());
    }
    let canon_base = base.canonicalize().with_context(|| format!("reading {}", base.display()))?;
    let canon_out = resolve_path(out_dir)?;
    if path_starts_with(&canon_out, &canon_base) || path_starts_with(&canon_base, &canon_out) {
        bail!("out_dir {} overlaps base {}", out_dir.display(), base.display());
    }
    let mut planned: Vec<(String, PathBuf, PathBuf)> = Vec::with_capacity(source_files.len());
    for rel in source_files {
        let p = safe_rel(rel)?;
        let src = base.join(p).canonicalize().with_context(|| format!("reading {rel}"))?;
        if !path_starts_with(&src, &canon_base) {
            bail!("{rel} resolves outside {}", base.display());
        }
        if !src.is_file() {
            bail!("{rel} is not a file");
        }
        let name = p.components().map(|c| c.as_os_str().to_string_lossy()).collect::<Vec<_>>().join("/");
        if planned.iter().any(|(n, _, _)| *n == name) {
            bail!("{name} is listed twice");
        }
        planned.push((name, src, out_dir.join("artifacts").join(p)));
    }
    let mut artifacts = Vec::with_capacity(planned.len());
    for (path, src, dest) in planned {
        let bytes = std::fs::read(&src).with_context(|| format!("reading {}", src.display()))?;
        if let Some(dir) = dest.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        write_new(&dest, &bytes)?;
        artifacts.push(Artifact { path, sha256: hash_fn(&bytes), size: bytes.len() as u64 });
    }
    let manifest = EvidenceManifest {
        v: 1,
        exported_at: now_secs(),
        artifacts,
        roles: rep.roles,
        checks: rep.checks,
        submissions: rep.submissions,
        council: rep.council,
        run: rep.run,
    };
    std::fs::create_dir_all(out_dir).with_context(|| format!("creating {}", out_dir.display()))?;
    write_new(&manifest_path, &serde_json::to_vec_pretty(&manifest)?)?;
    journal(conn, run_id, "evidence", &format!("{} artifacts exported", manifest.artifacts.len()))?;
    Ok(manifest)
}
