use std::{collections::BTreeMap, path::Path, process::Command, sync::Arc, time::Duration};

use agent_pieces::ENCLOSING_SYMBOLS;
use agent_spi::{
    PieceId, PieceOutcome, PieceRun, TokenUsage, ToolEvent, TurnOutcome, TurnRecord, UsageSource,
};
use gpui::TestAppContext;
use language::LanguageRegistry;
use project::project_settings::ProjectSettings;
use serde_json::json;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::*;

const BASE: &str = "pub fn double(value: i32) -> i32 {\n    let result = value;\n    result\n}\n";
const FIX: &str =
    "pub fn double(value: i32) -> i32 {\n    let result = value * 2;\n    result\n}\n";

#[allow(clippy::disallowed_methods, reason = "a test may block its thread")]
fn git(root: &Path, arguments: &[&str]) -> String {
    let output = Command::new("git")
        .args([
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.com",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(arguments)
        .current_dir(root)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git starts");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_string()
}

/// A repository whose second commit fixes `double`, and a task that asks for the fix.
struct Fixture {
    directory: TempDir,
}

impl Fixture {
    fn new() -> Self {
        let directory = TempDir::new().expect("folder");
        let repository = directory.path().join("repository");
        std::fs::create_dir_all(repository.join("src")).expect("folder");
        git(&repository, &["init", "--quiet"]);
        let mut commits = Vec::new();
        for text in [BASE, FIX] {
            std::fs::write(repository.join("src/lib.rs"), text).expect("write");
            git(&repository, &["add", "."]);
            git(&repository, &["commit", "--quiet", "-m", "change"]);
            commits.push(git(&repository, &["rev-parse", "HEAD"]));
        }
        let task = directory.path().join("tasks/double");
        std::fs::create_dir_all(&task).expect("folder");
        std::fs::write(
            task.join("check.sh"),
            "echo checked\ngrep -q 'value \\* 2' src/lib.rs\n",
        )
        .expect("write");
        std::fs::write(
            task.join("task.toml"),
            format!(
                "base = \"{}\"\nfix = \"{}\"\nprompt = \"Make double return twice its argument.\"\ncheck = \"sh hidden/check.sh\"\n[[files]]\nsource = \"check.sh\"\ntarget = \"hidden/check.sh\"\nmode = \"write\"\n",
                commits[0], commits[1]
            ),
        )
        .expect("write");
        Self { directory }
    }

    fn tasks(&self) -> TaskSet {
        TaskSet::load(&self.directory.path().join("tasks")).expect("tasks")
    }

    async fn checkout(&self) -> Checkout {
        Checkout::new(
            &self.directory.path().join("repository"),
            &self.directory.path().join("workspace"),
        )
        .await
        .expect("checkout")
    }
}

fn run_options() -> RunOptions {
    RunOptions {
        model: "recorded-model".into(),
        max_steps: 10,
        agent_timeout: Duration::from_secs(3600),
        warm_timeout: Duration::from_secs(60),
        check_timeout: Duration::from_secs(60),
        // The scripts are this test's own, and not every machine has a sandbox.
        confinement: Confinement::Host,
    }
}

fn call(name: &str, input: serde_json::Value, input_tokens: u64) -> RecordedReply {
    RecordedReply {
        messages: 0,
        chunks: vec![
            RecordedChunk::ToolCall {
                id: name.into(),
                name: name.into(),
                input,
            },
            RecordedChunk::Usage {
                usage: TokenUsage {
                    input: input_tokens,
                    cached_input: input_tokens / 2,
                    output: 10,
                    source: UsageSource::Provider,
                },
            },
            RecordedChunk::Finished {
                reason: RecordedFinish::ToolCalls,
            },
        ],
        error: None,
    }
}

/// The model's answers. Each request adds the answer before it and that tool's result.
fn conversation() -> Vec<RecordedReply> {
    let mut replies = vec![
        call("search", json!({"pattern": "let result"}), 100),
        call(
            "read_range",
            json!({"path": "src/lib.rs", "start_line": 1, "end_line": 4}),
            200,
        ),
        call(
            "edit_editor_buffer",
            json!({
                "path": "src/lib.rs",
                "old_text": "let result = value;",
                "new_text": "let result = value * 2;",
            }),
            300,
        ),
        RecordedReply {
            messages: 0,
            chunks: vec![
                RecordedChunk::Text {
                    text: "Done.".into(),
                },
                RecordedChunk::Usage {
                    usage: TokenUsage {
                        input: 400,
                        cached_input: 200,
                        output: 5,
                        source: UsageSource::Provider,
                    },
                },
                RecordedChunk::Finished {
                    reason: RecordedFinish::Stop,
                },
            ],
            error: None,
        },
    ];
    for (index, reply) in replies.iter_mut().enumerate() {
        reply.messages = 1 + 2 * index;
    }
    replies
}

#[gpui::test]
async fn a_replayed_run_goes_from_the_recording_to_a_checked_result(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let checkout = fixture.checkout().await;
    let mut tasks = fixture.tasks();
    let task = tasks.tasks[0].clone();
    let options = run_options();

    let app = cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        ProjectSettings::register(cx);
        release_channel::init_test(
            semver::Version::new(0, 0, 0),
            release_channel::ReleaseChannel::Dev,
            cx,
        );
        let languages = Arc::new(LanguageRegistry::new(cx.background_executor().clone()));
        languages.add(language::rust_lang());
        EvalApp::new(languages, cx).expect("app")
    });
    let mut cx = cx.to_async();

    assert!(!tasks.is_validated(&task));
    let validation = validate_task(&task, &checkout, &options)
        .await
        .expect("validated");
    assert!(!validation.base_passed && validation.fix_passed);
    tasks
        .record_validation(task.id.clone(), validation)
        .expect("saved");
    assert!(fixture.tasks().is_validated(&task));

    let recording = fixture.directory.path().join("recordings/double.jsonl");
    write_recording(&recording, &conversation()).expect("written");
    let mut results = Vec::new();
    for branch in [Branch::A0, Branch::A1, Branch::A1] {
        let planned = PlannedRun {
            task: task.id.clone(),
            branch,
            repeat: 0,
        };
        let replies = read_recording(&recording).expect("recording");
        let (record, recorded) = run_task(
            &task,
            &planned,
            &checkout,
            ModelSource::Replay(replies),
            &options,
            &app,
            &mut cx,
        )
        .await
        .expect("run");
        assert_eq!(
            recorded,
            conversation(),
            "a replay records itself unchanged"
        );
        results.push(record);
    }

    let baseline = &results[0];
    assert!(baseline.success, "{baseline:?}");
    assert_eq!(baseline.source, RunSource::Replay);
    assert_eq!(baseline.error, None);
    assert_eq!(baseline.denied_requests, 0);
    assert_eq!(baseline.turn.outcome, TurnOutcome::Completed);
    assert_eq!(baseline.turn.steps, 4);
    assert_eq!(baseline.turn.usage.input, 1000);
    assert_eq!(baseline.turn.usage.uncached_input(), 500);
    let tools = |record: &RunRecord| {
        record
            .turn
            .tools
            .iter()
            .map(|tool| (tool.tool.clone(), tool.is_error))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        tools(baseline),
        ["search", "read_range", "edit_editor_buffer"].map(|tool| (tool.to_string(), false))
    );
    assert!(
        baseline
            .turn
            .tools
            .iter()
            .all(|tool| tool.pieces.is_empty())
    );

    let enriched = &results[1];
    assert_eq!(enriched.turn.pieces, [PieceId::from(ENCLOSING_SYMBOLS)]);
    let search = &enriched.turn.tools[0].pieces;
    assert_eq!(search.len(), 1, "{search:?}");
    assert_eq!(search[0].outcome, PieceOutcome::Applied);

    let without_times = |record: &RunRecord| {
        let mut record = record.clone();
        record.check_ms = 0;
        record.turn.started_at = 0;
        record.turn.ended_at = 0;
        for tool in &mut record.turn.tools {
            tool.duration_ms = 0;
            for piece in &mut tool.pieces {
                piece.duration_ms = 0;
            }
        }
        record
    };
    assert_eq!(without_times(&results[1]), without_times(&results[2]));

    // Another number of messages means that the run went a different way than the recorded one.
    let mut diverged = conversation();
    diverged[2].messages += 1;
    let planned = results[0].key();
    assert!(
        run_task(
            &task,
            &planned,
            &checkout,
            ModelSource::Replay(diverged),
            &options,
            &app,
            &mut cx,
        )
        .await
        .is_err()
    );

    let report = render(&ReportInput {
        tasks: &tasks,
        records: &results,
        repeats: 1,
    })
    .expect("report");
    assert!(report.contains("| 0 | The task set runs on A0 | not run |"));
    assert!(report.contains("which are no evidence: 3."), "{report}");
}

#[test]
fn a_changed_check_needs_a_new_validation() {
    let fixture = Fixture::new();
    let mut tasks = fixture.tasks();
    let task = tasks.tasks[0].clone();
    let mut validation = Validation {
        check_digest: task.check_digest(),
        base_passed: true,
        fix_passed: true,
        sandboxed: false,
        platform: "test".into(),
        checked_at: "2026-01-01T00:00:00Z".into(),
        base_output: String::new(),
    };
    tasks
        .record_validation(task.id.clone(), validation.clone())
        .expect("saved");
    assert!(
        !tasks.is_validated(&task),
        "a check that passes at the base proves nothing"
    );
    validation.base_passed = false;
    tasks
        .record_validation(task.id.clone(), validation)
        .expect("saved");
    assert!(tasks.is_validated(&task));

    let mut other_prompt = task.clone();
    other_prompt.prompt.push('!');
    assert!(tasks.is_validated(&other_prompt));
    assert_ne!(other_prompt.digest(), task.digest());

    let script = fixture.directory.path().join("tasks/double/check.sh");
    std::fs::write(script, "true\n").expect("write");
    assert!(fixture.tasks().validated().is_empty());

    assert!(tasks.select(&["missing".into()]).is_err());
}

#[test]
fn a_checkout_refuses_a_folder_it_did_not_make() {
    let fixture = Fixture::new();
    let root = fixture.directory.path();
    let repository = root.join("repository");
    let other = root.join("other");
    std::fs::create_dir(&other).expect("folder");
    std::fs::write(other.join("mine.txt"), "keep").expect("write");
    smol::block_on(async {
        assert!(Checkout::new(&repository, &other).await.is_err());
        assert!(
            Checkout::new(&repository, &repository.join("inside"))
                .await
                .is_err()
        );
    });
    assert!(other.join("mine.txt").exists());
}

#[test]
fn the_tasks_in_the_repository_load() {
    let tasks =
        TaskSet::load(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/tasks"))).expect("tasks");
    assert_eq!(tasks.tasks.len(), 40);
    for id in tasks.validations.keys() {
        assert!(tasks.tasks.iter().any(|task| &task.id == id), "{id}");
    }
}

/// Twelve validated tasks that exist only in memory.
fn synthetic_tasks() -> TaskSet {
    let tasks = (0..12)
        .map(|index| Task {
            id: format!("task-{index:02}"),
            base_commit: "0".repeat(40),
            fix_commit: "1".repeat(40),
            prompt: "Do it.".into(),
            check: "true".into(),
            warm: None,
            check_files: Vec::new(),
        })
        .collect::<Vec<_>>();
    let mut set = TaskSet::default();
    set.validations = tasks
        .iter()
        .map(|task| {
            (
                task.id.clone(),
                Validation {
                    check_digest: task.check_digest(),
                    base_passed: false,
                    fix_passed: true,
                    sandboxed: true,
                    platform: "test".into(),
                    checked_at: "2026-01-01T00:00:00Z".into(),
                    base_output: String::new(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    set.tasks = tasks;
    set
}

fn live_run(task: &Task, branch: Branch, success: bool, uncached: u64) -> RunRecord {
    RunRecord {
        version: 1,
        task: task.id.clone(),
        task_digest: task.digest(),
        branch,
        repeat: 0,
        source: RunSource::Live,
        model: "model".into(),
        max_steps: 40,
        success,
        check_exit_code: Some(i32::from(!success)),
        check_ms: 1,
        check_sandboxed: true,
        error: None,
        provider_failed: false,
        agent_checks: vec![
            CheckStep {
                step: 2,
                passed: false,
            },
            CheckStep {
                step: 5,
                passed: true,
            },
        ],
        denied_requests: 0,
        turn: TurnRecord {
            started_at: 0,
            ended_at: 1000,
            model: Some("model".into()),
            pieces: Vec::new(),
            steps: 6,
            outcome: TurnOutcome::Completed,
            usage: TokenUsage {
                input: uncached * 2,
                cached_input: uncached,
                output: 1,
                source: UsageSource::Provider,
            },
            check_passed: Some(success),
            tools: vec![ToolEvent {
                step: 1,
                tool: "search".into(),
                raw_bytes: 1,
                duration_ms: 1,
                sandboxed: None,
                is_error: false,
                pieces: vec![PieceRun {
                    piece: PieceId::from(ENCLOSING_SYMBOLS),
                    outcome: PieceOutcome::Applied,
                    added_tokens: 5,
                    duration_ms: 7,
                }],
            }],
        },
    }
}

#[test]
fn the_report_applies_the_rule_and_leaves_the_rest_not_run() {
    let tasks = synthetic_tasks();
    let render = |records: &[RunRecord]| {
        render(&ReportInput {
            tasks: &tasks,
            records,
            repeats: 1,
        })
    };
    let empty = render(&[]).expect("report");
    for branch in Branch::ALL.iter().skip(1) {
        assert!(
            empty.contains(&format!("| {branch} | 0 | 0 | not run |")),
            "{empty}"
        );
    }
    assert!(!empty.contains("keep:"));

    let mut records = Vec::new();
    for (index, task) in tasks.tasks.iter().enumerate() {
        let spent = 1000 + index as u64;
        records.push(live_run(task, Branch::A0, true, spent));
        records.push(live_run(task, Branch::A1, true, spent / 2));
        records.push(live_run(task, Branch::A2, index != 0, spent / 2));
    }
    // One pair is missing, so A3 is not decided.
    for task in tasks.tasks.iter().skip(1) {
        records.push(live_run(task, Branch::A3, true, 1));
    }
    let report = render(&records).expect("report");
    let gate = |branch: &str| {
        report
            .lines()
            .find(|line| line.contains(&format!("| {branch}: ")))
            .expect("gate")
            .to_string()
    };
    assert!(gate("A1").contains("keep: improves uncached input per passed task"));
    assert!(gate("A2").contains("stay in Trying: success is 8.3 points below A0"));
    assert!(gate("A3").contains("undecided: 11 of 12 pairs"));
    assert!(gate("A4").contains("not run"));
    assert!(report.contains("| enclosing_symbols | 47 | 7 ms | 0.0% | 5 |"));

    assert!(report.contains("| failure_packet | not run |"));

    let mut unreported = records.clone();
    unreported[1].turn.usage.source = UsageSource::Estimated;
    let report = render(&unreported).expect("report");
    assert!(!report.contains("keep:"), "{report}");
    assert!(report.contains("1 of 12 pairs lack usage"), "{report}");
    assert!(report.contains("does not count as improved"), "{report}");

    // An outage, a replay and a result of an older task must not fill the gap.
    let gap = &tasks.tasks[0];
    let mut outage = live_run(gap, Branch::A3, true, 1);
    outage.provider_failed = true;
    let mut replay = live_run(gap, Branch::A3, true, 1);
    replay.source = RunSource::Replay;
    let mut outdated = live_run(gap, Branch::A3, true, 1);
    outdated.task_digest = "old".into();
    records.extend([outage, replay, outdated]);
    let report = render(&records).expect("report");
    assert!(report.contains("undecided: 11 of 12 pairs"));

    records[0].model = "another".into();
    assert!(render(&records).is_err(), "models must not be mixed");
}
