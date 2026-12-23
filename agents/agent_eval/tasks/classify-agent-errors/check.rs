
#[cfg(test)]
mod eval_check {
    use super::{HarnessError, error_classify::classify};
    use agent_spi::HarnessErrorKind;

    #[test]
    fn errors_are_told_apart() {
        let at = |seconds| chrono::DateTime::from_timestamp(seconds, 0);
        let missing = HarnessErrorKind::MissingExecutable;
        let auth = HarnessErrorKind::AuthRequired;
        for (text, expected) in [
            ("zsh: command not found: agent", missing.clone()),
            ("HTTP 429 rate limit", HarnessErrorKind::RateLimited { until: None }),
            (
                "HTTP 429 Too Many Requests; resets at 2026-12-16T14:30:00Z.",
                HarnessErrorKind::RateLimited { until: at(1797431400) },
            ),
            (
                "rate limit, resetsAt: 1786985400",
                HarnessErrorKind::RateLimited { until: at(1786985400) },
            ),
            ("401 unauthorized", auth.clone()),
            ("Sign in required", auth.clone()),
            ("agent exited unexpectedly (exit code 1): 401 unauthorized", auth),
            ("dns error: failed to lookup address", HarnessErrorKind::Offline),
            ("agent exited with code 42", HarnessErrorKind::Crashed { exit_code: Some(42) }),
            (
                "agent exited unexpectedly (exit code 1): panic at main.rs",
                HarnessErrorKind::Crashed { exit_code: Some(1) },
            ),
            (
                "agent exited unexpectedly (killed by signal 9)",
                HarnessErrorKind::Crashed { exit_code: None },
            ),
            ("request 14290 failed", HarnessErrorKind::Other),
            ("unexpected response", HarnessErrorKind::Other),
        ] {
            assert_eq!(classify(&HarnessError::Protocol(text.into())), expected, "{text}");
        }
        let io = |kind| classify(&HarnessError::Io(std::io::Error::from(kind)));
        assert_eq!(io(std::io::ErrorKind::NotFound), missing);
        assert_eq!(io(std::io::ErrorKind::ConnectionRefused), HarnessErrorKind::Offline);
        assert_eq!(classify(&HarnessError::NotInstalled("agent".into())), missing);
    }
}
