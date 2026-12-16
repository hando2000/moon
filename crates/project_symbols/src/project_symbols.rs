use editor::{Bias, Editor, SelectionEffects, scroll::Autoscroll, styled_runs_for_code_label};
use fuzzy::{StringMatch, StringMatchCandidate};
use gpui::{
    App, Context, DismissEvent, Entity, HighlightStyle, ParentElement, StyledText, Task, TaskExt,
    TextStyle, WeakEntity, Window, relative,
};
use ordered_float::OrderedFloat;
use picker::{Picker, PickerDelegate, PreviewUpdate};
use project::{Project, Symbol, lsp_store::SymbolLocation};
use settings::Settings;
use std::{
    cell::{Cell, RefCell},
    cmp::Reverse,
    collections::HashMap,
    rc::Rc,
    sync::{
        Arc,
        atomic::AtomicBool,
    },
};
use theme::ActiveTheme;
use theme_settings::ThemeSettings;
use util::ResultExt;
use workspace::{
    Workspace,
    ui::{LabelLike, ListItem, ListItemSpacing, prelude::*},
};

pub fn init(cx: &mut App) {
    workspace_spi::activate_contributions(
        "moon.project_symbols.moon_bar",
        |effects, cx| {
            workspace_spi::register_moon_bar_provider(
                effects,
                cx,
                Rc::new(WorkspaceSymbolsProvider::default()),
            );
        },
        cx,
    );
    cx.observe_new(
        |workspace: &mut Workspace, _window, _: &mut Context<Workspace>| {
            workspace.register_action(
                |workspace, _: &workspace::ToggleProjectSymbols, window, cx| {
                    let project = workspace.project().clone();
                    let handle = cx.entity().downgrade();
                    workspace.toggle_modal(window, cx, move |window, cx| {
                        let delegate = ProjectSymbolsDelegate::new(handle, project.clone());
                        let preview = picker_preview::editor_preview(project, window, cx);
                        Picker::uniform_list_with_preview(delegate, preview, window, cx)
                    })
                },
            );
        },
    )
    .detach();
}

pub type ProjectSymbols = Entity<Picker<ProjectSymbolsDelegate>>;

pub struct ProjectSymbolsDelegate {
    workspace: WeakEntity<Workspace>,
    project: Entity<Project>,
    selected_match_index: usize,
    symbols: Vec<Symbol>,
    visible_match_candidates: Vec<StringMatchCandidate>,
    external_match_candidates: Vec<StringMatchCandidate>,
    show_worktree_root_name: bool,
    matches: Vec<StringMatch>,
}

impl ProjectSymbolsDelegate {
    fn new(workspace: WeakEntity<Workspace>, project: Entity<Project>) -> Self {
        Self {
            workspace,
            project,
            selected_match_index: 0,
            symbols: Default::default(),
            visible_match_candidates: Default::default(),
            external_match_candidates: Default::default(),
            matches: Default::default(),
            show_worktree_root_name: false,
        }
    }

    // Note if you make changes to this, also change `agent_ui::completion_provider::search_symbols`
    fn filter(&mut self, query: &str, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        const MAX_MATCHES: usize = 100;
        let mut visible_matches = cx.foreground_executor().block_on(fuzzy::match_strings(
            &self.visible_match_candidates,
            query,
            false,
            true,
            MAX_MATCHES,
            &Default::default(),
            cx.background_executor().clone(),
        ));
        let mut external_matches = cx.foreground_executor().block_on(fuzzy::match_strings(
            &self.external_match_candidates,
            query,
            false,
            true,
            MAX_MATCHES - visible_matches.len().min(MAX_MATCHES),
            &Default::default(),
            cx.background_executor().clone(),
        ));
        let sort_key_for_match = |mat: &StringMatch| {
            let symbol = &self.symbols[mat.candidate_id];
            (Reverse(OrderedFloat(mat.score)), symbol.label.filter_text())
        };

        visible_matches.sort_unstable_by_key(sort_key_for_match);
        external_matches.sort_unstable_by_key(sort_key_for_match);
        let mut matches = visible_matches;
        matches.append(&mut external_matches);

        for mat in &mut matches {
            let symbol = &self.symbols[mat.candidate_id];
            let filter_start = symbol.label.filter_range.start;
            for position in &mut mat.positions {
                *position += filter_start;
            }
        }

        self.matches = matches;
        self.set_selected_index(0, window, cx);
    }
}

impl PickerDelegate for ProjectSymbolsDelegate {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "project symbols"
    }
    fn placeholder_text(&self, _window: &mut Window, _cx: &mut App) -> Arc<str> {
        ui_text::text!("Search project symbols...").as_str().into()
    }

    fn confirm(&mut self, secondary: bool, window: &mut Window, cx: &mut Context<Picker<Self>>) {
        if let Some(symbol) = self
            .matches
            .get(self.selected_match_index)
            .map(|mat| self.symbols[mat.candidate_id].clone())
        {
            let buffer = self.project.update(cx, |project, cx| {
                project.open_buffer_for_symbol(&symbol, cx)
            });
            let symbol = symbol.clone();
            let workspace = self.workspace.clone();
            cx.spawn_in(window, async move |_, cx| {
                let buffer = buffer.await?;
                workspace.update_in(cx, |workspace, window, cx| {
                    let position = buffer
                        .read(cx)
                        .clip_point_utf16(symbol.range.start, Bias::Left);
                    let pane = if secondary {
                        workspace.adjacent_pane(window, cx)
                    } else {
                        workspace.active_pane().clone()
                    };

                    let editor = workspace.open_project_item::<Editor>(
                        secondary.then_some(pane),
                        buffer,
                        true,
                        true,
                        true,
                        true,
                        window,
                        cx,
                    );

                    editor.update(cx, |editor, cx| {
                        let multibuffer_snapshot = editor.buffer().read(cx).snapshot(cx);
                        let Some(buffer_snapshot) = multibuffer_snapshot.as_singleton() else {
                            return;
                        };
                        let text_anchor = buffer_snapshot.anchor_before(position);
                        let Some(anchor) = multibuffer_snapshot.anchor_in_buffer(text_anchor)
                        else {
                            return;
                        };
                        editor.change_selections(
                            SelectionEffects::scroll(Autoscroll::center()),
                            window,
                            cx,
                            |s| s.select_ranges([anchor..anchor]),
                        );
                    });
                })?;
                anyhow::Ok(())
            })
            .detach_and_log_err(cx);
            cx.emit(DismissEvent);
        }
    }

    fn dismissed(&mut self, _window: &mut Window, _cx: &mut Context<Picker<Self>>) {}

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_match_index
    }

    fn set_selected_index(
        &mut self,
        ix: usize,
        _window: &mut Window,
        _cx: &mut Context<Picker<Self>>,
    ) {
        self.selected_match_index = ix;
    }

    fn try_get_preview_data_for_match(&self, _cx: &App) -> Option<PreviewUpdate> {
        let candidate_id = self.matches.get(self.selected_match_index)?.candidate_id;
        let symbol = self.symbols.get(candidate_id)?.clone();
        Some(PreviewUpdate::from_symbol(symbol))
    }

    fn update_matches(
        &mut self,
        query: String,
        window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        // Try to support rust-analyzer's path based symbols feature which
        // allows to search by rust path syntax, in that case we only want to
        // filter names by the last segment
        // Ideally this was a first class LSP feature (rich queries)
        let query_filter = query
            .rsplit_once("::")
            .map_or(&*query, |(_, suffix)| suffix)
            .to_owned();
        self.filter(&query_filter, window, cx);
        self.show_worktree_root_name = self.project.read(cx).visible_worktrees(cx).count() > 1;
        let symbols = self
            .project
            .update(cx, |project, cx| project.symbols(&query, cx));
        cx.spawn_in(window, async move |this, cx| {
            let symbols = symbols.await.log_err();
            if let Some(symbols) = symbols {
                this.update_in(cx, |this, window, cx| {
                    let delegate = &mut this.delegate;
                    let project = delegate.project.read(cx);
                    let (visible_match_candidates, external_match_candidates) = symbols
                        .iter()
                        .enumerate()
                        .map(|(id, symbol)| {
                            StringMatchCandidate::new(id, symbol.label.filter_text())
                        })
                        .partition(|candidate| {
                            if let SymbolLocation::InProject(path) = &symbols[candidate.id].path {
                                project
                                    .entry_for_path(path, cx)
                                    .is_some_and(|e| !e.is_ignored)
                            } else {
                                false
                            }
                        });

                    delegate.visible_match_candidates = visible_match_candidates;
                    delegate.external_match_candidates = external_match_candidates;
                    delegate.symbols = symbols;
                    delegate.filter(&query_filter, window, cx);
                })
                .log_err();
            }
        })
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _window: &mut Window,
        cx: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let path_style = self.project.read(cx).path_style(cx);
        let string_match = &self.matches.get(ix)?;
        let symbol = &self.symbols.get(string_match.candidate_id)?;
        let theme = cx.theme();
        let local_player = theme.players().local();
        let syntax_runs = styled_runs_for_code_label(&symbol.label, theme.syntax(), &local_player);

        let path = match &symbol.path {
            SymbolLocation::InProject(project_path) => {
                let project = self.project.read(cx);
                let mut path = project_path.path.to_rel_path_buf();
                if self.show_worktree_root_name
                    && let Some(worktree) = project.worktree_for_id(project_path.worktree_id, cx)
                {
                    path = worktree.read(cx).root_name().join(&path);
                }
                path.display(path_style).into_owned().into()
            }
            SymbolLocation::OutsideProject {
                abs_path,
                signature: _,
            } => abs_path.to_string_lossy(),
        };
        let label = symbol.label.text.clone();
        let line_number = symbol.range.start.0.row + 1;
        let path = path.into_owned();

        let settings = ThemeSettings::get_global(cx);

        let text_style = TextStyle {
            color: cx.theme().colors().text,
            font_family: settings.buffer_font.family.clone(),
            font_features: settings.buffer_font.features.clone(),
            font_fallbacks: settings.buffer_font.fallbacks.clone(),
            font_size: settings.buffer_font_size(cx).into(),
            font_weight: settings.buffer_font.weight,
            line_height: relative(1.),
            ..Default::default()
        };

        let highlight_style = HighlightStyle {
            background_color: Some(cx.theme().colors().text_accent.alpha(0.3)),
            ..Default::default()
        };
        let custom_highlights = string_match
            .positions
            .iter()
            .map(|pos| (*pos..label.ceil_char_boundary(pos + 1), highlight_style));

        let highlights = gpui::combine_highlights(custom_highlights, syntax_runs);

        Some(
            ListItem::new(ix)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(
                    v_flex()
                        .child(
                            LabelLike::new().child(
                                StyledText::new(&label)
                                    .with_default_highlights(&text_style, highlights),
                            ),
                        )
                        .child(
                            h_flex()
                                .child(Label::new(path).size(LabelSize::Small).color(Color::Muted))
                                .child(
                                    Label::new(format!(":{}", line_number))
                                        .size(LabelSize::Small)
                                        .color(Color::Placeholder),
                                ),
                        ),
                ),
        )
    }
}

const EMPTY_SYMBOL_LIMIT: usize = 50;

struct WorkspaceSymbolsProvider {
    generation: Rc<Cell<u64>>,
    next_id: Rc<Cell<u64>>,
    /// Ids are only inserted. A later query must not reuse an earlier row's id,
    /// or Enter on the row still on screen opens the newer symbol.
    symbols: Rc<RefCell<HashMap<gpui::SharedString, Symbol>>>,
}

impl Default for WorkspaceSymbolsProvider {
    fn default() -> Self {
        Self {
            generation: Rc::new(Cell::new(0)),
            next_id: Rc::new(Cell::new(0)),
            symbols: Rc::new(RefCell::new(HashMap::new())),
        }
    }
}

/// Yields before walking `items`, then keeps at most `limit`.
///
/// An empty workspace-symbol query used to map every symbol on the foreground
/// frame. The walk happens in the spawned task, after this future has yielded.
async fn cap_after_yield<T, I>(
    items: I,
    limit: usize,
    executor: gpui::BackgroundExecutor,
) -> Vec<T>
where
    I: IntoIterator<Item = T> + Send + 'static,
    I::IntoIter: Send,
    T: Send + 'static,
{
    executor
        .spawn(async move { items.into_iter().take(limit).collect() })
        .await
}

fn store_symbols(
    rows: impl IntoIterator<Item = (Symbol, Vec<std::ops::Range<usize>>)>,
    next_id: &Cell<u64>,
    stored: &RefCell<HashMap<gpui::SharedString, Symbol>>,
) -> Vec<workspace_spi::MoonBarItem> {
    let mut stored = stored.borrow_mut();
    rows.into_iter()
        .map(|(symbol, highlights)| {
            let id_number = next_id.get();
            next_id.set(id_number.saturating_add(1));
            let id = gpui::SharedString::from(format!("ws:{id_number}"));
            let label = symbol.label.filter_text().to_string();
            let detail = symbol_detail(&symbol);
            stored.insert(id.clone(), symbol);
            workspace_spi::MoonBarItem::new(id, label)
                .with_highlights(highlights)
                .with_detail(detail)
        })
        .collect()
}

impl workspace_spi::MoonBarProvider for WorkspaceSymbolsProvider {
    fn mode(&self) -> workspace_spi::MoonBarMode {
        workspace_spi::MoonBarMode::WorkspaceSymbols
    }

    fn placeholder(&self) -> gpui::SharedString {
        "Search symbols in the workspace".into()
    }

    fn query(
        &self,
        query: workspace_spi::MoonBarQuery,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Vec<workspace_spi::MoonBarItem>> {
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return Task::ready(Vec::new());
        };
        let project = workspace.read(cx).project().clone();
        let query_text = query.text.to_string();
        let query_filter = query_text
            .rsplit_once("::")
            .map(|(_, suffix)| suffix.to_string())
            .unwrap_or_else(|| query_text.clone());
        let symbols_task = project.update(cx, |project, cx| project.symbols(&query_text, cx));
        let executor = cx.background_executor().clone();
        let generation = self.generation.clone();
        let next_id = self.next_id.clone();
        let symbols_slot = self.symbols.clone();
        let ticket = generation.get().saturating_add(1);
        generation.set(ticket);
        window.spawn(cx, async move |_| {
            let symbols = match symbols_task.await {
                Ok(symbols) => symbols,
                Err(error) => {
                    return vec![
                        workspace_spi::MoonBarItem::new(
                            "note:symbols",
                            "Symbols unavailable — language server is starting",
                        )
                        .with_detail(error.to_string()),
                    ];
                }
            };
            if generation.get() != ticket {
                return Vec::new();
            }
            if query_filter.is_empty() {
                let symbols = cap_after_yield(symbols, EMPTY_SYMBOL_LIMIT, executor).await;
                if generation.get() != ticket {
                    return Vec::new();
                }
                return store_symbols(
                    symbols.into_iter().map(|symbol| (symbol, Vec::new())),
                    &next_id,
                    &symbols_slot,
                );
            }
            let candidates: Vec<_> = symbols
                .iter()
                .enumerate()
                .map(|(id, symbol)| StringMatchCandidate::new(id, symbol.label.filter_text()))
                .collect();
            let matches = fuzzy::match_strings(
                &candidates,
                &query_filter,
                false,
                true,
                100,
                &AtomicBool::new(false),
                executor,
            )
            .await;
            if generation.get() != ticket {
                return Vec::new();
            }
            let rows = matches.into_iter().filter_map(|matched| {
                let symbol = symbols.get(matched.candidate_id)?.clone();
                let label = symbol.label.filter_text().to_string();
                let highlights = highlight_ranges(&label, &matched.positions);
                Some((symbol, highlights))
            });
            store_symbols(rows, &next_id, &symbols_slot)
        })
    }

    fn confirm(
        &self,
        item: &workspace_spi::MoonBarItem,
        kind: workspace_spi::ConfirmKind,
        window: &mut Window,
        cx: &mut App,
    ) {
        if item.id.starts_with("note:") {
            return;
        }
        let Some(symbol) = self.symbols.borrow().get(&item.id).cloned() else {
            return;
        };
        let Some(workspace) = Workspace::for_window(window, cx) else {
            return;
        };
        let project = workspace.read(cx).project().clone();
        let buffer = project.update(cx, |project, cx| project.open_buffer_for_symbol(&symbol, cx));
        let secondary = kind == workspace_spi::ConfirmKind::Secondary;
        let workspace = workspace.downgrade();
        window
            .spawn(cx, async move |cx| {
                let buffer = buffer.await?;
                workspace.update_in(cx, |workspace, window, cx| {
                    let position = buffer
                        .read(cx)
                        .clip_point_utf16(symbol.range.start, Bias::Left);
                    let pane = if secondary {
                        Some(workspace.adjacent_pane(window, cx))
                    } else {
                        None
                    };
                    let editor = workspace.open_project_item::<Editor>(
                        pane,
                        buffer,
                        true,
                        true,
                        true,
                        true,
                        window,
                        cx,
                    );
                    editor.update(cx, |editor, cx| {
                        let multibuffer_snapshot = editor.buffer().read(cx).snapshot(cx);
                        let Some(buffer_snapshot) = multibuffer_snapshot.as_singleton() else {
                            return;
                        };
                        let text_anchor = buffer_snapshot.anchor_before(position);
                        let Some(anchor) = multibuffer_snapshot.anchor_in_buffer(text_anchor) else {
                            return;
                        };
                        editor.change_selections(
                            SelectionEffects::scroll(Autoscroll::center()),
                            window,
                            cx,
                            |selections| selections.select_ranges([anchor..anchor]),
                        );
                    });
                })?;
                anyhow::Ok(())
            })
            .detach_and_log_err(cx);
    }
}

fn highlight_ranges(label: &str, positions: &[usize]) -> Vec<std::ops::Range<usize>> {
    positions
        .iter()
        .copied()
        .filter_map(|start| {
            let next = label.get(start..)?.chars().next()?;
            Some(start..start + next.len_utf8())
        })
        .collect()
}

fn symbol_detail(symbol: &Symbol) -> String {
    match &symbol.path {
        SymbolLocation::InProject(path) => path.path.as_unix_str().to_string(),
        SymbolLocation::OutsideProject { abs_path, .. } => abs_path.display().to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        future::Future,
        sync::atomic::{AtomicUsize, Ordering},
    };

    use futures::StreamExt;
    use gpui::{TestAppContext, VisualContext, VisualTestContext};
    use language::{FakeLspAdapter, Language, LanguageConfig, LanguageMatcher};
    use lsp::OneOf;
    use project::FakeFs;
    use serde_json::json;
    use settings::SettingsStore;
    use std::{path::Path, sync::Arc};
    use util::path;
    use workspace::MultiWorkspace;

    #[gpui::test]
    async fn test_project_symbols(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/dir"), json!({ "test.rs": "" }))
            .await;

        let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;

        let language_registry = project.read_with(cx, |project, _| project.languages().clone());
        language_registry.add(Arc::new(Language::new(
            LanguageConfig {
                name: "Rust".into(),
                matcher: (LanguageMatcher {
                    path_suffixes: vec!["rs".to_string()],
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            },
            None,
        )));
        let mut fake_servers = language_registry.register_fake_lsp(
            "Rust",
            FakeLspAdapter {
                capabilities: lsp::ServerCapabilities {
                    workspace_symbol_provider: Some(OneOf::Left(true)),
                    ..Default::default()
                },
                ..Default::default()
            },
        );

        let _buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer_with_lsp(path!("/dir/test.rs"), cx)
            })
            .await
            .unwrap();

        // Set up fake language server to return fuzzy matches against
        // a fixed set of symbol names.
        let fake_symbols = [
            symbol("one", path!("/external")),
            symbol("ton", path!("/dir/test.rs")),
            symbol("uno", path!("/dir/test.rs")),
        ];
        let fake_server = fake_servers.next().await.unwrap();
        fake_server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(
            move |params: lsp::WorkspaceSymbolParams, cx| {
                let executor = cx.background_executor().clone();
                let fake_symbols = fake_symbols.clone();
                async move {
                    let (query, prefixed) = match params.query.strip_prefix("dir::") {
                        Some(query) => (query, true),
                        None => (&*params.query, false),
                    };
                    let candidates = fake_symbols
                        .iter()
                        .enumerate()
                        .filter(|(_, symbol)| {
                            !prefixed || symbol.location.uri.path().contains("dir")
                        })
                        .map(|(id, symbol)| StringMatchCandidate::new(id, &symbol.name))
                        .collect::<Vec<_>>();
                    let matches = if query.is_empty() {
                        Vec::new()
                    } else {
                        fuzzy::match_strings(
                            &candidates,
                            &query,
                            true,
                            true,
                            100,
                            &Default::default(),
                            executor.clone(),
                        )
                        .await
                    };

                    Ok(Some(lsp::WorkspaceSymbolResponse::Flat(
                        matches
                            .into_iter()
                            .map(|mat| fake_symbols[mat.candidate_id].clone())
                            .collect(),
                    )))
                }
            },
        );

        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());

        // Create the project symbols view.
        let symbols = cx.new_window_entity(|window, cx| {
            Picker::uniform_list(
                ProjectSymbolsDelegate::new(workspace.downgrade(), project.clone()),
                window,
                cx,
            )
        });

        // Spawn multiples updates before the first update completes,
        // such that in the end, there are no matches. Testing for regression:
        // https://github.com/zed-industries/zed/issues/861
        symbols.update_in(cx, |p, window, cx| {
            p.update_matches("o".to_string(), window, cx);
            p.update_matches("on".to_string(), window, cx);
            p.update_matches("onex".to_string(), window, cx);
        });

        cx.run_until_parked();
        symbols.read_with(cx, |symbols, _| {
            assert_eq!(symbols.delegate.matches.len(), 0);
        });

        // Spawn more updates such that in the end, there are matches.
        symbols.update_in(cx, |p, window, cx| {
            p.update_matches("one".to_string(), window, cx);
            p.update_matches("on".to_string(), window, cx);
        });

        cx.run_until_parked();
        symbols.read_with(cx, |symbols, _| {
            let delegate = &symbols.delegate;
            assert_eq!(delegate.matches.len(), 2);
            assert_eq!(delegate.matches[0].string, "ton");
            assert_eq!(delegate.matches[1].string, "one");
        });

        // Spawn more updates such that in the end, there are again no matches.
        symbols.update_in(cx, |p, window, cx| {
            p.update_matches("o".to_string(), window, cx);
            p.update_matches("".to_string(), window, cx);
        });

        cx.run_until_parked();
        symbols.read_with(cx, |symbols, _| {
            assert_eq!(symbols.delegate.matches.len(), 0);
        });

        // Check that rust-analyzer path style symbols work
        symbols.update_in(cx, |p, window, cx| {
            p.update_matches("dir::to".to_string(), window, cx);
        });

        cx.run_until_parked();
        symbols.read_with(cx, |symbols, _| {
            assert_eq!(symbols.delegate.matches.len(), 1);
        });
    }

    #[gpui::test]
    async fn test_project_symbols_renders_utf8_match(cx: &mut TestAppContext) {
        init_test(cx);

        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(path!("/dir"), json!({ "test.rs": "" }))
            .await;

        let project = Project::test(fs.clone(), [path!("/dir").as_ref()], cx).await;

        let language_registry = project.read_with(cx, |project, _| project.languages().clone());
        language_registry.add(Arc::new(Language::new(
            LanguageConfig {
                name: "Rust".into(),
                matcher: (LanguageMatcher {
                    path_suffixes: vec!["rs".to_string()],
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            },
            None,
        )));
        let mut fake_servers = language_registry.register_fake_lsp(
            "Rust",
            FakeLspAdapter {
                capabilities: lsp::ServerCapabilities {
                    workspace_symbol_provider: Some(OneOf::Left(true)),
                    ..Default::default()
                },
                ..Default::default()
            },
        );

        let _buffer = project
            .update(cx, |project, cx| {
                project.open_local_buffer_with_lsp(path!("/dir/test.rs"), cx)
            })
            .await
            .unwrap();

        let fake_symbols = [symbol("안녕", path!("/dir/test.rs"))];
        let fake_server = fake_servers.next().await.unwrap();
        fake_server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(
            move |params: lsp::WorkspaceSymbolParams, cx| {
                let executor = cx.background_executor().clone();
                let fake_symbols = fake_symbols.clone();
                async move {
                    let candidates = fake_symbols
                        .iter()
                        .enumerate()
                        .map(|(id, symbol)| StringMatchCandidate::new(id, &symbol.name))
                        .collect::<Vec<_>>();
                    let matches = fuzzy::match_strings(
                        &candidates,
                        &params.query,
                        true,
                        true,
                        100,
                        &Default::default(),
                        executor,
                    )
                    .await;

                    Ok(Some(lsp::WorkspaceSymbolResponse::Flat(
                        matches
                            .into_iter()
                            .map(|mat| fake_symbols[mat.candidate_id].clone())
                            .collect(),
                    )))
                }
            },
        );

        let (multi_workspace, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
        let workspace = multi_workspace.read_with(cx, |mw, _| mw.workspace().clone());

        let symbols = cx.new_window_entity(|window, cx| {
            Picker::uniform_list(
                ProjectSymbolsDelegate::new(workspace.downgrade(), project.clone()),
                window,
                cx,
            )
        });

        symbols.update_in(cx, |p, window, cx| {
            p.update_matches("안".to_string(), window, cx);
        });

        cx.run_until_parked();
        symbols.read_with(cx, |symbols, _| {
            assert_eq!(symbols.delegate.matches.len(), 1);
            assert_eq!(symbols.delegate.matches[0].string, "안녕");
        });

        symbols.update_in(cx, |p, window, cx| {
            assert!(p.delegate.render_match(0, false, window, cx).is_some());
        });
    }

    fn init_test(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            theme_settings::init(theme::LoadThemes::JustBase, cx);
            release_channel::init(semver::Version::new(0, 0, 0), cx);
            editor::init(cx);
        });
    }

    #[gpui::test]
    fn registers_workspace_symbols_on_the_moon_bar(cx: &mut gpui::App) {
        super::init(cx);
        let registered = workspace_spi::moon_bar_providers(cx).iter().any(|provider| {
            provider.mode() == workspace_spi::MoonBarMode::WorkspaceSymbols
        });
        assert!(registered);
    }

    struct PullCounter {
        remaining: usize,
        pulled: Arc<AtomicUsize>,
    }

    impl Iterator for PullCounter {
        type Item = u32;

        fn next(&mut self) -> Option<Self::Item> {
            if self.remaining == 0 {
                return None;
            }
            self.remaining -= 1;
            Some(self.pulled.fetch_add(1, Ordering::SeqCst) as u32)
        }
    }

    #[gpui::test]
    async fn empty_symbol_query_yields_before_walking_every_symbol(cx: &mut TestAppContext) {
        let pulled = Arc::new(AtomicUsize::new(0));
        let executor = cx.executor();
        let future = cap_after_yield(
            PullCounter {
                remaining: 80,
                pulled: pulled.clone(),
            },
            EMPTY_SYMBOL_LIMIT,
            executor,
        );
        let mut future = std::pin::pin!(future);
        let waker = std::task::Waker::noop();
        let mut task_cx = std::task::Context::from_waker(&waker);
        let polled = future.as_mut().poll(&mut task_cx);
        assert!(
            polled.is_pending(),
            "empty query must yield before the list is built"
        );
        let walked = pulled.load(Ordering::SeqCst);
        assert!(
            walked <= EMPTY_SYMBOL_LIMIT,
            "walked {walked} symbols before yielding"
        );
    }

    #[gpui::test]
    async fn empty_symbol_query_keeps_fifty_symbols(cx: &mut TestAppContext) {
        let pulled = Arc::new(AtomicUsize::new(0));
        let executor = cx.executor();
        let items = executor
            .clone()
            .spawn(cap_after_yield(
                PullCounter {
                    remaining: 80,
                    pulled: pulled.clone(),
                },
                EMPTY_SYMBOL_LIMIT,
                executor,
            ))
            .await;
        assert_eq!(items.len(), EMPTY_SYMBOL_LIMIT);
        assert_eq!(pulled.load(Ordering::SeqCst), EMPTY_SYMBOL_LIMIT);
    }

    struct LiveRustProject {
        project: Entity<Project>,
        _keep_server: (
            Entity<language::Buffer>,
            project::lsp_store::OpenLspBufferHandle,
        ),
    }

    async fn rust_project(
        cx: &mut TestAppContext,
        root: &Path,
        file: &Path,
        tree: serde_json::Value,
        symbols_for: impl Fn(String) -> Vec<lsp::SymbolInformation> + Send + 'static,
    ) -> LiveRustProject {
        let fs = FakeFs::new(cx.executor());
        fs.insert_tree(root, tree).await;
        let project = Project::test(fs, [root], cx).await;
        let language_registry = project.read_with(cx, |project, _| project.languages().clone());
        language_registry.add(Arc::new(Language::new(
            LanguageConfig {
                name: "Rust".into(),
                matcher: (LanguageMatcher {
                    path_suffixes: vec!["rs".to_string()],
                    ..Default::default()
                })
                .into(),
                ..Default::default()
            },
            None,
        )));
        let mut fake_servers = language_registry.register_fake_lsp(
            "Rust",
            FakeLspAdapter {
                capabilities: lsp::ServerCapabilities {
                    workspace_symbol_provider: Some(OneOf::Left(true)),
                    ..Default::default()
                },
                ..Default::default()
            },
        );
        let keep_server = project
            .update(cx, |project, cx| project.open_local_buffer_with_lsp(file, cx))
            .await
            .expect("open rust buffer");
        let fake_server = fake_servers.next().await.expect("language server");
        fake_server.set_request_handler::<lsp::WorkspaceSymbolRequest, _, _>(
            move |params: lsp::WorkspaceSymbolParams, _cx| {
                let symbols = symbols_for(params.query);
                async move { Ok(Some(lsp::WorkspaceSymbolResponse::Flat(symbols))) }
            },
        );
        LiveRustProject {
            project,
            _keep_server: keep_server,
        }
    }

    fn workspace_symbols_provider(cx: &gpui::App) -> Rc<dyn workspace_spi::MoonBarProvider> {
        workspace_spi::moon_bar_providers(cx)
            .into_iter()
            .rev()
            .find(|provider| provider.mode() == workspace_spi::MoonBarMode::WorkspaceSymbols)
            .expect("workspace symbols provider")
    }

    async fn query_symbols(
        provider: &Rc<dyn workspace_spi::MoonBarProvider>,
        text: &str,
        cx: &mut VisualTestContext,
    ) -> Vec<workspace_spi::MoonBarItem> {
        let provider = provider.clone();
        let text = text.to_string();
        cx.update(move |window, cx| {
            provider.query(
                workspace_spi::MoonBarQuery {
                    text: text.into(),
                    selection: None,
                    active_path: None,
                },
                window,
                cx,
            )
        })
        .await
    }

    fn active_title(workspace: &Entity<Workspace>, cx: &VisualTestContext) -> String {
        cx.read(|cx| {
            workspace
                .read(cx)
                .active_item_as::<Editor>(cx)
                .map(|editor| editor.read(cx).title(cx).to_string())
                .unwrap_or_default()
        })
    }

    #[gpui::test]
    async fn empty_workspace_symbol_query_returns_fifty_rows(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(super::init);
        let root = Path::new(path!("/cap"));
        let file = Path::new(path!("/cap/test.rs"));
        let live = rust_project(cx, root, file, json!({ "test.rs": "" }), |_| {
            (0..80)
                .map(|index| symbol(&format!("sym{index}"), path!("/cap/test.rs")))
                .collect()
        })
        .await;
        let (_multi, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(live.project.clone(), window, cx));
        let provider = cx.read(workspace_symbols_provider);
        let items = query_symbols(&provider, "", cx).await;
        assert_eq!(items.len(), EMPTY_SYMBOL_LIMIT);
        assert!(items.iter().all(|item| item.id.starts_with("ws:")));
    }

    #[gpui::test]
    async fn confirm_on_the_first_workspace_opens_its_own_symbol(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(super::init);
        let project_a = rust_project(
            cx,
            Path::new(path!("/proj-a")),
            Path::new(path!("/proj-a/alpha.rs")),
            json!({ "alpha.rs": "fn alpha() {}\n" }),
            |query| {
                if query == "alpha" {
                    vec![symbol("alpha", path!("/proj-a/alpha.rs"))]
                } else {
                    Vec::new()
                }
            },
        )
        .await;
        let project_b = rust_project(
            cx,
            Path::new(path!("/proj-b")),
            Path::new(path!("/proj-b/beta.rs")),
            json!({ "beta.rs": "fn beta() {}\n" }),
            |query| {
                if query == "beta" {
                    vec![symbol("beta", path!("/proj-b/beta.rs"))]
                } else {
                    Vec::new()
                }
            },
        )
        .await;

        let (multi_a, cx) = cx.add_window_view(|window, cx| {
            MultiWorkspace::test_new(project_a.project.clone(), window, cx)
        });
        let workspace_a = multi_a.read_with(cx, |multi, _| multi.workspace().clone());
        let handle_a = cx.window_handle();
        let (_multi_b, cx) = cx.add_window_view(|window, cx| {
            MultiWorkspace::test_new(project_b.project.clone(), window, cx)
        });
        let provider = cx.read(workspace_symbols_provider);
        let mut cx_a = VisualTestContext::from_window(handle_a, cx);

        let items_a = query_symbols(&provider, "alpha", &mut cx_a).await;
        let items_b = query_symbols(&provider, "beta", cx).await;
        assert_eq!(items_a.len(), 1, "alpha query");
        assert_eq!(items_b.len(), 1, "beta query");
        assert_ne!(items_a[0].id, items_b[0].id);

        cx_a.update(|window, cx| {
            provider.confirm(
                &items_a[0],
                workspace_spi::ConfirmKind::Primary,
                window,
                cx,
            );
        });
        cx_a.run_until_parked();
        assert_eq!(active_title(&workspace_a, &cx_a), "alpha.rs");
    }

    #[gpui::test]
    async fn confirm_uses_the_row_still_on_screen_after_a_later_query(cx: &mut TestAppContext) {
        init_test(cx);
        cx.update(super::init);
        let live = rust_project(
            cx,
            Path::new(path!("/proj")),
            Path::new(path!("/proj/one.rs")),
            json!({
                "one.rs": "fn one() {}\n",
                "two.rs": "fn two() {}\n",
            }),
            |query| match query.as_str() {
                "one" => vec![symbol("one", path!("/proj/one.rs"))],
                "two" => vec![symbol("two", path!("/proj/two.rs"))],
                _ => Vec::new(),
            },
        )
        .await;
        let (multi, cx) =
            cx.add_window_view(|window, cx| MultiWorkspace::test_new(live.project.clone(), window, cx));
        let workspace = multi.read_with(cx, |multi, _| multi.workspace().clone());
        let provider = cx.read(workspace_symbols_provider);
        let shown = query_symbols(&provider, "one", cx).await;
        let later = query_symbols(&provider, "two", cx).await;
        assert_eq!(shown.len(), 1);
        assert_eq!(later.len(), 1);
        assert_ne!(shown[0].id, later[0].id);

        cx.update(|window, cx| {
            provider.confirm(&shown[0], workspace_spi::ConfirmKind::Primary, window, cx);
        });
        cx.run_until_parked();
        assert_eq!(
            active_title(&workspace, cx),
            "one.rs",
            "confirm followed the later query's symbol"
        );
    }

    fn symbol(name: &str, path: impl AsRef<Path>) -> lsp::SymbolInformation {
        #[allow(deprecated)]
        lsp::SymbolInformation {
            name: name.to_string(),
            kind: lsp::SymbolKind::FUNCTION,
            tags: None,
            deprecated: None,
            container_name: None,
            location: lsp::Location::new(
                lsp::Uri::from_file_path(path.as_ref()).unwrap(),
                lsp::Range::new(lsp::Position::new(0, 0), lsp::Position::new(0, 0)),
            ),
        }
    }
}
