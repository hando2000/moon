use crate::{
    NewFile, Open, OpenMode, PathList, RecentWorkspace, SerializedWorkspaceLocation, Workspace,
    WorkspaceSettings,
    item::{Item, ItemEvent},
    persistence::WorkspaceDb,
};
use git::Clone as GitClone;
use gpui::WeakEntity;
use gpui::{
    Action, App, BoxShadow, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    Global, InteractiveElement, ParentElement, Render, Styled, Task, TaskExt, Window, actions, img,
    point,
};
use menu::{SelectNext, SelectPrevious};

use moon_actions::{
    Extensions, OpenKeymap, OpenSettings, OpenSettingsAtTarget, OpenSettingsPage, command_palette,
};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use settings::{DefaultOpenBehavior, Settings};
use std::path::{Path, PathBuf};
use ui::{
    ButtonLike, Divider, DividerColor, KeyBinding, StatusPill, StatusTone, Tooltip, prelude::*,
};
use util::ResultExt;

#[derive(Default, Clone, Copy)]
pub struct WelcomeFeatures {
    pub git: bool,
    pub extensions: bool,
    pub agents: bool,
}

impl Global for WelcomeFeatures {}

pub struct WelcomeAgents(pub fn(&App) -> AnyElement);
impl Global for WelcomeAgents {}
pub struct WelcomeProfile(pub &'static str, pub &'static [&'static str]);
impl Global for WelcomeProfile {}
pub struct WelcomeProfileSwitcher(pub fn(&str, &mut Window, &mut App));
impl Global for WelcomeProfileSwitcher {}

#[derive(PartialEq, Clone, Debug, Deserialize, Serialize, JsonSchema, Action)]
#[action(namespace = welcome)]
#[serde(transparent)]
pub struct OpenRecentProject {
    pub index: usize,
}

actions!(
    moon,
    [
        /// Show the Moon welcome screen
        ShowWelcome,
        ConfigureEditor
    ]
);

#[derive(IntoElement)]
struct SectionHeader {
    title: SharedString,
}

impl SectionHeader {
    fn new(title: impl Into<SharedString>) -> Self {
        Self {
            title: title.into(),
        }
    }
}

impl RenderOnce for SectionHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        h_flex()
            .px_1()
            .mb_2()
            .gap_2()
            .child(
                Label::new(self.title.to_ascii_uppercase())
                    .buffer_font(cx)
                    .color(Color::Muted)
                    .size(LabelSize::XSmall),
            )
            .child(Divider::horizontal().color(DividerColor::BorderVariant))
    }
}

#[derive(IntoElement)]
struct SectionButton {
    label: SharedString,
    icon: IconName,
    action: Box<dyn Action>,
    tab_index: usize,
    tooltip: Option<SharedString>,
    focus_handle: FocusHandle,
}

impl SectionButton {
    fn new(
        label: impl Into<SharedString>,
        icon: IconName,
        action: &dyn Action,
        tab_index: usize,
        focus_handle: FocusHandle,
    ) -> Self {
        Self {
            label: label.into(),
            icon,
            action: action.boxed_clone(),
            tab_index,
            tooltip: None,
            focus_handle,
        }
    }
}

impl RenderOnce for SectionButton {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let id = format!("onb-button-{}-{}", self.label, self.tab_index);
        let action_ref: &dyn Action = &*self.action;

        ButtonLike::new(id)
            .tab_index(self.tab_index as isize)
            .full_width()
            .when_some(self.tooltip, |button, text| {
                button.tooltip(Tooltip::text(text))
            })
            .size(ButtonSize::Medium)
            .child(
                h_flex()
                    .w_full()
                    .justify_between()
                    .child(
                        h_flex()
                            .min_w_0()
                            .gap_2()
                            .child(
                                Icon::new(self.icon)
                                    .color(Color::Muted)
                                    .size(IconSize::Small),
                            )
                            .child(Label::new(self.label).truncate_start()),
                    )
                    .child(
                        KeyBinding::for_action_in(action_ref, &self.focus_handle, cx)
                            .size(rems_from_px(12_f32)),
                    ),
            )
            .on_click(move |_, window, cx| {
                self.focus_handle.dispatch_action(&*self.action, window, cx)
            })
    }
}

enum SectionVisibility {
    Always,
    Git,
    Extensions,
}

impl SectionVisibility {
    fn is_visible(&self, features: WelcomeFeatures) -> bool {
        match self {
            SectionVisibility::Always => true,
            SectionVisibility::Git => features.git,
            SectionVisibility::Extensions => features.extensions,
        }
    }
}

struct SectionEntry {
    icon: IconName,
    title: &'static str,
    action: &'static dyn Action,
    visibility_guard: SectionVisibility,
}

impl SectionEntry {
    fn render(
        &self,
        button_index: usize,
        focus: &FocusHandle,
        features: WelcomeFeatures,
    ) -> Option<impl IntoElement> {
        self.visibility_guard.is_visible(features).then(|| {
            SectionButton::new(
                ui_text::SharedString::new_static(self.title),
                self.icon,
                self.action,
                button_index,
                focus.clone(),
            )
        })
    }
}

const CONTENT: (Section<4>, Section<3>) = (
    Section {
        title: "Get Started",
        entries: [
            SectionEntry {
                icon: IconName::FolderOpen,
                title: "Open Folder",
                action: &Open::DEFAULT,
                visibility_guard: SectionVisibility::Always,
            },
            SectionEntry {
                icon: IconName::Plus,
                title: "New File",
                action: &NewFile,
                visibility_guard: SectionVisibility::Always,
            },
            SectionEntry {
                icon: IconName::CloudDownload,
                title: "Clone Repository",
                action: &GitClone,
                visibility_guard: SectionVisibility::Git,
            },
            SectionEntry {
                icon: IconName::ListCollapse,
                title: "Open Command Palette",
                action: &command_palette::Toggle,
                visibility_guard: SectionVisibility::Always,
            },
        ],
    },
    Section {
        title: "Configure",
        entries: [
            SectionEntry {
                icon: IconName::Settings,
                title: "Open Settings",
                action: &OpenSettings,
                visibility_guard: SectionVisibility::Always,
            },
            SectionEntry {
                icon: IconName::Keyboard,
                title: "Customize Keymaps",
                action: &OpenKeymap,
                visibility_guard: SectionVisibility::Always,
            },
            SectionEntry {
                icon: IconName::Blocks,
                title: "Explore Extensions",
                action: &Extensions {
                    category_filter: None,
                    id: None,
                },
                visibility_guard: SectionVisibility::Extensions,
            },
        ],
    },
);

struct Section<const COLS: usize> {
    title: &'static str,
    entries: [SectionEntry; COLS],
}

impl<const COLS: usize> Section<COLS> {
    fn render(
        self,
        index_offset: usize,
        focus: &FocusHandle,
        features: WelcomeFeatures,
    ) -> impl IntoElement {
        v_flex()
            .min_w_full()
            .child(SectionHeader::new(ui_text::SharedString::new_static(
                self.title,
            )))
            .children(
                self.entries
                    .iter()
                    .enumerate()
                    .filter_map(|(index, entry)| {
                        entry.render(index_offset + index, focus, features)
                    }),
            )
    }
}

struct RecentWorkspaceEntry {
    workspace: RecentWorkspace,
    is_missing: bool,
    git_branch: Option<String>,
}

pub struct WelcomePage {
    workspace: WeakEntity<Workspace>,
    focus_handle: FocusHandle,
    recent_workspaces: Option<Vec<RecentWorkspaceEntry>>,
}

impl WelcomePage {
    pub fn new(
        workspace: WeakEntity<Workspace>,
        fallback_to_recent_projects: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus_handle = cx.focus_handle();
        cx.on_focus(&focus_handle, window, |_, _, cx| cx.notify())
            .detach();

        let initial_recent_workspaces = if fallback_to_recent_projects {
            let db = WorkspaceDb::global(cx);
            cx.spawn_in(window, {
                let workspace = workspace.clone();
                async move |this: WeakEntity<Self>, cx| {
                    // Read lazily: the constructor is called while the workspace is being updated.
                    let Ok(fs) =
                        workspace.read_with(cx, |workspace, _| workspace.app_state().fs.clone())
                    else {
                        return;
                    };
                    let workspaces = db
                        .recent_project_workspaces_including_missing(fs.as_ref())
                        .await
                        .log_err()
                        .unwrap_or_default();

                    let entries =
                        futures::future::join_all(workspaces.into_iter().enumerate().map(
                            |(index, workspace)| {
                                let fs = fs.clone();
                                async move {
                                    let (is_missing, git_branch) = if index < 5
                                        && matches!(
                                            workspace.location,
                                            SerializedWorkspaceLocation::Local
                                        ) {
                                        probe_local_workspace(fs.as_ref(), workspace.paths.paths())
                                            .await
                                    } else {
                                        (false, None)
                                    };
                                    RecentWorkspaceEntry {
                                        workspace,
                                        is_missing,
                                        git_branch,
                                    }
                                }
                            },
                        ))
                        .await;

                    if this
                        .update(cx, |this, cx| {
                            this.recent_workspaces = Some(entries);
                            cx.notify();
                        })
                        .is_err()
                    {
                        return;
                    }
                }
            })
            .detach();
            None
        } else {
            Some(Vec::new())
        };

        WelcomePage {
            workspace,
            focus_handle,
            recent_workspaces: initial_recent_workspaces,
        }
    }

    fn select_next(&mut self, _: &SelectNext, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_next(cx);
        cx.notify();
    }

    fn select_previous(&mut self, _: &SelectPrevious, window: &mut Window, cx: &mut Context<Self>) {
        window.focus_prev(cx);
        cx.notify();
    }

    fn open_recent_project(
        &mut self,
        action: &OpenRecentProject,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(recent_workspaces) = &self.recent_workspaces {
            if let Some(entry) = recent_workspaces.get(action.index) {
                let workspace = &entry.workspace;
                let is_local = matches!(workspace.location, SerializedWorkspaceLocation::Local);

                if is_local {
                    let paths = workspace.paths.paths().to_vec();
                    let open_mode = match WorkspaceSettings::get_global(cx).default_open_behavior {
                        DefaultOpenBehavior::ExistingWindow => OpenMode::Activate,
                        DefaultOpenBehavior::NewWindow => OpenMode::NewWindow,
                    };
                    let Some(workspace) = self.workspace.upgrade() else {
                        return;
                    };
                    let fs = workspace.read(cx).app_state().fs.clone();
                    cx.spawn_in(window, async move |_, cx| {
                        for path in &paths {
                            let detail = match fs.metadata(path).await {
                                Ok(Some(_)) => continue,
                                Ok(None) => ui_text::text!(
                                    "{path} is no longer available. Choose another folder.",
                                    path = path.display().to_string()
                                ),
                                Err(error) => ui_text::text!(
                                    "Could not access {path}. {error}",
                                    path = path.display().to_string(),
                                    error = error.to_string()
                                ),
                            };
                            match cx.update(|window, cx| {
                                window.prompt(
                                    gpui::PromptLevel::Warning,
                                    &ui_text::text!("Cannot open recent project"),
                                    Some(&detail),
                                    &[
                                        gpui::PromptButton::new(ui_text::text!("Open Folder")),
                                        gpui::PromptButton::cancel(ui_text::text!("Cancel")),
                                    ],
                                    cx,
                                )
                            }) {
                                Ok(answer) => {
                                    if matches!(answer.await, Ok(0)) {
                                        cx.update(|window, cx| {
                                            window.dispatch_action(Open::DEFAULT.boxed_clone(), cx)
                                        })
                                        .log_err();
                                    }
                                }
                                Err(error) => {
                                    log::error!("Could not show recent project error: {error:#}");
                                }
                            }
                            return;
                        }
                        workspace
                            .update_in(cx, |workspace, window, cx| {
                                workspace
                                    .open_workspace_for_paths(open_mode, paths, window, cx)
                                    .detach_and_log_err(cx);
                            })
                            .log_err();
                    })
                    .detach();
                } else {
                    use moon_actions::OpenRecent;
                    window.dispatch_action(OpenRecent::default().boxed_clone(), cx);
                }
            }
        }
    }

    fn render_recent_project_section(
        &self,
        recent_projects: Vec<impl IntoElement>,
    ) -> impl IntoElement {
        v_flex()
            .w_full()
            .child(SectionHeader::new(ui_text::text!("Recent")))
            .child(v_flex().w_full().gap_2().children(recent_projects))
    }

    fn render_recent_project(
        &self,
        project_index: usize,
        tab_index: usize,
        entry: &RecentWorkspaceEntry,
        cx: &App,
    ) -> impl IntoElement {
        let colors = cx.theme().colors();
        let workspace = &entry.workspace;
        let name = project_name(&workspace.paths);
        let full_path = project_display_name(&workspace.paths);
        let shortened_paths = shorten_home_paths(&workspace.paths);

        let (icon, subtitle, tooltip_text) = match &workspace.location {
            SerializedWorkspaceLocation::Local => (
                IconName::Folder,
                if shortened_paths.is_empty() {
                    name.clone()
                } else {
                    shortened_paths
                },
                full_path,
            ),
            SerializedWorkspaceLocation::Remote(connection) => (
                IconName::Server,
                if shortened_paths.is_empty() {
                    connection.display_name()
                } else {
                    format!("{} · {}", connection.display_name(), shortened_paths)
                },
                if full_path.is_empty() {
                    connection.display_name()
                } else {
                    format!("{} · {}", connection.display_name(), full_path)
                },
            ),
        };

        let right_status = if entry.is_missing {
            Some(
                StatusPill::new(ui_text::text!("Missing"))
                    .tone(StatusTone::Warning)
                    .into_any_element(),
            )
        } else {
            entry.git_branch.as_ref().map(|branch| {
                h_flex()
                    .flex_none()
                    .max_w(px(160.))
                    .gap_1()
                    .items_center()
                    .child(
                        Icon::new(IconName::GitBranch)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(
                        Label::new(branch.clone())
                            .buffer_font(cx)
                            .size(LabelSize::XSmall)
                            .color(Color::Muted)
                            .truncate(),
                    )
                    .into_any_element()
            })
        };

        let focus_handle = self.focus_handle.clone();
        let focus_ring = BoxShadow {
            color: colors.border_focused,
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(2.),
            inset: false,
        };

        h_flex()
            .id(("welcome-recent-project", project_index))
            .tab_index(tab_index as isize)
            .w_full()
            .justify_between()
            .items_center()
            .gap_3()
            .px_3()
            .py_2()
            .rounded_lg()
            .border_1()
            .border_color(colors.border_variant)
            .bg(colors.elevated_surface_background)
            .cursor_pointer()
            .hover(|style| style.bg(colors.element_hover).border_color(colors.border))
            .active(|style| {
                style
                    .bg(colors.element_active)
                    .border_color(colors.border_selected)
            })
            .focus_visible(move |style| style.shadow(vec![focus_ring]))
            .tooltip(Tooltip::text(tooltip_text))
            .on_click(move |_, window, cx| {
                focus_handle.dispatch_action(
                    &OpenRecentProject {
                        index: project_index,
                    },
                    window,
                    cx,
                )
            })
            .child(
                h_flex()
                    .min_w_0()
                    .flex_1()
                    .items_center()
                    .gap_2()
                    .child(Icon::new(icon).size(IconSize::Small).color(Color::Muted))
                    .child(
                        v_flex()
                            .min_w_0()
                            .flex_1()
                            .child(Label::new(name).weight(FontWeight::SEMIBOLD).truncate())
                            .child(
                                Label::new(subtitle)
                                    .size(LabelSize::Small)
                                    .color(Color::Muted)
                                    .truncate_start(),
                            ),
                    ),
            )
            .when_some(right_status, |row, status| row.child(status))
    }
}

impl Render for WelcomePage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let features = cx
            .try_global::<WelcomeFeatures>()
            .copied()
            .unwrap_or_default();

        let recent_projects = self
            .recent_workspaces
            .as_ref()
            .into_iter()
            .flatten()
            .take(5)
            .enumerate()
            .map(|(index, entry)| self.render_recent_project(index, index + 3, entry, cx))
            .collect::<Vec<_>>();

        let colors = cx.theme().colors();
        let focus_ring = BoxShadow {
            color: colors.border_focused,
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(2.),
            inset: false,
        };
        let card = || {
            v_flex()
                .min_w_0()
                .p_5()
                .gap_3()
                .rounded_xl()
                .border_1()
                .border_color(colors.border_variant)
                .bg(colors.panel_background)
        };
        let action = |id: &'static str,
                      label: SharedString,
                      action: Box<dyn Action>,
                      style: ButtonStyle,
                      index: isize| {
            let focus = self.focus_handle.clone();
            Button::new(id, label)
                .tab_index(index)
                .style(style)
                .on_click(move |_, window, cx| focus.dispatch_action(&*action, window, cx))
        };
        let wide = window.viewport_size().width >= px(880.);
        let profile = cx
            .try_global::<WelcomeProfile>()
            .map_or("standard", |profile| profile.0);

        let left = card()
            .when(wide, |el| el.flex_1())
            .when(!wide, |el| el.w_full())
            .child(Headline::new(ui_text::text!("1 · Open a project")))
            .child(
                h_flex()
                    .gap_2()
                    .flex_wrap()
                    .child(action(
                        "welcome-open",
                        ui_text::text!("Open folder"),
                        Open::DEFAULT.boxed_clone(),
                        ButtonStyle::Primary,
                        0,
                    ))
                    .when(features.git, |row| {
                        row.child(action(
                            "welcome-clone",
                            ui_text::text!("Clone repository"),
                            GitClone.boxed_clone(),
                            ButtonStyle::Filled,
                            1,
                        ))
                    })
                    .child(action(
                        "welcome-remote",
                        ui_text::text!("Connect to remote…"),
                        moon_actions::OpenRemote::default().boxed_clone(),
                        ButtonStyle::Filled,
                        2,
                    )),
            )
            .when(!recent_projects.is_empty(), |el| {
                el.child(self.render_recent_project_section(recent_projects))
            })
            .when(
                self.recent_workspaces.as_ref().is_some_and(Vec::is_empty),
                |el| {
                    el.child(
                        v_flex()
                            .w_full()
                            .p_4()
                            .gap_3()
                            .rounded_lg()
                            .border_1()
                            .border_color(colors.border_variant)
                            .bg(colors.elevated_surface_background)
                            .child(
                                Label::new(ui_text::text!("Recent projects will appear here."))
                                    .color(Color::Muted),
                            )
                            .child(
                                h_flex()
                                    .flex_wrap()
                                    .gap_2()
                                    .child(action(
                                        "welcome-new-file",
                                        ui_text::text!("New file"),
                                        NewFile.boxed_clone(),
                                        ButtonStyle::Filled,
                                        3,
                                    ))
                                    .child(action(
                                        "welcome-command-palette",
                                        ui_text::text!("Command palette"),
                                        command_palette::Toggle.boxed_clone(),
                                        ButtonStyle::Outlined,
                                        4,
                                    )),
                            ),
                    )
                },
            );

        let right = card()
            .when(wide, |el| el.flex_1())
            .when(!wide, |el| el.w_full())
            .when(features.agents, |el| {
                let focus = self.focus_handle.clone();
                el.child(Headline::new(ui_text::text!("2 · Connect your agents")))
                    .when_some(cx.try_global::<WelcomeAgents>(), |el, providers| {
                        el.child((providers.0)(cx))
                    })
                    .child(
                        h_flex().pt_1().child(
                            Button::new("welcome-agents", ui_text::text!("Agent settings"))
                                .tab_index(14_isize)
                                .style(ButtonStyle::Transparent)
                                .color(Color::Accent)
                                .label_size(LabelSize::Small)
                                .end_icon(
                                    Icon::new(IconName::ArrowRight)
                                        .size(IconSize::XSmall)
                                        .color(Color::Accent),
                                )
                                .on_click(move |_, window, cx| {
                                    focus.dispatch_action(
                                        &OpenSettingsPage {
                                            page: "Agent Chat".into(),
                                            target: Some(OpenSettingsAtTarget::User),
                                        },
                                        window,
                                        cx,
                                    )
                                }),
                        ),
                    )
            })
            .when(!features.agents, |el| {
                el.child(CONTENT.1.render(14, &self.focus_handle, features))
            });

        let subtitle = if features.agents {
            ui_text::text!("An editor where you write code and your agents work beside you.")
        } else {
            ui_text::text!("Open a project or start with a new file.")
        };
        let heading = h_flex()
            .gap_3()
            .items_center()
            .child(
                img("images/moon_icon.png")
                    .size(px(48.))
                    .rounded_lg()
                    .flex_none(),
            )
            .child(
                v_flex()
                    .min_w_0()
                    .child(
                        Headline::new(ui_text::text!("Welcome to Moon")).size(HeadlineSize::Large),
                    )
                    .child(Label::new(subtitle).color(Color::Muted)),
            );

        let (profile_display_name, profile_description) = match profile {
            "minimal" => (
                "Minimal",
                ui_text::text!(
                    "Starts faster with the editor, file finder, and search only. Changing profile restarts Moon."
                ),
            ),
            "creator" => (
                "Creator",
                ui_text::text!(
                    "Everything Moon offers, plus the plugin kernel inspector. Changing profile restarts Moon."
                ),
            ),
            _ => (
                "Standard",
                ui_text::text!(
                    "Everything Moon offers. Minimal starts faster with the editor and search only. Changing profile restarts Moon."
                ),
            ),
        };

        let profiles = [
            ("standard", "Standard"),
            ("minimal", "Minimal"),
            ("creator", "Creator"),
        ];
        let profile_row = h_flex()
            .gap_1()
            .p_1()
            .flex_wrap()
            .rounded_lg()
            .border_1()
            .border_color(colors.border_variant)
            .bg(colors.elevated_surface_background)
            .children(profiles.into_iter().enumerate().map(|(index, (id, name))| {
                let active = profile == id;
                let segment_focus_ring = focus_ring.clone();
                div()
                    .id(("welcome-profile", index))
                    .tab_index(16 + index as isize)
                    .rounded_md()
                    .px_3()
                    .py_1()
                    .border_1()
                    .cursor_pointer()
                    .border_color(if active {
                        colors.border_selected
                    } else {
                        colors.border_transparent
                    })
                    .bg(if active {
                        colors.element_selected
                    } else {
                        colors.element_background
                    })
                    .when(!active, |el| {
                        el.hover(|style| {
                            style
                                .bg(colors.element_hover)
                                .border_color(colors.border_variant)
                        })
                    })
                    .focus_visible(move |style| style.shadow(vec![segment_focus_ring]))
                    .on_click(move |_, window, cx| {
                        if let Some(switcher) = cx.try_global::<WelcomeProfileSwitcher>() {
                            let switch = switcher.0;
                            switch(id, window, cx);
                        }
                    })
                    .child(
                        Label::new(if active {
                            format!("✓ {name}")
                        } else {
                            name.to_string()
                        })
                        .size(LabelSize::Small)
                        .when(active, |label| label.weight(FontWeight::MEDIUM)),
                    )
            }));

        let profile_card = card().w_full().child(
            h_flex()
                .flex_wrap()
                .justify_between()
                .items_center()
                .gap_3()
                .child(
                    v_flex()
                        .min_w_0()
                        .flex_1()
                        .gap_0p5()
                        .child(
                            Label::new(ui_text::text!(
                                "Profile: {name}",
                                name = profile_display_name
                            ))
                            .weight(FontWeight::SEMIBOLD),
                        )
                        .child(
                            Label::new(profile_description)
                                .color(Color::Muted)
                                .size(LabelSize::Small),
                        ),
                )
                .child(profile_row),
        );

        let shortcut_hint = |shortcut: &'static str, description: &'static str| {
            h_flex()
                .gap_1p5()
                .items_center()
                .child(
                    div()
                        .px_1p5()
                        .py_0p5()
                        .rounded_sm()
                        .border_1()
                        .border_color(colors.border_variant)
                        .bg(colors.element_background)
                        .child(
                            Label::new(shortcut)
                                .buffer_font(cx)
                                .size(LabelSize::XSmall)
                                .color(Color::Muted),
                        ),
                )
                .child(
                    Label::new(description)
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                )
        };

        let setup_focus = self.focus_handle.clone();
        let footer = h_flex()
            .w_full()
            .justify_between()
            .items_center()
            .gap_3()
            .flex_wrap()
            .child(
                h_flex()
                    .gap_3()
                    .flex_wrap()
                    .items_center()
                    .child(shortcut_hint("⇧⌘P", "commands"))
                    .child(shortcut_hint("⌘P", "files"))
                    .when(features.agents, |el| {
                        el.child(shortcut_hint("⌥⌘O", "agent panel"))
                    }),
            )
            .child(
                h_flex()
                    .gap_1()
                    .items_center()
                    .flex_wrap()
                    .child(
                        Label::new(ui_text::text!("Coming from Zed or VS Code?"))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    )
                    .child(
                        Button::new(
                            "welcome-setup",
                            ui_text::text!("Import keymap and settings"),
                        )
                        .tab_index(24_isize)
                        .style(ButtonStyle::Transparent)
                        .color(Color::Accent)
                        .label_size(LabelSize::Small)
                        .on_click(move |_, window, cx| {
                            setup_focus.dispatch_action(&ConfigureEditor, window, cx)
                        }),
                    ),
            );

        v_flex()
            .id("welcome-content")
            .key_context("Welcome")
            .track_focus(&self.focus_handle(cx))
            .on_action(cx.listener(Self::select_previous))
            .on_action(cx.listener(Self::select_next))
            .on_action(cx.listener(Self::open_recent_project))
            .size_full()
            .overflow_y_scroll()
            .bg(colors.editor_background)
            .items_center()
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(1060.))
                    .flex_none()
                    .p_6()
                    .gap_5()
                    .child(heading)
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .gap_4()
                            .when(!wide, |el| el.flex_col())
                            .child(left)
                            .child(right),
                    )
                    .child(profile_card)
                    .child(footer),
            )
    }
}

impl EventEmitter<ItemEvent> for WelcomePage {}

impl Focusable for WelcomePage {
    fn focus_handle(&self, _: &App) -> gpui::FocusHandle {
        self.focus_handle.clone()
    }
}

impl Item for WelcomePage {
    type Event = ItemEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        ui_text::text!("Welcome")
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(crate::item::ItemEvent)) {
        f(*event)
    }
}

impl crate::SerializableItem for WelcomePage {
    fn serialized_item_kind() -> &'static str {
        "WelcomePage"
    }

    fn cleanup(
        workspace_id: crate::WorkspaceId,
        alive_items: Vec<crate::ItemId>,
        _window: &mut Window,
        cx: &mut App,
    ) -> Task<gpui::Result<()>> {
        crate::delete_unloaded_items(
            alive_items,
            workspace_id,
            "welcome_pages",
            &persistence::WelcomePagesDb::global(cx),
            cx,
        )
    }

    fn deserialize(
        _project: Entity<project::Project>,
        workspace: gpui::WeakEntity<Workspace>,
        workspace_id: crate::WorkspaceId,
        item_id: crate::ItemId,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<gpui::Result<Entity<Self>>> {
        if persistence::WelcomePagesDb::global(cx)
            .get_welcome_page(item_id, workspace_id)
            .ok()
            .is_some_and(|is_open| is_open)
        {
            Task::ready(Ok(
                cx.new(|cx| WelcomePage::new(workspace, true, window, cx))
            ))
        } else {
            Task::ready(Err(anyhow::anyhow!("No welcome page to deserialize")))
        }
    }

    fn serialize(
        &mut self,
        workspace: &mut Workspace,
        item_id: crate::ItemId,
        _closing: bool,
        cx: &mut Context<Self>,
    ) -> Option<Task<gpui::Result<()>>> {
        let workspace_id = workspace.database_id()?;
        let db = persistence::WelcomePagesDb::global(cx);
        Some(cx.background_spawn(
            async move { db.save_welcome_page(item_id, workspace_id, true).await },
        ))
    }

    fn should_serialize(&self, event: &Self::Event) -> bool {
        event == &ItemEvent::UpdateTab
    }
}

mod persistence {
    use crate::WorkspaceDb;
    use db::{
        query,
        sqlez::{domain::Domain, thread_safe_connection::ThreadSafeConnection},
        sqlez_macros::sql,
    };

    pub struct WelcomePagesDb(ThreadSafeConnection);

    impl Domain for WelcomePagesDb {
        const NAME: &str = stringify!(WelcomePagesDb);

        const MIGRATIONS: &[&str] = (&[sql!(
                    CREATE TABLE welcome_pages (
                        workspace_id INTEGER,
                        item_id INTEGER UNIQUE,
                        is_open INTEGER DEFAULT FALSE,

                        PRIMARY KEY(workspace_id, item_id),
                        FOREIGN KEY(workspace_id) REFERENCES workspaces(workspace_id)
                        ON DELETE CASCADE
                    ) STRICT;
        )]);
    }

    db::static_connection!(WelcomePagesDb, [WorkspaceDb]);

    impl WelcomePagesDb {
        query! {
            pub async fn save_welcome_page(
                item_id: crate::ItemId,
                workspace_id: crate::WorkspaceId,
                is_open: bool
            ) -> Result<()> {
                INSERT OR REPLACE INTO welcome_pages(item_id, workspace_id, is_open)
                VALUES (?, ?, ?)
            }
        }

        query! {
            pub fn get_welcome_page(
                item_id: crate::ItemId,
                workspace_id: crate::WorkspaceId
            ) -> Result<bool> {
                SELECT is_open
                FROM welcome_pages
                WHERE item_id = ? AND workspace_id = ?
            }
        }
    }
}

fn shorten_home_path_with_home(path: &Path, home: Option<&Path>) -> String {
    let Some(home) = home.filter(|home| !home.as_os_str().is_empty()) else {
        return path.display().to_string();
    };
    match path.strip_prefix(home) {
        Ok(relative) if relative.as_os_str().is_empty() => "~".to_string(),
        Ok(relative) => PathBuf::from("~").join(relative).display().to_string(),
        Err(_) => path.display().to_string(),
    }
}

fn shorten_home_path(path: &Path) -> String {
    let home = std::env::var_os("HOME")
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
        .or_else(dirs::home_dir);
    shorten_home_path_with_home(path, home.as_deref())
}

fn shorten_home_paths(paths: &PathList) -> String {
    paths
        .paths()
        .iter()
        .map(|path| shorten_home_path(path))
        .collect::<Vec<_>>()
        .join(", ")
}

fn parse_git_head_branch(content: &str) -> Option<String> {
    let trimmed = content.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(reference) = trimmed.strip_prefix("ref:") {
        let reference = reference.trim();
        let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
        return (!branch.is_empty()).then(|| branch.to_string());
    }
    if trimmed.len() >= 7
        && trimmed
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return Some(trimmed[..7].to_string());
    }
    None
}

async fn probe_local_workspace(fs: &dyn fs::Fs, paths: &[PathBuf]) -> (bool, Option<String>) {
    for path in paths {
        if !matches!(fs.metadata(path).await, Ok(Some(_))) {
            return (true, None);
        }
    }
    let Some(first_path) = paths.first() else {
        return (false, None);
    };
    let head_path = first_path.join(".git").join("HEAD");
    let git_branch = match fs.load(&head_path).await {
        Ok(contents) => parse_git_head_branch(&contents),
        Err(_) => None,
    };
    (false, git_branch)
}

fn project_display_name(paths: &PathList) -> String {
    let path_names = paths
        .paths()
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    if path_names.is_empty() {
        project_name(paths)
    } else {
        path_names
    }
}

fn project_name(paths: &PathList) -> String {
    let joined = paths
        .paths()
        .iter()
        .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
        .collect::<Vec<_>>()
        .join(", ");
    if joined.is_empty() {
        ui_text::text!("Untitled").to_string()
    } else {
        joined
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimal_welcome_offers_local_actions_only() {
        let features = WelcomeFeatures::default();
        let (start, configure) = CONTENT;
        let labels = start
            .entries
            .iter()
            .chain(&configure.entries)
            .filter(|entry| entry.visibility_guard.is_visible(features))
            .map(|entry| entry.title)
            .collect::<Vec<_>>();
        assert_eq!(
            labels,
            [
                "Open Folder",
                "New File",
                "Open Command Palette",
                "Open Settings",
                "Customize Keymaps"
            ]
        );
        assert!(!features.agents);
    }

    #[test]
    fn recent_projects_with_same_name_show_distinct_paths() {
        let first = PathList::new(&["/home/one/project"]);
        let second = PathList::new(&["/home/two/project"]);
        assert_ne!(project_display_name(&first), project_display_name(&second));
    }

    #[test]
    fn test_project_name_empty() {
        let paths = PathList::new::<&str>(&[]);
        assert_eq!(project_name(&paths), "Untitled");
    }

    #[test]
    fn test_project_name_single() {
        let paths = PathList::new(&["/home/user/my-project"]);
        assert_eq!(project_name(&paths), "my-project");
    }

    #[test]
    fn test_project_name_multiple() {
        // PathList sorts lexicographically, so filenames appear in alpha order
        let paths = PathList::new(&["/home/user/zed", "/home/user/api"]);
        assert_eq!(project_name(&paths), "api, zed");
    }

    #[test]
    fn test_project_name_root_path_filtered() {
        // A bare root "/" has no file_name(), falls back to "Untitled"
        let paths = PathList::new(&["/"]);
        assert_eq!(project_name(&paths), "Untitled");
    }

    #[test]
    fn test_shorten_home_path() {
        let home = Path::new("/Users/alice");
        assert_eq!(
            shorten_home_path_with_home(Path::new("/Users/alice/dev/moon"), Some(home)),
            "~/dev/moon"
        );
        assert_eq!(
            shorten_home_path_with_home(Path::new("/Users/alice"), Some(home)),
            "~"
        );
        // Must not match sibling directory sharing a string prefix
        assert_eq!(
            shorten_home_path_with_home(Path::new("/Users/alice-work/moon"), Some(home)),
            "/Users/alice-work/moon"
        );
        assert_eq!(
            shorten_home_path_with_home(Path::new("/tmp/moon"), Some(home)),
            "/tmp/moon"
        );
        assert_eq!(
            shorten_home_path_with_home(Path::new("/Users/alice/dev/moon"), None),
            "/Users/alice/dev/moon"
        );
    }

    #[test]
    fn test_parse_git_head_branch() {
        assert_eq!(
            parse_git_head_branch("ref: refs/heads/main\n"),
            Some("main".to_string())
        );
        assert_eq!(
            parse_git_head_branch("ref: refs/heads/feature/ui-4\r\n"),
            Some("feature/ui-4".to_string())
        );
        assert_eq!(
            parse_git_head_branch("a1b2c3d4e5f678901234567890abcdef12345678\n"),
            Some("a1b2c3d".to_string())
        );
        assert_eq!(
            parse_git_head_branch("deadbee"),
            Some("deadbee".to_string())
        );
        assert_eq!(parse_git_head_branch("ref: refs/heads/\n"), None);
        assert_eq!(parse_git_head_branch("not-a-sha\n"), None);
        assert_eq!(parse_git_head_branch("   \n"), None);
    }

    #[gpui::test]
    async fn test_probe_local_workspace_detects_missing_and_branch(cx: &mut gpui::TestAppContext) {
        let fs = fs::FakeFs::new(cx.executor());
        fs.insert_tree(
            "/repos/moon",
            serde_json::json!({
                ".git": {
                    "HEAD": "ref: refs/heads/main\n"
                }
            }),
        )
        .await;
        fs.insert_tree(
            "/repos/detached",
            serde_json::json!({
                ".git": {
                    "HEAD": "9876543210abcdef9876543210abcdef98765432\n"
                }
            }),
        )
        .await;

        assert_eq!(
            probe_local_workspace(fs.as_ref(), &[PathBuf::from("/repos/moon")]).await,
            (false, Some("main".to_string()))
        );
        assert_eq!(
            probe_local_workspace(fs.as_ref(), &[PathBuf::from("/repos/detached")]).await,
            (false, Some("9876543".to_string()))
        );
        assert_eq!(
            probe_local_workspace(fs.as_ref(), &[PathBuf::from("/repos/missing")]).await,
            (true, None)
        );
    }

    #[gpui::test]
    async fn welcome_page_can_be_created_while_workspace_is_updating(
        cx: &mut gpui::TestAppContext,
    ) {
        crate::tests::init_test(cx);
        let fs = fs::FakeFs::new(cx.executor());
        let project = project::Project::test(fs, [], cx).await;
        let (workspace, cx) =
            cx.add_window_view(|window, cx| Workspace::test_new(project.clone(), window, cx));
        workspace.update_in(cx, |workspace, window, cx| {
            let page = cx.new(|cx| WelcomePage::new(workspace.weak_handle(), true, window, cx));
            let added = workspace.add_item_to_center(Box::new(page), window, cx);
            assert!(added);
        });
        cx.run_until_parked();
    }
}
