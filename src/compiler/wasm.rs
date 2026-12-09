//! Obsolete built-in WebAssembly emitter removed in ADR 0025.
//!
//! All WebAssembly, Component Model, and native target emission now routes directly
//! through the embedded `mimoid` crate (`src/compiler/mod.rs`).
//! This file is retained solely as a lightweight tombstone so existing links in
//! committed `docs/adr/0023-builtin-package-wasm-build-and-target-boundaries.md` resolve.
