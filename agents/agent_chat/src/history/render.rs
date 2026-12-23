use gpui::{
    Anchor, AnyElement, App, Context, Focusable as _, FontWeight, HighlightStyle, IntoElement,
    MouseButton, MouseDownEvent, ParentElement, Render, Role, SharedString, Styled, StyledText,
    Window, anchored, deferred, div, list, point, px,
};
use settings::Settings as _;
use ui::{
    ContextMenu, DisplaySize, DisplayText, IconName, IconPosition, PopoverMenu, StatusGlyph,
    StatusGlyphKind, prelude::*,
};
use util::ResultExt as _;

use super::{
    ChatHistory, HistoryChat, LIST_WIDTH, Row, RowKey,
    model::{self, ChatDetails, ChatStatus},
    now,
};
use crate::{
    AgentChatSettings,
    chat_style::{Chip, agent_loader, selected_row, text_faint, ui},
    chat_view::scene::{self as chat_scene, SceneButton, SceneButtonStyle},
    chats::{chat_roots, format_time_ago, glyph, project_name},
    orbit::{close_button, overflow_menu, provider_logo, scene},
};

const ROW_HEIGHT: f32 = 50.;
const ROW_MARGIN: f32 = 6.;
const NESTED_INDENT: f32 = 16.;
const HIT_INDENT: f32 = 24.;
const HIT_SPEAKER_WIDTH: f32 = 74.;
const SAVED_PREVIEW_LINES: usize = 3;

impl ChatHistory {
    fn header_button(id: &'static str, icon: IconName, tooltip: SharedString, cx: &App) -> Chip {
        Chip::new(id, 6., scene::header_action_icon(icon, cx)).tooltip(tooltip)
    }

    fn back_button(&self, cx: &Context<Self>) -> impl IntoElement + use<> {
        div()
            .debug_selector(|| "chat-history-back".into())
            .pl(px(6.))
            .child(
                Self::header_button(
                    "chat-history-back",
                    IconName::ChevronLeft,
                    ui_text::text!("Back"),
                    cx,
                )
                .on_click(cx.listener(|this, _, window, cx| {
                    if this.reading.is_some() && !this.is_split() {
                        this.go_back(window, cx);
                    } else {
                        this.leave(window, cx);
                    }
                })),
            )
    }

    fn render_list_header(&self, cx: &Context<Self>) -> impl IntoElement {
        scene::header_frame(cx)
            .child(self.back_button(cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .pl(px(4.))
                    .text_size(px(13.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(ui_text::text!("History")),
            )
            .when(!self.is_split(), |this| {
                this.child(scene::header_actions([
                    overflow_menu(false, cx),
                    close_button("chat-history-close", cx),
                ]))
            })
    }

    fn render_search(&self, window: &Window, cx: &Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let searching = !self.query(cx).is_empty();
        let count = self
            .results
            .as_ref()
            .filter(|_| searching && !self.showing_saved)
            .map(|results| {
                let shown = || {
                    self.chats
                        .iter()
                        .filter(|chat| self.agent.as_ref().is_none_or(|agent| *agent == chat.kind))
                };
                let found: Vec<usize> = shown()
                    .filter_map(|chat| Some(results.get(&chat.id)?.hits.len().max(1)))
                    .collect();
                match (found.iter().sum::<usize>(), found.len()) {
                    (0, _) => SharedString::from("0"),
                    (matches, 1) => ui_text::text!("{matches} in 1 chat", matches = matches),
                    (matches, chats) => ui_text::text!(
                        "{matches} in {chats} chats",
                        matches = matches,
                        chats = chats
                    ),
                }
            });
        let focused = self.search.focus_handle(cx).is_focused(window);
        h_flex()
            .mx(px(12.))
            .mt(px(10.))
            .h(px(30.))
            .px(px(8.))
            .gap(px(8.))
            .rounded(px(6.))
            .border_1()
            .border_color(if focused {
                colors.border_focused
            } else {
                colors.border
            })
            .bg(cx.theme().moon().surface_sunken)
            .child(
                Icon::new(IconName::MagnifyingGlass)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(div().flex_1().min_w_0().child(self.search.clone()))
            .children(count.map(|count| {
                div()
                    .flex_none()
                    .text_size(ui(12.))
                    .text_color(text_faint(cx))
                    .child(count)
            }))
            .when(searching, |this| {
                this.child(
                    IconButton::new("chat-history-clear", IconName::Close)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .aria_label(ui_text::text!("Clear search"))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.search
                                .update(cx, |search, cx| search.set_text("", window, cx));
                        })),
                )
            })
    }

    fn filter_chip(id: &'static str, label: SharedString, cx: &App) -> Chip {
        let colors = cx.theme().colors();
        Chip::new(
            id,
            6.,
            h_flex()
                .h(px(24.))
                .px(px(6.))
                .gap(px(4.))
                .text_size(ui(12.))
                .font_weight(FontWeight::MEDIUM)
                .child(div().max_w(px(96.)).truncate().child(label))
                .child(glyph(IconName::AgentArrowDown, 12., colors.text_muted)),
        )
        .text_colors(colors.text_muted, colors.text)
    }

    fn render_filters(&self, cx: &Context<Self>) -> impl IntoElement {
        let registry = agent_spi::agent_registry(cx);
        let agent_label = match &self.agent {
            Some(agent) => registry.display_name(agent),
            None if self.is_split() => ui_text::text!("Agent"),
            None => ui_text::text!("All agents"),
        };
        let all_projects = self.store.read(cx).list_prefs().all_projects;
        let project = self.project_label(cx);
        let project_label = if all_projects {
            ui_text::text!("All projects")
        } else {
            project.clone()
        };
        let history = cx.entity().downgrade();
        let selected_agent = self.agent.clone();
        let agents = {
            let history = history.clone();
            PopoverMenu::new("chat-history-agent")
                .trigger(Self::filter_chip(
                    "chat-history-agent-chip",
                    agent_label,
                    cx,
                ))
                .anchor(Anchor::TopRight)
                .attach(Anchor::BottomRight)
                .menu(move |window, cx| {
                    let registry = agent_spi::agent_registry(cx);
                    let options: Vec<_> = [(ui_text::text!("All agents"), None)]
                        .into_iter()
                        .chain(
                            AgentChatSettings::get_global(cx)
                                .visible_agents(cx)
                                .into_iter()
                                .map(|kind| (registry.display_name(&kind), Some(kind))),
                        )
                        .collect();
                    let history = history.clone();
                    let selected = selected_agent.clone();
                    Some(ContextMenu::build(window, cx, move |menu, _, _| {
                        options.into_iter().fold(menu, |menu, (label, kind)| {
                            let history = history.clone();
                            menu.toggleable_entry(
                                label,
                                kind == selected,
                                IconPosition::End,
                                None,
                                move |_, cx| {
                                    history
                                        .update(cx, |this, cx| this.set_agent(kind.clone(), cx))
                                        .log_err();
                                },
                            )
                        })
                    }))
                })
        };
        let projects = PopoverMenu::new("chat-history-project")
            .trigger(Self::filter_chip(
                "chat-history-project-chip",
                project_label,
                cx,
            ))
            .anchor(Anchor::TopRight)
            .attach(Anchor::BottomRight)
            .menu(move |window, cx| {
                let options = [
                    (project.clone(), false),
                    (ui_text::text!("All projects"), true),
                ];
                let history = history.clone();
                Some(ContextMenu::build(window, cx, move |menu, _, _| {
                    options.into_iter().fold(menu, |menu, (label, all)| {
                        let history = history.clone();
                        menu.toggleable_entry(
                            label,
                            all == all_projects,
                            IconPosition::End,
                            None,
                            move |_, cx| {
                                history
                                    .update(cx, |this, cx| this.set_all_projects(all, cx))
                                    .log_err();
                            },
                        )
                    })
                }))
            });
        h_flex()
            .flex_none()
            .px(px(12.))
            .py(px(8.))
            .gap(px(4.))
            .child(self.render_scope(cx))
            .child(div().flex_1())
            .child(agents)
            .child(projects)
    }

    fn render_scope(&self, cx: &Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        let (selected_background, selected_text, text) =
            (colors.element_hover, colors.text, colors.text_muted);
        h_flex()
            .id("chat-history-scope")
            .flex_none()
            .p(px(2.))
            .rounded(px(6.))
            .bg(cx.theme().moon().surface_sunken)
            .text_size(ui(11.))
            .role(Role::RadioGroup)
            .children(
                [
                    ("chat-history-all", ui_text::text!("All"), false),
                    ("chat-history-saved", ui_text::text!("Saved"), true),
                ]
                .map(|(id, label, saved)| {
                    let selected = self.showing_saved == saved;
                    div()
                        .id(id)
                        .debug_selector(move || id.into())
                        .role(Role::RadioButton)
                        .aria_label(label.clone())
                        .px(px(8.))
                        .py(px(2.))
                        .rounded(px(4.))
                        .cursor_pointer()
                        .text_color(if selected { selected_text } else { text })
                        .when(selected, |this| this.bg(selected_background))
                        .child(label)
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.set_showing_saved(saved, cx)),
                        )
                }),
            )
    }

    fn project_label(&self, cx: &App) -> SharedString {
        chat_roots(&self.project, cx)
            .first()
            .map(|root| project_name(root).into())
            .unwrap_or_default()
    }

    fn render_row(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        let indent = match self.rows.get(index) {
            Some(Row::Chat { nested: true, .. }) => NESTED_INDENT,
            Some(Row::Hit { .. }) => HIT_INDENT,
            _ => 0.,
        };
        div()
            .w_full()
            .pl(px(ROW_MARGIN + indent))
            .pr(px(ROW_MARGIN))
            .child(self.render_row_content(index, cx))
            .into_any_element()
    }

    fn render_row_content(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        match self.rows.get(index) {
            Some(Row::Section(label)) => div()
                .h(px(28.))
                .px(px(8.))
                .flex()
                .items_end()
                .pb(px(4.))
                .text_size(ui(11.))
                .text_color(text_faint(cx))
                .child(label.clone())
                .into_any_element(),
            Some(Row::Chat { index: chat, .. }) => match self.chats.get(*chat) {
                Some(chat) => self.render_chat(index, chat, cx),
                None => div().into_any_element(),
            },
            Some(Row::Hit { index: chat, hit }) => self.render_hit(index, *chat, *hit, cx),
            Some(Row::MoreHits(count)) => div()
                .pl(px(32.))
                .py(px(4.))
                .text_size(ui(12.))
                .text_color(text_faint(cx))
                .child(ui_text::text!("{count} more", count = count))
                .into_any_element(),
            Some(Row::Saved(saved)) => self.render_saved(index, *saved, cx),
            None => div().into_any_element(),
        }
    }

    /// The box every row that can be picked shares.
    fn row_frame(
        &self,
        row: usize,
        key: RowKey,
        label: SharedString,
        cx: &Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let selected = self.selected.as_ref() == Some(&key);
        let background = selected_row(cx);
        let hover = cx.theme().colors().element_hover;
        div()
            .id(("chat-history-row", row))
            .debug_selector(move || format!("chat-history-row-{row}"))
            .role(Role::ListBoxOption)
            .aria_label(label)
            .aria_selected(selected)
            .w_full()
            .px(px(8.))
            .rounded(px(6.))
            .cursor_pointer()
            .when(selected, |this| this.bg(background))
            .when(!selected, |this| this.hover(move |style| style.bg(hover)))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.selected = Some(key.clone());
                if this.is_split() && !matches!(key, RowKey::Saved(..)) {
                    if let RowKey::Chat(id) = &key
                        && this.chat(id).is_some_and(HistoryChat::is_cli)
                    {
                        this.preview_selected(window, cx);
                        return;
                    }
                    if let Some((id, landing)) = this.selected_target(cx) {
                        this.read(id, landing, None, false, window, cx);
                    }
                    cx.notify();
                } else {
                    this.open_selected(window, cx);
                }
            }))
    }

    fn render_chat(&self, row: usize, chat: &HistoryChat, cx: &Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        let now = now();
        let details = self.details.get(&chat.id);
        let hits = self
            .results
            .as_ref()
            .and_then(|results| results.get(&chat.id))
            .map(|found| found.hits.len());
        let renaming = self
            .renaming
            .as_ref()
            .filter(|field| field.id == chat.id)
            .map(|field| field.editor.clone());
        let id = chat.id.clone();
        self.row_frame(
            row,
            RowKey::Chat(chat.id.clone()),
            accessible_label(chat, details.map(AsRef::as_ref), cx),
            cx,
        )
        .h(px(ROW_HEIGHT))
        .flex()
        .items_center()
        .gap(px(10.))
        .child(div().mb(px(18.)).child(scene::header_logo(
            Some(provider_logo(&chat.kind, cx)),
            colors.text,
        )))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .child(
                    h_flex()
                        .gap(px(6.))
                        .text_size(ui(13.))
                        .line_height(px(18.))
                        .text_color(colors.text)
                        .child(match renaming {
                            Some(editor) => div()
                                .flex_1()
                                .min_w_0()
                                .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                                    this.finish_rename(true, window, cx)
                                }))
                                .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| {
                                    this.finish_rename(false, window, cx)
                                }))
                                .child(editor),
                            None => div().min_w_0().truncate().child(chat.title.clone()),
                        })
                        .when(chat.pinned, |this| {
                            this.child(glyph(IconName::Pin, 10., colors.text_muted))
                        })
                        .when(chat.is_cli(), |this| {
                            this.child(
                                div()
                                    .flex_none()
                                    .px(px(4.))
                                    .rounded(px(3.))
                                    .border_1()
                                    .border_color(colors.border)
                                    .font_buffer(cx)
                                    .text_size(px(9.))
                                    .line_height(px(13.))
                                    .text_color(colors.text_muted)
                                    .child("CLI"),
                            )
                        })
                        .child(
                            div()
                                .ml_auto()
                                .flex_none()
                                .text_size(ui(11.))
                                .text_color(text_faint(cx))
                                .child(model::time_label(chat, now)),
                        ),
                )
                .child(
                    h_flex()
                        .h(px(16.))
                        .gap(px(4.))
                        .text_size(ui(12.))
                        .text_color(text_faint(cx))
                        .child(match hits {
                            Some(0) => div()
                                .child(ui_text::text!("In the title"))
                                .into_any_element(),
                            Some(1) => div().child(ui_text::text!("1 match")).into_any_element(),
                            Some(count) => div()
                                .child(ui_text::text!("{count} matches", count = count))
                                .into_any_element(),
                            None => second_line(chat, details.map(AsRef::as_ref), cx),
                        }),
                ),
        )
        .on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                this.show_row_menu(id.clone(), event.position, window, cx);
            }),
        )
        .into_any_element()
    }

    fn render_hit(&self, row: usize, chat: usize, hit: usize, cx: &Context<Self>) -> AnyElement {
        let Some((chat, found)) = self.chats.get(chat).and_then(|chat| {
            let found = self.results.as_ref()?.get(&chat.id)?.hits.get(hit)?;
            Some((chat, found))
        }) else {
            return div().into_any_element();
        };
        let colors = cx.theme().colors();
        let speaker = speaker(found.from_agent, chat, cx);
        let highlight = HighlightStyle {
            background_color: Some(colors.search_match_background),
            color: Some(colors.text),
            ..HighlightStyle::default()
        };
        let label = format!("{speaker}: {}", found.snippet).into();
        self.row_frame(row, RowKey::Hit(chat.id.clone(), hit), label, cx)
            .py(px(4.))
            .flex()
            .items_start()
            .gap(px(8.))
            .text_size(ui(12.))
            .line_height(px(18.))
            .child(
                div()
                    .flex_none()
                    .w(px(HIT_SPEAKER_WIDTH))
                    .truncate()
                    .text_color(text_faint(cx))
                    .child(speaker),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_clamp(2)
                    .text_ellipsis()
                    .text_color(colors.text_muted)
                    .child(
                        StyledText::new(found.snippet.clone())
                            .with_highlights([(found.highlight.clone(), highlight)]),
                    ),
            )
            .into_any_element()
    }

    fn render_saved(&self, row: usize, saved: usize, cx: &Context<Self>) -> AnyElement {
        let Some((message, chat)) = self.saved.get(saved) else {
            return div().into_any_element();
        };
        let colors = cx.theme().colors();
        let group = SharedString::from(format!("chat-history-saved-{row}"));
        let details = format!(
            "{} · {} · {}",
            speaker(message.from_agent, chat, cx),
            chat.title,
            format_time_ago(message.saved_at, now())
        );
        let preview: SharedString = message
            .text
            .split_whitespace()
            .take(60)
            .collect::<Vec<_>>()
            .join(" ")
            .into();
        let key = RowKey::Saved(message.chat_id.clone(), message.entry);
        let removed = message.clone();
        self.row_frame(row, key, preview.clone(), cx)
            .group(group.clone())
            .my(px(2.))
            .py(px(8.))
            .flex()
            .items_start()
            .gap(px(10.))
            .child(div().pt(px(2.)).child(scene::header_logo(
                Some(provider_logo(&chat.kind, cx)),
                colors.text,
            )))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(4.))
                    .child(
                        div()
                            .text_size(ui(13.))
                            .line_height(px(18.))
                            .line_clamp(SAVED_PREVIEW_LINES)
                            .text_ellipsis()
                            .child(preview),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_size(ui(11.))
                            .text_color(text_faint(cx))
                            .child(details),
                    ),
            )
            .child(
                div().visible_on_hover(group).child(
                    IconButton::new(("chat-history-unsave", row), IconName::Close)
                        .icon_size(IconSize::XSmall)
                        .icon_color(Color::Muted)
                        .tooltip(ui::Tooltip::text(ui_text::text!("Remove from saved")))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.store.update(cx, |store, cx| {
                                store.toggle_saved_message(
                                    &removed.chat_id,
                                    removed.entry,
                                    removed.text.clone(),
                                    removed.from_agent,
                                    cx,
                                )
                            });
                            this.refresh(cx);
                        })),
                ),
            )
            .into_any_element()
    }

    fn render_empty(&self, cx: &Context<Self>) -> AnyElement {
        let query = self.query(cx);
        let project = self.project_label(cx);
        let all_projects = self.store.read(cx).list_prefs().all_projects;
        let history = cx.entity().downgrade();
        let (title, text, action) = if !query.is_empty() {
            let widen = (!all_projects && !self.showing_saved).then(|| {
                SceneButton::new(
                    "chat-history-all-projects",
                    ui_text::text!("Search all projects"),
                    SceneButtonStyle::Secondary,
                )
                .on_click(Some(std::rc::Rc::new(move |_, cx| {
                    history
                        .update(cx, |this, cx| this.set_all_projects(true, cx))
                        .log_err();
                })))
            });
            let text = if all_projects {
                ui_text::text!("No chats mention “{query}”.", query = query)
            } else {
                ui_text::text!(
                    "No chats in {project} mention “{query}”.",
                    project = project,
                    query = query
                )
            };
            (ui_text::text!("A clear sky."), text, widen)
        } else if self.showing_saved {
            (
                ui_text::text!("Nothing saved yet."),
                ui_text::text!("Hover a message in a chat and click the bookmark to keep it here."),
                None,
            )
        } else {
            let new_chat = SceneButton::new(
                "chat-history-new-chat",
                ui_text::text!("New chat"),
                SceneButtonStyle::Secondary,
            )
            .on_click(Some(std::rc::Rc::new(|window, cx| {
                crate::orbit::with_workspace(window, cx, |workspace, window, cx| {
                    crate::orbit::open_new_session(workspace, window, cx);
                });
            })));
            (
                ui_text::text!("No chats yet."),
                ui_text::text!(
                    "Chats with any agent in {project} are kept here, on this computer.",
                    project = project
                ),
                Some(new_chat),
            )
        };
        v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .p(px(24.))
            .gap(px(8.))
            .child(chat_scene::orbit_illustration(cx))
            .child(DisplayText::new(title).size(DisplaySize::Medium))
            .child(
                div()
                    .max_w(px(300.))
                    .text_center()
                    .text_size(ui(13.))
                    .line_height(px(20.))
                    .text_color(cx.theme().colors().text_muted)
                    .child(text),
            )
            .children(action)
            .into_any_element()
    }

    fn render_list_column(&self, window: &Window, cx: &Context<Self>) -> gpui::Div {
        let waiting = !self.query(cx).is_empty() && self.results.is_none() && !self.showing_saved;
        v_flex()
            .h_full()
            .min_w_0()
            .bg(cx.theme().colors().panel_background)
            .child(self.render_list_header(cx))
            .child(self.render_search(window, cx))
            .child(self.render_filters(cx))
            .child(if self.rows.is_empty() && !waiting {
                self.render_empty(cx)
            } else {
                div()
                    .id("chat-history-list")
                    .role(Role::ListBox)
                    .aria_label(ui_text::text!("Chat history"))
                    .flex_1()
                    .min_h_0()
                    .child(
                        list(
                            self.list.clone(),
                            cx.processor(|this, index, _, cx| this.render_row(index, cx)),
                        )
                        .size_full(),
                    )
                    .into_any_element()
            })
    }

    fn render_reading_column(&self, cx: &Context<Self>) -> gpui::Div {
        let colors = cx.theme().colors();
        let column = v_flex()
            .h_full()
            .flex_1()
            .min_w_0()
            .bg(colors.panel_background);
        let split = self.is_split();
        let actions = |search: Option<AnyElement>| {
            scene::header_actions(search.into_iter().chain([
                overflow_menu(false, cx),
                close_button("chat-history-close", cx),
            ]))
        };
        let Some(reading) = &self.reading else {
            let cli = self.selected.as_ref().and_then(|key| match key {
                RowKey::Chat(id) => self.chat(id).filter(|chat| chat.is_cli()),
                _ => None,
            });
            return column
                .child(scene::header_frame(cx).child(actions(None)))
                .child(
                    v_flex()
                        .flex_1()
                        .bg(colors.editor_background)
                        .items_center()
                        .justify_center()
                        .gap(px(12.))
                        .p(px(24.))
                        .text_size(ui(13.))
                        .text_color(colors.text_muted)
                        .map(|this| match cli {
                            Some(chat) => {
                                let agent =
                                    agent_spi::agent_registry(cx).display_name(&chat.kind);
                                let history = cx.entity().downgrade();
                                this.child(div().text_center().max_w(px(300.)).child(
                                    ui_text::text!(
                                        "This chat was started in {agent} outside Moon. Opening it brings a copy here.",
                                        agent = agent
                                    ),
                                ))
                                .child(
                                    SceneButton::new(
                                        "chat-history-import",
                                        ui_text::text!("Open chat"),
                                        SceneButtonStyle::Secondary,
                                    )
                                    .on_click(Some(std::rc::Rc::new(move |window, cx| {
                                        history
                                            .update(cx, |this, cx| this.open_selected(window, cx))
                                            .log_err();
                                    }))),
                                )
                            }
                            None => this.child(ui_text::text!("Pick a chat to read it here.")),
                        }),
                );
        };
        let session = reading.chat.read(cx).session().read(cx);
        let title = scene::header_title(
            Some(provider_logo(session.kind(), cx)),
            crate::session::chat_title(session.metadata(), cx),
            None,
            cx,
        );
        let find = Self::header_button(
            "chat-history-find",
            IconName::MagnifyingGlass,
            ui_text::text!("Find in this chat"),
            cx,
        )
        .on_click(cx.listener(|this, _, window, cx| {
            this.show_find_bar(String::new(), None, window, cx);
            if let Some(find) = this
                .reading
                .as_ref()
                .and_then(|reading| reading.find.clone())
            {
                window.focus(&find.focus_handle(cx), cx);
            }
        }));
        column
            .child(
                scene::header_frame(cx)
                    .when(!split, |this| this.child(self.back_button(cx)))
                    .child(title.when(!split, |this| this.pl(px(4.))))
                    .child(actions(Some(find.into_any_element()))),
            )
            .children(reading.find.clone())
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .child(reading.chat.clone()),
            )
    }

    fn render_row_menu(&self) -> Option<AnyElement> {
        let row_menu = self.row_menu.as_ref()?;
        Some(
            deferred(
                anchored()
                    .position(row_menu.position)
                    .anchor(Anchor::TopLeft)
                    .snap_to_window_with_margin(px(8.))
                    .offset(point(px(0.), px(2.)))
                    .child(row_menu.menu.clone()),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }
}

fn speaker(from_agent: bool, chat: &HistoryChat, cx: &App) -> SharedString {
    if from_agent {
        agent_spi::agent_registry(cx).display_name(&chat.kind)
    } else {
        ui_text::text!("You")
    }
}

fn files_label(files: usize) -> SharedString {
    if files == 1 {
        ui_text::text!("1 file")
    } else {
        ui_text::text!("{count} files", count = files)
    }
}

fn accessible_label(chat: &HistoryChat, details: Option<&ChatDetails>, cx: &App) -> SharedString {
    let agent = agent_spi::agent_registry(cx).display_name(&chat.kind);
    let mut label = format!(
        "{}, {agent}, {}",
        chat.title,
        model::spoken_time(chat.updated_at)
    );
    if let Some(details) = details.filter(|details| details.files > 0) {
        label.push_str(&format!(
            ", {}",
            ui_text::text!("{files} changed", files = files_label(details.files))
        ));
    }
    if let Some(status) = status_label(chat.status) {
        label.push_str(&format!(", {status}"));
    }
    label.into()
}

fn status_label(status: ChatStatus) -> Option<SharedString> {
    match status {
        ChatStatus::Quiet => None,
        ChatStatus::NeedsYou => Some(ui_text::text!("Needs you")),
        ChatStatus::Working => Some(ui_text::text!("Working…")),
        ChatStatus::Failed => Some(ui_text::text!("Ended with an error")),
    }
}

/// What the chat needs, else what it changed, else what was said last.
fn second_line(chat: &HistoryChat, details: Option<&ChatDetails>, cx: &App) -> AnyElement {
    let status_colors = cx.theme().status();
    let agent_color = cx.theme().moon().accent_agent;
    let line = h_flex().min_w_0().gap(px(6.));
    if let Some(label) = status_label(chat.status) {
        return match chat.status {
            ChatStatus::Failed => line
                .child(
                    StatusGlyph::new(StatusGlyphKind::Error)
                        .size(px(12.))
                        .color(status_colors.error),
                )
                .text_color(status_colors.error),
            ChatStatus::Working => line
                .child(agent_loader(
                    SharedString::from(format!("chat-history-working-{}", chat.id)),
                    12.,
                ))
                .text_color(agent_color),
            ChatStatus::NeedsYou | ChatStatus::Quiet => {
                line.child(scene::needs_you_dot(cx)).text_color(agent_color)
            }
        }
        .child(label)
        .into_any_element();
    }
    let Some(details) = details else {
        return match (&chat.branch, chat.is_cli()) {
            (Some(branch), _) => line.child(branch.clone()).into_any_element(),
            (None, true) => line
                .child(ui_text::text!(
                    "Started in {agent}",
                    agent = agent_spi::agent_registry(cx).display_name(&chat.kind)
                ))
                .into_any_element(),
            (None, false) => line.into_any_element(),
        };
    };
    if details.files == 0 {
        return div()
            .min_w_0()
            .truncate()
            .children(details.last_message.clone())
            .into_any_element();
    }
    let files = files_label(details.files);
    line.gap(px(4.))
        .child(div().min_w_0().truncate().child(match &chat.branch {
            Some(branch) => format!("{branch} · {files}").into(),
            None => files,
        }))
        .child(
            div()
                .flex_none()
                .text_color(status_colors.created)
                .child(format!("+{}", details.additions)),
        )
        .child(
            div()
                .flex_none()
                .text_color(status_colors.deleted)
                .child(format!("−{}", details.deletions)),
        )
        .into_any_element()
}

impl Render for ChatHistory {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.select_first_when_split(window, cx);
        let split = self.is_split();
        let show_list = split || self.reading.is_none();
        let root = h_flex()
            .key_context("ChatHistory")
            .size_full()
            .items_start()
            .on_action(cx.listener(|this, _: &menu::Cancel, window, cx| this.go_back(window, cx)));
        root.when(show_list, |this| {
            this.child(
                self.render_list_column(window, cx)
                    .map(|this| {
                        if split {
                            this.flex_none()
                                .w(px(LIST_WIDTH))
                                .border_r_1()
                                .border_color(cx.theme().colors().border_variant)
                        } else {
                            this.w_full()
                        }
                    })
                    // Whatever is clicked in the list, typing still goes to the search.
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, _, window, cx| {
                            if this.renaming.is_none() {
                                window.focus(&this.search.focus_handle(cx), cx);
                                window.prevent_default();
                            }
                        }),
                    )
                    .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                        this.move_selection(1, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                        this.move_selection(-1, window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                        if this.selected.is_none() {
                            this.select_step(1, cx);
                        }
                        this.open_selected(window, cx)
                    }))
                    .on_action(cx.listener(|this, _: &menu::SecondaryConfirm, window, cx| {
                        if let Some((id, _)) = this.selected_target(cx) {
                            this.open_in_tab(id, window, cx);
                        }
                    })),
            )
        })
        .when(split || !show_list, |this| {
            this.child(self.render_reading_column(cx))
        })
        .children(self.render_row_menu())
    }
}
