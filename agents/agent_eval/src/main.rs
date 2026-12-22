use std::{
    cell::RefCell,
    collections::BTreeSet,
    io::Write as _,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use agent_eval::{
    API_KEY_VARIABLE, Branch, Checkout, Confinement, EvalApp, ModelSource, PlannedRun, ReportInput,
    RunOptions, RunRecord, RunSource, TaskSet, plan, read_recording, read_records, render,
    run_task, validate_task, write_recording,
};
use agent_spi::ModelProvider;
use anyhow::{Context as _, Result, anyhow, ensure};
use clap::{Args, Parser, Subcommand};
use gpui::{App, AsyncApp};
use language::LanguageRegistry;
use node_runtime::NodeRuntime;
use plugin_agent_native_dsh::DeepSeekProvider;
use project::RealFs;
use release_channel::ReleaseChannel;
use reqwest_client::ReqwestClient;

/// Measures the native agent's harness pieces on tasks from this repository's history.
#[derive(Parser)]
struct Arguments {
    /// Folder with the tasks.
    #[arg(long, global = true, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/tasks"))]
    tasks: PathBuf,
    /// Use only this task. Can be given more than once.
    #[arg(long = "task", global = true)]
    selected: Vec<String>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Lists the tasks and whether each is validated.
    Tasks,
    /// Runs every task's check at its base and at its fix, and saves the outcome with the tasks.
    Validate {
        #[command(flatten)]
        workspace: Workspace,
        /// Also check tasks that are validated already.
        #[arg(long)]
        again: bool,
    },
    /// Runs the pilot against DeepSeek. Reads the key from MOON_NATIVE_DEEPSEEK_API_KEY, or on
    /// macOS from Moon's Keychain entry. Continues where a results file ends.
    Run {
        #[command(flatten)]
        workspace: Workspace,
        #[command(flatten)]
        runs: Runs,
        /// Where to keep the model's answers, for `replay`.
        #[arg(long)]
        recordings: PathBuf,
        /// Also run tasks that are not validated. The report ignores them.
        #[arg(long)]
        include_unvalidated: bool,
    },
    /// Runs again with the answers `run` recorded. Needs no key and calls no provider.
    Replay {
        #[command(flatten)]
        workspace: Workspace,
        #[command(flatten)]
        runs: Runs,
        #[arg(long)]
        recordings: PathBuf,
    },
    /// Applies the decision rule and writes the gate report as Markdown.
    Report {
        /// Results files written by `run`. Without one, every measurement says "not run".
        #[arg(long)]
        results: Vec<PathBuf>,
        #[arg(long, default_value_t = 3)]
        repeats: u32,
        /// Prints the report when this is missing.
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

#[derive(Args)]
struct Workspace {
    /// The Moon repository, with its history.
    #[arg(long, default_value = concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))]
    repository: PathBuf,
    /// Folder for the checkout and its build cache. Its files are overwritten.
    #[arg(long)]
    workspace: PathBuf,
    /// Delete the build cache, and then stop, rather than leave less free disk space than this.
    #[arg(long, default_value_t = 12)]
    min_free_gb: u64,
    /// How long one build or check may take.
    #[arg(long, default_value_t = 60)]
    check_minutes: u64,
    /// Run checks with this account's full access when the machine has no sandbox. The code they
    /// run then includes what the agent wrote.
    #[arg(long)]
    allow_unsandboxed: bool,
}

#[derive(Args)]
struct Runs {
    /// JSON Lines file that results are added to.
    #[arg(long)]
    results: PathBuf,
    #[arg(long, value_enum, value_delimiter = ',', default_values_t = Branch::ALL)]
    branches: Vec<Branch>,
    #[arg(long, default_value_t = 3)]
    repeats: u32,
    #[arg(long, default_value = agent_pieces::DEFAULT_NATIVE_MODEL)]
    model: String,
    #[arg(long, default_value_t = agent_pieces::DEFAULT_MAX_STEPS)]
    max_steps: u32,
    /// How long the agent may work on one task.
    #[arg(long, default_value_t = 45)]
    agent_minutes: u64,
}

fn main() -> Result<()> {
    // Opening a project starts this program again with the flag, from a login shell, to read the
    // environment that shell sets up.
    if std::env::args().nth(1).as_deref() == Some("--printenv") {
        util::shell_env::print_env();
        return Ok(());
    }
    zlog::init();
    zlog::init_output_stderr();
    let arguments = Arguments::parse();
    let mut tasks = TaskSet::load(&arguments.tasks)?;
    match arguments.command {
        Command::Tasks => {
            tasks.select(&arguments.selected)?;
            let mut out = std::io::stdout().lock();
            for task in &tasks.tasks {
                let state = if tasks.is_validated(task) {
                    "validated"
                } else {
                    "not validated"
                };
                writeln!(
                    out,
                    "{state:<14} {} {}",
                    task.base_commit.get(..9).unwrap_or_default(),
                    task.id
                )?;
            }
            writeln!(
                out,
                "{} of {} validated",
                tasks.validated().len(),
                tasks.tasks.len()
            )?;
            Ok(())
        }
        Command::Report {
            results,
            repeats,
            out,
        } => {
            tasks.select(&arguments.selected)?;
            let mut records = Vec::new();
            for path in &results {
                records.extend(read_records(path)?);
            }
            let report = render(&ReportInput {
                tasks: &tasks,
                records: &records,
                repeats,
            })?;
            match out {
                Some(path) => std::fs::write(&path, report)
                    .with_context(|| format!("writing {}", path.display())),
                None => Ok(std::io::stdout().write_all(report.as_bytes())?),
            }
        }
        Command::Validate { workspace, again } => {
            // Selected by hand below, because saving needs the whole set.
            let selected = {
                let mut chosen = tasks.clone();
                chosen.select(&arguments.selected)?;
                // Neighbours with the same commits share most of their builds.
                chosen
                    .tasks
                    .sort_by(|left, right| left.base_commit.cmp(&right.base_commit));
                chosen.tasks
            };
            smol::block_on(async {
                let checkout = Checkout::new(&workspace.repository, &workspace.workspace).await?;
                // A task's fix comes from this repository, so it is trusted without a sandbox.
                let options = options(&workspace, Confinement::detect().await, None);
                let mut failed = Vec::new();
                for task in &selected {
                    if tasks.is_validated(task) && !again {
                        continue;
                    }
                    checkout.ensure_free_space(workspace.min_free_gb).await?;
                    log::info!("validating {}", task.id);
                    match validate_task(task, &checkout, &options).await {
                        Ok(validation) => {
                            log::info!(
                                "{}: base {}, fix {}",
                                task.id,
                                passed(validation.base_passed),
                                passed(validation.fix_passed)
                            );
                            if validation.base_passed || !validation.fix_passed {
                                failed.push(task.id.clone());
                            }
                            tasks.record_validation(task.id.clone(), validation)?;
                        }
                        Err(error) => {
                            log::error!("{}: {error:#}", task.id);
                            failed.push(task.id.clone());
                        }
                    }
                }
                ensure!(failed.is_empty(), "not valid: {}", failed.join(", "));
                Ok(())
            })
        }
        Command::Run {
            workspace,
            runs,
            recordings,
            include_unvalidated,
        } => {
            tasks.select(&arguments.selected)?;
            if !include_unvalidated {
                let validated = tasks.validated().into_iter().cloned().collect();
                tasks.tasks = validated;
            }
            ensure!(!tasks.tasks.is_empty(), "there is no validated task to run");
            // Without optimizations, pieces miss their time limit and look useless.
            ensure!(
                !cfg!(debug_assertions),
                "live runs need an optimized build: cargo run --profile release-fast -p agent_eval -- run"
            );
            let http = http_client()?;
            let provider = Arc::new(DeepSeekProvider::new(
                http.clone(),
                api_key()?,
                runs.model.clone(),
            )?);
            run_headless(http, move |app, cx| {
                Box::pin(run_all(
                    tasks,
                    workspace,
                    runs,
                    recordings,
                    Some(provider),
                    app,
                    cx,
                ))
            })
        }
        Command::Replay {
            workspace,
            runs,
            recordings,
        } => {
            tasks.select(&arguments.selected)?;
            run_headless(http_client()?, move |app, cx| {
                Box::pin(run_all(tasks, workspace, runs, recordings, None, app, cx))
            })
        }
    }
}

fn passed(passed: bool) -> &'static str {
    if passed { "passed" } else { "failed" }
}

fn options(workspace: &Workspace, confinement: Confinement, runs: Option<&Runs>) -> RunOptions {
    let check_timeout = Duration::from_secs(workspace.check_minutes * 60);
    RunOptions {
        model: runs.map(|runs| runs.model.clone()).unwrap_or_default(),
        max_steps: runs.map_or(agent_pieces::DEFAULT_MAX_STEPS, |runs| runs.max_steps),
        agent_timeout: Duration::from_secs(runs.map_or(0, |runs| runs.agent_minutes * 60)),
        warm_timeout: check_timeout,
        check_timeout,
        confinement,
    }
}

fn http_client() -> Result<Arc<ReqwestClient>> {
    Ok(Arc::new(ReqwestClient::proxy_and_user_agent(
        http_client::read_proxy_from_env(),
        "Moon-Agent-Eval",
    )?))
}

fn api_key() -> Result<String> {
    if let Ok(key) = std::env::var(API_KEY_VARIABLE)
        && !key.trim().is_empty()
    {
        return Ok(key);
    }
    #[cfg(target_os = "macos")]
    {
        use moon_credentials::{CredentialKey, CredentialStore as _, KeychainStore};
        if let Some(secret) = KeychainStore.read(&CredentialKey {
            service: "moon.provider",
            account: "deepseek",
        })? {
            return Ok(String::from_utf8(secret.to_vec())?);
        }
    }
    Err(anyhow!(
        "a live run needs a DeepSeek API key in {API_KEY_VARIABLE}"
    ))
}

type Work<'a> = std::pin::Pin<Box<dyn Future<Output = Result<()>> + 'a>>;

/// Runs `work` in an app without windows and returns its result.
fn run_headless(
    http: Arc<ReqwestClient>,
    work: impl for<'a> FnOnce(EvalApp, &'a mut AsyncApp) -> Work<'a> + 'static,
) -> Result<()> {
    let result = Rc::new(RefCell::new(None));
    gpui_platform::headless().with_http_client(http).run({
        let result = result.clone();
        move |cx| match start(cx) {
            Ok(app) => cx
                .spawn(async move |cx| {
                    let outcome = work(app, cx).await;
                    result.replace(Some(outcome));
                    cx.update(|cx| cx.quit());
                })
                .detach(),
            Err(error) => {
                result.replace(Some(Err(error)));
                cx.quit();
            }
        }
    });
    result
        .take()
        .unwrap_or_else(|| Err(anyhow!("the evaluation was stopped")))
}

fn start(cx: &mut App) -> Result<EvalApp> {
    release_channel::init_test(semver::Version::new(0, 0, 0), ReleaseChannel::Dev, cx);
    settings::init(cx);
    let registry = Arc::new(LanguageRegistry::new(cx.background_executor().clone()));
    languages::init(
        registry.clone(),
        Arc::new(RealFs::new(None, cx.background_executor().clone())),
        NodeRuntime::unavailable(),
        cx,
    );
    EvalApp::new(registry, cx)
}

/// Does the planned runs that the results file does not have yet. Without a provider the answers
/// come from the recordings.
async fn run_all(
    tasks: TaskSet,
    workspace: Workspace,
    runs: Runs,
    recordings: PathBuf,
    provider: Option<Arc<DeepSeekProvider>>,
    app: EvalApp,
    cx: &mut AsyncApp,
) -> Result<()> {
    let confinement = Confinement::detect().await;
    ensure!(
        confinement == Confinement::Sandbox || workspace.allow_unsandboxed,
        "this machine cannot sandbox commands, so the agent could not run any and its code would be checked with your full access; see --allow-unsandboxed"
    );
    let options = options(&workspace, confinement, Some(&runs));
    let checkout = Checkout::new(&workspace.repository, &workspace.workspace).await?;
    let source = if provider.is_some() {
        RunSource::Live
    } else {
        RunSource::Replay
    };
    let done = finished_runs(&runs.results, source, &tasks)?;
    let selected = tasks.tasks.iter().collect::<Vec<_>>();
    let planned = plan(&selected, &runs.branches, runs.repeats);
    if let Some(parent) = runs.results.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut results = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&runs.results)?;
    let mut replayed = 0;
    for (index, run) in planned.iter().enumerate() {
        if done.contains(run) {
            continue;
        }
        let task = tasks
            .tasks
            .iter()
            .find(|task| task.id == run.task)
            .context("a planned task is missing")?;
        let recording = recording_path(&recordings, run);
        let source = match &provider {
            Some(provider) => ModelSource::Live(provider.clone() as Arc<dyn ModelProvider>),
            None if !recording.exists() => continue,
            None => ModelSource::Replay(read_recording(&recording)?),
        };
        checkout.ensure_free_space(workspace.min_free_gb).await?;
        log::info!(
            "run {} of {}: {} {} repeat {}",
            index + 1,
            planned.len(),
            run.task,
            run.branch,
            run.repeat
        );
        let (record, replies) = run_task(task, run, &checkout, source, &options, &app, cx)
            .await
            .with_context(|| format!("{} {} repeat {}", run.task, run.branch, run.repeat))?;
        if provider.is_some() {
            write_recording(&recording, &replies)?;
        }
        append(&mut results, &record)?;
        replayed += 1;
        log::info!(
            "check {}, {} steps, {} uncached input tokens",
            passed(record.success),
            record.turn.steps,
            record.turn.usage.uncached_input()
        );
        // Going on would spend hours to record an outage.
        ensure!(
            !record.provider_failed,
            "the provider failed: {}. Run the same command again to continue",
            record.error.as_deref().unwrap_or("no reason given")
        );
    }
    ensure!(
        provider.is_some() || replayed > 0 || !done.is_empty(),
        "there is no recording for these tasks in {}",
        recordings.display()
    );
    Ok(())
}

fn finished_runs(
    results: &Path,
    source: RunSource,
    tasks: &TaskSet,
) -> Result<BTreeSet<PlannedRun>> {
    if !results.exists() {
        return Ok(BTreeSet::new());
    }
    Ok(read_records(results)?
        .iter()
        .filter(|record| {
            record.source == source
                && !record.provider_failed
                && tasks
                    .tasks
                    .iter()
                    .any(|task| task.id == record.task && task.digest() == record.task_digest)
        })
        .map(RunRecord::key)
        .collect())
}

fn recording_path(recordings: &Path, run: &PlannedRun) -> PathBuf {
    recordings
        .join(&run.task)
        .join(format!("{}-{}.jsonl", run.branch, run.repeat))
}

fn append(results: &mut std::fs::File, record: &RunRecord) -> Result<()> {
    let mut line = serde_json::to_vec(record)?;
    line.push(b'\n');
    results.write_all(&line)?;
    results.sync_data()?;
    Ok(())
}
