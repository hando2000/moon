use std::{collections::BTreeMap, path::PathBuf};

use serde::{Deserialize, Serialize};

/// How to set up a run that has no person beside it. An adapter that cannot do every part of a
/// profile must return an error instead of starting (`Harness::run_profile_support`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct RunProfile {
    /// Role, rules and skills. Sent as system or developer instructions, never as project files.
    pub instructions: String,
    pub replaces_system_prompt: bool,
    pub built_in_tools: BuiltInTools,
    pub tool_server: Option<ToolServer>,
    pub extra_directories: Vec<ExtraDirectory>,
    /// Directories that stay read-only for the agent's commands even inside a writable one.
    pub protected_directories: Vec<PathBuf>,
    /// Credentials, histories and Moon's own data. Neither a command nor a built-in tool of the
    /// agent may read them.
    pub unreadable_paths: Vec<PathBuf>,
    pub environment: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BuiltInTools {
    #[default]
    None,
    Read,
    ReadAndWeb,
    /// Reading, writing and confined commands. No web.
    Code,
}

/// A stdio MCP server that Moon runs for this run only.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolServer {
    pub name: String,
    pub command: PathBuf,
    pub arguments: Vec<String>,
    pub environment: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExtraDirectory {
    pub path: PathBuf,
    pub writable: bool,
}

/// What the installed version of a CLI can do for a [`RunProfile`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunProfileSupport {
    /// Commands write only inside the working and writable directories, cannot read
    /// `unreadable_paths`, and have no network.
    pub confines_commands: bool,
    /// Built-in tools can be switched off completely.
    pub removes_built_in_tools: bool,
    pub accepts_tool_server: bool,
}
