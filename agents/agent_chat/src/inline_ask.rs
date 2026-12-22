use std::sync::Arc;

use crate::{
    AgentChatSettings,
    agent_chat_settings::AgentChatAgentKey,
    agent_panel::{agent_chat_enabled, ensure_agent_trusted},
    chat_view::{ChatView, EditorContextSnippet, extract_editor_context},
};
use agent_changes::{HunkFilter, HunkStatus, agent_changes};
use editor::{
    Editor,
    display_map::{BlockPlacement, BlockProperties, BlockStyle, CustomBlockId},
};
use gpui::{
    Action as _, App, Context, Entity, Focusable, IntoElement, Render, SharedString, Task,
    WeakEntity, Window,
};
use moon_actions::{
    OpenSettingsPage,
    agent::{AskFromMenu, InlineAsk, SendToOrbit, set_menu_availability},
};
use settings::Settings;
use ui::prelude::*;
use workspace::{Toast, Workspace, notifications::NotificationId};
use workspace_spi::{ConfirmKind, MoonBarItem, MoonBarMode, MoonBarProvider, MoonBarQuery};

const ASK_SETUP_ID: &str = "inline-ask.setup";

pub(crate) fn init(cx: &mut App) {
    set_menu_availability(|cx| agent_chat_enabled(cx) && provider(cx).is_some(), cx);
    cx.bind_keys([
        gpui::KeyBinding::new("enter", menu::Confirm, Some("InlineAsk > Editor")),
        gpui::KeyBinding::new("escape", menu::Cancel, Some("InlineAsk > Editor")),
        gpui::KeyBinding::new("tab", menu::SelectNext, Some("InlineAsk > Editor")),
    ]);
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.register_action(|workspace, action: &AskFromMenu, window, cx| match action {
            AskFromMenu::Explain => open(
                workspace,
                ui_text::text!("Explain this code").to_string(),
                window,
                cx,
            ),
            AskFromMenu::Fix => open(
                workspace,
                ui_text::text!("Fix problems in selection").to_string(),
                window,
                cx,
            ),
            AskFromMenu::File { display_path, path } => {
                if agent_chat_enabled(cx) && ensure_agent_trusted(workspace, window, cx) {
                    let snippet = EditorContextSnippet {
                        display_path: display_path.clone().into(),
                        full_path: Some(path.clone()),
                        start_line: 0,
                        end_line: 0,
                        selected_text: None,
                    };
                    stage(workspace, String::new(), Some(snippet), window, cx);
                }
            }
            AskFromMenu::Symbol {
                display_path,
                path,
                start_line,
                end_line,
                source,
            } => {
                if agent_chat_enabled(cx) && ensure_agent_trusted(workspace, window, cx) {
                    let snippet = EditorContextSnippet {
                        display_path: display_path.clone().into(),
                        full_path: Some(path.clone()),
                        start_line: *start_line,
                        end_line: *end_line,
                        selected_text: Some(source.clone()),
                    };
                    stage(workspace, String::new(), Some(snippet), window, cx);
                }
            }
        });
        workspace.register_action(|workspace, _: &InlineAsk, window, cx| {
            open(workspace, String::new(), window, cx);
        });
    })
    .detach();
}

fn ask_action(kind: ConfirmKind, enabled: bool) -> Option<ConfirmKind> {
    enabled.then_some(kind)
}

pub(crate) struct AskProvider;
impl MoonBarProvider for AskProvider {
    fn mode(&self) -> MoonBarMode {
        MoonBarMode::Ask
    }
    fn placeholder(&self) -> SharedString {
        "Ask an agent".into()
    }
    fn query(&self, query: MoonBarQuery, _: &mut Window, cx: &mut App) -> Task<Vec<MoonBarItem>> {
        let Some(provider) = provider(cx).filter(|_| agent_chat_enabled(cx)) else {
            return Task::ready(vec![
                MoonBarItem::new(ASK_SETUP_ID, "No agent ready. Set up agents…")
                    .with_icon(IconName::Settings),
            ]);
        };
        if query.text.trim().is_empty() {
            return Task::ready(Vec::new());
        }
        let registry = agent_spi::agent_registry(cx);
        let agent_name = registry.display_name(&provider);
        Task::ready(vec![
            MoonBarItem::new("inline-ask", query.text)
                .with_icon(registry.icon(&provider))
                .with_detail(format!("↵ Edit here · ⌘↵ Send to {agent_name}")),
        ])
    }
    fn confirm(&self, item: &MoonBarItem, kind: ConfirmKind, window: &mut Window, cx: &mut App) {
        let prompt = item.label.to_string();
        let item_id = item.id.to_string();
        window.defer(cx, move |window, cx| {
            if let Some(workspace) = Workspace::for_window(window, cx) {
                workspace.update(cx, |workspace, cx| {
                    if item_id == ASK_SETUP_ID {
                        window.dispatch_action(
                            OpenSettingsPage {
                                page: "Agents".into(),
                                target: None,
                            }
                            .boxed_clone(),
                            cx,
                        );
                    } else {
                        match ask_action(kind, agent_chat_enabled(cx)) {
                            Some(ConfirmKind::Secondary) => {
                                start_moon_bar_turn(workspace, prompt, window, cx)
                            }
                            Some(_) => open(workspace, prompt, window, cx),
                            None => {}
                        }
                    }
                });
            }
        });
    }
}

fn open(
    workspace: &mut Workspace,
    prompt: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !agent_chat_enabled(cx) || !ensure_agent_trusted(workspace, window, cx) {
        return;
    }
    let editor = workspace.active_item_as::<Editor>(cx);
    let snippet = editor
        .as_ref()
        .and_then(|editor| extract_editor_context(editor, cx));
    if editor.is_none() {
        stage(workspace, prompt, snippet, window, cx);
        return;
    }
    let Some(editor) = editor else { return };
    let input = cx.new(|cx| {
        let mut input = Editor::single_line(window, cx);
        input.set_placeholder_text("Ask an agent · ↵ Edit here · ⌘↵ Send to Orbit", window, cx);
        input.set_text(prompt, window, cx);
        input
    });
    let owner = workspace.weak_handle();
    let ask = cx.new(|_| Ask {
        owner,
        editor: editor.downgrade(),
        input: input.clone(),
        block: None,
        snippet,
        session: None,
        error: None,
        busy: false,
    });
    let ids = editor.update(cx, |editor, cx| {
        let anchor = editor.selections.newest_anchor().end;
        editor.insert_blocks(
            [BlockProperties {
                placement: BlockPlacement::Below(anchor),
                height: Some(2),
                style: BlockStyle::Sticky,
                render: Arc::new({
                    let ask = ask.clone();
                    move |_| ask.clone().into_any_element()
                }),
                priority: 0,
            }],
            None,
            cx,
        )
    });
    ask.update(cx, |ask, _| ask.block = ids.first().copied());
    window.focus(&input.focus_handle(cx), cx);
}

fn provider_ready(id: &agent_spi::AgentProfileId, cx: &App) -> bool {
    agent_spi::agent_registry(cx).contains(id)
        && agent_spi::provider_status(cx).is_none_or(|status| status.status(id).is_ready())
}

fn provider(cx: &App) -> Option<agent_spi::AgentProfileId> {
    let settings = AgentChatSettings::get_global(cx);
    if let Some(default_name) = settings.default_agent.as_deref() {
        let default_provider =
            AgentChatSettings::from_setting_agent(&AgentChatAgentKey(default_name.into()))
                .unwrap_or_else(|| agent_spi::AgentProfileId::from(default_name.to_owned()));
        if provider_ready(&default_provider, cx) {
            return Some(default_provider);
        }
    }
    agent_spi::agent_registry(cx)
        .profile_ids()
        .into_iter()
        .find(|id| provider_ready(id, cx))
}

fn snippet_context(snippet: Option<&EditorContextSnippet>) -> Vec<agent_spi::ContextChip> {
    let Some(snippet) = snippet else {
        return Vec::new();
    };
    let Some(path) = snippet.full_path.clone() else {
        return Vec::new();
    };
    vec![agent_spi::ContextChip::Selection {
        path,
        rows: snippet.start_line.saturating_sub(1)..snippet.end_line,
    }]
}

fn start_turn(
    prompt: String,
    origin: agent_spi::TurnOrigin,
    snippet: Option<&EditorContextSnippet>,
    window: &mut Window,
    cx: &mut App,
) -> Result<
    (
        Entity<agent_spi::SessionDirectory>,
        agent_spi::SessionHandle,
    ),
    agent_spi::StartRefused,
> {
    let Some(directory) = agent_spi::session_directory(cx) else {
        return Err(agent_spi::StartRefused::NoProviderReady);
    };
    let request = agent_spi::TurnRequest::new(prompt, origin).context(snippet_context(snippet));
    let implementation = directory.read(cx).0.clone();
    let handle = implementation.start_turn(request, window, cx)?;
    Ok((directory, handle))
}

fn report_start_refused(
    workspace: &mut Workspace,
    refused: agent_spi::StartRefused,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let message = match refused {
        agent_spi::StartRefused::Restricted => {
            if !ensure_agent_trusted(workspace, window, cx) {
                return;
            }
            "The agent request is restricted."
        }
        agent_spi::StartRefused::NoProviderReady => "No agent ready. Set up agents…",
        agent_spi::StartRefused::ConcurrencyLimit { queued: true } => {
            "Agent session queued until a slot is available."
        }
        agent_spi::StartRefused::ConcurrencyLimit { queued: false } => {
            "The agent session limit has been reached."
        }
        _ => "Could not start the agent request.",
    };
    workspace.show_toast(
        Toast::new(NotificationId::unique::<Ask>(), message.to_string()).autohide(),
        cx,
    );
}

fn session_can_still_write(session: &agent_spi::SessionHandle, cx: &App) -> bool {
    let phase = agent_spi::session_directory(cx)
        .and_then(|directory| directory.read(cx).0.phase(session, cx));
    turn_can_still_write(phase)
}

fn turn_can_still_write(phase: Option<agent_spi::SessionPhase>) -> bool {
    use agent_spi::SessionPhase::*;
    match phase {
        Some(Working | WarmingUp | WaitingInput | RateLimited { .. }) => true,
        Some(Offline { previous }) => turn_can_still_write(Some(*previous)),
        _ => false,
    }
}

fn start_moon_bar_turn(
    workspace: &mut Workspace,
    prompt: String,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    match start_turn(prompt, agent_spi::TurnOrigin::MoonBar, None, window, cx) {
        Ok((directory, handle)) => {
            let implementation = directory.read(cx).0.clone();
            implementation.focus(agent_spi::SessionTarget::Session(handle), window, cx);
        }
        Err(refused) => report_start_refused(workspace, refused, window, cx),
    }
}

fn stage(
    workspace: &mut Workspace,
    prompt: String,
    snippet: Option<EditorContextSnippet>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    let Some(kind) = provider(cx) else {
        workspace.show_toast(
            Toast::new(
                NotificationId::unique::<Ask>(),
                "No agent providers are enabled.".to_string(),
            )
            .autohide(),
            cx,
        );
        return false;
    };
    let Some(chat) = crate::chat_panel::open_new_chat_in_panel(workspace, kind, window, cx) else {
        return false;
    };
    chat.update(cx, |chat, cx| {
        chat.set_inline_prompt(prompt, window, cx);
        if let Some(snippet) = snippet {
            chat.attach_context(snippet, window, cx)
        }
    });
    let focus = chat.read(cx).composer_focus_handle(cx);
    cx.defer_in(window, move |_, window, cx| window.focus(&focus, cx));
    true
}

struct Ask {
    owner: WeakEntity<Workspace>,
    editor: WeakEntity<Editor>,
    input: Entity<Editor>,
    block: Option<CustomBlockId>,
    snippet: Option<EditorContextSnippet>,
    session: Option<agent_spi::SessionHandle>,
    error: Option<String>,
    busy: bool,
}

impl Ask {
    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let (Some(editor), Some(id)) = (self.editor.upgrade(), self.block.take()) {
            editor.update(cx, |editor, cx| {
                editor.remove_blocks([id].into_iter().collect(), None, cx)
            });
            window.focus(&editor.focus_handle(cx), cx);
        }
    }
    fn submit(&mut self, orbit: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.session.is_some() || ChatView::editor_is_composing(self.input.read(cx), cx) {
            return;
        }
        let prompt = self.input.read(cx).text(cx);
        let Some(owner) = self.owner.upgrade() else {
            return;
        };
        if !agent_chat_enabled(cx) {
            return;
        }
        if orbit {
            if owner.update(cx, |workspace, cx| {
                stage(workspace, prompt, self.snippet.clone(), window, cx)
            }) {
                self.close(window, cx)
            }
            return;
        }
        if prompt.trim().is_empty() {
            return;
        }
        let result = start_turn(
            prompt,
            agent_spi::TurnOrigin::InlineAsk,
            self.snippet.as_ref(),
            window,
            cx,
        );
        match result {
            Ok((_, session)) => {
                self.session = Some(session);
                cx.notify();
            }
            Err(refused @ agent_spi::StartRefused::Restricted) => {
                owner.update(cx, |workspace, cx| {
                    report_start_refused(workspace, refused, window, cx);
                });
            }
            Err(refused) => {
                self.error = Some(
                    match refused {
                        agent_spi::StartRefused::NoProviderReady => {
                            "No agent ready. Set up agents…"
                        }
                        agent_spi::StartRefused::ConcurrencyLimit { queued: true } => {
                            "Agent session queued until a slot is available."
                        }
                        agent_spi::StartRefused::ConcurrencyLimit { queued: false } => {
                            "The agent session limit has been reached."
                        }
                        _ => "Could not start the agent request.",
                    }
                    .into(),
                );
                cx.notify();
            }
        }
    }

    fn pending_hunks(
        &self,
        tracker: &agent_changes::AgentChangeTracker,
        session: &agent_spi::SessionHandle,
        cx: &App,
    ) -> Vec<agent_changes::AgentHunk> {
        let buffer = self
            .editor
            .upgrade()
            .and_then(|editor| editor.read(cx).anchor_at_cursor(cx))
            .map(|anchor| anchor.buffer_id);
        tracker
            .hunks(HunkFilter::PendingOnly, cx)
            .into_iter()
            .filter(|hunk| {
                hunk.session.session_id.as_ref() == session.0.as_ref()
                    && Some(hunk.current_range.start.buffer_id) == buffer
                    && matches!(hunk.status, HunkStatus::Pending)
            })
            .collect()
    }

    fn decide(&mut self, accept: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(session) = self.session.as_ref() else {
            if !accept {
                self.close(window, cx)
            } else {
                cx.propagate()
            }
            return;
        };
        let Some(tracker) = agent_changes(cx) else {
            self.error = Some("Agent changes are unavailable; review cannot continue.".into());
            cx.notify();
            return;
        };
        let hunks = self.pending_hunks(tracker.read(cx), session, cx);
        let Some(first) = hunks.first() else {
            if !accept && !session_can_still_write(session, cx) {
                self.close(window, cx)
            } else {
                self.error = Some("No pending edits here yet.".into());
                cx.notify()
            }
            return;
        };
        let ids: Vec<_> = hunks.iter().map(|hunk| hunk.id).collect();
        let task = tracker.update(cx, |tracker, cx| {
            let epoch = tracker.inline_epoch(&first.session, cx);
            if accept {
                Task::ready(tracker.accept(epoch, &ids, cx))
            } else {
                tracker.reject(epoch, &ids, cx)
            }
        });
        self.busy = true;
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            if let Err(error) = this.update_in(cx, |this, window, cx| {
                this.busy = false;
                match result {
                    Ok(_)
                        if this.session.as_ref().is_some_and(|session| {
                            session_can_still_write(session, cx)
                                || !this.pending_hunks(tracker.read(cx), session, cx).is_empty()
                        }) =>
                    {
                        this.error = None;
                        cx.notify();
                    }
                    Ok(_) => this.close(window, cx),
                    Err(error) => {
                        this.error = Some(error.to_string());
                        cx.notify()
                    }
                }
            }) {
                log::error!("Inline review closed: {error}")
            }
        })
        .detach();
    }
}
impl Render for Ask {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .key_context("InlineAsk")
            .on_action(
                cx.listener(|this, _: &SendToOrbit, window, cx| this.submit(true, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::Confirm, window, cx| this.submit(false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::Cancel, window, cx| this.decide(false, window, cx)),
            )
            .on_action(
                cx.listener(|this, _: &menu::SelectNext, window, cx| this.decide(true, window, cx)),
            )
            .child(self.input.clone())
            .when_some(
                self.error.clone().or_else(|| {
                    self.session
                        .is_some()
                        .then(|| "Tab accept edits in this file · Esc reject".into())
                }),
                |this, label| this.child(Label::new(label)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moon_bar_respects_disabled_chat_for_both_actions() {
        for kind in [ConfirmKind::Primary, ConfirmKind::Secondary] {
            assert_eq!(ask_action(kind, false), None);
            assert_eq!(ask_action(kind, true), Some(kind));
        }
    }

    #[test]
    fn escape_keeps_inline_review_open_while_edits_can_arrive() {
        use agent_spi::SessionPhase::*;
        for phase in [
            Working,
            WarmingUp,
            WaitingInput,
            RateLimited { until: None },
            Offline {
                previous: Box::new(Working),
            },
        ] {
            assert!(turn_can_still_write(Some(phase)));
        }
        assert!(!turn_can_still_write(Some(Ready)));
        assert!(!turn_can_still_write(None));
    }

    #[test]
    fn snippet_context_uses_zero_based_exclusive_rows() {
        let snippet = EditorContextSnippet {
            display_path: "src/client.rs".into(),
            full_path: Some("src/client.rs".into()),
            start_line: 14,
            end_line: 24,
            selected_text: Some("selected".into()),
        };

        assert_eq!(
            snippet_context(Some(&snippet)),
            vec![agent_spi::ContextChip::Selection {
                path: "src/client.rs".into(),
                rows: 13..24,
            }]
        );
    }

    #[test]
    fn snippet_without_file_path_does_not_create_selection_context() {
        let snippet = EditorContextSnippet {
            display_path: "untitled".into(),
            full_path: None,
            start_line: 1,
            end_line: 1,
            selected_text: Some("selected".into()),
        };

        assert!(snippet_context(Some(&snippet)).is_empty());
        assert!(snippet_context(None).is_empty());
    }
}
