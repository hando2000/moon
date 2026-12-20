//! The bottom dock terminal and output parts of the Workspace controls card, shared by the live
//! terminal views and the card previews ([`cell`]).

use std::rc::Rc;

use gpui::{AnyElement, ClickEvent, FontWeight};
use ui::{EmptyState, Kbd, LinkText, prelude::*};
use workspace::dock::{DockTab, DockTabTarget, dock_preview};

pub type DockClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// The dock cells of the Workspace controls card drawn by this crate: id, width, height.
pub const DOCK_TERMINAL_CELLS: &[(&str, f32, f32)] = &[
    ("dock-terminal-running", 440.0, 230.0),
    ("dock-terminal-error", 440.0, 230.0),
    ("dock-terminal-none", 440.0, 230.0),
    ("dock-output", 440.0, 230.0),
];

/// "zsh ⌄ 2": the shell picker shown when more than one terminal shares the dock tab.
pub fn shell_picker_label(command: &str, terminal_count: usize) -> Option<SharedString> {
    let command = command.trim();
    (terminal_count > 1 && !command.is_empty())
        .then(|| SharedString::from(format!("{command} ⌄ {terminal_count}")))
}

pub fn exit_message(code: i32) -> SharedString {
    ui_text::text!("Process exited with code {code}", code = code)
}

/// "⊗ Process exited with code 101 · Rerun · ⊚ Ask agent to fix". It stays until the terminal is
/// closed by hand; the agent offer is Harvest text, never a button.
pub fn exit_status_line(
    code: i32,
    on_rerun: Option<DockClickHandler>,
    on_ask_agent: Option<DockClickHandler>,
    cx: &App,
) -> impl IntoElement {
    let error = cx.theme().status().error;
    h_flex()
        .gap(px(6.0))
        .text_size(px(12.0))
        .line_height(px(18.0))
        .text_color(error)
        .child(
            Icon::new(IconName::XCircle)
                .size(IconSize::Custom(rems_from_px(px(12.0))))
                .color(Color::Custom(error)),
        )
        .child(format!("{} ·", exit_message(code)))
        .when_some(on_rerun, |this, handler| {
            this.child(
                LinkText::new("terminal-exit-rerun", ui_text::text!("Rerun"))
                    .on_click(move |event, window, cx| handler(event, window, cx)),
            )
        })
        .child(
            LinkText::new(
                "terminal-exit-ask-agent",
                ui_text::text!("⊚ Ask agent to fix"),
            )
            .color(cx.theme().moon().accent_agent_text)
            .when_some(on_ask_agent, |this, handler| {
                this.on_click(move |event, window, cx| handler(event, window, cx))
            }),
        )
}

/// Empty state #6: the dock has no terminal.
pub fn no_terminals_state(
    project_name: Option<&str>,
    keys: Option<AnyElement>,
    on_new_terminal: Option<DockClickHandler>,
) -> EmptyState {
    let sentence = match project_name {
        Some(project_name) => ui_text::text!("Start a shell in {project}.", project = project_name),
        None => ui_text::text!("Start a shell."),
    };
    EmptyState::new(ui_text::text!("No terminals open"))
        .compact()
        .subtitle_element(h_flex().gap(px(4.0)).child(sentence).children(keys))
        .action(
            Button::new("dock-new-terminal", ui_text::text!("New terminal"))
                .style(ButtonStyle::Secondary)
                .size(ButtonSize::Small)
                .label_size(LabelSize::Small)
                .when_some(on_new_terminal, |this, handler| {
                    this.on_click(move |event, window, cx| handler(event, window, cx))
                }),
        )
}

/// Fixed terminal or log text for previews: mono 12/18.
fn transcript(lines: Vec<AnyElement>, cx: &App) -> Div {
    v_flex()
        .font_buffer(cx)
        .text_size(px(12.0))
        .line_height(px(18.0))
        .text_color(cx.theme().colors().text_muted)
        .children(lines)
}

fn prompt_line(command: &'static str, cx: &App) -> AnyElement {
    h_flex()
        .gap(px(6.0))
        .child("~/moon-core")
        .child(div().text_color(cx.theme().moon().accent_human).child("❯"))
        .child(command)
        .into_any_element()
}

fn plain_line(text: &'static str) -> AnyElement {
    div().child(text).into_any_element()
}

pub fn dock_tabs(active: DockTabTarget, problems: usize) -> Vec<DockTab> {
    vec![
        DockTab {
            label: SharedString::new_static("Terminal"),
            target: DockTabTarget::Panel(0),
            active: active == DockTabTarget::Panel(0),
        },
        DockTab {
            label: if problems > 0 {
                SharedString::from(format!("Problems · {problems}"))
            } else {
                SharedString::new_static("Problems")
            },
            target: DockTabTarget::Problems,
            active: active == DockTabTarget::Problems,
        },
        DockTab {
            label: SharedString::new_static("Output"),
            target: DockTabTarget::Output,
            active: active == DockTabTarget::Output,
        },
    ]
}

fn well(content: impl IntoElement) -> Div {
    div().size_full().px(px(12.0)).py(px(10.0)).child(content)
}

/// A preview cell of the Workspace controls card, drawn with the same parts as the live dock.
pub fn cell(id: &str, _window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let terminal_tab = DockTabTarget::Panel(0);
    let element = match id {
        "dock-terminal-running" => {
            let success = cx.theme().status().success;
            let lines = vec![
                prompt_line("cargo test -p client", cx),
                plain_line("   Compiling client v0.1.0"),
                plain_line("    Finished test [unoptimized] in 4.21s"),
                h_flex()
                    .gap(px(6.0))
                    .child(div().text_color(success).child("test result: ok."))
                    .child("12 passed")
                    .into_any_element(),
            ];
            dock_preview(
                dock_tabs(terminal_tab, 3),
                shell_picker_label("zsh", 2),
                well(transcript(lines, cx)),
                cx,
            )
        }
        "dock-terminal-error" => {
            let error = cx.theme().status().error;
            let lines = vec![
                prompt_line("cargo build", cx),
                h_flex()
                    .child(div().text_color(error).child("error[E0425]"))
                    .child(": cannot find value `delay`")
                    .into_any_element(),
            ];
            dock_preview(
                dock_tabs(terminal_tab, 3),
                None,
                well(
                    v_flex()
                        .gap(px(10.0))
                        .child(transcript(lines, cx))
                        .child(exit_status_line(101, Some(Rc::new(|_, _, _| {})), None, cx)),
                ),
                cx,
            )
        }
        "dock-terminal-none" => dock_preview(
            dock_tabs(terminal_tab, 3),
            None,
            no_terminals_state(
                Some("moon-core"),
                Some(Kbd::new("⌃⇧`").into_any_element()),
                None,
            ),
            cx,
        ),
        "dock-output" => dock_preview(
            dock_tabs(DockTabTarget::Output, 3),
            Some(SharedString::new_static("rust-analyzer ⌄")),
            well(
                transcript(
                    vec![
                        plain_line("[rust-analyzer] indexing 1204/1204"),
                        plain_line("[rust-analyzer] ready"),
                    ],
                    cx,
                )
                .text_color(cx.theme().colors().text_placeholder),
            ),
            cx,
        ),
        _ => return None,
    };
    Some(
        element
            .rounded(px(8.0))
            .overflow_hidden()
            .border_1()
            .border_color(cx.theme().colors().border_variant)
            .font_weight(FontWeight::NORMAL)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_picker_appears_with_several_terminals() {
        assert_eq!(shell_picker_label("zsh", 2).as_deref(), Some("zsh ⌄ 2"));
        assert_eq!(shell_picker_label("zsh", 1), None);
        assert_eq!(shell_picker_label(" ", 3), None);
    }

    #[test]
    fn exit_message_names_the_code() {
        assert_eq!(exit_message(101).as_ref(), "Process exited with code 101");
    }
}
