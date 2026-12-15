use chrono::{DateTime, Utc};

/// The transitions in 02b §3.3 are part of the contract: a new edge needs an ICR.
#[derive(Clone, Debug, PartialEq)]
pub enum SessionPhase {
    Ready,
    WarmingUp,
    Working,
    WaitingInput,
    RateLimited {
        until: Option<DateTime<Utc>>,
    },
    Offline {
        previous: Box<SessionPhase>,
    },
    Crashed {
        exit_code: Option<i32>,
        at: DateTime<Utc>,
        output_tail: Vec<String>,
    },
    Restricted,
    NeedsAuth,
}

/// What went wrong in a harness, as the UI needs it. `agent_harness` classifies each CLI's
/// errors (G27), because only it knows their shapes.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HarnessErrorKind {
    RateLimited { until: Option<DateTime<Utc>> },
    Offline,
    AuthRequired,
    MissingExecutable,
    Crashed { exit_code: Option<i32> },
    Other,
}
