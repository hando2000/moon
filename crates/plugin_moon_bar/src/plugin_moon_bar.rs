mod modal;
mod providers;

use std::rc::Rc;

use gpui::{App, KeyBinding, SharedString};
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
            let subscription = workspace::moon_frame::register_moon_bar_handler(
                cx,
                modal::handle_toggle,
            );
            effects.retain_subscription(subscription);
        },
        cx,
    );
    cx.bind_keys([
        KeyBinding::new("escape", menu::Cancel, Some("MoonBar")),
        KeyBinding::new("escape", menu::Cancel, Some("MoonBar > Editor")),
        KeyBinding::new("enter", menu::Confirm, Some("MoonBar > Editor")),
        KeyBinding::new("cmd-enter", menu::SecondaryConfirm, Some("MoonBar > Editor")),
        KeyBinding::new("up", menu::SelectPrevious, Some("MoonBar > Editor")),
        KeyBinding::new("down", menu::SelectNext, Some("MoonBar > Editor")),
        KeyBinding::new("tab", TogglePreview, Some("MoonBar > Editor")),
    ]);
}

/// Splits the editor text into a mode and the query after the prefix.
/// The prefix stays in the editor; this only interprets it.
pub fn parse_moon_bar_input(raw: &str) -> (MoonBarMode, String) {
    let trimmed = raw.trim();
    for name in ["branch:", "project:", "theme:"] {
        if let Some(rest) = trimmed.strip_prefix(name) {
            let picker = name.trim_end_matches(':');
            return (MoonBarMode::Picker(SharedString::from(picker)), rest.trim().to_string());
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

/// Trailing Ask row for Files results: live Ask when Agents is on, setup CTA when off.
pub fn trailing_ask_item(query: &str, cx: &App) -> Option<MoonBarItem> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    if provider_for_mode(&MoonBarMode::Ask, cx).is_some() {
        Some(
            MoonBarItem::new(ASK_TRAILING_ID, format!("Ask an agent: \"{query}\"…"))
                .with_group("Ask an agent")
                .with_icon(ui::IconName::Sparkle),
        )
    } else {
        fallback_ask_item(cx).map(|item| item.with_group("Ask an agent"))
    }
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

        assert_eq!(parse_moon_bar_input("project:moon").0, MoonBarMode::Picker("project".into()));
        assert_eq!(parse_moon_bar_input("theme:nocturne").0, MoonBarMode::Picker("theme".into()));
        assert_eq!(parse_moon_bar_input(":").0, MoonBarMode::Line);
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
        assert_eq!(confirmation_action(ASK_SETUP_ID).map(|action| action.page), Some("Agents".into()));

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
