# Continuous integration

Configure branch protection to require both `ci-ok` and `check_rings` from the separate check-rings workflow. It runs even when individual jobs are skipped and fails if any job fails or is cancelled. The separate `check_rings` check enforces the plugin architecture.

Pull requests use Cargo's reverse dependency graph to select desktop tests and run contract tests for affected crates and eligible directly changed crates. The full contract test list is in `script/ci/contract-crates.txt`. Visual paths are listed in `script/ci/visual-paths.txt`; add new UI crates there. Markdown files and files in `.github`, except `ci.yml`, select no tests. Other unknown paths conservatively run the full suite. Pushes to `main` run the full suite. In a stack of pull requests, macOS jobs run only on the lowest layer (the one that targets `main`) and the top layer (the one no open pull request targets). The top layer selects its tests from every change since `main`. A middle layer reports `ci-ok (macOS skipped)` instead of the required `ci-ok`, so it cannot merge into `main` until a new commit runs CI on it as the lowest or top layer.

Use the `regen-golden` workflow with the target branch to regenerate macOS visual baselines. In a stack, only the top layer should change golden files. A commit pushed by `github-actions[bot]` can leave the PR workflow in `action_required`: Han must select **Approve and run** or run `gh api -X POST repos/<repo>/actions/runs/<id>/approve` (a commit pushed from Han's account also triggers a new run).

| Measurement | CI duration | Run |
| --- | --- | --- |
| Before G05b | 28m13s | 49540372744 |
| After G05b | 12m36s | 49580277454 |

In the earlier cold run, setup included 47 seconds for `brew install lld` and 18 seconds for Rust installation. A separate shader `cargo check` took about 11 minutes, desktop tests took 11m18s, and the visual runner took about 4 minutes. G05b removed the redundant check; cache availability and runner queue time also affect subsequent runs.

Linux and Windows workspace checks and plugin lints run on `workflow_dispatch`; boot tests also run on pushes to `main`. Desktop, selected crate, sandbox and visual tests share one macOS job. `script/ci/macos_tests.py` gives its two Cargo commands the same packages and features so that each crate compiles once.

`ci-ok` passes only when every job is `success` or `skipped`. A job GitHub could not give a runner is cancelled after 15 minutes, which counts as a failure. The `retry-ci` workflow looks for these jobs every 30 minutes and re-runs them, up to 10 attempts, so do not re-run them by hand. It leaves runs with a real failure alone.
