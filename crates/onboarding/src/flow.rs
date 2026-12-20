use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;

use agent_spi::{AgentProfileId, ProviderAvailability};
use db::kvp::KeyValueStore;
use fs::Fs;
use gpui::{
    Action, App, ClipboardItem, Context, Entity, Focusable, Global, IntoElement, KeyContext,
    Render, Subscription, Task, WeakEntity, Window,
};
use moon_credentials::CredentialStore;
use settings::SettingsStore;
use ui::prelude::*;

use super::agents_step::{AgentsStep, ProviderCard, provider_icon};
use super::keymap_step::{self, DetectedEditor, KeymapStep};
use super::progress::{
    OnboardingProgress, OnboardingStep, PROGRESS_KEY, availability_for, base_keymap_label,
    decide_unreadable, defaults_on_skip, first_ready_provider, ordered_provider_ids, previous_step,
    provider_display_name, write_choices,
};
use super::scene::{EventHandler, FirstLight, OnboardingEvent, OnboardingScene};
use super::theme_step::{self, ThemeStep};
use super::{FIRST_OPEN, Finish, ImportCursorSettings, ImportVsCodeSettings, Onboarding};

const DEEPSEEK_KEY: moon_credentials::CredentialKey<'static> = moon_credentials::CredentialKey {
    service: "moon.provider",
    account: "deepseek",
};

pub(super) struct Flow {
    progress: OnboardingProgress,
    credentials: Arc<dyn CredentialStore>,
    fs: Option<Arc<dyn Fs>>,
    provider_subscription: Option<agent_harness::probe::ProviderStatusSubscription>,
    status_watch: Option<Subscription>,
    deepseek_input: Option<Entity<ui_input::InputField>>,
    deepseek_saved: bool,
    output_for: Option<String>,
    save_failed: bool,
    sample_clicked: bool,
    step_entered_at: Instant,
    editors: Vec<DetectedEditor>,
    editor_scan: Option<Task<()>>,
    show_import_details: bool,
}

impl Flow {
    fn new(
        progress: OnboardingProgress,
        credentials: Arc<dyn CredentialStore>,
        fs: Option<Arc<dyn Fs>>,
    ) -> Self {
        Self {
            progress,
            credentials,
            fs,
            provider_subscription: None,
            status_watch: None,
            deepseek_input: None,
            deepseek_saved: false,
            output_for: None,
            save_failed: false,
            sample_clicked: false,
            step_entered_at: Instant::now(),
            editors: Vec::new(),
            editor_scan: None,
            show_import_details: false,
        }
    }

    fn duplicate(&self) -> Self {
        Self {
            progress: self.progress.clone(),
            credentials: Arc::clone(&self.credentials),
            fs: self.fs.clone(),
            provider_subscription: None,
            status_watch: None,
            deepseek_input: None,
            deepseek_saved: self.deepseek_saved,
            output_for: None,
            save_failed: false,
            sample_clicked: self.sample_clicked,
            step_entered_at: self.step_entered_at,
            editors: self.editors.clone(),
            editor_scan: None,
            show_import_details: self.show_import_details,
        }
    }
}

struct ActiveOnboarding(WeakEntity<Onboarding>);

impl Global for ActiveOnboarding {}

pub(super) fn load_progress(cx: &App) -> OnboardingProgress {
    match KeyValueStore::global(cx).read_kvp(PROGRESS_KEY) {
        Ok(Some(json)) => match serde_json::from_str(&json) {
            Ok(progress) => progress,
            Err(error) => {
                zlog::error!("onboarding progress could not be read: {error}");
                decide_unreadable(user_has_settings())
            }
        },
        Ok(None) => OnboardingProgress::default(),
        Err(error) => {
            zlog::error!("onboarding progress store failed: {error}");
            decide_unreadable(user_has_settings())
        }
    }
}

pub(super) fn mark_seen(cx: &App) {
    let store = KeyValueStore::global(cx);
    db::write_and_log(cx, move || async move {
        store
            .write_kvp(FIRST_OPEN.to_string(), "false".to_string())
            .await
    });
}

fn user_has_settings() -> bool {
    match std::fs::metadata(paths::settings_file()) {
        Ok(metadata) => metadata.is_file() && metadata.len() > 0,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
        Err(error) => {
            zlog::error!("could not read user settings while recovering onboarding: {error}");
            false
        }
    }
}

fn persist(progress: &OnboardingProgress, cx: &App) {
    let json = match serde_json::to_string(progress) {
        Ok(json) => json,
        Err(error) => {
            zlog::error!("failed to store onboarding progress: {error}");
            return;
        }
    };
    let store = KeyValueStore::global(cx);
    db::write_and_log(cx, move || async move {
        store.write_kvp(PROGRESS_KEY.to_string(), json).await
    });
}

fn apply_settings(progress: &OnboardingProgress, fs: &Option<Arc<dyn Fs>>, cx: &App) {
    let Some(fs) = fs.clone() else {
        return;
    };
    if !cx.has_global::<SettingsStore>() {
        return;
    }
    let progress = progress.clone();
    settings::update_settings_file(fs, cx, move |settings, _cx| {
        write_choices(&progress, settings);
    });
}

/// Subscribes the open onboarding page to provider probes. The egress test calls this
/// before it writes `onboarding-ready`, so the Agents step is part of that phase.
pub fn begin_agents_probe_for_egress(cx: &mut App) -> bool {
    let Some(active) = cx
        .try_global::<ActiveOnboarding>()
        .map(|global| global.0.clone())
    else {
        return false;
    };
    match active.update(cx, |onboarding, cx| onboarding.enter_agents(cx)) {
        Ok(()) => true,
        Err(error) => {
            zlog::error!("onboarding was gone before the agents probe: {error}");
            false
        }
    }
}

impl Onboarding {
    pub(super) fn new(workspace: &workspace::Workspace, cx: &mut App) -> Entity<Self> {
        let fs = workspace.project().read(cx).fs().clone();
        let font_family_cache = theme::FontFamilyCache::global(cx);
        let progress = load_progress(cx);
        let credentials: Arc<dyn CredentialStore> = Arc::new(moon_credentials::KeychainStore);
        let entity = cx.new(|cx| {
            cx.spawn(async move |this, cx| {
                font_family_cache.prefetch(cx).await;
                if let Err(error) = this.update(cx, |_, cx| cx.notify()) {
                    zlog::error!("onboarding closed before fonts finished loading: {error}");
                }
            })
            .detach();
            let mut page = Self {
                workspace: Some(workspace.weak_handle()),
                focus_handle: cx.focus_handle(),
                _settings_subscription: cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
                flow: Flow::new(progress, credentials, Some(fs)),
            };
            if matches!(
                page.step(),
                OnboardingStep::Agents | OnboardingStep::FirstLight
            ) {
                page.watch_providers(cx);
            }
            if page.step() == OnboardingStep::Keymap {
                page.scan_editors(cx);
            }
            page
        });
        cx.set_global(ActiveOnboarding(entity.downgrade()));
        entity
    }

    #[cfg(test)]
    pub(crate) fn open_for_test(
        credentials: Arc<dyn CredentialStore>,
        fs: Option<Arc<dyn Fs>>,
        cx: &mut App,
    ) -> Entity<Self> {
        let progress = load_progress(cx);
        let entity = cx.new(|cx| Self {
            workspace: None,
            focus_handle: cx.focus_handle(),
            _settings_subscription: cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            flow: Flow::new(progress, credentials, fs),
        });
        cx.set_global(ActiveOnboarding(entity.downgrade()));
        entity
    }

    pub(super) fn clone_for_split(&self, cx: &mut Context<Self>) -> Self {
        let mut cloned = Self {
            workspace: self.workspace.clone(),
            focus_handle: cx.focus_handle(),
            _settings_subscription: cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
            flow: self.flow.duplicate(),
        };
        if matches!(
            cloned.step(),
            OnboardingStep::Agents | OnboardingStep::FirstLight
        ) {
            cloned.watch_providers(cx);
        }
        cloned
    }

    pub(crate) fn step(&self) -> OnboardingStep {
        self.flow.progress.step
    }

    #[cfg(test)]
    pub(crate) fn progress(&self) -> &OnboardingProgress {
        &self.flow.progress
    }

    pub(crate) fn sample_project_available(&self) -> bool {
        false
    }

    fn persist_and_apply(&self, cx: &App) {
        persist(&self.flow.progress, cx);
        apply_settings(&self.flow.progress, &self.flow.fs, cx);
    }

    pub(crate) fn begin_setup(&mut self, cx: &mut Context<Self>) {
        if self.flow.progress.step != OnboardingStep::Welcome {
            return;
        }
        self.set_step(OnboardingStep::Theme);
        if self.flow.progress.theme.is_none() {
            self.flow.progress.theme = Some(theme::MOON_NOCTURNE_THEME.to_string());
        }
        self.persist_and_apply(cx);
        cx.notify();
    }

    pub(crate) fn continue_step(&mut self, cx: &mut Context<Self>) {
        match self.flow.progress.step {
            OnboardingStep::Welcome => self.begin_setup(cx),
            OnboardingStep::Theme => {
                self.set_step(OnboardingStep::Keymap);
                if self.flow.progress.keymap.is_none() {
                    self.flow.progress.keymap = Some("Moon".to_string());
                }
                self.scan_editors(cx);
                self.persist_and_apply(cx);
                cx.notify();
            }
            OnboardingStep::Keymap => self.enter_agents(cx),
            OnboardingStep::Agents => {
                self.set_step(OnboardingStep::FirstLight);
                self.sync_default_agent(cx);
                self.persist_and_apply(cx);
                cx.notify();
            }
            OnboardingStep::FirstLight => self.complete(cx),
        }
    }

    fn set_step(&mut self, step: OnboardingStep) {
        if self.flow.progress.step != step {
            self.flow.progress.step = step;
            self.flow.step_entered_at = Instant::now();
        }
    }

    pub(crate) fn go_back(&mut self, cx: &mut Context<Self>) {
        let Some(previous) = previous_step(self.step()) else {
            return;
        };
        if self.flow.progress.completed {
            return;
        }
        self.set_step(previous);
        if previous == OnboardingStep::Keymap {
            self.scan_editors(cx);
        }
        self.persist_and_apply(cx);
        cx.notify();
    }

    pub(crate) fn handle_event(
        &mut self,
        event: OnboardingEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            OnboardingEvent::BeginSetup => self.begin_setup(cx),
            OnboardingEvent::Continue => self.primary_action(window, cx),
            OnboardingEvent::Back => self.go_back(cx),
            OnboardingEvent::SkipSetup => self.skip_setup(cx),
            OnboardingEvent::ImportSettings => self.import_vscode(window, cx),
            OnboardingEvent::SelectTheme(name) => self.select_theme(name, Some(window), cx),
            OnboardingEvent::SetMatchSystemAppearance(enabled) => {
                self.flow.progress.match_system_appearance = enabled;
                self.persist_and_apply(cx);
                cx.notify();
            }
            OnboardingEvent::SetBufferFontSize(size) => {
                self.flow.progress.buffer_font_size = Some(size);
                self.persist_and_apply(cx);
                cx.notify();
            }
            OnboardingEvent::SelectImportSource(source) => self.select_import_source(source, cx),
            OnboardingEvent::SelectBaseKeymap(keymap) => self.select_keymap(keymap, cx),
            OnboardingEvent::SetInstallCli(enabled) => {
                self.flow.progress.install_cli = enabled;
                persist(&self.flow.progress, cx);
                cx.notify();
            }
            OnboardingEvent::ToggleImportDetails => {
                self.flow.show_import_details = !self.flow.show_import_details;
                cx.notify();
            }
            OnboardingEvent::SignIn(id) => self.sign_in(&id, cx),
            OnboardingEvent::HowToInstall(id) => self.how_to_install(&id, cx),
            OnboardingEvent::RetryProvider(id) => self.retry_provider(&id, cx),
            OnboardingEvent::CopyCommand(command) => {
                cx.write_to_clipboard(ClipboardItem::new_string(command));
            }
            OnboardingEvent::ToggleOutput(id) => self.toggle_output(&id, cx),
            OnboardingEvent::SaveDeepSeekKey => self.activate_deepseek_button(cx),
            OnboardingEvent::OpenFolder => self.open_folder(window, cx),
            OnboardingEvent::CloneRepository => self.clone_repository(window, cx),
            OnboardingEvent::ConnectRemote => self.connect_remote(window, cx),
            OnboardingEvent::OpenSample => self.open_sample_project(cx),
        }
    }

    pub(crate) fn select_import_source(&mut self, source: Option<String>, cx: &mut Context<Self>) {
        let keymap = match &source {
            Some(id) => self
                .flow
                .editors
                .iter()
                .find(|editor| &editor.id == id)
                .map(|editor| editor.base_keymap),
            None => Some("Moon"),
        };
        self.flow.progress.import_from = source;
        if let Some(keymap) = keymap {
            self.flow.progress.keymap = Some(keymap.to_string());
        }
        self.persist_and_apply(cx);
        cx.notify();
    }

    fn scan_editors(&mut self, cx: &mut Context<Self>) {
        if self.flow.editor_scan.is_some() || !self.flow.editors.is_empty() {
            return;
        }
        let scan = cx.background_spawn(async move { keymap_step::detect_editors() });
        self.flow.editor_scan = Some(cx.spawn(async move |this, cx| {
            let editors = scan.await;
            if let Err(error) = this.update(cx, |this, cx| {
                this.flow.editor_scan = None;
                this.flow.editors = editors;
                cx.notify();
            }) {
                zlog::error!("onboarding closed before the editor scan finished: {error}");
            }
        }));
    }

    /// Imports from the editor picked on the Keymap step and installs the `moon` command when
    /// the box is ticked. Other editors only set the base keymap.
    fn leave_keymap(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.flow.progress.import_from.as_deref() {
            Some("vscode") => {
                self.flow.progress.imported_vscode = true;
                window
                    .dispatch_action(ImportVsCodeSettings { skip_prompt: true }.boxed_clone(), cx);
            }
            Some("cursor") => {
                window
                    .dispatch_action(ImportCursorSettings { skip_prompt: true }.boxed_clone(), cx);
            }
            _ => {}
        }
        #[cfg(not(target_os = "windows"))]
        if self.flow.progress.install_cli {
            window.dispatch_action(install_cli::InstallCliBinary.boxed_clone(), cx);
        }
    }

    fn provider_status_for(&self, id: &str, cx: &App) -> ProviderAvailability {
        let source = agent_spi::provider_status(cx);
        availability_for(source.as_deref(), &AgentProfileId::new(id))
    }

    /// Copies the provider's login command so it can be run in a terminal, then probes again.
    pub(crate) fn sign_in(&mut self, id: &str, cx: &mut Context<Self>) {
        if let ProviderAvailability::NeedsAuth {
            login_command: Some(command),
        } = self.provider_status_for(id, cx)
        {
            cx.write_to_clipboard(ClipboardItem::new_string(command));
        }
        self.retry_provider(id, cx);
    }

    pub(crate) fn how_to_install(&mut self, id: &str, cx: &mut Context<Self>) {
        if let ProviderAvailability::NotInstalled {
            install_command,
            guide_url,
        } = self.provider_status_for(id, cx)
        {
            if let Some(url) = guide_url {
                cx.open_url(&url);
            } else if let Some(command) = install_command {
                cx.write_to_clipboard(ClipboardItem::new_string(command));
            }
        }
    }

    pub(crate) fn skip_setup(&mut self, cx: &mut Context<Self>) {
        if self.flow.progress.step == OnboardingStep::FirstLight || self.flow.progress.completed {
            return;
        }
        let source = agent_spi::provider_status(cx);
        self.flow.progress = defaults_on_skip(source.as_deref());
        self.flow.step_entered_at = Instant::now();
        self.watch_providers(cx);
        self.persist_and_apply(cx);
        cx.notify();
    }

    pub(crate) fn select_theme(
        &mut self,
        name: impl Into<String>,
        window: Option<&mut Window>,
        cx: &mut Context<Self>,
    ) {
        let name = name.into();
        self.flow.progress.theme = Some(name.clone());
        self.persist_and_apply(cx);
        if let Some(window) = window {
            window.dispatch_action(moon_actions::theme::SetMoonTheme { name }.boxed_clone(), cx);
        }
        cx.notify();
    }

    pub(crate) fn select_keymap(&mut self, keymap: &str, cx: &mut Context<Self>) {
        self.flow.progress.keymap = Some(keymap.to_string());
        self.persist_and_apply(cx);
        cx.notify();
    }

    pub(crate) fn import_vscode(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.flow.progress.imported_vscode = true;
        self.flow.progress.keymap = Some("VSCode".to_string());
        self.persist_and_apply(cx);
        window.dispatch_action(
            ImportVsCodeSettings { skip_prompt: false }.boxed_clone(),
            cx,
        );
        cx.notify();
    }

    pub(crate) fn enter_agents(&mut self, cx: &mut Context<Self>) {
        self.set_step(OnboardingStep::Agents);
        self.watch_providers(cx);
        self.persist_and_apply(cx);
        cx.notify();
    }

    fn watch_providers(&mut self, cx: &mut Context<Self>) {
        if self.step() == OnboardingStep::Agents {
            self.note_existing_deepseek_key();
        }
        let already_watching = self.flow.provider_subscription.is_some();
        if !already_watching {
            match agent_harness::probe::subscribe_provider_status(cx) {
                Ok(subscription) => self.flow.provider_subscription = Some(subscription),
                Err(error) => {
                    zlog::error!("provider probe subscription failed: {error}");
                }
            }
        } else if let Some(source) = agent_spi::provider_status(cx) {
            source.refresh(None);
        }
        if self.flow.status_watch.is_none() {
            let changes = agent_spi::ensure_provider_status_changes(cx);
            self.flow.status_watch = Some(cx.observe(&changes, |this, _, cx| {
                this.sync_default_agent(cx);
                cx.notify();
            }));
        }
        self.sync_default_agent(cx);
    }

    fn sync_default_agent(&mut self, cx: &App) {
        let Some(source) = agent_spi::provider_status(cx) else {
            return;
        };
        let Some(id) = first_ready_provider(source.as_ref()) else {
            return;
        };
        let name = id.as_str().to_string();
        if self.flow.progress.default_agent.as_deref() == Some(name.as_str()) {
            return;
        }
        self.flow.progress.default_agent = Some(name);
        persist(&self.flow.progress, cx);
    }

    pub(crate) fn provider_cards(&self, cx: &App) -> Vec<ProviderCard> {
        self.provider_rows(cx)
            .into_iter()
            .map(|row| ProviderCard {
                name: SharedString::from(provider_display_name(&row.id).to_string()),
                icon: provider_icon(&row.id),
                id: row.id,
                availability: row.availability,
            })
            .collect()
    }

    pub(crate) fn provider_rows(&self, cx: &App) -> Vec<ProviderRow> {
        let source = agent_spi::provider_status(cx);
        let extras = source
            .as_ref()
            .map(|source| {
                source
                    .all()
                    .into_iter()
                    .map(|(id, _)| id.as_str().to_string())
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        ordered_provider_ids(extras)
            .into_iter()
            .map(|id| {
                let profile = AgentProfileId::new(&id);
                let availability = availability_for(source.as_deref(), &profile);
                ProviderRow { id, availability }
            })
            .collect()
    }

    #[cfg(test)]
    pub(crate) fn agents_summary(&self, cx: &App) -> String {
        self.agents_overview(cx).ready_line()
    }

    #[cfg(test)]
    pub(crate) fn continue_label(&self, cx: &App) -> &'static str {
        self.agents_overview(cx).continue_label()
    }

    #[cfg(test)]
    fn agents_overview(&self, cx: &App) -> AgentsStep {
        AgentsStep {
            providers: self.provider_cards(cx),
            ..AgentsStep::default()
        }
    }

    pub(crate) fn retry_provider(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(source) = agent_spi::provider_status(cx) {
            let profile = AgentProfileId::new(id);
            source.refresh(Some(&profile));
        }
        cx.notify();
    }

    pub(crate) fn toggle_output(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.flow.output_for.as_deref() == Some(id) {
            self.flow.output_for = None;
        } else {
            self.flow.output_for = Some(id.to_string());
        }
        cx.notify();
    }

    fn note_existing_deepseek_key(&mut self) {
        if self.flow.deepseek_saved {
            return;
        }
        match self.flow.credentials.exists(&DEEPSEEK_KEY) {
            Ok(true) => self.flow.deepseek_saved = true,
            Ok(false) => {}
            Err(error) => {
                zlog::error!("failed to read DeepSeek key presence: {error}");
            }
        }
    }

    fn save_deepseek_key(&mut self, draft: &str, cx: &mut Context<Self>) {
        let draft = draft.trim();
        if draft.is_empty() {
            return;
        }
        match self.flow.credentials.write(&DEEPSEEK_KEY, draft.as_bytes()) {
            Ok(()) => {
                self.flow.deepseek_input = None;
                self.flow.deepseek_saved = true;
                self.flow.save_failed = false;
                if let Some(source) = agent_spi::provider_status(cx) {
                    let id = AgentProfileId::new("dsh-native");
                    source.refresh(Some(&id));
                }
                cx.notify();
            }
            Err(error) => {
                self.flow.save_failed = true;
                cx.notify();
                zlog::error!("failed to save DeepSeek key: {error}");
            }
        }
    }

    pub(crate) fn activate_deepseek_button(&mut self, cx: &mut Context<Self>) {
        if self.flow.deepseek_saved {
            self.flow.deepseek_saved = false;
            self.flow.deepseek_input = None;
            self.flow.save_failed = false;
            cx.notify();
        } else if let Some(input) = &self.flow.deepseek_input {
            let draft = input.read(cx).text(cx);
            self.save_deepseek_key(&draft, cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn deepseek_action_label(&self) -> &'static str {
        if self.flow.deepseek_saved {
            "Replace"
        } else {
            "Save"
        }
    }

    #[cfg(test)]
    pub(crate) fn shows_deepseek_key(&self, cx: &App) -> bool {
        self.provider_rows(cx)
            .into_iter()
            .any(|row| show_key_field(&row.id, self.flow.deepseek_saved, &row.availability))
    }

    pub(crate) fn complete(&mut self, cx: &mut Context<Self>) {
        if self.flow.progress.completed {
            return;
        }
        self.flow.progress.completed = true;
        self.set_step(OnboardingStep::FirstLight);
        persist(&self.flow.progress, cx);
        mark_seen(cx);
        apply_settings(&self.flow.progress, &self.flow.fs, cx);
        cx.notify();
    }

    /// Closing First light without opening anything finishes setup and lands on Home, rather
    /// than leaving an empty workspace behind.
    pub(crate) fn dismissed(&self, cx: &mut App) {
        let progress = &self.flow.progress;
        if progress.completed || progress.step != OnboardingStep::FirstLight {
            return;
        }
        let completed = OnboardingProgress {
            completed: true,
            ..progress.clone()
        };
        persist(&completed, cx);
        mark_seen(cx);
        cx.defer(|cx| cx.dispatch_action(&moon_actions::workspace::OpenHome));
    }

    pub(crate) fn primary_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.flow.progress.step {
            OnboardingStep::FirstLight => self.open_folder(window, cx),
            OnboardingStep::Keymap => {
                self.leave_keymap(window, cx);
                self.continue_step(cx);
            }
            _ => self.continue_step(cx),
        }
    }

    pub(crate) fn open_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.complete(cx);
        window.dispatch_action(
            workspace::Open {
                create_new_window: None,
            }
            .boxed_clone(),
            cx,
        );
    }

    pub(crate) fn clone_repository(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.complete(cx);
        window.dispatch_action(git::Clone.boxed_clone(), cx);
    }

    pub(crate) fn connect_remote(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.complete(cx);
        window.dispatch_action(moon_actions::OpenRemote::default().boxed_clone(), cx);
    }

    pub(crate) fn open_sample_project(&mut self, cx: &mut Context<Self>) {
        self.flow.sample_clicked = true;
        cx.notify();
    }

    #[cfg(test)]
    pub(crate) fn sample_was_clicked(&self) -> bool {
        self.flow.sample_clicked
    }
}

pub(crate) struct ProviderRow {
    pub id: String,
    pub availability: ProviderAvailability,
}

fn show_key_field(id: &str, saved: bool, availability: &ProviderAvailability) -> bool {
    id == "dsh-native"
        && (saved
            || availability.is_ready()
            || matches!(
                availability,
                ProviderAvailability::NeedsKey
                    | ProviderAvailability::Detecting
                    | ProviderAvailability::CheckingVersion
            ))
}

pub(super) fn render(
    this: &mut Onboarding,
    window: &mut Window,
    cx: &mut Context<Onboarding>,
) -> impl IntoElement {
    let step = this.step();
    let providers = this.provider_cards(cx);
    let deepseek_input = if step == OnboardingStep::Agents
        && !this.flow.deepseek_saved
        && providers
            .iter()
            .any(|card| show_key_field(&card.id, false, &card.availability))
    {
        Some(
            this.flow
                .deepseek_input
                .get_or_insert_with(|| {
                    cx.new(|cx| {
                        ui_input::InputField::new(window, cx, "DeepSeek API key").masked(true)
                    })
                })
                .clone(),
        )
    } else {
        None
    };
    let progress = &this.flow.progress;
    let agents = AgentsStep {
        providers,
        deepseek_input,
        deepseek_saved: this.flow.deepseek_saved,
        deepseek_save_failed: this.flow.save_failed,
        output_for: this.flow.output_for.clone(),
    };
    let first_light = FirstLight {
        summary: first_light_summary(progress, &agents),
        sample_available: this.sample_project_available(),
    };
    let scene = OnboardingScene {
        step,
        since_step: this.flow.step_entered_at.elapsed(),
        reduce_motion: ui::reduced(cx),
        theme: ThemeStep {
            selected: progress.theme.clone(),
            match_system_appearance: progress.match_system_appearance,
            buffer_font_size: progress
                .buffer_font_size
                .unwrap_or(theme_step::DEFAULT_FONT_SIZE),
        },
        keymap: KeymapStep {
            editors: this.flow.editors.clone(),
            import_from: progress.import_from.clone(),
            base_keymap: progress
                .keymap
                .clone()
                .unwrap_or_else(|| "Moon".to_string()),
            install_cli: progress.install_cli,
            show_import_details: this.flow.show_import_details,
            scanning: this.flow.editor_scan.is_some(),
        },
        agents,
        first_light,
        on_event: Some(event_handler(cx.weak_entity())),
    };
    if scene.is_animating() {
        window.request_animation_frame();
    }

    div()
        .image_cache(gpui::retain_all("onboarding-page"))
        .key_context({
            let mut context = KeyContext::new_with_defaults();
            context.add("Onboarding");
            context.add("menu");
            context
        })
        .track_focus(&this.focus_handle)
        .size_full()
        .on_action(cx.listener(|this, _: &Finish, window, cx| this.primary_action(window, cx)))
        .child(scene)
}

pub fn welcome_headline() -> Headline {
    Headline::new(ui_text::text!(
        id = "onboarding.welcome.title",
        "Code by moonlight."
    ))
    .size(HeadlineSize::Medium)
}

fn event_handler(page: WeakEntity<Onboarding>) -> EventHandler {
    Rc::new(move |event, window, cx| {
        let event = event.clone();
        if let Err(error) = page.update(cx, |page, cx| page.handle_event(event, window, cx)) {
            zlog::error!("onboarding closed before it handled a click: {error}");
        }
    })
}

/// "Nocturne · VS Code keymap · 4 agents ready" under the First light title.
pub(crate) fn first_light_summary(
    progress: &OnboardingProgress,
    agents: &AgentsStep,
) -> Vec<SharedString> {
    let theme = progress
        .theme
        .as_deref()
        .unwrap_or(theme::MOON_NOCTURNE_THEME);
    let theme = theme.strip_prefix("Moon ").unwrap_or(theme);
    let keymap = base_keymap_label(progress.keymap.as_deref().unwrap_or("Moon"));
    vec![
        SharedString::from(theme.to_string()),
        SharedString::from(format!("{keymap} keymap")),
        SharedString::from(agents.ready_line()),
    ]
}

impl Render for Onboarding {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        render(self, window, cx)
    }
}

impl Focusable for Onboarding {
    fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use agent_spi::{AgentProfileId, ProviderAvailability, ProviderProbe};
    use async_trait::async_trait;
    use gpui::TestAppContext;
    use moon_credentials::MemoryStore;
    use settings::Settings;

    use super::super::progress::{
        OnboardingProgress, OnboardingStep, PROGRESS_KEY, STEPS, step_label,
    };
    use super::*;

    struct DelayedProbe {
        delay: Duration,
        result: ProviderAvailability,
    }

    #[async_trait]
    impl ProviderProbe for DelayedProbe {
        async fn probe(&self, cancel: agent_spi::CancellationToken) -> ProviderAvailability {
            tokio::select! {
                () = cancel.cancelled() => ProviderAvailability::Error {
                    exit_code: None,
                    output_tail: Vec::new(),
                },
                () = tokio::time::sleep(self.delay) => self.result.clone(),
            }
        }
    }

    fn ready(version: &str) -> ProviderAvailability {
        ProviderAvailability::Ready {
            version: Some(version.to_string()),
            account_masked: None,
        }
    }

    fn register_probe(
        cx: &mut App,
        id: &'static str,
        priority: i32,
        probe: Arc<dyn ProviderProbe>,
    ) {
        let registry = agent_spi::ensure_agent_registry(cx);
        registry.insert(
            agent_spi::HarnessDescriptor::new(id, id, move || {
                Arc::new(agent_harness::profiles::UnavailableHarness(
                    AgentProfileId::from(id),
                ))
            })
            .with_priority(priority)
            .with_probe(probe),
        );
    }

    fn fresh_page(cx: &mut App, fs: Option<Arc<dyn Fs>>) -> Entity<Onboarding> {
        cx.set_global(db::AppDatabase::test_new());
        Onboarding::open_for_test(Arc::new(MemoryStore::default()), fs, cx)
    }

    #[gpui::test]
    fn setup_walks_five_steps_without_a_profile(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let page = fresh_page(cx, None);
            page.update(cx, |page, cx| {
                assert_eq!(
                    STEPS.map(step_label),
                    ["Welcome", "Theme", "Keymap", "Agents", "First light"]
                );
                assert_eq!(page.step(), OnboardingStep::Welcome);
                page.begin_setup(cx);
                assert_eq!(page.step(), OnboardingStep::Theme);
                assert_eq!(
                    page.progress().theme.as_deref(),
                    Some(theme::MOON_NOCTURNE_THEME)
                );
                page.continue_step(cx);
                assert_eq!(page.step(), OnboardingStep::Keymap);
                page.continue_step(cx);
                assert_eq!(page.step(), OnboardingStep::Agents);
                page.continue_step(cx);
                assert_eq!(page.step(), OnboardingStep::FirstLight);
                assert!(!page.progress().completed);
                page.open_sample_project(cx);
                assert!(page.sample_was_clicked());
                assert!(!page.sample_project_available());
                assert!(!page.progress().completed);
            });
        });
    }

    #[gpui::test]
    fn back_returns_to_the_previous_step_and_import_sets_the_keymap(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let page = fresh_page(cx, None);
            page.update(cx, |page, cx| {
                page.go_back(cx);
                assert_eq!(page.step(), OnboardingStep::Welcome);
                page.begin_setup(cx);
                page.continue_step(cx);
                assert_eq!(page.step(), OnboardingStep::Keymap);
                page.flow.editors = vec![DetectedEditor {
                    id: "vscode".to_string(),
                    name: "VS Code".into(),
                    detail: "2 settings".into(),
                    icon: IconName::EditorVsCode,
                    base_keymap: "VSCode",
                }];
                page.select_import_source(Some("vscode".to_string()), cx);
                assert_eq!(page.progress().keymap.as_deref(), Some("VSCode"));
                page.select_import_source(None, cx);
                assert_eq!(page.progress().keymap.as_deref(), Some("Moon"));
                assert_eq!(page.progress().import_from, None);
                page.go_back(cx);
                assert_eq!(page.step(), OnboardingStep::Theme);
            });
        });
    }

    #[gpui::test]
    fn closing_first_light_completes_setup(cx: &mut TestAppContext) {
        let page = cx.update(|cx| {
            let page = fresh_page(cx, None);
            page.update(cx, |page, cx| {
                page.dismissed(cx);
                page.begin_setup(cx);
                page.skip_setup(cx);
                assert_eq!(page.step(), OnboardingStep::FirstLight);
            });
            page
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(!load_progress(cx).completed);
            page.update(cx, |page, cx| page.dismissed(cx));
        });
        cx.run_until_parked();
        cx.update(|cx| assert!(load_progress(cx).completed));
    }

    #[gpui::test]
    fn resume_reopens_the_saved_step(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(db::AppDatabase::test_new());
            let progress = OnboardingProgress {
                step: OnboardingStep::Keymap,
                keymap: Some("Moon".to_string()),
                ..OnboardingProgress::default()
            };
            let json = serde_json::to_string(&progress).expect("serialize progress");
            let store = db::kvp::KeyValueStore::global(cx);
            cx.background_spawn(async move {
                store
                    .write_kvp(PROGRESS_KEY.to_string(), json)
                    .await
                    .expect("write progress");
            })
            .detach();
        });
        cx.run_until_parked();
        cx.update(|cx| {
            assert_eq!(load_progress(cx).step, OnboardingStep::Keymap);
            let page = Onboarding::open_for_test(Arc::new(MemoryStore::default()), None, cx);
            assert_eq!(page.read(cx).step(), OnboardingStep::Keymap);
        });
    }

    #[gpui::test]
    fn skip_applies_nocturne_and_the_moon_keymap(cx: &mut TestAppContext) {
        let fs = fs::FakeFs::new(cx.executor());
        cx.update(|cx| {
            cx.set_global(db::AppDatabase::test_new());
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::ThemeSettings::register(cx);
            let page =
                Onboarding::open_for_test(Arc::new(MemoryStore::default()), Some(fs.clone()), cx);
            page.update(cx, |page, cx| {
                page.begin_setup(cx);
                page.select_theme(theme::MOON_ECLIPSE_THEME, None, cx);
                page.skip_setup(cx);
                assert_eq!(page.step(), OnboardingStep::FirstLight);
                assert_eq!(
                    page.progress().theme.as_deref(),
                    Some(theme::MOON_NOCTURNE_THEME)
                );
                assert_eq!(page.progress().keymap.as_deref(), Some("Moon"));
            });
        });
        cx.run_until_parked();
        cx.update(|cx| {
            let theme_name = theme_settings::ThemeSettings::get_global(cx)
                .theme
                .name(theme::Appearance::Dark);
            assert_eq!(theme_name.0.as_ref(), theme::MOON_NOCTURNE_THEME);
            assert_eq!(
                *settings::BaseKeymap::get_global(cx),
                settings::BaseKeymap::Zed
            );
        });
    }

    #[gpui::test]
    fn continue_from_agents_does_not_wait_for_probes(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        cx.update(|cx| {
            cx.set_global(db::AppDatabase::test_new());
            register_probe(
                cx,
                "claude-code",
                agent_spi::provider_priority::CLAUDE_CODE,
                Arc::new(DelayedProbe {
                    delay: Duration::from_millis(200),
                    result: ready("2.1.4"),
                }),
            );
            register_probe(
                cx,
                "codex",
                agent_spi::provider_priority::CODEX,
                Arc::new(DelayedProbe {
                    delay: Duration::from_millis(200),
                    result: ready("0.42.0"),
                }),
            );
            register_probe(
                cx,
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
            register_probe(
                cx,
                "dsh-native",
                agent_spi::provider_priority::DEEPSEEK,
                Arc::new(DelayedProbe {
                    delay: Duration::from_millis(50),
                    result: ProviderAvailability::NeedsKey,
                }),
            );
        });
        let skipped = cx.update(|cx| {
            let page = Onboarding::open_for_test(Arc::new(MemoryStore::default()), None, cx);
            page.update(cx, |page, cx| {
                page.begin_setup(cx);
                page.skip_setup(cx);
                assert!(page.flow.provider_subscription.is_some());
                assert_eq!(page.step(), OnboardingStep::FirstLight);
            });
            page
        });
        let page = cx.update(|cx| {
            let page = Onboarding::open_for_test(Arc::new(MemoryStore::default()), None, cx);
            page.update(cx, |page, cx| {
                page.enter_agents(cx);
                assert_eq!(page.continue_label(cx), "Continue without agents");
                page.continue_step(cx);
                assert_eq!(page.step(), OnboardingStep::FirstLight);
            });
            page
        });

        let started = Instant::now();
        let mut saw_two = false;
        while started.elapsed() < Duration::from_secs(3) {
            cx.run_until_parked();
            let summary = cx.update(|cx| page.update(cx, |page, cx| page.agents_summary(cx)));
            if summary == "2 agents ready" {
                saw_two = true;
                break;
            }
            cx.executor().advance_clock(Duration::from_millis(20));
            std::thread::yield_now();
        }
        assert!(saw_two, "expected 2 agents ready within 3s");
        cx.update(|cx| {
            assert_eq!(
                skipped.read(cx).progress().default_agent.as_deref(),
                Some("claude-code")
            )
        });
        cx.update(|cx| {
            page.update(cx, |page, cx| {
                assert_eq!(page.step(), OnboardingStep::FirstLight);
                assert_eq!(
                    page.progress().default_agent.as_deref(),
                    Some("claude-code")
                );
                let rows = page.provider_rows(cx);
                let ready = |id: &str| {
                    rows.iter()
                        .find(|row| row.id == id)
                        .is_some_and(|row| row.availability.is_ready())
                };
                assert!(ready("claude-code"));
                assert!(ready("codex"));
            });
        });
    }

    #[gpui::test]
    fn deepseek_key_is_stored_masked_and_left_out_of_progress(cx: &mut TestAppContext) {
        cx.executor().allow_parking();
        let store = Arc::new(MemoryStore::default());
        let page = cx.update(|cx| {
            cx.set_global(db::AppDatabase::test_new());
            register_probe(
                cx,
                "dsh-native",
                agent_spi::provider_priority::DEEPSEEK,
                Arc::new(DelayedProbe {
                    delay: Duration::from_millis(50),
                    result: ProviderAvailability::NeedsKey,
                }),
            );
            let page = Onboarding::open_for_test(store.clone(), None, cx);
            page.update(cx, |page, cx| {
                page.enter_agents(cx);
                assert!(page.shows_deepseek_key(cx));
                page.save_deepseek_key("sk-test", cx);
                assert!(page.flow.deepseek_saved && page.flow.deepseek_input.is_none());
                assert_eq!(page.deepseek_action_label(), "Replace");
                let json = serde_json::to_string(page.progress()).expect("progress json");
                assert!(!json.contains("sk-test"));
                page.activate_deepseek_button(cx);
                assert_eq!(page.deepseek_action_label(), "Save");
                assert!(show_key_field(
                    "dsh-native",
                    page.flow.deepseek_saved,
                    &ready("1")
                ));
                assert!(page.flow.deepseek_input.is_none());
            });
            page
        });
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(3) {
            cx.run_until_parked();
            let settled = cx.update(|cx| {
                page.update(cx, |page, cx| {
                    page.provider_rows(cx).iter().any(|row| {
                        row.id == "dsh-native"
                            && matches!(row.availability, ProviderAvailability::NeedsKey)
                    })
                })
            });
            if settled {
                break;
            }
            cx.executor().advance_clock(Duration::from_millis(20));
            std::thread::yield_now();
        }
        drop(page);
        cx.update(|cx| {
            let resumed = Onboarding::open_for_test(store.clone(), None, cx);
            resumed.update(cx, |page, cx| {
                assert_eq!(page.step(), OnboardingStep::Agents);
                page.watch_providers(cx);
                assert_eq!(page.deepseek_action_label(), "Replace");
                assert!(page.flow.deepseek_input.is_none());
            });
        });
        let saved = store
            .read(&DEEPSEEK_KEY)
            .expect("credential store")
            .expect("saved key");
        assert_eq!(saved.as_slice(), b"sk-test");
    }
}
