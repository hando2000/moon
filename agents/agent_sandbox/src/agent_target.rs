use std::{
    fs::File,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use anyhow::{Context as _, Result, ensure};
use sha2::{Digest as _, Sha256};

const DIRECTORY_NAME: &str = "agent-target";
const UNUSED_AFTER: Duration = Duration::from_secs(14 * 24 * 60 * 60);
const LOCK: &str = ".lock";
const LAST_USED: &str = "last-used";
const REMOVING: &str = ".removing-";

/// Where sandboxed commands put their build output, in one directory for each project.
///
/// What a confined command writes can hold programs that Cargo runs on the next build, so nothing
/// outside the sandbox may build here, and the project's own `target/` stays read-only inside it.
///
/// A project's directory holds `target`, which is the only part a command can write, and a record
/// of its last use next to it, where a command cannot replace the record with a link.
#[derive(Clone, Debug)]
pub struct AgentTargets {
    base: PathBuf,
}

impl AgentTargets {
    pub fn new(cache_directory: &Path) -> Self {
        Self {
            base: cache_directory.join(DIRECTORY_NAME),
        }
    }

    /// Where Moon keeps them on this computer.
    pub fn directory() -> PathBuf {
        Self::default().base
    }

    /// The directory for the project at `root`, a real path. Creates it when needed and counts as
    /// a use.
    pub fn open(&self, root: &Path) -> Result<PathBuf> {
        let base = self.prepare()?;
        ensure!(
            !base.starts_with(root) && !root.starts_with(&base),
            "The agent's build output must stay outside the project, but {} and {} overlap",
            base.display(),
            root.display()
        );
        let lock = lock_file(&base)?;
        lock.lock_shared()?;
        let project = base.join(directory_name(root));
        private_directory(&project)?;
        std::fs::write(project.join(LAST_USED), root.as_os_str().as_encoded_bytes())?;
        let target = project.join("target");
        private_directory(&target)?;
        Ok(target)
    }

    /// Deletes the build output kept for the project at `root`, a real path.
    pub fn clear(&self, root: &Path) -> Result<()> {
        let name = directory_name(root);
        self.remove(|entry| Ok(entry.file_name().to_string_lossy() == name))
    }

    /// Deletes the build output of projects that ran no sandboxed command for two weeks.
    pub fn remove_unused(&self, now: SystemTime) -> Result<()> {
        self.remove(|entry| {
            let used = match std::fs::symlink_metadata(entry.path().join(LAST_USED)) {
                Ok(metadata) => metadata.modified()?,
                Err(_) => entry.metadata()?.modified()?,
            };
            Ok(now
                .duration_since(used)
                .is_ok_and(|unused| unused > UNUSED_AFTER))
        })
    }

    fn remove(&self, should_remove: impl Fn(&std::fs::DirEntry) -> Result<bool>) -> Result<()> {
        if std::fs::symlink_metadata(&self.base).is_err() {
            return Ok(());
        }
        let base = self.prepare()?;
        let lock = lock_file(&base)?;
        lock.lock()?;
        let mut removing = Vec::new();
        for entry in std::fs::read_dir(&base)? {
            let entry = entry?;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with(REMOVING) {
                // An earlier removal did not finish.
                removing.push(entry.path());
            } else if entry.file_type()?.is_dir() && should_remove(&entry)? {
                // Renamed first, so that a command that starts now gets a new directory instead
                // of one that is half gone.
                let unique = SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)?
                    .as_nanos();
                let path = base.join(format!("{REMOVING}{name}-{unique}"));
                std::fs::rename(entry.path(), &path)?;
                removing.push(path);
            }
        }
        drop(lock);
        for path in removing {
            std::fs::remove_dir_all(&path)
                .with_context(|| format!("Cannot remove {}", path.display()))?;
        }
        Ok(())
    }

    /// The person may link their cache directory somewhere else, but not what Moon creates in it.
    fn prepare(&self) -> Result<PathBuf> {
        let cache = self.base.parent().context("No cache directory")?;
        std::fs::create_dir_all(cache)
            .with_context(|| format!("Cannot create {}", cache.display()))?;
        let base = cache.canonicalize()?.join(DIRECTORY_NAME);
        private_directory(&base)?;
        Ok(base)
    }
}

impl Default for AgentTargets {
    fn default() -> Self {
        Self::new(paths::temp_dir())
    }
}

/// Whether a command names Moon's directory for sandboxed build output. Such a command must not
/// run outside the sandbox, because it could run what a confined one left there.
pub fn mentions_agent_target(command: &str) -> bool {
    let cache = paths::temp_dir()
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    command.contains(&format!("{cache}/{DIRECTORY_NAME}"))
}

fn directory_name(root: &Path) -> String {
    let digest = Sha256::digest(root.as_os_str().as_encoded_bytes());
    digest
        .iter()
        .take(16)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn lock_file(base: &Path) -> Result<File> {
    Ok(File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(base.join(LOCK))?)
}

/// Makes sure that `path` is a directory only this account can use, and not a link to one.
fn private_directory(path: &Path) -> Result<()> {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt as _;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Err(error) if error.kind() != std::io::ErrorKind::AlreadyExists => {
            return Err(error).with_context(|| format!("Cannot create {}", path.display()));
        }
        _ => {}
    }
    let metadata = std::fs::symlink_metadata(path)?;
    ensure!(
        metadata.is_dir(),
        "{} must be a directory, not a link or a file",
        path.display()
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        // SAFETY: `geteuid` always succeeds and has no requirements.
        let account = unsafe { libc::geteuid() };
        ensure!(
            metadata.uid() == account,
            "{} belongs to another account",
            path.display()
        );
        if metadata.permissions().mode() & 0o7777 != 0o700 {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    use super::*;

    #[test]
    fn each_project_has_its_own_private_directory() {
        let cache = tempfile::tempdir().expect("cache");
        let targets = AgentTargets::new(cache.path());
        let first = targets.open(Path::new("/one")).expect("first");
        assert_eq!(targets.open(Path::new("/one")).expect("again"), first);
        assert_ne!(targets.open(Path::new("/two")).expect("second"), first);
        std::fs::set_permissions(&first, std::fs::Permissions::from_mode(0o777)).expect("mode");
        targets.open(Path::new("/one")).expect("repaired");
        for path in [&first, first.parent().expect("project")] {
            let mode = std::fs::metadata(path).expect("metadata").permissions();
            assert_eq!(mode.mode() & 0o777, 0o700, "{path:?}");
        }
        let root = cache.path().canonicalize().expect("root");
        assert!(targets.open(&root).is_err(), "it would be in the project");
    }

    #[test]
    fn a_link_in_place_of_any_part_is_refused() {
        let outside = tempfile::tempdir().expect("outside");
        for depth in 0..3 {
            let cache = tempfile::tempdir().expect("cache");
            let targets = AgentTargets::new(cache.path());
            let target = targets.open(Path::new("/one")).expect("open");
            let replaced = target.ancestors().nth(depth).expect("part");
            std::fs::remove_dir_all(replaced).expect("remove");
            symlink(outside.path(), replaced).expect("link");
            assert!(targets.open(Path::new("/one")).is_err(), "{replaced:?}");
        }
        assert_eq!(std::fs::read_dir(outside.path()).expect("list").count(), 0);
    }

    #[test]
    fn only_unused_directories_are_removed_and_links_are_not_followed() {
        let cache = tempfile::tempdir().expect("cache");
        let outside = tempfile::tempdir().expect("outside");
        std::fs::write(outside.path().join("file"), "kept").expect("file");
        let targets = AgentTargets::new(cache.path());
        let old = targets.open(Path::new("/old")).expect("old");
        let new = targets.open(Path::new("/new")).expect("new");
        symlink(outside.path(), old.join("link")).expect("link");
        let now = SystemTime::now();
        let stamp = File::options()
            .write(true)
            .open(old.with_file_name(LAST_USED))
            .expect("stamp");
        let day = Duration::from_secs(24 * 60 * 60);
        stamp.set_modified(now - 13 * day).expect("time");
        targets.remove_unused(now).expect("clean up");
        assert!(old.exists());
        stamp.set_modified(now - 15 * day).expect("time");
        targets.remove_unused(now).expect("clean up");
        assert!(!old.exists() && new.exists());
        assert!(outside.path().join("file").exists());
        targets.clear(Path::new("/new")).expect("clear");
        assert!(!new.exists());
    }
}
