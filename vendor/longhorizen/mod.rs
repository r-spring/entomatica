//! The legacy adapter is part of the Entomatica package. Some public APIs
//! of the standalone libraries are used only by their own tests and tools.
#![forbid(unsafe_code)]
#![allow(dead_code, unused_imports)]

#[path = "crates/longhorizen-core/src/lib.rs"]
pub(crate) mod longhorizen_core;
#[path = "crates/longhorizen-store/src/lib.rs"]
pub(crate) mod longhorizen_store;
#[path = "crates/longhorizen-embed/src/lib.rs"]
pub(crate) mod longhorizen_embed;
