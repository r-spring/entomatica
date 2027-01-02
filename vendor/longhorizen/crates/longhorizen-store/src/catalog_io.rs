//! Atomic `catalog-v1.json` refresh and freshness-checked reader.

use std::fs;
use std::path::Path;
use std::time::UNIX_EPOCH;

use anyhow::{Context, Result, anyhow};
use crate::longhorizen_core::analytics::catalog_snapshot;
use crate::longhorizen_core::ledger::parse_rfc3339_epoch_secs;
use crate::longhorizen_core::util::JsonExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::longhorizen_store::db::{HubDb, now_rfc3339};
use crate::longhorizen_store::outcomes_io::{atomic_write, collect_card_outcomes};
use crate::longhorizen_store::util::{now_unix_secs, read_json_bom};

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
pub fn refresh_catalog(db: &mut HubDb, horizon_dir: &Path, is_default_db: bool) -> Result<CatalogWriteSummary> {
    if is_default_db && horizon_dir.join("outcomes").is_dir() {
        let _ = collect_card_outcomes(db, &horizon_dir.join("outcomes"))?;
    }
    let snap = catalog_snapshot(&db.all_live_history()?, now_unix_secs()).map_err(|e| anyhow!("{e}"))?;
    let summary = CatalogWriteSummary { buckets: snap.buckets.len(), through: snap.through };
    let mut value = serde_json::to_value(&snap).context("failed to serialize catalog snapshot")?;
    if let Some(obj) = value.as_object_mut() {
        obj.insert("generated".into(), Value::String(now_rfc3339()?));
    }
    atomic_write(&horizon_dir.join("catalog-v1.json"), &serde_json::to_vec(&value)?)?;
    Ok(summary)
}

/// Reads `<horizon_dir>/catalog-v1.json` when present, `version == 1`, and younger than [`CATALOG_MAX_AGE_SECS`].
pub fn read_fresh_catalog(horizon_dir: &Path, now_secs: i64) -> Option<Value> {
    let path = horizon_dir.join("catalog-v1.json");
    let meta = fs::metadata(&path).ok().filter(|m| m.is_file())?;
    let value = read_json_bom(&path).ok()?;
    if value.u64("version") != Some(1) { return None; }
    let ts_secs = value.opt_str("generated").and_then(parse_rfc3339_epoch_secs).or_else(|| {
        meta.modified().ok()?.duration_since(UNIX_EPOCH).ok().and_then(|d| i64::try_from(d.as_secs()).ok())
    })?;
    (0..CATALOG_MAX_AGE_SECS).contains(&now_secs.checked_sub(ts_secs)?).then_some(value)
}
