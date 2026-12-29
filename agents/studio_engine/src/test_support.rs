//! A whole Studio over temporary directories, for scenario tests.
//!
//! Harnesses come from the caller because this crate may name the adapter plugins only in its own
//! tests; `tests/common/mod.rs` builds the usual pair over `studio_fake_cli`.

use std::{path::PathBuf, sync::Arc};

use agent_spi::Harness;
use gpui::{Entity, TestAppContext};
use serde_json::Value;
use studio_core::{board::Board, model::ProjectId};

use crate::{
    NOT_BUILT,
    engine::{Command, StudioEngine},
};

pub struct TestStudio {
    pub engine: Entity<StudioEngine>,
    pub project: ProjectId,
    /// The person's checkout: one commit on `main`, a `package.json` and a passing test command.
    pub repository: PathBuf,
    pub data: PathBuf,
    /// `STUDIO_FAKE_SCRIPT`: `Developer-1.json`, `MainAgent-1.json`, and so on
    pub scripts: PathBuf,
}

impl TestStudio {
    /// A trusted project whose `CARD-PROJECT` is already confirmed. `executable` answers to
    /// `--studio-tools`.
    pub fn new(
        _executable: PathBuf,
        _harnesses: Vec<Arc<dyn Harness>>,
        _cx: &mut TestAppContext,
    ) -> Self {
        unimplemented!("{NOT_BUILT}")
    }
    /// The same, before `CARD-PROJECT` and without trust.
    pub fn untouched(
        _executable: PathBuf,
        _harnesses: Vec<Arc<dyn Harness>>,
        _cx: &mut TestAppContext,
    ) -> Self {
        unimplemented!("{NOT_BUILT}")
    }
    /// Writes `scripts/<name>.json`, the steps `studio_fake_cli` plays for that agent run.
    pub fn script(&self, _name: &str, _steps: Value) {
        unimplemented!("{NOT_BUILT}")
    }
    pub fn send(&self, _command: Command, _cx: &mut TestAppContext) {
        unimplemented!("{NOT_BUILT}")
    }
    /// Until no effect runs and no agent is alive, or a card waits. Panics after 30 seconds with
    /// the board and the last lines of every run log.
    pub async fn settle(&self, _cx: &mut TestAppContext) {
        unimplemented!("{NOT_BUILT}")
    }
    pub fn board(&self, _cx: &TestAppContext) -> Board {
        unimplemented!("{NOT_BUILT}")
    }
    /// Drops the engine without letting it finish anything, then opens the same directories.
    pub fn restart(self, _cx: &mut TestAppContext) -> Self {
        unimplemented!("{NOT_BUILT}")
    }
    /// Runs git in the person's checkout and returns its output.
    pub fn git(&self, _arguments: &[&str]) -> String {
        unimplemented!("{NOT_BUILT}")
    }
    /// Processes that still carry this Studio's `MOON_STUDIO_INSTANCE`.
    pub fn processes_left(&self) -> usize {
        unimplemented!("{NOT_BUILT}")
    }
}
