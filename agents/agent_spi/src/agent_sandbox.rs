use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::Result;
use async_trait::async_trait;
use parking_lot::RwLock;

use crate::CancellationToken;

/// What the operating system can confine a process to on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SandboxCapabilities {
    /// Processes run with all of the person's access, so every command needs their decision.
    Unavailable,
    Filesystem,
    FilesystemAndNetwork,
}

impl SandboxCapabilities {
    /// Whether a command may run without asking. Without network confinement it could still
    /// send away what it reads, and that cannot be undone.
    pub fn contains_commands(self) -> bool {
        self == Self::FilesystemAndNetwork
    }
}

#[async_trait]
pub trait SandboxProvider: Send + Sync + 'static {
    fn id(&self) -> &str;

    fn capabilities(&self) -> SandboxCapabilities {
        SandboxCapabilities::Unavailable
    }

    /// Where a command runs after a person allowed it to run unconfined. `None` means this
    /// provider itself, as for a container that is already somewhere else.
    fn unconfined(&self) -> Option<Arc<dyn SandboxProvider>> {
        None
    }

    async fn open(
        &self,
        root: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Arc<dyn ActiveSandbox>>;
}

#[async_trait]
pub trait ActiveSandbox: Send + Sync + 'static {
    async fn read_file(&self, path: &Path, cancellation: &CancellationToken) -> Result<Vec<u8>>;

    async fn write_file(
        &self,
        path: &Path,
        contents: &[u8],
        cancellation: &CancellationToken,
    ) -> Result<()>;

    async fn execute(
        &self,
        command: SandboxCommand,
        cancellation: &CancellationToken,
    ) -> Result<SandboxOutput>;
}

pub struct SandboxCommand {
    pub program: String,
    pub arguments: Vec<String>,
    pub working_directory: PathBuf,
}

pub struct SandboxOutput {
    pub exit_code: Option<i32>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
}

pub struct SandboxSelection(RwLock<Arc<dyn SandboxProvider>>);

impl SandboxSelection {
    pub fn new(provider: Arc<dyn SandboxProvider>) -> Self {
        Self(RwLock::new(provider))
    }

    pub fn replace(&self, provider: Arc<dyn SandboxProvider>) -> Arc<dyn SandboxProvider> {
        std::mem::replace(&mut *self.0.write(), provider)
    }

    pub fn current(&self) -> Arc<dyn SandboxProvider> {
        self.0.read().clone()
    }

    pub fn capabilities(&self) -> SandboxCapabilities {
        self.0.read().capabilities()
    }

    pub async fn open(
        &self,
        root: &Path,
        cancellation: &CancellationToken,
    ) -> Result<Arc<dyn ActiveSandbox>> {
        let provider = self.0.read().clone();
        provider.open(root, cancellation).await
    }
}
