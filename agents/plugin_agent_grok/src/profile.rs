use std::sync::Arc;

use agent_chat_settings_content::{AgentPermissionDefault, AgentSettingsDeclaration};
use agent_harness::accounts::UnmanagedAccountQuotaProvider;
use agent_harness::profiles::{AgentProfilePlugin, permission_choices};
use agent_harness::{
    AcpHarness, AgentCapabilities, CommitMessageConfig, HarnessDescriptor, PermissionMode,
    ReasoningLevel, SmallModelHint,
};
use gpui::{App, SharedString};
use icons::IconName;
use moon_kernel::{KernelError, PluginId};

use crate::{GROK, GROK_PROFILE_ID};

gpui::actions!(
    agent_chat,
    [
        /// Starts a new Grok chat.
        #[action(deprecated = "Use agent_chat::NewAgentChat instead")]
        NewGrokChat,
    ]
);

agent_chat_settings_content::declare_agent_settings!(AgentSettingsDeclaration {
    profile_id: "grok",
    key: "grok",
    display_name: "Grok",
    order: 3,
    show_description: "Show Grok in the new chat menu and in Continue Saved Chat. At least one agent stays shown.",
    permission_title: "Grok Permission",
    permission_description: "The permission mode new Grok chats start with. You can still change it in each chat.",
    permission_defaults: &[
        AgentPermissionDefault::Ask,
    ],
    options: &[],
    earlier_top_level_options: &[],
});

pub const GROK_PLUGIN_ID: PluginId = PluginId::new_static("moon.agent.grok");

const NO_ACCOUNTS: &str = "Grok manages its own sign-in (`grok`); Moon can't switch it";
const NO_USAGE: &str = "Grok doesn't report plan usage";

pub(crate) fn descriptor() -> HarnessDescriptor {
    use PermissionMode::*;
    HarnessDescriptor::new(GROK_PROFILE_ID, "Grok", || Arc::new(AcpHarness::new(&GROK)))
        .with_probe(crate::probe::probe())
        .with_priority(agent_harness::provider_priority::GROK)
        .with_icon(IconName::AgentGrok)
        .with_logo_mono(IconName::AgentGrok)
        .with_brand_rgb(0xA9BCFF)
        .with_install_hint(
            "Install the Grok CLI (`grok`) or set `GROK_EXECUTABLE`, then run `grok` to sign in.",
        )
        .with_permission_choices(permission_choices(
            &[Ask],
            "Approves edits and safe commands, asks before risky ones",
            "Never asks for permission",
        ))
        .with_commit_message(CommitMessageConfig {
            small_model: SmallModelHint::CatalogSubstring(SharedString::new_static("grok")),
            permission: Ask,
            reasoning: Some(ReasoningLevel::Low),
        })
        .with_capabilities(AgentCapabilities::default())
        .with_quota_provider(Arc::new(UnmanagedAccountQuotaProvider::new(
            GROK_PROFILE_ID,
            NO_ACCOUNTS,
            NO_USAGE,
        )))
}

/// Adds Grok to the agents Moon can chat with.
pub fn init(cx: &mut App) -> Result<(), KernelError> {
    AgentProfilePlugin::new(GROK_PLUGIN_ID, descriptor())
        .with_new_chat_action::<NewGrokChat>()
        .start(cx)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grok_keeps_its_identity_and_permissions() {
        let descriptor = descriptor();
        assert!(descriptor.probe.is_some());
        assert_eq!(descriptor.id.as_str(), "grok");
        assert_eq!((descriptor.harness_factory)().id(), GROK_PROFILE_ID);
        assert_eq!(
            descriptor
                .permission_choices
                .iter()
                .map(|choice| choice.mode)
                .collect::<Vec<_>>(),
            [
                PermissionMode::Ask,
            ]
        );
    }

    #[gpui::test]
    fn registration_is_reversible(cx: &mut gpui::TestAppContext) {
        let kernel = cx.update(moon_kernel::init);
        cx.update(|cx| agent_spi::ensure_agent_registry(cx));
        kernel
            .register(AgentProfilePlugin::new(GROK_PLUGIN_ID, descriptor()))
            .expect("register Grok");
        cx.update(|cx| {
            moon_kernel::verify_plugin_reversibility(
                &kernel,
                &GROK_PLUGIN_ID,
                |_, cx| {
                    assert!(agent_spi::agent_registry(cx).contains(&GROK_PROFILE_ID));
                    Ok(())
                },
                cx,
            )
            .expect("Grok registration is reversible");
            assert!(!agent_spi::agent_registry(cx).contains(&GROK_PROFILE_ID));
        });
    }
}
