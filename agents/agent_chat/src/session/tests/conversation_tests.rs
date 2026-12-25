use std::{path::PathBuf, rc::Rc, sync::Mutex};

use agent_changes::{
    AgentChangeTracker, CheckRun, NewNote, NoteKind, RejectReason, SessionConversationsBackend,
    TurnSummary, in_memory::InMemoryBackend,
};
use agent_spi::{
    ModelCompletionRequest, ModelFinishReason, ModelMessage, ModelProvider, ModelStreamChunk,
};
use futures::StreamExt as _;
use moon_kernel::{Plugin, PluginContext, PluginId, PluginManifest};

use super::*;
use crate::session::conversation::conversations_for_store;

const NATIVE_PROFILE: AgentProfileId = AgentProfileId::new_static("test.native-review");

/// Answers every request with "answer N" and keeps what it was asked.
#[derive(Default)]
struct RecordingModel {
    requests: Mutex<Vec<ModelCompletionRequest>>,
}

impl RecordingModel {
    fn last_user_text(&self) -> String {
        let requests = self.requests.lock().expect("requests");
        requests
            .last()
            .expect("a request")
            .messages
            .iter()
            .rev()
            .find_map(|message| match message {
                ModelMessage::User { .. } => Some(format!("{message:?}")),
                _ => None,
            })
            .expect("a user message")
    }

    fn last_request(&self) -> String {
        let requests = self.requests.lock().expect("requests");
        format!("{:?}", requests.last().expect("a request").messages)
    }
}

#[async_trait::async_trait]
impl ModelProvider for RecordingModel {
    fn provider_id(&self) -> &str {
        "test-review"
    }

    async fn list_models(&self, _: bool) -> anyhow::Result<Vec<Model>> {
        Ok(Vec::new())
    }

    async fn stream_completion(
        &self,
        request: ModelCompletionRequest,
        _: CancellationToken,
    ) -> anyhow::Result<futures::stream::BoxStream<'static, anyhow::Result<ModelStreamChunk>>> {
        let mut requests = self.requests.lock().expect("requests");
        requests.push(request);
        let answer = format!("answer {}", requests.len());
        Ok(futures::stream::iter([
            Ok(ModelStreamChunk::TextDelta(answer)),
            Ok(ModelStreamChunk::Finished(ModelFinishReason::Stop)),
        ])
        .boxed())
    }
}

struct MemoryChanges;

struct ActiveMemoryChanges(Rc<InMemoryBackend>);

impl gpui::Global for ActiveMemoryChanges {}

impl Plugin for MemoryChanges {
    fn manifest(&self) -> PluginManifest {
        PluginManifest::new(
            PluginId::new_static("test.review-changes"),
            gpui::SharedString::new_static("Test Changes"),
        )
        .provides_foreground(&agent_changes::AGENT_CHANGES_SERVICE)
    }

    fn activate(&self, plugin_context: &mut PluginContext<'_>, cx: &mut App) -> anyhow::Result<()> {
        let backend = Rc::new(InMemoryBackend::default());
        cx.set_global(ActiveMemoryChanges(backend.clone()));
        let tracker = cx.new(|_| AgentChangeTracker::new(backend));
        plugin_context.provide_foreground(&agent_changes::AGENT_CHANGES_SERVICE, tracker)?;
        Ok(())
    }
}

struct Chats {
    store: Entity<AgentStore>,
    model: Arc<RecordingModel>,
    changes: Rc<InMemoryBackend>,
    conversations: Rc<dyn SessionConversationsBackend>,
    directory: tempfile::TempDir,
}

impl Chats {
    fn new(cx: &mut TestAppContext) -> Self {
        let directory = tempfile::tempdir().expect("temporary directory");
        let store = new_store(directory.path(), cx);
        let model = Arc::new(RecordingModel::default());
        let native_loop = Arc::new(
            plugin_agent_native_dsh::NativeReactLoop::new(model.clone(), []).expect("native loop"),
        );
        let changes = cx.update(|cx| {
            let kernel = moon_kernel::init(cx);
            agent_spi::ensure_agent_registry(cx);
            kernel
                .register(plugin_agent_native_dsh::NativeAgentPlugin::new(
                    NATIVE_PROFILE,
                    gpui::SharedString::new_static("Native test chat"),
                    model.clone(),
                    native_loop,
                ))
                .expect("register native agent");
            kernel
                .activate_plugin(&PluginId::new_static("moon.agent.native"), cx)
                .expect("activate native agent");
            kernel.register(MemoryChanges).expect("register tracker");
            kernel
                .activate_plugin(&PluginId::new_static("test.review-changes"), cx)
                .expect("activate tracker");
            cx.global::<ActiveMemoryChanges>().0.clone()
        });
        Self {
            conversations: conversations_for_store(store.clone()),
            store,
            model,
            changes,
            directory,
        }
    }

    fn chat(&self, cx: &mut TestAppContext) -> Entity<AgentSession> {
        self.store.update(cx, |store, cx| {
            store.create_session(NATIVE_PROFILE, self.directory.path().to_path_buf(), cx)
        })
    }

    fn say(&self, session: &Entity<AgentSession>, text: &str, cx: &mut TestAppContext) {
        session.update(cx, |session, cx| session.send_message(text, cx));
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| {
                !session.is_working() && session.run.is_none()
            })
        });
    }

    async fn turns(
        &self,
        session: &Entity<AgentSession>,
        cx: &mut TestAppContext,
    ) -> Vec<TurnSummary> {
        let key = session.read_with(cx, |session, _| session.change_session_key());
        cx.read(|cx| {
            agent_changes::agent_changes(cx)
                .expect("tracker")
                .read(cx)
                .turns(&key, cx)
        })
        .await
        .expect("turns")
    }

    async fn save_reason(&self, session: &Entity<AgentSession>, cx: &mut TestAppContext) -> i64 {
        let path = self.file();
        self.changes.set_file(&path, Some("fn retry() {}"));
        let key = session.read_with(cx, |session, _| session.change_session_key());
        let note = NewNote {
            project_root: self.directory.path().to_path_buf(),
            symbol_path: "retry".into(),
            abs_path: path,
            kind: NoteKind::RejectReason,
            body: "Never retry\nwithout a limit".into(),
            session: Some(key),
            turn: None,
        };
        cx.read(|cx| {
            agent_changes::agent_changes(cx)
                .expect("tracker")
                .read(cx)
                .add_note(note, cx)
        })
        .await
        .expect("save the reason")
        .0
    }

    fn file(&self) -> PathBuf {
        self.directory.path().join("retry.rs")
    }
}

fn user_texts(session: &Entity<AgentSession>, cx: &mut TestAppContext) -> Vec<String> {
    session.read_with(cx, |session, _| {
        session
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                Entry::User { text, .. } => Some(text.to_string()),
                _ => None,
            })
            .collect()
    })
}

#[gpui::test]
async fn a_native_agent_forgets_rewound_turns_and_can_get_them_back(cx: &mut TestAppContext) {
    let chats = Chats::new(cx);
    let session = chats.chat(cx);
    let key = session.read_with(cx, |session, _| session.change_session_key());
    for text in ["plant the oak", "paint the bridge", "sink the ferry"] {
        chats.say(&session, text, cx);
    }
    cx.read(|cx| {
        let id = Some(key.session_id.as_ref());
        assert_eq!(
            chats.conversations.find_session(id, &[], cx).as_ref(),
            Some(&key)
        );
        let root = chats.directory.path().to_path_buf();
        assert_eq!(
            chats.conversations.find_session(None, &[root], cx).as_ref(),
            Some(&key)
        );
        let elsewhere = PathBuf::from("/elsewhere");
        assert_eq!(
            chats.conversations.find_session(None, &[elsewhere], cx),
            None
        );
    });
    let turns = chats.turns(&session, cx).await;
    let titles: Vec<_> = turns
        .iter()
        .map(|turn| turn.prompt.as_ref().expect("prompt").title.as_str())
        .collect();
    assert_eq!(
        titles,
        ["plant the oak", "paint the bridge", "sink the ferry"]
    );
    assert!(chats.model.last_request().contains("paint the bridge"));

    let unavailable = cx.update(|cx| chats.conversations.rewind_unavailable(&key, &turns[1], cx));
    assert_eq!(unavailable.await, None);
    let rewind = cx.update(|cx| chats.conversations.rewind(&key, &turns[1], cx));
    rewind.await.expect("rewind");
    assert_eq!(user_texts(&session, cx), ["plant the oak"]);
    let forgotten = cx.update(|cx| chats.conversations.rewind_unavailable(&key, &turns[2], cx));
    assert_eq!(
        forgotten.await.as_deref(),
        Some("The agent already forgot this turn.")
    );

    let undo = cx.update(|cx| chats.conversations.undo_rewind(&key, cx));
    undo.await.expect("undo");
    assert_eq!(
        user_texts(&session, cx),
        ["plant the oak", "paint the bridge", "sink the ferry"]
    );
    chats.say(&session, "what now", cx);
    let request = chats.model.last_request();
    assert!(request.contains("sink the ferry"), "{request}");
    assert!(!request.contains("Continue this conversation"), "{request}");

    let rewind = cx.update(|cx| chats.conversations.rewind(&key, &turns[1], cx));
    rewind.await.expect("rewind again");
    chats.say(&session, "carry on", cx);
    let request = chats.model.last_request();
    assert!(request.contains("plant the oak"), "{request}");
    assert!(request.contains("carry on"), "{request}");
    for gone in ["paint the bridge", "sink the ferry", "what now", "answer 2"] {
        assert!(!request.contains(gone), "{gone} is still there: {request}");
    }
    let undo = cx.update(|cx| chats.conversations.undo_rewind(&key, cx));
    let error = undo.await.expect_err("the conversation went on");
    assert!(error.to_string().contains("went on"), "{error}");
}

#[gpui::test]
async fn a_rewind_before_the_first_turn_leaves_nothing(cx: &mut TestAppContext) {
    let chats = Chats::new(cx);
    let session = chats.chat(cx);
    let key = session.read_with(cx, |session, _| session.change_session_key());
    chats.say(&session, "plant the oak", cx);
    let turns = chats.turns(&session, cx).await;
    let rewind = cx.update(|cx| chats.conversations.rewind(&key, &turns[0], cx));
    rewind.await.expect("rewind");
    chats.say(&session, "start over", cx);
    let request = chats.model.last_request();
    assert!(!request.contains("plant the oak"), "{request}");
    assert!(!request.contains("Continue this conversation"), "{request}");
}

#[gpui::test]
async fn an_external_agent_says_why_it_cannot_forget(cx: &mut TestAppContext) {
    let chats = Chats::new(cx);
    let session = chats.store.update(cx, |store, cx| {
        store.create_session(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            chats.directory.path().to_path_buf(),
            cx,
        )
    });
    let native = chats.chat(cx);
    chats.say(&native, "plant the oak", cx);
    let turn = chats.turns(&native, cx).await.remove(0);
    let (key, name) = session.read_with(cx, |session, _| {
        (session.change_session_key(), session.display_name.clone())
    });
    let reason = cx.update(|cx| chats.conversations.rewind_unavailable(&key, &turn, cx));
    assert_eq!(
        reason.await.map(|reason| reason.to_string()),
        Some(format!(
            "{name} keeps its own conversation, so Moon can't make it forget turns."
        ))
    );
    let rewind = cx.update(|cx| chats.conversations.rewind(&key, &turn, cx));
    rewind.await.expect_err("an external agent cannot rewind");
}

#[gpui::test]
async fn a_reject_reason_reaches_the_agent_once(cx: &mut TestAppContext) {
    let chats = Chats::new(cx);
    let session = chats.chat(cx);
    let key = session.read_with(cx, |session, _| session.change_session_key());
    chats.say(&session, "plant the oak", cx);
    let note = chats.save_reason(&session, cx).await;
    let telling = cx.update(|cx| {
        chats.conversations.tell_reject_reason(
            &key,
            RejectReason {
                note: agent_changes::NoteId(note),
                path: "src/retry.rs".into(),
                symbol: "retry".into(),
                reason: "Never retry\nwithout a limit".into(),
            },
            cx,
        )
    });
    telling.await.expect("tell");
    chats.say(&session, "try again", cx);
    let prompt = chats.model.last_user_text();
    assert!(
        prompt.contains("retry in src/retry.rs: Never retry without a limit"),
        "{prompt}"
    );
    assert_eq!(
        user_texts(&session, cx),
        ["plant the oak", "try again"],
        "the chat shows what the person wrote"
    );
    chats.say(&session, "and again", cx);
    let prompt = chats.model.last_user_text();
    assert!(!prompt.contains("without a limit"), "{prompt}");
}

#[gpui::test]
async fn another_chat_hears_a_saved_reason_until_the_file_changes(cx: &mut TestAppContext) {
    let chats = Chats::new(cx);
    let session = chats.chat(cx);
    chats.save_reason(&session, cx).await;
    let other = chats.chat(cx);
    chats.say(&other, "look at retries", cx);
    let prompt = chats.model.last_user_text();
    assert!(prompt.contains("Never retry without a limit"), "{prompt}");

    chats
        .changes
        .set_file(&chats.file(), Some("fn retry(limit: u32) {}"));
    let later = chats.chat(cx);
    chats.say(&later, "look at retries", cx);
    let prompt = chats.model.last_user_text();
    assert!(!prompt.contains("without a limit"), "{prompt}");
}

#[gpui::test]
async fn a_withdrawn_reason_is_not_told(cx: &mut TestAppContext) {
    let chats = Chats::new(cx);
    let session = chats.chat(cx);
    let key = session.read_with(cx, |session, _| session.change_session_key());
    let note = agent_changes::NoteId(7);
    let telling = cx.update(|cx| {
        chats.conversations.tell_reject_reason(
            &key,
            RejectReason {
                note,
                path: "retry.rs".into(),
                symbol: "retry.rs".into(),
                reason: "wrong".into(),
            },
            cx,
        )
    });
    telling.await.expect("tell");
    cx.update(|cx| chats.conversations.withdraw_reject_reason(&key, note, cx));
    chats.say(&session, "go", cx);
    let prompt = chats.model.last_user_text();
    assert!(!prompt.contains("rejected_changes"), "{prompt}");
}

#[gpui::test]
fn reasons_of_a_failed_prompt_go_with_the_next_one(_cx: &mut TestAppContext) {
    let mut reasons = crate::session::conversation::RejectReasons::default();
    reasons.push_for_test(RejectReason {
        note: agent_changes::NoteId(1),
        path: "a.rs".into(),
        symbol: "a.rs".into(),
        reason: "wrong".into(),
    });
    let mut command = "/compact".to_string();
    reasons.attach(&mut command, Vec::new());
    assert_eq!(command, "/compact");
    let mut first = "one".to_string();
    reasons.attach(&mut first, Vec::new());
    assert!(first.contains("- a.rs: wrong"), "{first}");
    reasons.not_delivered();
    let mut second = "two".to_string();
    reasons.attach(&mut second, Vec::new());
    assert!(second.contains("- a.rs: wrong"), "{second}");
    let mut third = "three".to_string();
    reasons.attach(&mut third, Vec::new());
    assert_eq!(third, "three");
}

#[gpui::test]
async fn a_turn_tells_why_and_which_checks_ran(cx: &mut TestAppContext) {
    let chats = Chats::new(cx);
    let session = chats.chat(cx);
    let key = session.read_with(cx, |session, _| session.change_session_key());
    chats.say(&session, "plant the oak", cx);
    chats.say(&session, "paint the bridge", cx);
    session.update(cx, |session, cx| {
        for (id, output, is_error) in [
            (
                "1",
                "error[E0382]: borrow of moved value\nerror: could not compile `a`",
                false,
            ),
            ("2", "Finished", false),
        ] {
            let call = ToolCall::Exec {
                command: "cargo check -p a 2>&1 | tail".into(),
            };
            session.transcript.start_tool(id.into(), call);
            session
                .transcript
                .finish_tool(id, is_error, Some(output.into()), None);
        }
        let languages = session.languages.clone();
        session.transcript.append_text(
            "The stream now ends\nwith usage.\n\nMore detail.",
            false,
            &languages,
            cx,
        );
    });
    let turns = chats.turns(&session, cx).await;
    let first = cx.update(|cx| {
        chats
            .conversations
            .turn_account(&key, &turns[0], &turns[1..], cx)
    });
    let first = first.await.expect("first turn");
    assert_eq!(first.why.as_deref(), Some("answer 1"));
    assert!(first.checks.is_empty());
    let second = cx.update(|cx| chats.conversations.turn_account(&key, &turns[1], &[], cx));
    let second = second.await.expect("second turn");
    assert_eq!(
        second.why.as_deref(),
        Some("The stream now ends with usage.")
    );
    assert_eq!(
        second.checks,
        [
            CheckRun {
                command: "cargo check".into(),
                passed: false,
                error_code: Some("E0382".into()),
            },
            CheckRun {
                command: "cargo check".into(),
                passed: true,
                error_code: None,
            },
        ]
    );
}

#[cfg(unix)]
#[gpui::test]
async fn an_agent_that_stays_running_gets_a_turn_for_each_message(cx: &mut TestAppContext) {
    use std::os::unix::fs::PermissionsExt as _;
    let chats = Chats::new(cx);
    let script = chats.directory.path().join("patient-claude");
    std::fs::write(
        &script,
        r#"#!/bin/sh
printf '{"type":"system","subtype":"init","model":"m","tools":[],"cwd":"/tmp","session_id":"sess-patient"}\n'
while read -r line; do
  printf '%s\n' "$line" >> "$0.heard"
  printf '{"type":"assistant","parent_tool_use_id":null,"message":{"content":[]}}\n'
  printf '{"type":"result","subtype":"success","result":"ok","errors":[],"usage":{"input_tokens":1,"output_tokens":1},"session_id":"sess-patient"}\n'
done
"#,
    )
    .expect("write fixture");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
        .expect("make fixture executable");
    let session = chats.store.update(cx, |store, cx| {
        store.harnesses.insert(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            Arc::new(ClaudeHarness::new().with_executable(script.clone())),
        );
        store.create_session(
            plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            chats.directory.path().to_path_buf(),
            cx,
        )
    });
    let say = |text: &str, cx: &mut TestAppContext| {
        session.update(cx, |session, cx| session.send_message(text, cx));
        run_until(cx, |cx| {
            session.read_with(cx, |session, _| !session.is_working())
        });
    };
    say("plant the oak", cx);
    say("paint the bridge", cx);

    let titles = |turns: &[TurnSummary]| {
        turns
            .iter()
            .map(|turn| {
                assert!(turn.outcome.is_some(), "turn {} ended", turn.turn_no);
                let prompt = turn.prompt.as_ref().expect("the turn's message");
                (turn.turn_no, prompt.title.to_string())
            })
            .collect::<Vec<_>>()
    };
    let mut turns = chats.turns(&session, cx).await;
    turns.sort_by_key(|turn| turn.turn_no);
    assert_eq!(
        titles(&turns),
        [
            (1, "plant the oak".to_string()),
            (2, "paint the bridge".to_string())
        ]
    );

    session.update(cx, |session, cx| {
        session.send_message("burn the bridge", cx);
        session.stop(cx);
        assert!(!session.is_working());
    });
    cx.run_until_parked();
    say("mend the fence", cx);
    let turns = chats.turns(&session, cx).await;
    assert!(turns.iter().all(|turn| turn.outcome.is_some()));
    let heard = std::fs::read_to_string(script.with_extension("heard")).expect("what it heard");
    assert!(!heard.contains("burn the bridge"), "{heard}");
    assert!(heard.contains("mend the fence"), "{heard}");
}
