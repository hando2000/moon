mod agent_settings;
mod components;
mod page_data;
mod project_config;
pub use project_config::open_project_config;

use anyhow::{Context as _, Result};
use editor::{Editor, EditorEvent};
use futures::{StreamExt, channel::mpsc};
use fuzzy::StringMatchCandidate;
use gpui::{
    Action, App, AsyncApp, ClipboardItem, DEFAULT_ADDITIONAL_WINDOW_SIZE, Div, Entity, FocusHandle,
    Focusable, Global, KeyContext, ListState, ReadGlobal as _, Role, ScrollHandle, Stateful,
    Subscription, Task, TitlebarOptions, UniformListScrollHandle, WeakEntity, Window, WindowBounds,
    WindowHandle, WindowOptions, actions, div, list, point, prelude::*, px, uniform_list,
};

use language::{Buffer, DiskState};
use platform_title_bar::PlatformTitleBar;
use project::{Project, ProjectPath, Worktree, WorktreeId};
use release_channel::ReleaseChannel;
use schemars::JsonSchema;
use serde::Deserialize;
use settings::{
    IntoGpui, Settings, SettingsContent, SettingsStore, initial_project_settings_content,
};
use std::{
    any::{Any, TypeId, type_name},
    cell::RefCell,
    collections::HashMap,
    num::{NonZero, NonZeroU32},
    ops::Range,
    rc::Rc,
    sync::{Arc, LazyLock, RwLock},
    time::Duration,
};
use theme_settings::ThemeSettings;
use ui::{
    Banner, ContextMenu, Divider, DropdownMenu, DropdownStyle, IconButtonShape, KeyBinding,
    KeybindingHint, PopoverMenu, Scrollbars, Switch, Tooltip, TreeViewItem, WithScrollbar,
    prelude::*,
};

use moon_actions::{
    OpenProjectSettings, OpenSettings, OpenSettingsAt, OpenSettingsAtTarget, OpenSettingsPage,
};
use util::{ResultExt as _, paths::PathStyle, rel_path::RelPath};
use workspace::{
    AppState, MultiWorkspace, OpenOptions, OpenVisible, Workspace, WorkspaceSettings,
    client_side_decorations,
};

use crate::components::{
    EnumVariantDropdown, NumberField, NumberFieldMode, NumberFieldType, SettingsInputField,
    SettingsSectionHeader, font_picker, icon_theme_picker, setting_value_label,
    text_field_a11y_state, theme_picker,
};

pub use agent_settings::{
    AgentAvailability, AgentCheckReport, AgentProviderMetadata, set_agent_providers,
};

struct SettingsRuntimeProfile {
    id: &'static str,
    feature_tags: &'static [&'static str],
}

impl Global for SettingsRuntimeProfile {}

pub fn set_runtime_profile(id: &'static str, feature_tags: &'static [&'static str], cx: &mut App) {
    cx.set_global(SettingsRuntimeProfile { id, feature_tags });
}

impl SettingsRuntimeProfile {
    fn includes(feature: &str, cx: &App) -> bool {
        cx.try_global::<Self>()
            .is_none_or(|profile| profile.feature_tags.contains(&feature))
    }

    fn render(&self) -> impl IntoElement {
        let profile = match self.id {
            "default" => ui_text::text!("Default"),
            id => SharedString::new_static(id),
        };
        let features = [
            ("agents", ui_text::text!("Agent Chat")),
            ("terminal", ui_text::text!("Terminal")),
            ("git", ui_text::text!("Git")),
            ("debugger", ui_text::text!("Debugger")),
            ("code-navigation", ui_text::text!("Code Navigation")),
            ("previews", ui_text::text!("File Previews")),
            ("kernel-inspector", ui_text::text!("Plugin Inspector")),
        ];
        let enabled = features
            .iter()
            .filter(|(tag, _)| self.feature_tags.contains(tag))
            .map(|(_, name)| name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        let extensions = if self.feature_tags.contains(&"extensions") {
            ui_text::text!(
                "Install or remove extensions from the Extensions page while Moon is running."
            )
        } else {
            ui_text::text!("Extensions are unavailable in this profile.")
        };
        v_flex()
            .gap_2()
            .child(Label::new(ui_text::text!(
                "{profile} runtime profile",
                profile = profile
            )))
            .child(
                Label::new(ui_text::text!("Built-in features are enabled by default."))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .when(!enabled.is_empty(), |container| {
                container.child(
                    Label::new(ui_text::text!(
                        "Built-in features selected at launch include {features}.",
                        features = enabled
                    ))
                    .size(LabelSize::Small),
                )
            })
            .child(Label::new(extensions).size(LabelSize::Small))
    }
}

const NAVBAR_CONTAINER_TAB_INDEX: isize = 0;
const NAVBAR_GROUP_TAB_INDEX: isize = 1;

const HEADER_CONTAINER_TAB_INDEX: isize = 2;
const HEADER_GROUP_TAB_INDEX: isize = 3;

const CONTENT_CONTAINER_TAB_INDEX: isize = 4;
const CONTENT_GROUP_TAB_INDEX: isize = 5;

const SIDEBAR_WIDTH: Pixels = px(240.);
const CONTENT_MIN_WIDTH: Pixels = px(400.);
const CONTENT_MAX_WIDTH: Pixels = px(720.);
/// Page content horizontal inset — design token `space-12` (48px at 16px rem).
const PAGE_MARGIN: Rems = Rems(3.0);

actions!(
    settings_editor,
    [
        /// Minimizes the settings UI window.
        Minimize,
        /// Toggles focus between the navbar and the main content.
        ToggleFocusNav,
        /// Expands the navigation entry.
        ExpandNavEntry,
        /// Collapses the navigation entry.
        CollapseNavEntry,
        /// Focuses the next file in the file list.
        FocusNextFile,
        /// Focuses the previous file in the file list.
        FocusPreviousFile,
        /// Opens an editor for the current file
        OpenCurrentFile,
        /// Focuses the previous root navigation entry.
        FocusPreviousRootNavEntry,
        /// Focuses the next root navigation entry.
        FocusNextRootNavEntry,
        /// Focuses the first navigation entry.
        FocusFirstNavEntry,
        /// Focuses the last navigation entry.
        FocusLastNavEntry,
        /// Focuses and opens the next navigation entry without moving focus to content.
        FocusNextNavEntry,
        /// Focuses and opens the previous navigation entry without moving focus to content.
        FocusPreviousNavEntry
    ]
);

#[derive(Action, PartialEq, Eq, Clone, Copy, Debug, JsonSchema, Deserialize)]
#[action(namespace = settings_editor)]
struct FocusFile(pub u32);

struct SettingField<T: 'static> {
    pick: fn(&SettingsContent) -> Option<&T>,
    write: fn(&mut SettingsContent, Option<T>, &App),

    /// A json-path-like string that gives a unique-ish string that identifies
    /// where in the JSON the setting is defined.
    ///
    /// The syntax is `jq`-like, but modified slightly to be URL-safe (and
    /// without the leading dot), e.g. `foo.bar`.
    ///
    /// They are URL-safe (this is important since links are the main use-case
    /// for these paths).
    ///
    /// There are a couple of special cases:
    /// - discrimminants are represented with a trailing `$`, for example
    /// `terminal.working_directory$`. This is to distinguish the discrimminant
    /// setting (i.e. the setting that changes whether the value is a string or
    /// an object) from the setting in the case that it is a string.
    /// - language-specific settings begin `languages.$(language)`. Links
    /// targeting these settings should take the form `languages/Rust/...`, for
    /// example, but are not currently supported.
    json_path: Option<&'static str>,
}

impl<T: 'static> Clone for SettingField<T> {
    fn clone(&self) -> Self {
        *self
    }
}

// manual impl because derive puts a Copy bound on T, which is inaccurate in our case
impl<T: 'static> Copy for SettingField<T> {}

/// Helper for unimplemented settings, used in combination with `SettingField::unimplemented`
/// to keep the setting around in the UI with valid pick and write implementations, but don't actually try to render it.
/// TODO(settings_ui): In non-dev builds (`#[cfg(not(debug_assertions))]`) make this render as edit-in-json
#[derive(Clone, Copy)]
struct UnimplementedSettingField;

impl PartialEq for UnimplementedSettingField {
    fn eq(&self, _other: &Self) -> bool {
        true
    }
}

impl<T: 'static> SettingField<T> {
    /// Helper for settings with types that are not yet implemented.
    #[allow(unused)]
    fn unimplemented(self) -> SettingField<UnimplementedSettingField> {
        SettingField {
            pick: |_| Some(&UnimplementedSettingField),
            write: |_, _, _| unreachable!(),
            json_path: self.json_path,
        }
    }
}

trait AnySettingField {
    fn as_any(&self) -> &dyn Any;
    fn type_name(&self) -> &'static str;
    fn type_id(&self) -> TypeId;
    // Returns the file this value was set in and true, or File::Default and false to indicate it was not found in any file (missing default)
    fn file_set_in(&self, file: SettingsUiFile, cx: &App) -> (settings::SettingsFile, bool);
    fn reset_to_default_fn(
        &self,
        current_file: &SettingsUiFile,
        file_set_in: &settings::SettingsFile,
        cx: &App,
    ) -> Option<Box<dyn Fn(&mut Window, &mut App)>>;

    fn json_path(&self) -> Option<&'static str>;
}

impl<T: PartialEq + Clone + Send + Sync + 'static> AnySettingField for SettingField<T> {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn type_name(&self) -> &'static str {
        type_name::<T>()
    }

    fn type_id(&self) -> TypeId {
        TypeId::of::<T>()
    }

    fn file_set_in(&self, file: SettingsUiFile, cx: &App) -> (settings::SettingsFile, bool) {
        let (file, value) = cx
            .global::<SettingsStore>()
            .get_value_from_file(file.to_settings(), self.pick);
        return (file, value.is_some());
    }

    fn reset_to_default_fn(
        &self,
        current_file: &SettingsUiFile,
        file_set_in: &settings::SettingsFile,
        cx: &App,
    ) -> Option<Box<dyn Fn(&mut Window, &mut App)>> {
        if file_set_in == &settings::SettingsFile::Default {
            return None;
        }
        if file_set_in != &current_file.to_settings() {
            return None;
        }
        let this = *self;
        let store = SettingsStore::global(cx);
        let default_value = (this.pick)(store.raw_default_settings());
        let is_default = store
            .get_content_for_file(file_set_in.clone())
            .map_or(None, this.pick)
            == default_value;
        if is_default {
            return None;
        }
        let current_file = current_file.clone();

        return Some(Box::new(move |window, cx| {
            let store = SettingsStore::global(cx);
            let default_value = (this.pick)(store.raw_default_settings());
            let is_set_somewhere_other_than_default = store
                .get_value_up_to_file(current_file.to_settings(), this.pick)
                .0
                != settings::SettingsFile::Default;
            let value_to_set = if is_set_somewhere_other_than_default {
                default_value.cloned()
            } else {
                None
            };
            update_settings_file(current_file.clone(), window, cx, move |settings, app| {
                (this.write)(settings, value_to_set, app);
            })
            // todo(settings_ui): Don't log err
            .log_err();
        }));
    }

    fn json_path(&self) -> Option<&'static str> {
        self.json_path
    }
}

#[derive(Default, Clone)]
struct SettingFieldRenderer {
    renderers: Rc<
        RefCell<
            HashMap<
                TypeId,
                Box<
                    dyn Fn(
                        &SettingsWindow,
                        &SettingItem,
                        SettingsUiFile,
                        Option<&SettingsFieldMetadata>,
                        bool,
                        &mut Window,
                        &mut Context<SettingsWindow>,
                    ) -> Stateful<Div>,
                >,
            >,
        >,
    >,
    #[cfg(test)]
    dropdown_labels: Vec<(&'static str, &'static [&'static str])>,
}

impl Global for SettingFieldRenderer {}

impl SettingFieldRenderer {
    fn add_dropdown_renderer<T>(&mut self) -> &mut Self
    where
        T: strum::VariantArray + strum::VariantNames + Copy + PartialEq + Send + Sync + 'static,
    {
        #[cfg(test)]
        self.dropdown_labels
            .push((type_name::<T>(), <T as strum::VariantNames>::VARIANTS));
        self.add_basic_renderer::<T>(render_dropdown)
    }

    fn add_basic_renderer<T: 'static>(
        &mut self,
        render_control: impl Fn(
            SettingField<T>,
            SettingsUiFile,
            Option<&SettingsFieldMetadata>,
            SharedString,
            SharedString,
            &mut Window,
            &mut App,
        ) -> AnyElement
        + 'static,
    ) -> &mut Self {
        self.add_renderer(
            move |settings_window: &SettingsWindow,
                  item: &SettingItem,
                  field: SettingField<T>,
                  settings_file: SettingsUiFile,
                  metadata: Option<&SettingsFieldMetadata>,
                  sub_field: bool,
                  window: &mut Window,
                  cx: &mut Context<SettingsWindow>| {
                let control = render_control(
                    field,
                    settings_file.clone(),
                    metadata,
                    ui_text::SharedString::new_static(item.title),
                    ui_text::SharedString::new_static(item.description),
                    window,
                    cx,
                );
                render_settings_item(settings_window, item, settings_file, control, sub_field, cx)
            },
        )
    }

    fn add_renderer<T: 'static>(
        &mut self,
        renderer: impl Fn(
            &SettingsWindow,
            &SettingItem,
            SettingField<T>,
            SettingsUiFile,
            Option<&SettingsFieldMetadata>,
            bool,
            &mut Window,
            &mut Context<SettingsWindow>,
        ) -> Stateful<Div>
        + 'static,
    ) -> &mut Self {
        self.add_renderer_erased(
            TypeId::of::<T>(),
            Box::new(
                move |settings_window: &SettingsWindow,
                      item: &SettingItem,
                      settings_file: SettingsUiFile,
                      metadata: Option<&SettingsFieldMetadata>,
                      sub_field: bool,
                      window: &mut Window,
                      cx: &mut Context<SettingsWindow>| {
                    let field = *item
                        .field
                        .as_ref()
                        .as_any()
                        .downcast_ref::<SettingField<T>>()
                        .unwrap();
                    renderer(
                        settings_window,
                        item,
                        field,
                        settings_file,
                        metadata,
                        sub_field,
                        window,
                        cx,
                    )
                },
            ),
        )
    }

    fn add_renderer_erased(
        &mut self,
        key: TypeId,
        renderer: Box<
            dyn Fn(
                &SettingsWindow,
                &SettingItem,
                SettingsUiFile,
                Option<&SettingsFieldMetadata>,
                bool,
                &mut Window,
                &mut Context<SettingsWindow>,
            ) -> Stateful<Div>,
        >,
    ) -> &mut Self {
        self.renderers.borrow_mut().insert(key, renderer);
        self
    }
}

struct NonFocusableHandle {
    handle: FocusHandle,
    _subscription: Subscription,
}

impl NonFocusableHandle {
    fn new(tab_index: isize, tab_stop: bool, window: &mut Window, cx: &mut App) -> Entity<Self> {
        let handle = cx.focus_handle().tab_index(tab_index).tab_stop(tab_stop);
        Self::from_handle(handle, window, cx)
    }

    fn from_handle(handle: FocusHandle, window: &mut Window, cx: &mut App) -> Entity<Self> {
        cx.new(|cx| {
            let _subscription = cx.on_focus(&handle, window, {
                move |_, window, cx| {
                    window.focus_next(cx);
                }
            });
            Self {
                handle,
                _subscription,
            }
        })
    }
}

impl Focusable for NonFocusableHandle {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.handle.clone()
    }
}

#[derive(Default)]
struct SettingsFieldMetadata {
    placeholder: Option<&'static str>,
    should_do_titlecase: Option<bool>,
    display_confirm_button: bool,
    display_clear_button: bool,
    confirm_on_focus_out: bool,
    treat_missing_text_as_empty: bool,
}

pub fn init(cx: &mut App) {
    init_renderers(cx);
    let queue = ProjectSettingsUpdateQueue::new(cx);
    cx.set_global(queue);

    cx.on_action(|_: &OpenSettings, cx| {
        open_settings_editor(None, None, None, cx);
    });

    cx.observe_new(|workspace: &mut workspace::Workspace, _, _| {
        workspace
            .register_action(|_, action: &OpenSettingsAt, window, cx| {
                let window_handle = window.window_handle().downcast::<MultiWorkspace>();
                open_settings_editor_at_target(
                    Some(&action.path),
                    action.target.as_ref().map(SettingsFileTarget::from),
                    window_handle,
                    cx,
                );
            })
            .register_action(|_, action: &OpenSettingsPage, window, cx| {
                let window_handle = window.window_handle().downcast::<MultiWorkspace>();
                open_settings_editor_to_page(
                    &action.page,
                    action.target.as_ref().map(SettingsFileTarget::from),
                    window_handle,
                    cx,
                );
            })
            .register_action(|_, _: &OpenSettings, window, cx| {
                let window_handle = window.window_handle().downcast::<MultiWorkspace>();
                open_settings_editor(None, None, window_handle, cx);
            })
            .register_action(|workspace, _: &OpenProjectSettings, window, cx| {
                let window_handle = window.window_handle().downcast::<MultiWorkspace>();
                let target_worktree_id = workspace
                    .project()
                    .read(cx)
                    .visible_worktrees(cx)
                    .find_map(|tree| {
                        tree.read(cx)
                            .root_entry()?
                            .is_dir()
                            .then_some(tree.read(cx).id())
                    });
                open_settings_editor(None, target_worktree_id, window_handle, cx);
            });
    })
    .detach();
}

fn init_renderers(cx: &mut App) {
    cx.default_global::<SettingFieldRenderer>()
        .add_renderer::<UnimplementedSettingField>(
            |settings_window, item, _, settings_file, _, sub_field, _, cx| {
                render_settings_item(
                    settings_window,
                    item,
                    settings_file,
                    Button::new("open-in-settings-file", ui_text::text!("Edit in settings.json"))
                        .style(ButtonStyle::Outlined)
                        .size(ButtonSize::Medium)
                        .tab_index(0_isize)
                        .tooltip(Tooltip::for_action_title_in(
                            ui_text::text!("Edit in settings.json"),
                            &OpenCurrentFile,
                            &settings_window.focus_handle,
                        ))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.open_current_settings_file(window, cx);
                        }))
                        .into_any_element(),
                    sub_field,
                    cx,
                )
            },
        )
        .add_basic_renderer::<bool>(render_toggle_button)
        .add_basic_renderer::<String>(render_text_field)
        .add_basic_renderer::<SharedString>(render_text_field)
        .add_basic_renderer::<settings::SaturatingBool>(render_toggle_button)
        .add_dropdown_renderer::<settings::CursorShape>()
        .add_dropdown_renderer::<settings::RestoreOnStartupBehavior>()
        .add_dropdown_renderer::<settings::BottomDockLayout>()
        .add_dropdown_renderer::<settings::ActivityBarPosition>()
        .add_dropdown_renderer::<settings::OnLastWindowClosed>()
        .add_dropdown_renderer::<settings::CliDefaultOpenBehavior>()
        .add_dropdown_renderer::<settings::DefaultOpenBehavior>()
        .add_dropdown_renderer::<settings::CloseWindowWhenNoItems>()
        .add_dropdown_renderer::<settings::TextRenderingMode>()
        .add_basic_renderer::<settings::FontFamilyName>(render_font_picker)
        .add_dropdown_renderer::<settings::BaseKeymapContent>()
        .add_dropdown_renderer::<settings::MultiCursorModifier>()
        .add_dropdown_renderer::<settings::HideMouseMode>()
        .add_dropdown_renderer::<settings::ReduceMotionMode>()
        .add_dropdown_renderer::<settings::CurrentLineHighlight>()
        .add_dropdown_renderer::<settings::ShowWhitespaceSetting>()
        .add_dropdown_renderer::<settings::SoftWrap>()
        .add_dropdown_renderer::<settings::SoftWrapIndent>()
        .add_dropdown_renderer::<settings::AutoIndentMode>()
        .add_dropdown_renderer::<settings::ScrollBeyondLastLine>()
        .add_dropdown_renderer::<settings::SnippetSortOrder>()
        .add_dropdown_renderer::<settings::ClosePosition>()
        .add_dropdown_renderer::<settings::DockSide>()
        .add_dropdown_renderer::<settings::TerminalDockPosition>()
        .add_dropdown_renderer::<settings::DockPosition>()
        .add_dropdown_renderer::<settings::GitGutterSetting>()
        .add_dropdown_renderer::<settings::GitHunkStyleSetting>()
        .add_dropdown_renderer::<settings::GitDiffBaseSetting>()
        .add_dropdown_renderer::<settings::GitPathStyle>()
        .add_dropdown_renderer::<settings::GitGraphDateFormat>()
        .add_dropdown_renderer::<settings::InlineBlameLocation>()
        .add_dropdown_renderer::<settings::DiagnosticSeverityContent>()
        .add_dropdown_renderer::<settings::SeedQuerySetting>()
        .add_dropdown_renderer::<settings::DoubleClickInMultibuffer>()
        .add_dropdown_renderer::<settings::GoToDefinitionFallback>()
        .add_dropdown_renderer::<settings::GoToDefinitionScrollStrategy>()
        .add_dropdown_renderer::<settings::OpenResultsIn>()
        .add_dropdown_renderer::<settings::ActivateOnClose>()
        .add_dropdown_renderer::<settings::ShowDiagnostics>()
        .add_dropdown_renderer::<settings::ShowCloseButton>()
        .add_dropdown_renderer::<settings::FolderIndicator>()
        .add_dropdown_renderer::<settings::ProjectPanelEntrySpacing>()
        .add_dropdown_renderer::<settings::ProjectPanelSortMode>()
        .add_dropdown_renderer::<settings::ProjectPanelSortOrder>()
        .add_dropdown_renderer::<settings::ProjectPanelOpenMode>()
        .add_basic_renderer::<agent_chat_settings_content::AgentChatAgentKey>(render_agent_dropdown)
        .add_dropdown_renderer::<settings::RewrapBehavior>()
        .add_dropdown_renderer::<settings::FormatOnSave>()
        .add_dropdown_renderer::<settings::LineEndingSetting>()
        .add_dropdown_renderer::<settings::IndentGuideColoring>()
        .add_dropdown_renderer::<settings::IndentGuideBackgroundColoring>()
        .add_dropdown_renderer::<settings::ShowDiagnostics>()
        .add_dropdown_renderer::<settings::WordsCompletionMode>()
        .add_dropdown_renderer::<settings::LspInsertMode>()
        .add_dropdown_renderer::<settings::CompletionDetailAlignment>()
        .add_dropdown_renderer::<settings::CompletionMenuItemKind>()
        .add_dropdown_renderer::<settings::DiffViewStyle>()
        .add_dropdown_renderer::<settings::AlternateScroll>()
        .add_dropdown_renderer::<settings::TerminalBlink>()
        .add_dropdown_renderer::<settings::CursorShapeContent>()
        .add_basic_renderer::<f32>(render_editable_number_field)
        .add_basic_renderer::<u32>(render_editable_number_field)
        .add_basic_renderer::<u64>(render_editable_number_field)
        .add_basic_renderer::<usize>(render_editable_number_field)
        .add_basic_renderer::<NonZero<usize>>(render_editable_number_field)
        .add_basic_renderer::<NonZeroU32>(render_editable_number_field)
        .add_basic_renderer::<settings::CodeFade>(render_editable_number_field)
        .add_basic_renderer::<settings::DelayMs>(render_editable_number_field)
        .add_basic_renderer::<settings::ContextTokens>(render_editable_number_field)
        .add_basic_renderer::<settings::FontWeightContent>(render_editable_number_field)
        .add_basic_renderer::<settings::PixelSetting>(render_editable_number_field)
        .add_basic_renderer::<settings::ActivityBarIconSize>(render_activity_bar_icon_size)
        .add_basic_renderer::<settings::CenteredPaddingSettings>(render_editable_number_field)
        .add_basic_renderer::<settings::InactiveOpacity>(render_editable_number_field)
        .add_basic_renderer::<settings::MinimumContrast>(render_editable_number_field)
        .add_dropdown_renderer::<settings::ShowScrollbar>()
        .add_dropdown_renderer::<settings::ScrollbarDiagnostics>()
        .add_dropdown_renderer::<settings::ShowMinimap>()
        .add_dropdown_renderer::<settings::DisplayIn>()
        .add_dropdown_renderer::<settings::MinimapThumb>()
        .add_dropdown_renderer::<settings::MinimapThumbBorder>()
        .add_dropdown_renderer::<dap::debugger_settings::SteppingGranularity>()
        .add_dropdown_renderer::<settings::ImageFileSizeUnit>()
        .add_dropdown_renderer::<agent_chat_settings_content::AgentChatSendKey>()
        .add_dropdown_renderer::<agent_chat_settings_content::AgentChatModelPickerLayout>()
        .add_dropdown_renderer::<agent_chat_settings_content::AgentChatWhileWorking>()
        .add_dropdown_renderer::<agent_chat_settings_content::AgentChatDefaultEffort>()
        .add_basic_renderer::<agent_chat_settings_content::AgentSessionMode>(render_session_mode)
        .add_basic_renderer::<agent_chat_settings_content::AgentPermissionDefault>(
            render_agent_permission_dropdown,
        )
        .add_dropdown_renderer::<git_ui_core::git_panel_settings_content::StatusStyle>()
        .add_dropdown_renderer::<git_ui_core::git_panel_settings_content::GitPanelClickBehavior>()
        .add_dropdown_renderer::<git_ui_core::git_panel_settings_content::GitPanelHistoryStyle>()
        .add_dropdown_renderer::<git_ui_core::git_panel_settings_content::GitPanelSortBy>()
        .add_dropdown_renderer::<git_ui_core::git_panel_settings_content::GitPanelGroupBy>()
        .add_dropdown_renderer::<settings::EncodingDisplayOptions>()
        .add_dropdown_renderer::<settings::PaneSplitDirectionHorizontal>()
        .add_dropdown_renderer::<settings::PaneSplitDirectionVertical>()
        .add_dropdown_renderer::<settings::PaneSplitDirectionVertical>()
        .add_dropdown_renderer::<settings::CodeLens>()
        .add_dropdown_renderer::<settings::DocumentColorsRenderMode>()
        .add_dropdown_renderer::<settings::ThemeSelectionDiscriminants>()
        .add_dropdown_renderer::<settings::ThemeAppearanceMode>()
        .add_basic_renderer::<settings::ThemeName>(render_theme_picker)
        .add_dropdown_renderer::<settings::IconThemeSelectionDiscriminants>()
        .add_basic_renderer::<settings::IconThemeName>(render_icon_theme_picker)
        .add_dropdown_renderer::<settings::BufferLineHeightDiscriminants>()
        .add_dropdown_renderer::<settings::GitGutterWidthDiscriminants>()
        .add_dropdown_renderer::<settings::ProjectPanelTitleTooltipDelayDiscriminants>()
        .add_dropdown_renderer::<settings::AutosaveSettingDiscriminants>()
        .add_dropdown_renderer::<settings::WorkingDirectoryDiscriminants>()
        .add_dropdown_renderer::<open_path_prompt::file_finder_settings::IncludeIgnoredContent>()
        .add_dropdown_renderer::<settings::ShowIndentGuides>()
        .add_dropdown_renderer::<settings::ShellDiscriminants>()
        .add_dropdown_renderer::<settings::RelativeLineNumbers>()
        .add_dropdown_renderer::<settings::WindowDecorations>()
        .add_dropdown_renderer::<settings::FullscreenMode>()
        .add_dropdown_renderer::<settings::WindowButtonLayoutContentDiscriminants>()
        .add_dropdown_renderer::<settings::ScanSymlinksSetting>()
        .add_basic_renderer::<settings::FontSize>(render_editable_number_field)
        .add_dropdown_renderer::<settings::SemanticTokens>()
        .add_dropdown_renderer::<settings::DocumentFoldingRanges>()
        .add_dropdown_renderer::<settings::DocumentSymbols>()
        .add_dropdown_renderer::<settings::TerminalBell>()
        // please semicolon stay on next line
        ;
}

#[derive(Clone, Copy)]
enum SettingsFileTarget {
    User,
    Project(WorktreeId),
}

impl From<&OpenSettingsAtTarget> for SettingsFileTarget {
    fn from(target: &OpenSettingsAtTarget) -> Self {
        match target {
            OpenSettingsAtTarget::User => Self::User,
            OpenSettingsAtTarget::Project { worktree_id } => {
                Self::Project(WorktreeId::from_usize(*worktree_id))
            }
        }
    }
}

pub fn open_settings_editor(
    path: Option<&str>,
    target_worktree_id: Option<WorktreeId>,
    workspace_handle: Option<WindowHandle<MultiWorkspace>>,
    cx: &mut App,
) {
    open_settings_editor_at_target(
        path,
        target_worktree_id.map(SettingsFileTarget::Project),
        workspace_handle,
        cx,
    );
}

fn select_settings_file_target(
    target_file: SettingsFileTarget,
    settings_window: &mut SettingsWindow,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) {
    let file_index = settings_window
        .files
        .iter()
        .position(|(file, _)| match target_file {
            SettingsFileTarget::User => matches!(file, SettingsUiFile::User),
            SettingsFileTarget::Project(worktree_id) => file.worktree_id() == Some(worktree_id),
        });
    if let Some(file_index) = file_index {
        settings_window.change_file(file_index, window, cx);
    }
}

fn open_settings_editor_to_page(
    page: &str,
    target_file: Option<SettingsFileTarget>,
    workspace_handle: Option<WindowHandle<MultiWorkspace>>,
    cx: &mut App,
) {
    let page = page.to_string();
    open_settings_editor_with(workspace_handle, cx, move |settings_window, window, cx| {
        if let Some(target_file) = target_file {
            select_settings_file_target(target_file, settings_window, window, cx);
        }

        settings_window.opening_link = false;
        settings_window.search_bar.update(cx, |editor, cx| {
            editor.set_text(String::new(), window, cx);
        });
        for page_filter in &mut settings_window.filter_table {
            page_filter.fill(true);
        }
        settings_window.has_query = false;
        settings_window.filter_matches_to_file();

        let Some(navbar_entry_index) = settings_window.navbar_entries.iter().position(|entry| {
            entry.kind == NavBarEntryKind::Page
                && matches_page_title(settings_window.pages[entry.page_index].title, &page)
        }) else {
            log::error!("settings page not found: {page}");
            return;
        };

        let scroll_strategy = settings_window.navbar_entries[navbar_entry_index]
            .is_more_setting
            .then_some(gpui::ScrollStrategy::Top);

        settings_window.open_and_scroll_to_navbar_entry(
            navbar_entry_index,
            scroll_strategy,
            false,
            window,
            cx,
        );
    });
}

fn open_settings_editor_at_target(
    path: Option<&str>,
    target_file: Option<SettingsFileTarget>,
    workspace_handle: Option<WindowHandle<MultiWorkspace>>,
    cx: &mut App,
) {
    /// Assumes a settings GUI window is already open
    fn open_path(
        path: &str,
        settings_window: &mut SettingsWindow,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) {
        if path.starts_with("languages.$(language)") {
            log::error!("language-specific settings links are not currently supported");
            return;
        }

        let query = format!("#{path}");
        let indices = settings_window.filter_by_json_path(&query);

        settings_window.opening_link = true;
        settings_window.search_bar.update(cx, |editor, cx| {
            editor.set_text(query.clone(), window, cx);
        });
        settings_window.apply_match_indices(indices.iter().copied(), &query);

        if indices.len() == 1
            && let Some(search_index) = settings_window.search_index.as_ref()
        {
            let SearchKeyLUTEntry {
                page_index,
                item_index,
                header_index,
                ..
            } = search_index.key_lut[indices[0]];
            let page = &settings_window.pages[page_index];
            let item = &page.items[item_index];

            if settings_window.filter_table[page_index][item_index]
                && let SettingsPageItem::SubPageLink(link) = item
                && let SettingsPageItem::SectionHeader(header) = page.items[header_index]
            {
                settings_window.push_sub_page(
                    link.clone(),
                    ui_text::SharedString::new_static(header),
                    window,
                    cx,
                );
            }
        }

        cx.notify();
    }

    let path = path.map(ToOwned::to_owned);
    open_settings_editor_with(workspace_handle, cx, move |settings_window, window, cx| {
        if let Some(target_file) = target_file {
            select_settings_file_target(target_file, settings_window, window, cx);
        }
        if let Some(path) = path {
            open_path(&path, settings_window, window, cx);
        } else if target_file.is_some() {
            cx.notify();
        }
    });
}

fn open_settings_editor_with(
    workspace_handle: Option<WindowHandle<MultiWorkspace>>,
    cx: &mut App,
    callback: impl FnOnce(&mut SettingsWindow, &mut Window, &mut Context<SettingsWindow>) + 'static,
) {
    let existing_window = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<SettingsWindow>());

    if let Some(existing_window) = existing_window {
        existing_window
            .update(cx, |settings_window, window, cx| {
                settings_window.original_window = workspace_handle;

                window.activate_window();
                callback(settings_window, window, cx);
            })
            .ok();
        return;
    }

    // We have to defer this to get the workspace off the stack.
    cx.defer(move |cx| {
        let current_rem_size: f32 = theme_settings::ThemeSettings::get_global(cx)
            .ui_font_size(cx)
            .into();

        let default_bounds = DEFAULT_ADDITIONAL_WINDOW_SIZE;
        let default_rem_size = 16.0;
        let scale_factor = current_rem_size / default_rem_size;
        let scaled_bounds: gpui::Size<Pixels> = default_bounds.map(|axis| axis * scale_factor);

        let app_id = ReleaseChannel::global(cx).app_id();
        let window_decorations = match std::env::var("ZED_WINDOW_DECORATIONS") {
            Ok(val) if val == "server" => gpui::WindowDecorations::Server,
            Ok(val) if val == "client" => gpui::WindowDecorations::Client,
            _ => match WorkspaceSettings::get_global(cx).window_decorations {
                settings::WindowDecorations::Server => gpui::WindowDecorations::Server,
                settings::WindowDecorations::Client => gpui::WindowDecorations::Client,
            },
        };

        cx.open_window(
            WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some(ui_text::text!("Moon \u{2014} Settings")),
                    appears_transparent: true,
                    traffic_light_position: Some(point(px(12.0), px(12.0))),
                }),
                focus: true,
                show: true,
                is_movable: true,
                kind: gpui::WindowKind::Normal,
                window_background: cx.theme().window_background_appearance(),
                app_id: Some(app_id.to_owned()),
                window_decorations: Some(window_decorations),
                window_min_size: Some(gpui::Size {
                    // Do not make the settings window thinner than this,
                    // otherwise, the space used to display the actual content
                    // gets so small that certain sections grow too tall due
                    // to intense text wrapping.
                    width: SIDEBAR_WIDTH + CONTENT_MIN_WIDTH,
                    height: px(240.0),
                }),
                window_bounds: Some(WindowBounds::centered(scaled_bounds, cx)),
                ..Default::default()
            },
            |window, cx| {
                let settings_window =
                    cx.new(|cx| SettingsWindow::new(workspace_handle, window, cx));
                settings_window.update(cx, |settings_window, cx| {
                    callback(settings_window, window, cx);
                });

                settings_window
            },
        )
        .log_err();
    });
}

/// The current sub page path that is selected.
/// If this is empty the selected page is rendered,
/// otherwise the last sub page gets rendered.
///
/// Global so that `pick` and `write` callbacks can access it
/// and use it to dynamically render sub pages (e.g. for language settings)
static ACTIVE_LANGUAGE: LazyLock<RwLock<Option<SharedString>>> =
    LazyLock::new(|| RwLock::new(Option::None));

fn active_language() -> Option<SharedString> {
    ACTIVE_LANGUAGE
        .read()
        .ok()
        .and_then(|language| language.clone())
}

fn active_language_mut() -> Option<std::sync::RwLockWriteGuard<'static, Option<SharedString>>> {
    ACTIVE_LANGUAGE.write().ok()
}

pub struct SettingsWindow {
    title_bar: Option<Entity<PlatformTitleBar>>,
    original_window: Option<WindowHandle<MultiWorkspace>>,
    files: Vec<(SettingsUiFile, FocusHandle)>,
    worktree_root_dirs: HashMap<WorktreeId, String>,
    allowlist: agent_settings::Allowlist,
    current_file: SettingsUiFile,
    pages: Vec<SettingsPage>,
    sub_page_stack: Vec<SubPage>,
    opening_link: bool,
    search_bar: Entity<Editor>,
    search_task: Option<Task<()>>,
    /// Cached settings file buffers to avoid repeated disk I/O on each settings change
    project_setting_file_buffers: HashMap<ProjectPath, Entity<Buffer>>,
    project_settings_save_error: Option<(SettingsUiFile, SharedString)>,
    /// Index into navbar_entries
    navbar_entry: usize,
    navbar_entries: Vec<NavBarEntry>,
    use_grouped_moon_nav: bool,
    navbar_scroll_handle: UniformListScrollHandle,
    /// [page_index][page_item_index] will be false
    /// when the item is filtered out either by searches
    /// or by the current file
    navbar_focus_subscriptions: Vec<gpui::Subscription>,
    filter_table: Vec<Vec<bool>>,
    pages_with_feature_off: Vec<&'static str>,
    has_query: bool,
    content_handles: Vec<Vec<Entity<NonFocusableHandle>>>,
    focus_handle: FocusHandle,
    navbar_focus_handle: Entity<NonFocusableHandle>,
    content_focus_handle: Entity<NonFocusableHandle>,
    files_focus_handle: FocusHandle,
    search_index: Option<Arc<SearchIndex>>,
    list_state: ListState,
    pub(crate) regex_validation_error: Option<String>,
    last_copied_link_path: Option<&'static str>,
}

struct SearchDocument {
    id: usize,
    words: Vec<String>,
}

struct SearchIndex {
    documents: Vec<SearchDocument>,
    fuzzy_match_candidates: Vec<StringMatchCandidate>,
    key_lut: Vec<SearchKeyLUTEntry>,
}

impl SearchDocument {
    fn matches(&self, query_words: &[&str]) -> bool {
        query_words
            .iter()
            .all(|query_word| self.words.iter().any(|word| word.starts_with(query_word)))
    }
}

impl SearchIndex {
    fn new(pages: &[SettingsPage]) -> Self {
        fn split_into_words(parts: &[&str]) -> Vec<String> {
            parts
                .iter()
                .flat_map(|s| {
                    s.split(|c: char| !c.is_alphanumeric())
                        .filter(|w| !w.is_empty())
                        .map(|w| w.to_lowercase())
                })
                .collect()
        }

        let mut key_lut: Vec<SearchKeyLUTEntry> = vec![];
        let mut documents: Vec<SearchDocument> = Vec::default();
        let mut fuzzy_match_candidates = Vec::default();

        fn push_candidates(
            fuzzy_match_candidates: &mut Vec<StringMatchCandidate>,
            key_index: usize,
            input: &str,
        ) {
            for word in input.split_ascii_whitespace() {
                fuzzy_match_candidates.push(StringMatchCandidate::new(key_index, word));
            }
        }

        // PERF: We are currently searching all items even in project files
        // where many settings are filtered out, using the logic in filter_matches_to_file
        // we could only search relevant items based on the current file
        for (page_index, page) in pages.iter().enumerate() {
            let mut header_index = 0;
            let mut header_str = "";
            for (item_index, item) in page.items.iter().enumerate() {
                let key_index = key_lut.len();
                let mut json_path = None;
                match item {
                    SettingsPageItem::DynamicItem(DynamicItem {
                        discriminant: item, ..
                    })
                    | SettingsPageItem::SettingItem(item) => {
                        json_path = item
                            .field
                            .json_path()
                            .map(|path| path.trim_end_matches('$'));
                        let parts = [page.title, header_str, item.title, item.description];
                        documents.push(SearchDocument {
                            id: key_index,
                            words: split_into_words(&parts),
                        });
                        push_candidates(&mut fuzzy_match_candidates, key_index, item.title);
                        push_candidates(&mut fuzzy_match_candidates, key_index, item.description);
                    }
                    SettingsPageItem::SectionHeader(header) => {
                        documents.push(SearchDocument {
                            id: key_index,
                            words: split_into_words(&[header]),
                        });
                        push_candidates(&mut fuzzy_match_candidates, key_index, header);
                        header_index = item_index;
                        header_str = *header;
                    }
                    SettingsPageItem::SubPageLink(sub_page_link) => {
                        json_path = sub_page_link.json_path;
                        let mut parts = vec![page.title, header_str, sub_page_link.title.as_ref()];
                        parts.extend(sub_page_link.search_aliases);
                        documents.push(SearchDocument {
                            id: key_index,
                            words: split_into_words(&parts),
                        });
                        push_candidates(
                            &mut fuzzy_match_candidates,
                            key_index,
                            sub_page_link.title.as_ref(),
                        );
                        for alias in sub_page_link.search_aliases {
                            push_candidates(&mut fuzzy_match_candidates, key_index, alias);
                        }
                    }
                    SettingsPageItem::ActionLink(action_link) => {
                        let mut parts = vec![page.title, header_str, action_link.title];
                        parts.extend(action_link.description);
                        documents.push(SearchDocument {
                            id: key_index,
                            words: split_into_words(&parts),
                        });
                        push_candidates(&mut fuzzy_match_candidates, key_index, action_link.title);
                    }
                    SettingsPageItem::RuntimeInfo(info) => {
                        let parts = [page.title, header_str, info.search_title()];
                        documents.push(SearchDocument {
                            id: key_index,
                            words: split_into_words(&parts),
                        });
                        push_candidates(
                            &mut fuzzy_match_candidates,
                            key_index,
                            info.search_title(),
                        );
                    }
                }
                push_candidates(&mut fuzzy_match_candidates, key_index, page.title);
                push_candidates(&mut fuzzy_match_candidates, key_index, header_str);
                key_lut.push(SearchKeyLUTEntry {
                    page_index,
                    header_index,
                    item_index,
                    json_path,
                });
            }
        }
        Self {
            documents,
            key_lut,
            fuzzy_match_candidates,
        }
    }
}

struct SearchKeyLUTEntry {
    page_index: usize,
    header_index: usize,
    item_index: usize,
    json_path: Option<&'static str>,
}

struct SubPage {
    link: SubPageLink,
    section_header: SharedString,
    scroll_handle: ScrollHandle,
}

impl SubPage {
    fn new(link: SubPageLink, section_header: SharedString) -> Self {
        if link.r#type == SubPageType::Language
            && let Some(mut active_language_global) = active_language_mut()
        {
            active_language_global.replace(link.title.clone());
        }

        SubPage {
            link,
            section_header,
            scroll_handle: ScrollHandle::new(),
        }
    }
}

impl Drop for SubPage {
    fn drop(&mut self) {
        if self.link.r#type == SubPageType::Language
            && let Some(mut active_language_global) = active_language_mut()
            && active_language_global
                .as_ref()
                .is_some_and(|language_name| language_name == &self.link.title)
        {
            active_language_global.take();
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NavBarEntryKind {
    Page,
    Section,
    ExtensionsAction,
    MoreSettingsGroup,
}

#[derive(Debug)]
struct NavBarEntry {
    title: &'static str,
    kind: NavBarEntryKind,
    is_root: bool,
    expanded: bool,
    is_more_setting: bool,
    page_index: usize,
    item_index: Option<usize>,
    focus_handle: FocusHandle,
}

impl NavBarEntry {
    fn is_page_or_section(&self) -> bool {
        matches!(self.kind, NavBarEntryKind::Page | NavBarEntryKind::Section)
    }
}

fn matches_page_title(page_title: &str, requested: &str) -> bool {
    if page_title.eq_ignore_ascii_case(requested) {
        return true;
    }
    if page_title == "Agent Chat" && requested.eq_ignore_ascii_case("Agents") {
        return true;
    }
    if page_title == "Appearance" && requested.eq_ignore_ascii_case("Theme") {
        return true;
    }
    false
}

fn is_primary_moon_page(page_title: &str) -> bool {
    matches!(
        page_title,
        "General" | "Editor" | "Agent Chat" | "Keymap" | "Appearance"
    )
}

fn nav_display_title(page_title: &'static str) -> &'static str {
    match page_title {
        "Agent Chat" => "Agents",
        "Appearance" => "Theme",
        other => other,
    }
}

fn open_extensions_in_workspace(settings_window: &SettingsWindow, cx: &mut App) {
    let action = moon_actions::Extensions {
        category_filter: None,
        id: None,
    };
    let target_window = settings_window.original_window.or_else(|| {
        cx.windows()
            .into_iter()
            .find_map(|window| window.downcast::<MultiWorkspace>())
    });
    if let Some(multi_workspace) = target_window
        && multi_workspace
            .update(cx, |multi_workspace, target_window, cx| {
                let workspace = multi_workspace.workspace().clone();
                let focus_handle = workspace.read(cx).focus_handle(cx);
                focus_handle.dispatch_action(&action, target_window, cx);
                target_window.activate_window();
            })
            .log_err()
            .is_some()
    {
        return;
    }
    workspace::with_active_or_new_workspace(cx, move |workspace, window, cx| {
        let focus_handle = workspace.focus_handle(cx);
        focus_handle.dispatch_action(&action, window, cx);
        window.activate_window();
    });
}

struct SettingsPage {
    title: &'static str,
    items: Box<[SettingsPageItem]>,
}

#[derive(PartialEq)]
enum SettingsPageItem {
    SectionHeader(&'static str),
    SettingItem(SettingItem),
    SubPageLink(SubPageLink),
    DynamicItem(DynamicItem),
    ActionLink(ActionLink),
    RuntimeInfo(RuntimeInfo),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RuntimeInfo {
    Profile,
    AgentProviders,
    AgentAllowlist,
}

impl RuntimeInfo {
    fn search_title(self) -> &'static str {
        match self {
            Self::Profile => "Runtime Profile",
            Self::AgentProviders => "Provider Availability",
            Self::AgentAllowlist => "Agent Command Allowlist",
        }
    }
}

impl std::fmt::Debug for SettingsPageItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SettingsPageItem::SectionHeader(header) => write!(f, "SectionHeader({})", header),
            SettingsPageItem::SettingItem(setting_item) => {
                write!(f, "SettingItem({})", setting_item.title)
            }
            SettingsPageItem::SubPageLink(sub_page_link) => {
                write!(f, "SubPageLink({})", sub_page_link.title)
            }
            SettingsPageItem::DynamicItem(dynamic_item) => {
                write!(f, "DynamicItem({})", dynamic_item.discriminant.title)
            }
            SettingsPageItem::ActionLink(action_link) => {
                write!(f, "ActionLink({})", action_link.title)
            }
            SettingsPageItem::RuntimeInfo(info) => write!(f, "RuntimeInfo({info:?})"),
        }
    }
}

impl SettingsPageItem {
    fn header_text(&self) -> Option<&'static str> {
        match self {
            SettingsPageItem::SectionHeader(header) => Some(header),
            _ => None,
        }
    }

    fn render(
        &self,
        settings_window: &SettingsWindow,
        item_index: usize,
        bottom_border: bool,
        extra_bottom_padding: bool,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> AnyElement {
        let file = settings_window.current_file.clone();

        let apply_padding = |element: Stateful<Div>| -> Stateful<Div> {
            let element = element.pt_4();
            if extra_bottom_padding {
                element.pb_10()
            } else {
                element.pb_4()
            }
        };

        let mut render_setting_item_inner =
            |setting_item: &SettingItem,
             padding: bool,
             sub_field: bool,
             cx: &mut Context<SettingsWindow>| {
                let renderer = cx.default_global::<SettingFieldRenderer>().clone();
                let (_, found) = setting_item.field.file_set_in(file.clone(), cx);

                let renderers = renderer.renderers.borrow();

                let field_renderer =
                    renderers.get(&AnySettingField::type_id(setting_item.field.as_ref()));
                let field_renderer_or_warning =
                    field_renderer.ok_or("NO RENDERER").and_then(|renderer| {
                        if cfg!(debug_assertions) && !found {
                            Err("NO DEFAULT")
                        } else {
                            Ok(renderer)
                        }
                    });

                let field = match field_renderer_or_warning {
                    Ok(field_renderer) => window.with_id(item_index, |window| {
                        field_renderer(
                            settings_window,
                            setting_item,
                            file.clone(),
                            setting_item.metadata.as_deref(),
                            sub_field,
                            window,
                            cx,
                        )
                    }),
                    Err(warning) => render_settings_item(
                        settings_window,
                        setting_item,
                        file.clone(),
                        Button::new("error-warning", warning)
                            .style(ButtonStyle::Outlined)
                            .size(ButtonSize::Medium)
                            .start_icon(Icon::new(IconName::Debug).color(Color::Error))
                            .tab_index(0_isize)
                            .tooltip(Tooltip::text(setting_item.field.type_name()))
                            .into_any_element(),
                        sub_field,
                        cx,
                    ),
                };

                let field = if padding {
                    field.map(apply_padding)
                } else {
                    field
                };

                (field, field_renderer_or_warning.is_ok())
            };

        match self {
            SettingsPageItem::SectionHeader(header) => {
                SettingsSectionHeader::new(ui_text::SharedString::new_static(header))
                    .into_any_element()
            }
            SettingsPageItem::RuntimeInfo(info) => {
                let contents = match info {
                    RuntimeInfo::Profile => cx
                        .try_global::<SettingsRuntimeProfile>()
                        .map(|profile| profile.render().into_any_element()),
                    RuntimeInfo::AgentAllowlist => {
                        Some(settings_window.render_allowlist(cx).into_any_element())
                    }
                    RuntimeInfo::AgentProviders => {
                        Some(agent_settings::render_agents_overview(cx).into_any_element())
                    }
                };
                v_flex()
                    .px(PAGE_MARGIN)
                    .py_4()
                    .children(contents)
                    .when(bottom_border, |this| this.child(Divider::horizontal()))
                    .into_any_element()
            }
            SettingsPageItem::SettingItem(setting_item) => {
                let (field_with_padding, _) =
                    render_setting_item_inner(setting_item, true, false, cx);

                v_flex()
                    .group("setting-item")
                    .px(PAGE_MARGIN)
                    .child(field_with_padding)
                    .when(bottom_border, |this| this.child(Divider::horizontal()))
                    .into_any_element()
            }
            SettingsPageItem::SubPageLink(sub_page_link) => v_flex()
                .group("setting-item")
                .px(PAGE_MARGIN)
                .child(
                    h_flex()
                        .id(sub_page_link.title.clone())
                        .w_full()
                        .min_w_0()
                        .justify_between()
                        .map(apply_padding)
                        .child(
                            v_flex()
                                .relative()
                                .w_full()
                                .max_w_1_2()
                                .child(Label::new(sub_page_link.title.clone()))
                                .when_some(
                                    sub_page_link.description.as_ref(),
                                    |this, description| {
                                        this.child(
                                            Label::new(description.clone())
                                                .size(LabelSize::Small)
                                                .color(Color::Muted),
                                        )
                                    },
                                ),
                        )
                        .child(
                            Button::new(
                                ("sub-page".into(), sub_page_link.title.clone()),
                                ui_text::text!("Configure"),
                            )
                            .aria_label(ui_text::text!(
                                "Configure {name}",
                                name = sub_page_link.title
                            ))
                            .tab_index(0_isize)
                            .end_icon(
                                Icon::new(IconName::ChevronRight)
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                            )
                            .style(ButtonStyle::OutlinedGhost)
                            .size(ButtonSize::Medium)
                            .on_click({
                                let sub_page_link = sub_page_link.clone();
                                cx.listener(move |this, _, window, cx| {
                                    let header_text = this
                                        .sub_page_stack
                                        .last()
                                        .map(|sub_page| sub_page.link.title.clone())
                                        .or_else(|| {
                                            this.current_page()
                                                .items
                                                .iter()
                                                .take(item_index)
                                                .rev()
                                                .find_map(|item| {
                                                    item.header_text()
                                                        .map(ui_text::SharedString::new_static)
                                                })
                                        });

                                    let Some(header) = header_text else {
                                        unreachable!(
                                            "All items always have a section header above them"
                                        )
                                    };

                                    this.push_sub_page(sub_page_link.clone(), header, window, cx)
                                })
                            }),
                        )
                        .child(render_settings_item_link(
                            sub_page_link.title.clone(),
                            sub_page_link.json_path,
                            false,
                            settings_window,
                            cx,
                        )),
                )
                .when(bottom_border, |this| this.child(Divider::horizontal()))
                .into_any_element(),
            SettingsPageItem::DynamicItem(DynamicItem {
                discriminant: discriminant_setting_item,
                pick_discriminant,
                fields,
            }) => {
                let file = file.to_settings();
                let discriminant = SettingsStore::global(cx)
                    .get_value_from_file(file, *pick_discriminant)
                    .1;

                let (discriminant_element, rendered_ok) =
                    render_setting_item_inner(discriminant_setting_item, true, false, cx);

                let has_sub_fields =
                    rendered_ok && discriminant.is_some_and(|d| !fields[d].is_empty());

                let mut content = v_flex()
                    .id("dynamic-item")
                    .child(
                        div()
                            .group("setting-item")
                            .px(PAGE_MARGIN)
                            .child(discriminant_element.when(has_sub_fields, |this| this.pb_4())),
                    )
                    .when(!has_sub_fields && bottom_border, |this| {
                        this.child(h_flex().px(PAGE_MARGIN).child(Divider::horizontal()))
                    });

                if rendered_ok {
                    let discriminant =
                        discriminant.expect("This should be Some if rendered_ok is true");
                    let sub_fields = &fields[discriminant];
                    let sub_field_count = sub_fields.len();

                    for (index, field) in sub_fields.iter().enumerate() {
                        let is_last_sub_field = index == sub_field_count - 1;
                        let (raw_field, _) = render_setting_item_inner(field, false, true, cx);

                        content = content.child(
                            raw_field
                                .group("setting-sub-item")
                                .mx_8()
                                .p_4()
                                .border_t_1()
                                .when(is_last_sub_field, |this| this.border_b_1())
                                .when(is_last_sub_field && extra_bottom_padding, |this| {
                                    this.mb_8()
                                })
                                .border_dashed()
                                .border_color(cx.theme().colors().border_variant)
                                .bg(cx.theme().colors().element_background.opacity(0.2)),
                        );
                    }
                }

                return content.into_any_element();
            }
            SettingsPageItem::ActionLink(action_link) => v_flex()
                .group("setting-item")
                .px(PAGE_MARGIN)
                .child(
                    h_flex()
                        .id(action_link.title)
                        .w_full()
                        .min_w_0()
                        .justify_between()
                        .map(apply_padding)
                        .child(
                            v_flex()
                                .relative()
                                .w_full()
                                .max_w_1_2()
                                .child(Label::new(ui_text::SharedString::new_static(
                                    action_link.title,
                                )))
                                .when_some(action_link.description, |this, description| {
                                    this.child(
                                        Label::new(ui_text::SharedString::new_static(description))
                                            .size(LabelSize::Small)
                                            .color(Color::Muted),
                                    )
                                }),
                        )
                        .child(
                            Button::new(
                                (
                                    "action-link".into(),
                                    SharedString::new_static(action_link.title),
                                ),
                                ui_text::SharedString::new_static(action_link.button_text),
                            )
                            .tab_index(0_isize)
                            .end_icon(
                                Icon::new(IconName::ArrowUpRight)
                                    .size(IconSize::Small)
                                    .color(Color::Muted),
                            )
                            .style(ButtonStyle::OutlinedGhost)
                            .size(ButtonSize::Medium)
                            .on_click({
                                let on_click = action_link.on_click.clone();
                                cx.listener(move |this, _, window, cx| {
                                    on_click(this, window, cx);
                                })
                            }),
                        ),
                )
                .when(bottom_border, |this| this.child(Divider::horizontal()))
                .into_any_element(),
        }
    }
}

/// Shared layout for both JSON-backed and non-JSON-backed setting items.
///
/// Renders title + description on the left, control on the right, with
/// optional reset button and copy-link icon.
fn render_settings_item_layout(
    settings_window: &SettingsWindow,
    title: &'static str,
    description: &'static str,
    control: AnyElement,
    reset_fn: Option<Box<dyn Fn(&mut Window, &mut App)>>,
    modified_in: Option<String>,
    json_path: Option<&'static str>,
    sub_field: bool,
    cx: &mut Context<'_, SettingsWindow>,
) -> Stateful<Div> {
    // Note: the row itself is intentionally not exposed as a labeled group.
    // Each control names and describes itself (via the setting title and
    // description), so adding a group with the same label here would make
    // screen readers announce the setting name twice.
    h_flex()
        .id(title)
        .min_w_0()
        .justify_between()
        .child(
            v_flex()
                .relative()
                .w_full()
                .max_w_2_3()
                .min_w_0()
                .child(
                    h_flex()
                        .w_full()
                        .gap_1()
                        .child(Label::new(ui_text::SharedString::new_static(title)))
                        .when_some(reset_fn, |this, reset_to_default| {
                            this.child(
                                IconButton::new("reset-to-default-btn", IconName::Undo)
                                    .icon_color(Color::Muted)
                                    .icon_size(IconSize::Small)
                                    .aria_label(ui_text::text!("Reset to Default"))
                                    .tooltip(Tooltip::text(ui_text::text!("Reset to Default")))
                                    .on_click(move |_, window, cx| {
                                        reset_to_default(window, cx);
                                    }),
                            )
                        })
                        .when_some(modified_in, |this, modified_in| {
                            this.child(
                                Label::new(format!(
                                    "\u{2014}  {}",
                                    ui_text::text!("Modified in {file}", file = modified_in)
                                ))
                                .color(Color::Muted)
                                .size(LabelSize::Small),
                            )
                        }),
                )
                .child(
                    Label::new(ui_text::SharedString::new_static(description))
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .render_code_spans(),
                ),
        )
        .child(control)
        .when(settings_window.sub_page_stack.is_empty(), |this| {
            this.child(render_settings_item_link(
                description,
                json_path,
                sub_field,
                settings_window,
                cx,
            ))
        })
}

fn render_settings_item(
    settings_window: &SettingsWindow,
    setting_item: &SettingItem,
    file: SettingsUiFile,
    control: AnyElement,
    sub_field: bool,
    cx: &mut Context<'_, SettingsWindow>,
) -> Stateful<Div> {
    let (found_in_file, _) = setting_item.field.file_set_in(file.clone(), cx);
    let file_set_in = SettingsUiFile::from_settings(found_in_file.clone());

    let reset_fn = if sub_field {
        None
    } else {
        setting_item
            .field
            .reset_to_default_fn(&file, &found_in_file, cx)
    };

    let modified_in = file_set_in
        .filter(|f| f != &file)
        .and_then(|f| settings_window.display_name(&f));

    render_settings_item_layout(
        settings_window,
        setting_item.title,
        setting_item.description,
        control,
        reset_fn,
        modified_in,
        setting_item.field.json_path(),
        sub_field,
        cx,
    )
}

fn render_settings_item_link(
    id: impl Into<ElementId>,
    json_path: Option<&'static str>,
    sub_field: bool,
    settings_window: &SettingsWindow,
    cx: &mut Context<'_, SettingsWindow>,
) -> impl IntoElement {
    let copied_link_matches =
        json_path.is_some() && json_path == settings_window.last_copied_link_path;

    let (link_icon, link_icon_color) = if copied_link_matches {
        (IconName::Check, Color::Success)
    } else {
        (IconName::Link, Color::Muted)
    };

    div()
        .absolute()
        .top(rems_from_px(18_f32))
        .map(|this| {
            if sub_field {
                this.visible_on_hover("setting-sub-item")
                    .left(rems_from_px(-8.5_f32))
            } else {
                this.visible_on_hover("setting-item")
                    .left(rems_from_px(-22.0_f32))
            }
        })
        .child(
            IconButton::new((id.into(), "copy-link-btn"), link_icon)
                .icon_color(link_icon_color)
                .icon_size(IconSize::Small)
                .shape(IconButtonShape::Square)
                .aria_label(ui_text::text!("Copy Link"))
                .tooltip(Tooltip::text(ui_text::text!("Copy Link")))
                .when_some(json_path, |this, path| {
                    this.on_click(cx.listener(move |this, _, _, cx| {
                        let link = format!("moon://settings/{}", path);
                        cx.write_to_clipboard(ClipboardItem::new_string(link));
                        this.last_copied_link_path = Some(path);
                        cx.notify();
                    }))
                }),
        )
}

struct SettingItem {
    title: &'static str,
    description: &'static str,
    field: Box<dyn AnySettingField>,
    metadata: Option<Box<SettingsFieldMetadata>>,
    files: FileMask,
}

struct DynamicItem {
    discriminant: SettingItem,
    pick_discriminant: fn(&SettingsContent) -> Option<usize>,
    fields: Vec<Vec<SettingItem>>,
}

impl PartialEq for DynamicItem {
    fn eq(&self, other: &Self) -> bool {
        self.discriminant == other.discriminant && self.fields == other.fields
    }
}

#[derive(PartialEq, Eq, Clone, Copy)]
struct FileMask(u8);

impl std::fmt::Debug for FileMask {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FileMask(")?;
        let mut items = vec![];

        if self.contains(USER) {
            items.push("USER");
        }
        if self.contains(PROJECT) {
            items.push("LOCAL");
        }
        if self.contains(SERVER) {
            items.push("SERVER");
        }

        write!(f, "{})", items.join(" | "))
    }
}

const USER: FileMask = FileMask(1 << 0);
const PROJECT: FileMask = FileMask(1 << 2);
const SERVER: FileMask = FileMask(1 << 3);

impl std::ops::BitAnd for FileMask {
    type Output = Self;

    fn bitand(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

impl std::ops::BitOr for FileMask {
    type Output = Self;

    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl FileMask {
    fn contains(&self, other: FileMask) -> bool {
        self.0 & other.0 != 0
    }
}

impl PartialEq for SettingItem {
    fn eq(&self, other: &Self) -> bool {
        self.title == other.title
            && self.description == other.description
            && (match (&self.metadata, &other.metadata) {
                (None, None) => true,
                (Some(m1), Some(m2)) => m1.placeholder == m2.placeholder,
                _ => false,
            })
    }
}

#[derive(Clone, PartialEq, Default)]
enum SubPageType {
    Language,
    #[default]
    Other,
}

#[derive(Clone)]
struct SubPageLink {
    title: SharedString,
    r#type: SubPageType,
    description: Option<SharedString>,
    search_aliases: &'static [&'static str],
    /// See [`SettingField.json_path`]
    json_path: Option<&'static str>,
    /// Whether or not the settings in this sub page are configurable in settings.json
    /// Removes the "Edit in settings.json" button from the page.
    in_json: bool,
    files: FileMask,
    render:
        fn(&SettingsWindow, &ScrollHandle, &mut Window, &mut Context<SettingsWindow>) -> AnyElement,
}

impl PartialEq for SubPageLink {
    fn eq(&self, other: &Self) -> bool {
        self.title == other.title
    }
}

#[derive(Clone)]
struct ActionLink {
    title: &'static str,
    description: Option<&'static str>,
    button_text: &'static str,
    on_click: Arc<dyn Fn(&mut SettingsWindow, &mut Window, &mut App) + Send + Sync>,
    files: FileMask,
}

impl PartialEq for ActionLink {
    fn eq(&self, other: &Self) -> bool {
        self.title == other.title
    }
}

fn title_matches_query_word(title: &'static str, query_word: &str) -> bool {
    title
        .to_lowercase()
        .split_whitespace()
        .any(|title_word| title_word.starts_with(query_word))
}

fn all_language_names(cx: &App) -> Vec<SharedString> {
    let state = workspace::AppState::global(cx);
    state
        .languages
        .language_names()
        .into_iter()
        .filter(|name| name.as_ref() != "Moon Keybind Context")
        .map(Into::into)
        .collect()
}

#[allow(unused)]
#[derive(Clone, PartialEq, Debug)]
enum SettingsUiFile {
    User,                                // Uses all settings.
    Project((WorktreeId, Arc<RelPath>)), // Has a special name, and special set of settings
    Server(&'static str),                // Uses a special name, and the user settings
}

impl SettingsUiFile {
    fn setting_type(&self) -> &'static str {
        match self {
            SettingsUiFile::User => "User",
            SettingsUiFile::Project(_) => "Project",
            SettingsUiFile::Server(_) => "Server",
        }
    }

    fn is_server(&self) -> bool {
        matches!(self, SettingsUiFile::Server(_))
    }

    fn worktree_id(&self) -> Option<WorktreeId> {
        match self {
            SettingsUiFile::User => None,
            SettingsUiFile::Project((worktree_id, _)) => Some(*worktree_id),
            SettingsUiFile::Server(_) => None,
        }
    }

    fn from_settings(file: settings::SettingsFile) -> Option<Self> {
        Some(match file {
            settings::SettingsFile::User => SettingsUiFile::User,
            settings::SettingsFile::Project(location) => SettingsUiFile::Project(location),
            settings::SettingsFile::Server => SettingsUiFile::Server("todo: server name"),
            settings::SettingsFile::Default => return None,
            settings::SettingsFile::Global => return None,
        })
    }

    fn to_settings(&self) -> settings::SettingsFile {
        match self {
            SettingsUiFile::User => settings::SettingsFile::User,
            SettingsUiFile::Project(location) => settings::SettingsFile::Project(location.clone()),
            SettingsUiFile::Server(_) => settings::SettingsFile::Server,
        }
    }

    fn mask(&self) -> FileMask {
        match self {
            SettingsUiFile::User => USER,
            SettingsUiFile::Project(_) => PROJECT,
            SettingsUiFile::Server(_) => SERVER,
        }
    }
}

impl SettingsWindow {
    fn new(
        original_window: Option<WindowHandle<MultiWorkspace>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let font_family_cache = theme::FontFamilyCache::global(cx);

        cx.spawn(async move |this, cx| {
            font_family_cache.prefetch(cx).await;
            this.update(cx, |_, cx| {
                cx.notify();
            })
        })
        .detach();

        let current_file = SettingsUiFile::User;
        let search_bar = cx.new(|cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_placeholder_text(&ui_text::text!("Search settings…"), window, cx);
            editor
        });
        cx.subscribe(&search_bar, |this, _, event: &EditorEvent, cx| {
            let EditorEvent::Edited { transaction_id: _ } = event else {
                return;
            };

            if this.opening_link {
                this.opening_link = false;
                return;
            }
            this.update_matches(cx);
        })
        .detach();

        let mut ui_font_size = ThemeSettings::get_global(cx).ui_font_size(cx);
        cx.observe_global::<agent_settings::AgentProviders>(|this, cx| {
            this.list_state.remeasure();
            cx.notify();
        })
        .detach();
        cx.observe_global_in::<SettingsStore>(window, move |this, window, cx| {
            this.fetch_files(window, cx);

            let pages_with_feature_off =
                page_data::pages_with_feature_off(SettingsStore::global(cx).merged_settings());
            if pages_with_feature_off != this.pages_with_feature_off {
                this.pages_with_feature_off = pages_with_feature_off;
                this.update_matches(cx);
            }

            // Whenever settings are changed, it's possible that the changed
            // settings affects the rendering of the `SettingsWindow`, like is
            // the case with `ui_font_size`. When that happens, we need to
            // instruct the `ListState` to re-measure the list items, as the
            // list item heights may have changed depending on the new font
            // size.
            let new_ui_font_size = ThemeSettings::get_global(cx).ui_font_size(cx);
            if new_ui_font_size != ui_font_size {
                this.list_state.remeasure();
                ui_font_size = new_ui_font_size;
            }

            cx.notify();
        })
        .detach();

        cx.on_window_closed(|cx, _window_id| {
            if let Some(existing_window) = cx
                .windows()
                .into_iter()
                .find_map(|window| window.downcast::<SettingsWindow>())
                && cx.windows().len() == 1
            {
                cx.update_window(*existing_window, |_, window, _| {
                    window.remove_window();
                })
                .ok();
            }
        })
        .detach();

        let app_state = AppState::global(cx);
        let workspaces: Vec<Entity<Workspace>> = app_state
            .workspace_store
            .read(cx)
            .workspaces()
            .filter_map(|weak| weak.upgrade())
            .collect();

        for workspace in workspaces {
            let project = workspace.read(cx).project().clone();
            cx.observe_release_in(&project, window, |this, _, window, cx| {
                this.fetch_files(window, cx)
            })
            .detach();
            cx.subscribe_in(&project, window, Self::handle_project_event)
                .detach();
            cx.observe_release_in(&workspace, window, |this, _, window, cx| {
                this.fetch_files(window, cx)
            })
            .detach();
        }

        let this_weak = cx.weak_entity();
        cx.observe_new::<Project>({
            let this_weak = this_weak.clone();

            move |_, window, cx| {
                let project = cx.entity();
                let Some(window) = window else {
                    return;
                };

                this_weak
                    .update(cx, |_, cx| {
                        cx.defer_in(window, |settings_window, window, cx| {
                            settings_window.fetch_files(window, cx)
                        });
                        cx.observe_release_in(&project, window, |_, _, window, cx| {
                            cx.defer_in(window, |this, window, cx| this.fetch_files(window, cx));
                        })
                        .detach();

                        cx.subscribe_in(&project, window, Self::handle_project_event)
                            .detach();
                    })
                    .ok();
            }
        })
        .detach();

        let handle = window.window_handle();
        cx.observe_new::<Workspace>(move |workspace, _, cx| {
            let project = workspace.project().clone();
            let this_weak = this_weak.clone();

            // We defer on the settings window (via `handle`) rather than using
            // the workspace's window from observe_new. When window.defer() runs
            // its callback, it calls handle.update() which temporarily removes
            // that window from cx.windows. If we deferred on the workspace's
            // window, then when fetch_files() tries to read ALL workspaces from
            // the store (including the newly created one), it would fail with
            // "window not found" because that workspace's window would be
            // temporarily removed from cx.windows for the duration of our callback.
            handle
                .update(cx, move |_, window, cx| {
                    window.defer(cx, move |window, cx| {
                        this_weak
                            .update(cx, |this, cx| {
                                this.fetch_files(window, cx);
                                cx.observe_release_in(&project, window, |this, _, window, cx| {
                                    this.fetch_files(window, cx)
                                })
                                .detach();
                            })
                            .ok();
                    });
                })
                .ok();
        })
        .detach();

        let title_bar = if !cfg!(target_os = "macos") {
            Some(cx.new(|cx| PlatformTitleBar::new("settings-title-bar", cx)))
        } else {
            None
        };

        let list_state = gpui::ListState::new(0, gpui::ListAlignment::Top, px(0.0)).measure_all();
        list_state.set_scroll_handler(|_, _, _| {});

        let mut this = Self {
            title_bar,
            original_window,

            worktree_root_dirs: HashMap::default(),
            allowlist: Default::default(),
            files: vec![],

            current_file: current_file,
            project_setting_file_buffers: HashMap::default(),
            project_settings_save_error: None,
            pages: vec![],
            sub_page_stack: vec![],
            opening_link: false,
            navbar_entries: vec![],
            navbar_entry: 0,
            use_grouped_moon_nav: true,
            navbar_scroll_handle: UniformListScrollHandle::default(),
            search_bar,
            search_task: None,
            filter_table: vec![],
            pages_with_feature_off: Vec::new(),
            has_query: false,
            content_handles: vec![],
            focus_handle: cx.focus_handle(),
            navbar_focus_handle: NonFocusableHandle::new(
                NAVBAR_CONTAINER_TAB_INDEX,
                false,
                window,
                cx,
            ),
            navbar_focus_subscriptions: vec![],
            content_focus_handle: NonFocusableHandle::new(
                CONTENT_CONTAINER_TAB_INDEX,
                false,
                window,
                cx,
            ),
            files_focus_handle: cx
                .focus_handle()
                .tab_index(HEADER_CONTAINER_TAB_INDEX)
                .tab_stop(false),
            search_index: None,
            regex_validation_error: None,
            list_state,
            last_copied_link_path: None,
        };

        this.fetch_files(window, cx);
        this.build_ui(window, cx);
        this.build_search_index();

        this.search_bar.update(cx, |editor, cx| {
            editor.focus_handle(cx).focus(window, cx);
        });

        this
    }

    fn clear_search(&mut self, window: &mut Window, cx: &mut Context<SettingsWindow>) {
        if !self.search_bar.read(cx).is_empty(cx) {
            self.search_bar.update(cx, |editor, cx| {
                editor.set_text("", window, cx);
            });
        }
    }

    fn handle_project_event(
        &mut self,
        _: &Entity<Project>,
        event: &project::Event,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) {
        match event {
            project::Event::WorktreeRemoved(_) | project::Event::WorktreeAdded(_) => {
                cx.defer_in(window, |this, window, cx| {
                    this.fetch_files(window, cx);
                });
            }
            _ => {}
        }
    }

    fn toggle_navbar_entry(&mut self, nav_entry_index: usize) {
        let Some(entry) = self.navbar_entries.get_mut(nav_entry_index) else {
            return;
        };
        if !entry.is_root || entry.kind == NavBarEntryKind::ExtensionsAction {
            return;
        }

        let is_more_group = entry.kind == NavBarEntryKind::MoreSettingsGroup;
        entry.expanded = !entry.expanded;
        if !is_more_group {
            self.navbar_entry = nav_entry_index;
        }
        self.reset_list_state();
    }

    fn toggle_and_focus_navbar_entry(
        &mut self,
        nav_entry_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.toggle_navbar_entry(nav_entry_index);
        window.focus(&self.navbar_entries[nav_entry_index].focus_handle, cx);
        cx.notify();
    }

    fn toggle_navbar_entry_on_double_click(
        &mut self,
        nav_entry_index: usize,
        event: &gpui::ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(entry) = self.navbar_entries.get(nav_entry_index) else {
            return false;
        };
        if entry.kind != NavBarEntryKind::Page || event.click_count() != 2 {
            return false;
        }

        self.toggle_and_focus_navbar_entry(nav_entry_index, window, cx);
        true
    }

    fn more_settings_group_index(&self) -> Option<usize> {
        self.navbar_entries
            .iter()
            .position(|entry| entry.kind == NavBarEntryKind::MoreSettingsGroup)
    }

    fn expand_more_settings_group(&mut self) {
        if let Some(index) = self.more_settings_group_index() {
            self.navbar_entries[index].expanded = true;
        }
    }

    fn push_page_navbar_entries(
        navbar_entries: &mut Vec<NavBarEntry>,
        page_index: usize,
        page: &SettingsPage,
        title: &'static str,
        is_more_setting: bool,
        cx: &App,
    ) {
        navbar_entries.push(NavBarEntry {
            title,
            kind: NavBarEntryKind::Page,
            is_root: true,
            expanded: false,
            is_more_setting,
            page_index,
            item_index: None,
            focus_handle: cx.focus_handle().tab_index(0).tab_stop(true),
        });

        for (item_index, item) in page.items.iter().enumerate() {
            let SettingsPageItem::SectionHeader(section_title) = item else {
                continue;
            };
            navbar_entries.push(NavBarEntry {
                title: section_title,
                kind: NavBarEntryKind::Section,
                is_root: false,
                expanded: false,
                is_more_setting,
                page_index,
                item_index: Some(item_index),
                focus_handle: cx.focus_handle().tab_index(0).tab_stop(true),
            });
        }
    }

    fn build_navbar(&mut self, cx: &App) {
        let mut navbar_entries = Vec::new();

        if !self.use_grouped_moon_nav {
            for (page_index, page) in self.pages.iter().enumerate() {
                Self::push_page_navbar_entries(
                    &mut navbar_entries,
                    page_index,
                    page,
                    page.title,
                    false,
                    cx,
                );
            }
            self.navbar_entries = navbar_entries;
            return;
        }

        let include_extensions = SettingsRuntimeProfile::includes("extensions", cx);
        let mut inserted_extensions = false;
        let mut secondary_pages = Vec::new();

        for (page_index, page) in self.pages.iter().enumerate() {
            if is_primary_moon_page(page.title) {
                if !inserted_extensions
                    && include_extensions
                    && matches!(page.title, "Keymap" | "Appearance")
                {
                    navbar_entries.push(NavBarEntry {
                        title: "Extensions and features",
                        kind: NavBarEntryKind::ExtensionsAction,
                        is_root: true,
                        expanded: false,
                        is_more_setting: false,
                        page_index: 0,
                        item_index: None,
                        focus_handle: cx.focus_handle().tab_index(0).tab_stop(true),
                    });
                    inserted_extensions = true;
                }
                Self::push_page_navbar_entries(
                    &mut navbar_entries,
                    page_index,
                    page,
                    nav_display_title(page.title),
                    false,
                    cx,
                );
                if !inserted_extensions && include_extensions && page.title == "Agent Chat" {
                    navbar_entries.push(NavBarEntry {
                        title: "Extensions and features",
                        kind: NavBarEntryKind::ExtensionsAction,
                        is_root: true,
                        expanded: false,
                        is_more_setting: false,
                        page_index: 0,
                        item_index: None,
                        focus_handle: cx.focus_handle().tab_index(0).tab_stop(true),
                    });
                    inserted_extensions = true;
                }
            } else {
                secondary_pages.push((page_index, page));
            }
        }

        if !inserted_extensions && include_extensions {
            navbar_entries.push(NavBarEntry {
                title: "Extensions and features",
                kind: NavBarEntryKind::ExtensionsAction,
                is_root: true,
                expanded: false,
                is_more_setting: false,
                page_index: 0,
                item_index: None,
                focus_handle: cx.focus_handle().tab_index(0).tab_stop(true),
            });
        }

        if !secondary_pages.is_empty() {
            navbar_entries.push(NavBarEntry {
                title: "More settings",
                kind: NavBarEntryKind::MoreSettingsGroup,
                is_root: true,
                expanded: false,
                is_more_setting: false,
                page_index: 0,
                item_index: None,
                focus_handle: cx.focus_handle().tab_index(0).tab_stop(true),
            });

            for (page_index, page) in secondary_pages {
                Self::push_page_navbar_entries(
                    &mut navbar_entries,
                    page_index,
                    page,
                    page.title,
                    true,
                    cx,
                );
            }
        }

        self.navbar_entries = navbar_entries;
    }

    fn setup_navbar_focus_subscriptions(
        &mut self,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) {
        let mut focus_subscriptions = Vec::new();

        for entry_index in 0..self.navbar_entries.len() {
            if !self.navbar_entries[entry_index].is_page_or_section() {
                continue;
            }
            let focus_handle = self.navbar_entries[entry_index].focus_handle.clone();

            let subscription = cx.on_focus(
                &focus_handle,
                window,
                move |this: &mut SettingsWindow,
                      window: &mut Window,
                      cx: &mut Context<SettingsWindow>| {
                    if this.sub_page_stack.is_empty() {
                        this.open_and_scroll_to_navbar_entry(entry_index, None, false, window, cx);
                    }
                },
            );
            focus_subscriptions.push(subscription);
        }
        self.navbar_focus_subscriptions = focus_subscriptions;
    }

    fn visible_navbar_entries(&self) -> impl Iterator<Item = (usize, &NavBarEntry)> {
        let mut index = 0;
        let entries = &self.navbar_entries;
        let search_matches = &self.filter_table;
        let has_query = self.has_query;
        std::iter::from_fn(move || {
            while index < entries.len() {
                let entry = &entries[index];
                let included_in_search = match entry.kind {
                    NavBarEntryKind::ExtensionsAction => !has_query,
                    NavBarEntryKind::MoreSettingsGroup => {
                        entries.iter().skip(index + 1).any(|candidate| {
                            candidate.is_more_setting
                                && candidate.kind == NavBarEntryKind::Page
                                && (search_matches[candidate.page_index].iter().any(|b| *b)
                                    || search_matches[candidate.page_index].is_empty())
                        })
                    }
                    NavBarEntryKind::Page => {
                        search_matches[entry.page_index].iter().any(|b| *b)
                            || search_matches[entry.page_index].is_empty()
                    }
                    NavBarEntryKind::Section => {
                        let item_index = entry.item_index.unwrap_or(0);
                        search_matches[entry.page_index][item_index]
                    }
                };
                if included_in_search {
                    break;
                }
                index += 1;
            }
            if index >= entries.len() {
                return None;
            }
            let entry = &entries[index];
            let entry_index = index;

            index += 1;
            match entry.kind {
                NavBarEntryKind::MoreSettingsGroup => {
                    if !entry.expanded && !has_query {
                        while index < entries.len() && entries[index].is_more_setting {
                            index += 1;
                        }
                    }
                }
                NavBarEntryKind::Page => {
                    if !entry.expanded && !has_query {
                        while index < entries.len() && !entries[index].is_root {
                            index += 1;
                        }
                    }
                }
                NavBarEntryKind::Section | NavBarEntryKind::ExtensionsAction => {}
            }

            Some((entry_index, entry))
        })
    }

    fn filter_matches_to_file(&mut self) {
        let current_file = self.current_file.mask();
        for (page, page_filter) in std::iter::zip(&self.pages, &mut self.filter_table) {
            if self.pages_with_feature_off.contains(&page.title)
                && let Some(toggle_index) = page
                    .items
                    .iter()
                    .position(|item| matches!(item, SettingsPageItem::SettingItem(_)))
            {
                for shown in page_filter.iter_mut().skip(toggle_index + 1) {
                    *shown = false;
                }
            }
            let mut header_index = 0;
            let mut any_found_since_last_header = true;

            for (index, item) in page.items.iter().enumerate() {
                match item {
                    SettingsPageItem::SectionHeader(_) => {
                        if !any_found_since_last_header {
                            page_filter[header_index] = false;
                        }
                        header_index = index;
                        any_found_since_last_header = false;
                    }
                    SettingsPageItem::SettingItem(SettingItem { files, .. })
                    | SettingsPageItem::SubPageLink(SubPageLink { files, .. })
                    | SettingsPageItem::DynamicItem(DynamicItem {
                        discriminant: SettingItem { files, .. },
                        ..
                    })
                    | SettingsPageItem::ActionLink(ActionLink { files, .. }) => {
                        if !files.contains(current_file) {
                            page_filter[index] = false;
                        } else {
                            any_found_since_last_header = true;
                        }
                    }
                    SettingsPageItem::RuntimeInfo(info) => {
                        if matches!(
                            info,
                            RuntimeInfo::AgentProviders | RuntimeInfo::AgentAllowlist
                        ) && !USER.contains(current_file)
                        {
                            page_filter[index] = false;
                        } else {
                            any_found_since_last_header = true;
                        }
                    }
                }
            }
            if let Some(last_header) = page_filter.get_mut(header_index)
                && !any_found_since_last_header
            {
                *last_header = false;
            }
        }
    }

    fn filter_by_json_path(&self, query: &str) -> Vec<usize> {
        let Some(path) = query.strip_prefix('#') else {
            return vec![];
        };
        let Some(search_index) = self.search_index.as_ref() else {
            return vec![];
        };
        let mut indices = vec![];
        for (index, SearchKeyLUTEntry { json_path, .. }) in search_index.key_lut.iter().enumerate()
        {
            let Some(json_path) = json_path else {
                continue;
            };

            if let Some(post) = json_path.strip_prefix(path)
                && (post.is_empty() || post.starts_with('.'))
            {
                indices.push(index);
            }
        }
        indices
    }

    fn apply_match_indices(&mut self, match_indices: impl Iterator<Item = usize>, query: &str) {
        let Some(search_index) = self.search_index.as_ref() else {
            return;
        };

        for page in &mut self.filter_table {
            page.fill(false);
        }

        for match_index in match_indices {
            let SearchKeyLUTEntry {
                page_index,
                header_index,
                item_index,
                ..
            } = search_index.key_lut[match_index];
            let page = &mut self.filter_table[page_index];
            page[header_index] = true;
            page[item_index] = true;
        }
        self.has_query = true;
        self.filter_matches_to_file();
        let query_lower = query.to_lowercase();
        let query_words: Vec<&str> = query_lower.split_whitespace().collect();
        self.open_best_matching_nav_page(&query_words);
        self.reset_list_state();
        self.scroll_content_to_best_match(&query_words);
    }

    fn update_matches(&mut self, cx: &mut Context<SettingsWindow>) {
        self.search_task.take();
        let query = self.search_bar.read(cx).text(cx);
        if query.is_empty() || self.search_index.is_none() {
            for page in &mut self.filter_table {
                page.fill(true);
            }
            self.has_query = false;
            self.filter_matches_to_file();
            self.reset_list_state();
            cx.notify();
            return;
        }

        let is_json_link_query = query.starts_with("#");
        if is_json_link_query {
            let indices = self.filter_by_json_path(&query);
            if !indices.is_empty() {
                self.apply_match_indices(indices.into_iter(), &query);
                cx.notify();
                return;
            }
        }

        let search_index = self.search_index.as_ref().unwrap().clone();

        self.search_task = Some(cx.spawn(async move |this, cx| {
            let exact_match_task = cx.background_spawn({
                let search_index = search_index.clone();
                let query = query.clone();
                async move {
                    let query_lower = query.to_lowercase();
                    let query_words: Vec<&str> = query_lower.split_whitespace().collect();
                    if query_words.is_empty() {
                        return Vec::new();
                    }
                    search_index
                        .documents
                        .iter()
                        .filter(|doc| doc.matches(&query_words))
                        .map(|doc| doc.id)
                        .collect::<Vec<usize>>()
                }
            });
            let cancel_flag = std::sync::atomic::AtomicBool::new(false);
            let fuzzy_search_task = fuzzy::match_strings(
                search_index.fuzzy_match_candidates.as_slice(),
                &query,
                false,
                true,
                search_index.fuzzy_match_candidates.len(),
                &cancel_flag,
                cx.background_executor().clone(),
            );

            let fuzzy_matches = fuzzy_search_task.await;
            let exact_matches = exact_match_task.await;

            this.update(cx, |this, cx| {
                let exact_indices = exact_matches.into_iter();
                let fuzzy_indices = fuzzy_matches
                    .into_iter()
                    .take_while(|fuzzy_match| fuzzy_match.score >= 0.5)
                    .map(|fuzzy_match| fuzzy_match.candidate_id);
                let merged_indices = exact_indices.chain(fuzzy_indices);

                this.apply_match_indices(merged_indices, &query);
                cx.notify();
            })
            .ok();

            cx.background_executor().timer(Duration::from_secs(1)).await;
        }));
    }

    fn build_filter_table(&mut self) {
        self.filter_table = self
            .pages
            .iter()
            .map(|page| vec![true; page.items.len()])
            .collect::<Vec<_>>();
    }

    fn build_search_index(&mut self) {
        self.search_index = Some(Arc::new(SearchIndex::new(&self.pages)));
    }

    fn build_content_handles(&mut self, window: &mut Window, cx: &mut Context<SettingsWindow>) {
        self.content_handles = self
            .pages
            .iter()
            .map(|page| {
                std::iter::repeat_with(|| NonFocusableHandle::new(0, false, window, cx))
                    .take(page.items.len())
                    .collect()
            })
            .collect::<Vec<_>>();
    }

    fn reset_list_state(&mut self) {
        let mut visible_items_count = self.visible_page_items().count();

        if visible_items_count > 0 {
            // show page title if page is non empty
            visible_items_count += 1;
        }

        self.list_state.reset(visible_items_count);
    }

    fn build_ui(&mut self, window: &mut Window, cx: &mut Context<SettingsWindow>) {
        self.pages_with_feature_off =
            page_data::pages_with_feature_off(SettingsStore::global(cx).merged_settings());
        if self.pages.is_empty() {
            self.pages = page_data::settings_data(cx);
            self.build_navbar(cx);
            self.setup_navbar_focus_subscriptions(window, cx);
            self.build_content_handles(window, cx);
        }
        self.sub_page_stack.clear();
        // PERF: doesn't have to be rebuilt, can just be filled with true. pages is constant once it is built
        self.build_filter_table();
        self.reset_list_state();
        self.update_matches(cx);

        cx.notify();
    }

    #[track_caller]
    fn fetch_files(&mut self, window: &mut Window, cx: &mut Context<SettingsWindow>) {
        self.worktree_root_dirs.clear();
        let prev_files = self.files.clone();
        let settings_store = cx.global::<SettingsStore>();
        let mut ui_files = vec![];
        let mut all_files = settings_store.get_all_files();
        if !all_files.contains(&settings::SettingsFile::User) {
            all_files.push(settings::SettingsFile::User);
        }
        for file in all_files {
            let Some(settings_ui_file) = SettingsUiFile::from_settings(file) else {
                continue;
            };
            if settings_ui_file.is_server() {
                continue;
            }

            if let Some(worktree_id) = settings_ui_file.worktree_id() {
                let directory_name = all_projects(self.original_window.as_ref(), cx)
                    .find_map(|project| project.read(cx).worktree_for_id(worktree_id, cx))
                    .map(|worktree| worktree.read(cx).root_name());

                let Some(directory_name) = directory_name else {
                    log::error!(
                        "No directory name found for settings file at worktree ID: {}",
                        worktree_id
                    );
                    continue;
                };

                self.worktree_root_dirs
                    .insert(worktree_id, directory_name.as_unix_str().to_string());
            }

            let focus_handle = prev_files
                .iter()
                .find_map(|(prev_file, handle)| {
                    (prev_file == &settings_ui_file).then(|| handle.clone())
                })
                .unwrap_or_else(|| cx.focus_handle().tab_index(0).tab_stop(true));
            ui_files.push((settings_ui_file, focus_handle));
        }

        ui_files.reverse();

        if self.original_window.is_some() {
            let mut missing_worktrees = Vec::new();

            for worktree in all_projects(self.original_window.as_ref(), cx)
                .flat_map(|project| project.read(cx).visible_worktrees(cx))
                .filter(|tree| !self.worktree_root_dirs.contains_key(&tree.read(cx).id()))
            {
                let worktree = worktree.read(cx);
                let worktree_id = worktree.id();
                let Some(directory_name) = worktree.root_dir().and_then(|file| {
                    file.file_name()
                        .map(|os_string| os_string.to_string_lossy().to_string())
                }) else {
                    continue;
                };

                missing_worktrees.push((worktree_id, directory_name.clone()));
                let path = RelPath::empty().to_owned().into_arc();

                let settings_ui_file = SettingsUiFile::Project((worktree_id, path));

                let focus_handle = prev_files
                    .iter()
                    .find_map(|(prev_file, handle)| {
                        (prev_file == &settings_ui_file).then(|| handle.clone())
                    })
                    .unwrap_or_else(|| cx.focus_handle().tab_index(0).tab_stop(true));

                ui_files.push((settings_ui_file, focus_handle));
            }

            self.worktree_root_dirs.extend(missing_worktrees);
        }

        self.files = ui_files;
        let current_file_still_exists = self
            .files
            .iter()
            .any(|(file, _)| file == &self.current_file);
        if !current_file_still_exists {
            self.change_file(0, window, cx);
        }
    }

    fn open_navbar_entry_page(&mut self, navbar_entry: usize) {
        if !self.navbar_entries[navbar_entry].is_page_or_section() {
            return;
        }
        if self.navbar_entries[navbar_entry].is_more_setting {
            self.expand_more_settings_group();
        }
        if !self.is_nav_entry_visible(navbar_entry) {
            self.open_first_nav_page();
            return;
        }

        let is_new_page = self.navbar_entries[self.navbar_entry].page_index
            != self.navbar_entries[navbar_entry].page_index;

        self.navbar_entry = navbar_entry;

        // We only need to reset visible items when updating matches
        // and selecting a new page
        if is_new_page {
            self.reset_list_state();
        }

        self.sub_page_stack.clear();
    }

    fn open_best_matching_nav_page(&mut self, query_words: &[&str]) {
        let first_entry = self
            .visible_navbar_entries()
            .enumerate()
            .find(|(_, (_, entry))| entry.is_page_or_section())
            .map(|(logical_index, (index, _))| (logical_index, index));
        let best_match = self
            .visible_navbar_entries()
            .enumerate()
            .filter(|(_, (_, entry))| !entry.is_root && entry.is_page_or_section())
            .map(|(logical_index, (index, entry))| {
                let matching_words = query_words
                    .iter()
                    .filter(|query_word| title_matches_query_word(entry.title, query_word))
                    .count();
                (logical_index, index, matching_words)
            })
            .filter(|(_, _, count)| *count > 0)
            .max_by_key(|(_, _, count)| *count)
            .map(|(logical_index, index, _)| (logical_index, index));
        if let Some((logical_index, navbar_entry_index)) = best_match.or(first_entry) {
            self.open_navbar_entry_page(navbar_entry_index);
            self.navbar_scroll_handle
                .scroll_to_item(logical_index + 1, gpui::ScrollStrategy::Top);
        }
    }

    fn scroll_content_to_best_match(&self, query_words: &[&str]) {
        let position = self
            .visible_page_items()
            .enumerate()
            .find(|(_, (_, item))| match item {
                SettingsPageItem::SectionHeader(title) => query_words
                    .iter()
                    .all(|query_word| title_matches_query_word(title, query_word)),
                _ => false,
            })
            .map(|(position, _)| position);
        if let Some(position) = position {
            self.list_state.scroll_to(gpui::ListOffset {
                item_ix: position + 1,
                offset_in_item: px(0.),
            });
        }
    }

    fn open_first_nav_page(&mut self) {
        let Some(first_navbar_entry_index) = self
            .visible_navbar_entries()
            .find(|(_, entry)| entry.is_page_or_section())
            .map(|(index, _)| index)
        else {
            return;
        };
        self.open_navbar_entry_page(first_navbar_entry_index);
    }

    fn change_file(&mut self, ix: usize, window: &mut Window, cx: &mut Context<SettingsWindow>) {
        if ix >= self.files.len() {
            self.current_file = SettingsUiFile::User;
            self.build_ui(window, cx);
            return;
        }

        if self.files[ix].0 == self.current_file {
            return;
        }
        self.current_file = self.files[ix].0.clone();

        self.build_ui(window, cx);

        if self
            .visible_navbar_entries()
            .any(|(index, _)| index == self.navbar_entry)
        {
            self.open_and_scroll_to_navbar_entry(self.navbar_entry, None, true, window, cx);
        } else {
            self.open_first_nav_page();
        };
    }

    /// Changes the current settings file like [`Self::change_file`], but keeps
    /// the currently open sub-page stack when every sub-page in it is
    /// available in the new file's scope (e.g. switching a Skills sub-page
    /// between the user scope and a project scope).
    fn change_file_in_sub_page(
        &mut self,
        ix: usize,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) {
        if ix >= self.files.len() || self.files[ix].0 == self.current_file {
            return;
        }
        self.current_file = self.files[ix].0.clone();

        let sub_page_stack = std::mem::take(&mut self.sub_page_stack);
        self.build_ui(window, cx);

        let file_mask = self.current_file.mask();
        if let Some(first_sub_page) = sub_page_stack.first()
            && sub_page_stack
                .iter()
                .all(|sub_page| sub_page.link.files.contains(file_mask))
        {
            if !self.is_nav_entry_visible(self.navbar_entry) {
                // The previously selected page may be filtered out in the new
                // scope (e.g. after deep-linking into a sub-page). Re-anchor
                // the navbar to the page containing the open sub-page, which
                // is visible because its sub-page link supports this scope.
                let anchor_entry = self
                    .pages
                    .iter()
                    .position(|page| {
                        page.items.iter().any(|item| {
                            matches!(item, SettingsPageItem::SubPageLink(link) if link == &first_sub_page.link)
                        })
                    })
                    .and_then(|page_index| {
                        self.navbar_entries.iter().position(|entry| {
                            entry.kind == NavBarEntryKind::Page && entry.page_index == page_index
                        })
                    });
                if let Some(anchor_entry) = anchor_entry
                    && self.is_nav_entry_visible(anchor_entry)
                {
                    self.open_navbar_entry_page(anchor_entry);
                }
            }
            if self.is_nav_entry_visible(self.navbar_entry) {
                self.sub_page_stack = sub_page_stack;
                cx.notify();
                return;
            }
        }

        if self.is_nav_entry_visible(self.navbar_entry) {
            self.open_and_scroll_to_navbar_entry(self.navbar_entry, None, true, window, cx);
        } else {
            self.open_first_nav_page();
        }
    }

    fn render_files_header(
        &self,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> impl IntoElement {
        static OVERFLOW_LIMIT: usize = 1;

        let file_button =
            |ix, file: &SettingsUiFile, focus_handle, cx: &mut Context<SettingsWindow>| {
                Button::new(
                    ix,
                    self.display_name(&file)
                        .expect("Files should always have a name"),
                )
                .toggle_state(file == &self.current_file)
                .selected_style(ButtonStyle::Tinted(ui::TintColor::Accent))
                .track_focus(focus_handle)
                .on_click(cx.listener({
                    let focus_handle = focus_handle.clone();
                    move |this, _: &gpui::ClickEvent, window, cx| {
                        this.change_file(ix, window, cx);
                        focus_handle.focus(window, cx);
                    }
                }))
            };

        let this = cx.entity();

        let selected_file_ix = self
            .files
            .iter()
            .enumerate()
            .skip(OVERFLOW_LIMIT)
            .find_map(|(ix, (file, _))| {
                if file == &self.current_file {
                    Some(ix)
                } else {
                    None
                }
            })
            .unwrap_or(OVERFLOW_LIMIT);
        let edit_in_json_id = SharedString::new(format!("edit-in-json-{}", selected_file_ix));

        h_flex()
            .id("settings-ui-files-header")
            .role(Role::Group)
            .aria_label(ui_text::text!("Settings File"))
            .w_full()
            .gap_1()
            .justify_between()
            .track_focus(&self.files_focus_handle)
            .tab_group()
            .tab_index(HEADER_GROUP_TAB_INDEX)
            .child(
                h_flex()
                    .gap_1()
                    .children(
                        self.files.iter().enumerate().take(OVERFLOW_LIMIT).map(
                            |(ix, (file, focus_handle))| file_button(ix, file, focus_handle, cx),
                        ),
                    )
                    .when(self.files.len() > OVERFLOW_LIMIT, |div| {
                        let (file, focus_handle) = &self.files[selected_file_ix];

                        div.child(file_button(selected_file_ix, file, focus_handle, cx))
                            .when(self.files.len() > OVERFLOW_LIMIT + 1, |div| {
                                div.child(
                                    DropdownMenu::new(
                                        "more-files",
                                        format!("+{}", self.files.len() - (OVERFLOW_LIMIT + 1)),
                                        ContextMenu::build(window, cx, move |mut menu, _, _| {
                                            for (mut ix, (file, focus_handle)) in self
                                                .files
                                                .iter()
                                                .enumerate()
                                                .skip(OVERFLOW_LIMIT + 1)
                                            {
                                                let (display_name, focus_handle) =
                                                    if selected_file_ix == ix {
                                                        ix = OVERFLOW_LIMIT;
                                                        (
                                                            self.display_name(&self.files[ix].0),
                                                            self.files[ix].1.clone(),
                                                        )
                                                    } else {
                                                        (
                                                            self.display_name(&file),
                                                            focus_handle.clone(),
                                                        )
                                                    };

                                                menu = menu.entry(
                                                    display_name
                                                        .expect("Files should always have a name"),
                                                    None,
                                                    {
                                                        let this = this.clone();
                                                        move |window, cx| {
                                                            this.update(cx, |this, cx| {
                                                                this.change_file(ix, window, cx);
                                                            });
                                                            focus_handle.focus(window, cx);
                                                        }
                                                    },
                                                );
                                            }

                                            menu
                                        }),
                                    )
                                    .style(DropdownStyle::Subtle)
                                    .trigger_tooltip(Tooltip::text(ui_text::text!(
                                        "View Other Projects"
                                    )))
                                    .trigger_icon(IconName::ChevronDown)
                                    .attach(gpui::Anchor::BottomLeft)
                                    .offset(gpui::Point {
                                        x: px(0.0),
                                        y: px(2.0),
                                    })
                                    .tab_index(0),
                                )
                            })
                    }),
            )
            .child(
                Button::new(edit_in_json_id, ui_text::text!("Edit in settings.json"))
                    .tab_index(0_isize)
                    .style(ButtonStyle::OutlinedGhost)
                    .tooltip(Tooltip::for_action_title_in(
                        ui_text::text!("Edit in settings.json"),
                        &OpenCurrentFile,
                        &self.focus_handle,
                    ))
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.open_current_settings_file(window, cx);
                    })),
            )
    }

    pub(crate) fn display_name(&self, file: &SettingsUiFile) -> Option<String> {
        match file {
            SettingsUiFile::User => Some(ui_text::text!("User").to_string()),
            SettingsUiFile::Project((worktree_id, path)) => self
                .worktree_root_dirs
                .get(&worktree_id)
                .map(|directory_name| {
                    let path_style = PathStyle::local();
                    if path.is_empty() {
                        directory_name.clone()
                    } else {
                        format!(
                            "{}{}{}",
                            directory_name,
                            path_style.primary_separator(),
                            path.display(path_style)
                        )
                    }
                }),
            SettingsUiFile::Server(file) => Some(file.to_string()),
        }
    }

    // TODO:
    //  Reconsider this after preview launch
    // fn file_location_str(&self) -> String {
    //     match &self.current_file {
    //         SettingsUiFile::User => "settings.json".to_string(),
    //         SettingsUiFile::Project((worktree_id, path)) => self
    //             .worktree_root_dirs
    //             .get(&worktree_id)
    //             .map(|directory_name| {
    //                 let path_style = PathStyle::local();
    //                 let file_path = path.join(paths::local_settings_file_relative_path());
    //                 format!(
    //                     "{}{}{}",
    //                     directory_name,
    //                     path_style.separator(),
    //                     file_path.display(path_style)
    //                 )
    //             })
    //             .expect("Current file should always be present in root dir map"),
    //         SettingsUiFile::Server(file) => file.to_string(),
    //     }
    // }

    fn render_search(
        &self,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> Stateful<Div> {
        let has_query = !self.search_bar.read(cx).is_empty(cx);
        let (a11y_value, a11y_text_runs) =
            text_field_a11y_state("settings-ui-search", &self.search_bar, window, cx);

        h_flex()
            .id("settings-ui-search")
            .role(Role::SearchInput)
            .aria_label(ui_text::text!("Search Settings"))
            .aria_value(a11y_value)
            .track_focus(&self.search_bar.focus_handle(cx))
            .a11y_synthetic_children(a11y_text_runs)
            .py_1()
            .pl_1p5()
            .pr_0p5()
            .h_7()
            .mb_3()
            .gap_1p5()
            .rounded_sm()
            .bg(cx.theme().colors().editor_background)
            .border_1()
            .border_color(cx.theme().colors().border)
            .child(Icon::new(IconName::MagnifyingGlass).color(Color::Muted))
            .child(self.search_bar.clone())
            .when(has_query, |this| {
                this.child(
                    IconButton::new("clear-btn", IconName::Close)
                        .icon_color(Color::Muted)
                        .icon_size(IconSize::Small)
                        .tooltip(Tooltip::text(ui_text::text!("Clear")))
                        .on_click(cx.listener(|settings_window, _, window, cx| {
                            settings_window.clear_search(window, cx);
                        })),
                )
            })
    }

    fn render_nav(
        &self,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> impl IntoElement {
        let visible_count = self.visible_navbar_entries().count();

        let focus_keybind_label = if self
            .navbar_focus_handle
            .read(cx)
            .handle
            .contains_focused(window, cx)
            || self
                .visible_navbar_entries()
                .any(|(_, entry)| entry.focus_handle.is_focused(window))
        {
            ui_text::text!("Focus Content")
        } else {
            ui_text::text!("Focus Navbar")
        };

        let mut key_context = KeyContext::new_with_defaults();
        key_context.add("NavigationMenu");
        key_context.add("menu");
        if self.search_bar.focus_handle(cx).is_focused(window) {
            key_context.add("search");
        }

        v_flex()
            .key_context(key_context)
            .on_action(cx.listener(|this, _: &CollapseNavEntry, window, cx| {
                let Some(focused_entry) = this.focused_nav_entry(window, cx) else {
                    return;
                };
                let focused_entry_parent = this.root_entry_containing(focused_entry);
                if this.navbar_entries[focused_entry_parent].expanded
                    && this.navbar_entries[focused_entry_parent].kind
                        != NavBarEntryKind::ExtensionsAction
                {
                    this.toggle_navbar_entry(focused_entry_parent);
                    window.focus(&this.navbar_entries[focused_entry_parent].focus_handle, cx);
                    cx.notify();
                } else if this.navbar_entries[focused_entry_parent].is_more_setting
                    && let Some(more_group_index) = this.more_settings_group_index()
                    && this.navbar_entries[more_group_index].expanded
                {
                    this.toggle_navbar_entry(more_group_index);
                    window.focus(&this.navbar_entries[more_group_index].focus_handle, cx);
                    cx.notify();
                }
            }))
            .on_action(cx.listener(|this, _: &ExpandNavEntry, window, cx| {
                let Some(focused_entry) = this.focused_nav_entry(window, cx) else {
                    return;
                };
                if !this.navbar_entries[focused_entry].is_root
                    || this.navbar_entries[focused_entry].kind == NavBarEntryKind::ExtensionsAction
                {
                    return;
                }
                if !this.navbar_entries[focused_entry].expanded {
                    this.toggle_navbar_entry(focused_entry);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| {
                let Some(focused_entry) = this.focused_nav_entry(window, cx) else {
                    return;
                };
                match this.navbar_entries[focused_entry].kind {
                    NavBarEntryKind::ExtensionsAction => {
                        open_extensions_in_workspace(this, cx);
                    }
                    NavBarEntryKind::MoreSettingsGroup => {
                        this.toggle_and_focus_navbar_entry(focused_entry, window, cx);
                    }
                    NavBarEntryKind::Page | NavBarEntryKind::Section => {
                        this.open_and_scroll_to_navbar_entry(
                            focused_entry,
                            None,
                            true,
                            window,
                            cx,
                        );
                    }
                }
            }))
            .on_action(
                cx.listener(|this, _: &FocusPreviousRootNavEntry, window, cx| {
                    let entry_index = this
                        .focused_nav_entry(window, cx)
                        .unwrap_or(this.navbar_entry);
                    let mut root_index = None;
                    for (index, entry) in this.visible_navbar_entries() {
                        if index >= entry_index {
                            break;
                        }
                        if entry.is_root {
                            root_index = Some(index);
                        }
                    }
                    let Some(previous_root_index) = root_index else {
                        return;
                    };
                    this.focus_and_scroll_to_nav_entry(previous_root_index, window, cx);
                }),
            )
            .on_action(cx.listener(|this, _: &FocusNextRootNavEntry, window, cx| {
                let entry_index = this
                    .focused_nav_entry(window, cx)
                    .unwrap_or(this.navbar_entry);
                let mut root_index = None;
                for (index, entry) in this.visible_navbar_entries() {
                    if index <= entry_index {
                        continue;
                    }
                    if entry.is_root {
                        root_index = Some(index);
                        break;
                    }
                }
                let Some(next_root_index) = root_index else {
                    return;
                };
                this.focus_and_scroll_to_nav_entry(next_root_index, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusFirstNavEntry, window, cx| {
                if let Some((first_entry_index, _)) = this.visible_navbar_entries().next() {
                    this.focus_and_scroll_to_nav_entry(first_entry_index, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusLastNavEntry, window, cx| {
                if let Some((last_entry_index, _)) = this.visible_navbar_entries().last() {
                    this.focus_and_scroll_to_nav_entry(last_entry_index, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusNextNavEntry, window, cx| {
                let entry_index = this
                    .focused_nav_entry(window, cx)
                    .unwrap_or(this.navbar_entry);
                let mut next_index = None;
                for (index, _) in this.visible_navbar_entries() {
                    if index > entry_index {
                        next_index = Some(index);
                        break;
                    }
                }
                let Some(next_entry_index) = next_index else {
                    return;
                };
                if this.navbar_entries[next_entry_index].is_page_or_section() {
                    this.open_and_scroll_to_navbar_entry(
                        next_entry_index,
                        Some(gpui::ScrollStrategy::Bottom),
                        false,
                        window,
                        cx,
                    );
                } else {
                    this.focus_and_scroll_to_nav_entry(next_entry_index, window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &FocusPreviousNavEntry, window, cx| {
                let entry_index = this
                    .focused_nav_entry(window, cx)
                    .unwrap_or(this.navbar_entry);
                let mut prev_index = None;
                for (index, _) in this.visible_navbar_entries() {
                    if index >= entry_index {
                        break;
                    }
                    prev_index = Some(index);
                }
                let Some(prev_entry_index) = prev_index else {
                    return;
                };
                if this.navbar_entries[prev_entry_index].is_page_or_section() {
                    this.open_and_scroll_to_navbar_entry(
                        prev_entry_index,
                        Some(gpui::ScrollStrategy::Top),
                        false,
                        window,
                        cx,
                    );
                } else {
                    this.focus_and_scroll_to_nav_entry(prev_entry_index, window, cx);
                }
            }))
            .w(SIDEBAR_WIDTH)
            .h_full()
            .p_2p5()
            .when(cfg!(target_os = "macos"), |this| this.pt_10())
            .flex_none()
            .border_r_1()
            .border_color(cx.theme().colors().border)
            .bg(cx.theme().colors().panel_background)
            .child(self.render_search(window, cx))
            .child(
                v_flex()
                    .id("settings-ui-nav")
                    .role(Role::Tree)
                    .aria_label(ui_text::text!("Settings Navigation"))
                    .flex_1()
                    .overflow_hidden()
                    .track_focus(&self.navbar_focus_handle.focus_handle(cx))
                    .tab_group()
                    .tab_index(NAVBAR_GROUP_TAB_INDEX)
                    .child(
                        uniform_list(
                            "settings-ui-nav-bar",
                            visible_count + 1,
                            cx.processor(move |this, range: Range<usize>, _, cx| {
                                this.visible_navbar_entries()
                                    .skip(range.start.saturating_sub(1))
                                    .take(range.len())
                                    .map(|(entry_index, entry)| {
                                        if entry.kind == NavBarEntryKind::ExtensionsAction {
                                            let transparent_border =
                                                cx.theme().colors().border.opacity(0.);
                                            let focused_border =
                                                cx.theme().colors().border_focused;
                                            let element_hover = cx.theme().colors().element_hover;
                                            let item_size = ui::rems_from_px(28_f32);
                                            let label = ui_text::SharedString::new_static(entry.title);

                                            return h_flex()
                                                .id(("settings-ui-navbar-entry", entry_index))
                                                .w_full()
                                                .child(
                                                    h_flex()
                                                        .id("settings-ui-extensions-action")
                                                        .role(Role::TreeItem)
                                                        .aria_label(label.clone())
                                                        .aria_level(1)
                                                        .cursor_pointer()
                                                        .size_full()
                                                        .h(item_size)
                                                        .pl_1p5()
                                                        .pr_1()
                                                        .gap_2()
                                                        .rounded_sm()
                                                        .border_1()
                                                        .border_color(transparent_border)
                                                        .focus_visible(|s| {
                                                            s.border_color(focused_border)
                                                        })
                                                        .hover(|s| s.bg(element_hover))
                                                        .track_focus(&entry.focus_handle)
                                                        .child(
                                                            Icon::new(IconName::Blocks)
                                                                .size(IconSize::XSmall)
                                                                .color(Color::Muted),
                                                        )
                                                        .child(
                                                            div()
                                                                .flex_1()
                                                                .min_w_0()
                                                                .child(
                                                                    Label::new(label)
                                                                        .color(Color::Muted)
                                                                        .truncate(),
                                                                ),
                                                        )
                                                        .child(
                                                            Icon::new(IconName::ArrowUpRight)
                                                                .size(IconSize::XSmall)
                                                                .color(Color::Muted),
                                                        )
                                                        .on_click(cx.listener(|this, _, _, cx| {
                                                            open_extensions_in_workspace(this, cx);
                                                        })),
                                                )
                                                .into_any_element();
                                        }

                                        let is_more_group =
                                            entry.kind == NavBarEntryKind::MoreSettingsGroup;
                                        let tree_item = TreeViewItem::new(
                                            ("settings-ui-navbar-entry", entry_index),
                                            ui_text::SharedString::new_static(entry.title),
                                        )
                                        .track_focus(&entry.focus_handle)
                                        .root_item(entry.is_root)
                                        .toggle_state(this.is_navbar_entry_selected(entry_index))
                                        .when(entry.is_root, |item| {
                                            item.expanded(entry.expanded || this.has_query)
                                                .on_toggle(cx.listener(
                                                    move |this, _, window, cx| {
                                                        this.toggle_and_focus_navbar_entry(
                                                            entry_index,
                                                            window,
                                                            cx,
                                                        );
                                                    },
                                                ))
                                        })
                                        .on_click({
                                            cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                                                if is_more_group {
                                                    this.toggle_and_focus_navbar_entry(
                                                        entry_index,
                                                        window,
                                                        cx,
                                                    );
                                                    return;
                                                }
                                                if this.toggle_navbar_entry_on_double_click(
                                                        entry_index,
                                                        event,
                                                        window,
                                                        cx,
                                                    )
                                                {
                                                    return;
                                                }

                                                this.open_and_scroll_to_navbar_entry(
                                                    entry_index,
                                                    None,
                                                    true,
                                                    window,
                                                    cx,
                                                );
                                            })
                                        });

                                        if entry.is_more_setting {
                                            div()
                                                .w_full()
                                                .pl_3()
                                                .child(tree_item)
                                                .into_any_element()
                                        } else {
                                            tree_item.into_any_element()
                                        }
                                    })
                                    .collect()
                            }),
                        )
                        .size_full()
                        .track_scroll(&self.navbar_scroll_handle),
                    )
                    .vertical_scrollbar_for(&self.navbar_scroll_handle, window, cx),
            )
            .child(
                h_flex()
                    .w_full()
                    .h_8()
                    .p_2()
                    .pb_0p5()
                    .flex_shrink_0()
                    .border_t_1()
                    .border_color(cx.theme().colors().border_variant)
                    .child(
                        KeybindingHint::new(
                            KeyBinding::for_action_in(
                                &ToggleFocusNav,
                                &self.navbar_focus_handle.focus_handle(cx),
                                cx,
                            ),
                            cx.theme().colors().surface_background.opacity(0.5),
                        )
                        .suffix(focus_keybind_label),
                    ),
            )
    }

    fn open_and_scroll_to_navbar_entry(
        &mut self,
        navbar_entry_index: usize,
        scroll_strategy: Option<gpui::ScrollStrategy>,
        focus_content: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.navbar_entries[navbar_entry_index].is_page_or_section() {
            self.focus_and_scroll_to_nav_entry(navbar_entry_index, window, cx);
            return;
        }
        self.open_navbar_entry_page(navbar_entry_index);
        cx.notify();

        let mut handle_to_focus = None;

        if self.navbar_entries[navbar_entry_index].is_root
            || !self.is_nav_entry_visible(navbar_entry_index)
        {
            if let Some(scroll_handle) = self.current_sub_page_scroll_handle() {
                scroll_handle.set_offset(point(px(0.), px(0.)));
            }

            if focus_content {
                let Some(first_item_index) =
                    self.visible_page_items().next().map(|(index, _)| index)
                else {
                    return;
                };
                handle_to_focus = Some(self.focus_handle_for_content_element(first_item_index, cx));
            } else if !self.is_nav_entry_visible(navbar_entry_index) {
                let Some(first_visible_nav_entry_index) =
                    self.visible_navbar_entries().next().map(|(index, _)| index)
                else {
                    return;
                };
                self.focus_and_scroll_to_nav_entry(first_visible_nav_entry_index, window, cx);
            } else {
                handle_to_focus =
                    Some(self.navbar_entries[navbar_entry_index].focus_handle.clone());
            }
        } else {
            let entry_item_index = self.navbar_entries[navbar_entry_index]
                .item_index
                .expect("Non-root items should have an item index");
            self.scroll_to_content_item(entry_item_index, window, cx);
            if focus_content {
                handle_to_focus = Some(self.focus_handle_for_content_element(entry_item_index, cx));
            } else {
                handle_to_focus =
                    Some(self.navbar_entries[navbar_entry_index].focus_handle.clone());
            }
        }

        if let Some(scroll_strategy) = scroll_strategy
            && let Some(logical_entry_index) = self
                .visible_navbar_entries()
                .into_iter()
                .position(|(index, _)| index == navbar_entry_index)
        {
            self.navbar_scroll_handle
                .scroll_to_item(logical_entry_index + 1, scroll_strategy);
        }

        // Page scroll handle updates the active item index
        // in it's next paint call after using scroll_handle.scroll_to_top_of_item
        // The call after that updates the offset of the scroll handle. So to
        // ensure the scroll handle doesn't lag behind we need to render three frames
        // back to back.
        cx.on_next_frame(window, move |_, window, cx| {
            if let Some(handle) = handle_to_focus.as_ref() {
                window.focus(handle, cx);
            }

            cx.on_next_frame(window, |_, _, cx| {
                cx.notify();
            });
            cx.notify();
        });
        cx.notify();
    }

    fn scroll_to_content_item(
        &self,
        content_item_index: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let index = self
            .visible_page_items()
            .position(|(index, _)| index == content_item_index)
            .unwrap_or(0);
        if index == 0 {
            if let Some(scroll_handle) = self.current_sub_page_scroll_handle() {
                scroll_handle.set_offset(point(px(0.), px(0.)));
            }

            self.list_state.scroll_to(gpui::ListOffset {
                item_ix: 0,
                offset_in_item: px(0.),
            });
            return;
        }
        self.list_state.scroll_to(gpui::ListOffset {
            item_ix: index + 1,
            offset_in_item: px(0.),
        });
        cx.notify();
    }

    fn is_nav_entry_visible(&self, nav_entry_index: usize) -> bool {
        self.visible_navbar_entries()
            .any(|(index, _)| index == nav_entry_index)
    }

    fn focus_and_scroll_to_first_visible_nav_entry(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(nav_entry_index) = self.visible_navbar_entries().next().map(|(index, _)| index)
        {
            self.focus_and_scroll_to_nav_entry(nav_entry_index, window, cx);
        }
    }

    fn focus_and_scroll_to_nav_entry(
        &self,
        nav_entry_index: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(position) = self
            .visible_navbar_entries()
            .position(|(index, _)| index == nav_entry_index)
        else {
            return;
        };
        self.navbar_scroll_handle
            .scroll_to_item(position, gpui::ScrollStrategy::Top);
        window.focus(&self.navbar_entries[nav_entry_index].focus_handle, cx);
        cx.notify();
    }

    fn current_sub_page_scroll_handle(&self) -> Option<&ScrollHandle> {
        self.sub_page_stack.last().map(|page| &page.scroll_handle)
    }

    fn visible_page_items(&self) -> impl Iterator<Item = (usize, &SettingsPageItem)> {
        let page_idx = self.current_page_index();

        self.current_page()
            .items
            .iter()
            .enumerate()
            .filter(move |&(item_index, _)| self.filter_table[page_idx][item_index])
    }

    fn render_sub_page_breadcrumbs(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let scope_name: SharedString = self
            .display_name(&self.current_file)
            .map(SharedString::from)
            .unwrap_or_else(|| ui_text::SharedString::new_static(self.current_file.setting_type()));

        // Only offer scopes in which every sub-page in the stack is available.
        let allowed_mask = self
            .sub_page_stack
            .iter()
            .fold(USER | PROJECT | SERVER, |mask, sub_page| {
                mask & sub_page.link.files
            });
        let allowed_file_indices: Vec<usize> = self
            .files
            .iter()
            .enumerate()
            .filter(|(_, (file, _))| allowed_mask.contains(file.mask()))
            .map(|(ix, _)| ix)
            .collect();

        let scope_element = if allowed_file_indices.len() > 1 {
            let this = cx.entity();
            DropdownMenu::new(
                "sub-page-scope-picker",
                scope_name,
                ContextMenu::build(window, cx, move |mut menu, _, _| {
                    menu = menu.header(ui_text::text!("Scope"));

                    for ix in allowed_file_indices {
                        let (file, focus_handle) = &self.files[ix];
                        let display_name = self
                            .display_name(file)
                            .expect("Files should always have a name");

                        menu = menu.toggleable_entry(
                            display_name,
                            file == &self.current_file,
                            IconPosition::End,
                            None,
                            {
                                let this = this.clone();
                                let focus_handle = focus_handle.clone();
                                move |window, cx| {
                                    this.update(cx, |this, cx| {
                                        this.change_file_in_sub_page(ix, window, cx);
                                    });
                                    focus_handle.focus(window, cx);
                                }
                            },
                        );
                    }

                    menu
                }),
            )
            .style(DropdownStyle::Subtle)
            .trigger_tooltip(Tooltip::text(ui_text::text!("Change Scope")))
            .attach(gpui::Anchor::BottomLeft)
            .offset(gpui::Point {
                x: px(0.0),
                y: px(2.0),
            })
            .tab_index(0)
            .into_any_element()
        } else {
            Label::new(scope_name)
                .color(Color::Muted)
                .into_any_element()
        };

        h_flex()
            .min_w_0()
            .gap_1()
            .overflow_x_hidden()
            .child(scope_element)
            .child(Label::new("/").color(Color::Muted))
            .children(
                itertools::intersperse(
                    std::iter::once(ui_text::SharedString::new_static(self.current_page().title))
                        .chain(
                            self.sub_page_stack
                                .iter()
                                .enumerate()
                                .flat_map(|(index, page)| {
                                    (index == 0)
                                        .then(|| page.section_header.clone())
                                        .into_iter()
                                        .chain(std::iter::once(page.link.title.clone()))
                                }),
                        ),
                    "/".into(),
                )
                .map(|item| Label::new(item).color(Color::Muted)),
            )
    }

    fn render_no_results(&self, cx: &App) -> impl IntoElement {
        let search_query = self.search_bar.read(cx).text(cx);

        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap_1()
            .child(Label::new(ui_text::text!("No Results")))
            .child(
                Label::new(ui_text::text!(
                    "No settings match \"{query}\"",
                    query = search_query
                ))
                .size(LabelSize::Small)
                .color(Color::Muted),
            )
    }

    fn render_current_page_items(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> impl IntoElement {
        let current_page_index = self.current_page_index();
        let mut page_content = v_flex()
            .id("settings-ui-page")
            .role(Role::Group)
            .aria_label(ui_text::text!("Settings Content"))
            .size_full();

        let has_active_search = !self.search_bar.read(cx).is_empty(cx);
        let has_no_results = self.visible_page_items().next().is_none() && has_active_search;

        if has_no_results {
            page_content = page_content.child(self.render_no_results(cx))
        } else {
            let last_non_header_index = self
                .visible_page_items()
                .filter_map(|(index, item)| {
                    (!matches!(item, SettingsPageItem::SectionHeader(_))).then_some(index)
                })
                .last();

            let root_nav_label = self
                .navbar_entries
                .iter()
                .find(|entry| {
                    entry.kind == NavBarEntryKind::Page
                        && entry.page_index == self.current_page_index()
                })
                .map(|entry| ui_text::SharedString::new_static(entry.title));

            let list_content = list(
                self.list_state.clone(),
                cx.processor(move |this, index, window, cx| {
                    if index == 0 {
                        return div()
                            .px(PAGE_MARGIN)
                            .when(this.sub_page_stack.is_empty(), |this| {
                                this.when_some(root_nav_label.clone(), |this, title| {
                                    this.child(
                                        Label::new(title).size(LabelSize::Large).mt_2().mb_3(),
                                    )
                                })
                            })
                            .into_any_element();
                    }

                    let mut visible_items = this.visible_page_items();
                    let Some((actual_item_index, item)) = visible_items.nth(index - 1) else {
                        return gpui::Empty.into_any_element();
                    };

                    let next_is_header = visible_items
                        .next()
                        .map(|(_, item)| matches!(item, SettingsPageItem::SectionHeader(_)))
                        .unwrap_or(false);

                    let is_last = Some(actual_item_index) == last_non_header_index;
                    let is_last_in_section = next_is_header || is_last;

                    let bottom_border = !is_last_in_section;
                    let extra_bottom_padding = is_last_in_section;

                    let item_focus_handle = this.content_handles[current_page_index]
                        [actual_item_index]
                        .focus_handle(cx);

                    v_flex()
                        .id(("settings-page-item", actual_item_index))
                        .track_focus(&item_focus_handle)
                        .w_full()
                        .min_w_0()
                        .child(item.render(
                            this,
                            actual_item_index,
                            bottom_border,
                            extra_bottom_padding,
                            window,
                            cx,
                        ))
                        .into_any_element()
                }),
            );

            page_content = page_content.child(list_content.size_full())
        }
        page_content
    }

    fn render_sub_page_items<'a, Items>(
        &self,
        items: Items,
        scroll_handle: &ScrollHandle,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> impl IntoElement
    where
        Items: Iterator<Item = (usize, &'a SettingsPageItem)>,
    {
        let page_content = v_flex()
            .id("settings-ui-page")
            .size_full()
            .overflow_y_scroll()
            .track_scroll(scroll_handle);
        self.render_sub_page_items_in(page_content, items, window, cx)
    }

    fn render_sub_page_items_in<'a, Items>(
        &self,
        page_content: Stateful<Div>,
        items: Items,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> impl IntoElement
    where
        Items: Iterator<Item = (usize, &'a SettingsPageItem)>,
    {
        let items: Vec<_> = items.collect();
        let items_len = items.len();

        let has_active_search = !self.search_bar.read(cx).is_empty(cx);
        let has_no_results = items_len == 0 && has_active_search;

        if has_no_results {
            page_content.child(self.render_no_results(cx))
        } else {
            let last_non_header_index = items
                .iter()
                .enumerate()
                .rev()
                .find(|(_, (_, item))| !matches!(item, SettingsPageItem::SectionHeader(_)))
                .map(|(index, _)| index);

            let root_nav_label = self
                .navbar_entries
                .iter()
                .find(|entry| {
                    entry.kind == NavBarEntryKind::Page
                        && entry.page_index == self.current_page_index()
                })
                .map(|entry| ui_text::SharedString::new_static(entry.title));

            page_content
                .when(self.sub_page_stack.is_empty(), |this| {
                    this.when_some(root_nav_label, |this, title| {
                        this.child(Label::new(title).size(LabelSize::Large).mt_2().mb_3())
                    })
                })
                .children(items.clone().into_iter().enumerate().map(
                    |(index, (actual_item_index, item))| {
                        let is_last_item = Some(index) == last_non_header_index;
                        let next_is_header = items.get(index + 1).is_some_and(|(_, next_item)| {
                            matches!(next_item, SettingsPageItem::SectionHeader(_))
                        });
                        let bottom_border = !next_is_header && !is_last_item;

                        let extra_bottom_padding = next_is_header || is_last_item;

                        v_flex()
                            .w_full()
                            .min_w_0()
                            .id(("settings-page-item", actual_item_index))
                            .child(item.render(
                                self,
                                actual_item_index,
                                bottom_border,
                                extra_bottom_padding,
                                window,
                                cx,
                            ))
                    },
                ))
        }
    }

    fn render_page(
        &mut self,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> impl IntoElement {
        let page_header;
        let page_content;

        if let Some(current_sub_page) = self.sub_page_stack.last() {
            page_header = h_flex()
                .w_full()
                .min_w_0()
                .justify_between()
                .child(
                    h_flex()
                        .min_w_0()
                        .ml_neg_1p5()
                        .gap_1()
                        .child(
                            IconButton::new("back-btn", IconName::ArrowLeft)
                                .icon_size(IconSize::Small)
                                .shape(IconButtonShape::Square)
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.pop_sub_page(window, cx);
                                })),
                        )
                        .child(self.render_sub_page_breadcrumbs(window, cx)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .when(current_sub_page.link.in_json, |this| {
                            this.child(
                                Button::new(
                                    "open-in-settings-file",
                                    ui_text::text!("Edit in settings.json"),
                                )
                                .tab_index(0_isize)
                                .style(ButtonStyle::OutlinedGhost)
                                .tooltip(Tooltip::for_action_title_in(
                                    ui_text::text!("Edit in settings.json"),
                                    &OpenCurrentFile,
                                    &self.focus_handle,
                                ))
                                .on_click(cx.listener(
                                    |this, _, window, cx| {
                                        this.open_current_settings_file(window, cx);
                                    },
                                )),
                            )
                        }),
                )
                .into_any_element();

            let active_page_render_fn = &current_sub_page.link.render;
            page_content =
                (active_page_render_fn)(self, &current_sub_page.scroll_handle, window, cx);
        } else {
            page_header = self.render_files_header(window, cx).into_any_element();

            page_content = self
                .render_current_page_items(window, cx)
                .into_any_element();
        }

        let current_sub_page = self.sub_page_stack.last();

        let mut warning_banner = gpui::Empty.into_any_element();
        if let Some(error) =
            SettingsStore::global(cx).error_for_file(self.current_file.to_settings())
        {
            fn banner(
                label: SharedString,
                error: String,
                cx: &mut Context<SettingsWindow>,
            ) -> impl IntoElement {
                Banner::new()
                    .severity(Severity::Warning)
                    .child(
                        v_flex()
                            .my_0p5()
                            .gap_0p5()
                            .child(Label::new(label))
                            .child(Label::new(error).size(LabelSize::Small).color(Color::Muted)),
                    )
                    .action_slot(
                        div().pr_1().pb_1().child(
                            Button::new("fix-in-json", ui_text::text!("Fix in settings.json"))
                                .tab_index(0_isize)
                                .style(ButtonStyle::Tinted(ui::TintColor::Warning))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_current_settings_file(window, cx);
                                })),
                        ),
                    )
            }

            let parse_error = error.parse_error();

            warning_banner = v_flex()
                .gap_2()
                .when_some(parse_error, |this, err| {
                    this.child(banner(
                        ui_text::text!("Failed to load your settings. Some values may be incorrect and changes may be lost."),
                        err,
                        cx,
                    ))
                })
                .into_any_element()
        }

        let mut restricted_banner = gpui::Empty.into_any_element();
        if let SettingsUiFile::Project((worktree_id, _)) = &self.current_file {
            let worktree_id = *worktree_id;
            let is_restricted = all_projects(self.original_window.as_ref(), cx)
                .find(|project| project.read(cx).worktree_for_id(worktree_id, cx).is_some())
                .map(|project| {
                    let worktree_store = project.read(cx).worktree_store();
                    project::trusted_worktrees::TrustedWorktrees::has_restricted_worktrees(
                        &worktree_store,
                        cx,
                    )
                })
                .unwrap_or(false);

            if is_restricted {
                let original_window = self.original_window;
                restricted_banner = Banner::new()
                    .severity(Severity::Warning)
                    .child(
                        v_flex()
                            .my_0p5()
                            .gap_0p5()
                            .child(Label::new(ui_text::text!("Restricted Mode")))
                            .child(
                                Label::new(ui_text::text!(
                                    "This project is in restricted mode. Some project settings may not apply."
                                ))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                            ),
                    )
                    .action_slot(
                        div().pr_2().pb_1().child(
                            Button::new("manage-trust", ui_text::text!("Manage Trust"))
                                .style(ButtonStyle::Tinted(ui::TintColor::Warning))
                                .on_click(cx.listener(move |_this, _, window, cx| {
                                    if let Some(original_window) = original_window {
                                        original_window
                                            .update(cx, |multi_workspace, window, cx| {
                                                multi_workspace
                                                    .workspace()
                                                    .update(cx, |workspace, cx| {
                                                        workspace
                                                            .show_worktree_trust_security_modal(
                                                                true, window, cx,
                                                            );
                                                    });
                                            })
                                            .log_err();
                                    }
                                    // Close the settings window
                                    window.remove_window();
                                })),
                        ),
                    )
                    .into_any_element();
            }
        }

        v_flex()
            .id("settings-ui-page")
            .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                if !this.sub_page_stack.is_empty() {
                    // Keep Tab navigation within the sub-page content. Global
                    // `focus_next` would otherwise wrap past the last control to
                    // the navbar; instead, when focus leaves the content region we
                    // wrap back to the first content tab stop.
                    let content_handle = this.content_focus_handle.focus_handle(cx);
                    window.focus_next(cx);
                    if !content_handle.contains_focused(window, cx) {
                        content_handle.focus(window, cx);
                        window.focus_next(cx);
                    }
                    return;
                }
                for (logical_index, (actual_index, _)) in this.visible_page_items().enumerate() {
                    let handle = this.content_handles[this.current_page_index()][actual_index]
                        .focus_handle(cx);
                    let mut offset = 1; // for page header

                    if let Some((_, next_item)) = this.visible_page_items().nth(logical_index + 1)
                        && matches!(next_item, SettingsPageItem::SectionHeader(_))
                    {
                        offset += 1;
                    }
                    if handle.contains_focused(window, cx) {
                        let next_logical_index = logical_index + offset + 1;
                        this.list_state.scroll_to_reveal_item(next_logical_index);
                        // We need to render the next item to ensure it's focus handle is in the element tree
                        cx.on_next_frame(window, |_, window, cx| {
                            cx.notify();
                            cx.on_next_frame(window, |_, window, cx| {
                                window.focus_next(cx);
                                cx.notify();
                            });
                        });
                        cx.notify();
                        return;
                    }
                }
                window.focus_next(cx);
            }))
            .on_action(cx.listener(|this, _: &menu::SelectPrevious, window, cx| {
                if !this.sub_page_stack.is_empty() {
                    window.focus_prev(cx);
                    return;
                }
                let mut prev_was_header = false;
                for (logical_index, (actual_index, item)) in this.visible_page_items().enumerate() {
                    let is_header = matches!(item, SettingsPageItem::SectionHeader(_));
                    let handle = this.content_handles[this.current_page_index()][actual_index]
                        .focus_handle(cx);
                    let mut offset = 1; // for page header

                    if prev_was_header {
                        offset -= 1;
                    }
                    if handle.contains_focused(window, cx) {
                        let next_logical_index = logical_index + offset - 1;
                        this.list_state.scroll_to_reveal_item(next_logical_index);
                        // We need to render the next item to ensure it's focus handle is in the element tree
                        cx.on_next_frame(window, |_, window, cx| {
                            cx.notify();
                            cx.on_next_frame(window, |_, window, cx| {
                                window.focus_prev(cx);
                                cx.notify();
                            });
                        });
                        cx.notify();
                        return;
                    }
                    prev_was_header = is_header;
                }
                window.focus_prev(cx);
            }))
            .when(current_sub_page.is_none(), |this| {
                this.vertical_scrollbar_for(&self.list_state, window, cx)
            })
            .when_some(current_sub_page, |this, current_sub_page| {
                this.custom_scrollbars(
                    Scrollbars::new(ui::ScrollAxes::Vertical)
                        .tracked_scroll_handle(&current_sub_page.scroll_handle)
                        .id((current_sub_page.link.title.clone(), 42)),
                    window,
                    cx,
                )
            })
            .track_focus(&self.content_focus_handle.focus_handle(cx))
            .pt_8()
            .gap_4()
            .flex_1()
            .min_w_0()
            .w_full()
            .max_w(CONTENT_MAX_WIDTH)
            .bg(cx.theme().colors().editor_background)
            .child(
                v_flex()
                    .px(PAGE_MARGIN)
                    .gap_2()
                    .child(page_header)
                    .child(warning_banner)
                    .child(restricted_banner)
                    .when_some(
                        self.project_settings_save_error
                            .as_ref()
                            .filter(|(file, _)| file == &self.current_file),
                        |header, (_, message)| {
                            header.child(
                                Banner::new()
                                    .severity(Severity::Error)
                                    .child(Label::new(message.clone()).size(LabelSize::Small)),
                            )
                        },
                    ),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .size_full()
                    .tab_group()
                    .tab_index(CONTENT_GROUP_TAB_INDEX)
                    .child(page_content),
            )
    }

    pub(crate) fn open_current_settings_file(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match &self.current_file {
            SettingsUiFile::User => {
                let Some(original_window) = self.original_window else {
                    return;
                };
                original_window
                    .update(cx, |multi_workspace, window, cx| {
                        multi_workspace
                            .workspace()
                            .clone()
                            .update(cx, |workspace, cx| {
                                workspace
                                    .with_local_or_wsl_workspace(
                                        window,
                                        cx,
                                        open_user_settings_in_workspace,
                                    )
                                    .detach();
                            });
                    })
                    .ok();

                window.remove_window();
            }
            SettingsUiFile::Project((worktree_id, path)) => {
                let settings_path = path.join(paths::local_settings_file_relative_path());
                let legacy_path = path.join(paths::legacy_local_settings_file_relative_path());
                let app_state = workspace::AppState::global(cx);

                let Some((workspace_window, worktree, corresponding_workspace)) = app_state
                    .workspace_store
                    .read(cx)
                    .workspaces_with_windows()
                    .filter_map(|(window_handle, weak)| {
                        let workspace = weak.upgrade()?;
                        let window = window_handle.downcast::<MultiWorkspace>()?;
                        Some((window, workspace))
                    })
                    .find_map(|(window, workspace): (_, Entity<Workspace>)| {
                        workspace
                            .read(cx)
                            .project()
                            .read(cx)
                            .worktree_for_id(*worktree_id, cx)
                            .map(|worktree| (window, worktree, workspace))
                    })
                else {
                    log::error!(
                        "No corresponding workspace contains worktree id: {}",
                        worktree_id
                    );

                    return;
                };

                let workspace = corresponding_workspace.downgrade();
                workspace_window
                    .update(cx, |_, window, cx| {
                        window.activate_window();
                        window
                            .spawn(cx, async move |cx| {
                                if let Err(error) = open_project_config(
                                    workspace,
                                    worktree,
                                    settings_path.into(),
                                    legacy_path.into(),
                                    initial_project_settings_content(),
                                    cx,
                                )
                                .await
                                {
                                    cx.update(|window, cx| {
                                        window.prompt(
                                            gpui::PromptLevel::Warning,
                                            &ui_text::text!("Cannot open project settings"),
                                            Some(&error.to_string()),
                                            &[gpui::PromptButton::new(ui_text::text!("OK"))],
                                            cx,
                                        )
                                    })?
                                    .await?;
                                }
                                anyhow::Ok(())
                            })
                            .detach_and_log_err(cx);
                    })
                    .log_err();

                window.remove_window();
            }
            SettingsUiFile::Server(_) => {
                // Server files are not editable
                return;
            }
        };
    }

    fn current_page_index(&self) -> usize {
        if self.navbar_entries.is_empty() {
            return 0;
        }

        self.navbar_entries[self.navbar_entry].page_index
    }

    fn current_page(&self) -> &SettingsPage {
        &self.pages[self.current_page_index()]
    }

    fn is_navbar_entry_selected(&self, ix: usize) -> bool {
        ix == self.navbar_entry
    }

    fn push_sub_page(
        &mut self,
        sub_page_link: SubPageLink,
        section_header: SharedString,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) {
        self.sub_page_stack
            .push(SubPage::new(sub_page_link, section_header));
        self.content_focus_handle.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    /// Push a dynamically-created sub-page with a custom render function.
    /// This is useful for nested sub-pages that aren't defined in the main pages list.
    pub fn push_dynamic_sub_page(
        &mut self,
        title: impl Into<SharedString>,
        section_header: impl Into<SharedString>,
        json_path: Option<&'static str>,
        in_json: bool,
        render: fn(
            &SettingsWindow,
            &ScrollHandle,
            &mut Window,
            &mut Context<SettingsWindow>,
        ) -> AnyElement,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) {
        self.regex_validation_error = None;
        let sub_page_link = SubPageLink {
            title: title.into(),
            r#type: SubPageType::default(),
            description: None,
            search_aliases: &[],
            json_path,
            in_json,
            files: USER,
            render,
        };
        self.push_sub_page(sub_page_link, section_header.into(), window, cx);
    }

    /// Navigate to a sub-page by its json_path.
    /// Returns true if the sub-page was found and pushed, false otherwise.
    pub fn navigate_to_sub_page(
        &mut self,
        json_path: &str,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> bool {
        for page in &self.pages {
            for (item_index, item) in page.items.iter().enumerate() {
                if let SettingsPageItem::SubPageLink(sub_page_link) = item {
                    if sub_page_link.json_path == Some(json_path) {
                        let section_header = page
                            .items
                            .iter()
                            .take(item_index)
                            .rev()
                            .find_map(|item| {
                                item.header_text().map(ui_text::SharedString::new_static)
                            })
                            .unwrap_or_else(|| ui_text::text!("Settings"));

                        self.push_sub_page(sub_page_link.clone(), section_header, window, cx);
                        return true;
                    }
                }
            }
        }
        false
    }

    /// Navigate to a setting by its json_path.
    /// Clears the sub-page stack and scrolls to the setting item.
    /// Returns true if the setting was found, false otherwise.
    pub fn navigate_to_setting(
        &mut self,
        json_path: &str,
        window: &mut Window,
        cx: &mut Context<SettingsWindow>,
    ) -> bool {
        self.sub_page_stack.clear();

        for (page_index, page) in self.pages.iter().enumerate() {
            for (item_index, item) in page.items.iter().enumerate() {
                let item_json_path = match item {
                    SettingsPageItem::SettingItem(setting_item) => setting_item.field.json_path(),
                    SettingsPageItem::DynamicItem(dynamic_item) => {
                        dynamic_item.discriminant.field.json_path()
                    }
                    _ => None,
                };
                if item_json_path == Some(json_path) {
                    if let Some(navbar_entry_index) = self
                        .navbar_entries
                        .iter()
                        .position(|e| e.kind == NavBarEntryKind::Page && e.page_index == page_index)
                    {
                        self.open_and_scroll_to_navbar_entry(
                            navbar_entry_index,
                            None,
                            false,
                            window,
                            cx,
                        );
                        self.scroll_to_content_item(item_index, window, cx);
                        return true;
                    }
                }
            }
        }
        false
    }

    pub(crate) fn pop_sub_page(&mut self, window: &mut Window, cx: &mut Context<SettingsWindow>) {
        self.regex_validation_error = None;
        self.sub_page_stack.pop();
        self.content_focus_handle.focus_handle(cx).focus(window, cx);
        cx.notify();
    }

    fn focus_file_at_index(&mut self, index: usize, window: &mut Window, cx: &mut App) {
        if let Some((_, handle)) = self.files.get(index) {
            handle.focus(window, cx);
        }
    }

    fn focused_file_index(&self, window: &Window, cx: &Context<Self>) -> usize {
        if self.files_focus_handle.contains_focused(window, cx)
            && let Some(index) = self
                .files
                .iter()
                .position(|(_, handle)| handle.is_focused(window))
        {
            return index;
        }
        if let Some(current_file_index) = self
            .files
            .iter()
            .position(|(file, _)| file == &self.current_file)
        {
            return current_file_index;
        }
        0
    }

    fn focus_handle_for_content_element(
        &self,
        actual_item_index: usize,
        cx: &Context<Self>,
    ) -> FocusHandle {
        let page_index = self.current_page_index();
        self.content_handles[page_index][actual_item_index].focus_handle(cx)
    }

    fn focused_nav_entry(&self, window: &Window, cx: &App) -> Option<usize> {
        if !self
            .navbar_focus_handle
            .focus_handle(cx)
            .contains_focused(window, cx)
        {
            return None;
        }
        for (index, entry) in self.navbar_entries.iter().enumerate() {
            if entry.focus_handle.is_focused(window) {
                return Some(index);
            }
        }
        None
    }

    fn root_entry_containing(&self, nav_entry_index: usize) -> usize {
        let mut index = Some(nav_entry_index);
        while let Some(prev_index) = index
            && !self.navbar_entries[prev_index].is_root
        {
            index = prev_index.checked_sub(1);
        }
        return index.expect("No root entry found");
    }
}

impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let ui_font = theme_settings::setup_ui_font(window, cx);

        client_side_decorations(
            v_flex()
                .text_color(cx.theme().colors().text)
                .size_full()
                .children(self.title_bar.clone())
                .child(
                    div()
                        .id("settings-window")
                        .key_context("SettingsWindow")
                        .track_focus(&self.focus_handle)
                        .on_action(cx.listener(|this, _: &OpenCurrentFile, window, cx| {
                            this.open_current_settings_file(window, cx);
                        }))
                        .on_action(|_: &Minimize, window, _cx| {
                            window.minimize_window();
                        })
                        .on_action(cx.listener(|this, _: &search::FocusSearch, window, cx| {
                            this.search_bar.focus_handle(cx).focus(window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &ToggleFocusNav, window, cx| {
                            if this
                                .navbar_focus_handle
                                .focus_handle(cx)
                                .contains_focused(window, cx)
                            {
                                this.open_and_scroll_to_navbar_entry(
                                    this.navbar_entry,
                                    None,
                                    true,
                                    window,
                                    cx,
                                );
                            } else {
                                this.focus_and_scroll_to_nav_entry(this.navbar_entry, window, cx);
                            }
                        }))
                        .on_action(cx.listener(
                            |this, FocusFile(file_index): &FocusFile, window, cx| {
                                this.focus_file_at_index(*file_index as usize, window, cx);
                            },
                        ))
                        .on_action(cx.listener(|this, _: &FocusNextFile, window, cx| {
                            let next_index = usize::min(
                                this.focused_file_index(window, cx) + 1,
                                this.files.len().saturating_sub(1),
                            );
                            this.focus_file_at_index(next_index, window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &FocusPreviousFile, window, cx| {
                            let prev_index = this.focused_file_index(window, cx).saturating_sub(1);
                            this.focus_file_at_index(prev_index, window, cx);
                        }))
                        .on_action(cx.listener(|this, _: &menu::SelectNext, window, cx| {
                            if this
                                .search_bar
                                .focus_handle(cx)
                                .contains_focused(window, cx)
                            {
                                this.focus_and_scroll_to_first_visible_nav_entry(window, cx);
                            } else {
                                window.focus_next(cx);
                            }
                        }))
                        .on_action(|_: &menu::SelectPrevious, window, cx| {
                            window.focus_prev(cx);
                        })
                        .flex()
                        .flex_row()
                        .flex_1()
                        .min_h_0()
                        .font(ui_font)
                        .bg(cx.theme().colors().background)
                        .text_color(cx.theme().colors().text)
                        .when(!cfg!(target_os = "macos"), |this| {
                            this.border_t_1().border_color(cx.theme().colors().border)
                        })
                        .child(self.render_nav(window, cx))
                        .child(self.render_page(window, cx)),
                ),
            window,
            cx,
        )
    }
}

pub(crate) fn all_projects(
    window: Option<&WindowHandle<MultiWorkspace>>,
    cx: &App,
) -> impl Iterator<Item = Entity<Project>> {
    let mut seen_project_ids = std::collections::HashSet::new();
    let app_state = workspace::AppState::global(cx);
    app_state
        .workspace_store
        .read(cx)
        .workspaces()
        .filter_map(|weak| weak.upgrade())
        .map(|workspace: Entity<Workspace>| workspace.read(cx).project().clone())
        .chain(
            window
                .and_then(|handle| handle.read(cx).ok())
                .into_iter()
                .flat_map(|multi_workspace| {
                    multi_workspace
                        .workspaces()
                        .map(|workspace| workspace.read(cx).project().clone())
                        .collect::<Vec<_>>()
                }),
        )
        .filter(move |project| seen_project_ids.insert(project.entity_id()))
}

fn open_user_settings_in_workspace(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let project = workspace.project().clone();

    cx.spawn_in(window, async move |workspace, cx| {
        let (config_dir, settings_file) = project.update(cx, |project, cx| {
            (
                project.try_windows_path_to_wsl(paths::config_dir().as_path(), cx),
                project.try_windows_path_to_wsl(paths::settings_file().as_path(), cx),
            )
        });
        let config_dir = config_dir.await?;
        let settings_file = settings_file.await?;
        project
            .update(cx, |project, cx| {
                project.find_or_create_worktree(&config_dir, false, cx)
            })
            .await
            .ok();
        workspace
            .update_in(cx, |workspace, window, cx| {
                workspace.open_paths(
                    vec![settings_file],
                    OpenOptions {
                        visible: Some(OpenVisible::None),
                        ..Default::default()
                    },
                    None,
                    window,
                    cx,
                )
            })?
            .await;

        workspace.update_in(cx, |_, window, cx| {
            window.activate_window();
            cx.notify();
        })
    })
    .detach();
}

fn update_settings_file(
    file: SettingsUiFile,
    window: &mut Window,
    cx: &mut App,
    update: impl 'static + Send + FnOnce(&mut SettingsContent, &App),
) -> Result<()> {
    match file {
        SettingsUiFile::Project((worktree_id, project_dir)) => {
            let Some(settings_window) = window.root::<SettingsWindow>().flatten() else {
                anyhow::bail!("No settings window found");
            };

            update_project_setting_file(worktree_id, project_dir, update, settings_window, cx)
        }
        SettingsUiFile::User => {
            // todo(settings_ui) error?
            SettingsStore::global(cx).update_settings_file(<dyn fs::Fs>::global(cx), update);
            Ok(())
        }
        SettingsUiFile::Server(_) => unimplemented!(),
    }
}

struct ProjectSettingsUpdateEntry {
    worktree_id: WorktreeId,
    project_dir: Arc<RelPath>,
    settings_window: WeakEntity<SettingsWindow>,
    project: WeakEntity<Project>,
    worktree: WeakEntity<Worktree>,
    update: Box<dyn FnOnce(&mut SettingsContent, &App)>,
}

struct ProjectSettingsUpdateQueue {
    tx: mpsc::UnboundedSender<ProjectSettingsUpdateEntry>,
    _task: Task<()>,
}

impl Global for ProjectSettingsUpdateQueue {}

impl ProjectSettingsUpdateQueue {
    fn new(cx: &mut App) -> Self {
        let (tx, mut rx) = mpsc::unbounded::<ProjectSettingsUpdateEntry>();
        let task = cx.spawn(async move |cx| {
            while let Some(entry) = rx.next().await {
                let settings_window = entry.settings_window.clone();
                let file = SettingsUiFile::Project((entry.worktree_id, entry.project_dir.clone()));
                let error = Self::process_entry(entry, cx).await.err().map(|error| {
                    log::error!("Failed to update project settings: {error:?}");
                    ui_text::text!(
                        "Failed to save project settings. {error}",
                        error = format!("{error:#}")
                    )
                });
                if let Some(settings_window) = settings_window.upgrade() {
                    settings_window.update(cx, |settings_window, cx| {
                        if let Some(error) = error {
                            settings_window.project_settings_save_error = Some((file, error));
                            cx.notify();
                        } else if settings_window
                            .project_settings_save_error
                            .as_ref()
                            .is_some_and(|(failed_file, _)| *failed_file == file)
                        {
                            settings_window.project_settings_save_error = None;
                            cx.notify();
                        }
                    });
                }
            }
        });
        Self { tx, _task: task }
    }

    fn enqueue(cx: &mut App, entry: ProjectSettingsUpdateEntry) -> Result<()> {
        cx.update_global::<Self, _>(|queue, _cx| {
            queue
                .tx
                .unbounded_send(entry)
                .map_err(|_| anyhow::anyhow!("The project settings update queue is closed"))
        })
    }

    async fn process_entry(entry: ProjectSettingsUpdateEntry, cx: &mut AsyncApp) -> Result<()> {
        let ProjectSettingsUpdateEntry {
            worktree_id,
            project_dir,
            settings_window,
            project,
            worktree,
            update,
        } = entry;

        let project_path = ProjectPath {
            worktree_id,
            path: project_dir
                .join(paths::local_settings_file_relative_path())
                .into(),
        };
        let project = project.upgrade().context("Project closed")?;
        let worktree = worktree.upgrade().context("Project folder closed")?;
        let buffer_store = project.read_with(cx, |project, _| project.buffer_store().clone());
        let modified = project_config::inspect(&worktree, &project_path.path, cx).await?;
        let buffer = buffer_store
            .update(cx, |store, cx| store.open_buffer(project_path.clone(), cx))
            .await
            .context("Failed to open .moon/settings.json")?;
        let legacy_text = if modified.is_none() {
            let legacy_path = project_dir.join(paths::legacy_local_settings_file_relative_path());
            project_config::legacy_contents(&project, &worktree, legacy_path.into(), cx).await?
        } else {
            None
        };
        let current_modified = project_config::inspect(&worktree, &project_path.path, cx).await?;
        buffer.update(cx, |buffer, cx| {
            anyhow::ensure!(
                buffer.file().is_some_and(|file| {
                    file.path() == &project_path.path && file.worktree_id(cx) == worktree_id
                }),
                "Project settings file changed location while saving. Please try again."
            );
            anyhow::ensure!(
                buffer.capability().editable(),
                ".moon/settings.json is read-only"
            );
            anyhow::ensure!(
                !buffer.has_conflict() && !buffer.has_unsaved_edits(),
                "Save or resolve edits in .moon/settings.json before changing project settings."
            );
            anyhow::ensure!(
                modified == current_modified && buffer.saved_mtime() == current_modified,
                "Project settings changed on disk. Reopen the file and try again."
            );
            let current_text = if modified.is_none() {
                legacy_text.unwrap_or_default()
            } else {
                buffer.text()
            };
            let new_text = cx
                .global::<SettingsStore>()
                .new_text_for_update(current_text, |settings| update(settings, cx))?;
            buffer.edit([(0..buffer.len(), new_text)], None, cx);
            anyhow::Ok(())
        })?;

        buffer_store
            .update(cx, |store, cx| store.save_buffer(buffer.clone(), cx))
            .await
            .context("Failed to save .moon/settings.json")?;

        if let Some(settings_window) = settings_window.upgrade() {
            settings_window.update(cx, |settings_window, _| {
                settings_window
                    .project_setting_file_buffers
                    .insert(project_path, buffer);
            });
        }

        Ok(())
    }
}

fn update_project_setting_file(
    worktree_id: WorktreeId,
    project_dir: Arc<RelPath>,
    update: impl 'static + FnOnce(&mut SettingsContent, &App),
    settings_window: Entity<SettingsWindow>,
    cx: &mut App,
) -> Result<()> {
    let Some((worktree, project)) =
        all_projects(settings_window.read(cx).original_window.as_ref(), cx).find_map(|project| {
            project
                .read(cx)
                .worktree_for_id(worktree_id, cx)
                .zip(Some(project))
        })
    else {
        anyhow::bail!("Could not find project with worktree id: {}", worktree_id);
    };

    let entry = ProjectSettingsUpdateEntry {
        worktree_id,
        project_dir,
        settings_window: settings_window.downgrade(),
        project: project.downgrade(),
        worktree: worktree.downgrade(),
        update: Box::new(update),
    };

    ProjectSettingsUpdateQueue::enqueue(cx, entry)
}

/// Derives a human-readable label for assistive technology from a setting's
/// JSON path, e.g. `"buffer_font_size"` becomes `"Buffer Font Size"`.
fn get_current_value<'a, T>(
    settings_store: &'a SettingsStore,
    file: &SettingsUiFile,
    field: &'a SettingField<T>,
) -> Option<&'a T> {
    let (_file, value) = settings_store.get_value_from_file(file.to_settings(), field.pick);
    value
}

fn render_text_field<T: From<String> + Into<String> + AsRef<str> + Clone>(
    field: SettingField<T>,
    file: SettingsUiFile,
    metadata: Option<&SettingsFieldMetadata>,
    title: SharedString,
    description: SharedString,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let (_, initial_text) =
        SettingsStore::global(cx).get_value_from_file(file.to_settings(), field.pick);
    let initial_text = if metadata.is_some_and(|metadata| metadata.treat_missing_text_as_empty) {
        Some(
            initial_text
                .map(|text| text.as_ref().to_string())
                .unwrap_or_default(),
        )
    } else {
        initial_text
            .filter(|text| !text.as_ref().is_empty())
            .map(|text| text.as_ref().to_string())
    };

    // The JSON path uniquely identifies the setting this field edits, making
    // it a stable, collision-free element ID within the page.
    SettingsInputField::new(field.json_path.unwrap_or("settings-text-field"))
        .tab_index(0)
        .aria_label(title)
        .when(!description.is_empty(), |editor| {
            editor.aria_description(description)
        })
        .when_some(initial_text, |editor, text| editor.with_initial_text(text))
        .when_some(
            metadata.and_then(|metadata| metadata.placeholder),
            |editor, placeholder| editor.with_placeholder(placeholder),
        )
        .when(
            metadata.is_some_and(|metadata| metadata.display_confirm_button),
            |editor| editor.display_confirm_button(),
        )
        .when(
            metadata.is_some_and(|metadata| metadata.display_clear_button),
            |editor| editor.display_clear_button(),
        )
        .when(
            metadata.is_some_and(|metadata| metadata.confirm_on_focus_out),
            |editor| editor.confirm_on_focus_out(),
        )
        .on_confirm({
            move |new_text, window, cx| {
                update_settings_file(file.clone(), window, cx, move |settings, app| {
                    (field.write)(settings, new_text.map(Into::into), app);
                })
                .log_err(); // todo(settings_ui) don't log err
            }
        })
        .into_any_element()
}

fn render_toggle_button<B: Into<bool> + From<bool> + Copy>(
    field: SettingField<B>,
    file: SettingsUiFile,
    _metadata: Option<&SettingsFieldMetadata>,
    title: SharedString,
    description: SharedString,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let value = get_current_value(&SettingsStore::global(cx), &file, &field)
        .copied()
        .unwrap_or(false.into());

    let toggle_state = if value.into() {
        ToggleState::Selected
    } else {
        ToggleState::Unselected
    };

    Switch::new("toggle_button", toggle_state)
        .tab_index(0_isize)
        .aria_label(title)
        .when(!description.is_empty(), |this| {
            this.aria_description(description)
        })
        .on_click({
            move |state, window, cx| {
                let state = *state == ui::ToggleState::Selected;
                update_settings_file(file.clone(), window, cx, move |settings, app| {
                    (field.write)(settings, Some(state.into()), app);
                })
                .log_err(); // todo(settings_ui) don't log err
            }
        })
        .into_any_element()
}

fn render_activity_bar_icon_size(
    field: SettingField<settings::ActivityBarIconSize>,
    file: SettingsUiFile,
    _metadata: Option<&SettingsFieldMetadata>,
    title: SharedString,
    description: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let ui_font_size = f32::from(ThemeSettings::get_global(cx).ui_font_size(cx));
    let default = settings::ActivityBarIconSize((ui_font_size * 1.25).clamp(12., 48.));
    render_number_field_with_default(field, file, title, description, default, window, cx)
}

fn render_editable_number_field<T: NumberFieldType + Send + Sync>(
    field: SettingField<T>,
    file: SettingsUiFile,
    _metadata: Option<&SettingsFieldMetadata>,
    title: SharedString,
    description: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    render_number_field_with_default(field, file, title, description, T::min_value(), window, cx)
}

fn render_number_field_with_default<T: NumberFieldType + Send + Sync>(
    field: SettingField<T>,
    file: SettingsUiFile,
    title: SharedString,
    description: SharedString,
    default: T,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let (_, value) = SettingsStore::global(cx).get_value_from_file(file.to_settings(), field.pick);
    let value = value.copied().unwrap_or(default);

    let id = field
        .json_path
        .map(|p| format!("numeric_stepper_{}", p))
        .unwrap_or_else(|| "numeric_stepper".to_string());

    NumberField::new(id, value, window, cx)
        .mode(NumberFieldMode::Edit, cx)
        .tab_index(0_isize)
        .aria_label(title)
        .when(!description.is_empty(), |this| {
            this.aria_description(description)
        })
        .on_change({
            move |value, window, cx| {
                let value = *value;
                update_settings_file(file.clone(), window, cx, move |settings, app| {
                    (field.write)(settings, Some(value), app);
                })
                .log_err(); // todo(settings_ui) don't log err
            }
        })
        .into_any_element()
}

fn render_dropdown<T>(
    field: SettingField<T>,
    file: SettingsUiFile,
    metadata: Option<&SettingsFieldMetadata>,
    title: SharedString,
    description: SharedString,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement
where
    T: strum::VariantArray + strum::VariantNames + Copy + PartialEq + Send + Sync + 'static,
{
    let variants = || -> &'static [T] { <T as strum::VariantArray>::VARIANTS };
    let labels = || -> &'static [&'static str] { <T as strum::VariantNames>::VARIANTS };
    let should_do_titlecase = metadata
        .and_then(|metadata| metadata.should_do_titlecase)
        .unwrap_or(true);

    let current_value = get_current_value(&SettingsStore::global(cx), &file, &field)
        .copied()
        .unwrap_or(variants()[0]);

    let labels = labels()
        .iter()
        .map(|label| setting_value_label(label, should_do_titlecase))
        .collect::<Rc<[_]>>();

    EnumVariantDropdown::new("dropdown", current_value, variants(), labels, {
        move |value, window, cx| {
            if value == current_value {
                return;
            }
            update_settings_file(file.clone(), window, cx, move |settings, app| {
                (field.write)(settings, Some(value), app);
            })
            .log_err(); // todo(settings_ui) don't log err
        }
    })
    .aria_label(title)
    .when(!description.is_empty(), |this| {
        this.aria_description(description)
    })
    .tab_index(0)
    .into_any_element()
}

fn render_session_mode(
    field: SettingField<agent_chat_settings_content::AgentSessionMode>,
    file: SettingsUiFile,
    _metadata: Option<&SettingsFieldMetadata>,
    title: SharedString,
    description: SharedString,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    use agent_chat_settings_content::AgentSessionMode::{Agent, Ask, Edit};
    let selected = match get_current_value(&SettingsStore::global(cx), &file, &field) {
        Some(Ask) => 0,
        Some(Edit) | None => 1,
        Some(Agent) => 2,
    };
    let labels = ["Ask", "Edit", "Agent"]
        .into_iter()
        .map(SharedString::from)
        .collect();
    EnumVariantDropdown::new_indexed("dropdown", selected, labels, move |index, window, cx| {
        if index == selected {
            return;
        }
        let Some(mode) = [Ask, Edit, Agent].get(index).cloned() else {
            return;
        };
        update_settings_file(file.clone(), window, cx, move |settings, app| {
            (field.write)(settings, Some(mode.clone()), app);
        })
        .log_err();
    })
    .aria_label(title)
    .aria_description(description)
    .tab_index(0)
    .into_any_element()
}

/// A dropdown of the permission defaults the agent whose setting this is offers.
fn render_agent_permission_dropdown(
    field: SettingField<agent_chat_settings_content::AgentPermissionDefault>,
    file: SettingsUiFile,
    _metadata: Option<&SettingsFieldMetadata>,
    title: SharedString,
    description: SharedString,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    use agent_chat_settings_content::AgentPermissionDefault;
    let choices: &'static [AgentPermissionDefault] = field
        .json_path
        .and_then(agent_settings::permission_choices)
        .unwrap_or(<AgentPermissionDefault as strum::VariantArray>::VARIANTS);
    let current_value = get_current_value(&SettingsStore::global(cx), &file, &field)
        .copied()
        .unwrap_or_default();
    let selected_index = choices
        .iter()
        .position(|choice| *choice == current_value)
        .or_else(|| {
            choices
                .iter()
                .position(|choice| *choice == AgentPermissionDefault::default())
        })
        .unwrap_or(0);
    let labels = choices
        .iter()
        .map(|choice| setting_value_label(<&'static str>::from(choice), false))
        .collect::<Rc<[_]>>();
    EnumVariantDropdown::new_indexed("dropdown", selected_index, labels, {
        move |index, window, cx| {
            let Some(value) = choices.get(index).copied() else {
                return;
            };
            if value == current_value {
                return;
            }
            update_settings_file(file.clone(), window, cx, move |settings, app| {
                (field.write)(settings, Some(value), app);
            })
            .log_err();
        }
    })
    .aria_label(title)
    .when(!description.is_empty(), |this| {
        this.aria_description(description)
    })
    .tab_index(0)
    .into_any_element()
}

/// A dropdown of "Automatic" and the agents that declare their settings.
fn render_agent_dropdown(
    field: SettingField<agent_chat_settings_content::AgentChatAgentKey>,
    file: SettingsUiFile,
    _metadata: Option<&SettingsFieldMetadata>,
    title: SharedString,
    description: SharedString,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    use agent_chat_settings_content::AgentChatAgentKey;
    let agents = agent_settings::agent_keys_and_names();
    let current_agent = get_current_value(&SettingsStore::global(cx), &file, &field)
        .and_then(AgentChatAgentKey::agent)
        .map(str::to_string);
    let selected_index = current_agent
        .as_deref()
        .and_then(|current| agents.iter().position(|(key, _)| *key == current))
        .map_or(0, |index| index + 1);
    let labels = std::iter::once(setting_value_label("Automatic", false))
        .chain(
            agents
                .iter()
                .map(|(_, name)| SharedString::new_static(name)),
        )
        .collect::<Rc<[_]>>();
    EnumVariantDropdown::new_indexed("dropdown", selected_index, labels, {
        move |index, window, cx| {
            if index == selected_index {
                return;
            }
            let key = match index.checked_sub(1) {
                None => AgentChatAgentKey::AUTOMATIC,
                Some(agent) => match agents.get(agent) {
                    Some((key, _)) => *key,
                    None => return,
                },
            };
            let value = AgentChatAgentKey(key.to_string());
            update_settings_file(file.clone(), window, cx, move |settings, app| {
                (field.write)(settings, Some(value), app);
            })
            .log_err();
        }
    })
    .aria_label(title)
    .when(!description.is_empty(), |this| {
        this.aria_description(description)
    })
    .tab_index(0)
    .into_any_element()
}

fn render_picker_trigger_button(id: SharedString, label: SharedString) -> Button {
    Button::new(id, label)
        .aria_role(Role::ComboBox)
        .tab_index(0_isize)
        .style(ButtonStyle::Outlined)
        .size(ButtonSize::Medium)
        .end_icon(
            Icon::new(IconName::ChevronUpDown)
                .size(IconSize::Small)
                .color(Color::Muted),
        )
}

/// Wires the Expand/Collapse accessibility actions on a picker trigger button to
/// the popover handle, so assistive technology can open and close the picker
/// (used by UIA on Windows and AX on macOS; Linux/AT-SPI uses the click action).
fn wire_picker_trigger_a11y<M: gpui::ManagedView>(
    button: Button,
    handle: ui::PopoverMenuHandle<M>,
) -> Button {
    let show_handle = handle.clone();
    let hide_handle = handle;
    button
        .on_a11y_action(gpui::accesskit::Action::Expand, move |_, window, cx| {
            show_handle.show(window, cx);
        })
        .on_a11y_action(gpui::accesskit::Action::Collapse, move |_, _window, cx| {
            hide_handle.hide(cx);
        })
}

fn render_font_picker(
    field: SettingField<settings::FontFamilyName>,
    file: SettingsUiFile,
    _metadata: Option<&SettingsFieldMetadata>,
    title: SharedString,
    description: SharedString,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let current_value = SettingsStore::global(cx)
        .get_value_from_file(file.to_settings(), field.pick)
        .1
        .cloned()
        .map_or_else(|| SharedString::default(), |value| value.into_gpui());

    let handle = ui::PopoverMenuHandle::default();
    PopoverMenu::new("font-picker")
        .trigger(wire_picker_trigger_a11y(
            render_picker_trigger_button(
                "font_family_picker_trigger".into(),
                current_value.clone(),
            )
            .aria_label(title)
            .when(!description.is_empty(), |this| {
                this.aria_description(description)
            }),
            handle.clone(),
        ))
        .menu(move |window, cx| {
            let file = file.clone();
            let current_value = current_value.clone();

            Some(cx.new(move |cx| {
                font_picker(
                    current_value,
                    move |font_name, window, cx| {
                        update_settings_file(file.clone(), window, cx, move |settings, app| {
                            (field.write)(settings, Some(font_name.to_string().into()), app);
                        })
                        .log_err(); // todo(settings_ui) don't log err
                    },
                    window,
                    cx,
                )
            }))
        })
        .anchor(gpui::Anchor::TopLeft)
        .offset(gpui::Point {
            x: px(0.0),
            y: px(2.0),
        })
        .with_handle(handle)
        .into_any_element()
}

fn render_theme_picker(
    field: SettingField<settings::ThemeName>,
    file: SettingsUiFile,
    _metadata: Option<&SettingsFieldMetadata>,
    title: SharedString,
    description: SharedString,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let (_, value) = SettingsStore::global(cx).get_value_from_file(file.to_settings(), field.pick);
    let current_value = value
        .cloned()
        .map(|theme_name| theme_name.0.into())
        .unwrap_or_else(|| cx.theme().name.clone());

    let handle = ui::PopoverMenuHandle::default();
    PopoverMenu::new("theme-picker")
        .trigger(wire_picker_trigger_a11y(
            render_picker_trigger_button("theme_picker_trigger".into(), current_value.clone())
                .aria_label(title)
                .when(!description.is_empty(), |this| {
                    this.aria_description(description)
                }),
            handle.clone(),
        ))
        .menu(move |window, cx| {
            Some(cx.new(|cx| {
                let file = file.clone();
                let current_value = current_value.clone();
                theme_picker(
                    current_value,
                    move |theme_name, window, cx| {
                        update_settings_file(file.clone(), window, cx, move |settings, app| {
                            (field.write)(
                                settings,
                                Some(settings::ThemeName(theme_name.into())),
                                app,
                            );
                        })
                        .log_err(); // todo(settings_ui) don't log err
                    },
                    window,
                    cx,
                )
            }))
        })
        .anchor(gpui::Anchor::TopLeft)
        .offset(gpui::Point {
            x: px(0.0),
            y: px(2.0),
        })
        .with_handle(handle)
        .into_any_element()
}

fn render_icon_theme_picker(
    field: SettingField<settings::IconThemeName>,
    file: SettingsUiFile,
    _metadata: Option<&SettingsFieldMetadata>,
    title: SharedString,
    description: SharedString,
    _window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let (_, value) = SettingsStore::global(cx).get_value_from_file(file.to_settings(), field.pick);
    let current_value = value
        .cloned()
        .map(|theme_name| theme_name.0.into())
        .unwrap_or_else(|| cx.theme().name.clone());

    let handle = ui::PopoverMenuHandle::default();
    PopoverMenu::new("icon-theme-picker")
        .trigger(wire_picker_trigger_a11y(
            render_picker_trigger_button("icon_theme_picker_trigger".into(), current_value.clone())
                .aria_label(title)
                .when(!description.is_empty(), |this| {
                    this.aria_description(description)
                }),
            handle.clone(),
        ))
        .menu(move |window, cx| {
            Some(cx.new(|cx| {
                let file = file.clone();
                let current_value = current_value.clone();
                icon_theme_picker(
                    current_value,
                    move |theme_name, window, cx| {
                        update_settings_file(file.clone(), window, cx, move |settings, app| {
                            (field.write)(
                                settings,
                                Some(settings::IconThemeName(theme_name.into())),
                                app,
                            );
                        })
                        .log_err(); // todo(settings_ui) don't log err
                    },
                    window,
                    cx,
                )
            }))
        })
        .anchor(gpui::Anchor::TopLeft)
        .offset(gpui::Point {
            x: px(0.0),
            y: px(2.0),
        })
        .with_handle(handle)
        .into_any_element()
}

#[cfg(test)]
pub mod test {

    use super::*;

    impl SettingsWindow {
        fn navbar_entry(&self) -> usize {
            self.navbar_entry
        }

        #[cfg(any(test, feature = "test-support"))]
        pub fn test(window: &mut Window, cx: &mut Context<Self>) -> Self {
            let search_bar = cx.new(|cx| Editor::single_line(window, cx));
            let dummy_page = SettingsPage {
                title: "Test",
                items: Box::new([]),
            };
            Self {
                title_bar: None,
                original_window: None,
                worktree_root_dirs: HashMap::default(),
                allowlist: Default::default(),
                files: Vec::default(),
                current_file: SettingsUiFile::User,
                project_setting_file_buffers: HashMap::default(),
                project_settings_save_error: None,
                pages: vec![dummy_page],
                search_bar,
                navbar_entry: 0,
                navbar_entries: Vec::default(),
                use_grouped_moon_nav: false,
                navbar_scroll_handle: UniformListScrollHandle::default(),
                navbar_focus_subscriptions: Vec::default(),
                filter_table: Vec::default(),
                pages_with_feature_off: Vec::new(),
                has_query: false,
                content_handles: Vec::default(),
                search_task: None,
                sub_page_stack: Vec::default(),
                opening_link: false,
                focus_handle: cx.focus_handle(),
                navbar_focus_handle: NonFocusableHandle::new(
                    NAVBAR_CONTAINER_TAB_INDEX,
                    false,
                    window,
                    cx,
                ),
                content_focus_handle: NonFocusableHandle::new(
                    CONTENT_CONTAINER_TAB_INDEX,
                    false,
                    window,
                    cx,
                ),
                files_focus_handle: cx.focus_handle(),
                search_index: None,
                list_state: ListState::new(0, gpui::ListAlignment::Top, px(0.0)),
                regex_validation_error: None,
                last_copied_link_path: None,
            }
        }
    }

    impl PartialEq for NavBarEntry {
        fn eq(&self, other: &Self) -> bool {
            self.title == other.title
                && self.kind == other.kind
                && self.is_root == other.is_root
                && self.expanded == other.expanded
                && self.is_more_setting == other.is_more_setting
                && self.page_index == other.page_index
                && self.item_index == other.item_index
            // ignoring focus_handle
        }
    }

    pub fn register_settings(cx: &mut App) {
        settings::init(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        menu::init();
    }

    fn parse(input: &'static str, window: &mut Window, cx: &mut App) -> SettingsWindow {
        struct PageBuilder {
            title: &'static str,
            items: Vec<SettingsPageItem>,
        }
        let mut page_builders: Vec<PageBuilder> = Vec::new();
        let mut expanded_pages = Vec::new();
        let mut selected_idx = None;
        let mut index = 0;
        let mut in_expanded_section = false;

        for mut line in input
            .lines()
            .map(|line| line.trim())
            .filter(|line| !line.is_empty())
        {
            if let Some(pre) = line.strip_suffix('*') {
                assert!(selected_idx.is_none(), "Only one selected entry allowed");
                selected_idx = Some(index);
                line = pre;
            }
            let (kind, title) = line.split_once(" ").unwrap();
            assert_eq!(kind.len(), 1);
            let kind = kind.chars().next().unwrap();
            if kind == 'v' {
                let page_idx = page_builders.len();
                expanded_pages.push(page_idx);
                page_builders.push(PageBuilder {
                    title,
                    items: vec![],
                });
                index += 1;
                in_expanded_section = true;
            } else if kind == '>' {
                page_builders.push(PageBuilder {
                    title,
                    items: vec![],
                });
                index += 1;
                in_expanded_section = false;
            } else if kind == '-' {
                page_builders
                    .last_mut()
                    .unwrap()
                    .items
                    .push(SettingsPageItem::SectionHeader(title));
                if selected_idx == Some(index) && !in_expanded_section {
                    panic!("Items in unexpanded sections cannot be selected");
                }
                index += 1;
            } else {
                panic!(
                    "Entries must start with one of 'v', '>', or '-'\n line: {}",
                    line
                );
            }
        }

        let pages: Vec<SettingsPage> = page_builders
            .into_iter()
            .map(|builder| SettingsPage {
                title: builder.title,
                items: builder.items.into_boxed_slice(),
            })
            .collect();

        let mut settings_window = SettingsWindow {
            title_bar: None,
            original_window: None,
            worktree_root_dirs: HashMap::default(),
            allowlist: Default::default(),
            files: Vec::default(),
            current_file: crate::SettingsUiFile::User,
            project_setting_file_buffers: HashMap::default(),
            project_settings_save_error: None,
            pages,
            search_bar: cx.new(|cx| Editor::single_line(window, cx)),
            navbar_entry: selected_idx.expect("Must have a selected navbar entry"),
            navbar_entries: Vec::default(),
            use_grouped_moon_nav: false,
            navbar_scroll_handle: UniformListScrollHandle::default(),
            navbar_focus_subscriptions: vec![],
            filter_table: vec![],
            pages_with_feature_off: Vec::new(),
            sub_page_stack: vec![],
            opening_link: false,
            has_query: false,
            content_handles: vec![],
            search_task: None,
            focus_handle: cx.focus_handle(),
            navbar_focus_handle: NonFocusableHandle::new(
                NAVBAR_CONTAINER_TAB_INDEX,
                false,
                window,
                cx,
            ),
            content_focus_handle: NonFocusableHandle::new(
                CONTENT_CONTAINER_TAB_INDEX,
                false,
                window,
                cx,
            ),
            files_focus_handle: cx.focus_handle(),
            search_index: None,
            list_state: ListState::new(0, gpui::ListAlignment::Top, px(0.0)),
            regex_validation_error: None,
            last_copied_link_path: None,
        };

        settings_window.build_filter_table();
        settings_window.build_navbar(cx);
        for expanded_page_index in expanded_pages {
            for entry in &mut settings_window.navbar_entries {
                if entry.page_index == expanded_page_index && entry.is_root {
                    entry.expanded = true;
                }
            }
        }
        settings_window
    }

    #[track_caller]
    fn check_navbar_toggle(
        before: &'static str,
        toggle_page: &'static str,
        after: &'static str,
        window: &mut Window,
        cx: &mut App,
    ) {
        let mut settings_window = parse(before, window, cx);
        let toggle_page_idx = settings_window
            .pages
            .iter()
            .position(|page| page.title == toggle_page)
            .expect("page not found");
        let toggle_idx = settings_window
            .navbar_entries
            .iter()
            .position(|entry| entry.page_index == toggle_page_idx)
            .expect("page not found");
        settings_window.toggle_navbar_entry(toggle_idx);

        let expected_settings_window = parse(after, window, cx);

        pretty_assertions::assert_eq!(
            settings_window
                .visible_navbar_entries()
                .map(|(_, entry)| entry)
                .collect::<Vec<_>>(),
            expected_settings_window
                .visible_navbar_entries()
                .map(|(_, entry)| entry)
                .collect::<Vec<_>>(),
        );
        pretty_assertions::assert_eq!(
            settings_window.navbar_entries[settings_window.navbar_entry()],
            expected_settings_window.navbar_entries[expected_settings_window.navbar_entry()],
        );
    }

    macro_rules! check_navbar_toggle {
        ($name:ident, before: $before:expr, toggle_page: $toggle_page:expr, after: $after:expr) => {
            #[gpui::test]
            fn $name(cx: &mut gpui::TestAppContext) {
                let window = cx.add_empty_window();
                window.update(|window, cx| {
                    register_settings(cx);
                    check_navbar_toggle($before, $toggle_page, $after, window, cx);
                });
            }
        };
    }

    check_navbar_toggle!(
        navbar_basic_open,
        before: r"
        v General
        - General
        - Privacy*
        v Project
        - Project Settings
        ",
        toggle_page: "General",
        after: r"
        > General*
        v Project
        - Project Settings
        "
    );

    check_navbar_toggle!(
        navbar_basic_close,
        before: r"
        > General*
        - General
        - Privacy
        v Project
        - Project Settings
        ",
        toggle_page: "General",
        after: r"
        v General*
        - General
        - Privacy
        v Project
        - Project Settings
        "
    );

    check_navbar_toggle!(
        navbar_basic_second_root_entry_close,
        before: r"
        > General
        - General
        - Privacy
        v Project
        - Project Settings*
        ",
        toggle_page: "Project",
        after: r"
        > General
        > Project*
        "
    );

    check_navbar_toggle!(
        navbar_toggle_subroot,
        before: r"
        v General Page
        - General
        - Privacy
        v Project
        - Worktree Settings Content*
        v AI
        - General
        > Appearance & Behavior
        ",
        toggle_page: "Project",
        after: r"
        v General Page
        - General
        - Privacy
        > Project*
        v AI
        - General
        > Appearance & Behavior
        "
    );

    check_navbar_toggle!(
        navbar_toggle_close_propagates_selected_index,
        before: r"
        v General Page
        - General
        - Privacy
        v Project
        - Worktree Settings Content
        v AI
        - General*
        > Appearance & Behavior
        ",
        toggle_page: "General Page",
        after: r"
        > General Page*
        v Project
        - Worktree Settings Content
        v AI
        - General
        > Appearance & Behavior
        "
    );

    check_navbar_toggle!(
        navbar_toggle_expand_propagates_selected_index,
        before: r"
        > General Page
        - General
        - Privacy
        v Project
        - Worktree Settings Content
        v AI
        - General*
        > Appearance & Behavior
        ",
        toggle_page: "General Page",
        after: r"
        v General Page*
        - General
        - Privacy
        v Project
        - Worktree Settings Content
        v AI
        - General
        > Appearance & Behavior
        "
    );

    #[gpui::test]
    fn navbar_double_click_toggle(cx: &mut gpui::TestAppContext) {
        let (settings_window, cx) = cx.add_window_view(|window, cx| {
            register_settings(cx);
            let mut settings_window = parse(
                r"
                > General*
                - General
                - Privacy
                v Project
                - Project Settings
                ",
                window,
                cx,
            );
            settings_window.build_content_handles(window, cx);
            settings_window
        });

        settings_window.update_in(cx, |settings_window, window, cx| {
            let general_idx = settings_window
                .navbar_entries
                .iter()
                .position(|entry| entry.title == "General" && entry.is_root)
                .expect("General root entry should exist");
            let privacy_idx = settings_window
                .navbar_entries
                .iter()
                .position(|entry| entry.title == "Privacy" && !entry.is_root)
                .expect("Privacy nested entry should exist");

            let click_event = |click_count| {
                gpui::ClickEvent::Mouse(gpui::MouseClickEvent {
                    down: gpui::MouseDownEvent {
                        button: gpui::MouseButton::Left,
                        click_count,
                        ..Default::default()
                    },
                    up: gpui::MouseUpEvent {
                        button: gpui::MouseButton::Left,
                        click_count,
                        ..Default::default()
                    },
                })
            };

            assert!(
                !settings_window.toggle_navbar_entry_on_double_click(
                    general_idx,
                    &click_event(1),
                    window,
                    cx,
                ),
                "single-clicks should use the normal navigation path"
            );
            assert!(!settings_window.navbar_entries[general_idx].expanded);

            assert!(settings_window.toggle_navbar_entry_on_double_click(
                general_idx,
                &click_event(2),
                window,
                cx,
            ));
            assert!(settings_window.navbar_entries[general_idx].expanded);

            assert!(
                !settings_window.toggle_navbar_entry_on_double_click(
                    general_idx,
                    &click_event(3),
                    window,
                    cx,
                ),
                "triple-clicks should not toggle the entry again"
            );
            assert!(settings_window.navbar_entries[general_idx].expanded);

            assert!(!settings_window.toggle_navbar_entry_on_double_click(
                privacy_idx,
                &click_event(2),
                window,
                cx,
            ));
        });
    }

    #[gpui::test]
    fn moon_grouped_navbar_shows_six_primary_items_and_collapses_more_settings(
        cx: &mut gpui::TestAppContext,
    ) {
        let (settings_window, cx) = cx.add_window_view(|window, cx| {
            register_settings(cx);
            AppState::set_global(AppState::test(cx), cx);
            SettingsWindow::new(None, window, cx)
        });

        settings_window.update_in(cx, |settings_window, window, cx| {
            let visible_titles: Vec<&'static str> = settings_window
                .visible_navbar_entries()
                .map(|(_, entry)| entry.title)
                .collect();
            assert_eq!(
                visible_titles,
                vec![
                    "General",
                    "Editor",
                    "Agents",
                    "Extensions and features",
                    "Keymap",
                    "Theme",
                    "More settings",
                ]
            );

            let more_group_idx = settings_window
                .more_settings_group_index()
                .expect("More settings group should exist");
            let selected_before = settings_window.navbar_entry;
            settings_window.toggle_navbar_entry(more_group_idx);
            assert_eq!(
                settings_window.navbar_entry, selected_before,
                "Toggling More settings group should not alter the active settings page"
            );

            let expanded_titles: Vec<&'static str> = settings_window
                .visible_navbar_entries()
                .map(|(_, entry)| entry.title)
                .collect();
            for expected_more in [
                "Languages & Tools",
                "Search & Files",
                "Window & Layout",
                "Panels",
                "Debugger",
                "Terminal",
                "Version Control",
                "Network",
                "Developer",
            ] {
                assert!(
                    expanded_titles.contains(&expected_more),
                    "Expected {expected_more} in expanded navbar: {expanded_titles:?}"
                );
            }

            // Collapse More settings again, then open Terminal directly via page-matching.
            settings_window.toggle_navbar_entry(more_group_idx);
            assert!(!settings_window.navbar_entries[more_group_idx].expanded);

            let terminal_idx = settings_window
                .navbar_entries
                .iter()
                .position(|entry| {
                    entry.kind == NavBarEntryKind::Page
                        && matches_page_title(
                            settings_window.pages[entry.page_index].title,
                            "Terminal",
                        )
                })
                .expect("Terminal page entry should exist");
            settings_window.open_and_scroll_to_navbar_entry(terminal_idx, None, false, window, cx);
            assert!(
                settings_window.navbar_entries[more_group_idx].expanded,
                "Opening a More settings page should auto-expand More settings"
            );
            assert_eq!(settings_window.current_page().title, "Terminal");

            assert!(matches_page_title("Agent Chat", "Agent Chat"));
            assert!(matches_page_title("Agent Chat", "Agents"));
            assert!(matches_page_title("Appearance", "Appearance"));
            assert!(matches_page_title("Appearance", "Theme"));

            // Search mode exposes matching pages across all settings and hides the Extensions action row.
            settings_window.navbar_entries[more_group_idx].expanded = false;
            settings_window.has_query = true;
            let search_titles: Vec<&'static str> = settings_window
                .visible_navbar_entries()
                .map(|(_, entry)| entry.title)
                .collect();
            assert!(!search_titles.contains(&"Extensions and features"));
            assert!(search_titles.contains(&"More settings"));
            assert!(search_titles.contains(&"Terminal"));
        });
    }

    #[gpui::test]
    async fn test_settings_window_shows_worktrees_from_multiple_workspaces(
        cx: &mut gpui::TestAppContext,
    ) {
        use project::Project;
        use serde_json::json;

        cx.update(|cx| {
            register_settings(cx);
        });

        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            AppState::set_global(app_state.clone(), cx);
            app_state
        });

        let fake_fs = app_state.fs.as_fake();

        fake_fs
            .insert_tree(
                "/workspace1",
                json!({
                    "worktree_a": {
                        "file1.rs": "fn main() {}"
                    },
                    "worktree_b": {
                        "file2.rs": "fn test() {}"
                    }
                }),
            )
            .await;

        fake_fs
            .insert_tree(
                "/workspace2",
                json!({
                    "worktree_c": {
                        "file3.rs": "fn foo() {}"
                    }
                }),
            )
            .await;

        let project1 = cx.update(|cx| {
            Project::local(
                app_state.client.clone(),
                app_state.node_runtime.clone(),
                app_state.user_store.clone(),
                app_state.languages.clone(),
                app_state.fs.clone(),
                None,
                project::LocalProjectFlags::default(),
                cx,
            )
        });

        project1
            .update(cx, |project, cx| {
                project.find_or_create_worktree("/workspace1/worktree_a", true, cx)
            })
            .await
            .expect("Failed to create worktree_a");
        project1
            .update(cx, |project, cx| {
                project.find_or_create_worktree("/workspace1/worktree_b", true, cx)
            })
            .await
            .expect("Failed to create worktree_b");

        let project2 = cx.update(|cx| {
            Project::local(
                app_state.client.clone(),
                app_state.node_runtime.clone(),
                app_state.user_store.clone(),
                app_state.languages.clone(),
                app_state.fs.clone(),
                None,
                project::LocalProjectFlags::default(),
                cx,
            )
        });

        project2
            .update(cx, |project, cx| {
                project.find_or_create_worktree("/workspace2/worktree_c", true, cx)
            })
            .await
            .expect("Failed to create worktree_c");

        let (_multi_workspace1, cx) = cx.add_window_view(|window, cx| {
            let workspace = cx.new(|cx| {
                Workspace::new(
                    Default::default(),
                    project1.clone(),
                    app_state.clone(),
                    window,
                    cx,
                )
            });
            MultiWorkspace::new(workspace, window, cx)
        });

        let (_multi_workspace2, cx) = cx.add_window_view(|window, cx| {
            let workspace = cx.new(|cx| {
                Workspace::new(
                    Default::default(),
                    project2.clone(),
                    app_state.clone(),
                    window,
                    cx,
                )
            });
            MultiWorkspace::new(workspace, window, cx)
        });

        let workspace2_handle = cx.window_handle().downcast::<MultiWorkspace>().unwrap();

        cx.run_until_parked();

        let (settings_window, cx) = cx
            .add_window_view(|window, cx| SettingsWindow::new(Some(workspace2_handle), window, cx));

        cx.run_until_parked();

        settings_window.read_with(cx, |settings_window, cx| {
            assert_eq!(
                settings_window.allowlist_roots(cx),
                [std::path::PathBuf::from("/workspace2/worktree_c")]
            );
            let worktree_names: Vec<_> = settings_window
                .worktree_root_dirs
                .values()
                .cloned()
                .collect();

            assert!(
                worktree_names.iter().any(|name| name == "worktree_a"),
                "Should contain worktree_a from workspace1, but found: {:?}",
                worktree_names
            );
            assert!(
                worktree_names.iter().any(|name| name == "worktree_b"),
                "Should contain worktree_b from workspace1, but found: {:?}",
                worktree_names
            );
            assert!(
                worktree_names.iter().any(|name| name == "worktree_c"),
                "Should contain worktree_c from workspace2, but found: {:?}",
                worktree_names
            );

            assert_eq!(
                worktree_names.len(),
                3,
                "Should have exactly 3 worktrees from both workspaces, but found: {:?}",
                worktree_names
            );

            let project_files: Vec<_> = settings_window
                .files
                .iter()
                .filter_map(|(f, _)| match f {
                    SettingsUiFile::Project((worktree_id, _)) => Some(*worktree_id),
                    _ => None,
                })
                .collect();

            let unique_project_files: std::collections::HashSet<_> = project_files.iter().collect();
            assert_eq!(
                project_files.len(),
                unique_project_files.len(),
                "Should have no duplicate project files, but found duplicates. All files: {:?}",
                project_files
            );
        });
    }

    #[gpui::test]
    async fn test_settings_window_updates_when_new_workspace_created(
        cx: &mut gpui::TestAppContext,
    ) {
        use project::Project;
        use serde_json::json;

        cx.update(|cx| {
            register_settings(cx);
        });

        let app_state = cx.update(|cx| {
            let app_state = AppState::test(cx);
            AppState::set_global(app_state.clone(), cx);
            app_state
        });

        let fake_fs = app_state.fs.as_fake();

        fake_fs
            .insert_tree(
                "/workspace1",
                json!({
                    "worktree_a": {
                        "file1.rs": "fn main() {}"
                    }
                }),
            )
            .await;

        fake_fs
            .insert_tree(
                "/workspace2",
                json!({
                    "worktree_b": {
                        "file2.rs": "fn test() {}"
                    }
                }),
            )
            .await;

        let project1 = cx.update(|cx| {
            Project::local(
                app_state.client.clone(),
                app_state.node_runtime.clone(),
                app_state.user_store.clone(),
                app_state.languages.clone(),
                app_state.fs.clone(),
                None,
                project::LocalProjectFlags::default(),
                cx,
            )
        });

        project1
            .update(cx, |project, cx| {
                project.find_or_create_worktree("/workspace1/worktree_a", true, cx)
            })
            .await
            .expect("Failed to create worktree_a");

        let (_multi_workspace1, cx) = cx.add_window_view(|window, cx| {
            let workspace = cx.new(|cx| {
                Workspace::new(
                    Default::default(),
                    project1.clone(),
                    app_state.clone(),
                    window,
                    cx,
                )
            });
            MultiWorkspace::new(workspace, window, cx)
        });

        let workspace1_handle = cx.window_handle().downcast::<MultiWorkspace>().unwrap();

        cx.run_until_parked();

        let (settings_window, cx) = cx
            .add_window_view(|window, cx| SettingsWindow::new(Some(workspace1_handle), window, cx));

        cx.run_until_parked();

        settings_window.read_with(cx, |settings_window, _| {
            assert_eq!(
                settings_window.worktree_root_dirs.len(),
                1,
                "Should have 1 worktree initially"
            );
        });

        let project2 = cx.update(|_, cx| {
            Project::local(
                app_state.client.clone(),
                app_state.node_runtime.clone(),
                app_state.user_store.clone(),
                app_state.languages.clone(),
                app_state.fs.clone(),
                None,
                project::LocalProjectFlags::default(),
                cx,
            )
        });

        project2
            .update(&mut cx.cx, |project, cx| {
                project.find_or_create_worktree("/workspace2/worktree_b", true, cx)
            })
            .await
            .expect("Failed to create worktree_b");

        let (_multi_workspace2, cx) = cx.add_window_view(|window, cx| {
            let workspace = cx.new(|cx| {
                Workspace::new(
                    Default::default(),
                    project2.clone(),
                    app_state.clone(),
                    window,
                    cx,
                )
            });
            MultiWorkspace::new(workspace, window, cx)
        });

        cx.run_until_parked();

        settings_window.read_with(cx, |settings_window, _| {
            let worktree_names: Vec<_> = settings_window
                .worktree_root_dirs
                .values()
                .cloned()
                .collect();

            assert!(
                worktree_names.iter().any(|name| name == "worktree_a"),
                "Should contain worktree_a, but found: {:?}",
                worktree_names
            );
            assert!(
                worktree_names.iter().any(|name| name == "worktree_b"),
                "Should contain worktree_b from newly created workspace, but found: {:?}",
                worktree_names
            );

            assert_eq!(
                worktree_names.len(),
                2,
                "Should have 2 worktrees after new workspace created, but found: {:?}",
                worktree_names
            );

            let project_files: Vec<_> = settings_window
                .files
                .iter()
                .filter_map(|(f, _)| match f {
                    SettingsUiFile::Project((worktree_id, _)) => Some(*worktree_id),
                    _ => None,
                })
                .collect();

            let unique_project_files: std::collections::HashSet<_> = project_files.iter().collect();
            assert_eq!(
                project_files.len(),
                unique_project_files.len(),
                "Should have no duplicate project files, but found duplicates. All files: {:?}",
                project_files
            );
        });
    }
}

#[cfg(test)]
mod project_settings_update_tests {
    use super::*;
    use fs::{FakeFs, Fs as _};
    use gpui::TestAppContext;
    use project::Project;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct TestSetup {
        fs: Arc<FakeFs>,
        project: Entity<Project>,
        worktree_id: WorktreeId,
        worktree: WeakEntity<Worktree>,
        project_dir: Arc<RelPath>,
        project_path: ProjectPath,
    }

    async fn init_test(cx: &mut TestAppContext, tree: serde_json::Value) -> TestSetup {
        cx.update(|cx| {
            let store = settings::SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            editor::init(cx);
            menu::init();
            let queue = ProjectSettingsUpdateQueue::new(cx);
            cx.set_global(queue);
        });

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree("/project", tree).await;

        let project = Project::test(fs.clone(), ["/project".as_ref()], cx).await;

        let (worktree_id, worktree) = project.read_with(cx, |project, cx| {
            let worktree = project.worktrees(cx).next().unwrap();
            (worktree.read(cx).id(), worktree.downgrade())
        });

        let project_path = ProjectPath {
            worktree_id,
            path: paths::local_settings_file_relative_path().into_arc(),
        };

        TestSetup {
            fs,
            project,
            worktree_id,
            worktree,
            project_dir: RelPath::empty_arc(),
            project_path,
        }
    }

    #[gpui::test]
    async fn test_creates_settings_file_if_missing(cx: &mut TestAppContext) {
        let other_settings = r#"{"tab_size":99,"unknown_other_key":true}"#;
        let setup = init_test(cx, json!({".other": {"settings.json": other_settings}})).await;

        let entry = ProjectSettingsUpdateEntry {
            worktree_id: setup.worktree_id,
            project_dir: setup.project_dir.clone(),
            settings_window: WeakEntity::new_invalid(),
            project: setup.project.downgrade(),
            worktree: setup.worktree,
            update: Box::new(|content, _cx| {
                content.project.all_languages.defaults.tab_size = Some(NonZeroU32::new(4).unwrap());
            }),
        };

        cx.update(|cx| ProjectSettingsUpdateQueue::enqueue(cx, entry))
            .expect("enqueue update");
        cx.executor().run_until_parked();

        let text = setup
            .fs
            .load("/project/.moon/settings.json".as_ref())
            .await
            .expect("Moon settings should exist");
        assert!(
            text.contains("\"tab_size\": 4"),
            "Expected tab_size setting in: {}",
            text
        );
        assert!(!text.contains("unknown_other_key"));
        assert_eq!(
            setup
                .fs
                .load("/project/.other/settings.json".as_ref())
                .await
                .expect("Other editor settings should exist"),
            other_settings
        );
    }

    #[gpui::test]
    async fn test_updates_existing_settings_file(cx: &mut TestAppContext) {
        let legacy = r#"{ "tab_size": 99, "legacy_key": true }"#;
        let setup = init_test(
            cx,
            json!({
                ".moon": {"settings.json": r#"{ "tab_size": 2, "moon_key": true }"#},
                ".zed": {"settings.json": legacy}
            }),
        )
        .await;

        let entry = ProjectSettingsUpdateEntry {
            worktree_id: setup.worktree_id,
            project_dir: setup.project_dir.clone(),
            settings_window: WeakEntity::new_invalid(),
            project: setup.project.downgrade(),
            worktree: setup.worktree,
            update: Box::new(|content, _cx| {
                content.project.all_languages.defaults.tab_size = Some(NonZeroU32::new(8).unwrap());
            }),
        };

        cx.update(|cx| ProjectSettingsUpdateQueue::enqueue(cx, entry))
            .expect("enqueue update");
        cx.executor().run_until_parked();

        let text = setup
            .fs
            .load("/project/.moon/settings.json".as_ref())
            .await
            .expect("Moon settings should exist");
        assert!(
            text.contains("\"tab_size\": 8"),
            "Expected updated tab_size in: {}",
            text
        );
        assert!(text.contains("moon_key"));
        assert!(!text.contains("legacy_key"));
        assert_eq!(
            setup
                .fs
                .load("/project/.zed/settings.json".as_ref())
                .await
                .expect("Zed settings should exist"),
            legacy
        );
    }

    #[gpui::test]
    async fn test_updates_are_serialized(cx: &mut TestAppContext) {
        let legacy = "{\n  // Keep the comment and unknown key.\n  \"tab_size\": 9,\n  \"unknown_legacy_key\": true,\n}\n";
        let setup = init_test(
            cx,
            json!({
                ".moon": {"tasks.json": "[]"},
                ".zed": {"settings.json": legacy}
            }),
        )
        .await;

        let update_order = Arc::new(std::sync::Mutex::new(Vec::new()));

        for i in 1..=3 {
            let update_order = update_order.clone();
            let entry = ProjectSettingsUpdateEntry {
                worktree_id: setup.worktree_id,
                project_dir: setup.project_dir.clone(),
                settings_window: WeakEntity::new_invalid(),
                project: setup.project.downgrade(),
                worktree: setup.worktree.clone(),
                update: Box::new(move |content, _cx| {
                    update_order.lock().unwrap().push(i);
                    if i == 1 {
                        content.project.all_languages.defaults.hard_tabs = Some(true);
                    } else {
                        content.project.all_languages.defaults.tab_size = NonZeroU32::new(i);
                    }
                }),
            };
            cx.update(|cx| ProjectSettingsUpdateQueue::enqueue(cx, entry))
                .expect("enqueue update");
        }

        cx.executor().run_until_parked();

        let order = update_order.lock().unwrap().clone();
        assert_eq!(order, vec![1, 2, 3], "Updates should be processed in order");

        let text = setup
            .fs
            .load("/project/.moon/settings.json".as_ref())
            .await
            .expect("Moon settings should exist");
        assert!(
            text.contains("\"tab_size\": 3"),
            "Final tab_size should be 3: {}",
            text
        );
        assert!(text.contains("\"hard_tabs\": true"));
        assert!(text.contains("// Keep the comment and unknown key."));
        assert!(text.contains("\"unknown_legacy_key\": true"));
        assert_eq!(
            setup
                .fs
                .load("/project/.zed/settings.json".as_ref())
                .await
                .expect("Zed settings should exist"),
            legacy
        );
    }

    #[gpui::test]
    async fn test_queue_continues_after_failure(cx: &mut TestAppContext) {
        let setup = init_test(cx, json!({".moon": {"settings.json": "{}"}})).await;

        let successful_updates = Arc::new(AtomicUsize::new(0));

        {
            let successful_updates = successful_updates.clone();
            let entry = ProjectSettingsUpdateEntry {
                worktree_id: setup.worktree_id,
                project_dir: setup.project_dir.clone(),
                settings_window: WeakEntity::new_invalid(),
                project: setup.project.downgrade(),
                worktree: setup.worktree.clone(),
                update: Box::new(move |content, _cx| {
                    successful_updates.fetch_add(1, Ordering::SeqCst);
                    content.project.all_languages.defaults.tab_size =
                        Some(NonZeroU32::new(2).unwrap());
                }),
            };
            cx.update(|cx| ProjectSettingsUpdateQueue::enqueue(cx, entry))
                .expect("enqueue update");
        }

        {
            let entry = ProjectSettingsUpdateEntry {
                worktree_id: setup.worktree_id,
                project_dir: setup.project_dir.clone(),
                settings_window: WeakEntity::new_invalid(),
                project: WeakEntity::new_invalid(),
                worktree: setup.worktree.clone(),
                update: Box::new(|content, _cx| {
                    content.project.all_languages.defaults.tab_size =
                        Some(NonZeroU32::new(99).unwrap());
                }),
            };
            cx.update(|cx| ProjectSettingsUpdateQueue::enqueue(cx, entry))
                .expect("enqueue update");
        }

        {
            let successful_updates = successful_updates.clone();
            let entry = ProjectSettingsUpdateEntry {
                worktree_id: setup.worktree_id,
                project_dir: setup.project_dir.clone(),
                settings_window: WeakEntity::new_invalid(),
                project: setup.project.downgrade(),
                worktree: setup.worktree.clone(),
                update: Box::new(move |content, _cx| {
                    successful_updates.fetch_add(1, Ordering::SeqCst);
                    content.project.all_languages.defaults.tab_size =
                        Some(NonZeroU32::new(4).unwrap());
                }),
            };
            cx.update(|cx| ProjectSettingsUpdateQueue::enqueue(cx, entry))
                .expect("enqueue update");
        }

        cx.executor().run_until_parked();

        assert_eq!(
            successful_updates.load(Ordering::SeqCst),
            2,
            "Two updates should have succeeded despite middle failure"
        );

        let buffer_store = setup
            .project
            .read_with(cx, |project, _| project.buffer_store().clone());
        let buffer = buffer_store
            .update(cx, |store, cx| store.open_buffer(setup.project_path, cx))
            .await
            .expect("buffer should exist");

        let text = buffer.read_with(cx, |buffer, _| buffer.text());
        assert!(
            text.contains("\"tab_size\": 4"),
            "Final tab_size should be 4 (third update): {}",
            text
        );
    }

    #[gpui::test]
    async fn test_handles_dropped_worktree(cx: &mut TestAppContext) {
        let setup = init_test(cx, json!({".zed": {"settings.json": "{}"}})).await;

        let entry = ProjectSettingsUpdateEntry {
            worktree_id: setup.worktree_id,
            project_dir: setup.project_dir.clone(),
            settings_window: WeakEntity::new_invalid(),
            project: setup.project.downgrade(),
            worktree: WeakEntity::new_invalid(),
            update: Box::new(|content, _cx| {
                content.project.all_languages.defaults.tab_size =
                    Some(NonZeroU32::new(99).unwrap());
            }),
        };

        cx.update(|cx| ProjectSettingsUpdateQueue::enqueue(cx, entry))
            .expect("enqueue update");
        cx.executor().run_until_parked();

        let file_content = setup
            .fs
            .load("/project/.zed/settings.json".as_ref())
            .await
            .unwrap();
        assert_eq!(
            file_content, "{}",
            "File should be unchanged when worktree is dropped"
        );
        assert!(
            !setup
                .fs
                .is_file("/project/.moon/settings.json".as_ref())
                .await
        );
    }

    #[gpui::test]
    async fn test_leaves_legacy_settings_active_when_seeding_fails(cx: &mut TestAppContext) {
        let legacy = "[";
        let setup = init_test(cx, json!({".zed": {"settings.json": legacy}})).await;
        let (settings_window, _) = cx.add_window_view(SettingsWindow::test);
        let entry = ProjectSettingsUpdateEntry {
            worktree_id: setup.worktree_id,
            project_dir: setup.project_dir,
            settings_window: settings_window.downgrade(),
            project: setup.project.downgrade(),
            worktree: setup.worktree,
            update: Box::new(|content, _| {
                content.project.all_languages.defaults.tab_size = NonZeroU32::new(4);
            }),
        };

        cx.update(|cx| ProjectSettingsUpdateQueue::enqueue(cx, entry))
            .expect("enqueue update");
        cx.executor().run_until_parked();

        assert!(
            !setup
                .fs
                .is_file("/project/.moon/settings.json".as_ref())
                .await
        );
        assert_eq!(
            setup
                .fs
                .load("/project/.zed/settings.json".as_ref())
                .await
                .expect("Zed settings should exist"),
            legacy
        );
        assert!(settings_window.read_with(cx, |settings_window, _| {
            settings_window.project_settings_save_error.is_some()
        }));
    }

    #[gpui::test]
    async fn test_keeps_unsaved_edits_and_external_changes_on_conflict(cx: &mut TestAppContext) {
        let setup = init_test(
            cx,
            json!({
                ".moon": {"settings.json": r#"{ "tab_size": 2 }"#}
            }),
        )
        .await;

        let buffer_store = setup
            .project
            .read_with(cx, |project, _| project.buffer_store().clone());
        let buffer = buffer_store
            .update(cx, |store, cx| {
                store.open_buffer(setup.project_path.clone(), cx)
            })
            .await
            .expect("buffer should exist");

        buffer.update(cx, |buffer, cx| {
            buffer.edit([(0..0, "// comment\n")], None, cx);
        });

        let has_unsaved_edits = buffer.read_with(cx, |buffer, _| buffer.has_unsaved_edits());
        assert!(has_unsaved_edits, "Buffer should have unsaved edits");

        setup
            .fs
            .save(
                "/project/.moon/settings.json".as_ref(),
                &r#"{ "tab_size": 99 }"#.into(),
                Default::default(),
            )
            .await
            .expect("save should succeed");

        cx.executor().run_until_parked();

        let has_conflict = buffer.read_with(cx, |buffer, _| buffer.has_conflict());
        assert!(
            has_conflict,
            "Buffer should have conflict after external modification"
        );

        let (settings_window, _) = cx.add_window_view(|window, cx| {
            let mut sw = SettingsWindow::test(window, cx);
            sw.project_setting_file_buffers
                .insert(setup.project_path.clone(), buffer.clone());
            sw
        });

        let entry = ProjectSettingsUpdateEntry {
            worktree_id: setup.worktree_id,
            project_dir: setup.project_dir.clone(),
            settings_window: settings_window.downgrade(),
            project: setup.project.downgrade(),
            worktree: setup.worktree.clone(),
            update: Box::new(|content, _cx| {
                content.project.all_languages.defaults.tab_size = Some(NonZeroU32::new(4).unwrap());
            }),
        };

        cx.update(|cx| ProjectSettingsUpdateQueue::enqueue(cx, entry))
            .expect("enqueue update");
        cx.executor().run_until_parked();

        let text = buffer.read_with(cx, |buffer, _| buffer.text());
        assert_eq!(text, "// comment\n{ \"tab_size\": 2 }");
        assert_eq!(
            setup
                .fs
                .load("/project/.moon/settings.json".as_ref())
                .await
                .expect("disk config"),
            r#"{ "tab_size": 99 }"#
        );
        assert!(
            settings_window.read_with(cx, |window, _| window.project_settings_save_error.is_some())
        );
    }

    #[gpui::test]
    async fn test_rejects_linked_config_directories(cx: &mut TestAppContext) {
        let setup = init_test(cx, json!({".other":{"settings.json":"{}"}})).await;
        for directory in [".zed", ".moon"] {
            setup
                .fs
                .insert_symlink(format!("/project/{directory}"), "/project/.other".into())
                .await;
            let tree = setup.worktree.upgrade().expect("live tree");
            let path = setup.project_dir.join(if directory == ".moon" {
                paths::local_settings_file_relative_path()
            } else {
                paths::legacy_local_settings_file_relative_path()
            });
            assert!(
                project_config::inspect(&tree, &path, &mut cx.to_async())
                    .await
                    .is_err()
            );
        }
        assert_eq!(
            setup
                .fs
                .load("/project/.other/settings.json".as_ref())
                .await
                .expect("Other config"),
            "{}"
        );
    }

    #[gpui::test]
    async fn test_rejects_linked_config_files(cx: &mut TestAppContext) {
        let setup = init_test(cx, json!({".other":{"settings.json":"{}"}})).await;
        for (directory, path) in [
            (".zed", paths::legacy_local_settings_file_relative_path()),
            (".moon", paths::local_settings_file_relative_path()),
        ] {
            setup
                .fs
                .create_dir(format!("/project/{directory}").as_ref())
                .await
                .expect("create config dir");
            setup
                .fs
                .insert_symlink(
                    format!("/project/{}", path.as_unix_str()),
                    "/project/.other/settings.json".into(),
                )
                .await;
            let tree = setup.worktree.upgrade().expect("live tree");
            let full_path = setup.project_dir.join(path);
            assert!(
                project_config::inspect(&tree, &full_path, &mut cx.to_async())
                    .await
                    .is_err()
            );
        }
    }
}

#[cfg(test)]
mod settings_page_tests {
    use super::*;

    #[gpui::test]
    fn settings_json_paths_navigate_to_moved_pages(cx: &mut gpui::TestAppContext) {
        let (settings_window, cx) = cx.add_window_view(|window, cx| {
            test::register_settings(cx);
            AppState::set_global(AppState::test(cx), cx);
            SettingsWindow::new(None, window, cx)
        });

        settings_window.update_in(cx, |settings_window, window, cx| {
            for (json_path, page_title) in [
                ("reduce_motion", "Accessibility"),
                ("agent_chat.sound_when_done", "Sound"),
                ("agent_chat.default_mode", "Agent Chat"),
            ] {
                assert!(
                    settings_window.navigate_to_setting(json_path, window, cx),
                    "{json_path} should navigate to its settings page"
                );
                assert_eq!(settings_window.current_page().title, page_title);
            }

            assert!(
                settings_window
                    .visible_page_items()
                    .any(|(_, item)| matches!(
                        item,
                        SettingsPageItem::RuntimeInfo(RuntimeInfo::AgentAllowlist)
                    ))
            );
            assert!(settings_window.allowlist_roots(cx).is_empty());
            assert!(!settings_window.navigate_to_setting("unknown.setting", window, cx));
        });
    }

    #[gpui::test]
    fn settings_hide_inactive_runtime_features(cx: &mut gpui::TestAppContext) {
        fn has_path(pages: &[SettingsPage], expected: &str) -> bool {
            pages
                .iter()
                .flat_map(|page| &page.items)
                .any(|item| match item {
                    SettingsPageItem::SettingItem(item) => item.field.json_path() == Some(expected),
                    _ => false,
                })
        }

        cx.update(|cx| {
            test::register_settings(cx);
            AppState::set_global(AppState::test(cx), cx);
            let baseline = page_data::settings_data(cx);

            set_runtime_profile("minimal", &[], cx);
            let minimal = page_data::settings_data(cx);
            for (title, path) in [
                ("Accessibility", "reduce_motion"),
                ("Sound", "agent_chat.sound_when_done"),
                ("Agent Chat", "agent_chat.default_mode"),
            ] {
                let matching_pages = baseline
                    .iter()
                    .filter(|page| has_path(std::slice::from_ref(*page), path))
                    .map(|page| page.title)
                    .collect::<Vec<_>>();
                assert_eq!(matching_pages, [title]);
            }
            for title in [
                "Agent Chat",
                "Sound",
                "Debugger",
                "Terminal",
                "Version Control",
            ] {
                assert!(baseline.iter().any(|page| page.title == title), "{title}");
                assert!(!minimal.iter().any(|page| page.title == title), "{title}");
            }
            for path in [
                "agent_chat.enabled",
                "suggest_extensions",
                "terminal.button",
                "git_panel.button",
                "debugger.dock",
                "languages.$(language).debuggers",
                "markdown_preview.font_family",
                "outline_panel.dock",
            ] {
                assert!(has_path(&baseline, path), "{path}");
                assert!(!has_path(&minimal, path), "{path}");
            }
            assert!(has_path(&minimal, "preview_tabs.enabled"));
            assert!(matches!(
                minimal.first().and_then(|page| page.items.first()),
                Some(SettingsPageItem::RuntimeInfo(RuntimeInfo::Profile))
            ));
        });
    }
}
