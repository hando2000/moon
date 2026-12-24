use std::path::{Path, PathBuf};

use anyhow::{Context as _, Result, bail, ensure};
use parking_lot::Mutex;
use sqlez::connection::Connection;

pub fn database_path(data_directory: &Path) -> PathBuf {
    data_directory.join("agent-evidence.db")
}

/// How a project is checked, as the person chose it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CheckSettings {
    pub command: String,
    pub after_every_turn: bool,
}

/// A test file as the person locked it. This copy, not the one in the project, is what counts.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LockedTest {
    /// Relative to the project.
    pub path: PathBuf,
    pub text: String,
}

/// What the person approved for each project, kept where a repository or an agent's command
/// cannot reach it (ADR-06).
pub struct EvidenceStore {
    connection: Mutex<Connection>,
}

fn text(path: &Path) -> Result<&str> {
    path.to_str()
        .with_context(|| format!("{} is not UTF-8", path.display()))
}

impl EvidenceStore {
    pub fn open(database: &Path) -> Result<Self> {
        let parent = database.parent().context("the database has no parent")?;
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating {}", parent.display()))?;
        let connection = Connection::open_file(&database.to_string_lossy())?;
        if !connection.can_write() {
            bail!("cannot open {} for writing", database.display());
        }
        connection.migrate(
            "agent_evidence",
            &["CREATE TABLE checks (
                project_root TEXT PRIMARY KEY,
                command TEXT NOT NULL,
                after_every_turn INTEGER NOT NULL,
                approved_at INTEGER NOT NULL DEFAULT (unixepoch())
            ) STRICT;
            CREATE TABLE locked_tests (
                project_root TEXT NOT NULL,
                path TEXT NOT NULL,
                content TEXT NOT NULL,
                locked_at INTEGER NOT NULL DEFAULT (unixepoch()),
                PRIMARY KEY (project_root, path)
            ) STRICT;"],
            &mut |_, _, _| false,
        )?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub fn check(&self, root: &Path) -> Result<Option<CheckSettings>> {
        let row = self
            .connection
            .lock()
            .select_row_bound::<&str, (String, bool)>(
                "SELECT command, after_every_turn FROM checks WHERE project_root = ?",
            )?(text(root)?)?;
        Ok(row.map(|(command, after_every_turn)| CheckSettings {
            command,
            after_every_turn,
        }))
    }

    /// `None` turns checking off for the project.
    pub fn set_check(&self, root: &Path, settings: Option<&CheckSettings>) -> Result<()> {
        let connection = self.connection.lock();
        let Some(settings) = settings else {
            return connection.exec_bound::<&str>("DELETE FROM checks WHERE project_root = ?")?(
                text(root)?,
            );
        };
        ensure!(!settings.command.trim().is_empty(), "the command is empty");
        connection.exec_bound::<(&str, &str, bool)>(
            "INSERT INTO checks (project_root, command, after_every_turn) VALUES (?, ?, ?)
             ON CONFLICT(project_root) DO UPDATE SET command = excluded.command,
                 after_every_turn = excluded.after_every_turn, approved_at = unixepoch()",
        )?((
            text(root)?,
            settings.command.trim(),
            settings.after_every_turn,
        ))
    }

    pub fn lock_test(&self, root: &Path, test: &LockedTest) -> Result<()> {
        ensure!(
            crate::is_test_file(&test.path),
            "{} also holds code that is not a test, so locking it would hide the agent's changes",
            test.path.display()
        );
        self.connection.lock().exec_bound::<(&str, &str, &str)>(
            "INSERT INTO locked_tests (project_root, path, content) VALUES (?, ?, ?)
             ON CONFLICT(project_root, path) DO UPDATE SET content = excluded.content,
                 locked_at = unixepoch()",
        )?((text(root)?, text(&test.path)?, &test.text))
    }

    pub fn unlock_test(&self, root: &Path, path: &Path) -> Result<()> {
        self.connection.lock().exec_bound::<(&str, &str)>(
            "DELETE FROM locked_tests WHERE project_root = ? AND path = ?",
        )?((text(root)?, text(path)?))
    }

    /// Paths of the locked tests of every project.
    pub fn all_locked_tests(&self) -> Result<Vec<(PathBuf, PathBuf)>> {
        let rows = self.connection.lock().select::<(String, String)>(
            "SELECT project_root, path FROM locked_tests ORDER BY project_root, path",
        )?()?;
        Ok(rows
            .into_iter()
            .map(|(root, path)| (root.into(), path.into()))
            .collect())
    }

    pub fn locked_tests(&self, root: &Path) -> Result<Vec<LockedTest>> {
        let rows = self
            .connection
            .lock()
            .select_bound::<&str, (String, String)>(
                "SELECT path, content FROM locked_tests WHERE project_root = ? ORDER BY path",
            )?(text(root)?)?;
        Ok(rows
            .into_iter()
            .map(|(path, text)| LockedTest {
                path: path.into(),
                text,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approvals_and_locks_survive_a_restart_and_belong_to_one_project() {
        let directory = tempfile::tempdir().expect("directory");
        let database = database_path(directory.path());
        let (one, two) = (Path::new("/one"), Path::new("/two"));
        let settings = CheckSettings {
            command: "cargo test".into(),
            after_every_turn: true,
        };
        let locked = LockedTest {
            path: "tests/retry.rs".into(),
            text: "original".into(),
        };
        {
            let store = EvidenceStore::open(&database).expect("store");
            assert_eq!(store.check(one).expect("check"), None);
            store.set_check(one, Some(&settings)).expect("approve");
            store.lock_test(one, &locked).expect("lock");
            let mixed = LockedTest {
                path: "src/retry.rs".into(),
                text: String::new(),
            };
            assert!(store.lock_test(one, &mixed).is_err());
        }
        let store = EvidenceStore::open(&database).expect("store");
        assert_eq!(store.check(one).expect("check"), Some(settings));
        assert_eq!(store.check(two).expect("check"), None);
        assert_eq!(
            store.locked_tests(one).expect("locks"),
            std::slice::from_ref(&locked)
        );
        assert!(store.locked_tests(two).expect("locks").is_empty());
        assert_eq!(
            store.all_locked_tests().expect("locks"),
            [(one.to_path_buf(), locked.path.clone())]
        );
        store.unlock_test(one, &locked.path).expect("unlock");
        store.set_check(one, None).expect("turn off");
        assert!(store.locked_tests(one).expect("locks").is_empty());
        assert_eq!(store.check(one).expect("check"), None);
    }
}
