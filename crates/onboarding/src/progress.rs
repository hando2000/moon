use agent_spi::{AgentProfileId, ProviderAvailability, ProviderStatusSource};
use serde::{Deserialize, Serialize};

pub(super) const PROGRESS_KEY: &str = "onboarding.progress";

/// The five onboarding steps. There is no Profile step (D-26).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnboardingStep {
    #[default]
    Welcome,
    Theme,
    Keymap,
    Agents,
    FirstLight,
}

pub const STEPS: [OnboardingStep; 5] = [
    OnboardingStep::Welcome,
    OnboardingStep::Theme,
    OnboardingStep::Keymap,
    OnboardingStep::Agents,
    OnboardingStep::FirstLight,
];

pub fn step_label(step: OnboardingStep) -> &'static str {
    match step {
        OnboardingStep::Welcome => "Welcome",
        OnboardingStep::Theme => "Theme",
        OnboardingStep::Keymap => "Keymap",
        OnboardingStep::Agents => "Agents",
        OnboardingStep::FirstLight => "First light",
    }
}

fn progress_version() -> u32 {
    1
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct OnboardingProgress {
    #[serde(default = "progress_version")]
    pub version: u32,
    pub step: OnboardingStep,
    pub theme: Option<String>,
    pub keymap: Option<String>,
    pub imported_vscode: bool,
    pub default_agent: Option<String>,
    pub skipped_providers: Vec<String>,
    pub completed: bool,
    /// The editor whose settings the Keymap step imports, when one was picked.
    pub import_from: Option<String>,
    /// "Match macOS appearance": Daymoon by day, the chosen dark theme by night.
    pub match_system_appearance: bool,
    pub buffer_font_size: Option<u8>,
    pub install_cli: bool,
}

impl Default for OnboardingProgress {
    fn default() -> Self {
        Self {
            version: progress_version(),
            step: OnboardingStep::Welcome,
            theme: None,
            keymap: None,
            imported_vscode: false,
            default_agent: None,
            skipped_providers: Vec::new(),
            completed: false,
            import_from: None,
            match_system_appearance: false,
            buffer_font_size: None,
            install_cli: true,
        }
    }
}

/// BR-04 order. Lower priority is earlier. Unknown providers sort after these.
const PROVIDER_ORDER: &[(&str, i32, &str)] = &[
    ("claude-code", 10, "Claude Code"),
    ("codex", 20, "Codex"),
    ("antigravity", 30, "Antigravity"),
    ("opencode", 40, "OpenCode"),
    ("grok", 50, "Grok"),
    ("dsh-native", 60, "DeepSeek"),
];

pub fn provider_priority(id: &str) -> i32 {
    PROVIDER_ORDER
        .iter()
        .find(|(name, _, _)| *name == id)
        .map(|(_, priority, _)| *priority)
        .unwrap_or(1_000)
}

pub fn provider_display_name(id: &str) -> &str {
    PROVIDER_ORDER
        .iter()
        .find(|(name, _, _)| *name == id)
        .map(|(_, _, label)| *label)
        .unwrap_or(id)
}

pub fn known_provider_ids() -> impl Iterator<Item = &'static str> {
    PROVIDER_ORDER.iter().map(|(id, _, _)| *id)
}

pub fn ordered_provider_ids(extra: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut ids: Vec<String> = known_provider_ids().map(str::to_string).collect();
    for id in extra {
        if !ids.iter().any(|existing| existing == &id) {
            ids.push(id);
        }
    }
    ids.sort_by(|left, right| {
        provider_priority(left)
            .cmp(&provider_priority(right))
            .then_with(|| left.cmp(right))
    });
    ids
}

pub fn first_ready_provider(status: &dyn ProviderStatusSource) -> Option<AgentProfileId> {
    let mut ready: Vec<AgentProfileId> = status
        .all()
        .into_iter()
        .filter_map(|(id, availability)| availability.is_ready().then_some(id))
        .collect();
    ready.sort_by(|left, right| {
        provider_priority(left.as_str())
            .cmp(&provider_priority(right.as_str()))
            .then_with(|| left.as_str().cmp(right.as_str()))
    });
    ready.into_iter().next()
}

/// Safe defaults for Skip setup (D-26): Nocturne, Moon keymap, first Ready provider.
pub fn defaults_on_skip(status: Option<&dyn ProviderStatusSource>) -> OnboardingProgress {
    OnboardingProgress {
        version: progress_version(),
        step: OnboardingStep::FirstLight,
        theme: Some(theme::MOON_NOCTURNE_THEME.to_string()),
        keymap: Some("Moon".to_string()),
        imported_vscode: false,
        default_agent: status
            .and_then(first_ready_provider)
            .map(|id| id.as_str().to_string()),
        skipped_providers: Vec::new(),
        completed: false,
        import_from: None,
        match_system_appearance: false,
        buffer_font_size: None,
        install_cli: false,
    }
}

/// Unreadable progress must not trap someone who already has settings (03 §1.4).
pub fn decide_unreadable(has_user_settings: bool) -> OnboardingProgress {
    if has_user_settings {
        OnboardingProgress {
            completed: true,
            ..OnboardingProgress::default()
        }
    } else {
        OnboardingProgress::default()
    }
}

pub fn ready_summary(ready_count: usize) -> String {
    match ready_count {
        0 => "No agents ready".to_string(),
        1 => "1 agent ready".to_string(),
        count => format!("{count} agents ready"),
    }
}

/// Writes only the choices the person has made. Moon keymap is stored as Zed.
pub fn write_choices(progress: &OnboardingProgress, settings: &mut settings::SettingsContent) {
    if let Some(theme_name) = &progress.theme {
        settings.theme.theme = Some(if progress.match_system_appearance {
            let dark = if theme_name == theme::MOON_DAYMOON_THEME {
                theme::MOON_NOCTURNE_THEME
            } else {
                theme_name.as_str()
            };
            settings::ThemeSelection::Dynamic {
                mode: settings::ThemeAppearanceMode::System,
                light: settings::ThemeName(theme::MOON_DAYMOON_THEME.into()),
                dark: settings::ThemeName(dark.into()),
                follow_increase_contrast: true,
            }
        } else {
            settings::ThemeSelection::Static(settings::ThemeName(theme_name.as_str().into()))
        });
    }
    if let Some(keymap) = &progress.keymap {
        settings.base_keymap = Some(base_keymap_content(keymap));
    }
    if let Some(size) = progress.buffer_font_size {
        settings.theme.buffer_font_size = Some(settings::FontSize(f32::from(size)));
    }
}

/// Keymap names stored in progress. "Moon" is the Zed base keymap under Moon's name.
pub const BASE_KEYMAPS: [(&str, &str); 8] = [
    ("Moon", "Moon"),
    ("VSCode", "VS Code"),
    ("Cursor", "Cursor"),
    ("JetBrains", "JetBrains"),
    ("SublimeText", "Sublime Text"),
    ("Atom", "Atom"),
    ("Emacs", "Emacs"),
    ("TextMate", "TextMate"),
];

pub fn base_keymap_label(keymap: &str) -> &str {
    BASE_KEYMAPS
        .iter()
        .find(|(name, _)| *name == keymap)
        .map(|(_, label)| *label)
        .unwrap_or("Moon")
}

fn base_keymap_content(keymap: &str) -> settings::BaseKeymapContent {
    match keymap {
        "VSCode" => settings::BaseKeymapContent::VSCode,
        "Cursor" => settings::BaseKeymapContent::Cursor,
        "JetBrains" => settings::BaseKeymapContent::JetBrains,
        "SublimeText" => settings::BaseKeymapContent::SublimeText,
        "Atom" => settings::BaseKeymapContent::Atom,
        "Emacs" => settings::BaseKeymapContent::Emacs,
        "TextMate" => settings::BaseKeymapContent::TextMate,
        _ => settings::BaseKeymapContent::Zed,
    }
}

/// Step position for the footer ("Step 2 of 5") and the stepper phases.
pub fn step_index(step: OnboardingStep) -> usize {
    STEPS
        .iter()
        .position(|candidate| *candidate == step)
        .unwrap_or(0)
}

pub fn previous_step(step: OnboardingStep) -> Option<OnboardingStep> {
    step_index(step)
        .checked_sub(1)
        .and_then(|index| STEPS.get(index).copied())
}

pub(super) fn availability_for(
    status: Option<&dyn ProviderStatusSource>,
    id: &AgentProfileId,
) -> ProviderAvailability {
    let Some(status) = status else {
        return ProviderAvailability::Detecting;
    };
    let listed = status
        .all()
        .into_iter()
        .any(|(existing, _)| existing == *id);
    if listed {
        status.status(id)
    } else {
        ProviderAvailability::NotInstalled {
            install_command: None,
            guide_url: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_spi::FakeProviderStatus;
    use std::sync::Arc;

    fn ready(id: &str, fake: &FakeProviderStatus) {
        fake.set(
            AgentProfileId::new(id),
            ProviderAvailability::Ready {
                version: None,
                account_masked: None,
            },
        );
    }

    #[test]
    fn steps_are_five_and_have_no_profile() {
        assert_eq!(STEPS.len(), 5);
        let labels: Vec<_> = STEPS.into_iter().map(step_label).collect();
        assert_eq!(
            labels,
            ["Welcome", "Theme", "Keymap", "Agents", "First light"]
        );
        assert!(labels.iter().all(|label| *label != "Profile"));
    }

    #[test]
    fn skip_defaults_to_nocturne_moon_keymap_and_first_ready_provider() {
        let fake = FakeProviderStatus::default();
        ready("codex", &fake);
        ready("claude-code", &fake);
        ready("dsh-native", &fake);
        let progress = defaults_on_skip(Some(&fake));
        assert_eq!(progress.step, OnboardingStep::FirstLight);
        assert_eq!(progress.theme.as_deref(), Some(theme::MOON_NOCTURNE_THEME));
        assert_eq!(progress.keymap.as_deref(), Some("Moon"));
        assert!(!progress.completed);
        assert_eq!(progress.default_agent.as_deref(), Some("claude-code"));
    }

    #[test]
    fn unreadable_progress_with_user_settings_counts_as_completed() {
        let done = decide_unreadable(true);
        assert!(done.completed);
        let fresh = decide_unreadable(false);
        assert!(!fresh.completed);
        assert_eq!(fresh.step, OnboardingStep::Welcome);
    }

    #[test]
    fn ready_summary_matches_ac_01_1_wording() {
        assert_eq!(ready_summary(2), "2 agents ready");
        assert_eq!(ready_summary(1), "1 agent ready");
        assert_eq!(ready_summary(0), "No agents ready");
    }

    #[test]
    fn progress_round_trips_and_unknown_json_is_rejected() {
        let progress = OnboardingProgress {
            step: OnboardingStep::Keymap,
            theme: Some(theme::MOON_DAYMOON_THEME.to_string()),
            keymap: Some("Moon".to_string()),
            ..OnboardingProgress::default()
        };
        let json = serde_json::to_string(&progress).expect("serialize");
        let loaded: OnboardingProgress = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(loaded, progress);
        assert!(serde_json::from_str::<OnboardingProgress>("{").is_err());
    }

    #[test]
    fn skip_choices_write_nocturne_and_the_moon_keymap() {
        let mut settings = settings::SettingsContent::default();
        write_choices(&defaults_on_skip(None), &mut settings);
        assert_eq!(
            settings.theme.theme,
            Some(settings::ThemeSelection::Static(settings::ThemeName(
                theme::MOON_NOCTURNE_THEME.into()
            )))
        );
        assert_eq!(settings.base_keymap, Some(settings::BaseKeymapContent::Zed));
    }

    #[test]
    fn provider_ids_follow_br_04_then_extras() {
        let ids =
            ordered_provider_ids(["extra".to_string(), "codex".to_string(), "grok".to_string()]);
        assert_eq!(
            ids,
            [
                "claude-code",
                "codex",
                "antigravity",
                "opencode",
                "grok",
                "dsh-native",
                "extra",
            ]
        );
        let _kept = Arc::new(ids);
    }
}
