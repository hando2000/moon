use std::sync::Arc;

use agent_spi::{CancellationToken, ProviderAvailability, ProviderProbe};

pub(crate) struct ConfiguredProviderProbe;

#[async_trait::async_trait]
impl ProviderProbe for ConfiguredProviderProbe {
    async fn probe(&self, cancel: CancellationToken) -> ProviderAvailability {
        if cancel.is_cancelled() {
            return ProviderAvailability::Detecting;
        }
        ProviderAvailability::Ready {
            version: None,
            account_masked: None,
        }
    }
}

pub(crate) struct CredentialProviderProbe {
    pub(crate) store: Arc<dyn moon_credentials::CredentialStore>,
    pub(crate) environment: crate::native_agent_settings::Environment,
}

#[async_trait::async_trait]
impl ProviderProbe for CredentialProviderProbe {
    async fn probe(&self, cancel: CancellationToken) -> ProviderAvailability {
        if cancel.is_cancelled() {
            return ProviderAvailability::Detecting;
        }
        match crate::native_agent_settings::NativeAgentConfig::resolve(
            None,
            |name| (self.environment)(name),
            self.store.as_ref(),
        ) {
            Ok(Some(_)) => ProviderAvailability::Ready {
                version: None,
                account_masked: None,
            },
            Ok(None) => ProviderAvailability::NeedsKey,
            Err(error) => ProviderAvailability::Error {
                exit_code: None,
                output_tail: vec![util::redact::redact_secrets(&error.to_string())],
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use moon_credentials::{CredentialKey, CredentialStore as _, MemoryStore};

    fn deepseek_key() -> CredentialKey<'static> {
        CredentialKey {
            service: "moon.provider",
            account: "deepseek",
        }
    }

    #[test]
    fn configured_provider_is_ready() {
        assert!(
            futures::executor::block_on(ConfiguredProviderProbe.probe(CancellationToken::new()))
                .is_ready()
        );
    }

    #[test]
    fn cancelled_probe_returns_detecting() {
        let cancel = CancellationToken::new();
        cancel.cancel();
        let probe = CredentialProviderProbe {
            store: Arc::new(MemoryStore::default()),
            environment: Arc::new(|_| None),
        };
        assert_eq!(
            futures::executor::block_on(probe.probe(cancel)),
            ProviderAvailability::Detecting
        );
    }

    #[test]
    fn missing_key_is_reported() {
        let probe = CredentialProviderProbe {
            store: Arc::new(MemoryStore::default()),
            environment: Arc::new(|_| None),
        };
        assert_eq!(
            futures::executor::block_on(probe.probe(CancellationToken::new())),
            ProviderAvailability::NeedsKey
        );
    }

    #[test]
    fn configured_blank_and_deleted_keys_transition_between_needs_key_and_ready()
    -> anyhow::Result<()> {
        let store = Arc::new(MemoryStore::default());
        let key = deepseek_key();
        let probe = CredentialProviderProbe {
            store: store.clone(),
            environment: Arc::new(|_| None),
        };

        store.write(&key, b"   ")?;
        assert_eq!(
            futures::executor::block_on(probe.probe(CancellationToken::new())),
            ProviderAvailability::NeedsKey
        );

        store.write(&key, b"sk-secret")?;
        assert_eq!(
            futures::executor::block_on(probe.probe(CancellationToken::new())),
            ProviderAvailability::Ready {
                version: None,
                account_masked: None,
            }
        );

        store.delete(&key)?;
        assert_eq!(
            futures::executor::block_on(probe.probe(CancellationToken::new())),
            ProviderAvailability::NeedsKey
        );
        Ok(())
    }

    #[test]
    fn invalid_key_is_reported_as_error() -> anyhow::Result<()> {
        let store = Arc::new(MemoryStore::default());
        store.write(&deepseek_key(), &[0xff])?;
        let probe = CredentialProviderProbe {
            store,
            environment: Arc::new(|_| None),
        };
        assert!(matches!(
            futures::executor::block_on(probe.probe(CancellationToken::new())),
            ProviderAvailability::Error { .. }
        ));
        Ok(())
    }
}
