use std::{
    collections::VecDeque,
    io::Read,
    process::{Command, ExitStatus, Stdio},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

use agent_spi::{CancellationToken, SandboxOutput};
use anyhow::{Context as _, Result, bail};

use crate::{SandboxLimits, Staging, platform};

/// How long to wait for output pipes to close once every process is gone.
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_POLL_INTERVAL: Duration = Duration::from_millis(20);

/// Runs on the thread that owns the command. It polls because one thread has to notice the exit,
/// the deadline and cancellation, and must be the one that reaps the process it might kill.
#[allow(
    clippy::disallowed_methods,
    reason = "this thread exists to block on the command"
)]
pub(crate) fn supervise(
    mut process: Command,
    staging: &Staging,
    stop: &CancellationToken,
    limits: SandboxLimits,
) -> Result<SandboxOutput> {
    use std::os::unix::process::CommandExt as _;

    let mut child = process
        .process_group(0)
        .stdin(platform::stdin())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Cannot start the sandbox")?;
    let lifeline = child.stdin.take();
    let (closed, on_closed) = mpsc::channel();
    let stdout = child
        .stdout
        .take()
        .map(|pipe| capture(pipe, limits.output_bytes, closed.clone()));
    let stderr = child
        .stderr
        .take()
        .map(|pipe| capture(pipe, limits.output_bytes, closed));

    let started = Instant::now();
    let mut interval = Duration::from_millis(1);
    let end = loop {
        match child.try_wait() {
            Ok(Some(status)) => break End::Exited(status),
            Ok(None) => {}
            Err(error) => break End::Failed(error),
        }
        if stop.is_cancelled() {
            break End::Cancelled;
        }
        if started.elapsed() >= limits.timeout {
            break End::TimedOut;
        }
        std::thread::sleep(interval);
        interval = (interval * 2).min(MAX_POLL_INTERVAL);
    };

    if !matches!(end, End::Exited(_)) {
        if let Err(error) = child.kill() {
            log::warn!("Could not stop a sandboxed command: {error}");
        }
        if let Err(error) = child.wait() {
            log::warn!("Could not wait for a sandboxed command: {error}");
        }
    }
    platform::kill_descendants(staging);
    drop(lifeline);

    // Each reader drops its sender when its pipe closes, so disconnection means both did.
    if on_closed.recv_timeout(DRAIN_TIMEOUT) == Err(mpsc::RecvTimeoutError::Timeout) {
        log::warn!("A sandboxed command's output stayed open after it ended");
    }

    let mut stderr = finish(stderr);
    let exit_code = match end {
        End::Exited(status) => status.code(),
        End::TimedOut => {
            stderr.extend_from_slice(
                format!(
                    "\n[Moon stopped the command after {} seconds]\n",
                    limits.timeout.as_secs()
                )
                .as_bytes(),
            );
            None
        }
        End::Cancelled => bail!("The command was cancelled"),
        End::Failed(error) => return Err(error).context("Cannot watch the command"),
    };
    Ok(SandboxOutput {
        exit_code,
        stdout: finish(stdout),
        stderr,
    })
}

enum End {
    Exited(ExitStatus),
    Cancelled,
    TimedOut,
    Failed(std::io::Error),
}

fn capture(
    mut pipe: impl Read + Send + 'static,
    limit: usize,
    closed: mpsc::Sender<std::convert::Infallible>,
) -> Arc<Mutex<Truncated>> {
    let output = Arc::new(Mutex::new(Truncated::new(limit)));
    std::thread::spawn({
        let output = output.clone();
        move || {
            let _closed = closed;
            let mut buffer = [0; 8192];
            loop {
                match pipe.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(count) => {
                        if let Ok(mut output) = output.lock() {
                            output.push(buffer.get(..count).unwrap_or_default());
                        }
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
                    Err(error) => {
                        log::warn!("Could not read a sandboxed command's output: {error}");
                        break;
                    }
                }
            }
        }
    });
    output
}

fn finish(output: Option<Arc<Mutex<Truncated>>>) -> Vec<u8> {
    output
        .and_then(|output| output.lock().ok().map(|output| output.contents()))
        .unwrap_or_default()
}

/// Keeps the first and last halves: the first compiler error is at the top, the summary is at the
/// bottom.
struct Truncated {
    limit: usize,
    head: Vec<u8>,
    tail: VecDeque<u8>,
    omitted: usize,
}

impl Truncated {
    fn new(limit: usize) -> Self {
        Self {
            limit,
            head: Vec::new(),
            tail: VecDeque::new(),
            omitted: 0,
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let space = (self.limit / 2).saturating_sub(self.head.len());
        let (head, rest) = bytes.split_at(space.min(bytes.len()));
        self.head.extend_from_slice(head);
        self.tail.extend(rest);
        let excess = self.tail.len().saturating_sub(self.limit - self.limit / 2);
        self.tail.drain(..excess);
        self.omitted += excess;
    }

    fn contents(&self) -> Vec<u8> {
        let mut contents = self.head.clone();
        if self.omitted > 0 {
            contents.extend_from_slice(
                format!("\n[... {} bytes omitted ...]\n", self.omitted).as_bytes(),
            );
        }
        contents.extend(&self.tail);
        contents
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_output_keeps_its_head_and_tail() {
        let mut output = Truncated::new(8);
        for chunk in [&b"abc"[..], b"defgh"] {
            output.push(chunk);
        }
        assert_eq!(output.contents(), b"abcdefgh");
        output.push(b"ijklmnop");
        assert_eq!(output.contents(), b"abcd\n[... 8 bytes omitted ...]\nmnop");
    }
}
