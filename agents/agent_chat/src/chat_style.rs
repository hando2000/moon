use gpui::{
    Animation, AnyElement, App, ClickEvent, CursorStyle, ElementId, Hsla, IntoElement,
    ParentElement, Pixels, Rems, RenderOnce, Styled, Window, div, px, rems, svg,
};
use std::time::Duration;
use theme::ActiveTheme as _;
use ui::{Clickable, IconName, IconSize, Toggleable, Tooltip, prelude::*};

const WORKING_ANIMATION_FPS: f32 = 12.;

pub(crate) fn working_animation(period: Duration) -> Animation {
    Animation::new(period)
        .repeat()
        .with_max_fps(WORKING_ANIMATION_FPS)
}

pub(crate) fn ui(pixels_at_default: f32) -> Rems {
    rems(pixels_at_default / 16.0)
}

fn is_dark(cx: &App) -> bool {
    !cx.theme().appearance.is_light()
}

/// `text` at the caller's alpha (C.9: no hand-mixed ink).
pub(crate) fn ink(alpha: f32, cx: &App) -> Hsla {
    cx.theme().colors().text.opacity(alpha)
}

/// `border.subtle` (`border_variant`) at the caller's alpha.
pub(crate) fn hairline(alpha: f32, cx: &App) -> Hsla {
    cx.theme().colors().border_variant.opacity(alpha)
}

/// Harvest wash. Callers pass the strength.
pub(crate) fn wash(alpha: f32, cx: &App) -> Hsla {
    cx.theme().moon().accent_agent.opacity(alpha)
}

pub(crate) fn page(cx: &App) -> Hsla {
    cx.theme().colors().background.opacity(1.0)
}

pub(crate) fn mix(from: Hsla, to: Hsla, amount: f32) -> Hsla {
    let from = from.to_rgb();
    let to = to.to_rgb();
    let amount = amount.clamp(0.0, 1.0);
    gpui::Rgba {
        r: lerp(from.r, to.r, amount),
        g: lerp(from.g, to.g, amount),
        b: lerp(from.b, to.b, amount),
        a: lerp(from.a, to.a, amount),
    }
    .into()
}

pub(crate) fn text_faint(cx: &App) -> Hsla {
    cx.theme().colors().text_placeholder
}

pub(crate) fn accent(cx: &App) -> Hsla {
    cx.theme().colors().text_accent
}

pub(crate) fn primary_accent(cx: &App) -> (Hsla, Hsla) {
    let moon = cx.theme().moon();
    (moon.accent_human, moon.text_on_accent)
}

pub(crate) fn tinted_surface(base: Hsla, raw_bg: Hsla, raw_border: Hsla, cx: &App) -> (Hsla, Hsla) {
    let background = if raw_bg.a < 0.99 {
        raw_bg
    } else {
        base.opacity(if is_dark(cx) { 0.14 } else { 0.10 })
    };
    let border = if raw_border.a < 0.99 {
        raw_border
    } else {
        base.opacity(0.32)
    };
    (background, border)
}

pub(crate) fn selected_row(cx: &App) -> Hsla {
    cx.theme().colors().element_selected
}

pub(crate) fn icon(name: IconName, size: Pixels, color: Hsla) -> gpui::Svg {
    svg()
        .path(name.path())
        .flex_none()
        .size(size)
        .text_color(color)
}

pub(crate) fn icon_size_px(pixels: f32, window: &Window) -> IconSize {
    IconSize::Custom(rems(pixels / f32::from(window.rem_size())))
}

/// Opaque so the trays tucked behind the composer stay hidden.
pub(crate) fn composer_surface(cx: &App) -> Hsla {
    let input = cx.theme().colors().element_background;
    mix(
        cx.theme().colors().panel_background,
        input.opacity(1.0),
        input.a,
    )
}

pub(crate) const MENU_ITEM_RADIUS: f32 = 7.;

pub(crate) fn tracked_upper(label: &str) -> String {
    let mut tracked = String::with_capacity(label.len() * 2);
    for (index, character) in label.to_uppercase().chars().enumerate() {
        if index > 0 {
            tracked.push('\u{200A}');
        }
        tracked.push(character);
    }
    tracked
}

pub(crate) fn popover_card(cx: &App) -> gpui::Div {
    let colors = cx.theme().colors();
    div()
        .flex()
        .flex_col()
        .border_1()
        .border_color(colors.border)
        .rounded(px(12.))
        .shadow_lg()
        .bg(colors.elevated_surface_background)
        .p(px(4.))
        .gap(px(2.))
        .overflow_hidden()
        .text_size(ui(13.))
        .text_color(colors.text)
}

#[derive(IntoElement)]
pub(crate) struct Chip {
    id: ElementId,
    child: AnyElement,
    radius: f32,
    selected: bool,
    shrinkable: bool,
    hover_background: Option<Hsla>,
    text_colors: Option<(Hsla, Hsla)>,
    tooltip: Option<SharedString>,
    on_click: Option<Box<dyn Fn(&ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl Chip {
    pub fn new(id: impl Into<ElementId>, radius: f32, child: impl IntoElement) -> Self {
        Self {
            id: id.into(),
            child: child.into_any_element(),
            radius,
            selected: false,
            shrinkable: false,
            hover_background: None,
            text_colors: None,
            tooltip: None,
            on_click: None,
        }
    }

    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    pub fn shrinkable(mut self) -> Self {
        self.shrinkable = true;
        self
    }

    pub fn hover_background(mut self, color: Hsla) -> Self {
        self.hover_background = Some(color);
        self
    }

    pub fn text_colors(mut self, rest: Hsla, hover: Hsla) -> Self {
        self.text_colors = Some((rest, hover));
        self
    }
}

impl Clickable for Chip {
    fn on_click(mut self, handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(handler));
        self
    }

    fn cursor_style(self, _: CursorStyle) -> Self {
        self
    }
}

impl Toggleable for Chip {
    fn toggle_state(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }
}

impl RenderOnce for Chip {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let hover = self
            .hover_background
            .unwrap_or(cx.theme().colors().element_hover);
        let text_colors = self.text_colors;
        div()
            .id(self.id)
            .map(|this| {
                if self.shrinkable {
                    this.min_w_0()
                } else {
                    this.flex_none()
                }
            })
            .rounded(px(self.radius))
            .cursor_pointer()
            .when_some(text_colors, |this, (rest, _)| this.text_color(rest))
            .when(self.selected, |this| this.bg(hover))
            .hover(move |style| {
                let style = style.bg(hover);
                match text_colors {
                    Some((_, hover_text)) => style.text_color(hover_text),
                    None => style,
                }
            })
            .child(self.child)
            .when_some(self.tooltip, |this, text| this.tooltip(Tooltip::text(text)))
            .when_some(self.on_click, |this, on_click| {
                this.on_click(move |event, window, cx| on_click(event, window, cx))
            })
    }
}

fn lerp(from: f32, to: f32, t: f32) -> f32 {
    from + (to - from) * t
}

pub(crate) fn agent_loader(id: impl Into<ElementId>, size: f32) -> ui::PhaseLoader {
    ui::PhaseLoader::new(id)
        .variant(ui::PhaseLoaderVariant::Agent)
        .size(px(size))
}

pub(crate) const FLAVOUR_WORDS: [&str; 21] = [
    "Reckoning",
    "Thinking",
    "Pondering",
    "Scheming",
    "Brewing",
    "Weaving",
    "Tinkering",
    "Musing",
    "Composing",
    "Sifting",
    "Untangling",
    "Distilling",
    "Sketching",
    "Plotting",
    "Riffing",
    "Combobulating",
    "Percolating",
    "Marinating",
    "Noodling",
    "Puzzling",
    "Conjuring",
];
const FLAVOUR_ROTATE_SECS: u64 = 7;

pub(crate) fn flavour_word(seed: u64, elapsed_secs: u64) -> &'static str {
    let step = elapsed_secs / FLAVOUR_ROTATE_SECS;
    FLAVOUR_WORDS[(seed.wrapping_add(step) % FLAVOUR_WORDS.len() as u64) as usize]
}

pub(crate) fn flavour_seed(chat_id: &str) -> u64 {
    chat_id.bytes().fold(0xcbf29ce484222325u64, |hash, byte| {
        (hash ^ byte as u64).wrapping_mul(0x100000001b3)
    })
}

pub(crate) fn format_elapsed(secs: u64) -> String {
    if secs < 60 {
        ui_text::text!("{seconds}s", seconds = secs).to_string()
    } else if secs < 3_600 {
        ui_text::text!(
            "{minutes}m {seconds}s",
            minutes = secs / 60,
            seconds = secs % 60
        )
        .to_string()
    } else if secs < 86_400 {
        ui_text::text!(
            "{hours}h {minutes}m",
            hours = secs / 3_600,
            minutes = (secs % 3_600) / 60
        )
        .to_string()
    } else {
        ui_text::text!(
            "{days}d {hours}h",
            days = secs / 86_400,
            hours = (secs % 86_400) / 3_600
        )
        .to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn elapsed_uses_two_units() {
        assert_eq!(format_elapsed(12), "12s");
        assert_eq!(format_elapsed(184), "3m 4s");
        assert_eq!(format_elapsed(3_720), "1h 2m");
        assert_eq!(format_elapsed(90_000), "1d 1h");
    }

    #[test]
    fn flavour_words_rotate_every_seven_seconds() {
        let seed = flavour_seed("chat-1");
        assert_eq!(flavour_word(seed, 0), flavour_word(seed, 6));
        assert_ne!(flavour_word(seed, 0), flavour_word(seed, 7));
    }
}
