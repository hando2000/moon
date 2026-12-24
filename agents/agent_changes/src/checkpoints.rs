use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use agent_spi::{
    PieceId, PieceOutcome, PieceRun, TokenUsage, ToolEvent, TurnOutcome, TurnRecord, UsageSource,
};
use anyhow::{Context as _, Result, bail};
use collections::{HashMap, HashSet};
use gpui::SharedString;
use sha2::{Digest as _, Sha256};
use sqlez::connection::Connection;

use crate::{
    DecisionId, FileWithout, SessionKey, TurnId, TurnStart,
    baseline::{SHADOW_FILE_LIMIT, SHADOW_TOTAL_LIMIT},
    ledger::{BlobKey, Ledger, StoredSession, path_text},
};

/// Measured tool calls are kept this long; the turns themselves stay.
pub const TOOL_EVENT_RETENTION_SECONDS: i64 = 90 * 24 * 60 * 60;
/// A session can be rewound until this long after its last turn ended.
pub const CHECKPOINT_RETENTION_SECONDS: i64 = 30 * 24 * 60 * 60;
/// Copying is one synced write per file, so a command that touches a whole tree (a branch
/// switch, a vendored dependency) stops being captured here rather than holding up the next turn.
pub(crate) const COMMAND_FILE_LIMIT: usize = 2_000;

/// The hash that stands for a file that does not exist.
pub(crate) const MISSING: &str = "";

/// The hash notes and checkpoints use for a file's content.
pub fn content_hash(content: &[u8]) -> String {
    format!("{:x}", Sha256::digest(content))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NotCapturedReason {
    /// Over 2 MiB, before or after the turn.
    TooLarge,
    /// The turn's copies reached their limit before this file.
    TurnLimit,
    NotText,
    /// A symbolic link, a directory or another special file.
    NotAFile,
    /// The turn changed the file before Moon saw what it held, for example a file Git ignores.
    NoEarlierCopy,
    /// The file, or its stored copy, cannot be read.
    Unreadable,
}

impl NotCapturedReason {
    fn name(self) -> &'static str {
        match self {
            Self::TooLarge => "too_large",
            Self::TurnLimit => "turn_limit",
            Self::NotText => "not_text",
            Self::NotAFile => "not_a_file",
            Self::NoEarlierCopy => "no_earlier_copy",
            Self::Unreadable => "unreadable",
        }
    }

    fn parse(name: &str) -> Self {
        match name {
            "too_large" => Self::TooLarge,
            "turn_limit" => Self::TurnLimit,
            "not_text" => Self::NotText,
            "not_a_file" => Self::NotAFile,
            "no_earlier_copy" => Self::NoEarlierCopy,
            _ => Self::Unreadable,
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum FileState {
    Missing,
    Text { text: String, mode: Option<u32> },
    Uncaptured(NotCapturedReason),
}

impl FileState {
    pub(crate) fn from_text(text: Option<String>) -> Self {
        text.map_or(Self::Missing, |text| Self::Text { text, mode: None })
    }

    pub(crate) fn hash(&self) -> Option<String> {
        match self {
            Self::Missing => Some(MISSING.to_owned()),
            Self::Text { text, .. } => Some(content_hash(text.as_bytes())),
            Self::Uncaptured(_) => None,
        }
    }

    pub(crate) fn text(&self) -> Option<&str> {
        match self {
            Self::Text { text, .. } => Some(text),
            _ => None,
        }
    }

    fn size(&self) -> u64 {
        self.text().map_or(0, |text| text.len() as u64)
    }
}

pub(crate) fn mode_of(metadata: &fs::Metadata) -> Option<u32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        Some(metadata.permissions().mode() & 0o777)
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        None
    }
}

pub(crate) fn read_state(path: &Path) -> Result<FileState> {
    let missing = |error: &std::io::Error| {
        matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
        )
    };
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if missing(&error) => return Ok(FileState::Missing),
        Err(error) => return Err(error).with_context(|| format!("reading {}", path.display())),
    };
    if !metadata.is_file() {
        return Ok(FileState::Uncaptured(NotCapturedReason::NotAFile));
    }
    if metadata.len() > SHADOW_FILE_LIMIT {
        return Ok(FileState::Uncaptured(NotCapturedReason::TooLarge));
    }
    match fs::read(path) {
        Ok(content) if content.len() as u64 > SHADOW_FILE_LIMIT => {
            Ok(FileState::Uncaptured(NotCapturedReason::TooLarge))
        }
        Ok(content) => Ok(match String::from_utf8(content) {
            Ok(text) => FileState::Text {
                text,
                mode: mode_of(&metadata),
            },
            Err(_) => FileState::Uncaptured(NotCapturedReason::NotText),
        }),
        Err(error) if missing(&error) => Ok(FileState::Missing),
        Err(error) => Err(error).with_context(|| format!("reading {}", path.display())),
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RewindAction {
    /// Put the earlier text back over the file.
    Restore,
    /// The rewound turns created the file.
    Delete,
    /// The rewound turns deleted the file.
    Recreate,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RewindFile {
    pub abs_path: PathBuf,
    pub action: RewindAction,
    /// The rewound turns that changed the file, oldest first.
    pub turns: Vec<u32>,
    /// What the file will hold; `None` deletes it.
    pub target: Option<String>,
    /// What the file held when the plan was made. Rewinding stops if it holds anything else.
    pub current: Option<String>,
    /// Some of the change came from something other than a reported edit: a command the agent
    /// ran, or an edit during the turn that nobody told the tracker about.
    pub includes_unreported_changes: bool,
    pub(crate) mode: Option<u32>,
    /// The session had not changed the file before the rewound turns, so nothing of it is left
    /// to review.
    pub(crate) nothing_earlier: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeptReason {
    /// Changed after the agent's last write to it.
    EditedSince,
    /// Changed between or during the rewound turns, so the agent's last write already holds
    /// text that is not the agent's.
    EditedBetween,
    /// Moon stopped before it saw the agent's write, so it cannot tell who changed the file.
    Unrecorded,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct KeptInRewind {
    pub abs_path: PathBuf,
    pub reason: KeptReason,
}

/// What rewinding a session would do. Only `restore` is written; every other file stays as it is.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RewindPlan {
    pub session: SessionKey,
    pub to_before_turn_no: u32,
    /// The turns whose file changes are undone, oldest first.
    pub turns: Vec<u32>,
    pub restore: Vec<RewindFile>,
    pub kept: Vec<KeptInRewind>,
    pub not_captured: Vec<(PathBuf, NotCapturedReason)>,
    pub changed_by_others: Vec<(PathBuf, SessionKey)>,
    /// Turns that Moon did not see end. Files that only a command changed in them are missing
    /// from this plan.
    pub incomplete_turns: Vec<u32>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RewindOutcome {
    /// Pass this to `undo` to take the rewind back, once.
    pub decision: DecisionId,
    pub files: Vec<PathBuf>,
}

/// A rewind that did not happen. Files it had already written were put back, except those listed
/// here with that as their reason.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RewindFailed {
    pub files: Vec<(PathBuf, String)>,
}

impl std::fmt::Display for RewindFailed {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "the rewind was not applied")?;
        for (path, reason) in &self.files {
            write!(formatter, "; {}: {reason}", path.display())?;
        }
        Ok(())
    }
}

impl std::error::Error for RewindFailed {}

/// The message that started a turn.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnPrompt {
    /// The message, shortened to one line.
    pub title: String,
    /// Where the message is in the chat's saved transcript, counted from 0.
    pub transcript_entry: u32,
    /// Unix time in seconds. Tells the message from another one that took its place in the chat.
    pub sent_at: i64,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TurnSummary {
    /// Counts from 1 within the session.
    pub turn_no: u32,
    pub turn_id: TurnId,
    /// Milliseconds since the Unix epoch.
    pub started_at: i64,
    /// `None` while the turn runs, and for turns from before Moon recorded outcomes.
    pub outcome: Option<TurnOutcome>,
    pub files: u32,
    pub additions: u32,
    pub deletions: u32,
    pub check_passed: Option<bool>,
    /// Whether the turn's checkpoints are kept, so that its files can go back.
    pub checkpointed: bool,
    /// `None` for turns from before Moon recorded it.
    pub prompt: Option<TurnPrompt>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct StoredTurnRecord {
    pub turn_no: u32,
    pub turn_id: TurnId,
    pub record: TurnRecord,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PieceStats {
    pub piece: PieceId,
    pub runs: u64,
    pub applied: u64,
    pub timed_out: u64,
    pub failed: u64,
    pub added_tokens: u64,
    /// Turns in which the piece ran at least once.
    pub turns: u64,
}

/// One file's checkpoint in one turn.
#[derive(Clone, Debug, Default)]
pub(crate) struct Checkpoint {
    pub turn_no: u32,
    /// [`MISSING`] when the file did not exist.
    pub before_hash: String,
    pub before_mode: Option<u32>,
    /// What the file held when the agent, or a decision after it, last wrote it. `None` when the
    /// write was never seen.
    pub left_hash: Option<String>,
    pub not_captured: Option<NotCapturedReason>,
    pub unreported: bool,
    /// Who changed the file between two of the turn's own writes.
    pub mixed_with: Option<Outsider>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum Outsider {
    Person,
    Session(String),
}

pub(crate) struct RewindInput {
    pub session: SessionKey,
    pub to_before_turn_no: u32,
    pub turns: Vec<u32>,
    pub incomplete_turns: Vec<u32>,
    /// Files the session changed before the rewound turns. `None` when some of those turns have
    /// no checkpoints to tell.
    pub changed_earlier: Option<HashSet<PathBuf>>,
    /// The session's checkpoints from the rewound turns, oldest first.
    pub files: BTreeMap<PathBuf, Vec<Checkpoint>>,
    /// What other sessions left in those files.
    pub others: HashMap<PathBuf, Vec<(String, SessionKey, String)>>,
}

/// Work out a rewind. A file is only restored when every change to it since the target turn
/// began is accounted for by the session itself; anything else is left alone and named.
pub(crate) fn plan_rewind(
    input: RewindInput,
    read: &dyn Fn(&Path) -> Result<FileState>,
    load: &dyn Fn(&str) -> Result<String>,
) -> RewindPlan {
    let mut plan = RewindPlan {
        session: input.session,
        to_before_turn_no: input.to_before_turn_no,
        turns: input.turns,
        restore: Vec::new(),
        kept: Vec::new(),
        not_captured: Vec::new(),
        changed_by_others: Vec::new(),
        incomplete_turns: input.incomplete_turns,
    };
    for (path, checkpoints) in input.files {
        let Some(first) = checkpoints.first() else {
            continue;
        };
        if let Some(reason) = checkpoints
            .iter()
            .find_map(|checkpoint| checkpoint.not_captured)
        {
            plan.not_captured.push((path, reason));
            continue;
        }
        let disk = match read(&path) {
            Ok(disk) => disk,
            Err(error) => {
                log::warn!("planning a rewind: {error:#}");
                plan.not_captured
                    .push((path, NotCapturedReason::Unreadable));
                continue;
            }
        };
        let disk_hash = disk.hash();
        if disk_hash.as_ref() == Some(&first.before_hash) {
            continue;
        }
        if let Some((outsider, reason)) = first_outside_change(&checkpoints, disk_hash.as_deref()) {
            let owner = input.others.get(&path).and_then(|others| {
                others.iter().find(|(id, _, left)| match &outsider {
                    OutsideChange::By(Outsider::Session(session)) => id == session,
                    OutsideChange::By(Outsider::Person) => false,
                    OutsideChange::To(hash) => hash.as_ref() == Some(left),
                })
            });
            match owner {
                Some((_, session, _)) => plan.changed_by_others.push((path, session.clone())),
                None => plan.kept.push(KeptInRewind {
                    abs_path: path,
                    reason,
                }),
            }
            continue;
        }
        let target = if first.before_hash == MISSING {
            None
        } else {
            match load(&first.before_hash) {
                Ok(target) => Some(target),
                Err(error) => {
                    log::error!("the checkpoint of {}: {error:#}", path.display());
                    plan.not_captured
                        .push((path, NotCapturedReason::Unreadable));
                    continue;
                }
            }
        };
        let current = disk.text().map(str::to_owned);
        plan.restore.push(RewindFile {
            action: match (&target, &current) {
                (None, _) => RewindAction::Delete,
                (Some(_), None) => RewindAction::Recreate,
                (Some(_), Some(_)) => RewindAction::Restore,
            },
            turns: checkpoints
                .iter()
                .map(|checkpoint| checkpoint.turn_no)
                .collect(),
            includes_unreported_changes: checkpoints.iter().any(|checkpoint| checkpoint.unreported),
            mode: first.before_mode,
            nothing_earlier: input
                .changed_earlier
                .as_ref()
                .is_some_and(|earlier| !earlier.contains(&path)),
            abs_path: path,
            target,
            current,
        });
    }
    plan
}

enum OutsideChange {
    By(Outsider),
    To(Option<String>),
}

fn first_outside_change(
    checkpoints: &[Checkpoint],
    disk: Option<&str>,
) -> Option<(OutsideChange, KeptReason)> {
    for (index, checkpoint) in checkpoints.iter().enumerate() {
        if let Some(outsider) = &checkpoint.mixed_with {
            return Some((
                OutsideChange::By(outsider.clone()),
                KeptReason::EditedBetween,
            ));
        }
        let next = checkpoints.get(index + 1);
        let found = match next {
            Some(next) => Some(next.before_hash.as_str()),
            None => disk,
        };
        let expected = checkpoint
            .left_hash
            .as_deref()
            .unwrap_or(&checkpoint.before_hash);
        if found != Some(expected) {
            let reason = if checkpoint.left_hash.is_none() {
                KeptReason::Unrecorded
            } else if next.is_some() {
                KeptReason::EditedBetween
            } else {
                KeptReason::EditedSince
            };
            return Some((OutsideChange::To(found.map(str::to_owned)), reason));
        }
    }
    None
}

/// Added and removed lines between two versions of a file.
pub(crate) fn line_changes(before: &str, after: &str) -> (u32, u32) {
    crate::review::changed_ranges(&crate::review::lines(before), &crate::review::lines(after))
        .iter()
        .fold((0, 0), |(additions, deletions), (old, new)| {
            (additions + new.len() as u32, deletions + old.len() as u32)
        })
}

pub(crate) fn summarize_pieces<'a>(
    events: impl IntoIterator<Item = (u64, &'a [PieceRun])>,
) -> Vec<PieceStats> {
    let mut stats: BTreeMap<PieceId, (PieceStats, HashSet<u64>)> = BTreeMap::new();
    for (turn, runs) in events {
        for run in runs {
            let (stats, turns) = stats.entry(run.piece.clone()).or_insert_with(|| {
                (
                    PieceStats {
                        piece: run.piece.clone(),
                        runs: 0,
                        applied: 0,
                        timed_out: 0,
                        failed: 0,
                        added_tokens: 0,
                        turns: 0,
                    },
                    HashSet::default(),
                )
            });
            stats.runs += 1;
            match run.outcome {
                PieceOutcome::Applied => stats.applied += 1,
                PieceOutcome::TimedOut => stats.timed_out += 1,
                PieceOutcome::Failed => stats.failed += 1,
                PieceOutcome::NothingToAdd => {}
            }
            stats.added_tokens = stats.added_tokens.saturating_add(run.added_tokens);
            turns.insert(turn);
        }
    }
    stats
        .into_values()
        .map(|(stats, turns)| PieceStats {
            turns: turns.len() as u64,
            ..stats
        })
        .collect()
}

fn outcome_name(outcome: TurnOutcome) -> &'static str {
    match outcome {
        TurnOutcome::Completed => "completed",
        TurnOutcome::Stopped => "stopped",
        TurnOutcome::Budget => "budget",
        TurnOutcome::Error => "error",
    }
}

fn parse_outcome(name: &str) -> Option<TurnOutcome> {
    Some(match name {
        "completed" => TurnOutcome::Completed,
        "stopped" => TurnOutcome::Stopped,
        "budget" => TurnOutcome::Budget,
        "error" => TurnOutcome::Error,
        _ => return None,
    })
}

/// A file a finished turn changed without a reported write.
pub(crate) struct SettledFile {
    pub path: PathBuf,
    /// `None` when the turn already has a checkpoint for the file.
    pub before: Option<FileState>,
    pub after: FileState,
}

impl Ledger {
    /// Why this ledger keeps no checkpoints, turn records or notes, if it does not.
    pub fn checkpoints_unavailable(&self) -> Option<&str> {
        self.checkpoints_error.as_deref()
    }

    pub(crate) fn ensure_checkpoints(&self) -> Result<()> {
        if let Some(error) = &self.checkpoints_error {
            bail!("checkpoints are off: {error}");
        }
        Ok(())
    }

    /// Record what a file held before a turn changed it. Only the first call for a turn and file
    /// counts.
    pub(crate) fn checkpoint_before(
        &self,
        turn: u64,
        session_id: &str,
        path: &Path,
        before: &FileState,
        unreported: bool,
    ) -> Result<()> {
        self.ensure_checkpoints()?;
        let _gate = self.blob_gate.read();
        let blob = self.store_state(before)?;
        let connection = self.connection.lock();
        connection.with_savepoint("checkpoint_before", || {
            insert_before(
                &connection,
                turn,
                session_id,
                &path_text(path)?,
                before,
                blob.as_ref(),
                unreported,
            )
        })
    }

    /// Record what a turn's latest write left in a file.
    pub(crate) fn checkpoint_after(
        &self,
        turn: u64,
        path: &Path,
        after: &FileState,
        unreported: bool,
    ) -> Result<()> {
        self.ensure_checkpoints()?;
        let connection = self.connection.lock();
        connection.with_savepoint("checkpoint_after", || {
            self.update_after(&connection, turn, &path_text(path)?, after, unreported)
        })
    }

    /// A person saved a file that the live `turn` has a checkpoint of. Before the turn's first
    /// write, their text is what the write starts from, and the state it replaces is returned.
    /// Afterwards the file holds text of both.
    pub(crate) fn follow_person_save(
        &self,
        turn: u64,
        path: &Path,
        content: &str,
    ) -> Result<Option<FileState>> {
        let Some(checkpoint) = self.checkpoint_of(turn, path)? else {
            return Ok(None);
        };
        if checkpoint.not_captured.is_some() {
            return Ok(None);
        }
        let mode = checkpoint.before_mode;
        let before = if checkpoint.before_hash == MISSING {
            FileState::Missing
        } else {
            FileState::Text {
                text: self.text_blob(&BlobKey(checkpoint.before_hash))?,
                mode,
            }
        };
        if checkpoint.left_hash.is_none() && before.text() == Some(content) {
            return Ok(None);
        }
        if checkpoint.left_hash.is_some()
            || checkpoint.unreported
            || checkpoint.mixed_with.is_some()
        {
            self.mark_mixed(turn, path, &Outsider::Person)?;
            return Ok(None);
        }
        let saved = if content.len() as u64 > SHADOW_FILE_LIMIT {
            FileState::Uncaptured(NotCapturedReason::TooLarge)
        } else {
            FileState::Text {
                text: content.to_owned(),
                mode: fs::metadata(path)
                    .ok()
                    .and_then(|metadata| mode_of(&metadata))
                    .or(mode),
            }
        };
        self.replace_before(turn, path, &saved)?;
        Ok(Some(before))
    }

    pub(crate) fn replace_before(&self, turn: u64, path: &Path, before: &FileState) -> Result<()> {
        self.ensure_checkpoints()?;
        let _gate = self.blob_gate.read();
        let blob = self.store_state(before)?;
        let connection = self.connection.lock();
        connection.with_savepoint("replace_before", || {
            let path = path_text(path)?;
            let row = connection.select_row_bound::<(u64, &str), (String, bool)>(
                "SELECT session_id, unreported FROM turn_files
                     WHERE turn_id = ? AND abs_path = ? AND left_hash IS NULL",
            )?((turn, &path))?;
            let Some((session_id, unreported)) = row else {
                return Ok(());
            };
            connection.exec_bound::<(u64, &str)>(
                "DELETE FROM turn_files WHERE turn_id = ? AND abs_path = ?",
            )?((turn, &path))?;
            insert_before(
                &connection,
                turn,
                &session_id,
                &path,
                before,
                blob.as_ref(),
                unreported,
            )
        })
    }

    pub(crate) fn mark_mixed(&self, turn: u64, path: &Path, outsider: &Outsider) -> Result<()> {
        self.ensure_checkpoints()?;
        let mixed_with = match outsider {
            Outsider::Person => "person".to_owned(),
            Outsider::Session(id) => format!("session:{id}"),
        };
        self.connection.lock().exec_bound::<(&str, u64, &str)>(
            "UPDATE turn_files SET mixed_with = COALESCE(mixed_with, ?)
                 WHERE turn_id = ? AND abs_path = ?",
        )?((&mixed_with, turn, &path_text(path)?))
    }

    /// Finish a turn's checkpoints in one transaction. Files the turn ended up not changing are
    /// dropped. `complete` is false when files its commands changed could be missing.
    pub(crate) fn settle_turn(
        &self,
        turn: u64,
        session_id: &str,
        files: &[SettledFile],
        complete: bool,
    ) -> Result<()> {
        self.ensure_checkpoints()?;
        let _gate = self.blob_gate.read();
        let mut blobs = Vec::with_capacity(files.len());
        for file in files {
            blobs.push(match &file.before {
                Some(before) => self.store_state(before)?,
                None => None,
            });
        }
        let connection = self.connection.lock();
        connection.with_savepoint("settle_turn", || {
            for (file, blob) in files.iter().zip(&blobs) {
                let path = path_text(&file.path)?;
                if let Some(before) = &file.before {
                    insert_before(
                        &connection,
                        turn,
                        session_id,
                        &path,
                        before,
                        blob.as_ref(),
                        true,
                    )?;
                }
                self.update_after(&connection, turn, &path, &file.after, true)?;
            }
            // A write that was refused or failed leaves a checkpoint with no result, and one
            // that was taken back leaves the same text.
            connection.exec_bound::<u64>(
                "DELETE FROM turn_files
                 WHERE turn_id = ? AND captured = 1 AND mixed_with IS NULL
                   AND (after_hash IS NULL OR after_hash = COALESCE(before_blob, ''))",
            )?(turn)?;
            connection.exec_bound::<(bool, u64)>("UPDATE turns SET settled = ? WHERE id = ?")?((
                complete, turn,
            ))
        })
    }

    fn store_state(&self, state: &FileState) -> Result<Option<BlobKey>> {
        state
            .text()
            .map(|text| self.store_blob(text.as_bytes()))
            .transpose()
    }

    fn update_after(
        &self,
        connection: &Connection,
        turn: u64,
        path: &str,
        after: &FileState,
        unreported: bool,
    ) -> Result<()> {
        let Some((captured, before, before_bytes)) = connection
            .select_row_bound::<(u64, &str), (bool, Option<String>, u64)>(
                "SELECT captured, before_blob, before_bytes FROM turn_files
                 WHERE turn_id = ? AND abs_path = ?",
            )?((turn, path))?
        else {
            bail!("no checkpoint was taken of {path} before it was written");
        };
        if !captured {
            return Ok(());
        }
        let used = connection.select_row_bound::<(u64, &str), u64>(
            "SELECT COALESCE(SUM(before_bytes + after_bytes), 0) FROM turn_files
                 WHERE turn_id = ? AND abs_path != ?",
        )?((turn, path))?
        .unwrap_or(0);
        let not_captured = match after {
            FileState::Uncaptured(reason) => Some(*reason),
            _ if used + before_bytes + after.size() > SHADOW_TOTAL_LIMIT => {
                Some(NotCapturedReason::TurnLimit)
            }
            _ => None,
        };
        if let Some(reason) = not_captured {
            return connection.exec_bound::<(&str, u64, &str)>(
                "UPDATE turn_files
                 SET captured = 0, not_captured_reason = ?, before_blob = NULL, before_bytes = 0,
                     after_hash = NULL, left_hash = NULL, after_bytes = 0
                 WHERE turn_id = ? AND abs_path = ?",
            )?((reason.name(), turn, path));
        }
        let before = before
            .map(|key| self.text_blob(&BlobKey(key)))
            .transpose()?
            .unwrap_or_default();
        let (additions, deletions) = line_changes(&before, after.text().unwrap_or_default());
        let hash = after.hash().context("a captured file has a hash")?;
        connection.exec_bound::<((&str, &str), (u64, u32, u32), bool, (u64, &str))>(
            "UPDATE turn_files
             SET after_hash = ?, left_hash = ?, after_bytes = ?, additions = ?, deletions = ?,
                 unreported = MAX(unreported, ?),
                 left_order = (SELECT COALESCE(MAX(left_order), 0) + 1 FROM turn_files)
             WHERE turn_id = ? AND abs_path = ?",
        )?((
            (&hash, &hash),
            (after.size(), additions, deletions),
            unreported,
            (turn, path),
        ))
    }

    pub(crate) fn checkpoint_of(&self, turn: u64, path: &Path) -> Result<Option<Checkpoint>> {
        let row = self
            .connection
            .lock()
            .select_row_bound::<(u64, &str), CheckpointRow>(&format!(
                "{SELECT_CHECKPOINTS} WHERE turn_files.turn_id = ? AND abs_path = ?"
            ))?((turn, &path_text(path)?))?;
        Ok(row.map(|row| checkpoint(row).1))
    }

    pub(crate) fn checkpoints_of(&self, turn: u64) -> Result<HashMap<PathBuf, Checkpoint>> {
        let rows = self
            .connection
            .lock()
            .select_bound::<u64, CheckpointRow>(&format!(
                "{SELECT_CHECKPOINTS} WHERE turn_files.turn_id = ?"
            ))?(turn)?;
        Ok(rows.into_iter().map(checkpoint).collect())
    }

    /// What the files a turn changed held when it began.
    pub fn turn_start(&self, turn: TurnId) -> Result<TurnStart> {
        self.ensure_checkpoints()?;
        let mut start = TurnStart::default();
        for (abs_path, checkpoint) in self.checkpoints_of(turn.0)? {
            if checkpoint.not_captured.is_some() {
                start.unknown.push(abs_path);
            } else if checkpoint.before_hash == MISSING {
                start.files.push(FileWithout {
                    abs_path,
                    text: None,
                });
            } else {
                let text = self.text_blob(&BlobKey(checkpoint.before_hash))?;
                start.files.push(FileWithout {
                    abs_path,
                    text: Some(text),
                });
            }
        }
        start.files.sort_by(|a, b| a.abs_path.cmp(&b.abs_path));
        start.unknown.sort();
        Ok(start)
    }

    /// The other session that left exactly this content in the file since `turn` began, if any.
    pub(crate) fn left_by_other_session(
        &self,
        turn: u64,
        session_id: &str,
        path: &Path,
        hash: &str,
    ) -> Result<Option<String>> {
        self.connection
            .lock()
            .select_row_bound::<(&str, &str, &str, u64), String>(
                "SELECT session_id FROM turn_files
                 WHERE abs_path = ? AND session_id != ? AND left_hash = ?
                   AND left_order > (SELECT start_order FROM turns WHERE id = ?)
                 ORDER BY left_order DESC LIMIT 1",
            )?((&path_text(path)?, session_id, hash, turn))
    }

    /// A decision wrote these files. Where a checkpoint said what the file was left with, it now
    /// says what the decision left, so the person's own decision never looks like a stray edit.
    pub(crate) fn follow_decision(&self, files: &[(PathBuf, String, String)]) -> Result<()> {
        if self.checkpoints_error.is_some() {
            return Ok(());
        }
        let connection = self.connection.lock();
        connection.with_savepoint("follow_decision", || {
            for (path, before, after) in files {
                connection.exec_bound::<(&str, &str, &str)>(
                    "UPDATE turn_files
                     SET left_hash = ?,
                         left_order = (SELECT COALESCE(MAX(left_order), 0) + 1 FROM turn_files)
                     WHERE abs_path = ? AND left_hash = ? AND turn_id = (
                         SELECT MAX(latest.turn_id) FROM turn_files AS latest
                         WHERE latest.session_id = turn_files.session_id
                           AND latest.abs_path = turn_files.abs_path
                     )",
                )?((after, &path_text(path)?, before))?;
            }
            Ok(())
        })
    }

    pub(crate) fn rewind_input(
        &self,
        session: SessionKey,
        session_id: &str,
        to_before_turn_no: u32,
        session_key: &dyn Fn(&StoredSession) -> SessionKey,
    ) -> Result<RewindInput> {
        self.ensure_checkpoints()?;
        let connection = self.connection.lock();
        let turns = connection.select_bound::<(&str, u32), (u32, bool, bool)>(
            "SELECT turn_no, checkpointed, settled FROM turns
             WHERE session_id = ? AND turn_no >= ? ORDER BY turn_no",
        )?((session_id, to_before_turn_no))?;
        if turns.first().map(|(turn_no, ..)| *turn_no) != Some(to_before_turn_no) {
            bail!("the session has no turn {to_before_turn_no}");
        }
        if let Some((turn_no, ..)) = turns.iter().find(|(_, checkpointed, _)| !checkpointed) {
            bail!("the checkpoints of turn {turn_no} are no longer kept");
        }
        let rows = connection.select_bound::<(&str, u32), CheckpointRow>(&format!(
            "{SELECT_CHECKPOINTS}
             WHERE turn_files.session_id = ? AND turns.turn_no >= ? ORDER BY turns.turn_no"
        ))?((session_id, to_before_turn_no))?;
        let mut files: BTreeMap<PathBuf, Vec<Checkpoint>> = BTreeMap::new();
        for row in rows {
            let (path, checkpoint) = checkpoint(row);
            files.entry(path).or_default().push(checkpoint);
        }
        let unknown_earlier = connection.select_row_bound::<(&str, u32), u64>(
            "SELECT COUNT(*) FROM turns
                 WHERE session_id = ? AND turn_no < ? AND checkpointed = 0",
        )?((session_id, to_before_turn_no))?
        .unwrap_or(0);
        let changed_earlier = connection.select_bound::<(&str, u32), String>(
            "SELECT DISTINCT abs_path FROM turn_files JOIN turns ON turns.id = turn_files.turn_id
             WHERE turn_files.session_id = ? AND turns.turn_no < ?",
        )?((session_id, to_before_turn_no))?;
        let mut others: HashMap<PathBuf, Vec<(String, SessionKey, String)>> = HashMap::default();
        let left = connection
            .select_bound::<(&str, (&str, u32)), ((String, String), (String, String, String))>(
                "SELECT abs_path, left_hash, sessions.id, sessions.provider, sessions.label
             FROM turn_files JOIN sessions ON sessions.id = turn_files.session_id
             WHERE session_id != ? AND left_hash IS NOT NULL AND left_order > (
                 SELECT start_order FROM turns WHERE session_id = ? AND turn_no = ?
             )
             ORDER BY left_order DESC",
            )?((session_id, (session_id, to_before_turn_no)))?;
        for ((path, left_hash), (id, provider, label)) in left {
            let path = PathBuf::from(path);
            if !files.contains_key(&path) {
                continue;
            }
            let key = session_key(&StoredSession {
                id: id.clone(),
                provider,
                label,
                started_at: 0,
                ended_at: None,
                end_status: None,
            });
            others.entry(path).or_default().push((id, key, left_hash));
        }
        Ok(RewindInput {
            session,
            to_before_turn_no,
            incomplete_turns: turns
                .iter()
                .filter(|(_, _, settled)| !settled)
                .map(|(turn_no, ..)| *turn_no)
                .collect(),
            turns: turns.into_iter().map(|(turn_no, ..)| turn_no).collect(),
            changed_earlier: (unknown_earlier == 0)
                .then(|| changed_earlier.into_iter().map(PathBuf::from).collect()),
            files,
            others,
        })
    }

    /// The files each turn changed, with the turn's session.
    pub(crate) fn files_by_turn(&self) -> Result<HashMap<u64, (String, HashSet<PathBuf>)>> {
        let mut turns: HashMap<u64, (String, HashSet<PathBuf>)> = HashMap::default();
        if self.checkpoints_error.is_some() {
            return Ok(turns);
        }
        let rows = self.connection.lock().select::<(u64, String, String)>(
            "SELECT turn_id, session_id, abs_path FROM turn_files",
        )?()?;
        for (turn, session, path) in rows {
            turns
                .entry(turn)
                .or_insert_with(|| (session, HashSet::default()))
                .1
                .insert(PathBuf::from(path));
        }
        Ok(turns)
    }

    /// Save what was measured about a turn. Saving again replaces it.
    pub fn record_turn(&self, turn: u64, record: &TurnRecord) -> Result<()> {
        self.ensure_checkpoints()?;
        let pieces = serde_json::to_string(&record.pieces)?;
        let connection = self.connection.lock();
        connection.with_savepoint("record_turn", || {
            let usage = &record.usage;
            let updated = connection.select_row_bound::<(
                (i64, i64, Option<&str>, &str, u32),
                (&str, u64, u64, u64, &str),
                (Option<bool>, u64),
            ), u64>(
                "UPDATE turns
                     SET measured_started_at = ?, measured_ended_at = ?, model = ?, pieces = ?,
                         steps = ?, outcome = ?, input_tokens = ?, cached_input_tokens = ?,
                         output_tokens = ?, usage_source = ?, check_passed = ?
                     WHERE id = ? RETURNING id",
            )?((
                (
                    record.started_at,
                    record.ended_at,
                    record.model.as_deref(),
                    &pieces,
                    record.steps,
                ),
                (
                    outcome_name(record.outcome),
                    usage.input,
                    usage.cached_input,
                    usage.output,
                    match usage.source {
                        UsageSource::Provider => "provider",
                        UsageSource::Estimated => "estimated",
                    },
                ),
                (record.check_passed, turn),
            ))?;
            if updated.is_none() {
                bail!("turn {turn} was never started");
            }
            connection.exec_bound::<u64>("DELETE FROM tool_events WHERE turn_id = ?")?(turn)?;
            let mut insert =
                connection
                    .exec_bound::<((u64, u32, &str, u64, u64), (Option<bool>, bool, &str, i64))>(
                        "INSERT INTO tool_events
                     (turn_id, step, tool, raw_bytes, duration_ms, sandboxed, is_error, pieces, at)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
                    )?;
            for event in &record.tools {
                insert((
                    (
                        turn,
                        event.step,
                        &event.tool,
                        event.raw_bytes,
                        event.duration_ms,
                    ),
                    (
                        event.sandboxed,
                        event.is_error,
                        &serde_json::to_string(&event.pieces)?,
                        record.ended_at / 1000,
                    ),
                ))?;
            }
            Ok(())
        })
    }

    pub fn describe_turn(&self, turn: u64, prompt: &TurnPrompt) -> Result<()> {
        self.ensure_checkpoints()?;
        self.connection.lock().exec_bound::<(&str, u32, i64, u64)>(
            "UPDATE turns SET prompt_title = ?, transcript_entry = ?, prompt_sent_at = ? WHERE id = ?",
        )?((&prompt.title, prompt.transcript_entry, prompt.sent_at, turn))
    }

    /// Every measured turn of a session, oldest first. `tools` is empty once its rows expired.
    pub fn turn_records(&self, session_id: &str) -> Result<Vec<StoredTurnRecord>> {
        self.ensure_checkpoints()?;
        let connection = self.connection.lock();
        type TurnRow = (
            (u64, u32, i64, i64, Option<String>),
            (String, u32, String, Option<bool>),
            (u64, u64, u64, String),
        );
        let rows = connection.select_bound::<&str, TurnRow>(
            "SELECT id, turn_no, measured_started_at, measured_ended_at, model,
                    pieces, steps, outcome, check_passed,
                    input_tokens, cached_input_tokens, output_tokens, usage_source
             FROM turns WHERE session_id = ? AND steps IS NOT NULL ORDER BY turn_no",
        )?(session_id)?;
        type EventRow = ((u32, String, u64, u64), (Option<bool>, bool, String));
        let mut events = connection.select_bound::<u64, EventRow>(
            "SELECT step, tool, raw_bytes, duration_ms, sandboxed, is_error, pieces
             FROM tool_events WHERE turn_id = ? ORDER BY id",
        )?;
        let mut records = Vec::with_capacity(rows.len());
        for (
            (id, turn_no, started_at, ended_at, model),
            (pieces, steps, outcome, check_passed),
            (input, cached_input, output, source),
        ) in rows
        {
            let tools = events(id)?
                .into_iter()
                .map(
                    |((step, tool, raw_bytes, duration_ms), (sandboxed, is_error, pieces))| {
                        Ok(ToolEvent {
                            step,
                            tool,
                            raw_bytes,
                            duration_ms,
                            sandboxed,
                            is_error,
                            pieces: serde_json::from_str(&pieces)?,
                        })
                    },
                )
                .collect::<Result<_>>()?;
            records.push(StoredTurnRecord {
                turn_no,
                turn_id: TurnId(id),
                record: TurnRecord {
                    started_at,
                    ended_at,
                    model,
                    pieces: serde_json::from_str(&pieces)?,
                    steps,
                    outcome: parse_outcome(&outcome).context("unknown turn outcome")?,
                    usage: TokenUsage {
                        input,
                        cached_input,
                        output,
                        source: if source == "estimated" {
                            UsageSource::Estimated
                        } else {
                            UsageSource::Provider
                        },
                    },
                    check_passed,
                    tools,
                },
            });
        }
        Ok(records)
    }

    pub fn turns(&self, session_id: &str) -> Result<Vec<TurnSummary>> {
        self.ensure_checkpoints()?;
        type Row = (
            (u32, u64, i64, Option<String>),
            (u32, u32, u32, Option<bool>),
            (bool, Option<String>, Option<u32>, Option<i64>),
        );
        let rows = self.connection.lock().select_bound::<&str, Row>(
            "SELECT turn_no, id, COALESCE(measured_started_at, started_at * 1000), outcome,
                    COUNT(turn_files.abs_path), COALESCE(SUM(additions), 0),
                    COALESCE(SUM(deletions), 0), check_passed,
                    checkpointed, prompt_title, transcript_entry, prompt_sent_at
             FROM turns LEFT JOIN turn_files ON turn_files.turn_id = turns.id
             WHERE turns.session_id = ? GROUP BY turns.id ORDER BY turn_no",
        )?(session_id)?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    (turn_no, id, started_at, outcome),
                    (files, additions, deletions, check_passed),
                    (checkpointed, prompt_title, transcript_entry, prompt_sent_at),
                )| TurnSummary {
                    turn_no,
                    turn_id: TurnId(id),
                    started_at,
                    outcome: outcome.as_deref().and_then(parse_outcome),
                    files,
                    additions,
                    deletions,
                    check_passed,
                    checkpointed,
                    prompt: prompt_title.zip(transcript_entry).zip(prompt_sent_at).map(
                        |((title, transcript_entry), sent_at)| TurnPrompt {
                            title,
                            transcript_entry,
                            sent_at,
                        },
                    ),
                },
            )
            .collect())
    }

    /// How each piece did over the tool calls still kept, for one model or for all.
    pub fn piece_stats(&self, model: Option<&str>) -> Result<Vec<PieceStats>> {
        self.ensure_checkpoints()?;
        let rows = self
            .connection
            .lock()
            .select_bound::<(Option<&str>, Option<&str>), (u64, String)>(
                "SELECT turn_id, tool_events.pieces
                 FROM tool_events JOIN turns ON turns.id = tool_events.turn_id
                 WHERE ? IS NULL OR turns.model = ?",
            )?((model, model))?;
        let mut events: Vec<(u64, Vec<PieceRun>)> = Vec::with_capacity(rows.len());
        for (turn, pieces) in rows {
            events.push((turn, serde_json::from_str(&pieces)?));
        }
        Ok(summarize_pieces(
            events.iter().map(|(turn, runs)| (*turn, runs.as_slice())),
        ))
    }

    /// A turn Moon did not see end ended with Moon. Its session is closed too, or nothing about
    /// it would ever expire.
    pub(crate) fn close_unfinished_turns(connection: &Connection, now: i64) -> Result<()> {
        connection.with_savepoint("close_unfinished_turns", || {
            connection.exec_bound::<i64>(
                "UPDATE sessions SET ended_at = ?
                 WHERE ended_at IS NULL
                   AND id IN (SELECT session_id FROM turns WHERE ended_at IS NULL)",
            )?(now)?;
            connection.exec_bound::<i64>(
                "UPDATE turns SET ended_at = ?, end_status = 'error', outcome = 'error'
                 WHERE ended_at IS NULL",
            )?(now)
        })
    }

    pub(crate) fn drop_expired_measurements(&self, now: i64) -> Result<()> {
        if self.checkpoints_error.is_some() {
            return Ok(());
        }
        let connection = self.connection.lock();
        connection.exec_bound::<i64>("DELETE FROM tool_events WHERE at < ?")?(
            now - TOOL_EVENT_RETENTION_SECONDS,
        )?;
        let expired = connection.select_bound::<i64, String>(
            "SELECT id FROM sessions
             WHERE ended_at < ? AND id IN (SELECT session_id FROM turn_files)",
        )?(now - CHECKPOINT_RETENTION_SECONDS)?;
        for session_id in expired {
            drop_checkpoints(&connection, &session_id)?;
        }
        Ok(())
    }

    /// Forget a reviewed session's layers, and its checkpoints when `force` is set. The session
    /// itself goes too unless its turns still hold measurements or checkpoints. Returns whether
    /// anything was dropped. A session that a new turn reopened in the meantime stays.
    pub(crate) fn drop_reviewed_session(&self, session_id: &str, force: bool) -> Result<bool> {
        let connection = self.connection.lock();
        connection.with_savepoint("drop_reviewed_session", || {
            self.drop_reviewed_session_with(&connection, session_id, force)
        })
    }

    fn drop_reviewed_session_with(
        &self,
        connection: &Connection,
        session_id: &str,
        force: bool,
    ) -> Result<bool> {
        let ended = connection.select_row_bound::<&str, bool>(
            "SELECT ended_at IS NOT NULL FROM sessions WHERE id = ?",
        )?(session_id)?;
        if ended != Some(true) {
            return Ok(false);
        }
        if self.checkpoints_error.is_none() {
            let count = |query: &str| -> Result<u64> {
                Ok(connection.select_row_bound::<&str, u64>(query)?(session_id)?.unwrap_or(0))
            };
            let measured =
                count("SELECT COUNT(*) FROM turns WHERE session_id = ? AND steps IS NOT NULL")?;
            let checkpoints = count("SELECT COUNT(*) FROM turn_files WHERE session_id = ?")?;
            if measured > 0 || (checkpoints > 0 && !force) {
                let layers = count("SELECT COUNT(*) FROM file_layers WHERE session_id = ?")?;
                connection.exec_bound::<&str>("DELETE FROM file_layers WHERE session_id = ?")?(
                    session_id,
                )?;
                if force && checkpoints > 0 {
                    drop_checkpoints(connection, session_id)?;
                }
                return Ok(layers > 0 || (force && checkpoints > 0));
            }
        }
        connection
            .exec_bound::<&str>("DELETE FROM sessions WHERE id = ? AND ended_at IS NOT NULL")?(
            session_id,
        )?;
        Ok(true)
    }
}

fn drop_checkpoints(connection: &Connection, session_id: &str) -> Result<()> {
    connection.with_savepoint("drop_checkpoints", || {
        connection.exec_bound::<&str>("UPDATE turns SET checkpointed = 0 WHERE session_id = ?")?(
            session_id,
        )?;
        connection.exec_bound::<&str>("DELETE FROM turn_files WHERE session_id = ?")?(session_id)
    })
}

fn insert_before(
    connection: &Connection,
    turn: u64,
    session_id: &str,
    path: &str,
    before: &FileState,
    blob: Option<&BlobKey>,
    unreported: bool,
) -> Result<()> {
    let used = connection.select_row_bound::<u64, u64>(
        "SELECT COALESCE(SUM(before_bytes + after_bytes), 0) FROM turn_files WHERE turn_id = ?",
    )?(turn)?
    .unwrap_or(0);
    let not_captured = match before {
        FileState::Uncaptured(reason) => Some(*reason),
        _ if used + before.size() > SHADOW_TOTAL_LIMIT => Some(NotCapturedReason::TurnLimit),
        _ => None,
    };
    let captured = not_captured.is_none();
    let mode = match before {
        FileState::Text { mode, .. } => *mode,
        _ => None,
    };
    connection.exec_bound::<(
        (&str, u64, &str, bool),
        (Option<&str>, u64, Option<u32>),
        (bool, Option<&str>, bool),
    )>(
        "INSERT INTO turn_files
             (session_id, turn_id, abs_path, existed_before, before_blob, before_bytes,
              before_mode, captured, not_captured_reason, unreported)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(turn_id, abs_path) DO NOTHING",
    )?((
        (session_id, turn, path, *before != FileState::Missing),
        (
            blob.filter(|_| captured).map(|blob| blob.0.as_str()),
            if captured { before.size() } else { 0 },
            mode,
        ),
        (
            captured,
            not_captured.map(NotCapturedReason::name),
            unreported,
        ),
    ))
}

type CheckpointRow = (
    (String, u32, Option<String>, Option<u32>),
    (Option<String>, Option<String>, bool, Option<String>),
);

const SELECT_CHECKPOINTS: &str =
    "SELECT abs_path, turns.turn_no, before_blob, before_mode, left_hash, not_captured_reason,
            unreported, mixed_with
     FROM turn_files JOIN turns ON turns.id = turn_files.turn_id";

fn checkpoint(row: CheckpointRow) -> (PathBuf, Checkpoint) {
    let (
        (path, turn_no, before_blob, before_mode),
        (left_hash, not_captured, unreported, mixed_with),
    ) = row;
    (
        PathBuf::from(path),
        Checkpoint {
            turn_no,
            before_hash: before_blob.unwrap_or_else(|| MISSING.to_owned()),
            before_mode,
            left_hash,
            not_captured: not_captured.as_deref().map(NotCapturedReason::parse),
            unreported,
            mixed_with: mixed_with.map(|name| match name.strip_prefix("session:") {
                Some(id) => Outsider::Session(id.to_owned()),
                None => Outsider::Person,
            }),
        },
    )
}

pub const NOTE_LENGTH_LIMIT: usize = 500;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NoteKind {
    /// Why the person rejected a change.
    RejectReason,
    /// Something the person wrote about the symbol without rejecting anything.
    Note,
}

impl NoteKind {
    fn name(self) -> &'static str {
        match self {
            Self::RejectReason => "reject_reason",
            Self::Note => "note",
        }
    }
}

/// A note the person typed about a symbol. Only their own words belong in `body`: it is later
/// shown to a model.
#[derive(Clone, Debug)]
pub struct NewNote {
    pub project_root: PathBuf,
    pub symbol_path: String,
    pub abs_path: PathBuf,
    pub kind: NoteKind,
    pub body: String,
    pub session: Option<SessionKey>,
    pub turn: Option<TurnId>,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct NoteId(pub i64);

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct OverlayNote {
    pub id: NoteId,
    pub symbol_path: String,
    pub abs_path: PathBuf,
    pub kind: NoteKind,
    pub body: String,
    /// The provider and id of the session the note came from.
    pub session: Option<SharedString>,
    pub turn: Option<TurnId>,
    /// The number of `turn` within its session.
    pub turn_no: Option<u32>,
    /// Seconds since the Unix epoch.
    pub created_at: i64,
    /// The file changed a lot since the note was written. A stale note is shown to the person
    /// and never to a model.
    pub stale: bool,
}

/// What a noted file held, kept small: enough to tell later how much of it is still there.
#[derive(Clone, Debug)]
pub(crate) struct NotedFile {
    hash: String,
    /// A sorted hash of every line that is not blank. `None` for a note from before Moon kept
    /// them, which any change to the file makes stale.
    lines: Option<Vec<u32>>,
}

impl NotedFile {
    pub(crate) fn new(content: &[u8]) -> Self {
        let mut lines: Vec<u32> = content
            .split(|byte| *byte == b'\n')
            .map(|line| line.trim_ascii())
            .filter(|line| !line.is_empty())
            .map(|line| {
                let digest = Sha256::digest(line);
                u32::from_le_bytes([digest[0], digest[1], digest[2], digest[3]])
            })
            .collect();
        lines.sort_unstable();
        Self {
            hash: content_hash(content),
            lines: Some(lines),
        }
    }

    fn encoded_lines(&self) -> Option<Vec<u8>> {
        let lines = self.lines.as_ref()?;
        Some(lines.iter().flat_map(|line| line.to_le_bytes()).collect())
    }

    fn decode(hash: String, lines: Option<Vec<u8>>) -> Self {
        Self {
            hash,
            lines: lines.map(|lines| {
                lines
                    .chunks_exact(4)
                    .map(|line| u32::from_le_bytes([line[0], line[1], line[2], line[3]]))
                    .collect()
            }),
        }
    }

    /// Whether less than half of the two versions is the same lines.
    pub(crate) fn changed_a_lot(&self, current: &Self) -> bool {
        if self.hash == current.hash {
            return false;
        }
        let (Some(before), Some(after)) = (&self.lines, &current.lines) else {
            return true;
        };
        let mut remaining = after.iter().peekable();
        let kept = before
            .iter()
            .filter(|line| {
                while remaining.next_if(|other| other < line).is_some() {}
                remaining.next_if(|other| other == line).is_some()
            })
            .count();
        kept * 4 < before.len() + after.len()
    }
}

/// One line without control characters, or characters that render as nothing or reorder the text
/// around them: a person reviewing the note must see exactly what a model will.
pub(crate) fn clean_note_text(text: &str) -> String {
    let mut clean = String::new();
    let mut length = 0;
    for character in text.trim().chars() {
        let character = if character.is_whitespace() {
            ' '
        } else {
            character
        };
        let hidden = character.is_control()
            || matches!(
                character,
                '\u{ad}'
                    | '\u{61c}'
                    | '\u{180e}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{2060}'..='\u{206f}'
                    | '\u{feff}'
                    | '\u{fff9}'..='\u{fffb}'
                    | '\u{e0000}'..='\u{e0fff}'
            );
        if hidden || (character == ' ' && clean.ends_with(' ')) {
            continue;
        }
        if length == NOTE_LENGTH_LIMIT {
            break;
        }
        clean.push(character);
        length += 1;
    }
    clean.truncate(clean.trim_end().len());
    clean
}

type NoteRow = (
    (i64, String, String, String, String),
    (
        Option<String>,
        Option<u64>,
        Option<u32>,
        i64,
        String,
        Option<Vec<u8>>,
    ),
);

const SELECT_NOTES: &str = "SELECT id, symbol_path, abs_path, kind, body, session_id, turn_id,
            turn_no, created_at, file_hash_at_creation, file_lines
     FROM overlay_notes WHERE forgotten_at IS NULL AND project_root = ?";

fn overlay_note(
    row: NoteRow,
    changed_a_lot: impl FnOnce(&Path, &NotedFile) -> bool,
) -> OverlayNote {
    let (
        (id, symbol_path, abs_path, kind, body),
        (session, turn, turn_no, created_at, hash, lines),
    ) = row;
    let abs_path = PathBuf::from(abs_path);
    OverlayNote {
        id: NoteId(id),
        symbol_path,
        kind: if kind == NoteKind::RejectReason.name() {
            NoteKind::RejectReason
        } else {
            NoteKind::Note
        },
        body,
        session: session.map(Into::into),
        turn: turn.map(TurnId),
        turn_no,
        created_at,
        stale: changed_a_lot(&abs_path, &NotedFile::decode(hash, lines)),
        abs_path,
    }
}

impl Ledger {
    /// Save a note against the file's current content.
    pub fn add_note(&self, note: &NewNote, now: i64) -> Result<NoteId> {
        self.ensure_checkpoints()?;
        let body = clean_note_text(&note.body);
        let symbol_path = clean_note_text(&note.symbol_path);
        if body.is_empty() || symbol_path.is_empty() {
            bail!("a note needs text and a symbol");
        }
        let content = fs::read(&note.abs_path)
            .with_context(|| format!("reading {}", note.abs_path.display()))?;
        let file = NotedFile::new(&content);
        let session = note.session.as_ref().map(crate::disk_backend::session_id);
        let id = self.connection.lock().select_row_bound::<(
            (&str, &str, &str, &str, &str),
            (
                Option<&str>,
                Option<u64>,
                Option<u64>,
                i64,
                &str,
                Option<Vec<u8>>,
            ),
        ), i64>(
            "INSERT INTO overlay_notes
                     (project_root, symbol_path, abs_path, kind, body, session_id, turn_id,
                      turn_no, created_at, file_hash_at_creation, file_lines)
                 VALUES (?, ?, ?, ?, ?, ?, ?, (SELECT turn_no FROM turns WHERE id = ?), ?, ?, ?)
                 RETURNING id",
        )?((
            (
                &path_text(&note.project_root)?,
                &symbol_path,
                &path_text(&note.abs_path)?,
                note.kind.name(),
                &body,
            ),
            (
                session.as_deref(),
                note.turn.map(|turn| turn.0),
                note.turn.map(|turn| turn.0),
                now,
                &file.hash,
                file.encoded_lines(),
            ),
        ))?
        .context("inserting a note returned no id")?;
        Ok(NoteId(id))
    }

    /// The person's view of a symbol's notes, stale ones marked. `abs_path` is the file that
    /// defines the symbol and `current_text` what it holds now. For a model, use
    /// [`Ledger::notes_for_model`].
    pub fn notes_for_symbol(
        &self,
        project_root: &Path,
        abs_path: &Path,
        symbol_path: &str,
        current_text: &str,
    ) -> Result<Vec<OverlayNote>> {
        self.ensure_checkpoints()?;
        let rows = self
            .connection
            .lock()
            .select_bound::<(&str, &str, &str), NoteRow>(&format!(
                "{SELECT_NOTES} AND symbol_path = ? AND abs_path = ? ORDER BY id"
            ))?((
            &path_text(project_root)?,
            &clean_note_text(symbol_path),
            &path_text(abs_path)?,
        ))?;
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let current = NotedFile::new(current_text.as_bytes());
        Ok(rows
            .into_iter()
            .map(|row| overlay_note(row, |_, noted| noted.changed_a_lot(&current)))
            .collect())
    }

    /// The notes about a symbol that a model may see: neither forgotten nor stale.
    pub fn notes_for_model(
        &self,
        project_root: &Path,
        abs_path: &Path,
        symbol_path: &str,
        current_text: &str,
    ) -> Result<Vec<OverlayNote>> {
        let mut notes = self.notes_for_symbol(project_root, abs_path, symbol_path, current_text)?;
        notes.retain(|note| !note.stale);
        Ok(notes)
    }

    /// Every note of a project, for the person to look through. Reads each noted file.
    pub fn notes_for_project(&self, project_root: &Path) -> Result<Vec<OverlayNote>> {
        self.ensure_checkpoints()?;
        let rows = self
            .connection
            .lock()
            .select_bound::<&str, NoteRow>(&format!("{SELECT_NOTES} ORDER BY id"))?(
            &path_text(project_root)?,
        )?;
        let mut files: HashMap<PathBuf, Option<NotedFile>> = HashMap::default();
        Ok(rows
            .into_iter()
            .map(|row| {
                overlay_note(row, |path, noted| {
                    files
                        .entry(path.to_path_buf())
                        .or_insert_with(|| {
                            fs::read(path).ok().map(|content| NotedFile::new(&content))
                        })
                        .as_ref()
                        .is_none_or(|current| noted.changed_a_lot(current))
                })
            })
            .collect())
    }

    /// Hide a note for good, and drop its text.
    pub fn forget_note(&self, id: NoteId, now: i64) -> Result<()> {
        self.ensure_checkpoints()?;
        self.connection.lock().exec_bound::<(i64, i64)>(
            "UPDATE overlay_notes SET forgotten_at = ?, body = '', file_lines = NULL
             WHERE id = ? AND forgotten_at IS NULL",
        )?((now, id.0))
    }
}
