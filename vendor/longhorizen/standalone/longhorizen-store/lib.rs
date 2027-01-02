//! Standalone tests for the longhorizen-store code embedded in Entomatica.
extern crate longhorizen_core;

#[path = "../../crates/longhorizen-store/src/lib.rs"]
mod longhorizen_store;
pub use longhorizen_store::*;

#[test]
fn embedded_store_keeps_the_standalone_runtime_stamp() {
    use longhorizen_core::types::{Sha256Hex, POLICY};
    let expected = format!("longhorizen-store:{}:{POLICY}", env!("CARGO_PKG_VERSION"));
    assert_eq!(governance_store::default_runtime_stamp(), Sha256Hex::hash_bytes(expected.as_bytes()).to_hex());
}
