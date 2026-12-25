use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Component, Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result, bail, ensure};
use ignore::WalkBuilder;
use sha2::{Digest as _, Sha256};

/// A project this large is more likely a data folder than something to copy after every turn.
const SOURCE_LIMIT_BYTES: u64 = 2 * 1024 * 1024 * 1024;
/// Shows that a folder is a copy, whose files may be replaced and deleted.
const MARKER: &str = ".moon-copy";
const UNUSED_AFTER: Duration = Duration::from_secs(14 * 24 * 60 * 60);
/// Installed dependencies. Git ignores them, checks need them, and the sandbox keeps the
/// originals read-only, so the copy links to them.
const DEPENDENCIES: &[&str] = &["node_modules", ".venv", "venv", "vendor"];

/// A file's text in the copy, or `None` when the copy must not have the file.
pub type FileText = Option<String>;
/// Files that differ from the project, by path relative to it.
pub type Overlay = BTreeMap<PathBuf, FileText>;

/// Deletes copies that no check has used for two weeks. They hold nothing that is not also in the
/// project, apart from what tests wrote.
pub fn remove_unused_copies(copies: &Path, now: SystemTime) -> Result<()> {
    let entries = match fs::read_dir(copies) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).with_context(|| format!("reading {}", copies.display()));
        }
    };
    for entry in entries {
        let holder = entry?.path();
        // Opening a copy writes the marker again.
        let Ok(marker) = fs::symlink_metadata(holder.join(MARKER)) else {
            continue;
        };
        if now
            .duration_since(marker.modified()?)
            .is_ok_and(|unused| unused > UNUSED_AFTER)
        {
            fs::remove_dir_all(&holder)
                .with_context(|| format!("removing {}", holder.display()))?;
        }
    }
    Ok(())
}

/// A lasting copy of a project for running checks in, outside the project.
///
/// Files are rewritten only when they differ, so that build tools rebuild only what changed.
#[derive(Clone, Debug)]
pub struct ProjectCopy {
    source: PathBuf,
    root: PathBuf,
}

impl ProjectCopy {
    pub fn open(source: &Path, copies: &Path) -> Result<Self> {
        let source = source
            .canonicalize()
            .with_context(|| format!("opening {}", source.display()))?;
        fs::create_dir_all(copies).with_context(|| format!("creating {}", copies.display()))?;
        let copies = copies.canonicalize()?;
        ensure!(
            !copies.starts_with(&source) && !source.starts_with(&copies),
            "the copy must stay outside {}",
            source.display()
        );
        let digest = Sha256::digest(source.as_os_str().as_encoded_bytes());
        let name: String = digest
            .iter()
            .take(16)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let holder = copies.join(name);
        // The folder keeps the project's name, because some tools print or depend on it.
        let root = holder.join(source.file_name().unwrap_or(source.as_os_str()));
        let marker = holder.join(MARKER);
        if holder.exists() {
            ensure!(
                marker.exists(),
                "{} has files Moon did not create",
                holder.display()
            );
        } else {
            fs::create_dir_all(&holder)?;
        }
        fs::write(&marker, source.as_os_str().as_encoded_bytes())?;
        fs::create_dir_all(&root)?;
        Ok(Self { source, root })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Makes the copy hold the project's files as they are now, except for `overlay`.
    pub fn sync(&self, overlay: &Overlay) -> Result<()> {
        let mut wanted = BTreeSet::new();
        let mut total = 0;
        for (path, link) in self.files(&self.source)? {
            if overlay.contains_key(&path) {
                continue;
            }
            let source = self.source.join(&path);
            if link {
                if self.copy_link(&source, &path)? {
                    wanted.insert(path);
                }
                continue;
            }
            // It can disappear between the listing and here while an agent is at work.
            let content = match fs::read(&source) {
                Ok(content) => content,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => {
                    return Err(error).with_context(|| format!("reading {}", source.display()));
                }
            };
            total += content.len() as u64;
            ensure!(
                total <= SOURCE_LIMIT_BYTES,
                "the project is over 2 GB, too large to copy"
            );
            self.write(&path, &content)?;
            #[cfg(unix)]
            self.copy_mode(&source, &path)?;
            wanted.insert(path);
        }
        for (path, text) in overlay {
            if let Some(text) = text {
                self.write(path, text.as_bytes())?;
                wanted.insert(path.clone());
            }
        }
        for (path, _) in self.files(&self.root)? {
            if !wanted.contains(&path) {
                self.remove(&path)?;
            }
        }
        self.link_dependencies()
    }

    /// Changes a few files of a copy that is in step with the project, and returns what they held.
    pub fn replace(&self, files: &Overlay) -> Result<Overlay> {
        let mut earlier = Overlay::new();
        for (path, text) in files {
            let before = match fs::read_to_string(self.checked(path)?) {
                Ok(before) => Some(before),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => return Err(error.into()),
            };
            earlier.insert(path.clone(), before);
            match text {
                Some(text) => self.write(path, text.as_bytes())?,
                None => self.remove(path)?,
            }
        }
        Ok(earlier)
    }

    /// Files Git would track or offer to, relative to `root`, and whether each is a link. What a
    /// build leaves in ignored folders of the copy is therefore neither listed nor deleted.
    fn files(&self, root: &Path) -> Result<Vec<(PathBuf, bool)>> {
        let mut files = Vec::new();
        let walk = WalkBuilder::new(root)
            .hidden(false)
            // The copy is not a repository, and must follow the same rules as the project.
            .require_git(false)
            .parents(false)
            .git_global(false)
            .filter_entry(|entry| entry.file_name() != ".git")
            .build();
        for entry in walk {
            let entry = entry?;
            let Some(kind) = entry.file_type() else {
                continue;
            };
            if kind.is_file() || kind.is_symlink() {
                let path = entry.path().strip_prefix(root)?.to_path_buf();
                files.push((path, kind.is_symlink()));
            }
        }
        Ok(files)
    }

    /// Where `path` is in the copy. Commands can write there, and a link one of them left behind
    /// would send Moon's own writes, which no sandbox confines, somewhere else.
    fn checked(&self, path: &Path) -> Result<PathBuf> {
        let mut place = self.root.clone();
        let mut parts = path.components().peekable();
        while let Some(part) = parts.next() {
            let Component::Normal(name) = part else {
                bail!("{} is outside the project", path.display());
            };
            place.push(name);
            let is_last = parts.peek().is_none();
            match fs::symlink_metadata(&place) {
                Ok(metadata) if metadata.is_symlink() => fs::remove_file(&place)?,
                Ok(metadata) if is_last && metadata.is_dir() => fs::remove_dir_all(&place)?,
                Ok(metadata) if !is_last && !metadata.is_dir() => fs::remove_file(&place)?,
                Ok(_) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        Ok(place)
    }

    fn write(&self, path: &Path, content: &[u8]) -> Result<()> {
        let place = self.checked(path)?;
        let unchanged = fs::metadata(&place)
            .is_ok_and(|metadata| metadata.len() == content.len() as u64)
            && fs::read(&place)? == content;
        if unchanged {
            return Ok(());
        }
        if let Some(parent) = place.parent() {
            fs::create_dir_all(parent)?;
        }
        // It gets the current time even when the project's file is older. Build tools compare
        // times, and would take text that went back for text that did not change.
        fs::write(&place, content).with_context(|| format!("writing {}", place.display()))
    }

    fn remove(&self, path: &Path) -> Result<()> {
        match fs::remove_file(self.checked(path)?) {
            Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error.into()),
            _ => Ok(()),
        }
    }

    #[cfg(unix)]
    fn copy_mode(&self, source: &Path, path: &Path) -> Result<()> {
        use std::os::unix::fs::PermissionsExt as _;
        let place = self.checked(path)?;
        let executable =
            fs::metadata(source).is_ok_and(|metadata| metadata.permissions().mode() & 0o111 != 0);
        let mode = if executable { 0o755 } else { 0o644 };
        if fs::metadata(&place)?.permissions().mode() & 0o777 != mode {
            fs::set_permissions(&place, fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    }

    /// Only links that stay in the project are copied. Returns whether this one was.
    fn copy_link(&self, source: &Path, path: &Path) -> Result<bool> {
        let target = fs::read_link(source)?;
        let inside = target.is_relative()
            && source
                .canonicalize()
                .is_ok_and(|target| target.starts_with(&self.source));
        if inside {
            link(&target, &self.checked(path)?)?;
        }
        Ok(inside)
    }

    fn link_dependencies(&self) -> Result<()> {
        for name in DEPENDENCIES {
            let source = self.source.join(name);
            let place = self.root.join(name);
            if source.is_dir() && fs::symlink_metadata(&place).is_err() {
                link(&source, &place)?;
            }
        }
        Ok(())
    }
}

fn link(target: &Path, place: &Path) -> Result<()> {
    if let Some(parent) = place.parent() {
        fs::create_dir_all(parent)?;
    }
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, place)?;
    #[cfg(windows)]
    if target.is_dir() {
        std::os::windows::fs::symlink_dir(target, place)?;
    } else {
        std::os::windows::fs::symlink_file(target, place)?;
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn project(files: &[(&str, &str)]) -> (tempfile::TempDir, ProjectCopy) {
        let directory = tempfile::tempdir().expect("directory");
        let source = directory.path().join("project");
        for (name, text) in files {
            let path = source.join(name);
            fs::create_dir_all(path.parent().expect("parent")).expect("folder");
            fs::write(path, text).expect("file");
        }
        let copy = ProjectCopy::open(&source, &directory.path().join("copies")).expect("copy");
        (directory, copy)
    }

    fn read(copy: &ProjectCopy, name: &str) -> Option<String> {
        fs::read_to_string(copy.root().join(name)).ok()
    }

    fn overlay(files: &[(&str, Option<&str>)]) -> Overlay {
        files
            .iter()
            .map(|(name, text)| (name.into(), text.map(str::to_owned)))
            .collect()
    }

    #[test]
    fn the_copy_follows_the_project_and_keeps_what_was_built() {
        let (directory, copy) = project(&[
            (".gitignore", "/out\n"),
            ("src/a.rs", "a"),
            ("src/b.rs", "b"),
            ("out/huge", "not copied"),
            (".git/config", "not copied"),
        ]);
        let source = directory.path().join("project");
        copy.sync(&Overlay::new()).expect("sync");
        assert_eq!(read(&copy, "src/a.rs").as_deref(), Some("a"));
        assert_eq!(read(&copy, "out/huge"), None);
        assert_eq!(read(&copy, ".git/config"), None);

        fs::create_dir_all(copy.root().join("out")).expect("build folder");
        fs::write(copy.root().join("out/built"), "x").expect("build");
        let modified = |name: &str| {
            fs::metadata(copy.root().join(name))
                .and_then(|metadata| metadata.modified())
                .expect("time")
        };
        let before = modified("src/a.rs");
        fs::remove_file(source.join("src/b.rs")).expect("delete");
        copy.sync(&overlay(&[("src/new.rs", Some("new"))]))
            .expect("sync");
        assert_eq!(modified("src/a.rs"), before, "an equal file is left alone");
        assert_eq!(read(&copy, "src/b.rs"), None);
        assert_eq!(read(&copy, "src/new.rs").as_deref(), Some("new"));
        assert_eq!(read(&copy, "out/built").as_deref(), Some("x"));
        assert!(!source.join("src/new.rs").exists());

        copy.sync(&overlay(&[("src/a.rs", None)])).expect("sync");
        assert_eq!(read(&copy, "src/a.rs"), None);
        assert_eq!(read(&copy, "src/new.rs"), None);
    }

    #[test]
    fn replaced_files_can_be_put_back() {
        let (_directory, copy) = project(&[("a", "1"), ("b", "2")]);
        copy.sync(&Overlay::new()).expect("sync");
        let earlier = copy
            .replace(&overlay(&[("a", None), ("c", Some("3"))]))
            .expect("replace");
        assert_eq!(
            (read(&copy, "a"), read(&copy, "c")),
            (None, Some("3".into()))
        );
        copy.replace(&earlier).expect("restore");
        assert_eq!(
            (read(&copy, "a"), read(&copy, "c")),
            (Some("1".into()), None)
        );
    }

    #[test]
    fn a_link_left_in_the_copy_does_not_redirect_writes() {
        let (directory, copy) = project(&[("src/a.rs", "a")]);
        let outside = directory.path().join("outside");
        fs::create_dir(&outside).expect("outside");
        std::os::unix::fs::symlink(&outside, copy.root().join("src")).expect("link");
        copy.sync(&Overlay::new()).expect("sync");
        assert_eq!(read(&copy, "src/a.rs").as_deref(), Some("a"));
        assert_eq!(fs::read_dir(&outside).expect("list").count(), 0);
        assert!(copy.replace(&overlay(&[("../x", Some("x"))])).is_err());
    }

    #[test]
    fn links_out_of_the_project_are_not_copied() {
        let (directory, copy) = project(&[("a", "a"), ("node_modules/x/index.js", "x")]);
        fs::write(
            directory.path().join("project/.gitignore"),
            "node_modules\n",
        )
        .expect("ignore");
        let source = directory.path().join("project");
        std::os::unix::fs::symlink("a", source.join("inside")).expect("link");
        std::os::unix::fs::symlink("/etc/passwd", source.join("escape")).expect("link");
        for _ in 0..2 {
            copy.sync(&Overlay::new()).expect("sync");
            assert_eq!(read(&copy, "inside").as_deref(), Some("a"));
            assert!(fs::symlink_metadata(copy.root().join("escape")).is_err());
            assert_eq!(read(&copy, "node_modules/x/index.js").as_deref(), Some("x"));
        }
    }
}
