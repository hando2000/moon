//! How a git command is started, and which folder it works on.

use std::{
    collections::BTreeSet,
    ffi::OsStr,
    path::{Path, PathBuf},
    process::Output,
    time::Duration,
};

use anyhow::{Context as _, Result, anyhow, bail, ensure};
use futures::AsyncWriteExt as _;
use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
use util::{
    command::{Command, Stdio, new_command},
    paths::PathExt as _,
};

use super::{Git, SAFE_CONFIG};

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

/// What `git lfs install` writes, also with `--skip-smudge`.
const STANDARD_LFS: [(&str, &str); 6] = [
    ("clean", "git-lfs clean -- %f"),
    ("smudge", "git-lfs smudge -- %f"),
    ("smudge", "git-lfs smudge --skip -- %f"),
    ("process", "git-lfs filter-process"),
    ("process", "git-lfs filter-process --skip"),
    ("required", "true"),
];
/// Stops git at a file that uses the filter. Files without it are handled as always.
const SWITCHED_OFF: [(&str, &str); 4] = [
    ("clean", "false"),
    ("smudge", "false"),
    ("process", ""),
    ("required", "true"),
];
/// Merges as git does without a driver. Git takes an exit code above 128 for a crash.
const PLAIN_MERGE: &str = "git merge-file --quiet --marker-size=%L -L ours -L base -L theirs \
    %A %O %B || exit 1";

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
    /// Set for a command that reads or writes files.
    programs: Option<Box<Programs>>,
}

/// Where the person's filters and merge drivers are configured.
struct Programs {
    settings: Invocation,
    may_download: bool,
}

/// Settings for one command that replace the person's.
#[derive(Default)]
struct Replacements {
    settings: Vec<(String, &'static str)>,
    filters: BTreeSet<String>,
}

pub(super) struct Answer {
    pub code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: String,
    description: String,
    switched_off: BTreeSet<String>,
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
        invocation.programs = Some(self.programs(&place.git_dir, false));
        invocation.args(words.split_whitespace())
    }

    /// Only a new worktree may fetch large files that this computer does not have yet.
    pub(super) fn add_worktree(&self, may_download: bool) -> Result<Invocation> {
        let mut invocation = self.command("worktree add --quiet")?;
        invocation.programs = Some(self.programs(&self.common_dir()?, may_download));
        Ok(invocation)
    }

    fn programs(&self, git_dir: &Path, may_download: bool) -> Box<Programs> {
        let mut settings = self.bare_command(git_dir);
        settings.command.arg("--git-dir").arg(git_dir);
        Box::new(Programs {
            settings: settings.args(["config", "-z", "--get-regexp", r"^(filter|merge|lfs)\..*"]),
            may_download,
        })
    }

    /// The person's filters that Studio does not run in this folder.
    pub(super) async fn filters_switched_off(&self, place: &Place) -> Result<BTreeSet<String>> {
        let programs = self.programs(&place.git_dir, false);
        Ok(programs.replacements().await?.filters)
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
        // Absolute folders only.
        if let Some(path) = std::env::var_os("PATH") {
            let folders: Vec<_> = std::env::split_paths(&path)
                .filter(|folder| folder.is_absolute())
                .collect();
            match std::env::join_paths(&folders) {
                Ok(path) if !folders.is_empty() => command.env("PATH", path),
                // An empty list would stand for the current folder.
                _ => command.env_remove("PATH"),
            };
        }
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
            programs: None,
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
        let folders = [
            place.work_tree.clone(),
            place.git_dir.clone(),
            self.common_dir()?,
        ];
        settle_locks(&locks, &folders, commit).await
    }

    /// The same for a branch that no folder has open.
    pub(super) async fn settle_branch(&self, branch: &str) -> Result<()> {
        let folders = [real_path(&self.repository), self.common_dir()?];
        settle_locks(&[self.lock_of(branch)?], &folders, None).await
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
                match std::fs::remove_file(lock) {
                    Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                        return Err(error.into());
                    }
                    _ => {}
                }
            }
            return Ok(());
        }
        if waited >= LOCK_LIMIT {
            bail!(
                "Another git command is still running in {}",
                folders
                    .first()
                    .map(|folder| folder.display().to_string())
                    .unwrap_or_default()
            );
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

impl Programs {
    async fn replacements(self) -> Result<Replacements> {
        // Boxed because every command may first run this one.
        let answer = Box::pin(self.settings.answer()).await?;
        if !matches!(answer.code, Some(0 | 1)) {
            return Err(answer.error());
        }
        let mut replaced = replacements(&answer.stdout)?;
        if !self.may_download {
            replaced
                .settings
                .push(("lfs.url".into(), "file:///dev/null"));
        }
        Ok(replaced)
    }
}

/// Switches off every filter and merge driver in `settings` but git-lfs as it installs itself.
fn replacements(settings: &[u8]) -> Result<Replacements> {
    let mut replaced = Replacements::default();
    let mut is_standard_lfs = true;
    for setting in items(settings) {
        let setting = String::from_utf8(setting.to_vec())
            .context("A git filter or merge setting is not valid Unicode")?;
        let (key, value) = setting.split_once('\n').unwrap_or((&setting, ""));
        // Git-lfs does not tell capital letters apart.
        let lowercase = key.to_lowercase();
        if lowercase.starts_with("lfs.extension.") || lowercase.starts_with("lfs.customtransfer.") {
            is_standard_lfs = false;
        }
        let Some((name, variable)) = key
            .split_once('.')
            .and_then(|(_, setting)| setting.rsplit_once('.'))
        else {
            continue;
        };
        if key.starts_with("filter.") {
            replaced.filters.insert(name.to_string());
            if name == "lfs" && !STANDARD_LFS.contains(&(variable, value)) {
                is_standard_lfs = false;
            }
        } else if key.starts_with("merge.") && variable == "driver" {
            replaced.settings.push((key.to_string(), PLAIN_MERGE));
        }
    }
    if is_standard_lfs {
        replaced.filters.remove("lfs");
    }
    for name in &replaced.filters {
        for (variable, value) in SWITCHED_OFF {
            let key = format!("filter.{name}.{variable}");
            replaced.settings.push((key, value));
        }
    }
    Ok(replaced)
}

pub(super) fn unsupported_filter(name: &str) -> anyhow::Error {
    anyhow!(
        "This repository uses the git filter \"{name}\". Studio can't run it safely yet, so it \
         can't work on these files."
    )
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
        let mut replaced = Replacements::default();
        if let Some(programs) = self.programs.take() {
            replaced = programs.replacements().await?;
            // Not `-c`, which ends the name of a filter at its first `=`.
            let count = replaced.settings.len().to_string();
            self.command.env("GIT_CONFIG_COUNT", count);
            for (index, (key, value)) in replaced.settings.iter().enumerate() {
                self.command.env(format!("GIT_CONFIG_KEY_{index}"), key);
                self.command.env(format!("GIT_CONFIG_VALUE_{index}"), value);
            }
        }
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
        let Output {
            status,
            stdout,
            stderr,
        } = output.with_context(context)?;
        written.with_context(context)?;
        Ok(Answer {
            code: status.code(),
            stdout,
            stderr: String::from_utf8_lossy(&stderr).into_owned(),
            description: self.description,
            switched_off: replaced.filters,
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
    pub fn error(&self) -> anyhow::Error {
        let stopped = self.switched_off.iter().find(|name| {
            self.stderr
                .contains(&format!("clean filter '{name}' failed"))
                || self
                    .stderr
                    .contains(&format!("smudge filter {name} failed"))
        });
        if let Some(name) = stopped {
            return unsupported_filter(name);
        }
        if self.stderr.contains("Error downloading object") {
            return anyhow!(
                "Some large files are not on this computer. Run \"git lfs fetch\", then try again."
            );
        }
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
    let mut list = Vec::new();
    for path in paths {
        list.extend_from_slice(path.as_os_str().as_encoded_bytes());
        list.push(0);
    }
    list
}
