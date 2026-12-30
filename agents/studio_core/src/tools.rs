//! The tools Moon gives to a CLI (ADR-21, ADR-28).
//!
//! The path is: CLI, over stdio and MCP, to `moon --studio-tools <socket>`, then over a Unix
//! socket with JSON lines to Moon. The process in the middle only relays; Moon does every check.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::model::{CardId, CardOption, StudioKind};

/// Name of the MCP server. Claude Code sees a tool as `mcp__moon__<name>`.
pub const SERVER_NAME: &str = "moon";
/// Environment variable with the secret of exactly one agent run; the first line sent on the
/// socket.
pub const TOKEN_VARIABLE: &str = "MOON_STUDIO_TOKEN";
/// Environment variable that every child process carries, so that it can be cleaned up when Moon
/// dies (ADR-33).
pub const INSTANCE_VARIABLE: &str = "MOON_STUDIO_INSTANCE";
pub const RUN_VARIABLE: &str = "MOON_STUDIO_RUN";

/// One JSON line from the relay to Moon.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum RelayRequest {
    Hello {
        token: String,
        protocol: u32,
    },
    ListTools {
        id: u64,
    },
    CallTool {
        id: u64,
        name: String,
        arguments: Value,
    },
}

/// One JSON line from Moon. `is_error` is an error for the agent to fix, not a protocol error.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum RelayResponse {
    Welcome {
        protocol: u32,
    },
    Refused {
        reason: String,
    },
    Tools {
        id: u64,
        tools: Vec<ToolSpec>,
    },
    Result {
        id: u64,
        text: String,
        is_error: bool,
    },
}

pub const RELAY_PROTOCOL: u32 = 1;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

// ---------------------------------------------------------------------------------------------
// The tools of an agent in a session. `AgentWork` decides which of them it sees.
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "tool", content = "arguments")]
pub enum WorkerCall {
    Finish(crate::outcome::FinishArguments),
    RunProjectCommand {
        name: ProjectCommandName,
    },
    /// Opens the app from the worktree, runs one script, closes the app. `script` is relative to
    /// scratch.
    RunInApp {
        script: PathBuf,
        #[serde(default)]
        record: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectCommandName {
    Install,
    Test,
}

// ---------------------------------------------------------------------------------------------
// Main Agent's six tools (`FR-CHAT-07`).
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "tool", content = "arguments")]
pub enum MainAgentCall {
    CreateThread {
        /// At most five words.
        name: String,
        /// One continuous quote from the person's message; Moon checks it with `contains`.
        words: String,
        route: Vec<StudioKind>,
        reason: String,
        #[serde(default)]
        left_out: Vec<LeftOut>,
        /// `true` saves it for later (`T-TH-02`).
        #[serde(default)]
        later: bool,
    },
    /// Runs a `Later` thread, or reopens a `Done` or `Ready` one with a requested change. Without
    /// `thread` it is a question about the code: one reading turn that creates no thread
    /// (`FR-CHAT-08.AC2`).
    StartSession {
        #[serde(default)]
        thread: Option<i64>,
        #[serde(default)]
        route: Vec<StudioKind>,
        words: String,
        reason: String,
    },
    MessageSession {
        thread: i64,
        words: String,
    },
    /// Answers the open card in the person's words, or asks the person when `card` is empty.
    AskUser {
        #[serde(default)]
        question: Option<String>,
        #[serde(default)]
        options: Vec<CardOption>,
        #[serde(default)]
        card: Option<CardId>,
        #[serde(default)]
        answer: Option<String>,
    },
    /// Not offered yet: see `main_agent_tools`.
    ChangeSetup {
        changes: Vec<SetupChange>,
    },
    /// An empty `thread` means every thread of the project.
    SetThread {
        #[serde(default)]
        thread: Option<i64>,
        to: ThreadCommand,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LeftOut {
    pub studio: StudioKind,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SetupChange {
    /// A key of `config::Overrides`.
    pub field: String,
    pub value: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ThreadCommand {
    Later,
    Pause,
    Resume,
}

fn object(properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

fn studio_names() -> Value {
    json!({ "type": "string", "enum": [
        "research", "plan", "solution_design", "ui_ux_design", "build", "test", "release"
    ]})
}

/// The schema sent to the CLI. The model reads these descriptions, so a change of wording needs a
/// new run of the evaluation set (ADR-37).
pub fn finish_tool() -> ToolSpec {
    let checks = json!({ "type": "array", "items": object(json!({
        "requirement": { "type": "integer", "description": "The number in R<n>, or 0 for the person's own words." },
        "result": { "type": "string", "enum": ["passed", "failed", "could_not_check"] },
        "sentence": { "type": "string" },
        "evidence": { "type": "array", "items": { "type": "string" } },
        "unsure": { "type": "string", "description": "Only when the requirement passed, but with unusual input the app did something that its words neither allow nor forbid. One sentence: what you did, what the app did, which words do not decide it." },
    }), &["requirement", "result", "sentence"]) });
    let options = json!({ "type": "array", "items": object(json!({
        "label": { "type": "string" }, "consequence": { "type": "string" }, "recommended": { "type": "boolean" },
    }), &["label", "consequence", "recommended"]) });
    ToolSpec {
        name: "finish".into(),
        description: "End your work. Call it exactly once, as your last action. If it returns an error, fix the problem and call it again.".into(),
        input_schema: object(json!({
            "result": { "type": "string", "enum": ["done", "not_passed", "question", "needs_studio", "cannot"],
                "description": "done: you did what was asked. not_passed: you checked someone's work and it has problems. question: only the person can decide this. needs_studio: another Studio has to work first. cannot: it is impossible, say why in reason." },
            "summary": { "type": "string", "description": "One sentence, at most 120 characters." },
            "files": { "type": "array", "items": { "type": "string" }, "description": "Files you wrote." },
            "problems": { "type": "array", "description": "With not_passed.", "items": object(json!({
                "place": { "type": "string" }, "sentence": { "type": "string" }, "requirement": { "type": "integer" } }), &["place", "sentence"]) },
            "checks": checks,
            "document": { "type": "string", "description": "The whole file, when you were asked to write one. Do not write the file yourself." },
            "requirements": { "type": "array", "description": "Only with PRD.md. In document, write {R:1} for the first one, {R:2} for the second.", "items": object(json!({
                "number": { "type": "integer", "description": "Only when you keep a requirement that already has a number." },
                "sentence": { "type": "string" }, "check": { "type": "string" } }), &["sentence", "check"]) },
            "tasks": { "type": "array", "description": "Only when you were asked to split the work.", "items": object(json!({
                "title": { "type": "string" }, "files": { "type": "array", "items": { "type": "string" } } }), &["title", "files"]) },
            "question": { "type": "string" }, "options": options,
            "studio": studio_names(), "reason": { "type": "string" },
        }), &["result", "summary"]),
    }
}

pub fn run_in_app_tool() -> ToolSpec {
    ToolSpec {
        name: "run_in_app".into(),
        description: "Start the app from this thread's folder with sample data, run a browser script you wrote in the scratch folder, then close the app. Returns one line per part, the paths of the screenshots, and what the page and the app printed.".into(),
        input_schema: object(json!({
            "script": { "type": "string", "description": "Path inside the scratch folder, for example check.mjs." },
            "record": { "type": "boolean" },
        }), &["script"]),
    }
}

pub fn run_project_command_tool() -> ToolSpec {
    ToolSpec {
        name: "run_project_command".into(),
        description: "Run the install or the test command that the person approved for this project. It may use the network; your own shell cannot.".into(),
        input_schema: object(json!({ "name": { "type": "string", "enum": ["install", "test"] } }), &["name"]),
    }
}

/// `change_setup` is left out until it is built: a missing tool is not in the list and never
/// answers "coming soon".
pub fn main_agent_tools() -> Vec<ToolSpec> {
    let route = json!({ "type": "array", "items": studio_names(), "minItems": 1 });
    let options = json!({ "type": "array", "maxItems": 4, "items": object(json!({
        "label": { "type": "string" }, "consequence": { "type": "string" }, "recommended": { "type": "boolean" }
    }), &["label", "consequence", "recommended"]) });
    vec![
        ToolSpec {
            name: "create_thread".into(),
            description: "Start one piece of work: an idea, a feature or a fix. Do not use it for a question.".into(),
            input_schema: object(json!({
                "name": { "type": "string", "description": "At most five words." },
                "words": { "type": "string", "description": "Copy the part of the message this work comes from, word for word." },
                "route": route, "reason": { "type": "string", "description": "One sentence." },
                "left_out": { "type": "array", "items": object(json!({ "studio": studio_names(), "reason": { "type": "string" } }), &["studio", "reason"]) },
                "later": { "type": "boolean" },
            }), &["name", "words", "route", "reason"]),
        },
        ToolSpec {
            name: "start_session".into(),
            description: "Run a saved thread, or reopen a finished one with a change.".into(),
            input_schema: object(json!({
                "thread": { "type": "integer", "description": "Leave it out to look something up in the code without changing it." }, "route": route,
                "words": { "type": "string" }, "reason": { "type": "string" },
            }), &["words", "reason"]),
        },
        ToolSpec {
            name: "message_session".into(),
            description: "Pass the person's words to a thread that is working.".into(),
            input_schema: object(json!({ "thread": { "type": "integer" }, "words": { "type": "string" } }), &["thread", "words"]),
        },
        ToolSpec {
            name: "ask_user".into(),
            description: "Answer an open card with what the person said, or ask the person one question.".into(),
            input_schema: object(json!({
                "question": { "type": "string" }, "options": options,
                "card": { "type": "integer" }, "answer": { "type": "string" },
            }), &[]),
        },
        ToolSpec {
            name: "set_thread".into(),
            description: "Put a thread aside for later, pause it, or let it go on.".into(),
            input_schema: object(json!({
                "thread": { "type": "integer", "description": "Leave it out for every thread." },
                "to": { "type": "string", "enum": ["later", "pause", "resume"] },
            }), &["to"]),
        },
    ]
}
