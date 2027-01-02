//! Peer aggregate snapshot exchange and external coverage receipts matching `hub_io.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use crate::longhorizen_core::canonical_json::{canonical_py_json, digest_value};
use crate::longhorizen_core::ledger::{is_holdout, project_attempts};
use crate::longhorizen_core::normalize::valid_model;
use crate::longhorizen_core::types::{AttemptState, Cohort, Effort, Family, Operation, Verdict};
use crate::longhorizen_core::util::parse_lower_hex;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::longhorizen_store::db::{HubDb, now_rfc3339};
use crate::longhorizen_store::outcomes_io::write_once;
use crate::longhorizen_store::util::{random_hex, read_json_bom};

/// Aggregate dimensions exported and verified in peer snapshot rows.
pub const PEER_DIMS: [&str; 7] = ["family", "operation", "complexity", "difficulty", "model", "effort", "stage"];

const EXCHANGE_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS nodes(project TEXT PRIMARY KEY, origin TEXT UNIQUE);
CREATE TABLE IF NOT EXISTS peers(project TEXT, origin TEXT, through_seq INTEGER, payload TEXT, PRIMARY KEY(project, origin));
CREATE TABLE IF NOT EXISTS peer_receipts(seq INTEGER PRIMARY KEY, project TEXT, origin TEXT, received TEXT, checksum TEXT, supersedes INTEGER, payload TEXT, UNIQUE(project, origin, checksum));
";

/// Audit receipt returned when recording a peer snapshot or coverage payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExchangeReceipt {
    /// Receipt sequence ID in `peer_receipts`.
    pub receipt: i64,
    /// `true` if newly inserted, `false` if identical checksum already recorded.
    pub changed: bool,
    /// Prior receipt sequence ID superseded for the same `(project, origin)`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<i64>,
}

/// Summary returned by [`share`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareSummary {
    /// Number of aggregate rows written.
    pub rows: usize,
    /// Number of reviewed live non-holdout attempts omitted due to invalid dimensions.
    pub omitted: usize,
    /// Latest event sequence included.
    pub through: i64,
}

/// Summary returned by [`receive`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReceiveSummary {
    /// Receipt sequence ID in `peer_receipts`.
    pub receipt: i64,
    /// `true` if payload differed from prior stored peer state.
    pub changed: bool,
    /// Prior receipt sequence ID superseded for this peer origin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<i64>,
    /// Number of aggregate rows in the received snapshot (when changed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rows: Option<usize>,
    /// Number of omitted rows declared in the received snapshot (when changed).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub omitted: Option<i64>,
}

/// Result returned by [`coverage`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CoverageResult {
    /// Receipt sequence ID in `peer_receipts`.
    pub receipt: i64,
    /// `true` if newly inserted.
    pub changed: bool,
    /// Prior receipt sequence ID superseded for this coverage origin.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub supersedes: Option<i64>,
    /// Verified coverage payload object.
    pub coverage: Value,
}

/// Read-only view returned by [`peers`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeersView {
    /// Audit receipt metadata ordered by `seq`.
    pub receipts: Vec<Value>,
    /// Latest coverage payload stored under the requested `coverage_origin`.
    pub coverage: Option<Value>,
    /// Column labels for snapshot rows (`[...PEER_DIMS, "verdict", "count"]`).
    pub columns: Vec<String>,
    /// Latest peer aggregate snapshots ordered by `origin`.
    pub snapshots: Vec<Value>,
}

type WireRow = (String, String, i64, i64, String, String, String, String, i64);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PeerSnapshotWire {
    version: i64, origin: String, through: i64, omitted: i64, rows: Vec<WireRow>, digest: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CoverageCountsWire {
    ordinary: i64, native: i64, explicit_effort: i64,
    checks_passed: i64, checks_failed: i64, checks_other: i64, checks_absent: i64, duplicate: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct CoverageWire {
    boards: i64, root_errors: i64, read_errors: i64, links: i64, excluded: i64,
    parse_errors: i64, review_files: i64, research: String, counts: CoverageCountsWire,
}

/// Ensures `nodes`, `peers`, and `peer_receipts` tables exist.
pub fn ensure_exchange_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(EXCHANGE_SCHEMA_SQL).context("failed to initialize peer exchange schema")
}

fn ensure_node_origin(conn: &Connection, project: &str) -> Result<String> {
    conn.prepare_cached("INSERT OR IGNORE INTO nodes(project, origin) VALUES (?1, ?2)")?
        .execute(params![project, random_hex(16)?])?;
    Ok(conn.prepare_cached("SELECT origin FROM nodes WHERE project=?1")?.query_row(params![project], |r| r.get(0))?)
}

fn peer_audit(conn: &Connection, project: &str, origin: &str, value: &Value) -> Result<ExchangeReceipt> {
    let ck = digest_value(value).map_err(|e| anyhow!("failed to digest peer payload: {e}"))?.to_hex();
    if let Some(old_seq) = conn
        .prepare_cached("SELECT seq FROM peer_receipts WHERE project=?1 AND origin=?2 AND checksum=?3")?
        .query_row(params![project, origin, ck], |r| r.get::<_, i64>(0))
        .optional()?
    {
        return Ok(ExchangeReceipt { receipt: old_seq, changed: false, supersedes: None });
    }
    let prev: Option<i64> = conn
        .prepare_cached("SELECT MAX(seq) FROM peer_receipts WHERE project=?1 AND origin=?2")?
        .query_row(params![project, origin], |r| r.get(0))?;
    let encoded = canonical_py_json(value).map_err(|e| anyhow!("failed to encode peer payload: {e}"))?;
    conn.prepare_cached(
        "INSERT INTO peer_receipts(project, origin, received, checksum, supersedes, payload) VALUES (?1,?2,?3,?4,?5,?6)",
    )?
    .execute(params![project, origin, now_rfc3339()?, ck, prev, encoded])?;
    Ok(ExchangeReceipt { receipt: conn.last_insert_rowid(), changed: true, supersedes: prev })
}

fn valid_peer_key(fam: &str, op: &str, comp: i64, diff: i64, model: &str, effort: &str, stage: &str) -> bool {
    Family::parse_str(fam).is_some()
        && (op == "unknown" || Operation::parse_str(op).is_some())
        && (1..=5).contains(&comp)
        && (1..=5).contains(&diff)
        && valid_model(model)
        && Effort::parse_str(effort).is_some()
        && matches!(stage, "start" | "retry" | "environment")
}

fn valid_research_label(s: &str) -> bool {
    matches!(s, "database-absent" | "reader-unavailable" | "reader-error")
        || s.strip_prefix("matched-projects-").is_some_and(|r| !r.is_empty() && r.bytes().all(|b| b.is_ascii_digit()))
}

/// Exports aggregate reviewed live non-holdout counts for `project` to `path` without overwriting.
pub fn share(db: &mut HubDb, project: &str, path: &Path) -> Result<ShareSummary> {
    let tx = db.transaction()?;
    ensure_exchange_tables(tx.conn())?;
    let own = ensure_node_origin(tx.conn(), project)?;
    let events = db.history(project, None, None)?;
    let through = events.last().map_or(0, |e| e.seq.get());
    let attempts = project_attempts(&events).map_err(|e| anyhow!("{e}"))?;

    let (mut counts, mut omitted) = (BTreeMap::new(), 0usize);
    for a in attempts.iter().filter(|a| a.cohort == Cohort::Live && a.state == AttemptState::Reviewed && !is_holdout(a)) {
        let (op, comp, diff, stage) = (a.operation.as_deref().unwrap_or("unknown"), i64::from(a.complexity), i64::from(a.difficulty), a.stage.as_str());
        if let Some(v) = a.verdict.filter(|_| valid_peer_key(&a.family, op, comp, diff, &a.model, &a.effort, stage)) {
            let slot = counts.entry((&a.family, op, comp, diff, &a.model, &a.effort, stage, v.as_str())).or_insert(0u64);
            *slot = slot.saturating_add(1);
        } else {
            omitted = omitted.saturating_add(1);
        }
    }
    let rows: Vec<Value> = counts.into_iter().map(|((f, o, c, d, m, e, s, v), n)| json!([f, o, c, d, m, e, s, v, n])).collect();
    let row_count = rows.len();
    let mut payload = json!({ "version": 1, "origin": own, "through": through, "omitted": omitted, "rows": rows });
    let ck = digest_value(&payload).map_err(|e| anyhow!("failed to digest share snapshot: {e}"))?.to_hex();
    if let Some(obj) = payload.as_object_mut() { obj.insert("digest".into(), Value::String(ck)); }
    if !write_once(path, &serde_json::to_vec(&payload)?)? {
        bail!("share target already exists: {}", path.display());
    }
    tx.commit()?;
    Ok(ShareSummary { rows: row_count, omitted, through })
}

/// Verifies and imports a peer snapshot JSON file into `peers` and `peer_receipts`.
pub fn receive(db: &mut HubDb, project: &str, path: &Path) -> Result<ReceiveSummary> {
    let mut val = read_json_bom(path)?;
    let snap: PeerSnapshotWire = serde_json::from_value(val.clone()).context("unexpected peer snapshot fields")?;
    if snap.version != 1 || snap.through < 0 || snap.omitted < 0 || parse_lower_hex::<16>(&snap.origin).is_err() {
        bail!("invalid snapshot version, bounds, or origin identity");
    }
    let mut seen = BTreeSet::new();
    for (fam, op, comp, diff, model, effort, stage, verdict, count) in &snap.rows {
        if !valid_peer_key(fam, op, *comp, *diff, model, effort, stage) || Verdict::parse_str(verdict).is_none() || *count <= 0 {
            bail!("unexpected aggregate row in peer snapshot");
        }
        if !seen.insert((fam, op, *comp, *diff, model, effort, stage, verdict)) {
            bail!("duplicate aggregate row in peer snapshot");
        }
    }
    if let Some(obj) = val.as_object_mut() { obj.remove("digest"); }
    if snap.digest != digest_value(&val).map_err(|e| anyhow!("failed to verify snapshot digest: {e}"))?.to_hex() {
        bail!("peer snapshot checksum mismatch");
    }

    let tx = db.transaction()?;
    ensure_exchange_tables(tx.conn())?;
    if snap.origin == ensure_node_origin(tx.conn(), project)? {
        bail!("this project's own snapshot cannot be imported");
    }
    let encoded = canonical_py_json(&val).map_err(|e| anyhow!("failed to encode peer snapshot: {e}"))?;
    let saved: Option<(i64, String)> = tx
        .conn()
        .prepare_cached("SELECT through_seq, payload FROM peers WHERE project=?1 AND origin=?2")?
        .query_row(params![project, &snap.origin], |r| Ok((r.get(0)?, r.get(1)?)))
        .optional()?;
    if let Some((saved_through, saved_payload)) = saved {
        if saved_payload == encoded {
            let rec = peer_audit(tx.conn(), project, &snap.origin, &val)?;
            tx.commit()?;
            return Ok(ReceiveSummary { receipt: rec.receipt, changed: false, supersedes: rec.supersedes, rows: None, omitted: None });
        }
        if saved_through >= snap.through { bail!("stale or conflicting peer data"); }
    }
    tx.conn()
        .prepare_cached("INSERT OR REPLACE INTO peers(project, origin, through_seq, payload) VALUES (?1,?2,?3,?4)")?
        .execute(params![project, &snap.origin, snap.through, encoded])?;
    let rec = peer_audit(tx.conn(), project, &snap.origin, &val)?;
    tx.commit()?;
    Ok(ReceiveSummary {
        receipt: rec.receipt, changed: rec.changed, supersedes: rec.supersedes,
        rows: Some(snap.rows.len()), omitted: Some(snap.omitted),
    })
}

/// Returns stored peer receipts, peer snapshots, and the latest coverage record for `coverage_origin`.
pub fn peers(db: &mut HubDb, project: &str, coverage_origin: &str) -> Result<PeersView> {
    let tx = db.transaction()?;
    ensure_exchange_tables(tx.conn())?;
    let _ = ensure_node_origin(tx.conn(), project)?;

    let coverage_val = tx
        .conn()
        .prepare_cached("SELECT payload FROM peer_receipts WHERE project=?1 AND origin=?2 ORDER BY seq DESC LIMIT 1")?
        .query_row(params![project, coverage_origin], |r| r.get::<_, String>(0))
        .optional()?
        .map(|s| serde_json::from_str::<Value>(&s))
        .transpose()?;

    let mut receipts = Vec::new();
    {
        let mut stmt = tx.conn().prepare_cached(
            "SELECT seq, origin, received, checksum, supersedes FROM peer_receipts WHERE project=?1 ORDER BY seq",
        )?;
        for item in stmt.query_map(params![project], |r| {
            Ok(json!({
                "seq": r.get::<_, i64>(0)?, "origin": r.get::<_, String>(1)?,
                "received": r.get::<_, String>(2)?, "checksum": r.get::<_, String>(3)?,
                "supersedes": r.get::<_, Option<i64>>(4)?,
            }))
        })? {
            receipts.push(item?);
        }
    }
    let mut snapshots = Vec::new();
    {
        let mut stmt = tx.conn().prepare_cached("SELECT payload FROM peers WHERE project=?1 ORDER BY origin")?;
        for item in stmt.query_map(params![project], |r| r.get::<_, String>(0))? {
            snapshots.push(serde_json::from_str::<Value>(&item?)?);
        }
    }
    tx.commit()?;
    let columns = PEER_DIMS.iter().copied().chain(["verdict", "count"]).map(str::to_owned).collect();
    Ok(PeersView { receipts, coverage: coverage_val, columns, snapshots })
}

/// Validates an aggregate external coverage JSON file and appends it to `peer_receipts` under `coverage_origin`.
pub fn coverage(db: &mut HubDb, project: &str, path: &Path, coverage_origin: &str) -> Result<CoverageResult> {
    if coverage_origin.trim().is_empty() { bail!("coverage_origin must be non-empty"); }
    let data = read_json_bom(path)?;
    let cov: CoverageWire = serde_json::from_value(data.clone()).context("expected only aggregate coverage keys")?;
    if !valid_research_label(&cov.research) { bail!("unexpected coverage research label '{}'", cov.research); }
    let c = &cov.counts;
    let nums = [
        cov.boards, cov.root_errors, cov.read_errors, cov.links, cov.excluded, cov.parse_errors, cov.review_files,
        c.ordinary, c.native, c.explicit_effort, c.checks_passed, c.checks_failed, c.checks_other, c.checks_absent, c.duplicate,
    ];
    if nums.iter().any(|&n| n < 0) { bail!("expected nonnegative integers in coverage payload"); }
    let tot = c.ordinary.checked_add(c.native).ok_or_else(|| anyhow!("coverage total overflow"))?;
    let checks_sum = c.checks_passed.checked_add(c.checks_failed)
        .and_then(|v| v.checked_add(c.checks_other))
        .and_then(|v| v.checked_add(c.checks_absent))
        .ok_or_else(|| anyhow!("coverage checks sum overflow"))?;
    if c.explicit_effort > tot || checks_sum != tot { bail!("coverage totals do not reconcile"); }

    let tx = db.transaction()?;
    ensure_exchange_tables(tx.conn())?;
    let _ = ensure_node_origin(tx.conn(), project)?;
    let rec = peer_audit(tx.conn(), project, coverage_origin, &data)?;
    tx.commit()?;
    Ok(CoverageResult { receipt: rec.receipt, changed: rec.changed, supersedes: rec.supersedes, coverage: data })
}
