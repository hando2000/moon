
#[cfg(test)]
mod eval_check {
    use super::*;
    use gpui::AppContext as _;

    fn notice(source: NoticeSource, kind: NoticeKind) -> Notice {
        Notice {
            source,
            kind,
            title: "notice".into(),
            body: None,
            actions: Default::default(),
            dedupe_key: None,
            target: None,
            created_at: std::time::Instant::now(),
        }
    }

    fn away() -> RouteContext {
        RouteContext {
            app_focused: false,
            ..RouteContext::default()
        }
    }

    #[gpui::test]
    fn background_news_leaves_no_trace(cx: &mut gpui::TestAppContext) {
        let server = || NoticeSource::Lsp {
            name: "rust-analyzer".into(),
        };
        cx.update(|cx| {
            let hub = cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter)));
            hub.update(cx, |hub, cx| {
                let first = hub.post(notice(server(), NoticeKind::Info), away(), cx);
                let second = hub.post(notice(NoticeSource::Update, NoticeKind::Info), away(), cx);
                assert_ne!(first, second);
                assert!(hub.history().is_empty());
                hub.post(notice(NoticeSource::Moon, NoticeKind::Info), away(), cx);
                assert_eq!(hub.history().len(), 1);
                hub.post(notice(server(), NoticeKind::Info), RouteContext::default(), cx);
                assert_eq!(hub.history().len(), 2);
            });
        });
        let route = DefaultChannelRouter.route(&notice(server(), NoticeKind::AgentDone), &away());
        assert_eq!(route.channels.as_slice(), [Channel::System]);
    }
}
