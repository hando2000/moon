use collections::BTreeMap;
use gpui::{AnyElement, App, AppContext as _, Entity, EntityId, Global, Subscription};
use project::ProjectPath;
use smallvec::SmallVec;
use std::{cell::RefCell, rc::Rc};
use ui::{StatusGlyph, StatusGlyphKind, Tooltip, h_flex, prelude::*};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FileMarker {
    /// `agent` is the display name of the agent behind the edits, when one agent made them all.
    AgentUnreviewed {
        count: u32,
        agent: Option<SharedString>,
    },
    AgentConflicted {
        agent: Option<SharedString>,
    },
}

impl FileMarker {
    pub fn agent(&self) -> Option<&SharedString> {
        match self {
            Self::AgentUnreviewed { agent, .. } | Self::AgentConflicted { agent } => agent.as_ref(),
        }
    }
}

/// The one agent behind every marker, so labels can say "edited by Claude Code" instead of "an agent".
pub fn markers_agent(markers: &[FileMarker]) -> Option<SharedString> {
    let mut agents = markers.iter().map(FileMarker::agent);
    let first = agents.next()??.clone();
    agents.all(|agent| agent == Some(&first)).then_some(first)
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
pub(crate) fn render_tab_file_markers(
    item_id: EntityId,
    markers: &[FileMarker],
    _cx: &App,
) -> Option<AnyElement> {
    if markers.is_empty() {
        return None;
    }

    let mut unreviewed_count = 0u32;
    let mut has_conflict = false;
    for marker in markers {
        match marker {
            FileMarker::AgentUnreviewed { count, .. } => {
                unreviewed_count = unreviewed_count.saturating_add(*count);
            }
            FileMarker::AgentConflicted { .. } => {
                has_conflict = true;
            }
        }
    }

    let tooltip_text = if has_conflict {
        ui_text::text!("Edited by agent, not reviewed. Changes conflict with local edits")
    } else if unreviewed_count > 1 {
        ui_text::text!(
            "Edited by agent, not reviewed ({count} changes)",
            count = unreviewed_count
        )
    } else {
        ui_text::text!("Edited by agent, not reviewed")
    };

    Some(
        h_flex()
            .id(SharedString::from(format!(
                "tab-agent-file-marker-{item_id:?}"
            )))
            .flex_none()
            .gap(px(3.0))
            .items_center()
            .aria_label(tooltip_text.clone())
            .child(StatusGlyph::new(if has_conflict {
                StatusGlyphKind::AgentConflicted
            } else {
                StatusGlyphKind::AgentUnreviewed
            }))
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
                Some(FileMarker::AgentUnreviewed {
                    count: 2,
                    agent: Some("Claude Code".into()),
                })
            });
            let second = register_file_marker_provider(cx, |_, _| {
                Some(FileMarker::AgentConflicted { agent: None })
            });

            assert_eq!(
                file_markers(&path, cx).as_slice(),
                &[
                    FileMarker::AgentUnreviewed {
                        count: 2,
                        agent: Some("Claude Code".into())
                    },
                    FileMarker::AgentConflicted { agent: None }
                ]
            );
            assert_eq!(markers_agent(&file_markers(&path, cx)), None);

            notify_file_markers_changed(vec![path.clone()], cx);
            assert_eq!(
                ensure_file_marker_changes(cx).read(cx).0,
                vec![path.clone()]
            );

            drop(second);
            assert_eq!(
                file_markers(&path, cx).as_slice(),
                &[FileMarker::AgentUnreviewed {
                    count: 2,
                    agent: Some("Claude Code".into())
                }]
            );
            assert_eq!(
                markers_agent(&file_markers(&path, cx)),
                Some("Claude Code".into())
            );

            drop(first);
            assert!(file_markers(&path, cx).is_empty());
        });
    }
}
