//! The outcome of an agent run (`FR-SES-07`, ADR-28).
//!
//! The main way is the tool server's `finish` tool. The fallback is the last block of the final
//! answer, fenced with three backticks and the word `moon-outcome`, holding exactly the JSON of
//! `finish`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const SUMMARY_LIMIT: usize = 120;
pub const FENCE: &str = "moon-outcome";

/// Arguments of the `finish` tool, as the agent sends them. Flat, because not every CLI accepts
/// `oneOf` in a tool schema; `ValidateFinish` turns them into an `Outcome`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FinishArguments {
    pub result: FinishKind,
    pub summary: String,
    #[serde(default)]
    pub files: Vec<PathBuf>,
    /// The whole handover file, in a `WriteDocument` step. The agent does not write the file
    /// itself.
    #[serde(default)]
    pub document: Option<String>,
    /// Only in the step that writes `PRD.md`. In `document` the k-th requirement is written
    /// `{R:k}`, counting from 1; Moon puts the real number in when it saves (`FR-HAND-06.AC1`).
    #[serde(default)]
    pub requirements: Vec<crate::store::RequirementDraft>,
    #[serde(default)]
    pub tasks: Vec<crate::model::TaskAssignment>,
    #[serde(default)]
    pub checks: Vec<CheckedRequirement>,
    #[serde(default)]
    pub problems: Vec<Problem>,
    #[serde(default)]
    pub question: Option<String>,
    #[serde(default)]
    pub options: Vec<crate::model::CardOption>,
    #[serde(default)]
    pub studio: Option<crate::model::StudioKind>,
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FinishKind {
    Done,
    NotPassed,
    Question,
    NeedsStudio,
    Cannot,
}

/// A checked outcome, in the form saved in `agent_runs.outcome_json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Outcome {
    pub result: OutcomeResult,
    /// One sentence, at most 120 characters. Moon cuts the rest off and does not treat it as an
    /// error.
    pub summary: String,
    /// Relative to the worktree. Only for comparison: Moon takes the real list of files from git.
    #[serde(default)]
    pub files: Vec<PathBuf>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum OutcomeResult {
    Done {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        document: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        requirements: Vec<crate::store::RequirementDraft>,
        /// Only in the "Split into tasks" step.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        tasks: Vec<crate::model::TaskAssignment>,
        /// Only in a step that checks requirements; exactly one entry for each requirement.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        checks: Vec<CheckedRequirement>,
    },
    NotPassed {
        problems: Vec<Problem>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        checks: Vec<CheckedRequirement>,
    },
    Question {
        question: String,
        options: Vec<crate::model::CardOption>,
    },
    NeedsStudio {
        studio: crate::model::StudioKind,
        reason: String,
    },
    Cannot {
        reason: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Problem {
    /// Where the problem is: a path, a line or the name of a screen.
    pub place: String,
    pub sentence: String,
    /// The `n` of `R<n>`, when the problem belongs to a requirement.
    #[serde(default)]
    pub requirement: Option<i64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckedRequirement {
    /// `R<n>`; a thread without `PRD.md` uses `0` for the person's own words (`FR-REC-08.AC2`).
    pub requirement: i64,
    pub result: crate::model::RequirementResult,
    pub sentence: String,
    /// Files that `run_in_app` or the agent left in the evidence directory. `validate` refuses a
    /// `Passed` without any (`FR-REC-08.AC1`).
    #[serde(default)]
    pub evidence: Vec<PathBuf>,
}

/// Why an outcome was handed back to the agent. The `finish` tool returns this sentence as its
/// error, so the agent can fix it in the same turn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rejected(pub String);

/// What `validate` needs to know about the step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Expect<'a> {
    pub is_check: bool,
    pub writes: Option<crate::model::ArtifactFile>,
    pub splits_tasks: bool,
    pub checks_requirements: &'a [i64],
}

/// The rules:
/// 1. `NotPassed` is valid only with `is_check`, and `problems` is not empty.
/// 2. `Done` in a step that splits work has at least one task, and each task at least one file.
///    `Done` in a step with `writes` has a non-empty `document` of at most 200 KB; for `Prd` there
///    is also at least one requirement, and `document` mentions every `{R:k}` at least once.
/// 3. `checks` has exactly one entry for each number in `checks_requirements`, no more and no
///    fewer.
/// 4. `Done` contains no `Failed` entry.
/// 5. `Question` has 2 to 4 options and at most one `recommended`.
/// 6. A field that does not belong to the kind of outcome is ignored, not an error; for a missing
///    required field, `Rejected` names that field.
pub trait ValidateFinish {
    fn validate(self, expect: Expect<'_>) -> Result<Outcome, Rejected>;
}

/// How an agent run ended, as the engine sees it (`FR-SES-07.AC3`, `T-ST-05`).
#[derive(Clone, Debug, PartialEq)]
pub enum RunEnd {
    Outcome(Outcome),
    /// The CLI ended normally but without a valid outcome, even after one reminder.
    NoOutcome {
        last_text: String,
    },
    Crashed {
        exit_code: Option<i32>,
        stderr_tail: String,
    },
    Hung,
    RateLimited {
        until: Option<crate::model::Millis>,
    },
    Offline,
    NeedsSignIn,
    /// Stopped by Pause, Delete or Keep for later.
    Stopped,
}
