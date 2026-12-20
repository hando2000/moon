use crate::dock::{Dock, PanelHandle, activate_panel_button, panel_button_context_menu};
use crate::{ActivityBarSettings, AgentActivity, Workspace};
use gpui::{
    Action, Anchor, AnyElement, App, Axis, Bounds, BoxShadow, Context, Corners, ElementId, Entity,
    FocusHandle, Focusable as _, FontWeight, IntoElement, ParentElement, Pixels, Render,
    SharedString, Styled, Subscription, Task, WeakEntity, Window, canvas, fill, point, px, size,
};
use settings::{ActivityBarPosition, Settings as _, SettingsStore};
use std::time::Instant;
use std::{path::PathBuf, sync::Arc};
use ui::{
    ButtonSize, ContextMenu, Icon, IconButton, IconName, IconSize, PopoverMenu, SlideMotion,
    SlideTrack, StatusGlyph, StatusGlyphKind, Tooltip, prelude::*, right_click_menu,
};
use util::ResultExt as _;

const DEFAULT_ICON_SIZE: Rems = rems(1.25);

fn on_right(cx: &App) -> bool {
    ActivityBarSettings::get_global(cx).position == ActivityBarPosition::Right
}

fn menu_anchors(top: bool, cx: &App) -> (Anchor, Anchor) {
    match (top, on_right(cx)) {
        (true, false) => (Anchor::TopLeft, Anchor::TopRight),
        (true, true) => (Anchor::TopRight, Anchor::TopLeft),
        (false, false) => (Anchor::BottomLeft, Anchor::BottomRight),
        (false, true) => (Anchor::BottomRight, Anchor::BottomLeft),
    }
}

fn icon_size(window: &Window, cx: &App) -> Pixels {
    ActivityBarSettings::get_global(cx)
        .icon_size
        .map(px)
        .unwrap_or_else(|| DEFAULT_ICON_SIZE.to_pixels(window.rem_size()))
}

fn icon_rems(window: &Window, cx: &App) -> Rems {
    rems(f32::from(icon_size(window, cx)) / f32::from(window.rem_size()))
}

fn button_height(window: &Window, cx: &App) -> Pixels {
    // Canonical slot is ACTIVITY_BAR_SLOT_SIZE (32) at ACTIVITY_BAR_ICON_SIZE (20).
    // Keep the same padding when the user overrides icon size.
    let slot_padding =
        crate::moon_frame::ACTIVITY_BAR_SLOT_SIZE - crate::moon_frame::ACTIVITY_BAR_ICON_SIZE;
    icon_size(window, cx) + slot_padding
}

pub(crate) fn bar_width(window: &Window, cx: &App) -> Pixels {
    icon_size(window, cx) + px(24.)
}

/// Entries are shown in this order by `Panel::panel_key()` until the user drags
/// them around. Agent panels live on the Orbit rail (07 §2) and are excluded here.
const DEFAULT_ORDER: [&str; 5] = [
    "ProjectPanel",
    "SearchPanel",
    "GitPanel",
    "OutlinePanel",
    "DebugPanel",
];

fn is_excluded_agent_panel(panel: &dyn PanelHandle, cx: &App) -> bool {
    panel.is_agent_panel(cx) || matches!(panel.panel_key(), "AgentPanel" | "ChatPanel")
}

const ORDER_KEY: &str = "activity_bar_order";

/// A vertical bar on the left edge of the window with one button per left or right
/// dock panel, like the activity bar in VS Code.
pub struct ActivityBar {
    workspace: WeakEntity<Workspace>,
    left_dock: Entity<Dock>,
    right_dock: Entity<Dock>,
    order: Vec<String>,
    _serialization: Task<()>,
    _subscriptions: Vec<Subscription>,
}

#[derive(Clone)]
pub struct DraggedActivityBarEntry {
    key: &'static str,
    icon: IconName,
}

impl Render for DraggedActivityBarEntry {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .p_1()
            .rounded_md()
            .bg(cx.theme().colors().elevated_surface_background)
            .child(Icon::new(self.icon).size(IconSize::Custom(icon_rems(window, cx))))
    }
}

pub enum ActivityBarEntry {
    Panel {
        dock: Entity<Dock>,
        panel_index: usize,
        panel: Arc<dyn PanelHandle>,
        icon: IconName,
        icon_tooltip: &'static str,
    },
}

impl ActivityBarEntry {
    pub fn key(&self) -> &'static str {
        match self {
            ActivityBarEntry::Panel { panel, .. } => panel.panel_key(),
        }
    }

    /// The action the entry's button dispatches, its tooltip, whether the button is
    /// shown as active, and the focus handle to focus before dispatching.
    fn button_state(
        &self,
        window: &Window,
        cx: &App,
    ) -> (Box<dyn Action>, SharedString, bool, FocusHandle) {
        match self {
            ActivityBarEntry::Panel {
                dock,
                panel_index,
                icon_tooltip,
                ..
            } => {
                let dock = dock.read(cx);
                let (action, tooltip, is_active) =
                    dock.panel_button_action(*panel_index, icon_tooltip, window, cx);
                (action, tooltip, is_active, dock.focus_handle(cx))
            }
        }
    }
}

impl ActivityBar {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        left_dock: Entity<Dock>,
        right_dock: Entity<Dock>,
        cx: &mut Context<Self>,
    ) -> Self {
        let activity_changes = crate::ensure_agent_activity_changes(cx);
        let subscriptions = vec![
            cx.observe(&left_dock, |_, _, cx| cx.notify()),
            cx.observe(&right_dock, |_, _, cx| cx.notify()),
            cx.observe(&activity_changes, |_, _, cx| cx.notify()),
            cx.observe_global::<SettingsStore>(|_, cx| cx.notify()),
        ];
        let kvp = db::kvp::KeyValueStore::global(cx);
        cx.spawn(async move |this, cx| {
            let stored_order = cx
                .background_spawn(async move { kvp.read_kvp(ORDER_KEY) })
                .await
                .log_err()
                .flatten()
                .and_then(|json| serde_json::from_str::<Vec<String>>(&json).log_err());
            if let Some(order) = stored_order {
                this.update(cx, |this, cx| {
                    this.order = order;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
        Self {
            workspace,
            left_dock,
            right_dock,
            order: DEFAULT_ORDER.iter().map(|key| key.to_string()).collect(),
            _serialization: Task::ready(()),
            _subscriptions: subscriptions,
        }
    }

    /// Moves the dragged entry to the slot of the entry it was dropped on and
    /// remembers the resulting order across restarts.
    pub fn move_entry(
        &mut self,
        dragged_key: &str,
        target_key: &str,
        window: &Window,
        cx: &mut Context<Self>,
    ) {
        if dragged_key == target_key {
            return;
        }
        let mut keys: Vec<String> = self
            .entry_keys(window, cx)
            .into_iter()
            .map(str::to_string)
            .collect();
        let (Some(from), Some(to)) = (
            keys.iter().position(|key| key == dragged_key),
            keys.iter().position(|key| key == target_key),
        ) else {
            return;
        };
        let dragged = keys.remove(from);
        keys.insert(to, dragged);
        self.order = keys;
        let json = serde_json::to_string(&self.order).log_err();
        let kvp = db::kvp::KeyValueStore::global(cx);
        self._serialization = cx.background_spawn(async move {
            if let Some(json) = json {
                kvp.write_kvp(ORDER_KEY.to_string(), json).await.log_err();
            }
        });
        cx.notify();
    }

    pub fn entries(&self, window: &Window, cx: &App) -> Vec<ActivityBarEntry> {
        let mut entries = Vec::new();
        for dock in [&self.left_dock, &self.right_dock] {
            for (panel_index, panel) in dock.read(cx).panels().enumerate() {
                if is_excluded_agent_panel(panel.as_ref(), cx) {
                    continue;
                }
                let Some(icon) = panel.icon(window, cx) else {
                    continue;
                };
                let Some(icon_tooltip) = panel
                    .icon_tooltip(window, cx)
                    .ok_or_else(|| {
                        anyhow::anyhow!("can't render an activity bar button without a tooltip")
                    })
                    .log_err()
                else {
                    continue;
                };
                entries.push(ActivityBarEntry::Panel {
                    dock: dock.clone(),
                    panel_index,
                    panel: panel.clone(),
                    icon,
                    icon_tooltip,
                });
            }
        }
        entries.sort_by_key(|entry| {
            self.order
                .iter()
                .position(|key| key == entry.key())
                .unwrap_or(self.order.len())
        });
        entries
    }

    pub fn entry_keys(&self, window: &Window, cx: &App) -> Vec<&'static str> {
        self.entries(window, cx)
            .iter()
            .map(ActivityBarEntry::key)
            .collect()
    }

    /// Does what clicking the entry's button does. Returns false when there is no
    /// entry with the given key.
    pub fn activate_entry(&self, key: &str, window: &mut Window, cx: &mut App) -> bool {
        let entries = self.entries(window, cx);
        let Some(entry) = entries.iter().find(|entry| entry.key() == key) else {
            return false;
        };
        let (action, _, _, focus_handle) = entry.button_state(window, cx);
        activate_panel_button(&focus_handle, &*action, window, cx);
        true
    }

    fn render_entry(
        &self,
        entry: ActivityBarEntry,
        selection_track: &SlideTrack,
        selection_focused: &mut bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let key = entry.key();
        let (action, tooltip, is_active, focus_handle) = entry.button_state(window, cx);
        let (icon, icon_tooltip) = match &entry {
            ActivityBarEntry::Panel {
                icon, icon_tooltip, ..
            } => (*icon, *icon_tooltip),
        };
        let badge_count = match &entry {
            ActivityBarEntry::Panel { panel, .. } => panel
                .icon_label(window, cx)
                .and_then(|label| label.parse::<usize>().ok()),
        };
        let panel_focused = match &entry {
            ActivityBarEntry::Panel { panel, .. } => {
                is_active && panel.panel_focus_handle(cx).contains_focused(window, cx)
            }
        };
        if is_active {
            *selection_focused = panel_focused;
        }
        let slot_state = ActivityButtonState {
            selected: is_active,
            count: badge_count,
            ..ActivityButtonState::default()
        };
        let selection_track = selection_track.clone();

        let icon_rems = icon_rems(window, cx);
        let button_height = button_height(window, cx);
        let button = move |is_menu_open: bool| {
            let action = action.boxed_clone();
            let focus_handle = focus_handle.clone();
            let tooltip = tooltip.clone();
            // Include active state in element ID to invalidate the cached
            // tooltip when panel state changes (e.g., via keyboard shortcut)
            activity_icon_button(
                (key, is_active as u64),
                icon,
                is_active,
                button_height,
                icon_rems,
            )
            .tab_index(0isize)
            .aria_label(ui_text::SharedString::new_static(icon_tooltip))
            .on_click({
                let action = action.boxed_clone();
                move |_, window, cx| activate_panel_button(&focus_handle, &*action, window, cx)
            })
            .when(!is_menu_open, |this| {
                this.tooltip(move |_window, cx| Tooltip::for_action(tooltip.clone(), &*action, cx))
            })
        };

        match entry {
            ActivityBarEntry::Panel { dock, panel, .. } => {
                let workspace = self.workspace.clone();
                let position = self
                    .order
                    .iter()
                    .position(|ordered| ordered == key)
                    .unwrap_or(self.order.len());
                let drop_indicator_above =
                    move |dragged: &DraggedActivityBarEntry, order: &[String]| {
                        order
                            .iter()
                            .position(|ordered| ordered == dragged.key)
                            .is_none_or(|dragged_position| position < dragged_position)
                    };
                let order = self.order.clone();
                let (menu_anchor, menu_attach) = menu_anchors(true, cx);
                let on_drop =
                    cx.listener(move |this, dragged: &DraggedActivityBarEntry, window, cx| {
                        this.move_entry(dragged.key, key, window, cx);
                    });
                right_click_menu(format!("activity-bar-{key}"))
                    .menu(move |window, cx| {
                        panel_button_context_menu(&panel, &dock, &workspace, window, cx)
                    })
                    .anchor(menu_anchor)
                    .attach(menu_attach)
                    .trigger(move |is_menu_open, _window, _cx| {
                        h_flex()
                            .id(SharedString::from(format!("activity-bar-entry-{key}")))
                            .relative()
                            .w_full()
                            .justify_center()
                            .rounded_md()
                            .on_drag(DraggedActivityBarEntry { key, icon }, |entry, _, _, cx| {
                                cx.new(|_| entry.clone())
                            })
                            .drag_over::<DraggedActivityBarEntry>(move |style, dragged, _, cx| {
                                let colors = cx.theme().colors();
                                let style = style
                                    .bg(colors.drop_target_background)
                                    .border_color(colors.drop_target_border);
                                if drop_indicator_above(dragged, &order) {
                                    style.border_t_2()
                                } else {
                                    style.border_b_2()
                                }
                            })
                            .on_drop(on_drop)
                            .child(
                                ActivitySlot::new(
                                    SharedString::from(format!("activity-bar-slot-{key}")),
                                    button(is_menu_open),
                                    slot_state,
                                )
                                .selection_track(selection_track.clone()),
                            )
                    })
                    .into_any_element()
            }
        }
    }
}

impl Render for ActivityBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let colors = theme.colors();
        let border_width = theme.moon_tokens().border_width.max(px(1.0));
        let bar = v_flex()
            .id("activity-bar")
            .flex_none()
            .w(bar_width(window, cx))
            .h_full()
            .items_center()
            .gap_1()
            .py_1()
            .bg(colors.status_bar_background)
            .map(|bar| {
                if on_right(cx) {
                    bar.border_l(border_width)
                } else {
                    bar.border_r(border_width)
                }
            })
            .border_color(colors.border);
        let selection_track = SlideTrack::keyed("activity-bar-selection", window, cx);
        let mut selection_focused = false;
        let mut buttons = Vec::new();
        for entry in self.entries(window, cx) {
            buttons.push(self.render_entry(
                entry,
                &selection_track,
                &mut selection_focused,
                window,
                cx,
            ));
        }
        let show_extensions = cx
            .try_global::<crate::welcome::WelcomeFeatures>()
            .is_some_and(|features| features.extensions);
        bar.children(buttons)
            .child(div().flex_1())
            .when(show_extensions, |bar| {
                bar.child(self.render_extensions_button(window, cx))
            })
            .child(self.render_accounts_and_agents_button(window, cx))
            .child(self.render_settings_menu(window, cx))
            .child(ActivitySelectionBar::new(
                selection_track,
                selection_focused,
                on_right(cx),
            ))
    }
}

impl ActivityBar {
    pub fn accounts_need_sign_in(&self, cx: &App) -> bool {
        let roots: Vec<PathBuf> = self
            .workspace
            .upgrade()
            .map(|workspace| {
                workspace
                    .read(cx)
                    .visible_worktrees(cx)
                    .map(|worktree| worktree.read(cx).abs_path().to_path_buf())
                    .collect()
            })
            .unwrap_or_default();
        crate::project_agent_activity(&roots, cx) == Some(AgentActivity::SignIn)
    }

    fn render_extensions_button(&self, window: &Window, cx: &App) -> impl IntoElement {
        let workspace = self.workspace.clone();
        let slot_size = button_height(window, cx);
        IconButton::new("activity-bar-extensions", IconName::Blocks)
            .size(ButtonSize::Large)
            .width(slot_size)
            .height(slot_size.into())
            .icon_size(IconSize::Custom(icon_rems(window, cx)))
            .icon_color(Color::Muted)
            .tab_index(0isize)
            .aria_label(ui_text::text!("Extensions"))
            .tooltip(move |_window, cx| {
                Tooltip::for_action(
                    ui_text::text!("Extensions"),
                    &moon_actions::Extensions {
                        category_filter: None,
                        id: None,
                    },
                    cx,
                )
            })
            .on_click(move |_, window, cx| {
                let action = moon_actions::Extensions {
                    category_filter: None,
                    id: None,
                };
                if let Some(workspace) = workspace.upgrade() {
                    workspace
                        .read(cx)
                        .focus_handle(cx)
                        .dispatch_action(&action, window, cx);
                } else {
                    window.dispatch_action(action.boxed_clone(), cx);
                }
            })
    }

    fn render_accounts_and_agents_button(&self, window: &Window, cx: &App) -> impl IntoElement {
        let workspace = self.workspace.clone();
        let needs_sign_in = self.accounts_need_sign_in(cx);
        let slot_size = button_height(window, cx);
        let tooltip_label = if needs_sign_in {
            ui_text::text!("Accounts & Agents · Sign in required")
        } else {
            ui_text::text!("Accounts & Agents")
        };

        ActivitySlot::new(
            "activity-bar-accounts-agents-slot",
            activity_icon_button(
                "activity-bar-accounts-agents",
                IconName::Person,
                false,
                slot_size,
                icon_rems(window, cx),
            )
            .tab_index(0isize)
            .aria_label(tooltip_label.clone())
            .tooltip(Tooltip::text(tooltip_label))
            .on_click(move |_, window, cx| {
                let action = moon_actions::OpenSettingsPage {
                    page: "Agent Chat".into(),
                    target: Some(moon_actions::OpenSettingsAtTarget::User),
                };
                if let Some(workspace) = workspace.upgrade() {
                    workspace
                        .read(cx)
                        .focus_handle(cx)
                        .dispatch_action(&action, window, cx);
                } else {
                    window.dispatch_action(action.boxed_clone(), cx);
                }
            }),
            ActivityButtonState {
                needs_sign_in,
                ..ActivityButtonState::default()
            },
        )
    }

    fn render_settings_menu(&self, window: &Window, cx: &App) -> impl IntoElement {
        let slot_size = button_height(window, cx);
        PopoverMenu::new("activity-bar-settings-menu")
            .trigger_with_tooltip(
                IconButton::new("activity-bar-settings", IconName::ActivitySettings)
                    .size(ButtonSize::Large)
                    .width(slot_size)
                    .height(slot_size.into())
                    .icon_size(IconSize::Custom(icon_rems(window, cx)))
                    .icon_color(Color::Muted)
                    .tab_index(0isize)
                    .aria_label(ui_text::text!("Manage")),
                Tooltip::text(ui_text::text!("Manage")),
            )
            .menu(|window, cx| {
                ContextMenu::build(window, cx, |menu, _, _| {
                    menu.action(
                        ui_text::text!("Settings"),
                        moon_actions::OpenSettings.boxed_clone(),
                    )
                    .action(ui_text::text!("Keymap"), Box::new(moon_actions::OpenKeymap))
                    .action(
                        ui_text::text!("Themes…"),
                        moon_actions::theme_selector::Toggle::default().boxed_clone(),
                    )
                    .action(
                        ui_text::text!("Icon Themes…"),
                        moon_actions::icon_theme_selector::Toggle::default().boxed_clone(),
                    )
                    .action(
                        ui_text::text!("Extensions"),
                        moon_actions::Extensions::default().boxed_clone(),
                    )
                })
                .into()
            })
            .anchor(menu_anchors(false, cx).0)
            .attach(menu_anchors(false, cx).1)
    }
}

/// Height of the selection bar at the bar's edge (07 §17.2).
const SELECTION_BAR_HEIGHT: Pixels = px(20.0);
const SELECTION_BAR_WIDTH: Pixels = px(2.0);
const COUNT_BADGE_HEIGHT: Pixels = px(14.0);
const SIGN_IN_TRIANGLE_SIZE: Pixels = px(8.0);

/// The text of an activity bar count badge: none for zero, "99+" past 99.
pub fn activity_count_label(count: usize) -> Option<SharedString> {
    match count {
        0 => None,
        1..=99 => Some(SharedString::from(count.to_string())),
        _ => Some(SharedString::new_static("99+")),
    }
}

/// The 32×32 activity bar button with a 20px icon, before its click handler and tooltip.
/// Selected buttons are marked by the icon color and the selection bar, not by a fill.
pub fn activity_icon_button(
    id: impl Into<ElementId>,
    icon: IconName,
    selected: bool,
    slot_size: Pixels,
    icon_rems: Rems,
) -> IconButton {
    IconButton::new(id, icon)
        .size(ButtonSize::Large)
        .width(slot_size)
        .height(slot_size.into())
        .icon_size(IconSize::Custom(icon_rems))
        .icon_color(if selected {
            Color::Default
        } else {
            Color::Muted
        })
}

/// What an activity bar slot shows around its button.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ActivityButtonState {
    pub selected: bool,
    /// Neutral count badge; red is reserved for errors (07 §17.2).
    pub count: Option<usize>,
    /// ▲ in `status.warning`: a provider needs sign-in.
    pub needs_sign_in: bool,
    /// Draws the hover state without a pointer, for previews and visual tests.
    pub force_hover: bool,
    /// Draws the keyboard focus ring without focus, for previews and visual tests.
    pub force_focus_visible: bool,
}

/// One row of the activity bar: the button centered in the 44px bar, with its count badge
/// or sign-in triangle. The selected row anchors the bar's [`ActivitySelectionBar`].
#[derive(IntoElement)]
pub struct ActivitySlot {
    id: ElementId,
    button: AnyElement,
    state: ActivityButtonState,
    selection_track: Option<SlideTrack>,
}

impl ActivitySlot {
    pub fn new(
        id: impl Into<ElementId>,
        button: impl IntoElement,
        state: ActivityButtonState,
    ) -> Self {
        Self {
            id: id.into(),
            button: button.into_any_element(),
            state,
            selection_track: None,
        }
    }

    pub fn selection_track(mut self, track: SlideTrack) -> Self {
        self.selection_track = Some(track);
        self
    }
}

impl RenderOnce for ActivitySlot {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = cx.theme();
        let colors = theme.colors();
        let state = self.state;
        let count_badge = state.count.and_then(activity_count_label).map(|label| {
            h_flex()
                .absolute()
                .top(px(-2.0))
                .right(px(-3.0))
                .h(COUNT_BADGE_HEIGHT)
                .min_w(COUNT_BADGE_HEIGHT)
                .px(px(3.0))
                .justify_center()
                .rounded_full()
                .border_1()
                .border_color(colors.border_selected)
                .bg(theme.moon().surface_elevated)
                .text_color(colors.text)
                .text_size(px(9.0))
                .line_height(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .child(label)
        });
        let focus_ring = BoxShadow {
            color: colors.border_focused,
            offset: point(px(0.0), px(0.0)),
            blur_radius: px(0.0),
            spread_radius: px(2.0),
            inset: true,
        };

        h_flex()
            .id(self.id.clone())
            .relative()
            .w_full()
            .justify_center()
            .child(
                div()
                    .relative()
                    .rounded(px(6.0))
                    .when(state.force_hover, |slot| {
                        slot.bg(colors.ghost_element_hover)
                    })
                    .child(self.button)
                    .when(state.force_focus_visible, |slot| {
                        slot.child(
                            div()
                                .absolute()
                                .inset_0()
                                .rounded(px(6.0))
                                .shadow(vec![focus_ring]),
                        )
                    })
                    .children(count_badge)
                    .when(state.needs_sign_in, |slot| {
                        slot.child(
                            div()
                                .id("activity-bar-accounts-sign-in-badge")
                                .absolute()
                                .top(px(1.0))
                                .right(px(1.0))
                                .child(
                                    StatusGlyph::new(StatusGlyphKind::WarningTriangle)
                                        .size(SIGN_IN_TRIANGLE_SIZE),
                                ),
                        )
                    }),
            )
            .when(state.selected, |this| {
                this.when_some(self.selection_track, |this, track| {
                    this.child(track.anchor(self.id))
                })
            })
    }
}

/// The 2×20 selection bar at the activity bar's edge. One bar per activity bar slides
/// between rows in 240ms; it is Selene with a 6px glow while the panel has focus and grey
/// without glow otherwise (CHR-06).
#[derive(IntoElement)]
pub struct ActivitySelectionBar {
    track: SlideTrack,
    panel_focused: bool,
    on_right: bool,
}

impl ActivitySelectionBar {
    pub fn new(track: SlideTrack, panel_focused: bool, on_right: bool) -> Self {
        Self {
            track,
            panel_focused,
            on_right,
        }
    }
}

impl RenderOnce for ActivitySelectionBar {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let moon = cx.theme().moon();
        let (color, glow) = if self.panel_focused {
            (moon.accent_human, Some(moon.accent_human.opacity(0.25)))
        } else {
            (cx.theme().colors().text_muted, None)
        };
        let motion = SlideMotion::selection_bar(cx.reduce_motion());
        let track = self.track;
        let on_right = self.on_right;
        canvas(
            |_, _, _| {},
            move |container, _, window, _| {
                let Some(slide) = track.resolve(Axis::Vertical, container, motion, Instant::now())
                else {
                    return;
                };
                if slide.animating {
                    window.request_animation_frame();
                }
                let center = (slide.start + slide.end) / 2.0;
                let left = if on_right {
                    container.right() - SELECTION_BAR_WIDTH
                } else {
                    container.left()
                };
                let bounds = Bounds::new(
                    point(left, center - SELECTION_BAR_HEIGHT / 2.0),
                    size(SELECTION_BAR_WIDTH, SELECTION_BAR_HEIGHT),
                );
                let radius = Corners::all(SELECTION_BAR_WIDTH / 2.0);
                if let Some(glow) = glow {
                    window.paint_drop_shadows(
                        bounds,
                        radius,
                        &[BoxShadow {
                            color: glow.opacity(glow.a * slide.opacity),
                            offset: point(px(0.0), px(0.0)),
                            blur_radius: px(6.0),
                            spread_radius: px(0.0),
                            inset: false,
                        }],
                    );
                }
                window.paint_quad(
                    fill(bounds, color.opacity(color.a * slide.opacity)).corner_radii(radius),
                );
            },
        )
        .absolute()
        .inset_0()
    }
}

/// The cells of the "Activity bar" row of the Chrome card.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ActivityBarPreviewState {
    Default,
    Hover,
    Selected,
    SelectedUnfocused,
    Count,
    CountOverflow,
    NeedsSignIn,
    FocusVisible,
}

impl ActivityBarPreviewState {
    pub const ALL: [Self; 8] = [
        Self::Default,
        Self::Hover,
        Self::Selected,
        Self::SelectedUnfocused,
        Self::Count,
        Self::CountOverflow,
        Self::NeedsSignIn,
        Self::FocusVisible,
    ];

    /// The card cell's caption.
    pub fn caption(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Hover => "hover",
            Self::Selected => "selected",
            Self::SelectedUnfocused => "selected, panel unfocused",
            Self::Count => "count (neutral)",
            Self::CountOverflow => "count overflow",
            Self::NeedsSignIn => "needs sign-in",
            Self::FocusVisible => "focus-visible",
        }
    }

    fn button_state(self) -> ActivityButtonState {
        ActivityButtonState {
            selected: matches!(self, Self::Selected | Self::SelectedUnfocused),
            count: match self {
                Self::Count => Some(12),
                Self::CountOverflow => Some(150),
                _ => None,
            },
            needs_sign_in: self == Self::NeedsSignIn,
            force_hover: self == Self::Hover,
            force_focus_visible: self == Self::FocusVisible,
        }
    }
}

/// Chrome card, "Activity bar" row: one 44px-wide cell drawn from plain data with the same
/// [`ActivitySlot`], button and [`ActivitySelectionBar`] as the live activity bar.
pub fn activity_bar_preview(
    state: ActivityBarPreviewState,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let id = ElementId::from(("activity-bar-preview", state as usize));
    let button_state = state.button_state();
    let track = SlideTrack::keyed(id.clone(), window, cx);
    let icon = if state == ActivityBarPreviewState::NeedsSignIn {
        IconName::Person
    } else {
        IconName::ActivityExplorer
    };
    let icon_rems =
        rems(f32::from(crate::moon_frame::ACTIVITY_BAR_ICON_SIZE) / f32::from(window.rem_size()));
    let colors = cx.theme().colors();
    v_flex()
        .id(id.clone())
        .relative()
        .w(crate::moon_frame::ACTIVITY_BAR_WIDTH)
        .h(px(52.0))
        .justify_center()
        .bg(colors.status_bar_background)
        .border_1()
        .border_color(colors.border)
        .rounded(px(6.0))
        .child(
            ActivitySlot::new(
                (id, "slot"),
                activity_icon_button(
                    "activity-bar-preview-button",
                    icon,
                    button_state.selected || button_state.force_hover,
                    crate::moon_frame::ACTIVITY_BAR_SLOT_SIZE,
                    icon_rems,
                ),
                button_state,
            )
            .selection_track(track.clone()),
        )
        .child(ActivitySelectionBar::new(
            track,
            state != ActivityBarPreviewState::SelectedUnfocused,
            false,
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dock::{DockPosition, Panel, PanelEvent, PanelSizeState};
    use crate::tests::init_test;
    use gpui::{EventEmitter, Focusable, TestAppContext, actions, div};
    use project::{FakeFs, Project};

    #[test]
    fn count_badge_label_caps_at_99() {
        assert_eq!(activity_count_label(0), None);
        assert_eq!(activity_count_label(12).as_deref(), Some("12"));
        assert_eq!(activity_count_label(99).as_deref(), Some("99"));
        assert_eq!(activity_count_label(100).as_deref(), Some("99+"));
    }

    #[test]
    fn preview_states_cover_the_card_row() {
        assert_eq!(ActivityBarPreviewState::ALL.len(), 8);
        let overflow = ActivityBarPreviewState::CountOverflow.button_state();
        assert_eq!(
            overflow.count.and_then(activity_count_label).as_deref(),
            Some("99+")
        );
        assert!(
            ActivityBarPreviewState::SelectedUnfocused
                .button_state()
                .selected
        );
        assert!(
            ActivityBarPreviewState::NeedsSignIn
                .button_state()
                .needs_sign_in
        );
    }

    actions!(activity_bar_test, [ToggleFirstPanel, ToggleSecondPanel]);

    const KEYS: [&str; 2] = ["OutlinePanel", "ProjectPanel"];

    struct IconPanel<const INDEX: usize> {
        focus_handle: FocusHandle,
    }

    impl<const INDEX: usize> EventEmitter<PanelEvent> for IconPanel<INDEX> {}

    impl<const INDEX: usize> Focusable for IconPanel<INDEX> {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl<const INDEX: usize> Render for IconPanel<INDEX> {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().track_focus(&self.focus_handle(cx))
        }
    }

    impl<const INDEX: usize> Panel for IconPanel<INDEX> {
        fn persistent_name() -> &'static str {
            KEYS[INDEX]
        }

        fn panel_key() -> &'static str {
            KEYS[INDEX]
        }

        fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
            DockPosition::Left
        }

        fn position_is_valid(&self, position: DockPosition) -> bool {
            position == DockPosition::Left
        }

        fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

        fn default_size(&self, _window: &Window, _cx: &App) -> Pixels {
            px(300.)
        }

        fn initial_size_state(&self, _window: &Window, _cx: &App) -> PanelSizeState {
            PanelSizeState {
                size: None,
                flex: None,
            }
        }

        fn icon(&self, _window: &Window, _cx: &App) -> Option<IconName> {
            Some(IconName::FileTree)
        }

        fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
            Some(KEYS[INDEX])
        }

        fn toggle_action(&self) -> Box<dyn Action> {
            if INDEX == 0 {
                ToggleFirstPanel.boxed_clone()
            } else {
                ToggleSecondPanel.boxed_clone()
            }
        }

        fn activation_priority(&self) -> u32 {
            INDEX as u32
        }
    }

    #[gpui::test]
    async fn test_activity_bar_entries_and_toggle(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            crate::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());

        workspace.update_in(cx, |workspace, window, cx| {
            let outline_panel = cx.new(|cx| IconPanel::<0> {
                focus_handle: cx.focus_handle(),
            });
            let project_panel = cx.new(|cx| IconPanel::<1> {
                focus_handle: cx.focus_handle(),
            });
            workspace.add_panel(outline_panel, window, cx);
            workspace.add_panel(project_panel, window, cx);
        });
        // Real panels register their toggle actions on the workspace during
        // app init; global handlers stand in for that here.
        let window_handle = cx.update(|window, _| window.window_handle());
        cx.update(|_, cx| {
            let first_workspace = workspace.clone();
            cx.on_action(move |_: &ToggleFirstPanel, cx| {
                let workspace = first_workspace.clone();
                // The action is dispatched inside a window update, so the
                // toggle has to wait until that update finishes.
                cx.defer(move |cx| {
                    window_handle
                        .update(cx, |_, window, cx| {
                            workspace.update(cx, |workspace, cx| {
                                workspace.toggle_panel_focus::<IconPanel<0>>(window, cx);
                            })
                        })
                        .ok();
                });
            });
            let second_workspace = workspace.clone();
            cx.on_action(move |_: &ToggleSecondPanel, cx| {
                let workspace = second_workspace.clone();
                // The action is dispatched inside a window update, so the
                // toggle has to wait until that update finishes.
                cx.defer(move |cx| {
                    window_handle
                        .update(cx, |_, window, cx| {
                            workspace.update(cx, |workspace, cx| {
                                workspace.toggle_panel_focus::<IconPanel<1>>(window, cx);
                            })
                        })
                        .ok();
                });
            });
        });
        cx.run_until_parked();

        let keys = workspace.update_in(cx, |workspace, window, cx| {
            workspace.activity_bar().read(cx).entry_keys(window, cx)
        });
        assert_eq!(keys, vec!["ProjectPanel", "OutlinePanel"]);

        let is_open =
            workspace.read_with(cx, |workspace, cx| workspace.left_dock().read(cx).is_open());
        assert!(!is_open);

        workspace.update_in(cx, |workspace, window, cx| {
            workspace
                .activity_bar()
                .clone()
                .update(cx, |activity_bar, cx| {
                    assert!(activity_bar.activate_entry("OutlinePanel", window, cx));
                });
        });
        cx.run_until_parked();

        let (is_open, active_index) = workspace.read_with(cx, |workspace, cx| {
            let dock = workspace.left_dock().read(cx);
            (dock.is_open(), dock.active_panel_index())
        });
        assert!(is_open, "activating an inactive entry opens its dock");
        assert_eq!(active_index, Some(0));

        workspace.update_in(cx, |workspace, window, cx| {
            workspace
                .activity_bar()
                .clone()
                .update(cx, |activity_bar, cx| {
                    assert!(activity_bar.activate_entry("ProjectPanel", window, cx));
                });
        });
        cx.run_until_parked();

        let (is_open, active_index) = workspace.read_with(cx, |workspace, cx| {
            let dock = workspace.left_dock().read(cx);
            (dock.is_open(), dock.active_panel_index())
        });
        assert!(is_open);
        assert_eq!(
            active_index,
            Some(1),
            "activating another entry switches panels"
        );

        workspace.update_in(cx, |workspace, window, cx| {
            workspace
                .activity_bar()
                .clone()
                .update(cx, |activity_bar, cx| {
                    assert!(activity_bar.activate_entry("ProjectPanel", window, cx));
                });
        });
        cx.run_until_parked();

        let is_open =
            workspace.read_with(cx, |workspace, cx| workspace.left_dock().read(cx).is_open());
        assert!(!is_open, "activating the active entry closes the dock");

        workspace.update_in(cx, |workspace, window, cx| {
            workspace
                .activity_bar()
                .clone()
                .update(cx, |activity_bar, cx| {
                    activity_bar.move_entry("OutlinePanel", "ProjectPanel", window, cx);
                });
        });
        cx.run_until_parked();

        let keys = workspace.update_in(cx, |workspace, window, cx| {
            workspace.activity_bar().read(cx).entry_keys(window, cx)
        });
        assert_eq!(
            keys,
            vec!["OutlinePanel", "ProjectPanel"],
            "dropping an entry on another takes that entry's slot"
        );
        let stored = cx.update(|_, cx| {
            db::kvp::KeyValueStore::global(cx)
                .read_kvp(ORDER_KEY)
                .unwrap()
                .unwrap()
        });
        assert_eq!(stored, r#"["OutlinePanel","ProjectPanel"]"#);
    }

    struct DummyAgentPanel {
        focus_handle: FocusHandle,
    }

    impl EventEmitter<PanelEvent> for DummyAgentPanel {}

    impl Focusable for DummyAgentPanel {
        fn focus_handle(&self, _cx: &App) -> FocusHandle {
            self.focus_handle.clone()
        }
    }

    impl Render for DummyAgentPanel {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div().track_focus(&self.focus_handle(cx))
        }
    }

    impl Panel for DummyAgentPanel {
        fn persistent_name() -> &'static str {
            "Agent Panel"
        }

        fn panel_key() -> &'static str {
            "AgentPanel"
        }

        fn position(&self, _window: &Window, _cx: &App) -> DockPosition {
            DockPosition::Right
        }

        fn position_is_valid(&self, position: DockPosition) -> bool {
            position == DockPosition::Right
        }

        fn set_position(&mut self, _: DockPosition, _: &mut Window, _: &mut Context<Self>) {}

        fn default_size(&self, _window: &Window, _cx: &App) -> Pixels {
            px(400.)
        }

        fn icon(&self, _window: &Window, _cx: &App) -> Option<IconName> {
            Some(IconName::ActivityAgent)
        }

        fn icon_tooltip(&self, _window: &Window, _cx: &App) -> Option<&'static str> {
            Some("Agent Panel")
        }

        fn toggle_action(&self) -> Box<dyn Action> {
            ToggleFirstPanel.boxed_clone()
        }

        fn activation_priority(&self) -> u32 {
            10
        }

        fn is_agent_panel(&self) -> bool {
            true
        }
    }

    #[gpui::test]
    async fn test_activity_bar_matches_07_excludes_agent_and_tracks_sign_in(
        cx: &mut TestAppContext,
    ) {
        init_test(cx);
        assert!(!DEFAULT_ORDER.contains(&"AgentPanel"));

        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (multi_workspace, cx) = cx.add_window_view(|window, cx| {
            crate::MultiWorkspace::test_new(project.clone(), window, cx)
        });
        let workspace =
            multi_workspace.read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone());

        workspace.update_in(cx, |workspace, window, cx| {
            window.set_rem_size(px(16.0));
            assert_eq!(icon_size(window, cx), px(20.0));
            assert_eq!(button_height(window, cx), px(32.0));
            assert_eq!(
                button_height(window, cx),
                crate::moon_frame::ACTIVITY_BAR_SLOT_SIZE
            );
            assert_eq!(bar_width(window, cx), px(44.0));
            assert_eq!(bar_width(window, cx), crate::moon_frame::ACTIVITY_BAR_WIDTH);

            let project_panel = cx.new(|cx| IconPanel::<1> {
                focus_handle: cx.focus_handle(),
            });
            let agent_panel = cx.new(|cx| DummyAgentPanel {
                focus_handle: cx.focus_handle(),
            });
            workspace.add_panel(project_panel, window, cx);
            workspace.add_panel(agent_panel, window, cx);
        });
        cx.run_until_parked();

        let keys = workspace.update_in(cx, |workspace, window, cx| {
            workspace.activity_bar().read(cx).entry_keys(window, cx)
        });
        assert_eq!(
            keys,
            vec!["ProjectPanel"],
            "agent panels must live on Orbit rail, not in the activity bar (07 §2)"
        );

        let needs_sign_in_initially = workspace.read_with(cx, |workspace, cx| {
            workspace.activity_bar().read(cx).accounts_need_sign_in(cx)
        });
        assert!(!needs_sign_in_initially);

        let subscription = cx.update(|_, cx| {
            crate::register_agent_activity_provider(cx, |_, _| Some(AgentActivity::SignIn))
        });
        let needs_sign_in = workspace.read_with(cx, |workspace, cx| {
            workspace.activity_bar().read(cx).accounts_need_sign_in(cx)
        });
        assert!(needs_sign_in);

        drop(subscription);
        let needs_sign_in_after_drop = workspace.read_with(cx, |workspace, cx| {
            workspace.activity_bar().read(cx).accounts_need_sign_in(cx)
        });
        assert!(!needs_sign_in_after_drop);
    }
}
