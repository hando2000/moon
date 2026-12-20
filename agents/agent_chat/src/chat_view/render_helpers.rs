use super::*;

pub(crate) fn code_font(cx: &App) -> Font {
    ThemeSettings::get_global(cx).buffer_font.clone()
}

pub(super) fn code_text_style(cx: &App) -> TextStyleRefinement {
    let font = code_font(cx);
    TextStyleRefinement {
        font_family: Some(font.family),
        font_features: Some(font.features),
        font_fallbacks: font.fallbacks,
        font_weight: Some(font.weight),
        font_style: Some(font.style),
        ..Default::default()
    }
}

pub(super) fn render_diagram(diagram: Diagram, view: WeakEntity<ChatView>) -> AnyElement {
    let Diagram::Ready {
        image,
        width,
        height,
    } = diagram
    else {
        return gpui::Empty.into_any_element();
    };
    div()
        .id(SharedString::from(format!("agent-diagram-{}", image.id())))
        .w_full()
        .max_w(px(width))
        .mx_auto()
        .max_h(px(DIAGRAM_MAX_HEIGHT))
        .aspect_ratio(width / height.max(1.))
        .cursor_pointer()
        .child(
            img(image.clone())
                .size_full()
                .object_fit(ObjectFit::Contain),
        )
        .on_click(move |_, window, cx| {
            cx.stop_propagation();
            let image = image.clone();
            view.update(cx, |this, cx| this.open_image_data(image, window, cx))
                .ok();
        })
        .into_any_element()
}

pub(super) fn format_bytes(bytes: usize) -> String {
    if bytes < 1024 {
        format!("{bytes} B")
    } else if bytes < 1024 * 1024 {
        format!("{:.0} KB", bytes as f64 / 1024.)
    } else {
        format!("{:.1} MB", bytes as f64 / (1024. * 1024.))
    }
}

pub(super) fn subagent_title(call: &ToolCall) -> SharedString {
    let (name, input) = match call {
        ToolCall::Unknown { name, input } => (name.as_str(), input.as_ref()),
        ToolCall::Mcp { tool, input, .. } => (tool.as_str(), input.as_ref()),
        _ => return ui_text::text!("Subagent"),
    };
    let candidates = [
        Some(name),
        input.and_then(|input| input.get("description")?.as_str()),
        input.and_then(|input| input.get("prompt")?.as_str()),
    ];
    candidates
        .into_iter()
        .flatten()
        .map(|text| view::single_line(text.strip_prefix("Agent").unwrap_or(text)))
        .map(|text| text.trim_start_matches(':').trim().to_string())
        .find(|text| !text.is_empty())
        .map_or_else(|| ui_text::text!("Subagent"), Into::into)
}

pub(super) fn icon(name: IconName, size: f32) -> Svg {
    svg().path(name.path()).size(px(size)).flex_none()
}

pub(super) fn detail_separator() -> impl IntoElement {
    div().h(px(DETAIL_SEPARATOR)).flex_none()
}

pub(super) fn detail_lines(
    lines: Vec<String>,
    hidden: usize,
    color: Hsla,
    font: Font,
) -> impl IntoElement {
    v_flex()
        .w_full()
        .min_w_0()
        .overflow_hidden()
        .py(px(6.))
        .font(font)
        .text_size(px(TOOL_TEXT_SIZE))
        .children(lines.into_iter().map(move |line| {
            div()
                .h(px(OUTPUT_LINE_HEIGHT))
                .w_full()
                .min_w_0()
                .flex()
                .items_center()
                .text_color(color)
                .child(div().w_full().min_w_0().truncate().child(line))
        }))
        .when(hidden > 0, |this| {
            this.child(
                div()
                    .h(px(OUTPUT_LINE_HEIGHT))
                    .flex()
                    .items_center()
                    .text_size(px(TOOL_TEXT_SIZE))
                    .text_color(color)
                    .child(ui_text::text!("… {count} more lines", count = hidden)),
            )
        })
}

#[derive(Debug, PartialEq)]
pub(super) struct ClippedLines {
    pub(super) lines: Vec<String>,
    pub(super) hidden: usize,
}

pub(super) fn wrapped_line_count(line: &str, columns: usize) -> usize {
    line.chars().count().div_ceil(columns).max(1)
}

pub(super) fn clip_lines(text: &str, columns: usize, max_lines: usize) -> ClippedLines {
    let mut lines = Vec::new();
    let mut hidden = 0;
    for line in text.trim_end().lines() {
        if lines.len() >= max_lines {
            hidden += wrapped_line_count(line, columns);
            continue;
        }
        let mut rest = line;
        loop {
            let split = rest
                .char_indices()
                .nth(columns)
                .map_or(rest.len(), |(index, _)| index);
            let (chunk, tail) = rest.split_at(split);
            lines.push(chunk.to_string());
            rest = tail;
            if rest.is_empty() {
                break;
            }
            if lines.len() >= max_lines {
                hidden += wrapped_line_count(rest, columns);
                break;
            }
        }
    }
    ClippedLines { lines, hidden }
}

pub(super) fn plain_code_block_renderer() -> CodeBlockRenderer {
    CodeBlockRenderer::Custom {
        render: Arc::new(|_, _, _, _, _, _| div().w_full()),
        transform: None,
        hide_body: None,
    }
}

pub(super) fn tool_icon(call: &ToolCall) -> IconName {
    match call {
        ToolCall::Exec { .. } => IconName::AgentTerminal,
        ToolCall::ReadFile { .. } | ToolCall::ApplyPatch { .. } => IconName::AgentDocument,
        ToolCall::WriteFile { .. } => IconName::AgentDocumentAdd,
        ToolCall::EditFile { .. } => IconName::AgentPen,
        ToolCall::Search { .. } => IconName::AgentMagnifer,
        ToolCall::Glob { .. } => IconName::AgentFolderWithFiles,
        ToolCall::WebFetch { .. } | ToolCall::WebSearch { .. } => IconName::AgentGlobal,
        ToolCall::Todo { .. } => IconName::AgentChecklist,
        call if call.is_subagent_spawn() => IconName::AgentBot,
        ToolCall::Unknown { name, .. } if name == "Wait for agents" => IconName::AgentBot,
        ToolCall::Mcp { .. } | ToolCall::Unknown { .. } => IconName::AgentWidget,
    }
}
