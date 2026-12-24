use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    time::{Duration, Instant},
};

use agent_changes::{AgentHunk, HunkId, HunkStatus, Resolution, agent_changes};
use agent_evidence::{LockState, TurnOutcome, TurnVerdict, Unrunnable};
use gpui::{App, Context, PromptButton, SharedString, Window};
use ui_text::text;
use util::ResultExt as _;

use super::{ReviewPanel, hunk_title_in, is_actionable, preferred_hunk, review_hunk_title};
use crate::{
    checks_dialog::ChecksDialog,
    reading::{Assessment, Attention, evidence_text, unrunnable_text},
    review_scene::{
        CheckHandlers, CheckScene, CheckTone, DiffHunkScene, HunkEvidenceLine, HunkHandlers,
        HunkPhase, HunkReading, ReviewSection, SectionHandlers, diff_lines,
    },
    rules_dialog::RulesDialog,
    verifier::{TurnCheck, assess, broke_text, verifier},
};

/// Hunks a section shows before the person asks for more.
const SECTION_PAGE: usize = 50;

/// Which hunks the evidence order shows, beyond what it shows on its own.
#[derive(Default)]
pub(super) struct ReadingOrder {
    pub(super) by_file: bool,
    unfolded: bool,
    extra: HashMap<Attention, usize>,
    pub(super) scroll: gpui::ScrollHandle,
    /// The selection moved without a click, so the card may be out of sight.
    pub(super) reveal: bool,
}

/// What one frame draws its cards with.
#[derive(Clone, Copy)]
pub(super) struct Frame {
    pub(super) now: Instant,
    pub(super) reduce_motion: bool,
    pub(super) selected: Option<HunkId>,
}

fn names(all: &[String]) -> SharedString {
    const SHOWN: usize = 3;
    let first = all
        .iter()
        .take(SHOWN)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    match all.len().saturating_sub(SHOWN) {
        0 => first.into(),
        more => text!("{names} and {more} more", names = first, more = more),
    }
}

pub(super) fn took(duration: Duration) -> SharedString {
    let seconds = duration.as_secs();
    if seconds < 60 {
        text!("{seconds} s", seconds = seconds.max(1))
    } else {
        text!(
            "{minutes} min {seconds} s",
            minutes = seconds / 60,
            seconds = seconds % 60
        )
    }
}

/// A verdict in the words of the tab: how it went, and what else a person should know.
pub(super) fn verdict_text(
    turn: u32,
    verdict: &TurnVerdict,
) -> (CheckTone, SharedString, Vec<SharedString>) {
    let duration = took(verdict.duration);
    let mut details = Vec::new();
    let (tone, headline) = match &verdict.outcome {
        TurnOutcome::Passed => {
            details.push(match verdict.report.passed_tests {
                Some(count) => text!(
                    "{count} tests passed in a copy of the project, in {duration}.",
                    count = count,
                    duration = duration
                ),
                None => text!(
                    "It ran in a copy of the project, in {duration}.",
                    duration = duration
                ),
            });
            (
                CheckTone::Good,
                text!(
                    "Turn {turn}: {command} passes",
                    turn = turn,
                    command = verdict.command
                ),
            )
        }
        TurnOutcome::Broke { tests } => {
            details.push(if tests.is_empty() {
                text!(
                    "{command} can't build it now, and could before the turn.",
                    command = verdict.command
                )
            } else {
                text!(
                    "Failing now, but not before the turn: {tests}.",
                    tests = names(tests)
                )
            });
            (CheckTone::Bad, broke_text(turn, tests.len()))
        }
        TurnOutcome::AlreadyBroken => {
            details.push(if verdict.already_failing.is_empty() {
                text!("The project didn't build before the turn either.")
            } else {
                text!(
                    "Failing before the turn too: {tests}.",
                    tests = names(&verdict.already_failing)
                )
            });
            (
                CheckTone::Caution,
                text!(
                    "Turn {turn} broke nothing new, but the check fails",
                    turn = turn
                ),
            )
        }
        TurnOutcome::CouldNotRun(reason) => {
            details.push(unrunnable_text(reason));
            if *reason != Unrunnable::NoTests
                && let Some(line) = verdict
                    .report
                    .output_tail
                    .lines()
                    .rev()
                    .find(|line| !line.trim().is_empty())
            {
                details.push(line.trim().to_owned().into());
            }
            (
                CheckTone::Caution,
                text!("Moon couldn't check turn {turn}", turn = turn),
            )
        }
    };
    if matches!(verdict.outcome, TurnOutcome::Broke { .. }) && !verdict.already_failing.is_empty() {
        details.push(text!(
            "Failing before the turn too: {tests}.",
            tests = names(&verdict.already_failing)
        ));
    }
    if !verdict.flaky.is_empty() {
        details.push(text!(
            "Failed once, then passed on the same code: {tests}.",
            tests = names(&verdict.flaky)
        ));
    }
    if verdict.left_out > 0 {
        details.push(text!(
            "Another agent is still working, so its changes in {count} files were left out.",
            count = verdict.left_out
        ));
    }
    if !verdict.changed_check.is_empty() {
        let files: Vec<String> = verdict
            .changed_check
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        details.push(text!(
            "The turn changed {files}, which decides what the check covers.",
            files = names(&files)
        ));
    }
    let mut kept = 0;
    for (path, state) in &verdict.locks {
        match state {
            LockState::AsLocked => kept += 1,
            LockState::Changed => details.push(text!(
                "{file} is no longer the version you locked. Moon checked with yours.",
                file = path.display()
            )),
            LockState::Deleted => details.push(text!(
                "{file}, which you locked, is gone. Moon checked with your version.",
                file = path.display()
            )),
        }
    }
    match kept {
        0 => {}
        1 => details.push(text!("1 locked test is as you left it.")),
        count => details.push(text!(
            "{count} locked tests are as you left them.",
            count = count
        )),
    }
    // A pass is only as good as the tests that ran.
    let doubtful = !verdict.changed_check.is_empty()
        || kept < verdict.locks.len()
        || !verdict.flaky.is_empty();
    let tone = if tone == CheckTone::Good && doubtful {
        CheckTone::Caution
    } else {
        tone
    };
    (tone, headline, details)
}

impl ReviewPanel {
    /// The project of the changes on show.
    pub(super) fn review_root(&self, cx: &App) -> Option<PathBuf> {
        let hunks = self.hunks(cx);
        let hunk = self
            .selected_hunk
            .and_then(|id| hunks.iter().find(|hunk| hunk.id == id))
            .or_else(|| hunks.first());
        let place = hunk.and_then(|hunk| Some(verifier(cx)?.read(cx).place(&hunk.path, cx)?.0));
        place.or_else(|| self.project_roots(cx).into_iter().next())
    }

    pub(super) fn sort_for_reading(&self, hunks: &mut [AgentHunk], cx: &App) {
        if !self.order.by_file {
            hunks.sort_by_cached_key(|hunk| assess(hunk, cx).attention);
        }
    }

    /// One card of the list, or `None` when the change has left the review.
    pub(super) fn hunk_card(
        &mut self,
        hunk: &AgentHunk,
        number: usize,
        frame: Frame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<(DiffHunkScene, HunkHandlers)> {
        let is_card = self.is_rejected_card(hunk.id);
        let phase = self.hunk_phase(hunk, frame.now, frame.reduce_motion);
        let phase = if is_card { HunkPhase::Rejected } else { phase? };
        let rejection = (phase == HunkPhase::Rejected)
            .then(|| self.rejection_scene(hunk.id))
            .flatten();
        let reason_input = rejection
            .as_ref()
            .and_then(|_| self.reason_input(hunk.id, window, cx));
        let heading = self
            .symbols
            .get(&hunk.id)
            .and_then(Option::as_ref)
            .map(|symbol| symbol.heading.clone());
        let lines = if matches!(phase, HunkPhase::Accepted | HunkPhase::Rejected) {
            Vec::new()
        } else {
            agent_changes(cx)
                .and_then(|tracker| tracker.read(cx).hunk_text(hunk.id, cx))
                .map(|text| {
                    diff_lines(&text.before, &text.after, hunk.baseline_range.start.row + 1)
                })
                .unwrap_or_default()
        };
        let id = hunk.id;
        let registry = agent_spi::agent_registry(cx);
        let file_name = hunk.path.path.file_name().unwrap_or_default();
        let scene = DiffHunkScene {
            id: format!("review-hunk-{}", id.0).into(),
            agent: registry.display_name(&hunk.session.provider),
            agent_icon: Some(registry.icon(&hunk.session.provider)),
            show_avatar: false,
            title: hunk_title_in(
                review_hunk_title(file_name, number, &hunk.status),
                heading,
                &hunk.status,
            ),
            stats: None,
            lines,
            phase,
            selected: frame.selected == Some(id),
            reduce_motion: frame.reduce_motion,
            rejection,
            reading: self.reading_scene(hunk, cx),
        };
        let handlers = HunkHandlers {
            accept: Some(Self::handler(cx, move |this, _, cx| {
                this.decide(id, true, cx)
            })),
            reject: Some(Self::handler(cx, move |this, window, cx| {
                this.reject_with_related(id, window, cx)
            })),
            keep_mine: Some(Self::handler(cx, move |this, _, cx| {
                this.resolve(id, Resolution::KeepMine, cx)
            })),
            take_agent: Some(Self::handler(cx, move |this, _, cx| {
                this.resolve(id, Resolution::TakeAgent, cx)
            })),
            select: is_actionable(&hunk.status).then(|| {
                let path = hunk.path.clone();
                Self::handler(cx, move |this, _, cx| {
                    this.selected_hunk = Some(id);
                    this.selected_path = Some(path.clone());
                    cx.notify();
                })
            }),
            open_review: None,
            undo: is_card
                .then(|| Self::handler(cx, move |this, _, cx| this.undo_rejection(id, cx))),
            reason_input: reason_input.map(Into::into),
        };
        Some((scene, handlers))
    }

    fn reading_scene(&self, hunk: &AgentHunk, cx: &App) -> Option<HunkReading> {
        let reasons = assess(hunk, cx).reasons;
        let evidence = verifier(cx).and_then(|verifier| {
            let verifier = verifier.read(cx);
            let tried = verifier.tried(hunk, cx)?;
            let text = evidence_text(&tried.evidence, tried.author)?;
            Some(HunkEvidenceLine {
                proven: text.proven,
                line: text.line,
                detail: text.detail,
            })
        });
        (!reasons.is_empty() || evidence.is_some()).then_some(HunkReading { reasons, evidence })
    }

    /// Every file's hunks by how closely to read them. `numbers` counts hunks within their file.
    pub(super) fn sections(
        &mut self,
        hunks: &[AgentHunk],
        numbers: &HashMap<HunkId, usize>,
        frame: Frame,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> (Vec<ReviewSection>, Vec<SectionHandlers>, Vec<HunkHandlers>) {
        let mut grouped: HashMap<Attention, Vec<(AgentHunk, Assessment)>> = HashMap::new();
        for hunk in hunks {
            // Settled changes would only stand between the ones that still wait.
            let waits = is_actionable(&hunk.status)
                || hunk.status == HunkStatus::Applying
                || self.transitions.contains_key(&hunk.id)
                || self.is_rejected_card(hunk.id);
            if waits {
                let assessment = assess(hunk, cx);
                grouped
                    .entry(assessment.attention)
                    .or_default()
                    .push((hunk.clone(), assessment));
            }
        }
        let mut sections = Vec::new();
        let mut section_handlers = Vec::new();
        let mut hunk_handlers = Vec::new();
        let mut row = 0;
        for attention in Attention::ALL {
            let Some(members) = grouped.remove(&attention) else {
                continue;
            };
            let selected = members
                .iter()
                .position(|(hunk, _)| Some(hunk.id) == frame.selected);
            let folded =
                attention == Attention::Folded && !self.order.unfolded && selected.is_none();
            let page = SECTION_PAGE + self.order.extra.get(&attention).copied().unwrap_or(0);
            // Never hide the change that a key would decide on.
            let page = page.max(selected.map_or(0, |index| index + 1));
            let shown = if folded { 0 } else { page.min(members.len()) };
            let visible: Vec<AgentHunk> = members
                .iter()
                .take(shown)
                .map(|(hunk, _)| hunk.clone())
                .collect();
            self.find_symbols(&visible, cx);
            row += 1;
            let mut scenes = Vec::new();
            for hunk in &visible {
                let number = numbers.get(&hunk.id).copied().unwrap_or(1);
                let Some((scene, handlers)) = self.hunk_card(hunk, number, frame, window, cx)
                else {
                    continue;
                };
                if frame.selected == Some(hunk.id) && self.order.reveal {
                    self.order.scroll.scroll_to_item(row);
                }
                row += 1;
                scenes.push(scene);
                hunk_handlers.push(handlers);
            }
            let hidden = if folded { 0 } else { members.len() - shown };
            row += usize::from(hidden > 0);
            let pending: Vec<AgentHunk> = members
                .iter()
                .map(|(hunk, _)| hunk)
                .filter(|hunk| hunk.status == HunkStatus::Pending)
                .cloned()
                .collect();
            let waiting = members
                .iter()
                .filter(|(hunk, _)| is_actionable(&hunk.status))
                .count();
            sections.push(ReviewSection {
                heading: attention.heading(),
                count: waiting,
                note: (attention == Attention::Folded).then(|| {
                    let trivial = members
                        .iter()
                        .filter(|(_, assessment)| !assessment.reasons.is_empty())
                        .count();
                    folded_note(members.len() - trivial, trivial)
                }),
                folded,
                hunks: scenes,
                hidden,
            });
            section_handlers.push(SectionHandlers {
                // One press must not wave through what deserves a close look.
                accept: (attention != Attention::Close
                    && pending.len() == waiting
                    && waiting > 1
                    && !self.batch_running)
                    .then(|| {
                        Self::handler(cx, move |this, _, cx| {
                            this.accept_all(&pending, cx);
                            this.select_first_pending(cx);
                        })
                    }),
                toggle: (attention == Attention::Folded && selected.is_none()).then(|| {
                    Self::handler(cx, move |this, _, cx| {
                        this.order.unfolded = folded;
                        cx.notify();
                    })
                }),
                show_more: (hidden > 0).then(|| {
                    Self::handler(cx, move |this, _, cx| {
                        *this.order.extra.entry(attention).or_default() += SECTION_PAGE;
                        cx.notify();
                    })
                }),
            });
        }
        self.order.reveal = false;
        (sections, section_handlers, hunk_handlers)
    }

    pub(super) fn check_scene(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<(CheckScene, CheckHandlers)> {
        let verifier = verifier(cx)?;
        let root = self.review_root(cx)?;
        verifier.update(cx, |verifier, cx| verifier.ensure_loaded(&root, cx));
        let hunks = self.hunks(cx);
        let any_waiting = hunks.iter().any(|hunk| is_actionable(&hunk.status));
        let turn = self
            .turns
            .turn_in_focus()
            .map(|turn| (turn.turn_id, turn.turn_no));
        let is_last_turn = self
            .turns
            .turns
            .iter()
            .rev()
            .find(|turn| turn.files > 0)
            .is_some_and(|last| turn.is_some_and(|(id, _)| id == last.turn_id));

        let mut tone = CheckTone::Quiet;
        let mut details = Vec::new();
        let mut can_run = false;
        let mut can_try = false;
        let mut can_stop = false;
        let mut run_label = text!("Check now");
        let mut feedback = None;
        let state = verifier.read(cx);
        let checks = state.checks(&root)?;
        let has_check = checks.settings.is_some();
        let headline = if let Some(settings) = &checks.settings {
            let state = turn.and_then(|(id, number)| Some((number, checks.turns.get(&id)?)));
            let busy = matches!(state, Some((_, TurnCheck::Waiting | TurnCheck::Running)));
            can_run = !busy && checks.trying.is_none() && is_last_turn;
            can_try = !busy && checks.trying.is_none() && any_waiting;
            if let Some(trying) = &checks.trying {
                can_stop = true;
                details.push(text!(
                    "Moon leaves one change at a time out of a copy of the project and runs {command}. Your files don't change.",
                    command = settings.command
                ));
                text!(
                    "Tried {done} of {total} changes…",
                    done = trying.done,
                    total = trying.total
                )
            } else {
                match state {
                    Some((number, TurnCheck::Waiting | TurnCheck::Running)) => text!(
                        "Checking turn {turn} with {command}…",
                        turn = number,
                        command = settings.command
                    ),
                    Some((number, TurnCheck::Done(verdict))) => {
                        run_label = text!("Check again");
                        feedback = verdict.feedback();
                        let headline;
                        (tone, headline, details) = verdict_text(number, verdict);
                        headline
                    }
                    Some((number, TurnCheck::Failed(error))) => {
                        run_label = text!("Check again");
                        tone = CheckTone::Caution;
                        details.push(error.clone());
                        text!("Moon couldn't check turn {turn}", turn = number)
                    }
                    None => {
                        details.push(text!(
                            "Moon runs {command} in a copy of the project.",
                            command = settings.command
                        ));
                        match turn {
                            Some((_, number)) => {
                                text!("Turn {turn} is not checked yet", turn = number)
                            }
                            None => text!("Nothing is checked yet"),
                        }
                    }
                }
            }
        } else {
            details.push(text!(
                "Choose a command, and Moon runs it after each turn in a copy of the project, so you see what the turn broke."
            ));
            text!("Moon doesn't check this project yet")
        };
        details.extend(checks.error.clone());

        let session = self.turns.session.clone();
        let handlers = CheckHandlers {
            run: session.clone().filter(|_| can_run).map(|session| {
                Self::handler(cx, move |_, _, cx| {
                    if let Some(verifier) = crate::verifier::verifier(cx) {
                        verifier.update(cx, |verifier, cx| {
                            verifier.verify_last_turn(session.clone(), false, cx)
                        });
                    }
                })
            }),
            send_failure: session.zip(feedback).map(|(session, message)| {
                Self::handler(cx, move |this, _, cx| {
                    if let Err(error) = super::send_to_agent(&session, message.clone(), cx) {
                        this.batch_error = Some(format!("{error:#}"));
                    }
                    cx.notify();
                })
            }),
            try_changes: can_try.then(|| {
                Self::handler(cx, {
                    let root = root.clone();
                    move |this, _, cx| this.try_changes(root.clone(), cx)
                })
            }),
            stop_trying: can_stop.then(|| {
                Self::handler(cx, {
                    let root = root.clone();
                    move |_, _, cx| {
                        if let Some(verifier) = crate::verifier::verifier(cx) {
                            verifier.update(cx, |verifier, cx| verifier.stop_trying(&root, cx));
                        }
                    }
                })
            }),
            settings: Some(Self::handler(cx, {
                let root = root.clone();
                move |this, window, cx| this.open_checks_dialog(root.clone(), window, cx)
            })),
            rules: Some(Self::handler(cx, move |this, window, cx| {
                this.open_rules_dialog(root.clone(), window, cx)
            })),
            change_order: Some(Self::handler(cx, |this, _, cx| {
                this.order.by_file = !this.order.by_file;
                this.order.reveal = true;
                cx.notify();
            })),
        };
        let scene = CheckScene {
            tone,
            headline,
            details,
            run_label,
            settings_label: if has_check {
                text!("Check settings…")
            } else {
                text!("Choose a check…")
            },
            order_label: if self.order.by_file {
                text!("Read by evidence")
            } else {
                text!("Read file by file")
            },
        };
        Some((scene, handlers))
    }

    pub(super) fn try_changes(&mut self, root: PathBuf, cx: &mut Context<Self>) {
        let Some(verifier) = verifier(cx) else {
            return;
        };
        let mut hunks = self.hunks(cx);
        hunks.retain(|hunk| {
            hunk.status == HunkStatus::Pending
                && verifier
                    .read(cx)
                    .place(&hunk.path, cx)
                    .is_some_and(|(place, _)| place == root)
        });
        hunks.sort_by_cached_key(|hunk| assess(hunk, cx).attention);
        verifier.update(cx, |verifier, cx| verifier.try_changes(root, hunks, cx));
    }

    /// Changes that the project did not build without, when `id` was left out alone.
    pub(super) fn related(&self, id: HunkId, cx: &App) -> Vec<AgentHunk> {
        let hunks = self.hunks(cx);
        let Some(hunk) = hunks.iter().find(|hunk| hunk.id == id) else {
            return Vec::new();
        };
        let with: HashSet<HunkId> = verifier(cx)
            .and_then(|verifier| {
                let verifier = verifier.read(cx);
                Some(
                    verifier
                        .tried(hunk, cx)?
                        .evidence
                        .with()
                        .iter()
                        .copied()
                        .collect(),
                )
            })
            .unwrap_or_default();
        hunks
            .into_iter()
            .filter(|hunk| hunk.status == HunkStatus::Pending && with.contains(&hunk.id))
            .collect()
    }

    /// Rejecting one of several changes that need each other would leave code that does not
    /// build, so the person chooses first.
    pub(super) fn reject_with_related(
        &mut self,
        id: HunkId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut cluster = self.related(id, cx);
        if cluster.is_empty() {
            self.decide(id, false, cx);
            return;
        }
        cluster.extend(self.hunks(cx).into_iter().filter(|hunk| hunk.id == id));
        let mut files: Vec<String> = cluster
            .iter()
            .map(|hunk| hunk.path.path.as_unix_str().to_owned())
            .collect();
        files.sort();
        files.dedup();
        let answer = window.prompt(
            gpui::PromptLevel::Warning,
            &text!("The project doesn't build if only this change goes"),
            Some(&match cluster.len() - 1 {
                1 => text!(
                    "It goes together with another change. Both are in {files}.",
                    files = names(&files)
                ),
                count => text!(
                    "It goes together with {count} other changes. All of them are in {files}.",
                    count = count,
                    files = names(&files)
                ),
            }),
            &[
                PromptButton::new(match cluster.len() {
                    2 => text!("Reject both"),
                    count => text!("Reject all {count}", count = count),
                }),
                PromptButton::new(text!("Only this one, I'll fix the rest")),
                PromptButton::cancel(text!("Cancel")),
            ],
            cx,
        );
        let task = cx.spawn(async move |panel, cx| {
            let Ok(answer) = answer.await else {
                return;
            };
            panel
                .update(cx, |panel, cx| match answer {
                    0 => panel.reject_all(&cluster, cx),
                    1 => panel.decide(id, false, cx),
                    _ => {}
                })
                .log_err();
        });
        crate::remember_task(task);
    }

    fn open_checks_dialog(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let mut tests: Vec<PathBuf> = self
            .session_hunks(cx)
            .iter()
            .filter_map(|hunk| Some(verifier(cx)?.read(cx).place(&hunk.path, cx)?.1))
            .filter(|path| agent_evidence::is_test_file(path))
            .collect();
        tests.sort();
        tests.dedup();
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace.toggle_modal(window, cx, |window, cx| {
                        ChecksDialog::new(root, tests, window, cx)
                    });
                })
                .log_err();
        });
    }

    fn open_rules_dialog(&mut self, root: PathBuf, window: &mut Window, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        window.defer(cx, move |window, cx| {
            workspace
                .update(cx, |workspace, cx| {
                    workspace
                        .toggle_modal(window, cx, |window, cx| RulesDialog::new(root, window, cx));
                })
                .log_err();
        });
    }

    /// The first change that waits, in the order on show.
    pub(super) fn first_waiting<'a>(&self, hunks: &'a [AgentHunk]) -> Option<&'a AgentHunk> {
        if self.order.by_file {
            return preferred_hunk(hunks);
        }
        hunks
            .iter()
            .find(|hunk| is_actionable(&hunk.status))
            .or_else(|| hunks.first())
    }
}

fn folded_note(guarded: usize, trivial: usize) -> SharedString {
    match (guarded, trivial) {
        (guarded, 0) => text!(
            "{count} guarded by tests that were there before",
            count = guarded
        ),
        (0, trivial) => text!("{count} only comments or formatting", count = trivial),
        (guarded, trivial) => text!(
            "{guarded} guarded by tests that were there before, {trivial} only comments or formatting",
            guarded = guarded,
            trivial = trivial
        ),
    }
}
