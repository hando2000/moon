//! Runs that carry a [`RunProfile`]: what is sent to Codex and what is checked in its answers.

use std::path::{Path, PathBuf};

use agent_harness::HarnessError;
use agent_harness::jsonrpc::{Incoming, RpcClient};
use agent_harness::process::{Child, Stdio};
use agent_spi::{BuiltInTools, RunProfile, RunProfileSupport, ToolServer};
use serde_json::{Map, Value, json};

const PERMISSIONS_NAME: &str = "moon";

/// The oldest CLI on which each kind of built-in tools was measured to stay within its limits.
/// Newer versions are assumed to behave the same; a kind without an entry is refused.
const MEASURED: &[(BuiltInTools, (u64, u64, u64))] = &[
    (BuiltInTools::Code, (0, 180, 0)),
    (BuiltInTools::None, (0, 180, 0)),
];

pub(crate) fn refused(reason: impl std::fmt::Display) -> HarnessError {
    HarnessError::Protocol(
        ui_text::text!("Codex can't run this profile: {reason}", reason = reason).to_string(),
    )
}

fn is_measured(kind: BuiltInTools, version: (u64, u64, u64)) -> bool {
    MEASURED
        .iter()
        .any(|(measured, oldest)| *measured == kind && version >= *oldest)
}

fn version_of(executable: &Path) -> Option<(u64, u64, u64)> {
    agent_harness::executable::binary_version(executable)
        .map(|version| (version.major, version.minor, version.patch))
}

pub(crate) fn support(executable: &Path) -> RunProfileSupport {
    let Some(version) = version_of(executable) else {
        return RunProfileSupport::default();
    };
    let confines_commands = is_measured(BuiltInTools::Code, version);
    let removes_built_in_tools = is_measured(BuiltInTools::None, version);
    RunProfileSupport {
        confines_commands,
        removes_built_in_tools,
        accepts_tool_server: confines_commands || removes_built_in_tools,
    }
}

pub(crate) fn require_measured(executable: &Path, kind: BuiltInTools) -> Result<(), HarnessError> {
    let Some(version) = version_of(executable) else {
        return Err(refused("its version is unknown"));
    };
    if !is_measured(kind, version) {
        return Err(refused(format_args!(
            "{kind:?} tools are not measured on Codex {}.{}.{}",
            version.0, version.1, version.2
        )));
    }
    if MEASURED
        .iter()
        .any(|(measured, oldest)| *measured == kind && version > *oldest)
    {
        log::info!("Codex {version:?} is newer than the version {kind:?} tools were measured on");
    }
    Ok(())
}

/// Variables that would change who pays for a run or how Codex behaves.
pub(crate) fn is_removed_variable(name: &str) -> bool {
    name != "CODEX_HOME"
        && ["CODEX_", "OPENAI_", "ANTHROPIC_", "CLAUDE"]
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

fn utf8(path: &Path) -> Result<&str, HarnessError> {
    path.to_str()
        .filter(|_| path.is_absolute())
        .ok_or_else(|| refused(format_args!("not an absolute path: {}", path.display())))
}

/// The working directory, its worktree and the repository that worktree belongs to, each also with
/// symlinks resolved.
pub(crate) fn project_roots(
    cwd: &Path,
    protected: &[PathBuf],
) -> Result<Vec<PathBuf>, HarnessError> {
    let mut roots = vec![cwd.to_path_buf()];
    if let Some(root) = cwd.ancestors().find(|path| path.join(".git").exists()) {
        roots.push(root.to_path_buf());
        let dot_git = root.join(".git");
        if dot_git.is_file() {
            let pointer = std::fs::read_to_string(&dot_git)?;
            let git_directory = pointer
                .trim()
                .strip_prefix("gitdir:")
                .map(|path| root.join(path.trim()))
                .ok_or_else(|| refused("the worktree's .git file is unreadable"))?;
            let common = std::fs::read_to_string(git_directory.join("commondir"))?;
            let common = git_directory.join(common.trim()).canonicalize()?;
            match common.parent() {
                Some(repository) if common.ends_with(".git") => roots.push(repository.into()),
                _ => roots.push(common),
            }
        }
    }
    roots.extend(
        protected
            .iter()
            .filter(|path| path.ends_with(".git"))
            .filter_map(|path| path.parent().map(Path::to_path_buf)),
    );
    let resolved: Vec<PathBuf> = roots
        .iter()
        .filter_map(|path| path.canonicalize().ok())
        .collect();
    roots.extend(resolved);
    roots.sort();
    roots.dedup();
    Ok(roots)
}

/// Names of the MCP servers the person set up, from the answer to `config/read`.
pub(crate) fn own_mcp_servers(answer: &Value) -> Result<Vec<String>, HarnessError> {
    let unreadable = || refused("the list of MCP servers can't be read");
    let config = answer
        .get("config")
        .and_then(Value::as_object)
        .ok_or_else(unreadable)?;
    match config.get("mcp_servers") {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(servers) => Ok(servers
            .as_object()
            .ok_or_else(unreadable)?
            .keys()
            .cloned()
            .collect()),
    }
}

/// `thread/start` parameters for the parts that come from the profile.
pub(crate) fn thread_params(
    profile: &RunProfile,
    cwd: &str,
    own_servers: &[String],
    dynamic_tools: &[Value],
) -> Result<Map<String, Value>, HarnessError> {
    let mut params = Map::new();
    params.insert("approvalPolicy".into(), "on-request".into());
    params.insert("approvalsReviewer".into(), "user".into());
    let instructions = Value::from(profile.instructions.clone());
    params.insert("developerInstructions".into(), instructions.clone());
    if profile.replaces_system_prompt {
        params.insert("baseInstructions".into(), instructions);
    }
    if profile.built_in_tools == BuiltInTools::None {
        // Codex rejects the isolated mode without base instructions.
        if !profile.replaces_system_prompt {
            return Err(refused(
                "without built-in tools it must replace the system prompt",
            ));
        }
        params.insert("isolatedDynamicTools".into(), true.into());
        params.insert("environments".into(), json!([]));
        params.insert("dynamicTools".into(), dynamic_tools.into());
        return Ok(params);
    }

    if cwd.is_empty() {
        return Err(refused("it has no working directory"));
    }
    // Later entries win, so the strictest rule for a path is added last.
    let mut filesystem = Map::new();
    let writable = |wanted: bool| {
        profile
            .extra_directories
            .iter()
            .filter(move |directory| directory.writable == wanted)
            .map(|directory| &directory.path)
    };
    for path in writable(true) {
        filesystem.insert(utf8(path)?.into(), "write".into());
    }
    for path in writable(false).chain(&profile.protected_directories) {
        filesystem.insert(utf8(path)?.into(), "read".into());
    }
    for path in &profile.unreadable_paths {
        filesystem.insert(utf8(path)?.into(), "deny".into());
    }
    let extends = match profile.built_in_tools {
        BuiltInTools::Code => ":workspace",
        _ => ":read-only",
    };

    let mut projects = Map::new();
    for root in project_roots(Path::new(cwd), &profile.protected_directories)? {
        projects.insert(utf8(&root)?.into(), json!({ "trust_level": "untrusted" }));
    }

    let mut servers: Map<String, Value> = own_servers
        .iter()
        .map(|name| (name.clone(), json!({ "enabled": false })))
        .collect();
    if let Some(server) = &profile.tool_server {
        if servers.contains_key(&server.name) {
            return Err(refused(format_args!(
                "your Codex settings already have an MCP server named {}",
                server.name
            )));
        }
        let mut environment = profile.environment.clone();
        environment.extend(server.environment.clone());
        servers.insert(
            server.name.clone(),
            json!({
                "command": utf8(&server.command)?,
                "args": server.arguments,
                "env": environment,
                "default_tools_approval_mode": "approve",
            }),
        );
    }

    let mut config = json!({
        "permissions": { PERMISSIONS_NAME: {
            "extends": extends,
            "filesystem": filesystem,
            "network": { "enabled": false },
        } },
        "projects": projects,
        "mcp_servers": servers,
        "features": { "apps": false, "plugins": false, "hooks": false },
        "notify": [],
    });
    if profile.built_in_tools == BuiltInTools::ReadAndWeb {
        config["web_search"] = "live".into();
    }
    params.insert("cwd".into(), cwd.into());
    params.insert("permissions".into(), PERMISSIONS_NAME.into());
    params.insert("config".into(), config);
    Ok(params)
}

/// Refuses a thread that Codex opened with other limits than asked, or with instructions taken
/// from the project.
pub(crate) fn check_opened(
    profile: &RunProfile,
    cwd: &str,
    opened: &Value,
) -> Result<(), HarnessError> {
    if profile.built_in_tools == BuiltInTools::None {
        return match opened.get("isolatedDynamicTools").and_then(Value::as_bool) {
            Some(true) => Ok(()),
            _ => Err(refused("it kept its built-in tools")),
        };
    }
    let active = opened
        .pointer("/activePermissionProfile/id")
        .and_then(Value::as_str);
    if active != Some(PERMISSIONS_NAME) {
        return Err(refused("it did not take the permissions"));
    }
    let network = opened
        .pointer("/sandbox/networkAccess")
        .and_then(Value::as_bool);
    if network != Some(false) {
        return Err(refused("it left the network on"));
    }
    let sources = opened
        .get("instructionSources")
        .and_then(Value::as_array)
        .ok_or_else(|| refused("it did not say which instructions it read"))?;
    let roots = project_roots(Path::new(cwd), &profile.protected_directories)?;
    for source in sources {
        let path = source
            .as_str()
            .map(Path::new)
            .filter(|path| path.is_absolute())
            .ok_or_else(|| refused("it read instructions from an unknown place"))?;
        let resolved = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
        if roots
            .iter()
            .any(|root| path.starts_with(root) || resolved.starts_with(root))
        {
            return Err(refused(format_args!(
                "it read instructions from the project: {}",
                path.display()
            )));
        }
        log::info!("Codex also reads instructions from {}", path.display());
    }
    Ok(())
}

/// Files of a `fileChange` item, in the shape the approval request is read in. A move names both
/// ends.
pub(crate) fn changed_files(item: &Value, cwd: &Path) -> Value {
    let changes = item
        .get("changes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten();
    changes
        .flat_map(|change| {
            let target = change
                .pointer("/kind/move_path")
                .or_else(|| change.pointer("/kind/movePath"));
            [change.get("path"), target]
        })
        .filter_map(|path| path?.as_str().filter(|path| !path.is_empty()))
        .map(|path| json!({ "path": cwd.join(path) }))
        .collect()
}

/// An MCP tool question rewritten so that the tool's own name reaches the gate. `None` for
/// anything that is not such a question.
pub(crate) fn tool_question(params: &Value) -> Option<Value> {
    let meta = params.get("_meta")?;
    if meta.get("codex_approval_kind")?.as_str()? != "mcp_tool_call" {
        return None;
    }
    let tool = meta.get("tool_name")?.as_str()?;
    let mut question = params.as_object()?.clone();
    // `_meta` can carry a display name that would pass for another server.
    question.remove("_meta");
    question.insert("message".into(), tool.into());
    Some(question.into())
}

/// The profile's tool server, for runs where Codex starts no MCP server of its own.
pub(crate) struct ToolClient {
    pub(crate) tools: Vec<Value>,
    client: RpcClient,
    _child: Child,
}

impl ToolClient {
    pub(crate) async fn start(
        profile: &RunProfile,
        server: &ToolServer,
    ) -> Result<Self, HarnessError> {
        let mut command = agent_harness::process::command(&server.command);
        command
            .args(&server.arguments)
            .envs(&profile.environment)
            .envs(&server.environment)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        let mut child = command.spawn()?;
        let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
            return Err(refused("the tool server has no stdio"));
        };
        let (client, mut incoming) = RpcClient::new(stdin, stdout);
        let replies = client.clone();
        tokio::spawn(async move {
            while let Some(message) = incoming.recv().await {
                match message {
                    Incoming::Request { id, method, .. } if method == "ping" => {
                        replies.respond(&id, json!({}))
                    }
                    Incoming::Request { id, .. } => {
                        replies.respond_error(&id, -32601, "unsupported method")
                    }
                    Incoming::Notification { .. } | Incoming::Eof => {}
                }
            }
        });
        let listing = async {
            client
                .request(
                    "initialize",
                    json!({
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "clientInfo": { "name": "moon", "version": env!("CARGO_PKG_VERSION") },
                    }),
                )
                .await?;
            client.notify("notifications/initialized", None);
            client.request("tools/list", json!({})).await
        };
        let listed = tokio::time::timeout(std::time::Duration::from_secs(10), listing)
            .await
            .map_err(|_| refused("the tool server did not answer"))??;
        let tools = listed
            .get("tools")
            .and_then(Value::as_array)
            .ok_or_else(|| refused("the tool server listed no tools"))?
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool["name"],
                    "description": tool["description"],
                    "inputSchema": tool["inputSchema"],
                })
            })
            .collect();
        Ok(Self {
            tools,
            client,
            _child: child,
        })
    }

    /// Answers one `item/tool/call` of Codex.
    pub(crate) fn call(
        &self,
        params: &Value,
    ) -> impl Future<Output = Value> + Send + 'static + use<> {
        let name = params.get("tool").and_then(Value::as_str);
        let offered = self.tools.iter().any(|tool| tool["name"].as_str() == name);
        let reply = offered.then(|| {
            self.client.request_now(
                "tools/call",
                json!({ "name": name, "arguments": params.get("arguments") }),
            )
        });
        async move {
            let answer = match reply {
                Some(reply) => reply.await,
                None => Err(refused("there is no such tool")),
            };
            match answer {
                Ok(result) => {
                    let text: Vec<Value> = result["content"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|part| part.get("text").and_then(Value::as_str))
                        .map(|text| json!({ "type": "inputText", "text": text }))
                        .collect();
                    let failed = result["isError"].as_bool() == Some(true);
                    json!({ "contentItems": text, "success": !failed })
                }
                Err(error) => tool_failure(error),
            }
        }
    }
}

pub(crate) fn tool_failure(error: impl std::fmt::Display) -> Value {
    json!({
        "contentItems": [{ "type": "inputText", "text": error.to_string() }],
        "success": false,
    })
}

#[cfg(test)]
mod tests;
