//! The groups on the Agents page about what Moon adds around its own agent's model.

use std::rc::Rc;

use agent_changes::PieceStats;
use agent_pieces::{
    ENCLOSING_SYMBOLS, FAILURE_PACKET, NATIVE_AGENT_PROFILE_ID, NativeAgentSettingsContent,
    PieceChoices, READ_SYMBOL, REJECT_NOTES, piece_choice,
};
use agent_spi::{PieceId, PieceStage, RegisteredPiece, SandboxCapabilities};
use gpui::{AnyElement, App, Div, FontWeight, SharedString, Task};
use ui::{Chip, Switch, prelude::*};
use util::ResultExt as _;

use crate::{
    EnumVariantDropdown, RuntimeInfo, SettingsPageItem, SettingsUiFile, SettingsWindow,
    update_settings_file,
};

const HARNESS: &str = "Harness";
const SANDBOX: &str = "Sandbox and protected paths";
const CHECKS: &str = "Checks";
const PIECE_ORDER: [&str; 4] = [ENCLOSING_SYMBOLS, READ_SYMBOL, FAILURE_PACKET, REJECT_NOTES];
const SELF_FIX_CHOICES: [u32; 5] = [1, 2, 3, 5, 10];

pub(crate) fn items() -> [SettingsPageItem; 6] {
    [
        SettingsPageItem::SectionHeader(HARNESS),
        SettingsPageItem::RuntimeInfo(RuntimeInfo::AgentHarness),
        SettingsPageItem::SectionHeader(SANDBOX),
        SettingsPageItem::RuntimeInfo(RuntimeInfo::AgentSandbox),
        SettingsPageItem::SectionHeader(CHECKS),
        SettingsPageItem::RuntimeInfo(RuntimeInfo::AgentChecks),
    ]
}

pub(crate) fn section_description(header: &str) -> Option<SharedString> {
    match header {
        HARNESS => Some(ui_text::text!(
            "What Moon adds around the model of its own agent, DeepSeek. Numbers come from your own sessions and stay on this computer."
        )),
        SANDBOX => Some(ui_text::text!(
            "What agents may do without asking. Rewind is a safety net, not a permission."
        )),
        CHECKS => Some(ui_text::text!(
            "Cargo checks, tests and lints that the agent runs. Failure context can go back to the agent."
        )),
        _ => None,
    }
}

/// What the ledger knows about the pieces of the selected model.
#[derive(Default)]
enum Measurements {
    #[default]
    Loading,
    Unavailable,
    Loaded(Vec<PieceStats>),
}

pub(crate) struct HarnessState {
    /// Whether the page was already on screen the last time it rendered.
    shown: bool,
    /// The model picked in Profile, or `None` for the one new chats use.
    model: Option<String>,
    provider_models: Vec<String>,
    provider_models_task: Option<Task<()>>,
    measurements: Measurements,
    measurements_task: Option<Task<()>>,
    /// The choices in the settings files of the open projects, which can only turn pieces off.
    project_choices: Vec<PieceChoices>,
    project_choices_task: Option<Task<()>>,
    check_sandbox: fn() -> SandboxCapabilities,
    sandbox: Option<SandboxCapabilities>,
    sandbox_task: Option<Task<()>>,
}

impl Default for HarnessState {
    fn default() -> Self {
        Self {
            shown: false,
            model: None,
            provider_models: Vec::new(),
            provider_models_task: None,
            measurements: Measurements::default(),
            measurements_task: None,
            project_choices: Vec::new(),
            project_choices_task: None,
            // The real check starts processes, so tests choose its answer.
            check_sandbox: if cfg!(test) {
                || SandboxCapabilities::Unavailable
            } else {
                agent_sandbox::capabilities
            },
            sandbox: None,
            sandbox_task: None,
        }
    }
}

fn default_model(content: &NativeAgentSettingsContent) -> String {
    content.model_or_default(|name| std::env::var(name).ok())
}

/// The default model first, then every other model the person could have chosen something for.
fn profile_models(
    default: String,
    selected: Option<&String>,
    choices: Option<&PieceChoices>,
    provider: &[String],
) -> Vec<String> {
    let mut others = choices
        .into_iter()
        .flat_map(PieceChoices::keys)
        .chain(provider)
        .chain(selected)
        .filter(|model| *model != "*" && **model != default)
        .cloned()
        .collect::<Vec<_>>();
    others.sort();
    others.dedup();
    others.insert(0, default);
    others
}

fn piece_is_on(choices: Option<&PieceChoices>, model: &str, piece: &RegisteredPiece) -> bool {
    choices
        .and_then(|choices| piece_choice(choices, model, &piece.transform.id()))
        .unwrap_or(piece.stage == PieceStage::Default)
}

fn piece_copy(piece: &RegisteredPiece) -> (SharedString, SharedString) {
    match &*piece.transform.id().0 {
        ENCLOSING_SYMBOLS => (
            ui_text::text!("Enclosing symbols in search results"),
            ui_text::text!("Names the function each match sits in."),
        ),
        READ_SYMBOL => (
            ui_text::text!("Read by symbol"),
            ui_text::text!("Lets the agent read one function instead of a line range."),
        ),
        FAILURE_PACKET => (
            ui_text::text!("Failure context"),
            ui_text::text!("Sends the failing functions along with compiler errors."),
        ),
        REJECT_NOTES => (
            ui_text::text!("Your reject notes"),
            ui_text::text!(
                "Shows the agent why you rejected earlier changes to a function it reads. Needs Read by symbol."
            ),
        ),
        _ => (piece.title.into(), piece.description.into()),
    }
}

/// What was measured, and how many turns that comes from. Only what a piece cost is known: saying
/// what it saved takes the same work done without it.
fn measured_line(measurements: &Measurements, piece: &PieceId) -> (SharedString, SharedString) {
    let stats = match measurements {
        Measurements::Loading => return (ui_text::text!("Loading…"), SharedString::default()),
        Measurements::Unavailable => {
            return (
                ui_text::text!("Measurements aren't available"),
                SharedString::default(),
            );
        }
        Measurements::Loaded(stats) => stats.iter().find(|stats| &stats.piece == piece),
    };
    let Some(stats) = stats.filter(|stats| stats.turns > 0) else {
        return (ui_text::text!("Not measured yet"), SharedString::default());
    };
    let turns = if stats.turns == 1 {
        ui_text::text!("· 1 turn")
    } else {
        ui_text::text!("· {turns} turns", turns = stats.turns)
    };
    if stats.applied == 0 && stats.timed_out > 0 {
        return (
            ui_text::text!(
                "Too slow for {timed_out} of {runs} results, so nothing was added",
                timed_out = stats.timed_out,
                runs = stats.runs
            ),
            turns,
        );
    }
    if stats.applied == 0 {
        return (ui_text::text!("Nothing added yet"), turns);
    }
    (
        ui_text::text!(
            "+{tokens} tokens per turn, added to {applied} of {runs} results",
            tokens = stats.added_tokens.div_ceil(stats.turns),
            applied = stats.applied,
            runs = stats.runs
        ),
        turns,
    )
}

fn sandbox_description(
    capabilities: Option<SandboxCapabilities>,
    enabled: bool,
) -> (SharedString, Color) {
    match capabilities {
        None => (
            ui_text::text!("Checking what this computer can sandbox…"),
            Color::Placeholder,
        ),
        Some(SandboxCapabilities::Unavailable) => (
            ui_text::text!(
                "▲ The sandbox isn't available on this computer. Commands run with your full access, so Moon asks every time."
            ),
            Color::Warning,
        ),
        Some(SandboxCapabilities::Filesystem) => (
            ui_text::text!(
                "▲ This computer can't keep commands off the network, so Moon asks every time."
            ),
            Color::Warning,
        ),
        Some(SandboxCapabilities::FilesystemAndNetwork) if enabled => (
            ui_text::text!(
                "For DeepSeek's commands. No network. They build in a folder of their own and can't write to the project."
            ),
            Color::Placeholder,
        ),
        Some(SandboxCapabilities::FilesystemAndNetwork) => (
            ui_text::text!(
                "▲ Commands run with your full access. Moon asks every time, except in chats with Full access."
            ),
            Color::Warning,
        ),
    }
}

fn protected_names() -> SharedString {
    agent_sandbox::protected_paths::protected_names()
        .collect::<Vec<_>>()
        .join("  ")
        .into()
}

fn group(cx: &App) -> Div {
    v_flex()
        .w_full()
        .text_size(px(13.))
        .line_height(px(20.))
        .text_color(cx.theme().colors().text)
}

fn row(first: bool, details: Div, control: impl IntoElement, cx: &App) -> Div {
    h_flex()
        .w_full()
        .justify_between()
        .gap(px(16.))
        .px(px(16.))
        .py(px(12.))
        .when(!first, |row| {
            row.border_t_1()
                .border_color(cx.theme().colors().border_variant)
        })
        .child(details.flex_1().min_w_0().gap(px(2.)))
        .child(div().flex_none().child(control))
}

fn title(text: SharedString) -> Div {
    div().font_weight(FontWeight::MEDIUM).child(text)
}

fn description(text: SharedString, color: Color, cx: &App) -> Div {
    div()
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(color.color(cx))
        .child(text)
}

fn write_settings(
    update: impl 'static + Send + FnOnce(&mut NativeAgentSettingsContent),
    window: &mut Window,
    cx: &mut App,
) {
    update_settings_file(SettingsUiFile::User, window, cx, move |settings, _| {
        update(settings.namespace_mut::<NativeAgentSettingsContent>())
    })
    .log_err();
}

impl SettingsWindow {
    /// Reads everything again each time the page appears, because agents run in between.
    pub(crate) fn refresh_harness(&mut self, cx: &mut Context<Self>) {
        let shown = self.sub_page_stack.is_empty()
            && self.current_page().items.iter().any(|item| {
                matches!(
                    item,
                    SettingsPageItem::RuntimeInfo(RuntimeInfo::AgentHarness)
                )
            });
        if shown == std::mem::replace(&mut self.harness.shown, shown) || !shown {
            return;
        }
        self.load_sandbox(cx);
        self.load_measurements(cx);
        self.load_project_choices(cx);
        self.load_provider_models(cx);
    }

    pub(crate) fn harness_may_be_stale(&mut self) {
        self.harness.shown = false;
    }

    fn harness_changed(&mut self, cx: &mut Context<Self>) {
        self.list_state.remeasure();
        cx.notify();
    }

    fn load_sandbox(&mut self, cx: &mut Context<Self>) {
        if self.harness.sandbox.is_some() || self.harness.sandbox_task.is_some() {
            return;
        }
        let check = self.harness.check_sandbox;
        let capabilities = cx.background_spawn(async move { check() });
        self.harness.sandbox_task = Some(cx.spawn(async move |this, cx| {
            let capabilities = capabilities.await;
            this.update(cx, |this, cx| {
                this.harness.sandbox = Some(capabilities);
                this.harness_changed(cx);
            })
            .log_err();
        }));
    }

    fn load_measurements(&mut self, cx: &mut Context<Self>) {
        let Some(tracker) = agent_changes::agent_changes(cx) else {
            self.harness.measurements = Measurements::Unavailable;
            return;
        };
        let model = self.harness_model(cx);
        let stats = tracker.read(cx).piece_stats(Some(model), cx);
        self.harness.measurements_task = Some(cx.spawn(async move |this, cx| {
            let measurements = match stats.await {
                Ok(stats) => Measurements::Loaded(stats),
                Err(error) => {
                    log::error!("failed to read what the harness measured: {error:#}");
                    Measurements::Unavailable
                }
            };
            this.update(cx, |this, cx| {
                this.harness.measurements = measurements;
                this.harness_changed(cx);
            })
            .log_err();
        }));
    }

    fn load_project_choices(&mut self, cx: &mut Context<Self>) {
        let roots = self.allowlist_roots(cx);
        if roots.is_empty() {
            self.harness.project_choices.clear();
            self.harness.project_choices_task = None;
            return;
        }
        let choices = cx.background_spawn(async move {
            roots
                .iter()
                .map(|root| agent_pieces::project_choices(root))
                .collect::<Vec<_>>()
        });
        self.harness.project_choices_task = Some(cx.spawn(async move |this, cx| {
            let choices = choices.await;
            this.update(cx, |this, cx| {
                this.harness.project_choices = choices;
                this.harness_changed(cx);
            })
            .log_err();
        }));
    }

    fn load_provider_models(&mut self, cx: &mut Context<Self>) {
        if !self.harness.provider_models.is_empty() {
            return;
        }
        let Some(harness) =
            agent_spi::agent_registry(cx).instantiate_harness(&NATIVE_AGENT_PROFILE_ID)
        else {
            return;
        };
        if !harness.installed() {
            return;
        }
        let models = cx.background_spawn(async move { harness.models().await });
        self.harness.provider_models_task = Some(cx.spawn(async move |this, cx| {
            let models = match models.await {
                Ok(models) => models.into_iter().map(|model| model.id).collect(),
                Err(error) => {
                    log::warn!("failed to list the native agent's models: {error}");
                    return;
                }
            };
            this.update(cx, |this, cx| {
                this.harness.provider_models = models;
                this.harness_changed(cx);
            })
            .log_err();
        }));
    }

    fn harness_model(&self, cx: &App) -> String {
        self.harness.model.clone().unwrap_or_else(|| {
            NativeAgentSettingsContent::get(cx).map_or_else(
                || default_model(&NativeAgentSettingsContent::default()),
                default_model,
            )
        })
    }

    fn select_harness_model(&mut self, model: String, cx: &mut Context<Self>) {
        self.harness.model = Some(model);
        self.harness.measurements = Measurements::Loading;
        self.load_measurements(cx);
        self.harness_changed(cx);
    }

    pub(crate) fn render_harness(&self, cx: &mut Context<Self>) -> AnyElement {
        let content = NativeAgentSettingsContent::get(cx)
            .cloned()
            .unwrap_or_default();
        let model = self.harness_model(cx);
        let choices = content.piece_choices();
        let models: Rc<[String]> = profile_models(
            default_model(&content),
            self.harness.model.as_ref(),
            choices,
            &self.harness.provider_models,
        )
        .into();
        let selected = models
            .iter()
            .position(|candidate| *candidate == model)
            .unwrap_or(0);
        let profile_title = ui_text::text!("Profile");
        let this = cx.entity().downgrade();
        let profile = EnumVariantDropdown::new_indexed(
            // The menu keeps the list it was first given.
            ("harness-profile", models.len()),
            selected,
            models
                .iter()
                .map(|model| SharedString::from(model.clone()))
                .collect(),
            {
                let models = models.clone();
                move |index, _, cx| {
                    let Some(model) = models.get(index).cloned() else {
                        return;
                    };
                    this.update(cx, |this, cx| this.select_harness_model(model, cx))
                        .log_err();
                }
            },
        )
        .tab_index(0)
        .aria_label(profile_title.clone());
        let profile = div()
            .id(("harness-profile-menu", models.len()))
            .child(profile);

        let mut pieces = agent_pieces::registered_pieces(cx);
        pieces.sort_by_key(|piece| {
            let id = piece.transform.id();
            PIECE_ORDER
                .iter()
                .position(|known| *known == &*id.0)
                .unwrap_or(PIECE_ORDER.len())
        });
        let mut group = group(cx).child(row(
            true,
            v_flex().child(title(profile_title)).child(description(
                ui_text::text!("Pieces are set per model. Changes apply from the next message."),
                Color::Placeholder,
                cx,
            )),
            profile,
            cx,
        ));
        for piece in &pieces {
            group = group.child(self.render_piece(piece, &model, choices, cx));
        }
        group
            .child(
                h_flex()
                    .w_full()
                    .justify_end()
                    .px(px(16.))
                    .py(px(10.))
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(cx.theme().colors().text_placeholder)
                    .child(if pieces.is_empty() {
                        ui_text::text!("The harness didn't start, so there are no pieces to set.")
                    } else {
                        ui_text::text!(
                            "Small samples are noisy. Moon never switches these for you."
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_piece(
        &self,
        piece: &RegisteredPiece,
        model: &str,
        choices: Option<&PieceChoices>,
        cx: &App,
    ) -> Div {
        let id = piece.transform.id();
        let on = piece_is_on(choices, model, piece);
        let off_in_project = self
            .harness
            .project_choices
            .iter()
            .any(|choices| piece_choice(choices, model, &id) == Some(false));
        let (piece_title, piece_description) = piece_copy(piece);
        let (measured, sample) = measured_line(&self.harness.measurements, &id);
        let element_id = SharedString::from(format!("harness-piece-{}", id.0));
        let toggle = Switch::new(element_id.clone(), on.into())
            .tab_index(0_isize)
            .aria_label(piece_title.clone())
            .aria_description(piece_description.clone())
            .on_click({
                let model = model.to_string();
                move |state, window, cx| {
                    let on = *state == ToggleState::Selected;
                    let model = model.clone();
                    let id = id.clone();
                    write_settings(
                        move |content| content.set_piece(&model, &id, on),
                        window,
                        cx,
                    );
                }
            });
        let details = v_flex()
            .child(title(piece_title))
            .child(description(piece_description, Color::Placeholder, cx))
            .when(off_in_project && on, |details| {
                details.child(description(
                    ui_text::text!("▲ Turned off by this project's .moon/settings.json."),
                    Color::Warning,
                    cx,
                ))
            })
            .child(
                h_flex()
                    .gap(px(6.))
                    .font_buffer(cx)
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(cx.theme().colors().text_muted)
                    .child(measured)
                    .child(
                        div()
                            .text_color(cx.theme().colors().text_placeholder)
                            .child(sample),
                    ),
            );
        let control = h_flex()
            .gap(px(8.))
            .when(piece.stage == PieceStage::Trying && on, |control| {
                control.child(Chip::new(ui_text::text!("Trying")).label_color(Color::Muted))
            })
            .child(
                div()
                    .debug_selector(move || element_id.to_string())
                    .child(toggle),
            );
        row(false, details, control, cx)
    }

    pub(crate) fn render_sandbox(&self, cx: &mut Context<Self>) -> AnyElement {
        let enabled =
            NativeAgentSettingsContent::get(cx).is_none_or(|content| content.sandboxes_commands());
        let available = self
            .harness
            .sandbox
            .is_some_and(SandboxCapabilities::contains_commands);
        let (state, color) = sandbox_description(self.harness.sandbox, enabled);
        let sandbox_title = ui_text::text!("Run approved commands in a sandbox");
        let toggle = Switch::new("sandbox-commands", (enabled && available).into())
            .disabled(!available)
            .tab_index(0_isize)
            .aria_label(sandbox_title.clone())
            .aria_description(state.clone())
            .on_click(|state, window, cx| {
                let on = *state == ToggleState::Selected;
                write_settings(
                    move |content| content.sandbox_commands = Some(on),
                    window,
                    cx,
                );
            });
        group(cx)
            .child(row(
                true,
                v_flex()
                    .child(title(sandbox_title))
                    .child(description(state, color, cx)),
                div()
                    .debug_selector(|| "sandbox-commands".into())
                    .child(toggle),
                cx,
            ))
            .child(row(
                false,
                v_flex()
                    .child(
                        title(protected_names())
                            .font_buffer(cx)
                            .text_size(px(12.)),
                    )
                    .child(description(
                        ui_text::text!(
                            "Protected paths. Edits here always ask, and so do edits to code that runs during a build and to scripts that hooks or CI run, except in chats with Full access."
                        ),
                        Color::Placeholder,
                        cx,
                    )),
                gpui::Empty,
                cx,
            ))
            .child(row(
                false,
                v_flex()
                    .child(title(ui_text::text!("When the sandbox isn't available")))
                    .child(description(
                        ui_text::text!(
                            "Applies on machines or commands the sandbox can't cover."
                        ),
                        Color::Placeholder,
                        cx,
                    )),
                div()
                    .text_size(px(12.))
                    .text_color(cx.theme().colors().text_muted)
                    .child(ui_text::text!("Ask every time")),
                cx,
            ))
            .into_any_element()
    }

    pub(crate) fn render_checks(&self, cx: &mut Context<Self>) -> AnyElement {
        let limit = NativeAgentSettingsContent::get(cx).map_or(
            agent_pieces::DEFAULT_MAX_FAILED_CHECKS,
            NativeAgentSettingsContent::validated_max_failed_checks,
        );
        let mut choices = SELF_FIX_CHOICES.to_vec();
        if let Err(index) = choices.binary_search(&limit) {
            choices.insert(index, limit);
        }
        let selected = choices
            .iter()
            .position(|choice| *choice == limit)
            .unwrap_or(0);
        let attempts_title = ui_text::text!("Self-fix attempts");
        let labels = choices
            .iter()
            .map(|choice| SharedString::from(choice.to_string()))
            .collect();
        let attempts = EnumVariantDropdown::new_indexed(
            "self-fix-attempts",
            selected,
            labels,
            move |index, window, cx| {
                let Some(limit) = choices.get(index).copied() else {
                    return;
                };
                write_settings(
                    move |content| content.max_failed_checks = Some(limit),
                    window,
                    cx,
                );
            },
        )
        .tab_index(0)
        .aria_label(attempts_title.clone());
        group(cx)
            .child(row(
                true,
                v_flex().child(title(attempts_title)).child(description(
                    ui_text::text!(
                        "How many checks in a row may fail before Moon stops the agent, per request."
                    ),
                    Color::Placeholder,
                    cx,
                )),
                attempts,
                cx,
            ))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests;
