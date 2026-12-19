use anyhow::{Context as _, Result};
use client::Client;
use db::kvp::KeyValueStore;
use futures_lite::StreamExt;
use gpui::{
    App, AppContext as _, AsyncApp, BackgroundExecutor, Context, Entity, EventEmitter, Global,
    PromptButton, Task, TaskExt, Window, actions,
};
use http_client::{HttpClient, HttpClientWithUrl};
use paths::remote_servers_dir;
use release_channel::ReleaseChannel;
use semver::Version;
use serde::{Deserialize, Serialize};
use settings::{RegisterSetting, Settings, SettingsStore};
use sha2::{Digest, Sha256};
use smol::fs::File;
use smol::{
    fs,
    io::{AsyncReadExt, AsyncWriteExt},
};
use std::mem;
use std::{
    env::{
        self,
        consts::{ARCH, OS},
    },
    ffi::OsStr,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};
use util::ResultExt as _;
use util::command::new_command;
use workspace::Workspace;

pub const MOON_UPDATE_PUBLIC_KEY: &str = include_str!("../moon_update.pub");
const MAX_SIGNATURE_BYTES: usize = 64 * 1024;

const SHOULD_SHOW_UPDATE_NOTIFICATION_KEY: &str = "auto-updater-should-show-updated-notification";

#[derive(Debug)]
struct MissingDependencyError(String);

impl std::fmt::Display for MissingDependencyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl std::error::Error for MissingDependencyError {}
const POLL_INTERVAL: Duration = Duration::from_secs(12 * 60 * 60);
const REMOTE_SERVER_CACHE_LIMIT: usize = 5;
/// Cross-process guard so that two running instances (for example with
/// different `--user-data-dir`s) never download or install an update at the
/// same time. The OS releases the lock when the process exits, however it exits.
struct UpdateLock {
    _file: std::fs::File,
}

impl UpdateLock {
    fn path() -> PathBuf {
        #[cfg(test)]
        let path =
            std::env::temp_dir().join(format!("moon-auto-update-{}.lock", std::process::id()));
        #[cfg(not(test))]
        let path = paths::temp_dir().join("moon-auto-update.lock");
        path
    }

    fn try_acquire() -> Result<Self> {
        let path = Self::path();
        let file = std::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(&path)
            .with_context(|| format!("opening update lock at {path:?}"))?;
        match file.try_lock() {
            Ok(()) => Ok(Self { _file: file }),
            Err(std::fs::TryLockError::WouldBlock) => {
                anyhow::bail!("another Moon instance is already checking for updates")
            }
            Err(std::fs::TryLockError::Error(error)) => {
                Err(error).with_context(|| format!("locking update lock at {path:?}"))
            }
        }
    }
}

fn verify_digest(hasher: Sha256, expected_digest: Option<&str>, url: &str) -> Result<()> {
    let expected_digest =
        expected_digest.with_context(|| format!("no SHA-256 digest published for {url}"))?;
    let actual_digest = format!("{:x}", hasher.finalize());
    anyhow::ensure!(
        actual_digest.eq_ignore_ascii_case(expected_digest),
        "download from {url} failed SHA-256 verification: expected {expected_digest}, got {actual_digest}"
    );
    Ok(())
}

fn parse_update_public_key(raw: &str) -> Result<minisign_verify::PublicKey> {
    let trimmed = raw.trim();
    let has_key_material = trimmed.lines().any(|line| {
        let line = line.trim();
        !line.is_empty() && !line.starts_with('#')
    });
    anyhow::ensure!(
        has_key_material,
        "Moon update signing public key is not configured (run script/release-key and rebuild)"
    );

    if let Ok(key) = minisign_verify::PublicKey::decode(trimmed) {
        return Ok(key);
    }
    if !trimmed.contains('\n')
        && let Ok(key) = minisign_verify::PublicKey::from_base64(trimmed)
    {
        return Ok(key);
    }
    anyhow::bail!("invalid Moon update signing public key")
}

fn embedded_update_public_key() -> Result<minisign_verify::PublicKey> {
    if let Some(raw) = option_env!("MOON_UPDATE_PUBLIC_KEY")
        && !raw.trim().is_empty()
    {
        return parse_update_public_key(raw);
    }
    parse_update_public_key(MOON_UPDATE_PUBLIC_KEY)
}

fn format_minisign_error(
    error: minisign_verify::Error,
    asset_url: &str,
    signature_url: &str,
) -> anyhow::Error {
    match error {
        minisign_verify::Error::UnexpectedKeyId => anyhow::anyhow!(
            "update signature from {signature_url} does not match Moon's embedded signing key"
        ),
        minisign_verify::Error::InvalidSignature => {
            anyhow::anyhow!("update from {asset_url} failed minisign signature verification")
        }
        minisign_verify::Error::UnsupportedLegacyMode => anyhow::anyhow!(
            "update signature from {signature_url} uses unsupported legacy minisign format; pre-hashed Ed25519 is required"
        ),
        other => anyhow::anyhow!(
            "update from {asset_url} failed minisign signature verification ({signature_url}): {other}"
        ),
    }
}

async fn fetch_release_signature(
    signature_url: Option<&str>,
    asset_url: &str,
    client: &HttpClientWithUrl,
) -> Result<minisign_verify::Signature> {
    let signature_url = signature_url.with_context(|| {
        format!("missing minisign signature file (.minisig) for update {asset_url}")
    })?;
    let mut response = client.get(signature_url, Default::default(), true).await?;
    anyhow::ensure!(
        response.status().is_success(),
        "failed to download update signature from {signature_url}: {:?}",
        response.status()
    );
    let mut body = Vec::new();
    let mut chunk = [0u8; 4096];
    let response_body = response.body_mut();
    loop {
        let bytes_read = response_body.read(&mut chunk).await?;
        if bytes_read == 0 {
            break;
        }
        anyhow::ensure!(
            body.len().saturating_add(bytes_read) <= MAX_SIGNATURE_BYTES,
            "update signature from {signature_url} exceeds maximum allowed size"
        );
        body.extend_from_slice(&chunk[..bytes_read]);
    }
    let text = std::str::from_utf8(&body)
        .with_context(|| format!("update signature from {signature_url} is not valid UTF-8"))?;
    minisign_verify::Signature::decode(text)
        .map_err(|error| anyhow::anyhow!("invalid minisign signature at {signature_url}: {error}"))
}

#[cfg(target_os = "linux")]
fn linux_rsync_install_hint() -> &'static str {
    let os_release = match std::fs::read_to_string("/etc/os-release") {
        Ok(os_release) => os_release,
        Err(_) => return "Please install rsync using your package manager",
    };

    let mut distribution_ids = Vec::new();
    for line in os_release.lines() {
        let trimmed = line.trim();
        if let Some(value) = trimmed.strip_prefix("ID=") {
            distribution_ids.push(value.trim_matches('"').to_ascii_lowercase());
        } else if let Some(value) = trimmed.strip_prefix("ID_LIKE=") {
            for id in value.trim_matches('"').split_whitespace() {
                distribution_ids.push(id.to_ascii_lowercase());
            }
        }
    }

    let package_manager_hint = if distribution_ids
        .iter()
        .any(|distribution_id| distribution_id == "arch")
    {
        Some("Install it with: sudo pacman -S rsync")
    } else if distribution_ids
        .iter()
        .any(|distribution_id| distribution_id == "debian" || distribution_id == "ubuntu")
    {
        Some("Install it with: sudo apt install rsync")
    } else if distribution_ids.iter().any(|distribution_id| {
        distribution_id == "fedora"
            || distribution_id == "rhel"
            || distribution_id == "centos"
            || distribution_id == "rocky"
            || distribution_id == "almalinux"
    }) {
        Some("Install it with: sudo dnf install rsync")
    } else if distribution_ids
        .iter()
        .any(|distribution_id| distribution_id == "nixos")
    {
        Some("Install pkgs.rsync from nixpkgs")
    } else {
        None
    };

    package_manager_hint.unwrap_or("Please install rsync using your package manager")
}

actions!(
    auto_update,
    [
        /// Checks for available updates.
        Check,
        /// Dismisses the update error message.
        DismissMessage,
        /// Opens the release notes for the current version in a browser.
        ViewReleaseNotes,
    ]
);

#[derive(Clone, Debug)]
pub enum AutoUpdateStatus {
    Idle,
    Checking,
    Downloading {
        version: Version,
        /// Download progress as a fraction in the range `0.0..=1.0`, or `None`
        /// when the total download size is not yet known.
        progress: Option<f32>,
    },
    Installing {
        version: Version,
    },
    Updated {
        version: Version,
    },
    Errored {
        error: Arc<anyhow::Error>,
    },
}

impl PartialEq for AutoUpdateStatus {
    // `progress` is deliberately not compared: two `Downloading` statuses for
    // the same version are equal regardless of how far the download is.
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (AutoUpdateStatus::Idle, AutoUpdateStatus::Idle) => true,
            (AutoUpdateStatus::Checking, AutoUpdateStatus::Checking) => true,
            (
                AutoUpdateStatus::Downloading { version: v1, .. },
                AutoUpdateStatus::Downloading { version: v2, .. },
            ) => v1 == v2,
            (
                AutoUpdateStatus::Installing { version: v1 },
                AutoUpdateStatus::Installing { version: v2 },
            ) => v1 == v2,
            (
                AutoUpdateStatus::Updated { version: v1 },
                AutoUpdateStatus::Updated { version: v2 },
            ) => v1 == v2,
            (AutoUpdateStatus::Errored { error: e1 }, AutoUpdateStatus::Errored { error: e2 }) => {
                e1.to_string() == e2.to_string()
            }
            _ => false,
        }
    }
}

impl AutoUpdateStatus {
    pub fn is_updated(&self) -> bool {
        matches!(self, Self::Updated { .. })
    }
}

pub struct AutoUpdater {
    status: AutoUpdateStatus,
    current_version: Version,
    client: Arc<Client>,
    pending_poll: Option<Task<Option<()>>>,
    quit_subscription: Option<gpui::Subscription>,
    update_check_type: UpdateCheckType,
    _wake_subscription: gpui::Subscription,
    dismissed_status: Option<AutoUpdateStatus>,
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct ReleaseAsset {
    pub version: String,
    pub url: String,
    /// Hex SHA-256 of the asset, when the release publishes one.
    pub digest: Option<String>,
    /// Download URL of the `<asset>.minisig` signature file, when published.
    pub signature_url: Option<String>,
}

const GITHUB_RELEASES_API_URL: &str = "https://api.github.com/repos/handonn2000/moon/releases";

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    assets: Vec<GitHubReleaseAsset>,
}

#[derive(Deserialize)]
struct GitHubReleaseAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

fn github_asset_name(asset: &str, os: &str, arch: &str) -> Result<String> {
    match (asset, os) {
        ("zed", "macos") => Ok(format!("Moon-{arch}.dmg")),
        ("zed", "linux") => Ok(format!("moon-linux-{arch}.tar.gz")),
        ("zed", "windows") => Ok(format!("Moon-{arch}.exe")),
        ("moon-remote-server", _) => Ok(format!("moon-remote-server-{os}-{arch}.gz")),
        _ => anyhow::bail!("no release asset for {asset} on {os}"),
    }
}

struct MacOsUnmounter<'a> {
    mount_path: PathBuf,
    background_executor: &'a BackgroundExecutor,
}

impl MacOsUnmounter<'_> {
    /// Unmounts the disk image and waits for completion. This must happen
    /// before the `InstallerDir` is dropped: deleting the temp dir while the
    /// image is still mounted inside it fails silently and leaks the
    /// directory (and the downloaded DMG) in the system temp dir.
    async fn unmount(mut self) {
        let mount_path = mem::take(&mut self.mount_path);
        unmount_disk_image(&mount_path).await;
    }
}

impl Drop for MacOsUnmounter<'_> {
    fn drop(&mut self) {
        let mount_path = mem::take(&mut self.mount_path);
        // Safety net for early exits and cancellation; the happy path calls
        // `unmount`, which leaves the path empty.
        if mount_path.as_os_str().is_empty() {
            return;
        }
        self.background_executor
            .spawn(async move { unmount_disk_image(&mount_path).await })
            .detach();
    }
}

async fn unmount_disk_image(mount_path: &Path) {
    let unmount_output = new_command("hdiutil")
        .args(["detach", "-force"])
        .arg(mount_path)
        .output()
        .await;
    match unmount_output {
        Ok(output) if output.status.success() => {
            log::info!("Successfully unmounted the disk image");
        }
        Ok(output) => {
            log::error!(
                "Failed to unmount disk image: {:?}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        Err(error) => {
            log::error!("Error while trying to unmount disk image: {:?}", error);
        }
    }
}

#[derive(Clone, Copy, Debug, RegisterSetting)]
struct AutoUpdateSetting(bool);

/// Whether or not to automatically check for updates.
///
/// Default: true
impl Settings for AutoUpdateSetting {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        Self(content.auto_update.unwrap())
    }
}

/// Emitted when a check the user started finds no newer release, so the UI can
/// confirm the check ran instead of staying silent.
#[derive(Clone, Debug, PartialEq)]
pub enum AutoUpdateEvent {
    UpToDate { version: Version },
}

impl EventEmitter<AutoUpdateEvent> for AutoUpdater {}

#[derive(Default)]
struct GlobalAutoUpdate(Option<Entity<AutoUpdater>>);

impl Global for GlobalAutoUpdate {}

pub fn init(client: Arc<Client>, cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _window, _cx| {
        workspace.register_action(|_, action, window, cx| check(action, window, cx));

        workspace.register_action(|_, action, _, cx| {
            view_release_notes(action, cx);
        });
    })
    .detach();

    let version = release_channel::AppVersion::global(cx);
    let auto_updater = cx.new(|cx| {
        let updater = AutoUpdater::new(version, client, cx);

        let poll_for_updates = ReleaseChannel::try_global(cx)
            .map(|channel| channel.poll_for_updates())
            .unwrap_or(false);

        if option_env!("ZED_UPDATE_EXPLANATION").is_none()
            && env::var("ZED_UPDATE_EXPLANATION").is_err()
            && poll_for_updates
        {
            let mut update_subscription = AutoUpdateSetting::get_global(cx)
                .0
                .then(|| updater.start_polling(cx));

            cx.observe_global::<SettingsStore>(move |updater: &mut AutoUpdater, cx| {
                if AutoUpdateSetting::get_global(cx).0 {
                    if update_subscription.is_none() {
                        update_subscription = Some(updater.start_polling(cx))
                    }
                } else {
                    update_subscription.take();
                }
            })
            .detach();
        }

        updater
    });
    cx.set_global(GlobalAutoUpdate(Some(auto_updater)));
}

pub fn check(_: &Check, window: &mut Window, cx: &mut App) {
    if let Some(message) = option_env!("ZED_UPDATE_EXPLANATION")
        .map(ToOwned::to_owned)
        .or_else(|| env::var("ZED_UPDATE_EXPLANATION").ok())
    {
        drop(window.prompt(
            gpui::PromptLevel::Info,
            &ui_text::text!("Moon was installed via a package manager."),
            Some(&message),
            &[PromptButton::ok(ui_text::text!("OK"))],
            cx,
        ));
        return;
    }

    if !ReleaseChannel::try_global(cx)
        .map(|channel| channel.poll_for_updates())
        .unwrap_or(false)
    {
        return;
    }

    if let Some(updater) = AutoUpdater::get(cx) {
        updater.update(cx, |updater, cx| updater.poll(UpdateCheckType::Manual, cx));
    } else {
        drop(window.prompt(
            gpui::PromptLevel::Info,
            &ui_text::text!("Could not check for updates"),
            Some(&ui_text::text!(
                "Auto-updates disabled for non-bundled app."
            )),
            &[PromptButton::ok(ui_text::text!("OK"))],
            cx,
        ));
    }
}

pub fn release_notes_url(cx: &mut App) -> Option<String> {
    let release_channel = ReleaseChannel::try_global(cx)?;
    let url = match release_channel {
        ReleaseChannel::Stable => {
            let auto_updater = AutoUpdater::get(cx)?;
            let auto_updater = auto_updater.read(cx);
            let mut current_version = auto_updater.current_version.clone();
            current_version.pre = semver::Prerelease::EMPTY;
            current_version.build = semver::BuildMetadata::EMPTY;
            format!("https://github.com/handonn2000/moon/releases/tag/v{current_version}")
        }
        ReleaseChannel::Dev => "https://github.com/handonn2000/moon/commits/main/".to_string(),
    };
    Some(url)
}

pub fn view_release_notes(_: &ViewReleaseNotes, cx: &mut App) -> Option<()> {
    let url = release_notes_url(cx)?;
    cx.open_url(&url);
    None
}

#[cfg(any(test, not(target_os = "windows")))]
const INSTALLER_DIR_PREFIX: &str = "moon-auto-update";

#[cfg(any(test, not(target_os = "windows")))]
struct InstallerDir(tempfile::TempDir);

#[cfg(any(test, not(target_os = "windows")))]
impl InstallerDir {
    async fn new() -> Result<Self> {
        Ok(Self(
            tempfile::Builder::new()
                .prefix(INSTALLER_DIR_PREFIX)
                .tempdir()?,
        ))
    }

    fn path(&self) -> &Path {
        self.0.path()
    }
}

#[cfg(all(not(test), target_os = "windows"))]
struct InstallerDir(PathBuf);

#[cfg(all(not(test), target_os = "windows"))]
impl InstallerDir {
    async fn new() -> Result<Self> {
        let installer_dir = std::env::current_exe()?
            .parent()
            .context("No parent dir for Moon.exe")?
            .join("updates");
        if smol::fs::metadata(&installer_dir).await.is_ok() {
            smol::fs::remove_dir_all(&installer_dir).await?;
        }
        smol::fs::create_dir(&installer_dir).await?;
        Ok(Self(installer_dir))
    }

    fn path(&self) -> &Path {
        self.0.as_path()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UpdateCheckType {
    Automatic,
    Manual,
}

impl UpdateCheckType {
    pub fn is_manual(self) -> bool {
        self == Self::Manual
    }
}

impl AutoUpdater {
    pub fn get(cx: &mut App) -> Option<Entity<Self>> {
        cx.default_global::<GlobalAutoUpdate>().0.clone()
    }

    fn new(current_version: Version, client: Arc<Client>, cx: &mut Context<Self>) -> Self {
        // On windows, executable files cannot be overwritten while they are
        // running, so we must wait to overwrite the application until quitting
        // or restarting. When quitting the app, we spawn the auto update helper
        // to finish the auto update process after Zed exits. When restarting
        // the app after an update, we use `set_restart_path` to run the auto
        // update helper instead of the app, so that it can overwrite the app
        // and then spawn the new binary.
        #[cfg(all(not(test), target_os = "windows"))]
        let quit_subscription = Some(cx.on_app_quit(|_, _| finalize_auto_update_on_quit()));
        #[cfg(any(test, not(target_os = "windows")))]
        let quit_subscription = None;

        cx.on_app_restart(|this, _| {
            this.quit_subscription.take();
        })
        .detach();

        // A download or check that was in flight when the machine went to sleep
        // is almost certainly riding a TCP connection that silently died during
        // suspend, so it would otherwise appear to stall indefinitely.
        let wake_subscription = cx.on_system_wake({
            let this = cx.entity().downgrade();
            move |cx| {
                this.update(cx, |this, cx| this.restart_after_wake(cx)).ok();
            }
        });

        Self {
            status: AutoUpdateStatus::Idle,
            current_version,
            client,
            pending_poll: None,
            quit_subscription,
            update_check_type: UpdateCheckType::Automatic,
            _wake_subscription: wake_subscription,
            dismissed_status: None,
        }
    }

    fn restart_after_wake(&mut self, cx: &mut Context<Self>) {
        // Only network phases can be safely restarted. `Installing` is a local
        // operation (mounting a dmg, rsync, etc.) that must not be interrupted.
        if !matches!(
            self.status,
            AutoUpdateStatus::Checking | AutoUpdateStatus::Downloading { .. }
        ) {
            return;
        }

        let check_type = self.update_check_type;
        self.pending_poll.take();
        self.status = AutoUpdateStatus::Idle;
        self.poll(check_type, cx);
    }

    pub fn start_polling(&self, cx: &mut Context<Self>) -> Task<Result<()>> {
        let poll_interval = POLL_INTERVAL;

        cx.spawn(async move |this, cx| {
            if cfg!(all(not(test), target_os = "windows")) {
                use util::ResultExt;

                cleanup_windows()
                    .await
                    .context("failed to cleanup old directories")
                    .log_err();
            }

            #[cfg(all(not(target_os = "windows"), not(test)))]
            cx.background_spawn(cleanup_stale_installer_dirs()).detach();

            loop {
                this.update(cx, |this, cx| this.poll(UpdateCheckType::Automatic, cx))?;
                cx.background_executor().timer(poll_interval).await;
            }
        })
    }

    pub fn update_check_type(&self) -> UpdateCheckType {
        self.update_check_type
    }

    pub fn poll(&mut self, check_type: UpdateCheckType, cx: &mut Context<Self>) {
        if check_type.is_manual() {
            self.dismissed_status = None;
        }
        if self.pending_poll.is_some() {
            if self.update_check_type == UpdateCheckType::Automatic {
                self.update_check_type = check_type;
                cx.notify();
            }
            return;
        }
        self.update_check_type = check_type;

        cx.notify();

        self.pending_poll = Some(cx.spawn(async move |this, cx| {
            let result = Self::update(this.upgrade()?, cx).await;
            this.update(cx, |this, cx| {
                this.pending_poll = None;
                if let Err(error) = result {
                    let is_missing_dependency =
                        error.downcast_ref::<MissingDependencyError>().is_some();
                    this.status = match check_type {
                        UpdateCheckType::Automatic if is_missing_dependency => {
                            log::warn!("auto-update: {}", error);
                            AutoUpdateStatus::Errored {
                                error: Arc::new(error),
                            }
                        }
                        // Be quiet if the check was automated (e.g. when offline)
                        UpdateCheckType::Automatic => {
                            log::info!("auto-update check failed: error:{:?}", error);
                            AutoUpdateStatus::Idle
                        }
                        UpdateCheckType::Manual => {
                            log::error!("auto-update failed: error:{:?}", error);
                            AutoUpdateStatus::Errored {
                                error: Arc::new(error),
                            }
                        }
                    };

                    cx.notify();
                }
            })
            .ok()
        }));
    }

    pub fn current_version(&self) -> Version {
        self.current_version.clone()
    }

    pub fn status(&self) -> AutoUpdateStatus {
        self.status.clone()
    }

    pub fn dismissed_status(&self) -> Option<AutoUpdateStatus> {
        self.dismissed_status.clone()
    }

    pub fn dismiss_status(&mut self, status: AutoUpdateStatus, cx: &mut Context<Self>) {
        self.dismissed_status = Some(status);
        cx.notify();
    }

    pub fn dismiss(&mut self, cx: &mut Context<Self>) -> bool {
        if let AutoUpdateStatus::Idle = self.status {
            return false;
        }
        self.status = AutoUpdateStatus::Idle;
        cx.notify();
        true
    }

    // If you are packaging Zed and need to override the place it downloads SSH remotes from,
    // you can override this function. You should also update get_remote_server_release_url to return
    // Ok(None).
    pub async fn download_remote_server_release(
        release_channel: ReleaseChannel,
        version: Option<Version>,
        os: &str,
        arch: &str,
        set_status: impl Fn(&str, &mut AsyncApp) + Send + 'static,
        cx: &mut AsyncApp,
    ) -> Result<PathBuf> {
        let this = cx.update(|cx| {
            cx.default_global::<GlobalAutoUpdate>()
                .0
                .clone()
                .context("auto-update not initialized")
        })?;

        set_status(&ui_text::text!("Fetching remote server release"), cx);
        let release = Self::get_release_asset(
            &this,
            release_channel,
            version,
            "moon-remote-server",
            os,
            arch,
            cx,
        )
        .await?;

        let servers_dir = paths::remote_servers_dir();
        let channel_dir = servers_dir.join(release_channel.dev_name());
        let platform_dir = channel_dir.join(format!("{}-{}", os, arch));
        let version_path = platform_dir.join(format!("{}.gz", release.version));
        smol::fs::create_dir_all(&platform_dir).await.ok();

        let client = this.read_with(cx, |this, _| this.client.http_client());

        if smol::fs::metadata(&version_path).await.is_err() {
            log::info!(
                "downloading moon-remote-server {os} {arch} version {}",
                release.version
            );
            set_status(&ui_text::text!("Downloading remote server"), cx);
            download_remote_server_binary(&version_path, release, client).await?;
        }

        if let Err(error) =
            cleanup_remote_server_cache(&platform_dir, &version_path, REMOTE_SERVER_CACHE_LIMIT)
                .await
        {
            log::warn!(
                "Failed to clean up remote server cache in {:?}: {error:#}",
                platform_dir
            );
        }

        Ok(version_path)
    }

    pub async fn get_remote_server_release_url(
        channel: ReleaseChannel,
        version: Option<Version>,
        os: &str,
        arch: &str,
        cx: &mut AsyncApp,
    ) -> Result<Option<String>> {
        let this = cx.update(|cx| {
            cx.default_global::<GlobalAutoUpdate>()
                .0
                .clone()
                .context("auto-update not initialized")
        })?;

        let release =
            Self::get_release_asset(&this, channel, version, "moon-remote-server", os, arch, cx)
                .await?;

        Ok(Some(release.url))
    }

    async fn get_release_asset(
        this: &Entity<Self>,
        _release_channel: ReleaseChannel,
        version: Option<Version>,
        asset: &str,
        os: &str,
        arch: &str,
        cx: &mut AsyncApp,
    ) -> Result<ReleaseAsset> {
        let client = this.read_with(cx, |this, _| this.client.clone());
        let http_client = client.http_client();

        let url = match version {
            Some(mut version) => {
                version.pre = semver::Prerelease::EMPTY;
                version.build = semver::BuildMetadata::EMPTY;
                format!("{GITHUB_RELEASES_API_URL}/tags/v{version}")
            }
            None => format!("{GITHUB_RELEASES_API_URL}/latest"),
        };

        let mut response = http_client
            .get(url.as_str(), Default::default(), true)
            .await?;
        let mut body = Vec::new();
        response.body_mut().read_to_end(&mut body).await?;

        anyhow::ensure!(
            response.status().is_success(),
            "failed to fetch release: {:?}",
            String::from_utf8_lossy(&body),
        );

        let release: GitHubRelease =
            serde_json::from_slice(body.as_slice()).with_context(|| {
                format!(
                    "error deserializing release {:?}",
                    String::from_utf8_lossy(&body),
                )
            })?;

        let asset_name = github_asset_name(asset, os, arch)?;
        let signature_asset_name = format!("{asset_name}.minisig");
        let signature_url = release
            .assets
            .iter()
            .find(|release_asset| release_asset.name == signature_asset_name)
            .map(|release_asset| release_asset.browser_download_url.clone());
        let asset = release
            .assets
            .into_iter()
            .find(|release_asset| release_asset.name == asset_name)
            .with_context(|| {
                format!(
                    "release {} has no asset named {asset_name}",
                    release.tag_name
                )
            })?;

        Ok(ReleaseAsset {
            version: release
                .tag_name
                .strip_prefix('v')
                .unwrap_or(&release.tag_name)
                .to_string(),
            url: asset.browser_download_url,
            digest: asset.digest.map(|digest| {
                digest
                    .strip_prefix("sha256:")
                    .map(str::to_owned)
                    .unwrap_or(digest)
            }),
            signature_url,
        })
    }

    async fn update(this: Entity<Self>, cx: &mut AsyncApp) -> Result<()> {
        let (client, installed_version, previous_status, release_channel) =
            this.read_with(cx, |this, cx| {
                (
                    this.client.http_client(),
                    this.current_version.clone(),
                    this.status.clone(),
                    ReleaseChannel::try_global(cx).unwrap_or(ReleaseChannel::Stable),
                )
            });

        Self::check_dependencies()?;

        let _update_lock = UpdateLock::try_acquire()?;

        this.update(cx, |this, cx| {
            this.status = AutoUpdateStatus::Checking;
            log::info!("Auto Update: checking for updates");
            cx.notify();
        });

        let fetched_release_data =
            Self::get_release_asset(&this, release_channel, None, "zed", OS, ARCH, cx).await?;
        let fetched_version = fetched_release_data.clone().version;
        let newer_version = Self::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version,
            previous_status.clone(),
        )?;

        let Some(newer_version) = newer_version else {
            this.update(cx, |this, cx| {
                let status = match previous_status {
                    AutoUpdateStatus::Updated { .. } => previous_status,
                    _ => AutoUpdateStatus::Idle,
                };
                let reports_up_to_date = this.update_check_type.is_manual() && !status.is_updated();
                this.status = status;
                if reports_up_to_date {
                    cx.emit(AutoUpdateEvent::UpToDate {
                        version: this.current_version.clone(),
                    });
                }
                cx.notify();
            });
            return Ok(());
        };

        this.update(cx, |this, cx| {
            this.status = AutoUpdateStatus::Downloading {
                version: newer_version.clone(),
                progress: None,
            };
            cx.notify();
        });

        #[cfg(test)]
        let public_key = match cx
            .try_read_global::<tests::UpdatePublicKeyOverride, _>(|override_key, _| {
                override_key.0.clone()
            }) {
            Some(raw_key) => parse_update_public_key(&raw_key)?,
            None => embedded_update_public_key()?,
        };
        #[cfg(not(test))]
        let public_key = embedded_update_public_key()?;

        let installer_dir = InstallerDir::new()
            .await
            .context("Failed to create installer dir")?;
        let target_path = Self::target_path(&installer_dir).await?;
        let progress_entity = this.clone();
        let mut progress_cx = cx.clone();
        download_release(
            &target_path,
            fetched_release_data,
            &public_key,
            client,
            move |progress| {
                progress_entity.update(&mut progress_cx, |this, cx| {
                    if let AutoUpdateStatus::Downloading {
                        progress: current_progress,
                        ..
                    } = &mut this.status
                    {
                        *current_progress = progress;
                        cx.notify();
                    }
                });
            },
        )
        .await
        .with_context(|| format!("Failed to download update to {}", target_path.display()))?;

        this.update(cx, |this, cx| {
            this.status = AutoUpdateStatus::Installing {
                version: newer_version.clone(),
            };
            cx.notify();
        });

        #[cfg(test)]
        let install_result = match cx
            .try_read_global::<tests::InstallOverride, _>(|g, _| g.0.clone())
            .map(|test_install| test_install(&target_path, cx))
        {
            Some(result) => result,
            None => return Ok(()),
        };

        #[cfg(not(test))]
        let install_result = {
            let running_app_path = cx.update(|cx| cx.app_path())?;
            let background_executor = cx.background_executor().clone();
            let channel = cx.update(|cx| ReleaseChannel::global(cx).dev_name());
            cx.background_spawn(Self::install_release(
                installer_dir,
                target_path.clone(),
                running_app_path,
                channel,
                background_executor,
            ))
            .await
        };
        let new_binary_path = install_result
            .with_context(|| format!("Failed to install update at: {}", target_path.display()))?;
        if let Some(new_binary_path) = new_binary_path {
            cx.update(|cx| cx.set_restart_path(new_binary_path));
        }

        this.update(cx, |this, cx| {
            this.record_installed_update(&newer_version, cx)
                .detach_and_log_err(cx);
            this.status = AutoUpdateStatus::Updated {
                version: newer_version,
            };
            cx.notify();
        });
        Ok(())
    }

    fn check_if_fetched_version_is_newer(
        installed_version: Version,
        fetched_version: String,
        status: AutoUpdateStatus,
    ) -> Result<Option<Version>> {
        let fetched_version = fetched_version.parse::<Version>()?;
        let current_version = if let AutoUpdateStatus::Updated { version } = status {
            version
        } else {
            installed_version
        };
        Ok(Self::check_if_fetched_version_is_newer_non_nightly(
            current_version,
            fetched_version,
        ))
    }

    fn check_dependencies() -> Result<()> {
        #[cfg(target_os = "linux")]
        if which::which("rsync").is_err() {
            return Err(MissingDependencyError(
                ui_text::text!(
                    "rsync is required for auto-updates but is not installed. {install_hint}",
                    install_hint = ui_text::SharedString::new_static(linux_rsync_install_hint())
                )
                .to_string(),
            )
            .into());
        }

        #[cfg(target_os = "macos")]
        anyhow::ensure!(
            which::which("rsync").is_ok(),
            "{}",
            ui_text::text!(
                "Could not auto-update because the required rsync utility was not found."
            )
        );

        Ok(())
    }

    async fn target_path(installer_dir: &InstallerDir) -> Result<PathBuf> {
        let filename = match OS {
            "macos" => anyhow::Ok("Moon.dmg"),
            "linux" => Ok("moon.tar.gz"),
            "windows" => Ok("Moon.exe"),
            unsupported_os => anyhow::bail!("not supported: {unsupported_os}"),
        }?;

        Ok(installer_dir.path().join(filename))
    }

    #[cfg_attr(test, allow(dead_code))]
    async fn install_release(
        installer_dir: InstallerDir,
        target_path: PathBuf,
        running_app_path: PathBuf,
        channel: &str,
        background_executor: BackgroundExecutor,
    ) -> Result<Option<PathBuf>> {
        match OS {
            "macos" => {
                install_release_macos(
                    &installer_dir,
                    &target_path,
                    running_app_path,
                    &background_executor,
                )
                .await
            }
            "linux" => {
                install_release_linux(&installer_dir, &target_path, channel, running_app_path).await
            }
            "windows" => install_release_windows(&target_path).await,
            unsupported_os => anyhow::bail!("not supported: {unsupported_os}"),
        }
    }

    fn check_if_fetched_version_is_newer_non_nightly(
        mut installed_version: Version,
        fetched_version: Version,
    ) -> Option<Version> {
        // For non-nightly releases, ignore build and pre-release fields as they're not provided by our endpoints right now.
        installed_version.pre = semver::Prerelease::EMPTY;
        installed_version.build = semver::BuildMetadata::EMPTY;
        (fetched_version > installed_version).then_some(fetched_version)
    }

    pub fn set_should_show_update_notification(
        &self,
        should_show: bool,
        cx: &App,
    ) -> Task<Result<()>> {
        let kvp = KeyValueStore::global(cx);
        cx.background_spawn(async move {
            if should_show {
                kvp.write_kvp(
                    SHOULD_SHOW_UPDATE_NOTIFICATION_KEY.to_string(),
                    "".to_string(),
                )
                .await?;
            } else {
                kvp.delete_kvp(SHOULD_SHOW_UPDATE_NOTIFICATION_KEY.to_string())
                    .await?;
            }
            Ok(())
        })
    }

    /// Records that an update to `version` was staged, so the "updated"
    /// notification can be shown once that version is actually running.
    fn record_installed_update(&self, version: &Version, cx: &App) -> Task<Result<()>> {
        let kvp = KeyValueStore::global(cx);
        let version = version.to_string();
        cx.background_spawn(async move {
            kvp.write_kvp(SHOULD_SHOW_UPDATE_NOTIFICATION_KEY.to_string(), version)
                .await
        })
    }

    pub fn should_show_update_notification(&self, cx: &App) -> Task<Result<bool>> {
        let kvp = KeyValueStore::global(cx);
        let mut running_version = self.current_version.clone();
        running_version.pre = semver::Prerelease::EMPTY;
        running_version.build = semver::BuildMetadata::EMPTY;
        cx.background_spawn(async move {
            let Some(recorded_version) = kvp.read_kvp(SHOULD_SHOW_UPDATE_NOTIFICATION_KEY)? else {
                return Ok(false);
            };
            // An empty value was written by older builds that did not record
            // the version. A mismatch means the staged update was rolled back
            // or never applied, so the notification would be wrong.
            if recorded_version.is_empty() || recorded_version == running_version.to_string() {
                return Ok(true);
            }
            log::info!(
                "Auto Update: recorded update to {recorded_version} but {running_version} is running, not showing update notification"
            );
            kvp.delete_kvp(SHOULD_SHOW_UPDATE_NOTIFICATION_KEY.to_string())
                .await?;
            Ok(false)
        })
    }
}

async fn download_remote_server_binary(
    target_path: &PathBuf,
    release: ReleaseAsset,
    client: Arc<HttpClientWithUrl>,
) -> Result<()> {
    let temp = tempfile::Builder::new().tempfile_in(remote_servers_dir())?;
    let mut temp_file = File::create(&temp).await?;

    let mut response = client.get(&release.url, Default::default(), true).await?;
    anyhow::ensure!(
        response.status().is_success(),
        "failed to download remote server release: {:?}",
        response.status()
    );
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    let body = response.body_mut();
    loop {
        let bytes_read = body.read(&mut buffer).await?;
        if bytes_read == 0 {
            break;
        }
        temp_file.write_all(&buffer[..bytes_read]).await?;
        hasher.update(&buffer[..bytes_read]);
    }
    temp_file.flush().await?;
    verify_digest(hasher, release.digest.as_deref(), &release.url)?;
    smol::fs::rename(&temp, &target_path).await?;

    Ok(())
}

async fn cleanup_remote_server_cache(
    platform_dir: &Path,
    keep_path: &Path,
    limit: usize,
) -> Result<()> {
    if limit == 0 {
        return Ok(());
    }

    let mut entries = smol::fs::read_dir(platform_dir).await?;
    let now = SystemTime::now();
    let mut candidates = Vec::new();

    while let Some(entry) = entries.next().await {
        let entry = entry?;
        let path = entry.path();
        if path.extension() != Some(OsStr::new("gz")) {
            continue;
        }

        let mtime = if path == keep_path {
            now
        } else {
            smol::fs::metadata(&path)
                .await
                .and_then(|metadata| metadata.modified())
                .unwrap_or(SystemTime::UNIX_EPOCH)
        };

        candidates.push((path, mtime));
    }

    if candidates.len() <= limit {
        return Ok(());
    }

    candidates.sort_by(|(path_a, time_a), (path_b, time_b)| {
        time_b.cmp(time_a).then_with(|| path_a.cmp(path_b))
    });

    for (index, (path, _)) in candidates.into_iter().enumerate() {
        if index < limit || path == keep_path {
            continue;
        }

        if let Err(error) = smol::fs::remove_file(&path).await {
            log::warn!(
                "Failed to remove old remote server archive {:?}: {}",
                path,
                error
            );
        }
    }

    Ok(())
}

async fn download_release(
    target_path: &Path,
    release: ReleaseAsset,
    public_key: &minisign_verify::PublicKey,
    client: Arc<HttpClientWithUrl>,
    mut on_progress: impl FnMut(Option<f32>),
) -> Result<()> {
    let signature =
        fetch_release_signature(release.signature_url.as_deref(), &release.url, &client).await?;
    let signature_url = release.signature_url.as_deref().unwrap_or("<missing>");
    let mut verifier = public_key
        .verify_stream(&signature)
        .map_err(|error| format_minisign_error(error, &release.url, signature_url))?;

    let mut target_file = File::create(&target_path).await?;

    let mut response = client.get(&release.url, Default::default(), true).await?;
    anyhow::ensure!(
        response.status().is_success(),
        "failed to download update: {:?}",
        response.status()
    );

    let total_bytes = response
        .headers()
        .get(http_client::http::header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .filter(|total_bytes| *total_bytes > 0);

    let mut downloaded_bytes: u64 = 0;
    let mut last_reported_percent: Option<u8> = None;
    let mut buffer = [0u8; 8192];
    let mut hasher = Sha256::new();
    let body = response.body_mut();
    loop {
        let bytes_read = body.read(&mut buffer).await?;
        if bytes_read == 0 {
            break;
        }
        target_file.write_all(&buffer[..bytes_read]).await?;
        hasher.update(&buffer[..bytes_read]);
        verifier.update(&buffer[..bytes_read]);
        downloaded_bytes += bytes_read as u64;

        if let Some(total_bytes) = total_bytes {
            let fraction = (downloaded_bytes as f32 / total_bytes as f32).clamp(0.0, 1.0);
            // Only report when the whole-number percentage changes to avoid notifying the UI on every chunk.
            let percent = (fraction * 100.0) as u8;
            if last_reported_percent != Some(percent) {
                last_reported_percent = Some(percent);
                on_progress(Some(fraction));
            }
        }
    }
    target_file.flush().await?;
    drop(target_file);

    if let Err(error) = verify_digest(hasher, release.digest.as_deref(), &release.url) {
        smol::fs::remove_file(target_path).await.log_err();
        return Err(error);
    }
    if let Err(error) = verifier
        .finalize()
        .map_err(|error| format_minisign_error(error, &release.url, signature_url))
    {
        smol::fs::remove_file(target_path).await.log_err();
        return Err(error);
    }
    if total_bytes.is_some() && last_reported_percent != Some(100) {
        on_progress(Some(1.0));
    }
    log::info!("downloaded update. path:{:?}", target_path);

    Ok(())
}

async fn install_release_linux(
    temp_dir: &InstallerDir,
    downloaded_tar_gz: &Path,
    channel: &str,
    running_app_path: PathBuf,
) -> Result<Option<PathBuf>> {
    let home_dir = PathBuf::from(env::var("HOME").context("no HOME env var set")?);

    let extracted = temp_dir.path().join("moon");
    fs::create_dir_all(&extracted)
        .await
        .context("failed to create directory into which to extract update")?;

    let mut cmd = new_command("tar");
    cmd.arg("-xzf")
        .arg(&downloaded_tar_gz)
        .arg("-C")
        .arg(&extracted);
    let output = cmd
        .output()
        .await
        .with_context(|| "failed to extract: {cmd}")?;

    anyhow::ensure!(
        output.status.success(),
        "failed to extract {:?} to {:?}: {:?}",
        downloaded_tar_gz,
        extracted,
        String::from_utf8_lossy(&output.stderr)
    );

    let suffix = if channel != "stable" {
        format!("-{}", channel)
    } else {
        String::default()
    };
    let app_folder_name = format!("moon{}.app", suffix);

    let from = extracted.join(&app_folder_name);
    let mut to = home_dir.join(".local");

    let expected_suffix = format!("{}/libexec/moon-editor", app_folder_name);

    if let Some(prefix) = running_app_path
        .to_str()
        .and_then(|str| str.strip_suffix(&expected_suffix))
    {
        to = PathBuf::from(prefix);
    }

    let mut cmd = new_command("rsync");
    cmd.args(["-av", "--delete"]).arg(&from).arg(&to);
    let output = cmd
        .output()
        .await
        .with_context(|| "failed to rsync: {cmd}")?;

    anyhow::ensure!(
        output.status.success(),
        "failed to copy Moon update from {:?} to {:?}: {:?}",
        from,
        to,
        String::from_utf8_lossy(&output.stderr)
    );

    Ok(Some(to.join(expected_suffix)))
}

async fn install_release_macos(
    temp_dir: &InstallerDir,
    downloaded_dmg: &Path,
    running_app_path: PathBuf,
    background_executor: &BackgroundExecutor,
) -> Result<Option<PathBuf>> {
    let running_app_filename = running_app_path
        .file_name()
        .with_context(|| format!("invalid running app path {running_app_path:?}"))?;

    let mount_path = temp_dir.path().join("Moon");
    let mut mounted_app_path: OsString = mount_path.join(running_app_filename).into();

    mounted_app_path.push("/");
    let mut cmd = new_command("hdiutil");
    cmd.args(["attach", "-nobrowse"])
        .arg(&downloaded_dmg)
        .arg("-mountroot")
        .arg(temp_dir.path());
    let output = cmd
        .output()
        .await
        .with_context(|| "failed to mount: {cmd}")?;

    anyhow::ensure!(
        output.status.success(),
        "failed to mount: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );

    let unmounter = MacOsUnmounter {
        mount_path: mount_path.clone(),
        background_executor,
    };

    let mut cmd = new_command("rsync");
    cmd.args(["-av", "--delete", "--exclude", "Icon?"])
        .arg(&mounted_app_path)
        .arg(&running_app_path);
    let rsync_output = cmd.output().await;

    // Await the unmount (even if rsync failed) so that the installer temp dir
    // can be deleted once this function returns.
    unmounter.unmount().await;

    let output = rsync_output.with_context(|| "failed to rsync: {cmd}")?;

    anyhow::ensure!(
        output.status.success(),
        "failed to copy app: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );

    Ok(None)
}

/// Removes stale installer dirs from the system temp dir. Older Zed versions
/// leaked one per update by deleting the dir while the downloaded disk image
/// was still mounted inside it, which made the deletion fail silently.
#[cfg(any(rust_analyzer, all(not(target_os = "windows"), not(test))))]
async fn cleanup_stale_installer_dirs() {
    const STALE_INSTALLER_DIR_AGE: Duration = Duration::from_secs(24 * 60 * 60);

    let temp_dir = std::env::temp_dir();
    let Ok(mut entries) = fs::read_dir(&temp_dir).await else {
        log::warn!("failed to read temp dir {temp_dir:?} while cleaning up installer dirs");
        return;
    };
    while let Some(entry) = entries.next().await {
        let Ok(entry) = entry else {
            continue;
        };
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with(INSTALLER_DIR_PREFIX)
        {
            continue;
        }
        // Leave recent dirs alone, as they may belong to an update currently
        // in progress in another Zed instance.
        let is_stale = entry.metadata().await.ok().is_some_and(|metadata| {
            metadata.is_dir()
                && metadata.modified().ok().is_some_and(|modified| {
                    SystemTime::now()
                        .duration_since(modified)
                        .is_ok_and(|age| age > STALE_INSTALLER_DIR_AGE)
                })
        });
        if is_stale {
            if let Err(error) = fs::remove_dir_all(entry.path()).await {
                log::warn!(
                    "failed to remove stale installer dir {:?}: {error}",
                    entry.path()
                );
            } else {
                log::info!("removed stale installer dir {:?}", entry.path());
            }
        }
    }
}

async fn cleanup_windows() -> Result<()> {
    let parent = std::env::current_exe()?
        .parent()
        .context("No parent dir for Moon.exe")?
        .to_owned();

    // keep in sync with crates/auto_update_helper/src/updater.rs. `updates` and
    // `install` hold a staged update until the helper applies it, so only their
    // empty leftovers are removed; `old` is safe to clear entirely.
    for (directory_name, recursive) in [("updates", false), ("install", false), ("old", true)] {
        let directory = parent.join(directory_name);
        if smol::fs::metadata(&directory).await.is_err() {
            continue;
        }
        let result = if recursive {
            smol::fs::remove_dir_all(&directory).await
        } else {
            smol::fs::remove_dir(&directory).await
        };
        match result {
            Ok(()) => log::info!("removed leftover update directory {directory:?}"),
            Err(error) => {
                log::info!("left update directory {directory:?} in place: {error}")
            }
        }
    }

    Ok(())
}

async fn install_release_windows(downloaded_installer: &Path) -> Result<Option<PathBuf>> {
    let mut cmd = new_command(downloaded_installer);
    cmd.arg("/verysilent")
        .arg("/update=true")
        .arg("/MERGETASKS=!desktopicon");
    let output = cmd.output().await?;
    anyhow::ensure!(
        output.status.success(),
        "failed to start installer: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    // We return the path to the update helper program, because it will
    // perform the final steps of the update process, copying the new binary,
    // deleting the old one, and launching the new binary.
    let helper_path = std::env::current_exe()?
        .parent()
        .context("No parent dir for Moon.exe")?
        .join("tools")
        .join("auto_update_helper.exe");
    Ok(Some(helper_path))
}

pub async fn finalize_auto_update_on_quit() {
    let Some(installer_path) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.join("updates")))
    else {
        return;
    };

    // The installer will create a flag file after it finishes updating
    let flag_file = installer_path.join("versions.txt");
    if flag_file.exists()
        && let Some(helper) = installer_path
            .parent()
            .map(|p| p.join("tools").join("auto_update_helper.exe"))
    {
        let mut command = util::command::new_command(helper);
        command.arg("--launch");
        command.arg("false");
        if let Ok(mut cmd) = command.spawn() {
            _ = cmd.status().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use client::Client;
    use futures::channel::oneshot;
    use gpui::{BorrowAppContext as _, TestAppContext};
    use http_client::{FakeHttpClient, Response};
    use settings::default_settings;
    use std::{
        cell::RefCell,
        rc::Rc,
        sync::{
            Arc,
            atomic::{self, AtomicBool},
        },
    };
    use tempfile::tempdir;

    #[ctor::ctor(unsafe)]
    fn init_logger() {
        zlog::init_test();
    }

    use super::*;

    struct TestSigningKey {
        public_key_box: String,
        public_key: minisign_verify::PublicKey,
        secret_key: minisign::SecretKey,
    }

    impl TestSigningKey {
        fn generate() -> Self {
            let keypair =
                minisign::KeyPair::generate_unencrypted_keypair(minisign::KeyAlgorithm::Ed25519)
                    .expect("generate test Ed25519 minisign keypair");
            let public_key_box = keypair
                .pk
                .to_box()
                .expect("encode test public key")
                .to_string();
            let public_key =
                parse_update_public_key(&public_key_box).expect("parse generated public key");
            Self {
                public_key_box,
                public_key,
                secret_key: keypair.sk,
            }
        }

        fn sign(&self, payload: &[u8]) -> String {
            minisign::sign(
                None,
                &self.secret_key,
                std::io::Cursor::new(payload),
                None,
                None,
            )
            .expect("sign test payload")
            .into_string()
        }
    }

    #[test]
    fn digest_verification_requires_a_matching_digest() {
        let hasher = Sha256::new();
        let empty_digest = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
        assert!(verify_digest(hasher.clone(), Some(empty_digest), "test").is_ok());
        assert!(verify_digest(hasher.clone(), Some(&empty_digest.to_uppercase()), "test").is_ok());
        assert!(verify_digest(hasher.clone(), Some("bad"), "test").is_err());
        assert!(verify_digest(hasher, None, "test").is_err());
    }

    #[test]
    fn placeholder_public_key_fails_closed_and_parser_accepts_valid_keys() {
        assert!(
            parse_update_public_key(MOON_UPDATE_PUBLIC_KEY).is_ok(),
            "the committed release key must parse"
        );
        let placeholder = "# Run script/release-key to generate the release key\n";
        let error =
            parse_update_public_key(placeholder).expect_err("placeholder key must be rejected");
        assert!(
            error.to_string().contains("not configured"),
            "unexpected error: {error:#}"
        );

        let signing_key = TestSigningKey::generate();
        assert!(parse_update_public_key(&signing_key.public_key_box).is_ok());
        let base64_line = signing_key
            .public_key_box
            .lines()
            .nth(1)
            .expect("minisign public key box has two lines");
        assert!(parse_update_public_key(base64_line).is_ok());
        assert!(parse_update_public_key("not-a-valid-key").is_err());
    }

    #[test]
    fn unencrypted_secret_key_box_round_trips_and_verifies() {
        let keypair =
            minisign::KeyPair::generate_unencrypted_keypair(minisign::KeyAlgorithm::Ed25519)
                .expect("generate Ed25519 keypair");
        let public_box = keypair
            .pk
            .to_box()
            .expect("encode public key box")
            .to_string();
        let secret_box = keypair
            .sk
            .to_box(Some("minisign unencrypted secret key"))
            .expect("encode secret key box")
            .to_string();

        let reloaded_sk = minisign::SecretKeyBox::from_string(&secret_box)
            .expect("parse secret key box")
            .into_unencrypted_secret_key()
            .expect("decode unencrypted secret key");
        let payload = b"round-trip signed release archive";
        let signature_text = minisign::sign(
            None,
            &reloaded_sk,
            std::io::Cursor::new(payload),
            None,
            None,
        )
        .expect("sign payload with reloaded unencrypted secret key")
        .into_string();

        let public_key = parse_update_public_key(&public_box).expect("parse public key box");
        let signature =
            minisign_verify::Signature::decode(&signature_text).expect("decode signature");
        let mut verifier = public_key
            .verify_stream(&signature)
            .expect("initialize stream verifier");
        verifier.update(payload);
        verifier
            .finalize()
            .expect("round-tripped signature should verify");
    }

    #[gpui::test]
    async fn minisign_verification_accepts_valid_signature(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();

        let signing_key = TestSigningKey::generate();
        let payload = b"valid signed moon release payload".to_vec();
        let signature = signing_key.sign(&payload);
        let digest = format!("{:x}", Sha256::digest(&payload));

        let client = FakeHttpClient::create({
            let payload = payload.clone();
            let signature = signature.clone();
            move |req| {
                let payload = payload.clone();
                let signature = signature.clone();
                async move {
                    match req.uri().path() {
                        "/Moon-aarch64.dmg" => Ok(Response::new(payload.into())),
                        "/Moon-aarch64.dmg.minisig" => Ok(Response::new(signature.into())),
                        _ => Ok(Response::builder().status(404).body("".into()).unwrap()),
                    }
                }
            }
        });

        let temp_dir = tempdir().unwrap();
        let target_path = temp_dir.path().join("Moon.dmg");
        let release = ReleaseAsset {
            version: "0.2.0".to_string(),
            url: "https://test.example/Moon-aarch64.dmg".to_string(),
            digest: Some(digest),
            signature_url: Some("https://test.example/Moon-aarch64.dmg.minisig".to_string()),
        };

        download_release(&target_path, release, &signing_key.public_key, client, |_| {})
            .await
            .expect("valid signature and digest should succeed");
        assert_eq!(std::fs::read(&target_path).unwrap(), payload);
    }

    #[gpui::test]
    async fn minisign_verification_rejects_tampered_content(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();

        let signing_key = TestSigningKey::generate();
        let original = b"original signed moon release payload";
        let tampered = b"tampered moon release payload!!!!!!!".to_vec();
        let signature = signing_key.sign(original);
        // Even if the attacker also replaces the SHA-256 digest with the tampered content's hash,
        // the Ed25519 minisign signature must reject the tampered payload.
        let tampered_digest = format!("{:x}", Sha256::digest(&tampered));

        let client = FakeHttpClient::create({
            let tampered = tampered.clone();
            let signature = signature.clone();
            move |req| {
                let tampered = tampered.clone();
                let signature = signature.clone();
                async move {
                    match req.uri().path() {
                        "/Moon-aarch64.dmg" => Ok(Response::new(tampered.into())),
                        "/Moon-aarch64.dmg.minisig" => Ok(Response::new(signature.into())),
                        _ => Ok(Response::builder().status(404).body("".into()).unwrap()),
                    }
                }
            }
        });

        let temp_dir = tempdir().unwrap();
        let target_path = temp_dir.path().join("Moon.dmg");
        let release = ReleaseAsset {
            version: "0.2.0".to_string(),
            url: "https://test.example/Moon-aarch64.dmg".to_string(),
            digest: Some(tampered_digest),
            signature_url: Some("https://test.example/Moon-aarch64.dmg.minisig".to_string()),
        };

        let error = download_release(&target_path, release, &signing_key.public_key, client, |_| {})
            .await
            .expect_err("tampered payload must fail minisign verification");
        assert!(
            error.to_string().contains("failed minisign signature verification"),
            "unexpected error: {error:#}"
        );
        assert!(
            !target_path.exists(),
            "rejected download should be removed from disk"
        );
    }

    #[gpui::test]
    async fn minisign_verification_rejects_wrong_public_key(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();

        let trusted_key = TestSigningKey::generate();
        let untrusted_key = TestSigningKey::generate();
        let payload = b"payload signed by an untrusted key".to_vec();
        let signature = untrusted_key.sign(&payload);
        let digest = format!("{:x}", Sha256::digest(&payload));

        let client = FakeHttpClient::create({
            let payload = payload.clone();
            let signature = signature.clone();
            move |req| {
                let payload = payload.clone();
                let signature = signature.clone();
                async move {
                    match req.uri().path() {
                        "/Moon-aarch64.dmg" => Ok(Response::new(payload.into())),
                        "/Moon-aarch64.dmg.minisig" => Ok(Response::new(signature.into())),
                        _ => Ok(Response::builder().status(404).body("".into()).unwrap()),
                    }
                }
            }
        });

        let temp_dir = tempdir().unwrap();
        let target_path = temp_dir.path().join("Moon.dmg");
        let release = ReleaseAsset {
            version: "0.2.0".to_string(),
            url: "https://test.example/Moon-aarch64.dmg".to_string(),
            digest: Some(digest),
            signature_url: Some("https://test.example/Moon-aarch64.dmg.minisig".to_string()),
        };

        let error = download_release(&target_path, release, &trusted_key.public_key, client, |_| {})
            .await
            .expect_err("wrong signing key must be rejected");
        assert!(
            error
                .to_string()
                .contains("does not match Moon's embedded signing key"),
            "unexpected error: {error:#}"
        );
        assert!(
            !target_path.exists(),
            "asset should not be written when key ID mismatches"
        );
    }

    #[gpui::test]
    async fn minisign_verification_rejects_missing_signature_file(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();

        let signing_key = TestSigningKey::generate();
        let payload = b"unsigned release payload".to_vec();
        let digest = format!("{:x}", Sha256::digest(&payload));

        let client = FakeHttpClient::create({
            let payload = payload.clone();
            move |req| {
                let payload = payload.clone();
                async move {
                    match req.uri().path() {
                        "/Moon-aarch64.dmg" => Ok(Response::new(payload.into())),
                        _ => Ok(Response::builder().status(404).body("".into()).unwrap()),
                    }
                }
            }
        });

        let temp_dir = tempdir().unwrap();
        let target_path = temp_dir.path().join("Moon.dmg");

        // Case 1: release metadata omits `<asset>.minisig`.
        let release_without_sig = ReleaseAsset {
            version: "0.2.0".to_string(),
            url: "https://test.example/Moon-aarch64.dmg".to_string(),
            digest: Some(digest.clone()),
            signature_url: None,
        };
        let error = download_release(
            &target_path,
            release_without_sig,
            &signing_key.public_key,
            client.clone(),
            |_| {},
        )
        .await
        .expect_err("missing signature_url must be rejected");
        assert!(
            error.to_string().contains("missing minisign signature file"),
            "unexpected error: {error:#}"
        );

        // Case 2: `.minisig` URL returns 404.
        let release_with_404_sig = ReleaseAsset {
            version: "0.2.0".to_string(),
            url: "https://test.example/Moon-aarch64.dmg".to_string(),
            digest: Some(digest),
            signature_url: Some("https://test.example/Moon-aarch64.dmg.minisig".to_string()),
        };
        let error = download_release(
            &target_path,
            release_with_404_sig,
            &signing_key.public_key,
            client,
            |_| {},
        )
        .await
        .expect_err("404 signature download must be rejected");
        assert!(
            error.to_string().contains("failed to download update signature"),
            "unexpected error: {error:#}"
        );
    }

    #[gpui::test]
    async fn minisign_verification_rejects_corrupt_signature_file(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();

        let signing_key = TestSigningKey::generate();
        let payload = b"payload with corrupt signature".to_vec();
        let digest = format!("{:x}", Sha256::digest(&payload));

        let client = FakeHttpClient::create({
            let payload = payload.clone();
            move |req| {
                let payload = payload.clone();
                async move {
                    match req.uri().path() {
                        "/Moon-aarch64.dmg" => Ok(Response::new(payload.into())),
                        "/Moon-aarch64.dmg.minisig" => {
                            Ok(Response::new("not a valid minisign file".into()))
                        }
                        _ => Ok(Response::builder().status(404).body("".into()).unwrap()),
                    }
                }
            }
        });

        let temp_dir = tempdir().unwrap();
        let target_path = temp_dir.path().join("Moon.dmg");
        let release = ReleaseAsset {
            version: "0.2.0".to_string(),
            url: "https://test.example/Moon-aarch64.dmg".to_string(),
            digest: Some(digest),
            signature_url: Some("https://test.example/Moon-aarch64.dmg.minisig".to_string()),
        };

        let error = download_release(&target_path, release, &signing_key.public_key, client, |_| {})
            .await
            .expect_err("corrupt signature file must be rejected");
        assert!(
            error.to_string().contains("invalid minisign signature"),
            "unexpected error: {error:#}"
        );
    }

    #[gpui::test]
    async fn get_release_asset_resolves_minisig_asset_url(cx: &mut TestAppContext) {
        let updater = cx.update(|cx| {
            settings::init(cx);
            let version = Version::new(0, 1, 0);
            release_channel::init_test(version.clone(), ReleaseChannel::Stable, cx);
            let http = FakeHttpClient::create(|_request| async move {
                let release = serde_json::json!({
                    "tag_name": "v0.2.0",
                    "assets": [
                        {
                            "name": "Moon-aarch64.dmg",
                            "browser_download_url": "https://test.example/Moon-aarch64.dmg",
                            "digest": "sha256:abcd"
                        },
                        {
                            "name": "Moon-aarch64.dmg.minisig",
                            "browser_download_url": "https://test.example/Moon-aarch64.dmg.minisig"
                        }
                    ]
                });
                Ok(Response::new(release.to_string().into()))
            });
            cx.new(|cx| AutoUpdater::new(version, Client::new(http), cx))
        });

        let asset = AutoUpdater::get_release_asset(
            &updater,
            ReleaseChannel::Stable,
            Some(Version::new(0, 2, 0)),
            "zed",
            "macos",
            "aarch64",
            &mut cx.to_async(),
        )
        .await
        .expect("asset should resolve");

        assert_eq!(asset.url, "https://test.example/Moon-aarch64.dmg");
        assert_eq!(
            asset.signature_url.as_deref(),
            Some("https://test.example/Moon-aarch64.dmg.minisig")
        );
        assert_eq!(asset.digest.as_deref(), Some("abcd"));
    }

    #[test]
    fn macos_entitlements_exclude_unneeded_personal_data_access() {
        let entitlements = include_str!("../../../apps/desktop/resources/zed.entitlements");
        for permission in [
            "camera",
            "addressbook",
            "calendars",
            "location",
            "photos-library",
        ] {
            assert!(
                !entitlements.contains(permission),
                "unexpected entitlement: {permission}"
            );
        }
        assert!(entitlements.contains("com.apple.security.cs.allow-jit"));
    }

    pub(super) struct InstallOverride(pub Rc<dyn Fn(&Path, &AsyncApp) -> Result<Option<PathBuf>>>);
    impl Global for InstallOverride {}

    pub(super) struct UpdatePublicKeyOverride(pub String);
    impl Global for UpdatePublicKeyOverride {}

    #[gpui::test]
    fn test_auto_update_defaults_to_true(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mut store = SettingsStore::new(cx, &settings::default_settings());
            store
                .set_default_settings(&default_settings(), cx)
                .expect("Unable to set default settings");
            store
                .set_user_settings("{}", cx)
                .expect("Unable to set user settings");
            cx.set_global(store);
            assert!(AutoUpdateSetting::get_global(cx).0);
        });
    }

    #[test]
    fn moon_release_asset_names_match_packaging() -> Result<()> {
        assert_eq!(
            github_asset_name("zed", "windows", "x86_64")?,
            "Moon-x86_64.exe"
        );
        for (os, expected) in [
            ("macos", "Moon-aarch64.dmg"),
            ("windows", "Moon-aarch64.exe"),
            ("linux", "moon-linux-aarch64.tar.gz"),
        ] {
            assert_eq!(github_asset_name("zed", os, "aarch64")?, expected);
        }
        assert_eq!(
            github_asset_name("moon-remote-server", "linux", "x86_64")?,
            "moon-remote-server-linux-x86_64.gz"
        );
        Ok(())
    }

    #[gpui::test]
    async fn missing_moon_asset_does_not_fall_back_to_another_editor(cx: &mut TestAppContext) {
        let updater = cx.update(|cx| {
            settings::init(cx);
            let version = Version::new(0, 1, 0);
            release_channel::init_test(version.clone(), ReleaseChannel::Stable, cx);
            let http = FakeHttpClient::create(|request| async move {
                assert_eq!(request.uri().to_string(), "https://api.github.com/repos/handonn2000/moon/releases/tags/v0.1.0");
                let release = serde_json::json!({
                    "tag_name": "v0.1.0",
                    "assets": [{"name": "OtherEditor-aarch64.dmg", "browser_download_url": "https://test.example/other"}]
                });
                Ok(Response::new(release.to_string().into()))
            });
            cx.new(|cx| AutoUpdater::new(version, Client::new(http), cx))
        });
        let result = AutoUpdater::get_release_asset(
            &updater,
            ReleaseChannel::Stable,
            Some(Version::new(0, 1, 0)),
            "zed",
            "macos",
            "aarch64",
            &mut cx.to_async(),
        )
        .await;
        assert!(result.is_err_and(|error| {
            error
                .to_string()
                .contains("release v0.1.0 has no asset named Moon-aarch64.dmg")
        }));
    }

    #[gpui::test]
    async fn manual_check_without_newer_release_reports_up_to_date(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        let updater = cx.update(|cx| {
            settings::init(cx);
            let version = Version::new(0, 2, 0);
            release_channel::init_test(version.clone(), ReleaseChannel::Stable, cx);
            let http = FakeHttpClient::create(|_request| async move {
                let release = serde_json::json!({
                    "tag_name": "v0.2.0",
                    "assets": [{
                        "name": github_asset_name("zed", OS, ARCH)?,
                        "browser_download_url": "https://test.example/current",
                    }]
                });
                Ok(Response::new(release.to_string().into()))
            });
            cx.new(|cx| AutoUpdater::new(version, Client::new(http), cx))
        });
        let events = Rc::new(RefCell::new(Vec::new()));
        let _subscription = cx.update(|cx| {
            let events = events.clone();
            cx.subscribe(&updater, move |_, event: &AutoUpdateEvent, _| {
                events.borrow_mut().push(event.clone());
            })
        });

        updater.update(cx, |updater, cx| {
            updater.poll(UpdateCheckType::Automatic, cx)
        });
        cx.background_executor.run_until_parked();
        assert!(events.borrow().is_empty(), "automatic checks stay quiet");

        updater.update(cx, |updater, cx| updater.poll(UpdateCheckType::Manual, cx));
        cx.background_executor.run_until_parked();
        assert_eq!(
            *events.borrow(),
            vec![AutoUpdateEvent::UpToDate {
                version: Version::new(0, 2, 0)
            }]
        );
        updater.read_with(cx, |updater, _| {
            assert_eq!(updater.status(), AutoUpdateStatus::Idle);
        });
    }

    #[gpui::test]
    async fn test_auto_update_downloads(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();
        zlog::init_test();
        let release_available = Arc::new(AtomicBool::new(false));

        let signing_key = TestSigningKey::generate();
        let update_payload = "<fake-zed-update>";
        let update_signature = signing_key.sign(update_payload.as_bytes());

        let (dmg_tx, dmg_rx) = oneshot::channel::<String>();

        cx.update(|cx| {
            settings::init(cx);

            cx.set_global(db::AppDatabase::test_new());
            cx.set_global(UpdatePublicKeyOverride(signing_key.public_key_box.clone()));
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.set_user_settings(r#"{"auto_update":true}"#, cx).expect("opt in to mock updates");
            });

            let current_version = semver::Version::new(0, 100, 0);
            release_channel::init_test(current_version, ReleaseChannel::Stable, cx);

            let release_available = Arc::clone(&release_available);
            let dmg_rx = Arc::new(parking_lot::Mutex::new(Some(dmg_rx)));
            let fake_client_http = FakeHttpClient::create(move |req| {
                let release_available = release_available.load(atomic::Ordering::Relaxed);
                let dmg_rx = dmg_rx.clone();
                let update_signature = update_signature.clone();
                async move {
                    if req.uri().to_string() == format!("{GITHUB_RELEASES_API_URL}/latest") {
                        let (version, download_path) = if release_available {
                            ("v0.100.1", "new-download")
                        } else {
                            ("v0.100.0", "old-download")
                        };
                        let asset_name = github_asset_name("zed", OS, ARCH).unwrap();
                        let release = serde_json::json!({
                            "tag_name": version,
                            "assets": [
                                {
                                    "name": asset_name,
                                    "browser_download_url": format!("https://test.example/{download_path}"),
                                    "digest": format!("sha256:{:x}", Sha256::digest(update_payload.as_bytes())),
                                },
                                {
                                    "name": format!("{asset_name}.minisig"),
                                    "browser_download_url": format!("https://test.example/{download_path}.minisig"),
                                }
                            ],
                        });
                        Ok(Response::new(release.to_string().into()))
                    } else if req.uri().path() == "/new-download.minisig" {
                        Ok(Response::new(update_signature.into()))
                    } else if req.uri().path() == "/new-download" {
                        let dmg_rx = dmg_rx.lock().take().unwrap();
                        Ok(Response::new(dmg_rx.await.unwrap().into()))
                    } else {
                        Ok(Response::builder().status(404).body("".into()).unwrap())
                    }
                }
            });
            let client = Client::new(fake_client_http);
            crate::init(client, cx);
        });

        let auto_updater = cx.update(|cx| AutoUpdater::get(cx).expect("auto updater should exist"));

        cx.background_executor.run_until_parked();

        auto_updater.read_with(cx, |updater, _| {
            assert_eq!(updater.status(), AutoUpdateStatus::Idle);
            assert_eq!(updater.current_version(), semver::Version::new(0, 100, 0));
        });

        release_available.store(true, atomic::Ordering::SeqCst);
        cx.background_executor.advance_clock(POLL_INTERVAL);
        cx.background_executor.run_until_parked();

        cx.condition(&auto_updater, |updater, _| {
            matches!(updater.status(), AutoUpdateStatus::Downloading { .. })
        })
        .await;
        let status = auto_updater.read_with(cx, |updater, _| updater.status());
        assert_eq!(
            status,
            AutoUpdateStatus::Downloading {
                version: semver::Version::new(0, 100, 1),
                progress: None,
            }
        );

        let tmp_dir = Arc::new(tempdir().unwrap());

        cx.update(|cx| {
            let tmp_dir = tmp_dir.clone();
            cx.set_global(InstallOverride(Rc::new(move |target_path, _cx| {
                let tmp_dir = tmp_dir.clone();
                let dest_path = tmp_dir.path().join("zed");
                std::fs::copy(&target_path, &dest_path)?;
                Ok(Some(dest_path))
            })));
        });

        dmg_tx.send("<fake-zed-update>".to_owned()).unwrap();
        cx.condition(&auto_updater, |updater, _| {
            matches!(
                updater.status(),
                AutoUpdateStatus::Updated { .. } | AutoUpdateStatus::Errored { .. }
            )
        })
        .await;
        let status = auto_updater.read_with(cx, |updater, _| updater.status());
        assert_eq!(
            status,
            AutoUpdateStatus::Updated {
                version: semver::Version::new(0, 100, 1)
            }
        );
        let will_restart = cx.expect_restart();
        cx.update(|cx| cx.restart()).expect("restart was rejected");
        let (path, arguments) = will_restart.await.unwrap();
        assert!(arguments.is_empty());
        let path = path.unwrap();
        assert_eq!(path, tmp_dir.path().join("zed"));
        assert_eq!(std::fs::read_to_string(path).unwrap(), "<fake-zed-update>");
    }

    #[gpui::test]
    async fn test_download_release_reports_progress(cx: &mut TestAppContext) {
        cx.background_executor.allow_parking();

        let signing_key = TestSigningKey::generate();
        let body = vec![0u8; 20_000];
        let content_length = body.len();
        let digest = format!("{:x}", Sha256::digest(&body));
        let signature = signing_key.sign(&body);

        let client = FakeHttpClient::create(move |req| {
            let body = body.clone();
            let signature = signature.clone();
            async move {
                if req.uri().path() == "/download.minisig" {
                    return Ok(Response::builder().status(200).body(signature.into()).unwrap());
                }
                Ok(Response::builder()
                    .status(200)
                    .header(
                        http_client::http::header::CONTENT_LENGTH,
                        body.len().to_string(),
                    )
                    .body(body.into())
                    .unwrap())
            }
        });

        let temp_dir = tempdir().unwrap();
        let target_path = temp_dir.path().join("zed-download");
        let release = ReleaseAsset {
            version: "1.0.0".to_string(),
            url: "https://test.example/download".to_string(),
            digest: Some(digest),
            signature_url: Some("https://test.example/download.minisig".to_string()),
        };

        let reported = Rc::new(std::cell::RefCell::new(Vec::<f32>::new()));
        download_release(&target_path, release, &signing_key.public_key, client, {
            let reported = reported.clone();
            move |fraction| {
                if let Some(fraction) = fraction {
                    reported.borrow_mut().push(fraction);
                }
            }
        })
        .await
        .unwrap();

        let reported = reported.borrow();
        assert!(
            reported.len() >= 2,
            "expected progress to be reported across multiple reads, got {reported:?}"
        );
        assert_eq!(
            reported.last().copied(),
            Some(1.0),
            "download should finish at 100%"
        );
        for fraction in reported.iter() {
            assert!(
                (0.0..=1.0).contains(fraction),
                "progress {fraction} out of range"
            );
        }
        for pair in reported.windows(2) {
            assert!(
                pair[0] <= pair[1],
                "progress must not decrease: {reported:?}"
            );
        }

        let downloaded_len = std::fs::metadata(&target_path).unwrap().len();
        assert_eq!(downloaded_len, content_length as u64);
    }

    #[gpui::test]
    async fn test_download_release_without_content_length_reports_no_progress(
        cx: &mut TestAppContext,
    ) {
        cx.background_executor.allow_parking();

        let signing_key = TestSigningKey::generate();
        let body = vec![0u8; 20_000];
        let content_length = body.len();
        let digest = format!("{:x}", Sha256::digest(&body));
        let signature = signing_key.sign(&body);

        let client = FakeHttpClient::create(move |req| {
            let body = body.clone();
            let signature = signature.clone();
            async move {
                if req.uri().path() == "/download.minisig" {
                    return Ok(Response::builder().status(200).body(signature.into()).unwrap());
                }
                Ok(Response::builder().status(200).body(body.into()).unwrap())
            }
        });

        let temp_dir = tempdir().unwrap();
        let target_path = temp_dir.path().join("zed-download");
        let release = ReleaseAsset {
            version: "1.0.0".to_string(),
            url: "https://test.example/download".to_string(),
            digest: Some(digest),
            signature_url: Some("https://test.example/download.minisig".to_string()),
        };

        let reported = Rc::new(std::cell::RefCell::new(Vec::<Option<f32>>::new()));
        download_release(&target_path, release, &signing_key.public_key, client, {
            let reported = reported.clone();
            move |fraction| {
                reported.borrow_mut().push(fraction);
            }
        })
        .await
        .unwrap();

        assert!(
            reported.borrow().is_empty(),
            "progress should not be reported when the total size is unknown, got {:?}",
            reported.borrow()
        );

        let downloaded_len = std::fs::metadata(&target_path).unwrap().len();
        assert_eq!(downloaded_len, content_length as u64);
    }

    #[test]
    fn test_stable_does_not_update_when_fetched_version_is_not_higher() {
        let installed_version = semver::Version::new(1, 0, 0);
        let status = AutoUpdateStatus::Idle;
        let fetched_version = semver::Version::new(1, 0, 0);

        let newer_version = AutoUpdater::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.to_string(),
            status,
        );

        assert_eq!(newer_version.unwrap(), None);
    }

    #[test]
    fn test_stable_does_update_when_fetched_version_is_higher() {
        let installed_version = semver::Version::new(1, 0, 0);
        let status = AutoUpdateStatus::Idle;
        let fetched_version = semver::Version::new(1, 0, 1);

        let newer_version = AutoUpdater::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.to_string(),
            status,
        );

        assert_eq!(newer_version.unwrap(), Some(fetched_version));
    }

    #[test]
    fn test_stable_does_not_update_when_fetched_version_is_not_higher_than_cached() {
        let installed_version = semver::Version::new(1, 0, 0);
        let status = AutoUpdateStatus::Updated {
            version: semver::Version::new(1, 0, 1),
        };
        let fetched_version = semver::Version::new(1, 0, 1);

        let newer_version = AutoUpdater::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.to_string(),
            status,
        );

        assert_eq!(newer_version.unwrap(), None);
    }

    #[test]
    fn test_stable_does_update_when_fetched_version_is_higher_than_cached() {
        let installed_version = semver::Version::new(1, 0, 0);
        let status = AutoUpdateStatus::Updated {
            version: semver::Version::new(1, 0, 1),
        };
        let fetched_version = semver::Version::new(1, 0, 2);

        let newer_version = AutoUpdater::check_if_fetched_version_is_newer(
            installed_version,
            fetched_version.to_string(),
            status,
        );

        assert_eq!(newer_version.unwrap(), Some(fetched_version));
    }
}
