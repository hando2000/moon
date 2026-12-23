use std::{collections::HashMap, ops::Range, path::PathBuf, sync::Arc};

use agent_spi::{
    AgentProfileId, ChatOutcome, ExternalSession, SavedTranscript, SerializedEntry, ToolStatus,
};
use chrono::{DateTime, Datelike as _, Local, NaiveDate, TimeZone as _};
use collections::HashSet;
use gpui::SharedString;

use crate::{chats::format_time_ago, session::SessionSummary};

const SNIPPET_LEAD_CHARS: usize = 28;
const SNIPPET_CHARS: usize = 120;
const LAST_MESSAGE_CHARS: usize = 160;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ChatStatus {
    Quiet,
    NeedsYou,
    Working,
    Failed,
}

/// Where a chat lives. A CLI chat is brought into Moon when it is opened.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum ChatSource {
    Moon,
    Cli {
        root: PathBuf,
        session: ExternalSession,
    },
}

#[derive(Clone, Debug)]
pub(super) struct HistoryChat {
    pub id: SharedString,
    pub kind: AgentProfileId,
    pub title: SharedString,
    pub updated_at: i64,
    pub pinned: bool,
    pub branch: Option<SharedString>,
    pub native_session_id: Option<String>,
    pub status: ChatStatus,
    pub source: ChatSource,
    /// The chat a side chat belongs to.
    pub parent: Option<String>,
}

impl HistoryChat {
    pub fn from_session(session: SessionSummary) -> Self {
        let status = if session.needs_input {
            ChatStatus::NeedsYou
        } else if session.working {
            ChatStatus::Working
        } else if session.outcome == Some(ChatOutcome::Errored) {
            ChatStatus::Failed
        } else {
            ChatStatus::Quiet
        };
        Self {
            id: session.id.into(),
            kind: session.kind,
            title: session.title,
            updated_at: session.updated_at,
            pinned: session.pinned,
            branch: session.branch.map(Into::into),
            native_session_id: session.native_session_id,
            status,
            source: ChatSource::Moon,
            parent: session.parent_id.filter(|_| session.side_chat),
        }
    }

    pub fn from_cli(kind: AgentProfileId, root: PathBuf, session: ExternalSession) -> Self {
        Self {
            id: format!("cli:{kind}:{}", session.id).into(),
            kind,
            title: crate::session::display_title(&session.title),
            updated_at: session.updated_at,
            pinned: false,
            branch: None,
            native_session_id: Some(session.id.clone()),
            status: ChatStatus::Quiet,
            source: ChatSource::Cli { root, session },
            parent: None,
        }
    }

    pub fn is_cli(&self) -> bool {
        matches!(self.source, ChatSource::Cli { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Section {
    Pinned,
    Today,
    Yesterday,
    LastWeek,
    Month { year: i32, month: u32 },
}

fn local(seconds: i64) -> Option<DateTime<Local>> {
    Local.timestamp_opt(seconds, 0).single()
}

pub(super) fn section(day: NaiveDate, today: NaiveDate) -> Section {
    match (today - day).num_days() {
        ..=0 => Section::Today,
        1 => Section::Yesterday,
        2..=7 => Section::LastWeek,
        _ => Section::Month {
            year: day.year(),
            month: day.month(),
        },
    }
}

impl Section {
    fn of(chat: &HistoryChat, now: i64) -> Self {
        if chat.pinned {
            return Self::Pinned;
        }
        match (local(chat.updated_at), local(now)) {
            (Some(at), Some(now)) => section(at.date_naive(), now.date_naive()),
            _ => Self::Today,
        }
    }

    pub fn label(self, now: i64) -> SharedString {
        match self {
            Self::Pinned => ui_text::text!("Pinned"),
            Self::Today => ui_text::text!("Today"),
            Self::Yesterday => ui_text::text!("Yesterday"),
            Self::LastWeek => ui_text::text!("Last 7 days"),
            Self::Month { year, month } => {
                let this_year = local(now).is_some_and(|now| now.year() == year);
                let format = if this_year { "%B" } else { "%B %Y" };
                NaiveDate::from_ymd_opt(year, month, 1)
                    .map(|day| day.format(format).to_string())
                    .unwrap_or_default()
                    .into()
            }
        }
    }
}

/// "5m" today, "14:02" yesterday, "Sun" this week, "12 Nov" before that.
pub(super) fn time_label(chat: &HistoryChat, now: i64) -> SharedString {
    let Some(at) = local(chat.updated_at) else {
        return SharedString::default();
    };
    match Section::of(chat, now) {
        Section::Pinned | Section::Today => format_time_ago(chat.updated_at, now).into(),
        Section::Yesterday => at.format("%H:%M").to_string().into(),
        Section::LastWeek => at.format("%a").to_string().into(),
        Section::Month { .. } => at.format("%-d %b").to_string().into(),
    }
}

/// "yesterday 14:02", for the row's accessible label.
pub(super) fn spoken_time(updated_at: i64) -> SharedString {
    local(updated_at)
        .map(|at| at.format("%-d %B %H:%M").to_string())
        .unwrap_or_default()
        .into()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ListEntry {
    Section(Section),
    /// An index into the chats, and whether the chat sits under the one before it.
    Chat {
        index: usize,
        nested: bool,
    },
}

/// Pinned chats, then the rest by day. A side chat follows its parent wherever that is.
pub(super) fn arrange(chats: &[HistoryChat], now: i64) -> Vec<ListEntry> {
    let ids: HashSet<&str> = chats.iter().map(|chat| chat.id.as_ref()).collect();
    let mut children: HashMap<&str, Vec<usize>> = HashMap::new();
    let mut top: Vec<usize> = Vec::new();
    for (index, chat) in chats.iter().enumerate() {
        match chat.parent.as_deref().filter(|parent| ids.contains(parent)) {
            Some(parent) => children.entry(parent).or_default().push(index),
            None => top.push(index),
        }
    }
    top.sort_by_key(|index| {
        let chat = &chats[*index];
        (!chat.pinned, std::cmp::Reverse(chat.updated_at))
    });
    let mut entries = Vec::with_capacity(chats.len() + 8);
    let mut current = None;
    for index in top {
        let chat = &chats[index];
        let section = Section::of(chat, now);
        if current != Some(section) {
            current = Some(section);
            entries.push(ListEntry::Section(section));
        }
        entries.push(ListEntry::Chat {
            index,
            nested: false,
        });
        for index in children.remove(chat.id.as_ref()).unwrap_or_default() {
            entries.push(ListEntry::Chat {
                index,
                nested: true,
            });
        }
    }
    entries
}

#[derive(Debug, PartialEq)]
pub(super) struct IndexedMessage {
    /// Where the message is in its chat.
    pub entry: usize,
    pub from_agent: bool,
    pub text: String,
    folded: String,
}

/// What the list and the search need from a transcript.
#[derive(Debug, Default, PartialEq)]
pub(super) struct ChatDetails {
    pub updated_at: i64,
    pub last_message: Option<SharedString>,
    pub files: usize,
    pub additions: usize,
    pub deletions: usize,
    pub messages: Vec<IndexedMessage>,
}

/// Lower case that keeps every byte offset, so a match in it is a match in the original.
fn fold(text: &str) -> String {
    text.chars()
        .map(|character| {
            let mut lower = character.to_lowercase();
            match (lower.next(), lower.next()) {
                (Some(lower), None) if lower.len_utf8() == character.len_utf8() => lower,
                _ => character,
            }
        })
        .collect()
}

fn single_line(text: &str, max_chars: usize) -> String {
    let mut line = String::new();
    for word in text.split_whitespace() {
        if line.chars().count() + word.chars().count() > max_chars {
            line.push('…');
            break;
        }
        if !line.is_empty() {
            line.push(' ');
        }
        line.push_str(word);
    }
    line
}

pub(super) fn read_transcript(transcript: &SavedTranscript, updated_at: i64) -> ChatDetails {
    let entries = match transcript {
        SavedTranscript::EntriesOnly(entries) | SavedTranscript::Current { entries, .. } => entries,
    };
    let mut details = ChatDetails {
        updated_at,
        ..ChatDetails::default()
    };
    let mut files = HashSet::default();
    for (entry, item) in entries.iter().enumerate() {
        let (text, from_agent) = match item {
            SerializedEntry::User { text, .. } => (text, false),
            SerializedEntry::Assistant { text, .. } => (text, true),
            SerializedEntry::Tool {
                call, status, diff, ..
            } => {
                let from_call = || crate::session::diff_for_call(call);
                if *status == ToolStatus::Completed
                    && let Some(diff) = diff.clone().or_else(from_call)
                {
                    let old = diff.old_text.as_deref().unwrap_or_default();
                    for (removed, added) in language::line_diff(old, &diff.new_text) {
                        details.deletions += removed.len();
                        details.additions += added.len();
                    }
                    files.insert(diff.path);
                }
                continue;
            }
            SerializedEntry::Thinking { .. }
            | SerializedEntry::Notice { .. }
            | SerializedEntry::Image { .. } => continue,
        };
        if text.trim().is_empty() {
            continue;
        }
        details.messages.push(IndexedMessage {
            entry,
            from_agent,
            folded: fold(text),
            text: text.clone(),
        });
    }
    details.files = files.len();
    details.last_message = details
        .messages
        .last()
        .map(|message| single_line(&message.text, LAST_MESSAGE_CHARS).into());
    details
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Hit {
    pub entry: usize,
    pub from_agent: bool,
    pub snippet: SharedString,
    pub highlight: Range<usize>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct ChatHits {
    pub id: SharedString,
    pub hits: Vec<Hit>,
}

/// The text around `range` on one line, and where `range` is in it.
fn snippet(text: &str, range: Range<usize>) -> (String, Range<usize>) {
    let lead = text[..range.start]
        .char_indices()
        .rev()
        .take(SNIPPET_LEAD_CHARS)
        .last()
        .map_or(range.start, |(index, _)| index);
    let start = if lead == 0 {
        0
    } else {
        text[lead..range.start]
            .find(char::is_whitespace)
            .map_or(range.start, |space| lead + space)
    };
    let end = text[range.end..]
        .char_indices()
        .nth(SNIPPET_CHARS)
        .map_or(text.len(), |(index, _)| range.end + index);
    let line = |text: &str| -> String {
        let mut line = String::with_capacity(text.len());
        for character in text.chars() {
            let character = if character.is_whitespace() {
                ' '
            } else {
                character
            };
            if character != ' ' || !line.ends_with(' ') {
                line.push(character);
            }
        }
        line
    };
    let before = line(&text[start..range.start]);
    let before = before.trim_start();
    let found = line(&text[range.clone()]);
    let after = line(&text[range.end..end]);
    let highlight = before.len()..before.len() + found.len();
    let ellipsis = if end < text.len() { "…" } else { "" };
    (
        format!("{before}{found}{}{ellipsis}", after.trim_end()),
        highlight,
    )
}

/// The chats that mention `query`, in the order given. `None` once nothing is asked for.
pub(super) fn search(
    chats: &[(SharedString, SharedString, Option<Arc<ChatDetails>>)],
    query: &str,
) -> Option<Vec<ChatHits>> {
    let query = fold(query.trim());
    if query.is_empty() {
        return None;
    }
    Some(
        chats
            .iter()
            .filter_map(|(id, title, details)| {
                let hits: Vec<Hit> = details
                    .iter()
                    .flat_map(|details| &details.messages)
                    .filter_map(|message| {
                        let start = message.folded.find(&query)?;
                        let (text, highlight) = snippet(&message.text, start..start + query.len());
                        Some(Hit {
                            entry: message.entry,
                            from_agent: message.from_agent,
                            snippet: text.into(),
                            highlight,
                        })
                    })
                    .collect();
                (!hits.is_empty() || fold(title).contains(&query)).then(|| ChatHits {
                    id: id.clone(),
                    hits,
                })
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_harness::{ToolCall, ToolDiff};

    fn day(year: i32, month: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(year, month, day).expect("a real day")
    }

    fn chat(id: &str, updated_at: i64) -> HistoryChat {
        HistoryChat {
            id: SharedString::from(id.to_string()),
            kind: plugin_agent_claude::CLAUDE_CODE_PROFILE_ID,
            title: SharedString::from(id.to_string()),
            updated_at,
            pinned: false,
            branch: None,
            native_session_id: None,
            status: ChatStatus::Quiet,
            source: ChatSource::Moon,
            parent: None,
        }
    }

    fn user(text: &str) -> SerializedEntry {
        SerializedEntry::User {
            text: text.into(),
            at: 0,
            attachments: Vec::new(),
            skills: Vec::new(),
            undelivered: false,
        }
    }

    fn agent(text: &str) -> SerializedEntry {
        SerializedEntry::Assistant {
            text: text.into(),
            at: 0,
        }
    }

    fn edit(path: &str, old: Option<&str>, new: &str, status: ToolStatus) -> SerializedEntry {
        SerializedEntry::Tool {
            id: "tool".into(),
            call: ToolCall::ApplyPatch { path: None },
            status,
            output: None,
            diff: Some(ToolDiff {
                path: path.into(),
                old_text: old.map(Into::into),
                new_text: new.into(),
            }),
            annotations: Vec::new(),
        }
    }

    #[test]
    fn days_group_into_sections() {
        let today = day(2026, 1, 3);
        assert_eq!(section(day(2026, 1, 3), today), Section::Today);
        assert_eq!(section(day(2026, 1, 4), today), Section::Today);
        assert_eq!(section(day(2026, 1, 2), today), Section::Yesterday);
        assert_eq!(section(day(2025, 12, 27), today), Section::LastWeek);
        assert_eq!(
            section(day(2025, 12, 26), today),
            Section::Month {
                year: 2025,
                month: 12
            }
        );
    }

    #[test]
    fn pinned_chats_lead_and_side_chats_follow_their_parent() {
        const DAY: i64 = 24 * 60 * 60;
        let now = 400 * DAY;
        let side = |id: &str, parent: &str, updated_at| HistoryChat {
            parent: Some(parent.into()),
            ..chat(id, updated_at)
        };
        let chats = [
            chat("new", now),
            side("new-side", "new", now - 60 * DAY),
            HistoryChat {
                pinned: true,
                ..chat("pinned", now - 90 * DAY)
            },
            chat("old", now - 60 * DAY),
            side("orphan", "deleted", now - 60 * DAY - 1),
        ];
        let entries = arrange(&chats, now);
        let shown: Vec<(&str, bool)> = entries
            .iter()
            .filter_map(|entry| match entry {
                ListEntry::Chat { index, nested } => Some((chats[*index].id.as_ref(), *nested)),
                ListEntry::Section(_) => None,
            })
            .collect();
        assert_eq!(
            shown,
            [
                ("pinned", false),
                ("new", false),
                ("new-side", true),
                ("old", false),
                ("orphan", false),
            ]
        );
        let sections: Vec<Section> = entries
            .iter()
            .filter_map(|entry| match entry {
                ListEntry::Section(section) => Some(*section),
                ListEntry::Chat { .. } => None,
            })
            .collect();
        assert_eq!(sections.len(), 3);
        assert_eq!(sections[..2], [Section::Pinned, Section::Today]);
    }

    #[test]
    fn transcripts_yield_their_messages_and_finished_edits() {
        let transcript = SavedTranscript::EntriesOnly(vec![
            user("Add retry"),
            edit(
                "client.rs",
                Some("a\nb\n"),
                "a\nc\nd\n",
                ToolStatus::Completed,
            ),
            edit("client.rs", None, "x\n", ToolStatus::Completed),
            edit("other.rs", None, "x\n", ToolStatus::Failed),
            agent("Done.\n\nIt   retries."),
        ]);
        let details = read_transcript(&transcript, 7);
        assert_eq!(details.updated_at, 7);
        assert_eq!(details.files, 1);
        assert_eq!((details.additions, details.deletions), (3, 1));
        assert_eq!(details.last_message.as_deref(), Some("Done. It retries."));
        let entries: Vec<usize> = details.messages.iter().map(|found| found.entry).collect();
        assert_eq!(entries, [0, 4], "entries keep their place in the chat");
    }

    #[test]
    fn search_looks_in_titles_and_messages_whatever_the_case() {
        let details = Arc::new(read_transcript(
            &SavedTranscript::EntriesOnly(vec![
                user("Kiểm tra BACKOFF của client"),
                agent("Requests now retry up to 3 times,\nwith a Backoff of 200ms"),
                agent("Nothing here"),
            ]),
            0,
        ));
        let chats = [
            ("a".into(), "Add retry".into(), Some(details)),
            ("b".into(), "Backoff in the updater".into(), None),
            ("c".into(), "Unrelated".into(), None),
        ];
        let found = search(&chats, " backoff ").expect("a query");
        assert_eq!(found.len(), 2);
        assert_eq!(found[0].id.as_ref(), "a");
        let [question, answer] = found[0].hits.as_slice() else {
            panic!("two messages mention it");
        };
        assert!(!question.from_agent && answer.from_agent);
        assert_eq!(&question.snippet[question.highlight.clone()], "BACKOFF");
        assert_eq!(&answer.snippet[answer.highlight.clone()], "Backoff");
        assert!(!answer.snippet.contains('\n'));
        assert!(found[1].hits.is_empty(), "only the title matches");

        assert_eq!(search(&chats, "KIỂM TRA").expect("a query").len(), 1);
        assert_eq!(search(&chats, "webhook"), Some(Vec::new()));
        assert_eq!(search(&chats, "  "), None);
    }

    #[test]
    fn snippets_stay_short_and_start_at_a_word() {
        let text = format!("{}needle {}", "word ".repeat(40), "tail ".repeat(60));
        let start = text.find("needle").expect("present");
        let (line, highlight) = snippet(&text, start..start + 6);
        assert_eq!(&line[highlight], "needle");
        assert!(line.starts_with("word "), "{line}");
        assert!(line.ends_with('…'));
        assert!(line.chars().count() <= SNIPPET_LEAD_CHARS + 6 + SNIPPET_CHARS + 1);
    }
}
