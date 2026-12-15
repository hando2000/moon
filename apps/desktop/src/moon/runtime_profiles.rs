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

#[cfg(not(debug_assertions))]
const DEFAULT_FEATURES: &[&str] = &[
    FeatureGroup::Agents.id(),
    FeatureGroup::Terminal.id(),
    FeatureGroup::Git.id(),
    FeatureGroup::Debugger.id(),
    FeatureGroup::CodeNavigation.id(),
    FeatureGroup::Previews.id(),
    FeatureGroup::Extensions.id(),
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct DesktopProfile;

impl DesktopProfile {
    pub const fn kernel_profile(self) -> moon_kernel::RuntimeProfile {
        #[cfg(debug_assertions)]
        const FEATURES: &[&str] = &[
            FeatureGroup::Agents.id(),
            FeatureGroup::Terminal.id(),
            FeatureGroup::Git.id(),
            FeatureGroup::Debugger.id(),
            FeatureGroup::CodeNavigation.id(),
            FeatureGroup::Previews.id(),
            FeatureGroup::Extensions.id(),
            FeatureGroup::KernelInspector.id(),
        ];
        #[cfg(not(debug_assertions))]
        const FEATURES: &[&str] = DEFAULT_FEATURES;
        moon_kernel::RuntimeProfile::new("default", FEATURES)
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

pub fn remove_legacy_profile(path: &std::path::Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_profile_enables_all_available_groups() {
        let profile = DesktopProfile;
        for group in FeatureGroup::ALL {
            assert_eq!(
                profile.includes(group),
                group != FeatureGroup::KernelInspector || cfg!(debug_assertions)
            );
        }
    }

    #[test]
    fn obsolete_profile_file_is_removed_and_missing_file_is_ok() {
        let path = std::env::temp_dir().join(format!("moon-legacy-profile-{}", std::process::id()));
        std::fs::write(&path, "minimal").expect("write legacy preference");
        remove_legacy_profile(&path).expect("remove legacy preference");
        assert!(!path.exists());
        remove_legacy_profile(&path).expect("missing legacy preference is ignored");
    }
}
