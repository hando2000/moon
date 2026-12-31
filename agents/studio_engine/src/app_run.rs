//! Starts the project's app, runs a browser script against it, closes it (ADR-31, ADR-32).
//!
//! The app, the script and the browser share one sandbox, and all that comes out of it is taken for
//! what an agent could have written: Moon reads it from a folder of its own, checks it, masks it and
//! only then puts it where the caller asked.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
    sync::OnceLock,
    time::Duration,
};

use agent_spi::CancellationToken;
use anyhow::{Context as _, Result, bail, ensure};
use node_runtime::NodeRuntime;
use parking_lot::Mutex;
use sha2::{Digest as _, Sha256};
use studio_core::{
    model::ProjectCommand,
    recording::{
        HEIGHT, MAX_BYTES, MAX_DURATION_MS, NotFilmed, Part, RECORDING_VERSION, RecordingFile,
        RunnerResult, WIDTH,
    },
    tools::INSTANCE_VARIABLE,
};

use crate::commands::{self, ConfinedCommand, Opened, Reach, Secrets};

const START_LIMIT: Duration = Duration::from_secs(120);
const PART_LIMIT: Duration = Duration::from_secs(60);
/// For everything together. The runner keeps the two limits above, unless the script keeps it busy.
const LIMIT: Duration = Duration::from_secs(15 * 60);
const OUTPUT_BYTES: usize = 4 * 1024 * 1024;
/// More than the runner makes: 100 parts, each with one picture at its end and 10 before.
const MOST_PICTURES: usize = 1100;
/// What the runner's exit code says when the browser did not open.
const NO_BROWSER: i32 = 3;

#[derive(Clone, Debug)]
pub struct AppRun {
    /// The real path of its root, which is what the app may write.
    pub worktree: PathBuf,
    /// `Project::app_dir`: where `start` runs.
    pub app_dir: PathBuf,
    pub commit: String,
    pub start: ProjectCommand,
    /// Inside the scratch directory: an ES module that exports `parts` (ADR-32).
    pub script: PathBuf,
    /// Where screenshots go: a numbered directory in the scratch folder, so that the agent can
    /// look at them. The engine copies it, with the script, to `Layout::evidence` afterwards.
    ///
    /// This, `script` and `record_into` are real paths: no folder on the way may be a link.
    pub evidence: PathBuf,
    /// `MOON_STUDIO_DATA_DIR` of the app.
    pub app_data: PathBuf,
    /// As in `ConfinedCommand`.
    pub packages: PathBuf,
    /// As in `ConfinedCommand`.
    pub caches: PathBuf,
    /// As in `ConfinedCommand`.
    pub unreadable: Vec<PathBuf>,
    pub record_into: Option<PathBuf>,
    /// Goes into `recording.json` as it is.
    pub not_filmed: Vec<NotFilmed>,
}

/// Each one is a different sentence for QA or for the person (`FR-REC-04`).
#[derive(Debug)]
pub enum AppRunFailed {
    NoBrowser {
        sentence: String,
    },
    AppDidNotStart {
        log_tail: String,
    },
    /// Another process on this computer already listens where the app wants to.
    PortTaken {
        port: u16,
    },
    /// No part ran. When some did, the result has them, and what is wrong in `script_error`.
    ScriptBroken {
        message: String,
    },
    Other(anyhow::Error),
}

impl From<anyhow::Error> for AppRunFailed {
    fn from(error: anyhow::Error) -> Self {
        Self::Other(error)
    }
}

struct Host {
    node: NodeRuntime,
    instance: String,
}

static HOST: OnceLock<Host> = OnceLock::new();

/// Moon's own Node.js, and the name that marks the processes of this Moon for the reaper. Called
/// once, when Studio starts. Without it the `node` on `PATH` is used, and nothing is marked.
pub fn connect(node: NodeRuntime, instance: String) {
    if HOST.set(Host { node, instance }).is_err() {
        log::error!("Studio's app runs were connected twice");
    }
}

/// An app that chooses its own port has it to itself: two projects want 3000 as often as two
/// threads of one.
static OWN_PORT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Runs the app and the script, and returns when every process of both is gone.
pub async fn run(
    request: AppRun,
    browser: &BrowserTools,
    secrets: &Secrets,
    stop: CancellationToken,
) -> Result<RunnerResult, AppRunFailed> {
    if !browser.browser.is_file() || !browser.runner.is_file() {
        return Err(AppRunFailed::NoBrowser {
            sentence: "The browser that Moon tests apps with is not installed.".to_owned(),
        });
    }
    let inside = |component| matches!(component, Component::Normal(_) | Component::CurDir);
    if !request.app_dir.components().all(inside) {
        return Err(anyhow::anyhow!("{} leaves the worktree", request.app_dir.display()).into());
    }

    let takes_port = request.start.command.contains("{port}");
    let turn = async {
        match takes_port {
            true => None,
            false => Some(OWN_PORT.lock().await),
        }
    };
    let _turn = tokio::select! {
        turn = turn => turn,
        () = stop.cancelled() => return Err(anyhow::anyhow!("The app was stopped").into()),
    };

    // Nothing confined can write here except to `out`, so no path in it changes under Moon.
    let work = tempfile::Builder::new()
        .prefix("moon-app-")
        .tempdir()
        .context("Cannot create a temporary folder")?;
    let root = work.path().canonicalize().context("Cannot open it")?;
    let out = root.join("out");
    let evidence = out.join("evidence");
    let recording = out.join("recording");
    std::fs::create_dir(&out).context("Cannot create a folder")?;
    // The script is one file: `import` is not something it may do.
    let script = root.join("check.mjs");
    let text = commands::read_file(Path::new("/"), from_root(&request.script)?)
        .context("Cannot read the script")?;
    std::fs::write(&script, text).context("Cannot copy the script")?;
    std::fs::create_dir_all(&request.app_data).context("Cannot create the app's data folder")?;

    // Last, so that the list is as fresh as it can be.
    let (port, taken) = Port::choose().await?;
    let input = root.join("input.json");
    let description = serde_json::json!({
        "start": request.start.command,
        "directory": request.worktree.join(&request.app_dir),
        "port": port.0,
        "takenPorts": taken,
        "script": script,
        "evidence": evidence,
        "recordInto": request.record_into.is_some().then_some(&recording),
        "notFilmed": request.not_filmed,
        "browser": browser.browser,
        "commit": request.commit,
        "startLimitMs": START_LIMIT.as_millis() as u64,
        "partLimitMs": PART_LIMIT.as_millis() as u64,
    });
    std::fs::write(&input, description.to_string()).context("Cannot write to it")?;

    let tools = browser.directory()?;
    let mut environment = BTreeMap::from([
        (
            "MOON_STUDIO_DATA_DIR".to_owned(),
            request.app_data.to_string_lossy().into_owned(),
        ),
        (
            "PLAYWRIGHT_BROWSERS_PATH".to_owned(),
            tools.join(BROWSERS).to_string_lossy().into_owned(),
        ),
    ]);
    if let Some(host) = HOST.get() {
        environment.insert(INSTANCE_VARIABLE.to_owned(), host.instance.clone());
    }
    let command = ConfinedCommand {
        command: request.start.command.clone(),
        directory: request.worktree.join(&request.app_dir),
        // The whole worktree, because the app could replace a folder in it with a link.
        writable: vec![
            request.worktree.clone(),
            request.app_data.clone(),
            out.clone(),
        ],
        locked: Vec::new(),
        packages: request.packages.clone(),
        caches: Some(request.caches.clone()),
        unreadable: request.unreadable.clone(),
        environment,
        reach: Reach::LoopbackAndBrowser,
        limit: LIMIT,
    };
    let mut readable = vec![root.clone(), tools.to_path_buf()];
    // Moon's own Node.js is in its data folder, which is hidden.
    if browser.node.starts_with(paths::data_dir()) {
        readable.extend(browser.node.ancestors().nth(2).map(Path::to_path_buf));
    }
    let opened = Opened {
        readable,
        port: takes_port.then_some(port.0),
    };
    let program = [&browser.node, &browser.runner, &input];
    let program = program.map(|path| path.to_string_lossy().into_owned());
    let (output, mut found) =
        commands::confine(&command, program.to_vec(), &opened, OUTPUT_BYTES, &stop).await?;
    found.0.extend(secrets.0.iter().cloned());

    let printed = String::from_utf8_lossy(&output.stdout);
    let result = printed
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("MOON_RESULT "));
    let Some(result) = result.filter(|_| output.exit_code == Some(0)) else {
        let said = found.mask(&String::from_utf8_lossy(&output.stderr));
        log::warn!("The app runner ended with {:?}: {said}", output.exit_code);
        return Err(match output.exit_code {
            Some(NO_BROWSER) => AppRunFailed::NoBrowser {
                sentence: "The browser that Moon tests apps with did not open.".to_owned(),
            },
            None => AppRunFailed::ScriptBroken {
                message: format!(
                    "The script did not finish in {} minutes.",
                    LIMIT.as_secs() / 60
                ),
            },
            _ => {
                let start = said.char_indices().rev().nth(2000).map_or(0, |(at, _)| at);
                let tail = said.get(start..).unwrap_or_default();
                anyhow::anyhow!("The app runner stopped: {}", tail.trim()).into()
            }
        });
    };
    let result: RunnerResult =
        serde_json::from_str(result).context("The app runner gave an answer Moon cannot read")?;
    let mut result = masked(result, &found);
    if let Some(message) = result.script_error.take_if(|_| result.parts.is_empty()) {
        return Err(AppRunFailed::ScriptBroken { message });
    }
    if let Some(port) = result.port_taken {
        return Err(AppRunFailed::PortTaken { port });
    }
    if !result.app_started {
        return Err(AppRunFailed::AppDidNotStart {
            log_tail: result.app_log_tail,
        });
    }

    result.screenshots = keep_pictures(&evidence, &request.evidence, &result.screenshots)?;
    let kept = result.recording.take();
    if let Some(record_into) = &request.record_into
        && result.recording_dropped.is_none()
    {
        let reason = if kept.is_none() {
            Some("there is none".to_owned())
        } else {
            keep_recording(&recording, record_into, &request, &found)
                .inspect_err(|error| log::warn!("Cannot keep a recording: {error:#}"))
                .err()
                .map(|error| error.to_string())
        };
        if reason.is_none() {
            result.recording = Some(record_into.to_string_lossy().into_owned());
        }
        result.recording_dropped = reason;
    }
    Ok(result)
}

/// For the functions in `commands` that refuse links on the way: every folder is checked, whoever
/// made it.
fn from_root(path: &Path) -> Result<&Path> {
    path.strip_prefix("/")
        .with_context(|| format!("{} is not an absolute path", path.display()))
}

fn masked(mut result: RunnerResult, secrets: &Secrets) -> RunnerResult {
    let mask = |text: &mut String| *text = secrets.mask(text);
    mask_parts(&mut result.parts, secrets);
    result.page_errors.iter_mut().for_each(mask);
    mask(&mut result.app_log_tail);
    result.script_error.iter_mut().for_each(mask);
    result.recording_dropped.iter_mut().for_each(mask);
    result
}

fn mask_parts(parts: &mut [Part], secrets: &Secrets) {
    for part in parts {
        part.sentence = secrets.mask(&part.sentence);
        part.error = part.error.as_ref().map(|error| secrets.mask(error));
    }
}

/// Copies the pictures that the runner named, and returns where they are now.
fn keep_pictures(from: &Path, to: &Path, pictures: &[String]) -> Result<Vec<String>> {
    let mut kept = Vec::new();
    for picture in pictures.iter().take(MOST_PICTURES) {
        let path = Path::new(picture);
        let Some(name) = path.file_name().filter(|_| path.parent() == Some(from)) else {
            log::warn!("Skipping a picture in another folder");
            continue;
        };
        let image = match commands::read_file(from, Path::new(name)) {
            Ok(image) if image.starts_with(b"\x89PNG") => image,
            Ok(_) => {
                log::warn!("Skipping {picture}, which is not a picture");
                continue;
            }
            Err(error) => {
                log::warn!("Skipping {picture}: {error:#}");
                continue;
            }
        };
        let target = to.join(name);
        commands::write_file(Path::new("/"), from_root(&target)?, &image)?;
        kept.push(target.to_string_lossy().into_owned());
    }
    Ok(kept)
}

/// Checks a recording and moves it to where the caller wants it. The player trusts what is there.
/// An error is the reason that the person sees.
fn keep_recording(from: &Path, to: &Path, request: &AppRun, secrets: &Secrets) -> Result<()> {
    let read = |name: &str| commands::read_file(from, Path::new(name));
    let description = read("recording.json").context("it is damaged")?;
    let mut file: RecordingFile = serde_json::from_slice(&description).context("it is damaged")?;
    let frames = read("frames.bin").context("it is damaged")?;
    let video = match from.join("demo.webm").symlink_metadata() {
        Ok(_) => Some(read("demo.webm").context("it is damaged")?),
        Err(_) => None,
    };
    let size = frames.len() + video.as_ref().map_or(0, Vec::len);
    ensure!(size as u64 <= MAX_BYTES, "it would be larger than 50 MB");
    ensure!(
        file.duration_ms <= MAX_DURATION_MS,
        "it would be longer than 3 minutes"
    );
    ensure!(file.parts.iter().all(|part| part.ok), "a part failed");
    ensure!(!file.frames.is_empty(), "it has no picture");
    let mut names = BTreeSet::new();
    let mut before = None;
    let sound = file.version == RECORDING_VERSION
        && (file.width, file.height) == (WIDTH, HEIGHT)
        && file.commit == request.commit
        && !file.parts.is_empty()
        && file.parts.iter().all(|part| {
            (0..=file.duration_ms).contains(&part.start_ms)
                && names.insert(format!("{:?}", part.name))
        })
        && file.frames.iter().all(|frame| {
            let start = usize::try_from(frame.offset).unwrap_or(usize::MAX);
            let end = start.saturating_add(frame.length as usize);
            let image = frames.get(start..end);
            frame.at_ms >= 0
                && before.replace(frame.at_ms) < Some(frame.at_ms)
                && image.is_some_and(|image| image.starts_with(b"\xff\xd8"))
        });
    ensure!(sound, "it is damaged");
    file.not_filmed = request.not_filmed.clone();
    mask_parts(&mut file.parts, secrets);

    let write = |name: &str, contents: &[u8]| {
        let path = to.join(name);
        commands::write_file(Path::new("/"), from_root(&path)?, contents)
            .context("Moon could not save it")
    };
    write("frames.bin", &frames)?;
    if let Some(video) = video {
        write("demo.webm", &video)?;
    }
    // Last, because a folder without it is not a recording.
    write("recording.json", &serde_json::to_vec(&file)?)
}

/// A port for one app. No other app that Moon runs gets it while this is alive.
struct Port(u16);

static PORTS: Mutex<BTreeSet<u16>> = Mutex::new(BTreeSet::new());

impl Port {
    /// A free port, and the ones on which something listens right now.
    async fn choose() -> Result<(Self, BTreeSet<u16>)> {
        for _ in 0..50 {
            let port = std::net::TcpListener::bind(("127.0.0.1", 0))
                .and_then(|listener| listener.local_addr())
                .context("Cannot find a free port")?
                .port();
            if !PORTS.lock().insert(port) {
                continue;
            }
            let port = Self(port);
            let taken = taken_ports().await?;
            if !taken.contains(&port.0) {
                return Ok((port, taken));
            }
        }
        bail!("Cannot find a free port")
    }
}

impl Drop for Port {
    fn drop(&mut self) {
        PORTS.lock().remove(&self.0);
    }
}

#[cfg(target_os = "linux")]
async fn taken_ports() -> Result<BTreeSet<u16>> {
    let mut ports = BTreeSet::new();
    for table in ["/proc/net/tcp", "/proc/net/tcp6"] {
        // A computer without IPv6 has no second table.
        let text = std::fs::read_to_string(table).unwrap_or_default();
        ports.extend(text.lines().filter_map(|line| {
            let mut words = line.split_whitespace().skip(1);
            let (own, _, state) = (words.next()?, words.next()?, words.next()?);
            // 0A is listening.
            let port = own.rsplit(':').next().filter(|_| state == "0A")?;
            u16::from_str_radix(port, 16).ok()
        }));
    }
    Ok(ports)
}

/// `lsof` would leave out the processes of other users.
#[cfg(not(target_os = "linux"))]
async fn taken_ports() -> Result<BTreeSet<u16>> {
    let mut command = util::command::new_command("/usr/sbin/netstat");
    let output = command.args(["-an", "-p", "tcp"]).output().await;
    let output = output.context("Cannot list the ports in use")?;
    ensure!(output.status.success(), "Cannot list the ports in use");
    let text = String::from_utf8_lossy(&output.stdout);
    let ports = text.lines().filter_map(|line| {
        let words: Vec<&str> = line.split_whitespace().collect();
        let own = words.get(3).filter(|_| words.last() == Some(&"LISTEN"))?;
        own.rsplit('.').next()?.parse().ok()
    });
    Ok(ports.collect())
}

/// `playwright` and its headless shell under `Layout::browser_tools`. The browser runs inside the
/// same sandbox as the script (ADR-32).
#[derive(Clone, Debug)]
pub struct BrowserTools {
    pub node: PathBuf,
    /// Next to the `node_modules` that it imports from.
    pub runner: PathBuf,
    pub browser: PathBuf,
}

const RUNNER: &str = include_str!("../assets/runner.mjs");
const PLAYWRIGHT: &str = "1.63.0";
/// Where Playwright looks for its ffmpeg, next to the runner. Without one there is no `demo.webm`,
/// which Moon itself does not need.
const BROWSERS: &str = "browsers";
/// Written last. A folder without it was left by an install that did not finish.
const COMPLETE: &str = "complete";

struct Download {
    address: String,
    sha256: &'static str,
    /// Relative to the folder of this version.
    into: &'static str,
}

/// How long a slow network may take to answer. Node gives up on a connection after 5 seconds.
const PATIENCE: Duration = Duration::from_secs(60);

/// Fetches one address into one file, twice at most.
const DOWNLOADER: &str = r#"
import { createWriteStream } from "node:fs";
import http from "node:http";
import https from "node:https";
import { pipeline } from "node:stream/promises";
const [address, file, limit] = process.argv.slice(1);
https.globalAgent.options.timeout = Number(limit);
const get = (from) => new Promise((done, fail) => {
  const request = (from.protocol === "http:" ? http : https).get(from, { timeout: Number(limit) }, done);
  request.on("timeout", () => request.destroy(new Error("no answer")));
  request.on("error", fail);
});
async function fetchOnce() {
  let from = new URL(address);
  for (let hops = 0; hops < 5; hops++) {
    const response = await get(from);
    if (response.statusCode === 200) return pipeline(response, createWriteStream(file));
    response.resume();
    if (!(response.statusCode >= 300 && response.statusCode < 400)) throw new Error("status " + response.statusCode);
    from = new URL(response.headers.location, from);
  }
  throw new Error("too many redirects");
}
await fetchOnce().catch(fetchOnce).then(() => process.exit(0), (error) => {
  console.error(error.message || error.code || String(error));
  process.exit(1);
});
"#;

fn downloads() -> Result<(Vec<Download>, &'static str)> {
    // Chrome for Testing 153.0.8010.12, the build that this Playwright is made for.
    let (platform, sha256, browser) = match (std::env::consts::OS, std::env::consts::ARCH) {
        ("macos", "aarch64") => (
            "mac-arm64",
            "89d80a6d26ccd0ccfd51e22d9e1297283862af2b0cd91dce07459b35ca0059f2",
            "browsers/shell/chrome-headless-shell-mac-arm64/chrome-headless-shell",
        ),
        ("macos", "x86_64") => (
            "mac-x64",
            "5c2eaa1aad62111bb5a70dd0889dd3093f3142277b8f78957a238257ee85f009",
            "browsers/shell/chrome-headless-shell-mac-x64/chrome-headless-shell",
        ),
        ("linux", "x86_64") => (
            "linux64",
            "a9da028861a0cf789ff25c2fed45f5f1aaf969ed9247835b6a7821a4f7af9d1d",
            "browsers/shell/chrome-headless-shell-linux64/chrome-headless-shell",
        ),
        (system, processor) => bail!("There is no test browser for {system} on {processor}"),
    };
    let package =
        |name: &str| format!("https://registry.npmjs.org/{name}/-/{name}-{PLAYWRIGHT}.tgz");
    let downloads = vec![
        Download {
            address: package("playwright"),
            sha256: "195a5ee9bfed7c6e9c03965950e32e5e4dbedaa02e740e5a530eb4b87dae050c",
            into: "node_modules/playwright",
        },
        Download {
            address: package("playwright-core"),
            sha256: "208593d4e1bcd8f8fe5f869cad1cc332dc7f1d70dc1d58c102dc3ac36e30f26c",
            into: "node_modules/playwright-core",
        },
        Download {
            address: format!(
                "https://storage.googleapis.com/chrome-for-testing-public/153.0.8010.12/{platform}/chrome-headless-shell-{platform}.zip"
            ),
            sha256,
            into: "browsers/shell",
        },
    ];
    Ok((downloads, browser))
}

async fn node() -> Result<PathBuf> {
    let node = match HOST.get() {
        Some(host) => host.node.binary_path().await?,
        None => which::which("node").context("Node.js is not installed")?,
    };
    node.canonicalize()
        .with_context(|| format!("Cannot open {}", node.display()))
}

impl BrowserTools {
    /// `Ok(None)` when something has to be downloaded first.
    pub async fn find(directory: &Path) -> Result<Option<Self>> {
        let (_, browser) = downloads()?;
        let version = directory.join(format!("playwright-{PLAYWRIGHT}"));
        if !version.join(COMPLETE).is_file() || !version.join(browser).is_file() {
            return Ok(None);
        }
        let version = version.canonicalize()?;
        // Belongs to this Moon rather than to the download, so a newer Moon brings its own.
        let runner = Path::new("runner.mjs");
        if std::fs::read(version.join(runner)).ok().as_deref() != Some(RUNNER.as_bytes()) {
            commands::write_file(&version, runner, RUNNER.as_bytes())?;
        }
        Ok(Some(Self {
            node: node().await?,
            runner: version.join(runner),
            browser: version.join(browser),
        }))
    }

    /// Gives slow networks a minute per connection, and names the host it could not reach.
    pub async fn install(directory: &Path) -> Result<Self> {
        static ONE_AT_A_TIME: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
        let _turn = ONE_AT_A_TIME.lock().await;
        if let Some(found) = Self::find(directory).await? {
            return Ok(found);
        }
        fetch(directory, &downloads()?.0, PATIENCE).await?;
        Self::find(directory)
            .await?
            .context("The test browser is incomplete")
    }

    fn directory(&self) -> Result<&Path> {
        self.runner.parent().context("The runner has no folder")
    }
}

/// Downloads and unpacks everything next to where it will be, and only then puts it there.
async fn fetch(directory: &Path, downloads: &[Download], patience: Duration) -> Result<()> {
    let node = node().await?;
    std::fs::create_dir_all(directory)
        .with_context(|| format!("Cannot create {}", directory.display()))?;
    let work = tempfile::Builder::new()
        .prefix("download-")
        .tempdir_in(directory)?;
    let new = work.path().join("new");
    for download in downloads {
        let host = download.address.split('/').nth(2).unwrap_or_default();
        let archive = work.path().join("archive");
        let mut command = util::command::new_command(&node);
        command
            .args(["--input-type=module", "-e", DOWNLOADER, &download.address])
            .arg(&archive)
            .arg(patience.as_millis().to_string())
            // For people who reach the Internet through a proxy.
            .env("NODE_USE_ENV_PROXY", "1");
        let output = command.output().await.context("Cannot run Node.js")?;
        ensure!(
            output.status.success(),
            "Moon could not download its test browser, because {host} did not answer ({}). This is a problem with the network. Check the connection, then try again.",
            String::from_utf8_lossy(&output.stderr).trim()
        );
        let mut hasher = Sha256::new();
        std::io::copy(&mut std::fs::File::open(&archive)?, &mut hasher)?;
        ensure!(
            format!("{:x}", hasher.finalize()) == download.sha256,
            "Moon did not install its test browser, because {host} sent something else than the file Moon asked for."
        );
        let into = new.join(download.into);
        std::fs::create_dir_all(&into)?;
        if download.address.ends_with(".zip") {
            let archive = futures::io::AllowStdIo::new(std::fs::File::open(&archive)?);
            util::archive::extract_seekable_zip(&into, archive).await?;
        } else {
            let mut command = util::command::new_command("tar");
            command.arg("-xzf").arg(&archive).arg("-C").arg(&into);
            let output = command.args(["--strip-components", "1"]).output().await?;
            ensure!(
                output.status.success(),
                "Cannot unpack {}: {}",
                download.address,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
    }
    std::fs::write(new.join(COMPLETE), "")?;
    let version = directory.join(format!("playwright-{PLAYWRIGHT}"));
    if version.exists() {
        std::fs::remove_dir_all(&version)?;
    }
    std::fs::rename(&new, &version).context("Cannot put the test browser in its place")
}

#[cfg(all(test, unix))]
mod tests {
    use std::{io::Write as _, net::TcpListener, sync::mpsc, time::Instant};

    use futures::executor::block_on;
    use studio_core::recording::{Frame, PartName};

    use super::*;

    fn download(listener: &TcpListener, sha256: &'static str) -> Download {
        let port = listener.local_addr().expect("address").port();
        Download {
            address: format!("http://127.0.0.1:{port}/file.tgz"),
            sha256,
            into: "file",
        }
    }

    #[test]
    fn a_host_that_does_not_answer_is_named_as_a_network_problem() {
        let directory = tempfile::tempdir().expect("directory");
        // The system accepts the connection, and nobody ever reads from it.
        let listener = TcpListener::bind("127.0.0.1:0").expect("listen");
        let download = download(&listener, "");
        let started = Instant::now();
        let error = block_on(fetch(directory.path(), &[download], Duration::from_secs(1)))
            .expect_err("no answer");
        let host = listener.local_addr().expect("address").to_string();
        let error = error.to_string();
        assert!(error.contains(&format!("{host} did not answer")), "{error}");
        assert!(error.contains("a problem with the network"), "{error}");
        // Once more after the first time.
        assert!(started.elapsed() >= Duration::from_secs(2));
        let mut left = std::fs::read_dir(directory.path()).expect("folder");
        assert!(left.next().is_none(), "something was left behind");
    }

    #[test]
    fn a_file_that_is_not_the_expected_one_is_not_installed() {
        let directory = tempfile::tempdir().expect("directory");
        let listener = TcpListener::bind("127.0.0.1:0").expect("listen");
        let download = download(&listener, "0000");
        let (sender, served) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("a visitor");
            let answer = b"HTTP/1.1 200 OK\r\ncontent-length: 1\r\n\r\nx";
            sender.send(stream.write_all(answer).is_ok()).ok();
        });
        let error = block_on(fetch(directory.path(), &[download], PATIENCE)).expect_err("wrong");
        assert_eq!(served.recv(), Ok(true));
        assert!(error.to_string().contains("something else than"), "{error}");
        assert!(
            block_on(BrowserTools::find(directory.path()))
                .expect("find")
                .is_none()
        );
    }

    /// What the app or the script could have written instead of the runner.
    #[test]
    fn only_a_sound_recording_is_kept() {
        let work = tempfile::tempdir().expect("directory");
        let root = work.path().canonicalize().expect("root");
        let from = root.join("from");
        std::fs::create_dir(&from).expect("directory");
        let request = AppRun {
            worktree: root.clone(),
            app_dir: PathBuf::new(),
            commit: "abc".to_owned(),
            start: ProjectCommand {
                command: String::new(),
                fingerprint: String::new(),
            },
            script: root.clone(),
            evidence: root.clone(),
            app_data: root.clone(),
            packages: root.clone(),
            caches: root.clone(),
            unreadable: Vec::new(),
            record_into: None,
            not_filmed: Vec::new(),
        };
        let part = Part {
            name: PartName::New,
            sentence: String::new(),
            start_ms: 0,
            ok: true,
            error: None,
        };
        let frame = |at_ms, offset, length| Frame {
            at_ms,
            offset,
            length,
        };
        let good = RecordingFile {
            version: RECORDING_VERSION,
            commit: "abc".to_owned(),
            width: WIDTH,
            height: HEIGHT,
            duration_ms: 1000,
            parts: vec![part.clone()],
            not_filmed: Vec::new(),
            frames: vec![frame(0, 0, 3), frame(100, 3, 3)],
        };
        std::fs::write(from.join("frames.bin"), b"\xff\xd8a\xff\xd8b").expect("file");
        let to = root.join("kept");
        let keep = |file: &RecordingFile| {
            let text = serde_json::to_string(file).expect("json");
            std::fs::write(from.join("recording.json"), text).expect("file");
            keep_recording(&from, &to, &request, &Secrets::default())
        };
        type Change = fn(&mut RecordingFile);
        let changes: [(&str, Change); 8] = [
            ("longer than 3", |file| {
                file.duration_ms = MAX_DURATION_MS + 1
            }),
            ("a part failed", |file| file.parts[0].ok = false),
            ("no picture", |file| file.frames.clear()),
            ("damaged", |file| file.commit = "def".to_owned()),
            ("damaged", |file| file.parts.push(file.parts[0].clone())),
            ("damaged", |file| file.frames[1].offset = u64::MAX),
            ("damaged", |file| file.frames[1].length = 4),
            ("damaged", |file| file.frames[1].at_ms = 0),
        ];
        for (reason, change) in changes {
            let mut file = good.clone();
            change(&mut file);
            let error = keep(&file).expect_err(reason).to_string();
            assert!(error.contains(reason), "{reason}: {error}");
        }
        assert!(!to.exists());

        std::os::unix::fs::symlink("/etc/hosts", from.join("demo.webm")).expect("link");
        assert!(keep(&good).is_err());
        std::fs::remove_file(from.join("demo.webm")).expect("remove");
        keep(&good).expect("the control");
        assert!(to.join("recording.json").is_file());

        // The same for pictures: only from the runner's folder, and only pictures.
        std::fs::write(root.join("other.png"), b"\x89PNG").expect("file");
        std::fs::write(from.join("text.png"), "text").expect("file");
        std::fs::write(from.join("real.png"), b"\x89PNG").expect("file");
        std::os::unix::fs::symlink(root.join("other.png"), from.join("link.png")).expect("link");
        let named = [
            "real.png",
            "text.png",
            "link.png",
            "../other.png",
            "missing.png",
        ];
        let named = named.map(|name| from.join(name).to_string_lossy().into_owned());
        let kept = keep_pictures(&from, &to, &named).expect("pictures");
        assert_eq!(kept, [to.join("real.png").to_string_lossy()]);
    }
}
