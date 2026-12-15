use anyhow::{Context as _, Result};
use serde_json::Value;

/// What the tracker learns from one transcript line. Real transcripts only carry the protocol;
/// the file effects (`Write`, `HumanEdit`) are `{"fake": …}` lines the fake agent plays back,
/// because a CLI's disk writes never appear in its own protocol stream.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TranscriptEvent {
    /// The CLI asks before writing these files: the L1 pre-write gate.
    WriteGate { paths: Vec<String> },
    /// The CLI announced a file change it will make without asking (auto modes).
    WriteAnnounced { paths: Vec<String> },
    Write { path: String, content: String },
    HumanEdit { path: String, content: String },
    TurnEnd,
}

const CLAUDE_WRITE_TOOLS: [&str; 4] = ["Edit", "MultiEdit", "Write", "NotebookEdit"];

pub fn parse_line(line: &str) -> Result<Option<TranscriptEvent>> {
    if line.trim().is_empty() {
        return Ok(None);
    }
    let value: Value =
        serde_json::from_str(line).with_context(|| format!("not JSON: {line}"))?;
    if let Some(kind) = value.get("fake").and_then(Value::as_str) {
        return Ok(fake_event(kind, &value));
    }
    Ok(claude_event(&value).or_else(|| codex_event(&value)))
}

pub fn parse(transcript: &str) -> Result<Vec<TranscriptEvent>> {
    let mut events = Vec::new();
    for line in transcript.lines() {
        if let Some(event) = parse_line(line)? {
            events.push(event);
        }
    }
    Ok(events)
}

fn fake_event(kind: &str, value: &Value) -> Option<TranscriptEvent> {
    let text = |key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
    match kind {
        "write" => Some(TranscriptEvent::Write {
            path: text("path")?,
            content: text("content")?,
        }),
        "human_edit" => Some(TranscriptEvent::HumanEdit {
            path: text("path")?,
            content: text("content")?,
        }),
        "turn_end" => Some(TranscriptEvent::TurnEnd),
        _ => None,
    }
}

/// Claude Code stream-json: `control_request` with subtype `can_use_tool` blocks the CLI until
/// Moon answers (`plugin_agent_claude/src/session.rs`, `handle_control_request`).
fn claude_event(value: &Value) -> Option<TranscriptEvent> {
    if value.get("type")?.as_str()? != "control_request" {
        return None;
    }
    let request = value.get("request")?;
    if request.get("subtype")?.as_str()? != "can_use_tool" {
        return None;
    }
    let tool = request.get("tool_name")?.as_str()?;
    if !CLAUDE_WRITE_TOOLS.contains(&tool) {
        return None;
    }
    let input = request.get("input")?;
    let path = input
        .get("file_path")
        .or_else(|| input.get("notebook_path"))?
        .as_str()?;
    Some(TranscriptEvent::WriteGate {
        paths: vec![path.to_owned()],
    })
}

/// Codex app-server JSON-RPC: `item/fileChange/requestApproval` is a server request answered
/// with `{"decision": "accept" | "decline"}` before the patch lands
/// (`plugin_agent_codex/src/session/server_requests.rs`). In auto modes Codex only sends
/// `item/started` with a `fileChange` item, which gives paths but no chance to read B first.
fn codex_event(value: &Value) -> Option<TranscriptEvent> {
    let method = value.get("method")?.as_str()?;
    let params = value.get("params")?;
    match method {
        "item/fileChange/requestApproval" => Some(TranscriptEvent::WriteGate {
            paths: change_paths(params.get("changes")?),
        }),
        "item/started" => {
            let item = params.get("item")?;
            if item.get("type")?.as_str()? != "fileChange" {
                return None;
            }
            Some(TranscriptEvent::WriteAnnounced {
                paths: change_paths(item.get("changes")?),
            })
        }
        _ => None,
    }
}

fn change_paths(changes: &Value) -> Vec<String> {
    changes
        .as_array()
        .map(|changes| {
            changes
                .iter()
                .filter_map(|change| change.get("path").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}
