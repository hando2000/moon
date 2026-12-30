use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_harness::accounts::{read_json, str_field};
use agent_harness::probe::{LocalAuthCheck, LocalAuthStatus, VersionProbe, mask_account};
use agent_harness::usage::env_dir;
use agent_harness::{CancellationToken, ProviderProbe};

const INSTALL_COMMAND: &str = "npm install -g @anthropic-ai/claude-code";
const LOGIN_COMMAND: &str = "claude auth login";

fn resolve_executable() -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("CLAUDE_CODE_EXECUTABLE").filter(|path| !path.is_empty()) {
        return agent_harness::executable::validate_native_override(&PathBuf::from(path)).ok();
    }
    crate::resolve_claude_executable()
}

fn read_oauth_email(config_file: &Path) -> Option<String> {
    let config = read_json(config_file)?;
    let oauth = config.get("oauthAccount")?;
    str_field(oauth, "emailAddress")
}

async fn evaluate_local_auth(
    config_file: &Path,
    credentials_file: &Path,
    keychain_present: bool,
) -> LocalAuthStatus {
    let has_credentials = keychain_present || credentials_file.exists();
    if !has_credentials {
        return LocalAuthStatus::NeedsAuth {
            login_command: Some(LOGIN_COMMAND.into()),
        };
    }
    let account_masked = read_oauth_email(config_file).and_then(|email| mask_account(&email));
    LocalAuthStatus::Authenticated { account_masked }
}

async fn check_claude_local_auth(_cancel: CancellationToken) -> LocalAuthStatus {
    let Some(home) = agent_harness::executable::home_dir() else {
        return LocalAuthStatus::Unknown;
    };
    let claude_dir = env_dir("CLAUDE_CONFIG_DIR");
    let config_file = match &claude_dir {
        Some(directory) => directory.join(".claude.json"),
        None => home.join(".claude.json"),
    };
    let credentials_file = claude_dir
        .clone()
        .unwrap_or_else(|| home.join(".claude"))
        .join(".credentials.json");

    #[cfg(target_os = "macos")]
    let keychain_present = {
        let service = crate::accounts::claude_keychain_service(claude_dir.as_deref());
        crate::accounts::keychain::item_exists(&service).await
    };
    #[cfg(not(target_os = "macos"))]
    let keychain_present = false;

    evaluate_local_auth(&config_file, &credentials_file, keychain_present).await
}

fn build_probe(
    resolver: impl Fn() -> Option<PathBuf> + Send + Sync + 'static,
    auth_check: LocalAuthCheck,
) -> Arc<dyn ProviderProbe> {
    Arc::new(
        VersionProbe::new(resolver)
            .with_install_command(INSTALL_COMMAND)
            .with_auth_check(auth_check),
    )
}

pub(crate) fn probe() -> Arc<dyn ProviderProbe> {
    build_probe(
        resolve_executable,
        Arc::new(|cancel| Box::pin(check_claude_local_auth(cancel))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_harness::ProviderAvailability;

    #[cfg(unix)]
    fn write_executable(path: &Path, body: &str) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, body)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
    }

    #[tokio::test]
    async fn missing_binary_reports_not_installed_with_install_command() {
        let probe = build_probe(
            || None,
            Arc::new(|_| Box::pin(async { LocalAuthStatus::Unknown })),
        );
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
    async fn installed_binary_reports_needs_auth_then_ready_with_masked_email()
    -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("claude");
        write_executable(&executable, "#!/bin/sh\necho '2.1.4 (Claude Code)'\n")?;
        let config_file = directory.path().join(".claude.json");
        let credentials_file = directory.path().join(".credentials.json");

        let config_for_probe = config_file.clone();
        let credentials_for_probe = credentials_file.clone();
        let executable_for_probe = executable.clone();
        let probe = build_probe(
            move || Some(executable_for_probe.clone()),
            Arc::new(move |_| {
                let config_file = config_for_probe.clone();
                let credentials_file = credentials_for_probe.clone();
                Box::pin(async move {
                    evaluate_local_auth(&config_file, &credentials_file, false).await
                })
            }),
        );

        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::NeedsAuth {
                login_command: Some(LOGIN_COMMAND.into()),
            }
        );

        std::fs::write(
            &credentials_file,
            r#"{"claudeAiOauth":{"accessToken":"tok"}}"#,
        )?;
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::Ready {
                version: Some("2.1.4".into()),
                account_masked: None,
            }
        );

        std::fs::write(
            &config_file,
            r#"{"oauthAccount":{"emailAddress":"linh@moon.dev"}}"#,
        )?;
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::Ready {
                version: Some("2.1.4".into()),
                account_masked: Some("l***@…".into()),
            }
        );
        Ok(())
    }
}
