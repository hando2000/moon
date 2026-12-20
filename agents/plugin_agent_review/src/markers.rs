use agent_changes::{AgentHunk, HunkStatus};
use agent_spi::AgentProfileId;
use gpui::SharedString;
use workspace_spi::FileMarker;

/// `agent_name` turns a hunk's provider into the name screen readers say ("edited by Claude Code").
pub(crate) fn marker_for(
    hunks: &[AgentHunk],
    agent_name: impl Fn(&AgentProfileId) -> SharedString,
) -> Option<FileMarker> {
    let mut pending = 0u32;
    let mut conflicted = false;
    let mut providers = Vec::new();
    for hunk in hunks {
        let open = match hunk.status {
            HunkStatus::Pending => {
                pending = pending.saturating_add(1);
                true
            }
            HunkStatus::Conflicted { .. } => {
                conflicted = true;
                true
            }
            HunkStatus::Accepted
            | HunkStatus::Rejected
            | HunkStatus::Stale
            | HunkStatus::Applying => false,
        };
        if open && !providers.contains(&&hunk.session.provider) {
            providers.push(&hunk.session.provider);
        }
    }
    let agent = match providers.as_slice() {
        [provider] => Some(agent_name(provider)),
        _ => None,
    };
    if conflicted {
        Some(FileMarker::AgentConflicted { agent })
    } else if pending > 0 {
        Some(FileMarker::AgentUnreviewed {
            count: pending,
            agent,
        })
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

    fn agent_name(provider: &AgentProfileId) -> SharedString {
        format!("Agent {}", provider.0).into()
    }

    fn unreviewed(count: u32) -> Option<FileMarker> {
        Some(FileMarker::AgentUnreviewed {
            count,
            agent: Some("Agent test".into()),
        })
    }

    #[test]
    fn pending_hunks_use_the_unreviewed_marker() {
        let mut second = hunk(HunkStatus::Pending);
        second.id = HunkId(2);
        assert_eq!(
            marker_for(&[hunk(HunkStatus::Pending), second], agent_name),
            unreviewed(2)
        );
        assert_eq!(marker_for(&[hunk(HunkStatus::Accepted)], agent_name), None);
        assert_eq!(
            marker_for(
                &[hunk(HunkStatus::Pending), hunk(HunkStatus::Accepted)],
                agent_name
            ),
            unreviewed(1)
        );
    }

    #[test]
    fn a_conflict_marks_the_file_conflicted() {
        assert_eq!(
            marker_for(
                &[
                    hunk(HunkStatus::Pending),
                    hunk(HunkStatus::Conflicted {
                        by: agent_changes::ConflictSource::Human,
                    })
                ],
                agent_name
            ),
            Some(FileMarker::AgentConflicted {
                agent: Some("Agent test".into())
            })
        );
    }

    #[test]
    fn edits_from_two_agents_name_no_single_agent() {
        let mut other = hunk(HunkStatus::Pending);
        other.id = HunkId(2);
        other.session.provider = "other".into();
        assert_eq!(
            marker_for(&[hunk(HunkStatus::Pending), other], agent_name),
            Some(FileMarker::AgentUnreviewed {
                count: 2,
                agent: None
            })
        );
    }
}
