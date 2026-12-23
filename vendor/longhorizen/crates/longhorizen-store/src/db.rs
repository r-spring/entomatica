//! Append-only SQLite WAL event store matching `hub.py` and `RUST-REWRITE-SPEC.md` §5.1.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use longhorizen_core::canonical_json::canonical_py_json;
use longhorizen_core::ledger::{EventRecord, parse_rfc3339_epoch_secs, project_attempts};
use longhorizen_core::normalize::{
    normalize_effort, normalize_family_lossy, normalize_model, normalize_setting,
};
use longhorizen_core::types::{AttemptState, Cohort, EventSeq, Verdict};
use rusqlite::{Connection, OpenFlags, OptionalExtension, params, params_from_iter};
use serde_json::{Map, Value, json};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

/// Projects excluded from cross-project live history and catalog snapshots.
pub const STUDY_PROJECTS: [&str; 3] = ["study-delivery", "roadmap", "card-study"];

/// Default SQLite busy timeout in milliseconds.
pub const BUSY_TIMEOUT_MS: u64 = 15_000;

/// Schema DDL for the append-only `events` table and `task_events` index.
const EVENTS_SCHEMA_SQL: &str = "
PRAGMA journal_mode=WAL;
PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS events (
    seq INTEGER PRIMARY KEY,
    project TEXT NOT NULL,
    task TEXT NOT NULL,
    kind TEXT NOT NULL,
    actor TEXT NOT NULL,
    received TEXT NOT NULL,
    request TEXT NOT NULL,
    payload TEXT NOT NULL,
    UNIQUE(project, request)
);
CREATE INDEX IF NOT EXISTS task_events ON events(project,task,seq);
";

/// Allowed referenced event kinds for each event type, matching `hub.py:ALLOWED_REF`.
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
    "objective",
    "role",
    "sources",
    "risk",
    "procedure",
    "review_by",
    "input_digest",
    "source_group",
    "inferred_family",
    "inferred_operation",
    "inferred_complexity",
    "inferred_difficulty",
    "inferred_sources",
    "override_reason",
    "fresh",
    "wait_seconds",
    "timer",
    "review_seconds",
    "critical",
    "reopened",
    "clarifications",
    "rubric",
    "reversible",
    "tools",
    "constraints_lost",
    "repeated_reads",
    "duplicate_work",
    "new_defects",
    "resume_seconds",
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
        conn.execute_batch("BEGIN IMMEDIATE")
            .context("failed to begin IMMEDIATE transaction")?;
        Ok(Self {
            conn,
            committed: false,
        })
    }

    /// Returns the underlying SQLite connection reference.
    pub fn conn(&self) -> &Connection {
        self.conn
    }

    /// Commits the transaction.
    pub fn commit(mut self) -> Result<()> {
        self.conn
            .execute_batch("COMMIT")
            .context("failed to commit transaction")?;
        self.committed = true;
        Ok(())
    }

    /// Explicitly rolls back the transaction.
    pub fn rollback(mut self) -> Result<()> {
        self.committed = true;
        self.conn
            .execute_batch("ROLLBACK")
            .context("failed to rollback transaction")?;
        Ok(())
    }
}

impl Drop for TxGuard<'_> {
    fn drop(&mut self) {
        if !self.committed && !self.conn.is_autocommit() {
            let _ = self.conn.execute_batch("ROLLBACK");
        }
    }
}

impl HubDb {
    /// Opens or creates the SQLite ledger at `path` with WAL mode, `busy_timeout=15000`,
    /// `foreign_keys=ON`, and ensures the `events` table and `task_events` index exist.
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent).with_context(|| {
                format!("failed to create database directory {}", parent.display())
            })?;
        }
        let conn = Connection::open(path)
            .with_context(|| format!("failed to open database {}", path.display()))?;
        conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))
            .context("failed to set SQLite busy_timeout")?;
        conn.execute_batch(EVENTS_SCHEMA_SQL)
            .context("failed to initialize events schema")?;
        Ok(Self {
            conn,
            path: Some(path.to_path_buf()),
        })
    }

    /// Opens an existing SQLite ledger in read-only mode with `busy_timeout=15000`.
    pub fn open_read_only(path: &Path) -> Result<Self> {
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
        let conn = Connection::open_with_flags(path, flags)
            .with_context(|| format!("failed to open database read-only {}", path.display()))?;
        conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))
            .context("failed to set SQLite busy_timeout")?;
        Ok(Self {
            conn,
            path: Some(path.to_path_buf()),
        })
    }

    /// Opens an in-memory SQLite ledger initialized with the exact `events` schema.
    pub fn open_in_memory() -> Result<Self> {
        let conn = Connection::open_in_memory().context("failed to open in-memory database")?;
        conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))
            .context("failed to set SQLite busy_timeout")?;
        conn.execute_batch(EVENTS_SCHEMA_SQL)
            .context("failed to initialize in-memory events schema")?;
        Ok(Self { conn, path: None })
    }

    /// Returns a reference to the underlying [`Connection`].
    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    /// Returns the filesystem path of this database, if backed by a file.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// Starts a `BEGIN IMMEDIATE` write transaction guard.
    pub fn transaction(&self) -> Result<TxGuard<'_>> {
        TxGuard::begin(&self.conn)
    }

    /// Returns `true` if a transaction is currently active on this connection.
    pub fn in_transaction(&self) -> bool {
        !self.conn.is_autocommit()
    }

    /// Returns `true` if this database resolves to the same path as `default_db`.
    pub fn is_default_db_at(&self, default_db: &Path) -> bool {
        let Some(ref p) = self.path else {
            return false;
        };
        let resolved_self = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
        let resolved_def =
            std::fs::canonicalize(default_db).unwrap_or_else(|_| default_db.to_path_buf());
        resolved_self == resolved_def
    }

    /// Returns `true` if this database is the default `~/.longhorizen/research.sqlite3`.
    pub fn is_default_db(&self) -> bool {
        default_db_path().is_some_and(|def| self.is_default_db_at(&def))
    }

    /// Returns `true` if a table named `name` exists in `sqlite_master`.
    pub fn has_table(&self, name: &str) -> Result<bool> {
        let found: Option<i64> = self
            .conn
            .query_row(
                "SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1",
                params![name],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.is_some())
    }

    /// Returns the maximum event `seq` for `project`, or `0` when empty.
    pub fn latest(&self, project: &str) -> Result<i64> {
        let seq: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(seq),0) FROM events WHERE project=?1",
            params![project],
            |row| row.get(0),
        )?;
        Ok(seq)
    }

    /// Fetches ordered events for `project`, optionally filtered by `task` and `through`.
    pub fn history(
        &self,
        project: &str,
        task: Option<&str>,
        through: Option<i64>,
    ) -> Result<Vec<EventRecord>> {
        let mut sql = String::from(
            "SELECT seq, project, task, kind, actor, received, request, payload \
             FROM events WHERE project=?",
        );
        let mut args: Vec<rusqlite::types::Value> = vec![project.to_string().into()];
        if let Some(t) = task {
            sql.push_str(" AND task=?");
            args.push(t.to_string().into());
        }
        if let Some(th) = through {
            sql.push_str(" AND seq<=?");
            args.push(th.into());
        }
        sql.push_str(" ORDER BY seq");

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params_from_iter(args), row_to_event)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// Fetches project history up to `through`, failing if `through` does not match an event seq.
    pub fn history_at(
        &self,
        project: &str,
        through: Option<i64>,
        msg: &str,
    ) -> Result<Vec<EventRecord>> {
        let events = self.history(project, None, through)?;
        if let Some(th) = through
            && th != 0
            && events.last().is_none_or(|e| e.seq.get() != th)
        {
            bail!("{msg}");
        }
        Ok(events)
    }

    /// Fetches live history across all non-study projects, prefixing non-`longhorizen` tasks
    /// and lossily normalizing family/model/effort fields matching `hub.py:all_live_history`.
    pub fn all_live_history(&self) -> Result<Vec<EventRecord>> {
        let sql = "SELECT seq, project, task, kind, actor, received, request, payload \
                   FROM events WHERE project NOT IN (?1, ?2, ?3) ORDER BY seq";
        let mut stmt = self.conn.prepare(sql)?;
        let rows = stmt.query_map(
            params![STUDY_PROJECTS[0], STUDY_PROJECTS[1], STUDY_PROJECTS[2]],
            row_to_event,
        )?;
        let mut out = Vec::new();
        for row in rows {
            let mut ev = row?;
            if ev.project != "longhorizen" {
                ev.task = format!("{}/{}", ev.project, ev.task);
            }
            if let Some(obj) = ev.data.as_object_mut() {
                if let Some(fam) = obj.get("family").and_then(Value::as_str) {
                    let norm = normalize_family_lossy(fam);
                    obj.insert("family".to_string(), Value::String(norm));
                }
                let model_opt = obj
                    .get("model")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let effort_opt = obj
                    .get("effort")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                match (model_opt, effort_opt) {
                    (Some(m), Some(e)) => {
                        let (nm, ne) = normalize_setting(&m, &e);
                        obj.insert("model".to_string(), Value::String(nm));
                        obj.insert("effort".to_string(), Value::String(ne));
                    }
                    (Some(m), None) => {
                        obj.insert("model".to_string(), Value::String(normalize_model(&m)));
                    }
                    (None, Some(e)) => {
                        obj.insert("effort".to_string(), Value::String(normalize_effort(&e)));
                    }
                    (None, None) => {}
                }
            }
            out.push(ev);
        }
        Ok(out)
    }

    /// Loads a single event receipt for `project` and `seq`, verifying `kind` is in `kinds`.
    pub fn receipt(&self, project: &str, seq: i64, kinds: &[&str]) -> Result<EventRecord> {
        let row = self
            .conn
            .query_row(
                "SELECT seq, project, task, kind, actor, received, request, payload \
                 FROM events WHERE project=?1 AND seq=?2",
                params![project, seq],
                row_to_event,
            )
            .optional()?;
        let Some(ev) = row else {
            bail!(
                "expected a {} receipt in project '{project}'",
                kinds.join(" or ")
            );
        };
        if !kinds.iter().any(|k| *k == ev.kind) {
            bail!(
                "expected a {} receipt in project '{project}', got '{}'",
                kinds.join(" or "),
                ev.kind
            );
        }
        Ok(ev)
    }

    /// Looks up an event by `(project, request)` idempotency key.
    pub fn find_by_request(&self, project: &str, request: &str) -> Result<Option<EventRecord>> {
        self.conn
            .query_row(
                "SELECT seq, project, task, kind, actor, received, request, payload \
                 FROM events WHERE project=?1 AND request=?2",
                params![project, request],
                row_to_event,
            )
            .optional()
            .map_err(Into::into)
    }

    /// Appends a raw event row serialized with Python-compatible canonical JSON.
    pub fn append(
        &self,
        project: &str,
        task: &str,
        actor: &str,
        request_key: &str,
        kind: &str,
        data: &Value,
    ) -> Result<i64> {
        let payload =
            canonical_py_json(data).map_err(|e| anyhow!("canonical JSON encoding failed: {e}"))?;
        let received = now_rfc3339()?;
        self.conn.execute(
            "INSERT INTO events(project,task,actor,request,kind,payload,received) \
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![project, task, actor, request_key, kind, payload, received],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Validates and records an event with full lifecycle parity with `hub.py:record`.
    ///
    /// Executes idempotency checks, reference validation, checkpoint/note/submit/recover/retry/
    /// review/correct constraints, and runs `pilot_check` when `policy_history` exists.
    pub fn record(
        &self,
        project: &str,
        actor: &str,
        request_key: &str,
        kind: &str,
        data: &Value,
    ) -> Result<i64> {
        if !data.is_object() {
            return Err(anyhow!("event payload must be a JSON object"));
        }
        let encoded =
            canonical_py_json(data).map_err(|e| anyhow!("canonical JSON encoding failed: {e}"))?;

        let started_tx = if self.in_transaction() {
            None
        } else {
            Some(TxGuard::begin(&self.conn)?)
        };

        let seq = self.record_inner(project, actor, request_key, kind, &encoded, data)?;

        if let Some(tx) = started_tx {
            tx.commit()?;
        }
        Ok(seq)
    }

    fn record_inner(
        &self,
        project: &str,
        actor: &str,
        request_key: &str,
        kind: &str,
        encoded: &str,
        data: &Value,
    ) -> Result<i64> {
        let obj = data
            .as_object()
            .ok_or_else(|| anyhow!("event payload must be a JSON object"))?;
        if let Some(prior_raw) = self
            .conn
            .query_row(
                "SELECT seq, kind, actor, payload FROM events WHERE project=?1 AND request=?2",
                params![project, request_key],
                |r| {
                    Ok((
                        r.get::<_, i64>(0)?,
                        r.get::<_, String>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                },
            )
            .optional()?
        {
            if prior_raw.1 == kind && prior_raw.2 == actor && prior_raw.3 == encoded {
                return Ok(prior_raw.0);
            }
            bail!("request key already used for a different event");
        }

        let task = if kind == "start" {
            let t = obj
                .get("task")
                .and_then(Value::as_str)
                .ok_or_else(|| anyhow!("start event missing task string"))?;
            if t.starts_with("legacy/") || !self.history(project, Some(t), None)?.is_empty() {
                bail!("choose a new task name or retry the previous review");
            }
            t.to_string()
        } else {
            let allowed = allowed_ref_kinds(kind)
                .ok_or_else(|| anyhow!("unsupported event kind '{kind}'"))?;
            let ref_seq = obj
                .get("ref")
                .and_then(Value::as_i64)
                .ok_or_else(|| anyhow!("event '{kind}' missing integer ref"))?;
            let ref_ev = self.receipt(project, ref_seq, allowed)?;
            let task = ref_ev.task;
            let events = self.history(project, Some(&task), None)?;
            let meta = project_raw_attempts(&events)?;
            let cur = meta
                .last()
                .ok_or_else(|| anyhow!("task '{task}' has no projected attempts"))?;

            match kind {
                "checkpoint" => {
                    if cur.attempt != ref_seq || cur.worker.as_deref() != Some(actor) {
                        bail!("only the current worker can write a checkpoint");
                    }
                    for field in ["progress", "constraints", "next_step"] {
                        let txt = obj
                            .get(field)
                            .and_then(Value::as_str)
                            .ok_or_else(|| anyhow!("checkpoint missing '{field}'"))?;
                        if txt.chars().count() > 400 {
                            bail!("keep each checkpoint field within 400 characters");
                        }
                    }
                }
                "note" => {
                    if let Some(sup) = obj.get("supersedes").and_then(Value::as_i64) {
                        let prev = self.receipt(project, sup, &["note"])?;
                        if prev.data.get("ref").and_then(Value::as_i64) != Some(ref_seq) {
                            bail!("replacement note must concern the same attempt");
                        }
                        let already_revised = events.iter().any(|e| {
                            e.kind == "note"
                                && e.data.get("supersedes").and_then(Value::as_i64) == Some(sup)
                        });
                        if already_revised {
                            bail!("note already revised; refresh the history");
                        }
                    }
                }
                "submit" | "recover" => {
                    if cur.attempt != ref_seq || cur.state != AttemptState::Working {
                        bail!("attempt is no longer open");
                    }
                    if kind == "recover" {
                        let now_epoch = OffsetDateTime::now_utc().unix_timestamp();
                        let start_epoch = parse_rfc3339_epoch_secs(&cur.started)
                            .ok_or_else(|| anyhow!("attempt started timestamp invalid"))?;
                        let age = now_epoch.saturating_sub(start_epoch);
                        let is_call = cur.call.is_some();
                        let interrupted = obj
                            .get("interrupted")
                            .and_then(Value::as_bool)
                            .unwrap_or(false);
                        if !is_call || age < 600 || !interrupted {
                            bail!("only an expired research claim can be recovered");
                        }
                    } else if cur.worker.as_deref() != Some(actor) {
                        bail!("the originating worker must submit the answer");
                    }
                }
                "retry" => {
                    let first = meta
                        .first()
                        .ok_or_else(|| anyhow!("missing start attempt"))?;
                    if first.separate_workers && first.worker.as_deref() != Some(actor) {
                        bail!("only the assigned worker can retry this side");
                    }
                    if first.pilot_version.is_some() && obj.get("pilot_request").is_none() {
                        bail!("pilot retries must reserve capacity through the hub");
                    }
                    if cur.review != Some(ref_seq) || cur.is_accepted() {
                        bail!("retry requires the latest non-passing review");
                    }
                    if cur.verdict == Some(Verdict::Environment) {
                        let m_match =
                            obj.get("model").and_then(Value::as_str) == Some(cur.model.as_str());
                        let e_match =
                            obj.get("effort").and_then(Value::as_str) == Some(cur.effort.as_str());
                        if !m_match || !e_match {
                            bail!("retry an interruption at the same setting");
                        }
                    }
                }
                "review" | "review_begin" | "correct" => {
                    let target = meta.iter().find(|a| {
                        if kind == "correct" {
                            a.review == Some(ref_seq)
                        } else {
                            a.submission == Some(ref_seq)
                        }
                    });
                    let Some(att) = target else {
                        bail!("review is stale or already recorded");
                    };
                    if kind != "correct" && att.state != AttemptState::Pending {
                        bail!("review is stale or already recorded");
                    }
                    if att.worker.as_deref() == Some(actor) {
                        bail!("a different session must review the answer");
                    }
                    let first = meta
                        .first()
                        .ok_or_else(|| anyhow!("missing start attempt"))?;
                    if first.separate_workers {
                        let all_events = self.history(project, None, None)?;
                        let all_meta = project_raw_attempts(&all_events)?;
                        if let Some(hold) =
                            crate::governance_store::review_hold_raw(&all_meta, att, actor)
                        {
                            bail!("{hold}");
                        }
                    }
                    if let Some(timer_seq) = obj.get("timer").and_then(Value::as_i64) {
                        let tm = self.receipt(project, timer_seq, &["review_begin"])?;
                        let has_review_secs =
                            obj.get("review_seconds").is_some_and(|v| !v.is_null());
                        if kind != "review"
                            || has_review_secs
                            || tm.actor != actor
                            || tm.data.get("ref").and_then(Value::as_i64) != Some(ref_seq)
                        {
                            bail!("use this session's timer for the same submission");
                        }
                    }
                    if kind != "review_begin"
                        && att.interrupted
                        && obj.get("verdict").and_then(Value::as_str) != Some("environment")
                    {
                        bail!("an interrupted batch requires an environment review");
                    }
                    if kind == "correct"
                        && obj
                            .get("reason")
                            .and_then(Value::as_str)
                            .is_none_or(|s| s.trim().is_empty())
                    {
                        bail!("correction needs a reason");
                    }
                }
                _ => bail!("unsupported event kind '{kind}'"),
            }
            task
        };

        if let Some(reuse_seq) = obj.get("reuse").and_then(Value::as_i64) {
            self.receipt(project, reuse_seq, &["note"])?;
        }

        let seq = self.append(project, &task, actor, request_key, kind, data)?;

        if matches!(kind, "submit" | "review" | "correct" | "retry")
            && self.has_table("policy_history")?
        {
            let _ = crate::governance_store::pilot_check_conn(self.conn(), project, actor)?;
        }

        Ok(seq)
    }

    /// Computes pending submission view matching `hub.py:_pending`.
    pub fn pending_view(
        &self,
        project: &str,
        actor: Option<&str>,
        live: bool,
        all_projects: bool,
        series: Option<&str>,
    ) -> Result<Value> {
        if all_projects {
            if !live {
                bail!("use all_projects with live");
            }
            let all_ev = self.all_live_history()?;
            let mut by_proj: BTreeMap<String, Vec<EventRecord>> = BTreeMap::new();
            for ev in all_ev {
                by_proj.entry(ev.project.clone()).or_default().push(ev);
            }
            let mut waiting: Vec<(String, RawAttemptMeta)> = Vec::new();
            let mut counts: Map<String, Value> = Map::new();
            for (proj, pev) in by_proj {
                let meta = project_raw_attempts(&pev)?;
                let paired: BTreeSet<String> = meta
                    .iter()
                    .filter(|a| a.series.is_some())
                    .map(|a| a.task.clone())
                    .collect();
                let pw: Vec<RawAttemptMeta> = meta
                    .into_iter()
                    .filter(|a| {
                        a.cohort == Cohort::Live
                            && !paired.contains(&a.task)
                            && a.state == AttemptState::Pending
                    })
                    .collect();
                if !pw.is_empty() {
                    counts.insert(proj.clone(), json!(pw.len()));
                    for a in pw {
                        waiting.push((proj.clone(), a));
                    }
                }
            }
            let total = waiting.len();
            let avail: Vec<&(String, RawAttemptMeta)> = waiting
                .iter()
                .filter(|(_, a)| actor != a.worker.as_deref())
                .collect();
            let mut res = json!({
                "pending": total,
                "own_excluded": total.saturating_sub(avail.len()),
                "session_known": actor.is_some(),
                "by_project": counts,
            });
            if let Some((proj, a)) = avail
                .iter()
                .min_by_key(|(_, a)| a.submission.unwrap_or(i64::MAX))
                && let Some(obj) = res.as_object_mut()
            {
                let prefix = format!("{proj}/");
                let task_short = a.task.strip_prefix(&prefix).unwrap_or(&a.task);
                obj.insert("project".to_string(), json!(proj));
                obj.insert("task".to_string(), json!(task_short));
                obj.insert("submission".to_string(), json!(a.submission));
                obj.insert("acceptance".to_string(), json!(a.acceptance));
                obj.insert("result".to_string(), json!(a.result));
            }
            return Ok(res);
        }

        let events = self.history(project, None, None)?;
        let meta = project_raw_attempts(&events)?;

        if live {
            let paired: BTreeSet<&str> = meta
                .iter()
                .filter_map(|a| a.series.as_ref().map(|_| a.task.as_str()))
                .collect();
            let waiting: Vec<&RawAttemptMeta> = meta
                .iter()
                .filter(|a| {
                    a.cohort == Cohort::Live
                        && !paired.contains(a.task.as_str())
                        && a.state == AttemptState::Pending
                })
                .collect();
            let avail: Vec<&&RawAttemptMeta> = waiting
                .iter()
                .filter(|a| actor != a.worker.as_deref())
                .collect();
            let mut res = json!({
                "pending": waiting.len(),
                "own_excluded": waiting.len().saturating_sub(avail.len()),
                "session_known": actor.is_some(),
            });
            if let Some(a) = avail
                .iter()
                .min_by_key(|a| a.submission.unwrap_or(i64::MAX))
                && let Some(obj) = res.as_object_mut()
            {
                obj.insert("submission".to_string(), json!(a.submission));
                obj.insert("acceptance".to_string(), json!(a.acceptance));
                obj.insert("result".to_string(), json!(a.result));
            }
            return Ok(res);
        }

        if let Some(series_name) = series {
            let enrolled: BTreeSet<String> = meta
                .iter()
                .filter(|a| a.series.as_deref() == Some(series_name))
                .map(|a| a.task.clone())
                .collect();
            if enrolled.is_empty() {
                bail!("no registered objectives in series '{series_name}'");
            }
            let rows: Vec<&RawAttemptMeta> =
                meta.iter().filter(|a| enrolled.contains(&a.task)).collect();
            let waiting: Vec<&&RawAttemptMeta> = rows
                .iter()
                .filter(|a| a.state == AttemptState::Pending)
                .collect();
            let working = rows
                .iter()
                .filter(|a| a.state == AttemptState::Working)
                .count();
            let has_sep = rows.iter().any(|a| a.separate_workers);
            let mut res = json!({
                "pending": waiting.len(),
                "working": working,
                "session_known": actor.is_some(),
            });
            let elig: Vec<&&&RawAttemptMeta> = if has_sep {
                let held_actor = actor.unwrap_or("");
                let e: Vec<&&&RawAttemptMeta> = waiting
                    .iter()
                    .filter(|a| {
                        crate::governance_store::review_hold_raw(&meta, a, held_actor).is_none()
                    })
                    .collect();
                let awaiting = rows
                    .iter()
                    .filter(|a| a.separate_workers && a.claim.is_none())
                    .count();
                if let Some(obj) = res.as_object_mut() {
                    obj.insert("awaiting_pickup".to_string(), json!(awaiting));
                    obj.insert(
                        "held".to_string(),
                        json!(waiting.len().saturating_sub(e.len())),
                    );
                }
                e
            } else {
                let e: Vec<&&&RawAttemptMeta> = waiting
                    .iter()
                    .filter(|a| actor != a.worker.as_deref())
                    .collect();
                if let Some(obj) = res.as_object_mut() {
                    obj.insert(
                        "own_excluded".to_string(),
                        json!(waiting.len().saturating_sub(e.len())),
                    );
                }
                e
            };
            if let Some(a) = elig.iter().min_by_key(|a| a.submission.unwrap_or(i64::MAX))
                && let Some(obj) = res.as_object_mut()
            {
                obj.insert("submission".to_string(), json!(a.submission));
                obj.insert("acceptance".to_string(), json!(a.acceptance));
                obj.insert("objective".to_string(), json!(a.objective));
                obj.insert("result".to_string(), json!(a.result));
            }
            return Ok(res);
        }

        let waiting: Vec<&RawAttemptMeta> = meta
            .iter()
            .filter(|a| a.call.is_some() && a.state == AttemptState::Pending)
            .collect();
        let Some(first) = waiting
            .iter()
            .min_by_key(|a| a.submission.unwrap_or(i64::MAX))
        else {
            return Ok(json!({ "pending": 0 }));
        };
        Ok(json!({
            "pending": waiting.len(),
            "task": first.task,
            "submission": first.submission,
            "acceptance": first.acceptance,
            "result": first.result,
            "interrupted": first.interrupted,
        }))
    }

    /// Computes a worker's resume view matching `hub.py:resume`.
    pub fn resume_view(
        &self,
        project: &str,
        actor: &str,
        attempt: Option<i64>,
        after: i64,
        through: Option<i64>,
    ) -> Result<Value> {
        let events = self.history_at(project, through, "use a resume cutoff from this project")?;
        if after != 0 && !events.iter().any(|e| e.seq.get() == after) {
            bail!("use a prior receipt from this project");
        }
        let meta = project_raw_attempts(&events)?;
        let mut by_task: BTreeMap<String, Vec<RawAttemptMeta>> = BTreeMap::new();
        for row in meta {
            if row.cohort == Cohort::Live {
                by_task.entry(row.task.clone()).or_default().push(row);
            }
        }
        let own: Vec<&Vec<RawAttemptMeta>> = by_task
            .values()
            .filter(|h| h.last().is_some_and(|a| a.worker.as_deref() == Some(actor)))
            .collect();
        let mut opened: Vec<&&Vec<RawAttemptMeta>> = own
            .iter()
            .filter(|h| h.last().is_some_and(|a| a.state == AttemptState::Working))
            .collect();
        let pending_count = own
            .iter()
            .filter(|h| h.last().is_some_and(|a| a.state == AttemptState::Pending))
            .count();
        let unresolved_count = own
            .iter()
            .filter(|h| {
                h.last()
                    .is_some_and(|a| a.state == AttemptState::Reviewed && !a.is_accepted())
            })
            .count();
        let through_seq = events.last().map_or(0, |e| e.seq.get());

        if let Some(target_att) = attempt {
            opened.retain(|h| h.last().is_some_and(|a| a.attempt == target_att));
            if opened.is_empty() {
                bail!("select a current assignment held by this worker");
            }
        }

        let mut res = json!({
            "through": through_seq,
            "working": opened.len(),
            "pending": pending_count,
            "unresolved": unresolved_count,
        });

        let Some(obj) = res.as_object_mut() else {
            return Ok(res);
        };

        if opened.is_empty() {
            obj.insert(
                "status".to_string(),
                json!(if events.is_empty() {
                    "unknown"
                } else {
                    "no open work"
                }),
            );
            return Ok(res);
        }

        if opened.len() > 1 {
            let choices: Vec<Value> = opened
                .iter()
                .filter_map(|h| {
                    h.last()
                        .map(|a| json!({ "task": a.task, "attempt": a.attempt }))
                })
                .collect();
            obj.insert("status".to_string(), json!("choose --attempt"));
            obj.insert("choices".to_string(), Value::Array(choices));
            return Ok(res);
        }

        let rows = opened[0];
        let Some(row) = rows.last() else {
            return Ok(res);
        };
        obj.insert("task".to_string(), json!(row.task));
        obj.insert("attempt".to_string(), json!(row.attempt));

        if after != 0
            && !events
                .iter()
                .any(|e| e.seq.get() > after && e.task == row.task)
        {
            obj.insert("status".to_string(), json!("unchanged"));
            return Ok(res);
        }

        obj.insert("status".to_string(), json!("working"));
        obj.insert("acceptance".to_string(), json!(row.acceptance));
        obj.insert("method".to_string(), json!(row.method));
        obj.insert("model".to_string(), json!(row.model));
        obj.insert("effort".to_string(), json!(row.effort));
        obj.insert("profile".to_string(), json!(row.profile));
        if let Some(ref objective) = row.objective {
            obj.insert("objective".to_string(), json!(objective));
        }
        if let Some(cp) = rows.iter().rev().find_map(|a| a.checkpoint.as_ref()) {
            let mut cp_obj = json!({
                "seq": cp.seq,
                "ref": cp.attempt_ref,
                "progress": cp.progress,
                "constraints": cp.constraints,
                "next_step": cp.next_step,
            });
            if cp.attempt_ref != row.attempt
                && let Some(m) = cp_obj.as_object_mut()
            {
                m.insert("prior_attempt".to_string(), json!(true));
            }
            obj.insert("checkpoint".to_string(), cp_obj);
        }
        if let Some(ref fb) = row.feedback {
            obj.insert("feedback".to_string(), json!(fb));
        }
        let latest_notes: Vec<i64> = rows
            .iter()
            .flat_map(|a| a.notes.iter().map(|n| n.seq))
            .filter(|s| *s > after)
            .collect();
        if let Some(&max_note) = latest_notes.iter().max() {
            obj.insert("note_events".to_string(), json!(latest_notes.len()));
            obj.insert("latest_note".to_string(), json!(max_note));
        }
        Ok(res)
    }

    /// Returns a pure `longhorizen_core::ledger::Attempt` projection for `events`.
    pub fn project_core_attempts(
        events: &[EventRecord],
    ) -> Result<Vec<longhorizen_core::ledger::Attempt>> {
        project_attempts(events).map_err(|e| anyhow!("{e}"))
    }
}

/// Resolves the effective session actor from environment variables or the explicit `session`.
pub fn session_actor(session: Option<&str>) -> Option<String> {
    if let Ok(card) = std::env::var("ENTOMATICAL_TASK") {
        let trimmed = card.trim();
        if !trimmed.is_empty() {
            return Some(format!("card/{trimmed}"));
        }
    }
    if let Ok(em) = std::env::var("ENTOMATICA_TASK") {
        let trimmed = em.trim();
        if !trimmed.is_empty() {
            return Some(format!("entomatica/{trimmed}"));
        }
    }
    session
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

/// Returns the default `~/.longhorizen` directory (honoring `USERPROFILE` or `HOME`).
pub fn default_horizon_dir() -> Option<PathBuf> {
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(PathBuf::from)?;
    Some(home.join(".longhorizen"))
}

/// Returns the default `~/.longhorizen/research.sqlite3` database path.
pub fn default_db_path() -> Option<PathBuf> {
    default_horizon_dir().map(|d| d.join("research.sqlite3"))
}

/// Returns the current UTC timestamp formatted as RFC 3339.
pub fn now_rfc3339() -> Result<String> {
    OffsetDateTime::now_utc()
        .format(&Rfc3339)
        .context("failed to format current UTC time as RFC 3339")
}

fn row_to_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<EventRecord> {
    let seq_raw: i64 = row.get(0)?;
    let project: String = row.get(1)?;
    let task: String = row.get(2)?;
    let kind: String = row.get(3)?;
    let actor: String = row.get(4)?;
    let received_iso: String = row.get(5)?;
    let request: String = row.get(6)?;
    let payload_str: String = row.get(7)?;
    let seq = EventSeq::new(seq_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Integer, Box::new(e))
    })?;
    let data: Value = serde_json::from_str(&payload_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(7, rusqlite::types::Type::Text, Box::new(e))
    })?;
    Ok(EventRecord {
        seq,
        project,
        task,
        kind,
        actor,
        received_iso,
        request,
        data,
    })
}

/// Raw checkpoint attached to an attempt.
#[derive(Debug, Clone)]
pub(crate) struct RawCheckpoint {
    pub seq: i64,
    pub attempt_ref: i64,
    pub progress: String,
    pub constraints: String,
    pub next_step: String,
}

/// Raw note attached to an attempt.
#[derive(Debug, Clone)]
pub(crate) struct RawNote {
    pub seq: i64,
}

/// Rich projected attempt view preserving event fields needed by `record`, `pending_view`,
/// `resume_view`, `outcomes_io`, and `governance_store`.
#[derive(Debug, Clone)]
pub(crate) struct RawAttemptMeta {
    pub attempt: i64,
    pub task: String,
    pub cohort: Cohort,
    pub state: AttemptState,
    pub started: String,
    pub reviewed: Option<String>,
    pub registrar: Option<String>,
    pub worker: Option<String>,
    pub reviewer: Option<String>,
    pub released_workers: Vec<String>,
    pub separate_workers: bool,
    pub claim: Option<i64>,
    pub release: Option<i64>,
    pub submission: Option<i64>,
    pub review: Option<i64>,
    pub call: Option<String>,
    pub series: Option<String>,
    pub side: Option<String>,
    pub factor: Option<String>,
    pub source_receipt: Option<i64>,
    pub pilot_version: Option<i64>,
    pub interrupted: bool,
    pub critical: Option<bool>,
    pub reopened: Option<bool>,
    pub verdict: Option<Verdict>,
    pub defect: Option<String>,
    pub evidence: Option<String>,
    pub acceptance: Option<String>,
    pub method: Option<String>,
    pub reuse: Option<i64>,
    pub feedback: Option<String>,
    pub result: Option<String>,
    pub objective: Option<String>,
    pub input_digest: Option<String>,
    pub source_group: Option<String>,
    pub model: String,
    pub effort: String,
    pub profile: String,
    pub family: String,
    pub operation: Option<String>,
    pub role: String,
    pub sources: String,
    pub risk: String,
    pub complexity: u8,
    pub difficulty: u8,
    pub tags: Vec<String>,
    pub tokens: Option<u64>,
    pub fresh: Option<u64>,
    pub seconds_val: Option<Value>,
    pub review_seconds_val: Option<Value>,
    pub quota_delta_pct_val: Option<Value>,
    pub review_timer: Option<i64>,
    pub original_tokens: Option<u64>,
    pub context_bytes: Option<u64>,
    pub notes: Vec<RawNote>,
    pub checkpoint: Option<RawCheckpoint>,
    pub extra: Map<String, Value>,
}

impl RawAttemptMeta {
    pub fn is_accepted(&self) -> bool {
        self.verdict == Some(Verdict::Pass)
            && !self.critical.unwrap_or(false)
            && !self.reopened.unwrap_or(false)
    }

    pub fn is_holdout(&self) -> bool {
        self.tags.iter().any(|t| t == "holdout")
            || self.extra.get("split").and_then(Value::as_str) == Some("holdout")
    }
}

/// Projects raw event records into [`RawAttemptMeta`] retaining all governance/IO fields.
pub(crate) fn project_raw_attempts(events: &[EventRecord]) -> Result<Vec<RawAttemptMeta>> {
    let mut attempts: Vec<RawAttemptMeta> = Vec::new();
    let mut by_seq: BTreeMap<i64, usize> = BTreeMap::new();
    let mut by_request: BTreeMap<String, usize> = BTreeMap::new();
    let mut classes: BTreeMap<String, Map<String, Value>> = BTreeMap::new();
    let mut timers: BTreeMap<i64, OffsetDateTime> = BTreeMap::new();

    for ev in events {
        if ev.kind == "archive" {
            continue;
        }
        let d = ev
            .data
            .as_object()
            .ok_or_else(|| anyhow!("event {} payload is not an object", ev.seq.get()))?;

        if ev.kind == "measurement" {
            let idx = d
                .get("ref")
                .and_then(|v| {
                    v.as_i64()
                        .and_then(|n| by_seq.get(&n).copied())
                        .or_else(|| v.as_str().and_then(|s| by_request.get(s).copied()))
                })
                .ok_or_else(|| anyhow!("measurement {} missing ref", ev.seq.get()))?;
            let att = attempts
                .get_mut(idx)
                .ok_or_else(|| anyhow!("measurement index out of bounds"))?;
            if let Some(orig) = d.get("original").and_then(Value::as_i64)
                && (att.task != ev.task || att.attempt != orig)
            {
                bail!("measurement belongs to another original");
            }
            apply_raw_patch(att, d);
            continue;
        }

        if ev.kind == "import" {
            let cohort = d
                .get("cohort")
                .and_then(Value::as_str)
                .and_then(Cohort::parse_str)
                .unwrap_or(Cohort::Production);
            let mut att = RawAttemptMeta {
                attempt: ev.seq.get(),
                task: ev.task.clone(),
                cohort,
                state: AttemptState::Reviewed,
                started: ev.received_iso.clone(),
                reviewed: d
                    .get("reviewed")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                registrar: None,
                worker: None,
                reviewer: Some("ledger".to_string()),
                released_workers: Vec::new(),
                separate_workers: false,
                claim: None,
                release: None,
                submission: None,
                review: None,
                call: None,
                series: None,
                side: None,
                factor: None,
                source_receipt: None,
                pilot_version: None,
                interrupted: false,
                critical: d.get("critical").and_then(Value::as_bool),
                reopened: d.get("reopened").and_then(Value::as_bool),
                verdict: d
                    .get("verdict")
                    .and_then(Value::as_str)
                    .and_then(Verdict::parse_str),
                defect: d
                    .get("defect")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                evidence: d
                    .get("evidence")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                acceptance: d
                    .get("acceptance")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                method: d
                    .get("method")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                reuse: None,
                feedback: None,
                result: None,
                objective: d
                    .get("objective")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                input_digest: d
                    .get("input_digest")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                source_group: d
                    .get("source_group")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                model: d
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                effort: d
                    .get("effort")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                profile: d
                    .get("profile")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                family: d
                    .get("family")
                    .and_then(Value::as_str)
                    .unwrap_or("general")
                    .to_string(),
                operation: d
                    .get("operation")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                role: d
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                sources: d
                    .get("sources")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                risk: d
                    .get("risk")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                complexity: d
                    .get("complexity")
                    .and_then(Value::as_u64)
                    .and_then(|v| u8::try_from(v).ok())
                    .unwrap_or(0),
                difficulty: d
                    .get("difficulty")
                    .and_then(Value::as_u64)
                    .and_then(|v| u8::try_from(v).ok())
                    .unwrap_or(0),
                tags: json_str_vec(d, "tags"),
                tokens: d.get("tokens").and_then(Value::as_u64),
                fresh: d.get("fresh").and_then(Value::as_u64),
                seconds_val: d.get("seconds").cloned(),
                review_seconds_val: d.get("review_seconds").cloned(),
                quota_delta_pct_val: d.get("quota_delta_pct").cloned(),
                review_timer: None,
                original_tokens: None,
                context_bytes: None,
                notes: Vec::new(),
                checkpoint: None,
                extra: d.clone(),
            };
            if let Some(recheck) = d.get("recheck").and_then(Value::as_str)
                && let Some(&prev_idx) = by_request.get(recheck)
                && let Some(prev) = attempts.get_mut(prev_idx)
            {
                prev.verdict = Some(Verdict::Environment);
            }
            let (nm, ne) = normalize_setting(&att.model, &att.effort);
            att.model = nm;
            att.effort = ne;
            let idx = attempts.len();
            attempts.push(att);
            by_seq.insert(ev.seq.get(), idx);
            by_request.insert(ev.request.clone(), idx);
            continue;
        }

        if ev.kind == "start" || ev.kind == "retry" {
            let mut merged = if ev.kind == "start" {
                let mut c = Map::new();
                for k in [
                    "family",
                    "operation",
                    "complexity",
                    "difficulty",
                    "tags",
                    "acceptance",
                    "role",
                    "sources",
                    "risk",
                    "objective",
                    "split",
                    "input_digest",
                    "source_group",
                ] {
                    if let Some(v) = d.get(k) {
                        c.insert(k.to_string(), v.clone());
                    }
                }
                classes.insert(ev.task.clone(), c.clone());
                c
            } else {
                classes
                    .get(&ev.task)
                    .cloned()
                    .ok_or_else(|| anyhow!("retry {} without prior start", ev.seq.get()))?
            };
            for (k, v) in d {
                merged.insert(k.clone(), v.clone());
            }
            let separate_workers = merged
                .get("separate_workers")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let call = merged
                .get("call")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string);
            let (nm, ne) = normalize_setting(
                merged
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown"),
                merged
                    .get("effort")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown"),
            );
            let att = RawAttemptMeta {
                attempt: ev.seq.get(),
                task: ev.task.clone(),
                cohort: if call.is_some() {
                    Cohort::Research
                } else {
                    Cohort::Live
                },
                state: AttemptState::Working,
                started: ev.received_iso.clone(),
                reviewed: None,
                registrar: if ev.kind == "start" && separate_workers {
                    Some(ev.actor.clone())
                } else {
                    None
                },
                worker: if ev.kind == "start" && separate_workers {
                    None
                } else {
                    Some(ev.actor.clone())
                },
                reviewer: None,
                released_workers: Vec::new(),
                separate_workers: ev.kind == "start" && separate_workers,
                claim: None,
                release: None,
                submission: None,
                review: None,
                call,
                series: merged
                    .get("series")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                side: merged
                    .get("side")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                factor: merged
                    .get("factor")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                source_receipt: merged.get("source_receipt").and_then(Value::as_i64),
                pilot_version: merged.get("pilot_version").and_then(Value::as_i64),
                interrupted: merged
                    .get("interrupted")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                critical: merged.get("critical").and_then(Value::as_bool),
                reopened: merged.get("reopened").and_then(Value::as_bool),
                verdict: None,
                defect: None,
                evidence: None,
                acceptance: merged
                    .get("acceptance")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                method: merged
                    .get("method")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                reuse: merged.get("reuse").and_then(Value::as_i64),
                feedback: merged
                    .get("feedback")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                result: None,
                objective: merged
                    .get("objective")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                input_digest: merged
                    .get("input_digest")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                source_group: merged
                    .get("source_group")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                model: nm,
                effort: ne,
                profile: merged
                    .get("profile")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                family: merged
                    .get("family")
                    .and_then(Value::as_str)
                    .unwrap_or("general")
                    .to_string(),
                operation: merged
                    .get("operation")
                    .and_then(Value::as_str)
                    .map(ToString::to_string),
                role: merged
                    .get("role")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                sources: merged
                    .get("sources")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                risk: merged
                    .get("risk")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_string(),
                complexity: merged
                    .get("complexity")
                    .and_then(Value::as_u64)
                    .and_then(|v| u8::try_from(v).ok())
                    .unwrap_or(0),
                difficulty: merged
                    .get("difficulty")
                    .and_then(Value::as_u64)
                    .and_then(|v| u8::try_from(v).ok())
                    .unwrap_or(0),
                tags: json_str_vec(&merged, "tags"),
                tokens: merged.get("tokens").and_then(Value::as_u64),
                fresh: merged.get("fresh").and_then(Value::as_u64),
                seconds_val: merged.get("seconds").cloned(),
                review_seconds_val: merged.get("review_seconds").cloned(),
                quota_delta_pct_val: merged.get("quota_delta_pct").cloned(),
                review_timer: None,
                original_tokens: merged.get("original_tokens").and_then(Value::as_u64),
                context_bytes: merged.get("context_bytes").and_then(Value::as_u64),
                notes: Vec::new(),
                checkpoint: None,
                extra: merged,
            };
            let idx = attempts.len();
            attempts.push(att);
            by_seq.insert(ev.seq.get(), idx);
            continue;
        }

        let target_ref = d
            .get("ref")
            .and_then(Value::as_i64)
            .ok_or_else(|| anyhow!("event {} missing numeric ref", ev.seq.get()))?;
        let idx = *by_seq
            .get(&target_ref)
            .ok_or_else(|| anyhow!("event {} unknown ref {target_ref}", ev.seq.get()))?;
        by_seq.insert(ev.seq.get(), idx);
        let att = attempts
            .get_mut(idx)
            .ok_or_else(|| anyhow!("attempt index out of bounds"))?;

        match ev.kind.as_str() {
            "claim" => {
                att.claim = Some(ev.seq.get());
                att.worker = Some(ev.actor.clone());
            }
            "release" => {
                if let Some(prev_w) = att.worker.take() {
                    att.released_workers.push(prev_w);
                }
                att.claim = None;
                att.release = Some(ev.seq.get());
            }
            "review_begin" => {
                if let Ok(rc) = OffsetDateTime::parse(ev.received_iso.trim(), &Rfc3339) {
                    timers.insert(ev.seq.get(), rc);
                }
            }
            "note" => {
                att.notes.push(RawNote { seq: ev.seq.get() });
            }
            "checkpoint" => {
                att.checkpoint = Some(RawCheckpoint {
                    seq: ev.seq.get(),
                    attempt_ref: target_ref,
                    progress: d
                        .get("progress")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    constraints: d
                        .get("constraints")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                    next_step: d
                        .get("next_step")
                        .and_then(Value::as_str)
                        .unwrap_or("")
                        .to_string(),
                });
            }
            "submit" | "recover" => {
                apply_raw_patch(att, d);
                att.submission = Some(ev.seq.get());
                att.state = AttemptState::Pending;
                att.result = d
                    .get("result")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                if let Some(b) = d.get("interrupted").and_then(Value::as_bool) {
                    att.interrupted = b;
                }
            }
            "review" | "correct" => {
                att.verdict = d
                    .get("verdict")
                    .and_then(Value::as_str)
                    .and_then(Verdict::parse_str);
                att.evidence = d
                    .get("evidence")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                att.defect = d
                    .get("defect")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                att.review = Some(ev.seq.get());
                att.state = AttemptState::Reviewed;
                att.reviewed = Some(ev.received_iso.clone());
                att.reviewer = Some(ev.actor.clone());
                if let Some(timer_id) = d.get("timer").and_then(Value::as_i64)
                    && let (Some(t0), Ok(t1)) = (
                        timers.get(&timer_id),
                        OffsetDateTime::parse(ev.received_iso.trim(), &Rfc3339),
                    )
                {
                    let diff_ms = (t1 - *t0).whole_milliseconds();
                    if diff_ms > 0
                        && let Ok(ms_u64) = u64::try_from(diff_ms)
                    {
                        let ms = longhorizen_core::types::MilliSeconds::new(ms_u64);
                        att.review_seconds_val = Some(ms_to_json_seconds(ms));
                        att.review_timer = Some(timer_id);
                    }
                } else if d.get("review_seconds").is_some_and(|v| !v.is_null()) {
                    att.review_timer = None;
                    att.review_seconds_val = d.get("review_seconds").cloned();
                }
                if let Some(c) = d.get("critical").and_then(Value::as_bool) {
                    att.critical = Some(c);
                }
                if let Some(r) = d.get("reopened").and_then(Value::as_bool) {
                    att.reopened = Some(r);
                }
            }
            _ => {}
        }
    }
    Ok(attempts)
}

fn apply_raw_patch(att: &mut RawAttemptMeta, d: &Map<String, Value>) {
    if let Some(t) = d.get("tokens").and_then(Value::as_u64) {
        att.tokens = Some(t);
    }
    if let Some(f) = d.get("fresh").and_then(Value::as_u64) {
        att.fresh = Some(f);
    }
    if let Some(s) = d.get("seconds").filter(|v| !v.is_null()) {
        att.seconds_val = Some(s.clone());
    }
    if let Some(q) = d.get("quota_delta_pct").filter(|v| !v.is_null()) {
        att.quota_delta_pct_val = Some(q.clone());
    }
    if let Some(m) = d.get("model").and_then(Value::as_str) {
        let e = d
            .get("effort")
            .and_then(Value::as_str)
            .unwrap_or(&att.effort);
        let (nm, ne) = normalize_setting(m, e);
        att.model = nm;
        att.effort = ne;
    } else if let Some(e) = d.get("effort").and_then(Value::as_str) {
        let (nm, ne) = normalize_setting(&att.model, e);
        att.model = nm;
        att.effort = ne;
    }
    for (k, v) in d {
        if k != "ref" && k != "original" {
            att.extra.insert(k.clone(), v.clone());
        }
    }
}

fn json_str_vec(d: &Map<String, Value>, key: &str) -> Vec<String> {
    d.get(key)
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(ToString::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Formats integer milliseconds as an exact JSON number (integer when divisible by 1000).
pub(crate) fn ms_to_json_seconds(ms: longhorizen_core::types::MilliSeconds) -> Value {
    let raw = ms.get();
    if raw.is_multiple_of(1_000) {
        return Value::Number(serde_json::Number::from(raw / 1_000));
    }
    let text = ms.to_seconds_decimal_string();
    serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text))
}
