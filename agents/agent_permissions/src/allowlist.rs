use std::path::{Path, PathBuf};

use agent_spi::CommandPattern;
use anyhow::{Result, bail};
use parking_lot::Mutex;
use sqlez::connection::Connection;

pub fn database_path(data_dir: &Path) -> PathBuf {
    data_dir.join("agent-allowlist.db")
}

#[derive(Clone, Debug)]
pub struct SavedRule {
    root: PathBuf,
    pattern: CommandPattern,
}

impl SavedRule {
    pub fn label(&self) -> String {
        shlex::try_join(self.pattern.argv_prefix.iter().map(String::as_str))
            .unwrap_or_else(|_| format!("{:?}", self.pattern.argv_prefix))
    }
}

pub fn project_rules(
    project: &Path,
    database: &Path,
    revoke: Option<&SavedRule>,
) -> Result<Vec<SavedRule>> {
    let (root, store) = AllowlistStore::for_project(project, database)?;
    if let Some(rule) = revoke {
        // A symlink may have been retargeted since the list was displayed.
        anyhow::ensure!(root == rule.root, "Project changed. Refresh the allowlist.");
        store.remove(&root, &rule.pattern)?;
    }
    Ok(store
        .list(&root)?
        .into_iter()
        .map(|pattern| SavedRule {
            root: root.clone(),
            pattern,
        })
        .collect())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RuleMatch {
    None,
    Active,
    /// Only rules match that wait for the person to approve a command they cover.
    Suspended,
}

pub struct AllowlistStore {
    connection: Mutex<Connection>,
}

impl AllowlistStore {
    pub(super) fn for_project(project_root: &Path, database: &Path) -> Result<(PathBuf, Self)> {
        let root = project_root.canonicalize()?;
        let database_parent = database
            .parent()
            .ok_or_else(|| anyhow::anyhow!("Database has no parent"))?
            .canonicalize()?;
        anyhow::ensure!(
            !database_parent.starts_with(&root),
            "Allowlist database must be outside the project"
        );
        if database.exists() {
            anyhow::ensure!(
                !database.canonicalize()?.starts_with(&root),
                "Allowlist database must be outside the project"
            );
        }
        Ok((root, Self::open(database)?))
    }

    pub fn open(database: &Path) -> Result<Self> {
        let connection = Connection::open_file(&database.to_string_lossy())?;
        if !connection.can_write() {
            bail!("Allowlist database is not writable");
        }
        connection.migrate("agent_allowlist", &["CREATE TABLE agent_allowlist (project_root TEXT NOT NULL, argv_prefix TEXT NOT NULL, created_at INTEGER NOT NULL DEFAULT (unixepoch()), created_by_session TEXT NOT NULL, classifier_version INTEGER NOT NULL, UNIQUE(project_root, argv_prefix));",
            "ALTER TABLE agent_allowlist ADD COLUMN suspended INTEGER NOT NULL DEFAULT 0;"], &mut |_, _, _| false)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    pub fn add(&self, project_root: &Path, pattern: &CommandPattern, session: &str) -> Result<()> {
        let root = project_root
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Project root is not UTF-8"))?;
        let prefix = serde_json::to_string(&pattern.argv_prefix)?;
        self.connection.lock().exec_bound::<(&str, &str, &str)>("INSERT OR IGNORE INTO agent_allowlist (project_root, argv_prefix, created_by_session, classifier_version) VALUES (?, ?, ?, 1)")?((root, &prefix, session))
    }

    pub fn list(&self, project_root: &Path) -> Result<Vec<CommandPattern>> {
        let root = project_root
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Project root is not UTF-8"))?;
        let rows = self.connection.lock().select_bound::<&str, String>(
            "SELECT argv_prefix FROM agent_allowlist WHERE project_root = ? ORDER BY argv_prefix",
        )?(root)?;
        rows.into_iter()
            .map(|row| {
                Ok(CommandPattern {
                    argv_prefix: serde_json::from_str(&row)?,
                })
            })
            .collect()
    }

    pub fn remove(&self, project_root: &Path, pattern: &CommandPattern) -> Result<()> {
        let root = project_root
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Project root is not UTF-8"))?;
        let prefix = serde_json::to_string(&pattern.argv_prefix)?;
        self.connection.lock().exec_bound::<(&str, &str)>(
            "DELETE FROM agent_allowlist WHERE project_root = ? AND argv_prefix = ?",
        )?((root, &prefix))
    }

    pub fn matches(&self, project_root: &Path, command: &str) -> Result<bool> {
        Ok(self.find(project_root, command)? == RuleMatch::Active)
    }

    pub fn find(&self, project_root: &Path, command: &str) -> Result<RuleMatch> {
        let rules = self.matching(project_root, command)?;
        Ok(if rules.iter().any(|(_, suspended)| !suspended) {
            RuleMatch::Active
        } else if rules.is_empty() {
            RuleMatch::None
        } else {
            RuleMatch::Suspended
        })
    }

    /// Pauses the project's rules, because a change to a protected path can change what the
    /// commands they allow run. It is saved with the rules, so it holds in later turns, in other
    /// chats about the project and after a restart. [`Self::resume`] ends it for each rule.
    pub fn suspend(&self, project_root: &Path) -> Result<()> {
        let root = project_root
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Project root is not UTF-8"))?;
        self.connection
            .lock()
            .exec_bound::<&str>("UPDATE agent_allowlist SET suspended = 1 WHERE project_root = ?")?(
            root,
        )
    }

    /// Ends the pause for the rules that cover a command the person has just approved. The others
    /// stay paused: approving one command says nothing about what another one now runs.
    pub fn resume(&self, project_root: &Path, command: &str) -> Result<()> {
        let root = project_root
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Project root is not UTF-8"))?;
        for (prefix, _) in self.matching(project_root, command)? {
            self.connection.lock().exec_bound::<(&str, &str)>(
                "UPDATE agent_allowlist SET suspended = 0 WHERE project_root = ? AND argv_prefix = ?",
            )?((root, &prefix))?;
        }
        Ok(())
    }

    /// The stored prefix of each rule that covers the command, and whether it is suspended.
    fn matching(&self, project_root: &Path, command: &str) -> Result<Vec<(String, bool)>> {
        let root = project_root
            .to_str()
            .ok_or_else(|| anyhow::anyhow!("Project root is not UTF-8"))?;
        let rows = self
            .connection
            .lock()
            .select_bound::<&str, (String, bool)>(
                "SELECT argv_prefix, suspended FROM agent_allowlist WHERE project_root = ?",
            )?(root)?;
        let mut matching = Vec::new();
        for (row, suspended) in rows {
            let prefix: Vec<String> = serde_json::from_str(&row)?;
            if crate::classifier::matches_prefix(command, &prefix) {
                matching.push((row, suspended));
            }
        }
        Ok(matching)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_persist_and_are_isolated_by_project() {
        let directory = tempfile::tempdir().expect("data directory");
        let database = directory.path().join("allowlist.db");
        let first = directory.path().join("first");
        let second = directory.path().join("second");
        let pattern = CommandPattern {
            argv_prefix: vec!["cargo".into(), "test".into()],
        };
        let retained_pattern = CommandPattern {
            argv_prefix: vec!["cargo".into(), "check".into()],
        };
        let store = AllowlistStore::open(&database).expect("open");
        store.add(&first, &pattern, "session").expect("add");
        store
            .add(&first, &retained_pattern, "session")
            .expect("add");
        store.add(&second, &pattern, "session").expect("add");
        drop(store);
        let store = AllowlistStore::open(&database).expect("reopen");
        assert!(
            store
                .matches(&first, "cargo test -p agent_permissions")
                .expect("match")
        );
        assert!(store.matches(&second, "cargo test").expect("other project"));
        assert!(
            !store
                .matches(&first, "cargo test && rm -rf .")
                .expect("unsafe command")
        );
        assert!(store.list(&first).expect("list rules").contains(&pattern));
        assert_eq!(
            store.list(&second).expect("list rules"),
            std::slice::from_ref(&pattern)
        );

        store.remove(&first, &pattern).expect("remove rule");
        assert_eq!(store.list(&first).expect("list rules"), [retained_pattern]);
        assert_eq!(store.list(&second).expect("list rules"), [pattern]);
        assert!(store.matches(&second, "cargo test").expect("other project"));
        assert!(
            !store
                .matches(&first, "cargo test -p agent_permissions")
                .expect("removed rule")
        );
        assert!(store.matches(&first, "cargo check").expect("retained rule"));
    }
}
