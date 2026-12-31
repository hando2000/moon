//! Finds repositories inside a worktree. Git only says what it tracks and what it ignores, and
//! opens none of them for that.

use std::{
    collections::{HashMap, HashSet},
    fs::File,
    io::Read as _,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result};
use util::paths::PathExt as _;

use super::{
    Git,
    process::{Place, items, path_list, paths, real_path},
};

const LARGEST_FILE: u64 = 1024 * 1024;

struct Folder {
    path: PathBuf,
    in_submodule: bool,
}

#[derive(Default)]
struct Scan {
    found: Vec<PathBuf>,
    /// Or a device: git would wait for something to read.
    has_pipe: bool,
    folders: Vec<Folder>,
}

impl Git {
    /// Goes down one level of folders at a time, so that git reads an ignore file only after it was
    /// seen to be a file.
    pub(super) async fn find_nested(&self, place: &Place) -> Result<Vec<PathBuf>> {
        let index = parse_index(&self.run_in(place, "ls-files --stage -z").await?)?;
        let mut found = Vec::new();
        let mut level = vec![Folder {
            path: PathBuf::new(),
            in_submodule: false,
        }];
        while !level.is_empty() {
            let place_to_scan = place.clone();
            let scan = tokio::task::spawn_blocking(move || scan(&place_to_scan, &level)).await??;
            found.extend(scan.found);
            if scan.has_pipe {
                break;
            }
            let mut others = Vec::new();
            level = Vec::new();
            for mut folder in scan.folders {
                let in_index = index.get(&fold(&folder.path));
                folder.in_submodule |= in_index == Some(&true);
                // A Mac may spell an accent in another way than git does.
                let is_unclear =
                    cfg!(target_os = "macos") && !folder.path.to_string_lossy().is_ascii();
                if folder.in_submodule || in_index.is_some() || is_unclear {
                    level.push(folder);
                } else {
                    others.push(folder);
                }
            }
            let ignored = self.ignored(place, &others).await?;
            others.retain(|folder| !ignored.contains(&folder.path));
            level.extend(others);
        }
        found.sort();
        Ok(found)
    }

    /// None when git cannot tell.
    async fn ignored(&self, place: &Place, folders: &[Folder]) -> Result<HashSet<PathBuf>> {
        if folders.is_empty() {
            return Ok(HashSet::new());
        }
        // `check-ignore` refuses to take paths literally. The dot keeps a colon from being special.
        let folders: Vec<_> = folders
            .iter()
            .map(|folder| Path::new(".").join(&folder.path))
            .collect();
        let answer = self
            .command_in(place, "check-ignore -z --stdin")
            .env("GIT_LITERAL_PATHSPECS", "0")
            .input(path_list(&folders))
            .answer()
            .await?;
        if answer.code != Some(0) {
            return Ok(HashSet::new());
        }
        let ignored = paths(&answer.stdout)?;
        Ok(ignored
            .iter()
            .filter_map(|path| path.strip_prefix(".").ok())
            .map(Path::to_path_buf)
            .collect())
    }
}

/// What git tracks and the folders above it, and whether each one is a submodule.
fn parse_index(list: &[u8]) -> Result<HashMap<String, bool>> {
    let mut index = HashMap::new();
    for entry in items(list) {
        let tab = entry.iter().position(|byte| *byte == b'\t');
        let path = tab.and_then(|tab| entry.get(tab + 1..));
        let path = PathBuf::try_from_bytes(path.context("git ls-files gave no path")?)?;
        *index.entry(fold(&path)).or_default() |= entry.starts_with(b"160000 ");
        for folder in path.ancestors().skip(1) {
            let folder = fold(folder);
            if index.contains_key(&folder) {
                break;
            }
            index.insert(folder, false);
        }
    }
    Ok(index)
}

/// Two names that a disk may take for the same are equal. Both ways, as some letters have a capital
/// that belongs to another letter.
pub(super) fn fold(path: &Path) -> String {
    path.to_string_lossy().to_uppercase().to_lowercase()
}

fn scan(place: &Place, folders: &[Folder]) -> Result<Scan> {
    let mut scan = Scan::default();
    for folder in folders {
        let absolute = place.work_tree.join(&folder.path);
        let entries = std::fs::read_dir(&absolute)
            .with_context(|| format!("Cannot look inside {}", absolute.display()))?;
        for entry in entries {
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = folder.path.join(entry.file_name());
            let name = plain_name(&entry.file_name().to_string_lossy());
            if path == Path::new(".git") {
                // In a linked worktree this is a file.
                if kind.is_dir() && place.git_dir.join("commondir").exists() {
                    scan.found.push(path);
                }
                continue;
            }
            let is_pipe = !kind.is_file() && !kind.is_dir() && !kind.is_symlink();
            if name.starts_with(".git") && is_pipe {
                scan.has_pipe = true;
                scan.found.push(path);
            } else if name == ".git" {
                if !is_own_submodule(place, &absolute) {
                    scan.found.push(path);
                }
            } else if kind.is_dir() {
                scan.folders.push(Folder {
                    path,
                    in_submodule: folder.in_submodule,
                });
            }
        }
    }
    Ok(scan)
}

/// In small letters, and without the invisible characters that HFS+ drops from names.
fn plain_name(name: &str) -> String {
    name.chars()
        .filter(|character| {
            !matches!(character, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{206a}'..='\u{206f}' | '\u{feff}')
        })
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Whether `.git` points into this worktree's own `modules`, which agents cannot write, at the
/// repository that says it belongs in this very folder.
fn is_own_submodule(place: &Place, folder: &Path) -> bool {
    let Some(link) = read_small(&folder.join(".git")) else {
        return false;
    };
    let Some(target) = link.strip_prefix("gitdir: ") else {
        return false;
    };
    let git_dir = real_path(&folder.join(target.trim_end()));
    git_dir.starts_with(real_path(&place.git_dir).join("modules"))
        && read_small(&git_dir.join("config")).is_some_and(|config| {
            config
                .lines()
                .filter_map(|line| line.trim().strip_prefix("worktree = "))
                .any(|worktree| {
                    real_path(&git_dir.join(worktree.trim_matches('"'))) == real_path(folder)
                })
        })
}

/// `None` for anything but a small text file. Git does not follow a link here either.
pub(super) fn read_small(path: &Path) -> Option<String> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > LARGEST_FILE {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(LARGEST_FILE).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disguised_names_are_found() {
        for name in [".git", ".GIT", ".gIt", ".g\u{200c}it"] {
            assert_eq!(plain_name(name), ".git");
        }
        for name in [".gitignore", ".github", "git", ".git~"] {
            assert_ne!(plain_name(name), ".git");
        }
    }
}
