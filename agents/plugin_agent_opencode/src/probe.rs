use std::path::PathBuf;
use std::sync::Arc;

use agent_harness::ProviderProbe;
use agent_harness::probe::VersionProbe;

const INSTALL_COMMAND: &str = "curl -fsSL https://opencode.ai/install | bash";

fn build_probe(
    resolver: impl Fn() -> Option<PathBuf> + Send + Sync + 'static,
) -> Arc<dyn ProviderProbe> {
    Arc::new(VersionProbe::new(resolver).with_install_command(INSTALL_COMMAND))
}

pub(crate) fn probe() -> Arc<dyn ProviderProbe> {
    build_probe(crate::resolve_opencode_executable)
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
    async fn missing_binary_reports_not_installed_with_install_command() {
        let probe = build_probe(|| None);
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::NotInstalled {
                install_command: Some(INSTALL_COMMAND.into()),
                guide_url: None,
            }
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn installed_binary_reports_ready_with_version() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("opencode");
        write_executable(&executable, "#!/bin/sh\necho 'opencode 0.15.2'\n")?;
        let probe = build_probe(move || Some(executable.clone()));
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::Ready {
                version: Some("0.15.2".into()),
                account_masked: None,
            }
        );
        Ok(())
    }
}
