use std::path::{Path, PathBuf};

use agent_harness::acp::AcpAgent;
use agent_harness::{AgentProfileId, PermissionMode, ReasoningLevel};

mod probe;
mod profile;

pub use profile::{GROK_PLUGIN_ID, init};

pub const GROK_PROFILE_ID: AgentProfileId = AgentProfileId::new_static("grok");

pub const MISSING_MESSAGE: &str = "Grok isn't installed. Install the Grok CLI and try again.";

#[cfg(test)]
mod tests;

pub static GROK: AcpAgent = AcpAgent {
    id: GROK_PROFILE_ID,
    name: "Grok",
    program: "grok",
    args: &["agent", "stdio"],
    executable_env: "GROK_EXECUTABLE",
    install_paths,
    searched: "searched PATH, ~/.local/bin, /opt/homebrew/bin and /usr/local/bin; \
               set GROK_EXECUTABLE to override",
    update_args: &["update"],
    modes: &[
        (PermissionMode::Ask, "default"),
    ],
    steers_mid_turn: true,
    sign_in_hint: "Grok isn't signed in. Run `grok` in a terminal to sign in, then try again.",
    missing_message: MISSING_MESSAGE,
    command_output,
    reasoning_levels: &[
        ReasoningLevel::Low,
        ReasoningLevel::Medium,
        ReasoningLevel::High,
    ],
    config_files,
    env_prefixes: &["GROK_", "XAI_"],
};

fn install_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    if let Some(home) = agent_harness::executable::home_dir() {
        paths.push(home.join(".local").join("bin").join("grok"));
    }
    paths.push(PathBuf::from("/opt/homebrew/bin/grok"));
    paths.push(PathBuf::from("/usr/local/bin/grok"));
    paths
}

fn config_files(home: &Path) -> Vec<PathBuf> {
    vec![home.join(".grok").join("auth.json")]
}

/// Grok puts timestamps and the exit code ahead of a command's real output.
fn command_output(text: &str) -> &str {
    text.split_once("\nCommand output:\n")
        .map_or(text, |(_, output)| output)
}
