//! Shared building blocks of Project Panel v2 (spec 11 §2): the workspace switcher header, the
//! always-visible filter, scope chips, root headers with their summary pill, the row decoration
//! column and the footer. The live panel and the card scenes both render through these.

use git::status::GitSummary;
use gpui::{AnyElement, FontWeight, Hsla, Pixels, SharedString};
use theme_settings::ThemeSettings;
use ui::{
    EmptyState, EmptyStateIllustration, Kbd, PhaseLoader, PhaseLoaderVariant, SIDEBAR_ROW_HEIGHT,
    StatusGlyph, StatusGlyphKind, ToggleChip, prelude::*,
};

use settings::Settings as _;

/// Root headers are 28 tall and stick while scrolling.
pub const ROOT_HEADER_HEIGHT: Pixels = px(28.0);
/// The filter row is 28 tall and always visible.
pub const FILTER_HEIGHT: Pixels = px(28.0);
/// Children shown per folder before the "Show 500 more" row.
pub const FOLDER_PAGE_SIZE: usize = 500;
/// More roots than this collapse by default and roots with changes float up.
pub const COLLAPSE_ROOTS_ABOVE: usize = 6;
/// At most this many decorations per row; the rest go to the tooltip.
pub const MAX_ROW_DECORATIONS: usize = 2;

/// Which entries the filter keeps (spec 11 §2.2, "scope chips").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum FilterScope {
    #[default]
    All,
    Changed,
    Agent,
    Problems,
}

impl FilterScope {
    pub const ALL: [FilterScope; 4] = [Self::All, Self::Changed, Self::Agent, Self::Problems];

    pub fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Changed => "Changed",
            Self::Agent => "Agent",
            Self::Problems => "Problems",
        }
    }

    /// The footer's right text while the filter is on ("Changed only").
    pub fn footer_label(self) -> Option<String> {
        match self {
            Self::All => None,
            scope => Some(format!("{} only", scope.label())),
        }
    }
}

/// How the panel looks at the tree (spec 11 §2.3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PanelView {
    #[default]
    Tree,
    Packages,
    Changed,
}

impl PanelView {
    pub fn label(self) -> &'static str {
        match self {
            Self::Tree => "Tree",
            Self::Packages => "Packages",
            Self::Changed => "Changed",
        }
    }
}

/// Case-insensitive substring match on the file name; the filter searches names only.
pub fn filter_matches(file_name: &str, query: &str) -> bool {
    !query.is_empty() && file_name.to_lowercase().contains(&query.to_lowercase())
}

/// Byte ranges of the first match in `file_name`, for `HighlightedLabel`.
pub fn filter_highlight(file_name: &str, query: &str) -> Vec<usize> {
    if query.is_empty() {
        return Vec::new();
    }
    let lower_name = file_name.to_lowercase();
    let lower_query = query.to_lowercase();
    // Lowercasing can change byte lengths for non-ASCII; only highlight when it doesn't.
    if lower_name.len() != file_name.len() {
        return Vec::new();
    }
    match lower_name.find(&lower_query) {
        Some(start) => file_name
            .char_indices()
            .map(|(index, _)| index)
            .filter(|index| *index >= start && *index < start + lower_query.len())
            .collect(),
        None => Vec::new(),
    }
}

pub fn git_is_changed(summary: GitSummary) -> bool {
    summary.conflict > 0
        || summary.untracked > 0
        || summary.worktree.modified > 0
        || summary.worktree.added > 0
        || summary.worktree.deleted > 0
        || summary.index.modified > 0
        || summary.index.added > 0
        || summary.index.deleted > 0
}

/// The git letter of a file: letters, mono 10, never colouring the name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GitLetter {
    Modified,
    Added,
    Deleted,
    Conflict,
}

impl GitLetter {
    pub fn from_summary(summary: GitSummary) -> Option<Self> {
        if summary.conflict > 0 {
            Some(Self::Conflict)
        } else if summary.untracked > 0
            || (summary.index.added > 0 && summary.worktree.deleted == 0)
        {
            Some(Self::Added)
        } else if summary.worktree.deleted > 0 || summary.index.deleted > 0 {
            Some(Self::Deleted)
        } else if summary.worktree.modified > 0 || summary.index.modified > 0 {
            Some(Self::Modified)
        } else if summary.worktree.added > 0 {
            Some(Self::Added)
        } else {
            None
        }
    }

    pub fn letter(self) -> &'static str {
        match self {
            Self::Modified => "M",
            Self::Added => "A",
            Self::Deleted => "D",
            Self::Conflict => "C",
        }
    }

    pub fn spoken(self) -> &'static str {
        match self {
            Self::Modified => "modified",
            Self::Added => "added",
            Self::Deleted => "deleted",
            Self::Conflict => "conflict",
        }
    }

    pub fn color(self) -> Color {
        match self {
            Self::Modified => Color::Modified,
            Self::Added => Color::Created,
            Self::Deleted => Color::Deleted,
            Self::Conflict => Color::Error,
        }
    }
}

/// One mark in a row's decoration column.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RowDecoration {
    AgentWriting,
    Diagnostics {
        errors: usize,
        warnings: usize,
    },
    AgentUnreviewed,
    Git(GitLetter),
    /// A collapsed folder with changes below it.
    RollUp,
    /// An extension's mark: at most 2 characters, lowest priority.
    Extension {
        text: SharedString,
        tooltip: SharedString,
    },
}

impl RowDecoration {
    /// Lower is more important: agent writing › diagnostics › agent unreviewed › git › extension.
    pub fn priority(&self) -> u8 {
        match self {
            Self::AgentWriting => 0,
            Self::Diagnostics { .. } => 1,
            Self::AgentUnreviewed => 2,
            Self::Git(_) => 3,
            Self::RollUp => 4,
            Self::Extension { .. } => 5,
        }
    }

    pub fn spoken(&self) -> String {
        match self {
            Self::AgentWriting => "agent is writing".into(),
            Self::Diagnostics { errors, warnings } => match (errors, warnings) {
                (0, warnings) => format!("{warnings} warnings"),
                (1, _) => "1 error".into(),
                (errors, _) => format!("{errors} errors"),
            },
            Self::AgentUnreviewed => "changed by an agent, not reviewed".into(),
            Self::Git(letter) => letter.spoken().into(),
            Self::RollUp => "has changes inside".into(),
            Self::Extension { tooltip, .. } => tooltip.to_string(),
        }
    }
}

/// What VoiceOver reads for a tree row: the name, then every decoration in priority order, with
/// the agent named when one is known ("retry.rs, added, changed by Claude Code, not reviewed,
/// 2 errors"). Hidden decorations are read too, so the label never depends on the column width.
pub fn row_accessibility_label(
    name: &str,
    decorations: &[RowDecoration],
    agent: Option<&str>,
) -> String {
    let mut decorations = decorations.to_vec();
    // Git status reads before agent and diagnostics, the order 11 §8 gives for the spoken row.
    decorations.sort_by_key(|decoration| match decoration {
        RowDecoration::Git(_) | RowDecoration::RollUp => 0,
        RowDecoration::AgentWriting | RowDecoration::AgentUnreviewed => 1,
        RowDecoration::Diagnostics { .. } => 2,
        RowDecoration::Extension { .. } => 3,
    });
    let mut parts = vec![name.to_string()];
    for decoration in &decorations {
        parts.push(match (decoration, agent) {
            (RowDecoration::AgentUnreviewed, Some(agent)) => {
                format!("changed by {agent}, not reviewed")
            }
            (RowDecoration::AgentWriting, Some(agent)) => format!("{agent} is writing"),
            _ => decoration.spoken(),
        });
    }
    parts.join(", ")
}

/// Keeps the two most important decorations; returns them plus the ones moved to the tooltip.
pub fn pick_decorations(
    mut decorations: Vec<RowDecoration>,
) -> (Vec<RowDecoration>, Vec<RowDecoration>) {
    decorations.sort_by_key(RowDecoration::priority);
    let overflow = if decorations.len() > MAX_ROW_DECORATIONS {
        decorations.split_off(MAX_ROW_DECORATIONS)
    } else {
        Vec::new()
    };
    (decorations, overflow)
}

/// Decorations of a file or folder row from what the panel knows.
pub fn row_decorations(
    git_summary: GitSummary,
    is_dir: bool,
    is_expanded: bool,
    errors: usize,
    warnings: usize,
) -> Vec<RowDecoration> {
    let mut decorations = Vec::new();
    if errors > 0 || warnings > 0 {
        decorations.push(RowDecoration::Diagnostics { errors, warnings });
    }
    if is_dir {
        if !is_expanded && git_is_changed(git_summary) {
            decorations.push(RowDecoration::RollUp);
        }
    } else if let Some(letter) = GitLetter::from_summary(git_summary) {
        decorations.push(RowDecoration::Git(letter));
    }
    decorations
}

fn mono_font(cx: &App) -> gpui::SharedString {
    ThemeSettings::get_global(cx).buffer_font.family.clone()
}

/// Draws one decoration. `phase` pins the agent loader for previews.
pub fn render_decoration(decoration: &RowDecoration, phase: Option<f32>, cx: &App) -> AnyElement {
    let moon = cx.theme().moon();
    match decoration {
        RowDecoration::AgentWriting => {
            let loader = PhaseLoader::new("agent-writing")
                .size(px(10.0))
                .variant(PhaseLoaderVariant::Agent);
            match phase {
                Some(phase) => loader.phase_override(phase).into_any_element(),
                None => loader.into_any_element(),
            }
        }
        RowDecoration::Diagnostics { errors, warnings } => {
            let (count, color) = if *errors > 0 {
                (*errors, cx.theme().status().error)
            } else {
                (*warnings, cx.theme().status().warning)
            };
            div()
                .text_size(px(10.0))
                .font_family(mono_font(cx))
                .text_color(color)
                .child(if count > 99 {
                    SharedString::from("99+")
                } else {
                    SharedString::from(count.to_string())
                })
                .into_any_element()
        }
        RowDecoration::AgentUnreviewed => StatusGlyph::new(StatusGlyphKind::AgentUnreviewed)
            .color(moon.accent_agent)
            .into_any_element(),
        RowDecoration::Git(letter) => div()
            .text_size(px(10.0))
            .font_weight(FontWeight::MEDIUM)
            .font_family(mono_font(cx))
            .text_color(letter.color().color(cx))
            .child(letter.letter())
            .into_any_element(),
        RowDecoration::RollUp => div()
            .size(px(5.0))
            .rounded_full()
            .bg(Color::Modified.color(cx))
            .into_any_element(),
        RowDecoration::Extension { text, .. } => div()
            .text_size(px(10.0))
            .text_color(cx.theme().colors().text_muted)
            .child(text.clone())
            .into_any_element(),
    }
}

/// The decoration column at the right end of a row.
pub fn decoration_column(
    decorations: &[RowDecoration],
    phase: Option<f32>,
    cx: &App,
) -> impl IntoElement {
    h_flex().flex_none().gap(px(6.0)).children(
        // The most important mark sits at the right edge, as the card draws "M ◐".
        decorations
            .iter()
            .rev()
            .map(|decoration| render_decoration(decoration, phase, cx)),
    )
}

/// What the root header's right pill says.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RootSummary {
    pub modified: usize,
    pub agent: usize,
    pub errors: usize,
    pub is_git_repository: bool,
    pub connection: RootConnection,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RootConnection {
    #[default]
    Local,
    Connected,
    Offline,
    Missing,
}

impl RootSummary {
    pub fn from_git(summary: GitSummary, errors: usize, is_git_repository: bool) -> Self {
        Self {
            modified: summary.count,
            agent: 0,
            errors,
            is_git_repository,
            connection: RootConnection::Local,
        }
    }

    pub fn is_clean(&self) -> bool {
        self.is_git_repository && self.modified == 0 && self.agent == 0 && self.errors == 0
    }

    pub fn spoken(&self) -> String {
        let mut parts = Vec::new();
        if self.modified > 0 {
            parts.push(format!("{} modified", self.modified));
        }
        if self.agent > 0 {
            parts.push(format!("{} changed by agents", self.agent));
        }
        if self.errors > 0 {
            parts.push(match self.errors {
                1 => "1 error".to_string(),
                errors => format!("{errors} errors"),
            });
        }
        match self.connection {
            RootConnection::Offline => parts.push("offline".into()),
            RootConnection::Missing => parts.push("missing".into()),
            RootConnection::Connected => parts.push("connected".into()),
            RootConnection::Local => {}
        }
        if parts.is_empty() && self.is_clean() {
            parts.push("clean".into());
        }
        parts.join(", ")
    }
}

fn pill(content: impl IntoElement, background: Hsla, text: Hsla) -> AnyElement {
    h_flex()
        .h(px(16.0))
        .px(px(5.0))
        .gap(px(3.0))
        .rounded(px(4.0))
        .bg(background)
        .text_size(px(10.0))
        .text_color(text)
        .child(content)
        .into_any_element()
}

/// The pill group at the right of a root header: M n · ◐ n · ⊗ n, or clean / offline / missing.
pub fn root_summary_pills(summary: &RootSummary, cx: &App) -> impl IntoElement {
    let status = cx.theme().status();
    let moon = cx.theme().moon();
    let colors = cx.theme().colors();
    let mut pills: Vec<AnyElement> = Vec::new();
    match summary.connection {
        RootConnection::Offline => pills.push(pill(
            "offline",
            status.error_background.opacity(0.35),
            status.error,
        )),
        RootConnection::Missing => pills.push(pill(
            "missing",
            status.warning_background.opacity(0.35),
            status.warning,
        )),
        RootConnection::Connected => pills.push(pill(
            "connected",
            colors.ghost_element_hover,
            colors.text_muted,
        )),
        RootConnection::Local => {}
    }
    if summary.modified > 0 {
        pills.push(pill(
            format!("M {}", summary.modified),
            Color::Modified.color(cx).opacity(0.14),
            Color::Modified.color(cx),
        ));
    }
    if summary.agent > 0 {
        pills.push(pill(
            h_flex()
                .gap(px(3.0))
                .child(StatusGlyph::new(StatusGlyphKind::AgentUnreviewed).color(moon.accent_agent))
                .child(summary.agent.to_string()),
            moon.accent_agent_subtle,
            moon.accent_agent_text,
        ));
    }
    if summary.errors > 0 {
        pills.push(pill(
            format!("⊗ {}", summary.errors),
            status.error_background.opacity(0.35),
            status.error,
        ));
    }
    if pills.is_empty() && summary.is_clean() && summary.connection == RootConnection::Local {
        pills.push(pill("clean", colors.ghost_element_hover, colors.text_muted));
    }
    h_flex().flex_none().gap(px(4.0)).children(pills)
}

/// Root header label: name 12/600 then "⎇ branch" muted.
pub fn root_header_label(
    name: SharedString,
    branch: Option<SharedString>,
    dimmed: bool,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    h_flex()
        .min_w_0()
        .gap(px(6.0))
        .child(
            div()
                .text_size(px(12.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(if dimmed {
                    colors.text_muted
                } else {
                    colors.text
                })
                .truncate()
                .child(name),
        )
        .when_some(branch, |this, branch| {
            this.child(
                h_flex()
                    .flex_none()
                    .gap(px(3.0))
                    .text_size(px(11.0))
                    .text_color(colors.text_muted)
                    .child(
                        Icon::new(IconName::GitBranch)
                            .size(IconSize::XSmall)
                            .color(Color::Muted),
                    )
                    .child(branch),
            )
        })
}

/// The 36px header: "☆ moon-core 3 roots ▾", or "3 selected ✕" while several rows are marked.
pub fn switcher_title(
    name: SharedString,
    root_count: usize,
    unit: &'static str,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    h_flex()
        .min_w_0()
        .gap(px(6.0))
        .child(
            Icon::new(IconName::Star)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(colors.text)
                .truncate()
                .child(name),
        )
        .when(root_count > 1, |this| {
            this.child(
                div()
                    .flex_none()
                    .text_size(px(11.0))
                    .text_color(colors.text_muted)
                    .child(format!("{root_count} {unit}")),
            )
        })
        .child(
            Icon::new(IconName::ChevronDown)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
}

pub fn selected_count_title(count: usize, cx: &App) -> impl IntoElement {
    let moon = cx.theme().moon();
    h_flex()
        .gap(px(6.0))
        .child(
            div()
                .size(px(16.0))
                .rounded_full()
                .bg(moon.accent_human)
                .text_color(moon.text_on_accent)
                .text_size(px(10.0))
                .font_weight(FontWeight::SEMIBOLD)
                .flex()
                .items_center()
                .justify_center()
                .child(count.to_string()),
        )
        .child(
            div()
                .text_size(px(13.0))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(cx.theme().colors().text)
                .child("selected"),
        )
}

/// The filter field frame. `input` is the live editor or, in previews, a static text.
pub fn filter_field(
    input: AnyElement,
    focused: bool,
    has_text: bool,
    shortcut: Option<AnyElement>,
    error: bool,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    let moon = cx.theme().moon();
    let border = if error {
        cx.theme().status().error
    } else if focused {
        moon.accent_human
    } else {
        colors.border_variant
    };
    h_flex()
        .h(FILTER_HEIGHT)
        .w_full()
        .px(px(8.0))
        .gap(px(6.0))
        .rounded(px(6.0))
        .border_1()
        .border_color(border)
        .bg(moon.surface_sunken)
        .child(
            Icon::new(IconName::MagnifyingGlass)
                .size(IconSize::XSmall)
                .color(Color::Muted),
        )
        .child(div().flex_1().min_w_0().text_size(px(13.0)).child(input))
        .map(|this| {
            if has_text {
                this.child(Kbd::new("esc"))
            } else {
                this.children(shortcut)
            }
        })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScopeCounts {
    pub changed: usize,
    pub agent: usize,
    pub problems: usize,
}

/// The All · Changed n · Agent n · Problems n row under a non-empty filter.
pub fn scope_chips(
    selected: FilterScope,
    counts: ScopeCounts,
    on_select: impl Fn(FilterScope, &mut Window, &mut App) + Clone + 'static,
) -> impl IntoElement {
    h_flex()
        .gap(px(4.0))
        .flex_wrap()
        .children(FilterScope::ALL.into_iter().map(move |scope| {
            let chip = ToggleChip::new(
                SharedString::from(format!("scope-{}", scope.label())),
                scope.label(),
            )
            .selected(scope == selected);
            let chip = match scope {
                FilterScope::All => chip,
                FilterScope::Changed => chip.count(counts.changed),
                FilterScope::Agent => chip.count(counts.agent),
                FilterScope::Problems => chip.count(counts.problems),
            };
            let on_select = on_select.clone();
            chip.on_click(move |_, window, cx| on_select(scope, window, cx))
        }))
}

/// "12,480" — thousands separated by commas, as the footer and empty states write counts.
pub fn grouped_count(count: usize) -> String {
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

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{} {many}", grouped_count(count))
    }
}

/// Footer copy (spec 11 §2.2).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FooterState {
    Indexed { files: usize, roots: usize },
    Scanning { files: usize },
    Filtered { matches: usize, scope: FilterScope },
    FocusedRoot { roots: usize },
    NotGitRepository,
}

impl FooterState {
    pub fn start_text(&self) -> String {
        match self {
            Self::Indexed { files, .. } => format!("{} indexed", plural(*files, "file", "files")),
            Self::Scanning { files } => {
                format!("Mapping the sky · {}", plural(*files, "file", "files"))
            }
            Self::Filtered { matches, .. } => match matches {
                1 => "1 file matches".to_string(),
                matches => format!("{} files match", grouped_count(*matches)),
            },
            Self::FocusedRoot { roots } => format!("Showing 1 of {roots} roots"),
            Self::NotGitRepository => "Not a git repository".to_string(),
        }
    }

    pub fn end_text(&self) -> Option<String> {
        match self {
            Self::Indexed { roots, .. } if *roots > 1 => Some(format!("{roots} roots")),
            Self::Filtered { scope, .. } => scope.footer_label(),
            _ => None,
        }
    }

    pub fn is_loading(&self) -> bool {
        matches!(self, Self::Scanning { .. })
    }
}

/// Empty #1: no folder open.
pub fn no_folder_empty_state(
    open_folder: impl IntoElement,
    clone: impl IntoElement,
) -> impl IntoElement {
    EmptyState::new("No sky to map")
        .compact()
        .illustration(EmptyStateIllustration::Horizon)
        .subtitle("Open a folder to see its files here.")
        .action(
            v_flex()
                .items_center()
                .gap(px(8.0))
                .child(open_folder)
                .child(clone),
        )
}

/// Empty #2: the folder exists but holds nothing.
pub fn empty_folder_state(new_file: impl IntoElement, ask: impl IntoElement) -> impl IntoElement {
    EmptyState::new("A new moon")
        .compact()
        .illustration(EmptyStateIllustration::Horizon)
        .subtitle("This folder is empty.")
        .action(
            v_flex()
                .items_center()
                .gap(px(8.0))
                .child(new_file)
                .child(ask),
        )
}

/// The filter matched nothing; offer a content search instead.
pub fn no_match_state(query: &str, search_contents: impl IntoElement) -> impl IntoElement {
    EmptyState::new(SharedString::from(format!("No files match “{query}”")))
        .compact()
        .illustration(EmptyStateIllustration::Horizon)
        .subtitle("Names only. Try searching inside files.")
        .action(search_contents)
}

/// "Show 500 more" with the hidden count on the right.
pub fn show_more_row(
    hidden: usize,
    depth: usize,
    indent: Pixels,
    link: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .h(SIDEBAR_ROW_HEIGHT)
        .w_full()
        .pl(px(12.0) + indent * depth as f32 + px(18.0))
        .pr(px(12.0))
        .justify_between()
        .child(link)
        .child(
            div()
                .text_size(px(11.0))
                .text_color(cx.theme().colors().text_muted)
                .child(format!("{} hidden", grouped_count(hidden))),
        )
}

/// How many more children a paged folder reveals per click, and how many stay hidden.
pub fn folder_page(total_children: usize, shown: usize) -> (usize, usize) {
    let shown = shown.min(total_children);
    let hidden = total_children - shown;
    (hidden.min(FOLDER_PAGE_SIZE), hidden)
}

/// The crumb row of a focused root: "‹ All roots › billing-service".
pub fn focused_root_crumb(
    root_name: SharedString,
    back: impl IntoElement,
    cx: &App,
) -> impl IntoElement {
    let colors = cx.theme().colors();
    h_flex()
        .h(SIDEBAR_ROW_HEIGHT)
        .px(px(12.0))
        .gap(px(6.0))
        .text_size(px(12.0))
        .child(back)
        .child(div().text_color(colors.text_muted).child("›"))
        .child(
            div()
                .text_color(colors.text)
                .font_weight(FontWeight::MEDIUM)
                .child(root_name),
        )
}

#[cfg(test)]
mod tests {
    use super::*;
    use git::status::TrackedSummary;

    fn modified() -> GitSummary {
        GitSummary {
            worktree: TrackedSummary {
                modified: 1,
                ..TrackedSummary::UNCHANGED
            },
            count: 1,
            ..GitSummary::UNCHANGED
        }
    }

    #[test]
    fn decorations_keep_the_two_most_important() {
        let (shown, overflow) = pick_decorations(vec![
            RowDecoration::Git(GitLetter::Modified),
            RowDecoration::AgentUnreviewed,
            RowDecoration::Diagnostics {
                errors: 2,
                warnings: 0,
            },
            RowDecoration::AgentWriting,
        ]);
        assert_eq!(
            shown,
            vec![
                RowDecoration::AgentWriting,
                RowDecoration::Diagnostics {
                    errors: 2,
                    warnings: 0
                }
            ]
        );
        assert_eq!(
            overflow,
            vec![
                RowDecoration::AgentUnreviewed,
                RowDecoration::Git(GitLetter::Modified)
            ]
        );
    }

    #[test]
    fn git_letters_follow_the_card() {
        assert_eq!(
            GitLetter::from_summary(modified()),
            Some(GitLetter::Modified)
        );
        assert_eq!(
            GitLetter::from_summary(GitSummary::CONFLICT),
            Some(GitLetter::Conflict)
        );
        assert_eq!(
            GitLetter::from_summary(GitSummary::UNTRACKED),
            Some(GitLetter::Added)
        );
        assert_eq!(GitLetter::from_summary(GitSummary::UNCHANGED), None);
    }

    #[test]
    fn collapsed_folders_roll_up_changes() {
        assert_eq!(
            row_decorations(modified(), true, false, 0, 0),
            vec![RowDecoration::RollUp]
        );
        assert!(row_decorations(modified(), true, true, 0, 0).is_empty());
        assert_eq!(
            row_decorations(modified(), false, false, 1, 3),
            vec![
                RowDecoration::Diagnostics {
                    errors: 1,
                    warnings: 3
                },
                RowDecoration::Git(GitLetter::Modified)
            ]
        );
    }

    #[test]
    fn filter_matches_names_case_insensitively() {
        assert!(filter_matches("RetryPolicy.rs", "retry"));
        assert!(!filter_matches("client.rs", "retry"));
        assert!(!filter_matches("client.rs", ""));
        assert_eq!(filter_highlight("test_retry.rs", "retr"), vec![5, 6, 7, 8]);
    }

    #[test]
    fn footer_copy() {
        assert_eq!(
            FooterState::Indexed {
                files: 12480,
                roots: 3
            }
            .start_text(),
            "12,480 files indexed"
        );
        assert_eq!(
            FooterState::Indexed {
                files: 12480,
                roots: 3
            }
            .end_text()
            .as_deref(),
            Some("3 roots")
        );
        assert_eq!(
            FooterState::Scanning { files: 2140 }.start_text(),
            "Mapping the sky · 2,140 files"
        );
        assert_eq!(
            FooterState::Filtered {
                matches: 4,
                scope: FilterScope::Changed
            }
            .end_text()
            .as_deref(),
            Some("Changed only")
        );
        assert_eq!(
            FooterState::FocusedRoot { roots: 14 }.start_text(),
            "Showing 1 of 14 roots"
        );
    }

    #[test]
    fn root_summary_reads_clean_or_counts() {
        let clean = RootSummary {
            is_git_repository: true,
            ..RootSummary::default()
        };
        assert_eq!(clean.spoken(), "clean");
        let busy = RootSummary {
            modified: 4,
            agent: 2,
            errors: 1,
            is_git_repository: true,
            connection: RootConnection::Local,
        };
        assert_eq!(busy.spoken(), "4 modified, 2 changed by agents, 1 error");
    }

    #[test]
    fn row_label_reads_git_then_agent_then_problems() {
        let decorations = vec![
            RowDecoration::Diagnostics {
                errors: 2,
                warnings: 0,
            },
            RowDecoration::AgentUnreviewed,
            RowDecoration::Git(GitLetter::Added),
        ];
        assert_eq!(
            row_accessibility_label("retry.rs", &decorations, Some("Claude Code")),
            "retry.rs, added, changed by Claude Code, not reviewed, 2 errors"
        );
        assert_eq!(
            row_accessibility_label("retry.rs", &decorations, None),
            "retry.rs, added, changed by an agent, not reviewed, 2 errors"
        );
        assert_eq!(row_accessibility_label("main.rs", &[], None), "main.rs");
    }

    #[test]
    fn folder_paging() {
        assert_eq!(folder_page(3184, 500), (500, 2684));
        assert_eq!(folder_page(700, 500), (200, 200));
        assert_eq!(folder_page(10, 500), (0, 0));
    }
}
