use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

use agent_pieces::{ENCLOSING_SYMBOLS, FAILURE_PACKET, MAX_PACKET_TOKENS};
use agent_spi::{PieceOutcome, TokenUsage};
use anyhow::{Result, ensure};

use crate::{
    BOOTSTRAP_SEED, Branch, Comparison, Decision, Estimate, RunRecord, RunSource, TaskSet, compare,
    decide,
    statistics::{RESAMPLES, progress, usable},
};

const NOT_RUN: &str = "not run";
/// The pilot's size as the blueprint proposes it.
const PLANNED_TASKS: usize = 40;
const PLANNED_REPEATS: u32 = 3;
const MAX_PIECE_MS: u64 = 150;

pub struct ReportInput<'a> {
    pub tasks: &'a TaskSet,
    pub records: &'a [RunRecord],
    pub repeats: u32,
}

/// Writes the gate report. Numbers come only from live runs; everything else says "not run".
pub fn render(input: &ReportInput) -> Result<String> {
    let validated = input
        .tasks
        .validated()
        .into_iter()
        .map(|task| (task.id.clone(), task.digest()))
        .collect::<BTreeMap<_, _>>();
    let live = usable(input.records, &validated).collect::<Vec<_>>();
    let setups = live
        .iter()
        .map(|record| {
            (
                record.model.as_str(),
                record.max_steps,
                record.check_sandboxed,
            )
        })
        .collect::<BTreeSet<_>>();
    ensure!(
        setups.len() <= 1,
        "the results mix models, step limits or sandboxes ({setups:?}); branches are only comparable within one"
    );
    let comparisons = Branch::ALL
        .into_iter()
        .filter(|branch| *branch != Branch::A0)
        .map(|branch| compare(input.records, &validated, branch, input.repeats))
        .collect::<Vec<_>>();

    let mut out = String::new();
    writeln!(out, "# Harness pilot: gate report\n")?;
    write_protocol(&mut out, input, &validated, &live)?;
    write_gates(&mut out, input, &validated, &comparisons)?;
    write_comparisons(&mut out, &comparisons)?;
    write_branches(&mut out, input, &validated, &live)?;
    write_pieces(&mut out, &live)?;
    write_excluded(&mut out, input, &validated)?;
    Ok(out)
}

fn write_protocol(
    out: &mut String,
    input: &ReportInput,
    validated: &BTreeMap<String, String>,
    live: &[&RunRecord],
) -> Result<()> {
    writeln!(out, "## Protocol\n")?;
    writeln!(
        out,
        "The rule, written before any run: keep a piece if success is not more than 2 percentage points below A0, and at least one target metric improves with a 95% interval that does not contain 0. An unclear result leaves the piece in Trying, off by default.\n"
    )?;
    writeln!(
        out,
        "- Tasks: {} validated of {} written ({PLANNED_TASKS} planned). Only validated tasks count.",
        validated.len(),
        input.tasks.tasks.len(),
    )?;
    writeln!(
        out,
        "- Repeats of each task in each branch: {} ({PLANNED_REPEATS} planned).",
        input.repeats
    )?;
    let model = live.first().map_or(NOT_RUN.to_string(), |record| {
        format!("{}, at most {} steps", record.model, record.max_steps)
    });
    writeln!(out, "- Model: {model}.")?;
    let days = live
        .iter()
        .filter_map(|record| chrono::DateTime::from_timestamp_millis(record.turn.started_at))
        .map(|time| time.format("%Y-%m-%d").to_string())
        .collect::<BTreeSet<_>>();
    let days = match days.len() {
        0 => NOT_RUN.to_string(),
        1 => days.into_iter().collect(),
        count => format!(
            "{} (▲ {count} days; the protocol asks for one)",
            days.into_iter().collect::<Vec<_>>().join(", ")
        ),
    };
    writeln!(out, "- Days of the runs (UTC): {days}.")?;
    writeln!(
        out,
        "- Intervals: percentile bootstrap over tasks, which keeps the two sides of a pair together; {RESAMPLES} resamples, seed {BOOTSTRAP_SEED}. Fewer than 10 tasks give no interval; the written rule does not mention this limit.\n"
    )?;
    Ok(())
}

fn write_gates(
    out: &mut String,
    input: &ReportInput,
    validated: &BTreeMap<String, String>,
    comparisons: &[Comparison],
) -> Result<()> {
    writeln!(out, "## Gates\n")?;
    writeln!(out, "| Stage | Gate | Result |")?;
    writeln!(out, "| --- | --- | --- |")?;
    let planned = validated.len() * input.repeats as usize;
    let done = progress(input.records, validated, Branch::A0, input.repeats);
    let baseline = match done {
        0 => NOT_RUN.to_string(),
        done if done < planned => format!("incomplete: {done} of {planned} runs"),
        _ => format!("the task set ran to the end, {planned} runs"),
    };
    writeln!(out, "| 0 | The task set runs on A0 | {baseline} |")?;
    for comparison in comparisons {
        let stage = match comparison.branch {
            Branch::A3 | Branch::A4 => 3,
            _ => 2,
        };
        let result = match decide(comparison) {
            Decision::NotRun => NOT_RUN.to_string(),
            Decision::Incomplete => format!(
                "undecided: {} of {} pairs",
                comparison.paired_runs, comparison.planned_runs
            ),
            Decision::Keep { improved } => format!("keep: improves {}", improved.join(" and ")),
            Decision::Trying { reason } => format!("stay in Trying: {reason}"),
        };
        writeln!(
            out,
            "| {stage} | {}: {} | {result} |",
            comparison.branch,
            comparison.branch.pieces().join(", ")
        )?;
    }
    writeln!(out)?;
    Ok(())
}

fn write_comparisons(out: &mut String, comparisons: &[Comparison]) -> Result<()> {
    writeln!(out, "## Against A0, on the same tasks\n")?;
    writeln!(
        out,
        "| Branch | Pairs | Tasks | Success in A0 and branch | Success, points | Uncached input per passed task | Steps to a passing check, median |"
    )?;
    writeln!(out, "| --- | --- | --- | --- | --- | --- | --- |")?;
    for comparison in comparisons {
        if comparison.paired_runs == 0 {
            writeln!(
                out,
                "| {} | 0 | 0 | {NOT_RUN} | {NOT_RUN} | {NOT_RUN} | {NOT_RUN} |",
                comparison.branch
            )?;
            continue;
        }
        writeln!(
            out,
            "| {} | {} | {} | {:.1}%, {:.1}% | {} | {} | {} |",
            comparison.branch,
            comparison.paired_runs,
            comparison.tasks,
            comparison.baseline_success,
            comparison.branch_success,
            describe(comparison.success, "").unwrap_or_else(|| format!(
                "{:+.1} (no interval)",
                comparison.branch_success - comparison.baseline_success
            )),
            describe(comparison.uncached_input, "%").unwrap_or_else(|| "no value".into()),
            describe(comparison.steps_to_pass, "")
                .unwrap_or_else(|| format!("no value ({} pairs)", comparison.pairs_with_recovery)),
        )?;
    }
    writeln!(
        out,
        "\nValues are the branch minus A0, with the 95% interval in brackets. The proposed targets, which are not part of the rule, are 10% less uncached input and one step less.\n"
    )?;
    for comparison in comparisons {
        if comparison.pairs_without_usage > 0 {
            writeln!(
                out,
                "▲ {}: {} of {} pairs are left out of the token metric, because the provider did not report all their usage. What is left can be a biased part, so the metric does not count as improved.\n",
                comparison.branch, comparison.pairs_without_usage, comparison.paired_runs
            )?;
        }
    }
    Ok(())
}

fn describe(estimate: Option<Estimate>, unit: &str) -> Option<String> {
    let bound = |value: f64| {
        if value.is_finite() {
            format!("{value:+.1}{unit}")
        } else {
            "unbounded".into()
        }
    };
    let estimate = estimate?;
    Some(format!(
        "{} [{}, {}], {} tasks",
        bound(estimate.value),
        bound(estimate.lower),
        bound(estimate.upper),
        estimate.tasks
    ))
}

fn write_branches(
    out: &mut String,
    input: &ReportInput,
    validated: &BTreeMap<String, String>,
    live: &[&RunRecord],
) -> Result<()> {
    writeln!(out, "## Branches\n")?;
    writeln!(
        out,
        "| Branch | Pieces | Runs | Input tokens | Cached | Output tokens | Median steps | Median agent time |"
    )?;
    writeln!(out, "| --- | --- | --- | --- | --- | --- | --- | --- |")?;
    for branch in Branch::ALL {
        let pieces = match branch.pieces() {
            [] => "none".to_string(),
            pieces => pieces.join(", "),
        };
        let runs = live
            .iter()
            .filter(|record| record.branch == branch)
            .collect::<Vec<_>>();
        if runs.is_empty() {
            writeln!(
                out,
                "| {branch} | {pieces} | {NOT_RUN} | {NOT_RUN} | {NOT_RUN} | {NOT_RUN} | {NOT_RUN} | {NOT_RUN} |"
            )?;
            continue;
        }
        let mut usage = TokenUsage::default();
        for record in &runs {
            usage += record.turn.usage;
        }
        let cached = if usage.input == 0 {
            "no value".to_string()
        } else {
            format!(
                "{:.1}%",
                100.0 * usage.cached_input as f64 / usage.input as f64
            )
        };
        let steps = percentile(runs.iter().map(|run| u64::from(run.turn.steps)), 50);
        let time = percentile(
            runs.iter()
                .map(|run| (run.turn.ended_at - run.turn.started_at).max(0) as u64),
            50,
        );
        writeln!(
            out,
            "| {branch} | {pieces} | {} of {} | {} | {cached} | {} | {} | {:.1} s |",
            progress(input.records, validated, branch, input.repeats),
            validated.len() * input.repeats as usize,
            usage.input,
            usage.output,
            steps.unwrap_or_default(),
            time.unwrap_or_default() as f64 / 1000.0,
        )?;
    }
    writeln!(out)?;
    Ok(())
}

fn write_pieces(out: &mut String, live: &[&RunRecord]) -> Result<()> {
    writeln!(out, "## Cost of the pieces\n")?;
    writeln!(
        out,
        "| Piece | Tool calls | Added time, p95, at most {MAX_PIECE_MS} ms | Failed or out of time, at most 2% | Largest addition, at most {MAX_PACKET_TOKENS} tokens for {FAILURE_PACKET} |"
    )?;
    writeln!(out, "| --- | --- | --- | --- | --- |")?;
    // `read_symbol` is a tool of its own and adds nothing to other calls.
    for piece in [ENCLOSING_SYMBOLS, FAILURE_PACKET] {
        let runs = live
            .iter()
            .flat_map(|record| &record.turn.tools)
            .flat_map(|tool| &tool.pieces)
            .filter(|run| &*run.piece.0 == piece)
            .collect::<Vec<_>>();
        let (Some(time), Some(tokens)) = (
            percentile(runs.iter().map(|run| run.duration_ms), 95),
            runs.iter().map(|run| run.added_tokens).max(),
        ) else {
            writeln!(
                out,
                "| {piece} | {NOT_RUN} | {NOT_RUN} | {NOT_RUN} | {NOT_RUN} |"
            )?;
            continue;
        };
        let skipped = runs
            .iter()
            .filter(|run| matches!(run.outcome, PieceOutcome::TimedOut | PieceOutcome::Failed))
            .count();
        writeln!(
            out,
            "| {piece} | {} | {time} ms | {:.1}% | {tokens} |",
            runs.len(),
            100.0 * skipped as f64 / runs.len() as f64,
        )?;
    }
    writeln!(out)?;
    Ok(())
}

fn write_excluded(
    out: &mut String,
    input: &ReportInput,
    validated: &BTreeMap<String, String>,
) -> Result<()> {
    let replayed = input
        .records
        .iter()
        .filter(|record| record.source == RunSource::Replay)
        .count();
    let live = input
        .records
        .iter()
        .filter(|record| record.source == RunSource::Live);
    let failed = live.clone().filter(|record| record.provider_failed).count();
    let outdated = live
        .filter(|record| {
            !record.provider_failed && validated.get(&record.task) != Some(&record.task_digest)
        })
        .count();
    writeln!(out, "## Results that do not count\n")?;
    writeln!(
        out,
        "- Replays of recorded answers, which are no evidence: {replayed}."
    )?;
    writeln!(
        out,
        "- Live runs that the provider or the connection ended: {failed}."
    )?;
    writeln!(
        out,
        "- Live runs of tasks that are not validated or have changed since: {outdated}."
    )?;
    let missing = input
        .tasks
        .tasks
        .iter()
        .filter(|task| !validated.contains_key(&task.id))
        .map(|task| task.id.as_str())
        .collect::<Vec<_>>();
    if !missing.is_empty() {
        writeln!(out, "- Tasks not validated: {}.", missing.join(", "))?;
    }
    Ok(())
}

fn percentile(values: impl Iterator<Item = u64>, percent: usize) -> Option<u64> {
    let mut values = values.collect::<Vec<_>>();
    values.sort_unstable();
    let index = (values.len() * percent).div_ceil(100).max(1) - 1;
    values.get(index).copied()
}
