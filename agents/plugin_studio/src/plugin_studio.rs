//! Moon Studio's screens (ADR-34). Off unless `studio.enabled` is set.

pub mod cards;
pub mod changed_files;
pub mod chat;
pub mod composer;
pub mod layer;
pub mod notices;
pub mod parts;
pub mod player;
pub mod sample;
pub mod sidebar;
pub mod status;
pub mod thread_pane;

use anyhow::Result;
use gpui::App;
use moon_kernel::{KernelError, Plugin, PluginContext, PluginId, PluginManifest};
use settings::{RegisterSetting, Settings};

const STUDIO_PLUGIN_ID: PluginId = PluginId::new_static("moon.studio");

#[settings::with_fallible_options]
#[derive(
    Clone,
    Debug,
    Default,
    PartialEq,
    serde::Serialize,
    serde::Deserialize,
    gpui::private::schemars::JsonSchema,
    settings::MergeFrom,
)]
#[schemars(crate = "gpui::private::schemars")]
pub struct StudioSettingsContent {
    /// Whether Moon Studio is on. It is still being built.
    ///
    /// Default: false
    pub enabled: Option<bool>,
}

settings::settings_namespace!(StudioSettingsContent, "studio", "Moon Studio settings.");

#[derive(Clone, Copy, Debug, PartialEq, Eq, RegisterSetting)]
pub struct StudioSettings {
    pub enabled: bool,
}

impl Settings for StudioSettings {
    fn from_settings(content: &settings::SettingsContent) -> Self {
        Self {
            enabled: content
                .namespace::<StudioSettingsContent>()
                .and_then(|studio| studio.enabled)
                .unwrap_or(false),
        }
    }
}

pub fn init(cx: &mut App) -> Result<()> {
    if !StudioSettings::get_global(cx).enabled {
        return Ok(());
    }
    let kernel = moon_kernel::init(cx);
    if kernel.is_active(&STUDIO_PLUGIN_ID) {
        return Ok(());
    }
    match kernel.register(StudioPlugin) {
        Ok(()) | Err(KernelError::DuplicatePlugin { .. }) => {}
        Err(error) => return Err(error.into()),
    }
    kernel.activate_plugin(&STUDIO_PLUGIN_ID, cx)?;
    Ok(())
}

struct StudioPlugin;

impl Plugin for StudioPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest::new(STUDIO_PLUGIN_ID, "Studio".into())
    }

    fn activate(&self, context: &mut PluginContext<'_>, cx: &mut App) -> Result<()> {
        layer::register(context.effects(), cx);
        status::register(context.effects(), cx);
        notices::register(context.effects(), cx);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use gpui::{TestAppContext, UpdateGlobal as _};
    use moon_kernel::PluginRegistry;
    use settings::SettingsStore;

    use super::*;

    fn load_default_settings(cx: &mut App) {
        let settings = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(settings);
    }

    #[gpui::test]
    fn disabled_studio_registers_nothing(cx: &mut TestAppContext) {
        cx.update(|cx| {
            load_default_settings(cx);
            assert!(!StudioSettings::get_global(cx).enabled);

            init(cx).unwrap();

            assert!(PluginRegistry::try_global(cx).is_none());
        });
    }

    #[gpui::test]
    fn enabled_studio_starts_and_stops(cx: &mut TestAppContext) {
        cx.update(|cx| {
            load_default_settings(cx);
            SettingsStore::update_global(cx, |store, cx| {
                store
                    .set_user_settings(r#"{ "studio": { "enabled": true } }"#, cx)
                    .unwrap();
            });

            init(cx).unwrap();

            let kernel = PluginRegistry::global(cx);
            assert!(kernel.is_active(&STUDIO_PLUGIN_ID));
            kernel.deactivate_plugin(&STUDIO_PLUGIN_ID, cx).unwrap();
            assert!(!kernel.is_active(&STUDIO_PLUGIN_ID));
        });
    }
}
