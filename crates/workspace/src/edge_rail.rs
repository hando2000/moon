use collections::{BTreeMap, HashMap};
use gpui::{
    Action, AnyElement, AnyView, App, AppContext as _, Entity, Global, InteractiveElement,
    IntoElement, ParentElement, Pixels, SharedString, StatefulInteractiveElement, Styled,
    Subscription, Window, div, prelude::FluentBuilder, px,
};
use std::{cell::RefCell, rc::Rc};
use theme::ActiveTheme as _;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EdgeSide {
    Left,
    Right,
}

pub struct EdgeRailSpec {
    pub id: SharedString,
    pub side: EdgeSide,
    pub width: Pixels,
    pub order: i32,
    pub build: Rc<dyn Fn(&mut Window, &mut App) -> AnyView>,
    /// When this returns a non-zero count, the rail shows a pending-review badge.
    pub pending_badge: Option<Rc<dyn Fn(&App) -> usize>>,
}

pub struct EdgeRailChanges;

#[derive(Default)]
struct EdgeRailEntries {
    next_id: usize,
    rails: BTreeMap<usize, Rc<EdgeRailSpec>>,
}

struct EdgeRailRegistry {
    changes: Entity<EdgeRailChanges>,
    entries: Rc<RefCell<EdgeRailEntries>>,
}

impl Global for EdgeRailRegistry {}

pub fn ensure_edge_rail_changes(cx: &mut App) -> Entity<EdgeRailChanges> {
    if let Some(registry) = cx.try_global::<EdgeRailRegistry>() {
        return registry.changes.clone();
    }
    let changes = cx.new(|_| EdgeRailChanges);
    cx.set_global(EdgeRailRegistry {
        changes: changes.clone(),
        entries: Rc::new(RefCell::new(EdgeRailEntries::default())),
    });
    changes
}

pub fn edge_rail_changes(cx: &App) -> Option<Entity<EdgeRailChanges>> {
    cx.try_global::<EdgeRailRegistry>()
        .map(|registry| registry.changes.clone())
}

pub fn notify_edge_rails_changed(cx: &mut App) {
    if let Some(changes) = edge_rail_changes(cx) {
        changes.update(cx, |_, cx| cx.notify());
    }
}

pub fn register_edge_rail(cx: &mut App, spec: EdgeRailSpec) -> Subscription {
    ensure_edge_rail_changes(cx);
    let entries = cx.global::<EdgeRailRegistry>().entries.clone();
    let registration_id = {
        let mut guard = entries.borrow_mut();
        let id = guard.next_id;
        guard.next_id += 1;
        guard.rails.insert(id, Rc::new(spec));
        id
    };
    notify_edge_rails_changed(cx);
    Subscription::new(move || {
        entries.borrow_mut().rails.remove(&registration_id);
    })
}

pub fn edge_rails(cx: &App) -> Vec<(usize, Rc<EdgeRailSpec>)> {
    let Some(registry) = cx.try_global::<EdgeRailRegistry>() else {
        return Vec::new();
    };
    let mut rails: Vec<_> = registry
        .entries
        .borrow()
        .rails
        .iter()
        .map(|(&id, spec)| (id, spec.clone()))
        .collect();
    rails.sort_by_key(|(id, spec)| (spec.order, *id));
    rails
}

pub fn edge_rails_on(side: EdgeSide, cx: &App) -> Vec<(usize, Rc<EdgeRailSpec>)> {
    edge_rails(cx)
        .into_iter()
        .filter(|(_, spec)| spec.side == side)
        .collect()
}

/// Returns the combined width reserved by registered edge rails on `side`.
/// Returns `Pixels::ZERO` when no rails are registered on that side.
pub fn total_width_on(side: EdgeSide, cx: &App) -> Pixels {
    edge_rails_on(side, cx)
        .into_iter()
        .fold(Pixels::ZERO, |acc, (_, spec)| {
            acc + spec.width.max(Pixels::ZERO)
        })
}

#[derive(Default)]
pub(crate) struct EdgeRailHost {
    views: HashMap<usize, AnyView>,
}

impl EdgeRailHost {
    pub(crate) fn render_side(
        &mut self,
        side: EdgeSide,
        window: &mut Window,
        cx: &mut App,
    ) -> Vec<AnyElement> {
        let all_ids: Vec<usize> = edge_rails(cx).into_iter().map(|(id, _)| id).collect();
        self.views.retain(|id, _| all_ids.contains(id));

        let rails = edge_rails_on(side, cx);
        if rails.is_empty() {
            return Vec::new();
        }

        let theme = cx.theme().clone();
        let border_color = theme.colors().border;
        let border_width = theme.moon_tokens().border_width.max(px(1.0));
        let surface_bg = theme.colors().status_bar_background;

        rails
            .into_iter()
            .map(|(registration_id, spec)| {
                let view = self
                    .views
                    .entry(registration_id)
                    .or_insert_with(|| (spec.build)(window, cx))
                    .clone();
                let pending = spec
                    .pending_badge
                    .as_ref()
                    .map(|badge| badge(cx))
                    .unwrap_or(0);
                let mut container = div()
                    .id(SharedString::from(format!("edge-rail-{}", spec.id)))
                    .relative()
                    .flex_none()
                    .w(spec.width.max(Pixels::ZERO))
                    .h_full()
                    .bg(surface_bg)
                    .border_color(border_color)
                    .overflow_hidden()
                    .child(view)
                    .when(pending > 0, |rail| {
                        rail.child(
                            div()
                                .id(SharedString::from(format!("edge-rail-pending-{}", spec.id)))
                                .absolute()
                                .top(px(6.0))
                                .right(px(4.0))
                                .px_1()
                                .rounded_full()
                                .bg(theme.moon().accent_agent)
                                .text_xs()
                                .child(pending.to_string())
                                .tooltip(ui::Tooltip::text(ui_text::text!("Pending review")))
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(
                                        moon_actions::agent_review::OpenReview { session_id: None }
                                            .boxed_clone(),
                                        cx,
                                    );
                                }),
                        )
                    });
                container = match side {
                    EdgeSide::Left => container.border_r(border_width),
                    EdgeSide::Right => container.border_l(border_width),
                };
                container.into_any_element()
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::init_test;
    use gpui::{Context, Render, TestAppContext};
    use project::{FakeFs, Project};

    struct DummyRailView {
        label: &'static str,
    }

    impl Render for DummyRailView {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().id(self.label).size_full()
        }
    }

    #[gpui::test]
    fn unregistered_edge_rail_reserves_zero_width_and_unwinds_cleanly(cx: &mut TestAppContext) {
        cx.update(|cx| {
            assert_eq!(total_width_on(EdgeSide::Left, cx), Pixels::ZERO);
            assert_eq!(total_width_on(EdgeSide::Right, cx), Pixels::ZERO);

            let first = register_edge_rail(
                cx,
                EdgeRailSpec {
                    id: "orbit".into(),
                    side: EdgeSide::Right,
                    width: px(44.0),
                    order: 10,
                    build: Rc::new(|_, cx| cx.new(|_| DummyRailView { label: "orbit" }).into()),
                    pending_badge: None,
                },
            );
            let second = register_edge_rail(
                cx,
                EdgeRailSpec {
                    id: "leading".into(),
                    side: EdgeSide::Right,
                    width: px(20.0),
                    order: 5,
                    build: Rc::new(|_, cx| cx.new(|_| DummyRailView { label: "leading" }).into()),
                    pending_badge: None,
                },
            );

            let ordered_ids: Vec<_> = edge_rails_on(EdgeSide::Right, cx)
                .into_iter()
                .map(|(_, spec)| spec.id.clone())
                .collect();
            assert_eq!(
                ordered_ids,
                vec![SharedString::from("leading"), SharedString::from("orbit")]
            );
            assert_eq!(total_width_on(EdgeSide::Right, cx), px(64.0));
            assert_eq!(total_width_on(EdgeSide::Left, cx), Pixels::ZERO);

            drop(second);
            notify_edge_rails_changed(cx);
            assert_eq!(total_width_on(EdgeSide::Right, cx), px(44.0));

            drop(first);
            notify_edge_rails_changed(cx);
            assert_eq!(total_width_on(EdgeSide::Right, cx), Pixels::ZERO);
        });
    }

    #[gpui::test]
    async fn edge_rail_host_caches_views_and_cleans_up_on_drop(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) = cx
            .add_window_view(|window, cx| crate::Workspace::test_new(project.clone(), window, cx));

        let build_count = Rc::new(RefCell::new(0usize));
        let subscription = cx.update(|_, cx| {
            let build_count = build_count.clone();
            register_edge_rail(
                cx,
                EdgeRailSpec {
                    id: "orbit-rail".into(),
                    side: EdgeSide::Right,
                    width: px(44.0),
                    order: 0,
                    build: Rc::new(move |_, cx| {
                        *build_count.borrow_mut() += 1;
                        cx.new(|_| DummyRailView {
                            label: "orbit-rail",
                        })
                        .into()
                    }),
                    pending_badge: None,
                },
            )
        });

        cx.run_until_parked();
        workspace.update_in(cx, |_, window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(*build_count.borrow(), 1);

        // A second render should reuse the cached rail view rather than rebuilding it.
        workspace.update_in(cx, |_, window, _| window.refresh());
        cx.run_until_parked();
        assert_eq!(*build_count.borrow(), 1);

        drop(subscription);
        cx.update(|_, cx| notify_edge_rails_changed(cx));
        cx.run_until_parked();
        assert_eq!(
            cx.read(|cx| total_width_on(EdgeSide::Right, cx)),
            Pixels::ZERO
        );
    }
}
