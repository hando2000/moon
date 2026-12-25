//! Finds out what an agent's changes do by running the project's own check in a copy of the
//! project. Nothing here writes to the project, and nothing here decides on a change.

mod check_output;
mod evidence;
mod project_copy;
mod store;
mod verification;

use std::path::Path;

pub use check_output::{BuildError, CheckReport, CheckStatus, Unrunnable, read_check};
pub use evidence::{ChangePlace, HunkEvidence, TestAuthor, try_without};
pub use project_copy::{FileText, Overlay, ProjectCopy, remove_unused_copies};
pub use store::{CheckSettings, EvidenceStore, LockedTest, database_path};
pub use verification::{
    LockState, RunCheck, Runner, TurnOutcome, TurnToVerify, TurnVerdict, present, sandboxed,
    verify_turn,
};

/// Commands worth offering for a project, the most telling first. Only the person can approve
/// one: a repository must not get to choose what runs (ADR-06).
pub fn suggested_checks(root: &Path) -> Vec<String> {
    let read = |name: &str| std::fs::read_to_string(root.join(name)).unwrap_or_default();
    let mut commands = Vec::new();
    if root.join("Cargo.toml").exists() {
        // Otherwise a test program that already failed hides those after it.
        commands.push("cargo test --no-fail-fast".to_owned());
        commands.push("cargo check --all-targets".to_owned());
    }
    if let Ok(package) = serde_json::from_str::<serde_json::Value>(&read("package.json")) {
        let runner = if root.join("pnpm-lock.yaml").exists() {
            "pnpm"
        } else if root.join("yarn.lock").exists() {
            "yarn"
        } else {
            "npm"
        };
        for script in ["test", "typecheck", "lint", "build"] {
            if package
                .get("scripts")
                .and_then(|scripts| scripts.get(script))
                .is_some()
            {
                commands.push(format!("{runner} run {script}"));
            }
        }
    }
    if root.join("go.mod").exists() {
        commands.push("go test ./...".to_owned());
    }
    if ["pytest.ini", "pyproject.toml", "setup.py", "tox.ini"]
        .iter()
        .any(|name| root.join(name).exists())
    {
        commands.push("python3 -m pytest".to_owned());
    }
    let makefile = read("Makefile");
    for target in ["check", "test"] {
        if makefile
            .lines()
            .any(|line| line.starts_with(&format!("{target}:")))
        {
            commands.push(format!("make {target}"));
        }
    }
    commands
}

/// Files that decide what a check runs, so a turn that changes one may have moved its own
/// goalposts.
pub fn changes_the_check(path: &Path) -> bool {
    const NAMES: &[&str] = &[
        "Cargo.toml",
        "Makefile",
        "GNUmakefile",
        "justfile",
        "package.json",
        "pyproject.toml",
        "pytest.ini",
        "tox.ini",
        "conftest.py",
        "go.mod",
        "clippy.toml",
        "nextest.toml",
        "tsconfig.json",
    ];
    let Some(name) = path.file_name().map(|name| name.to_string_lossy()) else {
        return false;
    };
    NAMES.contains(&name.as_ref())
        || [
            "jest.config.",
            "vitest.config.",
            ".eslintrc",
            "eslint.config.",
        ]
        .iter()
        .any(|start| name.starts_with(start))
}

/// Whether a file holds tests and nothing else, going by the names languages use.
pub fn is_test_file(path: &Path) -> bool {
    let Some(name) = path.file_name().map(|name| name.to_string_lossy()) else {
        return false;
    };
    let Some((stem, _)) = name.rsplit_once('.') else {
        return false;
    };
    let named = stem == "tests"
        || stem == "conftest"
        || stem.starts_with("test_")
        || ["_test", "_tests", ".test", ".spec", "_spec"]
            .iter()
            .any(|end| stem.ends_with(end));
    named
        || path.parent().is_some_and(|parent| {
            parent
                .components()
                .any(|part| part.as_os_str() == "tests" || part.as_os_str() == "__tests__")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checks_are_suggested_from_what_the_project_has() {
        let directory = tempfile::tempdir().expect("directory");
        assert!(suggested_checks(directory.path()).is_empty());
        let write = |name: &str, text: &str| {
            std::fs::write(directory.path().join(name), text).expect("write")
        };
        write("Cargo.toml", "");
        write("Makefile", "check: test\n\tcargo clippy\n");
        write("package.json", r#"{"scripts": {"test": "jest"}}"#);
        assert_eq!(
            suggested_checks(directory.path()),
            [
                "cargo test --no-fail-fast",
                "cargo check --all-targets",
                "npm run test",
                "make check"
            ]
        );
    }

    #[test]
    fn test_files_are_told_by_name() {
        for path in [
            "src/ledger_tests.rs",
            "tests/end_to_end.rs",
            "a/test_client.py",
            "client.test.ts",
            "client_test.go",
            "tests.rs",
        ] {
            assert!(is_test_file(Path::new(path)), "{path}");
        }
        for path in ["src/contest.rs", "src/testing.rs", "attest.py", "tests"] {
            assert!(!is_test_file(Path::new(path)), "{path}");
        }
        assert!(changes_the_check(Path::new("web/package.json")));
        assert!(!changes_the_check(Path::new("src/main.rs")));
    }
}
