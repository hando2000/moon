use agent_changes::{SessionKey, StoredTurnRecord};
use agent_spi::{TurnRecord, UsageSource};
use gpui::{
    App, ClipboardItem, Context, DismissEvent, EventEmitter, FocusHandle, Focusable, FontWeight,
    IntoElement, ParentElement, Render, SharedString, Styled, Task, Window, div, px, relative,
};
use theme::ActiveTheme as _;
use ui::prelude::*;
use util::ResultExt as _;

use crate::{
    chat_style::{popover_card, text_faint, ui},
    chat_view::scene::{SceneButton, SceneButtonStyle},
};

const CARD_WIDTH: f32 = 340.;

enum State {
    Loading,
    Loaded(Option<StoredTurnRecord>),
    Failed(SharedString),
}

/// What the last measured turn of a native session used.
pub(crate) struct TurnUsageCard {
    state: State,
    step_limit: u32,
    focus_handle: FocusHandle,
    _load: Task<()>,
}

impl TurnUsageCard {
    pub(crate) fn new(session: SessionKey, cx: &mut Context<Self>) -> Self {
        let records = agent_changes::agent_changes(cx)
            .map(|tracker| tracker.read(cx).turn_records(&session, cx));
        let load = cx.spawn(async move |this, cx| {
            let state = match records {
                Some(records) => match records.await {
                    Ok(records) => {
                        State::Loaded(records.into_iter().max_by_key(|record| record.turn_no))
                    }
                    Err(error) => State::Failed(error.to_string().into()),
                },
                None => State::Loaded(None),
            };
            this.update(cx, |this, cx| {
                this.state = state;
                cx.notify();
            })
            .log_err();
        });
        Self {
            state: State::Loading,
            step_limit: agent_pieces::NativeAgentSettingsContent::get(cx)
                .cloned()
                .unwrap_or_default()
                .validated_max_steps(),
            focus_handle: cx.focus_handle(),
            _load: load,
        }
    }
}

impl EventEmitter<DismissEvent> for TurnUsageCard {}

impl Focusable for TurnUsageCard {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

#[derive(Debug, PartialEq)]
struct Source {
    label: SharedString,
    added_by_moon: bool,
    tokens: u64,
}

/// Where the turn's new input came from, largest first. Tools report bytes, so these are guesses
/// at four bytes per token.
fn sources(record: &TurnRecord, piece_title: impl Fn(&str) -> SharedString) -> Vec<Source> {
    let mut sources: Vec<Source> = Vec::new();
    let mut add = |label: SharedString, added_by_moon: bool, tokens: u64| {
        if tokens == 0 {
            return;
        }
        match sources
            .iter_mut()
            .find(|source| source.label == label && source.added_by_moon == added_by_moon)
        {
            Some(source) => source.tokens = source.tokens.saturating_add(tokens),
            None => sources.push(Source {
                label,
                added_by_moon,
                tokens,
            }),
        }
    };
    for event in &record.tools {
        let label = match event.tool.as_str() {
            "read_range" | "read_symbol" | "read_editor_buffer" | "read_sandbox_file" => {
                ui_text::text!("File reads")
            }
            "search" => ui_text::text!("Search results"),
            "run_command" => ui_text::text!("Command output"),
            _ => ui_text::text!("Other tools"),
        };
        add(label, false, event.raw_bytes.div_ceil(4));
        for run in &event.pieces {
            add(piece_title(&run.piece.0), true, run.added_tokens);
        }
    }
    sources.sort_by_key(|source| std::cmp::Reverse(source.tokens));
    sources
}

pub(crate) fn compact_count(count: u64) -> String {
    match count {
        0..1_000 => count.to_string(),
        1_000..999_950 => format!("{:.1}k", count as f64 / 1_000.),
        _ => format!("{:.1}M", count as f64 / 1_000_000.),
    }
}

fn piece_title(piece: &str, cx: &App) -> SharedString {
    moon_kernel::PluginRegistry::try_global(cx)
        .and_then(|kernel| kernel.try_shared(&agent_pieces::PIECE_REGISTRY_SERVICE))
        .and_then(|registry| {
            registry
                .pieces()
                .into_iter()
                .find(|registered| &*registered.transform.id().0 == piece)
        })
        .map_or_else(
            || piece.to_string().into(),
            |registered| registered.title.into(),
        )
}

fn total(
    label: SharedString,
    value: String,
    note: SharedString,
    cx: &Context<TurnUsageCard>,
) -> gpui::Div {
    v_flex()
        .flex_1()
        .text_size(px(11.))
        .text_color(text_faint(cx))
        .child(label)
        .child(
            div()
                .text_size(px(16.))
                .line_height(px(22.))
                .font_buffer(cx)
                .text_color(cx.theme().colors().text)
                .child(value),
        )
        .child(note)
}

impl TurnUsageCard {
    fn render_record(
        &self,
        stored: &StoredTurnRecord,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let record = &stored.record;
        let usage = record.usage;
        let cached = if usage.input == 0 {
            0.
        } else {
            usage.cached_input as f64 / usage.input as f64 * 100.
        };
        let sources = sources(record, |piece| piece_title(piece, cx));
        let sum: u64 = sources.iter().map(|source| source.tokens).sum();
        let largest = sources.first().map_or(1, |source| source.tokens.max(1));
        let colors = cx.theme().colors();
        let track = cx.theme().moon().surface_sunken;
        let json = serde_json::to_string_pretty(record).log_err();
        v_flex()
            .p(px(12.))
            .gap(px(12.))
            .child(
                h_flex()
                    .justify_between()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(ui_text::text!(
                                "Turn {number} usage",
                                number = stored.turn_no
                            )),
                    )
                    .child(
                        div()
                            .font_buffer(cx)
                            .text_size(px(11.))
                            .text_color(text_faint(cx))
                            .child(ui_text::text!(
                                "{steps} of {limit} steps",
                                steps = record.steps,
                                limit = self.step_limit
                            )),
                    ),
            )
            .child(
                h_flex()
                    .items_start()
                    .gap(px(12.))
                    .child(total(
                        ui_text::text!("Input"),
                        compact_count(usage.input),
                        ui_text::text!("all steps"),
                        cx,
                    ))
                    .child(total(
                        ui_text::text!("Cached"),
                        format!("{cached:.0}%"),
                        ui_text::text!(
                            "{count} reused",
                            count = compact_count(usage.cached_input)
                        ),
                        cx,
                    ))
                    .child(total(
                        ui_text::text!("Output"),
                        compact_count(usage.output),
                        ui_text::text!("tokens"),
                        cx,
                    )),
            )
            .when(!sources.is_empty(), |this| {
                this.child(
                    v_flex()
                        .gap(px(8.))
                        .text_size(ui(12.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(text_faint(cx))
                                .child(ui_text::text!(
                                    "From tools this turn · {count}",
                                    count = compact_count(sum)
                                )),
                        )
                        .children(sources.into_iter().map(|source| {
                            v_flex()
                                .gap(px(4.))
                                .child(
                                    h_flex()
                                        .gap(px(4.))
                                        .child(source.label)
                                        .when(source.added_by_moon, |this| {
                                            this.child(
                                                div()
                                                    .text_size(px(11.))
                                                    .text_color(text_faint(cx))
                                                    .child(ui_text::text!("added by Moon")),
                                            )
                                        })
                                        .child(
                                            div()
                                                .ml_auto()
                                                .font_buffer(cx)
                                                .text_size(px(11.))
                                                .text_color(colors.text_muted)
                                                .child(compact_count(source.tokens)),
                                        ),
                                )
                                .child(
                                    div().h(px(4.)).w_full().rounded_full().bg(track).child(
                                        div()
                                            .h_full()
                                            .rounded_full()
                                            .w(relative(source.tokens as f32 / largest as f32))
                                            .bg(colors.text_muted),
                                    ),
                                )
                        })),
                )
            })
            .child(
                div()
                    .text_size(px(11.))
                    .line_height(px(16.))
                    .text_color(text_faint(cx))
                    .child(match usage.source {
                        UsageSource::Provider => ui_text::text!(
                            "Totals come from the provider. The split by source is Moon's estimate."
                        ),
                        UsageSource::Estimated => ui_text::text!(
                            "The provider didn't report every step, so these numbers are Moon's estimate."
                        ),
                    }),
            )
            .child(
                h_flex()
                    .justify_end()
                    .gap(px(8.))
                    .children(json.map(|json| {
                        SceneButton::new(
                            "turn-usage-copy",
                            ui_text::text!("Copy as JSON"),
                            SceneButtonStyle::Ghost,
                        )
                        .on_click(Some(std::rc::Rc::new(move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(json.clone()));
                        })))
                    }))
                    .child(
                        SceneButton::new(
                            "turn-usage-settings",
                            ui_text::text!("Harness settings"),
                            SceneButtonStyle::Secondary,
                        )
                        .on_click(Some(std::rc::Rc::new(|window, cx| {
                            crate::agent_panel::open_agent_chat_settings(window, cx);
                        }))),
                    ),
            )
    }
}

impl Render for TurnUsageCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let message = match &self.state {
            State::Loading => Some(ui_text::text!("Loading…")),
            State::Loaded(None) => Some(ui_text::text!("No finished turn in this session yet.")),
            State::Loaded(Some(_)) => None,
            State::Failed(error) => Some(ui_text::text!(
                "Usage isn't available: {error}",
                error = error
            )),
        };
        let card = popover_card(cx)
            .key_context("menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .w(px(CARD_WIDTH));
        match (&self.state, message) {
            (State::Loaded(Some(stored)), _) => {
                let stored = stored.clone();
                card.child(self.render_record(&stored, cx))
            }
            (_, message) => card.child(
                div()
                    .p(px(8.))
                    .text_size(px(12.))
                    .text_color(cx.theme().colors().text_muted)
                    .children(message),
            ),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_spi::{PieceOutcome, PieceRun, TokenUsage, ToolEvent, TurnOutcome};

    #[test]
    fn counts_are_short() {
        assert_eq!(compact_count(999), "999");
        assert_eq!(compact_count(41_200), "41.2k");
        assert_eq!(compact_count(999_999), "1.0M");
    }

    #[test]
    fn groups_what_tools_returned_apart_from_what_moon_added() {
        let event = |tool: &str, raw_bytes, added_tokens| ToolEvent {
            step: 1,
            tool: tool.into(),
            raw_bytes,
            duration_ms: 1,
            sandboxed: None,
            is_error: false,
            pieces: vec![PieceRun {
                piece: "enclosing_symbols".into(),
                outcome: PieceOutcome::Applied,
                duration_ms: 1,
                added_tokens,
            }],
        };
        let record = TurnRecord {
            started_at: 0,
            ended_at: 1,
            model: None,
            pieces: Vec::new(),
            steps: 2,
            outcome: TurnOutcome::Completed,
            usage: TokenUsage::default(),
            check_passed: None,
            tools: vec![
                event("search", 40, 5),
                event("search", 40, 6),
                event("read_range", 400, 0),
                event("run_command", 0, 0),
            ],
        };
        let found = sources(&record, |piece| piece.to_string().into());
        assert_eq!(
            found
                .iter()
                .map(|source| (source.label.as_ref(), source.added_by_moon, source.tokens))
                .collect::<Vec<_>>(),
            [
                ("File reads", false, 100),
                ("Search results", false, 20),
                ("enclosing_symbols", true, 11),
            ]
        );
    }
}
