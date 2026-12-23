use std::ops::Range;

use anyhow::{Result, anyhow, bail, ensure};
use imara_diff::{Algorithm, Diff, Token};

use crate::Resolution;

/// Identifies one session's layer on one file. Stable for the life of the layer, so the origin of
/// a line written by another session keeps pointing at that session after it is persisted.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct LayerId(pub u64);

/// Who wrote a line of C. Origins move with their line through every change.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Origin {
    Baseline,
    Agent,
    Human,
    /// Written by another session's layer on the same file, or by a decision on that layer.
    OtherSession(LayerId),
    /// Changed on disk outside Moon (a file watcher event, or the file differing on restart).
    External,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReviewStatus {
    /// C shows exactly what the agent wrote over this part of B.
    Pending,
    /// Someone else changed text inside the agent's change. Accepting or rejecting it blindly
    /// could lose their work, so only `resolve` applies. The origin says who it was.
    Conflicted(Origin),
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ReviewHunk {
    pub base_lines: Range<usize>,
    pub current_lines: Range<usize>,
    pub status: ReviewStatus,
}

/// One file as seen by one agent session: B (baseline), A (agent result) and C (current text).
/// Hunk state is never stored; it is recomputed from the three texts and the line origins
/// (ADR-03).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FileReview {
    baseline: String,
    agent: String,
    current: String,
    /// The origin of every line of C. A hunk that shows a person's line is never `Pending`, even
    /// when the agent rewrites the file around it or the line repeats the agent's text.
    origins: Vec<Origin>,
    /// Who removed lines at each line boundary of C (`lines + 1` entries). Removed lines leave
    /// nothing in `origins`, yet a deletion inside an agent hunk still has to name its author.
    removals: Vec<Option<Origin>>,
}

impl FileReview {
    pub fn new(baseline: impl Into<String>) -> Self {
        let baseline = baseline.into();
        let line_count = lines(&baseline).len();
        Self {
            agent: baseline.clone(),
            current: baseline.clone(),
            baseline,
            origins: vec![Origin::Baseline; line_count],
            removals: vec![None; line_count + 1],
        }
    }

    /// Rebuild a review that was saved with [`FileReview::parts`].
    pub fn restore(
        baseline: String,
        agent: String,
        current: String,
        origins: Vec<Origin>,
        removals: Vec<Option<Origin>>,
    ) -> Result<Self> {
        let line_count = lines(&current).len();
        ensure!(
            origins.len() == line_count,
            "saved review has {} origins for {line_count} lines",
            origins.len()
        );
        ensure!(
            removals.len() == line_count + 1,
            "saved review has {} removal marks for {line_count} lines",
            removals.len()
        );
        Ok(Self {
            baseline,
            agent,
            current,
            origins,
            removals,
        })
    }

    pub fn baseline(&self) -> &str {
        &self.baseline
    }

    pub fn agent(&self) -> &str {
        &self.agent
    }

    pub fn current(&self) -> &str {
        &self.current
    }

    pub fn origins(&self) -> &[Origin] {
        &self.origins
    }

    pub fn removals(&self) -> &[Option<Origin>] {
        &self.removals
    }

    /// The agent wrote the whole file. CLIs read the file before they write it, so `content`
    /// already holds whatever a person typed before the agent read it.
    pub fn agent_write(&mut self, content: impl Into<String>) {
        let content = content.into();
        self.agent.clone_from(&content);
        self.set_current(content, Origin::Agent);
    }

    /// C changed and no one can say who did it: Moon captured B, then stopped before it saw the
    /// session's write. The change stays out of B and A, so it shows as a hunk that only an
    /// explicit resolve settles, and `RestoreBaseline` can still bring B back.
    pub fn unexplained_change(&mut self, content: impl Into<String>) {
        self.set_current(content.into(), Origin::External);
    }

    /// Like [`FileReview::unexplained_change`], but a person is one of those who made it. Every
    /// changed line counts as theirs, also through later agent writes.
    pub fn change_shared_with_person(&mut self, content: impl Into<String>) {
        self.set_current(content.into(), Origin::Human);
    }

    /// Someone other than this session changed C. Edits that do not touch an agent hunk are
    /// folded into B and A too, so they never show up as agent changes and Reject can never
    /// remove them (I1). Edits that touch an agent hunk stay only in C and make it `Conflicted`.
    pub fn outside_edit(&mut self, content: impl Into<String>, origin: Origin) {
        let content = content.into();
        self.fold(&content);
        self.set_current(content, origin);
    }

    /// Take the file back to text it held earlier in this session. Hunks from before that point
    /// are pending again; what was accepted since leaves the baseline with the rest, so undoing
    /// it does not look like a new change by the agent.
    pub fn rewind(&mut self, content: impl Into<String>) {
        let content = content.into();
        self.fold(&content);
        self.agent.clone_from(&content);
        self.set_current(content, Origin::Baseline);
    }

    fn fold(&mut self, content: &str) {
        let old_current = lines(&self.current);
        let new_current = lines(content);
        let base_view = lines(&self.baseline);
        let agent_view = lines(&self.agent);
        let agent_spans: Vec<Range<usize>> = changed_ranges(&base_view, &old_current)
            .into_iter()
            .map(|(_, current)| current)
            .collect();

        let mut baseline: Vec<&str> = base_view.clone();
        let mut agent: Vec<&str> = agent_view.clone();
        // From the bottom, so the ranges still to apply keep their line numbers.
        for (old_range, new_range) in changed_ranges(&old_current, &new_current).into_iter().rev() {
            if agent_spans.iter().any(|span| touches(span, &old_range)) {
                continue;
            }
            let Some(replacement) = new_current.get(new_range) else {
                continue;
            };
            // B is what Reject restores, so an edit that reaches B can never be dropped. A only
            // follows when it lines up too: after a reject, A still holds the agent's text there.
            // When the edit does not line up with B (for example next to a line the agent wrote
            // and a reject removed), it stays only in C, where its origin protects it.
            if let Some(in_baseline) = map_range(&old_current, &base_view, old_range.clone()) {
                if let Some(in_agent) = map_range(&old_current, &agent_view, old_range) {
                    agent.splice(in_agent, replacement.iter().copied());
                }
                baseline.splice(in_baseline, replacement.iter().copied());
            }
        }
        let (baseline, agent) = (baseline.concat(), agent.concat());
        self.baseline = baseline;
        self.agent = agent;
    }

    pub fn hunks(&self) -> Vec<ReviewHunk> {
        let base = lines(&self.baseline);
        let current = lines(&self.current);
        let agent = lines(&self.agent);
        let agent_changes = changed_ranges(&base, &agent);
        changed_ranges(&base, &current)
            .into_iter()
            .map(|(base_lines, current_lines)| {
                let shows_agent_text = agent_changes.iter().any(|(agent_base, agent_lines)| {
                    *agent_base == base_lines
                        && agent.get(agent_lines.clone()) == current.get(current_lines.clone())
                });
                let status = match self.outside_author(&current_lines) {
                    Some(Origin::Human) => ReviewStatus::Conflicted(Origin::Human),
                    _ if shows_agent_text => ReviewStatus::Pending,
                    Some(author) => ReviewStatus::Conflicted(author),
                    // Text matches neither side and no one is on record for it: a deletion the
                    // removal marks could not follow. Blame a person, the cautious choice.
                    None => ReviewStatus::Conflicted(Origin::Human),
                };
                ReviewHunk {
                    base_lines,
                    current_lines,
                    status,
                }
            })
            .collect()
    }

    pub fn hunk_text(&self, index: usize) -> Option<(String, String)> {
        let hunk = self.hunks().get(index)?.clone();
        let before = lines(&self.baseline).get(hunk.base_lines)?.concat();
        let after = lines(&self.current).get(hunk.current_lines)?.concat();
        Some((before, after))
    }

    /// Accept every hunk at `indices` (positions in [`FileReview::hunks`]): B takes C's text.
    pub fn accept(&mut self, indices: &[usize]) -> Result<()> {
        let hunks = self.pending_hunks(indices)?;
        let current = lines(&self.current);
        let mut baseline = lines(&self.baseline);
        for hunk in hunks.iter().rev() {
            let replacement = current.get(hunk.current_lines.clone()).unwrap_or_default();
            baseline.splice(hunk.base_lines.clone(), replacement.iter().copied());
        }
        self.baseline = baseline.concat();
        Ok(())
    }

    /// Reject every hunk at `indices`: C takes B's text back.
    pub fn reject(&mut self, indices: &[usize]) -> Result<()> {
        let hunks = self.pending_hunks(indices)?;
        let restored = self.restore_baseline_in(&hunks);
        self.set_current(restored, Origin::Baseline);
        Ok(())
    }

    /// Settle a `Conflicted` hunk. `KeepMine` makes C's text the new B, `TakeAgent` puts A's text
    /// back into C, `RestoreBaseline` puts B's text back into C.
    pub fn resolve(&mut self, index: usize, how: Resolution) -> Result<()> {
        let hunk = self
            .hunks()
            .into_iter()
            .nth(index)
            .ok_or_else(|| anyhow!("no hunk at {index}"))?;
        if !matches!(hunk.status, ReviewStatus::Conflicted(_)) {
            bail!("hunk {index} is not conflicted");
        }
        match how {
            Resolution::KeepMine => {
                let current = lines(&self.current);
                let mut baseline = lines(&self.baseline);
                let mine = current.get(hunk.current_lines.clone()).unwrap_or_default();
                baseline.splice(hunk.base_lines, mine.iter().copied());
                self.baseline = baseline.concat();
            }
            Resolution::TakeAgent => {
                let agent_text = self.agent_text_for(&hunk.base_lines)?;
                let mut current = lines(&self.current);
                current.splice(hunk.current_lines.clone(), lines(&agent_text));
                let taken = current.concat();
                self.set_current(taken, Origin::Agent);
                // A line the person typed that equals the agent's text would otherwise keep its
                // Human origin and leave the hunk conflicted.
                let start = hunk.current_lines.start;
                let end = start + lines(&agent_text).len();
                if let Some(origins) = self.origins.get_mut(start..end) {
                    origins.fill(Origin::Agent);
                }
                if let Some(removals) = self.removals.get_mut(start..=end) {
                    removals.fill(None);
                }
            }
            Resolution::RestoreBaseline => {
                let restored = self.restore_baseline_in(std::slice::from_ref(&hunk));
                self.set_current(restored, Origin::Baseline);
                // The person explicitly chose B over their own text here.
                let start = hunk.current_lines.start;
                let end = start + hunk.base_lines.len();
                if let Some(origins) = self.origins.get_mut(start..end) {
                    origins.fill(Origin::Baseline);
                }
            }
        }
        Ok(())
    }

    /// The person whose text sits in a hunk, or failing that another session, or an outside
    /// writer: the most protective answer first.
    fn outside_author(&self, current_lines: &Range<usize>) -> Option<Origin> {
        let origins = self
            .origins
            .get(current_lines.clone())
            .unwrap_or_default()
            .iter()
            .copied();
        let removals = self
            .removals
            .get(current_lines.start..=current_lines.end)
            .unwrap_or_default()
            .iter()
            .flatten()
            .copied();
        let authors: Vec<Origin> = origins.chain(removals).collect();
        let found = |wanted: fn(&Origin) -> bool| authors.iter().copied().find(wanted);
        found(|origin| *origin == Origin::Human)
            .or_else(|| found(|origin| matches!(origin, Origin::OtherSession(_))))
            .or_else(|| found(|origin| *origin == Origin::External))
    }

    fn pending_hunks(&self, indices: &[usize]) -> Result<Vec<ReviewHunk>> {
        ensure!(!indices.is_empty(), "no hunks given");
        let hunks = self.hunks();
        let mut chosen = Vec::with_capacity(indices.len());
        let mut sorted = indices.to_vec();
        sorted.sort_unstable();
        for (position, index) in sorted.iter().enumerate() {
            ensure!(
                position == 0 || sorted[position - 1] != *index,
                "hunk {index} given twice"
            );
            let hunk = hunks
                .get(*index)
                .ok_or_else(|| anyhow!("no hunk at {index}"))?;
            ensure!(
                hunk.status == ReviewStatus::Pending,
                "hunk {index} is conflicted; resolve it instead"
            );
            chosen.push(hunk.clone());
        }
        Ok(chosen)
    }

    fn restore_baseline_in(&self, hunks: &[ReviewHunk]) -> String {
        let base = lines(&self.baseline);
        let mut current = lines(&self.current);
        for hunk in hunks.iter().rev() {
            let original = base.get(hunk.base_lines.clone()).unwrap_or_default();
            current.splice(hunk.current_lines.clone(), original.iter().copied());
        }
        current.concat()
    }

    /// What the agent wrote over exactly this part of B. Fails when the hunk spans more or less
    /// than one agent change, where "the agent's version" is ambiguous.
    fn agent_text_for(&self, base_lines: &Range<usize>) -> Result<String> {
        let base = lines(&self.baseline);
        let agent = lines(&self.agent);
        let mut matching = changed_ranges(&base, &agent)
            .into_iter()
            .filter(|(agent_base, _)| touches(agent_base, base_lines));
        match (matching.next(), matching.next()) {
            (Some((agent_base, agent_lines)), None) if agent_base == *base_lines => {
                Ok(agent.get(agent_lines).unwrap_or_default().concat())
            }
            _ => bail!("no single agent change covers this hunk"),
        }
    }

    /// Replace C, keeping the origin of every unchanged line and giving `changed` to the rest.
    fn set_current(&mut self, content: String, changed: Origin) {
        let old = lines(&self.current);
        let new = lines(&content);
        let changes = changed_ranges(&old, &new);
        let mut touched = vec![false; old.len() + 1];
        for (old_range, _) in &changes {
            if let Some(boundaries) = touched.get_mut(old_range.start..=old_range.end) {
                boundaries.fill(true);
            }
        }
        let mut origins = Vec::with_capacity(new.len());
        let mut removals = vec![None; new.len() + 1];
        let mut old_position = 0;
        let mut new_position = 0;
        let mut changes = changes.into_iter();
        loop {
            let change = changes.next();
            let unchanged_end = change
                .as_ref()
                .map_or(old.len(), |(old_range, _)| old_range.start);
            for line in old_position..unchanged_end {
                origins.push(self.origins.get(line).copied().unwrap_or(changed));
            }
            // A removal mark stays on its boundary while the lines on both sides are unchanged.
            for boundary in old_position..=unchanged_end {
                let target = new_position + (boundary - old_position);
                if touched.get(boundary) == Some(&false)
                    && let (Some(Some(mark)), Some(slot)) =
                        (self.removals.get(boundary), removals.get_mut(target))
                {
                    *slot = Some(*mark);
                }
            }
            let Some((old_range, new_range)) = change else {
                break;
            };
            // A line a person typed stays theirs when someone else edits part of it: whole-line
            // diffs would otherwise let the agent claim their words by changing one character.
            let touched_human = old_range
                .clone()
                .any(|line| self.origins.get(line) == Some(&Origin::Human));
            let origin =
                if touched_human && matches!(changed, Origin::Agent | Origin::OtherSession(_)) {
                    Origin::Human
                } else {
                    changed
                };
            origins.extend(std::iter::repeat_n(origin, new_range.len()));
            if new_range.is_empty()
                && let Some(slot) = removals.get_mut(new_range.start)
            {
                *slot = Some(origin);
            }
            old_position = old_range.end;
            new_position = new_range.end;
        }
        self.origins = origins;
        self.removals = removals;
        self.current = content;
    }
}

pub fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// Changed regions between two line lists, as (old range, new range), in order.
pub(crate) fn changed_ranges(old: &[&str], new: &[&str]) -> Vec<(Range<usize>, Range<usize>)> {
    let mut tokens: collections::HashMap<&str, u32> = collections::HashMap::default();
    let mut old_tokens = Vec::with_capacity(old.len());
    let mut new_tokens = Vec::with_capacity(new.len());
    for (source, target) in [(old, &mut old_tokens), (new, &mut new_tokens)] {
        for line in source {
            let next = tokens.len() as u32;
            target.push(Token(*tokens.entry(*line).or_insert(next)));
        }
    }
    let mut diff = Diff::default();
    diff.compute_with(
        Algorithm::Histogram,
        &old_tokens,
        &new_tokens,
        tokens.len() as u32,
    );
    diff.hunks()
        .map(|hunk| {
            (
                hunk.before.start as usize..hunk.before.end as usize,
                hunk.after.start as usize..hunk.after.end as usize,
            )
        })
        .collect()
}

/// Two ranges touch when they overlap or meet, counting an empty range (an insertion point) as
/// touching its neighbours. Touching counts as a conflict so an edit right next to an agent hunk
/// is never silently folded into it.
fn touches(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start <= b.end && b.start <= a.end
}

/// Map a line range of `from` onto `to` through their unchanged lines. Fails when any line of the
/// range, or an insertion point's neighbour, differs between the two texts.
fn map_range(from: &[&str], to: &[&str], range: Range<usize>) -> Option<Range<usize>> {
    let mut mapping: Vec<Option<usize>> = vec![None; from.len() + 1];
    let mut from_position = 0;
    let mut to_position = 0;
    for (from_range, to_range) in changed_ranges(from, to)
        .into_iter()
        .chain([(from.len()..from.len(), to.len()..to.len())])
    {
        for offset in 0..from_range.start - from_position {
            if let Some(slot) = mapping.get_mut(from_position + offset) {
                *slot = Some(to_position + offset);
            }
        }
        from_position = from_range.end;
        to_position = to_range.end;
    }
    if let Some(slot) = mapping.get_mut(from.len()) {
        *slot = Some(to.len());
    }
    if range.is_empty() {
        let position = range.start;
        let after = mapping.get(position).copied().flatten();
        let before = position
            .checked_sub(1)
            .and_then(|previous| mapping.get(previous).copied().flatten())
            .map(|line| line + 1);
        return match (before, after) {
            (Some(start), Some(end)) if start == end => Some(start..start),
            (None, Some(start)) if position == 0 => Some(start..start),
            _ => None,
        };
    }
    let first = mapping.get(range.start).copied().flatten()?;
    for (offset, line) in range.clone().enumerate() {
        if mapping.get(line).copied().flatten()? != first + offset {
            return None;
        }
    }
    Some(first..first + range.len())
}
