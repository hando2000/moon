/// The cargo commands whose result says whether the code is in order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CargoCommand {
    Check,
    Clippy,
    Test,
    Build,
}

impl CargoCommand {
    /// Finds the last such command in a shell command line, such as
    /// `cd crates/a && RUSTFLAGS=-Awarnings cargo +nightly check -p a`.
    pub fn find(command: &str) -> Option<Self> {
        let separated = command
            .replace("&&", " ; ")
            .replace("||", " ; ")
            .replace(['|', ';', '\n', '(', ')'], " ; ");
        shlex::split(&separated)?
            .split(|word| word == ";")
            .filter_map(Self::from_words)
            .next_back()
    }

    fn from_words(words: &[String]) -> Option<Self> {
        let mut words = words.iter().map(String::as_str).skip_while(|word| {
            matches!(*word, "env" | "time" | "command" | "exec")
                || word.split_once('=').is_some_and(|(name, _)| {
                    !name.is_empty()
                        && name
                            .chars()
                            .all(|character| character.is_alphanumeric() || character == '_')
                })
        });
        let program = words.next()?;
        if program.ends_with("script/clippy") {
            return Some(Self::Clippy);
        }
        if program.rsplit('/').next() != Some("cargo") {
            return None;
        }
        while let Some(word) = words.next() {
            return match word {
                "check" | "c" => Some(Self::Check),
                "clippy" => Some(Self::Clippy),
                "test" | "t" | "nextest" => Some(Self::Test),
                "build" | "b" => Some(Self::Build),
                "--config" | "--color" | "-C" | "-Z" => {
                    words.next();
                    continue;
                }
                word if word.starts_with(['-', '+']) => continue,
                _ => None,
            };
        }
        None
    }

    /// Whether the command counts as checking the agent's work.
    pub fn is_check(self) -> bool {
        self != Self::Build
    }
}

/// Whether cargo reported a failure. A pipe such as `cargo check | tail` hides its exit code, so
/// the output counts too.
pub fn cargo_failed(output: &str, is_error: bool) -> bool {
    is_error
        || output.lines().any(|line| {
            line.starts_with("error: could not compile")
                || line.starts_with("error: test failed")
                || line.starts_with("test result: FAILED")
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_cargo_command_in_a_command_line() {
        for (command, expected) in [
            ("cargo check", Some(CargoCommand::Check)),
            (
                "cd a && RUSTFLAGS=-Awarnings cargo +nightly --offline check -p b",
                Some(CargoCommand::Check),
            ),
            ("cargo test; echo done", Some(CargoCommand::Test)),
            ("cargo nextest run", Some(CargoCommand::Test)),
            ("cargo check 2>&1 | tail -20", Some(CargoCommand::Check)),
            ("./script/clippy -p a", Some(CargoCommand::Clippy)),
            ("cargo --config a=b build", Some(CargoCommand::Build)),
            ("cargo fetch", None),
            ("echo cargo check", None),
            ("ls", None),
            ("cargo 'unclosed", None),
        ] {
            assert_eq!(CargoCommand::find(command), expected, "{command}");
        }
        assert!(cargo_failed("error: could not compile `a`", false));
        assert!(!cargo_failed("Finished", false));
    }
}
