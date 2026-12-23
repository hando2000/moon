use std::fmt;

const MAX_LINE_BYTES: usize = 240;
const CUT_MARKER: &str = " [line cut]";

/// One line of the `search` tool's output, which pieces read back to find what it matched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SearchRow {
    pub path: String,
    /// 1-based.
    pub line: u32,
    pub text: String,
    pub cut: bool,
}

impl SearchRow {
    pub fn new(path: String, line: u32, text: &str) -> Self {
        let mut end = text.len().min(MAX_LINE_BYTES);
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let cut = end < text.len();
        Self {
            path,
            line,
            text: if cut {
                text[..end].to_string()
            } else {
                text.trim_end().to_string()
            },
            cut,
        }
    }

    pub fn parse(row: &str) -> Option<Self> {
        row.match_indices(": ").find_map(|(separator, _)| {
            let (path, line) = row.get(..separator)?.rsplit_once(':')?;
            let line = line.parse().ok()?;
            let text = row.get(separator + 2..)?;
            let (text, cut) = match text.strip_suffix(CUT_MARKER) {
                Some(text) => (text, true),
                None => (text, false),
            };
            Some(Self {
                path: path.to_string(),
                line,
                text: text.to_string(),
                cut,
            })
        })
    }
}

impl fmt::Display for SearchRow {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "{}:{}: {}", self.path, self.line, self.text)?;
        if self.cut {
            formatter.write_str(CUT_MARKER)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rows_survive_a_round_trip() {
        for row in [
            SearchRow::new("src/a.rs".into(), 3, "    let x: u32 = 1;"),
            SearchRow::new("a: b/c.rs".into(), 12, "key: 3: value"),
            SearchRow::new("empty".into(), 1, ""),
            SearchRow::new("long".into(), 7, &"đường ".repeat(100)),
        ] {
            assert_eq!(SearchRow::parse(&row.to_string()), Some(row));
        }
        assert_eq!(SearchRow::parse("No matches"), None);
    }
}
