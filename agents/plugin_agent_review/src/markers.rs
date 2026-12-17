use agent_changes::{AgentHunk, HunkStatus};
use workspace_spi::FileMarker;

pub(crate) fn marker_for(hunks: &[AgentHunk]) -> Option<FileMarker> {
    let mut pending = 0u32;
    let mut conflicted = false;
    for hunk in hunks {
        match hunk.status {
            HunkStatus::Pending => pending = pending.saturating_add(1),
            HunkStatus::Conflicted { .. } => conflicted = true,
            HunkStatus::Accepted
            | HunkStatus::Rejected
            | HunkStatus::Stale
            | HunkStatus::Applying => {}
        }
    }
    if conflicted {
        Some(FileMarker::AgentConflicted)
    } else if pending > 0 {
        Some(FileMarker::AgentUnreviewed { count: pending })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_changes::{AgentHunk, BaselineSource, HunkId, SessionKey};
    use project::WorktreeId;

    fn hunk(status: HunkStatus) -> AgentHunk {
        AgentHunk {
            id: HunkId(1),
            session: SessionKey {
                session_id: "test".into(),
                provider: "test".into(),
                label: "Test".into(),
            },
            path: project::ProjectPath::root_path(WorktreeId::from_usize(1)),
            status,
            baseline_range: text::Point::zero()..text::Point::zero(),
            current_range: text::Anchor::min_max_range_for_buffer(
                text::BufferId::new(1).expect("buffer id"),
            ),
            additions: 1,
            deletions: 0,
            baseline_source: BaselineSource::PreWrite,
            partial: false,
        }
    }

    #[test]
    fn pending_hunks_use_the_unreviewed_marker() {
        let mut second = hunk(HunkStatus::Pending);
        second.id = HunkId(2);
        assert_eq!(
            marker_for(&[hunk(HunkStatus::Pending), second]),
            Some(FileMarker::AgentUnreviewed { count: 2 })
        );
        assert_eq!(marker_for(&[hunk(HunkStatus::Accepted)]), None);
        assert_eq!(
            marker_for(&[hunk(HunkStatus::Pending), hunk(HunkStatus::Accepted)]),
            Some(FileMarker::AgentUnreviewed { count: 1 })
        );
    }

    #[test]
    fn a_conflict_marks_the_file_conflicted() {
        assert_eq!(
            marker_for(&[
                hunk(HunkStatus::Pending),
                hunk(HunkStatus::Conflicted {
                    by: agent_changes::ConflictSource::Human,
                })
            ]),
            Some(FileMarker::AgentConflicted)
        );
    }
}
