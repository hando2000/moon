-- Studio database, schema version 1.
-- Ids are allocated by Moon and never reused. *_json columns hold the serde form of the Rust type
-- named in the comment.

-- One row. The largest id ever given out, written in the transaction that uses it. max(id) would go
-- back after the newest thread is deleted for good.
CREATE TABLE highest_ids (
    only INTEGER PRIMARY KEY CHECK (only = 1),
    highest INTEGER NOT NULL
) STRICT;
INSERT INTO highest_ids (only, highest) VALUES (1, 0);

CREATE TABLE projects (
    id INTEGER PRIMARY KEY,
    root TEXT NOT NULL,
    app_dir TEXT NOT NULL DEFAULT '',
    next_thread_number INTEGER NOT NULL DEFAULT 1,
    next_requirement_number INTEGER NOT NULL DEFAULT 1,
    setup_json TEXT NOT NULL,                         -- model::ProjectSetup
    UNIQUE (root, app_dir)
) STRICT;

-- Commands approved with "Always in this project"; exact text only (FR-PERM-02).
CREATE TABLE approved_commands (
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    command TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    approved_at INTEGER NOT NULL,
    PRIMARY KEY (project_id, command)
) STRICT;

CREATE TABLE threads (
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    number INTEGER NOT NULL,
    name TEXT NOT NULL,
    state_json TEXT NOT NULL,                         -- model::ThreadState
    route_json TEXT NOT NULL,                         -- Vec<StudioKind>
    route_reason TEXT NOT NULL,
    left_out_json TEXT NOT NULL DEFAULT '[]',         -- Vec<LeftOutStudio>
    branch TEXT,
    base_commit TEXT,
    worktree TEXT,
    version INTEGER NOT NULL DEFAULT 1,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE (project_id, number)
) STRICT;

CREATE TABLE messages (
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    thread_id INTEGER REFERENCES threads(id) ON DELETE SET NULL,
    sender TEXT NOT NULL,                             -- model::MessageFrom
    text TEXT NOT NULL,
    attachments_json TEXT NOT NULL DEFAULT '[]',
    at INTEGER NOT NULL,
    state TEXT NOT NULL,                              -- model::MessageState
    created_threads_json TEXT NOT NULL DEFAULT '[]',
    card_id INTEGER
) STRICT;
CREATE INDEX messages_by_project ON messages(project_id, id);

CREATE TABLE thread_words (
    thread_id INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    version INTEGER NOT NULL,
    message_id INTEGER NOT NULL,
    text TEXT NOT NULL,
    frame TEXT,
    PRIMARY KEY (thread_id, message_id)
) STRICT;

CREATE TABLE thread_versions (
    thread_id INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    version INTEGER NOT NULL,
    merge_commit TEXT,
    merged_at INTEGER,
    after_merge_json TEXT,                            -- model::CommandResult
    PRIMARY KEY (thread_id, version)
) STRICT;

-- One row while a merge is being written; ADR-29 step 3 and the recovery rule read it.
CREATE TABLE merge_journal (
    thread_id INTEGER PRIMARY KEY REFERENCES threads(id) ON DELETE CASCADE,
    base_branch TEXT NOT NULL,
    old_base TEXT NOT NULL,
    merge_commit TEXT NOT NULL,
    checkout TEXT,                                    -- working copy that has the base branch open
    started_at INTEGER NOT NULL
) STRICT;

CREATE TABLE sessions (
    id INTEGER PRIMARY KEY,
    thread_id INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    version INTEGER NOT NULL,
    studio TEXT NOT NULL,                             -- model::StudioKind
    state TEXT NOT NULL,                              -- model::SessionState
    setup_json TEXT,                                  -- config::SessionSetup
    reads_json TEXT NOT NULL DEFAULT '[]',
    times_reopened INTEGER NOT NULL DEFAULT 0,
    summary TEXT,
    started_at INTEGER,
    ended_at INTEGER
) STRICT;
CREATE INDEX sessions_by_thread ON sessions(thread_id, version);

CREATE TABLE step_runs (
    id INTEGER PRIMARY KEY,
    session_id INTEGER NOT NULL REFERENCES sessions(id) ON DELETE CASCADE,
    step INTEGER NOT NULL,
    attempt INTEGER NOT NULL,
    state TEXT NOT NULL,                              -- model::StepState
    times_sent_back INTEGER NOT NULL DEFAULT 0,
    problems_json TEXT NOT NULL DEFAULT '[]',
    command_json TEXT,                                -- model::CommandResult
    commit_after TEXT,
    UNIQUE (session_id, step, attempt)
) STRICT;

CREATE TABLE agent_runs (
    id INTEGER PRIMARY KEY,
    step_run_id INTEGER NOT NULL REFERENCES step_runs(id) ON DELETE CASCADE,
    agent TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    task_json TEXT,
    state TEXT NOT NULL,                              -- model::AgentRunState
    outcome_json TEXT,                                -- outcome::Outcome
    native_session TEXT,
    tokens_in INTEGER,                                -- NULL means "not reported" (SNFR-12)
    tokens_out INTEGER,
    started_at INTEGER,
    ended_at INTEGER
) STRICT;
CREATE INDEX agent_runs_by_step ON agent_runs(step_run_id);

CREATE TABLE cards (
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    thread_id INTEGER REFERENCES threads(id) ON DELETE CASCADE,
    session_id INTEGER REFERENCES sessions(id) ON DELETE CASCADE,
    state TEXT NOT NULL,                              -- model::CardState
    body_json TEXT NOT NULL,                          -- model::CardBody
    answer_json TEXT,                                 -- model::CardAnswer
    opened_at INTEGER NOT NULL,
    closed_at INTEGER,
    withdrawn_because TEXT
) STRICT;
-- SBR-07: at most one open card per thread, enforced where it cannot be forgotten.
CREATE UNIQUE INDEX one_open_card ON cards(thread_id) WHERE state = 'open' AND thread_id IS NOT NULL;

CREATE TABLE artifact_versions (
    id INTEGER PRIMARY KEY,
    thread_id INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    thread_version INTEGER NOT NULL,
    file TEXT NOT NULL,                               -- model::ArtifactFile
    number INTEGER NOT NULL,
    author TEXT NOT NULL,
    content TEXT NOT NULL,
    saved_at INTEGER NOT NULL,
    UNIQUE (thread_id, file, number)
) STRICT;

CREATE TABLE requirements (
    id INTEGER PRIMARY KEY,
    project_id INTEGER NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    thread_id INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    thread_version INTEGER NOT NULL,
    number INTEGER NOT NULL,
    sentence TEXT NOT NULL,
    check_sentence TEXT NOT NULL,
    result TEXT NOT NULL,                             -- model::RequirementResult
    evidence_json TEXT NOT NULL DEFAULT '[]',
    UNIQUE (project_id, number, thread_version)
) STRICT;

CREATE TABLE recordings (
    id INTEGER PRIMARY KEY,
    thread_id INTEGER NOT NULL REFERENCES threads(id) ON DELETE CASCADE,
    thread_version INTEGER NOT NULL,
    commit_id TEXT NOT NULL,
    duration_ms INTEGER NOT NULL,
    bytes INTEGER NOT NULL,
    created_at INTEGER NOT NULL
) STRICT;

CREATE TABLE overrides (
    field TEXT PRIMARY KEY,                           -- config::Overrides key
    value_json TEXT NOT NULL
) STRICT;

CREATE TABLE setup_changes (
    id INTEGER PRIMARY KEY,
    message_id INTEGER,
    fields_json TEXT NOT NULL,                        -- [{field, old, new}], old is null when unset
    undone INTEGER NOT NULL DEFAULT 0,
    at INTEGER NOT NULL
) STRICT;
