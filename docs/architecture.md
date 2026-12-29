# Moon architecture

Moon is a Zed-derived editor whose features start through a small plugin kernel. The IDE boots once,
in a fixed order, and never stops. Agents and extensions are plugins that can be started and
stopped while Moon runs. This document is the rulebook for that split: where a crate belongs, how a
plugin is written, and how a profile chooses what starts.

## Rings

Every crate that takes part in the plugin architecture declares its ring in `Cargo.toml`:

```toml
[package.metadata.moon]
ring = "plugin"
```

| Ring | What it holds | May depend on | Examples |
| --- | --- | --- | --- |
| `kernel` | The plugin registry, service keys, effect scopes | Ring 0 crates only (`gpui`, `collections`, `util`, ...) | `moon_kernel` |
| `spi` | Traits and value types that plugins and hosts share | Anything except `host`, `plugin` and `app` crates | `agent_spi`, `agent_chat_settings_content` |
| `host` | Libraries plugins build on that need more than SPIs | Anything except `plugin` and `app` crates | `workspace_spi`, `agent_harness`, `extension_host`, `project_debugger`, `studio_engine`, `terminal_view`, `search` |
| `plugin` | A feature that an app starts | Kernel, SPI, host and ordinary crates; never another plugin | `agent_chat`, `git_ui`, `debugger_ui`, `plugin_agent_*`, `plugin_studio` |
| `app` | A composition root that wires plugins together | Anything; nothing may depend on an app | `moon`, `remote_server` |

Crates with no ring are ordinary libraries, most of them inherited from Zed. Two kinds must
declare one: a crate named `plugin_*` (it must be `plugin`), and any crate that depends directly
on `moon_kernel`.

`cargo xtask check-rings` enforces the table on every PR. `cargo xtask plugin-lints` runs the
Dylint rules `plugin_detached_effect` and `plugin_unscoped_global` on the kernel and every non-app
crate that depends on it, because only those crates can implement `Plugin`. Run
`cargo xtask plugin-lints --list` to see which crates that is.

## Lifecycle

There are two kinds of plugin, and the kernel enforces the difference.

- **One-way** (`with_reloadable(false)`): starts once and never stops. The desktop bootstrap
  stages and IDE features in `apps/desktop/src/bootstrap.rs`, the remote server's stages, and the
  agent SPI registries are one-way. They wrap Zed's `init(cx)` calls in `LegacyInitPlugin`.
- **Reversible** (the default): can be deactivated and activated again while Moon runs. Agent
  profiles (`agent_harness::AgentProfilePlugin`), agent chat, IDE agent tools and extensions are
  reversible.

`PluginRegistry::deactivate_plugin` refuses, with `KernelError::DeactivationBlocked`, any
deactivation whose cascade of dependents reaches a one-way plugin, and changes nothing. Do not try
to make IDE features reversible: they set globals, register actions and patch the workspace in ways
Zed never undoes.

A reversible plugin must leave nothing behind when it stops:

- Register services through `PluginContext` (`provide_shared`, `provide_foreground`), not GPUI
  globals.
- Keep every subscription, task and cleanup in the plugin's `EffectScope`
  (`plugin_context.effects()`); never `.detach()` inside `activate`.
- Test it with `moon_kernel::verify_plugin_reversibility`, which activates, exercises and deactivates
  the plugin twice and checks the registry returns to its baseline.

## Writing a plugin

1. Put it in its own crate with `ring = "plugin"`. Name it `plugin_*` if it is an agent or other
   feature without an upstream Zed crate.
2. Implement `moon_kernel::Plugin`: a `PluginManifest` with a stable `PluginId`, the service keys it
   `requires_*`, `optional_*` and `provides_*`, and `activate`.
3. Share types with other plugins through an SPI or host crate, never by depending on the other
   plugin.
4. Start it from the app in `apps/desktop/src/bootstrap.rs`: a one-way IDE feature gets an entry in
   its group's list in `ide_features`; an agent's `init` is called from `start_agents`.
5. Add a reversibility test if the plugin is reversible.

Settings namespaces and agent id spellings are registered at link time with `inventory`, not
through the kernel, because settings files and saved chats are parsed before any plugin starts.

## Moon Studio

Studio is three crates (ADR-34 in `docs/adr/architecture-decisions.md`):

- `studio_core`: data, state machine, policy, storage and prompts. An ordinary library with no
  ring. It must not depend directly on `gpui`, `tokio` or a crate for processes or the network;
  `sqlez` does bring some of those in.
- `studio_engine` (host): runs agents, git, the tool server and the recorder. It has no UI and must
  not depend on `workspace`.
- `plugin_studio` (plugin): the screens. It holds no rules of its own.

The setting `studio.enabled` is `false` by default, and `plugin_studio::init` then registers nothing.

## Optional project stores

A plugin that adds state to every `Project` registers a `project::ProjectStoreFactory` before any
project opens. The factory attaches its stores to `ProjectExtensions`, and consumers look them up as
`Option`s, so a profile without the feature runs without a panic. `project_debugger` is the
example: the bootstrap attaches breakpoint stores in every profile, and the `Debugger` feature
group turns on debug sessions. `project` itself does not depend on `dap` or `extension`.

## Profiles

The desktop starts one default `RuntimeProfile` with every `FeatureGroup`. The kernel inspector
is enabled only in debug builds. `RuntimeProfile` and `FeatureGroup` remain kernel mechanisms
for declaring and activating plugins. The five bootstrap stages activate first; then each feature
and agent starts independently. Failures are logged without preventing the other features from starting.

The remote server retains its own `headless-server` and `headless-minimal` profiles, selected with
`MOON_REMOTE_PROFILE`.
