use std::{path::PathBuf, sync::Arc};

use agent_changes::{
    BaselineSource, DecidedChange, RuleDraft, RuleKind, TurnEnd, Verdict, ledger::Ledger,
};
use agent_evidence::{CheckSettings, HunkEvidence, TestAuthor};
use agent_sandbox::protected_paths::{ProtectedPath, classify_path};
use gpui::{TestAppContext, VisualTestContext};

use project::Fs as _;

use super::*;
use crate::{
    reading::Attention,
    review_scene::{CheckTone, ReviewSection},
    rules_dialog::RulesDialog,
    verifier::{TurnCheck, Verifier, assess, verifier},
};

/// Every line of `tests.txt` names a word that some file in `src` must hold. `uses-x` without
/// `makes-x` stands for code that does not build.
const CHECK: &str = r#"
    if grep -rq uses-x src && ! grep -rq makes-x src; then
        echo "error: x is missing" >&2
        echo " --> $(grep -rn uses-x src | head -1 | cut -d: -f1,2):1" >&2
        exit 101
    fi
    failed=0; passed=0
    while read -r word; do
        if grep -rq "$word" src; then passed=$((passed + 1)); else
            echo "test $word ... FAILED"; failed=1; fi
    done < tests.txt
    echo "test result: $passed passed"
    exit $failed
"#;

fn session() -> SessionKey {
    SessionKey {
        session_id: "evidence".into(),
        provider: "test".into(),
        label: "Test agent".into(),
    }
}

struct Review<'a> {
    directory: tempfile::TempDir,
    root: PathBuf,
    verifier: Entity<Verifier>,
    panel: Entity<ReviewPanel>,
    cx: &'a mut VisualTestContext,
}

/// A project on disk whose agent just added the last line of each file, `earlier` being what was
/// there before. The tests in `tests.txt` were there all along.
async fn review<'a>(
    files: &[(&str, &str, &str)],
    tests: &str,
    cx: &'a mut TestAppContext,
) -> Review<'a> {
    // Copying the project and running the check happen on real threads.
    cx.executor().allow_parking();
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
        crate::init(cx).expect("start review");
    });
    let backend = crate::review_state()
        .and_then(|state| state.borrow().test_backend.clone())
        .expect("in-memory tracker");
    let directory = tempfile::tempdir().expect("directory");
    let root = directory
        .path()
        .canonicalize()
        .expect("root")
        .join("project");
    std::fs::create_dir_all(root.join("src")).expect("project");
    std::fs::write(root.join("tests.txt"), tests).expect("tests");
    let fake = project::FakeFs::new(cx.executor());
    fake.create_dir(&root.join("src"))
        .await
        .expect("fake project");
    for (name, earlier, added) in files {
        let path = root.join(name);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("folder");
        std::fs::write(&path, format!("{earlier}{added}")).expect("file");
        backend.set_file(&path, Some(earlier));
        fake.insert_file(&path, format!("{earlier}{added}").into_bytes())
            .await;
    }
    let project = project::Project::test(fake, [root.as_path()], cx).await;
    let worktree_id = project.read_with(cx, |project, cx| {
        let worktree = project.visible_worktrees(cx).next().expect("worktree");
        worktree.read(cx).id()
    });
    let (verifier, tracker) = cx.update(|cx| {
        (
            verifier(cx).expect("verifier"),
            agent_changes(cx).expect("tracker"),
        )
    });
    let settings = CheckSettings {
        command: CHECK.into(),
        after_every_turn: true,
    };
    verifier
        .update(cx, |verifier, cx| {
            verifier.set_check(&root, Some(settings), cx)
        })
        .await
        .expect("approve the check");

    for (index, (name, earlier, added)) in files.iter().enumerate() {
        let id = index as u64 + 1;
        let row = earlier.lines().count() as u32;
        let hunk = AgentHunk {
            id: HunkId(id),
            session: session(),
            path: ProjectPath {
                worktree_id,
                path: util::rel_path::rel_path(name).into(),
            },
            status: HunkStatus::Pending,
            baseline_range: text::Point::new(row, 0)..text::Point::new(row, 0),
            current_range: text::Anchor::min_max_range_for_buffer(
                text::BufferId::new(id).expect("buffer id"),
            ),
            additions: 1,
            deletions: 0,
            baseline_source: BaselineSource::PreWrite,
            partial: false,
        };
        backend
            .insert_hunk(
                root.join(name),
                hunk,
                (*earlier).into(),
                (*added).into(),
                (*added).into(),
            )
            .expect("insert hunk");
    }
    let turn = tracker
        .update(cx, |tracker, cx| tracker.begin_turn(session(), &[], cx))
        .await
        .expect("turn");
    for (name, earlier, added) in files {
        let path = root.join(name);
        backend.set_file(&path, Some(&format!("{earlier}{added}")));
        tracker.update(cx, |tracker, cx| {
            tracker.record_agent_write(&session(), &path, None, cx)
        });
    }
    tracker.update(cx, |tracker, cx| tracker.end_turn(turn, TurnEnd::Done, cx));

    let (multi_workspace, cx) =
        cx.add_window_view(|window, cx| workspace::MultiWorkspace::test_new(project, window, cx));
    let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
    let panel = workspace.update_in(cx, |workspace, window, cx| {
        open_review_tab(workspace, None, window, cx)
    });
    let mut review = Review {
        directory,
        root,
        verifier,
        panel,
        cx,
    };
    review.wait(|verifier, root| {
        verifier.checks(root).is_some_and(|checks| {
            checks
                .turns
                .values()
                .any(|turn| matches!(turn, TurnCheck::Done(_) | TurnCheck::Failed(_)))
        })
    });
    review
}

impl Review<'_> {
    fn wait(&mut self, ready: impl Fn(&Verifier, &std::path::Path) -> bool) {
        for _ in 0..2_000 {
            self.cx.run_until_parked();
            let done = self
                .verifier
                .read_with(self.cx, |verifier, _| ready(verifier, &self.root));
            if done {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("the check never finished");
    }

    fn try_changes(&mut self) {
        let root = self.root.clone();
        self.panel
            .update(self.cx, |panel, cx| panel.try_changes(root, cx));
        self.wait(|verifier, root| {
            verifier
                .checks(root)
                .is_some_and(|checks| checks.trying.is_none())
        });
        let error = self.verifier.read_with(self.cx, |verifier, _| {
            verifier
                .checks(&self.root)
                .and_then(|checks| checks.error.clone())
        });
        assert_eq!(error, None);
    }

    fn evidence(&mut self, id: u64) -> (HunkEvidence, Option<TestAuthor>) {
        self.verifier.read_with(self.cx, |verifier, _| {
            let checks = verifier.checks(&self.root).expect("checks");
            let tried = checks.tried.get(&HunkId(id)).expect("tried");
            (tried.evidence.clone(), tried.author)
        })
    }

    /// The groups in order, each with its hunks.
    fn order(&mut self) -> Vec<(Attention, u64)> {
        self.panel.read_with(self.cx, |panel, cx| {
            panel
                .hunks(cx)
                .iter()
                .map(|hunk| (assess(hunk, cx).attention, hunk.id.0))
                .collect()
        })
    }

    fn sections(&mut self) -> Vec<ReviewSection> {
        self.panel.update_in(self.cx, |panel, window, cx| {
            let hunks = panel.hunks(cx);
            let frame = Frame {
                now: Instant::now(),
                reduce_motion: true,
                selected: panel.selected_hunk,
            };
            panel.sections(&hunks, &HashMap::new(), frame, window, cx).0
        })
    }

    fn pending(&mut self) -> Vec<u64> {
        self.panel.read_with(self.cx, |panel, cx| {
            let mut ids: Vec<_> = panel
                .hunks(cx)
                .iter()
                .filter(|hunk| hunk.status == HunkStatus::Pending)
                .map(|hunk| hunk.id.0)
                .collect();
            ids.sort();
            ids
        })
    }
}

fn shown(review: &mut Review) -> (CheckTone, String, Vec<String>, bool) {
    let (scene, handlers) = review
        .panel
        .update(review.cx, |panel, cx| panel.check_scene(cx))
        .expect("a verdict");
    (
        scene.tone,
        scene.headline.to_string(),
        scene.details.iter().map(ToString::to_string).collect(),
        handlers.send_failure.is_some(),
    )
}

#[gpui::test]
async fn a_turn_is_checked_when_it_ends(cx: &mut TestAppContext) {
    let mut review = review(&[("src/a.txt", "", "uses-x\n")], "", cx).await;
    let (tone, headline, details, can_send) = shown(&mut review);
    assert_eq!(
        (tone, headline.as_str()),
        (CheckTone::Bad, "Turn 1 broke the build")
    );
    assert!(details[0].ends_with("can't build it now, and could before the turn."));
    assert!(can_send);
    let notices: Vec<String> = review.cx.update(|_, cx| {
        workspace_spi::with_notices(cx, |notices| {
            notices
                .values()
                .map(|notice| notice.title.to_string())
                .collect()
        })
        .unwrap_or_default()
    });
    assert_eq!(notices, ["Turn 1 broke the build"]);
}

#[gpui::test]
async fn a_failure_from_before_the_turn_is_not_blamed_on_it(cx: &mut TestAppContext) {
    let mut review = review(&[("src/a.txt", "", "other\n")], "retry\n", cx).await;
    let (tone, headline, details, can_send) = shown(&mut review);
    assert_eq!(
        (tone, headline.as_str()),
        (
            CheckTone::Caution,
            "Turn 1 broke nothing new, but the check fails"
        )
    );
    assert_eq!(details[0], "Failing before the turn too: retry.");
    assert!(!can_send);
}

#[gpui::test]
async fn changes_are_read_by_what_notices_them(cx: &mut TestAppContext) {
    let mut review = review(
        &[
            ("src/a.rs", "", "// only words\n"),
            ("src/b.rs", "", "retry\n"),
            ("src/c.rs", "", "unnoticed\n"),
            ("src/d.rs", "", "pub fn open() {}\n"),
        ],
        "retry\n",
        cx,
    )
    .await;
    assert_eq!(
        review.order(),
        [
            (Attention::Close, 4),
            (Attention::Skim, 2),
            (Attention::Skim, 3),
            (Attention::Folded, 1),
        ],
        "before anything is tried, only the text speaks"
    );
    review.try_changes();
    assert!(matches!(
        review.evidence(2),
        (HunkEvidence::Guarded { tests, .. }, Some(TestAuthor::Earlier)) if tests == ["retry"]
    ));
    assert!(matches!(
        review.evidence(3).0,
        HunkEvidence::Unproven {
            passed_tests: Some(1),
            ..
        }
    ));
    assert_eq!(
        review.order(),
        [
            (Attention::Close, 3),
            (Attention::Close, 4),
            (Attention::Folded, 1),
            (Attention::Folded, 2),
        ]
    );
    for name in ["a", "b", "c", "d"] {
        assert!(
            review.root.join(format!("src/{name}.rs")).exists(),
            "trying a change never touches the project"
        );
    }

    review
        .panel
        .update(review.cx, |panel, cx| panel.select_first_pending(cx));
    let sections = review.sections();
    assert_eq!(
        sections
            .iter()
            .map(|section| (section.count, section.folded, section.hunks.len()))
            .collect::<Vec<_>>(),
        [(2, false, 2), (2, true, 0)]
    );
    // Moving onto a folded change opens the group.
    review.panel.update(review.cx, |panel, cx| {
        panel.navigate(false, cx);
    });
    assert!(review.sections().iter().all(|section| !section.folded));
}

#[gpui::test]
async fn reading_file_by_file_keeps_the_old_order(cx: &mut TestAppContext) {
    let mut review = review(
        &[
            ("src/a.rs", "", "// only words\n"),
            ("src/b.rs", "", "pub fn open() {}\n"),
        ],
        "",
        cx,
    )
    .await;
    assert_eq!(review.order()[0].1, 2);
    review
        .panel
        .update(review.cx, |panel, _| panel.order.by_file = true);
    assert_eq!(review.order()[0].1, 1);
}

#[gpui::test]
async fn rejecting_code_that_others_need_asks_first(cx: &mut TestAppContext) {
    let mut review = review(
        &[
            ("src/makes.rs", "", "makes-x\n"),
            ("src/uses.rs", "", "uses-x\n"),
        ],
        "makes-x\n",
        cx,
    )
    .await;
    review.try_changes();
    assert_eq!(review.evidence(1).0.with(), [HunkId(2)]);
    review.panel.update_in(review.cx, |panel, window, cx| {
        panel.reject_with_related(HunkId(1), window, cx)
    });
    review.cx.run_until_parked();
    assert!(review.cx.has_pending_prompt());
    assert_eq!(review.pending(), [1, 2], "nothing happens before an answer");
    review.cx.simulate_prompt_answer("Cancel");
    review.cx.run_until_parked();
    assert_eq!(review.pending(), [1, 2]);

    review.panel.update_in(review.cx, |panel, window, cx| {
        panel.reject_with_related(HunkId(1), window, cx)
    });
    review.cx.run_until_parked();
    review.cx.simulate_prompt_answer("Reject both");
    review.cx.run_until_parked();
    assert!(review.pending().is_empty());
}

#[gpui::test]
async fn new_writes_take_evidence_away(cx: &mut TestAppContext) {
    let mut review = review(&[("src/b.rs", "", "retry\n")], "retry\n", cx).await;
    review.try_changes();
    review.evidence(1);
    let path = review.panel.read_with(review.cx, |panel, cx| {
        panel.hunks(cx).first().expect("hunk").path.clone()
    });
    let tracker = review.cx.read(|cx| agent_changes(cx).expect("tracker"));
    tracker.update(review.cx, |_, cx| {
        cx.emit(agent_changes::ChangeEvent::WriteObserved {
            path,
            session: session(),
            at: Instant::now(),
        })
    });
    review.cx.run_until_parked();
    assert!(review.verifier.read_with(review.cx, |verifier, _| {
        verifier
            .checks(&review.root)
            .is_some_and(|checks| checks.tried.is_empty())
    }));
}

#[gpui::test]
async fn a_locked_test_judges_and_is_guarded(cx: &mut TestAppContext) {
    let mut review = review(&[("src/b.rs", "", "retry\n")], "retry\n", cx).await;
    let root = review.root.clone();
    std::fs::create_dir_all(root.join("tests")).expect("tests");
    std::fs::write(root.join("tests/retry.rs"), "mine").expect("test");
    let locked = review.verifier.update(review.cx, |verifier, cx| {
        verifier.lock_test(&root, "tests/retry.rs".into(), cx)
    });
    locked.await.expect("lock");
    assert_eq!(
        classify_path(&root, &root.join("tests/retry.rs")),
        Some(ProtectedPath::LockedTest)
    );
    std::fs::write(root.join("tests/retry.rs"), "the agent's").expect("test");
    review.verifier.update(review.cx, |verifier, cx| {
        verifier.verify_last_turn(session(), false, cx)
    });
    review.wait(|verifier, root| {
        verifier.checks(root).is_some_and(|checks| {
            checks
                .turns
                .values()
                .any(|turn| matches!(turn, TurnCheck::Done(_)))
        })
    });
    let details = review.verifier.read_with(review.cx, |verifier, _| {
        let checks = verifier.checks(&root).expect("checks");
        match checks.turns.values().next() {
            Some(TurnCheck::Done(verdict)) => reading_order::verdict_text(1, verdict),
            _ => panic!("the turn was not checked"),
        }
    });
    assert_eq!(details.0, CheckTone::Caution);
    assert!(details.2.iter().any(|detail| detail.as_ref()
        == "tests/retry.rs is no longer the version you locked. Moon checked with yours."));
    let unlocked = review.verifier.update(review.cx, |verifier, cx| {
        verifier.unlock_test(&root, "tests/retry.rs".into(), cx)
    });
    unlocked.await.expect("unlock");
    assert_eq!(classify_path(&root, &root.join("tests/retry.rs")), None);
}

#[gpui::test]
async fn a_rule_brings_a_change_to_the_top(cx: &mut TestAppContext) {
    let mut review = review(
        &[
            ("src/a.rs", "", "let a = 1;\n"),
            ("src/b.rs", "", "let b = c.unwrap();\n"),
        ],
        "",
        cx,
    )
    .await;
    assert_eq!(review.order()[0], (Attention::Skim, 1));
    let ledger = Arc::new(Ledger::open(review.directory.path().join("ledger")).expect("ledger"));
    let root = review.root.clone();
    let draft = RuleDraft {
        kind: RuleKind::Pattern,
        pattern: r"\.unwrap\(\)".into(),
        message: "Return the error instead".into(),
        ignored: Vec::new(),
    };
    let added = review.verifier.update(review.cx, |verifier, cx| {
        verifier.set_ledger(ledger);
        verifier.add_rule(&root, draft, cx)
    });
    added.await.expect("add rule");
    assert_eq!(review.order()[0], (Attention::Close, 2));
    let reasons = review.panel.read_with(review.cx, |panel, cx| {
        assess(panel.hunks(cx).first().expect("hunk"), cx).reasons
    });
    assert_eq!(reasons, ["Your rule: Return the error instead"]);
}

#[gpui::test]
async fn a_rule_is_replayed_before_it_is_kept(cx: &mut TestAppContext) {
    let review = review(&[("src/a.rs", "", "let a = 1;\n")], "", cx).await;
    let root = review.root.clone();
    let decided = |after: &str, verdict| DecidedChange {
        abs_path: root.join("src/a.rs"),
        row: 0,
        before: String::new(),
        after: after.into(),
        verdict,
        reason: None,
        provider: "test".into(),
        session: "evidence".into(),
        turn: None,
        decided_at: 0,
    };
    let history = vec![
        decided("a.unwrap()\n", Verdict::Rejected),
        decided("let b = 1;\n", Verdict::Rejected),
        decided("test.unwrap()\n", Verdict::Accepted),
    ];
    let dialog = review
        .cx
        .update(|window, cx| cx.new(|cx| RulesDialog::new(root, window, cx)));
    review.cx.run_until_parked();
    let replay = dialog.update_in(review.cx, |dialog, window, cx| {
        dialog.fill_for_test(r"\.unwrap\(\)", history, window, cx);
        dialog.replay(cx)
    });
    let replay = replay.expect("replay").expect("valid rule");
    assert_eq!((replay.caught.len(), replay.rejected), (1, 2));
    assert_eq!((replay.false_alarms.len(), replay.accepted), (1, 1));
    let invalid = dialog.update_in(review.cx, |dialog, window, cx| {
        dialog.fill_for_test("(", Vec::new(), window, cx);
        dialog.replay(cx)
    });
    assert!(invalid.expect("replay").is_err());
}
