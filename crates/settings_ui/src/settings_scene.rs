use gpui::{App, Div, FontWeight, Role, Stateful, Window, div, px};
use ui::{Switch, prelude::*};

pub const SETTINGS_CELLS: &[(&str, f32, f32)] = &[
    ("agents", 1200., 580.),
    ("search-no-match", 1200., 580.),
    ("restart-banner", 1200., 580.),
];

pub(super) const PAGES: [&str; 8] = [
    "Appearance",
    "Editor",
    "Keymap",
    "Agents",
    "Terminal",
    "Git",
    "Extensions",
    "Accounts",
];

pub(super) fn nav_item(title: &'static str, selected: bool, cx: &App) -> Stateful<Div> {
    let colors = cx.theme().colors();
    h_flex()
        .id(title)
        .role(Role::Button)
        .aria_label(title)
        .cursor_pointer()
        .w_full()
        .h(px(28.))
        .px(px(10.))
        .rounded(px(6.))
        .text_size(px(13.))
        .text_color(colors.text_muted)
        .hover(|style| style.bg(colors.ghost_element_hover))
        .when(selected, |item| {
            item.bg(colors.ghost_element_selected)
                .text_color(colors.text)
        })
        .child(title)
}

pub(super) fn heading(title: &'static str, cx: &App) -> Div {
    let description = match title {
        "Appearance" => {
            ui_text::text!("Customize the theme, windows, panels and accessibility options.")
        }
        "Editor" => ui_text::text!("Configure editing, languages, search and debugging."),
        "Keymap" => ui_text::text!("Choose your keymap and customize keyboard shortcuts."),
        "Agents" => ui_text::text!(
            "Which agents can work in this project, and how they ask you for permission."
        ),
        "Terminal" => {
            ui_text::text!("Configure the shell and how terminal sessions look and behave.")
        }
        "Git" => ui_text::text!("Customize version control and the Git panel."),
        "Extensions" => ui_text::text!("Manage extensions and suggestions for your files."),
        _ => ui_text::text!("Configure network connections and automatic updates."),
    };
    v_flex()
        .gap(px(2.))
        .child(
            div()
                .text_size(px(20.))
                .line_height(px(28.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(title),
        )
        .child(
            div()
                .text_size(px(13.))
                .line_height(px(20.))
                .text_color(cx.theme().colors().text_muted)
                .child(description),
        )
}

pub(super) fn card_row(row: Div, first: bool, last: bool, cx: &App) -> Div {
    row.bg(cx.theme().moon().surface_panel)
        .min_h(px(56.))
        .when(first, |row| row.rounded_t(px(10.)))
        .when(last, |row| row.rounded_b(px(10.)))
        .when(!first, |row| {
            row.border_t_1()
                .border_color(cx.theme().colors().border_variant)
        })
}

pub(super) fn json_link(cx: &App) -> Stateful<Div> {
    h_flex()
        .id("settings-json")
        .role(Role::Link)
        .tab_index(0_isize)
        .cursor_pointer()
        .text_size(px(12.))
        .text_color(cx.theme().moon().accent_human_text)
        .child(ui_text::text!("Open settings.json ↗"))
}

pub(super) fn no_results(query: &str) -> SharedString {
    ui_text::text!(
        "No setting matches “{query}”. Try the JSON key.",
        query = query
    )
}

pub(super) fn segments(cx: &App) -> Div {
    h_flex()
        .flex_none()
        .p(px(2.))
        .gap(px(2.))
        .rounded(px(6.))
        .bg(cx.theme().moon().surface_sunken)
}

pub(super) fn segment(label: &'static str, selected: bool, cx: &App) -> Stateful<Div> {
    let colors = cx.theme().colors();
    h_flex()
        .id(label)
        .role(Role::Button)
        .aria_label(label)
        .tab_index(0_isize)
        .cursor_pointer()
        .h(px(24.))
        .px(px(10.))
        .rounded(px(4.))
        .text_size(px(12.))
        .text_color(colors.text_muted)
        .hover(|style| style.bg(colors.element_hover))
        .when(selected, |item| {
            item.bg(colors.element_selected).text_color(colors.text)
        })
        .child(label)
}

pub(super) fn restart_banner(cx: &App) -> Div {
    h_flex()
        .justify_between()
        .p(px(12.))
        .rounded(px(10.))
        .bg(cx.theme().moon().accent_human_subtle)
        .child(ui_text::text!("Restart Moon to apply this change."))
        .child(
            Button::new("restart-now", ui_text::text!("Restart now"))
                .on_click(|_, _, cx| workspace::reload(cx)),
        )
}

pub fn cell(id: &str, _window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    if !SETTINGS_CELLS.iter().any(|cell| cell.0 == id) {
        return None;
    }
    let empty = id == "search-no-match";
    let colors = cx.theme().colors();
    let nav = v_flex()
        .w(px(240.))
        .h_full()
        .px(px(8.))
        .py(px(16.))
        .gap(px(2.))
        .bg(cx.theme().moon().surface_panel)
        .child(
            h_flex()
                .px(px(10.))
                .h(px(28.))
                .mb(px(10.))
                .rounded(px(6.))
                .gap(px(4.))
                .bg(cx.theme().moon().surface_sunken)
                .text_size(px(12.))
                .text_color(colors.text_placeholder)
                .child(
                    Icon::new(IconName::MagnifyingGlass)
                        .size(IconSize::Small)
                        .color(Color::Muted),
                )
                .child(if empty {
                    ui_text::text!("x")
                } else {
                    ui_text::text!("Search settings")
                }),
        )
        .when(!empty, |nav| {
            nav.children(PAGES.map(|title| nav_item(title, title == "Agents", cx)))
        });
    let row = |title: SharedString, description: SharedString, control: AnyElement, first, last| {
        card_row(
            h_flex()
                .justify_between()
                .gap(px(16.))
                .px(px(16.))
                .py(px(12.)),
            first,
            last,
            cx,
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(div().font_weight(FontWeight::MEDIUM).child(title))
                .child(
                    div()
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(colors.text_placeholder)
                        .child(description),
                ),
        )
        .child(control)
    };
    let choices = |labels: &[&'static str], active: usize| {
        segments(cx)
            .children(
                labels
                    .iter()
                    .enumerate()
                    .map(|(index, label)| segment(label, index == active, cx)),
            )
            .into_any_element()
    };
    let page = v_flex()
        .w(px(720.))
        .h_full()
        .px(px(48.))
        .py(px(32.))
        .gap(px(22.));
    let page = if empty {
        page.child(no_results("x"))
    } else {
        page.child(heading("Agents", cx))
            .when(id == "restart-banner", |page| {
                page.child(restart_banner(cx))
            })
            .child(
                v_flex()
                    .child(row(
                        ui_text::text!("Default agent"),
                        ui_text::text!("Used by ⌘I and the Moon Bar / prefix."),
                        choices(&["Claude Code", "Codex", "DeepSeek", "Grok"], 0),
                        true,
                        false,
                    ))
                    .child(row(
                        ui_text::text!("Ask before running commands"),
                        ui_text::text!("Agents show the command and wait for Allow."),
                        Switch::new("ask", ToggleState::Selected).into_any_element(),
                        false,
                        false,
                    ))
                    .child(row(
                        ui_text::text!("Send on Enter"),
                        ui_text::text!("↵ sends, ⇧↵ adds a line. Turn off to send with ⌘↵."),
                        Switch::new("send", ToggleState::Selected).into_any_element(),
                        false,
                        false,
                    ))
                    .child(row(
                        ui_text::text!("Sounds"),
                        ui_text::text!(
                            "Plays only when Moon is in the background or a run takes over 20s."
                        ),
                        choices(&["Off", "Agent only", "All"], 1),
                        false,
                        true,
                    )),
            )
            .child(row(
                ui_text::text!("Ghost text suggestions"),
                ui_text::text!("Inline completions in Harvest with a dotted underline."),
                Switch::new("ghost", ToggleState::Unselected).into_any_element(),
                true,
                true,
            ))
            .child(json_link(cx))
    };
    Some(
        h_flex()
            .size_full()
            .rounded(px(12.))
            .overflow_hidden()
            .bg(colors.editor_background)
            .text_color(colors.text)
            .text_size(px(13.))
            .line_height(px(20.))
            .child(nav)
            .child(page)
            .into_any_element(),
    )
}
