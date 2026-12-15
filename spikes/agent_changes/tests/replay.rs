//! Rebuild B for Claude Code and Codex transcripts played by a fake agent, then Reject everything
//! and check the workspace is back where it started.

use agent_changes_spike::baseline::{BaselineSource, Turn, Workspace};
use agent_changes_spike::transcript::{self, TranscriptEvent};
use std::collections::BTreeMap;

const LIB_INDEX: &str = "fn a() {}\nfn b() {}\n";
const LIB_DIRTY: &str = "// unsaved note\nfn a() {}\nfn b() {}\n";
const README: &str = "# Moon\n";

fn workspace(in_git: bool) -> Workspace {
    let disk = BTreeMap::from([
        ("/w/src/lib.rs".to_owned(), LIB_DIRTY.to_owned()),
        ("/w/README.md".to_owned(), README.to_owned()),
    ]);
    let git_index = in_git.then(|| {
        BTreeMap::from([
            ("/w/src/lib.rs".to_owned(), LIB_INDEX.to_owned()),
            ("/w/README.md".to_owned(), README.to_owned()),
        ])
    });
    Workspace { disk, git_index }
}

fn play(fixture: &str, workspace: &mut Workspace, shadow_limit: usize) -> Turn {
    let events = transcript::parse(fixture).expect("fixture parses");
    let mut turn = Turn::begin(workspace, shadow_limit);
    for event in &events {
        turn.apply(event, workspace).expect("event applies");
    }
    turn
}

fn source(turn: &Turn, path: &str) -> BaselineSource {
    turn.file(path).expect("file is tracked").source
}

fn baseline<'a>(turn: &'a Turn, path: &str) -> &'a str {
    turn.file(path).expect("file is tracked").review.baseline()
}

#[test]
fn claude_permission_gate_captures_the_dirty_file_before_the_write() {
    let mut workspace = workspace(true);
    let turn = play(
        include_str!("fixtures/claude_gated.jsonl"),
        &mut workspace,
        2 * 1024 * 1024,
    );

    assert_eq!(source(&turn, "/w/src/lib.rs"), BaselineSource::PreWrite);
    assert_eq!(baseline(&turn, "/w/src/lib.rs"), LIB_DIRTY);
    assert_eq!(source(&turn, "/w/src/new.rs"), BaselineSource::PreWrite);
    assert_eq!(baseline(&turn, "/w/src/new.rs"), "");
    // A Bash permission request is not a write gate.
    assert_eq!(turn.files().count(), 2);
}

#[test]
fn codex_patch_approval_gates_every_file_in_the_patch() {
    let mut workspace = workspace(true);
    let turn = play(
        include_str!("fixtures/codex_gated.jsonl"),
        &mut workspace,
        2 * 1024 * 1024,
    );

    assert_eq!(source(&turn, "/w/src/lib.rs"), BaselineSource::PreWrite);
    assert_eq!(baseline(&turn, "/w/src/lib.rs"), LIB_DIRTY);
    assert_eq!(source(&turn, "/w/README.md"), BaselineSource::PreWrite);
    assert_eq!(baseline(&turn, "/w/README.md"), README);
}

#[test]
fn codex_auto_mode_falls_back_to_shadow_and_git_index() {
    let mut workspace = workspace(true);
    let turn = play(
        include_str!("fixtures/codex_auto.jsonl"),
        &mut workspace,
        2 * 1024 * 1024,
    );

    assert_eq!(source(&turn, "/w/src/lib.rs"), BaselineSource::Shadow);
    assert_eq!(baseline(&turn, "/w/src/lib.rs"), LIB_DIRTY);
    assert_eq!(source(&turn, "/w/README.md"), BaselineSource::GitIndex);
    assert_eq!(baseline(&turn, "/w/README.md"), README);
    assert_eq!(source(&turn, "/w/src/new.rs"), BaselineSource::GitIndex);
    assert_eq!(baseline(&turn, "/w/src/new.rs"), "");
}

#[test]
fn reject_all_restores_the_workspace_for_every_fixture() {
    for fixture in [
        include_str!("fixtures/claude_gated.jsonl"),
        include_str!("fixtures/codex_gated.jsonl"),
        include_str!("fixtures/codex_auto.jsonl"),
    ] {
        let mut workspace = workspace(true);
        let before = workspace.disk.clone();
        let mut turn = play(fixture, &mut workspace, 2 * 1024 * 1024);
        turn.reject_all(&mut workspace).expect("reject all");
        for (path, content) in &before {
            assert_eq!(workspace.disk.get(path), Some(content), "{path}");
        }
        // Files the agent created come back empty; G15 must delete them instead.
        for (path, content) in &workspace.disk {
            if !before.contains_key(path) {
                assert_eq!(content, "", "{path}");
            }
        }
    }
}

/// Review G02-1, item 3: a dirty file too large to shadow must not fall back to the git index,
/// where Reject would throw away the person's uncommitted line. Its B is unknown, so Reject is
/// refused instead.
#[test]
fn dirty_file_over_the_shadow_limit_has_no_baseline() {
    let mut workspace = workspace(true);
    let mut turn = play(include_str!("fixtures/codex_auto.jsonl"), &mut workspace, 0);
    assert_eq!(source(&turn, "/w/src/lib.rs"), BaselineSource::Unavailable);
    // README.md is clean, so the index is still a trustworthy B for it.
    assert_eq!(source(&turn, "/w/README.md"), BaselineSource::GitIndex);
    assert!(turn.reject_all(&mut workspace).is_err());
    assert_eq!(
        workspace.disk.get("/w/src/lib.rs").map(String::as_str),
        Some("// unsaved note\nfn a() { 2 }\nfn b() {}\n")
    );
}

/// A person edits a clean file after the turn starts and before the agent's first ungated write.
#[test]
fn human_edit_before_the_first_ungated_write_is_kept() {
    let mut workspace = workspace(true);
    let script = [
        r##"{"fake":"human_edit","path":"/w/README.md","content":"# Moon\nmy note\n"}"##,
        r##"{"fake":"write","path":"/w/README.md","content":"# Moon\nmy note\nagent line\n"}"##,
    ]
    .join("\n");
    let mut turn = play(&script, &mut workspace, 2 * 1024 * 1024);
    assert_eq!(source(&turn, "/w/README.md"), BaselineSource::Shadow);
    turn.reject_all(&mut workspace).expect("reject all");
    assert_eq!(
        workspace.disk.get("/w/README.md").map(String::as_str),
        Some("# Moon\nmy note\n")
    );
}

#[test]
fn outside_git_an_unshadowed_file_has_no_baseline_and_reject_is_refused() {
    let mut workspace = workspace(false);
    let mut turn = play(include_str!("fixtures/codex_auto.jsonl"), &mut workspace, 8);
    assert_eq!(source(&turn, "/w/src/lib.rs"), BaselineSource::Unavailable);
    assert!(turn.reject_all(&mut workspace).is_err());
}

#[test]
fn human_edit_between_agent_writes_survives_reject_all() {
    let mut workspace = workspace(true);
    let script = [
        r#"{"type":"control_request","request_id":"r1","request":{"subtype":"can_use_tool","tool_name":"Edit","input":{"file_path":"/w/src/lib.rs"}}}"#,
        r#"{"fake":"write","path":"/w/src/lib.rs","content":"// unsaved note\nfn a() { 1 }\nfn b() {}\n"}"#,
        r#"{"fake":"human_edit","path":"/w/src/lib.rs","content":"// unsaved note\nfn a() { 1 }\nfn b() {}\n// typed by a person\n"}"#,
        r#"{"fake":"write","path":"/w/src/lib.rs","content":"// unsaved note\nfn a() { 2 }\nfn b() {}\n// typed by a person\n"}"#,
    ]
    .join("\n");
    let mut turn = play(&script, &mut workspace, 2 * 1024 * 1024);
    turn.reject_all(&mut workspace).expect("reject all");
    assert_eq!(
        workspace.disk.get("/w/src/lib.rs").map(String::as_str),
        Some("// unsaved note\nfn a() {}\nfn b() {}\n// typed by a person\n")
    );
}

#[test]
fn parser_ignores_lines_that_are_not_file_writes() {
    let events = transcript::parse(include_str!("fixtures/claude_gated.jsonl")).expect("parses");
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, TranscriptEvent::WriteAnnounced { .. }))
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, TranscriptEvent::WriteGate { .. }))
            .count(),
        2
    );
}
