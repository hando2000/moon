use std::collections::BTreeMap;

use agent_spi::ExtraDirectory;

use super::*;

fn profile(kind: BuiltInTools) -> RunProfile {
    RunProfile {
        instructions: "rules".into(),
        built_in_tools: kind,
        tool_server: Some(ToolServer {
            name: "moon".into(),
            command: "/bin/moon".into(),
            arguments: vec!["--tools".into()],
            environment: BTreeMap::from([("TOKEN".into(), "t".into())]),
        }),
        extra_directories: vec![
            ExtraDirectory {
                path: "/scratch".into(),
                writable: true,
            },
            ExtraDirectory {
                path: "/docs".into(),
                writable: false,
            },
        ],
        protected_directories: vec!["/repo/.git".into(), "/tree/.git".into()],
        unreadable_paths: vec!["/home/.ssh".into()],
        environment: BTreeMap::from([("RUN".into(), "1".into())]),
        ..RunProfile::default()
    }
}

fn params(profile: &RunProfile, own_servers: &[String]) -> Value {
    thread_params(profile, "/tree", own_servers, &[])
        .expect("parameters")
        .into()
}

#[test]
fn profile_code_sends_the_measured_parameters() {
    let expected = json!({
        "cwd": "/tree",
        "approvalPolicy": "on-request",
        "approvalsReviewer": "user",
        "developerInstructions": "rules",
        "permissions": "moon",
        "config": {
            "permissions": { "moon": {
                "extends": ":workspace",
                "filesystem": {
                    "/scratch": "write",
                    "/docs": "read",
                    "/repo/.git": "read",
                    "/tree/.git": "read",
                    "/home/.ssh": "deny",
                },
                "network": { "enabled": false },
            } },
            "projects": {
                "/repo": { "trust_level": "untrusted" },
                "/tree": { "trust_level": "untrusted" },
            },
            "mcp_servers": {
                "moon": {
                    "command": "/bin/moon",
                    "args": ["--tools"],
                    "env": { "RUN": "1", "TOKEN": "t" },
                    "default_tools_approval_mode": "approve",
                },
                "theirs": { "enabled": false },
            },
            "features": { "apps": false, "plugins": false, "hooks": false },
            "notify": [],
        },
    });
    assert_eq!(
        params(&profile(BuiltInTools::Code), &["theirs".into()]),
        expected
    );
}

#[test]
fn profile_read_kinds_extend_read_only() {
    for (kind, web) in [
        (BuiltInTools::Read, Value::Null),
        (BuiltInTools::ReadAndWeb, "live".into()),
    ] {
        let params = params(&profile(kind), &[]);
        assert_eq!(
            params["config"]["permissions"]["moon"]["extends"],
            ":read-only"
        );
        assert_eq!(params["config"]["web_search"], web);
    }
}

#[test]
fn fr_chat_07_ac1_profile_without_built_in_tools_has_no_folder_or_config() {
    let mut main = profile(BuiltInTools::None);
    main.replaces_system_prompt = true;
    let tool = json!({ "type": "function", "name": "set_thread" });
    let params: Value = thread_params(&main, "/tree", &[], std::slice::from_ref(&tool))
        .expect("parameters")
        .into();
    assert_eq!(
        params,
        json!({
            "approvalPolicy": "on-request",
            "approvalsReviewer": "user",
            "developerInstructions": "rules",
            "baseInstructions": "rules",
            "isolatedDynamicTools": true,
            "environments": [],
            "dynamicTools": [tool],
        })
    );
    main.replaces_system_prompt = false;
    assert!(thread_params(&main, "", &[], &[]).is_err());
}

#[test]
fn profile_that_cannot_be_applied_is_refused() {
    let code = profile(BuiltInTools::Code);
    assert!(thread_params(&code, "", &[], &[]).is_err());
    assert!(thread_params(&code, "/tree", &["moon".into()], &[]).is_err());
    let mut relative = code;
    relative.unreadable_paths = vec!["secrets".into()];
    assert!(thread_params(&relative, "/tree", &[], &[]).is_err());
}

#[test]
fn profile_needs_the_list_of_own_servers() {
    let listed = json!({ "config": { "mcp_servers": { "a": {}, "b": {} } } });
    assert_eq!(own_mcp_servers(&listed).expect("list"), ["a", "b"]);
    assert_eq!(
        own_mcp_servers(&json!({ "config": {} })).expect("none"),
        Vec::<String>::new()
    );
    assert!(own_mcp_servers(&json!({})).is_err());
    assert!(own_mcp_servers(&json!({ "config": { "mcp_servers": 1 } })).is_err());
}

#[test]
fn profile_marks_the_repository_of_a_linked_worktree() {
    let directory = tempfile::tempdir().expect("directory");
    let root = directory.path().canonicalize().expect("path");
    let repository = root.join("repo");
    let worktree = root.join("tree");
    let git_directory = repository.join(".git/worktrees/tree");
    std::fs::create_dir_all(&git_directory).expect("git directory");
    std::fs::create_dir_all(&worktree).expect("worktree");
    std::fs::write(git_directory.join("commondir"), "../..\n").expect("commondir");
    let pointer = format!("gitdir: {}\n", git_directory.display());
    std::fs::write(worktree.join(".git"), pointer).expect("pointer");

    assert_eq!(
        project_roots(&worktree, &[]).expect("roots"),
        [repository.clone(), worktree.clone()]
    );

    let opened = |source: &Path| {
        json!({
            "activePermissionProfile": { "id": "moon" },
            "sandbox": { "networkAccess": false },
            "instructionSources": [source],
        })
    };
    let cwd = worktree.to_str().expect("utf-8");
    let code = profile(BuiltInTools::Code);
    check_opened(&code, cwd, &opened(Path::new("/home/.codex/AGENTS.md"))).expect("own file");
    for folder in [&repository, &worktree] {
        assert!(check_opened(&code, cwd, &opened(&folder.join("AGENTS.md"))).is_err());
    }
}

#[test]
fn profile_thread_must_keep_the_limits() {
    let code = profile(BuiltInTools::Code);
    let good = json!({
        "activePermissionProfile": { "id": "moon" },
        "sandbox": { "networkAccess": false },
        "instructionSources": [],
    });
    check_opened(&code, "/tree", &good).expect("limits kept");
    for (pointer, value) in [
        ("/activePermissionProfile/id", json!(":workspace")),
        ("/sandbox/networkAccess", json!(true)),
        ("/sandbox/networkAccess", Value::Null),
        ("/instructionSources", Value::Null),
    ] {
        let mut bad = good.clone();
        *bad.pointer_mut(pointer).expect("field") = value;
        assert!(check_opened(&code, "/tree", &bad).is_err(), "{pointer}");
    }
    let main = profile(BuiltInTools::None);
    assert!(check_opened(&main, "", &json!({})).is_err());
    check_opened(&main, "", &json!({ "isolatedDynamicTools": true })).expect("isolated");
}

#[test]
fn profile_environment_drops_keys_and_outer_session_marks() {
    for name in [
        "CODEX_SANDBOX",
        "OPENAI_API_KEY",
        "ANTHROPIC_API_KEY",
        "CLAUDECODE",
    ] {
        assert!(is_removed_variable(name), "{name}");
    }
    for name in ["CODEX_HOME", "PATH", "HOME"] {
        assert!(!is_removed_variable(name), "{name}");
    }
}

#[test]
fn profile_moves_name_both_ends() {
    let item = json!({ "changes": [
        { "path": "inside.rs", "kind": { "type": "update", "move_path": "/outside/moved.rs" } },
    ] });
    assert_eq!(
        changed_files(&item, Path::new("/tree")),
        json!([{ "path": "/tree/inside.rs" }, { "path": "/outside/moved.rs" }])
    );
}
