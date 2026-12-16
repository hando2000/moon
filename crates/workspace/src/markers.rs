use collections::BTreeMap;
use gpui::{
    AnyElement, App, AppContext as _, Entity, Global, IntoElement, ParentElement, Styled,
    Subscription, div, px,
};
use project::ProjectPath;
use smallvec::SmallVec;
use std::{cell::RefCell, rc::Rc};
use theme::ActiveTheme as _;
use ui::{Color, Icon, IconName, IconSize, Tooltip, h_flex, prelude::*};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileMarker {
    AgentUnreviewed { count: u32 },
    AgentConflicted,
}

pub struct FileMarkerChanges(pub Vec<ProjectPath>);

type FileMarkerProvider = Rc<dyn Fn(&ProjectPath, &App) -> Option<FileMarker>>;

#[derive(Default)]
struct FileMarkerEntries {
    next_id: usize,
    providers: BTreeMap<usize, FileMarkerProvider>,
}

struct FileMarkerRegistry {
    changes: Entity<FileMarkerChanges>,
    entries: Rc<RefCell<FileMarkerEntries>>,
}

impl Global for FileMarkerRegistry {}

pub fn ensure_file_marker_changes(cx: &mut App) -> Entity<FileMarkerChanges> {
    if let Some(registry) = cx.try_global::<FileMarkerRegistry>() {
        return registry.changes.clone();
    }
    let changes = cx.new(|_| FileMarkerChanges(Vec::new()));
    cx.set_global(FileMarkerRegistry {
        changes: changes.clone(),
        entries: Rc::new(RefCell::new(FileMarkerEntries::default())),
    });
    changes
}

pub fn file_marker_changes(cx: &App) -> Option<Entity<FileMarkerChanges>> {
    cx.try_global::<FileMarkerRegistry>()
        .map(|registry| registry.changes.clone())
}

pub fn register_file_marker_provider(
    cx: &mut App,
    provider: impl Fn(&ProjectPath, &App) -> Option<FileMarker> + 'static,
) -> Subscription {
    ensure_file_marker_changes(cx);
    let entries = cx.global::<FileMarkerRegistry>().entries.clone();
    let provider_id = {
        let mut guard = entries.borrow_mut();
        let id = guard.next_id;
        guard.next_id += 1;
        guard.providers.insert(id, Rc::new(provider));
        id
    };
    Subscription::new(move || {
        entries.borrow_mut().providers.remove(&provider_id);
    })
}

pub fn file_markers(path: &ProjectPath, cx: &App) -> SmallVec<[FileMarker; 2]> {
    let Some(registry) = cx.try_global::<FileMarkerRegistry>() else {
        return SmallVec::new();
    };
    let providers: Vec<_> = registry
        .entries
        .borrow()
        .providers
        .values()
        .cloned()
        .collect();
    providers
        .into_iter()
        .filter_map(|provider| provider(path, cx))
        .collect()
}

pub fn notify_file_markers_changed(paths: Vec<ProjectPath>, cx: &mut App) {
    ensure_file_marker_changes(cx).update(cx, |changes, cx| {
        changes.0 = paths;
        cx.notify();
    });
}

/// Renders canonical Moon agent file markers for a tab (07 §1.4, 03 §3.3):
/// - `AgentUnreviewed`: 8px Harvest half-disc (◐)
/// - `AgentConflicted`: 8px Harvest half-disc + warning triangle (▲)
pub(crate) fn render_tab_file_markers(markers: &[FileMarker], cx: &App) -> Option<AnyElement> {
    if markers.is_empty() {
        return None;
    }

    let mut unreviewed_count = 0u32;
    let mut has_unreviewed = false;
    let mut has_conflict = false;
    for marker in markers {
        match marker {
            FileMarker::AgentUnreviewed { count } => {
                has_unreviewed = true;
                unreviewed_count = unreviewed_count.saturating_add(*count);
            }
            FileMarker::AgentConflicted => {
                has_conflict = true;
            }
        }
    }

    let harvest = cx.theme().moon().accent_agent;
    let half_disc = div()
        .flex()
        .flex_none()
        .size(px(8.0))
        .rounded_full()
        .border_1()
        .border_color(harvest)
        .overflow_hidden()
        .child(div().w(px(4.0)).h_full().bg(harvest));

    let tooltip_text = if has_conflict {
        ui_text::text!("Agent changes conflict with local edits")
    } else if unreviewed_count > 1 {
        ui_text::text!(
            "Edited by agent ({count} unreviewed changes)",
            count = unreviewed_count
        )
    } else {
        ui_text::text!("Edited by agent, not reviewed")
    };

    Some(
        h_flex()
            .id("tab-agent-file-marker")
            .flex_none()
            .gap(px(3.0))
            .items_center()
            .when(has_unreviewed || has_conflict, |this| this.child(half_disc))
            .when(has_conflict, |this| {
                this.child(
                    Icon::new(IconName::Warning)
                        .size(IconSize::XSmall)
                        .color(Color::Warning),
                )
            })
            .tooltip(Tooltip::text(tooltip_text))
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use settings::WorktreeId;
    use util::rel_path::RelPath;

    #[gpui::test]
    fn file_marker_providers_query_notify_and_unwind(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let path = ProjectPath {
                worktree_id: WorktreeId::from_usize(1),
                path: RelPath::empty_arc(),
            };
            assert!(file_markers(&path, cx).is_empty());

            let first = register_file_marker_provider(cx, |_, _| {
                Some(FileMarker::AgentUnreviewed { count: 2 })
            });
            let second =
                register_file_marker_provider(cx, |_, _| Some(FileMarker::AgentConflicted));

            assert_eq!(
                file_markers(&path, cx).as_slice(),
                &[
                    FileMarker::AgentUnreviewed { count: 2 },
                    FileMarker::AgentConflicted
                ]
            );

            notify_file_markers_changed(vec![path.clone()], cx);
            assert_eq!(
                ensure_file_marker_changes(cx).read(cx).0,
                vec![path.clone()]
            );

            drop(second);
            assert_eq!(
                file_markers(&path, cx).as_slice(),
                &[FileMarker::AgentUnreviewed { count: 2 }]
            );

            drop(first);
            assert!(file_markers(&path, cx).is_empty());
        });
    }
}
