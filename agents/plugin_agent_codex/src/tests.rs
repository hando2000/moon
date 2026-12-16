use super::*;

#[test]
fn chatgpt_app_bundles_are_searched_on_mac_and_linux() {
    let paths = chatgpt_app_codex_paths(Some(PathBuf::from("/home/me")));
    if cfg!(target_os = "macos") {
        assert_eq!(
            paths,
            [
                PathBuf::from("/Applications/ChatGPT.app/Contents/Resources/codex"),
                PathBuf::from("/home/me/Applications/ChatGPT.app/Contents/Resources/codex"),
            ]
        );
    } else if cfg!(target_os = "linux") {
        assert_eq!(paths, [PathBuf::from("/usr/lib/chatgpt/resources/codex")]);
    } else {
        assert!(paths.is_empty());
    }
}

#[test]
fn computer_use_app_approval_maps_to_mcp_permission_without_persist() {
    let params = json!({
        "threadId": "t",
        "turnId": "u",
        "serverName": "cua_repl",
        "mode": "form",
        "message": "Allow Computer Use to use \"Google Chrome\"?",
        "requestedSchema": { "type": "object", "properties": {} },
        "_meta": {
            "codex_approval_kind": "mcp_tool_call",
            "connector_name": "Computer Use",
            "persist": ["session", "always"],
        },
    });
    let request = elicitation_permission_request(
        &json!(9),
        &params,
        "sess-1",
        std::path::Path::new("/work"),
    )
    .expect("a confirmation");
    assert_eq!(request.request_id, "9");
    assert_eq!(request.session_id, "sess-1");
    assert_eq!(request.provider, CODEX_PROFILE_ID);
    assert!(matches!(
        request.kind,
        PermissionKind::Mcp { ref server, ref tool }
            if server == "Computer Use" && tool == "Allow Computer Use to use \"Google Chrome\"?"
    ));
}

#[test]
fn elicitations_the_chat_cannot_show_are_not_asked() {
    let form = json!({
        "mode": "form",
        "message": "Pick a project",
        "requestedSchema": { "type": "object", "properties": { "name": { "type": "string" } } },
    });
    assert!(
        elicitation_permission_request(&json!(1), &form, "s", std::path::Path::new("/w")).is_none()
    );
    let link = json!({ "mode": "url", "message": "Sign in", "url": "https://example.com", "elicitationId": "e" });
    assert!(
        elicitation_permission_request(&json!(2), &link, "s", std::path::Path::new("/w")).is_none()
    );
    let plain = json!({ "mode": "form", "message": "Continue?", "requestedSchema": { "type": "object", "properties": {} } });
    let request =
        elicitation_permission_request(&json!(3), &plain, "s", std::path::Path::new("/w"))
            .expect("a confirmation");
    assert!(matches!(
        request.kind,
        PermissionKind::Mcp { ref server, ref tool } if server == "Codex" && tool == "Continue?"
    ));
}

#[test]
fn permission_requests_describe_what_is_asked() {
    let combined = permissions_approval_request(
        &json!(10),
        &json!({
            "permissions": {
                "network": { "enabled": true },
                "fileSystem": { "write": ["/tmp/out"] },
            },
            "reason": "Needs to download a file",
        }),
        "sess-1",
        std::path::Path::new("/work"),
    );
    assert!(matches!(
        combined.kind,
        PermissionKind::Other { ref detail, .. }
            if detail.contains("network access")
                && detail.contains("/tmp/out")
                && detail.contains("Needs to download a file")
    ));

    let write_only = permissions_approval_request(
        &json!(11),
        &json!({
            "permissions": {
                "fileSystem": { "write": ["/work/a.rs"] },
            },
        }),
        "sess-1",
        std::path::Path::new("/work"),
    );
    assert!(matches!(
        write_only.kind,
        PermissionKind::Edit { ref paths } if paths == &[PathBuf::from("/work/a.rs")]
    ));
}

#[test]
fn permission_modes_pick_the_sandbox() {
    assert_eq!(
        permission_sandbox(PermissionMode::ReadOnly),
        agent_harness::SandboxLevel::ReadOnly
    );
    assert_eq!(
        permission_sandbox(PermissionMode::Auto),
        agent_harness::SandboxLevel::WorkspaceWrite
    );
    assert_eq!(
        permission_sandbox(PermissionMode::ApproveForMe),
        agent_harness::SandboxLevel::WorkspaceWrite
    );
    assert_eq!(
        permission_sandbox(PermissionMode::FullAccess),
        agent_harness::SandboxLevel::DangerFullAccess
    );
    assert_eq!(
        PermissionMode::AcceptEdits.for_choices(PERMISSION_CHOICES),
        PermissionMode::Auto
    );
}
use serde_json::json;

#[test]
fn current_schema_and_legacy_visibility_are_compatible() {
    let page = json!({"data":[{"model":"current", "hidden":false, "isDefault":true,
        "description":"Current model", "upgrade":"next", "upgradeInfo":{"retirementAt":"2026-12-01"},
        "availabilityNux":{"message":"Available"}, "serviceTiers":["default","fast"],
        "defaultServiceTier":"default", "inputModalities":["text","image"]}], "nextCursor":"next-page"});
    let (models, next) = parse_model_list_page(&page);
    assert_eq!(
        models[0].0.description.as_deref(),
        Some("Current model (upgrade: next)")
    );
    assert!(models[0].1);
    assert_eq!(next.as_deref(), Some("next-page"));
    assert!(!legacy_model_page(&page));
    assert!(legacy_model_page(&json!({"data":[{"model":"old"}]})));
    assert!(!legacy_model_page(&json!({"data":[]})));
}

#[test]
fn model_page_skips_hidden_and_unknown_efforts() {
    let page = json!({
        "data": [
            {
                "id": "hidden",
                "model": "hidden",
                "displayName": "Hidden",
                "hidden": true,
                "supportedReasoningEfforts": [{ "reasoningEffort": "high" }]
            },
            {
                "id": "gpt-6-astra",
                "model": "gpt-6-astra",
                "displayName": "GPT-6-Astra",
                "description": "  Most capable  ",
                "hidden": false,
                "supportedReasoningEfforts": [
                    { "reasoningEffort": "high" },
                    { "reasoningEffort": "future" }
                ],
                "serviceTiers": [{ "id": "priority", "name": "Fast" }],
                "additionalSpeedTiers": ["fast"],
                "defaultServiceTier": null,
                "isDefault": true
            }
        ],
        "nextCursor": "next"
    });
    let (models, cursor) = parse_model_list_page(&page);
    assert_eq!(cursor.as_deref(), Some("next"));
    assert_eq!(models.len(), 1);
    let (astra, is_default) = &models[0];
    assert_eq!(astra.id, "gpt-6-astra");
    assert_eq!(astra.description.as_deref(), Some("Most capable"));
    assert_eq!(astra.reasoning_levels, vec![ReasoningLevel::High]);
    assert!(*is_default);
    assert_eq!(astra.options[0].choices.len(), 2);
    assert_eq!(astra.options[0].choices[1].id, "fast");
}

#[test]
fn approval_requests_map_to_permission_kinds() {
    let exec = approval_permission_request(
        &json!(101),
        "item/commandExecution/requestApproval",
        &json!({"itemId": "c1", "command": "rm -rf /tmp/x"}),
        "sess-1",
        std::path::Path::new("/work"),
    );
    assert_eq!(exec.tool_use_id.as_deref(), Some("c1"));
    assert!(matches!(
        exec.kind,
        PermissionKind::Exec { ref command, argv: None } if command == "rm -rf /tmp/x"
    ));

    let edit = approval_permission_request(
        &json!(102),
        "item/fileChange/requestApproval",
        &json!({"itemId": "f1", "changes": [{"path": "/a.rs"}, {"path": "/b.rs"}]}),
        "sess-1",
        std::path::Path::new("/work"),
    );
    assert_eq!(edit.tool_use_id.as_deref(), Some("f1"));
    assert!(matches!(
        edit.kind,
        PermissionKind::Edit { ref paths }
            if paths == &[PathBuf::from("/a.rs"), PathBuf::from("/b.rs")]
    ));

    let argv_exec = approval_permission_request(
        &json!(103),
        "item/commandExecution/requestApproval",
        &json!({"command": ["git", "push", "--force"]}),
        "sess-1",
        std::path::Path::new("/work"),
    );
    assert!(matches!(
        argv_exec.kind,
        PermissionKind::Exec { ref command, ref argv }
            if command == "git push --force"
                && argv.as_deref() == Some(&["git".to_string(), "push".to_string(), "--force".to_string()][..])
    ));
}

#[test]
fn turn_router_never_revives_completed_turns() {
    let mut r = TurnRouter::default();
    r.note_completed("t-1");
    r.adopt_started("t-1".into());
    assert_eq!(r.active, None);
    r.note_started("t-1".into());
    assert_eq!(r.active, None);

    r.note_started("t-2".into());
    assert_eq!(r.active.as_deref(), Some("t-2"));
    r.note_started("t-3".into());
    assert_eq!(r.active.as_deref(), Some("t-3"));
    assert!(r.is_completed("t-2"));
}

#[test]
fn prompt_input_puts_text_first_and_dedupes_skills() {
    let skill = SkillRef {
        name: "review".into(),
        path: "/repo/SKILL.md".into(),
    };
    let input = prompt_input("look", &["/tmp/a.png".into()], &[skill.clone(), skill]);
    assert_eq!(
        input,
        json!([
            {"type": "text", "text": "look"},
            {"type": "skill", "name": "review", "path": "/repo/SKILL.md"},
            {"type": "localImage", "path": "/tmp/a.png"},
        ])
    );
}
