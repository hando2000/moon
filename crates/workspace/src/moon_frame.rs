use gpui::{Context, Window};
use moon_actions::theme::{CycleMoonTheme, SetMoonTheme};
use theme::{
    ActiveTheme, MOON_DAYMOON_THEME, MOON_ECLIPSE_THEME, MOON_NOCTURNE_THEME,
    MOON_NOCTURNE_TRANSLUCENT_THEME, ThemeRegistry, resolve_theme_name_alias,
};

use crate::Workspace;

/// Returns the next Moon theme in the canonical `Nocturne -> Daymoon -> Eclipse -> Nocturne` cycle.
pub fn next_moon_theme_name(current_theme_name: &str) -> &'static str {
    match resolve_theme_name_alias(current_theme_name) {
        MOON_NOCTURNE_THEME | MOON_NOCTURNE_TRANSLUCENT_THEME => MOON_DAYMOON_THEME,
        MOON_DAYMOON_THEME => MOON_ECLIPSE_THEME,
        MOON_ECLIPSE_THEME => MOON_NOCTURNE_THEME,
        _ => MOON_NOCTURNE_THEME,
    }
}

pub(crate) fn cycle_moon_theme(
    workspace: &mut Workspace,
    _: &CycleMoonTheme,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let next_theme = next_moon_theme_name(cx.theme().name.as_ref());
    let fs = workspace.project().read(cx).fs().clone();
    settings::update_settings_file(fs, cx, move |settings, _cx| {
        settings.theme.theme = Some(settings::ThemeSelection::Static(settings::ThemeName(
            next_theme.into(),
        )));
    });
}

pub(crate) fn set_moon_theme(
    workspace: &mut Workspace,
    action: &SetMoonTheme,
    _window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let resolved = resolve_theme_name_alias(&action.name);
    let Ok(target_theme) = ThemeRegistry::global(cx).get(resolved) else {
        log::warn!("moon theme not found: {}", action.name);
        return;
    };
    let canonical_name: std::sync::Arc<str> = target_theme.name.as_ref().into();
    let fs = workspace.project().read(cx).fs().clone();
    settings::update_settings_file(fs, cx, move |settings, _cx| {
        settings.theme.theme = Some(settings::ThemeSelection::Static(settings::ThemeName(
            canonical_name,
        )));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::init_test;
    use fs::FakeFs;
    use gpui::TestAppContext;
    use project::Project;
    use serde_json::json;
    use settings::{SettingsStore, ThemeName, ThemeSelection};
    use std::{sync::Arc, time::Duration};
    use util::path;

    #[test]
    fn next_moon_theme_name_cycles_nocturne_daymoon_eclipse() {
        assert_eq!(next_moon_theme_name("Moon Nocturne"), "Moon Daymoon");
        assert_eq!(
            next_moon_theme_name("Moon Nocturne Translucent"),
            "Moon Daymoon"
        );
        assert_eq!(next_moon_theme_name("Moon Daymoon"), "Moon Eclipse");
        assert_eq!(next_moon_theme_name("Moon Eclipse"), "Moon Nocturne");

        assert_eq!(next_moon_theme_name("Moon Dark"), "Moon Daymoon");
        assert_eq!(next_moon_theme_name("Moon Light"), "Moon Eclipse");
        assert_eq!(
            next_moon_theme_name("Moon Dark Translucent"),
            "Moon Daymoon"
        );

        assert_eq!(next_moon_theme_name("One Dark"), "Moon Nocturne");
    }

    #[gpui::test]
    async fn test_cycle_moon_theme_cycles_nocturne_daymoon_eclipse_and_persists(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        cx.update(|cx| {
            theme_settings::load_user_theme(
                &ThemeRegistry::global(cx),
                include_bytes!("../../../assets/themes/moon/moon.json"),
            )
            .unwrap();
        });

        let fs = FakeFs::new(cx.executor());
        let settings_fs: Arc<dyn fs::Fs> = fs.clone();
        fs.insert_tree(path!("/root"), json!({ "file.rs": "fn main() {}\n" }))
            .await;

        let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        workspace.update_in(cx, |_workspace, _window, cx| {
            settings::update_settings_file(settings_fs.clone(), cx, |settings, _cx| {
                settings.theme.theme = Some(ThemeSelection::Static(ThemeName(
                    MOON_NOCTURNE_THEME.into(),
                )));
            });
        });
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(cx.theme().name.as_ref(), MOON_NOCTURNE_THEME));

        for expected in [MOON_DAYMOON_THEME, MOON_ECLIPSE_THEME, MOON_NOCTURNE_THEME] {
            workspace.update_in(cx, |workspace, window, cx| {
                cycle_moon_theme(workspace, &CycleMoonTheme, window, cx);
            });
            cx.executor().advance_clock(Duration::from_millis(200));
            cx.run_until_parked();

            cx.read(|cx| assert_eq!(cx.theme().name.as_ref(), expected));
            let settings_text = SettingsStore::load_settings(&settings_fs).await.unwrap();
            let parsed: serde_json::Value =
                settings::parse_json_with_comments(&settings_text).unwrap();
            assert_eq!(parsed["theme"], json!(expected));
        }
    }

    #[gpui::test]
    async fn test_set_moon_theme_supports_canonical_and_legacy_aliases(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(|cx| {
            theme_settings::load_user_theme(
                &ThemeRegistry::global(cx),
                include_bytes!("../../../assets/themes/moon/moon.json"),
            )
            .unwrap();
        });

        let fs = FakeFs::new(cx.executor());
        let settings_fs: Arc<dyn fs::Fs> = fs.clone();
        fs.insert_tree(path!("/root"), json!({ "file.rs": "fn main() {}\n" }))
            .await;

        let project = Project::test(fs.clone(), [path!("/root").as_ref()], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));

        workspace.update_in(cx, |workspace, window, cx| {
            set_moon_theme(
                workspace,
                &SetMoonTheme {
                    name: "Moon Light".to_string(),
                },
                window,
                cx,
            );
        });
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(cx.theme().name.as_ref(), MOON_DAYMOON_THEME));

        workspace.update_in(cx, |workspace, window, cx| {
            set_moon_theme(
                workspace,
                &SetMoonTheme {
                    name: MOON_ECLIPSE_THEME.to_string(),
                },
                window,
                cx,
            );
        });
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(cx.theme().name.as_ref(), MOON_ECLIPSE_THEME));

        workspace.update_in(cx, |workspace, window, cx| {
            set_moon_theme(
                workspace,
                &SetMoonTheme {
                    name: "Nonexistent Theme".to_string(),
                },
                window,
                cx,
            );
        });
        cx.executor().advance_clock(Duration::from_millis(200));
        cx.run_until_parked();
        cx.read(|cx| assert_eq!(cx.theme().name.as_ref(), MOON_ECLIPSE_THEME));
        let settings_text = SettingsStore::load_settings(&settings_fs).await.unwrap();
        let parsed: serde_json::Value = settings::parse_json_with_comments(&settings_text).unwrap();
        assert_eq!(parsed["theme"], json!(MOON_ECLIPSE_THEME));
    }

    #[test]
    fn default_macos_keymap_binds_alt_cmd_t_globally_to_cycle_moon_theme() {
        let keymap: Vec<serde_json::Value> = settings::parse_json_with_comments(include_str!(
            "../../../assets/keymaps/default-macos.json"
        ))
        .unwrap();

        let global_block = keymap
            .iter()
            .find(|entry| entry.get("context").is_none())
            .expect("missing global keymap block");
        assert_eq!(
            global_block["bindings"]["alt-cmd-t"],
            json!("theme::CycleMoonTheme")
        );

        let pane_blocks = keymap
            .iter()
            .filter(|entry| entry.get("context").and_then(|c| c.as_str()) == Some("Pane"));
        for pane in pane_blocks {
            assert!(
                pane["bindings"].get("alt-cmd-t").is_none(),
                "Pane context must not shadow global alt-cmd-t"
            );
        }
    }
}
