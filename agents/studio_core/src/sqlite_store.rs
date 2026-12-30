//! `Store` on SQLite (ADR-23).

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{Mutex, MutexGuard},
};

use anyhow::{Context as _, Result, anyhow, bail};
use serde::{Serialize, de::DeserializeOwned};
use sqlez::{bindable::Bind, connection::Connection};

use crate::{
    board::{Board, Change},
    model::*,
    store::{CONNECTION_PRAGMAS, Layout, RequirementDraft, SCHEMA, SCHEMA_VERSION, Store},
};

/// The migration at position `n` brings `user_version` from `n` to `n + 1`.
const MIGRATIONS: &[&str] = &[SCHEMA];
const _: () = assert!(MIGRATIONS.len() as i64 == SCHEMA_VERSION);

/// How many messages of each project `load` keeps, as `Board::messages` says.
const MESSAGES_ON_BOARD: usize = 200;

/// The threads a read is about: every thread that is not done when `?1` is `NULL`, else thread `?1`.
const IN_SCOPE: &str =
    "IN (SELECT id FROM threads WHERE iif(?1 IS NULL, state_json ->> 'name' <> 'done', id = ?1))";

/// How one row type is stored. Rows travel between Rust and SQLite as their serde JSON, so writing
/// and reading use the same list and cannot drift apart.
struct Table {
    name: &'static str,
    key: &'static str,
    /// `(column, field of the Rust type)`. A `*_json` column holds the field as JSON.
    columns: &'static [(&'static str, &'static str)],
}

const PROJECTS: Table = Table {
    name: "projects",
    key: "id",
    columns: &[
        ("id", "id"),
        ("root", "root"),
        ("app_dir", "app_dir"),
        ("next_thread_number", "next_thread_number"),
        ("next_requirement_number", "next_requirement_number"),
        ("setup_json", "setup"),
    ],
};
const THREADS: Table = Table {
    name: "threads",
    key: "id",
    columns: &[
        ("id", "id"),
        ("project_id", "project"),
        ("number", "number"),
        ("name", "name"),
        ("state_json", "state"),
        ("route_json", "route"),
        ("route_reason", "route_reason"),
        ("left_out_json", "left_out"),
        ("branch", "branch"),
        ("base_commit", "base_commit"),
        ("worktree", "worktree"),
        ("version", "version"),
        ("created_at", "created_at"),
        ("updated_at", "updated_at"),
    ],
};
const THREAD_WORDS: Table = Table {
    name: "thread_words",
    key: "thread_id, message_id",
    columns: &[
        ("thread_id", "thread"),
        ("version", "version"),
        ("message_id", "message"),
        ("text", "text"),
        ("frame", "frame"),
    ],
};
const SESSIONS: Table = Table {
    name: "sessions",
    key: "id",
    columns: &[
        ("id", "id"),
        ("thread_id", "thread"),
        ("version", "version"),
        ("studio", "studio"),
        ("state", "state"),
        ("setup_json", "setup"),
        ("reads_json", "reads"),
        ("times_reopened", "times_reopened"),
        ("summary", "summary"),
        ("started_at", "started_at"),
        ("ended_at", "ended_at"),
    ],
};
const STEP_RUNS: Table = Table {
    name: "step_runs",
    key: "id",
    columns: &[
        ("id", "id"),
        ("session_id", "session"),
        ("step", "step"),
        ("attempt", "attempt"),
        ("state", "state"),
        ("times_sent_back", "times_sent_back"),
        ("problems_json", "problems"),
        ("command_json", "command"),
        ("commit_after", "commit_after"),
    ],
};
const AGENT_RUNS: Table = Table {
    name: "agent_runs",
    key: "id",
    columns: &[
        ("id", "id"),
        ("step_run_id", "step_run"),
        ("agent", "agent"),
        ("provider", "provider"),
        ("model", "model"),
        ("task_json", "task"),
        ("state", "state"),
        ("outcome_json", "outcome"),
        ("native_session", "native_session"),
        ("tokens_in", "tokens_in"),
        ("tokens_out", "tokens_out"),
        ("started_at", "started_at"),
        ("ended_at", "ended_at"),
    ],
};
const CARDS: Table = Table {
    name: "cards",
    key: "id",
    columns: &[
        ("id", "id"),
        ("project_id", "project"),
        ("thread_id", "thread"),
        ("session_id", "session"),
        ("state", "state"),
        ("body_json", "body"),
        ("answer_json", "answer"),
        ("opened_at", "opened_at"),
        ("closed_at", "closed_at"),
        ("withdrawn_because", "withdrawn_because"),
    ],
};
const ARTIFACT_VERSIONS: Table = Table {
    name: "artifact_versions",
    key: "id",
    columns: &[
        ("id", "id"),
        ("thread_id", "thread"),
        ("thread_version", "thread_version"),
        ("file", "file"),
        ("number", "number"),
        ("author", "author"),
        ("content", "content"),
        ("saved_at", "saved_at"),
    ],
};
/// `project_id` is not a field of `Requirement`; `save_requirement` adds it from the thread.
const REQUIREMENTS: Table = Table {
    name: "requirements",
    key: "id",
    columns: &[
        ("id", "id"),
        ("project_id", "project"),
        ("thread_id", "thread"),
        ("thread_version", "thread_version"),
        ("number", "number"),
        ("sentence", "sentence"),
        ("check_sentence", "check"),
        ("result", "result"),
        ("evidence_json", "evidence"),
    ],
};
const MESSAGES: Table = Table {
    name: "messages",
    key: "id",
    columns: &[
        ("id", "id"),
        ("project_id", "project"),
        ("thread_id", "thread"),
        ("sender", "from"),
        ("text", "text"),
        ("attachments_json", "attachments"),
        ("at", "at"),
        ("state", "state"),
        ("created_threads_json", "created_threads"),
        ("card_id", "card"),
    ],
};
const RECORDINGS: Table = Table {
    name: "recordings",
    key: "id",
    columns: &[
        ("id", "id"),
        ("thread_id", "thread"),
        ("thread_version", "thread_version"),
        ("commit_id", "commit"),
        ("duration_ms", "duration_ms"),
        ("bytes", "bytes"),
        ("created_at", "created_at"),
    ],
};
const THREAD_VERSIONS: Table = Table {
    name: "thread_versions",
    key: "thread_id, version",
    columns: &[
        ("thread_id", "thread"),
        ("version", "version"),
        ("merge_commit", "merge_commit"),
        ("merged_at", "merged_at"),
        ("after_merge_json", "after_merge"),
    ],
};
const MERGE_JOURNAL: Table = Table {
    name: "merge_journal",
    key: "thread_id",
    columns: &[
        ("thread_id", "thread"),
        ("base_branch", "base_branch"),
        ("old_base", "old_base"),
        ("merge_commit", "merge_commit"),
        ("checkout", "checkout"),
        ("started_at", "started_at"),
    ],
};
const SETUP_CHANGES: Table = Table {
    name: "setup_changes",
    key: "id",
    columns: &[
        ("id", "id"),
        ("message_id", "message"),
        ("fields_json", "fields"),
        ("undone", "undone"),
        ("at", "at"),
    ],
};

impl Table {
    /// Inserts the row or overwrites it in place. `INSERT OR REPLACE` would delete the old row
    /// first, and with it everything that row owns.
    fn save(&self, connection: &Connection, row: &impl Serialize) -> Result<()> {
        let names: Vec<_> = self.columns.iter().map(|(column, _)| *column).collect();
        let values: Vec<_> = self
            .columns
            .iter()
            .map(|(column, field)| match column.ends_with("_json") {
                true => format!("nullif(?1 -> '{field}', 'null')"),
                false => format!("?1 ->> '{field}'"),
            })
            .collect();
        let updates: Vec<_> = names
            .iter()
            .map(|column| match column.starts_with("next_") {
                // A number that was given out stays given out, even if the caller's copy of the
                // row is older than the database (`SBR-19`).
                true => format!("{column} = max({column}, excluded.{column})"),
                false => format!("{column} = excluded.{column}"),
            })
            .collect();
        // What the person said is only ever added (`SBR-20`).
        let conflict = if self.name == THREAD_WORDS.name {
            "DO NOTHING".to_string()
        } else {
            format!("DO UPDATE SET {}", updates.join(", "))
        };
        let sql = format!(
            "INSERT INTO {} ({}) VALUES ({}) ON CONFLICT ({}) {conflict}",
            self.name,
            names.join(", "),
            values.join(", "),
            self.key,
        );
        let row = serde_json::to_string(row)?;
        connection.exec_bound::<&str>(&sql)?(&row)
            .with_context(|| format!("Could not write to {}", self.name))
    }

    fn read<T: DeserializeOwned>(
        &self,
        connection: &Connection,
        condition: &str,
        bindings: impl Bind,
    ) -> Result<Vec<T>> {
        let fields: Vec<_> = self
            .columns
            .iter()
            .map(|(column, field)| match column.ends_with("_json") {
                true => format!("'{field}', json({column})"),
                false => format!("'{field}', {column}"),
            })
            .collect();
        let sql = format!(
            "SELECT json_object({}) FROM {} {condition}",
            fields.join(", "),
            self.name,
        );
        connection.select_bound::<_, String>(&sql)?(bindings)?
            .iter()
            .map(|row| {
                serde_json::from_str(row)
                    .with_context(|| format!("A row of {} cannot be read", self.name))
            })
            .collect()
    }
}

pub struct SqliteStore {
    connection: Mutex<Connection>,
}

impl std::fmt::Debug for SqliteStore {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SqliteStore")
            .finish_non_exhaustive()
    }
}

impl SqliteStore {
    /// Fails when the database cannot be opened. Never creates another one over it and never falls
    /// back to memory.
    pub fn open(layout: &Layout) -> Result<Self> {
        let path = layout.database();
        let could_not_open = || {
            format!(
                "Moon could not open the Studio database at {}. The file was left as it is.",
                path.display()
            )
        };
        fs::create_dir_all(&layout.root).with_context(could_not_open)?;
        // A lossy conversion would open, and so create, a different file.
        let name = path.to_str().with_context(could_not_open)?;
        let connection = Connection::open_file(name).with_context(could_not_open)?;
        // Nothing may be written before this check: a newer Moon still has to read the file.
        let version =
            select_number(&connection, "PRAGMA user_version", ()).with_context(could_not_open)?;
        if version > SCHEMA_VERSION {
            bail!(
                "A newer version of Moon wrote the Studio database at {}. Update Moon to use Studio.",
                path.display()
            );
        }
        prepare(&connection, &path, version, MIGRATIONS).with_context(could_not_open)?;
        Ok(Self {
            connection: Mutex::new(connection),
        })
    }

    fn connection(&self) -> Result<MutexGuard<'_, Connection>> {
        self.connection.lock().map_err(|_| {
            anyhow!("The Studio database cannot be used after an internal error. Restart Moon.")
        })
    }
}

impl Store for SqliteStore {
    fn load(&self) -> Result<Board> {
        let connection = self.connection()?;
        let mut board = Board {
            projects: by_key(PROJECTS.read(&connection, "", ())?, |row: &Project| row.id),
            threads: by_key(THREADS.read(&connection, "", ())?, |row: &Thread| row.id),
            ..Board::default()
        };
        read_owned_rows(&connection, None, &mut board)?;
        for project in board.projects.keys() {
            let messages = latest_messages(&connection, *project, i64::MAX, MESSAGES_ON_BOARD)?;
            board
                .messages
                .extend(messages.into_iter().map(|message| (message.id, message)));
        }
        Ok(board)
    }

    fn commit(&self, changes: &[Change]) -> Result<()> {
        let connection = self.connection()?;
        transaction(&connection, || {
            let mut highest = 0;
            for change in changes {
                highest = highest.max(apply(&connection, change)?);
            }
            note_highest_id(&connection, highest)
        })
        .context("Moon could not save to the Studio database. Check that the disk is not full.")
    }

    /// Oldest first.
    fn messages_before(
        &self,
        project: ProjectId,
        before: MessageId,
        limit: usize,
    ) -> Result<Vec<Message>> {
        latest_messages(&*self.connection()?, project, before.0, limit)
    }

    fn finished_thread(&self, thread: ThreadId) -> Result<Board> {
        let connection = self.connection()?;
        let threads = THREADS.read(&connection, "WHERE id = ?1", thread.0)?;
        if threads.is_empty() {
            bail!("This thread no longer exists.");
        }
        let mut board = Board {
            threads: by_key(threads, |row: &Thread| row.id),
            messages: by_key(
                MESSAGES.read(&connection, "WHERE thread_id = ?1", thread.0)?,
                |row: &Message| row.id,
            ),
            ..Board::default()
        };
        read_owned_rows(&connection, Some(thread.0), &mut board)?;
        Ok(board)
    }

    fn artifact_versions(&self, thread: ThreadId) -> Result<Vec<ArtifactVersion>> {
        ARTIFACT_VERSIONS.read(
            &*self.connection()?,
            "WHERE thread_id = ?1 ORDER BY id",
            thread.0,
        )
    }

    /// A draft keeps its number only when this thread already has it, so an agent cannot take
    /// another thread's number or one that is not given out yet. Requirements that are no longer
    /// in the drafts stay as they are.
    fn save_prd(
        &self,
        mut version: ArtifactVersion,
        drafts: &[RequirementDraft],
    ) -> Result<(ArtifactVersion, Vec<Requirement>)> {
        let connection = self.connection()?;
        transaction(&connection, || {
            let thread = version.thread;
            let mut next_number = select_number(
                &connection,
                "SELECT next_requirement_number FROM projects
                 WHERE id = (SELECT project_id FROM threads WHERE id = ?1)",
                thread.0,
            )
            .context("The thread of this PRD no longer exists")?;
            let mut highest = select_number(&connection, "SELECT highest FROM highest_ids", ())?
                .max(version.id.0);
            let mut requirements: Vec<Requirement> = Vec::with_capacity(drafts.len());

            for (index, draft) in drafts.iter().enumerate() {
                let mut kept = None;
                if let Some(number) = draft.number
                    && !requirements.iter().any(|earlier| earlier.number == number)
                    && select_number(
                        &connection,
                        "SELECT count(*) FROM requirements WHERE thread_id = ?1 AND number = ?2",
                        (thread.0, number),
                    )? > 0
                {
                    kept = Some(number);
                }
                let number = kept.unwrap_or_else(|| {
                    next_number += 1;
                    next_number - 1
                });
                let existing: Option<i64> =
                    connection.select_row_bound(
                        "SELECT id FROM requirements
                     WHERE thread_id = ?1 AND thread_version = ?2 AND number = ?3",
                    )?((thread.0, version.thread_version, number))?;
                let id = existing.unwrap_or_else(|| {
                    highest += 1;
                    highest
                });
                let requirement = Requirement {
                    id: RequirementId(id),
                    thread,
                    thread_version: version.thread_version,
                    number,
                    sentence: draft.sentence.clone(),
                    check: draft.check.clone(),
                    result: RequirementResult::NotRun,
                    evidence: Vec::new(),
                };
                save_requirement(&connection, &requirement)?;
                let placeholder = format!("{{R:{}}}", index + 1);
                version.content = version.content.replace(&placeholder, &format!("R{number}"));
                requirements.push(requirement);
            }

            connection.exec_bound(
                "UPDATE projects SET next_requirement_number = ?1
                 WHERE id = (SELECT project_id FROM threads WHERE id = ?2)",
            )?((next_number, thread.0))?;
            ARTIFACT_VERSIONS.save(&connection, &version)?;
            note_highest_id(&connection, highest)?;
            Ok((version, requirements))
        })
        .context("Moon could not save PRD.md.")
    }

    fn highest_id(&self) -> Result<i64> {
        select_number(&*self.connection()?, "SELECT highest FROM highest_ids", ())
    }
}

/// Checks the file, then brings its schema up to the last of `migrations`.
fn prepare(
    connection: &Connection,
    path: &Path,
    version: i64,
    migrations: &[&'static str],
) -> Result<()> {
    let check: Vec<String> = connection.select("PRAGMA quick_check")?()?;
    if check != ["ok"] {
        bail!("The database is damaged: {}", check.join("; "));
    }
    let tables = select_number(connection, "SELECT count(*) FROM sqlite_schema", ())?;
    if version == 0 && tables > 0 {
        bail!("The file is not a Studio database");
    }
    execute(connection, CONNECTION_PRAGMAS)?;

    let latest = migrations.len() as i64;
    if version >= latest {
        return Ok(());
    }
    if version > 0 {
        back_up(connection, path, version)
            .context("Could not copy the database before upgrading")?;
    }
    // A migration that rebuilds a table must not cascade into the rows that point at it.
    execute(connection, "PRAGMA foreign_keys = OFF")?;
    transaction(connection, || {
        connection.migrate("studio", migrations, &mut |_, _, _| false)?;
        execute(connection, &format!("PRAGMA user_version = {latest}"))
    })?;
    execute(connection, "PRAGMA foreign_keys = ON")
}

/// Writes `studio.sqlite.v<version>`. The copy gets its name only once it is whole.
fn back_up(connection: &Connection, path: &Path, version: i64) -> Result<()> {
    let copy = path.with_extension(format!("sqlite.v{version}"));
    let partial = path.with_extension(format!("sqlite.v{version}.partial"));
    if partial.try_exists()? {
        fs::remove_file(&partial)?;
    }
    let target = partial.to_str().context("The path is not valid UTF-8")?;
    connection.exec_bound::<&str>("VACUUM INTO ?1")?(target)?;
    fs::OpenOptions::new()
        .write(true)
        .open(&partial)?
        .sync_all()?;
    fs::rename(&partial, &copy)?;
    Ok(())
}

/// Returns once `run`'s writes are on disk, or leaves none of them behind. Not a savepoint:
/// `Connection::with_savepoint` can leave the transaction open when the commit itself fails, and
/// later writes would then join it and never reach the disk.
fn transaction<T>(connection: &Connection, run: impl FnOnce() -> Result<T>) -> Result<T> {
    execute(connection, "BEGIN IMMEDIATE")?;
    let result = run().and_then(|value| {
        execute(connection, "COMMIT")?;
        Ok(value)
    });
    if result.is_err()
        && let Err(error) = execute(connection, "ROLLBACK")
    {
        // Some errors, a full disk among them, make SQLite roll back by itself.
        log::debug!("Nothing to roll back in the Studio database: {error:#}");
    }
    result
}

fn execute(connection: &Connection, sql: &str) -> Result<()> {
    connection.exec(sql)?()
}

fn select_number(connection: &Connection, sql: &str, bindings: impl Bind) -> Result<i64> {
    connection.select_row_bound(sql)?(bindings)?.context("The database returned no number")
}

fn note_highest_id(connection: &Connection, id: i64) -> Result<()> {
    connection.exec_bound("UPDATE highest_ids SET highest = max(highest, ?1)")?(id)
}

/// Writes one change and returns the id of its row, or 0 when the row has no id of its own.
fn apply(connection: &Connection, change: &Change) -> Result<i64> {
    let id = match change {
        Change::Project(row) => {
            PROJECTS.save(connection, row)?;
            row.id.0
        }
        Change::Thread(row) => {
            THREADS.save(connection, row)?;
            row.id.0
        }
        Change::ThreadWords(row) => {
            THREAD_WORDS.save(connection, row)?;
            0
        }
        Change::Session(row) => {
            SESSIONS.save(connection, row)?;
            row.id.0
        }
        Change::StepRun(row) => {
            STEP_RUNS.save(connection, row)?;
            row.id.0
        }
        Change::AgentRun(row) => {
            AGENT_RUNS.save(connection, row)?;
            row.id.0
        }
        Change::Card(row) => {
            CARDS.save(connection, row)?;
            row.id.0
        }
        Change::ArtifactVersion(row) => {
            ARTIFACT_VERSIONS.save(connection, row)?;
            row.id.0
        }
        Change::Requirement(row) => {
            save_requirement(connection, row)?;
            row.id.0
        }
        Change::Message(row) => {
            MESSAGES.save(connection, row)?;
            row.id.0
        }
        Change::Recording(row) => {
            RECORDINGS.save(connection, row)?;
            row.id.0
        }
        Change::ThreadVersion(row) => {
            THREAD_VERSIONS.save(connection, row)?;
            0
        }
        Change::MergeStarted(row) => {
            MERGE_JOURNAL.save(connection, row)?;
            0
        }
        Change::MergeFinished(thread) => {
            connection.exec_bound("DELETE FROM merge_journal WHERE thread_id = ?1")?(thread.0)?;
            0
        }
        Change::CommandApproved {
            project,
            command,
            at,
        } => {
            connection.exec_bound(
                "INSERT INTO approved_commands (project_id, command, fingerprint, approved_at)
                 VALUES (?1, ?2, ?3, ?4) ON CONFLICT (project_id, command)
                 DO UPDATE SET fingerprint = excluded.fingerprint, approved_at = excluded.approved_at",
            )?((
                project.0,
                command.command.as_str(),
                command.fingerprint.as_str(),
                *at,
            ))?;
            0
        }
        Change::Override { field, value } => {
            match value {
                Some(value) => connection.exec_bound(
                    "INSERT INTO overrides (field, value_json) VALUES (?1, ?2)
                     ON CONFLICT (field) DO UPDATE SET value_json = excluded.value_json",
                )?((field.as_str(), serde_json::to_string(value)?))?,
                None => connection.exec_bound("DELETE FROM overrides WHERE field = ?1")?(
                    field.as_str(),
                )?,
            }
            0
        }
        Change::SetupChange(row) => {
            SETUP_CHANGES.save(connection, row)?;
            row.id
        }
        Change::RemoveThread(thread) => {
            connection.exec_bound("DELETE FROM threads WHERE id = ?1")?(thread.0)?;
            0
        }
    };
    Ok(id)
}

fn save_requirement(connection: &Connection, requirement: &Requirement) -> Result<()> {
    let project = select_number(
        connection,
        "SELECT project_id FROM threads WHERE id = ?1",
        requirement.thread.0,
    )
    .context("The thread of this requirement does not exist")?;
    let mut row = serde_json::to_value(requirement)?;
    row.as_object_mut()
        .context("A requirement is not a JSON object")?
        .insert("project".to_string(), project.into());
    REQUIREMENTS.save(connection, &row)
}

fn by_key<K: Ord, V>(rows: Vec<V>, key: impl Fn(&V) -> K) -> BTreeMap<K, V> {
    rows.into_iter().map(|row| (key(&row), row)).collect()
}

/// The sessions, steps, runs, cards and requirements of the threads in `IN_SCOPE`. Without a
/// thread, also the cards that belong to none.
fn read_owned_rows(connection: &Connection, thread: Option<i64>, board: &mut Board) -> Result<()> {
    let sessions = format!("SELECT id FROM sessions WHERE thread_id {IN_SCOPE}");
    board.sessions = by_key(
        SESSIONS.read(connection, &format!("WHERE thread_id {IN_SCOPE}"), thread)?,
        |row: &Session| row.id,
    );
    board.step_runs = by_key(
        STEP_RUNS.read(
            connection,
            &format!("WHERE session_id IN ({sessions})"),
            thread,
        )?,
        |row: &StepRun| row.id,
    );
    board.agent_runs = by_key(
        AGENT_RUNS.read(
            connection,
            &format!(
                "WHERE step_run_id IN (SELECT id FROM step_runs WHERE session_id IN ({sessions}))"
            ),
            thread,
        )?,
        |row: &AgentRun| row.id,
    );
    board.cards = by_key(
        CARDS.read(
            connection,
            &format!("WHERE (thread_id IS NULL AND ?1 IS NULL) OR thread_id {IN_SCOPE}"),
            thread,
        )?,
        |row: &Card| row.id,
    );
    board.requirements = by_key(
        REQUIREMENTS.read(connection, &format!("WHERE thread_id {IN_SCOPE}"), thread)?,
        |row: &Requirement| row.id,
    );
    Ok(())
}

fn latest_messages(
    connection: &Connection,
    project: ProjectId,
    before: i64,
    limit: usize,
) -> Result<Vec<Message>> {
    let mut messages: Vec<Message> = MESSAGES.read(
        connection,
        "WHERE project_id = ?1 AND id < ?2 ORDER BY id DESC LIMIT ?3",
        (project.0, before, i64::try_from(limit).unwrap_or(i64::MAX)),
    )?;
    messages.reverse();
    Ok(messages)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEXT: &str = "ALTER TABLE projects ADD COLUMN note TEXT;";

    fn database_of_version_one(path: &Path) -> Result<Connection> {
        let connection = Connection::open_file(path.to_str().context("path")?)?;
        prepare(&connection, path, 0, MIGRATIONS)?;
        execute(
            &connection,
            "INSERT INTO projects (id, root, setup_json) VALUES (1, '/work', '{}')",
        )?;
        Ok(connection)
    }

    fn version_and_projects(connection: &Connection) -> Result<(i64, i64)> {
        Ok((
            select_number(connection, "PRAGMA user_version", ())?,
            select_number(connection, "SELECT count(*) FROM projects", ())?,
        ))
    }

    #[test]
    fn sbr_16_an_upgrade_copies_the_old_database_first() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("studio.sqlite");
        let connection = database_of_version_one(&path)?;

        prepare(&connection, &path, 1, &[SCHEMA, NEXT])?;

        assert_eq!(version_and_projects(&connection)?, (2, 1));
        let copy = directory.path().join("studio.sqlite.v1");
        let copy = Connection::open_file(copy.to_str().context("path")?)?;
        assert_eq!(version_and_projects(&copy)?, (1, 1));
        Ok(())
    }

    #[test]
    fn refuses_to_save_past_the_last_page() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let store = SqliteStore::open(&Layout::new(directory.path(), directory.path()))?;
        let save = |field: &str, length: usize| {
            store.commit(&[Change::Override {
                field: field.into(),
                value: Some("x".repeat(length).into()),
            }])
        };
        save("/kept", 1)?;
        // SQLite raises this to the size the file has now.
        execute(&*store.connection()?, "PRAGMA max_page_count = 1")?;

        let error = save("/lost", 1 << 20).unwrap_err();

        assert!(format!("{error:#}").contains("disk is full"), "{error:#}");
        let kept = "SELECT count(*) FROM overrides";
        assert_eq!(select_number(&*store.connection()?, kept, ())?, 1);
        Ok(())
    }

    #[test]
    fn refuses_to_upgrade_without_a_copy() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().join("studio.sqlite");
        let connection = database_of_version_one(&path)?;
        fs::create_dir(directory.path().join("studio.sqlite.v1"))?;

        assert!(prepare(&connection, &path, 1, &[SCHEMA, NEXT]).is_err());

        assert_eq!(version_and_projects(&connection)?, (1, 1));
        Ok(())
    }
}
