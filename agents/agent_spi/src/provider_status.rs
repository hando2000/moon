use std::sync::Arc;

use async_trait::async_trait;
use gpui::{App, AppContext as _, Entity, Global};
use moon_kernel::SharedServiceKey;

use crate::{AgentProfileId, CancellationToken};

#[derive(Clone, Debug, PartialEq)]
pub enum ProviderAvailability {
    Detecting,
    CheckingVersion,
    Ready {
        version: Option<String>,
        /// Already masked (BR-02).
        account_masked: Option<String>,
    },
    NeedsAuth {
        login_command: Option<String>,
    },
    NotInstalled {
        install_command: Option<String>,
        guide_url: Option<String>,
    },
    Outdated {
        current: String,
        minimum: String,
    },
    NeedsKey,
    Error {
        exit_code: Option<i32>,
        output_tail: Vec<String>,
    },
    Skipped,
}

impl ProviderAvailability {
    pub fn is_ready(&self) -> bool {
        matches!(self, Self::Ready { .. })
    }
}

/// S1: runs only local commands (`--version`, a local auth status), never the network (BR-03),
/// and gives up after 3 seconds (AC-01.1).
#[async_trait]
pub trait ProviderProbe: Send + Sync + 'static {
    async fn probe(&self, cancel: CancellationToken) -> ProviderAvailability;
}

/// S2: `status` never blocks; it answers `Detecting` until a probe finishes.
/// S3: `skip` only affects onboarding; it never turns a provider off.
pub trait ProviderStatusSource: Send + Sync + 'static {
    fn status(&self, id: &AgentProfileId) -> ProviderAvailability;
    fn all(&self) -> Vec<(AgentProfileId, ProviderAvailability)>;
    fn refresh(&self, id: Option<&AgentProfileId>);
    fn skip(&self, id: &AgentProfileId, skipped: bool);
}

pub const PROVIDER_STATUS_SERVICE: SharedServiceKey<dyn ProviderStatusSource> =
    SharedServiceKey::new("moon.agent.provider_status");

pub fn provider_status(cx: &App) -> Option<Arc<dyn ProviderStatusSource>> {
    moon_kernel::PluginRegistry::try_global(cx)
        .and_then(|kernel| kernel.try_shared(&PROVIDER_STATUS_SERVICE))
}

/// Notified after any provider's availability changes.
pub struct ProviderStatusChanges;

struct GlobalProviderStatusChanges(Entity<ProviderStatusChanges>);

impl Global for GlobalProviderStatusChanges {}

pub fn ensure_provider_status_changes(cx: &mut App) -> Entity<ProviderStatusChanges> {
    if let Some(existing) = cx.try_global::<GlobalProviderStatusChanges>() {
        return existing.0.clone();
    }
    let changes = cx.new(|_| ProviderStatusChanges);
    cx.set_global(GlobalProviderStatusChanges(changes.clone()));
    changes
}

pub fn provider_status_changes(cx: &App) -> Option<Entity<ProviderStatusChanges>> {
    cx.try_global::<GlobalProviderStatusChanges>()
        .map(|global| global.0.clone())
}

/// The order BR-04 asks for, as `HarnessDescriptor::priority` values: lower comes first.
pub mod provider_priority {
    pub const CLAUDE_CODE: i32 = 10;
    pub const CODEX: i32 = 20;
    pub const ANTIGRAVITY: i32 = 30;
    pub const OPENCODE: i32 = 40;
    pub const GROK: i32 = 50;
    pub const DEEPSEEK: i32 = 60;
}
