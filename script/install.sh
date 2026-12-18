#!/usr/bin/env sh
set -eu

# Installs or uninstalls Moon from GitHub Releases without going through a
# browser (so macOS does not attach a quarantine attribute).
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/handonn2000/moon/main/script/install.sh | sh
#   curl -fsSL https://raw.githubusercontent.com/handonn2000/moon/main/script/install.sh | sh -s -- --uninstall
#
# Optional environment variables:
#   MOON_VERSION=0.1.0        Install a specific release tag (default: latest)
#   MOON_INSTALL_DIR=/path    Override macOS install directory (/Applications or ~/Applications)
#   MOON_PUBLIC_KEY=RW...     Override the embedded minisign Ed25519 public key
#   MOON_BUNDLE_PATH=/path    Install from a local .tar.gz or .dmg instead of downloading
#   MOON_CHECKSUMS_PATH=/path Local SHA256SUMS.txt for MOON_BUNDLE_PATH verification
#   MOON_SIGNATURE_PATH=/path Local .minisig file for MOON_BUNDLE_PATH verification

# Updated automatically by script/release-key when generating Moon's release keypair.
MOON_UPDATE_PUBLIC_KEY="RWS0yQdNPnUjg/RijJbJmih2dwLryUaPI3pALZC1TsRLLjeXSXugHDRK"

temp=""

cleanup() {
    if [ -n "$temp" ] && [ -d "$temp" ]; then
        if [ -d "$temp/mount" ]; then
            hdiutil detach -quiet "$temp/mount" >/dev/null 2>&1 || true
        fi
        rm -rf "$temp"
    fi
}

trap cleanup EXIT

usage() {
    cat <<EOF
Usage: ${0##*/} [--uninstall | --help]

Install Moon from GitHub Releases (verifying SHA-256 and, when minisign is
installed, its Ed25519 minisign signature).

Options:
  --uninstall    Remove Moon.app and the ~/.local/bin/moon CLI symlink
  -h, --help     Show this help and exit

Environment variables:
  MOON_VERSION        Release version to install (default: latest)
  MOON_INSTALL_DIR    macOS destination directory (default: /Applications,
                      falling back to ~/Applications if not writable)
  MOON_PUBLIC_KEY     Minisign public key (base64) for signature verification
  MOON_BUNDLE_PATH    Local .tar.gz or .dmg archive to install offline
EOF
}

download_to() {
    url="$1"
    dest="$2"
    if command -v curl >/dev/null 2>&1; then
        command curl -fsSL "$url" -o "$dest"
    elif command -v wget >/dev/null 2>&1; then
        wget -q -O "$dest" "$url"
    else
        echo "Error: could not find 'curl' or 'wget' in PATH" >&2
        exit 1
    fi
}

# v0.2.0 published only SHA256SUMS-<platform>-<arch>.txt. Later releases
# publish a combined SHA256SUMS.txt. Accept either name.
fetch_checksums() {
    dest="$1"
    combined_name="SHA256SUMS.txt"
    per_platform_name="SHA256SUMS-${platform}-${arch}.txt"

    rm -f "$dest"
    if download_to "$download_base/$combined_name" "$dest" 2>/dev/null; then
        return 0
    fi
    rm -f "$dest"
    if download_to "$download_base/$per_platform_name" "$dest" 2>/dev/null; then
        return 0
    fi
    rm -f "$dest"
    echo "Error: could not download $combined_name or $per_platform_name from $download_base" >&2
    return 1
}

sha256_file() {
    file="$1"
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$file" | awk '{print $1}'
    elif command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file" | awk '{print $1}'
    else
        echo "Error: could not find 'shasum' or 'sha256sum' to verify SHA-256" >&2
        exit 1
    fi
}

verify_sha256() {
    file="$1"
    asset_name="$2"
    checksums_file="$3"

    expected="$(awk -v name="$asset_name" '
        {
            target = $2
            sub(/^\*/, "", target)
            if (target == name) {
                print tolower($1)
                exit
            }
        }
    ' "$checksums_file")"

    if [ -z "$expected" ]; then
        echo "Error: SHA-256 checksum for $asset_name not found in checksums file" >&2
        exit 1
    fi

    actual="$(sha256_file "$file" | tr '[:upper:]' '[:lower:]')"
    if [ "$actual" != "$expected" ]; then
        echo "Error: SHA-256 mismatch for $asset_name" >&2
        echo "  expected: $expected" >&2
        echo "  actual:   $actual" >&2
        exit 1
    fi

    echo "Verified SHA-256 for $asset_name"
}

verify_minisig() {
    file="$1"
    asset_name="$2"
    sig_file="$3"

    if ! command -v minisign >/dev/null 2>&1; then
        echo "Note: minisign not found; verified SHA-256 only (install minisign to also verify Ed25519 signatures)."
        return 0
    fi

    if [ -z "$public_key" ]; then
        echo "Warning: minisign is installed, but no Moon public key is configured; skipping signature verification." >&2
        if [ "${MOON_REQUIRE_SIGNATURE:-0}" = "1" ]; then
            echo "Error: MOON_REQUIRE_SIGNATURE=1 requires MOON_PUBLIC_KEY to be set." >&2
            exit 1
        fi
        return 0
    fi

    if [ ! -f "$sig_file" ]; then
        echo "Error: missing signature file ($asset_name.minisig) for $asset_name" >&2
        exit 1
    fi

    if ! minisign -V -P "$public_key" -m "$file" -x "$sig_file" >/dev/null; then
        echo "Error: minisign signature verification failed for $asset_name" >&2
        exit 1
    fi

    echo "Verified minisign signature for $asset_name"
}

resolve_macos_install_dir() {
    app_name="$1"
    if [ -n "${MOON_INSTALL_DIR:-}" ]; then
        mkdir -p "$MOON_INSTALL_DIR"
        printf '%s\n' "$MOON_INSTALL_DIR"
        return 0
    fi

    if [ -d "/Applications" ] && [ -w "/Applications" ] && { [ ! -e "/Applications/$app_name" ] || [ -w "/Applications/$app_name" ]; }; then
        printf '%s\n' "/Applications"
        return 0
    fi

    fallback_dir="$HOME/Applications"
    mkdir -p "$fallback_dir"
    echo "No write permission for /Applications; installing to $fallback_dir" >&2
    printf '%s\n' "$fallback_dir"
}

macos() {
    asset_name="Moon-$arch.tar.gz"
    archive_path="$temp/$asset_name"

    if [ -n "$bundle_path" ]; then
        if [ ! -f "$bundle_path" ]; then
            echo "Error: MOON_BUNDLE_PATH does not exist: $bundle_path" >&2
            exit 1
        fi
        asset_name="$(basename "$bundle_path")"
        archive_path="$temp/$asset_name"
        cp "$bundle_path" "$archive_path"

        if [ -n "${MOON_CHECKSUMS_PATH:-}" ]; then
            verify_sha256 "$archive_path" "$asset_name" "$MOON_CHECKSUMS_PATH"
        fi
        local_sig="${MOON_SIGNATURE_PATH:-${bundle_path}.minisig}"
        if [ -f "$local_sig" ]; then
            verify_minisig "$archive_path" "$asset_name" "$local_sig"
        elif [ -n "${MOON_SIGNATURE_PATH:-}" ]; then
            echo "Error: MOON_SIGNATURE_PATH does not exist: $MOON_SIGNATURE_PATH" >&2
            exit 1
        fi
    else
        echo "Downloading Moon version: $version ($arch)"
        download_to "$download_base/$asset_name" "$archive_path"
        fetch_checksums "$temp/SHA256SUMS.txt"
        verify_sha256 "$archive_path" "$asset_name" "$temp/SHA256SUMS.txt"

        if command -v minisign >/dev/null 2>&1 && [ -n "$public_key" ]; then
            download_to "$download_base/$asset_name.minisig" "$temp/$asset_name.minisig"
        fi
        verify_minisig "$archive_path" "$asset_name" "$temp/$asset_name.minisig"
    fi

    case "$archive_path" in
        *.dmg)
            hdiutil attach -quiet "$archive_path" -mountpoint "$temp/mount"
            app="$(cd "$temp/mount/" && echo *.app)"
            src_app="$temp/mount/$app"
            ;;
        *.tar.gz|*.tgz)
            mkdir -p "$temp/extract"
            tar -xzf "$archive_path" -C "$temp/extract"
            app="$(cd "$temp/extract/" && echo *.app)"
            src_app="$temp/extract/$app"
            ;;
        *)
            echo "Error: unsupported macOS bundle format: $archive_path" >&2
            exit 1
            ;;
    esac

    if [ ! -d "$src_app" ]; then
        echo "Error: extracted archive did not contain a .app bundle" >&2
        exit 1
    fi

    install_dir="$(resolve_macos_install_dir "$app")"
    dest_app="$install_dir/$app"

    echo "Installing $app to $dest_app"
    if [ -d "$dest_app" ]; then
        echo "Removing existing $dest_app"
        rm -rf "$dest_app"
    fi
    ditto "$src_app" "$dest_app"

    if [ -d "$temp/mount" ]; then
        hdiutil detach -quiet "$temp/mount"
    fi

    if command -v xattr >/dev/null 2>&1; then
        xattr -dr com.apple.quarantine "$dest_app" 2>/dev/null || true
    fi

    mkdir -p "$HOME/.local/bin"
    ln -sf "$dest_app/Contents/MacOS/cli" "$HOME/.local/bin/moon"
    echo "Installed $app to $dest_app"
}

uninstall_macos() {
    app="Moon.app"
    case "$channel" in
        dev)
            app="Moon Dev.app"
            ;;
    esac

    removed=0
    for dir in "${MOON_INSTALL_DIR:-}" "/Applications" "$HOME/Applications"; do
        [ -n "$dir" ] || continue
        target="$dir/$app"
        if [ -d "$target" ]; then
            if [ -w "$dir" ] && [ -w "$target" ]; then
                rm -rf "$target"
                echo "Removed $target"
                removed=1
            else
                echo "Error: no permission to remove $target (try removing it with sudo or Finder)" >&2
                exit 1
            fi
        fi
    done

    if [ -L "$HOME/.local/bin/moon" ] || [ -f "$HOME/.local/bin/moon" ]; then
        rm -f "$HOME/.local/bin/moon"
        echo "Removed $HOME/.local/bin/moon"
        removed=1
    fi

    if [ "$removed" -eq 0 ]; then
        echo "Moon does not appear to be installed."
    else
        echo "Moon has been uninstalled. User settings in ~/.config/moon were kept."
    fi
}

linux() {
    asset_name="moon-linux-$arch.tar.gz"
    archive_path="$temp/$asset_name"

    if [ -n "$bundle_path" ]; then
        cp "$bundle_path" "$archive_path"
        if [ -n "${MOON_CHECKSUMS_PATH:-}" ]; then
            verify_sha256 "$archive_path" "$(basename "$bundle_path")" "$MOON_CHECKSUMS_PATH"
        fi
    else
        echo "Downloading Moon version: $version ($arch)"
        download_to "$download_base/$asset_name" "$archive_path"
        if fetch_checksums "$temp/SHA256SUMS.txt"; then
            verify_sha256 "$archive_path" "$asset_name" "$temp/SHA256SUMS.txt"
        fi
        if command -v minisign >/dev/null 2>&1 && [ -n "$public_key" ]; then
            download_to "$download_base/$asset_name.minisig" "$temp/$asset_name.minisig"
            verify_minisig "$archive_path" "$asset_name" "$temp/$asset_name.minisig"
        fi
    fi

    suffix=""
    if [ "$channel" != "stable" ]; then
        suffix="-$channel"
    fi

    appid=""
    case "$channel" in
      stable)
        appid="io.github.handonn2000.Moon"
        ;;
      dev)
        appid="io.github.handonn2000.Moon-Dev"
        ;;
      *)
        echo "Unknown release channel: ${channel}. Using stable app ID."
        appid="io.github.handonn2000.Moon"
        ;;
    esac

    rm -rf "$HOME/.local/moon$suffix.app"
    mkdir -p "$HOME/.local/moon$suffix.app"
    tar -xzf "$archive_path" -C "$HOME/.local/"

    moon_editor="$HOME/.local/moon$suffix.app/libexec/moon-editor"
    if [ -f "$moon_editor" ] && command -v ldd >/dev/null 2>&1; then
        missing="$(ldd "$moon_editor" 2>/dev/null | sed -n 's/^[[:space:]]*\(.*\) => not found$/\1/p')"
        if [ -n "$missing" ]; then
            echo "Warning: your system is missing libraries that Moon needs:"
            echo "$missing" | sed 's/^/    /'
            echo "Install them with your package manager, or Moon will fail to start."
        fi
    fi

    mkdir -p "$HOME/.local/bin" "$HOME/.local/share/applications"
    ln -sf "$HOME/.local/moon$suffix.app/bin/moon" "$HOME/.local/bin/moon"

    desktop_file_path="$HOME/.local/share/applications/${appid}.desktop"
    src_dir="$HOME/.local/moon$suffix.app/share/applications"
    cp "$src_dir/${appid}.desktop" "${desktop_file_path}"
    sed -i "s|Icon=moon|Icon=$HOME/.local/moon$suffix.app/share/icons/hicolor/512x512/apps/moon.png|g" "${desktop_file_path}"
    sed -i "s|Exec=moon|Exec=$HOME/.local/moon$suffix.app/bin/moon|g" "${desktop_file_path}"
}

uninstall_linux() {
    suffix=""
    appid="io.github.handonn2000.Moon"
    if [ "$channel" != "stable" ]; then
        suffix="-$channel"
        appid="io.github.handonn2000.Moon-Dev"
    fi
    rm -rf "$HOME/.local/moon$suffix.app"
    rm -f "$HOME/.local/bin/moon"
    rm -f "$HOME/.local/share/applications/${appid}.desktop"
    echo "Moon has been uninstalled. User settings in ~/.config/moon were kept."
}

main() {
    action="install"
    while [ $# -gt 0 ]; do
        case "$1" in
            --uninstall)
                action="uninstall"
                shift
                ;;
            -h|--help)
                usage
                exit 0
                ;;
            *)
                echo "Error: unknown argument: $1" >&2
                usage >&2
                exit 1
                ;;
        esac
    done

    platform="$(uname -s)"
    arch="$(uname -m)"
    channel="${MOON_CHANNEL:-${ZED_CHANNEL:-stable}}"
    repo="handonn2000/moon"
    raw_version="${MOON_VERSION:-${ZED_VERSION:-latest}}"
    version="${raw_version#v}"
    bundle_path="${MOON_BUNDLE_PATH:-${ZED_BUNDLE_PATH:-}}"
    public_key="${MOON_PUBLIC_KEY:-$MOON_UPDATE_PUBLIC_KEY}"

    if [ "$platform" = "Darwin" ]; then
        platform="macos"
    elif [ "$platform" = "Linux" ]; then
        platform="linux"
    else
        echo "Unsupported platform $platform" >&2
        exit 1
    fi

    if [ "$action" = "uninstall" ]; then
        "uninstall_$platform"
        return 0
    fi

    if [ "$version" = "latest" ]; then
        download_base="https://github.com/$repo/releases/latest/download"
    else
        download_base="https://github.com/$repo/releases/download/v$version"
    fi

    if [ -n "${TMPDIR:-}" ] && [ -d "${TMPDIR}" ]; then
        temp="$(mktemp -d "${TMPDIR%/}/moon-XXXXXX")"
    else
        temp="$(mktemp -d "/tmp/moon-XXXXXX")"
    fi

    case "$platform-$arch" in
        macos-arm64* | linux-arm64* | linux-aarch64)
            arch="aarch64"
            ;;
        macos-x86* | linux-x86*)
            arch="x86_64"
            ;;
        *)
            echo "Unsupported platform or architecture: $platform-$arch" >&2
            exit 1
            ;;
    esac

    "$platform"

    if [ "$(command -v moon 2>/dev/null || true)" = "$HOME/.local/bin/moon" ]; then
        echo "Moon has been installed. Run with 'moon'"
    else
        echo "To run Moon from your terminal, add ~/.local/bin to your PATH:"
        case "${SHELL:-}" in
            *zsh)
                echo "   echo 'export PATH=\$HOME/.local/bin:\$PATH' >> ~/.zshrc"
                echo "   source ~/.zshrc"
                ;;
            *fish)
                echo "   fish_add_path -U $HOME/.local/bin"
                ;;
            *)
                echo "   echo 'export PATH=\$HOME/.local/bin:\$PATH' >> ~/.bashrc"
                echo "   source ~/.bashrc"
                ;;
        esac
        echo "To run Moon now: ~/.local/bin/moon"
    fi
}

main "$@"
