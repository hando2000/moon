use std::io;
use std::path::{Path, PathBuf};

use gpui::{AnyElement, App, BoxShadow, FontWeight, Hsla, IntoElement, Window, point};
use ui::{ContextMenu, DropdownMenu, DropdownStyle, PhaseLoader, prelude::*};

use crate::progress::{BASE_KEYMAPS, base_keymap_label};
use crate::scene::{EventHandler, OnboardingEvent, Satellite, emit, heading};

const MONO_FONT: &str = "Geist Mono";

/// An editor found on this machine whose settings the Keymap step can import.
#[derive(Clone, Debug, PartialEq)]
pub struct DetectedEditor {
    /// Stable id stored in progress: "vscode", "cursor", "zed", "jetbrains", "sublime".
    pub id: String,
    pub name: SharedString,
    /// Mono detail line, e.g. "42 settings · 12 keybindings".
    pub detail: SharedString,
    pub icon: IconName,
    /// The base keymap that matches this editor, as stored in progress.
    pub base_keymap: &'static str,
}

#[derive(Clone, Debug, PartialEq)]
pub struct KeymapStep {
    pub editors: Vec<DetectedEditor>,
    /// `None` is "Start fresh".
    pub import_from: Option<String>,
    pub base_keymap: String,
    pub install_cli: bool,
    pub show_import_details: bool,
    pub scanning: bool,
}

impl Default for KeymapStep {
    fn default() -> Self {
        Self {
            editors: Vec::new(),
            import_from: None,
            base_keymap: "Moon".to_string(),
            install_cli: true,
            show_import_details: false,
            scanning: false,
        }
    }
}

impl KeymapStep {
    pub fn satellites(&self) -> Vec<Satellite> {
        self.editors
            .iter()
            .map(|editor| Satellite {
                icon: editor.icon,
                lit: self.import_from.as_deref() == Some(editor.id.as_str()),
            })
            .collect()
    }

    fn selected_editor(&self) -> Option<&DetectedEditor> {
        let id = self.import_from.as_deref()?;
        self.editors.iter().find(|editor| editor.id == id)
    }
}

/// What Continue copies into Moon for the current choice, one line per item.
pub fn import_summary(editor: Option<&DetectedEditor>, base_keymap: &str) -> Vec<String> {
    let keymap = base_keymap_label(base_keymap);
    match editor {
        None => vec!["Nothing is imported".to_string()],
        Some(editor) if editor.id == "vscode" || editor.id == "cursor" => vec![
            "Settings from settings.json: editor, terminal, theme, git, panels and tabs"
                .to_string(),
            format!("Base keymap: {keymap}"),
            format!("Keybindings and extensions stay in {}", editor.name),
        ],
        Some(_) => vec![format!("Base keymap only: {keymap}")],
    }
}

pub fn render(
    step: &KeymapStep,
    handler: &Option<EventHandler>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let start_fresh_selected = step.import_from.is_none();
    let editor_rows = step.editors.iter().map(|editor| {
        radio_row(
            SharedString::from(format!("keymap-source-{}", editor.id)),
            editor.name.clone(),
            editor.detail.clone(),
            step.import_from.as_deref() == Some(editor.id.as_str()),
            emit(
                handler,
                OnboardingEvent::SelectImportSource(Some(editor.id.clone())),
            ),
            cx,
        )
        .into_any_element()
    });
    let start_fresh = radio_row(
        "keymap-source-start-fresh".into(),
        "Start fresh".into(),
        "Moon keymap".into(),
        start_fresh_selected,
        emit(handler, OnboardingEvent::SelectImportSource(None)),
        cx,
    );

    v_flex()
        .gap_5()
        .child(heading(
            "Bring your muscle memory",
            Some("Moon looked for your other editors on this Mac."),
            cx,
        ))
        .child(
            v_flex()
                .gap(px(8.))
                .when(step.scanning, |this| this.child(scanning_row(cx)))
                .when(!step.scanning, |this| this.children(editor_rows))
                .child(start_fresh),
        )
        .child(options_row(step, handler, window, cx))
        .child(note(step, handler, cx))
        .into_any_element()
}

fn inset_ring(color: Hsla, width: f32) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color,
        offset: point(px(0.), px(0.)),
        blur_radius: px(0.),
        spread_radius: px(width),
        inset: true,
    }]
}

fn radio_row(
    id: SharedString,
    name: SharedString,
    detail: SharedString,
    selected: bool,
    on_click: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let moon = cx.theme().moon();
    let colors = cx.theme().colors();
    h_flex()
        .id(id)
        .gap(px(10.))
        .items_center()
        .px(px(14.))
        .py(px(10.))
        .min_h(px(56.))
        .rounded_lg()
        .bg(moon.surface_panel)
        .cursor_pointer()
        .when(selected, |this| {
            this.shadow(inset_ring(moon.accent_human, 1.))
        })
        .on_click(on_click)
        .child(
            div()
                .w(px(20.))
                .flex_none()
                .child(div().size(px(14.)).rounded_full().shadow(if selected {
                    inset_ring(moon.accent_human, 4.)
                } else {
                    inset_ring(moon.border_control, 1.5)
                })),
        )
        .child(
            v_flex()
                .min_w_0()
                .child(
                    div()
                        .text_size(px(13.))
                        .line_height(px(20.))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(colors.text)
                        .child(name),
                )
                .child(
                    div()
                        .font_family(SharedString::from(MONO_FONT))
                        .text_size(px(12.))
                        .line_height(px(18.))
                        .text_color(colors.text_placeholder)
                        .child(detail),
                ),
        )
}

fn scanning_row(cx: &App) -> impl IntoElement {
    h_flex()
        .gap(px(10.))
        .items_center()
        .px(px(14.))
        .py(px(10.))
        .text_size(px(12.))
        .text_color(cx.theme().colors().text_muted)
        .child(PhaseLoader::new("keymap-editor-scan").size(px(14.)))
        .child("Looking for other editors…")
}

fn inline_code(text: &'static str, cx: &App) -> impl IntoElement {
    div()
        .font_family(SharedString::from(MONO_FONT))
        .text_size(px(12.))
        .text_color(cx.theme().colors().text_muted)
        .child(text)
}

fn base_keymap_dropdown(
    step: &KeymapStep,
    handler: &Option<EventHandler>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    let current = step.base_keymap.clone();
    let handler = handler.clone();
    let menu = ContextMenu::build(window, cx, move |mut menu, _, _| {
        for (name, label) in BASE_KEYMAPS {
            let handler = handler.clone();
            menu = menu.toggleable_entry(
                label,
                current == name,
                IconPosition::Start,
                None,
                move |window, cx| {
                    if let Some(handler) = &handler {
                        handler(&OnboardingEvent::SelectBaseKeymap(name), window, cx);
                    }
                },
            );
        }
        menu
    });
    DropdownMenu::new(
        "keymap-base-keymap",
        base_keymap_label(&step.base_keymap).to_string(),
        menu,
    )
    .style(DropdownStyle::Outlined)
    .trigger_size(ButtonSize::Compact)
    .aria_label("Base keymap")
}

fn install_cli_checkbox(
    step: &KeymapStep,
    handler: &Option<EventHandler>,
    cx: &App,
) -> impl IntoElement {
    let moon = cx.theme().moon();
    h_flex()
        .id("keymap-install-cli")
        .gap(px(6.))
        .items_center()
        .cursor_pointer()
        .on_click(emit(
            handler,
            OnboardingEvent::SetInstallCli(!step.install_cli),
        ))
        .child(
            div()
                .size(px(14.))
                .rounded(px(4.))
                .when(step.install_cli, |this| this.bg(moon.accent_human))
                .when(!step.install_cli, |this| {
                    this.shadow(inset_ring(moon.border_control, 1.5))
                }),
        )
        .child("Install the")
        .child(inline_code("moon", cx))
        .child("command in your shell")
}

fn options_row(
    step: &KeymapStep,
    handler: &Option<EventHandler>,
    window: &mut Window,
    cx: &mut App,
) -> impl IntoElement {
    h_flex()
        .flex_wrap()
        .gap(px(14.))
        .items_center()
        .text_size(px(12.))
        .text_color(cx.theme().colors().text_muted)
        .child(
            h_flex()
                .gap(px(6.))
                .items_center()
                .child("Base keymap")
                .child(base_keymap_dropdown(step, handler, window, cx)),
        )
        .child(install_cli_checkbox(step, handler, cx))
}

fn note(step: &KeymapStep, handler: &Option<EventHandler>, cx: &App) -> impl IntoElement {
    let colors = cx.theme().colors();
    let toggle_label = if step.show_import_details {
        "What will be imported ▾"
    } else {
        "What will be imported ▸"
    };
    v_flex()
        .gap(px(6.))
        .text_size(px(12.))
        .line_height(px(18.))
        .text_color(colors.text_placeholder)
        .child(
            h_flex()
                .flex_wrap()
                .gap_1()
                .items_center()
                .child("Open folders with")
                .child(inline_code("moon .", cx))
                .child("from Terminal.")
                .child(
                    div()
                        .id("keymap-import-details")
                        .cursor_pointer()
                        .text_color(colors.text_accent)
                        .on_click(emit(handler, OnboardingEvent::ToggleImportDetails))
                        .child(toggle_label),
                ),
        )
        .when(step.show_import_details, |this| {
            this.child(
                v_flex().gap(px(2.)).pl(px(12.)).children(
                    import_summary(step.selected_editor(), &step.base_keymap)
                        .into_iter()
                        .map(|line| div().child(format!("· {line}"))),
                ),
            )
        })
}

/// Looks for other editors' settings on this machine. Runs on a background thread.
pub fn detect_editors() -> Vec<DetectedEditor> {
    detect_editors_in(paths::home_dir(), ConfigLayout::current())
}

/// Where an operating system keeps per-user application data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigLayout {
    MacOs,
    Linux,
    Windows,
}

impl ConfigLayout {
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else {
            Self::Linux
        }
    }

    fn application_data(self, home: &Path) -> PathBuf {
        match self {
            Self::MacOs => home.join("Library").join("Application Support"),
            Self::Linux => home.join(".config"),
            Self::Windows => home.join("AppData").join("Roaming"),
        }
    }

    fn sublime_folder(self) -> &'static str {
        match self {
            Self::MacOs | Self::Windows => "Sublime Text",
            Self::Linux => "sublime-text",
        }
    }
}

pub fn detect_editors_in(home: &Path, layout: ConfigLayout) -> Vec<DetectedEditor> {
    let application_data = layout.application_data(home);
    let mut editors = Vec::new();

    let code_editors = [
        (
            "vscode",
            "VS Code",
            "Code",
            ".vscode",
            IconName::EditorVsCode,
            "VSCode",
        ),
        (
            "cursor",
            "Cursor",
            "Cursor",
            ".cursor",
            IconName::EditorCursor,
            "Cursor",
        ),
    ];
    for (id, name, data_folder, extensions_folder, icon, base_keymap) in code_editors {
        let user_folder = application_data.join(data_folder).join("User");
        let extensions = home.join(extensions_folder).join("extensions");
        if !is_dir(&application_data.join(data_folder)) && !is_dir(&extensions) {
            continue;
        }
        let detail = code_editor_detail(
            count_settings(&user_folder.join("settings.json")),
            count_keybindings(&user_folder.join("keybindings.json")),
            count_extensions(&extensions),
        );
        editors.push(DetectedEditor {
            id: id.to_string(),
            name: name.into(),
            detail: detail.into(),
            icon,
            base_keymap,
        });
    }

    let zed_folder = home.join(".config").join("zed");
    let zed_files: Vec<&str> = ["settings.json", "keymap.json"]
        .into_iter()
        .filter(|file| is_file(&zed_folder.join(file)))
        .collect();
    if !zed_files.is_empty() {
        editors.push(DetectedEditor {
            id: "zed".to_string(),
            name: "Zed".into(),
            detail: zed_files.join(" · ").into(),
            icon: IconName::Keyboard,
            base_keymap: "Moon",
        });
    }

    let keymap_only_editors = [
        (
            "jetbrains",
            "JetBrains",
            application_data.join("JetBrains"),
            IconName::EditorJetBrains,
            "JetBrains",
        ),
        (
            "sublime",
            "Sublime Text",
            application_data.join(layout.sublime_folder()),
            IconName::EditorSublime,
            "SublimeText",
        ),
    ];
    for (id, name, folder, icon, base_keymap) in keymap_only_editors {
        if is_dir(&folder) {
            editors.push(DetectedEditor {
                id: id.to_string(),
                name: name.into(),
                detail: BASE_KEYMAP_ONLY.into(),
                icon,
                base_keymap,
            });
        }
    }

    editors
}

const BASE_KEYMAP_ONLY: &str = "Base keymap only";

/// "42 settings · 12 keybindings · 9 extensions", leaving out what was not found.
pub fn code_editor_detail(
    settings: Option<usize>,
    keybindings: Option<usize>,
    extensions: Option<usize>,
) -> String {
    let parts: Vec<String> = [
        (settings, "setting", "settings"),
        (keybindings, "keybinding", "keybindings"),
        (extensions, "extension", "extensions"),
    ]
    .into_iter()
    .filter_map(|(count, singular, plural)| {
        let count = count?;
        Some(format!(
            "{count} {}",
            if count == 1 { singular } else { plural }
        ))
    })
    .collect();
    if parts.is_empty() {
        BASE_KEYMAP_ONLY.to_string()
    } else {
        parts.join(" · ")
    }
}

fn is_dir(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(metadata) => metadata.is_dir(),
        Err(error) => {
            log_unexpected(path, &error);
            false
        }
    }
}

fn is_file(path: &Path) -> bool {
    match std::fs::metadata(path) {
        Ok(metadata) => metadata.is_file(),
        Err(error) => {
            log_unexpected(path, &error);
            false
        }
    }
}

fn log_unexpected(path: &Path, error: &io::Error) {
    if error.kind() != io::ErrorKind::NotFound {
        zlog::warn!("could not read {}: {error}", path.display());
    }
}

fn read_json(path: &Path) -> Option<serde_json::Value> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) => {
            log_unexpected(path, &error);
            return None;
        }
    };
    if content.trim().is_empty() {
        return None;
    }
    match serde_json_lenient::from_str(&content) {
        Ok(value) => Some(value),
        Err(error) => {
            zlog::warn!("could not parse {}: {error}", path.display());
            None
        }
    }
}

fn count_settings(path: &Path) -> Option<usize> {
    match read_json(path)? {
        serde_json::Value::Object(settings) => Some(settings.len()),
        _ => None,
    }
}

fn count_keybindings(path: &Path) -> Option<usize> {
    match read_json(path)? {
        serde_json::Value::Array(keybindings) => Some(keybindings.len()),
        _ => None,
    }
}

fn count_extensions(path: &Path) -> Option<usize> {
    let entries = match std::fs::read_dir(path) {
        Ok(entries) => entries,
        Err(error) => {
            log_unexpected(path, &error);
            return None;
        }
    };
    let count = entries
        .filter_map(|entry| match entry {
            Ok(entry) => Some(entry),
            Err(error) => {
                log_unexpected(path, &error);
                None
            }
        })
        .filter(|entry| {
            !entry.file_name().to_string_lossy().starts_with('.')
                && entry.file_type().is_ok_and(|file_type| file_type.is_dir())
        })
        .count();
    Some(count)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn write(path: &Path, content: &str) {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).expect("create fixture folder");
        }
        fs::write(path, content).expect("write fixture file");
    }

    fn editor(id: &str) -> DetectedEditor {
        DetectedEditor {
            id: id.to_string(),
            name: "VS Code".into(),
            detail: SharedString::default(),
            icon: IconName::EditorVsCode,
            base_keymap: "VSCode",
        }
    }

    #[test]
    fn detects_vs_code_with_jsonc_settings() {
        let home = tempfile::tempdir().expect("tempdir");
        let user = home.path().join(".config/Code/User");
        write(
            &user.join("settings.json"),
            r#"{
                // editor
                "editor.fontSize": 13,
                /* theme */
                "workbench.colorTheme": "Dark",
                "files.autoSave": "afterDelay",
            }"#,
        );
        write(
            &user.join("keybindings.json"),
            r#"[
                // save
                { "key": "ctrl+s", "command": "save" },
                { "key": "ctrl+p", "command": "open" },
            ]"#,
        );
        let extensions = home.path().join(".vscode/extensions");
        fs::create_dir_all(extensions.join("rust-lang.rust-analyzer-1.0.0")).expect("mkdir");
        fs::create_dir_all(extensions.join(".obsolete-folder")).expect("mkdir");
        write(&extensions.join("extensions.json"), "[]");
        write(&extensions.join(".obsolete"), "{}");

        let editors = detect_editors_in(home.path(), ConfigLayout::Linux);
        assert_eq!(editors.len(), 1);
        let vscode = &editors[0];
        assert_eq!(vscode.id, "vscode");
        assert_eq!(vscode.base_keymap, "VSCode");
        assert_eq!(
            vscode.detail.as_ref(),
            "3 settings · 2 keybindings · 1 extension"
        );
    }

    #[test]
    fn detects_mac_paths_and_orders_editors() {
        let home = tempfile::tempdir().expect("tempdir");
        let support = home.path().join("Library/Application Support");
        write(&support.join("Cursor/User/settings.json"), "{}");
        fs::create_dir_all(support.join("JetBrains")).expect("mkdir");
        fs::create_dir_all(support.join("Sublime Text")).expect("mkdir");
        fs::create_dir_all(home.path().join(".vscode/extensions/one")).expect("mkdir");
        write(&home.path().join(".config/zed/keymap.json"), "[]");

        let editors = detect_editors_in(home.path(), ConfigLayout::MacOs);
        let ids: Vec<&str> = editors.iter().map(|editor| editor.id.as_str()).collect();
        assert_eq!(ids, ["vscode", "cursor", "zed", "jetbrains", "sublime"]);
        assert_eq!(editors[0].detail.as_ref(), "1 extension");
        assert_eq!(editors[1].detail.as_ref(), "0 settings");
        assert_eq!(editors[2].detail.as_ref(), "keymap.json");
        assert_eq!(editors[2].base_keymap, "Moon");
        assert_eq!(editors[3].detail.as_ref(), "Base keymap only");
        assert_eq!(editors[4].base_keymap, "SublimeText");
    }

    #[test]
    fn detects_zed_with_one_file() {
        let home = tempfile::tempdir().expect("tempdir");
        write(&home.path().join(".config/zed/settings.json"), "{}");
        let editors = detect_editors_in(home.path(), ConfigLayout::Linux);
        assert_eq!(editors.len(), 1);
        assert_eq!(editors[0].id, "zed");
        assert_eq!(editors[0].detail.as_ref(), "settings.json");
    }

    #[test]
    fn detects_nothing_in_an_empty_home() {
        let home = tempfile::tempdir().expect("tempdir");
        assert!(detect_editors_in(home.path(), ConfigLayout::Linux).is_empty());
        assert!(detect_editors_in(home.path(), ConfigLayout::MacOs).is_empty());
    }

    #[test]
    fn unparsable_settings_are_left_out_of_the_detail() {
        let home = tempfile::tempdir().expect("tempdir");
        let user = home.path().join(".config/Code/User");
        write(&user.join("settings.json"), "{ not json");
        write(&user.join("keybindings.json"), "");
        let editors = detect_editors_in(home.path(), ConfigLayout::Linux);
        assert_eq!(editors[0].detail.as_ref(), "Base keymap only");
    }

    #[test]
    fn formats_the_detail_line() {
        assert_eq!(
            code_editor_detail(Some(42), Some(12), Some(9)),
            "42 settings · 12 keybindings · 9 extensions"
        );
        assert_eq!(
            code_editor_detail(Some(1), None, Some(0)),
            "1 setting · 0 extensions"
        );
        assert_eq!(code_editor_detail(None, None, None), "Base keymap only");
    }

    #[test]
    fn summarizes_what_will_be_imported() {
        assert_eq!(import_summary(None, "Moon"), ["Nothing is imported"]);
        let vscode = import_summary(Some(&editor("vscode")), "VSCode");
        assert_eq!(vscode.len(), 3);
        assert_eq!(vscode[1], "Base keymap: VS Code");
        assert_eq!(
            import_summary(Some(&editor("jetbrains")), "JetBrains"),
            ["Base keymap only: JetBrains"]
        );
    }
}
