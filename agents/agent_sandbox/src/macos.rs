use std::{
    ffi::{CString, OsString, c_char, c_int, c_void},
    os::unix::ffi::{OsStrExt as _, OsStringExt as _},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use agent_spi::{SandboxCommand, SandboxOutput};
use anyhow::{Context as _, Result, ensure};

use crate::{Rule, SandboxPolicy, Staging, seatbelt};

/// macOS cannot tie a process to its parent's life, so a detached shell in the same process group
/// waits for Moon's end of a pipe to close and then ends the group. It runs outside the sandbox,
/// where the command cannot signal it. A command that both leaves the group and outlives a crash
/// of Moon keeps running, still confined.
const LAUNCHER: &str = r#"exec 3<&0 </dev/null
( ( exec >/dev/null 2>&1; read -r line <&3; kill -KILL 0 ) & )
exec 3<&-
exec /usr/bin/sandbox-exec "$@""#;

pub(crate) fn temporary_directory(staging: &Staging) -> PathBuf {
    staging.temporary()
}

/// The person's temporary and cache directories. Asked of the system, because `TMPDIR` can say
/// something else.
pub(crate) fn shared_directories() -> Result<Vec<PathBuf>> {
    [
        libc::_CS_DARWIN_USER_TEMP_DIR,
        libc::_CS_DARWIN_USER_CACHE_DIR,
    ]
    .into_iter()
    .map(|name| {
        let mut buffer = vec![0u8; 1024];
        // SAFETY: the buffer holds as many bytes as it says.
        let length = unsafe { libc::confstr(name, buffer.as_mut_ptr().cast(), buffer.len()) };
        ensure!(
            length > 1 && length <= buffer.len(),
            "macOS does not say where temporary files go"
        );
        buffer.truncate(length - 1);
        let path = PathBuf::from(OsString::from_vec(buffer));
        path.canonicalize()
            .with_context(|| format!("Cannot open {}", path.display()))
    })
    .collect()
}

/// Seatbelt judges each connection when it is made, so there is nothing to list beforehand.
pub(crate) fn hide_sockets(_: &mut Vec<Rule>) -> Result<Vec<PathBuf>> {
    Ok(Vec::new())
}

pub(crate) fn lost_a_socket(_: &SandboxOutput, _: &[PathBuf]) -> bool {
    false
}

/// The pipe that `LAUNCHER` watches. The command itself reads from `/dev/null`.
pub(crate) fn stdin() -> Stdio {
    Stdio::piped()
}

pub(crate) fn command(
    command: &SandboxCommand,
    working_directory: &Path,
    rules: &[Rule],
    policy: &SandboxPolicy,
    staging: &Staging,
) -> Result<Command> {
    let mut process = Command::new("/bin/sh");
    process
        .args(["-c", LAUNCHER, "sandbox"])
        .args(seatbelt::arguments(
            rules,
            &staging.temporary(),
            &staging.denied_marker(),
            policy.network,
        ))
        .arg("--")
        .arg(&command.program)
        .args(command.arguments.iter().map(OsString::from))
        .current_dir(working_directory);
    Ok(process)
}

/// The last argument is variadic, which changes how it is passed on Apple silicon.
type SandboxCheck = unsafe extern "C" fn(libc::pid_t, *const c_char, c_int, ...) -> c_int;

/// Looked up at runtime because the function is private, though browsers rely on it: a macOS that
/// drops it must not stop Moon from starting.
fn sandbox_check() -> Option<SandboxCheck> {
    // SAFETY: the name is a valid C string, and a symbol with this name has this type.
    unsafe {
        let symbol = libc::dlsym(libc::RTLD_DEFAULT, c"sandbox_check".as_ptr());
        (!symbol.is_null()).then(|| std::mem::transmute::<*mut c_void, SandboxCheck>(symbol))
    }
}

const SANDBOX_FILTER_PATH: c_int = 1;
const SANDBOX_CHECK_NO_REPORT: c_int = 0x4000_0000;

/// Kills every process that runs under this command's profile. A process cannot leave its
/// sandbox, so this finds it even after it has changed its parent, session and process group.
pub(crate) fn kill_descendants(staging: &Staging) {
    let (Ok(denied), Ok(allowed)) = (
        CString::new(staging.denied_marker().as_os_str().as_bytes()),
        CString::new(staging.empty_file().as_os_str().as_bytes()),
    ) else {
        return;
    };
    let Some(sandbox_check) = sandbox_check() else {
        log::error!("Cannot find a sandboxed command's processes on this version of macOS");
        return;
    };
    // Several rounds, because a process can fork between the listing and the signal.
    for _ in 0..100 {
        let processes = processes_in_sandbox(sandbox_check, &denied, &allowed);
        if processes.is_empty() {
            return;
        }
        for process in processes {
            // SAFETY: `kill` has no memory requirements.
            unsafe { libc::kill(process, libc::SIGKILL) };
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    log::error!("Some processes of a sandboxed command did not stop");
}

/// The processes whose sandbox denies reading `denied` and allows reading `allowed`.
pub(crate) fn processes_in_marked_sandbox(
    denied: &Path,
    allowed: &Path,
) -> Result<Vec<libc::pid_t>> {
    let denied = CString::new(denied.as_os_str().as_bytes())?;
    let allowed = CString::new(allowed.as_os_str().as_bytes())?;
    let sandbox_check =
        sandbox_check().context("This version of macOS cannot say what a process may read")?;
    Ok(processes_in_sandbox(sandbox_check, &denied, &allowed))
}

fn processes_in_sandbox(
    sandbox_check: SandboxCheck,
    denied: &CString,
    allowed: &CString,
) -> Vec<libc::pid_t> {
    // SAFETY: a null buffer asks only for the number of processes.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    let mut processes = vec![0 as libc::pid_t; usize::try_from(count).unwrap_or(0) + 256];
    let size = c_int::try_from(processes.len() * size_of::<libc::pid_t>()).unwrap_or(0);
    // SAFETY: the buffer holds `size` bytes.
    let count = unsafe { libc::proc_listallpids(processes.as_mut_ptr().cast(), size) };
    processes.truncate(usize::try_from(count).unwrap_or(0));
    let own = std::process::id();
    let read_denied = |process: libc::pid_t, path: &CString| {
        // SAFETY: both strings outlive the call, and the path filter takes one string.
        unsafe {
            sandbox_check(
                process,
                c"file-read-data".as_ptr(),
                SANDBOX_FILTER_PATH | SANDBOX_CHECK_NO_REPORT,
                path.as_ptr(),
            )
        }
    };
    processes.retain(|process| {
        // Another app's sandbox denies both files and no sandbox denies neither. Only this
        // command's profile tells them apart.
        *process > 1
            && u32::try_from(*process) != Ok(own)
            && read_denied(*process, denied) == 1
            && read_denied(*process, allowed) == 0
    });
    processes
}
