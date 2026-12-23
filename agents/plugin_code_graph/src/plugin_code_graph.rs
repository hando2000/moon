//! Shows a person what is related to one symbol: its code, their own notes and its history. It
//! is for people only; agents have no tool for it.

mod graph;
mod graph_render;
mod graph_view;
mod relations;
mod symbols_status;

use anyhow::Result;
use gpui::{App, AppContext as _};
use moon_kernel::{KernelError, Plugin, PluginContext, PluginId, PluginManifest};
use workspace::Workspace;
use workspace_spi::StatusSide;

pub use graph_view::CodeGraph;
pub use symbols_status::{SymbolsPopover, SymbolsStatus};

gpui::actions!(
    code_graph,
    [
        /// Moves to the field that finds a symbol by name.
        FindSymbol,
        /// Shows relations that are one step further away.
        IncreaseDepth,
        /// Hides the relations that are furthest away.
        DecreaseDepth,
    ]
);

const CODE_GRAPH_PLUGIN_ID: PluginId = PluginId::new_static("moon.agent.code_graph");
/// Left of the cursor position.
const SYMBOLS_STATUS_PRIORITY: i32 = 25;

struct CodeGraphPlugin;

impl Plugin for CodeGraphPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest::new(CODE_GRAPH_PLUGIN_ID, "Code Graph".into())
    }

    fn activate(&self, context: &mut PluginContext<'_>, cx: &mut App) -> Result<()> {
        let workspaces = cx.observe_new::<Workspace>(|workspace, _, _| {
            graph_view::register(workspace);
        });
        context.effects().retain_subscription(workspaces);
        workspace_spi::register_status_item(
            context.effects(),
            cx,
            SYMBOLS_STATUS_PRIORITY,
            StatusSide::Right,
            |workspace, _, cx| {
                let project = workspace.project().clone();
                cx.new(|cx| SymbolsStatus::new(project, cx))
            },
        );
        Ok(())
    }
}

pub fn init(cx: &mut App) -> Result<()> {
    let kernel = moon_kernel::init(cx);
    if kernel.is_active(&CODE_GRAPH_PLUGIN_ID) {
        return Ok(());
    }
    match kernel.register(CodeGraphPlugin) {
        Ok(()) | Err(KernelError::DuplicatePlugin { .. }) => {}
        Err(error) => return Err(error.into()),
    }
    kernel.activate_plugin(&CODE_GRAPH_PLUGIN_ID, cx)?;
    Ok(())
}

#[cfg(test)]
mod tests;
