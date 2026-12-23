use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use agent_spi::PieceId;
use gpui::App;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings::{MergeFrom, SettingsStore, with_fallible_options};

const MODEL_VAR: &str = "MOON_NATIVE_DEEPSEEK_MODEL";
pub const DEFAULT_NATIVE_MODEL: &str = "deepseek-flash";
pub const DEFAULT_MAX_STEPS: u32 = 40;
const MAX_STEPS_LIMIT: u32 = 500;
pub const DEFAULT_MAX_FAILED_CHECKS: u32 = 3;
const MAX_FAILED_CHECKS_LIMIT: u32 = 20;
const MAX_PROJECT_SETTINGS_BYTES: u64 = 1024 * 1024;

/// Settings for the native agent, which runs its own loop against a model provider's API.
#[with_fallible_options]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct NativeAgentSettingsContent {
    /// The model provider the native agent uses. Its API key is read from the provider's
    /// Keychain for DeepSeek.
    ///
    /// Default: "deepseek"
    pub provider: Option<NativeAgentProvider>,
    /// The model the native agent uses.
    ///
    /// Default: the `MOON_NATIVE_DEEPSEEK_MODEL` environment variable, or "deepseek-flash"
    pub model: Option<String>,
    /// How the native agent calls tools: "react" calls them one step at a time, and
    /// "programmatic" lets the model write a script that calls several of them.
    ///
    /// Default: the `MOON_NATIVE_DEEPSEEK_LOOP` environment variable, or "react"
    pub tool_loop: Option<NativeAgentToolLoop>,
    /// How many steps the native agent takes in one turn before it stops and waits. The chat
    /// keeps its history, so the next message continues the work. Between 1 and 500.
    ///
    /// Default: 40
    pub max_steps: Option<u32>,
    /// How many cargo checks in a row may fail in one turn before Moon stops the native agent.
    /// Between 1 and 20.
    ///
    /// Default: 3
    pub max_failed_checks: Option<u32>,
    /// Run the native agent's commands in a sandbox without network access that cannot write to
    /// the project. Cargo builds into a directory that only these commands use. When off,
    /// commands run with your full access and Moon asks before each one, unless the chat has full
    /// access.
    ///
    /// Default: true
    pub sandbox_commands: Option<bool>,
    /// What Moon adds to the results of the native agent's tools.
    pub harness: Option<NativeAgentHarnessContent>,
}

settings::settings_namespace!(
    NativeAgentSettingsContent,
    "native_agent",
    "Settings for the native agent."
);

#[with_fallible_options]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct NativeAgentHarnessContent {
    /// Turns pieces on or off for each model. Use "*" for every model; a model's own entry
    /// takes precedence over it. A project's settings can only turn pieces off.
    pub pieces: Option<PieceChoices>,
}

/// Choices by model, or `*`, and then by piece.
pub type PieceChoices = BTreeMap<String, BTreeMap<String, bool>>;

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, MergeFrom,
)]
#[serde(rename_all = "snake_case")]
pub enum NativeAgentProvider {
    #[default]
    Deepseek,
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, MergeFrom,
)]
#[serde(rename_all = "snake_case")]
pub enum NativeAgentToolLoop {
    #[default]
    React,
    Programmatic,
}

impl NativeAgentSettingsContent {
    pub fn get(cx: &App) -> Option<&Self> {
        cx.try_global::<SettingsStore>()?
            .merged_settings()
            .namespace::<Self>()
    }

    /// The model a turn uses when its chat names none.
    pub fn model_or_default(
        &self,
        environment_variable: impl Fn(&str) -> Option<String>,
    ) -> String {
        self.model
            .clone()
            .filter(|model| !model.trim().is_empty())
            .or_else(|| environment_variable(MODEL_VAR))
            .unwrap_or_else(|| DEFAULT_NATIVE_MODEL.to_string())
    }

    pub fn validated_max_failed_checks(&self) -> u32 {
        self.max_failed_checks
            .unwrap_or(DEFAULT_MAX_FAILED_CHECKS)
            .clamp(1, MAX_FAILED_CHECKS_LIMIT)
    }

    pub fn sandboxes_commands(&self) -> bool {
        self.sandbox_commands.unwrap_or(true)
    }

    pub fn piece_choices(&self) -> Option<&PieceChoices> {
        self.harness.as_ref()?.pieces.as_ref()
    }

    /// Turns a piece on or off for one model, leaving every other choice as it is.
    pub fn set_piece(&mut self, model: &str, piece: &PieceId, enabled: bool) {
        self.harness
            .get_or_insert_default()
            .pieces
            .get_or_insert_default()
            .entry(model.to_string())
            .or_default()
            .insert(piece.0.to_string(), enabled);
    }

    pub fn validated_max_steps(&self) -> u32 {
        match self.max_steps {
            None => DEFAULT_MAX_STEPS,
            Some(steps) => {
                let valid = steps.clamp(1, MAX_STEPS_LIMIT);
                if valid != steps {
                    log::warn!(
                        "native_agent.max_steps is {steps}, but must be between 1 and {MAX_STEPS_LIMIT}; using {valid}"
                    );
                }
                valid
            }
        }
    }
}

/// What `choices` say about a piece for `model`, or `None` when they leave it at its default.
pub fn piece_choice(choices: &PieceChoices, model: &str, piece: &PieceId) -> Option<bool> {
    let piece = &*piece.0;
    [model, "*"]
        .iter()
        .find_map(|key| choices.get(*key)?.get(piece))
        .copied()
}

/// What settings say about a piece, or `None` to use its default. `project` is read from the
/// repository, which the person may not have written, so it can turn a piece off but never on.
pub(crate) fn resolve_choice(
    user: &PieceChoices,
    project: &[PieceChoices],
    model: &str,
    piece: &PieceId,
) -> Option<bool> {
    if project
        .iter()
        .any(|project| piece_choice(project, model, piece) == Some(false))
    {
        return Some(false);
    }
    piece_choice(user, model, piece)
}

/// Reads the piece choices in the `.moon/settings.json` of `root`. The settings store only keeps
/// the parts of a project's file that may override the person's own settings. This blocks on the
/// disk.
pub fn project_choices(root: &Path) -> PieceChoices {
    let path: PathBuf = root
        .join(paths::local_settings_folder_name())
        .join("settings.json");
    if !std::fs::metadata(&path)
        .is_ok_and(|metadata| metadata.is_file() && metadata.len() <= MAX_PROJECT_SETTINGS_BYTES)
    {
        return PieceChoices::default();
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct ProjectFile {
        native_agent: ProjectNativeAgent,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct ProjectNativeAgent {
        harness: ProjectHarness,
    }
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct ProjectHarness {
        pieces: PieceChoices,
    }
    let parsed = std::fs::read_to_string(&path)
        .map_err(anyhow::Error::from)
        .and_then(|text| settings::parse_json_with_comments::<ProjectFile>(&text));
    match parsed {
        Ok(file) => file.native_agent.harness.pieces,
        Err(error) => {
            log::warn!("ignoring the harness settings of this project: {error:#}");
            PieceChoices::default()
        }
    }
}
