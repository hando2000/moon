use agent_spi::{AgentProfileId, SessionHandle, SessionPhase};
use gpui::{App, SharedString};
use ui::{AgentAvatarState, IconName};

/// Orbit rail width (07 §6).
pub(crate) const RAIL_WIDTH_PX: f32 = 44.0;
/// Orbit panel header height (C.9.1).
pub(crate) const HEADER_HEIGHT_PX: f32 = 44.0;
/// Avatar disc on the rail (C.5.6).
pub(crate) const RAIL_AVATAR_PX: f32 = 28.0;
/// Avatar disc in the panel header (C.9.1).
pub(crate) const HEADER_AVATAR_PX: f32 = 20.0;
/// Square slot around a rail avatar.
pub(crate) const RAIL_SLOT_PX: f32 = 36.0;
/// Avatars shown before the overflow chip (C.5.6).
pub(crate) const MAX_RAIL_AVATARS: usize = 8;
/// Default Orbit panel width (07 §6).
pub(crate) const PANEL_WIDTH_PX: f32 = 400.0;
/// Minimum Orbit panel width.
pub(crate) const PANEL_MIN_PX: f32 = 320.0;
/// Q8 / BR-20. Subagents are not sessions, so they never increment this.
#[cfg(test)]
pub(crate) const DEFAULT_CONCURRENT_SESSIONS: u8 = 4;

/// How full a usage ring is before it leaves the calm tone (C.9.1).
const USAGE_WARNING: f32 = 0.75;
const USAGE_DANGER: f32 = 0.90;

#[derive(Clone, Debug)]
pub(crate) struct RailEntry {
    pub handle: SessionHandle,
    pub provider: AgentProfileId,
    pub title: SharedString,
    pub phase: SessionPhase,
    pub pending_review: usize,
    pub finished_while_away: bool,
    pub queued: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum UsageTone {
    Calm,
    Warning,
    Danger,
}

/// Running and waiting sessions stay at the top of the rail.
pub(crate) fn activity_rank(phase: &SessionPhase) -> u8 {
    match phase {
        SessionPhase::WaitingInput | SessionPhase::NeedsAuth => 0,
        SessionPhase::Working | SessionPhase::WarmingUp => 1,
        SessionPhase::RateLimited { .. } | SessionPhase::Crashed { .. } => 2,
        SessionPhase::Ready | SessionPhase::Offline { .. } | SessionPhase::Restricted => 3,
    }
}

/// At most [`MAX_RAIL_AVATARS`] stay visible; the rest become the overflow chip.
pub(crate) fn arrange_rail(mut entries: Vec<RailEntry>) -> (Vec<RailEntry>, Vec<RailEntry>) {
    entries.sort_by(|left, right| {
        activity_rank(&left.phase)
            .cmp(&activity_rank(&right.phase))
            .then_with(|| left.title.cmp(&right.title))
    });
    if entries.len() <= MAX_RAIL_AVATARS {
        return (entries, Vec::new());
    }
    let overflow = entries.split_off(MAX_RAIL_AVATARS);
    (entries, overflow)
}

/// Maps a session phase onto the monochrome avatar. Color comes from this state, never from
/// `brand_rgb` (BR-18). A queued session that is not running uses the static paused mark (Q8).
pub(crate) fn avatar_state(
    phase: &SessionPhase,
    pending_review: usize,
    finished_while_away: bool,
    queued: bool,
) -> AgentAvatarState {
    match phase {
        SessionPhase::Working | SessionPhase::WarmingUp => AgentAvatarState::Running,
        SessionPhase::WaitingInput | SessionPhase::NeedsAuth => AgentAvatarState::NeedsYou,
        SessionPhase::Crashed { .. } | SessionPhase::RateLimited { .. } => AgentAvatarState::Error,
        SessionPhase::Offline { .. } | SessionPhase::Restricted => AgentAvatarState::Idle,
        SessionPhase::Ready if queued => AgentAvatarState::Paused,
        SessionPhase::Ready if finished_while_away && pending_review == 0 => AgentAvatarState::Done,
        SessionPhase::Ready => AgentAvatarState::Idle,
    }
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

    fn entry(title: &str, phase: SessionPhase) -> RailEntry {
        RailEntry {
            handle: SessionHandle(title.into()),
            provider: AgentProfileId::new("claude_code"),
            title: title.into(),
            phase,
            pending_review: 0,
            finished_while_away: false,
            queued: false,
        }
    }

    #[test]
    fn orbit_measures_follow_the_design() {
        assert_eq!(RAIL_WIDTH_PX, 44.0);
        assert_eq!(HEADER_HEIGHT_PX, 44.0);
        assert_eq!(RAIL_AVATAR_PX, 28.0);
        assert_eq!(HEADER_AVATAR_PX, 20.0);
        assert_eq!(RAIL_SLOT_PX, 36.0);
        assert_eq!(MAX_RAIL_AVATARS, 8);
        assert_eq!(PANEL_WIDTH_PX, 400.0);
        assert_eq!(PANEL_MIN_PX, 320.0);
        assert_eq!(DEFAULT_CONCURRENT_SESSIONS, 4);
    }

    #[test]
    fn rail_keeps_eight_avatars_and_counts_the_rest() {
        let entries: Vec<_> = (0..10)
            .map(|index| entry(&format!("chat-{index}"), SessionPhase::Ready))
            .collect();
        let (visible, overflow) = arrange_rail(entries);
        assert_eq!(visible.len(), 8);
        assert_eq!(overflow.len(), 2);
    }

    #[test]
    fn waiting_sessions_sort_ahead_of_idle_ones() {
        let entries = vec![
            entry("later", SessionPhase::Ready),
            entry("needs-you", SessionPhase::WaitingInput),
            entry("running", SessionPhase::Working),
        ];
        let (visible, overflow) = arrange_rail(entries);
        assert!(overflow.is_empty());
        assert_eq!(visible[0].title.as_ref(), "needs-you");
        assert_eq!(visible[1].title.as_ref(), "running");
        assert_eq!(visible[2].title.as_ref(), "later");
    }

    #[test]
    fn avatar_state_follows_phase_and_never_a_brand_color() {
        assert_eq!(
            avatar_state(&SessionPhase::Working, 0, false, false),
            AgentAvatarState::Running
        );
        assert_eq!(
            avatar_state(&SessionPhase::WaitingInput, 0, false, false),
            AgentAvatarState::NeedsYou
        );
        assert_eq!(
            avatar_state(&SessionPhase::NeedsAuth, 0, false, false),
            AgentAvatarState::NeedsYou
        );
        assert_eq!(
            avatar_state(
                &SessionPhase::Crashed {
                    exit_code: Some(1),
                    at: chrono::Utc::now(),
                    output_tail: Vec::new(),
                },
                0,
                false,
                false
            ),
            AgentAvatarState::Error
        );
        assert_eq!(
            avatar_state(&SessionPhase::Ready, 0, false, true),
            AgentAvatarState::Paused
        );
        assert_eq!(
            avatar_state(&SessionPhase::Ready, 0, true, false),
            AgentAvatarState::Done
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
