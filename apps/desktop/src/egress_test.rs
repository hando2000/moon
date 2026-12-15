use std::{path::PathBuf, sync::Arc, time::Duration};

use agent_spi::{AgentEvent, AgentProfileId, DoneStatus, HarnessDescriptor};
use anyhow::Context as _;
use gpui::AsyncApp;
use plugin_agent_fake::{FakeHarness, Script, Step};
use workspace::AppState;

pub(crate) async fn run(app_state: Arc<AppState>, cx: &mut AsyncApp) -> anyhow::Result<()> {
    let Some(directory) = std::env::var_os("MOON_EGRESS_TEST_DIR").map(PathBuf::from) else {
        return Ok(());
    };
    std::fs::write(directory.join("onboarding-ready"), "")?;
    while !directory.join("run-fake").exists() {
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
    }
    let profile = AgentProfileId::new_static("fake");
    let session = cx.update(|cx| {
        let descriptor = HarnessDescriptor::new(profile.clone(), "Fake", || {
            Arc::new(FakeHarness::from_script(Script {
                steps: vec![
                    Step::Write {
                        path: "fake-ran".into(),
                        contents: "executed".into(),
                    },
                    Step::Emit(AgentEvent::TextDelta {
                        text: "fake response".into(),
                    }),
                    Step::Emit(AgentEvent::Done {
                        status: DoneStatus::Completed,
                        result: None,
                        error: None,
                        session_id: None,
                    }),
                ],
            }))
        });
        agent_spi::agent_registry(cx).insert(descriptor);
        let store = agent_chat::AgentStore::global(app_state.languages.clone(), cx);
        let session = store.update(cx, |store, cx| {
            store.create_session(profile, directory.clone(), cx)
        });
        session.update(cx, |session, cx| session.send_message("Run fake turn", cx));
        session
    });
    loop {
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
        if directory.join("fake-ran").exists() && cx.update(|cx| !session.read(cx).is_working()) {
            std::fs::write(directory.join("fake-done"), "")
                .context("write fake session completion marker")?;
            break;
        }
    }
    Ok(())
}
