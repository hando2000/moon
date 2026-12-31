#![cfg(unix)]
#![allow(clippy::disallowed_methods, reason = "tests may block")]

use std::{
    os::unix::fs::{PermissionsExt as _, symlink},
    path::{Path, PathBuf},
    process::Command,
    time::Duration,
};

use agent_spi::{CancellationToken, SandboxCapabilities};
use futures::executor::block_on;
use studio_core::model::{CommandResult, Project, ProjectCommand, ProjectId, ProjectSetup};
use studio_engine::{
    commands::{self, ConfinedCommand, Reach, Secrets, package_environment, secret_files_in},
    project_setup::{Prepared, fingerprint, guess_commands, is_still_approved, prepare},
};

/// Not in `/tmp`, which the Linux sandbox replaces.
fn scratch() -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("directory");
    let root = directory.path().canonicalize().expect("root");
    // Or the repository that holds the build directory would count as the project's.
    std::fs::create_dir(root.join(".git")).expect("directory");
    (directory, root)
}

fn write(root: &Path, files: &[(&str, &str)]) {
    for (path, contents) in files {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
        std::fs::write(path, contents).expect("file");
    }
}

fn read(path: PathBuf) -> String {
    std::fs::read_to_string(path).unwrap_or_default()
}

/// Skipping has to be a choice, as for `agent_sandbox`'s own tests.
fn sandbox_available() -> bool {
    if std::env::var("MOON_SANDBOX_TESTS").is_ok_and(|value| value == "skip") {
        return false;
    }
    assert_ne!(
        agent_sandbox::capabilities(),
        SandboxCapabilities::Unavailable
    );
    true
}

/// A command whose package folder is inside the folder that it runs in.
fn confined(script: &str, directory: impl Into<PathBuf>) -> ConfinedCommand {
    let directory = directory.into();
    let packages = directory.join("packages");
    ConfinedCommand::project(script.to_owned(), directory, packages)
}

fn try_run(command: ConfinedCommand) -> anyhow::Result<CommandResult> {
    let stop = CancellationToken::new();
    block_on(commands::run(command, "abc".to_owned(), stop))
}

fn run(command: ConfinedCommand) -> CommandResult {
    try_run(command).expect("command")
}

fn guessed(files: &[(&str, &str)], app_dir: &str) -> [Option<String>; 3] {
    let (_directory, root) = scratch();
    write(&root, files);
    let setup = block_on(guess_commands(&root, Path::new(app_dir))).expect("guess");
    [setup.install, setup.test, setup.start].map(|command| command.map(|command| command.command))
}

fn package(scripts: &str) -> String {
    format!(r#"{{"name": "app", "scripts": {{{scripts}}}}}"#)
}

#[test]
fn fr_card_12_ac1_guesses_for_ten_public_repositories() {
    let pnpm = "(pnpm install --frozen-lockfile || { pnpm install --no-frozen-lockfile && git checkout-index -f -- pnpm-lock.yaml; })";
    let npm = "(npm ci || { npm install && git checkout-index -f -- package-lock.json; })";
    let yarn = "(yarn install --frozen-lockfile || { yarn install && git checkout-index -f -- yarn.lock; })";
    let bun = "git submodule update --init --recursive && (bun install --frozen-lockfile || { bun install && git checkout-index -f -- bun.lock; })";
    let poetry = r#"poetry env use "$(uv python find 3.9 || (uv python install 3.9 && uv python find 3.9))" && poetry install --no-root"#;
    let pip = "python3 -m venv .venv && .venv/bin/pip install -r requirements.txt";

    // Each tree is cut down to what the guess reads.
    type Case<'a> = (&'a str, Vec<(&'a str, String)>, [Option<&'a str>; 3]);
    let file = |name, contents: &str| (name, contents.to_owned());
    let cases: Vec<Case> = vec![
        (
            "excalidraw/excalidraw",
            vec![
                file("pnpm-lock.yaml", ""),
                (
                    "package.json",
                    package(
                        r#""test": "pnpm test:app", "test:app": "vitest", "start": "pnpm --dir excalidraw-app start""#,
                    ),
                ),
            ],
            [Some(pnpm), Some("pnpm run test"), Some("pnpm run start")],
        ),
        (
            "louislam/uptime-kuma",
            vec![
                file("package-lock.json", "{}"),
                (
                    "package.json",
                    package(
                        r#""dev": "concurrently -k -r \"wait-on tcp:3000 && node --run start-server-dev \" \"node --run start-frontend-dev\"", "test": "npm run test-backend", "test-backend": "node test/run.js""#,
                    ),
                ),
            ],
            [Some(npm), Some("npm run test"), Some("npm run dev")],
        ),
        (
            "sveltejs/realworld",
            vec![
                file("pnpm-lock.yaml", ""),
                (
                    "package.json",
                    package(r#""dev": "vite dev", "lint": "prettier --check .""#),
                ),
            ],
            [Some(pnpm), None, Some("pnpm run dev --port {port}")],
        ),
        (
            "satnaing/astro-paper",
            vec![
                file("pnpm-lock.yaml", ""),
                (
                    "package.json",
                    package(
                        r#""dev": "astro dev", "lint": "eslint .", "test": "npm run lint && astro check""#,
                    ),
                ),
            ],
            [Some(pnpm), None, Some("pnpm run dev")],
        ),
        (
            "mdn/todo-react",
            vec![
                file("yarn.lock", ""),
                (
                    "package.json",
                    package(
                        r#""dev": "vite --port 3000 --open", "lint": "eslint . --max-warnings 0""#,
                    ),
                ),
            ],
            [Some(yarn), None, Some("yarn run dev")],
        ),
        (
            "gothinkster/vue-realworld-example-app",
            vec![
                file(".gitmodules", ""),
                file("bun.lock", ""),
                (
                    "package.json",
                    package(r#""serve": "vite", "test": "playwright test""#),
                ),
            ],
            [
                Some(bun),
                Some("bun run test"),
                Some("bun run serve --port {port}"),
            ],
        ),
        (
            "nsidnev/fastapi-realworld-example-app",
            vec![
                file("poetry.lock", ""),
                file(
                    "pyproject.toml",
                    "[tool.poetry]\nname = \"fastapi-realworld-example-app\"\n",
                ),
                file("Dockerfile", "FROM python:3.9.10-slim\n"),
                file("app/main.py", "app = FastAPI()\n"),
                file("requirements.txt", "fastapi\n"),
            ],
            [
                Some(poetry),
                Some("poetry run python -m pytest"),
                Some("poetry run uvicorn app.main:app --port {port}"),
            ],
        ),
        (
            "miguelgrinberg/microblog",
            vec![file("requirements.txt", "alembic==1.0\nflask==3.0\n")],
            [Some(pip), None, Some(".venv/bin/flask run --port {port}")],
        ),
        (
            "svenstaro/miniserve",
            vec![file("Cargo.toml", "[package]\n")],
            [
                Some("cargo fetch"),
                Some("cargo test --no-fail-fast"),
                Some("cargo run"),
            ],
        ),
        (
            "gothinkster/golang-gin-realworld-example-app",
            vec![
                file("go.mod", "module app\n"),
                file("hello.go", "package main\n"),
            ],
            [
                Some("go mod download"),
                Some("go test ./..."),
                Some("go run ."),
            ],
        ),
    ];
    for (repository, files, expected) in cases {
        let files: Vec<(&str, &str)> = files
            .iter()
            .map(|(name, text)| (*name, text.as_str()))
            .collect();
        let expected = expected.map(|command| command.map(str::to_owned));
        assert_eq!(guessed(&files, ""), expected, "{repository}");
    }
}

#[test]
fn fr_card_12_ac1_a_line_stays_empty_without_a_real_command() {
    let placeholder = package(r#""test": "echo \"Error: no test specified\" && exit 1""#);
    assert_eq!(guessed(&[("package.json", &placeholder)], "")[1], None);
    let lint =
        package(r#""test": "run-s lint types", "lint": "biome check", "types": "tsc --noEmit""#);
    assert_eq!(guessed(&[("package.json", &lint)], "")[1], None);
    let both = package(r#""test": "eslint . && vitest run""#);
    assert_eq!(
        guessed(&[("package.json", &both)], "")[1].as_deref(),
        Some("npm run test")
    );
    assert_eq!(
        guessed(&[("Makefile", "check:\n\truff check .\n")], "")[1],
        None
    );
    assert_eq!(guessed(&[("README.md", "")], ""), [None, None, None]);
}

#[test]
fn fr_setup_02_ac4_a_folder_of_a_workspace_is_guessed_from_that_folder() {
    let web = package(r#""dev": "next dev --hostname 127.0.0.1""#);
    let [install, _, start] = guessed(
        &[("pnpm-lock.yaml", ""), ("apps/web/package.json", &web)],
        "apps/web",
    );
    assert!(
        install
            .expect("install")
            .contains("git checkout-index -f -- ../../pnpm-lock.yaml")
    );
    assert_eq!(start.as_deref(), Some("pnpm run dev --port {port}"));
}

#[test]
fn fr_perm_02_ac3_the_fingerprint_follows_every_script_a_command_leads_to() {
    let (_directory, root) = scratch();
    let manifest = package(
        r#""a": "npm run b", "b": "sh scripts/build.sh", "postinstall": "node tools/after.js""#,
    );
    let files = [
        ("package.json", manifest.as_str()),
        ("scripts/build.sh", "python3 generate.py\n"),
        ("generate.py", "print(1)\n"),
        ("tools/after.js", "1\n"),
        ("package-lock.json", "{}"),
    ];
    write(&root, &files);
    let of = |command: &str| block_on(fingerprint(&root, command)).expect("fingerprint");
    let run = of("npm run a");
    let ci = "(npm ci || { npm install && git checkout-index -f -- package-lock.json; })";
    let install = of(ci);

    // Neither a new library nor its lock file changes what a command runs.
    write(&root, &[("package-lock.json", "{\"a\": 1}")]);
    let added = manifest.replace("\"name\"", "\"dependencies\": {\"x\": \"1\"}, \"name\"");
    write(&root, &[("package.json", &added)]);
    assert_eq!(of("npm run a"), run);
    assert_eq!(of(ci), install);

    write(&root, &[("generate.py", "print(2)\n")]);
    assert_ne!(of("npm run a"), run);
    assert_ne!(
        of("cd scripts && sh build.sh"),
        of("cd scripts && sh missing.sh")
    );
    write(&root, &[("tools/after.js", "2\n")]);
    assert_ne!(of(ci), install);

    let before = of("npm run a");
    let hooked = manifest.replace("\"a\":", "\"prea\": \"true\", \"a\":");
    write(&root, &[("package.json", &hooked)]);
    assert_ne!(of("npm run a"), before);
}

#[test]
fn sbr_23_secrets_and_key_shapes_are_masked() {
    let (_directory, root) = scratch();
    let files = [
        (
            ".env",
            "# a comment\nexport TOKEN=\"s3cr3t-value\"\nURL=https://example.com/hook # note\nKEY='first-line\nsecond-line'\nNODE_ENV=development\n",
        ),
        (
            "config/credentials.json",
            r#"{"client": {"secret": "from-json-file"}}"#,
        ),
        (".env.example", "TOKEN=placeholder-value\n"),
    ];
    write(&root, &files);
    // Put together here, so that no scanner takes the made-up token for a real one.
    let token = format!("ghp_{}", "a1".repeat(18));
    let text = Secrets::in_directory(&root).mask(&format!(
        "s3cr3t-value https://example.com/hook second-line from-json-file placeholder-value \
         development {token} postgres://me:hunter2@db/app"
    ));
    assert_eq!(
        text,
        "[secret] [secret] [secret] [secret] placeholder-value development [secret] postgres://me:[secret]@db/app"
    );
}

#[test]
fn fr_ses_05_ac3_the_result_keeps_the_last_200_lines_masked_with_ci_set() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    write(&root, &[(".env", "TOKEN=s3cr3t-value\n")]);
    let result = run(confined(
        "seq 1 300; cat .env >&2; echo \"CI=$CI\"; echo made > made; exit 3",
        &root,
    ));
    assert_eq!(result.exit_code, Some(3));
    assert_eq!(result.commit, "abc");
    let lines: Vec<&str> = result.output_tail.lines().collect();
    assert_eq!(lines.len(), 200);
    assert_eq!(lines.first(), Some(&"103"));
    assert!(
        result.output_tail.ends_with("300\nTOKEN=[secret]\nCI=1"),
        "{}",
        result.output_tail
    );
    assert_eq!(read(root.join("made")), "made\n");
}

#[test]
fn fr_ses_05_ac2_running_out_of_time_is_not_a_failing_exit() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    let mut command = confined("echo started; sleep 60", root);
    command.limit = Duration::from_secs(1);
    let result = run(command);
    assert_eq!(result.exit_code, None);
    assert!(
        result.output_tail.contains("started"),
        "{}",
        result.output_tail
    );
}

#[test]
fn pp_06_a_command_writes_only_where_it_was_told() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    let files = [
        ("project/file", ""),
        ("outside/file", "original"),
        ("extra/file", ""),
    ];
    write(&root, &files);
    let script = "echo x > ../outside/file; echo x > ../extra/file; \
                  mkdir -p \"$CARGO_HOME\" && echo x > \"$CARGO_HOME/kept\"; true";
    let mut command = confined(script, root.join("project"));
    command.writable.push(root.join("extra"));
    assert_eq!(command.reach, Reach::LoopbackOnly);
    let result = run(command);
    assert_eq!(read(root.join("outside/file")), "original");
    assert_eq!(read(root.join("extra/file")), "x\n");
    // The packages stay read-only inside a folder that the command writes to.
    assert!(!root.join("project/packages/cargo").exists(), "{result:?}");
}

fn helper(name: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().expect("the test program"));
    command.args(["--exact", name, "--ignored", "--nocapture"]);
    command
}

#[test]
fn pp_06_a_command_changes_nothing_under_the_home_directory() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    let kept = [
        "home/.local/share/claude/versions/2.1.0",
        "home/.cache/p10k-instant-prompt-me.zsh",
        "home/.config/go/env",
        "home/.local/share/pnpm/store/index",
    ];
    write(&root, &kept.map(|path| (path, "original")));
    write(&root, &[("project/file", "")]);
    let script = "for f in .local/share/claude/versions/2.1.0 .cache/p10k-instant-prompt-me.zsh \
                  .config/go/env .local/share/pnpm/git .cargo/config.toml .zshrc Library/pnpm/git; \
                  do mkdir -p \"$(dirname \"$HOME/$f\")\"; echo changed > \"$HOME/$f\"; done; true";
    let output = helper("helper_script")
        .env("HOME", root.join("home"))
        .env("HELPER_DIRECTORY", root.join("project"))
        .env("HELPER_SCRIPT", script)
        .output()
        .expect("helper");
    assert!(output.status.success());
    for path in kept {
        assert_eq!(read(root.join(path)), "original", "{path}");
    }
    // Not all of `Library`: the sandbox's own probe, which runs as Moon, makes the cache one.
    for path in [".local/share/pnpm/git", ".cargo", ".zshrc", "Library/pnpm"] {
        assert!(!root.join("home").join(path).exists(), "{path}");
    }
}

#[test]
fn pp_06_a_command_leaves_git_directories_as_they_were() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    repository(&root, &[]);
    let project = root.join("project");
    let worktree = root.join("worktree");
    let config = read(project.join(".git/config"));
    let link = read(worktree.join(".git"));
    std::fs::create_dir(root.join("other")).expect("directory");

    let script = "echo x > .git/hooks/pre-commit; git config core.fsmonitor ./x; mv .git moved; \
                  echo x > made; true";
    let result = run(confined(script, &project));
    assert_eq!(read(project.join("made")), "x\n", "{}", result.output_tail);
    run(confined("echo x > .git; rm -f .git; true", &worktree));
    let script = "echo x > ../project/.git/hooks/post-commit; true";
    let mut command = confined(script, root.join("other"));
    command.writable.push(project.clone());
    run(command);

    assert_eq!(read(project.join(".git/config")), config);
    assert_eq!(read(worktree.join(".git")), link);
    assert!(!project.join(".git/hooks/pre-commit").exists());
    assert!(!project.join(".git/hooks/post-commit").exists());

    symlink(project.join(".git"), root.join("other/.git")).expect("link");
    assert!(try_run(confined("true", root.join("other"))).is_err());

    // Nor where something that was named cannot be protected.
    let files = ["app/sub/file", "kept/.git/HEAD"];
    write(&root, &files.map(|file| (file, "kept")));
    symlink(root.join("kept"), root.join("app/linked")).expect("link");
    symlink(root.join("kept/.git"), root.join("app/sub/.git")).expect("link");
    let named = "app/linked/.git app/linked app/sub/.git app/missing/.git".split(' ');
    for locked in named.map(|path| root.join(path)).chain(["app/sub".into()]) {
        let mut command = confined("echo x > made", root.join("app"));
        command.locked.push(locked.clone());
        assert!(try_run(command).is_err(), "{}", locked.display());
    }
    assert!(!root.join("app/made").exists());
    assert_eq!(read(root.join("kept/.git/HEAD")), "kept");
}

#[test]
fn pp_06_a_command_cannot_move_or_change_what_is_locked() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    write(&root, &[("library/code", ""), ("super/file", "")]);
    for name in ["library", "super"] {
        git(&root.join(name), &["init", "--quiet"]);
        git(&root.join(name), &["add", "-A"]);
        git(&root.join(name), &["commit", "--quiet", "-m", "first"]);
    }
    let add = "submodule --quiet add ../library unfetched";
    git(&root.join("super"), &add.split(' ').collect::<Vec<_>>());
    git(&root.join("super"), &["commit", "--quiet", "-m", "second"]);
    git(&root, &["clone", "--quiet", "super", "app"]);
    let links = ["app/apps/web/.git", "app/vendored/.git"];
    write(&root, &links.map(|file| (file, "gitdir: elsewhere")));
    write(&root, &[("app/.git/inner/file", "")]);
    let (app, folder) = (root.join("app"), root.join("app/apps/web"));

    let script = "cd ../..; for d in apps apps/web vendored unfetched; do mv $d $d.old; done; \
                  echo x > vendored/.git; echo x > apps/web/.git; rm -rf unfetched; \
                  ln -sfn ../library unfetched; echo x > unfetched/made; git init --quiet unfetched; \
                  echo x > .git/inner/made; echo x > .GIT/made; echo x > made";
    let mut command = confined(script, &folder);
    command.writable.push(app.clone());
    let named = [
        "apps/web/.git",
        "vendored/.git",
        "unfetched",
        ".git/inner/file",
    ];
    command.locked = named.map(|path| app.join(path)).to_vec();
    let result = run(command);

    assert_eq!(read(app.join("made")), "x\n", "{}", result.output_tail);
    for file in links {
        assert_eq!(read(root.join(file)), "gitdir: elsewhere");
    }
    let gone = "apps.old apps/web.old vendored.old unfetched.old .git/made .git/inner/made";
    for gone in gone.split(' ') {
        assert!(!app.join(gone).exists(), "{gone}");
    }
    let unfetched = app.join("unfetched");
    assert!(!unfetched.is_symlink());
    assert_eq!(std::fs::read_dir(&unfetched).expect("folder").count(), 0);
    // Nothing is left behind that would stop the person from fetching it now.
    git(&app, &["submodule", "--quiet", "update", "--init"]);
    assert!(unfetched.join("code").exists());
}

/// Git takes a folder with a `HEAD` for a repository, whatever its `.git` is.
#[test]
fn pp_06_a_project_in_a_folder_cannot_be_made_a_repository_of_its_own() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    write(&root, &[("app/apps/web/file", "")]);
    git(&root.join("app"), &["init", "--quiet"]);
    let (folder, marker) = (root.join("app/apps/web"), root.join("marker"));
    // `.GIT` and `head` are only worth trying on a volume that ignores case, as macOS has.
    assert_eq!(root.join("APP").exists(), cfg!(target_os = "macos"));
    let script = format!(
        "git init --quiet .; mkdir .GIT; echo x > head; echo 'ref: refs/heads/main' > HEAD; \
         mkdir objects refs; echo . > commondir; \
         printf '[core]\nbare = false\nworktree = .\nfsmonitor = \"touch {};false\"\n' > config; \
         echo x > made",
        marker.display()
    );
    let mut command = confined(&script, &folder);
    command.locked = vec![folder.join(".git"), folder.join("HEAD")];
    // Linux cannot protect a name that is not there, so nothing runs.
    let ran = try_run(command).is_ok();
    assert_eq!(ran, cfg!(target_os = "macos"));
    assert_eq!(folder.join("made").exists(), ran);
    for name in [".git", "HEAD"] {
        assert!(!folder.join(name).exists(), "{name}");
    }
    git(&folder, &["status", "--short"]);
    assert!(!marker.exists());
}

/// Renaming across the pinned folders is refused, which a package manager must live with.
#[test]
fn pp_06_a_workspace_installs_and_tests_from_one_of_its_folders() {
    if !sandbox_available() || Command::new("npm").arg("--version").output().is_err() {
        return;
    }
    let (_directory, root) = scratch();
    let web = r#"{"name": "web", "version": "1.0.0", "dependencies": {"lib": "1.0.0"},
        "scripts": {"test": "node -e \"require('lib')\""}}"#;
    let workspace = r#"{"workspaces": ["apps/*", "libs/*"]}"#;
    let lib = r#"{"name": "lib", "version": "1.0.0"}"#;
    let manifests = [
        ("app/package.json", workspace),
        ("app/libs/lib/package.json", lib),
        ("app/libs/lib/index.js", ""),
        ("app/apps/web/package.json", web),
    ];
    write(&root, &manifests);
    let script = "cd ../.. && npm install --offline && npm ci --offline && npm test --workspaces --if-present";
    let folder = root.join("app/apps/web");
    let mut install = ConfinedCommand::project(script.to_owned(), folder, root.join("packages"));
    install.writable.push(root.join("app"));
    install.locked = vec![root.join(manifests[1].0), root.join(manifests[3].0)];
    install.reach = Reach::Internet;
    let result = run(install);
    assert_eq!(result.exit_code, Some(0), "{}", result.output_tail);
}

#[test]
fn pp_06_a_test_reads_the_packages_and_cannot_change_them() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    write(
        &root,
        &[("worktree/file", ""), ("packages/kept", "original")],
    );
    let packaged = |script: &str| {
        let (directory, packages) = (root.join("worktree"), root.join("packages"));
        let mut command = ConfinedCommand::project(script.to_owned(), directory, packages);
        command.caches = Some(root.join("caches"));
        command
    };
    let script = "cat ../packages/kept; mkdir \"$CARGO_HOME\"; echo x > ../packages/kept; \
                  ln -s /nowhere ../packages/.git; mkdir -p \"$UV_CACHE_DIR\"; echo x > \"$UV_CACHE_DIR/made\"";
    let result = run(packaged(script));
    assert!(result.output_tail.starts_with("original"), "{result:?}");
    assert_eq!(read(root.join("packages/kept")), "original");
    assert!(!root.join("packages/cargo").exists() && !root.join("packages/.git").is_symlink());
    assert_eq!(read(root.join("caches/uv/cache/made")), "x\n");

    // A link that an install left in the packages does not stop the commands that follow.
    symlink("/nowhere", root.join("packages/.git")).expect("link");
    let mut install = packaged("echo x > ../packages/kept");
    install.reach = Reach::Internet;
    run(install);
    assert_eq!(read(root.join("packages/kept")), "x\n");

    let variables = package_environment(Path::new("/p"), Path::new("/w"));
    assert_eq!(variables["GOCACHE"], "/w/go-build");
    assert_eq!(variables["UV_LINK_MODE"], "clone");
    assert_eq!(
        variables["pnpm_config_package_import_method"],
        "clone-or-copy"
    );
}

#[test]
fn pp_06_the_secret_files_of_other_checkouts_cannot_be_read() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    write(
        &root,
        &[("other/.env", "TOKEN=other-value\n"), ("project/file", "")],
    );
    let hidden = secret_files_in(&[root.join("other"), root.join("missing")]);
    assert_eq!(hidden, [root.join("other/.env")]);
    let mut command = confined("tr a-z A-Z < ../other/.env; true", root.join("project"));
    command.unreadable = hidden;
    let result = run(command);
    assert!(!result.output_tail.contains("OTHER-VALUE"), "{result:?}");
}

/// A folder of the worktree, as a project in one has. A command can replace it at any time.
#[test]
fn pp_06_a_project_in_a_folder_is_reached_through_its_worktree() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    let (worktree, person) = (root.join("worktree"), root.join("person"));
    let web = worktree.join("apps/web");
    let files = [(".env", "TOKEN=s3cr3t-value\n"), ("apps/web/.git", "")];
    write(&worktree, &files);
    std::fs::create_dir(&person).expect("directory");
    let from = |writable: &[&PathBuf], script: &str| {
        let mut command = confined(script, &web);
        command.packages = root.join("packages");
        command.writable = writable.iter().map(|path| path.to_path_buf()).collect();
        try_run(command)
    };
    // Not opened on its own, or it could not be renamed. The keys at the top are masked although
    // the folder has a `.git` of its own.
    let script = format!(
        "cat ../../.env; mv ../web ../moved && ln -s {} ../web",
        person.display()
    );
    let result = from(&[&worktree], &script).expect("command");
    assert_eq!(result.output_tail, "TOKEN=[secret]");
    assert!(web.is_symlink());
    for writable in [&[][..], &[&worktree], &[&web]] {
        assert!(from(writable, "echo x > made").is_err(), "{writable:?}");
    }
    assert!(!person.join("made").exists());
}

#[test]
fn fr_perm_02_ac3_the_fingerprint_follows_scripts_however_they_are_reached() {
    let t = r#""test":"true""#;
    let reached: [(&str, &str, &str); 17] = [
        ("", "node scripts/run", "scripts/run.js"),
        (
            "",
            "(cd c && npm test) && (cd s && npm test)",
            "s/package.json",
        ),
        (
            r#""test":"sh root.sh""#,
            "(cd c && npm test) && npm test",
            "root.sh",
        ),
        (r#""test":"run-s t:*","t:a":"sh a.sh""#, "npm test", "a.sh"),
        (
            r#""test":"concurrently npm:u","u":"sh a.sh""#,
            "npm test",
            "a.sh",
        ),
        (r#""b":"sh a.sh""#, "timeout -s KILL 60 npm run b", "a.sh"),
        ("", "make -C sub test", "sub/Makefile"),
        ("", "python3 -m tools.check", "tools/check.py"),
        ("", "sh scripts/ci.sh", "scripts/build.sh"),
        ("", "sh scripts/up.sh", "a.sh"),
        ("", "bash scripts/ci", "scripts/build.sh"),
        ("", "./scripts/ci", "scripts/build.sh"),
        (t, "yarn run test", ".yarn/y.cjs"),
        (t, "npm test", ".npmrc"),
        (t, "npm test", "shell.js"),
        (t, "pnpm test", ".pnpmfile.cjs"),
        (r#""a":"npm run b","b":"sh a.sh""#, "npm run a", "a.sh"),
    ];
    let fingerprints = |scripts: &str, command: &str, changed: &str| {
        let (_directory, root) = scratch();
        write(
            &root,
            &[
                ("package.json", &package(scripts)),
                ("c/package.json", &package(t)),
                ("s/package.json", &package(t)),
                ("scripts/ci.sh", "cd \"$(dirname \"$0\")\"\nsh build.sh\n"),
                (
                    "scripts/up.sh",
                    "cd \"$(git rev-parse --show-toplevel)\" && sh a.sh\n",
                ),
                ("scripts/ci", "sh scripts/build.sh\n"),
                ("scripts/build.sh", "true\n"),
                ("scripts/run.js", "1\n"),
                ("test/index.js", "1\n"),
                ("a.sh", "true\n"),
                ("root.sh", "true\n"),
                ("shell.js", "1\n"),
                ("sub/Makefile", "test:\n\ttrue\n"),
                ("tools/check.py", "1\n"),
                (".yarnrc.yml", "yarnPath: .yarn/y.cjs\n"),
                (".yarn/y.cjs", "1\n"),
                (".npmrc", "script-shell=./shell.js\n"),
                (".pnpmfile.cjs", "1\n"),
            ],
        );
        let before = block_on(fingerprint(&root, command)).expect("fingerprint");
        let new = if changed.ends_with("package.json") {
            package(r#""test":"echo changed""#)
        } else {
            "changed\n".to_owned()
        };
        write(&root, &[(changed, &new)]);
        let after = block_on(fingerprint(&root, command)).expect("fingerprint");
        (before, after)
    };
    for (scripts, command, changed) in reached {
        let (before, after) = fingerprints(scripts, command, changed);
        assert_ne!(before, after, "{command} -> {changed}");
    }

    // Agents may change tests, and a test that the runner finds by itself is not the command's.
    let (before, after) = fingerprints(r#""test":"node test""#, "npm test", "test/index.js");
    assert_eq!(before, after);
}

#[test]
#[ignore = "a process that tests which change Moon's environment start"]
fn helper_script() {
    let Ok(directory) = std::env::var("HELPER_DIRECTORY") else {
        return;
    };
    let script = std::env::var("HELPER_SCRIPT").expect("script");
    let mut command = confined(&script, directory);
    command
        .environment
        .insert("PORT".to_owned(), "4000".to_owned());
    println!("{}", run(command).output_tail);
}

#[test]
fn pp_06_a_command_inherits_nothing_from_moon() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    let hidden = [
        "NODE_USE_SYSTEM_CA",
        "NODE_OPTIONS",
        "SSL_CERT_FILE",
        "ANTHROPIC_API_KEY",
    ];
    let mut command = helper("helper_script");
    command
        .env("HELPER_DIRECTORY", &root)
        .env("HELPER_SCRIPT", "env");
    for name in hidden {
        command.env(name, "from-moon");
    }
    let output = command.output().expect("helper");
    let text = String::from_utf8_lossy(&output.stdout);
    let cargo_home = format!("CARGO_HOME={}", root.join("packages/cargo").display());
    assert!(
        text.contains("PORT=4000") && text.contains("CI=1") && text.contains(&cargo_home),
        "{text}"
    );
    for name in hidden {
        assert!(!text.contains(name), "{name} reached the command");
    }
}

#[test]
fn moon_reads_writes_and_copies_without_following_links() {
    let (_directory, root) = scratch();
    let (inside, outside, to) = (root.join("inside"), root.join("outside"), root.join("to"));
    let files = [
        ("outside/secret", "secret"),
        ("inside/dir/file", "data"),
        ("to/keep", ""),
    ];
    write(&root, &files);
    symlink(outside.join("secret"), inside.join("link")).expect("link");
    symlink(&outside, inside.join("linked")).expect("link");
    std::fs::hard_link(outside.join("secret"), inside.join("hard")).expect("link");
    for path in ["link", "linked/secret", "hard", "../outside/secret", "dir"] {
        assert!(
            commands::read_file(&inside, Path::new(path)).is_err(),
            "{path}"
        );
        assert!(
            commands::copy_file(&inside, &to, Path::new(path)).is_err(),
            "{path}"
        );
    }
    assert!(commands::write_file(&inside, Path::new("linked/new"), b"new").is_err());
    assert!(!outside.join("new").exists());
    // A link or a second name in the way is replaced, not written through.
    for path in ["link", "hard"] {
        commands::write_file(&inside, Path::new(path), b"new").expect("write");
        assert_eq!(read(inside.join(path)), "new");
        assert_eq!(read(outside.join("secret")), "secret");
    }
    let private = std::fs::Permissions::from_mode(0o600);
    std::fs::set_permissions(inside.join("dir/file"), private).expect("mode");
    commands::copy_file(&inside, &to, Path::new("dir/file")).expect("copy");
    assert_eq!(read(to.join("dir/file")), "data");
    let mode = std::fs::metadata(to.join("dir/file"))
        .expect("copy")
        .permissions()
        .mode();
    assert_eq!(mode & 0o777, 0o600);
}

fn git(directory: &Path, arguments: &[&str]) {
    let settings = "-c user.name=a -c user.email=a@b -c protocol.file.allow=always \
                    -c init.defaultBranch=main -c commit.gpgsign=false";
    let status = Command::new("git")
        .args(settings.split_whitespace())
        .args(arguments)
        .current_dir(directory)
        .status()
        .expect("git");
    assert!(status.success(), "git {arguments:?}");
}

/// A repository at `root/project` with a worktree at `root/worktree`, as a thread has.
fn repository(root: &Path, files: &[(&str, &str)]) -> Project {
    let project = root.join("project");
    std::fs::create_dir_all(&project).expect("directory");
    write(&project, files);
    git(&project, &["init", "--quiet"]);
    git(&project, &["add", "-A"]);
    git(
        &project,
        &["commit", "--quiet", "--allow-empty", "-m", "first"],
    );
    git(
        &project,
        &["worktree", "add", "--quiet", "../worktree", "-b", "thread"],
    );
    Project {
        id: ProjectId(1),
        root: project,
        app_dir: PathBuf::new(),
        next_thread_number: 1,
        next_requirement_number: 1,
        setup: ProjectSetup::default(),
    }
}

/// Approves `command` as the install command, as it is in the person's checkout.
fn install(project: &mut Project, command: &str) {
    project.setup.approved_at = Some(Default::default());
    project.setup.install = Some(ProjectCommand {
        command: command.to_owned(),
        fingerprint: block_on(fingerprint(&project.root.join(&project.app_dir), command))
            .expect("fingerprint"),
    });
}

fn prepared(worktree: &Path, project: &Project) -> anyhow::Result<Prepared> {
    let packages = worktree.with_file_name("packages");
    let stop = CancellationToken::new();
    block_on(prepare(worktree, project, &packages, &[], stop))
}

#[test]
fn fr_setup_03_ac2_prepare_copies_the_listed_files_and_installs() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    let mut project = repository(&root, &[(".gitignore", ".env*\n"), ("setup.sh", "true\n")]);
    write(
        &project.root,
        &[(".env", "TOKEN=s3cr3t-value\n"), (".env.other", "")],
    );
    project.setup.copied_files = vec![".env".into()];
    install(
        &mut project,
        "cat .env > installed; echo \"offline=$CARGO_NET_OFFLINE\" > network",
    );
    let worktree = root.join("worktree");

    let result = prepared(&worktree, &project).expect("prepare");
    let Prepared::Ready(secrets) = result else {
        panic!("{result:?}");
    };
    assert_eq!(read(worktree.join("network")), "offline=\n");
    assert_eq!(secrets.mask("s3cr3t-value"), "[secret]");
    assert_eq!(read(worktree.join("installed")), "TOKEN=s3cr3t-value\n");
    assert!(!worktree.join(".env.other").exists());

    // Covers: FR-SETUP-03.AC5
    install(&mut project, "cat .env; false");
    let result = prepared(&worktree, &project).expect("prepare");
    let Prepared::InstallFailed(result) = result else {
        panic!("{result:?}");
    };
    assert_eq!(result.output_tail, "TOKEN=[secret]");
    assert_eq!(result.command, "cat .env; false");
    assert_eq!(result.commit.len(), 40);

    // Covers: FR-PERM-02.AC3
    install(&mut project, "sh setup.sh && echo ran > ran");
    let approved = project.setup.install.clone().expect("install");
    assert!(block_on(is_still_approved(&worktree, &approved)));
    write(&worktree, &[("setup.sh", "false\n")]);
    assert!(!block_on(is_still_approved(&worktree, &approved)));
    let result = prepared(&worktree, &project).expect("prepare");
    assert!(matches!(result, Prepared::InstallChanged), "{result:?}");
    assert!(!worktree.join("ran").exists());

    // Nor where a link leads that an agent put in place of the project's folder.
    install(&mut project, "true");
    symlink(&project.root, worktree.join("app")).expect("link");
    project.app_dir = "app".into();
    assert!(prepared(&worktree, &project).is_err());
    project.app_dir = PathBuf::new();
    assert!(prepared(&worktree, &project).is_ok());

    project.setup.approved_at = None;
    assert!(prepared(&worktree, &project).is_err());
}

#[test]
#[ignore = "a process that e_23_submodules_are_fetched_before_the_libraries starts"]
fn helper_submodules() {
    let Ok(root) = std::env::var("HELPER_DIRECTORY") else {
        return;
    };
    let root = PathBuf::from(root);
    write(&root, &[("library/code", "code")]);
    git(&root.join("library"), &["init", "--quiet"]);
    git(&root.join("library"), &["add", "-A"]);
    git(
        &root.join("library"),
        &["commit", "--quiet", "-m", "library"],
    );
    let mut project = repository(&root, &[]);
    git(
        &project.root,
        &["submodule", "--quiet", "add", "../library", "vendored"],
    );
    git(&project.root, &["commit", "--quiet", "-m", "submodule"]);
    // As after a clone that never ran `git submodule init`.
    git(
        &project.root,
        &["config", "--remove-section", "submodule.vendored"],
    );
    git(
        &project.root,
        &[
            "config",
            "remote.origin.url",
            &project.root.to_string_lossy(),
        ],
    );
    let worktree = root.join("worktree");
    git(&worktree, &["reset", "--quiet", "--hard", "main"]);
    // The install scripts that follow cannot reach the submodule's git directory.
    install(
        &mut project,
        "git submodule update --init --recursive && cat vendored/code > installed && ! touch \"$(git -C vendored rev-parse --git-dir)/planted\"",
    );
    let result = prepared(&worktree, &project).expect("prepare");
    assert!(matches!(result, Prepared::Ready(_)), "{result:?}");
    assert_eq!(read(worktree.join("installed")), "code");
}

#[test]
fn e_23_submodules_are_fetched_before_the_libraries() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    // Git fetches from a local path only when the person's own settings say so.
    write(
        &root,
        &[("home/.gitconfig", "[protocol \"file\"]\n\tallow = always\n")],
    );
    let output = helper("helper_submodules")
        .env("HOME", root.join("home"))
        .env("HELPER_DIRECTORY", &root)
        .output()
        .expect("helper");
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
}

/// Settings that a network behind a proxy needs. Moon passes none of them on; only this test does,
/// so that it can run on such a machine.
const PROXY: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "NODE_EXTRA_CA_CERTS",
    "PIP_CERT",
    "CARGO_HTTP_CAINFO",
];

#[test]
#[ignore = "a process that an_install_with_an_empty_home_stays_inside_the_caches starts"]
fn helper_installs() {
    let Ok(root) = std::env::var("HELPER_DIRECTORY") else {
        return;
    };
    let root = PathBuf::from(root);
    let manifest = r#"{"name": "app", "version": "1.0.0", "dependencies": {"is-number": "7.0.0"}}"#;
    let cargo = "[package]\nname = \"app\"\nversion = \"0.1.0\"\n[workspace]\n[lib]\npath = \"lib.rs\"\n[dependencies]\nitoa = \"1\"\n";
    let go = "module app\n\ngo 1.21\n\nrequire github.com/google/uuid v1.6.0\n";
    let main = "package main\n\nimport _ \"github.com/google/uuid\"\n\nfunc main() {}\n";
    let projects: [(&str, &str, &[(&str, &str)]); 8] = [
        ("npm", "npm install", &[("package.json", manifest)]),
        ("pnpm", "pnpm install", &[("package.json", manifest)]),
        ("yarn", "yarn install", &[("package.json", manifest)]),
        ("bun", "bun install", &[("package.json", manifest)]),
        (
            "cargo",
            "cargo fetch",
            &[("Cargo.toml", cargo), ("lib.rs", "")],
        ),
        (
            "go",
            "go mod download github.com/google/uuid",
            &[("go.mod", go), ("main.go", main)],
        ),
        ("uv", "uv venv && uv pip install six", &[]),
        (
            "python3",
            "python3 -m venv .venv && .venv/bin/pip install six",
            &[],
        ),
    ];
    // What a test does with each: use the library, with the packages read-only and no Internet.
    let required = "node -e \"require('is-number')\"";
    let tests = [
        required,
        required,
        required,
        "bun -e \"require('is-number')\"",
        "cargo build",
        "go build ./...",
        "uv run --no-project python -c \"import six\"",
        ".venv/bin/python -c \"import six\"",
    ];
    let mut failed = Vec::new();
    for ((tool, script, files), test) in projects.into_iter().zip(tests) {
        if which::which(tool).is_err() {
            println!("{tool}: not installed");
            continue;
        }
        let directory = root.join(tool);
        std::fs::create_dir_all(&directory).expect("directory");
        write(&directory, files);
        let packages = root.join("packages");
        let mut test =
            ConfinedCommand::project(test.to_owned(), directory.clone(), packages.clone());
        test.caches = Some(root.join("caches"));
        let mut command = ConfinedCommand::project(script.to_owned(), directory, packages);
        command.reach = Reach::Internet;
        command.environment.extend(
            PROXY
                .iter()
                .filter_map(|name| Some((name.to_string(), std::env::var(name).ok()?))),
        );
        for (step, command) in [("install", command), ("test", test)] {
            let result = run(command);
            println!("{tool} {step}: {:?}", result.exit_code);
            if result.exit_code != Some(0) {
                println!("{}", result.output_tail);
                failed.push((tool, step));
                break;
            }
        }
    }
    assert!(failed.is_empty(), "{failed:?}");
}

/// Finds a cache that is missing from the list: an install cannot write anywhere else.
#[test]
#[cfg_attr(
    not(target_os = "macos"),
    ignore = "needs the registries; macOS CI runs it"
)]
fn an_install_with_an_empty_home_stays_inside_the_caches() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    let home = root.join("home");
    std::fs::create_dir(&home).expect("home");
    let mut command = helper("helper_installs");
    command.env("HOME", &home).env("HELPER_DIRECTORY", &root);
    if let Some(real_home) = std::env::var_os("HOME") {
        let rustup = std::env::var_os("RUSTUP_HOME")
            .unwrap_or_else(|| Path::new(&real_home).join(".rustup").into());
        command.env("RUSTUP_HOME", rustup).env_remove("CARGO_HOME");
    }
    let output = command.output().expect("helper");
    let text = String::from_utf8_lossy(&output.stdout);
    // Directories do not count: the sandbox's own probe, which runs as Moon, makes the cache one.
    let found = Command::new("find")
        .arg(&home)
        .args(["!", "-type", "d"])
        .output()
        .expect("find");
    let left = String::from_utf8_lossy(&found.stdout);
    let report = format!("{text}left in the empty home: {left:?}\n");
    // libtest hides what a passing test prints, and a tool that is not installed
    // is skipped, so the log would not say what this test has covered.
    std::io::Write::write_all(&mut std::io::stderr(), report.as_bytes()).expect("stderr");
    assert!(output.status.success() && left.is_empty(), "{report}");
}

#[test]
fn fr_perm_02_ac3_what_a_new_worktree_lacks_does_not_change_the_fingerprint() {
    let (_directory, root) = scratch();
    let manifest = package(r#""prepare": "sh vendored/build.sh""#);
    let hidden = "out/\n.npmrc\n.cargo\n";
    write(&root, &[("library/package.json", &manifest)]);
    git(&root.join("library"), &["init", "--quiet"]);
    git(&root.join("library"), &["add", "-A"]);
    git(&root.join("library"), &["commit", "--quiet", "-m", "1"]);
    let project = repository(
        &root,
        &[(".gitignore", hidden), ("package.json", &manifest)],
    );
    let checkout = &project.root;
    let file = ["-c", "protocol.file.allow=always"];
    git(
        checkout,
        &[
            &file[..],
            &["submodule", "--quiet", "add", "../library", "vendored"],
        ]
        .concat(),
    );
    git(checkout, &["commit", "--quiet", "-m", "submodule"]);
    let worktree = root.join("worktree");
    git(&worktree, &["reset", "--quiet", "--hard", "main"]);
    // Only the person's checkout has these, and only it has the submodule.
    let ignored = [
        ("out/package.json", manifest.as_str()),
        (".npmrc", "x"),
        (".cargo/config.toml", "x"),
    ];
    write(checkout, &ignored);
    let of = |root: &Path, command| block_on(fingerprint(root, command)).expect("fingerprint");
    for command in ["npm ci", "cargo fetch"] {
        assert_eq!(of(checkout, command), of(&worktree, command), "{command}");
    }

    let before = of(&worktree, "npm ci");
    let head = String::from_utf8(
        Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&worktree)
            .output()
            .expect("git")
            .stdout,
    );
    let other = format!("160000,{},vendored", head.expect("text").trim());
    git(&worktree, &["update-index", "--cacheinfo", &other]);
    assert_ne!(
        of(&worktree, "npm ci"),
        before,
        "another commit of the submodule"
    );
}

#[test]
fn fr_perm_02_ac3_an_install_counts_what_packages_run_while_they_are_built() {
    for (command, changed) in [
        ("npm ci", "native/binding.gyp"),
        ("uv sync", "hatch_build.py"),
        ("poetry install", "build.py"),
        (
            ".venv/bin/pip install -r requirements.txt",
            "library/setup.py",
        ),
    ] {
        let (_directory, root) = scratch();
        let of = || block_on(fingerprint(&root, command)).expect("fingerprint");
        write(&root, &[("package.json", "{}"), (changed, "1")]);
        let before = of();
        write(&root, &[(changed, "2")]);
        assert_ne!(of(), before, "{command}");
    }
}

#[test]
fn fr_perm_02_ac3_only_a_test_runner_says_that_a_file_is_a_test() {
    for (command, file, counts) in [
        ("node --test test/app.test.js", "test/app.test.js", false),
        (".venv/bin/python -m pytest tests/a.py", "tests/a.py", false),
        ("npx vitest run src/a.test.ts", "src/a.test.ts", false),
        ("node test.js", "test.js", true),
        ("python3 tests/run_all.py", "tests/run_all.py", true),
        (
            "node --import ./setup.mjs --test test/a.js",
            "setup.mjs",
            true,
        ),
        ("vitest --config vitest.config.ts", "vitest.config.ts", true),
    ] {
        let (_directory, root) = scratch();
        let of = || block_on(fingerprint(&root, command)).expect("fingerprint");
        write(&root, &[(file, "1")]);
        let before = of();
        write(&root, &[(file, "2")]);
        assert_eq!(of() != before, counts, "{command}");
    }
}

#[test]
fn a_repository_cannot_keep_the_guess_from_ending() {
    let (_directory, root) = scratch();
    let again = vec!["npm run test"; 30].join(" && ");
    write(
        &root,
        &[("package.json", &package(&format!(r#""test": "{again}""#)))],
    );
    let guess = || block_on(guess_commands(&root, Path::new(""))).expect("guess");
    guess();
    for path in ["package.json", "Makefile", "requirements.txt"] {
        std::fs::remove_file(root.join(path)).ok();
        symlink("/dev/zero", root.join(path)).expect("link");
    }
    let guess = guess();
    assert!(guess.test.is_none() && guess.start.is_none(), "{guess:?}");
}

#[test]
fn fr_setup_03_the_worktree_is_taken_by_its_real_path_and_as_a_whole() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    let mut project = repository(&root, &[("apps/web/file", "")]);
    project.app_dir = "apps/web".into();
    // A workspace installs at its top.
    install(&mut project, "echo x > ../../installed");
    symlink(root.join("worktree"), root.join("link")).expect("link");
    let result = prepared(&root.join("link"), &project).expect("prepare");
    assert!(matches!(result, Prepared::Ready(_)), "{result:?}");
    assert!(root.join("worktree/installed").exists());
}

/// Finder writes an accent as a letter of its own, and git writes the same name in one piece.
#[test]
fn fr_setup_03_a_folder_can_have_a_name_with_accents() {
    if !sandbox_available() {
        return;
    }
    let (_directory, root) = scratch();
    let name = "u\u{31b}\u{301}ng du\u{323}ng";
    let (script, ignored) = (format!("{name}/setup.sh"), format!("{name}/made"));
    let files = [(script.as_str(), "echo : > made"), (".gitignore", "made\n")];
    let mut project = repository(&root, &files);
    // Only in the person's checkout, so it cannot count.
    write(&project.root, &[(&ignored, "")]);
    let opened = project.root.join(name).canonicalize().expect("folder");
    project.app_dir = opened
        .strip_prefix(&project.root)
        .expect("inside")
        .to_owned();
    install(&mut project, "sh setup.sh; sh made");
    let worktree = root.join("worktree");
    let result = prepared(&worktree, &project).expect("prepare");
    assert!(matches!(result, Prepared::Ready(_)), "{result:?}");
    assert!(worktree.join(&ignored).exists());

    write(&worktree, &[(&script, "false")]);
    let result = prepared(&worktree, &project).expect("prepare");
    assert!(matches!(result, Prepared::InstallChanged), "{result:?}");

    // A link is another matter, even one that stays in the worktree.
    install(&mut project, "true");
    symlink(name, worktree.join("link")).expect("link");
    for elsewhere in ["link", "../project"] {
        project.app_dir = elsewhere.into();
        assert!(prepared(&worktree, &project).is_err(), "{elsewhere}");
    }
}

#[test]
fn sbr_23_secrets_in_other_formats_and_from_the_command_itself_are_masked() {
    let (_directory, root) = scratch();
    let files = [
        (
            ".netrc",
            "machine example.com login me password n3trc-value\n",
        ),
        (".env", "A=\"abc\\\"def-escaped\"\nPLAIN=pl4in-value\n"),
        ("secrets.yml", "key: y4ml-value\n"),
    ];
    write(&root, &files);
    std::fs::hard_link(root.join(".env"), root.join("second-name")).expect("link");
    // It takes no room on the disk, and must take none in memory.
    let hole = std::fs::File::create(root.join("large.env")).expect("file");
    hole.set_len(1 << 40).expect("size");
    let masked = Secrets::in_directory(&root).mask(
        "n3trc-value abc\"def-escaped pl4in-value y4ml-value postgres://me:p@ss/w0rd@db/app \
         http://localhost:3000/@vite/client",
    );
    assert_eq!(
        masked,
        "[secret] [secret] [secret] [secret] postgres://me:[secret]@db/app http://localhost:3000/@vite/client"
    );
    if sandbox_available() {
        let result = run(confined(
            "echo TOKEN=m4de-by-setup > new.env; cat new.env",
            &root,
        ));
        assert_eq!(result.output_tail, "TOKEN=[secret]");
    }
}

#[test]
#[ignore = "a process that a_write_that_fails_keeps_the_old_file starts"]
fn helper_failing_write() {
    let Ok(root) = std::env::var("HELPER_DIRECTORY") else {
        return;
    };
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: only this process is limited. Writing past the limit fails as on a full disk.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        libc::setrlimit(libc::RLIMIT_FSIZE, &none);
    }
    assert!(commands::write_file(Path::new(&root), Path::new("plan.md"), b"new").is_err());
}

#[test]
fn a_write_that_fails_keeps_the_old_file() {
    let (_directory, root) = scratch();
    write(&root, &[("notes/plan.md", "by the person")]);
    let notes = root.join("notes");
    helper("helper_failing_write")
        .env("HELPER_DIRECTORY", &notes)
        .output()
        .expect("helper");
    assert_eq!(read(notes.join("plan.md")), "by the person");
    assert_eq!(std::fs::read_dir(&notes).expect("folder").count(), 1);
}
