use std::path::{Component, Path, PathBuf};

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
];

const PROTECTED_FILES: &[(&str, ProtectedPath)] = &[
    ("build.rs", ProtectedPath::Build),
    // A manifest can name any file as the build script, or pull in a crate that has one.
    ("cargo.toml", ProtectedPath::Build),
    ("rust-toolchain", ProtectedPath::Build),
    ("rust-toolchain.toml", ProtectedPath::Build),
    (".gitattributes", ProtectedPath::Git),
    (".gitmodules", ProtectedPath::Git),
    (".envrc", ProtectedPath::Build),
    (".mcp.json", ProtectedPath::AgentSettings),
    ("opencode.json", ProtectedPath::AgentSettings),
];

/// Why an edit always asks, even in a mode that allows edits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectedPath {
    Build,
    Git,
    AgentSettings,
}

/// Classifies a resolved path inside the project. Names compare without case because the default
/// macOS filesystem opens `BUILD.RS` as `build.rs`.
pub fn classify_path(root: &Path, path: &Path) -> Option<ProtectedPath> {
    let relative = path.strip_prefix(root).ok()?;
    let names = relative
        .components()
        .filter_map(|component| match component {
            Component::Normal(name) => Some(name.to_string_lossy().to_lowercase()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let directory = names.iter().find_map(|name| {
        PROTECTED_DIRECTORIES
            .iter()
            .find(|(protected, _)| name == protected)
    });
    let file = names.last().and_then(|name| {
        PROTECTED_FILES
            .iter()
            .find(|(protected, _)| name == protected)
    });
    directory
        .or(file)
        .map(|(_, reason)| *reason)
        .or_else(|| declared_build_script(root, path).then_some(ProtectedPath::Build))
}

/// The protected names directly under `root`, whether or not they exist yet.
pub fn protected_entries(root: &Path) -> Vec<PathBuf> {
    PROTECTED_DIRECTORIES
        .iter()
        .chain(PROTECTED_FILES)
        .map(|(name, _)| {
            root.join(if *name == "cargo.toml" {
                "Cargo.toml"
            } else {
                *name
            })
        })
        .collect()
}

/// Whether a manifest above `path` already names it as `package.build`.
fn declared_build_script(root: &Path, path: &Path) -> bool {
    path.ancestors()
        .skip(1)
        .take_while(|directory| directory.starts_with(root))
        .any(|directory| {
            let Ok(manifest) = std::fs::read_to_string(directory.join("Cargo.toml")) else {
                return false;
            };
            manifest
                .parse::<toml::Table>()
                .ok()
                .and_then(|manifest| {
                    let script = manifest.get("package")?.get("build")?.as_str()?;
                    directory.join(script).canonicalize().ok()
                })
                .is_some_and(|script| script == path)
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
            ("src/lib.rs", None),
            ("src/build.rs.txt", None),
            (".github/README.md", None),
            ("docs/cargo.md", None),
        ] {
            assert_eq!(classify_path(root, &root.join(path)), expected, "{path}");
        }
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
}
