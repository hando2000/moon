use std::path::{Component, Path, PathBuf};

use anyhow::{Context as _, Result, ensure};
use gpui::{AsyncApp, Entity};
use language::Buffer;
use project::{Project, ProjectPath};

pub const MAX_PROJECT_FILE_BYTES: u64 = 4 * 1024 * 1024;

/// A file an agent named, checked to be inside the project once symlinks are followed.
#[derive(Clone, Debug)]
pub struct ProjectFile {
    pub project_path: ProjectPath,
    pub absolute_path: PathBuf,
}

fn is_git_metadata(path: &Path) -> bool {
    path.components().any(|component| {
        // The default macOS filesystem opens `.GIT` as `.git`.
        matches!(component, Component::Normal(name) if name.eq_ignore_ascii_case(".git"))
    })
}

impl ProjectFile {
    /// Resolves `relative` below `root`. The file does not have to exist.
    pub async fn resolve(
        project: &Entity<Project>,
        root: &Path,
        relative: &str,
        cx: &mut AsyncApp,
    ) -> Result<Self> {
        let relative = Path::new(relative);
        ensure!(
            !relative.as_os_str().is_empty()
                && relative
                    .components()
                    .all(|component| matches!(component, Component::Normal(_))),
            "expected a worktree-relative file path"
        );
        ensure!(
            !is_git_metadata(relative),
            "files in .git are not available to this tool"
        );
        let absolute_path = root.join(relative);
        let (project_path, filesystem, is_external) = project.read_with(cx, |project, cx| {
            let project_path = project
                .find_project_path(&absolute_path, cx)
                .context("file is outside the project")?;
            let is_external = project_path
                .path
                .ancestors()
                .filter_map(|path| {
                    project.entry_for_path(
                        &ProjectPath {
                            worktree_id: project_path.worktree_id,
                            path: path.into(),
                        },
                        cx,
                    )
                })
                .any(|entry| entry.is_external);
            anyhow::Ok((
                project_path,
                project.is_local().then(|| project.fs().clone()),
                is_external,
            ))
        })?;
        ensure!(!is_external, "file is outside the project");
        if let Some(filesystem) = filesystem {
            let root = filesystem
                .canonicalize(root)
                .await
                .context("the project folder is not available")?;
            // A file that does not exist yet is as safe as the closest folder that does.
            for ancestor in absolute_path.ancestors() {
                let Ok(resolved) = filesystem.canonicalize(ancestor).await else {
                    ensure!(
                        filesystem.read_link(ancestor).await.is_err(),
                        "the path goes through a broken symlink"
                    );
                    continue;
                };
                let inside = resolved
                    .strip_prefix(&root)
                    .ok()
                    .context("file is outside the project")?;
                ensure!(
                    !is_git_metadata(inside),
                    "files in .git are not available to this tool"
                );
                break;
            }
        }
        Ok(Self {
            project_path,
            absolute_path,
        })
    }

    pub fn open_buffer(&self, project: &Entity<Project>, cx: &AsyncApp) -> Option<Entity<Buffer>> {
        project.read_with(cx, |project, cx| {
            project.get_open_buffer(&self.project_path, cx)
        })
    }

    /// Opens the file's buffer with unsaved edits kept, and otherwise with what is on disk now:
    /// a command may have rewritten the file before the watcher noticed.
    pub async fn open(
        &self,
        project: &Entity<Project>,
        cx: &mut AsyncApp,
    ) -> Result<Entity<Buffer>> {
        let filesystem = project.read_with(cx, |project, _| {
            project.is_local().then(|| project.fs().clone())
        });
        let metadata = match filesystem {
            Some(filesystem) => filesystem.metadata(&self.absolute_path).await?,
            None => None,
        };
        let is_open = self.open_buffer(project, cx).is_some();
        if let Some(metadata) = &metadata {
            ensure!(!metadata.is_dir, "the path is a folder");
            ensure!(!metadata.is_fifo, "the path is not a regular file");
            ensure!(
                metadata.len <= MAX_PROJECT_FILE_BYTES,
                "the file is larger than 4 MiB"
            );
        } else if !is_open {
            let exists = project.read_with(cx, |project, cx| {
                !project.is_local() && project.entry_for_path(&self.project_path, cx).is_some()
            });
            ensure!(exists, "the file does not exist");
        }
        let buffer = project
            .update(cx, |project, cx| {
                project.open_buffer(self.project_path.clone(), cx)
            })
            .await?;
        let is_stale = buffer.read_with(cx, |buffer, _| {
            !buffer.is_dirty()
                && metadata.as_ref().is_some_and(|metadata| {
                    buffer
                        .file()
                        .and_then(|file| file.disk_state().mtime())
                        .is_some_and(|mtime| mtime != metadata.mtime)
                })
        });
        if is_stale {
            project
                .update(cx, |project, cx| {
                    project.reload_buffers([buffer.clone()].into_iter().collect(), false, cx)
                })
                .await?;
        }
        Ok(buffer)
    }
}
