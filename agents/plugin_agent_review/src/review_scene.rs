use std::{rc::Rc, time::Duration};

use gpui::{
    AnyElement, AnyView, App, FontWeight, Hsla, Pixels, Role, ScrollHandle, SharedString, Window,
    div, px,
};
use ui::{
    AgentAvatar, AgentAvatarSize, Button, ButtonSize, ButtonStyle, ElevationIndex, IconName, Kbd,
    MoonDuration, MoonEasing, prelude::*,
};

/// DiffHunk card: header 32, avatar 18, buttons 24, code rows 20, rail 2.
pub const HUNK_HEADER_HEIGHT: Pixels = px(32.0);
pub const HUNK_AVATAR_SIZE: Pixels = px(18.0);
pub const HUNK_LINE_HEIGHT: Pixels = px(20.0);
pub const HUNK_RAIL_WIDTH: Pixels = px(2.0);
pub const HUNK_LINE_NUMBER_WIDTH: Pixels = px(36.0);
pub const HUNK_SIGN_WIDTH: Pixels = px(14.0);
pub const HUNK_RADIUS: Pixels = px(10.0);
pub const DIFF_HUNK_CARD_WIDTH: Pixels = px(620.0);

/// ReviewTab card: file column 280, file rows 30, session avatar 22.
pub const REVIEW_FILE_COLUMN_WIDTH: f32 = 280.0;
pub const REVIEW_FILE_ROW_HEIGHT: Pixels = px(30.0);
pub const REVIEW_SESSION_AVATAR_SIZE: Pixels = px(22.0);

/// A rejected hunk can be brought back for this long.
pub const UNDO_WINDOW: Duration = Duration::from_secs(5);
/// A fully reviewed tab closes after this long without interaction.
pub const AUTO_CLOSE_DELAY: Duration = Duration::from_secs(2);
pub const REVIEW_DONE_TOAST: &str = "Changes accepted. They're yours now.";

/// How long the Harvest rail and wash take to leave an accepted hunk.
pub fn accept_fade_duration(reduce_motion: bool) -> Duration {
    if reduce_motion {
        MoonDuration::REDUCED
    } else {
        MoonDuration::SLOW
    }
}

/// How long a rejected hunk takes to collapse.
pub fn reject_collapse_duration(reduce_motion: bool) -> Duration {
    if reduce_motion {
        MoonDuration::REDUCED
    } else {
        MoonDuration::SMOOTH
    }
}

/// Linear progress of a transition that started `elapsed` ago, in `0..=1`.
pub fn transition_progress(elapsed: Duration, duration: Duration) -> f32 {
    if duration.is_zero() {
        return 1.0;
    }
    (elapsed.as_secs_f32() / duration.as_secs_f32()).clamp(0.0, 1.0)
}

fn moonset(progress: f32, reduce_motion: bool) -> f32 {
    let progress = progress.clamp(0.0, 1.0);
    if reduce_motion || progress <= 0.0 || progress >= 1.0 {
        progress
    } else {
        MoonEasing::Moonset.curve()(progress)
    }
}

pub type SceneHandler = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiffLineKind {
    Context,
    Added,
    Removed,
}

impl DiffLineKind {
    pub fn sign(self) -> &'static str {
        match self {
            Self::Context => "",
            Self::Added => "+",
            Self::Removed => "−",
        }
    }

    /// The word a screen reader says with the line, so the change does not depend on color.
    pub fn spoken(self) -> Option<&'static str> {
        match self {
            Self::Context => None,
            Self::Added => Some("added"),
            Self::Removed => Some("removed"),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffLine {
    pub number: u32,
    pub kind: DiffLineKind,
    pub text: SharedString,
}

impl DiffLine {
    pub fn new(number: u32, kind: DiffLineKind, text: impl Into<SharedString>) -> Self {
        Self {
            number,
            kind,
            text: text.into(),
        }
    }

    pub fn accessible_label(&self) -> String {
        match self.kind.spoken() {
            Some(spoken) => format!("line {} {}: {}", self.number, spoken, self.text),
            None => format!("line {}: {}", self.number, self.text),
        }
    }
}

/// Turns the two sides of a hunk into rows: removed lines first, then added, numbered from the
/// first baseline line as the card does.
pub fn diff_lines(before: &str, after: &str, first_line: u32) -> Vec<DiffLine> {
    let mut lines = Vec::new();
    for (offset, text) in before.lines().enumerate() {
        lines.push(DiffLine::new(
            first_line.saturating_add(offset as u32),
            DiffLineKind::Removed,
            text.to_owned(),
        ));
    }
    for (offset, text) in after.lines().enumerate() {
        lines.push(DiffLine::new(
            first_line.saturating_add(offset as u32),
            DiffLineKind::Added,
            text.to_owned(),
        ));
    }
    lines
}

/// Where a hunk is in its review. `progress` is linear time in `0..=1`; the scene applies
/// `moonset`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum HunkPhase {
    Pending,
    Conflicted,
    Accepting {
        progress: f32,
    },
    Accepted,
    Rejecting {
        progress: f32,
    },
    /// Collapsed to its header, with a place to say why.
    Rejected,
}

impl HunkPhase {
    /// Opacity of the Harvest rail. Git added and removed colors never fade with it.
    pub fn rail_alpha(self, reduce_motion: bool) -> f32 {
        match self {
            Self::Pending | Self::Conflicted | Self::Rejecting { .. } => 1.0,
            Self::Accepting { progress } => 1.0 - moonset(progress, reduce_motion),
            Self::Accepted | Self::Rejected => 0.0,
        }
    }

    /// Share of the hunk's height still shown.
    pub fn body_scale(self, reduce_motion: bool) -> f32 {
        match self {
            Self::Rejecting { progress } => 1.0 - moonset(progress, reduce_motion),
            Self::Pending
            | Self::Conflicted
            | Self::Accepting { .. }
            | Self::Accepted
            | Self::Rejected => 1.0,
        }
    }

    pub fn is_decided(self) -> bool {
        matches!(
            self,
            Self::Accepting { .. } | Self::Accepted | Self::Rejecting { .. } | Self::Rejected
        )
    }
}

/// Which surface the hunk sits on. The editor card has its own panel-colored header and shadow;
/// in the Review tab the whole hunk is a panel-colored block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HunkSurface {
    Editor,
    Review,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffHunkScene {
    pub id: SharedString,
    pub agent: SharedString,
    pub agent_icon: Option<IconName>,
    pub show_avatar: bool,
    pub title: SharedString,
    pub stats: Option<(u32, u32)>,
    pub lines: Vec<DiffLine>,
    pub phase: HunkPhase,
    /// Only the selected hunk gets the solid Selene Accept.
    pub selected: bool,
    pub reduce_motion: bool,
    /// Set once the hunk is rejected.
    pub rejection: Option<RejectionScene>,
    /// Why to read it closely, and what notices when it is gone.
    pub reading: Option<HunkReading>,
}

/// Facts about a change that its lines do not show.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct HunkReading {
    pub reasons: Vec<SharedString>,
    pub evidence: Option<HunkEvidenceLine>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HunkEvidenceLine {
    /// A test failed without the change.
    pub proven: bool,
    pub line: SharedString,
    pub detail: Option<SharedString>,
}

/// What a rejected hunk says under its header.
#[derive(Clone, Debug, PartialEq)]
pub struct RejectionScene {
    /// The code the reason is kept for.
    pub symbol: SharedString,
    /// What became of the reason, once there is one.
    pub status: Option<SharedString>,
    pub failed: bool,
}

impl DiffHunkScene {
    pub fn rail_label(&self) -> String {
        format!("proposed by {}", self.agent)
    }
}

#[derive(Clone, Default)]
pub struct HunkHandlers {
    pub accept: Option<SceneHandler>,
    pub reject: Option<SceneHandler>,
    pub keep_mine: Option<SceneHandler>,
    pub take_agent: Option<SceneHandler>,
    pub select: Option<SceneHandler>,
    /// Clicking the title opens the session in the Review tab.
    pub open_review: Option<SceneHandler>,
    /// Brings a rejected hunk back.
    pub undo: Option<SceneHandler>,
    pub reason_input: Option<AnyView>,
}

fn scene_button(
    id: String,
    label: impl Into<SharedString>,
    style: ButtonStyle,
    handler: Option<SceneHandler>,
) -> Button {
    let ghost = matches!(style, ButtonStyle::Subtle);
    let button = Button::new(id, label)
        .style(style)
        .size(ButtonSize::Small)
        .label_size(LabelSize::Small);
    let button = if ghost {
        button.color(Color::Muted)
    } else {
        button
    };
    match handler {
        Some(handler) => button.on_click(move |_, window, cx| handler(window, cx)),
        None => button,
    }
}

/// The 32px hunk header: avatar 18, title, +/− stats, then Reject (ghost) and Accept (human, 24).
pub fn hunk_header(
    scene: &DiffHunkScene,
    handlers: &HunkHandlers,
    surface: HunkSurface,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    let decided = scene.phase.is_decided();
    let title_color = match (surface, decided) {
        (_, true) => colors.text_placeholder,
        (HunkSurface::Editor, false) => colors.text,
        (HunkSurface::Review, false) => colors.text_muted,
    };
    let mut header = h_flex()
        .id(SharedString::from(format!("{}-header", scene.id)))
        .role(Role::Group)
        .aria_label(scene.rail_label())
        .h(HUNK_HEADER_HEIGHT)
        .flex_none()
        .gap(px(8.0))
        .px(px(10.0))
        .font_ui(cx)
        .text_size(px(12.0))
        .line_height(px(20.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(title_color);
    if surface == HunkSurface::Editor {
        header = header.bg(cx.theme().moon().surface_panel);
    }
    if scene.show_avatar {
        header = header.child(
            AgentAvatar::new(
                SharedString::from(format!("{}-avatar", scene.id)),
                scene.agent.clone(),
            )
            .provider_icon(scene.agent_icon)
            .size(AgentAvatarSize::Custom(HUNK_AVATAR_SIZE)),
        );
    }
    let mut title = div()
        .id(SharedString::from(format!("{}-title", scene.id)))
        .min_w_0()
        .truncate()
        .child(scene.title.clone());
    if let Some(open_review) = handlers.open_review.clone() {
        title = title
            .cursor_pointer()
            .on_click(move |_, window, cx| open_review(window, cx));
    }
    header = header.child(title);
    if let Some((additions, deletions)) = scene.stats {
        header = header
            .child(
                div()
                    .font_buffer(cx)
                    .text_color(status.success)
                    .child(format!("+{additions}")),
            )
            .child(
                div()
                    .font_buffer(cx)
                    .text_color(status.error)
                    .child(format!("−{deletions}")),
            );
    }
    match scene.phase {
        HunkPhase::Accepting { .. } | HunkPhase::Accepted => {
            header = header.child(
                div()
                    .text_color(status.success)
                    .child(ui_text::text!("✓ accepted")),
            );
        }
        HunkPhase::Rejecting { .. } => {}
        HunkPhase::Rejected => {
            header = header
                .child(
                    div()
                        .flex_none()
                        .text_color(colors.text_placeholder)
                        .child(ui_text::text!("⊘ rejected")),
                )
                .child(div().ml_auto().flex_none().child(scene_button(
                    format!("{}-undo", scene.id),
                    ui_text::text!("Undo"),
                    ButtonStyle::Subtle,
                    handlers.undo.clone(),
                )));
        }
        HunkPhase::Pending => {
            let accept_style = if scene.selected {
                ButtonStyle::PrimaryHuman
            } else {
                ButtonStyle::Secondary
            };
            header = header.child(
                h_flex()
                    .ml_auto()
                    .flex_none()
                    .gap(px(6.0))
                    .child(scene_button(
                        format!("{}-reject", scene.id),
                        ui_text::text!("Reject ⌘⇧⌫"),
                        ButtonStyle::Subtle,
                        handlers.reject.clone(),
                    ))
                    .child(scene_button(
                        format!("{}-accept", scene.id),
                        ui_text::text!("Accept ⌘Y"),
                        accept_style,
                        handlers.accept.clone(),
                    )),
            );
        }
        HunkPhase::Conflicted => {
            let keep_style = if scene.selected {
                ButtonStyle::PrimaryHuman
            } else {
                ButtonStyle::Secondary
            };
            header = header.child(
                h_flex()
                    .ml_auto()
                    .flex_none()
                    .gap(px(6.0))
                    .child(scene_button(
                        format!("{}-take-agent", scene.id),
                        ui_text::text!("Take agent's"),
                        ButtonStyle::Subtle,
                        handlers.take_agent.clone(),
                    ))
                    .child(scene_button(
                        format!("{}-keep-mine", scene.id),
                        ui_text::text!("Keep mine"),
                        keep_style,
                        handlers.keep_mine.clone(),
                    )),
            );
        }
    }
    header.into_any_element()
}

/// One 20px code row: rail 2 · line number 36 · sign 14 · text.
pub fn diff_line_row(
    hunk_id: &SharedString,
    index: usize,
    line: &DiffLine,
    rail: Hsla,
    agent: &SharedString,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    let (background, sign_color) = match line.kind {
        DiffLineKind::Context => (None, colors.text),
        DiffLineKind::Added => (Some(status.created_background), status.created),
        DiffLineKind::Removed => (Some(status.deleted_background), status.deleted),
    };
    let changed = line.kind != DiffLineKind::Context;
    let mut rail_cell = div()
        .id(SharedString::from(format!("{hunk_id}-rail-{index}")))
        .w(HUNK_RAIL_WIDTH)
        .h_full()
        .flex_none();
    if changed {
        rail_cell = rail_cell
            .bg(rail)
            .role(Role::Mark)
            .aria_label(format!("proposed by {agent}"));
    }
    h_flex()
        .id(SharedString::from(format!("{hunk_id}-line-{index}")))
        .role(Role::ListItem)
        .aria_label(line.accessible_label())
        .h(HUNK_LINE_HEIGHT)
        .flex_none()
        .w_full()
        .font_buffer(cx)
        .text_size(px(12.0))
        .line_height(HUNK_LINE_HEIGHT)
        .text_color(colors.text)
        .when_some(background, |row, background| row.bg(background))
        .child(rail_cell)
        .child(
            div()
                .w(HUNK_LINE_NUMBER_WIDTH)
                .flex_none()
                .pr(px(6.0))
                .text_right()
                .text_color(colors.editor_line_number)
                .child(line.number.to_string()),
        )
        .child(
            div()
                .w(HUNK_SIGN_WIDTH)
                .flex_none()
                .text_color(sign_color)
                .child(line.kind.sign()),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .child(line.text.clone()),
        )
        .into_any_element()
}

/// A whole hunk: header plus code rows. Cells of the DiffHunk card are this function with
/// [`HunkSurface::Editor`] and a different [`HunkPhase`].
pub fn diff_hunk(
    scene: &DiffHunkScene,
    handlers: &HunkHandlers,
    surface: HunkSurface,
    cx: &App,
) -> AnyElement {
    let moon = cx.theme().moon();
    let rail = moon
        .diff_agent
        .opacity(scene.phase.rail_alpha(scene.reduce_motion));
    let scale = scene.phase.body_scale(scene.reduce_motion).clamp(0.0, 1.0);
    let rows_height = HUNK_LINE_HEIGHT * scene.lines.len() as f32;
    let mut rows = v_flex()
        .id(SharedString::from(format!("{}-lines", scene.id)))
        .role(Role::List)
        .w_full()
        .overflow_hidden();
    if scale < 1.0 {
        rows = rows.h(rows_height * scale);
    }
    for (index, line) in scene.lines.iter().enumerate() {
        rows = rows.child(diff_line_row(
            &scene.id,
            index,
            line,
            rail,
            &scene.agent,
            cx,
        ));
    }
    let mut hunk = v_flex()
        .id(scene.id.clone())
        .rounded(HUNK_RADIUS)
        .overflow_hidden()
        .opacity(0.4 + 0.6 * scale);
    hunk = match surface {
        HunkSurface::Editor => hunk
            .w(DIFF_HUNK_CARD_WIDTH)
            .bg(cx.theme().colors().editor_background)
            .shadow(ElevationIndex::Surface.shadow(cx)),
        HunkSurface::Review => hunk.w_full().bg(moon.surface_panel),
    };
    if let Some(select) = handlers.select.clone() {
        hunk = hunk.on_click(move |_, window, cx| select(window, cx));
    }
    hunk.child(hunk_header(scene, handlers, surface, cx))
        .when_some(
            scene.reading.as_ref().filter(|_| !scene.phase.is_decided()),
            |hunk, reading| hunk.child(hunk_reading(&scene.id, reading, cx)),
        )
        .child(rows)
        .when_some(scene.rejection.as_ref(), |hunk, rejection| {
            hunk.child(rejection_details(scene, rejection, handlers, cx))
        })
        .into_any_element()
}

fn hunk_reading(hunk_id: &SharedString, reading: &HunkReading, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    let line = |index: usize, mark: &'static str, color: Hsla, text: SharedString| {
        h_flex()
            .id(SharedString::from(format!("{hunk_id}-reading-{index}")))
            .role(Role::Note)
            .aria_label(text.clone())
            .items_start()
            .gap(px(6.0))
            .child(
                div()
                    .w(px(12.0))
                    .flex_none()
                    .text_center()
                    .text_color(color)
                    .child(mark),
            )
            .child(div().min_w_0().child(text))
    };
    v_flex()
        .gap(px(2.0))
        .px(px(10.0))
        .pb(px(8.0))
        .text_size(px(12.0))
        .line_height(px(18.0))
        .text_color(colors.text_muted)
        .children(
            reading
                .reasons
                .iter()
                .enumerate()
                .map(|(index, reason)| line(index, "▲", status.warning, reason.clone())),
        )
        .when_some(reading.evidence.as_ref(), |block, evidence| {
            let (mark, color) = if evidence.proven {
                ("●", status.success)
            } else {
                ("○", colors.text_placeholder)
            };
            block
                .child(line(
                    reading.reasons.len(),
                    mark,
                    color,
                    evidence.line.clone(),
                ))
                .when_some(evidence.detail.clone(), |block, detail| {
                    block.child(
                        div()
                            .pl(px(18.0))
                            .text_size(px(11.0))
                            .line_height(px(16.0))
                            .text_color(colors.text_placeholder)
                            .child(detail),
                    )
                })
        })
        .into_any_element()
}

fn rejection_details(
    scene: &DiffHunkScene,
    rejection: &RejectionScene,
    handlers: &HunkHandlers,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    // The code font marks the symbol, so the sentence is drawn in three parts.
    let note = h_flex()
        .flex_wrap()
        .gap_x(px(4.0))
        .child(ui_text::text!("Moon shows your reason to agents that edit"))
        .child(div().font_buffer(cx).child(rejection.symbol.clone()))
        .child(ui_text::text!(
            "again. You can remove it later from the code graph."
        ));
    v_flex()
        .gap(px(6.0))
        .px(px(10.0))
        .pb(px(8.0))
        .when_some(handlers.reason_input.clone(), |details, input| {
            details.child(
                h_flex()
                    .id(SharedString::from(format!("{}-reason", scene.id)))
                    .h(px(26.0))
                    .px(px(8.0))
                    .rounded(px(6.0))
                    .border_1()
                    .border_color(moon.border_control)
                    .bg(moon.surface_sunken)
                    .child(div().flex_1().min_w_0().child(input)),
            )
        })
        .child(
            v_flex()
                .text_size(px(11.0))
                .line_height(px(16.0))
                .text_color(colors.text_placeholder)
                .child(note)
                .when_some(rejection.status.clone(), |details, status| {
                    details.child(
                        div()
                            .id(SharedString::from(format!("{}-reason-status", scene.id)))
                            .role(Role::Status)
                            .aria_label(status.clone())
                            .when(rejection.failed, |line| {
                                line.text_color(cx.theme().status().error)
                            })
                            .child(status),
                    )
                }),
        )
        .into_any_element()
}

/// The glyph in front of a file in the Review tab's file column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileMark {
    /// `◐` in Harvest: the file still has hunks to decide.
    Pending,
    /// `✓` in success: every hunk is decided and the file kept agent changes.
    Accepted,
    /// Every hunk was rejected, so nothing of the agent's is left in the file.
    None,
}

impl FileMark {
    pub fn glyph(self) -> &'static str {
        match self {
            Self::Pending => "◐",
            Self::Accepted => "✓",
            Self::None => "",
        }
    }

    pub fn spoken(self) -> &'static str {
        match self {
            Self::Pending => "pending review",
            Self::Accepted => "accepted",
            Self::None => "rejected",
        }
    }
}

/// The right-aligned mono text of a file row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileRowStatus {
    Accepted,
    /// The selected file shows which hunk is in front: "1 of 2".
    Position {
        current: usize,
        total: usize,
    },
    Stats {
        additions: u32,
        deletions: u32,
    },
    Empty,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReviewFileRow {
    pub name: SharedString,
    pub mark: FileMark,
    pub status: FileRowStatus,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct ReviewStats {
    pub files: usize,
    pub additions: u32,
    pub deletions: u32,
    /// Trailing note such as "tests passed", when the session reports one.
    pub note: Option<SharedString>,
}

impl ReviewStats {
    pub fn files_label(&self) -> String {
        if self.files == 1 {
            ui_text::text!("1 file").to_string()
        } else {
            ui_text::text!("{count} files", count = self.files).to_string()
        }
    }

    /// The header stats as one string: "4 files · +57 −3 · tests passed".
    pub fn label(&self) -> String {
        let mut label = format!(
            "{} · +{} −{}",
            self.files_label(),
            self.additions,
            self.deletions
        );
        if let Some(note) = &self.note {
            label.push_str(" · ");
            label.push_str(note);
        }
        label
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReviewTurnRow {
    pub number: u32,
    pub title: SharedString,
    pub additions: u32,
    pub deletions: u32,
    /// Without a checkpoint the turn's files cannot go back.
    pub checkpointed: bool,
    pub selected: bool,
}

/// The session's turns under the file list.
#[derive(Clone, Debug, PartialEq, Default)]
pub struct ReviewTurns {
    pub rows: Vec<ReviewTurnRow>,
    /// Why there are no turns, or no checkpoints.
    pub notice: Option<SharedString>,
    /// The turn that a rewind goes back to the start of.
    pub rewind_to: Option<u32>,
    /// The start of the turn that the last rewind went back to, while that can be undone.
    pub undo_rewind_to: Option<u32>,
}

impl ReviewTurns {
    pub fn checkpoints_label(&self) -> SharedString {
        match self.rows.iter().filter(|row| row.checkpointed).count() {
            1 => ui_text::text!("1 checkpoint"),
            count => ui_text::text!("{count} checkpoints", count = count),
        }
    }
}

/// What the main column shows under the header.
#[derive(Clone, Debug, PartialEq)]
pub enum ReviewBody {
    Hunks(Vec<DiffHunkScene>),
    /// Every file's hunks, those that deserve the most attention first.
    Sections(Vec<ReviewSection>),
    /// The selected turn has nothing to show.
    Turn(SharedString),
    /// Nothing was changed by an agent.
    Empty,
    /// Every hunk is decided.
    Complete,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReviewSection {
    pub heading: SharedString,
    pub count: usize,
    /// What a folded section holds.
    pub note: Option<SharedString>,
    pub folded: bool,
    pub hunks: Vec<DiffHunkScene>,
    /// Hunks left out so that the tab stays quick.
    pub hidden: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckTone {
    Quiet,
    Good,
    Caution,
    Bad,
}

/// What Moon's own check of the turn showed.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckScene {
    pub tone: CheckTone,
    pub headline: SharedString,
    pub details: Vec<SharedString>,
    pub run_label: SharedString,
    pub settings_label: SharedString,
    pub order_label: SharedString,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReviewTabScene {
    pub agent: SharedString,
    pub agent_icon: Option<IconName>,
    pub files: Vec<ReviewFileRow>,
    pub turns: Option<ReviewTurns>,
    pub title: SharedString,
    pub stats: ReviewStats,
    /// The agent's own explanation. The block is left out when the agent gave none.
    pub why: Option<SharedString>,
    /// How the checks of the turn went.
    pub check: Option<SharedString>,
    /// Moon's own check, in a copy of the project.
    pub verdict: Option<CheckScene>,
    pub body: ReviewBody,
    pub error: Option<SharedString>,
    pub hints: Vec<SharedString>,
    pub batch_actions_enabled: bool,
}

impl ReviewTabScene {
    pub fn default_hints() -> Vec<SharedString> {
        vec![
            ui_text::text!("J / K next · previous hunk"),
            ui_text::text!("⌘Y accept"),
            ui_text::text!("⌘⇧⌫ reject"),
            ui_text::text!("E edit hunk"),
            ui_text::text!("[ / ] previous · next turn"),
            ui_text::text!("C comment"),
            ui_text::text!("⌘Z undo"),
        ]
    }
}

#[derive(Clone, Default)]
pub struct ReviewHandlers {
    pub accept_all: Option<SceneHandler>,
    pub reject_all: Option<SceneHandler>,
    pub select_file: Vec<Option<SceneHandler>>,
    pub select_turn: Vec<Option<SceneHandler>>,
    pub rewind: Option<SceneHandler>,
    pub undo_rewind: Option<SceneHandler>,
    /// For the hunks of every section, in order.
    pub hunks: Vec<HunkHandlers>,
    pub sections: Vec<SectionHandlers>,
    pub check: CheckHandlers,
    pub scroll: Option<ScrollHandle>,
    pub undo: Option<SceneHandler>,
    pub commit: Option<SceneHandler>,
    pub close: Option<SceneHandler>,
}

#[derive(Clone, Default)]
pub struct SectionHandlers {
    pub accept: Option<SceneHandler>,
    pub toggle: Option<SceneHandler>,
    pub show_more: Option<SceneHandler>,
}

/// A button is there only when it has something to do.
#[derive(Clone, Default)]
pub struct CheckHandlers {
    pub run: Option<SceneHandler>,
    pub send_failure: Option<SceneHandler>,
    pub try_changes: Option<SceneHandler>,
    pub stop_trying: Option<SceneHandler>,
    pub settings: Option<SceneHandler>,
    pub rules: Option<SceneHandler>,
    pub change_order: Option<SceneHandler>,
}

fn check_block(scene: &CheckScene, handlers: &CheckHandlers, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    let (mark, color) = match scene.tone {
        CheckTone::Quiet => ("◌", colors.text_placeholder),
        CheckTone::Good => ("✓", status.success),
        CheckTone::Caution => ("▲", status.warning),
        CheckTone::Bad => ("✕", status.error),
    };
    let button = |id: &'static str, label: SharedString, style, handler: &Option<SceneHandler>| {
        handler
            .clone()
            .map(|handler| scene_button(id.into(), label, style, Some(handler)))
    };
    v_flex()
        .id("review-verdict")
        .flex_none()
        .gap(px(6.0))
        .mx(px(20.0))
        .mt(px(12.0))
        .px(px(12.0))
        .py(px(10.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(colors.border_variant)
        .text_size(px(12.0))
        .line_height(px(18.0))
        .child(
            h_flex()
                .id("review-verdict-headline")
                .role(Role::Status)
                .aria_label(scene.headline.clone())
                .items_start()
                .gap(px(6.0))
                .child(div().flex_none().text_color(color).child(mark))
                .child(
                    div()
                        .min_w_0()
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.text)
                        .child(scene.headline.clone()),
                ),
        )
        .children(scene.details.iter().map(|detail| {
            div()
                .pl(px(18.0))
                .text_color(colors.text_muted)
                .child(detail.clone())
        }))
        .child(
            h_flex()
                .flex_wrap()
                .gap(px(6.0))
                .children(button(
                    "review-send-failure",
                    ui_text::text!("Send this to the agent"),
                    ButtonStyle::Secondary,
                    &handlers.send_failure,
                ))
                .children(button(
                    "review-run-check",
                    scene.run_label.clone(),
                    ButtonStyle::Secondary,
                    &handlers.run,
                ))
                .children(button(
                    "review-try-changes",
                    ui_text::text!("Try these changes"),
                    ButtonStyle::Secondary,
                    &handlers.try_changes,
                ))
                .children(button(
                    "review-stop-trying",
                    ui_text::text!("Stop"),
                    ButtonStyle::Secondary,
                    &handlers.stop_trying,
                ))
                .children(button(
                    "review-check-settings",
                    scene.settings_label.clone(),
                    ButtonStyle::Subtle,
                    &handlers.settings,
                ))
                .children(button(
                    "review-rules",
                    ui_text::text!("Rules…"),
                    ButtonStyle::Subtle,
                    &handlers.rules,
                ))
                .children(button(
                    "review-change-order",
                    scene.order_label.clone(),
                    ButtonStyle::Subtle,
                    &handlers.change_order,
                )),
        )
        .into_any_element()
}

fn section_heading(
    index: usize,
    section: &ReviewSection,
    handlers: &SectionHandlers,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    h_flex()
        .id(("review-section", index))
        .role(Role::Heading)
        .aria_label(format!("{}, {}", section.heading, section.count))
        .flex_none()
        .pt(px(18.0))
        .gap(px(8.0))
        .text_size(px(12.0))
        .line_height(px(20.0))
        .child(
            div()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text)
                .child(section.heading.clone()),
        )
        .child(
            div()
                .font_buffer(cx)
                .text_color(colors.text_placeholder)
                .child(section.count.to_string()),
        )
        .when_some(section.note.clone(), |heading, note| {
            heading.child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(colors.text_muted)
                    .child(note),
            )
        })
        .child(
            h_flex()
                .ml_auto()
                .flex_none()
                .gap(px(6.0))
                .when_some(handlers.toggle.clone(), |buttons, toggle| {
                    buttons.child(scene_button(
                        format!("review-section-toggle-{index}"),
                        if section.folded {
                            ui_text::text!("Show")
                        } else {
                            ui_text::text!("Fold")
                        },
                        ButtonStyle::Subtle,
                        Some(toggle),
                    ))
                })
                .when_some(handlers.accept.clone(), |buttons, accept| {
                    buttons.child(scene_button(
                        format!("review-section-accept-{index}"),
                        ui_text::text!("Accept these {count}", count = section.count),
                        ButtonStyle::Subtle,
                        Some(accept),
                    ))
                }),
        )
        .into_any_element()
}

fn file_row(
    index: usize,
    row: &ReviewFileRow,
    handler: Option<SceneHandler>,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    let moon = cx.theme().moon();
    let mark_color = match row.mark {
        FileMark::Pending => moon.accent_agent,
        FileMark::Accepted => status.success,
        FileMark::None => colors.text_placeholder,
    };
    let status_cell = match row.status {
        FileRowStatus::Accepted => div()
            .text_color(status.success)
            .child(ui_text::text!("accepted"))
            .into_any_element(),
        FileRowStatus::Position { current, total } => div()
            .child(ui_text::text!(
                "{current} of {total}",
                current = current,
                total = total
            ))
            .into_any_element(),
        FileRowStatus::Stats {
            additions,
            deletions,
        } => h_flex()
            .gap(px(4.0))
            .when(additions > 0 || deletions == 0, |cell| {
                cell.child(
                    div()
                        .text_color(status.success)
                        .child(format!("+{additions}")),
                )
            })
            .when(deletions > 0, |cell| {
                cell.child(
                    div()
                        .text_color(status.error)
                        .child(format!("−{deletions}")),
                )
            })
            .into_any_element(),
        FileRowStatus::Empty => div().into_any_element(),
    };
    let mut element = h_flex()
        .id(("review-file", index))
        .role(Role::ListItem)
        .aria_label(format!("{}, {}", row.name, row.mark.spoken()))
        .h(REVIEW_FILE_ROW_HEIGHT)
        .flex_none()
        .gap(px(8.0))
        .px(px(16.0))
        .text_size(px(13.0))
        .text_color(if row.selected {
            colors.text
        } else {
            colors.text_muted
        })
        .when(row.selected, |element| {
            element.bg(colors.ghost_element_selected)
        })
        .child(
            div()
                .w(px(12.0))
                .flex_none()
                .text_color(mark_color)
                .child(row.mark.glyph()),
        )
        .child(div().min_w_0().truncate().child(row.name.clone()))
        .child(
            div()
                .ml_auto()
                .flex_none()
                .font_buffer(cx)
                .text_size(px(11.0))
                .child(status_cell),
        );
    if let Some(handler) = handler {
        element = element
            .cursor_pointer()
            .on_click(move |_, window, cx| handler(window, cx));
    }
    element.into_any_element()
}

fn turn_row(
    index: usize,
    row: &ReviewTurnRow,
    handler: Option<SceneHandler>,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    let mut label = ui_text::text!(
        "Turn {number}, {title}",
        number = row.number,
        title = row.title
    )
    .to_string();
    if !row.checkpointed {
        label.push_str(", ");
        label.push_str(&ui_text::text!("no checkpoint"));
    }
    h_flex()
        .id(("review-turn", index))
        .role(Role::ListItem)
        .aria_label(label)
        .aria_selected(row.selected)
        .h(REVIEW_FILE_ROW_HEIGHT)
        .flex_none()
        .gap(px(8.0))
        .px(px(16.0))
        .text_size(px(13.0))
        .text_color(if row.selected {
            colors.text
        } else {
            colors.text_muted
        })
        .when(row.selected, |element| {
            element.bg(colors.ghost_element_selected)
        })
        .child(
            div()
                .w(px(14.0))
                .flex_none()
                .text_center()
                .font_buffer(cx)
                .text_size(px(11.0))
                .text_color(colors.text_placeholder)
                .child(row.number.to_string()),
        )
        .child(div().min_w_0().truncate().child(row.title.clone()))
        .child(
            h_flex()
                .ml_auto()
                .flex_none()
                .gap(px(4.0))
                .font_buffer(cx)
                .text_size(px(11.0))
                .when(!row.checkpointed, |stats| {
                    stats.child(
                        div()
                            .text_color(colors.text_placeholder)
                            .child(ui_text::text!("no checkpoint")),
                    )
                })
                .when(row.additions > 0, |stats| {
                    stats.child(
                        div()
                            .text_color(status.success)
                            .child(format!("+{}", row.additions)),
                    )
                })
                .when(row.deletions > 0 && row.additions == 0, |stats| {
                    stats.child(
                        div()
                            .text_color(status.error)
                            .child(format!("−{}", row.deletions)),
                    )
                }),
        )
        .when_some(handler, |element, handler| {
            element
                .cursor_pointer()
                .on_click(move |_, window, cx| handler(window, cx))
        })
        .into_any_element()
}

fn turns_section(turns: &ReviewTurns, handlers: &ReviewHandlers, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let mut section = v_flex()
        .id("review-turns")
        .role(Role::List)
        .aria_label(ui_text::text!("Turns"))
        .flex_none()
        .child(
            h_flex()
                .justify_between()
                .px(px(16.0))
                .pt(px(14.0))
                .pb(px(6.0))
                .text_size(px(11.0))
                .line_height(px(16.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(colors.text_placeholder)
                .child(ui_text::text!("Turns"))
                .when(!turns.rows.is_empty(), |label| {
                    label.child(turns.checkpoints_label())
                }),
        );
    for (index, row) in turns.rows.iter().enumerate() {
        let handler = handlers.select_turn.get(index).cloned().flatten();
        section = section.child(turn_row(index, row, handler, cx));
    }
    if let Some(notice) = &turns.notice {
        section = section.child(
            div()
                .id("review-turns-notice")
                .role(Role::Status)
                .aria_label(notice.clone())
                .px(px(16.0))
                .py(px(4.0))
                .text_size(px(11.0))
                .line_height(px(16.0))
                .text_color(colors.text_placeholder)
                .child(notice.clone()),
        );
    }
    if let Some(turn) = turns.rewind_to {
        section = section.child(h_flex().mx(px(16.0)).mt(px(6.0)).child(scene_button(
            "review-rewind".into(),
            ui_text::text!("Rewind to before turn {turn}", turn = turn),
            ButtonStyle::Subtle,
            handlers.rewind.clone(),
        )));
    }
    if let Some(turn) = turns.undo_rewind_to {
        section = section.child(h_flex().mx(px(16.0)).mt(px(2.0)).child(scene_button(
            "review-undo-rewind".into(),
            ui_text::text!("Undo rewind to before turn {turn}", turn = turn),
            ButtonStyle::Subtle,
            handlers.undo_rewind.clone(),
        )));
    }
    section.into_any_element()
}

fn batch_button(
    id: &'static str,
    label: SharedString,
    keys: &'static str,
    style: ButtonStyle,
    enabled: bool,
    handler: Option<SceneHandler>,
) -> AnyElement {
    let ghost = matches!(style, ButtonStyle::Subtle);
    let mut button = Button::new(id, label)
        .style(style)
        .size(ButtonSize::Default)
        .disabled(!enabled);
    if ghost {
        button = button.color(Color::Muted);
    }
    if let Some(handler) = handler {
        button = button.on_click(move |_, window, cx| handler(window, cx));
    }
    h_flex()
        .gap(px(6.0))
        .child(button)
        .child(Kbd::new(keys))
        .into_any_element()
}

/// The whole Review tab: file column 280, header, Why block, hunk list and key hints.
pub fn review_tab(
    scene: &ReviewTabScene,
    handlers: &ReviewHandlers,
    comment_slot: Option<AnyElement>,
    cx: &App,
) -> AnyElement {
    let colors = cx.theme().colors();
    let status = cx.theme().status();
    let moon = cx.theme().moon();

    let mut file_column = v_flex()
        .id("review-files")
        .role(Role::List)
        .aria_label(ui_text::text!("Changed files"))
        .w(px(REVIEW_FILE_COLUMN_WIDTH))
        .flex_none()
        .h_full()
        .py(px(16.0))
        .overflow_y_scroll()
        .bg(moon.surface_panel)
        .child(
            h_flex()
                .gap(px(8.0))
                .px(px(16.0))
                .pb(px(12.0))
                .child(
                    AgentAvatar::new("review-session-avatar", scene.agent.clone())
                        .provider_icon(scene.agent_icon)
                        .size(AgentAvatarSize::Custom(REVIEW_SESSION_AVATAR_SIZE)),
                )
                .child(
                    div()
                        .text_size(px(13.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(colors.text)
                        .child(ui_text::text!("Changes by {agent}", agent = scene.agent)),
                ),
        );
    for (index, row) in scene.files.iter().enumerate() {
        let handler = handlers.select_file.get(index).cloned().flatten();
        file_column = file_column.child(file_row(index, row, handler, cx));
    }
    if let Some(turns) = &scene.turns {
        file_column = file_column.child(turns_section(turns, handlers, cx));
    }

    let mut stats = h_flex()
        .id("review-stats")
        .aria_label(scene.stats.label())
        .gap(px(4.0))
        .text_size(px(12.0))
        .text_color(colors.text_placeholder)
        .child(format!("{} ·", scene.stats.files_label()))
        .child(
            div()
                .text_color(status.success)
                .child(format!("+{}", scene.stats.additions)),
        )
        .child(
            div()
                .text_color(status.error)
                .child(format!("−{}", scene.stats.deletions)),
        );
    if let Some(note) = &scene.stats.note {
        stats = stats.child(format!("· {note}"));
    }

    let top = h_flex()
        .flex_none()
        .gap(px(10.0))
        .px(px(20.0))
        .py(px(14.0))
        .border_b_1()
        .border_color(colors.border_variant)
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(px(16.0))
                .line_height(px(24.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text)
                .child(scene.title.clone()),
        )
        .child(stats)
        .child(
            h_flex()
                .ml_auto()
                .flex_none()
                .gap(px(8.0))
                .child(batch_button(
                    "review-reject-all",
                    ui_text::text!("Reject all"),
                    "⌥⌘⌫",
                    ButtonStyle::Subtle,
                    scene.batch_actions_enabled,
                    handlers.reject_all.clone(),
                ))
                .child(batch_button(
                    "review-accept-all",
                    ui_text::text!("Accept all"),
                    "⌥⌘Y",
                    ButtonStyle::Secondary,
                    scene.batch_actions_enabled,
                    handlers.accept_all.clone(),
                )),
        );

    let mut main = v_flex().flex_1().min_w_0().h_full().child(top);
    if let Some(error) = &scene.error {
        main = main.child(
            div()
                .id("review-error")
                .role(Role::Alert)
                .aria_label(error.clone())
                .mx(px(20.0))
                .mt(px(12.0))
                .text_size(px(12.0))
                .text_color(status.error)
                .child(error.clone()),
        );
    }
    if scene.why.is_some() || scene.check.is_some() {
        main = main.child(
            v_flex()
                .id("review-why")
                .flex_none()
                .gap(px(4.0))
                .mx(px(20.0))
                .mt(px(12.0))
                .when(scene.verdict.is_none(), |block| block.mb(px(12.0)))
                .px(px(12.0))
                .py(px(10.0))
                .rounded(px(6.0))
                .bg(moon.accent_agent_subtle)
                .text_size(px(12.0))
                .text_color(colors.text_muted)
                .when_some(scene.why.clone(), |block, why| {
                    block.child(
                        h_flex()
                            .items_start()
                            .gap(px(4.0))
                            .child(
                                div()
                                    .flex_none()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(moon.accent_agent_text)
                                    .child(ui_text::text!("Why:")),
                            )
                            .child(div().min_w_0().child(why)),
                    )
                })
                .when_some(scene.check.clone(), |block, check| {
                    block.child(
                        div()
                            .id("review-check")
                            .role(Role::Status)
                            .aria_label(check.clone())
                            .text_color(colors.text_placeholder)
                            .child(check),
                    )
                }),
        );
    }

    if let Some(verdict) = &scene.verdict {
        main = main.child(check_block(verdict, &handlers.check, cx));
    }

    let mut list = v_flex()
        .id("review-hunks")
        .when_some(handlers.scroll.as_ref(), |list, scroll| {
            list.track_scroll(scroll)
        })
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .px(px(20.0))
        .pb(px(16.0));
    match &scene.body {
        ReviewBody::Hunks(hunks) => {
            let no_handlers = HunkHandlers::default();
            for (index, hunk) in hunks.iter().enumerate() {
                let hunk_handlers = handlers.hunks.get(index).unwrap_or(&no_handlers);
                list = list.child(div().pt(px(16.0)).child(diff_hunk(
                    hunk,
                    hunk_handlers,
                    HunkSurface::Review,
                    cx,
                )));
            }
        }
        ReviewBody::Sections(sections) => {
            let no_handlers = HunkHandlers::default();
            let no_section_handlers = SectionHandlers::default();
            let mut hunk_handlers = handlers.hunks.iter();
            for (index, section) in sections.iter().enumerate() {
                let section_handlers = handlers.sections.get(index).unwrap_or(&no_section_handlers);
                list = list.child(section_heading(index, section, section_handlers, cx));
                for hunk in &section.hunks {
                    let handlers = hunk_handlers.next().unwrap_or(&no_handlers);
                    list = list.child(div().pt(px(12.0)).child(diff_hunk(
                        hunk,
                        handlers,
                        HunkSurface::Review,
                        cx,
                    )));
                }
                if section.hidden > 0 {
                    list = list.child(h_flex().pt(px(12.0)).child(scene_button(
                        format!("review-section-more-{index}"),
                        ui_text::text!("Show {count} more", count = section.hidden),
                        ButtonStyle::Secondary,
                        section_handlers.show_more.clone(),
                    )));
                }
            }
        }
        ReviewBody::Turn(message) => {
            list = list.child(
                div()
                    .id("review-turn-empty")
                    .role(Role::Status)
                    .aria_label(message.clone())
                    .pt(px(16.0))
                    .text_size(px(13.0))
                    .text_color(colors.text_muted)
                    .child(message.clone()),
            );
        }
        ReviewBody::Empty => {
            list = list.child(
                ui::EmptyState::new(ui_text::text!(
                    id = "empty.review.title",
                    "Nothing to review"
                ))
                .illustration(ui::EmptyStateIllustration::Crescent)
                .subtitle(ui_text::text!("Agent changes will appear here.")),
            );
        }
        ReviewBody::Complete => {
            let mut actions = h_flex().gap(px(8.0));
            if let Some(undo) = handlers.undo.clone() {
                actions = actions.child(
                    Button::new("review-undo", ui_text::text!("Undo last review"))
                        .style(ButtonStyle::Subtle)
                        .color(Color::Muted)
                        .size(ButtonSize::Small)
                        .label_size(LabelSize::Small)
                        .on_click(move |_, window, cx| undo(window, cx)),
                );
            }
            if let Some(commit) = handlers.commit.clone() {
                actions = actions.child(
                    Button::new("review-commit", ui_text::text!("Commit…"))
                        .style(ButtonStyle::Secondary)
                        .size(ButtonSize::Small)
                        .label_size(LabelSize::Small)
                        .on_click(move |_, window, cx| commit(window, cx)),
                );
            }
            list = list.child(
                v_flex()
                    .pt(px(16.0))
                    .gap(px(12.0))
                    .child(
                        div()
                            .text_size(px(13.0))
                            .text_color(colors.text_muted)
                            .child(ui_text::text!("Review complete.")),
                    )
                    .child(actions),
            );
        }
    }
    main = main.child(list);
    if let Some(comment_slot) = comment_slot {
        main = main.child(comment_slot);
    }

    let mut footer = h_flex()
        .flex_none()
        .gap(px(16.0))
        .px(px(20.0))
        .py(px(10.0))
        .border_t_1()
        .border_color(colors.border_variant)
        .text_size(px(11.0))
        .font_weight(FontWeight::MEDIUM)
        .text_color(colors.text_placeholder);
    for hint in &scene.hints {
        footer = footer.child(div().flex_none().child(hint.clone()));
    }
    if let Some(close) = handlers.close.clone() {
        footer = footer.child(
            div().ml_auto().child(
                Button::new("review-close", ui_text::text!("Close"))
                    .style(ButtonStyle::Subtle)
                    .color(Color::Muted)
                    .size(ButtonSize::Compact)
                    .label_size(LabelSize::XSmall)
                    .on_click(move |_, window, cx| close(window, cx)),
            ),
        );
    }
    main = main.child(footer);

    h_flex()
        .size_full()
        .items_start()
        .font_ui(cx)
        .bg(colors.editor_background)
        .text_color(colors.text)
        .child(file_column)
        .child(main)
        .into_any_element()
}

/// Fixture for the DiffHunk card: `client.rs · hunk 1 of 2`, +3 −1, with context rows 43 and 47.
pub fn diff_hunk_fixture(phase: HunkPhase) -> DiffHunkScene {
    DiffHunkScene {
        id: "diff-hunk-fixture".into(),
        agent: "Claude".into(),
        agent_icon: Some(IconName::AgentClaude),
        show_avatar: true,
        title: "client.rs · hunk 1 of 2".into(),
        stats: Some((3, 1)),
        lines: vec![
            DiffLine::new(
                43,
                DiffLineKind::Context,
                "pub async fn send(&self, req: Request) -> Result<Response> {",
            ),
            DiffLine::new(
                44,
                DiffLineKind::Removed,
                "    self.inner.execute(req).await",
            ),
            DiffLine::new(
                44,
                DiffLineKind::Added,
                "    let policy = RetryPolicy::exponential(3, Duration::from_millis(200));",
            ),
            DiffLine::new(
                45,
                DiffLineKind::Added,
                "    policy.run(|| self.inner.execute(req.clone()))",
            ),
            DiffLine::new(
                46,
                DiffLineKind::Added,
                "        .await.context(\"request failed after retries\")",
            ),
            DiffLine::new(47, DiffLineKind::Context, "}"),
        ],
        phase,
        selected: true,
        reduce_motion: false,
        rejection: None,
        reading: None,
    }
}

/// Fixture for the ReviewTab card: "Add retry to HTTP client", four files, one accepted hunk and
/// one selected pending hunk.
pub fn review_tab_fixture() -> ReviewTabScene {
    let file = |name: &'static str, mark, status, selected| ReviewFileRow {
        name: name.into(),
        mark,
        status,
        selected,
    };
    ReviewTabScene {
        agent: "Claude".into(),
        agent_icon: Some(IconName::AgentClaude),
        files: vec![
            file(
                "Cargo.toml",
                FileMark::Accepted,
                FileRowStatus::Accepted,
                false,
            ),
            file(
                "client.rs",
                FileMark::Pending,
                FileRowStatus::Position {
                    current: 1,
                    total: 2,
                },
                true,
            ),
            file(
                "retry.rs",
                FileMark::Pending,
                FileRowStatus::Stats {
                    additions: 14,
                    deletions: 0,
                },
                false,
            ),
            file(
                "tests/retry.rs",
                FileMark::Pending,
                FileRowStatus::Stats {
                    additions: 22,
                    deletions: 0,
                },
                false,
            ),
        ],
        turns: None,
        title: "Add retry to HTTP client".into(),
        stats: ReviewStats {
            files: 4,
            additions: 57,
            deletions: 3,
            note: Some("tests passed".into()),
        },
        why: Some(
            "network errors on flaky Wi-Fi made send fail on the first try. Retries 3 times, 200ms → 800ms."
                .into(),
        ),
        check: None,
        verdict: None,
        body: ReviewBody::Hunks(vec![
            DiffHunkScene {
                id: "review-hunk-1".into(),
                agent: "Claude".into(),
                agent_icon: Some(IconName::AgentClaude),
                show_avatar: false,
                title: "client.rs · hunk 1 · use statements".into(),
                stats: None,
                lines: vec![DiffLine::new(
                    3,
                    DiffLineKind::Added,
                    "use crate::retry::RetryPolicy;",
                )],
                phase: HunkPhase::Accepted,
                selected: false,
                reduce_motion: false,
                rejection: None,
                reading: None,
            },
            DiffHunkScene {
                id: "review-hunk-2".into(),
                agent: "Claude".into(),
                agent_icon: Some(IconName::AgentClaude),
                show_avatar: false,
                title: "client.rs · hunk 2 · fn send".into(),
                stats: None,
                lines: vec![
                    DiffLine::new(
                        44,
                        DiffLineKind::Removed,
                        "    self.inner.execute(req).await",
                    ),
                    DiffLine::new(
                        44,
                        DiffLineKind::Added,
                        "    let policy = RetryPolicy::exponential(3, Duration::from_millis(200));",
                    ),
                    DiffLine::new(
                        45,
                        DiffLineKind::Added,
                        "    policy.run(|| self.inner.execute(req.clone())).await",
                    ),
                ],
                phase: HunkPhase::Pending,
                selected: true,
                reduce_motion: false,
                rejection: None,
                reading: None,
            },
        ]),
        error: None,
        hints: vec![
            "J / K next · previous hunk".into(),
            "⌘Y accept".into(),
            "⌘⇧⌫ reject".into(),
            "E edit hunk".into(),
            "⌥⌘N ask follow-up".into(),
        ],
        batch_actions_enabled: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_sizes_match_the_design() {
        assert_eq!(REVIEW_FILE_COLUMN_WIDTH, 280.0);
        assert_eq!(HUNK_HEADER_HEIGHT, px(32.0));
        assert_eq!(HUNK_AVATAR_SIZE, px(18.0));
        assert_eq!(HUNK_RAIL_WIDTH, px(2.0));
        assert_eq!(HUNK_LINE_HEIGHT, px(20.0));
        assert_eq!(ButtonSize::Small.rems(), ui::rems_from_px(24.0_f32));
    }

    #[test]
    fn accept_fades_over_400ms_and_reject_collapses_over_240ms() {
        assert_eq!(accept_fade_duration(false), Duration::from_millis(400));
        assert_eq!(reject_collapse_duration(false), Duration::from_millis(240));
        assert_eq!(accept_fade_duration(false), MoonDuration::SLOW);
        assert_eq!(reject_collapse_duration(false), MoonDuration::SMOOTH);
    }

    #[test]
    fn reduce_motion_swaps_both_transitions_for_the_short_crossfade() {
        assert_eq!(accept_fade_duration(true), MoonDuration::REDUCED);
        assert_eq!(reject_collapse_duration(true), MoonDuration::REDUCED);
        let halfway = HunkPhase::Accepting { progress: 0.5 };
        assert_eq!(halfway.rail_alpha(true), 0.5);
        let collapsing = HunkPhase::Rejecting { progress: 0.25 };
        assert_eq!(collapsing.body_scale(true), 0.75);
    }

    #[test]
    fn the_undo_window_is_five_seconds_and_auto_close_two() {
        assert_eq!(UNDO_WINDOW, Duration::from_secs(5));
        assert_eq!(AUTO_CLOSE_DELAY, Duration::from_secs(2));
    }

    #[test]
    fn the_rail_fades_with_moonset_and_ends_at_zero() {
        assert_eq!(HunkPhase::Pending.rail_alpha(false), 1.0);
        assert_eq!(
            HunkPhase::Accepting { progress: 0.0 }.rail_alpha(false),
            1.0
        );
        assert_eq!(
            HunkPhase::Accepting { progress: 1.0 }.rail_alpha(false),
            0.0
        );
        assert_eq!(HunkPhase::Accepted.rail_alpha(false), 0.0);
        let eased = HunkPhase::Accepting { progress: 0.5 }.rail_alpha(false);
        let expected = 1.0 - MoonEasing::Moonset.curve()(0.5);
        assert!((eased - expected).abs() < f32::EPSILON);
        assert!(eased > 0.5, "moonset starts slowly, got {eased}");
        assert_eq!(
            HunkPhase::Rejecting { progress: 0.5 }.rail_alpha(false),
            1.0
        );
    }

    #[test]
    fn only_a_rejected_hunk_loses_height() {
        assert_eq!(HunkPhase::Pending.body_scale(false), 1.0);
        assert_eq!(
            HunkPhase::Accepting { progress: 0.7 }.body_scale(false),
            1.0
        );
        assert_eq!(
            HunkPhase::Rejecting { progress: 0.0 }.body_scale(false),
            1.0
        );
        assert_eq!(
            HunkPhase::Rejecting { progress: 1.0 }.body_scale(false),
            0.0
        );
    }

    #[test]
    fn transition_progress_is_clamped() {
        let duration = Duration::from_millis(400);
        assert_eq!(transition_progress(Duration::ZERO, duration), 0.0);
        assert_eq!(
            transition_progress(Duration::from_millis(200), duration),
            0.5
        );
        assert_eq!(transition_progress(Duration::from_secs(3), duration), 1.0);
        assert_eq!(transition_progress(Duration::ZERO, Duration::ZERO), 1.0);
    }

    #[test]
    fn header_stats_read_as_one_line() {
        let fixture = review_tab_fixture();
        assert_eq!(fixture.stats.label(), "4 files · +57 −3 · tests passed");
        let single = ReviewStats {
            files: 1,
            additions: 2,
            deletions: 0,
            note: None,
        };
        assert_eq!(single.label(), "1 file · +2 −0");
    }

    #[test]
    fn file_marks_use_the_half_moon_and_the_check() {
        assert_eq!(FileMark::Pending.glyph(), "◐");
        assert_eq!(FileMark::Accepted.glyph(), "✓");
        assert_eq!(FileMark::None.glyph(), "");
    }

    #[test]
    fn lines_are_spoken_with_added_and_removed() {
        let lines = diff_lines("old\n", "new\nnewer\n", 44);
        assert_eq!(
            lines
                .iter()
                .map(|line| (line.number, line.kind))
                .collect::<Vec<_>>(),
            vec![
                (44, DiffLineKind::Removed),
                (44, DiffLineKind::Added),
                (45, DiffLineKind::Added),
            ]
        );
        assert_eq!(lines[0].accessible_label(), "line 44 removed: old");
        assert_eq!(lines[1].accessible_label(), "line 44 added: new");
        assert_eq!(DiffLineKind::Removed.sign(), "−");
        assert_eq!(DiffLineKind::Added.sign(), "+");
        assert_eq!(
            diff_hunk_fixture(HunkPhase::Pending).rail_label(),
            "proposed by Claude"
        );
    }
}
