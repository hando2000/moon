//! What a project needs before a thread can run in it (`FR-SETUP-02`, `FR-SETUP-03`,
//! `FR-CARD-12`).

use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    io::Read as _,
    path::{Component, Path, PathBuf},
    sync::LazyLock,
};

use agent_spi::CancellationToken;
use anyhow::{Context as _, Result, ensure};
use regex::Regex;
use sha2::{Digest as _, Sha256};
use studio_core::model::{CardBody, CommandResult, Project, ProjectCommand, ProjectSetup};

use crate::{
    commands::{
        self, ConfinedCommand, HEAVY_DIRECTORIES, Reach, Secrets, looks_secret, secret_files,
    },
    git::{Git, SAFE_CONFIG},
};

/// Builds `CardBody::Project`. Reads files only; runs nothing from the project. A guess is only a
/// starting point: a script that merely lints or formats is never offered as the test command, and
/// `{port}` is added only for tools known to take it.
pub async fn guess(git: &Git, opened: &Path) -> Result<CardBody> {
    let opened = opened
        .canonicalize()
        .with_context(|| format!("Cannot open {}", opened.display()))?;
    let facts = git.facts(&opened).await?;
    let missing_git = !facts.as_ref().is_some_and(|facts| facts.has_commit);
    let root = facts
        .as_ref()
        .map_or_else(|| opened.clone(), |facts| facts.root.clone());
    let app_dir = opened.strip_prefix(&root).unwrap_or(Path::new(""));

    let mut setup = guess_commands(&root, app_dir).await?;
    setup.base_branch = facts.as_ref().and_then(|facts| facts.base_guess.clone());
    let (first_commit_files, secret_files) = if missing_git {
        let mut files = if facts.is_some() {
            list_files(git, &root, &[], &["--cached", "--others"]).await?
        } else {
            list_files_without_repository(git, &root).await?
        };
        files.retain(|file| !looks_secret(file));
        (files, secret_files(&root))
    } else {
        // Only what git ignores is missing from a new worktree.
        let ignored =
            list_files(git, &root, &[], &["--others", "--ignored", "--directory"]).await?;
        let mut secrets = files_in(&root, ignored);
        secrets.retain(|file| looks_secret(file));
        (Vec::new(), secrets)
    };
    Ok(CardBody::Project {
        guess: setup,
        missing_git,
        first_commit_files,
        secret_files,
    })
}

/// Git names a folder that it ignores as a whole, not what is in it. This finds the keys there.
fn files_in(root: &Path, paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let files = paths.into_iter().flat_map(|path| {
        let folder = root.join(&path);
        let heavy = path.file_name().and_then(OsStr::to_str);
        let heavy = heavy.is_some_and(|name| HEAVY_DIRECTORIES.contains(&name));
        match folder.symlink_metadata() {
            Ok(metadata) if metadata.is_dir() && !heavy => {
                let files = secret_files(&folder);
                files.iter().map(|file| path.join(file)).collect()
            }
            _ => vec![path],
        }
    });
    files.collect()
}

/// `git ls-files`, for a folder that no agent has written to yet.
async fn list_files(
    git: &Git,
    root: &Path,
    before: &[String],
    options: &[&str],
) -> Result<Vec<PathBuf>> {
    let mut command = util::command::new_command(&git.binary);
    for setting in SAFE_CONFIG {
        command.arg("-c").arg(setting);
    }
    command
        .args(before)
        .args(["ls-files", "-z", "--exclude-standard"])
        .args(options)
        // A folder that is no repository must not count as part of the one around it.
        .env("GIT_CEILING_DIRECTORIES", root.parent().unwrap_or(root))
        .current_dir(root);
    let output = command.output().await.context("Cannot run git")?;
    ensure!(
        output.status.success(),
        "Cannot list the files of {}: {}",
        root.display(),
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output
        .stdout
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| PathBuf::from(String::from_utf8_lossy(name).into_owned()))
        .collect())
}

/// What the first commit of a new repository would hold. A throwaway repository elsewhere reads
/// the `.gitignore` files, so the folder stays as it is until the person says so.
async fn list_files_without_repository(git: &Git, root: &Path) -> Result<Vec<PathBuf>> {
    let scratch = tempfile::tempdir()?;
    let repository = scratch.path().join("repository");
    let mut command = util::command::new_command(&git.binary);
    command.args(["init", "--quiet", "--bare"]).arg(&repository);
    let output = command.output().await.context("Cannot run git")?;
    ensure!(
        output.status.success(),
        "Cannot list the files of {}",
        root.display()
    );
    let before = [
        format!("--git-dir={}", repository.display()),
        format!("--work-tree={}", root.display()),
    ];
    // A folder without git often has no `.gitignore` either.
    let excludes: Vec<String> = [
        "node_modules",
        "target",
        ".venv",
        "venv",
        "__pycache__",
        ".next",
    ]
    .map(|name| format!("--exclude={name}/"))
    .into();
    let mut options = vec!["--others"];
    options.extend(excludes.iter().map(String::as_str));
    list_files(git, root, &before, &options).await
}

/// The commands `CARD-PROJECT` offers for the folder `app_dir` of the repository at `root`, from
/// its files alone. The table was tried on ten public repositories.
pub async fn guess_commands(root: &Path, app_dir: &Path) -> Result<ProjectSetup> {
    let app = root.join(app_dir);
    let has = |name: &str| app.join(name).exists();
    let read = |name: &str| read_text(root, &app.join(name)).unwrap_or_default();
    let scripts = package_scripts(root, &app.join("package.json"));
    let steps = Cell::new(MOST_STEPS);
    let JavaScript { runner, lockfile } = JavaScript::of(root, app_dir);

    let mut install = Vec::new();
    if root.join(".gitmodules").exists() {
        install.push(SUBMODULE_UPDATE.to_owned());
    }
    if has("package.json") {
        // A lock file that the package manager refuses is installed anyway and then put back, so
        // that the thread's diff stays clean. `git checkout` would have to write the index, which
        // the sandbox keeps read-only.
        let locked = |frozen: &str, loose: &str, lockfile: &str| {
            format!("({frozen} || {{ {loose} && git checkout-index -f -- {lockfile}; }})")
        };
        install.push(match &lockfile {
            Some(path) if runner == "pnpm" => locked(
                "pnpm install --frozen-lockfile",
                "pnpm install --no-frozen-lockfile",
                path,
            ),
            Some(path) if runner == "yarn" => {
                locked("yarn install --frozen-lockfile", "yarn install", path)
            }
            Some(path) if runner == "bun" => {
                locked("bun install --frozen-lockfile", "bun install", path)
            }
            Some(path) => locked("npm ci", "npm install", path),
            None => "npm install --no-package-lock".to_owned(),
        });
    }
    let python = python_version(&read);
    let mut python_prefix = "";
    if has("uv.lock") {
        python_prefix = "uv run ";
        install.push("uv sync".to_owned());
    } else if has("poetry.lock") {
        python_prefix = "poetry run ";
        let mut command = "poetry install".to_owned();
        if !is_installable_package(&app, &read("pyproject.toml")) {
            command.push_str(" --no-root");
        }
        if let Some(version) = &python {
            command = format!(
                "poetry env use \"$(uv python find {version} || (uv python install {version} && uv python find {version}))\" && {command}"
            );
        }
        install.push(command);
    } else if has("requirements.txt") {
        python_prefix = ".venv/bin/";
        let environment = match &python {
            Some(version) => format!("uv venv --seed --python {version} .venv"),
            None => "python3 -m venv .venv".to_owned(),
        };
        install.push(format!(
            "{environment} && .venv/bin/pip install -r requirements.txt"
        ));
    }
    if has("Cargo.toml") {
        install.push("cargo fetch".to_owned());
    }
    if has("go.mod") {
        install.push("go mod download".to_owned());
    }

    // These it reads whole, whatever they are.
    let readable = ["package.json", "Makefile"].into_iter().all(|name| {
        let path = app.join(name);
        !path.exists() || read_text(root, &path).is_some()
    });
    let checks = readable.then(|| agent_evidence::suggested_checks(&app));
    let test = checks.into_iter().flatten().find_map(|check| {
        let words: Vec<&str> = check.split(' ').collect();
        match words.as_slice() {
            ["cargo", "test", ..] | ["go", "test", ..] => Some(check),
            ["npm" | "pnpm" | "yarn", "run", "test"] => {
                let script = scripts.get("test")?;
                (kind_of(script, &scripts, &steps) == Kind::Other)
                    .then(|| format!("{runner} run test"))
            }
            ["python3", "-m", "pytest"] => Some(match python_prefix {
                "" => check,
                ".venv/bin/" => ".venv/bin/python -m pytest".to_owned(),
                prefix => format!("{prefix}python -m pytest"),
            }),
            ["make", target] => {
                let recipe = make_recipe(&read("Makefile"), target);
                (kind_of(&recipe, &scripts, &steps) == Kind::Other).then_some(check)
            }
            _ => None,
        }
    });

    let start = ["dev", "start", "serve"]
        .into_iter()
        .find_map(|name| Some((name, scripts.get(name)?)))
        .map(|(name, script)| {
            let mut command = format!("{runner} run {name}");
            if takes_port_flag(script) {
                // npm takes flags for itself unless they come after `--`.
                if runner == "npm" {
                    command.push_str(" --");
                }
                command.push_str(" --port {port}");
            }
            command
        })
        .or_else(|| other_start(root, &app, python_prefix));

    let command = |command: Option<String>| {
        let app = app.clone();
        async move {
            let Some(command) = command else {
                return Ok(None);
            };
            let fingerprint = fingerprint(&app, &command).await?;
            anyhow::Ok(Some(ProjectCommand {
                command,
                fingerprint,
            }))
        }
    };
    Ok(ProjectSetup {
        install: command((!install.is_empty()).then(|| install.join(" && "))).await?,
        test: command(test).await?,
        start: command(start).await?,
        ..ProjectSetup::default()
    })
}

const SUBMODULE_UPDATE: &str = "git submodule update --init --recursive";

const LOCKFILES: &[(&str, &str)] = &[
    ("pnpm-lock.yaml", "pnpm"),
    ("yarn.lock", "yarn"),
    ("package-lock.json", "npm"),
    ("bun.lock", "bun"),
    ("bun.lockb", "bun"),
];

struct JavaScript {
    runner: &'static str,
    /// Relative to the app's folder.
    lockfile: Option<String>,
}

impl JavaScript {
    /// A workspace keeps one lock file at its top, so the folders above the app count too.
    fn of(root: &Path, app_dir: &Path) -> Self {
        for (up, directory) in app_dir.ancestors().enumerate() {
            for (name, runner) in LOCKFILES {
                if root.join(directory).join(name).exists() {
                    return Self {
                        runner,
                        lockfile: Some(format!("{}{name}", "../".repeat(up))),
                    };
                }
            }
        }
        Self {
            runner: "npm",
            lockfile: None,
        }
    }
}

/// More than any manifest or script that a person wrote.
const LARGEST_TEXT: u64 = 4 << 20;

/// The contents of a file of the repository. Git keeps links, so one can lead out of it, or to a
/// device that never ends.
fn read_contents(repository: &Path, path: &Path) -> Option<Vec<u8>> {
    let real = path.canonicalize().ok()?;
    if !real.starts_with(repository.canonicalize().ok()?) {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    // Opening a pipe would otherwise wait for someone to write to it.
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(&mut options, libc::O_NONBLOCK);
    let file = options.open(real).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut contents = Vec::new();
    let length = file
        .take(LARGEST_TEXT + 1)
        .read_to_end(&mut contents)
        .ok()?;
    (length as u64 <= LARGEST_TEXT).then_some(contents)
}

fn read_text(repository: &Path, path: &Path) -> Option<String> {
    String::from_utf8(read_contents(repository, path)?).ok()
}

fn package_scripts(repository: &Path, path: &Path) -> BTreeMap<String, String> {
    let package: serde_json::Value = read_text(repository, path)
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default();
    package
        .get("scripts")
        .and_then(|scripts| scripts.as_object())
        .into_iter()
        .flatten()
        .filter_map(|(name, script)| Some((name.clone(), script.as_str()?.to_owned())))
        .collect()
}

/// The Python version that the project's own files ask for.
fn python_version(read: &impl Fn(&str) -> String) -> Option<String> {
    [
        (r"^(3\.\d+)", ".python-version"),
        (r"python-(3\.\d+)", "runtime.txt"),
        (r"^FROM\s+python:(3\.\d+)", "Dockerfile"),
        (
            r#"requires-python\s*=\s*"[>=~^ ]*(3\.\d+)"#,
            "pyproject.toml",
        ),
        (r#"^python\s*=\s*"[>=~^ ]*(3\.\d+)"#, "pyproject.toml"),
    ]
    .iter()
    .find_map(|(pattern, file)| {
        let pattern = Regex::new(&format!("(?m){pattern}")).ok()?;
        let version = pattern.captures(&read(file))?.get(1)?.as_str().to_owned();
        Some(version)
    })
}

/// Poetry refuses to install a project that has no package of its own name.
fn is_installable_package(app: &Path, text: &str) -> bool {
    if text.contains("package-mode = false") {
        return false;
    }
    if text.lines().any(|line| line.starts_with("packages")) {
        return true;
    }
    let name = text.lines().find_map(|line| {
        let value = line.strip_prefix("name")?.trim_start().strip_prefix('=')?;
        Some(value.trim().trim_matches('"').replace('-', "_"))
    });
    name.is_some_and(|name| {
        [name.clone(), format!("src/{name}"), format!("{name}.py")]
            .iter()
            .any(|path| app.join(path).exists())
    })
}

fn other_start(root: &Path, app: &Path, python_prefix: &str) -> Option<String> {
    let read = |name: &str| read_text(root, &app.join(name)).unwrap_or_default();
    let entries = |directory: &Path| {
        std::fs::read_dir(directory)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| entry.path())
    };
    if app.join("go.mod").exists() {
        let main_here = entries(app).any(|path| {
            path.extension().is_some_and(|extension| extension == "go")
                && read_text(root, &path).is_some_and(|text| text.contains("package main"))
        });
        if main_here {
            return Some("go run .".to_owned());
        }
        let mut commands = entries(&app.join("cmd"));
        let only = commands.next()?;
        let name = only.file_name()?.to_str()?;
        return commands
            .next()
            .is_none()
            .then(|| format!("go run ./cmd/{name}"));
    }
    if app.join("Cargo.toml").exists() {
        return Some("cargo run".to_owned());
    }
    let packages = (read("requirements.txt") + &read("pyproject.toml")).to_lowercase();
    if packages.contains("fastapi") {
        let found = ["main.py", "app.py", "app/main.py", "src/main.py"]
            .into_iter()
            .find(|path| read(path).contains("FastAPI("));
        if let Some(path) = found {
            let module = path.trim_end_matches(".py").replace('/', ".");
            return Some(format!(
                "{python_prefix}uvicorn {module}:app --port {{port}}"
            ));
        }
    }
    let flask = packages.lines().any(|line| {
        line.strip_prefix("flask")
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '-'))
    });
    (app.join(".flaskenv").exists() || flask)
        .then(|| format!("{python_prefix}flask run --port {{port}}"))
}

/// The words of each simple command on a line of shell. Enough to find which scripts a command
/// leads to; it does not expand anything.
fn simple_commands(text: &str) -> Vec<Vec<String>> {
    let mut commands = vec![Vec::new()];
    let mut word: Option<String> = None;
    let mut quote = None;
    let mut characters = text.chars();
    let end_word = |word: &mut Option<String>, commands: &mut Vec<Vec<String>>| {
        if let (Some(word), Some(command)) = (word.take(), commands.last_mut())
            && word != "{"
            && word != "}"
        {
            command.push(word);
        }
    };
    while let Some(character) = characters.next() {
        match (quote, character) {
            (Some(open), _) if character == open => quote = None,
            (Some('"') | None, '\\') => match characters.next() {
                Some('\n') | None => {}
                Some(next) => word.get_or_insert_default().push(next),
            },
            (Some(_), _) => word.get_or_insert_default().push(character),
            (None, '\'' | '"') => {
                quote = Some(character);
                word.get_or_insert_default();
            }
            (None, '#') if word.is_none() => {
                if characters.by_ref().any(|next| next == '\n') {
                    commands.push(Vec::new());
                }
            }
            (None, ';' | '&' | '|' | '\n') => {
                end_word(&mut word, &mut commands);
                commands.push(Vec::new());
            }
            // A command of their own, so that a `cd` can end where its subshell does.
            (None, '(' | ')') => {
                end_word(&mut word, &mut commands);
                commands.extend([vec![character.to_string()], Vec::new()]);
            }
            (None, '<' | '>' | ' ' | '\t' | '\r') => end_word(&mut word, &mut commands),
            (None, _) => word.get_or_insert_default().push(character),
        }
    }
    end_word(&mut word, &mut commands);
    commands.retain(|command| !command.is_empty());
    commands
}

/// Leaves out what only sets up the program that follows.
fn program(words: &[String]) -> &[String] {
    let sets_up = |word: &str| {
        word.split_once('=').is_some_and(|(name, _)| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        }) || matches!(
            word,
            "if" | "then"
                | "else"
                | "elif"
                | "do"
                | "while"
                | "!"
                | "exec"
                | "time"
                | "nohup"
                | "env"
                | "nice"
                | "command"
                | "cross-env"
        )
    };
    let mut words = words;
    while let Some((first, rest)) = words.split_first() {
        if first == "timeout" {
            // Its own flags and then how long, before the command.
            let time = |c: char| c.is_ascii_digit() || c == '$';
            let how_long = rest.iter().position(|word| word.starts_with(time));
            words = how_long
                .and_then(|index| rest.get(index + 1..))
                .unwrap_or_default();
        } else if sets_up(first) {
            words = rest;
        } else {
            break;
        }
    }
    words
}

/// Ordered so that the greatest one says what the whole script is.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    /// Prints or does nothing, as the `test` script that `npm init` writes does.
    Nothing,
    /// Lints, formats or checks types.
    Lint,
    Other,
}

const LINTERS: &[&str] = &[
    "eslint",
    "prettier",
    "stylelint",
    "tsc",
    "vue-tsc",
    "svelte-check",
    "oxlint",
    "oxfmt",
    "xo",
    "standard",
    "markdownlint",
    "markdownlint-cli2",
    "cspell",
    "knip",
    "publint",
    "ls-lint",
    "ruff",
    "flake8",
    "mypy",
    "black",
    "isort",
    "pylint",
    "pyright",
    "gofmt",
    "golangci-lint",
    "shellcheck",
    "lint-staged",
];

/// How much shell is read to find out what one is, in bytes. Scripts can call themselves.
const MOST_STEPS: usize = 256 * 1024;

fn kind_of(script: &str, scripts: &BTreeMap<String, String>, steps: &Cell<usize>) -> Kind {
    // Also bounds how deep this goes.
    let cost = script.len().max(1024);
    if steps.get() < cost {
        return Kind::Other;
    }
    steps.set(steps.get() - cost);
    let named = |name: &str| Some(kind_of(scripts.get(name)?, scripts, steps));
    let kinds = simple_commands(script).into_iter().map(|words| {
        let words: Vec<&str> = program(&words).iter().map(String::as_str).collect();
        match words.as_slice() {
            [] | ["echo" | "exit" | "true" | ":" | "cd" | "(" | ")", ..] => Kind::Nothing,
            ["astro" | "svelte-kit", "sync", ..] => Kind::Nothing,
            ["astro", "check", ..]
            | ["biome", "lint" | "check" | "ci" | "format", ..]
            | ["cargo", "clippy" | "fmt" | "check", ..]
            | ["go", "vet" | "fmt", ..] => Kind::Lint,
            ["npx" | "bunx", rest @ ..] | ["pnpm" | "yarn", "exec" | "dlx", rest @ ..] => {
                kind_of(&rest.join(" "), scripts, steps)
            }
            ["npm" | "pnpm" | "yarn" | "bun", "run", name, ..] | ["node", "--run", name, ..] => {
                named(name).unwrap_or(Kind::Other)
            }
            ["npm" | "pnpm" | "yarn", name, rest @ ..] => named(name)
                .unwrap_or_else(|| kind_of(&format!("{name} {}", rest.join(" ")), scripts, steps)),
            ["run-s" | "run-p" | "npm-run-all", names @ ..] => names
                .iter()
                .filter(|name| !name.starts_with('-'))
                .map(|name| named(name).unwrap_or(Kind::Other))
                .max()
                .unwrap_or(Kind::Nothing),
            [name, ..] if LINTERS.contains(name) => Kind::Lint,
            _ => Kind::Other,
        }
    });
    kinds.max().unwrap_or(Kind::Nothing)
}

fn make_recipe(makefile: &str, target: &str) -> String {
    let lines: Vec<&str> = makefile
        .lines()
        .skip_while(|line| !line.starts_with(&format!("{target}:")))
        .skip(1)
        .take_while(|line| line.starts_with('\t'))
        .map(|line| line.trim_start_matches(['\t', '@', '-']))
        .collect();
    if lines.is_empty() {
        // Only other targets, which are not followed.
        return "make".to_owned();
    }
    lines.join("\n")
}

/// The development servers that were started with `--port` and answered there.
fn takes_port_flag(script: &str) -> bool {
    let mut commands = simple_commands(script);
    commands.retain(|words| !matches!(words.first().map(String::as_str), Some("(" | ")")));
    let [words] = commands.as_slice() else {
        return false;
    };
    let chooses_port = words.iter().any(|word| {
        word == "-p" || word == "--port" || word.starts_with("--port=") || word.contains("PORT")
    });
    let words: Vec<&str> = program(words).iter().map(String::as_str).collect();
    !chooses_port
        && match words.as_slice() {
            ["vite"] | ["vite", "dev" | "serve", ..] | ["next", "dev", ..] => true,
            ["vite", flag, ..] => flag.starts_with('-'),
            _ => false,
        }
}

/// The same folder with its name written the way git writes it. On macOS the accents of a name can
/// be stored in two ways, and a worktree need not have the one that the person's checkout has.
async fn as_git_writes(git: &Git, folder: &Path) -> Option<PathBuf> {
    if folder.to_str()?.is_ascii() {
        return None;
    }
    let mut command = util::command::new_command(&git.binary);
    for setting in SAFE_CONFIG {
        command.arg("-c").arg(setting);
    }
    command.args(["rev-parse", "--show-prefix"]);
    let output = command.current_dir(folder).output().await.ok()?;
    let name = String::from_utf8(output.stdout).ok()?;
    let written = git.repository.join(name.trim_end_matches(['\n', '/']));
    (written.canonicalize().ok()? == folder).then_some(written)
}

/// SHA-256 over every script in the repository that `command` leads to (`FR-PERM-02.AC3`), when it
/// runs in the folder `root`. A new worktree has neither the files that git ignores nor the
/// submodules, so the first do not count and the second count as the commit they are at.
pub async fn fingerprint(root: &Path, command: &str) -> Result<String> {
    let root = root
        .canonicalize()
        .with_context(|| format!("Cannot open {}", root.display()))?;
    let repository = commands::repository_root(&root);
    let git = Git {
        binary: "git".into(),
        repository: repository.to_path_buf(),
    };
    let folder = as_git_writes(&git, &root).await.unwrap_or(root.clone());
    let list = async |options: &[&str]| {
        list_files(&git, repository, &[], options)
            .await
            .inspect_err(|error| log::debug!("{error:#}"))
            .unwrap_or_default()
    };
    let submodules = list(&["--stage"]).await.into_iter().filter_map(|line| {
        let line = line.to_str()?.strip_prefix("160000 ")?;
        let (commit, path) = line.split_once('\t')?;
        Some((PathBuf::from(path), commit.to_owned()))
    });
    let mut scripts = Scripts {
        repository: repository.to_path_buf(),
        submodules: submodules.collect(),
        ignored: list(&["--others", "--ignored", "--directory"])
            .await
            .into_iter()
            .collect(),
        found: BTreeMap::new(),
        followed: BTreeSet::new(),
    };
    scripts.follow(command, &folder, 0);
    let mut hasher = Sha256::new();
    for (name, contents) in &scripts.found {
        // Lengths keep one script's end from reading as the next one's start.
        for part in [name.as_bytes(), contents] {
            hasher.update((part.len() as u64).to_le_bytes());
            hasher.update(part);
        }
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

/// Whether the scripts behind `command` are still the ones the person approved. `directory` is
/// where it is about to run. `false` as well when the fingerprint cannot be worked out.
pub async fn is_still_approved(directory: &Path, command: &ProjectCommand) -> bool {
    fingerprint(directory, &command.command)
        .await
        .inspect_err(|error| log::warn!("Cannot check `{}`: {error:#}", command.command))
        .is_ok_and(|now| now == command.fingerprint)
}

const LIFECYCLE: &[&str] = &[
    "preinstall",
    "install",
    "postinstall",
    "preprepare",
    "prepare",
    "postprepare",
];
const INTERPRETERS: &[&str] = &[
    "sh", "bash", "zsh", "dash", "source", ".", "node", "python", "python3", "ruby", "perl",
    "deno", "bun", "tsx", "ts-node",
];
const SCRIPT_EXTENSIONS: &[&str] = &["sh", "bash", "js", "mjs", "cjs", "ts", "mts", "py", "rb"];
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "source", "."];
/// The ways a script names its own folder, and the top of its repository.
static OWN_FOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(
        r#"\$\(\s*dirname\s+(--\s+)?"?\$\{?(0|BASH_SOURCE(\[0\])?)\}?"?\s*\)|\$\{(0|BASH_SOURCE(\[0\])?)%/\*\}"#,
    )
    .expect("a valid pattern")
});
static TOP_FOLDER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\$\(\s*git\s+rev-parse\s+--show-toplevel\s*\)").expect("a valid pattern")
});
const WORKSPACE_FLAGS: &[&str] = &[
    "-w",
    "-r",
    "-F",
    "--workspace",
    "--workspaces",
    "--filter",
    "--recursive",
    "workspace",
    "workspaces",
];

/// Whether the word is a file that a test runner is given, which holds tests and nothing else. An
/// agent may change those. What an interpreter is given could be any script.
fn is_test_file(words: &[String], index: usize) -> bool {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let runs_tests = match words.as_slice() {
        ["npx" | "bunx", rest @ ..] | ["pnpm" | "yarn", "exec", rest @ ..] => rest,
        words => words,
    };
    let runs_tests = match runs_tests {
        ["node", rest @ ..] => rest.contains(&"--test"),
        ["pytest" | "jest" | "vitest" | "mocha", ..] => true,
        [python, "-m", "pytest" | "unittest", ..] => python.contains("python"),
        [program, ..] => program.ends_with("/pytest"),
        [] => false,
    };
    // These name code that runs before the tests.
    let setup = [
        "--config",
        "-c",
        "--import",
        "--require",
        "-r",
        "--loader",
        "-p",
    ];
    let before = index.checked_sub(1).and_then(|before| words.get(before));
    runs_tests && index > 0 && !before.is_some_and(|word| setup.contains(word))
}

struct Scripts {
    repository: PathBuf,
    /// Where each one is, and its commit.
    submodules: BTreeMap<PathBuf, String>,
    /// Files, and folders of which everything is ignored.
    ignored: BTreeSet<PathBuf>,
    found: BTreeMap<String, Vec<u8>>,
    followed: BTreeSet<(PathBuf, String)>,
}

impl Scripts {
    fn follow(&mut self, text: &str, directory: &Path, depth: usize) {
        if depth > 16
            || !self
                .followed
                .insert((directory.to_path_buf(), text.to_owned()))
        {
            return;
        }
        let mut directory = directory.to_path_buf();
        // Where to go back to when a subshell closes.
        let mut outer = Vec::new();
        let top = self.repository.to_string_lossy().into_owned();
        let text = TOP_FOLDER.replace_all(text, regex::NoExpand(&top));
        for words in simple_commands(&text) {
            match words.first().map(String::as_str) {
                Some("(") => outer.push(directory.clone()),
                Some(")") => directory = outer.pop().unwrap_or(directory),
                _ => {}
            }
            let words = program(&words);
            let Some((first, rest)) = words.split_first() else {
                continue;
            };
            // `concurrently` and `sh -c` take whole commands as one word.
            for word in rest.iter().filter(|word| word.contains(' ')) {
                self.follow(word, &directory, depth + 1);
            }
            match first.as_str() {
                "cd" => {
                    if let Some(target) = rest.iter().find(|word| !word.starts_with('-')) {
                        directory = directory.join(target);
                    }
                    continue;
                }
                "npm" | "pnpm" | "yarn" | "bun" => {
                    self.follow_package(first, rest, &directory, depth)
                }
                "node" if rest.first().is_some_and(|word| word == "--run") => {
                    self.follow_package(
                        "npm",
                        rest.get(1..).unwrap_or_default(),
                        &directory,
                        depth,
                    );
                }
                "run-s" | "run-p" | "npm-run-all" | "turbo" | "nx" | "lerna" => {
                    let everywhere = matches!(first.as_str(), "turbo" | "nx" | "lerna");
                    for name in rest.iter().filter(|word| !word.starts_with('-')) {
                        self.follow_script(name, &directory, everywhere, depth);
                    }
                }
                "concurrently" => {
                    for (manager, name) in rest.iter().filter_map(|word| word.split_once(':')) {
                        if matches!(manager, "npm" | "pnpm" | "yarn" | "bun") {
                            self.follow_script(name, &directory, false, depth);
                        }
                    }
                }
                "make" | "just" => self.follow_recipes(first, rest, &directory, depth),
                "cargo" => {
                    self.add_files_named(&["build.rs", ".cargo/config.toml"]);
                }
                "git" if rest.first().is_some_and(|word| word == "submodule") => {
                    self.add_file(&self.repository.join(".gitmodules"));
                }
                _ if matches!(first.as_str(), "pip" | "poetry" | "uv")
                    || first.ends_with("/pip") =>
                {
                    self.add_files_named(&["setup.py", "build.py", "hatch_build.py"]);
                }
                _ => {}
            }
            let python = first.ends_with("python") || first.ends_with("python3");
            if python && let Some(module) = rest.iter().skip_while(|word| *word != "-m").nth(1) {
                let module = directory.join(module.replace('.', "/"));
                self.add_file(&module.with_extension("py"));
                self.add_file(&module.join("__main__.py"));
            }
            let shell = SHELLS.contains(&first.as_str());
            let interpreted = INTERPRETERS.contains(&first.as_str());
            for (index, word) in words.iter().enumerate() {
                let is_script = Path::new(word)
                    .extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| SCRIPT_EXTENSIONS.contains(&extension));
                // Installed programs are not the repository's scripts.
                let installed = Path::new(word).components().any(|component| {
                    matches!(component, Component::Normal(name) if name == "node_modules" || name == ".venv")
                });
                if installed
                    || is_test_file(&words, index)
                    || !(is_script
                        || (index == 0 && word.contains('/'))
                        || (index > 0 && interpreted))
                {
                    continue;
                }
                let mut path = directory.join(word);
                // Node finds `scripts/run.js` when it is asked for `scripts/run`.
                if first == "node" && !path.exists() {
                    path = ["js", "mjs", "cjs"]
                        .iter()
                        .map(|extension| directory.join(format!("{word}.{extension}")))
                        .find(|path| path.is_file())
                        .unwrap_or(path);
                }
                let Some(text) = self.add_file(&path) else {
                    continue;
                };
                let shebang = text.lines().next().filter(|line| line.starts_with("#!"));
                // What a shell is given, or what starts itself without saying by what, is shell.
                let is_shell = word.ends_with(".sh")
                    || word.ends_with(".bash")
                    || (shell && index > 0)
                    || match shebang {
                        Some(line) => line.split(['/', ' ']).any(|name| SHELLS.contains(&name)),
                        None => index == 0 && !is_script,
                    };
                if is_shell {
                    let folder = path.parent().unwrap_or(&directory).to_string_lossy();
                    let text = OWN_FOLDER.replace_all(&text, regex::NoExpand(&folder));
                    self.follow(&text, &directory, depth + 1);
                }
            }
        }
    }

    fn follow_recipes(&mut self, tool: &str, words: &[String], directory: &Path, depth: usize) {
        let mut directory = directory.to_path_buf();
        let mut file = None;
        let mut words = words.iter();
        while let Some(word) = words.next() {
            match word.as_str() {
                "-f" | "--file" | "--justfile" => file = words.next(),
                flag => {
                    let target = match flag {
                        "-C" | "--directory" => words.next().map(String::as_str),
                        _ => flag.strip_prefix("-C"),
                    };
                    directory = directory.join(target.unwrap_or_default());
                }
            }
        }
        let names = match file {
            Some(file) => vec![file.as_str()],
            None if tool == "make" => vec!["GNUmakefile", "makefile", "Makefile"],
            None => vec!["justfile", "Justfile"],
        };
        for name in names {
            if let Some(text) = self.add_file(&directory.join(name)) {
                let recipes: Vec<&str> = text
                    .lines()
                    .filter(|line| line.starts_with([' ', '\t']))
                    .map(|line| line.trim_start_matches([' ', '\t', '@', '-']))
                    .collect();
                self.follow(&recipes.join("\n"), &directory, depth + 1);
            }
        }
    }

    /// A package manager's own settings can name the program, the shell or the hooks it runs.
    fn follow_settings(&mut self, manager: &str, directory: &Path) {
        let names: &[&str] = match manager {
            "npm" => &[".npmrc"],
            "pnpm" => &[".npmrc", ".pnpmfile.cjs", "pnpm-workspace.yaml"],
            "yarn" => &[".yarnrc.yml", ".yarnrc"],
            _ => &["bunfig.toml", ".npmrc"],
        };
        let repository = self.repository.clone();
        let inside = |folder: &&Path| folder.starts_with(&repository);
        for folder in directory.ancestors().take_while(inside) {
            for name in names {
                let Some(text) = self.add_file(&folder.join(name)) else {
                    continue;
                };
                let separators = |c: char| c.is_whitespace() || "=:\"'[]{},".contains(c);
                for value in text.split(separators).filter(|value| !value.is_empty()) {
                    self.add_file(&folder.join(value));
                }
            }
        }
    }

    fn follow_package(&mut self, manager: &str, words: &[String], directory: &Path, depth: usize) {
        let mut directory = directory.to_path_buf();
        let mut everywhere = false;
        let mut names = Vec::new();
        let mut words = words.iter();
        while let Some(word) = words.next() {
            if matches!(word.as_str(), "--prefix" | "--dir" | "-C" | "--cwd") {
                if let Some(target) = words.next() {
                    directory = directory.join(target);
                }
            } else if WORKSPACE_FLAGS.contains(&word.split('=').next().unwrap_or_default()) {
                everywhere = true;
            } else if word == "--" {
                break;
            } else if !word.starts_with('-') {
                names.push(word.as_str());
            }
        }
        self.follow_settings(manager, &directory);
        let first = names.first().copied();
        let installs = matches!(first, Some("ci" | "install" | "i" | "add"))
            || (first.is_none() && manager == "yarn");
        if installs {
            self.add_files_named(&["binding.gyp"]);
            for name in LIFECYCLE {
                self.follow_script(name, &directory, true, depth);
            }
            return;
        }
        if matches!(first, Some("run" | "run-script")) {
            names.remove(0);
        }
        // With a workspace flag, which word names the script depends on the package manager.
        let count = if everywhere { names.len() } else { 1 };
        for name in names.into_iter().take(count) {
            let name = if name == "t" { "test" } else { name };
            self.follow_script(name, &directory, everywhere, depth);
            // `bun run file.ts` and the like.
            self.add_file(&directory.join(name));
        }
    }

    /// The script of this name and the ones npm runs around it.
    fn follow_script(&mut self, name: &str, directory: &Path, everywhere: bool, depth: usize) {
        let packages = if everywhere {
            self.files_named(&["package.json"])
        } else {
            // The nearest one up is the one the package manager uses.
            directory
                .ancestors()
                .map(|directory| directory.join("package.json"))
                .find(|path| path.is_file() && !self.is_left_out(path))
                .into_iter()
                .collect()
        };
        for package in packages {
            let scripts = package_scripts(&self.repository, &package);
            let folder = package.parent().unwrap_or(directory).to_path_buf();
            // `run-s test:*` and the like name several scripts at once.
            let named = |script: &&String| match name.split_once('*') {
                Some((start, end)) => {
                    script.starts_with(start) && script.ends_with(end.trim_start_matches('*'))
                }
                None => *script == name,
            };
            let around = scripts
                .keys()
                .filter(named)
                .flat_map(|name| [format!("pre{name}"), name.clone(), format!("post{name}")]);
            for name in around {
                if let Some(script) = scripts.get(&name) {
                    let key = format!("{}#{name}", self.relative(&package));
                    self.found.insert(key, script.clone().into_bytes());
                    self.follow(script, &folder, depth + 1);
                }
            }
        }
    }

    fn relative(&self, path: &Path) -> String {
        path.strip_prefix(&self.repository)
            .unwrap_or(path)
            .to_string_lossy()
            .into_owned()
    }

    /// Adds a file of the repository and returns its text. A link that leaves the repository adds
    /// only where it leads, so nothing outside is read.
    fn add_file(&mut self, path: &Path) -> Option<String> {
        if self.is_left_out(path) {
            return None;
        }
        let real = path.canonicalize().ok()?;
        if real.is_dir() {
            return None;
        }
        let name = self.relative(path);
        let Some(contents) = read_contents(&self.repository, path) else {
            self.found
                .insert(name, real.to_string_lossy().into_owned().into_bytes());
            return None;
        };
        let text = String::from_utf8_lossy(&contents).into_owned();
        self.found.insert(name, contents);
        Some(text)
    }

    /// Whether git ignores the path, or it is in a submodule. Then the submodule counts instead.
    fn is_left_out(&mut self, path: &Path) -> bool {
        let path = util::paths::normalize_path(path);
        let Ok(path) = path.strip_prefix(&self.repository) else {
            return false;
        };
        let submodule = path
            .ancestors()
            .find_map(|folder| self.submodules.get_key_value(folder));
        if let Some((folder, commit)) = submodule {
            self.found
                .insert(folder.to_string_lossy().into_owned(), commit.clone().into());
            return true;
        }
        path.ancestors().any(|it| self.ignored.contains(it))
    }

    fn add_files_named(&mut self, names: &[&str]) {
        for file in self.files_named(names) {
            self.add_file(&file);
        }
    }

    /// The paths in the repository that end with one of `names`.
    fn files_named(&mut self, names: &[&str]) -> Vec<PathBuf> {
        let mut found = Vec::new();
        let mut pending = vec![(self.repository.clone(), 0)];
        while let Some((directory, depth)) = pending.pop() {
            for path in names.iter().map(|name| directory.join(name)) {
                if path.is_file() && !self.is_left_out(&path) {
                    found.push(path);
                }
            }
            for entry in std::fs::read_dir(&directory)
                .into_iter()
                .flatten()
                .flatten()
            {
                let heavy = entry
                    .file_name()
                    .to_str()
                    .is_some_and(|name| HEAVY_DIRECTORIES.contains(&name));
                let folder = entry.file_type().is_ok_and(|kind| kind.is_dir());
                if !heavy && depth < 5 && folder && !self.is_left_out(&entry.path()) {
                    pending.push((entry.path(), depth + 1));
                }
            }
        }
        found
    }
}

#[derive(Debug)]
pub enum Prepared {
    Ready(Secrets),
    /// The install command failed (`FR-SETUP-03.AC5`).
    InstallFailed(CommandResult),
    /// A script behind the install command changed since it was approved. The libraries were not
    /// installed.
    InstallChanged,
}

/// Copies the listed ignored files into the worktree and installs the libraries.
pub async fn prepare(
    worktree: &Path,
    project: &Project,
    packages: &Path,
    unreadable: &[PathBuf],
    stop: CancellationToken,
) -> Result<Prepared> {
    let worktree = &worktree
        .canonicalize()
        .context("Cannot open the worktree")?;
    let setup = &project.setup;
    for file in &setup.copied_files {
        commands::copy_file(&project.root, worktree, file)
            .with_context(|| format!("Cannot copy {} into the worktree", file.display()))?;
    }
    let secrets = Secrets::from_files(worktree, &setup.copied_files);
    let Some(install) = &setup.install else {
        return Ok(Prepared::Ready(secrets));
    };
    ensure!(
        setup.approved_at.is_some(),
        "The install command has not been approved"
    );
    let directory = worktree.join(&project.app_dir);
    let confined = |line: &str| {
        let mut command =
            ConfinedCommand::project(line.to_owned(), directory.clone(), packages.to_path_buf());
        command.writable.push(worktree.clone());
        command.unreadable = unreadable.to_vec();
        command
    };
    let head = confined("git rev-parse HEAD");
    let head = commands::run(head, String::new(), stop.clone()).await?;
    ensure!(
        head.exit_code == Some(0),
        "Cannot read the commit of {}: {}",
        worktree.display(),
        head.output_tail
    );
    let commit = head.output_tail.trim().to_owned();

    // Submodules are fetched by a command of their own. It has to write into the repository's git
    // directory, which the libraries' own install scripts must not be able to do.
    let mut submodules = None;
    let mut rest = install.command.as_str();
    if let Some(after) = rest.strip_prefix(SUBMODULE_UPDATE)
        && (after.is_empty() || after.starts_with(" && "))
        && worktree.join(".gitmodules").exists()
    {
        let mut command = confined(SUBMODULE_UPDATE);
        command.directory = worktree.clone();
        let modules = submodules_directory(worktree, &project.root)?;
        command.writable.push(modules);
        command
            .environment
            .extend(submodule_settings(worktree, &project.root)?);
        submodules = Some(command);
        rest = after.strip_prefix(" && ").unwrap_or_default();
    }
    let step = async |mut command: ConfinedCommand| {
        command.reach = Reach::Internet;
        let mut result = commands::run(command, commit.clone(), stop.clone()).await?;
        if result.exit_code == Some(0) {
            return anyhow::Ok(None);
        }
        // The person approved, and can edit, the whole line.
        result.command = install.command.clone();
        result.output_tail = secrets.mask(&result.output_tail);
        Ok(Some(result))
    };
    if let Some(command) = submodules
        && let Some(result) = step(command).await?
    {
        return Ok(Prepared::InstallFailed(result));
    }
    // Asked right before the command that it is about.
    if !is_still_approved(&directory, install).await {
        return Ok(Prepared::InstallChanged);
    }
    if !rest.is_empty() {
        if let Some(result) = step(confined(rest)).await? {
            return Ok(Prepared::InstallFailed(result));
        }
    }
    Ok(Prepared::Ready(secrets))
}

/// The git directory that all worktrees of the repository share.
fn common_git_directory(root: &Path) -> Result<PathBuf> {
    let dot_git = root.join(".git");
    let directory = if dot_git.is_dir() {
        dot_git
    } else {
        let private = root.join(git_file_target(root)?);
        let common = std::fs::read_to_string(private.join("commondir"))?;
        private.join(common.trim())
    };
    directory
        .canonicalize()
        .with_context(|| format!("Cannot open the git directory of {}", root.display()))
}

fn git_file_target(directory: &Path) -> Result<PathBuf> {
    let contents = commands::read_file(directory, Path::new(".git"))?;
    let contents = String::from_utf8(contents)?;
    let target = contents
        .strip_prefix("gitdir:")
        .with_context(|| format!("{}/.git names no git directory", directory.display()))?;
    Ok(PathBuf::from(target.trim()))
}

/// Where this worktree keeps its submodules. The `.git` file in the worktree is only believed when
/// it points into the project's own repository.
fn submodules_directory(worktree: &Path, root: &Path) -> Result<PathBuf> {
    let private = worktree.join(git_file_target(worktree)?).canonicalize()?;
    ensure!(
        private.parent() == Some(common_git_directory(root)?.join("worktrees").as_path()),
        "{} is not a worktree of {}",
        worktree.display(),
        root.display()
    );
    let modules = private.join("modules");
    std::fs::create_dir_all(&modules)?;
    Ok(modules)
}

/// Each `[section "name"] key = value` of a git configuration file.
fn git_settings(text: &str, section: &str) -> Vec<(String, String, String)> {
    let mut name = None;
    let mut settings = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            name = line
                .strip_prefix(&format!("[{section} \""))
                .and_then(|line| line.strip_suffix("\"]"));
        } else if let (Some(name), Some((key, value))) = (name, line.split_once('=')) {
            settings.push((
                name.to_owned(),
                key.trim().to_owned(),
                value.trim().trim_matches('"').to_owned(),
            ));
        }
    }
    settings
}

/// What `git submodule init` would write into the repository's configuration, which is read-only
/// in the sandbox, handed to git as environment variables instead.
fn submodule_settings(worktree: &Path, root: &Path) -> Result<BTreeMap<String, String>> {
    let modules = commands::read_file(worktree, Path::new(".gitmodules"))?;
    let config = std::fs::read_to_string(common_git_directory(root)?.join("config"))?;
    let configured: BTreeSet<String> = git_settings(&config, "submodule")
        .into_iter()
        .filter(|(_, key, _)| key == "url")
        .map(|(name, _, _)| name)
        .collect();
    let origin = git_settings(&config, "remote")
        .into_iter()
        .find(|(name, key, _)| name == "origin" && key == "url")
        .map_or_else(|| root.to_string_lossy().into_owned(), |(_, _, url)| url);

    let mut settings = Vec::new();
    for (name, key, url) in git_settings(&String::from_utf8_lossy(&modules), "submodule") {
        if key != "url" {
            continue;
        }
        settings.push((format!("submodule.{name}.active"), "true".to_owned()));
        if !configured.contains(&name) {
            settings.push((format!("submodule.{name}.url"), absolute_url(&url, &origin)));
        }
    }
    let mut environment =
        BTreeMap::from([("GIT_CONFIG_COUNT".to_owned(), settings.len().to_string())]);
    for (index, (key, value)) in settings.into_iter().enumerate() {
        environment.insert(format!("GIT_CONFIG_KEY_{index}"), key);
        environment.insert(format!("GIT_CONFIG_VALUE_{index}"), value);
    }
    Ok(environment)
}

/// A submodule address that starts with `./` or `../` is relative to where the repository came
/// from.
fn absolute_url(url: &str, origin: &str) -> String {
    static RELATIVE: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^\.\.?/").expect("a valid pattern"));
    if !RELATIVE.is_match(url) {
        return url.to_owned();
    }
    let mut base = origin.trim_end_matches('/');
    let mut rest = url;
    loop {
        if let Some(after) = rest.strip_prefix("./") {
            rest = after;
        } else if let Some(after) = rest.strip_prefix("../") {
            rest = after;
            base = base.rfind(['/', ':']).map_or(base, |end| {
                // The colon of `git@host:repository` stays.
                base.get(..end + usize::from(base.as_bytes().get(end) == Some(&b':')))
                    .unwrap_or(base)
            });
        } else {
            break;
        }
    }
    let separator = if base.ends_with(':') { "" } else { "/" };
    format!("{base}{separator}{rest}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr_setup_02_ac1_a_first_commit_is_listed_without_touching_the_folder() {
        let folder = tempfile::tempdir().expect("folder");
        for (path, contents) in [
            (".gitignore", "*.log\n"),
            ("app.js", ""),
            ("debug.log", ""),
            (".env", ""),
            ("node_modules/library/index.js", ""),
        ] {
            let path = folder.path().join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
            std::fs::write(path, contents).expect("file");
        }
        let git = Git {
            binary: "git".into(),
            repository: folder.path().to_path_buf(),
        };
        let mut files =
            futures::executor::block_on(list_files_without_repository(&git, folder.path()))
                .expect("files");
        files.retain(|file| !looks_secret(file));
        files.sort();
        assert_eq!(files, [".gitignore", "app.js"].map(PathBuf::from));
        assert!(!folder.path().join(".git").exists());
    }

    #[test]
    fn fr_setup_02_ac1_keys_are_told_by_name_and_found_in_ignored_folders() {
        for name in [
            "id_ed25519",
            "service_account.json",
            "secrets.yml",
            "terraform.tfvars",
            ".env-production",
        ] {
            assert!(looks_secret(Path::new(name)), "{name}");
        }
        let folder = tempfile::tempdir().expect("folder");
        for path in ["keys/deep/prod.env", "node_modules/library/.env"] {
            let path = folder.path().join(path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("directory");
            std::fs::write(path, "").expect("file");
        }
        let ignored = [PathBuf::from("keys/"), PathBuf::from("node_modules/")];
        assert_eq!(
            files_in(folder.path(), ignored.into()),
            ["keys/deep/prod.env", "node_modules/"].map(PathBuf::from)
        );
    }
}
