use std::sync::Arc;

use fs::{FakeFs, Fs as _};
use gpui::{Entity, Modifiers, TestAppContext, UpdateGlobal as _, VisualTestContext, px, size};
use settings::SettingsStore;
use workspace::AppState;

use super::*;

fn stats(piece: &str, turns: u64, applied: u64) -> PieceStats {
    PieceStats {
        piece: piece.into(),
        runs: 20,
        applied,
        timed_out: 0,
        failed: 0,
        added_tokens: 601,
        turns,
    }
}

async fn open_settings(
    sandbox: fn() -> SandboxCapabilities,
    cx: &mut TestAppContext,
) -> (Arc<FakeFs>, Entity<SettingsWindow>, &mut VisualTestContext) {
    let filesystem = FakeFs::new(cx.executor());
    filesystem
        .create_dir(paths::config_dir())
        .await
        .expect("config folder");
    filesystem
        .insert_file(paths::settings_file(), b"{}".to_vec())
        .await;
    cx.update(|cx| {
        crate::test::register_settings(cx);
        AppState::set_global(AppState::test(cx), cx);
        <dyn fs::Fs>::set_global(filesystem.clone(), cx);
        crate::init_renderers(cx);
        agent_pieces::init(cx).expect("pieces");
    });
    let (settings, cx) = cx.add_window_view(|window, cx| {
        let mut settings = SettingsWindow::new(None, window, cx);
        settings.harness.check_sandbox = sandbox;
        settings
    });
    cx.simulate_resize(size(px(1200.), px(1600.)));
    settings.update_in(cx, |settings, window, cx| {
        assert!(settings.navigate_to_setting("native_agent.harness", window, cx));
    });
    cx.run_until_parked();
    (filesystem, settings, cx)
}

/// Clicks a control and hands the settings file it wrote back to the settings store.
async fn click(
    control: &'static str,
    filesystem: &FakeFs,
    cx: &mut VisualTestContext,
) -> serde_json::Value {
    let bounds = cx.debug_bounds(control).expect("the control is on screen");
    cx.simulate_click(bounds.center(), Modifiers::default());
    cx.run_until_parked();
    let text = filesystem
        .load(paths::settings_file())
        .await
        .expect("settings file");
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.set_user_settings(&text, cx).expect("valid settings");
        })
    });
    cx.run_until_parked();
    serde_json::from_str(&text).expect("settings are JSON")
}

#[gpui::test]
async fn a_switch_writes_its_piece_for_the_selected_model(cx: &mut TestAppContext) {
    let (filesystem, settings, cx) =
        open_settings(|| SandboxCapabilities::FilesystemAndNetwork, cx).await;
    settings.read_with(cx, |settings, cx| {
        for piece in agent_pieces::registered_pieces(cx) {
            assert!(
                !piece_is_on(None, &settings.harness_model(cx), &piece),
                "{} starts off",
                piece.title
            );
        }
    });
    settings.update(cx, |settings, cx| {
        settings.select_harness_model("model-a".into(), cx)
    });
    cx.run_until_parked();
    let written = click("harness-piece-enclosing_symbols", &filesystem, cx).await;
    assert_eq!(
        written["native_agent"],
        serde_json::json!({"harness": {"pieces": {"model-a": {"enclosing_symbols": true}}}})
    );

    settings.update(cx, |settings, cx| {
        settings.select_harness_model("model-b".into(), cx)
    });
    cx.run_until_parked();
    click("harness-piece-read_symbol", &filesystem, cx).await;
    settings.update(cx, |settings, cx| {
        settings.select_harness_model("model-a".into(), cx)
    });
    cx.run_until_parked();
    let written = click("harness-piece-enclosing_symbols", &filesystem, cx).await;
    assert_eq!(
        written["native_agent"],
        serde_json::json!({"harness": {"pieces": {
            "model-a": {"enclosing_symbols": false},
            "model-b": {"read_symbol": true},
        }}})
    );
}

#[gpui::test]
async fn the_sandbox_switch_turns_confinement_off_and_on(cx: &mut TestAppContext) {
    let (filesystem, settings, cx) =
        open_settings(|| SandboxCapabilities::FilesystemAndNetwork, cx).await;
    settings.read_with(cx, |settings, _| {
        assert_eq!(
            settings.harness.sandbox,
            Some(SandboxCapabilities::FilesystemAndNetwork)
        )
    });
    for expected in [false, true] {
        let written = click("sandbox-commands", &filesystem, cx).await;
        assert_eq!(
            written["native_agent"],
            serde_json::json!({"sandbox_commands": expected})
        );
    }
}

#[gpui::test]
async fn without_a_sandbox_the_switch_does_nothing_and_says_why(cx: &mut TestAppContext) {
    let (filesystem, settings, cx) = open_settings(|| SandboxCapabilities::Unavailable, cx).await;
    settings.read_with(cx, |settings, _| {
        assert_eq!(
            settings.harness.sandbox,
            Some(SandboxCapabilities::Unavailable)
        )
    });
    let written = click("sandbox-commands", &filesystem, cx).await;
    assert_eq!(written, serde_json::json!({}));

    for (capabilities, enabled, text) in [
        (None, true, "Checking"),
        (
            Some(SandboxCapabilities::Unavailable),
            true,
            "isn't available",
        ),
        (
            Some(SandboxCapabilities::Filesystem),
            true,
            "off the network",
        ),
        (
            Some(SandboxCapabilities::FilesystemAndNetwork),
            true,
            "No network",
        ),
        (
            Some(SandboxCapabilities::FilesystemAndNetwork),
            false,
            "your full access",
        ),
    ] {
        let (description, _) = sandbox_description(capabilities, enabled);
        assert!(description.contains(text), "{description}");
    }
}

#[test]
fn measurements_say_only_what_was_recorded() {
    let line = |measurements: &Measurements| {
        let (measured, sample) = measured_line(measurements, &ENCLOSING_SYMBOLS.into());
        format!("{measured} {sample}").trim_end().to_string()
    };
    let loaded = |turns, applied| {
        Measurements::Loaded(vec![
            stats(FAILURE_PACKET, 9, 9),
            stats(ENCLOSING_SYMBOLS, turns, applied),
        ])
    };
    assert_eq!(line(&Measurements::Loading), "Loading…");
    assert_eq!(
        line(&Measurements::Unavailable),
        "Measurements aren't available"
    );
    assert_eq!(line(&Measurements::Loaded(Vec::new())), "Not measured yet");
    assert_eq!(line(&loaded(1, 0)), "Nothing added yet · 1 turn");
    let mut slow = stats(ENCLOSING_SYMBOLS, 1, 0);
    slow.timed_out = 2;
    assert_eq!(
        line(&Measurements::Loaded(vec![slow])),
        "Too slow for 2 of 20 results, so nothing was added · 1 turn"
    );
    assert_eq!(
        line(&loaded(6, 14)),
        "+101 tokens per turn, added to 14 of 20 results · 6 turns"
    );
}

#[test]
fn profiles_list_every_model_once_with_the_default_first() {
    let choices = PieceChoices::from([
        ("*".to_string(), Default::default()),
        ("m".to_string(), Default::default()),
        ("a".to_string(), Default::default()),
    ]);
    assert_eq!(
        profile_models(
            "m".into(),
            Some(&"z".to_string()),
            Some(&choices),
            &["b".into(), "a".into()],
        ),
        ["m", "a", "b", "z"]
    );
}
