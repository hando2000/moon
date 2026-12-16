use chrono::{DateTime, Duration, Utc};

use crate::HarnessError;
use agent_spi::{CatalogFailure, CatalogFailureCode, HarnessErrorKind};

const MAX_OUTPUT_TAIL_LINES: usize = 20;

pub fn classify(error: &HarnessError) -> HarnessErrorKind {
    classify_at(error, Utc::now())
}

fn classify_at(error: &HarnessError, now: DateTime<Utc>) -> HarnessErrorKind {
    match error {
        HarnessError::NotInstalled(_) | HarnessError::AgentMissing { .. } => {
            return HarnessErrorKind::MissingExecutable;
        }
        HarnessError::Io(io_error) => match io_error.kind() {
            std::io::ErrorKind::NotFound => return HarnessErrorKind::MissingExecutable,
            std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::NotConnected
            | std::io::ErrorKind::NetworkUnreachable
            | std::io::ErrorKind::HostUnreachable
            | std::io::ErrorKind::AddrNotAvailable => return HarnessErrorKind::Offline,
            _ => {}
        },
        HarnessError::Discovery(failure) => match failure.code {
            CatalogFailureCode::MissingExecutable => return HarnessErrorKind::MissingExecutable,
            CatalogFailureCode::AuthRequired => return HarnessErrorKind::AuthRequired,
            CatalogFailureCode::Timeout | CatalogFailureCode::Failed => {}
        },
        HarnessError::Protocol(_) => {}
    }

    let raw = match error {
        HarnessError::Protocol(detail) => detail.as_str(),
        HarnessError::Discovery(failure) => failure.message.as_str(),
        _ => "",
    };
    let fallback;
    let raw = if raw.is_empty() {
        fallback = error.to_string();
        fallback.as_str()
    } else {
        raw
    };
    let lower = raw.to_ascii_lowercase();

    if is_missing_executable(&lower) {
        return HarnessErrorKind::MissingExecutable;
    }

    if is_rate_limited(&lower) {
        return HarnessErrorKind::RateLimited {
            until: parse_rate_limit_until(raw, &lower, now),
        };
    }

    if matches!(
        CatalogFailure::classify(error),
        CatalogFailureCode::AuthRequired
    ) || is_auth_required(&lower)
    {
        return HarnessErrorKind::AuthRequired;
    }

    if is_offline(&lower) {
        return HarnessErrorKind::Offline;
    }

    if let Some(exit_code) = parse_crash_exit_code(&lower) {
        return HarnessErrorKind::Crashed { exit_code };
    }

    HarnessErrorKind::Other
}

/// Redacted tail of a harness error message, capped at 20 lines for `SessionPhase::Crashed`.
pub fn output_tail(error: &HarnessError) -> Vec<String> {
    let raw = match error {
        HarnessError::Protocol(detail) => detail.clone(),
        _ => error.to_string(),
    };
    let body = raw
        .split_once("): ")
        .map(|(_, tail)| tail)
        .unwrap_or(raw.as_str());
    let redacted = util::redact::redact_secrets(body);
    let mut lines: Vec<String> = redacted
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim().is_empty())
        .map(ToOwned::to_owned)
        .collect();
    if lines.len() > MAX_OUTPUT_TAIL_LINES {
        let excess = lines.len() - MAX_OUTPUT_TAIL_LINES;
        lines.drain(..excess);
    }
    lines
}

fn is_missing_executable(lower: &str) -> bool {
    [
        "enoent",
        "harness binary not found",
        "isn't installed",
        "no such file or directory",
        "executable not found",
        "executable was not found",
        "not found in path",
        "command not found",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern))
}

fn is_rate_limited(lower: &str) -> bool {
    has_status_code(lower, "429")
        || [
            "rate limit",
            "rate_limit",
            "ratelimit",
            "too many requests",
            "quota exceeded",
            "usage limit",
        ]
        .iter()
        .any(|pattern| lower.contains(pattern))
}

fn is_auth_required(lower: &str) -> bool {
    [
        "sign in required",
        "login required",
        "please log in",
        "please sign in",
        "session expired",
        "token expired",
        "invalid_api_key",
        "invalid token",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern))
}

fn is_offline(lower: &str) -> bool {
    [
        "offline",
        "no internet",
        "network unreachable",
        "network is unreachable",
        "host unreachable",
        "dns error",
        "failed to lookup address",
        "name or service not known",
        "nodename nor servname provided",
        "could not resolve host",
        "temporary failure in name resolution",
        "connection refused",
        "connection reset",
        "enotfound",
        "eai_again",
        "enetunreach",
        "ehostunreach",
        "econnrefused",
        "econnreset",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern))
}

fn has_status_code(lower: &str, code: &str) -> bool {
    lower
        .split(|character: char| !character.is_ascii_alphanumeric())
        .any(|part| part == code)
}

fn parse_rate_limit_until(raw: &str, lower: &str, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    for token in raw.split_whitespace() {
        let candidate = token.trim_matches(|character: char| {
            matches!(
                character,
                ',' | '.' | ';' | ')' | '(' | ']' | '[' | '}' | '{' | '"' | '\''
            )
        });
        if candidate.len() >= 20
            && candidate.contains('T')
            && let Ok(parsed) = DateTime::parse_from_rfc3339(candidate)
        {
            return Some(parsed.with_timezone(&Utc));
        }
    }

    for marker in ["resets_at", "resetsat", "reset_at", "resetat", "until"] {
        if let Some(value) = integer_after(lower, marker)
            && value >= 1_000_000_000
            && let Some(timestamp) = DateTime::from_timestamp(value, 0)
        {
            return Some(timestamp);
        }
    }

    for marker in ["retry-after", "retry after", "try again in", "wait "] {
        if let Some(seconds) = duration_seconds_after(lower, marker) {
            return Some(now + Duration::seconds(seconds));
        }
    }

    None
}

fn integer_after(lower: &str, marker: &str) -> Option<i64> {
    let mut search = lower;
    while let Some(index) = search.find(marker) {
        let rest = &search[index + marker.len()..];
        let trimmed = rest.trim_start_matches(|character: char| {
            matches!(character, ' ' | '\t' | ':' | '=' | '"' | '\'')
        });
        let digits_len = trimmed
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digits_len > 0
            && let Ok(value) = trimmed[..digits_len].parse::<i64>()
        {
            return Some(value);
        }
        search = rest;
    }
    None
}

fn duration_seconds_after(lower: &str, marker: &str) -> Option<i64> {
    let mut search = lower;
    while let Some(index) = search.find(marker) {
        let rest = &search[index + marker.len()..];
        let trimmed = rest.trim_start_matches(|character: char| {
            matches!(character, ' ' | '\t' | ':' | '=' | '"' | '\'')
        });
        let digits_len = trimmed
            .bytes()
            .take_while(|byte| byte.is_ascii_digit())
            .count();
        if digits_len > 0
            && let Ok(value) = trimmed[..digits_len].parse::<i64>()
        {
            let unit = trimmed[digits_len..]
                .trim_start()
                .split(|character: char| !character.is_ascii_alphabetic())
                .next()
                .unwrap_or("");
            let multiplier = match unit {
                "" | "s" | "sec" | "secs" | "second" | "seconds" => 1,
                "m" | "min" | "mins" | "minute" | "minutes" => 60,
                "h" | "hr" | "hrs" | "hour" | "hours" => 3600,
                _ => 1,
            };
            return value.checked_mul(multiplier);
        }
        search = rest;
    }
    None
}

/// Returns `Some(exit_code)` when the error represents an unexpected process crash.
fn parse_crash_exit_code(lower: &str) -> Option<Option<i32>> {
    for prefix in [
        "exited with code ",
        "exited with status ",
        "exit code ",
        "exit status: ",
        "exit status ",
    ] {
        if let Some(code) = signed_int_after(lower, prefix) {
            return Some(Some(code));
        }
    }

    let is_crash = [
        "exited unexpectedly",
        "exited before responding",
        "exited before answering",
        "killed by signal",
        "terminated by signal",
        "process terminated unexpectedly",
        "segmentation fault",
        "sigsegv",
        "sigkill",
        "sigabrt",
    ]
    .iter()
    .any(|pattern| lower.contains(pattern));

    is_crash.then_some(None)
}

fn signed_int_after(lower: &str, prefix: &str) -> Option<i32> {
    let mut search = lower;
    while let Some(index) = search.find(prefix) {
        let rest = &search[index + prefix.len()..];
        let mut chars = rest.char_indices().peekable();
        let negative = matches!(chars.peek(), Some((_, '-')));
        if negative {
            chars.next();
        }
        let mut end = if negative { 1 } else { 0 };
        while let Some((position, character)) = chars.peek().copied() {
            if character.is_ascii_digit() {
                end = position + character.len_utf8();
                chars.next();
            } else {
                break;
            }
        }
        if (negative && end > 1) || (!negative && end > 0) {
            if let Ok(code) = rest[..end].parse::<i32>() {
                return Some(code);
            }
        }
        search = rest;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{StderrTail, crash_message};

    #[test]
    fn classifies_common_harness_errors() {
        let now = DateTime::parse_from_rfc3339("2026-12-16T14:00:00Z")
            .expect("valid timestamp")
            .with_timezone(&Utc);
        let expected_until = DateTime::parse_from_rfc3339("2026-12-16T14:30:00Z")
            .expect("valid timestamp")
            .with_timezone(&Utc);

        assert_eq!(
            classify(&HarnessError::NotInstalled("cli".into())),
            HarnessErrorKind::MissingExecutable
        );
        assert_eq!(
            classify(&HarnessError::Io(std::io::Error::from(
                std::io::ErrorKind::NotFound
            ))),
            HarnessErrorKind::MissingExecutable
        );
        assert_eq!(
            classify(&HarnessError::Protocol(
                "executable not found in PATH".into()
            )),
            HarnessErrorKind::MissingExecutable
        );
        assert_eq!(
            classify(&HarnessError::Protocol("HTTP 429 rate limit".into())),
            HarnessErrorKind::RateLimited { until: None }
        );
        assert_eq!(
            classify_at(
                &HarnessError::Protocol(
                    "HTTP 429 Too Many Requests; resets at 2026-12-16T14:30:00Z.".into()
                ),
                now
            ),
            HarnessErrorKind::RateLimited {
                until: Some(expected_until)
            }
        );
        assert_eq!(
            classify_at(
                &HarnessError::Protocol("rate_limit_event resetsAt: 1786985400".into()),
                now
            ),
            HarnessErrorKind::RateLimited {
                until: DateTime::from_timestamp(1786985400, 0)
            }
        );
        assert_eq!(
            classify_at(
                &HarnessError::Protocol("429 rate limit; retry-after: 1800".into()),
                now
            ),
            HarnessErrorKind::RateLimited {
                until: Some(expected_until)
            }
        );
        assert_eq!(
            classify_at(
                &HarnessError::Protocol("Claude hit a rate limit, try again in 30 minutes".into()),
                now
            ),
            HarnessErrorKind::RateLimited {
                until: Some(expected_until)
            }
        );
        assert_eq!(
            classify(&HarnessError::Protocol("401 unauthorized".into())),
            HarnessErrorKind::AuthRequired
        );
        assert_eq!(
            classify(&HarnessError::Protocol("Sign in required".into())),
            HarnessErrorKind::AuthRequired
        );
        assert_eq!(
            classify(&HarnessError::Io(std::io::Error::from(
                std::io::ErrorKind::ConnectionRefused
            ))),
            HarnessErrorKind::Offline
        );
        assert_eq!(
            classify(&HarnessError::Protocol(
                "dns error: failed to lookup address".into()
            )),
            HarnessErrorKind::Offline
        );
        assert_eq!(
            classify(&HarnessError::Protocol(
                "fake agent exited with code 42".into()
            )),
            HarnessErrorKind::Crashed {
                exit_code: Some(42)
            }
        );
        assert_eq!(
            classify(&HarnessError::Protocol(
                "claude exited unexpectedly (exit code 1): panic at main.rs".into()
            )),
            HarnessErrorKind::Crashed { exit_code: Some(1) }
        );
        assert_eq!(
            classify(&HarnessError::Protocol(
                "codex exited unexpectedly (killed by signal 9)".into()
            )),
            HarnessErrorKind::Crashed { exit_code: None }
        );
        assert_eq!(
            classify(&HarnessError::Protocol(
                "initialize: app-server exited before responding".into()
            )),
            HarnessErrorKind::Crashed { exit_code: None }
        );
        assert_eq!(
            classify(&HarnessError::Protocol(
                "claude exited unexpectedly (exit code 1): 401 unauthorized".into()
            )),
            HarnessErrorKind::AuthRequired
        );
        assert_eq!(
            classify(&HarnessError::Protocol("request 14290 failed".into())),
            HarnessErrorKind::Other
        );
        assert_eq!(
            classify(&HarnessError::Protocol("model v401 not found".into())),
            HarnessErrorKind::Other
        );
        assert_eq!(
            classify(&HarnessError::Protocol("unexpected response".into())),
            HarnessErrorKind::Other
        );
    }

    #[test]
    fn extracts_redacted_last_twenty_output_lines() {
        let mut lines = Vec::new();
        for index in 1..=25 {
            lines.push(format!("line {index} Bearer secret-token-{index}"));
        }
        let error = HarnessError::Protocol(format!(
            "claude exited unexpectedly (exit code 1): {}",
            lines.join("\n")
        ));
        let tail = output_tail(&error);
        assert_eq!(tail.len(), 20);
        assert_eq!(tail[0], "line 6 Bearer [REDACTED]");
        assert_eq!(tail[19], "line 25 Bearer [REDACTED]");

        let stderr = StderrTail::default();
        stderr.push("boom");
        let message = crash_message("claude", None, &stderr);
        assert_eq!(output_tail(&HarnessError::Protocol(message)), vec!["boom"]);
    }
}
