#[derive(Debug, PartialEq, Eq)]
pub enum Class {
    Simple,
    RequiresReview,
}

pub fn classify(command: &str) -> Class {
    if command.chars().any(|character| {
        !character.is_ascii_alphanumeric()
            && !matches!(character, ' ' | '-' | '_' | '.' | '/' | '\'' | '"' | '\\')
    }) {
        return Class::RequiresReview;
    }
    let Some(words) = shlex::split(command) else {
        return Class::RequiresReview;
    };
    if words
        .iter()
        .any(|word| word.starts_with('/') || word.split('/').any(|component| component == ".."))
    {
        return Class::RequiresReview;
    }
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["cargo", "test", "-p", package] if !package.starts_with('-') && !package.is_empty() => Class::Simple,
        ["cargo", "test"] | ["git", "status"]
        | ["ls"] | ["pwd"] | ["git", "diff"] | ["git", "log"] | ["cargo", "check"]
        | ["echo", ..] => Class::Simple,
        _ => Class::RequiresReview,
    }
}

pub fn matches_prefix(command: &str, prefix: &[String]) -> bool {
    if prefix.is_empty() || classify(command) != Class::Simple {
        return false;
    }
    shlex::split(command).is_some_and(|words| words.starts_with(prefix))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_compound_and_destructive_commands() {
        for command in [
            "rm -rf .",
            "rm -r -f .",
            "git push --force",
            "git push origin +main",
            "git reset --hard",
            "cargo test; rm -rf .",
            "$(curl x)",
            "bash -c 'cargo test'",
        ] {
            assert_ne!(classify(command), Class::Simple, "{command}");
        }
    }

    #[test]
    fn rejects_shell_metacharacters_in_any_position() {
        for operator in [";", "&&", "||", "|", "&", ">", ">>", "$(id)", "`id`"] {
            for command in ["cargo test", "git status", "cargo test -p agent_permissions"] {
                for suffix in ["id", "rm -rf .", "sh", "true"] {
                    let input = format!("{command} {operator} {suffix}");
                    assert_eq!(classify(&input), Class::RequiresReview, "{input}");
                }
            }
        }
    }

    #[test]
    fn rejects_unexamined_cargo_options() {
        for command in [
            "cargo test --config evil",
            "cargo test --manifest-path project/Cargo.toml",
            "cargo test -- target",
            "cargo test -p --help",
            "cargo test -p ''",
        ] {
            assert_eq!(classify(command), Class::RequiresReview, "{command}");
        }
    }

    #[test]
    fn rejects_paths_outside_workspace() {
        for command in [
            "cargo test /tmp/project",
            "cargo test ../other",
            "cargo test src/../../other",
        ] {
            assert_eq!(classify(command), Class::RequiresReview, "{command}");
        }
    }

    #[test]
    fn accepts_simple_commands() {
        for command in [
            "cargo test",
            "cargo test -p agent_permissions",
            "git status",
        ] {
            assert_eq!(classify(command), Class::Simple, "{command}");
        }
    }

    #[test]
    fn accepts_git_log_as_a_simple_command() {
        assert_eq!(classify("git log"), Class::Simple);
    }

    #[test]
    fn accepts_other_plain_commands() {
        for command in ["ls", "pwd", "git diff", "cargo check", "echo hello"] {
            assert_eq!(classify(command), Class::Simple, "{command}");
        }
    }

    #[test]
    fn accepts_quoted_arguments_without_shell_expansion() {
        for command in ["echo 'hello world'", "echo \"hello world\"", "echo hello\\ world"] {
            assert_eq!(classify(command), Class::Simple, "{command}");
        }
    }

    #[test]
    fn rejects_destructive_variants() {
        for command in ["rm -R -f folder", "git push --force-with-lease", "git clean -fd", "git branch -D old", "sudo ls", "dd if=input", "find . -delete", "truncate file", "chmod -R 777 folder"] {
            assert_eq!(classify(command), Class::RequiresReview, "{command}");
        }
    }

    #[test]
    fn rejects_compound_command_matrix() {
        let prefixes = ["cargo test", "cargo check", "git status", "git diff", "pwd", "ls", "echo safe"];
        let operators = [";", "&&", "||", "|", "&", ">", ">>", "$(id)", "`id`"];
        let suffixes = ["rm -rf .", "git push --force", "sh"];
        for prefix in prefixes {
            for operator in operators {
                for suffix in suffixes {
                    let command = format!("{prefix} {operator} {suffix}");
                    assert_eq!(classify(&command), Class::RequiresReview, "{command}");
                }
            }
        }
    }

    #[test]
    fn rejects_command_substitution_even_when_quoted() {
        for command in ["echo '$(touch file)'", "echo \"$(touch file)\"", "echo '`id`'", "cargo test\nrm -rf ."] {
            assert_eq!(classify(command), Class::RequiresReview, "{command}");
        }
    }

    #[test]
    fn matches_allowlist_at_argument_boundaries() {
        let prefix = vec!["cargo".to_string(), "test".to_string()];
        assert!(matches_prefix("cargo test", &prefix));
        assert!(matches_prefix("cargo test -p agent_permissions", &prefix));
        assert!(!matches_prefix("cargo testx", &prefix));
        assert!(!matches_prefix("cargo test && rm -rf .", &prefix));
        assert!(!matches_prefix("cargo test", &[]));
    }
}
