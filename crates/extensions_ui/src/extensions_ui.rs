mod components;
mod extension_suggest;
mod extension_version_selector;

use std::sync::OnceLock;
use std::time::Duration;
use std::{any::TypeId, ops::Range, sync::Arc};

use anyhow::Context as _;
use cloud_api_types::{ExtensionMetadata, ExtensionProvides};
use collections::{BTreeMap, BTreeSet};
use command_palette_hooks::CommandPaletteFilter;
use editor::{Editor, EditorElement, EditorStyle};
use extension::{AgentToolPermission, ExtensionCapability};
use extension_host::{ExtensionManifest, ExtensionOperation, ExtensionStore};
use fuzzy::{StringMatch, StringMatchCandidate, match_strings};
use git::{GitHostingProviderRegistry, parse_git_remote_url};
use gpui::{
    Action, Anchor, App, BorrowAppContext as _, ClipboardItem, Context, DismissEvent, Entity,
    EventEmitter, Focusable, FontWeight, Global, InteractiveElement, KeyContext, ParentElement,
    Render, Styled, Task, TaskExt, TextStyle, UniformListScrollHandle, WeakEntity, Window, actions,
    point, uniform_list,
};

use picker::{Picker, PickerDelegate};
use project::DirectoryLister;

use moon_actions::{ExtensionCategoryFilter, OpenSettingsAtTarget, OpenSettingsPage};
use schemars::JsonSchema;
use serde::Deserialize;
use settings::Settings;
use strum::IntoEnumIterator as _;
use theme_settings::ThemeSettings;
use ui::{
    Banner, Chip, ContextMenu, Divider, ListItem, ListItemSpacing, PopoverMenu, ScrollableHandle,
    StatusPill, StatusTone, ToggleButtonGroup, ToggleButtonGroupSize, ToggleButtonGroupStyle,
    ToggleButtonSimple, Tooltip, WithScrollbar, prelude::*,
};
use util::ResultExt;
use workspace::{
    Workspace,
    item::{Item, ItemEvent},
    workspace_error::{ErrorAction, ErrorSeverity, WorkspaceError},
};

use crate::components::{ExtensionCard, extension_provides_label, remote_extension_status};
use crate::extension_version_selector::{
    ExtensionVersionSelector, ExtensionVersionSelectorDelegate,
};

actions!(
    moon,
    [
        /// Installs an extension from a local directory for development.
        InstallDevExtension,
    ]
);

/// Rebuilds an installed dev extension.
#[derive(Clone, Debug, Default, PartialEq, Deserialize, JsonSchema, gpui::Action)]
#[action(namespace = moon)]
#[serde(deny_unknown_fields)]
pub struct RebuildDevExtension {
    /// The ID of the dev extension to rebuild.
    ///
    /// Default: opens a picker if multiple dev extensions are installed.
    #[serde(default)]
    pub extension_id: Option<String>,
}

#[derive(Default)]
struct DevExtensionNotInstalledError {
    extension_id: Option<SharedString>,
}

struct DevExtensionInstallError;

impl WorkspaceError for DevExtensionInstallError {
    fn primary_message(&self) -> SharedString {
        ui_text::text!("Failed to install the dev extension.")
    }

    fn secondary_message(&self) -> Option<SharedString> {
        Some(ui_text::text!(
            "Check the extension manifest and build tools, then retry."
        ))
    }

    fn primary_action(&self) -> ErrorAction {
        ErrorAction::new(ui_text::text!("Install Dev Extension"), InstallDevExtension)
    }

    fn severity(&self) -> ErrorSeverity {
        ErrorSeverity::Warning
    }
}

#[derive(Default)]
struct ExtensionLoadFailures(BTreeSet<Arc<str>>);

impl Global for ExtensionLoadFailures {}

impl ExtensionLoadFailures {
    fn apply_event(&mut self, event: &extension_host::Event) {
        match event {
            extension_host::Event::ExtensionFailedToLoad(id) => {
                self.0.insert(id.clone());
            }
            extension_host::Event::ExtensionUninstalled(id) => {
                self.0.remove(id);
            }
            _ => {}
        }
    }
}

impl WorkspaceError for DevExtensionNotInstalledError {
    fn primary_message(&self) -> SharedString {
        match &self.extension_id {
            Some(extension_id) => {
                ui_text::text!(
                    "Dev extension '{extension_id}' is not installed.",
                    extension_id = extension_id
                )
            }
            None => ui_text::text!("No dev extensions are installed."),
        }
    }

    fn primary_action(&self) -> ErrorAction {
        ErrorAction::new(ui_text::text!("Install Dev Extension"), InstallDevExtension)
    }

    fn severity(&self) -> ErrorSeverity {
        ErrorSeverity::Warning
    }
}

fn update_rebuild_dev_extension_visibility(store: &Entity<ExtensionStore>, cx: &mut App) {
    let has_dev_extensions = store.read(cx).dev_extensions().next().is_some();
    CommandPaletteFilter::update_global(cx, |filter, _cx| {
        if has_dev_extensions {
            filter.show_action_types(&[TypeId::of::<RebuildDevExtension>()]);
        } else {
            filter.hide_action_types(&[TypeId::of::<RebuildDevExtension>()]);
        }
    });
}

pub fn init(cx: &mut App) {
    let store = ExtensionStore::global(cx);
    cx.set_global(ExtensionLoadFailures::default());
    cx.subscribe(&store, |_, event, cx| {
        if matches!(
            event,
            extension_host::Event::ExtensionFailedToLoad(_)
                | extension_host::Event::ExtensionUninstalled(_)
        ) {
            cx.update_global::<ExtensionLoadFailures, _>(|failures, _| failures.apply_event(event));
        }
    })
    .detach();
    update_rebuild_dev_extension_visibility(&store, cx);
    cx.observe(&store, |store, cx| {
        update_rebuild_dev_extension_visibility(&store, cx);
    })
    .detach();
    extension_suggest::init(cx);

    cx.observe_new(move |workspace: &mut Workspace, window, _cx| {
        if window.is_none() {
            return;
        }
        workspace
            .register_action(
                move |workspace, action: &moon_actions::Extensions, window, cx| {
                    let provides_filter = action.category_filter.map(|category| match category {
                        ExtensionCategoryFilter::Themes => ExtensionProvides::Themes,
                        ExtensionCategoryFilter::IconThemes => ExtensionProvides::IconThemes,
                        ExtensionCategoryFilter::Languages => ExtensionProvides::Languages,
                        ExtensionCategoryFilter::Grammars => ExtensionProvides::Grammars,
                        ExtensionCategoryFilter::LanguageServers => {
                            ExtensionProvides::LanguageServers
                        }
                        ExtensionCategoryFilter::Snippets => ExtensionProvides::Snippets,
                        ExtensionCategoryFilter::DebugAdapters => ExtensionProvides::DebugAdapters,
                    });

                    ExtensionStore::global(cx).update(cx, |store, cx| store.check_for_updates(cx));

                    let existing = workspace
                        .active_pane()
                        .read(cx)
                        .items()
                        .find_map(|item| item.downcast::<ExtensionsPage>());

                    if let Some(existing) = existing {
                        existing.update(cx, |extensions_page, cx| {
                            if provides_filter.is_some() {
                                extensions_page.change_provides_filter(provides_filter, cx);
                            }
                            if let Some(id) = action.id.as_ref() {
                                extensions_page.focus_extension(id, window, cx);
                            }
                        });

                        workspace.activate_item(&existing, true, true, window, cx);
                    } else {
                        let extensions_page = ExtensionsPage::new(
                            workspace,
                            provides_filter,
                            action.id.as_deref(),
                            window,
                            cx,
                        );
                        workspace.add_item_to_active_pane(
                            Box::new(extensions_page),
                            None,
                            true,
                            window,
                            cx,
                        )
                    }
                },
            )
            .register_action(move |workspace, _: &InstallDevExtension, window, cx| {
                let store = ExtensionStore::global(cx);
                let prompt = workspace.prompt_for_open_path(
                    gpui::PathPromptOptions {
                        files: false,
                        directories: true,
                        multiple: false,
                        prompt: None,
                    },
                    DirectoryLister::Local(
                        workspace.project().clone(),
                        workspace.app_state().fs.clone(),
                    ),
                    window,
                    cx,
                );

                let workspace_handle = cx.entity().downgrade();
                window
                    .spawn(cx, async move |cx| {
                        let extension_path = match prompt.await.map_err(anyhow::Error::from) {
                            Ok(Some(mut paths)) => paths.pop()?,
                            Ok(None) => return None,
                            Err(err) => {
                                workspace_handle
                                    .update(cx, |workspace, cx| {
                                        workspace.show_error(
                                            workspace::workspace_error::PortalError::new(
                                                err.to_string(),
                                            ),
                                            cx,
                                        );
                                    })
                                    .ok();
                                return None;
                            }
                        };

                        let install_task = store.update(cx, |store, cx| {
                            store.install_dev_extension(extension_path, cx)
                        });

                        match install_task.await {
                            Ok(_) => {}
                            Err(_) => {
                                log::error!("Failed to install dev extension");
                                workspace_handle
                                    .update(cx, |workspace, cx| {
                                        workspace.show_error(DevExtensionInstallError, cx);
                                    })
                                    .log_err();
                            }
                        }

                        Some(())
                    })
                    .detach();
            })
            .register_action(move |workspace, action: &RebuildDevExtension, window, cx| {
                if let Some(target_id) = action.extension_id.as_deref() {
                    let extension_id = ExtensionStore::global(cx)
                        .read(cx)
                        .dev_extensions()
                        .find_map(|m| {
                            if m.id.as_ref() == target_id {
                                Some(m.id.clone())
                            } else {
                                None
                            }
                        });
                    if let Some(extension_id) = extension_id {
                        ExtensionStore::global(cx).update(cx, |store, cx| {
                            store.rebuild_dev_extension(extension_id, cx);
                        });
                    } else {
                        workspace.show_error(
                            DevExtensionNotInstalledError {
                                extension_id: Some(SharedString::from(target_id.to_owned())),
                            },
                            cx,
                        );
                    }
                    return;
                }

                let dev_extensions = ExtensionStore::global(cx)
                    .read(cx)
                    .dev_extensions()
                    .cloned()
                    .collect::<Vec<_>>();

                match dev_extensions.len() {
                    0 => {
                        workspace.show_error(DevExtensionNotInstalledError::default(), cx);
                    }
                    1 => {
                        let extension_id = dev_extensions[0].id.clone();
                        ExtensionStore::global(cx).update(cx, |store, cx| {
                            store.rebuild_dev_extension(extension_id, cx);
                        });
                    }
                    _ => {
                        workspace.toggle_modal(window, cx, |window, cx| {
                            let delegate = DevExtensionRebuildPickerDelegate::new(dev_extensions);
                            Picker::uniform_list(delegate, window, cx)
                        });
                    }
                }
            });
    })
    .detach();
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
enum ExtensionFilter {
    All,
    Installed,
    NotInstalled,
}

impl ExtensionFilter {
    pub fn include_dev_extensions(&self) -> bool {
        match self {
            Self::All | Self::Installed => true,
            Self::NotInstalled => false,
        }
    }
}

#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Clone, Copy)]
enum Feature {
    ExtensionBasedpyright,
    ExtensionRuff,
    ExtensionTailwind,
    ExtensionTy,
    Git,
    LanguageBash,
    LanguageC,
    LanguageCpp,
    LanguageGo,
    LanguagePython,
    LanguageReact,
    LanguageRust,
    LanguageTypescript,
    OpenIn,
}

fn keywords_by_feature() -> &'static BTreeMap<Feature, Vec<&'static str>> {
    static KEYWORDS_BY_FEATURE: OnceLock<BTreeMap<Feature, Vec<&'static str>>> = OnceLock::new();
    KEYWORDS_BY_FEATURE.get_or_init(|| {
        BTreeMap::from_iter([
            (
                Feature::ExtensionBasedpyright,
                vec!["basedpyright", "pyright"],
            ),
            (Feature::ExtensionRuff, vec!["ruff"]),
            (Feature::ExtensionTailwind, vec!["tail", "tailwind"]),
            (Feature::ExtensionTy, vec!["ty"]),
            (Feature::Git, vec!["git"]),
            (Feature::LanguageBash, vec!["sh", "bash"]),
            (Feature::LanguageC, vec!["c", "clang"]),
            (Feature::LanguageCpp, vec!["c++", "cpp", "clang"]),
            (Feature::LanguageGo, vec!["go", "golang"]),
            (Feature::LanguagePython, vec!["python", "py"]),
            (Feature::LanguageReact, vec!["react"]),
            (Feature::LanguageRust, vec!["rust", "rs"]),
            (
                Feature::LanguageTypescript,
                vec!["type", "typescript", "ts"],
            ),
            (
                Feature::OpenIn,
                vec![
                    "github",
                    "gitlab",
                    "bitbucket",
                    "codeberg",
                    "sourcehut",
                    "permalink",
                    "link",
                    "open in",
                ],
            ),
        ])
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum SelectedExtension {
    Dev(Arc<str>),
    Remote(Arc<str>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BuiltInFeatureRow {
    id: &'static str,
    name: &'static str,
    description: &'static str,
    enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct BuiltInProfileSummary {
    profile_id: &'static str,
    profile_name: &'static str,
    features: Vec<BuiltInFeatureRow>,
}

fn built_in_profile_summary(profile: Option<(&str, &[&str])>) -> BuiltInProfileSummary {
    const DEFAULT_TAGS: &[&str] = &[
        "agents",
        "terminal",
        "git",
        "debugger",
        "code-navigation",
        "previews",
        "extensions",
    ];
    let (raw_profile_id, tags) = profile.unwrap_or(("standard", DEFAULT_TAGS));
    let (profile_id, profile_name) = match raw_profile_id {
        "minimal" => ("minimal", "Minimal"),
        "creator" => ("creator", "Creator"),
        _ => ("standard", "Standard"),
    };

    let features = vec![
        BuiltInFeatureRow {
            id: "editor-and-languages",
            name: "Editor and languages",
            description: "Syntax highlighting, tree-sitter, LSP, and completions.",
            enabled: true,
        },
        BuiltInFeatureRow {
            id: "search",
            name: "Search",
            description: "Project-wide text search and file finder.",
            enabled: true,
        },
        BuiltInFeatureRow {
            id: "git",
            name: "Git",
            description: "Diff view, staging, branches, and blame.",
            enabled: tags.contains(&"git"),
        },
        BuiltInFeatureRow {
            id: "debugger",
            name: "Run and debug",
            description: "Breakpoints, call stack, and debug adapters.",
            enabled: tags.contains(&"debugger"),
        },
        BuiltInFeatureRow {
            id: "terminal",
            name: "Terminal",
            description: "Integrated shell tabs and workspace tasks.",
            enabled: tags.contains(&"terminal"),
        },
        BuiltInFeatureRow {
            id: "agents",
            name: "Agent Chat",
            description: "Multi-agent chat, threads, and IDE tools.",
            enabled: tags.contains(&"agents"),
        },
        BuiltInFeatureRow {
            id: "previews",
            name: "Previews",
            description: "Markdown, SVG, and tabular data previews.",
            enabled: tags.contains(&"previews"),
        },
        BuiltInFeatureRow {
            id: "kernel-inspector",
            name: "Plugin inspector",
            description: "Kernel plugin graph and live reload diagnostics.",
            enabled: tags.contains(&"kernel-inspector"),
        },
    ];

    BuiltInProfileSummary {
        profile_id,
        profile_name,
        features,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExtensionContributionRow {
    kind: &'static str,
    items: String,
    details: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ExtensionDetailSummary {
    contributions: Vec<ExtensionContributionRow>,
    capabilities: Vec<String>,
    capabilities_note: &'static str,
}

fn format_count(count: usize, singular: &str, plural: &str) -> String {
    if count == 1 {
        format!("1 {singular}")
    } else {
        format!("{count} {plural}")
    }
}

fn join_capped(items: Vec<String>, max_items: usize) -> String {
    if items.len() <= max_items {
        items.join(", ")
    } else {
        let remaining = items.len() - max_items;
        let head = items[..max_items].join(", ");
        format!("{head}, +{remaining} more")
    }
}

fn summarize_rel_paths(paths: &[util::rel_path::RelPathBuf]) -> String {
    let names = paths
        .iter()
        .map(|path| {
            path.file_stem()
                .or_else(|| path.file_name())
                .map(ToString::to_string)
                .unwrap_or_else(|| path.as_unix_str().to_string())
        })
        .collect();
    join_capped(names, 6)
}

fn format_capability(capability: &ExtensionCapability) -> String {
    match capability {
        ExtensionCapability::ProcessExec(exec) => {
            if exec.args.is_empty() {
                format!("process:exec {}", exec.command)
            } else {
                format!("process:exec {} {}", exec.command, exec.args.join(" "))
            }
        }
        ExtensionCapability::DownloadFile(download) => {
            if download.path.is_empty() {
                format!("download_file {}", download.host)
            } else {
                format!(
                    "download_file {}/{}",
                    download.host,
                    download.path.join("/")
                )
            }
        }
        ExtensionCapability::NpmInstallPackage(npm) => {
            format!("npm:install {}", npm.package)
        }
    }
}

fn summarize_manifest_contributions(
    manifest: &ExtensionManifest,
    loaded_themes: &[String],
    loaded_icon_themes: &[String],
) -> ExtensionDetailSummary {
    let mut contributions = Vec::new();

    if !manifest.languages.is_empty() {
        contributions.push(ExtensionContributionRow {
            kind: "Languages",
            items: format_count(manifest.languages.len(), "language", "languages"),
            details: summarize_rel_paths(&manifest.languages),
        });
    } else if !manifest.grammars.is_empty() {
        let grammars = manifest
            .grammars
            .keys()
            .map(|name| name.to_string())
            .collect();
        contributions.push(ExtensionContributionRow {
            kind: "Grammars",
            items: format_count(manifest.grammars.len(), "grammar", "grammars"),
            details: join_capped(grammars, 6),
        });
    }

    if !manifest.language_servers.is_empty() {
        let servers = manifest
            .language_servers
            .iter()
            .map(|(server_name, entry)| {
                let languages = entry
                    .languages()
                    .into_iter()
                    .map(|language| language.to_string())
                    .collect::<Vec<_>>();
                if languages.is_empty() {
                    server_name.to_string()
                } else {
                    format!("{server_name} ({})", join_capped(languages, 3))
                }
            })
            .collect();
        contributions.push(ExtensionContributionRow {
            kind: "Language Servers",
            items: format_count(manifest.language_servers.len(), "server", "servers"),
            details: join_capped(servers, 4),
        });
    }

    if !manifest.themes.is_empty() {
        let details = if !loaded_themes.is_empty() {
            join_capped(loaded_themes.to_vec(), 6)
        } else {
            summarize_rel_paths(&manifest.themes)
        };
        contributions.push(ExtensionContributionRow {
            kind: "Themes",
            items: format_count(manifest.themes.len(), "theme", "themes"),
            details,
        });
    }

    if !manifest.icon_themes.is_empty() {
        let details = if !loaded_icon_themes.is_empty() {
            join_capped(loaded_icon_themes.to_vec(), 6)
        } else {
            summarize_rel_paths(&manifest.icon_themes)
        };
        contributions.push(ExtensionContributionRow {
            kind: "Icon Themes",
            items: format_count(manifest.icon_themes.len(), "icon theme", "icon themes"),
            details,
        });
    }

    if !manifest.debug_adapters.is_empty() {
        let adapters = manifest
            .debug_adapters
            .keys()
            .map(|name| name.to_string())
            .collect();
        contributions.push(ExtensionContributionRow {
            kind: "Debug Adapters",
            items: format_count(manifest.debug_adapters.len(), "adapter", "adapters"),
            details: join_capped(adapters, 6),
        });
    }

    if let Some(snippets) = &manifest.snippets {
        let snippet_paths = snippets
            .paths()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>();
        if !snippet_paths.is_empty() {
            contributions.push(ExtensionContributionRow {
                kind: "Snippets",
                items: format_count(snippet_paths.len(), "file", "files"),
                details: join_capped(snippet_paths, 4),
            });
        }
    }

    let agent = manifest.agent_contributions();
    if !agent.slash_commands.is_empty() {
        let commands = agent
            .slash_commands
            .iter()
            .map(|(name, entry)| {
                if entry.description.is_empty() {
                    format!("/{name}")
                } else {
                    format!("/{name} ({})", entry.description)
                }
            })
            .collect();
        contributions.push(ExtensionContributionRow {
            kind: "Slash commands",
            items: format_count(agent.slash_commands.len(), "command", "commands"),
            details: join_capped(commands, 4),
        });
    }

    if !agent.context_providers.is_empty() {
        let providers = agent
            .context_providers
            .iter()
            .map(|(name, entry)| {
                if entry.description.is_empty() {
                    format!("@{name}")
                } else {
                    format!("@{name} ({})", entry.description)
                }
            })
            .collect();
        contributions.push(ExtensionContributionRow {
            kind: "@ context",
            items: format_count(agent.context_providers.len(), "provider", "providers"),
            details: join_capped(providers, 4),
        });
    }

    if !agent.agent_tools.is_empty() {
        let tools = agent
            .agent_tools
            .iter()
            .map(|(name, entry)| {
                let permission = match entry.permission {
                    AgentToolPermission::Read => "read",
                    AgentToolPermission::Edit => "edit",
                    AgentToolPermission::Execute => "execute",
                };
                format!("{name} ({permission})")
            })
            .collect();
        contributions.push(ExtensionContributionRow {
            kind: "Agent tools",
            items: format_count(agent.agent_tools.len(), "tool", "tools"),
            details: join_capped(tools, 4),
        });
    }

    if !agent.acp_agents.is_empty() {
        let agents = agent
            .acp_agents
            .iter()
            .map(|(id, entry)| {
                if entry.name.is_empty() {
                    id.to_string()
                } else {
                    entry.name.clone()
                }
            })
            .collect();
        contributions.push(ExtensionContributionRow {
            kind: "Agents (ACP)",
            items: format_count(agent.acp_agents.len(), "agent", "agents"),
            details: join_capped(agents, 4),
        });
    }

    if !manifest.language_model_providers.is_empty() {
        let providers = manifest
            .language_model_providers
            .values()
            .map(|entry| entry.name.clone())
            .collect();
        contributions.push(ExtensionContributionRow {
            kind: "Model Providers",
            items: format_count(
                manifest.language_model_providers.len(),
                "provider",
                "providers",
            ),
            details: join_capped(providers, 4),
        });
    }

    let capabilities = manifest
        .capabilities
        .iter()
        .map(format_capability)
        .collect::<Vec<_>>();
    let capabilities_note = if capabilities.is_empty() {
        "No special process permissions declared"
    } else {
        "Declared in extension.toml"
    };

    ExtensionDetailSummary {
        contributions,
        capabilities,
        capabilities_note,
    }
}

fn summarize_remote_metadata_contributions(metadata: &ExtensionMetadata) -> ExtensionDetailSummary {
    let mut contributions = Vec::new();
    let provides = &metadata.manifest.provides;

    for feature in provides {
        let row = match feature {
            ExtensionProvides::Languages => Some(ExtensionContributionRow {
                kind: "Languages",
                items: "Declared".to_string(),
                details: "Install extension to inspect language definitions".to_string(),
            }),
            ExtensionProvides::LanguageServers => Some(ExtensionContributionRow {
                kind: "Language Servers",
                items: "Declared".to_string(),
                details: "Install extension to inspect server bindings".to_string(),
            }),
            ExtensionProvides::Themes => Some(ExtensionContributionRow {
                kind: "Themes",
                items: "Declared".to_string(),
                details: "Install extension to inspect included themes".to_string(),
            }),
            ExtensionProvides::IconThemes => Some(ExtensionContributionRow {
                kind: "Icon Themes",
                items: "Declared".to_string(),
                details: "Install extension to inspect included icon themes".to_string(),
            }),
            ExtensionProvides::DebugAdapters => Some(ExtensionContributionRow {
                kind: "Debug Adapters",
                items: "Declared".to_string(),
                details: "Install extension to inspect debug adapters".to_string(),
            }),
            ExtensionProvides::Snippets => Some(ExtensionContributionRow {
                kind: "Snippets",
                items: "Declared".to_string(),
                details: "Install extension to inspect snippet files".to_string(),
            }),
            ExtensionProvides::SlashCommands => Some(ExtensionContributionRow {
                kind: "Slash commands",
                items: "Declared".to_string(),
                details: "Install extension to inspect slash commands".to_string(),
            }),
            ExtensionProvides::ContextServers => Some(ExtensionContributionRow {
                kind: "MCP Servers",
                items: "Declared".to_string(),
                details: "Install extension to inspect MCP servers".to_string(),
            }),
            ExtensionProvides::AgentServers => Some(ExtensionContributionRow {
                kind: "Agent Servers",
                items: "Declared".to_string(),
                details: "Install extension to inspect agent servers".to_string(),
            }),
            ExtensionProvides::Grammars => (!provides.contains(&ExtensionProvides::Languages))
                .then(|| ExtensionContributionRow {
                    kind: "Grammars",
                    items: "Declared".to_string(),
                    details: "Tree-sitter grammar".to_string(),
                }),
            ExtensionProvides::IndexedDocsProviders => None,
        };
        if let Some(row) = row {
            contributions.push(row);
        }
    }

    ExtensionDetailSummary {
        contributions,
        capabilities: Vec::new(),
        capabilities_note: "Install extension to inspect declared capabilities from extension.toml",
    }
}

pub struct ExtensionsPage {
    workspace: WeakEntity<Workspace>,
    provider_registry: Arc<GitHostingProviderRegistry>,
    list: UniformListScrollHandle,
    is_fetching_extensions: bool,
    fetch_failed: bool,
    filter: ExtensionFilter,
    remote_extension_entries: Vec<ExtensionMetadata>,
    dev_extension_entries: Vec<Arc<ExtensionManifest>>,
    filtered_remote_extension_indices: Vec<usize>,
    filtered_dev_extension_indices: Vec<usize>,
    selected_extension: Option<SelectedExtension>,
    query_editor: Entity<Editor>,
    query_contains_error: bool,
    provides_filter: Option<ExtensionProvides>,
    _subscriptions: [gpui::Subscription; 2],
    extension_fetch_task: Option<Task<()>>,
    catalog_request: Option<Task<()>>,
    upsells: BTreeSet<Feature>,
}

impl ExtensionsPage {
    pub fn new(
        workspace: &Workspace,
        provides_filter: Option<ExtensionProvides>,
        focus_extension_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let store = ExtensionStore::global(cx);
            cx.observe_global::<ExtensionLoadFailures>(|_: &mut Self, cx| cx.notify())
                .detach();
            let workspace_handle = workspace.weak_handle();
            let subscriptions = [
                cx.observe(&store, |_: &mut Self, _, cx| cx.notify()),
                cx.subscribe_in(
                    &store,
                    window,
                    move |this, _, event, window, cx| match event {
                        extension_host::Event::ExtensionsUpdated => {
                            this.fetch_extensions_debounced(None, cx)
                        }
                        extension_host::Event::ExtensionInstalled(extension_id) => this
                            .on_extension_installed(
                                workspace_handle.clone(),
                                extension_id,
                                window,
                                cx,
                            ),
                        _ => {}
                    },
                ),
            ];

            let query_editor = cx.new(|cx| {
                let mut input = Editor::single_line(window, cx);
                input.set_placeholder_text(
                    ui_text::text!("Search extensions...").as_str(),
                    window,
                    cx,
                );
                if let Some(id) = focus_extension_id {
                    input.set_text(format!("id:{id}"), window, cx);
                }
                input
            });
            cx.subscribe(&query_editor, Self::on_query_change).detach();

            let scroll_handle = UniformListScrollHandle::new();
            let provider_registry = GitHostingProviderRegistry::default_global(cx);

            let mut this = Self {
                workspace: workspace.weak_handle(),
                provider_registry,
                list: scroll_handle,
                is_fetching_extensions: false,
                fetch_failed: false,
                filter: ExtensionFilter::All,
                dev_extension_entries: Vec::new(),
                filtered_remote_extension_indices: Vec::new(),
                filtered_dev_extension_indices: Vec::new(),
                remote_extension_entries: Vec::new(),
                selected_extension: focus_extension_id
                    .map(|id| SelectedExtension::Remote(Arc::from(id))),
                query_contains_error: false,
                provides_filter,
                extension_fetch_task: None,
                catalog_request: None,
                _subscriptions: subscriptions,
                query_editor,
                upsells: BTreeSet::default(),
            };
            this.fetch_extensions(
                this.search_query(cx),
                Some(BTreeSet::from_iter(this.provides_filter)),
                None,
                cx,
            );
            this
        })
    }

    fn get_repository_icon(&self, repository_url: &str) -> IconName {
        parse_git_remote_url(Arc::clone(&self.provider_registry), repository_url)
            .map(|(provider, _)| ui::git_hosting_provider_icon(provider.name().as_str()))
            .unwrap_or(IconName::Link)
    }

    fn on_extension_installed(
        &mut self,
        workspace: WeakEntity<Workspace>,
        extension_id: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let extension_store = ExtensionStore::global(cx).read(cx);
        let themes = extension_store
            .extension_themes(extension_id)
            .map(|name| name.to_string())
            .collect::<Vec<_>>();
        if !themes.is_empty() {
            workspace
                .update(cx, |_workspace, cx| {
                    window.dispatch_action(
                        moon_actions::theme_selector::Toggle {
                            themes_filter: Some(themes),
                        }
                        .boxed_clone(),
                        cx,
                    );
                })
                .ok();
            return;
        }

        let icon_themes = extension_store
            .extension_icon_themes(extension_id)
            .map(|name| name.to_string())
            .collect::<Vec<_>>();
        if !icon_themes.is_empty() {
            workspace
                .update(cx, |_workspace, cx| {
                    window.dispatch_action(
                        moon_actions::icon_theme_selector::Toggle {
                            themes_filter: Some(icon_themes),
                        }
                        .boxed_clone(),
                        cx,
                    );
                })
                .ok();
        }
    }

    fn filter_extension_entries(&mut self, cx: &mut Context<Self>) {
        self.filtered_remote_extension_indices.clear();
        self.filtered_remote_extension_indices.extend(
            self.remote_extension_entries
                .iter()
                .enumerate()
                .filter(|(_, extension)| {
                    if self.filter == ExtensionFilter::All {
                        return true;
                    }

                    let status = remote_extension_status(&extension.id, cx);
                    match self.filter {
                        ExtensionFilter::Installed => status.is_installed(),
                        ExtensionFilter::NotInstalled => !status.is_installed(),
                        ExtensionFilter::All => true,
                    }
                })
                .filter(|(_, extension)| match self.provides_filter {
                    Some(provides) => extension.manifest.provides.contains(&provides),
                    None => true,
                })
                .map(|(ix, _)| ix),
        );

        self.filtered_dev_extension_indices.clear();
        self.filtered_dev_extension_indices.extend(
            self.dev_extension_entries
                .iter()
                .enumerate()
                .filter(|(_, manifest)| match self.provides_filter {
                    Some(provides) => manifest.provides().contains(&provides),
                    None => true,
                })
                .map(|(ix, _)| ix),
        );

        self.ensure_valid_selection(cx);
        cx.notify();
    }

    fn ensure_valid_selection(&mut self, cx: &App) {
        let include_dev = self.filter.include_dev_extensions();
        let selection_valid = match &self.selected_extension {
            Some(SelectedExtension::Dev(id)) => {
                include_dev
                    && self
                        .filtered_dev_extension_indices
                        .iter()
                        .any(|&ix| &self.dev_extension_entries[ix].id == id)
            }
            Some(SelectedExtension::Remote(id)) => self
                .filtered_remote_extension_indices
                .iter()
                .any(|&ix| &self.remote_extension_entries[ix].id == id),
            None => false,
        };

        if selection_valid {
            return;
        }

        if include_dev && let Some(&dev_ix) = self.filtered_dev_extension_indices.first() {
            self.selected_extension = Some(SelectedExtension::Dev(
                self.dev_extension_entries[dev_ix].id.clone(),
            ));
            return;
        }

        if let Some(&installed_ix) = self.filtered_remote_extension_indices.iter().find(|&&ix| {
            remote_extension_status(&self.remote_extension_entries[ix].id, cx).is_installed()
        }) {
            self.selected_extension = Some(SelectedExtension::Remote(
                self.remote_extension_entries[installed_ix].id.clone(),
            ));
            return;
        }

        if let Some(&remote_ix) = self.filtered_remote_extension_indices.first() {
            self.selected_extension = Some(SelectedExtension::Remote(
                self.remote_extension_entries[remote_ix].id.clone(),
            ));
            return;
        }

        self.selected_extension = None;
    }

    fn scroll_to_top(&mut self, cx: &mut Context<Self>) {
        self.list.set_offset(point(px(0.), px(0.)));
        cx.notify();
    }

    fn fetch_extensions(
        &mut self,
        search: Option<String>,
        provides_filter: Option<BTreeSet<ExtensionProvides>>,
        on_complete: Option<Box<dyn FnOnce(&mut Self, &mut Context<Self>) + Send>>,
        cx: &mut Context<Self>,
    ) {
        self.is_fetching_extensions = true;
        self.fetch_failed = false;
        cx.notify();

        let extension_store = ExtensionStore::global(cx);

        let dev_extensions = extension_store
            .read(cx)
            .dev_extensions()
            .cloned()
            .collect::<Vec<_>>();

        let remote_extensions =
            if let Some(id) = search.as_ref().and_then(|s| s.strip_prefix("id:")) {
                let versions =
                    extension_store.update(cx, |store, cx| store.fetch_extension_versions(id, cx));
                cx.foreground_executor().spawn(async move {
                    let versions = versions.await?;
                    let latest = versions
                        .into_iter()
                        .max_by_key(|v| v.published_at)
                        .context("no extension found")?;
                    Ok(vec![latest])
                })
            } else {
                extension_store.update(cx, |store, cx| {
                    store.fetch_extensions(search.as_deref(), provides_filter.as_ref(), cx)
                })
            };

        self.catalog_request = Some(cx.spawn(async move |this, cx| {
            let dev_extensions = if let Some(search) = search {
                let match_candidates = dev_extensions
                    .iter()
                    .enumerate()
                    .map(|(ix, manifest)| StringMatchCandidate::new(ix, &manifest.name))
                    .collect::<Vec<_>>();

                let matches = match_strings(
                    &match_candidates,
                    &search,
                    false,
                    true,
                    match_candidates.len(),
                    &Default::default(),
                    cx.background_executor().clone(),
                )
                .await;
                matches
                    .into_iter()
                    .map(|mat| dev_extensions[mat.candidate_id].clone())
                    .collect()
            } else {
                dev_extensions
            };

            let fetch_result = remote_extensions.await;

            this.update(cx, |this, cx| {
                cx.notify();
                this.dev_extension_entries = dev_extensions;
                this.is_fetching_extensions = false;

                match fetch_result {
                    Ok(extensions) => {
                        this.fetch_failed = false;
                        this.remote_extension_entries = extensions;
                        this.filter_extension_entries(cx);
                        if let Some(callback) = on_complete {
                            callback(this, cx);
                        }
                    }
                    Err(_) => {
                        this.fetch_failed = true;
                        this.filter_extension_entries(cx);
                        log::warn!("Failed to fetch extension catalog");
                    }
                }
            })
            .log_err();
        }));
    }

    fn render_extensions(
        &mut self,
        range: Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<ExtensionCard> {
        let dev_extension_entries_len = if self.filter.include_dev_extensions() {
            self.filtered_dev_extension_indices.len()
        } else {
            0
        };
        range
            .map(|ix| {
                if ix < dev_extension_entries_len {
                    let dev_ix = self.filtered_dev_extension_indices[ix];
                    let extension = &self.dev_extension_entries[dev_ix];
                    let is_selected = self.selected_extension.as_ref()
                        == Some(&SelectedExtension::Dev(extension.id.clone()));
                    let repository_icon = extension
                        .repository
                        .as_deref()
                        .map(|url| self.get_repository_icon(url));
                    let extension_id = extension.id.clone();
                    let card = ExtensionCard::for_dev(extension.clone(), cx)
                        .selected(is_selected)
                        .on_select(cx.listener(move |this, _, _, cx| {
                            this.selected_extension =
                                Some(SelectedExtension::Dev(extension_id.clone()));
                            cx.notify();
                        }));
                    if let Some(icon) = repository_icon {
                        card.repository_icon(icon)
                    } else {
                        card
                    }
                } else {
                    let extension_ix =
                        self.filtered_remote_extension_indices[ix - dev_extension_entries_len];
                    let extension = &self.remote_extension_entries[extension_ix];
                    self.render_remote_extension(extension, cx)
                }
            })
            .collect()
    }

    fn render_remote_extension(
        &self,
        extension: &ExtensionMetadata,
        cx: &mut Context<Self>,
    ) -> ExtensionCard {
        let repository_icon = self.get_repository_icon(&extension.manifest.repository);
        let is_selected = self.selected_extension.as_ref()
            == Some(&SelectedExtension::Remote(extension.id.clone()));
        let extension_id = extension.id.clone();
        let card = ExtensionCard::for_remote(extension, cx)
            .repository_icon(repository_icon)
            .selected(is_selected)
            .on_select(cx.listener(move |this, _, _, cx| {
                this.selected_extension = Some(SelectedExtension::Remote(extension_id.clone()));
                cx.notify();
            }));
        let this = cx.weak_entity();

        card.context_menu(move |extension_id, authors, window, cx| {
            let this = this.upgrade()?;
            Some(ContextMenu::build(window, cx, |context_menu, window, _| {
                context_menu
                    .entry(
                        ui_text::text!("Install Another Version..."),
                        None,
                        window.handler_for(&this, {
                            let extension_id = extension_id.clone();
                            move |this, window, cx| {
                                this.show_extension_version_list(extension_id.clone(), window, cx)
                            }
                        }),
                    )
                    .entry(ui_text::text!("Copy Extension ID"), None, {
                        let extension_id = extension_id.clone();
                        move |_, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                extension_id.to_string(),
                            ));
                        }
                    })
                    .entry(ui_text::text!("Copy Author Info"), None, move |_, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(authors.to_string()));
                    })
            }))
        })
    }

    fn show_extension_version_list(
        &mut self,
        extension_id: Arc<str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };

        cx.spawn_in(window, async move |this, cx| {
            let extension_versions_task = this.update(cx, |_, cx| {
                let extension_store = ExtensionStore::global(cx);

                extension_store.update(cx, |store, cx| {
                    store.fetch_extension_versions(&extension_id, cx)
                })
            })?;

            let extension_versions = extension_versions_task.await?;

            workspace.update_in(cx, |workspace, window, cx| {
                let fs = workspace.project().read(cx).fs().clone();
                workspace.toggle_modal(window, cx, |window, cx| {
                    let delegate = ExtensionVersionSelectorDelegate::new(
                        fs,
                        cx.entity().downgrade(),
                        extension_versions,
                    );

                    ExtensionVersionSelector::new(delegate, window, cx)
                });
            })?;

            anyhow::Ok(())
        })
        .detach_and_log_err(cx);
    }

    fn render_search(&self, cx: &mut Context<Self>) -> Div {
        let mut key_context = KeyContext::new_with_defaults();
        key_context.add("BufferSearchBar");

        let editor_border = if self.query_contains_error {
            Color::Error.color(cx)
        } else {
            cx.theme().colors().border
        };

        h_flex()
            .key_context(key_context)
            .h_8()
            .min_w(rems_from_px(180_f32))
            .flex_1()
            .pl_1p5()
            .pr_2()
            .gap_2()
            .border_1()
            .border_color(editor_border)
            .rounded_md()
            .child(Icon::new(IconName::MagnifyingGlass).color(Color::Muted))
            .child(self.render_text_input(&self.query_editor, cx))
    }

    fn render_text_input(
        &self,
        editor: &Entity<Editor>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let settings = ThemeSettings::get_global(cx);
        let text_style = TextStyle {
            color: if editor.read(cx).read_only(cx) {
                cx.theme().colors().text_disabled
            } else {
                cx.theme().colors().text
            },
            font_family: settings.ui_font.family.clone(),
            font_features: settings.ui_font.features.clone(),
            font_fallbacks: settings.ui_font.fallbacks.clone(),
            font_size: rems(0.875).into(),
            font_weight: settings.ui_font.weight,
            line_height: relative(1.3),
            ..Default::default()
        };

        EditorElement::new(
            editor,
            EditorStyle {
                background: cx.theme().colors().editor_background,
                local_player: cx.theme().players().local(),
                text: text_style,
                ..Default::default()
            },
        )
    }

    fn on_query_change(
        &mut self,
        _: Entity<Editor>,
        event: &editor::EditorEvent,
        cx: &mut Context<Self>,
    ) {
        if let editor::EditorEvent::Edited { .. } = event {
            self.query_contains_error = false;
            self.refresh_search(cx);
        }
    }

    fn refresh_search(&mut self, cx: &mut Context<Self>) {
        self.fetch_extensions_debounced(
            Some(Box::new(|this, cx| {
                this.scroll_to_top(cx);
            })),
            cx,
        );
        self.refresh_feature_upsells(cx);
    }

    pub fn focus_extension(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_extension = Some(SelectedExtension::Remote(Arc::from(id)));
        self.query_editor.update(cx, |editor, cx| {
            editor.set_text(format!("id:{id}"), window, cx)
        });
        self.refresh_search(cx);
    }

    pub fn change_provides_filter(
        &mut self,
        provides_filter: Option<ExtensionProvides>,
        cx: &mut Context<Self>,
    ) {
        self.provides_filter = provides_filter;
        self.refresh_search(cx);
    }

    fn fetch_extensions_debounced(
        &mut self,
        on_complete: Option<Box<dyn FnOnce(&mut Self, &mut Context<Self>) + Send>>,
        cx: &mut Context<ExtensionsPage>,
    ) {
        self.catalog_request = None;
        self.extension_fetch_task = Some(cx.spawn(async move |this, cx| {
            let search = this
                .update(cx, |this, cx| this.search_query(cx))
                .ok()
                .flatten();

            // Only debounce the fetching of extensions if we have a search
            // query.
            //
            // If the search was just cleared then we can just reload the list
            // of extensions without a debounce, which allows us to avoid seeing
            // an intermittent flash of a "no extensions" state.
            if search.is_some() {
                cx.background_executor()
                    .timer(Duration::from_millis(250))
                    .await;
            };

            this.update(cx, |this, cx| {
                this.fetch_extensions(
                    search,
                    Some(BTreeSet::from_iter(this.provides_filter)),
                    on_complete,
                    cx,
                );
            })
            .ok();
        }));
    }

    pub fn search_query(&self, cx: &mut App) -> Option<String> {
        let search = self.query_editor.read(cx).text(cx);
        if search.trim().is_empty() {
            None
        } else {
            Some(search)
        }
    }

    fn render_empty_state(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let has_search = self.search_query(cx).is_some();

        let message = if self.is_fetching_extensions {
            ui_text::text!("Loading extensions…")
        } else if self.fetch_failed {
            return h_flex();
        } else {
            match self.filter {
                ExtensionFilter::All => {
                    if has_search {
                        ui_text::text!("No extensions that match your search.")
                    } else {
                        ui_text::text!("No extensions.")
                    }
                }
                ExtensionFilter::Installed => {
                    if has_search {
                        ui_text::text!("No installed extensions that match your search.")
                    } else {
                        ui_text::text!("No installed extensions.")
                    }
                }
                ExtensionFilter::NotInstalled => {
                    if has_search {
                        ui_text::text!("No not installed extensions that match your search.")
                    } else {
                        ui_text::text!("No not installed extensions.")
                    }
                }
            }
        };

        h_flex().py_4().gap_1p5().child(Label::new(message))
    }

    fn retry_failed_load(id: Arc<str>, cx: &mut App) {
        cx.update_global::<ExtensionLoadFailures, _>(|failures, _| {
            failures.0.remove(&id);
        });
        let reload = ExtensionStore::global(cx).update(cx, |store, cx| store.reload(Some(id), cx));
        cx.spawn(async move |_| reload.await).detach();
    }

    fn remove_failed_extension(id: Arc<str>, workspace: WeakEntity<Workspace>, cx: &mut App) {
        let uninstall =
            ExtensionStore::global(cx).update(cx, |store, cx| store.uninstall_extension(id, cx));
        cx.spawn(async move |cx| {
            if uninstall.await.is_err() {
                log::error!("Failed to remove extension");
                workspace
                    .update(cx, |workspace, cx| {
                        workspace.show_error(
                            ui_text::text!("Could not remove the extension. Check the extensions directory permissions and try again.").to_string(),
                            cx,
                        );
                    })
                    .log_err();
            }
        })
        .detach();
    }

    fn render_failures(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let store = ExtensionStore::global(cx);
        let index = store.read(cx).installed_extensions();
        let operations = store.read(cx).outstanding_operations();
        let load_failures: Vec<_> = cx
            .global::<ExtensionLoadFailures>()
            .0
            .iter()
            .filter(|id| index.contains_key(*id))
            .map(|id| (id.clone(), operations.contains_key(id)))
            .collect();
        let status = cx.theme().status();

        v_flex()
            .gap_1p5()
            .when(self.fetch_failed, |container| {
                container.child(
                    Banner::new()
                        .severity(Severity::Warning)
                        .wrap_content(true)
                        .child(Label::new(ui_text::text!("Could not load the extension catalog. Check your connection and try again.")))
                        .action_slot(
                            Button::new("retry-extension-catalog", ui_text::text!("Retry"))
                                .disabled(self.is_fetching_extensions)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.fetch_extensions_debounced(None, cx);
                                })),
                        ),
                )
            })
            .children(load_failures.into_iter().map(|(id, busy)| {
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .rounded_md()
                    .border_1()
                    .bg(status.error_background.opacity(0.18))
                    .border_color(status.error_border.opacity(0.55))
                    .child(
                        h_flex()
                            .min_w_0()
                            .flex_1()
                            .items_center()
                            .gap_2()
                            .child(
                                Icon::new(IconName::XCircle)
                                    .size(IconSize::Small)
                                    .color(Color::Error),
                            )
                            .child(
                                Label::new(ui_text::text!(
                                    "{extension} failed to load.",
                                    extension = id.as_ref()
                                ))
                                .size(LabelSize::Small),
                            ),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .gap_1()
                            .child(
                                Button::new(
                                    ("retry-extension-load".into(), SharedString::from(id.clone())),
                                    ui_text::text!("Retry Load"),
                                )
                                .style(ButtonStyle::Outlined)
                                .size(ButtonSize::Compact)
                                .disabled(busy)
                                .on_click({
                                    let id = id.clone();
                                    move |_, _, cx| Self::retry_failed_load(id.clone(), cx)
                                }),
                            )
                            .child(
                                Button::new(
                                    ("remove-failed-extension".into(), SharedString::from(id.clone())),
                                    ui_text::text!("Uninstall"),
                                )
                                .style(ButtonStyle::Outlined)
                                .size(ButtonSize::Compact)
                                .disabled(busy)
                                .on_click({
                                    let id = id.clone();
                                    let workspace = self.workspace.clone();
                                    move |_, _, cx| {
                                        Self::remove_failed_extension(id.clone(), workspace.clone(), cx);
                                    }
                                }),
                            )
                            .child(
                                Button::new(
                                    ("view-failed-extension-log".into(), SharedString::from(id)),
                                    ui_text::text!("View Log"),
                                )
                                .style(ButtonStyle::OutlinedGhost)
                                .size(ButtonSize::Compact)
                                .on_click(|_, window, cx| {
                                    window.dispatch_action(Box::new(workspace::OpenLog), cx);
                                }),
                            ),
                    )
            }))
    }

    fn refresh_feature_upsells(&mut self, cx: &mut Context<Self>) {
        let Some(search) = self.search_query(cx) else {
            self.upsells.clear();
            return;
        };

        if let Some(id) = search.strip_prefix("id:") {
            self.upsells.clear();

            let upsell = match id.to_lowercase().as_str() {
                "ruff" => Some(Feature::ExtensionRuff),
                "basedpyright" => Some(Feature::ExtensionBasedpyright),
                "ty" => Some(Feature::ExtensionTy),
                _ => None,
            };

            if let Some(upsell) = upsell {
                self.upsells.insert(upsell);
            }

            return;
        }

        let search = search.to_lowercase();
        let search_terms = search
            .split_whitespace()
            .map(|term| term.trim())
            .collect::<Vec<_>>();

        for (feature, keywords) in keywords_by_feature() {
            if keywords
                .iter()
                .any(|keyword| search_terms.contains(keyword))
            {
                self.upsells.insert(*feature);
            } else {
                self.upsells.remove(feature);
            }
        }
    }

    fn render_feature_upsell_banner(
        &self,
        label: SharedString,
        docs_url: SharedString,
    ) -> impl IntoElement {
        let docs_url_button = Button::new("open_docs", ui_text::text!("View Documentation"))
            .end_icon(Icon::new(IconName::ArrowUpRight).size(IconSize::Small))
            .on_click(move |_event, _window, cx| cx.open_url(&docs_url));

        div()
            .pt_1()
            .child(
                Banner::new()
                    .severity(Severity::Success)
                    .child(Label::new(label).mt_0p5())
                    .action_slot(docs_url_button),
            )
            .into_any_element()
    }

    fn render_feature_upsells(&self, _cx: &mut Context<Self>) -> impl IntoElement {
        let mut container = v_flex();

        for feature in &self.upsells {
            let banner = match feature {
                Feature::ExtensionBasedpyright => self.render_feature_upsell_banner(
                    ui_text::text!(
                        "Basedpyright (Python language server) support is built-in to Moon!"
                    ),
                    "https://zed.dev/docs/languages/python#basedpyright".into(),
                ),
                Feature::ExtensionRuff => self.render_feature_upsell_banner(
                    ui_text::text!("Ruff (linter for Python) support is built-in to Moon!"),
                    "https://zed.dev/docs/languages/python#code-formatting--linting".into(),
                ),
                Feature::ExtensionTailwind => self.render_feature_upsell_banner(
                    ui_text::text!("Tailwind CSS support is built-in to Moon!"),
                    "https://zed.dev/docs/languages/tailwindcss".into(),
                ),
                Feature::ExtensionTy => self.render_feature_upsell_banner(
                    ui_text::text!("Ty (Python language server) support is built-in to Moon!"),
                    "https://zed.dev/docs/languages/python".into(),
                ),
                Feature::Git => self.render_feature_upsell_banner(
                    ui_text::text!(
                        "Moon comes with basic Git support—more features are coming in the future."
                    ),
                    "https://zed.dev/docs/git".into(),
                ),
                Feature::LanguageBash => self.render_feature_upsell_banner(
                    ui_text::text!("Shell support is built-in to Moon!"),
                    "https://zed.dev/docs/languages/bash".into(),
                ),
                Feature::LanguageC => self.render_feature_upsell_banner(
                    ui_text::text!("C support is built-in to Moon!"),
                    "https://zed.dev/docs/languages/c".into(),
                ),
                Feature::LanguageCpp => self.render_feature_upsell_banner(
                    ui_text::text!("C++ support is built-in to Moon!"),
                    "https://zed.dev/docs/languages/cpp".into(),
                ),
                Feature::LanguageGo => self.render_feature_upsell_banner(
                    ui_text::text!("Go support is built-in to Moon!"),
                    "https://zed.dev/docs/languages/go".into(),
                ),
                Feature::LanguagePython => self.render_feature_upsell_banner(
                    ui_text::text!("Python support is built-in to Moon!"),
                    "https://zed.dev/docs/languages/python".into(),
                ),
                Feature::LanguageReact => self.render_feature_upsell_banner(
                    ui_text::text!("React support is built-in to Moon!"),
                    "https://zed.dev/docs/languages/typescript".into(),
                ),
                Feature::LanguageRust => self.render_feature_upsell_banner(
                    ui_text::text!("Rust support is built-in to Moon!"),
                    "https://zed.dev/docs/languages/rust".into(),
                ),
                Feature::LanguageTypescript => self.render_feature_upsell_banner(
                    ui_text::text!("Typescript support is built-in to Moon!"),
                    "https://zed.dev/docs/languages/typescript".into(),
                ),
                Feature::OpenIn => self.render_feature_upsell_banner(
                    ui_text::text!("Moon supports linking to a source line on GitHub and others."),
                    "https://zed.dev/docs/git#git-integrations".into(),
                ),
            };
            container = container.child(banner);
        }

        container
    }
}

struct DevExtensionRebuildPickerDelegate {
    entries: Vec<Arc<ExtensionManifest>>,
    matches: Vec<StringMatch>,
    selected_index: usize,
}

impl DevExtensionRebuildPickerDelegate {
    fn new(manifests: Vec<Arc<ExtensionManifest>>) -> Self {
        let matches = manifests
            .iter()
            .enumerate()
            .map(|(ix, manifest)| StringMatch {
                candidate_id: ix,
                score: 0.0,
                positions: Vec::new(),
                string: manifest.name.clone(),
            })
            .collect();

        Self {
            entries: manifests,
            matches,
            selected_index: 0,
        }
    }
}

impl PickerDelegate for DevExtensionRebuildPickerDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "dev-extension-rebuild"
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_index = ix;
    }

    fn selected_index_changed(
        &self,
        _ix: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Box<dyn Fn(&mut Window, &mut App) + 'static>> {
        None
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let background = cx.background_executor().clone();
        let candidates = self
            .entries
            .iter()
            .enumerate()
            .map(|(ix, manifest)| StringMatchCandidate::new(ix, manifest.name.as_ref()))
            .collect::<Vec<_>>();

        cx.spawn_in(window, async move |this, cx| {
            let matches = if query.is_empty() {
                candidates
                    .into_iter()
                    .enumerate()
                    .map(|(index, candidate)| StringMatch {
                        candidate_id: index,
                        string: candidate.string,
                        positions: Vec::new(),
                        score: 0.0,
                    })
                    .collect()
            } else {
                match_strings(
                    &candidates,
                    &query,
                    false,
                    true,
                    100,
                    &Default::default(),
                    background,
                )
                .await
            };

            this.update(cx, |this, _cx| {
                this.delegate.matches = matches;
                this.delegate.selected_index = this
                    .delegate
                    .selected_index
                    .min(this.delegate.matches.len().saturating_sub(1));
            })
            .log_err();
        })
    }

    fn confirm(&mut self, _secondary: bool, _window: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(mat) = self.matches.get(self.selected_index) else {
            return;
        };

        let extension_id = self.entries[mat.candidate_id].id.clone();
        ExtensionStore::global(cx).update(cx, |store, cx| {
            store.rebuild_dev_extension(extension_id, cx);
        });

        cx.emit(DismissEvent);
    }

    fn dismissed(&mut self, _window: &mut Window, _cx: &mut Context<Picker<Self>>) {}

    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        Arc::from(ui_text::text!("Rebuild dev extension…").as_str())
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let mat = self.matches.get(ix)?;
        let entry = self.entries.get(mat.candidate_id)?;

        let item = ListItem::new(("dev-extension-list-item", mat.candidate_id))
            .inset(true)
            .spacing(ListItemSpacing::Sparse)
            .toggle_state(selected)
            .child(
                h_flex()
                    .w_full()
                    .py_px()
                    .justify_between()
                    .gap_2()
                    .child(Label::new(entry.name.clone()))
                    .child(
                        Label::new(format!("{} • v{}", entry.id, entry.version))
                            .size(LabelSize::Small)
                            .color(Color::Muted),
                    ),
            );

        Some(item)
    }

    fn no_matches_text(&self, _window: &mut Window, _cx: &mut App) -> Option<SharedString> {
        Some(ui_text::text!("No dev extensions found"))
    }
}

impl ExtensionsPage {
    fn visible_category_filters(&self) -> Vec<ExtensionProvides> {
        let has_category = |category: ExtensionProvides| {
            self.provides_filter == Some(category)
                || self
                    .remote_extension_entries
                    .iter()
                    .any(|extension| extension.manifest.provides.contains(&category))
                || self
                    .dev_extension_entries
                    .iter()
                    .any(|manifest| manifest.provides().contains(&category))
        };

        ExtensionProvides::iter()
            .filter(|provides| match provides {
                ExtensionProvides::Grammars | ExtensionProvides::IndexedDocsProviders => false,
                ExtensionProvides::AgentServers
                | ExtensionProvides::ContextServers
                | ExtensionProvides::SlashCommands => has_category(*provides),
                _ => true,
            })
            .collect()
    }

    fn render_built_in_features_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        let welcome_profile = cx
            .try_global::<workspace::welcome::WelcomeProfile>()
            .map(|profile| (profile.0, profile.1));
        let summary = built_in_profile_summary(welcome_profile);
        let active_profile_id = summary.profile_id;
        let has_switcher = cx
            .try_global::<workspace::welcome::WelcomeProfileSwitcher>()
            .is_some();

        let change_profile_control = if has_switcher {
            let profiles: [(&'static str, &'static str, &'static str); 3] = [
                (
                    "standard",
                    "Standard",
                    "Full IDE with agents, git, and debugger",
                ),
                ("minimal", "Minimal", "Editor, file finder, and search"),
                (
                    "creator",
                    "Creator",
                    "Standard plus plugin kernel inspector",
                ),
            ];
            PopoverMenu::new("change-profile-menu")
                .anchor(Anchor::TopRight)
                .trigger(
                    Button::new("change-profile", ui_text::text!("Change profile…"))
                        .style(ButtonStyle::Outlined)
                        .size(ButtonSize::Medium)
                        .end_icon(
                            Icon::new(IconName::ChevronDown)
                                .size(IconSize::XSmall)
                                .color(Color::Muted),
                        ),
                )
                .menu(move |window, cx| {
                    ContextMenu::build(window, cx, |mut menu, _, cx| {
                        let switcher = cx
                            .try_global::<workspace::welcome::WelcomeProfileSwitcher>()
                            .map(|switcher| switcher.0);
                        for (id, name, description) in profiles {
                            let is_active = active_profile_id == id;
                            menu = menu.custom_entry(
                                move |_window, _cx| {
                                    h_flex()
                                        .w_full()
                                        .gap_2()
                                        .justify_between()
                                        .child(
                                            v_flex()
                                                .min_w_0()
                                                .child(
                                                    Label::new(name).size(LabelSize::Small).weight(
                                                        if is_active {
                                                            FontWeight::MEDIUM
                                                        } else {
                                                            FontWeight::NORMAL
                                                        },
                                                    ),
                                                )
                                                .child(
                                                    Label::new(description)
                                                        .size(LabelSize::XSmall)
                                                        .color(Color::Muted),
                                                ),
                                        )
                                        .when(is_active, |this| {
                                            this.child(
                                                Icon::new(IconName::Check)
                                                    .size(IconSize::Small)
                                                    .color(Color::Accent),
                                            )
                                        })
                                        .when(!is_active, |this| {
                                            this.child(div().w(px(14.)).h(px(14.)).flex_none())
                                        })
                                        .into_any_element()
                                },
                                move |window, cx| {
                                    if !is_active && let Some(switch_profile) = switcher {
                                        switch_profile(id, window, cx);
                                    }
                                },
                            );
                        }
                        menu
                    })
                    .into()
                })
                .into_any_element()
        } else {
            Button::new("change-profile", ui_text::text!("Change profile…"))
                .style(ButtonStyle::Outlined)
                .size(ButtonSize::Medium)
                .on_click(|_event, window, cx| {
                    window.dispatch_action(
                        Box::new(OpenSettingsPage {
                            page: "General".into(),
                            target: Some(OpenSettingsAtTarget::User),
                        }),
                        cx,
                    );
                })
                .into_any_element()
        };

        v_flex()
            .min_w_0()
            .p_4()
            .gap_3()
            .rounded_xl()
            .border_1()
            .border_color(colors.border_variant)
            .bg(colors.panel_background)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .w_full()
                            .gap_2()
                            .justify_between()
                            .items_center()
                            .child(
                                Headline::new(ui_text::text!("Built-in features"))
                                    .size(HeadlineSize::Small),
                            )
                            .child(change_profile_control),
                    )
                    .child(
                        Label::new(ui_text::text!(
                            "Set by the profile ({profile}). They start once with Moon; changing them restarts Moon.",
                            profile = summary.profile_name
                        ))
                        .size(LabelSize::Small)
                        .color(Color::Muted),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap_1p5()
                    .children(summary.features.into_iter().map(|feature| {
                        let status_pill = if feature.enabled {
                            StatusPill::new(ui_text::text!("✓ On")).tone(StatusTone::Success)
                        } else {
                            StatusPill::new(ui_text::text!("Off in this profile"))
                                .tone(StatusTone::Muted)
                        };

                        h_flex()
                            .id(SharedString::from(format!(
                                "built-in-feature-{}",
                                feature.id
                            )))
                            .w_full()
                            .items_center()
                            .justify_between()
                            .gap_2()
                            .px_2p5()
                            .py_2()
                            .rounded_md()
                            .border_1()
                            .border_color(colors.border_variant)
                            .bg(colors.elevated_surface_background.opacity(0.45))
                            .child(
                                v_flex()
                                    .min_w_0()
                                    .flex_1()
                                    .gap_0p5()
                                    .child(
                                        Label::new(feature.name)
                                            .size(LabelSize::Small)
                                            .weight(FontWeight::MEDIUM),
                                    )
                                    .child(
                                        Label::new(feature.description)
                                            .size(LabelSize::XSmall)
                                            .color(Color::Muted)
                                            .truncate(),
                                    ),
                            )
                            .child(status_pill)
                    })),
            )
            .into_any_element()
    }

    fn render_extensions_card(
        &mut self,
        wide: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let border_variant = cx.theme().colors().border_variant;
        let panel_background = cx.theme().colors().panel_background;
        let categories = self.visible_category_filters();

        let mut count = self.filtered_remote_extension_indices.len();
        if self.filter.include_dev_extensions() {
            count += self.filtered_dev_extension_indices.len();
        }

        let list_container = if count == 0 {
            v_flex()
                .w_full()
                .overflow_y_hidden()
                .when(wide, |el| el.flex_1().min_h(px(340.)))
                .when(!wide, |el| el.h(px(360.)))
                .child(self.render_empty_state(cx))
                .into_any_element()
        } else {
            let scroll_handle = self.list.clone();
            let list_element =
                uniform_list("entries", count, cx.processor(Self::render_extensions))
                    .flex_grow_1()
                    .pb_2()
                    .track_scroll(&scroll_handle);
            v_flex()
                .w_full()
                .overflow_y_hidden()
                .when(wide, |el| el.flex_1().min_h(px(340.)))
                .when(!wide, |el| el.h(px(360.)))
                .child(list_element)
                .vertical_scrollbar_for(&scroll_handle, window, cx)
                .into_any_element()
        };

        v_flex()
            .min_w_0()
            .when(wide, |el| el.flex_1())
            .p_4()
            .gap_3()
            .rounded_xl()
            .border_1()
            .border_color(border_variant)
            .bg(panel_background)
            .child(
                h_flex()
                    .w_full()
                    .gap_2()
                    .justify_between()
                    .items_center()
                    .child(Headline::new(ui_text::text!("Extensions")).size(HeadlineSize::Small))
                    .child(
                        Button::new(
                            "install-dev-extension",
                            ui_text::text!("+ Install Dev Extension"),
                        )
                        .style(ButtonStyle::Outlined)
                        .size(ButtonSize::Medium)
                        .on_click(|_event, window, cx| {
                            window.dispatch_action(Box::new(InstallDevExtension), cx)
                        }),
                    ),
            )
            .child(self.render_failures(cx))
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .gap_2()
                    .child(self.render_search(cx))
                    .child(
                        div().child(
                            ToggleButtonGroup::single_row(
                                "filter-buttons",
                                [
                                    ToggleButtonSimple::new(
                                        ui_text::text!("All"),
                                        cx.listener(|this, _event, _, cx| {
                                            this.filter = ExtensionFilter::All;
                                            this.filter_extension_entries(cx);
                                            this.scroll_to_top(cx);
                                        }),
                                    ),
                                    ToggleButtonSimple::new(
                                        ui_text::text!("Installed"),
                                        cx.listener(|this, _event, _, cx| {
                                            this.filter = ExtensionFilter::Installed;
                                            this.filter_extension_entries(cx);
                                            this.scroll_to_top(cx);
                                        }),
                                    ),
                                    ToggleButtonSimple::new(
                                        ui_text::text!("Not Installed"),
                                        cx.listener(|this, _event, _, cx| {
                                            this.filter = ExtensionFilter::NotInstalled;
                                            this.filter_extension_entries(cx);
                                            this.scroll_to_top(cx);
                                        }),
                                    ),
                                ],
                            )
                            .style(ToggleButtonGroupStyle::Outlined)
                            .size(ToggleButtonGroupSize::Custom(rems_from_px(30_f32)))
                            .label_size(LabelSize::Default)
                            .auto_width()
                            .selected_index(match self.filter {
                                ExtensionFilter::All => 0,
                                ExtensionFilter::Installed => 1,
                                ExtensionFilter::NotInstalled => 2,
                            })
                            .into_any_element(),
                        ),
                    ),
            )
            .child(
                h_flex()
                    .id("filter-row")
                    .w_full()
                    .flex_wrap()
                    .gap_1p5()
                    .pb_2()
                    .border_b_1()
                    .border_color(border_variant)
                    .child(
                        Button::new("filter-all-categories", ui_text::text!("All"))
                            .size(ButtonSize::Compact)
                            .when(self.provides_filter.is_none(), |button| {
                                button.style(ButtonStyle::Filled)
                            })
                            .when(self.provides_filter.is_some(), |button| {
                                button.style(ButtonStyle::Subtle)
                            })
                            .toggle_state(self.provides_filter.is_none())
                            .on_click(cx.listener(|this, _event, _, cx| {
                                this.change_provides_filter(None, cx);
                            })),
                    )
                    .children(categories.into_iter().map(|provides| {
                        let label = extension_provides_label(provides);
                        let button_id = SharedString::from(format!("filter-category-{}", label));

                        Button::new(button_id, ui_text::SharedString::new_static(label))
                            .size(ButtonSize::Compact)
                            .style(if self.provides_filter == Some(provides) {
                                ButtonStyle::Filled
                            } else {
                                ButtonStyle::Subtle
                            })
                            .toggle_state(self.provides_filter == Some(provides))
                            .on_click(cx.listener(move |this, _event, _, cx| {
                                this.change_provides_filter(Some(provides), cx);
                            }))
                    })),
            )
            .when(!self.upsells.is_empty(), |el| {
                el.child(self.render_feature_upsells(cx))
            })
            .child(list_container)
            .into_any_element()
    }

    fn render_selected_extension_detail_card(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors();
        let store = ExtensionStore::global(cx).read(cx);

        enum RemoteSelectionStatus {
            NotInstalled,
            Installing,
            Upgrading,
            Installed(Arc<str>),
            Removing,
            OverriddenByDevExtension,
        }

        enum ResolvedSelection<'a> {
            Dev(&'a Arc<ExtensionManifest>),
            Remote {
                metadata: &'a ExtensionMetadata,
                installed_manifest: Option<&'a Arc<ExtensionManifest>>,
                status: RemoteSelectionStatus,
            },
        }

        let resolved = match &self.selected_extension {
            Some(SelectedExtension::Dev(id)) => self
                .dev_extension_entries
                .iter()
                .find(|manifest| &manifest.id == id)
                .or_else(|| store.extension_manifest_for_id(id))
                .map(ResolvedSelection::Dev),
            Some(SelectedExtension::Remote(id)) => self
                .remote_extension_entries
                .iter()
                .find(|entry| &entry.id == id)
                .map(|metadata| {
                    let installed = store.installed_extensions().get(id.as_ref());
                    let status = if installed.is_some_and(|extension| extension.dev) {
                        RemoteSelectionStatus::OverriddenByDevExtension
                    } else {
                        match store.outstanding_operations().get(id.as_ref()) {
                            Some(ExtensionOperation::Install) => RemoteSelectionStatus::Installing,
                            Some(ExtensionOperation::Remove) => RemoteSelectionStatus::Removing,
                            Some(ExtensionOperation::Upgrade) => RemoteSelectionStatus::Upgrading,
                            None => match installed {
                                Some(extension) => RemoteSelectionStatus::Installed(
                                    extension.manifest.version.clone(),
                                ),
                                None => RemoteSelectionStatus::NotInstalled,
                            },
                        }
                    };
                    ResolvedSelection::Remote {
                        metadata,
                        installed_manifest: store.extension_manifest_for_id(id),
                        status,
                    }
                }),
            None => None,
        };

        let Some(resolved) = resolved else {
            return v_flex()
                .w_full()
                .min_w_0()
                .p_4()
                .gap_2()
                .rounded_xl()
                .border_1()
                .border_color(colors.border_variant)
                .bg(colors.panel_background)
                .child(Headline::new(ui_text::text!("Extension details")).size(HeadlineSize::Small))
                .child(
                    Label::new(ui_text::text!(
                        "Select an extension from the list to inspect what it contributes."
                    ))
                    .size(LabelSize::Small)
                    .color(Color::Muted),
                )
                .into_any_element();
        };

        let (id, name, version_label, status_pill, authors, description, repository_url, summary) =
            match resolved {
                ResolvedSelection::Dev(manifest) => {
                    let loaded_themes = store
                        .extension_themes(&manifest.id)
                        .map(|theme| theme.to_string())
                        .collect::<Vec<_>>();
                    let loaded_icon_themes = store
                        .extension_icon_themes(&manifest.id)
                        .map(|theme| theme.to_string())
                        .collect::<Vec<_>>();
                    let summary = summarize_manifest_contributions(
                        manifest,
                        &loaded_themes,
                        &loaded_icon_themes,
                    );
                    (
                        manifest.id.clone(),
                        SharedString::from(manifest.name.clone()),
                        SharedString::from(format!("v{} (dev)", manifest.version)),
                        StatusPill::new(ui_text::text!("Dev extension")).tone(StatusTone::Accent),
                        SharedString::from(manifest.authors.join(", ")),
                        manifest.description.clone().map(SharedString::from),
                        manifest.repository.clone().map(SharedString::from),
                        summary,
                    )
                }
                ResolvedSelection::Remote {
                    metadata,
                    installed_manifest,
                    status,
                } => {
                    let summary = if let Some(manifest) = installed_manifest {
                        let loaded_themes = store
                            .extension_themes(&metadata.id)
                            .map(|theme| theme.to_string())
                            .collect::<Vec<_>>();
                        let loaded_icon_themes = store
                            .extension_icon_themes(&metadata.id)
                            .map(|theme| theme.to_string())
                            .collect::<Vec<_>>();
                        summarize_manifest_contributions(
                            manifest,
                            &loaded_themes,
                            &loaded_icon_themes,
                        )
                    } else {
                        summarize_remote_metadata_contributions(metadata)
                    };

                    let version_label = match &status {
                        RemoteSelectionStatus::Installed(installed_version)
                            if installed_version != &metadata.manifest.version =>
                        {
                            format!(
                                "v{} (v{} installed)",
                                metadata.manifest.version, installed_version
                            )
                        }
                        _ => format!("v{}", metadata.manifest.version),
                    };

                    let status_pill = match &status {
                        RemoteSelectionStatus::Installed(_) => {
                            StatusPill::new(ui_text::text!("Installed")).tone(StatusTone::Success)
                        }
                        RemoteSelectionStatus::Installing => {
                            StatusPill::new(ui_text::text!("Installing…")).tone(StatusTone::Accent)
                        }
                        RemoteSelectionStatus::Upgrading => {
                            StatusPill::new(ui_text::text!("Upgrading…")).tone(StatusTone::Accent)
                        }
                        RemoteSelectionStatus::Removing => {
                            StatusPill::new(ui_text::text!("Removing…")).tone(StatusTone::Warning)
                        }
                        RemoteSelectionStatus::OverriddenByDevExtension => {
                            StatusPill::new(ui_text::text!("Overridden by dev"))
                                .tone(StatusTone::Accent)
                        }
                        RemoteSelectionStatus::NotInstalled => {
                            StatusPill::new(ui_text::text!("Not installed")).tone(StatusTone::Muted)
                        }
                    };

                    (
                        metadata.id.clone(),
                        SharedString::from(metadata.manifest.name.clone()),
                        SharedString::from(version_label),
                        status_pill,
                        SharedString::from(metadata.manifest.authors.join(", ")),
                        metadata
                            .manifest
                            .description
                            .clone()
                            .map(SharedString::from),
                        (!metadata.manifest.repository.is_empty())
                            .then(|| SharedString::from(metadata.manifest.repository.clone())),
                        summary,
                    )
                }
            };

        let repository_icon = repository_url
            .as_deref()
            .map(|url| self.get_repository_icon(url))
            .unwrap_or(IconName::Link);

        v_flex()
            .w_full()
            .min_w_0()
            .p_4()
            .gap_3()
            .rounded_xl()
            .border_1()
            .border_color(colors.border_variant)
            .bg(colors.panel_background)
            .child(
                v_flex()
                    .gap_1()
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("detail-header-{id}")))
                            .w_full()
                            .flex_wrap()
                            .justify_between()
                            .items_center()
                            .gap_2()
                            .child(
                                h_flex()
                                    .min_w_0()
                                    .flex_wrap()
                                    .items_center()
                                    .gap_2()
                                    .child(
                                        Headline::new(ui_text::text!("{name} adds", name = name))
                                            .size(HeadlineSize::Small),
                                    )
                                    .child(
                                        Label::new(version_label)
                                            .size(LabelSize::Small)
                                            .color(Color::Muted),
                                    )
                                    .child(status_pill),
                            )
                            .child(
                                h_flex()
                                    .flex_shrink_0()
                                    .items_center()
                                    .gap_2()
                                    .when(!authors.is_empty(), |el| {
                                        el.child(
                                            h_flex()
                                                .items_center()
                                                .gap_1()
                                                .child(
                                                    Icon::new(IconName::Person)
                                                        .size(IconSize::XSmall)
                                                        .color(Color::Muted),
                                                )
                                                .child(
                                                    Label::new(authors)
                                                        .size(LabelSize::Small)
                                                        .color(Color::Muted),
                                                ),
                                        )
                                    })
                                    .when_some(repository_url, |el, repository_url| {
                                        let tooltip_url = repository_url.clone();
                                        el.child(
                                            Button::new(
                                                SharedString::from(format!(
                                                    "detail-repository-{id}"
                                                )),
                                                ui_text::text!("Repository"),
                                            )
                                            .style(ButtonStyle::Outlined)
                                            .size(ButtonSize::Default)
                                            .start_icon(
                                                Icon::new(repository_icon)
                                                    .size(IconSize::XSmall)
                                                    .color(Color::Muted),
                                            )
                                            .tooltip(move |_, cx| {
                                                Tooltip::with_meta(
                                                    ui_text::text!("Visit Extension Repository"),
                                                    None,
                                                    tooltip_url.clone(),
                                                    cx,
                                                )
                                            })
                                            .on_click(
                                                move |_, _, cx| {
                                                    cx.open_url(&repository_url);
                                                },
                                            ),
                                        )
                                    }),
                            ),
                    )
                    .when_some(description, |el, description| {
                        el.child(
                            Label::new(description)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    }),
            )
            .child(
                v_flex()
                    .w_full()
                    .rounded_md()
                    .border_1()
                    .border_color(colors.border_variant)
                    .bg(colors.elevated_surface_background.opacity(0.35))
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .id("detail-table-header")
                            .w_full()
                            .px_3()
                            .py_1p5()
                            .gap_3()
                            .bg(colors.element_background.opacity(0.65))
                            .child(
                                div().w(px(150.)).flex_shrink_0().child(
                                    Label::new(ui_text::text!("Kind"))
                                        .size(LabelSize::XSmall)
                                        .weight(FontWeight::SEMIBOLD)
                                        .color(Color::Muted),
                                ),
                            )
                            .child(
                                div().w(px(120.)).flex_shrink_0().child(
                                    Label::new(ui_text::text!("Items"))
                                        .size(LabelSize::XSmall)
                                        .weight(FontWeight::SEMIBOLD)
                                        .color(Color::Muted),
                                ),
                            )
                            .child(
                                div().min_w_0().flex_1().child(
                                    Label::new(ui_text::text!("Details"))
                                        .size(LabelSize::XSmall)
                                        .weight(FontWeight::SEMIBOLD)
                                        .color(Color::Muted),
                                ),
                            ),
                    )
                    .when(summary.contributions.is_empty(), |table| {
                        table.child(Divider::horizontal()).child(
                            div().px_3().py_2().child(
                                Label::new(ui_text::text!(
                                    "No contributions declared in this extension."
                                ))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                            ),
                        )
                    })
                    .children(summary.contributions.into_iter().map(|row| {
                        v_flex().w_full().child(Divider::horizontal()).child(
                            h_flex()
                                .w_full()
                                .px_3()
                                .py_2()
                                .gap_3()
                                .items_start()
                                .child(
                                    div().w(px(150.)).flex_shrink_0().child(
                                        Label::new(row.kind)
                                            .size(LabelSize::Small)
                                            .weight(FontWeight::MEDIUM),
                                    ),
                                )
                                .child(
                                    div().w(px(120.)).flex_shrink_0().child(
                                        Label::new(row.items)
                                            .size(LabelSize::Small)
                                            .color(Color::Muted),
                                    ),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .flex_1()
                                        .child(Label::new(row.details).size(LabelSize::Small)),
                                ),
                        )
                    })),
            )
            .child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .pt_0p5()
                    .child(
                        Label::new(ui_text::text!("Capabilities / Permissions:"))
                            .size(LabelSize::Small)
                            .weight(FontWeight::MEDIUM)
                            .color(Color::Muted),
                    )
                    .when(summary.capabilities.is_empty(), |el| {
                        el.child(
                            Label::new(summary.capabilities_note)
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                        )
                    })
                    .when(!summary.capabilities.is_empty(), |el| {
                        el.children(summary.capabilities.into_iter().map(Chip::new))
                    }),
            )
            .into_any_element()
    }
}

impl Render for ExtensionsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let editor_background = cx.theme().colors().editor_background;
        let wide = window.viewport_size().width >= px(960.);
        let built_in_card = self.render_built_in_features_card(cx);
        let extensions_card = self.render_extensions_card(wide, window, cx);
        let detail_card = self.render_selected_extension_detail_card(cx);

        v_flex()
            .id("extensions-page")
            .size_full()
            .overflow_y_scroll()
            .bg(editor_background)
            .child(
                v_flex()
                    .w_full()
                    .p_6()
                    .gap_4()
                    .child(
                        v_flex()
                            .gap_1()
                            .child(
                                Headline::new(ui_text::text!("Extensions and features"))
                                    .size(HeadlineSize::Large),
                            )
                            .child(
                                Label::new(ui_text::text!(
                                    "Built-in features are configured by your active profile. Extensions add languages, themes, tools, and agent capabilities."
                                ))
                                .size(LabelSize::Small)
                                .color(Color::Muted),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .w_full()
                            .gap_4()
                            .when(wide, |el| el.items_stretch())
                            .when(!wide, |el| el.flex_col())
                            .child(
                                div()
                                    .min_w_0()
                                    .when(wide, |el| el.w(relative(0.4)).min_w(px(320.)))
                                    .when(!wide, |el| el.w_full())
                                    .child(built_in_card),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .when(wide, |el| el.flex_1().flex().flex_col())
                                    .when(!wide, |el| el.w_full())
                                    .child(extensions_card),
                            ),
                    )
                    .child(detail_card),
            )
    }
}

impl EventEmitter<ItemEvent> for ExtensionsPage {}

impl Focusable for ExtensionsPage {
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.query_editor.read(cx).focus_handle(cx)
    }
}

impl Item for ExtensionsPage {
    type Event = ItemEvent;

    fn tab_content_text(&self, _detail: usize, _cx: &App) -> SharedString {
        ui_text::text!("Extensions")
    }

    fn show_toolbar(&self) -> bool {
        false
    }

    fn to_item_events(event: &Self::Event, f: &mut dyn FnMut(workspace::item::ItemEvent)) {
        f(*event)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use extension_host::Event;

    #[test]
    fn failed_extension_loads_are_deduplicated_and_uninstall_clears_them() {
        let id: Arc<str> = "broken-fixture".into();
        let mut failures = ExtensionLoadFailures::default();
        failures.apply_event(&Event::ExtensionFailedToLoad(id.clone()));
        failures.apply_event(&Event::ExtensionFailedToLoad(id.clone()));
        failures.apply_event(&Event::ExtensionsUpdated);
        assert_eq!(failures.0, BTreeSet::from([id.clone()]));

        failures.apply_event(&Event::ExtensionUninstalled(id));
        assert!(failures.0.is_empty());
    }

    #[test]
    fn built_in_features_reflect_active_profile() {
        let minimal = built_in_profile_summary(Some(("minimal", &[])));
        assert_eq!(minimal.profile_name, "Minimal");
        assert_eq!(minimal.features.len(), 8);
        assert!(minimal.features[0].enabled); // Editor and languages
        assert!(minimal.features[1].enabled); // Search
        assert!(minimal.features[2..].iter().all(|feature| !feature.enabled));

        let standard = built_in_profile_summary(None);
        assert_eq!(standard.profile_name, "Standard");
        assert!(standard.features[..7].iter().all(|feature| feature.enabled));
        assert!(!standard.features[7].enabled); // Plugin inspector off in Standard

        let creator = built_in_profile_summary(Some((
            "creator",
            &[
                "git",
                "debugger",
                "terminal",
                "agents",
                "previews",
                "kernel-inspector",
            ],
        )));
        assert_eq!(creator.profile_name, "Creator");
        assert!(creator.features.iter().all(|feature| feature.enabled));
    }

    #[test]
    fn manifest_contribution_summary_extracts_all_kinds_and_capabilities() {
        let manifest: ExtensionManifest = serde_json::from_value(serde_json::json!({
            "id": "full-fixture",
            "name": "Full Fixture",
            "version": "1.2.3",
            "schema_version": 1,
            "languages": ["languages/demo"],
            "themes": ["themes/demo.json"],
            "icon_themes": ["icon_themes/demo.json"],
            "snippets": "snippets/demo.json",
            "language_servers": {
                "demo-lsp": {
                    "languages": ["Demo"]
                }
            },
            "debug_adapters": {
                "demo-dap": {}
            },
            "agent_tools": {
                "inspect": {
                    "description": "Inspect state",
                    "input_schema": "schemas/inspect.json",
                    "permission": "execute"
                }
            },
            "slash_commands": {
                "check": {
                    "description": "Run checks"
                }
            },
            "context_providers": {
                "docs": {
                    "description": "Reference docs"
                }
            },
            "acp_agents": {
                "assistant": {
                    "name": "Demo Agent"
                }
            },
            "capabilities": [
                {
                    "kind": "process:exec",
                    "command": "demo-cli",
                    "args": ["--stdio"]
                },
                {
                    "kind": "npm:install",
                    "package": "demo-pkg"
                }
            ]
        }))
        .expect("fixture manifest should parse");

        let summary = summarize_manifest_contributions(
            &manifest,
            &["Demo Dark".to_string()],
            &["Demo Icons".to_string()],
        );

        let kinds = summary
            .contributions
            .iter()
            .map(|row| row.kind)
            .collect::<Vec<_>>();
        assert_eq!(
            kinds,
            vec![
                "Languages",
                "Language Servers",
                "Themes",
                "Icon Themes",
                "Debug Adapters",
                "Snippets",
                "Slash commands",
                "@ context",
                "Agent tools",
                "Agents (ACP)",
            ]
        );
        assert_eq!(summary.contributions[1].details, "demo-lsp (Demo)");
        assert_eq!(summary.contributions[2].details, "Demo Dark");
        assert_eq!(summary.contributions[3].details, "Demo Icons");
        assert_eq!(summary.contributions[8].details, "inspect (execute)");
        assert_eq!(summary.contributions[9].details, "Demo Agent");
        assert_eq!(
            summary.capabilities,
            vec![
                "process:exec demo-cli --stdio".to_string(),
                "npm:install demo-pkg".to_string(),
            ]
        );
        assert_eq!(summary.capabilities_note, "Declared in extension.toml");
    }

    #[test]
    fn manifest_contribution_summary_reports_no_special_permissions_when_empty() {
        let manifest: ExtensionManifest = serde_json::from_value(serde_json::json!({
            "id": "theme-only",
            "name": "Theme Only",
            "version": "0.1.0",
            "schema_version": 1,
            "themes": ["themes/simple.json"]
        }))
        .expect("theme manifest should parse");

        let summary = summarize_manifest_contributions(&manifest, &[], &[]);
        assert_eq!(summary.contributions.len(), 1);
        assert_eq!(summary.contributions[0].kind, "Themes");
        assert!(summary.capabilities.is_empty());
        assert_eq!(
            summary.capabilities_note,
            "No special process permissions declared"
        );
    }

    #[test]
    fn remote_metadata_contribution_summary_is_truthful_without_manifest() {
        let metadata = ExtensionMetadata {
            id: "remote-fixture".into(),
            manifest: cloud_api_types::ExtensionApiManifest {
                name: "Remote Fixture".to_string(),
                version: "0.4.0".into(),
                description: Some("Remote extension".to_string()),
                authors: vec!["Moon".to_string()],
                repository: "https://example.com/repo".to_string(),
                schema_version: Some(1),
                wasm_api_version: None,
                provides: BTreeSet::from([
                    ExtensionProvides::Languages,
                    ExtensionProvides::LanguageServers,
                    ExtensionProvides::ContextServers,
                ]),
            },
            published_at: Default::default(),
            download_count: 42,
        };

        let summary = summarize_remote_metadata_contributions(&metadata);
        assert_eq!(summary.contributions.len(), 3);
        assert!(
            summary
                .contributions
                .iter()
                .all(|row| row.items == "Declared")
        );
        assert!(summary.capabilities.is_empty());
        assert_eq!(
            summary.capabilities_note,
            "Install extension to inspect declared capabilities from extension.toml"
        );
    }
}
