//! The Problems tab of the bottom dock in the Workspace controls card, shared by the live
//! [`crate::ProjectDiagnosticsEditor`] empty state and the card previews ([`cell`]).

use gpui::AnyElement;
use ui::{EmptyState, prelude::*};
use workspace::dock::{DockTab, DockTabTarget, dock_preview};

/// The Problems cells of the Workspace controls card: id, width, height.
pub const DOCK_PROBLEMS_CELLS: &[(&str, f32, f32)] = &[
    ("dock-problems", 440.0, 230.0),
    ("dock-problems-empty", 440.0, 230.0),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProblemSeverity {
    Error,
    Warning,
}

/// One problem: "⊗ cannot find value `delay` in this scope … client.rs 42:15".
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub severity: ProblemSeverity,
    pub message: SharedString,
    pub file_name: SharedString,
    pub line: u32,
    pub column: u32,
}

impl Problem {
    pub fn location(&self) -> String {
        format!("{} {}:{}", self.file_name, self.line, self.column)
    }
}

/// Errors first, then warnings; the order within a severity is kept.
pub fn group_by_severity(mut problems: Vec<Problem>) -> Vec<Problem> {
    problems.sort_by_key(|problem| problem.severity);
    problems
}

pub fn problem_row(index: usize, problem: &Problem, cx: &App) -> impl IntoElement {
    let status = cx.theme().status();
    let (glyph, color) = match problem.severity {
        ProblemSeverity::Error => ("⊗", status.error),
        ProblemSeverity::Warning => ("▲", status.warning),
    };
    h_flex()
        .id(("problem-row", index))
        .h(px(24.0))
        .w_full()
        .gap(px(8.0))
        .text_size(px(12.0))
        .cursor_pointer()
        .child(div().flex_none().text_color(color).child(glyph))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_color(cx.theme().colors().text)
                .child(problem.message.clone()),
        )
        .child(div().flex_1())
        .child(
            div()
                .flex_none()
                .text_size(px(11.0))
                .text_color(cx.theme().colors().text_placeholder)
                .child(problem.location()),
        )
}

/// Empty state #7.
pub fn problems_empty_state() -> EmptyState {
    EmptyState::new(ui_text::text!(id = "empty.problems.title", "Clear sky."))
        .compact()
        .subtitle(ui_text::text!("No problems in open files."))
}

fn dock_tabs(problems: usize) -> Vec<DockTab> {
    vec![
        DockTab {
            label: SharedString::new_static("Terminal"),
            target: DockTabTarget::Panel(0),
            active: false,
        },
        DockTab {
            label: SharedString::from(format!("Problems · {problems}")),
            target: DockTabTarget::Problems,
            active: true,
        },
        DockTab {
            label: SharedString::new_static("Output"),
            target: DockTabTarget::Output,
            active: false,
        },
    ]
}

fn sample_problems() -> Vec<Problem> {
    let problem =
        |severity, message: &'static str, file_name: &'static str, line, column| Problem {
            severity,
            message: SharedString::new_static(message),
            file_name: SharedString::new_static(file_name),
            line,
            column,
        };
    vec![
        problem(
            ProblemSeverity::Warning,
            "unused import `Duration`",
            "retry.rs",
            3,
            5,
        ),
        problem(
            ProblemSeverity::Error,
            "cannot find value `delay` in this scope",
            "client.rs",
            42,
            15,
        ),
        problem(
            ProblemSeverity::Warning,
            "field is never read",
            "policy.rs",
            18,
            5,
        ),
    ]
}

/// A preview cell of the Workspace controls card.
pub fn cell(id: &str, _window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let element = match id {
        "dock-problems" => {
            let problems = group_by_severity(sample_problems());
            dock_preview(
                dock_tabs(problems.len()),
                None,
                v_flex().px(px(12.0)).py(px(10.0)).children(
                    problems
                        .iter()
                        .enumerate()
                        .map(|(index, problem)| problem_row(index, problem, cx)),
                ),
                cx,
            )
        }
        "dock-problems-empty" => dock_preview(dock_tabs(3), None, problems_empty_state(), cx),
        _ => return None,
    };
    Some(
        element
            .rounded(px(8.0))
            .overflow_hidden()
            .border_1()
            .border_color(cx.theme().colors().border_variant)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_come_before_warnings() {
        let grouped = group_by_severity(sample_problems());
        let severities: Vec<_> = grouped.iter().map(|problem| problem.severity).collect();
        assert_eq!(
            severities,
            vec![
                ProblemSeverity::Error,
                ProblemSeverity::Warning,
                ProblemSeverity::Warning
            ]
        );
        assert_eq!(grouped[1].file_name.as_ref(), "retry.rs");
        assert_eq!(grouped[0].location(), "client.rs 42:15");
    }
}
