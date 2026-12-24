use std::{
    collections::{HashMap, HashSet},
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

use parking_lot::RwLock;

use crate::build_code;

/// Directories whose contents Git, Cargo, editors or agents run or take configuration from.
const PROTECTED_DIRECTORIES: &[(&str, ProtectedPath)] = &[
    (".git", ProtectedPath::Git),
    (".cargo", ProtectedPath::Build),
    (".moon", ProtectedPath::AgentSettings),
    (".zed", ProtectedPath::AgentSettings),
    (".vscode", ProtectedPath::AgentSettings),
    (".claude", ProtectedPath::AgentSettings),
    (".codex", ProtectedPath::AgentSettings),
    (".opencode", ProtectedPath::AgentSettings),
    (".husky", ProtectedPath::Automation),
    (".githooks", ProtectedPath::Automation),
    (".github/workflows", ProtectedPath::Automation),
    (".github/actions", ProtectedPath::Automation),
];

/// Files that count in any directory. A `*` at the end stands for any ending.
const PROTECTED_FILES: &[(&str, ProtectedPath)] = &[
    ("build.rs", ProtectedPath::Build),
    // A manifest can name any file as the build script, or pull in a crate that has one.
    ("Cargo.toml", ProtectedPath::Build),
    ("rust-toolchain", ProtectedPath::Build),
    ("rust-toolchain.toml", ProtectedPath::Build),
    ("package.json", ProtectedPath::Build),
    ("Makefile", ProtectedPath::Build),
    ("GNUmakefile", ProtectedPath::Build),
    ("justfile", ProtectedPath::Build),
    (".justfile", ProtectedPath::Build),
    // Editors run these as soon as a file is open.
    ("eslint.config.*", ProtectedPath::Build),
    (".eslintrc.*", ProtectedPath::Build),
    (".gitattributes", ProtectedPath::Git),
    (".gitmodules", ProtectedPath::Git),
    (".pre-commit-config.yaml", ProtectedPath::Automation),
    (".pre-commit-config.yml", ProtectedPath::Automation),
    ("lefthook.yml", ProtectedPath::Automation),
    ("lefthook.yaml", ProtectedPath::Automation),
    (".gitlab-ci.yml", ProtectedPath::Automation),
    (".envrc", ProtectedPath::Build),
    (".mcp.json", ProtectedPath::AgentSettings),
    ("opencode.json", ProtectedPath::AgentSettings),
];

/// Why an edit always asks, even in a mode that allows edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectedPath {
    Build,
    Git,
    /// Git hooks, CI, or a script that one of them runs.
    Automation,
    AgentSettings,
    /// The person locked this test, so that an agent cannot change what counts as right.
    LockedTest,
}

/// Tests the person locked, by project root, as folded paths relative to it.
static LOCKED_TESTS: LazyLock<RwLock<HashMap<PathBuf, HashSet<PathBuf>>>> =
    LazyLock::new(RwLock::default);

/// Replaces the locked tests of the project at `root`, a real path. `tests` are relative to it.
pub fn set_locked_tests<'a>(root: &Path, tests: impl IntoIterator<Item = &'a Path>) {
    let tests: HashSet<PathBuf> = tests.into_iter().map(folded).collect();
    let mut locked = LOCKED_TESTS.write();
    if tests.is_empty() {
        locked.remove(root);
    } else {
        locked.insert(root.to_path_buf(), tests);
    }
}

fn is_locked_test(root: &Path, relative: &Path) -> bool {
    LOCKED_TESTS
        .read()
        .get(root)
        .is_some_and(|tests| tests.contains(relative))
}

/// Classifies a resolved path inside the project by its name and by what the project's own
/// manifests, hooks and workflows run. Reads files, so call it off the main thread.
pub fn classify_path(root: &Path, path: &Path) -> Option<ProtectedPath> {
    classify_name(root, path)
        .or_else(|| is_build_output(root, path).then_some(ProtectedPath::Build))
        .or_else(|| build_code::classify(root, path))
}

/// The part of [`classify_path`] that needs no files.
pub fn classify_name(root: &Path, path: &Path) -> Option<ProtectedPath> {
    let relative = folded(path.strip_prefix(root).ok()?);
    if is_locked_test(root, &relative) {
        return Some(ProtectedPath::LockedTest);
    }
    let names = relative
        .components()
        .map(|component| component.as_os_str().to_string_lossy())
        .collect::<Vec<_>>();
    let is_inside = |directory: &str| {
        let directory = directory.split('/').collect::<Vec<_>>();
        names
            .windows(directory.len())
            .any(|names| names == directory)
    };
    let is_named = |pattern: &str| {
        let pattern = pattern.to_lowercase();
        names
            .last()
            .is_some_and(|name| match pattern.strip_suffix('*') {
                Some(start) => name.starts_with(start),
                None => *name == pattern,
            })
    };
    PROTECTED_DIRECTORIES
        .iter()
        .find(|(directory, _)| is_inside(directory))
        .or_else(|| PROTECTED_FILES.iter().find(|(file, _)| is_named(file)))
        .map(|(_, reason)| *reason)
}

/// The protected names directly under `root`, whether or not they exist yet.
pub fn protected_entries(root: &Path) -> Vec<PathBuf> {
    protected_names()
        .filter(|name| !name.ends_with('*'))
        .map(|name| root.join(name))
        .collect()
}

/// The names and patterns that always ask, for people to read.
pub fn protected_names() -> impl Iterator<Item = &'static str> {
    PROTECTED_DIRECTORIES
        .iter()
        .chain(PROTECTED_FILES)
        .map(|(name, _)| *name)
}

/// Makes names equal when the least strict filesystem treats them as equal. macOS opens
/// `BUILD.RS` and `build.rſ` as `build.rs`, and HFS+ also ignores characters that take no space.
pub(crate) fn fold(name: &str) -> String {
    name.chars()
        .filter(|character| {
            !matches!(
                character,
                '\u{200c}'..='\u{200f}'
                    | '\u{202a}'..='\u{202e}'
                    | '\u{206a}'..='\u{206f}'
                    | '\u{feff}'
            )
        })
        // Going through upper case also folds what `to_lowercase` leaves alone, such as a long s
        // or a ligature.
        .flat_map(char::to_uppercase)
        .flat_map(char::to_lowercase)
        .collect()
}

pub(crate) fn folded(path: &Path) -> PathBuf {
    path.components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(fold(&name.to_string_lossy())),
            _ => None,
        })
        .collect()
}

/// Cargo runs programs and reads linker arguments from here on the next build.
fn is_build_output(root: &Path, path: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .take_while(|directory| directory.starts_with(root) && *directory != root)
        .any(|directory| {
            directory
                .file_name()
                .is_some_and(|name| fold(&name.to_string_lossy()) == "target")
                && directory
                    .parent()
                    .is_some_and(|parent| parent.join("Cargo.toml").is_file())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_paths_other_tools_execute() {
        let root = Path::new("/project");
        for (path, expected) in [
            ("build.rs", Some(ProtectedPath::Build)),
            ("crates/a/build.rs", Some(ProtectedPath::Build)),
            ("BUILD.RS", Some(ProtectedPath::Build)),
            ("crates/a/Cargo.toml", Some(ProtectedPath::Build)),
            (".cargo/config.toml", Some(ProtectedPath::Build)),
            ("crates/a/.cargo/config", Some(ProtectedPath::Build)),
            ("rust-toolchain.toml", Some(ProtectedPath::Build)),
            (".git/config", Some(ProtectedPath::Git)),
            (".git/hooks/pre-commit", Some(ProtectedPath::Git)),
            ("vendored/.git", Some(ProtectedPath::Git)),
            (".moon/settings.json", Some(ProtectedPath::AgentSettings)),
            ("build.r\u{17f}", Some(ProtectedPath::Build)),
            ("opencode.j\u{17f}on", Some(ProtectedPath::AgentSettings)),
            (".g\u{200c}it/config", Some(ProtectedPath::Git)),
            ("web/package.json", Some(ProtectedPath::Build)),
            ("eslint.config.mjs", Some(ProtectedPath::Build)),
            ("makefile", Some(ProtectedPath::Build)),
            (".husky/pre-commit", Some(ProtectedPath::Automation)),
            (".github/workflows/ci.yml", Some(ProtectedPath::Automation)),
            (".pre-commit-config.yaml", Some(ProtectedPath::Automation)),
            ("workflows/ci.yml", None),
            ("src/straße.rs", None),
            ("src/lib.rs", None),
            ("src/build.rs.txt", None),
            (".github/README.md", None),
            ("docs/cargo.md", None),
        ] {
            assert_eq!(classify_path(root, &root.join(path)), expected, "{path}");
        }
    }

    #[test]
    fn a_locked_test_is_protected_until_it_is_unlocked() {
        let root = Path::new("/locked-tests");
        let test = Path::new("tests/retry.rs");
        set_locked_tests(root, [test]);
        for path in ["tests/retry.rs", "Tests/Retry.rs"] {
            assert_eq!(
                classify_path(root, &root.join(path)),
                Some(ProtectedPath::LockedTest),
                "{path}"
            );
        }
        assert_eq!(classify_path(root, &root.join("tests/other.rs")), None);
        assert_eq!(
            classify_name(Path::new("/other"), &Path::new("/other").join(test)),
            None
        );
        set_locked_tests(root, []);
        assert_eq!(classify_path(root, &root.join(test)), None);
    }

    #[test]
    fn protects_a_build_script_the_manifest_renames() {
        let project = tempfile::tempdir().expect("project");
        let root = project.path().canonicalize().expect("root");
        std::fs::create_dir(root.join("scripts")).expect("directory");
        std::fs::write(root.join("scripts/generate.rs"), "").expect("script");
        std::fs::write(root.join("scripts/other.rs"), "").expect("other");
        std::fs::write(
            root.join("Cargo.toml"),
            "[package]\nname = \"a\"\nbuild = \"scripts/generate.rs\"\n",
        )
        .expect("manifest");
        assert_eq!(
            classify_path(&root, &root.join("scripts/generate.rs")),
            Some(ProtectedPath::Build)
        );
        assert_eq!(classify_path(&root, &root.join("scripts/other.rs")), None);
    }

    struct Project(tempfile::TempDir);

    impl Project {
        fn new(files: &[(&str, &str)]) -> Self {
            let project = Self(tempfile::tempdir().expect("project"));
            for (path, contents) in files {
                project.write(path, contents);
            }
            project
        }

        fn root(&self) -> PathBuf {
            self.0.path().canonicalize().expect("root")
        }

        fn write(&self, path: &str, contents: &str) {
            let path = self.0.path().join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
            std::fs::write(path, contents).expect("file");
        }

        fn assert(&self, expected: Option<ProtectedPath>, paths: &[&str]) {
            let root = self.root();
            for path in paths {
                assert_eq!(classify_path(&root, &root.join(path)), expected, "{path}");
            }
        }
    }

    #[test]
    fn protects_crates_that_run_while_cargo_builds() {
        let project = Project::new(&[
            (
                "Cargo.toml",
                r#"
[workspace]
members = ["crates/*"]
[workspace.dependencies]
shared = { path = "crates/shared" }
[patch.crates-io]
serde = { path = "vendor/serde" }
"#,
            ),
            (
                "crates/app/Cargo.toml",
                r#"
[package]
name = "app"
[dependencies]
macros = { path = "../macros" }
plain = { path = "../plain" }
[build-dependencies]
shared.workspace = true
serde = "1"
[target.'cfg(unix)'.build-dependencies]
platform = { path = "../platform" }
[dev-dependencies]
fixtures = { path = "../fixtures" }
"#,
            ),
            (
                "crates/macros/Cargo.toml",
                r#"
[package]
name = "macros"
[lib]
proc-macro = true
[dependencies]
helper = { path = "../helper" }
"#,
            ),
            ("crates/shared/Cargo.toml", "[package]\nname = \"shared\"\n"),
            ("crates/helper/Cargo.toml", "[package]\nname = \"helper\"\n"),
            (
                "crates/platform/Cargo.toml",
                "[package]\nname = \"platform\"\n",
            ),
            ("crates/plain/Cargo.toml", "[package]\nname = \"plain\"\n"),
            (
                "crates/fixtures/Cargo.toml",
                "[package]\nname = \"fixtures\"\n",
            ),
            ("vendor/serde/Cargo.toml", "[package]\nname = \"serde\"\n"),
        ]);
        project.assert(
            Some(ProtectedPath::Build),
            &[
                "crates/macros/src/lib.rs",
                "crates/macros/src/not_yet_a_module.rs",
                "crates/shared/src/lib.rs",
                "crates/helper/src/deep/module.rs",
                "crates/platform/src/lib.rs",
                "vendor/serde/src/lib.rs",
            ],
        );
        project.assert(
            None,
            &[
                "crates/app/src/main.rs",
                "crates/plain/src/lib.rs",
                "crates/fixtures/src/lib.rs",
                "crates/macros/tests/expand.rs",
                "crates/macros/README.md",
            ],
        );
    }

    #[test]
    fn protects_what_a_build_script_is_made_of() {
        let project = Project::new(&[
            (
                "app/Cargo.toml",
                "[package]\nname = \"app\"\nbuild = \"../common/gen.rs\"\n",
            ),
            (
                "common/gen.rs",
                r#"
mod parse;
#[path = "../shared/tables.rs"]
pub(crate) mod tables;
cfg_if! { if #[cfg(unix)] { mod unix; } }
mod outer { mod inner; }
// mod commented;
const TEXT: &str = "mod quoted;";
include!("consts.in");
include!(concat!(env!("CARGO_MANIFEST_DIR"), "/data/more.rs"));
include!(concat!(env!("OUT_DIR"), "/generated.rs"));
fn main() {}
"#,
            ),
            ("shared/tables.rs", "mod nested;"),
        ]);
        project.assert(
            Some(ProtectedPath::Build),
            &[
                "common/gen.rs",
                "common/parse.rs",
                "common/parse/mod.rs",
                "common/unix.rs",
                "common/outer/inner.rs",
                "common/consts.in",
                "shared/tables.rs",
                "shared/nested.rs",
                "app/data/more.rs",
            ],
        );
        project.assert(
            None,
            &[
                "app/src/main.rs",
                "common/other.rs",
                "common/commented.rs",
                "common/quoted.rs",
                "common/generated.rs",
            ],
        );
    }

    #[test]
    fn protects_scripts_that_hooks_and_workflows_run() {
        let project = Project::new(&[
            (
                ".husky/pre-commit",
                "#!/bin/sh\n. \"$(dirname \"$0\")/../tools/hook\"\n",
            ),
            (
                ".github/workflows/ci.yml",
                r#"
on:
  push:
    paths: [src/lib.rs, docs/guide.md]
jobs:
  check:
    steps:
      - run: ./script/check --all
      - run: python3 ${ROOT}/tools/later.py
"#,
            ),
            ("tools/hook", "#!/bin/sh\n"),
            ("script/check", "#!/bin/sh\nsource script/lib/common.sh\n"),
            ("script/lib/common.sh", "true\n"),
            ("script/unused.sh", "true\n"),
            ("src/lib.rs", ""),
            ("docs/guide.md", ""),
        ]);
        project.assert(
            Some(ProtectedPath::Automation),
            &[
                "tools/hook",
                "script/check",
                "script/lib/common.sh",
                // The workflow already runs it, so creating it is enough.
                "tools/later.py",
            ],
        );
        project.assert(None, &["src/lib.rs", "docs/guide.md", "script/unused.sh"]);
    }

    #[test]
    fn build_output_of_the_project_is_protected() {
        let project = Project::new(&[("Cargo.toml", ""), ("notes/target/file", "")]);
        project.assert(
            Some(ProtectedPath::Build),
            &["target/debug/build/a-1/output"],
        );
        project.assert(None, &["notes/target/file", "src/target.rs", "target"]);
    }

    #[test]
    fn later_changes_to_the_project_are_noticed() {
        let project = Project::new(&[("a/Cargo.toml", "[package]\nname = \"a\"\n")]);
        project.assert(None, &["a/src/lib.rs", "b/src/lib.rs", "b/helper.rs"]);
        project.write(
            "b/Cargo.toml",
            "[package]\nname = \"b\"\n[lib]\nproc-macro = true\n",
        );
        project.assert(Some(ProtectedPath::Build), &["b/src/lib.rs"]);
        project.write("b/Cargo.toml", "[package]\nname = \"b\"\n");
        project.assert(None, &["b/src/lib.rs", "b/helper.rs"]);
        project.write("b/build.rs", "mod helper;");
        project.assert(Some(ProtectedPath::Build), &["b/helper.rs"]);
        std::fs::remove_dir_all(project.root().join("b")).expect("remove");
        project.assert(None, &["b/helper.rs"]);
    }

    /// `cargo test -p agent_sandbox -- --ignored --nocapture this_repository`
    #[test]
    #[ignore = "measures this repository"]
    fn this_repository_is_scanned_quickly() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .expect("root");
        for _ in 0..3 {
            let started = std::time::Instant::now();
            classify_path(&root, &root.join("crates/gpui/src/gpui.rs"));
            println!("{:?}", started.elapsed());
        }
    }
}
