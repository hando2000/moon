use std::{cell::RefCell, path::Path};

use agent_changes::{
    BaselineSource, CheckRun, NoteId, RejectReason, SESSION_CONVERSATIONS, SessionConversations,
    SessionConversationsBackend, TurnAccount, TurnEnd, TurnPrompt, TurnSummary,
    in_memory::InMemoryBackend,
};
use anyhow::{Result, anyhow};
use gpui::{TestAppContext, VisualTestContext};
use moon_kernel::{ForegroundServiceKey, Plugin, PluginContext, PluginId, PluginManifest};

use super::*;
use crate::{
    review_scene::ReviewTurns,
    rewind_dialog::{RewindDialog, RewindMode},
};

const CLIENT: &str = "/project/client.rs";
const RETRY: &str = "/project/retry.rs";
const TESTS: &str = "/project/tests.rs";

/// Stands in for the agent chats.
#[derive(Default)]
struct FakeConversations {
    unavailable: RefCell<Option<SharedString>>,
    fail_rewind: std::cell::Cell<bool>,
    rewound_to: RefCell<Vec<u32>>,
    undone: std::cell::Cell<usize>,
    told: RefCell<Vec<RejectReason>>,
    withdrawn: RefCell<Vec<NoteId>>,
}

impl SessionConversationsBackend for FakeConversations {
    fn find_session(
        &self,
        _: Option<&str>,
        _: &[std::path::PathBuf],
        _: &App,
    ) -> Option<SessionKey> {
        Some(session())
    }

    fn turn_account(
        &self,
        _: &SessionKey,
        turn: &TurnSummary,
        _: &[TurnSummary],
        _: &mut App,
    ) -> Task<Option<TurnAccount>> {
        let check = |passed: bool, code: Option<&str>| CheckRun {
            command: "cargo check".into(),
            passed,
            error_code: code.map(|code| code.to_owned().into()),
        };
        Task::ready(Some(TurnAccount {
            why: Some(format!("reason {}", turn.turn_no).into()),
            checks: if turn.turn_no == 2 {
                vec![check(false, Some("E0382")), check(true, None)]
            } else {
                Vec::new()
            },
        }))
    }

    fn rewind_unavailable(
        &self,
        _: &SessionKey,
        _: &TurnSummary,
        _: &mut App,
    ) -> Task<Option<SharedString>> {
        Task::ready(self.unavailable.borrow().clone())
    }

    fn rewind(&self, _: &SessionKey, turn: &TurnSummary, _: &mut App) -> Task<Result<()>> {
        if self.fail_rewind.get() {
            return Task::ready(Err(anyhow!("the chat is busy")));
        }
        self.rewound_to.borrow_mut().push(turn.turn_no);
        Task::ready(Ok(()))
    }

    fn undo_rewind(&self, _: &SessionKey, _: &mut App) -> Task<Result<()>> {
        self.undone.set(self.undone.get() + 1);
        Task::ready(Ok(()))
    }

    fn tell_reject_reason(
        &self,
        _: &SessionKey,
        reason: RejectReason,
        _: &mut App,
    ) -> Task<Result<()>> {
        self.told.borrow_mut().push(reason);
        Task::ready(Ok(()))
    }

    fn withdraw_reject_reason(&self, _: &SessionKey, note: NoteId, _: &mut App) {
        self.withdrawn.borrow_mut().push(note);
    }
}

/// Lets a test read what the panel told the stand-in.
struct ActiveConversations(Rc<FakeConversations>);

const ACTIVE_CONVERSATIONS: ForegroundServiceKey<ActiveConversations> =
    ForegroundServiceKey::new("test.active_conversations");

struct ConversationsPlugin;

impl Plugin for ConversationsPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest::new(
            PluginId::new_static("test.conversations"),
            "Test conversations".into(),
        )
        .provides_foreground(&SESSION_CONVERSATIONS)
        .provides_foreground(&ACTIVE_CONVERSATIONS)
    }

    fn activate(&self, context: &mut PluginContext<'_>, cx: &mut App) -> Result<()> {
        let fake = Rc::new(FakeConversations::default());
        let active = cx.new(|_| ActiveConversations(fake.clone()));
        context.provide_foreground(&ACTIVE_CONVERSATIONS, active)?;
        let service = cx.new(|_| SessionConversations(fake));
        context.provide_foreground(&SESSION_CONVERSATIONS, service)?;
        Ok(())
    }
}

fn session() -> SessionKey {
    SessionKey {
        session_id: "review".into(),
        provider: "test".into(),
        label: "Test agent".into(),
    }
}

struct Review<'a> {
    backend: Rc<InMemoryBackend>,
    chats: Rc<FakeConversations>,
    workspace: Entity<Workspace>,
    panel: Entity<ReviewPanel>,
    cx: &'a mut VisualTestContext,
}

/// Turn 1 changes `client.rs`, turn 2 changes `client.rs` and `retry.rs`, and turn 3 creates
/// `tests.rs`.
async fn review(cx: &mut TestAppContext) -> Review<'_> {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
        crate::init(cx).expect("start review");
        let keys = settings::KeymapFile::load_asset_allow_partial_failure(
            "keymaps/default-macos.json",
            cx,
        )
        .expect("keymap");
        cx.bind_keys(keys);
        let kernel = moon_kernel::init(cx);
        kernel
            .register(ConversationsPlugin)
            .expect("register conversations");
        kernel
            .activate_plugin(&PluginId::new_static("test.conversations"), cx)
            .expect("activate conversations");
    });
    let backend = crate::review_state()
        .and_then(|state| state.borrow().test_backend.clone())
        .expect("in-memory tracker");
    let chats = cx.read(|cx| {
        moon_kernel::PluginRegistry::try_global(cx)
            .and_then(|registry| registry.try_foreground(&ACTIVE_CONVERSATIONS))
            .expect("stand-in conversations")
            .read(cx)
            .0
            .clone()
    });
    let files = project::FakeFs::new(cx.executor());
    files
        .insert_tree(
            "/project",
            serde_json::json!({ "client.rs": "", "retry.rs": "", "tests.rs": "" }),
        )
        .await;
    let project = project::Project::test(files, [Path::new("/project")], cx).await;
    let worktree_id = project.read_with(cx, |project, cx| {
        project
            .visible_worktrees(cx)
            .next()
            .expect("worktree")
            .read(cx)
            .id()
    });
    let tracker = cx.read(|cx| agent_changes(cx).expect("tracker"));
    backend.set_file(CLIENT, Some("a\n"));
    backend.set_file(RETRY, Some("a\n"));
    for (number, title, writes) in [
        (1, "Explore the client", &[(CLIENT, "b\n")][..]),
        (2, "Add a retry", &[(CLIENT, "c\n"), (RETRY, "b\n")]),
        (3, "Add tests", &[(TESTS, "t\n")]),
    ] {
        let turn = tracker
            .update(cx, |tracker, cx| tracker.begin_turn(session(), &[], cx))
            .await
            .expect("turn");
        let prompt = TurnPrompt {
            title: title.into(),
            transcript_entry: number,
            sent_at: 0,
        };
        tracker
            .update(cx, |tracker, cx| tracker.describe_turn(turn, prompt, cx))
            .await
            .expect("describe");
        for (path, text) in writes {
            backend.set_file(*path, Some(text));
            tracker.update(cx, |tracker, cx| {
                tracker.record_agent_write(&session(), Path::new(path), None, cx)
            });
        }
        tracker.update(cx, |tracker, cx| tracker.end_turn(turn, TurnEnd::Done, cx));
    }
    for (id, path) in [(1, CLIENT), (2, RETRY), (3, TESTS)] {
        let name = path.trim_start_matches("/project/");
        let hunk = AgentHunk {
            id: HunkId(id),
            session: session(),
            path: ProjectPath {
                worktree_id,
                path: util::rel_path::rel_path(name).into(),
            },
            status: HunkStatus::Pending,
            baseline_range: text::Point::zero()..text::Point::zero(),
            current_range: text::Anchor::min_max_range_for_buffer(
                text::BufferId::new(id).expect("buffer id"),
            ),
            additions: 1,
            deletions: 0,
            baseline_source: BaselineSource::PreWrite,
            partial: false,
        };
        backend
            .insert_hunk(path.into(), hunk, "a\n".into(), "b\n".into(), "b\n".into())
            .expect("insert hunk");
    }

    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
    let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        open_review_tab(workspace, None, window, cx)
    });
    cx.run_until_parked();
    Review {
        backend,
        chats,
        workspace,
        panel,
        cx,
    }
}

impl Review<'_> {
    fn turns(&mut self) -> ReviewTurns {
        self.panel
            .read_with(self.cx, |panel, _| panel.turns_scene().expect("turns"))
    }

    fn shown(&mut self) -> Vec<u64> {
        self.panel.read_with(self.cx, |panel, cx| {
            let mut ids: Vec<_> = panel.hunks(cx).iter().map(|hunk| hunk.id.0).collect();
            ids.sort();
            ids
        })
    }

    fn selected_turn(&mut self) -> Option<u32> {
        self.panel.read_with(self.cx, |panel, _| {
            panel.turns.selected_turn().map(|turn| turn.turn_no)
        })
    }

    fn press(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    /// Opens the dialog of the turn that `[` was pressed to reach.
    fn open_dialog(&mut self) -> Entity<RewindDialog> {
        self.panel.update_in(self.cx, |panel, window, cx| {
            panel.open_rewind_dialog(window, cx)
        });
        self.cx.run_until_parked();
        self.dialog().expect("the dialog is open")
    }

    fn dialog(&mut self) -> Option<Entity<RewindDialog>> {
        self.workspace
            .read_with(self.cx, |workspace, cx| workspace.active_modal(cx))
    }

    fn files(&self) -> [Option<String>; 3] {
        [CLIENT, RETRY, TESTS].map(|path| self.backend.file(Path::new(path)))
    }

    fn notice(&mut self) -> Vec<String> {
        self.cx.update(|_, cx| {
            workspace_spi::with_notices(cx, |notices| {
                notices
                    .values()
                    .map(|notice| notice.title.to_string())
                    .collect()
            })
            .unwrap_or_default()
        })
    }

    fn reject(&mut self, id: u64) {
        self.panel
            .update(self.cx, |panel, cx| panel.decide(HunkId(id), false, cx));
        self.cx.run_until_parked();
        self.cx.executor().advance_clock(Duration::from_secs(1));
        self.cx.run_until_parked();
    }

    fn type_reason(&mut self, id: u64, reason: &str) {
        let panel = self.panel.clone();
        self.cx.update(|window, cx| {
            let editor = panel
                .read(cx)
                .reason_editor(HunkId(id))
                .expect("a rejected change asks why");
            let focus = editor.focus_handle(cx);
            window.focus(&focus, cx);
        });
        self.cx.run_until_parked();
        self.cx.simulate_input(reason);
        self.cx.run_until_parked();
    }
}

fn texts(files: [Option<String>; 3]) -> [Option<&'static str>; 3] {
    files.map(|file| {
        file.map(|text| match text.as_str() {
            "a\n" => "a",
            "b\n" => "b",
            "c\n" => "c",
            "t\n" => "t",
            _ => "other",
        })
    })
}

#[gpui::test]
async fn brackets_move_between_turns_and_filter_the_changes(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    let turns = review.turns();
    let titles: Vec<_> = turns.rows.iter().map(|row| row.title.to_string()).collect();
    assert_eq!(titles, ["Explore the client", "Add a retry", "Add tests"]);
    assert_eq!(turns.checkpoints_label().as_ref(), "3 checkpoints");
    assert_eq!(review.selected_turn(), None);
    assert_eq!(review.shown(), [1, 2, 3]);

    review.press("[");
    assert_eq!((review.selected_turn(), review.shown()), (Some(3), vec![3]));
    review.press("[");
    assert_eq!(
        (review.selected_turn(), review.shown()),
        (Some(2), vec![1, 2])
    );
    assert_eq!(review.turns().rewind_to, Some(2));
    review.panel.read_with(review.cx, |panel, _| {
        assert_eq!(panel.turns.why().as_deref(), Some("reason 2"));
        assert_eq!(
            panel.turns.check().as_deref(),
            Some(
                "✓ cargo check passed on the second attempt. The first failed with E0382 and the agent fixed it."
            )
        );
        assert_eq!(panel.turns.check_note().as_deref(), Some("checks passed"));
    });
    review.press("[ [");
    assert_eq!((review.selected_turn(), review.shown()), (Some(1), vec![1]));
    review.press("] ]");
    assert_eq!(review.selected_turn(), Some(3));
    review.press("]");
    assert_eq!(review.selected_turn(), None);
    assert_eq!(review.shown(), [1, 2, 3]);
}

#[gpui::test]
async fn accepting_a_turn_leaves_the_other_turns_and_the_tab(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    review.press("[");
    review.panel.update(review.cx, |panel, cx| {
        let hunks = panel.hunks(cx);
        panel.accept_all(&hunks, cx);
        assert!(!panel.auto_close_pending(), "other turns still wait");
        let pending: Vec<_> = panel
            .session_hunks(cx)
            .into_iter()
            .filter(|hunk| hunk.status == HunkStatus::Pending)
            .map(|hunk| hunk.id.0)
            .collect();
        assert_eq!(pending, [1, 2]);
    });
}

#[gpui::test]
async fn a_reject_reason_is_saved_and_told_to_the_agent(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    review.reject(1);
    review.type_reason(1, "jeck [n] names");
    assert_eq!(
        review.selected_turn(),
        None,
        "keys of the tab are text in the input"
    );
    assert!(review.chats.told.borrow().is_empty());
    review.press("enter");
    let told = review.chats.told.borrow().clone();
    assert_eq!(told.len(), 1);
    assert_eq!(told[0].reason, "jeck [n] names");
    assert_eq!(told[0].path, "client.rs");
    let notes = review
        .cx
        .update(|_, cx| {
            agent_changes(cx)
                .expect("tracker")
                .read(cx)
                .notes_for_project(Path::new("/project"), cx)
        })
        .await
        .expect("notes");
    assert_eq!(notes.len(), 1);
    assert_eq!(notes[0].body, "jeck [n] names");
    assert_eq!(notes[0].id, told[0].note);

    review.panel.update(review.cx, |panel, cx| {
        let scene = panel.rejection_scene(HunkId(1)).expect("the card stays");
        assert!(!scene.failed);
        assert_eq!(
            scene.status.as_deref(),
            Some("Saved. The agent gets it with your next message.")
        );
        panel.undo_rejection(HunkId(1), cx);
    });
    review.cx.run_until_parked();
    assert_eq!(*review.chats.withdrawn.borrow(), [told[0].note]);
    review.panel.read_with(review.cx, |panel, cx| {
        assert!(panel.rejected.is_empty());
        let hunks = panel.hunks(cx);
        assert!(hunks.iter().all(|hunk| hunk.status == HunkStatus::Pending));
    });
    let notes = review
        .cx
        .update(|_, cx| {
            agent_changes(cx)
                .expect("tracker")
                .read(cx)
                .notes_for_project(Path::new("/project"), cx)
        })
        .await
        .expect("notes");
    assert!(notes.is_empty(), "undoing takes the reason back");
}

#[gpui::test]
async fn a_reason_is_optional_and_saved_when_the_input_loses_focus(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    review.reject(1);
    review.reject(2);
    review.press("cmd-shift-backspace");
    review.panel.update(review.cx, |panel, cx| {
        let hunks = panel.hunks(cx);
        let waiting = |hunk: &&AgentHunk| hunk.status == HunkStatus::Pending;
        assert_eq!(
            hunks.iter().filter(waiting).count(),
            1,
            "the change of another file is not rejected unseen"
        );
    });
    review.type_reason(2, "too slow");
    let panel = review.panel.clone();
    review.cx.update(|window, cx| {
        let focus = panel.focus_handle(cx);
        window.focus(&focus, cx);
    });
    review.cx.run_until_parked();
    let told = review.chats.told.borrow().clone();
    assert_eq!(told.len(), 1, "a rejection without a reason says nothing");
    assert_eq!(told[0].path, "retry.rs");
    review.press("j");
    review.panel.read_with(review.cx, |panel, _| {
        assert_eq!(panel.selected_hunk, Some(HunkId(3)));
    });
    review.reject(3);
    review.cx.executor().advance_clock(AUTO_CLOSE_DELAY * 2);
    review.cx.run_until_parked();
    review
        .panel
        .read_with(review.cx, |panel, _| assert!(!panel.close_requested));
}

#[gpui::test]
async fn cancel_is_the_default_of_the_rewind_dialog(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    let before = review.files();
    for key in ["enter", "escape"] {
        let dialog = review.open_dialog();
        dialog.read_with(review.cx, |dialog, _| {
            assert_eq!(dialog.mode(), RewindMode::CodeAndConversation);
        });
        review.press(key);
        assert!(review.dialog().is_none(), "{key} closes the dialog");
        assert_eq!(review.files(), before);
        assert!(review.chats.rewound_to.borrow().is_empty());
    }
}

#[gpui::test]
async fn code_and_conversation_go_back_and_the_rewind_can_be_undone(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    review.press("[ [");
    review.open_dialog();
    review.press("tab enter");
    assert!(review.dialog().is_none());
    assert_eq!(texts(review.files()), [Some("b"), Some("a"), None]);
    assert_eq!(*review.chats.rewound_to.borrow(), [2]);
    assert!(
        review
            .notice()
            .contains(&"Rewound to before turn 2".to_owned())
    );
    assert_eq!(review.turns().undo_rewind_to, Some(2));

    review.cx.dispatch_action(UndoRewind);
    review.cx.run_until_parked();
    assert_eq!(texts(review.files()), [Some("c"), Some("b"), Some("t")]);
    assert_eq!(review.chats.undone.get(), 1);
    assert_eq!(review.turns().undo_rewind_to, None);
    assert!(
        !review
            .notice()
            .contains(&"Rewound to before turn 2".to_owned())
    );
}

#[gpui::test]
async fn code_only_leaves_the_conversation(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    review.press("[");
    let dialog = review.open_dialog();
    review.press("down");
    dialog.read_with(review.cx, |dialog, _| {
        assert_eq!(dialog.mode(), RewindMode::CodeOnly);
    });
    review.press("tab enter");
    assert_eq!(texts(review.files()), [Some("c"), Some("b"), None]);
    assert!(review.chats.rewound_to.borrow().is_empty());
}

#[gpui::test]
async fn conversation_only_leaves_the_files(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    review.press("[");
    review.open_dialog();
    review.press("down down tab enter");
    assert_eq!(texts(review.files()), [Some("c"), Some("b"), Some("t")]);
    assert_eq!(*review.chats.rewound_to.borrow(), [3]);
}

#[gpui::test]
async fn an_agent_that_cannot_forget_only_offers_code(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    let reason = "Test agent keeps its own conversation, so Moon can't make it forget turns.";
    review
        .chats
        .unavailable
        .replace(Some(SharedString::new_static(reason)));
    let dialog = review.open_dialog();
    dialog.read_with(review.cx, |dialog, _| {
        assert_eq!(dialog.mode(), RewindMode::CodeOnly);
        for mode in [
            RewindMode::CodeAndConversation,
            RewindMode::ConversationOnly,
        ] {
            assert_eq!(dialog.blocked(mode).as_deref(), Some(reason));
        }
    });
    review.press("up tab enter");
    assert_eq!(texts(review.files()), [Some("c"), Some("b"), None]);
    assert!(review.chats.rewound_to.borrow().is_empty());
}

#[gpui::test]
async fn the_person_s_edits_are_kept_and_named(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    review.backend.set_file(RETRY, Some("mine\n"));
    review.press("[ [");
    let dialog = review.open_dialog();
    dialog.read_with(review.cx, |dialog, _| {
        assert_eq!(
            dialog.kept_for_test(),
            ["You edited retry.rs after the agent. Your edit is kept."]
        );
        assert_eq!(
            dialog.files_for_test(),
            [
                "client.rs · turn 2",
                "tests.rs · removed, created in turn 3"
            ]
        );
    });
    review.press("tab enter");
    assert_eq!(texts(review.files()), [Some("b"), Some("other"), None]);
}

#[gpui::test]
async fn files_come_back_when_the_conversation_cannot_be_rewound(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    review.chats.fail_rewind.set(true);
    let before = review.files();
    let dialog = review.open_dialog();
    review.press("tab enter");
    assert_eq!(review.files(), before);
    assert!(review.dialog().is_some(), "the dialog says what went wrong");
    dialog.read_with(review.cx, |dialog, _| {
        assert_eq!(
            dialog.error_for_test().as_deref(),
            Some("Nothing was rewound: the chat is busy")
        );
    });
    assert_eq!(review.turns().undo_rewind_to, None);
}

#[gpui::test]
async fn a_turn_without_a_checkpoint_says_so(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    let turn = review
        .panel
        .read_with(review.cx, |panel, _| panel.turns.turns[2].turn_id);
    review.backend.lose_checkpoints(turn);
    review
        .panel
        .update(review.cx, |panel, cx| panel.refresh_turns(cx));
    review.cx.run_until_parked();
    let turns = review.turns();
    assert!(!turns.rows[2].checkpointed);
    assert_eq!(turns.checkpoints_label().as_ref(), "2 checkpoints");
    let dialog = review.open_dialog();
    dialog.read_with(review.cx, |dialog, _| {
        assert_eq!(dialog.mode(), RewindMode::ConversationOnly);
        assert_eq!(
            dialog.blocked(RewindMode::CodeOnly).as_deref(),
            Some("Files can't go back: the checkpoints of turn 3 are no longer kept.")
        );
    });
}

#[gpui::test]
async fn turns_that_changed_no_file_can_only_be_forgotten(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    review.backend.set_file(TESTS, None);
    review.press("[");
    let dialog = review.open_dialog();
    dialog.read_with(review.cx, |dialog, _| {
        assert_eq!(dialog.mode(), RewindMode::ConversationOnly);
        assert!(dialog.blocked(RewindMode::CodeOnly).is_some());
    });
}

#[gpui::test]
async fn checkpoints_that_are_off_leave_a_notice(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    review.backend.refuse_checkpoints("the disk is full");
    review
        .panel
        .update(review.cx, |panel, cx| panel.refresh_turns(cx));
    review.cx.run_until_parked();
    let turns = review.turns();
    assert!(turns.rows.is_empty());
    assert_eq!(turns.rewind_to, None);
    assert_eq!(
        turns.notice.as_deref(),
        Some("Checkpoints are off, so turns can't be rewound: the disk is full")
    );
}

#[test]
fn the_check_line_says_how_the_last_check_went() {
    let run = |command: &'static str, passed, code: Option<&'static str>| CheckRun {
        command: command.into(),
        passed,
        error_code: code.map(Into::into),
    };
    let line = |checks: &[CheckRun], measured| {
        turns::check_line(checks, measured).map(|line| line.to_string())
    };
    assert_eq!(line(&[], None), None);
    assert_eq!(
        line(&[], Some(true)).as_deref(),
        Some("✓ The checks passed.")
    );
    let passed = run("cargo check", true, None);
    assert_eq!(
        line(&[passed.clone(), passed.clone()], None).as_deref(),
        Some("✓ cargo check passed.")
    );
    let failed = run("cargo check", false, Some("E0382"));
    assert_eq!(
        line(&[passed.clone(), failed.clone()], Some(false)).as_deref(),
        Some("✕ cargo check failed with E0382.")
    );
    assert_eq!(
        line(
            &[
                failed,
                run("cargo check", false, None),
                run("cargo test", true, None),
                passed
            ],
            None
        )
        .as_deref(),
        Some(
            "✓ cargo check passed on the third attempt. The first failed with E0382 and the agent fixed it."
        )
    );
}

#[test]
fn a_change_is_found_in_its_file_and_named_after_its_symbol() {
    let file = "fn a() {\n    go();\n}\n\nfn b() {\n    go();\n}\n";
    assert_eq!(
        turns::changed_row(file, "    go();\n", 5),
        Some((5, "    go();".into()))
    );
    assert_eq!(
        turns::changed_row(file, "\nfn b() {\n", 0),
        Some((4, "fn b() {".into()))
    );
    assert_eq!(turns::changed_row(file, "gone\n", 0), None);
    assert_eq!(turns::changed_row(file, "", 99), Some((6, "}".into())));
    assert_eq!(turns::changed_row("", "", 0), None);

    let lines = [
        "    /// Sends.".to_owned(),
        "    pub async fn send(&self) {".into(),
    ];
    assert_eq!(
        turns::symbol_heading("impl Client::send", &lines).as_ref(),
        "fn send"
    );
    assert_eq!(
        turns::symbol_heading("impl Client", &[]).as_ref(),
        "impl Client"
    );
}

#[gpui::test]
async fn changes_no_agent_edit_explains_are_named(cx: &mut TestAppContext) {
    let mut review = review(cx).await;
    let tracker = review
        .cx
        .update(|_, cx| agent_changes(cx).expect("tracker"));
    let turn = tracker
        .update(review.cx, |tracker, cx| {
            tracker.begin_turn(session(), &[], cx)
        })
        .await
        .expect("turn");
    review.backend.set_file(CLIENT, Some("formatted\n"));
    tracker.update(review.cx, |tracker, cx| {
        tracker.end_turn(turn, TurnEnd::Done, cx)
    });
    review.cx.run_until_parked();
    review.press("[ [");
    let dialog = review.open_dialog();
    dialog.read_with(review.cx, |dialog, _| {
        assert_eq!(
            dialog.files_for_test(),
            [
                "client.rs · turn 4 · command or other program",
                "tests.rs · removed, created in turn 3"
            ]
        );
        let limits = dialog.limits_for_test();
        assert!(
            limits.contains("A command or another program also changed 1 of these files"),
            "{limits}"
        );
    });
}
