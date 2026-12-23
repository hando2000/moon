use std::{path::Path, sync::Arc};

use proptest::prelude::*;

use crate::BaselineSource;
use crate::layers::FileLayers;
use crate::ledger::{BlobKey, Ledger, StoredSession};
use crate::review::LayerId;
use crate::review_tests::{Run, step};

fn session(id: &str, started_at: i64) -> StoredSession {
    StoredSession {
        id: id.into(),
        provider: "test".into(),
        label: id.into(),
        started_at,
        ended_at: None,
        end_status: None,
    }
}

/// Stands in for the system trash: moves files into `Trash` under `root`.
fn trash_into(root: &Path) -> impl Fn(&Path) -> anyhow::Result<()> {
    let trash = root.join("Trash");
    move |path: &Path| {
        std::fs::create_dir_all(&trash)?;
        let name = path
            .file_name()
            .ok_or_else(|| anyhow::anyhow!("no file name"))?;
        std::fs::rename(path, trash.join(name))?;
        Ok(())
    }
}

fn hunks_of(file: &FileLayers) -> Vec<(LayerId, Vec<crate::review::ReviewHunk>)> {
    file.layers()
        .iter()
        .map(|layer| (layer.id, layer.review.hunks()))
        .collect()
}

#[test]
fn blobs_round_trip_and_are_stored_once() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Ledger::open(directory.path()).expect("open ledger");
    let first = ledger.store_blob(b"hello\n").expect("store");
    let second = ledger.store_blob(b"hello\n").expect("store again");
    assert_eq!(first, second);
    assert_eq!(ledger.blob(&first).expect("read"), b"hello\n");
    assert!(ledger.blob(&BlobKey("00".repeat(32))).is_err());
}

#[test]
fn a_damaged_blob_is_reported() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Ledger::open(directory.path()).expect("open ledger");
    let key = ledger.store_blob(b"hello\n").expect("store");
    let other = ledger.store_blob(b"other\n").expect("store");
    let path = |key: &BlobKey| {
        directory
            .path()
            .join("blobs")
            .join(&key.0[..2])
            .join(format!("{}.zst", key.0))
    };
    std::fs::copy(path(&other), path(&key)).expect("overwrite blob");
    assert!(ledger.blob(&key).is_err());
}

#[test]
fn sessions_turns_and_layers_survive_reopening() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = Path::new("/project/src/main.rs");
    let (claude, codex) = {
        let ledger = Ledger::open(directory.path()).expect("open ledger");
        ledger
            .record_session(&session("claude", 1))
            .expect("session");
        ledger
            .record_session(&session("codex", 2))
            .expect("session");
        let turn = ledger.begin_turn("claude", 1).expect("turn");
        ledger.end_turn(turn, "done", 3).expect("end turn");
        ledger
            .end_session("claude", "done", 4)
            .expect("end session");
        let claude = ledger
            .add_layer(
                "claude",
                path,
                Some(b"a\nb\n"),
                BaselineSource::PreWrite,
                false,
            )
            .expect("layer");
        let codex = ledger
            .add_layer("codex", path, None, BaselineSource::Unavailable, false)
            .expect("layer");
        let mut file = FileLayers::new("a\nb\n");
        file.agent_write(claude, "a\nB\n");
        file.agent_write(codex, "a\nB\nc\n");
        ledger.save_file(path, &file).expect("save");
        (claude, codex)
    };

    let ledger = Ledger::open(directory.path()).expect("reopen ledger");
    let snapshot = ledger.load().expect("load");
    assert_eq!(
        snapshot
            .sessions
            .iter()
            .map(|session| (session.id.as_str(), session.end_status.as_deref()))
            .collect::<Vec<_>>(),
        [("claude", Some("done")), ("codex", None)]
    );
    ledger.begin_turn("claude", 5).expect("turn");
    assert_eq!(ledger.load().expect("load").sessions[0].ended_at, None);
    let [file] = snapshot.files.as_slice() else {
        panic!("expected one file, got {:?}", snapshot.files);
    };
    assert_eq!(file.abs_path, path);
    assert_eq!(file.layers.current(), "a\nB\nc\n");
    assert_eq!(
        file.layer_info
            .iter()
            .map(|info| (info.id, info.source))
            .collect::<Vec<_>>(),
        [
            (claude, BaselineSource::PreWrite),
            (codex, BaselineSource::Unavailable)
        ]
    );
    assert_eq!(file.layers.hunks(claude).len(), 1);
    assert_eq!(file.layers.hunks(codex).len(), 1);
}

#[test]
fn a_captured_layer_that_was_never_saved_keeps_its_baseline() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = Path::new("/project/new.rs");
    {
        let ledger = Ledger::open(directory.path()).expect("open ledger");
        ledger
            .record_session(&session("claude", 1))
            .expect("session");
        ledger
            .add_layer(
                "claude",
                path,
                Some(b"before\n"),
                BaselineSource::PreWrite,
                false,
            )
            .expect("layer");
    }
    let snapshot = Ledger::open(directory.path())
        .expect("reopen")
        .load()
        .expect("load");
    let [file] = snapshot.files.as_slice() else {
        panic!("expected one file");
    };
    assert!(file.layers.layers().is_empty());
    assert_eq!(file.layers.current(), "before\n");
    assert_eq!(file.unsaved.len(), 1);
    assert_eq!(file.unsaved[0].1.as_deref(), Some("before\n"));
}

#[test]
fn collapsed_layers_leave_the_ledger() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Ledger::open(directory.path()).expect("open ledger");
    let path = Path::new("/project/a.rs");
    ledger
        .record_session(&session("claude", 1))
        .expect("session");
    ledger
        .record_session(&session("codex", 2))
        .expect("session");
    let claude = ledger
        .add_layer(
            "claude",
            path,
            Some(b"a\nb\nc\n"),
            BaselineSource::GitIndex,
            false,
        )
        .expect("layer");
    let codex = ledger
        .add_layer(
            "codex",
            path,
            Some(b"a\nb\nC\n"),
            BaselineSource::GitIndex,
            false,
        )
        .expect("layer");
    let mut file = FileLayers::new("a\nb\nc\n");
    file.agent_write(claude, "a\nb\nC\n");
    file.agent_write(codex, "A\nb\nC\n");
    ledger.save_file(path, &file).expect("save");
    file.accept(claude, &[0]).expect("pending");
    assert_eq!(file.collapse_reviewed(), [claude]);
    ledger.save_file(path, &file).expect("save");

    let snapshot = ledger.load().expect("load");
    assert_eq!(
        snapshot.files[0]
            .layer_info
            .iter()
            .map(|info| info.id)
            .collect::<Vec<_>>(),
        [codex]
    );
    assert_eq!(snapshot.files[0].layers, file);
}

#[test]
fn saving_a_layer_that_was_never_added_fails() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Ledger::open(directory.path()).expect("open ledger");
    let mut file = FileLayers::new("a\n");
    file.agent_write(LayerId(41), "b\n");
    assert!(ledger.save_file(Path::new("/project/a.rs"), &file).is_err());
}

#[test]
fn garbage_collection_keeps_anything_left_to_review() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Arc::new(Ledger::open(directory.path()).expect("open ledger"));
    let day = 24 * 60 * 60;
    let reviewed_path = Path::new("/project/reviewed.rs");
    let pending_path = Path::new("/project/pending.rs");

    ledger
        .record_session(&session("old-reviewed", 0))
        .expect("session");
    ledger
        .record_session(&session("old-pending", 0))
        .expect("session");
    ledger
        .record_session(&session("recent-reviewed", 0))
        .expect("session");
    let reviewed = ledger
        .add_layer(
            "old-reviewed",
            reviewed_path,
            Some(b"x\n"),
            BaselineSource::Shadow,
            false,
        )
        .expect("layer");
    let pending = ledger
        .add_layer(
            "old-pending",
            pending_path,
            Some(b"y\n"),
            BaselineSource::Shadow,
            false,
        )
        .expect("layer");
    let recent = ledger
        .add_layer(
            "recent-reviewed",
            Path::new("/project/recent.rs"),
            Some(b"z\n"),
            BaselineSource::Shadow,
            false,
        )
        .expect("layer");

    let mut file = FileLayers::new("x\n");
    file.agent_write(reviewed, "x2\n");
    file.accept(reviewed, &[0]).expect("pending");
    ledger.save_file(reviewed_path, &file).expect("save");
    let mut file = FileLayers::new("y\n");
    file.agent_write(pending, "y2\n");
    ledger.save_file(pending_path, &file).expect("save");
    let mut file = FileLayers::new("z\n");
    file.agent_write(recent, "z2\n");
    file.reject(recent, &[0]).expect("pending");
    ledger
        .save_file(Path::new("/project/recent.rs"), &file)
        .expect("save");

    ledger
        .end_session("old-reviewed", "done", day)
        .expect("end");
    ledger.end_session("old-pending", "done", day).expect("end");
    ledger
        .end_session("recent-reviewed", "done", 9 * day)
        .expect("end");

    let collected = ledger
        .collect_garbage(10 * day, 7 * day, u64::MAX, &trash_into(directory.path()))
        .expect("collect");
    assert_eq!(collected.sessions, ["old-reviewed"]);
    assert!(collected.blobs > 0);
    let snapshot = ledger.load().expect("load");
    let mut paths: Vec<_> = snapshot
        .files
        .iter()
        .map(|file| file.abs_path.clone())
        .collect();
    paths.sort();
    assert_eq!(
        paths,
        [
            Path::new("/project/pending.rs"),
            Path::new("/project/recent.rs")
        ]
    );

    // Over the size cap, reviewed sessions go whatever their age; pending ones never do.
    let collected = ledger
        .collect_garbage(10 * day, 7 * day, 0, &trash_into(directory.path()))
        .expect("collect");
    assert_eq!(collected.sessions, ["recent-reviewed"]);
    let snapshot = ledger.load().expect("load");
    assert_eq!(snapshot.files.len(), 1);
    assert_eq!(snapshot.files[0].layers.hunks(pending).len(), 1);
}

const CHILD_ROOT: &str = "MOON_AGENT_CHANGES_LEDGER_CHILD";

/// Run by `a_baseline_survives_a_crash_right_after_capture` in a child process.
#[test]
fn capture_then_abort_child() {
    let Some(root) = std::env::var_os(CHILD_ROOT) else {
        return;
    };
    let ledger = Ledger::open(root).expect("open ledger");
    ledger
        .record_session(&session("claude", 1))
        .expect("session");
    ledger
        .add_layer(
            "claude",
            Path::new("/project/main.rs"),
            Some(b"the person's uncommitted text\n"),
            BaselineSource::Shadow,
            false,
        )
        .expect("layer");
    std::process::abort();
}

/// NFR-08: once `add_layer` returns, B survives Moon dying before anything else is written.
#[test]
#[allow(
    clippy::disallowed_methods,
    reason = "the test waits for a child process that must really abort"
)]
fn a_baseline_survives_a_crash_right_after_capture() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let status = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args([
            "--exact",
            "ledger_tests::capture_then_abort_child",
            "--test-threads=1",
        ])
        .env(CHILD_ROOT, directory.path())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .expect("run child");
    assert!(!status.success(), "the child must die, not exit cleanly");

    let snapshot = Ledger::open(directory.path())
        .expect("reopen")
        .load()
        .expect("load");
    let [file] = snapshot.files.as_slice() else {
        panic!("expected one file, got {:?}", snapshot.files);
    };
    assert_eq!(
        file.unsaved[0].1.as_deref(),
        Some("the person's uncommitted text\n")
    );
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 16, ..ProptestConfig::default() })]

    /// I5: reopening the ledger after any sequence of writes, edits and decisions gives back the
    /// same layers and the same hunks.
    #[test]
    fn restart_gives_back_the_same_hunks(steps in prop::collection::vec(step(2), 1..30)) {
        let directory = tempfile::tempdir().expect("temporary directory");
        let path = Path::new("/project/file.rs");
        {
            let ledger = Ledger::open(directory.path()).expect("open ledger");
            for id in ["1", "2"] {
                ledger.record_session(&session(id, 0)).expect("session");
                let layer = ledger
                    .add_layer(id, path, None, BaselineSource::Unavailable, false)
                    .expect("layer");
                prop_assert_eq!(layer.0.to_string(), id);
            }
        }
        let mut run = Run::new();
        for step in &steps {
            run.play(step);
            let ledger = Ledger::open(directory.path()).expect("open ledger");
            ledger.save_file(path, &run.file).expect("save");
        }
        let snapshot = Ledger::open(directory.path())
            .expect("reopen")
            .load()
            .expect("load");
        let file = snapshot
            .files
            .iter()
            .find(|file| file.abs_path == path)
            .expect("the file was saved");
        prop_assert_eq!(&file.layers, &run.file);
        prop_assert_eq!(hunks_of(&file.layers), hunks_of(&run.file));
    }
}

#[test]
fn an_applying_reject_is_finished_when_the_file_already_matches() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let file_path = directory.path().join("a.txt");
    std::fs::write(&file_path, "before\n").expect("file");
    let ledger_root = directory.path().join("ledger");
    {
        let ledger = Ledger::open(&ledger_root).expect("open ledger");
        ledger
            .record_session(&session("claude", 1))
            .expect("session");
        let layer = ledger
            .add_layer(
                "claude",
                &file_path,
                Some(b"before\n"),
                BaselineSource::PreWrite,
                false,
            )
            .expect("layer");
        let mut file = FileLayers::new("before\n");
        file.agent_write(layer, "agent\n");
        ledger.save_file(&file_path, &file).expect("save");
        let mut rejected = file.clone();
        let decision = rejected.reject(layer, &[0]).expect("reject");
        std::fs::write(&file_path, "before\n").expect("rejected text");
        ledger
            .begin_applying(7, "reject", &[(file_path.clone(), decision)], None)
            .expect("begin");
    }

    let snapshot = Ledger::open(&ledger_root)
        .expect("reopen")
        .load()
        .expect("load");
    let saved = snapshot
        .files
        .iter()
        .find(|file| file.abs_path == file_path)
        .expect("file");
    assert_eq!(saved.layers.current(), "before\n");
}

#[test]
fn an_applying_reject_is_dropped_when_the_file_was_not_written() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let file_path = directory.path().join("a.txt");
    std::fs::write(&file_path, "agent\n").expect("file");
    let ledger_root = directory.path().join("ledger");
    {
        let ledger = Ledger::open(&ledger_root).expect("open ledger");
        ledger
            .record_session(&session("claude", 1))
            .expect("session");
        let layer = ledger
            .add_layer(
                "claude",
                &file_path,
                Some(b"before\n"),
                BaselineSource::PreWrite,
                false,
            )
            .expect("layer");
        let mut file = FileLayers::new("before\n");
        file.agent_write(layer, "agent\n");
        ledger.save_file(&file_path, &file).expect("save");
        let mut rejected = file.clone();
        let decision = rejected.reject(layer, &[0]).expect("reject");
        ledger
            .begin_applying(7, "reject", &[(file_path.clone(), decision)], None)
            .expect("begin");
    }

    let snapshot = Ledger::open(&ledger_root)
        .expect("reopen")
        .load()
        .expect("load");
    let saved = snapshot
        .files
        .iter()
        .find(|file| file.abs_path == file_path)
        .expect("file");
    assert_eq!(saved.layers.current(), "agent\n");
    assert_eq!(
        std::fs::read_to_string(&file_path).expect("file"),
        "agent\n"
    );
}

#[test]
fn a_decision_over_many_files_is_saved_whole_or_not_at_all() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let first = Path::new("/project/a.rs");
    let second = Path::new("/project/b.rs");
    let (mut a, mut b) = {
        let ledger = Ledger::open(directory.path()).expect("open ledger");
        ledger
            .record_session(&session("claude", 1))
            .expect("session");
        let mut files = Vec::new();
        for path in [first, second] {
            let layer = ledger
                .add_layer(
                    "claude",
                    path,
                    Some(b"a\nb\n"),
                    BaselineSource::PreWrite,
                    false,
                )
                .expect("layer");
            let mut file = FileLayers::new("a\nb\n");
            file.agent_write(layer, "a\nB\n");
            ledger.save_file(path, &file).expect("save");
            files.push((layer, file));
        }
        let (b, a) = (files.pop().expect("b"), files.pop().expect("a"));
        (a, b)
    };

    let ledger = Ledger::open(directory.path()).expect("reopen ledger");
    a.1.reject(a.0, &[0]).expect("reject a");
    b.1.reject(b.0, &[0]).expect("reject b");
    ledger
        .fail_after_files
        .store(1, std::sync::atomic::Ordering::Relaxed);
    assert!(ledger.save_files(&[(first, &a.1), (second, &b.1)]).is_err());
    drop(ledger);

    let snapshot = Ledger::open(directory.path())
        .expect("reopen after the failed save")
        .load()
        .expect("load");
    assert_eq!(snapshot.files.len(), 2);
    for file in &snapshot.files {
        assert_eq!(
            file.layers.current(),
            "a\nB\n",
            "{}",
            file.abs_path.display()
        );
        assert_eq!(file.layers.layers().len(), 1);
    }
}

#[test]
fn kept_files_go_after_the_retention_period() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Arc::new(Ledger::open(directory.path()).expect("open ledger"));
    let day = 24 * 60 * 60;
    let kept = ledger.kept_directory("test/claude");
    std::fs::create_dir_all(&kept).expect("kept directory");
    let old = kept.join("old");
    let recent = kept.join("recent");
    std::fs::write(&old, "old\n").expect("old");
    std::fs::write(&recent, "recent\n").expect("recent");
    let project = Path::new("/project/a.rs");
    ledger
        .record_kept_file("test/claude", project, &old, "old\n", 0)
        .expect("record old");
    ledger
        .record_kept_file("test/claude", project, &recent, "recent\n", 9 * day)
        .expect("record recent");

    let collected = ledger
        .collect_garbage(10 * day, 7 * day, u64::MAX, &trash_into(directory.path()))
        .expect("collect");
    assert_eq!(collected.kept_files, 1);
    assert!(!old.exists());
    assert!(recent.exists());
    let left = ledger.kept_files().expect("kept files");
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].kept_path, recent);
    assert_eq!(left[0].read, "recent\n");
}

#[test]
fn a_kept_file_written_after_the_decision_is_never_removed() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Arc::new(Ledger::open(directory.path()).expect("open ledger"));
    let day = 24 * 60 * 60;
    let kept = ledger.kept_directory("test/claude");
    std::fs::create_dir_all(&kept).expect("kept directory");
    let grown = kept.join("grown");
    std::fs::write(&grown, "agent\nHUMAN\n").expect("grown");
    ledger
        .record_kept_file(
            "test/claude",
            Path::new("/project/a.rs"),
            &grown,
            "agent\n",
            0,
        )
        .expect("record");

    let collected = ledger
        .collect_garbage(100 * day, 7 * day, u64::MAX, &trash_into(directory.path()))
        .expect("collect");
    assert_eq!(collected.kept_files, 0);
    assert_eq!(collected.needs_attention.len(), 1);
    assert_eq!(collected.needs_attention[0].1, grown);
    assert_eq!(
        collected.needs_attention[0].2,
        crate::KeptFileIssue::WrittenAfterDecision
    );
    assert_eq!(
        std::fs::read_to_string(&grown).expect("kept"),
        "agent\nHUMAN\n"
    );

    let again = ledger
        .collect_garbage(200 * day, 7 * day, 0, &trash_into(directory.path()))
        .expect("collect again");
    assert!(again.needs_attention.is_empty(), "reported once");
    assert!(grown.exists());
    assert!(ledger.kept_files().expect("kept files")[0].needs_attention);
}

#[test]
fn a_recorded_kept_file_expires_by_when_it_was_kept_not_its_modification_time() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Arc::new(Ledger::open(directory.path()).expect("open ledger"));
    let day = 24 * 60 * 60;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    let month_ago = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * day as u64);
    let kept = ledger.kept_directory("test/claude");
    std::fs::create_dir_all(&kept).expect("kept directory");
    let recorded = kept.join("recorded");
    let orphan = kept.join("orphan");
    for path in [&recorded, &orphan] {
        std::fs::write(path, "agent\n").expect("write");
        std::fs::File::options()
            .write(true)
            .open(path)
            .and_then(|file| file.set_modified(month_ago))
            .expect("age the file");
    }
    ledger
        .record_kept_file(
            "test/claude",
            Path::new("/project/a.rs"),
            &recorded,
            "agent\n",
            now,
        )
        .expect("record");

    let collected = ledger
        .collect_garbage(now, 7 * day, u64::MAX, &trash_into(directory.path()))
        .expect("collect");
    assert!(recorded.exists(), "kept today, whatever its mtime says");
    assert!(!orphan.exists(), "nobody recorded it, and it is old");
    assert_eq!(collected.kept_files, 1);
}

#[test]
fn expired_kept_files_go_to_the_trash_and_stay_when_it_refuses() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Arc::new(Ledger::open(directory.path()).expect("open ledger"));
    let day = 24 * 60 * 60;
    let kept = ledger.kept_directory("test/claude");
    std::fs::create_dir_all(&kept).expect("kept directory");
    let first = kept.join("first");
    std::fs::write(&first, "agent\n").expect("first");
    ledger
        .record_kept_file(
            "test/claude",
            Path::new("/project/a.rs"),
            &first,
            "agent\n",
            0,
        )
        .expect("record");

    let refuse = |_: &Path| -> anyhow::Result<()> { anyhow::bail!("trash unavailable") };
    let collected = ledger
        .collect_garbage(100 * day, 7 * day, u64::MAX, &refuse)
        .expect("collect");
    assert!(first.exists(), "kept where it is when the trash refuses");
    assert!(matches!(
        collected.needs_attention.as_slice(),
        [(_, path, crate::KeptFileIssue::TrashFailed(_))] if *path == first
    ));

    let second = kept.join("second");
    std::fs::write(&second, "agent\n").expect("second");
    ledger
        .record_kept_file(
            "test/claude",
            Path::new("/project/b.rs"),
            &second,
            "agent\n",
            0,
        )
        .expect("record");
    let collected = ledger
        .collect_garbage(100 * day, 7 * day, u64::MAX, &trash_into(directory.path()))
        .expect("collect");
    assert_eq!(collected.kept_files, 1);
    assert!(!second.exists());
    assert_eq!(
        std::fs::read_to_string(directory.path().join("Trash").join("second")).expect("trashed"),
        "agent\n"
    );
}

/// The blob of a decision still `applying` is the only copy of its two snapshots. Garbage
/// collection has to leave it in place so `load` can finish or drop the decision.
#[test]
fn garbage_collection_keeps_an_applying_decision_blob() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let file_path = directory.path().join("a.txt");
    std::fs::write(&file_path, "agent\n").expect("file");
    let ledger_root = directory.path().join("ledger");
    let ledger = Arc::new(Ledger::open(&ledger_root).expect("open ledger"));
    ledger
        .record_session(&session("claude", 1))
        .expect("session");
    let layer = ledger
        .add_layer(
            "claude",
            &file_path,
            Some(b"before\n"),
            BaselineSource::PreWrite,
            false,
        )
        .expect("layer");
    let mut file = FileLayers::new("before\n");
    file.agent_write(layer, "agent\n");
    ledger.save_file(&file_path, &file).expect("save");
    let mut rejected = file.clone();
    let decision = rejected.reject(layer, &[0]).expect("reject");
    ledger
        .begin_applying(7, "reject", &[(file_path, decision)], None)
        .expect("begin");

    // The row is still applying: this sweep runs before recovery.
    ledger
        .remove_unreferenced_blobs()
        .expect("sweep while applying");
    let day = 24 * 60 * 60;
    ledger
        .collect_garbage(10 * day, 7 * day, u64::MAX, &trash_into(directory.path()))
        .expect("collect");
    ledger.load().expect("load");
}

/// Garbage collection runs while Moon does, so what looks like the traces of a crash is work in
/// progress.
#[test]
fn garbage_collection_does_not_recover_live_work() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let file_path = directory.path().join("a.txt");
    let other_path = directory.path().join("b.txt");
    // The reject below has written one of its two files.
    std::fs::write(&file_path, "before\n").expect("file");
    std::fs::write(&other_path, "agent\n").expect("file");
    let ledger = Arc::new(Ledger::open(directory.path().join("ledger")).expect("open ledger"));
    ledger
        .record_session(&session("claude", 1))
        .expect("session");
    let mut decided = Vec::new();
    for path in [&file_path, &other_path] {
        let layer = ledger
            .add_layer(
                "claude",
                path,
                Some(b"before\n"),
                BaselineSource::PreWrite,
                false,
            )
            .expect("layer");
        let mut file = FileLayers::new("before\n");
        file.agent_write(layer, "agent\n");
        ledger.save_file(path, &file).expect("save");
        decided.push((path.clone(), file.reject(layer, &[0]).expect("reject")));
    }
    ledger
        .begin_applying(7, "reject", &decided, None)
        .expect("begin");
    let gated = Path::new("/project/gated.txt");
    ledger
        .stop_after_intent
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let baseline = Some(b"before\n".as_slice());
    let source = BaselineSource::PreWrite;
    assert!(
        ledger
            .add_layer("claude", gated, baseline, source, false)
            .is_err()
    );
    ledger
        .stop_after_intent
        .store(false, std::sync::atomic::Ordering::Relaxed);

    ledger
        .collect_garbage(10, 7, u64::MAX, &trash_into(directory.path()))
        .expect("collect");
    assert_eq!(
        std::fs::read_to_string(&other_path).expect("read"),
        "agent\n",
        "the decision writes its own files"
    );
    ledger
        .add_layer("claude", gated, baseline, source, false)
        .expect("the gate goes on");
}

#[test]
fn a_session_that_started_again_is_not_dropped() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Ledger::open(directory.path()).expect("open ledger");
    ledger
        .record_session(&session("claude", 1))
        .expect("session");
    ledger.end_session("claude", "done", 2).expect("end");
    ledger.begin_turn("claude", 3).expect("turn");
    // Chosen while the session was over, dropped when it is not.
    assert!(!ledger.drop_reviewed_session("claude", true).expect("drop"));
    assert_eq!(ledger.load().expect("load").sessions.len(), 1);
}

#[test]
fn layer_ids_are_never_used_twice() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = Path::new("/project/a.txt");
    let add = |ledger: &Ledger| {
        ledger
            .record_session(&session("claude", 1))
            .expect("session");
        let layer = ledger
            .add_layer("claude", path, Some(b"a"), BaselineSource::Shadow, false)
            .expect("layer");
        ledger.end_session("claude", "done", 2).expect("end");
        assert!(ledger.drop_reviewed_session("claude", true).expect("drop"));
        layer
    };
    let ledger = Ledger::open(directory.path()).expect("open ledger");
    let (first, second) = (add(&ledger), add(&ledger));
    drop(ledger);
    let third = add(&Ledger::open(directory.path()).expect("reopen"));
    assert!(first.0 < second.0 && second.0 < third.0);
}

/// A baseline blob is stored before its `file_layers` row. The intent file is what refers to
/// it in that window, so garbage collection must not delete it.
#[test]
fn garbage_collection_keeps_a_baseline_blob_named_only_by_an_intent() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let ledger = Arc::new(Ledger::open(directory.path()).expect("open ledger"));
    ledger
        .record_session(&session("claude", 1))
        .expect("session");
    let path = Path::new("/project/a.txt");
    ledger
        .stop_after_intent
        .store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(
        ledger
            .add_layer(
                "claude",
                path,
                Some(b"before\n"),
                BaselineSource::PreWrite,
                false,
            )
            .is_err()
    );
    ledger
        .stop_after_intent
        .store(false, std::sync::atomic::Ordering::Relaxed);

    ledger
        .remove_unreferenced_blobs()
        .expect("sweep while only the intent names the blob");
    let day = 24 * 60 * 60;
    ledger
        .collect_garbage(10 * day, 7 * day, u64::MAX, &trash_into(directory.path()))
        .expect("collect");
    let snapshot = ledger.load().expect("load");
    let file = snapshot
        .files
        .iter()
        .find(|file| file.abs_path == path)
        .expect("the intent was replayed");
    assert_eq!(file.unsaved.len(), 1);
    assert_eq!(file.unsaved[0].1.as_deref(), Some("before\n"));
}
