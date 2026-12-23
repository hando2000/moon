# Installing and updating Moon

Moon targets macOS (Apple Silicon / `aarch64`). Release builds are ad-hoc signed rather than notarized with an Apple Developer ID, and updates are verified with Moon's own Ed25519 [minisign](https://jedisct1.github.io/minisign/) signing key plus SHA-256.

## Install on macOS

### Recommended: `install.sh`

Installing with `curl` does not go through a web browser, so macOS does not attach a `com.apple.quarantine` attribute:

```sh
curl -fsSL https://raw.githubusercontent.com/handonn2000/moon/main/script/install.sh | sh
```

- Downloads `Moon-aarch64.tar.gz` and `SHA256SUMS.txt` from the latest GitHub Release (or pin a release with `MOON_VERSION=0.1.0`).
- Verifies the SHA-256 digest before unpacking, and also verifies `Moon-aarch64.tar.gz.minisig` automatically if `minisign` is installed (`brew install minisign`).
- Installs `Moon.app` into `/Applications`, falling back to `~/Applications` when `/Applications` is not writable.
- Links the CLI to `~/.local/bin/moon`.

To uninstall:

```sh
curl -fsSL https://raw.githubusercontent.com/handonn2000/moon/main/script/install.sh | sh -s -- --uninstall
```

### Homebrew

The cask in `packaging/homebrew/moon.rb` is published as the [`handonn2000/homebrew-moon`](https://github.com/handonn2000/homebrew-moon) tap:

```sh
brew tap handonn2000/moon
brew trust handonn2000/moon
brew install --cask moon
```

Homebrew 7 refuses to load a cask from a third-party tap until that tap is trusted. `brew trust` records that choice locally.

The cask's postflight step removes `com.apple.quarantine` from `Moon.app` and links the `moon` CLI.

### Command line

Both `install.sh` and Homebrew install a `moon` CLI wrapper (`~/.local/bin/moon` for `install.sh`). Add `~/.local/bin` to your `PATH` if it is not already present:

```sh
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc
source ~/.zshrc
```

## Gatekeeper warning when downloading via a browser

Because Moon is ad-hoc signed without an Apple Developer ID, downloading `Moon-aarch64.dmg` through Safari, Chrome, or another browser causes macOS to tag the file with `com.apple.quarantine`. Opening a quarantined ad-hoc app triggers a macOS Gatekeeper warning ("Moon cannot be opened because the developer cannot be verified" or "Moon is damaged and can't be opened").

Prefer `install.sh` or Homebrew above. If you already dragged `Moon.app` from a browser-downloaded DMG into `/Applications`, clear the quarantine attribute before opening it:

```sh
xattr -dr com.apple.quarantine /Applications/Moon.app
```

You can also verify the downloaded DMG manually before opening it:

```sh
shasum -a 256 -c SHA256SUMS.txt --ignore-missing
minisign -V -p crates/auto_update/moon_update.pub -m Moon-aarch64.dmg
```

## Updating Moon

Moon updates itself, whether it was installed with `install.sh`, Homebrew or the DMG:

- It checks GitHub Releases at launch and every 12 hours (`"auto_update": true`, the default). Set `"auto_update": false` in settings, or turn off **Auto Update** in Settings, to stop the automatic checks.
- **Moon → Check for Updates** (`auto_update::Check`) checks right away and says so when you already have the latest version.
- A new release downloads in the background and shows **Restart to update** in the title bar. Moon asks first if an agent session is still working.
- Moon 0.2.0 shipped with automatic checks off. On 0.2.0, run **Check for Updates** once; later versions check on their own.
- Re-running `install.sh` also installs the latest release. The Homebrew cask is marked `auto_updates`, so `brew upgrade` leaves Moon's own updates alone (`brew upgrade --greedy --cask moon` forces it).

Moon replaces the app in place, so the folder that holds `Moon.app` must be writable by your user. Releases are ad-hoc signed, so after an update macOS may ask once more for permission to use Moon's Keychain items.

When Moon's built-in updater downloads a release (`Moon-aarch64.dmg`), it also downloads `Moon-aarch64.dmg.minisig` and verifies:

1. The GitHub Release SHA-256 digest matches the downloaded file.
2. The Ed25519 minisign signature matches Moon's embedded public key (`crates/auto_update/moon_update.pub`).

If the signature file is missing, malformed, signed with a different key, or does not match the downloaded payload, Moon deletes the downloaded file, refuses to install, and reports the verification error.

### Maintainer key setup

Maintainers generate the Ed25519 minisign release keypair once (never commit the secret key):

```sh
script/release-key
gh secret set MOON_UPDATE_SECRET_KEY < "${XDG_CONFIG_HOME:-$HOME/.config}/moon/moon_update.key"
```

Commit `crates/auto_update/moon_update.pub` (and the synced key in `script/install.sh`) before cutting a release tag `v*`. The `.github/workflows/release.yml` workflow fails fast if `MOON_UPDATE_SECRET_KEY` or `crates/auto_update/moon_update.pub` is missing.

## Update smoke test

### Automated unit verification

Run the `auto_update` test suite to verify valid signatures, tampered payloads, wrong public keys, missing `.minisig` files, corrupt signatures, and fail-closed behavior when no key is configured:

```sh
cargo test -p auto_update
```

### End-to-end release smoke test

Before publishing a release to users:

1. **Generate and configure keys (first release only):** run `script/release-key`, upload `MOON_UPDATE_SECRET_KEY` via `gh secret set`, and commit `crates/auto_update/moon_update.pub` + `script/install.sh`.
2. **Dry-run the release workflow:** trigger `.github/workflows/release.yml` via `workflow_dispatch` (macOS Apple Silicon enabled) and confirm:
   - The job fails fast with a clear error when `MOON_UPDATE_SECRET_KEY` is absent.
   - With the secret set, `Moon-aarch64.dmg`, `Moon-aarch64.dmg.minisig`, `Moon-aarch64.tar.gz`, `Moon-aarch64.tar.gz.minisig`, and per-platform `SHA256SUMS-*.txt` files are produced and pass `minisign -V -p crates/auto_update/moon_update.pub`. The release job must publish a combined `SHA256SUMS.txt` (that is the file `install.sh` downloads).
3. **Test `install.sh` cleanly:** install the built tarball into a temporary directory with `MOON_BUNDLE_PATH`, `MOON_CHECKSUMS_PATH`, `MOON_INSTALL_DIR`, and launch `Moon.app` to verify no Gatekeeper prompt appears. Test `--uninstall` removes the app and CLI symlink.
4. **Test in-app update rejection & acceptance:**
   - Verify a build with version `N` updates cleanly to a signed release `N+1` using the matching `Moon-aarch64.dmg` + `Moon-aarch64.dmg.minisig`.
   - Verify tampering with `Moon-aarch64.dmg`, swapping `.minisig` from another keypair, or omitting `.minisig` causes `auto_update::Check` to reject the update with a clear error and leave the installed app untouched.

## Build Moon from source

Use a checkout of this repository and follow the [development instructions](../README.md#development) to set up the pinned Rust toolchain and platform dependencies. Run the desktop app from the repository root:

```sh
cargo run --locked -p moon --bin moon
```

To open a local project with a separate Moon data directory, pass a directory dedicated to Moon:

```sh
cargo run --locked -p moon --bin moon -- --user-data-dir /path/to/moon-data /path/to/project
```

### Development build

Use the Rust toolchain pinned in `rust-toolchain.toml`. On macOS install Xcode command line tools and Homebrew `lld` (`brew install lld`). On Linux review `script/linux` before using it to install system packages. Windows requires the MSVC Rust target and Visual Studio C++ build tools with a Windows SDK.

On macOS and Linux with Make:

```sh
make build
make run
```

On macOS the Makefile enables runtime shaders. For an isolated first launch after building, run `target/debug/moon --user-data-dir "$(mktemp -d)"`. Keep one Cargo build active at a time when disk space is limited. Run `script/clean-target` now and then to remove stale outputs and old incremental caches from `target/`.
