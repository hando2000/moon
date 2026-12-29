//! Moon Studio's engine: everything that touches a process, git, the network or the disk.
//!
//! ADR-21 to ADR-37 describe the design. The signatures are fixed so that the modules can be built
//! independently; until a module is built, its functions fail with `NOT_BUILT`.

pub mod app_run;
pub mod commands;
pub mod engine;
pub mod gate;
pub mod git;
pub mod main_agent;
pub mod project_setup;
pub mod prompt;
pub mod reaper;
pub mod runner;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
pub mod tool_server;

/// What a module returns until it is built. Studio is off by default, so nobody sees it.
pub(crate) const NOT_BUILT: &str = "This part of Moon Studio is not built yet.";
