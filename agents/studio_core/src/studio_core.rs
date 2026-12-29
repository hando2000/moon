//! Moon Studio's data, rules and storage: row types, the state machine, permission policy,
//! configuration, tool schemas, recordings, run logs and the SQLite schema (ADR-34).
//!
//! Does not depend directly on gpui, tokio or a crate for processes or the network, so its tests
//! build quickly. `sqlez` does bring some of those in.

pub mod board;
pub mod config;
pub mod defaults;
pub mod machine;
pub mod model;
pub mod outcome;
pub mod policy;
pub mod recording;
pub mod run_log;
pub mod sqlite_store;
pub mod store;
pub mod tools;
