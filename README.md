<div align="center">
  <img src="assets/images/moon_icon.png" alt="" width="88">
  <h1>Moon</h1>
  <p><strong>A native, agent-ready code editor. Built in Rust with GPUI.</strong></p>
  <p>macOS on Apple Silicon</p>
  <p><a href="#install">Install</a> · <a href="#uninstall">Uninstall</a> · <a href="#build-from-source">Build from source</a> · <a href="#inside-moon">Architecture</a> · <a href="CONTRIBUTING.md">Contribute</a></p>
</div>

![Moon editing a Rust project with a file tree and a single editor pane](docs/editor.png)

Moon is a fork of Zed that treats coding agents as part of the editor. Bring the CLI agent you already use, review what it changes before you keep it, and start only the features you need from the same binary.

## Features

- **Bring your own agent.** Claude Code, Codex, OpenCode and Antigravity run through their own CLIs and keep their own sign-in. A native DeepSeek agent talks to the API directly.
- **Review agent changes.** Edits from an agent are tracked per file, so you can look through them and accept or reject them.
- **Permission prompts.** Moon asks before an agent runs a command or touches a file, and can remember what you allowed.
- **Notifications.** Moon tells you when an agent finishes or needs your input, even when the window is in the background.
- **Runtime profiles.** Minimal, Standard and Creator start different feature sets from one build.
- **Moon themes.** Nocturne, Daymoon, Eclipse and Nocturne Translucent.
- **Signed updates.** Every release is verified with SHA-256 and an Ed25519 [minisign](https://jedisct1.github.io/minisign/) signature before it is installed.

## Install

Moon runs on macOS with Apple Silicon (`aarch64`). Builds are ad-hoc signed, not notarized with an Apple Developer ID, so the install methods below avoid the browser on purpose. See [docs/INSTALL.md](docs/INSTALL.md) for details.

### Install script (recommended)

```sh
curl -fsSL https://raw.githubusercontent.com/handonn2000/moon/main/script/install.sh | sh
```

The script downloads `Moon-aarch64.tar.gz` from the latest [GitHub Release](https://github.com/handonn2000/moon/releases), checks its SHA-256 (and its minisign signature if `minisign` is installed), installs `Moon.app` into `/Applications` (or `~/Applications` if `/Applications` is not writable) and links the CLI to `~/.local/bin/moon`.

To install a specific version, set `MOON_VERSION`:

```sh
curl -fsSL https://raw.githubusercontent.com/handonn2000/moon/main/script/install.sh | MOON_VERSION=0.1.0 sh
```

If `moon` is not found in your terminal afterwards, add `~/.local/bin` to your `PATH`:

```sh
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc
source ~/.zshrc
```

### Homebrew

Once the `handonn2000/homebrew-moon` tap is published from [`packaging/homebrew/moon.rb`](packaging/homebrew/moon.rb):

```sh
brew tap handonn2000/moon
brew install --cask moon
```

The cask installs `Moon.app`, links the `moon` CLI and clears the quarantine flag for you.

### Manual download (DMG)

1. Download `Moon-aarch64.dmg` from the [Releases page](https://github.com/handonn2000/moon/releases).
2. Open the DMG and drag `Moon.app` into `/Applications`.
3. Clear the quarantine flag before the first launch (see below).

> [!WARNING]
> **Gatekeeper warning.** A DMG downloaded through Safari, Chrome or any other browser gets a `com.apple.quarantine` flag. Because Moon is not notarized, macOS then refuses to open it with *"Moon cannot be opened because the developer cannot be verified"* or *"Moon is damaged and can't be opened"*. The app is not damaged. Remove the flag and open it again:
>
> ```sh
> xattr -dr com.apple.quarantine /Applications/Moon.app
> ```
>
> Alternatively, try to open Moon once, then go to **System Settings → Privacy & Security** and click **Open Anyway**.

To check the download yourself before opening it, fetch `SHA256SUMS.txt` and `Moon-aarch64.dmg.minisig` from the same release:

```sh
shasum -a 256 -c SHA256SUMS.txt --ignore-missing
minisign -V -p crates/auto_update/moon_update.pub -m Moon-aarch64.dmg
```

### Updating

Automatic update checks are off by default. Run **auto update: check** from the command palette, set `"auto_update": true` in settings, or re-run the install script (`brew upgrade --cask moon` for Homebrew). Moon refuses any update whose signature does not match its built-in public key.

## Uninstall

### Installed with the script

```sh
curl -fsSL https://raw.githubusercontent.com/handonn2000/moon/main/script/install.sh | sh -s -- --uninstall
```

This removes `Moon.app` (from `/Applications` or `~/Applications`) and the `~/.local/bin/moon` CLI link. Your settings and data are kept.

### Installed with Homebrew

```sh
brew uninstall --cask moon        # app and CLI link
brew uninstall --zap --cask moon  # also settings, data, caches and logs
brew untap handonn2000/moon       # optional
```

### Installed manually

Move `/Applications/Moon.app` to the Trash, and remove the CLI link if you created one:

```sh
rm -rf /Applications/Moon.app
rm -f ~/.local/bin/moon
```

### Remove settings, data, caches and logs

The steps above keep your files so a reinstall picks up where you left off. To remove everything Moon stored on your Mac:

```sh
rm -rf ~/.config/moon                                         # settings, keymap, themes
rm -rf ~/Library/Application\ Support/Moon                    # database, extensions, agent data
rm -rf ~/Library/Caches/Moon                                  # temporary files
rm -rf ~/Library/Caches/io.github.handonn2000.Moon
rm -rf ~/Library/HTTPStorages/io.github.handonn2000.Moon
rm -rf ~/Library/Logs/Moon                                    # logs
rm -rf ~/.local/state/Moon
rm -f  ~/Library/Preferences/io.github.handonn2000.Moon.plist
rm -rf ~/Library/Saved\ Application\ State/io.github.handonn2000.Moon.savedState
```

This does not touch the agent CLIs themselves (Claude Code, Codex and so on) or their sign-ins.

## Build from source

Install the [build prerequisites](docs/INSTALL.md#development-build): Rust via rustup, Xcode command line tools and Homebrew `lld`. The repository pins the Rust toolchain.

```sh
git clone https://github.com/handonn2000/moon.git
cd moon
make run
```

Choose **Open folder** to start coding. You can skip agent setup entirely. To revisit the start screen, run **Show Welcome** from the command palette.

| Run | What starts | Try it for |
| --- | --- | --- |
| `make run-minimal` | Editor, file finder and search | Patching a config file or reading logs |
| `make run` | Standard adds Git, terminal, debugging, code navigation, previews, extensions and agents | Working through a feature end to end |
| `make run-creator` | Standard plus the plugin kernel inspector | Exploring how features start and debugging your own plugins |

Profiles control activation at startup. Switching profiles requires a restart.

## Make it yours

![Welcome screen with project actions, local providers and runtime profiles](docs/welcome.png)

Put project settings in `.moon/settings.json` at the project root:

```json
{
  "tab_size": 2,
  "preferred_line_length": 88,
  "wrap_guides": [88]
}
```

Keep personal preferences in user settings (`~/.config/moon/settings.json`). Browse the [default settings](assets/settings/default.json) or the [theme definitions](assets/themes/moon/moon.json).

### Agents

Open **Agent settings** to check Claude Code, Codex, OpenCode or Antigravity. Each CLI manages its own authentication. Finding an executable only confirms that Moon can locate it.

### Native DeepSeek agent

Set `MOON_NATIVE_DEEPSEEK_API_KEY` in the environment of the Moon process, then choose **DeepSeek** in a new agent chat. Set `MOON_NATIVE_DEEPSEEK_MODEL` to override the default `deepseek-flash` model. Set `MOON_NATIVE_DEEPSEEK_LOOP` to `native-programmatic` to have the model write Rhai scripts that call tools and return only the results it needs, instead of calling one tool per step.

The agent can read unsaved editor text and diagnostics. Approved edits stay in the buffer until you save, and one Undo reverses each tool edit. Prompts and tool results used by the model are sent to DeepSeek.

## Inside Moon

The chat UI and each agent provider meet at a shared interface, so a new provider can reuse the existing chat surface.

```mermaid
flowchart TD
    Desktop["Desktop bootstrap"] --> Profile["Runtime profile"]
    Profile --> Groups["Enabled feature groups"]
    Groups --> Chat["Agent chat"]
    Groups --> Provider["Provider plugin"]
    Groups --> Editor["Editor tools"]
    Chat --> SPI["Agent interfaces"]
    Provider --> SPI
    Editor --> SPI
```

The kernel runs five required bootstrap stages first. Optional features then start individually, so a failed provider is logged and skipped while the editor keeps opening.

| Where to look | What you can change |
| --- | --- |
| [Runtime profiles](apps/desktop/src/moon/runtime_profiles.rs) | Define which feature groups a profile starts |
| [Desktop bootstrap](apps/desktop/src/bootstrap.rs) | Register a feature or provider with the app |
| [Plugin kernel](core/moon_kernel) | Inspect activation, service keys and the lifetime of plugin effects |
| [Agent interfaces](agents/agent_spi) | See the contracts shared by providers and the chat UI |
| [Codex adapter](agents/plugin_agent_codex) | Follow a concrete provider from configuration to session events |

For a custom provider, create a plugin crate, implement `moon_kernel::Plugin` and register the adapter in `start_agents`. The [architecture guide](docs/architecture.md) explains which effects must be scoped and how to test deactivation. Moon checks dependency rules in code:

```sh
cargo xtask check-rings
cargo test --locked -p moon_kernel
make check
```

See the [contribution guide](CONTRIBUTING.md), [security policy](SECURITY.md) and [release notes](.github/release/CHANGELOG.md).

## Licensing

Moon is derived from Wu and Zed. See [NOTICE](NOTICE) for source history and credits. The editor uses [GPL-3.0-or-later](LICENSE-GPL), with [Apache-2.0](LICENSE-APACHE) and other components as marked.
