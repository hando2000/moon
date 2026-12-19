<div align="center">
  <img src="assets/images/moon_icon.png" alt="" width="88">
  <h1>Moon</h1>
  <p><strong>A native code editor built for speed — and for builders who want to reshape it.</strong></p>
  <p>Rust · GPUI · plugin kernel · macOS Apple Silicon</p>
  <p>
    <a href="#workspace">Workspace</a> ·
    <a href="#onboarding">Onboarding</a> ·
    <a href="#colors">Colors</a> ·
    <a href="#plugin-architecture">Plugins</a> ·
    <a href="#install">Install</a> ·
    <a href="CONTRIBUTING.md">Contribute</a>
  </p>
</div>

<p align="center">
  <img src="docs/workspace.png" alt="Moon workspace: editor, agent panel, terminal, and permission prompt in Nocturne">
</p>

Moon is a fork of Zed that treats **performance as a default** and **plugins as the product surface**. The UI renders on the GPU through [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui). Features start through a small kernel with hard dependency rings — so you can ship an agent, a review lens, or a new workspace surface without dragging the whole IDE with you.

Bring the CLI agent you already use. Review what it changes before you keep it. Start only the features you need from the same binary.

## Workspace

Agents work beside your code — inline proposals, a session rail, terminal output, and permission prompts in one frame. You decide what stays. Same layout in **Daymoon**:

<p align="center">
  <img src="docs/workspace-daymoon.png" alt="Workspace in Daymoon: editor, agent panel, and permission prompt" width="900">
</p>

## Onboarding

Six guided steps: welcome, theme, keymap, agents, profile, first light. Connect the CLIs you already have — nothing leaves your machine until you start a session.

<p align="center">
  <img src="docs/onboarding.png" alt="Onboarding: connect your agents with orbit visual" width="900">
</p>

<p align="center">
  <img src="docs/onboarding-daymoon.png" alt="Onboarding in Daymoon" width="900">
</p>

Home keeps recent projects as a constellation and shows which agents are ready:

<p align="center">
  <img src="docs/home.png" alt="Home constellation of recent projects and agent status" width="900">
</p>

## Colors

Two light sources, never mixed by accident:

| Role | Scale | Accent | Meaning |
| --- | --- | --- | --- |
| **You** | Selene (blue) | `#9FB4FF` / `#5468CF` | Focus, selection, Allow / Accept / Continue |
| **Agents** | Harvest (gold) | `#F5C46B` / `#AD7426` | Proposals, orbit marks, “needs you”, ghost text |

Themes share one token set: **Nocturne** (dark), **Daymoon** (light), **Eclipse** (high contrast). Surfaces step through Mare; body text through Regolith. Status colors always ship with an icon — Aurora success, Solarflare error, Eclipse-orange warning.

Browse the live theme at [`assets/themes/moon/moon.json`](assets/themes/moon/moon.json).

## Why Moon

| | |
| --- | --- |
| **Native speed** | Written in Rust. Layout and paint run through GPUI on Metal — the same stack that targets fluid, high-refresh editing, not Electron chrome. |
| **Plugin-first** | Agents, IDE tools, and workspace surfaces are plugins with typed service keys, effect scopes, and CI-enforced rings. Failures stay isolated; the editor keeps opening. |
| **Creative freedom** | Implement `moon_kernel::Plugin`, register it in bootstrap, and you own the feature. Reversible plugins can start and stop while Moon runs. |
| **Agent-native** | Claude Code, Codex, OpenCode, Antigravity, Grok, and a native DeepSeek path share one chat surface and one permission gate. |

If you care about **how an editor is composed** — not only what it ships — Moon is built for you.

## Plugin architecture

Moon does not bolt plugins onto a monolith. The desktop boots a kernel; everything optional is a plugin.

```mermaid
flowchart LR
    App["App composition"] --> Kernel["moon_kernel"]
    Kernel --> Rings["kernel → spi → host → plugin"]
    Rings --> Agents["Agent providers"]
    Rings --> IDE["Editor features"]
    Rings --> Review["Review / Orbit / Home"]
    Agents --> SPI["agent_spi contracts"]
    Review --> SPI
```

| Ring | Role | Examples |
| --- | --- | --- |
| `kernel` | Registry, service keys, effect scopes | `moon_kernel` |
| `spi` | Shared traits and value types | `agent_spi` |
| `host` | Libraries plugins build on | `agent_harness`, `workspace_spi` |
| `plugin` | A feature the app starts | `agent_chat`, `plugin_agent_*`, `git_ui` |
| `app` | Composition root only | `moon` |

**Rules that keep the tree honest**

- Plugins never depend on other plugins — they talk through SPIs and host crates.
- `cargo xtask check-rings` fails the PR if a dependency crosses a ring.
- Reversible plugins own every subscription and task in an `EffectScope`; deactivate must leave the registry clean.
- One-way bootstrap stages wrap legacy `init` once; optional features activate independently so a broken provider cannot sink the session.

**Ship your own feature**

1. Create a crate with `ring = "plugin"` (name it `plugin_*` for new surfaces).
2. Implement `moon_kernel::Plugin` — manifest, service keys, `activate`.
3. Share types through an SPI or host crate.
4. Register it from `apps/desktop/src/bootstrap.rs`.
5. Add a reversibility test if it can stop at runtime.

The [architecture guide](docs/architecture.md) is the rulebook. Start from the [Codex adapter](agents/plugin_agent_codex) or [agent review](agents/plugin_agent_review) to see a full path from config to UI.

```sh
cargo xtask check-rings
cargo xtask plugin-lints
cargo test --locked -p moon_kernel
make check
```

## Features

- **Bring your own agent.** Claude Code, Codex, OpenCode, Antigravity, and Grok run through their CLIs and keep their own sign-in. A native DeepSeek agent talks to the API directly.
- **Review before you keep it.** Agent edits are tracked per file and per hunk — accept, reject, or recover partial changes with the editor still open.
- **Permission prompts.** Moon asks before a command or file write, routes requests into chat and actionable notifications, and can remember what you allowed.
- **Orbit and Ask.** Inline Ask hand-off, session modes, and an Orbit rail keep agent work next to the code.
- **Runtime profiles.** Minimal, Standard, and Creator start different feature sets from one build.
- **Moon themes.** Nocturne, Daymoon, Eclipse, and Nocturne Translucent — plus Night mode and a startup splash.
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
curl -fsSL https://raw.githubusercontent.com/handonn2000/moon/main/script/install.sh | MOON_VERSION=0.2.0 sh
```

If `moon` is not found in your terminal afterwards, add `~/.local/bin` to your `PATH`:

```sh
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc
source ~/.zshrc
```

### Homebrew

The cask in [`packaging/homebrew/moon.rb`](packaging/homebrew/moon.rb) is published as the [`handonn2000/homebrew-moon`](https://github.com/handonn2000/homebrew-moon) tap:

```sh
brew tap handonn2000/moon
brew trust handonn2000/moon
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

Moon checks GitHub Releases at launch and every 12 hours, downloads a new version in the background, and shows **Restart to update** in the title bar. **Moon → Check for Updates** checks right away. This works for the install script, Homebrew and DMG installs alike; turn it off with `"auto_update": false`. Moon 0.2.0 shipped with automatic checks off, so on 0.2.0 run **Check for Updates** once. Moon refuses any update whose signature does not match its built-in public key.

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

```sh
rm -rf /Applications/Moon.app
rm -f ~/.local/bin/moon
```

### Remove settings, data, caches and logs

```sh
rm -rf ~/.config/moon
rm -rf ~/Library/Application\ Support/Moon
rm -rf ~/Library/Caches/Moon
rm -rf ~/Library/Caches/io.github.handonn2000.Moon
rm -rf ~/Library/HTTPStorages/io.github.handonn2000.Moon
rm -rf ~/Library/Logs/Moon
rm -rf ~/.local/state/Moon
rm -f  ~/Library/Preferences/io.github.handonn2000.Moon.plist
rm -rf ~/Library/Saved\ Application\ State/io.github.handonn2000.Moon.savedState
```

This does not touch the agent CLIs themselves or their sign-ins.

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
| `make run-minimal` | Editor, file finder and search | Patching a config or reading logs |
| `make run` | Standard: Git, terminal, debugging, navigation, extensions and agents | A full feature end to end |
| `make run-creator` | Standard plus the plugin kernel inspector | Debugging your own plugins |

Profiles control activation at startup. Switching profiles requires a restart.

## Make it yours

Put project settings in `.moon/settings.json` at the project root:

```json
{
  "tab_size": 2,
  "preferred_line_length": 88,
  "wrap_guides": [88]
}
```

Keep personal preferences in `~/.config/moon/settings.json`. Browse the [default settings](assets/settings/default.json) or the [theme definitions](assets/themes/moon/moon.json).

### Agents

Open **Agent settings** to check Claude Code, Codex, OpenCode, Antigravity or Grok. Each CLI manages its own authentication. Finding an executable only confirms that Moon can locate it.

### Native DeepSeek agent

Set `MOON_NATIVE_DEEPSEEK_API_KEY` in the environment of the Moon process, then choose **DeepSeek** in a new agent chat. Set `MOON_NATIVE_DEEPSEEK_MODEL` to override the default `deepseek-flash` model. Set `MOON_NATIVE_DEEPSEEK_LOOP` to `native-programmatic` to have the model write Rhai scripts that call tools and return only the results it needs, instead of calling one tool per step.

The agent can read unsaved editor text and diagnostics. Approved edits stay in the buffer until you save, and one Undo reverses each tool edit. Prompts and tool results used by the model are sent to DeepSeek.

## Where to look

| Path | What you can change |
| --- | --- |
| [docs/architecture.md](docs/architecture.md) | Rings, lifecycle, how to write a plugin |
| [Runtime profiles](apps/desktop/src/moon/runtime_profiles.rs) | Which feature groups a profile starts |
| [Desktop bootstrap](apps/desktop/src/bootstrap.rs) | Register a feature or provider |
| [Plugin kernel](core/moon_kernel) | Activation, service keys, effect scopes |
| [Agent interfaces](agents/agent_spi) | Contracts shared by providers and chat |
| [Codex adapter](agents/plugin_agent_codex) | A concrete provider end to end |

See the [contribution guide](CONTRIBUTING.md), [security policy](SECURITY.md) and [release notes](.github/release/CHANGELOG.md).

## Licensing

Moon is derived from Wu and Zed. See [NOTICE](NOTICE) for source history and credits. The editor uses [GPL-3.0-or-later](LICENSE-GPL), with [Apache-2.0](LICENSE-APACHE) and other components as marked.
