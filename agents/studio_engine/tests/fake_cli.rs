//! `studio_fake_cli` as the existing adapters see it, and the parts of it that need instructions or
//! a tool server, which the adapters do not pass yet.
#![cfg(unix)]

mod common;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use agent_harness::{
    AgentEvent, AgentMode, CancellationToken, DoneStatus, Harness, PermissionDecision,
    PermissionGate, PermissionKind, PermissionMode, PermissionRequest, RunControls, RunRequest,
    Steer, ToolCall, error_classify::classify,
};
use agent_spi::{HarnessError, HarnessErrorKind};
use common::{FAKE_CLI, claude, codex, studio};
use futures::{AsyncWriteExt as _, StreamExt as _, executor::block_on};
use parking_lot::Mutex;
use serde_json::{Value, json};
use tokio::sync::mpsc;
use util::command::{Stdio, new_command};

/// A worktree under a root that holds the scripts, as `TestStudio` lays them out.
struct Sandbox {
    root: tempfile::TempDir,
}

impl Sandbox {
    fn new(steps: Value) -> Self {
        let sandbox = Self {
            root: tempfile::tempdir().expect("a temporary directory"),
        };
        std::fs::create_dir_all(sandbox.worktree()).expect("the worktree");
        std::fs::create_dir_all(sandbox.scripts()).expect("the scripts directory");
        sandbox.script("Agent-1", steps);
        sandbox
    }

    fn worktree(&self) -> PathBuf {
        self.root.path().join("worktree")
    }

    fn scripts(&self) -> PathBuf {
        self.root.path().join("studio-fake-scripts")
    }

    fn script(&self, name: &str, steps: Value) {
        std::fs::write(
            self.scripts().join(format!("{name}.json")),
            json!({ "steps": steps }).to_string(),
        )
        .expect("the script is written");
    }

    fn harnesses(&self) -> [(&'static str, Box<dyn Harness>); 2] {
        [
            ("claude", Box::new(claude(&self.root.path().join("config")))),
            ("codex", Box::new(codex())),
        ]
    }
}

/// Answers by the kind of the question and keeps what was asked.
#[derive(Default)]
struct Gate {
    allow_commands: bool,
    asked: Mutex<Vec<PermissionKind>>,
}

#[async_trait::async_trait]
impl PermissionGate for Gate {
    async fn decide(
        &self,
        request: PermissionRequest,
        _mode: AgentMode,
        _cancel: CancellationToken,
    ) -> PermissionDecision {
        let allow = self.allow_commands && matches!(request.kind, PermissionKind::Exec { .. });
        self.asked.lock().push(request.kind);
        if allow {
            PermissionDecision::AllowOnce
        } else {
            PermissionDecision::Deny { reason: None }
        }
    }
}

struct Run {
    events: Vec<AgentEvent>,
}

impl Run {
    fn text(&self) -> String {
        self.events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn done(&self) -> (DoneStatus, String, Option<String>) {
        self.events
            .iter()
            .find_map(|event| match event {
                AgentEvent::Done {
                    status,
                    error,
                    session_id,
                    ..
                } => Some((
                    *status,
                    error.clone().unwrap_or_default(),
                    session_id.clone(),
                )),
                _ => None,
            })
            .unwrap_or_else(|| panic!("no Done in {:?}", self.events))
    }
}

fn request(worktree: &Path) -> RunRequest {
    RunRequest {
        prompt: "Fix the total.".into(),
        model: None,
        reasoning: None,
        model_options: Default::default(),
        cwd: worktree.to_string_lossy().into_owned(),
        permission: PermissionMode::Ask,
        resume: None,
        fork: None,
        attachments: Vec::new(),
        skills: Vec::new(),
        auto_compact_tokens: None,
        agent_options: Default::default(),
        drop_prompt: None,
        ephemeral: false,
        profile: None,
    }
}

async fn run(
    harness: &dyn Harness,
    request: RunRequest,
    gate: Option<Arc<Gate>>,
    interrupt: CancellationToken,
) -> Run {
    let (_steering, steering) = mpsc::channel::<Steer>(1);
    let controls = RunControls {
        request_input: Box::new(|_| tokio::sync::oneshot::channel().1),
        steering,
        interrupt,
        permission: tokio::sync::watch::channel(PermissionMode::Ask).1,
        mode: tokio::sync::watch::channel(Default::default()).1,
        permission_gate: gate.map(|gate| gate as Arc<dyn PermissionGate>),
        session_id: Default::default(),
        trusted: true,
    };
    let stop = controls.interrupt.clone();
    let mut stream = harness
        .run(request, controls)
        .await
        .expect("the run starts");
    let events = tokio::time::timeout(Duration::from_secs(20), async {
        let mut events = Vec::new();
        // Codex keeps its server up after a turn, so the stream is read up to `Done`.
        while let Some(event) = stream.next().await {
            let event = event.expect("a stream event");
            // A script says `stop me` before a step that only an interrupt ends.
            if matches!(&event, AgentEvent::TextDelta { text } if text == "stop me") {
                stop.cancel();
            }
            let done = matches!(event, AgentEvent::Done { .. });
            events.push(event);
            if done {
                break;
            }
        }
        events
    })
    .await
    .expect("the run ends");
    Run { events }
}

async fn play(sandbox: &Sandbox, harness: &dyn Harness) -> Run {
    let request = request(&sandbox.worktree());
    run(harness, request, None, CancellationToken::new()).await
}

#[tokio::test]
async fn both_adapters_stream_what_the_script_says_and_writes() {
    for index in 0..2 {
        let sandbox = Sandbox::new(json!([
            { "say": "Looking at the total." },
            { "sleep_ms": 5 },
            { "malformed": true },
            { "write": { "path": "src/total.ts", "text": "export const total = 1;\n" } },
            { "exit": 0 },
        ]));
        let [first, second] = sandbox.harnesses();
        let (name, harness) = if index == 0 { first } else { second };
        let run = play(&sandbox, harness.as_ref()).await;

        assert_eq!(
            run.done().0,
            DoneStatus::Completed,
            "{name}: {:?}",
            run.events
        );
        assert!(run.text().contains("Looking at the total."), "{name}");
        assert!(
            run.events.iter().any(|event| matches!(
                event,
                AgentEvent::ToolCall { call, .. }
                    if matches!(call, ToolCall::WriteFile { .. } | ToolCall::EditFile { .. }
                        | ToolCall::ApplyPatch { .. })
            )),
            "{name}: {:?}",
            run.events
        );
        assert_eq!(
            std::fs::read_to_string(sandbox.worktree().join("src/total.ts")).ok(),
            Some("export const total = 1;\n".into()),
            "{name}"
        );
    }
}

#[tokio::test]
async fn questions_reach_the_gate_and_an_unexpected_answer_fails_the_run() {
    for index in 0..2 {
        let sandbox = Sandbox::new(json!([
            { "ask": { "exec": "npm test" }, "expect": "allow" },
            { "ask": { "edit": "../outside.txt" }, "expect": "deny" },
            { "ask": { "network": "example.com" }, "expect": "deny" },
            { "say": "done" },
        ]));
        sandbox.script(
            "Agent-2",
            json!([{ "ask": { "exec": "ls" }, "expect": "allow" }]),
        );
        let [first, second] = sandbox.harnesses();
        let (name, harness) = if index == 0 { first } else { second };
        let gate = Arc::new(Gate {
            allow_commands: true,
            ..Default::default()
        });
        let answered = run(
            harness.as_ref(),
            request(&sandbox.worktree()),
            Some(gate.clone()),
            CancellationToken::new(),
        )
        .await;

        assert_eq!(
            answered.done().0,
            DoneStatus::Completed,
            "{name}: {:?}",
            answered.events
        );
        assert_eq!(answered.text().trim(), "done", "{name}");
        let asked = gate.asked.lock().clone();
        assert!(
            matches!(&asked[..], [
                PermissionKind::Exec { command, .. },
                edit,
                network,
            ] if command == "npm test"
                && !matches!(edit, PermissionKind::Exec { .. })
                && !matches!(network, PermissionKind::Exec { .. })),
            "{name}: {asked:?}"
        );

        let refused = run(
            harness.as_ref(),
            request(&sandbox.worktree()),
            Some(Arc::new(Gate::default())),
            CancellationToken::new(),
        )
        .await;
        let (status, error, _) = refused.done();
        assert_eq!(status, DoneStatus::Errored, "{name}: {:?}", refused.events);
        assert!(
            error.contains("expected allow, got deny"),
            "{name}: {error}"
        );
    }
}

#[tokio::test]
async fn failures_are_told_apart_the_way_orbit_tells_them() {
    let cases = [
        (
            json!({ "rate_limit": { "until": 1798534800 } }),
            HarnessErrorKind::RateLimited { until: None },
        ),
        (
            json!({ "rate_limit": {} }),
            HarnessErrorKind::RateLimited { until: None },
        ),
        (json!({ "offline": true }), HarnessErrorKind::Offline),
        (
            json!({ "needs_sign_in": true }),
            HarnessErrorKind::AuthRequired,
        ),
    ];
    for (step, expected) in cases {
        let sandbox = Sandbox::new(json!([step]));
        for (name, harness) in sandbox.harnesses() {
            let run = play(&sandbox, harness.as_ref()).await;
            assert_eq!(
                run.done().0,
                DoneStatus::Errored,
                "{name} {step}: {:?}",
                run.events
            );
            // A real CLI's sentence may sit in an `Error` event or in `Done`.
            let told = run.events.iter().any(|event| {
                let message = match event {
                    AgentEvent::Error { message } => message,
                    AgentEvent::Done {
                        error: Some(error), ..
                    } => error,
                    _ => return false,
                };
                std::mem::discriminant(&classify(&HarnessError::Protocol(message.clone())))
                    == std::mem::discriminant(&expected)
            });
            assert!(told, "{name} {step}: {:?}", run.events);
            std::fs::remove_file(sandbox.scripts().join(".Agent-1.state"))
                .expect("the script is free again");
        }
    }
}

#[tokio::test]
async fn a_crash_and_a_hang_end_the_way_they_would() {
    for index in 0..2 {
        let sandbox = Sandbox::new(json!([{ "say": "one" }, { "crash": true }]));
        sandbox.script("Agent-2", json!([{ "say": "stop me" }, { "hang": true }]));
        let [first, second] = sandbox.harnesses();
        let (name, harness) = if index == 0 { first } else { second };

        let crashed = play(&sandbox, harness.as_ref()).await;
        assert_eq!(
            crashed.done().0,
            DoneStatus::Errored,
            "{name}: {:?}",
            crashed.events
        );

        let run = play(&sandbox, harness.as_ref()).await;
        assert_eq!(
            run.done().0,
            DoneStatus::Interrupted,
            "{name}: {:?}",
            run.events
        );
        assert!(run.text().contains("stop me"), "{name}");
    }
}

#[tokio::test]
async fn resuming_plays_the_steps_after_the_exit() {
    for index in 0..2 {
        let sandbox = Sandbox::new(json!([
            { "say": "first turn" },
            { "exit": 0 },
            { "finish_in_text": { "result": "done", "summary": "Fixed the total." } },
        ]));
        let [first, second] = sandbox.harnesses();
        let (name, harness) = if index == 0 { first } else { second };
        let opening = play(&sandbox, harness.as_ref()).await;
        assert_eq!(opening.text().trim(), "first turn", "{name}");

        let mut again = request(&sandbox.worktree());
        again.resume = opening.done().2;
        assert!(again.resume.is_some(), "{name}: {:?}", opening.events);
        let reminded = run(harness.as_ref(), again, None, CancellationToken::new()).await;
        let text = reminded.text();
        assert!(!text.contains("first turn"), "{name}: {text}");
        assert!(
            text.contains(
                "```moon-outcome\n{\"result\":\"done\",\"summary\":\"Fixed the total.\"}\n```"
            ),
            "{name}: {text}"
        );
    }
}

/// Runs the fake by hand, for what the adapters do not pass yet.
fn talk(sandbox: &Sandbox, arguments: &[&str], input: &[Value]) -> Vec<Value> {
    let mut command = new_command(FAKE_CLI);
    command
        .args(arguments)
        .current_dir(sandbox.worktree())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped());
    let mut child = command.spawn().expect("the fake starts");
    let mut stdin = child.stdin.take().expect("stdin");
    let lines: String = input.iter().map(|line| format!("{line}\n")).collect();
    block_on(async {
        stdin.write_all(lines.as_bytes()).await?;
        stdin.close().await
    })
    .expect("the fake reads");
    drop(stdin);
    let output = block_on(child.output()).expect("the fake ends");
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON"))
        .collect()
}

fn said(frames: &[Value]) -> Vec<&str> {
    frames
        .iter()
        .filter_map(|frame| {
            frame
                .pointer("/event/delta/text")
                .or_else(|| frame.pointer("/params/delta"))?
                .as_str()
        })
        .collect()
}

#[test]
fn a_folder_of_scripts_is_read_by_agent_name_and_run() {
    let sandbox = Sandbox::new(json!([]));
    for name in ["Developer-1", "Developer-2", "Reviewer-1", "MainAgent-1"] {
        sandbox.script(name, json!([{ "say": name }, { "exit": 0 }]));
    }
    let user = json!({ "type": "user", "message": { "content": "go" } });
    let claude = |instructions: &str| {
        talk(
            &sandbox,
            &["--append-system-prompt", instructions],
            std::slice::from_ref(&user),
        )
    };

    assert_eq!(
        said(&claude("You are the Developer.\nRules.")),
        ["Developer-1"]
    );
    assert_eq!(said(&claude("You are the Reviewer.")), ["Reviewer-1"]);
    assert_eq!(said(&claude("You are the Developer.")), ["Developer-2"]);
    let codex = talk(
        &sandbox,
        &["app-server"],
        &[
            json!({ "id": 1, "method": "thread/start", "params": {
                "developerInstructions": "Be short.",
                "baseInstructions": "You are Main Agent in Moon Studio.",
            } }),
            json!({ "id": 2, "method": "turn/start", "params": {} }),
        ],
    );
    assert_eq!(said(&codex), ["MainAgent-1"]);
}

#[tokio::test]
async fn each_message_is_completed() {
    for index in 0..2 {
        let sandbox = Sandbox::new(json!([
            { "say": "one" },
            { "write": { "path": "a.txt", "text": "a" } },
            { "say": "two" },
            { "exit": 0 },
        ]));
        let [first, second] = sandbox.harnesses();
        let (name, harness) = if index == 0 { first } else { second };
        let run = play(&sandbox, harness.as_ref()).await;
        let mut order: Vec<&str> = run
            .events
            .iter()
            .filter_map(|event| match event {
                AgentEvent::TextDelta { text } => Some(text.trim()).filter(|text| !text.is_empty()),
                AgentEvent::AssistantMessageCompleted { .. } => Some("completed"),
                _ => None,
            })
            .collect();
        // Claude Code also completes a message that only holds a tool call.
        order.dedup();
        assert_eq!(order, ["one", "completed", "two", "completed"], "{name}");
    }
}

#[test]
fn a_run_reports_only_the_tools_it_was_left_with() {
    let sandbox = Sandbox::new(json!([{ "exit": 0 }]));
    let user = json!({ "type": "user", "message": { "content": "go" } });
    let frames = talk(&sandbox, &["--tools", ""], &[user]);
    assert_eq!(frames[0]["tools"], json!([]), "{frames:?}");

    let start = |isolated: Value| {
        let sandbox = Sandbox::new(json!([]));
        let params = json!({ "dynamicTools": [], "isolatedDynamicTools": isolated });
        let start = json!({ "id": 1, "method": "thread/start", "params": params });
        talk(&sandbox, &["app-server"], &[start])[0]["result"].clone()
    };
    assert_eq!(start(true.into())["isolatedDynamicTools"], true);
    assert_eq!(start(Value::Null).get("isolatedDynamicTools"), None);
}

/// Answers `initialize`, takes the notification, and answers one call.
const TOOL_SERVER: &str = r#"read -r line
echo '{"jsonrpc":"2.0","id":1,"result":{}}'
read -r line
read -r line
printf '%s\n' "$line" > call.json
echo '{"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"Saved."}],"isError":false}}'
"#;

#[test]
fn a_call_goes_through_the_tool_server_each_cli_was_given() {
    let call = json!([
        { "call": { "tool": "finish", "arguments": { "result": "done" } } },
        { "exit": 0 },
    ]);
    let server = json!({ "command": "sh", "args": ["-c", TOOL_SERVER] });

    let sandbox = Sandbox::new(call.clone());
    let frames = talk(
        &sandbox,
        &[
            "--mcp-config",
            &json!({ "mcpServers": { "moon": server } }).to_string(),
        ],
        &[json!({ "type": "user", "message": { "content": "go" } })],
    );
    assert!(
        frames
            .iter()
            .any(|frame| { frame.pointer("/message/content/0/content") == Some(&json!("Saved.")) }),
        "{frames:?}"
    );
    let sent = std::fs::read_to_string(sandbox.worktree().join("call.json")).expect("the call");
    assert!(sent.contains(r#""name":"finish""#), "{sent}");

    let sandbox = Sandbox::new(call.clone());
    let frames = talk(
        &sandbox,
        &["app-server"],
        &[
            json!({ "id": 1, "method": "thread/start", "params": { "config": {
                "mcp_servers.moon.command": "sh",
                "mcp_servers.moon.args": ["-c", TOOL_SERVER],
            } } }),
            json!({ "id": 2, "method": "turn/start", "params": {} }),
        ],
    );
    assert!(
        frames.iter().any(|frame| {
            frame.pointer("/params/item/result/content/0/text") == Some(&json!("Saved."))
        }),
        "{frames:?}"
    );

    // With dynamic tools, as for Main Agent, the caller runs the tool.
    let sandbox = Sandbox::new(call);
    let frames = talk(
        &sandbox,
        &["app-server"],
        &[
            json!({ "id": 1, "method": "thread/start", "params": { "dynamicTools": [] } }),
            json!({ "id": 2, "method": "turn/start", "params": {} }),
            json!({ "id": 1, "result": {
                "success": true, "contentItems": [{ "type": "inputText", "text": "Paused." }],
            } }),
        ],
    );
    assert!(
        frames.iter().any(|frame| {
            frame["method"] == "item/tool/call" && frame["params"]["tool"] == "finish"
        }),
        "{frames:?}"
    );
    assert!(
        frames.iter().any(|frame| {
            frame.pointer("/params/item/contentItems/0/text") == Some(&json!("Paused."))
        }),
        "{frames:?}"
    );
}

#[gpui::test]
#[ignore = "TestStudio needs the store of WP-101 and the engine of WP-114"]
async fn a_studio_opens_over_the_fake_cli(cx: &mut gpui::TestAppContext) {
    let studio = studio(cx);
    studio.script("Agent-1", json!([{ "exit": 0 }]));
    studio.settle(cx).await;
    assert_eq!(studio.processes_left(), 0);
    assert_eq!(studio.git(&["rev-list", "--count", "HEAD"]), "1\n");
    assert!(studio.board(cx).projects.contains_key(&studio.project));
    let studio = studio.restart(cx);
    assert!(studio.board(cx).projects.contains_key(&studio.project));
}
