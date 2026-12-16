use std::path::PathBuf;

use agent_spi::SessionSummary;
use chrono::Timelike;
use gpui::{
    App, Context, FocusHandle, Focusable, IntoElement, KeyContext, Render, SharedString, Task,
    TaskExt, Window,
};
use ui::prelude::*;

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
    greeting: SharedString,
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
            greeting: greeting(chrono::Local::now().hour()).into(),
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
        let stars = (0..8).map(|index| {
            let (x, y) = star_point(index);
            div()
                .absolute()
                .left(px(180. + x))
                .top(px(120. + y))
                .size(px(4.))
                .rounded_full()
                .bg(cx.theme().colors().text_muted)
        });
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
                v_flex()
                    .size_full()
                    .p_8()
                    .gap_3()
                    .child(Headline::new(self.greeting.clone()).size(HeadlineSize::Large))
                    .children(
                        self.welcome_back
                            .iter()
                            .cloned()
                            .map(|line| Label::new(line).color(Color::Muted)),
                    )
                    .child(Label::new(ui_text::text!("Recent projects")).size(LabelSize::Small))
                    .when(self.projects.is_empty(), |list| {
                        list.child(
                            Label::new("No recent projects")
                                .color(Color::Muted)
                                .size(LabelSize::Small),
                        )
                    })
                    .children(self.projects.iter().enumerate().map(|(index, project)| {
                        let selected = index == self.selected;
                        Button::new(
                            SharedString::from(format!("recent-{index}")),
                            project.label.clone(),
                        )
                        .style(if selected {
                            ButtonStyle::Primary
                        } else {
                            ButtonStyle::Secondary
                        })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.selected = index;
                            this.confirm(cx);
                        }))
                    })),
            )
            .children(stars)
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
