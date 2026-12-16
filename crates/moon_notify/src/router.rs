use super::*;

pub struct DefaultChannelRouter;

impl ChannelRouter for DefaultChannelRouter {
    fn route(&self, notice: &Notice, ctx: &RouteContext) -> Route {
        let agent = notice.kind.is_agent_kind();
        let channels = if agent {
            if !ctx.app_focused {
                smallvec![Channel::System]
            } else if ctx.orbit_visible && ctx.session_visible {
                if notice.kind == NoticeKind::AgentError {
                    smallvec![Channel::Inline, Channel::Toast]
                } else {
                    smallvec![Channel::Inline]
                }
            } else {
                smallvec![Channel::Toast]
            }
        } else if !ctx.app_focused
            && matches!(
                notice.source,
                NoticeSource::Lsp { .. } | NoticeSource::Update
            )
        {
            smallvec![]
        } else if !ctx.app_focused {
            smallvec![Channel::CenterOnly]
        } else {
            smallvec![Channel::Toast]
        };
        let sound = if agent
            && (!ctx.app_focused
                || ctx
                    .run_duration
                    .is_some_and(|duration| duration > Duration::from_secs(20)))
        {
            match notice.kind {
                NoticeKind::AgentNeedsYou => Some(Sound::AgentInput),
                NoticeKind::AgentDone => Some(Sound::AgentDone),
                NoticeKind::AgentError => Some(Sound::AgentError),
                _ => None,
            }
        } else {
            None
        };
        let auto_dismiss = match (&notice.source, notice.kind) {
            (NoticeSource::Update, _) => None,
            (_, NoticeKind::AgentDone | NoticeKind::Info | NoticeKind::Success) => {
                Some(Duration::from_secs(if notice.actions.is_empty() {
                    5
                } else {
                    8
                }))
            }
            _ => None,
        };
        Route {
            channels,
            sound,
            auto_dismiss,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inactive_lsp_and_update_have_no_channels() {
        for source in [
            NoticeSource::Lsp {
                name: "server".into(),
            },
            NoticeSource::Update,
        ] {
            let notice = Notice {
                source,
                kind: NoticeKind::Info,
                title: "notice".into(),
                body: None,
                actions: smallvec![],
                dedupe_key: None,
                target: None,
                created_at: Instant::now(),
            };
            let context = RouteContext {
                app_focused: false,
                ..RouteContext::default()
            };
            assert!(
                DefaultChannelRouter
                    .route(&notice, &context)
                    .channels
                    .is_empty()
            );
        }
    }

    #[test]
    fn agent_sound_depends_on_focus_and_run_duration() {
        for (kind, expected) in [
            (NoticeKind::AgentNeedsYou, Sound::AgentInput),
            (NoticeKind::AgentDone, Sound::AgentDone),
            (NoticeKind::AgentError, Sound::AgentError),
        ] {
            let notice = Notice {
                source: NoticeSource::Moon,
                kind,
                title: "agent".into(),
                body: None,
                actions: smallvec![],
                dedupe_key: None,
                target: None,
                created_at: Instant::now(),
            };
            for (focused, duration, sound) in [
                (false, None, Some(expected)),
                (true, None, None),
                (true, Some(Duration::from_secs(20)), None),
                (true, Some(Duration::from_secs(21)), Some(expected)),
            ] {
                let context = RouteContext {
                    app_focused: focused,
                    run_duration: duration,
                    ..RouteContext::default()
                };
                assert_eq!(DefaultChannelRouter.route(&notice, &context).sound, sound);
            }
        }
    }

    #[test]
    fn agent_channel_truth_table() {
        for (kind, visible, hidden, inactive) in [
            (
                NoticeKind::AgentNeedsYou,
                vec![Channel::Inline],
                vec![Channel::Toast],
                vec![Channel::System],
            ),
            (
                NoticeKind::AgentDone,
                vec![Channel::Inline],
                vec![Channel::Toast],
                vec![Channel::System],
            ),
            (
                NoticeKind::AgentError,
                vec![Channel::Inline, Channel::Toast],
                vec![Channel::Toast],
                vec![Channel::System],
            ),
        ] {
            let notice = Notice {
                source: NoticeSource::Moon,
                kind,
                title: "agent".into(),
                body: None,
                actions: smallvec![],
                dedupe_key: None,
                target: None,
                created_at: Instant::now(),
            };
            for (context, expected) in [
                (
                    RouteContext {
                        app_focused: true,
                        orbit_visible: true,
                        session_visible: true,
                        run_duration: None,
                    },
                    visible,
                ),
                (
                    RouteContext {
                        app_focused: true,
                        orbit_visible: false,
                        session_visible: false,
                        run_duration: None,
                    },
                    hidden,
                ),
                (
                    RouteContext {
                        app_focused: false,
                        orbit_visible: false,
                        session_visible: false,
                        run_duration: None,
                    },
                    inactive,
                ),
            ] {
                assert_eq!(
                    DefaultChannelRouter
                        .route(&notice, &context)
                        .channels
                        .as_slice(),
                    expected
                );
            }
        }
    }
}

#[cfg(test)]
mod reminder_tests {
    use super::*;
    use std::{cell::Cell, rc::Rc};

    #[gpui::test]
    async fn reminder_fires_once_and_resolved_approval_is_cancelled(cx: &mut gpui::TestAppContext) {
        let count = Rc::new(Cell::new(0));
        let reminders = cx.update(|cx| cx.new(|_| ApprovalReminders::default()));
        reminders.update(cx, |reminders, cx| {
            let pending_count = count.clone();
            reminders.requested("pending".into(), Duration::from_secs(600), cx, move |_| {
                pending_count.set(pending_count.get() + 1)
            });
            let resolved_count = count.clone();
            reminders.requested("resolved".into(), Duration::from_secs(600), cx, move |_| {
                resolved_count.set(resolved_count.get() + 10)
            });
            reminders.resolved("resolved");
        });
        cx.executor().run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(599));
        cx.executor().run_until_parked();
        assert_eq!(count.get(), 0);
        cx.executor().advance_clock(Duration::from_secs(1));
        cx.executor().run_until_parked();
        assert_eq!(count.get(), 1);
        cx.executor().advance_clock(Duration::from_secs(600));
        cx.executor().run_until_parked();
        assert_eq!(count.get(), 1);
    }
}

#[derive(Default)]
pub struct ApprovalReminders {
    tasks: HashMap<String, Task<()>>,
}

impl ApprovalReminders {
    pub fn requested(
        &mut self,
        key: String,
        delay: Duration,
        cx: &mut Context<Self>,
        callback: impl FnOnce(&mut App) + 'static,
    ) {
        let timer = cx.background_executor().timer(delay);
        let task_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            timer.await;
            if let Err(error) = this.update(cx, |this, cx| {
                this.tasks.remove(&task_key);
                callback(cx);
            }) {
                log::debug!("approval reminder discarded: {error}");
            }
        });
        self.tasks.insert(key, task);
    }

    pub fn resolved(&mut self, key: &str) {
        self.tasks.remove(key);
    }
}
