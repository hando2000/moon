// Disable command line from opening on release mode
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod args;
mod bootstrap;
#[cfg(all(feature = "egress-test", debug_assertions))]
mod egress_test;
mod moon;
mod open_requests;
mod reliability;
mod themes_and_fonts;
#[cfg(test)]
mod visual_cards;

use anyhow::{Context as _, Result};
use clap::Parser;
use cli::FORCE_CLI_MODE_ENV_VAR_NAME;
use client::{Client, ProxySettings, UserStore};
use collections::HashMap;
use db::kvp::KeyValueStore;
use editor::Editor;
use extension::ExtensionHostProxy;
use fs::{Fs, RealFs};
use futures::{FutureExt, StreamExt, channel::oneshot};
use git::GitHostingProviderRegistry;
use git_ui::clone::clone_and_open;
use gpui::{
    App, AppContext, Application, AsyncApp, QuitMode, SharedString, Task, TaskExt,
    UpdateGlobal as _, WeakEntity, Window,
};
use gpui_platform;

use gpui_tokio::Tokio;
use language::LanguageRegistry;
use onboarding::{FIRST_OPEN, show_onboarding_view};
use project_panel::ProjectPanel;
use remote::RemoteConnectionOptions;
use reqwest_client::ReqwestClient;

use assets::Assets;
use moon::{
    OpenListener, OpenRequest, RawOpenRequest, app_menus, build_window_options,
    derive_paths_with_position, handle_cli_connection, handle_keymap_file_changes,
    initialize_workspace, open_paths_with_positions,
    runtime_profiles::{DesktopProfile, FeatureGroup},
};
use moon_kernel::{
    ForegroundServiceKey, LegacyInitPlugin, PluginId, PluginManifest, PluginRegistry,
    SharedServiceKey,
};
use node_runtime::{NodeBinaryOptions, NodeRuntime};
use parking_lot::Mutex;
use project::{project_settings::ProjectSettings, trusted_worktrees};
use recent_projects::{RemoteSettings, open_remote_project};
use release_channel::{AppCommitSha, AppVersion, ReleaseChannel};
use session::{AppSession, Session};
use settings::{Settings, SettingsStore, watch_config_file};
use std::{
    cell::RefCell,
    env,
    io::{self, IsTerminal},
    path::{Path, PathBuf},
    process,
    rc::Rc,
    sync::{Arc, LazyLock},
};
use theme::{ActiveTheme, GlobalTheme, ThemeRegistry};
use theme_settings::load_user_theme;
use util::ResultExt;
use uuid::Uuid;
use workspace::{
    AppState, MultiWorkspace, SerializedWorkspaceLocation, SessionWorkspace, Toast, WorkspaceDb,
    WorkspaceSettings, WorkspaceStore, notifications::NotificationId, restore_multiworkspace,
};

use crate::args::*;
use crate::bootstrap::{
    BOOTSTRAP_APP_STATE_KEY, BootstrapInputs, register_bootstrap_plugins, start_feature_groups,
};
use crate::moon::{OpenRequestKind, eager_load_active_theme_and_icon_theme};
use crate::open_requests::*;
use crate::themes_and_fonts::*;

#[cfg(feature = "mimalloc")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn build_application() -> Application {
    let platform = gpui_platform::current_platform(false);
    if std::env::var("ZED_EXPERIMENTAL_A11Y").as_deref() == Ok("1") {
        Application::with_platform(platform)
    } else {
        Application::new_inaccessible(platform)
    }
}

fn files_not_created_on_launch(errors: HashMap<io::ErrorKind, Vec<&Path>>) {
    let message = "Moon failed to launch";
    let error_details = errors
        .into_iter()
        .flat_map(|(kind, paths)| {
            #[allow(unused_mut)] // for non-unix platforms
            let mut error_kind_details = match paths.len() {
                0 => return None,
                1 => format!(
                    "{kind} when creating directory {:?}",
                    paths.first().expect("match arm checks for a single entry")
                ),
                _many => format!("{kind} when creating directories {paths:?}"),
            };

            #[cfg(unix)]
            {
                if kind == io::ErrorKind::PermissionDenied {
                    error_kind_details.push_str("\n\nConsider using chown and chmod tools for altering the directories permissions if your user has corresponding rights.\
                        \nFor example, `sudo chown $(whoami):staff ~/.config` and `chmod +uwrx ~/.config`");
                }
            }

            Some(error_kind_details)
        })
        .collect::<Vec<_>>().join("\n\n");

    eprintln!("{message}: {error_details}");
    build_application()
        .with_quit_mode(QuitMode::Explicit)
        .run(move |cx| {
            if let Ok(window) = cx.open_window(gpui::WindowOptions::default(), |_, cx| {
                cx.new(|_| gpui::Empty)
            }) {
                window
                    .update(cx, |_, window, cx| {
                        let response = window.prompt(
                            gpui::PromptLevel::Critical,
                            message,
                            Some(&error_details),
                            &["Exit"],
                            cx,
                        );

                        cx.spawn_in(window, async move |_, cx| {
                            response.await?;
                            cx.update(|_, cx| cx.quit())
                        })
                        .detach_and_log_err(cx);
                    })
                    .log_err();
            } else {
                fail_to_open_window(anyhow::anyhow!("{message}: {error_details}"), cx)
            }
        })
}

fn fail_to_open_window_async(e: anyhow::Error, cx: &mut AsyncApp) {
    cx.update(|cx| fail_to_open_window(e, cx));
}

fn fail_to_open_window(e: anyhow::Error, cx: &mut App) {
    if moon_splash::report_startup_error(startup_error_reason(&e), cx) {
        log::error!("Moon failed to open a window: {e:?}");
        return;
    }
    eprintln!(
        "Moon failed to open a window: {e:?}. See https://github.com/hando2000/moon for troubleshooting steps."
    );
    #[cfg(not(any(target_os = "linux", target_os = "freebsd")))]
    {
        process::exit(1);
    }

    // Maybe unify this with gpui::platform::linux::platform::ResultExt::notify_err(..)?
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    {
        use ashpd::desktop::notification::{Notification, NotificationProxy, Priority};
        cx.spawn(async move |_cx| {
            let Ok(proxy) = NotificationProxy::new().await else {
                process::exit(1);
            };

            let notification_id = "io.github.handonn2000.Oops";
            proxy
                .add_notification(
                    notification_id,
                    Notification::new("Moon failed to launch")
                        .body(Some(
                            format!(
                                "{e:?}. See https://github.com/hando2000/moon for troubleshooting steps."
                            )
                            .as_str(),
                        ))
                        .priority(Priority::High)
                        .icon(ashpd::desktop::Icon::with_names(&[
                            "dialog-question-symbolic",
                        ])),
                )
                .await
                .ok();

            process::exit(1);
        })
        .detach();
    }
}

fn startup_error_reason(error: &anyhow::Error) -> SharedString {
    let message = error.to_string();
    match message.lines().map(str::trim).find(|line| !line.is_empty()) {
        Some(line) => SharedString::from(line.to_owned()),
        None => SharedString::new_static("Moon could not open a window."),
    }
}

fn splash_actions() -> moon_splash::SplashActions {
    moon_splash::SplashActions {
        show_log: Rc::new(|cx| {
            if stdout_is_a_pty() {
                log::info!("Moon is logging to the terminal it was started from, not to a file");
                return;
            }
            cx.open_with_system(paths::log_file().as_path());
        }),
        open_without_extensions: Rc::new(restart_in_safe_mode),
        start_in_safe_mode: Rc::new(restart_in_safe_mode),
    }
}

fn restart_in_safe_mode(cx: &mut App) {
    let safe_mode_flag = std::ffi::OsString::from("--safe-mode");
    let mut arguments = cx.restart_arguments().to_vec();
    if !arguments.contains(&safe_mode_flag) {
        arguments.push(safe_mode_flag);
    }
    cx.set_restart_arguments(arguments);
    if let Err(error) = cx.restart() {
        log::error!("failed to restart Moon in safe mode: {error:#}");
    }
}

fn write_panic_report(info: &std::panic::PanicHookInfo<'_>) {
    use std::io::Write as _;

    let backtrace = std::backtrace::Backtrace::force_capture();
    let report = format!(
        "[{}] {} {} ({} {})\n{}\n{}\n\n",
        chrono::Utc::now().to_rfc3339(),
        paths::APP_NAME,
        env!("CARGO_PKG_VERSION"),
        std::env::consts::OS,
        std::env::consts::ARCH,
        info,
        backtrace
    );
    let panic_log = paths::logs_dir().join("panics.log");
    let result = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&panic_log)
        .and_then(|mut file| file.write_all(report.as_bytes()));
    if let Err(error) = result {
        eprintln!("failed to write panic report to {panic_log:?}: {error}");
    }
}

fn install_panic_hook() {
    let old_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        unsafe { std::env::set_var("RUST_BACKTRACE", "1") };
        old_hook(info);
        write_panic_report(info);
        // prevent the macOS crash dialog from popping up
        if cfg!(target_os = "macos") {
            std::process::exit(1);
        }
    }));
}

fn main() {
    let launched_at = std::time::Instant::now();
    // t0 of startup.workspace_usable. This must not open the metrics store:
    // that would freeze `paths::data_dir()` before `--user-data-dir`.
    moon_splash::record_process_launch(launched_at);
    #[cfg(unix)]
    util::prevent_root_execution();

    let (arguments, removed_legacy_profile) =
        args::remove_legacy_profile_arguments(std::env::args_os());
    let args = Args::parse_from(arguments);

    // `moon --askpass` Makes zed operate in nc/netcat mode for use with askpass
    #[cfg(not(target_os = "windows"))]
    if let Some(socket) = &args.askpass {
        askpass::main(socket);
        return;
    }

    // Both modes are processes that Moon starts for itself, so they must do nothing else first.
    if let Some(socket) = &args.studio_tools {
        if let Err(error) = studio_engine::tool_server::relay_main(socket) {
            eprintln!("{error:#}");
            process::exit(1);
        }
        return;
    }
    if let Some(instance) = &args.studio_reaper {
        if let Err(error) = studio_engine::reaper::reaper_main(instance) {
            eprintln!("{error:#}");
            process::exit(1);
        }
        return;
    }

    #[cfg(all(not(debug_assertions), target_os = "windows"))]
    unsafe {
        use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

        if args.foreground {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }

    // `moon --printenv` Outputs environment variables as JSON to stdout
    if args.printenv {
        util::shell_env::print_env();
        return;
    }

    if args.dump_all_actions {
        dump_all_gpui_actions();
        return;
    }

    let restart_arguments = if let Some(directory) = args.user_data_dir.as_deref() {
        let directory = match paths::set_custom_data_dir(directory) {
            Ok(directory) => directory,
            Err(error) => {
                eprintln!("Error: could not use --user-data-dir {directory}: {error:#}");
                process::exit(1);
            }
        };
        vec![
            std::ffi::OsString::from("--user-data-dir"),
            directory.as_os_str().to_owned(),
        ]
    } else {
        Vec::new()
    };

    if let Err(error) =
        moon::runtime_profiles::remove_legacy_profile(&paths::config_dir().join("runtime_profile"))
    {
        log::warn!("failed to remove obsolete runtime profile preference: {error}");
    }
    let runtime_profile = DesktopProfile;

    #[cfg(target_os = "windows")]
    match util::get_zed_cli_path() {
        Ok(path) => askpass::set_askpass_program(path),
        Err(err) => {
            eprintln!("Error: {}", err);
            if std::option_env!("ZED_BUNDLE").is_some() {
                process::exit(1);
            }
        }
    }

    let file_errors = init_paths();
    if !file_errors.is_empty() {
        files_not_created_on_launch(file_errors);
        return;
    }

    zlog::init();

    if stdout_is_a_pty() {
        zlog::init_output_stdout();
    } else {
        let result = zlog::init_output_file(paths::log_file(), Some(paths::old_log_file()));
        if let Err(err) = result {
            eprintln!("Could not open log file: {}... Defaulting to stdout", err);
            zlog::init_output_stdout();
        };
    }
    if removed_legacy_profile {
        log::warn!("ignoring obsolete --profile argument");
    }
    ztracing::init();

    #[cfg(unix)]
    util::increase_open_file_limit().log_err();

    let version = option_env!("ZED_BUILD_ID");
    let app_commit_sha =
        option_env!("ZED_COMMIT_SHA").map(|commit_sha| AppCommitSha::new(commit_sha.to_string()));
    let app_version = AppVersion::load(env!("CARGO_PKG_VERSION"), version, app_commit_sha.clone());

    if args.system_specs {
        let system_specs = system_specs::SystemSpecs::new_stateless(
            app_version,
            app_commit_sha,
            *release_channel::RELEASE_CHANNEL,
            client::os_info::os_name(),
            client::os_info::os_version(),
        );
        println!("Moon System Specs (from CLI):\n{}", system_specs);
        return;
    }

    rayon::ThreadPoolBuilder::new()
        .num_threads(std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2)))
        .stack_size(10 * 1024 * 1024)
        .thread_name(|ix| format!("RayonWorker{}", ix))
        .build_global()
        .unwrap();

    log::info!(
        "========== starting moon version {}, sha {} ==========",
        app_version,
        app_commit_sha
            .as_ref()
            .map(|sha| sha.short())
            .as_deref()
            .unwrap_or("unknown"),
    );

    #[cfg(windows)]
    check_for_conpty_dll();
    #[cfg(windows)]
    util::shell_env::refresh_windows_environment();

    let app = build_application()
        .with_assets(Assets)
        .with_restart_arguments(restart_arguments);

    let (open_listener, mut open_rx) = OpenListener::new();

    let failed_single_instance_check = if *moon_env_vars::ZED_STATELESS
        || (*release_channel::RELEASE_CHANNEL == ReleaseChannel::Dev
            && args.user_data_dir.is_none())
    {
        false
    } else {
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        {
            crate::moon::listen_for_cli_connections(open_listener.clone()).is_err()
        }

        #[cfg(target_os = "windows")]
        {
            !crate::moon::windows_only_instance::handle_single_instance(
                open_listener.clone(),
                &args,
            )
        }

        #[cfg(target_os = "macos")]
        {
            use moon::mac_only_instance::*;
            ensure_only_instance(open_listener.clone(), open_request_from_args(&args))
                != IsOnlyInstance::Yes
        }
    };
    if failed_single_instance_check {
        println!("moon is already running");
        #[cfg(any(target_os = "linux", target_os = "freebsd"))]
        if !args.paths_or_urls.is_empty() || !args.diff.is_empty() {
            println!(
                "Could not open {:?} {:?}, use the `moon` CLI to open paths in the running instance",
                args.paths_or_urls, args.diff
            );
        }
        return;
    }

    let app_db = db::AppDatabase::new();
    let session_id = Uuid::new_v4().to_string();
    let session = app.background_executor().spawn(Session::new(
        session_id,
        KeyValueStore::from_app_db(&app_db),
    ));

    install_panic_hook();

    let git_hosting_provider_registry = Arc::new(GitHostingProviderRegistry::new());
    let git_binary_path =
        if cfg!(target_os = "macos") && option_env!("ZED_BUNDLE").as_deref() == Some("true") {
            app.path_for_auxiliary_executable("git")
                .context("could not find git binary path")
                .log_err()
        } else {
            None
        };
    if let Some(git_binary_path) = &git_binary_path {
        log::info!("Using git binary path: {:?}", git_binary_path);
    }

    let fs = Arc::new(RealFs::new(git_binary_path, app.background_executor()));
    let (user_keymap_file_rx, user_keymap_watcher) = watch_config_file(
        &app.background_executor(),
        fs.clone(),
        paths::keymap_file().clone(),
    );

    let (shell_env_loaded_tx, shell_env_loaded_rx) = oneshot::channel();
    let (agent_shell_env_tx, agent_shell_env_rx) = oneshot::channel();
    if !stdout_is_a_pty() {
        app.background_executor()
            .spawn(async {
                #[cfg(unix)]
                util::load_login_shell_environment().await.log_err();
                shell_env_loaded_tx.send(()).ok();
                agent_shell_env_tx.send(()).ok();
            })
            .detach();
    } else {
        drop(shell_env_loaded_tx);
        drop(agent_shell_env_tx);
    }

    app.on_open_urls({
        let open_listener = open_listener.clone();
        move |urls| {
            open_listener.open(RawOpenRequest {
                urls,
                diff_paths: Vec::new(),
                ..Default::default()
            })
        }
    });
    app.on_reopen(move |cx| {
        if let Some(app_state) = AppState::try_global(cx) {
            cx.spawn({
                async move |cx| {
                    if let Err(e) = restore_or_create_workspace(app_state, cx).await {
                        fail_to_open_window_async(e, cx)
                    }
                }
            })
            .detach();
        }
    });

    app.run(move |cx| {
        let registry = moon_kernel::init(cx);
        moon_kernel::set_runtime_profile(runtime_profile.kernel_profile(), cx);
        log::info!("starting with the {runtime_profile} runtime profile");
        if args.safe_mode {
            log::info!("starting in safe mode: extensions are off");
        }
        if let Err(error) = register_bootstrap_plugins(
            &registry,
            BootstrapInputs {
                runtime_profile,
                safe_mode: args.safe_mode,
                app_db,
                app_version,
                app_commit_sha,
                fs,
                user_keymap_file_rx,
                user_keymap_watcher,
                git_hosting_provider_registry,
                open_listener: open_listener.clone(),
                shell_env_loaded_rx,
                session,
            },
        ) {
            fail_to_open_window(anyhow::Error::from(error), cx);
            return;
        }
        if let Err(error) = registry.activate_all(cx) {
            fail_to_open_window(anyhow::Error::from(error), cx);
            return;
        }
        start_feature_groups(
            &registry,
            runtime_profile,
            args.safe_mode,
            agent_shell_env_rx,
            cx,
        );
        // docs/memory-benchmark.md times startup from this line.
        log::info!(
            "the {runtime_profile} profile's plugins were active {} ms after launch",
            launched_at.elapsed().as_millis()
        );
        // Splash stays off the usable path: the window is created only after 600ms.
        moon_splash::arm(launched_at, cx);
        moon_splash::set_actions(splash_actions(), cx);
        let app_state = match registry.shared(&BOOTSTRAP_APP_STATE_KEY) {
            Ok(app_state) => app_state,
            Err(error) => {
                fail_to_open_window(anyhow::Error::from(error), cx);
                return;
            }
        };

        if runtime_profile
            .feature_groups()
            .contains(&FeatureGroup::Agents)
        {
            agent_chat::update_agent_on_launch(app_state.languages.clone(), cx);
        }

        cx.activate(true);

        let open_request = open_request_from_args(&args);
        if !open_request.is_empty() {
            open_listener.open(open_request);
        }

        let (current_session_id, last_session_id) = {
            let session = app_state.session.read(cx);
            (
                session.id().to_owned(),
                session.last_session_id().map(|id| id.to_owned()),
            )
        };

        let restore_task = match open_rx
            .try_recv()
            .ok()
            .and_then(|request| OpenRequest::parse(request, cx).log_err())
        {
            Some(request) if request.is_focus_app_only() => cx.spawn({
                let app_state = app_state.clone();
                async move |cx| {
                    if let Err(e) = restore_or_create_workspace(app_state, cx).await {
                        fail_to_open_window_async(e, cx)
                    }
                }
            }),
            Some(request) => {
                handle_open_request(request, app_state.clone(), cx);
                Task::ready(())
            }
            None => cx.spawn({
                let app_state = app_state.clone();
                async move |cx| {
                    if let Err(e) = restore_or_create_workspace(app_state, cx).await {
                        fail_to_open_window_async(e, cx)
                    }
                }
            }),
        };

        let (first_window_tx, first_window_rx) = oneshot::channel::<()>();
        let first_window_tx = Rc::new(RefCell::new(Some(first_window_tx)));
        let _first_window_subscription = cx.observe_new::<MultiWorkspace>(move |_, _, _| {
            if let Some(tx) = first_window_tx.borrow_mut().take() {
                tx.send(()).ok();
            }
        });
        let splash_usable = cx.observe_new::<workspace::Workspace>(|_, window, cx| {
            let Some(window) = window else {
                return;
            };
            let workspace = cx.entity().downgrade();
            window.on_next_frame(move |window, cx| poll_splash_usable(workspace, window, cx));
        });
        // Home is its own window, not a workspace, so a launch that lands on Home
        // would otherwise leave the splash up on "Waking the editor…" forever.
        let home_usable = cx.observe_new::<plugin_home::Home>(|_, window, _| {
            let Some(window) = window else {
                return;
            };
            window.on_next_frame(|_, cx| moon_splash::note_workspace_usable(cx));
        });

        let restore_finished = cx.background_spawn(restore_task).shared();

        cx.spawn({
            let db = workspace::WorkspaceDb::global(cx);
            let fs = app_state.fs.clone();
            let session = app_state.session.clone();
            let restore_finished = restore_finished.clone();
            async move |cx| {
                restore_finished.await;
                cx.update(|cx| KeyValueStore::global(cx))
                    .delete_kvp(workspace::RESTART_WORKSPACE_IDS_KEY.to_string())
                    .await
                    .log_err();
                // The restored workspaces are rebound to this session through debounced
                // serialization. Flush it so the rows carry the new session id before that
                // id becomes the stored one; a crash before this point leaves the previous
                // session as the one to restore.
                let workspace_windows = cx.update(|cx| {
                    cx.windows()
                        .into_iter()
                        .filter_map(|window| window.downcast::<MultiWorkspace>())
                        .collect::<Vec<_>>()
                });
                workspace::flush_windows_serialization(&workspace_windows, cx).await;
                cx.update(|cx| session.read(cx).persist_id(cx))
                    .await
                    .log_err();
                db.garbage_collect_workspaces(
                    fs.as_ref(),
                    &current_session_id,
                    last_session_id.as_deref(),
                )
                .await?;
                restore_dock_recent_projects(&db, fs.as_ref(), cx).await
            }
        })
        .detach_and_log_err(cx);

        component_preview::init(app_state.clone(), cx);

        cx.spawn(async move |cx| {
            let _first_window_subscription = _first_window_subscription;
            let _splash_usable = splash_usable;
            let _home_usable = home_usable;
            let first_window_placed = first_window_rx.shared();
            while let Some(urls) = open_rx.next().await {
                // On a macOS cold launch, `zed <path>` arrives here after startup already
                // began restoring the session, so wait for a restored window to exist before
                // matching. Otherwise this open sees no windows and spawns a redundant one (#61346).
                futures::select_biased! {
                    _ = restore_finished.clone() => {}
                    _ = first_window_placed.clone() => {}
                }
                cx.update(|cx| {
                    if let Some(request) = OpenRequest::parse(urls, cx).log_err() {
                        handle_open_request(request, app_state.clone(), cx);
                    }
                });
            }
        })
        .detach();
    });
}

fn poll_splash_usable(
    workspace: WeakEntity<workspace::Workspace>,
    window: &mut Window,
    cx: &mut App,
) {
    let frame = match workspace.read_with(cx, |workspace, cx| {
        let worktrees: Vec<_> = workspace.project().read(cx).visible_worktrees(cx).collect();
        let roots_ready = worktrees
            .iter()
            .all(|worktree| worktree.read(cx).root_entry().is_some());
        moon_splash::UsableFrame {
            focused: window.focused(cx).is_some(),
            roots_ready: (!worktrees.is_empty()).then_some(roots_ready),
        }
    }) {
        Ok(frame) => frame,
        Err(error) => {
            log::error!("stopped waiting for a usable workspace frame: {error:#}");
            return;
        }
    };
    if moon_splash::frame_is_usable(frame) {
        moon_splash::note_workspace_usable(cx);
        return;
    }
    window.on_next_frame(move |window, cx| poll_splash_usable(workspace, window, cx));
}

fn init_paths() -> HashMap<io::ErrorKind, Vec<&'static Path>> {
    [
        paths::config_dir(),
        paths::extensions_dir(),
        paths::languages_dir(),
        paths::debug_adapters_dir(),
        paths::database_dir(),
        paths::logs_dir(),
        paths::temp_dir(),
    ]
    .into_iter()
    .fold(HashMap::default(), |mut errors, path| {
        if let Err(e) = std::fs::create_dir_all(path) {
            errors.entry(e.kind()).or_insert_with(Vec::new).push(path);
        }
        errors
    })
}

pub(crate) static FORCE_CLI_MODE: LazyLock<bool> = LazyLock::new(|| {
    let env_var = std::env::var(FORCE_CLI_MODE_ENV_VAR_NAME).ok().is_some();
    unsafe { std::env::remove_var(FORCE_CLI_MODE_ENV_VAR_NAME) };
    env_var
});

fn stdout_is_a_pty() -> bool {
    !*FORCE_CLI_MODE && io::stdout().is_terminal()
}

fn dump_all_gpui_actions() {
    #[derive(Debug, serde::Serialize)]
    struct ActionDef {
        name: &'static str,
        human_name: String,
        schema: Option<serde_json::Value>,
        deprecated_aliases: &'static [&'static str],
        deprecation_message: Option<&'static str>,
        documentation: Option<&'static str>,
    }
    let mut generator = settings::KeymapFile::action_schema_generator();
    let mut actions = gpui::generate_list_of_all_registered_actions()
        .map(|action| {
            let schema = (action.json_schema)(&mut generator)
                .map(|s| serde_json::to_value(s).expect("Failed to serialize action schema"));
            ActionDef {
                name: action.name,
                human_name: command_palette::humanize_action_name(action.name),
                schema,
                deprecated_aliases: action.deprecated_aliases,
                deprecation_message: action.deprecation_message,
                documentation: action.documentation,
            }
        })
        .collect::<Vec<ActionDef>>();

    actions.sort_by_key(|a| a.name);

    let schema_definitions = serde_json::to_value(generator.definitions())
        .expect("Failed to serialize schema definitions");

    let output = serde_json::json!({
        "actions": actions,
        "schema_definitions": schema_definitions,
    });

    io::Write::write(
        &mut std::io::stdout(),
        serde_json::to_string_pretty(&output).unwrap().as_bytes(),
    )
    .unwrap();
}

#[cfg(target_os = "windows")]
fn check_for_conpty_dll() {
    use windows::{
        Win32::{Foundation::FreeLibrary, System::LibraryLoader::LoadLibraryW},
        core::w,
    };

    if let Ok(hmodule) = unsafe { LoadLibraryW(w!("conpty.dll")) } {
        unsafe {
            FreeLibrary(hmodule)
                .context("Failed to free conpty.dll")
                .log_err();
        }
    } else {
        log::warn!("Failed to load conpty.dll. Terminal will work with reduced functionality.");
    }
}
