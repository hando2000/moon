//! Finds repositories inside a worktree without asking git, which would run what they configure.

use std::{
    fs::File,
    io::Read as _,
    path::{Path, PathBuf},
    rc::Rc,
};

use anyhow::{Context as _, Result};
use regex::{Regex, RegexBuilder};
use util::paths::PathExt as _;

use super::process::{Place, items, real_path};

/// Submodules of the commit that is checked out, as the last trusted git command saw them. Git
/// looks inside these folders even when they are ignored.
pub(super) const SUBMODULE_RECORD: &str = "moon-studio-submodules";

const LARGEST_IGNORE_FILE: u64 = 1024 * 1024;

pub(super) fn find(place: &Place, common_dir: &Path) -> Result<Vec<PathBuf>> {
    let submodules = match std::fs::read(place.git_dir.join(SUBMODULE_RECORD)) {
        Ok(record) => Some(
            items(&record)
                .map(PathBuf::try_from_bytes)
                .collect::<Result<Vec<_>>>()?,
        ),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error).context("Cannot read the list of submodules"),
    };
    let leads_to_submodule = |folder: &Path| {
        // Without a list, no folder may be skipped.
        submodules.as_ref().is_none_or(|submodules| {
            submodules
                .iter()
                .any(|submodule| submodule.starts_with(folder))
        })
    };
    let excluded = Rc::new(Rules {
        folder: PathBuf::new(),
        rules: read_rules(&common_dir.join("info/exclude")),
        outer: None,
    });

    let mut found = Vec::new();
    let mut folders = vec![(PathBuf::new(), excluded, false)];
    while let Some((folder, outer, ignored)) = folders.pop() {
        let absolute = place.work_tree.join(&folder);
        let rules = read_rules(&absolute.join(".gitignore"));
        let rules = if rules.is_empty() {
            outer
        } else {
            Rc::new(Rules {
                folder: folder.clone(),
                rules,
                outer: Some(outer),
            })
        };
        let entries = std::fs::read_dir(&absolute)
            .with_context(|| format!("Cannot look inside {}", absolute.display()))?;
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name();
            let path = folder.join(&name);
            if is_dot_git(&name.to_string_lossy()) {
                let is_own = folder.as_os_str().is_empty() && name == ".git";
                if !is_own && !is_own_submodule(place, &absolute) {
                    found.push(path);
                }
            } else if entry.file_type()?.is_dir() {
                let ignored = ignored || rules.ignore(&path);
                if !ignored || leads_to_submodule(&path) {
                    folders.push((path, rules.clone(), ignored));
                }
            }
        }
    }
    found.sort();
    Ok(found)
}

/// Any case, and with the invisible characters that HFS+ drops from names.
fn is_dot_git(name: &str) -> bool {
    name.chars()
        .filter(|character| {
            !matches!(character, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{206a}'..='\u{206f}' | '\u{feff}')
        })
        .collect::<String>()
        .eq_ignore_ascii_case(".git")
}

/// Whether `.git` points into this worktree's own `modules`, which agents cannot write, at the
/// repository that says it belongs in this very folder.
fn is_own_submodule(place: &Place, folder: &Path) -> bool {
    let Some(link) = read_small(&folder.join(".git")) else {
        return false;
    };
    let Some(target) = link.strip_prefix("gitdir: ") else {
        return false;
    };
    let git_dir = real_path(&folder.join(target.trim_end()));
    git_dir.starts_with(real_path(&place.git_dir).join("modules"))
        && read_small(&git_dir.join("config")).is_some_and(|config| {
            config
                .lines()
                .filter_map(|line| line.trim().strip_prefix("worktree = "))
                .any(|worktree| {
                    real_path(&git_dir.join(worktree.trim_matches('"'))) == real_path(folder)
                })
        })
}

/// The rules of one ignore file, and of the files that count for less.
struct Rules {
    folder: PathBuf,
    rules: Vec<Rule>,
    outer: Option<Rc<Rules>>,
}

struct Rule {
    pattern: Regex,
    ignores: bool,
}

impl Rules {
    fn ignore(&self, path: &Path) -> bool {
        let decided = path.strip_prefix(&self.folder).ok().and_then(|path| {
            let path = path.to_string_lossy().replace('\\', "/");
            self.rules
                .iter()
                .rev()
                .find(|rule| rule.pattern.is_match(&path))
        });
        match (decided, &self.outer) {
            (Some(rule), _) => rule.ignores,
            (None, Some(outer)) => outer.ignore(path),
            (None, None) => false,
        }
    }
}

/// A folder that is searched for nothing costs a moment, one that is skipped by mistake lets an
/// agent run a program. So a rule that is hard to read never ignores anything.
fn read_rules(path: &Path) -> Vec<Rule> {
    let text = read_small(path).unwrap_or_default();
    text.trim_start_matches('\u{feff}')
        .split('\n')
        .filter_map(|line| {
            let (line, ignores) = match line.strip_prefix('!') {
                Some(line) => (line, false),
                None => (line, true),
            };
            if line.is_empty() || (ignores && line.starts_with('#')) {
                return None;
            }
            let pattern = match translate(line) {
                Some(pattern) => pattern,
                None if ignores => return None,
                None => ".*".into(),
            };
            let pattern = RegexBuilder::new(&pattern)
                .dot_matches_new_line(true)
                // Git ignores case on a Mac. Taking a folder back in must then work as well.
                .case_insensitive(!ignores)
                .build()
                .ok()?;
            Some(Rule { pattern, ignores })
        })
        .collect()
}

/// A regular expression for the path of a folder, relative to the ignore file.
fn translate(line: &str) -> Option<String> {
    let mut line = line;
    while let Some(shorter) = line.strip_suffix(' ') {
        if shorter.ends_with('\\') {
            break;
        }
        line = shorter;
    }
    let line = line.strip_suffix('/').unwrap_or(line);
    let anchored = line.contains('/');
    let line = line.strip_prefix('/').unwrap_or(line);
    if line.is_empty() {
        return None;
    }
    let mut pattern = String::from(if anchored { "^" } else { "^(?:.*/)?" });
    let mut rest = line;
    if let Some(shorter) = rest.strip_prefix("**/") {
        pattern.push_str("(?:.*/)?");
        rest = shorter;
    }
    while !rest.is_empty() {
        if rest == "/**" {
            pattern.push_str("/.+");
            break;
        }
        if let Some(shorter) = rest.strip_prefix("/**/") {
            pattern.push_str("/(?:.*/)?");
            rest = shorter;
            continue;
        }
        let mut characters = rest.chars();
        match characters.next()? {
            '*' => pattern.push_str("[^/]*"),
            '?' => pattern.push_str("[^/]"),
            '[' => {
                let (class, after) = characters.as_str().split_once(']')?;
                let (negated, class) = match class.strip_prefix(['!', '^']) {
                    Some(class) => (true, class),
                    None => (false, class),
                };
                let is_plain = |character: char| {
                    character.is_ascii_alphanumeric() || matches!(character, '-' | '_' | '.')
                };
                if class.is_empty() || !class.chars().all(is_plain) {
                    return None;
                }
                pattern.push_str(if negated { "[^/" } else { "[" });
                pattern.push_str(class);
                pattern.push(']');
                rest = after;
                continue;
            }
            '\\' => pattern.push_str(&regex::escape(&characters.next()?.to_string())),
            character => pattern.push_str(&regex::escape(&character.to_string())),
        }
        rest = characters.as_str();
    }
    pattern.push('$');
    Some(pattern)
}

/// `None` for anything but a small text file. Git does not follow a link here either.
pub(super) fn read_small(path: &Path) -> Option<String> {
    let mut options = File::options();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let metadata = file.metadata().ok()?;
    if !metadata.is_file() || metadata.len() > LARGEST_IGNORE_FILE {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(LARGEST_IGNORE_FILE)
        .read_to_end(&mut bytes)
        .ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ignores(text: &str, path: &str) -> bool {
        let directory = tempfile::tempdir().expect("directory");
        let file = directory.path().join(".gitignore");
        std::fs::write(&file, text).expect("write");
        Rules {
            folder: PathBuf::new(),
            rules: read_rules(&file),
            outer: None,
        }
        .ignore(Path::new(path))
    }

    #[test]
    fn folders_are_ignored_as_git_does() {
        for (text, path, expected) in [
            ("node_modules/", "packages/a/node_modules", true),
            ("/build", "build", true),
            ("/build", "a/build", false),
            ("a/b", "a/b", true),
            ("a/b", "x/a/b", false),
            ("**/dist", "x/y/dist", true),
            ("a/**/z", "a/z", true),
            ("a/**/z", "a/b/c/z", true),
            ("logs/**", "logs/today", true),
            ("logs/**", "logs", false),
            ("*.egg-info", "src/x.egg-info", true),
            ("a*c", "a/c", false),
            (".venv[0-9]", ".venv3", true),
            ("x[!a]", "xb", true),
            ("x\n!x", "x", false),
            ("!x\nx", "x", true),
            ("# x\n\n  \n", "x", false),
            ("\\#x", "#x", true),
            ("x   ", "x", true),
            ("[[:alpha:]]", "x", false),
            ("x\n![[:alpha:]]", "x", false),
            ("x\n!X", "x", false),
            ("vendor/*\n!vendor/keep", "vendor/keep", false),
        ] {
            assert_eq!(ignores(text, path), expected, "{text:?} on {path}");
        }
    }

    #[test]
    fn disguised_names_are_found() {
        for name in [".git", ".GIT", ".gIt", ".g\u{200c}it"] {
            assert!(is_dot_git(name), "{name}");
        }
        for name in [".gitignore", ".github", "git", ".git~"] {
            assert!(!is_dot_git(name), "{name}");
        }
    }
}
