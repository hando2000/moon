<div align="center">
  <img src="assets/images/moon_icon.png" alt="" width="96">
  <h1>Moon</h1>
  <p><strong>The native code editor where every AI agent works beside you, and nothing lands until you say so.</strong></p>
  <p>
    <img alt="Platform: macOS Apple Silicon" src="https://img.shields.io/badge/macOS-Apple%20Silicon-1b1f2e">
    <img alt="Written in Rust" src="https://img.shields.io/badge/Rust-GPUI%20on%20Metal-5468cf">
    <img alt="License: GPL-3.0-or-later" src="https://img.shields.io/badge/license-GPL--3.0--or--later-ad7426">
  </p>
  <p>
    <a href="#install">Install</a> ·
    <a href="https://github.com/hando2000/moon/releases/latest">Latest release</a> ·
    <a href="#why-moon">Why Moon</a> ·
    <a href="#a-quick-tour">Tour</a> ·
    <a href="#build-a-plugin">Build a plugin</a> ·
    <a href="CONTRIBUTING.md">Contribute</a>
  </p>
</div>

<p align="center">
  <img src="docs/images/workspace-nocturne.png" alt="Moon in the Nocturne theme: file tree with Git status, a Rust file open, and the agent rail on the right" width="100%">
</p>

Moon is a Rust code editor that draws its whole UI on the GPU. It runs the coding agents you already use, Claude Code, Codex, OpenCode, Antigravity, Grok and DeepSeek, side by side in one window. Every edit an agent makes is tracked hunk by hunk, and you accept or reject it before it is yours.

```sh
curl -fsSL https://raw.githubusercontent.com/hando2000/moon/main/script/install.sh | sh
```

## Why Moon

**Native, not a browser.** Moon is a fork of [Zed](https://github.com/zed-industries/zed): Rust all the way down, laid out and painted by [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui) on Metal. There is no Chromium and no JavaScript runtime between your keystroke and the frame.

**Your agents, not ours.** Moon drives the agent CLIs you already pay for, with their own sign-in. Run Claude Code on one task and Codex on another, each in its own session on the Orbit rail. A native DeepSeek agent talks to the API directly when you want no CLI at all.

**Review before you keep.** Agent edits arrive as hunks in a Review tab: `⌘Y` accepts, `⌘⇧⌫` rejects, and the "why" sits above the diff. Files with unreviewed changes carry a ◐ mark in the tree and on their tab, and Moon will not commit or format them until you decide.

**One gate for every action.** A command, a file write or a network call from any agent stops at the same permission prompt. Allow once, allow always, or deny, and Moon remembers what you chose. Files that run code later, such as `build.rs` or a Git hook, ask again each time, unless you gave that chat full access.

**Rewind any turn.** Moon keeps a checkpoint before every agent turn. Go back to before any of them, and the edits you made yourself stay.

**A sandbox for commands.** Commands that Moon's own agent runs with your permission are confined by Seatbelt on macOS and bubblewrap on Linux: they write only to your project and its caches, cannot read known credential files such as SSH keys, and have no network unless you allow it.

**Two lights, never mixed up.** Blue (Selene) is you: focus, selection, the buttons you press. Gold (Harvest) is an agent: proposals, ghost text, "needs you". You can tell at a glance who touched what.

**A plugin kernel, not a monolith.** Every optional feature, agents included, is a plugin that starts through a small kernel. Dependency rings are checked in CI, so a broken provider cannot take the editor down with it, and you can ship your own surface without forking the world.

### How it compares

| | Moon | VS Code, Cursor | Zed |
| --- | --- | --- | --- |
| UI runtime | Rust, GPU (GPUI on Metal) | Electron (Chromium and Node.js) | Rust, GPU (GPUI) |
| AI agents | The CLI agents you already use, several at once, one permission gate | Copilot or Cursor's own agent, others through extensions | Zed's agent, plus external agents over ACP |
| Reviewing agent edits | Per-hunk Review tab grouped by turn, ◐ marks, commit and format guards | Inline accept and reject | Inline accept and reject |
| Extending it | Rust plugins on a kernel with checked dependency rings | JavaScript extensions | WebAssembly extensions |
| Source | GPL-3.0-or-later | VS Code: MIT source, proprietary build. Cursor: proprietary | GPL, AGPL and Apache |

## A quick tour

### Agents beside your code

<table>
  <tr>
    <td width="40%"><img src="docs/images/orbit.png" alt="Orbit panel: Claude Code reads files, edits client.rs, and asks before running cargo fmt"></td>
    <td><img src="docs/images/review.png" alt="Review tab: changes by Claude grouped by file, each hunk with Accept and Reject"></td>
  </tr>
  <tr>
    <td><b>Orbit</b> shows each session's plan, tool calls and the commands waiting on you. The rail on the right switches between agents.</td>
    <td><b>Review</b> opens as an editor tab. Walk hunks with <code>J</code> / <code>K</code>, accept or reject each, or ask a follow-up about one.</td>
  </tr>
</table>

### Rewind a turn, keep your own edits

Review lists every turn the agent took. Filter the files by turn with `[` and `]`, or rewind to before one: code, conversation or both. The dialog shows which files change and which of your own edits it keeps, and a rewind can be undone until you quit Moon. Rewinding the conversation works with Moon's own agent. With the CLI agents, Moon rewinds the code.

<p align="center">
  <img src="docs/images/rewind.png" alt="Rewind to before turn 2: choose code, conversation or both. The dialog says that your own edit to cart.rs is kept" width="85%">
</p>

### See what a function touches

Put the cursor on a symbol and run `code graph: open code graph` from the command palette to see its callers, the tests that may cover it and the files that usually change with it in Git. When you reject a hunk you can say why, and the graph keeps that reason beside the code. Structure comes live from the language server, so there is no index to build.

<p align="center">
  <img src="docs/images/code-graph.png" alt="Code graph of apply_discount: its caller, the file that changes with it and the reason a change to it was rejected" width="85%">
</p>

### Find anything from one bar

`⌘P` opens the Moon Bar. Type to find files, or start with a prefix: `>` commands, `@` symbols in the file, `#` symbols in the project, `%` text, `:` a line, `/` ask an agent. `⌘⇧F` searches the project and previews each match without stealing focus from the results.

<p align="center">
  <img src="docs/images/search.png" alt="Project search for backoff: results grouped by file, with retry.rs previewed in the editor" width="85%">
</p>

### Three themes from one token set

**Nocturne** for night, **Daymoon** for day, **Eclipse** for maximum contrast with 1.5px borders and no glow. Moon follows macOS Reduce Motion, Increase Contrast and VoiceOver.

<p align="center">
  <img src="docs/images/themes.png" alt="The same workspace in Nocturne, Daymoon and Eclipse" width="100%">
</p>

### Start in a minute

Onboarding takes five short steps: welcome, theme, keymap, agents and first light. Home keeps recent projects as a constellation and shows which agents are ready.

<table>
  <tr>
    <td><img src="docs/images/onboarding.png" alt="Onboarding welcome step: Code by moonlight"></td>
    <td><img src="docs/images/home.png" alt="Home in Daymoon: recent projects as a constellation, agent status on the right"></td>
  </tr>
</table>

### And the rest of a real editor

- **Tree-sitter and language servers** for highlighting, diagnostics, go-to-definition and rename.
- **Git** built in: status in the tree, a changes panel, branches and conflicts.
- **Terminal, debugger, outline and problems** in a dock that stays out of the way.
- **Night mode** dims everything but the line you are on.
- **Runtime profiles**: Minimal, Standard and Creator start different feature sets from the same binary.
- **English and Vietnamese UI**, following your system language.
- **Signed updates**, checked against SHA-256 and an Ed25519 [minisign](https://jedisct1.github.io/minisign/) signature before install.

## Built to stay fast

Moon inherits Zed's GPU renderer and keeps it honest:

- **Animation budget.** At most two looping animations are visible at once, they pause when the window loses focus, and every motion becomes a short crossfade under Reduce Motion.
- **Large trees.** The file tree is virtualized; folders with thousands of children page in 500 at a time, and more than six roots start collapsed.
- **Pixel-checked UI.** Every design card is rendered in all three themes and compared with a golden image on every pull request that touches the UI.
- **Start only what you need.** `make run-minimal` boots the editor, file finder and search, nothing else.

## Install

Download the [latest release for Apple Silicon Macs](https://github.com/hando2000/moon/releases/latest) or run the installer below. Moon uses ad-hoc signing and has no Apple notarization. See the [installation guide](docs/INSTALL.md) for verification and first-launch instructions.

### Install script (recommended)

```sh
curl -fsSL https://raw.githubusercontent.com/hando2000/moon/main/script/install.sh | sh
```

The script downloads `Moon-aarch64.tar.gz` from the latest [GitHub Release](https://github.com/hando2000/moon/releases/latest), checks its SHA-256 (and its minisign signature if `minisign` is installed), installs `Moon.app` into `/Applications` (or `~/Applications` if `/Applications` is not writable) and links the CLI to `~/.local/bin/moon`.

To install a specific version, set `MOON_VERSION`:

```sh
curl -fsSL https://raw.githubusercontent.com/hando2000/moon/main/script/install.sh | MOON_VERSION=0.4.0 sh
```

If `moon` is not found in your terminal afterwards, add `~/.local/bin` to your `PATH`:

```sh
echo 'export PATH="$HOME/.local/bin:$PATH"' >> ~/.zshrc
source ~/.zshrc
```

### Homebrew

Moon now lives at [`hando2000/moon`](https://github.com/hando2000/moon). The [Homebrew tap](https://github.com/handonn2000/homebrew-moon) keeps its original name, `handonn2000/moon`. If you already use this tap, you can keep it.

```sh
brew tap handonn2000/moon
brew trust handonn2000/moon
brew install --cask moon
```

The cask installs `Moon.app` and links the `moon` CLI. If it installs Moon 0.2.0, choose **Moon → Check for Updates** once to get the latest release.

### Manual download (DMG)

1. Download `Moon-aarch64.dmg` from the [latest release](https://github.com/hando2000/moon/releases/latest).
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

<details>
<summary><b>Uninstall</b></summary>

#### Installed with the script

```sh
curl -fsSL https://raw.githubusercontent.com/hando2000/moon/main/script/install.sh | sh -s -- --uninstall
```

This removes `Moon.app` (from `/Applications` or `~/Applications`) and the `~/.local/bin/moon` CLI link. Your settings and data are kept.

#### Installed with Homebrew

```sh
brew uninstall --cask moon        # app and CLI link
brew uninstall --zap --cask moon  # also settings, data, caches and logs
brew untap handonn2000/moon       # optional
```

#### Installed manually

```sh
rm -rf /Applications/Moon.app
rm -f ~/.local/bin/moon
```

#### Remove settings, data, caches and logs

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

</details>

## Build from source

Install the [build prerequisites](docs/INSTALL.md#development-build): Rust via rustup, Xcode command line tools and Homebrew `lld`. The repository pins the Rust toolchain.

```sh
git clone https://github.com/hando2000/moon.git
cd moon
make run
```

If you cloned Moon before the move from `handonn2000/moon`, run this inside your existing checkout to update an HTTPS remote. For SSH, use `git@github.com:hando2000/moon.git` as the URL.

```sh
git remote set-url origin https://github.com/hando2000/moon.git
```

Choose **Open folder** to start coding. You can skip agent setup entirely. To revisit the start screen, run **Show Welcome** from the command palette.

| Run | What starts | Try it for |
| --- | --- | --- |
| `make run-minimal` | Editor, file finder and search | Patching a config or reading logs |
| `make run` | Standard: Git, terminal, debugging, navigation, extensions and agents | A full feature end to end |
| `make run-creator` | Standard plus the plugin kernel inspector | Debugging your own plugins |

Profiles control activation at startup. Switching profiles requires a restart.

## Configure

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

The agent stops after 40 steps and offers **Continue**, and each turn shows the tokens it used. **Settings › Agents** has three groups for it:

- **Harness** turns on optional context pieces per model, such as the source around a build error or your reasons for rejected changes. They are off by default, because we have not measured yet whether they help.
- **Sandbox and protected paths** decides whether approved commands run confined, and what happens when they can't be.
- **Checks** sets how many checks in a row may fail before Moon stops the agent.

## Build a plugin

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

Plugins never depend on other plugins; they talk through SPIs and host crates. `cargo xtask check-rings` fails a pull request whose dependencies cross a ring. Reversible plugins own every subscription and task in an `EffectScope`, so stopping one leaves the registry clean.

To ship your own feature:

1. Create a crate with `ring = "plugin"` (name it `plugin_*` for new surfaces).
2. Implement `moon_kernel::Plugin`: manifest, service keys, `activate`.
3. Share types through an SPI or host crate.
4. Register it from `apps/desktop/src/bootstrap.rs`.
5. Add a reversibility test if it can stop at runtime.

The [architecture guide](docs/architecture.md) is the rulebook. The [Codex adapter](agents/plugin_agent_codex) and [agent review](agents/plugin_agent_review) show a full path from config to UI.

```sh
cargo xtask check-rings
cargo xtask plugin-lints
make check
make test
make visual CARD=Orbit   # macOS: compare one design card with its goldens
```

### Pull request checks

[GitHub Actions](https://github.com/hando2000/moon/actions) runs the checks on Blacksmith. Pull requests to `main` need both `check_rings` and `ci-ok`. For Rust changes, the Linux job verifies that bubblewrap can create namespaces before it runs the sandbox and permission tests.

## Where to look

| Path | What you can change |
| --- | --- |
| [docs/architecture.md](docs/architecture.md) | Rings, lifecycle, how to write a plugin |
| [Runtime profiles](apps/desktop/src/moon/runtime_profiles.rs) | Which feature groups a profile starts |
| [Desktop bootstrap](apps/desktop/src/bootstrap.rs) | Register a feature or provider |
| [Plugin kernel](core/moon_kernel) | Activation, service keys, effect scopes |
| [Agent interfaces](agents/agent_spi) | Contracts shared by providers and chat |
| [Codex adapter](agents/plugin_agent_codex) | A concrete provider end to end |
| [Command sandbox](agents/agent_sandbox) | What an agent's command may read, write and reach |
| [Agent evaluation](agents/agent_eval) | 40 coding tasks that compare agent setups |

See the [contribution guide](CONTRIBUTING.md), [security policy](SECURITY.md) and [release notes](.github/release/CHANGELOG.md).

## License

Moon is derived from Wu and Zed. See [NOTICE](NOTICE) for source history and credits. The editor uses [GPL-3.0-or-later](LICENSE-GPL), with [Apache-2.0](LICENSE-APACHE) and other components as marked.
