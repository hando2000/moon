# Build Moon from source

Use a checkout of this repository and follow the [development instructions](../README.md#development) to set up the pinned Rust toolchain and platform dependencies. Run the desktop app from the repository root.

```sh
cargo run --locked -p moon --bin moon
```

To open a local project with a separate Moon data directory, pass a directory dedicated to Moon.

```sh
cargo run --locked -p moon --bin moon -- --user-data-dir /path/to/moon-data /path/to/project
```

Automatic app updates are off by default. Check the [GitHub Releases page](https://github.com/handonn2000/moon/releases) for release status and rebuild from source when you update your checkout.

## Development build

Use the Rust toolchain pinned in rust-toolchain.toml. On macOS install Xcode command line tools and LLVM lld. On Linux review `script/linux` before using it to install system packages. Windows requires the MSVC Rust target and Visual Studio C++ build tools with a Windows SDK.

On macOS and Linux with Make, run the following commands from the repository root.

```sh
make build
make run PROFILE=standard
make run-minimal
make run-creator
```

On macOS the Makefile enables runtime shaders. For an isolated first launch after building, run `target/debug/moon --user-data-dir "$(mktemp -d)"`. On Windows use the Cargo command above in a developer shell.

Use `make help` to list targets. Review the destination before installing the optional CLI wrapper. It references the local checkout. Keep one Cargo build active at a time when disk space is limited.
