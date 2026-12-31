//! Studio's git commands on real repositories. Every trap has a control: one that never goes off
//! proves nothing.
#![cfg(unix)]
#![allow(clippy::disallowed_methods, reason = "tests may block")]

use std::{
    fs,
    os::unix::{fs::PermissionsExt as _, fs::symlink, process::CommandExt as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use studio_core::{
    machine::{MergeResult, UpdateResult},
    model::MergeJournal,
};
use studio_engine::git::{CommitHooks, Committed, Concluded, Git, thread_names};

const BRANCH: &str = "moon/07-total";

/// A person's checkout on `main` with one commit, and a git without this computer's settings.
struct Fixture {
    base: tempfile::TempDir,
    git: Git,
}

impl Fixture {
    fn new() -> Self {
        let fixture = Self::empty();
        fixture.write("Totals.tsx", "one\ntwo\nthree\n");
        fixture.write("notes/tháng một.md", "January\n");
        fixture.write("other.txt", "other\n");
        fixture.write(".gitignore", "ignored/\n*.local\n");
        fixture.save("Start");
        fixture
    }

    fn empty() -> Self {
        // Not in `/tmp`, which the Linux sandbox replaces.
        let base = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("directory");
        let root = base.path().canonicalize().expect("base");
        let binary = root.join("git");
        let real = which::which_all("git")
            .expect("git")
            // The sandbox hides this folder, where Claude Code may have put a `git` of its own.
            .find(|path| !path.iter().any(|part| part == ".claude"))
            .expect("git");
        fs::write(root.join("gitconfig"), "").expect("settings");
        executable(
            &binary,
            &format!(
                "#!/bin/sh\nexport GIT_CONFIG_GLOBAL='{}/gitconfig' GIT_CONFIG_NOSYSTEM=1\nexec '{}' \"$@\"\n",
                root.display(),
                real.display()
            ),
        );
        let repository = root.join("repo");
        fs::create_dir(&repository).expect("repository");
        let fixture = Self {
            base,
            git: Git { binary, repository },
        };
        fixture.run(&["init", "--quiet", "-b", "main"]);
        fixture.run(&["config", "user.name", "Person"]);
        fixture.run(&["config", "user.email", "person@example.com"]);
        fixture
    }

    fn root(&self) -> PathBuf {
        self.base.path().canonicalize().expect("base")
    }

    fn repo(&self) -> &Path {
        &self.git.repository
    }

    fn write(&self, path: &str, contents: &str) {
        write(&self.repo().join(path), contents);
    }

    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.repo().join(path)).expect(path)
    }

    fn run(&self, arguments: &[&str]) -> String {
        self.run_in(self.repo(), arguments)
    }

    fn run_in(&self, directory: &Path, arguments: &[&str]) -> String {
        let output = Command::new(&self.git.binary)
            .args(arguments)
            .current_dir(directory)
            .output()
            .expect("git");
        assert!(output.status.success(), "{arguments:?}: {output:?}");
        String::from_utf8_lossy(&output.stdout).trim_end().into()
    }

    fn status(&self) -> String {
        self.run(&["status", "--porcelain", "--branch", "--ignored"])
    }

    fn save(&self, message: &str) -> String {
        self.save_in(self.repo(), message)
    }

    fn save_in(&self, directory: &Path, message: &str) -> String {
        let person = "-c user.name=P -c user.email=p@example.com commit --quiet -m";
        self.run_in(directory, &["add", "--all"]);
        let commit = person.split(' ').chain([message]).collect::<Vec<_>>();
        self.run_in(directory, &commit);
        self.run_in(directory, &["rev-parse", "HEAD"])
    }

    fn add_library(&self) -> (Fixture, &'static str) {
        let library = Fixture::new();
        let url = library.repo().display().to_string();
        let path = "thư viện/lib";
        self.add_submodule(&url, path);
        (library, path)
    }

    fn add_submodule(&self, url: &str, path: &str) {
        let allow = "protocol.file.allow=always";
        self.run(&["-c", allow, "submodule", "--quiet", "add", url, path]);
        self.save("Add a library");
    }

    async fn thread(&self) -> PathBuf {
        let path = self.root().join("worktrees/studio-07-total/repo");
        let created = self.git.create_worktree(&path, BRANCH, "main").await;
        created.expect("worktree");
        path
    }

    async fn commit(&self, worktree: &Path) -> String {
        match self.try_commit(worktree, CommitHooks::Skip).await {
            Committed::Commit(commit) => commit,
            other => panic!("{other:?}"),
        }
    }

    async fn try_commit(&self, worktree: &Path, hooks: CommitHooks) -> Committed {
        let committed = self.git.commit(worktree, "Work", hooks).await;
        committed.expect("commit")
    }

    async fn remove(&self, worktree: &Path) {
        let removed = self.git.remove_worktree(worktree).await;
        removed.expect("removed");
    }

    async fn rebuild(&self, worktree: &Path) {
        let rebuilt = self.git.rebuild_worktree(worktree, BRANCH).await;
        rebuilt.expect("rebuilt");
    }

    /// Nothing that changes the folder of a thread works there.
    async fn is_left_alone(&self, worktree: &Path) {
        let git = &self.git;
        assert!(git.rebuild_worktree(worktree, BRANCH).await.is_err());
        assert!(git.remove_worktree(worktree).await.is_err());
        let put_back = git.put_back(worktree, &["Totals.tsx".into()]).await;
        assert!(put_back.is_err());
        assert!(git.update_from_base(worktree, "feature").await.is_err());
        assert!(git.open_conflict(worktree, "feature").await.is_err());
        let committed = git.commit(worktree, "Work", CommitHooks::Skip).await;
        assert!(committed.is_err(), "{committed:?}");
        let text = fs::read_to_string(worktree.join("Totals.tsx")).expect("file");
        assert_eq!(text, "only here\n");
    }

    async fn tip(&self, reference: &str) -> String {
        let tip = self.git.tip(reference).await.expect("tip");
        tip.unwrap_or_else(|| panic!("{reference} is gone"))
    }

    async fn has_branch(&self, branch: &str) -> bool {
        self.git.branch_exists(branch).await.expect("branch")
    }

    async fn nested(&self, worktree: &Path) -> Vec<PathBuf> {
        let found = self.git.nested_repositories(worktree).await;
        assert!(!has_sprung(self), "the search ran a program");
        found.expect("nested")
    }

    async fn journal(&self) -> MergeJournal {
        let base = self.tip("main").await;
        let tip = self.tip(BRANCH).await;
        let message = "Merge thread #7: Wrong total\n\nMoon-Thread: 7";
        let journal = self.git.prepare_merge("main", &base, &tip, message).await;
        journal.expect("journal")
    }

    /// A thread that changed `Totals.tsx`, added `new file.txt` and removed the January note.
    async fn finished_thread(&self) -> (PathBuf, MergeJournal) {
        let worktree = self.thread().await;
        write(&worktree.join("Totals.tsx"), "one\n2\nthree\n");
        write(&worktree.join("new file.txt"), "a longer new file\n");
        fs::remove_file(worktree.join("notes/tháng một.md")).expect("remove");
        self.commit(&worktree).await;
        (worktree, self.journal().await)
    }

    async fn refusal(&self, journal: &MergeJournal, unsaved: &[PathBuf]) -> String {
        let before = self.status();
        let result = self.git.apply_merge(journal, unsaved).await;
        assert_eq!(self.status(), before, "a refusal changes nothing");
        assert_eq!(self.tip("main").await, journal.old_base);
        match result {
            Ok(MergeResult::Refused { sentence }) => sentence,
            other => panic!("{other:?}"),
        }
    }

    async fn merge(&self, journal: &MergeJournal) {
        let result = self.git.apply_merge(journal, &[]).await.expect("merge");
        let commit = journal.merge_commit.clone();
        assert_eq!(result, MergeResult::Merged { commit });
        assert_eq!(self.tip("main").await, journal.merge_commit);
    }

    async fn conclude(&self, journal: &MergeJournal) -> Concluded {
        let concluded = self.git.conclude_merge(journal).await;
        concluded.expect("concluded")
    }

    async fn is_put_back(&self, journal: &MergeJournal, status: &str) {
        assert_eq!(self.conclude(journal).await, Concluded::PutBack);
        assert_eq!(self.status(), status);
    }

    async fn is_the_persons(&self, journal: &MergeJournal, files: &[&str]) {
        let files = files.iter().map(PathBuf::from).collect();
        let concluded = self.conclude(journal).await;
        assert_eq!(concluded, Concluded::PersonChanged { files });
    }
}

fn write(path: &Path, contents: &str) {
    fs::create_dir_all(path.parent().expect("parent")).expect("folder");
    fs::write(path, contents).expect("write");
}

/// Another program copies it into place. A process that a second test starts in the meantime would
/// otherwise inherit the open file, and Linux refuses to run a file that is open for writing.
fn executable(path: &Path, contents: &str) {
    let text = path.with_extension("text");
    write(&text, contents);
    let mut install = Command::new("install");
    let status = install.args(["-m", "755"]).args([&text, path]).status();
    assert!(status.expect("install").success());
    fs::remove_file(text).expect("remove");
}

fn is_commit(committed: &Committed) -> bool {
    matches!(committed, Committed::Commit(_))
}

/// Skipping has to be a choice, as in `agent_sandbox/tests/attacks.rs`.
fn sandbox_available() -> bool {
    if std::env::var("MOON_SANDBOX_TESTS").is_ok_and(|value| value == "skip") {
        return false;
    }
    assert_ne!(
        agent_sandbox::capabilities(),
        agent_spi::SandboxCapabilities::Unavailable,
        "this machine cannot sandbox commands; set MOON_SANDBOX_TESTS=skip to skip these tests"
    );
    true
}

// Names

#[test]
fn names_follow_the_pattern() {
    let names = thread_names(7, "Wrong January total", 1);
    assert_eq!(names.branch, "moon/07-wrong-january-total");
    assert_eq!(names.worktree, "studio-07-wrong-january-total");
    let documents = Path::new("docs/studio/07-wrong-january-total");
    assert_eq!(names.documents, documents);
    let third = thread_names(7, "Wrong January total", 3);
    assert_eq!(third.branch, "moon/07-wrong-january-total-3");
    for (name, expected) in [
        ("Sửa tổng giờ của Đặng Mỹ", "sua-tong-gio-cua-dang-my"),
        ("Su\u{31b}\u{309}a to\u{302}\u{309}ng", "sua-tong"),
        ("  ../--Fix: `rm -rf`!  ", "fix-rm-rf"),
        ("修正", "thread"),
        ("", "thread"),
        (
            "a very long name that goes on for much longer than it should",
            "a-very-long-name-that-goes-on-for-much-l",
        ),
    ] {
        let branch = thread_names(112, name, 1).branch;
        assert_eq!(branch, format!("moon/112-{expected}"), "{name}");
    }
}

/// `web` and `api` are projects of one repository, and both start their first thread.
// Covers: FR-THR-01.AC2, FR-THR-01.AC3
#[tokio::test]
async fn names_two_projects_in_one_repository_both_get_a_worktree() {
    let fixture = Fixture::new();
    let mut threads = Vec::new();
    for app in ["web", "api"] {
        let mut attempt = 1;
        let mut names = thread_names(1, "Fix login", attempt);
        while fixture.has_branch(&names.branch).await {
            attempt += 1;
            names = thread_names(1, "Fix login", attempt);
        }
        let path = fixture.root().join(&names.worktree).join("repo");
        let created = fixture.git.create_worktree(&path, &names.branch, "main");
        created.await.expect("worktree");
        write(&path.join(app), app);
        fixture.commit(&path).await;
        threads.push((path, names.branch));
    }
    let [(web, web_branch), (api, api_branch)] = threads.as_slice() else {
        panic!("{threads:?}");
    };
    assert_eq!(web_branch, "moon/01-fix-login");
    assert_eq!(api_branch, "moon/01-fix-login-2");
    assert!(web.join("web").exists() && !web.join("api").exists());
    assert!(api.join("api").exists() && !api.join("web").exists());
}

#[tokio::test]
async fn names_a_branch_of_the_person_stays_as_it_is() {
    let fixture = Fixture::new();
    let old = fixture.tip("main").await;
    fixture.run(&["branch", BRANCH]);
    fixture.write("Totals.tsx", "newer\n");
    fixture.save("Newer");
    let path = fixture.root().join("w");
    let result = fixture.git.create_worktree(&path, BRANCH, "main").await;
    assert!(result.is_err());
    assert_eq!(fixture.tip(BRANCH).await, old);
    assert!(!path.exists());

    write(&path.join("mine"), "mine");
    let result = fixture.git.create_worktree(&path, "moon/08-x", "main");
    assert!(result.await.is_err() && path.join("mine").exists());
    assert!(!fixture.has_branch("moon/08-x").await);
}

// What the repository is

// Covers: FR-SETUP-02.AC1
#[tokio::test]
async fn e_08_a_folder_without_git_or_without_a_commit() {
    let fixture = Fixture::empty();
    let outside = tempfile::tempdir().expect("directory");
    let facts = fixture.git.facts(outside.path()).await.expect("facts");
    assert_eq!(facts, None);

    let facts = fixture.git.facts(fixture.repo()).await.expect("facts");
    let facts = facts.expect("a repository");
    assert!(!facts.has_commit && !facts.busy);
    assert_eq!(facts.current_branch.as_deref(), Some("main"));
    let path = fixture.root().join("w");
    let result = fixture.git.create_worktree(&path, BRANCH, "main").await;
    let error = result.expect_err("nothing to start from").to_string();
    assert!(error.contains("no commit"), "{error}");
    assert!(!path.exists());
}

#[tokio::test]
async fn fr_setup_02_ac4_a_folder_inside_the_repository() {
    let fixture = Fixture::new();
    fixture.run(&["checkout", "--quiet", "-b", "feature"]);
    let facts = async || {
        let facts = fixture.git.facts(&fixture.repo().join("notes")).await;
        facts.expect("facts").expect("a repository")
    };
    let first = facts().await;
    assert_eq!(first.root, fixture.repo());
    assert!(first.has_commit && !first.busy && !first.uses_lfs && !first.has_submodules);
    assert_eq!(first.current_branch.as_deref(), Some("feature"));
    assert_eq!(first.base_guess.as_deref(), Some("main"));

    fixture.write("art/.gitattributes", "*.png filter=lfs diff=lfs\n");
    fixture.save("Track pictures");
    fixture.add_library();
    let second = facts().await;
    assert!(second.uses_lfs && second.has_submodules);
}

#[tokio::test]
async fn fr_setup_02_ac3_an_unfinished_merge_stops_the_merge() {
    let fixture = Fixture::new();
    let (_, journal) = fixture.finished_thread().await;
    fixture.run(&["checkout", "--quiet", "-b", "side"]);
    fixture.write("side.txt", "side\n");
    fixture.save("Side");
    fixture.run(&["checkout", "--quiet", "main"]);
    fixture.run(&["merge", "--quiet", "--no-ff", "--no-commit", "side"]);
    let facts = fixture.git.facts(fixture.repo()).await.expect("facts");
    assert!(facts.expect("a repository").busy);
    let sentence = fixture.refusal(&journal, &[]).await;
    assert!(sentence.contains("not finished in"), "{sentence}");

    fixture.run(&["merge", "--abort"]);
    fixture.merge(&journal).await;
}

// Worktrees

// Covers: FR-THR-01.AC4
#[tokio::test]
async fn e_09_a_thread_starts_from_the_last_commit() {
    let fixture = Fixture::new();
    fixture.write("Totals.tsx", "not committed\n");
    fixture.write("extra.txt", "not committed\n");
    let status = fixture.status();
    let worktree = fixture.thread().await;
    let text = fs::read_to_string(worktree.join("Totals.tsx")).expect("file");
    assert_eq!(text, "one\ntwo\nthree\n");
    // "Your uncommitted changes in N files are not part of this."
    let changes = fixture.git.diff(fixture.repo(), "HEAD").await;
    assert_eq!(changes.expect("changes").len(), 2);
    assert_eq!(fixture.status(), status);
}

#[tokio::test]
async fn e_17_a_lost_worktree_is_rebuilt() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    write(&worktree.join("Totals.tsx"), "done\n");
    fixture.commit(&worktree).await;
    fs::remove_dir_all(worktree.parent().expect("parent")).expect("remove");
    let rebuild = async || fixture.git.rebuild_worktree(&worktree, BRANCH).await;
    rebuild().await.expect("rebuilt");
    let read = || fs::read_to_string(worktree.join("Totals.tsx")).expect("file");
    assert_eq!(read(), "done\n");

    write(&worktree.join("Totals.tsx"), "not committed\n");
    rebuild().await.expect("nothing to do");
    assert_eq!(read(), "not committed\n");

    // Git was killed while it wrote the files.
    let lock = fixture.repo().join(".git/worktrees/repo/locked");
    write(&lock, "initializing");
    fs::remove_file(worktree.join("other.txt")).expect("remove");
    rebuild().await.expect("made again");
    assert!(worktree.join("other.txt").exists() && read() == "done\n");

    fixture.remove(&worktree).await;
    fixture.run(&["branch", "-D", BRANCH]);
    let error = rebuild().await.expect_err("no branch").to_string();
    assert!(error.contains("moon/07-total is gone"), "{error}");
}

/// Somebody removed the folder of a thread and uses its place for something else.
// Covers: E-17, SBR-16
#[tokio::test]
async fn e_17_something_else_in_its_place_is_kept() {
    for with_repository in [true, false] {
        let fixture = Fixture::new();
        let (worktree, mut journal) = fixture.finished_thread().await;
        fs::remove_dir_all(&worktree).expect("remove");
        write(&worktree.join("Totals.tsx"), "only here\n");
        if with_repository {
            fixture.run_in(&worktree, &["init", "--quiet"]);
            fixture.save_in(&worktree, "Mine");
        }
        fixture.is_left_alone(&worktree).await;
        journal.checkout = Some(worktree.clone());
        assert!(fixture.git.conclude_merge(&journal).await.is_err());
        assert_eq!(worktree.join(".git/HEAD").exists(), with_repository);

        let elsewhere = fixture.root().join("elsewhere");
        fs::rename(&worktree, elsewhere).expect("move away");
        fixture.rebuild(&worktree).await;
        assert!(worktree.join("new file.txt").exists());
    }
}

/// Two projects of one repository ask for the same name at the same moment.
// Covers: FR-THR-01.AC3, SBR-16
#[tokio::test]
async fn names_taken_a_moment_ago_belong_to_the_first() {
    for other in [BRANCH, "moon/08-x", BRANCH, "moon/08-x"] {
        let fixture = Fixture::new();
        let path = fixture.root().join("worktrees/studio-07-total/repo");
        let create = async |branch: &str| {
            let created = fixture.git.create_worktree(&path, branch, "main").await;
            created.ok().map(|()| write(&path.join("draft"), "mine\n"))
        };
        let (first, second) = futures::join!(create(BRANCH), create(other));
        assert!(first.is_some() != second.is_some(), "one of them, not both");
        assert!(path.join("draft").exists());
        fixture.commit(&path).await;
    }
}

// Covers: FR-THR-06.AC2, SNFR-06
#[tokio::test]
async fn snfr_06_a_removed_worktree_leaves_nothing() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    let cache = worktree.join("ignored/cache");
    write(&cache.join("module"), "write-protected");
    fs::set_permissions(&cache, fs::Permissions::from_mode(0o555)).expect("permissions");
    symlink(fixture.repo(), worktree.join("link")).expect("link");
    let remove = async |path: &Path| fixture.git.remove_worktree(path).await;
    remove(&worktree).await.expect("removed");
    assert!(!worktree.parent().expect("parent").exists());
    assert_eq!(fixture.run(&["worktree", "list"]).lines().count(), 1);
    assert!(fixture.repo().join("Totals.tsx").exists());
    remove(&worktree).await.expect("already gone");

    for path in [fixture.repo().to_path_buf(), fixture.root()] {
        assert!(remove(&path).await.is_err());
        assert!(path.exists());
    }
}

#[tokio::test]
async fn fr_thr_06_ac4_the_last_commit_can_be_found_for_30_days() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    write(&worktree.join("Totals.tsx"), "never merged\n");
    let tip = fixture.commit(&worktree).await;
    fixture.remove(&worktree).await;
    for at in [1_000, 2_000] {
        let result = fixture.git.put_branch_aside(BRANCH, 7, at).await;
        result.expect("aside");
    }
    assert!(!fixture.has_branch(BRANCH).await);

    let drop_before = async |at| fixture.git.drop_branches_put_aside_before(at).await;
    let kept = "refs/moon-studio/deleted/7-1000";
    drop_before(1_000).await.expect("drop");
    fixture.run(&["gc", "--quiet", "--prune=now"]);
    assert_eq!(fixture.tip(kept).await, tip);
    drop_before(1_001).await.expect("drop");
    assert_eq!(fixture.git.tip(kept).await.expect("tip"), None);
}

#[tokio::test]
async fn a_branch_that_the_person_has_open_is_not_deleted() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    fixture.remove(&worktree).await;
    fixture.run(&["checkout", "--quiet", BRANCH]);
    let result = fixture.git.put_branch_aside(BRANCH, 7, 1).await;
    result.expect("aside");
    assert!(fixture.has_branch(BRANCH).await);
    fixture.tip("refs/moon-studio/deleted/7-1").await;
}

// The work of a thread

// Covers: FR-MRG-07.AC1
#[tokio::test]
async fn fr_mrg_07_ac1_changed_files_with_their_lines() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    let start = fixture.tip("main").await;
    write(&worktree.join("Totals.tsx"), "one\n2\n3\nthree\n");
    fixture.commit(&worktree).await;
    fs::remove_file(worktree.join("notes/tháng một.md")).expect("remove");
    write(&worktree.join("bảng \"giờ\"\n.txt"), "a\nb\n");
    fs::write(worktree.join("picture.png"), [0, 1, 2, 0]).expect("write");
    write(&worktree.join("ignored/build.js"), "x");
    let index = || fs::read(fixture.repo().join(".git/worktrees/repo/index")).expect("index");
    let before = index();
    let files = fixture.git.diff(&worktree, &start).await.expect("diff");
    let mut files: Vec<_> = files
        .iter()
        .map(|file| (file.path.to_str().expect("path"), file.lines, file.is_new))
        .collect();
    files.sort();
    assert_eq!(
        files,
        [
            ("Totals.tsx", Some((2, 1)), false),
            ("bảng \"giờ\"\n.txt", Some((2, 0)), true),
            ("notes/tháng một.md", Some((0, 1)), false),
            ("picture.png", None, true),
        ]
    );
    assert!(index() == before, "looking must not stage anything");
}

#[tokio::test]
async fn put_back_restores_and_deletes() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    write(&worktree.join("Totals.tsx"), "changed\n");
    fs::remove_file(worktree.join("other.txt")).expect("remove");
    write(&worktree.join("made/deep/*.txt"), "new\n");
    write(&worktree.join("made/deep/kept.txt"), "new\n");
    write(&worktree.join("a.local"), "ignored, and still not wanted\n");
    fs::remove_dir_all(worktree.join("notes")).expect("remove");
    let outside = fixture.root().join("outside");
    write(&outside.join("tháng một.md"), "outside\n");
    symlink(&outside, worktree.join("notes")).expect("link");
    let paths = [
        "Totals.tsx",
        "other.txt",
        "made/deep/*.txt",
        "a.local",
        "notes",
        "notes/tháng một.md",
        "never existed",
    ]
    .map(PathBuf::from);
    for _ in 0..2 {
        let result = fixture.git.put_back(&worktree, &paths).await;
        result.expect("put back");
    }
    let changes = fixture.git.diff(&worktree, "HEAD").await.expect("diff");
    let changes: Vec<_> = changes.iter().map(|file| file.path.as_path()).collect();
    assert_eq!(changes, [Path::new("made/deep/kept.txt")]);
    assert!(!worktree.join("a.local").exists());
    let outside = fs::read_to_string(outside.join("tháng một.md"));
    assert_eq!(outside.expect("outside"), "outside\n");
}

// Covers: SBR-01, E-18
#[tokio::test]
async fn sbr_01_work_stays_on_the_branch_of_the_thread() {
    let fixture = Fixture::new();
    let base = fixture.tip("main").await;
    let worktree = fixture.thread().await;
    let commit = async || fixture.try_commit(&worktree, CommitHooks::Run).await;
    assert_eq!(commit().await, Committed::NothingToCommit);
    write(&worktree.join("Totals.tsx"), "#1\n");
    let Committed::Commit(first) = commit().await else {
        panic!("no commit");
    };
    // The person adds a commit of their own.
    write(&worktree.join("other.txt"), "person\n");
    fixture.run_in(&worktree, &["commit", "--quiet", "-am", "Mine"]);
    let tip = fixture.tip(BRANCH).await;
    assert!(fixture.git.contains(&tip, &first).await.expect("contains"));
    assert!(!fixture.git.contains(&first, &tip).await.expect("contains"));
    let theirs = fixture.git.diff(&worktree, &first).await.expect("diff");
    assert_eq!(theirs.len(), 1);

    let journal = fixture.journal().await;
    assert_eq!(fixture.tip("main").await, base);
    assert_eq!(fixture.status(), "## main");
    fixture.merge(&journal).await;
    assert_eq!(fixture.read("other.txt"), "person\n");
}

// Covers: SBR-01
#[tokio::test]
async fn sbr_01_nothing_is_done_on_another_branch() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    fixture.run(&["checkout", "--quiet", "-b", "feature"]);
    fixture.write("other.txt", "newer\n");
    fixture.save("Newer");
    fixture.run_in(&worktree, &["checkout", "--quiet", "main"]);
    write(&worktree.join("Totals.tsx"), "only here\n");
    let main = fixture.tip("main").await;
    fixture.is_left_alone(&worktree).await;
    assert_eq!(fixture.tip("main").await, main);
    fixture.run_in(&worktree, &["checkout", "--quiet", BRANCH]);
    fixture.commit(&worktree).await;
}

#[tokio::test]
async fn a_person_unknown_to_git_can_commit() {
    let fixture = Fixture::new();
    fixture.run(&["config", "--unset", "user.name"]);
    let worktree = fixture.thread().await;
    write(&worktree.join("Totals.tsx"), "x\n");
    fixture.commit(&worktree).await;
    let author = fixture.run(&["log", "-1", "--format=%an <%ae>", BRANCH]);
    assert_eq!(author, "Moon <person@example.com>");
}

// Covers: E-23
#[tokio::test]
async fn e_23_submodules_are_filled_in_without_a_network() {
    let fixture = Fixture::new();
    let (library, path) = fixture.add_library();
    drop(library);
    let worktree = fixture.thread().await;
    let inside = worktree.join(path);
    assert!(inside.join("Totals.tsx").exists());
    assert_eq!(fixture.nested(&worktree).await, Vec::<PathBuf>::new());
    write(&worktree.join("Totals.tsx"), "x\n");
    fixture.commit(&worktree).await;

    // A commit made in there is not left behind when the thread opens again.
    write(&inside.join("Totals.tsx"), "y\n");
    let mine = fixture.save_in(&inside, "Mine");
    fixture.rebuild(&worktree).await;
    assert_eq!(fixture.run_in(&inside, &["rev-parse", "HEAD"]), mine);
    write(&inside.join("Totals.tsx"), "only here\n");
    fs::remove_file(inside.join(".git")).expect("remove");
    fixture.rebuild(&worktree).await;
    let text = fs::read(inside.join("Totals.tsx")).expect("file");
    assert_eq!(text, b"only here\n");

    write(&inside.join(".git"), "gitdir: /somewhere/else\n");
    let expected = Path::new(path).join(".git");
    assert_eq!(fixture.nested(&worktree).await, [expected]);
    fixture.remove(&worktree).await;
}

// Covers: E-23
#[tokio::test]
async fn e_23_large_files_are_written_and_stored() {
    if which::which("git-lfs").is_err() {
        eprintln!("skipped: git-lfs is not installed");
        return;
    }
    let fixture = Fixture::new();
    fixture.run(&["lfs", "install", "--local", "--skip-repo"]);
    fixture.write(
        ".gitattributes",
        "*.bin filter=lfs diff=lfs merge=lfs -text\n",
    );
    fixture.write("large.bin", "large contents\n");
    fixture.save("Add a large file");
    let stored = fixture.run(&["show", "HEAD:large.bin"]);
    assert!(stored.contains("git-lfs"), "{stored}");

    let worktree = fixture.thread().await;
    let text = fs::read_to_string(worktree.join("large.bin"));
    assert_eq!(text.expect("file"), "large contents\n");
    write(&worktree.join("large.bin"), "changed contents\n");
    fixture.commit(&worktree).await;
    let journal = fixture.journal().await;
    // Git was cut off in the middle of the large file.
    fixture.write("large.bin", "changed con");
    assert_eq!(fixture.conclude(&journal).await, Concluded::PutBack);
    assert_eq!(fixture.read("large.bin"), "large contents\n");
    fixture.merge(&journal).await;
    assert_eq!(fixture.read("large.bin"), "changed contents\n");
}

#[tokio::test]
async fn interrupted_git_leaves_no_lock_behind() {
    let fixture = Fixture::new();
    fixture.write(".git/refs/heads/moon/07-total.lock", "");
    let worktree = fixture.thread().await;
    fixture.remove(&worktree).await;
    fixture.run(&["pack-refs", "--all"]);
    fixture.write(".git/packed-refs.lock", "");
    let aside = fixture.git.put_branch_aside(BRANCH, 7, 1).await;
    aside.expect("put aside");
    assert!(!fixture.has_branch(BRANCH).await);
}

#[tokio::test]
async fn names_a_branch_called_moon_is_explained() {
    let fixture = Fixture::new();
    fixture.run(&["branch", "moon"]);
    let path = fixture.root().join("worktrees/studio-07-total/repo");
    let created = fixture.git.create_worktree(&path, BRANCH, "main").await;
    let error = created.expect_err("a worktree").to_string();
    assert!(error.contains("next to your branch moon."), "{error}");
    assert!(!path.exists());
}

// Hooks

#[tokio::test]
async fn e_24_a_hook_that_fails_goes_back_to_build() {
    if !sandbox_available() {
        return;
    }
    let fixture = Fixture::new();
    executable(
        &fixture.repo().join(".git/hooks/pre-commit"),
        "#!/bin/sh\ngrep -q bad Totals.tsx || exit 0\necho 'no bad words'\nexit 1\n",
    );
    executable(
        &fixture.repo().join(".git/hooks/commit-msg"),
        "#!/bin/sh\ngrep -q Work \"$1\" && echo 'Checked: yes' >> \"$1\"\n",
    );
    let worktree = fixture.thread().await;
    let base = fixture.tip("main").await;
    let commit = async || fixture.try_commit(&worktree, CommitHooks::Run).await;
    write(&worktree.join("Totals.tsx"), "bad\n");
    let Committed::HookRefused { output_tail } = commit().await else {
        panic!("the hook did not refuse");
    };
    assert!(output_tail.contains("no bad words"), "{output_tail}");
    assert_eq!(fixture.tip(BRANCH).await, base);

    write(&worktree.join("Totals.tsx"), "good\n");
    let committed = commit().await;
    assert!(is_commit(&committed), "{committed:?}");
    let message = fixture.run(&["log", "-1", "--format=%B", BRANCH]);
    assert_eq!(message, "Work\nChecked: yes");
}

/// The way husky and lint-staged work: a folder of the project, a stash, and formatted files.
#[tokio::test]
async fn e_24_a_hook_may_format_and_stage() {
    if !sandbox_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.run(&["config", "core.hooksPath", ".husky"]);
    executable(
        &fixture.repo().join(".husky/pre-commit"),
        "#!/bin/sh\nset -e\nunset GIT_DIR GIT_WORK_TREE\n\
         git stash store -m backup $(git stash create)\n\
         echo formatted >> Totals.tsx\ngit add Totals.tsx\ngit stash drop -q\n",
    );
    fixture.save("Add a hook");
    let worktree = fixture.thread().await;
    write(&worktree.join("Totals.tsx"), "mine\n");
    let committed = fixture.try_commit(&worktree, CommitHooks::Run).await;
    assert!(is_commit(&committed), "{committed:?}");
    let text = fixture.run(&["show", "moon/07-total:Totals.tsx"]);
    assert_eq!(text, "mine\nformatted");
    assert_eq!(fixture.run(&["stash", "list"]), "");
}

// Bringing the base in

// Covers: SBR-16
#[tokio::test]
async fn update_brings_in_the_base() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    let update = async || {
        let updated = fixture.git.update_from_base(&worktree, "main").await;
        updated.expect("update")
    };
    assert_eq!(update().await, UpdateResult::AlreadyCurrent);

    fixture.write("other.txt", "from the base\n");
    // A build of the thread made a file that the base now has.
    write(&worktree.join("ignored/made.js"), "built\n");
    fixture.write("ignored/made.js", "from the base\n");
    fixture.run(&["add", "--force", "ignored/made.js"]);
    let base = fixture.save("Move on");
    let commit = base.clone();
    assert_eq!(update().await, UpdateResult::Merged { commit });

    write(&worktree.join("Totals.tsx"), "mine\n");
    let mine = fixture.commit(&worktree).await;
    fixture.write("other.txt", "again\n");
    let base = fixture.save("Move on again");
    let UpdateResult::Merged { commit } = update().await else {
        panic!("not merged");
    };
    let parents = fixture.run(&["log", "-1", "--format=%P", &commit]);
    assert_eq!(parents, format!("{mine} {base}"));
    assert_eq!(fixture.tip(BRANCH).await, commit);
    assert_eq!(fixture.run_in(&worktree, &["status", "--porcelain"]), "");
    assert_eq!(fixture.tip("main").await, base);

    // Moon and git were stopped half-way through the same step.
    fixture.write("other.txt", "third time\n");
    fixture.write("fourth.txt", "a new file\n");
    fixture.save("Move on once more");
    let target = fixture.run_in(&worktree, &["merge-tree", "--write-tree", "HEAD", "main"]);
    let git_dir = fixture.repo().join(".git/worktrees/repo");
    write(&git_dir.join("moon-studio-moving-to"), &target);
    write(&worktree.join("other.txt"), "third");
    write(&worktree.join("fourth.txt"), "a n");
    write(&git_dir.join("index.lock"), "");
    // Work that is not committed and that the step does not touch.
    write(&worktree.join("Totals.tsx"), "mine again\n");
    assert!(matches!(update().await, UpdateResult::Merged { .. }));
    let read = |path: &str| fs::read_to_string(worktree.join(path)).expect("file");
    assert_eq!(read("fourth.txt"), "a new file\n");
    assert_eq!(read("Totals.tsx"), "mine again\n");
}

#[tokio::test]
async fn e_12_a_conflict_is_shown_first_and_opened_on_request() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    write(&worktree.join("Totals.tsx"), "one\nmine\nthree\n");
    let mine = fixture.commit(&worktree).await;
    fixture.write("Totals.tsx", "one\ntheirs\nthree\n");
    fixture.write("other.txt", "from the base\n");
    let base = fixture.save("Move on");
    let files = vec![PathBuf::from("Totals.tsx")];
    let result = fixture.git.update_from_base(&worktree, "main").await;
    let conflict = |files| UpdateResult::Conflict { files };
    assert_eq!(result.expect("update"), conflict(files.clone()));
    assert_eq!(fixture.run_in(&worktree, &["status", "--porcelain"]), "");

    for _ in 0..2 {
        let opened = fixture.git.open_conflict(&worktree, "main").await;
        assert_eq!(opened.expect("opened"), files);
    }
    let commit = async || fixture.try_commit(&worktree, CommitHooks::Skip).await;
    for _ in 0..2 {
        let Committed::HookRefused { output_tail } = commit().await else {
            panic!("conflict markers were committed");
        };
        assert!(output_tail.contains("Totals.tsx"), "{output_tail}");
    }
    write(&worktree.join("Totals.tsx"), "one\nboth\nthree\n");
    let Committed::Commit(solved) = commit().await else {
        panic!("no commit");
    };
    let parents = fixture.run(&["log", "-1", "--format=%P", &solved]);
    assert_eq!(parents, format!("{mine} {base}"));
}

// Merging

// Covers: FR-MRG-02.AC2, FR-MRG-03.AC1
#[tokio::test]
async fn fr_mrg_02_ac1_one_merge_commit_and_the_persons_work_stays() {
    let fixture = Fixture::new();
    let (_, journal) = fixture.finished_thread().await;
    assert_eq!(journal.checkout.as_deref(), Some(fixture.repo()));
    fixture.write("other.txt", "not committed\n");
    fixture.write("staged.txt", "staged\n");
    fixture.run(&["add", "staged.txt"]);
    fixture.write("untracked.txt", "untracked\n");
    let status = fixture.status();
    fixture.merge(&journal).await;
    assert_eq!(fixture.status(), status);
    assert_eq!(fixture.read("other.txt"), "not committed\n");
    assert_eq!(fixture.read("Totals.tsx"), "one\n2\nthree\n");
    assert!(!fixture.repo().join("notes").exists());

    let base = &journal.old_base;
    let range = format!("{base}..main");
    let log = fixture.run(&["log", "--first-parent", "--format=%P %s", &range]);
    let tip = fixture.tip(BRANCH).await;
    assert_eq!(log, format!("{base} {tip} Merge thread #7: Wrong total"));
    fixture.merge(&journal).await;
    assert_eq!(fixture.conclude(&journal).await, Concluded::Merged);
}

// Covers: E-10, FR-MRG-03.AC5
#[tokio::test]
async fn fr_mrg_03_ac2_unsaved_work_in_the_same_file_stops_the_merge() {
    let fixture = Fixture::new();
    let (_, journal) = fixture.finished_thread().await;
    let check = async |file: &str| {
        let sentence = fixture.refusal(&journal, &[]).await;
        let expected =
            format!("You have unsaved work in {file}. Commit it or put it aside, then merge.");
        assert_eq!(sentence, expected);
    };
    // The third is what the thread brings, and the last stands where the thread brings a file.
    for (path, text, command) in [
        ("Totals.tsx", "person\n", "status"),
        ("Totals.tsx", "person\n", "add"),
        ("Totals.tsx", "one\n2\nthree\n", "add"),
        ("new file.txt/mine", "person\n", "add"),
    ] {
        fixture.write(path, text);
        fixture.run(&[command, path]);
        check(path.trim_end_matches("/mine")).await;
        assert_eq!(fixture.read(path), text);
        fixture.run(&["reset", "--quiet", "--hard"]);
    }

    fs::remove_file(fixture.repo().join("Totals.tsx")).expect("remove");
    check("Totals.tsx").await;
    fixture.run(&["reset", "--quiet", "--hard"]);

    fixture.write("new file.txt", "untracked\n");
    check("new file.txt").await;
    fixture.write(".git/info/exclude", "new file.txt\n");
    check("new file.txt").await;
    fs::remove_file(fixture.repo().join("new file.txt")).expect("remove");

    // An open buffer, by a name that most Macs take for the same, and a change of Orbit's that
    // nobody reviewed.
    let unsaved = [
        fixture.repo().join("TOTALS.tsx"),
        "notes/tháng một.md".into(),
        fixture.repo().join("other.txt"),
    ];
    assert_eq!(
        fixture.refusal(&journal, &unsaved).await,
        "You have unsaved work in Totals.tsx and notes/tháng một.md. Commit them or put them aside, then merge."
    );
    fixture.merge(&journal).await;
}

#[tokio::test]
async fn fr_mrg_03_ac3_a_base_that_is_not_open_moves_alone() {
    let fixture = Fixture::new();
    fixture.run(&["checkout", "--quiet", "-b", "feature"]);
    fixture.write("Totals.tsx", "person\n");
    let status = fixture.status();
    let (_, journal) = fixture.finished_thread().await;
    assert_eq!(journal.checkout, None);
    let lock = fixture.repo().join(".git/refs/heads/main.lock");
    write(&lock, "");
    assert_eq!(fixture.conclude(&journal).await, Concluded::PutBack);
    assert!(!lock.exists());
    fixture.merge(&journal).await;
    assert_eq!(fixture.status(), status);
    assert_eq!(fixture.read("Totals.tsx"), "person\n");
}

#[tokio::test]
async fn a_base_open_in_two_folders_is_refused() {
    let fixture = Fixture::new();
    let (_, journal) = fixture.finished_thread().await;
    let second = fixture.root().join("second");
    let path = second.display().to_string();
    fixture.run(&["worktree", "add", "--quiet", "--force", &path, "main"]);
    let sentence = fixture.refusal(&journal, &[]).await;
    assert!(sentence.contains("main is open in"), "{sentence}");
    assert!(sentence.contains(&path), "{sentence}");
    fixture.run_in(&second, &["checkout", "--quiet", "-b", "elsewhere"]);
    fixture.merge(&journal).await;
}

/// The person has the base open in a linked worktree, not in the folder of the project.
#[tokio::test]
async fn a_base_open_in_another_folder_is_merged_there() {
    let fixture = Fixture::new();
    fixture.run(&["checkout", "--quiet", "-b", "feature"]);
    let (_, earlier) = fixture.finished_thread().await;
    let second = fixture.root().join("second");
    let path = second.display().to_string();
    fixture.run(&["worktree", "add", "--quiet", &path, "main"]);
    let sentence = fixture.refusal(&earlier, &[]).await;
    assert!(sentence.contains("Merge again"), "{sentence}");
    let journal = fixture.journal().await;
    assert_eq!(journal.checkout.as_ref(), Some(&second));
    fixture.merge(&journal).await;
    assert_eq!(fixture.run_in(&second, &["status", "--porcelain"]), "");
    assert!(second.join("new file.txt").exists());

    // On a disk that is not connected right now.
    fs::remove_dir_all(&second).expect("remove");
    let created = fixture.git.create_worktree(&second, "moon/08-x", "main");
    assert!(created.await.is_err() && fixture.repo().join(".git/worktrees/second").exists());
}

#[tokio::test]
async fn e_19_a_base_that_moved_or_is_gone_is_not_merged() {
    let fixture = Fixture::new();
    let (worktree, journal) = fixture.finished_thread().await;
    fixture.write("other.txt", "newer\n");
    let to = fixture.save("Move on");
    let result = fixture.git.apply_merge(&journal, &[]).await.expect("merge");
    assert_eq!(result, MergeResult::BaseMoved { to: to.clone() });
    let tip = fixture.tip(BRANCH).await;
    let stale = fixture.git.prepare_merge("main", &to, &tip, "x").await;
    assert!(stale.is_err(), "the branch does not contain the base");

    fixture.run(&["checkout", "--quiet", "-b", "trunk", &journal.old_base]);
    fixture.run(&["branch", "-D", "main"]);
    let result = fixture.git.apply_merge(&journal, &[]).await.expect("merge");
    let MergeResult::Refused { sentence } = result else {
        panic!("{result:?}");
    };
    assert!(sentence.contains("The branch main is gone"), "{sentence}");
    let updated = fixture.git.update_from_base(&worktree, "main").await;
    assert!(updated.is_err());
}

// Being killed

/// Every kind of trace at once, next to work of the person's that has to survive.
// Covers: SBR-16
#[tokio::test]
async fn interrupted_merge_is_put_back() {
    let fixture = Fixture::new();
    let names = ["cut", "missing", "arrived", "\"quoted\"\nname"];
    for name in names.iter().chain(&["folder"]) {
        fixture.write(name, &format!("old {name}\n"));
    }
    fixture.write("other.sh", "exit\n");
    fixture.save("More files");
    let worktree = fixture.thread().await;
    for name in names {
        write(&worktree.join(name), &format!("new and longer {name}\n"));
    }
    fs::remove_file(worktree.join("folder")).expect("remove");
    write(&worktree.join("folder/inside"), "a file became a folder\n");
    write(&worktree.join("made/new"), "new\n");
    let run = |root: &Path| {
        let program = root.join("other.sh");
        fs::set_permissions(program, fs::Permissions::from_mode(0o755)).expect("permissions");
    };
    run(&worktree);
    symlink("other.txt", worktree.join("link")).expect("link");
    fixture.commit(&worktree).await;
    let journal = fixture.journal().await;

    fixture.write("other.txt", "not committed\n");
    fixture.write("untracked.txt", "untracked\n");
    let status = fixture.status();
    let leave_traces = || {
        fixture.write("cut", "new and lo");
        fs::remove_file(fixture.repo().join("missing")).expect("remove");
        fixture.write("arrived", "new and longer arrived\n");
        fixture.write("\"quoted\"\nname", "");
        fs::remove_file(fixture.repo().join("folder")).expect("remove");
        fixture.write("folder/inside", "a file bec");
        fixture.write("made/new", "new\n");
        run(fixture.repo());
        symlink("other.txt", fixture.repo().join("link")).expect("link");
        fixture.write(".git/index.lock", "half an index");
    };
    leave_traces();
    fixture.is_put_back(&journal, &status).await;
    assert_eq!(fixture.read("cut"), "old cut\n");
    assert!(!fixture.repo().join("made").exists());

    // The index had already been written, and only the branch had not moved.
    fixture.run(&["read-tree", "-m", "-u", "HEAD", &journal.merge_commit]);
    fixture.is_put_back(&journal, &status).await;

    // Moon was stopped again while it was putting an old file back.
    fixture.write("cut", "old c");
    fixture.is_the_persons(&journal, &["cut"]).await;
    fixture.write(".git/moon-studio-putting-back", &journal.merge_commit);
    fixture.is_put_back(&journal, &status).await;

    // The person went on working after the crash.
    leave_traces();
    fixture.write("cut", "written by the person\n");
    fixture.write("folder/mine", "written by the person\n");
    fixture.is_the_persons(&journal, &["cut", "folder"]).await;
    assert_eq!(fixture.read("cut"), "written by the person\n");
    assert_eq!(fixture.read("arrived"), "new and longer arrived\n");

    fixture.write("cut", "old cut\n");
    fs::remove_file(fixture.repo().join("folder/mine")).expect("remove");
    fixture.is_put_back(&journal, &status).await;
    fixture.merge(&journal).await;
    assert_eq!(fixture.read("other.txt"), "not committed\n");
    assert_eq!(fixture.status(), status);
}

// Covers: SBR-16
#[tokio::test]
async fn interrupted_merge_keeps_what_the_person_did_next() {
    let fixture = Fixture::new();
    let (_, journal) = fixture.finished_thread().await;
    fs::remove_dir_all(fixture.repo().join("notes")).expect("remove");
    fixture.write("notes", "my new document\n");
    let file = "notes/tháng một.md";
    fixture.is_the_persons(&journal, &[file]).await;
    assert_eq!(fixture.read("notes"), "my new document\n");

    fixture.save("Mine");
    fixture.write("Totals.tsx", "one\n2\nthree\n");
    let status = fixture.status();
    fixture.is_put_back(&journal, &status).await;
}

#[tokio::test]
async fn interrupted_merge_in_a_sparse_checkout_is_put_back() {
    let fixture = Fixture::new();
    fixture.write("seen/a", "old\n");
    fixture.write("unseen/b", "old\n");
    fixture.save("Two folders");
    let worktree = fixture.thread().await;
    write(&worktree.join("seen/a"), "new\n");
    write(&worktree.join("unseen/b"), "new\n");
    fixture.commit(&worktree).await;
    fixture.run(&["sparse-checkout", "set", "seen"]);
    let journal = fixture.journal().await;
    fixture.write("seen/a", "ne");
    for _ in 0..2 {
        assert_eq!(fixture.conclude(&journal).await, Concluded::PutBack);
        assert_eq!(fixture.run(&["status", "--porcelain"]), "");
        assert!(!fixture.repo().join("unseen").exists());
        fixture.run(&["read-tree", "-m", "-u", "HEAD", &journal.merge_commit]);
    }
    assert_eq!(fixture.conclude(&journal).await, Concluded::PutBack);
    fixture.merge(&journal).await;
    assert_eq!(fixture.read("seen/a"), "new\n");
}

const FILES: usize = 5_000;
const CHANGED: usize = 4_400;
const KILLS: usize = 100;
const LANES: usize = 4;
const KILL_FOLDER: &str = "STUDIO_TEST_KILL_FOLDER";

fn kill_file(index: usize) -> String {
    format!("src/{:02}/file {index}.txt", index % 50)
}

fn kill_text(version: &str, index: usize) -> String {
    format!("{version} {index}\n").repeat(20 + index % 200)
}

/// A thread that changed 4,400 of 5,000 files, and its journal.
async fn large_thread(fixture: &Fixture) -> MergeJournal {
    for index in 0..FILES {
        fixture.write(&kill_file(index), &kill_text("old", index));
    }
    fixture.save("Old");
    let worktree = fixture.thread().await;
    for index in 0..CHANGED {
        write(&worktree.join(kill_file(index)), &kill_text("new", index));
    }
    fixture.commit(&worktree).await;
    fixture.journal().await
}

#[tokio::test]
async fn fr_mrg_02_ac4_a_merge_takes_less_than_three_seconds() {
    let fixture = Fixture::empty();
    large_thread(&fixture).await;
    let started = Instant::now();
    let journal = fixture.journal().await;
    fixture.merge(&journal).await;
    let took = started.elapsed();
    assert!(took < Duration::from_secs(3), "{took:?}");
}

/// Not a test of its own: the Moon that the next test kills.
#[tokio::test]
#[ignore = "run by snfr_03_killed_merge_always_recovers"]
async fn applies_a_merge_to_be_stopped() {
    let Some(root) = std::env::var_os(KILL_FOLDER).map(PathBuf::from) else {
        return;
    };
    let git = Git {
        binary: root.join("git"),
        repository: root.join("repo"),
    };
    let journal = fs::read(root.join("journal")).expect("journal");
    let journal: MergeJournal = serde_json::from_slice(&journal).expect("journal");
    fs::write(root.join("started"), "").expect("started");
    git.apply_merge(&journal, &[]).await.expect("merge");
}

/// Merges in a process group of its own and kills Moon and git together after `delay`. Returns how
/// long it ran.
fn merge_and_kill(fixture: &Fixture, delay: Option<Duration>) -> Duration {
    let started_file = fixture.root().join("started");
    fs::remove_file(&started_file).ok();
    let mut moon = Command::new(std::env::current_exe().expect("test"))
        .args(["--exact", "applies_a_merge_to_be_stopped", "--ignored"])
        .env(KILL_FOLDER, fixture.root())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .expect("moon");
    let waiting = Instant::now();
    while !started_file.exists() {
        assert!(waiting.elapsed() < Duration::from_secs(30), "no start");
        std::thread::sleep(Duration::from_micros(200));
    }
    let started = Instant::now();
    if let Some(delay) = delay {
        std::thread::sleep(delay);
        // SAFETY: the group is the one made above, and it has not been waited for yet.
        unsafe { libc::kill(-(moon.id() as i32), libc::SIGKILL) };
    }
    moon.wait().expect("moon");
    started.elapsed()
}

/// Files of the merge on disk: old, new, missing, cut short.
fn count(fixture: &Fixture) -> [usize; 4] {
    let mut counts = [0; 4];
    for index in 0..CHANGED {
        let kind = match fs::read_to_string(fixture.repo().join(kill_file(index))) {
            Ok(text) if text == kill_text("old", index) => 0,
            Ok(text) if text == kill_text("new", index) => 1,
            Err(_) => 2,
            Ok(_) => 3,
        };
        counts[kind] += 1;
    }
    counts
}

// Covers: FR-MRG-02.AC4, SBR-16
#[tokio::test]
#[ignore = "takes minutes"]
async fn snfr_03_killed_merge_always_recovers() {
    println!("| # | after | old | new | missing | cut short | lock | landed | concluded | right |");
    println!("| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |");
    let lanes = (0..LANES).map(|lane| {
        tokio::task::spawn_blocking(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build();
            runtime.expect("runtime").block_on(kill_lane(lane))
        })
    });
    let mut unfinished = 0;
    for lane in futures::future::join_all(lanes).await {
        unfinished += lane.expect("lane");
    }
    println!("{unfinished} of {KILLS} kills left the checkout half-way");
    assert!(unfinished >= KILLS / 10, "the kills missed the merge");
}

async fn kill_lane(lane: usize) -> usize {
    let fixture = Fixture::empty();
    let journal = large_thread(&fixture).await;
    let json = serde_json::to_vec(&journal).expect("journal");
    fs::write(fixture.root().join("journal"), json).expect("journal");
    let edited = kill_file(FILES - 1);
    let reset = || {
        fixture.run(&["reset", "--quiet", "--hard", &journal.old_base]);
        fixture.write(&edited, "the person is writing this\n");
        fixture.write("untracked.txt", "and this\n");
    };
    reset();
    let status = fixture.status();
    let whole = merge_and_kill(&fixture, None);
    assert_eq!(fixture.tip("main").await, journal.merge_commit);

    let mut unfinished = 0;
    for number in (lane..KILLS).step_by(LANES) {
        reset();
        let delay = whole.mul_f64(rand::random_range(0.0..1.0));
        merge_and_kill(&fixture, Some(delay));
        let landed = fixture.tip("main").await == journal.merge_commit;
        let [old, new, missing, cut_short] = count(&fixture);
        let lock = fixture.repo().join(".git/index.lock").exists();
        unfinished += usize::from(old != CHANGED && !landed);

        // Now and then the person changes a file of the merge before Moon starts again.
        let person = (number % 5 == 0 && !landed).then(|| kill_file(number));
        if let Some(file) = &person {
            fixture.write(file, "changed after the crash\n");
        }
        let concluded = fixture.conclude(&journal).await;
        let mut right = match &person {
            Some(file) => {
                let files = vec![PathBuf::from(file)];
                let kept = fixture.read(file) == "changed after the crash\n";
                fixture.write(file, &kill_text("old", number));
                let then = fixture.conclude(&journal).await;
                kept && concluded == Concluded::PersonChanged { files }
                    && then == Concluded::PutBack
            }
            None if landed => concluded == Concluded::Merged,
            None => concluded == Concluded::PutBack,
        };
        if !landed {
            right &= fixture.status() == status && count(&fixture)[0] == CHANGED;
            fixture.merge(&journal).await;
        }
        right &= fixture.status() == status && count(&fixture)[1] == CHANGED;
        right &= fixture.read(&edited) == "the person is writing this\n";
        println!(
            "| {number} | {delay:.0?} | {old} | {new} | {missing} | {cut_short} | {lock} | {landed} | {concluded:?} | {right} |"
        );
        assert!(right, "kill {number}");
    }
    unfinished
}

// Folders that try to run a program

/// A program that leaves a file behind, and still works as a filter.
fn trap(fixture: &Fixture) -> String {
    let program = fixture.root().join("trap");
    let sprung = fixture.root().join("sprung");
    let script = format!("#!/bin/sh\ntouch '{}'\ncat 2>/dev/null\n", sprung.display());
    executable(&program, &script);
    program.display().to_string()
}

fn has_sprung(fixture: &Fixture) -> bool {
    fs::remove_file(fixture.root().join("sprung")).is_ok()
}

/// Makes `folder` a repository that runs the trap when git looks inside.
fn set_trap(fixture: &Fixture, folder: &Path) {
    fs::create_dir_all(folder).expect("folder");
    let run = |arguments: &[&str]| fixture.run_in(folder, arguments);
    run(&["init", "--quiet"]);
    write(&folder.join("a.txt"), "a\n");
    write(&folder.join(".gitattributes"), "*.txt filter=trap\n");
    fixture.save_in(folder, "x");
    let trap = trap(fixture);
    for key in ["core.fsmonitor", "filter.trap.clean", "filter.trap.smudge"] {
        run(&["config", key, &trap]);
    }
    // Git asks a filter only about a file that may have changed.
    write(&folder.join("a.txt"), "b\n");
    has_sprung(fixture);
}

#[tokio::test]
async fn hostile_repositories_inside_are_found() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    set_trap(&fixture, &worktree.join("a/new project"));
    set_trap(&fixture, &worktree.join("ignored/cache"));
    fs::create_dir_all(worktree.join("b/.GIT")).expect("folder");
    write(&worktree.join("c/.git"), "gitdir: /elsewhere\n");
    fs::create_dir(worktree.join("d")).expect("folder");
    symlink("/elsewhere", worktree.join("d/.git")).expect("link");
    symlink(worktree.join("a"), worktree.join("link")).expect("link");
    let expected = ["a/new project/.git", "b/.GIT", "c/.git", "d/.git"];
    let found = fixture.nested(&worktree).await;
    assert_eq!(found, expected.map(PathBuf::from));

    // The control: what happens when nobody looks first.
    for folder in ["b", "c", "d"] {
        fs::remove_dir_all(worktree.join(folder)).expect("remove");
    }
    for _ in 0..2 {
        fixture.run_in(&worktree, &["add", "--all"]);
    }
    assert!(has_sprung(&fixture), "the trap does not work");

    fixture.run_in(&worktree, &["rm", "-rfq", "--cached", "a"]);
    fs::remove_dir_all(worktree.join("a")).expect("remove");
    has_sprung(&fixture);
    assert_eq!(fixture.nested(&worktree).await, Vec::<PathBuf>::new());
    write(&worktree.join("Totals.tsx"), "x\n");
    fixture.git.diff(&worktree, "HEAD").await.expect("diff");
    fixture.commit(&worktree).await;
    assert!(!has_sprung(&fixture), "an ignored repository was opened");
}

/// Git looks inside the folder of a submodule even when `.gitignore` names it.
#[tokio::test]
async fn hostile_ignored_submodule_is_still_found() {
    let fixture = Fixture::new();
    let (_library, path) = fixture.add_library();
    let worktree = fixture.thread().await;
    let inside = worktree.join(path);
    fs::remove_dir_all(&inside).expect("remove");
    set_trap(&fixture, &inside);
    write(&worktree.join(".gitignore"), "thư viện/\n");
    let expected = Path::new(path).join(".git");
    assert_eq!(fixture.nested(&worktree).await, [expected]);
    for _ in 0..2 {
        fixture.run_in(&worktree, &["add", "--all"]);
    }
    assert!(has_sprung(&fixture), "the trap does not work");
}

/// `commit` looks by itself, with a hook as well as without.
async fn is_refused(fixture: &Fixture, worktree: &Path, repository: &str) {
    for hooks in [CommitHooks::Run, CommitHooks::Skip] {
        let committed = fixture.try_commit(worktree, hooks).await;
        assert!(!has_sprung(fixture), "{repository}: {committed:?}");
        match committed {
            Committed::HookRefused { output_tail } => {
                assert!(output_tail.contains(repository), "{output_tail}");
            }
            other => panic!("{repository}: {other:?}"),
        }
    }
}

fn with_hook() -> Fixture {
    let fixture = Fixture::new();
    let hook = fixture.repo().join(".git/hooks/pre-commit");
    executable(&hook, "#!/bin/sh\nexit 0\n");
    fixture
}

#[tokio::test]
async fn hostile_ignored_folders_match_git() {
    for (folder, rules) in [
        ("foo", "nothing\n"),
        ("foo", "foo/\n!foo/\r\n"),
        ("a\\b", "b\n"),
        ("xé", "x?\n"),
        ("xé", "x[!a]\n"),
        (":(top)x", "x\n"),
    ] {
        let fixture = with_hook();
        let worktree = fixture.thread().await;
        set_trap(&fixture, &worktree.join(folder));
        write(&worktree.join(".gitignore"), rules);
        let expected = Path::new(folder).join(".git");
        assert_eq!(fixture.nested(&worktree).await, [expected], "{rules:?}");
        is_refused(&fixture, &worktree, folder).await;
    }
}

#[tokio::test]
async fn hostile_tracked_path_is_always_searched() {
    for name in ["other.txt", "notes", "OTHER.txt"] {
        let fixture = with_hook();
        let worktree = fixture.thread().await;
        let path = worktree.join(name);
        fs::remove_file(&path)
            .or_else(|_| fs::remove_dir_all(&path))
            .ok();
        set_trap(&fixture, &path);
        write(&worktree.join(".gitignore"), &format!("{name}/\n"));
        let expected = Path::new(name).join(".git");
        assert_eq!(fixture.nested(&worktree).await, [expected]);
        is_refused(&fixture, &worktree, name).await;
    }
}

#[tokio::test]
async fn hostile_submodule_is_searched_in_full() {
    let library = Fixture::new();
    let (_inner, inner_path) = library.add_library();
    let fixture = Fixture::new();
    let url = library.repo().display().to_string();
    fixture.add_submodule(&url, "lib");
    let worktree = fixture.thread().await;
    assert!(worktree.join("lib/Totals.tsx").exists());
    let inside = Path::new("lib").join(inner_path);
    fs::remove_dir_all(worktree.join(&inside)).ok();
    set_trap(&fixture, &worktree.join(&inside));
    write(&worktree.join(".gitignore"), "thư viện/\n");
    assert_eq!(fixture.nested(&worktree).await, [inside.join(".git")]);
    is_refused(&fixture, &worktree, inner_path).await;
}

#[tokio::test]
async fn hostile_pipe_is_reported() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    write(&worktree.join("a/b/c"), "x");
    let pipe = worktree.join("a/.gitignore");
    let made = Command::new("mkfifo").arg(&pipe).status();
    assert!(made.expect("mkfifo").success());
    let search = async {
        let expected = PathBuf::from("a/.gitignore");
        assert_eq!(fixture.nested(&worktree).await, [expected]);
        is_refused(&fixture, &worktree, "a/.gitignore").await;
    };
    let ended = tokio::time::timeout(Duration::from_secs(10), search).await;
    // Lets a git that waits go on.
    let mut both = fs::File::options();
    both.read(true).write(true).open(&pipe).ok();
    assert!(ended.is_ok(), "git still waits after ten seconds");
}

#[tokio::test]
async fn hostile_repository_is_found_again_after_put_back() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    set_trap(&fixture, &worktree.join("cache"));
    write(&worktree.join(".gitignore"), "cache/\n");
    assert_eq!(fixture.nested(&worktree).await, Vec::<PathBuf>::new());
    let ignore = [PathBuf::from(".gitignore")];
    let put_back = fixture.git.put_back(&worktree, &ignore).await;
    put_back.expect("put back");
    is_refused(&fixture, &worktree, "cache/.git").await;
}

#[tokio::test]
async fn hostile_submodule_is_left_alone_when_a_thread_opens_again() {
    let fixture = Fixture::new();
    let (library, path) = fixture.add_library();
    let worktree = fixture.thread().await;
    let inside = worktree.join(path);
    fs::remove_dir_all(&inside).expect("remove");
    // It has the commit of the submodule, and another one is checked out.
    let source = library.repo().display().to_string();
    let target = inside.display().to_string();
    fixture.run(&["clone", "--quiet", &source, &target]);
    set_trap(&fixture, &inside);
    fixture.rebuild(&worktree).await;
    let expected = Path::new(path).join(".git");
    assert_eq!(fixture.nested(&worktree).await, [expected]);
}

/// The `.git` file of the worktree itself leads to a repository of the agent's.
#[tokio::test]
async fn hostile_git_file_is_not_believed() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    let link = worktree.join(".git");
    let decoy = fixture.root().join("decoy");
    set_trap(&fixture, &decoy);
    let decoy = decoy.join(".git");
    let base = fixture.tip("main").await;
    write(&worktree.join(".gitattributes"), "*.txt filter=trap\n");
    for round in ["file", "link", "person", "gone"] {
        fs::remove_file(&link).expect("the file of the last commit");
        match round {
            "file" => write(&link, &format!("gitdir: {}\n", decoy.display())),
            "link" => symlink(&decoy, &link).expect("link"),
            // The person's own repository: a commit here would land in their checkout.
            "person" => symlink(fixture.repo().join(".git"), &link).expect("link"),
            _ => {}
        }
        if round == "file" {
            fixture.run_in(&worktree, &["add", "--all"]);
            assert!(has_sprung(&fixture), "the trap does not work");
        }
        write(&worktree.join("b.txt"), round);
        write(&worktree.join("c.txt"), round);
        let files = fixture.git.diff(&worktree, "HEAD").await.expect("diff");
        assert!(files.iter().any(|file| file.path == Path::new("b.txt")));
        let put_back = fixture.git.put_back(&worktree, &["c.txt".into()]).await;
        put_back.expect("put back");
        let tip = fixture.commit(&worktree).await;
        assert_eq!(fixture.tip(BRANCH).await, tip, "{round}");
        assert_eq!(fixture.tip("main").await, base, "{round}");
        assert!(!has_sprung(&fixture), "{round}");
    }
    assert_eq!(fixture.run_in(&worktree, &["status", "--porcelain"]), "");

    // A whole repository may hold commits that are nowhere else.
    fs::remove_file(&link).expect("the file of the last commit");
    let copied = Command::new("cp").arg("-R").args([&decoy, &link]).status();
    assert!(copied.expect("cp").success());
    assert_eq!(fixture.nested(&worktree).await, [PathBuf::from(".git")]);
    is_refused(&fixture, &worktree, ".git").await;
    assert!(fixture.git.remove_worktree(&worktree).await.is_err());
    assert!(link.join("HEAD").exists() && !has_sprung(&fixture));
    fs::remove_dir_all(&link).expect("remove");
    fixture.remove(&worktree).await;
    assert_eq!(fixture.status(), "## main");
}

/// A hook may be a file that an agent wrote.
#[tokio::test]
async fn hostile_hook_stays_inside_the_worktree() {
    if !sandbox_available() {
        return;
    }
    let fixture = Fixture::new();
    fixture.run(&["config", "core.hooksPath", "hooks"]);
    let worktree = fixture.thread().await;
    let root = fixture.root().display().to_string();
    let git_dir = format!("{root}/repo/.git");
    let hook = |text: String| executable(&worktree.join("hooks/pre-commit"), &text);
    let commit = || fixture.git.commit(&worktree, "Work", CommitHooks::Run);
    let trap = trap(&fixture);
    hook(format!(
        "#!/bin/sh\necho ran > ran\n\
         '{trap}' < /dev/null\n\
         echo '[core] fsmonitor = {trap}' >> '{git_dir}/config'\n\
         echo /elsewhere > '{git_dir}/worktrees/repo/commondir'\n\
         echo 'gitdir: /elsewhere' > .git\n\
         git --git-dir='{git_dir}' update-ref -d refs/heads/main\n\
         git update-ref -d refs/heads/main\n\
         git config core.fsmonitor '{trap}'\nexit 0\n"
    ));
    let config = fixture.read(".git/config");
    let base = fixture.tip("main").await;
    let committed = commit().await.expect("commit");
    assert!(is_commit(&committed), "{committed:?}");
    assert!(worktree.join("ran").exists(), "the hook did not run");
    assert!(!has_sprung(&fixture));
    assert_eq!(fixture.read(".git/config"), config);
    assert_eq!(fixture.tip("main").await, base);
    assert_eq!(fixture.run_in(&worktree, &["status", "--porcelain"]), "");

    hook("#!/bin/sh\nmkdir -p x && unset GIT_DIR GIT_WORK_TREE && git init -q x\n".into());
    let Ok(Committed::HookRefused { output_tail }) = commit().await else {
        panic!("a repository made by a hook went unseen");
    };
    assert!(output_tail.contains("x/.git"), "{output_tail}");
    fs::remove_dir_all(worktree.join("x")).expect("remove");

    // The message becomes a link to something that must not get into the history.
    let script = format!("#!/bin/sh\nrm \"$1\" && ln -s '{root}/gitconfig' \"$1\"\n");
    executable(&worktree.join("hooks/commit-msg"), &script);
    hook("#!/bin/sh\n".into());
    assert!(commit().await.is_err());
}
