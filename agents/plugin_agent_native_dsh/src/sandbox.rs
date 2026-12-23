use std::{
    io::Read as _,
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
};

use agent_sandbox::{SandboxLimits, SandboxPolicy};
use agent_spi::{
    ActiveSandbox, AgentTool, CancellationToken, ModelToolDefinition, SandboxCapabilities,
    SandboxCommand, SandboxOutput, SandboxProvider, ToolCall, ToolExecutionContext,
    ToolPermissionRequirement,
};
use anyhow::{Result, bail, ensure};
use async_trait::async_trait;
use cap_std::{ambient_authority, fs::Dir};
use futures::{
    FutureExt as _,
    io::{AsyncReadExt as _, AsyncWriteExt as _},
};

use crate::native_agent_settings::LiveSettings;

const MAX_FILE_BYTES: usize = 1024 * 1024;
const MAX_COMMAND_OUTPUT_BYTES: usize = 1024 * 1024;

#[derive(Default)]
pub struct LocalHostSandbox;

pub struct WorktreeJailedSandbox {
    root: PathBuf,
}

/// Keeps files inside the worktree and runs commands confined by the operating system.
pub struct OsSandbox {
    root: PathBuf,
    live: Arc<LiveSettings>,
}

impl OsSandbox {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            live: Arc::default(),
        }
    }

    pub(crate) fn with_live_settings(mut self, live: Arc<LiveSettings>) -> Self {
        self.live = live;
        self
    }
}

#[async_trait]
impl SandboxProvider for OsSandbox {
    fn id(&self) -> &str {
        "os-sandbox"
    }

    fn capabilities(&self) -> SandboxCapabilities {
        // Reporting no confinement is what makes every command need a decision.
        if self.live.sandboxes_commands() {
            agent_sandbox::capabilities()
        } else {
            SandboxCapabilities::Unavailable
        }
    }

    fn unconfined(&self) -> Option<Arc<dyn SandboxProvider>> {
        Some(Arc::new(LocalHostSandbox))
    }

    async fn open(
        &self,
        root: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Arc<dyn ActiveSandbox>> {
        open_local(
            root,
            Some(self.root.clone()),
            ProcessAccess::Confined {
                project: self.root.clone(),
            },
            cancellation,
        )
        .await
    }
}

enum ProcessAccess {
    Unavailable,
    Host,
    Confined { project: PathBuf },
}

impl WorktreeJailedSandbox {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
}

#[async_trait]
impl SandboxProvider for LocalHostSandbox {
    fn id(&self) -> &str {
        "local-host"
    }

    async fn open(
        &self,
        root: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Arc<dyn ActiveSandbox>> {
        open_local(root, None, ProcessAccess::Host, cancellation).await
    }
}

#[async_trait]
impl SandboxProvider for WorktreeJailedSandbox {
    fn id(&self) -> &str {
        "worktree-jailed"
    }

    async fn open(
        &self,
        root: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Arc<dyn ActiveSandbox>> {
        open_local(
            root,
            Some(self.root.clone()),
            ProcessAccess::Unavailable,
            cancellation,
        )
        .await
    }
}

async fn open_local(
    root: &Path,
    jail: Option<PathBuf>,
    processes: ProcessAccess,
    cancellation: &CancellationToken,
) -> Result<Arc<dyn ActiveSandbox>> {
    ensure!(root.is_absolute(), "sandbox root must be absolute");
    let root = root.to_path_buf();
    let open_cancellation = cancellation.clone();
    let sandbox = smol::unblock(move || {
        ensure!(!open_cancellation.is_cancelled(), "sandbox was cancelled");
        let root = root.canonicalize()?;
        let directory = if let Some(jail) = jail {
            let jail = jail.canonicalize()?;
            let relative = root.strip_prefix(&jail)?;
            let directory = Dir::open_ambient_dir(jail, ambient_authority())?;
            if relative.as_os_str().is_empty() {
                directory
            } else {
                directory.open_dir(relative)?
            }
        } else {
            Dir::open_ambient_dir(&root, ambient_authority())?
        };
        Ok::<_, anyhow::Error>(LocalSandbox {
            root,
            directory: Arc::new(directory),
            processes,
        })
    })
    .await?;
    ensure!(!cancellation.is_cancelled(), "sandbox was cancelled");
    Ok(Arc::new(sandbox))
}

struct LocalSandbox {
    root: PathBuf,
    directory: Arc<Dir>,
    processes: ProcessAccess,
}

fn relative_path(path: &Path) -> Result<PathBuf> {
    ensure!(
        !path.as_os_str().is_empty()
            && path
                .components()
                .all(|part| matches!(part, Component::Normal(_))),
        "sandbox requires a relative path within its root"
    );
    Ok(path.to_path_buf())
}

#[async_trait]
impl ActiveSandbox for LocalSandbox {
    async fn read_file(&self, path: &Path, cancellation: &CancellationToken) -> Result<Vec<u8>> {
        let path = relative_path(path)?;
        let directory = self.directory.clone();
        let cancellation = cancellation.clone();
        smol::unblock(move || {
            ensure!(!cancellation.is_cancelled(), "sandbox was cancelled");
            let file = directory.open(path)?;
            ensure!(
                file.metadata()?.is_file(),
                "sandbox can only read regular files"
            );
            let mut contents = Vec::new();
            file.take(MAX_FILE_BYTES as u64 + 1)
                .read_to_end(&mut contents)?;
            ensure!(
                contents.len() <= MAX_FILE_BYTES,
                "sandbox file exceeds the read limit"
            );
            Ok(contents)
        })
        .await
    }

    async fn write_file(
        &self,
        path: &Path,
        contents: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<()> {
        let path = relative_path(path)?;
        let directory = self.directory.clone();
        let cancellation = cancellation.clone();
        ensure!(
            contents.len() <= MAX_FILE_BYTES,
            "sandbox file exceeds the write limit"
        );
        let contents = contents.to_vec();
        smol::unblock(move || {
            ensure!(!cancellation.is_cancelled(), "sandbox was cancelled");
            Ok(directory.write(path, contents)?)
        })
        .await
    }

    async fn execute(
        &self,
        command: SandboxCommand,
        cancellation: &CancellationToken,
    ) -> Result<SandboxOutput> {
        let working_directory = if command.working_directory.as_os_str().is_empty() {
            self.root.clone()
        } else {
            self.root.join(relative_path(&command.working_directory)?)
        };
        ensure!(!cancellation.is_cancelled(), "sandbox was cancelled");
        match &self.processes {
            // A filesystem capability cannot confine a subprocess.
            ProcessAccess::Unavailable => {
                bail!("process execution is unavailable in a worktree jail")
            }
            ProcessAccess::Host => {
                ensure!(
                    !std::iter::once(&command.program)
                        .chain(&command.arguments)
                        .any(|argument| agent_sandbox::mentions_agent_target(argument)),
                    "{} holds what sandboxed commands built, so nothing outside the sandbox may use it. Let the command use the project's own target directory instead.",
                    agent_sandbox::AgentTargets::directory().display()
                );
                let mut process = Command::new(command.program);
                process
                    .args(command.arguments)
                    .current_dir(working_directory);
                run_process(process, None, OutputLimit::KeepEnds, cancellation).await
            }
            ProcessAccess::Confined { project } => {
                let project = project.clone();
                let policy = smol::unblock(move || SandboxPolicy::for_project(&project)).await?;
                agent_sandbox::run(
                    SandboxCommand {
                        working_directory,
                        ..command
                    },
                    &policy,
                    cancellation,
                    SandboxLimits::default(),
                )
                .await
            }
        }
    }
}

#[derive(Clone, Copy)]
enum OutputLimit {
    /// For file contents, which are wrong when part of them is missing.
    Fail,
    /// For command output, where the first error and the last lines matter most.
    KeepEnds,
}

/// Stops a command together with everything it started.
struct ProcessGroup(util::process::Child);

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        if let Err(error) = self.0.kill() {
            log::debug!("failed to stop a sandbox command: {error:#}");
        }
    }
}

async fn run_process(
    process: Command,
    input: Option<&[u8]>,
    limit: OutputLimit,
    cancellation: &CancellationToken,
) -> Result<SandboxOutput> {
    ensure!(!cancellation.is_cancelled(), "sandbox was cancelled");
    let mut group = ProcessGroup(util::process::Child::spawn(
        process,
        if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        },
        Stdio::piped(),
        Stdio::piped(),
    )?);
    let child = &mut group.0;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing sandbox stdout"))?;
    let stderr = child
        .stderr
        .take()
        .ok_or_else(|| anyhow::anyhow!("missing sandbox stderr"))?;
    let stdin = child.stdin.take();
    let output = async {
        let write = async {
            if let (Some(input), Some(mut stdin)) = (input, stdin) {
                stdin.write_all(input).await?;
                stdin.close().await?;
            }
            Ok::<_, anyhow::Error>(())
        };
        let (stdout, stderr, ()) = futures::try_join!(
            read_output(stdout, limit),
            read_output(stderr, limit),
            write
        )?;
        let status = child.status().await?;
        Ok(SandboxOutput {
            exit_code: status.code(),
            stdout,
            stderr,
        })
    }
    .fuse();
    let cancelled = cancellation.cancelled().fuse();
    futures::pin_mut!(output, cancelled);
    futures::select_biased! {
        () = cancelled => bail!("sandbox was cancelled"),
        output = output => output,
    }
}

pub struct DevContainerSandbox {
    container: String,
    root: String,
}

pub struct RemoteSshSandbox {
    host: String,
    root: String,
}

impl DevContainerSandbox {
    pub fn new(container: String, root: String) -> Result<Self> {
        validate_target(&container, &root)?;
        Ok(Self { container, root })
    }
}

impl RemoteSshSandbox {
    pub fn new(host: String, root: String) -> Result<Self> {
        validate_target(&host, &root)?;
        Ok(Self { host, root })
    }
}

fn validate_target(target: &str, root: &str) -> Result<()> {
    ensure!(
        !target.is_empty()
            && !target.starts_with('-')
            && !target
                .chars()
                .any(|character| character.is_whitespace() || character.is_control()),
        "invalid sandbox transport target"
    );
    ensure!(
        root.starts_with('/') && !root.contains('\0'),
        "sandbox transport requires an absolute POSIX root"
    );
    Ok(())
}

enum Transport {
    Container(String),
    Ssh(String),
}

struct RemoteSandbox {
    transport: Transport,
    root: String,
}

#[async_trait]
impl SandboxProvider for DevContainerSandbox {
    fn id(&self) -> &str {
        "dev-container"
    }

    async fn open(
        &self,
        _: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Arc<dyn ActiveSandbox>> {
        ensure!(!cancellation.is_cancelled(), "sandbox was cancelled");
        Ok(Arc::new(RemoteSandbox {
            transport: Transport::Container(self.container.clone()),
            root: self.root.clone(),
        }))
    }
}

#[async_trait]
impl SandboxProvider for RemoteSshSandbox {
    fn id(&self) -> &str {
        "remote-ssh"
    }

    async fn open(
        &self,
        _: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Arc<dyn ActiveSandbox>> {
        ensure!(!cancellation.is_cancelled(), "sandbox was cancelled");
        Ok(Arc::new(RemoteSandbox {
            transport: Transport::Ssh(self.host.clone()),
            root: self.root.clone(),
        }))
    }
}

impl RemoteSandbox {
    fn process(&self, working_directory: &str, program: &str, arguments: &[String]) -> Command {
        match &self.transport {
            Transport::Container(container) => {
                let mut command = Command::new("docker");
                command
                    .args([
                        "exec",
                        "--interactive",
                        "--workdir",
                        working_directory,
                        "--",
                        container,
                        program,
                    ])
                    .args(arguments);
                command
            }
            Transport::Ssh(host) => {
                // SSH sends a command string to the login shell rather than preserving argv.
                let mut remote_command = format!(
                    "cd {} && exec {}",
                    shell_word(working_directory),
                    shell_word(program)
                );
                for arg in arguments {
                    remote_command.push(' ');
                    remote_command.push_str(&shell_word(arg));
                }
                let mut command = Command::new("ssh");
                command.args(["-T", "-o", "BatchMode=yes", "--", host, &remote_command]);
                command
            }
        }
    }
}

fn shell_word(word: &str) -> String {
    format!("'{}'", word.replace('\'', "'\\''"))
}

fn posix_relative(path: &Path) -> Result<String> {
    relative_path(path)?;
    path.components()
        .map(|part| {
            part.as_os_str()
                .to_str()
                .ok_or_else(|| anyhow::anyhow!("remote sandbox path must be UTF-8"))
        })
        .collect::<Result<Vec<_>>>()
        .map(|parts| parts.join("/"))
}

#[async_trait]
impl ActiveSandbox for RemoteSandbox {
    async fn read_file(&self, path: &Path, cancellation: &CancellationToken) -> Result<Vec<u8>> {
        let path = format!("./{}", posix_relative(path)?);
        let output = run_process(
            self.process(&self.root, "cat", &[path]),
            None,
            OutputLimit::Fail,
            cancellation,
        )
        .await?;
        ensure!(output.exit_code == Some(0), "sandbox file read failed");
        Ok(output.stdout)
    }

    async fn write_file(
        &self,
        path: &Path,
        contents: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<()> {
        ensure!(
            contents.len() <= MAX_FILE_BYTES,
            "sandbox file exceeds the write limit"
        );
        let path = format!("./{}", posix_relative(path)?);
        let process = self.process(
            &self.root,
            "sh",
            &["-c".into(), "cat > \"$1\"".into(), "sh".into(), path],
        );
        let output = run_process(process, Some(contents), OutputLimit::Fail, cancellation).await?;
        ensure!(output.exit_code == Some(0), "sandbox file write failed");
        Ok(())
    }

    async fn execute(
        &self,
        command: SandboxCommand,
        cancellation: &CancellationToken,
    ) -> Result<SandboxOutput> {
        let directory = if command.working_directory.as_os_str().is_empty() {
            self.root.clone()
        } else {
            format!(
                "{}/{}",
                self.root,
                posix_relative(&command.working_directory)?
            )
        };
        run_process(
            self.process(&directory, &command.program, &command.arguments),
            None,
            OutputLimit::KeepEnds,
            cancellation,
        )
        .await
    }
}

async fn read_output(
    mut output: impl futures::AsyncRead + Unpin,
    limit: OutputLimit,
) -> Result<Vec<u8>> {
    let half = MAX_COMMAND_OUTPUT_BYTES / 2;
    let mut head = Vec::new();
    let mut tail = std::collections::VecDeque::<u8>::new();
    let mut dropped = 0;
    let mut chunk = vec![0; 16 * 1024];
    loop {
        let read = output.read(&mut chunk).await?;
        let Some(mut bytes) = chunk.get(..read).filter(|bytes| !bytes.is_empty()) else {
            break;
        };
        if head.len() < half {
            let (first, rest) = bytes.split_at(bytes.len().min(half - head.len()));
            head.extend_from_slice(first);
            bytes = rest;
        }
        tail.extend(bytes);
        let excess = tail.len().saturating_sub(half);
        if excess > 0 {
            if matches!(limit, OutputLimit::Fail) {
                bail!("sandbox command output exceeds the limit");
            }
            tail.drain(..excess);
            dropped += excess;
        }
    }
    if dropped > 0 {
        head.extend_from_slice(format!("\n[{dropped} bytes left out]\n").as_bytes());
    }
    head.extend(tail);
    Ok(head)
}

pub struct ReadSandboxFile;

#[async_trait]
impl AgentTool for ReadSandboxFile {
    fn definition(&self) -> ModelToolDefinition {
        ModelToolDefinition {
            name: "read_sandbox_file".into(),
            description: "Read a UTF-8 file relative to the selected sandbox root.".into(),
            input_schema: serde_json::json!({
                "type":"object","properties":{"path":{"type":"string"}},"required":["path"],"additionalProperties":false,
            }),
        }
    }

    fn required_permission(&self) -> ToolPermissionRequirement {
        ToolPermissionRequirement::Read
    }

    fn describe(&self, input: &serde_json::Value) -> ToolCall {
        ToolCall::ReadFile {
            path: input
                .get("path")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        }
    }

    async fn execute(
        &self,
        input: serde_json::Value,
        context: &ToolExecutionContext,
    ) -> Result<String> {
        let path = input
            .get("path")
            .and_then(serde_json::Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("sandbox file path must be a string"))?;
        let sandbox = context.open_sandbox().await?;
        let contents = sandbox
            .read_file(Path::new(path), &context.cancellation)
            .await?;
        Ok(String::from_utf8(contents)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_unconfined_uses_what_sandboxed_commands_built() {
        let project = tempfile::tempdir().expect("project");
        let program = agent_sandbox::AgentTargets::directory().join("0/target/debug/program");
        smol::block_on(async {
            let cancellation = CancellationToken::new();
            let host = LocalHostSandbox
                .open(project.path(), &cancellation)
                .await
                .expect("open");
            let run = |script: String| {
                host.execute(
                    SandboxCommand {
                        program: "sh".into(),
                        arguments: vec!["-c".into(), script],
                        working_directory: PathBuf::new(),
                    },
                    &cancellation,
                )
            };
            let output = run("echo \"$CARGO_TARGET_DIR\"".into())
                .await
                .expect("command");
            assert!(!agent_sandbox::mentions_agent_target(
                &String::from_utf8_lossy(&output.stdout)
            ));
            let refused = run(program.display().to_string()).await;
            assert!(refused.is_err_and(|error| error.to_string().contains("sandbox")));
        });
    }
}
