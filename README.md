<div align="center">
  <img src="assets/images/moon_icon.png" alt="" width="88">
  <h1>Moon</h1>
  <p><strong>One native editor. Three ways to start it. Room to build your own.</strong></p>
  <p>Built in Rust with GPUI · macOS on Apple Silicon</p>
  <p><a href="#quick-start">Quick start</a> · <a href="#make-it-yours">Customization</a> · <a href="#inside-moon">Architecture</a> · <a href="CONTRIBUTING.md">Contribute</a></p>
</div>

![Moon editing a Rust project with a file tree and a single editor pane](docs/editor.png)

A quick edit to a config file needs a search box and an editor. A debugging session might need a terminal, Git, a debugger and an agent that can see your unsaved changes. Moon lets you choose which of those features start, all from the same binary.

## Quick start

This release targets Apple Silicon. Install the [build prerequisites](docs/INSTALL.md), including Rust via rustup, Xcode command line tools and Homebrew lld. The repository pins the Rust toolchain.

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

Profiles control activation at startup. Switching profiles requires a restart. The same build supports all three.

## Make it yours

![Welcome screen with project actions, local providers and runtime profiles](docs/welcome.png)

### Start with one project

Put this in `.moon/settings.json` at the root of a project that uses two-space indentation and short lines.

```json
{
  "tab_size": 2,
  "preferred_line_length": 88,
  "wrap_guides": [88]
}
```

Keep your personal preferences in user settings. Try **Moon Dark**, **Moon Dark Translucent** or **Moon Light**, then adjust the font and keymap. Browse the [default settings](assets/settings/default.json) or inspect the [theme definitions](assets/themes/moon/moon.json) to see how the interface gets its colors.

### Bring your own agent

Open **Agent settings** to check Claude Code, Codex, OpenCode or Antigravity. Each CLI manages its own authentication. Finding an executable only confirms that Moon can locate it. For a direct API integration, see [Native DeepSeek](#native-deepseek-agent).

## Inside Moon

**What happens if you add a new coding agent?** The chat UI needs a stream of messages, tool requests and session events. The provider knows how to speak its own protocol. They meet at a shared interface, so a new provider can reuse the existing chat surface.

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

The desktop app wires the parts together. The kernel runs the lifecycle. Five required bootstrap stages start first. Optional features then start individually, so a failed provider can be logged and skipped while the editor continues opening.

| Where to look | What you can change |
| --- | --- |
| [Runtime profiles](apps/desktop/src/moon/runtime_profiles.rs) | Define which feature groups a profile starts |
| [Desktop bootstrap](apps/desktop/src/bootstrap.rs) | Register a feature or provider with the app |
| [Plugin kernel](core/moon_kernel) | Inspect activation, service keys and the lifetime of plugin effects |
| [Agent interfaces](agents/agent_spi) | See the contracts shared by providers and the chat UI |
| [Codex adapter](agents/plugin_agent_codex) | Follow a concrete provider from configuration to session events |

### Build a fourth profile

Suppose you want an editor with Git and a terminal, but no agents. Start in `runtime_profiles.rs`. Add a profile variant, wire its identifier into profile selection and give it the Git and Terminal feature groups. Extend the profile tests and rebuild. The kernel already accepts a profile ID and feature tags.

For a custom provider, create a plugin crate, implement `moon_kernel::Plugin` and register the adapter in `start_agents`. Native plugins are compiled into the app. Reversible plugins can release their resources at runtime. The [architecture guide](docs/architecture.md) explains which effects must be scoped and how to test deactivation.

### Check the boundaries

Moon checks dependency rules in code. For example, one plugin cannot import another directly. Shared behavior belongs behind a service interface or in a host library.

```sh
cargo xtask check-rings
cargo test --locked -p moon_kernel
make check
```

See the [contribution guide](CONTRIBUTING.md), [security policy](SECURITY.md) and [release notes](.github/release/CHANGELOG.md).

## Native DeepSeek agent

Set `MOON_NATIVE_DEEPSEEK_API_KEY` in the environment of the Moon process, then
choose **DeepSeek** in a new agent chat. Set `MOON_NATIVE_DEEPSEEK_MODEL` to
override the default `deepseek-flash` model. Set `MOON_NATIVE_DEEPSEEK_LOOP` to
`native-programmatic` to have the model write Rhai scripts that call tools and
return only the results it needs, instead of calling one tool per step.

The agent can read unsaved editor text and diagnostics. Approved edits stay in
the buffer until you save, and one Undo reverses each tool edit. Prompts and
tool results used by the model are sent to DeepSeek.

## Licensing

Moon is derived from Wu and Zed. See [NOTICE](NOTICE) for source history and credits.
The editor uses [GPL-3.0-or-later](LICENSE-GPL), with [Apache-2.0](LICENSE-APACHE)
and other components as marked.
