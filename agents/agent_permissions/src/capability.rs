/// What a command could do that cannot be taken back, which decides whether it may run without
/// asking. The sandbox enforces the limits; this only predicts which commands work inside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandCapability {
    ReadOnly,
    /// Runs code or writes build output, which the sandbox confines.
    Contained,
    NeedsNetwork,
    Destructive,
    /// Compound, unknown, or known to need more than the sandbox gives.
    Uncontained,
}

impl CommandCapability {
    pub fn is_containable(self) -> bool {
        matches!(self, Self::ReadOnly | Self::Contained)
    }
}

/// Why Moon asks, for the approval card to put into words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ApprovalReason {
    /// The edit changes a path that other tools run or take configuration from.
    ProtectedPath,
    /// A saved rule covers the command, but an approved edit to a protected path may have changed
    /// what it runs.
    ProtectedPathEdited,
    NeedsNetwork,
    Destructive,
    NotContainable,
    /// The agent asked to run this one command outside the sandbox.
    OutsideSandbox,
    SandboxUnavailable,
}

pub fn classify_command(command: &str) -> CommandCapability {
    use CommandCapability::*;

    // Quoted ones count too: the string may pass through a second shell that Moon cannot see.
    if command.chars().any(|character| {
        matches!(
            character,
            ';' | '&' | '|' | '<' | '>' | '$' | '`' | '(' | ')'
        )
    }) || command.trim().contains(['\n', '\r'])
    {
        return Uncontained;
    }
    let Some(words) = shlex::split(command) else {
        return Uncontained;
    };
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let Some((program, arguments)) = words.split_first() else {
        return Uncontained;
    };
    let has = |flags: &[&str]| {
        arguments
            .iter()
            .any(|argument| flags.contains(&argument.split('=').next().unwrap_or_default()))
    };
    match *program {
        "cargo" => cargo(arguments),
        "git" => git(arguments),
        "ls" | "pwd" | "cat" | "head" | "tail" | "wc" | "grep" | "echo" | "file" | "stat"
        | "du" | "df" | "diff" | "cmp" | "cut" | "basename" | "dirname" | "realpath" | "which"
        | "true" | "false" | "uname" | "whoami" => ReadOnly,
        // Both have options that write a file or run a program.
        "rg" | "sort" => Contained,
        "rustc" if has(&["--version", "-V"]) => ReadOnly,
        "find" => {
            if has(&["-delete"]) {
                Destructive
            } else if arguments.iter().any(|argument| {
                ["-exec", "-ok", "-fprint", "-fls"]
                    .iter()
                    .any(|flag| argument.starts_with(flag))
            }) {
                Uncontained
            } else {
                ReadOnly
            }
        }
        "rm" | "rmdir" | "unlink" | "mv" | "dd" | "chmod" | "chown" | "truncate" | "shred"
        | "kill" | "killall" | "pkill" => Destructive,
        "curl" | "wget" | "ssh" | "scp" | "sftp" | "rsync" | "nc" | "ping" | "gh" => NeedsNetwork,
        "npm" | "pnpm" | "yarn" | "bun" | "pip" | "pip3" | "brew" | "apt" | "apt-get"
        | "rustup"
            if arguments.iter().any(|argument| {
                matches!(
                    *argument,
                    "install" | "i" | "ci" | "add" | "update" | "upgrade" | "publish" | "download"
                )
            }) =>
        {
            NeedsNetwork
        }
        _ => Uncontained,
    }
}

fn cargo(arguments: &[&str]) -> CommandCapability {
    use CommandCapability::*;

    let mut rest = arguments.iter().skip_while(|argument| {
        matches!(
            **argument,
            "--offline" | "--locked" | "--frozen" | "-q" | "--quiet" | "-v" | "-vv" | "--verbose"
        )
    });
    let Some(subcommand) = rest.next() else {
        return ReadOnly;
    };
    let options: Vec<&str> = rest
        .copied()
        .take_while(|argument| *argument != "--")
        .collect();
    match *subcommand {
        // These rewrite source files, which the sandbox keeps read-only.
        "clippy" | "check" | "c" if options.contains(&"--fix") => Uncontained,
        "fmt" if !arguments.contains(&"--check") => Uncontained,
        "check" | "c" | "build" | "b" | "test" | "t" | "clippy" | "doc" | "d" | "bench" | "run"
        | "r" | "nextest" | "fmt" => Contained,
        "tree" | "metadata" | "pkgid" | "locate-project" | "version" | "help" | "--version"
        | "-V" | "--help" | "--list" => ReadOnly,
        "fetch" | "add" | "install" | "update" | "publish" | "search" | "login" | "logout"
        | "owner" | "yank" | "info" => NeedsNetwork,
        "clean" | "uninstall" => Destructive,
        _ => Uncontained,
    }
}

fn git(arguments: &[&str]) -> CommandCapability {
    use CommandCapability::*;

    let Some((subcommand, options)) = arguments
        .split_first()
        .filter(|(first, _)| **first != "--no-pager")
        .or_else(|| arguments.get(1..)?.split_first())
    else {
        return Uncontained;
    };
    let has = |flags: &[&str]| options.iter().any(|option| flags.contains(option));
    if options.iter().any(|option| option.starts_with("--output")) {
        return Uncontained;
    }
    match *subcommand {
        "status" | "diff" | "log" | "show" | "blame" | "rev-parse" | "rev-list" | "ls-files"
        | "ls-tree" | "cat-file" | "describe" | "shortlog" | "grep" | "merge-base"
        | "--version" => ReadOnly,
        "branch" if has(&["-d", "-D", "--delete"]) => Destructive,
        "branch" | "tag" | "remote"
            if options.iter().all(|option| {
                matches!(
                    *option,
                    "-a" | "-r" | "-v" | "-vv" | "--all" | "--list" | "-l" | "--show-current"
                )
            }) =>
        {
            ReadOnly
        }
        "stash" if matches!(options.first(), Some(&"list" | &"show")) => ReadOnly,
        "stash" if matches!(options.first(), Some(&"drop" | &"clear")) => Destructive,
        "push"
            if options.iter().any(|option| {
                option.starts_with("--force")
                    || option.starts_with('+')
                    || matches!(*option, "-f" | "-d" | "--delete" | "--mirror" | "--prune")
            }) =>
        {
            Destructive
        }
        "push" | "fetch" | "pull" | "clone" | "ls-remote" | "submodule" => NeedsNetwork,
        "clean" | "reset" | "restore" | "rm" | "gc" | "prune" | "filter-branch" => Destructive,
        "checkout" if has(&["--", "-f", "--force", "."]) => Destructive,
        _ => Uncontained,
    }
}

#[cfg(test)]
mod tests {
    use super::{CommandCapability::*, *};

    #[test]
    fn classifies_commands_by_the_harm_they_can_do() {
        for (expected, commands) in [
            (
                ReadOnly,
                &[
                    "ls -la src",
                    "pwd",
                    "git status",
                    "git diff HEAD~1",
                    "git --no-pager log -5",
                    "git branch",
                    "git stash list",
                    "find . -name '*.rs'",
                    "cargo tree",
                    "echo hello",
                ][..],
            ),
            (
                Contained,
                &[
                    "cargo check",
                    "cargo test -p agent_spi -- --nocapture",
                    "cargo build --release",
                    "cargo clippy --all-targets",
                    "cargo fmt --check",
                    "cargo fmt -- --check",
                    "cargo --offline check",
                ],
            ),
            (
                NeedsNetwork,
                &[
                    "cargo fetch",
                    "cargo add serde",
                    "cargo install ripgrep",
                    "cargo update",
                    "cargo publish",
                    "git push",
                    "git fetch",
                    "git pull",
                    "git clone x",
                    "curl example.com",
                    "npm install",
                    "npm ci",
                ],
            ),
            (
                Destructive,
                &[
                    "rm -rf target",
                    "git clean -fd",
                    "git reset --hard",
                    "git checkout -- src",
                    "mv a b",
                    "find . -delete",
                    "dd if=a of=b",
                    "chmod 777 a",
                    "git branch -D old",
                    "git push --force",
                    "git push origin +main",
                    "cargo clean",
                ],
            ),
            (
                Uncontained,
                &[
                    "",
                    "cargo check && ls",
                    "ls; ls",
                    "ls | wc",
                    "ls > file",
                    "echo $HOME",
                    "echo $(id)",
                    "echo '`id`'",
                    "ls\npwd",
                    "sudo ls",
                    "make",
                    "bash -c ls",
                    "FOO=1 cargo check",
                    "./script",
                    "/usr/bin/ls",
                    "cargo fmt",
                    "cargo clippy --fix",
                    "cargo --config x check",
                    "cargo xtask",
                    "git -c core.pager=x log",
                    "git commit",
                    "git checkout main",
                    "git diff --output=x",
                    "find . -exec ls {} +",
                    "ls 'unclosed",
                    "npm test",
                ],
            ),
        ] {
            for command in commands {
                assert_eq!(classify_command(command), expected, "{command}");
            }
        }
    }

    /// A saved rule can only match commands of this kind, so rules never cover the others.
    #[test]
    fn commands_that_can_be_saved_are_containable() {
        for command in [
            "cargo test",
            "cargo test -p agent_spi",
            "cargo check",
            "git status",
            "git diff",
            "git log",
            "ls",
            "pwd",
            "echo hello",
        ] {
            assert_eq!(
                crate::classifier::classify(command),
                crate::classifier::Class::Simple
            );
            assert!(classify_command(command).is_containable(), "{command}");
        }
    }
}
