use std::{
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use agent_spi::{
    PieceOutcome, PieceRun, TokenUsage, ToolEvent, TurnOutcome, TurnRecord, UsageSource,
};
use anyhow::Result;
use gpui::{AppContext as _, TestAppContext};

use crate::{
    AgentChangeTracker, BaselineSource, HunkFilter, HunkStatus, KeptReason, NewNote,
    NotCapturedReason, NoteKind, RewindAction, RewindFailed, RewindOutcome, RewindPlan, SessionKey,
    TurnEnd, TurnId, content_hash,
    disk_backend::WriteHooks,
    disk_backend_tests::{Harness, git, kill_child, plain_directory, repository, session},
    in_memory::InMemoryBackend,
    layers::FileLayers,
    ledger::{Ledger, MIGRATIONS, REVIEW_MIGRATIONS, StoredSession},
};

const DAY: i64 = 24 * 60 * 60;

impl Harness {
    async fn gated_write(
        &self,
        session: &SessionKey,
        name: &str,
        content: &str,
        cx: &mut TestAppContext,
    ) {
        let path = self.path(name);
        self.tracker
            .update(cx, |tracker, cx| {
                tracker.capture_baseline(session, &path, cx)
            })
            .await
            .expect("capture");
        self.agent_writes(session, name, content, cx).await;
    }

    async fn capture(&self, session: &SessionKey, name: &str, cx: &mut TestAppContext) {
        let path = self.path(name);
        self.tracker
            .update(cx, |tracker, cx| {
                tracker.capture_baseline(session, &path, cx)
            })
            .await
            .expect("capture");
    }

    fn person_saves(&self, name: &str, content: &str, cx: &mut TestAppContext) {
        let path = self.path(name);
        fs::write(&path, content).expect("person save");
        self.tracker.update(cx, |tracker, cx| {
            tracker.note_person_saved(&path, content.to_owned(), cx)
        });
    }

    /// The next gate or turn start sets the returned flag once it read what files hold, before
    /// the tracker does anything with that.
    fn watch_captures(&self) -> Arc<AtomicBool> {
        let captured = Arc::new(AtomicBool::new(false));
        self.backend.write_hooks.replace(Arc::new(WriteHooks {
            after_capture: Some(Box::new({
                let captured = captured.clone();
                move || captured.store(true, Ordering::Relaxed)
            })),
            ..WriteHooks::default()
        }));
        captured
    }

    async fn finish(&self, turn: TurnId, cx: &mut TestAppContext) {
        self.tracker
            .update(cx, |tracker, cx| tracker.end_turn(turn, TurnEnd::Done, cx));
        self.backend.flushed().await;
    }

    async fn plan(
        &self,
        session: &SessionKey,
        turn_no: u32,
        cx: &mut TestAppContext,
    ) -> RewindPlan {
        self.tracker
            .update(cx, |tracker, cx| tracker.rewind_plan(session, turn_no, cx))
            .await
            .expect("plan")
    }

    async fn rewind(&self, plan: RewindPlan, cx: &mut TestAppContext) -> Result<RewindOutcome> {
        self.tracker
            .update(cx, |tracker, cx| tracker.rewind(plan, cx))
            .await
    }

    async fn undo(&self, outcome: &RewindOutcome, cx: &mut TestAppContext) -> Result<()> {
        self.tracker
            .update(cx, |tracker, cx| tracker.undo(outcome.decision, cx))
            .await
    }
}

fn run_until_captured(captured: &AtomicBool, cx: &mut TestAppContext) {
    let started = std::time::Instant::now();
    while started.elapsed() < std::time::Duration::from_secs(30) {
        if captured.load(Ordering::Relaxed) {
            return;
        }
        if !cx.executor().tick() {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }
    panic!("nothing was captured");
}

fn restored(plan: &RewindPlan) -> Vec<(String, RewindAction)> {
    plan.restore
        .iter()
        .map(|file| (name_of(&file.abs_path), file.action))
        .collect()
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_owned()
}

#[gpui::test]
async fn rewinding_two_turns_keeps_a_file_the_person_edited(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a1\na2\n"), ("b.txt", "b\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");

    let turn = harness.begin_turn(&claude, cx).await;
    harness.gated_write(&claude, "a.txt", "A1\na2\n", cx).await;
    harness.finish(turn, cx).await;
    let turn = harness.begin_turn(&claude, cx).await;
    harness.gated_write(&claude, "a.txt", "A1\nA2\n", cx).await;
    harness.gated_write(&claude, "b.txt", "B\n", cx).await;
    harness.finish(turn, cx).await;
    let turn = harness.begin_turn(&claude, cx).await;
    harness
        .gated_write(&claude, "a.txt", "A1\nA2\na3\n", cx)
        .await;
    harness.finish(turn, cx).await;
    fs::write(harness.path("b.txt"), "B\nmine\n").expect("person edit");

    let plan = harness.plan(&claude, 2, cx).await;
    assert_eq!(plan.turns, [2, 3]);
    assert_eq!(
        restored(&plan),
        [("a.txt".to_owned(), RewindAction::Restore)]
    );
    assert_eq!(plan.restore[0].turns, [2, 3]);
    assert!(!plan.restore[0].includes_unreported_changes);
    assert_eq!(plan.kept.len(), 1);
    assert_eq!(name_of(&plan.kept[0].abs_path), "b.txt");
    assert_eq!(plan.kept[0].reason, KeptReason::EditedSince);

    let outcome = harness.rewind(plan, cx).await.expect("rewind");
    assert_eq!(harness.read("a.txt").as_deref(), Some("A1\na2\n"));
    assert_eq!(harness.read("b.txt").as_deref(), Some("B\nmine\n"));
    let hunks: Vec<_> = harness
        .hunks(HunkFilter::Project, cx)
        .into_iter()
        .filter(|hunk| hunk.path.path.as_unix_str() == "a.txt")
        .collect();
    assert_eq!(hunks.len(), 1, "the first turn's change is still pending");
    assert_eq!(hunks[0].status, HunkStatus::Pending);
    assert_eq!(
        harness
            .hunk_text(hunks[0].id, cx)
            .map(|text| (text.before, text.after)),
        Some(("a1\n".to_owned(), "A1\n".to_owned()))
    );

    // A rewind can follow a rewind.
    let further = harness.plan(&claude, 1, cx).await;
    assert_eq!(further.restore.len(), 1);
    assert_eq!(further.restore[0].target.as_deref(), Some("a1\na2\n"));

    harness.undo(&outcome, cx).await.expect("undo");
    assert_eq!(harness.read("a.txt").as_deref(), Some("A1\nA2\na3\n"));
    assert!(harness.undo(&outcome, cx).await.is_err(), "undoable once");
    assert_eq!(harness.plan(&claude, 2, cx).await.restore.len(), 1);
}

#[gpui::test]
async fn an_edit_between_the_rewound_turns_is_kept(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    harness.gated_write(&claude, "a.txt", "A\n", cx).await;
    harness.finish(turn, cx).await;
    fs::write(harness.path("a.txt"), "A\nmine\n").expect("person edit");
    let turn = harness.begin_turn(&claude, cx).await;
    harness
        .gated_write(&claude, "a.txt", "AA\nmine\n", cx)
        .await;
    harness.finish(turn, cx).await;

    let plan = harness.plan(&claude, 1, cx).await;
    assert!(plan.restore.is_empty());
    assert_eq!(plan.kept[0].reason, KeptReason::EditedBetween);
    let plan = harness.plan(&claude, 2, cx).await;
    assert_eq!(plan.restore[0].target.as_deref(), Some("A\nmine\n"));
}

#[gpui::test]
async fn created_and_deleted_files_rewind_and_come_back(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("tool.sh", "#!/bin/sh\n"), ("keep.txt", "k\n")]);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(root.join("tool.sh"), fs::Permissions::from_mode(0o755))
            .expect("make executable");
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-q", "-m", "mode"]);
    }
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    harness
        .gated_write(&claude, "new.rs", "fn main() {}\n", cx)
        .await;
    harness.gated_write(&claude, "empty.txt", "", cx).await;
    fs::remove_file(harness.path("tool.sh")).expect("command deletes");
    harness.finish(turn, cx).await;

    let plan = harness.plan(&claude, 1, cx).await;
    assert_eq!(
        restored(&plan),
        [
            ("empty.txt".to_owned(), RewindAction::Delete),
            ("new.rs".to_owned(), RewindAction::Delete),
            ("tool.sh".to_owned(), RewindAction::Recreate),
        ]
    );
    let outcome = harness.rewind(plan, cx).await.expect("rewind");
    assert_eq!(harness.read("new.rs"), None);
    assert_eq!(harness.read("empty.txt"), None);
    assert_eq!(harness.read("tool.sh").as_deref(), Some("#!/bin/sh\n"));
    assert!(harness.hunks(HunkFilter::Project, cx).is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = fs::metadata(harness.path("tool.sh"))
            .expect("metadata")
            .permissions()
            .mode();
        assert_eq!(mode & 0o111, 0o111, "still executable");
    }

    harness.undo(&outcome, cx).await.expect("undo");
    assert_eq!(harness.read("new.rs").as_deref(), Some("fn main() {}\n"));
    assert_eq!(harness.read("empty.txt").as_deref(), Some(""));
    assert_eq!(harness.read("tool.sh"), None);
}

#[gpui::test]
async fn a_three_mebibyte_file_is_not_captured_and_stays(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let large = "x\n".repeat(3 * 1024 * 1024 / 2);
    let (directory, root) = repository(&[("big.txt", &large), ("a.txt", "a\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    let edited = format!("{large}agent\n");
    harness.gated_write(&claude, "big.txt", &edited, cx).await;
    harness.gated_write(&claude, "a.txt", "A\n", cx).await;
    harness.finish(turn, cx).await;

    let plan = harness.plan(&claude, 1, cx).await;
    assert_eq!(
        plan.not_captured,
        [(harness.path("big.txt"), NotCapturedReason::TooLarge)]
    );
    harness.rewind(plan, cx).await.expect("rewind");
    assert_eq!(harness.read("big.txt"), Some(edited));
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\n"));
}

#[gpui::test]
async fn commands_are_captured_even_when_the_agent_commits(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\n"), ("b.txt", "b\n"), ("c.txt", "c\n")]);
    fs::write(root.join(".gitignore"), "ignored.txt\n").expect("ignore file");
    fs::write(root.join("ignored.txt"), "secret\n").expect("ignored file");
    fs::write(root.join("mine.txt"), "untracked\n").expect("untracked file");
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    harness.gated_write(&claude, "a.txt", "A\n", cx).await;
    // A formatter over the edit, a script, and a commit that makes the live index useless.
    fs::write(harness.path("a.txt"), "A;\n").expect("format");
    fs::write(harness.path("b.txt"), "B\n").expect("script");
    fs::write(harness.path("mine.txt"), "overwritten\n").expect("script");
    fs::write(harness.path("made.txt"), "made\n").expect("script");
    harness
        .agent_writes(&claude, "ignored.txt", "gone\n", cx)
        .await;
    git(&harness.root, &["add", "-A"]);
    git(&harness.root, &["commit", "-q", "-m", "agent"]);
    harness.finish(turn, cx).await;

    let plan = harness.plan(&claude, 1, cx).await;
    assert_eq!(
        restored(&plan),
        [
            ("a.txt".to_owned(), RewindAction::Restore),
            ("b.txt".to_owned(), RewindAction::Restore),
            ("made.txt".to_owned(), RewindAction::Delete),
            ("mine.txt".to_owned(), RewindAction::Restore),
        ]
    );
    assert!(
        plan.restore
            .iter()
            .all(|file| file.includes_unreported_changes)
    );
    // Never mistaken for a file the agent created, which a rewind would delete.
    assert_eq!(
        plan.not_captured,
        [(
            harness.path("ignored.txt"),
            NotCapturedReason::NoEarlierCopy
        )]
    );
    assert!(plan.incomplete_turns.is_empty());
    harness.rewind(plan, cx).await.expect("rewind");
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\n"));
    assert_eq!(harness.read("b.txt").as_deref(), Some("b\n"));
    assert_eq!(harness.read("mine.txt").as_deref(), Some("untracked\n"));
    assert_eq!(harness.read("made.txt"), None);
    assert_eq!(harness.read("ignored.txt").as_deref(), Some("gone\n"));
}

#[gpui::test]
async fn converted_line_endings_come_back_byte_for_byte(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[(".gitattributes", "*.txt text eol=crlf\n")]);
    fs::write(root.join("dos.txt"), "one\r\ntwo\r\n").expect("file");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "crlf"]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "dos.txt", "one\r\nTWO\r\n", cx)
        .await;
    harness.finish(turn, cx).await;
    let plan = harness.plan(&claude, 1, cx).await;
    harness.rewind(plan, cx).await.expect("rewind");
    assert_eq!(harness.read("dos.txt").as_deref(), Some("one\r\ntwo\r\n"));
}

#[gpui::test]
async fn a_noted_edit_by_the_person_during_a_turn_is_never_rewound(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) =
        repository(&[("a.txt", "a\n"), ("mine.txt", "m\n"), ("mixed.txt", "x\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    harness.gated_write(&claude, "a.txt", "A\n", cx).await;
    harness.gated_write(&claude, "mixed.txt", "X\n", cx).await;
    for (name, text) in [("mine.txt", "m\nperson\n"), ("mixed.txt", "X\nperson\n")] {
        fs::write(harness.path(name), text).expect("person edit");
        let path = harness.path(name);
        harness.tracker.update(cx, |_, cx| {
            harness.backend.note_human_edit(&path, text.to_owned(), cx)
        });
    }
    harness
        .gated_write(&claude, "mixed.txt", "XX\nperson\n", cx)
        .await;
    harness.finish(turn, cx).await;

    let plan = harness.plan(&claude, 1, cx).await;
    assert_eq!(
        restored(&plan),
        [("a.txt".to_owned(), RewindAction::Restore)]
    );
    assert_eq!(plan.kept.len(), 1);
    assert_eq!(name_of(&plan.kept[0].abs_path), "mixed.txt");
    assert_eq!(plan.kept[0].reason, KeptReason::EditedBetween);
}

#[gpui::test]
async fn a_save_between_the_gate_and_the_write_is_never_taken_for_the_agent_s(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let files = [("a.txt", "one\ntwo\n"), ("b.txt", "one\ntwo\n")];
    let (directory, root) = repository(&files);
    let mut harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    for (name, _) in files {
        harness.capture(&claude, name, cx).await;
        harness.person_saves(name, "one\ntwo\nmine\n", cx);
        harness
            .agent_writes(&claude, name, "ONE\ntwo\nmine\n", cx)
            .await;
    }
    // The agent creates a file that the person made since the gate.
    harness.capture(&claude, "new.txt", cx).await;
    harness.person_saves("new.txt", "mine\n", cx);
    harness
        .agent_writes(&claude, "new.txt", "mine\nagent\n", cx)
        .await;
    harness.finish(turn, cx).await;

    let plan = harness.plan(&claude, 1, cx).await;
    assert!(
        plan.restore
            .iter()
            .all(|file| file.action == RewindAction::Restore),
        "{plan:?}"
    );
    let outcome = harness.rewind(plan, cx).await.expect("rewind");
    for (name, _) in files {
        assert_eq!(harness.read(name).as_deref(), Some("one\ntwo\nmine\n"));
    }
    assert_eq!(harness.read("new.txt").as_deref(), Some("mine\n"));
    harness.undo(&outcome, cx).await.expect("undo");

    harness.restart(cx).await;
    harness.reject_all(&claude, cx).await.expect("reject");
    for (name, _) in files {
        assert_eq!(harness.read(name).as_deref(), Some("one\ntwo\nmine\n"));
    }
    assert_eq!(harness.read("new.txt").as_deref(), Some("mine\n"));
}

#[gpui::test]
async fn a_save_while_the_gate_captures_is_never_taken_for_the_agent_s(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "one\ntwo\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    let path = harness.path("a.txt");
    let captured = harness.watch_captures();
    let capture = harness.tracker.update(cx, |tracker, cx| {
        tracker.capture_baseline(&claude, &path, cx)
    });
    run_until_captured(&captured, cx);
    harness.person_saves("a.txt", "one\ntwo\nmine\n", cx);
    capture.await.expect("capture");
    harness
        .agent_writes(&claude, "a.txt", "ONE\ntwo\nmine\n", cx)
        .await;
    harness.finish(turn, cx).await;
    let plan = harness.plan(&claude, 1, cx).await;
    assert_eq!(plan.restore[0].target.as_deref(), Some("one\ntwo\nmine\n"));
    harness.reject_all(&claude, cx).await.expect("reject");
    assert_eq!(harness.read("a.txt").as_deref(), Some("one\ntwo\nmine\n"));
}

/// A command line agent reports a write after it happened, so a person can save in between.
#[gpui::test]
async fn a_save_over_a_write_not_yet_reported_is_kept(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let files = [("before.txt", "one\ntwo\n"), ("after.txt", "one\ntwo\n")];
    let (directory, root) = repository(&files);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    for (name, _) in files {
        harness.capture(&claude, name, cx).await;
        fs::write(harness.path(name), "ONE\ntwo\n").expect("agent write");
    }
    // One save is noted before the report arrives, the other while it is being recorded.
    harness.person_saves("before.txt", "ONE\ntwo\nmine\n", cx);
    harness.backend.flushed().await;
    for (name, _) in files {
        let path = harness.path(name);
        harness.tracker.update(cx, |tracker, cx| {
            tracker.record_agent_write(&claude, &path, None, cx)
        });
        if name == "after.txt" {
            harness.person_saves(name, "ONE\ntwo\nmine\n", cx);
        }
    }
    harness.finish(turn, cx).await;

    let plan = harness.plan(&claude, 1, cx).await;
    assert!(plan.restore.is_empty(), "{plan:?}");
    assert_eq!(plan.kept.len(), 2, "{plan:?}");
    // What the agent changed still shows, but not as something Reject may throw away.
    let hunks = harness.hunks(HunkFilter::Project, cx);
    assert!(hunks.len() >= 2);
    assert!(
        hunks
            .iter()
            .all(|hunk| matches!(hunk.status, HunkStatus::Conflicted { .. })),
        "{hunks:?}"
    );
}

#[gpui::test]
async fn a_command_after_the_person_s_save_does_not_hide_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\n"), ("b.txt", "b\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    harness.gated_write(&claude, "a.txt", "A\n", cx).await;
    harness.gated_write(&claude, "b.txt", "B\n", cx).await;
    harness.person_saves("a.txt", "A\nmine\n", cx);
    harness.backend.flushed().await;
    fs::write(harness.path("a.txt"), "A;\nmine;\n").expect("formatter");
    harness.finish(turn, cx).await;

    let plan = harness.plan(&claude, 1, cx).await;
    assert_eq!(
        restored(&plan),
        [("b.txt".to_owned(), RewindAction::Restore)]
    );
    assert_eq!(plan.kept.len(), 1);
    assert_eq!(name_of(&plan.kept[0].abs_path), "a.txt");
    assert_eq!(plan.kept[0].reason, KeptReason::EditedBetween);
}

#[gpui::test]
async fn a_save_while_the_turn_starts_is_part_of_its_start(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let files = [
        ("gated.txt", "one\n"),
        ("ungated.txt", "one\n"),
        ("command.txt", "one\n"),
    ];
    let (directory, root) = repository(&files);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let worktrees: Vec<Arc<Path>> = vec![harness.root.clone().into()];
    let captured = harness.watch_captures();
    let begin = harness.tracker.update(cx, |tracker, cx| {
        tracker.begin_turn(claude.clone(), &worktrees, cx)
    });
    run_until_captured(&captured, cx);
    for (name, _) in files {
        harness.person_saves(name, "one\nmine\n", cx);
    }
    let turn = begin.await.expect("begin turn");
    harness
        .gated_write(&claude, "gated.txt", "ONE\nmine\n", cx)
        .await;
    harness
        .agent_writes(&claude, "ungated.txt", "ONE\nmine\n", cx)
        .await;
    fs::write(harness.path("command.txt"), "ONE\nmine\n").expect("command");
    harness.finish(turn, cx).await;

    let plan = harness.plan(&claude, 1, cx).await;
    assert_eq!(plan.restore.len(), 3, "{plan:?}");
    for file in &plan.restore {
        assert_eq!(file.target.as_deref(), Some("one\nmine\n"), "{file:?}");
    }
}

#[gpui::test]
async fn another_session_s_later_change_is_left_alone(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("shared.txt", "s\n"), ("own.txt", "o\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let codex = session("codex");
    let first = harness.begin_turn(&claude, cx).await;
    let second = harness.begin_turn(&codex, cx).await;
    harness.gated_write(&claude, "shared.txt", "S\n", cx).await;
    harness.gated_write(&claude, "own.txt", "O\n", cx).await;
    harness
        .gated_write(&codex, "shared.txt", "S\ncodex\n", cx)
        .await;
    harness.finish(first, cx).await;
    harness.finish(second, cx).await;

    let plan = harness.plan(&claude, 1, cx).await;
    assert_eq!(
        restored(&plan),
        [("own.txt".to_owned(), RewindAction::Restore)]
    );
    assert_eq!(
        plan.changed_by_others,
        [(harness.path("shared.txt"), codex.clone())]
    );

    // The later session rewinds to exactly what the earlier one left, which then rewinds too.
    let plan = harness.plan(&codex, 1, cx).await;
    assert_eq!(plan.restore.len(), 1);
    harness.rewind(plan, cx).await.expect("rewind codex");
    assert_eq!(harness.read("shared.txt").as_deref(), Some("S\n"));
    let plan = harness.plan(&claude, 1, cx).await;
    harness.rewind(plan, cx).await.expect("rewind claude");
    assert_eq!(harness.read("shared.txt").as_deref(), Some("s\n"));
    assert_eq!(harness.read("own.txt").as_deref(), Some("o\n"));
    assert!(
        harness
            .hunks(HunkFilter::Session(claude.clone()), cx)
            .is_empty()
    );
}

#[gpui::test]
async fn a_rewind_checks_the_plan_again_and_writes_all_or_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\n"), ("b.txt", "b\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    harness.gated_write(&claude, "a.txt", "A\n", cx).await;
    harness.gated_write(&claude, "b.txt", "B\n", cx).await;
    let while_running = harness
        .tracker
        .update(cx, |tracker, cx| tracker.rewind_plan(&claude, 1, cx))
        .await;
    assert!(while_running.is_err());
    harness.finish(turn, cx).await;

    let plan = harness.plan(&claude, 1, cx).await;
    fs::write(harness.path("b.txt"), "B\nmine\n").expect("person edit");
    let error = harness
        .rewind(plan, cx)
        .await
        .expect_err("the plan is stale");
    let failed = error.downcast_ref::<RewindFailed>().expect("typed error");
    assert_eq!(failed.files.len(), 1);
    assert_eq!(failed.files[0].0, harness.path("b.txt"));
    assert_eq!(harness.read("a.txt").as_deref(), Some("A\n"));

    // An edit that lands after the check, while the second file is being swapped.
    fs::write(harness.path("b.txt"), "B\n").expect("person takes it back");
    let plan = harness.plan(&claude, 1, cx).await;
    let target = harness.path("b.txt");
    harness
        .backend
        .write_hooks
        .replace(Arc::new(crate::disk_backend::WriteHooks {
            before_swap: Some(Box::new(move |path: &Path| {
                if path == target {
                    fs::write(path, "B\nlate\n").expect("late edit");
                }
            })),
            ..Default::default()
        }));
    let error = harness.rewind(plan, cx).await.expect_err("late edit");
    let failed = error.downcast_ref::<RewindFailed>().expect("typed error");
    assert_eq!(failed.files[0].0, harness.path("b.txt"));
    assert_eq!(harness.read("a.txt").as_deref(), Some("A\n"), "put back");
    assert_eq!(harness.read("b.txt").as_deref(), Some("B\nlate\n"));
}

#[gpui::test]
async fn review_decisions_do_not_block_a_rewind(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "1\nx\n2\n"), ("b.txt", "b\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    harness
        .gated_write(&claude, "a.txt", "ONE\nx\nTWO\n", cx)
        .await;
    harness.gated_write(&claude, "b.txt", "B\n", cx).await;
    harness.finish(turn, cx).await;
    let on = |name: &str, cx: &mut TestAppContext| -> Vec<_> {
        harness
            .hunks(HunkFilter::Turn(turn), cx)
            .iter()
            .filter(|hunk| hunk.path.path.as_unix_str() == name)
            .map(|hunk| hunk.id)
            .collect()
    };
    let (a, b) = (on("a.txt", cx), on("b.txt", cx));
    let epoch = harness.tracker.update(cx, |tracker, cx| {
        tracker.open_review_epoch(claude.clone(), cx)
    });
    harness
        .tracker
        .update(cx, |tracker, cx| tracker.reject(epoch, &a[..1], cx))
        .await
        .expect("reject");
    harness
        .tracker
        .update(cx, |tracker, cx| tracker.accept(epoch, &b, cx))
        .expect("accept");
    assert_eq!(harness.read("a.txt").as_deref(), Some("1\nx\nTWO\n"));

    let plan = harness.plan(&claude, 1, cx).await;
    assert_eq!(plan.restore.len(), 2);
    harness.rewind(plan, cx).await.expect("rewind");
    assert_eq!(harness.read("a.txt").as_deref(), Some("1\nx\n2\n"));
    assert_eq!(harness.read("b.txt").as_deref(), Some("b\n"));
    assert!(harness.hunks(HunkFilter::Project, cx).is_empty());
}

#[gpui::test]
async fn a_crash_between_capture_and_write_keeps_the_file(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\n"), ("b.txt", "b\n"), ("c.txt", "c\n")]);
    let mut harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    harness.gated_write(&claude, "a.txt", "A\n", cx).await;
    for name in ["b.txt", "c.txt"] {
        let path = harness.path(name);
        harness
            .tracker
            .update(cx, |tracker, cx| {
                tracker.capture_baseline(&claude, &path, cx)
            })
            .await
            .expect("capture");
    }
    // The agent's write lands, but Moon stops before it hears of it.
    fs::write(harness.path("b.txt"), "B\n").expect("agent write");
    harness.restart(cx).await;

    let turns = harness
        .tracker
        .read_with(cx, |tracker, cx| tracker.turns(&claude, cx))
        .await
        .expect("turns");
    assert_eq!(turns[0].outcome, Some(TurnOutcome::Error));
    let plan = harness.plan(&claude, 1, cx).await;
    assert_eq!(plan.incomplete_turns, [1]);
    assert_eq!(
        restored(&plan),
        [("a.txt".to_owned(), RewindAction::Restore)]
    );
    assert_eq!(plan.kept.len(), 1, "c.txt was never written");
    assert_eq!(name_of(&plan.kept[0].abs_path), "b.txt");
    assert_eq!(plan.kept[0].reason, KeptReason::Unrecorded);
    harness.rewind(plan, cx).await.expect("rewind");
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\n"));
    assert_eq!(harness.read("b.txt").as_deref(), Some("B\n"));
}

#[gpui::test]
async fn child_rewind(cx: &mut TestAppContext) {
    if std::env::var("MOON_G22_CRASH_POINT").ok().as_deref() != Some("rewind") {
        return;
    }
    cx.executor().allow_parking();
    let harness = crate::disk_backend_tests::child_harness(cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    harness.gated_write(&claude, "a.txt", "agent\n", cx).await;
    fs::write(harness.path("made.txt"), "").expect("command");
    harness.finish(turn, cx).await;
    let plan = harness.plan(&claude, 1, cx).await;
    harness.rewind(plan, cx).await.expect("rewind");
}

#[gpui::test]
async fn a_kill_during_a_rewind_finishes_it_on_the_next_open(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let directory = tempfile::tempdir().expect("temporary directory");
    kill_child("checkpoints_tests", "rewind", directory.path());
    let harness = crate::disk_backend_tests::reopen_killed(directory.path(), cx);
    assert_eq!(harness.read("a.txt").as_deref(), Some("before\n"));
    assert_eq!(harness.read("made.txt"), None);
    assert!(harness.hunks(HunkFilter::Project, cx).is_empty());
    let plan = harness.plan(&session("claude"), 1, cx).await;
    assert!(plan.restore.is_empty() && plan.kept.is_empty(), "{plan:?}");
}

/// A small deterministic generator, so a failing seed can be run again.
struct Random(u64);

impl Random {
    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit
    }
}

fn contents(root: &Path) -> Vec<(String, String)> {
    let mut files: Vec<_> = fs::read_dir(root)
        .expect("list files")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.is_file())
        .map(|path| (name_of(&path), fs::read_to_string(&path).expect("text")))
        .collect();
    files.sort();
    files
}

#[gpui::test]
async fn rewinding_restores_every_captured_file_exactly(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    const NAMES: [&str; 5] = ["a.txt", "b.txt", "c.txt", "d.txt", "e.txt"];
    for seed in 1..=16_u64 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let start = [("a.txt", "1\n2\n3\n"), ("b.txt", "x"), ("c.txt", "")];
        let (directory, root) = if seed % 2 == 0 {
            repository(&start)
        } else {
            plain_directory(&start)
        };
        let mut harness = Harness::new(directory, root, cx);
        let claude = session("claude");
        let mut before_turn = Vec::new();
        for _ in 0..4 {
            before_turn.push(contents(&harness.root));
            let turn = harness.begin_turn(&claude, cx).await;
            for step in 0..random.below(6) {
                let name = NAMES[random.below(5) as usize];
                let text: String = (0..random.below(4))
                    .map(|line| format!("{line} {step} {}\n", random.below(3)))
                    .collect();
                match random.below(4) {
                    0 => harness.gated_write(&claude, name, &text, cx).await,
                    1 => harness.agent_writes(&claude, name, &text, cx).await,
                    2 => fs::write(harness.path(name), &text).expect("command write"),
                    _ => {
                        fs::remove_file(harness.path(name)).ok();
                    }
                }
            }
            harness.finish(turn, cx).await;
        }
        if random.below(2) == 0 {
            harness.restart(cx).await;
        }
        for (index, expected) in before_turn.iter().enumerate().rev() {
            let plan = harness.plan(&claude, index as u32 + 1, cx).await;
            assert!(
                plan.kept.is_empty()
                    && plan.not_captured.is_empty()
                    && plan.changed_by_others.is_empty()
                    && plan.incomplete_turns.is_empty(),
                "seed {seed}: {plan:?}"
            );
            if plan.restore.is_empty() {
                assert_eq!(&contents(&harness.root), expected, "seed {seed}");
                continue;
            }
            let outcome = harness.rewind(plan.clone(), cx).await.expect("rewind");
            assert_eq!(&contents(&harness.root), expected, "seed {seed}");
            if index == 0 {
                // Turn 1 is the session's first, so nothing of a rewound file is left to review.
                let left = harness.hunks(HunkFilter::Project, cx);
                for file in &plan.restore {
                    assert!(
                        left.iter().all(|hunk| {
                            hunk.path.path.as_unix_str() != name_of(&file.abs_path)
                        }),
                        "seed {seed}: {}",
                        file.abs_path.display()
                    );
                }
            }
            if index % 2 == 0 {
                harness.undo(&outcome, cx).await.expect("undo");
                let again = harness.plan(&claude, index as u32 + 1, cx).await;
                assert_eq!(again.restore, plan.restore, "seed {seed}");
                harness.rewind(again, cx).await.expect("rewind again");
                assert_eq!(&contents(&harness.root), expected, "seed {seed}");
            }
        }
    }
}

fn stored_session(id: &str) -> StoredSession {
    StoredSession {
        id: id.into(),
        provider: "test".into(),
        label: id.into(),
        started_at: 1,
        ended_at: None,
        end_status: None,
    }
}

fn old_ledger(root: &Path) -> Ledger {
    Ledger::open_with_migrations(root.to_path_buf(), &MIGRATIONS[..REVIEW_MIGRATIONS])
        .expect("open with the old schema")
}

/// A database as the previous version left it: two sessions on one file, a file with a captured
/// baseline and no write, and a decision that was being applied. Returns the reviewed files.
fn fill_old_ledger(root: &Path, project: &Path) -> PathBuf {
    let ledger = old_ledger(root);
    for id in ["test/one", "test/two"] {
        ledger.record_session(&stored_session(id)).expect("session");
        let turn = ledger.begin_turn(id, 5).expect("turn");
        ledger.end_turn(turn, "done", 6).expect("end turn");
        ledger.begin_turn(id, 7).expect("unfinished turn");
    }
    let shared = project.join("shared.txt");
    let mut layers = FileLayers::new("1\n2\n3\n4\n5\n");
    for (id, text) in [
        ("test/one", "ONE\n2\n3\n4\n5\n"),
        ("test/two", "ONE\n2\n3\n4\nFIVE\n"),
    ] {
        let layer = ledger
            .add_layer(
                id,
                &shared,
                Some(layers.current().as_bytes()),
                BaselineSource::PreWrite,
                false,
            )
            .expect("layer");
        layers.agent_write(layer, text);
    }
    layers.human_edit("ONE mine\n2\n3\n4\nFIVE\n");
    ledger.save_file(&shared, &layers).expect("save");
    fs::write(&shared, layers.current()).expect("file");
    ledger
        .add_layer(
            "test/one",
            &project.join("captured.txt"),
            Some(b"captured\n"),
            BaselineSource::PreWrite,
            false,
        )
        .expect("captured layer");

    let deciding = project.join("deciding.txt");
    let layer = ledger
        .add_layer(
            "test/one",
            &deciding,
            Some(b"before\n"),
            BaselineSource::PreWrite,
            false,
        )
        .expect("layer");
    let mut layers = FileLayers::new("before\n");
    layers.agent_write(layer, "agent\n");
    ledger.save_file(&deciding, &layers).expect("save");
    let decision = layers.clone().reject(layer, &[0]).expect("reject");
    ledger
        .begin_applying(1, "reject", &[(deciding.clone(), decision)], None)
        .expect("pending decision");
    fs::write(&deciding, "before\n").expect("already swapped");
    deciding
}

#[cfg(unix)]
#[test]
fn upgrading_an_old_ledger_keeps_every_review() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let project = directory.path().join("project");
    fs::create_dir_all(&project).expect("project");
    let (old_root, new_root) = (directory.path().join("old"), directory.path().join("new"));
    fill_old_ledger(&old_root, &project);
    let deciding = fill_old_ledger(&new_root, &project);

    let old = old_ledger(&old_root).load().expect("load the old schema");
    let ledger = Ledger::open(&new_root).expect("upgrade");
    assert_eq!(ledger.checkpoints_unavailable(), None);
    let new = ledger.load().expect("load after the upgrade");
    assert_eq!(new.files, old.files);
    assert_eq!(new.files.len(), 3);
    for (new, old) in new.files.iter().zip(&old.files) {
        for info in &old.layer_info {
            assert_eq!(new.layers.hunks(info.id), old.layers.hunks(info.id));
        }
    }
    let decided = new
        .files
        .iter()
        .find(|file| file.abs_path == deciding)
        .expect("decided file");
    assert_eq!(decided.layers.current(), "before\n");
    assert_eq!(new.sessions.len(), old.sessions.len());

    let turns = ledger.turns("test/one").expect("turns");
    assert_eq!(
        turns
            .iter()
            .map(|turn| (turn.turn_no, turn.outcome))
            .collect::<Vec<_>>(),
        [(1, None), (2, Some(TurnOutcome::Error))]
    );
    assert_eq!(
        ledger.begin_turn("test/one", 9).expect("turn"),
        ledger.turns("test/one").expect("turns")[2].turn_id.0
    );

    // The copy holds the old database, including what was only in the write-ahead log.
    let backup = new_root.join("backups/ledger-v3.db");
    let copy = directory.path().join("copy");
    fs::create_dir_all(&copy).expect("copy directory");
    fs::copy(&backup, copy.join("ledger.db")).expect("copy the backup");
    for shared in ["blobs", "intents"] {
        std::os::unix::fs::symlink(new_root.join(shared), copy.join(shared)).expect("link");
    }
    let from_backup = old_ledger(&copy).load().expect("load the backup");
    assert_eq!(from_backup.files, old.files);

    let written = fs::metadata(&backup)
        .and_then(|metadata| metadata.modified())
        .expect("backup time");
    drop(ledger);
    Ledger::open(&new_root).expect("open again");
    assert_eq!(
        fs::metadata(&backup)
            .and_then(|metadata| metadata.modified())
            .expect("backup time"),
        written,
        "one backup per version"
    );
    assert_eq!(
        fs::read_dir(new_root.join("backups"))
            .expect("backups")
            .count(),
        1
    );
}

#[gpui::test]
async fn a_failed_upgrade_turns_checkpoints_off_and_nothing_else(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\n")]);
    let ledger_root = directory.path().join("ledger");
    {
        let ledger = old_ledger(&ledger_root);
        ledger
            .connection
            .lock()
            .exec("CREATE TABLE tool_events (id INTEGER)")
            .expect("prepare")()
        .expect("a table in the way");
    }
    let harness = Harness::new(directory, root, cx);
    let reason = harness
        .tracker
        .read_with(cx, |tracker, cx| tracker.checkpoints_unavailable(cx));
    assert!(reason.is_some_and(|reason| reason.contains("tool_events")));

    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    harness.gated_write(&claude, "a.txt", "A\n", cx).await;
    harness.finish(turn, cx).await;
    assert!(
        harness
            .tracker
            .update(cx, |tracker, cx| tracker.rewind_plan(&claude, 1, cx))
            .await
            .is_err()
    );
    harness.reject_all(&claude, cx).await.expect("reject");
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\n"));
}

fn run(piece: &str, outcome: PieceOutcome, added_tokens: u64) -> PieceRun {
    PieceRun {
        piece: piece.into(),
        outcome,
        duration_ms: 3,
        added_tokens,
    }
}

fn record(model: &str, ended_at: i64) -> TurnRecord {
    let tool = |pieces| ToolEvent {
        step: 1,
        tool: "search".into(),
        raw_bytes: 120,
        duration_ms: 9,
        sandboxed: Some(true),
        is_error: false,
        pieces,
    };
    TurnRecord {
        started_at: ended_at - 1000,
        ended_at,
        model: Some(model.into()),
        pieces: vec!["symbols".into()],
        steps: 2,
        outcome: TurnOutcome::Budget,
        usage: TokenUsage {
            input: 10,
            cached_input: 4,
            output: 2,
            source: UsageSource::Estimated,
        },
        check_passed: Some(true),
        tools: vec![
            tool(vec![
                run("symbols", PieceOutcome::Applied, 40),
                run("failures", PieceOutcome::TimedOut, 0),
            ]),
            tool(vec![run("symbols", PieceOutcome::NothingToAdd, 0)]),
        ],
    }
}

#[gpui::test]
async fn turn_records_are_saved_and_summed(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "1\n2\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    harness
        .gated_write(&claude, "a.txt", "1\ntwo\nthree\n", cx)
        .await;
    let saved = record("deepseek", 5_000);
    harness
        .tracker
        .update(cx, |tracker, cx| {
            tracker.record_turn(turn, saved.clone(), cx)
        })
        .await
        .expect("record");
    harness.finish(turn, cx).await;

    let (records, turns, stats, other_model) = harness.tracker.read_with(cx, |tracker, cx| {
        (
            tracker.turn_records(&claude, cx),
            tracker.turns(&claude, cx),
            tracker.piece_stats(Some("deepseek".into()), cx),
            tracker.piece_stats(Some("other".into()), cx),
        )
    });
    let records = records.await.expect("records");
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].record, saved);
    let turns = turns.await.expect("turns");
    assert_eq!(turns[0].outcome, Some(TurnOutcome::Budget), "not replaced");
    assert_eq!(turns[0].started_at, 4_000);
    assert_eq!(
        (turns[0].files, turns[0].additions, turns[0].deletions),
        (1, 2, 1)
    );
    assert_eq!(turns[0].check_passed, Some(true));
    let stats = stats.await.expect("stats");
    assert_eq!(stats.len(), 2);
    let symbols = stats
        .iter()
        .find(|stats| &*stats.piece.0 == "symbols")
        .expect("symbols");
    assert_eq!(
        (
            symbols.runs,
            symbols.applied,
            symbols.added_tokens,
            symbols.turns
        ),
        (2, 1, 40, 1)
    );
    assert!(stats.iter().any(|stats| stats.timed_out == 1));
    assert!(other_model.await.expect("stats").is_empty());
}

#[test]
fn old_measurements_and_checkpoints_expire_and_live_blobs_stay() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Arc::new(Ledger::open(directory.path()).expect("open"));
    let path = Path::new("/project/a.txt");
    let text = |text: &str| crate::checkpoints::FileState::from_text(Some(text.to_owned()));
    let now = 200 * DAY;
    let mut turns = Vec::new();
    for (id, ended) in [("old", now - 100 * DAY), ("recent", now - 10 * DAY)] {
        ledger.record_session(&stored_session(id)).expect("session");
        let turn = ledger.begin_turn(id, ended).expect("turn");
        let before = format!("{id} before\n");
        ledger
            .checkpoint_before(turn, id, path, &text(&before), false)
            .expect("before");
        ledger
            .checkpoint_after(turn, path, &text("after\n"), false)
            .expect("after");
        ledger
            .record_turn(turn, &record("m", ended * 1000))
            .expect("record");
        ledger.end_turn(turn, "done", ended).expect("end turn");
        ledger.end_session(id, "done", ended).expect("end");
        turns.push(turn);
    }
    let pinned = ledger.store_pinned_blob(b"shadow\n").expect("pinned");
    let collect = |budget| {
        ledger
            .collect_garbage(now, 7 * DAY, budget, &|_| Ok(()))
            .expect("collect")
    };
    collect(u64::MAX);

    let blob = |content: &str| {
        ledger
            .blob(&crate::ledger::BlobKey(content_hash(content.as_bytes())))
            .is_ok()
    };
    assert!(!blob("old before\n"));
    assert!(blob("recent before\n"));
    assert!(blob("shadow\n"));
    drop(pinned);
    collect(u64::MAX);
    assert!(!blob("shadow\n"));

    let old = ledger.turn_records("old").expect("records");
    assert_eq!(old.len(), 1, "the turn itself stays");
    assert!(old[0].record.tools.is_empty());
    assert_eq!(
        ledger.turn_records("recent").expect("records")[0]
            .record
            .tools
            .len(),
        2
    );
    let input = |id: &str| ledger.rewind_input(session(id), id, 1, &|stored| session(&stored.id));
    assert!(input("old").is_err(), "expired, not silently empty");
    assert!(input("recent").is_ok());

    // The size cap still wins over the retention period.
    collect(0);
    assert!(!blob("recent before\n"));
    assert!(input("recent").is_err());
}

#[test]
fn a_turn_stops_capturing_at_its_limit() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Ledger::open(directory.path()).expect("open");
    ledger
        .record_session(&stored_session("one"))
        .expect("session");
    let turn = ledger.begin_turn("one", 1).expect("turn");
    let full = crate::checkpoints::FileState::from_text(Some("x".repeat(2 * 1024 * 1024)));
    for index in 0..101 {
        ledger
            .checkpoint_before(
                turn,
                "one",
                Path::new(&format!("/p/{index:03}")),
                &full,
                false,
            )
            .expect("before");
    }
    let checkpoints = ledger.checkpoints_of(turn).expect("checkpoints");
    let over: Vec<_> = checkpoints
        .iter()
        .filter(|(_, checkpoint)| checkpoint.not_captured.is_some())
        .collect();
    assert_eq!(over.len(), 1);
    assert_eq!(over[0].0, Path::new("/p/100"));
    assert_eq!(over[0].1.not_captured, Some(NotCapturedReason::TurnLimit));
}

fn note(project: &Path, file: &Path, body: &str) -> NewNote {
    NewNote {
        project_root: project.to_path_buf(),
        symbol_path: "retry::send".into(),
        abs_path: file.to_path_buf(),
        kind: NoteKind::RejectReason,
        body: body.into(),
        session: Some(session("claude")),
        turn: Some(TurnId(1)),
    }
}

#[test]
fn stale_and_forgotten_notes_never_reach_a_model() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Ledger::open(directory.path().join("ledger")).expect("open");
    let project = directory.path();
    let file = project.join("retry.rs");
    fs::write(&file, "one\n").expect("file");

    let body = format!(
        "Keep\u{1b}[31m the\nold\u{202e} policy\u{0} {}",
        "é".repeat(900)
    );
    let id = ledger
        .add_note(&note(project, &file, &body), 7)
        .expect("add");
    assert!(
        ledger
            .add_note(&note(project, &file, " \u{200b}\n"), 7)
            .is_err()
    );
    let notes = ledger
        .notes_for_symbol(project, &file, "retry::send", "one\n")
        .expect("notes");
    assert_eq!(notes.len(), 1);
    assert!(!notes[0].stale);
    assert_eq!(notes[0].kind, NoteKind::RejectReason);
    assert_eq!(notes[0].body.chars().count(), crate::NOTE_LENGTH_LIMIT);
    assert!(notes[0].body.starts_with("Keep[31m the old policy é"));
    let for_model = |text: &str| {
        ledger
            .notes_for_model(project, &file, "retry::send", text)
            .expect("notes")
            .len()
    };
    assert_eq!(for_model("one\n"), 1);

    fs::write(&file, "two\n").expect("change");
    assert!(
        ledger
            .notes_for_symbol(project, &file, "retry::send", "two\n")
            .expect("notes")[0]
            .stale
    );
    assert_eq!(for_model("two\n"), 0);
    assert!(ledger.notes_for_project(project).expect("notes")[0].stale);
    assert!(
        ledger
            .notes_for_project(Path::new("/elsewhere"))
            .expect("notes")
            .is_empty()
    );

    ledger.forget_note(id, 9).expect("forget");
    assert_eq!(for_model("one\n"), 0);
    assert!(ledger.notes_for_project(project).expect("notes").is_empty());
}

#[test]
fn a_note_outlives_small_edits_and_knows_its_turn_and_file() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Ledger::open(directory.path().join("ledger")).expect("open");
    let project = directory.path();
    let file = project.join("retry.rs");
    let lines = |range: std::ops::Range<u32>| {
        range
            .map(|line| format!("line {line}\n"))
            .collect::<String>()
    };
    fs::write(&file, lines(0..10)).expect("file");
    ledger
        .add_note(&note(project, &file, "keep it"), 7)
        .expect("add");

    let stale = |text: &str| {
        let notes = ledger
            .notes_for_symbol(project, &file, "retry::send", text)
            .expect("notes");
        assert_eq!(notes.len(), 1);
        notes[0].stale
    };
    assert!(!stale(&lines(0..10)));
    assert!(!stale(&format!("\n  {}added\n", lines(0..10))));
    assert!(!stale(&lines(5..15)), "exactly half is still there");
    assert!(stale(&lines(6..16)));
    assert!(stale(&lines(0..40)), "the noted lines are a small part now");
    assert!(stale(""));

    let elsewhere = ledger
        .notes_for_symbol(project, &project.join("other.rs"), "retry::send", "")
        .expect("notes");
    assert!(elsewhere.is_empty(), "a namesake in another file");

    // Notes from before Moon kept the lines.
    ledger
        .connection
        .lock()
        .exec("UPDATE overlay_notes SET file_lines = NULL, turn_no = 3")
        .expect("prepare")()
    .expect("update");
    assert!(!stale(&lines(0..10)));
    assert!(stale(&format!("{}added\n", lines(0..10))));
    assert_eq!(
        ledger.notes_for_project(project).expect("notes")[0].turn_no,
        Some(3)
    );
}

#[gpui::test]
async fn the_in_memory_backend_rewinds_and_keeps_notes(cx: &mut TestAppContext) {
    let backend = Rc::new(InMemoryBackend::default());
    let tracker = cx.new(|_| AgentChangeTracker::new(backend.clone()));
    let claude = session("claude");
    let (a, b, made) = (
        Path::new("/p/a.txt"),
        Path::new("/p/b.txt"),
        Path::new("/p/made.txt"),
    );
    backend.set_file(a, Some("a\n"));
    backend.set_file(b, Some("b\n"));
    for text in ["A\n", "AA\n"] {
        let turn = tracker
            .update(cx, |tracker, cx| {
                tracker.begin_turn(claude.clone(), &[], cx)
            })
            .await
            .expect("turn");
        backend.set_file(a, Some(text));
        tracker.update(cx, |tracker, cx| {
            tracker.record_agent_write(&claude, a, None, cx)
        });
        backend.set_file(b, Some(text));
        backend.set_file(made, Some(text));
        tracker.update(cx, |tracker, cx| {
            tracker.end_turn(turn, TurnEnd::Done, cx);
        });
    }
    backend.set_file(b, Some("AA\nmine\n"));

    let plan = tracker
        .update(cx, |tracker, cx| tracker.rewind_plan(&claude, 1, cx))
        .await
        .expect("plan");
    assert_eq!(
        restored(&plan),
        [
            ("a.txt".to_owned(), RewindAction::Restore),
            ("made.txt".to_owned(), RewindAction::Delete),
        ]
    );
    assert_eq!(plan.kept.len(), 1);
    let outcome = tracker
        .update(cx, |tracker, cx| tracker.rewind(plan, cx))
        .await
        .expect("rewind");
    assert_eq!(backend.file(a).as_deref(), Some("a\n"));
    assert_eq!(backend.file(made), None);
    tracker
        .update(cx, |tracker, cx| tracker.undo(outcome.decision, cx))
        .await
        .expect("undo");
    assert_eq!(backend.file(made).as_deref(), Some("AA\n"));
    let turns = tracker
        .read_with(cx, |tracker, cx| tracker.turns(&claude, cx))
        .await
        .expect("turns");
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[1].files, 3);

    let id = tracker
        .read_with(cx, |tracker, cx| {
            tracker.add_note(note(Path::new("/p"), a, "why"), cx)
        })
        .await
        .expect("note");
    let notes = tracker
        .read_with(cx, |tracker, cx| {
            tracker.notes_for_symbol(Path::new("/p"), a, "retry::send", "other", cx)
        })
        .await
        .expect("notes");
    assert!(notes[0].stale && notes[0].id == id);
}

#[gpui::test]
async fn a_turn_remembers_its_message_and_announces_its_changes(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("main.rs", "\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let announced = Rc::new(std::cell::Cell::new(0));
    let _subscription = cx.update(|cx| {
        let announced = announced.clone();
        let claude = claude.clone();
        cx.subscribe(&harness.tracker, move |_, event, _| {
            if matches!(event, crate::ChangeEvent::TurnsChanged { session } if *session == claude) {
                announced.set(announced.get() + 1);
            }
        })
    });
    let turn = harness.begin_turn(&claude, cx).await;
    let prompt = crate::TurnPrompt {
        title: "Handle errors in the stream".into(),
        transcript_entry: 4,
        sent_at: 1_700_000_000,
    };
    harness
        .tracker
        .update(cx, |tracker, cx| {
            tracker.describe_turn(turn, prompt.clone(), cx)
        })
        .await
        .expect("describe the turn");
    assert_eq!(announced.get(), 1);
    harness
        .gated_write(&claude, "main.rs", "fn main() {}\n", cx)
        .await;
    harness.finish(turn, cx).await;
    cx.run_until_parked();
    assert_eq!(
        announced.get(),
        2,
        "the turn's files are known once it settled"
    );

    let turns = harness
        .tracker
        .read_with(cx, |tracker, cx| tracker.turns(&claude, cx))
        .await
        .expect("turns");
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].prompt, Some(prompt));
    assert!(turns[0].checkpointed);
}
