use std::path::Path;

use gpui::TestAppContext;
use language::rust_lang;
use project::{FakeFs, Fs as _};
use serde_json::json;

use super::*;

const PATHS: &str = "\
use std::fmt;

struct Path {
    inner: String,
}

/// Shows the path.
impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.inner)
    }
}

impl fmt::Debug for Path {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(\"debug\")
    }
}

#[cfg(unix)]
fn separator() -> char { '/' }
#[cfg(windows)]
fn separator() -> char { '\\\\' }
";

async fn test_project(cx: &mut TestAppContext) -> (Arc<FakeFs>, Entity<Project>) {
    cx.update(|cx| {
        let store = settings::SettingsStore::test(cx);
        cx.set_global(store);
    });
    let filesystem = FakeFs::new(cx.executor());
    filesystem
        .insert_tree(
            "/project",
            json!({"src": {"path.rs": PATHS}, "notes.txt": "plain\n", ".git": {"config": "secret"}}),
        )
        .await;
    filesystem
        .insert_tree("/outside", json!({"secret.rs": "fn secret() {}\n"}))
        .await;
    let project = Project::test(filesystem.clone(), [Path::new("/project")], cx).await;
    project.read_with(cx, |project, _| project.languages().add(rust_lang()));
    (filesystem, project)
}

fn at(line: u32, text: &str) -> ExpectedLine {
    ExpectedLine {
        line,
        text: text.into(),
        cut: false,
    }
}

#[gpui::test]
async fn methods_of_different_impls_have_different_names(cx: &mut TestAppContext) {
    let (_, project) = test_project(cx).await;
    let session = cx.update(|cx| SymbolSession::new(&project, cx));
    let found = session
        .resolver()
        .enclosing(
            "/project".into(),
            "src/path.rs".into(),
            vec![
                at(10, "        f.write_str(&self.inner)"),
                at(16, "        f.write_str(\"debug\")"),
                at(4, "    inner: String,"),
                at(1, "use std::fmt;"),
                at(16, "        text that moved"),
                at(900, ""),
            ],
        )
        .await
        .expect("lookup");
    let names = found
        .iter()
        .map(|body| body.as_ref().map(|body| body.symbol.name.as_str()))
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            Some("impl fmt::Display for Path::fmt"),
            Some("impl fmt::Debug for Path::fmt"),
            Some("Path"),
            None,
            None,
            None,
        ]
    );
    let display = found[0].as_ref().expect("method");
    assert_eq!(
        (display.symbol.start_line, display.symbol.end_line),
        (9, 11)
    );
    assert_eq!(display.lines.len(), 3);
}

#[gpui::test]
async fn bodies_are_found_by_name_and_follow_unsaved_edits(cx: &mut TestAppContext) {
    let (_, project) = test_project(cx).await;
    let session = cx.update(|cx| SymbolSession::new(&project, cx));
    let body = |name: &str| {
        session
            .resolver()
            .body("/project".into(), "src/path.rs".into(), name.into())
    };
    let block = body("impl fmt::Display for Path").await.expect("impl");
    assert_eq!(
        block.symbol.start_line, 7,
        "doc comments belong to the symbol"
    );
    let ambiguous = body("fmt").await.expect_err("two methods").to_string();
    assert!(
        ambiguous.contains("impl fmt::Debug for Path::fmt"),
        "{ambiguous}"
    );
    assert!(body("missing").await.is_err());
    let second = body("separator#2").await.expect("second definition");
    assert!(second.lines.concat().contains("windows"));

    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer("/project/src/path.rs", cx)
        })
        .await
        .expect("buffer");
    buffer.update(cx, |buffer, cx| {
        buffer.edit([(0..0, "fn added() {}\n")], None, cx)
    });
    assert_eq!(
        body("added").await.expect("unsaved symbol").lines,
        ["fn added() {}"]
    );
}

#[gpui::test]
async fn paths_outside_the_project_and_git_metadata_are_refused(cx: &mut TestAppContext) {
    let (filesystem, project) = test_project(cx).await;
    filesystem
        .create_symlink("/project/link.rs".as_ref(), "/outside/secret.rs".into())
        .await
        .expect("symlink");
    filesystem
        .create_symlink("/project/folder".as_ref(), "/outside".into())
        .await
        .expect("symlink");
    cx.executor().run_until_parked();
    let session = cx.update(|cx| SymbolSession::new(&project, cx));
    for path in [
        "../outside/secret.rs",
        "/outside/secret.rs",
        "link.rs",
        "folder/secret.rs",
        "folder/new.rs",
        ".git/config",
        ".GIT/config",
        "",
        "missing.rs",
    ] {
        let result = session
            .resolver()
            .body("/project".into(), path.into(), "secret".into())
            .await;
        assert!(result.is_err(), "{path}");
    }
}

#[gpui::test]
async fn a_file_lists_its_symbols_with_kinds_and_positions(cx: &mut TestAppContext) {
    let (_, project) = test_project(cx).await;
    let path = Path::new("/project/src/path.rs");
    let buffer = project
        .update(cx, |project, cx| project.open_local_buffer(path, cx))
        .await
        .expect("buffer");
    let symbols = file_symbols(&project, &buffer, path, &mut cx.to_async())
        .await
        .expect("symbols");
    let listed = symbols
        .iter()
        .map(|symbol| (symbol.name.as_str(), symbol.kind, symbol.start_line))
        .collect::<Vec<_>>();
    assert_eq!(
        listed,
        [
            ("Path", Some("struct"), 3),
            ("impl fmt::Display for Path", Some("impl"), 7),
            ("impl fmt::Display for Path::fmt", Some("fn"), 9),
            ("impl fmt::Debug for Path", Some("impl"), 14),
            ("impl fmt::Debug for Path::fmt", Some("fn"), 15),
            ("separator", Some("fn"), 20),
            ("separator#2", Some("fn"), 22),
        ]
    );
    assert_eq!(symbols[0].position, Point::new(2, 7));
    assert_eq!(symbols[2].position, Point::new(8, 7));
}
