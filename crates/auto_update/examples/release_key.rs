use anyhow::{Context as _, Result};
use minisign::{KeyAlgorithm, KeyPair};
use std::env;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::PathBuf;

fn main() -> Result<()> {
    let mut args = env::args_os().skip(1);
    let pub_path = PathBuf::from(
        args.next()
            .context("usage: release_key <public-key-path> <secret-key-path>")?,
    );
    let secret_path = PathBuf::from(
        args.next()
            .context("usage: release_key <public-key-path> <secret-key-path>")?,
    );
    if args.next().is_some() {
        anyhow::bail!("usage: release_key <public-key-path> <secret-key-path>");
    }

    let keypair = KeyPair::generate_unencrypted_keypair(KeyAlgorithm::Ed25519)
        .context("failed to generate Ed25519 minisign keypair")?;
    let public_box = keypair
        .pk
        .to_box()
        .context("failed to encode minisign public key")?
        .to_string();
    minisign_verify::PublicKey::decode(&public_box)
        .map_err(|error| anyhow::anyhow!("generated public key failed self-check: {error}"))?;

    let secret_box = keypair
        .sk
        .to_box(Some("minisign unencrypted secret key"))
        .context("failed to encode minisign secret key")?
        .to_string();

    if let Some(parent) = pub_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }
    if let Some(parent) = secret_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("failed to create directory {}", parent.display()))?;
    }

    fs::write(&pub_path, &public_box)
        .with_context(|| format!("failed to write public key to {}", pub_path.display()))?;

    let mut secret_file = create_secret_file(&secret_path)?;
    secret_file
        .write_all(secret_box.as_bytes())
        .with_context(|| format!("failed to write secret key to {}", secret_path.display()))?;
    secret_file
        .flush()
        .with_context(|| format!("failed to flush secret key at {}", secret_path.display()))?;

    Ok(())
}

fn create_secret_file(path: &PathBuf) -> Result<fs::File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let file = options
        .open(path)
        .with_context(|| format!("failed to create secret key file {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).with_context(|| {
            format!(
                "failed to set 0600 permissions on secret key file {}",
                path.display()
            )
        })?;
    }
    Ok(file)
}
