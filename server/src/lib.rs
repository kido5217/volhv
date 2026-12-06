//! volhv server library (openspec/changes/server-block-store, design D7).
//!
//! Integration tests in `tests/` can only link a lib target, so the modules
//! live here and `main.rs` is a thin binary calling into them.
//!
//! Logging convention: emit events with an explicit `target: "volhv"`.
//! The default span/event target is the module path, and the bin→lib split
//! moved that from `volhv::…` to `server::…` — a module-path default would
//! silently drop lib events out of any module-scoped operator directive
//! (`volhv=debug`).

pub mod app;
pub mod commands;
pub mod context;
pub mod doc;
pub mod logging;
pub mod provider;
pub mod settings;
pub mod store;
pub mod sync;
