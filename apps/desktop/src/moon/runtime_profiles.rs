use gpui::TaskExt as _;
use util::ResultExt as _;

/// A set of plugins that a desktop profile starts or leaves out. Its id is the feature tag that
/// the kernel's [`moon_kernel::RuntimeProfile`] records.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FeatureGroup {
    Agents,
    Terminal,
    Git,
    Debugger,
    CodeNavigation,
    Previews,
    Extensions,
    KernelInspector,
}

impl FeatureGroup {
    pub const ALL: [Self; 8] = [
        Self::Agents,
        Self::Terminal,
        Self::Git,
        Self::Debugger,
        Self::CodeNavigation,
        Self::Previews,
        Self::Extensions,
        Self::KernelInspector,
    ];

    pub const fn id(self) -> &'static str {
        match self {
            Self::Agents => "agents",
            Self::Terminal => "terminal",
            Self::Git => "git",
            Self::Debugger => "debugger",
            Self::CodeNavigation => "code-navigation",
            Self::Previews => "previews",
            Self::Extensions => "extensions",
            Self::KernelInspector => "kernel-inspector",
        }
    }
}

const STANDARD_FEATURES: &[&str] = &[
    FeatureGroup::Agents.id(),
    FeatureGroup::Terminal.id(),
    FeatureGroup::Git.id(),
    FeatureGroup::Debugger.id(),
    FeatureGroup::CodeNavigation.id(),
    FeatureGroup::Previews.id(),
    FeatureGroup::Extensions.id(),
];

const CREATOR_FEATURES: &[&str] = &[
    FeatureGroup::Agents.id(),
    FeatureGroup::Terminal.id(),
    FeatureGroup::Git.id(),
    FeatureGroup::Debugger.id(),
    FeatureGroup::CodeNavigation.id(),
    FeatureGroup::Previews.id(),
    FeatureGroup::Extensions.id(),
    FeatureGroup::KernelInspector.id(),
];

/// Which plugins a desktop run of Moon starts. Every profile is built into the same binary; the
/// profile only decides what activates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum DesktopProfile {
    /// Everything Moon offers.
    #[default]
    Standard,
    /// The editor, file finder and search, for quick edits of config files, logs and notes.
    Minimal,
    /// Standard, plus the plugin kernel inspector for building and testing plugins.
    Creator,
}

impl DesktopProfile {
    pub const ALL: [Self; 3] = [Self::Standard, Self::Minimal, Self::Creator];

    pub fn from_id(id: &str) -> Option<Self> {
        let id = id.trim().to_ascii_lowercase();
        Self::ALL
            .into_iter()
            .find(|profile| profile.kernel_profile().id == id)
    }

    pub const fn display_name(self) -> &'static str {
        match self {
            Self::Standard => "Standard",
            Self::Minimal => "Minimal",
            Self::Creator => "Creator",
        }
    }

    pub const fn kernel_profile(self) -> moon_kernel::RuntimeProfile {
        match self {
            Self::Standard => moon_kernel::RuntimeProfile::new("standard", STANDARD_FEATURES),
            Self::Minimal => moon_kernel::RuntimeProfile::new("minimal", &[]),
            Self::Creator => moon_kernel::RuntimeProfile::new("creator", CREATOR_FEATURES),
        }
    }

    pub fn includes(self, group: FeatureGroup) -> bool {
        self.kernel_profile().includes(group.id())
    }

    pub fn feature_groups(self) -> Vec<FeatureGroup> {
        FeatureGroup::ALL
            .into_iter()
            .filter(|group| self.includes(*group))
            .collect()
    }
}

impl std::fmt::Display for DesktopProfile {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.kernel_profile().id)
    }
}

pub fn runtime_profile_preference_path() -> std::path::PathBuf {
    paths::config_dir().join("runtime_profile")
}

pub fn read_persisted_runtime_profile() -> Option<DesktopProfile> {
    let contents = std::fs::read_to_string(runtime_profile_preference_path()).ok()?;
    DesktopProfile::from_id(&contents)
}

pub fn write_persisted_runtime_profile(profile: DesktopProfile) -> std::io::Result<()> {
    let path = runtime_profile_preference_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, profile.kernel_profile().id)
}

pub fn resolve_runtime_profile(
    cli_profile: Option<DesktopProfile>,
    env_profile: Option<String>,
    persisted_profile: Option<DesktopProfile>,
) -> Result<DesktopProfile, String> {
    if let Some(profile) = cli_profile {
        return Ok(profile);
    }
    if let Some(value) = env_profile.filter(|value| !value.trim().is_empty()) {
        return crate::args::parse_runtime_profile(&value)
            .map_err(|error| format!("MOON_PROFILE: {error}"));
    }
    Ok(persisted_profile.unwrap_or(DesktopProfile::Standard))
}

pub fn rewrite_restart_arguments_for_profile(
    existing: &[std::ffi::OsString],
    profile: DesktopProfile,
) -> Vec<std::ffi::OsString> {
    let mut rewritten = Vec::with_capacity(existing.len() + 2);
    let mut arguments = existing.iter();
    while let Some(argument) = arguments.next() {
        if argument == "--profile" {
            arguments.next();
            continue;
        }
        if argument
            .to_str()
            .is_some_and(|text| text.starts_with("--profile="))
        {
            continue;
        }
        rewritten.push(argument.clone());
    }
    rewritten.push(std::ffi::OsString::from("--profile"));
    rewritten.push(std::ffi::OsString::from(profile.kernel_profile().id));
    rewritten
}

pub fn switch_runtime_profile(target_id: &str, window: &mut gpui::Window, cx: &mut gpui::App) {
    let Some(target) = DesktopProfile::from_id(target_id) else {
        return;
    };
    let current =
        moon_kernel::runtime_profile(cx).and_then(|profile| DesktopProfile::from_id(profile.id));
    if current == Some(target) {
        return;
    }

    let prompt = window.prompt(
        gpui::PromptLevel::Info,
        &ui_text::text!(
            "Switch to {profile} profile?",
            profile = target.display_name()
        ),
        Some(&ui_text::text!(
            "Moon will restart and restore your open workspaces."
        )),
        &[
            gpui::PromptButton::new(ui_text::text!("Switch and Restart")),
            gpui::PromptButton::cancel(ui_text::text!("Cancel")),
        ],
        cx,
    );

    window
        .spawn(cx, async move |cx| {
            let answer = prompt.await?;
            if answer != 0 {
                return anyhow::Ok(());
            }

            write_persisted_runtime_profile(target)
                .map_err(|error| anyhow::anyhow!("failed to persist runtime profile: {error}"))?;

            let (previous_arguments, workspace_windows) = cx.update(|_window, cx| {
                let previous = cx.restart_arguments().to_vec();
                let rewritten = rewrite_restart_arguments_for_profile(&previous, target);
                cx.set_restart_arguments(rewritten);
                let workspace_windows = cx
                    .windows()
                    .into_iter()
                    .filter_map(|window| window.downcast::<workspace::MultiWorkspace>())
                    .collect::<Vec<_>>();
                (previous, workspace_windows)
            })?;

            let restarted =
                workspace::restart_and_restore_workspaces(&workspace_windows, None, cx).await;
            match restarted {
                Ok(true) => anyhow::Ok(()),
                Ok(false) => {
                    cx.update(|_window, cx| cx.set_restart_arguments(previous_arguments))
                        .log_err();
                    anyhow::Ok(())
                }
                Err(error) => {
                    cx.update(|_window, cx| cx.set_restart_arguments(previous_arguments))
                        .log_err();
                    Err(error)
                }
            }
        })
        .detach_and_log_err(cx);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_ids_round_trip() {
        for profile in DesktopProfile::ALL {
            assert_eq!(
                DesktopProfile::from_id(profile.kernel_profile().id),
                Some(profile)
            );
        }
        assert_eq!(
            DesktopProfile::from_id(" Creator "),
            Some(DesktopProfile::Creator)
        );
        assert_eq!(DesktopProfile::from_id("agent-focus"), None);
        assert_eq!(DesktopProfile::from_id("fast"), None);
        assert_eq!(DesktopProfile::from_id("headless-server"), None);
    }

    #[test]
    fn profiles_start_the_documented_feature_groups() {
        use FeatureGroup::*;
        let groups = |profile: DesktopProfile| profile.feature_groups();
        assert_eq!(
            groups(DesktopProfile::Standard),
            [
                Agents,
                Terminal,
                Git,
                Debugger,
                CodeNavigation,
                Previews,
                Extensions
            ]
        );
        assert_eq!(groups(DesktopProfile::Minimal), []);
        assert_eq!(groups(DesktopProfile::Creator), FeatureGroup::ALL);
    }

    #[test]
    fn resolve_runtime_profile_precedence() {
        assert_eq!(
            resolve_runtime_profile(None, None, None),
            Ok(DesktopProfile::Standard)
        );
        assert_eq!(
            resolve_runtime_profile(None, None, Some(DesktopProfile::Minimal)),
            Ok(DesktopProfile::Minimal)
        );
        assert_eq!(
            resolve_runtime_profile(None, Some("  ".into()), Some(DesktopProfile::Minimal)),
            Ok(DesktopProfile::Minimal)
        );
        assert_eq!(
            resolve_runtime_profile(None, Some("creator".into()), Some(DesktopProfile::Minimal)),
            Ok(DesktopProfile::Creator)
        );
        assert_eq!(
            resolve_runtime_profile(
                Some(DesktopProfile::Standard),
                Some("creator".into()),
                Some(DesktopProfile::Minimal),
            ),
            Ok(DesktopProfile::Standard)
        );
        assert!(
            resolve_runtime_profile(None, Some("bogus".into()), Some(DesktopProfile::Minimal))
                .is_err_and(|error| error.starts_with("MOON_PROFILE: unknown profile"))
        );
    }

    #[test]
    fn rewrite_restart_arguments_preserves_flags_and_replaces_profile() {
        use std::ffi::OsString;

        let args = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();

        assert_eq!(
            rewrite_restart_arguments_for_profile(&[], DesktopProfile::Minimal),
            args(&["--profile", "minimal"])
        );
        assert_eq!(
            rewrite_restart_arguments_for_profile(
                &args(&["--user-data-dir", "/tmp/moon-data", "--profile", "standard"]),
                DesktopProfile::Creator,
            ),
            args(&["--user-data-dir", "/tmp/moon-data", "--profile", "creator"])
        );
        assert_eq!(
            rewrite_restart_arguments_for_profile(
                &args(&[
                    "--profile=creator",
                    "--user-data-dir",
                    "/tmp/moon-data",
                    "--profile",
                    "minimal"
                ]),
                DesktopProfile::Standard,
            ),
            args(&["--user-data-dir", "/tmp/moon-data", "--profile", "standard"])
        );
        assert_eq!(
            rewrite_restart_arguments_for_profile(
                &args(&["--user-data-dir", "/tmp/moon-data", "--profile"]),
                DesktopProfile::Minimal,
            ),
            args(&["--user-data-dir", "/tmp/moon-data", "--profile", "minimal"])
        );
    }
}
