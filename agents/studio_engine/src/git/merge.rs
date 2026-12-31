//! Brings two branches together (ADR-29): the merge commit is made first, touching nothing, and a
//! fast-forward brings it in. Git may be killed at any moment of that, so what it leaves behind is
//! told apart from what the person did and put back.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, bail, ensure};
use studio_core::{
    machine::{MergeResult, UpdateResult},
    model::{MergeJournal, ThreadId},
};
use util::paths::PathExt as _;

use super::{
    Concluded, Git,
    hooks::is_executable,
    nested::{fold, read_small},
    process::{Answer, Place, items, path_list, paths, real_path},
};

/// Names the commit that a worktree is being moved to, while git moves it.
const MOVING_TO: &str = "moon-studio-moving-to";
/// Names the commit whose traces are being removed, while they are.
const PUTTING_BACK: &str = "moon-studio-putting-back";

const LINK: &str = "120000";
const SUBMODULE: &str = "160000";
const ABSENT: &str = "000000";

pub(super) struct Checkout {
    pub path: PathBuf,
    /// Also while a rebase of that branch is going on, when `HEAD` names no branch.
    pub branch: Option<String>,
    busy: bool,
}

enum Forward {
    Done,
    /// Git found work that is not committed and changed nothing.
    InTheWay(Vec<PathBuf>),
    Failed(Answer),
}

/// One file that differs between two commits.
struct Change {
    path: PathBuf,
    old: Version,
    new: Version,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Version {
    mode: String,
    object: String,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OnDisk {
    Old,
    New,
    Missing,
    CutShort,
}

/// `FR-SETUP-02.AC3`.
pub(super) fn operation_in_progress(git_dir: &Path) -> bool {
    [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
        "sequencer",
    ]
    .iter()
    .any(|name| git_dir.join(name).exists())
}

const UNCOMMITTED: &str = "The thread has changes that are not committed";

/// Git takes a submodule for unchanged whatever stands there, and deletes that for a file.
fn replaced_submodule(place: &Place, changes: &[Change]) -> Option<PathBuf> {
    let becomes_file = |path: &Path| {
        let mut changes = changes.iter();
        changes.any(|change| {
            path.starts_with(&change.path)
                && ![ABSENT, SUBMODULE].contains(&change.new.mode.as_str())
        })
    };
    let is_lost = |change: &&Change| match look(&place.work_tree, &change.path) {
        Entry::Missing => false,
        Entry::Folder => {
            let folder = std::fs::read_dir(place.work_tree.join(&change.path));
            becomes_file(&change.path) && folder.is_ok_and(|mut entries| entries.next().is_some())
        }
        _ => true,
    };
    let mut submodules = changes.iter().filter(|change| change.old.mode == SUBMODULE);
    let lost = submodules.find(is_lost)?;
    Some(place.work_tree.join(&lost.path))
}

fn submodule_in_the_way(folder: &Path) -> String {
    format!(
        "The merge changes the repository inside {}. Move what is there away and leave an empty \
         folder, then try again.",
        folder.display()
    )
}

pub(super) fn lines(paths: &[PathBuf]) -> String {
    let paths = paths.iter().map(|path| path.display().to_string());
    paths.collect::<Vec<_>>().join("\n")
}

/// Whether one of two folded paths is the other one, or a folder around it.
fn is_near(one: &str, other: &str) -> bool {
    Path::new(one).starts_with(other) || Path::new(other).starts_with(one)
}

fn unsaved_work(files: &[PathBuf]) -> String {
    let names: Vec<_> = files
        .iter()
        .take(3)
        .map(|path| path.display().to_string())
        .collect();
    let (names, them) = match (names.as_slice(), files.len()) {
        ([name], _) => (name.clone(), "it"),
        ([first, second], _) => (format!("{first} and {second}"), "them"),
        (_, 3) => (names.join(", "), "them"),
        (_, count) => (
            format!("{} and {} more files", names.join(", "), count - 3),
            "them",
        ),
    };
    format!("You have unsaved work in {names}. Commit {them} or put {them} aside, then merge.")
}

impl Git {
    /// Every folder where the repository is checked out and that is still there.
    pub(super) async fn checkouts(&self) -> Result<Vec<Checkout>> {
        let output = self.run("worktree list --porcelain -z").await?;
        let mut checkouts: Vec<Checkout> = Vec::new();
        for field in output.split(|byte| *byte == 0) {
            if let Some(path) = field.strip_prefix(b"worktree ") {
                checkouts.push(Checkout {
                    path: PathBuf::try_from_bytes(path)?,
                    branch: None,
                    busy: false,
                });
            } else if let (Some(checkout), Some(branch)) = (
                checkouts.last_mut(),
                field.strip_prefix(b"branch refs/heads/"),
            ) {
                checkout.branch = Some(String::from_utf8(branch.to_vec())?);
            }
        }
        // Git guesses the first folder from the place of the `.git` directory, which is wrong for
        // a submodule.
        let own = real_path(&self.repository);
        if self.registration(&own)?.is_none()
            && let Some(first) = checkouts.first_mut()
        {
            first.path = own;
        }
        checkouts.retain(|checkout| checkout.path.join(".git").exists());
        for checkout in &mut checkouts {
            let Ok(place) = self.place(&checkout.path) else {
                continue;
            };
            checkout.busy = operation_in_progress(&place.git_dir);
            for state in ["rebase-merge/head-name", "rebase-apply/head-name"] {
                if let Ok(name) = std::fs::read_to_string(place.git_dir.join(state)) {
                    checkout.branch = name
                        .trim_end()
                        .strip_prefix("refs/heads/")
                        .map(str::to_string);
                }
            }
        }
        Ok(checkouts)
    }

    pub(super) async fn checkouts_of(&self, branch: &str) -> Result<Vec<PathBuf>> {
        Ok(self
            .checkouts()
            .await?
            .into_iter()
            .filter(|checkout| checkout.branch.as_deref() == Some(branch))
            .map(|checkout| checkout.path)
            .collect())
    }

    /// On `Conflict` the worktree is untouched.
    pub async fn update_from_base(&self, worktree: &Path, base: &str) -> Result<UpdateResult> {
        let place = self.thread_place(worktree)?;
        self.finish_interrupted_move(&place).await?;
        let theirs = self.existing_tip(base).await?;
        let ours = self.head(&place).await?;
        if self.contains(&ours, &theirs).await? {
            return Ok(UpdateResult::AlreadyCurrent);
        }
        let (tree, files) = self.preview(&place, &theirs).await?;
        if !files.is_empty() {
            return Ok(UpdateResult::Conflict { files });
        }
        let commit = if self.contains(&theirs, &ours).await? {
            theirs
        } else {
            let message = format!("Merge {base} into the thread");
            self.merge_commit(&tree, &ours, &theirs, &message).await?
        };
        self.thread_place(worktree)?;
        self.ensure_ready(&place, &commit).await?;
        self.start_move(&place, &commit)?;
        // An ignored file here is something a build made, and the base now has its own.
        let forward = self.fast_forward(&place, &commit, true).await?;
        match forward {
            Forward::Done => {
                self.after_checkout(&place, false).await?;
                self.end_move(&place)?;
                Ok(UpdateResult::Merged { commit })
            }
            Forward::InTheWay(files) => self.stop_move(&place, &files),
            Forward::Failed(answer) => {
                self.finish_interrupted_move(&place).await?;
                Err(answer.error())
            }
        }
    }

    /// Git found the files before it changed any.
    fn stop_move<T>(&self, place: &Place, files: &[PathBuf]) -> Result<T> {
        self.end_move(place)?;
        bail!("{UNCOMMITTED}:\n{}", lines(files))
    }

    /// Git looks out for new files, but it may drop what is staged, and after a merge that it
    /// could not start it resets every file that it knows.
    async fn ensure_ready(&self, place: &Place, target: &str) -> Result<()> {
        let status =
            "status --porcelain -z --no-renames --untracked-files=no --ignore-submodules=dirty";
        let status = self.run_in(place, status).await?;
        // Two letters and a space come before each path.
        let files = items(&status).filter_map(|entry| entry.get(3..));
        let files = files
            .map(PathBuf::try_from_bytes)
            .collect::<Result<Vec<_>>>()?;
        ensure!(files.is_empty(), "{UNCOMMITTED}:\n{}", lines(&files));
        let changes = self.changes(place, "HEAD", target).await?;
        if let Some(folder) = replaced_submodule(place, &changes) {
            bail!(submodule_in_the_way(&folder));
        }
        Ok(())
    }

    /// The tree that merging `theirs` into the worktree gives, and the files in conflict.
    async fn preview(&self, place: &Place, theirs: &str) -> Result<(String, Vec<PathBuf>)> {
        let answer = self
            // With `HEAD` the conflict markers are the ones that `git merge` writes.
            .command_in(place, "merge-tree --write-tree --name-only -z")
            .args(["--no-messages", "HEAD", theirs])
            .answer()
            .await?;
        if !matches!(answer.code, Some(0 | 1)) {
            return Err(answer.error());
        }
        let mut answers = items(&answer.stdout);
        let tree = answers.next().context("git merge-tree gave no tree")?;
        let mut files = answers
            .map(PathBuf::try_from_bytes)
            .collect::<Result<Vec<_>>>()?;
        files.dedup();
        ensure!(
            files.is_empty() == (answer.code == Some(0)),
            "git merge-tree did not say what is in conflict"
        );
        Ok((String::from_utf8(tree.to_vec())?, files))
    }

    async fn existing_tip(&self, branch: &str) -> Result<String> {
        self.tip(branch)
            .await?
            .with_context(|| format!("The branch {branch} is gone"))
    }

    async fn merge_commit(
        &self,
        tree: &str,
        first: &str,
        second: &str,
        message: &str,
    ) -> Result<String> {
        self.command(self.missing_identity().await?)?
            .args(["commit-tree", tree, "-p", first, "-p", second, "-F", "-"])
            .input(message)
            .text()
            .await
    }

    /// Creates the merge commit. Changes no branch and no file.
    ///
    /// This module knows no threads: the caller sets `MergeJournal::thread` before writing it down.
    pub async fn prepare_merge(
        &self,
        base_branch: &str,
        base: &str,
        tip: &str,
        message: &str,
    ) -> Result<MergeJournal> {
        ensure!(
            base != tip && self.contains(tip, base).await?,
            "{tip} does not build on {base}, the tip of {base_branch}"
        );
        let tree = format!("{tip}^{{tree}}");
        let merge_commit = self.merge_commit(&tree, base, tip, message).await?;
        Ok(MergeJournal {
            thread: ThreadId(0),
            base_branch: base_branch.to_string(),
            old_base: base.to_string(),
            merge_commit,
            checkout: self.checkouts_of(base_branch).await?.into_iter().next(),
            started_at: SystemTime::now()
                .duration_since(UNIX_EPOCH)?
                .as_millis()
                .try_into()?,
        })
    }

    /// The journal must already be on disk. `unsaved` are open buffers and unreviewed Orbit changes.
    pub async fn apply_merge(
        &self,
        journal: &MergeJournal,
        unsaved: &[PathBuf],
    ) -> Result<MergeResult> {
        let MergeJournal {
            base_branch,
            old_base,
            merge_commit,
            ..
        } = journal;
        let refuse = |sentence: String| Ok(MergeResult::Refused { sentence });
        let reference = format!("refs/heads/{base_branch}");
        let Some(base) = self.tip(&reference).await? else {
            return refuse(format!(
                "The branch {base_branch} is gone. Choose the branch to merge into."
            ));
        };
        // `git worktree list` knows only the branch behind it.
        if self
            .command("symbolic-ref --quiet")?
            .args([&reference])
            .check()
            .await?
        {
            return refuse(format!(
                "{base_branch} is another name for a branch. Choose that branch to merge into."
            ));
        }
        let merged = MergeResult::Merged {
            commit: merge_commit.clone(),
        };
        if self.contains(&base, merge_commit).await? {
            return Ok(merged);
        }
        if base != *old_base {
            return Ok(MergeResult::BaseMoved { to: base });
        }

        let own = real_path(&self.repository);
        let checkouts = self.checkouts().await?;
        let has_base = |checkout: &&Checkout| checkout.branch.as_ref() == Some(base_branch);
        if let Some(busy) = checkouts
            .iter()
            .find(|checkout| checkout.busy && (has_base(checkout) || checkout.path == own))
        {
            return refuse(format!(
                "A merge, rebase or cherry-pick is not finished in {}. Finish it, then merge.",
                busy.path.display()
            ));
        }
        let open_in: Vec<_> = checkouts.iter().filter(has_base).collect();
        let checkout = match open_in.as_slice() {
            [] => None,
            [checkout] => Some(&checkout.path),
            [first, second, ..] => {
                return refuse(format!(
                    "{base_branch} is open in {} and in {}. Switch one of them to another branch, then merge.",
                    first.path.display(),
                    second.path.display()
                ));
            }
        };
        // The journal names the folder that has to be looked at after a crash.
        let moved = format!("Another folder has {base_branch} open now. Merge again.");
        if checkout != journal.checkout.as_ref() {
            return refuse(moved);
        }

        let Some(checkout) = checkout else {
            self.settle_branch(base_branch).await?;
            if !self.checkouts_of(base_branch).await?.is_empty() {
                return refuse(moved);
            }
            let answer = self
                .command("update-ref -m")?
                .args(["moon: merge", &reference, merge_commit, old_base])
                .answer()
                .await?;
            return match self.tip(&reference).await? {
                Some(tip) if tip == *merge_commit => Ok(merged),
                Some(tip) if tip != *old_base => Ok(MergeResult::BaseMoved { to: tip }),
                _ => Err(answer.error()),
            };
        };

        let place = self.place(checkout)?;
        if let Err(error) = self.settle(&place, Some(base_branch), None).await {
            return refuse(format!("{error}. Merge again when it has finished."));
        }
        let changes = self.changes(&place, old_base, merge_commit).await?;
        if let Some(folder) = replaced_submodule(&place, &changes) {
            return refuse(submodule_in_the_way(&folder));
        }
        let in_the_way = self.work_in_the_way(&place, changes, unsaved).await?;
        if !in_the_way.is_empty() {
            return refuse(unsaved_work(&in_the_way));
        }
        // Waiting may have taken a while, and git moves whatever branch is open.
        if self.open_branch(&place).await?.as_ref() != Some(base_branch) {
            return refuse(moved);
        }
        let forward = self.fast_forward(&place, merge_commit, false).await?;
        match self.tip(&reference).await? {
            Some(tip) if tip == *merge_commit => return Ok(merged),
            Some(to) if to != *old_base => return Ok(MergeResult::BaseMoved { to }),
            _ => {}
        }
        let answer = match forward {
            Forward::Done => bail!("Git moved another branch than {base_branch}"),
            Forward::InTheWay(files) => return refuse(unsaved_work(&files)),
            Forward::Failed(answer) => answer,
        };
        match self.conclude_merge(journal).await? {
            Concluded::Merged => Ok(merged),
            Concluded::PutBack => refuse(format!(
                "Git could not merge in {}: {}",
                checkout.display(),
                answer.stderr.trim()
            )),
            Concluded::PersonChanged { .. } => Err(answer.error()),
        }
    }

    /// Changes that git would not mind losing or does not know of: what is staged, even if the merge
    /// brings the same, what is deleted, and `unsaved`.
    async fn work_in_the_way(
        &self,
        place: &Place,
        changes: Vec<Change>,
        unsaved: &[PathBuf],
    ) -> Result<Vec<PathBuf>> {
        let list = async |words: &str| paths(&self.run_in(place, words).await?);
        let staged = "diff --cached --name-only --no-renames --no-ext-diff -z HEAD --";
        let staged: Vec<_> = list(staged).await?.iter().map(|path| fold(path)).collect();
        let deleted = list("diff-files --name-only --diff-filter=D -z").await?;
        let deleted: HashSet<_> = deleted.into_iter().collect();
        // One file can have several names: through a link, and on most Macs in other capitals.
        let names = |path: &Path| {
            let path = place.work_tree.join(path);
            [fold(&path), fold(&real_path(&path))]
        };
        let unsaved: HashSet<_> = unsaved.iter().flat_map(|path| names(path)).collect();
        Ok(changes
            .into_iter()
            .filter(|change| {
                // For a new file, git empties a folder that holds only staged files.
                let name = fold(&change.path);
                staged.iter().any(|path| is_near(path, &name))
                    || (deleted.contains(&change.path) && change.new.mode != ABSENT)
                    || (!unsaved.is_empty()
                        && names(&change.path)
                            .iter()
                            .any(|name| unsaved.contains(name)))
            })
            .map(|change| change.path)
            .collect())
    }

    async fn fast_forward(
        &self,
        place: &Place,
        commit: &str,
        overwrite_ignored: bool,
    ) -> Result<Forward> {
        let ignored = if overwrite_ignored {
            "--overwrite-ignore"
        } else {
            "--no-overwrite-ignore"
        };
        let answer = self
            .command_in(place, "merge --ff-only --quiet --no-squash --commit")
            .args(["--no-autostash", "--no-verify-signatures", ignored])
            .args([commit])
            .answer()
            .await?;
        if answer.code == Some(0) {
            return Ok(Forward::Done);
        }
        let files = answer.files_in_the_way();
        Ok(if files.is_empty() {
            Forward::Failed(answer)
        } else {
            Forward::InTheWay(files)
        })
    }

    /// After a restart, with a journal still on disk.
    pub async fn conclude_merge(&self, journal: &MergeJournal) -> Result<Concluded> {
        let branch = &journal.base_branch;
        let commit = &journal.merge_commit;
        let reference = format!("refs/heads/{branch}");
        // The folder may have been removed or moved since, and then there is nothing to repair.
        let place = match &journal.checkout {
            Some(checkout) if checkout.exists() => Some(self.place(checkout)?),
            _ => None,
        };
        match &place {
            Some(place) => self.settle(place, Some(branch), Some(commit)).await?,
            None => self.settle_branch(branch).await?,
        }
        let base = self.tip(&reference).await?;
        if let Some(base) = &base
            && self.contains(base, commit).await?
        {
            return Ok(Concluded::Merged);
        }
        // With commits of their own on it, what differs is for the person to judge.
        if let Some(place) = place
            && base.as_ref() == Some(&journal.old_base)
            && self.open_branch(&place).await?.as_ref() == Some(branch)
        {
            let files = self.remove_traces(&place, commit).await?;
            if !files.is_empty() {
                return Ok(Concluded::PersonChanged { files });
            }
        }
        Ok(Concluded::PutBack)
    }

    fn start_move(&self, place: &Place, target: &str) -> Result<()> {
        std::fs::write(place.git_dir.join(MOVING_TO), target)
            .context("Cannot note where a worktree is going")
    }

    fn end_move(&self, place: &Place) -> Result<()> {
        std::fs::remove_file(place.git_dir.join(MOVING_TO))
            .context("Cannot note that a worktree arrived")
    }

    /// The journal of a thread's own worktree. The person's checkout has `MergeJournal`.
    pub(super) async fn finish_interrupted_move(&self, place: &Place) -> Result<()> {
        let branch = self.open_branch(place).await?;
        let target = match std::fs::read_to_string(place.git_dir.join(MOVING_TO)) {
            Ok(target) => target,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return self.settle(place, branch.as_deref(), None).await;
            }
            Err(error) => return Err(error).context("Cannot read where a worktree was going"),
        };
        self.settle(place, branch.as_deref(), Some(&target)).await?;
        let arrived = self.head(place).await? == target;
        if !arrived && !place.git_dir.join("MERGE_HEAD").exists() {
            let files = self.remove_traces(place, &target).await?;
            ensure!(
                files.is_empty(),
                "An update of the thread was interrupted and these files changed since:\n{}",
                lines(&files)
            );
        }
        self.after_checkout(place, false).await?;
        self.end_move(place)
    }

    async fn changes(&self, place: &Place, from: &str, to: &str) -> Result<Vec<Change>> {
        let output = self
            .command_in(place, "diff-tree -r -z --raw --no-abbrev --no-renames")
            .args([from, to])
            .run()
            .await?;
        parse_changes(&output)
    }

    /// Takes a checkout back to `HEAD` where git was cut off on the way to `target`. Returns the
    /// files that hold something git did not write; then nothing is touched.
    async fn remove_traces(&self, place: &Place, target: &str) -> Result<Vec<PathBuf>> {
        let changes = self.changes(place, "HEAD", target).await?;
        // Being cut off here leaves the first part of an old file, which is otherwise the person's.
        let marker = place.git_dir.join(PUTTING_BACK);
        let was_putting_back = read_small(&marker).is_some_and(|commit| commit == target);
        let on_disk = self.classify(place, &changes, was_putting_back).await?;

        let staged = self
            .command_in(place, "diff-index --cached --raw -z --no-abbrev")
            .args(["--no-renames", "HEAD", "--"])
            .run()
            .await?;
        let staged: HashMap<_, _> = parse_changes(&staged)?
            .into_iter()
            .map(|change| (change.path, change.new))
            .collect();

        // What stands above or below a change goes when the change is staged.
        let is_a_change = |path: &PathBuf| changes.iter().any(|change| change.path == *path);
        let is_next_to_one = |path: &&PathBuf| {
            let name = fold(path);
            let mut names = changes.iter().map(|change| fold(&change.path));
            !is_a_change(path) && names.any(|change| is_near(&change, &name))
        };
        let mut others: Vec<_> = staged.keys().filter(is_next_to_one).cloned().collect();
        for (change, on_disk) in changes.iter().zip(&on_disk) {
            let staged_by_git = match staged.get(&change.path) {
                None => true,
                // Unmerged entries have no object.
                Some(staged) => {
                    *staged == change.new || staged.object.bytes().all(|digit| digit == b'0')
                }
            };
            if on_disk.is_none() || !staged_by_git {
                others.push(change.path.clone());
            }
        }
        if !others.is_empty() {
            return Ok(others);
        }

        std::fs::write(&marker, target).context("Cannot note that files are being put back")?;
        let mut index = Vec::new();
        let mut restored = Vec::new();
        let is_old = |change: &Change| change.old.mode != ABSENT;
        // Removals first: an old file may stand where git made a folder.
        for wanted in [false, true] {
            for (change, on_disk) in changes.iter().zip(&on_disk) {
                if is_old(change) != wanted {
                    continue;
                }
                if staged.contains_key(&change.path) {
                    let Version { mode, object } = &change.old;
                    index.extend_from_slice(format!("{mode} {object}\t").as_bytes());
                    index.extend_from_slice(change.path.as_os_str().as_encoded_bytes());
                    index.push(0);
                }
                if !wanted && change.new.mode != SUBMODULE && *on_disk != Some(OnDisk::Missing) {
                    remove_file(&place.work_tree, &change.path)?;
                }
                // Removing the new one also removed the old one if only capitals differ.
                let is_there = *on_disk == Some(OnDisk::Old)
                    && look(&place.work_tree, &change.path) != Entry::Missing;
                if wanted && !is_there && change.old.mode != SUBMODULE {
                    restored.push(change.path.clone());
                }
            }
        }
        self.feed_in(place, "update-index --replace -z --index-info", index)
            .await?;
        self.command_in(place, "checkout-index --force --index --quiet -z --stdin")
            .args(["--ignore-skip-worktree-bits"])
            .input(path_list(&restored))
            .run()
            .await?;
        let sparse = "config --type=bool --get core.sparseCheckout";
        if self.command_in(place, sparse).answer().await?.stdout == b"true\n" {
            // Checking out also wrote the files that this checkout leaves out.
            self.run_in(place, "sparse-checkout reapply").await?;
        }
        std::fs::remove_file(&marker)?;
        Ok(Vec::new())
    }

    /// What the disk holds for each change. `None` is something that git did not write.
    async fn classify(
        &self,
        place: &Place,
        changes: &[Change],
        old_may_be_cut_short: bool,
    ) -> Result<Vec<Option<OnDisk>>> {
        let mut names = Vec::new();
        let entries: Vec<_> = changes
            .iter()
            .map(|change| look(&place.work_tree, &change.path))
            .collect();
        for (change, entry) in changes.iter().zip(&entries) {
            if *entry == Entry::File {
                names.extend_from_slice(&quoted(&change.path));
            }
        }
        let hash = "hash-object --stdin-paths";
        let hashes = String::from_utf8(self.feed_in(place, hash, names).await?)?;
        let mut hashes = hashes.lines();

        let changed: HashSet<_> = changes.iter().map(|change| &change.path).collect();
        let mut found = Vec::new();
        for (change, entry) in changes.iter().zip(entries) {
            let path = place.work_tree.join(&change.path);
            let hash = match entry {
                Entry::Missing => {
                    // A file where git had a folder is judged as a change of its own, or it is
                    // the person's.
                    let is_gits = blocked_by(&place.work_tree, &change.path)
                        .is_none_or(|file| changed.contains(&file));
                    found.push(is_gits.then_some(OnDisk::Missing));
                    continue;
                }
                Entry::Folder if change.old.mode == SUBMODULE => {
                    found.push(Some(OnDisk::Old));
                    continue;
                }
                // The files inside are changes of their own, unless the person added one.
                Entry::Folder => {
                    let is_gits = holds_only(&place.work_tree, &change.path, changes)?;
                    found.push(is_gits.then_some(OnDisk::Missing));
                    continue;
                }
                Entry::Other => {
                    found.push(None);
                    continue;
                }
                Entry::Link => {
                    let target = std::fs::read_link(&path)?.into_os_string();
                    let target = target.into_encoded_bytes();
                    let hash = self.feed_in(place, "hash-object --stdin", target).await?;
                    String::from_utf8(hash)?
                }
                Entry::File => hashes
                    .next()
                    .context("git hash-object did not answer for every file")?
                    .to_string(),
            };
            // A merge may change nothing but the permission to run a file.
            let same_mode = change.old.mode == change.new.mode;
            let runs = is_executable(&path);
            let is = |version: &Version| {
                version.object == hash.trim_end()
                    && (version.mode == LINK) == (entry == Entry::Link)
                    && (same_mode || entry == Entry::Link || (version.mode == "100755") == runs)
            };
            let mut answer = None;
            if is(&change.old) {
                answer = Some(OnDisk::Old);
            } else if is(&change.new) {
                answer = Some(OnDisk::New);
            } else if entry == Entry::File {
                let written = std::fs::read(&path)?;
                for (version, possible) in
                    [(&change.new, true), (&change.old, old_may_be_cut_short)]
                {
                    if possible && version.mode.starts_with("100") {
                        let mut option = std::ffi::OsString::from("--path=");
                        option.push(&change.path);
                        // As git writes the file to disk, which filters may change.
                        let whole = self
                            .command_in(place, "cat-file --filters")
                            .args([option.as_os_str(), version.object.as_ref()])
                            .run()
                            .await?;
                        if whole.starts_with(&written) {
                            answer = Some(OnDisk::CutShort);
                        }
                    }
                }
            }
            found.push(answer);
        }
        Ok(found)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Entry {
    Missing,
    File,
    Link,
    Folder,
    /// A pipe or a socket.
    Other,
}

/// Looks at `path` without following a link on the way: behind one is a different file.
fn look(root: &Path, path: &Path) -> Entry {
    let mut current = root.to_path_buf();
    let mut entry = Entry::Folder;
    for component in path.components() {
        if entry != Entry::Folder {
            return Entry::Missing;
        }
        current.push(component);
        entry = match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_file() => Entry::File,
            Ok(metadata) if metadata.is_symlink() => Entry::Link,
            Ok(metadata) if metadata.is_dir() => Entry::Folder,
            Ok(_) => Entry::Other,
            Err(_) => Entry::Missing,
        };
    }
    entry
}

/// What stands where `path` needs a folder.
fn blocked_by(root: &Path, path: &Path) -> Option<PathBuf> {
    let mut folders = path.ancestors().skip(1);
    let is_blocked = |folder: &&Path| !matches!(look(root, folder), Entry::Missing | Entry::Folder);
    folders.find(is_blocked).map(Path::to_path_buf)
}

fn holds_only(root: &Path, folder: &Path, changes: &[Change]) -> Result<bool> {
    let mut folders = vec![folder.to_path_buf()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(root.join(&folder))? {
            let entry = entry?;
            let path = folder.join(entry.file_name());
            if entry.file_type()?.is_dir() {
                folders.push(path);
            } else if !changes.iter().any(|change| change.path == path) {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

/// Removes the file and the folders that it leaves empty, as git does.
fn remove_file(root: &Path, path: &Path) -> Result<()> {
    std::fs::remove_file(root.join(path))
        .with_context(|| format!("Cannot remove {}", path.display()))?;
    for folder in path.ancestors().skip(1) {
        if folder.as_os_str().is_empty() || std::fs::remove_dir(root.join(folder)).is_err() {
            break;
        }
    }
    Ok(())
}

/// Git reads names that start with a quote as C strings, and the others up to the line's end.
fn quoted(path: &Path) -> Vec<u8> {
    let mut line = vec![b'"'];
    for byte in path.as_os_str().as_encoded_bytes() {
        match byte {
            b'"' | b'\\' => line.extend([b'\\', *byte]),
            b'\n' => line.extend(b"\\n"),
            _ => line.push(*byte),
        }
    }
    line.extend(b"\"\n");
    line
}

fn parse_changes(output: &[u8]) -> Result<Vec<Change>> {
    let mut changes = Vec::new();
    let mut entries = items(output);
    while let Some(entry) = entries.next() {
        let entry = std::str::from_utf8(entry)?;
        let mut fields = entry.trim_start_matches(':').split(' ');
        let (Some(old_mode), Some(new_mode), Some(old_object), Some(new_object), Some(path)) = (
            fields.next(),
            fields.next(),
            fields.next(),
            fields.next(),
            entries.next(),
        ) else {
            bail!("git listed a change as {entry:?}");
        };
        let version = |mode: &str, object: &str| Version {
            mode: mode.to_string(),
            object: object.to_string(),
        };
        changes.push(Change {
            path: PathBuf::try_from_bytes(path)?,
            old: version(old_mode, old_object),
            new: version(new_mode, new_object),
        });
    }
    Ok(changes)
}
