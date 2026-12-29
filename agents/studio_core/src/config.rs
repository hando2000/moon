//! Configuration of the Studios, the agents and Main Agent (ADR-23, ADR-37).
//!
//! The defaults live in `agents/studio_core/assets/defaults.json` and ship with Moon. Only what
//! the person changed is saved (`Overrides`), so an update of Moon can change every field that
//! nobody edited (`FR-SETUP-04.AC2`).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::model::StudioKind;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setup {
    pub studios: Vec<StudioSetup>,
    pub agents: Vec<AgentSetup>,
    pub main_agent: MainAgentSetup,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StudioSetup {
    pub kind: StudioKind,
    pub purpose: String,
    pub when_to_use: String,
    pub rules: Vec<String>,
    pub steps: Vec<StepSetup>,
    pub when_finished: WhenFinished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WhenFinished {
    GoOn,
    ShowMeFirst,
    /// Research, locked.
    AskIfBuilt,
    /// Release, locked.
    PersonMerges,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepSetup {
    pub name: String,
    pub action: StepAction,
    #[serde(default)]
    pub check: Option<CheckSetup>,
    /// Moon runs the project's test command after the step (`FR-SES-05`). The command itself is
    /// not stored here because it belongs to the project (`FR-CFG-07`).
    #[serde(default)]
    pub run_project_tests: bool,
}

/// A step that git and a command can do does not call an agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum StepAction {
    Agents {
        agent: String,
        copies: u8,
        instruction: String,
        does: AgentWork,
    },
    /// "Run all tests", and the merging part of "Update from main" (ADR-29). `agent` is called
    /// only when git cannot do it alone.
    Moon {
        task: MoonTask,
        agent: String,
        instruction: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MoonTask {
    RunTests,
    UpdateFromBase,
}

/// Decides which of the CLI's own tools are on and which of Moon's tools are offered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentWork {
    /// Writes one handover file: its text is in `finish.document`. Writes nothing to disk.
    WriteDocument,
    SplitTasks,
    WriteCode,
    ReviewOnly,
    /// `ReviewOnly` plus `run_in_app`.
    UseApp,
    /// `UseApp` with `record: true`.
    RecordApp,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CheckSetup {
    pub sends_back_to: SendBackTo,
    /// 1 to 3 (`SBR-08`).
    pub at_most: i64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum SendBackTo {
    Step {
        name: String,
    },
    /// Back to Build's "Write the code" step.
    StudioBefore,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelTier {
    Strong,
    Medium,
    Light,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentSetup {
    pub name: String,
    pub tier: ModelTier,
    /// Tried in order; the first is the default model. The ids are exactly those of
    /// `Harness::model_catalog`, so this list has to be checked again for every release.
    pub models: Vec<crate::model::ModelChoice>,
    pub role: String,
    pub rules: Vec<String>,
    pub skills: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MainAgentSetup {
    pub models: Vec<crate::model::ModelChoice>,
    pub threads_at_once: u8,
    pub switch_model_at_limit: bool,
    pub project_rules: Vec<String>,
}

/// The key is a JSON Pointer into `Setup` with names in place of array indexes, for example
/// `/agents/Reviewer/models`. The value is the JSON of that one field. The undo of `FR-SAY-03`
/// puts the old value of the same key back.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Overrides(pub BTreeMap<String, serde_json::Value>);

/// The copy that travels with a session (`SBR-12`): only its own Studio, the agents that Studio
/// uses, and the project rules at that moment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionSetup {
    pub studio: StudioSetup,
    pub agents: Vec<ResolvedAgent>,
    pub project_rules: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResolvedAgent {
    pub setup: AgentSetup,
    pub chosen: crate::model::ModelChoice,
    /// One sentence, when this is not the default model (`FR-SETUP-01.AC3`).
    pub instead_because: Option<String>,
    /// The text of the skills when the copy was made, so that running again gives the same input.
    pub skills: Vec<SkillText>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillText {
    pub name: String,
    pub text: String,
}
