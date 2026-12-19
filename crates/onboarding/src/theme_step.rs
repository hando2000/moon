use std::sync::Arc;

use gpui::{AnyElement, App, BoxShadow, FontWeight, Hsla, IntoElement, Window, point};
use theme::{Theme, ThemeRegistry};
use ui::prelude::*;

use crate::scene::{EventHandler, OnboardingEvent, emit, heading};

pub const FONT_SIZES: [u8; 3] = [12, 13, 14];
pub const DEFAULT_FONT_SIZE: u8 = 13;

const CARD_RADIUS: f32 = 10.0;
const THUMBNAIL_HEIGHT: f32 = 84.0;
const THUMBNAIL_RADIUS: f32 = 6.0;
const THUMBNAIL_TITLE_HEIGHT: f32 = 10.0;
const THUMBNAIL_SIDEBAR_WIDTH: f32 = 28.0;
const LINE_NUMBER_WIDTH: f32 = 36.0;
const LINE_NUMBER_GAP: f32 = 14.0;
const AGENT_LINE: usize = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeChoice {
    pub name: &'static str,
    pub description: &'static str,
}

pub const THEME_CHOICES: [ThemeChoice; 3] = [
    ThemeChoice {
        name: theme::MOON_NOCTURNE_THEME,
        description: "Default. Deep, calm, low glare.",
    },
    ThemeChoice {
        name: theme::MOON_DAYMOON_THEME,
        description: "For bright rooms. Paper-light.",
    },
    ThemeChoice {
        name: theme::MOON_ECLIPSE_THEME,
        description: "Maximum contrast. Pure black for OLED.",
    },
];

impl ThemeChoice {
    /// The card label: "Moon Nocturne" reads as "Nocturne".
    pub fn label(&self) -> &'static str {
        self.name.strip_prefix("Moon ").unwrap_or(self.name)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Plain(&'static str),
    Keyword(&'static str),
    Function(&'static str),
    String(&'static str),
}

const PREVIEW_LINES: [&[Token]; 3] = [
    &[
        Token::Keyword("fn"),
        Token::Plain(" "),
        Token::Function("main"),
        Token::Plain("() {"),
    ],
    &[
        Token::Plain("    println!("),
        Token::String("\"Code by moonlight\""),
        Token::Plain(");"),
    ],
    &[Token::Plain("}")],
];

/// Thumbnail bars as (width fraction, color role), matching the design's mini editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BarColor {
    Placeholder,
    Keyword,
    Agent,
    String,
}

const THUMBNAIL_BARS: [(f32, BarColor); 4] = [
    (0.60, BarColor::Placeholder),
    (0.40, BarColor::Keyword),
    (0.52, BarColor::Agent),
    (0.30, BarColor::String),
];

#[derive(Clone, Debug, PartialEq)]
pub struct ThemeStep {
    pub selected: Option<String>,
    pub match_system_appearance: bool,
    pub buffer_font_size: u8,
}

impl Default for ThemeStep {
    fn default() -> Self {
        Self {
            selected: Some(theme::MOON_NOCTURNE_THEME.to_string()),
            match_system_appearance: false,
            buffer_font_size: DEFAULT_FONT_SIZE,
        }
    }
}

impl ThemeStep {
    pub fn is_selected(&self, name: &str) -> bool {
        self.selected.as_deref() == Some(name)
    }

    /// The preview font size, kept to one of the offered sizes.
    pub fn preview_font_size(&self) -> u8 {
        if FONT_SIZES.contains(&self.buffer_font_size) {
            self.buffer_font_size
        } else {
            DEFAULT_FONT_SIZE
        }
    }
}

/// Line height that keeps the design's 13/21 rhythm at other sizes.
pub fn preview_line_height(font_size: u8) -> f32 {
    f32::from(font_size) + 8.0
}

fn ring(color: Hsla, width: f32, inset: bool) -> BoxShadow {
    BoxShadow {
        color,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(width),
        inset,
    }
}

fn syntax_color(theme: &Theme, name: &str, fallback: Hsla) -> Hsla {
    theme
        .syntax()
        .style_for_name(name)
        .and_then(|style| style.color)
        .unwrap_or(fallback)
}

fn thumbnail(theme: &Theme) -> impl IntoElement {
    let colors = theme.colors();
    let moon = theme.moon();
    let bars = THUMBNAIL_BARS.iter().map(|(width, role)| {
        let color = match role {
            BarColor::Placeholder => colors.text_placeholder,
            BarColor::Keyword => syntax_color(theme, "keyword", colors.text_placeholder),
            BarColor::Agent => moon.accent_agent,
            BarColor::String => syntax_color(theme, "string", colors.text_placeholder),
        };
        div()
            .h(px(4.))
            .w(relative(*width))
            .rounded(px(2.))
            .bg(color)
    });
    v_flex()
        .h(px(THUMBNAIL_HEIGHT))
        .w_full()
        .rounded(px(THUMBNAIL_RADIUS))
        .overflow_hidden()
        .bg(colors.background)
        .shadow(vec![ring(colors.border_variant, 1., true)])
        .child(
            div()
                .h(px(THUMBNAIL_TITLE_HEIGHT))
                .w_full()
                .flex_none()
                .bg(moon.surface_sunken),
        )
        .child(
            h_flex()
                .flex_1()
                .w_full()
                .items_stretch()
                .child(
                    div()
                        .w(px(THUMBNAIL_SIDEBAR_WIDTH))
                        .flex_none()
                        .bg(moon.surface_panel),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .p(px(8.))
                        .gap(px(5.))
                        .bg(colors.editor_background)
                        .children(bars),
                ),
        )
}

fn theme_card(
    choice: ThemeChoice,
    step: &ThemeStep,
    handler: &Option<EventHandler>,
    cx: &App,
) -> impl IntoElement {
    let active = cx.theme().clone();
    let card_theme: Arc<Theme> = ThemeRegistry::global(cx)
        .get(choice.name)
        .unwrap_or_else(|_| active.clone());
    let selected = step.is_selected(choice.name);
    // The design tags each card with its own theme, so the whole card previews that theme;
    // only the selection ring follows the active one.
    let colors = card_theme.colors();
    let moon = card_theme.moon();
    let selection_ring = active.moon().accent_human;
    let radio = div()
        .size(px(12.))
        .flex_none()
        .rounded_full()
        .shadow(vec![if selected {
            ring(moon.accent_human, 4., true)
        } else {
            ring(moon.border_control, 1.5, true)
        }]);

    v_flex()
        .id(SharedString::from(format!("theme-card-{}", choice.name)))
        .flex_1()
        .min_w_0()
        .gap(px(6.))
        .p(px(10.))
        .rounded(px(CARD_RADIUS))
        .bg(moon.surface_panel)
        .text_color(colors.text)
        .cursor_pointer()
        .when(selected, |this| {
            this.shadow(vec![ring(selection_ring, 2., false)])
        })
        .when(!selected, |this| {
            this.hover(|style| style.bg(colors.element_hover))
        })
        .on_click(emit(handler, OnboardingEvent::SelectTheme(choice.name)))
        .child(thumbnail(&card_theme))
        .child(
            h_flex().gap(px(6.)).items_center().child(radio).child(
                div()
                    .text_size(px(13.))
                    .line_height(px(20.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(choice.label()),
            ),
        )
        .child(
            div()
                .text_size(px(11.))
                .line_height(px(16.))
                .text_color(colors.text_placeholder)
                .child(choice.description),
        )
}

fn live_preview(step: &ThemeStep, cx: &App) -> impl IntoElement {
    let theme = cx.theme().clone();
    let colors = theme.colors();
    let moon = theme.moon();
    let font_size = step.preview_font_size();
    let keyword = syntax_color(&theme, "keyword", moon.accent_human);
    let function = syntax_color(&theme, "function", colors.text);
    let string = syntax_color(&theme, "string", moon.accent_agent);

    let lines = PREVIEW_LINES.iter().enumerate().map(|(index, tokens)| {
        let is_agent_line = index == AGENT_LINE;
        let spans = tokens.iter().map(|token| {
            let (text, color) = match token {
                Token::Plain(text) => (*text, colors.text),
                Token::Keyword(text) => (*text, keyword),
                Token::Function(text) => (*text, function),
                Token::String(text) => (*text, string),
            };
            div().text_color(color).child(text)
        });
        h_flex()
            .w_full()
            .items_center()
            .when(is_agent_line, |this| {
                this.bg(moon.diff_agent_bg).shadow(vec![BoxShadow {
                    color: moon.diff_agent,
                    offset: point(px(2.), px(0.)),
                    blur_radius: px(0.),
                    spread_radius: px(0.),
                    inset: true,
                }])
            })
            .child(
                div()
                    .w(px(LINE_NUMBER_WIDTH))
                    .pr(px(LINE_NUMBER_GAP))
                    .flex_none()
                    .text_right()
                    .text_color(colors.editor_line_number)
                    .child(SharedString::from((index + 1).to_string())),
            )
            .child(h_flex().whitespace_nowrap().children(spans))
            .when(is_agent_line, |this| {
                this.child(
                    div()
                        .ml(px(8.))
                        .px(px(4.))
                        .py(px(1.))
                        .rounded(px(3.))
                        .bg(moon.accent_agent)
                        .text_color(moon.text_on_agent)
                        .font_ui(cx)
                        .text_size(px(10.))
                        .line_height(px(12.))
                        .font_weight(FontWeight::MEDIUM)
                        .child("Claude"),
                )
            })
    });

    v_flex()
        .id("theme-live-preview")
        .w_full()
        .py(px(10.))
        .rounded(px(CARD_RADIUS))
        .overflow_hidden()
        .bg(colors.editor_background)
        .shadow(vec![ring(colors.border_variant, 1., true)])
        .font_buffer(cx)
        .text_size(px(f32::from(font_size)))
        .line_height(px(preview_line_height(font_size)))
        .children(lines)
}

fn appearance_checkbox(
    step: &ThemeStep,
    handler: &Option<EventHandler>,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let checked = step.match_system_appearance;
    let checkbox = div()
        .size(px(14.))
        .flex_none()
        .rounded(px(4.))
        .flex()
        .items_center()
        .justify_center()
        .map(|this| {
            if checked {
                this.bg(moon.accent_human).child(
                    Icon::new(IconName::Check)
                        .size(IconSize::XSmall)
                        .color(Color::Custom(moon.text_on_accent)),
                )
            } else {
                this.shadow(vec![ring(moon.border_control, 1.5, true)])
            }
        });

    h_flex()
        .id("theme-match-system-appearance")
        .gap(px(6.))
        .items_center()
        .cursor_pointer()
        .text_color(colors.text_muted)
        .on_click(emit(
            handler,
            OnboardingEvent::SetMatchSystemAppearance(!checked),
        ))
        .child(checkbox)
        .child("Match macOS appearance (Daymoon by day, Nocturne by night)")
}

fn font_size_control(
    step: &ThemeStep,
    handler: &Option<EventHandler>,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let current = step.preview_font_size();
    let segments = FONT_SIZES.iter().map(|size| {
        let size = *size;
        let selected = size == current;
        div()
            .id(SharedString::from(format!("theme-font-size-{size}")))
            .px(px(10.))
            .py(px(2.))
            .rounded(px(4.))
            .cursor_pointer()
            .text_color(if selected {
                colors.text
            } else {
                colors.text_muted
            })
            .when(selected, |this| this.bg(colors.element_hover))
            .when(!selected, |this| {
                this.hover(|style| style.text_color(colors.text))
            })
            .on_click(emit(handler, OnboardingEvent::SetBufferFontSize(size)))
            .child(SharedString::from(size.to_string()))
    });
    h_flex()
        .ml_auto()
        .p(px(2.))
        .rounded(px(6.))
        .bg(moon.surface_sunken)
        .children(segments)
}

pub fn render(
    step: &ThemeStep,
    handler: &Option<EventHandler>,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let cards = THEME_CHOICES
        .iter()
        .map(|choice| theme_card(*choice, step, handler, cx).into_any_element())
        .collect::<Vec<_>>();

    v_flex()
        .gap_5()
        .child(heading(
            "Choose your night",
            Some("You can change this any time with ⌥⌘T."),
            cx,
        ))
        .child(
            h_flex()
                .w_full()
                .gap(px(12.))
                .items_stretch()
                .children(cards),
        )
        .child(live_preview(step, cx))
        .child(
            h_flex()
                .w_full()
                .flex_wrap()
                .gap(px(14.))
                .items_center()
                .text_size(px(12.))
                .line_height(px(16.))
                .child(appearance_checkbox(step, handler, cx))
                .child(font_size_control(step, handler, cx)),
        )
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offers_the_three_moon_themes_in_order() {
        let labels: Vec<_> = THEME_CHOICES.iter().map(ThemeChoice::label).collect();
        assert_eq!(labels, ["Nocturne", "Daymoon", "Eclipse"]);
        assert_eq!(THEME_CHOICES[0].name, theme::MOON_NOCTURNE_THEME);
        assert_eq!(THEME_CHOICES[1].name, theme::MOON_DAYMOON_THEME);
        assert_eq!(THEME_CHOICES[2].name, theme::MOON_ECLIPSE_THEME);
    }

    #[test]
    fn descriptions_match_the_design() {
        let descriptions: Vec<_> = THEME_CHOICES
            .iter()
            .map(|choice| choice.description)
            .collect();
        assert_eq!(
            descriptions,
            [
                "Default. Deep, calm, low glare.",
                "For bright rooms. Paper-light.",
                "Maximum contrast. Pure black for OLED.",
            ]
        );
    }

    #[test]
    fn label_keeps_names_without_the_moon_prefix() {
        let choice = ThemeChoice {
            name: "Custom",
            description: "",
        };
        assert_eq!(choice.label(), "Custom");
    }

    #[test]
    fn nocturne_is_selected_by_default() {
        let step = ThemeStep::default();
        assert!(step.is_selected(theme::MOON_NOCTURNE_THEME));
        assert!(!step.is_selected(theme::MOON_DAYMOON_THEME));
        assert!(
            !ThemeStep {
                selected: None,
                ..ThemeStep::default()
            }
            .is_selected(theme::MOON_NOCTURNE_THEME)
        );
    }

    #[test]
    fn font_sizes_are_twelve_to_fourteen() {
        assert_eq!(FONT_SIZES, [12, 13, 14]);
        assert!(FONT_SIZES.contains(&DEFAULT_FONT_SIZE));
    }

    #[test]
    fn preview_font_size_falls_back_for_unoffered_sizes() {
        let step = ThemeStep {
            buffer_font_size: 14,
            ..ThemeStep::default()
        };
        assert_eq!(step.preview_font_size(), 14);
        let step = ThemeStep {
            buffer_font_size: 22,
            ..ThemeStep::default()
        };
        assert_eq!(step.preview_font_size(), DEFAULT_FONT_SIZE);
    }

    #[test]
    fn preview_keeps_the_13_on_21_rhythm() {
        assert_eq!(preview_line_height(13), 21.0);
        assert_eq!(preview_line_height(12), 20.0);
        assert_eq!(preview_line_height(14), 22.0);
    }

    #[test]
    fn agent_line_is_the_println() {
        let text: String = PREVIEW_LINES[AGENT_LINE]
            .iter()
            .map(|token| match token {
                Token::Plain(text)
                | Token::Keyword(text)
                | Token::Function(text)
                | Token::String(text) => *text,
            })
            .collect();
        assert_eq!(text, "    println!(\"Code by moonlight\");");
    }
}
