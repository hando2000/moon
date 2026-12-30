//! The real adapters over `studio_fake_cli`, so that a scenario test runs them too.

use std::{path::Path, sync::Arc};

use gpui::TestAppContext;
use plugin_agent_claude::ClaudeHarness;
use plugin_agent_codex::CodexHarness;
use studio_engine::test_support::TestStudio;

pub const FAKE_CLI: &str = env!("CARGO_BIN_EXE_studio_fake_cli");

pub fn claude(config: &Path) -> ClaudeHarness {
    ClaudeHarness::new()
        .with_executable(FAKE_CLI)
        .with_config_dir(config)
}

pub fn codex() -> CodexHarness {
    CodexHarness::new().with_executable(FAKE_CLI)
}

pub fn studio(cx: &mut TestAppContext) -> TestStudio {
    // A folder that does not exist: the person's own Claude settings stay out of the test.
    let config = std::env::temp_dir().join("studio-fake-claude-config");
    TestStudio::new(
        FAKE_CLI.into(),
        vec![Arc::new(claude(&config)), Arc::new(codex())],
        cx,
    )
}
