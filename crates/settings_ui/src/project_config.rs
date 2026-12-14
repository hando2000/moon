use super::*;
use gpui::AsyncWindowContext;
use std::borrow::Cow;

// Index membership is not proof that a path is absent: a config can be excluded
// or the worktree watcher can be behind the file system.
pub(super) async fn inspect(
    tree: &Entity<Worktree>,
    path: &RelPath,
    cx: &mut AsyncApp,
) -> Result<Option<fs::MTime>> {
    let local = tree.read_with(cx, |tree, _| tree.as_local().map(|tree| tree.fs().clone()));
    let mut modified = None;
    for component in path.ancestors().rev().skip(1) {
        if let Some(fs) = &local {
            let absolute = tree.read_with(cx, |tree, _| tree.absolutize(component));
            let Some(metadata) = fs.metadata(&absolute).await? else {
                return Ok(None);
            };
            anyhow::ensure!(
                !metadata.is_symlink,
                "Cannot edit configuration through a symbolic link: {component}"
            );
            if component == path {
                anyhow::ensure!(
                    !metadata.is_dir && !metadata.is_fifo,
                    "Expected a configuration file at {path}"
                );
                modified = Some(metadata.mtime);
            }
        } else {
            modified = tree.read_with(cx, |tree, _| {
                let Some(entry) = tree.entry_for_path(component) else {
                    return Ok(None);
                };
                anyhow::ensure!(
                    entry.canonical_path.is_none(),
                    "Cannot edit configuration through a symbolic link: {component}"
                );
                anyhow::Ok(entry.mtime)
            })?;
        }
    }
    Ok(modified)
}

pub(super) async fn legacy_contents(
    project: &Entity<Project>,
    tree: &Entity<Worktree>,
    path: Arc<RelPath>,
    cx: &mut AsyncApp,
) -> Result<Option<String>> {
    if inspect(tree, &path, cx).await?.is_none() {
        return Ok(None);
    }
    if let Some((fs, absolute)) = tree.read_with(cx, |tree, _| {
        tree.as_local()
            .map(|local| (local.fs().clone(), tree.absolutize(&path)))
    }) {
        return fs.load(&absolute).await.map(Some);
    }
    let worktree_id = tree.read_with(cx, |tree, _| tree.id());
    let buffer = project
        .update(cx, |project, cx| {
            project.open_buffer(ProjectPath { worktree_id, path }, cx)
        })
        .await?;
    buffer.read_with(cx, |buffer, _| {
        anyhow::ensure!(
            !buffer.is_dirty(),
            "Save the legacy configuration before copying it."
        );
        Ok(Some(buffer.text()))
    })
}

pub async fn open_project_config(
    workspace: WeakEntity<Workspace>,
    tree: Entity<Worktree>,
    path: Arc<RelPath>,
    legacy: Arc<RelPath>,
    template: Cow<'static, str>,
    cx: &mut AsyncWindowContext,
) -> Result<Entity<Editor>> {
    let project = workspace.read_with(cx, |workspace, _| workspace.project().clone())?;
    let worktree_id = tree.read_with(cx, |tree, _| tree.id());
    let seed = if inspect(&tree, &path, cx).await?.is_none() {
        let contents = legacy_contents(&project, &tree, legacy, cx).await?;
        Some(contents.map(Cow::Owned).unwrap_or(template))
    } else {
        None
    };
    let editor = workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_path((worktree_id, path), None, true, window, cx)
        })?
        .await?
        .downcast::<Editor>()
        .context("Expected a configuration editor")?;

    // Seed only a new editor. Opening a file must never truncate an existing
    // config or create an empty override that masks the legacy settings.
    if let Some(seed) = seed
        && let Some(buffer) =
            editor.read_with(cx, |editor, cx| editor.buffer().read(cx).as_singleton())
    {
        buffer.update(cx, |buffer, cx| {
            if buffer.is_empty()
                && !buffer.has_unsaved_edits()
                && buffer
                    .file()
                    .is_some_and(|file| file.disk_state() == DiskState::New)
            {
                buffer.edit([(0..0, seed)], None, cx);
            }
        });
    }
    Ok(editor)
}
