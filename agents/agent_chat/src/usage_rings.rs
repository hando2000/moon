use crate::{
    AgentProfileId,
    chat_style::{accent, hairline, popover_card, selected_row, text_faint, ui},
    orbit::limits_label,
    session::{AgentSession, AgentStore, ContextSnapshot},
    turn_usage::TurnUsage,
};
use agent_harness::usage::{PlanUsage, UsageWindow};
use gpui::{
    AnyElement, App, AppContext as _, Context, DismissEvent, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, IntoElement, ParentElement, Render, SharedString, Styled, Subscription,
    Window, div, px, relative,
};
use theme::ActiveTheme as _;
use ui::{UsageRing, prelude::*};

/// A plan limit this full is named above the composer.
const LIMIT_NOTICE: f32 = ui::USAGE_RING_WARNING_THRESHOLD;
const USAGE_CARD_WIDTH: f32 = 300.0;
const CARD_INSET: f32 = 4.0;
const MENU_ITEM_RADIUS: f32 = 7.0;

/// "46k", for the pair of counts beside a heading.
fn short_count(count: u64) -> String {
    match count {
        0..1_000 => count.to_string(),
        1_000..1_000_000 => format!("{}k", (count + 500) / 1_000),
        _ => format!("{:.1}M", count as f64 / 1_000_000.),
    }
}

fn with_separators(count: u64) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

struct ContextDetails {
    total: Option<SharedString>,
    fraction: Option<f32>,
    summary: SharedString,
}

fn context_details(context: Option<ContextSnapshot>) -> ContextDetails {
    let context = context.unwrap_or_default();
    let fraction = context.fraction().map(|fraction| fraction as f32);
    let window = context.window.filter(|window| *window > 0);
    let (total, summary) = match (context.tokens, window) {
        (Some(tokens), Some(window)) => (
            Some(format!("{} / {}", short_count(tokens), short_count(window)).into()),
            ui_text::text!(
                "{count} tokens remaining",
                count = with_separators(window.saturating_sub(tokens))
            ),
        ),
        (Some(tokens), None) => (
            Some(short_count(tokens).into()),
            ui_text::text!("This agent doesn't report its limit."),
        ),
        (None, Some(window)) => (
            Some(short_count(window).into()),
            ui_text::text!("Counted from the first reply."),
        ),
        (None, None) => (
            None,
            ui_text::text!("This agent hasn't reported its context yet."),
        ),
    };
    ContextDetails {
        total,
        fraction,
        summary,
    }
}

/// The fullest plan limit, once it is worth saying outside the popover.
pub(crate) fn limit_notice(usage: &PlanUsage) -> Option<(SharedString, Option<SharedString>)> {
    let fullest = usage
        .windows
        .iter()
        .filter(|window| window.used_fraction >= LIMIT_NOTICE)
        .max_by(|left, right| left.used_fraction.total_cmp(&right.used_fraction))?;
    Some((
        ui_text::text!(
            "{limit} limit {percent}% used.",
            limit = fullest.label,
            percent = (fullest.used_fraction.min(1.) * 100.).round() as u32
        ),
        fullest.resets_at.and_then(resets_in).map(Into::into),
    ))
}

fn tracked_upper(label: &str) -> String {
    let mut tracked = String::with_capacity(label.len() * 2);
    for (index, character) in label.to_uppercase().chars().enumerate() {
        if index > 0 {
            tracked.push('\u{200A}');
        }
        tracked.push(character);
    }
    tracked
}

pub(crate) fn menu_heading(label: &str, cx: &App) -> impl IntoElement {
    div()
        .px(px(8.))
        .pt(px(6.))
        .pb(px(4.))
        .text_size(ui(10.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().colors().text_muted)
        .child(tracked_upper(label))
}

fn menu_separator(cx: &App) -> impl IntoElement {
    div()
        .h(px(1.))
        .mx(px(-CARD_INSET))
        .my(px(2.))
        .bg(hairline(1., cx))
}

fn heading_row(title: SharedString, detail: Option<SharedString>, cx: &App) -> gpui::Div {
    h_flex()
        .justify_between()
        .gap(px(8.))
        .child(div().font_weight(FontWeight::MEDIUM).child(title))
        .children(detail.map(|detail| {
            div()
                .min_w_0()
                .truncate()
                .text_size(ui(12.))
                .text_color(cx.theme().colors().text_muted)
                .child(detail)
        }))
}

fn usage_bar(fraction: f32, cx: &App) -> gpui::Div {
    let fraction = fraction.clamp(0.0, 1.0);
    let fill = UsageRing::arc_color(UsageRing::tone_for_fraction(fraction), cx);
    div()
        .w_full()
        .h(px(4.))
        .rounded_full()
        .overflow_hidden()
        .bg(cx.theme().moon().surface_sunken)
        .when(fraction > 0.0, |this| {
            this.child(
                div()
                    .h_full()
                    .w(relative(fraction.max(0.015)))
                    .rounded_full()
                    .bg(fill),
            )
        })
}

fn usage_meter(window: &UsageWindow, cx: &App) -> gpui::Div {
    v_flex()
        .gap(px(4.))
        .text_size(ui(12.))
        .child(
            h_flex()
                .gap(px(12.))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(window.label.clone()),
                )
                .children(
                    window
                        .resets_at
                        .and_then(resets_in)
                        .map(|resets| div().text_color(text_faint(cx)).child(resets)),
                )
                .child(format!(
                    "{}%",
                    (window.used_fraction.clamp(0.0, 1.0) * 100.0).round() as u32
                )),
        )
        .child(usage_bar(window.used_fraction, cx))
}

fn meta_line(fragments: Vec<AnyElement>, cx: &App) -> gpui::Div {
    let muted = cx.theme().colors().text_muted;
    let mut line = h_flex()
        .mt(px(1.))
        .min_w_0()
        .max_w_full()
        .flex_wrap()
        .gap_x(px(8.))
        .gap_y(px(2.))
        .text_size(ui(12.))
        .line_height(ui(16.))
        .text_color(muted);
    for (index, fragment) in fragments.into_iter().enumerate() {
        if index > 0 {
            line = line.child(div().text_color(muted.opacity(0.3)).child("·"));
        }
        line = line.child(div().min_w_0().max_w_full().child(fragment));
    }
    line
}

fn resets_in(resets_at: chrono::DateTime<chrono::Utc>) -> Option<String> {
    let minutes = (resets_at - chrono::Utc::now()).num_minutes();
    if minutes <= 0 {
        return None;
    }
    Some(
        match (minutes / (60 * 24), minutes / 60 % 24, minutes % 60) {
            (0, 0, minutes) => {
                ui_text::text!("Resets in {minutes}m", minutes = minutes).to_string()
            }
            (0, hours, minutes) => ui_text::text!(
                "Resets in {hours}h {minutes}m",
                hours = hours,
                minutes = minutes
            )
            .to_string(),
            (days, hours, _) => {
                ui_text::text!("Resets in {days}d {hours}h", days = days, hours = hours).to_string()
            }
        },
    )
}

/// Everything the context ring stands for: this chat's context, then the plan limits of its agent.
pub(crate) struct UsageCard {
    session: Entity<AgentSession>,
    store: Entity<AgentStore>,
    kind: AgentProfileId,
    /// Moon measures the turns of an agent whose loop it runs.
    last_turn: Option<Entity<TurnUsage>>,
    showing_accounts: bool,
    focus_handle: FocusHandle,
    _subscriptions: [Subscription; 2],
}

impl UsageCard {
    pub(crate) fn new(
        session: Entity<AgentSession>,
        store: Entity<AgentStore>,
        cx: &mut Context<Self>,
    ) -> Self {
        let kind = session.read(cx).kind().clone();
        if agent_spi::agent_registry(cx).has_plan_usage(&kind) {
            store.update(cx, |store, cx| {
                store.refresh_plan_usage(&kind, true, cx);
                store.refresh_accounts(&kind, cx);
            });
        }
        let last_turn = session.read(cx).is_native().then(|| {
            let key = session.read(cx).change_session_key();
            cx.new(|cx| TurnUsage::new(key, cx))
        });
        Self {
            _subscriptions: [
                cx.observe(&store, |_, _, cx| cx.notify()),
                cx.observe(&session, |_, _, cx| cx.notify()),
            ],
            session,
            store,
            kind,
            last_turn,
            showing_accounts: false,
            focus_handle: cx.focus_handle(),
        }
    }

    /// Opens on the accounts, for "Switch account" above the composer.
    pub(crate) fn showing_accounts(mut self) -> Self {
        self.showing_accounts = true;
        self
    }

    fn render_context(&self, cx: &App) -> impl IntoElement + use<> {
        let details = context_details(self.session.read(cx).context());
        v_flex()
            .p(px(12.))
            .gap(px(8.))
            .child(heading_row(
                ui_text::text!("Context in this chat"),
                details.total,
                cx,
            ))
            .children(details.fraction.map(|fraction| usage_bar(fraction, cx)))
            .child(
                div()
                    .text_size(ui(12.))
                    .text_color(text_faint(cx))
                    .child(details.summary),
            )
    }

    fn render_limits(&self, cx: &Context<Self>) -> Option<AnyElement> {
        if !agent_spi::agent_registry(cx).has_plan_usage(&self.kind) {
            return None;
        }
        let state = self.store.read(cx).plan_usage(&self.kind)?;
        let message = match (&state.usage, &state.error) {
            (_, Some(error)) => Some(error.clone()),
            (None, None) if state.loading => Some(ui_text::text!("Loading…")),
            _ => None,
        };
        let usage = state.usage.as_ref();
        if message.is_none() && usage.is_none_or(|usage| usage.windows.is_empty()) {
            return None;
        }
        let agent = agent_spi::agent_registry(cx).display_name(&self.kind);
        Some(
            v_flex()
                .p(px(12.))
                .gap(px(8.))
                .child(heading_row(
                    ui_text::text!("{agent} limits", agent = agent),
                    usage
                        .and_then(|usage| usage.plan_label.clone())
                        .map(Into::into),
                    cx,
                ))
                .children(
                    usage
                        .into_iter()
                        .flat_map(|usage| &usage.windows)
                        .map(|window| usage_meter(window, cx)),
                )
                .children(message.map(|message: SharedString| {
                    div()
                        .text_size(ui(12.))
                        .text_color(cx.theme().colors().text_muted)
                        .child(message)
                }))
                .children(self.render_accounts_summary(cx))
                .into_any_element(),
        )
    }

    fn render_accounts_summary(&self, cx: &Context<Self>) -> Option<AnyElement> {
        let count = self.store.read(cx).accounts(&self.kind)?.accounts.len();
        if count == 0 || self.showing_accounts {
            return None;
        }
        let colors = cx.theme().colors();
        let hover = colors.text;
        Some(
            h_flex()
                .justify_between()
                .text_size(ui(12.))
                .child(div().text_color(text_faint(cx)).child(if count == 1 {
                    ui_text::text!("1 account")
                } else {
                    ui_text::text!("{count} accounts", count = count)
                }))
                .child(
                    div()
                        .id("agent-switch-account")
                        .cursor_pointer()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.text_muted)
                        .hover(move |style| style.text_color(hover))
                        .child(ui_text::text!("Switch account"))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.showing_accounts = true;
                            cx.notify();
                        })),
                )
                .into_any_element(),
        )
    }
}

impl EventEmitter<DismissEvent> for UsageCard {}

impl Focusable for UsageCard {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for UsageCard {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        popover_card(cx)
            .key_context("menu")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|_, _: &menu::Cancel, _, cx| cx.emit(DismissEvent)))
            .on_mouse_down_out(cx.listener(|_, _, _, cx| cx.emit(DismissEvent)))
            .w(px(USAGE_CARD_WIDTH))
            .child(self.render_context(cx))
            .children(
                self.last_turn
                    .clone()
                    .map(|last_turn| v_flex().child(menu_separator(cx)).child(last_turn)),
            )
            .children(
                self.render_limits(cx)
                    .map(|limits| v_flex().child(menu_separator(cx)).child(limits)),
            )
            .children(
                self.showing_accounts
                    .then(|| self.render_accounts(cx))
                    .flatten()
                    .unwrap_or_default(),
            )
    }
}

impl UsageCard {
    fn render_accounts(&self, cx: &Context<Self>) -> Option<Vec<AnyElement>> {
        let state = self.store.read(cx).accounts(&self.kind)?;
        if state.accounts.is_empty() && state.error.is_none() {
            return None;
        }
        let colors = cx.theme().colors();
        let switching = state.switching.clone();
        let rows = state.accounts.iter().map(|account| {
            let account_usage = state.usage.get(&account.id);
            let windows: Vec<UsageWindow> = if account.active {
                Vec::new()
            } else {
                account_usage
                    .and_then(|usage| usage.as_ref().ok())
                    .map(|usage| usage.windows.iter().take(2).cloned().collect())
                    .unwrap_or_default()
            };
            let usage_error = account_usage
                .and_then(|usage| usage.as_ref().err())
                .filter(|_| !account.active)
                .cloned();
            let mut meta: Vec<AnyElement> = account
                .plan
                .iter()
                .map(|plan| div().child(plan.clone()).into_any_element())
                .collect();
            if account.active {
                meta.push(
                    div()
                        .text_color(accent(cx))
                        .child(ui_text::text!("In use"))
                        .into_any_element(),
                );
            } else if let Some(reason) = usage_error {
                meta.push(div().child(reason).into_any_element());
            }
            if switching.as_deref() == Some(account.id.as_str()) {
                meta.push(div().child(ui_text::text!("Switching…")).into_any_element());
            }
            let account_id = account.id.clone();
            let active = account.active;
            let text = colors.text;
            let hover = selected_row(cx);
            h_flex()
                .id(SharedString::from(format!("agent-account-{}", account.id)))
                .gap(px(10.))
                .px(px(8.))
                .py(px(6.))
                .rounded(px(MENU_ITEM_RADIUS))
                .text_size(ui(13.))
                .map(|this| {
                    if active {
                        this.bg(hover).text_color(text)
                    } else {
                        this.cursor_pointer()
                            .text_color(text.opacity(0.9))
                            .hover(move |style| style.bg(hover).text_color(text))
                    }
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .child(account.label.clone()),
                        )
                        .when(!meta.is_empty(), |this| this.child(meta_line(meta, cx))),
                )
                .children(limits_label(&windows).map(|limits| {
                    div()
                        .flex_none()
                        .text_size(ui(11.))
                        .text_color(colors.text_muted)
                        .child(limits)
                }))
                .when(!active, |this| {
                    this.on_click(cx.listener(move |this, _, _, cx| {
                        let account_id = account_id.clone();
                        this.store.update(cx, |store, cx| {
                            store.activate_account(&this.kind, account_id, cx)
                        });
                    }))
                })
                .into_any_element()
        });
        let agent_label = agent_spi::agent_registry(cx).display_name(&self.kind);
        let mut elements = vec![
            menu_separator(cx).into_any_element(),
            menu_heading(&ui_text::text!("{agent} accounts", agent = agent_label), cx)
                .into_any_element(),
        ];
        elements.extend(rows);
        if let Some(error) = state.error.clone() {
            elements.push(
                div()
                    .px(px(8.))
                    .py(px(4.))
                    .text_size(px(12.))
                    .text_color(cx.theme().status().error)
                    .child(error)
                    .into_any_element(),
            );
        }
        elements.push(
            div()
                .px(px(8.))
                .pb(px(6.))
                .text_size(ui(11.))
                .text_color(text_faint(cx))
                .child(ui_text::text!(
                    "Sign in to another account in the CLI and Moon remembers it here."
                ))
                .into_any_element(),
        );
        Some(elements)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn token_counts_are_grouped_by_thousands() {
        assert_eq!(with_separators(0), "0");
        assert_eq!(with_separators(999), "999");
        assert_eq!(with_separators(5417), "5,417");
        assert_eq!(with_separators(1_048_576), "1,048,576");
        assert_eq!(short_count(999), "999");
        assert_eq!(short_count(46_200), "46k");
        assert_eq!(short_count(1_048_576), "1.0M");
    }

    #[test]
    fn missing_usage_is_distinct_from_zero_and_overflow() {
        let details = |tokens, window| context_details(Some(ContextSnapshot { tokens, window }));
        let missing = context_details(None);
        assert!(missing.total.is_none() && missing.fraction.is_none());

        let empty = details(Some(0), Some(200));
        assert_eq!(empty.total.as_deref(), Some("0 / 200"));
        assert_eq!(empty.summary.as_ref(), "200 tokens remaining");

        assert_eq!(
            details(Some(250), Some(200)).summary.as_ref(),
            "0 tokens remaining"
        );
        assert_eq!(
            details(Some(46_000), Some(200_000)).summary.as_ref(),
            "154,000 tokens remaining"
        );
    }

    #[test]
    fn only_a_nearly_used_limit_leaves_the_popover() {
        let usage = |fractions: &[(&str, f32)]| PlanUsage {
            windows: fractions
                .iter()
                .map(|(label, used_fraction)| UsageWindow {
                    label: (*label).into(),
                    used_fraction: *used_fraction,
                    resets_at: None,
                })
                .collect(),
            plan_label: None,
        };
        assert_eq!(limit_notice(&usage(&[("5-hour", 0.74)])), None);
        let (limit, resets) =
            limit_notice(&usage(&[("5-hour", 0.76), ("Weekly", 0.84)])).expect("a limit is near");
        assert_eq!(limit.as_ref(), "Weekly limit 84% used.");
        assert_eq!(resets, None);
    }
}
