use super::tests::{bind_composer_keys, composer_text, matches};
use super::*;
use crate::session::tests::{new_store, run_until};
use gpui::{EntityInputHandler as _, TestAppContext, VisualTestContext};
use project::FakeFs;

#[gpui::test]
async fn composing_vietnamese_does_not_send_and_can_be_undone(cx: &mut TestAppContext) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    bind_composer_keys(cx);
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = new_store(directory.path(), cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
    let session = store.update(cx, |store, cx| {
        store.create_session(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            directory.path().to_path_buf(),
            cx,
        )
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        ChatView::new(
            session.clone(),
            store.clone(),
            project,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.composer.focus_handle(cx), cx);
        view.composer.update(cx, |editor, cx| {
            editor.replace_and_mark_text_in_range(None, "tiêng", None, window, cx);
        });
    });
    cx.simulate_keystrokes("enter");
    cx.dispatch_action(crate::AcceptCommand);
    assert_eq!(composer_text(&view, cx), "tiêng");
    session.read_with(cx, |session, _| {
        assert!(session.entries().is_empty());
        assert!(session.queue().is_empty());
        assert!(!session.is_working());
    });
    view.update_in(cx, |view, window, cx| {
        view.composer.update(cx, |editor, cx| {
            editor.replace_text_in_range(None, "tiếng", window, cx);
            assert_eq!(editor.text(cx), "tiếng");
        });
        view.set_docked(true, window, cx);
        view.set_docked(false, window, cx);
        assert_eq!(view.composer.read(cx).text(cx), "tiếng");
        view.composer.update(cx, |editor, cx| {
            editor.undo(&Default::default(), window, cx)
        });
    });
    assert!(composer_text(&view, cx).is_empty());
}

#[gpui::test]
async fn sending_vietnamese_precomposed_and_combining_text_preserves_diacritics(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    bind_composer_keys(cx);
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = new_store(directory.path(), cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
    let session = store.update(cx, |store, cx| {
        store.create_session(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            directory.path().to_path_buf(),
            cx,
        )
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        ChatView::new(
            session.clone(),
            store.clone(),
            project,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    let combined_prompt = "Tiếng Việt có dấu\nTie\u{0302}\u{0301}ng Vie\u{0323}\u{0302}t";
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.composer.focus_handle(cx), cx);
        view.composer.update(cx, |editor, cx| {
            editor.replace_and_mark_text_in_range(None, "tiêng", None, window, cx);
        });
    });
    cx.simulate_keystrokes("enter");
    assert!(session.read_with(cx, |session, _| session.entries().is_empty()));

    view.update_in(cx, |view, window, cx| {
        view.composer.update(cx, |editor, cx| {
            editor.replace_text_in_range(None, combined_prompt, window, cx);
        });
    });
    cx.simulate_keystrokes("enter");
    assert_eq!(composer_text(&view, cx), "");
    session.read_with(cx, |session, _| {
        assert!(session.entries().iter().any(|entry| {
            matches!(entry, Entry::User { text, .. } if text.as_ref() == combined_prompt)
        }));
    });
}

#[gpui::test]
async fn an_unregistered_provider_keeps_the_draft_and_never_sends_on_return(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    bind_composer_keys(cx);
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = new_store(directory.path(), cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
    let kind = plugin_agent_claude::CLAUDE_CODE_PROFILE_ID;
    let session = store.update(cx, |store, cx| {
        store.create_session(kind.clone(), directory.path().to_path_buf(), cx)
    });
    let descriptor = cx.update(|cx| {
        let registry = agent_spi::agent_registry(cx);
        let descriptor = registry.get(&kind).expect("test provider registered");
        assert!(registry.remove(&kind));
        agent_spi::notify_agent_registry_changed(cx);
        descriptor
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        ChatView::new(
            session.clone(),
            store.clone(),
            project,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    view.update_in(cx, |view, window, cx| {
        assert!(view.render_provider_issue(cx).is_some());
        window.focus(&view.composer.focus_handle(cx), cx);
    });
    cx.simulate_input("scenario:happy");
    cx.simulate_keystrokes("enter");
    assert_eq!(composer_text(&view, cx), "scenario:happy");
    session.read_with(cx, |session, _| assert!(session.entries().is_empty()));

    cx.update(|_, cx| {
        agent_spi::agent_registry(cx).insert(descriptor);
        agent_spi::notify_agent_registry_changed(cx);
    });
    cx.run_until_parked();
    assert_eq!(composer_text(&view, cx), "scenario:happy");
    session.read_with(cx, |session, _| assert!(!session.is_working()));
    cx.simulate_keystrokes("enter");
    session.read_with(cx, |session, _| {
        assert!(session.entries().iter().any(|entry| {
            matches!(entry, Entry::User { text, .. } if text.as_ref() == "scenario:happy")
        }));
    });
}

#[gpui::test]
async fn at_mentions_search_project_files(cx: &mut TestAppContext) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    bind_composer_keys(cx);
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = new_store(directory.path(), cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/proj",
        serde_json::json!({ "src": { "main.rs": "", "lib.rs": "" }, "README.md": "" }),
    )
    .await;
    let project = project::Project::test(fs, [std::path::Path::new("/proj")], cx).await;
    let session = store.update(cx, |store, cx| {
        store.create_session(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            "/proj".into(),
            cx,
        )
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        ChatView::new(
            session.clone(),
            store.clone(),
            project,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.composer.focus_handle(cx), cx)
    });
    cx.simulate_input("look at @");
    cx.run_until_parked();
    assert_eq!(matches(&view, cx), ["src", "README.md"]);
    cx.simulate_input("mai");
    cx.run_until_parked();
    assert_eq!(matches(&view, cx), ["main.rs"]);
    cx.simulate_keystrokes("enter");
    assert_eq!(composer_text(&view, cx), "look at @src/main.rs ");
    let shown = view.update(cx, |view, cx| {
        view.composer
            .update(cx, |editor, cx| editor.display_text(cx))
    });
    assert_eq!(shown, "look at ⋯ ");
    view.update_in(cx, |view, window, cx| {
        view.composer.update(cx, |editor, cx| {
            editor.backspace(&editor::actions::Backspace, window, cx);
            editor.backspace(&editor::actions::Backspace, window, cx);
        })
    });
    assert_eq!(composer_text(&view, cx), "look at ");
}

#[gpui::test]
async fn saved_messages_are_found_even_after_the_chat_changes(cx: &mut TestAppContext) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = new_store(directory.path(), cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
    let session = store.update(cx, |store, cx| {
        store.create_session(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            directory.path().to_path_buf(),
            cx,
        )
    });
    crate::session::tests::feed_stopped_turn(
        &session,
        "first question",
        1,
        ToolCall::Glob {
            pattern: "*.rs".into(),
        },
        cx,
    );
    crate::session::tests::feed_events(
        &session,
        vec![agent_harness::AgentEvent::TextDelta {
            text: "First answer".into(),
        }],
        cx,
    );
    crate::session::tests::feed_stopped_turn(
        &session,
        "second question",
        1,
        ToolCall::Glob {
            pattern: "*.md".into(),
        },
        cx,
    );
    let (view, cx) = cx.add_window_view(|window, cx| {
        ChatView::new(
            session.clone(),
            store.clone(),
            project,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    let reveal = |entry: usize, text: &str, cx: &mut VisualTestContext| {
        view.update(cx, |view, cx| {
            view.reveal_message(entry, text, cx)
                .then_some(view.revealed_turn)
                .flatten()
        })
    };
    let answer = session.read_with(cx, |session, _| {
        session
            .entries()
            .iter()
            .position(|entry| matches!(entry, Entry::Assistant { .. }))
    });
    assert_eq!(
        reveal(answer.expect("an answer"), "First answer", cx),
        Some(0)
    );
    assert_eq!(
        reveal(0, "second question", cx),
        Some(1),
        "a stale position falls back to the text"
    );
    assert_eq!(reveal(0, "never sent", cx), None);
}

#[gpui::test]
async fn editing_a_stopped_message_puts_it_back_in_the_input(cx: &mut TestAppContext) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = new_store(directory.path(), cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
    let session = store.update(cx, |store, cx| {
        store.create_session(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            directory.path().to_path_buf(),
            cx,
        )
    });
    crate::session::tests::feed_stopped_turn(
        &session,
        "fix teh bug",
        1,
        ToolCall::Glob {
            pattern: "*.rs".into(),
        },
        cx,
    );
    let (view, cx) = cx.add_window_view(|window, cx| {
        ChatView::new(
            session.clone(),
            store.clone(),
            project,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    view.update_in(cx, |view, window, cx| {
        view.composer
            .update(cx, |editor, cx| editor.set_text("and the docs", window, cx));
        view.edit_last_message(window, cx);
    });
    assert_eq!(composer_text(&view, cx), "fix teh bug\n\nand the docs");
    assert!(session.read_with(cx, |session, _| session.entries().is_empty()));
    assert_eq!(
        session.read_with(cx, |session, _| session.editable_message()),
        None
    );
}

#[gpui::test]
async fn at_mentions_start_with_recent_files_and_rank_files_first(cx: &mut TestAppContext) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    bind_composer_keys(cx);
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = new_store(directory.path(), cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/proj",
        serde_json::json!({
            "src": { "main.rs": "", "lib.rs": "" },
            "lib": {},
            "README.md": "",
        }),
    )
    .await;
    let project = project::Project::test(fs, [std::path::Path::new("/proj")], cx).await;
    let session = store.update(cx, |store, cx| {
        store.create_session(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            "/proj".into(),
            cx,
        )
    });
    let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
        workspace::MultiWorkspace::test_new(project.clone(), window, cx)
    });
    let workspace = multi_workspace.read_with(cx, |multi, _| multi.workspace().clone());
    for path in ["/proj/src/lib.rs", "/proj/src/main.rs"] {
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_abs_path(path.into(), Default::default(), window, cx)
            })
            .await
            .expect("open file");
    }
    let view = workspace.update_in(cx, |workspace, window, cx| {
        let weak = cx.entity().downgrade();
        let chat = cx.new(|cx| {
            ChatView::new(
                session.clone(),
                store.clone(),
                project.clone(),
                weak,
                window,
                cx,
            )
        });
        workspace.add_item_to_active_pane(Box::new(chat.clone()), None, true, window, cx);
        chat
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.composer.focus_handle(cx), cx)
    });
    cx.simulate_input("@");
    cx.run_until_parked();
    assert_eq!(matches(&view, cx), ["main.rs", "lib.rs"]);
    cx.simulate_input("lib");
    cx.run_until_parked();
    assert_eq!(matches(&view, cx), ["lib.rs", "lib"]);
}

#[gpui::test]
async fn file_links_open_read_only_in_the_side_pane(cx: &mut TestAppContext) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = new_store(directory.path(), cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/proj",
        serde_json::json!({ "src": { "main.rs": "fn main() {}\n" } }),
    )
    .await;
    let project = project::Project::test(fs, [std::path::Path::new("/proj")], cx).await;
    let session = store.update(cx, |store, cx| {
        store.create_session(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            "/proj".into(),
            cx,
        )
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        ChatView::new(
            session.clone(),
            store.clone(),
            project,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    let target = links::FileTarget {
        path: "/proj/src/main.rs".into(),
        line: Some(1),
    };
    view.update_in(cx, |view, window, cx| {
        view.open_file_in_side_pane(target, window, cx)
    });
    cx.run_until_parked();
    view.read_with(cx, |view, cx| {
        let Some(side_pane::SidePaneContent::File { editor, .. }) = view.side_pane_content() else {
            panic!("expected the file in the side pane");
        };
        let editor = editor.read(cx);
        assert!(editor.read_only(cx));
        assert_eq!(editor.text(cx), "fn main() {}\n");
    });
    view.update_in(cx, |view, window, cx| view.close_side_pane(window, cx));
    assert!(view.read_with(cx, |view, _| view.side_pane_content().is_none()));
}

#[gpui::test]
async fn dollar_menu_lists_claude_skills(cx: &mut TestAppContext) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    bind_composer_keys(cx);
    let directory = tempfile::tempdir().expect("temporary directory");
    let skill = directory.path().join(".claude/skills/review");
    std::fs::create_dir_all(&skill).expect("skill directory");
    std::fs::write(skill.join("SKILL.md"), "body").expect("skill file");
    let store = new_store(directory.path(), cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
    let session = store.update(cx, |store, cx| {
        store.create_session(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            directory.path().to_path_buf(),
            cx,
        )
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        ChatView::new(
            session.clone(),
            store.clone(),
            project,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.composer.focus_handle(cx), cx)
    });

    cx.simulate_input("use $");
    run_until(cx, |cx| {
        store.read_with(cx, |store, _| {
            store
                .commands(
                    &plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
                    directory.path(),
                )
                .is_some_and(|catalog| catalog.loaded)
        })
    });
    assert_eq!(matches(&view, cx), ["review"]);
    cx.simulate_keystrokes("enter");
    assert_eq!(composer_text(&view, cx), "use $review ");
    view.read_with(cx, |view, _| {
        assert_eq!(
            view.composer_skills,
            [agent_harness::SkillRef {
                name: "review".into(),
                path: "claude-skill:review".into(),
            }]
        )
    });
}

#[gpui::test]
async fn slash_menu_inserts_agent_commands_and_runs_moon_commands(cx: &mut TestAppContext) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    bind_composer_keys(cx);
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = new_store(directory.path(), cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
    let session = store.update(cx, |store, cx| {
        store.create_session(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            directory.path().to_path_buf(),
            cx,
        )
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        ChatView::new(
            session.clone(),
            store.clone(),
            project,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.composer.focus_handle(cx), cx)
    });

    cx.simulate_input("/re");
    run_until(cx, |cx| {
        store.read_with(cx, |store, _| {
            store
                .commands(
                    &plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
                    directory.path(),
                )
                .is_some_and(|catalog| catalog.loaded)
        })
    });
    assert_eq!(matches(&view, cx), ["review", "resume"]);
    cx.simulate_keystrokes("down down enter");
    assert_eq!(composer_text(&view, cx), "/review ");
    let shown = view.update(cx, |view, cx| {
        view.composer
            .update(cx, |editor, cx| editor.display_text(cx))
    });
    assert_eq!(shown, "⋯ ");
    view.read_with(cx, |view, _| assert!(view.command_menu.is_none()));

    view.update_in(cx, |view, window, cx| {
        view.composer
            .update(cx, |editor, cx| editor.clear(window, cx))
    });
    cx.simulate_input("/");
    assert!(matches(&view, cx).contains(&"compact".to_string()));
    cx.simulate_keystrokes("escape");
    view.read_with(cx, |view, _| assert!(view.command_menu.is_none()));
    cx.simulate_input("sto");
    assert_eq!(matches(&view, cx), ["stop"]);
    cx.simulate_keystrokes("enter");
    assert_eq!(composer_text(&view, cx), "");

    cx.simulate_input("/");
    let names = matches(&view, cx);
    assert!(!names.contains(&"usage".to_string()));
    assert_eq!(names.iter().filter(|name| *name == "model").count(), 1);
    cx.simulate_keystrokes("escape");
    cx.simulate_input("usage now");
    cx.simulate_keystrokes("enter");
    assert_eq!(composer_text(&view, cx), "");
    session.read_with(cx, |session, _| assert!(session.entries().is_empty()));

    cx.simulate_input("/nothing-like-this");
    assert!(matches(&view, cx).is_empty());
    cx.simulate_keystrokes("enter");
    assert_eq!(composer_text(&view, cx), "");
    session.read_with(cx, |session, _| {
        assert!(matches!(
            session.entries().first(),
            Some(Entry::User { text, .. }) if text.as_ref() == "/nothing-like-this"
        ))
    });
}

#[gpui::test]
async fn a_suggestion_fills_the_composer_without_sending(cx: &mut TestAppContext) {
    cx.update(|cx| {
        workspace::AppState::test(cx);
        editor::init(cx);
    });
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = new_store(directory.path(), cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
    let kind = plugin_agent_claude::CLAUDE_CODE_PROFILE_ID;
    let session = store.update(cx, |store, cx| {
        store.create_session(kind.clone(), directory.path().to_path_buf(), cx)
    });
    let agent_name = cx.update(|cx| agent_spi::agent_registry(cx).display_name(&kind));
    let (view, cx) = cx.add_window_view(|window, cx| {
        ChatView::new(
            session.clone(),
            store.clone(),
            project,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    view.update_in(cx, |view, window, cx| {
        assert_eq!(
            view.composer_placeholder,
            scene::composer_placeholder(scene::ComposerState::Ready, &agent_name)
        );
        assert!(view.composer_placeholder.contains(agent_name.as_ref()));
        assert_eq!(view.composer_state(cx), scene::ComposerState::Ready);
        assert!(!view.composer_has_content(cx));

        view.fill_composer(scene::SUGGESTIONS[1], window, cx);
        assert_eq!(view.composer.read(cx).text(cx), scene::SUGGESTIONS[1]);
        assert!(view.composer_has_content(cx));
        assert!(view.composer.focus_handle(cx).is_focused(window));

        view.composer
            .update(cx, |editor, cx| editor.set_text("   ", window, cx));
        assert!(!view.composer_has_content(cx));
        view.attachments
            .push(std::path::PathBuf::from("/tmp/screenshot.png"));
        assert!(view.composer_has_content(cx));
    });
    session.read_with(cx, |session, _| {
        assert!(session.entries().is_empty());
        assert!(!session.is_working());
    });
}

#[gpui::test]
async fn command_enter_allows_a_pending_request_once_when_the_composer_is_empty(
    cx: &mut TestAppContext,
) {
    cx.update(|cx| {
        gpui_tokio::init(cx);
        workspace::AppState::test(cx);
        editor::init(cx);
        command_palette_hooks::init(cx);
        crate::init(None, cx);
    });
    let directory = tempfile::tempdir().expect("temporary directory");
    let store = new_store(directory.path(), cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    cx.update(|cx| AgentStore::install_as_global_for_test(store.clone(), cx));
    let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
    let session = store.update(cx, |store, cx| {
        store.create_session(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            directory.path().to_path_buf(),
            cx,
        )
    });
    let (view, cx) = cx.add_window_view(|window, cx| {
        ChatView::new(
            session.clone(),
            store.clone(),
            project,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    view.read_with(cx, |view, cx| {
        assert!(view.render_changes_card_is_hidden(cx));
        assert!(!view.root_key_context(cx).contains("approval"));
    });
    session.update(cx, |session, cx| {
        session.send_message("scenario:askuser", cx)
    });
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| !session.approvals.is_empty())
    });
    let user_messages = |session: &AgentSession| {
        session
            .entries()
            .iter()
            .filter(|entry| matches!(entry, Entry::User { .. }))
            .count()
    };
    let sent_before = session.read_with(cx, |session, _| user_messages(session));
    view.update_in(cx, |view, window, cx| {
        let context = view.root_key_context(cx);
        assert!(context.contains("ToolRow") && context.contains("approval"));
        let approval = view.session.read(cx).approvals.first().expect("approval");
        let (_, verb, target) = approval::approval_title(&approval.pending.request.kind);
        assert_eq!((verb.as_ref(), target.as_str()), ("Run", "ls"));
        view.send_and_interrupt(&moon_actions::agent::SendAndInterrupt, window, cx);
    });
    session.read_with(cx, |session, _| {
        assert!(session.approvals.is_empty());
        assert_eq!(user_messages(session), sent_before);
    });
    view.read_with(cx, |view, cx| {
        assert!(!view.root_key_context(cx).contains("approval"));
    });
}

/// Runs whatever script the test has put in `script` by the time the session starts a turn, so
/// the script can name the session it runs in.
#[derive(Clone)]
struct LateScriptedHarness {
    script: std::sync::Arc<std::sync::Mutex<plugin_agent_fake::Script>>,
}

#[async_trait::async_trait]
impl agent_harness::Harness for LateScriptedHarness {
    fn id(&self) -> agent_spi::AgentProfileId {
        FLOW_PROFILE_ID
    }

    fn display_name(&self) -> &str {
        "Fake"
    }

    fn supports_steering(&self) -> bool {
        false
    }

    fn steering_mode(&self) -> agent_harness::SteeringMode {
        agent_harness::SteeringMode::TurnBoundary
    }

    fn reasoning_levels(&self) -> &[agent_harness::ReasoningLevel] {
        &[]
    }

    async fn models(&self) -> Result<Vec<agent_harness::Model>, agent_harness::HarnessError> {
        Ok(Vec::new())
    }

    async fn run(
        &self,
        request: agent_harness::RunRequest,
        controls: agent_harness::RunControls,
    ) -> Result<
        futures::stream::BoxStream<
            'static,
            Result<agent_harness::AgentEvent, agent_harness::HarnessError>,
        >,
        agent_harness::HarnessError,
    > {
        let script = self.script.lock().expect("lock flow script").clone();
        plugin_agent_fake::FakeHarness::from_script(script)
            .run(request, controls)
            .await
    }
}

const FLOW_PROFILE_ID: agent_spi::AgentProfileId = agent_spi::AgentProfileId::new_static("fake");

/// Roadmap 5i, first half: prompt → approval → Allow once → the agent's change reaches the
/// Changes card. `plugin_agent_review` picks the flow up from the same `agent_changes` hunk in
/// `fake_agent_changes_are_reviewed_accepted_and_the_review_closes`.
#[gpui::test]
async fn fake_agent_flow_from_prompt_through_allow_once_to_the_changes_card(
    cx: &mut TestAppContext,
) {
    use agent_changes::{
        AGENT_CHANGES_SERVICE, AgentChangeTracker, AgentHunk, BaselineSource, HunkId, HunkStatus,
        SessionKey, in_memory::InMemoryBackend,
    };
    use agent_harness::{AgentEvent, DoneStatus};
    use moon_kernel::{EffectScope, Plugin, PluginContext, PluginId, PluginManifest};
    use plugin_agent_fake::{Script, Step};
    use std::{cell::RefCell, rc::Rc};

    const PROMPT: &str = "Add retry with exponential backoff to client.rs";
    const BEFORE: &str = "self.inner.execute(req).await\n";
    const AFTER: &str = "policy.run(|| self.inner.execute(req.clone())).await\n";
    const TRACKER_PLUGIN: PluginId = PluginId::new_static("test.flow_changes");

    thread_local! {
        static BACKEND: RefCell<Option<Rc<InMemoryBackend>>> = const { RefCell::new(None) };
    }
    struct FlowChangesPlugin;
    impl Plugin for FlowChangesPlugin {
        fn manifest(&self) -> PluginManifest {
            PluginManifest::new(TRACKER_PLUGIN, SharedString::new_static("Flow Changes"))
                .provides_foreground(&AGENT_CHANGES_SERVICE)
        }

        fn activate(
            &self,
            plugin_context: &mut PluginContext<'_>,
            cx: &mut App,
        ) -> anyhow::Result<()> {
            let backend = Rc::new(InMemoryBackend::default());
            BACKEND.with(|slot| *slot.borrow_mut() = Some(backend.clone()));
            let tracker = cx.new(|_| AgentChangeTracker::new(backend));
            plugin_context.provide_foreground(&AGENT_CHANGES_SERVICE, tracker)?;
            Ok(())
        }
    }

    cx.update(|cx| {
        gpui_tokio::init(cx);
        workspace::AppState::test(cx);
        editor::init(cx);
        command_palette_hooks::init(cx);
        crate::init(None, cx);
    });
    let directory = tempfile::tempdir().expect("temporary directory");
    let root = directory
        .path()
        .canonicalize()
        .expect("canonical project directory");
    let edited_path = root.join("client.rs");
    std::fs::write(&edited_path, BEFORE).expect("write the file the agent will edit");
    let store = new_store(&root, cx);
    store.update(cx, |store, _| store.skip_plan_usage());
    cx.update(|cx| AgentStore::install_as_global_for_test(store.clone(), cx));
    cx.update(|cx| {
        let kernel = moon_kernel::init(cx);
        kernel
            .register(FlowChangesPlugin)
            .expect("register the change tracker");
        kernel
            .activate_plugin(&TRACKER_PLUGIN, cx)
            .expect("activate the change tracker");
    });
    let backend = BACKEND
        .with(|slot| slot.borrow().clone())
        .expect("in-memory change tracker");

    let script = std::sync::Arc::new(std::sync::Mutex::new(Script::default()));
    let mut scope = EffectScope::default();
    cx.update(|cx| {
        let registry = agent_spi::ensure_agent_registry(cx);
        let harness = LateScriptedHarness {
            script: script.clone(),
        };
        let descriptor =
            agent_harness::HarnessDescriptor::new(FLOW_PROFILE_ID, "Fake", move || {
                std::sync::Arc::new(harness.clone())
            })
            .with_priority(1);
        agent_spi::register_agent_profile_in(&registry, &mut scope, cx, descriptor);
    });
    let session = store.update(cx, |store, cx| {
        store.create_session(FLOW_PROFILE_ID, root.clone(), cx)
    });
    let session_id = session.read_with(cx, |session, _| session.metadata().id.clone());
    let session_key = SessionKey {
        session_id: session_id.clone().into(),
        provider: FLOW_PROFILE_ID,
        label: crate::session::title_from(PROMPT).into(),
    };
    let hunk = |id: u64, status: HunkStatus| AgentHunk {
        id: HunkId(id),
        session: session_key.clone(),
        path: project::ProjectPath {
            worktree_id: project::WorktreeId::from_usize(1),
            path: util::rel_path::rel_path("client.rs").into(),
        },
        status,
        baseline_range: language::Point::zero()..language::Point::zero(),
        current_range: language::Anchor::min_max_range_for_buffer(
            language::BufferId::new(id).expect("buffer id"),
        ),
        additions: 1,
        deletions: 1,
        baseline_source: BaselineSource::PreWrite,
        partial: false,
    };
    // The in-memory tracker captures a baseline only for a path it already knows, so a stale
    // placeholder stands in for the file before the agent asks to edit it.
    backend
        .insert_hunk(
            edited_path.clone(),
            hunk(1, HunkStatus::Stale),
            BEFORE.into(),
            BEFORE.into(),
            BEFORE.into(),
        )
        .expect("insert the baseline placeholder");
    *script.lock().expect("lock flow script") = Script {
        steps: vec![
            Step::Emit(AgentEvent::SessionStarted {
                harness: FLOW_PROFILE_ID,
                model: "fake-1".into(),
                tools: Vec::new(),
                cwd: String::new(),
                session_id: "flow".into(),
                assistant_message_id: String::new(),
            }),
            Step::Emit(AgentEvent::TextDelta {
                text: "I'll wrap send in a RetryPolicy.".into(),
            }),
            Step::Permission(
                agent_spi::PermissionRequest::new(
                    "edit-1",
                    session_id.clone(),
                    FLOW_PROFILE_ID,
                    agent_spi::PermissionKind::Edit {
                        paths: vec![std::path::PathBuf::from("client.rs")],
                    },
                    root.clone(),
                )
                .with_tool_use_id("tool-edit-1"),
            ),
            Step::Write {
                path: "client.rs".into(),
                contents: AFTER.into(),
            },
            Step::Emit(AgentEvent::TextDelta {
                text: " Retries are in.".into(),
            }),
            Step::Emit(AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: None,
            }),
        ],
    };

    let project = project::Project::test(FakeFs::new(cx.executor()), [], cx).await;
    let (view, cx) = cx.add_window_view(|window, cx| {
        ChatView::new(
            session.clone(),
            store.clone(),
            project,
            WeakEntity::new_invalid(),
            window,
            cx,
        )
    });
    view.read_with(cx, |view, cx| {
        assert!(view.render_changes_card_is_hidden(cx));
        assert_eq!(view.pending_change_count(cx), 0);
    });

    view.update_in(cx, |view, window, cx| {
        view.fill_composer(PROMPT, window, cx);
        view.send(&Send, window, cx);
    });
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| !session.approvals.is_empty())
    });
    session.read_with(cx, |session, _| {
        assert!(session.is_working());
        assert!(
            session
                .entries()
                .iter()
                .any(|entry| matches!(entry, Entry::User { text, .. } if text.as_ref() == PROMPT))
        );
    });
    assert_eq!(
        std::fs::read_to_string(&edited_path).expect("the file before the edit"),
        BEFORE,
        "the agent must not write before it is allowed"
    );
    view.update_in(cx, |view, window, cx| {
        let context = view.root_key_context(cx);
        assert!(context.contains("ToolRow") && context.contains("approval"));
        let approval = view.session.read(cx).approvals.first().expect("approval");
        let (_, verb, target) = approval::approval_title(&approval.pending.request.kind);
        assert_eq!((verb.as_ref(), target.as_str()), ("Edit", "client.rs"));
        view.allow_once(&moon_actions::agent::AllowOnce, window, cx);
    });
    run_until(cx, |cx| {
        session.read_with(cx, |session, _| !session.is_working())
    });
    session.read_with(cx, |session, _| {
        assert!(session.approvals.is_empty());
        assert!(!session.run_failed());
        assert!(
            !session
                .entries()
                .iter()
                .any(|entry| matches!(entry, Entry::Notice { is_error: true, .. })),
            "the allowed turn ends without an error"
        );
    });
    assert_eq!(
        std::fs::read_to_string(&edited_path).expect("the agent's file"),
        AFTER
    );
    assert!(
        crate::session::tests::last_reply(&session, cx).contains("Retries are in."),
        "the agent finishes its reply after the allowed write"
    );

    // The in-memory tracker does not read the disk, so the hunk the disk tracker would derive
    // from the write above is handed to it here.
    let tracker = cx.update(|_, cx| agent_changes::agent_changes(cx).expect("change tracker"));
    backend
        .insert_hunk(
            edited_path.clone(),
            hunk(2, HunkStatus::Pending),
            BEFORE.into(),
            AFTER.into(),
            AFTER.into(),
        )
        .expect("insert the agent's hunk");
    tracker.update(cx, |_, cx| cx.notify());
    cx.run_until_parked();

    let opened_reviews = Rc::new(RefCell::new(Vec::new()));
    cx.update(|_, cx| {
        let opened_reviews = opened_reviews.clone();
        cx.on_action(move |action: &moon_actions::agent_review::OpenReview, _| {
            opened_reviews.borrow_mut().push(action.session_id.clone());
        });
    });
    view.update_in(cx, |view, _, cx| {
        assert!(!view.render_changes_card_is_hidden(cx));
        assert_eq!(view.pending_change_count(cx), 1);
        let summary = view.changes_summary(cx);
        assert_eq!(
            summary.files,
            [scene::ChangedFile {
                path: "client.rs".into(),
                additions: 1,
                deletions: 1,
            }]
        );
        assert_eq!(summary.files_label().as_ref(), "1 file");
        assert!(view.render_changes_card(cx).is_some());
    });
    cx.dispatch_action(moon_actions::agent_review::OpenReview {
        session_id: Some(session_id.clone()),
    });
    cx.run_until_parked();
    assert_eq!(*opened_reviews.borrow(), [Some(session_id)]);
    cx.update(|_, cx| scope.dispose(cx));
}
