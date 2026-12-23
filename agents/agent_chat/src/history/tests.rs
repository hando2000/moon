use agent_harness::{AgentEvent, DoneStatus};
use gpui::{Modifiers, TestAppContext, VisualTestContext};

use super::*;
use crate::{
    chat_panel::tests::{Setup, docked, new_session, panel_open, setup},
    session::tests::feed_events,
};

fn chat_with(
    setup: &Setup,
    title: &str,
    reply: &str,
    cx: &mut VisualTestContext,
) -> Entity<AgentSession> {
    let session = new_session(setup, cx);
    feed_events(
        &session,
        vec![
            AgentEvent::TextDelta { text: reply.into() },
            AgentEvent::Done {
                status: DoneStatus::Completed,
                result: None,
                error: None,
                session_id: None,
            },
        ],
        cx,
    );
    let id = id(&session, cx);
    setup.store.update(cx, |store, cx| {
        store.rename_session(&id, title.to_string(), cx)
    });
    session
}

fn id(session: &Entity<AgentSession>, cx: &mut VisualTestContext) -> String {
    session.read_with(cx, |session, _| session.metadata().id.clone())
}

fn show(setup: &Setup, width: f32, cx: &mut VisualTestContext) -> Entity<ChatHistory> {
    cx.update(|_, cx| {
        cx.set_reduce_motion(true);
        AgentStore::install_as_global_for_test(setup.store.clone(), cx);
    });
    cx.simulate_resize(gpui::size(px(1600.), px(900.)));
    setup
        .workspace
        .update_in(cx, |workspace, window, cx| open(workspace, window, cx));
    cx.run_until_parked();
    let history = setup
        .panel
        .read_with(cx, |panel, _| panel.history().cloned())
        .expect("the history is shown");
    history.update(cx, |history, cx| {
        history.panel_width = Rc::new(Cell::new(Some(px(width))));
        history.set_all_projects(true, cx);
    });
    draw(cx);
    history
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
}

fn search(history: &Entity<ChatHistory>, query: &str, cx: &mut VisualTestContext) {
    history.update_in(cx, |history, window, cx| {
        history
            .search
            .update(cx, |search, cx| search.set_text(query, window, cx))
    });
    cx.executor().advance_clock(SEARCH_DELAY * 2);
    draw(cx);
}

fn titles(history: &Entity<ChatHistory>, cx: &mut VisualTestContext) -> Vec<String> {
    history.read_with(cx, |history, _| {
        history
            .rows
            .iter()
            .filter_map(|row| match row {
                Row::Chat { index, .. } => Some(history.chats[*index].title.to_string()),
                _ => None,
            })
            .collect()
    })
}

fn reading_id(history: &Entity<ChatHistory>, cx: &mut VisualTestContext) -> Option<String> {
    history.read_with(cx, |history, _| {
        history
            .reading
            .as_ref()
            .map(|reading| reading.id.to_string())
    })
}

#[gpui::test]
async fn the_history_opens_without_any_chat_and_closes_again(cx: &mut TestAppContext) {
    let (setup, cx) = setup(cx).await;
    new_session(&setup, cx);
    let history = show(&setup, 400., cx);
    assert!(panel_open(&setup, cx));
    assert!(
        titles(&history, cx).is_empty(),
        "a chat nothing was said in is not history"
    );
    assert!(cx.debug_bounds("chat-history-back").is_some());

    cx.dispatch_action(menu::Cancel);
    draw(cx);
    assert!(
        setup
            .panel
            .read_with(cx, |panel, _| panel.history().is_none())
    );
    assert!(!panel_open(&setup, cx), "nothing is left to show");
}

#[gpui::test]
async fn typing_finds_what_was_said_and_enter_opens_it_at_the_match(cx: &mut TestAppContext) {
    let (setup, cx) = setup(cx).await;
    chat_with(&setup, "Colors", "The palette is warm.", cx);
    let retry = chat_with(&setup, "Network", "Added a backoff to the client.", cx);
    let history = show(&setup, 400., cx);
    assert_eq!(titles(&history, cx).len(), 2);

    search(&history, "BACKOFF", cx);
    assert_eq!(titles(&history, cx), ["Network"]);
    let retry_id = id(&retry, cx);
    history.read_with(cx, |history, _| {
        assert_eq!(history.rows.len(), 2, "the chat and its one match");
    });

    cx.dispatch_action(menu::Confirm);
    draw(cx);
    assert_eq!(reading_id(&history, cx), Some(retry_id));
    history.read_with(cx, |history, _| {
        assert!(
            history
                .reading
                .as_ref()
                .is_some_and(|reading| reading.find.is_some()),
            "the search carries over into the chat"
        );
    });
    assert!(
        docked(&setup, cx).is_empty(),
        "reading does not open a panel tab"
    );
    retry.read_with(cx, |session, _| {
        assert!(!session.is_working(), "reading starts no agent");
    });

    cx.dispatch_action(menu::Cancel);
    draw(cx);
    assert_eq!(reading_id(&history, cx), None);
    assert_eq!(titles(&history, cx), ["Network"], "the search is kept");
    cx.dispatch_action(menu::Cancel);
    cx.executor().advance_clock(SEARCH_DELAY * 2);
    draw(cx);
    assert_eq!(titles(&history, cx).len(), 2, "escape clears the search");
}

#[gpui::test]
async fn sending_from_the_history_makes_the_chat_a_panel_tab(cx: &mut TestAppContext) {
    let (setup, cx) = setup(cx).await;
    let session = chat_with(&setup, "Network", "Added a backoff.", cx);
    let history = show(&setup, 400., cx);
    cx.dispatch_action(menu::Confirm);
    draw(cx);
    let chat = history
        .read_with(cx, |history, _| {
            history.reading.as_ref().map(|reading| reading.chat.clone())
        })
        .expect("a chat is being read");
    chat.update_in(cx, |chat, window, cx| {
        chat.send_prompt("And the tests?".into(), window, cx)
    });
    draw(cx);
    assert_eq!(docked(&setup, cx), vec![chat]);
    assert!(
        setup
            .panel
            .read_with(cx, |panel, _| panel.history().is_none())
    );
    session.update(cx, |session, cx| session.stop(cx));
}

#[gpui::test]
async fn a_wide_panel_shows_the_chat_beside_the_list(cx: &mut TestAppContext) {
    let (setup, cx) = setup(cx).await;
    let chats = [
        chat_with(&setup, "One", "First.", cx),
        chat_with(&setup, "Two", "Second.", cx),
    ];
    let history = show(&setup, 900., cx);
    let listed = titles(&history, cx);
    assert_eq!(listed.len(), 2);

    cx.dispatch_action(menu::SelectNext);
    cx.executor().advance_clock(PREVIEW_DELAY * 2);
    draw(cx);
    let second = chats
        .iter()
        .map(|chat| id(chat, cx))
        .nth(usize::from(listed[1] == "Two"))
        .expect("the second row");
    assert_eq!(reading_id(&history, cx), Some(second.clone()));
    assert!(
        cx.update(|window, cx| { history.read(cx).search.focus_handle(cx).is_focused(window) }),
        "a preview leaves the keyboard on the list"
    );

    setup
        .store
        .update(cx, |store, cx| store.delete_session(&second, cx));
    draw(cx);
    assert_eq!(titles(&history, cx), listed[..1]);
    assert_ne!(reading_id(&history, cx), Some(second));
}

#[gpui::test]
async fn clicking_a_row_opens_that_chat(cx: &mut TestAppContext) {
    let (setup, cx) = setup(cx).await;
    let session = chat_with(&setup, "Network", "Added a backoff.", cx);
    let history = show(&setup, 400., cx);
    let row = cx
        .debug_bounds("chat-history-row-1")
        .expect("the chat under its day");
    cx.simulate_click(row.center(), Modifiers::none());
    draw(cx);
    let session_id = id(&session, cx);
    assert_eq!(reading_id(&history, cx), Some(session_id));
}
