use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use anyhow::{Context as _, Result, bail};
use collections::{HashMap, HashSet};
use futures::{AsyncReadExt as _, AsyncWriteExt as _};
use util::ResultExt as _;

use crate::BaselineSource;
use crate::checkpoints::{FileState, NotCapturedReason, read_state};
use crate::ledger::{BlobKey, BlobPin, Ledger, ScratchPath};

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
    worktrees: Vec<PathBuf>,
    /// A copy of each repository's index at turn start. The agent can stage or commit during
    /// the turn, after which the live index no longer says what the files held before it.
    indexes: HashMap<PathBuf, Arc<ScratchPath>>,
    /// Size and modification time of the files in `unshadowed`, the only way to tell whether
    /// the turn changed them.
    stamps: HashMap<PathBuf, (u64, Option<SystemTime>)>,
    /// Shadow copies have no row in the ledger, so these keep garbage collection off them.
    pins: Vec<Arc<BlobPin>>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Shadow {
    pub key: BlobKey,
    /// False when the file did not exist at turn start, so its B is empty.
    pub existed: bool,
    pub(crate) mode: Option<u32>,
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
            let canonical = worktree
                .canonicalize()
                .unwrap_or_else(|_| worktree.to_path_buf());
            baselines.worktrees.push(canonical.clone());
            match git_top_level(worktree).await? {
                Some(top_level) => {
                    if !baselines.indexes.contains_key(&top_level)
                        && let Some(index) = copy_index(ledger, &top_level).await.log_err()
                    {
                        baselines.indexes.insert(top_level.clone(), Arc::new(index));
                    }
                    for (path, deleted) in dirty_files(&top_level, worktree, None).await? {
                        if deleted {
                            // Deleted in the working tree but still in the index: before the
                            // turn, the file did not exist.
                            let key = baselines.store(ledger, b"")?;
                            baselines.shadowed.insert(
                                path,
                                Shadow {
                                    key,
                                    existed: false,
                                    mode: None,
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
                    // Writes are looked up by canonical path, so the shadows need the same root.
                    for path in plain_files(&canonical)? {
                        baselines.shadow(ledger, &path, &mut budget)?;
                    }
                    baselines.plain_roots.push(canonical);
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
            let excluded = is_excluded(root, abs_path);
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

    /// What each file held when the turn began, byte for byte as the working tree had it.
    /// Unlike [`TurnBaselines::fallback`], a file that cannot be accounted for is never taken
    /// for a new one: a rewind deletes files the turn created.
    pub(crate) async fn start_states(
        &self,
        ledger: &Ledger,
        paths: &[PathBuf],
    ) -> Result<HashMap<PathBuf, FileState>> {
        let unknown = FileState::Uncaptured(NotCapturedReason::NoEarlierCopy);
        let mut states = HashMap::default();
        let mut in_git: HashMap<&PathBuf, Vec<&PathBuf>> = HashMap::default();
        for path in paths {
            let state = if let Some(shadow) = self.shadowed.get(path) {
                if !shadow.existed {
                    FileState::Missing
                } else {
                    match String::from_utf8(ledger.blob(&shadow.key)?) {
                        Ok(text) => FileState::Text {
                            text,
                            mode: shadow.mode,
                        },
                        Err(_) => FileState::Uncaptured(NotCapturedReason::NotText),
                    }
                }
            } else if self.unshadowed.contains(path) {
                let too_large = self
                    .stamps
                    .get(path)
                    .is_some_and(|(size, _)| *size > SHADOW_FILE_LIMIT);
                FileState::Uncaptured(if too_large {
                    NotCapturedReason::TooLarge
                } else {
                    NotCapturedReason::TurnLimit
                })
            } else if !self.worktrees.iter().any(|root| path.starts_with(root)) {
                unknown.clone()
            } else if let Some(top_level) = self
                .git_roots
                .iter()
                .filter(|root| path.starts_with(root))
                .max_by_key(|root| root.components().count())
            {
                in_git.entry(top_level).or_default().push(path);
                continue;
            } else if self
                .plain_roots
                .iter()
                .any(|root| path.starts_with(root) && !is_excluded(root, path))
            {
                FileState::Missing
            } else {
                unknown.clone()
            };
            states.insert(path.clone(), state);
        }
        for (top_level, paths) in in_git {
            match self.indexes.get(top_level) {
                Some(index) => {
                    states.extend(index_states(ledger, top_level, index.path(), &paths).await?)
                }
                None => states.extend(
                    paths
                        .into_iter()
                        .map(|path| (path.clone(), unknown.clone())),
                ),
            }
        }
        Ok(states)
    }

    /// Every file that may differ from what it held when the turn began, whoever changed it.
    pub(crate) async fn changed_candidates(&self) -> Result<Vec<PathBuf>> {
        let mut candidates: HashSet<PathBuf> = self.shadowed.keys().cloned().collect();
        candidates.extend(
            self.unshadowed
                .iter()
                .filter(|path| self.stamps.get(*path) != Some(&stamp(path)))
                .cloned(),
        );
        for worktree in &self.worktrees {
            let top_level = self
                .indexes
                .iter()
                .filter(|(root, _)| worktree.starts_with(root))
                .max_by_key(|(root, _)| root.components().count());
            if let Some((top_level, index)) = top_level {
                for (path, _) in dirty_files(top_level, worktree, Some(index.path())).await? {
                    if !self.unshadowed.contains(&path) {
                        candidates.insert(path);
                    }
                }
            }
        }
        for root in &self.plain_roots {
            candidates.extend(
                plain_files(root)?
                    .into_iter()
                    .filter(|path| !self.unshadowed.contains(path)),
            );
        }
        let mut candidates: Vec<_> = candidates.into_iter().collect();
        candidates.sort();
        Ok(candidates)
    }

    /// Whether the file still holds exactly the shadow taken of it, whatever its content.
    pub(crate) fn is_unchanged(&self, path: &Path) -> bool {
        let Some(shadow) = self.shadowed.get(path) else {
            return false;
        };
        match fs::symlink_metadata(path) {
            Ok(metadata) => {
                shadow.existed
                    && metadata.is_file()
                    && metadata.len() <= SHADOW_FILE_LIMIT
                    && fs::read(path)
                        .is_ok_and(|content| crate::content_hash(&content) == shadow.key.0)
            }
            Err(error) => !shadow.existed && error.kind() == std::io::ErrorKind::NotFound,
        }
    }

    fn store(&mut self, ledger: &Ledger, content: &[u8]) -> Result<BlobKey> {
        let pin = ledger.store_pinned_blob(content)?;
        let key = pin.key().clone();
        self.pins.push(Arc::new(pin));
        Ok(key)
    }

    fn shadow(&mut self, ledger: &Ledger, path: &Path, budget: &mut u64) -> Result<()> {
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                let key = self.store(ledger, b"")?;
                self.shadowed.insert(
                    path.to_path_buf(),
                    Shadow {
                        key,
                        existed: false,
                        mode: None,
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
            self.stamps.insert(path.to_path_buf(), stamp(path));
            return Ok(());
        }
        let content = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
        *budget -= size;
        let key = self.store(ledger, &content)?;
        self.shadowed.insert(
            path.to_path_buf(),
            Shadow {
                key,
                existed: true,
                mode: crate::checkpoints::mode_of(&metadata),
            },
        );
        Ok(())
    }
}

fn is_excluded(root: &Path, abs_path: &Path) -> bool {
    abs_path
        .strip_prefix(root)
        .into_iter()
        .flat_map(Path::components)
        .any(|component| {
            component
                .as_os_str()
                .to_str()
                .is_some_and(|name| EXCLUDED_DIRECTORIES.contains(&name))
        })
}

fn stamp(path: &Path) -> (u64, Option<SystemTime>) {
    fs::symlink_metadata(path).map_or((0, None), |metadata| {
        (metadata.len(), metadata.modified().ok())
    })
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

/// Run git against a copy of the index, with NUL-separated `input` on its standard input.
async fn git_at_index(
    top_level: &Path,
    index: &Path,
    args: &[&str],
    input: &[u8],
) -> Result<(Option<i32>, Vec<u8>)> {
    let mut child = util::command::new_command("git")
        .arg("-C")
        .arg(top_level)
        .args(args)
        .env("GIT_INDEX_FILE", index)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .stdin(util::command::Stdio::piped())
        .stdout(util::command::Stdio::piped())
        .stderr(util::command::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .context("running git")?;
    let mut stdin = child.stdin.take().context("git has no standard input")?;
    let mut stdout = child.stdout.take().context("git has no standard output")?;
    let write = async move {
        // Git exits early on bad input; its exit status says so better than the broken pipe.
        stdin.write_all(input).await.ok();
        stdin.close().await.ok();
        drop(stdin);
    };
    let mut output = Vec::new();
    let ((), read) = futures::join!(write, stdout.read_to_end(&mut output));
    read.context("reading git's output")?;
    let status = child.status().await.context("waiting for git")?;
    Ok((status.code(), output))
}

async fn copy_index(ledger: &Ledger, top_level: &Path) -> Result<ScratchPath> {
    let output = git(top_level, &["rev-parse", "--git-path", "index"])
        .await?
        .context("git has no index path")?;
    let index = String::from_utf8(output).context("git printed a non-UTF-8 path")?;
    let index = top_level.join(index.trim_end_matches(['\n', '\r']));
    let copy = ledger.scratch_path()?;
    match fs::copy(&index, copy.path()) {
        Ok(_) => {
            // Git decides whether an entry could have changed in the same instant the index was
            // written by comparing with the index's own time, so the copy has to keep it.
            let modified = fs::metadata(&index)?.modified()?;
            fs::OpenOptions::new()
                .write(true)
                .open(copy.path())?
                .set_modified(modified)?;
        }
        // A repository with nothing staged yet has no index; git reads a missing one as empty.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).with_context(|| format!("copying {}", index.display())),
    }
    Ok(copy)
}

/// What clean files held, from a copy of the index. Git writes them out itself, so line-ending
/// and other checkout conversions match the working tree.
async fn index_states(
    ledger: &Ledger,
    top_level: &Path,
    index: &Path,
    paths: &[&PathBuf],
) -> Result<Vec<(PathBuf, FileState)>> {
    let unknown = FileState::Uncaptured(NotCapturedReason::NoEarlierCopy);
    let mut states = Vec::with_capacity(paths.len());
    let mut wanted: HashMap<String, &PathBuf> = HashMap::default();
    for path in paths {
        let in_nested_repository = path
            .ancestors()
            .skip(1)
            .take_while(|ancestor| *ancestor != top_level)
            .any(|ancestor| ancestor.join(".git").exists());
        let relative = path
            .strip_prefix(top_level)
            .ok()
            .and_then(Path::to_str)
            .map(|relative| relative.replace(std::path::MAIN_SEPARATOR, "/"));
        match relative {
            Some(relative) if !in_nested_repository => {
                wanted.insert(relative, path);
            }
            _ => states.push((path.to_path_buf(), unknown.clone())),
        }
    }

    let mut list_arguments = vec!["--literal-pathspecs", "ls-files", "--stage", "-z", "--"];
    // A long list would not fit on a command line; then list everything.
    if wanted.len() <= 100 {
        list_arguments.extend(wanted.keys().map(String::as_str));
    }
    let (status, listing) = git_at_index(top_level, index, &list_arguments, b"").await?;
    if status != Some(0) {
        bail!("git ls-files failed");
    }
    let mut tracked = HashSet::default();
    let mut export_input = Vec::new();
    for entry in listing.split(|byte| *byte == 0) {
        let Some((details, name)) = std::str::from_utf8(entry)
            .ok()
            .and_then(|entry| entry.split_once('\t'))
        else {
            continue;
        };
        let Some(path) = wanted.get(name) else {
            continue;
        };
        if !tracked.insert(name.to_owned()) {
            continue;
        }
        if details.ends_with(" 0") && !details.starts_with("160000") {
            export_input.extend_from_slice(name.as_bytes());
            export_input.push(0);
        } else {
            // A merge conflict has several versions, and a submodule has no content.
            states.push((path.to_path_buf(), unknown.clone()));
        }
    }
    if !export_input.is_empty() {
        let export = ledger.scratch_path()?;
        fs::create_dir_all(export.path())?;
        let prefix = format!(
            "--prefix={}/",
            export.path().to_str().context("non-UTF-8 path")?
        );
        git_at_index(
            top_level,
            index,
            &["checkout-index", "-q", "-f", &prefix, "-z", "--stdin"],
            &export_input,
        )
        .await?;
        for name in export_input.split(|byte| *byte == 0) {
            let Some((name, path)) = std::str::from_utf8(name)
                .ok()
                .and_then(|name| wanted.get_key_value(name))
            else {
                continue;
            };
            let state = match read_state(&export.path().join(name))? {
                // Git could not write it out, for example because a filter failed.
                FileState::Missing => unknown.clone(),
                state => state,
            };
            states.push((path.to_path_buf(), state));
        }
    }

    let untracked: Vec<&String> = wanted
        .keys()
        .filter(|name| !tracked.contains(*name))
        .collect();
    if !untracked.is_empty() {
        let mut input = Vec::new();
        for name in &untracked {
            input.extend_from_slice(name.as_bytes());
            input.push(0);
        }
        let (status, output) =
            git_at_index(top_level, index, &["check-ignore", "-z", "--stdin"], &input).await?;
        let ignored: HashSet<&[u8]> = output.split(|byte| *byte == 0).collect();
        // Untracked files that existed were shadowed; an ignored one was never looked at.
        let answered = matches!(status, Some(0 | 1));
        for name in untracked {
            if let Some(path) = wanted.get(name) {
                let state = if answered && !ignored.contains(name.as_bytes()) {
                    FileState::Missing
                } else {
                    unknown.clone()
                };
                states.push((path.to_path_buf(), state));
            }
        }
    }
    Ok(states)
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
async fn dirty_files(
    top_level: &Path,
    worktree: &Path,
    index: Option<&Path>,
) -> Result<Vec<(PathBuf, bool)>> {
    let worktree = worktree
        .canonicalize()
        .unwrap_or_else(|_| worktree.to_path_buf());
    let arguments = [
        "status",
        "--porcelain=v1",
        "-z",
        "--untracked-files=all",
        "--no-renames",
    ];
    let output = match index {
        Some(index) => {
            let (status, output) = git_at_index(top_level, index, &arguments, b"").await?;
            (status == Some(0)).then_some(output)
        }
        None => git(top_level, &arguments).await?,
    }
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
