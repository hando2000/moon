use crate::{ItemHandle, MultiWorkspace, Pane};
use gpui::{
    AnyElement, AnyView, App, Context, Decorations, Div, ElementId, Entity, FocusHandle, Focusable,
    FontFeatures, Hsla, IntoElement, ParentElement, Render, Role, SharedString, Styled,
    Subscription, WeakEntity, Window, relative,
};
use settings::{SettingsContent, update_settings_file};
use std::{any::TypeId, sync::Arc, time::Duration};
use theme::CLIENT_SIDE_DECORATION_ROUNDING;
use ui::{
    ContextMenu, IconPosition, PhaseLoader, PhaseLoaderVariant, prelude::*, right_click_menu,
};

pub const STATUS_ITEM_HEIGHT: Pixels = px(20.0);
pub const STATUS_ITEM_PADDING: Pixels = px(6.0);
pub const STATUS_ITEM_GAP: Pixels = px(4.0);
pub const STATUS_TEXT_SIZE: Pixels = px(11.0);
pub const STATUS_ICON_SIZE: Pixels = px(12.0);
pub const STATUS_PROGRESS_HEIGHT: Pixels = px(2.0);
/// The card draws an indeterminate run as a fixed 38% segment.
const INDETERMINATE_PROGRESS_FRACTION: f32 = 0.38;
/// Scenes pin the phase loader so goldens do not depend on the animation clock.
pub const SCENE_PHASE: f32 = 0.25;

/// Work that paints the 2px bar along the top edge of the status bar.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StatusProgress {
    Indeterminate,
    Determinate(f32),
}

impl StatusProgress {
    pub fn bar_fraction(self) -> f32 {
        match self {
            Self::Indeterminate => INDETERMINATE_PROGRESS_FRACTION,
            Self::Determinate(fraction) => fraction.clamp(0.0, 1.0),
        }
    }
}

pub fn status_text_features() -> FontFeatures {
    FontFeatures(Arc::new(vec![("tnum".into(), 1)]))
}

/// "Ln 46, Col 61": the cursor item's literal copy.
pub fn cursor_position_text(line: u32, column: u32) -> String {
    ui_text::text!("Ln {line}, Col {column}", line = line, column = column).to_string()
}

/// Groups digits with commas, as in "Indexing 1,204 files".
pub fn group_digits(count: usize) -> String {
    let digits = count.to_string();
    let mut grouped = String::with_capacity(digits.len() + digits.len() / 3);
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            grouped.push(',');
        }
        grouped.push(digit);
    }
    grouped
}

/// "Claude · running 2m": the agent item's copy.
pub fn agent_running_text(provider: &str, elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    let duration = if seconds < 60 {
        format!("{seconds}s")
    } else if seconds < 60 * 60 {
        format!("{}m", seconds / 60)
    } else {
        format!("{}h {}m", seconds / 3600, (seconds % 3600) / 60)
    };
    ui_text::text!(
        "{provider} · running {duration}",
        provider = provider,
        duration = duration
    )
    .to_string()
}

/// "rust-analyzer crashed · Restart": the copy of a language server that stopped.
pub fn language_server_error_text(server: &str) -> String {
    ui_text::text!("{server} crashed · Restart", server = server).to_string()
}

/// One status bar item: 20 tall, 6px side padding, 11px tabular text.
pub fn status_item(cx: &App) -> Div {
    h_flex()
        .flex_none()
        .h(STATUS_ITEM_HEIGHT)
        .px(STATUS_ITEM_PADDING)
        .gap(STATUS_ITEM_GAP)
        .items_center()
        .rounded(px(4.0))
        .text_size(STATUS_TEXT_SIZE)
        .font_features(status_text_features())
        .text_color(cx.theme().colors().text_muted)
        .whitespace_nowrap()
}

/// A clickable status item, for the live items that open something.
pub fn status_item_button(
    id: impl Into<ElementId>,
    aria_label: impl Into<SharedString>,
    cx: &App,
) -> gpui::Stateful<Div> {
    let hover = cx.theme().colors().ghost_element_hover;
    status_item(cx)
        .id(id)
        .role(Role::Button)
        .aria_label(aria_label)
        .tab_index(0isize)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
}

fn status_icon(icon: IconName, color: Hsla) -> Icon {
    Icon::new(icon)
        .size(IconSize::Custom(rems_from_px(STATUS_ICON_SIZE)))
        .color(Color::Custom(color))
}

/// "✓ No problems", or "⊗ 2  ▲ 5" in the error and warning colors.
pub fn diagnostics_content(errors: usize, warnings: usize, cx: &App) -> AnyElement {
    let status = cx.theme().status();
    if errors == 0 && warnings == 0 {
        return h_flex()
            .gap(STATUS_ITEM_GAP)
            .child(status_icon(IconName::Check, cx.theme().colors().text_muted))
            .child(ui_text::text!("No problems"))
            .into_any_element();
    }
    h_flex()
        .gap(px(8.0))
        .when(errors > 0, |this| {
            this.child(
                h_flex()
                    .gap(px(2.0))
                    .text_color(status.error)
                    .child(status_icon(IconName::XCircle, status.error))
                    .child(errors.to_string()),
            )
        })
        .when(warnings > 0, |this| {
            this.child(
                h_flex()
                    .gap(px(2.0))
                    .text_color(status.warning)
                    .child(status_icon(IconName::Triangle, status.warning))
                    .child(warnings.to_string()),
            )
        })
        .into_any_element()
}

/// A 12px Selene phase loader and the message of the running work.
pub fn progress_content(
    id: impl Into<ElementId>,
    message: impl Into<SharedString>,
    phase_override: Option<f32>,
) -> AnyElement {
    let loader = PhaseLoader::new(id).size(STATUS_ICON_SIZE);
    let loader = match phase_override {
        Some(phase) => loader.phase_override(phase),
        None => loader,
    };
    h_flex()
        .gap(STATUS_ITEM_GAP)
        .child(loader)
        .child(message.into())
        .into_any_element()
}

/// A 12px Harvest phase loader and "Claude · running 2m" in Harvest.
pub fn agent_running_content(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    phase_override: Option<f32>,
    cx: &App,
) -> AnyElement {
    let loader = PhaseLoader::new(id)
        .size(STATUS_ICON_SIZE)
        .variant(PhaseLoaderVariant::Agent);
    let loader = match phase_override {
        Some(phase) => loader.phase_override(phase),
        None => loader,
    };
    h_flex()
        .gap(STATUS_ITEM_GAP)
        .text_color(cx.theme().moon().accent_agent)
        .child(loader)
        .child(label.into())
        .into_any_element()
}

/// "⊗ rust-analyzer crashed · Restart" in the error color.
pub fn language_server_error_content(server: &str, cx: &App) -> AnyElement {
    let error = cx.theme().status().error;
    h_flex()
        .gap(STATUS_ITEM_GAP)
        .text_color(error)
        .child(status_icon(IconName::XCircle, error))
        .child(language_server_error_text(server))
        .into_any_element()
}

/// The 2px Selene bar along the top edge while work is running.
pub fn progress_edge(progress: StatusProgress, cx: &App) -> impl IntoElement {
    div()
        .absolute()
        .top_0()
        .left_0()
        .h(STATUS_PROGRESS_HEIGHT)
        .w(relative(progress.bar_fraction()))
        .rounded(STATUS_PROGRESS_HEIGHT)
        .bg(cx.theme().moon().accent_human)
}

/// The status bar surface shared by the live bar and [`StatusBarScene`].
pub fn status_bar_frame(progress: Option<StatusProgress>, cx: &App) -> Div {
    h_flex()
        .relative()
        .w_full()
        .h(crate::moon_frame::STATUS_BAR_HEIGHT)
        .items_center()
        .gap(px(6.0))
        .px(px(6.0))
        .text_size(STATUS_TEXT_SIZE)
        .font_features(status_text_features())
        .text_color(cx.theme().colors().text_muted)
        .bg(cx.theme().colors().status_bar_background)
        .when_some(progress, |this, progress| {
            this.child(progress_edge(progress, cx))
        })
}

/// One item of a [`StatusBarScene`], drawn with the same elements as the live items.
#[derive(Clone, Debug, PartialEq)]
pub enum StatusSceneItem {
    Diagnostics { errors: usize, warnings: usize },
    Progress(SharedString),
    AgentRunning(SharedString),
    LanguageServerError(SharedString),
    Text(SharedString),
}

/// A status bar drawn from plain data, for the Chrome card's "status-bar" cells.
#[derive(IntoElement, Clone, Debug, PartialEq)]
pub struct StatusBarScene {
    pub left: Vec<StatusSceneItem>,
    pub right: Vec<StatusSceneItem>,
    pub progress: Option<StatusProgress>,
}

impl StatusBarScene {
    fn text_items(items: &[&'static str]) -> Vec<StatusSceneItem> {
        items
            .iter()
            .map(|text| StatusSceneItem::Text(SharedString::new_static(text)))
            .collect()
    }

    pub fn clean() -> Self {
        Self {
            left: vec![StatusSceneItem::Diagnostics {
                errors: 0,
                warnings: 0,
            }],
            right: Self::text_items(&["Ln 46, Col 61", "Rust", "UTF-8", "LF", "Spaces: 4"]),
            progress: None,
        }
    }

    pub fn diagnostics() -> Self {
        Self {
            left: vec![StatusSceneItem::Diagnostics {
                errors: 2,
                warnings: 5,
            }],
            right: Self::text_items(&["Ln 42, Col 7", "Rust", "UTF-8"]),
            progress: None,
        }
    }

    pub fn progress() -> Self {
        Self {
            left: vec![
                StatusSceneItem::Diagnostics {
                    errors: 0,
                    warnings: 0,
                },
                StatusSceneItem::Progress(format!("Indexing {} files", group_digits(1204)).into()),
            ],
            right: Self::text_items(&["Ln 1, Col 1", "Markdown"]),
            progress: Some(StatusProgress::Indeterminate),
        }
    }

    pub fn agent_running() -> Self {
        Self {
            left: vec![
                StatusSceneItem::AgentRunning(
                    agent_running_text("Claude", Duration::from_secs(120)).into(),
                ),
                StatusSceneItem::Diagnostics {
                    errors: 0,
                    warnings: 0,
                },
            ],
            right: Self::text_items(&["Ln 46, Col 61", "Rust"]),
            progress: None,
        }
    }

    pub fn language_server_error() -> Self {
        Self {
            left: vec![StatusSceneItem::LanguageServerError(
                SharedString::new_static("rust-analyzer"),
            )],
            right: Self::text_items(&["Ln 46, Col 61", "Rust"]),
            progress: None,
        }
    }

    /// The five rows of the Chrome card: clean, diagnostics, progress, agent running, LSP error.
    pub fn card_rows() -> Vec<(&'static str, Self)> {
        vec![
            ("Clean", Self::clean()),
            ("Diagnostics", Self::diagnostics()),
            ("Progress", Self::progress()),
            ("Agent running", Self::agent_running()),
            ("LSP error", Self::language_server_error()),
        ]
    }
}

fn render_scene_item(index: usize, item: StatusSceneItem, cx: &App) -> AnyElement {
    let content = match item {
        StatusSceneItem::Diagnostics { errors, warnings } => {
            diagnostics_content(errors, warnings, cx)
        }
        StatusSceneItem::Progress(message) => progress_content(
            ElementId::NamedInteger("status-scene-progress".into(), index as u64),
            message,
            Some(SCENE_PHASE),
        ),
        StatusSceneItem::AgentRunning(label) => agent_running_content(
            ElementId::NamedInteger("status-scene-agent".into(), index as u64),
            label,
            Some(SCENE_PHASE),
            cx,
        ),
        StatusSceneItem::LanguageServerError(server) => language_server_error_content(&server, cx),
        StatusSceneItem::Text(text) => text.into_any_element(),
    };
    status_item(cx).child(content).into_any_element()
}

impl RenderOnce for StatusBarScene {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let left_count = self.left.len();
        status_bar_frame(self.progress, cx)
            .children(
                self.left
                    .into_iter()
                    .enumerate()
                    .map(|(index, item)| render_scene_item(index, item, cx)),
            )
            .child(div().flex_1())
            .children(
                self.right
                    .into_iter()
                    .enumerate()
                    .map(|(index, item)| render_scene_item(left_count + index, item, cx)),
            )
    }
}

/// Describes how a status-bar item can be hidden by the user.
///
/// Every [`StatusItemView`] must either provide this (so that the user gets a
/// "Hide Button" entry in the right-click menu) or explicitly return `None`
/// to opt out. Returning `None` should be reserved for items that are
/// already conditional on some other setting exposed elsewhere (e.g., the
/// activity indicator, which disappears on its own once there's no work to
/// display).
#[derive(Clone)]
pub struct HideStatusItem {
    hide: Arc<dyn Fn(&mut SettingsContent) + Send + Sync>,
}

impl HideStatusItem {
    pub fn new(hide: impl Fn(&mut SettingsContent) + Send + Sync + 'static) -> Self {
        Self {
            hide: Arc::new(hide),
        }
    }

    /// Persists the hide by updating the user settings file.
    pub fn apply(&self, cx: &App) {
        let hide = self.hide.clone();
        let fs = <dyn fs::Fs>::global(cx);
        update_settings_file(fs, cx, move |settings, _cx| (hide)(settings));
    }
}

pub trait StatusItemView: Render {
    /// Event callback that is triggered when the active pane item changes.
    fn set_active_pane_item(
        &mut self,
        active_pane_item: Option<&dyn crate::ItemHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    );

    /// Returns metadata describing how this item can be hidden from the
    /// status bar by writing to the user settings file.
    ///
    /// Implementors that return `None` must be inherently conditional on
    /// another user-exposed setting; otherwise, they should return `Some` so
    /// that the status bar can show a "Hide Button" entry in its
    /// right-click menu.
    fn hide_setting(&self, cx: &App) -> Option<HideStatusItem>;

    /// Running work that the status bar shows as the 2px bar along its top edge.
    fn progress(&self, _cx: &App) -> Option<StatusProgress> {
        None
    }
}

trait StatusItemViewHandle: Send {
    fn to_any(&self) -> AnyView;
    fn set_active_pane_item(
        &self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut App,
    );
    fn item_type(&self) -> TypeId;
    fn hide_setting(&self, cx: &App) -> Option<HideStatusItem>;
    fn progress(&self, cx: &App) -> Option<StatusProgress>;
}

pub struct StatusBar {
    left_items: Vec<Box<dyn StatusItemViewHandle>>,
    right_items: Vec<Box<dyn StatusItemViewHandle>>,
    active_pane: Entity<Pane>,
    multi_workspace: Option<WeakEntity<MultiWorkspace>>,
    focus_handle: FocusHandle,
    _observe_active_pane: Subscription,
    _observe_project: Option<Subscription>,
}

impl Focusable for StatusBar {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for StatusBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let progress = self
            .left_items
            .iter()
            .chain(self.right_items.iter())
            .find_map(|item| item.progress(cx));
        status_bar_frame(progress, cx)
            .id("status-bar")
            .track_focus(&self.focus_handle)
            .key_context("StatusBar")
            // Expose the status bar as an ARIA toolbar so assistive technology
            // announces it as a toolbar and region navigation can reach its
            // controls. The controls inside form a tab group: region navigation
            // lands on the first control (per the ARIA toolbar pattern), Tab
            // steps through them, and arrow keys move between them once focus is
            // inside.
            .role(Role::Toolbar)
            .aria_label(ui_text::text!("Status bar"))
            .tab_group()
            .on_key_down(
                cx.listener(|status_bar, event: &gpui::KeyDownEvent, window, cx| {
                    if event.keystroke.modifiers.modified() {
                        return;
                    }
                    match event.keystroke.key.as_str() {
                        "right" => {
                            status_bar.move_item_focus(true, window, cx);
                            cx.stop_propagation();
                        }
                        "left" => {
                            status_bar.move_item_focus(false, window, cx);
                            cx.stop_propagation();
                        }
                        _ => {}
                    }
                }),
            )
            .justify_between()
            .map(|el| match window.window_decorations() {
                Decorations::Server => el,
                Decorations::Client { tiling, .. } => el
                    .when(!(tiling.bottom || tiling.right), |el| {
                        el.rounded_br(CLIENT_SIDE_DECORATION_ROUNDING)
                    })
                    .when(!(tiling.bottom || tiling.left), |el| {
                        el.rounded_bl(CLIENT_SIDE_DECORATION_ROUNDING)
                    })
                    // This border is to avoid a transparent gap in the rounded corners
                    .mb(px(-1.))
                    .mt({
                        #[cfg(target_os = "linux")]
                        let needs_gap_fix = {
                            // Running on Wayland and using some scaling levels other than 100% causes a
                            // 1px gap above the status bar; adding a margin avoids this.
                            gpui::guess_compositor() == "Wayland" && window.scale_factor() != 1.0
                        };
                        #[cfg(not(target_os = "linux"))]
                        let needs_gap_fix = false;
                        if needs_gap_fix { px(-1.) } else { px(0.) }
                    })
                    .border_b(px(1.0))
                    .border_color(cx.theme().colors().status_bar_background),
            })
            .child(self.render_left_tools(cx))
            .child(self.render_right_tools(cx))
    }
}

impl StatusBar {
    fn has_no_visible_worktrees(&self, cx: &App) -> bool {
        if let Some(multi_workspace) = self.multi_workspace.as_ref().and_then(|mw| mw.upgrade()) {
            return multi_workspace
                .read(cx)
                .workspace()
                .read(cx)
                .visible_worktrees(cx)
                .next()
                .is_none();
        }
        self.active_pane
            .read(cx)
            .project
            .upgrade()
            .is_some_and(|project| project.read(cx).visible_worktrees(cx).next().is_none())
    }

    fn render_left_tools(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .gap_1()
            .min_w_0()
            .overflow_x_hidden()
            .children(self.left_items.iter().enumerate().map(|(index, item)| {
                render_hideable_item("status-bar-left", index, item.as_ref(), cx)
            }))
            .when(self.has_no_visible_worktrees(cx), |this| {
                this.child(
                    div().px_1().child(
                        Label::new(ui_text::text!("No project open"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
                )
            })
    }

    fn render_right_tools(&self, cx: &mut Context<Self>) -> impl IntoElement {
        h_flex()
            .flex_shrink_0()
            .gap_1()
            .overflow_x_hidden()
            .children(
                self.right_items
                    .iter()
                    .enumerate()
                    .rev()
                    .map(|(index, item)| {
                        render_hideable_item("status-bar-right", index, item.as_ref(), cx)
                    }),
            )
    }
}

fn render_hideable_item(
    side: &'static str,
    index: usize,
    item: &dyn StatusItemViewHandle,
    cx: &App,
) -> impl IntoElement {
    let view = item.to_any();
    let Some(hide) = item.hide_setting(cx) else {
        return view.into_any_element();
    };

    let menu_id: SharedString = format!("{side}-item-menu-{index}").into();
    right_click_menu(menu_id)
        .trigger(move |_is_active, _window, _cx| view)
        .menu(move |window, cx| {
            let hide = hide.clone();
            ContextMenu::build(window, cx, move |menu, _window, _cx| {
                add_hide_button_entry(menu, hide)
            })
        })
        .into_any_element()
}

/// Appends a "Hide Button" entry aligned with surrounding toggleable entries.
pub fn add_hide_button_entry(menu: ContextMenu, hide: HideStatusItem) -> ContextMenu {
    menu.toggleable_entry(
        ui_text::text!("Hide Button"),
        false,
        IconPosition::Start,
        None,
        move |_window, cx| hide.apply(cx),
    )
}

impl StatusBar {
    pub fn new(
        active_pane: &Entity<Pane>,
        multi_workspace: Option<WeakEntity<MultiWorkspace>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe_project = active_pane
            .read(cx)
            .project
            .upgrade()
            .map(|project| cx.observe(&project, |_, _, cx| cx.notify()));
        let mut this = Self {
            left_items: Default::default(),
            right_items: Default::default(),
            active_pane: active_pane.clone(),
            multi_workspace,
            focus_handle: cx.focus_handle(),
            _observe_active_pane: cx.observe_in(active_pane, window, |this, _, window, cx| {
                this.update_active_pane_item(window, cx)
            }),
            _observe_project: observe_project,
        };
        this.update_active_pane_item(window, cx);
        this
    }

    pub fn set_multi_workspace(
        &mut self,
        multi_workspace: WeakEntity<MultiWorkspace>,
        cx: &mut Context<Self>,
    ) {
        self.multi_workspace = Some(multi_workspace);
        cx.notify();
    }

    pub fn add_left_item<T>(&mut self, item: Entity<T>, window: &mut Window, cx: &mut Context<Self>)
    where
        T: 'static + StatusItemView,
    {
        let active_pane_item = self.active_pane.read(cx).active_item();
        item.set_active_pane_item(active_pane_item.as_deref(), window, cx);

        self.left_items.push(Box::new(item));
        cx.notify();
    }

    pub fn item_of_type<T: StatusItemView>(&self) -> Option<Entity<T>> {
        self.left_items
            .iter()
            .chain(self.right_items.iter())
            .find_map(|item| item.to_any().downcast().ok())
    }

    pub fn position_of_item<T>(&self) -> Option<usize>
    where
        T: StatusItemView,
    {
        for (index, item) in self.left_items.iter().enumerate() {
            if item.item_type() == TypeId::of::<T>() {
                return Some(index);
            }
        }
        for (index, item) in self.right_items.iter().enumerate() {
            if item.item_type() == TypeId::of::<T>() {
                return Some(index + self.left_items.len());
            }
        }
        None
    }

    pub fn insert_item_after<T>(
        &mut self,
        position: usize,
        item: Entity<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        T: 'static + StatusItemView,
    {
        let active_pane_item = self.active_pane.read(cx).active_item();
        item.set_active_pane_item(active_pane_item.as_deref(), window, cx);

        if position < self.left_items.len() {
            self.left_items.insert(position + 1, Box::new(item))
        } else {
            self.right_items
                .insert(position + 1 - self.left_items.len(), Box::new(item))
        }
        cx.notify()
    }

    pub fn remove_item_at(&mut self, position: usize, cx: &mut Context<Self>) {
        if position < self.left_items.len() {
            self.left_items.remove(position);
        } else {
            self.right_items.remove(position - self.left_items.len());
        }
        cx.notify();
    }

    pub fn add_right_item<T>(
        &mut self,
        item: Entity<T>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) where
        T: 'static + StatusItemView,
    {
        let active_pane_item = self.active_pane.read(cx).active_item();
        item.set_active_pane_item(active_pane_item.as_deref(), window, cx);

        self.right_items.push(Box::new(item));
        cx.notify();
    }

    pub fn set_active_pane(
        &mut self,
        active_pane: &Entity<Pane>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.active_pane = active_pane.clone();
        self._observe_active_pane = cx.observe_in(active_pane, window, |this, _, window, cx| {
            this.update_active_pane_item(window, cx)
        });
        self._observe_project = active_pane
            .read(cx)
            .project
            .upgrade()
            .map(|project| cx.observe(&project, |_, _, cx| cx.notify()));
        self.update_active_pane_item(window, cx);
    }

    fn update_active_pane_item(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let active_pane_item = self.active_pane.read(cx).active_item();
        for item in self.left_items.iter().chain(&self.right_items) {
            item.set_active_pane_item(active_pane_item.as_deref(), window, cx);
        }
    }

    /// Moves focus between the interactive controls within the status bar in
    /// response to arrow keys. Navigation is clamped to the status bar so
    /// arrows move between items and stop at the ends (ARIA toolbar semantics);
    /// Tab is still used to leave the toolbar.
    fn move_item_focus(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let previous = window.focused(cx);
        if forward {
            window.focus_next(cx);
        } else {
            window.focus_prev(cx);
        }
        let landed_in_status_bar = window
            .focused(cx)
            .is_some_and(|handle| self.focus_handle.contains(&handle, window));
        if !landed_in_status_bar && let Some(previous) = previous {
            window.focus(&previous, cx);
        }
        cx.notify();
    }
}

impl<T: StatusItemView> StatusItemViewHandle for Entity<T> {
    fn to_any(&self) -> AnyView {
        self.clone().into()
    }

    fn set_active_pane_item(
        &self,
        active_pane_item: Option<&dyn ItemHandle>,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.update(cx, |this, cx| {
            this.set_active_pane_item(active_pane_item, window, cx)
        });
    }

    fn item_type(&self) -> TypeId {
        TypeId::of::<T>()
    }

    fn hide_setting(&self, cx: &App) -> Option<HideStatusItem> {
        self.read(cx).hide_setting(cx)
    }

    fn progress(&self, cx: &App) -> Option<StatusProgress> {
        self.read(cx).progress(cx)
    }
}

impl From<&dyn StatusItemViewHandle> for AnyView {
    fn from(val: &dyn StatusItemViewHandle) -> Self {
        val.to_any()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_position_uses_the_long_form() {
        assert_eq!(cursor_position_text(46, 61), "Ln 46, Col 61");
        assert_eq!(cursor_position_text(1, 1), "Ln 1, Col 1");
    }

    #[test]
    fn digit_groups_use_commas() {
        assert_eq!(group_digits(0), "0");
        assert_eq!(group_digits(999), "999");
        assert_eq!(group_digits(1204), "1,204");
        assert_eq!(group_digits(1234567), "1,234,567");
    }

    #[test]
    fn agent_running_text_rounds_down_to_the_unit() {
        assert_eq!(
            agent_running_text("Claude", Duration::from_secs(12)),
            "Claude · running 12s"
        );
        assert_eq!(
            agent_running_text("Claude", Duration::from_secs(150)),
            "Claude · running 2m"
        );
        assert_eq!(
            agent_running_text("Codex", Duration::from_secs(3 * 3600 + 5 * 60)),
            "Codex · running 3h 5m"
        );
    }

    #[test]
    fn language_server_error_copy() {
        assert_eq!(
            language_server_error_text("rust-analyzer"),
            "rust-analyzer crashed · Restart"
        );
    }

    #[test]
    fn progress_bar_fraction() {
        assert_eq!(StatusProgress::Indeterminate.bar_fraction(), 0.38);
        assert_eq!(StatusProgress::Determinate(0.5).bar_fraction(), 0.5);
        assert_eq!(StatusProgress::Determinate(2.0).bar_fraction(), 1.0);
    }

    #[test]
    fn card_rows_follow_the_card() {
        let rows = StatusBarScene::card_rows();
        let names: Vec<_> = rows.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            names,
            [
                "Clean",
                "Diagnostics",
                "Progress",
                "Agent running",
                "LSP error"
            ]
        );
        assert!(rows[2].1.progress.is_some());
        assert!(
            rows.iter()
                .filter(|(_, scene)| scene.progress.is_some())
                .count()
                == 1
        );
    }
}
