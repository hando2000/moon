use super::*;

pub(crate) struct FoundationReady;
pub(crate) struct CoreEditorReady;
pub(crate) struct IdeFeaturesReady;

pub(crate) const BOOTSTRAP_FOUNDATION_KEY: SharedServiceKey<FoundationReady> =
    SharedServiceKey::new("moon.bootstrap.foundation_ready");
pub(crate) const BOOTSTRAP_FS_KEY: SharedServiceKey<dyn Fs> = SharedServiceKey::new("moon.fs");
pub(crate) const BOOTSTRAP_CLIENT_KEY: SharedServiceKey<Client> =
    SharedServiceKey::new("moon.client");
pub(crate) const BOOTSTRAP_LANGUAGES_KEY: SharedServiceKey<LanguageRegistry> =
    SharedServiceKey::new("moon.language_registry");
pub(crate) const BOOTSTRAP_NODE_RUNTIME_KEY: SharedServiceKey<NodeRuntime> =
    SharedServiceKey::new("moon.node_runtime");
pub(crate) const BOOTSTRAP_EXTENSION_HOST_PROXY_KEY: SharedServiceKey<ExtensionHostProxy> =
    SharedServiceKey::new("moon.extension_host_proxy");
pub(crate) const BOOTSTRAP_USER_STORE_KEY: ForegroundServiceKey<UserStore> =
    ForegroundServiceKey::new("moon.user_store");
pub(crate) const BOOTSTRAP_WORKSPACE_STORE_KEY: ForegroundServiceKey<WorkspaceStore> =
    ForegroundServiceKey::new("moon.workspace_store");
pub(crate) const BOOTSTRAP_APP_STATE_KEY: SharedServiceKey<AppState> =
    SharedServiceKey::new("moon.app_state");
pub(crate) const BOOTSTRAP_CORE_EDITOR_KEY: SharedServiceKey<CoreEditorReady> =
    SharedServiceKey::new("moon.bootstrap.core_editor_ready");
pub(crate) const BOOTSTRAP_IDE_FEATURES_KEY: SharedServiceKey<IdeFeaturesReady> =
    SharedServiceKey::new("moon.bootstrap.ide_features_ready");

// Lives here rather than in snippet_provider so that `project`, which depends on
// snippet_provider, doesn't pull in `extension` and, through it, `dap`.
struct SnippetRegistryProxy {
    snippet_registry: Arc<snippet_provider::SnippetRegistry>,
}

impl extension::ExtensionSnippetProxy for SnippetRegistryProxy {
    fn register_snippet(&self, path: &PathBuf, snippet_contents: &str) -> Result<()> {
        self.snippet_registry
            .register_snippets(path, snippet_contents)
    }
}

fn initialize_startup_themes(fs: Arc<dyn Fs>, cx: &mut App) {
    theme_settings::init(theme::LoadThemes::All(Box::new(Assets)), cx);
    eager_load_active_theme_and_icon_theme(fs, cx);
}

pub(crate) struct BootstrapInputs {
    pub(crate) runtime_profile: DesktopProfile,
    pub(crate) app_db: db::AppDatabase,
    pub(crate) app_version: semver::Version,
    pub(crate) app_commit_sha: Option<AppCommitSha>,
    pub(crate) fs: Arc<RealFs>,
    pub(crate) user_keymap_file_rx: futures::channel::mpsc::UnboundedReceiver<String>,
    pub(crate) user_keymap_watcher: Task<()>,
    pub(crate) git_hosting_provider_registry: Arc<GitHostingProviderRegistry>,
    pub(crate) open_listener: OpenListener,
    pub(crate) shell_env_loaded_rx: oneshot::Receiver<()>,
    pub(crate) session: Task<Session>,
}

pub(crate) fn bootstrap_stage_manifests() -> [PluginManifest; 5] {
    [
        PluginManifest::new(
            PluginId::new_static("moon.bootstrap.foundation"),
            gpui::SharedString::new_static("Moon Bootstrap: Foundation"),
        )
        .provides_shared(&BOOTSTRAP_FOUNDATION_KEY)
        .provides_shared(&BOOTSTRAP_FS_KEY)
        .with_reloadable(false),
        PluginManifest::new(
            PluginId::new_static("moon.bootstrap.extensions_and_languages"),
            gpui::SharedString::new_static("Moon Bootstrap: Extensions & Languages"),
        )
        .requires_shared(&BOOTSTRAP_FOUNDATION_KEY)
        .requires_shared(&BOOTSTRAP_FS_KEY)
        .provides_shared(&BOOTSTRAP_EXTENSION_HOST_PROXY_KEY)
        .provides_shared(&BOOTSTRAP_CLIENT_KEY)
        .provides_shared(&BOOTSTRAP_LANGUAGES_KEY)
        .provides_shared(&BOOTSTRAP_NODE_RUNTIME_KEY)
        .provides_foreground(&BOOTSTRAP_USER_STORE_KEY)
        .provides_foreground(&BOOTSTRAP_WORKSPACE_STORE_KEY)
        .with_reloadable(false),
        PluginManifest::new(
            PluginId::new_static("moon.bootstrap.app_state_and_project"),
            gpui::SharedString::new_static("Moon Bootstrap: AppState & Project"),
        )
        .requires_shared(&BOOTSTRAP_FS_KEY)
        .requires_shared(&BOOTSTRAP_EXTENSION_HOST_PROXY_KEY)
        .requires_shared(&BOOTSTRAP_CLIENT_KEY)
        .requires_shared(&BOOTSTRAP_LANGUAGES_KEY)
        .requires_shared(&BOOTSTRAP_NODE_RUNTIME_KEY)
        .requires_foreground(&BOOTSTRAP_USER_STORE_KEY)
        .requires_foreground(&BOOTSTRAP_WORKSPACE_STORE_KEY)
        .provides_shared(&BOOTSTRAP_APP_STATE_KEY)
        .with_reloadable(false),
        PluginManifest::new(
            PluginId::new_static("moon.bootstrap.theme_and_core_editor"),
            gpui::SharedString::new_static("Moon Bootstrap: Theme & Core Editor"),
        )
        .requires_shared(&BOOTSTRAP_APP_STATE_KEY)
        .requires_shared(&BOOTSTRAP_EXTENSION_HOST_PROXY_KEY)
        .provides_shared(&BOOTSTRAP_CORE_EDITOR_KEY)
        .with_reloadable(false),
        PluginManifest::new(
            PluginId::new_static("moon.bootstrap.ide_and_agent_features"),
            gpui::SharedString::new_static("Moon Bootstrap: IDE & Agent Features"),
        )
        .requires_shared(&BOOTSTRAP_APP_STATE_KEY)
        .requires_shared(&BOOTSTRAP_CORE_EDITOR_KEY)
        .provides_shared(&BOOTSTRAP_IDE_FEATURES_KEY)
        .with_reloadable(false),
    ]
}

pub(crate) fn register_bootstrap_plugins(
    registry: &PluginRegistry,
    inputs: BootstrapInputs,
) -> std::result::Result<(), moon_kernel::KernelError> {
    let [
        foundation_manifest,
        extensions_manifest,
        app_state_manifest,
        core_editor_manifest,
        ide_features_manifest,
    ] = bootstrap_stage_manifests();

    let BootstrapInputs {
        runtime_profile,
        app_db,
        app_version,
        app_commit_sha,
        fs,
        user_keymap_file_rx,
        user_keymap_watcher,
        git_hosting_provider_registry,
        open_listener,
        shell_env_loaded_rx,
        session,
    } = inputs;

    registry.register(LegacyInitPlugin::new(
        foundation_manifest,
        move |plugin_context, cx| {
            cx.set_global(app_db);
            let db_trusted_paths =
                match workspace::WorkspaceDb::global(cx).fetch_trusted_worktrees() {
                    Ok(trusted_paths) => trusted_paths,
                    Err(e) => {
                        log::error!("Failed to do initial trusted worktrees fetch: {e:#}");
                        HashMap::default()
                    }
                };
            trusted_worktrees::init(db_trusted_paths, cx);
            menu::init();
            moon_actions::init();

            release_channel::init(app_version, cx);
            gpui_tokio::init(cx);
            if let Some(app_commit_sha) = app_commit_sha {
                AppCommitSha::set_global(app_commit_sha, cx);
            }
            settings::init(cx);
            zlog_settings::init(cx);
            moon::watch_settings_files(fs.clone(), cx);
            handle_keymap_file_changes(user_keymap_file_rx, user_keymap_watcher, cx);

            let user_agent = format!(
                "Moon/{} ({}; {})",
                AppVersion::global(cx),
                std::env::consts::OS,
                std::env::consts::ARCH
            );
            let proxy_url = ProxySettings::get_global(cx).proxy_url();
            let http = {
                let _guard = Tokio::handle(cx).enter();

                ReqwestClient::proxy_and_user_agent(proxy_url, &user_agent)
                    .expect("could not start HTTP client")
            };
            cx.set_http_client(Arc::new(http));

            let fs_trait: Arc<dyn Fs> = fs;
            <dyn Fs>::set_global(fs_trait.clone(), cx);

            GitHostingProviderRegistry::set_global(git_hosting_provider_registry, cx);
            git_hosting_providers::init(cx);

            OpenListener::set_global(cx, open_listener);

            plugin_context.provide_shared(&BOOTSTRAP_FS_KEY, fs_trait)?;
            plugin_context.provide_shared(&BOOTSTRAP_FOUNDATION_KEY, Arc::new(FoundationReady))?;
            Ok(())
        },
    ))?;

    registry.register(LegacyInitPlugin::new(
        extensions_manifest,
        move |plugin_context, cx| {
            let fs = plugin_context.shared(&BOOTSTRAP_FS_KEY)?;
            extension::init(cx);
            let extension_host_proxy = ExtensionHostProxy::global(cx);

            let client = Client::production(cx);
            cx.set_http_client(client.http_client());
            let mut languages = LanguageRegistry::new(cx.background_executor().clone());
            languages.set_language_server_download_dir(paths::languages_dir().clone());
            let languages = Arc::new(languages);
            let (mut tx, rx) = watch::channel(None);
            let node_settings_subscription = cx.observe_global::<SettingsStore>(move |cx| {
                let settings = &ProjectSettings::get_global(cx).node;
                let options = NodeBinaryOptions {
                    allow_path_lookup: !settings.ignore_system_version,
                    // TODO: Expose this setting
                    allow_binary_download: true,
                    use_paths: settings.path.as_ref().map(|node_path| {
                        let node_path = PathBuf::from(shellexpand::tilde(node_path).as_ref());
                        let npm_path = settings
                            .npm_path
                            .as_ref()
                            .map(|path| PathBuf::from(shellexpand::tilde(&path).as_ref()));
                        (
                            node_path.clone(),
                            npm_path.unwrap_or_else(|| {
                                let base_path = PathBuf::new();
                                node_path.parent().unwrap_or(&base_path).join("npm")
                            }),
                        )
                    }),
                };
                tx.send(Some(options)).log_err();
            });
            plugin_context
                .effects()
                .retain_subscription(node_settings_subscription);
            ui::on_new_scrollbars::<SettingsStore>(cx);

            let node_runtime =
                NodeRuntime::new(client.http_client(), Some(shell_env_loaded_rx), rx);

            if runtime_profile.includes(FeatureGroup::Debugger) {
                debug_adapter_extension::init(extension_host_proxy.clone(), cx);
            }
            languages::init(languages.clone(), fs, node_runtime.clone(), cx);
            let user_store = cx.new(|cx| UserStore::new(client.clone(), cx));
            let workspace_store = cx.new(|cx| WorkspaceStore::new(cx));

            language_extension::init(
                language_extension::LspAccess::ViaWorkspaces({
                    let workspace_store = workspace_store.clone();
                    Arc::new(move |cx: &mut App| {
                        workspace_store.update(cx, |workspace_store, cx| {
                            Ok(workspace_store
                                .workspaces()
                                .filter_map(|weak| weak.upgrade())
                                .map(|workspace: gpui::Entity<workspace::Workspace>| {
                                    workspace.read(cx).project().read(cx).lsp_store()
                                })
                                .collect())
                        })
                    })
                }),
                extension_host_proxy.clone(),
                languages.clone(),
            );

            Client::set_global(client.clone(), cx);

            plugin_context
                .provide_shared(&BOOTSTRAP_EXTENSION_HOST_PROXY_KEY, extension_host_proxy)?;
            plugin_context.provide_shared(&BOOTSTRAP_CLIENT_KEY, client)?;
            plugin_context.provide_shared(&BOOTSTRAP_LANGUAGES_KEY, languages)?;
            plugin_context.provide_shared(&BOOTSTRAP_NODE_RUNTIME_KEY, Arc::new(node_runtime))?;
            plugin_context.provide_foreground(&BOOTSTRAP_USER_STORE_KEY, user_store)?;
            plugin_context.provide_foreground(&BOOTSTRAP_WORKSPACE_STORE_KEY, workspace_store)?;
            Ok(())
        },
    ))?;

    registry.register(LegacyInitPlugin::new(
        app_state_manifest,
        move |plugin_context, cx| {
            let fs = plugin_context.shared(&BOOTSTRAP_FS_KEY)?;
            let client = plugin_context.shared(&BOOTSTRAP_CLIENT_KEY)?;
            let languages = plugin_context.shared(&BOOTSTRAP_LANGUAGES_KEY)?;
            let node_runtime = plugin_context.shared(&BOOTSTRAP_NODE_RUNTIME_KEY)?;
            let extension_host_proxy =
                plugin_context.shared(&BOOTSTRAP_EXTENSION_HOST_PROXY_KEY)?;
            let user_store = plugin_context.foreground(&BOOTSTRAP_USER_STORE_KEY)?;
            let workspace_store = plugin_context.foreground(&BOOTSTRAP_WORKSPACE_STORE_KEY)?;

            moon::init(cx);
            #[cfg(target_os = "macos")]
            moon::move_to_applications::init(cx);
            project::Project::init(&client, cx);
            // Projects keep breakpoints in every profile; the debugger feature group turns on
            // debug sessions before any window opens.
            project_debugger::init(false, cx);

            let session = cx.foreground_executor().block_on(session);
            let app_session = cx.new(|cx| AppSession::new(session, cx));

            let app_state = Arc::new(AppState {
                languages,
                client: client.clone(),
                user_store,
                fs,
                build_window_options,
                workspace_store,
                node_runtime: (*node_runtime).clone(),
                session: app_session,
            });
            AppState::set_global(app_state.clone(), cx);

            auto_update::init(client, cx);
            auto_update_ui::init(cx);
            reliability::init(app_state.workspace_store.clone(), cx);
            if runtime_profile.includes(FeatureGroup::Extensions) {
                if runtime_profile.includes(FeatureGroup::Agents) {
                    plugin_extension_agents::init(cx).log_err();
                }
                extension_host::init(
                    extension_host_proxy,
                    app_state.fs.clone(),
                    app_state.client.clone(),
                    app_state.node_runtime.clone(),
                    cx,
                );
            }

            plugin_context.provide_shared(&BOOTSTRAP_APP_STATE_KEY, app_state)?;
            Ok(())
        },
    ))?;

    registry.register(LegacyInitPlugin::new(
        core_editor_manifest,
        move |plugin_context, cx| {
            let app_state = plugin_context.shared(&BOOTSTRAP_APP_STATE_KEY)?;
            let extension_host_proxy =
                plugin_context.shared(&BOOTSTRAP_EXTENSION_HOST_PROXY_KEY)?;

            initialize_startup_themes(app_state.fs.clone(), cx);
            theme_extension::init(
                extension_host_proxy.clone(),
                ThemeRegistry::global(cx),
                cx.background_executor().clone(),
            );
            command_palette::init(cx);
            moon::remote_debug::init(cx);
            snippet_provider::init(cx);
            extension_host_proxy.register_snippet_proxy(SnippetRegistryProxy {
                snippet_registry: snippet_provider::SnippetRegistry::global(cx),
            });

            recent_projects::init(cx);
            dev_container::init(cx);

            load_embedded_fonts(cx);
            #[cfg(target_os = "linux")]
            prewarm_fonts(cx);

            editor::init(cx);
            image_viewer::init(cx);
            diagnostics::init(cx);

            workspace::init(app_state, cx);
            ui_prompt::init(cx);

            plugin_context.provide_shared(&BOOTSTRAP_CORE_EDITOR_KEY, Arc::new(CoreEditorReady))?;
            Ok(())
        },
    ))?;

    registry.register(LegacyInitPlugin::new(
        ide_features_manifest,
        move |plugin_context, cx| {
            let app_state = plugin_context.shared(&BOOTSTRAP_APP_STATE_KEY)?;

            go_to_line::init(cx);
            file_finder::init(cx);
            tab_switcher::init(cx);
            project_panel::init(cx);
            snippets_ui::init(cx);
            search::init(cx);
            encoding_selector::init(cx);
            language_selector::init(cx);
            line_ending_selector::init(cx);
            theme_selector::init(cx);
            settings_profile_selector::init(cx);
            title_bar::init(cx);
            onboarding::init(cx);
            let profile = runtime_profile.kernel_profile();
            settings_ui::set_runtime_profile(profile.id, profile.feature_tags, cx);
            settings_ui::init(cx);
            keymap_editor::init(cx);
            inspector_ui::init(app_state.clone(), cx);
            json_schema_store::init(cx);

            let settings_observer_subscription = cx.observe_global::<SettingsStore>({
                let http = app_state.client.http_client();
                move |cx| {
                    for &mut window in cx.windows().iter_mut() {
                        let background_appearance = cx.theme().window_background_appearance();
                        window
                            .update(cx, |_, window, _| {
                                window.set_background_appearance(background_appearance)
                            })
                            .ok();
                    }

                    cx.set_text_rendering_mode(
                        match WorkspaceSettings::get_global(cx).text_rendering_mode {
                            settings::TextRenderingMode::PlatformDefault => {
                                gpui::TextRenderingMode::PlatformDefault
                            }
                            settings::TextRenderingMode::Subpixel => {
                                gpui::TextRenderingMode::Subpixel
                            }
                            settings::TextRenderingMode::Grayscale => {
                                gpui::TextRenderingMode::Grayscale
                            }
                        },
                    );

                    let new_host = &client::ClientSettings::get_global(cx).server_url;
                    if &http.base_url() != new_host {
                        http.set_base_url(new_host);
                    }
                }
            });
            plugin_context
                .effects()
                .retain_subscription(settings_observer_subscription);

            app_state.languages.set_theme(cx.theme().clone());
            let theme_observer_subscription = cx.observe_global::<GlobalTheme>({
                let languages = app_state.languages.clone();
                move |cx| {
                    languages.set_theme(cx.theme().clone());
                }
            });
            plugin_context
                .effects()
                .retain_subscription(theme_observer_subscription);

            let fs = app_state.fs.clone();
            load_user_themes_in_background(fs.clone(), cx);
            watch_themes(fs.clone(), cx);
            #[cfg(debug_assertions)]
            watch_languages(fs, app_state.languages.clone(), cx);

            let menus = app_menus(cx);
            cx.set_menus(menus);

            initialize_workspace(app_state, cx);

            plugin_context
                .provide_shared(&BOOTSTRAP_IDE_FEATURES_KEY, Arc::new(IdeFeaturesReady))?;
            Ok(())
        },
    ))?;

    Ok(())
}

/// A one-way feature that a feature group starts after every bootstrap stage.
pub(crate) struct Feature {
    pub(crate) id: &'static str,
    pub(crate) start: fn(&mut App),
}

const fn feature(id: &'static str, start: fn(&mut App)) -> Feature {
    Feature { id, start }
}

/// The IDE features of `group`, each started as its own plugin. Agents are not listed: their
/// crates register reversible plugins of their own.
pub(crate) fn ide_features(group: FeatureGroup) -> &'static [Feature] {
    // `const` keeps each list static: function pointers are not promoted on their own.
    match group {
        FeatureGroup::Agents => &[],
        FeatureGroup::Terminal => const { &[feature("terminal", terminal_view::init)] },
        FeatureGroup::Git => const { &[feature("git", git_ui::init)] },
        FeatureGroup::Debugger => {
            const {
                &[
                    feature("debug-sessions", |cx| {
                        dap_adapters::init(cx);
                        project_debugger::init(true, cx);
                    }),
                    feature("debugger-ui", debugger_ui::init),
                    feature("debugger-tools", debugger_tools::init),
                ]
            }
        }
        FeatureGroup::CodeNavigation => {
            const {
                &[
                    feature("outline", outline::init),
                    feature("call-hierarchy", call_hierarchy::init),
                    feature("project-symbols", project_symbols::init),
                    feature("outline-panel", outline_panel::init),
                    feature("tasks", tasks_ui::init),
                    feature("lsp-locations", lsp_locations::init),
                    feature("lsp-command-selector", lsp_command_selector::init),
                    feature("toolchain-selector", toolchain_selector::init),
                    feature("language-tools", language_tools::init),
                ]
            }
        }
        FeatureGroup::Previews => {
            const {
                &[
                    feature("markdown-preview", markdown_preview::init),
                    feature("tabular-data-preview", tabular_data_preview::init),
                    feature("svg-preview", svg_preview::init),
                ]
            }
        }
        FeatureGroup::Extensions => const { &[feature("extensions-ui", extensions_ui::init)] },
        FeatureGroup::KernelInspector => {
            const { &[feature("kernel-inspector", moon::kernel_inspector::init)] }
        }
    }
}

pub(crate) fn feature_manifest(group: FeatureGroup, feature: &Feature) -> PluginManifest {
    PluginManifest::new(
        PluginId(gpui::SharedString::from(format!(
            "moon.feature.{}.{}",
            group.id(),
            feature.id
        ))),
        gpui::SharedString::from(format!("Moon Feature: {} / {}", group.id(), feature.id)),
    )
    .requires_shared(&BOOTSTRAP_IDE_FEATURES_KEY)
    .with_reloadable(false)
}

/// Starts the profile's feature groups once every bootstrap stage is active, so that windows
/// open only once they are in place. A feature that fails to start is logged and left out, and
/// the rest of Moon still opens.
pub(crate) fn start_feature_groups(
    registry: &PluginRegistry,
    runtime_profile: DesktopProfile,
    agent_shell_env_rx: oneshot::Receiver<()>,
    cx: &mut App,
) {
    let mut welcome = workspace::welcome::WelcomeFeatures::default();
    let mut agent_shell_env_rx = Some(agent_shell_env_rx);
    for group in runtime_profile.feature_groups() {
        for feature in ide_features(group) {
            let start = feature.start;
            let manifest = feature_manifest(group, feature);
            let plugin_id = manifest.id.clone();
            let result = registry
                .register(LegacyInitPlugin::new(manifest, move |_, cx| {
                    start(cx);
                    Ok(())
                }))
                .and_then(|()| registry.activate_plugin(&plugin_id, cx).map(drop));
            if let Err(error) = result {
                log::error!("feature {plugin_id} failed to start: {error}");
            } else {
                match group {
                    FeatureGroup::Git => welcome.git = true,
                    FeatureGroup::Extensions => welcome.extensions = true,
                    _ => {}
                }
            }
        }
        if group == FeatureGroup::Agents {
            start_agents(agent_shell_env_rx.take(), cx);
            welcome.agents = !agent_spi::agent_registry(cx).descriptors().is_empty();
        }
    }
    cx.set_global(workspace::welcome::WelcomeProfile(
        runtime_profile.kernel_profile().id,
        runtime_profile.kernel_profile().feature_tags,
    ));
    cx.set_global(workspace::welcome::WelcomeProfileSwitcher(
        crate::moon::runtime_profiles::switch_runtime_profile,
    ));
    cx.set_global(welcome);
}

fn start_agents(agent_shell_env_rx: Option<oneshot::Receiver<()>>, cx: &mut App) {
    type StartAgent = fn(&mut App) -> anyhow::Result<()>;
    let cli_agents: [(&str, StartAgent); 4] = [
        ("Claude Code", |cx| Ok(plugin_agent_claude::init(cx)?)),
        ("Codex", |cx| Ok(plugin_agent_codex::init(cx)?)),
        ("OpenCode", |cx| Ok(plugin_agent_opencode::init(cx)?)),
        ("Antigravity", |cx| Ok(plugin_agent_antigravity::init(cx)?)),
    ];
    let log_failure = |name: &str, result: anyhow::Result<()>| {
        if let Err(error) = result {
            log::error!("{name} failed to start: {error:#}");
        }
    };
    for (name, start) in cli_agents {
        log_failure(name, start(cx));
    }
    agent_chat::init(agent_shell_env_rx, cx);
    log_failure("IDE agent tools", plugin_ide_agent_tools::init(cx));
    log_failure("native agent", plugin_agent_native_dsh::init(cx));
    refresh_settings_agent_providers(cx);
    if let Some(changes) = agent_spi::agent_registry_changes(cx) {
        cx.observe(&changes, |_, cx| refresh_settings_agent_providers(cx))
            .detach();
    }
}

fn refresh_settings_agent_providers(cx: &mut App) {
    let providers = agent_spi::agent_registry(cx)
        .descriptors()
        .into_iter()
        .map(|descriptor| settings_ui::AgentProviderMetadata {
            id: descriptor.id.as_str().to_owned().into(),
            display_name: descriptor.display_name,
            icon: Some(descriptor.icon),
            brand_rgb: descriptor.brand_rgb,
            install_hint: descriptor.install_hint.map(gpui::SharedString::new_static),
            install_command: descriptor
                .install_command
                .map(gpui::SharedString::new_static),
        })
        .collect();
    settings_ui::set_agent_providers(providers, check_settings_agent, cx);
}

fn check_settings_agent(id: &str, cx: &mut App) -> Task<settings_ui::AgentCheckReport> {
    use settings_ui::{AgentAvailability, AgentCheckReport};
    let profile = agent_spi::AgentProfileId::new(id);
    let Some(descriptor) = agent_spi::agent_registry(cx).get(&profile) else {
        return Task::ready(AgentCheckReport {
            availability: AgentAvailability::Unregistered,
            executable_path: None,
            binary_version: None,
        });
    };
    cx.background_spawn(async move {
        let harness = (descriptor.harness_factory)();
        let executable_path = harness.executable_path();
        let (availability, binary_version) = if executable_path.is_some() {
            let binary_version = harness
                .model_context()
                .log_err()
                .flatten()
                .and_then(|context| context.binary_version)
                .map(gpui::SharedString::from);
            (AgentAvailability::ExecutableFound, binary_version)
        } else if !harness.installed() {
            (AgentAvailability::MissingExecutable, None)
        } else {
            (AgentAvailability::NotVerified, None)
        };
        AgentCheckReport {
            availability,
            executable_path: executable_path
                .map(|path| gpui::SharedString::from(path.to_string_lossy().into_owned())),
            binary_version,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    async fn startup_preserves_selected_theme_and_font_size(cx: &mut TestAppContext) {
        fn start_with_settings(cx: &TestAppContext, fs: Arc<dyn Fs>, database: db::AppDatabase) {
            cx.update(|cx| {
                cx.set_global(database);
                settings::init(cx);
                moon::watch_settings_files(fs.clone(), cx);
                initialize_startup_themes(fs, cx);
            });
            cx.run_until_parked();
        }

        let settings_path = paths::settings_file();
        let settings_content = r#"{"theme":"One Light","buffer_font_size":15}"#;
        let fs = fs::FakeFs::new(cx.executor());
        fs.atomic_write(settings_path.clone(), settings_content.into())
            .await
            .expect("write the settings fixture");
        let database = db::AppDatabase::test_new();

        for launch in ["first launch", "relaunch"] {
            let startup = cx.new_app();
            start_with_settings(&startup, fs.clone(), db::AppDatabase(database.0.clone()));

            let persisted = fs.load(settings_path).await.expect("read saved settings");
            assert_eq!(persisted, settings_content, "{launch}");
            startup.read(|cx| {
                assert_eq!(cx.theme().name.as_ref(), "One Light", "{launch}");
                assert_eq!(
                    theme::theme_settings(cx).buffer_font_size(cx),
                    gpui::px(15.0),
                    "{launch}"
                );
            });
        }

        let startup = cx.new_app();
        start_with_settings(
            &startup,
            fs::FakeFs::new(cx.executor()),
            db::AppDatabase::test_new(),
        );
        startup.read(|cx| {
            assert_eq!(cx.theme().name.as_ref(), "Moon Light");
        });
    }

    #[test]
    fn profile_flag_wins_over_the_environment_and_defaults_to_standard() {
        assert_eq!(
            runtime_profile_from(None, None),
            Ok(DesktopProfile::Standard)
        );
        assert_eq!(
            runtime_profile_from(None, Some("creator".into())),
            Ok(DesktopProfile::Creator)
        );
        assert_eq!(
            runtime_profile_from(Some(DesktopProfile::Minimal), Some("creator".into())),
            Ok(DesktopProfile::Minimal)
        );
        assert_eq!(
            runtime_profile_from(None, Some("  ".into())),
            Ok(DesktopProfile::Standard)
        );
        assert!(
            runtime_profile_from(None, Some("fast".into()))
                .is_err_and(|error| error.starts_with("MOON_PROFILE: unknown profile"))
        );
    }

    #[test]
    fn profile_flag_parses_on_the_command_line() {
        let args = Args::try_parse_from(["moon", "--profile", "minimal", "notes.md"]).unwrap();
        assert_eq!(args.profile, Some(DesktopProfile::Minimal));
        assert_eq!(args.paths_or_urls, ["notes.md"]);
        assert_eq!(Args::try_parse_from(["moon"]).unwrap().profile, None);
        for rejected in ["headless-server", "agent-focus", "bogus"] {
            assert!(
                Args::try_parse_from(["moon", "--profile", rejected]).is_err(),
                "{rejected} is not a desktop profile"
            );
        }
    }

    #[gpui::test]
    fn each_profile_activates_its_feature_groups_after_the_bootstrap_stages(
        cx: &mut TestAppContext,
    ) {
        for profile in [
            DesktopProfile::Standard,
            DesktopProfile::Minimal,
            DesktopProfile::Creator,
        ] {
            let registry = PluginRegistry::new();
            let stages = bootstrap_stage_manifests();
            let last_stage = stages.len() - 1;
            for (index, manifest) in stages.into_iter().enumerate() {
                registry
                    .register(LegacyInitPlugin::new(manifest, move |plugin_context, _| {
                        if index == last_stage {
                            plugin_context.provide_shared(
                                &BOOTSTRAP_IDE_FEATURES_KEY,
                                Arc::new(IdeFeaturesReady),
                            )?;
                        }
                        Ok(())
                    }))
                    .unwrap();
            }
            for group in profile.feature_groups() {
                for feature in ide_features(group) {
                    registry
                        .register(LegacyInitPlugin::new(
                            feature_manifest(group, feature),
                            |_, _| Ok(()),
                        ))
                        .unwrap();
                }
            }

            let activated = cx.update(|cx| registry.activate_all(cx)).unwrap();
            let features = activated
                .iter()
                .skip(5)
                .map(|id| id.as_str().to_owned())
                .collect::<Vec<_>>();
            let expected = profile
                .feature_groups()
                .into_iter()
                .flat_map(|group| {
                    ide_features(group)
                        .iter()
                        .map(move |feature| format!("moon.feature.{}.{}", group.id(), feature.id))
                })
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(
                features.len(),
                expected.len(),
                "{profile}: feature ids are unique"
            );
            assert_eq!(
                features
                    .into_iter()
                    .collect::<std::collections::BTreeSet<_>>(),
                expected,
                "{profile}"
            );
            assert_eq!(
                activated.get(4).map(|id| id.as_str()),
                Some("moon.bootstrap.ide_and_agent_features"),
                "{profile}: features start after every bootstrap stage"
            );
        }
        assert!(
            FeatureGroup::ALL
                .into_iter()
                .filter(|group| *group != FeatureGroup::Agents)
                .all(|group| !ide_features(group).is_empty()),
            "every IDE feature group starts at least one feature"
        );
    }

    #[gpui::test]
    fn bootstrap_dag_resolves_canonical_stage_order_from_reverse_registration(
        cx: &mut TestAppContext,
    ) {
        let registry = PluginRegistry::new();
        let manifests = bootstrap_stage_manifests();
        let executed_order = Arc::new(Mutex::new(Vec::<String>::new()));

        for manifest in manifests.into_iter().rev() {
            let executed_order = executed_order.clone();
            let id_string = manifest.id.as_str().to_owned();
            registry
                .register(LegacyInitPlugin::new(manifest, move |_, _| {
                    executed_order.lock().push(id_string);
                    Ok(())
                }))
                .unwrap();
        }

        let activated = cx.update(|cx| registry.activate_all(cx)).unwrap();
        let expected = vec![
            "moon.bootstrap.foundation",
            "moon.bootstrap.extensions_and_languages",
            "moon.bootstrap.app_state_and_project",
            "moon.bootstrap.theme_and_core_editor",
            "moon.bootstrap.ide_and_agent_features",
        ];
        assert_eq!(
            activated.iter().map(|id| id.as_str()).collect::<Vec<_>>(),
            expected
        );
        assert_eq!(*executed_order.lock(), expected);
    }
}
