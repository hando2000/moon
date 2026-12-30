//! Turns a `RunProfile` into Claude Code's flags and settings, or refuses it.

use std::path::{Path, PathBuf};

use agent_harness::HarnessError;
use agent_spi::{BuiltInTools, RunProfile, RunProfileSupport};
use serde_json::{Map, Value, json};

/// The oldest CLI version each tool set was seen to stay confined on. `Read` and `ReadAndWeb`
/// join once the `real_profile_` tests pass on macOS.
const MEASURED: &[(BuiltInTools, CliVersion)] = &[
    (BuiltInTools::Code, (2, 1, 287)),
    (BuiltInTools::None, (2, 1, 287)),
];

pub(crate) const SETTINGS_REQUEST: &str = "moon-run-settings";

pub(crate) type CliVersion = (u64, u64, u64);

fn is_measured(tools: BuiltInTools, version: CliVersion, measuring: Option<BuiltInTools>) -> bool {
    measuring == Some(tools)
        || MEASURED
            .iter()
            .any(|(measured, oldest)| *measured == tools && version >= *oldest)
}

pub(crate) fn support(
    version: Option<CliVersion>,
    measuring: Option<BuiltInTools>,
) -> RunProfileSupport {
    let measured = |tools| version.is_some_and(|version| is_measured(tools, version, measuring));
    let confines_commands = measured(BuiltInTools::Code);
    let removes_built_in_tools = measured(BuiltInTools::None);
    RunProfileSupport {
        confines_commands,
        removes_built_in_tools,
        accepts_tool_server: confines_commands || removes_built_in_tools,
    }
}

pub(crate) fn check_measured(
    tools: BuiltInTools,
    version: Option<CliVersion>,
    measuring: Option<BuiltInTools>,
) -> Result<(), HarnessError> {
    let Some(version) = version else {
        return Err(refusal(ui_text::text!(
            "Moon can't tell which version of Claude Code is installed, so it can't run it unattended."
        )));
    };
    if !is_measured(tools, version, measuring) {
        let (major, minor, patch) = version;
        return Err(refusal(ui_text::text!(
            "Moon hasn't checked that Claude Code {major}.{minor}.{patch} stays confined with these tools.",
            major = major,
            minor = minor,
            patch = patch
        )));
    }
    if MEASURED
        .iter()
        .any(|(measured, oldest)| *measured == tools && version > *oldest)
    {
        let (major, minor, patch) = version;
        log::info!("Claude Code {major}.{minor}.{patch} is newer than the version Moon measured");
    }
    Ok(())
}

fn refusal(message: ui_text::SharedString) -> HarnessError {
    HarnessError::Protocol(message.to_string())
}

/// What one profile adds to the command line and to `--settings`.
#[derive(Debug)]
pub(crate) struct Confinement {
    pub arguments: Vec<String>,
    pub sandbox: Value,
    pub permissions: Value,
}

impl Confinement {
    pub fn new(profile: &RunProfile, config_dir: &Path) -> Result<Self, HarnessError> {
        let mut arguments = Vec::new();
        if !profile.instructions.is_empty() || profile.replaces_system_prompt {
            arguments.push(
                if profile.replaces_system_prompt {
                    "--system-prompt"
                } else {
                    "--append-system-prompt"
                }
                .to_owned(),
            );
            arguments.push(profile.instructions.clone());
        }
        let tools = match profile.built_in_tools {
            BuiltInTools::None => "",
            BuiltInTools::Read => "Read,Glob,Grep",
            BuiltInTools::ReadAndWeb => "Read,Glob,Grep,WebSearch,WebFetch",
            BuiltInTools::Code => "Bash,Read,Edit,Write,Glob,Grep",
        };
        arguments.extend(["--tools".to_owned(), tools.to_owned()]);
        if let Some(server) = &profile.tool_server {
            let mut servers = Map::new();
            servers.insert(
                server.name.clone(),
                json!({
                    "command": text(&server.command)?,
                    "args": server.arguments,
                    "env": server.environment,
                }),
            );
            arguments.extend([
                "--mcp-config".to_owned(),
                json!({ "mcpServers": servers }).to_string(),
                "--allowedTools".to_owned(),
                format!("mcp__{}", server.name),
            ]);
        }

        let mut deny_write = Vec::new();
        for directory in &profile.protected_directories {
            deny_write.push(literal(directory)?.to_owned());
        }
        for directory in &profile.extra_directories {
            let path = literal(&directory.path)?;
            arguments.extend(["--add-dir".to_owned(), path.to_owned()]);
            if !directory.writable {
                deny_write.push(path.to_owned());
            }
        }

        let mut deny_read = Vec::new();
        for path in &profile.unreadable_paths {
            // The CLI reads its own long output back from its config folder, so only the
            // sign-in file in there is kept from it.
            let path: PathBuf = if path == config_dir {
                path.join(".credentials.json")
            } else {
                path.clone()
            };
            let path = literal(&path)?;
            // A second slash makes the rule's path absolute rather than relative to the project.
            deny_read.push(format!("Read(/{path})"));
            deny_read.push(format!("Read(/{path}/**)"));
        }

        Ok(Self {
            arguments,
            sandbox: json!({
                "enabled": true,
                "failIfUnavailable": true,
                "autoAllowBashIfSandboxed": true,
                "allowUnsandboxedCommands": false,
                "filesystem": { "denyWrite": deny_write },
            }),
            permissions: json!({ "deny": deny_read }),
        })
    }

    /// The CLI drops keys and rules it doesn't understand without saying so, so the run only
    /// goes on when the CLI reports holding exactly what it was given.
    pub fn check_settings(&self, response: &Value) -> Result<(), HarnessError> {
        let effective = response.pointer("/response/effective");
        for (key, sent) in [
            ("sandbox", &self.sandbox),
            ("permissions", &self.permissions),
        ] {
            if effective.and_then(|effective| effective.get(key)) != Some(sent) {
                return Err(refusal(ui_text::text!(
                    "Claude Code didn't keep the {key} settings Moon sent, so the run was stopped.",
                    key = key
                )));
            }
        }
        Ok(())
    }
}

fn text(path: &Path) -> Result<&str, HarnessError> {
    path.to_str().ok_or_else(|| {
        refusal(ui_text::text!(
            "Claude Code can't be given the path {path}.",
            path = path.display()
        ))
    })
}

fn absolute(path: &Path) -> Result<&str, HarnessError> {
    if !path.is_absolute() {
        return Err(refusal(ui_text::text!(
            "Claude Code can't be given the path {path}.",
            path = path.display()
        )));
    }
    text(path)
}

/// The CLI can read these as a pattern, in which case a rule or a sandbox entry would not mean
/// the path it spells.
fn literal(path: &Path) -> Result<&str, HarnessError> {
    let text = absolute(path)?;
    if text.contains(['*', '?', '[', ']', '{', '}', '\\']) {
        return Err(refusal(ui_text::text!(
            "Claude Code can't confine {path} because of the characters in its name.",
            path = text
        )));
    }
    Ok(text)
}
