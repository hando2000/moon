use agent_changes::OverlayNote;
use gpui::{
    AnyElement, Context, FontWeight, Hsla, IntoElement, ParentElement as _, PathBuilder, Pixels,
    Render, Role, SharedString, Stateful, Toggled, Window, canvas, div, point, px, size,
};
use menu::{Cancel, Confirm, SelectNext, SelectPrevious};
use ui::{Button, ButtonSize, ButtonStyle, prelude::*};
use util::ResultExt as _;

use crate::{
    graph::{
        self, Edge, Group, Layer, MAX_DEPTH, NODE_WIDTH, Node, Placed, PlacedNode, Relation, Scene,
    },
    graph_view::{CodeGraph, FocusState, NotesState, server_is_ready},
    relations::{Focus, History, ServerState},
};

pub(crate) const FILTERS_WIDTH: f32 = 240.0;
pub(crate) const INSPECTOR_WIDTH: f32 = 300.0;
const MAX_LISTED: usize = 6;

#[derive(Clone, Copy)]
enum LineStyle {
    Solid,
    Dashed,
    Dotted,
}

fn line_style(relation: Relation) -> LineStyle {
    match relation {
        Relation::CandidateTests => LineStyle::Dashed,
        Relation::ChangesWith => LineStyle::Dotted,
        _ => LineStyle::Solid,
    }
}

/// Only the person's own decision has a color.
fn line_color(relation: Relation, cx: &App) -> Hsla {
    match relation {
        Relation::RejectedByYou => cx.theme().moon().accent_human,
        _ => cx.theme().colors().text_placeholder.opacity(0.7),
    }
}

fn relation_name(relation: Relation) -> SharedString {
    match relation {
        Relation::Calls => ui_text::text!("calls"),
        Relation::Implements => ui_text::text!("implements"),
        Relation::References => ui_text::text!("references"),
        Relation::CandidateTests => ui_text::text!("candidate tests"),
        Relation::ChangesWith => ui_text::text!("changes with"),
        Relation::RejectedByYou => ui_text::text!("rejected by you"),
        Relation::Imports => ui_text::text!("imports"),
    }
}

fn line_label(relation: Relation) -> SharedString {
    match relation {
        Relation::CandidateTests => ui_text::text!("candidate test"),
        relation => relation_name(relation),
    }
}

fn more_label(group: Group, count: usize) -> SharedString {
    match group {
        Group::Callers => ui_text::text!("{count} more callers", count = count),
        Group::Callees => ui_text::text!("{count} more calls", count = count),
        Group::References => ui_text::text!("{count} more references", count = count),
        Group::Imports => ui_text::text!("{count} more imports", count = count),
        Group::Implements => ui_text::text!("{count} more implementations", count = count),
        _ => ui_text::text!("{count} more files", count = count),
    }
}

fn paint_line(
    relation: Relation,
    from: gpui::Point<Pixels>,
    to: gpui::Point<Pixels>,
    color: Hsla,
    window: &mut Window,
) {
    let mut line = PathBuilder::stroke(px(1.2));
    line = match line_style(relation) {
        LineStyle::Solid => line,
        LineStyle::Dashed => line.dash_array(&[px(5.0), px(4.0)]),
        LineStyle::Dotted => line.dash_array(&[px(1.5), px(4.0)]),
    };
    line.move_to(from);
    line.line_to(to);
    if let Some(path) = line.build().log_err() {
        window.paint_path(path, color);
    }
}

fn heading(text: SharedString, cx: &App) -> Div {
    div()
        .text_size(px(11.0))
        .line_height(px(16.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(cx.theme().colors().text_placeholder)
        .child(text)
}

fn hint(text: SharedString, cx: &App) -> Div {
    div()
        .text_size(px(11.0))
        .line_height(px(16.0))
        .text_color(cx.theme().colors().text_placeholder)
        .child(text)
}

fn mono_hint(text: SharedString, cx: &App) -> Div {
    hint(text, cx).font_buffer(cx).flex_none()
}

fn check_row(id: SharedString, label: SharedString, on: bool, cx: &App) -> Stateful<Div> {
    let colors = cx.theme().colors();
    let hover = colors.ghost_element_hover;
    h_flex()
        .id(id)
        .role(Role::CheckBox)
        .aria_label(label)
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .tab_index(0isize)
        .h(px(24.0))
        .w_full()
        .gap(px(8.0))
        .rounded(px(4.0))
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .text_size(px(12.0))
        .text_color(colors.text)
        .child(
            h_flex()
                .flex_none()
                .size(px(14.0))
                .justify_center()
                .rounded(px(3.0))
                .border_1()
                .border_color(cx.theme().moon().border_control)
                .when(on, |checkbox| {
                    checkbox
                        .bg(colors.element_selected)
                        .child(Icon::new(IconName::Check).size(IconSize::XSmall))
                }),
        )
}

fn key_value(key: SharedString, value: SharedString, cx: &App) -> Div {
    h_flex()
        .justify_between()
        .gap(px(8.0))
        .text_size(px(12.0))
        .line_height(px(20.0))
        .text_color(cx.theme().colors().text_muted)
        .child(div().min_w_0().truncate().child(key))
        .child(
            div()
                .flex_none()
                .max_w(px(170.0))
                .truncate()
                .font_buffer(cx)
                .text_size(px(11.0))
                .text_color(cx.theme().colors().text)
                .child(value),
        )
}

fn short_date(seconds: i64) -> SharedString {
    let Ok(date) = time::OffsetDateTime::from_unix_timestamp(seconds) else {
        return SharedString::default();
    };
    let offset = time::UtcOffset::current_local_offset().unwrap_or(time::UtcOffset::UTC);
    let date = date.to_offset(offset).date();
    let month: String = date.month().to_string().chars().take(3).collect();
    format!("{} {month}", date.day()).into()
}

/// "Rejected by you · turn 3 · 12 Dec"
fn note_source(note: &OverlayNote) -> SharedString {
    let source = if CodeGraph::rejected(note) {
        ui_text::text!("Rejected by you")
    } else {
        ui_text::text!("Written by you")
    };
    let date = short_date(note.created_at);
    match note.turn_no {
        Some(turn) => ui_text::text!(
            "{source} · turn {turn} · {date}",
            source = source,
            turn = turn,
            date = date
        ),
        None => format!("{source} · {date}").into(),
    }
}

impl CodeGraph {
    fn filters_column(&self, edges: &[Edge], window: &Window, cx: &mut Context<Self>) -> Div {
        let colors = cx.theme().colors();
        let searching = self.searching(window, cx);
        let column = v_flex()
            .flex_none()
            .w(px(FILTERS_WIDTH))
            .h_full()
            .p(px(12.0))
            .gap(px(16.0))
            .bg(cx.theme().moon().surface_panel)
            .border_r_1()
            .border_color(colors.border_variant)
            .child(
                h_flex()
                    .flex_none()
                    .h(px(28.0))
                    .px(px(10.0))
                    .gap(px(6.0))
                    .rounded(px(6.0))
                    .bg(cx.theme().moon().surface_sunken)
                    .border_1()
                    .border_color(if searching {
                        colors.border_focused
                    } else {
                        cx.theme().moon().surface_sunken
                    })
                    .child(
                        Icon::new(IconName::MagnifyingGlass)
                            .size(IconSize::XSmall)
                            .color(Color::Placeholder),
                    )
                    .child(div().flex_1().min_w_0().child(self.search.clone())),
            );
        if self.results.is_some() {
            return column.child(self.search_results(cx));
        }
        if self.focused().is_none() {
            return column;
        }
        let relations = Relation::ALL.into_iter().map(|relation| {
            let name = relation_name(relation);
            let on = !self.filters.hidden_relations.contains(&relation);
            let count = graph::count(edges, relation, self.filters.depth);
            check_row(
                format!("code-graph-relation-{relation:?}").into(),
                name.clone(),
                on,
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_relation(relation, cx)))
            .child(
                canvas(|_, _, _| {}, {
                    let color = line_color(relation, cx);
                    move |bounds, _, window, _| {
                        let y = bounds.center().y;
                        paint_line(
                            relation,
                            point(bounds.left(), y),
                            point(bounds.right(), y),
                            color,
                            window,
                        );
                    }
                })
                .flex_none()
                .w(px(16.0))
                .h(px(2.0)),
            )
            .child(div().flex_1().child(name))
            .child(mono_hint(count.to_string().into(), cx))
            .into_any_element()
        });
        let layers = [
            (
                Layer::Structure,
                ui_text::text!("Structure"),
                self.structure_status(),
            ),
            (
                Layer::Decisions,
                ui_text::text!("Your decisions"),
                self.notes_status(),
            ),
            (
                Layer::History,
                ui_text::text!("History"),
                self.history_status(),
            ),
        ]
        .into_iter()
        .map(|(layer, name, status)| {
            let on = !self.filters.hidden_layers.contains(&layer);
            check_row(
                format!("code-graph-layer-{layer:?}").into(),
                name.clone(),
                on,
                cx,
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_layer(layer, cx)))
            .child(div().flex_1().child(name))
            .child(mono_hint(status, cx))
        });
        column
            .child(
                v_flex()
                    .gap(px(2.0))
                    .child(heading(ui_text::text!("Layers"), cx))
                    .children(layers),
            )
            .child(
                v_flex()
                    .gap(px(2.0))
                    .child(heading(ui_text::text!("Relations"), cx))
                    .children(relations),
            )
            .child(self.depth_control(cx))
            .child(div().flex_1())
            .child(hint(
                ui_text::text!(
                    "Structure is read live from the language server. Nothing here is a stored index of your code."
                ),
                cx,
            ))
    }

    fn depth_control(&self, cx: &mut Context<Self>) -> Div {
        let colors = cx.theme().colors();
        let choices = (1..=MAX_DEPTH).map(|depth| {
            let label = if depth == 1 {
                ui_text::text!("1 hop")
            } else {
                ui_text::text!("{depth} hops", depth = depth)
            };
            let on = self.filters.depth == depth;
            div()
                .id(("code-graph-depth", depth as usize))
                .role(Role::RadioButton)
                .aria_label(label.clone())
                .aria_selected(on)
                .tab_index(0isize)
                .px(px(10.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .text_color(if on { colors.text } else { colors.text_muted })
                .when(on, |choice| choice.bg(colors.element_hover))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| this.set_depth(depth, cx)))
        });
        v_flex()
            .gap(px(6.0))
            .items_start()
            .child(heading(ui_text::text!("Depth"), cx))
            .child(
                h_flex()
                    .id("code-graph-depth")
                    .role(Role::RadioGroup)
                    .aria_label(ui_text::text!("Depth"))
                    .p(px(2.0))
                    .rounded(px(6.0))
                    .bg(cx.theme().moon().surface_sunken)
                    .text_size(px(11.0))
                    .children(choices),
            )
    }

    fn structure_status(&self) -> SharedString {
        match &self.structure {
            None => ui_text::text!("reading"),
            Some(structure) => match structure.server {
                ServerState::Missing => ui_text::text!("no server"),
                ServerState::Starting(_) => ui_text::text!("starting"),
                ServerState::Working(_) => ui_text::text!("reading"),
                ServerState::Ready(_) => ui_text::text!("live"),
            },
        }
    }

    fn notes_status(&self) -> SharedString {
        match &self.notes {
            NotesState::Loading => ui_text::text!("reading"),
            NotesState::Unavailable => ui_text::text!("unavailable"),
            NotesState::Read(notes) => match notes.project {
                0 => ui_text::text!("no notes"),
                1 => ui_text::text!("1 note"),
                count => ui_text::text!("{count} notes", count = count),
            },
        }
    }

    fn history_status(&self) -> SharedString {
        match &self.history {
            None => ui_text::text!("reading"),
            Some(History::NoRepository) => ui_text::text!("no Git"),
            Some(History::Failed(_)) => ui_text::text!("unavailable"),
            Some(History::Read { commits: 1, .. }) => ui_text::text!("1 commit"),
            Some(History::Read { commits, .. }) => {
                ui_text::text!("{count} commits", count = commits)
            }
        }
    }

    fn search_results(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        let results = self.results.as_deref().unwrap_or_default();
        if results.is_empty() {
            return hint(ui_text::text!("No symbol matches."), cx).into_any_element();
        }
        v_flex()
            .id("code-graph-results")
            .role(Role::ListBox)
            .aria_label(ui_text::text!("Matching symbols"))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(2.0))
            .children(results.iter().enumerate().map(|(index, hit)| {
                let selected = index == self.selected_result;
                let target = hit.target.clone();
                let hover = colors.ghost_element_hover;
                h_flex()
                    .id(("code-graph-result", index))
                    .role(Role::ListBoxOption)
                    .aria_label(format!("{}, {}", hit.label, hit.detail))
                    .aria_selected(selected)
                    .flex_none()
                    .h(px(26.0))
                    .px(px(8.0))
                    .gap(px(8.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .when(selected, |row| row.bg(colors.ghost_element_selected))
                    .when(!selected, |row| row.hover(move |style| style.bg(hover)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_buffer(cx)
                            .text_size(px(12.0))
                            .child(hit.label.clone()),
                    )
                    .child(hint(hit.detail.clone(), cx).max_w(px(90.0)).truncate())
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.focus_target(target.clone(), window, cx)
                    }))
            }))
            .into_any_element()
    }

    /// Why the canvas may show less than there is.
    fn notice(&self) -> Option<SharedString> {
        let focus = self.focused()?;
        if focus.symbol.is_none() {
            return Some(ui_text::text!(
                "This shows a whole file. Callers and references are read for one symbol at a time."
            ));
        }
        let structure = self.structure.as_ref()?;
        Some(match (&structure.server, &structure.problem) {
            (ServerState::Missing, _) => ui_text::text!(
                "No language server runs for this file, so callers, references and implementations aren't known. Your notes, history and tests matched by name still show."
            ),
            (ServerState::Starting(name), _) => ui_text::text!(
                "{name} is starting. Callers and references show once it is ready.",
                name = name
            ),
            (ServerState::Working(name), _) => ui_text::text!(
                "{name} is still reading the project, so relations may be missing.",
                name = name
            ),
            (ServerState::Ready(name), Some(problem)) => ui_text::text!(
                "{name} couldn't answer everything: {problem}",
                name = name,
                problem = problem
            ),
            (ServerState::Ready(_), None) if structure.unread_references > 0 => ui_text::text!(
                "{count} more references aren't read.",
                count = structure.unread_references
            ),
            (ServerState::Ready(_), None) => return None,
        })
    }

    fn header(&self, focus: &Focus, scene: &Scene, cx: &App) -> Div {
        let colors = cx.theme().colors();
        let folder = focus
            .path
            .path
            .parent()
            .and_then(|parent| parent.file_name())
            .map(str::to_owned)
            .or_else(|| {
                let root = focus.project_root.file_name()?;
                Some(root.to_string_lossy().into_owned())
            })
            .unwrap_or_default();
        let shown = if self.structure.is_none() || self.history.is_none() {
            ui_text::text!("Reading…")
        } else {
            ui_text::text!(
                "{shown} of {total} relations shown",
                shown = scene.shown,
                total = scene.total
            )
        };
        let title = div()
            .min_w_0()
            .truncate()
            .font_buffer(cx)
            .font_weight(FontWeight::MEDIUM)
            .text_color(colors.text)
            .child(focus.title());
        h_flex()
            .flex_none()
            .h(px(44.0))
            .px(px(16.0))
            .gap(px(8.0))
            .border_b_1()
            .border_color(colors.border_variant)
            .text_size(px(12.0))
            .text_color(colors.text_muted)
            .child(div().flex_none().child(folder))
            .child("›")
            .when(focus.symbol.is_some(), |header| {
                header
                    .child(div().flex_none().child(focus.file_name()))
                    .child("›")
            })
            .child(title)
            .child(div().flex_1())
            .child(div().flex_none().child(shown))
    }

    fn node_chip(
        &self,
        id: SharedString,
        node: &Node,
        relation: Relation,
        cx: &App,
    ) -> Stateful<Div> {
        let colors = cx.theme().colors();
        let mine = relation == Relation::RejectedByYou;
        h_flex()
            .id(id)
            .aria_label(node.label.clone())
            .h(px(28.0))
            .max_w_full()
            .px(px(10.0))
            .gap(px(6.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(if mine {
                cx.theme().moon().accent_human
            } else {
                colors.border
            })
            .bg(cx.theme().moon().surface_panel)
            .text_size(px(12.0))
            .text_color(colors.text)
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(!mine, |label| label.font_buffer(cx))
                    .child(node.label.clone()),
            )
            .children(node.kind.clone().map(|kind| kind_label(kind, cx)))
    }

    fn placed_node(
        &self,
        edges: &[Edge],
        placed: &PlacedNode,
        index: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let colors = cx.theme().colors();
        let hover = colors.element_hover;
        let id = SharedString::from(format!("code-graph-node-{index}"));
        let chip = match &placed.content {
            Placed::Edge(edge) => {
                let Some(edge) = edges.get(*edge) else {
                    return div().into_any_element();
                };
                let chip = self.node_chip(id, &edge.node, edge.group.relation(), cx);
                match edge.node.target.clone() {
                    Some(target) => chip
                        .role(Role::Button)
                        .tab_index(0isize)
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.focus_target(target.clone(), window, cx)
                        })),
                    None => chip,
                }
            }
            Placed::More {
                group,
                hidden,
                can_expand,
            } => {
                let group = *group;
                let chip = h_flex()
                    .id(id)
                    .h(px(28.0))
                    .px(px(10.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(colors.border_variant)
                    .bg(cx.theme().moon().surface_panel)
                    .text_size(px(12.0))
                    .text_color(colors.text_muted)
                    .child(more_label(group, *hidden));
                if *can_expand {
                    chip.role(Role::Button)
                        .tab_index(0isize)
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .on_click(cx.listener(move |this, _, _, cx| this.expand(group, cx)))
                } else {
                    chip
                }
            }
        };
        placed_at(placed.x, placed.y, 28.0)
            .child(chip)
            .into_any_element()
    }

    fn canvas(
        &mut self,
        focus: &Focus,
        edges: &[Edge],
        scene: &Scene,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let editor_background = cx.theme().colors().editor_background;
        let viewport = self.scroll.bounds().size;
        let slack = size(
            (f32::from(viewport.width) - scene.width).max(0.0) / 2.0,
            (f32::from(viewport.height) - scene.height).max(0.0) / 2.0,
        );
        if self.center_pending && viewport.width > px(0.0) {
            self.center_pending = self.structure.is_none();
            self.scroll.set_offset(point(
                (viewport.width - px(scene.width)).min(px(0.0)) / 2.0,
                (viewport.height - px(scene.height)).min(px(0.0)) / 2.0,
            ));
        }
        let lines: Vec<_> = scene
            .nodes
            .iter()
            .map(|node| {
                let relation = node.group.relation();
                (
                    relation,
                    point(px(node.from.0), px(node.from.1)),
                    point(px(node.x), px(node.y)),
                    line_color(relation, cx),
                )
            })
            .collect();
        let focus_width = chip_width(&focus.title(), &focus.kind());
        let labels: Vec<_> = scene
            .nodes
            .iter()
            .filter(|node| node.labeled)
            .map(|node| {
                let node_width = match &node.content {
                    Placed::Edge(edge) => edges
                        .get(*edge)
                        .map_or(0.0, |edge| chip_width(&edge.node.label, &edge.node.kind)),
                    Placed::More { .. } => 0.0,
                };
                // Halfway between the chips rather than their centers, or a wide one covers it.
                let distance = (node.x - node.from.0).abs();
                let along = if distance > 0.0 {
                    ((distance + (focus_width - node_width) / 2.0) / 2.0 / distance).clamp(0.3, 0.7)
                } else {
                    0.5
                };
                placed_at(
                    node.from.0 + (node.x - node.from.0) * along,
                    node.from.1 + (node.y - node.from.1) * along,
                    14.0,
                )
                .child(
                    div()
                        .px(px(4.0))
                        .bg(editor_background)
                        .text_size(px(10.0))
                        .line_height(px(14.0))
                        .text_color(cx.theme().colors().text_placeholder)
                        .child(line_label(node.group.relation())),
                )
            })
            .collect();
        let nodes: Vec<_> = scene
            .nodes
            .iter()
            .enumerate()
            .map(|(index, placed)| self.placed_node(edges, placed, index, cx))
            .collect();
        let middle = placed_at(scene.focus.0, scene.focus.1, 38.0).child(
            h_flex()
                .h(px(38.0))
                .max_w_full()
                .px(px(10.0))
                .gap(px(6.0))
                .rounded(px(8.0))
                .border_2()
                .border_color(cx.theme().colors().border_focused)
                .bg(cx.theme().moon().surface_elevated)
                .font_weight(FontWeight::MEDIUM)
                .text_size(px(12.0))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_buffer(cx)
                        .child(focus.title()),
                )
                .children(focus.kind().map(|kind| kind_label(kind, cx))),
        );
        let is_read = self.structure.is_some() && self.history.is_some();
        let nothing = (is_read && scene.nodes.is_empty()).then(|| {
            let text = if scene.total == 0 {
                ui_text::text!("Nothing related was found.")
            } else {
                ui_text::text!("The filters hide everything around this symbol.")
            };
            placed_at(scene.focus.0, scene.focus.1 + 40.0, 16.0)
                .child(hint(text, cx).whitespace_nowrap())
        });
        let this = cx.weak_entity();
        div()
            .on_children_prepainted({
                let scroll = self.scroll.clone();
                let measured = self.viewport;
                move |_, window, _| {
                    // The size is known only now, and the layout depends on it.
                    let viewport = scroll.bounds().size;
                    if viewport != measured {
                        let this = this.clone();
                        window.on_next_frame(move |_, cx| {
                            this.update(cx, |this, cx| {
                                this.viewport = viewport;
                                this.center_pending = true;
                                cx.notify();
                            })
                            .log_err();
                        });
                    }
                }
            })
            .id("code-graph-canvas")
            .flex_1()
            .min_h_0()
            .overflow_scroll()
            .track_scroll(&self.scroll)
            .child(
                div()
                    .relative()
                    .flex_none()
                    .min_w_full()
                    .min_h_full()
                    .w(px(scene.width))
                    .h(px(scene.height))
                    .child(
                        div()
                            .absolute()
                            .left(px(slack.width))
                            .top(px(slack.height))
                            .w(px(scene.width))
                            .h(px(scene.height))
                            .child(
                                canvas(
                                    |_, _, _| {},
                                    move |bounds, _, window, _| {
                                        for (relation, from, to, color) in lines {
                                            paint_line(
                                                relation,
                                                bounds.origin + from,
                                                bounds.origin + to,
                                                color,
                                                window,
                                            );
                                        }
                                    },
                                )
                                .absolute()
                                .size_full(),
                            )
                            .children(labels)
                            .children(nodes)
                            .child(middle)
                            .children(nothing),
                    ),
            )
            .into_any_element()
    }

    fn message(&self, title: SharedString, detail: Option<SharedString>, cx: &App) -> Div {
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(6.0))
            .p(px(24.0))
            .child(
                div()
                    .text_size(px(13.0))
                    .font_weight(FontWeight::MEDIUM)
                    .child(title),
            )
            .children(detail.map(|detail| {
                div()
                    .max_w(px(360.0))
                    .text_center()
                    .text_size(px(12.0))
                    .line_height(px(18.0))
                    .text_color(cx.theme().colors().text_muted)
                    .child(detail)
            }))
    }

    fn footer(&self, cx: &App) -> Div {
        let find = if cfg!(target_os = "macos") {
            ui_text::text!("⌘F find")
        } else {
            ui_text::text!("Ctrl+F find")
        };
        h_flex()
            .flex_none()
            .h(px(32.0))
            .px(px(16.0))
            .gap(px(16.0))
            .border_t_1()
            .border_color(cx.theme().colors().border_variant)
            .child(hint(ui_text::text!("Click to focus"), cx))
            .child(hint(ui_text::text!("↵ open definition"), cx))
            .child(hint(find, cx))
            .child(hint(ui_text::text!("− / + depth"), cx))
    }

    fn note_card(&self, note: &OverlayNote, orphaned: bool, cx: &mut Context<Self>) -> Div {
        let colors = cx.theme().colors();
        let id = note.id;
        let stale = if orphaned {
            Some(ui_text::text!(
                "Old: {symbol} is no longer in this file.",
                symbol = note.symbol_path
            ))
        } else if note.stale {
            Some(ui_text::text!("Old: the file changed a lot since."))
        } else {
            None
        };
        v_flex()
            .gap(px(4.0))
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(6.0))
            .bg(cx.theme().moon().surface_sunken)
            .text_size(px(12.0))
            .line_height(px(18.0))
            .child(
                div()
                    .text_color(if stale.is_some() {
                        colors.text_muted
                    } else {
                        colors.text
                    })
                    .child(format!("\"{}\"", note.body)),
            )
            .children(stale.map(|stale| div().text_color(cx.theme().status().warning).child(stale)))
            .child(
                h_flex()
                    .justify_between()
                    .gap(px(8.0))
                    .text_color(colors.text_placeholder)
                    .child(div().min_w_0().truncate().child(note_source(note)))
                    .child(
                        Button::new(("code-graph-forget", id.0 as u64), ui_text::text!("Forget"))
                            .style(ButtonStyle::Subtle)
                            .size(ButtonSize::Small)
                            .label_size(LabelSize::Small)
                            .color(Color::Muted)
                            .tab_index(0isize)
                            .on_click(cx.listener(move |this, _, _, cx| this.forget_note(id, cx))),
                    ),
            )
    }

    fn decisions(&self, cx: &mut Context<Self>) -> Div {
        let section = v_flex()
            .gap(px(6.0))
            .child(heading(ui_text::text!("Your decisions"), cx));
        let notes = match &self.notes {
            NotesState::Loading => return section.child(hint(ui_text::text!("Reading…"), cx)),
            NotesState::Unavailable => {
                return section.child(hint(ui_text::text!("Your notes can't be read."), cx));
            }
            NotesState::Read(notes) => notes,
        };
        let section = section.children(
            self.note_error
                .clone()
                .map(|error| hint(error, cx).text_color(cx.theme().status().error)),
        );
        let orphaned = notes
            .orphaned
            .iter()
            .take(MAX_LISTED)
            .map(|note| self.note_card(note, true, cx))
            .collect::<Vec<_>>();
        if notes.here.is_empty() {
            return section
                .child(hint(
                    ui_text::text!(
                        "No notes. When you reject a change in Review, you can say why, and it shows here."
                    ),
                    cx,
                ))
                .children(orphaned);
        }
        let cards = notes
            .here
            .iter()
            .map(|note| self.note_card(note, false, cx))
            .collect::<Vec<_>>();
        let sent = if notes.here.iter().all(|note| note.stale) {
            ui_text::text!("Agents don't see old notes.")
        } else if self.notes_are_sent(cx) {
            ui_text::text!("DeepSeek sees this note when it reads this symbol by name.")
        } else {
            ui_text::text!(
                "Agents don't see this note when they read this symbol. To show it to DeepSeek, turn on \"Read by symbol\" and \"Your reject notes\" in Settings."
            )
        };
        section
            .children(cards)
            .child(hint(sent, cx))
            .children(orphaned)
    }

    fn structure_rows(&self, edges: &[Edge], cx: &App) -> Option<Div> {
        let structure = self.structure.as_ref()?;
        let symbol = self.focused()?.symbol.as_ref()?;
        let implements_label = if matches!(symbol.kind, Some("trait" | "interface")) {
            ui_text::text!("Implemented by")
        } else {
            ui_text::text!("Implements")
        };
        if !server_is_ready(structure) {
            return None;
        }
        let near = |group: Group| {
            edges
                .iter()
                .filter(move |edge| edge.hop == 1 && edge.group == group)
        };
        let count = |group: Group| SharedString::from(near(group).count().to_string());
        let calls = |group: Group| {
            if structure.calls_supported {
                count(group)
            } else {
                ui_text::text!("not supported")
            }
        };
        let implements = match near(Group::Implements).collect::<Vec<_>>().as_slice() {
            [] => None,
            [only] => Some(only.node.label.clone()),
            many => Some(many.len().to_string().into()),
        };
        Some(
            v_flex()
                .child(heading(ui_text::text!("Structure · live"), cx))
                .child(key_value(
                    ui_text::text!("Callers"),
                    calls(Group::Callers),
                    cx,
                ))
                .child(key_value(
                    ui_text::text!("Calls"),
                    calls(Group::Callees),
                    cx,
                ))
                .child(key_value(
                    ui_text::text!("References"),
                    count(Group::References),
                    cx,
                ))
                .children(
                    implements
                        .map(|implements| key_value(implements_label.clone(), implements, cx)),
                )
                .when(structure.outside > 0, |rows| {
                    rows.child(key_value(
                        ui_text::text!("Outside this project"),
                        structure.outside.to_string().into(),
                        cx,
                    ))
                }),
        )
    }

    fn history_rows(&self, cx: &App) -> Div {
        let section = v_flex().child(heading(ui_text::text!("History"), cx));
        let (commits, together) = match &self.history {
            None => return section.child(hint(ui_text::text!("Reading…"), cx)),
            Some(History::NoRepository) => {
                return section.child(hint(
                    ui_text::text!("This file isn't in a Git repository on this computer."),
                    cx,
                ));
            }
            Some(History::Failed(reason)) => return section.child(hint(reason.clone(), cx)),
            Some(History::Read { commits, together }) => (*commits, together),
        };
        if together.is_empty() {
            return section.child(hint(
                ui_text::text!("No other file changed with this one more than once."),
                cx,
            ));
        }
        section.children(together.iter().take(MAX_LISTED).map(|changed| {
            key_value(
                ui_text::text!(
                    "Changes with {file}",
                    file = crate::relations::file_name(&changed.path)
                ),
                ui_text::text!(
                    "{together} of {commits} commits",
                    together = changed.commits,
                    commits = commits
                ),
                cx,
            )
        }))
    }

    fn test_rows(&self, edges: &[Edge], focus: &Focus, cx: &App) -> Option<Div> {
        let tests: Vec<_> = edges
            .iter()
            .filter(|edge| edge.group == Group::CandidateTests)
            .filter_map(|edge| Some((&edge.node.label, edge.node.target.as_ref()?)))
            .collect();
        (!tests.is_empty()).then(|| {
            v_flex()
                .child(heading(ui_text::text!("Candidate tests"), cx))
                .children(tests.into_iter().take(MAX_LISTED).map(|(label, target)| {
                    let by_name = crate::relations::is_test_of(
                        target.path.path.as_unix_str(),
                        focus.path.path.as_unix_str(),
                    );
                    let how = if by_name {
                        ui_text::text!("by name")
                    } else {
                        ui_text::text!("by import")
                    };
                    key_value(label.clone(), how, cx)
                }))
                .child(hint(
                    ui_text::text!(
                        "Matched by name and imports. Not verified to cover this symbol."
                    ),
                    cx,
                ))
        })
    }

    fn inspector(&self, focus: &Focus, edges: &[Edge], cx: &mut Context<Self>) -> Div {
        let colors = cx.theme().colors();
        let place: SharedString = match &focus.symbol {
            Some(symbol) => {
                let lines = format!(
                    "{}:{}–{}",
                    focus.file_name(),
                    symbol.start_line,
                    symbol.end_line
                );
                match symbol.kind {
                    Some(kind) => format!("{kind} · {lines}").into(),
                    None => lines.into(),
                }
            }
            None => focus.path.path.as_unix_str().to_owned().into(),
        };
        let agent = self.agent_name(cx);
        v_flex()
            .flex_none()
            .w(px(INSPECTOR_WIDTH))
            .h_full()
            .p(px(16.0))
            .gap(px(14.0))
            .bg(cx.theme().moon().surface_panel)
            .border_l_1()
            .border_color(colors.border_variant)
            .child(
                v_flex()
                    .flex_none()
                    .child(
                        div()
                            .font_buffer(cx)
                            .font_weight(FontWeight::MEDIUM)
                            .text_size(px(14.0))
                            .line_height(px(20.0))
                            .child(focus.title()),
                    )
                    .child(hint(place, cx).font_buffer(cx).truncate()),
            )
            .child(
                v_flex()
                    .id("code-graph-inspector")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(px(14.0))
                    .children(self.structure_rows(edges, cx))
                    .child(self.decisions(cx))
                    .child(self.history_rows(cx))
                    .children(self.test_rows(edges, focus, cx)),
            )
            .child(
                h_flex()
                    .flex_none()
                    .gap(px(8.0))
                    .child(
                        Button::new(
                            "code-graph-open",
                            if focus.symbol.is_some() {
                                ui_text::text!("Open definition")
                            } else {
                                ui_text::text!("Open file")
                            },
                        )
                        .style(ButtonStyle::Secondary)
                        .tab_index(0isize)
                        .on_click(
                            cx.listener(|this, _, window, cx| this.open_definition(window, cx)),
                        ),
                    )
                    .children(agent.map(|agent| {
                        Button::new(
                            "code-graph-ask",
                            ui_text::text!("Ask {agent}", agent = agent),
                        )
                        .style(ButtonStyle::PrimaryAgent)
                        .tab_index(0isize)
                        .on_click(cx.listener(|this, _, window, cx| this.ask_agent(window, cx)))
                    })),
            )
    }
}

fn kind_label(kind: SharedString, cx: &App) -> Div {
    div()
        .flex_none()
        .text_size(px(10.0))
        .line_height(px(14.0))
        .font_weight(FontWeight::NORMAL)
        .text_color(cx.theme().colors().text_placeholder)
        .child(kind)
}

/// About how wide a chip is drawn, which is known only after it is.
fn chip_width(label: &str, kind: &Option<SharedString>) -> f32 {
    let kind = kind
        .as_ref()
        .map_or(0.0, |kind| kind.chars().count() as f32 * 6.0 + 6.0);
    (label.chars().count() as f32 * 7.2 + kind + 22.0).min(NODE_WIDTH)
}

/// Centers its content on a point without knowing how wide that is.
fn placed_at(x: f32, y: f32, height: f32) -> Div {
    div()
        .absolute()
        .left(px(x - NODE_WIDTH / 2.0))
        .top(px(y - height / 2.0))
        .w(px(NODE_WIDTH))
        .h(px(height))
        .flex()
        .justify_center()
}

impl Render for CodeGraph {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let edges = self.edges();
        let focus = self.focused().cloned();
        let middle = match (&self.focus, &focus) {
            (FocusState::Ready(_), Some(focus)) => {
                let scene = graph::layout(&edges, &self.filters, f32::from(self.viewport.width));
                let canvas = self.canvas(focus, &edges, &scene, cx);
                v_flex()
                    .size_full()
                    .child(self.header(focus, &scene, cx))
                    .children(self.notice().map(|notice| {
                        div()
                            .flex_none()
                            .px(px(16.0))
                            .py(px(8.0))
                            .border_b_1()
                            .border_color(cx.theme().colors().border_variant)
                            .child(hint(notice, cx))
                    }))
                    .child(canvas)
                    .child(self.footer(cx))
            }
            (FocusState::Finding, _) => {
                v_flex()
                    .size_full()
                    .child(self.message(ui_text::text!("Finding the symbol…"), None, cx))
            }
            (FocusState::Failed(reason), _) => v_flex().size_full().child(self.message(
                ui_text::text!("There is nothing to show"),
                Some(reason.clone()),
                cx,
            )),
            _ => v_flex().size_full().child(self.message(
                ui_text::text!("No symbol selected"),
                Some(ui_text::text!(
                    "Put the cursor on a symbol in the editor and open the code graph again, or find one by name."
                )),
                cx,
            )),
        };
        h_flex()
            .key_context("CodeGraph")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &Confirm, window, cx| this.confirm(window, cx)))
            .on_action(cx.listener(|this, _: &Cancel, window, cx| this.cancel(window, cx)))
            .on_action(cx.listener(|this, _: &SelectNext, _, cx| this.select_result(true, cx)))
            .on_action(cx.listener(|this, _: &SelectPrevious, _, cx| this.select_result(false, cx)))
            .on_action(cx.listener(Self::find_symbol))
            .on_action(cx.listener(Self::increase_depth))
            .on_action(cx.listener(Self::decrease_depth))
            .size_full()
            .items_stretch()
            .bg(cx.theme().colors().editor_background)
            .text_color(cx.theme().colors().text)
            .text_size(px(13.0))
            .line_height(px(20.0))
            .child(self.filters_column(&edges, window, cx))
            .child(div().flex_1().min_w_0().h_full().child(middle))
            .children(focus.map(|focus| self.inspector(&focus, &edges, cx)))
    }
}
