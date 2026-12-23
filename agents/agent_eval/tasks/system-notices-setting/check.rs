
#[cfg(test)]
mod eval_check {
    use super::*;
    use gpui::{AppContext as _, UpdateGlobal as _};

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
    fn system_notices_can_be_turned_off(cx: &mut gpui::TestAppContext) {
        let post = |cx: &mut gpui::App| {
            let hub = cx.new(|_| NotificationHub::new(Box::new(DefaultChannelRouter)));
            hub.update(cx, |hub, cx| {
                hub.post(notice(NoticeSource::Moon, NoticeKind::AgentDone), away(), cx);
                hub.history().len()
            })
        };
        cx.update(|cx| {
            assert_eq!(post(cx), 1);
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            assert_eq!(post(cx), 1);
            for (allowed, kept) in [(false, 0), (true, 1)] {
                SettingsStore::update_global(cx, |store, cx| {
                    store.update_user_settings(cx, |content| {
                        content
                            .namespace_mut::<NotificationSettingsContent>()
                            .system_when_inactive = Some(allowed);
                    });
                });
                assert_eq!(post(cx), kept);
            }
        });
    }
}
