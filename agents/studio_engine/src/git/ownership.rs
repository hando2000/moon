//! What proves that a folder belongs to a thread. Nothing in it is changed or removed on the word
//! of its path alone: a person may have put something else there.

use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, ensure};

use super::{
    Git, hooks,
    nested::read_small,
    process::{Place, items, real_path},
};

/// In the registration of a worktree, which agents cannot write: the branch of the thread and the
/// identity of the folder. Git makes no such file, so a worktree without it is the person's.
const THREAD: &str = "moon-studio-thread";
/// Git writes this into the lock of a worktree that it has not finished creating.
const HALF_MADE: &str = "initializing";

impl Git {
    /// The folder of a thread, with the branch of that thread open in it.
    pub(super) fn thread_place(&self, worktree: &Path) -> Result<Place> {
        let place = self.place(worktree)?;
        let record = record(&place.git_dir)
            .with_context(|| format!("Studio did not make {}", worktree.display()))?;
        let branch = record.lines().next().unwrap_or_default();
        ensure_open(&place, branch)?;
        hooks::repair_link(&place)?;
        Ok(place)
    }

    /// Each worktree has its own copy of every submodule, commits included, and a commit of the
    /// thread holds no more than the name of one of them.
    pub(super) async fn ensure_submodules_are_saved(&self, worktree: &Path) -> Result<()> {
        let Some(git_dir) = self.registration(worktree)? else {
            return Ok(());
        };
        let mut folders = vec![(git_dir.join("modules"), self.common_dir()?.join("modules"))];
        while let Some((folder, persons)) = folders.pop() {
            if folder.join("HEAD").is_file() {
                ensure!(
                    self.is_saved(&folder, &persons).await?,
                    "In {}, the repository {} has commits or changes that are nowhere else. Push \
                     them or move them away, then try again.",
                    worktree.display(),
                    folder
                        .strip_prefix(&git_dir)?
                        .strip_prefix("modules")?
                        .display()
                );
                folders.push((folder.join("modules"), persons.join("modules")));
            } else if folder.is_dir() {
                for entry in std::fs::read_dir(&folder)? {
                    let entry = entry?;
                    folders.push((entry.path(), persons.join(entry.file_name())));
                }
            }
        }
        Ok(())
    }

    /// `persons` is the person's own copy, which stays.
    async fn is_saved(&self, git_dir: &Path, persons: &Path) -> Result<bool> {
        let place = |git_dir: &Path, work_tree: PathBuf| Place {
            git_dir: git_dir.to_path_buf(),
            work_tree,
        };
        let copy = place(git_dir, git_dir.to_path_buf());
        let work_tree = self
            .command_in(&copy, "config --get core.worktree")
            .name()
            .await?;
        // Without `.git` the thread has something else there, and commits that itself.
        if let Some(work_tree) = work_tree.map(|path| git_dir.join(path))
            && work_tree.join(".git").exists()
        {
            let status = "status --porcelain -z --no-renames --untracked-files=normal --ignore-submodules=dirty";
            let status = self.run_in(&place(git_dir, work_tree), status).await?;
            let is_deleted = |entry: &[u8]| entry.starts_with(b" D") || entry.starts_with(b"D ");
            if !items(&status).all(is_deleted) {
                return Ok(false);
            }
        }
        let commits = "rev-list --exclude=refs/tags/* --all --not --remotes";
        let commits = self.run_in(&copy, commits).await?;
        if commits.is_empty() || !persons.join("HEAD").is_file() {
            return Ok(commits.is_empty());
        }
        let persons = place(persons, persons.to_path_buf());
        let known = "cat-file --batch-check=%(objecttype)";
        let known = self.feed_in(&persons, known, commits).await?;
        Ok(!String::from_utf8_lossy(&known).contains("missing"))
    }

    /// Notes that the worktree at `path` is the thread's.
    pub(super) fn claim(&self, path: &Path, branch: &str) -> Result<Place> {
        let place = self.place(path)?;
        ensure_open(&place, branch)?;
        hooks::repair_link(&place)?;
        let identity = identity(&place.work_tree).unwrap_or_default();
        std::fs::write(
            place.git_dir.join(THREAD),
            format!("{branch}\n{identity}\n"),
        )?;
        Ok(place)
    }
}

fn record(git_dir: &Path) -> Option<String> {
    std::fs::read_to_string(git_dir.join(THREAD)).ok()
}

pub(super) fn is_half_made(git_dir: &Path) -> bool {
    std::fs::read_to_string(git_dir.join("locked")).is_ok_and(|reason| reason.trim() == HALF_MADE)
}

pub(super) fn is_a_threads(git_dir: &Path) -> bool {
    record(git_dir).is_some() || is_half_made(git_dir)
}

fn ensure_open(place: &Place, branch: &str) -> Result<()> {
    let head = std::fs::read_to_string(place.git_dir.join("HEAD"))?;
    ensure!(
        head.trim_end() == format!("ref: refs/heads/{branch}"),
        "{} is not on {branch} any more. Switch it back to {branch}, then try again.",
        place.work_tree.display()
    );
    Ok(())
}

/// Whether the folder is still the one that was registered: it says so itself, or its `.git` file
/// was changed and it is the very folder that Studio noted.
pub(super) fn is_registered_folder(git_dir: &Path, work_tree: &Path) -> bool {
    let link = read_small(&work_tree.join(".git"));
    let target = link
        .as_deref()
        .and_then(|link| link.strip_prefix("gitdir: "));
    target.is_some_and(|target| real_path(&work_tree.join(target.trim_end())) == real_path(git_dir))
        || record(git_dir)
            .zip(identity(work_tree))
            .is_some_and(|(record, identity)| record.lines().nth(1) == Some(identity.as_str()))
}

/// A folder made anew at the same path may get the same number, but not the same time.
fn identity(folder: &Path) -> Option<String> {
    let metadata = std::fs::symlink_metadata(folder).ok()?;
    let created = metadata.created().ok()?;
    let created = created.duration_since(std::time::UNIX_EPOCH).ok()?;
    #[cfg(unix)]
    let number = std::os::unix::fs::MetadataExt::ino(&metadata);
    #[cfg(not(unix))]
    let number = 0;
    Some(format!("{number} {}", created.as_nanos()))
}
