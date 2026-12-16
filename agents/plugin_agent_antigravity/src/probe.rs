use std::path::PathBuf;
use std::sync::Arc;

use agent_harness::ProviderProbe;
use agent_harness::probe::VersionProbe;

use crate::ANTIGRAVITY;

fn resolve_executable() -> Option<PathBuf> {
    if let Some(path) =
        std::env::var_os(ANTIGRAVITY.executable_env).filter(|path| !path.is_empty())
    {
        return agent_harness::executable::validate_native_override(&PathBuf::from(path)).ok();
    }
    agent_harness::executable::find_on_paths(ANTIGRAVITY.program, (ANTIGRAVITY.install_paths)())
}

fn build_probe(
    resolver: impl Fn() -> Option<PathBuf> + Send + Sync + 'static,
) -> Arc<dyn ProviderProbe> {
    Arc::new(VersionProbe::new(resolver))
}

pub(crate) fn probe() -> Arc<dyn ProviderProbe> {
    build_probe(resolve_executable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_harness::{CancellationToken, ProviderAvailability};

    #[cfg(unix)]
    fn write_executable(path: &std::path::Path, body: &str) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, body)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
    }

    #[tokio::test]
    async fn missing_binary_reports_not_installed() {
        let probe = build_probe(|| None);
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::NotInstalled {
                install_command: None,
                guide_url: None,
            }
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn installed_binary_reports_ready_with_version() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("agy");
        write_executable(&executable, "#!/bin/sh\necho 'agy 1.2.3'\n")?;
        let probe = build_probe(move || Some(executable.clone()));
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::Ready {
                version: Some("1.2.3".into()),
                account_masked: None,
            }
        );
        Ok(())
    }
}
