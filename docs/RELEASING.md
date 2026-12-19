# Release checklist

## First release

The desktop manifest and changelog already contain 0.1.0. The version bump helper rejects the current version by design. For the initial release, validate the existing version with the checks below.

```sh
git status --short
script/changelog-section 0.1.0
cargo metadata --locked --no-deps --format-version 1 >/dev/null
```

Before publishing, verify the remote owner, enable private security reporting, review notices and run CI on main. Run the release workflow manually to validate bundles for each target without publishing. Test installation, launch, CLI and agent settings on supported systems. Verify macOS signing and notarization independently. A successful build alone does not verify either.

Only after approval, create the annotated v0.1.0 tag on the verified main commit and push that tag to the intended remote. A tag push triggers public release automation. Inspect the artifacts and release notes after publication. Installed builds check for updates automatically (`"auto_update": true`), so a published release reaches users within 12 hours: run the end-to-end update smoke test in `docs/INSTALL.md` before publishing.

## Later versions

Add a nonempty Unreleased section above the previous version in .github/release/CHANGELOG.md. Review script/release before invoking it. It expects a newer version, a clean main branch and a synchronized origin. It commits, tags and pushes by default.
