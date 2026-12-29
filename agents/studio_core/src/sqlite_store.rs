//! `Store` on SQLite (ADR-23).

use anyhow::{Result, bail};

use crate::store::Layout;

#[derive(Debug)]
pub struct SqliteStore;

impl SqliteStore {
    /// Fails when the database cannot be opened. Never creates another one over it and never falls
    /// back to memory.
    pub fn open(_layout: &Layout) -> Result<Self> {
        bail!("This part of Moon Studio is not built yet.")
    }
}
