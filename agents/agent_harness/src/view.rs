use ui_text::SharedString;

/// The label of a tool that controls another agent, filled with the tool's name.
pub const AGENT_CONTROL_TOOL: &str = "Agent control: {tool}";

pub fn single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn plural(count: usize, one: SharedString, many: SharedString) -> String {
    if count == 1 {
        one.to_string()
    } else {
        many.to_string()
    }
}

fn search_detail(pattern: &str, path: Option<&str>) -> String {
    match path {
        Some(path) => {
            ui_text::text!("{pattern} in {path}", pattern = pattern, path = path).to_string()
        }
        None => pattern.to_owned(),
    }
}

pub fn tool_chip_content(call: &crate::ToolCall) -> (SharedString, String) {
    let (label, detail) = tool_chip_content_raw(call);
    (label, single_line(&detail))
}

fn tool_chip_content_raw(call: &crate::ToolCall) -> (SharedString, String) {
    use crate::ToolCall;
    match call {
        ToolCall::Exec { command } => (ui_text::text!("Run"), command.clone()),
        ToolCall::ReadFile { path } => (ui_text::text!("Read"), path.clone()),
        ToolCall::WriteFile { path, .. } => (ui_text::text!("Write"), path.clone()),
        ToolCall::EditFile { path, .. } => (ui_text::text!("Edit"), path.clone()),
        ToolCall::ApplyPatch { path } => (
            ui_text::text!("Patch"),
            path.clone()
                .unwrap_or_else(|| ui_text::text!("workspace").to_string()),
        ),
        ToolCall::Search { pattern, path } => (
            ui_text::text!("Search"),
            search_detail(pattern, path.as_deref()),
        ),
        ToolCall::Glob { pattern } => (ui_text::text!("Glob"), pattern.clone()),
        ToolCall::WebFetch { url, .. } => (ui_text::text!("Fetch"), url.clone()),
        ToolCall::WebSearch { query } => (ui_text::text!("Web"), query.clone()),
        ToolCall::Todo { items } => {
            let done = items.iter().filter(|i| i.done).count();
            (
                ui_text::text!("Todo"),
                ui_text::text!("{done}/{total} done", done = done, total = items.len()).to_string(),
            )
        }
        ToolCall::Mcp { server, tool, .. } => ("MCP".into(), format!("{server} · {tool}")),
        ToolCall::Unknown { name, .. } => match name.strip_prefix("Agent: ") {
            Some(description) => (ui_text::text!("Agent"), description.to_owned()),
            None if name == "Agent" => (ui_text::text!("Agent"), String::new()),
            None => (ui_text::text!("Tool"), name.to_owned()),
        },
    }
}

pub fn tool_group_summary(tools: &[(&crate::ToolCall, bool)]) -> String {
    use crate::ToolCall;
    let mut commands = 0usize;
    let mut edited: Vec<&str> = Vec::new();
    let mut reads = 0usize;
    let mut searches = 0usize;
    let mut fetches = 0usize;
    let mut todos = 0usize;
    let mut other = 0usize;
    let mut failed = 0usize;
    for &(call, is_error) in tools {
        if is_error {
            failed += 1;
        }
        match call {
            ToolCall::Exec { .. } => commands += 1,
            ToolCall::WriteFile { path, .. } | ToolCall::EditFile { path, .. } => {
                if !edited.contains(&path.as_str()) {
                    edited.push(path);
                }
            }
            ToolCall::ApplyPatch { path } => {
                let p = path.as_deref().unwrap_or("patch");
                if !edited.contains(&p) {
                    edited.push(p);
                }
            }
            ToolCall::ReadFile { .. } => reads += 1,
            ToolCall::Search { .. } | ToolCall::Glob { .. } | ToolCall::WebSearch { .. } => {
                searches += 1
            }
            ToolCall::WebFetch { .. } => fetches += 1,
            ToolCall::Todo { .. } => todos += 1,
            ToolCall::Mcp { .. } | ToolCall::Unknown { .. } => other += 1,
        }
    }
    let mut segments: Vec<String> = Vec::new();
    if commands > 0 {
        segments.push(plural(
            commands,
            ui_text::text!("ran 1 command"),
            ui_text::text!("ran {count} commands", count = commands),
        ));
    }
    if !edited.is_empty() {
        segments.push(plural(
            edited.len(),
            ui_text::text!("edited 1 file"),
            ui_text::text!("edited {count} files", count = edited.len()),
        ));
    }
    if reads > 0 {
        segments.push(plural(
            reads,
            ui_text::text!("read 1 file"),
            ui_text::text!("read {count} files", count = reads),
        ));
    }
    if searches > 0 {
        segments.push(plural(
            searches,
            ui_text::text!("searched 1 time"),
            ui_text::text!("searched {count} times", count = searches),
        ));
    }
    if fetches > 0 {
        segments.push(plural(
            fetches,
            ui_text::text!("fetched 1 page"),
            ui_text::text!("fetched {count} pages", count = fetches),
        ));
    }
    if todos > 0 {
        segments.push(ui_text::text!("updated todos").to_string());
    }
    if other > 0 {
        segments.push(plural(
            other,
            ui_text::text!("called 1 tool"),
            ui_text::text!("called {count} tools", count = other),
        ));
    }
    if segments.is_empty() {
        segments.push(plural(
            tools.len(),
            ui_text::text!("1 tool"),
            ui_text::text!("{count} tools", count = tools.len()),
        ));
    }
    if failed > 0 {
        segments.push(ui_text::text!("{count} failed", count = failed).to_string());
    }
    let mut summary = segments.join(" · ");
    if let Some(first) = summary.get(0..1) {
        let upper = first.to_uppercase();
        summary.replace_range(0..1, &upper);
    }
    summary
}

pub fn tool_call_text(call: &crate::ToolCall) -> String {
    use crate::ToolCall;
    match call {
        ToolCall::Exec { command } => command.clone(),
        ToolCall::ReadFile { path } => path.clone(),
        ToolCall::WriteFile { path, content } => match content {
            Some(content) => format!("{path}\n{content}"),
            None => path.clone(),
        },
        ToolCall::EditFile { path, .. } => path.clone(),
        ToolCall::ApplyPatch { path } => path
            .clone()
            .unwrap_or_else(|| ui_text::text!("workspace").to_string()),
        ToolCall::Search { pattern, path } => search_detail(pattern, path.as_deref()),
        ToolCall::Glob { pattern } => pattern.clone(),
        ToolCall::WebFetch { url, prompt } => match prompt {
            Some(prompt) => format!("{url}\n{prompt}"),
            None => url.clone(),
        },
        ToolCall::WebSearch { query } => query.clone(),
        ToolCall::Todo { items } => items
            .iter()
            .map(|item| {
                let mark = match item.status() {
                    crate::TodoStatus::Completed => "[x]",
                    crate::TodoStatus::InProgress => "[~]",
                    crate::TodoStatus::Pending => "[ ]",
                };
                format!("{mark} {}", item.text)
            })
            .collect::<Vec<_>>()
            .join("\n"),
        ToolCall::Mcp {
            server,
            tool,
            input,
        } => match input {
            Some(input) => format!(
                "{server} · {tool}\n{}",
                serde_json::to_string_pretty(input).unwrap_or_default()
            ),
            None => format!("{server} · {tool}"),
        },
        ToolCall::Unknown { name, input } => match input {
            Some(input) => format!(
                "{name}\n{}",
                serde_json::to_string_pretty(input).unwrap_or_default()
            ),
            None => name.clone(),
        },
    }
}

pub fn default_model(models: &[crate::Model]) -> Option<&crate::Model> {
    models.first()
}

/// An explicit selection never silently becomes a different model after refresh.
pub fn selected_catalog_model<'a>(
    models: &'a [crate::Model],
    selected: Option<&str>,
) -> Option<&'a crate::Model> {
    match selected {
        Some(id) => models.iter().find(|model| model.id == id).or_else(|| {
            let (base, size) = crate::catalog::split_context_size(id);
            size.and_then(|_| models.iter().find(|model| model.id == base))
        }),
        None => default_model(models),
    }
}

pub fn default_reasoning(ladder: &[crate::ReasoningLevel]) -> Option<crate::ReasoningLevel> {
    if ladder.contains(&crate::ReasoningLevel::High) {
        return Some(crate::ReasoningLevel::High);
    }
    if ladder.contains(&crate::ReasoningLevel::Medium) {
        return Some(crate::ReasoningLevel::Medium);
    }
    ladder.first().copied()
}

pub fn clamp_reasoning(
    level: Option<crate::ReasoningLevel>,
    ladder: &[crate::ReasoningLevel],
) -> Option<crate::ReasoningLevel> {
    match level {
        Some(level) if ladder.contains(&level) => Some(level),
        _ => default_reasoning(ladder),
    }
}

pub fn permission_label(mode: crate::PermissionMode) -> SharedString {
    crate::default_permission_label(mode)
}

pub fn permission_description(mode: crate::PermissionMode) -> SharedString {
    crate::default_permission_description(mode)
}

pub fn reasoning_label(level: crate::ReasoningLevel) -> SharedString {
    match level {
        crate::ReasoningLevel::Minimal => ui_text::text!("Minimal"),
        crate::ReasoningLevel::Low => ui_text::text!("Low"),
        crate::ReasoningLevel::Medium => ui_text::text!("Medium"),
        crate::ReasoningLevel::High => ui_text::text!("High"),
        crate::ReasoningLevel::XHigh => ui_text::text!("X-High"),
        crate::ReasoningLevel::Max => ui_text::text!("Max"),
        crate::ReasoningLevel::Ultra => "Ultra".into(),
        crate::ReasoningLevel::Ultracode => "Ultracode".into(),
        crate::ReasoningLevel::Ultrathink => "Ultrathink".into(),
    }
}

/// Harnesses apply some options blindly, so picks a model no longer offers must be dropped.
pub fn offered_options(
    model: &crate::Model,
    mut selections: serde_json::Map<String, serde_json::Value>,
) -> serde_json::Map<String, serde_json::Value> {
    selections.retain(|id, choice| {
        model.options.iter().any(|option| {
            option.id == *id
                && choice
                    .as_str()
                    .is_some_and(|choice| option.choices.iter().any(|c| c.id == choice))
        })
    });
    selections
}

pub fn fast_mode_values(option: &crate::ModelOption) -> Option<(&str, &str)> {
    let has = |id: &str| option.choices.iter().any(|choice| choice.id == id);
    let on = if matches!(option.id.as_str(), "fastMode" | "fast_mode") && has("on") {
        "on"
    } else if option.id == "fast" && has("true") {
        "true"
    } else if has("fast") {
        "fast"
    } else {
        return None;
    };
    let off = if option.default_choice != on && has(&option.default_choice) {
        option.default_choice.as_str()
    } else {
        option
            .choices
            .iter()
            .map(|choice| choice.id.as_str())
            .find(|id| *id != on)?
    };
    Some((on, off))
}
