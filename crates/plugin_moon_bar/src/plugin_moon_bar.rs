mod modal;
mod providers;

use std::rc::Rc;

use gpui::{AnyElement, App, KeyBinding, SharedString, Window};
use moon_actions::{OpenSettingsPage, moon_bar::MoonBarMode};
use workspace_spi::{MoonBarItem, MoonBarProvider, moon_bar_providers};

pub const ASK_SETUP_ID: &str = "moon-bar.ask.setup";
pub const ASK_SETUP_LABEL: &str = "No agent ready. Set up agents…";
/// Trailing "Ask an agent" row appended under Files results (V-CMP-06).
pub const ASK_TRAILING_ID: &str = "moon-bar.ask.trailing";

// Shares the user-facing `moon_bar` namespace so keymaps and the action list see one Moon Bar.
gpui::actions!(moon_bar, [TogglePreview]);

pub fn init(cx: &mut App) {
    workspace_spi::activate_contributions(
        "moon.plugin_moon_bar",
        |effects, cx| {
            for provider in providers::builtin_providers() {
                workspace_spi::register_moon_bar_provider(effects, cx, provider);
            }
            let subscription =
                workspace::moon_frame::register_moon_bar_handler(cx, modal::handle_toggle);
            effects.retain_subscription(subscription);
        },
        cx,
    );
    cx.bind_keys([
        KeyBinding::new("escape", menu::Cancel, Some("MoonBar")),
        KeyBinding::new("escape", menu::Cancel, Some("MoonBar > Editor")),
        KeyBinding::new("enter", menu::Confirm, Some("MoonBar > Editor")),
        KeyBinding::new(
            "cmd-enter",
            menu::SecondaryConfirm,
            Some("MoonBar > Editor"),
        ),
        KeyBinding::new("up", menu::SelectPrevious, Some("MoonBar > Editor")),
        KeyBinding::new("down", menu::SelectNext, Some("MoonBar > Editor")),
        KeyBinding::new("tab", TogglePreview, Some("MoonBar > Editor")),
    ]);
}

/// Cells of the MoonBar design card: id, width, height.
pub const MOON_BAR_CELLS: &[(&str, f32, f32)] = &[
    ("open", 680., 300.),
    ("commands", 680., 300.),
    ("empty", 680., 320.),
];

fn preview_file(
    name: &str,
    directory: Option<&str>,
    highlights: Vec<std::ops::Range<usize>>,
) -> MoonBarItem {
    let item = MoonBarItem::new(format!("file:0:{name}"), name.to_string())
        .with_highlights(highlights)
        .with_group(providers::FILES_GROUP);
    match directory {
        Some(directory) => item.with_detail(directory.to_string()),
        None => item,
    }
}

fn preview_command(
    label: &str,
    namespace: &str,
    highlights: Vec<std::ops::Range<usize>>,
) -> MoonBarItem {
    MoonBarItem::new(format!("{namespace}::{label}"), label.to_string())
        .with_highlights(highlights)
        .with_detail(namespace.to_string())
        .with_group(providers::COMMANDS_GROUP)
}

/// Fixed rows for each card cell, built through the same item helpers as live results.
fn preview_cell(id: &str) -> Option<(MoonBarMode, Option<&'static str>, Vec<MoonBarItem>)> {
    match id {
        "open" => {
            let query = "retr";
            let ask_results = [MoonBarItem::new("inline-ask", query)
                .with_icon(ui::IconName::AgentClaude)
                .with_detail("↵ Edit here · ⌘↵ Send to Claude")];
            let mut items = vec![
                preview_file("retry.rs", Some("crates/client"), vec![0..4]),
                preview_file("test_retry.rs", Some("crates/client/tests"), vec![5..9]),
            ];
            items.extend(trailing_ask_item(query, Some(&ask_results)));
            Some((MoonBarMode::Files, Some(query), items))
        }
        "commands" => Some((
            MoonBarMode::Commands,
            Some(">split"),
            vec![
                preview_command("Split Right", "pane", vec![0..5]),
                preview_command("Split Left", "pane", vec![0..5]),
                preview_command("Split Down", "pane", vec![0..5]),
                preview_command("Split Up", "pane", vec![0..5]),
            ],
        )),
        "empty" => Some((
            MoonBarMode::Files,
            None,
            vec![
                preview_file("main.rs", Some("crates/moon/src"), Vec::new()),
                preview_file("retry.rs", Some("crates/client"), Vec::new()),
                preview_file("lib.rs", Some("crates/client/src"), Vec::new()),
                preview_file("Cargo.toml", None, Vec::new()),
                preview_file("README.md", None, Vec::new()),
            ],
        )),
        _ => None,
    }
}

/// Renders one MoonBar card cell, settled at the end of the open motion.
pub fn moon_bar_cell(id: &str, _window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let (mode, typed, items) = preview_cell(id)?;
    Some(modal::render_preview(&mode, typed, &items, 0, cx))
}

/// Splits the editor text into a mode and the query after the prefix.
/// The prefix stays in the editor; this only interprets it.
pub fn parse_moon_bar_input(raw: &str) -> (MoonBarMode, String) {
    let trimmed = raw.trim();
    for name in ["branch:", "project:", "theme:"] {
        if let Some(rest) = trimmed.strip_prefix(name) {
            let picker = name.trim_end_matches(':');
            return (
                MoonBarMode::Picker(SharedString::from(picker)),
                rest.trim().to_string(),
            );
        }
    }
    let Some(first) = trimmed.chars().next() else {
        return (MoonBarMode::Files, String::new());
    };
    let rest = trimmed[first.len_utf8()..].trim().to_string();
    let mode = match first {
        '>' => MoonBarMode::Commands,
        '@' => MoonBarMode::FileSymbols,
        '#' => MoonBarMode::WorkspaceSymbols,
        '%' => MoonBarMode::Text,
        ':' => MoonBarMode::Line,
        '/' => MoonBarMode::Ask,
        _ => return (MoonBarMode::Files, trimmed.to_string()),
    };
    (mode, rest)
}

pub fn provider_for_mode(mode: &MoonBarMode, cx: &App) -> Option<Rc<dyn MoonBarProvider>> {
    moon_bar_providers(cx)
        .into_iter()
        .rev()
        .find(|provider| provider.mode() == *mode)
}

pub fn ask_setup_item() -> MoonBarItem {
    MoonBarItem::new(ASK_SETUP_ID, ASK_SETUP_LABEL)
}

pub fn ask_setup_action() -> OpenSettingsPage {
    OpenSettingsPage {
        page: "Agents".to_string(),
        target: None,
    }
}

/// The settings action for the Ask fallback row. Other rows confirm through a provider.
pub fn confirmation_action(item_id: &str) -> Option<OpenSettingsPage> {
    if item_id == ASK_SETUP_ID {
        Some(ask_setup_action())
    } else {
        None
    }
}

/// Ask row shown only when no Ask provider is registered (G38 owns the real provider).
pub fn fallback_ask_item(cx: &App) -> Option<MoonBarItem> {
    if provider_for_mode(&MoonBarMode::Ask, cx).is_some() {
        None
    } else {
        Some(ask_setup_item().with_icon(ui::IconName::Settings))
    }
}

/// Whether Moon Bar should advertise `/` Ask in the chrome footer.
pub fn ask_mode_available(cx: &App) -> bool {
    provider_for_mode(&MoonBarMode::Ask, cx).is_some()
}

pub const ASK_GROUP: &str = "Ask an agent";
/// Item id the Ask provider uses for a ready agent. Its detail names the agent.
const ASK_PROVIDER_ITEM_ID: &str = "inline-ask";
const ASK_PROVIDER_DETAIL_PREFIX: &str = "↵ Edit here · ⌘↵ Send to ";

/// Agent name the Ask provider put in its row detail, if it named one.
fn agent_name_from_ask_detail(detail: Option<&str>) -> Option<&str> {
    detail?
        .strip_prefix(ASK_PROVIDER_DETAIL_PREFIX)
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

/// The trailing Ask row label, and the byte range of the query inside it.
pub fn ask_row_label(agent_name: Option<&str>, query: &str) -> (String, std::ops::Range<usize>) {
    let head = match agent_name {
        Some(name) => format!("Ask {name}: “"),
        None => "Ask an agent: “".to_string(),
    };
    let start = head.len();
    (format!("{head}{query}…”"), start..start + query.len())
}

/// Trailing Ask row for Files results. `ask_results` is what the Ask provider
/// returned for the query, or `None` when no Ask provider is registered.
pub fn trailing_ask_item(query: &str, ask_results: Option<&[MoonBarItem]>) -> Option<MoonBarItem> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    let Some(results) = ask_results else {
        return Some(
            ask_setup_item()
                .with_icon(ui::IconName::Settings)
                .with_group(ASK_GROUP),
        );
    };
    let first = results.first()?;
    if first.id.as_ref() != ASK_PROVIDER_ITEM_ID {
        return Some(
            ask_setup_item()
                .with_icon(ui::IconName::Settings)
                .with_group(ASK_GROUP),
        );
    }
    let (label, query_range) =
        ask_row_label(agent_name_from_ask_detail(first.detail.as_deref()), query);
    let item = MoonBarItem::new(ASK_TRAILING_ID, label)
        .with_highlights(vec![query_range])
        .with_group(ASK_GROUP);
    Some(match first.icon {
        Some(icon) => item.with_icon(icon),
        None => item.with_icon(ui::IconName::Sparkle),
    })
}

/// Results currently on screen. A refresh bumps the generation and leaves the
/// previous rows in place until a task for that generation applies.
#[derive(Default)]
pub struct ShownItems {
    generation: u64,
    items: Vec<MoonBarItem>,
}

impl ShownItems {
    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn items(&self) -> &[MoonBarItem] {
        &self.items
    }

    pub fn items_mut(&mut self) -> &mut Vec<MoonBarItem> {
        &mut self.items
    }

    pub fn begin_refresh(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    pub fn apply(&mut self, generation: u64, items: Vec<MoonBarItem>) -> bool {
        if generation != self.generation {
            return false;
        }
        self.items = items;
        true
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use super::*;
    use gpui::{App, AppContext, Task, TestAppContext, Window};
    use moon_kernel::EffectScope;
    use workspace_spi::{ConfirmKind, MoonBarProvider, MoonBarQuery, register_moon_bar_provider};

    #[test]
    fn six_prefixes_and_files_without_question_mark() {
        let cases = [
            (">git", MoonBarMode::Commands, "git"),
            ("@main", MoonBarMode::FileSymbols, "main"),
            ("#workspace", MoonBarMode::WorkspaceSymbols, "workspace"),
            ("%needle", MoonBarMode::Text, "needle"),
            (":12", MoonBarMode::Line, "12"),
            ("/how", MoonBarMode::Ask, "how"),
        ];
        for (raw, mode, query) in cases {
            let (parsed, parsed_query) = parse_moon_bar_input(raw);
            assert_eq!(parsed, mode.clone(), "{raw}");
            assert_eq!(parsed_query, query, "{raw}");
            assert_eq!(mode.prefix(), Some(&raw[..1]));
        }

        let (files, query) = parse_moon_bar_input("readme");
        assert_eq!(files, MoonBarMode::Files);
        assert_eq!(query, "readme");
        assert_eq!(MoonBarMode::Files.prefix(), None);

        let (question, query) = parse_moon_bar_input("?help");
        assert_eq!(question, MoonBarMode::Files);
        assert_eq!(query, "?help");

        let (padded, query) = parse_moon_bar_input("  > git status  ");
        assert_eq!(padded, MoonBarMode::Commands);
        assert_eq!(query, "git status");

        let (picker, query) = parse_moon_bar_input("branch:main");
        assert_eq!(picker, MoonBarMode::Picker("branch".into()));
        assert_eq!(query, "main");
        assert_eq!(picker.prefix(), None);

        assert_eq!(
            parse_moon_bar_input("project:moon").0,
            MoonBarMode::Picker("project".into())
        );
        assert_eq!(
            parse_moon_bar_input("theme:nocturne").0,
            MoonBarMode::Picker("theme".into())
        );
        assert_eq!(parse_moon_bar_input(":").0, MoonBarMode::Line);
    }

    #[test]
    fn trailing_ask_row_names_the_agent_and_stays_in_one_group() {
        assert!(trailing_ask_item("  ", None).is_none());

        let setup = trailing_ask_item("retr", None).expect("setup row without provider");
        assert_eq!(setup.id.as_ref(), ASK_SETUP_ID);
        assert_eq!(setup.group.as_deref(), Some(ASK_GROUP));

        let ready = [MoonBarItem::new("inline-ask", "retr")
            .with_icon(ui::IconName::AgentClaude)
            .with_detail("↵ Edit here · ⌘↵ Send to Claude")];
        let row = trailing_ask_item("retr", Some(&ready)).expect("ask row");
        assert_eq!(row.id.as_ref(), ASK_TRAILING_ID);
        assert_eq!(row.label.as_ref(), "Ask Claude: “retr…”");
        assert_eq!(row.icon, Some(ui::IconName::AgentClaude));
        let range = row.label_highlights.first().cloned().expect("query range");
        assert_eq!(&row.label[range], "retr");

        let unnamed = [MoonBarItem::new("inline-ask", "retr")];
        let row = trailing_ask_item("retr", Some(&unnamed)).expect("ask row");
        assert_eq!(row.label.as_ref(), "Ask an agent: “retr…”");
        assert_eq!(row.icon, Some(ui::IconName::Sparkle));

        let not_ready = [MoonBarItem::new(
            "inline-ask.setup",
            "No agent ready. Set up agents…",
        )];
        let row = trailing_ask_item("retr", Some(&not_ready)).expect("setup row");
        assert_eq!(row.id.as_ref(), ASK_SETUP_ID);

        assert!(trailing_ask_item("retr", Some(&[])).is_none());
    }

    #[test]
    fn every_card_cell_has_rows_and_open_ends_with_ask() {
        for (id, width, height) in MOON_BAR_CELLS {
            let (_, _, items) = preview_cell(id).expect("cell data");
            assert!(!items.is_empty(), "{id}");
            assert!(*width >= 640. && *height <= 480., "{id}");
        }
        let (mode, typed, items) = preview_cell("open").expect("open");
        assert_eq!(mode, MoonBarMode::Files);
        assert_eq!(typed, Some("retr"));
        let labels: Vec<_> = items.iter().map(|item| item.label.to_string()).collect();
        assert_eq!(labels, ["retry.rs", "test_retry.rs", "Ask Claude: “retr…”"]);
        assert_eq!(items[1].detail.as_deref(), Some("crates/client/tests"));
        assert!(preview_cell("missing").is_none());
    }

    #[test]
    fn shown_items_ignore_a_stale_generation() {
        let mut shown = ShownItems::default();
        assert!(shown.apply(0, vec![MoonBarItem::new("old", "previous")]));
        let first = shown.begin_refresh();
        let second = shown.begin_refresh();
        assert!(!shown.apply(first, vec![MoonBarItem::new("stale", "stale")]));
        assert_eq!(shown.items()[0].id.as_ref(), "old");
        assert!(shown.apply(second, vec![MoonBarItem::new("fresh", "fresh")]));
        assert_eq!(shown.items()[0].id.as_ref(), "fresh");
        assert_eq!(shown.generation(), second);
    }

    struct FakeAsk;

    impl MoonBarProvider for FakeAsk {
        fn mode(&self) -> MoonBarMode {
            MoonBarMode::Ask
        }

        fn placeholder(&self) -> SharedString {
            "Ask".into()
        }

        fn query(
            &self,
            _query: MoonBarQuery,
            _window: &mut Window,
            _cx: &mut App,
        ) -> Task<Vec<MoonBarItem>> {
            Task::ready(Vec::new())
        }

        fn confirm(
            &self,
            _item: &MoonBarItem,
            _kind: ConfirmKind,
            _window: &mut Window,
            _cx: &mut App,
        ) {
        }
    }

    #[gpui::test]
    fn registers_builtins_and_ask_fallback(cx: &mut App) {
        init(cx);
        let modes: Vec<_> = moon_bar_providers(cx)
            .iter()
            .map(|provider| provider.mode())
            .collect();
        for mode in [
            MoonBarMode::Files,
            MoonBarMode::Commands,
            MoonBarMode::FileSymbols,
            MoonBarMode::Text,
            MoonBarMode::Line,
        ] {
            assert!(modes.contains(&mode), "missing {mode:?}");
        }
        assert!(!modes.iter().any(|mode| matches!(mode, MoonBarMode::Ask)));

        let fallback = fallback_ask_item(cx).expect("ask fallback");
        assert_eq!(fallback.label.as_ref(), ASK_SETUP_LABEL);
        assert_eq!(ask_setup_action().page, "Agents");
        assert_eq!(
            confirmation_action(ASK_SETUP_ID).map(|action| action.page),
            Some("Agents".into())
        );

        let mut scope = EffectScope::default();
        register_moon_bar_provider(&mut scope, cx, Rc::new(FakeAsk));
        assert!(provider_for_mode(&MoonBarMode::Ask, cx).is_some());
        assert!(fallback_ask_item(cx).is_none());
        scope.dispose(cx);
        assert!(provider_for_mode(&MoonBarMode::Ask, cx).is_none());
        assert!(fallback_ask_item(cx).is_some());
    }

    #[gpui::test]
    async fn filter_runs_after_the_foreground_yields(cx: &mut TestAppContext) {
        let started = Arc::new(AtomicBool::new(false));
        let flag = started.clone();
        let task = cx.update(|cx| {
            cx.background_spawn(async move {
                flag.store(true, Ordering::SeqCst);
            })
        });
        assert!(!started.load(Ordering::SeqCst));
        task.await;
        assert!(started.load(Ordering::SeqCst));

        let candidates: Vec<_> = (0..2000)
            .map(|index| {
                fuzzy_nucleo::StringMatchCandidate::new(index, format!("src/file_{index}.rs"))
            })
            .collect();
        let elapsed = std::time::Instant::now();
        let matches = fuzzy_nucleo::match_strings(
            &candidates,
            "file_1",
            fuzzy_nucleo::Case::Ignore,
            fuzzy_nucleo::LengthPenalty::Off,
            50,
        );
        let elapsed = elapsed.elapsed();
        assert!(!matches.is_empty());
        assert!(
            elapsed.as_millis() < 16,
            "fuzzy filter took {}ms",
            elapsed.as_millis()
        );
    }
}
