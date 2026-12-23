use std::{collections::HashSet, fmt::Write as _, path::Path};

use agent_spi::CancellationToken;
use agent_symbols::{ProjectFile, SearchRow};
use anyhow::{Context as _, Result, ensure};
use futures::FutureExt as _;
use gpui::{AsyncApp, Entity};
use language::{Buffer, BufferEditSource, Point, ToPoint as _};
use project::{
    Project, ProjectPath,
    search::{SearchQuery, SearchResult},
};
use serde::Deserialize;
use util::paths::PathMatcher;

use crate::BufferEdit;

const MAX_MATCHES: usize = 100;
const MAX_RANGE_LINES: u32 = 1000;
const MAX_RANGE_BYTES: usize = 64 * 1024;
const MAX_NEW_FILE_BYTES: usize = 1024 * 1024;
const MAX_SAVES_BEFORE_EDIT: usize = 5;

#[derive(Deserialize)]
pub(crate) struct SearchInput {
    pattern: String,
    path: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct ReadRangeInput {
    pub(crate) path: String,
    start_line: u32,
    end_line: u32,
}

#[derive(Deserialize)]
pub(crate) struct CreateFileInput {
    pub(crate) path: String,
    content: String,
}

/// The buffers this turn changed. Holding them keeps their undo history even when no editor
/// shows the file.
#[derive(Default)]
pub(crate) struct EditedBuffers(HashSet<Entity<Buffer>>);

impl EditedBuffers {
    /// Saves what changed since, such as the person's own edits to a file the agent also edited.
    pub(crate) async fn save(
        &self,
        project: &Entity<Project>,
        cx: &mut AsyncApp,
    ) -> Result<String> {
        for buffer in &self.0 {
            if buffer.read_with(cx, |buffer, _| buffer.is_dirty()) {
                save(project, buffer, cx).await?;
            }
        }
        Ok(String::new())
    }
}

async fn save(project: &Entity<Project>, buffer: &Entity<Buffer>, cx: &mut AsyncApp) -> Result<()> {
    ensure!(
        !buffer.read_with(cx, |buffer, _| buffer.has_conflict()),
        "the file changed on disk while its editor has unsaved edits; the person has to resolve that first"
    );
    project
        .update(cx, |project, cx| project.save_buffer(buffer.clone(), cx))
        .await
        .context("the file could not be saved")
}

pub(crate) async fn edit(
    project: &Entity<Project>,
    file: &ProjectFile,
    input: BufferEdit,
    edited: &mut EditedBuffers,
    cx: &mut AsyncApp,
) -> Result<String> {
    let buffer = file.open(project, cx).await?;
    // Saved apart from the agent's edit, so that the change ledger can tell the two apart. The
    // person can type during a save, and that text has to be saved apart too.
    for _ in 0..MAX_SAVES_BEFORE_EDIT {
        if !buffer.read_with(cx, |buffer, _| buffer.is_dirty()) {
            break;
        }
        save(project, &buffer, cx).await?;
    }
    buffer.update(cx, |buffer, cx| {
        ensure!(buffer.capability().editable(), "editor buffer is read-only");
        ensure!(
            !buffer.is_dirty(),
            "the person is typing in this file, so nothing was changed; try again"
        );
        ensure!(
            !buffer.has_conflict(),
            "the file changed on disk while its editor has unsaved edits"
        );
        ensure!(
            !input.old_text.is_empty(),
            "the replaced text must be nonempty"
        );
        let source = buffer.text();
        let mut ranges = source.match_indices(&input.old_text);
        let (start, matched) = ranges
            .next()
            .context("the replaced text is no longer present")?;
        ensure!(ranges.next().is_none(), "the replaced text is ambiguous");
        buffer.finalize_last_transaction();
        buffer.start_transaction();
        buffer.edit([(start..start + matched.len(), input.new_text)], None, cx);
        buffer.end_transaction_with_source(BufferEditSource::Agent, cx);
        buffer.finalize_last_transaction();
        Ok(())
    })?;
    edited.0.insert(buffer.clone());
    save(project, &buffer, cx).await?;
    Ok("Updated and saved the file".into())
}

pub(crate) async fn create_file(
    project: &Entity<Project>,
    file: &ProjectFile,
    input: CreateFileInput,
    edited: &mut EditedBuffers,
    cx: &mut AsyncApp,
) -> Result<String> {
    ensure!(
        input.content.len() <= MAX_NEW_FILE_BYTES,
        "the content is larger than 1 MiB"
    );
    let filesystem = project.read_with(cx, |project, _| {
        project.is_local().then(|| project.fs().clone())
    });
    let exists = match filesystem {
        Some(filesystem) => filesystem.metadata(&file.absolute_path).await?.is_some(),
        None => project.read_with(cx, |project, cx| {
            project.entry_for_path(&file.project_path, cx).is_some()
        }),
    };
    ensure!(
        !exists && file.open_buffer(project, cx).is_none(),
        "the file already exists"
    );
    let buffer = project
        .update(cx, |project, cx| {
            project.open_buffer(file.project_path.clone(), cx)
        })
        .await?;
    buffer.update(cx, |buffer, cx| {
        buffer.start_transaction();
        buffer.set_text(input.content, cx);
        buffer.end_transaction_with_source(BufferEditSource::Agent, cx);
        buffer.finalize_last_transaction();
    });
    edited.0.insert(buffer.clone());
    save(project, &buffer, cx).await?;
    Ok("Created the file".into())
}

pub(crate) async fn read_range(
    project: &Entity<Project>,
    file: &ProjectFile,
    input: ReadRangeInput,
    cx: &mut AsyncApp,
) -> Result<String> {
    ensure!(
        input.start_line >= 1 && input.start_line <= input.end_line,
        "start_line must be at least 1 and not after end_line"
    );
    let buffer = file.open(project, cx).await?;
    buffer.read_with(cx, |buffer, _| {
        let last_row = buffer.max_point().row;
        // A final newline ends the last line rather than starting another.
        let total = if last_row > 0 && buffer.line_len(last_row) == 0 {
            last_row
        } else {
            last_row + 1
        };
        ensure!(input.start_line <= total, "the file has only {total} lines");
        let end = input
            .end_line
            .min(total)
            .min(input.start_line.saturating_add(MAX_RANGE_LINES - 1));
        let mut output = String::new();
        let mut next = input.start_line;
        while next <= end {
            let row = next - 1;
            let text = buffer
                .text_for_range(Point::new(row, 0)..Point::new(row, buffer.line_len(row)))
                .collect::<String>();
            if !output.is_empty() && output.len() + text.len() > MAX_RANGE_BYTES {
                break;
            }
            writeln!(output, "{next}: {}", cut_to(&text, MAX_RANGE_BYTES))?;
            next += 1;
        }
        if next <= total {
            write!(
                output,
                "[showing lines {}-{} of {total}]",
                input.start_line,
                next - 1
            )?;
        }
        Ok(output)
    })
}

fn cut_to(text: &str, max_bytes: usize) -> &str {
    let mut end = text.len().min(max_bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

pub(crate) async fn search(
    project: &Entity<Project>,
    root: &Path,
    input: SearchInput,
    cancellation: &CancellationToken,
    cx: &mut AsyncApp,
) -> Result<String> {
    ensure!(!input.pattern.is_empty(), "the pattern must be nonempty");
    let path_style = project.read_with(cx, |project, cx| project.path_style(cx));
    let path = input
        .path
        .as_deref()
        .map(|path| path.trim_start_matches("./").trim_end_matches('/'))
        .filter(|path| !path.is_empty() && *path != ".");
    let matcher = path
        .map(|path| PathMatcher::new([path], path_style))
        .transpose()
        .context("the path is not a valid glob")?;
    // The project matches globs from a worktree's root, which is not always where the agent works.
    let works_in_root = project.read_with(cx, |project, cx| {
        project
            .visible_worktrees(cx)
            .any(|worktree| *worktree.read(cx).abs_path() == *root)
    });
    let query = SearchQuery::regex(
        &input.pattern,
        false,
        true,
        false,
        true,
        matcher
            .clone()
            .filter(|_| works_in_root)
            .unwrap_or_default(),
        PathMatcher::default(),
        false,
        None,
    )
    .context("the pattern is not a valid regular expression")?;
    let results = project.update(cx, |project, cx| project.search(query, cx));
    let _search = results.task_handle;
    let receiver = results.rx;
    let mut rows = Vec::new();
    let mut truncated = false;
    'results: loop {
        let result = futures::select_biased! {
            () = cancellation.cancelled().fuse() => anyhow::bail!("IDE tool was cancelled"),
            result = receiver.recv().fuse() => result.ok(),
        };
        let (buffer, ranges) = match result {
            None => break,
            Some(SearchResult::Buffer { buffer, ranges }) => (buffer, ranges),
            Some(SearchResult::LimitReached) => {
                truncated = true;
                break;
            }
            Some(SearchResult::WaitingForScan | SearchResult::Searching) => continue,
        };
        let found = cx.update(|cx| {
            let snapshot = buffer.read(cx).snapshot();
            let path = visible_path(project, root, &buffer, cx)?;
            if matcher
                .as_ref()
                .is_some_and(|matcher| !matcher.is_match_std_path(&path))
            {
                return None;
            }
            let path = path.to_string_lossy().replace('\\', "/");
            let mut lines = ranges
                .iter()
                .map(|range| range.start.to_point(&snapshot).row)
                .collect::<Vec<_>>();
            lines.sort_unstable();
            lines.dedup();
            Some(
                lines
                    .into_iter()
                    .take(MAX_MATCHES + 1)
                    .map(|row| {
                        let text = snapshot
                            .text_for_range(
                                Point::new(row, 0)..Point::new(row, snapshot.line_len(row)),
                            )
                            .collect::<String>();
                        SearchRow::new(path.clone(), row + 1, &text).to_string()
                    })
                    .collect::<Vec<_>>(),
            )
        });
        for row in found.into_iter().flatten() {
            if rows.len() == MAX_MATCHES {
                truncated = true;
                break 'results;
            }
            rows.push(row);
        }
    }
    if rows.is_empty() {
        return Ok("No matches".into());
    }
    if truncated {
        rows.push(format!(
            "[truncated: only the first {} matches are shown; narrow the pattern or path]",
            rows.len()
        ));
    }
    Ok(rows.join("\n"))
}

/// The buffer's path below `root`, or `None` for a file these tools may not show.
fn visible_path(
    project: &Entity<Project>,
    root: &Path,
    buffer: &Entity<Buffer>,
    cx: &gpui::App,
) -> Option<std::path::PathBuf> {
    let project = project.read(cx);
    let file = buffer.read(cx).file()?;
    let project_path = ProjectPath {
        worktree_id: file.worktree_id(cx),
        path: file.path().clone(),
    };
    if project
        .entry_for_path(&project_path, cx)
        .is_some_and(|entry| entry.is_external)
    {
        return None;
    }
    let absolute = project.absolute_path(&project_path, cx)?;
    let relative = absolute.strip_prefix(root).ok()?;
    let is_git_metadata = relative
        .components()
        .any(|component| component.as_os_str().eq_ignore_ascii_case(".git"));
    (!is_git_metadata).then(|| relative.to_path_buf())
}
