//! Moon Studio's data, rules and storage: row types, the state machine, permission policy,
//! configuration, tool schemas, recordings, run logs and the SQLite schema (ADR-34).
//!
//! Depends on neither gpui nor tokio, nor on any crate that touches a process or the network, so
//! its tests build in seconds.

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
