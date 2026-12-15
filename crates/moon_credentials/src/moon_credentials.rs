use anyhow::Result;
use std::{collections::HashMap, sync::Mutex};
use zeroize::Zeroizing;

pub struct CredentialKey<'a> {
    pub service: &'a str,
    pub account: &'a str,
}

pub trait CredentialStore: Send + Sync {
    fn read(&self, key: &CredentialKey<'_>) -> Result<Option<Zeroizing<Vec<u8>>>>;
    fn write(&self, key: &CredentialKey<'_>, secret: &[u8]) -> Result<()>;
    fn delete(&self, key: &CredentialKey<'_>) -> Result<()>;
    fn exists(&self, key: &CredentialKey<'_>) -> Result<bool> {
        Ok(self.read(key)?.is_some())
    }
}

type Secrets = HashMap<(String, String), Zeroizing<Vec<u8>>>;

#[derive(Default)]
pub struct MemoryStore(Mutex<Secrets>);

impl CredentialStore for MemoryStore {
    fn read(&self, key: &CredentialKey<'_>) -> Result<Option<Zeroizing<Vec<u8>>>> {
        Ok(self
            .0
            .lock()
            .map_err(|error| anyhow::anyhow!("credential store lock: {error}"))?
            .get(&(key.service.into(), key.account.into()))
            .cloned())
    }
    fn write(&self, key: &CredentialKey<'_>, secret: &[u8]) -> Result<()> {
        self.0
            .lock()
            .map_err(|error| anyhow::anyhow!("credential store lock: {error}"))?
            .insert(
                (key.service.into(), key.account.into()),
                Zeroizing::new(secret.to_vec()),
            );
        Ok(())
    }
    fn delete(&self, key: &CredentialKey<'_>) -> Result<()> {
        self.0
            .lock()
            .map_err(|error| anyhow::anyhow!("credential store lock: {error}"))?
            .remove(&(key.service.into(), key.account.into()));
        Ok(())
    }
}

pub struct KeychainStore;
#[cfg(target_os = "macos")]
impl CredentialStore for KeychainStore {
    fn read(&self, key: &CredentialKey<'_>) -> Result<Option<Zeroizing<Vec<u8>>>> {
        match security_framework::passwords::get_generic_password(key.service, key.account) {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(error) if error.code() == -25300 => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
    fn write(&self, key: &CredentialKey<'_>, secret: &[u8]) -> Result<()> {
        security_framework::passwords::set_generic_password(key.service, key.account, secret)?;
        Ok(())
    }
    fn delete(&self, key: &CredentialKey<'_>) -> Result<()> {
        match security_framework::passwords::delete_generic_password(key.service, key.account) {
            Ok(()) => Ok(()),
            Err(error) if error.code() == -25300 => Ok(()),
            Err(error) => Err(error.into()),
        }
    }
}
#[cfg(not(target_os = "macos"))]
impl CredentialStore for KeychainStore {
    fn read(&self, _: &CredentialKey<'_>) -> Result<Option<Zeroizing<Vec<u8>>>> {
        anyhow::bail!("Keychain is only available on macOS")
    }
    fn write(&self, _: &CredentialKey<'_>, _: &[u8]) -> Result<()> {
        anyhow::bail!("Keychain is only available on macOS")
    }
    fn delete(&self, _: &CredentialKey<'_>) -> Result<()> {
        anyhow::bail!("Keychain is only available on macOS")
    }
}
