use agent_spi::{
    AgentProfileId, ContextSnapshot, ProviderAvailability, SessionHandle, SessionPhase,
};
use gpui::App;
use ui::IconName;

use super::scene::{MAX_RAIL_AVATARS, OrbitAvatarState, UsageTone};

/// Q8 / BR-20. Subagents are not sessions, so they never increment this.
#[cfg(test)]
pub(crate) const DEFAULT_CONCURRENT_SESSIONS: u8 = 4;

/// How full a usage ring is before it leaves the calm tone (C.9.1).
const USAGE_WARNING: f32 = 0.75;
const USAGE_DANGER: f32 = 0.90;
/// Below this, the rail draws the focused session's context instead of a quota arc (07 §11).
const QUOTA_ARC_MIN: f32 = 0.5;

#[derive(Clone, Debug)]
pub(crate) struct RailEntry {
    pub handle: SessionHandle,
    pub provider: AgentProfileId,
    pub phase: SessionPhase,
    pub pending_review: usize,
    pub finished_while_away: bool,
    pub updated_at: i64,
}

/// One avatar per provider: its sessions collapse into the most urgent state.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ProviderEntry {
    pub provider: AgentProfileId,
    pub state: OrbitAvatarState,
    pub pending_review: usize,
    pub session_count: usize,
    /// The session a click opens: the most urgent, then the most recent. `None` starts one.
    pub target: Option<SessionHandle>,
}

/// Maps a session onto the avatar shapes. Color comes from this state, never from `brand_rgb`
/// (BR-18).
pub(crate) fn session_state(phase: &SessionPhase, finished_while_away: bool) -> OrbitAvatarState {
    match phase {
        SessionPhase::Working | SessionPhase::WarmingUp => OrbitAvatarState::Running,
        SessionPhase::WaitingInput => OrbitAvatarState::NeedsYou,
        SessionPhase::NeedsAuth => OrbitAvatarState::NeedsSignIn,
        SessionPhase::Crashed { .. } | SessionPhase::RateLimited { .. } => OrbitAvatarState::Error,
        SessionPhase::Offline { .. } | SessionPhase::Restricted => OrbitAvatarState::Unavailable,
        SessionPhase::Ready if finished_while_away => OrbitAvatarState::Done,
        SessionPhase::Ready => OrbitAvatarState::Idle,
    }
}

/// What a provider shows before any of its sessions speak. `None` keeps it off the rail.
pub(crate) fn availability_state(availability: &ProviderAvailability) -> Option<OrbitAvatarState> {
    match availability {
        ProviderAvailability::NeedsAuth { .. } | ProviderAvailability::NeedsKey => {
            Some(OrbitAvatarState::NeedsSignIn)
        }
        ProviderAvailability::NotInstalled { .. } | ProviderAvailability::Skipped => None,
        ProviderAvailability::Outdated { .. } | ProviderAvailability::Error { .. } => {
            Some(OrbitAvatarState::Unavailable)
        }
        ProviderAvailability::Detecting
        | ProviderAvailability::CheckingVersion
        | ProviderAvailability::Ready { .. } => Some(OrbitAvatarState::Idle),
    }
}

/// `providers` fixes the order and gives each provider's state without sessions. A provider
/// that is only known through its sessions is appended after them.
pub(crate) fn collapse_by_provider(
    providers: &[(AgentProfileId, OrbitAvatarState)],
    sessions: &[RailEntry],
) -> Vec<ProviderEntry> {
    let mut entries: Vec<ProviderEntry> = providers
        .iter()
        .map(|(provider, state)| ProviderEntry {
            provider: provider.clone(),
            state: *state,
            pending_review: 0,
            session_count: 0,
            target: None,
        })
        .collect();
    let mut best: Vec<Option<(u8, i64)>> = vec![None; entries.len()];
    for session in sessions {
        let index = match entries
            .iter()
            .position(|entry| entry.provider == session.provider)
        {
            Some(index) => index,
            None => {
                entries.push(ProviderEntry {
                    provider: session.provider.clone(),
                    state: OrbitAvatarState::Idle,
                    pending_review: 0,
                    session_count: 0,
                    target: None,
                });
                best.push(None);
                entries.len() - 1
            }
        };
        let (Some(entry), Some(best)) = (entries.get_mut(index), best.get_mut(index)) else {
            continue;
        };
        let state = session_state(&session.phase, session.finished_while_away);
        let rank = (state.urgency(), session.updated_at);
        if best.is_none_or(|current| rank > current) {
            *best = Some(rank);
            entry.target = Some(session.handle.clone());
        }
        if state.urgency() > entry.state.urgency() {
            entry.state = state;
        }
        entry.pending_review += session.pending_review;
        entry.session_count += 1;
    }
    entries
}

/// At most [`MAX_RAIL_AVATARS`] stay visible. Order is kept, except that when the rail
/// overflows, the selected provider and those that are not idle take the visible places first.
pub(crate) fn arrange_providers(
    mut entries: Vec<ProviderEntry>,
    selected: Option<&AgentProfileId>,
) -> (Vec<ProviderEntry>, Vec<ProviderEntry>) {
    if entries.len() <= MAX_RAIL_AVATARS {
        return (entries, Vec::new());
    }
    entries.sort_by_key(|entry| {
        let quiet = matches!(
            entry.state,
            OrbitAvatarState::Idle | OrbitAvatarState::Unavailable
        );
        quiet && selected != Some(&entry.provider)
    });
    let overflow = entries.split_off(MAX_RAIL_AVATARS);
    (entries, overflow)
}

/// The arc drawn on the rail. Quota under 50% stays in the tooltip; context is the arc then.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum UsageArc {
    Quota(f32),
    Context(f32),
    TrackOnly,
}

pub(crate) fn displayed_usage_arc(quota: Option<f32>, context: Option<f32>) -> UsageArc {
    if let Some(quota) = quota.filter(|fraction| *fraction >= QUOTA_ARC_MIN) {
        return UsageArc::Quota(quota.clamp(0.0, 1.0));
    }
    if let Some(context) = context {
        return UsageArc::Context(context.clamp(0.0, 1.0));
    }
    UsageArc::TrackOnly
}

pub(crate) fn usage_arc_fraction(arc: UsageArc) -> f32 {
    match arc {
        UsageArc::Quota(fraction) | UsageArc::Context(fraction) => fraction,
        UsageArc::TrackOnly => 0.0,
    }
}

pub(crate) fn usage_tooltip(
    context: Option<ContextSnapshot>,
    quota_fraction: Option<f32>,
    quota_label: Option<&str>,
) -> String {
    let context_clause = match context {
        Some(ContextSnapshot {
            tokens: Some(tokens),
            window: Some(window),
        }) if window > 0 => {
            let fraction = (tokens as f32 / window as f32).clamp(0.0, 1.0);
            format!(
                "Context {:.0}% · {tokens} / {window} tokens",
                fraction * 100.0
            )
        }
        Some(snapshot) => match snapshot.fraction() {
            Some(fraction) => {
                format!("Context {:.0}%", (fraction as f32).clamp(0.0, 1.0) * 100.0)
            }
            None => "Context".to_string(),
        },
        None => "Context".to_string(),
    };
    let label = quota_label
        .filter(|label| !label.is_empty())
        .unwrap_or("5-hour limit");
    let quota_clause = match quota_fraction {
        Some(fraction) => format!("{label} {:.0}%", fraction.clamp(0.0, 1.0) * 100.0),
        None => format!("{label} unavailable"),
    };
    format!("{context_clause} · {quota_clause}")
}

pub(crate) fn usage_tone(fraction: f32) -> UsageTone {
    if fraction >= USAGE_DANGER {
        UsageTone::Danger
    } else if fraction >= USAGE_WARNING {
        UsageTone::Warning
    } else {
        UsageTone::Calm
    }
}

/// The one-color provider mark. `brand_rgb` is ignored on purpose (BR-18, 07 §16).
pub(crate) fn monochrome_logo(logo_mono: IconName, _brand_rgb: Option<u32>) -> IconName {
    logo_mono
}

pub(crate) fn provider_logo(kind: &AgentProfileId, cx: &App) -> IconName {
    let registry = agent_spi::agent_registry(cx);
    let logo = registry
        .get(kind)
        .map(|descriptor| monochrome_logo(descriptor.logo_mono, descriptor.brand_rgb))
        .unwrap_or_else(|| registry.icon(kind));
    logo
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use settings::Settings as _;

    fn claude() -> AgentProfileId {
        AgentProfileId::new("claude_code")
    }

    fn codex() -> AgentProfileId {
        AgentProfileId::new("codex")
    }

    fn entry(
        handle: &str,
        provider: AgentProfileId,
        phase: SessionPhase,
        updated_at: i64,
    ) -> RailEntry {
        RailEntry {
            handle: SessionHandle(handle.to_string().into()),
            provider,
            phase,
            pending_review: 0,
            finished_while_away: false,
            updated_at,
        }
    }

    fn crashed() -> SessionPhase {
        SessionPhase::Crashed {
            exit_code: Some(1),
            at: chrono::Utc::now(),
            output_tail: Vec::new(),
        }
    }

    #[test]
    fn sessions_of_one_provider_collapse_into_one_avatar() {
        let providers = [
            (claude(), OrbitAvatarState::Idle),
            (codex(), OrbitAvatarState::Idle),
        ];
        let mut reviewed = entry("claude-idle", claude(), SessionPhase::Ready, 30);
        reviewed.pending_review = 2;
        let sessions = [
            reviewed,
            entry("claude-working", claude(), SessionPhase::Working, 10),
            entry("claude-working-newer", claude(), SessionPhase::Working, 20),
            entry("codex-waiting", codex(), SessionPhase::WaitingInput, 5),
        ];
        let entries = collapse_by_provider(&providers, &sessions);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].provider, claude());
        assert_eq!(entries[0].state, OrbitAvatarState::Running);
        assert_eq!(entries[0].session_count, 3);
        assert_eq!(entries[0].pending_review, 2);
        assert_eq!(
            entries[0].target,
            Some(SessionHandle("claude-working-newer".into()))
        );
        assert_eq!(entries[1].state, OrbitAvatarState::NeedsYou);
        assert_eq!(
            entries[1].target,
            Some(SessionHandle("codex-waiting".into()))
        );
    }

    #[test]
    fn most_urgent_session_wins_the_avatar() {
        let providers = [(claude(), OrbitAvatarState::Idle)];
        let mut done = entry("done", claude(), SessionPhase::Ready, 90);
        done.finished_while_away = true;
        let mut sessions = vec![entry("idle", claude(), SessionPhase::Ready, 99), done];
        let state = |sessions: &[RailEntry]| collapse_by_provider(&providers, sessions)[0].state;
        assert_eq!(state(&sessions), OrbitAvatarState::Done);
        sessions.push(entry("working", claude(), SessionPhase::Working, 1));
        assert_eq!(state(&sessions), OrbitAvatarState::Running);
        sessions.push(entry("sign-in", claude(), SessionPhase::NeedsAuth, 1));
        assert_eq!(state(&sessions), OrbitAvatarState::NeedsSignIn);
        sessions.push(entry("crashed", claude(), crashed(), 1));
        assert_eq!(state(&sessions), OrbitAvatarState::Error);
        sessions.push(entry("waiting", claude(), SessionPhase::WaitingInput, 0));
        assert_eq!(state(&sessions), OrbitAvatarState::NeedsYou);
        assert_eq!(
            collapse_by_provider(&providers, &sessions)[0].target,
            Some(SessionHandle("waiting".into()))
        );
    }

    #[test]
    fn provider_without_sessions_keeps_its_availability_state() {
        let providers = [
            (claude(), OrbitAvatarState::Idle),
            (codex(), OrbitAvatarState::NeedsSignIn),
        ];
        let sessions = [entry("codex-idle", codex(), SessionPhase::Ready, 1)];
        let entries = collapse_by_provider(&providers, &sessions);
        assert_eq!(entries[0].target, None);
        assert_eq!(entries[0].session_count, 0);
        assert_eq!(entries[1].state, OrbitAvatarState::NeedsSignIn);
    }

    #[test]
    fn unlisted_provider_with_a_session_still_gets_an_avatar() {
        let providers = [(claude(), OrbitAvatarState::Idle)];
        let sessions = [entry("codex-working", codex(), SessionPhase::Working, 1)];
        let entries = collapse_by_provider(&providers, &sessions);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[1].provider, codex());
        assert_eq!(entries[1].state, OrbitAvatarState::Running);
    }

    #[test]
    fn availability_decides_who_is_on_the_rail() {
        assert_eq!(
            availability_state(&ProviderAvailability::NeedsAuth {
                login_command: None
            }),
            Some(OrbitAvatarState::NeedsSignIn)
        );
        assert_eq!(
            availability_state(&ProviderAvailability::NotInstalled {
                install_command: None,
                guide_url: None,
            }),
            None
        );
        assert_eq!(
            availability_state(&ProviderAvailability::Detecting),
            Some(OrbitAvatarState::Idle)
        );
    }

    fn provider_entries(count: usize) -> Vec<ProviderEntry> {
        (0..count)
            .map(|index| ProviderEntry {
                provider: AgentProfileId::new(format!("agent-{index}")),
                state: OrbitAvatarState::Idle,
                pending_review: 0,
                session_count: 0,
                target: None,
            })
            .collect()
    }

    #[test]
    fn rail_keeps_eight_avatars_and_counts_the_rest() {
        let (visible, overflow) = arrange_providers(provider_entries(8), None);
        assert_eq!(visible.len(), 8);
        assert!(overflow.is_empty());
        let (visible, overflow) = arrange_providers(provider_entries(11), None);
        assert_eq!(visible.len(), 8);
        assert_eq!(super::super::scene::overflow_label(overflow.len()), "+3");
        assert_eq!(visible[0].provider, AgentProfileId::new("agent-0"));
        assert_eq!(overflow[0].provider, AgentProfileId::new("agent-8"));
    }

    #[test]
    fn overflowing_rail_keeps_urgent_and_selected_providers_visible() {
        let mut entries = provider_entries(10);
        entries[9].state = OrbitAvatarState::NeedsYou;
        let selected = AgentProfileId::new("agent-8");
        let (visible, overflow) = arrange_providers(entries, Some(&selected));
        let visible: Vec<_> = visible.iter().map(|entry| entry.provider.clone()).collect();
        assert!(visible.contains(&AgentProfileId::new("agent-9")));
        assert!(visible.contains(&selected));
        assert_eq!(visible[2], AgentProfileId::new("agent-0"));
        assert_eq!(overflow.len(), 2);
        assert_eq!(overflow[0].provider, AgentProfileId::new("agent-6"));
    }

    #[test]
    fn session_state_follows_phase_and_never_a_brand_color() {
        assert_eq!(
            session_state(&SessionPhase::Working, false),
            OrbitAvatarState::Running
        );
        assert_eq!(
            session_state(&SessionPhase::WaitingInput, false),
            OrbitAvatarState::NeedsYou
        );
        assert_eq!(
            session_state(&SessionPhase::NeedsAuth, false),
            OrbitAvatarState::NeedsSignIn
        );
        assert_eq!(
            session_state(
                &SessionPhase::Offline {
                    previous: Box::new(SessionPhase::Ready),
                },
                false
            ),
            OrbitAvatarState::Unavailable
        );
        assert_eq!(session_state(&crashed(), false), OrbitAvatarState::Error);
        assert_eq!(
            session_state(&SessionPhase::Ready, true),
            OrbitAvatarState::Done
        );
        assert_eq!(
            monochrome_logo(IconName::AgentClaude, Some(0xD97757)),
            IconName::AgentClaude
        );
    }

    #[test]
    fn usage_ring_warns_at_the_design_thresholds() {
        assert_eq!(usage_tone(0.5), UsageTone::Calm);
        assert_eq!(usage_tone(0.75), UsageTone::Warning);
        assert_eq!(usage_tone(0.9), UsageTone::Danger);
    }

    #[test]
    fn quota_under_half_does_not_replace_the_context_arc() {
        assert_eq!(
            displayed_usage_arc(Some(0.4), Some(0.25)),
            UsageArc::Context(0.25)
        );
        assert_eq!(displayed_usage_arc(Some(0.4), None), UsageArc::TrackOnly);
        assert_eq!(
            displayed_usage_arc(Some(0.8), Some(0.25)),
            UsageArc::Quota(0.8)
        );
    }

    #[test]
    fn usage_tooltip_names_context_and_the_quota_window() {
        let text = usage_tooltip(
            Some(ContextSnapshot {
                tokens: Some(124_000),
                window: Some(200_000),
            }),
            Some(0.41),
            None,
        );
        assert!(text.contains("Context 62%"), "{text}");
        assert!(text.contains("124000 / 200000 tokens"), "{text}");
        assert!(text.contains("5-hour limit 41%"), "{text}");
    }

    #[gpui::test]
    fn provider_logo_stays_monochrome_when_a_brand_color_is_registered(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::init_test_agents(cx);
            let kind = plugin_agent_claude::CLAUDE_CODE_PROFILE_ID;
            let registry = agent_spi::agent_registry(cx);
            let descriptor = registry.get(&kind).expect("claude descriptor");
            assert!(descriptor.brand_rgb.is_some());
            assert_eq!(provider_logo(&kind, cx), descriptor.logo_mono);
        });
    }

    #[gpui::test]
    fn changing_one_sessions_mode_leaves_the_other(cx: &mut TestAppContext) {
        let directory = tempfile::tempdir().expect("tempdir");
        let store = crate::session::tests::new_store(directory.path(), cx);
        let (first, second) = store.update(cx, |store, cx| {
            let cwd = directory.path().to_path_buf();
            let kind = plugin_agent_claude::CLAUDE_CODE_PROFILE_ID;
            let first = store.create_session(kind.clone(), cwd.clone(), cx);
            let second = store.create_session(kind, cwd, cx);
            (first, second)
        });
        first.update(cx, |session, cx| {
            session.set_agent_mode(agent_spi::AgentMode::Ask, cx)
        });
        assert_eq!(
            first.read_with(cx, |session, _| session.agent_mode()),
            agent_spi::AgentMode::Ask
        );
        assert_eq!(
            second.read_with(cx, |session, _| session.agent_mode()),
            agent_spi::AgentMode::Edit
        );
    }

    #[gpui::test]
    fn session_limit_defaults_to_four_and_queue(cx: &mut TestAppContext) {
        cx.update(|cx| {
            if !cx.has_global::<settings::SettingsStore>() {
                let settings = settings::SettingsStore::test(cx);
                cx.set_global(settings);
            }
            let settings = crate::AgentChatSettings::get_global(cx);
            assert_eq!(
                settings.max_concurrent_sessions,
                DEFAULT_CONCURRENT_SESSIONS
            );
            assert_eq!(
                settings.when_session_limit_reached,
                crate::agent_chat_settings::SessionLimitBehavior::Queue
            );
        });
    }
}
