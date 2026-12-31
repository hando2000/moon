//! Runs the repository's commit hooks confined. A hook is often a file of the project, so an agent
//! may have written it.

use std::path::{Path, PathBuf};

use agent_sandbox::{Network, SandboxLimits, SandboxPolicy, Surroundings};
use agent_spi::{CancellationToken, SandboxCommand};
use anyhow::{Context as _, Result, bail};
use util::paths::PathExt as _;

use super::{
    Git, nested,
    process::{Place, items, real_path},
};

const OUTPUT_LINES: usize = 200;
const HOOKS: [&str; 2] = ["pre-commit", "commit-msg"];

pub(super) enum Verdict {
    NoHooks,
    Passed { message: String },
    Refused { output_tail: String },
}

impl Git {
    pub(super) async fn run_commit_hooks(&self, place: &Place, message: &str) -> Result<Verdict> {
        let folder = self.hooks_folder(place).await?;
        let hooks: Vec<_> = HOOKS
            .into_iter()
            .filter(|hook| is_executable(&folder.join(hook)))
            .collect();
        if hooks.is_empty() {
            return Ok(Verdict::NoHooks);
        }
        let scratch = tempfile::Builder::new().prefix("moon-hooks-").tempdir()?;
        let scratch_path = scratch.path().canonicalize()?;
        self.copy_repository(place, &scratch_path).await?;
        let message_file = scratch_path.join("COMMIT_EDITMSG");
        std::fs::write(&message_file, format!("{}\n", message.trim_end()))?;

        // lint-staged forgets `GIT_DIR` and follows this file instead.
        write_link(place, &scratch_path)?;
        let refused = self.run_hooks(place, &scratch_path, &folder, hooks).await;
        repair_link(place)?;
        if let Some(output_tail) = refused? {
            return Ok(Verdict::Refused { output_tail });
        }
        let message = nested::read_small(&message_file)
            .context("A commit hook replaced the commit message with something else")?;
        Ok(Verdict::Passed { message })
    }

    /// What the first hook that failed said.
    async fn run_hooks(
        &self,
        place: &Place,
        scratch: &Path,
        folder: &Path,
        hooks: Vec<&str>,
    ) -> Result<Option<String>> {
        let common_dir = self.common_dir()?;
        let policy = SandboxPolicy {
            writable: vec![place.work_tree.clone(), scratch.to_path_buf()],
            read_only_within_writable: vec![place.work_tree.join(".git")],
            unreadable: Surroundings::current()?.unreadable(),
            readable: vec![common_dir, folder.to_path_buf()],
            cargo_target: None,
            network: Network::Off,
        };
        for hook in hooks {
            let command = SandboxCommand {
                program: "/usr/bin/env".into(),
                arguments: self.hook_arguments(place, scratch, folder, hook)?,
                working_directory: place.work_tree.clone(),
            };
            let output = agent_sandbox::run(
                command,
                &policy,
                &CancellationToken::new(),
                SandboxLimits::default(),
            )
            .await
            .with_context(|| format!("Cannot run the {hook} hook"))?;
            if output.exit_code != Some(0) {
                let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
                text.push_str(&String::from_utf8_lossy(&output.stderr));
                let lines: Vec<_> = text.lines().collect();
                let tail = lines
                    .get(lines.len().saturating_sub(OUTPUT_LINES)..)
                    .unwrap_or_default();
                return Ok(Some(format!(
                    "The {hook} hook failed.\n{}",
                    tail.join("\n")
                )));
            }
        }
        Ok(None)
    }

    /// A repository for hooks to work in. Tools such as lint-staged stage files and make a stash,
    /// and with the real one they could also move the base branch or change what git runs next.
    async fn copy_repository(&self, place: &Place, scratch: &Path) -> Result<()> {
        let common_dir = self.common_dir()?;
        std::fs::create_dir_all(scratch.join("objects/info"))?;
        std::fs::create_dir_all(scratch.join("refs"))?;
        let mut alternates = common_dir.join("objects").into_os_string();
        alternates.push("\n");
        std::fs::write(
            scratch.join("objects/info/alternates"),
            alternates.as_encoded_bytes(),
        )?;
        for (from, name) in [
            (&common_dir, "config"),
            (&place.git_dir, "HEAD"),
            (&place.git_dir, "index"),
            (&place.git_dir, "MERGE_HEAD"),
        ] {
            match std::fs::copy(from.join(name), scratch.join(name)) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    return Err(error).with_context(|| format!("Cannot copy {name} for the hooks"));
                }
                _ => {}
            }
        }
        let references = self
            .command("for-each-ref")?
            .args(["--format=%(objectname) %(refname)"])
            .run()
            .await?;
        std::fs::write(scratch.join("packed-refs"), references)?;
        Ok(())
    }

    fn hook_arguments(
        &self,
        place: &Place,
        scratch: &Path,
        folder: &Path,
        hook: &str,
    ) -> Result<Vec<String>> {
        let text = |path: &Path| {
            path.to_str()
                .map(str::to_string)
                .with_context(|| format!("{} is not valid Unicode", path.display()))
        };
        let mut arguments = vec![
            format!("GIT_DIR={}", text(scratch)?),
            format!("GIT_INDEX_FILE={}", text(&scratch.join("index"))?),
            format!("GIT_WORK_TREE={}", text(&place.work_tree)?),
            text(&self.binary)?,
            "-c".into(),
            format!("core.hooksPath={}", text(folder)?),
            "hook".into(),
            "run".into(),
            hook.into(),
        ];
        if hook == "commit-msg" {
            arguments.extend(["--".into(), text(&scratch.join("COMMIT_EDITMSG"))?]);
        }
        Ok(arguments)
    }

    /// `SAFE_CONFIG` hides the person's own setting from our commands, so it is asked for with
    /// `--show-scope` and the command line is left out.
    async fn hooks_folder(&self, place: &Place) -> Result<PathBuf> {
        let settings = self
            .command_in(
                place,
                "config --show-scope --type=path -z --get-all core.hooksPath",
            )
            .run()
            .await?;
        let entries: Vec<_> = items(&settings).collect();
        let chosen = entries.chunks_exact(2).rev().find_map(|entry| match entry {
            [scope, path] if *scope != b"command" => Some(*path),
            _ => None,
        });
        let folder = match chosen {
            Some(path) => place.work_tree.join(PathBuf::try_from_bytes(path)?),
            None => self.common_dir()?.join("hooks"),
        };
        Ok(real_path(&folder))
    }
}

pub(super) fn is_executable(hook: &Path) -> bool {
    let Ok(metadata) = std::fs::metadata(hook) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        metadata.is_file() && metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    metadata.is_file()
}

/// Tools that run confined still read the `.git` file, and an agent may have changed it.
pub(super) fn repair_link(place: &Place) -> Result<()> {
    write_link(place, &place.git_dir)
}

fn write_link(place: &Place, target: &Path) -> Result<()> {
    if !place.git_dir.join("commondir").exists() {
        // Not a linked worktree: here `.git` is the person's repository itself.
        return Ok(());
    }
    let link = place.work_tree.join(".git");
    let wanted = format!("gitdir: {}\n", target.display());
    if nested::read_small(&link).is_some_and(|text| text == wanted) {
        return Ok(());
    }
    match std::fs::symlink_metadata(&link) {
        // It may hold commits that are nowhere else.
        Ok(metadata) if metadata.is_dir() => {
            bail!("{} is a repository of its own", place.work_tree.display())
        }
        Ok(_) => std::fs::remove_file(&link)?,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    let mut file = std::fs::File::options()
        .write(true)
        .create_new(true)
        .open(&link)?;
    std::io::Write::write_all(&mut file, wanted.as_bytes())?;
    Ok(())
}
