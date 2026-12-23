use std::{path::PathBuf, time::Duration};

use agent_spi::{SandboxCommand, SandboxOutput, ToolExecutionContext};
use anyhow::{Result, anyhow, bail, ensure};
use futures::FutureExt as _;
use serde::Deserialize;
use serde_json::Value;

const MAX_OUTPUT_BYTES: usize = 48 * 1024;
/// Longer than the sandbox's own limit, which also returns what the command printed so far.
const TIMEOUT: Duration = Duration::from_secs(11 * 60);

#[derive(Deserialize)]
pub(crate) struct CommandInput {
    command: String,
}

pub(crate) fn requests_unconfined(input: &Value) -> bool {
    ["needs_network", "unsandboxed"]
        .iter()
        // A value of the wrong type still asks for something other than the sandbox.
        .any(|key| {
            !matches!(
                input.get(*key),
                None | Some(Value::Null) | Some(Value::Bool(false))
            )
        })
}

/// Runs the command in the sandbox the loop put in `context`. The loop has already decided
/// whether that sandbox confines anything.
pub(crate) async fn run(input: CommandInput, context: &ToolExecutionContext) -> Result<String> {
    ensure!(
        !input.command.trim().is_empty(),
        "the command must be nonempty"
    );
    let contained = match &context.sandbox_selection {
        Some(selection) => {
            let selection = selection.clone();
            smol::unblock(move || selection.capabilities().contains_commands()).await
        }
        None => false,
    };
    let sandbox = context.open_sandbox().await?;
    let cancellation = context.cancellation.child_token();
    let output = {
        let command = sandbox
            .execute(
                SandboxCommand {
                    program: "sh".into(),
                    arguments: vec!["-c".into(), input.command],
                    working_directory: PathBuf::new(),
                },
                &cancellation,
            )
            .fuse();
        // This runs outside GPUI, so there is no executor to ask for a timer.
        #[allow(clippy::disallowed_methods)]
        let timeout = smol::Timer::after(TIMEOUT).map(|_| ()).fuse();
        futures::pin_mut!(command, timeout);
        futures::select_biased! {
            output = command => output?,
            () = timeout => {
                cancellation.cancel();
                bail!("the command was stopped after {} minutes", TIMEOUT.as_secs() / 60);
            }
        }
    };
    let text = describe(&output);
    if output.exit_code == Some(0) {
        return Ok(if text.is_empty() {
            "The command succeeded without output".into()
        } else {
            text
        });
    }
    let status = match output.exit_code {
        Some(code) => format!("Exit code {code}"),
        None => "The command was stopped before it finished".into(),
    };
    let hint = contained.then(|| sandbox_hint(&text)).flatten();
    Err(anyhow!(
        [Some(status.as_str()), Some(text.as_str()), hint]
            .into_iter()
            .flatten()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    ))
}

fn describe(output: &SandboxOutput) -> String {
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    let errors = String::from_utf8_lossy(&output.stderr);
    if !text.is_empty() && !text.ends_with('\n') && !errors.is_empty() {
        text.push('\n');
    }
    text.push_str(&errors);
    text.truncate(text.trim_end().len());
    shorten(text)
}

/// Keeps both ends: the first error is at the start, and the summary is at the end.
fn shorten(text: String) -> String {
    if text.len() <= MAX_OUTPUT_BYTES {
        return text;
    }
    let mut head = MAX_OUTPUT_BYTES / 2;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - MAX_OUTPUT_BYTES / 2;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}\n[{} bytes left out]\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}

fn sandbox_hint(output: &str) -> Option<&'static str> {
    let output = output.to_lowercase();
    let mentions = |phrases: &[&str]| phrases.iter().any(|phrase| output.contains(phrase));
    if mentions(&[
        "could not resolve host",
        "couldn't resolve host",
        "temporary failure in name resolution",
        "failed to lookup address",
        "network is unreachable",
        "network failure",
        "failed to download",
        "unable to update registry",
        "--offline was specified",
        "without the offline flag",
        "offline mode",
    ]) {
        return Some(
            "[This command ran in a sandbox without network access. If it needs the network, call run_command again with needs_network set to true. The person will be asked to allow it.]",
        );
    }
    mentions(&[
        "read-only file system",
        "permission denied",
        "operation not permitted",
    ])
    .then_some(
        "[This command ran in a sandbox that can only write to $CARGO_TARGET_DIR and $TMPDIR, not to the project. If it must write elsewhere, call run_command again with unsandboxed set to true. The person will be asked to allow it.]",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_an_absent_or_false_flag_stays_in_the_sandbox() {
        for (input, unconfined) in [
            (serde_json::json!({"command":"ls"}), false),
            (serde_json::json!({"needs_network":false}), false),
            (serde_json::json!({"needs_network":true}), true),
            (serde_json::json!({"unsandboxed":true}), true),
            (serde_json::json!({"unsandboxed":"yes"}), true),
        ] {
            assert_eq!(requests_unconfined(&input), unconfined, "{input}");
        }
    }

    #[test]
    fn long_output_keeps_both_ends() {
        let text = format!("first{}last", "đ".repeat(MAX_OUTPUT_BYTES));
        let short = shorten(text);
        assert!(short.starts_with("first") && short.ends_with("last"));
        assert!(short.len() < MAX_OUTPUT_BYTES + 64);
    }
}
