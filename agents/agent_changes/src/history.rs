use std::{
    fmt,
    path::{Path, PathBuf},
};

use anyhow::{Context as _, Result, ensure};
use collections::HashMap;
use globset::{Glob, GlobSet, GlobSetBuilder};
use gpui::SharedString;
use regex::Regex;

use crate::{
    DecisionId, HunkId,
    checkpoints::clean_note_text,
    ledger::{Ledger, path_text},
    review::lines,
};

/// A rule reads whole lines, so cutting an enormous generated change loses little.
const TEXT_LIMIT: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Verdict {
    Accepted,
    Rejected,
}

impl Verdict {
    fn name(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::Rejected => "rejected",
        }
    }
}

/// One change the person decided on, kept after the session it came from is cleaned up. It never
/// leaves this computer.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DecidedChange {
    pub abs_path: PathBuf,
    /// The first line of the change when it was decided, counted from 0.
    pub row: u32,
    pub before: String,
    pub after: String,
    pub verdict: Verdict,
    pub reason: Option<String>,
    pub provider: SharedString,
    pub session: SharedString,
    pub turn: Option<u64>,
    /// Seconds since the Unix epoch.
    pub decided_at: i64,
}

/// A decision's name across restarts: ids start over each time Moon opens the ledger.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct DecisionKey(String);

impl DecisionKey {
    pub(crate) fn new(run: &str, decision: DecisionId) -> Self {
        Self(format!("{run}/{}", decision.0))
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RuleId(pub i64);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RuleKind {
    /// A regular expression that no added line may match.
    Pattern,
    /// A glob of files that agents should leave alone.
    Fence,
}

impl RuleKind {
    fn name(self) -> &'static str {
        match self {
            Self::Pattern => "pattern",
            Self::Fence => "fence",
        }
    }
}

/// What the person wrote. A rule only warns; it never decides on a change.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RuleDraft {
    pub kind: RuleKind,
    pub pattern: String,
    /// Shown on a change the rule matches.
    pub message: String,
    /// Globs of files the rule does not look at.
    pub ignored: Vec<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewRule {
    pub id: RuleId,
    pub draft: RuleDraft,
}

/// A rule ready to run. Paths are relative to the project, with `/` between their parts.
pub struct CompiledRule {
    matcher: Matcher,
    ignored: GlobSet,
}

enum Matcher {
    Pattern(Regex),
    Fence(GlobSet),
}

impl fmt::Debug for CompiledRule {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CompiledRule")
            .finish_non_exhaustive()
    }
}

fn globs<'a>(patterns: impl IntoIterator<Item = &'a str>) -> Result<GlobSet> {
    let mut set = GlobSetBuilder::new();
    for pattern in patterns {
        let pattern = pattern.trim().trim_start_matches("./");
        if pattern.is_empty() {
            continue;
        }
        set.add(Glob::new(pattern)?);
        // People name a folder or a bare file and mean it wherever it is.
        if !pattern.contains(['*', '?', '[', '{']) {
            let pattern = pattern.trim_end_matches('/');
            set.add(Glob::new(&format!("{pattern}/**"))?);
            if !pattern.contains('/') {
                set.add(Glob::new(&format!("**/{pattern}"))?);
            }
        }
    }
    Ok(set.build()?)
}

impl RuleDraft {
    pub fn compile(&self) -> Result<CompiledRule> {
        ensure!(!self.pattern.trim().is_empty(), "the rule is empty");
        Ok(CompiledRule {
            matcher: match self.kind {
                RuleKind::Pattern => Matcher::Pattern(Regex::new(self.pattern.trim())?),
                RuleKind::Fence => Matcher::Fence(globs([self.pattern.as_str()])?),
            },
            ignored: globs(self.ignored.iter().map(String::as_str))?,
        })
    }
}

impl CompiledRule {
    /// Whether the change adds something the rule is about. Lines that were already there are
    /// not the change's doing.
    pub fn matches(&self, path: &str, before: &str, after: &str) -> bool {
        if self.ignored.is_match(path) {
            return false;
        }
        match &self.matcher {
            Matcher::Fence(fence) => fence.is_match(path),
            Matcher::Pattern(pattern) => {
                added_lines(before, after).any(|line| pattern.is_match(line))
            }
        }
    }
}

fn added_lines<'a>(before: &'a str, after: &'a str) -> impl Iterator<Item = &'a str> {
    let mut earlier: HashMap<&str, usize> = HashMap::default();
    for line in lines(before) {
        *earlier.entry(line.trim()).or_default() += 1;
    }
    lines(after)
        .into_iter()
        .filter(move |line| match earlier.get_mut(line.trim()) {
            Some(count) if *count > 0 => {
                *count -= 1;
                false
            }
            _ => true,
        })
}

/// What a rule would have said about changes the person already decided on. Raw counts, because
/// one person's history is too small for percentages.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RuleReplay {
    pub rejected: usize,
    pub accepted: usize,
    /// Rejected changes it matches.
    pub caught: Vec<DecidedChange>,
    /// Accepted changes it matches.
    pub false_alarms: Vec<DecidedChange>,
}

impl RuleReplay {
    pub fn new(rule: &CompiledRule, root: &Path, history: &[DecidedChange]) -> Self {
        let mut replay = Self::default();
        for change in history {
            let Ok(path) = change.abs_path.strip_prefix(root) else {
                continue;
            };
            let path = path.to_string_lossy().replace('\\', "/");
            let matched = rule.matches(&path, &change.before, &change.after);
            let (count, matches) = match change.verdict {
                Verdict::Accepted => (&mut replay.accepted, &mut replay.false_alarms),
                Verdict::Rejected => (&mut replay.rejected, &mut replay.caught),
            };
            *count += 1;
            if matched {
                matches.push(change.clone());
            }
        }
        replay
    }
}

fn shorten(text: &str) -> &str {
    let mut end = text.len().min(TEXT_LIMIT);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text.get(..end).unwrap_or_default()
}

type DecisionRow = (
    (String, u32, String, String, String),
    (Option<String>, String, String, Option<u64>, i64),
);

impl Ledger {
    pub(crate) fn record_decided(
        &self,
        key: &DecisionKey,
        changes: &[(HunkId, DecidedChange)],
    ) -> Result<()> {
        self.ensure_checkpoints()?;
        let connection = self.connection.lock();
        connection.with_savepoint("record_decided", || {
            for (hunk, change) in changes {
                connection.exec_bound::<(
                    (&str, &str, &str, u32),
                    (&str, &str, &str),
                    (&str, &str, Option<u64>, i64),
                )>(
                    "INSERT INTO decided_changes
                         (decision, hunk, abs_path, start_row, before_text, after_text, verdict,
                          provider, session_id, turn_id, decided_at)
                     VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
                )?((
                    (
                        &key.0,
                        &hunk.0.to_string(),
                        &path_text(&change.abs_path)?,
                        change.row,
                    ),
                    (
                        shorten(&change.before),
                        shorten(&change.after),
                        change.verdict.name(),
                    ),
                    (
                        &change.provider,
                        &change.session,
                        change.turn,
                        change.decided_at,
                    ),
                ))?;
            }
            Ok(())
        })
    }

    /// An undone decision says nothing about what the person wants.
    pub(crate) fn forget_decided(&self, key: &DecisionKey) -> Result<()> {
        self.ensure_checkpoints()?;
        self.connection
            .lock()
            .exec_bound::<&str>("DELETE FROM decided_changes WHERE decision = ?")?(&key.0)
    }

    pub(crate) fn explain_decided(
        &self,
        key: &DecisionKey,
        hunk: HunkId,
        reason: &str,
    ) -> Result<()> {
        self.ensure_checkpoints()?;
        let reason = clean_note_text(reason);
        self.connection
            .lock()
            .exec_bound::<(Option<&str>, &str, &str)>(
                "UPDATE decided_changes SET reason = ? WHERE decision = ? AND hunk = ?",
            )?((
            (!reason.is_empty()).then_some(reason.as_str()),
            &key.0,
            &hunk.0.to_string(),
        ))
    }

    /// Every change the person decided on in a project, oldest first.
    pub fn decided_changes(&self, project_root: &Path) -> Result<Vec<DecidedChange>> {
        self.ensure_checkpoints()?;
        let root = format!(
            "{}{}",
            path_text(project_root)?,
            std::path::MAIN_SEPARATOR_STR
        );
        let rows = self
            .connection
            .lock()
            .select_bound::<(&str, &str), DecisionRow>(
                "SELECT abs_path, start_row, before_text, after_text, verdict,
                        reason, provider, session_id, turn_id, decided_at
                 FROM decided_changes
                 WHERE substr(abs_path, 1, length(?)) = ? ORDER BY id",
            )?((&root, &root))?;
        Ok(rows
            .into_iter()
            .map(
                |(
                    (abs_path, row, before, after, verdict),
                    (reason, provider, session, turn, decided_at),
                )| DecidedChange {
                    abs_path: abs_path.into(),
                    row,
                    before,
                    after,
                    verdict: if verdict == Verdict::Rejected.name() {
                        Verdict::Rejected
                    } else {
                        Verdict::Accepted
                    },
                    reason,
                    provider: provider.into(),
                    session: session.into(),
                    turn,
                    decided_at,
                },
            )
            .collect())
    }

    pub fn review_rules(&self, project_root: &Path) -> Result<Vec<ReviewRule>> {
        self.ensure_checkpoints()?;
        let rows = self
            .connection
            .lock()
            .select_bound::<&str, (i64, String, String, String, String)>(
                "SELECT id, kind, pattern, message, ignored FROM review_rules
                 WHERE project_root = ? ORDER BY id",
            )?(&path_text(project_root)?)?;
        rows.into_iter()
            .map(|(id, kind, pattern, message, ignored)| {
                Ok(ReviewRule {
                    id: RuleId(id),
                    draft: RuleDraft {
                        kind: if kind == RuleKind::Fence.name() {
                            RuleKind::Fence
                        } else {
                            RuleKind::Pattern
                        },
                        pattern,
                        message,
                        ignored: serde_json::from_str(&ignored)?,
                    },
                })
            })
            .collect()
    }

    pub fn add_review_rule(
        &self,
        project_root: &Path,
        draft: &RuleDraft,
        now: i64,
    ) -> Result<RuleId> {
        self.ensure_checkpoints()?;
        draft.compile()?;
        let message = clean_note_text(&draft.message);
        ensure!(!message.is_empty(), "the rule needs a message");
        let id = self
            .connection
            .lock()
            .select_row_bound::<((&str, &str, &str), (&str, &str, i64)), i64>(
                "INSERT INTO review_rules
                     (project_root, kind, pattern, message, ignored, created_at)
                 VALUES (?, ?, ?, ?, ?, ?) RETURNING id",
            )?((
            (
                &path_text(project_root)?,
                draft.kind.name(),
                draft.pattern.trim(),
            ),
            (&message, &serde_json::to_string(&draft.ignored)?, now),
        ))?
        .context("inserting a rule returned no id")?;
        Ok(RuleId(id))
    }

    pub fn remove_review_rule(&self, id: RuleId) -> Result<()> {
        self.ensure_checkpoints()?;
        self.connection
            .lock()
            .exec_bound::<i64>("DELETE FROM review_rules WHERE id = ?")?(id.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, after: &str, verdict: Verdict) -> DecidedChange {
        DecidedChange {
            abs_path: Path::new("/project").join(path),
            row: 0,
            before: String::new(),
            after: after.into(),
            verdict,
            reason: None,
            provider: "claude".into(),
            session: "one".into(),
            turn: Some(1),
            decided_at: 10,
        }
    }

    fn draft(kind: RuleKind, pattern: &str, ignored: &[&str]) -> RuleDraft {
        RuleDraft {
            kind,
            pattern: pattern.into(),
            message: "Use text! for text people read".into(),
            ignored: ignored.iter().map(|path| (*path).into()).collect(),
        }
    }

    #[test]
    fn a_rule_is_replayed_over_what_the_person_decided() {
        let directory = tempfile::tempdir().expect("directory");
        let ledger = Ledger::open(directory.path()).expect("ledger");
        let key = DecisionKey::new("run", DecisionId(0));
        ledger
            .record_decided(
                &key,
                &[
                    (
                        HunkId(u64::MAX),
                        change("src/a.rs", ".child(\"Done\")\n", Verdict::Rejected),
                    ),
                    (
                        HunkId(2),
                        change("src/sample.rs", ".child(\"Row 1\")\n", Verdict::Accepted),
                    ),
                    (HunkId(3), change("src/c.rs", "run();\n", Verdict::Accepted)),
                    (
                        HunkId(4),
                        DecidedChange {
                            abs_path: "/project-two/a.rs".into(),
                            ..change("", ".child(\"Other\")\n", Verdict::Rejected)
                        },
                    ),
                ],
            )
            .expect("record");
        ledger
            .explain_decided(&key, HunkId(u64::MAX), "  goes through\ntext! ")
            .expect("explain");
        let root = Path::new("/project");
        let history = ledger.decided_changes(root).expect("history");
        assert_eq!(history.len(), 3);
        assert_eq!(history[0].reason.as_deref(), Some("goes through text!"));

        let mut rule = draft(RuleKind::Pattern, r#"\.child\("[A-Z]"#, &[]);
        let replay = RuleReplay::new(&rule.compile().expect("rule"), root, &history);
        assert_eq!((replay.rejected, replay.accepted), (1, 2));
        assert_eq!((replay.caught.len(), replay.false_alarms.len()), (1, 1));
        rule.ignored = vec!["sample.rs".into()];
        let replay = RuleReplay::new(&rule.compile().expect("rule"), root, &history);
        assert_eq!((replay.caught.len(), replay.false_alarms.len()), (1, 0));

        let id = ledger.add_review_rule(root, &rule, 5).expect("save");
        assert_eq!(
            ledger.review_rules(root).expect("rules"),
            [ReviewRule { id, draft: rule }]
        );
        ledger.remove_review_rule(id).expect("remove");
        assert!(ledger.review_rules(root).expect("rules").is_empty());
        ledger.forget_decided(&key).expect("undo");
        assert!(ledger.decided_changes(root).expect("history").is_empty());
    }

    #[test]
    fn a_rule_reads_only_what_the_change_added() {
        let rule = draft(RuleKind::Pattern, r"\.unwrap\(\)", &[])
            .compile()
            .expect("rule");
        assert!(!rule.matches("a.rs", "x.unwrap();\n", "y();\n  x.unwrap();\n"));
        assert!(rule.matches("a.rs", "x.unwrap();\n", "x.unwrap();\nx.unwrap();\n"));

        let fence = draft(RuleKind::Fence, "vendor/", &["vendor/ours"])
            .compile()
            .expect("fence");
        assert!(fence.matches("vendor/lib/a.c", "", ""));
        assert!(!fence.matches("vendor/ours/a.c", "", "x\n"));
        assert!(!fence.matches("src/vendor.rs", "", "x\n"));
        assert!(draft(RuleKind::Pattern, "(", &[]).compile().is_err());
        assert!(draft(RuleKind::Pattern, " ", &[]).compile().is_err());
    }
}
