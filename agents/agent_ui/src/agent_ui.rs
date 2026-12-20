mod agent_error;
mod tool_row;

pub use agent_error::*;
pub use tool_row::*;

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Render, Window};
    use ui::{
        AgentAvatar, AgentAvatarSize, AgentAvatarState, Button, ButtonSize, ButtonStyle, IconName,
        MoonDialog, MoonStatus, PhaseLoader, PhaseLoaderMode, PhaseLoaderVariant, StatusGlyph,
        StatusGlyphKind, StatusPill, UsageRing, UsageRingSize, h_flex, prelude::*, v_flex,
    };

    struct AllComponentsRenderFixture;

    impl Render for AllComponentsRenderFixture {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            v_flex()
                .size_full()
                .bg(cx.theme().colors().background)
                .gap_2()
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new("human", "Allow once")
                                .style(ButtonStyle::PrimaryHuman)
                                .size(ButtonSize::Medium),
                        )
                        .child(
                            Button::new("agent", "Ask Claude")
                                .style(ButtonStyle::PrimaryAgent)
                                .size(ButtonSize::Medium),
                        )
                        .child(
                            Button::new("loading", "Applying")
                                .style(ButtonStyle::PrimaryHuman)
                                .loading(true),
                        )
                        .child(
                            Button::new("danger_solid", "Discard 7 files")
                                .style(ButtonStyle::DangerSolid),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .child(PhaseLoader::new("pl_indet").phase_override(0.25))
                        .child(
                            PhaseLoader::determinate("pl_det", 0.5)
                                .variant(PhaseLoaderVariant::Agent),
                        )
                        .child(PhaseLoader::new("pl_err").mode(PhaseLoaderMode::Error))
                        .child(
                            AgentAvatar::new("av_run", "Claude Code")
                                .provider_icon(IconName::AgentClaude)
                                .size(AgentAvatarSize::Transcript24)
                                .state(AgentAvatarState::Running)
                                .orbit_angle(0.4),
                        )
                        .child(
                            AgentAvatar::new("av_needs", "Codex")
                                .provider_icon(IconName::AgentCodex)
                                .state(AgentAvatarState::NeedsYou),
                        )
                        .child(
                            AgentAvatar::new("av_err", "OpenCode")
                                .provider_icon(IconName::AgentOpencode)
                                .state(AgentAvatarState::Error),
                        )
                        .child(UsageRing::new(0.42).id("ur_42"))
                        .child(UsageRing::new(0.82).id("ur_82"))
                        .child(
                            UsageRing::new(0.95)
                                .id("ur_95")
                                .size(UsageRingSize::Lg32),
                        )
                        .child(StatusPill::from_status(MoonStatus::NeedsSignIn))
                        .child(StatusPill::from_status(MoonStatus::NeedsYou))
                        .child(StatusGlyph::new(StatusGlyphKind::AgentConflicted)),
                )
                .child(
                    ToolRowFrame::new("tool_approve", "Claude wants to run")
                        .tool_kind(ToolKind::Bash)
                        .target_mono("rm -rf target/")
                        .status(ToolRowStatus::NeedsPermission { destructive: true })
                        .show_always_allow(true)
                        .expanded(true)
                        .detail("Removes build output directory"),
                )
                .child(
                    AgentErrorBlock::new(
                        "err_block",
                        "OpenCode",
                        "Couldn't start OpenCode",
                        "`opencode` was not found in PATH.",
                    )
                    .provider_icon(IconName::AgentOpencode)
                    .reassurance("Your unreviewed changes are safe.")
                    .log_lines(["exec: opencode: ENOENT"])
                    .action(AgentErrorAction::restart_agent("restart", "Restart session"))
                    .action(AgentErrorAction::secondary("settings", "Open settings"))
                    .in_session_list(true),
                )
                .child(agent_error_card_cell(AgentErrorCardCell::CouldNotStart))
                .child(agent_error_card_cell(
                    AgentErrorCardCell::StoppedUnexpectedly,
                ))
                .child(
                    MoonDialog::eclipse_confirm(
                        "eclipse_modal",
                        "Discard all changes in 7 files?",
                        "Discard 7 files",
                        |_, _, _| {},
                        |_, _, _| {},
                    )
                    .body("This can't be undone.")
                    .affected_items(["a.rs", "b.rs", "c.rs", "d.rs", "e.rs", "f.rs"])
                    .show_scrim(true),
                )
        }
    }

    #[gpui::test]
    fn renders_all_g20_components_across_nocturne_daymoon_and_eclipse(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let settings_store = settings::SettingsStore::test(cx);
            cx.set_global(settings_store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            theme_settings::load_user_theme(
                &theme::ThemeRegistry::global(cx),
                include_bytes!("../../../assets/themes/moon/moon.json"),
            )
            .expect("bundled moon themes load");
        });

        let window = cx.add_window(|_window, _cx| AllComponentsRenderFixture);

        for theme_name in [
            theme::MOON_NOCTURNE_THEME,
            theme::MOON_DAYMOON_THEME,
            theme::MOON_ECLIPSE_THEME,
        ] {
            cx.update(|cx| {
                let selected = theme::ThemeRegistry::global(cx)
                    .get(theme_name)
                    .expect("moon theme exists");
                theme::GlobalTheme::update_theme(cx, selected);
                cx.refresh_windows();
            });
            window
                .update(cx, |_, window, cx| {
                    window.refresh();
                    assert_eq!(cx.theme().name.as_ref(), theme_name);
                })
                .expect("window renders cleanly");
            cx.run_until_parked();
        }
    }
}
