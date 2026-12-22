/// A refusal the command reported. Neither Seatbelt nor bubblewrap tells the parent process what
/// it blocked, so the command's own error message is the only record.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Denial {
    pub(crate) operation: &'static str,
    pub(crate) path: Option<String>,
}

const MAX_DENIALS: usize = 20;

#[cfg_attr(not(any(target_os = "linux", target_os = "macos")), allow(dead_code))]
pub(crate) fn find(stderr: &[u8]) -> Vec<Denial> {
    let stderr = String::from_utf8_lossy(stderr);
    let mut denials = Vec::new();
    let mut previous = "";
    for line in stderr.lines() {
        let operation = if line.contains("Read-only file system") {
            Some("a write")
        } else if line.contains("Operation not permitted") {
            Some("an operation")
        } else if line.contains("Permission denied") {
            Some("access")
        } else if line.contains("Network is unreachable")
            || line.contains("Could not resolve host")
            || line.contains("Temporary failure in name resolution")
        {
            Some("a connection")
        } else {
            None
        };
        if let Some(operation) = operation {
            // Cargo names the path on the line before the reason.
            let denial = Denial {
                operation,
                path: path_in(line).or_else(|| path_in(previous)),
            };
            if !denials.contains(&denial) {
                denials.push(denial);
            }
            if denials.len() == MAX_DENIALS {
                break;
            }
        }
        if !line.trim().is_empty() && line.trim() != "Caused by:" {
            previous = line;
        }
    }
    denials
}

fn path_in(line: &str) -> Option<String> {
    line.split_whitespace()
        .map(|word| {
            word.trim_matches(|character| {
                matches!(character, '`' | '\'' | '"' | ':' | ',' | '(' | ')')
            })
        })
        .find(|word| word.len() > 1 && word.starts_with('/'))
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_what_the_command_said_was_denied() {
        let stderr = b"sh: 1: cannot create /project/src/lib.rs: Read-only file system\n\
            error: failed to open: /project/Cargo.lock\n\nCaused by:\n  Read-only file system (os error 30)\n\
            error[E0308]: mismatched types\ncurl: (7) Network is unreachable\n";
        assert_eq!(
            find(stderr),
            [
                Denial {
                    operation: "a write",
                    path: Some("/project/src/lib.rs".into())
                },
                Denial {
                    operation: "a write",
                    path: Some("/project/Cargo.lock".into())
                },
                Denial {
                    operation: "a connection",
                    path: None
                },
            ]
        );
    }
}
