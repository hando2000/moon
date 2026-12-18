use std::sync::Arc;

use agent_spi::{AgentProfileId, ProviderAvailability};
use db::kvp::KeyValueStore;
use fs::Fs;
use gpui::{
    Action, AnyElement, App, Context, Entity, Focusable, Global, IntoElement, KeyContext, Render,
    ScrollHandle, StatefulInteractiveElement, Subscription, WeakEntity, Window,
};
use moon_credentials::CredentialStore;
use settings::SettingsStore;
use ui::{WithScrollbar as _, prelude::*};

use super::progress::{
    OnboardingProgress, OnboardingStep, PROGRESS_KEY, STEPS, availability_for, decide_unreadable,
    defaults_on_skip, first_ready_provider, ordered_provider_ids, provider_display_name,
    ready_summary, step_label, write_choices,
};
use super::{FIRST_OPEN, Finish, ImportVsCodeSettings, Onboarding};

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
                scroll_handle: ScrollHandle::new(),
                _settings_subscription: cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
                flow: Flow::new(progress, credentials, Some(fs)),
            };
            if matches!(
                page.step(),
                OnboardingStep::Agents | OnboardingStep::FirstLight
            ) {
                page.watch_providers(cx);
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
            scroll_handle: ScrollHandle::new(),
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
            scroll_handle: ScrollHandle::new(),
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
        self.flow.progress.step = OnboardingStep::Theme;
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
                self.flow.progress.step = OnboardingStep::Keymap;
                if self.flow.progress.keymap.is_none() {
                    self.flow.progress.keymap = Some("Moon".to_string());
                }
                self.persist_and_apply(cx);
                cx.notify();
            }
            OnboardingStep::Keymap => self.enter_agents(cx),
            OnboardingStep::Agents => {
                self.flow.progress.step = OnboardingStep::FirstLight;
                self.sync_default_agent(cx);
                self.persist_and_apply(cx);
                cx.notify();
            }
            OnboardingStep::FirstLight => self.complete(cx),
        }
    }

    pub(crate) fn skip_setup(&mut self, cx: &mut Context<Self>) {
        if self.flow.progress.step == OnboardingStep::FirstLight || self.flow.progress.completed {
            return;
        }
        let source = agent_spi::provider_status(cx);
        self.flow.progress = defaults_on_skip(source.as_deref());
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
        self.flow.progress.step = OnboardingStep::Agents;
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

    pub(crate) fn agents_summary(&self, cx: &App) -> String {
        let rows = self.provider_rows(cx);
        let ready = rows
            .iter()
            .filter(|row| row.availability.is_ready())
            .count();
        let detecting = rows.iter().any(|row| {
            matches!(
                row.availability,
                ProviderAvailability::Detecting | ProviderAvailability::CheckingVersion
            )
        });
        if ready == 0 && detecting {
            "Checking agents".to_string()
        } else {
            ready_summary(ready)
        }
    }

    pub(crate) fn continue_label(&self, cx: &App) -> &'static str {
        if self.flow.progress.step == OnboardingStep::Agents && self.ready_count(cx) == 0 {
            "Continue without agents"
        } else {
            "Continue"
        }
    }

    fn ready_count(&self, cx: &App) -> usize {
        self.provider_rows(cx)
            .iter()
            .filter(|row| row.availability.is_ready())
            .count()
    }

    pub(crate) fn retry_provider(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(source) = agent_spi::provider_status(cx) {
            let profile = AgentProfileId::new(id);
            source.refresh(Some(&profile));
        }
        cx.notify();
    }

    pub(crate) fn skip_provider(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(source) = agent_spi::provider_status(cx) {
            let profile = AgentProfileId::new(id);
            source.skip(&profile, true);
        }
        if !self
            .flow
            .progress
            .skipped_providers
            .iter()
            .any(|existing| existing == id)
        {
            self.flow.progress.skipped_providers.push(id.to_string());
        }
        self.persist_and_apply(cx);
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
        self.flow.progress.step = OnboardingStep::FirstLight;
        persist(&self.flow.progress, cx);
        mark_seen(cx);
        apply_settings(&self.flow.progress, &self.flow.fs, cx);
        cx.notify();
    }

    pub(crate) fn primary_action(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.flow.progress.step == OnboardingStep::FirstLight {
            self.open_folder(window, cx);
        } else {
            self.continue_step(cx);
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

fn status_line(availability: &ProviderAvailability) -> String {
    match availability {
        ProviderAvailability::Detecting | ProviderAvailability::CheckingVersion => {
            "Checking".to_string()
        }
        ProviderAvailability::Ready {
            version,
            account_masked,
        } => match (account_masked.as_deref(), version.as_deref()) {
            (Some(account), Some(version)) => format!("Ready {account} {version}"),
            (Some(account), None) => format!("Ready {account}"),
            (None, Some(version)) => format!("Ready {version}"),
            (None, None) => "Ready".to_string(),
        },
        ProviderAvailability::NeedsAuth { .. } => "Sign in".to_string(),
        ProviderAvailability::NotInstalled { .. } => "Not installed".to_string(),
        ProviderAvailability::Outdated { current, minimum } => {
            format!("Outdated {current} (needs {minimum})")
        }
        ProviderAvailability::NeedsKey => "Needs a key".to_string(),
        ProviderAvailability::Error { exit_code, .. } => match exit_code {
            Some(code) => format!("Error (exit {code})"),
            None => "Error".to_string(),
        },
        ProviderAvailability::Skipped => "Skipped".to_string(),
    }
}

fn command_line(availability: &ProviderAvailability) -> Option<&str> {
    match availability {
        ProviderAvailability::NeedsAuth { login_command } => login_command.as_deref(),
        ProviderAvailability::NotInstalled {
            install_command, ..
        } => install_command.as_deref(),
        _ => None,
    }
}

pub(super) fn render(
    this: &mut Onboarding,
    window: &mut Window,
    cx: &mut Context<Onboarding>,
) -> impl IntoElement {
    let step = this.step();
    let summary = this.agents_summary(cx);
    let continue_label = this.continue_label(cx);
    let rows = this.provider_rows(cx);
    let deepseek_input = if step == OnboardingStep::Agents
        && !this.flow.deepseek_saved
        && rows
            .iter()
            .any(|row| show_key_field(&row.id, false, &row.availability))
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
    let save_failed = this.flow.save_failed;
    let deepseek_action = this.deepseek_action_label();
    let saved = this.flow.deepseek_saved;
    let output_for = this.flow.output_for.clone();
    let selected_theme = this.flow.progress.theme.clone();
    let selected_keymap = this.flow.progress.keymap.clone();
    let sample_ready = this.sample_project_available();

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
        .bg(cx.theme().colors().editor_background)
        .on_action(cx.listener(|this, _: &Finish, window, cx| this.primary_action(window, cx)))
        .vertical_scrollbar_for(&this.scroll_handle, window, cx)
        .child(
            h_flex()
                .id("onboarding-split")
                .size_full()
                .child(
                    v_flex()
                        .id("onboarding-steps")
                        .w(px(420.))
                        .h_full()
                        .p_4()
                        .gap_3()
                        .overflow_y_scroll()
                        .track_scroll(&this.scroll_handle)
                        .child(stepper(step))
                        .child(step_body(
                            step,
                            &summary,
                            continue_label,
                            &rows,
                            &deepseek_input,
                            save_failed,
                            deepseek_action,
                            saved,
                            output_for.as_deref(),
                            selected_theme.as_deref(),
                            selected_keymap.as_deref(),
                            sample_ready,
                            cx,
                        )),
                )
                .child(div().flex_1().h_full().p_8().when(
                    step == OnboardingStep::Agents,
                    |pane| {
                        pane.child(
                            Label::new(ui_text::text!(
                                id = "onboarding.agents.illustration",
                                "Your satellites."
                            ))
                            .size(LabelSize::Large)
                            .color(Color::Muted),
                        )
                    },
                )),
        )
}

fn stepper(current: OnboardingStep) -> impl IntoElement {
    h_flex().gap_2().children(STEPS.map(|step| {
        Label::new(step_label(step))
            .size(LabelSize::Small)
            .color(if step == current {
                Color::Accent
            } else {
                Color::Muted
            })
    }))
}

#[allow(clippy::too_many_arguments)]
fn step_body(
    step: OnboardingStep,
    summary: &str,
    continue_label: &'static str,
    rows: &[ProviderRow],
    deepseek_input: &Option<Entity<ui_input::InputField>>,
    save_failed: bool,
    deepseek_action: &'static str,
    saved: bool,
    output_for: Option<&str>,
    selected_theme: Option<&str>,
    selected_keymap: Option<&str>,
    sample_ready: bool,
    cx: &mut Context<Onboarding>,
) -> AnyElement {
    match step {
        OnboardingStep::Welcome => welcome_step(cx).into_any_element(),
        OnboardingStep::Theme => theme_step(selected_theme, cx).into_any_element(),
        OnboardingStep::Keymap => keymap_step(selected_keymap, cx).into_any_element(),
        OnboardingStep::Agents => agents_step(
            summary,
            continue_label,
            rows,
            deepseek_input,
            save_failed,
            deepseek_action,
            saved,
            output_for,
            cx,
        )
        .into_any_element(),
        OnboardingStep::FirstLight => {
            first_light_step(summary, sample_ready, cx).into_any_element()
        }
    }
}

pub fn welcome_headline() -> Headline {
    Headline::new(ui_text::text!(
        id = "onboarding.welcome.title",
        "Code by moonlight."
    ))
    .size(HeadlineSize::Medium)
}

fn welcome_step(cx: &mut Context<Onboarding>) -> impl IntoElement {
    v_flex()
        .gap_3()
        .child(welcome_headline())
        .child(
            Button::new(
                "begin-setup",
                ui_text::text!(id = "onboarding.welcome.cta", "Begin setup"),
            )
            .style(ButtonStyle::PrimaryHuman)
            .on_click(cx.listener(|this, _, _, cx| this.begin_setup(cx))),
        )
        .child(skip_button(cx))
}

fn theme_step(selected: Option<&str>, cx: &mut Context<Onboarding>) -> impl IntoElement {
    let themes = [
        theme::MOON_NOCTURNE_THEME,
        theme::MOON_DAYMOON_THEME,
        theme::MOON_ECLIPSE_THEME,
    ];
    v_flex()
        .gap_2()
        .child(Label::new("Theme").size(LabelSize::Small))
        .children(themes.map(|name| {
            let chosen = selected == Some(name);
            Button::new(
                SharedString::from(format!("theme-{name}")),
                name.to_string(),
            )
            .style(if chosen {
                ButtonStyle::Filled
            } else {
                ButtonStyle::Secondary
            })
            .on_click(cx.listener(move |this, _, window, cx| {
                this.select_theme(name, Some(window), cx);
            }))
        }))
        .child(continue_button(cx))
        .child(skip_button(cx))
}

fn keymap_step(selected: Option<&str>, cx: &mut Context<Onboarding>) -> impl IntoElement {
    v_flex()
        .gap_2()
        .child(Label::new("Keymap").size(LabelSize::Small))
        .child(
            Button::new("keymap-moon", "Moon")
                .style(if selected == Some("Moon") {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Secondary
                })
                .on_click(cx.listener(|this, _, _, cx| this.select_keymap("Moon", cx))),
        )
        .child(
            Button::new("keymap-vscode", "Import VS Code")
                .style(if selected == Some("VSCode") {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Secondary
                })
                .on_click(cx.listener(|this, _, window, cx| this.import_vscode(window, cx))),
        )
        .child(continue_button(cx))
        .child(skip_button(cx))
}

#[allow(clippy::too_many_arguments)]
fn agents_step(
    summary: &str,
    continue_label: &'static str,
    rows: &[ProviderRow],
    deepseek_input: &Option<Entity<ui_input::InputField>>,
    save_failed: bool,
    deepseek_action: &'static str,
    saved: bool,
    output_for: Option<&str>,
    cx: &mut Context<Onboarding>,
) -> impl IntoElement {
    v_flex()
        .gap_2()
        .child(
            Headline::new(ui_text::text!(
                id = "onboarding.agents.title",
                "Connect your agents"
            ))
            .size(HeadlineSize::Medium),
        )
        .child(Label::new(summary.to_string()).size(LabelSize::Small))
        .children(rows.iter().map(|row| {
            provider_row(
                row,
                deepseek_input,
                save_failed,
                deepseek_action,
                saved,
                output_for,
                cx,
            )
        }))
        .child(
            Button::new("continue-setup", continue_label)
                .style(ButtonStyle::PrimaryHuman)
                .on_click(cx.listener(|this, _, _, cx| this.continue_step(cx))),
        )
        .child(skip_button(cx))
}

#[allow(clippy::too_many_arguments)]
fn provider_row(
    row: &ProviderRow,
    deepseek_input: &Option<Entity<ui_input::InputField>>,
    save_failed: bool,
    deepseek_action: &'static str,
    saved: bool,
    output_for: Option<&str>,
    cx: &mut Context<Onboarding>,
) -> AnyElement {
    let id = row.id.clone();
    let retry_id = id.clone();
    let skip_id = id.clone();
    let output_id = id.clone();
    let show_output = output_for == Some(id.as_str());
    let mut column =
        v_flex()
            .gap_1()
            .child(
                h_flex()
                    .gap_2()
                    .child(Label::new(provider_display_name(&row.id)))
                    .child(
                        Label::new(status_line(&row.availability))
                            .color(Color::Muted)
                            .size(LabelSize::Small),
                    ),
            )
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new(SharedString::from(format!("retry-{retry_id}")), "Retry")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.retry_provider(&retry_id, cx);
                            })),
                    )
                    .child(
                        Button::new(SharedString::from(format!("skip-{skip_id}")), "Skip")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.skip_provider(&skip_id, cx);
                            })),
                    ),
            );
    if let Some(command) = command_line(&row.availability) {
        column = column.child(
            Label::new(command.to_string())
                .size(LabelSize::Small)
                .color(Color::Muted),
        );
    }
    if let ProviderAvailability::Error { output_tail, .. } = &row.availability {
        column = column.child(
            Button::new(
                SharedString::from(format!("output-{output_id}")),
                "Show output",
            )
            .on_click(cx.listener(move |this, _, _, cx| this.toggle_output(&output_id, cx))),
        );
        if show_output {
            for line in output_tail {
                column = column.child(Label::new(line.clone()).size(LabelSize::XSmall));
            }
        }
    }
    if show_key_field(&row.id, saved, &row.availability) {
        column = column.child(deepseek_field(
            deepseek_input,
            save_failed,
            deepseek_action,
            cx,
        ));
    }
    column.into_any_element()
}

fn deepseek_field(
    input: &Option<Entity<ui_input::InputField>>,
    save_failed: bool,
    action: &'static str,
    cx: &mut Context<Onboarding>,
) -> impl IntoElement {
    v_flex()
        .gap_1()
        .child(Label::new("DeepSeek key").size(LabelSize::Small))
        .when(save_failed, |column| {
            column.child(
                Label::new("Unable to save the key. Check Keychain access and try again.")
                    .color(Color::Error),
            )
        })
        .child(
            h_flex()
                .gap_2()
                .child(match input {
                    Some(input) => input.clone().into_any_element(),
                    None => Label::new("••••").into_any_element(),
                })
                .child(
                    Button::new("deepseek-save", action)
                        .style(ButtonStyle::PrimaryHuman)
                        .on_click(cx.listener(|this, _, _, cx| this.activate_deepseek_button(cx))),
                ),
        )
}

fn first_light_step(
    summary: &str,
    sample_ready: bool,
    cx: &mut Context<Onboarding>,
) -> impl IntoElement {
    v_flex()
        .gap_2()
        .child(
            Headline::new(ui_text::text!(
                id = "onboarding.first_light.title",
                "First light."
            ))
            .size(HeadlineSize::Medium),
        )
        .child(Label::new(summary.to_string()).color(Color::Muted))
        .child(
            Button::new("open-folder", "Open folder")
                .style(ButtonStyle::PrimaryHuman)
                .on_click(cx.listener(|this, _, window, cx| this.open_folder(window, cx))),
        )
        .child(
            Button::new("clone-repository", "Clone")
                .on_click(cx.listener(|this, _, window, cx| this.clone_repository(window, cx))),
        )
        .child(
            Button::new("connect-remote", "Connect to remote")
                .on_click(cx.listener(|this, _, window, cx| this.connect_remote(window, cx))),
        )
        .child(
            Button::new("open-sample", "Open a sample project")
                .on_click(cx.listener(|this, _, _, cx| this.open_sample_project(cx))),
        )
        .when(!sample_ready, |column| {
            column.child(
                Label::new("No sample project is bundled yet")
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
        })
}

fn continue_button(cx: &mut Context<Onboarding>) -> impl IntoElement {
    Button::new("continue-setup", "Continue")
        .style(ButtonStyle::PrimaryHuman)
        .on_click(cx.listener(|this, _, _, cx| this.continue_step(cx)))
}

fn skip_button(cx: &mut Context<Onboarding>) -> impl IntoElement {
    Button::new("skip-setup", ui_text::text!("Skip setup"))
        .on_click(cx.listener(|this, _, _, cx| this.skip_setup(cx)))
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

    use super::super::progress::{OnboardingProgress, OnboardingStep, PROGRESS_KEY};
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
