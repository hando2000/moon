//! Brings two branches together (ADR-29): the merge commit is made first, touching nothing, and a
//! fast-forward brings it in. Git may be killed at any moment of that, so what it leaves behind is
//! told apart from what the person did and put back.

use std::{
    collections::{HashMap, HashSet},
    fs::Metadata,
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
    nested::read_small,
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

impl Version {
    fn is_file(&self) -> bool {
        self.mode.starts_with("100")
    }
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

pub(super) fn lines(paths: &[PathBuf]) -> String {
    let paths: Vec<_> = paths
        .iter()
        .map(|path| path.display().to_string())
        .collect();
    paths.join("\n")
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
        let output = self
            .command()?
            .args(["worktree", "list", "--porcelain", "-z"])
            .run()
            .await?;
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

    async fn checkouts_of(&self, branch: &str) -> Result<Vec<PathBuf>> {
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
        let place = self.place(worktree)?;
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
        self.start_move(&place, &commit)?;
        // An ignored file here is something a build made, and the base now has its own.
        let forward = self.fast_forward(&place, &commit, true).await?;
        match forward {
            Forward::Done => {
                self.after_checkout(&place).await?;
                self.end_move(&place)?;
                Ok(UpdateResult::Merged { commit })
            }
            Forward::InTheWay(files) => {
                self.end_move(&place)?;
                bail!(
                    "The thread has changes that are not committed:\n{}",
                    lines(&files)
                )
            }
            Forward::Failed(answer) => {
                self.finish_interrupted_move(&place).await?;
                Err(answer.error())
            }
        }
    }

    /// Starts the conflicted merge on purpose so that Build can solve it. `commit` ends it.
    pub async fn open_conflict(&self, worktree: &Path, base: &str) -> Result<Vec<PathBuf>> {
        let place = self.place(worktree)?;
        self.finish_interrupted_move(&place).await?;
        let merge_head = place.git_dir.join("MERGE_HEAD");
        if !merge_head.exists() {
            let theirs = self.existing_tip(base).await?;
            let (tree, _) = self.preview(&place, &theirs).await?;
            self.start_move(&place, &tree)?;
            let answer = self
                .command_in(&place)
                .args(["merge", "--no-commit", "--no-ff", "--no-squash", "--quiet"])
                .args(["--no-autostash", "--no-verify-signatures", "--no-verify"])
                .args([&theirs])
                .answer()
                .await?;
            if !merge_head.exists() {
                self.finish_interrupted_move(&place).await?;
                return Err(answer.error());
            }
            self.after_checkout(&place).await?;
            self.end_move(&place)?;
        }
        self.unmerged(&place).await
    }

    async fn unmerged(&self, place: &Place) -> Result<Vec<PathBuf>> {
        let output = self
            .command_in(place)
            .args(["diff", "--name-only", "--diff-filter=U", "-z"])
            .run()
            .await?;
        paths(&output)
    }

    /// Staging a file is what tells git that its conflict is solved, so this comes before.
    pub(super) async fn files_with_conflict_markers(&self, place: &Place) -> Result<Vec<PathBuf>> {
        if !place.git_dir.join("MERGE_HEAD").exists() {
            return Ok(Vec::new());
        }
        let mut files = self.unmerged(place).await?;
        files.retain(|path| {
            let (_, OnDiskEntry::File) = look(&place.work_tree, path) else {
                return false;
            };
            std::fs::read(place.work_tree.join(path)).is_ok_and(|contents| {
                let has = |marker: &[u8]| {
                    contents
                        .split(|byte| *byte == b'\n')
                        .any(|line| line.starts_with(marker))
                };
                has(b"<<<<<<< ") && has(b">>>>>>> ")
            })
        });
        Ok(files)
    }

    /// The tree that merging `theirs` into the worktree gives, and the files in conflict.
    async fn preview(&self, place: &Place, theirs: &str) -> Result<(String, Vec<PathBuf>)> {
        let answer = self
            .command_in(place)
            // With `HEAD` the conflict markers are the ones that `git merge` writes.
            .args(["merge-tree", "--write-tree", "--name-only", "-z"])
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
        self.command()?
            .args(self.missing_identity().await?)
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
        if checkout != journal.checkout.as_ref() {
            // The journal names the folder that has to be looked at after a crash.
            return refuse(format!(
                "Another folder has {base_branch} open now. Merge again."
            ));
        }

        let Some(checkout) = checkout else {
            self.settle_branch(base_branch).await?;
            let answer = self
                .command()?
                .args(["update-ref", "-m", "moon: merge", &reference])
                .args([merge_commit, old_base])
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
        let in_the_way = self
            .work_in_the_way(&place, old_base, merge_commit, unsaved)
            .await?;
        if !in_the_way.is_empty() {
            return refuse(unsaved_work(&in_the_way));
        }
        let answer = match self.fast_forward(&place, merge_commit, false).await? {
            Forward::Done => return Ok(merged),
            Forward::InTheWay(files) => return refuse(unsaved_work(&files)),
            Forward::Failed(answer) => answer,
        };
        match self.tip(&reference).await? {
            Some(tip) if tip != *old_base && tip != *merge_commit => {
                return Ok(MergeResult::BaseMoved { to: tip });
            }
            _ => {}
        }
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

    /// Changes that git would not mind losing or does not know of.
    async fn work_in_the_way(
        &self,
        place: &Place,
        from: &str,
        to: &str,
        unsaved: &[PathBuf],
    ) -> Result<Vec<PathBuf>> {
        let deleted = self
            .command_in(place)
            .args(["diff-files", "--name-only", "--diff-filter=D", "-z"])
            .run()
            .await?;
        let deleted: HashSet<_> = paths(&deleted)?.into_iter().collect();
        let unsaved: HashSet<_> = unsaved
            .iter()
            .map(|path| {
                let path = place.work_tree.join(path);
                match (path.strip_prefix(&place.work_tree), real_path(&path)) {
                    (Ok(path), _) => path.to_path_buf(),
                    (Err(_), real) => real
                        .strip_prefix(&place.work_tree)
                        .map(Path::to_path_buf)
                        .unwrap_or(real),
                }
            })
            .collect();
        Ok(self
            .changes(place, from, to)
            .await?
            .into_iter()
            .filter(|change| {
                unsaved.contains(&change.path)
                    || (deleted.contains(&change.path) && change.new.mode != ABSENT)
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
            .command_in(place)
            .args(["merge", "--ff-only", "--quiet", "--no-squash", "--commit"])
            .args(["--no-autostash", "--no-verify-signatures", ignored])
            .args([commit])
            .answer()
            .await?;
        if answer.code == Some(0) {
            return Ok(Forward::Done);
        }
        // Git checks every file before it writes the first one, and lists what it found.
        let files: Vec<_> = answer
            .stderr
            .lines()
            .filter_map(|line| line.strip_prefix('\t'))
            .map(PathBuf::from)
            .collect();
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
        let place = journal
            .checkout
            .as_ref()
            .and_then(|checkout| self.place(checkout).ok());
        match &place {
            Some(place) => self.settle(place, Some(branch), Some(commit)).await?,
            None => self.settle_branch(branch).await?,
        }
        let base = self.tip(&reference).await?;
        if let Some(base) = base
            && self.contains(&base, commit).await?
        {
            return Ok(Concluded::Merged);
        }
        if let Some(place) = place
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
    async fn finish_interrupted_move(&self, place: &Place) -> Result<()> {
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
        self.after_checkout(place).await?;
        self.end_move(place)
    }

    async fn changes(&self, place: &Place, from: &str, to: &str) -> Result<Vec<Change>> {
        let output = self
            .command_in(place)
            .args(["diff-tree", "-r", "-z", "--raw", "--no-abbrev"])
            .args(["--no-renames", from, to])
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
            .command_in(place)
            .args(["diff-index", "--cached", "--raw", "-z", "--no-abbrev"])
            .args(["--no-renames", "HEAD", "--"])
            .run()
            .await?;
        let staged: HashMap<_, _> = parse_changes(&staged)?
            .into_iter()
            .map(|change| (change.path, change.new))
            .collect();

        let mut others = Vec::new();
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
        let mut unseen = HashSet::new();
        if on_disk.contains(&Some(OnDisk::Missing)) {
            unseen = self.left_out_of_checkout(place).await?;
        }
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
                if wanted
                    && *on_disk != Some(OnDisk::Old)
                    && change.old.mode != SUBMODULE
                    && !unseen.contains(&change.path)
                {
                    restored.push(change.path.clone());
                }
            }
        }
        self.command_in(place)
            .args(["update-index", "--replace", "-z", "--index-info"])
            .input(index)
            .run()
            .await?;
        self.command_in(place)
            .args(["checkout-index", "--force", "--index", "--quiet"])
            .args(["-z", "--stdin"])
            .input(path_list(&restored))
            .run()
            .await?;
        if !unseen.is_empty() {
            let unseen = changes
                .iter()
                .map(|change| &change.path)
                .filter(|path| unseen.contains(*path));
            self.command_in(place)
                .args(["update-index", "--skip-worktree", "-z", "--stdin"])
                .input(path_list(unseen))
                .run()
                .await?;
        }
        std::fs::remove_file(&marker)?;
        Ok(Vec::new())
    }

    /// Files that a sparse checkout does not write.
    async fn left_out_of_checkout(&self, place: &Place) -> Result<HashSet<PathBuf>> {
        let list = self
            .command_in(place)
            .args(["ls-files", "-t", "-z"])
            .run()
            .await?;
        items(&list)
            .filter_map(|entry| entry.strip_prefix(b"S "))
            .map(PathBuf::try_from_bytes)
            .collect()
    }

    /// What the disk holds for each change. `None` is something that git did not write.
    async fn classify(
        &self,
        place: &Place,
        changes: &[Change],
        old_may_be_cut_short: bool,
    ) -> Result<Vec<Option<OnDisk>>> {
        let mut found = Vec::new();
        let mut hashed = Vec::new();
        for change in changes {
            let (path, entry) = look(&place.work_tree, &change.path);
            found.push(match entry {
                OnDiskEntry::Missing => Some(OnDisk::Missing),
                OnDiskEntry::Folder if change.old.mode == SUBMODULE => Some(OnDisk::Old),
                // The files inside are changes of their own, unless the person added one.
                OnDiskEntry::Folder => {
                    holds_only(&place.work_tree, &change.path, changes)?.then_some(OnDisk::Missing)
                }
                OnDiskEntry::Link => {
                    let target = std::fs::read_link(&path)?;
                    let target = target.as_os_str().as_encoded_bytes();
                    let mut answer = None;
                    for (version, kind) in [(&change.new, OnDisk::New), (&change.old, OnDisk::Old)]
                    {
                        if version.mode == LINK
                            && self.contents(place, version, None).await? == target
                        {
                            answer = Some(kind);
                        }
                    }
                    answer
                }
                OnDiskEntry::File => {
                    hashed.push(found.len());
                    None
                }
                OnDiskEntry::Other => None,
            });
        }

        let mut names = Vec::new();
        for index in &hashed {
            if let Some(change) = changes.get(*index) {
                names.extend_from_slice(&quoted(&change.path));
            }
        }
        let hashes = self
            .command_in(place)
            .args(["hash-object", "--stdin-paths"])
            .input(names)
            .text()
            .await?;
        ensure!(
            hashes.lines().count() == hashed.len(),
            "git hash-object did not answer for every file"
        );
        for (index, hash) in hashed.into_iter().zip(hashes.lines()) {
            let (Some(change), Some(slot)) = (changes.get(index), found.get_mut(index)) else {
                continue;
            };
            *slot = if change.old.is_file() && change.old.object == hash {
                Some(OnDisk::Old)
            } else if change.new.is_file() && change.new.object == hash {
                Some(OnDisk::New)
            } else {
                let written = std::fs::read(place.work_tree.join(&change.path))?;
                let mut cut_short = false;
                for (version, possible) in
                    [(&change.new, true), (&change.old, old_may_be_cut_short)]
                {
                    cut_short |= possible
                        && version.is_file()
                        && self
                            .contents(place, version, Some(&change.path))
                            .await?
                            .starts_with(&written);
                }
                cut_short.then_some(OnDisk::CutShort)
            };
        }
        Ok(found)
    }

    /// With a path, as git writes the file to disk there.
    async fn contents(
        &self,
        place: &Place,
        version: &Version,
        path: Option<&Path>,
    ) -> Result<Vec<u8>> {
        let command = self.command_in(place).args(["cat-file"]);
        match path {
            Some(path) => {
                let mut option = std::ffi::OsString::from("--path=");
                option.push(path);
                command.args(["--filters".as_ref(), option.as_os_str()])
            }
            None => command.args(["blob"]),
        }
        .args([&version.object])
        .run()
        .await
    }
}

enum OnDiskEntry {
    Missing,
    File,
    Link,
    Folder,
    Other,
}

/// Looks at `path` without following a link on the way: behind one is a different file.
fn look(root: &Path, path: &Path) -> (PathBuf, OnDiskEntry) {
    let mut current = root.to_path_buf();
    let mut entry: Option<Metadata> = None;
    for component in path.components() {
        if entry.is_some_and(|metadata| !metadata.is_dir()) {
            return (root.join(path), OnDiskEntry::Missing);
        }
        current.push(component);
        entry = std::fs::symlink_metadata(&current).ok();
        if entry.is_none() {
            return (root.join(path), OnDiskEntry::Missing);
        }
    }
    let kind = match entry {
        None => OnDiskEntry::Missing,
        Some(metadata) if metadata.is_file() => OnDiskEntry::File,
        Some(metadata) if metadata.is_symlink() => OnDiskEntry::Link,
        Some(metadata) if metadata.is_dir() => OnDiskEntry::Folder,
        Some(_) => OnDiskEntry::Other,
    };
    (current, kind)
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
