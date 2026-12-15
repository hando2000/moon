use crate::model::{FileReview, Origin};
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
        self.replace_or_conflict(id, path, before, after, &mut Hooks::default())?;
        self.append(&json!({ "id": id, "state": "applied" }))
    }

    /// Write `after` only if the file still holds `before`. Otherwise someone changed it since
    /// the decision was built (review G02-3, item 1): log a conflict and leave their text alone.
    ///
    /// The temporary file's path is logged before the swap (review G02-4, item 1): if Moon dies
    /// right after swapping, the replaced content sits in that file, and recovery puts it back
    /// when it is not what the decision expected.
    fn replace_or_conflict(
        &self,
        id: u64,
        path: &Path,
        before: &[u8],
        after: &[u8],
        hooks: &mut Hooks,
    ) -> Result<()> {
        let unchanged = read_or_empty(path)? == before;
        if unchanged {
            #[cfg(target_os = "macos")]
            if path.exists() {
                let temporary = write_temporary(path, after)?;
                self.append(&json!({
                    "id": id,
                    "state": "swapping",
                    "temporary": temporary.to_string_lossy(),
                }))?;
                if let Some(between) = hooks.between_check_and_swap.take() {
                    between();
                }
                swap(&temporary, path)?;
                if hooks.abort_after_swap {
                    std::process::abort();
                }
                let replaced = read_or_empty(&temporary)?;
                if replaced != before {
                    swap(&temporary, path)?;
                }
                fs::remove_file(&temporary)?;
                File::open(path.parent().context("path has no parent directory")?)?.sync_all()?;
                if replaced == before {
                    return Ok(());
                }
                self.append(&json!({ "id": id, "state": "conflict" }))?;
                bail!("{} changed while the decision was being written; it was put back", path.display());
            }
            write_atomically(path, after)?;
            return Ok(());
        }
        self.append(&json!({ "id": id, "state": "conflict" }))?;
        bail!("{} changed after the decision was made; nothing was written", path.display())
    }

    /// Apply a review decision: the file and the review state move together (review G02-2,
    /// item 2). The log entry names both review snapshots, so recovery can put the review back in
    /// step with whatever the file holds after a crash.
    pub fn decide(
        &self,
        id: u64,
        name: &str,
        path: &Path,
        before: &FileReview,
        after: &FileReview,
    ) -> Result<()> {
        self.decide_with_hooks(id, name, path, before, after, Hooks::default())?;
        self.append(&json!({ "id": id, "state": "applied" }))
    }

    /// `decide` up to, but not including, the `applied` mark, with points where the crash tests
    /// can interfere. Not for production use.
    pub fn decide_with_hooks(
        &self,
        id: u64,
        name: &str,
        path: &Path,
        before: &FileReview,
        after: &FileReview,
        mut hooks: Hooks,
    ) -> Result<()> {
        let review_after = self.begin_decision(id, name, path, before, after)?;
        self.replace_or_conflict(
            id,
            path,
            before.current().as_bytes(),
            after.current().as_bytes(),
            &mut hooks,
        )?;
        self.point_review(name, &review_after)
    }

    /// Everything in `decide` except the final `applied` mark. Public so the crash test can stop
    /// right before it.
    pub fn decide_without_completion(
        &self,
        id: u64,
        name: &str,
        path: &Path,
        before: &FileReview,
        after: &FileReview,
    ) -> Result<()> {
        // The review moves before `applied` is logged (review G02-3, item 2): a crash between the
        // two leaves the entry open, and recovery points the review at the file's content again.
        self.decide_with_hooks(id, name, path, before, after, Hooks::default())
    }

    /// The first phase of `decide`. Public so the crash test can stop between the phases.
    pub fn begin_decision(
        &self,
        id: u64,
        name: &str,
        path: &Path,
        before: &FileReview,
        after: &FileReview,
    ) -> Result<String> {
        let review_before = self.review_blob(before)?;
        let review_after = self.review_blob(after)?;
        let file_before = self.store_blob(before.current().as_bytes())?;
        let file_after = self.store_blob(after.current().as_bytes())?;
        self.append(&json!({
            "id": id,
            "state": "applying",
            "path": path.to_string_lossy(),
            "before": file_before,
            "after": file_after,
            "review": name,
            "review_before": review_before,
            "review_after": review_after,
        }))?;
        Ok(review_after)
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
        let mut swaps: std::collections::HashMap<u64, PathBuf> = std::collections::HashMap::new();
        // A crash can leave the last line half written. Only the final line may be torn: an
        // unreadable line anywhere else means the log is damaged and recovery must stop.
        let complete = log.is_empty() || log.ends_with('\n');
        if !complete {
            // Cut the torn tail so the next append starts on a fresh line.
            let keep = log.rfind('\n').map_or(0, |end| end + 1);
            write_atomically(&self.log_path(), &log.as_bytes()[..keep])?;
        }
        let entries: Vec<&str> = log.lines().filter(|line| !line.trim().is_empty()).collect();
        for (position, line) in entries.iter().enumerate() {
            let entry: Value = match serde_json::from_str(line) {
                Ok(entry) => entry,
                Err(_) if !complete && position + 1 == entries.len() => break,
                Err(error) => return Err(error).context("damaged decision log"),
            };
            let id = entry["id"].as_u64();
            match entry["state"].as_str() {
                Some("applying") => open.push(entry),
                Some("swapping") => {
                    if let (Some(id), Some(temporary)) = (id, entry["temporary"].as_str()) {
                        swaps.insert(id, PathBuf::from(temporary));
                    }
                }
                Some(_) => open.retain(|pending| pending["id"].as_u64() != id),
                None => bail!("log entry without state: {line}"),
            }
        }
        let mut outcomes = Vec::new();
        for entry in open {
            let id = entry["id"].as_u64().context("log entry without id")?;
            let path = PathBuf::from(entry["path"].as_str().context("log entry without path")?);
            let after = self.blob(entry["after"].as_str().context("no after blob")?)?;
            let before = self.blob(entry["before"].as_str().context("no before blob")?)?;
            if let Some(temporary) = swaps.get(&id).filter(|temporary| temporary.exists()) {
                let held = read_or_empty(temporary)?;
                // `after` means the swap never ran; `before` means it replaced the expected text.
                // Anything else is someone's edit the swap pushed aside: put it back.
                if held != after && held != before {
                    #[cfg(target_os = "macos")]
                    swap(temporary, &path)?;
                    #[cfg(not(target_os = "macos"))]
                    write_atomically(&path, &held)?;
                }
                fs::remove_file(temporary)?;
            }
            let on_disk = read_or_empty(&path)?;
            let (outcome, state) = if on_disk == after {
                (Recovery::Completed { id }, "applied")
            } else if on_disk == before {
                (Recovery::Cancelled { id }, "cancelled")
            } else {
                (Recovery::Conflict { id }, "conflict")
            };
            if let Some(name) = entry["review"].as_str() {
                self.recover_review(name, &entry, &outcome, &on_disk)?;
            }
            self.append(&json!({ "id": id, "state": state }))?;
            outcomes.push(outcome);
        }
        Ok(outcomes)
    }

    fn recover_review(
        &self,
        name: &str,
        entry: &Value,
        outcome: &Recovery,
        on_disk: &[u8],
    ) -> Result<()> {
        let key = |field: &str| -> Result<String> {
            Ok(entry[field]
                .as_str()
                .with_context(|| format!("log entry without {field}"))?
                .to_owned())
        };
        match outcome {
            Recovery::Completed { .. } => self.point_review(name, &key("review_after")?),
            Recovery::Cancelled { .. } => self.point_review(name, &key("review_before")?),
            // Someone changed the file after the crash: start from the state before the decision
            // and treat the file's content as their edit, so nothing they typed is lost.
            Recovery::Conflict { .. } => {
                let mut review = self.parse_review(&self.blob(&key("review_before")?)?)?;
                review.human_edit(String::from_utf8_lossy(on_disk).into_owned());
                self.save_review(name, &review)
            }
        }
    }

    /// Persist a file's review state: B, A and C as blobs plus the origin of every line of C.
    /// This is what restarting Moon needs to recompute the same hunks (I5).
    pub fn save_review(&self, name: &str, review: &FileReview) -> Result<()> {
        let key = self.review_blob(review)?;
        self.point_review(name, &key)
    }

    fn point_review(&self, name: &str, key: &str) -> Result<()> {
        fs::create_dir_all(self.root.join("reviews"))?;
        write_atomically(&self.root.join("reviews").join(name), key.as_bytes())
    }

    fn review_blob(&self, review: &FileReview) -> Result<String> {
        let record = json!({
            "baseline": self.store_blob(review.baseline().as_bytes())?,
            "agent": self.store_blob(review.agent().as_bytes())?,
            "current": self.store_blob(review.current().as_bytes())?,
            "origins": review.origins().iter().map(|origin| match origin {
                Origin::Baseline => 'B',
                Origin::Agent => 'A',
                Origin::Human => 'H',
                Origin::OtherSession => 'O',
            }).collect::<String>(),
        });
        self.store_blob(record.to_string().as_bytes())
    }

    pub fn load_review(&self, name: &str) -> Result<FileReview> {
        let key = fs::read_to_string(self.root.join("reviews").join(name))
            .with_context(|| format!("no saved review {name}"))?;
        self.parse_review(&self.blob(key.trim())?)
    }

    fn parse_review(&self, record: &[u8]) -> Result<FileReview> {
        let record: Value = serde_json::from_slice(record)?;
        let text = |key: &str| -> Result<String> {
            let blob = record[key].as_str().with_context(|| format!("review without {key}"))?;
            Ok(String::from_utf8(self.blob(blob)?)?)
        };
        let origins = record["origins"]
            .as_str()
            .context("review without origins")?
            .chars()
            .map(|code| match code {
                'B' => Ok(Origin::Baseline),
                'A' => Ok(Origin::Agent),
                'H' => Ok(Origin::Human),
                'O' => Ok(Origin::OtherSession),
                other => Err(anyhow::anyhow!("unknown origin {other}")),
            })
            .collect::<Result<Vec<_>>>()?;
        Ok(FileReview::restore(
            text("baseline")?,
            text("agent")?,
            text("current")?,
            origins,
        ))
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

/// Write to a fresh temporary file next to `path`, then rename it over `path`. The temporary name
/// is new for every call and created with `create_new`, which fails instead of truncating or
/// following anything already there (review G02-1, item 2).
fn write_atomically(path: &Path, content: &[u8]) -> Result<()> {
    let temporary = write_temporary(path, content)?;
    if let Err(error) = fs::rename(&temporary, path) {
        if let Err(cleanup) = fs::remove_file(&temporary) {
            eprintln!("could not remove {}: {cleanup}", temporary.display());
        }
        return Err(error.into());
    }
    File::open(path.parent().context("path has no parent directory")?)?.sync_all()?;
    Ok(())
}

/// A fresh, fsynced temporary file next to `path`, created with `create_new` so it never
/// truncates or follows anything already there (review G02-1, item 2).
fn write_temporary(path: &Path, content: &[u8]) -> Result<PathBuf> {
    let parent = path.parent().context("path has no parent directory")?;
    let name = path
        .file_name()
        .context("path has no file name")?
        .to_string_lossy();
    let mut attempt = 0u32;
    let (temporary, mut file) = loop {
        let candidate = parent.join(format!(
            ".{name}.moon-tmp-{}-{}-{attempt}",
            std::process::id(),
            TEMPORARY_COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
            }
            Err(error) => return Err(error).context("creating a temporary file"),
        }
    };
    let written = file.write_all(content).and_then(|()| file.sync_all());
    if let Err(error) = written {
        if let Err(cleanup) = fs::remove_file(&temporary) {
            eprintln!("could not remove {}: {cleanup}", temporary.display());
        }
        return Err(error.into());
    }
    Ok(temporary)
}

/// Test hooks for `Ledger::decide_with_hooks`.
#[derive(Default)]
pub struct Hooks {
    pub between_check_and_swap: Option<Box<dyn FnOnce()>>,
    pub abort_after_swap: bool,
}

fn read_or_empty(path: &Path) -> std::io::Result<Vec<u8>> {
    match fs::read(path) {
        Ok(bytes) => Ok(bytes),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

#[cfg(target_os = "macos")]
fn swap(first: &Path, second: &Path) -> Result<()> {
    use std::os::unix::ffi::OsStrExt as _;
    let first = std::ffi::CString::new(first.as_os_str().as_bytes())?;
    let second = std::ffi::CString::new(second.as_os_str().as_bytes())?;
    // SAFETY: both pointers are valid NUL-terminated paths for the duration of the call.
    let result = unsafe { libc::renamex_np(first.as_ptr(), second.as_ptr(), libc::RENAME_SWAP) };
    if result != 0 {
        return Err(std::io::Error::last_os_error()).context("swapping files");
    }
    Ok(())
}

static TEMPORARY_COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Stable across runs, unlike `DefaultHasher`. G15 should use SHA-256 as 02a §1.6 says.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf29ce484222325, |hash, byte| {
        (hash ^ u64::from(*byte)).wrapping_mul(0x100000001b3)
    })
}
