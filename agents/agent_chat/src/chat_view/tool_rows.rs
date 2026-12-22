use super::*;

impl ChatView {
    pub(super) fn group_summary(&self, items: Range<usize>, cx: &App) -> String {
        let mut tools = Vec::new();
        let mut thoughts = 0;
        for entry in self.entries(cx).get(items).unwrap_or_default() {
            match entry {
                Entry::Tool(tool) => tools.push((&tool.call, tool.status == ToolStatus::Failed)),
                Entry::Thinking(_) => thoughts += 1,
                _ => {}
            }
        }
        let mut segments: Vec<String> = Vec::new();
        match thoughts {
            0 => {}
            1 => segments.push(ui_text::text!("thought process").to_string()),
            count => {
                segments.push(ui_text::text!("thought {count} times", count = count).to_string())
            }
        }
        if !tools.is_empty() {
            segments.push(view::tool_group_summary(&tools));
        }
        let mut summary = segments.join(" · ");
        if let Some(first) = summary.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        summary
    }

    pub(super) fn render_tool_group(
        &self,
        items: Range<usize>,
        is_live: bool,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let entries = self.entries(cx);
        let group = entries.get(items.clone()).unwrap_or_default();
        let collapses = group.iter().any(|entry| match entry {
            Entry::Tool(tool) => !tool.call.is_subagent_spawn(),
            _ => true,
        });
        if !collapses {
            return v_flex()
                .w_full()
                .pt(px(CHIPS_TOP_PAD))
                .children(items.map(|index| self.render_subagent_chip(index, cx)))
                .into_any_element();
        }
        if let [Entry::Tool(_)] = group {
            return self.render_tree_row(items.start, window, cx);
        }
        let group_key = match group.first() {
            Some(Entry::Tool(tool)) => format!("tools-{}", tool.id),
            _ => format!("tools-at-{}", items.start),
        };
        let open = self
            .group_overrides
            .get(&group_key)
            .copied()
            .unwrap_or(is_live);
        let summary: SharedString = self.group_summary(items.clone(), cx).into();

        if let [Entry::Thinking(markdown)] = group {
            let header = self
                .group_header(
                    ElementId::Name(format!("{group_key}-header").into()),
                    open,
                    summary.clone().into_any_element(),
                    cx,
                )
                .role(gpui::Role::Button)
                .aria_label(summary)
                .aria_expanded(open)
                .tab_index(0)
                .on_click(cx.listener({
                    move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.group_overrides.insert(group_key.clone(), !open);
                        cx.notify();
                    }
                }));
            return v_flex()
                .tab_group()
                .w_full()
                .child(header)
                .when(open, |this| {
                    this.child(
                        div()
                            .pl(px(GROUP_CHEVRON_WIDTH + GROUP_HEADER_GAP))
                            .pb(px(6.))
                            .child(
                                MarkdownElement::new(
                                    markdown.clone(),
                                    Self::thought_style(window, cx),
                                )
                                .code_block_renderer(plain_code_block_renderer()),
                            ),
                    )
                })
                .into_any_element();
        }
        let any_failed = group
            .iter()
            .any(|entry| matches!(entry, Entry::Tool(tool) if tool.status == ToolStatus::Failed));
        let icon_name = group
            .iter()
            .find_map(|entry| match entry {
                Entry::Tool(tool) => Some(tool_icon(&tool.call)),
                _ => None,
            })
            .unwrap_or(IconName::AgentChatRoundLine);
        let view = self.this.clone();
        let header = scene::ToolLine::new(
            ElementId::Name(format!("{group_key}-header").into()),
            icon_name,
            summary,
        )
        .status(if is_live {
            scene::ToolLineStatus::Running
        } else if any_failed {
            scene::ToolLineStatus::Failed
        } else {
            scene::ToolLineStatus::Done
        })
        .expanded(open)
        .on_click(std::rc::Rc::new(move |_window, cx| {
            view.update(cx, |this, cx| {
                this.group_overrides.insert(group_key.clone(), !open);
                cx.notify();
            })
            .log_err();
        }));
        v_flex()
            .tab_group()
            .w_full()
            .child(header)
            .when(open, |this| {
                this.child(
                    v_flex()
                        .pl(px(scene::APPROVAL_INDENT))
                        .pt(px(TOOL_LINE_GAP))
                        .gap(px(TOOL_LINE_GAP))
                        .children(items.map(|index| self.render_tree_row(index, window, cx))),
                )
            })
            .into_any_element()
    }

    pub(super) fn render_tree_row(
        &self,
        index: usize,
        window: &Window,
        cx: &Context<Self>,
    ) -> AnyElement {
        let Some(entry) = self.entries(cx).get(index) else {
            return div().into_any_element();
        };
        let (key, icon_name, label, detail, failed): (
            String,
            IconName,
            SharedString,
            String,
            bool,
        ) = match entry {
            Entry::Tool(tool) => {
                let (label, detail) = view::tool_chip_content(&tool.call);
                (
                    format!("tool-{}", tool.id),
                    tool_icon(&tool.call),
                    label,
                    detail,
                    tool.status == ToolStatus::Failed,
                )
            }
            Entry::Thinking(_) => (
                format!("thought-{index}"),
                IconName::AgentChatRoundLine,
                ui_text::text!("Thought process"),
                String::new(),
                false,
            ),
            _ => return div().into_any_element(),
        };
        let stats = match entry {
            Entry::Tool(tool) => tool
                .diff
                .as_ref()
                .map(|diff| self.diff_view(&tool.id, diff, cx))
                .map(|view| (view.additions, view.deletions)),
            _ => None,
        };
        let expanded = self.expanded_rows.contains(&key);
        let body = expanded.then(|| match entry {
            Entry::Tool(tool) => self.render_tool_detail(tool, cx),
            Entry::Thinking(markdown) => v_flex()
                .w_full()
                .min_w_0()
                .child(detail_separator())
                .child(
                    div().py(px(6.)).child(
                        MarkdownElement::new(markdown.clone(), Self::thought_style(window, cx))
                            .code_block_renderer(plain_code_block_renderer()),
                    ),
                )
                .into_any_element(),
            _ => div().into_any_element(),
        });
        let status = match entry {
            Entry::Tool(tool) => match tool.status {
                ToolStatus::Running => scene::ToolLineStatus::Running,
                ToolStatus::Failed => scene::ToolLineStatus::Failed,
                ToolStatus::Completed | ToolStatus::Canceled => scene::ToolLineStatus::Done,
            },
            _ => scene::ToolLineStatus::Pending,
        };
        let status = if failed {
            scene::ToolLineStatus::Failed
        } else {
            status
        };
        let view = self.this.clone();
        let line = scene::ToolLine::new(ElementId::Name(key.clone().into()), icon_name, label)
            .target(detail)
            .stats(stats)
            .status(status)
            .expanded(expanded)
            .on_click(std::rc::Rc::new(move |_window, cx| {
                view.update(cx, |this, cx| {
                    if !this.expanded_rows.remove(&key) {
                        this.expanded_rows.insert(key.clone());
                    }
                    cx.notify();
                })
                .log_err();
            }));
        v_flex()
            .w_full()
            .min_w_0()
            .flex_none()
            .with_animation(
                ("agent-tree-row-fade", index),
                Animation::new(ui::motion_duration(ui::MoonDuration::SMOOTH, cx))
                    .with_easing(ui::MoonEasing::MoonEase.curve()),
                |this, delta| this.opacity(delta),
            )
            .child(line)
            .children(body.map(|body| {
                div()
                    .pl(px(scene::APPROVAL_INDENT))
                    .min_w_0()
                    .overflow_hidden()
                    .child(body)
            }))
            .into_any_element()
    }

    pub(super) fn render_subagent_chip(&self, index: usize, cx: &Context<Self>) -> AnyElement {
        let Some(Entry::Tool(tool)) = self.entries(cx).get(index) else {
            return div().into_any_element();
        };
        let colors = cx.theme().colors();
        let danger = cx.theme().status().error;
        let (label, detail) = view::tool_chip_content(&tool.call);
        let running = self.session.read(cx).subagent_running(&tool.id);
        let detail = running
            .then(|| self.subagent_activity(&tool.id, cx))
            .flatten()
            .unwrap_or(detail);
        let failed = tool.status == ToolStatus::Failed;
        let tint = if failed { danger } else { colors.text_muted };
        let model = tool.call.subagent_model().map(|model| model.to_string());
        let id = tool.id.clone();
        let call = tool.call.clone();
        div()
            .h(px(CHIP_HEIGHT))
            .w_full()
            .flex_none()
            .flex()
            .flex_row()
            .items_center()
            .child(
                div()
                    .id(SharedString::from(format!("subagent-{}", tool.id)))
                    .h(px(CHIP_CARD_HEIGHT))
                    .min_w_0()
                    .flex_1()
                    .flex()
                    .items_center()
                    .overflow_hidden()
                    .rounded(px(9.))
                    .border_1()
                    .border_color(hairline(0.07, cx))
                    .bg(ink(0.03, cx))
                    .cursor_pointer()
                    .hover(|style| style.bg(ink(0.05, cx)))
                    .tooltip(Tooltip::text(ui_text::text!("Open subagent")))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_subagent(id.clone(), &call, window, cx)
                    }))
                    .child(
                        h_flex()
                            .h(px(CHIP_HEADER_HEIGHT))
                            .w_full()
                            .min_w_0()
                            .gap(px(8.))
                            .px(px(8.))
                            .text_size(px(TOOL_TEXT_SIZE))
                            .line_height(px(TOOL_LINE_HEIGHT))
                            .child(
                                div()
                                    .size(px(18.))
                                    .flex_none()
                                    .rounded(px(5.))
                                    .bg(ink(0.08, cx))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        icon(tool_icon(&tool.call), 12.)
                                            .text_color(colors.text_muted),
                                    ),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .h(px(TOOL_LINE_HEIGHT))
                                    .flex()
                                    .items_center()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(tint)
                                    .child(label),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .h(px(TOOL_LINE_HEIGHT))
                                    .flex()
                                    .items_center()
                                    .truncate()
                                    .text_color(if failed {
                                        danger
                                    } else {
                                        colors.text.opacity(0.85)
                                    })
                                    .child(div().min_w_0().truncate().child(detail)),
                            )
                            .when_some(model, |this, model| {
                                this.child(
                                    div()
                                        .flex_none()
                                        .h(px(18.))
                                        .flex()
                                        .items_center()
                                        .text_size(px(11.))
                                        .text_color(text_faint(cx))
                                        .child(model),
                                )
                            })
                            .when(running, |this| {
                                this.child(div().flex_none().child(agent_loader(
                                    format!("subagent-progress-{}", tool.id),
                                    12.,
                                )))
                            })
                            .child(
                                div()
                                    .size(px(18.))
                                    .flex_none()
                                    .rounded(px(5.))
                                    .bg(ink(0.06, cx))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .child(
                                        icon(IconName::AgentArrowUpRight, 11.)
                                            .text_color(colors.text_muted.opacity(0.8)),
                                    ),
                            ),
                    ),
            )
            .into_any_element()
    }

    pub(super) fn subagent_activity(&self, id: &str, cx: &App) -> Option<String> {
        let subagent = self.session.read(cx).subagent(id)?;
        subagent
            .entries()
            .iter()
            .rev()
            .find_map(|entry| match entry {
                Entry::Tool(tool) => {
                    let (label, detail) = view::tool_chip_content(&tool.call);
                    Some(if detail.is_empty() {
                        label.to_string()
                    } else {
                        format!("{label} {detail}")
                    })
                }
                Entry::Assistant { markdown, .. } => {
                    let text = view::single_line(markdown.read(cx).source());
                    (!text.is_empty()).then_some(text)
                }
                _ => None,
            })
    }

    pub(super) fn render_tool_detail(&self, tool: &ToolEntry, cx: &Context<Self>) -> AnyElement {
        let faint = text_faint(cx);
        let show_all = self.full_output.contains(&tool.id);
        let max_lines = if show_all {
            usize::MAX
        } else {
            OUTPUT_MAX_LINES
        };
        let call_text = view::tool_call_text(&tool.call);
        let invocation = clip_lines(&call_text, CALL_WRAP_COLUMNS, max_lines);
        let output = clip_lines(tool.output.as_deref().unwrap_or(""), usize::MAX, max_lines);
        let output_size = tool.output.as_ref().map_or(0, |output| output.len());
        let diff = tool
            .diff
            .as_ref()
            .map(|diff| self.diff_view(&tool.id, diff, cx));
        let invocation_hidden = invocation.hidden;
        let output_hidden = output.hidden;
        v_flex()
            .w_full()
            .min_w_0()
            .overflow_hidden()
            .when(!invocation.lines.is_empty(), |this| {
                this.child(detail_separator())
                    .child(detail_lines(
                        invocation.lines,
                        invocation_hidden,
                        faint,
                        code_font(cx),
                    ))
                    .when(invocation_hidden > 0, |this| {
                        this.child(
                            self.render_show_full(
                                format!("agent-full-input-{}", tool.id),
                                ui_text::text!(
                                    "Show full input ({size})",
                                    size = format_bytes(call_text.len())
                                )
                                .to_string(),
                                &tool.id,
                                cx,
                            ),
                        )
                    })
            })
            .map(|this| match diff {
                Some(diff) => this
                    .child(detail_separator())
                    .child(self.render_diff(&diff, cx)),
                None if !output.lines.is_empty() => this
                    .child(detail_separator())
                    .child(detail_lines(
                        output.lines,
                        output_hidden,
                        faint,
                        code_font(cx),
                    ))
                    .when(output_hidden > 0, |this| {
                        this.child(
                            self.render_show_full(
                                format!("agent-full-output-{}", tool.id),
                                ui_text::text!(
                                    "Show full output ({size})",
                                    size = format_bytes(output_size)
                                )
                                .to_string(),
                                &tool.id,
                                cx,
                            ),
                        )
                    }),
                None => this,
            })
            .children(
                tool.annotations
                    .iter()
                    .map(|annotation| self.render_annotation(tool, annotation, cx)),
            )
            .into_any_element()
    }

    /// What Moon added for the agent, kept apart from the tool's own output and labelled.
    fn render_annotation(
        &self,
        tool: &ToolEntry,
        annotation: &agent_spi::Annotation,
        cx: &Context<Self>,
    ) -> AnyElement {
        let max_lines = if self.full_output.contains(&tool.id) {
            usize::MAX
        } else {
            OUTPUT_MAX_LINES
        };
        let text = clip_lines(&annotation.text, usize::MAX, max_lines);
        let hidden = text.hidden;
        let element_id = |name: &str| format!("{name}-{}-{}", annotation.piece.0, tool.id);
        let raw_log = (tool.status == ToolStatus::Failed)
            .then(|| tool.output.clone())
            .flatten();
        v_flex()
            .w_full()
            .min_w_0()
            .child(detail_separator())
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .px(px(10.))
                    .rounded(px(scene::RADIUS_MD))
                    .bg(cx.theme().moon().surface_sunken)
                    .child(detail_lines(
                        text.lines,
                        hidden,
                        cx.theme().colors().text_muted,
                        code_font(cx),
                    )),
            )
            .child(
                h_flex()
                    .min_h(px(24.))
                    .gap(px(8.))
                    .text_size(px(11.))
                    .text_color(text_faint(cx))
                    .child(div().flex_1().min_w_0().child(ui_text::text!(
                        "{title}, added by Moon · {tokens} tokens",
                        title = annotation.title,
                        tokens = annotation.added_tokens
                    )))
                    .when(hidden > 0, |this| {
                        this.child(self.render_show_full(
                            element_id("agent-full-annotation"),
                            ui_text::text!("Show all").to_string(),
                            &tool.id,
                            cx,
                        ))
                    })
                    .when_some(raw_log, |this, log| {
                        let view = self.this.clone();
                        this.child(
                            scene::SceneButton::new(
                                SharedString::from(element_id("agent-raw-log")),
                                ui_text::text!("Raw log"),
                                scene::SceneButtonStyle::Ghost,
                            )
                            .on_click(Some(std::rc::Rc::new(
                                move |window, cx| {
                                    view.update(cx, |this, cx| {
                                        this.open_text_in_tab(log.to_string(), window, cx)
                                    })
                                    .log_err();
                                },
                            ))),
                        )
                    }),
            )
            .into_any_element()
    }

    pub(super) fn render_show_full(
        &self,
        id: String,
        label: String,
        tool_id: &str,
        cx: &Context<Self>,
    ) -> impl IntoElement {
        let tool_id = tool_id.to_string();
        let muted = cx.theme().colors().text_muted;
        div()
            .id(SharedString::from(id))
            .h(px(BLOB_AFFORDANCE_HEIGHT))
            .flex_none()
            .flex()
            .items_center()
            .text_size(px(TOOL_TEXT_SIZE))
            .text_color(text_faint(cx))
            .cursor_pointer()
            .hover(|style| style.text_color(muted))
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.full_output.insert(tool_id.clone());
                cx.notify();
            }))
    }

    pub(super) fn render_new_chat(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let (project_name, agent_name) = {
            let session = self.session.read(cx);
            let project_name: SharedString = session
                .metadata()
                .cwd
                .file_name()
                .map(|name| name.to_string_lossy().into_owned().into())
                .unwrap_or_default();
            (
                project_name,
                agent_spi::agent_registry(cx).display_name(session.kind()),
            )
        };
        let provider_issue = self.render_provider_issue(cx);
        let view = cx.entity().downgrade();
        let welcome = provider_issue.is_none().then(|| {
            scene::OrbitEmptyState::new(project_name, agent_name).on_suggestion(std::rc::Rc::new(
                move |suggestion, window, cx| {
                    view.update(cx, |this, cx| this.fill_composer(suggestion, window, cx))
                        .log_err();
                },
            ))
        });
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .items_center()
                    .justify_center()
                    .when(self.docked && self.side_pane.is_none(), |this| {
                        this.bg(cx.theme().colors().editor_background)
                    })
                    .child(
                        v_flex()
                            .w_full()
                            .max_w(px(COMPOSER_WIDTH))
                            .p(px(16.))
                            .gap(px(12.))
                            .children(welcome)
                            .children(provider_issue),
                    ),
            )
            .child(
                h_flex().w_full().justify_center().child(
                    v_flex()
                        .w_full()
                        .max_w(px(COMPOSER_WIDTH))
                        .px(px(12.))
                        .pt(px(8.))
                        .pb(px(8.))
                        .child(self.render_pill(window, cx))
                        .child(
                            h_flex()
                                .h(px(24.))
                                .px(px(10.))
                                .child(
                                    h_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(8.))
                                        .children(self.render_agent_update(cx)),
                                )
                                .children(self.render_move_to_panel(cx)),
                        ),
                ),
            )
            .into_any_element()
    }
}
