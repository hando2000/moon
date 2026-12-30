//! Studio's git commands on real repositories. Every trap has a control: one that never goes off
//! proves nothing.
#![cfg(unix)]
#![allow(clippy::disallowed_methods, reason = "tests may block")]

use std::{
    fs,
    net::TcpListener,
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
        self.run(&["add", "--all"]);
        self.run(&["commit", "--quiet", "-m", message]);
        self.run(&["rev-parse", "HEAD"])
    }

    fn add_library(&self) -> (Fixture, &'static str) {
        let library = Fixture::new();
        let url = library.repo().display().to_string();
        let path = "thư viện/lib";
        self.run(&[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "--quiet",
            "add",
            &url,
            path,
        ]);
        self.save("Add a library");
        (library, path)
    }

    async fn thread(&self) -> PathBuf {
        let path = self.root().join("worktrees/studio-07-total/repo");
        let created = self.git.create_worktree(&path, BRANCH, "main").await;
        created.expect("worktree");
        path
    }

    async fn commit(&self, worktree: &Path) -> String {
        match self.git.commit(worktree, "Work", CommitHooks::Skip).await {
            Ok(Committed::Commit(commit)) => commit,
            other => panic!("{other:?}"),
        }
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
    let result = fixture
        .git
        .create_worktree(&path, "moon/08-x", "main")
        .await;
    assert!(result.is_err() && path.join("mine").exists());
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

    let removed = fixture.git.remove_worktree(&worktree).await;
    removed.expect("removed");
    fixture.run(&["branch", "-D", BRANCH]);
    let error = rebuild().await.expect_err("no branch").to_string();
    assert!(error.contains("moon/07-total is gone"), "{error}");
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
    let removed = fixture.git.remove_worktree(&worktree).await;
    removed.expect("removed");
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
    let removed = fixture.git.remove_worktree(&worktree).await;
    removed.expect("removed");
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
    let commit = async || {
        let committed = fixture
            .git
            .commit(&worktree, "Work", CommitHooks::Run)
            .await;
        committed.expect("commit")
    };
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

    write(&inside.join(".git"), "gitdir: /somewhere/else\n");
    let expected = Path::new(path).join(".git");
    assert_eq!(fixture.nested(&worktree).await, [expected]);
    let removed = fixture.git.remove_worktree(&worktree).await;
    removed.expect("removed");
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
    let commit = async || {
        let committed = fixture
            .git
            .commit(&worktree, "Work", CommitHooks::Run)
            .await;
        committed.expect("commit")
    };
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
    let committed = fixture.git.commit(&worktree, "Work", CommitHooks::Run);
    let committed = committed.await.expect("commit");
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
    let updated = update().await;
    assert!(
        matches!(updated, UpdateResult::Merged { .. }),
        "{updated:?}"
    );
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
    let conflict = UpdateResult::Conflict {
        files: files.clone(),
    };
    assert_eq!(result.expect("update"), conflict);
    assert_eq!(fixture.run_in(&worktree, &["status", "--porcelain"]), "");

    for _ in 0..2 {
        let opened = fixture.git.open_conflict(&worktree, "main").await;
        assert_eq!(opened.expect("opened"), files);
    }
    let commit = async || {
        let committed = fixture
            .git
            .commit(&worktree, "Solve", CommitHooks::Skip)
            .await;
        committed.expect("commit")
    };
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
    fixture.write("Totals.tsx", "person\n");
    check("Totals.tsx").await;
    fixture.run(&["add", "Totals.tsx"]);
    check("Totals.tsx").await;
    fixture.run(&["reset", "--quiet", "--hard"]);

    fs::remove_file(fixture.repo().join("Totals.tsx")).expect("remove");
    check("Totals.tsx").await;
    fixture.run(&["reset", "--quiet", "--hard"]);

    fixture.write("new file.txt", "untracked\n");
    check("new file.txt").await;
    fixture.write(".git/info/exclude", "new file.txt\n");
    check("new file.txt").await;
    fs::remove_file(fixture.repo().join("new file.txt")).expect("remove");

    // An open buffer, and a change of Orbit's that nobody reviewed.
    let unsaved = [
        fixture.repo().join("Totals.tsx"),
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
    assert_eq!(fixture.conclude(&journal).await, Concluded::PutBack);
    assert_eq!(fixture.status(), status);
    assert_eq!(fixture.read("cut"), "old cut\n");
    assert!(!fixture.repo().join("made").exists());

    // The index had already been written, and only the branch had not moved.
    fixture.run(&["read-tree", "-m", "-u", "HEAD", &journal.merge_commit]);
    assert_eq!(fixture.conclude(&journal).await, Concluded::PutBack);
    assert_eq!(fixture.status(), status);

    // Moon was stopped again while it was putting an old file back.
    fixture.write("cut", "old c");
    let files = vec![PathBuf::from("cut")];
    let concluded = fixture.conclude(&journal).await;
    assert_eq!(concluded, Concluded::PersonChanged { files });
    fixture.write(".git/moon-studio-putting-back", &journal.merge_commit);
    assert_eq!(fixture.conclude(&journal).await, Concluded::PutBack);
    assert_eq!(fixture.status(), status);

    // The person went on working after the crash.
    leave_traces();
    fixture.write("cut", "written by the person\n");
    fixture.write("folder/mine", "written by the person\n");
    let files = vec![PathBuf::from("cut"), PathBuf::from("folder")];
    let concluded = fixture.conclude(&journal).await;
    assert_eq!(concluded, Concluded::PersonChanged { files });
    assert_eq!(fixture.read("cut"), "written by the person\n");
    assert_eq!(fixture.read("arrived"), "new and longer arrived\n");

    fixture.write("cut", "old cut\n");
    fs::remove_file(fixture.repo().join("folder/mine")).expect("remove");
    assert_eq!(fixture.conclude(&journal).await, Concluded::PutBack);
    assert_eq!(fixture.status(), status);
    fixture.merge(&journal).await;
    assert_eq!(fixture.read("other.txt"), "not committed\n");
    assert_eq!(fixture.status(), status);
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
    run(&["add", "--all"]);
    run(&["config", "user.name", "x"]);
    run(&["config", "user.email", "x"]);
    run(&["commit", "--quiet", "-m", "x"]);
    let trap = trap(fixture);
    for key in ["core.fsmonitor", "filter.trap.clean", "filter.trap.smudge"] {
        run(&["config", key, &trap]);
    }
    // Git asks a filter only about a file that may have changed.
    write(&folder.join("a.txt"), "b\n");
    has_sprung(fixture);
}

#[tokio::test]
async fn hostile_repositories_inside_are_found_without_git() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    set_trap(&fixture, &worktree.join("a/new project"));
    set_trap(&fixture, &worktree.join("ignored/cache"));
    fs::create_dir_all(worktree.join("b/.GIT")).expect("folder");
    write(&worktree.join("c/.git"), "gitdir: /elsewhere\n");
    fs::create_dir(worktree.join("d")).expect("folder");
    symlink("/elsewhere", worktree.join("d/.git")).expect("link");
    symlink(worktree.join("a"), worktree.join("link")).expect("link");
    let without_git = Git {
        binary: "/nonexistent/git".into(),
        ..fixture.git.clone()
    };
    let found = without_git.nested_repositories(&worktree).await;
    let expected = ["a/new project/.git", "b/.GIT", "c/.git", "d/.git"];
    assert_eq!(found.expect("found"), expected.map(PathBuf::from));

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
    for round in ["file", "folder", "link", "person", "gone"] {
        fs::remove_file(&link).expect("the file of the last commit");
        match round {
            "file" => write(&link, &format!("gitdir: {}\n", decoy.display())),
            "folder" => {
                let copied = Command::new("cp").arg("-R").args([&decoy, &link]).status();
                assert!(copied.expect("cp").success());
            }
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
    let removed = fixture.git.remove_worktree(&worktree).await;
    removed.expect("removed");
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
    let commit = async || {
        fixture
            .git
            .commit(&worktree, "Work", CommitHooks::Run)
            .await
    };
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

// Filters and merge drivers of the person

fn unsupported(filter: &str) -> String {
    format!(
        "This repository uses the git filter \"{filter}\". Studio can't run it safely yet, so it \
         can't work on these files."
    )
}

async fn commit_error(fixture: &Fixture, worktree: &Path) -> String {
    let committed = fixture.git.commit(worktree, "Work", CommitHooks::Skip);
    committed.await.expect_err("a commit").to_string()
}

#[tokio::test]
async fn programs_filter_stops_the_command() {
    let fixture = Fixture::new();
    executable(&fixture.repo().join("filter.sh"), "#!/bin/sh\ncat\n");
    fixture.save("Add a filter");
    let names = ["plain", "a=b.c"];
    for (name, variable) in names.iter().zip(["clean", "process"]) {
        fixture.run(&[
            "config",
            &format!("filter.{name}.{variable}"),
            "./filter.sh",
        ]);
    }
    let worktree = fixture.thread().await;
    fs::remove_file(worktree.join("filter.sh")).expect("remove");
    symlink(trap(&fixture), worktree.join("filter.sh")).expect("link");
    write(&worktree.join("Totals.tsx"), "changed\n");
    let index = || fs::read(fixture.repo().join(".git/worktrees/repo/index")).expect("index");
    let before = index();
    for name in names {
        write(
            &worktree.join(".gitattributes"),
            &format!("*.tsx filter={name}\n"),
        );
        assert_eq!(commit_error(&fixture, &worktree).await, unsupported(name));
        let diff = fixture.git.diff(&worktree, "HEAD").await;
        assert_eq!(diff.expect_err("a diff").to_string(), unsupported(name));
        assert!(index() == before, "{name}");
        assert!(!has_sprung(&fixture), "{name}");
    }
    write(&worktree.join(".gitattributes"), "*.tsx filter=plain\n");
    fixture.run_in(&worktree, &["add", "--all"]);
    assert!(has_sprung(&fixture), "the trap does not work");

    fixture.write(".gitattributes", "*.tsx filter=a=b.c\n");
    fixture.run(&["-c", "filter.a=b.c.process=", "add", "--all"]);
    fixture.run(&["commit", "--quiet", "-m", "Use it"]);
    let path = fixture.root().join("worktrees/studio-08-new/repo");
    let created = fixture
        .git
        .create_worktree(&path, "moon/08-new", "main")
        .await;
    let error = created.expect_err("a worktree").to_string();
    assert_eq!(error, unsupported("a=b.c"));
    assert!(!path.exists() && !fixture.has_branch("moon/08-new").await);
}

#[tokio::test]
async fn programs_filter_is_noticed_before_files_move() {
    let fixture = Fixture::new();
    let worktree = fixture.thread().await;
    write(&worktree.join("Totals.tsx"), "changed\n");
    write(&worktree.join("notes/tháng một.md"), "changed\n");
    write(
        &worktree.join(".gitattributes"),
        "*.tsx filter=late\n*.md filter=late\n",
    );
    fixture.commit(&worktree).await;
    let journal = fixture.journal().await;
    let filter = trap(&fixture);
    fixture.run(&["config", "filter.late.smudge", &filter]);
    let status = fixture.status();
    let error = fixture.git.apply_merge(&journal, &[]).await;
    assert_eq!(error.expect_err("a merge").to_string(), unsupported("late"));
    assert_eq!(fixture.status(), status);
    assert_eq!(fixture.conclude(&journal).await, Concluded::PutBack);

    fixture.write("other.txt", "from the base\n");
    fixture.save("Move on");
    let error = fixture.git.update_from_base(&worktree, "main").await;
    assert_eq!(
        error.expect_err("an update").to_string(),
        unsupported("late")
    );
    assert_eq!(fixture.run_in(&worktree, &["status", "--porcelain"]), "");
    assert!(!has_sprung(&fixture));
}

#[tokio::test]
async fn programs_unused_filter_changes_nothing() {
    let fixture = Fixture::new();
    let filter = trap(&fixture);
    for variable in ["clean", "smudge", "process"] {
        fixture.run(&["config", &format!("filter.unused.{variable}"), &filter]);
    }
    let (_, journal) = fixture.finished_thread().await;
    fixture.merge(&journal).await;
    assert_eq!(fixture.read("Totals.tsx"), "one\n2\nthree\n");
    assert!(!has_sprung(&fixture));
}

#[tokio::test]
async fn programs_merge_driver_gives_way_to_a_plain_merge() {
    let fixture = Fixture::new();
    let driver = trap(&fixture);
    fixture.run(&["config", "merge.own.driver", &driver]);
    fixture.write(".gitattributes", "*.txt merge=own\n*.bin merge=own\n");
    fixture.write("list.txt", "1\n2\n3\n4\n5\n");
    fixture.write("image.bin", "\0old");
    fixture.save("Add a list");
    let worktree = fixture.thread().await;
    write(&worktree.join("list.txt"), "one\n2\n3\n4\n5\n");
    fixture.commit(&worktree).await;
    fixture.write("list.txt", "1\n2\n3\n4\nfive\n");
    fixture.save("Change the end");
    let result = fixture.git.update_from_base(&worktree, "main").await;
    assert!(
        matches!(result, Ok(UpdateResult::Merged { .. })),
        "{result:?}"
    );
    let list = || fs::read_to_string(worktree.join("list.txt")).expect("list");
    assert_eq!(list(), "one\n2\n3\n4\nfive\n");

    write(&worktree.join("list.txt"), "one\n2\nmine\n4\nfive\n");
    write(&worktree.join("image.bin"), "\0mine");
    fixture.commit(&worktree).await;
    fixture.write("list.txt", "1\n2\ntheirs\n4\nfive\n");
    fixture.write("image.bin", "\0theirs");
    fixture.save("Change the same");
    let files = vec![PathBuf::from("image.bin"), PathBuf::from("list.txt")];
    let result = fixture.git.update_from_base(&worktree, "main").await;
    let conflict = UpdateResult::Conflict {
        files: files.clone(),
    };
    assert_eq!(result.expect("update"), conflict);
    let opened = fixture.git.open_conflict(&worktree, "main").await;
    assert_eq!(opened.expect("opened"), files);
    assert!(list().contains("mine\n=======\ntheirs\n"), "{}", list());
    assert!(!has_sprung(&fixture));

    fixture.run_in(&worktree, &["merge", "--abort"]);
    fixture.run_in(&worktree, &["merge", "--quiet", "main"]);
    assert!(has_sprung(&fixture), "the trap does not work");
}

/// A repository where git-lfs keeps `*.bin`, or `None` when git-lfs is not installed.
fn with_large_files() -> Option<Fixture> {
    if which::which("git-lfs").is_err() {
        eprintln!("skipped: git-lfs is not installed");
        return None;
    }
    let fixture = Fixture::new();
    fixture.run(&["lfs", "install", "--local", "--skip-repo"]);
    fixture.write(".gitattributes", "*.bin filter=lfs -text\n");
    fixture.write("large.bin", "large contents\n");
    fixture.save("Add a large file");
    Some(fixture)
}

#[tokio::test]
async fn programs_lfs_runs_only_as_it_installs_itself() {
    let path = std::env::var("PATH").expect("PATH");
    if !path.starts_with(".:") {
        // The same test in a Moon that looks for programs in the current folder first.
        let status = Command::new(std::env::current_exe().expect("test"))
            .args(["--exact", "programs_lfs_runs_only_as_it_installs_itself"])
            .env("PATH", format!(".:{path}"))
            .status();
        assert!(status.expect("test").success());
        return;
    }
    let Some(fixture) = with_large_files() else {
        return;
    };
    let worktree = fixture.thread().await;
    let trap = trap(&fixture);
    symlink(&trap, worktree.join("git-lfs")).expect("link");
    let change = |contents: &str| write(&worktree.join("large.bin"), contents);
    change("changed\n");
    fixture.commit(&worktree).await;
    let stored = fixture.run(&["show", &format!("{BRANCH}:large.bin")]);
    assert!(stored.contains("git-lfs"), "{stored}");

    for (key, usual) in [
        ("filter.lfs.clean", Some("git-lfs clean -- %f")),
        ("filter.lfs.process", Some("git-lfs filter-process")),
        ("lfs.extension.own.clean", None),
        ("lfs.customtransfer.own.path", None),
    ] {
        fixture.run(&["config", key, &trap]);
        change(key);
        assert_eq!(commit_error(&fixture, &worktree).await, unsupported("lfs"));
        match usual {
            Some(usual) => fixture.run(&["config", key, usual]),
            None => fixture.run(&["config", "--unset", key]),
        };
    }
    fixture.run(&[
        "lfs",
        "install",
        "--local",
        "--skip-repo",
        "--skip-smudge",
        "--force",
    ]);
    fixture.commit(&worktree).await;
    assert!(!has_sprung(&fixture));

    change("control\n");
    let mut control = Command::new(&fixture.git.binary);
    control.args(["add", "--all"]).current_dir(&worktree);
    control.output().expect("git");
    assert!(has_sprung(&fixture), "the trap does not work");
}

#[tokio::test]
async fn programs_lfs_offline_after_the_start() {
    let Some(fixture) = with_large_files() else {
        return;
    };
    let worktree = fixture.thread().await;
    let server = TcpListener::bind("127.0.0.1:0").expect("server");
    let address = server.local_addr().expect("address");
    write(
        &worktree.join(".lfsconfig"),
        &format!("[lfs]\n\turl = http://{address}/\n"),
    );
    let pointer = format!(
        "version https://git-lfs.github.com/spec/v1\noid sha256:{:064}\nsize 5\n",
        7
    );
    write(&worktree.join("elsewhere.bin"), &pointer);
    fixture.commit(&worktree).await;

    for file in ["elsewhere.bin", "large.bin"] {
        write(&worktree.join(file), "changed\n");
    }
    let put_back = async |file: &str| fixture.git.put_back(&worktree, &[file.into()]).await;
    put_back("large.bin").await.expect("put back");
    let text = fs::read_to_string(worktree.join("large.bin"));
    assert_eq!(text.expect("file"), "large contents\n");
    assert_eq!(
        put_back("elsewhere.bin")
            .await
            .expect_err("a file")
            .to_string(),
        "Some large files are not on this computer. Run \"git lfs fetch\", then try again."
    );
    server.set_nonblocking(true).expect("server");
    assert!(server.accept().is_err(), "git-lfs called a server");

    server.set_nonblocking(false).expect("server");
    let mut control = Command::new(&fixture.git.binary)
        .args(["restore", "elsewhere.bin"])
        .current_dir(&worktree)
        .stderr(Stdio::null())
        .spawn()
        .expect("git");
    server.accept().expect("the control calls the server");
    drop(server);
    control.wait().expect("git");
}
