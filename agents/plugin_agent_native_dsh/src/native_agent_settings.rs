use std::{
    cell::RefCell,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};

pub use agent_pieces::{NativeAgentProvider, NativeAgentSettingsContent, NativeAgentToolLoop};
use agent_spi::{AGENT_REGISTRY_SERVICE, AgentProfileId, AgentRegistry, AgentTool, ProviderProbe};
use anyhow::{Context as _, Result};
use gpui::{App, SharedString};
use moon_credentials::{CredentialKey, CredentialStore};
use moon_kernel::{Plugin, PluginContext, PluginId, PluginManifest, PluginRegistry};
use settings::SettingsStore;

use crate::{
    DeepSeekProvider, NATIVE_AGENT_PLUGIN_ID, NativeAgentPlugin, NativeReactLoop,
    PROGRAMMATIC_TOOL_LOOP_ID, ProgrammaticToolLoop, ReadSandboxFile,
};

#[cfg(debug_assertions)]
const DEEPSEEK_API_KEY_VAR: &str = "MOON_NATIVE_DEEPSEEK_API_KEY";
const DEEPSEEK_LOOP_VAR: &str = "MOON_NATIVE_DEEPSEEK_LOOP";
const NATIVE_PROFILE_ID: AgentProfileId = agent_pieces::NATIVE_AGENT_PROFILE_ID;
const NATIVE_DISPLAY_NAME: SharedString = SharedString::new_static("DeepSeek");

pub(crate) const NATIVE_AGENT_SETTINGS_PLUGIN_ID: PluginId =
    PluginId::new_static("moon.agent.native.settings");

/// What the native agent is built from: its settings, completed by environment variables.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NativeAgentConfig {
    provider: NativeAgentProvider,
    api_key: String,
    model: String,
    tool_loop: NativeAgentToolLoop,
    max_steps: u32,
}

impl NativeAgentConfig {
    /// Returns `None` when the provider has no API key, in which case the agent is unavailable.
    pub(crate) fn resolve(
        content: Option<&NativeAgentSettingsContent>,
        environment_variable: impl Fn(&str) -> Option<String>,
        store: &dyn CredentialStore,
    ) -> Result<Option<Self>> {
        let content = content.cloned().unwrap_or_default();
        let provider = content.provider.unwrap_or_default();
        let key = CredentialKey {
            service: "moon.provider",
            account: "deepseek",
        };
        let stored = store.read(&key);
        #[cfg(debug_assertions)]
        let environment_key = environment_variable(DEEPSEEK_API_KEY_VAR);
        // A debug build can run where there is no credential store, such as Linux.
        #[cfg(debug_assertions)]
        let stored = if environment_key.is_some() {
            stored.or_else(|error| {
                log::warn!("using the environment's DeepSeek key: {error:#}");
                Ok::<_, anyhow::Error>(None)
            })
        } else {
            stored
        };
        let api_key = stored?
            .map(|secret| String::from_utf8(secret.to_vec()))
            .transpose()?;
        #[cfg(debug_assertions)]
        let api_key = api_key.or(environment_key);
        let Some(api_key) = api_key else {
            return Ok(None);
        };
        if api_key.trim().is_empty() {
            return Ok(None);
        }
        let model = content.model_or_default(&environment_variable);
        let max_steps = content.validated_max_steps();
        let tool_loop =
            content
                .tool_loop
                .unwrap_or_else(|| match environment_variable(DEEPSEEK_LOOP_VAR) {
                    Some(selected) if selected == PROGRAMMATIC_TOOL_LOOP_ID => {
                        NativeAgentToolLoop::Programmatic
                    }
                    _ => NativeAgentToolLoop::React,
                });
        Ok(Some(Self {
            provider,
            api_key,
            model,
            tool_loop,
            max_steps,
        }))
    }

    fn current(cx: &App, environment: &Environment, store: &dyn CredentialStore) -> Option<Self> {
        let content = NativeAgentSettingsContent::get(cx);
        match Self::resolve(content, |name| environment(name), store) {
            Ok(config) => config,
            Err(error) => {
                log::error!("failed to read DeepSeek credential: {error:#}");
                None
            }
        }
    }
}

/// Settings that apply to running chats. Restarting the agent for them, as for the rest of its
/// configuration, would make every open chat forget its conversation.
pub(crate) struct LiveSettings {
    sandbox_commands: AtomicBool,
    max_failed_checks: AtomicU32,
}

impl Default for LiveSettings {
    fn default() -> Self {
        let content = NativeAgentSettingsContent::default();
        Self {
            sandbox_commands: AtomicBool::new(content.sandboxes_commands()),
            max_failed_checks: AtomicU32::new(content.validated_max_failed_checks()),
        }
    }
}

impl LiveSettings {
    pub(crate) fn apply(&self, content: &NativeAgentSettingsContent) {
        self.sandbox_commands
            .store(content.sandboxes_commands(), Ordering::SeqCst);
        self.max_failed_checks
            .store(content.validated_max_failed_checks(), Ordering::SeqCst);
    }

    pub(crate) fn sandboxes_commands(&self) -> bool {
        self.sandbox_commands.load(Ordering::SeqCst)
    }

    pub(crate) fn max_failed_checks(&self) -> u32 {
        self.max_failed_checks.load(Ordering::SeqCst)
    }

    fn follow_settings(&self, cx: &App) {
        match NativeAgentSettingsContent::get(cx) {
            Some(content) => self.apply(content),
            None => self.apply(&NativeAgentSettingsContent::default()),
        }
    }
}

/// Looks up the environment variables that complete the native agent's settings.
pub(crate) type Environment = Arc<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub(crate) fn process_environment() -> Environment {
    Arc::new(|name| std::env::var(name).ok())
}

/// The native agent, built from the configuration current when it activates, so that
/// reactivating it applies changed settings.
pub(crate) struct ConfiguredNativeAgentPlugin {
    pub(crate) environment: Environment,
    pub(crate) credential_store: Arc<dyn CredentialStore>,
    pub(crate) live: Arc<LiveSettings>,
}

impl ConfiguredNativeAgentPlugin {
    fn build(
        config: &NativeAgentConfig,
        probe: Arc<dyn ProviderProbe>,
        live: Arc<LiveSettings>,
        cx: &App,
    ) -> Result<NativeAgentPlugin> {
        let provider = match config.provider {
            NativeAgentProvider::Deepseek => Arc::new(DeepSeekProvider::new(
                cx.http_client(),
                config.api_key.clone(),
                config.model.clone(),
            )?),
        };
        let tools = [Arc::new(ReadSandboxFile) as Arc<dyn AgentTool>];
        let profile_id = NATIVE_PROFILE_ID;
        let display_name = NATIVE_DISPLAY_NAME;
        let plugin = match config.tool_loop {
            NativeAgentToolLoop::React => {
                let native_loop = NativeReactLoop::new(provider.clone(), tools)?
                    .with_max_steps(config.max_steps)
                    .with_default_model(config.model.clone())
                    .with_live_settings(live);
                NativeAgentPlugin::new(profile_id, display_name, provider, Arc::new(native_loop))
            }
            NativeAgentToolLoop::Programmatic => {
                let native_loop = ProgrammaticToolLoop::new(provider.clone(), tools)?
                    .with_max_steps(config.max_steps)
                    .with_default_model(config.model.clone())
                    .with_live_settings(live);
                NativeAgentPlugin::new(profile_id, display_name, provider, Arc::new(native_loop))
            }
        };
        Ok(plugin.with_probe(probe))
    }
}

impl Plugin for ConfiguredNativeAgentPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest::new(NATIVE_AGENT_PLUGIN_ID, SharedString::new_static("DeepSeek"))
            .requires_shared(&AGENT_REGISTRY_SERVICE)
    }

    fn activate(&self, context: &mut PluginContext<'_>, cx: &mut App) -> Result<()> {
        let config =
            NativeAgentConfig::current(cx, &self.environment, self.credential_store.as_ref())
                .context("the native agent's provider has no API key")?;
        let probe: Arc<dyn ProviderProbe> = Arc::new(crate::probe::CredentialProviderProbe {
            store: self.credential_store.clone(),
            environment: self.environment.clone(),
        });
        Self::build(&config, probe, self.live.clone(), cx)?.activate(context, cx)
    }
}

/// Keeps the native agent in step with its settings: it starts the agent when the provider has
/// an API key, exposes an unconfigured descriptor with a `NeedsKey` probe when no key exists,
/// and restarts the live agent whenever the configuration it was built from changes.
pub(crate) struct NativeAgentSettingsPlugin {
    pub(crate) environment: Environment,
    pub(crate) credential_store: Arc<dyn CredentialStore>,
    pub(crate) live: Arc<LiveSettings>,
}

impl Plugin for NativeAgentSettingsPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest::new(
            NATIVE_AGENT_SETTINGS_PLUGIN_ID,
            SharedString::new_static("Native agent settings"),
        )
        .requires_shared(&AGENT_REGISTRY_SERVICE)
    }

    fn activate(&self, context: &mut PluginContext<'_>, cx: &mut App) -> Result<()> {
        let kernel = PluginRegistry::global(cx);
        let registry = context.shared(&AGENT_REGISTRY_SERVICE)?;
        let applied = Rc::new(RefCell::new(None::<NativeAgentConfig>));
        let placeholder_installed = Rc::new(RefCell::new(false));
        let probe: Arc<dyn ProviderProbe> = Arc::new(crate::probe::CredentialProviderProbe {
            store: self.credential_store.clone(),
            environment: self.environment.clone(),
        });
        self.live.follow_settings(cx);
        sync_native_agent(
            &kernel,
            &registry,
            &applied,
            &placeholder_installed,
            &probe,
            &self.environment,
            self.credential_store.as_ref(),
            cx,
        );
        let subscription = cx.observe_global::<SettingsStore>({
            let registry = registry.clone();
            let applied = applied.clone();
            let placeholder_installed = placeholder_installed.clone();
            let probe = probe.clone();
            let environment = self.environment.clone();
            let credential_store = self.credential_store.clone();
            let live = self.live.clone();
            move |cx| {
                live.follow_settings(cx);
                sync_native_agent(
                    &kernel,
                    &registry,
                    &applied,
                    &placeholder_installed,
                    &probe,
                    &environment,
                    credential_store.as_ref(),
                    cx,
                )
            }
        });
        context.effects().retain_subscription(subscription);
        context.effects().effect(move |cx| {
            if applied.borrow_mut().take().is_some() {
                let kernel = PluginRegistry::global(cx);
                if let Err(error) = kernel.deactivate_plugin(&NATIVE_AGENT_PLUGIN_ID, cx) {
                    log::error!("failed to stop the native agent: {error}");
                }
            }
            if placeholder_installed.replace(false) {
                registry.remove(&NATIVE_PROFILE_ID);
                agent_spi::notify_agent_registry_changed(cx);
            }
        });
        Ok(())
    }
}

fn install_unconfigured_placeholder(
    registry: &Arc<AgentRegistry>,
    placeholder_installed: &Rc<RefCell<bool>>,
    probe: &Arc<dyn ProviderProbe>,
    cx: &mut App,
) {
    registry.insert(crate::profile::unconfigured_descriptor(
        NATIVE_PROFILE_ID,
        NATIVE_DISPLAY_NAME,
        probe.clone(),
    ));
    *placeholder_installed.borrow_mut() = true;
    agent_spi::notify_agent_registry_changed(cx);
}

#[allow(clippy::too_many_arguments)]
fn sync_native_agent(
    kernel: &PluginRegistry,
    registry: &Arc<AgentRegistry>,
    applied: &Rc<RefCell<Option<NativeAgentConfig>>>,
    placeholder_installed: &Rc<RefCell<bool>>,
    probe: &Arc<dyn ProviderProbe>,
    environment: &Environment,
    credential_store: &dyn CredentialStore,
    cx: &mut App,
) {
    let config = NativeAgentConfig::current(cx, environment, credential_store);
    if config.is_some() && *applied.borrow() == config {
        return;
    }
    if config.is_none() && applied.borrow().is_none() && *placeholder_installed.borrow() {
        return;
    }
    if kernel.is_active(&NATIVE_AGENT_PLUGIN_ID)
        && let Err(error) = kernel.deactivate_plugin(&NATIVE_AGENT_PLUGIN_ID, cx)
    {
        log::error!("failed to stop the native agent: {error}");
        return;
    }
    *applied.borrow_mut() = None;
    if config.is_none() {
        install_unconfigured_placeholder(registry, placeholder_installed, probe, cx);
        return;
    }
    match kernel.activate_plugin(&NATIVE_AGENT_PLUGIN_ID, cx) {
        Ok(_) => {
            *applied.borrow_mut() = config;
            *placeholder_installed.borrow_mut() = false;
        }
        Err(error) => {
            log::error!("failed to start the native agent: {error}");
            install_unconfigured_placeholder(registry, placeholder_installed, probe, cx);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_pieces::DEFAULT_NATIVE_MODEL;
    use gpui::BorrowAppContext as _;

    fn environment(variables: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let variables = variables
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect::<Vec<_>>();
        move |name| {
            variables
                .iter()
                .find(|(variable, _)| variable == name)
                .map(|(_, value)| value.clone())
        }
    }

    #[test]
    fn test_native_agent_reads_keychain_before_debug_environment() {
        let store = moon_credentials::MemoryStore::default();
        store
            .write(
                &CredentialKey {
                    service: "moon.provider",
                    account: "deepseek",
                },
                b"stored-key",
            )
            .unwrap();
        let config = NativeAgentConfig::resolve(
            None,
            environment(&[("MOON_NATIVE_DEEPSEEK_API_KEY", "environment-key")]),
            &store,
        )
        .unwrap()
        .unwrap();
        assert_eq!(config.api_key, "stored-key");
    }

    #[test]
    fn test_environment_key_only_available_in_debug_builds() {
        let config = NativeAgentConfig::resolve(
            None,
            environment(&[("MOON_NATIVE_DEEPSEEK_API_KEY", "environment-key")]),
            &moon_credentials::MemoryStore::default(),
        )
        .unwrap();
        if cfg!(debug_assertions) {
            assert_eq!(
                config.map(|config| config.api_key),
                Some("environment-key".into())
            );
        } else {
            assert!(config.is_none());
        }
    }

    #[test]
    #[cfg(debug_assertions)]
    fn test_environment_key_works_without_a_credential_store() {
        struct NoStore;
        impl CredentialStore for NoStore {
            fn read(&self, _: &CredentialKey<'_>) -> Result<Option<zeroize::Zeroizing<Vec<u8>>>> {
                anyhow::bail!("no credential store")
            }
            fn write(&self, _: &CredentialKey<'_>, _: &[u8]) -> Result<()> {
                anyhow::bail!("no credential store")
            }
            fn delete(&self, _: &CredentialKey<'_>) -> Result<()> {
                anyhow::bail!("no credential store")
            }
        }
        let config = NativeAgentConfig::resolve(
            None,
            environment(&[(DEEPSEEK_API_KEY_VAR, "environment-key")]),
            &NoStore,
        )
        .unwrap()
        .unwrap();
        assert_eq!(config.api_key, "environment-key");
        assert!(NativeAgentConfig::resolve(None, environment(&[]), &NoStore).is_err());
    }

    #[test]
    #[cfg(debug_assertions)]
    fn test_native_agent_needs_an_api_key() {
        assert!(
            NativeAgentConfig::resolve(
                None,
                environment(&[]),
                &moon_credentials::MemoryStore::default()
            )
            .unwrap()
            .is_none()
        );
        assert!(
            NativeAgentConfig::resolve(
                None,
                environment(&[(DEEPSEEK_API_KEY_VAR, " ")]),
                &moon_credentials::MemoryStore::default()
            )
            .unwrap()
            .is_none()
        );
    }

    #[test]
    #[cfg(debug_assertions)]
    fn test_native_agent_settings_override_environment_variables() {
        let environment = environment(&[
            (DEEPSEEK_API_KEY_VAR, "key"),
            ("MOON_NATIVE_DEEPSEEK_MODEL", "deepseek-from-env"),
            (DEEPSEEK_LOOP_VAR, PROGRAMMATIC_TOOL_LOOP_ID),
        ]);

        let from_environment = NativeAgentConfig::resolve(
            None,
            &environment,
            &moon_credentials::MemoryStore::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(from_environment.model, "deepseek-from-env");
        assert_eq!(
            from_environment.tool_loop,
            NativeAgentToolLoop::Programmatic
        );

        let settings = NativeAgentSettingsContent {
            provider: Some(NativeAgentProvider::Deepseek),
            model: Some("deepseek-from-settings".to_string()),
            tool_loop: Some(NativeAgentToolLoop::React),
            max_steps: Some(0),
            ..Default::default()
        };
        let from_settings = NativeAgentConfig::resolve(
            Some(&settings),
            &environment,
            &moon_credentials::MemoryStore::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(from_settings.model, "deepseek-from-settings");
        assert_eq!(from_settings.tool_loop, NativeAgentToolLoop::React);
        assert_eq!(from_settings.max_steps, 1, "an invalid budget is corrected");
        assert_eq!(from_environment.max_steps, agent_pieces::DEFAULT_MAX_STEPS);
        assert!(from_settings != from_environment);
    }

    #[cfg(debug_assertions)]
    fn set_native_agent_settings(content: NativeAgentSettingsContent, cx: &mut App) {
        cx.update_global(|store: &mut SettingsStore, cx| {
            store.update_user_settings(cx, |settings| {
                *settings.namespace_mut::<NativeAgentSettingsContent>() = content;
            });
        });
    }

    #[cfg(debug_assertions)]
    fn native_harness(cx: &App) -> Option<Arc<dyn agent_spi::Harness>> {
        agent_spi::agent_registry(cx)
            .get(&AgentProfileId::new_static("dsh-native"))
            .map(|descriptor| (descriptor.harness_factory)())
    }

    #[cfg(debug_assertions)]
    fn native_loop_id(cx: &App) -> Option<String> {
        let descriptor =
            agent_spi::agent_registry(cx).get(&AgentProfileId::new_static("dsh-native"))?;
        let harness = (descriptor.harness_factory)();
        let loop_factory = descriptor.loop_factory?;
        Some(loop_factory(harness).loop_id().to_string())
    }

    #[gpui::test]
    fn test_missing_key_exposes_provider_probe(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            agent_spi::ensure_agent_registry(cx);
            let credential_store = Arc::new(moon_credentials::MemoryStore::default());
            let kernel = moon_kernel::init(cx);
            kernel
                .register(NativeAgentSettingsPlugin {
                    environment: Arc::new(|_| None),
                    credential_store: credential_store.clone(),
                    live: Default::default(),
                })
                .expect("register settings plugin");
            kernel
                .activate_plugin(&NATIVE_AGENT_SETTINGS_PLUGIN_ID, cx)
                .expect("activate settings plugin");
            let descriptor = agent_spi::agent_registry(cx)
                .get(&AgentProfileId::new_static("dsh-native"))
                .expect("unconfigured native descriptor should be registered");
            assert!(descriptor.loop_factory.is_none());
            assert!(!(descriptor.harness_factory)().installed());
            let probe = descriptor
                .probe
                .expect("native provider probe should exist");
            assert_eq!(
                futures::executor::block_on(probe.probe(agent_spi::CancellationToken::new())),
                agent_spi::ProviderAvailability::NeedsKey
            );

            credential_store
                .write(
                    &CredentialKey {
                        service: "moon.provider",
                        account: "deepseek",
                    },
                    b"sk-deepseek-key",
                )
                .expect("save key");
            assert!(
                futures::executor::block_on(probe.probe(agent_spi::CancellationToken::new()))
                    .is_ready()
            );

            kernel
                .deactivate_plugin(&NATIVE_AGENT_SETTINGS_PLUGIN_ID, cx)
                .expect("deactivate settings plugin");
            assert!(
                agent_spi::agent_registry(cx)
                    .get(&AgentProfileId::new_static("dsh-native"))
                    .is_none(),
                "stopping settings plugin should remove the placeholder descriptor"
            );
        });
    }

    #[gpui::test]
    fn test_native_agent_transitions_between_missing_key_and_configured(
        cx: &mut gpui::TestAppContext,
    ) {
        let credential_store = Arc::new(moon_credentials::MemoryStore::default());
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            agent_spi::ensure_agent_registry(cx);
            let environment: Environment = Arc::new(|_| None);
            let kernel = moon_kernel::init(cx);
            kernel
                .register(ConfiguredNativeAgentPlugin {
                    environment: environment.clone(),
                    credential_store: credential_store.clone(),
                    live: Default::default(),
                })
                .expect("register native plugin");
            kernel
                .register(NativeAgentSettingsPlugin {
                    environment,
                    credential_store: credential_store.clone(),
                    live: Default::default(),
                })
                .expect("register settings plugin");
            kernel
                .activate_plugin(&NATIVE_AGENT_SETTINGS_PLUGIN_ID, cx)
                .expect("activate settings plugin");

            let descriptor = agent_spi::agent_registry(cx)
                .get(&NATIVE_PROFILE_ID)
                .expect("placeholder descriptor registered");
            assert!(!(descriptor.harness_factory)().installed());
            assert!(descriptor.loop_factory.is_none());
            let probe = descriptor.probe.expect("placeholder has probe");
            assert_eq!(
                futures::executor::block_on(probe.probe(agent_spi::CancellationToken::new())),
                agent_spi::ProviderAvailability::NeedsKey
            );
        });

        credential_store
            .write(
                &CredentialKey {
                    service: "moon.provider",
                    account: "deepseek",
                },
                b"sk-live",
            )
            .expect("write key");
        cx.update(|cx| {
            cx.update_global(|store: &mut SettingsStore, cx| {
                store.update_user_settings(cx, |settings| {
                    *settings.namespace_mut::<NativeAgentSettingsContent>() =
                        NativeAgentSettingsContent::default();
                });
            });
        });
        cx.run_until_parked();

        cx.update(|cx| {
            let descriptor = agent_spi::agent_registry(cx)
                .get(&NATIVE_PROFILE_ID)
                .expect("configured descriptor registered");
            assert!((descriptor.harness_factory)().installed());
            assert!(descriptor.loop_factory.is_some());
            let probe = descriptor.probe.expect("configured descriptor has probe");
            assert!(
                futures::executor::block_on(probe.probe(agent_spi::CancellationToken::new()))
                    .is_ready()
            );
        });

        credential_store
            .delete(&CredentialKey {
                service: "moon.provider",
                account: "deepseek",
            })
            .expect("delete key");
        cx.update(|cx| {
            cx.update_global(|store: &mut SettingsStore, cx| {
                store.update_user_settings(cx, |settings| {
                    *settings.namespace_mut::<NativeAgentSettingsContent>() =
                        NativeAgentSettingsContent::default();
                });
            });
        });
        cx.run_until_parked();

        cx.update(|cx| {
            let descriptor = agent_spi::agent_registry(cx)
                .get(&NATIVE_PROFILE_ID)
                .expect("placeholder restored after key deletion");
            assert!(!(descriptor.harness_factory)().installed());
            assert!(descriptor.loop_factory.is_none());
            let probe = descriptor.probe.expect("restored placeholder has probe");
            assert_eq!(
                futures::executor::block_on(probe.probe(agent_spi::CancellationToken::new())),
                agent_spi::ProviderAvailability::NeedsKey
            );
            PluginRegistry::global(cx)
                .deactivate_plugin(&NATIVE_AGENT_SETTINGS_PLUGIN_ID, cx)
                .expect("deactivate settings plugin");
            assert!(
                agent_spi::agent_registry(cx)
                    .get(&NATIVE_PROFILE_ID)
                    .is_none()
            );
        });
    }

    #[gpui::test]
    #[cfg(debug_assertions)]
    fn test_native_agent_restarts_when_its_settings_change(cx: &mut gpui::TestAppContext) {
        let live = Arc::new(LiveSettings::default());
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            agent_spi::ensure_agent_registry(cx);
            let environment: Environment =
                Arc::new(|name| (name == DEEPSEEK_API_KEY_VAR).then(|| "test-key".to_string()));
            let credential_store = Arc::new(moon_credentials::MemoryStore::default());
            let kernel = moon_kernel::init(cx);
            kernel
                .register(ConfiguredNativeAgentPlugin {
                    environment: environment.clone(),
                    credential_store: credential_store.clone(),
                    live: live.clone(),
                })
                .unwrap();
            kernel
                .register(NativeAgentSettingsPlugin {
                    environment,
                    credential_store,
                    live: live.clone(),
                })
                .unwrap();
            kernel
                .activate_plugin(&NATIVE_AGENT_SETTINGS_PLUGIN_ID, cx)
                .unwrap();
        });

        let first_harness = cx.update(|cx| {
            assert_eq!(
                native_loop_id(cx).as_deref(),
                Some(crate::NATIVE_REACT_LOOP_ID)
            );
            native_harness(cx).expect("the native agent starts with an API key")
        });

        cx.update(|cx| {
            set_native_agent_settings(
                NativeAgentSettingsContent {
                    tool_loop: Some(NativeAgentToolLoop::Programmatic),
                    ..Default::default()
                },
                cx,
            )
        });
        cx.run_until_parked();
        let second_harness = cx.update(|cx| {
            assert_eq!(
                native_loop_id(cx).as_deref(),
                Some(PROGRAMMATIC_TOOL_LOOP_ID),
                "changing the tool loop restarts the agent with the new loop"
            );
            native_harness(cx).expect("the native agent is running")
        });
        assert!(!Arc::ptr_eq(&first_harness, &second_harness));

        cx.update(|cx| {
            set_native_agent_settings(
                NativeAgentSettingsContent {
                    tool_loop: Some(NativeAgentToolLoop::Programmatic),
                    max_failed_checks: Some(5),
                    sandbox_commands: Some(false),
                    ..Default::default()
                },
                cx,
            )
        });
        cx.run_until_parked();
        let unchanged_harness =
            cx.update(|cx| native_harness(cx).expect("the native agent is running"));
        assert!(
            Arc::ptr_eq(&second_harness, &unchanged_harness),
            "a setting that applies to open chats keeps the running agent"
        );
        assert_eq!(live.max_failed_checks(), 5);
        assert!(!live.sandboxes_commands());

        cx.update(|cx| {
            set_native_agent_settings(
                NativeAgentSettingsContent {
                    model: Some("deepseek-other".to_string()),
                    tool_loop: Some(NativeAgentToolLoop::Programmatic),
                    ..Default::default()
                },
                cx,
            )
        });
        cx.run_until_parked();
        let third_harness =
            cx.update(|cx| native_harness(cx).expect("the native agent is running"));
        assert!(
            !Arc::ptr_eq(&second_harness, &third_harness),
            "changing the model restarts the agent"
        );

        cx.update(|cx| {
            PluginRegistry::global(cx)
                .deactivate_plugin(&NATIVE_AGENT_SETTINGS_PLUGIN_ID, cx)
                .unwrap();
            assert!(
                native_harness(cx).is_none(),
                "stopping the settings plugin stops the agent"
            );
        });
    }

    #[test]
    #[cfg(debug_assertions)]
    fn test_native_agent_defaults() {
        let config = NativeAgentConfig::resolve(
            None,
            environment(&[(DEEPSEEK_API_KEY_VAR, "key")]),
            &moon_credentials::MemoryStore::default(),
        )
        .unwrap()
        .unwrap();
        assert_eq!(config.provider, NativeAgentProvider::Deepseek);
        assert_eq!(config.model, DEFAULT_NATIVE_MODEL);
        assert_eq!(config.tool_loop, NativeAgentToolLoop::React);
    }
}
