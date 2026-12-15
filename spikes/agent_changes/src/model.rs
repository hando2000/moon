use anyhow::{Result, anyhow, bail};
use similar::{Algorithm, DiffOp, capture_diff_slices};
use std::ops::Range;

/// One file seen by one agent session: B (baseline), A (agent result) and C (current text).
/// Hunk state is never stored; it is recomputed from the three texts (ADR-03).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileReview {
    baseline: String,
    agent: String,
    current: String,
    /// Who wrote each line of C, kept by position through every change. A hunk that shows a
    /// person's line is never `Pending`, even after the agent rewrites the file around it
    /// (finding 2) or the line repeats text the agent also wrote (review G02-1, item 1).
    origins: Vec<Origin>,
    decisions: Vec<Decision>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Baseline,
    Agent,
    Human,
    /// Written by another agent session on the same file. It does not block Accept or Reject by
    /// itself: the hunk is `Pending` only while C matches this session's A exactly.
    OtherSession,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkStatus {
    /// C shows exactly what the agent wrote over this part of B.
    Pending,
    /// A person edited text inside the agent's change; accepting or rejecting blindly would
    /// lose someone's work, so only `resolve` applies.
    Conflicted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AgentHunk {
    pub base_lines: Range<usize>,
    pub current_lines: Range<usize>,
    pub status: HunkStatus,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    KeepMine,
    TakeAgent,
    RestoreBaseline,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecisionKind {
    Accept,
    Reject,
    Resolve(Resolution),
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Snapshot {
    baseline: String,
    agent: String,
    current: String,
    origins: Vec<Origin>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Decision {
    pub kind: DecisionKind,
    before: Snapshot,
    after: Snapshot,
}

impl Decision {
    pub fn current_before(&self) -> &str {
        &self.before.current
    }
}

impl FileReview {
    pub fn new(baseline: impl Into<String>) -> Self {
        let baseline = baseline.into();
        Self {
            agent: baseline.clone(),
            current: baseline.clone(),
            origins: vec![Origin::Baseline; lines(&baseline).len()],
            baseline,
            decisions: Vec::new(),
        }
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

    pub fn decisions(&self) -> &[Decision] {
        &self.decisions
    }

    pub fn origins(&self) -> &[Origin] {
        &self.origins
    }

    /// Rebuild a review saved by the ledger. The decision history is not restored: undo does not
    /// survive a restart in the spike.
    pub fn restore(baseline: String, agent: String, current: String, origins: Vec<Origin>) -> Self {
        Self {
            baseline,
            agent,
            current,
            origins,
            decisions: Vec::new(),
        }
    }

    /// The agent wrote the whole file. Real CLIs read the file first, so `content` already holds
    /// whatever the person typed before the agent read it.
    pub fn agent_write(&mut self, content: impl Into<String>) {
        let content = content.into();
        self.agent = content.clone();
        self.set_current(content, Origin::Agent);
    }

    /// A person changed C. Edits outside every agent hunk are folded into B and A as well, so
    /// they never show up as agent changes and Reject can never undo them (invariant I1).
    /// Edits that touch an agent hunk stay only in C and turn that hunk `Conflicted`.
    pub fn human_edit(&mut self, content: impl Into<String>) {
        self.outside_edit(content.into(), Origin::Human);
    }

    /// Another session wrote the file, or a decision on another session's layer changed it.
    pub fn session_edit(&mut self, content: impl Into<String>) {
        self.outside_edit(content.into(), Origin::OtherSession);
    }

    fn outside_edit(&mut self, content: String, origin: Origin) {
        let old_current = lines(&self.current);
        let new_current = lines(&content);
        let agent_spans: Vec<Range<usize>> = hunks(&lines(&self.baseline), &old_current)
            .into_iter()
            .map(|(_, current)| current)
            .collect();

        let mut baseline = lines(&self.baseline)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let mut agent = lines(&self.agent)
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>();
        let base_view = lines(&self.baseline);
        let agent_view = lines(&self.agent);

        // Apply from the bottom so earlier ranges keep their line numbers.
        for (old_range, new_range) in hunks(&old_current, &new_current).into_iter().rev() {
            if agent_spans
                .iter()
                .any(|span| touches(span, &old_range))
            {
                continue;
            }
            let replacement: Vec<String> = new_current[new_range]
                .iter()
                .map(|line| (*line).to_owned())
                .collect();
            if let (Some(in_base), Some(in_agent)) = (
                map_range(&old_current, &base_view, old_range.clone()),
                map_range(&old_current, &agent_view, old_range),
            ) {
                baseline.splice(in_base, replacement.clone());
                agent.splice(in_agent, replacement);
            }
            // Otherwise the edit sits where B, A and C no longer line up (for example next to a
            // line the agent wrote and a reject removed). It stays only in C, marked by origin,
            // so no later decision can drop it.
        }
        self.baseline = baseline.concat();
        self.agent = agent.concat();
        self.set_current(content, origin);
    }

    pub fn hunks(&self) -> Vec<AgentHunk> {
        let base = lines(&self.baseline);
        let current = lines(&self.current);
        let agent = lines(&self.agent);
        let agent_hunks = hunks(&base, &agent);
        hunks(&base, &current)
            .into_iter()
            .map(|(base_lines, current_lines)| {
                let exact = agent_hunks.iter().any(|(agent_base, agent_range)| {
                    *agent_base == base_lines
                        && agent[agent_range.clone()] == current[current_lines.clone()]
                });
                let shows_human_line = self
                    .origins
                    .get(current_lines.clone())
                    .is_some_and(|origins| origins.contains(&Origin::Human));
                let exact = exact && !shows_human_line;
                AgentHunk {
                    base_lines,
                    current_lines,
                    status: if exact {
                        HunkStatus::Pending
                    } else {
                        HunkStatus::Conflicted
                    },
                }
            })
            .collect()
    }

    pub fn accept(&mut self, index: usize) -> Result<()> {
        let hunk = self.pending(index)?;
        self.decide(DecisionKind::Accept, |review| {
            review.baseline = splice(
                &review.baseline,
                hunk.base_lines.clone(),
                &slice(&review.current, hunk.current_lines.clone()),
            );
        });
        Ok(())
    }

    pub fn reject(&mut self, index: usize) -> Result<()> {
        let hunk = self.pending(index)?;
        self.decide(DecisionKind::Reject, |review| {
            let restored = splice(
                &review.current,
                hunk.current_lines.clone(),
                &slice(&review.baseline, hunk.base_lines.clone()),
            );
            review.set_current(restored, Origin::Baseline);
        });
        Ok(())
    }

    pub fn resolve(&mut self, index: usize, how: Resolution) -> Result<()> {
        let hunk = self
            .hunks()
            .into_iter()
            .nth(index)
            .ok_or_else(|| anyhow!("no hunk at {index}"))?;
        if hunk.status != HunkStatus::Conflicted {
            bail!("hunk {index} is not conflicted");
        }
        let agent_text = match how {
            Resolution::TakeAgent => Some(self.agent_text_for(&hunk.base_lines)?),
            Resolution::KeepMine | Resolution::RestoreBaseline => None,
        };
        self.decide(DecisionKind::Resolve(how), |review| match how {
            Resolution::KeepMine => {
                let mine = slice(&review.current, hunk.current_lines.clone());
                review.baseline = splice(&review.baseline, hunk.base_lines.clone(), &mine);
            }
            Resolution::TakeAgent => {
                if let Some(agent_text) = &agent_text {
                    let taken = splice(&review.current, hunk.current_lines.clone(), agent_text);
                    // Mark the region by hand: a line the person typed that happens to equal
                    // the agent's text would otherwise keep its Human origin.
                    let start = hunk.current_lines.start;
                    review.set_current(taken, Origin::Agent);
                    let end = start + lines(agent_text).len();
                    if let Some(origins) = review.origins.get_mut(start..end) {
                        origins.fill(Origin::Agent);
                    }
                }
            }
            Resolution::RestoreBaseline => {
                let restored = splice(
                    &review.current,
                    hunk.current_lines.clone(),
                    &slice(&review.baseline, hunk.base_lines.clone()),
                );
                review.set_current(restored, Origin::Baseline);
            }
        });
        Ok(())
    }

    /// Undo the latest decision, but only while nothing has changed since it: rolling back over a
    /// later human edit would lose that edit.
    pub fn undo_last(&mut self) -> Result<()> {
        let decision = self
            .decisions
            .last()
            .ok_or_else(|| anyhow!("nothing to undo"))?;
        if self.snapshot() != decision.after {
            bail!("the file changed after the decision; undo would discard those changes");
        }
        let before = decision.before.clone();
        self.decisions.pop();
        self.baseline = before.baseline;
        self.agent = before.agent;
        self.current = before.current;
        self.origins = before.origins;
        Ok(())
    }

    /// What the agent wrote over exactly this part of B. Fails when the person's edit spans more
    /// or less than one agent hunk, where "the agent's version" is ambiguous.
    fn agent_text_for(&self, base_lines: &Range<usize>) -> Result<String> {
        let base = lines(&self.baseline);
        let agent = lines(&self.agent);
        let mut matching = hunks(&base, &agent)
            .into_iter()
            .filter(|(agent_base, _)| touches(agent_base, base_lines));
        match (matching.next(), matching.next()) {
            (Some((agent_base, agent_range)), None) if agent_base == *base_lines => {
                Ok(agent[agent_range].concat())
            }
            _ => bail!("no single agent change covers this hunk"),
        }
    }

    /// Replace C, keeping the origin of every unchanged line and giving `changed` to the rest.
    fn set_current(&mut self, content: String, changed: Origin) {
        let old = lines(&self.current);
        let new = lines(&content);
        let mut origins = Vec::with_capacity(new.len());
        for op in capture_diff_slices(Algorithm::Myers, &old, &new) {
            match op {
                DiffOp::Equal { old_index, len, .. } => origins.extend(
                    (old_index..old_index + len)
                        .map(|line| self.origins.get(line).copied().unwrap_or(changed)),
                ),
                other => {
                    // A line a person typed stays theirs when someone else edits part of it
                    // (review G02-2, item 1): diff works on whole lines, so the agent adding one
                    // character would otherwise claim the person's words.
                    let touched_human = other.old_range().any(|line| {
                        self.origins.get(line).copied() == Some(Origin::Human)
                    });
                    let origin = if touched_human && matches!(changed, Origin::Agent | Origin::OtherSession) {
                        Origin::Human
                    } else {
                        changed
                    };
                    origins.extend(std::iter::repeat_n(origin, other.new_range().len()));
                }
            }
        }
        self.origins = origins;
        self.current = content;
    }

    fn pending(&self, index: usize) -> Result<AgentHunk> {
        let hunk = self
            .hunks()
            .into_iter()
            .nth(index)
            .ok_or_else(|| anyhow!("no hunk at {index}"))?;
        if hunk.status != HunkStatus::Pending {
            bail!("hunk {index} is conflicted; resolve it instead");
        }
        Ok(hunk)
    }

    fn decide(&mut self, kind: DecisionKind, apply: impl FnOnce(&mut Self)) {
        let before = self.snapshot();
        apply(self);
        let after = self.snapshot();
        self.decisions.push(Decision {
            kind,
            before,
            after,
        });
    }

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            baseline: self.baseline.clone(),
            agent: self.agent.clone(),
            current: self.current.clone(),
            origins: self.origins.clone(),
        }
    }
}

pub fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

fn slice(text: &str, range: Range<usize>) -> String {
    lines(text)
        .get(range)
        .map(|lines| lines.concat())
        .unwrap_or_default()
}

fn splice(text: &str, range: Range<usize>, replacement: &str) -> String {
    let mut all = lines(text);
    let end = range.end.min(all.len());
    let start = range.start.min(end);
    all.splice(start..end, lines(replacement));
    all.concat()
}

/// Changed regions between two line lists, as (old range, new range).
fn hunks(old: &[&str], new: &[&str]) -> Vec<(Range<usize>, Range<usize>)> {
    let mut result: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    for op in capture_diff_slices(Algorithm::Myers, old, new) {
        if let DiffOp::Equal { .. } = op {
            continue;
        }
        let old_range = op.old_range();
        let new_range = op.new_range();
        match result.last_mut() {
            Some((last_old, last_new))
                if last_old.end == old_range.start && last_new.end == new_range.start =>
            {
                last_old.end = old_range.end;
                last_new.end = new_range.end;
            }
            _ => result.push((old_range, new_range)),
        }
    }
    result
}

/// Two ranges touch when they overlap or meet, counting an empty range (an insertion point) as
/// touching its neighbours. Touching counts as a conflict so an edit next to an agent hunk is
/// never silently folded into it.
fn touches(a: &Range<usize>, b: &Range<usize>) -> bool {
    a.start <= b.end && b.start <= a.end
}

/// Map a line range of `from` onto `to` through their unchanged lines. Fails when any line of the
/// range, or an insertion point's neighbour, was changed between the two texts.
fn map_range(from: &[&str], to: &[&str], range: Range<usize>) -> Option<Range<usize>> {
    let mut mapping: Vec<Option<usize>> = vec![None; from.len() + 1];
    for op in capture_diff_slices(Algorithm::Myers, from, to) {
        if let DiffOp::Equal {
            old_index,
            new_index,
            len,
        } = op
        {
            for offset in 0..len {
                mapping[old_index + offset] = Some(new_index + offset);
            }
        }
    }
    mapping[from.len()] = Some(to.len());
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
