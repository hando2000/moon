//! The sidebar: projects, pages and threads.

use std::rc::Rc;

use gpui::{AnyElement, App, FontWeight, IntoElement, Window};
use studio_core::{board::Board, model::*};
use ui::prelude::*;

use crate::{
    layer::Page,
    parts::{Status, section_label, status_color, status_mark, thread_status},
};

pub const SIDEBAR_WIDTH: f32 = 240.;

#[derive(Clone, Debug, PartialEq)]
pub struct SidebarThread {
    pub thread: ThreadId,
    pub name: SharedString,
    pub status: Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SidebarAction {
    ShowPage(Page),
    OpenThread(ThreadId),
}

pub type SidebarHandler = Rc<dyn Fn(&SidebarAction, &mut Window, &mut App)>;

/// Everything the sidebar draws, as plain data.
pub struct SidebarScene {
    pub page: Page,
    /// The thread open in the pane.
    pub open: Option<ThreadId>,
    pub needs_you: Vec<SidebarThread>,
    pub working: Vec<SidebarThread>,
    pub on_action: SidebarHandler,
}

fn rows(board: &Board, threads: Vec<&Thread>, now: Millis) -> Vec<SidebarThread> {
    threads
        .into_iter()
        .map(|thread| SidebarThread {
            thread: thread.id,
            name: thread.name.clone().into(),
            status: thread_status(board, thread, now),
        })
        .collect()
}

/// The "Needs you" and "Working" groups of a project, each oldest first.
pub fn groups(
    board: &Board,
    project: ProjectId,
    now: Millis,
) -> (Vec<SidebarThread>, Vec<SidebarThread>) {
    let of_project = || {
        board
            .threads
            .values()
            .filter(move |thread| thread.project == project)
    };
    let mut needs_you: Vec<&Thread> = of_project()
        .filter(|thread| matches!(thread.state, ThreadState::NeedsYou | ThreadState::Ready))
        .collect();
    needs_you.sort_by_key(|thread| {
        let since = board
            .cards
            .values()
            .find(|card| card.state == CardState::Open && card.thread == Some(thread.id))
            .map_or(thread.updated_at, |card| card.opened_at);
        (since, thread.id)
    });
    let mut working: Vec<&Thread> = of_project()
        .filter(|thread| {
            matches!(
                thread.state,
                ThreadState::Waiting
                    | ThreadState::Working
                    | ThreadState::Paused { .. }
                    | ThreadState::Merging
            )
        })
        .collect();
    working.sort_by_key(|thread| (thread.created_at, thread.id));
    (rows(board, needs_you, now), rows(board, working, now))
}

fn page_row(page: Page, scene: &SidebarScene, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let (name, icon, selector) = match page {
        Page::Chat => (ui_text::text!("Chat"), IconName::Chat, "studio-page-chat"),
        Page::Threads => (
            ui_text::text!("Threads"),
            IconName::ListTree,
            "studio-page-threads",
        ),
        Page::Artifacts => (
            ui_text::text!("Artifacts"),
            IconName::Box,
            "studio-page-artifacts",
        ),
        Page::Studios => (
            ui_text::text!("Studios"),
            IconName::Settings,
            "studio-page-studios",
        ),
    };
    let selected = scene.page == page;
    let on_action = scene.on_action.clone();
    h_flex()
        .id(selector)
        .debug_selector(move || selector.into())
        .w_full()
        .h(px(28.))
        .px(px(8.))
        .gap(px(8.))
        .items_center()
        .rounded(px(6.))
        .cursor_pointer()
        .when(selected, |this| this.bg(colors.element_selected))
        .hover(|style| style.bg(cx.theme().colors().element_hover))
        .child(Icon::new(icon).size(IconSize::Small).color(if selected {
            Color::Default
        } else {
            Color::Muted
        }))
        .child(
            div()
                .text_size(rems_from_px(13_f32))
                .text_color(if selected {
                    colors.text
                } else {
                    colors.text_muted
                })
                .child(name),
        )
        .on_click(move |_, window, cx| on_action(&SidebarAction::ShowPage(page), window, cx))
        .into_any_element()
}

/// An empty group is not drawn at all.
fn group(
    label: SharedString,
    selector: &'static str,
    threads: &[SidebarThread],
    scene: &SidebarScene,
    cx: &App,
) -> Option<AnyElement> {
    if threads.is_empty() {
        return None;
    }
    let colors = cx.theme().colors();
    Some(
        v_flex()
            .debug_selector(move || selector.into())
            .w_full()
            .gap(px(2.))
            .child(
                h_flex()
                    .px(px(8.))
                    .justify_between()
                    .child(section_label(label, cx))
                    .child(
                        div()
                            .text_size(rems_from_px(11_f32))
                            .text_color(colors.text_placeholder)
                            .child(threads.len().to_string()),
                    ),
            )
            .children(threads.iter().map(|row| {
                let id = row.thread.0 as usize;
                let thread = row.thread;
                let on_action = scene.on_action.clone();
                h_flex()
                    .id(("studio-sidebar-thread", id))
                    .debug_selector(move || format!("studio-sidebar-thread-{id}"))
                    .w_full()
                    .px(px(8.))
                    .py(px(4.))
                    .gap(px(8.))
                    .items_start()
                    .rounded(px(6.))
                    .cursor_pointer()
                    .when(scene.open == Some(thread), |this| {
                        this.bg(colors.element_selected)
                    })
                    .hover(|style| style.bg(cx.theme().colors().element_hover))
                    .child(div().pt(px(3.)).child(status_mark(
                        ("studio-sidebar-mark", id),
                        row.status.mark,
                        cx,
                    )))
                    .child(
                        v_flex()
                            .min_w_0()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(rems_from_px(13_f32))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(colors.text)
                                    .child(row.name.clone()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(rems_from_px(12_f32))
                                    .text_color(status_color(&row.status, cx))
                                    .child(row.status.label.clone()),
                            ),
                    )
                    .on_click(move |_, window, cx| {
                        on_action(&SidebarAction::OpenThread(thread), window, cx)
                    })
            }))
            .into_any_element(),
    )
}

pub fn render_sidebar(scene: SidebarScene, _window: &mut Window, cx: &mut App) -> AnyElement {
    let colors = cx.theme().colors();
    v_flex()
        .id("studio-sidebar")
        .debug_selector(|| "studio-sidebar".into())
        .flex_none()
        .w(px(SIDEBAR_WIDTH))
        .h_full()
        .overflow_y_scroll()
        .p(px(8.))
        .gap(px(16.))
        .bg(colors.panel_background)
        .border_r_1()
        .border_color(colors.border)
        .child(
            v_flex().w_full().gap(px(2.)).children(
                [Page::Chat, Page::Threads, Page::Artifacts, Page::Studios]
                    .map(|page| page_row(page, &scene, cx)),
            ),
        )
        .children(group(
            ui_text::text!("Needs you"),
            "studio-needs-you",
            &scene.needs_you,
            &scene,
            cx,
        ))
        .children(group(
            ui_text::text!("Working"),
            "studio-working",
            &scene.working,
            &scene,
            cx,
        ))
        .into_any_element()
}
