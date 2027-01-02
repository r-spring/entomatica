//! Standalone tests for the longhorizen-embed code embedded in Entomatica.
extern crate longhorizen_core;
extern crate longhorizen_store;

#[path = "../../crates/longhorizen-embed/src/lib.rs"]
mod longhorizen_embed;
pub use longhorizen_embed::*;
