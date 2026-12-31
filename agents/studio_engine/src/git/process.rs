//! How a git command is started, and which folder it works on.

use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use futures::AsyncWriteExt as _;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use util::{
    command::{Command, Stdio, new_command},
    paths::PathExt as _,
};

use super::{Git, SAFE_CONFIG, ownership::is_registered_folder};

/// Keeps a command to itself: nothing goes on in the background after it returns, nothing asks the
/// person for a passphrase, and what it wrote survives a power cut.
const QUIET_CONFIG: [&str; 7] = [
    "gc.auto=0",
    "maintenance.auto=false",
    "rerere.enabled=false",
    "commit.gpgSign=false",
    "core.quotePath=false",
    "core.fsync=committed",
    "core.fsyncMethod=batch",
];

/// Moon may have been started from a hook or from a terminal inside another repository, so nothing
/// else that begins with `GIT_` gets through.
const KEPT_ENVIRONMENT: [&str; 9] = [
    "GIT_AUTHOR_EMAIL",
    "GIT_AUTHOR_NAME",
    "GIT_COMMITTER_EMAIL",
    "GIT_COMMITTER_NAME",
    "GIT_CONFIG_GLOBAL",
    "GIT_CONFIG_NOSYSTEM",
    "GIT_CONFIG_SYSTEM",
    "GIT_EXEC_PATH",
    "GIT_TEMPLATE_DIR",
];

const LOCK_LIMIT: Duration = Duration::from_secs(10);
/// Longer than another program can need between creating a lock and showing up as a process.
const LOCK_AGE: Duration = Duration::from_secs(1);

/// A folder with checked-out files. `git_dir` never comes from the `.git` file inside it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Place {
    pub git_dir: PathBuf,
    pub work_tree: PathBuf,
}

pub(super) struct Invocation {
    command: Command,
    description: String,
    input: Vec<u8>,
}

pub(super) struct Answer {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
    description: String,
}

impl Git {
    /// Git in the person's repository, away from any checked-out files. `words` holds what never
    /// contains a space; `Invocation::args` takes the rest.
    pub(super) fn command(&self, words: &str) -> Result<Invocation> {
        let mut invocation = self.bare_command(&self.repository);
        invocation.command.arg("--git-dir").arg(self.common_dir()?);
        Ok(invocation.args(words.split_whitespace()))
    }

    pub(super) fn command_in(&self, place: &Place, words: &str) -> Invocation {
        let mut invocation = self.bare_command(&place.work_tree);
        invocation.command.arg("--git-dir").arg(&place.git_dir);
        invocation.command.arg("--work-tree").arg(&place.work_tree);
        invocation.args(words.split_whitespace())
    }

    pub(super) async fn run(&self, words: &str) -> Result<Vec<u8>> {
        self.command(words)?.run().await
    }

    pub(super) async fn run_in(&self, place: &Place, words: &str) -> Result<Vec<u8>> {
        self.command_in(place, words).run().await
    }

    pub(super) async fn feed_in(
        &self,
        place: &Place,
        words: &str,
        input: Vec<u8>,
    ) -> Result<Vec<u8>> {
        self.command_in(place, words).input(input).run().await
    }

    /// Lets git find the repository by itself. Only for a folder of the person's.
    pub(super) fn bare_command(&self, directory: &Path) -> Invocation {
        let mut command = new_command(&self.binary);
        for (name, _) in std::env::vars_os() {
            let name = name.to_string_lossy();
            if name.starts_with("GIT_") && !KEPT_ENVIRONMENT.contains(&name.as_ref()) {
                command.env_remove(name.as_ref());
            }
        }
        command
            .current_dir(directory)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", ":")
            .env("GIT_LITERAL_PATHSPECS", "1");
        // Some answers are read from git's messages. Filters still need the person's character set.
        if let Some(locale) = std::env::var_os("LC_ALL") {
            command.env_remove("LC_ALL").env("LANG", locale);
        }
        command.env("LC_MESSAGES", "C");
        for setting in SAFE_CONFIG.iter().chain(&QUIET_CONFIG) {
            command.args(["-c", setting]);
        }
        Invocation {
            command,
            description: "git".into(),
            input: Vec::new(),
        }
    }

    /// The `.git` directory that every worktree of the repository shares.
    pub(super) fn common_dir(&self) -> Result<PathBuf> {
        let git_dir = self.own_git_dir()?;
        match std::fs::read_to_string(git_dir.join("commondir")) {
            Ok(common) => Ok(git_dir.join(common.trim_end()).canonicalize()?),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(git_dir),
            Err(error) => Err(error).context("Cannot read the repository's commondir file"),
        }
    }

    /// Reads the person's own `.git`, which agents cannot write (`RunProfile`).
    fn own_git_dir(&self) -> Result<PathBuf> {
        let link = self.repository.join(".git");
        let context = || format!("Cannot open the git repository {}", link.display());
        if link.is_dir() {
            return link.canonicalize().with_context(context);
        }
        let text = std::fs::read_to_string(&link).with_context(context)?;
        let target = text.strip_prefix("gitdir: ").with_context(context)?;
        self.repository
            .join(target.trim_end())
            .canonicalize()
            .with_context(context)
    }

    /// The registration of a linked worktree, whether or not its folder is still there.
    pub(super) fn registration(&self, path: &Path) -> Result<Option<PathBuf>> {
        let path = real_path(path);
        let entries = match std::fs::read_dir(self.common_dir()?.join("worktrees")) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let git_dir = entry?.path();
            let Ok(link) = std::fs::read(git_dir.join("gitdir")) else {
                continue;
            };
            let link = git_dir.join(PathBuf::try_from_bytes(link.trim_ascii_end())?);
            if link
                .parent()
                .is_some_and(|folder| real_path(folder) == path)
            {
                return Ok(Some(git_dir));
            }
        }
        Ok(None)
    }

    pub(super) fn place(&self, work_tree: &Path) -> Result<Place> {
        let work_tree = work_tree
            .canonicalize()
            .with_context(|| format!("Cannot open {}", work_tree.display()))?;
        let git_dir = if let Some(git_dir) = self.registration(&work_tree)? {
            ensure!(
                is_registered_folder(&git_dir, &work_tree),
                "Something else is at {} now. Move it away, then try again.",
                work_tree.display()
            );
            git_dir
        } else if work_tree == real_path(&self.repository) {
            self.own_git_dir()?
        } else {
            let link = work_tree.join(".git");
            ensure!(
                std::fs::symlink_metadata(&link).is_ok_and(|metadata| metadata.is_dir())
                    && link.canonicalize()? == self.common_dir()?,
                "{} is not a worktree of {}",
                work_tree.display(),
                self.repository.display()
            );
            self.common_dir()?
        };
        Ok(Place { git_dir, work_tree })
    }

    pub(super) fn lock_of(&self, branch: &str) -> Result<PathBuf> {
        Ok(self.common_dir()?.join(format!("refs/heads/{branch}.lock")))
    }

    /// Waits for other git commands in this folder and removes the lock files that a killed one
    /// left behind. `commit` names a command of ours that may have outlived Moon.
    pub(super) async fn settle(
        &self,
        place: &Place,
        branch: Option<&str>,
        commit: Option<&str>,
    ) -> Result<()> {
        let mut locks: Vec<PathBuf> = ["index.lock", "HEAD.lock", "ORIG_HEAD.lock"]
            .map(|name| place.git_dir.join(name))
            .into();
        if let Some(branch) = branch {
            locks.push(self.lock_of(branch)?);
        }
        let mut folders = self.folders().await?;
        folders.insert(0, place.work_tree.clone());
        settle_locks(&locks, &folders, commit).await
    }

    /// Where a git that holds a lock may be running: branches are locked from every folder.
    async fn folders(&self) -> Result<Vec<PathBuf>> {
        let mut folders = vec![real_path(&self.repository), self.common_dir()?];
        folders.extend(
            self.checkouts()
                .await?
                .into_iter()
                .map(|checkout| checkout.path),
        );
        Ok(folders)
    }

    /// The same for a branch that no folder has open.
    pub(super) async fn settle_branch(&self, branch: &str) -> Result<()> {
        let folders = self.folders().await?;
        let packed = self.common_dir()?.join("packed-refs.lock");
        settle_locks(&[self.lock_of(branch)?, packed], &folders, None).await
    }
}

async fn settle_locks(locks: &[PathBuf], folders: &[PathBuf], commit: Option<&str>) -> Result<()> {
    let mut waited = Duration::ZERO;
    loop {
        let held: Vec<_> = locks.iter().filter(|lock| lock.exists()).collect();
        if held.is_empty() && commit.is_none() {
            return Ok(());
        }
        let busy = tokio::task::spawn_blocking({
            let folders = folders.to_vec();
            let commit = commit.map(str::to_string);
            let locked = !held.is_empty();
            move || git_is_running(&folders, commit.as_deref(), locked)
        })
        .await?;
        if !busy && held.iter().all(|lock| is_old(lock)) {
            for lock in held {
                log::info!("Removing {}, left by an interrupted git", lock.display());
                let removed = std::fs::remove_file(lock);
                if lock.exists() {
                    removed?;
                }
            }
            return Ok(());
        }
        if waited >= LOCK_LIMIT {
            let folder = folders.first().map(|folder| folder.display().to_string());
            let folder = folder.unwrap_or_default();
            bail!("Another git command is still running in {folder}");
        }
        let pause = Duration::from_millis(100);
        tokio::time::sleep(pause).await;
        waited += pause;
    }
}

fn is_old(lock: &Path) -> bool {
    std::fs::metadata(lock)
        .and_then(|metadata| metadata.modified())
        .ok()
        // A clock that was set back must not keep a dead lock alive for ever.
        .and_then(|modified| modified.elapsed().ok())
        .is_none_or(|age| age >= LOCK_AGE)
}

fn git_is_running(folders: &[PathBuf], commit: Option<&str>, locked: bool) -> bool {
    /// A pager can keep these open for days, and they never take a lock.
    const READERS: [&str; 5] = ["log", "show", "diff", "blame", "fsmonitor--daemon"];
    let mut system = System::new();
    system.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing()
            .with_cmd(UpdateKind::Always)
            .with_cwd(UpdateKind::Always),
    );
    system.processes().values().any(|process| {
        if process.name() != "git" {
            return false;
        }
        let mentions = |word: &str| process.cmd().iter().any(|argument| argument == word);
        let is_ours = commit.is_some_and(mentions);
        let holds_lock = locked
            && !READERS.iter().any(|reader| mentions(reader))
            && process
                .cwd()
                .is_some_and(|cwd| folders.iter().any(|folder| cwd.starts_with(folder)));
        is_ours || holds_lock
    })
}

/// Also for a path whose last components are gone, as `git worktree` compares them.
pub(super) fn real_path(path: &Path) -> PathBuf {
    path.ancestors()
        .find_map(|ancestor| {
            let real = ancestor.canonicalize().ok()?;
            let rest = path.strip_prefix(ancestor).ok()?;
            Some(if rest.as_os_str().is_empty() {
                real
            } else {
                real.join(rest)
            })
        })
        .unwrap_or_else(|| path.to_path_buf())
}

impl Invocation {
    pub fn args<S: AsRef<OsStr>>(mut self, arguments: impl IntoIterator<Item = S>) -> Self {
        for argument in arguments {
            let argument = argument.as_ref();
            self.description.push(' ');
            self.description.push_str(&argument.to_string_lossy());
            self.command.arg(argument);
        }
        self
    }

    pub fn env(mut self, name: &str, value: impl AsRef<OsStr>) -> Self {
        self.command.env(name, value);
        self
    }

    pub fn input(mut self, input: impl Into<Vec<u8>>) -> Self {
        self.input = input.into();
        self.command.stdin(Stdio::piped());
        self
    }

    /// Whatever the exit code is. Dropping the future does not stop git: half a command is worse
    /// than one nobody waits for.
    pub async fn answer(mut self) -> Result<Answer> {
        let context = || format!("Cannot run {}", self.description);
        let mut child = self.command.spawn().with_context(context)?;
        let stdin = child.stdin.take();
        let write = async {
            if let Some(mut stdin) = stdin {
                // Git may answer without reading everything; its exit code says whether that is bad.
                match stdin.write_all(&self.input).await {
                    Err(error) if error.kind() != std::io::ErrorKind::BrokenPipe => {
                        return Err(error);
                    }
                    _ => {}
                }
                stdin.close().await?;
            }
            Ok(())
        };
        let (written, output) = futures::join!(write, child.output());
        let output = output.with_context(context)?;
        written.with_context(context)?;
        Ok(Answer {
            code: output.status.code(),
            stdout: output.stdout,
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
            description: self.description,
        })
    }

    pub async fn run(self) -> Result<Vec<u8>> {
        let answer = self.answer().await?;
        if answer.code == Some(0) {
            Ok(answer.stdout)
        } else {
            Err(answer.error())
        }
    }

    pub async fn text(self) -> Result<String> {
        let output = String::from_utf8(self.run().await?)?;
        Ok(output.trim_end_matches('\n').to_string())
    }

    /// For commands that print a name, or fail with exit code 1 when there is none.
    pub async fn name(self) -> Result<Option<String>> {
        let answer = self.answer().await?;
        match answer.code {
            Some(0) => Ok(Some(String::from_utf8(answer.stdout)?.trim_end().into())),
            Some(1) => Ok(None),
            _ => Err(answer.error()),
        }
    }

    /// For commands that answer no with exit code 1.
    pub async fn check(self) -> Result<bool> {
        let answer = self.answer().await?;
        match answer.code {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err(answer.error()),
        }
    }
}

impl Answer {
    /// Git checks every file before it writes the first one, and lists what it found.
    pub fn files_in_the_way(&self) -> Vec<PathBuf> {
        let files = self.stderr.lines();
        let files = files.filter_map(|line| line.strip_prefix('\t'));
        files.map(PathBuf::from).collect()
    }

    pub fn error(&self) -> anyhow::Error {
        let code = self
            .code
            .map_or("was killed".to_string(), |code| format!("failed ({code})"));
        anyhow!("{} {code}: {}", self.description, self.stderr.trim())
    }
}

/// The items of a `-z` list.
pub(super) fn items(output: &[u8]) -> impl Iterator<Item = &[u8]> {
    output
        .split(|byte| *byte == 0)
        .filter(|item| !item.is_empty())
}

pub(super) fn paths(output: &[u8]) -> Result<Vec<PathBuf>> {
    items(output).map(PathBuf::try_from_bytes).collect()
}

pub(super) fn path_list<'a>(paths: impl IntoIterator<Item = &'a PathBuf>) -> Vec<u8> {
    let bytes = |path: &'a PathBuf| [path.as_os_str().as_encoded_bytes(), b"\0"].concat();
    paths.into_iter().flat_map(bytes).collect()
}
