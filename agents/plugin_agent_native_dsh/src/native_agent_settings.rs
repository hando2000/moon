use std::{cell::RefCell, rc::Rc, sync::Arc};

use agent_spi::{
    AGENT_REGISTRY_SERVICE, AgentProfileId, AgentRegistry, AgentTool, ProviderProbe,
};
use anyhow::{Context as _, Result};
use gpui::{App, SharedString};
use moon_credentials::{CredentialKey, CredentialStore};
use moon_kernel::{Plugin, PluginContext, PluginId, PluginManifest, PluginRegistry};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings::{MergeFrom, SettingsStore, with_fallible_options};

use crate::{
    DeepSeekProvider, NATIVE_AGENT_PLUGIN_ID, NativeAgentPlugin, NativeReactLoop,
    PROGRAMMATIC_TOOL_LOOP_ID, ProgrammaticToolLoop, ReadSandboxFile,
};

#[cfg(debug_assertions)]
const DEEPSEEK_API_KEY_VAR: &str = "MOON_NATIVE_DEEPSEEK_API_KEY";
const DEEPSEEK_MODEL_VAR: &str = "MOON_NATIVE_DEEPSEEK_MODEL";
const DEEPSEEK_LOOP_VAR: &str = "MOON_NATIVE_DEEPSEEK_LOOP";
const DEFAULT_DEEPSEEK_MODEL: &str = "deepseek-flash";
const NATIVE_PROFILE_ID: AgentProfileId = AgentProfileId::new_static("dsh-native");
const NATIVE_DISPLAY_NAME: SharedString = SharedString::new_static("DeepSeek");

pub(crate) const NATIVE_AGENT_SETTINGS_PLUGIN_ID: PluginId =
    PluginId::new_static("moon.agent.native.settings");

/// Settings for the native agent, which runs its own loop against a model provider's API.
#[with_fallible_options]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, JsonSchema, MergeFrom)]
pub struct NativeAgentSettingsContent {
    /// The model provider the native agent uses. Its API key is read from the provider's
    /// Keychain for DeepSeek.
    ///
    /// Default: "deepseek"
    pub provider: Option<NativeAgentProvider>,
    /// The model the native agent uses.
    ///
    /// Default: the `MOON_NATIVE_DEEPSEEK_MODEL` environment variable, or "deepseek-flash"
    pub model: Option<String>,
    /// How the native agent calls tools: "react" calls them one step at a time, and
    /// "programmatic" lets the model write a script that calls several of them.
    ///
    /// Default: the `MOON_NATIVE_DEEPSEEK_LOOP` environment variable, or "react"
    pub tool_loop: Option<NativeAgentToolLoop>,
}

settings::settings_namespace!(
    NativeAgentSettingsContent,
    "native_agent",
    "Settings for the native agent."
);

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, MergeFrom,
)]
#[serde(rename_all = "snake_case")]
pub enum NativeAgentProvider {
    #[default]
    Deepseek,
}

#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema, MergeFrom,
)]
#[serde(rename_all = "snake_case")]
pub enum NativeAgentToolLoop {
    #[default]
    React,
    Programmatic,
}

/// What the native agent is built from: its settings, completed by environment variables.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct NativeAgentConfig {
    provider: NativeAgentProvider,
    api_key: String,
    model: String,
    tool_loop: NativeAgentToolLoop,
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
        let api_key = store
            .read(&key)?
            .map(|secret| String::from_utf8(secret.to_vec()))
            .transpose()?;
        #[cfg(debug_assertions)]
        let api_key = api_key.or_else(|| environment_variable(DEEPSEEK_API_KEY_VAR));
        let Some(api_key) = api_key else {
            return Ok(None);
        };
        if api_key.trim().is_empty() {
            return Ok(None);
        }
        let model = content
            .model
            .filter(|model| !model.trim().is_empty())
            .or_else(|| environment_variable(DEEPSEEK_MODEL_VAR))
            .unwrap_or_else(|| DEFAULT_DEEPSEEK_MODEL.to_string());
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
        }))
    }

    fn current(cx: &App, environment: &Environment, store: &dyn CredentialStore) -> Option<Self> {
        let content = cx.try_global::<SettingsStore>().and_then(|store| {
            store
                .merged_settings()
                .namespace::<NativeAgentSettingsContent>()
        });
        match Self::resolve(content, |name| environment(name), store) {
            Ok(config) => config,
            Err(error) => {
                log::error!("failed to read DeepSeek credential: {error:#}");
                None
            }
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
}

impl ConfiguredNativeAgentPlugin {
    fn build(
        config: &NativeAgentConfig,
        probe: Arc<dyn ProviderProbe>,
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
                let native_loop = NativeReactLoop::new(provider.clone(), tools)?;
                NativeAgentPlugin::new(profile_id, display_name, provider, Arc::new(native_loop))
            }
            NativeAgentToolLoop::Programmatic => {
                let native_loop = ProgrammaticToolLoop::new(provider.clone(), tools)?;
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
        Self::build(&config, probe, cx)?.activate(context, cx)
    }
}

/// Keeps the native agent in step with its settings: it starts the agent when the provider has
/// an API key, exposes an unconfigured descriptor with a `NeedsKey` probe when no key exists,
/// and restarts the live agent whenever the configuration it was built from changes.
pub(crate) struct NativeAgentSettingsPlugin {
    pub(crate) environment: Environment,
    pub(crate) credential_store: Arc<dyn CredentialStore>,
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
            move |cx| {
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
            (DEEPSEEK_MODEL_VAR, "deepseek-from-env"),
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
            let probe = descriptor.probe.expect("native provider probe should exist");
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
                })
                .expect("register native plugin");
            kernel
                .register(NativeAgentSettingsPlugin {
                    environment,
                    credential_store: credential_store.clone(),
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
            assert!(agent_spi::agent_registry(cx).get(&NATIVE_PROFILE_ID).is_none());
        });
    }

    #[gpui::test]
    #[cfg(debug_assertions)]
    fn test_native_agent_restarts_when_its_settings_change(cx: &mut gpui::TestAppContext) {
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
                })
                .unwrap();
            kernel
                .register(NativeAgentSettingsPlugin {
                    environment,
                    credential_store,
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
            "an unrelated settings change keeps the running agent"
        );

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
        assert_eq!(config.model, DEFAULT_DEEPSEEK_MODEL);
        assert_eq!(config.tool_loop, NativeAgentToolLoop::React);
    }
}
