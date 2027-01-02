//! Append-only SQLite WAL event store matching `hub.py` and `RUST-REWRITE-SPEC.md` §5.1.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use crate::longhorizen_core::canonical_json::canonical_py_json;
use crate::longhorizen_core::ledger::{EventRecord, parse_rfc3339_epoch_secs, project_attempts};
use crate::longhorizen_core::normalize::{
    normalize_effort, normalize_family_lossy, normalize_model, normalize_setting,
};
use crate::longhorizen_core::types::{AttemptState, Cohort, EventSeq, MilliSeconds, Verdict};
use crate::longhorizen_core::util::JsonExt;
use rusqlite::{Connection, OpenFlags, OptionalExtension, params};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

use crate::longhorizen_store::util::{home_dir, now_unix_secs};

/// Projects excluded from cross-project live history and catalog snapshots.
pub const STUDY_PROJECTS: [&str; 3] = ["study-delivery", "roadmap", "card-study"];
/// Default SQLite busy timeout in milliseconds.
pub const BUSY_TIMEOUT_MS: u64 = 15_000;

const EVENTS_SCHEMA_SQL: &str = "
PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL;
PRAGMA temp_store=MEMORY;
PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS events (
    seq INTEGER PRIMARY KEY, project TEXT NOT NULL, task TEXT NOT NULL, kind TEXT NOT NULL,
    actor TEXT NOT NULL, received TEXT NOT NULL, request TEXT NOT NULL, payload TEXT NOT NULL,
    UNIQUE(project, request)
);
CREATE INDEX IF NOT EXISTS task_events ON events(project,task,seq);
CREATE INDEX IF NOT EXISTS events_project_seq ON events(project,seq);
CREATE INDEX IF NOT EXISTS events_kind_seq ON events(kind,seq);
CREATE TABLE IF NOT EXISTS ingested_receipts (
    filename TEXT PRIMARY KEY, mtime_ns INTEGER NOT NULL, size INTEGER NOT NULL
);
";

const CLASS_FIELDS: &[&str] = &[
    "family", "operation", "complexity", "difficulty", "tags", "acceptance",
    "role", "sources", "risk", "objective", "split", "input_digest", "source_group", "call",
];

fn allowed_ref_kinds(kind: &str) -> Option<&'static [&'static str]> {
    match kind {
        "note" | "submit" | "checkpoint" | "recover" => Some(&["start", "retry"]),
        "review" | "review_begin" => Some(&["submit", "recover"]),
        "correct" | "retry" => Some(&["review", "correct"]),
        _ => None,
    }
}

/// Optional fields recognized by `hub.py` event recording.
pub const OPTIONAL_FIELDS: &[&str] = &[
    "objective", "role", "sources", "risk", "procedure", "review_by", "input_digest",
    "source_group", "inferred_family", "inferred_operation", "inferred_complexity",
    "inferred_difficulty", "inferred_sources", "override_reason", "fresh", "wait_seconds",
    "timer", "review_seconds", "critical", "reopened", "clarifications", "rubric",
    "reversible", "tools", "constraints_lost", "repeated_reads", "duplicate_work",
    "new_defects", "resume_seconds",
];

/// SQLite connection wrapper managing the LongHoriZen append-only event ledger.
pub struct HubDb {
    conn: Connection,
    path: Option<PathBuf>,
}

/// RAII transaction guard executing `BEGIN IMMEDIATE` and rolling back on drop unless committed.
#[must_use = "call commit() to persist transaction changes or rollback() explicitly"]
pub struct TxGuard<'a> {
    conn: &'a Connection,
    committed: bool,
}

impl<'a> TxGuard<'a> {
    /// Begins an immediate write transaction on `conn`.
    pub fn begin(conn: &'a Connection) -> Result<Self> {
        conn.execute_batch("BEGIN IMMEDIATE").context("failed to begin IMMEDIATE transaction")?;
        Ok(Self { conn, committed: false })
    }
    /// Returns the underlying SQLite connection reference.
    pub fn conn(&self) -> &Connection { self.conn }
    /// Commits the transaction.
    pub fn commit(mut self) -> Result<()> {
        self.conn.execute_batch("COMMIT").context("failed to commit transaction")?;
        self.committed = true;
        Ok(())
    }
    /// Explicitly rolls back the transaction.
    pub fn rollback(mut self) -> Result<()> {
        self.committed = true;
        self.conn.execute_batch("ROLLBACK").context("failed to rollback transaction")
    }
}

impl Drop for TxGuard<'_> {
    fn drop(&mut self) {
        if !self.committed && !self.conn.is_autocommit() { let _ = self.conn.execute_batch("ROLLBACK"); }
    }
}

impl HubDb {
    /// Opens or creates the SQLite ledger at `path` with WAL mode, `busy_timeout=15000`, and schema DDL.
    pub fn open(path: &Path) -> Result<Self> {
        #[cfg(unix)]
        if let Ok(m) = std::fs::symlink_metadata(path) {
            anyhow::ensure!(!m.file_type().is_symlink(), "refusing symlinked database {}", path.display());
        }
        #[cfg(unix)]
        for ext in ["-wal", "-shm"] {
            let side = std::ffi::OsString::from(format!("{}{ext}", path.as_os_str().to_string_lossy()));
            if let Ok(m) = std::fs::symlink_metadata(&side) {
                anyhow::ensure!(!m.file_type().is_symlink(), "refusing symlinked sidecar {:?}", side);
            }
        }
        if let Some(p) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            let mut builder = std::fs::DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::DirBuilderExt;
                builder.mode(0o700);
            }
            builder.create(p).with_context(|| format!("failed to create {}", p.display()))?;
        }
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        #[cfg(unix)]
        {
            flags |= OpenFlags::SQLITE_OPEN_NOFOLLOW;
        }
        let conn = Connection::open_with_flags(path, flags)
            .with_context(|| format!("failed to open {}", path.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;
        conn.execute_batch("PRAGMA trusted_schema = OFF;").context("failed to harden SQLite schema trust")?;
        conn.execute_batch(EVENTS_SCHEMA_SQL).context("failed to initialize events schema")?;
        Ok(Self { conn, path: Some(path.to_path_buf()) })
    }

    /// Opens an existing SQLite ledger in read-only mode with `busy_timeout=15000`.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        #[cfg(unix)]
        if let Ok(m) = std::fs::symlink_metadata(path) {
            anyhow::ensure!(!m.file_type().is_symlink(), "refusing symlinked database {}", path.display());
        }
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        #[cfg(unix)]
        {
            flags |= OpenFlags::SQLITE_OPEN_NOFOLLOW;
        }
        let conn = Connection::open_with_flags(path, flags)
            .with_context(|| format!("failed to open read-only {}", path.display()))?;
        conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;
        let _ = conn.execute_batch("PRAGMA trusted_schema = OFF; PRAGMA temp_store=MEMORY;");
        Ok(Self { conn, path: Some(path.to_path_buf()) })
    }

    /// Opens an in-memory SQLite ledger initialized with the exact `events` schema.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("failed to open in-memory database")?;
        conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;
        conn.execute_batch(EVENTS_SCHEMA_SQL).context("failed to initialize events schema")?;
        Ok(Self { conn, path: None })
    }

    /// Returns a reference to the underlying [`Connection`].
    pub fn conn(&self) -> &Connection { &self.conn }
    /// Returns the filesystem path of this database, if backed by a file.
    pub fn path(&self) -> Option<&Path> { self.path.as_deref() }
    /// Starts a `BEGIN IMMEDIATE` write transaction guard.
    pub fn transaction(&self) -> Result<TxGuard<'_>> { TxGuard::begin(&self.conn) }
    /// Returns `true` if a transaction is currently active on this connection.
    pub fn in_transaction(&self) -> bool { !self.conn.is_autocommit() }

    /// Returns `true` if this database resolves to the same path as `default_db`.
    pub fn is_default_db_at(&self, default_db: &Path) -> bool {
        let Some(ref p) = self.path else { return false; };
        std::fs::canonicalize(p).unwrap_or_else(|_| p.clone())
            == std::fs::canonicalize(default_db).unwrap_or_else(|_| default_db.to_path_buf())
    }

    /// Returns `true` if this database is the default `~/.longhorizen/research.sqlite3`.
    pub fn is_default_db(&self) -> bool {
        default_db_path().is_some_and(|def| self.is_default_db_at(&def))
    }

    /// Returns `true` if a table named `name` exists in `sqlite_master`.
    pub fn has_table(&self, name: &str) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1")?
            .query_row(params![name], |r| r.get::<_, i64>(0))
            .optional()?
            .is_some())
    }

    /// Returns `true` if at least one non-study event exists in `events` (O(1) check).
    pub fn has_live_events(&self) -> Result<bool> {
        Ok(self
            .conn
            .prepare_cached("SELECT 1 FROM events WHERE project NOT IN (?1,?2,?3) LIMIT 1")?
            .query_row(params![STUDY_PROJECTS[0], STUDY_PROJECTS[1], STUDY_PROJECTS[2]], |r| r.get::<_, i64>(0))
            .optional()?
            .is_some())
    }

    /// Returns the maximum event `seq` across non-study projects, or `None` when empty.
    pub fn latest_live_seq(&self) -> Result<Option<i64>> {
        Ok(self
            .conn
            .prepare_cached("SELECT MAX(seq) FROM events WHERE project NOT IN (?1,?2,?3)")?
            .query_row(params![STUDY_PROJECTS[0], STUDY_PROJECTS[1], STUDY_PROJECTS[2]], |r| r.get(0))?)
    }

    /// Returns `(project, task, kind)` for event `seq`, if present.
    pub fn find_event_meta(&self, seq: i64) -> Result<Option<(String, String, String)>> {
        Ok(self
            .conn
            .prepare_cached("SELECT project, task, kind FROM events WHERE seq=?1")?
            .query_row(params![seq], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .optional()?)
    }

    /// Fetches history across all projects (including study projects) ordered by `seq`.
    pub fn all_history(&self) -> Result<Vec<EventRecord>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT seq, project, task, kind, actor, received, request, payload FROM events ORDER BY seq",
        )?;
        let mut out = Vec::new();
        for row in stmt.query_map([], row_to_event)? { out.push(row?); }
        Ok(out)
    }

    /// Returns the maximum event `seq` for `project`, or `0` when empty.
    pub fn latest(&self, project: &str) -> Result<i64> {
        Ok(self
            .conn
            .prepare_cached("SELECT COALESCE(MAX(seq),0) FROM events WHERE project=?1")?
            .query_row(params![project], |r| r.get(0))?)
    }

    /// Fetches ordered events for `project`, optionally filtered by `task` and `through`.
    pub fn history(&self, project: &str, task: Option<&str>, through: Option<i64>) -> Result<Vec<EventRecord>> {
        query_events(&self.conn, project, task, through)
    }

    /// Fetches project history up to `through`, failing if `through` does not match an event seq.
    pub fn history_at(&self, project: &str, through: Option<i64>, msg: &str) -> Result<Vec<EventRecord>> {
        let events = self.history(project, None, through)?;
        if through.is_some_and(|th| th != 0 && events.last().is_none_or(|e| e.seq.get() != th)) {
            bail!("{msg}");
        }
        Ok(events)
    }

    /// Fetches live history across all non-study projects, prefixing non-`longhorizen` tasks
    /// and lossily normalizing family/model/effort fields matching `hub.py:all_live_history`.
    pub fn all_live_history(&self) -> Result<Vec<EventRecord>> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT seq, project, task, kind, actor, received, request, payload \
             FROM events WHERE project NOT IN (?1, ?2, ?3) ORDER BY seq",
        )?;
        let mut out = Vec::new();
        for row in stmt.query_map(params![STUDY_PROJECTS[0], STUDY_PROJECTS[1], STUDY_PROJECTS[2]], row_to_event)? {
            let mut ev = row?;
            if ev.project != "longhorizen" { ev.task = format!("{}/{}", ev.project, ev.task); }
            if let Some(obj) = ev.data.as_object_mut() {
                if let Some(fam) = obj.opt_str("family").map(normalize_family_lossy) {
                    obj.insert("family".into(), Value::String(fam));
                }
                match (obj.opt_str("model").map(str::to_owned), obj.opt_str("effort").map(str::to_owned)) {
                    (Some(m), Some(e)) => {
                        let (nm, ne) = normalize_setting(&m, &e);
                        obj.insert("model".into(), Value::String(nm));
                        obj.insert("effort".into(), Value::String(ne));
                    }
                    (Some(m), None) => { obj.insert("model".into(), Value::String(normalize_model(&m))); }
                    (None, Some(e)) => { obj.insert("effort".into(), Value::String(normalize_effort(&e))); }
                    (None, None) => {}
                }
            }
            out.push(ev);
        }
        Ok(out)
    }

    /// Loads a single event receipt for `project` and `seq`, verifying `kind` is in `kinds`.
    pub fn receipt(&self, project: &str, seq: i64, kinds: &[&str]) -> Result<EventRecord> {
        let Some(ev) = self
            .conn
            .prepare_cached("SELECT seq, project, task, kind, actor, received, request, payload FROM events WHERE project=?1 AND seq=?2")?
            .query_row(params![project, seq], row_to_event)
            .optional()?
        else {
            bail!("expected a {} receipt in project '{project}'", kinds.join(" or "));
        };
        if !kinds.contains(&ev.kind.as_str()) {
            bail!("expected a {} receipt in project '{project}', got '{}'", kinds.join(" or "), ev.kind);
        }
        Ok(ev)
    }

    /// Looks up an event by `(project, request)` idempotency key.
    pub fn find_by_request(&self, project: &str, request: &str) -> Result<Option<EventRecord>> {
        Ok(self
            .conn
            .prepare_cached("SELECT seq, project, task, kind, actor, received, request, payload FROM events WHERE project=?1 AND request=?2")?
            .query_row(params![project, request], row_to_event)
            .optional()?)
    }

    /// Appends a raw event row serialized with Python-compatible canonical JSON.
    pub fn append(&self, project: &str, task: &str, actor: &str, request_key: &str, kind: &str, data: &Value) -> Result<i64> {
        let payload = canonical_py_json(data).map_err(|e| anyhow!("canonical JSON encoding failed: {e}"))?;
        self.conn
            .prepare_cached("INSERT INTO events(project,task,actor,request,kind,payload,received) VALUES (?1,?2,?3,?4,?5,?6,?7)")?
            .execute(params![project, task, actor, request_key, kind, payload, now_rfc3339()?])?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Validates and records an event with full lifecycle parity with `hub.py:record`.
    pub fn record(&self, project: &str, actor: &str, request_key: &str, kind: &str, data: &Value) -> Result<i64> {
        if !data.is_object() { bail!("event payload must be a JSON object"); }
        let encoded = canonical_py_json(data).map_err(|e| anyhow!("canonical JSON encoding failed: {e}"))?;
        let started_tx = (!self.in_transaction()).then(|| TxGuard::begin(&self.conn)).transpose()?;
        let seq = self.record_inner(project, actor, request_key, kind, &encoded, data)?;
        if let Some(tx) = started_tx { tx.commit()?; }
        Ok(seq)
    }

    fn record_inner(&self, project: &str, actor: &str, request_key: &str, kind: &str, encoded: &str, data: &Value) -> Result<i64> {
        let obj = data.as_object().ok_or_else(|| anyhow!("event payload must be a JSON object"))?;
        if let Some((seq, p_kind, p_actor, p_payload)) = self
            .conn
            .prepare_cached("SELECT seq, kind, actor, payload FROM events WHERE project=?1 AND request=?2")?
            .query_row(params![project, request_key], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, String>(3)?)))
            .optional()?
        {
            if p_kind == kind && p_actor == actor && p_payload == encoded { return Ok(seq); }
            bail!("request key already used for a different event");
        }

        let task = if kind == "start" {
            let t = obj.opt_str("task").ok_or_else(|| anyhow!("start event missing task string"))?;
            let exists: Option<i64> = self
                .conn
                .prepare_cached("SELECT 1 FROM events WHERE project=?1 AND task=?2 LIMIT 1")?
                .query_row(params![project, t], |r| r.get(0))
                .optional()?;
            if t.starts_with("legacy/") || exists.is_some() { bail!("choose a new task name or retry the previous review"); }
            t.to_string()
        } else {
            let allowed = allowed_ref_kinds(kind).ok_or_else(|| anyhow!("unsupported event kind '{kind}'"))?;
            let ref_seq = obj.i64("ref").ok_or_else(|| anyhow!("event '{kind}' missing integer ref"))?;
            let task = self.receipt(project, ref_seq, allowed)?.task;
            let events = self.history(project, Some(&task), None)?;
            let meta = project_raw_attempts(&events)?;
            let cur = meta.last().ok_or_else(|| anyhow!("task '{task}' has no projected attempts"))?;
            match kind {
                "checkpoint" => {
                    if cur.attempt != ref_seq || cur.worker.as_deref() != Some(actor) { bail!("only the current worker can write a checkpoint"); }
                    for f in ["progress", "constraints", "next_step"] {
                        let txt = obj.opt_str(f).ok_or_else(|| anyhow!("checkpoint missing '{f}'"))?;
                        if txt.chars().count() > 400 { bail!("keep each checkpoint field within 400 characters"); }
                    }
                }
                "note" => if let Some(sup) = obj.i64("supersedes") {
                    if self.receipt(project, sup, &["note"])?.data.i64("ref") != Some(ref_seq) {
                        bail!("replacement note must concern the same attempt");
                    }
                    if events.iter().any(|e| e.kind == "note" && e.data.i64("supersedes") == Some(sup)) {
                        bail!("note already revised; refresh the history");
                    }
                },
                "submit" | "recover" => {
                    if cur.attempt != ref_seq || cur.state != AttemptState::Working { bail!("attempt is no longer open"); }
                    if kind == "recover" {
                        let st = parse_rfc3339_epoch_secs(&cur.started).ok_or_else(|| anyhow!("attempt started timestamp invalid"))?;
                        if cur.call().is_none() || now_unix_secs().saturating_sub(st) < 600 || !obj.bool("interrupted") {
                            bail!("only an expired research claim can be recovered");
                        }
                    } else if cur.worker.as_deref() != Some(actor) {
                        bail!("the originating worker must submit the answer");
                    }
                }
                "retry" => {
                    let first = meta.first().ok_or_else(|| anyhow!("missing start attempt"))?;
                    if first.separate_workers && first.worker.as_deref() != Some(actor) { bail!("only the assigned worker can retry this side"); }
                    if first.pilot_version().is_some() && !obj.contains_key("pilot_request") { bail!("pilot retries must reserve capacity through the hub"); }
                    if cur.review != Some(ref_seq) || cur.is_accepted() { bail!("retry requires the latest non-passing review"); }
                    if cur.verdict == Some(Verdict::Environment)
                        && (obj.opt_str("model") != Some(cur.model.as_str()) || obj.opt_str("effort") != Some(cur.effort.as_str()))
                    {
                        bail!("retry an interruption at the same setting");
                    }
                }
                "review" | "review_begin" | "correct" => {
                    let att = meta
                        .iter()
                        .find(|a| if kind == "correct" { a.review == Some(ref_seq) } else { a.submission == Some(ref_seq) })
                        .ok_or_else(|| anyhow!("review is stale or already recorded"))?;
                    if kind != "correct" && att.state != AttemptState::Pending { bail!("review is stale or already recorded"); }
                    if att.worker.as_deref() == Some(actor) { bail!("a different session must review the answer"); }
                    if meta.first().is_some_and(|f| f.separate_workers) {
                        let all_meta = project_raw_attempts(&self.history(project, None, None)?)?;
                        if let Some(hold) = crate::longhorizen_store::governance_store::review_hold_raw(&all_meta, att, actor) { bail!("{hold}"); }
                    }
                    if let Some(tid) = obj.i64("timer") {
                        let tm = self.receipt(project, tid, &["review_begin"])?;
                        if kind != "review" || obj.get("review_seconds").is_some_and(|v| !v.is_null()) || tm.actor != actor || tm.data.i64("ref") != Some(ref_seq) {
                            bail!("use this session's timer for the same submission");
                        }
                    }
                    if kind != "review_begin" && att.interrupted && obj.opt_str("verdict") != Some("environment") {
                        bail!("an interrupted batch requires an environment review");
                    }
                    if kind == "correct" && obj.opt_str("reason").is_none_or(|s| s.trim().is_empty()) { bail!("correction needs a reason"); }
                }
                _ => bail!("unsupported event kind '{kind}'"),
            }
            task
        };

        if let Some(reuse_seq) = obj.i64("reuse") { self.receipt(project, reuse_seq, &["note"])?; }
        let seq = self.append(project, &task, actor, request_key, kind, data)?;
        if matches!(kind, "submit" | "review" | "correct" | "retry") && self.has_table("policy_history")? {
            let _ = crate::longhorizen_store::governance_store::pilot_check_conn(&self.conn, project, actor)?;
        }
        Ok(seq)
    }

    /// Computes pending submission view matching `hub.py:_pending`.
    pub fn pending_view(&self, project: &str, actor: Option<&str>, live: bool, all_projects: bool, series: Option<&str>) -> Result<Value> {
        if all_projects || live {
            if all_projects && !live { bail!("use all_projects with live"); }
            let (mut waiting, mut counts) = (Vec::<(Option<String>, RawAttemptMeta)>::new(), Map::new());
            if all_projects {
                let mut by_proj: BTreeMap<String, Vec<EventRecord>> = BTreeMap::new();
                for ev in self.all_live_history()? { by_proj.entry(ev.project.clone()).or_default().push(ev); }
                for (proj, pev) in by_proj {
                    let pw = collect_live_pending(project_raw_attempts(&pev)?);
                    if !pw.is_empty() {
                        counts.insert(proj.clone(), json!(pw.len()));
                        waiting.extend(pw.into_iter().map(|a| (Some(proj.clone()), a)));
                    }
                }
            } else {
                waiting.extend(collect_live_pending(project_raw_attempts(&self.history(project, None, None)?)?).into_iter().map(|a| (None, a)));
            }
            let avail: Vec<_> = waiting.iter().filter(|x| actor != x.1.worker.as_deref()).collect();
            let mut res = json!({ "pending": waiting.len(), "own_excluded": waiting.len().saturating_sub(avail.len()), "session_known": actor.is_some() });
            if let Some(obj) = res.as_object_mut() {
                if all_projects { obj.insert("by_project".into(), Value::Object(counts)); }
                if let Some((proj_opt, a)) = avail.iter().copied().min_by_key(|x| x.1.submission.unwrap_or(i64::MAX)) {
                    if let Some(proj) = proj_opt {
                        let prefix = format!("{proj}/");
                        obj.insert("project".into(), json!(proj));
                        obj.insert("task".into(), json!(a.task.strip_prefix(&prefix).unwrap_or(&a.task)));
                    }
                    insert_pending_fields(obj, a);
                }
            }
            return Ok(res);
        }

        let meta = project_raw_attempts(&self.history(project, None, None)?)?;
        if let Some(series_name) = series {
            let enrolled: BTreeSet<&str> = meta.iter().filter(|a| a.series() == Some(series_name)).map(|a| a.task.as_str()).collect();
            if enrolled.is_empty() { bail!("no registered objectives in series '{series_name}'"); }
            let rows: Vec<&RawAttemptMeta> = meta.iter().filter(|a| enrolled.contains(a.task.as_str())).collect();
            let waiting: Vec<&RawAttemptMeta> = rows.iter().copied().filter(|a| a.state == AttemptState::Pending).collect();
            let mut res = json!({
                "pending": waiting.len(),
                "working": rows.iter().filter(|a| a.state == AttemptState::Working).count(),
                "session_known": actor.is_some(),
            });
            let elig: Vec<&RawAttemptMeta> = if rows.iter().any(|a| a.separate_workers) {
                let held_actor = actor.unwrap_or("");
                let e: Vec<_> = waiting.iter().copied().filter(|a| crate::longhorizen_store::governance_store::review_hold_raw(&meta, a, held_actor).is_none()).collect();
                if let Some(obj) = res.as_object_mut() {
                    obj.insert("awaiting_pickup".into(), json!(rows.iter().filter(|a| a.separate_workers && a.claim.is_none()).count()));
                    obj.insert("held".into(), json!(waiting.len().saturating_sub(e.len())));
                }
                e
            } else {
                let e: Vec<_> = waiting.iter().copied().filter(|a| actor != a.worker.as_deref()).collect();
                if let Some(obj) = res.as_object_mut() {
                    obj.insert("own_excluded".into(), json!(waiting.len().saturating_sub(e.len())));
                }
                e
            };
            let next = elig.iter().min_by_key(|a| a.submission.unwrap_or(i64::MAX));
            if let (Some(a), Some(obj)) = (next, res.as_object_mut()) {
                insert_pending_fields(obj, a);
                obj.insert("objective".into(), json!(a.objective()));
            }
            return Ok(res);
        }

        let waiting: Vec<&RawAttemptMeta> = meta.iter().filter(|a| a.call().is_some() && a.state == AttemptState::Pending).collect();
        match waiting.iter().min_by_key(|a| a.submission.unwrap_or(i64::MAX)) {
            None => Ok(json!({ "pending": 0 })),
            Some(f) => Ok(json!({
                "pending": waiting.len(), "task": f.task, "submission": f.submission,
                "acceptance": f.acceptance(), "result": f.result, "interrupted": f.interrupted,
            })),
        }
    }

    /// Computes a worker's resume view matching `hub.py:resume`.
    pub fn resume_view(&self, project: &str, actor: &str, attempt: Option<i64>, after: i64, through: Option<i64>) -> Result<Value> {
        let events = self.history_at(project, through, "use a resume cutoff from this project")?;
        if after != 0 && !events.iter().any(|e| e.seq.get() == after) { bail!("use a prior receipt from this project"); }
        let mut by_task: BTreeMap<String, Vec<RawAttemptMeta>> = BTreeMap::new();
        for row in project_raw_attempts(&events)?.into_iter().filter(|r| r.cohort == Cohort::Live) {
            by_task.entry(row.task.clone()).or_default().push(row);
        }
        let own: Vec<&Vec<RawAttemptMeta>> = by_task.values().filter(|h| h.last().is_some_and(|a| a.worker.as_deref() == Some(actor))).collect();
        let mut opened: Vec<_> = own.iter().copied().filter(|h| h.last().is_some_and(|a| a.state == AttemptState::Working)).collect();
        if let Some(t) = attempt {
            opened.retain(|h| h.last().is_some_and(|a| a.attempt == t));
            if opened.is_empty() { bail!("select a current assignment held by this worker"); }
        }
        let mut res = json!({
            "through": events.last().map_or(0, |e| e.seq.get()),
            "working": opened.len(),
            "pending": own.iter().filter(|h| h.last().is_some_and(|a| a.state == AttemptState::Pending)).count(),
            "unresolved": own.iter().filter(|h| h.last().is_some_and(|a| a.state == AttemptState::Reviewed && !a.is_accepted())).count(),
        });
        let Some(obj) = res.as_object_mut() else { return Ok(res); };
        if opened.is_empty() {
            obj.insert("status".into(), json!(if events.is_empty() { "unknown" } else { "no open work" }));
            return Ok(res);
        }
        if opened.len() > 1 {
            obj.insert("status".into(), json!("choose --attempt"));
            obj.insert("choices".into(), Value::Array(opened.iter().filter_map(|h| h.last().map(|a| json!({ "task": a.task, "attempt": a.attempt }))).collect()));
            return Ok(res);
        }
        let rows = opened[0];
        let Some(row) = rows.last() else { return Ok(res); };
        obj.insert("task".into(), json!(row.task));
        obj.insert("attempt".into(), json!(row.attempt));
        if after != 0 && !events.iter().any(|e| e.seq.get() > after && e.task == row.task) {
            obj.insert("status".into(), json!("unchanged"));
            return Ok(res);
        }
        for (k, v) in [
            ("status", json!("working")), ("acceptance", json!(row.acceptance())), ("method", json!(row.method())),
            ("model", json!(row.model)), ("effort", json!(row.effort)), ("profile", json!(row.profile())),
        ] {
            obj.insert(k.into(), v);
        }
        if let Some(o) = row.objective() { obj.insert("objective".into(), json!(o)); }
        if let Some(cp) = rows.iter().rev().find_map(|a| a.checkpoint.as_ref()) {
            let mut cp_obj = json!({ "seq": cp.seq, "ref": cp.attempt_ref, "progress": cp.progress, "constraints": cp.constraints, "next_step": cp.next_step });
            if cp.attempt_ref != row.attempt {
                if let Some(m) = cp_obj.as_object_mut() { m.insert("prior_attempt".into(), json!(true)); }
            }
            obj.insert("checkpoint".into(), cp_obj);
        }
        if let Some(fb) = row.feedback() { obj.insert("feedback".into(), json!(fb)); }
        let notes: Vec<i64> = rows.iter().flat_map(|a| a.notes.iter().copied()).filter(|&s| s > after).collect();
        if let Some(&max_note) = notes.iter().max() {
            obj.insert("note_events".into(), json!(notes.len()));
            obj.insert("latest_note".into(), json!(max_note));
        }
        Ok(res)
    }

    /// Returns a pure `crate::longhorizen_core::ledger::Attempt` projection for `events`.
    pub fn project_core_attempts(events: &[EventRecord]) -> Result<Vec<crate::longhorizen_core::ledger::Attempt>> {
        project_attempts(events).map_err(|e| anyhow!("{e}"))
    }
}

fn collect_live_pending(meta: Vec<RawAttemptMeta>) -> Vec<RawAttemptMeta> {
    let paired: BTreeSet<String> = meta.iter().filter(|a| a.series().is_some()).map(|a| a.task.clone()).collect();
    meta.into_iter().filter(|a| a.cohort == Cohort::Live && !paired.contains(&a.task) && a.state == AttemptState::Pending).collect()
}

fn insert_pending_fields(obj: &mut Map<String, Value>, a: &RawAttemptMeta) {
    obj.insert("submission".into(), json!(a.submission));
    obj.insert("acceptance".into(), json!(a.acceptance()));
    obj.insert("result".into(), json!(a.result));
}

/// Shared prepared-cached event query used by [`HubDb::history`] and `governance_store`.
pub(crate) fn query_events(conn: &Connection, project: &str, task: Option<&str>, through: Option<i64>) -> Result<Vec<EventRecord>> {
    const Q_ALL: &str = "SELECT seq, project, task, kind, actor, received, request, payload FROM events WHERE project=?1 ORDER BY seq";
    const Q_TASK: &str = "SELECT seq, project, task, kind, actor, received, request, payload FROM events WHERE project=?1 AND task=?2 ORDER BY seq";
    const Q_THRU: &str = "SELECT seq, project, task, kind, actor, received, request, payload FROM events WHERE project=?1 AND seq<=?2 ORDER BY seq";
    const Q_BOTH: &str = "SELECT seq, project, task, kind, actor, received, request, payload FROM events WHERE project=?1 AND task=?2 AND seq<=?3 ORDER BY seq";
    let (sql, args): (&str, Vec<rusqlite::types::Value>) = match (task, through) {
        (None, None) => (Q_ALL, vec![project.to_string().into()]),
        (Some(t), None) => (Q_TASK, vec![project.to_string().into(), t.to_string().into()]),
        (None, Some(th)) => (Q_THRU, vec![project.to_string().into(), th.into()]),
        (Some(t), Some(th)) => (Q_BOTH, vec![project.to_string().into(), t.to_string().into(), th.into()]),
    };
    let mut stmt = conn.prepare_cached(sql)?;
    let mut out = Vec::new();
    for r in stmt.query_map(rusqlite::params_from_iter(args), row_to_event)? { out.push(r?); }
    Ok(out)
}

/// Resolves the effective session actor from environment variables or the explicit `session`.
pub fn session_actor(session: Option<&str>) -> Option<String> {
    for (var, prefix) in [("ENTOMATICAL_TASK", "card"), ("ENTOMATICA_TASK", "entomatica")] {
        if let Some(val) = std::env::var(var).ok().filter(|v| !v.trim().is_empty()) {
            return Some(format!("{prefix}/{}", val.trim()));
        }
    }
    session.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Returns the default `~/.longhorizen` directory (honoring `USERPROFILE` or `HOME`).
pub fn default_horizon_dir() -> Option<PathBuf> { home_dir().map(|h| h.join(".longhorizen")) }
/// Returns the default `~/.longhorizen/research.sqlite3` database path.
pub fn default_db_path() -> Option<PathBuf> { default_horizon_dir().map(|d| d.join("research.sqlite3")) }
/// Returns the current UTC timestamp formatted as RFC 3339.
pub fn now_rfc3339() -> Result<String> {
    OffsetDateTime::now_utc().format(&Rfc3339).context("failed to format current UTC time as RFC 3339")
}

fn row_to_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<EventRecord> {
    let seq = EventSeq::new(row.get::<_, i64>(0)?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Integer, Box::new(e))
    })?;
    let data: Value = serde_json::from_str(&row.get::<_, String>(7)?).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(EventRecord {
        seq, project: row.get(1)?, task: row.get(2)?, kind: row.get(3)?,
        actor: row.get(4)?, received_iso: row.get(5)?, request: row.get(6)?, data,
    })
}

/// Raw checkpoint attached to an attempt.
#[derive(Debug, Clone)]
pub(crate) struct RawCheckpoint {
    pub seq: i64, pub attempt_ref: i64, pub progress: String, pub constraints: String, pub next_step: String,
}

/// Lean projected attempt view storing mutable lifecycle fields while reading immutable fields from `extra`.
#[derive(Debug, Clone)]
pub(crate) struct RawAttemptMeta {
    pub attempt: i64, pub task: String, pub cohort: Cohort, pub state: AttemptState,
    pub started: String, pub reviewed_epoch: Option<i64>,
    pub registrar: Option<String>, pub worker: Option<String>, pub reviewer: Option<String>,
    pub released_workers: Vec<String>, pub separate_workers: bool, pub is_import: bool,
    pub claim: Option<i64>, pub release: Option<i64>, pub submission: Option<i64>, pub review: Option<i64>,
    pub interrupted: bool, pub critical: Option<bool>, pub reopened: Option<bool>,
    pub verdict: Option<Verdict>, pub defect: Option<String>, pub evidence: Option<String>, pub result: Option<String>,
    pub model: String, pub effort: String, pub tokens: Option<u64>, pub fresh: Option<u64>,
    pub seconds_val: Option<Value>, pub review_seconds_val: Option<Value>, pub review_timer: Option<i64>,
    pub notes: Vec<i64>, pub checkpoint: Option<RawCheckpoint>, pub extra: Map<String, Value>,
}

impl RawAttemptMeta {
    fn live_extra(&self) -> Option<&Map<String, Value>> { (!self.is_import).then_some(&self.extra) }
    pub fn is_accepted(&self) -> bool { self.verdict == Some(Verdict::Pass) && !self.critical.unwrap_or(false) && !self.reopened.unwrap_or(false) }
    pub fn is_holdout(&self) -> bool { self.tags().iter().any(|t| t == "holdout") || self.extra.opt_str("split") == Some("holdout") }
    pub fn family(&self) -> &str { self.extra.opt_str("family").unwrap_or("general") }
    pub fn operation(&self) -> Option<&str> { self.extra.opt_str("operation") }
    pub fn complexity(&self) -> u8 { self.extra.u64("complexity").and_then(|v| u8::try_from(v).ok()).unwrap_or(0) }
    pub fn difficulty(&self) -> u8 { self.extra.u64("difficulty").and_then(|v| u8::try_from(v).ok()).unwrap_or(0) }
    pub fn role(&self) -> &str { self.extra.opt_str("role").unwrap_or("unknown") }
    pub fn sources(&self) -> &str { self.extra.opt_str("sources").unwrap_or("unknown") }
    pub fn risk(&self) -> &str { self.extra.opt_str("risk").unwrap_or("unknown") }
    pub fn profile(&self) -> &str { self.extra.opt_str("profile").unwrap_or("unknown") }
    pub fn acceptance(&self) -> Option<&str> { self.extra.opt_str("acceptance") }
    pub fn method(&self) -> Option<&str> { self.extra.opt_str("method") }
    pub fn objective(&self) -> Option<&str> { self.extra.opt_str("objective") }
    pub fn input_digest(&self) -> Option<&str> { self.extra.opt_str("input_digest") }
    pub fn source_group(&self) -> Option<&str> { self.extra.opt_str("source_group") }
    pub fn tags(&self) -> Vec<String> { self.extra.str_vec("tags") }
    pub fn call(&self) -> Option<&str> { self.live_extra().and_then(|m| m.opt_str("call")).filter(|s| !s.is_empty()) }
    pub fn series(&self) -> Option<&str> { self.live_extra().and_then(|m| m.opt_str("series")) }
    pub fn side(&self) -> Option<&str> { self.live_extra().and_then(|m| m.opt_str("side")) }
    #[cfg(feature = "standalone-hub")]
    pub fn factor(&self) -> Option<&str> { self.live_extra().and_then(|m| m.opt_str("factor")) }
    #[cfg(feature = "standalone-hub")]
    pub fn source_receipt(&self) -> Option<i64> { self.live_extra().and_then(|m| m.i64("source_receipt")) }
    pub fn pilot_version(&self) -> Option<i64> { self.live_extra().and_then(|m| m.i64("pilot_version")) }
    pub fn reuse(&self) -> Option<i64> { self.live_extra().and_then(|m| m.i64("reuse")) }
    pub fn feedback(&self) -> Option<&str> { self.live_extra().and_then(|m| m.opt_str("feedback")) }
    #[cfg(feature = "standalone-hub")]
    pub fn original_tokens(&self) -> Option<u64> { self.live_extra().and_then(|m| m.u64("original_tokens")) }
    #[cfg(feature = "standalone-hub")]
    pub fn context_bytes(&self) -> Option<u64> { self.live_extra().and_then(|m| m.u64("context_bytes")) }

    fn from_map(ev: &EventRecord, d: Map<String, Value>, cohort: Cohort, is_import: bool) -> Self {
        let (model, effort) = normalize_setting(d.opt_str("model").unwrap_or("unknown"), d.opt_str("effort").unwrap_or("unknown"));
        Self {
            attempt: ev.seq.get(), task: ev.task.clone(), cohort, state: AttemptState::Working,
            started: ev.received_iso.clone(), reviewed_epoch: None, registrar: None, worker: None,
            reviewer: None, released_workers: Vec::new(), separate_workers: false, is_import,
            claim: None, release: None, submission: None, review: None, interrupted: false,
            critical: d.get("critical").and_then(Value::as_bool), reopened: d.get("reopened").and_then(Value::as_bool),
            verdict: None, defect: None, evidence: None, result: None, model, effort,
            tokens: d.u64("tokens"), fresh: d.u64("fresh"), seconds_val: d.get("seconds").cloned(),
            review_seconds_val: d.get("review_seconds").cloned(), review_timer: None,
            notes: Vec::new(), checkpoint: None, extra: d,
        }
    }
}

/// Incremental projector supporting both batch [`project_raw_attempts`] and O(N) backtesting.
#[derive(Default)]
pub(crate) struct RawProjector {
    pub attempts: Vec<RawAttemptMeta>,
    by_seq: BTreeMap<i64, usize>,
    by_request: BTreeMap<String, usize>,
    classes: BTreeMap<String, Map<String, Value>>,
    timers: BTreeMap<i64, OffsetDateTime>,
}

impl RawProjector {
    /// Applies one event and returns indices of any mutated attempts (usually 1; 2 on `recheck`).
    pub fn push(&mut self, ev: &EventRecord) -> Result<(Option<usize>, Option<usize>)> {
        if ev.kind == "archive" { return Ok((None, None)); }
        let d = ev.data.as_object().ok_or_else(|| anyhow!("event {} payload is not an object", ev.seq.get()))?;
        match ev.kind.as_str() {
            "measurement" => {
                let idx = d.get("ref").and_then(|v| {
                    v.as_i64().and_then(|n| self.by_seq.get(&n).copied())
                        .or_else(|| v.as_str().and_then(|s| self.by_request.get(s).copied()))
                }).ok_or_else(|| anyhow!("measurement {} missing ref", ev.seq.get()))?;
                let att = self.attempts.get_mut(idx).ok_or_else(|| anyhow!("measurement index out of bounds"))?;
                if d.i64("original").is_some_and(|orig| att.task != ev.task || att.attempt != orig) {
                    bail!("measurement belongs to another original");
                }
                apply_raw_patch(att, d);
                Ok((Some(idx), None))
            }
            "import" => {
                let cohort = d.opt_str("cohort").and_then(Cohort::parse_str).unwrap_or(Cohort::Production);
                let mut att = RawAttemptMeta::from_map(ev, d.clone(), cohort, true);
                att.state = AttemptState::Reviewed;
                att.reviewer = Some("ledger".to_string());
                att.reviewed_epoch = d.opt_str("reviewed").and_then(parse_rfc3339_epoch_secs);
                att.verdict = d.opt_str("verdict").and_then(Verdict::parse_str);
                att.defect = d.opt_str("defect").map(str::to_owned);
                att.evidence = d.opt_str("evidence").map(str::to_owned);
                let mut extra_touched = None;
                if let Some(&prev_idx) = d.opt_str("recheck").and_then(|key| self.by_request.get(key)) {
                    if let Some(prev) = self.attempts.get_mut(prev_idx) {
                        prev.verdict = Some(Verdict::Environment);
                        extra_touched = Some(prev_idx);
                    }
                }
                let idx = self.attempts.len();
                self.attempts.push(att);
                self.by_seq.insert(ev.seq.get(), idx);
                self.by_request.insert(ev.request.clone(), idx);
                Ok((Some(idx), extra_touched))
            }
            "start" | "retry" => {
                let mut merged = if ev.kind == "start" {
                    let c: Map<String, Value> = CLASS_FIELDS.iter().filter_map(|&k| d.get(k).map(|v| (k.into(), v.clone()))).collect();
                    self.classes.insert(ev.task.clone(), c.clone());
                    c
                } else {
                    self.classes.get(&ev.task).cloned().ok_or_else(|| anyhow!("retry {} without prior start", ev.seq.get()))?
                };
                for (k, v) in d { merged.insert(k.clone(), v.clone()); }
                let sep = ev.kind == "start" && merged.bool("separate_workers");
                let cohort = if merged.opt_str("call").is_some_and(|s| !s.is_empty()) { Cohort::Research } else { Cohort::Live };
                let interrupted = merged.bool("interrupted");
                let mut att = RawAttemptMeta::from_map(ev, merged, cohort, false);
                att.separate_workers = sep;
                att.registrar = sep.then(|| ev.actor.clone());
                att.worker = (!sep).then(|| ev.actor.clone());
                att.interrupted = interrupted;
                let idx = self.attempts.len();
                self.attempts.push(att);
                self.by_seq.insert(ev.seq.get(), idx);
                Ok((Some(idx), None))
            }
            other => {
                let target_ref = d.i64("ref").ok_or_else(|| anyhow!("event {} missing numeric ref", ev.seq.get()))?;
                let idx = *self.by_seq.get(&target_ref).ok_or_else(|| anyhow!("event {} unknown ref {target_ref}", ev.seq.get()))?;
                self.by_seq.insert(ev.seq.get(), idx);
                let att = self.attempts.get_mut(idx).ok_or_else(|| anyhow!("attempt index out of bounds"))?;
                match other {
                    "claim" => { att.claim = Some(ev.seq.get()); att.worker = Some(ev.actor.clone()); }
                    "release" => {
                        if let Some(prev_w) = att.worker.take() { att.released_workers.push(prev_w); }
                        att.claim = None;
                        att.release = Some(ev.seq.get());
                    }
                    "review_begin" => if let Ok(rc) = OffsetDateTime::parse(ev.received_iso.trim(), &Rfc3339) {
                        self.timers.insert(ev.seq.get(), rc);
                    },
                    "note" => att.notes.push(ev.seq.get()),
                    "checkpoint" => att.checkpoint = Some(RawCheckpoint {
                        seq: ev.seq.get(), attempt_ref: target_ref,
                        progress: d.str("progress").to_owned(), constraints: d.str("constraints").to_owned(), next_step: d.str("next_step").to_owned(),
                    }),
                    "submit" | "recover" => {
                        apply_raw_patch(att, d);
                        att.submission = Some(ev.seq.get());
                        att.state = AttemptState::Pending;
                        att.result = d.opt_str("result").map(str::to_owned);
                        if let Some(b) = d.get("interrupted").and_then(Value::as_bool) { att.interrupted = b; }
                    }
                    "review" | "correct" => {
                        att.verdict = d.opt_str("verdict").and_then(Verdict::parse_str);
                        att.evidence = d.opt_str("evidence").map(str::to_owned);
                        att.defect = d.opt_str("defect").map(str::to_owned);
                        att.review = Some(ev.seq.get());
                        att.state = AttemptState::Reviewed;
                        att.reviewer = Some(ev.actor.clone());
                        att.reviewed_epoch = parse_rfc3339_epoch_secs(&ev.received_iso);
                        let elapsed = d.i64("timer").and_then(|tid| {
                            let t0 = self.timers.get(&tid)?;
                            let t1 = OffsetDateTime::parse(ev.received_iso.trim(), &Rfc3339).ok()?;
                            Some((tid, (t1 - *t0).whole_milliseconds()))
                        });
                        if let Some((tid, diff_ms)) = elapsed {
                            if let Some(ms) = u64::try_from(diff_ms).ok().filter(|&ms| ms > 0) {
                                att.review_seconds_val = Some(ms_to_json_seconds(MilliSeconds::new(ms)));
                                att.review_timer = Some(tid);
                            }
                        } else if d.get("review_seconds").is_some_and(|v| !v.is_null()) {
                            att.review_timer = None;
                            att.review_seconds_val = d.get("review_seconds").cloned();
                        }
                        if let Some(c) = d.get("critical").and_then(Value::as_bool) { att.critical = Some(c); }
                        if let Some(r) = d.get("reopened").and_then(Value::as_bool) { att.reopened = Some(r); }
                    }
                    _ => {}
                }
                Ok((Some(idx), None))
            }
        }
    }
}

/// Projects raw event records into [`RawAttemptMeta`] retaining all governance/IO fields.
pub(crate) fn project_raw_attempts(events: &[EventRecord]) -> Result<Vec<RawAttemptMeta>> {
    let mut proj = RawProjector::default();
    for ev in events { proj.push(ev)?; }
    Ok(proj.attempts)
}

fn apply_raw_patch(att: &mut RawAttemptMeta, d: &Map<String, Value>) {
    if let Some(t) = d.u64("tokens") { att.tokens = Some(t); }
    if let Some(f) = d.u64("fresh") { att.fresh = Some(f); }
    if let Some(s) = d.get("seconds").filter(|v| !v.is_null()) { att.seconds_val = Some(s.clone()); }
    match (d.opt_str("model"), d.opt_str("effort")) {
        (Some(m), e) => (att.model, att.effort) = normalize_setting(m, e.unwrap_or(&att.effort)),
        (None, Some(e)) => (att.model, att.effort) = normalize_setting(&att.model, e),
        (None, None) => {}
    }
    for (k, v) in d {
        if k != "ref" && k != "original" { att.extra.insert(k.clone(), v.clone()); }
    }
}

/// Formats integer milliseconds as an exact JSON number (integer when divisible by 1000).
pub(crate) fn ms_to_json_seconds(ms: MilliSeconds) -> Value {
    let raw = ms.get();
    if raw.is_multiple_of(1_000) { return Value::Number(serde_json::Number::from(raw / 1_000)); }
    let text = ms.to_seconds_decimal_string();
    serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text))
}
