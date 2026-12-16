use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result, bail};
use collections::{HashMap, HashSet};

use crate::BaselineSource;
use crate::ledger::{BlobKey, Ledger};

/// A file larger than this is never shadowed (Q12).
pub const SHADOW_FILE_LIMIT: u64 = 2 * 1024 * 1024;
/// All shadow copies of one turn together stay under this (Q12).
pub const SHADOW_TOTAL_LIMIT: u64 = 200 * 1024 * 1024;
/// Never shadowed outside git: build output and dependencies, regenerated rather than edited.
const EXCLUDED_DIRECTORIES: &[&str] = &[".git", "node_modules", "target"];

/// The baselines one turn can fall back on when a write arrives without a pre-write gate
/// (02a §1.4): L3 shadow copies taken at `begin_turn`, and L4 the git index.
#[derive(Clone, Debug, Default)]
pub struct TurnBaselines {
    /// Dirty or untracked files in git worktrees, and every file in other worktrees, copied at
    /// turn start.
    pub shadowed: HashMap<PathBuf, Shadow>,
    /// Files that needed a shadow but were over a limit. Their B is unknown (L5), and they must
    /// never fall back to the git index, which would drop the person's uncommitted text.
    pub unshadowed: HashSet<PathBuf>,
    /// The top level of every git repository the worktrees belong to.
    pub git_roots: Vec<PathBuf>,
    /// The roots of worktrees that are not in a git repository.
    pub plain_roots: Vec<PathBuf>,
    /// The turn's shadows ran past [`SHADOW_TOTAL_LIMIT`]; worth telling the person (Q12).
    pub over_budget: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Shadow {
    pub key: BlobKey,
    /// False when the file did not exist at turn start, so its B is empty.
    pub existed: bool,
}

/// A baseline found after the fact.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Fallback {
    pub source: BaselineSource,
    /// `None` when no baseline is known (L5).
    pub text: Option<String>,
    /// The file did not exist before the turn.
    pub created: bool,
}

impl TurnBaselines {
    /// Copy what the turn may need. Runs `git`, so call it off the main thread.
    pub async fn capture(ledger: &Ledger, worktrees: &[Arc<Path>]) -> Result<Self> {
        let mut baselines = Self::default();
        let mut budget = SHADOW_TOTAL_LIMIT;
        for worktree in worktrees {
            match git_top_level(worktree).await? {
                Some(top_level) => {
                    for (path, deleted) in dirty_files(&top_level, worktree).await? {
                        if deleted {
                            // Deleted in the working tree but still in the index: before the
                            // turn, the file did not exist.
                            let key = ledger.store_blob(b"")?;
                            baselines.shadowed.insert(
                                path,
                                Shadow {
                                    key,
                                    existed: false,
                                },
                            );
                        } else {
                            baselines.shadow(ledger, &path, &mut budget)?;
                        }
                    }
                    if !baselines.git_roots.contains(&top_level) {
                        baselines.git_roots.push(top_level);
                    }
                }
                None => {
                    for path in plain_files(worktree)? {
                        baselines.shadow(ledger, &path, &mut budget)?;
                    }
                    baselines.plain_roots.push(
                        worktree
                            .canonicalize()
                            .unwrap_or_else(|_| worktree.to_path_buf()),
                    );
                }
            }
        }
        Ok(baselines)
    }

    /// Where B comes from for a file the agent wrote without a pre-write gate.
    pub async fn fallback(&self, ledger: &Ledger, abs_path: &Path) -> Result<Fallback> {
        if let Some(shadow) = self.shadowed.get(abs_path) {
            let text = String::from_utf8(ledger.blob(&shadow.key)?)
                .context("the shadow copy is not text")?;
            return Ok(Fallback {
                source: BaselineSource::Shadow,
                text: Some(text),
                created: !shadow.existed,
            });
        }
        if self.unshadowed.contains(abs_path) {
            return Ok(Fallback {
                source: BaselineSource::Unavailable,
                text: None,
                created: false,
            });
        }
        if let Some(top_level) = self
            .git_roots
            .iter()
            .find(|root| abs_path.starts_with(root))
        {
            let text = index_text(top_level, abs_path).await?;
            return Ok(Fallback {
                source: BaselineSource::GitIndex,
                created: text.is_none(),
                text: Some(text.unwrap_or_default()),
            });
        }
        if let Some(root) = self
            .plain_roots
            .iter()
            .find(|root| abs_path.starts_with(root))
        {
            let excluded = abs_path
                .strip_prefix(root)
                .into_iter()
                .flat_map(Path::components)
                .any(|component| {
                    component
                        .as_os_str()
                        .to_str()
                        .is_some_and(|name| EXCLUDED_DIRECTORIES.contains(&name))
                });
            // Outside git every other file was a shadow candidate, so a file with no shadow did
            // not exist when the turn began.
            return Ok(if excluded {
                Fallback {
                    source: BaselineSource::Unavailable,
                    text: None,
                    created: false,
                }
            } else {
                Fallback {
                    source: BaselineSource::Shadow,
                    text: Some(String::new()),
                    created: true,
                }
            });
        }
        Ok(Fallback {
            source: BaselineSource::Unavailable,
            text: None,
            created: false,
        })
    }

    /// A person changed a file the session has not written yet: the shadow must follow, or B
    /// would predate their edit and Reject would throw it away.
    pub fn follow_person_edit(&mut self, ledger: &Ledger, abs_path: &Path) -> Result<()> {
        let tracked = self.shadowed.contains_key(abs_path)
            || self.unshadowed.contains(abs_path)
            || self
                .git_roots
                .iter()
                .chain(&self.plain_roots)
                .any(|root| abs_path.starts_with(root));
        if !tracked {
            return Ok(());
        }
        self.shadowed.remove(abs_path);
        self.unshadowed.remove(abs_path);
        // Edits made during a turn count against the turn's budget only once.
        let mut budget = SHADOW_FILE_LIMIT;
        self.shadow(ledger, abs_path, &mut budget)
    }

    fn shadow(&mut self, ledger: &Ledger, path: &Path, budget: &mut u64) -> Result<()> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let key = ledger.store_blob(b"")?;
                self.shadowed.insert(
                    path.to_path_buf(),
                    Shadow {
                        key,
                        existed: false,
                    },
                );
                return Ok(());
            }
            Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
        };
        if !metadata.is_file() {
            return Ok(());
        }
        let size = metadata.len();
        if size > SHADOW_FILE_LIMIT || size > *budget {
            if size <= SHADOW_FILE_LIMIT {
                self.over_budget = true;
            }
            self.unshadowed.insert(path.to_path_buf());
            return Ok(());
        }
        let content = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        *budget -= size;
        let key = ledger.store_blob(&content)?;
        self.shadowed
            .insert(path.to_path_buf(), Shadow { key, existed: true });
        Ok(())
    }
}

async fn git(top_level: &Path, args: &[&str]) -> Result<Option<Vec<u8>>> {
    let output = util::command::new_command("git")
        .arg("-C")
        .arg(top_level)
        .args(args)
        .output()
        .await
        .context("running git")?;
    Ok(output.status.success().then_some(output.stdout))
}

async fn git_top_level(worktree: &Path) -> Result<Option<PathBuf>> {
    let Some(output) = git(worktree, &["rev-parse", "--show-toplevel"]).await? else {
        return Ok(None);
    };
    let top_level = String::from_utf8(output).context("git printed a non-UTF-8 path")?;
    let top_level = PathBuf::from(top_level.trim_end_matches(['\n', '\r']));
    // git resolves symlinks in the path it prints; compare like with like.
    Ok(Some(top_level.canonicalize().unwrap_or(top_level)))
}

/// Files under `worktree` whose working copy differs from the index, or that are untracked,
/// with whether they are deleted from the working tree.
async fn dirty_files(top_level: &Path, worktree: &Path) -> Result<Vec<(PathBuf, bool)>> {
    let worktree = worktree
        .canonicalize()
        .unwrap_or_else(|_| worktree.to_path_buf());
    let output = git(
        top_level,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--untracked-files=all",
            "--no-renames",
        ],
    )
    .await?
    .context("git status failed")?;
    let mut files = Vec::new();
    for entry in output.split(|byte| *byte == 0) {
        let Some((status, path)) = entry.split_at_checked(3) else {
            continue;
        };
        // `XY path`: X is the index against HEAD, Y the working tree against the index. Only
        // the working tree matters here: where Y is blank, the index blob is the file.
        let working_tree = status.get(1).copied();
        if working_tree == Some(b' ') {
            continue;
        }
        let path = top_level.join(std::str::from_utf8(path).context("non-UTF-8 path")?);
        if path.starts_with(&worktree) {
            files.push((path, working_tree == Some(b'D')));
        }
    }
    Ok(files)
}

async fn index_text(top_level: &Path, abs_path: &Path) -> Result<Option<String>> {
    let relative = abs_path
        .strip_prefix(top_level)
        .context("path is outside the repository")?;
    let relative = relative
        .to_str()
        .context("non-UTF-8 path")?
        .replace(std::path::MAIN_SEPARATOR, "/");
    let listing = git(top_level, &["ls-files", "--stage", "-z", "--", &relative])
        .await?
        .context("git ls-files failed")?;
    if listing.is_empty() {
        return Ok(None);
    }
    let Some(content) = git(top_level, &["cat-file", "blob", &format!(":{relative}")]).await?
    else {
        bail!("git could not read the index entry for {relative}");
    };
    Ok(Some(
        String::from_utf8(content).context("the index holds a non-UTF-8 version")?,
    ))
}

fn plain_files(root: &Path) -> Result<Vec<PathBuf>> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(directory) = pending.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).with_context(|| format!("listing {}", directory.display()));
            }
        };
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() {
                let excluded = entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| EXCLUDED_DIRECTORIES.contains(&name));
                if !excluded {
                    pending.push(path);
                }
            } else if kind.is_file() {
                files.push(path);
            }
        }
    }
    files.sort();
    Ok(files)
}
