use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings_macros::{MergeFrom, with_fallible_options};

#[with_fallible_options]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct AgentReviewSettingsContent {
    /// Days to retain review data.
    pub retention_days: Option<u32>,
    /// Maximum storage for review data in megabytes.
    pub max_storage_mb: Option<u32>,
    /// Maximum non-Git shadow storage in megabytes.
    pub non_git_shadow_limit_mb: Option<u32>,
    /// Formatting policy while agent edits await review.
    pub format_on_save_pending: Option<FormatOnSavePending>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
#[serde(rename_all = "snake_case")]
pub enum FormatOnSavePending {
    Skip,
    FormatAsHumanEdit,
}

#[with_fallible_options]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct NotificationSettingsContent {
    /// Maximum number of visible toasts.
    pub toast_limit: Option<u8>,
    /// Send system notifications when the application is inactive.
    pub system_when_inactive: Option<bool>,
}
#[with_fallible_options]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct SoundSettingsContent {
    /// Events for which sounds are played.
    pub policy: Option<SoundPolicy>,
    /// Duration in seconds before an agent run is considered long.
    pub long_run_seconds: Option<u32>,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
#[serde(rename_all = "snake_case")]
pub enum SoundPolicy {
    Off,
    AgentOnly,
    All,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
#[serde(rename_all = "snake_case")]
pub enum UiLanguage {
    #[default]
    System,
    En,
    Vi,
}

crate::settings_namespace!(
    AgentReviewSettingsContent,
    "agent_review",
    "Agent review settings."
);
crate::settings_namespace!(
    NotificationSettingsContent,
    "notifications",
    "Notification settings."
);
crate::settings_namespace!(SoundSettingsContent, "sound", "Sound settings.");
crate::settings_namespace!(UiLanguage, "ui_language", "Application language.");
