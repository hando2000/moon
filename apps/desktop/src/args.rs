use super::*;

#[derive(Parser, Debug)]
#[command(name = "moon", disable_version_flag = true, max_term_width = 100)]
pub(crate) struct Args {
    /// A sequence of space-separated paths or urls that you want to open.
    ///
    /// Use `path:line:row` syntax to open a file at a specific location.
    /// Non-existing paths and directories will ignore `:line:row` suffix.
    ///
    /// URLs can either be `file://` or `moon://` scheme.
    pub(crate) paths_or_urls: Vec<String>,

    /// Pairs of file paths to diff. Can be specified multiple times.
    /// When directories are provided, recurses into them and shows all changed files in a single multi-diff view.
    #[arg(long, action = clap::ArgAction::Append, num_args = 2, value_names = ["OLD_PATH", "NEW_PATH"])]
    pub(crate) diff: Vec<String>,

    /// Sets a custom directory for all user data (e.g., database, extensions, logs).
    ///
    /// This overrides the default platform-specific data directory location.
    /// On macOS, the default is `~/Library/Application Support/Moon`.
    /// On Linux/FreeBSD, the default is `$XDG_DATA_HOME/moon`.
    /// On Windows, the default is `%LOCALAPPDATA%\Moon`.
    #[arg(long, value_name = "DIR", verbatim_doc_comment)]
    pub(crate) user_data_dir: Option<String>,

    /// Start without extensions.
    #[arg(long)]
    pub(crate) safe_mode: bool,

    /// The username and WSL distribution to use when opening paths. If not specified,
    /// Moon will attempt to open the paths directly.
    ///
    /// The username is optional, and if not specified, the default user for the distribution
    /// will be used.
    ///
    /// Example: `me@Ubuntu` or `Ubuntu`.
    ///
    /// WARN: You should not fill in this field by hand.
    #[cfg(target_os = "windows")]
    #[arg(long, value_name = "USER@DISTRO")]
    pub(crate) wsl: Option<String>,

    /// Open the project in a dev container.
    ///
    /// Automatically triggers "Reopen in Dev Container" if a `.devcontainer/`
    /// configuration is found in the project directory.
    #[arg(long)]
    pub(crate) dev_container: bool,

    /// Instructs moon to run as a dev server on this machine. (not implemented)
    #[arg(long)]
    pub(crate) dev_server_token: Option<String>,

    /// Prints system specs.
    ///
    /// Useful for submitting issues on GitHub when encountering a bug that
    /// prevents Moon from starting, so you can't run `moon: copy system specs to
    /// clipboard`
    #[arg(long)]
    pub(crate) system_specs: bool,

    /// Run moon in the foreground, only used on Windows, to match the behavior on macOS.
    #[arg(long)]
    #[cfg(target_os = "windows")]
    #[arg(hide = true)]
    pub(crate) foreground: bool,

    /// The dock action to perform. This is used on Windows only.
    #[arg(long)]
    #[cfg(target_os = "windows")]
    #[arg(hide = true)]
    pub(crate) dock_action: Option<usize>,

    /// Used for SSH/Git password authentication, to remove the need for netcat as a dependency,
    /// by having Moon act like netcat communicating over a Unix socket.
    #[arg(long)]
    #[cfg(not(target_os = "windows"))]
    #[arg(hide = true)]
    pub(crate) askpass: Option<String>,

    /// Relays between a CLI on stdio and Moon Studio's tools on a socket.
    #[arg(long, hide = true, value_name = "SOCKET")]
    pub(crate) studio_tools: Option<std::path::PathBuf>,

    /// Waits for stdin to close, then ends the processes of this Moon Studio instance.
    #[arg(long, hide = true, value_name = "INSTANCE")]
    pub(crate) studio_reaper: Option<String>,

    #[arg(long, hide = true)]
    pub(crate) dump_all_actions: bool,

    /// Output current environment variables as JSON to stdout
    #[arg(long, hide = true)]
    pub(crate) printenv: bool,
}

pub(crate) fn remove_legacy_profile_arguments(
    arguments: impl IntoIterator<Item = impl Into<std::ffi::OsString>>,
) -> (Vec<std::ffi::OsString>, bool) {
    let mut arguments = arguments.into_iter().map(Into::into);
    let mut filtered = Vec::new();
    let mut removed = false;
    if let Some(program) = arguments.next() {
        filtered.push(program);
    }
    while let Some(argument) = arguments.next() {
        if argument == "--" {
            filtered.push(argument);
            filtered.extend(arguments);
            break;
        }
        if argument == "--profile" {
            removed = true;
            arguments.next();
        } else if argument
            .to_str()
            .is_some_and(|value| value.starts_with("--profile="))
        {
            removed = true;
        } else {
            filtered.push(argument);
        }
    }
    (filtered, removed)
}

pub(crate) fn open_request_from_args(args: &Args) -> RawOpenRequest {
    let urls = args
        .paths_or_urls
        .iter()
        .map(|arg| parse_url_arg(arg))
        .collect();

    let diff_all = args
        .diff
        .chunks(2)
        .any(|pair| Path::new(&pair[0]).is_dir() || Path::new(&pair[1]).is_dir());

    let diff_paths = args
        .diff
        .chunks(2)
        .map(|chunk| [chunk[0].clone(), chunk[1].clone()])
        .collect();

    #[cfg(target_os = "windows")]
    let wsl = args.wsl.clone();
    #[cfg(not(target_os = "windows"))]
    let wsl = None;

    RawOpenRequest {
        urls,
        diff_paths,
        diff_all,
        wsl,
        dev_container: args.dev_container,
        ..Default::default()
    }
}

pub(crate) fn parse_url_arg(arg: &str) -> String {
    match std::fs::canonicalize(Path::new(&arg)) {
        Ok(path) => format!("file://{}", path.display()),
        Err(_) => {
            if arg.starts_with("file://")
                || arg.starts_with("moon://")
                || arg.starts_with("moon-cli://")
                || arg.starts_with("ssh://")
            {
                arg.into()
            } else {
                format!("file://{arg}")
            }
        }
    }
}
