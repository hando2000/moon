use anyhow::{Context as _, Result, bail};
use serde_json::{Value, json};
use std::fs::{self, File, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// The smallest ledger that checks the two durability rules of 02a §1.6: a baseline is on disk
/// before `capture_baseline` returns, and a decision is written in two phases so a crash in
/// between can be finished or undone on restart. Blobs are content-addressed files; the decision
/// log is an append-only JSON-lines file, fsynced after every line. G15 uses SQLite instead.
pub struct Ledger {
    root: PathBuf,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Recovery {
    /// The file already holds the decision's result; only the `applied` mark was missing.
    Completed { id: u64 },
    /// The crash came before the file was written; the decision is dropped.
    Cancelled { id: u64 },
    /// The file matches neither side, so someone changed it after the crash. Left for the person.
    Conflict { id: u64 },
}

impl Ledger {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(root.join("blobs"))?;
        Ok(Self { root })
    }

    /// Store the file's current content and return its key. The blob is fsynced and renamed into
    /// place before this returns, so a crash right after the CLI writes still leaves B.
    pub fn capture_baseline(&self, path: &Path) -> Result<String> {
        let content = fs::read(path).or_else(|error| match error.kind() {
            std::io::ErrorKind::NotFound => Ok(Vec::new()),
            _ => Err(error),
        })?;
        self.store_blob(&content)
    }

    pub fn blob(&self, key: &str) -> Result<Vec<u8>> {
        fs::read(self.blob_path(key)).with_context(|| format!("missing blob {key}"))
    }

    /// Replace `path` with `after`, logging `applying` before the write and `applied` after it.
    pub fn apply(&self, id: u64, path: &Path, before: &[u8], after: &[u8]) -> Result<()> {
        self.begin(id, path, before, after)?;
        write_atomically(path, after)?;
        self.append(&json!({ "id": id, "state": "applied" }))
    }

    /// The first phase alone. Public so the crash test can stop between the phases.
    pub fn begin(&self, id: u64, path: &Path, before: &[u8], after: &[u8]) -> Result<()> {
        let before = self.store_blob(before)?;
        let after = self.store_blob(after)?;
        self.append(&json!({
            "id": id,
            "state": "applying",
            "path": path.to_string_lossy(),
            "before": before,
            "after": after,
        }))
    }

    /// Finish or drop every decision a crash left in `applying`.
    pub fn recover(&self) -> Result<Vec<Recovery>> {
        let log = match fs::read_to_string(self.log_path()) {
            Ok(log) => log,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut open: Vec<Value> = Vec::new();
        for line in log.lines().filter(|line| !line.trim().is_empty()) {
            let entry: Value = serde_json::from_str(line)?;
            let id = entry["id"].as_u64();
            match entry["state"].as_str() {
                Some("applying") => open.push(entry),
                Some(_) => open.retain(|pending| pending["id"].as_u64() != id),
                None => bail!("log entry without state: {line}"),
            }
        }
        let mut outcomes = Vec::new();
        for entry in open {
            let id = entry["id"].as_u64().context("log entry without id")?;
            let path = PathBuf::from(entry["path"].as_str().context("log entry without path")?);
            let on_disk = fs::read(&path).unwrap_or_default();
            let after = self.blob(entry["after"].as_str().context("no after blob")?)?;
            let before = self.blob(entry["before"].as_str().context("no before blob")?)?;
            let (outcome, state) = if on_disk == after {
                (Recovery::Completed { id }, "applied")
            } else if on_disk == before {
                (Recovery::Cancelled { id }, "cancelled")
            } else {
                (Recovery::Conflict { id }, "conflict")
            };
            self.append(&json!({ "id": id, "state": state }))?;
            outcomes.push(outcome);
        }
        Ok(outcomes)
    }

    fn store_blob(&self, content: &[u8]) -> Result<String> {
        let key = format!("{:016x}", fnv1a(content));
        let path = self.blob_path(&key);
        if !path.exists() {
            write_atomically(&path, content)?;
        }
        Ok(key)
    }

    fn blob_path(&self, key: &str) -> PathBuf {
        self.root.join("blobs").join(key)
    }

    fn log_path(&self) -> PathBuf {
        self.root.join("decisions.jsonl")
    }

    fn append(&self, entry: &Value) -> Result<()> {
        let mut log = OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.log_path())?;
        writeln!(log, "{entry}")?;
        log.sync_all()?;
        Ok(())
    }
}

fn write_atomically(path: &Path, content: &[u8]) -> Result<()> {
    let temporary = path.with_extension("moon-tmp");
    let mut file = File::create(&temporary)?;
    file.write_all(content)?;
    file.sync_all()?;
    fs::rename(&temporary, path)?;
    if let Some(parent) = path.parent() {
        File::open(parent)?.sync_all()?;
    }
    Ok(())
}

/// Stable across runs, unlike `DefaultHasher`. G15 should use SHA-256 as 02a §1.6 says.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
    })
}
