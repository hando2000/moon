# Contributing to Moon

Build the editor using [the setup guide](docs/INSTALL.md). Read the [architecture](docs/architecture.md) before introducing dependencies across crates.

1. Branch from main. Keep each change focused and add a regression test for bug fixes.
2. Run `cargo fmt --all -- --check`, `cargo xtask check-rings` and the tests for the affected crates. Use `make check` for workspace validation and `make test` for the selected desktop suites.
3. For interface changes, check a fresh data directory, keyboard navigation, narrow windows, light and dark themes and IME composition. Use a sample project for screenshots.
4. Describe the user-visible change, platforms tested and remaining limitations in the pull request. Preserve license notices and document the origin of any new assets.

Keep credentials, logs and local build outputs out of Git. Follow [security reporting](SECURITY.md) for sensitive findings.
