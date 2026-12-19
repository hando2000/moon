use agent_spi::ProviderAvailability;
use gpui::{AnyElement, App, Entity, FontWeight, Hsla, IntoElement, Window};
use ui::{PhaseLoader, PhaseLoaderVariant, Tooltip, prelude::*};

use crate::progress::ready_summary;
use crate::scene::{EventHandler, OnboardingEvent, Satellite, emit, heading};

const DEEPSEEK_ID: &str = "dsh-native";
const KEY_SAVE_FAILED: &str = "Unable to save the key. Check Keychain access and try again.";

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderCard {
    pub id: String,
    pub name: SharedString,
    pub icon: IconName,
    pub availability: ProviderAvailability,
}

#[derive(Clone, Default)]
pub struct AgentsStep {
    pub providers: Vec<ProviderCard>,
    /// The masked DeepSeek key field, when the DeepSeek card asks for a key.
    pub deepseek_input: Option<Entity<ui_input::InputField>>,
    pub deepseek_saved: bool,
    pub deepseek_save_failed: bool,
    /// The provider whose error output is expanded.
    pub output_for: Option<String>,
}

impl AgentsStep {
    pub fn ready_count(&self) -> usize {
        self.providers
            .iter()
            .filter(|provider| provider.availability.is_ready())
            .count()
    }

    pub fn checking(&self) -> bool {
        self.providers.iter().any(|provider| {
            matches!(
                provider.availability,
                ProviderAvailability::Detecting | ProviderAvailability::CheckingVersion
            )
        })
    }

    /// "4 agents ready", or "Checking agents" while nothing is ready yet.
    pub fn ready_line(&self) -> String {
        let ready = self.ready_count();
        if ready == 0 && self.checking() {
            "Checking agents".to_string()
        } else {
            ready_summary(ready)
        }
    }

    pub fn continue_label(&self) -> &'static str {
        if self.ready_count() == 0 {
            "Continue without agents"
        } else {
            "Continue"
        }
    }

    /// The rest of the summary banner after the bold ready count, such as
    /// " · 1 needs sign-in · 1 not installed". Only states that occur are named.
    pub fn summary_rest(&self) -> String {
        summary_rest(&self.providers)
    }

    pub fn satellites(&self) -> Vec<Satellite> {
        self.providers
            .iter()
            .map(|provider| Satellite {
                icon: provider.icon,
                lit: provider.availability.is_ready(),
            })
            .collect()
    }

    pub fn ready_satellites(&self) -> Vec<Satellite> {
        self.satellites()
            .into_iter()
            .filter(|item| item.lit)
            .collect()
    }

    pub fn waiting_satellites(&self) -> Vec<Satellite> {
        self.satellites()
            .into_iter()
            .filter(|item| !item.lit)
            .collect()
    }
}

pub fn provider_icon(id: &str) -> IconName {
    match id {
        "claude-code" => IconName::AgentClaude,
        "codex" => IconName::AgentCodex,
        "antigravity" => IconName::AgentAntigravity,
        "opencode" => IconName::AgentOpencode,
        "grok" => IconName::AgentGrok,
        "dsh-native" => IconName::AgentDeepSeek,
        _ => IconName::AgentBot,
    }
}

pub fn summary_rest(providers: &[ProviderCard]) -> String {
    let count = |matches: fn(&ProviderAvailability) -> bool| {
        providers
            .iter()
            .filter(|provider| matches(&provider.availability))
            .count()
    };
    let parts = [
        (
            count(|availability| matches!(availability, ProviderAvailability::NeedsAuth { .. })),
            "needs sign-in",
        ),
        (
            count(|availability| matches!(availability, ProviderAvailability::NeedsKey)),
            "needs a key",
        ),
        (
            count(|availability| matches!(availability, ProviderAvailability::Outdated { .. })),
            "outdated",
        ),
        (
            count(|availability| matches!(availability, ProviderAvailability::Error { .. })),
            "failed",
        ),
        (
            count(|availability| matches!(availability, ProviderAvailability::NotInstalled { .. })),
            "not installed",
        ),
        (
            count(|availability| {
                matches!(
                    availability,
                    ProviderAvailability::Detecting | ProviderAvailability::CheckingVersion
                )
            }),
            "checking",
        ),
    ];
    parts
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, label)| format!(" · {count} {label}"))
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PillTone {
    Success,
    Warning,
    Error,
    Muted,
    Checking,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PillGlyph {
    Check,
    Triangle,
    Loader,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pill {
    pub tone: PillTone,
    pub glyph: Option<PillGlyph>,
    pub label: &'static str,
}

pub fn pill(availability: &ProviderAvailability) -> Pill {
    let (tone, glyph, label) = match availability {
        ProviderAvailability::Ready { .. } => (PillTone::Success, Some(PillGlyph::Check), "Ready"),
        ProviderAvailability::NeedsAuth { .. } => (
            PillTone::Warning,
            Some(PillGlyph::Triangle),
            "Needs sign-in",
        ),
        ProviderAvailability::NotInstalled { .. } => (PillTone::Muted, None, "Not installed"),
        ProviderAvailability::Detecting | ProviderAvailability::CheckingVersion => {
            (PillTone::Checking, Some(PillGlyph::Loader), "Checking")
        }
        ProviderAvailability::Outdated { .. } => (PillTone::Warning, None, "Outdated"),
        ProviderAvailability::NeedsKey => (PillTone::Warning, None, "Needs a key"),
        ProviderAvailability::Error { .. } => (PillTone::Error, None, "Failed"),
        ProviderAvailability::Skipped => (PillTone::Muted, None, "Skipped"),
    };
    Pill { tone, glyph, label }
}

/// The second line of a card, or `None` when there is nothing to add to the pill.
pub fn detail_line(
    id: &str,
    availability: &ProviderAvailability,
    deepseek_saved: bool,
) -> Option<String> {
    match availability {
        ProviderAvailability::Ready { .. } if id == DEEPSEEK_ID && deepseek_saved => {
            Some("API key in Keychain".to_string())
        }
        ProviderAvailability::Ready {
            version,
            account_masked,
        } => {
            let parts: Vec<&str> = [version.as_deref(), account_masked.as_deref()]
                .into_iter()
                .flatten()
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(" · "))
            }
        }
        ProviderAvailability::NeedsAuth { .. } => Some("signed out".to_string()),
        ProviderAvailability::NotInstalled { .. } => Some("not found in PATH".to_string()),
        ProviderAvailability::Detecting | ProviderAvailability::CheckingVersion => {
            Some("Checking…".to_string())
        }
        ProviderAvailability::Outdated { current, minimum } => {
            Some(format!("{current} · needs {minimum}"))
        }
        ProviderAvailability::NeedsKey => Some("Needs an API key".to_string()),
        ProviderAvailability::Error {
            exit_code: Some(code),
            ..
        } => Some(format!("Exited with code {code}")),
        ProviderAvailability::Error {
            exit_code: None, ..
        } => Some("Couldn't start".to_string()),
        ProviderAvailability::Skipped => Some("Skipped".to_string()),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderAction {
    None,
    SignIn,
    HowToInstall,
    Retry {
        output: bool,
    },
    /// The DeepSeek key field, with its own Save or Replace button, inside the card.
    KeyField,
    /// A saved DeepSeek key that works: offer to replace it without showing the field.
    ReplaceKey,
}

/// `editing_key` is true when flow handed us a DeepSeek input, which it does exactly when the key
/// should be editable.
pub fn provider_action(
    id: &str,
    availability: &ProviderAvailability,
    editing_key: bool,
    deepseek_saved: bool,
) -> ProviderAction {
    let deepseek = id == DEEPSEEK_ID;
    if deepseek && (editing_key || matches!(availability, ProviderAvailability::NeedsKey)) {
        return ProviderAction::KeyField;
    }
    match availability {
        ProviderAvailability::Ready { .. } if deepseek && deepseek_saved => {
            ProviderAction::ReplaceKey
        }
        ProviderAvailability::NeedsAuth { .. } => ProviderAction::SignIn,
        ProviderAvailability::NotInstalled { .. } => ProviderAction::HowToInstall,
        ProviderAvailability::Error { .. } => ProviderAction::Retry { output: true },
        ProviderAvailability::Outdated { .. } => ProviderAction::Retry { output: false },
        ProviderAvailability::Ready { .. }
        | ProviderAvailability::NeedsKey
        | ProviderAvailability::Detecting
        | ProviderAvailability::CheckingVersion
        | ProviderAvailability::Skipped => ProviderAction::None,
    }
}

pub fn key_action_label(deepseek_saved: bool) -> &'static str {
    if deepseek_saved { "Replace" } else { "Save" }
}

pub fn output_toggle_label(expanded: bool) -> &'static str {
    if expanded {
        "Hide output"
    } else {
        "Show output"
    }
}

fn install_command(availability: &ProviderAvailability) -> Option<&str> {
    match availability {
        ProviderAvailability::NotInstalled {
            install_command, ..
        } => install_command.as_deref(),
        _ => None,
    }
}

fn mono(text: impl Into<SharedString>, color: Hsla) -> gpui::Div {
    div()
        .font_family(SharedString::from("Geist Mono"))
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(color)
        .child(text.into())
}

fn summary_banner(step: &AgentsStep, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    h_flex()
        .gap(px(10.))
        .px(px(14.))
        .py(px(12.))
        .rounded_lg()
        .bg(moon.surface_panel)
        .text_size(px(13.))
        .line_height(px(20.))
        .text_color(colors.text)
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(24.))
                .rounded_full()
                .bg(moon.surface_elevated)
                .text_size(px(10.))
                .text_color(colors.text)
                .child(step.ready_count().to_string()),
        )
        .child(
            h_flex()
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(step.ready_line()),
                )
                .child(
                    div()
                        .text_color(colors.text_muted)
                        .child(step.summary_rest()),
                ),
        )
}

fn status_pill(id: &str, availability: &ProviderAvailability, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    let moon = cx.theme().moon();
    let pill = pill(availability);
    let (background, foreground) = match pill.tone {
        PillTone::Success => (status.success_background, status.success),
        PillTone::Warning => (status.warning_background, status.warning),
        PillTone::Error => (status.error_background, status.error),
        PillTone::Muted => (colors.ghost_element_hover, colors.text_placeholder),
        PillTone::Checking => (moon.accent_agent_subtle, moon.accent_agent_text),
    };
    let glyph = pill.glyph.map(|glyph| match glyph {
        PillGlyph::Check => Icon::new(IconName::Check)
            .size(IconSize::XSmall)
            .color(Color::Custom(foreground))
            .into_any_element(),
        PillGlyph::Triangle => div().child("▲").into_any_element(),
        PillGlyph::Loader => {
            PhaseLoader::new(SharedString::from(format!("provider-checking-{id}")))
                .size(px(10.))
                .variant(PhaseLoaderVariant::Agent)
                .into_any_element()
        }
    });
    h_flex()
        .flex_none()
        .gap(px(5.))
        .h(px(20.))
        .px(px(8.))
        .rounded(px(10.))
        .bg(background)
        .text_color(foreground)
        .text_size(px(11.))
        .line_height(px(16.))
        .font_weight(FontWeight::MEDIUM)
        .children(glyph)
        .child(pill.label)
}

fn key_field(step: &AgentsStep, handler: &Option<EventHandler>, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let field = match &step.deepseek_input {
        Some(input) => div().flex_1().child(input.clone()).into_any_element(),
        None => div()
            .flex_1()
            .px_2()
            .rounded_md()
            .bg(moon.surface_elevated)
            .child(mono("••••", colors.text_muted))
            .into_any_element(),
    };
    v_flex()
        .gap_1()
        .pt_1()
        .child(
            h_flex().gap_2().child(field).child(
                Button::new(
                    "provider-deepseek-key",
                    key_action_label(step.deepseek_saved),
                )
                .style(ButtonStyle::PrimaryHuman)
                .on_click(emit(handler, OnboardingEvent::SaveDeepSeekKey)),
            ),
        )
        .when(step.deepseek_save_failed, |column| {
            column.child(
                div()
                    .text_size(px(12.))
                    .line_height(px(18.))
                    .text_color(cx.theme().status().error)
                    .child(KEY_SAVE_FAILED),
            )
        })
}

fn provider_card(
    provider: &ProviderCard,
    step: &AgentsStep,
    handler: &Option<EventHandler>,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let id = provider.id.as_str();
    let availability = &provider.availability;
    let action = provider_action(
        id,
        availability,
        step.deepseek_input.is_some(),
        step.deepseek_saved,
    );
    let output_expanded = step.output_for.as_deref() == Some(id);
    let output_tail = match availability {
        ProviderAvailability::Error { output_tail, .. } if output_expanded => {
            output_tail.as_slice()
        }
        _ => &[],
    };

    let mut details = v_flex()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(20.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.text)
                .child(provider.name.clone()),
        )
        .when_some(
            detail_line(id, availability, step.deepseek_saved),
            |column, detail| column.child(mono(detail, colors.text_placeholder)),
        );
    if let Some(command) = install_command(availability) {
        details = details.child(
            h_flex()
                .gap_1()
                .child(mono(command.to_string(), colors.text_muted))
                .child(
                    IconButton::new(
                        SharedString::from(format!("provider-copy-{id}")),
                        IconName::Copy,
                    )
                    .icon_size(IconSize::XSmall)
                    .icon_color(Color::Muted)
                    .tooltip(Tooltip::text("Copy command"))
                    .on_click(emit(
                        handler,
                        OnboardingEvent::CopyCommand(command.to_string()),
                    )),
                ),
        );
    }
    if !output_tail.is_empty() {
        details = details.child(
            v_flex()
                .mt_1()
                .px_2()
                .py_1()
                .rounded_md()
                .bg(moon.surface_sunken)
                .children(
                    output_tail
                        .iter()
                        .map(|line| mono(line.clone(), colors.text_muted).text_size(px(11.))),
                ),
        );
    }
    if action == ProviderAction::KeyField {
        details = details.child(key_field(step, handler, cx));
    }

    let actions = match action {
        ProviderAction::None | ProviderAction::KeyField => None,
        ProviderAction::SignIn => Some(
            Button::new(
                SharedString::from(format!("provider-signin-{id}")),
                "Sign in",
            )
            .style(ButtonStyle::Secondary)
            .on_click(emit(handler, OnboardingEvent::SignIn(id.to_string())))
            .into_any_element(),
        ),
        ProviderAction::HowToInstall => Some(
            Button::new(
                SharedString::from(format!("provider-install-{id}")),
                "How to install",
            )
            .style(ButtonStyle::Subtle)
            .on_click(emit(handler, OnboardingEvent::HowToInstall(id.to_string())))
            .into_any_element(),
        ),
        ProviderAction::Retry { output } => Some(
            h_flex()
                .gap_1()
                .when(output, |row| {
                    row.child(
                        Button::new(
                            SharedString::from(format!("provider-output-{id}")),
                            output_toggle_label(output_expanded),
                        )
                        .style(ButtonStyle::Subtle)
                        .on_click(emit(handler, OnboardingEvent::ToggleOutput(id.to_string()))),
                    )
                })
                .child(
                    Button::new(SharedString::from(format!("provider-retry-{id}")), "Retry")
                        .style(ButtonStyle::Subtle)
                        .on_click(emit(
                            handler,
                            OnboardingEvent::RetryProvider(id.to_string()),
                        )),
                )
                .into_any_element(),
        ),
        ProviderAction::ReplaceKey => Some(
            Button::new("provider-deepseek-key", key_action_label(true))
                .style(ButtonStyle::Subtle)
                .on_click(emit(handler, OnboardingEvent::SaveDeepSeekKey))
                .into_any_element(),
        ),
    };

    h_flex()
        .id(SharedString::from(format!("provider-{id}")))
        .gap_3()
        .px(px(14.))
        .py(px(12.))
        .rounded_lg()
        .bg(moon.surface_panel)
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .size(px(36.))
                .rounded_full()
                .bg(moon.surface_elevated)
                .child(
                    Icon::new(provider.icon)
                        .size(IconSize::Medium)
                        .color(Color::Custom(colors.text)),
                ),
        )
        .child(details)
        .child(status_pill(id, availability, cx))
        .children(actions)
}

pub fn render(
    step: &AgentsStep,
    handler: &Option<EventHandler>,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    v_flex()
        .gap_5()
        .child(heading(
            "Connect your agents",
            Some(
                "Moon found these on your Mac. Nothing is sent anywhere until you start a session.",
            ),
            cx,
        ))
        .child(summary_banner(step, cx))
        .child(
            v_flex().gap_2().children(
                step.providers
                    .iter()
                    .map(|provider| provider_card(provider, step, handler, cx)),
            ),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn card(id: &str, availability: ProviderAvailability) -> ProviderCard {
        ProviderCard {
            id: id.to_string(),
            name: SharedString::from(id.to_string()),
            icon: provider_icon(id),
            availability,
        }
    }

    fn ready() -> ProviderAvailability {
        ProviderAvailability::Ready {
            version: Some("claude 2.1".to_string()),
            account_masked: None,
        }
    }

    fn not_installed() -> ProviderAvailability {
        ProviderAvailability::NotInstalled {
            install_command: Some("npm i -g opencode-ai".to_string()),
            guide_url: None,
        }
    }

    fn error(exit_code: Option<i32>) -> ProviderAvailability {
        ProviderAvailability::Error {
            exit_code,
            output_tail: vec!["boom".to_string()],
        }
    }

    #[test]
    fn banner_names_only_states_that_occur() {
        let step = AgentsStep {
            providers: vec![
                card("claude-code", ready()),
                card("codex", ready()),
                card(
                    "antigravity",
                    ProviderAvailability::NeedsAuth {
                        login_command: None,
                    },
                ),
                card("opencode", not_installed()),
                card("dsh-native", ready()),
                card("grok", ready()),
            ],
            ..AgentsStep::default()
        };
        assert_eq!(step.ready_line(), "4 agents ready");
        assert_eq!(step.summary_rest(), " · 1 needs sign-in · 1 not installed");
    }

    #[test]
    fn banner_counts_checking_keys_outdated_and_failures() {
        let step = AgentsStep {
            providers: vec![
                card("claude-code", ProviderAvailability::Detecting),
                card("codex", ProviderAvailability::CheckingVersion),
                card("dsh-native", ProviderAvailability::NeedsKey),
                card(
                    "grok",
                    ProviderAvailability::Outdated {
                        current: "0.8".to_string(),
                        minimum: "0.9".to_string(),
                    },
                ),
                card("opencode", error(Some(2))),
            ],
            ..AgentsStep::default()
        };
        assert_eq!(step.ready_line(), "Checking agents");
        assert_eq!(
            step.summary_rest(),
            " · 1 needs a key · 1 outdated · 1 failed · 2 checking"
        );
        assert_eq!(AgentsStep::default().summary_rest(), "");
    }

    #[test]
    fn pill_for_each_availability() {
        let cases = [
            (ready(), PillTone::Success, Some(PillGlyph::Check), "Ready"),
            (
                ProviderAvailability::NeedsAuth {
                    login_command: None,
                },
                PillTone::Warning,
                Some(PillGlyph::Triangle),
                "Needs sign-in",
            ),
            (not_installed(), PillTone::Muted, None, "Not installed"),
            (
                ProviderAvailability::Detecting,
                PillTone::Checking,
                Some(PillGlyph::Loader),
                "Checking",
            ),
            (
                ProviderAvailability::CheckingVersion,
                PillTone::Checking,
                Some(PillGlyph::Loader),
                "Checking",
            ),
            (
                ProviderAvailability::Outdated {
                    current: "1".to_string(),
                    minimum: "2".to_string(),
                },
                PillTone::Warning,
                None,
                "Outdated",
            ),
            (
                ProviderAvailability::NeedsKey,
                PillTone::Warning,
                None,
                "Needs a key",
            ),
            (error(None), PillTone::Error, None, "Failed"),
            (
                ProviderAvailability::Skipped,
                PillTone::Muted,
                None,
                "Skipped",
            ),
        ];
        for (availability, tone, glyph, label) in cases {
            assert_eq!(
                pill(&availability),
                Pill { tone, glyph, label },
                "{availability:?}"
            );
        }
    }

    #[test]
    fn action_for_each_availability() {
        let needs_auth = ProviderAvailability::NeedsAuth {
            login_command: Some("agy login".to_string()),
        };
        assert_eq!(
            provider_action("codex", &ready(), false, false),
            ProviderAction::None
        );
        assert_eq!(
            provider_action("antigravity", &needs_auth, false, false),
            ProviderAction::SignIn
        );
        assert_eq!(
            provider_action("opencode", &not_installed(), false, false),
            ProviderAction::HowToInstall
        );
        assert_eq!(
            provider_action("grok", &error(Some(1)), false, false),
            ProviderAction::Retry { output: true }
        );
        let outdated = ProviderAvailability::Outdated {
            current: "1".to_string(),
            minimum: "2".to_string(),
        };
        assert_eq!(
            provider_action("grok", &outdated, false, false),
            ProviderAction::Retry { output: false }
        );
        assert_eq!(
            provider_action("codex", &ProviderAvailability::Detecting, false, false),
            ProviderAction::None
        );
        assert_eq!(
            provider_action("codex", &ProviderAvailability::Skipped, false, false),
            ProviderAction::None
        );
    }

    #[test]
    fn deepseek_key_field_follows_the_input_and_the_saved_key() {
        let needs_key = ProviderAvailability::NeedsKey;
        assert_eq!(
            provider_action(DEEPSEEK_ID, &needs_key, true, false),
            ProviderAction::KeyField
        );
        assert_eq!(
            provider_action(DEEPSEEK_ID, &needs_key, false, true),
            ProviderAction::KeyField
        );
        assert_eq!(
            provider_action(DEEPSEEK_ID, &ProviderAvailability::Detecting, true, false),
            ProviderAction::KeyField
        );
        assert_eq!(
            provider_action(DEEPSEEK_ID, &ready(), false, true),
            ProviderAction::ReplaceKey
        );
        assert_eq!(
            provider_action(DEEPSEEK_ID, &ready(), false, false),
            ProviderAction::None
        );
        assert_eq!(key_action_label(true), "Replace");
        assert_eq!(key_action_label(false), "Save");
        assert_eq!(output_toggle_label(true), "Hide output");
        assert_eq!(output_toggle_label(false), "Show output");
    }

    #[test]
    fn detail_line_for_each_availability() {
        let detail =
            |id: &str, availability: ProviderAvailability| detail_line(id, &availability, false);
        assert_eq!(
            detail("claude-code", ready()).as_deref(),
            Some("claude 2.1")
        );
        assert_eq!(
            detail(
                "claude-code",
                ProviderAvailability::Ready {
                    version: Some("claude 2.1".to_string()),
                    account_masked: Some("d•••@moon.dev".to_string()),
                }
            )
            .as_deref(),
            Some("claude 2.1 · d•••@moon.dev")
        );
        assert_eq!(
            detail(
                "codex",
                ProviderAvailability::Ready {
                    version: None,
                    account_masked: None,
                }
            ),
            None
        );
        assert_eq!(
            detail_line(DEEPSEEK_ID, &ready(), true).as_deref(),
            Some("API key in Keychain")
        );
        assert_eq!(
            detail(
                "antigravity",
                ProviderAvailability::NeedsAuth {
                    login_command: None
                }
            )
            .as_deref(),
            Some("signed out")
        );
        assert_eq!(
            detail("opencode", not_installed()).as_deref(),
            Some("not found in PATH")
        );
        assert_eq!(
            detail("codex", ProviderAvailability::Detecting).as_deref(),
            Some("Checking…")
        );
        assert_eq!(
            detail("codex", ProviderAvailability::CheckingVersion).as_deref(),
            Some("Checking…")
        );
        assert_eq!(
            detail(
                "grok",
                ProviderAvailability::Outdated {
                    current: "0.8".to_string(),
                    minimum: "0.9".to_string(),
                }
            )
            .as_deref(),
            Some("0.8 · needs 0.9")
        );
        assert_eq!(
            detail(DEEPSEEK_ID, ProviderAvailability::NeedsKey).as_deref(),
            Some("Needs an API key")
        );
        assert_eq!(
            detail("grok", error(Some(127))).as_deref(),
            Some("Exited with code 127")
        );
        assert_eq!(
            detail("grok", error(None)).as_deref(),
            Some("Couldn't start")
        );
        assert_eq!(
            detail("grok", ProviderAvailability::Skipped).as_deref(),
            Some("Skipped")
        );
    }
}
