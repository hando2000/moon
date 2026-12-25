use std::{path::Path, sync::LazyLock};

use agent_evidence::{HunkEvidence, TestAuthor, Unrunnable, is_test_file};
use agent_sandbox::protected_paths::{ProtectedPath, classify_name};
use gpui::SharedString;
use regex::Regex;
use ui_text::text;

/// How closely a change deserves to be read. Every placement has a reason a person can check;
/// there is no score.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(crate) enum Attention {
    Close,
    Skim,
    /// Shown folded. It still waits for a decision like any other change.
    Folded,
}

impl Attention {
    pub(crate) const ALL: [Self; 3] = [Self::Close, Self::Skim, Self::Folded];

    pub(crate) fn heading(self) -> SharedString {
        match self {
            Self::Close => text!("Read closely"),
            Self::Skim => text!("Skim"),
            Self::Folded => text!("Folded"),
        }
    }
}

/// What a change touches that others rely on, or that keeps the agent honest.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Surface {
    BothEdited,
    ExistingTest,
    SkipsTest,
    PublicApi,
    StoredData,
    Dependencies,
    Protected(ProtectedPath),
}

impl Surface {
    fn reason(self) -> SharedString {
        match self {
            Self::BothEdited => text!("You and the agent both edited this"),
            Self::ExistingTest => text!("Changes a test that was already there"),
            Self::SkipsTest => text!("Turns a test off"),
            Self::PublicApi => text!("Changes a public API"),
            Self::StoredData => text!("Changes the shape of stored data"),
            Self::Dependencies => text!("Changes dependencies"),
            Self::Protected(ProtectedPath::Git) => text!("Changes what Git runs or ignores"),
            Self::Protected(ProtectedPath::Automation) => {
                text!("Changes what CI or a Git hook runs")
            }
            Self::Protected(ProtectedPath::AgentSettings) => {
                text!("Changes what agents or editors may do")
            }
            Self::Protected(ProtectedPath::LockedTest) => text!("Changes a test you locked"),
            Self::Protected(ProtectedPath::Build) => text!("Changes how the project builds"),
        }
    }
}

/// What can be told from the text alone. It depends only on the change, so it is worked out once.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Signals {
    pub(crate) surfaces: Vec<Surface>,
    /// Comments, blank lines or indentation.
    pub(crate) trivial: bool,
}

fn pattern(source: &str) -> Option<Regex> {
    match Regex::new(source) {
        Ok(regex) => Some(regex),
        Err(error) => {
            log::error!("sorting changes with {source}: {error}");
            None
        }
    }
}

static PUBLIC: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(concat!(
        r"^\s*(?:pub (?:async |const |unsafe |extern [^ ]+ )*",
        r"(?:fn|struct|enum|trait|type|const|static|mod|use) |",
        r"export (?:default |async |abstract |declare )*",
        r"(?:function|class|interface|type|const|let|enum) |",
        r"func (?:\([^)]*\) )?[A-Z])",
    ))
});
static STORED: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(
        r"(?i)\b(?:create|alter|drop) (?:table|index|column)\b|\badd column\b|\bconst migrations\b",
    )
});
static SKIPPED: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(
        r"^\s*#\[ignore\b|\b(?:it|test|describe)\.skip\(|\bxit\(|@(?:pytest\.mark|unittest)\.skip|\bt\.Skip\(",
    )
});
static TEST_CODE: LazyLock<Option<Regex>> = LazyLock::new(|| {
    pattern(r"^\s*(?:#\[(?:\w+::)?test\b|(?:debug_)?assert\w*!|assert\b|expect\(|def test_)")
});

fn matches(pattern: &LazyLock<Option<Regex>>, line: &str) -> bool {
    pattern
        .as_ref()
        .is_some_and(|pattern| pattern.is_match(line))
}

fn is_comment(line: &str, extension: &str) -> bool {
    let line = line.trim();
    if line.is_empty() {
        return true;
    }
    match extension {
        "py" | "rb" | "sh" | "toml" | "yml" | "yaml" => {
            line.starts_with('#') && !line.starts_with("#!")
        }
        "md" | "txt" => true,
        "sql" | "lua" => line.starts_with("--"),
        "json" | "html" | "css" => false,
        _ => line.starts_with("//") || (line.starts_with("/*") && line.ends_with("*/")),
    }
}

impl Signals {
    /// `path` is relative to the project.
    pub(crate) fn new(path: &str, before: &str, after: &str) -> Self {
        let path = Path::new(path);
        let extension = path
            .extension()
            .map(|extension| extension.to_string_lossy().into_owned())
            .unwrap_or_default();
        let name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let is_blank_or_comment =
            |text: &str| text.lines().all(|line| is_comment(line, &extension));
        let words =
            |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_owned).collect() };
        // Indentation carries meaning in these.
        let ignores_space = !matches!(extension.as_str(), "py" | "yml" | "yaml" | "md" | "txt");
        let trivial = (is_blank_or_comment(before) && is_blank_or_comment(after))
            || (ignores_space && words(before) == words(after));

        let mut surfaces = Vec::new();
        if let Some(protected) = classify_name(Path::new(""), path) {
            surfaces.push(if name == "Cargo.toml" || name == "package.json" {
                Surface::Dependencies
            } else {
                Surface::Protected(protected)
            });
        } else if matches!(
            name.as_str(),
            "go.mod" | "requirements.txt" | "pyproject.toml" | "Gemfile"
        ) {
            surfaces.push(Surface::Dependencies);
        }
        if trivial {
            // Even a comment counts in a file that decides what runs.
            return Self { surfaces, trivial };
        }
        let changed = |pattern: &LazyLock<Option<Regex>>| {
            before
                .lines()
                .chain(after.lines())
                .any(|line| matches(pattern, line))
        };
        let in_test = is_test_file(path);
        if after.lines().any(|line| matches(&SKIPPED, line)) {
            surfaces.push(Surface::SkipsTest);
        }
        let removes_code = before.lines().any(|line| !is_comment(line, &extension));
        if removes_code && (in_test || before.lines().any(|line| matches(&TEST_CODE, line))) {
            surfaces.push(Surface::ExistingTest);
        }
        if !in_test {
            if changed(&PUBLIC) {
                surfaces.push(Surface::PublicApi);
            }
            if changed(&STORED)
                || path
                    .components()
                    .any(|part| part.as_os_str() == "migrations")
            {
                surfaces.push(Surface::StoredData);
            }
        }
        Self { surfaces, trivial }
    }
}

/// Everything known about one change that says how closely to read it.
pub(crate) struct Known<'a> {
    pub(crate) signals: &'a Signals,
    pub(crate) both_edited: bool,
    pub(crate) evidence: Option<&'a HunkEvidence>,
    pub(crate) author: Option<TestAuthor>,
    /// Messages of the person's rules that the change breaks.
    pub(crate) broken_rules: &'a [SharedString],
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct Assessment {
    pub(crate) attention: Attention,
    /// Why it is where it is, the most pressing reason first.
    pub(crate) reasons: Vec<SharedString>,
}

impl Known<'_> {
    /// A change that fits several groups goes where it gets the most attention.
    pub(crate) fn assess(&self) -> Assessment {
        let mut reasons: Vec<SharedString> = self.broken_rules.to_vec();
        if self.both_edited {
            reasons.push(Surface::BothEdited.reason());
        }
        reasons.extend(self.signals.surfaces.iter().map(|surface| surface.reason()));
        let needs_reading = !reasons.is_empty();
        let attention = match self.evidence {
            Some(HunkEvidence::Unproven { .. }) => Attention::Close,
            _ if needs_reading => Attention::Close,
            Some(HunkEvidence::Guarded { .. })
                if self
                    .author
                    .is_some_and(|author| author != TestAuthor::SameTurn) =>
            {
                Attention::Folded
            }
            _ if self.signals.trivial => Attention::Folded,
            _ => Attention::Skim,
        };
        if self.signals.trivial && reasons.is_empty() {
            reasons.push(text!("Only comments or formatting"));
        }
        Assessment { attention, reasons }
    }
}

/// What leaving a change out showed: a mark, a sentence, and more when there is more.
pub(crate) struct EvidenceText {
    pub(crate) proven: bool,
    pub(crate) line: SharedString,
    pub(crate) detail: Option<SharedString>,
}

pub(crate) fn evidence_text(
    evidence: &HunkEvidence,
    author: Option<TestAuthor>,
) -> Option<EvidenceText> {
    let together = |with: usize| match with {
        0 => None,
        1 => Some(text!(
            "Tried together with another change that goes with it."
        )),
        count => Some(text!(
            "Tried together with {count} other changes that need each other.",
            count = count
        )),
    };
    let unknown = |line: SharedString| EvidenceText {
        proven: false,
        line,
        detail: None,
    };
    Some(match evidence {
        HunkEvidence::Guarded { tests, with } => {
            let name = tests.first().cloned().unwrap_or_default();
            let line = match tests.len() {
                0 | 1 => text!("Guarded by {test}", test = name),
                count => text!(
                    "Guarded by {test} and {more} more",
                    test = name,
                    more = count - 1
                ),
            };
            let written = match author {
                Some(TestAuthor::SameTurn) => Some(text!("That test is from the same work.")),
                Some(TestAuthor::Person) => Some(text!("You locked that test.")),
                Some(TestAuthor::Earlier) | None => None,
            };
            EvidenceText {
                proven: true,
                line,
                detail: match (written, together(with.len())) {
                    (Some(written), Some(together)) => Some(format!("{written} {together}").into()),
                    (written, together) => written.or(together),
                },
            }
        }
        HunkEvidence::Unproven { passed_tests, with } => EvidenceText {
            proven: false,
            line: match passed_tests {
                Some(count) => text!(
                    "No evidence yet · without it, all {count} tests still pass",
                    count = count
                ),
                None => text!("No evidence yet · without it, the check still passes"),
            },
            detail: together(with.len()),
        },
        HunkEvidence::NeededToBuild { with, error } => EvidenceText {
            proven: false,
            line: text!("Other code needs it: the build breaks without it"),
            detail: Some(match together(with.len()) {
                Some(together) => format!("{error}. {together}").into(),
                None => error.clone().into(),
            }),
        },
        HunkEvidence::NotTried => unknown(text!("Not tried: the time for this ran out")),
        HunkEvidence::CouldNotRun(reason) => unknown(unrunnable_text(reason)),
        HunkEvidence::NothingToRun => return None,
    })
}

pub(crate) fn unrunnable_text(reason: &Unrunnable) -> SharedString {
    match reason {
        Unrunnable::TimedOut => text!("The check ran out of time"),
        Unrunnable::MissingProgram => text!("A program the check needs isn't installed"),
        Unrunnable::NeedsNetwork => {
            text!("The check wants the network, which the copy doesn't have")
        }
        Unrunnable::NoTests => text!("The check ran no tests"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn surfaces(path: &str, before: &str, after: &str) -> Vec<Surface> {
        Signals::new(path, before, after).surfaces
    }

    #[test]
    fn surfaces_are_told_from_the_text() {
        assert_eq!(
            surfaces("src/a.rs", "", "pub fn send() {}\n"),
            [Surface::PublicApi]
        );
        assert!(surfaces("src/a.rs", "", "pub(crate) fn send() {}\n").is_empty());
        assert!(surfaces("src/a.rs", "", "    send();\n").is_empty());
        assert_eq!(
            surfaces("src/a.ts", "export const a = 1\n", ""),
            [Surface::PublicApi]
        );
        assert_eq!(
            surfaces("src/a.rs", "", "    ALTER TABLE turns ADD COLUMN x;\n"),
            [Surface::StoredData]
        );
        assert_eq!(
            surfaces("crates/a/Cargo.toml", "", "regex = \"1\"\n"),
            [Surface::Dependencies]
        );
        assert_eq!(
            surfaces(".github/workflows/ci.yml", "", "# note\n"),
            [Surface::Protected(ProtectedPath::Automation)]
        );
    }

    #[test]
    fn changing_an_existing_test_is_not_the_same_as_adding_one() {
        assert_eq!(
            surfaces("tests/a.rs", "assert_eq!(a, 1);\n", "assert_eq!(a, 2);\n"),
            [Surface::ExistingTest]
        );
        assert_eq!(
            surfaces("src/a.rs", "        assert!(retried);\n", ""),
            [Surface::ExistingTest],
            "tests also live next to the code"
        );
        assert!(surfaces("tests/a.rs", "", "assert_eq!(a, 1);\n").is_empty());
        assert_eq!(
            surfaces("src/a.rs", "", "    #[ignore]\n"),
            [Surface::SkipsTest]
        );
    }

    #[test]
    fn comments_and_formatting_are_trivial() {
        assert!(Signals::new("a.rs", "// old\n", "// new\n\n").trivial);
        assert!(!Signals::new("a.rs", "a(b)\n", "a(c)\n").trivial);
        assert!(Signals::new("a.rs", "    call(b);\n", "        call(b);\n").trivial);
        assert!(!Signals::new("a.py", "    call(b)\n", "        call(b)\n").trivial);
        assert!(!Signals::new("a.rs", "// old\n", "run();\n").trivial);
    }

    fn assess(
        signals: Signals,
        evidence: Option<HunkEvidence>,
        author: Option<TestAuthor>,
    ) -> Attention {
        Known {
            signals: &signals,
            both_edited: false,
            evidence: evidence.as_ref(),
            author,
            broken_rules: &[],
        }
        .assess()
        .attention
    }

    #[test]
    fn evidence_moves_a_change_but_never_folds_a_surface() {
        let guarded = || {
            Some(HunkEvidence::Guarded {
                tests: vec!["a".into()],
                with: Vec::new(),
            })
        };
        let unproven = || {
            Some(HunkEvidence::Unproven {
                passed_tests: None,
                with: Vec::new(),
            })
        };
        let plain = Signals::default;
        let public = || Signals {
            surfaces: vec![Surface::PublicApi],
            trivial: false,
        };
        let comment = || Signals {
            surfaces: Vec::new(),
            trivial: true,
        };
        let earlier = Some(TestAuthor::Earlier);
        assert_eq!(assess(plain(), None, None), Attention::Skim);
        assert_eq!(assess(plain(), unproven(), None), Attention::Close);
        assert_eq!(assess(plain(), guarded(), earlier), Attention::Folded);
        assert_eq!(
            assess(plain(), guarded(), Some(TestAuthor::SameTurn)),
            Attention::Skim
        );
        assert_eq!(assess(public(), guarded(), earlier), Attention::Close);
        assert_eq!(assess(comment(), None, None), Attention::Folded);
    }

    #[test]
    fn a_broken_rule_is_the_first_reason() {
        let assessment = Known {
            signals: &Signals::new("a.rs", "", "pub fn a() {}\n"),
            both_edited: true,
            evidence: None,
            author: None,
            broken_rules: &["Use text!".into()],
        }
        .assess();
        assert_eq!(assessment.attention, Attention::Close);
        assert_eq!(assessment.reasons[0].as_ref(), "Use text!");
        assert_eq!(assessment.reasons.len(), 3);
    }
}
