pub mod allowlist;
pub mod classifier;

#[cfg(test)]
mod tests {
    use super::*;
    use std::future::Future;

    #[gpui::test]
    fn plugin_registers_permission_gate(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let (broker, _approvals) = PermissionBroker::new();
            let kernel = moon_kernel::init(cx);
            kernel
                .register(PermissionPlugin::new(broker))
                .expect("register");
            kernel
                .activate_plugin(&PERMISSION_PLUGIN_ID, cx)
                .expect("activate");
            assert!(agent_spi::permission_gate(cx).is_some());
        });
    }

    #[test]
    fn unresolved_new_parent_is_not_automatically_trusted() {
        let project = tempfile::tempdir().expect("project");
        assert!(resolve_edit_path(project.path(), std::path::Path::new("missing/file")).is_none());
    }

    #[test]
    fn broker_satisfies_permission_gate_contract() {
        futures::executor::block_on(agent_spi::contract_tests::permission_gate(
            &PermissionBroker::new().0,
        ))
        .expect("permission contract");
    }
    #[test]
    fn always_allows_a_matching_command_on_the_next_request() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, CommandPattern, PermissionDecision,
            PermissionGate, PermissionKind, PermissionRequest,
        };
        let (broker, mut approvals) = PermissionBroker::new();
        let project = tempfile::tempdir().expect("project");
        let data = tempfile::tempdir().expect("data");
        let broker = broker
            .with_allowlist(project.path(), &data.path().join("allowlist.db"))
            .expect("store");
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Exec {
                command: "cargo test".into(),
                argv: None,
            },
            project.path().into(),
        );
        let future = broker.decide(request.clone(), AgentMode::Agent, CancellationToken::new());
        futures::pin_mut!(future);
        futures::executor::block_on(futures::future::poll_fn(|cx| {
            std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        }));
        approvals
            .try_recv()
            .expect("approval")
            .respond(PermissionDecision::AllowAlways(CommandPattern {
                argv_prefix: vec!["cargo".into(), "test".into()],
            }))
            .expect("receiver");
        assert!(futures::executor::block_on(future).allows());
        assert!(
            futures::executor::block_on(broker.decide(
                request.clone(),
                AgentMode::Agent,
                CancellationToken::new()
            ))
            .allows()
        );
        assert!(approvals.try_recv().is_err());

        let database = data.path().join("allowlist.db");
        let rules = allowlist::project_rules(project.path(), &database, None).expect("list");
        let rule = rules.first().expect("approved rule");
        assert_eq!(rule.label(), "cargo test");
        let other = tempfile::tempdir().expect("other project");
        assert!(allowlist::project_rules(other.path(), &database, Some(rule)).is_err());
        assert!(
            allowlist::project_rules(project.path(), &database, Some(rule))
                .expect("revoke")
                .is_empty()
        );
        let mut next = broker.decide(request, AgentMode::Agent, CancellationToken::new());
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(next.as_mut().poll(cx).is_pending())
        )));
        assert!(approvals.try_recv().is_ok());
    }

    #[test]
    fn allowlist_does_not_apply_outside_project() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, CommandPattern, PermissionDecision,
            PermissionGate, PermissionKind, PermissionRequest,
        };
        let project = tempfile::tempdir().expect("project");
        let outside = tempfile::tempdir().expect("outside");
        let data = tempfile::tempdir().expect("data");
        let (broker, mut approvals) = PermissionBroker::new();
        let broker = broker
            .with_allowlist(project.path(), &data.path().join("allowlist.db"))
            .expect("store");
        let mut request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Exec {
                command: "cargo test".into(),
                argv: None,
            },
            project.path().into(),
        );
        let future = broker.decide(request.clone(), AgentMode::Agent, CancellationToken::new());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        approvals
            .try_recv()
            .expect("approval")
            .respond(PermissionDecision::AllowAlways(CommandPattern {
                argv_prefix: vec!["cargo".into(), "test".into()],
            }))
            .expect("receiver");
        assert!(futures::executor::block_on(future).allows());
        request.cwd = outside.path().into();
        let future = broker.decide(request, AgentMode::Agent, CancellationToken::new());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        assert!(!approvals.try_recv().expect("approval").always_allowed);
    }

    #[test]
    fn fake_agent_reuses_approved_command() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, CommandPattern, PermissionDecision,
            PermissionKind, PermissionRequest,
        };
        use plugin_agent_fake::{FakeHarness, Script, Step};
        use std::sync::Arc;
        let project = tempfile::tempdir().expect("project");
        let data = tempfile::tempdir().expect("data");
        let (broker, mut approvals) = PermissionBroker::new();
        let broker = Arc::new(
            broker
                .with_allowlist(project.path(), &data.path().join("allowlist.db"))
                .expect("store"),
        );
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("fake"),
            PermissionKind::Exec {
                command: "cargo test".into(),
                argv: None,
            },
            project.path().into(),
        );
        let harness = FakeHarness::from_script(Script {
            steps: vec![Step::Permission(request)],
        });
        let run = harness.execute(
            project.path(),
            Some(broker.clone()),
            AgentMode::Agent,
            CancellationToken::new(),
        );
        futures::pin_mut!(run);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(run.as_mut().poll(cx).is_pending())
        )));
        approvals
            .try_recv()
            .expect("approval")
            .respond(PermissionDecision::AllowAlways(CommandPattern {
                argv_prefix: vec!["cargo".into(), "test".into()],
            }))
            .expect("receiver");
        futures::executor::block_on(run).expect("first run");
        futures::executor::block_on(harness.execute(
            project.path(),
            Some(broker),
            AgentMode::Agent,
            CancellationToken::new(),
        ))
        .expect("second run");
        assert!(approvals.try_recv().is_err());
    }

    #[test]
    fn fake_agent_cannot_persist_destructive_command() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, CommandPattern, PermissionDecision,
            PermissionKind, PermissionRequest,
        };
        use plugin_agent_fake::{FakeHarness, Script, Step};
        use std::sync::Arc;
        let project = tempfile::tempdir().expect("project");
        let data = tempfile::tempdir().expect("data");
        let (broker, mut approvals) = PermissionBroker::new();
        let broker = Arc::new(
            broker
                .with_allowlist(project.path(), &data.path().join("allowlist.db"))
                .expect("store"),
        );
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("fake"),
            PermissionKind::Exec {
                command: "git push --force".into(),
                argv: None,
            },
            project.path().into(),
        );
        let harness = FakeHarness::from_script(Script {
            steps: vec![Step::Permission(request)],
        });
        let run = harness.execute(
            project.path(),
            Some(broker),
            AgentMode::Agent,
            CancellationToken::new(),
        );
        futures::pin_mut!(run);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(run.as_mut().poll(cx).is_pending())
        )));
        let approval = approvals.try_recv().expect("approval");
        assert!(!approval.always_allowed);
        approval
            .respond(PermissionDecision::AllowAlways(CommandPattern {
                argv_prefix: vec!["git".into(), "push".into(), "--force".into()],
            }))
            .expect("receiver");
        assert!(futures::executor::block_on(run).is_err());
    }

    #[test]
    fn fake_agent_denies_exec_without_gate() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionKind, PermissionRequest,
        };
        use plugin_agent_fake::{FakeHarness, Script, Step};
        let project = tempfile::tempdir().expect("project");
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("fake"),
            PermissionKind::Exec {
                command: "cargo test".into(),
                argv: None,
            },
            project.path().into(),
        );
        let harness = FakeHarness::from_script(Script {
            steps: vec![
                Step::Permission(request),
                Step::Write {
                    path: "result".into(),
                    contents: "written".into(),
                },
            ],
        });
        assert!(
            futures::executor::block_on(harness.execute(
                project.path(),
                None,
                AgentMode::Agent,
                CancellationToken::new()
            ))
            .is_err()
        );
        assert!(!project.path().join("result").exists());
    }

    #[test]
    fn rejects_allowlist_database_inside_project() {
        let project = tempfile::tempdir().expect("project");
        let (broker, _) = PermissionBroker::new();
        assert!(
            broker
                .with_allowlist(project.path(), &project.path().join("allowlist.db"))
                .is_err()
        );
    }

    #[test]
    fn ask_mode_denies_edit_without_prompt() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionDecision, PermissionGate,
            PermissionKind, PermissionRequest,
        };
        let (broker, mut approvals, _captures) = PermissionBroker::with_baseline_bridge();
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Edit {
                paths: vec!["/outside/file".into()],
            },
            "/workspace".into(),
        );
        assert!(matches!(
            futures::executor::block_on(broker.decide(
                request,
                AgentMode::Ask,
                CancellationToken::new()
            )),
            PermissionDecision::Deny { .. }
        ));
        assert!(approvals.try_recv().is_err());
    }

    #[test]
    fn resolves_new_relative_file_and_rejects_symlink_escape() {
        let project = tempfile::tempdir().expect("project");
        let outside = tempfile::tempdir().expect("outside");
        std::os::unix::fs::symlink(outside.path(), project.path().join("link")).expect("symlink");
        let root = project.path().canonicalize().expect("root");
        assert_eq!(
            resolve_edit_path(project.path(), std::path::Path::new("new")),
            Some(root.join("new"))
        );
        assert!(
            !resolve_edit_path(project.path(), std::path::Path::new("link/new"))
                .expect("resolved")
                .starts_with(root)
        );
    }

    #[test]
    fn denies_symlink_escape_without_prompt() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionDecision, PermissionGate,
            PermissionKind, PermissionRequest,
        };
        let project = tempfile::tempdir().expect("project");
        let outside = tempfile::tempdir().expect("outside");
        let data = tempfile::tempdir().expect("data");
        std::os::unix::fs::symlink(outside.path(), project.path().join("link")).expect("symlink");
        let (broker, mut approvals, _) = PermissionBroker::with_baseline_bridge();
        let broker = broker
            .with_allowlist(project.path(), &data.path().join("allowlist.db"))
            .expect("store");
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Edit {
                paths: vec!["link/new".into()],
            },
            project.path().into(),
        );
        assert!(matches!(
            futures::executor::block_on(broker.decide(
                request,
                AgentMode::Agent,
                CancellationToken::new()
            )),
            PermissionDecision::Deny { .. }
        ));
        assert!(approvals.try_recv().is_err());
    }

    #[test]
    fn edit_mode_resolves_relative_paths_before_capture() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionGate, PermissionKind,
            PermissionRequest,
        };
        let project = tempfile::tempdir().expect("project");
        let data = tempfile::tempdir().expect("data");
        let path = project.path().join("file");
        std::fs::write(&path, "before").expect("file");
        let (broker, mut approvals, mut captures) = PermissionBroker::with_baseline_bridge();
        let broker = broker
            .with_allowlist(project.path(), &data.path().join("allowlist.db"))
            .expect("store");
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("fake"),
            PermissionKind::Edit {
                paths: vec!["file".into()],
            },
            project.path().into(),
        );
        let future = broker.decide(request, AgentMode::Agent, CancellationToken::new());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        assert!(approvals.try_recv().is_err());
        let capture = captures.try_recv().expect("baseline");
        assert!(
            matches!(&capture.request.kind, PermissionKind::Edit { paths } if paths == &[path.canonicalize().expect("canonical path")])
        );
        capture.respond(Ok(())).expect("receiver");
        assert!(futures::executor::block_on(future).allows());
    }

    #[test]
    fn edit_mode_captures_workspace_edit_without_prompt() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionDecision, PermissionGate,
            PermissionKind, PermissionRequest,
        };
        let project = tempfile::tempdir().expect("project");
        let data = tempfile::tempdir().expect("data");
        let path = project.path().join("file");
        std::fs::write(&path, "before").expect("file");
        let (broker, mut approvals, mut captures) = PermissionBroker::with_baseline_bridge();
        let broker = broker
            .with_allowlist(project.path(), &data.path().join("allowlist.db"))
            .expect("store");
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("fake"),
            PermissionKind::Edit { paths: vec![path] },
            project.path().into(),
        );
        let future = broker.decide(request, AgentMode::Edit, CancellationToken::new());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        assert!(approvals.try_recv().is_err());
        captures
            .try_recv()
            .expect("baseline")
            .respond(Ok(()))
            .expect("receiver");
        assert_eq!(
            futures::executor::block_on(future),
            PermissionDecision::AllowOnce
        );
    }

    #[test]
    fn edit_approval_waits_for_baseline() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionDecision, PermissionGate,
            PermissionKind, PermissionRequest,
        };
        let (broker, mut approvals, mut captures) = PermissionBroker::with_baseline_bridge();
        let directory = tempfile::tempdir().expect("directory");
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Edit {
                paths: vec!["file".into()],
            },
            directory.path().into(),
        );
        let future = broker.decide(request, AgentMode::Edit, CancellationToken::new());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        approvals
            .try_recv()
            .expect("approval")
            .respond(PermissionDecision::AllowOnce)
            .expect("receiver");
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        captures
            .try_recv()
            .expect("baseline")
            .respond(Ok(()))
            .expect("receiver");
        assert_eq!(
            futures::executor::block_on(future),
            PermissionDecision::AllowOnce
        );
    }

    #[test]
    fn edit_is_denied_if_baseline_capture_fails() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionDecision, PermissionGate,
            PermissionKind, PermissionRequest,
        };
        let (broker, mut approvals, mut captures) = PermissionBroker::with_baseline_bridge();
        let directory = tempfile::tempdir().expect("directory");
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Edit {
                paths: vec!["file".into()],
            },
            directory.path().into(),
        );
        let future = broker.decide(request, AgentMode::Edit, CancellationToken::new());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        approvals
            .try_recv()
            .expect("approval")
            .respond(PermissionDecision::AllowOnce)
            .expect("receiver");
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        captures
            .try_recv()
            .expect("baseline")
            .respond(Err("disk error".into()))
            .expect("receiver");
        assert!(matches!(
            futures::executor::block_on(future),
            PermissionDecision::Deny { .. }
        ));
    }

    #[test]
    fn cancellation_while_capturing_denies_the_edit() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionDecision, PermissionGate,
            PermissionKind, PermissionRequest,
        };
        let (broker, mut approvals, mut captures) = PermissionBroker::with_baseline_bridge();
        let directory = tempfile::tempdir().expect("directory");
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Edit {
                paths: vec!["file".into()],
            },
            directory.path().into(),
        );
        let cancel = CancellationToken::new();
        let future = broker.decide(request, AgentMode::Edit, cancel.clone());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        approvals
            .try_recv()
            .expect("approval")
            .respond(PermissionDecision::AllowOnce)
            .expect("receiver");
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        let capture = captures.try_recv().expect("baseline");
        cancel.cancel();
        capture.respond(Ok(())).expect("receiver");
        assert_eq!(
            futures::executor::block_on(future),
            PermissionDecision::Cancelled
        );
    }

    #[gpui::test]
    fn unanswered_request_does_not_allow_when_clock_advances(cx: &mut gpui::TestAppContext) {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionDecision, PermissionGate,
            PermissionKind, PermissionRequest,
        };
        let (broker, mut approvals) = PermissionBroker::new();
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Network {
                host: "example.com".into(),
            },
            "/workspace".into(),
        );
        let cancel = CancellationToken::new();
        let future = broker.decide(request, AgentMode::Agent, cancel.clone());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        let _approval = approvals.try_recv().expect("approval");
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(3600));
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        cancel.cancel();
        assert_eq!(
            futures::executor::block_on(future),
            PermissionDecision::Cancelled
        );
    }

    #[test]
    fn unanswered_request_stays_pending_until_cancelled() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionDecision, PermissionGate,
            PermissionKind, PermissionRequest,
        };
        let (broker, mut approvals) = PermissionBroker::new();
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Network {
                host: "example.com".into(),
            },
            "/workspace".into(),
        );
        let cancel = CancellationToken::new();
        let future = broker.decide(request, AgentMode::Agent, cancel.clone());
        futures::pin_mut!(future);
        for _ in 0..100 {
            assert!(futures::executor::block_on(futures::future::poll_fn(
                |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
            )));
        }
        let _pending = approvals.try_recv().expect("approval");
        cancel.cancel();
        assert_eq!(
            futures::executor::block_on(future),
            PermissionDecision::Cancelled
        );
    }

    #[test]
    fn cancellation_takes_precedence_over_simultaneous_approval() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionDecision, PermissionGate,
            PermissionKind, PermissionRequest,
        };
        let (broker, mut approvals) = PermissionBroker::new();
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Network {
                host: "example.com".into(),
            },
            "/workspace".into(),
        );
        let cancel = CancellationToken::new();
        let future = broker.decide(request, AgentMode::Agent, cancel.clone());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        cancel.cancel();
        approvals
            .try_recv()
            .expect("approval")
            .respond(PermissionDecision::AllowOnce)
            .expect("receiver");
        assert_eq!(
            futures::executor::block_on(future),
            PermissionDecision::Cancelled
        );
    }

    #[gpui::test]
    async fn tracker_captures_baseline_before_edit_is_allowed(cx: &mut gpui::TestAppContext) {
        cx.executor().allow_parking();
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionDecision, PermissionGate,
            PermissionKind, PermissionRequest,
        };
        use gpui::AppContext as _;
        use std::{path::Path, rc::Rc, sync::Arc};
        struct Resolver;
        impl agent_changes::disk_backend::PathResolver for Resolver {
            fn project_path(&self, _: &Path, _: &gpui::App) -> Option<project::ProjectPath> {
                None
            }
            fn buffer(&self, _: &Path, _: &gpui::App) -> Option<text::BufferSnapshot> {
                None
            }
        }
        let directory = tempfile::tempdir().expect("directory");
        let path = directory.path().join("file");
        std::fs::write(&path, "before").expect("write");
        let ledger = Arc::new(
            agent_changes::ledger::Ledger::open(directory.path().join("ledger")).expect("ledger"),
        );
        let restored = agent_changes::disk_backend::DiskBackend::load(&ledger).expect("load");
        let backend = cx
            .update(|cx| {
                agent_changes::disk_backend::DiskBackend::new(
                    ledger,
                    restored,
                    Rc::new(Resolver),
                    cx,
                )
            })
            .expect("backend");
        let tracker = cx.new(|_| agent_changes::AgentChangeTracker::new(Rc::new(backend)));
        let session = agent_changes::SessionKey {
            session_id: "session".into(),
            provider: AgentProfileId::from("fake"),
            label: "session".into(),
        };
        let worktrees: Vec<Arc<Path>> = vec![directory.path().to_path_buf().into()];
        tracker
            .update(cx, |tracker, cx| {
                tracker.begin_turn(session.clone(), &worktrees, cx)
            })
            .await
            .expect("begin turn");
        let (broker, mut approvals, captures) = PermissionBroker::with_baseline_bridge();
        let second_session = agent_changes::SessionKey {
            session_id: "second".into(),
            provider: AgentProfileId::from("fake"),
            label: "second".into(),
        };
        tracker
            .update(cx, |tracker, cx| {
                tracker.begin_turn(second_session.clone(), &worktrees, cx)
            })
            .await
            .expect("begin second turn");
        let sessions = [session.clone(), second_session];
        let _worker = cx.update(|cx| {
            run_baseline_bridge(
                captures,
                tracker.clone(),
                move |request| {
                    sessions
                        .iter()
                        .find(|session| {
                            session.session_id.as_ref() == request.session_id
                                && session.provider == request.provider
                        })
                        .cloned()
                },
                cx,
            )
        });
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("fake"),
            PermissionKind::Edit { paths: vec![path] },
            directory.path().into(),
        );
        let future = broker.decide(request, AgentMode::Edit, CancellationToken::new());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        approvals
            .try_recv()
            .expect("approval")
            .respond(PermissionDecision::AllowOnce)
            .expect("receiver");
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        assert_eq!(future.await, PermissionDecision::AllowOnce);
        let request = PermissionRequest::new(
            "2",
            "second",
            AgentProfileId::from("fake"),
            PermissionKind::Edit {
                paths: vec![directory.path().join("file")],
            },
            directory.path().into(),
        );
        let future = broker.decide(request, AgentMode::Edit, CancellationToken::new());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        approvals
            .try_recv()
            .expect("second approval")
            .respond(PermissionDecision::AllowOnce)
            .expect("receiver");
        assert_eq!(future.await, PermissionDecision::AllowOnce);
        let request = PermissionRequest::new(
            "3",
            "unknown",
            AgentProfileId::from("fake"),
            PermissionKind::Edit {
                paths: vec![directory.path().join("file")],
            },
            directory.path().into(),
        );
        let future = broker.decide(request, AgentMode::Edit, CancellationToken::new());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        approvals
            .try_recv()
            .expect("unknown approval")
            .respond(PermissionDecision::AllowOnce)
            .expect("receiver");
        assert!(matches!(future.await, PermissionDecision::Deny { .. }));
    }

    #[test]
    fn capture_rejects_empty_edit_paths() {
        use agent_spi::{AgentProfileId, PermissionKind, PermissionRequest};
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Edit { paths: vec![] },
            "/workspace".into(),
        );
        assert!(capture_paths(&request).is_err());
    }

    #[test]
    fn capture_rejects_non_edit_requests() {
        use agent_spi::{AgentProfileId, PermissionKind, PermissionRequest};
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Network {
                host: "example.com".into(),
            },
            "/workspace".into(),
        );
        assert!(capture_paths(&request).is_err());
    }

    #[test]
    fn destructive_command_cannot_be_allowed_always() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionGate, PermissionKind,
            PermissionRequest,
        };
        let (broker, mut receiver) = PermissionBroker::new();
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Exec {
                command: "git push --force".into(),
                argv: None,
            },
            "/workspace".into(),
        );
        let future = broker.decide(request, AgentMode::Agent, CancellationToken::new());
        futures::pin_mut!(future);
        futures::executor::block_on(futures::future::poll_fn(|cx| {
            std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        }));
        assert!(
            !receiver
                .try_recv()
                .expect("request forwarded")
                .always_allowed
        );
    }

    #[test]
    fn forwards_requests_and_returns_user_decision() {
        use agent_spi::{
            AgentMode, AgentProfileId, CancellationToken, PermissionDecision, PermissionGate,
            PermissionKind, PermissionRequest,
        };
        let (broker, mut receiver) = PermissionBroker::new();
        let request = PermissionRequest::new(
            "1",
            "session",
            AgentProfileId::from("test"),
            PermissionKind::Network {
                host: "example.com".into(),
            },
            "/workspace".into(),
        );
        let future = broker.decide(request, AgentMode::Agent, CancellationToken::new());
        futures::pin_mut!(future);
        assert!(futures::executor::block_on(futures::future::poll_fn(
            |cx| std::task::Poll::Ready(future.as_mut().poll(cx).is_pending())
        )));
        let pending = receiver.try_recv().expect("request forwarded");
        pending
            .respond(PermissionDecision::AllowOnce)
            .expect("receiver alive");
        assert_eq!(
            futures::executor::block_on(future),
            PermissionDecision::AllowOnce
        );
    }
}

pub struct PendingApproval {
    pub received_at: std::time::Instant,
    pub request: agent_spi::PermissionRequest,
    pub always_allowed: bool,
    response: futures::channel::oneshot::Sender<agent_spi::PermissionDecision>,
}

impl PendingApproval {
    pub fn respond(
        self,
        decision: agent_spi::PermissionDecision,
    ) -> Result<(), agent_spi::PermissionDecision> {
        self.response.send(decision)
    }
}

pub struct BaselineCapture {
    pub request: agent_spi::PermissionRequest,
    response: futures::channel::oneshot::Sender<Result<(), String>>,
}
impl BaselineCapture {
    pub fn respond(self, result: Result<(), String>) -> Result<(), Result<(), String>> {
        self.response.send(result)
    }
}

pub struct PermissionBroker {
    allowlist: Option<(std::path::PathBuf, allowlist::AllowlistStore)>,
    baselines: Option<futures::channel::mpsc::UnboundedSender<BaselineCapture>>,
    requests: futures::channel::mpsc::UnboundedSender<PendingApproval>,
}

pub const PERMISSION_PLUGIN_ID: moon_kernel::PluginId =
    moon_kernel::PluginId::new_static("moon.agent.permissions");

pub struct PermissionPlugin(std::sync::Arc<dyn agent_spi::PermissionGate>);

impl PermissionPlugin {
    pub fn new(broker: PermissionBroker) -> Self {
        Self(std::sync::Arc::new(broker))
    }
}

impl moon_kernel::Plugin for PermissionPlugin {
    fn manifest(&self) -> moon_kernel::PluginManifest {
        moon_kernel::PluginManifest::new(
            PERMISSION_PLUGIN_ID,
            gpui::SharedString::new_static("Agent Permissions"),
        )
        .provides_shared(&agent_spi::PERMISSION_GATE_SERVICE)
    }

    fn activate(
        &self,
        context: &mut moon_kernel::PluginContext<'_>,
        _: &mut gpui::App,
    ) -> anyhow::Result<()> {
        context.provide_shared(&agent_spi::PERMISSION_GATE_SERVICE, self.0.clone())?;
        Ok(())
    }
}

fn resolve_edit_path(cwd: &std::path::Path, path: &std::path::Path) -> Option<std::path::PathBuf> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    };
    if let Ok(path) = path.canonicalize() {
        return Some(path);
    }
    if std::fs::symlink_metadata(&path).is_ok() {
        return None;
    }
    let name = path.file_name()?;
    Some(path.parent()?.canonicalize().ok()?.join(name))
}

impl PermissionBroker {
    pub fn new() -> (
        Self,
        futures::channel::mpsc::UnboundedReceiver<PendingApproval>,
    ) {
        let (requests, receiver) = futures::channel::mpsc::unbounded();
        (
            Self {
                requests,
                baselines: None,
                allowlist: None,
            },
            receiver,
        )
    }

    pub fn with_allowlist(
        mut self,
        project_root: &std::path::Path,
        database: &std::path::Path,
    ) -> anyhow::Result<Self> {
        self.allowlist = Some(allowlist::AllowlistStore::for_project(
            project_root,
            database,
        )?);
        Ok(self)
    }

    pub fn with_baseline_bridge() -> (
        Self,
        futures::channel::mpsc::UnboundedReceiver<PendingApproval>,
        futures::channel::mpsc::UnboundedReceiver<BaselineCapture>,
    ) {
        let (mut broker, approvals) = Self::new();
        let (sender, captures) = futures::channel::mpsc::unbounded();
        broker.baselines = Some(sender);
        (broker, approvals, captures)
    }
    async fn capture_baseline(
        &self,
        request: agent_spi::PermissionRequest,
        cancel: agent_spi::CancellationToken,
    ) -> agent_spi::PermissionDecision {
        let Some(baselines) = &self.baselines else {
            return agent_spi::PermissionDecision::Deny {
                reason: Some("Baseline capture unavailable".into()),
            };
        };
        let (response, result) = futures::channel::oneshot::channel();
        if baselines
            .unbounded_send(BaselineCapture { request, response })
            .is_err()
        {
            return agent_spi::PermissionDecision::Deny {
                reason: Some("Baseline capture unavailable".into()),
            };
        }
        let cancellation = cancel.cancelled();
        futures::pin_mut!(result, cancellation);
        match futures::future::select(cancellation, result).await {
            futures::future::Either::Right((Ok(Ok(())), _)) => {
                agent_spi::PermissionDecision::AllowOnce
            }
            futures::future::Either::Right((_, _)) => agent_spi::PermissionDecision::Deny {
                reason: Some("Baseline capture failed".into()),
            },
            futures::future::Either::Left(_) => agent_spi::PermissionDecision::Cancelled,
        }
    }
}

#[async_trait::async_trait]
impl agent_spi::PermissionGate for PermissionBroker {
    async fn decide(
        &self,
        request: agent_spi::PermissionRequest,
        mode: agent_spi::AgentMode,
        cancel: agent_spi::CancellationToken,
    ) -> agent_spi::PermissionDecision {
        let received_at = std::time::Instant::now();
        if cancel.is_cancelled() {
            return agent_spi::PermissionDecision::Cancelled;
        }
        if matches!(request.kind, agent_spi::PermissionKind::Edit { .. })
            && mode == agent_spi::AgentMode::Ask
        {
            return agent_spi::PermissionDecision::Deny {
                reason: Some("Ask mode is read-only".into()),
            };
        }
        let cwd_in_project = self.allowlist.as_ref().is_some_and(|(root, _)| {
            request
                .cwd
                .canonicalize()
                .is_ok_and(|cwd| cwd.starts_with(root))
        });
        if mode == agent_spi::AgentMode::Agent && cwd_in_project {
            if let (Some((root, store)), agent_spi::PermissionKind::Exec { command, argv }) =
                (&self.allowlist, &request.kind)
            {
                if argv
                    .as_ref()
                    .is_none_or(|argv| shlex::split(command).as_ref() == Some(argv))
                {
                    match store.matches(root, command) {
                        Ok(true) => return agent_spi::PermissionDecision::AllowOnce,
                        Ok(false) => {}
                        Err(error) => {
                            return agent_spi::PermissionDecision::Deny {
                                reason: Some(error.to_string()),
                            };
                        }
                    }
                }
            }
        }
        if matches!(
            mode,
            agent_spi::AgentMode::Edit | agent_spi::AgentMode::Agent
        ) && cwd_in_project
        {
            if let (Some((root, _)), agent_spi::PermissionKind::Edit { paths }) =
                (&self.allowlist, &request.kind)
            {
                let resolved: Option<Vec<_>> = paths
                    .iter()
                    .map(|path| {
                        resolve_edit_path(&request.cwd, path).filter(|path| path.starts_with(root))
                    })
                    .collect();
                if let Some(resolved) = resolved.filter(|paths| !paths.is_empty()) {
                    let mut request = request;
                    request.kind = agent_spi::PermissionKind::Edit { paths: resolved };
                    return self.capture_baseline(request, cancel).await;
                }
            }
        }
        if let (Some((root, _)), agent_spi::PermissionKind::Edit { paths }) =
            (&self.allowlist, &request.kind)
        {
            for path in paths {
                let path = if path.is_absolute() {
                    path.clone()
                } else {
                    request.cwd.join(path)
                };
                if resolve_edit_path(&request.cwd, &path)
                    .is_some_and(|resolved| !resolved.starts_with(root))
                    && path.ancestors().any(|ancestor| {
                        std::fs::symlink_metadata(ancestor)
                            .is_ok_and(|metadata| metadata.file_type().is_symlink())
                    })
                {
                    return agent_spi::PermissionDecision::Deny {
                        reason: Some("Edit path escapes project through a symlink".into()),
                    };
                }
            }
        }
        let session_id = request.session_id.clone();
        let (response, decision) = futures::channel::oneshot::channel();
        let kind = request.kind.clone();
        let mut baseline_request = request.clone();
        if let agent_spi::PermissionKind::Edit { paths } = &request.kind {
            if let Some(resolved) = paths
                .iter()
                .map(|path| resolve_edit_path(&request.cwd, path))
                .collect::<Option<Vec<_>>>()
            {
                baseline_request.kind = agent_spi::PermissionKind::Edit { paths: resolved };
            } else {
                return agent_spi::PermissionDecision::Deny {
                    reason: Some("Cannot resolve edit path".into()),
                };
            }
        }
        let always_allowed = match &request.kind {
            agent_spi::PermissionKind::Exec { command, argv } => {
                cwd_in_project
                    && classifier::classify(command) == classifier::Class::Simple
                    && argv
                        .as_ref()
                        .is_none_or(|argv| shlex::split(command).as_ref() == Some(argv))
            }
            _ => false,
        };
        if self
            .requests
            .unbounded_send(PendingApproval {
                received_at,
                request,
                always_allowed,
                response,
            })
            .is_err()
        {
            return agent_spi::PermissionDecision::Deny {
                reason: Some("Permission UI unavailable".into()),
            };
        }
        let cancellation = cancel.cancelled();
        futures::pin_mut!(cancellation, decision);
        match futures::future::select(cancellation, decision).await {
            futures::future::Either::Right((Ok(answer), _)) => match (kind, answer) {
                (
                    agent_spi::PermissionKind::Edit { .. },
                    agent_spi::PermissionDecision::AllowOnce,
                ) => {
                    self.capture_baseline(baseline_request, cancel.clone())
                        .await
                }
                (
                    agent_spi::PermissionKind::Exec { command, .. },
                    agent_spi::PermissionDecision::AllowAlways(pattern),
                ) if always_allowed
                    && classifier::matches_prefix(&command, &pattern.argv_prefix) =>
                {
                    if let Some((root, store)) = &self.allowlist {
                        match store.add(root, &pattern, &session_id) {
                            Ok(()) => agent_spi::PermissionDecision::AllowAlways(pattern),
                            Err(error) => agent_spi::PermissionDecision::Deny {
                                reason: Some(error.to_string()),
                            },
                        }
                    } else {
                        agent_spi::PermissionDecision::Deny {
                            reason: Some("Allowlist unavailable".into()),
                        }
                    }
                }
                (_, agent_spi::PermissionDecision::AllowAlways(_)) => {
                    agent_spi::PermissionDecision::Deny {
                        reason: Some("Allowlist unavailable".into()),
                    }
                }
                (_, answer) => answer,
            },
            futures::future::Either::Right((Err(_), _)) => agent_spi::PermissionDecision::Deny {
                reason: Some("Permission UI closed".into()),
            },
            futures::future::Either::Left(_) => agent_spi::PermissionDecision::Cancelled,
        }
    }
}

fn capture_paths(request: &agent_spi::PermissionRequest) -> Result<&[std::path::PathBuf], String> {
    match &request.kind {
        agent_spi::PermissionKind::Edit { paths } if !paths.is_empty() => Ok(paths),
        agent_spi::PermissionKind::Edit { .. } => {
            Err("Baseline capture requires at least one path".into())
        }
        _ => Err("Baseline capture requires an edit request".into()),
    }
}

pub async fn capture_with_tracker(
    capture: BaselineCapture,
    tracker: &gpui::Entity<agent_changes::AgentChangeTracker>,
    session: &agent_changes::SessionKey,
    cx: &mut gpui::AsyncApp,
) -> Result<(), String> {
    let result = async {
        if capture.request.session_id != session.session_id.as_ref()
            || capture.request.provider != session.provider
        {
            return Err("Baseline session does not match request".to_string());
        }
        for path in capture_paths(&capture.request)? {
            let source = tracker
                .update(cx, |tracker, cx| {
                    tracker.capture_baseline(session, path, cx)
                })
                .await
                .map_err(|error| error.to_string())?;
            if source == agent_changes::BaselineSource::Unavailable {
                return Err("Baseline unavailable".to_string());
            }
        }
        Ok(())
    }
    .await;
    capture
        .respond(result)
        .map_err(|_| "Baseline requester closed".to_string())
}

pub fn run_baseline_bridge(
    mut captures: futures::channel::mpsc::UnboundedReceiver<BaselineCapture>,
    tracker: gpui::Entity<agent_changes::AgentChangeTracker>,
    resolve_session: impl Fn(&agent_spi::PermissionRequest) -> Option<agent_changes::SessionKey>
    + 'static,
    cx: &gpui::App,
) -> gpui::Task<()> {
    use futures::StreamExt as _;
    cx.spawn(async move |cx| {
        while let Some(capture) = captures.next().await {
            let Some(session) = resolve_session(&capture.request) else {
                if capture
                    .respond(Err("Unknown baseline session".to_string()))
                    .is_err()
                {
                    log::error!("Baseline requester closed");
                }
                continue;
            };
            if let Err(error) = capture_with_tracker(capture, &tracker, &session, cx).await {
                log::error!("Permission baseline bridge failed: {error}");
            }
        }
    })
}
