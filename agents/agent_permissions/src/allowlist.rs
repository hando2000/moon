use std::path::Path;

use agent_spi::CommandPattern;
use anyhow::{Result, bail};
use parking_lot::Mutex;
use sqlez::connection::Connection;

pub struct AllowlistStore {
    connection: Mutex<Connection>,
}

impl AllowlistStore {
    pub fn open(database: &Path) -> Result<Self> {
        let connection = Connection::open_file(&database.to_string_lossy())?;
        if !connection.can_write() {
            bail!("Allowlist database is not writable");
        }
        connection.migrate("agent_allowlist", &["CREATE TABLE agent_allowlist (project_root TEXT NOT NULL, argv_prefix TEXT NOT NULL, created_at INTEGER NOT NULL DEFAULT (unixepoch()), created_by_session TEXT NOT NULL, classifier_version INTEGER NOT NULL, UNIQUE(project_root, argv_prefix));"], &mut |_, _, _| false)?;
        Ok(Self { connection: Mutex::new(connection) })
    }

    pub fn add(&self, project_root: &Path, pattern: &CommandPattern, session: &str) -> Result<()> {
        let root = project_root.to_str().ok_or_else(|| anyhow::anyhow!("Project root is not UTF-8"))?;
        let prefix = serde_json::to_string(&pattern.argv_prefix)?;
        self.connection.lock().exec_bound::<(&str, &str, &str)>("INSERT OR IGNORE INTO agent_allowlist (project_root, argv_prefix, created_by_session, classifier_version) VALUES (?, ?, ?, 1)")?((root, &prefix, session))
    }

    pub fn matches(&self, project_root: &Path, command: &str) -> Result<bool> {
        let root = project_root.to_str().ok_or_else(|| anyhow::anyhow!("Project root is not UTF-8"))?;
        let connection = self.connection.lock();
        let rows = connection.select_bound::<&str, String>("SELECT argv_prefix FROM agent_allowlist WHERE project_root = ?")?(root)?;
        for row in rows {
            let prefix: Vec<String> = serde_json::from_str(&row)?;
            if crate::classifier::matches_prefix(command, &prefix) { return Ok(true); }
        }
        Ok(false)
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
        let pattern = CommandPattern { argv_prefix: vec!["cargo".into(), "test".into()] };
        let store = AllowlistStore::open(&database).expect("open");
        store.add(&first, &pattern, "session").expect("add");
        drop(store);
        let store = AllowlistStore::open(&database).expect("reopen");
        assert!(store.matches(&first, "cargo test -p agent_permissions").expect("match"));
        assert!(!store.matches(&second, "cargo test").expect("other project"));
        assert!(!store.matches(&first, "cargo test && rm -rf .").expect("unsafe command"));
    }
}
