use super::*;
use std::path::Path;

/// Every request must get a reply or the app server stalls waiting for it.
pub(crate) fn permission_sandbox(permission: PermissionMode) -> agent_harness::SandboxLevel {
    match permission {
        PermissionMode::ReadOnly => agent_harness::SandboxLevel::ReadOnly,
        PermissionMode::FullAccess => agent_harness::SandboxLevel::DangerFullAccess,
        _ => agent_harness::SandboxLevel::WorkspaceWrite,
    }
}

fn rpc_request_id(id: &Value) -> String {
    match id {
        Value::String(text) if !text.is_empty() => text.clone(),
        Value::Null => new_message_id(),
        other => other.to_string(),
    }
}

fn request_cwd(params: &Value, default_cwd: &Path) -> PathBuf {
    params
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| default_cwd.to_path_buf())
}

fn request_tool_use_id(params: &Value) -> Option<&str> {
    params
        .get("itemId")
        .or_else(|| params.get("callId"))
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_server_request(
    client: &RpcClient,
    id: Value,
    method: &str,
    params: &Value,
    session_id: &str,
    cwd: &Path,
    skip_prompts: bool,
    permission_gate: Option<Arc<dyn PermissionGate>>,
    agent_mode: tokio::sync::watch::Receiver<AgentMode>,
    cancel: CancellationToken,
    request_input: &Arc<RequestInputFn>,
) -> Option<tokio::task::AbortHandle> {
    // A content question, so never auto-approved.
    if method == "item/tool/requestUserInput" {
        let questions = user_input_questions(params);
        if questions.is_empty() {
            client.respond(&id, json!({ "answers": {} }));
            return None;
        }
        let client = client.clone();
        let request_input = Arc::clone(request_input);
        let task = tokio::spawn(async move {
            let asked: Vec<UserInputQuestion> = questions.iter().map(|(_, q)| q.clone()).collect();
            let answers = (request_input)(asked).await.unwrap_or_default();
            let mut by_id = serde_json::Map::new();
            for (wire_id, q) in &questions {
                let labels: Vec<Value> = answers
                    .iter()
                    .find(|a| a.question_id == q.id)
                    .map(|a| a.labels.iter().cloned().map(Value::String).collect())
                    .unwrap_or_default();
                by_id.insert(wire_id.clone(), json!({ "answers": labels }));
            }
            client.respond(&id, json!({ "answers": by_id }));
        });
        return Some(task.abort_handle());
    }
    if method == "mcpServer/elicitation/request" {
        let Some(request) = elicitation_permission_request(&id, params, session_id, cwd) else {
            client.respond(&id, json!({ "action": "decline" }));
            return None;
        };
        let client = client.clone();
        let task = tokio::spawn(async move {
            let mode = *agent_mode.borrow();
            let decision =
                decide_permission(permission_gate.as_ref(), request, mode, cancel.clone()).await;
            if matches!(decision, PermissionDecision::Cancelled) && cancel.is_cancelled() {
                return;
            }
            // Never forward `_meta.persist` ("always"/"session") to Codex (ADR-06, 03 §2.1 P4).
            let reply = if decision.allows() {
                json!({ "action": "accept", "content": {} })
            } else {
                json!({ "action": "decline" })
            };
            client.respond(&id, reply);
        });
        return Some(task.abort_handle());
    }
    if method == "item/permissions/requestApproval" {
        let granted = json!({
            "permissions": params.get("permissions").cloned().unwrap_or_else(|| json!({})),
            "scope": "turn",
        });
        if skip_prompts {
            client.respond(&id, granted);
            return None;
        }
        let request = permissions_approval_request(&id, params, session_id, cwd);
        let client = client.clone();
        let task = tokio::spawn(async move {
            let mode = *agent_mode.borrow();
            let decision =
                decide_permission(permission_gate.as_ref(), request, mode, cancel.clone()).await;
            if matches!(decision, PermissionDecision::Cancelled) && cancel.is_cancelled() {
                return;
            }
            client.respond(
                &id,
                if decision.allows() {
                    granted
                } else {
                    json!({ "permissions": {} })
                },
            );
        });
        return Some(task.abort_handle());
    }
    let is_approval = matches!(
        method,
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval"
    );
    if !is_approval {
        tracing::debug!(
            target: "agent_harness::codex",
            "unhandled server request: {method}"
        );
        client.respond_error(&id, -32601, &format!("unsupported method: {method}"));
        return None;
    }
    if skip_prompts {
        client.respond(&id, json!({ "decision": "accept" }));
        return None;
    }

    let request = approval_permission_request(&id, method, params, session_id, cwd);
    let client = client.clone();
    let task = tokio::spawn(async move {
        let mode = *agent_mode.borrow();
        let decision =
            decide_permission(permission_gate.as_ref(), request, mode, cancel.clone()).await;
        if matches!(decision, PermissionDecision::Cancelled) && cancel.is_cancelled() {
            return;
        }
        // Always answer with one-time "accept", never "acceptForSession" (ADR-06, 03 §2.1 P4).
        client.respond(
            &id,
            json!({ "decision": if decision.allows() { "accept" } else { "decline" } }),
        );
    });
    Some(task.abort_handle())
}

/// Answers must be keyed by the wire id, not the generated question id.
pub(crate) fn user_input_questions(params: &Value) -> Vec<(String, UserInputQuestion)> {
    params
        .get("questions")
        .and_then(Value::as_array)
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .enumerate()
        .map(|(ix, q)| {
            let field = |keys: [&str; 3]| {
                keys.iter()
                    .find_map(|k| q.get(*k).and_then(Value::as_str))
                    .unwrap_or("")
                    .to_owned()
            };
            let wire_id = {
                let id = field(["id", "questionId", "question_id"]);
                if id.is_empty() { format!("q{ix}") } else { id }
            };
            let question = UserInputQuestion {
                id: new_message_id(),
                header: {
                    let h = field(["header", "title", "label"]);
                    if h.is_empty() {
                        ui_text::text!("Codex question").to_string()
                    } else {
                        h
                    }
                },
                question: field(["question", "prompt", "text"]),
                options: q
                    .get("options")
                    .and_then(Value::as_array)
                    .map(|a| a.as_slice())
                    .unwrap_or_default()
                    .iter()
                    .map(|op| match op {
                        Value::String(s) => s.clone(),
                        other => other
                            .get("label")
                            .or_else(|| other.get("value"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .into(),
                    })
                    .collect(),
                prefill: None,
                multiline: false,
                accepts_typed_answer: true,
                multi_select: ["multiSelect", "multi_select"]
                    .iter()
                    .find_map(|k| q.get(*k).and_then(Value::as_bool))
                    .unwrap_or(false),
            };
            (wire_id, question)
        })
        .collect()
}

/// Forms with fields and URL links are declined because the chat can't show them.
pub(crate) fn elicitation_permission_request(
    id: &Value,
    params: &Value,
    session_id: &str,
    cwd: &Path,
) -> Option<PermissionRequest> {
    if params.get("mode").and_then(Value::as_str) != Some("form") {
        return None;
    }
    let has_fields = params
        .pointer("/requestedSchema/properties")
        .and_then(Value::as_object)
        .is_some_and(|properties| !properties.is_empty());
    if has_fields {
        return None;
    }
    let message = params
        .get("message")
        .and_then(Value::as_str)
        .filter(|message| !message.trim().is_empty())?;
    let meta = params.get("_meta");
    let server = meta
        .and_then(|meta| meta.get("connector_name"))
        .or_else(|| params.get("serverName"))
        .and_then(Value::as_str)
        .unwrap_or("Codex")
        .to_owned();
    let mut request = PermissionRequest::new(
        rpc_request_id(id),
        session_id,
        CODEX_PROFILE_ID,
        PermissionKind::Mcp {
            server,
            tool: message.to_owned(),
        },
        request_cwd(params, cwd),
    );
    if let Some(tool_use_id) = request_tool_use_id(params) {
        request = request.with_tool_use_id(tool_use_id);
    }
    Some(request)
}

pub(crate) fn permissions_approval_request(
    id: &Value,
    params: &Value,
    session_id: &str,
    cwd: &Path,
) -> PermissionRequest {
    let permissions = params.get("permissions");
    let wants_network = permissions
        .and_then(|permissions| permissions.pointer("/network/enabled"))
        .and_then(Value::as_bool)
        == Some(true);
    let file_system = permissions.and_then(|permissions| permissions.get("fileSystem"));
    let paths_for = |key: &str| -> Vec<PathBuf> {
        file_system
            .and_then(|file_system| file_system.get(key))
            .and_then(Value::as_array)
            .map(|paths| {
                paths
                    .iter()
                    .filter_map(Value::as_str)
                    .filter(|path| !path.is_empty())
                    .map(PathBuf::from)
                    .collect()
            })
            .unwrap_or_default()
    };
    let read_paths = paths_for("read");
    let write_paths = paths_for("write");
    let has_entries = file_system
        .and_then(|file_system| file_system.get("entries"))
        .and_then(Value::as_array)
        .is_some_and(|entries| !entries.is_empty());

    let kind = if !wants_network && read_paths.is_empty() && !has_entries && !write_paths.is_empty()
    {
        PermissionKind::Edit { paths: write_paths }
    } else if wants_network && write_paths.is_empty() && read_paths.is_empty() && !has_entries {
        let host = params
            .get("reason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.trim().is_empty())
            .unwrap_or("*")
            .to_owned();
        PermissionKind::Network { host }
    } else {
        let mut wants = Vec::new();
        if wants_network {
            wants.push("network access".to_owned());
        }
        if !read_paths.is_empty() {
            let joined = read_paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            wants.push(format!("read access to {joined}"));
        }
        if !write_paths.is_empty() {
            let joined = write_paths
                .iter()
                .map(|path| path.display().to_string())
                .collect::<Vec<_>>()
                .join(", ");
            wants.push(format!("write access to {joined}"));
        }
        if has_entries && (wants.is_empty() || wants_network && wants.len() == 1) {
            wants.push("more file access".to_owned());
        }
        let mut detail = wants.join(" and ");
        if let Some(reason) = params
            .get("reason")
            .and_then(Value::as_str)
            .filter(|reason| !reason.trim().is_empty())
        {
            if !detail.is_empty() {
                detail.push_str("\n\n");
            }
            detail.push_str(reason);
        }
        PermissionKind::Other {
            title: "Codex permissions".to_owned(),
            detail,
        }
    };

    let mut request = PermissionRequest::new(
        rpc_request_id(id),
        session_id,
        CODEX_PROFILE_ID,
        kind,
        request_cwd(params, cwd),
    );
    if let Some(tool_use_id) = request_tool_use_id(params) {
        request = request.with_tool_use_id(tool_use_id);
    }
    request
}

pub(crate) fn approval_permission_request(
    id: &Value,
    method: &str,
    params: &Value,
    session_id: &str,
    cwd: &Path,
) -> PermissionRequest {
    let kind = if method.contains("commandExecution") {
        let (command, argv) = match params.get("command") {
            Some(Value::String(s)) => (s.clone(), None),
            Some(Value::Array(parts)) => {
                let argv: Vec<String> = parts
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect();
                let command = argv
                    .iter()
                    .map(|part| {
                        if part.is_empty()
                            || part.chars().any(|ch| ch.is_whitespace() || ch == '\'' || ch == '"')
                        {
                            format!("'{}'", part.replace('\'', "'\\''"))
                        } else {
                            part.clone()
                        }
                    })
                    .collect::<Vec<_>>()
                    .join(" ");
                (command, Some(argv))
            }
            _ => (String::new(), None),
        };
        PermissionKind::Exec { command, argv }
    } else {
        let paths: Vec<PathBuf> = params
            .get("changes")
            .and_then(Value::as_array)
            .map(|a| a.as_slice())
            .unwrap_or_default()
            .iter()
            .filter_map(|c| c.get("path").and_then(Value::as_str))
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .collect();
        PermissionKind::Edit { paths }
    };
    let mut request = PermissionRequest::new(
        rpc_request_id(id),
        session_id,
        CODEX_PROFILE_ID,
        kind,
        request_cwd(params, cwd),
    );
    if let Some(tool_use_id) = request_tool_use_id(params) {
        request = request.with_tool_use_id(tool_use_id);
    }
    request
}
