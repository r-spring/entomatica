//! Entomatica: a board of interactive agent sessions that needs no editor.
pub mod activity;
mod addons;
mod agents;
mod agy;
pub mod agy_swarm;
mod alike;
mod attach;
mod board;
pub mod chat;
pub mod claim;
mod cli_runs;
mod cli;
mod codex_panel;
pub mod conflicts;
pub mod context_store;
pub mod dag;
mod deliver;
pub mod discover;
mod doctor;
mod ending;
mod faults;
pub mod fence;
mod finish;
mod follow;
pub mod grok_panel;
mod handoff;
mod heard;
mod history;
mod helper;
mod hold;
mod home;
mod hooks;
pub mod horizon;
pub mod horizon_algo;
pub mod identity;
mod import_entomatical;
mod limits;
mod look;
// Ship the compatibility adapter with the engine. The standalone workspace
// crates exercise the same sources with the optional hub features enabled.
#[path = "../vendor/longhorizen/mod.rs"]
mod longhorizen;
use longhorizen::{longhorizen_core, longhorizen_embed, longhorizen_store};
mod measurement;
mod models;
mod panel;
mod plan_memory;
pub mod plans;
pub mod pr;
pub mod profiles;
mod procs;
mod program;
mod prompts;
mod provider;
pub mod prune;
mod recall;
mod refine;
mod relay;
pub mod review;
mod schedule;
pub mod search_index;
mod session;
pub mod setup;
pub mod subagent_hooks;
pub mod transcripts;
mod tty;
mod usage;
pub mod util;
pub mod vault;
mod view;
mod wire;
pub mod wrap;
pub mod wsl;

pub use cli::run as cli;
pub use grok_panel::grok;
pub use relay::codex;

/// Serializes lib unit tests that mutate process-wide env vars such as `ENTOMATICA_HOME`.
#[cfg(test)]
pub(crate) static TEST_ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
