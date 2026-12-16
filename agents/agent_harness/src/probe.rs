use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use agent_spi::{
    AgentProfileId, AgentRegistry, CancellationToken, PROVIDER_STATUS_SERVICE,
    ProviderAvailability, ProviderProbe, ProviderStatusSource,
};
use futures::future::BoxFuture;
use gpui::{App, Context, Global, SharedString, Subscription, Window};
use moon_kernel::{KernelError, Plugin, PluginContext, PluginId, PluginManifest};

pub const PROBE_TIMEOUT: Duration = Duration::from_secs(3);
pub const FOCUS_REFRESH_DEBOUNCE: Duration = Duration::from_secs(60);

const STATUS_PLUGIN_ID: PluginId = PluginId::new_static("moon.agent.provider_status");

type StageReporter = Arc<dyn Fn(ProviderAvailability) + Send + Sync>;

tokio::task_local! {
    static STAGE_REPORTER: StageReporter;
}

fn report_stage(availability: ProviderAvailability) {
    match STAGE_REPORTER.try_with(|report| report(availability)) {
        Ok(()) | Err(_) => {}
    }
}

/// Masks an email address as `l***@…` (BR-02, 04 C.3.4) so probes never surface full addresses.
pub fn mask_email(email: &str) -> String {
    let trimmed = email.trim();
    if let Some((local, domain)) = trimmed.split_once('@')
        && !local.is_empty()
        && !domain.is_empty()
    {
        let first = local.chars().next().unwrap_or('*');
        return format!("{first}***@…");
    }
    match trimmed.chars().next() {
        Some(first) => format!("{first}***"),
        None => String::new(),
    }
}

pub fn mask_account(account: &str) -> Option<String> {
    let masked = mask_email(account);
    (!masked.is_empty()).then_some(masked)
}

/// Extracts the first semantic version (`X.Y.Z`, optionally prefixed with `v` or shortened to `X.Y`)
/// from a CLI's `--version` output.
pub fn extract_semver(output: &str) -> Option<semver::Version> {
    for raw_token in output.split_whitespace() {
        let token = raw_token
            .trim_start_matches(|character: char| matches!(character, '(' | '[' | '"' | '\''))
            .trim_end_matches(|character: char| {
                matches!(character, ')' | ']' | ',' | ';' | '"' | '\'' | '.')
            });
        let candidate = token
            .strip_prefix('v')
            .or_else(|| token.strip_prefix('V'))
            .unwrap_or(token);
        if let Ok(version) = semver::Version::parse(candidate) {
            return Some(version);
        }
        let mut parts = candidate.split('.');
        if let (Some(major), Some(minor), None) = (parts.next(), parts.next(), parts.next())
            && let (Ok(major), Ok(minor)) = (major.parse::<u64>(), minor.parse::<u64>())
        {
            return Some(semver::Version::new(major, minor, 0));
        }
    }
    None
}

fn first_non_empty_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

fn redacted_output_tail(stderr: &[u8], stdout: &[u8]) -> Vec<String> {
    let primary = String::from_utf8_lossy(stderr);
    let source = if primary.trim().is_empty() {
        String::from_utf8_lossy(stdout)
    } else {
        primary
    };
    let mut lines = source
        .lines()
        .rev()
        .filter(|line| !line.trim().is_empty())
        .take(10)
        .map(util::redact::redact_secrets)
        .collect::<Vec<_>>();
    lines.reverse();
    lines
}

fn has_explicit_path_separator(path: &Path) -> bool {
    path.is_absolute() || path.components().count() > 1
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalAuthStatus {
    Authenticated { account_masked: Option<String> },
    NeedsAuth { login_command: Option<String> },
    Unknown,
}

pub type ExecutableResolver = Arc<dyn Fn() -> Option<PathBuf> + Send + Sync>;
pub type LocalAuthCheck =
    Arc<dyn Fn(CancellationToken) -> BoxFuture<'static, LocalAuthStatus> + Send + Sync>;

pub struct VersionProbe {
    resolver: ExecutableResolver,
    install_command: Option<String>,
    guide_url: Option<String>,
    minimum_version: Option<semver::Version>,
    auth_check: Option<LocalAuthCheck>,
    timeout: Duration,
}

impl VersionProbe {
    pub fn new(resolver: impl Fn() -> Option<PathBuf> + Send + Sync + 'static) -> Self {
        Self {
            resolver: Arc::new(resolver),
            install_command: None,
            guide_url: None,
            minimum_version: None,
            auth_check: None,
            timeout: PROBE_TIMEOUT,
        }
    }

    pub fn from_path(executable: PathBuf) -> Self {
        Self::new(move || Some(executable.clone()))
    }

    pub fn with_install_command(mut self, command: impl Into<String>) -> Self {
        self.install_command = Some(command.into());
        self
    }

    pub fn with_guide_url(mut self, url: impl Into<String>) -> Self {
        self.guide_url = Some(url.into());
        self
    }

    pub fn with_minimum_version(mut self, version: semver::Version) -> Self {
        self.minimum_version = Some(version);
        self
    }

    pub fn with_auth_check(mut self, check: LocalAuthCheck) -> Self {
        self.auth_check = Some(check);
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn not_installed(&self) -> ProviderAvailability {
        ProviderAvailability::NotInstalled {
            install_command: self.install_command.clone(),
            guide_url: self.guide_url.clone(),
        }
    }
}

#[async_trait::async_trait]
impl ProviderProbe for VersionProbe {
    async fn probe(&self, cancel: CancellationToken) -> ProviderAvailability {
        if cancel.is_cancelled() {
            return ProviderAvailability::Detecting;
        }
        let deadline = tokio::time::Instant::now() + self.timeout;
        let Some(executable) = (self.resolver)() else {
            return self.not_installed();
        };
        if has_explicit_path_separator(&executable) && !executable.exists() {
            return self.not_installed();
        }
        report_stage(ProviderAvailability::CheckingVersion);

        let mut command = tokio::process::Command::new(&executable);
        command
            .arg("--version")
            .stdin(Stdio::null())
            .kill_on_drop(true);
        let output = tokio::select! {
            biased;
            _ = cancel.cancelled() => return ProviderAvailability::Detecting,
            result = tokio::time::timeout_at(deadline, command.output()) => result,
        };

        let output = match output {
            Ok(Ok(output)) => output,
            Ok(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
                return self.not_installed();
            }
            Ok(Err(error)) => {
                return ProviderAvailability::Error {
                    exit_code: None,
                    output_tail: vec![util::redact::redact_secrets(&error.to_string())],
                };
            }
            Err(_) => {
                return ProviderAvailability::Error {
                    exit_code: None,
                    output_tail: vec!["Provider probe timed out".into()],
                };
            }
        };

        if !output.status.success() {
            return ProviderAvailability::Error {
                exit_code: output.status.code(),
                output_tail: redacted_output_tail(&output.stderr, &output.stdout),
            };
        }

        let stdout_text = String::from_utf8_lossy(&output.stdout);
        let version_source = if stdout_text.trim().is_empty() {
            String::from_utf8_lossy(&output.stderr)
        } else {
            stdout_text
        };
        let parsed_version = extract_semver(&version_source);
        if let (Some(minimum), Some(current)) = (&self.minimum_version, &parsed_version)
            && current < minimum
        {
            return ProviderAvailability::Outdated {
                current: current.to_string(),
                minimum: minimum.to_string(),
            };
        }

        let version = parsed_version
            .map(|parsed| parsed.to_string())
            .or_else(|| first_non_empty_line(&version_source));

        let Some(auth_check) = &self.auth_check else {
            return ProviderAvailability::Ready {
                version,
                account_masked: None,
            };
        };

        let auth = tokio::select! {
            biased;
            _ = cancel.cancelled() => return ProviderAvailability::Detecting,
            result = tokio::time::timeout_at(deadline, auth_check(cancel.clone())) => result,
        };
        match auth {
            Ok(LocalAuthStatus::NeedsAuth { login_command }) => {
                ProviderAvailability::NeedsAuth { login_command }
            }
            Ok(LocalAuthStatus::Authenticated { account_masked }) => ProviderAvailability::Ready {
                version,
                account_masked,
            },
            Ok(LocalAuthStatus::Unknown) => ProviderAvailability::Ready {
                version,
                account_masked: None,
            },
            Err(_) => ProviderAvailability::Error {
                exit_code: None,
                output_tail: vec!["Provider probe timed out".into()],
            },
        }
    }
}

struct ProviderEntryState {
    status: ProviderAvailability,
    skipped: bool,
    generation: u64,
    active_cancel: Option<CancellationToken>,
}

impl Default for ProviderEntryState {
    fn default() -> Self {
        Self {
            status: ProviderAvailability::Detecting,
            skipped: false,
            generation: 0,
            active_cancel: None,
        }
    }
}

#[derive(Default)]
struct RefreshSchedule {
    subscribers: usize,
    last_full_refresh: Option<Instant>,
    has_refreshed: bool,
}

pub struct ProviderStatus {
    entries: Vec<(AgentProfileId, Arc<dyn ProviderProbe>)>,
    registry: Option<Arc<AgentRegistry>>,
    changes: Option<futures::channel::mpsc::UnboundedSender<()>>,
    state: Arc<Mutex<HashMap<AgentProfileId, ProviderEntryState>>>,
    schedule: Arc<Mutex<RefreshSchedule>>,
    timeout: Duration,
}

pub struct ProviderStatusSubscription {
    schedule: Arc<Mutex<RefreshSchedule>>,
}

impl Drop for ProviderStatusSubscription {
    fn drop(&mut self) {
        let mut schedule = self
            .schedule
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        schedule.subscribers = schedule.subscribers.saturating_sub(1);
    }
}

impl ProviderStatus {
    pub fn from_registry(registry: &AgentRegistry) -> Self {
        Self::new(
            registry
                .descriptors()
                .into_iter()
                .filter_map(|descriptor| descriptor.probe.map(|probe| (descriptor.id, probe)))
                .collect(),
        )
    }

    pub fn with_registry(registry: Arc<AgentRegistry>) -> Self {
        let mut service = Self::new(Vec::new());
        service.registry = Some(registry);
        service
    }

    pub fn new(entries: Vec<(AgentProfileId, Arc<dyn ProviderProbe>)>) -> Self {
        let state = entries
            .iter()
            .map(|(id, _)| (id.clone(), ProviderEntryState::default()))
            .collect();
        Self {
            entries,
            registry: None,
            changes: None,
            state: Arc::new(Mutex::new(state)),
            schedule: Arc::new(Mutex::new(RefreshSchedule::default())),
            timeout: PROBE_TIMEOUT,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    fn entries(&self) -> Vec<(AgentProfileId, Arc<dyn ProviderProbe>)> {
        match &self.registry {
            Some(registry) => registry
                .descriptors()
                .into_iter()
                .filter_map(|descriptor| descriptor.probe.map(|probe| (descriptor.id, probe)))
                .collect(),
            None => self.entries.clone(),
        }
    }

    fn notify_changes(changes: &Option<futures::channel::mpsc::UnboundedSender<()>>) {
        if let Some(sender) = changes
            && sender.unbounded_send(()).is_err()
        {
            log::debug!("provider status listener closed");
        }
    }

    pub fn subscriber_count(&self) -> usize {
        self.schedule
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .subscribers
    }

    /// Registers an active UI subscriber (Onboarding step 4, Settings, Home). When the first
    /// subscriber attaches and no recent refresh is active, probes all providers in parallel.
    pub fn subscribe(&self) -> ProviderStatusSubscription {
        self.subscribe_at(Instant::now())
    }

    pub fn subscribe_at(&self, now: Instant) -> ProviderStatusSubscription {
        let should_refresh = {
            let mut schedule = self
                .schedule
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let was_idle = schedule.subscribers == 0;
            schedule.subscribers += 1;
            let stale = !schedule.has_refreshed
                || schedule
                    .last_full_refresh
                    .is_none_or(|last| now.saturating_duration_since(last) >= FOCUS_REFRESH_DEBOUNCE);
            if was_idle && stale {
                schedule.last_full_refresh = Some(now);
                schedule.has_refreshed = true;
                true
            } else {
                false
            }
        };
        if should_refresh {
            self.refresh_entries(None, false);
        }
        ProviderStatusSubscription {
            schedule: self.schedule.clone(),
        }
    }

    /// Re-runs all probes when the window regains focus if at least one subscriber is active and
    /// [`FOCUS_REFRESH_DEBOUNCE`] (60s) has elapsed since the previous full refresh.
    pub fn on_window_focused(&self) -> bool {
        self.on_window_focused_at(Instant::now())
    }

    pub fn on_window_focused_at(&self, now: Instant) -> bool {
        let should_refresh = {
            let mut schedule = self
                .schedule
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if schedule.subscribers == 0 {
                false
            } else if schedule
                .last_full_refresh
                .is_none_or(|last| now.saturating_duration_since(last) >= FOCUS_REFRESH_DEBOUNCE)
            {
                schedule.last_full_refresh = Some(now);
                schedule.has_refreshed = true;
                true
            } else {
                false
            }
        };
        if should_refresh {
            self.refresh_entries(None, false);
        }
        should_refresh
    }

    pub fn refresh_unprobed(&self) {
        if self.subscriber_count() == 0 {
            return;
        }
        let unprobed: Vec<AgentProfileId> = {
            let entries = self.entries();
            let state = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            entries
                .into_iter()
                .filter_map(|(id, _)| {
                    let probed = state.get(&id).is_some_and(|entry| entry.generation > 0);
                    (!probed).then_some(id)
                })
                .collect()
        };
        for id in unprobed {
            self.refresh(Some(&id));
        }
    }

    fn refresh_entries(&self, selected: Option<&AgentProfileId>, record_full_refresh: bool) {
        if selected.is_none() && record_full_refresh {
            let mut schedule = self
                .schedule
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            schedule.last_full_refresh = Some(Instant::now());
            schedule.has_refreshed = true;
        }

        for (id, probe) in self.entries() {
            if selected.is_some_and(|selected| selected != &id) {
                continue;
            }
            let cancel = CancellationToken::new();
            let generation = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                let entry = state.entry(id.clone()).or_default();
                if let Some(previous_cancel) = entry.active_cancel.take() {
                    previous_cancel.cancel();
                }
                entry.status = ProviderAvailability::Detecting;
                entry.generation += 1;
                entry.active_cancel = Some(cancel.clone());
                entry.generation
            };
            Self::notify_changes(&self.changes);

            let state = self.state.clone();
            let id_for_task = id.clone();
            let changes = self.changes.clone();
            let timeout = self.timeout;
            let failure_state = state.clone();
            let failure_id = id.clone();
            let failure_changes = changes.clone();

            let stage_state = state.clone();
            let stage_id = id.clone();
            let stage_changes = changes.clone();
            let reporter: StageReporter = Arc::new(move |stage| {
                let mut guard = stage_state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(entry) = guard.get_mut(&stage_id)
                    && entry.generation == generation
                {
                    entry.status = stage;
                    drop(guard);
                    Self::notify_changes(&stage_changes);
                }
            });

            let task = async move {
                let result = STAGE_REPORTER
                    .scope(reporter, async move {
                        match tokio::time::timeout(timeout, probe.probe(cancel.clone())).await {
                            Ok(result) => result,
                            Err(_) => {
                                cancel.cancel();
                                ProviderAvailability::Error {
                                    exit_code: None,
                                    output_tail: vec!["Provider probe timed out".into()],
                                }
                            }
                        }
                    })
                    .await;
                let mut guard = state
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if let Some(entry) = guard.get_mut(&id_for_task)
                    && entry.generation == generation
                {
                    entry.status = result;
                    entry.active_cancel = None;
                    drop(guard);
                    Self::notify_changes(&changes);
                }
            };

            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(task);
            } else {
                std::thread::spawn(move || {
                    match tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                    {
                        Ok(runtime) => runtime.block_on(task),
                        Err(error) => {
                            log::error!("failed to start provider probe runtime: {error}");
                            let mut guard = failure_state
                                .lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner);
                            if let Some(entry) = guard.get_mut(&failure_id)
                                && entry.generation == generation
                            {
                                entry.status = ProviderAvailability::Error {
                                    exit_code: None,
                                    output_tail: vec![format!(
                                        "Failed to start provider probe: {error}"
                                    )],
                                };
                                entry.active_cancel = None;
                                drop(guard);
                                Self::notify_changes(&failure_changes);
                            }
                        }
                    }
                });
            }
        }
    }
}

impl ProviderStatusSource for ProviderStatus {
    fn status(&self, id: &AgentProfileId) -> ProviderAvailability {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(id)
            .map(|entry| {
                if entry.skipped {
                    ProviderAvailability::Skipped
                } else {
                    entry.status.clone()
                }
            })
            .unwrap_or(ProviderAvailability::Detecting)
    }

    fn all(&self) -> Vec<(AgentProfileId, ProviderAvailability)> {
        self.entries()
            .into_iter()
            .map(|(id, _)| {
                let status = self.status(&id);
                (id, status)
            })
            .collect()
    }

    fn refresh(&self, selected: Option<&AgentProfileId>) {
        self.refresh_entries(selected, true);
    }

    fn skip(&self, id: &AgentProfileId, skipped: bool) {
        let mut state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = state.entry(id.clone()).or_default();
        entry.skipped = skipped;
        drop(state);
        Self::notify_changes(&self.changes);
    }
}

pub fn ready_count(source: &dyn ProviderStatusSource) -> usize {
    source
        .all()
        .into_iter()
        .filter(|(_, availability)| availability.is_ready())
        .count()
}

pub fn ready_summary(source: &dyn ProviderStatusSource) -> String {
    match ready_count(source) {
        0 => "No agents ready".into(),
        1 => "1 agent ready".into(),
        count => format!("{count} agents ready"),
    }
}

/// Returns the first ready provider in `AgentRegistry` priority order (BR-04).
pub fn default_ready_provider(source: &dyn ProviderStatusSource) -> Option<AgentProfileId> {
    source
        .all()
        .into_iter()
        .find_map(|(id, availability)| availability.is_ready().then_some(id))
}

struct GlobalProviderStatus(Arc<ProviderStatus>);

impl Global for GlobalProviderStatus {}

struct ProviderStatusPlugin(Arc<ProviderStatus>);

impl Plugin for ProviderStatusPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest::new(STATUS_PLUGIN_ID, SharedString::new_static("Provider status"))
            .provides_shared(&PROVIDER_STATUS_SERVICE)
            .with_reloadable(false)
    }

    fn activate(&self, context: &mut PluginContext<'_>, _cx: &mut App) -> anyhow::Result<()> {
        let source: Arc<dyn ProviderStatusSource> = self.0.clone();
        context.provide_shared(&PROVIDER_STATUS_SERVICE, source)?;
        Ok(())
    }
}

fn ensure_provider_status_service(cx: &mut App) -> Result<Arc<ProviderStatus>, KernelError> {
    let registry = agent_spi::ensure_agent_registry(cx);
    let kernel = moon_kernel::init(cx);
    if let Some(existing) = cx
        .try_global::<GlobalProviderStatus>()
        .map(|global| global.0.clone())
    {
        agent_spi::ensure_provider_status_changes(cx);
        return Ok(existing);
    }
    let (sender, mut receiver) = futures::channel::mpsc::unbounded();
    let mut service = ProviderStatus::with_registry(registry);
    service.changes = Some(sender);
    let service = Arc::new(service);
    let changes = agent_spi::ensure_provider_status_changes(cx);
    cx.spawn(async move |cx| {
        use futures::StreamExt as _;
        while receiver.next().await.is_some() {
            changes.update(cx, |_, cx| cx.notify());
        }
    })
    .detach();

    let registry_changes = agent_spi::ensure_agent_registry_changes(cx);
    let service_for_registry = service.clone();
    cx.observe(&registry_changes, move |_, _cx| {
        service_for_registry.refresh_unprobed();
    })
    .detach();

    cx.set_global(GlobalProviderStatus(service.clone()));
    if kernel.try_shared(&PROVIDER_STATUS_SERVICE).is_none() {
        match kernel.register(ProviderStatusPlugin(service.clone())) {
            Ok(()) | Err(KernelError::DuplicatePlugin { .. }) => {}
            Err(error) => return Err(error),
        }
        kernel.activate_plugin(&STATUS_PLUGIN_ID, cx)?;
    }
    Ok(service)
}

pub fn ensure_provider_status(cx: &mut App) -> Result<(), KernelError> {
    ensure_provider_status_service(cx)?;
    Ok(())
}

pub fn subscribe_provider_status(cx: &mut App) -> Result<ProviderStatusSubscription, KernelError> {
    let service = ensure_provider_status_service(cx)?;
    Ok(service.subscribe())
}

pub fn notify_window_focused(cx: &App) -> bool {
    cx.try_global::<GlobalProviderStatus>()
        .is_some_and(|global| global.0.on_window_focused())
}

/// Subscribes a view to provider availability updates and re-probes on window focus with a 60s
/// debounce (02b §3.2).
pub fn observe_provider_status_in<V: 'static>(
    window: &mut Window,
    cx: &mut Context<V>,
    mut on_change: impl FnMut(&mut V, &mut Context<V>) + 'static,
) -> Result<Subscription, KernelError> {
    let probe_subscription = subscribe_provider_status(cx)?;
    let changes = agent_spi::ensure_provider_status_changes(cx);
    let change_subscription = cx.observe(&changes, move |view, _, cx| {
        on_change(view, cx);
    });
    let service = cx
        .try_global::<GlobalProviderStatus>()
        .map(|global| global.0.clone());
    let focus_subscription = cx.observe_window_activation(window, move |_, window, _| {
        if window.is_window_active()
            && let Some(service) = &service
        {
            service.on_window_focused();
        }
    });
    Ok(Subscription::join(
        Subscription::join(change_subscription, focus_subscription),
        gpui::Subscription::new(move || drop(probe_subscription)),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[cfg(unix)]
    fn write_executable(path: &Path, body: &str) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, body)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
    }

    #[test]
    fn masks_emails_without_exposing_local_or_domain() {
        assert_eq!(mask_email("linh@moon.dev"), "l***@…");
        assert_eq!(mask_email("  a@b.io "), "a***@…");
        assert_eq!(mask_email("not-an-email"), "n***");
        assert_eq!(mask_email("   "), "");
        assert_eq!(mask_account("linh@moon.dev"), Some("l***@…".into()));
        assert_eq!(mask_account(" "), None);
    }

    #[test]
    fn extracts_semver_from_common_cli_outputs() {
        assert_eq!(
            extract_semver("2.1.4 (Claude Code)"),
            Some(semver::Version::new(2, 1, 4))
        );
        assert_eq!(
            extract_semver("codex-cli 0.42.0"),
            Some(semver::Version::new(0, 42, 0))
        );
        assert_eq!(
            extract_semver("v1.2.3-beta.1"),
            Some(semver::Version::parse("1.2.3-beta.1").unwrap())
        );
        assert_eq!(
            extract_semver("tool 3.4"),
            Some(semver::Version::new(3, 4, 0))
        );
        assert_eq!(extract_semver("nightly"), None);
    }

    #[tokio::test]
    async fn missing_executable_is_not_installed() {
        let probe = VersionProbe::from_path(PathBuf::from("/moon/nonexistent/provider"))
            .with_install_command("install")
            .with_guide_url("https://moon.dev/docs");
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::NotInstalled {
                install_command: Some("install".into()),
                guide_url: Some("https://moon.dev/docs".into()),
            }
        );
    }

    #[tokio::test]
    async fn resolver_returning_none_is_not_installed() {
        let probe = VersionProbe::new(|| None).with_install_command("brew install tool");
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::NotInstalled {
                install_command: Some("brew install tool".into()),
                guide_url: None,
            }
        );
    }

    #[tokio::test]
    async fn cancelled_probe_does_not_run() {
        let probe = VersionProbe::from_path(PathBuf::from("/moon/nonexistent/provider"));
        let cancel = CancellationToken::new();
        cancel.cancel();
        assert_eq!(probe.probe(cancel).await, ProviderAvailability::Detecting);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn reports_version_outdated_auth_and_command_failure() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("provider");
        write_executable(&executable, "#!/bin/sh\necho '0.9.0 (Test)'\n")?;

        let outdated_probe = VersionProbe::from_path(executable.clone())
            .with_minimum_version(semver::Version::new(1, 0, 0));
        assert_eq!(
            outdated_probe.probe(CancellationToken::new()).await,
            ProviderAvailability::Outdated {
                current: "0.9.0".into(),
                minimum: "1.0.0".into(),
            }
        );

        write_executable(&executable, "#!/bin/sh\necho '2.1.4 (Claude Code)'\n")?;
        let needs_auth_probe = VersionProbe::from_path(executable.clone())
            .with_minimum_version(semver::Version::new(1, 0, 0))
            .with_auth_check(Arc::new(|_| {
                Box::pin(async {
                    LocalAuthStatus::NeedsAuth {
                        login_command: Some("claude auth login".into()),
                    }
                })
            }));
        assert_eq!(
            needs_auth_probe.probe(CancellationToken::new()).await,
            ProviderAvailability::NeedsAuth {
                login_command: Some("claude auth login".into()),
            }
        );

        let ready_probe = VersionProbe::from_path(executable.clone())
            .with_minimum_version(semver::Version::new(1, 0, 0))
            .with_auth_check(Arc::new(|_| {
                Box::pin(async {
                    LocalAuthStatus::Authenticated {
                        account_masked: mask_account("linh@moon.dev"),
                    }
                })
            }));
        assert_eq!(
            ready_probe.probe(CancellationToken::new()).await,
            ProviderAvailability::Ready {
                version: Some("2.1.4".into()),
                account_masked: Some("l***@…".into()),
            }
        );

        write_executable(&executable, "#!/bin/sh\necho failed >&2\nexit 7\n")?;
        assert_eq!(
            ready_probe.probe(CancellationToken::new()).await,
            ProviderAvailability::Error {
                exit_code: Some(7),
                output_tail: vec!["failed".into()],
            }
        );
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn failure_output_redacts_secrets() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("provider");
        write_executable(
            &executable,
            "#!/bin/sh\necho 'Bearer secret-token' >&2\nexit 1\n",
        )?;
        let probe = VersionProbe::from_path(executable);
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::Error {
                exit_code: Some(1),
                output_tail: vec!["Bearer [REDACTED]".into()],
            }
        );
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn empty_version_is_absent() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("provider");
        write_executable(&executable, "#!/bin/sh\nexit 0\n")?;
        let probe = VersionProbe::from_path(executable);
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::Ready {
                version: None,
                account_masked: None,
            }
        );
        Ok(())
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn slow_command_times_out() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("provider");
        write_executable(&executable, "#!/bin/sh\nexec sleep 10\n")?;
        let probe = VersionProbe::from_path(executable).with_timeout(Duration::from_millis(100));
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::Error {
                exit_code: None,
                output_tail: vec!["Provider probe timed out".into()],
            }
        );
        Ok(())
    }

    #[test]
    fn provider_status_meets_spi_contract() -> anyhow::Result<()> {
        let service = ProviderStatus::new(Vec::new());
        agent_spi::contract_tests::provider_status(&service)
    }

    #[derive(Default)]
    struct ReadyProbe {
        version: Option<String>,
        account_masked: Option<String>,
    }

    #[async_trait::async_trait]
    impl ProviderProbe for ReadyProbe {
        async fn probe(&self, _: CancellationToken) -> ProviderAvailability {
            ProviderAvailability::Ready {
                version: self.version.clone(),
                account_masked: self.account_masked.clone(),
            }
        }
    }

    struct DelayedProbe {
        delay: Duration,
        result: ProviderAvailability,
    }

    #[async_trait::async_trait]
    impl ProviderProbe for DelayedProbe {
        async fn probe(&self, cancel: CancellationToken) -> ProviderAvailability {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => ProviderAvailability::Detecting,
                _ = tokio::time::sleep(self.delay) => self.result.clone(),
            }
        }
    }

    struct CountingProbe {
        calls: Arc<AtomicUsize>,
        result: ProviderAvailability,
    }

    #[async_trait::async_trait]
    impl ProviderProbe for CountingProbe {
        async fn probe(&self, _: CancellationToken) -> ProviderAvailability {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.result.clone()
        }
    }

    struct HangingProbe {
        cancelled: Arc<AtomicUsize>,
        observed_token: Arc<Mutex<Option<CancellationToken>>>,
    }

    #[async_trait::async_trait]
    impl ProviderProbe for HangingProbe {
        async fn probe(&self, cancel: CancellationToken) -> ProviderAvailability {
            *self
                .observed_token
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(cancel.clone());
            cancel.cancelled().await;
            self.cancelled.fetch_add(1, Ordering::SeqCst);
            ProviderAvailability::Detecting
        }
    }

    struct KeyStoreProbe {
        has_key: Arc<std::sync::atomic::AtomicBool>,
    }

    #[async_trait::async_trait]
    impl ProviderProbe for KeyStoreProbe {
        async fn probe(&self, _: CancellationToken) -> ProviderAvailability {
            if self.has_key.load(Ordering::SeqCst) {
                ProviderAvailability::Ready {
                    version: None,
                    account_masked: None,
                }
            } else {
                ProviderAvailability::NeedsKey
            }
        }
    }

    async fn wait_for_status(
        service: &ProviderStatus,
        id: &AgentProfileId,
        expected: impl Fn(&ProviderAvailability) -> bool,
    ) -> ProviderAvailability {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let status = service.status(id);
                if expected(&status) {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("provider status should reach expected state in time")
    }

    /// Tests every edge in the 02b §3.2 ProviderAvailability state machine:
    /// - [*] -> detecting
    /// - detecting -> not_installed -> detecting -> checking_version -> outdated
    /// - outdated -> detecting -> checking_version -> needs_auth
    /// - needs_auth -> detecting -> checking_version -> error
    /// - error -> detecting -> checking_version -> ready
    /// - detecting -> needs_key -> ready
    /// - detecting -> skipped -> detecting (and skip/undo preserving probed state)
    #[cfg(unix)]
    #[tokio::test]
    async fn covers_every_provider_availability_state_machine_edge() -> std::io::Result<()> {
        use futures::StreamExt as _;
        use std::sync::atomic::AtomicBool;

        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("fake-agent");
        let signed_in = Arc::new(AtomicBool::new(false));
        let signed_in_for_probe = signed_in.clone();
        let executable_for_probe = executable.clone();

        let cli_probe = Arc::new(
            VersionProbe::new(move || executable_for_probe.exists().then(|| executable_for_probe.clone()))
                .with_install_command("install fake-agent")
                .with_minimum_version(semver::Version::new(2, 0, 0))
                .with_auth_check(Arc::new(move |_| {
                    let signed_in = signed_in_for_probe.clone();
                    Box::pin(async move {
                        if signed_in.load(Ordering::SeqCst) {
                            LocalAuthStatus::Authenticated {
                                account_masked: mask_account("han@moon.dev"),
                            }
                        } else {
                            LocalAuthStatus::NeedsAuth {
                                login_command: Some("fake-agent login".into()),
                            }
                        }
                    })
                })),
        );

        let has_key = Arc::new(AtomicBool::new(false));
        let api_probe = Arc::new(KeyStoreProbe {
            has_key: has_key.clone(),
        });

        let cli_id = AgentProfileId::from("fake-cli");
        let api_id = AgentProfileId::from("fake-api");
        let mut service = ProviderStatus::new(vec![
            (cli_id.clone(), cli_probe),
            (api_id.clone(), api_probe),
        ]);
        let (sender, mut receiver) = futures::channel::mpsc::unbounded();
        service.changes = Some(sender);

        // Edge: [*] -> detecting
        assert_eq!(service.status(&cli_id), ProviderAvailability::Detecting);
        assert_eq!(service.status(&api_id), ProviderAvailability::Detecting);

        // Edge: detecting -> skipped -> detecting
        service.skip(&cli_id, true);
        assert_eq!(service.status(&cli_id), ProviderAvailability::Skipped);
        assert_eq!(receiver.next().await, Some(()));
        service.skip(&cli_id, false);
        assert_eq!(service.status(&cli_id), ProviderAvailability::Detecting);
        assert_eq!(receiver.next().await, Some(()));

        // Edge: detecting -> not_installed (never enters checking_version)
        service.refresh(Some(&cli_id));
        let mut observed = Vec::new();
        while let Some(()) = receiver.next().await {
            let status = service.status(&cli_id);
            observed.push(status.clone());
            if matches!(status, ProviderAvailability::NotInstalled { .. }) {
                break;
            }
        }
        assert_eq!(
            observed,
            vec![
                ProviderAvailability::Detecting,
                ProviderAvailability::NotInstalled {
                    install_command: Some("install fake-agent".into()),
                    guide_url: None,
                },
            ]
        );

        // Edge: not_installed -> detecting -> checking_version -> outdated
        write_executable(&executable, "#!/bin/sh\necho 1.5.0\n")?;
        service.refresh(Some(&cli_id));
        observed.clear();
        while let Some(()) = receiver.next().await {
            let status = service.status(&cli_id);
            observed.push(status.clone());
            if matches!(status, ProviderAvailability::Outdated { .. }) {
                break;
            }
        }
        assert_eq!(
            observed,
            vec![
                ProviderAvailability::Detecting,
                ProviderAvailability::CheckingVersion,
                ProviderAvailability::Outdated {
                    current: "1.5.0".into(),
                    minimum: "2.0.0".into(),
                },
            ]
        );

        // Edge: outdated -> detecting -> checking_version -> needs_auth
        write_executable(&executable, "#!/bin/sh\necho 2.1.0\n")?;
        service.refresh(Some(&cli_id));
        observed.clear();
        while let Some(()) = receiver.next().await {
            let status = service.status(&cli_id);
            observed.push(status.clone());
            if matches!(status, ProviderAvailability::NeedsAuth { .. }) {
                break;
            }
        }
        assert_eq!(
            observed,
            vec![
                ProviderAvailability::Detecting,
                ProviderAvailability::CheckingVersion,
                ProviderAvailability::NeedsAuth {
                    login_command: Some("fake-agent login".into()),
                },
            ]
        );

        // Edge: needs_auth -> detecting -> checking_version -> error
        write_executable(&executable, "#!/bin/sh\necho broken >&2\nexit 2\n")?;
        service.refresh(Some(&cli_id));
        observed.clear();
        while let Some(()) = receiver.next().await {
            let status = service.status(&cli_id);
            observed.push(status.clone());
            if matches!(status, ProviderAvailability::Error { .. }) {
                break;
            }
        }
        assert_eq!(
            observed,
            vec![
                ProviderAvailability::Detecting,
                ProviderAvailability::CheckingVersion,
                ProviderAvailability::Error {
                    exit_code: Some(2),
                    output_tail: vec!["broken".into()],
                },
            ]
        );

        // Edge: error -> detecting -> checking_version -> ready
        write_executable(&executable, "#!/bin/sh\necho 2.1.4\n")?;
        signed_in.store(true, Ordering::SeqCst);
        service.refresh(Some(&cli_id));
        observed.clear();
        while let Some(()) = receiver.next().await {
            let status = service.status(&cli_id);
            observed.push(status.clone());
            if status.is_ready() {
                break;
            }
        }
        assert_eq!(
            observed,
            vec![
                ProviderAvailability::Detecting,
                ProviderAvailability::CheckingVersion,
                ProviderAvailability::Ready {
                    version: Some("2.1.4".into()),
                    account_masked: Some("h***@…".into()),
                },
            ]
        );

        // Edge: detecting -> needs_key -> ready (never enters checking_version)
        service.refresh(Some(&api_id));
        assert_eq!(
            wait_for_status(&service, &api_id, |status| *status == ProviderAvailability::NeedsKey)
                .await,
            ProviderAvailability::NeedsKey
        );
        has_key.store(true, Ordering::SeqCst);
        service.refresh(Some(&api_id));
        assert!(wait_for_status(&service, &api_id, ProviderAvailability::is_ready).await.is_ready());
        Ok(())
    }

    #[tokio::test]
    async fn subscribers_and_window_focus_debounce_control_probing() {
        let calls = Arc::new(AtomicUsize::new(0));
        let id = AgentProfileId::from("claude-code");
        let service = ProviderStatus::new(vec![(
            id.clone(),
            Arc::new(CountingProbe {
                calls: calls.clone(),
                result: ProviderAvailability::Ready {
                    version: Some("2.1.4".into()),
                    account_masked: None,
                },
            }),
        )]);

        let start = Instant::now();
        // No subscribers -> focus does not probe.
        assert!(!service.on_window_focused_at(start));
        assert_eq!(calls.load(Ordering::SeqCst), 0);

        // First subscriber triggers parallel probe.
        let first_subscription = service.subscribe_at(start);
        wait_for_status(&service, &id, ProviderAvailability::is_ready).await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Second subscriber does not trigger a duplicate probe.
        let second_subscription = service.subscribe_at(start + Duration::from_secs(5));
        tokio::task::yield_now().await;
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Focus within 60s is debounced.
        assert!(!service.on_window_focused_at(start + Duration::from_secs(59)));
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        // Focus at >= 60s re-probes.
        assert!(service.on_window_focused_at(start + Duration::from_secs(60)));
        tokio::time::timeout(Duration::from_secs(1), async {
            while calls.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("focus after 60s debounce should re-probe");

        // Dropping all subscribers stops focus refreshes.
        drop(first_subscription);
        drop(second_subscription);
        assert_eq!(service.subscriber_count(), 0);
        assert!(!service.on_window_focused_at(start + Duration::from_secs(180)));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn superseded_refresh_cancels_previous_probe() {
        let cancelled = Arc::new(AtomicUsize::new(0));
        let id = AgentProfileId::from("slow");
        let service = ProviderStatus::new(vec![(
            id.clone(),
            Arc::new(HangingProbe {
                cancelled: cancelled.clone(),
                observed_token: Arc::new(Mutex::new(None)),
            }),
        )]);

        service.refresh(Some(&id));
        tokio::task::yield_now().await;
        service.refresh(Some(&id));
        tokio::time::timeout(Duration::from_secs(1), async {
            while cancelled.load(Ordering::SeqCst) == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("superseded refresh should cancel in-flight probe");
    }

    #[tokio::test]
    async fn two_providers_become_ready_in_parallel_within_three_seconds() {
        let started = Instant::now();
        let service = ProviderStatus::new(vec![
            (
                AgentProfileId::from("claude-code"),
                Arc::new(DelayedProbe {
                    delay: Duration::from_millis(200),
                    result: ProviderAvailability::Ready {
                        version: Some("2.1.4".into()),
                        account_masked: Some("l***@…".into()),
                    },
                }),
            ),
            (
                AgentProfileId::from("codex"),
                Arc::new(DelayedProbe {
                    delay: Duration::from_millis(200),
                    result: ProviderAvailability::Ready {
                        version: Some("0.42.0".into()),
                        account_masked: Some("c***@…".into()),
                    },
                }),
            ),
        ]);
        service.refresh(None);
        tokio::time::timeout(PROBE_TIMEOUT, async {
            loop {
                if ready_count(&service) == 2 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("both providers should become ready within three seconds");
        assert!(started.elapsed() < PROBE_TIMEOUT);
        assert_eq!(ready_summary(&service), "2 agents ready");
        assert_eq!(
            default_ready_provider(&service),
            Some(AgentProfileId::from("claude-code"))
        );
    }

    #[test]
    fn refresh_works_without_a_tokio_runtime() {
        let id = AgentProfileId::from("standalone");
        let service = ProviderStatus::new(vec![(id.clone(), Arc::new(ReadyProbe::default()))]);
        service.refresh(None);
        let deadline = Instant::now() + PROBE_TIMEOUT;
        while !service.status(&id).is_ready() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(service.status(&id).is_ready());
    }

    #[test]
    fn registry_entries_include_only_descriptors_with_probes_in_priority_order() {
        let registry = AgentRegistry::new();
        let descriptor = |id: &'static str, priority: i32| {
            agent_spi::HarnessDescriptor::new(id, id, move || {
                Arc::new(crate::profiles::UnavailableHarness(AgentProfileId::from(id)))
            })
            .with_priority(priority)
        };
        registry.insert(
            descriptor("codex", agent_spi::provider_priority::CODEX)
                .with_probe(Arc::new(ReadyProbe::default())),
        );
        registry.insert(
            descriptor("claude-code", agent_spi::provider_priority::CLAUDE_CODE)
                .with_probe(Arc::new(ReadyProbe::default())),
        );
        registry.insert(descriptor("without-probe", 1));
        let service = ProviderStatus::from_registry(&registry);
        assert_eq!(
            service.all(),
            vec![
                (
                    AgentProfileId::from("claude-code"),
                    ProviderAvailability::Detecting,
                ),
                (AgentProfileId::from("codex"), ProviderAvailability::Detecting),
            ]
        );
    }

    #[tokio::test]
    async fn refresh_notifies_when_detecting_and_ready() {
        use futures::StreamExt as _;
        let id = AgentProfileId::from("claude-code");
        let mut service = ProviderStatus::new(vec![(id.clone(), Arc::new(ReadyProbe::default()))]);
        let (sender, mut receiver) = futures::channel::mpsc::unbounded();
        service.changes = Some(sender);
        service.refresh(None);
        assert_eq!(receiver.next().await, Some(()));
        assert_eq!(receiver.next().await, Some(()));
        assert!(service.status(&id).is_ready());
    }

    #[tokio::test]
    async fn selected_refresh_leaves_other_provider_unchanged() {
        let first = AgentProfileId::from("first");
        let second = AgentProfileId::from("second");
        let service = ProviderStatus::new(vec![
            (first.clone(), Arc::new(ReadyProbe::default())),
            (second.clone(), Arc::new(ReadyProbe::default())),
        ]);
        service.refresh(Some(&first));
        wait_for_status(&service, &first, ProviderAvailability::is_ready).await;
        assert_eq!(service.status(&second), ProviderAvailability::Detecting);
    }

    #[test]
    fn registry_changes_are_visible() {
        let registry = Arc::new(AgentRegistry::new());
        let service = ProviderStatus::with_registry(registry.clone());
        let descriptor = agent_spi::HarnessDescriptor::new("dynamic", "Dynamic", || {
            Arc::new(crate::profiles::UnavailableHarness(AgentProfileId::from(
                "dynamic",
            )))
        })
        .with_probe(Arc::new(ReadyProbe::default()));
        registry.insert(descriptor);
        assert_eq!(service.all().len(), 1);
        registry.remove(&AgentProfileId::from("dynamic"));
        assert!(service.all().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn service_times_out_a_hanging_probe() {
        let cancelled = Arc::new(AtomicUsize::new(0));
        let observed_token = Arc::new(Mutex::new(None));
        let id = AgentProfileId::from("hanging");
        let service = ProviderStatus::new(vec![(
            id.clone(),
            Arc::new(HangingProbe {
                cancelled,
                observed_token: observed_token.clone(),
            }),
        )]);
        service.refresh(None);
        tokio::task::yield_now().await;
        tokio::time::advance(PROBE_TIMEOUT).await;
        tokio::task::yield_now().await;
        assert!(matches!(
            service.status(&id),
            ProviderAvailability::Error { .. }
        ));
        assert!(
            observed_token
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
        );
    }

    #[tokio::test]
    async fn refresh_and_skip_preserve_probe_result() {
        let id = AgentProfileId::from("claude-code");
        let service = ProviderStatus::new(vec![(id.clone(), Arc::new(ReadyProbe::default()))]);
        assert_eq!(service.status(&id), ProviderAvailability::Detecting);
        service.skip(&id, true);
        service.refresh(None);
        tokio::task::yield_now().await;
        assert_eq!(service.status(&id), ProviderAvailability::Skipped);
        service.skip(&id, false);
        assert!(wait_for_status(&service, &id, ProviderAvailability::is_ready).await.is_ready());
    }

    /// AC-01.1: Given Claude Code and Codex are installed and signed in (fake probes completing in
    /// 200ms), when onboarding step 4 subscribes to provider status, both rows transition to Ready
    /// within <= 3s, observers are notified via `ProviderStatusChanges`, and the summary reports
    /// "2 agents ready" with Claude Code as the BR-04 default agent.
    #[gpui::test]
    async fn ac_01_1_onboarding_step_4_fake_probes_report_two_agents_ready(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.executor().allow_parking();
        let notifications = Arc::new(AtomicUsize::new(0));
        let notifications_for_observer = notifications.clone();

        let (source, _subscription, _observer) = cx.update(|cx| {
            let registry = agent_spi::ensure_agent_registry(cx);
            let register = |id: &'static str, priority: i32, probe: Arc<dyn ProviderProbe>| {
                registry.insert(
                    agent_spi::HarnessDescriptor::new(id, id, move || {
                        Arc::new(crate::profiles::UnavailableHarness(AgentProfileId::from(id)))
                    })
                    .with_priority(priority)
                    .with_probe(probe),
                );
            };
            register(
                "claude-code",
                agent_spi::provider_priority::CLAUDE_CODE,
                Arc::new(DelayedProbe {
                    delay: Duration::from_millis(200),
                    result: ProviderAvailability::Ready {
                        version: Some("2.1.4".into()),
                        account_masked: mask_account("linh@moon.dev"),
                    },
                }),
            );
            register(
                "codex",
                agent_spi::provider_priority::CODEX,
                Arc::new(DelayedProbe {
                    delay: Duration::from_millis(200),
                    result: ProviderAvailability::Ready {
                        version: Some("0.42.0".into()),
                        account_masked: mask_account("codex@moon.dev"),
                    },
                }),
            );
            register(
                "antigravity",
                agent_spi::provider_priority::ANTIGRAVITY,
                Arc::new(DelayedProbe {
                    delay: Duration::from_millis(50),
                    result: ProviderAvailability::NotInstalled {
                        install_command: None,
                        guide_url: None,
                    },
                }),
            );
            register(
                "dsh-native",
                agent_spi::provider_priority::DEEPSEEK,
                Arc::new(DelayedProbe {
                    delay: Duration::from_millis(50),
                    result: ProviderAvailability::NeedsKey,
                }),
            );

            ensure_provider_status(cx).expect("register provider status service");
            let source = agent_spi::provider_status(cx).expect("provider status service active");
            let changes =
                agent_spi::provider_status_changes(cx).expect("provider status changes entity");
            let observer = cx.observe(&changes, move |_, _cx| {
                notifications_for_observer.fetch_add(1, Ordering::SeqCst);
            });
            // Non-blocking initial state before subscribing (BR-01 / S2).
            assert_eq!(
                source.status(&AgentProfileId::from("claude-code")),
                ProviderAvailability::Detecting
            );
            assert_eq!(
                source.status(&AgentProfileId::from("codex")),
                ProviderAvailability::Detecting
            );

            // Entering onboarding step 4 subscribes and kicks off parallel probes.
            let subscription = subscribe_provider_status(cx).expect("subscribe to provider status");
            (source, subscription, observer)
        });

        let started = Instant::now();
        let deadline = started + PROBE_TIMEOUT;
        while Instant::now() < deadline {
            cx.run_until_parked();
            if ready_count(source.as_ref()) == 2
                && source.status(&AgentProfileId::from("antigravity"))
                    == (ProviderAvailability::NotInstalled {
                        install_command: None,
                        guide_url: None,
                    })
                && source.status(&AgentProfileId::from("dsh-native"))
                    == ProviderAvailability::NeedsKey
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        cx.run_until_parked();

        assert!(
            started.elapsed() <= PROBE_TIMEOUT,
            "AC-01.1 requires ready within 3s, took {:?}",
            started.elapsed()
        );
        assert_eq!(
            source.status(&AgentProfileId::from("claude-code")),
            ProviderAvailability::Ready {
                version: Some("2.1.4".into()),
                account_masked: Some("l***@…".into()),
            }
        );
        assert_eq!(
            source.status(&AgentProfileId::from("codex")),
            ProviderAvailability::Ready {
                version: Some("0.42.0".into()),
                account_masked: Some("c***@…".into()),
            }
        );
        assert_eq!(ready_summary(source.as_ref()), "2 agents ready");
        assert_eq!(
            default_ready_provider(source.as_ref()),
            Some(AgentProfileId::from("claude-code"))
        );
        assert!(
            notifications.load(Ordering::SeqCst) >= 2,
            "ProviderStatusChanges should notify UI observers"
        );
    }
}
