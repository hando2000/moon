# Moon

Moon is a native code editor and agent workspace built with Rust and GPUI.

![Moon editing a Rust sample project during development](docs/editor.png)

Open a folder or recent project, edit code with language tooling, and use agent chat alongside your files. The interface is in English. Moon includes dark, translucent dark and light themes.

## Quick start

On macOS with the prerequisites below, run `make run`. Use **Show Welcome** to return to project setup. Choose **Agent settings** to check local adapters. Finding a CLI does not confirm sign-in.

See [release notes](.github/release/CHANGELOG.md), [contributing](CONTRIBUTING.md) and [security reporting](SECURITY.md).

## Development

Use the pinned Rust toolchain and install the [platform prerequisites](https://zed.dev/docs/development).
On Apple Silicon, install LLVM lld with Homebrew. Run these commands from the workspace root.

```sh
cargo run --locked -p moon --bin moon
cargo run --locked -p moon --bin moon -- --profile minimal
cargo xtask check-rings
```

The standard profile enables the full editor. The minimal profile starts fewer features.
The creator profile adds developer tooling. See [Architecture](docs/architecture.md).
For source build and update instructions, see [Build Moon from source](docs/INSTALL.md).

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
