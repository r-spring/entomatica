//! Atomic `catalog-v1.json` refresh and freshness-checked reader.

use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, anyhow};
use longhorizen_core::analytics::catalog_snapshot;
use longhorizen_core::ledger::parse_rfc3339_epoch_secs;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use time::OffsetDateTime;

use crate::db::{HubDb, now_rfc3339};
use crate::outcomes_io::{atomic_write, collect_card_outcomes};

/// Maximum age in seconds for a cached `catalog-v1.json` snapshot (24 hours).
pub const CATALOG_MAX_AGE_SECS: i64 = 86_400;

/// Summary returned after writing `catalog-v1.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogWriteSummary {
    /// Number of `family/complexity/difficulty` buckets written.
    pub buckets: usize,
    /// Latest SQLite event sequence included in the snapshot.
    pub through: i64,
}

/// Refreshes `catalog-v1.json` inside `horizon_dir` from `db`.
///
/// When `is_default_db` is `true` and `<horizon_dir>/outcomes` exists, pending
/// card outcome receipts are ingested before projecting the catalog.
pub fn refresh_catalog(
    db: &mut HubDb,
    horizon_dir: &Path,
    is_default_db: bool,
) -> Result<CatalogWriteSummary> {
    if is_default_db {
        let outcomes_dir = horizon_dir.join("outcomes");
        if outcomes_dir.is_dir() {
            let _ = collect_card_outcomes(db, &outcomes_dir)?;
        }
    }

    let events = db.all_live_history()?;
    let now_secs = OffsetDateTime::now_utc().unix_timestamp();
    let snap = catalog_snapshot(&events, now_secs).map_err(|e| anyhow!("{e}"))?;
    let buckets = snap.buckets.len();
    let through = snap.through;

    let mut value = serde_json::to_value(&snap).context("failed to serialize catalog snapshot")?;
    if let Some(obj) = value.as_object_mut() {
        obj.insert("generated".to_string(), Value::String(now_rfc3339()?));
    }

    let bytes = serde_json::to_vec(&value).context("failed to encode catalog JSON")?;
    atomic_write(&horizon_dir.join("catalog-v1.json"), &bytes)?;

    Ok(CatalogWriteSummary { buckets, through })
}

/// Reads `<horizon_dir>/catalog-v1.json` when present, schema `version == 1`,
/// and strictly younger than [`CATALOG_MAX_AGE_SECS`] (24 hours) relative to `now_secs`.
pub fn read_fresh_catalog(horizon_dir: &Path, now_secs: i64) -> Option<Value> {
    let path = horizon_dir.join("catalog-v1.json");
    let meta = fs::metadata(&path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let text = fs::read_to_string(&path).ok()?;
    let stripped = text.strip_prefix('\u{feff}').unwrap_or(&text);
    let value: Value = serde_json::from_str(stripped).ok()?;
    if value.get("version").and_then(Value::as_u64) != Some(1) {
        return None;
    }

    let ts_secs = value
        .get("generated")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_epoch_secs)
        .or_else(|| {
            meta.modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_secs()).ok())
        })?;

    let age = now_secs.checked_sub(ts_secs)?;
    if (0..CATALOG_MAX_AGE_SECS).contains(&age) {
        Some(value)
    } else {
        None
    }
}
