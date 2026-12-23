//! Peer aggregate snapshot exchange and external coverage receipts matching `hub_io.py`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use longhorizen_core::canonical_json::{canonical_py_json, digest_value};
use longhorizen_core::ledger::project_attempts;
use longhorizen_core::normalize::valid_model;
use longhorizen_core::types::{AttemptState, Cohort, Effort, Family, Operation, Verdict};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::db::{HubDb, now_rfc3339};
use crate::outcomes_io::write_once;

/// Aggregate dimensions exported and verified in peer snapshot rows.
pub const PEER_DIMS: [&str; 7] = [
    "family",
    "operation",
    "complexity",
    "difficulty",
    "model",
    "effort",
    "stage",
];

const EXCHANGE_SCHEMA_SQL: &str = "
CREATE TABLE IF NOT EXISTS nodes(
    project TEXT PRIMARY KEY,
    origin TEXT UNIQUE
);
CREATE TABLE IF NOT EXISTS peers(
    project TEXT,
    origin TEXT,
    through_seq INTEGER,
    payload TEXT,
    PRIMARY KEY(project, origin)
);
CREATE TABLE IF NOT EXISTS peer_receipts(
    seq INTEGER PRIMARY KEY,
    project TEXT,
    origin TEXT,
    received TEXT,
    checksum TEXT,
    supersedes INTEGER,
    payload TEXT,
    UNIQUE(project, origin, checksum)
);
";

const COVERAGE_KEYS: &[&str] = &[
    "boards",
    "rootErrors",
    "readErrors",
    "links",
    "excluded",
    "parseErrors",
    "reviewFiles",
];

const COVERAGE_COUNTS_KEYS: &[&str] = &[
    "ordinary",
    "native",
    "explicitEffort",
    "checksPassed",
    "checksFailed",
    "checksOther",
    "checksAbsent",
    "duplicate",
];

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

/// Ensures `nodes`, `peers`, and `peer_receipts` tables exist.
pub fn ensure_exchange_tables(conn: &Connection) -> Result<()> {
    conn.execute_batch(EXCHANGE_SCHEMA_SQL)
        .context("failed to initialize peer exchange schema")
}

fn ensure_node_origin(conn: &Connection, project: &str) -> Result<String> {
    let mut buf = [0u8; 16];
    getrandom::fill(&mut buf).map_err(|e| anyhow!("getrandom failed: {e}"))?;
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut candidate = String::with_capacity(32);
    for b in buf {
        candidate.push(char::from(HEX[usize::from(b >> 4)]));
        candidate.push(char::from(HEX[usize::from(b & 0x0f)]));
    }
    conn.execute(
        "INSERT OR IGNORE INTO nodes(project, origin) VALUES (?1, ?2)",
        params![project, candidate],
    )?;
    let own: String = conn.query_row(
        "SELECT origin FROM nodes WHERE project=?1",
        params![project],
        |r| r.get(0),
    )?;
    Ok(own)
}

fn peer_audit(
    conn: &Connection,
    project: &str,
    origin: &str,
    value: &Value,
) -> Result<ExchangeReceipt> {
    let ck = digest_value(value)
        .map_err(|e| anyhow!("failed to digest peer payload: {e}"))?
        .to_hex();
    if let Some(old_seq) = conn
        .query_row(
            "SELECT seq FROM peer_receipts WHERE project=?1 AND origin=?2 AND checksum=?3",
            params![project, origin, ck],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
    {
        return Ok(ExchangeReceipt {
            receipt: old_seq,
            changed: false,
            supersedes: None,
        });
    }
    let prev: Option<i64> = conn.query_row(
        "SELECT MAX(seq) FROM peer_receipts WHERE project=?1 AND origin=?2",
        params![project, origin],
        |r| r.get(0),
    )?;
    let encoded =
        canonical_py_json(value).map_err(|e| anyhow!("failed to encode peer payload: {e}"))?;
    let received = now_rfc3339()?;
    conn.execute(
        "INSERT INTO peer_receipts(project, origin, received, checksum, supersedes, payload) \
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![project, origin, received, ck, prev, encoded],
    )?;
    let seq = conn.last_insert_rowid();
    Ok(ExchangeReceipt {
        receipt: seq,
        changed: true,
        supersedes: prev,
    })
}

fn is_valid_hex_32(s: &str) -> bool {
    s.len() == 32
        && s.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn valid_peer_key(
    family: &str,
    operation: &str,
    complexity: i64,
    difficulty: i64,
    model: &str,
    effort: &str,
    stage: &str,
) -> bool {
    Family::parse_str(family).is_some()
        && (operation == "unknown" || Operation::parse_str(operation).is_some())
        && (1..=5).contains(&complexity)
        && (1..=5).contains(&difficulty)
        && valid_model(model)
        && Effort::parse_str(effort).is_some()
        && matches!(stage, "start" | "retry" | "environment")
}

fn valid_research_label(s: &str) -> bool {
    if matches!(s, "database-absent" | "reader-unavailable" | "reader-error") {
        return true;
    }
    if let Some(rest) = s.strip_prefix("matched-projects-") {
        return !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit());
    }
    false
}

/// Exports aggregate reviewed live non-holdout counts for `project` to `path` without overwriting.
pub fn share(db: &mut HubDb, project: &str, path: &Path) -> Result<ShareSummary> {
    let tx = db.transaction()?;
    ensure_exchange_tables(tx.conn())?;
    let own = ensure_node_origin(tx.conn(), project)?;
    let events = db.history(project, None, None)?;
    let through = events.last().map_or(0, |e| e.seq.get());
    let attempts = project_attempts(&events).map_err(|e| anyhow!("{e}"))?;

    type AggKey = (String, String, i64, i64, String, String, String, String);
    let mut counts: BTreeMap<AggKey, u64> = BTreeMap::new();
    let mut omitted = 0usize;

    for a in &attempts {
        if a.cohort != Cohort::Live
            || a.state != AttemptState::Reviewed
            || longhorizen_core::ledger::is_holdout(a)
        {
            continue;
        }
        let op = a.operation.as_deref().unwrap_or("unknown");
        let comp = i64::from(a.complexity);
        let diff = i64::from(a.difficulty);
        let stage = a.stage.as_str();
        let Some(verdict) = a.verdict else {
            omitted = omitted.saturating_add(1);
            continue;
        };
        if valid_peer_key(&a.family, op, comp, diff, &a.model, &a.effort, stage) {
            let key = (
                a.family.clone(),
                op.to_string(),
                comp,
                diff,
                a.model.clone(),
                a.effort.clone(),
                stage.to_string(),
                verdict.as_str().to_string(),
            );
            let slot = counts.entry(key).or_insert(0);
            *slot = slot.saturating_add(1);
        } else {
            omitted = omitted.saturating_add(1);
        }
    }

    let rows: Vec<Value> = counts
        .into_iter()
        .map(
            |((fam, op, comp, diff, model, effort, stage, verdict), n)| {
                json!([fam, op, comp, diff, model, effort, stage, verdict, n])
            },
        )
        .collect();
    let row_count = rows.len();

    let payload = json!({
        "version": 1,
        "origin": own,
        "through": through,
        "omitted": omitted,
        "rows": rows,
    });
    let ck = digest_value(&payload)
        .map_err(|e| anyhow!("failed to digest share snapshot: {e}"))?
        .to_hex();
    let mut full = payload;
    if let Some(obj) = full.as_object_mut() {
        obj.insert("digest".to_string(), Value::String(ck));
    }
    let bytes = serde_json::to_vec(&full).context("failed to serialize share snapshot")?;
    let created = write_once(path, &bytes)?;
    if !created {
        bail!("share target already exists: {}", path.display());
    }
    tx.commit()?;
    Ok(ShareSummary {
        rows: row_count,
        omitted,
        through,
    })
}

/// Verifies and imports a peer snapshot JSON file into `peers` and `peer_receipts`.
pub fn receive(db: &mut HubDb, project: &str, path: &Path) -> Result<ReceiveSummary> {
    let text = fs::read_to_string(path)
        .with_context(|| format!("failed to read peer snapshot {}", path.display()))?;
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let mut val: Value = serde_json::from_str(stripped)
        .with_context(|| format!("invalid JSON in peer snapshot {}", path.display()))?;

    let expected_keys: BTreeSet<&str> =
        ["version", "origin", "through", "omitted", "rows", "digest"]
            .into_iter()
            .collect();
    let obj = val
        .as_object_mut()
        .ok_or_else(|| anyhow!("peer snapshot must be a JSON object"))?;
    let actual_keys: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    if actual_keys != expected_keys {
        bail!("unexpected peer snapshot fields");
    }

    let ck = obj
        .remove("digest")
        .and_then(|v| v.as_str().map(ToString::to_string))
        .ok_or_else(|| anyhow!("missing string digest"))?;
    let version = obj.get("version").and_then(Value::as_i64);
    let origin = obj
        .get("origin")
        .and_then(Value::as_str)
        .map(ToString::to_string)
        .ok_or_else(|| anyhow!("missing origin string"))?;
    let through = obj
        .get("through")
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
        .ok_or_else(|| anyhow!("invalid through integer"))?;
    let omitted = obj
        .get("omitted")
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
        .ok_or_else(|| anyhow!("invalid omitted integer"))?;
    let rows_len = {
        let rows = obj
            .get("rows")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("rows must be an array"))?;
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for row in rows {
            let arr = row
                .as_array()
                .ok_or_else(|| anyhow!("snapshot row must be an array"))?;
            if arr.len() != 9 {
                bail!("snapshot row must contain 9 elements");
            }
            let fam = arr[0].as_str().ok_or_else(|| anyhow!("invalid family"))?;
            let op = arr[1]
                .as_str()
                .ok_or_else(|| anyhow!("invalid operation"))?;
            let comp = arr[2]
                .as_i64()
                .ok_or_else(|| anyhow!("invalid complexity"))?;
            let diff = arr[3]
                .as_i64()
                .ok_or_else(|| anyhow!("invalid difficulty"))?;
            let model = arr[4].as_str().ok_or_else(|| anyhow!("invalid model"))?;
            let effort = arr[5].as_str().ok_or_else(|| anyhow!("invalid effort"))?;
            let stage = arr[6].as_str().ok_or_else(|| anyhow!("invalid stage"))?;
            let verdict = arr[7].as_str().ok_or_else(|| anyhow!("invalid verdict"))?;
            let count = arr[8].as_i64().ok_or_else(|| anyhow!("invalid count"))?;
            if !valid_peer_key(fam, op, comp, diff, model, effort, stage)
                || Verdict::parse_str(verdict).is_none()
                || count <= 0
            {
                bail!("unexpected aggregate row in peer snapshot");
            }
            let key_str =
                format!("{fam}\0{op}\0{comp}\0{diff}\0{model}\0{effort}\0{stage}\0{verdict}");
            if !seen.insert(key_str) {
                bail!("duplicate aggregate row in peer snapshot");
            }
        }
        rows.len()
    };

    if version != Some(1) || !is_valid_hex_32(&origin) {
        bail!("invalid snapshot version or origin identity");
    }
    let computed = digest_value(&val)
        .map_err(|e| anyhow!("failed to verify snapshot digest: {e}"))?
        .to_hex();
    if ck != computed {
        bail!("peer snapshot checksum mismatch");
    }

    let tx = db.transaction()?;
    ensure_exchange_tables(tx.conn())?;
    let own = ensure_node_origin(tx.conn(), project)?;
    if origin == own {
        bail!("this project's own snapshot cannot be imported");
    }

    let encoded =
        canonical_py_json(&val).map_err(|e| anyhow!("failed to encode peer snapshot: {e}"))?;
    let saved: Option<(i64, String)> = tx
        .conn()
        .query_row(
            "SELECT through_seq, payload FROM peers WHERE project=?1 AND origin=?2",
            params![project, origin],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    if let Some((saved_through, saved_payload)) = saved {
        if saved_payload == encoded {
            let rec = peer_audit(tx.conn(), project, &origin, &val)?;
            tx.commit()?;
            return Ok(ReceiveSummary {
                receipt: rec.receipt,
                changed: false,
                supersedes: rec.supersedes,
                rows: None,
                omitted: None,
            });
        }
        if saved_through >= through {
            bail!("stale or conflicting peer data");
        }
    }

    tx.conn().execute(
        "INSERT OR REPLACE INTO peers(project, origin, through_seq, payload) \
         VALUES (?1, ?2, ?3, ?4)",
        params![project, origin, through, encoded],
    )?;
    let rec = peer_audit(tx.conn(), project, &origin, &val)?;
    tx.commit()?;

    Ok(ReceiveSummary {
        receipt: rec.receipt,
        changed: rec.changed,
        supersedes: rec.supersedes,
        rows: Some(rows_len),
        omitted: Some(omitted),
    })
}

/// Returns stored peer receipts, peer snapshots, and the latest coverage record for `coverage_origin`.
pub fn peers(db: &mut HubDb, project: &str, coverage_origin: &str) -> Result<PeersView> {
    let tx = db.transaction()?;
    ensure_exchange_tables(tx.conn())?;
    let _own = ensure_node_origin(tx.conn(), project)?;

    let last_cov: Option<String> = tx
        .conn()
        .query_row(
            "SELECT payload FROM peer_receipts WHERE project=?1 AND origin=?2 ORDER BY seq DESC LIMIT 1",
            params![project, coverage_origin],
            |r| r.get(0),
        )
        .optional()?;
    let coverage_val = match last_cov {
        Some(s) => Some(serde_json::from_str::<Value>(&s)?),
        None => None,
    };

    let mut receipts = Vec::new();
    {
        let mut stmt = tx.conn().prepare(
            "SELECT seq, origin, received, checksum, supersedes \
             FROM peer_receipts WHERE project=?1 ORDER BY seq",
        )?;
        let iter = stmt.query_map(params![project], |r| {
            Ok(json!({
                "seq": r.get::<_, i64>(0)?,
                "origin": r.get::<_, String>(1)?,
                "received": r.get::<_, String>(2)?,
                "checksum": r.get::<_, String>(3)?,
                "supersedes": r.get::<_, Option<i64>>(4)?,
            }))
        })?;
        for item in iter {
            receipts.push(item?);
        }
    }

    let mut snapshots = Vec::new();
    {
        let mut stmt = tx
            .conn()
            .prepare("SELECT payload FROM peers WHERE project=?1 ORDER BY origin")?;
        let iter = stmt.query_map(params![project], |r| r.get::<_, String>(0))?;
        for item in iter {
            snapshots.push(serde_json::from_str::<Value>(&item?)?);
        }
    }

    tx.commit()?;

    let mut columns: Vec<String> = PEER_DIMS.iter().map(|s| (*s).to_string()).collect();
    columns.push("verdict".to_string());
    columns.push("count".to_string());

    Ok(PeersView {
        receipts,
        coverage: coverage_val,
        columns,
        snapshots,
    })
}

/// Validates an aggregate external coverage JSON file and appends it to `peer_receipts`
/// under `coverage_origin`.
pub fn coverage(
    db: &mut HubDb,
    project: &str,
    path: &Path,
    coverage_origin: &str,
) -> Result<CoverageResult> {
    if coverage_origin.trim().is_empty() {
        bail!("coverage_origin must be non-empty");
    }
    let text = fs::read_to_string(path)
        .with_context(|| format!("failed to read coverage file {}", path.display()))?;
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let data: Value = serde_json::from_str(stripped)
        .with_context(|| format!("invalid JSON in coverage file {}", path.display()))?;

    let obj = data
        .as_object()
        .ok_or_else(|| anyhow!("coverage payload must be a JSON object"))?;
    let mut expected_top: BTreeSet<&str> = COVERAGE_KEYS.iter().copied().collect();
    expected_top.insert("counts");
    expected_top.insert("research");
    let actual_top: BTreeSet<&str> = obj.keys().map(String::as_str).collect();
    if actual_top != expected_top {
        bail!("expected only aggregate coverage keys");
    }

    let research = obj
        .get("research")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("coverage research field must be a string"))?;
    if !valid_research_label(research) {
        bail!("unexpected coverage research label '{research}'");
    }

    for &k in COVERAGE_KEYS {
        let _ = req_nonneg_i64(obj, k)?;
    }
    let counts = obj
        .get("counts")
        .and_then(Value::as_object)
        .ok_or_else(|| anyhow!("coverage counts must be an object"))?;
    let expected_c: BTreeSet<&str> = COVERAGE_COUNTS_KEYS.iter().copied().collect();
    let actual_c: BTreeSet<&str> = counts.keys().map(String::as_str).collect();
    if actual_c != expected_c {
        bail!("unexpected coverage counts keys");
    }
    let ordinary = req_nonneg_i64(counts, "ordinary")?;
    let native = req_nonneg_i64(counts, "native")?;
    let explicit_effort = req_nonneg_i64(counts, "explicitEffort")?;
    let checks_passed = req_nonneg_i64(counts, "checksPassed")?;
    let checks_failed = req_nonneg_i64(counts, "checksFailed")?;
    let checks_other = req_nonneg_i64(counts, "checksOther")?;
    let checks_absent = req_nonneg_i64(counts, "checksAbsent")?;
    let _duplicate = req_nonneg_i64(counts, "duplicate")?;

    let tot = ordinary
        .checked_add(native)
        .ok_or_else(|| anyhow!("coverage total overflow"))?;
    let checks_sum = checks_passed
        .checked_add(checks_failed)
        .and_then(|v| v.checked_add(checks_other))
        .and_then(|v| v.checked_add(checks_absent))
        .ok_or_else(|| anyhow!("coverage checks sum overflow"))?;
    if explicit_effort > tot || checks_sum != tot {
        bail!("coverage totals do not reconcile");
    }

    let tx = db.transaction()?;
    ensure_exchange_tables(tx.conn())?;
    let _own = ensure_node_origin(tx.conn(), project)?;
    let rec = peer_audit(tx.conn(), project, coverage_origin, &data)?;
    tx.commit()?;

    Ok(CoverageResult {
        receipt: rec.receipt,
        changed: rec.changed,
        supersedes: rec.supersedes,
        coverage: data,
    })
}

fn req_nonneg_i64(obj: &Map<String, Value>, key: &str) -> Result<i64> {
    obj.get(key)
        .and_then(Value::as_i64)
        .filter(|n| *n >= 0)
        .ok_or_else(|| anyhow!("expected nonnegative integer for '{key}'"))
}
