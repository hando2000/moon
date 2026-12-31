//! A whole Studio over temporary directories, for scenario tests.
//!
//! Harnesses come from the caller because this crate may name the adapter plugins only in its own
//! tests; `tests/common/mod.rs` builds the usual pair over `studio_fake_cli`.
//!
//! Everything lives under one temporary directory, so that the fake CLI finds its scripts from the
//! worktree or the scratch directory it runs in.

use std::{
    ffi::OsString,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use agent_spi::Harness;
use futures::executor::block_on;
use gpui::{Entity, TestAppContext};
use serde_json::{Value, json};
use studio_core::{
    board::Board,
    config::Setup,
    model::{AgentRunState, CardAnswer, CardBody, CardState, ProjectId},
    sqlite_store::SqliteStore,
    store::{Layout, Store},
    tools::INSTANCE_VARIABLE,
};
use util::command::new_command;

use crate::engine::{Command, Outside, StudioEngine};

const SCRIPTS_DIRECTORY: &str = "studio-fake-scripts";
const SETTLE_LIMIT: Duration = Duration::from_secs(30);
const POLL: Duration = Duration::from_millis(20);
/// How long nothing may change before an idle Studio counts as settled.
const QUIET: Duration = Duration::from_millis(300);

/// The directories of one Studio, kept across `restart`.
struct Home {
    root: tempfile::TempDir,
    executable: PathBuf,
    harnesses: Vec<Arc<dyn Harness>>,
}

pub struct TestStudio {
    pub engine: Entity<StudioEngine>,
    pub project: ProjectId,
    /// The person's checkout: one commit on `main`, a `package.json` and a passing test command.
    pub repository: PathBuf,
    pub data: PathBuf,
    /// `STUDIO_FAKE_SCRIPT`: `Developer-1.json`, `MainAgent-1.json`, and so on
    pub scripts: PathBuf,
    home: Home,
}

impl TestStudio {
    /// A trusted project whose `CARD-PROJECT` is already confirmed. `executable` answers to
    /// `--studio-tools`.
    pub fn new(
        executable: PathBuf,
        harnesses: Vec<Arc<dyn Harness>>,
        cx: &mut TestAppContext,
    ) -> Self {
        let studio = Self::open(executable, harnesses, true, cx);
        // Through the same command a person uses, so that no test starts from a made-up board.
        let card = studio.engine.read_with(cx, |engine, _| {
            engine
                .board()
                .cards
                .values()
                .find_map(|card| match &card.body {
                    CardBody::Project { guess, .. } if card.state == CardState::Open => {
                        Some((card.id, guess.clone()))
                    }
                    _ => None,
                })
        });
        if let Some((card, setup)) = card {
            let answer = CardAnswer::UseSetup { setup };
            studio.send(Command::AnswerCard { card, answer }, cx);
            cx.run_until_parked();
        }
        studio
    }

    /// The same, before `CARD-PROJECT` and without trust.
    pub fn untouched(
        executable: PathBuf,
        harnesses: Vec<Arc<dyn Harness>>,
        cx: &mut TestAppContext,
    ) -> Self {
        Self::open(executable, harnesses, false, cx)
    }

    fn open(
        executable: PathBuf,
        harnesses: Vec<Arc<dyn Harness>>,
        trusted: bool,
        cx: &mut TestAppContext,
    ) -> Self {
        // Agents and git answer on real threads.
        cx.executor().allow_parking();
        cx.update(|cx| {
            if !cx.has_global::<TokioStarted>() {
                gpui_tokio::init(cx);
                cx.set_global(TokioStarted);
            }
        });
        let home = Home {
            root: tempfile::tempdir().expect("a temporary directory"),
            executable,
            harnesses,
        };
        let root = home.root.path().canonicalize().expect("the temporary root");
        let repository = root.join("repository");
        create_repository(&repository);
        for name in ["data", "temporary", "worktrees", SCRIPTS_DIRECTORY] {
            std::fs::create_dir_all(root.join(name)).expect("a Studio directory");
        }
        let engine = start_engine(&root, &home, cx);
        let task = engine.update(cx, |engine, cx| {
            engine.open_project(repository.clone(), trusted, cx)
        });
        let project = cx
            .foreground_executor()
            .block_test(task)
            .expect("the project opens");
        cx.run_until_parked();
        Self {
            engine,
            project,
            repository,
            data: root.join("data"),
            scripts: root.join(SCRIPTS_DIRECTORY),
            home,
        }
    }

    /// Writes `scripts/<name>.json`, the steps `studio_fake_cli` plays for that agent run.
    pub fn script(&self, name: &str, steps: Value) {
        write_script(&self.scripts, name, steps);
    }

    pub fn send(&self, command: Command, cx: &mut TestAppContext) {
        self.engine
            .update(cx, |engine, cx| engine.send(command, cx));
    }

    /// Until no effect runs and no agent is alive, or a card waits. Panics after 30 seconds with
    /// the board and the last lines of every run log.
    pub async fn settle(&self, cx: &mut TestAppContext) {
        let started = Instant::now();
        let mut last = self.board(cx);
        let mut unchanged_since = Instant::now();
        loop {
            cx.run_until_parked();
            let board = self.board(cx);
            if board != last {
                unchanged_since = Instant::now();
            }
            let waits = board
                .cards
                .values()
                .any(|card| card.state == CardState::Open);
            let busy = board
                .agent_runs
                .values()
                .any(|run| matches!(run.state, AgentRunState::Queued | AgentRunState::Running));
            // Effects are private to the engine: a Board that stays the same stands in for them.
            if unchanged_since.elapsed() >= QUIET
                && (waits || (!busy && self.processes_left() == 0))
            {
                return;
            }
            last = board;
            assert!(
                started.elapsed() < SETTLE_LIMIT,
                "Studio did not settle.\n{last:#?}\n{}",
                run_log_tails(&self.data)
            );
            std::thread::sleep(POLL);
        }
    }

    pub fn board(&self, cx: &TestAppContext) -> Board {
        self.engine
            .read_with(cx, |engine, _| engine.board().clone())
    }

    /// Drops the engine without letting it finish anything, then opens the same directories.
    pub fn restart(self, cx: &mut TestAppContext) -> Self {
        let Self {
            engine,
            project,
            repository,
            data,
            scripts,
            home,
        } = self;
        drop(engine);
        // Dropped entities are released at the next update.
        cx.update(|_| {});
        let root = home.root.path().canonicalize().expect("the temporary root");
        let engine = start_engine(&root, &home, cx);
        Self {
            engine,
            project,
            repository,
            data,
            scripts,
            home,
        }
    }

    /// Runs git in the person's checkout and returns its output.
    pub fn git(&self, arguments: &[&str]) -> String {
        git(&self.repository, arguments)
    }

    /// Processes of this Studio that still run; see `may_be_studios`.
    pub fn processes_left(&self) -> usize {
        let root = self.home.root.path();
        processes_under(&root.canonicalize().expect("the temporary root"))
    }
}

struct TokioStarted;

impl gpui::Global for TokioStarted {}

fn start_engine(root: &Path, home: &Home, cx: &mut TestAppContext) -> Entity<StudioEngine> {
    let layout = Layout::new(&root.join("data"), &root.join("temporary"));
    let setup: Setup = serde_json::from_str(include_str!("../../studio_core/assets/defaults.json"))
        .expect("the default setup");
    let store = open_store(&layout);
    let harnesses = home.harnesses.clone();
    let worktrees = root.join("worktrees");
    let outside = Outside {
        harnesses: Rc::new(move |_| harnesses.clone()),
        executable: home.executable.clone(),
        git: which::which("git").expect("git is installed"),
        worktree_for: Rc::new(move |_, name, _| Ok(worktrees.join(name))),
        unsaved: Rc::new(|_, _| Vec::new()),
        agent_limit: Rc::new(|_| 4),
        unreadable_paths: Vec::new(),
    };
    cx.update(|cx| StudioEngine::start(store, layout, setup, outside, cx))
        .expect("the engine starts")
}

/// WP-101 makes `SqliteStore` a `Store`. Until then there is no database to give the engine, and
/// this function is what has to change: `Arc::new(store)`.
fn open_store(layout: &Layout) -> Arc<dyn Store> {
    match SqliteStore::open(layout) {
        Ok(_) => unimplemented!("SqliteStore does not implement Store yet (WP-101)"),
        Err(error) => panic!("the database does not open: {error:#}"),
    }
}

fn write_script(scripts: &Path, name: &str, steps: Value) {
    std::fs::write(
        scripts.join(format!("{name}.json")),
        json!({ "steps": steps }).to_string(),
    )
    .expect("the script is written");
}

fn create_repository(repository: &Path) {
    std::fs::create_dir_all(repository).expect("the repository directory");
    git(repository, &["init", "--quiet", "--initial-branch=main"]);
    git(repository, &["config", "user.name", "Test Person"]);
    git(repository, &["config", "user.email", "person@example.com"]);
    git(repository, &["config", "commit.gpgsign", "false"]);
    std::fs::write(
        repository.join("package.json"),
        r#"{ "name": "test-app", "scripts": { "test": "node -e \"\"" } }"#,
    )
    .expect("package.json is written");
    git(repository, &["add", "."]);
    git(repository, &["commit", "--quiet", "-m", "Start the app"]);
}

fn git(directory: &Path, arguments: &[&str]) -> String {
    let mut command = new_command("git");
    command.args(arguments).current_dir(directory);
    let output = block_on(command.output()).expect("git runs");
    assert!(
        output.status.success(),
        "git {arguments:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Processes that run in `root` and may belong to its Studio. The engine makes the instance up, so
/// the directory is what tells this Studio's processes from those of a test running beside it.
fn processes_under(root: &Path) -> usize {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};

    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .without_tasks()
            .with_cwd(UpdateKind::Always)
            .with_environ(UpdateKind::Always),
    );
    system
        .processes()
        .values()
        .filter(|process| process.thread_kind().is_none())
        .filter(|process| process.cwd().is_some_and(|cwd| cwd.starts_with(root)))
        .filter(|process| may_be_studios(process.environ()))
        .count()
}

/// macOS with SIP shows no environment for Apple's programs such as `sh` and `git`, and the sandbox
/// marker that `reaper` then relies on is not there for every process. An environment that cannot
/// be read therefore counts, marked or not: a check for leftovers must not miss one.
fn may_be_studios(environment: &[OsString]) -> bool {
    let marker = format!("{INSTANCE_VARIABLE}=");
    environment.is_empty()
        || environment
            .iter()
            .any(|variable| variable.to_string_lossy().starts_with(&marker))
}

fn run_log_tails(data: &Path) -> String {
    let mut tails = String::new();
    let mut directories = vec![data.to_owned()];
    while let Some(directory) = directories.pop() {
        let Ok(entries) = std::fs::read_dir(&directory) else {
            continue;
        };
        for path in entries.flatten().map(|entry| entry.path()) {
            if path.is_dir() {
                directories.push(path);
            } else if path
                .extension()
                .is_some_and(|extension| extension == "jsonl")
            {
                let log = std::fs::read_to_string(&path).unwrap_or_default();
                let lines: Vec<&str> = log.lines().collect();
                let tail = lines.get(lines.len().saturating_sub(20)..).unwrap_or(&[]);
                tails.push_str(&format!("{}:\n{}\n", path.display(), tail.join("\n")));
            }
        }
    }
    tails
}

#[cfg(test)]
mod tests {
    use util::command::Stdio;

    use super::*;

    #[test]
    fn the_checkout_has_one_commit_on_main() {
        let root = tempfile::tempdir().expect("a temporary directory");
        create_repository(root.path());
        assert_eq!(git(root.path(), &["branch", "--show-current"]), "main\n");
        assert_eq!(git(root.path(), &["rev-list", "--count", "HEAD"]), "1\n");
        assert_eq!(git(root.path(), &["status", "--porcelain"]), "");
        assert!(root.path().join("package.json").is_file());
    }

    #[test]
    fn an_unreadable_environment_is_not_taken_for_unmarked() {
        assert!(may_be_studios(&[]));
        assert!(may_be_studios(
            &[format!("{INSTANCE_VARIABLE}=test").into()]
        ));
        assert!(!may_be_studios(&["HOME=/".into()]));
    }

    const SLEEPER: &str = "STUDIO_TEST_SLEEPER";

    /// The program of the unmarked process below: macOS shows the environment of this binary, and
    /// not that of `/bin/sleep`.
    #[test]
    fn helper_sleeper() {
        if std::env::var_os(SLEEPER).is_some() {
            std::thread::sleep(Duration::from_secs(30));
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_marked_processes_in_the_directory_are_counted() {
        let root = tempfile::tempdir().expect("a temporary directory");
        let elsewhere = tempfile::tempdir().expect("a temporary directory");
        let path = root.path().canonicalize().expect("the root");
        let spawn = |directory: &Path, marked: bool| {
            let mut command = new_command("/bin/sleep");
            command.arg("30").current_dir(directory);
            if marked {
                command.env(INSTANCE_VARIABLE, "test");
            } else {
                command.env_clear();
            }
            command.spawn().expect("sleep starts")
        };
        let unmarked = new_command(std::env::current_exe().expect("the test binary"))
            .args(["test_support::tests::helper_sleeper", "--exact", "--quiet"])
            .env(SLEEPER, "1")
            .env_remove(INSTANCE_VARIABLE)
            .current_dir(&path)
            .stdout(Stdio::null())
            .spawn()
            .expect("the test binary starts");
        let mut children = vec![
            unmarked,
            spawn(&path, true),
            spawn(elsewhere.path(), true),
            spawn(elsewhere.path(), false),
        ];
        // A cleared environment reads as empty, so this one is counted without a marker. Not on
        // macOS: its kernel can append strings of its own, which read as variables, so what such a
        // process shows depends on how the system is set up.
        let mut expected = 1;
        if !cfg!(target_os = "macos") {
            children.push(spawn(&path, false));
            expected += 1;
        }
        let counted = processes_under(&path);
        let unmarked_status = children[0].try_status().expect("the unmarked process");
        for child in &mut children {
            child.kill().expect("the process stops");
            block_on(child.status()).expect("the process is reaped");
        }
        assert!(unmarked_status.is_none(), "{unmarked_status:?}");
        assert_eq!(counted, expected);
    }
}
