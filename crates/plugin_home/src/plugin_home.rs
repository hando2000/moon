use std::path::PathBuf;

use agent_spi::SessionSummary;
use gpui::{
    Action, App, Context, FocusHandle, Focusable, IntoElement, KeyContext, Render, SharedString,
    Task, TaskExt, Window,
};
use ui::{AgentAvatar, AgentAvatarSize, AgentAvatarState, prelude::*};

pub fn init(cx: &mut App) {
    cx.on_action(|_: &moon_actions::workspace::OpenHome, cx| open_home(cx));
    cx.bind_keys([
        gpui::KeyBinding::new("enter", menu::Confirm, Some("Home")),
        gpui::KeyBinding::new("down", menu::SelectNext, Some("Home")),
        gpui::KeyBinding::new("up", menu::SelectPrevious, Some("Home")),
    ]);
}

fn open_home(cx: &mut App) {
    for window in cx.windows() {
        let Some(existing) = window.downcast::<Home>() else {
            continue;
        };
        if existing
            .update(cx, |_, window, _| window.activate_window())
            .is_ok()
        {
            return;
        }
    }
    if let Err(error) = cx.open_window(gpui::WindowOptions::default(), |window, cx| {
        cx.new(|cx| Home::new(window, cx))
    }) {
        zlog::error!("failed to open Home: {error}");
    }
}

pub(crate) struct Home {
    focus_handle: FocusHandle,
    projects: Vec<RecentProject>,
    selected: usize,
    _recent_task: Option<Task<()>>,
    welcome_back: Vec<String>,
    _provider_subscription: Option<agent_harness::probe::ProviderStatusSubscription>,
}

struct RecentProject {
    label: SharedString,
    paths: Vec<PathBuf>,
}

impl Home {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        window.focus(&focus_handle, cx);
        let provider_subscription = match agent_harness::probe::subscribe_provider_status(cx) {
            Ok(subscription) => Some(subscription),
            Err(error) => {
                zlog::error!("home could not subscribe to provider status: {error}");
                None
            }
        };
        let mut home = Self {
            focus_handle,
            projects: Vec::new(),
            selected: 0,
            _recent_task: None,
            welcome_back: welcome_back_lines(&session_summaries(cx)),
            _provider_subscription: provider_subscription,
        };
        home.refresh_projects(cx);
        home
    }

    fn refresh_projects(&mut self, cx: &mut Context<Self>) {
        let Some(app_state) = workspace::AppState::try_global(cx) else {
            return;
        };
        let fs = app_state.fs.clone();
        let database = workspace::WorkspaceDb::global(cx);
        self._recent_task = Some(cx.spawn(async move |this, cx| {
            let loaded = match database.recent_project_workspaces(fs.as_ref()).await {
                Ok(recent) => recent
                    .into_iter()
                    // open_paths uses local paths and cannot reconnect to a remote host.
                    .filter(|entry| {
                        matches!(
                            entry.location,
                            workspace::SerializedWorkspaceLocation::Local
                        )
                    })
                    .map(|workspace| {
                        let paths: Vec<PathBuf> =
                            workspace.paths.ordered_paths().cloned().collect();
                        let label = paths
                            .first()
                            .map(|path| path.display().to_string())
                            .unwrap_or_else(|| "Untitled".to_string());
                        RecentProject {
                            label: label.into(),
                            paths,
                        }
                    })
                    .collect(),
                Err(error) => {
                    zlog::error!("failed to load recent projects: {error}");
                    Vec::new()
                }
            };
            if let Err(error) = this.update(cx, |home, cx| {
                home.projects = loaded;
                cx.notify();
            }) {
                zlog::error!("home closed before recent projects loaded: {error}");
            }
        }));
    }

    fn confirm(&mut self, cx: &mut Context<Self>) {
        let Some(project) = self.projects.get(self.selected) else {
            return;
        };
        let paths = project.paths.clone();
        let Some(app_state) = workspace::AppState::try_global(cx) else {
            zlog::error!("home could not open a project without app state");
            return;
        };
        workspace::open_paths(&paths, app_state, workspace::OpenOptions::default(), cx)
            .detach_and_log_err(cx);
    }
}

fn session_summaries(cx: &App) -> Vec<SessionSummary> {
    agent_spi::session_directory(cx)
        .map(|directory| directory.read(cx).0.sessions(cx))
        .unwrap_or_default()
}

pub fn greeting(hour: u32) -> &'static str {
    match hour {
        5..=11 => "Good morning",
        12..=16 => "Good afternoon",
        17..=21 => "Good evening",
        _ => "Late night",
    }
}

pub fn welcome_back_lines(sessions: &[SessionSummary]) -> Vec<String> {
    let mut counts: Vec<(String, usize)> = Vec::new();
    for session in sessions {
        if !session.finished_while_away {
            continue;
        }
        let name = provider_label(session.provider.as_str());
        if let Some((_, count)) = counts.iter_mut().find(|(existing, _)| existing == &name) {
            *count += 1;
        } else {
            counts.push((name, 1));
        }
    }
    counts
        .into_iter()
        .map(|(name, count)| {
            let tasks = if count == 1 { "task" } else { "tasks" };
            format!("Welcome back. {name} finished {count} {tasks}.")
        })
        .collect()
}

fn provider_label(id: &str) -> String {
    match id {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        "antigravity" => "Antigravity",
        "opencode" => "OpenCode",
        "grok" => "Grok",
        "dsh-native" => "DeepSeek",
        other => other,
    }
    .to_string()
}

pub fn pending_review_total(sessions: &[SessionSummary]) -> usize {
    sessions.iter().map(|session| session.pending_review).sum()
}

fn project_name(label: &str) -> String {
    std::path::Path::new(label)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(label)
        .to_string()
}

fn provider_icon(id: &str) -> IconName {
    match id {
        "claude-code" => IconName::AgentClaude,
        "codex" => IconName::AgentCodex,
        "antigravity" => IconName::AgentAntigravity,
        "opencode" => IconName::AgentOpencode,
        "grok" => IconName::AgentGrok,
        "dsh-native" => IconName::AgentDeepSeek,
        _ => IconName::AgentBot,
    }
}

pub fn star_point(index: usize) -> (f32, f32) {
    let angle = index as f32 * 2.399_963;
    let radius = 12.0 + (index as f32 * 7.0);
    (radius * angle.cos(), radius * angle.sin())
}

impl Focusable for Home {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for Home {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let sessions = session_summaries(cx);
        let pending = pending_review_total(&sessions);
        let star_count = self.projects.len().min(8);
        let selected_name = self
            .projects
            .get(self.selected)
            .map(|project| project_name(&project.label))
            .unwrap_or_else(|| "a project".to_string());
        let moon = cx.theme().moon().clone();
        let muted = cx.theme().colors().text_muted;
        let panel = cx.theme().colors().surface_background;
        let elevated = cx.theme().colors().elevated_surface_background;

        let mut sky = div()
            .id("home-constellation")
            .relative()
            .h(px(300.))
            .w_full()
            .rounded_lg()
            .bg(panel);
        for index in 0..star_count {
            let (x, y) = star_point(index);
            let recent = index == 0;
            let selected = index == self.selected;
            let diameter = if recent || selected { 12.0 } else { 8.0 };
            let color = if recent || selected {
                moon.accent_human
            } else {
                muted
            };
            let name = project_name(&self.projects[index].label);
            sky =
                sky.child(
                    h_flex()
                        .id(SharedString::from(format!("home-star-{index}")))
                        .absolute()
                        .left(px(180. + x * 3.2))
                        .top(px(130. + y * 1.6))
                        .gap_2()
                        .items_center()
                        .when(selected, |row| {
                            row.px_2().py_1().rounded_md().bg(elevated).shadow(vec![
                                gpui::BoxShadow {
                                    color: moon.focus_glow,
                                    offset: gpui::point(px(0.), px(0.)),
                                    blur_radius: px(8.),
                                    spread_radius: px(0.),
                                    inset: false,
                                },
                            ])
                        })
                        .child(div().size(px(diameter)).rounded_full().bg(color).when(
                            recent,
                            |star| {
                                star.shadow(vec![gpui::BoxShadow {
                                    color: moon.focus_glow,
                                    offset: gpui::point(px(0.), px(0.)),
                                    blur_radius: px(8.),
                                    spread_radius: px(0.),
                                    inset: false,
                                }])
                            },
                        ))
                        .child(Label::new(name))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected = index;
                            this.confirm(cx);
                        })),
                );
        }

        let recent_list = v_flex()
            .gap_1()
            .children(self.projects.iter().enumerate().map(|(index, project)| {
                let selected = index == self.selected;
                let name = project_name(&project.label);
                div()
                    .id(SharedString::from(format!("home-recent-{index}")))
                    .px_2()
                    .py_1()
                    .rounded_md()
                    .when(selected, |row| row.bg(elevated))
                    .child(Label::new(name))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.selected = index;
                        this.confirm(cx);
                    }))
            }));

        div()
            .key_context({
                let mut context = KeyContext::new_with_defaults();
                context.add("Home");
                context
            })
            .track_focus(&self.focus_handle)
            .size_full()
            .bg(cx.theme().colors().editor_background)
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| {
                if this.projects.is_empty() {
                    return;
                }
                this.selected = this
                    .selected
                    .saturating_add(1)
                    .min(this.projects.len().saturating_sub(1));
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, _, cx| {
                this.selected = this.selected.saturating_sub(1);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &menu::Confirm, _, cx| this.confirm(cx)))
            .child(
                h_flex()
                    .size_full()
                    .items_start()
                    .child(
                        v_flex()
                            .flex_1()
                            .h_full()
                            .p(px(56.))
                            .gap_4()
                            .child(
                                h_flex().flex_wrap().child(
                                    DisplayText::new("The sky is where you left it.")
                                        .size(DisplaySize::Large),
                                ),
                            )
                            .child(
                                Label::new(format!(
                                    "Reopen {selected_name} · {} agents idle · ↵",
                                    sessions.len()
                                ))
                                .color(Color::Muted),
                            )
                            .children(
                                self.welcome_back
                                    .iter()
                                    .cloned()
                                    .map(|line| Label::new(line).color(Color::Muted)),
                            )
                            .child(sky)
                            .when(pending > 0, |column| {
                                column.child(
                                    Button::new(
                                        "home-pending-review",
                                        format!("{pending} to review"),
                                    )
                                    .style(ButtonStyle::Secondary)
                                    .on_click(
                                        |_, window, cx| {
                                            window.dispatch_action(
                                                moon_actions::agent_review::OpenReview {
                                                    session_id: None,
                                                }
                                                .boxed_clone(),
                                                cx,
                                            );
                                        },
                                    ),
                                )
                            })
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(
                                        Button::new(
                                            "home-reopen",
                                            format!("Reopen {selected_name}"),
                                        )
                                        .style(ButtonStyle::PrimaryHuman)
                                        .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                                    )
                                    .child(
                                        Button::new("home-open-folder", "Open folder")
                                            .style(ButtonStyle::Secondary)
                                            .on_click(|_, window, cx| {
                                                window.dispatch_action(
                                                    workspace::Open::default().boxed_clone(),
                                                    cx,
                                                );
                                            }),
                                    ),
                            ),
                    )
                    .child(
                        v_flex()
                            .w(px(360.))
                            .h_full()
                            .p(px(28.))
                            .gap_2()
                            .bg(panel)
                            .child(
                                Label::new("RECENT")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            )
                            .child(recent_list)
                            .child(
                                Label::new("AGENTS")
                                    .size(LabelSize::Small)
                                    .color(Color::Muted),
                            )
                            .children(sessions.iter().map(|session| {
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        AgentAvatar::new(
                                            SharedString::from(session.handle.0.to_string()),
                                            provider_label(session.provider.as_str()),
                                        )
                                        .size(AgentAvatarSize::List20)
                                        .state(AgentAvatarState::Idle)
                                        .provider_icon(provider_icon(session.provider.as_str())),
                                    )
                                    .child(Label::new(provider_label(session.provider.as_str())))
                                    .child(
                                        Label::new(if session.pending_review > 0 {
                                            format!("{} to review", session.pending_review)
                                        } else {
                                            "Ready".to_string()
                                        })
                                        .color(Color::Muted)
                                        .size(LabelSize::Small),
                                    )
                            })),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use agent_spi::{AgentProfileId, SessionHandle, SessionPhase, SessionSummary};
    use gpui::{SharedString, TestAppContext};

    use super::*;

    #[test]
    fn alt_cmd_o_is_bound_to_open_home() {
        let keymap = include_str!("../../../assets/keymaps/default-macos.json");
        assert!(keymap.contains("\"alt-cmd-o\": \"workspace::OpenHome\""));
    }

    #[gpui::test]
    fn alt_cmd_o_opens_one_home_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            init(cx);
            cx.dispatch_action(&moon_actions::workspace::OpenHome);
            cx.dispatch_action(&moon_actions::workspace::OpenHome);
        });
        cx.run_until_parked();
        let windows = cx.windows();
        assert_eq!(windows.len(), 1);
        assert!(windows[0].downcast::<Home>().is_some());
    }

    #[test]
    fn greeting_follows_the_local_hour() {
        assert_eq!(greeting(5), "Good morning");
        assert_eq!(greeting(11), "Good morning");
        assert_eq!(greeting(12), "Good afternoon");
        assert_eq!(greeting(16), "Good afternoon");
        assert_eq!(greeting(17), "Good evening");
        assert_eq!(greeting(21), "Good evening");
        assert_eq!(greeting(22), "Late night");
        assert_eq!(greeting(3), "Late night");
    }

    #[test]
    fn welcome_back_counts_only_work_finished_while_away() {
        assert!(welcome_back_lines(&[]).is_empty());
        let quiet = summary("codex", false);
        assert!(welcome_back_lines(&[quiet]).is_empty());
        let lines = welcome_back_lines(&[
            summary("codex", true),
            summary("codex", true),
            summary("claude-code", true),
            summary("grok", false),
        ]);
        assert_eq!(
            lines,
            [
                "Welcome back. Codex finished 2 tasks.",
                "Welcome back. Claude Code finished 1 task.",
            ]
        );
    }

    #[test]
    fn pending_review_total_hides_a_zero_badge() {
        assert_eq!(pending_review_total(&[]), 0);
        let mut quiet = summary("codex", false);
        quiet.pending_review = 0;
        assert_eq!(pending_review_total(&[quiet]), 0);
        let mut waiting = summary("claude-code", false);
        waiting.pending_review = 2;
        let other = summary("grok", true);
        assert_eq!(pending_review_total(&[waiting, other]), 2);
    }

    #[test]
    fn star_points_are_stable() {
        assert_eq!(star_point(2), star_point(2));
        assert_ne!(star_point(0), star_point(1));
    }

    fn summary(provider: &str, finished_while_away: bool) -> SessionSummary {
        SessionSummary {
            handle: SessionHandle(SharedString::from(provider)),
            provider: AgentProfileId::new(provider),
            title: "session".into(),
            phase: SessionPhase::Ready,
            pending_review: 0,
            finished_while_away,
        }
    }
}
