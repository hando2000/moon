use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use agent_spi::{
    CancellationToken, PieceId, PieceOutcome, ToolCall, ToolResult, TransformContext,
    apply_transforms,
};
use gpui::{TestAppContext, UpdateGlobal as _};
use project::{FakeFs, project_settings::ProjectSettings};
use settings::{Settings as _, SettingsStore};

use super::*;

fn init_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        ProjectSettings::register(cx);
    });
}

async fn project_with(
    files: serde_json::Value,
    cx: &mut TestAppContext,
) -> (Arc<FakeFs>, Entity<Project>) {
    init_settings(cx);
    let filesystem = FakeFs::new(cx.executor());
    filesystem.insert_tree("/project", files).await;
    let project = Project::test(filesystem.clone(), [Path::new("/project")], cx).await;
    project.read_with(cx, |project, _| {
        project.languages().add(language::rust_lang())
    });
    (filesystem, project)
}

fn context(deadline: Duration) -> TransformContext {
    TransformContext {
        working_directory: "/project".into(),
        cancellation: CancellationToken::new(),
        deadline,
        max_tokens: MAX_PACKET_TOKENS,
    }
}

fn check() -> ToolCall {
    ToolCall::Exec {
        command: "cargo check".into(),
    }
}

fn search() -> ToolCall {
    ToolCall::Search {
        pattern: "x".into(),
        path: None,
    }
}

async fn annotate(
    id: &str,
    project: &Entity<Project>,
    call: ToolCall,
    raw: &str,
    is_error: bool,
    cx: &mut TestAppContext,
) -> (ToolResult, PieceOutcome) {
    let session = cx.update(|cx| SymbolSession::new(project, cx));
    let piece = builtin(id, Some(session.resolver().clone())).expect("built-in piece");
    let (result, runs) = apply_transforms(
        &[piece],
        &context(Duration::from_secs(60)),
        &call,
        ToolResult::new(raw.into(), is_error),
    )
    .await;
    (result, runs[0].outcome)
}

fn added(result: &ToolResult) -> &str {
    result
        .annotations()
        .first()
        .map_or("", |annotation| annotation.text.as_str())
}

#[gpui::test]
async fn search_rows_get_their_symbols_once_each(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_, project) = project_with(
        serde_json::json!({
            "a.rs": "fn one() {\n    let x = 1;\n    let y = x;\n}\n\nconst X: u32 = 1;\n// x\n",
            "b.txt": "x\n",
        }),
        cx,
    )
    .await;
    let raw = "a.rs:2:     let x = 1;\na.rs:3:     let y = x;\na.rs:7: // x\nb.txt:1: x";
    let (result, outcome) = annotate(ENCLOSING_SYMBOLS, &project, search(), raw, false, cx).await;
    assert_eq!(outcome, PieceOutcome::Applied);
    assert_eq!(
        result.model_view(),
        format!("{raw}\n\n[added by Moon: Enclosing symbols]\na.rs:1-4 one")
    );

    let (result, outcome) = annotate(
        ENCLOSING_SYMBOLS,
        &project,
        search(),
        "a.rs:2:     let x = 9;",
        false,
        cx,
    )
    .await;
    assert_eq!(outcome, PieceOutcome::NothingToAdd, "the line changed");
    assert_eq!(result.model_view(), "a.rs:2:     let x = 9;");
}

#[gpui::test]
async fn compile_errors_get_the_function_around_them(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_, project) = project_with(
        serde_json::json!({"src": {"lib.rs": include_str!("../test_data/three_errors_source.txt")}}),
        cx,
    )
    .await;
    let raw = include_str!("../test_data/three_errors.txt");
    let (result, _) = annotate(FAILURE_PACKET, &project, check(), raw, true, cx).await;
    assert_eq!(
        added(&result),
        "\
error[E0308]: mismatched types
at src/lib.rs:6:29
help: try using a conversion method
in impl Point::double (src/lib.rs:4-8):
4:     /// Doubles.
5:     fn double(&self) -> u32 {
6:         let value: String = self.x;
7:         value * 2
8:     }

error[E0369]: cannot multiply `String` by `{integer}`
at src/lib.rs:7:15
note: `String` does not implement `Mul<{integer}>`
note: `String` is defined in another crate
in impl Point::double (src/lib.rs:4-8), shown above

error[E0308]: mismatched types
at src/lib.rs:14:11
note: function defined here
in caller (src/lib.rs:13-15):
13: fn caller() {
14:     takes(\"one\");
15: }"
    );

    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/project/src/lib.rs", cx)
        })
        .await
        .expect("buffer");
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "// moved\n// moved\n")], None, cx)
    });
    let (result, _) = annotate(FAILURE_PACKET, &project, check(), raw, true, cx).await;
    assert!(
        !added(&result).contains("fn double"),
        "code that no longer matches the error must not be shown: {}",
        added(&result)
    );

    let (result, outcome) =
        annotate(FAILURE_PACKET, &project, check(), "Finished", false, cx).await;
    assert_eq!(outcome, PieceOutcome::NothingToAdd);
    assert_eq!(result.model_view(), "Finished");
}

#[gpui::test]
async fn macro_errors_and_panics_show_the_calling_function(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let (_, project) = project_with(
        serde_json::json!({"src": {"lib.rs": include_str!("../test_data/macro_error_source.txt")}}),
        cx,
    )
    .await;
    let raw = include_str!("../test_data/macro_error.txt");
    let (result, _) = annotate(FAILURE_PACKET, &project, check(), raw, true, cx).await;
    assert!(
        added(&result).contains("pub fn uses_macro"),
        "{}",
        added(&result)
    );

    let (_, project) = project_with(
        serde_json::json!({"src": {"lib.rs": include_str!("../test_data/test_panic_source.txt")}}),
        cx,
    )
    .await;
    let raw = include_str!("../test_data/test_panic.txt");
    let (result, _) = annotate(FAILURE_PACKET, &project, check(), raw, true, cx).await;
    assert!(
        added(&result).contains("in tests::adds") && added(&result).contains("super::add(3, 1)"),
        "{}",
        added(&result)
    );
}

fn set_pieces(pieces: &[(&str, &str, bool)], cx: &mut App) {
    let mut choices = PieceChoices::new();
    for (model, piece, enabled) in pieces {
        choices
            .entry(model.to_string())
            .or_default()
            .insert(piece.to_string(), *enabled);
    }
    SettingsStore::update_global(cx, |store, cx| {
        store.update_user_settings(cx, |settings| {
            settings
                .namespace_mut::<NativeAgentSettingsContent>()
                .harness = Some(NativeAgentHarnessContent {
                pieces: Some(choices),
            });
        });
    });
}

#[gpui::test]
async fn settings_choose_pieces_and_a_project_can_only_turn_them_off(cx: &mut TestAppContext) {
    let (_, project) = project_with(serde_json::json!({"a.rs": ""}), cx).await;
    let folder = tempfile::tempdir().expect("project folder");
    let enabled = |model: &str, cx: &mut TestAppContext| {
        cx.update(|cx| {
            let turn = TurnPieces::for_turn(&project, folder.path(), Some(model), cx);
            let pieces = turn
                .pieces
                .iter()
                .map(|piece| piece.id())
                .collect::<Vec<PieceId>>();
            (pieces, turn.tools.len())
        })
    };
    assert_eq!(
        enabled("m", cx),
        (vec![], 0),
        "nothing runs before the plugin starts"
    );
    cx.update(|cx| init(cx).expect("pieces plugin"));
    assert_eq!(enabled("m", cx), (vec![], 0), "every piece starts off");

    let settings_folder = folder.path().join(".moon");
    std::fs::create_dir(&settings_folder).expect("settings folder");
    let write = |text: &str| {
        std::fs::write(settings_folder.join("settings.json"), text).expect("project settings")
    };
    write(r#"{"native_agent":{"harness":{"pieces":{"*":{"read_symbol":true}}}}}"#);
    assert_eq!(
        enabled("m", cx),
        (vec![], 0),
        "a project cannot turn one on"
    );

    cx.update(|cx| {
        set_pieces(
            &[
                ("*", READ_SYMBOL, true),
                ("*", ENCLOSING_SYMBOLS, true),
                ("m", ENCLOSING_SYMBOLS, false),
            ],
            cx,
        )
    });
    assert_eq!(enabled("m", cx), (vec![READ_SYMBOL.into()], 1));
    assert_eq!(
        enabled("other", cx),
        (vec![ENCLOSING_SYMBOLS.into(), READ_SYMBOL.into()], 1)
    );

    // Project files may hold comments, like the person's own settings.
    write(
        "{\n// off here\n\"native_agent\":{\"harness\":{\"pieces\":{\"*\":{\"read_symbol\":false}}}}}",
    );
    assert_eq!(enabled("other", cx), (vec![ENCLOSING_SYMBOLS.into()], 0));
    write("not json");
    assert_eq!(enabled("m", cx), (vec![READ_SYMBOL.into()], 1));
}

#[test]
fn a_switch_changes_one_piece_of_one_model() {
    let mut content = NativeAgentSettingsContent::default();
    assert_eq!(content.piece_choices(), None);
    content.set_piece("a", &ENCLOSING_SYMBOLS.into(), true);
    content.set_piece("b", &READ_SYMBOL.into(), true);
    content.set_piece("a", &FAILURE_PACKET.into(), false);
    assert_eq!(
        serde_json::to_value(content.piece_choices()).expect("choices"),
        serde_json::json!({
            "a": {"enclosing_symbols": true, "failure_packet": false},
            "b": {"read_symbol": true},
        })
    );
}

#[test]
fn the_check_limit_stays_in_range() {
    for (setting, limit) in [(None, 3), (Some(0), 1), (Some(7), 7), (Some(99), 20)] {
        let content = NativeAgentSettingsContent {
            max_failed_checks: setting,
            ..Default::default()
        };
        assert_eq!(content.validated_max_failed_checks(), limit);
    }
}

#[gpui::test]
fn the_registry_is_reversible(cx: &mut TestAppContext) {
    let kernel = cx.update(moon_kernel::init);
    kernel.register(AgentPiecesPlugin).expect("register");
    cx.update(|cx| {
        moon_kernel::verify_plugin_reversibility(
            &kernel,
            &AGENT_PIECES_PLUGIN_ID,
            |kernel, _| {
                assert_eq!(kernel.shared(&PIECE_REGISTRY_SERVICE)?.pieces().len(), 3);
                Ok(())
            },
            cx,
        )
        .expect("reversible");
    });
}

/// Prints how long enrichment takes; it does not assert a time, because test machines vary.
/// Run with `--nocapture`.
#[gpui::test]
async fn enrichment_time_on_a_long_file(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let mut source = String::new();
    for index in 0..1000 {
        source.push_str(&format!(
            "/// Function {index}.\nfn function_{index}(value: u32) -> u32 {{\n    let result = value + {index};\n    result\n}}\n"
        ));
    }
    let (_, project) = project_with(serde_json::json!({"long.rs": source}), cx).await;
    let raw = (0..20)
        .map(|index| {
            format!(
                "long.rs:{}:     let result = value + {};",
                index * 250 + 3,
                index * 50
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let session = cx.update(|cx| SymbolSession::new(&project, cx));
    let piece =
        builtin(ENCLOSING_SYMBOLS, Some(session.resolver().clone())).expect("built-in piece");
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/project/long.rs", cx)
        })
        .await
        .expect("buffer");
    let mut cold = Vec::new();
    let mut cached = Vec::new();
    for round in 0..40 {
        buffer.update(cx, |buffer, cx| {
            let end = buffer.len();
            buffer.edit([(end..end, format!("// {round}\n"))], None, cx)
        });
        for times in [&mut cold, &mut cached] {
            let started_at = Instant::now();
            let (result, _) = apply_transforms(
                std::slice::from_ref(&piece),
                &context(Duration::from_secs(60)),
                &search(),
                ToolResult::new(raw.clone(), false),
            )
            .await;
            times.push(started_at.elapsed());
            assert_eq!(added(&result).lines().count(), 20);
        }
    }
    for (label, mut times) in [("after an edit", cold), ("unchanged file", cached)] {
        times.sort();
        println!(
            "enclosing_symbols, 5,000 lines, 20 matches, {label}: p50 {:?}, p95 {:?}",
            times[times.len() / 2],
            times[times.len() * 95 / 100]
        );
    }
}
