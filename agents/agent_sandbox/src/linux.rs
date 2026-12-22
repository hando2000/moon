use std::{
    ffi::{OsStr, OsString},
    os::unix::{ffi::OsStrExt as _, fs::FileTypeExt as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use agent_spi::SandboxCommand;
use anyhow::{Context as _, Result, ensure};

use crate::{Access, Rule, SandboxPolicy, Staging};

/// Fixed places, because a project can put its own directory on `PATH`.
const BUBBLEWRAP: &[&str] = &[
    "/usr/bin/bwrap",
    "/usr/local/bin/bwrap",
    "/bin/bwrap",
    "/run/wrappers/bin/bwrap",
    "/run/current-system/sw/bin/bwrap",
];

/// These hold the sockets of the session bus, Docker and SSH agents. A read-only mount does not
/// stop a process from connecting to a socket, and Docker's gives root.
const REPLACED: &[&str] = &["/tmp", "/run", "/dev", "/proc"];

pub(crate) fn temporary_directory(_: &Staging) -> PathBuf {
    "/tmp".into()
}

pub(crate) fn stdin() -> Stdio {
    Stdio::null()
}

pub(crate) fn command(
    command: &SandboxCommand,
    working_directory: &Path,
    rules: &[Rule],
    policy: &SandboxPolicy,
    staging: &Staging,
) -> Result<Command> {
    let program = BUBBLEWRAP
        .iter()
        .find(|path| Path::new(path).is_file())
        .context("bubblewrap (bwrap) is not installed")?;
    let mut arguments: Vec<OsString> = [
        "--unshare-all",
        "--die-with-parent",
        "--new-session",
        "--cap-drop",
        "ALL",
        "--ro-bind",
        "/",
        "/",
        "--dev",
        "/dev",
        "--proc",
        "/proc",
        "--tmpfs",
        "/run",
        // NixOS keeps its whole PATH behind this link.
        "--ro-bind-try",
        "/run/current-system",
        "/run/current-system",
    ]
    .map(OsString::from)
    .to_vec();
    let mut mount = |option: &str, source: &Path, destination: &Path| {
        arguments.extend([option.into(), source.into(), destination.into()]);
    };
    mount("--bind", &staging.temporary(), Path::new("/tmp"));
    if policy.network
        && let Ok(resolver) = Path::new("/etc/resolv.conf").canonicalize()
        && resolver.starts_with("/run")
    {
        mount("--ro-bind", &resolver, &resolver);
    }

    let mut rules = rules.to_vec();
    rules.extend(
        unix_sockets()?
            .into_iter()
            .filter(|path| is_visible(path, &rules))
            .map(|path| Rule {
                path,
                access: Access::Hidden,
            })
            .collect::<Vec<_>>(),
    );
    crate::sort_rules(&mut rules);
    for (index, rule) in rules.iter().enumerate() {
        let outer = rules.get(..index).unwrap_or_default();
        match rule.access {
            Access::Read => {
                if rule.path.exists() && !is_visible(&rule.path, outer) {
                    mount("--ro-bind", &rule.path, &rule.path);
                }
            }
            Access::Write => mount("--bind", &rule.path, &rule.path),
            Access::ReadOnly => {
                ensure!(
                    rule.path.exists(),
                    "Cannot protect {} because it does not exist",
                    rule.path.display()
                );
                mount("--ro-bind", &rule.path, &rule.path);
            }
            Access::Hidden => {
                if !is_visible(&rule.path, outer) {
                    continue;
                }
                match std::fs::symlink_metadata(&rule.path) {
                    Ok(metadata) if metadata.is_dir() => {
                        hide_directory(&mut mount, staging, &rule.path)?;
                    }
                    Ok(_) => mount("--ro-bind", &staging.empty_file(), &rule.path),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => {
                        return Err(error)
                            .with_context(|| format!("Cannot hide {}", rule.path.display()));
                    }
                }
            }
        }
    }
    if policy.network {
        arguments.push("--share-net".into());
    }
    arguments.extend(["--chdir".into(), working_directory.into(), "--".into()]);
    arguments.push(command.program.clone().into());
    arguments.extend(command.arguments.iter().map(OsString::from));
    let mut process = Command::new(program);
    process.args(arguments).current_dir("/");
    Ok(process)
}

/// Mounts an empty directory rather than a tmpfs, so a deeper rule can still mount inside it.
fn hide_directory(
    mount: &mut impl FnMut(&str, &Path, &Path),
    staging: &Staging,
    path: &Path,
) -> Result<()> {
    let empty = tempfile::Builder::new()
        .prefix("hidden-")
        .tempdir_in(&staging.root)?
        .keep();
    mount("--bind", &empty, path);
    Ok(())
}

fn is_visible(path: &Path, rules: &[Rule]) -> bool {
    match rules.iter().rev().find(|rule| path.starts_with(&rule.path)) {
        Some(rule) if rule.access == Access::Hidden => false,
        Some(rule)
            if REPLACED
                .iter()
                .any(|replaced| rule.path.starts_with(replaced)) =>
        {
            true
        }
        // A rule on an outer directory such as `/` does not bring back what was replaced.
        _ => !REPLACED.iter().any(|replaced| path.starts_with(replaced)),
    }
}

/// Listening sockets elsewhere, such as Docker's in the home directory. One created after the
/// command starts is not covered.
fn unix_sockets() -> Result<Vec<PathBuf>> {
    let table = std::fs::read("/proc/net/unix").context("Cannot list Unix sockets to hide")?;
    Ok(socket_paths(&table)
        .filter_map(|path| path.canonicalize().ok())
        .filter(|path| {
            std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.file_type().is_socket())
        })
        .collect())
}

/// A socket's name can hold any bytes, so the table is not always text.
fn socket_paths(table: &[u8]) -> impl Iterator<Item = &Path> {
    table.split(|byte| *byte == b'\n').filter_map(|line| {
        let start = line.windows(2).position(|pair| pair == b" /")? + 1;
        Some(Path::new(OsStr::from_bytes(line.get(start..)?)))
    })
}

pub(crate) fn kill_descendants(_: &Staging) {
    // bubblewrap's PID namespace goes with it, whatever its processes did to detach.
}
