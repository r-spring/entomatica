//! SQLite WAL storage shell, outcome ingestion, catalog IO, peer exchange,
//! governance ledger, and legacy sync for LongHoriZen.
//!
//! All modules preserve drop-in compatibility with the existing
//! `~/.longhorizen/research.sqlite3` database, `outcomes/*.json` receipts, and
//! `catalog-v1.json` snapshot format.

pub mod catalog_io;
pub mod db;
#[cfg(feature = "standalone-hub")]
pub mod exchange;
pub mod governance_store;
#[cfg(feature = "standalone-hub")]
pub mod legacy_sync;
pub mod outcomes_io;
pub mod util;

pub use catalog_io::{CatalogWriteSummary, read_fresh_catalog, refresh_catalog};
pub use db::{
    HubDb, STUDY_PROJECTS, TxGuard, default_db_path, default_horizon_dir, now_rfc3339,
    session_actor,
};
#[cfg(feature = "standalone-hub")]
pub use exchange::{CoverageResult, ExchangeReceipt, PeersView, coverage, peers, receive, share};
pub use outcomes_io::{
    CollectSummary, atomic_write, collect_card_outcomes, ingest_single_outcome,
    parse_outcome_json_value, write_once,
};
