use std::{
    fs::{self, File, OpenOptions},
    io::Write as _,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, AtomicUsize, Ordering},
};

use anyhow::{Context as _, Result, anyhow, bail};
use parking_lot::Mutex;
use sha2::{Digest as _, Sha256};
use sqlez::connection::Connection;

use crate::{
    BaselineSource, KeptFileIssue,
    layers::{FileLayers, Layer},
    review::{FileReview, LayerId, Origin},
};

const MIGRATIONS: &[&str] = &[
    r#"
    CREATE TABLE sessions (
        id TEXT PRIMARY KEY,
        provider TEXT NOT NULL,
        label TEXT NOT NULL,
        started_at INTEGER NOT NULL,
        ended_at INTEGER,
        end_status TEXT
    ) STRICT;
    CREATE TABLE turns (
        id INTEGER PRIMARY KEY,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        started_at INTEGER NOT NULL,
        ended_at INTEGER,
        end_status TEXT
    ) STRICT;
    CREATE TABLE files (
        abs_path TEXT PRIMARY KEY,
        current_blob TEXT NOT NULL
    ) STRICT;
    CREATE TABLE file_layers (
        id INTEGER PRIMARY KEY,
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        abs_path TEXT NOT NULL,
        ordinal INTEGER,
        baseline_source TEXT NOT NULL,
        created INTEGER NOT NULL,
        captured_blob TEXT,
        baseline_blob TEXT,
        agent_blob TEXT,
        origins TEXT,
        removals TEXT,
        UNIQUE(session_id, abs_path)
    ) STRICT;
    "#,
    r#"
    CREATE TABLE kept_files (
        id INTEGER PRIMARY KEY,
        session_id TEXT NOT NULL,
        abs_path TEXT NOT NULL,
        kept_path TEXT NOT NULL,
        read_blob TEXT NOT NULL,
        kept_at INTEGER NOT NULL,
        needs_attention INTEGER NOT NULL DEFAULT 0
    ) STRICT;
    "#,
];

/// A blob's address: the SHA-256 of its uncompressed content, in hex.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct BlobKey(pub String);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredSession {
    pub id: String,
    pub provider: String,
    pub label: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub end_status: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredLayer {
    pub id: LayerId,
    pub session_id: String,
    pub source: BaselineSource,
    /// The file did not exist before the session's first write, so rejecting everything should
    /// delete it rather than leave it empty.
    pub created: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredFile {
    pub abs_path: PathBuf,
    /// Every layer saved with [`Ledger::save_file`], as it was saved.
    pub layers: FileLayers,
    pub layer_info: Vec<StoredLayer>,
    /// Layers whose baseline was captured but which were never saved: Moon stopped between
    /// `capture_baseline` and the agent's write being recorded. Each carries its captured B
    /// (`None` when nothing could be captured).
    pub unsaved: Vec<(StoredLayer, Option<String>)>,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct LedgerSnapshot {
    pub sessions: Vec<StoredSession>,
    pub files: Vec<StoredFile>,
}

/// What [`Ledger::collect_garbage`] removed.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Collected {
    pub sessions: Vec<String>,
    pub blobs: usize,
    pub kept_files: usize,
    /// Kept files newly found to need the person, as (original path, kept path, why): written
    /// after the decision, or refused by the trash. The original path is empty for a file nobody
    /// recorded. They are never removed automatically.
    pub needs_attention: Vec<(PathBuf, PathBuf, KeptFileIssue)>,
}

/// A file a decision displaced from `abs_path`, kept at `kept_path` instead of unlinked, with the
/// text the tracker read from it. If the kept file holds more than that now, something wrote to
/// it through a descriptor opened before the swap.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeptFile {
    pub session_id: String,
    pub abs_path: PathBuf,
    pub kept_path: PathBuf,
    pub read: String,
    pub kept_at: i64,
    pub needs_attention: bool,
}

/// The durable record behind the tracker (02a §1.6, ADR-04): SQLite for metadata, one
/// content-addressed, zstd-compressed file per blob. Everything a restart needs to recompute the
/// same hunks (I5) is here: each session, each file layer's B, A and line origins, and C.
pub struct Ledger {
    root: PathBuf,
    connection: Mutex<Connection>,
    /// Tests make a save fail once this many of its files are written, so they can check a
    /// failed save leaves nothing half written.
    pub(crate) fail_after_files: AtomicUsize,
}

impl Ledger {
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        let root = root.into();
        fs::create_dir_all(root.join("blobs"))
            .with_context(|| format!("creating {}", root.display()))?;
        let database = root.join("ledger.db");
        let connection = Connection::open_file(&database.to_string_lossy())
            .with_context(|| format!("opening {}", database.display()))?;
        if !connection.can_write() {
            bail!("cannot open {} for writing", database.display());
        }
        connection.select_row::<String>("PRAGMA journal_mode=WAL")?()?;
        // A baseline must survive power loss once `capture_baseline` returns (NFR-08), so every
        // commit syncs, with F_FULLFSYNC where the platform has it.
        connection.exec("PRAGMA synchronous=FULL")?()?;
        connection.exec("PRAGMA fullfsync=ON")?()?;
        connection.exec("PRAGMA checkpoint_fullfsync=ON")?()?;
        connection.exec("PRAGMA foreign_keys=ON")?()?;
        connection.migrate("agent_review", MIGRATIONS, &mut |_, _, _| false)?;
        Ok(Self {
            root,
            connection: Mutex::new(connection),
            fail_after_files: AtomicUsize::new(usize::MAX),
        })
    }

    /// Store `content` and return its key. The blob is synced and renamed into place before this
    /// returns; storing the same content again writes nothing.
    pub fn store_blob(&self, content: &[u8]) -> Result<BlobKey> {
        let key = BlobKey(format!("{:x}", Sha256::digest(content)));
        let path = self.blob_path(&key);
        if path.exists() {
            return Ok(key);
        }
        let parent = path.parent().context("blob path has no parent")?;
        fs::create_dir_all(parent)?;
        let compressed = zstd::stream::encode_all(content, 3)?;
        write_atomically(&path, &compressed)?;
        Ok(key)
    }

    pub fn blob(&self, key: &BlobKey) -> Result<Vec<u8>> {
        let compressed =
            fs::read(self.blob_path(key)).with_context(|| format!("missing blob {}", key.0))?;
        let content = zstd::stream::decode_all(compressed.as_slice())?;
        if format!("{:x}", Sha256::digest(&content)) != key.0 {
            bail!("blob {} is damaged", key.0);
        }
        Ok(content)
    }

    fn text_blob(&self, key: &BlobKey) -> Result<String> {
        String::from_utf8(self.blob(key)?).with_context(|| format!("blob {} is not text", key.0))
    }

    pub fn record_session(&self, session: &StoredSession) -> Result<()> {
        let connection = self.connection.lock();
        connection.exec_bound::<(&str, &str, &str, i64)>(
            "INSERT INTO sessions (id, provider, label, started_at) VALUES (?, ?, ?, ?)
             ON CONFLICT(id) DO UPDATE SET provider = excluded.provider, label = excluded.label",
        )?((
            &session.id,
            &session.provider,
            &session.label,
            session.started_at,
        ))
    }

    pub fn end_session(&self, session_id: &str, end_status: &str, at: i64) -> Result<()> {
        let connection = self.connection.lock();
        connection.exec_bound::<(i64, &str, &str)>(
            "UPDATE sessions SET ended_at = ?, end_status = ? WHERE id = ?",
        )?((at, end_status, session_id))
    }

    pub fn begin_turn(&self, session_id: &str, at: i64) -> Result<u64> {
        let connection = self.connection.lock();
        // A new turn reopens a session that an earlier turn ended.
        connection.exec_bound::<&str>(
            "UPDATE sessions SET ended_at = NULL, end_status = NULL WHERE id = ?",
        )?(session_id)?;
        connection.select_row_bound::<(&str, i64), u64>(
            "INSERT INTO turns (session_id, started_at) VALUES (?, ?) RETURNING id",
        )?((session_id, at))?
        .context("inserting a turn returned no id")
    }

    pub fn end_turn(&self, turn: u64, end_status: &str, at: i64) -> Result<()> {
        let connection = self.connection.lock();
        connection.exec_bound::<(i64, &str, u64)>(
            "UPDATE turns SET ended_at = ?, end_status = ? WHERE id = ?",
        )?((at, end_status, turn))
    }

    /// Record a session's baseline for a file before the agent writes it. `baseline` is `None`
    /// when no layer could capture one (L5). The row and the blob are durable when this returns,
    /// so a crash right after the agent writes still leaves B (NFR-08).
    pub fn add_layer(
        &self,
        session_id: &str,
        abs_path: &Path,
        baseline: Option<&[u8]>,
        source: BaselineSource,
        created: bool,
    ) -> Result<LayerId> {
        let captured = baseline
            .map(|content| self.store_blob(content))
            .transpose()?;
        let connection = self.connection.lock();
        let id = connection
            .select_row_bound::<(&str, &str, &str, bool, Option<&str>), u64>(
                "INSERT INTO file_layers (session_id, abs_path, baseline_source, created, captured_blob)
                 VALUES (?, ?, ?, ?, ?)
                 RETURNING id",
            )?((
                session_id,
                &path_text(abs_path)?,
                source_name(source),
                created,
                captured.as_ref().map(|key| key.0.as_str()),
            ))?
            .context("inserting a file layer returned no id")?;
        Ok(LayerId(id))
    }

    /// Save every layer of a file and its current text in one transaction. Layers the ledger
    /// knows for this path but `layers` no longer holds (collapsed after review) are dropped.
    pub fn save_file(&self, abs_path: &Path, layers: &FileLayers) -> Result<()> {
        self.save_files(&[(abs_path, layers)])
    }

    /// Save several files in one transaction: a decision over many files is in the ledger
    /// whole or not at all.
    pub fn save_files(&self, files: &[(&Path, &FileLayers)]) -> Result<()> {
        let mut prepared = Vec::with_capacity(files.len());
        for (abs_path, layers) in files {
            let path = path_text(abs_path)?;
            let current = self.store_blob(layers.current().as_bytes())?;
            let mut saved = Vec::with_capacity(layers.layers().len());
            for (ordinal, layer) in layers.layers().iter().enumerate() {
                saved.push((
                    ordinal as u64,
                    layer.id,
                    self.store_blob(layer.review.baseline().as_bytes())?,
                    self.store_blob(layer.review.agent().as_bytes())?,
                    encode_origins(layer.review.origins()),
                    encode_removals(layer.review.removals()),
                ));
            }
            prepared.push((path, current, saved));
        }
        let connection = self.connection.lock();
        connection.with_savepoint("save_files", || {
            for (written, (path, current, saved)) in prepared.iter().enumerate() {
                if written >= self.fail_after_files.load(Ordering::Relaxed) {
                    bail!("saving {path} to the review ledger failed (injected by a test)");
                }
                connection.exec_bound::<(&str, &str)>(
                    "INSERT INTO files (abs_path, current_blob) VALUES (?, ?)
                     ON CONFLICT(abs_path) DO UPDATE SET current_blob = excluded.current_blob",
                )?((path, &current.0))?;
                let known = connection.select_bound::<&str, u64>(
                    "SELECT id FROM file_layers WHERE abs_path = ? AND baseline_blob IS NOT NULL",
                )?(path)?;
                for id in known {
                    if !saved.iter().any(|(_, layer, ..)| layer.0 == id) {
                        connection.exec_bound::<u64>("DELETE FROM file_layers WHERE id = ?")?(id)?;
                    }
                }
                for (ordinal, layer, baseline, agent, origins, removals) in saved {
                    let updated = connection
                        .select_row_bound::<(u64, &str, &str, &str, &str, u64, &str), u64>(
                            "UPDATE file_layers
                             SET ordinal = ?, baseline_blob = ?, agent_blob = ?, origins = ?,
                                 removals = ?
                             WHERE id = ? AND abs_path = ?
                             RETURNING id",
                        )?((
                        *ordinal,
                        &baseline.0,
                        &agent.0,
                        origins,
                        removals,
                        layer.0,
                        path,
                    ))?;
                    if updated.is_none() {
                        bail!("layer {layer:?} was never added for {path}");
                    }
                }
            }
            Ok(())
        })
    }

    pub fn load(&self) -> Result<LedgerSnapshot> {
        let connection = self.connection.lock();
        let sessions = connection
            .select::<(String, String, String, i64, Option<i64>, Option<String>)>(
                "SELECT id, provider, label, started_at, ended_at, end_status
                 FROM sessions ORDER BY started_at, id",
            )?()?
        .into_iter()
        .map(
            |(id, provider, label, started_at, ended_at, end_status)| StoredSession {
                id,
                provider,
                label,
                started_at,
                ended_at,
                end_status,
            },
        )
        .collect();
        let current_blobs: collections::HashMap<String, String> =
            connection.select::<(String, String)>("SELECT abs_path, current_blob FROM files")?()?
                .into_iter()
                .collect();
        type LayerRow = (
            u64,
            String,
            String,
            String,
            bool,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let rows = connection.select::<LayerRow>(
            "SELECT id, session_id, abs_path, baseline_source, created, captured_blob,
                    baseline_blob, agent_blob, origins, removals
             FROM file_layers ORDER BY abs_path, ordinal NULLS LAST, id",
        )?()?;
        drop(connection);

        let mut files: Vec<StoredFile> = Vec::new();
        let mut index = 0;
        while index < rows.len() {
            let path = rows[index].2.clone();
            let end = rows[index..]
                .iter()
                .position(|row| row.2 != path)
                .map_or(rows.len(), |offset| index + offset);
            files.push(self.load_file(&path, &rows[index..end], current_blobs.get(&path))?);
            index = end;
        }
        Ok(LedgerSnapshot { sessions, files })
    }

    #[allow(clippy::type_complexity)]
    fn load_file(
        &self,
        path: &str,
        rows: &[(
            u64,
            String,
            String,
            String,
            bool,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        )],
        current_blob: Option<&String>,
    ) -> Result<StoredFile> {
        let current = current_blob
            .map(|key| self.text_blob(&BlobKey(key.clone())))
            .transpose()?;
        let mut layers = Vec::with_capacity(rows.len());
        let mut layer_info = Vec::with_capacity(rows.len());
        let mut unsaved = Vec::new();
        for (id, session_id, _, source, created, captured, baseline, agent, origins, removals) in
            rows
        {
            let info = StoredLayer {
                id: LayerId(*id),
                session_id: session_id.clone(),
                source: parse_source(source)?,
                created: *created,
            };
            match (baseline, agent, origins, removals, &current) {
                (Some(baseline), Some(agent), Some(origins), Some(removals), Some(current)) => {
                    layers.push(Layer {
                        id: info.id,
                        review: FileReview::restore(
                            self.text_blob(&BlobKey(baseline.clone()))?,
                            self.text_blob(&BlobKey(agent.clone()))?,
                            current.clone(),
                            decode_origins(origins)?,
                            decode_removals(removals)?,
                        )?,
                    });
                    layer_info.push(info);
                }
                _ => {
                    let captured = captured
                        .as_ref()
                        .map(|key| self.text_blob(&BlobKey(key.clone())))
                        .transpose()?;
                    unsaved.push((info, captured));
                }
            }
        }
        let current = match current {
            Some(current) => current,
            None => unsaved
                .iter()
                .find_map(|(_, captured)| captured.clone())
                .unwrap_or_default(),
        };
        Ok(StoredFile {
            abs_path: PathBuf::from(path),
            layers: FileLayers::restore(current, layers)?,
            layer_info,
            unsaved,
        })
    }

    /// The directory where a session's displaced files are kept.
    pub fn kept_directory(&self, session_id: &str) -> PathBuf {
        let name: String = session_id
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() || character == '-' {
                    character
                } else {
                    '_'
                }
            })
            .collect();
        self.root.join("shadows").join(name)
    }

    pub fn record_kept_file(
        &self,
        session_id: &str,
        abs_path: &Path,
        kept_path: &Path,
        read: &str,
        kept_at: i64,
    ) -> Result<()> {
        let read = self.store_blob(read.as_bytes())?;
        self.connection
            .lock()
            .exec_bound::<(&str, &str, &str, &str, i64)>(
                "INSERT INTO kept_files (session_id, abs_path, kept_path, read_blob, kept_at)
                 VALUES (?, ?, ?, ?, ?)",
            )?((
            session_id,
            &path_text(abs_path)?,
            &path_text(kept_path)?,
            &read.0,
            kept_at,
        ))
    }

    pub fn kept_files(&self) -> Result<Vec<KeptFile>> {
        let rows = self
            .connection
            .lock()
            .select::<(String, String, String, String, i64, bool)>(
                "SELECT session_id, abs_path, kept_path, read_blob, kept_at, needs_attention
                 FROM kept_files ORDER BY id",
            )?()?;
        rows.into_iter()
            .map(
                |(session_id, abs_path, kept_path, read, kept_at, needs_attention)| {
                    Ok(KeptFile {
                        session_id,
                        abs_path: PathBuf::from(abs_path),
                        kept_path: PathBuf::from(kept_path),
                        read: String::from_utf8(self.blob(&BlobKey(read))?)?,
                        kept_at,
                        needs_attention,
                    })
                },
            )
            .collect()
    }

    /// Move kept files older than `keep_for_seconds` (`agent_review.retention_days`) to the
    /// trash, with their records. Nothing is ever unlinked: moving keeps the file's identity,
    /// so a write through an old descriptor that lands after the check is in the trashed file,
    /// not lost (review G15-5). A kept file that holds more than the tracker read was written
    /// after the decision and is never moved; it is marked instead. A file the trash refuses
    /// stays where it is and is marked too. Recorded files expire by `kept_at`; only files in
    /// the shadows directory nobody recorded (a crash between keeping and recording) go by
    /// their modification time.
    fn trash_expired_kept_files(
        &self,
        now: i64,
        keep_for_seconds: i64,
        trash: &dyn Fn(&Path) -> Result<()>,
        collected: &mut Collected,
    ) -> Result<()> {
        let recorded = self.kept_files()?;
        let expired = self
            .connection
            .lock()
            .select_bound::<(i64, i64), (i64, String, String)>(
                "SELECT id, kept_path, read_blob FROM kept_files
                 WHERE needs_attention = 0 AND kept_at + ? < ?",
            )?((keep_for_seconds, now))?;
        for (id, kept_path, read) in expired {
            let read = self.blob(&BlobKey(read))?;
            let path = PathBuf::from(&kept_path);
            let issue = match fs::read(&path) {
                Ok(content) if content == read => match trash(&path) {
                    Ok(()) => {
                        collected.kept_files += 1;
                        None
                    }
                    Err(error) => Some(KeptFileIssue::TrashFailed(format!("{error:#}").into())),
                },
                Ok(_) => Some(KeptFileIssue::WrittenAfterDecision),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
                Err(error) => {
                    log::warn!("could not read kept file {kept_path}: {error}");
                    continue;
                }
            };
            match issue {
                Some(issue) => {
                    self.connection.lock().exec_bound::<i64>(
                        "UPDATE kept_files SET needs_attention = 1 WHERE id = ?",
                    )?(id)?;
                    let kept = recorded
                        .iter()
                        .find(|kept| kept.kept_path == path)
                        .cloned()
                        .map(|kept| KeptFile {
                            needs_attention: true,
                            ..kept
                        });
                    collected
                        .needs_attention
                        .extend(kept.map(|kept| (kept.abs_path, kept.kept_path, issue)));
                }
                None => {
                    self.connection
                        .lock()
                        .exec_bound::<i64>("DELETE FROM kept_files WHERE id = ?")?(
                        id
                    )?;
                }
            }
        }

        let shadows = self.root.join("shadows");
        let Ok(sessions) = fs::read_dir(&shadows) else {
            return Ok(());
        };
        let known: collections::HashSet<PathBuf> =
            recorded.into_iter().map(|kept| kept.kept_path).collect();
        let cutoff = std::time::UNIX_EPOCH
            + std::time::Duration::from_secs((now - keep_for_seconds).max(0) as u64);
        for session in sessions {
            let session = session?.path();
            for entry in fs::read_dir(&session)? {
                let path = entry?.path();
                if known.contains(&path) {
                    continue;
                }
                let old = fs::metadata(&path)
                    .and_then(|metadata| metadata.modified())
                    .is_ok_and(|modified| modified < cutoff);
                if !old {
                    continue;
                }
                match trash(&path) {
                    Ok(()) => collected.kept_files += 1,
                    Err(error) => collected.needs_attention.push((
                        PathBuf::new(),
                        path,
                        KeptFileIssue::TrashFailed(format!("{error:#}").into()),
                    )),
                }
            }
            if fs::remove_dir(&session).is_err() {
                // Not empty yet; it goes once its files expire.
            }
        }
        Ok(())
    }

    /// Drop sessions that ended more than `keep_for_seconds` before `now` and have nothing left
    /// to review, then the oldest such sessions of any age while the blobs take more than
    /// `max_blob_bytes`, then every blob nothing refers to (Q11). A session with a pending or
    /// conflicted hunk is never dropped.
    pub fn collect_garbage(
        &self,
        now: i64,
        keep_for_seconds: i64,
        max_blob_bytes: u64,
        trash: &dyn Fn(&Path) -> Result<()>,
    ) -> Result<Collected> {
        let snapshot = self.load()?;
        let mut reviewed: Vec<&StoredSession> = snapshot
            .sessions
            .iter()
            .filter(|session| session.ended_at.is_some())
            .filter(|session| {
                snapshot.files.iter().all(|file| {
                    file.layer_info
                        .iter()
                        .filter(|info| info.session_id == session.id)
                        .all(|info| file.layers.hunks(info.id).is_empty())
                })
            })
            .collect();
        reviewed.sort_by_key(|session| session.ended_at);

        let mut collected = Collected::default();
        let mut blob_bytes = self.blob_bytes()?;
        for session in reviewed {
            let expired = session
                .ended_at
                .is_some_and(|ended_at| ended_at + keep_for_seconds < now);
            if !expired && blob_bytes <= max_blob_bytes {
                continue;
            }
            self.connection
                .lock()
                .exec_bound::<&str>("DELETE FROM sessions WHERE id = ?")?(&session.id)?;
            collected.sessions.push(session.id.clone());
            collected.blobs += self.remove_unreferenced_blobs()?;
            blob_bytes = self.blob_bytes()?;
        }
        self.trash_expired_kept_files(now, keep_for_seconds, trash, &mut collected)?;
        collected.blobs += self.remove_unreferenced_blobs()?;
        Ok(collected)
    }

    fn remove_unreferenced_blobs(&self) -> Result<usize> {
        let connection = self.connection.lock();
        connection
            .exec("DELETE FROM files WHERE abs_path NOT IN (SELECT abs_path FROM file_layers)")?(
        )?;
        let mut referenced = collections::HashSet::default();
        for query in [
            "SELECT current_blob FROM files",
            "SELECT captured_blob FROM file_layers",
            "SELECT baseline_blob FROM file_layers",
            "SELECT agent_blob FROM file_layers",
            "SELECT read_blob FROM kept_files",
        ] {
            referenced.extend(
                connection.select::<Option<String>>(query)?()?
                    .into_iter()
                    .flatten(),
            );
        }
        drop(connection);
        let mut removed = 0;
        for (key, path) in self.blob_files()? {
            if !referenced.contains(&key) {
                fs::remove_file(&path).with_context(|| format!("removing {}", path.display()))?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    fn blob_bytes(&self) -> Result<u64> {
        let mut total = 0;
        for (_, path) in self.blob_files()? {
            total += fs::metadata(&path)?.len();
        }
        Ok(total)
    }

    fn blob_files(&self) -> Result<Vec<(String, PathBuf)>> {
        let mut files = Vec::new();
        for shard in fs::read_dir(self.root.join("blobs"))? {
            let shard = shard?.path();
            if !shard.is_dir() {
                continue;
            }
            for entry in fs::read_dir(&shard)? {
                let path = entry?.path();
                if let Some(key) = path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_suffix(".zst"))
                {
                    files.push((key.to_owned(), path.clone()));
                }
            }
        }
        Ok(files)
    }

    fn blob_path(&self, key: &BlobKey) -> PathBuf {
        let shard = key.0.get(..2).unwrap_or("00");
        self.root
            .join("blobs")
            .join(shard)
            .join(format!("{}.zst", key.0))
    }
}

fn path_text(path: &Path) -> Result<String> {
    path.to_str()
        .map(str::to_owned)
        .ok_or_else(|| anyhow!("{} is not valid UTF-8", path.display()))
}

fn source_name(source: BaselineSource) -> &'static str {
    match source {
        BaselineSource::PreWrite => "prewrite",
        BaselineSource::MoonWrite => "moon_write",
        BaselineSource::Shadow => "shadow",
        BaselineSource::GitIndex => "git_index",
        BaselineSource::Unavailable => "none",
    }
}

fn parse_source(name: &str) -> Result<BaselineSource> {
    Ok(match name {
        "prewrite" => BaselineSource::PreWrite,
        "moon_write" => BaselineSource::MoonWrite,
        "shadow" => BaselineSource::Shadow,
        "git_index" => BaselineSource::GitIndex,
        "none" => BaselineSource::Unavailable,
        other => bail!("unknown baseline source {other:?}"),
    })
}

fn encode_origin(origin: Origin) -> String {
    match origin {
        Origin::Baseline => "B".into(),
        Origin::Agent => "A".into(),
        Origin::Human => "H".into(),
        Origin::External => "X".into(),
        Origin::OtherSession(layer) => format!("S{}", layer.0),
    }
}

fn decode_origin(token: &str) -> Result<Origin> {
    Ok(match token {
        "B" => Origin::Baseline,
        "A" => Origin::Agent,
        "H" => Origin::Human,
        "X" => Origin::External,
        other => match other.strip_prefix('S') {
            Some(layer) => Origin::OtherSession(LayerId(
                layer
                    .parse()
                    .with_context(|| format!("bad origin {other:?}"))?,
            )),
            None => bail!("bad origin {other:?}"),
        },
    })
}

fn encode_origins(origins: &[Origin]) -> String {
    origins
        .iter()
        .map(|origin| encode_origin(*origin))
        .collect::<Vec<_>>()
        .join(",")
}

fn decode_origins(text: &str) -> Result<Vec<Origin>> {
    if text.is_empty() {
        return Ok(Vec::new());
    }
    text.split(',').map(decode_origin).collect()
}

fn encode_removals(removals: &[Option<Origin>]) -> String {
    removals
        .iter()
        .map(|removal| removal.map_or_else(|| "-".to_owned(), encode_origin))
        .collect::<Vec<_>>()
        .join(",")
}

fn decode_removals(text: &str) -> Result<Vec<Option<Origin>>> {
    text.split(',')
        .map(|token| match token {
            "-" => Ok(None),
            token => decode_origin(token).map(Some),
        })
        .collect()
}

static TEMPORARY_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Write `content` to a fresh temporary file next to `path`, sync it, rename it over `path` and
/// sync the directory. The temporary name is new for every call and opened with `create_new`, so
/// it never truncates or follows anything already there.
pub(crate) fn write_atomically(path: &Path, content: &[u8]) -> Result<()> {
    let parent = path.parent().context("path has no parent directory")?;
    let name = path
        .file_name()
        .context("path has no file name")?
        .to_string_lossy();
    let (temporary, mut file) = loop {
        let candidate = parent.join(format!(
            ".{name}.moon-tmp-{}-{}",
            std::process::id(),
            TEMPORARY_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => break (candidate, file),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("creating a temporary file for {}", path.display()));
            }
        }
    };
    let written = file
        .write_all(content)
        .map_err(anyhow::Error::from)
        .and_then(|()| full_sync(&file))
        .and_then(|()| fs::rename(&temporary, path).map_err(anyhow::Error::from));
    if let Err(error) = written {
        if let Err(cleanup) = fs::remove_file(&temporary) {
            log::warn!("could not remove {}: {cleanup}", temporary.display());
        }
        return Err(error);
    }
    full_sync(&File::open(parent)?)
}

/// `fsync` on Linux; `F_FULLFSYNC` on macOS, where `fsync` stops at the drive's cache.
fn full_sync(file: &File) -> Result<()> {
    #[cfg(target_os = "macos")]
    {
        use std::os::fd::AsRawFd as _;
        // SAFETY: the descriptor belongs to `file`, which outlives the call.
        if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_FULLFSYNC) } == 0 {
            return Ok(());
        }
        // Some file systems (network shares, some external drives) refuse F_FULLFSYNC.
    }
    file.sync_all()?;
    Ok(())
}

/// Move a file to the system trash (on macOS, `NSFileManager trashItemAtURL`).
pub fn move_to_trash(path: &Path) -> Result<()> {
    let path = std::path::absolute(path)?;
    trash::delete(&path).with_context(|| format!("moving {} to the trash", path.display()))
}
