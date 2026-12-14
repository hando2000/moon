use gpui::{App, Menu, MenuItem, OsAction};
use moon_actions::{Quit, debug_panel, dev, git_panel, project_panel};
use release_channel::ReleaseChannel;
use terminal_view::terminal_panel;

pub fn app_menus(cx: &mut App) -> Vec<Menu> {
    let mut view_items = vec![
        MenuItem::action(
            ui_text::text!("Zoom In"),
            moon_actions::IncreaseBufferFontSize { persist: false },
        ),
        MenuItem::action(
            ui_text::text!("Zoom Out"),
            moon_actions::DecreaseBufferFontSize { persist: false },
        ),
        MenuItem::action(
            ui_text::text!("Reset Zoom"),
            moon_actions::ResetBufferFontSize { persist: false },
        ),
        MenuItem::action(
            ui_text::text!("Reset All Zoom"),
            moon_actions::ResetAllZoom { persist: false },
        ),
        MenuItem::separator(),
        MenuItem::action(
            ui_text::text!("Toggle Left Dock"),
            workspace::ToggleLeftDock,
        ),
        MenuItem::action(
            ui_text::text!("Toggle Right Dock"),
            workspace::ToggleRightDock,
        ),
        MenuItem::action(
            ui_text::text!("Toggle Bottom Dock"),
            workspace::ToggleBottomDock,
        ),
        MenuItem::action(
            ui_text::text!("Toggle All Docks"),
            workspace::ToggleAllDocks,
        ),
        MenuItem::submenu(Menu {
            name: ui_text::text!("Editor Layout"),
            disabled: false,
            window_menu: false,
            items: vec![
                MenuItem::action(ui_text::text!("Split Up"), workspace::SplitUp::default()),
                MenuItem::action(
                    ui_text::text!("Split Down"),
                    workspace::SplitDown::default(),
                ),
                MenuItem::action(
                    ui_text::text!("Split Left"),
                    workspace::SplitLeft::default(),
                ),
                MenuItem::action(
                    ui_text::text!("Split Right"),
                    workspace::SplitRight::default(),
                ),
            ],
        }),
        MenuItem::separator(),
        MenuItem::action(ui_text::text!("Project Panel"), project_panel::ToggleFocus),
        MenuItem::action(ui_text::text!("Outline Panel"), outline_panel::ToggleFocus),
        MenuItem::action(ui_text::text!("Terminal Panel"), terminal_panel::Toggle),
        MenuItem::action(ui_text::text!("Debugger Panel"), debug_panel::ToggleFocus),
        MenuItem::action(ui_text::text!("Git Panel"), git_panel::ToggleFocus),
        MenuItem::separator(),
        MenuItem::action(ui_text::text!("Diagnostics"), diagnostics::Deploy),
        MenuItem::separator(),
    ];

    if ReleaseChannel::try_global(cx) == Some(ReleaseChannel::Dev) {
        view_items.push(MenuItem::action(
            "Toggle GPUI Inspector",
            dev::ToggleInspector,
        ));
        view_items.push(MenuItem::separator());
    }

    vec![
        Menu {
            name: "Moon".into(),
            disabled: false,
            window_menu: false,
            items: vec![
                MenuItem::action(ui_text::text!("About Moon"), moon_actions::About),
                MenuItem::action(ui_text::text!("Check for Updates"), auto_update::Check),
                MenuItem::separator(),
                MenuItem::submenu(Menu::new(ui_text::text!("Settings")).items([
                    MenuItem::action(ui_text::text!("Open Settings"), moon_actions::OpenSettings),
                    MenuItem::action(
                        ui_text::text!("Open Settings File"),
                        super::OpenSettingsFile,
                    ),
                    MenuItem::action(
                        ui_text::text!("Open Project Settings"),
                        moon_actions::OpenProjectSettings,
                    ),
                    MenuItem::action(
                        ui_text::text!("Open Project Settings File"),
                        super::OpenProjectSettingsFile,
                    ),
                    MenuItem::action(
                        ui_text::text!("Open Default Settings"),
                        super::OpenDefaultSettings,
                    ),
                    MenuItem::separator(),
                    MenuItem::action(ui_text::text!("Open Keymap"), moon_actions::OpenKeymap),
                    MenuItem::action(
                        ui_text::text!("Open Keymap File"),
                        moon_actions::OpenKeymapFile,
                    ),
                    MenuItem::action(
                        ui_text::text!("Open Default Key Bindings"),
                        moon_actions::OpenDefaultKeymap,
                    ),
                    MenuItem::separator(),
                    MenuItem::action(
                        ui_text::text!("Select Theme..."),
                        moon_actions::theme_selector::Toggle::default(),
                    ),
                    MenuItem::action(
                        ui_text::text!("Select Icon Theme..."),
                        moon_actions::icon_theme_selector::Toggle::default(),
                    ),
                ])),
                MenuItem::separator(),
                #[cfg(target_os = "macos")]
                MenuItem::os_submenu(ui_text::text!("Services"), gpui::SystemMenuType::Services),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Extensions"),
                    moon_actions::Extensions::default(),
                ),
                #[cfg(not(target_os = "windows"))]
                MenuItem::action(ui_text::text!("Install CLI"), install_cli::InstallCliBinary),
                MenuItem::separator(),
                #[cfg(target_os = "macos")]
                MenuItem::action(ui_text::text!("Hide Moon"), super::Hide),
                #[cfg(target_os = "macos")]
                MenuItem::action(ui_text::text!("Hide Others"), super::HideOthers),
                #[cfg(target_os = "macos")]
                MenuItem::action(ui_text::text!("Show All"), super::ShowAll),
                MenuItem::separator(),
                MenuItem::action(ui_text::text!("Quit Moon"), Quit),
            ],
        },
        Menu {
            name: ui_text::text!("File"),
            disabled: false,
            window_menu: false,
            items: vec![
                MenuItem::action(ui_text::text!("New"), workspace::NewFile),
                MenuItem::action(ui_text::text!("New Window"), workspace::NewWindow),
                MenuItem::separator(),
                #[cfg(not(target_os = "macos"))]
                MenuItem::action(ui_text::text!("Open File..."), workspace::OpenFiles),
                MenuItem::action(
                    if cfg!(not(target_os = "macos")) {
                        ui_text::text!("Open Folder...")
                    } else {
                        ui_text::text!("Open…")
                    },
                    workspace::Open::default(),
                ),
                MenuItem::action(
                    ui_text::text!("Open Recent…"),
                    moon_actions::OpenRecent::default(),
                ),
                MenuItem::action(
                    ui_text::text!("Open Remote…"),
                    moon_actions::OpenRemote::default(),
                ),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Add Folder to Project…"),
                    workspace::AddFolderToProject,
                ),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Save"),
                    workspace::Save { save_intent: None },
                ),
                MenuItem::action(ui_text::text!("Save As…"), workspace::SaveAs),
                MenuItem::action(
                    ui_text::text!("Save All"),
                    workspace::SaveAll { save_intent: None },
                ),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Close Editor"),
                    workspace::CloseActiveItem {
                        save_intent: None,
                        close_pinned: true,
                    },
                ),
                MenuItem::action(ui_text::text!("Close Project"), workspace::CloseProject),
                MenuItem::action(ui_text::text!("Close Window"), workspace::CloseWindow),
            ],
        },
        Menu {
            name: ui_text::text!("Edit"),
            disabled: false,
            window_menu: false,
            items: vec![
                MenuItem::os_action(
                    ui_text::text!("Undo"),
                    editor::actions::Undo,
                    OsAction::Undo,
                ),
                MenuItem::os_action(
                    ui_text::text!("Redo"),
                    editor::actions::Redo,
                    OsAction::Redo,
                ),
                MenuItem::separator(),
                MenuItem::os_action(ui_text::text!("Cut"), editor::actions::Cut, OsAction::Cut),
                MenuItem::os_action(
                    ui_text::text!("Copy"),
                    editor::actions::Copy,
                    OsAction::Copy,
                ),
                MenuItem::action(
                    ui_text::text!("Copy and Trim"),
                    editor::actions::CopyAndTrim,
                ),
                MenuItem::os_action(
                    ui_text::text!("Paste"),
                    editor::actions::Paste,
                    OsAction::Paste,
                ),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Find"),
                    search::buffer_search::Deploy::find(),
                ),
                MenuItem::action(
                    ui_text::text!("Find in Project"),
                    workspace::DeploySearch::default(),
                ),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Toggle Line Comment"),
                    editor::actions::ToggleComments::default(),
                ),
            ],
        },
        Menu {
            name: ui_text::text!("Selection"),
            disabled: false,
            window_menu: false,
            items: vec![
                MenuItem::os_action(
                    ui_text::text!("Select All"),
                    editor::actions::SelectAll,
                    OsAction::SelectAll,
                ),
                MenuItem::action(
                    ui_text::text!("Expand Selection"),
                    editor::actions::SelectLargerSyntaxNode,
                ),
                MenuItem::action(
                    ui_text::text!("Shrink Selection"),
                    editor::actions::SelectSmallerSyntaxNode,
                ),
                MenuItem::action(
                    ui_text::text!("Select Next Sibling"),
                    editor::actions::SelectNextSyntaxNode,
                ),
                MenuItem::action(
                    ui_text::text!("Select Previous Sibling"),
                    editor::actions::SelectPreviousSyntaxNode,
                ),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Add Cursor Above"),
                    editor::actions::AddSelectionAbove {
                        skip_soft_wrap: true,
                    },
                ),
                MenuItem::action(
                    ui_text::text!("Add Cursor Below"),
                    editor::actions::AddSelectionBelow {
                        skip_soft_wrap: true,
                    },
                ),
                MenuItem::action(
                    ui_text::text!("Select Next Occurrence"),
                    editor::actions::SelectNext {
                        replace_newest: false,
                    },
                ),
                MenuItem::action(
                    ui_text::text!("Select Previous Occurrence"),
                    editor::actions::SelectPrevious {
                        replace_newest: false,
                    },
                ),
                MenuItem::action(
                    ui_text::text!("Select All Occurrences"),
                    editor::actions::SelectAllMatches,
                ),
                MenuItem::separator(),
                MenuItem::action(ui_text::text!("Move Line Up"), editor::actions::MoveLineUp),
                MenuItem::action(
                    ui_text::text!("Move Line Down"),
                    editor::actions::MoveLineDown,
                ),
                MenuItem::action(
                    ui_text::text!("Duplicate Selection"),
                    editor::actions::DuplicateLineDown,
                ),
            ],
        },
        Menu {
            name: ui_text::text!("View"),
            disabled: false,
            window_menu: false,
            items: view_items,
        },
        Menu {
            name: ui_text::text!("Go"),
            disabled: false,
            window_menu: false,
            items: vec![
                MenuItem::action(ui_text::text!("Back"), workspace::GoBack),
                MenuItem::action(ui_text::text!("Forward"), workspace::GoForward),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Command Palette..."),
                    moon_actions::command_palette::Toggle,
                ),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Go to File..."),
                    workspace::ToggleFileFinder::default(),
                ),
                // MenuItem::action("Go to Symbol in Project", project_symbols::Toggle),
                MenuItem::action(
                    ui_text::text!("Go to Symbol in Editor..."),
                    moon_actions::outline::ToggleOutline,
                ),
                MenuItem::action(
                    ui_text::text!("Go to Line/Column..."),
                    editor::actions::ToggleGoToLine,
                ),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Go to Definition"),
                    editor::actions::GoToDefinition::default(),
                ),
                MenuItem::action(
                    ui_text::text!("Go to Declaration"),
                    editor::actions::GoToDeclaration::default(),
                ),
                MenuItem::action(
                    ui_text::text!("Go to Type Definition"),
                    editor::actions::GoToTypeDefinition::default(),
                ),
                MenuItem::action(
                    ui_text::text!("Find All References"),
                    editor::actions::FindAllReferences::default(),
                ),
                MenuItem::action(
                    ui_text::text!("Show Incoming Calls"),
                    call_hierarchy::ShowIncomingCalls,
                ),
                MenuItem::action(
                    ui_text::text!("Show Outgoing Calls"),
                    call_hierarchy::ShowOutgoingCalls,
                ),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Next Problem"),
                    editor::actions::GoToDiagnostic::default(),
                ),
                MenuItem::action(
                    ui_text::text!("Previous Problem"),
                    editor::actions::GoToPreviousDiagnostic::default(),
                ),
            ],
        },
        Menu {
            name: ui_text::text!("Run"),
            disabled: false,
            window_menu: false,
            items: vec![
                MenuItem::action(
                    ui_text::text!("Spawn Task"),
                    moon_actions::Spawn::ViaModal {
                        reveal_target: None,
                    },
                ),
                MenuItem::action(ui_text::text!("Start Debugger"), debugger_ui::Start),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Edit tasks.json…"),
                    moon_actions::OpenProjectTasks,
                ),
                MenuItem::action(
                    ui_text::text!("Edit debug.json…"),
                    moon_actions::OpenProjectDebugTasks,
                ),
                MenuItem::separator(),
                MenuItem::action(ui_text::text!("Continue"), debugger_ui::Continue),
                MenuItem::action(ui_text::text!("Step Over"), debugger_ui::StepOver),
                MenuItem::action(ui_text::text!("Step Into"), debugger_ui::StepInto),
                MenuItem::action(ui_text::text!("Step Out"), debugger_ui::StepOut),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Toggle Breakpoint"),
                    editor::actions::ToggleBreakpoint,
                ),
                MenuItem::action(
                    ui_text::text!("Edit Breakpoint"),
                    editor::actions::EditLogBreakpoint,
                ),
                MenuItem::action(
                    ui_text::text!("Clear All Breakpoints"),
                    debugger_ui::ClearAllBreakpoints,
                ),
            ],
        },
        Menu {
            name: ui_text::text!("Window"),
            disabled: false,
            window_menu: true,
            items: vec![
                MenuItem::action(ui_text::text!("Minimize"), super::Minimize),
                MenuItem::action(ui_text::text!("Zoom"), super::Zoom),
                MenuItem::separator(),
            ],
        },
        Menu {
            name: ui_text::text!("Help"),
            disabled: false,
            window_menu: false,
            items: vec![
                MenuItem::action(
                    ui_text::text!("View Release Notes Locally"),
                    auto_update_ui::ViewReleaseNotesLocally,
                ),
                MenuItem::action(
                    ui_text::text!("View Dependency Licenses"),
                    moon_actions::OpenLicenses,
                ),
                MenuItem::action(ui_text::text!("Show Welcome"), onboarding::ShowWelcome),
                MenuItem::separator(),
                MenuItem::action(
                    ui_text::text!("Documentation"),
                    super::OpenBrowser {
                        url: "https://github.com/handonn2000/moon/tree/main/docs".into(),
                    },
                ),
                MenuItem::action(
                    ui_text::text!("Moon Repository"),
                    super::OpenBrowser {
                        url: "https://github.com/handonn2000/moon".into(),
                    },
                ),
            ],
        },
    ]
}
