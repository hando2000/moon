//! The Git panel parts of the Workspace controls card, shared by the live [`crate::git_panel`]
//! and the card previews ([`cell`]).

use std::rc::Rc;

use git::status::FileStatus;
use gpui::{AnyElement, ClickEvent, FontWeight, Hsla};
use ui::{
    ButtonLike, EmptyState, EmptyStateIllustration, InlineNotice, Kbd, LinkText, NoticeKind,
    PhaseLoader, PhaseLoaderVariant, SIDEBAR_ROW_HEIGHT, SidebarFooter, SidebarPanelHeader,
    StatusGlyph, StatusGlyphKind, prelude::*,
};

/// Called when a control of the panel is clicked.
pub type GitClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

/// Previews pin the phase loader so goldens do not depend on the animation clock.
const SCENE_PHASE: f32 = 0.25;
const GIT_PANEL_CELL_SIZE: (f32, f32) = (300.0, 330.0);

/// The Git panel cells of the Workspace controls card: id, width, height.
pub const GIT_PANEL_CELLS: &[(&str, f32, f32)] = &[
    ("git-changes", GIT_PANEL_CELL_SIZE.0, GIT_PANEL_CELL_SIZE.1),
    ("git-clean", GIT_PANEL_CELL_SIZE.0, GIT_PANEL_CELL_SIZE.1),
    (
        "git-conflicts",
        GIT_PANEL_CELL_SIZE.0,
        GIT_PANEL_CELL_SIZE.1,
    ),
    ("git-pushing", GIT_PANEL_CELL_SIZE.0, GIT_PANEL_CELL_SIZE.1),
    (
        "git-push-failed",
        GIT_PANEL_CELL_SIZE.0,
        GIT_PANEL_CELL_SIZE.1,
    ),
    ("git-not-repo", GIT_PANEL_CELL_SIZE.0, GIT_PANEL_CELL_SIZE.1),
];

/// What the repository is busy with, shown as a pill after the branch.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GitActivity {
    #[default]
    Idle,
    Conflict,
    Pushing,
}

/// The data behind the Git panel header: "GIT ⎇ main ▾ ⇣2 ⇡1".
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GitHeaderSummary {
    /// `None` when the folder is not a repository: the header shows only the title.
    pub branch: Option<SharedString>,
    pub ahead: u32,
    pub behind: u32,
    pub activity: GitActivity,
}

/// "⇣2 ⇡1": commits to pull, then commits to push. `None` when in sync.
pub fn ahead_behind_label(ahead: u32, behind: u32) -> Option<String> {
    let mut parts = Vec::new();
    if behind > 0 {
        parts.push(format!("⇣{behind}"));
    }
    if ahead > 0 {
        parts.push(format!("⇡{ahead}"));
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

/// The one-letter status at the end of a change row (mono 10).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StatusLetter {
    Modified,
    Added,
    Deleted,
    Conflict,
    Untracked,
}

impl StatusLetter {
    pub fn from_status(status: FileStatus) -> Self {
        if status.is_conflicted() {
            Self::Conflict
        } else if status.is_deleted() {
            Self::Deleted
        } else if status.is_untracked() {
            Self::Untracked
        } else if status.is_created() {
            Self::Added
        } else {
            Self::Modified
        }
    }

    pub fn letter(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Conflict => "C",
            Self::Untracked => "U",
        }
    }

    /// Deleted files keep their row with the name struck through.
    pub fn strikes_name(self) -> bool {
        self == Self::Deleted
    }

    fn color(self, cx: &App) -> Hsla {
        let status = cx.theme().status();
        match self {
            Self::Modified => status.modified,
            Self::Added | Self::Untracked => status.created,
            Self::Deleted => status.deleted,
            Self::Conflict => status.error,
        }
    }
}

pub fn status_letter(letter: StatusLetter, cx: &App) -> impl IntoElement {
    div()
        .flex_none()
        .w(px(10.0))
        .text_center()
        .font_buffer(cx)
        .text_size(px(10.0))
        .line_height(px(14.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(letter.color(cx))
        .child(letter.letter())
}

fn state_pill(id: &'static str, activity: GitActivity, phase: Option<f32>, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    let (label, background, text_color) = match activity {
        GitActivity::Idle => return gpui::Empty.into_any_element(),
        GitActivity::Conflict => (
            ui_text::text!("conflict"),
            status.error_background.opacity(0.35),
            status.error,
        ),
        GitActivity::Pushing => (
            ui_text::text!("pushing"),
            colors.element_background,
            colors.text_muted,
        ),
    };
    h_flex()
        .h(px(16.0))
        .px(px(5.0))
        .gap(px(3.0))
        .rounded(px(8.0))
        .bg(background)
        .text_size(px(10.0))
        .line_height(px(14.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(text_color)
        .when(activity == GitActivity::Pushing, |this| {
            let loader = PhaseLoader::new(id)
                .size(px(10.0))
                .variant(PhaseLoaderVariant::Human);
            this.child(match phase {
                Some(phase) => loader.phase_override(phase),
                None => loader,
            })
        })
        .child(label)
        .into_any_element()
}

fn ahead_behind_pill(label: String, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    h_flex()
        .h(px(16.0))
        .px(px(5.0))
        .rounded(px(8.0))
        .bg(colors.element_background)
        .text_size(px(10.0))
        .line_height(px(14.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.text_muted)
        .child(label)
}

/// The 36px Git panel header: "GIT", the branch button, sync pill, state pill, refresh and ⋯.
#[derive(IntoElement)]
pub struct GitPanelHeader {
    summary: GitHeaderSummary,
    phase: Option<f32>,
    on_branch: Option<GitClickHandler>,
    on_refresh: Option<GitClickHandler>,
    menu: Option<AnyElement>,
}

impl GitPanelHeader {
    pub fn new(summary: GitHeaderSummary) -> Self {
        Self {
            summary,
            phase: None,
            on_branch: None,
            on_refresh: None,
            menu: None,
        }
    }

    /// Pins the pushing loader (previews).
    pub fn phase(mut self, phase: f32) -> Self {
        self.phase = Some(phase);
        self
    }

    pub fn on_branch(mut self, handler: GitClickHandler) -> Self {
        self.on_branch = Some(handler);
        self
    }

    pub fn on_refresh(mut self, handler: GitClickHandler) -> Self {
        self.on_refresh = Some(handler);
        self
    }

    /// The ⋯ trigger; previews leave it out and get a plain icon button.
    pub fn menu(mut self, menu: impl IntoElement) -> Self {
        self.menu = Some(menu.into_any_element());
        self
    }
}

impl RenderOnce for GitPanelHeader {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let tertiary = colors.text_placeholder;
        let mut header = SidebarPanelHeader::new().title(ui_text::text!("Git"));
        if let Some(branch) = self.summary.branch.clone() {
            let on_branch = self.on_branch.clone();
            header = header.start_slot(
                h_flex()
                    .id("git-panel-branch")
                    .h(px(24.0))
                    .px(px(6.0))
                    .gap(px(6.0))
                    .rounded(px(6.0))
                    .text_size(px(12.0))
                    .line_height(px(16.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(colors.text)
                    .cursor_pointer()
                    .hover(|style| style.bg(colors.ghost_element_hover))
                    .child(
                        Icon::new(IconName::GitBranch)
                            .size(IconSize::Custom(rems_from_px(px(12.0))))
                            .color(Color::Muted),
                    )
                    .child(branch)
                    .child(
                        Icon::new(IconName::ChevronDown)
                            .size(IconSize::Custom(rems_from_px(px(10.0))))
                            .color(Color::Custom(tertiary)),
                    )
                    .when_some(on_branch, |this, handler| {
                        this.on_click(move |event, window, cx| handler(event, window, cx))
                    }),
            );
            if let Some(label) = ahead_behind_label(self.summary.ahead, self.summary.behind) {
                header = header.start_slot(ahead_behind_pill(label, cx));
            }
            header = header.start_slot(state_pill(
                "git-panel-pushing",
                self.summary.activity,
                self.phase,
                cx,
            ));
            let on_refresh = self.on_refresh.clone();
            header = header.end_slot(
                IconButton::new("git-panel-refresh", IconName::RotateCw)
                    .icon_size(IconSize::Small)
                    .icon_color(Color::Muted)
                    .when_some(on_refresh, |this, handler| {
                        this.on_click(move |event, window, cx| handler(event, window, cx))
                    }),
            );
        }
        let menu = self.menu.unwrap_or_else(|| {
            IconButton::new("git-panel-more", IconName::Ellipsis)
                .icon_size(IconSize::Small)
                .icon_color(Color::Muted)
                .into_any_element()
        });
        header.end_slot(menu)
    }
}

/// An overline group header with a count on the right ("STAGED 1", "CONFLICTS 2").
pub fn git_section_header(
    title: impl Into<SharedString>,
    count: usize,
    collapsed: bool,
    cx: &App,
) -> Div {
    let title: SharedString = title.into();
    let tertiary = cx.theme().colors().text_placeholder;
    h_flex()
        .h(px(24.0))
        .w_full()
        .pl(px(6.0))
        .pr(px(8.0))
        .gap(px(4.0))
        .text_size(px(10.0))
        .line_height(px(14.0))
        .text_color(tertiary)
        .child(
            Icon::new(if collapsed {
                IconName::ChevronRight
            } else {
                IconName::ChevronDown
            })
            .size(IconSize::Custom(rems_from_px(px(12.0))))
            .color(Color::Custom(tertiary)),
        )
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .child(SharedString::from(title.to_uppercase())),
        )
        .child(div().flex_1())
        .child(count.to_string())
}

/// One change row of the card: file icon, name, directory, then the status letter, or discard and
/// stage while hovered. An agent's ◐ stays visible either way.
#[derive(IntoElement)]
pub struct GitChangeRow {
    id: ElementId,
    name: SharedString,
    directory: Option<SharedString>,
    letter: StatusLetter,
    agent_edited: bool,
    hovered: bool,
}

impl GitChangeRow {
    pub fn new(
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        letter: StatusLetter,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            directory: None,
            letter,
            agent_edited: false,
            hovered: false,
        }
    }

    pub fn directory(mut self, directory: impl Into<SharedString>) -> Self {
        self.directory = Some(directory.into());
        self
    }

    pub fn agent_edited(mut self, agent_edited: bool) -> Self {
        self.agent_edited = agent_edited;
        self
    }

    pub fn hovered(mut self, hovered: bool) -> Self {
        self.hovered = hovered;
        self
    }
}

impl RenderOnce for GitChangeRow {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let colors = cx.theme().colors();
        let name_color = match self.letter {
            StatusLetter::Conflict => cx.theme().status().error,
            StatusLetter::Deleted => colors.text_placeholder,
            _ => colors.text,
        };
        let small_action = |id: &'static str, icon: IconName| {
            IconButton::new(id, icon)
                .icon_size(IconSize::Custom(rems_from_px(px(11.0))))
                .icon_color(Color::Muted)
                .size(ButtonSize::None)
                .width(px(18.0))
                .height(px(18.0).into())
        };
        h_flex()
            .id(self.id)
            .h(SIDEBAR_ROW_HEIGHT)
            .w_full()
            .pl(px(20.0))
            .pr(px(8.0))
            .gap(px(5.0))
            .when(self.hovered, |this| this.bg(colors.ghost_element_hover))
            .child(
                Icon::new(IconName::FileCode)
                    .size(IconSize::Small)
                    .color(Color::Muted),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(13.0))
                    .text_color(name_color)
                    .when(self.letter.strikes_name(), |this| this.line_through())
                    .child(self.name),
            )
            .when_some(self.directory, |this, directory| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.0))
                        .text_color(colors.text_placeholder)
                        .child(directory),
                )
            })
            .child(div().flex_1())
            .map(|this| {
                if self.hovered {
                    this.child(small_action("git-row-discard", IconName::Undo))
                        .child(small_action("git-row-stage", IconName::Plus))
                } else {
                    this.child(status_letter(self.letter, cx))
                }
            })
            .when(self.agent_edited, |this| {
                this.child(StatusGlyph::new(StatusGlyphKind::AgentUnreviewed))
            })
    }
}

/// A ghost button with ⊚ in Harvest: work handed to an agent is never a primary button.
pub fn agent_ghost_button(
    id: impl Into<ElementId>,
    label: &str,
    on_click: Option<GitClickHandler>,
    cx: &App,
) -> Button {
    Button::new(id, format!("⊚ {label}"))
        .style(ButtonStyle::Subtle)
        .size(ButtonSize::Small)
        .label_size(LabelSize::Small)
        .color(Color::Custom(cx.theme().moon().accent_agent_text))
        .when_some(on_click, |this, handler| {
            this.on_click(move |event, window, cx| handler(event, window, cx))
        })
}

/// The commit box of the card: message field, "Commit N ⌘↵" and "⊚ Draft with agent".
pub fn commit_box(staged_count: usize, enabled: bool, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    let on_accent = cx.theme().moon().text_on_accent;
    v_flex()
        .px(px(10.0))
        .pb(px(8.0))
        .gap(px(6.0))
        .child(
            div()
                .h(px(56.0))
                .w_full()
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .bg(cx.theme().moon().surface_sunken)
                .border_1()
                .border_color(colors.border_variant)
                .text_size(px(12.0))
                .text_color(colors.text_placeholder)
                .child(ui_text::text!("Message (⌘↵ to commit)")),
        )
        .child(
            h_flex()
                .gap(px(6.0))
                .child(
                    ButtonLike::new("git-commit")
                        .style(ButtonStyle::PrimaryHuman)
                        .size(ButtonSize::Small)
                        .disabled(!enabled)
                        .child(
                            h_flex()
                                .gap(px(6.0))
                                .px(px(4.0))
                                .child(
                                    Label::new(ui_text::text!(
                                        "Commit {count}",
                                        count = staged_count
                                    ))
                                    .size(LabelSize::Small)
                                    .color(Color::Custom(on_accent)),
                                )
                                .child(Kbd::new("⌘↵")),
                        ),
                )
                .child(agent_ghost_button(
                    "git-draft-with-agent",
                    "Draft with agent",
                    None,
                    cx,
                )),
        )
}

/// Empty state #12: nothing changed since the last commit.
pub fn git_clean_empty_state(
    branch: &str,
    on_pull: Option<GitClickHandler>,
    on_history: Option<GitClickHandler>,
) -> EmptyState {
    EmptyState::new(ui_text::text!(
        id = "empty.git.clean.title",
        "Still waters."
    ))
    .compact()
    .illustration(EmptyStateIllustration::Waves)
    .subtitle(ui_text::text!(
        "No changes since last commit on {branch}.",
        branch = branch
    ))
    .action(
        v_flex()
            .items_center()
            .gap(px(6.0))
            .child(
                Button::new("git-clean-pull", ui_text::text!("Pull"))
                    .style(ButtonStyle::Secondary)
                    .size(ButtonSize::Small)
                    .label_size(LabelSize::Small)
                    .when_some(on_pull, |this, handler| {
                        this.on_click(move |event, window, cx| handler(event, window, cx))
                    }),
            )
            .child(
                Button::new("git-clean-history", ui_text::text!("View history"))
                    .style(ButtonStyle::Subtle)
                    .size(ButtonSize::Small)
                    .label_size(LabelSize::Small)
                    .when_some(on_history, |this, handler| {
                        this.on_click(move |event, window, cx| handler(event, window, cx))
                    }),
            ),
    )
}

/// The folder is not under git.
pub fn git_not_repo_empty_state(
    on_initialize: Option<GitClickHandler>,
    on_clone: Option<GitClickHandler>,
) -> EmptyState {
    EmptyState::new(ui_text::text!("Not a git repository"))
        .compact()
        .subtitle(ui_text::text!("Track changes in this folder with git."))
        .action(
            v_flex()
                .items_center()
                .gap(px(6.0))
                .child(
                    Button::new("git-initialize", ui_text::text!("Initialize repository"))
                        .style(ButtonStyle::Secondary)
                        .size(ButtonSize::Small)
                        .label_size(LabelSize::Small)
                        .when_some(on_initialize, |this, handler| {
                            this.on_click(move |event, window, cx| handler(event, window, cx))
                        }),
                )
                .child(
                    Button::new("git-clone-instead", ui_text::text!("Clone instead"))
                        .style(ButtonStyle::Subtle)
                        .size(ButtonSize::Small)
                        .label_size(LabelSize::Small)
                        .when_some(on_clone, |this, handler| {
                            this.on_click(move |event, window, cx| handler(event, window, cx))
                        }),
                ),
        )
}

/// Which operation left the conflicts behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConflictOperation {
    Merge,
    CherryPick,
}

pub fn conflict_message(operation: ConflictOperation, conflicted_files: usize) -> SharedString {
    let files = if conflicted_files == 1 {
        ui_text::text!("1 file has conflicts")
    } else {
        ui_text::text!("{count} files have conflicts", count = conflicted_files)
    };
    match operation {
        ConflictOperation::Merge => {
            ui_text::text!("Merge in progress: {files}.", files = files)
        }
        ConflictOperation::CherryPick => {
            ui_text::text!("Cherry-pick in progress: {files}.", files = files)
        }
    }
}

pub fn conflict_notice(
    operation: ConflictOperation,
    conflicted_files: usize,
    on_abort: Option<GitClickHandler>,
) -> InlineNotice {
    let abort_label = match operation {
        ConflictOperation::Merge => ui_text::text!("Abort merge"),
        ConflictOperation::CherryPick => ui_text::text!("Abort cherry-pick"),
    };
    InlineNotice::new(
        NoticeKind::Error,
        conflict_message(operation, conflicted_files),
    )
    .action(
        LinkText::new("git-abort-merge", abort_label).when_some(on_abort, |this, handler| {
            this.on_click(move |event, window, cx| handler(event, window, cx))
        }),
    )
}

/// A push the remote refused because it needs credentials.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PushAuthFailure {
    /// "github.com", or `None` when the output does not name the host.
    pub host: Option<SharedString>,
    /// The full git output, kept for "Show log".
    pub output: SharedString,
}

/// Recognises git's authentication failures in push output; other failures stay toasts.
pub fn push_auth_failure(output: &str) -> Option<PushAuthFailure> {
    let lowercase = output.to_lowercase();
    let is_auth = [
        "authentication failed",
        "authentication required",
        "could not read username",
        "could not read password",
        "permission denied (publickey",
        "terminal prompts disabled",
        "invalid username or password",
    ]
    .iter()
    .any(|needle| lowercase.contains(needle));
    if !is_auth {
        return None;
    }
    Some(PushAuthFailure {
        host: remote_host(output).map(SharedString::from),
        output: SharedString::from(output.to_string()),
    })
}

/// The host of the first https or ssh URL in git output.
fn remote_host(output: &str) -> Option<String> {
    if let Some(start) = output.find("://") {
        let rest = &output[start + 3..];
        let rest = rest.split_once('@').map_or(
            rest,
            |(user, host)| {
                if user.contains('/') { rest } else { host }
            },
        );
        let host: String = rest
            .chars()
            .take_while(|character| {
                character.is_ascii_alphanumeric() || *character == '.' || *character == '-'
            })
            .collect();
        if !host.is_empty() {
            return Some(host);
        }
    }
    let at = output.find("git@")?;
    let host: String = output[at + 4..]
        .chars()
        .take_while(|character| {
            character.is_ascii_alphanumeric() || *character == '.' || *character == '-'
        })
        .collect();
    (!host.is_empty()).then_some(host)
}

pub fn push_failure_message(failure: &PushAuthFailure) -> SharedString {
    match &failure.host {
        Some(host) => ui_text::text!(
            "Push failed: authentication required for {host}.",
            host = host
        ),
        None => ui_text::text!("Push failed: authentication required."),
    }
}

pub fn sign_in_label(failure: &PushAuthFailure) -> SharedString {
    match failure.host.as_deref() {
        Some("github.com") => ui_text::text!("Sign in to GitHub"),
        Some("gitlab.com") => ui_text::text!("Sign in to GitLab"),
        Some(host) => ui_text::text!("Sign in to {host}", host = host),
        None => ui_text::text!("Sign in"),
    }
}

pub fn push_failed_notice(
    failure: &PushAuthFailure,
    on_sign_in: Option<GitClickHandler>,
    on_show_log: Option<GitClickHandler>,
) -> InlineNotice {
    InlineNotice::new(NoticeKind::Error, push_failure_message(failure))
        .icon(IconName::Lock)
        .action(
            LinkText::new("git-push-sign-in", sign_in_label(failure))
                .when_some(on_sign_in, |this, handler| {
                    this.on_click(move |event, window, cx| handler(event, window, cx))
                }),
        )
        .action(
            LinkText::new("git-push-show-log", ui_text::text!("Show log"))
                .when_some(on_show_log, |this, handler| {
                    this.on_click(move |event, window, cx| handler(event, window, cx))
                }),
        )
}

/// "git push origin main" with a loader, in the panel footer while pushing.
pub fn pushing_footer(remote: &str, branch: &str, phase: Option<f32>) -> SidebarFooter {
    SidebarFooter::new(format!("git push {remote} {branch}")).loading("git-push-footer", phase)
}

pub fn pushing_note(commits: u32, remote: &str, branch: &str) -> SharedString {
    if commits == 1 {
        ui_text::text!(
            "Pushing 1 commit to {remote}/{branch}…",
            remote = remote,
            branch = branch
        )
    } else {
        ui_text::text!(
            "Pushing {count} commits to {remote}/{branch}…",
            count = commits,
            remote = remote,
            branch = branch
        )
    }
}

fn note(text: impl Into<SharedString>, cx: &App) -> impl IntoElement {
    div()
        .px(px(12.0))
        .py(px(6.0))
        .text_size(px(11.0))
        .line_height(px(17.0))
        .text_color(cx.theme().colors().text_placeholder)
        .child(text.into())
}

fn panel_frame(cx: &App) -> Div {
    let colors = cx.theme().colors();
    v_flex()
        .size_full()
        .overflow_hidden()
        .bg(cx.theme().moon().surface_panel)
        .border_1()
        .border_color(colors.border_variant)
        .rounded(px(8.0))
}

fn main_summary(activity: GitActivity, ahead: u32, behind: u32) -> GitHeaderSummary {
    GitHeaderSummary {
        branch: Some(SharedString::new_static("main")),
        ahead,
        behind,
        activity,
    }
}

/// A preview cell of the Workspace controls card, drawn with the same parts as the live panel.
pub fn cell(id: &str, _window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let header = |summary: GitHeaderSummary| GitPanelHeader::new(summary).phase(SCENE_PHASE);
    let element = match id {
        "git-changes" => panel_frame(cx)
            .child(header(main_summary(GitActivity::Idle, 1, 2)))
            .child(commit_box(3, true, cx))
            .child(git_section_header(ui_text::text!("Staged"), 1, false, cx))
            .child(
                GitChangeRow::new("staged-client", "client.rs", StatusLetter::Modified)
                    .directory("src/http"),
            )
            .child(git_section_header(ui_text::text!("Changes"), 3, false, cx))
            .child(
                GitChangeRow::new("change-retry", "retry.rs", StatusLetter::Modified)
                    .directory("src/agent")
                    .hovered(true),
            )
            .child(
                GitChangeRow::new("change-policy", "policy.rs", StatusLetter::Modified)
                    .directory("src/http")
                    .agent_edited(true),
            )
            .child(GitChangeRow::new(
                "change-old",
                "old.rs",
                StatusLetter::Deleted,
            ))
            .into_any_element(),
        "git-clean" => panel_frame(cx)
            .child(header(main_summary(GitActivity::Idle, 0, 0)))
            .child(git_clean_empty_state("main", None, None))
            .into_any_element(),
        "git-conflicts" => panel_frame(cx)
            .child(header(main_summary(GitActivity::Conflict, 0, 0)))
            .child(
                div()
                    .px(px(8.0))
                    .pt(px(4.0))
                    .pb(px(8.0))
                    .child(conflict_notice(ConflictOperation::Merge, 2, None)),
            )
            .child(git_section_header(
                ui_text::text!("Conflicts"),
                2,
                false,
                cx,
            ))
            .child(GitChangeRow::new(
                "conflict-client",
                "client.rs",
                StatusLetter::Conflict,
            ))
            .child(GitChangeRow::new(
                "conflict-cargo",
                "Cargo.toml",
                StatusLetter::Conflict,
            ))
            .child(div().px(px(12.0)).py(px(8.0)).child(agent_ghost_button(
                "git-ask-agent-resolve",
                "Ask agent to resolve",
                None,
                cx,
            )))
            .into_any_element(),
        "git-pushing" => panel_frame(cx)
            .child(header(main_summary(GitActivity::Pushing, 0, 0)))
            .child(commit_box(0, false, cx))
            .child(git_section_header(ui_text::text!("Changes"), 0, false, cx))
            .child(note(pushing_note(1, "origin", "main"), cx))
            .child(div().flex_1())
            .child(pushing_footer("origin", "main", Some(SCENE_PHASE)))
            .into_any_element(),
        "git-push-failed" => {
            let failure = PushAuthFailure {
                host: Some(SharedString::new_static("github.com")),
                output: SharedString::default(),
            };
            panel_frame(cx)
                .child(header(main_summary(GitActivity::Idle, 0, 0)))
                .child(
                    div()
                        .px(px(8.0))
                        .pt(px(4.0))
                        .pb(px(8.0))
                        .child(push_failed_notice(&failure, None, None)),
                )
                .child(git_section_header(ui_text::text!("Changes"), 0, false, cx))
                .into_any_element()
        }
        "git-not-repo" => panel_frame(cx)
            .child(header(GitHeaderSummary::default()))
            .child(git_not_repo_empty_state(None, None))
            .into_any_element(),
        _ => return None,
    };
    Some(element)
}

#[cfg(test)]
mod tests {
    use super::*;
    use git::status::{StatusCode, TrackedStatus, UnmergedStatus, UnmergedStatusCode};

    #[test]
    fn ahead_behind_lists_pull_before_push() {
        assert_eq!(ahead_behind_label(1, 2).as_deref(), Some("⇣2 ⇡1"));
        assert_eq!(ahead_behind_label(3, 0).as_deref(), Some("⇡3"));
        assert_eq!(ahead_behind_label(0, 0), None);
    }

    #[test]
    fn status_letters_follow_the_file_status() {
        let modified = FileStatus::Tracked(TrackedStatus {
            index_status: StatusCode::Unmodified,
            worktree_status: StatusCode::Modified,
        });
        let deleted = FileStatus::Tracked(TrackedStatus {
            index_status: StatusCode::Deleted,
            worktree_status: StatusCode::Unmodified,
        });
        let added = FileStatus::Tracked(TrackedStatus {
            index_status: StatusCode::Added,
            worktree_status: StatusCode::Unmodified,
        });
        let conflict = FileStatus::Unmerged(UnmergedStatus {
            first_head: UnmergedStatusCode::Updated,
            second_head: UnmergedStatusCode::Updated,
        });
        assert_eq!(StatusLetter::from_status(modified), StatusLetter::Modified);
        assert_eq!(StatusLetter::from_status(deleted), StatusLetter::Deleted);
        assert_eq!(StatusLetter::from_status(added), StatusLetter::Added);
        assert_eq!(StatusLetter::from_status(conflict), StatusLetter::Conflict);
        assert_eq!(
            StatusLetter::from_status(FileStatus::Untracked),
            StatusLetter::Untracked
        );
        assert!(StatusLetter::Deleted.strikes_name());
        assert!(!StatusLetter::Modified.strikes_name());
        assert_eq!(StatusLetter::Conflict.letter(), "C");
    }

    #[test]
    fn conflict_message_counts_files() {
        assert_eq!(
            conflict_message(ConflictOperation::Merge, 2).as_ref(),
            "Merge in progress: 2 files have conflicts."
        );
        assert_eq!(
            conflict_message(ConflictOperation::CherryPick, 1).as_ref(),
            "Cherry-pick in progress: 1 file has conflicts."
        );
    }

    #[test]
    fn push_auth_failures_name_the_host() {
        let output = "remote: Invalid username or token.\nfatal: Authentication failed for 'https://github.com/moon/moon-core.git/'";
        let failure = push_auth_failure(output).expect("authentication failure");
        assert_eq!(failure.host.as_deref(), Some("github.com"));
        assert_eq!(
            push_failure_message(&failure).as_ref(),
            "Push failed: authentication required for github.com."
        );
        assert_eq!(sign_in_label(&failure).as_ref(), "Sign in to GitHub");

        let ssh = push_auth_failure("git@gitlab.com: Permission denied (publickey).")
            .expect("ssh failure");
        assert_eq!(ssh.host.as_deref(), Some("gitlab.com"));

        let with_user =
            push_auth_failure("fatal: could not read Username for 'https://user@example.org'")
                .expect("username prompt failure");
        assert_eq!(with_user.host.as_deref(), Some("example.org"));

        assert!(push_auth_failure("! [rejected] main -> main (non-fast-forward)").is_none());
    }

    #[test]
    fn pushing_note_pluralises() {
        assert_eq!(
            pushing_note(1, "origin", "main").as_ref(),
            "Pushing 1 commit to origin/main…"
        );
        assert_eq!(
            pushing_note(3, "origin", "main").as_ref(),
            "Pushing 3 commits to origin/main…"
        );
    }

    #[test]
    fn every_cell_has_the_card_size() {
        for (_, width, height) in GIT_PANEL_CELLS {
            assert_eq!((*width, *height), (300.0, 330.0));
        }
    }
}
