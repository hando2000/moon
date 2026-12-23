use std::collections::{BTreeMap, BTreeSet};

use agent_spi::UsageSource;

use crate::{Branch, RunRecord, RunSource};

/// Fixed, so that the same results always give the same report.
pub const BOOTSTRAP_SEED: u64 = 0x4d6f_6f6e_4576_616c;
pub(crate) const RESAMPLES: usize = 10_000;
/// How many points a branch may lose against A0.
const MAX_SUCCESS_LOSS: f64 = 2.0;
/// Absorbs the rounding of fractions such as 1/50, which must not decide a case on the limit.
const ROUNDING: f64 = 1e-9;
/// With fewer tasks a percentile interval is much too narrow, and one task alone would always
/// give an interval of width 0. The written rule sets no such minimum, because it assumes 40.
const MIN_TASKS_FOR_INTERVAL: usize = 10;

/// A value with its 95% interval. A bound is infinite when some resamples have no value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Estimate {
    pub value: f64,
    pub lower: f64,
    pub upper: f64,
    pub tasks: usize,
}

impl Estimate {
    /// Every target metric improves by going down.
    pub fn improves(&self) -> bool {
        self.value < 0.0 && self.upper < 0.0
    }
}

/// A branch against A0, on the same tasks and repeats.
#[derive(Clone, Debug, PartialEq)]
pub struct Comparison {
    pub branch: Branch,
    pub tasks: usize,
    pub paired_runs: usize,
    pub planned_runs: usize,
    /// Success of A0 and of the branch, in percent.
    pub baseline_success: f64,
    pub branch_success: f64,
    /// Percentage points.
    pub success: Option<Estimate>,
    /// Change in percent of the uncached input tokens spent for each run that passed.
    pub uncached_input: Option<Estimate>,
    /// Pairs left out of `uncached_input` because the provider did not report all their usage.
    pub pairs_without_usage: usize,
    /// Steps from the first failed check to the next that passed.
    pub steps_to_pass: Option<Estimate>,
    /// Pairs in which both runs had a failed check and then one that passed.
    pub pairs_with_recovery: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Decision {
    /// There is no live run of A0 or of the branch.
    NotRun,
    /// Some planned pairs are missing, so the rule cannot be applied yet.
    Incomplete,
    Keep {
        improved: Vec<&'static str>,
    },
    /// The piece stays off by default.
    Trying {
        reason: String,
    },
}

#[derive(Clone, Copy, Default)]
struct Totals {
    runs: f64,
    passed: f64,
    uncached: f64,
}

/// One task's results in A0 and in the branch.
#[derive(Clone, Copy, Default)]
struct TaskPair {
    baseline: Totals,
    branch: Totals,
}

fn percent(totals: Totals) -> f64 {
    100.0 * totals.passed / totals.runs
}

/// Uses the live runs of `tasks`, given with their current digests. When a run was repeated, the
/// last one counts.
pub fn compare(
    records: &[RunRecord],
    tasks: &BTreeMap<String, String>,
    branch: Branch,
    repeats: u32,
) -> Comparison {
    let mut runs = BTreeMap::new();
    for record in usable(records, tasks) {
        runs.insert((record.task.as_str(), record.branch, record.repeat), record);
    }
    let mut success = Vec::new();
    let mut usage = Vec::new();
    let mut steps = Vec::new();
    let mut paired_runs = 0;
    let mut pairs_without_usage = 0;
    let mut pairs_with_recovery = 0;
    for task in tasks.keys() {
        let mut task_success = TaskPair::default();
        let mut task_usage = TaskPair::default();
        let mut task_steps = Vec::new();
        for repeat in 0..repeats {
            let (Some(baseline), Some(treated)) = (
                runs.get(&(task.as_str(), Branch::A0, repeat)),
                runs.get(&(task.as_str(), branch, repeat)),
            ) else {
                continue;
            };
            paired_runs += 1;
            let has_usage = [baseline, treated]
                .iter()
                .all(|record| record.turn.usage.source == UsageSource::Provider);
            if !has_usage {
                pairs_without_usage += 1;
            }
            for pair in [
                Some(&mut task_success),
                has_usage.then_some(&mut task_usage),
            ]
            .into_iter()
            .flatten()
            {
                for (totals, record) in
                    [(&mut pair.baseline, baseline), (&mut pair.branch, treated)]
                {
                    totals.runs += 1.0;
                    totals.passed += f64::from(u8::from(record.success));
                    totals.uncached += record.turn.usage.uncached_input() as f64;
                }
            }
            if let (Some(before), Some(after)) = (baseline.steps_to_pass(), treated.steps_to_pass())
            {
                pairs_with_recovery += 1;
                task_steps.push(f64::from(after) - f64::from(before));
            }
        }
        if task_success.baseline.runs > 0.0 {
            success.push(task_success);
        }
        if task_usage.baseline.runs > 0.0 {
            usage.push(task_usage);
        }
        if !task_steps.is_empty() {
            steps.push(task_steps.iter().sum::<f64>() / task_steps.len() as f64);
        }
    }
    let mean_success = |side: fn(&TaskPair) -> Totals| {
        if success.is_empty() {
            return f64::NAN;
        }
        success.iter().map(|pair| percent(side(pair))).sum::<f64>() / success.len() as f64
    };
    Comparison {
        branch,
        tasks: success.len(),
        paired_runs,
        planned_runs: tasks.len() * repeats as usize,
        baseline_success: mean_success(|pair| pair.baseline),
        branch_success: mean_success(|pair| pair.branch),
        success: paired_bootstrap(&success, BOOTSTRAP_SEED, mean_difference),
        uncached_input: paired_bootstrap(&usage, BOOTSTRAP_SEED, uncached_change),
        pairs_without_usage,
        steps_to_pass: paired_bootstrap(&steps, BOOTSTRAP_SEED, median),
        pairs_with_recovery,
    }
}

/// Live runs of the current tasks that a provider outage did not end.
pub(crate) fn usable<'a>(
    records: &'a [RunRecord],
    tasks: &'a BTreeMap<String, String>,
) -> impl Iterator<Item = &'a RunRecord> {
    records.iter().filter(|record| {
        record.source == RunSource::Live
            && !record.provider_failed
            && tasks.get(&record.task) == Some(&record.task_digest)
    })
}

fn mean_difference(sample: &[TaskPair]) -> Option<f64> {
    let sum: f64 = sample
        .iter()
        .map(|pair| percent(pair.branch) - percent(pair.baseline))
        .sum();
    (!sample.is_empty()).then(|| sum / sample.len() as f64)
}

/// `None` when one side never passed, because tokens for each passed run then have no value.
fn uncached_change(sample: &[TaskPair]) -> Option<f64> {
    let per_pass = |side: fn(&TaskPair) -> Totals| {
        let passed: f64 = sample.iter().map(|pair| side(pair).passed).sum();
        let uncached: f64 = sample.iter().map(|pair| side(pair).uncached).sum();
        (passed > 0.0).then(|| uncached / passed)
    };
    let baseline = per_pass(|pair| pair.baseline)?;
    let branch = per_pass(|pair| pair.branch)?;
    (baseline > 0.0).then(|| 100.0 * (branch / baseline - 1.0))
}

fn median(sample: &[f64]) -> Option<f64> {
    let mut sorted = sample.to_vec();
    sorted.sort_by(f64::total_cmp);
    let upper = *sorted.get(sorted.len() / 2)?;
    if sorted.len() % 2 == 1 {
        return Some(upper);
    }
    Some((sorted.get(sorted.len() / 2 - 1)? + upper) / 2.0)
}

/// The percentile interval of `statistic` over resampled tasks. Each item holds both sides of one
/// task, so a resample never separates them. Returns `None` for fewer items than an interval
/// needs, or when the statistic has no value for the items themselves.
///
/// A resample without a value counts as infinitely bad, so that it can only prevent a decision.
pub fn paired_bootstrap<T: Clone>(
    items: &[T],
    seed: u64,
    statistic: impl Fn(&[T]) -> Option<f64>,
) -> Option<Estimate> {
    if items.len() < MIN_TASKS_FOR_INTERVAL {
        return None;
    }
    let value = statistic(items)?;
    let mut random = Random(seed);
    let mut sample = Vec::with_capacity(items.len());
    let mut values = Vec::with_capacity(RESAMPLES);
    for _ in 0..RESAMPLES {
        sample.clear();
        sample
            .extend((0..items.len()).filter_map(|_| items.get(random.below(items.len())).cloned()));
        values.push(statistic(&sample).unwrap_or(f64::INFINITY));
    }
    values.sort_by(f64::total_cmp);
    let tail = RESAMPLES / 40;
    Some(Estimate {
        value,
        lower: *values.get(tail)?,
        upper: *values.get(RESAMPLES - 1 - tail)?,
        tasks: items.len(),
    })
}

/// SplitMix64. Library generators may change what a seed gives in a new version.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, limit: usize) -> usize {
        ((u128::from(self.next()) * limit as u128) >> 64) as usize
    }
}

pub const UNCACHED_INPUT: &str = "uncached input per passed task";
pub const STEPS_TO_PASS: &str = "steps to a passing check";

/// The rule as the blueprint states it: keep the piece if success is not more than 2 points below
/// A0 and at least one target metric improves with an interval that does not contain 0. Anything
/// else leaves the piece in Trying.
pub fn decide(comparison: &Comparison) -> Decision {
    if comparison.paired_runs == 0 {
        return Decision::NotRun;
    }
    if comparison.paired_runs < comparison.planned_runs {
        return Decision::Incomplete;
    }
    let Some(success) = comparison.success else {
        return Decision::Trying {
            reason: format!(
                "{} tasks are too few; an interval needs {MIN_TASKS_FOR_INTERVAL}",
                comparison.tasks
            ),
        };
    };
    if success.value < -MAX_SUCCESS_LOSS - ROUNDING {
        return Decision::Trying {
            reason: format!(
                "success is {:.1} points below A0, more than the {MAX_SUCCESS_LOSS:.0} allowed",
                -success.value
            ),
        };
    }
    // The pairs without usage are not a random part: long runs lose their report more often.
    let tokens_count = comparison.pairs_without_usage == 0;
    let improved = [
        (
            UNCACHED_INPUT,
            comparison.uncached_input.filter(|_| tokens_count),
        ),
        (STEPS_TO_PASS, comparison.steps_to_pass),
    ]
    .into_iter()
    .filter(|(_, estimate)| estimate.is_some_and(|estimate| estimate.improves()))
    .map(|(name, _)| name)
    .collect::<Vec<_>>();
    if improved.is_empty() {
        let mut reason =
            "no target metric improves with an interval that excludes 0".to_string();
        if !tokens_count {
            reason.push_str(&format!(
                "; {UNCACHED_INPUT} does not count, because {} of {} pairs lack usage",
                comparison.pairs_without_usage, comparison.paired_runs
            ));
        }
        return Decision::Trying { reason };
    }
    Decision::Keep { improved }
}

/// How many of the planned runs of `branch` have a result.
pub(crate) fn progress(
    records: &[RunRecord],
    tasks: &BTreeMap<String, String>,
    branch: Branch,
    repeats: u32,
) -> usize {
    usable(records, tasks)
        .filter(|record| record.branch == branch && record.repeat < repeats)
        .map(|record| (record.task.as_str(), record.repeat))
        .collect::<BTreeSet<_>>()
        .len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn estimate(value: f64, lower: f64, upper: f64) -> Option<Estimate> {
        Some(Estimate {
            value,
            lower,
            upper,
            tasks: 40,
        })
    }

    fn comparison() -> Comparison {
        Comparison {
            branch: Branch::A1,
            tasks: 40,
            paired_runs: 120,
            planned_runs: 120,
            baseline_success: 50.0,
            branch_success: 50.0,
            success: estimate(0.0, -5.0, 5.0),
            uncached_input: estimate(-12.0, -20.0, -3.0),
            pairs_without_usage: 0,
            steps_to_pass: None,
            pairs_with_recovery: 0,
        }
    }

    #[test]
    fn the_rule_at_its_edges() {
        let keep = |comparison: &Comparison| matches!(decide(comparison), Decision::Keep { .. });
        assert!(keep(&comparison()));

        // 6 of 50 against 7 of 50 is 2 points, which floating point puts slightly below -2.
        let on_the_limit = 100.0 * (6.0 / 50.0) - 100.0 * (7.0 / 50.0);
        assert!(on_the_limit < -2.0);
        for (points, kept) in [
            (-2.0, true),
            (on_the_limit, true),
            (-2.01, false),
            (-2.5, false),
            (10.0, true),
        ] {
            let mut case = comparison();
            // Only the difference itself counts; the interval may reach far below the limit.
            case.success = estimate(points, points - 9.0, points + 9.0);
            assert_eq!(keep(&case), kept, "{points}");
        }

        for (tokens, steps, kept) in [
            (estimate(-5.0, -9.0, -0.001), None, true),
            (estimate(-5.0, -9.0, 0.0), None, false),
            (estimate(-5.0, -9.0, 1.0), None, false),
            (estimate(5.0, 1.0, 9.0), None, false),
            (estimate(-5.0, -9.0, f64::INFINITY), None, false),
            (estimate(5.0, 1.0, 9.0), estimate(-1.0, -2.0, -0.5), true),
            (None, estimate(-1.0, -2.0, 0.0), false),
            (None, None, false),
        ] {
            let mut case = comparison();
            case.uncached_input = tokens;
            case.steps_to_pass = steps;
            assert_eq!(keep(&case), kept, "{tokens:?} {steps:?}");
        }

        let mut both = comparison();
        both.steps_to_pass = estimate(-1.0, -2.0, -1.0);
        assert_eq!(
            decide(&both),
            Decision::Keep {
                improved: vec![UNCACHED_INPUT, STEPS_TO_PASS]
            }
        );
        // Which pairs lack usage can depend on the branch, so the rest is a biased sample.
        let mut unreported = comparison();
        unreported.pairs_without_usage = 1;
        let Decision::Trying { reason } = decide(&unreported) else {
            panic!("kept on part of the pairs");
        };
        assert!(reason.contains("1 of 120 pairs lack usage"), "{reason}");
        unreported.steps_to_pass = estimate(-1.0, -2.0, -1.0);
        assert_eq!(
            decide(&unreported),
            Decision::Keep {
                improved: vec![STEPS_TO_PASS]
            }
        );
        let mut incomplete = comparison();
        incomplete.paired_runs = 119;
        assert_eq!(decide(&incomplete), Decision::Incomplete);
        incomplete.paired_runs = 0;
        assert_eq!(decide(&incomplete), Decision::NotRun);
        let mut few = comparison();
        few.success = None;
        assert!(matches!(decide(&few), Decision::Trying { .. }));
    }

    fn mean(sample: &[f64]) -> Option<f64> {
        (!sample.is_empty()).then(|| sample.iter().sum::<f64>() / sample.len() as f64)
    }

    #[test]
    fn the_bootstrap_repeats_and_matches_known_intervals() {
        let items = (0..40)
            .map(|index| if index % 2 == 0 { 1.0 } else { 0.0 })
            .collect::<Vec<_>>();
        let first = paired_bootstrap(&items, BOOTSTRAP_SEED, mean).expect("interval");
        assert_eq!(
            Some(first),
            paired_bootstrap(&items, BOOTSTRAP_SEED, mean),
            "the seed fixes the interval"
        );
        // Binomial(40, 0.5) has its 2.5% and 97.5% points at 14 and 26.
        assert_eq!((first.value, first.lower, first.upper), (0.5, 0.35, 0.65));
        let other = paired_bootstrap(&items, 7, mean).expect("interval");
        assert!((other.lower - first.lower).abs() <= 0.025 + ROUNDING);

        let constant = paired_bootstrap(&[-3.0; 12], 1, mean).expect("interval");
        assert_eq!((constant.lower, constant.upper), (-3.0, -3.0));
        assert!(constant.improves());
    }

    #[test]
    fn too_few_tasks_give_no_interval() {
        assert_eq!(paired_bootstrap(&[], 1, mean), None);
        assert_eq!(paired_bootstrap(&[-1.0], 1, mean), None);
        assert_eq!(paired_bootstrap(&[-1.0; 9], 1, mean), None);
        assert!(paired_bootstrap(&[-1.0; 10], 1, mean).is_some());
    }

    #[test]
    fn resamples_without_a_value_cannot_support_a_decision() {
        // Only one task of ten passes, so about a third of the resamples have no pass at all.
        let pairs = (0..10)
            .map(|index| {
                let passed = f64::from(u8::from(index == 0));
                TaskPair {
                    baseline: Totals {
                        runs: 1.0,
                        passed,
                        uncached: 1000.0,
                    },
                    branch: Totals {
                        runs: 1.0,
                        passed,
                        uncached: 100.0,
                    },
                }
            })
            .collect::<Vec<_>>();
        let estimate = paired_bootstrap(&pairs, 1, uncached_change).expect("interval");
        assert!((estimate.value + 90.0).abs() < 1e-6);
        assert_eq!(estimate.upper, f64::INFINITY);
        assert!(!estimate.improves());
    }

    #[test]
    fn the_median_of_an_even_count_lies_between() {
        assert_eq!(median(&[3.0, 1.0]), Some(2.0));
        assert_eq!(median(&[3.0, 1.0, 9.0]), Some(3.0));
        assert_eq!(median(&[]), None);
    }
}
