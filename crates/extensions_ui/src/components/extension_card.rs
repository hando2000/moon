use std::{collections::BTreeSet, sync::Arc};

use cloud_api_types::{ExtensionApiManifest, ExtensionMetadata, ExtensionProvides};
use extension::{ExtensionManifest, SchemaVersion};
use extension_host::{ExtensionOperation, ExtensionStore};
use gpui::{Anchor, ElementId, Entity, Point, SharedString, prelude::*};
use num_format::{Locale, ToFormattedString};
use release_channel::ReleaseChannel;
use ui::{Chip, ContextMenu, PopoverMenu, Tooltip, prelude::*};

type ContextMenuBuilder = Box<
    dyn Fn(Arc<str>, SharedString, &mut Window, &mut App) -> Option<Entity<ContextMenu>> + 'static,
>;
type ExtensionCardActions = [Option<Button>; 3];

fn extension_status(extension_id: &str, extension_store: &ExtensionStore) -> ExtensionStatus {
    match extension_store.outstanding_operations().get(extension_id) {
        Some(ExtensionOperation::Install) => ExtensionStatus::Installing,
        Some(ExtensionOperation::Remove) => ExtensionStatus::Removing,
        Some(ExtensionOperation::Upgrade) => ExtensionStatus::Upgrading,
        None => match extension_store.installed_extensions().get(extension_id) {
            Some(extension) => ExtensionStatus::Installed(extension.manifest.version.clone()),
            None => ExtensionStatus::NotInstalled,
        },
    }
}

pub(crate) fn remote_extension_status(extension_id: &str, cx: &App) -> ExtensionStatus {
    let extension_store = ExtensionStore::global(cx).read(cx);
    if extension_store
        .installed_extensions()
        .get(extension_id)
        .is_some_and(|extension| extension.dev)
    {
        ExtensionStatus::OverriddenByDevExtension
    } else {
        extension_status(extension_id, extension_store)
    }
}

#[derive(Clone)]
pub(crate) enum ExtensionStatus {
    NotInstalled,
    Installing,
    Upgrading,
    Installed(Arc<str>),
    Removing,
    OverriddenByDevExtension,
}

impl ExtensionStatus {
    pub fn disables_actions(&self) -> bool {
        matches!(
            self,
            Self::Installing | Self::Upgrading | Self::Removing | Self::OverriddenByDevExtension
        )
    }

    pub fn is_installed(&self) -> bool {
        matches!(self, Self::Installed(_) | Self::Upgrading | Self::Removing)
    }
}

struct ExtensionCardDetails {
    id: Arc<str>,
    name: SharedString,
    version: Arc<str>,
    description: Option<SharedString>,
    authors: SharedString,
    repository_url: Option<SharedString>,
    repository_icon: IconName,
    provided_features: Vec<&'static str>,
    source: ExtensionCardSource,
}

#[derive(Clone)]
enum ExtensionCardSource {
    Dev,
    Remote {
        status: ExtensionStatus,
        download_count: u64,
    },
}

impl ExtensionCardSource {
    fn installed_version(&self, latest_version: &Arc<str>) -> Option<Arc<str>> {
        match self {
            Self::Remote {
                status: ExtensionStatus::Installed(installed_version),
                ..
            } if installed_version != latest_version => Some(installed_version.clone()),
            _ => None,
        }
    }

    fn download_count(&self) -> Option<u64> {
        match self {
            Self::Remote { download_count, .. } => Some(*download_count),
            Self::Dev => None,
        }
    }

    fn is_dev(&self) -> bool {
        matches!(self, Self::Dev)
    }

    fn is_overridden(&self) -> bool {
        matches!(
            self,
            Self::Remote {
                status: ExtensionStatus::OverriddenByDevExtension,
                ..
            }
        )
    }
}

#[derive(IntoElement, RegisterComponent)]
pub struct ExtensionCard {
    details: ExtensionCardDetails,
    actions: ExtensionCardActions,
    context_menu: Option<ContextMenuBuilder>,
    selected: bool,
    on_select: Option<Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static>>,
}

impl ExtensionCard {
    pub fn for_dev(extension: Arc<ExtensionManifest>, cx: &App) -> Self {
        let extension_store = ExtensionStore::global(cx).read(cx);
        let status = extension_status(&extension.id, extension_store);
        Self::dev::<true>(extension, status)
    }

    pub fn for_remote(extension: &ExtensionMetadata, cx: &App) -> Self {
        let status = remote_extension_status(&extension.id, cx);
        Self::remote::<true>(extension, status, cx)
    }

    fn dev<const ENABLE_HANDLERS: bool>(
        extension: Arc<ExtensionManifest>,
        status: ExtensionStatus,
    ) -> Self {
        let actions = Self::actions_for_dev_extension::<ENABLE_HANDLERS>(&extension, &status);
        let mut provided_features = provided_feature_labels(extension.provides());
        let agent = extension.agent_contributions();
        if !agent.acp_agents.is_empty() && !provided_features.contains(&"Agents (ACP)") {
            provided_features.push("Agents (ACP)");
        }
        if !agent.agent_tools.is_empty() && !provided_features.contains(&"Agent Tools") {
            provided_features.push("Agent Tools");
        }
        if !agent.slash_commands.is_empty() && !provided_features.contains(&"Slash Commands") {
            provided_features.push("Slash Commands");
        }
        if !agent.context_providers.is_empty() && !provided_features.contains(&"@ Context") {
            provided_features.push("@ Context");
        }

        let details = ExtensionCardDetails {
            id: extension.id.clone(),
            name: extension.name.clone().into(),
            version: extension.version.clone(),
            description: extension.description.clone().map(Into::into),
            authors: extension.authors.join(", ").into(),
            repository_url: extension.repository.clone().map(Into::into),
            repository_icon: IconName::Link,
            provided_features,
            source: ExtensionCardSource::Dev,
        };

        Self {
            details,
            actions,
            context_menu: None,
            selected: false,
            on_select: None,
        }
    }

    fn remote<const ENABLE_HANDLERS: bool>(
        extension: &ExtensionMetadata,
        status: ExtensionStatus,
        cx: &App,
    ) -> Self {
        let actions = Self::actions_for_remote_extension::<ENABLE_HANDLERS>(extension, &status, cx);
        let details = ExtensionCardDetails {
            id: extension.id.clone(),
            name: extension.manifest.name.clone().into(),
            version: extension.manifest.version.clone(),
            description: extension.manifest.description.clone().map(Into::into),
            authors: extension.manifest.authors.join(", ").into(),
            repository_url: Some(extension.manifest.repository.clone().into()),
            repository_icon: IconName::Link,
            provided_features: provided_feature_labels(extension.manifest.provides.iter().copied()),
            source: ExtensionCardSource::Remote {
                status,
                download_count: extension.download_count,
            },
        };

        Self {
            details,
            actions,
            context_menu: None,
            selected: false,
            on_select: None,
        }
    }

    fn button_id(extension_id: &Arc<str>, operation: ExtensionOperation) -> ElementId {
        (SharedString::from(extension_id.clone()), operation as usize).into()
    }

    fn uninstall_button<const ENABLE_HANDLERS: bool>(extension_id: &Arc<str>) -> Button {
        Button::new(
            Self::button_id(extension_id, ExtensionOperation::Remove),
            ui_text::text!("Uninstall"),
        )
        .when(ENABLE_HANDLERS, |button| {
            button.on_click({
                let extension_id = extension_id.clone();
                move |_, _, cx| {
                    ExtensionStore::global(cx).update(cx, |store, cx| {
                        store
                            .uninstall_extension(extension_id.clone(), cx)
                            .detach_and_log_err(cx);
                    });
                }
            })
        })
    }

    fn actions_for_dev_extension<const ENABLE_HANDLERS: bool>(
        extension: &Arc<ExtensionManifest>,
        status: &ExtensionStatus,
    ) -> ExtensionCardActions {
        let rebuild = Button::new(
            SharedString::from(format!("rebuild-{}", extension.id)),
            ui_text::text!("Rebuild"),
        )
        .color(Color::Accent)
        .disabled(status.disables_actions())
        .when(ENABLE_HANDLERS, |button| {
            button.on_click({
                let extension_id = extension.id.clone();
                move |_, _, cx| {
                    ExtensionStore::global(cx).update(cx, |store, cx| {
                        store.rebuild_dev_extension(extension_id.clone(), cx)
                    });
                }
            })
        });
        let uninstall = Self::uninstall_button::<ENABLE_HANDLERS>(&extension.id)
            .color(Color::Accent)
            .disabled(status.disables_actions());
        [Some(rebuild), Some(uninstall), None]
    }

    fn install_button<const ENABLE_HANDLERS: bool>(extension_id: &Arc<str>) -> Button {
        Button::new(
            Self::button_id(extension_id, ExtensionOperation::Install),
            ui_text::text!("Install"),
        )
        .style(ButtonStyle::Tinted(ui::TintColor::Accent))
        .start_icon(
            Icon::new(IconName::Download)
                .size(IconSize::Small)
                .color(Color::Muted),
        )
        .when(ENABLE_HANDLERS, |button| {
            button.on_click({
                let extension_id = extension_id.clone();
                move |_, _, cx| {
                    ExtensionStore::global(cx).update(cx, |store, cx| {
                        store.install_latest_extension(extension_id.clone(), cx)
                    });
                }
            })
        })
    }

    fn actions_for_remote_extension<const ENABLE_HANDLERS: bool>(
        extension: &ExtensionMetadata,
        status: &ExtensionStatus,
        cx: &App,
    ) -> ExtensionCardActions {
        match status {
            ExtensionStatus::OverriddenByDevExtension
            | ExtensionStatus::NotInstalled
            | ExtensionStatus::Installing => [
                None,
                None,
                Some(
                    Self::install_button::<ENABLE_HANDLERS>(&extension.id)
                        .disabled(status.disables_actions()),
                ),
            ],
            ExtensionStatus::Upgrading | ExtensionStatus::Removing => {
                let uninstall = Self::uninstall_button::<ENABLE_HANDLERS>(&extension.id)
                    .style(ButtonStyle::OutlinedGhost)
                    .disabled(status.disables_actions());
                let upgrade = matches!(status, ExtensionStatus::Upgrading).then(|| {
                    Button::new(
                        Self::button_id(&extension.id, ExtensionOperation::Upgrade),
                        ui_text::text!("Upgrade"),
                    )
                    .disabled(status.disables_actions())
                });
                [upgrade, None, Some(uninstall)]
            }
            ExtensionStatus::Installed(installed_version) => {
                let uninstall = Self::uninstall_button::<ENABLE_HANDLERS>(&extension.id)
                    .style(ButtonStyle::OutlinedGhost);
                let upgrade = (installed_version != &extension.manifest.version).then(|| {
                    let is_compatible = extension_host::is_version_compatible(
                        ReleaseChannel::global(cx),
                        extension,
                    );
                    Button::new(
                        Self::button_id(&extension.id, ExtensionOperation::Upgrade),
                        ui_text::text!("Upgrade"),
                    )
                    .style(ButtonStyle::Tinted(ui::TintColor::Accent))
                    .when(!is_compatible, |button| {
                        button.tooltip({
                            let version = extension.manifest.version.clone();
                            move |_, cx| {
                                Tooltip::simple(
                                    ui_text::text!(
                                        "v{version} is not compatible with this version of Moon.",
                                        version = version
                                    ),
                                    cx,
                                )
                            }
                        })
                    })
                    .disabled(!is_compatible)
                    .when(ENABLE_HANDLERS, |button| {
                        button.on_click({
                            let extension_id = extension.id.clone();
                            let version = extension.manifest.version.clone();
                            move |_, _, cx| {
                                ExtensionStore::global(cx).update(cx, |store, cx| {
                                    store
                                        .upgrade_extension(
                                            extension_id.clone(),
                                            version.clone(),
                                            cx,
                                        )
                                        .detach_and_log_err(cx)
                                });
                            }
                        })
                    })
                });
                [upgrade, None, Some(uninstall)]
            }
        }
    }

    pub fn repository_icon(mut self, icon: IconName) -> Self {
        self.details.repository_icon = icon;
        self
    }

    pub fn context_menu(
        mut self,
        builder: impl Fn(Arc<str>, SharedString, &mut Window, &mut App) -> Option<Entity<ContextMenu>>
        + 'static,
    ) -> Self {
        self.context_menu = Some(Box::new(builder));
        self
    }

    pub fn selected(mut self, selected: bool) -> Self {
        self.selected = selected;
        self
    }

    pub fn on_select(
        mut self,
        handler: impl Fn(&gpui::ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_select = Some(Box::new(handler));
        self
    }
}

fn provided_feature_labels(
    provides: impl IntoIterator<Item = ExtensionProvides>,
) -> Vec<&'static str> {
    provides
        .into_iter()
        .filter(|provides| !matches!(provides, ExtensionProvides::IndexedDocsProviders))
        .map(extension_provides_label)
        .collect()
}

pub(crate) fn extension_provides_label(provides: ExtensionProvides) -> &'static str {
    match provides {
        ExtensionProvides::Themes => "Themes",
        ExtensionProvides::IconThemes => "Icon Themes",
        ExtensionProvides::Languages => "Languages",
        ExtensionProvides::Grammars => "Grammars",
        ExtensionProvides::LanguageServers => "Language Servers",
        ExtensionProvides::ContextServers => "MCP Servers",
        ExtensionProvides::AgentServers => "Agent Servers",
        ExtensionProvides::SlashCommands => "Slash Commands",
        ExtensionProvides::IndexedDocsProviders => "Indexed Docs Providers",
        ExtensionProvides::Snippets => "Snippets",
        ExtensionProvides::DebugAdapters => "Debug Adapters",
    }
}

fn preview_dev_card(extension: Arc<ExtensionManifest>, status: ExtensionStatus) -> ExtensionCard {
    ExtensionCard::dev::<false>(extension, status)
}

fn preview_remote_card(
    extension: &ExtensionMetadata,
    status: ExtensionStatus,
    cx: &App,
) -> ExtensionCard {
    ExtensionCard::remote::<false>(extension, status, cx)
}

impl Component for ExtensionCard {
    fn scope() -> ComponentScope {
        ComponentScope::DataDisplay
    }

    fn description() -> &'static str {
        "A card that displays an extension's details, installation state, and available actions."
    }

    fn preview(_window: &mut Window, cx: &mut App) -> AnyElement {
        fn remote_extension(
            id: &'static str,
            name: &'static str,
            version: &'static str,
            description: &'static str,
            download_count: u64,
            provides: impl IntoIterator<Item = ExtensionProvides>,
        ) -> ExtensionMetadata {
            ExtensionMetadata {
                id: id.into(),
                manifest: ExtensionApiManifest {
                    name: name.to_owned(),
                    version: version.into(),
                    description: Some(description.to_owned()),
                    authors: vec!["Zed Industries".to_owned()],
                    repository: "https://github.com/zed-industries/zed".to_owned(),
                    schema_version: Some(1),
                    wasm_api_version: None,
                    provides: BTreeSet::from_iter(provides),
                },
                published_at: Default::default(),
                download_count,
            }
        }

        fn dev_extension() -> Arc<ExtensionManifest> {
            Arc::new(ExtensionManifest {
                id: "preview-dev-theme".into(),
                name: "Local Theme".to_owned(),
                version: "0.1.0".into(),
                schema_version: SchemaVersion::ZERO,
                description: Some("A locally installed extension under development.".to_owned()),
                repository: Some("https://github.com/zed-industries/zed".to_owned()),
                authors: vec!["Extension Developer".to_owned()],
                lib: Default::default(),
                themes: Vec::new(),
                icon_themes: Vec::new(),
                languages: Vec::new(),
                grammars: Default::default(),
                language_servers: Default::default(),
                snippets: None,
                capabilities: Vec::new(),
                debug_adapters: Default::default(),
                debug_locators: Default::default(),
                language_model_providers: Default::default(),
                agent: Default::default(),
            })
        }

        let examples = vec![
            single_example(
                "Available to Install",
                preview_remote_card(
                    &remote_extension(
                        "preview-toml",
                        "TOML",
                        "0.6.2",
                        "TOML language support.",
                        482_391,
                        [ExtensionProvides::Languages],
                    ),
                    ExtensionStatus::NotInstalled,
                    cx,
                )
                .into_any_element(),
            ),
            single_example(
                "Installed",
                preview_remote_card(
                    &remote_extension(
                        "preview-python",
                        "Python",
                        "0.5.1",
                        "Python language support powered by basedpyright.",
                        1_284_613,
                        [
                            ExtensionProvides::Languages,
                            ExtensionProvides::LanguageServers,
                        ],
                    ),
                    ExtensionStatus::Installed("0.5.1".into()),
                    cx,
                )
                .into_any_element(),
            ),
            single_example(
                "Update Available",
                preview_remote_card(
                    &remote_extension(
                        "preview-rust",
                        "Rust",
                        "0.4.0",
                        "Rust language support powered by rust-analyzer.",
                        2_947_028,
                        [
                            ExtensionProvides::Languages,
                            ExtensionProvides::LanguageServers,
                        ],
                    ),
                    ExtensionStatus::Installed("0.3.1".into()),
                    cx,
                )
                .into_any_element(),
            ),
            single_example(
                "Development Extension",
                preview_dev_card(dev_extension(), ExtensionStatus::Installed("0.1.0".into()))
                    .into_any_element(),
            ),
            single_example(
                "Overridden by Development Extension",
                preview_remote_card(
                    &remote_extension(
                        "preview-overridden-theme",
                        "Local Theme",
                        "1.3.0",
                        "The published version of a locally developed extension.",
                        36_512,
                        [ExtensionProvides::Themes],
                    ),
                    ExtensionStatus::OverriddenByDevExtension,
                    cx,
                )
                .into_any_element(),
            ),
        ];

        div()
            .w_128()
            .child(example_group(examples).vertical())
            .into_any_element()
    }
}

impl RenderOnce for ExtensionCard {
    fn render(self, _window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self {
            details,
            actions,
            context_menu,
            selected,
            on_select,
        } = self;
        let ExtensionCardDetails {
            id,
            name,
            version,
            description,
            authors,
            repository_url,
            repository_icon,
            provided_features,
            source,
        } = details;
        let installed_version = source.installed_version(&version);
        let download_count = source.download_count();
        let is_dev = source.is_dev();
        let is_overridden = source.is_overridden();
        let kind = if is_dev { "dev" } else { "remote" };
        let card_id = SharedString::from(format!("extension-card-{kind}-{id}"));
        let repository_button_id = SharedString::from(format!("repository-{kind}-{id}"));
        let context_menu_button_id = SharedString::from(format!("more-{kind}-{id}"));
        let context_menu_extension_id = id;
        let context_menu_authors = authors.clone();
        let colors = cx.theme().colors();
        let card_bg = if selected {
            colors.element_selected.opacity(0.45)
        } else {
            colors.elevated_surface_background.opacity(0.5)
        };
        let card_border = if selected {
            colors.border_selected
        } else {
            colors.border_variant
        };
        let hover_bg = colors.element_hover;
        let hover_border = colors.border;
        let overridden_bg = colors.elevated_surface_background.alpha(0.8);

        div().w_full().pb_2().child(
            v_flex()
                .id(card_id)
                .relative()
                .w_full()
                .h(rems_from_px(100_f32))
                .p_2p5()
                .gap_1()
                .bg(card_bg)
                .border_1()
                .border_color(card_border)
                .rounded_md()
                .when(!selected && on_select.is_some(), |card| {
                    card.hover(move |style| style.bg(hover_bg).border_color(hover_border))
                })
                .when_some(on_select, |card, on_select| {
                    card.cursor_pointer()
                        .on_click(move |event, window, cx| on_select(event, window, cx))
                })
                .child(
                    h_flex()
                        .gap_2()
                        .justify_between()
                        .child(
                            h_flex()
                                .flex_1()
                                .flex_wrap()
                                .min_w_0()
                                .gap_2()
                                .child(Headline::new(name).size(HeadlineSize::Small))
                                .child(
                                    Headline::new(if is_dev {
                                        ui_text::text!("v{version} (dev)", version = version)
                                            .to_string()
                                    } else {
                                        format!("v{version}")
                                    })
                                    .size(HeadlineSize::XSmall)
                                    .color(Color::Muted),
                                )
                                .children(installed_version.map(|installed_version| {
                                    Headline::new(ui_text::text!(
                                        "(v{installed_version} installed)",
                                        installed_version = installed_version
                                    ))
                                    .size(HeadlineSize::XSmall)
                                }))
                                .when(!provided_features.is_empty(), |parent| {
                                    parent.child(h_flex().flex_wrap().gap_1().children(
                                        provided_features.into_iter().map(|label| {
                                            Chip::new(ui_text::SharedString::new_static(label))
                                        }),
                                    ))
                                }),
                        )
                        .child(
                            h_flex()
                                .flex_shrink_0()
                                .gap_1()
                                .children(actions.into_iter().flatten()),
                        ),
                )
                .child(
                    h_flex()
                        .gap_2()
                        .justify_between()
                        .children(description.map(|description| {
                            Label::new(description)
                                .size(LabelSize::Small)
                                .color(Color::Default)
                                .truncate()
                        }))
                        .children(download_count.map(|download_count| {
                            Label::new(ui_text::text!(
                                "Downloads: {count}",
                                count = download_count.to_formatted_string(&Locale::en)
                            ))
                            .size(LabelSize::Small)
                        })),
                )
                .child(
                    h_flex()
                        .min_w_0()
                        .w_full()
                        .justify_between()
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap_1()
                                .child(
                                    Icon::new(IconName::Person)
                                        .size(IconSize::XSmall)
                                        .color(Color::Muted),
                                )
                                .child(
                                    Label::new(authors)
                                        .size(LabelSize::Small)
                                        .color(Color::Muted)
                                        .truncate(),
                                ),
                        )
                        .child(
                            h_flex()
                                .gap_1()
                                .flex_shrink_0()
                                .when_some(repository_url, |this, repository_url| {
                                    let repository_url_for_tooltip = repository_url.clone();
                                    this.child(
                                        IconButton::new(repository_button_id, repository_icon)
                                            .icon_size(IconSize::Small)
                                            .tooltip(move |_, cx| {
                                                Tooltip::with_meta(
                                                    ui_text::text!("Visit Extension Repository"),
                                                    None,
                                                    repository_url_for_tooltip.clone(),
                                                    cx,
                                                )
                                            })
                                            .on_click(move |_, _, cx| {
                                                cx.open_url(&repository_url);
                                            }),
                                    )
                                })
                                .when_some(context_menu, |this, context_menu| {
                                    this.child(
                                        PopoverMenu::new(context_menu_button_id.clone())
                                            .trigger(
                                                IconButton::new(
                                                    context_menu_button_id,
                                                    IconName::Ellipsis,
                                                )
                                                .icon_size(IconSize::Small),
                                            )
                                            .anchor(Anchor::TopRight)
                                            .offset(Point {
                                                x: px(0.0),
                                                y: px(2.0),
                                            })
                                            .menu(move |window, cx| {
                                                context_menu(
                                                    context_menu_extension_id.clone(),
                                                    context_menu_authors.clone(),
                                                    window,
                                                    cx,
                                                )
                                            }),
                                    )
                                }),
                        ),
                )
                .when(is_overridden, |card| {
                    card.child(
                        h_flex()
                            .absolute()
                            .top_0()
                            .left_0()
                            .block_mouse_except_scroll()
                            .cursor_default()
                            .size_full()
                            .justify_center()
                            .bg(overridden_bg)
                            .child(Label::new(ui_text::text!("Overridden by dev extension."))),
                    )
                }),
        )
    }
}
