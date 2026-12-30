//! No process of a run outlives the run or Moon (ADR-33).
//!
//! A process belongs to a run when it carries `MOON_STUDIO_INSTANCE` in its environment, or, on
//! macOS, when it runs in a sandbox that denies the run's marker file. Descendants of such a
//! process belong to the run too. Nothing else is ever signalled.

use std::path::{Path, PathBuf};

use anyhow::Result;
use studio_core::model::AgentRunId;

/// Keep it alive for as long as Moon runs. The operating system closes its pipe when Moon dies.
pub struct Reaper {
    _pipe: std::fs::File,
}

impl Reaper {
    pub fn start(executable: &Path, instance: &str) -> Result<Self> {
        Ok(Self {
            _pipe: platform::start(executable, instance)?,
        })
    }
}

/// Creates the pair of files that marks the sandbox of one run on macOS, and returns the one that
/// goes into `RunProfile::unreadable_paths`. Apple's own programs hide their environment, so a
/// process that cannot read this file but can read its neighbour is recognized by that instead
/// (ADR-33).
pub fn sandbox_marker(instance: &str, run: AgentRunId) -> Result<PathBuf> {
    platform::sandbox_marker(instance, run)
}

/// Kills every process that carries `MOON_STUDIO_INSTANCE=instance` or the sandbox marker of one of
/// its runs, or only those of one run, and their descendants. Returns how many. Never touches a
/// process without either marker.
pub fn kill_marked(instance: &str, run: Option<AgentRunId>) -> Result<usize> {
    platform::kill_marked(instance, run)
}

/// Processes left by earlier launches: they carry a marker of an instance that is not running.
pub fn kill_left_behind(current_instance: &str) -> Result<usize> {
    platform::kill_left_behind(current_instance)
}

/// Body of the hidden `moon --studio-reaper <instance>`: blocks on stdin, then `kill_marked`.
pub fn reaper_main(instance: &str) -> Result<()> {
    // Nothing is ever written. The read ends when Moon, the only holder of the other end, is gone.
    std::io::copy(&mut std::io::stdin().lock(), &mut std::io::sink())?;
    kill_marked(instance, None)?;
    Ok(())
}

#[cfg(not(unix))]
mod platform {
    use super::*;

    const UNSUPPORTED: &str = "Moon Studio runs agents only on macOS and Linux.";

    pub(super) fn start(_executable: &Path, _instance: &str) -> Result<std::fs::File> {
        anyhow::bail!(UNSUPPORTED)
    }

    pub(super) fn sandbox_marker(_instance: &str, _run: AgentRunId) -> Result<PathBuf> {
        anyhow::bail!(UNSUPPORTED)
    }

    pub(super) fn kill_marked(_instance: &str, _run: Option<AgentRunId>) -> Result<usize> {
        anyhow::bail!(UNSUPPORTED)
    }

    pub(super) fn kill_left_behind(_current_instance: &str) -> Result<usize> {
        anyhow::bail!(UNSUPPORTED)
    }
}

#[cfg(unix)]
mod platform {
    use std::{
        collections::{HashMap, HashSet},
        ffi::OsString,
        fs::{File, TryLockError},
        os::unix::process::CommandExt as _,
        process::{Command, Stdio},
        time::Duration,
    };

    use anyhow::{Context as _, bail, ensure};
    use studio_core::tools::{INSTANCE_VARIABLE, RUN_VARIABLE};
    use sysinfo::{ProcessRefreshKind, ProcessStatus, ProcessesToUpdate, System, UpdateKind};

    use super::*;

    /// Held locked by the Moon that owns an instance's markers, for as long as it lives.
    const OWNER: &str = "owner";

    static CLAIMS: parking_lot::Mutex<Vec<(PathBuf, File)>> = parking_lot::Mutex::new(Vec::new());

    #[allow(
        clippy::disallowed_methods,
        reason = "the reaper must hold a plain pipe of the standard library, and starting it does not wait for it"
    )]
    pub(super) fn start(executable: &Path, instance: &str) -> Result<File> {
        claim(instance)?;
        let mut child = Command::new(executable)
            .arg("--studio-reaper")
            .arg(instance)
            // The reaper must not count itself among the processes of the instance.
            .env_remove(INSTANCE_VARIABLE)
            .env_remove(RUN_VARIABLE)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // A signal to Moon's group must not take the reaper down with Moon.
            .process_group(0)
            .spawn()
            .with_context(|| format!("Cannot start {}", executable.display()))?;
        let pipe = child.stdin.take().context("The reaper has no pipe")?;
        std::thread::Builder::new()
            .name("studio-reaper".into())
            .spawn(move || match child.wait() {
                Ok(status) if status.success() => {}
                Ok(status) => log::error!("Studio's reaper stopped: {status}"),
                Err(error) => log::error!("Cannot watch Studio's reaper: {error}"),
            })?;
        Ok(File::from(std::os::fd::OwnedFd::from(pipe)))
    }

    /// Outside Moon's data directory, which no agent may read at all, and outside the temporary
    /// directory, which an agent may write.
    fn marks() -> Result<PathBuf> {
        Ok(paths::temp_dir()
            .parent()
            .context("Cannot find the cache directory")?
            .join("moon-studio-marks"))
    }

    fn instance_directory(instance: &str) -> Result<PathBuf> {
        ensure!(
            !instance.is_empty()
                && !instance.starts_with('.')
                && instance
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || "-_.".contains(character)),
            "{instance:?} is not an instance of Moon"
        );
        Ok(marks()?.join(instance))
    }

    /// Tells a later launch of Moon that this instance's processes are in use.
    fn claim(instance: &str) -> Result<PathBuf> {
        let directory = instance_directory(instance)?;
        let owner = directory.join(OWNER);
        let mut claims = CLAIMS.lock();
        if claims.iter().any(|(path, _)| *path == owner) && owner.exists() {
            return Ok(directory);
        }
        std::fs::create_dir_all(&directory)
            .with_context(|| format!("Cannot create {}", directory.display()))?;
        // Locked before it gets its name, so that nobody ever sees it unlocked.
        let unnamed = directory.join(format!("{OWNER}.{}", std::process::id()));
        let file = File::create(&unnamed)?;
        file.lock()?;
        std::fs::rename(&unnamed, &owner)?;
        claims.retain(|(path, _)| *path != owner);
        claims.push((owner, file));
        Ok(directory)
    }

    pub(super) fn sandbox_marker(instance: &str, run: AgentRunId) -> Result<PathBuf> {
        let directory = claim(instance)?.join(run.0.to_string());
        std::fs::create_dir_all(&directory)?;
        for name in ["denied", "allowed"] {
            std::fs::write(directory.join(name), "")?;
        }
        // `sandbox_check` judges the real path.
        Ok(directory.canonicalize()?.join("denied"))
    }

    pub(super) fn kill_left_behind(current_instance: &str) -> Result<usize> {
        let entries = match std::fs::read_dir(marks()?) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error).context("Cannot list Studio's markers"),
        };
        let mut killed = 0;
        for entry in entries {
            let entry = entry?;
            let Ok(instance) = entry.file_name().into_string() else {
                continue;
            };
            if instance == current_instance {
                continue;
            }
            // Without an owner file there is nothing to prove that the instance is gone.
            let owner = match File::open(entry.path().join(OWNER)) {
                Ok(owner) => owner,
                Err(error) => {
                    log::debug!("Leaving Studio's markers of {instance} alone: {error}");
                    continue;
                }
            };
            match owner.try_lock() {
                Ok(()) => {}
                Err(TryLockError::WouldBlock) => continue,
                Err(TryLockError::Error(error)) => {
                    log::warn!("Cannot tell whether instance {instance} still runs: {error}");
                    continue;
                }
            }
            // The processes go first: the markers are how they are found.
            match kill_marked(&instance, None) {
                Ok(count) => {
                    killed += count;
                    if let Err(error) = std::fs::remove_dir_all(entry.path()) {
                        log::warn!("Could not remove Studio's markers of {instance}: {error}");
                    }
                }
                Err(error) => log::error!("Instance {instance} left processes behind: {error:#}"),
            }
        }
        Ok(killed)
    }

    /// The marker files of the runs in question.
    fn marker_pairs(instance: &str, run: Option<AgentRunId>) -> Result<Vec<(PathBuf, PathBuf)>> {
        let directory = instance_directory(instance)?;
        let runs = match run {
            Some(run) => vec![directory.join(run.0.to_string())],
            None => match std::fs::read_dir(&directory) {
                Ok(entries) => entries
                    .map(|entry| entry.map(|entry| entry.path()))
                    .collect::<std::io::Result<_>>()?,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                Err(error) => return Err(error).context("Cannot list the runs' markers"),
            },
        };
        Ok(runs
            .into_iter()
            .map(|run| (run.join("denied"), run.join("allowed")))
            .filter(|(denied, allowed)| denied.is_file() && allowed.is_file())
            .collect())
    }

    #[cfg(target_os = "macos")]
    fn sandboxed_processes(markers: &[(PathBuf, PathBuf)]) -> Vec<u32> {
        let mut processes = Vec::new();
        for (denied, allowed) in markers {
            match agent_sandbox::processes_in_sandbox(denied, allowed) {
                Ok(found) => processes.extend(
                    found
                        .into_iter()
                        .filter_map(|process| u32::try_from(process).ok()),
                ),
                // The environment marker still works.
                Err(error) => log::error!("Cannot look inside sandboxes: {error:#}"),
            }
        }
        processes
    }

    #[cfg(not(target_os = "macos"))]
    fn sandboxed_processes(_markers: &[(PathBuf, PathBuf)]) -> Vec<u32> {
        Vec::new()
    }

    /// The live processes that belong to the instance, or to one of its runs.
    fn find(
        system: &mut System,
        wanted: &[OsString],
        markers: &[(PathBuf, PathBuf)],
    ) -> HashSet<u32> {
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_environ(UpdateKind::Always)
                .without_tasks(),
        );
        let mut parents = HashMap::new();
        let mut found = sandboxed_processes(markers);
        let mut dead = HashSet::new();
        for (pid, process) in system.processes() {
            if matches!(
                process.status(),
                ProcessStatus::Zombie | ProcessStatus::Dead
            ) {
                dead.insert(pid.as_u32());
                continue;
            }
            if let Some(parent) = process.parent() {
                parents.insert(pid.as_u32(), parent.as_u32());
            }
            if wanted
                .iter()
                .all(|variable| process.environ().contains(variable))
            {
                found.push(pid.as_u32());
            }
        }

        // Never this process or one that it descends from, whatever their environment says.
        let mut spared = HashSet::from([0, 1]);
        let mut ancestor = Some(std::process::id());
        while let Some(process) = ancestor {
            if !spared.insert(process) {
                break;
            }
            ancestor = parents.get(&process).copied();
        }

        let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
        for (child, parent) in &parents {
            children.entry(*parent).or_default().push(*child);
        }
        // A dead process that its parent has not collected yet would never leave the list.
        spared.extend(dead);
        let mut members = HashSet::new();
        while let Some(process) = found.pop() {
            if !spared.contains(&process) && members.insert(process) {
                found.extend(children.get(&process).into_iter().flatten());
            }
        }
        members
    }

    fn signal(process: u32, signal: libc::c_int) {
        let Ok(process) = libc::pid_t::try_from(process) else {
            return;
        };
        // SAFETY: `kill` has no memory requirements.
        if unsafe { libc::kill(process, signal) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                log::warn!("Could not signal process {process}: {error}");
            }
        }
    }

    pub(super) fn kill_marked(instance: &str, run: Option<AgentRunId>) -> Result<usize> {
        let markers = marker_pairs(instance, run)?;
        let mut wanted = vec![OsString::from(format!("{INSTANCE_VARIABLE}={instance}"))];
        if let Some(run) = run {
            wanted.push(format!("{RUN_VARIABLE}={}", run.0).into());
        }

        let mut system = System::new();
        let mut stopped = HashSet::new();
        let mut killed = HashSet::new();
        for _ in 0..200 {
            let members = find(&mut system, &wanted, &markers);
            if members.is_empty() && stopped.is_empty() {
                return Ok(killed.len());
            }
            // Everything is stopped before anything dies. A process that lost its parent while
            // alive could not be traced back to it, and a stopped one cannot fork.
            let fresh: Vec<u32> = members.difference(&stopped).copied().collect();
            if !fresh.is_empty() {
                for process in fresh {
                    signal(process, libc::SIGSTOP);
                    stopped.insert(process);
                }
                continue;
            }
            for process in stopped.drain() {
                signal(process, libc::SIGKILL);
                killed.insert(process);
            }
            // A killed process takes a moment to leave the process table.
            std::thread::sleep(Duration::from_millis(5));
        }
        for process in stopped {
            signal(process, libc::SIGKILL);
        }
        bail!("Some processes of {instance} did not stop")
    }
}
