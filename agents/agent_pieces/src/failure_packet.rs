use std::{collections::HashSet, sync::LazyLock};

use agent_spi::{Addition, PieceId, ResultTransform, ToolCall, ToolResult, TransformContext};
use agent_symbols::{ExpectedLine, SymbolBody, SymbolResolver};
use anyhow::Result;
use async_trait::async_trait;
use regex::Regex;

use crate::cargo_command::{CargoCommand, cargo_failed};

pub const FAILURE_PACKET: &str = "failure_packet";
const TITLE: &str = "Failure context";
const MAX_ERRORS: usize = 3;
pub const MAX_PACKET_TOKENS: u64 = 800;
const BYTES_PER_TOKEN: usize = 4;

/// Adds the function around each compile error or panic, so that the model can fix it without
/// spending a step on reading the file.
pub(crate) struct FailurePacket {
    pub(crate) resolver: Option<SymbolResolver>,
}

#[async_trait]
impl ResultTransform for FailurePacket {
    fn id(&self) -> PieceId {
        FAILURE_PACKET.into()
    }

    fn applies_to(&self, call: &ToolCall) -> bool {
        matches!(call, ToolCall::Exec { command } if CargoCommand::find(command).is_some())
    }

    async fn transform(
        &self,
        context: &TransformContext,
        _: &ToolCall,
        result: &ToolResult,
    ) -> Result<Option<Addition>> {
        if !cargo_failed(result.raw(), result.is_error()) {
            return Ok(None);
        }
        let failures = parse_failures(result.raw());
        let mut located = Vec::new();
        for failure in failures {
            let mut body = None;
            if let Some(resolver) = &self.resolver {
                for site in &failure.sites {
                    body = enclosing(resolver, context, site, failure.is_panic).await;
                    if body.is_some() {
                        break;
                    }
                }
            }
            located.push((failure, body));
        }
        let max_tokens = context.max_tokens.min(MAX_PACKET_TOKENS) as usize;
        let text = render(&located, max_tokens * BYTES_PER_TOKEN);
        Ok((!text.is_empty()).then(|| Addition {
            title: TITLE.into(),
            text,
        }))
    }
}

async fn enclosing(
    resolver: &SymbolResolver,
    context: &TransformContext,
    site: &Site,
    is_panic: bool,
) -> Option<(u32, SymbolBody)> {
    // A panic names a line without quoting it. Without the quote, an error's line number could
    // point into a file that has changed since.
    if site.text.is_none() && !is_panic {
        return None;
    }
    let line = ExpectedLine {
        line: site.line,
        text: site.text.clone().unwrap_or_default(),
        cut: site.text.is_none(),
    };
    match resolver
        .enclosing(
            context.working_directory.clone(),
            site.path.clone(),
            vec![line],
        )
        .await
    {
        Ok(found) => Some((site.line, found.into_iter().next()??)),
        Err(error) => {
            // Errors inside dependencies and the standard library end up here.
            log::debug!("no failure context for {}: {error:#}", site.path);
            None
        }
    }
}

/// A place in the source that a failure points at.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct Site {
    path: String,
    line: u32,
    column: u32,
    /// The source line as the compiler printed it, which shows whether the file changed since.
    text: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Failure {
    headline: String,
    /// The place to show first comes first: for an error inside a macro, that is the call.
    sites: Vec<Site>,
    notes: Vec<String>,
    is_panic: bool,
}

fn pattern(pattern: &str) -> Option<Regex> {
    Regex::new(pattern)
        .inspect_err(|error| log::error!("invalid failure pattern: {error}"))
        .ok()
}

static ANSI: LazyLock<Option<Regex>> = LazyLock::new(|| pattern(r"\x1b\[[0-9;]*m"));
static HEADLINE: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"^error(\[[A-Za-z0-9_:]+\])?: "));
static LOCATION: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"^\s*(?:-->|:::) (.+?):(\d+):(\d+)$"));
static SOURCE_LINE: LazyLock<Option<Regex>> =
    LazyLock::new(|| pattern(r"^\s*(\d+)\s(?:\||[-+~])(.*)$"));
static PANIC: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(r"^thread '(.+?)'(?: \(\d+\))? panicked at (?:'(.*)', )?(.+?):(\d+):(\d+):?$")
});

fn parse_failures(output: &str) -> Vec<Failure> {
    let output = match ANSI.as_ref() {
        Some(ansi) => ansi.replace_all(output, ""),
        None => output.into(),
    };
    let lines = output.lines().collect::<Vec<_>>();
    let mut failures = Vec::new();
    let mut unlocated = Vec::new();
    let mut seen = HashSet::new();
    let mut index = 0;
    while let Some(line) = lines.get(index) {
        let parsed = if HEADLINE
            .as_ref()
            .is_some_and(|headline| headline.is_match(line))
        {
            parse_diagnostic(&lines[index..])
        } else if let Some(panic) = parse_panic(&lines[index..]) {
            panic
        } else {
            index += 1;
            continue;
        };
        let (failure, consumed) = parsed;
        index += consumed.max(1);
        if is_summary(&failure.headline) {
            continue;
        }
        // Cargo reports the same error for the library and for its tests.
        if !seen.insert((failure.headline.clone(), failure.sites.first().cloned())) {
            continue;
        }
        if failure.sites.is_empty() {
            unlocated.push(failure);
        } else {
            failures.push(failure);
        }
    }
    if failures.is_empty() {
        failures = unlocated;
    }
    failures.truncate(MAX_ERRORS);
    failures
}

fn is_summary(headline: &str) -> bool {
    [
        "error: could not compile",
        "error: aborting due to",
        "error: test failed",
        "error: build failed",
        "error: doctest failed",
    ]
    .iter()
    .any(|summary| headline.starts_with(summary))
        || (headline.starts_with("error: ") && headline.contains(" target failed"))
}

fn parse_diagnostic(lines: &[&str]) -> (Failure, usize) {
    let mut sites = Vec::<Site>::new();
    let mut notes = Vec::new();
    let mut macro_call = None;
    let mut current_path = None;
    let mut last_source = None;
    let mut in_children = false;
    let mut consumed = 1;
    let headline = lines.first().copied().unwrap_or_default().to_string();
    for line in lines.iter().skip(1) {
        // A diagnostic ends at a blank line, or where cargo's own output continues.
        if line.trim().is_empty()
            || HEADLINE
                .as_ref()
                .is_some_and(|headline| headline.is_match(line))
        {
            break;
        }
        consumed += 1;
        if let Some(captures) = LOCATION
            .as_ref()
            .and_then(|location| location.captures(line))
        {
            let path = captures[1].to_string();
            current_path = Some(path.clone());
            last_source = None;
            if !in_children
                && sites.is_empty()
                && let (Ok(line), Ok(column)) = (captures[2].parse(), captures[3].parse())
            {
                sites.push(Site {
                    path,
                    line,
                    column,
                    text: None,
                });
            }
            continue;
        }
        let trimmed = line.trim_start();
        let child = trimmed.strip_prefix("= ").unwrap_or(trimmed);
        if ["note: ", "help: "]
            .iter()
            .any(|prefix| child.starts_with(prefix))
        {
            in_children |= !line.starts_with(' ');
            notes.push(child.to_string());
            continue;
        }
        if let Some(captures) = SOURCE_LINE
            .as_ref()
            .and_then(|source| source.captures(line))
            && let Ok(number) = captures[1].parse::<u32>()
        {
            let text = Some(captures[2].to_string());
            if let Some(site) = sites.first_mut()
                && !in_children
                && site.text.is_none()
                && site.line == number
                && current_path.as_ref() == Some(&site.path)
            {
                site.text = text.clone();
            }
            last_source = Some((number, text));
            continue;
        }
        if line.contains("in this macro invocation")
            && macro_call.is_none()
            && let (Some(path), Some((line, text))) = (current_path.clone(), last_source.clone())
        {
            macro_call = Some(Site {
                path,
                line,
                column: 1,
                text,
            });
        }
    }
    if let Some(call) = macro_call {
        sites.insert(0, call);
    }
    (
        Failure {
            headline,
            sites,
            notes,
            is_panic: false,
        },
        consumed,
    )
}

fn parse_panic(lines: &[&str]) -> Option<(Failure, usize)> {
    let captures = PANIC.as_ref()?.captures(lines.first()?)?;
    let site = Site {
        path: captures[3].to_string(),
        line: captures[4].parse().ok()?,
        column: captures[5].parse().ok()?,
        text: None,
    };
    let mut notes = Vec::new();
    let mut consumed = 1;
    for line in lines.iter().skip(1) {
        if line.trim().is_empty()
            || line.starts_with("note: ")
            || line.starts_with("stack backtrace:")
            || line.starts_with("---- ")
        {
            break;
        }
        consumed += 1;
        notes.push(line.to_string());
    }
    let mut headline = format!("panic in `{}`", &captures[1]);
    if let Some(message) = captures.get(2) {
        headline = format!("{headline}: {}", message.as_str());
    }
    Some((
        Failure {
            headline,
            sites: vec![site],
            notes,
            is_panic: true,
        },
        consumed,
    ))
}

fn render(failures: &[(Failure, Option<(u32, SymbolBody)>)], max_bytes: usize) -> String {
    let mut text = String::new();
    let mut shown = HashSet::new();
    for (index, (failure, body)) in failures.iter().enumerate() {
        let remaining = max_bytes.saturating_sub(text.len());
        let quota = remaining / (failures.len() - index);
        let mut section = String::new();
        if index > 0 {
            section.push('\n');
        }
        push_cut(&mut section, &failure.headline, quota / 3);
        for (index, site) in failure.sites.iter().enumerate() {
            let label = if index + 1 < failure.sites.len() {
                "macro call at"
            } else {
                "at"
            };
            push_cut(
                &mut section,
                &format!("{label} {}:{}:{}", site.path, site.line, site.column),
                quota / 4,
            );
        }
        for note in &failure.notes {
            if section.len() + note.len() > quota / 2 {
                break;
            }
            push_cut(&mut section, note, quota / 2);
        }
        if let Some((line, body)) = body {
            let symbol = &body.symbol;
            let heading = format!(
                "in {} ({}:{}-{})",
                symbol.name, symbol.path, symbol.start_line, symbol.end_line
            );
            if shown.insert(symbol.clone()) {
                push_cut(&mut section, &format!("{heading}:"), quota / 4);
                let left = quota.saturating_sub(section.len());
                section.push_str(&body_window(body, *line, left));
            } else {
                push_cut(&mut section, &format!("{heading}, shown above"), quota / 4);
            }
        }
        if section.len() > quota {
            section.truncate(floor_boundary(&section, quota.saturating_sub(1)));
            section.push('\n');
        }
        text.push_str(&section);
    }
    text.truncate(text.trim_end().len());
    text
}

fn floor_boundary(text: &str, index: usize) -> usize {
    let mut index = index.min(text.len());
    while !text.is_char_boundary(index) {
        index -= 1;
    }
    index
}

fn push_cut(section: &mut String, line: &str, max_bytes: usize) {
    section.push_str(&line[..floor_boundary(line, max_bytes)]);
    section.push('\n');
}

/// The lines around `line` that fit, so that a long function still shows where it failed.
fn body_window(body: &SymbolBody, line: u32, max_bytes: usize) -> String {
    const ELLIPSIS: &str = "...\n";
    let rows = (body.symbol.start_line..)
        .zip(&body.lines)
        .map(|(number, text)| format!("{number}: {text}\n"))
        .collect::<Vec<_>>();
    let failing =
        (line.saturating_sub(body.symbol.start_line) as usize).min(rows.len().saturating_sub(1));
    let budget = max_bytes.saturating_sub(2 * ELLIPSIS.len());
    let Some(row) = rows.get(failing).filter(|row| row.len() <= budget) else {
        return String::new();
    };
    let mut used = row.len();
    let (mut start, mut end) = (failing, failing + 1);
    loop {
        let mut grew = false;
        if let Some(row) = start.checked_sub(1).and_then(|index| rows.get(index))
            && used + row.len() <= budget
        {
            used += row.len();
            start -= 1;
            grew = true;
        }
        if let Some(row) = rows.get(end)
            && used + row.len() <= budget
        {
            used += row.len();
            end += 1;
            grew = true;
        }
        if !grew {
            break;
        }
    }
    let mut window = String::new();
    if start > 0 {
        window.push_str(ELLIPSIS);
    }
    window.extend(rows[start..end].iter().map(String::as_str));
    if end < rows.len() {
        window.push_str(ELLIPSIS);
    }
    window
}

#[cfg(test)]
mod tests;
