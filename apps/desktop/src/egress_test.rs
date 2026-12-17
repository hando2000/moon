use std::{path::PathBuf, sync::Arc, time::Duration};

use agent_spi::{
    AgentEvent, AgentProfileId, CancellationToken, DoneStatus, HarnessDescriptor,
    ProviderAvailability, ProviderProbe, SessionPhase, TurnOrigin, TurnRequest,
};
use anyhow::Context as _;
use async_trait::async_trait;
use gpui::AsyncApp;
use plugin_agent_fake::{FakeHarness, Script, Step};
use workspace::AppState;

struct ReadyProbe;

#[async_trait]
impl ProviderProbe for ReadyProbe {
    async fn probe(&self, _cancel: CancellationToken) -> ProviderAvailability {
        ProviderAvailability::Ready {
            version: None,
            account_masked: None,
        }
    }
}

pub(crate) async fn run(_app_state: Arc<AppState>, cx: &mut AsyncApp) -> anyhow::Result<()> {
    let Some(directory) = std::env::var_os("MOON_EGRESS_TEST_DIR").map(PathBuf::from) else {
        return Ok(());
    };
    let started = cx.update(|cx| onboarding::begin_agents_probe_for_egress(cx));
    if !started {
        anyhow::bail!("onboarding agents probe did not start");
    }
    std::fs::write(directory.join("agents-probing"), "").context("write agents probing marker")?;
    cx.background_executor().timer(Duration::from_secs(4)).await;
    std::fs::write(directory.join("onboarding-ready"), "")
        .context("write onboarding ready marker")?;
    while !directory.join("run-fake").exists() {
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
    }
    let profile = AgentProfileId::new_static("fake");
    cx.update(|cx| {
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
        })
        .with_probe(Arc::new(ReadyProbe));
        agent_spi::agent_registry(cx).insert(descriptor);
        if let Some(source) = agent_spi::provider_status(cx) {
            source.refresh(Some(&profile));
        }
    });
    let ready_deadline = std::time::Instant::now() + Duration::from_secs(5);
    loop {
        let ready = cx.update(|cx| {
            agent_spi::provider_status(cx).is_some_and(|source| source.status(&profile).is_ready())
        });
        if ready {
            break;
        }
        if std::time::Instant::now() >= ready_deadline {
            anyhow::bail!("fake provider probe did not become ready");
        }
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
    }
    let profile_for_turn = profile.clone();
    let worktree = directory.clone();
    let scheduled = cx.update(|cx| {
        let Some(window) = cx
            .windows()
            .into_iter()
            .find_map(|window| window.downcast::<workspace::MultiWorkspace>())
        else {
            return false;
        };
        window
            .update(cx, |_workspace, window, cx| {
                let request = TurnRequest::new("Run fake turn", TurnOrigin::Home)
                    .provider(profile_for_turn)
                    .worktree(worktree);
                // `start_turn` reads the window root. Defer it so this update has released that lease.
                window.defer(cx, move |window, cx| {
                    let Some(directory) = agent_spi::session_directory(cx) else {
                        zlog::error!("session directory was missing for the egress fake turn");
                        return;
                    };
                    let directory = directory.read(cx).0.clone();
                    if let Err(refused) = directory.start_turn(request, window, cx) {
                        zlog::error!("fake turn refused: {refused:?}");
                    }
                });
            })
            .is_ok()
    });
    if !scheduled {
        anyhow::bail!("could not schedule the fake turn");
    }
    loop {
        cx.background_executor()
            .timer(Duration::from_millis(50))
            .await;
        let settled = cx.update(|cx| {
            agent_spi::session_directory(cx).is_some_and(|directory| {
                directory.read(cx).0.sessions(cx).iter().any(|summary| {
                    summary.provider.as_str() == "fake"
                        && matches!(summary.phase, SessionPhase::Ready)
                })
            })
        });
        if directory.join("fake-ran").exists() && settled {
            std::fs::write(directory.join("fake-done"), "")
                .context("write fake session completion marker")?;
            break;
        }
    }
    Ok(())
}
