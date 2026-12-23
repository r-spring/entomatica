//! Zero-runtime-dependency formal verification modules (Kani bounded proofs + Verus SMT specs).

#[cfg(kani)]
pub mod kani_proofs;

#[cfg(verus_keep_ghost)]
pub mod verus_specs;
