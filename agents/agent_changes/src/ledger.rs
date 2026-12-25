use std::{
    fs::{self, File, OpenOptions},
    io::Write as _,
    path::{Path, PathBuf},
    sync::Arc,
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context as _, Result, anyhow, bail};
use futures::future::BoxFuture;
use parking_lot::{Mutex, RwLock};
use sha2::{Digest as _, Sha256};
use sqlez::connection::Connection;

use crate::{
    BaselineSource, KeptFileIssue,
    layers::{FileDecision, FileLayers, Layer},
    review::{FileReview, LayerId, Origin},
};

pub(crate) const MIGRATIONS: &[&str] = &[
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
    r#"
    CREATE TABLE decisions (
        id INTEGER PRIMARY KEY,
        review_epoch INTEGER NOT NULL,
        kind TEXT NOT NULL,
        state TEXT NOT NULL,
        files_blob TEXT NOT NULL,
        at INTEGER NOT NULL
    ) STRICT;
    "#,
    r#"
    ALTER TABLE turns ADD COLUMN turn_no INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE turns ADD COLUMN start_order INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE turns ADD COLUMN checkpointed INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE turns ADD COLUMN settled INTEGER NOT NULL DEFAULT 0;
    ALTER TABLE turns ADD COLUMN outcome TEXT;
    ALTER TABLE turns ADD COLUMN measured_started_at INTEGER;
    ALTER TABLE turns ADD COLUMN measured_ended_at INTEGER;
    ALTER TABLE turns ADD COLUMN model TEXT;
    ALTER TABLE turns ADD COLUMN pieces TEXT;
    ALTER TABLE turns ADD COLUMN steps INTEGER;
    ALTER TABLE turns ADD COLUMN input_tokens INTEGER;
    ALTER TABLE turns ADD COLUMN cached_input_tokens INTEGER;
    ALTER TABLE turns ADD COLUMN output_tokens INTEGER;
    ALTER TABLE turns ADD COLUMN usage_source TEXT;
    ALTER TABLE turns ADD COLUMN check_passed INTEGER;
    UPDATE turns SET turn_no = (
        SELECT COUNT(*) FROM turns AS earlier
        WHERE earlier.session_id = turns.session_id AND earlier.id <= turns.id
    );
    CREATE INDEX turns_by_session ON turns(session_id, turn_no);
    CREATE TABLE tool_events (
        id INTEGER PRIMARY KEY,
        turn_id INTEGER NOT NULL REFERENCES turns(id) ON DELETE CASCADE,
        step INTEGER NOT NULL,
        tool TEXT NOT NULL,
        raw_bytes INTEGER NOT NULL,
        duration_ms INTEGER NOT NULL,
        sandboxed INTEGER,
        is_error INTEGER NOT NULL,
        pieces TEXT NOT NULL,
        at INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX tool_events_by_turn ON tool_events(turn_id);
    CREATE TABLE turn_files (
        session_id TEXT NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
        turn_id INTEGER NOT NULL REFERENCES turns(id) ON DELETE CASCADE,
        abs_path TEXT NOT NULL,
        existed_before INTEGER NOT NULL,
        before_blob TEXT,
        before_bytes INTEGER NOT NULL DEFAULT 0,
        before_mode INTEGER,
        after_hash TEXT,
        after_bytes INTEGER NOT NULL DEFAULT 0,
        left_hash TEXT,
        left_order INTEGER NOT NULL DEFAULT 0,
        captured INTEGER NOT NULL,
        not_captured_reason TEXT,
        unreported INTEGER NOT NULL DEFAULT 0,
        mixed_with TEXT,
        additions INTEGER NOT NULL DEFAULT 0,
        deletions INTEGER NOT NULL DEFAULT 0,
        PRIMARY KEY (turn_id, abs_path)
    ) STRICT;
    CREATE INDEX turn_files_by_path ON turn_files(abs_path);
    CREATE INDEX turn_files_by_session ON turn_files(session_id);
    CREATE INDEX turn_files_by_order ON turn_files(left_order);
    CREATE TABLE overlay_notes (
        id INTEGER PRIMARY KEY,
        project_root TEXT NOT NULL,
        symbol_path TEXT NOT NULL,
        abs_path TEXT NOT NULL,
        kind TEXT NOT NULL,
        body TEXT NOT NULL,
        session_id TEXT,
        turn_id INTEGER,
        created_at INTEGER NOT NULL,
        file_hash_at_creation TEXT NOT NULL,
        forgotten_at INTEGER
    ) STRICT;
    CREATE INDEX overlay_notes_by_symbol ON overlay_notes(project_root, symbol_path);
    "#,
    r#"
    ALTER TABLE turns ADD COLUMN prompt_title TEXT;
    ALTER TABLE turns ADD COLUMN transcript_entry INTEGER;
    ALTER TABLE turns ADD COLUMN prompt_sent_at INTEGER;
    "#,
    r#"
    ALTER TABLE overlay_notes ADD COLUMN turn_no INTEGER;
    ALTER TABLE overlay_notes ADD COLUMN file_lines BLOB;
    UPDATE overlay_notes SET turn_no = (
        SELECT turns.turn_no FROM turns WHERE turns.id = overlay_notes.turn_id
    );
    "#,
    // Without references to sessions or turns, because these outlive both.
    r#"
    CREATE TABLE decided_changes (
        id INTEGER PRIMARY KEY,
        decision TEXT NOT NULL,
        hunk TEXT NOT NULL,
        abs_path TEXT NOT NULL,
        start_row INTEGER NOT NULL,
        before_text TEXT NOT NULL,
        after_text TEXT NOT NULL,
        verdict TEXT NOT NULL,
        reason TEXT,
        provider TEXT NOT NULL,
        session_id TEXT NOT NULL,
        turn_id INTEGER,
        decided_at INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX decided_changes_by_decision ON decided_changes(decision);
    CREATE TABLE review_rules (
        id INTEGER PRIMARY KEY,
        project_root TEXT NOT NULL,
        kind TEXT NOT NULL,
        pattern TEXT NOT NULL,
        message TEXT NOT NULL,
        ignored TEXT NOT NULL,
        created_at INTEGER NOT NULL
    ) STRICT;
    "#,
];

/// The review itself needs only these. A failure in a later migration leaves them as they were,
/// so the ledger still opens for review, without checkpoints.
pub(crate) const REVIEW_MIGRATIONS: usize = 3;
const MIGRATION_DOMAIN: &str = "agent_review";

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

/// What garbage collection removed.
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
    pub(crate) connection: Mutex<Connection>,
    /// Set when the tables behind checkpoints, turn records and notes could not be created.
    pub(crate) checkpoints_error: Option<String>,
    /// Held for reading from storing a blob until a row names it, and for writing by the sweep
    /// that deletes blobs no row names.
    pub(crate) blob_gate: RwLock<()>,
    pins: Arc<Mutex<collections::HashMap<String, usize>>>,
    /// Tests make a save fail once this many of its files are written, so they can check a
    /// failed save leaves nothing half written.
    pub(crate) fail_after_files: AtomicUsize,
    /// Tests return from [`Ledger::add_layer`] after the blob and the intent are durable and
    /// before the `file_layers` row exists.
    pub(crate) stop_after_intent: AtomicBool,
}

impl Ledger {
    /// Open the ledger, creating or upgrading its database. When only the tables for checkpoints
    /// cannot be created, this still succeeds and [`Ledger::checkpoints_unavailable`] says why.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self> {
        Self::open_with_migrations(root.into(), MIGRATIONS)
    }

    pub(crate) fn open_with_migrations(root: PathBuf, migrations: &[&'static str]) -> Result<Self> {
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
        let review_migrations = migrations.get(..REVIEW_MIGRATIONS).unwrap_or(migrations);
        let backed_up = back_up(&connection, &root, migrations.len());
        // There is no review without these, so a failed backup does not hold them back.
        connection.migrate(MIGRATION_DOMAIN, review_migrations, &mut |_, _, _| false)?;
        let upgraded = backed_up
            .context("backing up the ledger before upgrading it")
            .and_then(|()| connection.migrate(MIGRATION_DOMAIN, migrations, &mut |_, _, _| false))
            .and_then(|()| {
                if migrations.len() > REVIEW_MIGRATIONS {
                    Self::close_unfinished_turns(&connection, unix_now())
                } else {
                    bail!("this ledger was opened without checkpoint tables")
                }
            });
        let checkpoints_error = upgraded.err().map(|error| {
            log::error!("agent checkpoints are off: {error:#}");
            format!("{error:#}")
        });
        let scratch = root.join("scratch");
        if scratch.exists()
            && let Err(error) = fs::remove_dir_all(&scratch)
        {
            log::warn!("could not clear {}: {error}", scratch.display());
        }
        Ok(Self {
            root,
            connection: Mutex::new(connection),
            checkpoints_error,
            blob_gate: RwLock::new(()),
            pins: Arc::default(),
            fail_after_files: AtomicUsize::new(usize::MAX),
            stop_after_intent: AtomicBool::new(false),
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

    /// Store a blob that only memory refers to. Garbage collection leaves it alone until the pin
    /// is dropped.
    pub(crate) fn store_pinned_blob(&self, content: &[u8]) -> Result<BlobPin> {
        let _gate = self.blob_gate.read();
        let key = self.store_blob(content)?;
        *self.pins.lock().entry(key.0.clone()).or_default() += 1;
        Ok(BlobPin {
            key,
            pins: self.pins.clone(),
        })
    }

    /// A path for a temporary file or directory, removed when the returned value is dropped or
    /// the ledger next opens.
    pub(crate) fn scratch_path(&self) -> Result<ScratchPath> {
        let directory = self.root.join("scratch");
        fs::create_dir_all(&directory)
            .with_context(|| format!("creating {}", directory.display()))?;
        Ok(ScratchPath(directory.join(format!(
            "{}-{}",
            std::process::id(),
            TEMPORARY_COUNTER.fetch_add(1, Ordering::Relaxed)
        ))))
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

    pub(crate) fn text_blob(&self, key: &BlobKey) -> Result<String> {
        String::from_utf8(self.blob(key)?).with_context(|| format!("blob {} is not text", key.0))
    }

    pub fn record_session(&self, session: &StoredSession) -> Result<()> {
        self.record_session_with(&self.connection.lock(), session)
    }

    fn record_session_with(&self, connection: &Connection, session: &StoredSession) -> Result<()> {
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
        self.begin_turn_with(&self.connection.lock(), session_id, at)
    }

    /// Record the session and begin its turn in one step, so that garbage collection cannot drop
    /// the session in between.
    pub(crate) fn start_turn(&self, session: &StoredSession, at: i64) -> Result<u64> {
        let connection = self.connection.lock();
        connection.with_savepoint("start_turn", || {
            self.record_session_with(&connection, session)?;
            self.begin_turn_with(&connection, &session.id, at)
        })
    }

    fn begin_turn_with(&self, connection: &Connection, session_id: &str, at: i64) -> Result<u64> {
        // A new turn reopens a session that an earlier turn ended.
        connection.exec_bound::<&str>(
            "UPDATE sessions SET ended_at = NULL, end_status = NULL WHERE id = ?",
        )?(session_id)?;
        if self.checkpoints_error.is_some() {
            return connection.select_row_bound::<(&str, i64), u64>(
                "INSERT INTO turns (session_id, started_at) VALUES (?, ?) RETURNING id",
            )?((session_id, at))?
            .context("inserting a turn returned no id");
        }
        connection.select_row_bound::<(&str, i64, &str), u64>(
            "INSERT INTO turns (session_id, started_at, checkpointed, start_order, turn_no)
             VALUES (?, ?, 1, (SELECT COALESCE(MAX(left_order), 0) FROM turn_files),
                     (SELECT COALESCE(MAX(turn_no), 0) + 1 FROM turns WHERE session_id = ?))
             RETURNING id",
        )?((session_id, at, session_id))?
        .context("inserting a turn returned no id")
    }

    pub fn end_turn(&self, turn: u64, end_status: &str, at: i64) -> Result<()> {
        let connection = self.connection.lock();
        connection.exec_bound::<(i64, &str, u64)>(
            "UPDATE turns SET ended_at = ?, end_status = ? WHERE id = ?",
        )?((at, end_status, turn))?;
        if self.checkpoints_error.is_none() {
            let outcome = match end_status {
                "done" => "completed",
                "error" => "error",
                _ => "stopped",
            };
            // A saved turn record already says it more exactly.
            connection.exec_bound::<(&str, u64)>(
                "UPDATE turns SET outcome = COALESCE(outcome, ?) WHERE id = ?",
            )?((outcome, turn))?;
        }
        Ok(())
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
        let _gate = self.blob_gate.read();
        let captured = baseline
            .map(|content| self.store_blob(content))
            .transpose()?;
        let path = path_text(abs_path)?;
        // The blob is durable before the row exists. The intent file is what a kill between
        // those two steps leaves behind, so reopening can still insert the layer (NFR-08).
        let intent = BaselineIntent {
            session_id: session_id.to_owned(),
            path: path.clone(),
            source,
            created,
            blob: captured.clone(),
        };
        self.write_intent(&intent)?;
        if self.stop_after_intent.load(Ordering::Relaxed) {
            bail!("baseline intent left in place (injected by a test)");
        }
        crash_point("baseline");
        let id = self.insert_layer(session_id, &path, source, created, captured.as_ref())?;
        self.remove_intent(&intent)?;
        Ok(id)
    }

    fn insert_layer(
        &self,
        session_id: &str,
        path: &str,
        source: BaselineSource,
        created: bool,
        captured: Option<&BlobKey>,
    ) -> Result<LayerId> {
        let connection = self.connection.lock();
        connection.with_savepoint("insert_layer", || {
            // SQLite hands the id of a deleted last row out again, while other layers' origins and
            // decisions in memory can still name it. The highest id ever used is kept in the
            // database header, which needs no migration that could fail.
            let id = connection.select_row::<u64>(
                "SELECT MAX(COALESCE((SELECT MAX(id) FROM file_layers), 0),
                            (SELECT user_version FROM pragma_user_version)) + 1",
            )?()?
            .context("choosing a file layer id returned nothing")?;
            connection.exec_bound::<((u64, &str, &str), (&str, bool, Option<&str>))>(
                "INSERT INTO file_layers
                     (id, session_id, abs_path, baseline_source, created, captured_blob)
                 VALUES (?, ?, ?, ?, ?, ?)",
            )?((
                (id, session_id, path),
                (
                    source_name(source),
                    created,
                    captured.map(|key| key.0.as_str()),
                ),
            ))?;
            connection.exec(&format!("PRAGMA user_version = {id}"))?()?;
            Ok(LayerId(id))
        })
    }

    /// A person saved the file after its baseline was captured and before the agent's write was
    /// recorded, so their text is the baseline.
    pub(crate) fn replace_captured(&self, layer: LayerId, content: &str) -> Result<()> {
        let _gate = self.blob_gate.read();
        let blob = self.store_blob(content.as_bytes())?;
        self.connection.lock().exec_bound::<(&str, u64)>(
            "UPDATE file_layers SET captured_blob = ?, created = 0
             WHERE id = ? AND baseline_blob IS NULL",
        )?((&blob.0, layer.0))
    }

    /// Record a decision before its files are written. `load` finishes or drops it by comparing
    /// each file with the two snapshots, so a kill between the write and the ledger update still
    /// leaves a review that can put the file back.
    ///
    /// `existence` says, per file, whether it exists before and after the decision, for decisions
    /// where the layers alone do not tell a deleted file from an empty one.
    pub(crate) fn begin_applying(
        &self,
        epoch: u64,
        kind: &str,
        files: &[(PathBuf, FileDecision)],
        existence: Option<&[(bool, bool)]>,
    ) -> Result<i64> {
        let encoded = encode_decision_files(files, existence)?;
        let _gate = self.blob_gate.read();
        let blob = self.store_blob(&encoded)?;
        let connection = self.connection.lock();
        connection.select_row_bound::<(u64, &str, &str, i64), i64>(
            "INSERT INTO decisions (review_epoch, kind, state, files_blob, at)
                 VALUES (?, ?, 'applying', ?, ?)
                 RETURNING id",
        )?((epoch, kind, &blob.0, unix_now()))?
        .context("inserting a decision returned no id")
    }

    pub(crate) fn finish_decision(&self, id: i64) -> Result<()> {
        self.set_decision_state(id, "applied")
    }

    pub(crate) fn cancel_decision(&self, id: i64) -> Result<()> {
        self.set_decision_state(id, "cancelled")
    }

    fn set_decision_state(&self, id: i64, state: &str) -> Result<()> {
        self.connection
            .lock()
            .exec_bound::<(&str, i64)>("UPDATE decisions SET state = ? WHERE id = ?")?((
            state, id,
        ))
    }

    /// Save every layer of a file and its current text in one transaction. Layers the ledger
    /// knows for this path but `layers` no longer holds (collapsed after review) are dropped.
    pub fn save_file(&self, abs_path: &Path, layers: &FileLayers) -> Result<()> {
        self.save_files(&[(abs_path, layers)])
    }

    /// Save several files in one transaction: a decision over many files is in the ledger
    /// whole or not at all.
    pub fn save_files(&self, files: &[(&Path, &FileLayers)]) -> Result<()> {
        let _gate = self.blob_gate.read();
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

    /// Finish what a crash left behind, then read everything. Only for a ledger that nothing
    /// uses yet: a baseline being captured and a decision being written look like a crash too.
    pub fn load(&self) -> Result<LedgerSnapshot> {
        self.replay_intents()?;
        self.recover_decisions()?;
        self.snapshot()
    }

    pub(crate) fn snapshot(&self) -> Result<LedgerSnapshot> {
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
        let _gate = self.blob_gate.read();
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
    /// conflicted hunk is never dropped. `drop_session` does what
    /// [`Ledger::drop_reviewed_session`] does, or refuses by returning false.
    pub(crate) async fn collect_garbage_with(
        &self,
        now: i64,
        keep_for_seconds: i64,
        max_blob_bytes: u64,
        trash: &(dyn Fn(&Path) -> Result<()> + Send + Sync),
        drop_session: &(dyn Fn(String, bool) -> BoxFuture<'static, Result<bool>> + Send + Sync),
    ) -> Result<Collected> {
        let mut collected = Collected::default();
        self.drop_expired_measurements(now)?;
        collected.blobs += self.remove_unreferenced_blobs()?;
        let snapshot = self.snapshot()?;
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

        let mut blob_bytes = self.blob_bytes()?;
        for session in reviewed {
            let expired = session
                .ended_at
                .is_some_and(|ended_at| ended_at + keep_for_seconds < now);
            if !expired && blob_bytes <= max_blob_bytes {
                continue;
            }
            if !drop_session(session.id.clone(), blob_bytes > max_blob_bytes).await? {
                continue;
            }
            collected.sessions.push(session.id.clone());
            collected.blobs += self.remove_unreferenced_blobs()?;
            blob_bytes = self.blob_bytes()?;
        }
        self.trash_expired_kept_files(now, keep_for_seconds, trash, &mut collected)?;
        collected.blobs += self.remove_unreferenced_blobs()?;
        Ok(collected)
    }

    /// [`Ledger::collect_garbage_with`] for a ledger that no tracker has open.
    #[cfg(test)]
    pub(crate) fn collect_garbage(
        self: &Arc<Self>,
        now: i64,
        keep_for_seconds: i64,
        max_blob_bytes: u64,
        trash: &(dyn Fn(&Path) -> Result<()> + Send + Sync),
    ) -> Result<Collected> {
        let ledger = self.clone();
        futures::executor::block_on(self.collect_garbage_with(
            now,
            keep_for_seconds,
            max_blob_bytes,
            trash,
            &move |session, force| {
                let dropped = ledger.drop_reviewed_session(&session, force);
                Box::pin(async move { dropped })
            },
        ))
    }

    pub(crate) fn remove_unreferenced_blobs(&self) -> Result<usize> {
        let _gate = self.blob_gate.write();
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
            // The before/after snapshots of a decision still in progress. The row is the only
            // reference until `load` finishes or drops it.
            "SELECT files_blob FROM decisions WHERE state = 'applying'",
        ] {
            referenced.extend(
                connection.select::<Option<String>>(query)?()?
                    .into_iter()
                    .flatten(),
            );
        }
        // Asked of the database rather than of `checkpoints_error`: a later migration can fail
        // while this one's checkpoints are still there.
        let has_checkpoints = connection
            .select_row::<u64>("SELECT COUNT(*) FROM sqlite_master WHERE name = 'turn_files'")?(
        )?;
        if has_checkpoints.is_some_and(|tables| tables > 0) {
            referenced.extend(
                connection.select::<Option<String>>("SELECT before_blob FROM turn_files")?()?
                    .into_iter()
                    .flatten(),
            );
        }
        drop(connection);
        referenced.extend(self.pins.lock().keys().cloned());
        // A baseline blob is durable before its `file_layers` row. The intent written in
        // between is what keeps the blob until that row exists.
        referenced.extend(self.intent_blob_keys()?);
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

    fn intent_path(&self, session_id: &str, path: &str) -> PathBuf {
        let mut hasher = Sha256::new();
        hasher.update(session_id.as_bytes());
        hasher.update([0]);
        hasher.update(path.as_bytes());
        self.root
            .join("intents")
            .join(format!("{:x}", hasher.finalize()))
    }

    fn write_intent(&self, intent: &BaselineIntent) -> Result<()> {
        let directory = self.root.join("intents");
        fs::create_dir_all(&directory)
            .with_context(|| format!("creating {}", directory.display()))?;
        write_atomically(
            &self.intent_path(&intent.session_id, &intent.path),
            &encode_intent(intent),
        )
    }

    fn remove_intent(&self, intent: &BaselineIntent) -> Result<()> {
        let path = self.intent_path(&intent.session_id, &intent.path);
        match fs::remove_file(&path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error).with_context(|| format!("removing {}", path.display())),
        }
    }

    /// Insert any baseline whose row never landed. The intent is written only after its blob is
    /// durable, and removed only after the row commits.
    fn replay_intents(&self) -> Result<()> {
        let directory = self.root.join("intents");
        if !directory.exists() {
            return Ok(());
        }
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let intent = decode_intent(&fs::read(entry.path())?)?;
            let existing = self
                .connection
                .lock()
                .select_row_bound::<(&str, &str), u64>(
                    "SELECT id FROM file_layers WHERE session_id = ? AND abs_path = ?",
                )?((&intent.session_id, &intent.path))?;
            if existing.is_none() {
                self.insert_layer(
                    &intent.session_id,
                    &intent.path,
                    intent.source,
                    intent.created,
                    intent.blob.as_ref(),
                )?;
            }
            fs::remove_file(entry.path())?;
        }
        Ok(())
    }

    /// Layer ids whose file did not exist before the session wrote it.
    fn created_layer_ids(&self) -> Result<collections::HashSet<u64>> {
        let rows = self
            .connection
            .lock()
            .select::<(u64, bool)>("SELECT id, created FROM file_layers")?()?;
        Ok(rows
            .into_iter()
            .filter_map(|(id, created)| created.then_some(id))
            .collect())
    }

    /// Finish or drop decisions a kill left in `applying`. Files of one decision are written one
    /// at a time, so a kill can leave them on different sides (02a §1.6: apply again or cancel,
    /// and either result has to be idempotent).
    ///
    /// Every file on `after` commits that review. Every file on `before` drops it. A mix, where
    /// each file still matches one side, is finished: the files still on `before` are written to
    /// `after`. A file that matches neither side is not overwritten. Files already on `after` are
    /// then put back, so the ledger and the disk stay on `before` and a later open does not treat
    /// the swapped text as an outside edit.
    ///
    /// An empty side of a file the agent created is a deletion. Only a missing file is on that
    /// side: an empty file that is still there is not, and it is left alone when it also does not
    /// hold the other side's text. Finishing or putting back removes the file instead of writing
    /// an empty one.
    fn recover_decisions(&self) -> Result<()> {
        let created = self.created_layer_ids()?;
        let pending = self.connection.lock().select::<(i64, String)>(
            "SELECT id, files_blob FROM decisions WHERE state = 'applying' ORDER BY id",
        )?()?;
        for (id, blob) in pending {
            let (files, existence) = decode_decision_files(&self.blob(&BlobKey(blob))?)?;
            let existence = existence.unwrap_or_else(|| {
                files
                    .iter()
                    .map(|(_, decision)| {
                        (
                            !side_deletes(&decision.before, &created),
                            !side_deletes(&decision.after, &created),
                        )
                    })
                    .collect()
            });
            let mut sides = Vec::with_capacity(files.len());
            for ((path, decision), (before_exists, after_exists)) in files.iter().zip(&existence) {
                sides.push((
                    side_matches(path, &decision.after, *after_exists)?,
                    side_matches(path, &decision.before, *before_exists)?,
                ));
            }
            let all_after = sides.iter().all(|(on_after, _)| *on_after);
            let all_before = sides.iter().all(|(_, on_before)| *on_before);
            let every_file_matches_a_side = sides
                .iter()
                .all(|(on_after, on_before)| *on_after || *on_before);
            if all_after {
                self.commit_recovered_decision(id, &files, &existence)?;
            } else if all_before {
                self.cancel_decision(id)?;
            } else if every_file_matches_a_side {
                self.rewrite_decision_files(&files, &sides, true, &existence)?;
                self.commit_recovered_decision(id, &files, &existence)?;
            } else {
                log::warn!(
                    "decision {id} was in progress when Moon stopped and a file matched neither side; files already swapped were put back and the decision was dropped"
                );
                self.rewrite_decision_files(&files, &sides, false, &existence)?;
                self.cancel_decision(id)?;
            }
        }
        Ok(())
    }

    fn commit_recovered_decision(
        &self,
        id: i64,
        files: &[(PathBuf, FileDecision)],
        existence: &[(bool, bool)],
    ) -> Result<()> {
        let left: Vec<_> = files
            .iter()
            .zip(existence)
            .map(|((path, decision), (before_exists, after_exists))| {
                (
                    path.clone(),
                    side_hash(&decision.before, *before_exists),
                    side_hash(&decision.after, *after_exists),
                )
            })
            .collect();
        self.follow_decision(&left)?;
        let saving: Vec<(&Path, &FileLayers)> = files
            .iter()
            // A rewind also writes files no session reviews.
            .filter(|(_, decision)| !decision.after.layers().is_empty())
            .map(|(path, decision)| (path.as_path(), &decision.after))
            .collect();
        self.save_files(&saving)?;
        self.finish_decision(id)
    }

    /// `to_after` writes every file still on `before` to the `after` text. Otherwise every file
    /// sitting only on `after` is written back to `before`. The exchange is the one `write_files`
    /// uses, so a file that no longer holds the expected text is left alone.
    ///
    /// A destination that deletes a file the agent created passes `None` to that exchange, the
    /// same as `apply`. A file already gone is already on that side. Putting a step back recreates
    /// a file the step removed, and removes a file the step recreated.
    fn rewrite_decision_files(
        &self,
        files: &[(PathBuf, FileDecision)],
        sides: &[(bool, bool)],
        to_after: bool,
        existence: &[(bool, bool)],
    ) -> Result<()> {
        let keeper = crate::disk_backend::Keeper::new(self.kept_directory("recover"));
        let hooks = crate::disk_backend::WriteHooks::default();
        let mut wrote = Vec::new();
        for (((path, decision), (on_after, on_before)), (before_exists, after_exists)) in files
            .iter()
            .zip(sides.iter().copied())
            .zip(existence.iter().copied())
        {
            let (source, destination, needed) = if to_after {
                (&decision.before, &decision.after, !on_after)
            } else {
                (&decision.after, &decision.before, on_after && !on_before)
            };
            let (source_removes, removing) = if to_after {
                (!before_exists, !after_exists)
            } else {
                (!after_exists, !before_exists)
            };
            if !needed || (source.current() == destination.current() && removing == source_removes)
            {
                continue;
            }
            if removing && file_is_missing(path)? {
                continue;
            }
            let content = if removing {
                None
            } else {
                Some(destination.current())
            };
            match crate::disk_backend::replace_if_unchanged(
                path,
                Some(source.current()),
                content,
                &hooks,
                &keeper,
            ) {
                Ok(kept) => {
                    if let Some(kept) = kept
                        && let Err(error) = self.record_kept_file(
                            "recover",
                            path,
                            &kept.path,
                            &kept.read,
                            unix_now(),
                        )
                    {
                        log::error!(
                            "recording the text displaced from {} failed: {error:#}",
                            path.display()
                        );
                    }
                    wrote.push(RewrittenFile {
                        path: path.clone(),
                        now: content.map(str::to_owned),
                        previous: if source_removes {
                            None
                        } else {
                            Some(source.current().to_owned())
                        },
                    });
                }
                Err(error) => {
                    for step in wrote.into_iter().rev() {
                        let keeper =
                            crate::disk_backend::Keeper::new(self.kept_directory("recover"));
                        if let Err(back) = crate::disk_backend::replace_if_unchanged(
                            &step.path,
                            step.now.as_deref(),
                            step.previous.as_deref(),
                            &crate::disk_backend::WriteHooks::default(),
                            &keeper,
                        ) {
                            log::error!("putting back {} failed: {back:#}", step.path.display());
                        }
                    }
                    return Err(error);
                }
            }
        }
        Ok(())
    }

    /// Blob keys named by baseline intents that do not yet have a `file_layers` row.
    fn intent_blob_keys(&self) -> Result<Vec<String>> {
        let directory = self.root.join("intents");
        if !directory.exists() {
            return Ok(Vec::new());
        }
        let mut keys = Vec::new();
        for entry in fs::read_dir(&directory)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            if entry.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let intent = decode_intent(&fs::read(entry.path())?)?;
            if let Some(blob) = intent.blob {
                keys.push(blob.0);
            }
        }
        Ok(keys)
    }
}

/// Keeps a blob that only memory refers to.
#[derive(Debug)]
pub struct BlobPin {
    key: BlobKey,
    pins: Arc<Mutex<collections::HashMap<String, usize>>>,
}

impl BlobPin {
    pub(crate) fn key(&self) -> &BlobKey {
        &self.key
    }
}

impl Drop for BlobPin {
    fn drop(&mut self) {
        let mut pins = self.pins.lock();
        if let Some(count) = pins.get_mut(&self.key.0) {
            *count -= 1;
            if *count == 0 {
                pins.remove(&self.key.0);
            }
        }
    }
}

#[derive(Debug)]
pub(crate) struct ScratchPath(PathBuf);

impl ScratchPath {
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for ScratchPath {
    fn drop(&mut self) {
        let removed = if self.0.is_dir() {
            fs::remove_dir_all(&self.0)
        } else {
            fs::remove_file(&self.0)
        };
        if let Err(error) = removed
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log::warn!("could not remove {}: {error}", self.0.display());
        }
    }
}

fn applied_migrations(connection: &Connection) -> Result<usize> {
    let tables = connection
        .select_row::<usize>("SELECT COUNT(*) FROM sqlite_master WHERE name = 'migrations'")?(
    )?;
    if tables.unwrap_or(0) == 0 {
        return Ok(0);
    }
    Ok(connection
        .select_row_bound::<&str, usize>("SELECT COUNT(*) FROM migrations WHERE domain = ?")?(
        MIGRATION_DOMAIN,
    )?
    .unwrap_or(0))
}

/// Copy the database before a migration changes it, once per version it is upgraded from. SQLite
/// makes the copy, so it includes what is still in the write-ahead log.
fn back_up(connection: &Connection, root: &Path, target: usize) -> Result<()> {
    let version = applied_migrations(connection)?;
    if version == 0 || version >= target {
        return Ok(());
    }
    let directory = root.join("backups");
    let backup = directory.join(format!("ledger-v{version}.db"));
    if backup.exists() {
        return Ok(());
    }
    fs::create_dir_all(&directory)?;
    let unfinished = directory.join(format!("ledger-v{version}.db.partial"));
    if unfinished.exists() {
        fs::remove_file(&unfinished)?;
    }
    {
        let copy = Connection::open_file(&unfinished.to_string_lossy())?;
        connection.backup_main(&copy)?;
        // A copy that ran out of disk space or met a lock can still report success.
        let check = copy.select_row::<String>("PRAGMA quick_check")?()?;
        if check.as_deref() != Some("ok") || applied_migrations(&copy)? != version {
            bail!("the backup of the ledger is incomplete");
        }
    }
    full_sync(&File::open(&unfinished)?)?;
    fs::rename(&unfinished, &backup)?;
    full_sync(&File::open(&directory)?)
}

struct BaselineIntent {
    session_id: String,
    path: String,
    source: BaselineSource,
    created: bool,
    blob: Option<BlobKey>,
}

/// Where a test kills the process: both variables are set only on the child. The app build
/// ignores them.
pub(crate) fn crash_point(name: &str) {
    #[cfg(not(test))]
    {
        let _ = name;
    }
    #[cfg(test)]
    {
        let Ok(point) = std::env::var("MOON_G22_CRASH_POINT") else {
            return;
        };
        let Ok(root) = std::env::var("MOON_G22_CRASH_ROOT") else {
            return;
        };
        if point != name {
            return;
        }
        let ready = Path::new(&root).join("ready");
        if let Err(error) = fs::write(&ready, name) {
            log::error!("could not mark crash point {name}: {error}");
        } else if let Ok(file) = File::open(&ready)
            && let Err(error) = file.sync_all()
        {
            log::error!("could not sync crash point {name}: {error}");
        }
        loop {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs() as i64)
}

fn disk_matches(path: &Path, expected: &str) -> Result<bool> {
    match fs::read(path) {
        Ok(bytes) => Ok(bytes == expected.as_bytes()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(expected.is_empty()),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

/// `None` is a missing file. `Some("")` is an empty file that still exists: rejecting a file the
/// agent created must remove it, while a file that already existed can be left empty.
struct RewrittenFile {
    path: PathBuf,
    now: Option<String>,
    previous: Option<String>,
}

/// The same deletion `apply` uses: every layer of this side was created by the agent, its
/// baseline is empty, and the side's text is empty. A side with no layers is not a deletion, so a
/// pre-existing file written empty still matches through [`disk_matches`].
fn side_deletes(layers: &FileLayers, created: &collections::HashSet<u64>) -> bool {
    let stored = layers.layers();
    !stored.is_empty()
        && layers.current().is_empty()
        && stored
            .iter()
            .all(|layer| created.contains(&layer.id.0) && layer.review.baseline().is_empty())
}

fn side_matches(path: &Path, layers: &FileLayers, exists: bool) -> Result<bool> {
    if exists {
        disk_matches(path, layers.current())
    } else {
        file_is_missing(path)
    }
}

fn side_hash(layers: &FileLayers, exists: bool) -> String {
    if exists {
        crate::checkpoints::content_hash(layers.current().as_bytes())
    } else {
        crate::checkpoints::MISSING.to_owned()
    }
}

fn file_is_missing(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

fn encode_intent(intent: &BaselineIntent) -> Vec<u8> {
    let mut out = Vec::new();
    for part in [
        intent.session_id.as_str(),
        intent.path.as_str(),
        source_name(intent.source),
        if intent.created { "1" } else { "0" },
        intent.blob.as_ref().map(|key| key.0.as_str()).unwrap_or(""),
    ] {
        push_str(&mut out, part);
    }
    out
}

fn decode_intent(bytes: &[u8]) -> Result<BaselineIntent> {
    let mut reader = Reader { bytes };
    let session_id = reader.string()?;
    let path = reader.string()?;
    let source = parse_source(&reader.string()?)?;
    let created = match reader.string()?.as_str() {
        "1" => true,
        "0" => false,
        other => bail!("bad baseline intent flag {other:?}"),
    };
    let blob = reader.string()?;
    let blob = (!blob.is_empty()).then_some(BlobKey(blob));
    ensure_consumed(&reader)?;
    Ok(BaselineIntent {
        session_id,
        path,
        source,
        created,
        blob,
    })
}

fn encode_decision_files(
    files: &[(PathBuf, FileDecision)],
    existence: Option<&[(bool, bool)]>,
) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    out.extend_from_slice(&(files.len() as u32).to_le_bytes());
    for (path, decision) in files {
        push_str(&mut out, &path_text(path)?);
        let before = encode_layers(&decision.before);
        let after = encode_layers(&decision.after);
        push_bytes(&mut out, &before);
        push_bytes(&mut out, &after);
    }
    for (before, after) in existence.unwrap_or_default() {
        out.extend_from_slice(&[u8::from(*before), u8::from(*after)]);
    }
    Ok(out)
}

type DecisionFiles = (Vec<(PathBuf, FileDecision)>, Option<Vec<(bool, bool)>>);

fn decode_decision_files(bytes: &[u8]) -> Result<DecisionFiles> {
    let mut reader = Reader { bytes };
    let count = reader.u32()? as usize;
    let mut files = Vec::with_capacity(count);
    for _ in 0..count {
        let path = PathBuf::from(reader.string()?);
        let before = decode_layers(&reader.owned_bytes()?)?;
        let after = decode_layers(&reader.owned_bytes()?)?;
        files.push((path, FileDecision { before, after }));
    }
    if reader.bytes.is_empty() {
        return Ok((files, None));
    }
    let mut existence = Vec::with_capacity(count);
    for _ in 0..count {
        let sides = reader.take(2)?;
        existence.push((sides.first() == Some(&1), sides.get(1) == Some(&1)));
    }
    ensure_consumed(&reader)?;
    Ok((files, Some(existence)))
}

fn encode_layers(layers: &FileLayers) -> Vec<u8> {
    let mut out = Vec::new();
    push_str(&mut out, layers.current());
    let stored = layers.layers();
    out.extend_from_slice(&(stored.len() as u32).to_le_bytes());
    for layer in stored {
        out.extend_from_slice(&layer.id.0.to_le_bytes());
        push_str(&mut out, layer.review.baseline());
        push_str(&mut out, layer.review.agent());
        push_str(&mut out, &encode_origins(layer.review.origins()));
        push_str(&mut out, &encode_removals(layer.review.removals()));
    }
    out
}

fn decode_layers(bytes: &[u8]) -> Result<FileLayers> {
    let mut reader = Reader { bytes };
    let current = reader.string()?;
    let count = reader.u32()? as usize;
    let mut layers = Vec::with_capacity(count);
    for _ in 0..count {
        let id = LayerId(reader.u64()?);
        let baseline = reader.string()?;
        let agent = reader.string()?;
        let origins = decode_origins(&reader.string()?)?;
        let removals = decode_removals(&reader.string()?)?;
        layers.push(Layer {
            id,
            review: FileReview::restore(baseline, agent, current.clone(), origins, removals)?,
        });
    }
    ensure_consumed(&reader)?;
    FileLayers::restore(current, layers)
}

fn push_str(out: &mut Vec<u8>, text: &str) {
    push_bytes(out, text.as_bytes());
}

fn push_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
    out.extend_from_slice(bytes);
}

struct Reader<'a> {
    bytes: &'a [u8],
}

impl Reader<'_> {
    fn u32(&mut self) -> Result<u32> {
        let bytes = self.take(4)?;
        let mut buffer = [0; 4];
        buffer.copy_from_slice(&bytes);
        Ok(u32::from_le_bytes(buffer))
    }

    fn u64(&mut self) -> Result<u64> {
        let bytes = self.take(8)?;
        let mut buffer = [0; 8];
        buffer.copy_from_slice(&bytes);
        Ok(u64::from_le_bytes(buffer))
    }

    fn string(&mut self) -> Result<String> {
        String::from_utf8(self.owned_bytes()?).context("review record is not text")
    }

    fn owned_bytes(&mut self) -> Result<Vec<u8>> {
        let length = self.u32()? as usize;
        self.take(length)
    }

    fn take(&mut self, length: usize) -> Result<Vec<u8>> {
        if self.bytes.len() < length {
            bail!("review record is truncated");
        }
        let (taken, rest) = self.bytes.split_at(length);
        let taken = taken.to_vec();
        self.bytes = rest;
        Ok(taken)
    }
}

fn ensure_consumed(reader: &Reader<'_>) -> Result<()> {
    if reader.bytes.is_empty() {
        Ok(())
    } else {
        bail!("review record has trailing bytes")
    }
}

pub(crate) fn path_text(path: &Path) -> Result<String> {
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
