//! Verified zero-I/O functional core for LongHoriZen routing, metering, and analytics.
//!
//! All modules in this crate are deterministic, perform no filesystem or network I/O,
//! forbid `unsafe`, deny floating-point arithmetic, and deny panicking helpers.
//! Bounded Kani harnesses live in `proofs::kani_proofs`; `proofs::verus_specs` holds
//! standalone abstract ghost models (not currently wired to `vstd` or `exec` refinement).

pub mod analytics;
#[cfg(feature = "standalone-hub")]
pub mod analytics_reports;
pub mod canonical_json;
#[cfg(any(feature = "standalone-hub", kani))]
pub mod checks;
pub mod classify;
pub mod error;
pub mod governance;
pub mod grouping;
pub mod ledger;
pub mod normalize;
pub mod outcome;
pub mod proofs;
#[cfg(feature = "standalone-hub")]
pub mod session_meter;
pub mod tokens;
pub mod types;
pub mod util;

pub use error::CoreError;
