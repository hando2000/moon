use std::path::{Path, PathBuf};
use std::sync::Arc;

use agent_harness::accounts::{jwt_claims, read_json, str_field};
use agent_harness::probe::{LocalAuthCheck, LocalAuthStatus, VersionProbe, mask_account};
use agent_harness::usage::env_dir;
use agent_harness::{CancellationToken, ProviderProbe};

const INSTALL_COMMAND: &str = "npm install -g @openai/codex";
const LOGIN_COMMAND: &str = "codex login";

fn evaluate_local_auth(
    auth_file: &Path,
    environment_api_key: Option<String>,
) -> LocalAuthStatus {
    if let Some(auth) = read_json(auth_file) {
        if let Some(id_token) = auth
            .get("tokens")
            .and_then(|tokens| tokens.get("id_token"))
            .and_then(serde_json::Value::as_str)
        {
            let account_masked = jwt_claims(id_token)
                .and_then(|claims| str_field(&claims, "email"))
                .and_then(|email| mask_account(&email));
            return LocalAuthStatus::Authenticated { account_masked };
        }
        if auth
            .get("tokens")
            .and_then(|tokens| str_field(tokens, "access_token"))
            .is_some()
            || str_field(&auth, "OPENAI_API_KEY").is_some()
        {
            return LocalAuthStatus::Authenticated {
                account_masked: None,
            };
        }
    }
    if environment_api_key.is_some_and(|key| !key.trim().is_empty()) {
        return LocalAuthStatus::Authenticated {
            account_masked: None,
        };
    }
    LocalAuthStatus::NeedsAuth {
        login_command: Some(LOGIN_COMMAND.into()),
    }
}

async fn check_codex_local_auth(_cancel: CancellationToken) -> LocalAuthStatus {
    let Some(home) = agent_harness::executable::home_dir() else {
        return LocalAuthStatus::Unknown;
    };
    let codex_home = env_dir("CODEX_HOME").unwrap_or_else(|| home.join(".codex"));
    let auth_file = codex_home.join("auth.json");
    let environment_api_key = std::env::var("OPENAI_API_KEY").ok();
    evaluate_local_auth(&auth_file, environment_api_key)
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
        crate::resolve_codex_executable,
        Arc::new(|cancel| Box::pin(check_codex_local_auth(cancel))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use agent_harness::ProviderAvailability;
    use base64::Engine as _;

    #[cfg(unix)]
    fn write_executable(path: &Path, body: &str) -> std::io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(path, body)?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))
    }

    fn jwt_with_email(email: &str) -> String {
        let header = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(r#"{"alg":"none"}"#);
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .encode(format!(r#"{{"email":"{email}"}}"#));
        format!("{header}.{payload}.sig")
    }

    #[tokio::test]
    async fn missing_binary_reports_not_installed() {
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
    async fn detects_needs_auth_api_key_and_masked_jwt_email() -> std::io::Result<()> {
        let directory = tempfile::tempdir()?;
        let executable = directory.path().join("codex");
        write_executable(&executable, "#!/bin/sh\necho 'codex-cli 0.42.0'\n")?;
        let auth_file = directory.path().join("auth.json");

        let auth_for_probe = auth_file.clone();
        let executable_for_probe = executable.clone();
        let probe = build_probe(
            move || Some(executable_for_probe.clone()),
            Arc::new(move |_| {
                let auth_file = auth_for_probe.clone();
                Box::pin(async move { evaluate_local_auth(&auth_file, None) })
            }),
        );

        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::NeedsAuth {
                login_command: Some(LOGIN_COMMAND.into()),
            }
        );

        std::fs::write(&auth_file, r#"{"OPENAI_API_KEY":"sk-secret"}"#)?;
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::Ready {
                version: Some("0.42.0".into()),
                account_masked: None,
            }
        );

        let token = jwt_with_email("dev@moon.dev");
        std::fs::write(
            &auth_file,
            format!(r#"{{"tokens":{{"id_token":"{token}"}}}}"#),
        )?;
        assert_eq!(
            probe.probe(CancellationToken::new()).await,
            ProviderAvailability::Ready {
                version: Some("0.42.0".into()),
                account_masked: Some("d***@…".into()),
            }
        );
        Ok(())
    }
}
