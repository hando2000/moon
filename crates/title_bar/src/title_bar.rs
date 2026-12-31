mod application_menu;
mod onboarding_banner;
pub mod title_bar_scene;
mod title_bar_settings;
pub mod title_controls;
mod update_version;

use crate::application_menu::{ApplicationMenu, show_menus};
use arrayvec::ArrayVec;
use git_ui_core::worktree_picker::WorktreePicker;
pub use platform_title_bar::{
    self, DraggedWindowTab, MergeAllWindows, MoveTabToNewWindow, PlatformTitleBar,
    ShowNextWindowTab, ShowPreviousWindowTab,
};
use project::{linked_worktree_short_name, repo_identity_path, repo_identity_path_if_local};

#[cfg(not(target_os = "macos"))]
use crate::application_menu::{
    ActivateDirection, ActivateMenuLeft, ActivateMenuRight, OpenApplicationMenu,
};

use gpui::{
    Action, AnyElement, App, BoxShadow, Context, Entity, Focusable, InteractiveElement,
    IntoElement, MouseButton, ParentElement, Render, Role, Styled, Subscription, WeakEntity,
    Window, actions, div, point,
};
use onboarding_banner::OnboardingBanner;
use project::{
    Project, git_store::GitStoreEvent, project_settings::ProjectSettings,
    trusted_worktrees::TrustedWorktrees,
};
use remote::RemoteConnectionOptions;
use settings::Settings as _;

use std::{path::Path, rc::Rc};
use theme::ActiveTheme;
use title_bar_scene::{
    AGENT_STATUS_MIN_WIDTH, AgentStatus, agent_status_aria_label, agent_status_from_sessions,
    agent_status_pill, branch_label, layer_status_pill, layer_switch, layer_switch_segment,
    moon_bar_trigger, no_project_label,
};
use title_bar_settings::TitleBarSettings;
use title_controls::ProjectButton;
use ui::{
    ButtonLike, IconWithIndicator, Indicator, PopoverMenu, PopoverMenuHandle, TintColor, Tooltip,
    prelude::*, utils::platform_title_bar_height,
};
use update_version::UpdateVersion;
use util::ResultExt;
use workspace::{
    AccessibleMode, AgentActivity, MultiWorkspace, ProjectGroupKey, ToggleWorktreeSecurity,
    Workspace,
    center_layer::{CenterLayerSpec, LayerStatus, center_layers},
};

use moon_actions::OpenRemote;

pub use onboarding_banner::restore_banner;

const MAX_PROJECT_NAME_LENGTH: usize = 40;
const MAX_PROJECT_TABS: usize = 6;
const MAX_PROJECT_TAB_NAME_LENGTH: usize = 24;
const MAX_BRANCH_NAME_LENGTH: usize = 40;
const MAX_SHORT_SHA_LENGTH: usize = 8;

fn linked_worktree_name_anchor<'a>(
    main_worktree_path: Option<&'a Path>,
    repository_identity_path: Option<&'a Path>,
    is_linked_worktree: bool,
) -> Option<&'a Path> {
    main_worktree_path.or_else(|| {
        is_linked_worktree
            .then_some(repository_identity_path)
            .flatten()
    })
}

actions!(
    title_bar,
    [
        /// Opens the project switcher from the title bar's project button.
        ToggleProjectMenu,
        /// Switches to a different git branch.
        SwitchBranch,
        /// A debug action to simulate an update being available to test the update banner UI.
        SimulateUpdateAvailable
    ]
);

pub fn init(cx: &mut App) {
    platform_title_bar::PlatformTitleBar::init(cx);

    cx.observe_new(|workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        let multi_workspace = workspace.multi_workspace().cloned();
        let item = cx.new(|cx| TitleBar::new("title-bar", workspace, multi_workspace, window, cx));
        workspace.set_titlebar_item(item.into(), window, cx);

        workspace.register_action(|workspace, _: &ToggleProjectMenu, window, cx| {
            if let Some(titlebar) = workspace
                .titlebar_item()
                .and_then(|item| item.downcast::<TitleBar>().ok())
            {
                let handle = titlebar.read(cx).project_switcher_handle.clone();
                handle.toggle(window, cx);
            }
        });

        workspace.register_action(|workspace, _: &SimulateUpdateAvailable, _window, cx| {
            if let Some(titlebar) = workspace
                .titlebar_item()
                .and_then(|item| item.downcast::<TitleBar>().ok())
            {
                titlebar.update(cx, |titlebar, cx| {
                    titlebar.toggle_update_simulation(cx);
                });
            }
        });

        #[cfg(not(target_os = "macos"))]
        workspace.register_action(|workspace, action: &OpenApplicationMenu, window, cx| {
            if let Some(titlebar) = workspace
                .titlebar_item()
                .and_then(|item| item.downcast::<TitleBar>().ok())
            {
                titlebar.update(cx, |titlebar, cx| {
                    if let Some(ref menu) = titlebar.application_menu {
                        menu.update(cx, |menu, cx| menu.open_menu(action, window, cx));
                    }
                });
            }
        });

        #[cfg(not(target_os = "macos"))]
        workspace.register_action(|workspace, _: &ActivateMenuRight, window, cx| {
            if let Some(titlebar) = workspace
                .titlebar_item()
                .and_then(|item| item.downcast::<TitleBar>().ok())
            {
                titlebar.update(cx, |titlebar, cx| {
                    if let Some(ref menu) = titlebar.application_menu {
                        menu.update(cx, |menu, cx| {
                            menu.navigate_menus_in_direction(ActivateDirection::Right, window, cx)
                        });
                    }
                });
            }
        });

        #[cfg(not(target_os = "macos"))]
        workspace.register_action(|workspace, _: &ActivateMenuLeft, window, cx| {
            if let Some(titlebar) = workspace
                .titlebar_item()
                .and_then(|item| item.downcast::<TitleBar>().ok())
            {
                titlebar.update(cx, |titlebar, cx| {
                    if let Some(ref menu) = titlebar.application_menu {
                        menu.update(cx, |menu, cx| {
                            menu.navigate_menus_in_direction(ActivateDirection::Left, window, cx)
                        });
                    }
                });
            }
        });
    })
    .detach();
}

/// Large enough that the other items of the slot keep their width until Orbit's pill is at its
/// smallest.
const ORBIT_STATUS_SHRINK: f32 = 1_000_000.0;

/// For controls that switch layers: a click on the one for what is already shown would otherwise
/// leave the focus in the title bar.
fn keep_focus(_: &gpui::MouseDownEvent, window: &mut Window, _: &mut App) {
    window.prevent_default();
}

fn project_group_name(key: &ProjectGroupKey) -> String {
    let name = key
        .path_list()
        .ordered_paths()
        .filter_map(|path| path.file_name())
        .map(|name| name.to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join(", ");
    util::truncate_and_trailoff(&name, MAX_PROJECT_TAB_NAME_LENGTH)
}

fn render_project_tab(
    index: usize,
    key: ProjectGroupKey,
    activity: Option<AgentActivity>,
    harvest: gpui::Hsla,
) -> impl IntoElement {
    let mut tooltip_lines: Vec<String> = key
        .path_list()
        .ordered_paths()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
    if let Some(activity) = activity {
        tooltip_lines.push(match activity {
            AgentActivity::Working => ui_text::text!("Agent working").to_string(),
            AgentActivity::NeedsInput => ui_text::text!("Agent needs you").to_string(),
            AgentActivity::ToReview(_) => ui_text::text!("Changes to review").to_string(),
            AgentActivity::Error => ui_text::text!("Agent error").to_string(),
            AgentActivity::SignIn => ui_text::text!("Sign in required").to_string(),
        });
    }
    let tooltip: SharedString = tooltip_lines.join("\n").into();
    ButtonLike::new(("project_tab", index))
        .child(
            h_flex()
                .gap_1()
                .child(
                    Label::new(project_group_name(&key))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
                .when_some(activity, |this, activity| match activity {
                    AgentActivity::Working
                    | AgentActivity::ToReview(_)
                    | AgentActivity::NeedsInput => {
                        this.child(div().size(px(6.0)).rounded_full().bg(harvest).flex_none())
                    }
                    AgentActivity::SignIn => this.child(
                        Icon::new(IconName::Warning)
                            .size(IconSize::XSmall)
                            .color(Color::Warning),
                    ),
                    AgentActivity::Error => this.child(Indicator::dot().color(Color::Error)),
                }),
        )
        .tooltip(Tooltip::text(tooltip))
        .on_click(move |_, window, cx| {
            recent_projects::switch_to_project_group(key.clone(), window, cx)
        })
}

#[derive(Clone)]
struct DraggedProjectTab {
    key: ProjectGroupKey,
    index: usize,
}

impl Render for DraggedProjectTab {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors();
        div()
            .font_ui(cx)
            .px_2()
            .py_0p5()
            .rounded_sm()
            .border_1()
            .border_color(colors.border)
            .bg(colors.elevated_surface_background)
            .child(Label::new(project_group_name(&self.key)).size(LabelSize::Small))
    }
}

fn draggable_project_tab(
    index: usize,
    key: ProjectGroupKey,
    active_key: ProjectGroupKey,
    multi_workspace: WeakEntity<MultiWorkspace>,
    tab: impl IntoElement,
) -> impl IntoElement {
    div()
        .id(("project_tab_drag", index))
        .rounded_sm()
        .on_drag(DraggedProjectTab { key, index }, |tab, _, _, cx| {
            cx.new(|_| tab.clone())
        })
        .drag_over::<DraggedProjectTab>(move |style, dragged, _, cx| {
            let style = style
                .bg(cx.theme().colors().drop_target_background)
                .border_color(cx.theme().colors().drop_target_border);
            if index < dragged.index {
                style.border_l_2()
            } else if index > dragged.index {
                style.border_r_2()
            } else {
                style
            }
        })
        .on_drop(move |dragged: &DraggedProjectTab, _, cx| {
            multi_workspace
                .update(cx, |multi_workspace, cx| {
                    let target = shown_drop_index(
                        &multi_workspace.project_group_keys(),
                        &active_key,
                        &dragged.key,
                        index,
                    );
                    multi_workspace.move_project_group(&dragged.key, target, cx);
                })
                .log_err();
        })
        .child(tab)
}

/// Caps a drop index so the dropped tab is not pushed into the hidden "+N" projects.
fn shown_drop_index<K: PartialEq>(keys: &[K], active: &K, dragged: &K, target: usize) -> usize {
    if dragged == active {
        return target;
    }
    keys.iter()
        .filter(|key| *key != dragged)
        .enumerate()
        .filter(|(_, key)| *key != active)
        .nth(MAX_PROJECT_TABS - 2)
        .map_or(target, |(last_shown_index, _)| target.min(last_shown_index))
}

pub struct TitleBar {
    platform_titlebar: Entity<PlatformTitleBar>,
    project: Entity<Project>,
    workspace: WeakEntity<Workspace>,
    multi_workspace: Option<WeakEntity<MultiWorkspace>>,
    application_menu: Option<Entity<ApplicationMenu>>,
    moon_bar_trigger_view: Option<(usize, gpui::AnyView)>,
    _subscriptions: Vec<Subscription>,
    banner: Option<Entity<OnboardingBanner>>,
    update_version: Entity<UpdateVersion>,
    project_switcher_handle: PopoverMenuHandle<recent_projects::RecentProjects>,
    #[cfg(test)]
    agent_status_for_test: Option<AgentStatus>,
}

impl Render for TitleBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.multi_workspace.is_none() {
            if let Some(mw) = self
                .workspace
                .upgrade()
                .and_then(|ws| ws.read(cx).multi_workspace().cloned())
            {
                self.multi_workspace = Some(mw.clone());
                self.observe_multi_workspace(&mw, cx);
                self.platform_titlebar.update(cx, |titlebar, _cx| {
                    titlebar.set_multi_workspace(mw);
                });
            }
        }

        let title_bar_settings = *TitleBarSettings::get_global(cx);
        let button_layout = title_bar_settings.button_layout;
        let is_git_enabled = ProjectSettings::get_global(cx).git.enabled.status;

        let show_menus = show_menus(cx);
        let has_project =
            self.worktree_count(cx) > 0 || self.project.read(cx).is_via_remote_server();

        let mut children = <ArrayVec<_, 5>>::new();

        let mut project_name = None;
        let mut repository = None;
        let mut linked_worktree_name = None;
        let active_file = self.workspace.upgrade().and_then(|workspace| {
            workspace
                .read(cx)
                .active_item(cx)
                .filter(|item| item.buffer_kind(cx) == workspace::item::ItemBufferKind::Singleton)
                .and_then(|item| item.project_path(cx))
        });
        if let Some((worktree, active_repository)) =
            Self::project_context(self.project.read(cx), active_file.as_ref(), cx)
        {
            repository = active_repository;
            let worktree_abs_path = worktree.read(cx).abs_path();
            project_name = worktree
                .read(cx)
                .root_name()
                .file_name()
                .map(|name| SharedString::from(name.to_string()));
            if let Some(repo) = &repository {
                let repo = repo.read(cx);
                let identity = repo_identity_path(&repo.common_dir_abs_path, repo.path_style);
                let identity_fallback =
                    repo_identity_path_if_local(&repo.common_dir_abs_path, repo.path_style);
                linked_worktree_name = linked_worktree_name_anchor(
                    repo.main_worktree_abs_path(),
                    identity_fallback,
                    repo.is_linked_worktree(),
                )
                .and_then(|name_anchor_path| {
                    linked_worktree_short_name(
                        name_anchor_path,
                        repo.work_directory_abs_path.as_ref(),
                        repo.path_style,
                    )
                })
                .or_else(|| {
                    repo.is_linked_worktree()
                        .then_some(project_name.clone())
                        .flatten()
                });

                let display_name = if identity.extension() == Some(std::ffi::OsStr::new("git")) {
                    identity.file_stem()
                } else {
                    repo.path_style.file_name(identity)
                };

                if let Some(repo_name) = display_name.and_then(|n| n.to_str()) {
                    let visible_worktrees_in_repo = self.visible_worktrees_in_repository(repo, cx);
                    let name = if visible_worktrees_in_repo == 1 {
                        if let Ok(relative) =
                            worktree_abs_path.strip_prefix(&*repo.work_directory_abs_path)
                        {
                            if relative.as_os_str().is_empty() {
                                repo_name.to_string()
                            } else {
                                format!("{}/{}", repo_name, relative.display())
                            }
                        } else {
                            repo_name.to_string()
                        }
                    } else {
                        repo_name.to_string()
                    };
                    project_name = Some(SharedString::from(name));
                }
            }
        }

        let center_layers = center_layers(cx);
        let layer_switch = self.render_layer_switch(&center_layers, cx);

        children.push(
            h_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .justify_start()
                .overflow_x_hidden()
                .child(
                    h_flex()
                        .h_full()
                        .items_center()
                        .gap_0p5()
                        // Lets the project and branch give way to the switch.
                        .when(layer_switch.is_some(), |this| {
                            this.min_w_0().overflow_x_hidden()
                        })
                        .child(div().mr_2().flex_none().child(ui::MoonMark::small()))
                        .map(|title_bar| {
                            let mut render_project_items = title_bar_settings.show_branch_name
                                || title_bar_settings.show_project_items;
                            title_bar
                                .when_some(
                                    self.application_menu.clone().filter(|_| !show_menus),
                                    |title_bar, menu| {
                                        // Hide the project/branch items to make room when the
                                        // menu bar is expanded -- except in accessible mode,
                                        // where the menu bar is always expanded but those
                                        // controls must still remain reachable.
                                        render_project_items &= !menu
                                            .update(cx, |menu, cx| menu.all_menus_shown(cx))
                                            || cx.accessible_mode();
                                        title_bar.child(menu)
                                    },
                                )
                                .children(self.render_restricted_mode(cx))
                                .when(!has_project, |title_bar| {
                                    title_bar.child(no_project_label(cx))
                                })
                                .when(render_project_items && has_project, |title_bar| {
                                    title_bar
                                        .when(title_bar_settings.show_project_items, |title_bar| {
                                            title_bar.children(self.render_project_host(cx)).child(
                                                self.render_project_tabs(project_name, window, cx),
                                            )
                                        })
                                        .when_some(
                                            repository.filter(|_| is_git_enabled),
                                            |title_bar, repository| {
                                                title_bar.children(self.render_worktree_and_branch(
                                                    repository,
                                                    linked_worktree_name,
                                                    cx,
                                                ))
                                            },
                                        )
                                })
                        })
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation()),
                )
                .children(layer_switch)
                .into_any_element(),
        );

        let moon_bar_width =
            workspace::moon_frame::moon_bar_trigger_width(window.viewport_size().width);
        if has_project {
            let moon_bar_trigger = self.render_moon_bar_trigger(moon_bar_width, window, cx);
            children.push(
                h_flex()
                    .flex_none()
                    .h_full()
                    .items_center()
                    .justify_center()
                    .px_2()
                    .child(
                        div()
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .child(moon_bar_trigger),
                    )
                    .into_any_element(),
            );
        }
        let layer_statuses = self.render_layer_statuses(&center_layers, cx);
        let has_layer_status = !layer_statuses.is_empty();
        let agent_status = self.render_agent_status(has_layer_status, cx);

        let banner = title_bar_settings
            .show_onboarding_banner
            .then(|| self.banner.clone())
            .flatten();

        children.push(
            h_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .justify_end()
                .pr_2()
                .child(
                    h_flex()
                        // Without this the two statuses of a narrow window run under the Moon Bar.
                        .when(has_layer_status, |this| this.min_w_0())
                        .items_center()
                        .gap_1()
                        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                        .when_some(banner, |this, banner| this.child(banner))
                        .child(self.update_version.clone())
                        .children(layer_statuses)
                        .children(agent_status),
                )
                .into_any_element(),
        );

        if show_menus {
            self.platform_titlebar.update(cx, |this, _| {
                this.set_button_layout(button_layout);
                this.set_children(
                    self.application_menu
                        .clone()
                        .map(|menu| menu.into_any_element()),
                );
            });

            let height = platform_title_bar_height(window);
            let title_bar_color = self.platform_titlebar.update(cx, |platform_titlebar, cx| {
                platform_titlebar.title_bar_color(window, cx)
            });

            v_flex()
                .w_full()
                .child(self.platform_titlebar.clone().into_any_element())
                .child(
                    h_flex()
                        .bg(title_bar_color)
                        .h(height)
                        .pl_2()
                        .justify_between()
                        .w_full()
                        .children(children),
                )
                .into_any_element()
        } else {
            self.platform_titlebar.update(cx, |this, _| {
                this.set_button_layout(button_layout);
                this.set_children(children);
            });
            self.platform_titlebar.clone().into_any_element()
        }
    }
}

impl TitleBar {
    pub fn new(
        id: impl Into<ElementId>,
        workspace: &Workspace,
        multi_workspace: Option<WeakEntity<MultiWorkspace>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let project = workspace.project().clone();
        let git_store = project.read(cx).git_store().clone();
        let platform_style = PlatformStyle::platform();
        let application_menu = match platform_style {
            PlatformStyle::Mac => {
                if option_env!("ZED_USE_CROSS_PLATFORM_MENU").is_some() {
                    Some(cx.new(|cx| ApplicationMenu::new(window, cx)))
                } else {
                    None
                }
            }
            PlatformStyle::Linux | PlatformStyle::Windows => {
                Some(cx.new(|cx| ApplicationMenu::new(window, cx)))
            }
        };

        let mut subscriptions = Vec::new();
        subscriptions.push(
            cx.subscribe(&git_store, move |_, _, event, cx| match event {
                GitStoreEvent::ActiveRepositoryChanged(_)
                | GitStoreEvent::RepositoryUpdated(_, _, _)
                | GitStoreEvent::RepositoryAdded
                | GitStoreEvent::RepositoryRemoved(_) => {
                    cx.notify();
                }
                _ => {}
            }),
        );
        if let Some(workspace_entity) = workspace.weak_handle().upgrade() {
            subscriptions.push(cx.observe(&workspace_entity, |_, _, cx| cx.notify()));
            subscriptions.push(cx.subscribe(
                &workspace_entity,
                |_, _, event: &workspace::Event, cx| {
                    if matches!(
                        event,
                        workspace::Event::WorktreeCreationChanged
                            | workspace::Event::ActiveItemChanged
                    ) {
                        cx.notify();
                    }
                },
            ));
        }
        subscriptions.push(cx.observe_button_layout_changed(window, |_, _, cx| cx.notify()));
        if let Some(trusted_worktrees) = TrustedWorktrees::try_get_global(cx) {
            subscriptions.push(cx.subscribe(&trusted_worktrees, |_, _, _, cx| {
                cx.notify();
            }));
        }

        let update_version = cx.new(|cx| UpdateVersion::new(cx));
        let platform_titlebar = cx.new(|cx| {
            let mut titlebar = PlatformTitleBar::new(id, cx);
            if let Some(mw) = multi_workspace.clone() {
                titlebar = titlebar.with_multi_workspace(mw);
            }
            titlebar
        });

        if let Some(changes) = workspace::agent_activity_changes(cx) {
            subscriptions.push(cx.observe(&changes, |_, _, cx| cx.notify()));
        }
        let center_layer_changes = workspace::center_layer::ensure_center_layer_changes(cx);
        subscriptions.push(cx.observe(&center_layer_changes, |_, _, cx| cx.notify()));
        let moon_bar_changes = workspace::moon_frame::ensure_moon_bar_trigger_changes(cx);
        subscriptions.push(cx.observe(&moon_bar_changes, |this, _, cx| {
            this.moon_bar_trigger_view = None;
            cx.notify();
        }));

        if let Some(directory) = agent_spi::session_directory(cx) {
            subscriptions.push(cx.subscribe(&directory, |_, _, _, cx| cx.notify()));
        }
        if let Some(changes) = agent_spi::provider_status_changes(cx) {
            subscriptions.push(cx.observe(&changes, |_, _, cx| cx.notify()));
        }
        if let Some(changes) = agent_spi::agent_registry_changes(cx) {
            subscriptions.push(cx.observe(&changes, |_, _, cx| cx.notify()));
        }

        let banner = None;

        let mut this = Self {
            platform_titlebar,
            application_menu,
            workspace: workspace.weak_handle(),
            multi_workspace: multi_workspace.clone(),
            project,
            moon_bar_trigger_view: None,
            #[cfg(test)]
            agent_status_for_test: None,
            _subscriptions: subscriptions,
            banner,
            update_version,
            project_switcher_handle: PopoverMenuHandle::default(),
        };
        if let Some(multi_workspace) = multi_workspace {
            this.observe_multi_workspace(&multi_workspace, cx);
        }
        this
    }

    fn observe_multi_workspace(
        &mut self,
        multi_workspace: &WeakEntity<MultiWorkspace>,
        cx: &mut Context<Self>,
    ) {
        if let Some(multi_workspace) = multi_workspace.upgrade() {
            self._subscriptions
                .push(cx.observe(&multi_workspace, |_, _, cx| cx.notify()));
        }
    }

    fn render_moon_bar_trigger(
        &mut self,
        pill_width: Pixels,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some((factory_id, factory)) = workspace::moon_frame::moon_bar_trigger_factory(cx) {
            let view = match &self.moon_bar_trigger_view {
                Some((cached_id, view)) if *cached_id == factory_id => view.clone(),
                _ => {
                    let view = factory(window, cx);
                    self.moon_bar_trigger_view = Some((factory_id, view.clone()));
                    view
                }
            };
            return div()
                .id("title-bar-moon-bar-slot")
                .w(pill_width)
                .h(workspace::moon_frame::MOON_BAR_TRIGGER_HEIGHT)
                .child(view)
                .into_any_element();
        }
        self.moon_bar_trigger_view = None;

        let colors = cx.theme().colors();
        let focus_ring = BoxShadow {
            color: colors.border_focused,
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(2.),
            inset: false,
        };
        let hover_border = colors.border;
        let shortcut_hint = if cfg!(target_os = "macos") {
            "⌘P"
        } else {
            "Ctrl+P"
        };
        let shortcut = (pill_width >= px(300.0)).then(|| SharedString::new_static(shortcut_hint));

        moon_bar_trigger(pill_width, shortcut, cx)
            .id("title-bar-search-pill")
            .role(Role::Button)
            .aria_label(ui_text::text!("Search files, commands, symbols…"))
            .tab_index(0isize)
            .cursor_pointer()
            .hover(move |style| style.border_color(hover_border))
            .focus_visible(move |style| style.shadow(vec![focus_ring]))
            .tooltip(Tooltip::text(ui_text::text!(
                "Search files (⌘P) · Commands (⇧⌘P)"
            )))
            .on_click(cx.listener(|this, _, window, cx| {
                let action = moon_actions::moon_bar::Toggle { mode: None };
                if let Some(workspace) = this.workspace.upgrade() {
                    workspace
                        .read(cx)
                        .focus_handle(cx)
                        .dispatch_action(&action, window, cx);
                } else {
                    window.dispatch_action(action.boxed_clone(), cx);
                }
            }))
            .into_any_element()
    }

    fn agent_status(&self, cx: &App) -> Option<AgentStatus> {
        #[cfg(test)]
        if let Some(status) = self.agent_status_for_test.clone() {
            return Some(status);
        }
        let registry = agent_spi::agent_registry(cx);
        let sessions = agent_spi::session_directory(cx)
            .map(|directory| directory.read(cx).0.sessions(cx))
            .unwrap_or_default();
        let provider_status = agent_spi::provider_status(cx);
        let idle_provider = registry
            .profile_ids()
            .into_iter()
            .find(|id| {
                provider_status
                    .as_ref()
                    .is_none_or(|status| status.status(id).is_ready())
            })
            .map(|id| (registry.display_name(&id), registry.icon(&id)));
        agent_status_from_sessions(&sessions, |id| registry.display_name(id), idle_provider)
    }

    fn render_agent_status(
        &self,
        has_layer_status: bool,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let status = self.agent_status(cx)?;
        // A layer's status takes the slot, so Orbit shows only when it has something to say.
        if has_layer_status && matches!(status, AgentStatus::Idle { .. }) {
            return None;
        }
        // Beside a layer's status there is no room for the shortcut.
        let orbit_shortcut = (cfg!(target_os = "macos") && !has_layer_status)
            .then(|| SharedString::new_static("⌥⌘0"));
        let aria_label = agent_status_aria_label(&status);
        // Cut short, the pill no longer says whose status it is.
        let tooltip = if has_layer_status {
            aria_label.clone()
        } else {
            ui_text::text!("Open Orbit")
        };
        Some(
            agent_status_pill(&status, orbit_shortcut, None, cx)
                // Orbit gives up its text first: only the layer's status says it needs the person.
                .when(has_layer_status, |this| {
                    this.flex_shrink(ORBIT_STATUS_SHRINK)
                        .min_w(AGENT_STATUS_MIN_WIDTH)
                        .overflow_hidden()
                })
                .id("title-bar-agent-status")
                .debug_selector(|| "title-bar-agent-status".into())
                .role(Role::Button)
                .aria_label(aria_label)
                .tab_index(0isize)
                .cursor_pointer()
                .tooltip(Tooltip::text(tooltip))
                .on_click(cx.listener(|this, _, window, cx| {
                    let action = moon_actions::agent::ToggleOrbit;
                    if let Some(workspace) = this.workspace.upgrade() {
                        workspace
                            .read(cx)
                            .focus_handle(cx)
                            .dispatch_action(&action, window, cx);
                    } else {
                        window.dispatch_action(action.boxed_clone(), cx);
                    }
                }))
                .into_any_element(),
        )
    }

    fn render_layer_switch(
        &self,
        layers: &[(usize, Rc<CenterLayerSpec>)],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if layers.is_empty() {
            return None;
        }
        let shown = self
            .workspace
            .upgrade()
            .and_then(|workspace| workspace.read(cx).shown_center_layer().cloned());
        let code =
            self.render_layer_switch_segment(0, ui_text::text!("Code"), None, shown.is_none(), cx);
        let segments: Vec<_> = layers
            .iter()
            .enumerate()
            .map(|(index, (_, spec))| {
                self.render_layer_switch_segment(
                    index + 1,
                    spec.label.clone(),
                    Some(spec.id.clone()),
                    shown.as_ref() == Some(&spec.id),
                    cx,
                )
            })
            .collect();
        Some(
            div()
                .flex_none()
                .ml_2()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(layer_switch(cx).child(code).children(segments))
                .into_any_element(),
        )
    }

    fn render_layer_switch_segment(
        &self,
        index: usize,
        label: SharedString,
        layer: Option<SharedString>,
        selected: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let workspace = self.workspace.clone();
        let hover = cx.theme().colors().ghost_element_hover;
        let selector = format!("title-bar-layer-{index}");
        layer_switch_segment(label.clone(), selected, cx)
            .id(("title-bar-layer", index))
            .debug_selector(move || selector)
            .role(Role::Button)
            .aria_label(label)
            .aria_selected(selected)
            .tab_index(0isize)
            .cursor_pointer()
            .when(!selected, |this| this.hover(move |style| style.bg(hover)))
            .on_mouse_down(MouseButton::Left, keep_focus)
            .on_click(move |_, window, cx| {
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_center_layer(layer.clone(), window, cx)
                    })
                    .log_err();
            })
            .into_any_element()
    }

    fn render_layer_statuses(
        &self,
        layers: &[(usize, Rc<CenterLayerSpec>)],
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        layers
            .iter()
            .enumerate()
            .filter_map(|(index, (_, spec))| {
                let LayerStatus {
                    text,
                    needs_person,
                    on_click,
                } = spec.status.as_ref()?(&self.workspace, cx)?;
                let workspace = self.workspace.clone();
                let layer = spec.id.clone();
                let aria_label =
                    ui_text::text!("{status}. Open {layer}", status = text, layer = spec.label);
                let selector = format!("title-bar-layer-status-{index}");
                Some(
                    layer_status_pill(text, needs_person, cx)
                        .id(("title-bar-layer-status", index))
                        .debug_selector(move || selector)
                        .role(Role::Button)
                        .aria_label(aria_label.clone())
                        .tab_index(0isize)
                        .cursor_pointer()
                        .tooltip(Tooltip::text(aria_label))
                        .on_mouse_down(MouseButton::Left, keep_focus)
                        .on_click(move |_, window, cx| {
                            workspace
                                .update(cx, |workspace, cx| {
                                    workspace.show_center_layer(Some(layer.clone()), window, cx)
                                })
                                .log_err();
                            on_click(window, cx);
                        })
                        .into_any_element(),
                )
            })
            .collect()
    }

    fn worktree_count(&self, cx: &App) -> usize {
        self.project.read(cx).visible_worktrees(cx).count()
    }

    fn toggle_update_simulation(&mut self, cx: &mut Context<Self>) {
        self.update_version
            .update(cx, |banner, cx| banner.update_simulation(cx));
        cx.notify();
    }

    fn project_context(
        project: &Project,
        active_file: Option<&project::ProjectPath>,
        cx: &App,
    ) -> Option<(
        Entity<project::Worktree>,
        Option<Entity<project::git_store::Repository>>,
    )> {
        let git_store = project.git_store().read(cx);
        if let Some(path) = active_file {
            let worktree = project.worktree_for_id(path.worktree_id, cx)?;
            // The active repository can still belong to a previous file outside this worktree.
            let repository = git_store
                .repository_and_path_for_project_path(path, cx)
                .map(|(repository, _)| repository);
            return Some((worktree, repository));
        }

        let worktree = project
            .active_repository(cx)
            .and_then(|repository| {
                let root = &repository.read(cx).work_directory_abs_path;
                project
                    .visible_worktrees(cx)
                    .find(|tree| tree.read(cx).abs_path().starts_with(root.as_ref()))
            })
            .or_else(|| project.visible_worktrees(cx).next())?;
        let root_path = project::ProjectPath {
            worktree_id: worktree.read(cx).id(),
            path: util::rel_path::RelPath::empty().into(),
        };
        let repository = git_store
            .repository_and_path_for_project_path(&root_path, cx)
            .map(|(repository, _)| repository);
        Some((worktree, repository))
    }

    fn visible_worktrees_in_repository(
        &self,
        repository: &project::git_store::Repository,
        cx: &App,
    ) -> usize {
        let repo_path = &repository.work_directory_abs_path;
        self.project
            .read(cx)
            .visible_worktrees(cx)
            .filter(|worktree| {
                let worktree_path = worktree.read(cx).abs_path();
                worktree_path == *repo_path || worktree_path.starts_with(repo_path.as_ref())
            })
            .count()
    }

    fn render_remote_project_connection(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let workspace = self.workspace.clone();

        let options = self.project.read(cx).remote_connection_options(cx)?;
        let host: SharedString = options.display_name().into();

        let (nickname, tooltip_title, icon) = match options {
            RemoteConnectionOptions::Ssh(options) => (
                options.nickname.map(|nick| nick.into()),
                ui_text::text!("Remote Project"),
                IconName::Server,
            ),
            RemoteConnectionOptions::Wsl(_) => {
                (None, ui_text::text!("Remote Project"), IconName::Linux)
            }
            RemoteConnectionOptions::Docker(_) => {
                (None, ui_text::text!("Dev Container"), IconName::Box)
            }
            #[cfg(any(test, feature = "test-support"))]
            RemoteConnectionOptions::Mock(_) => (
                None,
                SharedString::new_static("Mock Remote Project"),
                IconName::Server,
            ),
        };

        let nickname = nickname.unwrap_or_else(|| host.clone());

        let (indicator_color, meta) = match self.project.read(cx).remote_connection_state(cx)? {
            remote::ConnectionState::Connecting => (
                Color::Info,
                ui_text::text!("Connecting to: {host}", host = host),
            ),
            remote::ConnectionState::Connected => (
                Color::Success,
                ui_text::text!("Connected to: {host}", host = host),
            ),
            remote::ConnectionState::HeartbeatMissed => (
                Color::Warning,
                ui_text::text!(
                    "Connection attempt to {host} missed. Retrying...",
                    host = host
                ),
            ),
            remote::ConnectionState::Reconnecting => (
                Color::Warning,
                ui_text::text!("Lost connection to {host}. Reconnecting...", host = host),
            ),
            remote::ConnectionState::Disconnected => (
                Color::Error,
                ui_text::text!("Disconnected from {host}", host = host),
            ),
        };

        let icon_color = match self.project.read(cx).remote_connection_state(cx)? {
            remote::ConnectionState::Connecting => Color::Info,
            remote::ConnectionState::Connected => Color::Default,
            remote::ConnectionState::HeartbeatMissed => Color::Warning,
            remote::ConnectionState::Reconnecting => Color::Warning,
            remote::ConnectionState::Disconnected => Color::Error,
        };

        Some(
            PopoverMenu::new("remote-project-menu")
                .menu(move |window, cx| {
                    let workspace_entity = workspace.upgrade()?;
                    let fs = workspace_entity.read(cx).project().read(cx).fs().clone();
                    Some(recent_projects::RemoteServerProjects::popover(
                        fs,
                        workspace.clone(),
                        None,
                        window,
                        cx,
                    ))
                })
                .trigger_with_tooltip(
                    ButtonLike::new("remote_project")
                        .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                        .child(
                            h_flex()
                                .gap_2()
                                .max_w_32()
                                .child(
                                    IconWithIndicator::new(
                                        Icon::new(icon).size(IconSize::Small).color(icon_color),
                                        Some(Indicator::dot().color(indicator_color)),
                                    )
                                    .indicator_border_color(Some(
                                        cx.theme().colors().title_bar_background,
                                    ))
                                    .into_any_element(),
                                )
                                .child(Label::new(nickname).size(LabelSize::Small).truncate()),
                        ),
                    move |_window, cx| {
                        Tooltip::with_meta(
                            tooltip_title.clone(),
                            Some(&OpenRemote::default()),
                            meta.clone(),
                            cx,
                        )
                    },
                )
                .anchor(gpui::Anchor::TopLeft)
                .into_any_element(),
        )
    }

    pub fn render_restricted_mode(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let has_restricted_worktrees =
            TrustedWorktrees::has_restricted_worktrees(&self.project.read(cx).worktree_store(), cx);
        if !has_restricted_worktrees {
            return None;
        }

        let button = Button::new("restricted_mode_trigger", ui_text::text!("Restricted Mode"))
            .style(ButtonStyle::Tinted(TintColor::Warning))
            .label_size(LabelSize::Small)
            .color(Color::Warning)
            .start_icon(
                Icon::new(IconName::Warning)
                    .size(IconSize::Small)
                    .color(Color::Warning),
            )
            .tooltip(|_, cx| {
                Tooltip::with_meta(
                    ui_text::text!("You're in Restricted Mode"),
                    Some(&ToggleWorktreeSecurity),
                    ui_text::text!("Mark this project as trusted and unlock all features"),
                    cx,
                )
            })
            .on_click({
                cx.listener(move |this, _, window, cx| {
                    this.workspace
                        .update(cx, |workspace, cx| {
                            workspace.show_worktree_trust_security_modal(true, window, cx)
                        })
                        .log_err();
                })
            });

        if ui::utils::MACOS_SDK_26_OR_LATER {
            // Make up for Tahoe's traffic light buttons having less spacing around them
            Some(div().child(button).ml_0p5().into_any_element())
        } else {
            Some(button.into_any_element())
        }
    }

    pub fn render_project_host(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.project.read(cx).is_via_remote_server() {
            return self.render_remote_project_connection(cx);
        }

        None
    }

    fn render_project_tabs(
        &self,
        active_name: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let multi_workspace = self.multi_workspace.as_ref().and_then(|mw| mw.upgrade());
        let keys = multi_workspace
            .as_ref()
            .map(|mw| mw.read(cx).project_group_keys())
            .unwrap_or_default();
        let active_key = self.project.read(cx).project_group_key(cx);
        let Some(multi_workspace) =
            multi_workspace.filter(|_| keys.len() > 1 && keys.contains(&active_key))
        else {
            return self
                .render_project_name(active_name, window, cx)
                .into_any_element();
        };

        let colors = cx.theme().colors();
        let box_background = colors.element_background.opacity(0.5);
        let current_background = colors.text.opacity(0.12);
        let current_border = colors.border;
        let mut other_tabs_left = MAX_PROJECT_TABS - 1;
        let mut hidden_count = 0;
        let mut tabs = h_flex()
            .p_0p5()
            .mr_1()
            .gap_1()
            .rounded_md()
            .bg(box_background);
        for (index, key) in keys.into_iter().enumerate() {
            if key == active_key {
                let tab = div()
                    .rounded_sm()
                    .border_1()
                    .border_color(current_border)
                    .bg(current_background)
                    .child(self.render_project_name(active_name.clone(), window, cx));
                tabs = tabs.child(draggable_project_tab(
                    index,
                    key,
                    active_key.clone(),
                    multi_workspace.downgrade(),
                    tab,
                ));
            } else if other_tabs_left == 0 {
                hidden_count += 1;
            } else {
                other_tabs_left -= 1;
                let roots = multi_workspace.read(cx).project_group_roots(&key, cx);
                let activity = workspace::project_agent_activity(&roots, cx);
                let harvest = cx.theme().moon().accent_agent;
                let tab = render_project_tab(index, key.clone(), activity, harvest);
                tabs = tabs.child(draggable_project_tab(
                    index,
                    key,
                    active_key.clone(),
                    multi_workspace.downgrade(),
                    tab,
                ));
            }
        }
        tabs.when(hidden_count > 0, |tabs| {
            tabs.child(
                Button::new("more_projects", format!("+{hidden_count}"))
                    .label_size(LabelSize::Small)
                    .color(Color::Muted)
                    .on_click(|_, window, cx| {
                        window.dispatch_action(Box::new(moon_actions::OpenRecent::default()), cx)
                    })
                    .tooltip(|_window, cx| {
                        Tooltip::for_action(
                            ui_text::text!("More Open Projects"),
                            &moon_actions::OpenRecent::default(),
                            cx,
                        )
                    }),
            )
        })
        .into_any_element()
    }

    fn render_project_name(
        &self,
        name: Option<SharedString>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let workspace = self.workspace.clone();

        let is_project_selected = name.is_some();

        let display_name = if let Some(ref name) = name {
            util::truncate_and_trailoff(name, MAX_PROJECT_NAME_LENGTH)
        } else {
            ui_text::text!("Open Recent Project").to_string()
        };

        let focus_handle = workspace
            .upgrade()
            .map(|w| w.read(cx).focus_handle(cx))
            .unwrap_or_else(|| cx.focus_handle());

        let window_project_groups: Vec<_> = self
            .multi_workspace
            .as_ref()
            .and_then(|mw| mw.upgrade())
            .map(|mw| mw.read(cx).project_group_keys())
            .unwrap_or_default();

        PopoverMenu::new("recent-projects-menu")
            .menu(move |window, cx| {
                Some(recent_projects::RecentProjects::popover(
                    workspace.clone(),
                    window_project_groups.clone(),
                    None,
                    focus_handle.clone(),
                    window,
                    cx,
                ))
            })
            .with_handle(self.project_switcher_handle.clone())
            .trigger(
                ProjectButton::new("project_name_trigger", display_name)
                    .muted(!is_project_selected)
                    .tooltip(title_controls::project_button_tooltip),
            )
            .anchor(gpui::Anchor::TopLeft)
            .into_any_element()
    }

    fn render_worktree_and_branch(
        &self,
        repository: Entity<project::git_store::Repository>,
        linked_worktree_name: Option<SharedString>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let workspace = self.workspace.upgrade()?;

        let (branch_name, is_dirty, is_detached_head) = {
            let repo = repository.read(cx);

            let is_detached_head = repo.branch.is_none();

            let branch_name = repo
                .branch
                .as_ref()
                .map(|branch| branch.name())
                .map(|name| util::truncate_and_trailoff(name, MAX_BRANCH_NAME_LENGTH))
                .or_else(|| {
                    repo.head_commit.as_ref().map(|commit| {
                        commit
                            .sha
                            .chars()
                            .take(MAX_SHORT_SHA_LENGTH)
                            .collect::<String>()
                    })
                });

            let status = repo.status_summary();
            let tracked = status.index + status.worktree;
            let is_dirty = status.conflict > 0
                || status.untracked > 0
                || tracked.modified > 0
                || tracked.added > 0
                || tracked.deleted > 0;

            (branch_name, is_dirty, is_detached_head)
        };

        let settings = TitleBarSettings::get_global(cx);
        let effective_repository = Some(repository);

        let is_linked_worktree = linked_worktree_name.is_some();
        let worktree_label =
            linked_worktree_name.unwrap_or_else(|| ui_text::text!("Primary worktree"));

        let (creation_in_progress, is_switch) = self
            .workspace
            .upgrade()
            .map(|ws| {
                let creation = ws.read(cx).active_worktree_creation();
                (creation.label.clone(), creation.is_switch)
            })
            .unwrap_or((None, false));
        let is_creating = creation_in_progress.is_some();

        let display_label: SharedString = if let Some(ref name) = creation_in_progress {
            if is_switch {
                ui_text::text!("Loading {name}…", name = name)
            } else {
                ui_text::text!("Creating {name}…", name = name)
            }
        } else {
            worktree_label.clone()
        };

        // The primary worktree is implied: the card shows only "moon-core ⎇ main".
        let show_worktree = settings.show_worktree_name && (is_linked_worktree || is_creating);
        let worktree_button = show_worktree.then(|| {
            let project = self.project.clone();
            let workspace_handle = workspace.downgrade();
            PopoverMenu::new("worktree-picker-menu")
                .menu(move |window, cx| {
                    // When opened from the title bar, focus is on the trigger
                    // button (not a dock), so `focused_dock` is `None`. That's
                    // fine — there's no prior dock focus to restore.
                    Some(cx.new(|cx| {
                        WorktreePicker::new(project.clone(), workspace_handle.clone(), window, cx)
                    }))
                })
                .trigger_with_tooltip(
                    Button::new("worktree_picker_trigger", display_label)
                        .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                        .label_size(LabelSize::Small)
                        .color(Color::Muted)
                        .tab_index(0isize)
                        .loading(is_creating)
                        .start_icon(
                            Icon::new(IconName::GitWorktree)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        ),
                    move |_window, cx| {
                        Tooltip::with_meta(
                            ui_text::text!("Worktree"),
                            Some(&moon_actions::git::Worktree),
                            ui_text::text!(
                                "Currently In Use: {worktree}",
                                worktree = worktree_label
                            ),
                            cx,
                        )
                    },
                )
                .anchor(gpui::Anchor::TopLeft)
        });

        let branch_picker = branch_name.and_then(|branch_name| {
            settings.show_branch_name.then(|| {
                let branch_tooltip_label = branch_name.clone();
                let show_dirty = settings.show_branch_status_icon && is_dirty;

                let trigger = ButtonLike::new("project_branch_trigger")
                    .selected_style(ButtonStyle::Tinted(TintColor::Accent))
                    .tab_index(0isize)
                    .aria_label(branch_name.clone())
                    .child(branch_label(branch_name, show_dirty, cx));

                PopoverMenu::new("branch-menu")
                    .menu(move |window, cx| {
                        git_ui_core::build_branch_picker(
                            workspace.downgrade(),
                            effective_repository.clone(),
                            window,
                            cx,
                        )
                    })
                    .trigger_with_tooltip(trigger, move |_window, cx| {
                        let meta = if is_detached_head {
                            ui_text::text!("Detached HEAD: {branch}", branch = branch_tooltip_label)
                        } else {
                            ui_text::text!(
                                "Currently Checked Out: {branch}",
                                branch = branch_tooltip_label
                            )
                        };
                        Tooltip::with_meta(
                            ui_text::text!("Branch & Stash"),
                            Some(&moon_actions::git::Branch),
                            meta,
                            cx,
                        )
                    })
                    .anchor(gpui::Anchor::TopLeft)
            })
        });

        if worktree_button.is_none() && branch_picker.is_none() {
            return None;
        }

        let show_separator = worktree_button.is_some() && branch_picker.is_some();

        Some(
            h_flex()
                .gap_px()
                .children(worktree_button)
                .when(show_separator, |this| {
                    this.child(
                        Label::new("/")
                            .size(LabelSize::Small)
                            .color(Color::Muted)
                            .alpha(0.25),
                    )
                })
                .children(branch_picker)
                .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use util::{path_list::PathList, paths::PathStyle};

    #[gpui::test]
    async fn focused_file_selects_its_own_repository_or_none(cx: &mut gpui::TestAppContext) {
        use project::{FakeFs, Fs as _};

        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
        });
        let fs = FakeFs::new(cx.executor());
        for directory in ["/first/.git", "/second/nested/.git"] {
            fs.create_dir(Path::new(directory))
                .await
                .expect("create repository");
        }
        for file in ["/first/a", "/second/nested/b", "/second/c"] {
            fs.insert_file(file, Vec::new()).await;
        }
        let project = Project::test(fs, [Path::new("/first"), Path::new("/second")], cx).await;
        project
            .update(cx, |project, cx| project.git_scans_complete(cx))
            .await;
        project.read_with(cx, |project, cx| {
            for (file, expected) in [
                ("/first/a", Some("/first")),
                ("/second/nested/b", Some("/second/nested")),
                ("/second/c", None),
            ] {
                let path = project
                    .project_path_for_absolute_path(Path::new(file), cx)
                    .expect("fixture path");
                let (worktree, repository) =
                    TitleBar::project_context(project, Some(&path), cx).expect("active worktree");
                assert_eq!(worktree.read(cx).id(), path.worktree_id);
                assert_eq!(
                    repository.map(|repo| repo.read(cx).work_directory_abs_path.to_path_buf()),
                    expected.map(std::path::PathBuf::from),
                    "{file}"
                );
            }
        });
    }

    #[test]
    fn dropped_tabs_stay_among_the_shown_tabs() {
        let keys = ["a", "b", "c", "d", "e", "f", "g", "h"];
        // With "h" active, "f" and "g" are hidden, so dropping "a" onto "h" puts it before "f".
        assert_eq!(shown_drop_index(&keys, &"h", &"a", 7), 4);
        assert_eq!(shown_drop_index(&keys, &"h", &"a", 4), 4);
        assert_eq!(shown_drop_index(&keys, &"h", &"e", 0), 0);
        assert_eq!(shown_drop_index(&keys, &"h", &"h", 0), 0);
        assert_eq!(shown_drop_index(&keys, &"a", &"b", 5), 5);
        assert_eq!(shown_drop_index(&keys[..4], &"d", &"a", 3), 3);
    }

    #[test]
    fn project_tab_names_use_folder_names() {
        let key = |paths: &[&str]| ProjectGroupKey::new(None, PathList::new(paths));
        assert_eq!(project_group_name(&key(&["/code/moon"])), "moon");
        assert_eq!(
            project_group_name(&key(&["/code/api", "/code/web"])),
            "api, web"
        );
        assert_eq!(
            project_group_name(&key(&["/code/a-very-long-project-folder-name"])),
            "a-very-long-project-fold…"
        );
    }

    #[test]
    fn test_foreign_path_style_does_not_use_repository_identity_as_name_anchor() {
        let (common_dir, foreign_path_style) = match PathStyle::local() {
            PathStyle::Unix => (Path::new(r"C:\repos\zed"), PathStyle::Windows),
            PathStyle::Windows => (Path::new("/repos/zed"), PathStyle::Unix),
        };
        let repository_identity_path = repo_identity_path_if_local(common_dir, foreign_path_style);

        assert_eq!(
            linked_worktree_name_anchor(None, repository_identity_path, true),
            None
        );
    }

    #[test]
    fn test_local_path_style_uses_bare_repository_worktree_name() {
        let (repository_identity_path, work_directory_path) = match PathStyle::local() {
            PathStyle::Unix => (
                Path::new("/repos/zed"),
                Path::new("/worktrees/zed/plum-warbler/zed"),
            ),
            PathStyle::Windows => (
                Path::new(r"C:\repos\zed"),
                Path::new(r"C:\worktrees\zed\plum-warbler\zed"),
            ),
        };

        let repository_identity_path =
            repo_identity_path_if_local(repository_identity_path, PathStyle::local());
        let name_anchor_path = linked_worktree_name_anchor(None, repository_identity_path, true);

        assert_eq!(
            name_anchor_path.and_then(|name_anchor_path| {
                linked_worktree_short_name(
                    name_anchor_path,
                    work_directory_path,
                    PathStyle::local(),
                )
            }),
            Some("plum-warbler".into())
        );
    }

    #[gpui::test]
    async fn title_bar_mounts_centered_moon_bar_trigger_and_supports_custom_override(
        cx: &mut gpui::TestAppContext,
    ) {
        use project::FakeFs;
        use std::{cell::RefCell, rc::Rc};

        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            platform_title_bar::PlatformTitleBar::init(cx);
        });

        let fs = FakeFs::new(cx.executor());
        let project = Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        let title_bar = workspace.update_in(cx, |workspace, window, cx| {
            window.set_rem_size(px(16.0));
            #[cfg(target_os = "macos")]
            assert_eq!(platform_title_bar_height(window), px(40.0));
            cx.new(|cx| TitleBar::new("title-bar-test", workspace, None, window, cx))
        });

        struct CustomMoonBarTrigger;
        impl Render for CustomMoonBarTrigger {
            fn render(
                &mut self,
                _window: &mut Window,
                _cx: &mut Context<Self>,
            ) -> impl IntoElement {
                div().id("custom-moon-bar-trigger").size_full()
            }
        }

        let built = Rc::new(RefCell::new(0usize));
        let subscription = cx.update(|_, cx| {
            let built = built.clone();
            workspace::moon_frame::register_moon_bar_trigger(cx, move |_, cx| {
                *built.borrow_mut() += 1;
                cx.new(|_| CustomMoonBarTrigger).into()
            })
        });

        title_bar.update_in(cx, |title_bar, window, cx| {
            let _ = title_bar.render_moon_bar_trigger(px(520.0), window, cx);
            let _ = title_bar.render_moon_bar_trigger(px(520.0), window, cx);
            assert!(title_bar.moon_bar_trigger_view.is_some());
        });
        assert_eq!(*built.borrow(), 1);

        drop(subscription);
        cx.update(|_, cx| workspace::moon_frame::notify_moon_bar_trigger_changed(cx));
        cx.run_until_parked();

        title_bar.update_in(cx, |title_bar, window, cx| {
            let _ = title_bar.render_moon_bar_trigger(px(520.0), window, cx);
            assert!(title_bar.moon_bar_trigger_view.is_none());
        });
    }

    struct TestMoonBarTrigger;
    impl Render for TestMoonBarTrigger {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().debug_selector(|| "test-moon-bar".into())
        }
    }

    async fn window_with_title_bar<'a>(
        project_directory: &str,
        cx: &'a mut gpui::TestAppContext,
    ) -> (Entity<Workspace>, &'a mut gpui::VisualTestContext) {
        use project::{FakeFs, Fs as _};

        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            cx.set_global(db::AppDatabase::test_new());
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            init(cx);
        });
        let fs = FakeFs::new(cx.executor());
        fs.create_dir(Path::new(project_directory))
            .await
            .expect("create the project directory");
        let project = Project::test(fs, [Path::new(project_directory)], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        cx.update(|_, cx| {
            workspace::moon_frame::register_moon_bar_trigger(cx, |_, cx| {
                cx.new(|_| TestMoonBarTrigger).into()
            })
            .detach();
        });
        cx.run_until_parked();
        (workspace, cx)
    }

    fn studio_layer(
        status: Option<(&'static str, bool)>,
        clicks: Rc<std::cell::Cell<usize>>,
    ) -> CenterLayerSpec {
        CenterLayerSpec {
            id: "studio".into(),
            label: "Studio".into(),
            order: 0,
            build: Rc::new(|_, _, cx| cx.new(|_| TestMoonBarTrigger).into()),
            status: status.map(|(text, needs_person)| {
                Rc::new(move |_: &WeakEntity<Workspace>, _: &App| {
                    let clicks = clicks.clone();
                    Some(LayerStatus {
                        text: text.into(),
                        needs_person,
                        on_click: Rc::new(move |_, _| clicks.set(clicks.get() + 1)),
                    })
                }) as _
            }),
        }
    }

    fn show_working_orbit(
        workspace: &Entity<Workspace>,
        detail: &'static str,
        cx: &mut gpui::VisualTestContext,
    ) {
        let title_bar = workspace
            .read_with(cx, |workspace, _| workspace.titlebar_item())
            .and_then(|item| item.downcast::<TitleBar>().ok())
            .expect("title bar");
        title_bar.update(cx, |title_bar, cx| {
            title_bar.agent_status_for_test = Some(AgentStatus::Working {
                provider: "Claude Code".into(),
                detail: Some(detail.into()),
            });
            cx.notify();
        });
        cx.run_until_parked();
    }

    fn resize(width: f32, cx: &mut gpui::VisualTestContext) {
        cx.simulate_resize(gpui::size(px(width), px(700.0)));
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn fr_bar_02_statuses_stay_clear_of_the_moon_bar(cx: &mut gpui::TestAppContext) {
        let short = "1 needs you";
        let long = "12 working · 34 need you, and a good deal more than that";
        for (text, width) in [
            (short, 1440.0),
            (short, 1280.0),
            (short, 900.0),
            (short, 640.0),
            (long, 1280.0),
            (long, 640.0),
        ] {
            let (workspace, cx) = window_with_title_bar("/project", cx).await;
            let _registration = cx.update(|_, cx| {
                workspace::center_layer::register_center_layer(
                    cx,
                    studio_layer(Some((text, true)), Rc::default()),
                )
            });
            resize(width, cx);
            let alone = cx.debug_bounds("title-bar-layer-status-0").expect("status");
            show_working_orbit(&workspace, "editing a file with a long name", cx);

            let case = format!("{text:?} at {width}");
            let moon_bar = cx.debug_bounds("test-moon-bar").expect("moon bar");
            let status = cx.debug_bounds("title-bar-layer-status-0").expect("status");
            let orbit = cx.debug_bounds("title-bar-agent-status").expect("orbit");
            assert!(moon_bar.right() <= status.left(), "{case}: {status:?}");
            assert!(status.right() <= orbit.left(), "{case}: {orbit:?}");
            assert!(orbit.right() <= px(width), "{case}: {orbit:?}");
            assert!(orbit.size.width >= AGENT_STATUS_MIN_WIDTH, "{case}");
            // The layer's status is cut only once Orbit's has nothing left to give.
            if status.size.width < alone.size.width {
                assert_eq!(orbit.size.width, AGENT_STATUS_MIN_WIDTH, "{case}");
            }
            if text == short && width >= 900.0 {
                assert_eq!(status.size.width, alone.size.width, "{case}");
            }
        }
    }

    fn click(selector: &'static str, cx: &mut gpui::VisualTestContext) {
        let bounds = cx.debug_bounds(selector).expect(selector);
        cx.simulate_click(bounds.center(), gpui::Modifiers::none());
        cx.run_until_parked();
    }

    #[gpui::test]
    async fn fr_bar_01_title_bar_is_unchanged_without_a_center_layer(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, cx) = window_with_title_bar("/project", cx).await;
        let moon_bar = cx.debug_bounds("test-moon-bar").expect("moon bar trigger");
        assert!(cx.debug_bounds("title-bar-layer-0").is_none());
        assert!(cx.debug_bounds("title-bar-layer-status-0").is_none());

        let registration = cx.update(|_, cx| {
            workspace::center_layer::register_center_layer(cx, studio_layer(None, Rc::default()))
        });
        cx.run_until_parked();
        assert!(cx.debug_bounds("title-bar-layer-0").is_some());
        assert!(cx.debug_bounds("title-bar-layer-1").is_some());
        assert!(cx.debug_bounds("title-bar-layer-status-0").is_none());
        assert_eq!(cx.debug_bounds("test-moon-bar"), Some(moon_bar));

        drop(registration);
        cx.update(|_, cx| workspace::center_layer::notify_center_layers_changed(cx));
        cx.run_until_parked();
        assert!(cx.debug_bounds("title-bar-layer-0").is_none());
        assert_eq!(cx.debug_bounds("test-moon-bar"), Some(moon_bar));
    }

    #[gpui::test]
    async fn fr_bar_01_ac1_title_bar_switch_keeps_the_focus(cx: &mut gpui::TestAppContext) {
        use workspace::dock::{DockPosition, test::TestPanel};

        let (workspace, cx) = window_with_title_bar("/project", cx).await;
        // A panel, not the editor: nothing but the remembered focus leads back to it.
        let panel = workspace.update_in(cx, |workspace, window, cx| {
            let panel = cx.new(|cx| TestPanel::new(DockPosition::Left, 100, cx));
            workspace.add_panel(panel.clone(), window, cx);
            workspace.toggle_panel_focus::<TestPanel>(window, cx);
            panel
        });
        let _registration = cx.update(|_, cx| {
            workspace::center_layer::register_center_layer(cx, studio_layer(None, Rc::default()))
        });
        cx.run_until_parked();
        let panel_focus = panel.read_with(cx, |panel, cx| panel.focus_handle(cx));
        assert!(cx.update(|window, _| panel_focus.is_focused(window)));

        click("title-bar-layer-0", cx);
        assert!(cx.update(|window, _| panel_focus.is_focused(window)));

        click("title-bar-layer-1", cx);
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.shown_center_layer().map(|id| id.as_ref()),
                Some("studio")
            )
        });

        click("title-bar-layer-0", cx);
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(workspace.shown_center_layer(), None)
        });
        assert!(cx.update(|window, _| panel_focus.is_focused(window)));
    }

    #[gpui::test]
    async fn fr_bar_01_switch_stays_clear_of_the_moon_bar_when_space_is_short(
        cx: &mut gpui::TestAppContext,
    ) {
        let (_, cx) = window_with_title_bar("/a-project-with-a-very-long-directory-name", cx).await;
        let _registration = cx.update(|_, cx| {
            workspace::center_layer::register_center_layer(cx, studio_layer(None, Rc::default()))
        });
        cx.simulate_resize(gpui::size(px(1000.0), px(700.0)));
        cx.run_until_parked();

        let switch = cx.debug_bounds("title-bar-layer-1").expect("switch");
        let moon_bar = cx.debug_bounds("test-moon-bar").expect("moon bar trigger");
        assert!(switch.size.width > px(0.0));
        assert!(
            switch.right() <= moon_bar.left(),
            "{switch:?} overlaps {moon_bar:?}"
        );
    }

    #[gpui::test]
    async fn fr_bar_02_ac3_layer_status_shows_in_code_and_opens_the_layer(
        cx: &mut gpui::TestAppContext,
    ) {
        let (workspace, cx) = window_with_title_bar("/project", cx).await;
        let clicks = Rc::new(std::cell::Cell::new(0));
        let _registration = cx.update(|_, cx| {
            workspace::center_layer::register_center_layer(
                cx,
                studio_layer(Some(("1 needs you", true)), clicks.clone()),
            )
        });
        cx.run_until_parked();

        click("title-bar-layer-status-0", cx);
        assert_eq!(clicks.get(), 1);
        workspace.read_with(cx, |workspace, _| {
            assert_eq!(
                workspace.shown_center_layer().map(|id| id.as_ref()),
                Some("studio")
            )
        });
        assert!(cx.debug_bounds("title-bar-layer-status-0").is_some());

        // Orbit's own handler shows Code, so the pill asks for it as it does there.
        let orbit_asked = Rc::new(std::cell::Cell::new(0));
        cx.update(|_, cx| {
            let orbit_asked = orbit_asked.clone();
            cx.on_action(move |_: &moon_actions::agent::ToggleOrbit, _| {
                orbit_asked.set(orbit_asked.get() + 1)
            });
        });
        show_working_orbit(&workspace, "editing", cx);
        click("title-bar-agent-status", cx);
        assert_eq!(orbit_asked.get(), 1);
    }

    #[gpui::test]
    async fn fr_bar_02_layer_status_is_asked_for_the_title_bars_own_workspace(
        cx: &mut gpui::TestAppContext,
    ) {
        let (first, cx) = window_with_title_bar("/project", cx).await;
        let project = first.read_with(cx, |workspace, _| workspace.project().clone());
        let (second, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project, window, cx));
        let asked = Rc::new(std::cell::RefCell::new(Vec::new()));
        let mut spec = studio_layer(None, Rc::default());
        spec.status = Some(Rc::new({
            let asked = asked.clone();
            move |workspace: &WeakEntity<Workspace>, _: &App| {
                asked.borrow_mut().push(workspace.entity_id());
                None
            }
        }));
        let _registration =
            cx.update(|_, cx| workspace::center_layer::register_center_layer(cx, spec));
        cx.run_until_parked();

        for workspace in [first, second] {
            let title_bar = workspace
                .read_with(cx, |workspace, _| workspace.titlebar_item())
                .and_then(|item| item.downcast::<TitleBar>().ok())
                .expect("title bar");
            title_bar.update(cx, |title_bar, cx| {
                let layers = workspace::center_layer::center_layers(cx);
                asked.borrow_mut().clear();
                title_bar.render_layer_statuses(&layers, cx);
                assert_eq!(*asked.borrow(), [workspace.entity_id()]);
            });
        }
    }
}
