use std::{
    fs,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
};

use gpui::{App, AppContext as _, Entity, TestAppContext};
use project::{ProjectPath, WorktreeId};
use util::rel_path::RelPath;

use crate::{
    AgentChangeTracker, BaselineSource, ConflictSource, HunkFilter, HunkStatus, Resolution,
    SessionKey, TurnEnd,
    disk_backend::{
        DiskBackend, Keeper, PathResolver, WriteHooks, replace_if_unchanged, write_files,
    },
    ledger::Ledger,
};

struct Resolver {
    root: PathBuf,
}

impl PathResolver for Resolver {
    fn project_path(&self, abs_path: &Path, _: &App) -> Option<ProjectPath> {
        let relative = abs_path.strip_prefix(&self.root).ok()?;
        Some(ProjectPath {
            worktree_id: WorktreeId::from_usize(1),
            path: RelPath::new_test(relative.to_str()?).into_arc(),
        })
    }

    fn buffer(&self, _: &Path, _: &App) -> Option<text::BufferSnapshot> {
        None
    }
}

struct Harness {
    root: PathBuf,
    ledger_root: PathBuf,
    backend: Rc<DiskBackend>,
    tracker: Entity<AgentChangeTracker>,
    _directory: tempfile::TempDir,
}

fn session(name: &str) -> SessionKey {
    SessionKey {
        session_id: name.to_owned().into(),
        provider: agent_spi::AgentProfileId("test".into()),
        label: name.to_owned().into(),
    }
}

#[allow(
    clippy::disallowed_methods,
    reason = "test setup runs git to completion before anything else happens"
)]
fn git(root: &Path, args: &[&str]) {
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["-c", "user.name=Moon", "-c", "user.email=moon@example.com"])
        .args(args)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?} failed");
}

fn repository(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().expect("temporary directory");
    let root = directory
        .path()
        .join("project")
        .canonicalize()
        .unwrap_or_else(|_| directory.path().join("project"));
    fs::create_dir_all(&root).expect("project directory");
    let root = root.canonicalize().expect("canonical root");
    git(&root, &["init", "-q"]);
    for (name, content) in files {
        fs::write(root.join(name), content).expect("write file");
    }
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-q", "-m", "start", "--allow-empty"]);
    (directory, root)
}

fn plain_directory(files: &[(&str, &str)]) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().expect("temporary directory");
    let root = directory.path().join("project");
    fs::create_dir_all(&root).expect("project directory");
    let root = root.canonicalize().expect("canonical root");
    for (name, content) in files {
        fs::write(root.join(name), content).expect("write file");
    }
    (directory, root)
}

impl Harness {
    fn new(directory: tempfile::TempDir, root: PathBuf, cx: &mut TestAppContext) -> Self {
        let ledger_root = directory.path().join("ledger");
        let (backend, tracker) = Self::open(&ledger_root, &root, cx);
        Self {
            root,
            ledger_root,
            backend,
            tracker,
            _directory: directory,
        }
    }

    fn open(
        ledger_root: &Path,
        root: &Path,
        cx: &mut TestAppContext,
    ) -> (Rc<DiskBackend>, Entity<AgentChangeTracker>) {
        let ledger = Arc::new(Ledger::open(ledger_root).expect("open ledger"));
        let restored = DiskBackend::load(&ledger).expect("load ledger");
        let resolver = Rc::new(Resolver {
            root: root.to_path_buf(),
        });
        let backend = Rc::new(
            cx.update(|cx| DiskBackend::new(ledger, restored, resolver, cx))
                .expect("backend"),
        );
        let tracker = cx.new(|_| AgentChangeTracker::new(backend.clone()));
        (backend, tracker)
    }

    /// Drop the tracker and start another from the same ledger, as a restart would.
    async fn restart(&mut self, cx: &mut TestAppContext) {
        self.backend.flushed().await;
        let (backend, tracker) = Self::open(&self.ledger_root, &self.root, cx);
        self.backend = backend;
        self.tracker = tracker;
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    async fn begin_turn(&self, session: &SessionKey, cx: &mut TestAppContext) -> crate::TurnId {
        let worktrees: Vec<Arc<Path>> = vec![self.root.clone().into()];
        self.tracker
            .update(cx, |tracker, cx| {
                tracker.begin_turn(session.clone(), &worktrees, cx)
            })
            .await
            .expect("begin turn")
    }

    async fn agent_writes(
        &self,
        session: &SessionKey,
        name: &str,
        content: &str,
        cx: &mut TestAppContext,
    ) {
        let path = self.path(name);
        fs::write(&path, content).expect("agent write");
        self.tracker.update(cx, |tracker, cx| {
            tracker.record_agent_write(session, &path, None, cx)
        });
        self.backend.flushed().await;
    }

    fn hunks(&self, filter: HunkFilter, cx: &mut TestAppContext) -> Vec<crate::AgentHunk> {
        self.tracker
            .read_with(cx, |tracker, cx| tracker.hunks(filter, cx))
    }

    fn read(&self, name: &str) -> Option<String> {
        fs::read_to_string(self.path(name)).ok()
    }

    async fn reject_all(
        &self,
        session: &SessionKey,
        cx: &mut TestAppContext,
    ) -> anyhow::Result<crate::DecisionId> {
        let ids: Vec<_> = self
            .hunks(HunkFilter::Session(session.clone()), cx)
            .iter()
            .map(|hunk| hunk.id)
            .collect();
        let task = self.tracker.update(cx, |tracker, cx| {
            let epoch = tracker.open_review_epoch(session.clone(), cx);
            tracker.reject(epoch, &ids, cx)
        });
        task.await
    }
}

#[gpui::test]
async fn a_clean_file_takes_its_baseline_from_the_git_index(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "one\ntwo\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "one\nTWO\n", cx)
        .await;

    let hunks = harness.hunks(HunkFilter::Session(claude.clone()), cx);
    assert_eq!(hunks.len(), 1);
    assert_eq!(hunks[0].baseline_source, BaselineSource::GitIndex);
    assert!(matches!(hunks[0].status, HunkStatus::Pending));

    harness.reject_all(&claude, cx).await.expect("reject");
    assert_eq!(harness.read("a.txt").as_deref(), Some("one\ntwo\n"));
    assert!(harness.hunks(HunkFilter::Project, cx).is_empty());
}

#[gpui::test]
async fn a_dirty_file_keeps_the_person_s_uncommitted_text(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "one\n")]);
    fs::write(root.join("a.txt"), "one\nmine, not committed\n").expect("person edit");
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "one\nmine, not committed\nagent\n", cx)
        .await;

    let hunks = harness.hunks(HunkFilter::Project, cx);
    assert_eq!(hunks.len(), 1);
    assert_eq!(hunks[0].baseline_source, BaselineSource::Shadow);
    harness.reject_all(&claude, cx).await.expect("reject");
    assert_eq!(
        harness.read("a.txt").as_deref(),
        Some("one\nmine, not committed\n")
    );
}

#[gpui::test]
async fn a_dirty_file_too_large_to_shadow_cannot_be_rejected(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("big.txt", "small\n")]);
    let large = "x\n".repeat(crate::baseline::SHADOW_FILE_LIMIT as usize / 2 + 1);
    fs::write(root.join("big.txt"), &large).expect("person edit");
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "big.txt", &format!("{large}agent\n"), cx)
        .await;

    let hunks = harness.hunks(HunkFilter::Project, cx);
    assert!(!hunks.is_empty());
    assert!(
        hunks
            .iter()
            .all(|hunk| hunk.baseline_source == BaselineSource::Unavailable)
    );
    assert!(harness.reject_all(&claude, cx).await.is_err());
    assert_eq!(
        harness.read("big.txt").map(|text| text.len()),
        Some(large.len() + "agent\n".len())
    );
}

#[gpui::test]
async fn rejecting_a_file_the_agent_created_deletes_it(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "one\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "new.rs", "fn main() {}\n", cx)
        .await;
    assert_eq!(harness.hunks(HunkFilter::Project, cx).len(), 1);

    harness.reject_all(&claude, cx).await.expect("reject");
    assert_eq!(harness.read("new.rs"), None);
}

#[gpui::test]
async fn a_pre_write_capture_is_the_baseline(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = plain_directory(&[("a.txt", "before\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    // A person edits the file after the turn started, then the CLI asks to write it.
    fs::write(harness.path("a.txt"), "before\nperson\n").expect("person edit");
    let path = harness.path("a.txt");
    let source = harness
        .tracker
        .update(cx, |tracker, cx| {
            tracker.capture_baseline(&claude, &path, cx)
        })
        .await
        .expect("capture");
    assert_eq!(source, BaselineSource::PreWrite);
    harness
        .agent_writes(&claude, "a.txt", "before\nperson\nagent\n", cx)
        .await;

    harness.reject_all(&claude, cx).await.expect("reject");
    assert_eq!(harness.read("a.txt").as_deref(), Some("before\nperson\n"));
}

#[gpui::test]
async fn a_plain_directory_uses_turn_start_shadows(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = plain_directory(&[("a.txt", "one\n")]);
    fs::create_dir_all(root.join("target")).expect("target directory");
    fs::write(root.join("target/out.txt"), "built\n").expect("build output");
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "one\nagent\n", cx)
        .await;
    harness
        .agent_writes(&claude, "target/out.txt", "rebuilt\n", cx)
        .await;

    let hunks = harness.hunks(HunkFilter::Project, cx);
    let source_of = |name: &str| {
        hunks
            .iter()
            .find(|hunk| hunk.path.path.as_unix_str() == name)
            .map(|hunk| hunk.baseline_source)
    };
    assert_eq!(source_of("a.txt"), Some(BaselineSource::Shadow));
    // Build output is never shadowed, so its baseline is not known.
    assert_eq!(
        source_of("target/out.txt"),
        Some(BaselineSource::Unavailable)
    );
}

#[gpui::test]
async fn accept_and_undo_follow_the_epoch(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\nb\nc\nd\ne\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "A\nb\nc\nd\nE\n", cx)
        .await;
    let ids: Vec<_> = harness
        .hunks(HunkFilter::Project, cx)
        .iter()
        .map(|hunk| hunk.id)
        .collect();
    assert_eq!(ids.len(), 2);

    let (epoch, other) = harness.tracker.update(cx, |tracker, cx| {
        (
            tracker.open_review_epoch(claude.clone(), cx),
            tracker.open_review_epoch(claude.clone(), cx),
        )
    });
    harness
        .tracker
        .update(cx, |tracker, cx| tracker.accept(epoch, &ids[..1], cx))
        .expect("accept");
    let rejected = harness
        .tracker
        .update(cx, |tracker, cx| tracker.reject(epoch, &ids[1..], cx))
        .await
        .expect("reject");
    assert_eq!(harness.read("a.txt").as_deref(), Some("A\nb\nc\nd\ne\n"));
    assert_eq!(harness.hunks(HunkFilter::Project, cx).len(), 0);

    let undone = harness
        .tracker
        .update(cx, |tracker, cx| tracker.undo_last(other, cx))
        .await
        .expect("other epoch");
    assert_eq!(undone, None);
    let undone = harness
        .tracker
        .update(cx, |tracker, cx| tracker.undo_last(epoch, cx))
        .await
        .expect("undo");
    assert_eq!(undone, Some(rejected));
    assert_eq!(harness.read("a.txt").as_deref(), Some("A\nb\nc\nd\nE\n"));
    assert_eq!(harness.hunks(HunkFilter::Project, cx).len(), 1);
}

#[gpui::test]
async fn undo_refuses_after_a_later_edit(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\nb\nc\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "a\nB\nc\n", cx)
        .await;
    let decision = harness.reject_all(&claude, cx).await.expect("reject");
    let path = harness.path("a.txt");
    fs::write(&path, "a\nb\nc\nlater\n").expect("person edit");
    harness.tracker.update(cx, |_, cx| {
        harness
            .backend
            .note_human_edit(&path, "a\nb\nc\nlater\n".into(), cx)
    });
    let undone = harness
        .tracker
        .update(cx, |tracker, cx| tracker.undo(decision, cx))
        .await;
    assert!(undone.is_err());
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nb\nc\nlater\n"));
}

#[gpui::test]
async fn an_epoch_cannot_decide_another_session_s_hunks(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\nb\nc\nd\ne\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let codex = session("codex");
    harness.begin_turn(&claude, cx).await;
    harness.begin_turn(&codex, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "a\nB\nc\nd\ne\n", cx)
        .await;
    harness
        .agent_writes(&codex, "a.txt", "a\nB2\nc\nd\ne\n", cx)
        .await;

    let claude_hunks = harness.hunks(HunkFilter::Session(claude.clone()), cx);
    assert_eq!(claude_hunks.len(), 1);
    assert!(matches!(
        &claude_hunks[0].status,
        HunkStatus::Conflicted { by: ConflictSource::Session(by) } if *by == codex
    ));
    let codex_hunks = harness.hunks(HunkFilter::Session(codex.clone()), cx);
    let result = harness.tracker.update(cx, |tracker, cx| {
        let epoch = tracker.open_review_epoch(claude.clone(), cx);
        tracker.accept(epoch, &[codex_hunks[0].id], cx)
    });
    assert!(result.is_err());

    harness.reject_all(&codex, cx).await.expect("reject codex");
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nB\nc\nd\ne\n"));
    let claude_hunks = harness.hunks(HunkFilter::Session(claude.clone()), cx);
    assert!(matches!(claude_hunks[0].status, HunkStatus::Pending));
}

#[gpui::test]
async fn the_review_survives_a_restart(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\nb\nc\n"), ("b.txt", "x\ny\nz\n")]);
    let mut harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let turn = harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "a\nB\nc\n", cx)
        .await;
    harness
        .agent_writes(&claude, "b.txt", "x\nY\nz\n", cx)
        .await;
    harness.tracker.update(cx, |tracker, cx| {
        tracker.end_turn(turn, TurnEnd::Crashed { exit_code: None }, cx)
    });
    let summary = |hunks: Vec<crate::AgentHunk>| {
        let mut summary: Vec<_> = hunks
            .into_iter()
            .map(|hunk| {
                (
                    hunk.id,
                    hunk.path.path.as_unix_str().to_owned(),
                    hunk.baseline_range,
                    hunk.partial,
                )
            })
            .collect();
        summary.sort_by(|left, right| left.1.cmp(&right.1));
        summary
    };
    let before = summary(harness.hunks(HunkFilter::Project, cx));
    assert!(before.iter().all(|hunk| hunk.3), "the turn crashed");

    // b.txt changes while Moon is closed.
    harness.restart(cx).await;
    fs::write(harness.path("b.txt"), "x\nY changed while closed\nz\n").expect("outside edit");
    harness.restart(cx).await;

    let after = harness.hunks(HunkFilter::Project, cx);
    assert_eq!(summary(after.clone())[0], before[0]);
    let b = after
        .iter()
        .find(|hunk| hunk.path.path.as_unix_str() == "b.txt")
        .expect("b.txt hunk");
    assert!(matches!(
        b.status,
        HunkStatus::Conflicted {
            by: ConflictSource::External
        }
    ));
    for hunk in harness.hunks(HunkFilter::Project, cx) {
        let task = harness.tracker.update(cx, |tracker, cx| {
            let epoch = tracker.open_review_epoch(claude.clone(), cx);
            match hunk.status {
                HunkStatus::Pending => tracker.reject(epoch, &[hunk.id], cx),
                _ => tracker.resolve(epoch, hunk.id, Resolution::RestoreBaseline, cx),
            }
        });
        task.await.expect("decide");
    }
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nb\nc\n"));
    assert_eq!(harness.read("b.txt").as_deref(), Some("x\ny\nz\n"));
}

fn person_writes(path: &Path, text: &'static str) -> Option<Box<dyn Fn(&Path) + Send + Sync>> {
    let target = path.to_path_buf();
    Some(Box::new(move |path: &Path| {
        if path == target {
            fs::write(path, text).expect("person write");
        }
    }))
}

fn keeper(root: &Path) -> Keeper {
    Keeper::new(root.parent().expect("project has a parent").join("kept"))
}

fn leftovers(root: &Path) -> Vec<String> {
    fs::read_dir(root)
        .expect("read directory")
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.contains("moon-decision"))
        .collect()
}

#[test]
fn a_person_s_write_right_before_the_swap_survives() {
    let (_directory, root) = plain_directory(&[("a.txt", "agent\n")]);
    let path = root.join("a.txt");
    let hooks = WriteHooks {
        before_swap: person_writes(&path, "person\n"),
        after_read: None,
        after_file: None,
        no_exchange: false,
        fail_kept_sync: false,
    };
    let result = replace_if_unchanged(
        &path,
        Some("agent\n"),
        Some("baseline\n"),
        &hooks,
        &keeper(&root),
    );
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(&path).expect("read"), "person\n");
    assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
}

#[test]
fn a_person_s_write_right_before_a_delete_survives() {
    let (_directory, root) = plain_directory(&[("new.rs", "agent\n")]);
    let path = root.join("new.rs");
    let hooks = WriteHooks {
        before_swap: person_writes(&path, "person\n"),
        after_read: None,
        after_file: None,
        no_exchange: false,
        fail_kept_sync: false,
    };
    assert!(replace_if_unchanged(&path, Some("agent\n"), None, &hooks, &keeper(&root)).is_err());
    assert_eq!(fs::read_to_string(&path).expect("read"), "person\n");
    assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
}

#[test]
fn a_person_s_file_created_right_before_ours_survives() {
    let (_directory, root) = plain_directory(&[]);
    let path = root.join("new.rs");
    let hooks = WriteHooks {
        before_swap: person_writes(&path, "person\n"),
        after_read: None,
        after_file: None,
        no_exchange: false,
        fail_kept_sync: false,
    };
    assert!(replace_if_unchanged(&path, None, Some("baseline\n"), &hooks, &keeper(&root)).is_err());
    assert_eq!(fs::read_to_string(&path).expect("read"), "person\n");
    assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
}

#[test]
fn a_failed_decision_puts_back_only_files_still_holding_its_text() {
    let (_directory, root) = plain_directory(&[
        ("a.txt", "agent a\n"),
        ("b.txt", "agent b\n"),
        ("c.txt", "person changed c\n"),
    ]);
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    let c = root.join("c.txt");
    let writes = vec![
        (
            a.clone(),
            "agent a\n".to_owned(),
            Some("baseline a\n".to_owned()),
        ),
        (
            b.clone(),
            "agent b\n".to_owned(),
            Some("baseline b\n".to_owned()),
        ),
        (
            c.clone(),
            "agent c\n".to_owned(),
            Some("baseline c\n".to_owned()),
        ),
    ];
    // a.txt is edited by the person after the decision wrote it; c.txt fails, so the decision
    // is rolled back. a.txt must keep the person's text; b.txt goes back to the agent's.
    let hooks = WriteHooks {
        before_swap: None,
        after_read: None,
        after_file: person_writes(&a, "person a\n"),
        no_exchange: false,
        fail_kept_sync: false,
    };
    let (_, result) = futures::executor::block_on(write_files(writes, &hooks, &keeper(&root)));
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(&a).expect("read a"), "person a\n");
    assert_eq!(fs::read_to_string(&b).expect("read b"), "agent b\n");
    assert_eq!(
        fs::read_to_string(&c).expect("read c"),
        "person changed c\n"
    );
    assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
}

#[gpui::test]
async fn reject_never_overwrites_a_person_s_concurrent_edit(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\nb\nc\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "a\nB\nc\n", cx)
        .await;
    let path = harness.path("a.txt");
    harness.backend.write_hooks.replace(Arc::new(WriteHooks {
        before_swap: person_writes(&path, "a\nB\nc\nperson\n"),
        after_read: None,
        after_file: None,
        no_exchange: false,
        fail_kept_sync: false,
    }));

    assert!(harness.reject_all(&claude, cx).await.is_err());
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nB\nc\nperson\n"));
    let hunks = harness.hunks(HunkFilter::Session(claude.clone()), cx);
    assert_eq!(hunks.len(), 1);
    assert!(leftovers(&harness.root).is_empty());
}

#[gpui::test]
async fn a_decision_that_fails_after_saving_one_file_changes_nothing(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\nb\nc\n"), ("b.txt", "x\ny\nz\n")]);
    let mut harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "a\nB\nc\n", cx)
        .await;
    harness
        .agent_writes(&claude, "b.txt", "x\nY\nz\n", cx)
        .await;
    let ids = |harness: &Harness, cx: &mut TestAppContext| {
        let mut ids: Vec<_> = harness
            .hunks(HunkFilter::Project, cx)
            .iter()
            .map(|hunk| hunk.id)
            .collect();
        ids.sort_by_key(|id| id.0);
        ids
    };
    let before = ids(&harness, cx);
    assert_eq!(before.len(), 2);

    harness
        .backend
        .ledger
        .fail_after_files
        .store(1, std::sync::atomic::Ordering::Relaxed);
    assert!(harness.reject_all(&claude, cx).await.is_err());
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nB\nc\n"));
    assert_eq!(harness.read("b.txt").as_deref(), Some("x\nY\nz\n"));
    let accepted = harness.tracker.update(cx, |tracker, cx| {
        let epoch = tracker.open_review_epoch(claude.clone(), cx);
        tracker.accept(epoch, &before, cx)
    });
    assert!(accepted.is_err());
    assert_eq!(ids(&harness, cx), before);

    harness.restart(cx).await;
    assert_eq!(ids(&harness, cx), before);
    harness
        .reject_all(&claude, cx)
        .await
        .expect("reject after restart");
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nb\nc\n"));
    assert_eq!(harness.read("b.txt").as_deref(), Some("x\ny\nz\n"));
    harness.restart(cx).await;
    assert!(harness.hunks(HunkFilter::Project, cx).is_empty());
}

#[test]
fn without_an_atomic_exchange_a_file_is_never_overwritten() {
    let (_directory, root) = plain_directory(&[("a.txt", "agent\n")]);
    let path = root.join("a.txt");
    let hooks = WriteHooks {
        before_swap: None,
        after_read: None,
        after_file: None,
        no_exchange: true,
        fail_kept_sync: false,
    };
    let error = replace_if_unchanged(
        &path,
        Some("agent\n"),
        Some("baseline\n"),
        &hooks,
        &keeper(&root),
    )
    .expect_err("refused");
    assert!(format!("{error:#}").contains("atomically"), "{error:#}");
    assert_eq!(fs::read_to_string(&path).expect("read"), "agent\n");
    assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
}

#[gpui::test]
async fn reject_fails_closed_without_an_atomic_exchange(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\nb\nc\n"), ("b.txt", "x\ny\nz\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "a\nB\nc\n", cx)
        .await;
    harness
        .agent_writes(&claude, "b.txt", "x\nY\nz\n", cx)
        .await;
    harness.backend.write_hooks.replace(Arc::new(WriteHooks {
        before_swap: None,
        after_read: None,
        after_file: None,
        no_exchange: true,
        fail_kept_sync: false,
    }));

    assert!(harness.reject_all(&claude, cx).await.is_err());
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nB\nc\n"));
    assert_eq!(harness.read("b.txt").as_deref(), Some("x\nY\nz\n"));
    assert_eq!(harness.hunks(HunkFilter::Project, cx).len(), 2);
}

#[gpui::test]
async fn a_failed_save_of_an_agent_write_is_reported_and_blocks_decisions(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\nb\nc\n")]);
    let mut harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let failures = Rc::new(std::cell::RefCell::new(Vec::new()));
    let _subscription = cx.update({
        let failures = failures.clone();
        |cx| {
            cx.subscribe(&harness.tracker, move |_, event, _| {
                if let crate::ChangeEvent::SaveFailed { path, .. } = event {
                    failures
                        .borrow_mut()
                        .push(path.path.as_unix_str().to_owned());
                }
            })
        }
    });
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "a\nB\nc\n", cx)
        .await;
    harness
        .backend
        .ledger
        .fail_after_files
        .store(0, std::sync::atomic::Ordering::Relaxed);
    harness
        .agent_writes(&claude, "a.txt", "a\nBB\nc\n", cx)
        .await;
    cx.run_until_parked();
    assert_eq!(failures.borrow().as_slice(), ["a.txt"]);

    let error = harness.reject_all(&claude, cx).await.expect_err("blocked");
    assert!(
        format!("{error:#}").contains("could not be saved"),
        "{error:#}"
    );
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nBB\nc\n"));

    // A restart reads the ledger as it was before the failed save. The unsaved change sits inside
    // the agent's hunk, so it shows as a conflict instead of joining the baseline.
    harness.restart(cx).await;
    let hunks = harness.hunks(HunkFilter::Session(claude.clone()), cx);
    assert_eq!(hunks.len(), 1);
    assert!(matches!(
        hunks[0].status,
        HunkStatus::Conflicted {
            by: ConflictSource::External
        }
    ));
    let task = harness.tracker.update(cx, |tracker, cx| {
        let epoch = tracker.open_review_epoch(claude.clone(), cx);
        tracker.resolve(epoch, hunks[0].id, Resolution::RestoreBaseline, cx)
    });
    task.await.expect("resolve after restart");
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nb\nc\n"));
}

#[gpui::test]
async fn decisions_resume_once_the_ledger_saves_again(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\nb\nc\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    let fail = |files: usize| {
        harness
            .backend
            .ledger
            .fail_after_files
            .store(files, std::sync::atomic::Ordering::Relaxed)
    };
    fail(0);
    harness
        .agent_writes(&claude, "a.txt", "a\nB\nc\n", cx)
        .await;
    assert!(harness.reject_all(&claude, cx).await.is_err());
    fail(usize::MAX);
    harness.reject_all(&claude, cx).await.expect("reject");
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nb\nc\n"));
}

/// Open the file for appending, as an editor or a tool that keeps it open would, and return a
/// hook that appends `text` through that descriptor once the decision has read the file.
fn append_through_open_descriptor(
    path: &Path,
    text: &'static str,
) -> Option<Box<dyn Fn(&Path) + Send + Sync>> {
    use std::io::Write as _;
    let file = Arc::new(
        fs::OpenOptions::new()
            .append(true)
            .open(path)
            .expect("open for append"),
    );
    let target = path.to_path_buf();
    Some(Box::new(move |path: &Path| {
        if path == target {
            (&*file).write_all(text.as_bytes()).expect("append");
        }
    }))
}

#[test]
fn text_written_through_an_old_descriptor_after_the_swap_is_kept() {
    let (_directory, root) = plain_directory(&[("a.txt", "agent\n")]);
    let path = root.join("a.txt");
    let hooks = WriteHooks {
        after_read: append_through_open_descriptor(&path, "HUMAN\n"),
        ..WriteHooks::default()
    };
    let kept = replace_if_unchanged(
        &path,
        Some("agent\n"),
        Some("baseline\n"),
        &hooks,
        &keeper(&root),
    )
    .expect("replace")
    .expect("the displaced file is kept");
    assert_eq!(fs::read_to_string(&path).expect("read"), "baseline\n");
    assert_eq!(kept.read, "agent\n");
    assert!(
        kept.path
            .starts_with(root.parent().expect("project has a parent").join("kept"))
    );
    assert_eq!(
        fs::read_to_string(&kept.path).expect("kept"),
        "agent\nHUMAN\n"
    );
    assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
}

#[test]
fn text_written_through_an_old_descriptor_after_a_delete_is_kept() {
    let (_directory, root) = plain_directory(&[("new.rs", "agent\n")]);
    let path = root.join("new.rs");
    let hooks = WriteHooks {
        after_read: append_through_open_descriptor(&path, "HUMAN\n"),
        ..WriteHooks::default()
    };
    let kept = replace_if_unchanged(&path, Some("agent\n"), None, &hooks, &keeper(&root))
        .expect("delete")
        .expect("the deleted file is kept");
    assert!(!path.exists());
    assert_eq!(
        fs::read_to_string(&kept.path).expect("kept"),
        "agent\nHUMAN\n"
    );
}

#[test]
fn a_rollback_brings_back_text_written_through_an_old_descriptor() {
    let (_directory, root) =
        plain_directory(&[("a.txt", "agent a\n"), ("b.txt", "person changed b\n")]);
    let a = root.join("a.txt");
    let b = root.join("b.txt");
    let writes = vec![
        (
            a.clone(),
            "agent a\n".to_owned(),
            Some("baseline a\n".to_owned()),
        ),
        (
            b.clone(),
            "agent b\n".to_owned(),
            Some("baseline b\n".to_owned()),
        ),
    ];
    let hooks = WriteHooks {
        after_read: append_through_open_descriptor(&a, "HUMAN\n"),
        ..WriteHooks::default()
    };
    let (writes, result) = futures::executor::block_on(write_files(writes, &hooks, &keeper(&root)));
    assert!(result.is_err());
    assert_eq!(fs::read_to_string(&a).expect("read a"), "agent a\nHUMAN\n");
    assert_eq!(
        fs::read_to_string(&b).expect("read b"),
        "person changed b\n"
    );
    // The displaced agent file and the rolled back baseline are both kept, never unlinked.
    assert_eq!(writes.kept.len(), 2);
    assert!(leftovers(&root).is_empty(), "{:?}", leftovers(&root));
}

#[gpui::test]
async fn undoing_a_reject_brings_back_text_written_through_an_old_descriptor(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\nb\nc\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "a\nB\nc\n", cx)
        .await;
    let path = harness.path("a.txt");
    harness.backend.write_hooks.replace(Arc::new(WriteHooks {
        after_read: append_through_open_descriptor(&path, "HUMAN\n"),
        ..WriteHooks::default()
    }));

    let ids: Vec<_> = harness
        .hunks(HunkFilter::Project, cx)
        .iter()
        .map(|hunk| hunk.id)
        .collect();
    let epoch = harness.tracker.update(cx, |tracker, cx| {
        tracker.open_review_epoch(claude.clone(), cx)
    });
    let task = harness
        .tracker
        .update(cx, |tracker, cx| tracker.reject(epoch, &ids, cx));
    task.await.expect("reject");
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nb\nc\n"));

    let kept = harness.backend.ledger.kept_files().expect("kept files");
    let [kept] = kept.as_slice() else {
        panic!("expected one kept file, got {kept:?}");
    };
    assert_eq!(kept.abs_path, path);
    assert_eq!(kept.read, "a\nB\nc\n");
    assert_eq!(
        fs::read_to_string(&kept.kept_path).expect("kept"),
        "a\nB\nc\nHUMAN\n"
    );

    harness
        .backend
        .write_hooks
        .replace(Arc::new(WriteHooks::default()));
    let task = harness
        .tracker
        .update(cx, |tracker, cx| tracker.undo_last(epoch, cx));
    task.await.expect("undo").expect("a decision to undo");
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nB\nc\nHUMAN\n"));
    assert_eq!(
        harness.hunks(HunkFilter::Session(claude.clone()), cx).len(),
        1
    );
}

fn kept_file_events(
    harness: &Harness,
    cx: &mut TestAppContext,
) -> (
    Rc<std::cell::RefCell<Vec<crate::KeptFileIssue>>>,
    gpui::Subscription,
) {
    let events = Rc::new(std::cell::RefCell::new(Vec::new()));
    let subscription = cx.update({
        let events = events.clone();
        |cx| {
            cx.subscribe(&harness.tracker, move |_, event, _| {
                if let crate::ChangeEvent::KeptFileNeedsAttention { issue, .. } = event {
                    events.borrow_mut().push(issue.clone());
                }
            })
        }
    });
    (events, subscription)
}

async fn reject_with_hooks(
    harness: &Harness,
    session: &SessionKey,
    hooks: WriteHooks,
    cx: &mut TestAppContext,
) -> crate::ReviewEpoch {
    harness.backend.write_hooks.replace(Arc::new(hooks));
    let ids: Vec<_> = harness
        .hunks(HunkFilter::Session(session.clone()), cx)
        .iter()
        .map(|hunk| hunk.id)
        .collect();
    let epoch = harness.tracker.update(cx, |tracker, cx| {
        tracker.open_review_epoch(session.clone(), cx)
    });
    let task = harness
        .tracker
        .update(cx, |tracker, cx| tracker.reject(epoch, &ids, cx));
    task.await.expect("reject");
    harness
        .backend
        .write_hooks
        .replace(Arc::new(WriteHooks::default()));
    epoch
}

#[gpui::test]
async fn text_written_through_an_old_descriptor_survives_garbage_collection(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\nb\nc\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let (events, _subscription) = kept_file_events(&harness, cx);
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "a\nB\nc\n", cx)
        .await;
    let path = harness.path("a.txt");
    let hooks = WriteHooks {
        after_read: append_through_open_descriptor(&path, "HUMAN\n"),
        ..WriteHooks::default()
    };
    reject_with_hooks(&harness, &claude, hooks, cx).await;

    let day = 24 * 60 * 60;
    let far_future = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64
        + 365 * day;
    let task = harness.tracker.update(cx, |_, cx| {
        harness
            .backend
            .collect_garbage(far_future, 7 * day, u64::MAX, cx)
    });
    let collected = task.await.expect("collect garbage");
    assert_eq!(collected.needs_attention.len(), 1);
    let kept = &collected.needs_attention[0].1;
    assert_eq!(fs::read_to_string(kept).expect("kept"), "a\nB\nc\nHUMAN\n");
    assert_eq!(
        events.borrow().as_slice(),
        [crate::KeptFileIssue::WrittenAfterDecision]
    );
}

#[gpui::test]
async fn a_kept_file_whose_directory_cannot_be_synced_is_reported_and_undo_still_works(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let (directory, root) = repository(&[("a.txt", "a\nb\nc\n")]);
    let harness = Harness::new(directory, root, cx);
    let claude = session("claude");
    let (events, _subscription) = kept_file_events(&harness, cx);
    harness.begin_turn(&claude, cx).await;
    harness
        .agent_writes(&claude, "a.txt", "a\nB\nc\n", cx)
        .await;
    let hooks = WriteHooks {
        fail_kept_sync: true,
        ..WriteHooks::default()
    };
    let epoch = reject_with_hooks(&harness, &claude, hooks, cx).await;
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nb\nc\n"));
    assert!(matches!(
        events.borrow().as_slice(),
        [crate::KeptFileIssue::NotSynced(_)]
    ));

    // The record names where the file really is: in the shadows directory, not the temporary
    // path it was moved from.
    let kept = harness.backend.ledger.kept_files().expect("kept files");
    let [kept] = kept.as_slice() else {
        panic!("expected one kept file, got {kept:?}");
    };
    assert!(
        kept.kept_path
            .components()
            .any(|part| part.as_os_str() == "shadows")
    );
    assert_eq!(
        fs::read_to_string(&kept.kept_path).expect("kept"),
        "a\nB\nc\n"
    );

    let task = harness
        .tracker
        .update(cx, |tracker, cx| tracker.undo_last(epoch, cx));
    task.await.expect("undo").expect("a decision to undo");
    assert_eq!(harness.read("a.txt").as_deref(), Some("a\nB\nc\n"));
}
