use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use agent_changes::{
    AgentHunk, ChangeEvent, DecidedChange, HunkFilter, HunkId, HunkStatus, ReviewRule, RuleDraft,
    RuleId, SessionKey, TurnId, TurnSummary, agent_changes, ledger::Ledger,
};
use agent_evidence::{
    ChangePlace, CheckSettings, CheckStatus, EvidenceStore, HunkEvidence, LockedTest, Overlay,
    ProjectCopy, RunCheck, Runner, TestAuthor, TurnOutcome, TurnToVerify, TurnVerdict,
    is_test_file, present, try_without, verify_turn,
};
use agent_sandbox::protected_paths::set_locked_tests;
use anyhow::{Context as _, Result};
use futures::{StreamExt as _, channel::mpsc, lock::Mutex};
use gpui::{App, AppContext as _, AsyncApp, Context, Entity, SharedString, Task, WeakEntity};
use project::{Project, ProjectPath};
use ui_text::text;
use util::ResultExt as _;

use crate::{
    reading::{Assessment, Known, Signals, unrunnable_text},
    review_state,
};

/// How long "Try these changes" may take altogether.
const TRY_BUDGET: Duration = Duration::from_secs(10 * 60);

pub(crate) enum TurnCheck {
    Waiting,
    Running,
    Done(Rc<TurnVerdict>),
    Failed(SharedString),
}

pub(crate) struct Trying {
    pub(crate) done: usize,
    pub(crate) total: usize,
    _task: Task<()>,
}

#[derive(Clone)]
pub(crate) struct Tried {
    pub(crate) evidence: HunkEvidence,
    pub(crate) author: Option<TestAuthor>,
}

pub(crate) struct ActiveRule {
    pub(crate) rule: ReviewRule,
    compiled: agent_changes::CompiledRule,
}

/// What the person approved for a project and what checking it showed. Verdicts and evidence are
/// about code that moves on, so they are not kept across restarts.
#[derive(Default)]
pub(crate) struct ProjectChecks {
    pub(crate) settings: Option<CheckSettings>,
    pub(crate) locked: Vec<LockedTest>,
    pub(crate) rules: Vec<ActiveRule>,
    pub(crate) turns: HashMap<TurnId, TurnCheck>,
    pub(crate) tried: HashMap<HunkId, Tried>,
    /// Tests among the changes when they were tried. Rejecting one takes its evidence away.
    tests_tried: HashSet<HunkId>,
    pub(crate) trying: Option<Trying>,
    pub(crate) error: Option<SharedString>,
    /// One run at a time uses the project's copy.
    copy: Arc<Mutex<()>>,
}

#[derive(Default)]
struct ChangeText {
    signals: Signals,
    before: String,
    after: String,
}

struct CachedText {
    path: ProjectPath,
    fresh: bool,
    text: Arc<ChangeText>,
}

/// Runs the checks a person approved in copies of their projects, and remembers what they showed.
pub(crate) struct Verifier {
    store: Arc<EvidenceStore>,
    ledger: Option<Arc<Ledger>>,
    copies: PathBuf,
    run: RunCheck,
    projects: Vec<WeakEntity<Project>>,
    checks: HashMap<PathBuf, ProjectChecks>,
    /// Sessions whose turn just ended and whose turns are about to be saved.
    ended: HashSet<SessionKey>,
}

pub(crate) fn verifier(cx: &App) -> Option<Entity<Verifier>> {
    agent_changes(cx)?;
    review_state()?.borrow().verifier.as_ref()?.upgrade()
}

/// Paths of `files` that are in the project, relative to it.
fn within(root: &Path, files: Vec<agent_changes::FileWithout>) -> Overlay {
    files
        .into_iter()
        .filter_map(|file| {
            let path = file.abs_path.strip_prefix(root).ok()?.to_path_buf();
            Some((path, file.text))
        })
        .collect()
}

fn ids(hunks: &[AgentHunk]) -> Vec<HunkId> {
    hunks.iter().map(|hunk| hunk.id).collect()
}

impl Verifier {
    pub(crate) fn new(
        store: Arc<EvidenceStore>,
        ledger: Option<Arc<Ledger>>,
        copies: PathBuf,
        run: RunCheck,
        cx: &mut Context<Self>,
    ) -> Self {
        // An agent can ask to edit a file before anyone opens Review.
        let locks = store.clone();
        let protect = async move {
            let mut by_project: HashMap<PathBuf, Vec<PathBuf>> = HashMap::new();
            for (root, test) in locks.all_locked_tests()? {
                by_project.entry(root).or_default().push(test);
            }
            for (root, tests) in by_project {
                protect_locked_tests(&root, tests.iter().map(PathBuf::as_path));
            }
            anyhow::Ok(())
        };
        cx.background_spawn(async move {
            if let Err(error) = protect.await {
                log::error!("could not read which tests are locked: {error:#}");
            }
        })
        .detach();
        Self {
            store,
            ledger,
            copies,
            run,
            projects: Vec::new(),
            checks: HashMap::new(),
            ended: HashSet::new(),
        }
    }

    pub(crate) fn add_project(&mut self, project: WeakEntity<Project>) {
        self.projects.retain(|project| project.upgrade().is_some());
        self.projects.push(project);
    }

    #[cfg(test)]
    pub(crate) fn set_ledger(&mut self, ledger: Arc<Ledger>) {
        self.ledger = Some(ledger);
    }

    pub(crate) fn checks(&self, root: &Path) -> Option<&ProjectChecks> {
        self.checks.get(root)
    }

    /// The root of the project a file is in, and the file relative to it.
    pub(crate) fn place(&self, path: &ProjectPath, cx: &App) -> Option<(PathBuf, PathBuf)> {
        self.projects
            .iter()
            .filter_map(WeakEntity::upgrade)
            .find_map(|project| {
                let project = project.read(cx);
                let worktree = project.worktree_for_id(path.worktree_id, cx)?;
                let root = worktree.read(cx).abs_path().to_path_buf();
                let file = project.absolute_path(path, cx)?;
                Some((root.clone(), file.strip_prefix(&root).ok()?.to_path_buf()))
            })
    }

    fn roots(&self, cx: &App) -> Vec<PathBuf> {
        self.projects
            .iter()
            .filter_map(WeakEntity::upgrade)
            .flat_map(|project| {
                project
                    .read(cx)
                    .visible_worktrees(cx)
                    .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
                    .collect::<Vec<_>>()
            })
            .collect()
    }

    fn fail(&mut self, root: &Path, error: &anyhow::Error, cx: &mut Context<Self>) {
        log::error!("checking {}: {error:#}", root.display());
        self.checks.entry(root.to_path_buf()).or_default().error =
            Some(format!("{error:#}").into());
        cx.notify();
    }

    /// Reads what the person approved for a project, once.
    pub(crate) fn ensure_loaded(&mut self, root: &Path, cx: &mut Context<Self>) {
        if self.checks.contains_key(root) {
            return;
        }
        self.checks
            .insert(root.to_path_buf(), ProjectChecks::default());
        // A failure is logged and shown where the change is made.
        self.change(root, |_, _| Ok(()), cx).detach();
    }

    /// Changes what is stored for a project, then reads all of it back.
    fn change(
        &mut self,
        root: &Path,
        change: impl FnOnce(&EvidenceStore, Option<&Ledger>) -> Result<()> + Send + 'static,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let store = self.store.clone();
        let ledger = self.ledger.clone();
        let root = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            let stored = cx
                .background_spawn({
                    let root = root.clone();
                    async move {
                        change(&store, ledger.as_deref())?;
                        let locked = store.locked_tests(&root)?;
                        protect_locked_tests(&root, locked.iter().map(|test| test.path.as_path()));
                        let rules = match &ledger {
                            Some(ledger) => ledger.review_rules(&root)?,
                            None => Vec::new(),
                        };
                        let rules = rules
                            .into_iter()
                            .filter_map(|rule| {
                                let compiled = rule.draft.compile().log_err()?;
                                Some(ActiveRule { rule, compiled })
                            })
                            .collect::<Vec<_>>();
                        anyhow::Ok((store.check(&root)?, locked, rules))
                    }
                })
                .await;
            this.update(cx, |this, cx| match stored {
                Ok((settings, locked, rules)) => {
                    let checks = this.checks.entry(root).or_default();
                    if checks.settings.as_ref().map(|settings| &settings.command)
                        != settings.as_ref().map(|settings| &settings.command)
                        || checks.locked != locked
                    {
                        checks.turns.clear();
                        checks.tried.clear();
                    }
                    checks.settings = settings;
                    checks.locked = locked;
                    checks.rules = rules;
                    checks.error = None;
                    cx.notify();
                    Ok(())
                }
                Err(error) => {
                    this.fail(&root, &error, cx);
                    Err(error)
                }
            })?
        })
    }

    pub(crate) fn set_check(
        &mut self,
        root: &Path,
        settings: Option<CheckSettings>,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let project = root.to_path_buf();
        self.change(
            root,
            move |store, _| store.set_check(&project, settings.as_ref()),
            cx,
        )
    }

    /// Locks a test as it is in the project now.
    pub(crate) fn lock_test(
        &mut self,
        root: &Path,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let project = root.to_path_buf();
        self.change(
            root,
            move |store, _| {
                let text = std::fs::read_to_string(project.join(&path))
                    .with_context(|| format!("reading {}", path.display()))?;
                store.lock_test(&project, &LockedTest { path, text })
            },
            cx,
        )
    }

    pub(crate) fn unlock_test(
        &mut self,
        root: &Path,
        path: PathBuf,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let project = root.to_path_buf();
        self.change(root, move |store, _| store.unlock_test(&project, &path), cx)
    }

    pub(crate) fn add_rule(
        &mut self,
        root: &Path,
        draft: RuleDraft,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        let project = root.to_path_buf();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs() as i64);
        self.change(
            root,
            move |_, ledger| {
                ledger
                    .context("review history is turned off")?
                    .add_review_rule(&project, &draft, now)
                    .map(|_| ())
            },
            cx,
        )
    }

    pub(crate) fn remove_rule(
        &mut self,
        root: &Path,
        rule: RuleId,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.change(
            root,
            move |_, ledger| {
                ledger
                    .context("review history is turned off")?
                    .remove_review_rule(rule)
            },
            cx,
        )
    }

    pub(crate) fn decided_changes(
        &self,
        root: &Path,
        cx: &App,
    ) -> Task<Result<Vec<DecidedChange>>> {
        let ledger = self.ledger.clone();
        let root = root.to_path_buf();
        cx.background_spawn(async move {
            ledger
                .context("review history is turned off")?
                .decided_changes(&root)
        })
    }

    pub(crate) fn tracker_changed(&mut self, event: &ChangeEvent, cx: &mut Context<Self>) {
        match event {
            ChangeEvent::WriteObserved { path, .. } => {
                forget_signals(std::slice::from_ref(path));
                // What a change does can depend on any other line.
                if let Some((root, _)) = self.place(path, cx)
                    && let Some(checks) = self.checks.get_mut(&root)
                {
                    checks.tried.clear();
                    // The copy no longer matches the changes it is compared with.
                    if checks.trying.take().is_some() {
                        checks.error = Some(text!(
                            "An agent changed the project, so Moon stopped trying changes."
                        ));
                    }
                }
                cx.notify();
            }
            ChangeEvent::HunksChanged { paths } => {
                forget_signals(paths);
                self.drop_outdated_evidence(cx);
                cx.notify();
            }
            // The turn's outcome is saved only after this.
            ChangeEvent::SessionSummary { session, .. } => {
                self.ended.insert(session.clone());
                drop_unknown_signals(cx);
            }
            ChangeEvent::TurnsChanged { session } => {
                if self.ended.remove(session) {
                    self.verify_last_turn(session.clone(), true, cx);
                }
            }
            ChangeEvent::DecisionApplied { .. }
            | ChangeEvent::SaveFailed { .. }
            | ChangeEvent::KeptFileNeedsAttention { .. } => {}
        }
    }

    fn drop_outdated_evidence(&mut self, cx: &App) {
        if self.checks.values().all(|checks| checks.tried.is_empty()) {
            return;
        }
        let Some(tracker) = agent_changes(cx) else {
            return;
        };
        let present: HashSet<HunkId> = tracker
            .read(cx)
            .hunks(HunkFilter::Project, cx)
            .into_iter()
            .filter(|hunk| !matches!(hunk.status, HunkStatus::Rejected | HunkStatus::Stale))
            .map(|hunk| hunk.id)
            .collect();
        for checks in self.checks.values_mut() {
            let lost_a_test = checks.tests_tried.iter().any(|id| !present.contains(id));
            checks.tried.retain(|_, tried| {
                let guarded = matches!(tried.evidence, HunkEvidence::Guarded { .. });
                !(lost_a_test && guarded)
                    && tried.evidence.with().iter().all(|id| present.contains(id))
            });
        }
    }

    /// Checks the last turn of a session that changed files. `automatic` runs only where the
    /// person asked for a check after every turn.
    pub(crate) fn verify_last_turn(
        &mut self,
        session: SessionKey,
        automatic: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(tracker) = agent_changes(cx) else {
            return;
        };
        let turns = tracker.read(cx).turns(&session, cx);
        let store = self.store.clone();
        let task = cx.spawn(async move |this, cx| {
            let Some(turn) = last_finished(&turns.await?) else {
                return Ok(());
            };
            let started = tracker
                .read_with(cx, |tracker, cx| tracker.turn_start(turn.turn_id, cx))
                .await?;
            let roots = this.read_with(cx, |this, cx| this.roots(cx))?;
            let Some(root) = roots.into_iter().find(|root| {
                started
                    .files
                    .iter()
                    .any(|file| file.abs_path.starts_with(root))
            }) else {
                return Ok(());
            };
            let settings = cx
                .background_spawn({
                    let root = root.clone();
                    async move { store.check(&root) }
                })
                .await?;
            let Some(settings) =
                settings.filter(|settings| settings.after_every_turn || !automatic)
            else {
                return Ok(());
            };
            let checked = check_turn(&this, &session, &turn, &root, settings, automatic, cx).await;
            this.update(cx, |this, cx| {
                let checks = this.checks.entry(root).or_default();
                match checked {
                    Ok(Some(verdict)) => {
                        if automatic {
                            announce(&session, &turn, &verdict, cx);
                        }
                        checks
                            .turns
                            .insert(turn.turn_id, TurnCheck::Done(Rc::new(verdict)));
                    }
                    Ok(None) => {
                        checks.turns.remove(&turn.turn_id);
                    }
                    Err(error) => {
                        log::error!("checking a turn: {error:#}");
                        checks
                            .turns
                            .insert(turn.turn_id, TurnCheck::Failed(format!("{error:#}").into()));
                    }
                }
                cx.notify();
            })
        });
        let task = cx.spawn(async move |_, _| {
            task.await.log_err();
        });
        crate::remember_task(task);
    }

    /// Leaves each change out in turn, in the order given, and sees whether the check notices.
    pub(crate) fn try_changes(
        &mut self,
        root: PathBuf,
        hunks: Vec<AgentHunk>,
        cx: &mut Context<Self>,
    ) {
        let checks = self.checks.entry(root.clone()).or_default();
        if checks.trying.is_some() || hunks.is_empty() {
            return;
        }
        checks.error = None;
        checks.tried.clear();
        checks.tests_tried = hunks
            .iter()
            .filter(|hunk| is_test_file(hunk.path.path.as_std_path()))
            .map(|hunk| hunk.id)
            .collect();
        let total = hunks.len();
        let task = cx.spawn(async move |this, cx| {
            let result = try_all(&this, &root, hunks, cx).await;
            this.update(cx, |this, cx| {
                if let Some(checks) = this.checks.get_mut(&root) {
                    checks.trying = None;
                }
                match result {
                    Ok(None) => {}
                    Ok(Some(problem)) => {
                        if let Some(checks) = this.checks.get_mut(&root) {
                            checks.error = Some(problem);
                        }
                    }
                    Err(error) => this.fail(&root, &error, cx),
                }
                cx.notify();
            })
            .log_err();
        });
        checks.trying = Some(Trying {
            done: 0,
            total,
            _task: task,
        });
        cx.notify();
    }

    pub(crate) fn stop_trying(&mut self, root: &Path, cx: &mut Context<Self>) {
        if let Some(checks) = self.checks.get_mut(root) {
            checks.trying = None;
            cx.notify();
        }
    }

    pub(crate) fn tried(&self, hunk: &AgentHunk, cx: &App) -> Option<&Tried> {
        let (root, _) = self.place(&hunk.path, cx)?;
        self.checks.get(&root)?.tried.get(&hunk.id)
    }
}

#[cfg(not(test))]
pub(crate) fn clean_up_copies_daily(verifier: &Entity<Verifier>, cx: &App) {
    let copies = verifier.read(cx).copies.clone();
    let verifier = verifier.downgrade();
    cx.spawn(async move |cx| {
        let mut wait = Duration::from_secs(60);
        loop {
            cx.background_executor().timer(wait).await;
            wait = Duration::from_secs(24 * 60 * 60);
            if verifier.upgrade().is_none() {
                return;
            }
            let copies = copies.clone();
            let removal = cx.background_spawn(async move {
                agent_evidence::remove_unused_copies(&copies, std::time::SystemTime::now())
            });
            if let Err(error) = removal.await {
                log::error!("could not clean up copies of projects: {error:#}");
            }
        }
    })
    .detach();
}

fn protect_locked_tests<'a>(root: &Path, tests: impl IntoIterator<Item = &'a Path>) {
    // Permission checks compare real paths.
    let real = root.canonicalize();
    set_locked_tests(real.as_deref().unwrap_or(root), tests);
}

/// The last turn that changed files, unless the session is already working on the next one.
fn last_finished(turns: &[TurnSummary]) -> Option<TurnSummary> {
    if turns.last()?.outcome.is_none() {
        return None;
    }
    turns.iter().rev().find(|turn| turn.files > 0).cloned()
}

async fn open_runner(
    this: &WeakEntity<Verifier>,
    root: &Path,
    command: String,
    cx: &mut AsyncApp,
) -> Result<Runner> {
    let (copies, run) = this.read_with(cx, |this, _| (this.copies.clone(), this.run.clone()))?;
    let root = root.to_path_buf();
    let copy = cx
        .background_spawn(async move { ProjectCopy::open(&root, &copies) })
        .await?;
    Ok(Runner::new(copy, command, run))
}

/// `None` when the session moved on, so that what is on disk is no longer this turn's work.
async fn check_turn(
    this: &WeakEntity<Verifier>,
    session: &SessionKey,
    turn: &TurnSummary,
    root: &Path,
    settings: CheckSettings,
    automatic: bool,
    cx: &mut AsyncApp,
) -> Result<Option<TurnVerdict>> {
    let mark = |state: TurnCheck, cx: &mut AsyncApp| {
        this.update(cx, |this, cx| {
            let checks = this.checks.entry(root.to_path_buf()).or_default();
            checks.turns.insert(turn.turn_id, state);
            cx.notify();
            checks.copy.clone()
        })
    };
    let copy = mark(TurnCheck::Waiting, cx)?;
    let _copy = copy.lock().await;
    let tracker = cx
        .update(|cx| agent_changes(cx))
        .context("the review was turned off")?;
    if automatic {
        let turns = tracker
            .read_with(cx, |tracker, cx| tracker.turns(session, cx))
            .await?;
        if last_finished(&turns).map(|last| last.turn_id) != Some(turn.turn_id) {
            return Ok(None);
        }
    }
    mark(TurnCheck::Running, cx)?;
    let start = tracker
        .read_with(cx, |tracker, cx| tracker.turn_start(turn.turn_id, cx))
        .await?;
    let others = tracker.read_with(cx, |tracker, cx| {
        let others = tracker.unfinished_elsewhere(session, cx);
        tracker.without(&ids(&others))
    })?;
    let runner = open_runner(this, root, settings.command, cx).await?;
    let store = this.read_with(cx, |this, _| this.store.clone())?;
    let root = root.to_path_buf();
    cx.background_spawn(async move {
        let turn = TurnToVerify {
            start: within(&root, start.files),
            others: within(&root, others),
            locked: store.locked_tests(&root)?,
        };
        verify_turn(&runner, &root, turn).await.map(Some)
    })
    .await
}

fn announce(session: &SessionKey, turn: &TurnSummary, verdict: &TurnVerdict, cx: &mut App) {
    let TurnOutcome::Broke { tests } = &verdict.outcome else {
        return;
    };
    let mut actions = smallvec::SmallVec::new();
    actions.push(workspace_spi::NoticeAction {
        label: text!("Review"),
        action: Box::new(moon_actions::agent_review::OpenReview {
            session_id: Some(session.session_id.to_string()),
        }),
        style: workspace_spi::NoticeActionStyle::PrimaryHuman,
        keybinding_context: None,
    });
    workspace_spi::post_notice(
        cx,
        workspace_spi::Notice {
            source: workspace_spi::NoticeSource::Moon,
            kind: workspace_spi::NoticeKind::Warning,
            title: broke_text(turn.turn_no, tests.len()),
            body: tests.first().cloned().map(Into::into),
            actions,
            dedupe_key: Some(format!("agent.review.verdict.{}", session.session_id).into()),
            target: None,
            created_at: Instant::now(),
        },
    );
}

pub(crate) fn broke_text(turn: u32, tests: usize) -> SharedString {
    match tests {
        0 => text!("Turn {turn} broke the build", turn = turn),
        1 => text!("Turn {turn} broke 1 test", turn = turn),
        count => text!(
            "Turn {turn} broke {count} tests",
            turn = turn,
            count = count
        ),
    }
}

/// The error is why Moon could not try them; the text is why trying them would say nothing.
async fn try_all(
    this: &WeakEntity<Verifier>,
    root: &Path,
    hunks: Vec<AgentHunk>,
    cx: &mut AsyncApp,
) -> Result<Option<SharedString>> {
    let copy = this.update(cx, |this, _| {
        this.checks
            .entry(root.to_path_buf())
            .or_default()
            .copy
            .clone()
    })?;
    let _copy = copy.lock().await;
    let tracker = cx
        .update(|cx| agent_changes(cx))
        .context("the review was turned off")?;
    let (settings, locked) = {
        let store = this.read_with(cx, |this, _| this.store.clone())?;
        let root = root.to_path_buf();
        cx.background_spawn(
            async move { anyhow::Ok((store.check(&root)?, store.locked_tests(&root)?)) },
        )
        .await?
    };
    let settings = settings.context("no check is set for this project")?;
    let sessions: HashSet<SessionKey> = hunks.iter().map(|hunk| hunk.session.clone()).collect();
    let others: Vec<HunkId> = tracker.read_with(cx, |tracker, cx| {
        let mut others: Vec<HunkId> = sessions
            .iter()
            .flat_map(|session| tracker.unfinished_elsewhere(session, cx))
            .map(|hunk| hunk.id)
            .collect();
        others.retain(|id| hunks.iter().all(|hunk| hunk.id != *id));
        others
    });
    let without = |removed: &[HunkId], cx: &mut AsyncApp| -> Result<Overlay> {
        let all: Vec<HunkId> = removed.iter().chain(&others).copied().collect();
        let files = tracker.read_with(cx, |tracker, _| tracker.without(&all))?;
        Ok(present(&within(root, files), &locked))
    };

    let runner = open_runner(this, root, settings.command, cx).await?;
    runner.sync(without(&[], cx)?).await?;
    let whole = runner.check().await?;
    match whole.status {
        CheckStatus::Passed => {}
        CheckStatus::Failed => {
            return Ok(Some(text!(
                "The check fails as things are, so leaving changes out would say nothing. Fix that first."
            )));
        }
        CheckStatus::CouldNotRun(reason) => return Ok(Some(unrunnable_text(&reason))),
    }

    let known: Vec<TriedChange> = cx.update(|cx| {
        hunks
            .iter()
            .map(|hunk| {
                let path = this
                    .read_with(cx, |this, cx| this.place(&hunk.path, cx))
                    .ok()
                    .flatten()
                    .map(|(_, path)| path)
                    .unwrap_or_default();
                TriedChange {
                    id: hunk.id,
                    near: hunk.baseline_range.start.row,
                    path,
                    text: signals(hunk, cx),
                }
            })
            .collect()
    });
    let places = cx
        .background_spawn({
            let root = root.to_path_buf();
            let known = known.clone();
            async move {
                known
                    .iter()
                    .map(|change| {
                        let file =
                            std::fs::read_to_string(root.join(&change.path)).unwrap_or_default();
                        let text = &change.text;
                        let blank = text
                            .after
                            .lines()
                            .take_while(|line| line.trim().is_empty())
                            .count() as u32;
                        let row = crate::review_panel::changed_row(&file, &text.after, change.near)
                            .map_or(change.near, |(row, _)| row.saturating_sub(blank));
                        ChangePlace::new(change.id, &change.path, row, &text.before, &text.after)
                    })
                    .collect::<Vec<_>>()
            }
        })
        .await;
    let added: Vec<String> = known
        .iter()
        .map(|change| change.text.after.clone())
        .collect();
    let locked_texts: Vec<String> = locked.iter().map(|test| test.text.clone()).collect();
    let deadline = Instant::now() + TRY_BUDGET;
    let (progress, mut finished) = mpsc::unbounded();
    let trying = async {
        for change in &known {
            // Tests that pass without a test say nothing about it.
            let is_test =
                is_test_file(&change.path) || locked.iter().any(|test| test.path == change.path);
            let evidence = if change.text.signals.trivial || is_test {
                HunkEvidence::NothingToRun
            } else {
                let mut cx = cx.clone();
                try_without(&runner, change.id, &places, deadline, &mut |removed| {
                    without(removed, &mut cx)
                })
                .await?
            };
            let author = match &evidence {
                HunkEvidence::Guarded { tests, .. } => {
                    TestAuthor::strongest(tests, &added, &locked_texts)
                }
                _ => None,
            };
            if progress
                .unbounded_send((change.id, Tried { evidence, author }))
                .is_err()
            {
                break;
            }
        }
        drop(progress);
        anyhow::Ok(())
    };
    let mut shown = cx.clone();
    let showing = async {
        while let Some((id, tried)) = finished.next().await {
            this.update(&mut shown, |this, cx| {
                if let Some(checks) = this.checks.get_mut(root) {
                    checks.tried.insert(id, tried);
                    if let Some(trying) = &mut checks.trying {
                        trying.done += 1;
                    }
                }
                cx.notify();
            })?;
        }
        anyhow::Ok(())
    };
    futures::try_join!(trying, showing)?;
    Ok(None)
}

#[derive(Clone)]
struct TriedChange {
    id: HunkId,
    path: PathBuf,
    near: u32,
    text: Arc<ChangeText>,
}

fn forget_signals(paths: &[ProjectPath]) {
    if let Some(state) = review_state() {
        for cached in state.borrow().signals.borrow_mut().values_mut() {
            if paths.contains(&cached.path) {
                cached.fresh = false;
            }
        }
    }
}

fn drop_unknown_signals(cx: &App) {
    let (Some(state), Some(tracker)) = (review_state(), agent_changes(cx)) else {
        return;
    };
    let known: HashSet<HunkId> = tracker
        .read(cx)
        .hunks(HunkFilter::Project, cx)
        .into_iter()
        .map(|hunk| hunk.id)
        .collect();
    let state = state.borrow();
    let mut cache = state.signals.borrow_mut();
    cache.0.retain(|id, _| known.contains(id));
}

#[derive(Default)]
pub(crate) struct SignalCache(HashMap<HunkId, CachedText>);

impl SignalCache {
    fn values_mut(&mut self) -> impl Iterator<Item = &mut CachedText> {
        self.0.values_mut()
    }
}

/// What the text of a change says, with the text itself.
fn signals(hunk: &AgentHunk, cx: &App) -> Arc<ChangeText> {
    let state = review_state();
    let cached = state.as_ref().and_then(|state| {
        let state = state.borrow();
        let cache = state.signals.borrow();
        let cached = cache.0.get(&hunk.id)?;
        Some((cached.fresh, cached.text.clone()))
    });
    if let Some((true, text)) = cached {
        return text;
    }
    let text = agent_changes(cx).and_then(|tracker| tracker.read(cx).hunk_text(hunk.id, cx));
    let text = match (text, cached) {
        (Some(text), _) => Arc::new(ChangeText {
            signals: Signals::new(hunk.path.path.as_unix_str(), &text.before, &text.after),
            before: text.before,
            after: text.after,
        }),
        // A decided change has no text any more, and should stay where it was read.
        (None, Some((_, text))) => text,
        (None, None) => Arc::default(),
    };
    if let Some(state) = state {
        state.borrow().signals.borrow_mut().0.insert(
            hunk.id,
            CachedText {
                path: hunk.path.clone(),
                fresh: true,
                text: text.clone(),
            },
        );
    }
    text
}

/// How closely to read a change, from everything known now.
pub(crate) fn assess(hunk: &AgentHunk, cx: &App) -> Assessment {
    let text = signals(hunk, cx);
    let verifier = verifier(cx);
    let checks = verifier.as_ref().and_then(|verifier| {
        let verifier = verifier.read(cx);
        let (root, path) = verifier.place(&hunk.path, cx)?;
        Some((verifier.checks(&root)?, path))
    });
    let mut broken_rules = Vec::new();
    let mut tried = None;
    if let Some((checks, path)) = &checks {
        let path = path.to_string_lossy().replace('\\', "/");
        broken_rules = checks
            .rules
            .iter()
            .filter(|rule| rule.compiled.matches(&path, &text.before, &text.after))
            .map(|rule| {
                text!(
                    "Your rule: {message}",
                    message = rule.rule.draft.message.as_str()
                )
            })
            .collect();
        // Moving cards while the person reads them would lose their place.
        if checks.trying.is_none() {
            tried = checks.tried.get(&hunk.id);
        }
    }
    Known {
        signals: &text.signals,
        both_edited: matches!(hunk.status, HunkStatus::Conflicted { .. }),
        evidence: tried.map(|tried| &tried.evidence),
        author: tried.and_then(|tried| tried.author),
        broken_rules: &broken_rules,
    }
    .assess()
}

#[cfg(test)]
pub(crate) mod tests {
    use agent_spi::SandboxOutput;
    use futures::FutureExt as _;

    use super::*;

    /// Runs the command as it is: these tests are about what Moon does with the answer.
    pub(crate) fn unconfined() -> RunCheck {
        Arc::new(|root, command| {
            async move {
                // The test executor can't wait for a process of another runtime.
                #[allow(clippy::disallowed_methods)]
                let output = std::process::Command::new("sh")
                    .args(["-c", &command])
                    .current_dir(root)
                    .output()?;
                Ok(SandboxOutput {
                    exit_code: output.status.code(),
                    stdout: output.stdout,
                    stderr: output.stderr,
                })
            }
            .boxed()
        })
    }
}
