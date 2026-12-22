use agent_spi::{Addition, PieceId, ResultTransform, ToolCall, ToolResult, TransformContext};
use agent_symbols::{ExpectedLine, SearchRow, SymbolResolver};
use anyhow::Result;
use async_trait::async_trait;

pub const ENCLOSING_SYMBOLS: &str = "enclosing_symbols";
const MAX_MATCHES: usize = 20;

/// Says which function or type each search match is in, so the model can read that symbol instead
/// of guessing a line range.
pub(crate) struct EnclosingSymbols {
    pub(crate) resolver: Option<SymbolResolver>,
}

#[async_trait]
impl ResultTransform for EnclosingSymbols {
    fn id(&self) -> PieceId {
        ENCLOSING_SYMBOLS.into()
    }

    fn applies_to(&self, call: &ToolCall) -> bool {
        matches!(call, ToolCall::Search { .. })
    }

    async fn transform(
        &self,
        context: &TransformContext,
        _: &ToolCall,
        result: &ToolResult,
    ) -> Result<Option<Addition>> {
        let Some(resolver) = &self.resolver else {
            return Ok(None);
        };
        if result.is_error() {
            return Ok(None);
        }
        let mut files: Vec<(String, Vec<ExpectedLine>)> = Vec::new();
        for row in result
            .raw()
            .lines()
            .filter_map(SearchRow::parse)
            .take(MAX_MATCHES)
        {
            let line = ExpectedLine {
                line: row.line,
                text: row.text,
                cut: row.cut,
            };
            match files.last_mut() {
                Some((path, lines)) if *path == row.path => lines.push(line),
                _ => files.push((row.path, vec![line])),
            }
        }
        let mut rows = Vec::new();
        for (path, lines) in files {
            let found = match resolver
                .enclosing(context.working_directory.clone(), path.clone(), lines)
                .await
            {
                Ok(found) => found,
                Err(error) => {
                    // One unreadable or unparsed file should not hide the symbols of the others.
                    log::debug!("no enclosing symbols for {path}: {error:#}");
                    continue;
                }
            };
            for body in found.into_iter().flatten() {
                let symbol = body.symbol;
                let row = format!(
                    "{}:{}-{} {}",
                    symbol.path, symbol.start_line, symbol.end_line, symbol.name
                );
                if !rows.contains(&row) {
                    rows.push(row);
                }
            }
        }
        Ok((!rows.is_empty()).then(|| Addition {
            title: "Enclosing symbols".into(),
            text: rows.join("\n"),
        }))
    }
}
