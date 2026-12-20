use std::f32::consts::TAU;
use std::time::{Duration, Instant};

use gpui::{AnyElement, Hsla, PathBuilder, Pixels, Point, canvas, point};

use crate::{DisplaySize, DisplayText, MoonDuration, MoonEasing, prelude::*};

const EMPTY_STATE_BREATH_CYCLE: Duration = MoonDuration::EMPTY_STATE_BREATH;

pub fn empty_state_breath_opacity(elapsed: Duration) -> f32 {
    let t = (elapsed.as_secs_f32() / EMPTY_STATE_BREATH_CYCLE.as_secs_f32()).min(1.);
    let phase = if t <= 0.5 { t * 2.0 } else { (1.0 - t) * 2.0 };
    let eased = (MoonEasing::Tide.curve())(phase);
    1.0 - 0.3 * eased
}

/// The 96×56 thin-line drawing above an empty-state title.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EmptyStateIllustration {
    /// A dashed new moon over a horizon arc, with three crater dots. Empty skies: search,
    /// recent projects, sessions.
    #[default]
    Horizon,
    /// A moon over two wave lines. Clean working trees.
    Waves,
    Orbit,
    Crescent,
    Constellation,
}

/// Moon empty region: 96×56 illustration, italic display-md title, body ≤300px, at most one
/// action.
#[derive(IntoElement)]
pub struct EmptyState {
    title: SharedString,
    subtitle: Option<AnyElement>,
    illustration: EmptyStateIllustration,
    action: Option<AnyElement>,
    compact: bool,
}

impl EmptyState {
    pub fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
            subtitle: None,
            illustration: EmptyStateIllustration::default(),
            action: None,
            compact: false,
        }
    }

    pub fn orbit() -> Self {
        Self::new(ui_text::text!(
            id = "empty.orbit.sessions.title",
            "No satellites yet."
        ))
        .illustration(EmptyStateIllustration::Orbit)
        .subtitle(ui_text::text!(
            id = "empty.orbit.sessions.sub",
            "Start a session to have an agent work alongside you. ⌥⌘N"
        ))
    }

    pub fn no_project() -> Self {
        Self::new(ui_text::text!(
            id = "empty.files.no_folder.title",
            "No sky to map"
        ))
        .subtitle(ui_text::text!(
            id = "empty.files.no_folder.sub",
            "Open a folder to see its files here. ⌘O"
        ))
    }

    pub fn notifications() -> Self {
        Self::new(ui_text::text!(
            id = "empty.notifications.title",
            "All quiet"
        ))
        .compact()
        .illustration(EmptyStateIllustration::Constellation)
        .subtitle(ui_text::text!(
            "Notifications from Moon and your agents will appear here."
        ))
    }

    /// The sidebar size (Files, Search, Git, Outline, dock): a 14px UI title instead of the
    /// display title, 12px body and tighter padding, as the panel state cards draw it.
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }

    pub fn subtitle(mut self, subtitle: impl Into<SharedString>) -> Self {
        self.subtitle = Some(
            div()
                .flex_1()
                .min_w_0()
                .text_center()
                .child(subtitle.into())
                .into_any_element(),
        );
        self
    }

    /// A subtitle with inline pieces such as a [`crate::Kbd`] or a mono branch name.
    pub fn subtitle_element(mut self, subtitle: impl IntoElement) -> Self {
        self.subtitle = Some(subtitle.into_any_element());
        self
    }

    pub fn illustration(mut self, illustration: EmptyStateIllustration) -> Self {
        self.illustration = illustration;
        self
    }

    pub fn action(mut self, action: impl IntoElement) -> Self {
        self.action = Some(action.into_any_element());
        self
    }
}

fn paint_dot(window: &mut Window, center: Point<Pixels>, radius: f32, color: Hsla) {
    let mut builder = PathBuilder::fill();
    let segments = 12;
    for step in 0..=segments {
        let angle = step as f32 / segments as f32 * TAU;
        let vertex = point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        );
        if step == 0 {
            builder.move_to(vertex);
        } else {
            builder.line_to(vertex);
        }
    }
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn paint_circle_outline(
    window: &mut Window,
    center: Point<Pixels>,
    radius: f32,
    dash: Option<&[Pixels]>,
    color: Hsla,
) {
    let mut builder = PathBuilder::stroke(px(1.));
    if let Some(dash) = dash {
        builder = builder.dash_array(dash);
    }
    let segments = 48;
    for step in 0..=segments {
        let angle = step as f32 / segments as f32 * TAU;
        let vertex = point(
            center.x + px(radius * angle.cos()),
            center.y + px(radius * angle.sin()),
        );
        if step == 0 {
            builder.move_to(vertex);
        } else {
            builder.line_to(vertex);
        }
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

/// Four wave crests of `q10 -6 20 0` (an SVG quadratic `t`-chain) from `x = 8` at height `y`.
fn paint_wave(window: &mut Window, origin: Point<Pixels>, y: f32, color: Hsla) {
    let mut builder = PathBuilder::stroke(px(1.));
    let at = |x: f32, y: f32| point(origin.x + px(x), origin.y + px(y));
    builder.move_to(at(8., y));
    for crest in 0..4 {
        let start = 8. + crest as f32 * 20.;
        let control_y = if crest % 2 == 0 { y - 6. } else { y + 6. };
        builder.curve_to(at(start + 20., y), at(start + 10., control_y));
    }
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn illustration(kind: EmptyStateIllustration, opacity: f32, cx: &App) -> impl IntoElement {
    let ink = cx.theme().colors().text_placeholder.opacity(opacity);
    let line = cx.theme().colors().border_selected.opacity(opacity);
    canvas(
        |_, _, _| {},
        move |bounds, _, window, _| {
            let origin = bounds.origin;
            let at = |x: f32, y: f32| point(origin.x + px(x), origin.y + px(y));
            match kind {
                EmptyStateIllustration::Horizon => {
                    let mut horizon = PathBuilder::stroke(px(1.));
                    horizon.move_to(at(4., 52.));
                    horizon.curve_to(at(92., 52.), at(48., 30.));
                    if let Ok(path) = horizon.build() {
                        window.paint_path(path, line);
                    }
                    paint_circle_outline(window, at(48., 26.), 14., Some(&[px(2.), px(3.)]), ink);
                    paint_dot(window, at(20., 10.), 1., ink);
                    paint_dot(window, at(78., 14.), 1.2, ink);
                    paint_dot(window, at(66., 4.), 0.8, ink);
                }
                EmptyStateIllustration::Orbit => {
                    paint_circle_outline(window, at(48., 28.), 21., None, line);
                    paint_circle_outline(window, at(48., 28.), 12., Some(&[px(2.), px(3.)]), ink);
                    paint_dot(window, at(65., 16.), 3., ink);
                    paint_dot(window, at(20., 10.), 1., ink);
                    paint_dot(window, at(78., 42.), 1., ink);
                }
                EmptyStateIllustration::Crescent => {
                    let mut horizon = PathBuilder::stroke(px(1.));
                    horizon.move_to(at(4., 46.));
                    horizon.curve_to(at(92., 46.), at(48., 40.));
                    if let Ok(path) = horizon.build() {
                        window.paint_path(path, line);
                    }
                    paint_crescent(window, origin, ink);
                    paint_dot(window, at(66., 12.), 1.2, ink);
                    paint_dot(window, at(18., 20.), 1., ink);
                }
                EmptyStateIllustration::Constellation => {
                    let mut path = PathBuilder::stroke(px(1.));
                    path.move_to(at(14., 36.));
                    paint_dot(window, at(14., 36.), 2., ink);
                    for star in [at(34., 16.), at(56., 32.), at(80., 12.)] {
                        path.line_to(star);
                        paint_dot(window, star, 2., ink);
                    }
                    if let Ok(path) = path.build() {
                        window.paint_path(path, line);
                    }
                    paint_dot(window, at(68., 46.), 1., ink);
                    paint_dot(window, at(20., 8.), 1., ink);
                }
                EmptyStateIllustration::Waves => {
                    paint_wave(window, origin, 40., ink);
                    paint_wave(window, origin, 48., line);
                    paint_dot(window, at(48., 18.), 10., ink.opacity(0.5));
                }
            }
        },
    )
    .flex_none()
    .w(px(96.0))
    .h(px(56.0))
}

fn breath_opacity(title: &str, window: &mut Window, cx: &mut App) -> f32 {
    if cx.reduce_motion() {
        return 1.;
    }
    let key = SharedString::from(format!("empty-state-breath-{title}"));
    let started = window.use_keyed_state(key, cx, |_, _| Instant::now());
    let elapsed = started.read(cx).elapsed();
    if elapsed < EMPTY_STATE_BREATH_CYCLE {
        window.request_animation_frame();
    }
    empty_state_breath_opacity(elapsed)
}

impl RenderOnce for EmptyState {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let breath_opacity = breath_opacity(&self.title, window, cx);
        let compact = self.compact;
        let title = if compact {
            div()
                .mt(px(2.0))
                .text_size(px(14.0))
                .line_height(px(20.0))
                .font_weight(gpui::FontWeight::MEDIUM)
                .text_color(cx.theme().colors().text)
                .child(self.title)
                .into_any_element()
        } else {
            div()
                .mt(px(6.0))
                .child(DisplayText::new(self.title).size(DisplaySize::Medium))
                .into_any_element()
        };

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .p(px(if compact { 16.0 } else { 40.0 }))
            .gap(px(if compact { 6.0 } else { 10.0 }))
            .text_center()
            .child(illustration(self.illustration, breath_opacity, cx))
            .child(title)
            .when_some(self.subtitle, |this, subtitle| {
                this.child(
                    h_flex()
                        .w_full()
                        .max_w(px(300.0))
                        .flex_wrap()
                        .justify_center()
                        .items_center()
                        .text_size(px(if compact { 12.0 } else { 13.0 }))
                        .line_height(px(if compact { 18.0 } else { 20.0 }))
                        .text_color(cx.theme().colors().text_muted)
                        .child(subtitle),
                )
            })
            .when_some(self.action, |this, action| {
                this.child(div().when(compact, |this| this.mt(px(4.0))).child(action))
            })
    }
}

/// One piece of the editor empty-state hint: running words, or a keycap with the punctuation that
/// hugs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EditorEmptyHintPart {
    Words(SharedString),
    Key {
        keys: SharedString,
        trailing: &'static str,
    },
}

/// "Open a file with ⌘P, or ask an agent with ⌘I." A missing shortcut drops its "with …" clause.
pub fn editor_empty_hint(
    open_file_keys: Option<SharedString>,
    ask_agent_keys: Option<SharedString>,
) -> Vec<EditorEmptyHintPart> {
    let mut parts = Vec::new();
    match open_file_keys {
        Some(keys) => {
            parts.push(EditorEmptyHintPart::Words(ui_text::text!(
                "Open a file with"
            )));
            parts.push(EditorEmptyHintPart::Key {
                keys,
                trailing: ",",
            });
        }
        None => parts.push(EditorEmptyHintPart::Words(ui_text::text!("Open a file,"))),
    }
    match ask_agent_keys {
        Some(keys) => {
            parts.push(EditorEmptyHintPart::Words(ui_text::text!(
                "or ask an agent with"
            )));
            parts.push(EditorEmptyHintPart::Key {
                keys,
                trailing: ".",
            });
        }
        None => parts.push(EditorEmptyHintPart::Words(ui_text::text!(
            "or ask an agent."
        ))),
    }
    parts
}

fn paint_crescent(window: &mut Window, origin: Point<Pixels>, color: Hsla) {
    let at = |x: f32, y: f32| {
        point(
            origin.x + px(34. + x * 0.028),
            origin.y + px(8. + y * 0.028),
        )
    };
    let mut builder = PathBuilder::fill();
    builder.move_to(at(472., 212.));
    builder.cubic_bezier_to(at(110., 540.), at(300., 200.), at(110., 340.));
    builder.cubic_bezier_to(at(440., 870.), at(110., 740.), at(280., 870.));
    builder.cubic_bezier_to(at(714., 723.), at(560., 870.), at(660., 810.));
    builder.cubic_bezier_to(at(344., 450.), at(554., 763.), at(344., 643.));
    builder.cubic_bezier_to(at(472., 212.), at(344., 330.), at(404., 240.));
    builder.close();
    if let Ok(path) = builder.build() {
        window.paint_path(path, color);
    }
}

fn editor_empty_state(
    open_file_keys: Option<SharedString>,
    ask_agent_keys: Option<SharedString>,
) -> EmptyState {
    let hint = editor_empty_hint(open_file_keys, ask_agent_keys);
    EmptyState::new(ui_text::text!(id = "empty.editor.title", "Nothing lit yet"))
        .illustration(EmptyStateIllustration::Crescent)
        .subtitle_element(
            h_flex()
                .flex_wrap()
                .justify_center()
                .items_center()
                .gap_x(px(3.))
                .children(hint.into_iter().flat_map(|part| {
                    match part {
                        EditorEmptyHintPart::Words(words) => words
                            .split_whitespace()
                            .map(|word| div().child(word.to_owned()).into_any_element())
                            .collect::<Vec<_>>(),
                        EditorEmptyHintPart::Key { keys, trailing } => vec![
                            h_flex()
                                .items_center()
                                .child(crate::Kbd::new(keys))
                                .child(trailing)
                                .into_any_element(),
                        ],
                    }
                })),
        )
}

pub fn editor_empty_body(
    open_file_keys: Option<SharedString>,
    ask_agent_keys: Option<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id("editor-empty")
        .size_full()
        .child(editor_empty_state(open_file_keys, ask_agent_keys))
}

/// Chrome card cell "Editor area · no file open": an empty 34px tab strip over the empty-state
/// body, drawn from plain data for visual tests. The live pane renders the same
/// [`EmptyState`] under its real tab bar.
pub fn editor_empty_preview(
    open_file_keys: Option<SharedString>,
    ask_agent_keys: Option<SharedString>,
    cx: &App,
) -> gpui::Div {
    let colors = cx.theme().colors();
    v_flex()
        .size_full()
        .overflow_hidden()
        .rounded(px(8.))
        .border_1()
        .border_color(colors.border_variant)
        .bg(colors.editor_background)
        .child(
            div()
                .flex_none()
                .h(px(34.))
                .w_full()
                .bg(cx.theme().moon().surface_panel)
                .border_b_1()
                .border_color(colors.border_variant),
        )
        .child(
            div()
                .flex_1()
                .min_h_0()
                .child(editor_empty_body(open_file_keys, ask_agent_keys)),
        )
}

pub const EMPTY_STATE_CELLS: &[(&str, f32, f32)] = &[
    ("search-idle", 420., 260.),
    ("git-clean", 420., 260.),
    ("search-no-results", 420., 260.),
    ("problems-clean", 420., 260.),
    ("orbit-empty", 420., 260.),
    ("no-project", 420., 260.),
    ("editor-empty", 420., 260.),
    ("compact", 280., 190.),
];

pub fn empty_state_cell(id: &str, _window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let &(_, width, height) = EMPTY_STATE_CELLS.iter().find(|cell| cell.0 == id)?;
    let state = match id {
        "search-idle" => EmptyState::new(ui_text::text!("A clear sky.")).subtitle_element(
            h_flex()
                .gap(px(4.))
                .items_center()
                .child(ui_text::text!("Type to search 1,204 files ·"))
                .child(crate::Kbd::new("⌘⇧F")),
        ),
        "git-clean" => EmptyState::new(ui_text::text!("Still waters."))
            .illustration(EmptyStateIllustration::Waves)
            .subtitle_element(
                h_flex()
                    .child(ui_text::text!("No changes since last commit on "))
                    .child(
                        div()
                            .font_family(SharedString::new_static("Geist Mono"))
                            .child("main"),
                    )
                    .child("."),
            )
            .action(
                Button::new("empty_state_view_history", ui_text::text!("View history"))
                    .style(ButtonStyle::Subtle)
                    .color(Color::Muted),
            ),
        "search-no-results" => EmptyState::new(ui_text::text!("Nothing in this part of the sky."))
            .illustration(EmptyStateIllustration::Constellation)
            .subtitle(ui_text::text!(
                "No matches for `useTide`. Check include/exclude filters or try regex ⌥⌘R"
            )),
        "problems-clean" => EmptyState::new(ui_text::text!("Clear sky."))
            .subtitle(ui_text::text!("No problems in open files.")),
        "orbit-empty" => EmptyState::orbit(),
        "no-project" => EmptyState::no_project(),
        "editor-empty" => editor_empty_state(Some("⌘P".into()), Some("⌘I".into())),
        "compact" => EmptyState::notifications(),
        _ => return None,
    };
    Some(
        div()
            .w(px(width))
            .h(px(height))
            .rounded(px(10.))
            .bg(cx.theme().moon().surface_panel)
            .child(state)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn breath_opacity_starts_at_one_and_dips_mid_cycle() {
        assert!((empty_state_breath_opacity(Duration::ZERO) - 1.0).abs() < 0.01);
        assert_eq!(empty_state_breath_opacity(Duration::from_secs(6)), 1.);
        let mid = empty_state_breath_opacity(EMPTY_STATE_BREATH_CYCLE / 2);
        assert!(
            (mid - 0.7).abs() < 0.05,
            "mid-cycle opacity should be ~0.7, got {mid}"
        );
        assert!((empty_state_breath_opacity(EMPTY_STATE_BREATH_CYCLE) - 1.0).abs() < 0.01);
    }

    #[test]
    fn editor_empty_hint_reads_like_the_card() {
        let parts = editor_empty_hint(Some("⌘P".into()), Some("⌘I".into()));
        assert_eq!(
            parts,
            vec![
                EditorEmptyHintPart::Words(ui_text::text!("Open a file with")),
                EditorEmptyHintPart::Key {
                    keys: "⌘P".into(),
                    trailing: ",",
                },
                EditorEmptyHintPart::Words(ui_text::text!("or ask an agent with")),
                EditorEmptyHintPart::Key {
                    keys: "⌘I".into(),
                    trailing: ".",
                },
            ]
        );
    }

    #[test]
    fn editor_empty_hint_drops_missing_shortcuts() {
        assert_eq!(
            editor_empty_hint(None, None),
            vec![
                EditorEmptyHintPart::Words(ui_text::text!("Open a file,")),
                EditorEmptyHintPart::Words(ui_text::text!("or ask an agent.")),
            ]
        );
    }
}
