//! Looks up symbols in a project on demand, from the text its buffers hold now. There is no
//! index: each lookup reads one file's outline and gives up rather than return a stale answer.

mod project_file;
mod search_row;

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context as _, Result, anyhow, bail};
use futures::{
    SinkExt as _, StreamExt as _,
    channel::{mpsc, oneshot},
};
use gpui::{App, AppContext as _, AsyncApp, Entity, Task, WeakEntity};
use language::{Buffer, BufferSnapshot, OutlineItem, Point};
use project::{Project, ProjectPath};

pub use project_file::{MAX_PROJECT_FILE_BYTES, ProjectFile};
pub use search_row::SearchRow;

const MAX_CACHED_OUTLINES: usize = 64;

/// A symbol in one file. `name` identifies it within the file, and tells apart the methods of
/// different `impl` blocks: `impl Display for Path::fmt` and `impl Debug for Path::fmt`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct SymbolRef {
    pub path: String,
    pub name: String,
    /// 1-based and inclusive. Attributes and doc comments count as part of the symbol.
    pub start_line: u32,
    pub end_line: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SymbolBody {
    pub symbol: SymbolRef,
    pub lines: Vec<String>,
}

/// A line some earlier output showed. A lookup is dropped when the file no longer has this text
/// there, because the line number then points at something else.
#[derive(Clone, Debug)]
pub struct ExpectedLine {
    /// 1-based.
    pub line: u32,
    pub text: String,
    /// Whether `text` is only the start of the line.
    pub cut: bool,
}

impl ExpectedLine {
    fn matches(&self, actual: &str) -> bool {
        // rustc prints tabs as four spaces, and may shift the code to the right.
        let actual = actual.replace('\t', "    ");
        let expected = self.text.replace('\t', "    ");
        let (actual, expected) = (actual.trim(), expected.trim());
        if self.cut {
            return actual.starts_with(expected);
        }
        // Beside a span of several lines, rustc draws a margin such as `| ` before the code.
        expected.strip_suffix(actual).is_some_and(|margin| {
            margin.is_empty()
                || (!actual.is_empty()
                    && margin.ends_with(' ')
                    && margin.chars().all(|character| " /|".contains(character)))
        })
    }
}

/// Sends lookups to the foreground thread, where the project's buffers live.
#[derive(Clone)]
pub struct SymbolResolver {
    requests: mpsc::Sender<Request>,
}

/// Answers a [`SymbolResolver`]'s lookups until it is dropped.
pub struct SymbolSession {
    resolver: SymbolResolver,
    _worker: Task<()>,
}

struct Request {
    root: PathBuf,
    path: String,
    lookup: Lookup,
}

enum Lookup {
    Enclosing {
        lines: Vec<ExpectedLine>,
        response: oneshot::Sender<Result<Vec<Option<SymbolBody>>>>,
    },
    Body {
        name: String,
        response: oneshot::Sender<Result<SymbolBody>>,
    },
}

impl SymbolSession {
    pub fn new(project: &Entity<Project>, cx: &App) -> Self {
        let project = project.downgrade();
        let (requests, mut receiver) = mpsc::channel::<Request>(8);
        let worker = cx.spawn(async move |cx| {
            let mut outlines = OutlineCache::default();
            while let Some(request) = receiver.next().await {
                if request.is_abandoned() {
                    continue;
                }
                request.answer(&project, &mut outlines, cx).await;
            }
        });
        Self {
            resolver: SymbolResolver { requests },
            _worker: worker,
        }
    }

    pub fn resolver(&self) -> &SymbolResolver {
        &self.resolver
    }
}

impl SymbolResolver {
    /// The innermost symbol around each line, or `None` for a line that is outside every symbol
    /// or no longer has its expected text. `path` is relative to `root`.
    pub async fn enclosing(
        &self,
        root: PathBuf,
        path: String,
        lines: Vec<ExpectedLine>,
    ) -> Result<Vec<Option<SymbolBody>>> {
        let (response, reply) = oneshot::channel();
        self.send(root, path, Lookup::Enclosing { lines, response })
            .await?;
        reply.await.context("symbol lookup stopped")?
    }

    /// The text of the symbol called `name`, as [`SymbolRef::name`] spells it. The last part of
    /// the name is enough when only one symbol in the file ends with it.
    pub async fn body(&self, root: PathBuf, path: String, name: String) -> Result<SymbolBody> {
        let (response, reply) = oneshot::channel();
        self.send(root, path, Lookup::Body { name, response })
            .await?;
        reply.await.context("symbol lookup stopped")?
    }

    async fn send(&self, root: PathBuf, path: String, lookup: Lookup) -> Result<()> {
        self.requests
            .clone()
            .send(Request { root, path, lookup })
            .await
            .context("symbol lookup is no longer connected")
    }
}

impl Request {
    fn is_abandoned(&self) -> bool {
        match &self.lookup {
            Lookup::Enclosing { response, .. } => response.is_canceled(),
            Lookup::Body { response, .. } => response.is_canceled(),
        }
    }

    async fn answer(
        self,
        project: &WeakEntity<Project>,
        outlines: &mut OutlineCache,
        cx: &mut AsyncApp,
    ) {
        let outline = async {
            let project = project.upgrade().context("the project was closed")?;
            let file = ProjectFile::resolve(&project, &self.root, &self.path, cx).await?;
            outlines.outline(&project, &file, cx).await
        }
        .await;
        // Sending fails when the caller reached its deadline while the file was being parsed.
        match self.lookup {
            Lookup::Enclosing { lines, response } => {
                let found = outline.map(|outline| {
                    lines
                        .iter()
                        .map(|line| outline.enclosing(&self.path, line))
                        .collect()
                });
                response.send(found).ok();
            }
            Lookup::Body { name, response } => {
                let body = outline.and_then(|outline| outline.body(&self.path, &name));
                response.send(body).ok();
            }
        }
    }
}

struct Symbol {
    name: String,
    rows: std::ops::Range<u32>,
    is_member_line: bool,
    kind: Option<&'static str>,
    position: Point,
}

/// One symbol of a file's outline, for showing a file to a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileSymbol {
    /// As [`SymbolRef::name`] spells it.
    pub name: String,
    /// The keyword that declares it, such as `struct`, when there is one.
    pub kind: Option<&'static str>,
    /// 1-based and inclusive.
    pub start_line: u32,
    pub end_line: u32,
    /// Where its name is, which is where a language server is asked about it.
    pub position: Point,
}

/// The symbols `buffer` holds now, in order. Fields and enum variants are left out.
pub async fn file_symbols(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    absolute_path: &Path,
    cx: &mut AsyncApp,
) -> Result<Vec<FileSymbol>> {
    let snapshot = parsed_snapshot(project, buffer, absolute_path, cx).await?;
    Ok(cx
        .background_spawn(async move {
            symbols(&snapshot)
                .into_iter()
                .filter(|symbol| !symbol.is_member_line)
                .map(|symbol| FileSymbol {
                    name: symbol.name,
                    kind: symbol.kind,
                    start_line: symbol.rows.start + 1,
                    end_line: symbol.rows.end,
                    position: symbol.position,
                })
                .collect()
        })
        .await)
}

struct FileOutline {
    snapshot: BufferSnapshot,
    symbols: Vec<Symbol>,
}

struct CachedOutline {
    // Keeps a file no editor shows open, so that the next lookup needs no parse.
    buffer: Entity<Buffer>,
    version: clock::Global,
    outline: Arc<FileOutline>,
}

#[derive(Default)]
struct OutlineCache(HashMap<ProjectPath, CachedOutline>);

impl OutlineCache {
    async fn outline(
        &mut self,
        project: &Entity<Project>,
        file: &ProjectFile,
        cx: &mut AsyncApp,
    ) -> Result<Arc<FileOutline>> {
        let buffer = file.open(project, cx).await?;
        let version = buffer.read_with(cx, |buffer, _| buffer.version());
        if let Some(cached) = self.0.get(&file.project_path)
            && cached.buffer == buffer
            && cached.version == version
        {
            return Ok(cached.outline.clone());
        }
        let snapshot = parsed_snapshot(project, &buffer, &file.absolute_path, cx).await?;
        let outline = cx
            .background_spawn(async move {
                Arc::new(FileOutline {
                    symbols: symbols(&snapshot),
                    snapshot,
                })
            })
            .await;
        if buffer.read_with(cx, |buffer, _| buffer.version()) != version {
            bail!("the file changed during the lookup");
        }
        if self.0.len() >= MAX_CACHED_OUTLINES {
            self.0.clear();
        }
        self.0.insert(
            file.project_path.clone(),
            CachedOutline {
                buffer,
                version,
                outline: outline.clone(),
            },
        );
        Ok(outline)
    }
}

async fn parsed_snapshot(
    project: &Entity<Project>,
    buffer: &Entity<Buffer>,
    absolute_path: &Path,
    cx: &mut AsyncApp,
) -> Result<BufferSnapshot> {
    let parsed = buffer.read_with(cx, |buffer, _| {
        (buffer.language().is_some() && !buffer.is_parsing_deferred())
            .then(|| buffer.parsing_idle())
    });
    if let Some(parsed) = parsed {
        parsed.await;
        return Ok(buffer.read_with(cx, |buffer, _| buffer.snapshot()));
    }
    // A buffer opened just now gets its language later, so parse its text separately.
    let languages = project.read_with(cx, |project, _| project.languages().clone());
    let language = languages.load_language_for_file_path(absolute_path).await?;
    let snapshot = cx.update(|cx| {
        let text = buffer.read(cx).as_rope().clone();
        Buffer::build_snapshot(text, Some(language), Some(languages), None, cx)
    });
    Ok(cx.background_spawn(snapshot).await)
}

fn symbols(snapshot: &BufferSnapshot) -> Vec<Symbol> {
    let items = snapshot.outline_items_as_points_containing(
        Point::zero()..snapshot.max_point(),
        false,
        None,
    );
    let mut ancestors: Vec<(usize, String)> = Vec::new();
    let mut occurrences = BTreeMap::<String, usize>::new();
    items
        .into_iter()
        .map(|item| {
            while ancestors
                .last()
                .is_some_and(|(depth, _)| *depth >= item.depth)
            {
                ancestors.pop();
            }
            let own_name = item_name(&item);
            let mut name = match ancestors.last() {
                Some((_, parent)) => format!("{parent}::{own_name}"),
                None => own_name.clone(),
            };
            // `#[cfg]` can give a file several symbols with one path.
            let occurrence = occurrences.entry(name.clone()).or_default();
            *occurrence += 1;
            if *occurrence > 1 {
                name = format!("{name}#{occurrence}");
            }
            ancestors.push((item.depth, name.clone()));
            let start = item
                .annotation_range
                .as_ref()
                .map_or(item.range.start.row, |range| {
                    range.start.row.min(item.range.start.row)
                });
            Symbol {
                name,
                rows: start..item.range.end.row + 1,
                is_member_line: item.depth > 0
                    && item.range.start.row == item.range.end.row
                    && is_plain_member(&item, &own_name),
                kind: item_kind(&item, &own_name),
                position: item.selection_range.start,
            }
        })
        .collect()
}

/// An `impl` block has no name of its own, so its whole header names it.
fn item_name(item: &OutlineItem<Point>) -> String {
    match item.name_ranges.as_slice() {
        [name] if !item.text.starts_with("impl ") => item
            .text
            .get(name.clone())
            .unwrap_or(&item.text)
            .to_string(),
        _ => item.text.to_string(),
    }
}

fn item_kind(item: &OutlineItem<Point>, name: &str) -> Option<&'static str> {
    const KEYWORDS: [&str; 17] = [
        "fn",
        "struct",
        "enum",
        "trait",
        "impl",
        "mod",
        "const",
        "static",
        "type",
        "macro_rules",
        "class",
        "def",
        "function",
        "interface",
        "func",
        "namespace",
        "union",
    ];
    // An `impl` block's name is its whole header, which starts with the keyword itself.
    let before_name = match item.text.find(name) {
        Some(0) | None => item.text.split_whitespace().next()?,
        Some(start) => item.text.get(..start)?,
    };
    before_name
        .split(|character: char| !character.is_alphanumeric() && character != '_')
        .filter_map(|word| KEYWORDS.iter().find(|keyword| **keyword == word))
        .next_back()
        .copied()
}

/// Whether an item is a field or enum variant, which outlines show without a keyword. The type
/// around one says more about a match than the field itself.
fn is_plain_member(item: &OutlineItem<Point>, name: &str) -> bool {
    let text = item.text.trim();
    let text = text
        .strip_prefix("pub(")
        .and_then(|rest| rest.split_once(')'))
        .map_or_else(
            || text.strip_prefix("pub").unwrap_or(text),
            |(_, rest)| rest,
        );
    text.trim() == name
}

impl FileOutline {
    fn line(&self, row: u32) -> Option<String> {
        (row <= self.snapshot.max_point().row).then(|| {
            self.snapshot
                .text_for_range(Point::new(row, 0)..Point::new(row, self.snapshot.line_len(row)))
                .collect()
        })
    }

    fn read(&self, path: &str, symbol: &Symbol) -> SymbolBody {
        SymbolBody {
            symbol: SymbolRef {
                path: path.to_string(),
                name: symbol.name.clone(),
                start_line: symbol.rows.start + 1,
                end_line: symbol.rows.end,
            },
            lines: symbol
                .rows
                .clone()
                .map_while(|row| self.line(row))
                .collect(),
        }
    }

    fn enclosing(&self, path: &str, expected: &ExpectedLine) -> Option<SymbolBody> {
        let row = expected.line.checked_sub(1)?;
        if !expected.matches(&self.line(row)?) {
            return None;
        }
        self.symbols
            .iter()
            .filter(|symbol| symbol.rows.contains(&row) && !symbol.is_member_line)
            .min_by_key(|symbol| symbol.rows.len())
            .map(|symbol| self.read(path, symbol))
    }

    fn body(&self, path: &str, name: &str) -> Result<SymbolBody> {
        if let Some(symbol) = self.symbols.iter().find(|symbol| symbol.name == name) {
            return Ok(self.read(path, symbol));
        }
        let suffix = format!("::{name}");
        let candidates = self
            .symbols
            .iter()
            .filter(|symbol| symbol.name.ends_with(&suffix))
            .collect::<Vec<_>>();
        match candidates.as_slice() {
            [symbol] => Ok(self.read(path, symbol)),
            [] => Err(anyhow!("{path} has no symbol named {name}")),
            _ => bail!(
                "{path} has several symbols named {name}: {}",
                candidates
                    .iter()
                    .take(10)
                    .map(|symbol| symbol.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        }
    }
}

#[cfg(test)]
mod tests;
