use agent_spi::{
    AgentEvent, AgentMode, AgentProfileId, CancellationToken, Harness, HarnessError, Model,
    PermissionGate, PermissionRequest, ReasoningLevel, RunControls, RunRequest, SteeringMode,
};
use async_trait::async_trait;
use futures::{
    StreamExt,
    stream::{self, BoxStream},
};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Component, Path, PathBuf},
    sync::Arc,
};

#[derive(Clone, Default)]
pub struct Script {
    pub steps: Vec<Step>,
}
#[derive(Clone)]
pub enum Step {
    Emit(AgentEvent),
    Write { path: PathBuf, contents: String },
    Permission(PermissionRequest),
    Crash(i32),
}
pub struct ScriptResult {
    pub events: Vec<AgentEvent>,
    pub exit_code: Option<i32>,
}
pub struct FakeHarness {
    script: Script,
}
impl FakeHarness {
    pub fn from_script(script: Script) -> Self {
        Self { script }
    }
    fn stream(
        &self,
        directory: PathBuf,
        gate: Option<Arc<dyn PermissionGate>>,
        mode: AgentMode,
        cancel: CancellationToken,
    ) -> BoxStream<'static, Result<AgentEvent, HarnessError>> {
        let steps = self.script.steps.clone().into_iter();
        stream::unfold(
            (steps, directory, gate, mode, cancel),
            |(mut steps, directory, gate, mode, cancel)| async move {
                loop {
                    if cancel.is_cancelled() {
                        return None;
                    }
                    let step = steps.next()?;
                    if let Step::Emit(event) = step {
                        return Some((Ok(event), (steps, directory, gate, mode, cancel)));
                    }
                    let harness = FakeHarness::from_script(Script { steps: vec![step] });
                    let result = harness
                        .execute(&directory, gate.clone(), mode, cancel.clone())
                        .await;
                    match result {
                        Ok(result) if result.exit_code.is_none() => continue,
                        Ok(result) => {
                            let error = HarnessError::Protocol(format!(
                                "fake agent exited with code {}",
                                result.exit_code?
                            ));
                            return Some((
                                Err(error),
                                (Vec::new().into_iter(), directory, gate, mode, cancel),
                            ));
                        }
                        Err(error) => {
                            return Some((
                                Err(error),
                                (Vec::new().into_iter(), directory, gate, mode, cancel),
                            ));
                        }
                    }
                }
            },
        )
        .boxed()
    }
    pub async fn execute(
        &self,
        directory: &Path,
        gate: Option<Arc<dyn PermissionGate>>,
        mode: AgentMode,
        cancel: CancellationToken,
    ) -> Result<ScriptResult, HarnessError> {
        let mut result = ScriptResult {
            events: Vec::new(),
            exit_code: None,
        };
        for step in &self.script.steps {
            if cancel.is_cancelled() {
                break;
            }
            match step {
                Step::Emit(event) => result.events.push(event.clone()),
                Step::Write { path, contents } => {
                    if !path
                        .components()
                        .all(|component| matches!(component, Component::Normal(_)))
                    {
                        return Err(HarnessError::Protocol("fake write must be relative".into()));
                    }
                    std::fs::write(directory.join(path), contents)?;
                }
                Step::Permission(request) => {
                    let decision = match &gate {
                        Some(gate) => gate.decide(request.clone(), mode, cancel.clone()).await,
                        None => agent_spi::decision_without_gate(&request.kind),
                    };
                    if !decision.allows() {
                        return Err(HarnessError::Protocol(format!(
                            "permission denied: {decision:?}"
                        )));
                    }
                }
                Step::Crash(code) => {
                    result.exit_code = Some(*code);
                    break;
                }
            }
        }
        Ok(result)
    }
}
#[async_trait]
impl Harness for FakeHarness {
    fn id(&self) -> AgentProfileId {
        AgentProfileId::new_static("fake")
    }
    fn display_name(&self) -> &str {
        "Fake"
    }
    fn supports_steering(&self) -> bool {
        false
    }
    fn steering_mode(&self) -> SteeringMode {
        SteeringMode::TurnBoundary
    }
    fn reasoning_levels(&self) -> &[ReasoningLevel] {
        &[]
    }
    async fn models(&self) -> Result<Vec<Model>, HarnessError> {
        Ok(Vec::new())
    }
    async fn run(
        &self,
        request: RunRequest,
        controls: RunControls,
    ) -> Result<BoxStream<'static, Result<AgentEvent, HarnessError>>, HarnessError> {
        if !controls.trusted {
            return Err(HarnessError::Protocol("workspace is not trusted".into()));
        }
        let mode = *controls.mode.borrow();
        Ok(self.stream(
            PathBuf::from(request.cwd),
            controls.permission_gate,
            mode,
            controls.interrupt,
        ))
    }
}
pub struct Transcript;
impl Transcript {
    pub fn record(mut writer: impl Write, events: &[AgentEvent]) -> Result<(), serde_json::Error> {
        for event in events {
            serde_json::to_writer(&mut writer, event)?;
            writer.write_all(b"\n").map_err(serde_json::Error::io)?;
        }
        Ok(())
    }
    pub fn replay(reader: impl Read) -> Result<Vec<AgentEvent>, serde_json::Error> {
        BufReader::new(reader)
            .lines()
            .map(|line| {
                let line = line.map_err(serde_json::Error::io)?;
                serde_json::from_str(&line)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stream_executes_steps_only_as_polled_and_stops_on_cancel()
    -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let cancel = CancellationToken::new();
        let harness = FakeHarness::from_script(Script {
            steps: vec![
                Step::Emit(AgentEvent::TextDelta {
                    text: "first".into(),
                }),
                Step::Write {
                    path: "file".into(),
                    contents: "written".into(),
                },
                Step::Emit(AgentEvent::TextDelta {
                    text: "second".into(),
                }),
            ],
        });
        let mut events = harness.stream(
            directory.path().to_path_buf(),
            None,
            AgentMode::Edit,
            cancel.clone(),
        );
        assert!(!directory.path().join("file").exists());
        assert!(
            futures::executor::block_on(events.next())
                .transpose()?
                .is_some()
        );
        assert!(!directory.path().join("file").exists());
        cancel.cancel();
        assert!(futures::executor::block_on(events.next()).is_none());
        assert!(!directory.path().join("file").exists());
        Ok(())
    }

    #[test]
    fn denied_permission_stops_following_steps() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let request = PermissionRequest::new(
            "1",
            "1",
            AgentProfileId::new_static("fake"),
            agent_spi::PermissionKind::Network {
                host: "example.com".into(),
            },
            directory.path().to_path_buf(),
        );
        let harness = FakeHarness::from_script(Script {
            steps: vec![
                Step::Permission(request),
                Step::Write {
                    path: "file".into(),
                    contents: "no".into(),
                },
            ],
        });
        let mut events = harness.stream(
            directory.path().to_path_buf(),
            None,
            AgentMode::Edit,
            CancellationToken::new(),
        );
        assert!(matches!(
            futures::executor::block_on(events.next()),
            Some(Err(_))
        ));
        assert!(!directory.path().join("file").exists());
        Ok(())
    }

    #[test]
    fn transcript_round_trips_events() -> Result<(), Box<dyn std::error::Error>> {
        let events = vec![
            AgentEvent::TextDelta {
                text: "hello".into(),
            },
            AgentEvent::Error {
                message: "failed".into(),
            },
        ];
        let mut bytes = Vec::new();
        Transcript::record(&mut bytes, &events)?;
        assert_eq!(Transcript::replay(bytes.as_slice())?, events);
        Ok(())
    }

    #[test]
    fn script_writes_and_emits_and_crashes() -> Result<(), Box<dyn std::error::Error>> {
        let directory = tempfile::tempdir()?;
        let harness = FakeHarness::from_script(Script {
            steps: vec![
                Step::Write {
                    path: "file".into(),
                    contents: "content".into(),
                },
                Step::Emit(AgentEvent::TextDelta {
                    text: "done".into(),
                }),
                Step::Crash(42),
            ],
        });
        let result = futures::executor::block_on(harness.execute(
            directory.path(),
            None,
            AgentMode::Edit,
            CancellationToken::new(),
        ))?;
        assert_eq!(
            std::fs::read_to_string(directory.path().join("file"))?,
            "content"
        );
        assert_eq!(result.exit_code, Some(42));
        assert_eq!(
            result.events,
            vec![AgentEvent::TextDelta {
                text: "done".into()
            }]
        );
        Ok(())
    }
}
