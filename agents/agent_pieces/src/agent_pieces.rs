//! The pieces Moon ships: small additions to tool results that settings switch per model. Each
//! one implements [`agent_spi::ResultTransform`] and is off until a measurement supports it.

mod cargo_command;
mod enclosing_symbols;
mod failure_packet;
mod native_agent_settings;
mod read_symbol;
mod reject_notes;

use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use agent_spi::{
    AgentProfileId, AgentTool, PieceRegistry, PieceStage, RegisteredPiece, ResultTransform,
};
use agent_symbols::{SymbolResolver, SymbolSession};
use anyhow::Result;
use gpui::{App, AppContext as _, Entity, SharedString, Task};
use moon_kernel::{
    KernelError, Plugin, PluginContext, PluginId, PluginManifest, PluginRegistry, SharedServiceKey,
};
use project::Project;
use reject_notes::NoteSource;

pub use cargo_command::{CargoCommand, cargo_failed};
pub use enclosing_symbols::ENCLOSING_SYMBOLS;
pub use failure_packet::{FAILURE_PACKET, MAX_PACKET_TOKENS};
pub use native_agent_settings::{
    DEFAULT_MAX_FAILED_CHECKS, DEFAULT_MAX_STEPS, DEFAULT_NATIVE_MODEL, NativeAgentHarnessContent,
    NativeAgentProvider, NativeAgentSettingsContent, NativeAgentToolLoop, PieceChoices,
    piece_choice, project_choices,
};
pub use read_symbol::READ_SYMBOL;
pub use reject_notes::REJECT_NOTES;

/// The id the native agent registers itself under.
pub const NATIVE_AGENT_PROFILE_ID: AgentProfileId = AgentProfileId::new_static("dsh-native");

pub const PIECE_REGISTRY_SERVICE: SharedServiceKey<PieceRegistry> =
    SharedServiceKey::new("moon.agent.pieces");

const AGENT_PIECES_PLUGIN_ID: PluginId = PluginId::new_static("moon.agent.pieces");

struct AgentPiecesPlugin;

impl Plugin for AgentPiecesPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest::new(
            AGENT_PIECES_PLUGIN_ID,
            SharedString::new_static("Agent harness"),
        )
        .provides_shared(&PIECE_REGISTRY_SERVICE)
    }

    fn activate(&self, context: &mut PluginContext<'_>, _: &mut App) -> Result<()> {
        context.provide_shared(&PIECE_REGISTRY_SERVICE, Arc::new(builtin_registry()))?;
        Ok(())
    }
}

fn builtin_registry() -> PieceRegistry {
    let registry = PieceRegistry::default();
    for (id, title, description) in [
        (
            ENCLOSING_SYMBOLS,
            "Enclosing symbols",
            "Says which function or type each search match is in.",
        ),
        (
            READ_SYMBOL,
            "Read by symbol",
            "Lets the agent read one function or type by name.",
        ),
        (
            FAILURE_PACKET,
            "Failure context",
            "Adds the function around each error when a cargo command fails.",
        ),
        (
            REJECT_NOTES,
            "Your reject notes",
            "Adds why you rejected earlier changes when the agent reads that function by name.",
        ),
    ] {
        if let Some(transform) = builtin(id, None) {
            registry.insert(RegisteredPiece {
                title,
                description,
                stage: PieceStage::Trying,
                transform,
            });
        }
    }
    registry
}

fn builtin(id: &str, resolver: Option<SymbolResolver>) -> Option<Arc<dyn ResultTransform>> {
    match id {
        ENCLOSING_SYMBOLS => Some(Arc::new(enclosing_symbols::EnclosingSymbols { resolver })),
        READ_SYMBOL => Some(Arc::new(read_symbol::ReadSymbolSwitch)),
        FAILURE_PACKET => Some(Arc::new(failure_packet::FailurePacket { resolver })),
        REJECT_NOTES => Some(Arc::new(reject_notes::RejectNotes { source: None })),
        _ => None,
    }
}

/// Starts the registry of pieces.
pub fn init(cx: &mut App) -> Result<()> {
    let kernel = moon_kernel::init(cx);
    if kernel.is_active(&AGENT_PIECES_PLUGIN_ID) {
        return Ok(());
    }
    match kernel.register(AgentPiecesPlugin) {
        Ok(()) | Err(KernelError::DuplicatePlugin { .. }) => {}
        Err(error) => return Err(error.into()),
    }
    kernel.activate_plugin(&AGENT_PIECES_PLUGIN_ID, cx)?;
    Ok(())
}

/// Every piece Moon knows, or none before [`init`].
pub fn registered_pieces(cx: &App) -> Vec<RegisteredPiece> {
    PluginRegistry::try_global(cx)
        .and_then(|kernel| kernel.try_shared(&PIECE_REGISTRY_SERVICE))
        .map(|registry| registry.pieces())
        .unwrap_or_default()
}

/// The pieces that are on for one turn, bound to its project.
#[derive(Default)]
pub struct TurnPieces {
    pub pieces: Vec<Arc<dyn ResultTransform>>,
    /// Tools that exist only while their piece is on.
    pub tools: Vec<Arc<dyn AgentTool>>,
    /// Answers the pieces' symbol lookups, so it must outlive the turn.
    _symbols: Option<SymbolSession>,
}

impl TurnPieces {
    /// `model` is the chat's own choice, if it made one. The project's settings are read off the
    /// main thread.
    pub fn for_turn(
        project: &Entity<Project>,
        working_directory: &Path,
        model: Option<&str>,
        cx: &mut App,
    ) -> Task<Self> {
        let Some(registry) = PluginRegistry::try_global(cx)
            .and_then(|kernel| kernel.try_shared(&PIECE_REGISTRY_SERVICE))
        else {
            return Task::ready(Self::default());
        };
        let content = NativeAgentSettingsContent::get(cx)
            .cloned()
            .unwrap_or_default();
        let model = model.map_or_else(
            || content.model_or_default(|name| std::env::var(name).ok()),
            str::to_string,
        );
        let user = content
            .harness
            .and_then(|harness| harness.pieces)
            .unwrap_or_default();
        // A project can only turn pieces off, so without these there is nothing to read.
        let wanted =
            registry.enabled(|piece| native_agent_settings::piece_choice(&user, &model, piece));
        if wanted.is_empty() {
            return Task::ready(Self::default());
        }
        let roots = project_roots(project, working_directory, cx);
        let project = project.clone();
        cx.spawn(async move |cx| {
            let choices: Vec<PieceChoices> = cx
                .background_spawn({
                    let roots = roots.clone();
                    async move {
                        roots
                            .iter()
                            .map(|root| native_agent_settings::project_choices(root))
                            .collect()
                    }
                })
                .await;
            let enabled = registry.enabled(|piece| {
                native_agent_settings::resolve_choice(&user, &choices, &model, piece)
            });
            cx.update(|cx| Self::bind(enabled, &project, roots, cx))
        })
    }

    fn bind(
        enabled: Vec<Arc<dyn ResultTransform>>,
        project: &Entity<Project>,
        roots: Vec<PathBuf>,
        cx: &mut App,
    ) -> Self {
        if enabled.is_empty() {
            return Self::default();
        }
        let symbols = SymbolSession::new(project, cx);
        let resolver = symbols.resolver();
        let tools = enabled
            .iter()
            .any(|piece| &*piece.id().0 == READ_SYMBOL)
            .then(|| {
                Arc::new(read_symbol::ReadSymbolTool {
                    resolver: resolver.clone(),
                }) as Arc<dyn AgentTool>
            })
            .into_iter()
            .collect();
        let pieces = enabled
            .into_iter()
            .map(|piece| match &*piece.id().0 {
                REJECT_NOTES => Arc::new(reject_notes::RejectNotes {
                    source: NoteSource::new(roots.clone(), cx),
                }) as Arc<dyn ResultTransform>,
                id => builtin(id, Some(resolver.clone())).unwrap_or(piece),
            })
            .collect();
        Self {
            pieces,
            tools,
            _symbols: Some(symbols),
        }
    }
}

/// The folders whose settings apply to a chat in `working_directory`. A remote project's files are
/// not on this machine.
fn project_roots(project: &Entity<Project>, working_directory: &Path, cx: &App) -> Vec<PathBuf> {
    let project = project.read(cx);
    if !project.is_local() {
        return Vec::new();
    }
    let mut roots = vec![working_directory.to_path_buf()];
    for worktree in project.visible_worktrees(cx) {
        let root = worktree.read(cx).abs_path();
        if working_directory.starts_with(&root) && *root != *working_directory {
            roots.push(root.to_path_buf());
        }
    }
    roots
}

#[cfg(test)]
mod tests;
