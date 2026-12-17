use agent_spi::SessionPhase;

#[derive(Clone, Debug)]
pub(super) enum PhaseEvent {
    Restrict,
    Trust,
    Send,
    Started,
    RequestInput,
    InputResolved,
    Done,
    RateLimited {
        until: Option<chrono::DateTime<chrono::Utc>>,
    },
    Retry,
    Crash {
        exit_code: Option<i32>,
        at: chrono::DateTime<chrono::Utc>,
        output_tail: Vec<String>,
    },
    Resume,
    StartFresh,
    AuthRequired,
    Authenticated,
    Disconnect,
    Reconnect,
}

pub(super) fn transition(phase: &SessionPhase, event: PhaseEvent) -> Option<SessionPhase> {
    use PhaseEvent::*;
    Some(match (phase, event) {
        (SessionPhase::Ready, Restrict) => SessionPhase::Restricted,
        (SessionPhase::Restricted, Trust) => SessionPhase::Ready,
        (SessionPhase::Ready, Send) | (SessionPhase::Crashed { .. }, Resume | StartFresh) => {
            SessionPhase::WarmingUp
        }
        (SessionPhase::WarmingUp, Started) | (SessionPhase::WaitingInput, InputResolved) => {
            SessionPhase::Working
        }
        (SessionPhase::Working, RequestInput) => SessionPhase::WaitingInput,
        (SessionPhase::WarmingUp | SessionPhase::Working | SessionPhase::WaitingInput, Done)
        | (SessionPhase::RateLimited { .. }, Retry)
        | (SessionPhase::NeedsAuth, Authenticated)
        | (SessionPhase::Offline { .. }, Reconnect) => SessionPhase::Ready,
        (
            SessionPhase::WarmingUp | SessionPhase::Working | SessionPhase::WaitingInput,
            Crash {
                exit_code,
                at,
                output_tail,
            },
        ) => SessionPhase::Crashed {
            exit_code,
            at,
            output_tail,
        },
        (SessionPhase::Working, RateLimited { until }) => SessionPhase::RateLimited { until },
        (SessionPhase::WarmingUp, AuthRequired) => SessionPhase::NeedsAuth,
        (SessionPhase::Ready | SessionPhase::Working | SessionPhase::WarmingUp, Disconnect) => {
            SessionPhase::Offline {
                previous: Box::new(phase.clone()),
            }
        }
        _ => return None,
    })
}

pub(super) fn error_event(error: &agent_harness::HarnessError) -> Option<PhaseEvent> {
    match agent_harness::error_classify::classify(error) {
        agent_spi::HarnessErrorKind::RateLimited { until } => {
            Some(PhaseEvent::RateLimited { until })
        }
        agent_spi::HarnessErrorKind::Offline => Some(PhaseEvent::Disconnect),
        agent_spi::HarnessErrorKind::AuthRequired => Some(PhaseEvent::AuthRequired),
        agent_spi::HarnessErrorKind::Crashed { exit_code } => Some(PhaseEvent::Crash {
            exit_code,
            at: chrono::Utc::now(),
            output_tail: agent_harness::error_classify::output_tail(error),
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn follows_session_phase_edges() {
        use PhaseEvent::*;
        let edges = [
            (SessionPhase::Ready, Restrict, SessionPhase::Restricted),
            (SessionPhase::Restricted, Trust, SessionPhase::Ready),
            (SessionPhase::Ready, Send, SessionPhase::WarmingUp),
            (SessionPhase::WarmingUp, Started, SessionPhase::Working),
            (
                SessionPhase::Working,
                RequestInput,
                SessionPhase::WaitingInput,
            ),
            (
                SessionPhase::WaitingInput,
                InputResolved,
                SessionPhase::Working,
            ),
            (SessionPhase::Working, Done, SessionPhase::Ready),
            (
                SessionPhase::Working,
                RateLimited { until: None },
                SessionPhase::RateLimited { until: None },
            ),
            (
                SessionPhase::RateLimited { until: None },
                Retry,
                SessionPhase::Ready,
            ),
            (
                SessionPhase::WarmingUp,
                AuthRequired,
                SessionPhase::NeedsAuth,
            ),
            (SessionPhase::NeedsAuth, Authenticated, SessionPhase::Ready),
            (
                SessionPhase::Working,
                Disconnect,
                SessionPhase::Offline {
                    previous: Box::new(SessionPhase::Working),
                },
            ),
            (
                SessionPhase::Ready,
                Disconnect,
                SessionPhase::Offline {
                    previous: Box::new(SessionPhase::Ready),
                },
            ),
            (
                SessionPhase::Offline {
                    previous: Box::new(SessionPhase::Working),
                },
                Reconnect,
                SessionPhase::Ready,
            ),
            (
                SessionPhase::Offline {
                    previous: Box::new(SessionPhase::Ready),
                },
                Reconnect,
                SessionPhase::Ready,
            ),
        ];
        for (before, event, after) in edges {
            assert_eq!(transition(&before, event), Some(after));
        }

        let at = chrono::Utc::now();
        assert_eq!(
            transition(&SessionPhase::Working, RateLimited { until: Some(at) }),
            Some(SessionPhase::RateLimited { until: Some(at) })
        );
        let crashed = SessionPhase::Crashed {
            exit_code: Some(1),
            at,
            output_tail: vec!["failure".into()],
        };
        assert_eq!(
            transition(
                &SessionPhase::Working,
                Crash {
                    exit_code: Some(1),
                    at,
                    output_tail: vec!["failure".into()],
                }
            ),
            Some(crashed.clone())
        );
        assert_eq!(transition(&crashed, Resume), Some(SessionPhase::WarmingUp));
        assert_eq!(
            transition(&crashed, StartFresh),
            Some(SessionPhase::WarmingUp)
        );

        assert_eq!(transition(&SessionPhase::Ready, Done), None);
        assert_eq!(transition(&SessionPhase::Restricted, Send), None);
        assert_eq!(transition(&SessionPhase::NeedsAuth, Send), None);
        assert_eq!(transition(&SessionPhase::Working, Send), None);
        assert_eq!(transition(&SessionPhase::Ready, Retry), None);
        assert_eq!(transition(&SessionPhase::WarmingUp, RequestInput), None);
        assert_eq!(transition(&SessionPhase::Ready, Authenticated), None);
    }

    #[test]
    fn maps_classified_errors_to_phase_events() {
        let rate_limited = error_event(&agent_harness::HarnessError::Protocol(
            "HTTP 429 rate limit".into(),
        ));
        assert!(matches!(
            rate_limited,
            Some(PhaseEvent::RateLimited { until: None })
        ));

        let offline = error_event(&agent_harness::HarnessError::Io(std::io::Error::from(
            std::io::ErrorKind::ConnectionRefused,
        )));
        assert!(matches!(offline, Some(PhaseEvent::Disconnect)));

        let auth = error_event(&agent_harness::HarnessError::Protocol(
            "401 unauthorized".into(),
        ));
        assert!(matches!(auth, Some(PhaseEvent::AuthRequired)));

        let crash = error_event(&agent_harness::HarnessError::Protocol(
            "fake agent exited with code 7".into(),
        ));
        assert!(matches!(
            crash,
            Some(PhaseEvent::Crash {
                exit_code: Some(7),
                ..
            })
        ));

        let other = error_event(&agent_harness::HarnessError::Protocol(
            "unexpected payload".into(),
        ));
        assert!(other.is_none());
    }
}
