
#[cfg(test)]
mod eval_check {
    use super::{AgentMode, CommandPattern, PermissionDecision, PermissionKind, decision_without_gate};

    #[test]
    fn nothing_is_allowed_without_a_gate() {
        assert_eq!(AgentMode::default(), AgentMode::Edit);
        assert_eq!(serde_json::to_string(&AgentMode::Ask).unwrap(), "\"ask\"");
        let text = String::new;
        for (kind, explained) in [
            (PermissionKind::Exec { command: "ls".into(), argv: None }, true),
            (PermissionKind::Edit { paths: vec!["a.rs".into()] }, true),
            (PermissionKind::Network { host: text() }, true),
            (PermissionKind::Mcp { server: text(), tool: text() }, true),
            (PermissionKind::Question { prompt: text() }, false),
            (PermissionKind::Other { title: text(), detail: text() }, false),
        ] {
            let decision = decision_without_gate(&kind);
            assert!(!decision.allows());
            let PermissionDecision::Deny { reason } = decision else {
                panic!("{kind:?} is not denied");
            };
            assert_eq!(reason.is_some_and(|reason| !reason.is_empty()), explained);
        }
        let pattern = CommandPattern { argv_prefix: vec!["ls".into()] };
        assert!(PermissionDecision::AllowOnce.allows());
        assert!(PermissionDecision::AllowAlways(pattern).allows());
        assert!(!PermissionDecision::Cancelled.allows());
    }
}
