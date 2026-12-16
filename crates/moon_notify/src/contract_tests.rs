use std::time::{Duration, Instant};

use smallvec::smallvec;

use crate::{Channel, ChannelRouter, Notice, NoticeKind, NoticeSource, RouteContext};

pub fn routing_table(router: &dyn ChannelRouter) {
    let notice = |kind| Notice {
        source: NoticeSource::Moon,
        kind,
        title: "contract".into(),
        body: None,
        actions: smallvec![],
        dedupe_key: None,
        target: None,
        created_at: Instant::now(),
    };
    let focused_visible = RouteContext {
        app_focused: true,
        orbit_visible: true,
        session_visible: true,
        run_duration: Some(Duration::from_secs(1)),
    };
    let focused_hidden = RouteContext {
        orbit_visible: false,
        session_visible: false,
        ..focused_visible
    };
    let unfocused = RouteContext {
        app_focused: false,
        ..focused_hidden
    };
    for kind in [NoticeKind::AgentNeedsYou, NoticeKind::AgentDone] {
        let notice = notice(kind);
        assert!(
            router
                .route(&notice, &focused_visible)
                .channels
                .contains(&Channel::Inline)
        );
        assert!(
            router
                .route(&notice, &focused_hidden)
                .channels
                .contains(&Channel::Toast)
        );
        assert!(
            router
                .route(&notice, &unfocused)
                .channels
                .contains(&Channel::System)
        );
    }
    let error = notice(NoticeKind::AgentError);
    let route = router.route(&error, &focused_visible);
    assert!(route.channels.contains(&Channel::Inline));
    assert!(route.channels.contains(&Channel::Toast));
    assert!(route.auto_dismiss.is_none());
    let mut update = notice(NoticeKind::Info);
    update.source = NoticeSource::Update;
    assert_eq!(router.route(&update, &focused_hidden).auto_dismiss, None);
    assert!(router.route(&update, &unfocused).channels.is_empty());
    let mut lsp = notice(NoticeKind::Info);
    lsp.source = NoticeSource::Lsp {
        name: "rust-analyzer".into(),
    };
    assert!(router.route(&lsp, &unfocused).channels.is_empty());
    let info = notice(NoticeKind::Info);
    assert!(
        router
            .route(&info, &unfocused)
            .channels
            .contains(&Channel::CenterOnly)
    );
    let success = notice(NoticeKind::Success);
    assert!(
        router
            .route(&success, &unfocused)
            .channels
            .contains(&Channel::CenterOnly)
    );
    assert_eq!(
        router.route(&info, &focused_hidden).auto_dismiss,
        Some(Duration::from_secs(5))
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{DefaultChannelRouter, NoticeAction, NoticeActionStyle, Sound};

    gpui::actions!(notice_contract_test, [Dismiss]);

    #[test]
    fn action_extends_info_toast_duration() {
        let notice = Notice {
            source: NoticeSource::Lsp {
                name: "server".into(),
            },
            kind: NoticeKind::Info,
            title: "ready".into(),
            body: None,
            actions: smallvec![NoticeAction {
                label: "Dismiss".into(),
                action: Box::new(Dismiss),
                style: NoticeActionStyle::Secondary,
                keybinding_context: None
            }],
            dedupe_key: None,
            target: None,
            created_at: Instant::now(),
        };
        let context = RouteContext {
            app_focused: true,
            orbit_visible: false,
            session_visible: false,
            run_duration: None,
        };
        assert_eq!(
            DefaultChannelRouter.route(&notice, &context).auto_dismiss,
            Some(Duration::from_secs(8))
        );
    }

    #[test]
    fn agent_routes_and_sounds_follow_visibility_and_duration() {
        let router = DefaultChannelRouter;
        let context = RouteContext {
            app_focused: true,
            orbit_visible: true,
            session_visible: true,
            run_duration: Some(Duration::from_secs(20)),
        };
        for (kind, sound) in [
            (NoticeKind::AgentNeedsYou, Sound::AgentInput),
            (NoticeKind::AgentDone, Sound::AgentDone),
            (NoticeKind::AgentError, Sound::AgentError),
        ] {
            let notice = Notice {
                source: NoticeSource::Moon,
                kind,
                title: "contract".into(),
                body: None,
                actions: smallvec![],
                dedupe_key: None,
                target: None,
                created_at: Instant::now(),
            };
            assert_eq!(router.route(&notice, &context).sound, None);
            let long_run = RouteContext {
                run_duration: Some(Duration::from_secs(21)),
                ..context
            };
            assert_eq!(router.route(&notice, &long_run).sound, Some(sound));
            let background = RouteContext {
                app_focused: false,
                ..context
            };
            let route = router.route(&notice, &background);
            assert_eq!(route.channels.as_slice(), &[Channel::System]);
            assert_eq!(route.sound, Some(sound));
        }
    }
}
