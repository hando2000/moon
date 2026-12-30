//! Layers that a plugin draws in place of the docks and panes, between the title bar and the
//! status bar.

use collections::{BTreeMap, HashMap};
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Entity, FocusHandle, Focusable as _,
    Global, InteractiveElement as _, IntoElement as _, ParentElement as _, SharedString,
    Styled as _, Subscription, WeakEntity, WeakFocusHandle, Window, WindowId, div,
};
use std::{cell::RefCell, rc::Rc};
use util::ResultExt as _;

use crate::Workspace;

pub struct CenterLayerSpec {
    pub id: SharedString,
    /// Label in the title bar switch, next to "Code".
    pub label: SharedString,
    pub order: i32,
    /// Built once per workspace, the first time it is shown there, and kept.
    pub build: Rc<dyn Fn(WeakEntity<Workspace>, &mut Window, &mut App) -> AnyView>,
    /// Text and click of the title bar status while this layer is registered.
    /// It is given the workspace of the title bar that asks.
    pub status: Option<Rc<dyn Fn(&WeakEntity<Workspace>, &App) -> Option<LayerStatus>>>,
}

pub struct LayerStatus {
    pub text: SharedString,
    pub needs_person: bool,
    /// Runs after the title bar has shown the layer.
    pub on_click: Rc<dyn Fn(&mut Window, &mut App)>,
}

pub struct CenterLayerChanges;

#[derive(Default)]
struct CenterLayerEntries {
    next_id: usize,
    layers: BTreeMap<usize, Rc<CenterLayerSpec>>,
    /// Kept per window, so that every workspace in a window shows the same thing.
    shown: HashMap<WindowId, SharedString>,
}

struct CenterLayerRegistry {
    changes: Entity<CenterLayerChanges>,
    entries: Rc<RefCell<CenterLayerEntries>>,
}

impl Global for CenterLayerRegistry {}

pub fn ensure_center_layer_changes(cx: &mut App) -> Entity<CenterLayerChanges> {
    if let Some(registry) = cx.try_global::<CenterLayerRegistry>() {
        return registry.changes.clone();
    }
    let changes = cx.new(|_| CenterLayerChanges);
    cx.set_global(CenterLayerRegistry {
        changes: changes.clone(),
        entries: Rc::default(),
    });
    changes
}

/// Redraws whatever shows layers. Call it when a layer's status changes.
pub fn notify_center_layers_changed(cx: &mut App) {
    if let Some(registry) = cx.try_global::<CenterLayerRegistry>() {
        registry.changes.clone().update(cx, |_, cx| cx.notify());
    }
}

pub fn register_center_layer(cx: &mut App, spec: CenterLayerSpec) -> Subscription {
    ensure_center_layer_changes(cx);
    let entries = cx.global::<CenterLayerRegistry>().entries.clone();
    let registration_id = {
        let mut guard = entries.borrow_mut();
        let id = guard.next_id;
        guard.next_id += 1;
        guard.layers.insert(id, Rc::new(spec));
        id
    };
    notify_center_layers_changed(cx);
    Subscription::new(move || {
        entries.borrow_mut().layers.remove(&registration_id);
    })
}

/// The registered layers in the order the title bar lists them.
pub fn center_layers(cx: &App) -> Vec<(usize, Rc<CenterLayerSpec>)> {
    let Some(registry) = cx.try_global::<CenterLayerRegistry>() else {
        return Vec::new();
    };
    let mut layers: Vec<_> = registry
        .entries
        .borrow()
        .layers
        .iter()
        .map(|(&id, spec)| (id, spec.clone()))
        .collect();
    layers.sort_by_key(|(id, spec)| (spec.order, *id));
    layers
}

fn registered_layer(id: &SharedString, cx: &App) -> Option<(usize, Rc<CenterLayerSpec>)> {
    center_layers(cx)
        .into_iter()
        .find(|(_, spec)| spec.id == *id)
}

fn window_layer(window: &Window, cx: &App) -> Option<SharedString> {
    cx.try_global::<CenterLayerRegistry>()?
        .entries
        .borrow()
        .shown
        .get(&window.window_handle().window_id())
        .cloned()
}

fn set_window_layer(id: Option<SharedString>, window: &Window, cx: &App) {
    let Some(registry) = cx.try_global::<CenterLayerRegistry>() else {
        return;
    };
    let window_id = window.window_handle().window_id();
    let shown = &mut registry.entries.borrow_mut().shown;
    match id {
        Some(id) => shown.insert(window_id, id),
        None => shown.remove(&window_id),
    };
}

#[derive(Default)]
struct BuiltLayer {
    view: Option<AnyView>,
    focus: Option<WeakFocusHandle>,
}

pub(crate) struct CenterLayerHost {
    shown: Option<SharedString>,
    focus_handle: FocusHandle,
    /// Keyed by registration, so a layer registered again is built again.
    layers: HashMap<usize, BuiltLayer>,
    code_focus: Option<WeakFocusHandle>,
}

impl CenterLayerHost {
    pub(crate) fn new(cx: &mut App) -> Self {
        Self {
            shown: None,
            focus_handle: cx.focus_handle(),
            layers: HashMap::default(),
            code_focus: None,
        }
    }

    /// Where the workspace's focus belongs while a layer covers the panes.
    pub(crate) fn covering_focus_handle(&self) -> Option<FocusHandle> {
        self.shown.as_ref().map(|_| self.focus_handle.clone())
    }
}

impl Workspace {
    /// Shows the registered layer `id` in place of the docks and panes, or Code for `None`.
    /// The docks and panes stay alive while a layer covers them.
    pub fn show_center_layer(
        &mut self,
        id: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = &id
            && registered_layer(id, cx).is_none()
        {
            log::error!("no center layer is registered as {id}");
            return;
        }
        set_window_layer(id.clone(), window, cx);
        self.apply_center_layer(id, window, cx);
    }

    pub fn shown_center_layer(&self) -> Option<&SharedString> {
        self.center_layer.shown.as_ref()
    }

    /// The one rule for going back to Code: the person has asked to see or use something in the
    /// docks or panes of the project on screen, by opening an item with focus, focusing a panel
    /// or a pane, or opening a dock. So nothing asked of a covered dock closes it, and the focus
    /// never stays on something covered. Restoring saved tabs, a pane that closes, and anything
    /// in a project that is off screen ask for nothing.
    pub(crate) fn leave_center_layer(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.owns_window_chrome() {
            return;
        }
        // Even when this workspace has not caught up with what its window shows.
        set_window_layer(None, window, cx);
        if self.center_layer.focus_handle.contains_focused(window, cx) {
            // Nothing in Code has taken the focus, so give it back where it was.
            self.apply_center_layer(None, window, cx);
        } else if self.center_layer.shown.take().is_some() {
            cx.notify();
        }
    }

    /// Where the workspace's focus was last in the layer that covers it.
    pub(crate) fn layer_focus_handle(&self, cx: &App) -> Option<FocusHandle> {
        let covering = self.center_layer.covering_focus_handle()?;
        let remembered = self
            .shown_registration(cx)
            .and_then(|(id, _)| self.center_layer.layers.get(&id)?.focus.as_ref()?.upgrade());
        Some(remembered.unwrap_or(covering))
    }

    /// Handles the focus having landed on something that was not drawn. That is where every way
    /// of focusing a covered pane, dock or panel leaves it, whichever command took it there.
    /// Returns false to leave the workspace's usual recovery to run.
    pub(crate) fn recover_covered_focus(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        // Every workspace of the window is told. Where layers exist, one off screen stays put.
        if !self.owns_window_chrome() {
            return !center_layers(cx).is_empty();
        }
        if self.center_layer.shown.is_none() {
            return false;
        }
        let asked_for = !self.restoring_workspace
            && window
                .focused(cx)
                .is_some_and(|focused| self.is_focus_in_code(&focused, cx));
        if asked_for {
            self.leave_center_layer(window, cx);
        } else {
            let wrapper = &self.center_layer.focus_handle;
            // Back to the last place in the layer that is still drawn.
            let target = self
                .layer_focus_handle(cx)
                .into_iter()
                .chain(window.focus_lost_restore_target(cx))
                .find(|target| wrapper.contains(target, window))
                .unwrap_or_else(|| wrapper.clone());
            window.focus(&target, cx);
        }
        // Nothing redraws for a focus moved from here, and GPUI reports the next loss only once
        // it has drawn this one somewhere. A notify made now, while drawing, is dropped.
        cx.defer_in(window, |_, _, cx| cx.notify());
        true
    }

    fn is_focus_in_code(&self, focus: &FocusHandle, cx: &App) -> bool {
        let docks = self.all_docks();
        let panels = docks.map(|dock| dock.read(cx).active_panel());
        let panel_panes = panels
            .into_iter()
            .flatten()
            .filter_map(|panel| panel.pane(cx));
        docks.iter().any(|dock| dock.focus_handle(cx) == *focus)
            || panels.into_iter().flatten().any(|panel| {
                panel.activation_focus_handle(cx) == *focus
                    || panel.panel_focus_handle(cx) == *focus
            })
            || self.panes.iter().cloned().chain(panel_panes).any(|pane| {
                let pane = pane.read(cx);
                pane.focus_handle(cx) == *focus
                    || pane
                        .active_item()
                        .is_some_and(|item| item.item_focus_handle(cx) == *focus)
            })
    }

    fn apply_center_layer(
        &mut self,
        id: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.center_layer.shown == id {
            return;
        }
        self.remember_focus(window, cx);
        self.center_layer.shown = id;

        let shown = self.shown_registration(cx);
        if let Some((registration_id, spec)) = shown {
            let layer = self.center_layer.layers.entry(registration_id).or_default();
            let focus = layer
                .focus
                .as_ref()
                .and_then(WeakFocusHandle::upgrade)
                .unwrap_or_else(|| self.center_layer.focus_handle.clone());
            let unbuilt = layer.view.is_none();
            window.focus(&focus, cx);
            if unbuilt {
                self.build_center_layer(registration_id, spec, window, cx);
            }
        } else {
            let focus = self
                .center_layer
                .code_focus
                .as_ref()
                .and_then(WeakFocusHandle::upgrade)
                .unwrap_or_else(|| self.fallback_focus_handle(window, cx));
            window.focus(&focus, cx);
        }
        cx.notify();
    }

    fn shown_registration(&self, cx: &App) -> Option<(usize, Rc<CenterLayerSpec>)> {
        registered_layer(self.center_layer.shown.as_ref()?, cx)
    }

    fn remember_focus(&mut self, window: &Window, cx: &App) {
        let Some(focused) = window.focused(cx) else {
            return;
        };
        // The switch in the title bar is not a place to come back to.
        if self.titlebar_focus_handle.contains(&focused, window) {
            return;
        }
        if self.center_layer.shown.is_none() {
            self.center_layer.code_focus = Some(focused.downgrade());
        } else if self.center_layer.focus_handle.contains(&focused, window)
            && let Some((registration_id, _)) = self.shown_registration(cx)
            // Only what has been built: the entry is what says a view is on its way.
            && let Some(layer) = self.center_layer.layers.get_mut(&registration_id)
        {
            layer.focus = Some(focused.downgrade());
        }
    }

    fn build_center_layer(
        &self,
        registration_id: usize,
        spec: Rc<CenterLayerSpec>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.weak_self.clone();
        // Deferred past this update, so that `build` may read the workspace.
        window.defer(cx, move |window, cx| {
            let wanted = workspace.read_with(cx, |workspace, _| {
                workspace
                    .center_layer
                    .layers
                    .get(&registration_id)
                    .is_some_and(|layer| layer.view.is_none())
            });
            if !matches!(wanted, Ok(true)) {
                return;
            }
            let view = (spec.build)(workspace.clone(), window, cx);
            workspace
                .update(cx, |workspace, cx| {
                    let layer = workspace
                        .center_layer
                        .layers
                        .entry(registration_id)
                        .or_default();
                    layer.view = Some(view);
                    cx.notify();
                })
                .log_err();
        });
    }

    /// The element that covers the docks and panes, or `None` to draw them.
    pub(crate) fn render_center_layer(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // Another workspace of this window may have switched, or the shown layer may be gone.
        let wanted = window_layer(window, cx).filter(|id| registered_layer(id, cx).is_some());
        if wanted != self.center_layer.shown {
            cx.defer_in(window, |this, window, cx| {
                let wanted =
                    window_layer(window, cx).filter(|id| registered_layer(id, cx).is_some());
                set_window_layer(wanted.clone(), window, cx);
                this.apply_center_layer(wanted, window, cx);
            });
        }
        // Kept up to date while drawing, so that switching projects, or switching from the title
        // bar by keyboard, can come back to it.
        self.remember_focus(window, cx);
        if !self.center_layer.layers.is_empty() {
            let registered: Vec<usize> = center_layers(cx).into_iter().map(|(id, _)| id).collect();
            self.center_layer
                .layers
                .retain(|id, _| registered.contains(id));
        }

        let (registration_id, spec) = self.shown_registration(cx)?;
        // Registered again while it was up, as a reloaded plugin does.
        if !self.center_layer.layers.contains_key(&registration_id) {
            self.center_layer
                .layers
                .insert(registration_id, BuiltLayer::default());
            self.build_center_layer(registration_id, spec, window, cx);
        }
        let view = self
            .center_layer
            .layers
            .get(&registration_id)
            .and_then(|layer| layer.view.clone());
        // The status bar stays in view, and its panel buttons focus a dock before they dispatch,
        // which reaches the workspace only if the dock's focus handle is somewhere in the window.
        let covered_docks = self
            .all_docks()
            .map(|dock| div().track_focus(&dock.focus_handle(cx)));
        Some(
            div()
                .flex_1()
                .w_full()
                .min_h_0()
                .overflow_hidden()
                .child(
                    div()
                        .id("center-layer")
                        .debug_selector(|| "center-layer".into())
                        .track_focus(&self.center_layer.focus_handle)
                        .size_full()
                        .children(view),
                )
                .children(covered_docks)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ActivatePane, ActivatePaneLeft, AppState, FocusPreviousPart, OpenMode, OpenOptions,
        SplitDirection, ToggleAllDocks, ToggleLeftDock,
        dock::{
            DockPosition, PanelEvent, activate_panel_button, test::TestPanel, test::ToggleTestPanel,
        },
        item::test::TestItem,
        persistence::{
            WorkspaceDb,
            model::{
                SerializedItem, SerializedPane, SerializedPaneGroup, SerializedWorkspace,
                SerializedWorkspaceLocation,
            },
        },
        register_serializable_item,
        tests::init_test,
    };
    use gpui::{Action as _, Render, TestAppContext, VisualTestContext};
    use project::{FakeFs, Project};
    use std::cell::Cell;
    use util::path_list::PathList;

    struct LayerView {
        input: FocusHandle,
    }

    impl Render for LayerView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui::IntoElement {
            div().size_full().child(div().track_focus(&self.input))
        }
    }

    #[derive(Clone, Default)]
    struct Built {
        count: Rc<Cell<usize>>,
        view: Rc<RefCell<Option<Entity<LayerView>>>>,
    }

    fn spec(id: &'static str, order: i32, built: &Built) -> CenterLayerSpec {
        let built = built.clone();
        CenterLayerSpec {
            id: id.into(),
            label: id.into(),
            order,
            build: Rc::new(move |workspace, _, cx| {
                // Reading the workspace here must not panic.
                if let Some(workspace) = workspace.upgrade() {
                    workspace.read(cx).project();
                }
                built.count.set(built.count.get() + 1);
                let view = cx.new(|cx| LayerView {
                    input: cx.focus_handle(),
                });
                *built.view.borrow_mut() = Some(view.clone());
                view.into()
            }),
            status: None,
        }
    }

    async fn workspace_with_item(
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, Entity<TestItem>, &mut VisualTestContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        // A window as the app makes them, which is what carries the workspace's actions.
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            crate::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        let item = workspace.update_in(cx, |workspace, window, cx| {
            let item = cx.new(TestItem::new);
            workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx);
            item
        });
        cx.run_until_parked();
        (workspace, item, cx)
    }

    fn show(workspace: &Entity<Workspace>, id: Option<&'static str>, cx: &mut VisualTestContext) {
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.show_center_layer(id.map(SharedString::from), window, cx)
        });
        cx.run_until_parked();
    }

    fn shown(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<SharedString> {
        workspace.read_with(cx, |workspace, _| workspace.shown_center_layer().cloned())
    }

    fn is_focused(focus: &FocusHandle, cx: &mut VisualTestContext) -> bool {
        cx.update(|window, _| focus.is_focused(window))
    }

    fn register_studio(cx: &mut VisualTestContext) -> (Built, Subscription) {
        let built = Built::default();
        let registration = cx.update(|_, cx| register_center_layer(cx, spec("studio", 0, &built)));
        (built, registration)
    }

    #[gpui::test]
    fn center_layer_registry_orders_and_unregisters(cx: &mut TestAppContext) {
        cx.update(|cx| {
            assert!(center_layers(cx).is_empty());
            let built = Built::default();
            let second = register_center_layer(cx, spec("second", 10, &built));
            let first = register_center_layer(cx, spec("first", 5, &built));
            let ids: Vec<_> = center_layers(cx)
                .into_iter()
                .map(|(_, spec)| spec.id.clone())
                .collect();
            assert_eq!(ids, ["first", "second"]);
            drop(first);
            assert_eq!(center_layers(cx).len(), 1);
            drop(second);
            assert!(center_layers(cx).is_empty());
        });
    }

    #[gpui::test]
    async fn fr_bar_01_ac1_center_layer_switching_keeps_both_sides(cx: &mut TestAppContext) {
        let (workspace, item, cx) = workspace_with_item(cx).await;
        let editor = item.read_with(cx, |item, cx| item.focus_handle(cx));
        assert!(is_focused(&editor, cx));

        let built = Built::default();
        let _registration = cx.update(|_, cx| register_center_layer(cx, spec("studio", 0, &built)));
        cx.run_until_parked();
        assert_eq!(built.count.get(), 0, "registering must not build the view");
        assert!(cx.debug_bounds("center-layer").is_none());

        show(&workspace, Some("studio"), cx);
        assert_eq!(shown(&workspace, cx).as_deref(), Some("studio"));
        assert_eq!(built.count.get(), 1);
        assert!(cx.debug_bounds("center-layer").is_some());
        let wrapper = workspace.read_with(cx, |workspace, cx| workspace.focus_handle(cx));
        assert!(is_focused(&wrapper, cx));

        let input = built
            .view
            .borrow()
            .as_ref()
            .map(|view| view.read_with(cx, |view, _| view.input.clone()))
            .expect("the layer was built");
        cx.update(|window, cx| window.focus(&input, cx));
        cx.run_until_parked();

        show(&workspace, None, cx);
        assert_eq!(shown(&workspace, cx), None);
        assert!(cx.debug_bounds("center-layer").is_none());
        assert!(is_focused(&editor, cx));
        workspace.read_with(cx, |workspace, cx| {
            let active_item = workspace.active_item(cx).map(|item| item.item_id());
            assert_eq!(active_item, Some(item.entity_id()));
        });

        show(&workspace, Some("studio"), cx);
        assert_eq!(built.count.get(), 1, "the view is kept");
        assert!(is_focused(&input, cx));
    }

    #[gpui::test]
    async fn center_layer_leaves_when_unregistered(cx: &mut TestAppContext) {
        let (workspace, item, cx) = workspace_with_item(cx).await;
        let editor = item.read_with(cx, |item, cx| item.focus_handle(cx));
        let (built, registration) = register_studio(cx);
        show(&workspace, Some("missing"), cx);
        assert_eq!(shown(&workspace, cx), None, "an unknown id is ignored");
        assert!(is_focused(&editor, cx));
        show(&workspace, Some("studio"), cx);

        let registration = cx.update(|_, cx| {
            drop(registration);
            register_center_layer(cx, spec("studio", 0, &built))
        });
        cx.run_until_parked();
        assert_eq!(shown(&workspace, cx).as_deref(), Some("studio"));
        assert_eq!(built.count.get(), 2, "registered again while up");

        drop(registration);
        cx.update(|_, cx| notify_center_layers_changed(cx));
        cx.run_until_parked();
        assert_eq!(shown(&workspace, cx), None);
        assert!(cx.debug_bounds("center-layer").is_none());
        assert!(is_focused(&editor, cx));

        let _registration = cx.update(|_, cx| register_center_layer(cx, spec("studio", 0, &built)));
        cx.run_until_parked();
        assert_eq!(shown(&workspace, cx), None, "registering again shows Code");
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Ask {
        OpenItem,
        OpenItemWithoutFocus,
        FocusPanel,
        ToggleDock,
        RevealPanel,
        PanelButton,
        ToggleAllDocks,
        /// As a panel does to reveal itself.
        PanelActivates,
        /// Cmd-1.
        FirstPane,
        /// Cmd-K, then the left arrow.
        PaneOnTheLeft,
        NextPane,
        ToggleDockWhileRestoring,
        FirstPaneWhileRestoring,
        PreviousRegion,
        ClosePane,
        ClosePaneOntoAnother,
    }

    #[derive(Clone, Copy, Debug, PartialEq)]
    enum FocusAfter {
        /// The layer stays.
        Layer,
        Item,
        Panel,
        /// Where it was in Code.
        Editor,
        LeftItem,
    }

    fn ask(
        workspace: &mut Workspace,
        asked: Ask,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Option<FocusHandle> {
        match asked {
            Ask::OpenItem | Ask::OpenItemWithoutFocus => {
                let focus = asked == Ask::OpenItem;
                let item = cx.new(TestItem::new);
                let pane = workspace.active_pane().clone();
                workspace.add_item(pane, Box::new(item.clone()), None, focus, focus, window, cx);
                return Some(item.focus_handle(cx));
            }
            Ask::FocusPanel => {
                workspace.toggle_panel_focus::<TestPanel>(window, cx);
            }
            Ask::ToggleDock => workspace.toggle_dock(DockPosition::Left, window, cx),
            Ask::RevealPanel => workspace.reveal_panel::<TestPanel>(window, cx),
            Ask::PanelButton => {
                let dock = workspace.left_dock().clone();
                let (action, _, _) = dock.read(cx).panel_button_action(0, "Test", window, cx);
                activate_panel_button(&dock.focus_handle(cx), &*action, window, cx);
            }
            Ask::ToggleAllDocks => workspace.toggle_all_docks(&ToggleAllDocks, window, cx),
            Ask::PanelActivates => {
                let panel = workspace.panel::<TestPanel>(cx).expect("a panel");
                panel.update(cx, |_, cx| cx.emit(PanelEvent::Activate));
            }
            Ask::FirstPane | Ask::FirstPaneWhileRestoring => {
                window.dispatch_action(ActivatePane(0).boxed_clone(), cx)
            }
            Ask::PaneOnTheLeft => window.dispatch_action(ActivatePaneLeft.boxed_clone(), cx),
            Ask::NextPane => workspace.activate_next_pane(window, cx),
            Ask::ToggleDockWhileRestoring => workspace.toggle_dock(DockPosition::Left, window, cx),
            Ask::PreviousRegion => window.dispatch_action(FocusPreviousPart.boxed_clone(), cx),
            Ask::ClosePane | Ask::ClosePaneOntoAnother => {
                let pane = workspace.active_pane().clone();
                let onto =
                    (asked == Ask::ClosePaneOntoAnother).then(|| workspace.center.first_pane());
                workspace.remove_pane(pane, onto, window, cx);
            }
        }
        None
    }

    #[gpui::test]
    async fn center_layer_gives_way_only_when_code_is_asked_for(cx: &mut TestAppContext) {
        let (workspace, left, cx) = workspace_with_item(cx).await;
        let left = left.read_with(cx, |item, cx| item.focus_handle(cx));
        let (panel, right) = workspace.update_in(cx, |workspace, window, cx| {
            workspace.register_action(|workspace, _: &ToggleTestPanel, window, cx| {
                workspace.toggle_panel_focus::<TestPanel>(window, cx);
            });
            let panel = cx.new(|cx| TestPanel::new(DockPosition::Left, 100, cx));
            workspace.add_panel(panel.clone(), window, cx);
            let pane = workspace.active_pane().clone();
            let pane = workspace.split_pane(pane, SplitDirection::Right, window, cx);
            let right = cx.new(TestItem::new);
            workspace.add_item(pane, Box::new(right.clone()), None, true, true, window, cx);
            (panel.focus_handle(cx), right)
        });
        let _registration = register_studio(cx);

        // What is asked and how many times, whether the dock is open beforehand, and where the
        // focus ends up. In Code it starts in the pane on the right.
        for (asked, times, open, expected) in [
            (Ask::OpenItem, 1, false, FocusAfter::Item),
            (Ask::OpenItemWithoutFocus, 1, false, FocusAfter::Layer),
            (Ask::FocusPanel, 1, false, FocusAfter::Panel),
            (Ask::ToggleDock, 1, false, FocusAfter::Panel),
            (Ask::ToggleDock, 1, true, FocusAfter::Panel),
            (Ask::RevealPanel, 1, false, FocusAfter::Editor),
            (Ask::RevealPanel, 1, true, FocusAfter::Editor),
            (Ask::PanelButton, 1, false, FocusAfter::Panel),
            (Ask::PanelButton, 1, true, FocusAfter::Panel),
            (Ask::ToggleAllDocks, 1, false, FocusAfter::Editor),
            (Ask::ToggleAllDocks, 1, true, FocusAfter::Editor),
            (Ask::PanelActivates, 2, false, FocusAfter::Panel),
            (Ask::FirstPane, 2, false, FocusAfter::LeftItem),
            (Ask::PaneOnTheLeft, 1, false, FocusAfter::LeftItem),
            (Ask::NextPane, 1, false, FocusAfter::LeftItem),
            (Ask::ToggleDockWhileRestoring, 1, false, FocusAfter::Panel),
            (Ask::FirstPaneWhileRestoring, 2, false, FocusAfter::Layer),
            (Ask::PreviousRegion, 2, false, FocusAfter::Layer),
            (Ask::ClosePane, 1, false, FocusAfter::Layer),
            (Ask::ClosePaneOntoAnother, 1, false, FocusAfter::Layer),
        ] {
            let case = format!("{asked:?}, dock open: {open}");
            show(&workspace, None, cx);
            workspace.update_in(cx, |workspace, window, cx| {
                workspace.open_panel::<TestPanel>(window, cx);
                if !open {
                    workspace.toggle_all_docks(&ToggleAllDocks, window, cx);
                }
                workspace.activate_item(&right, true, true, window, cx);
                // Something to close: a split of its own, below.
                if matches!(asked, Ask::ClosePane | Ask::ClosePaneOntoAnother) {
                    let pane = workspace.active_pane().clone();
                    workspace.split_pane(pane, SplitDirection::Down, window, cx);
                }
            });
            cx.run_until_parked();
            let editor = cx
                .update(|window, cx| window.focused(cx))
                .expect("an editor");
            show(&workspace, Some("studio"), cx);

            let restoring = matches!(
                asked,
                Ask::ToggleDockWhileRestoring | Ask::FirstPaneWhileRestoring
            );
            let mut opened = None;
            for _ in 0..times {
                opened = workspace.update_in(cx, |workspace, window, cx| {
                    workspace.set_restoring_workspace(restoring);
                    ask(workspace, asked, window, cx)
                });
                cx.run_until_parked();
            }
            workspace.update(cx, |workspace, _| workspace.set_restoring_workspace(false));

            let stays = expected == FocusAfter::Layer;
            assert_eq!(shown(&workspace, cx).is_some(), stays, "{case}");
            let dock_is_open =
                workspace.read_with(cx, |workspace, cx| workspace.left_dock().read(cx).is_open());
            let asks_for_the_dock = expected == FocusAfter::Panel
                || matches!(asked, Ask::RevealPanel | Ask::ToggleAllDocks);
            assert_eq!(dock_is_open, open || asks_for_the_dock, "{case}");
            let focus = match expected {
                FocusAfter::Layer => {
                    workspace.read_with(cx, |workspace, cx| workspace.focus_handle(cx))
                }
                FocusAfter::Item => opened.expect("an item was opened"),
                FocusAfter::Panel => panel.clone(),
                FocusAfter::Editor => editor,
                FocusAfter::LeftItem => left.clone(),
            };
            assert!(is_focused(&focus, cx), "{case}");
            assert!(
                cx.update(|window, cx| window.is_action_available(&ToggleLeftDock, cx)),
                "{case}: the window's shortcuts are still heard"
            );
        }

        // Switching by keyboard, with the focus on the title bar, comes back to where it was.
        let title = cx.update(|_, cx| {
            cx.new(|cx| LayerView {
                input: cx.focus_handle(),
            })
        });
        let in_title = title.read_with(cx, |title, _| title.input.clone());
        show(&workspace, None, cx);
        workspace.update_in(cx, |workspace, window, cx| {
            workspace.set_titlebar_item(title.into(), window, cx);
            workspace.focus_panel::<TestPanel>(window, cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.focus(&in_title, cx));
        cx.run_until_parked();
        show(&workspace, Some("studio"), cx);
        show(&workspace, None, cx);
        assert!(is_focused(&panel, cx));
    }

    #[gpui::test]
    async fn center_layer_is_shared_by_the_workspaces_of_a_window(cx: &mut TestAppContext) {
        init_test(cx);
        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            crate::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let first =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());
        multi_workspace.update(cx, |multi_workspace, cx| {
            multi_workspace.retain_active_workspace(cx)
        });
        let (built, _registration) = register_studio(cx);
        show(&first, Some("studio"), cx);
        let input = built.view.borrow().as_ref().expect("built").clone();
        let input = input.read_with(cx, |view, _| view.input.clone());
        cx.update(|window, cx| window.focus(&input, cx));
        cx.run_until_parked();
        let activate = |workspace: &Entity<Workspace>, cx: &mut VisualTestContext| {
            multi_workspace.update_in(cx, |multi_workspace, window, cx| {
                multi_workspace.activate(workspace.clone(), None, window, cx)
            });
            cx.run_until_parked();
        };
        let open_item = |workspace: &mut Workspace, window: &mut Window, cx: &mut Context<_>| {
            ask(workspace, Ask::OpenItem, window, cx);
        };

        // Added behind the first one, so it has yet to catch up with what the window shows.
        let second = multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            let second = multi_workspace.test_add_workspace(project.clone(), window, cx);
            multi_workspace.activate(first.clone(), None, window, cx);
            second
        });
        cx.run_until_parked();
        second.update_in(cx, open_item);
        cx.run_until_parked();
        assert_eq!(shown(&first, cx).as_deref(), Some("studio"), "off screen");

        // Opening something in another project from the layer, such as a chat.
        multi_workspace.update_in(cx, |multi_workspace, window, cx| {
            multi_workspace.activate(second.clone(), None, window, cx);
            second.update(cx, |second, cx| open_item(second, window, cx));
        });
        cx.run_until_parked();
        assert_eq!(shown(&second, cx), None);
        assert!(cx.debug_bounds("center-layer").is_none());

        show(&second, Some("studio"), cx);
        activate(&first, cx);
        assert_eq!(shown(&first, cx).as_deref(), Some("studio"));
        assert_eq!(built.count.get(), 2, "each workspace has its own view");
        assert!(is_focused(&input, cx), "back where the typing was");

        cx.dispatch_action(ActivatePane(0));
        cx.run_until_parked();
        assert_eq!(shown(&first, cx), None);
        let pane = first.read_with(cx, |workspace, cx| workspace.focus_handle(cx));
        assert!(is_focused(&pane, cx));
        activate(&second, cx);
        assert_eq!(shown(&second, cx), None);
        assert!(cx.debug_bounds("center-layer").is_none());
        let pane = second.read_with(cx, |workspace, cx| workspace.focus_handle(cx));
        assert!(cx.update(|window, cx| pane.contains_focused(window, cx)));
    }

    #[gpui::test]
    async fn center_layer_stays_when_a_project_restores_its_tabs(cx: &mut TestAppContext) {
        init_test(cx);
        let app_state = cx.update(AppState::test);
        cx.update(register_serializable_item::<TestItem>);
        for directory in ["/a", "/b"] {
            app_state
                .fs
                .as_fake()
                .insert_tree(directory, serde_json::json!({}))
                .await;
        }
        let database = cx.update(|cx| WorkspaceDb::global(cx));
        let tab = SerializedItem::new("TestItem", 1, true, false);
        database
            .save_workspace(SerializedWorkspace {
                id: database.next_id().await.expect("workspace id"),
                paths: PathList::new(&["/b"]),
                identity_paths: None,
                location: SerializedWorkspaceLocation::Local,
                center_group: SerializedPaneGroup::Pane(SerializedPane::new(vec![tab], true, 0)),
                window_bounds: Default::default(),
                display: Default::default(),
                docks: Default::default(),
                centered_layout: false,
                bookmarks: Default::default(),
                breakpoints: Default::default(),
                session_id: None,
                window_id: None,
                user_toolchains: Default::default(),
                recent_navigation_history: Default::default(),
            })
            .await;
        let open = |directory: &str, options: OpenOptions, cx: &mut App| {
            crate::open_paths(&[directory.into()], app_state.clone(), options, cx)
        };

        let first = cx
            .update(|cx| open("/a", OpenOptions::default(), cx))
            .await
            .expect("open /a");
        let cx = &mut VisualTestContext::from_window(first.window.into(), cx);
        let _registration = register_studio(cx);
        show(&first.workspace, Some("studio"), cx);

        let options = OpenOptions {
            requesting_window: Some(first.window),
            open_mode: OpenMode::Activate,
            ..Default::default()
        };
        let second = cx
            .update(|_, cx| open("/b", options, cx))
            .await
            .expect("open /b");
        cx.run_until_parked();
        let tabs = second
            .workspace
            .read_with(cx, |workspace, cx| workspace.items(cx).count());
        assert_eq!(tabs, 1, "restored tabs");
        assert_eq!(shown(&second.workspace, cx).as_deref(), Some("studio"));
    }
}
