//! Every git command Studio runs (ADR-29).
//!
//! Uses the git binary that ships with Moon, `--no-optional-locks` for reads, and
//! `core.hooksPath=/dev/null` for everything except `CommitHooks::Run`.
//!
//! These commands run outside the sandbox on a folder that an agent has written to, so the folder
//! must not be able to choose what git executes (ADR-29):
//! - Every command on a worktree gets `--git-dir=<repository>/.git/worktrees/<name>` and
//!   `--work-tree`. The `.git` file inside the worktree is never trusted.
//! - `SAFE_CONFIG` goes on every command line.
//! - After an agent run, `nested_repositories` comes first, and again after `put_back`,
//!   `update_from_base` and `open_conflict`. While it finds something, no other git command touches
//!   the worktree.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use studio_core::model::Millis;
use util::{ResultExt as _, paths::PathExt as _};

mod hooks;
mod merge;
mod names;
mod nested;
mod ownership;
mod process;

pub use names::{ThreadNames, thread_names};

use process::{Place, items, path_list, paths};

pub const SAFE_CONFIG: [&str; 3] = [
    "core.hooksPath=/dev/null",
    "core.fsmonitor=false",
    "submodule.recurse=false",
];

#[derive(Clone, Debug)]
pub struct Git {
    pub binary: PathBuf,
    /// Root of the person's checkout.
    pub repository: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepositoryFacts {
    pub root: PathBuf,
    pub has_commit: bool,
    /// A merge, rebase or cherry-pick is in progress (`FR-SETUP-02.AC3`).
    pub busy: bool,
    pub has_submodules: bool,
    pub uses_lfs: bool,
    pub current_branch: Option<String>,
    pub base_guess: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiffFile {
    pub path: PathBuf,
    /// `None` for a binary file.
    pub lines: Option<(usize, usize)>,
    pub is_new: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommitHooks {
    /// Runs `pre-commit` and `commit-msg` confined to the worktree (`E-24`).
    Run,
    Skip,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Committed {
    NothingToCommit,
    Commit(String),
    HookRefused { output_tail: String },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Concluded {
    /// The merge had finished. Record it as merged.
    Merged,
    /// Git was cut off. The checkout is back on the old base and the merge may be tried again.
    PutBack,
    /// The person changed these files after the interruption. Nothing was touched.
    PersonChanged { files: Vec<PathBuf> },
}

const UPDATE_SUBMODULE: &str = "submodule --quiet update --init --checkout --";

const PUT_ASIDE: &str = "refs/moon-studio/deleted/";

impl Git {
    pub async fn branch_exists(&self, branch: &str) -> Result<bool> {
        let reference = format!("refs/heads/{branch}");
        self.command("show-ref --verify --quiet")?
            .args([&reference])
            .check()
            .await
    }

    /// `Ok(None)` when `directory` is not inside a repository (`E-08`).
    pub async fn facts(&self, directory: &Path) -> Result<Option<RepositoryFacts>> {
        let git = |arguments: &[&str]| self.bare_command(directory).args(arguments);
        let answer = git(&["rev-parse", "--show-toplevel"]).answer().await?;
        if answer.code != Some(0) {
            if answer.stderr.contains("not a git repository") {
                return Ok(None);
            }
            return Err(answer.error());
        }
        let root = PathBuf::try_from_bytes(answer.stdout.trim_ascii_end())?.canonicalize()?;
        let git_dir = git(&["rev-parse", "--absolute-git-dir"]).run().await?;
        let git_dir = PathBuf::try_from_bytes(git_dir.trim_ascii_end())?;

        let has_commit = git(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"])
            .check()
            .await?;
        let (mut has_submodules, mut uses_lfs) = (false, false);
        if has_commit {
            let list = git(&["ls-tree", "--name-only", "HEAD", ":/.gitmodules"]);
            let list = list.env("GIT_LITERAL_PATHSPECS", "0");
            has_submodules = !list.run().await?.is_empty();
            let attributes = [":(top,glob)**/.gitattributes"];
            uses_lfs = git(&["grep", "--quiet", "-e", "filter=lfs", "HEAD", "--"])
                .args(attributes)
                .env("GIT_LITERAL_PATHSPECS", "0")
                .check()
                .await?;
        }

        let name_of = |reference| git(&["symbolic-ref", "--quiet", "--short", reference]).name();
        let current_branch = name_of("HEAD").await?;
        let remote_default = name_of("refs/remotes/origin/HEAD").await?;
        let mut base_guess = None;
        let usual = remote_default
            .as_deref()
            .and_then(|name| name.strip_prefix("origin/"))
            .into_iter()
            .chain(["main", "master"]);
        for branch in usual {
            let reference = format!("refs/heads/{branch}");
            if git(&["show-ref", "--verify", "--quiet", &reference])
                .check()
                .await?
            {
                base_guess = Some(branch.to_string());
                break;
            }
        }
        Ok(Some(RepositoryFacts {
            root,
            has_commit,
            busy: merge::operation_in_progress(&git_dir),
            has_submodules,
            uses_lfs,
            base_guess: base_guess.or_else(|| current_branch.clone()),
            current_branch,
        }))
    }

    /// Never takes over a branch or a folder that exists. A failure leaves neither behind.
    pub async fn create_worktree(&self, path: &Path, branch: &str, base: &str) -> Result<()> {
        ensure!(
            std::fs::symlink_metadata(path).is_err(),
            "{} already exists",
            path.display()
        );
        ensure!(
            !self.branch_exists(branch).await?,
            "The branch {branch} already exists"
        );
        // A branch is a file, so `moon` and `moon/07-total` cannot both be there.
        for outer in Path::new(branch).ancestors().skip(1) {
            let outer = outer.to_string_lossy();
            ensure!(
                outer.is_empty() || !self.branch_exists(&outer).await?,
                "Git can't add the branch {branch} next to your branch {outer}. Rename {outer}, \
                 then try again."
            );
        }
        let commit = self
            .tip(base)
            .await?
            .with_context(|| format!("{base} has no commit to start from"))?;
        self.settle_branch(branch).await?;
        // Each fails when somebody was first, so what is removed after a failure is our own.
        let reference = format!("refs/heads/{branch}");
        self.command("update-ref -m")?
            .args(["moon: new thread", &reference, &commit, ""])
            .run()
            .await?;
        if let Err(error) = self.fill_new_folder(path, branch).await {
            self.command("update-ref -d")?
                .args([&reference, &commit])
                .run()
                .await
                .log_err();
            return Err(error);
        }
        self.after_checkout(&self.claim(path, branch)?, false).await
    }

    async fn fill_new_folder(&self, path: &Path, branch: &str) -> Result<()> {
        std::fs::create_dir_all(path.parent().context("A worktree needs a parent folder")?)?;
        std::fs::create_dir(path).with_context(|| format!("Cannot make {}", path.display()))?;
        let added = self.add_worktree(path, branch).await;
        if added.is_err() && std::fs::remove_dir(path).is_err() && path.exists() {
            // Git was stopped before it could clean up.
            self.remove_worktree(path).await.log_err();
        }
        added
    }

    /// The folder is empty or missing, so what git still has registered there is out of date.
    async fn add_worktree(&self, path: &Path, branch: &str) -> Result<()> {
        self.forget_worktree(path)?;
        self.command("worktree add --quiet")?
            .args([path.as_os_str(), branch.as_ref()])
            .run()
            .await?;
        Ok(())
    }

    /// The branch exists and the directory is gone (`E-17`), or Moon stopped while git was still
    /// filling it. A directory that is complete stays as it is.
    pub async fn rebuild_worktree(&self, path: &Path, branch: &str) -> Result<()> {
        ensure!(
            self.branch_exists(branch).await?,
            "The branch {branch} is gone"
        );
        let is_free = match std::fs::read_dir(path) {
            Ok(mut folder) => folder.next().is_none(),
            Err(_) => std::fs::symlink_metadata(path).is_err(),
        };
        if !is_free {
            if !ownership::is_half_made(&self.place(path)?.git_dir) {
                let place = self.claim(path, branch)?;
                if self.find_nested(&place).await?.is_empty() {
                    self.after_checkout(&place, true).await?;
                }
                return Ok(());
            }
            self.remove_worktree(path).await?;
        }
        self.add_worktree(path, branch).await?;
        self.after_checkout(&self.claim(path, branch)?, false).await
    }

    /// Removes the directory and its registration. Not an error when it is already gone. An error,
    /// and nothing is removed, when something else is there now or another branch is open in it.
    pub async fn remove_worktree(&self, path: &Path) -> Result<()> {
        if std::fs::symlink_metadata(path).is_ok() {
            if !ownership::is_half_made(&self.place(path)?.git_dir) {
                self.thread_place(path)?;
            }
            // `git worktree remove` would first believe the `.git` file inside.
            let folder = path.to_path_buf();
            tokio::task::spawn_blocking(move || remove_folder(&folder)).await??;
        }
        self.forget_worktree(path)?;
        if let Some(parent) = path.parent()
            && parent
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("studio-"))
            && std::fs::read_dir(parent).is_ok_and(|mut entries| entries.next().is_none())
        {
            std::fs::remove_dir(parent)?;
        }
        Ok(())
    }

    /// What `git worktree prune` does, for one worktree: another one may be missing only because
    /// its disk is not connected. The person's own stay.
    fn forget_worktree(&self, path: &Path) -> Result<()> {
        match self.registration(path)? {
            Some(git_dir) if ownership::is_a_threads(&git_dir) => std::fs::remove_dir_all(&git_dir)
                .with_context(|| format!("Cannot remove {}", git_dir.display())),
            _ => Ok(()),
        }
    }

    /// Fills in submodules. With `only_empty`, one that has files stays at the commit it is on.
    async fn after_checkout(&self, place: &Place, only_empty: bool) -> Result<()> {
        let mut levels = vec![(place.clone(), self.common_dir()?.join("modules"))];
        while let Some((place, modules)) = levels.pop() {
            if !modules.is_dir() || !place.work_tree.join(".gitmodules").is_file() {
                continue;
            }
            let answer = self
                .command_in(&place, "config --blob=HEAD:.gitmodules -z --get-regexp")
                .args([r"^submodule\..*\.path$"])
                .answer()
                .await?;
            for entry in items(&answer.stdout) {
                let entry = String::from_utf8_lossy(entry);
                let Some((name, path)) = entry.split_once('\n').and_then(|(key, path)| {
                    let name = key.strip_prefix("submodule.")?.strip_suffix(".path")?;
                    Some((name, path))
                }) else {
                    continue;
                };
                // Only what the person has. The copy comes from their disk: no network, no login.
                let source = modules.join(name);
                if name.contains("..") || !source.join("HEAD").is_file() {
                    continue;
                }
                let url = format!("submodule.{name}.url={}", source.display());
                let has_files = std::fs::read_dir(place.work_tree.join(path))
                    .is_ok_and(|mut folder| folder.next().is_some());
                let filled = if only_empty && has_files {
                    Ok(Vec::new())
                } else {
                    self.command_in(&place, "-c protocol.file.allow=always -c")
                        .args([&url])
                        .args(UPDATE_SUBMODULE.split(' '))
                        .args([path])
                        .run()
                        .await
                };
                match filled {
                    Ok(_) => levels.push((
                        Place {
                            git_dir: place.git_dir.join("modules").join(name),
                            work_tree: place.work_tree.join(path),
                        },
                        source.join("modules"),
                    )),
                    // The install command gets another try, and its failure has a card (`E-23`).
                    Err(error) => log::warn!("Cannot copy the submodule {name}: {error:#}"),
                }
            }
        }
        Ok(())
    }

    /// Every `.git` (any case) below the root of `worktree` that the base commit does not explain:
    /// a repository made inside the thread, or a submodule whose `.git` file no longer says what it
    /// said. Also a `.git*` entry that is a pipe or a device, which git would wait for.
    ///
    /// Walks the disk. Of git it only asks the index (`ls-files`) and which folders are ignored
    /// (`check-ignore`); neither opens a repository inside. Skips a folder only when git itself
    /// ignores it, nothing in the index is at or below it, and it is not inside a submodule.
    ///
    /// The paths are those of the `.git` entries, relative to `worktree`.
    pub async fn nested_repositories(&self, worktree: &Path) -> Result<Vec<PathBuf>> {
        self.find_nested(&self.place(worktree)?).await
    }

    /// Changes in `worktree` since `since`, committed or not, untracked files included. Leaves the
    /// index alone, so it also works on the person's checkout.
    pub async fn diff(&self, worktree: &Path, since: &str) -> Result<Vec<DiffFile>> {
        let place = self.place(worktree)?;
        let scratch = tempfile::tempdir()?;
        let index = scratch.path().join("index");
        match std::fs::copy(place.git_dir.join("index"), &index) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        self.command_in(&place, "add --all")
            .env("GIT_INDEX_FILE", &index)
            .run()
            .await?;
        let output = self
            .command_in(&place, "diff --cached --raw --numstat -z")
            .env("GIT_INDEX_FILE", &index)
            .args(["--no-renames", "--no-ext-diff", "--no-textconv"])
            .args([since, "--"])
            .run()
            .await?;

        let mut new_files = Vec::new();
        let mut files = Vec::new();
        let mut entries = items(&output);
        while let Some(entry) = entries.next() {
            if entry.starts_with(b":") {
                let path = entries.next().context("git diff ended early")?;
                if entry.ends_with(b" A") {
                    new_files.push(path);
                }
                continue;
            }
            let mut fields = entry.splitn(3, |byte| *byte == b'\t');
            let (Some(added), Some(removed), Some(path)) =
                (fields.next(), fields.next(), fields.next())
            else {
                bail!("git diff answered {:?}", String::from_utf8_lossy(entry));
            };
            let count = |field: &[u8]| std::str::from_utf8(field).ok()?.parse().ok();
            files.push(DiffFile {
                path: PathBuf::try_from_bytes(path)?,
                lines: count(added).zip(count(removed)),
                is_new: new_files.contains(&path),
            });
        }
        Ok(files)
    }

    /// Puts paths back to `HEAD`; deletes the ones `HEAD` does not have.
    pub async fn put_back(&self, worktree: &Path, wanted: &[PathBuf]) -> Result<()> {
        if wanted.is_empty() {
            return Ok(());
        }
        let place = self.thread_place(worktree)?;
        self.finish_interrupted_move(&place).await?;
        // Git refuses a path that it does not find anywhere, and a second run finds nothing left.
        let known = self
            .command_in(&place, "ls-files --cached --others -z --")
            .args(wanted)
            .run()
            .await?;
        let committed = self
            .command_in(&place, "ls-tree -r -z --name-only HEAD --")
            .args(wanted)
            .run()
            .await?;
        let committed = paths(&committed)?;
        let mut new = paths(&known)?;
        new.retain(|path| !committed.contains(path));
        let from_input = ["--pathspec-from-file=-", "--pathspec-file-nul"];
        if !new.is_empty() {
            // Once git knows a new file, restoring it from `HEAD` deletes it without following
            // links.
            self.command_in(&place, "add --all --force")
                .args(from_input)
                .input(path_list(&new))
                .run()
                .await?;
        }
        let found = path_list(new.iter().chain(&committed));
        if found.is_empty() {
            return Ok(());
        }
        self.thread_place(worktree)?;
        self.command_in(&place, "restore --source=HEAD --staged --worktree")
            .args(from_input)
            .input(found)
            .run()
            .await?;
        Ok(())
    }

    /// Commits everything in `worktree` and ends a merge that `open_conflict` began.
    ///
    /// Looks for nested repositories first. These, and conflict markers that are still there, are
    /// reported like a hook's refusal: Build has to repair them.
    pub async fn commit(
        &self,
        worktree: &Path,
        message: &str,
        hooks: CommitHooks,
    ) -> Result<Committed> {
        let place = self.place(worktree)?;
        if let Some(refused) = self.refuse_nested(&place).await? {
            return Ok(refused);
        }
        self.thread_place(worktree)?;
        self.finish_interrupted_move(&place).await?;
        let unsolved = self.files_with_conflict_markers(&place).await?;
        if !unsolved.is_empty() {
            return Ok(Committed::HookRefused {
                output_tail: format!(
                    "Conflict markers are still in these files:\n{}",
                    merge::lines(&unsolved)
                ),
            });
        }
        let merging = place.git_dir.join("MERGE_HEAD").exists();
        let mut message = message.to_string();
        if !self.stage_everything(&place).await? && !merging {
            return Ok(Committed::NothingToCommit);
        }
        if hooks == CommitHooks::Run {
            match self.run_commit_hooks(&place, &message).await? {
                hooks::Verdict::NoHooks => {}
                hooks::Verdict::Refused { output_tail } => {
                    return Ok(Committed::HookRefused { output_tail });
                }
                hooks::Verdict::Passed { message: changed } => {
                    message = changed;
                    if let Some(refused) = self.refuse_nested(&place).await? {
                        return Ok(refused);
                    }
                    if !self.stage_everything(&place).await? && !merging {
                        return Ok(Committed::NothingToCommit);
                    }
                }
            }
        }
        let identity = self.missing_identity().await?;
        // Hooks may have run for minutes. The commit goes to whatever branch is open now.
        self.thread_place(worktree)?;
        self.command_in(&place, identity)
            .args(["commit", "--quiet", "--no-verify", "--cleanup=whitespace"])
            .args(["--file=-"])
            .input(message)
            .run()
            .await?;
        let commit = self.head(&place).await?;
        Ok(Committed::Commit(commit))
    }

    async fn refuse_nested(&self, place: &Place) -> Result<Option<Committed>> {
        let nested = self.find_nested(place).await?;
        Ok((!nested.is_empty()).then(|| Committed::HookRefused {
            output_tail: format!(
                "There are repositories inside the project. Remove them:\n{}",
                merge::lines(&nested)
            ),
        }))
    }

    /// Whether there is something to commit.
    async fn stage_everything(&self, place: &Place) -> Result<bool> {
        self.run_in(place, "add --all").await?;
        let same = self.command_in(place, "diff --cached --quiet --no-ext-diff HEAD");
        Ok(!same.check().await?)
    }

    /// Settings for a person who never told git their name. Theirs win.
    async fn missing_identity(&self) -> Result<&'static str> {
        let has_name = self.command("config --get user.name")?.check().await?;
        let has_email = self.command("config --get user.email")?.check().await?;
        Ok(match (has_name, has_email) {
            (true, true) => "",
            (true, false) => "-c user.email=moon@localhost",
            (false, true) => "-c user.name=Moon",
            (false, false) => "-c user.name=Moon -c user.email=moon@localhost",
        })
    }

    /// The commit of a branch, or of anything else that git can name. A branch comes first, because
    /// a tag may have the same name.
    pub async fn tip(&self, reference: &str) -> Result<Option<String>> {
        for name in [format!("refs/heads/{reference}"), reference.to_string()] {
            let commit = self
                .command("rev-parse --verify --quiet --end-of-options")?
                .args([format!("{name}^{{commit}}")])
                .name()
                .await?;
            if commit.is_some() {
                return Ok(commit);
            }
        }
        Ok(None)
    }

    async fn head(&self, place: &Place) -> Result<String> {
        self.command_in(place, "rev-parse --verify HEAD^{commit}")
            .text()
            .await
    }

    /// The branch a folder is on, without `refs/heads/`. `None` for a detached `HEAD`.
    async fn open_branch(&self, place: &Place) -> Result<Option<String>> {
        let head = self.command_in(place, "symbolic-ref --quiet HEAD").name();
        let head = head.await?.unwrap_or_default();
        Ok(head.strip_prefix("refs/heads/").map(str::to_string))
    }

    pub async fn contains(&self, commit: &str, ancestor: &str) -> Result<bool> {
        self.command("merge-base --is-ancestor")?
            .args([ancestor, commit])
            .check()
            .await
    }

    /// Moves the branch tip to `refs/moon-studio/deleted/` and deletes the branch. A branch that a
    /// folder still has open keeps its name too.
    pub async fn put_branch_aside(&self, branch: &str, number: i64, at: Millis) -> Result<()> {
        let reference = format!("refs/heads/{branch}");
        self.settle_branch(branch).await?;
        let Some(tip) = self.tip(&reference).await? else {
            return Ok(());
        };
        let mut orders = format!("create {PUT_ASIDE}{number}-{at} {tip}\n");
        if self.checkouts_of(branch).await?.is_empty() {
            orders.push_str(&format!("delete {reference} {tip}\n"));
        }
        self.command("update-ref --stdin")?
            .input(orders)
            .run()
            .await?;
        Ok(())
    }

    pub async fn drop_branches_put_aside_before(&self, at: Millis) -> Result<()> {
        let list = self
            .command("for-each-ref")?
            .args(["--format=%(refname) %(objectname)", PUT_ASIDE])
            .text()
            .await?;
        let mut orders = String::new();
        for line in list.lines() {
            let put_aside_at = line
                .split_once(' ')
                .and_then(|(reference, _)| reference.rsplit_once('-'))
                .and_then(|(_, at)| at.parse::<Millis>().ok());
            if put_aside_at.is_some_and(|put_aside_at| put_aside_at < at) {
                orders.push_str(&format!("delete {line}\n"));
            }
        }
        if orders.is_empty() {
            return Ok(());
        }
        self.command("update-ref --stdin")?
            .input(orders)
            .run()
            .await?;
        Ok(())
    }
}

/// Package managers write-protect their caches, which stops the owner from deleting them too.
fn remove_folder(folder: &Path) -> std::io::Result<()> {
    match std::fs::remove_dir_all(folder) {
        #[cfg(unix)]
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            use std::os::unix::fs::PermissionsExt as _;
            let mut folders = vec![folder.to_path_buf()];
            while let Some(folder) = folders.pop() {
                std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(0o700))?;
                for entry in std::fs::read_dir(&folder)? {
                    let entry = entry?;
                    if entry.file_type()?.is_dir() {
                        folders.push(entry.path());
                    }
                }
            }
            std::fs::remove_dir_all(folder)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}
