//! # workspace_spi
//!
//! Ring 1 service-provider interfaces and [`EffectScope`]-bound workspace integration helpers.
//!
//! Decouples sibling UI plugins (such as `git_ui` and `agent_chat`) and replaces singleton global
//! callback slots on `workspace` with reversible multi-contributor registrations.

#![cfg_attr(
    not(test),
    deny(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)
)]

use std::{
    cell::RefCell, collections::BTreeMap, future::Future, path::PathBuf, pin::Pin, rc::Rc,
    sync::Arc,
};

use agent_spi::AgentTool;
use anyhow::Result;
use collections::HashSet;
use futures::{
    FutureExt as _,
    future::{LocalBoxFuture, Shared},
};
use gpui::{
    App, AppContext as _, AsyncWindowContext, BorrowAppContext as _, Context, Entity, EntityId,
    Global, SharedString, Task, TaskExt as _, WeakEntity, Window, WindowHandle,
};
use language::LanguageRegistry;
use moon_kernel::{
    EffectScope, KernelError, Plugin, PluginContext, PluginId, PluginManifest, PluginRegistry,
    SharedServiceKey,
};
use project::Project;
use ui::ContextMenu;
use util::ResultExt as _;
use workspace::{
    AgentActivity, Item, ItemHandle, ModalView, MultiWorkspace, Pane, PaneSearchBarContributor,
    SaveIntent, StatusItemView, ToolbarItemView, Workspace, dock::Panel,
};

struct ContributionPlugin {
    id: &'static str,
    register: fn(&mut EffectScope, &mut App),
}

impl Plugin for ContributionPlugin {
    fn manifest(&self) -> PluginManifest {
        PluginManifest::new(
            PluginId::new_static(self.id),
            SharedString::new_static(self.id),
        )
    }

    fn activate(&self, context: &mut PluginContext<'_>, cx: &mut App) -> Result<()> {
        (self.register)(context.effects(), cx);
        Ok(())
    }
}

/// Activates a built-in feature's workspace contributions for the lifetime of its plugin.
pub fn activate_contributions(
    id: &'static str,
    register: fn(&mut EffectScope, &mut App),
    cx: &mut App,
) {
    let registry = moon_kernel::init(cx);
    match registry.register(ContributionPlugin { id, register }) {
        Ok(()) | Err(KernelError::DuplicatePlugin { .. }) => {}
        Err(error) => {
            log::error!("failed to register {id}: {error}");
            return;
        }
    }
    let plugin_id = PluginId::new_static(id);
    if !registry.is_active(&plugin_id) {
        registry.activate_plugin(&plugin_id, cx).log_err();
    }
}

/// Shared service key for agent tools that act on a project's open buffers, language servers, and
/// git state.
pub const PROJECT_AGENT_TOOLS: SharedServiceKey<dyn ProjectAgentTools> =
    SharedServiceKey::new("moon.agent.ide_tools");

pub trait ProjectAgentTools: Send + Sync + 'static {
    fn bind(&self, project: &Entity<Project>, cx: &App) -> Box<dyn ProjectAgentToolSession>;
}

/// Tools bound to one project. The tools stop working once the session is dropped, so it must
/// outlive every run that uses them.
pub trait ProjectAgentToolSession {
    fn tools(&self) -> &[Arc<dyn AgentTool>];
}

/// Shared service key for AI-assisted text generation (for example, commit message drafting).
pub const TEXT_GENERATION_SERVICE: SharedServiceKey<dyn TextGenerationService> =
    SharedServiceKey::new("moon.workspace.text_generation");

/// Capability seam decoupling `git_ui` from concrete agent chat crates.
pub trait TextGenerationService: Send + Sync + 'static {
    fn is_enabled(&self, _cx: &App) -> bool {
        true
    }

    fn commit_message_instructions(&self, cx: &App) -> Option<String>;

    fn commit_message_agent_label(&self, cx: &App) -> Option<SharedString>;

    fn commit_message_menu(
        &self,
        languages: Arc<LanguageRegistry>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<ContextMenu>>;

    fn generate_commit_message(
        &self,
        prompt: String,
        work_directory: PathBuf,
        languages: Arc<LanguageRegistry>,
        cx: &mut App,
    ) -> Task<Result<String>>;
}

/// Returns the active [`TextGenerationService`] if registered and currently enabled.
pub fn text_generation_service(cx: &App) -> Option<Arc<dyn TextGenerationService>> {
    PluginRegistry::try_global(cx)?
        .try_shared(&TEXT_GENERATION_SERVICE)
        .filter(|service| service.is_enabled(cx))
}

/// Registers a quit-confirmation guard whose lifetime is bound to `effects`.
pub fn register_quit_guard(
    effects: &mut EffectScope,
    cx: &mut App,
    guard: impl Fn(&App) -> Option<String> + 'static,
) {
    let subscription = workspace::register_quit_guard(cx, guard);
    effects.retain_subscription(subscription);
}

pub fn register_agent_quit_guard(
    effects: &mut EffectScope,
    cx: &mut App,
    guard: impl Fn(&App) -> Option<String> + 'static,
) {
    let subscription = workspace::register_agent_quit_guard(cx, guard);
    effects.retain_subscription(subscription);
}

/// Registers a project agent-activity provider whose lifetime is bound to `effects`.
pub fn register_agent_activity_provider(
    effects: &mut EffectScope,
    cx: &mut App,
    provider: impl Fn(&[PathBuf], &App) -> Option<AgentActivity> + 'static,
) {
    workspace::ensure_agent_activity_changes(cx);
    // Register the change notification effect *before* retaining the subscription so LIFO
    // disposal drops the provider subscription first and then notifies observers of the removal.
    effects.effect(|cx| workspace::notify_agent_activity_changed(cx));
    let subscription = workspace::register_agent_activity_provider(cx, provider);
    effects.retain_subscription(subscription);
}

/// Registers a pane search bar contributor whose lifetime is bound to `effects`.
pub fn register_pane_search_bar(
    effects: &mut EffectScope,
    cx: &mut App,
    contributor: PaneSearchBarContributor,
) {
    let subscription = workspace::register_pane_search_bar(cx, contributor);
    effects.retain_subscription(subscription);
}

fn workspace_windows(cx: &App) -> Vec<WindowHandle<MultiWorkspace>> {
    cx.windows()
        .into_iter()
        .filter_map(|window| window.downcast::<MultiWorkspace>())
        .collect()
}

type PanelLoad = Pin<Box<dyn Future<Output = ()> + 'static>>;
type PanelFactory = Rc<dyn Fn(WeakEntity<Workspace>, AsyncWindowContext) -> PanelLoad>;

#[derive(Default)]
struct PanelFactories {
    next_id: usize,
    factories: BTreeMap<usize, PanelFactory>,
}

struct PanelFactoryRegistry(Rc<RefCell<PanelFactories>>);

impl Global for PanelFactoryRegistry {}

type StatusFactory = Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>;

#[derive(Default)]
struct StatusFactories {
    next_id: usize,
    factories: BTreeMap<(i32, usize), StatusFactory>,
}

struct StatusFactoryRegistry(Rc<RefCell<StatusFactories>>);
impl Global for StatusFactoryRegistry {}

type ToolbarPredicate = Rc<dyn Fn(&dyn ItemHandle, &App) -> bool>;
type ToolbarFactory =
    Rc<dyn Fn(&Workspace, &Entity<Pane>, usize, &mut Window, &mut Context<Workspace>) -> bool>;

#[derive(Clone)]
struct ToolbarContribution {
    priority: i32,
    id: usize,
    active: Rc<std::cell::Cell<bool>>,
    matches: Option<ToolbarPredicate>,
    build: ToolbarFactory,
}

#[derive(Default)]
struct ToolbarFactories {
    next_id: usize,
    factories: BTreeMap<(i32, usize), ToolbarContribution>,
}

struct ToolbarFactoryRegistry(Rc<RefCell<ToolbarFactories>>);
impl Global for ToolbarFactoryRegistry {}

/// Registers a toolbar item created the first time a matching pane item becomes active.
pub fn register_lazy_toolbar_item<T: ToolbarItemView>(
    effects: &mut EffectScope,
    cx: &mut App,
    priority: i32,
    matches: impl Fn(&dyn ItemHandle, &App) -> bool + 'static,
    build: impl Fn(&Workspace, &mut Window, &mut Context<Workspace>) -> Entity<T> + 'static,
) {
    register_toolbar_item(
        effects,
        cx,
        priority,
        Some(Rc::new(matches)),
        move |workspace, _, window, cx| Some(build(workspace, window, cx)),
    );
}

/// Registers a toolbar item created as each pane is initialized.
pub fn register_eager_toolbar_item<T: ToolbarItemView>(
    effects: &mut EffectScope,
    cx: &mut App,
    priority: i32,
    build: impl Fn(&Workspace, &Entity<Pane>, &mut Window, &mut Context<Workspace>) -> Option<Entity<T>>
    + 'static,
) {
    register_toolbar_item(effects, cx, priority, None, build);
}

fn register_toolbar_item<T: ToolbarItemView>(
    effects: &mut EffectScope,
    cx: &mut App,
    priority: i32,
    matches: Option<ToolbarPredicate>,
    build: impl Fn(&Workspace, &Entity<Pane>, &mut Window, &mut Context<Workspace>) -> Option<Entity<T>>
    + 'static,
) {
    let registry = if let Some(registry) = cx.try_global::<ToolbarFactoryRegistry>() {
        registry.0.clone()
    } else {
        let registry = Rc::new(RefCell::new(ToolbarFactories::default()));
        cx.set_global(ToolbarFactoryRegistry(registry.clone()));
        registry
    };
    let active = Rc::new(std::cell::Cell::new(true));
    let key = {
        let mut registry = registry.borrow_mut();
        let id = registry.next_id;
        registry.next_id += 1;
        let contribution = ToolbarContribution {
            priority,
            id,
            active: active.clone(),
            matches,
            build: Rc::new(move |workspace, pane, position, window, cx| {
                let Some(item) = build(workspace, pane, window, cx) else {
                    return false;
                };
                let toolbar = pane.read(cx).toolbar().clone();
                toolbar.update(cx, |toolbar, cx| {
                    toolbar.insert_item(position, item, window, cx)
                });
                true
            }),
        };
        let key = (priority, id);
        registry.factories.insert(key, contribution);
        key
    };
    effects.effect(move |cx| {
        active.set(false);
        registry.borrow_mut().factories.remove(&key);
        for window in workspace_windows(cx) {
            window
                .update(cx, |multi_workspace, _, cx| {
                    for workspace in multi_workspace.workspaces() {
                        let panes = workspace.read(cx).panes().to_vec();
                        for pane in panes {
                            let toolbar = pane.read(cx).toolbar().clone();
                            toolbar.update(cx, |toolbar, cx| toolbar.remove_item::<T>(cx));
                        }
                    }
                })
                .log_err();
        }
    });
}

fn refresh_toolbar(
    workspace: &Workspace,
    pane: &Entity<Pane>,
    installed: &mut Vec<ToolbarContribution>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    installed.retain(|contribution| contribution.active.get());
    let item = pane.read(cx).active_item();
    let factories: Vec<_> = cx
        .try_global::<ToolbarFactoryRegistry>()
        .map(|registry| registry.0.borrow().factories.values().cloned().collect())
        .unwrap_or_default();
    for contribution in factories {
        if installed
            .iter()
            .any(|current| current.id == contribution.id)
            || contribution
                .matches
                .as_ref()
                .is_some_and(|matches| !item.as_deref().is_some_and(|item| matches(item, cx)))
        {
            continue;
        }
        let position = installed
            .iter()
            .filter(|current| {
                (current.priority, current.id) < (contribution.priority, contribution.id)
            })
            .count();
        if (contribution.build)(workspace, pane, position, window, cx) {
            installed.push(contribution);
        }
    }
}

/// Initializes a center pane's contributions and watches for item changes.
pub fn initialize_lazy_toolbar(
    workspace: &Workspace,
    pane: &Entity<Pane>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let installed = Rc::new(RefCell::new(Vec::new()));
    refresh_toolbar(workspace, pane, &mut installed.borrow_mut(), window, cx);
    cx.subscribe_in(pane, window, {
        let installed = installed.clone();
        move |workspace, pane, event, window, cx| {
            if matches!(event, workspace::pane::Event::ActivateItem { .. }) {
                refresh_toolbar(workspace, pane, &mut installed.borrow_mut(), window, cx);
            }
        }
    })
    .detach();
    let workspace_handle = cx.entity();
    let pane = pane.downgrade();
    cx.subscribe_in(
        &workspace_handle,
        window,
        move |workspace, _, event, window, cx| {
            if matches!(event, workspace::Event::ActiveItemChanged)
                && let Some(pane) = pane.upgrade()
                && pane == *workspace.active_pane()
            {
                refresh_toolbar(workspace, &pane, &mut installed.borrow_mut(), window, cx);
            }
        },
    )
    .detach();
}

#[derive(Clone, Copy)]
pub enum StatusSide {
    Left,
    Right,
}

pub fn register_core_status_items(cx: &mut App) {
    activate_contributions(
        "moon.workspace.status",
        |effects, cx| {
            register_status_item(effects, cx, 20, StatusSide::Left, |_, _, cx| {
                cx.new(|_| workspace::active_file_name::ActiveFileName::new())
            });
            register_status_item(effects, cx, 100, StatusSide::Right, |_, _, cx| {
                cx.new(workspace::toast_stack::NotificationBell::new)
            });
        },
        cx,
    );
}

/// Registers an ordered status item and removes its instances when the scope ends.
pub fn register_status_item<T: StatusItemView>(
    effects: &mut EffectScope,
    cx: &mut App,
    priority: i32,
    side: StatusSide,
    build: impl Fn(&mut Workspace, &mut Window, &mut Context<Workspace>) -> Entity<T> + 'static,
) {
    let registry = if let Some(registry) = cx.try_global::<StatusFactoryRegistry>() {
        registry.0.clone()
    } else {
        let registry = Rc::new(RefCell::new(StatusFactories::default()));
        cx.set_global(StatusFactoryRegistry(registry.clone()));
        registry
    };
    let factory: StatusFactory = Rc::new(move |workspace, window, cx| {
        let item = build(workspace, window, cx);
        workspace.status_bar().update(cx, |status, cx| match side {
            StatusSide::Left => status.add_left_item(item, window, cx),
            StatusSide::Right => status.add_right_item(item, window, cx),
        });
    });
    let key = {
        let mut registry = registry.borrow_mut();
        let key = (priority, registry.next_id);
        registry.next_id += 1;
        registry.factories.insert(key, factory);
        key
    };
    effects.effect(move |cx| {
        registry.borrow_mut().factories.remove(&key);
        for window in workspace_windows(cx) {
            window
                .update(cx, |multi_workspace, _, cx| {
                    for workspace in multi_workspace.workspaces() {
                        let status_bar = workspace.read(cx).status_bar().clone();
                        status_bar.update(cx, |status, cx| {
                            if let Some(position) = status.position_of_item::<T>() {
                                status.remove_item_at(position, cx);
                            }
                        });
                    }
                })
                .log_err();
        }
    });
}

pub fn initialize_status_items(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let factories: Vec<_> = cx
        .try_global::<StatusFactoryRegistry>()
        .map(|registry| registry.0.borrow().factories.values().cloned().collect())
        .unwrap_or_default();
    for factory in factories {
        factory(workspace, window, cx);
    }
}

/// Registers a dock panel loader for subsequently created workspaces.
/// The panel is closed and its loader removed when the effect scope is disposed.
pub fn register_panel<P, F, Fut>(effects: &mut EffectScope, cx: &mut App, load: F)
where
    P: Panel,
    F: Fn(WeakEntity<Workspace>, AsyncWindowContext) -> Fut + 'static,
    Fut: Future<Output = Result<Entity<P>>> + 'static,
{
    let registry = if let Some(registry) = cx.try_global::<PanelFactoryRegistry>() {
        registry.0.clone()
    } else {
        let registry = Rc::new(RefCell::new(PanelFactories::default()));
        cx.set_global(PanelFactoryRegistry(registry.clone()));
        registry
    };
    let active = Rc::new(std::cell::Cell::new(true));
    let loading: Rc<
        RefCell<std::collections::HashMap<EntityId, Shared<LocalBoxFuture<'static, ()>>>>,
    > = Rc::new(RefCell::new(std::collections::HashMap::new()));
    let factory: PanelFactory = Rc::new({
        let active = active.clone();
        let loading = loading.clone();
        move |workspace, mut cx| {
            let workspace_id = workspace.entity_id();
            if !active.get() {
                return Box::pin(async {});
            }
            if let Some(future) = loading.borrow().get(&workspace_id).cloned() {
                return Box::pin(future);
            }
            let future = load(workspace.clone(), cx.clone());
            let active = active.clone();
            let weak_loading = Rc::downgrade(&loading);
            let future = async move {
                if let Some(panel) = future.await.log_err() {
                    if active.get() {
                        workspace
                            .update_in(&mut cx, |workspace, window, cx| {
                                workspace.add_panel(panel, window, cx);
                            })
                            .log_err();
                    }
                }
                if let Some(loading) = weak_loading.upgrade() {
                    loading.borrow_mut().remove(&workspace_id);
                }
            }
            .boxed_local()
            .shared();
            loading.borrow_mut().insert(workspace_id, future.clone());
            Box::pin(future)
        }
    });
    let id = {
        let mut registry = registry.borrow_mut();
        let id = registry.next_id;
        registry.next_id += 1;
        registry.factories.insert(id, factory.clone());
        id
    };
    cx.defer({
        let active = active.clone();
        move |cx| {
            if !active.get() {
                return;
            }
            for window in workspace_windows(cx) {
                window
                    .update(cx, |multi_workspace, window, cx| {
                        let workspaces: Vec<_> = multi_workspace.workspaces().cloned().collect();
                        for workspace in workspaces {
                            if workspace.read(cx).panel::<P>(cx).is_some() {
                                continue;
                            }
                            workspace.update(cx, |_, cx| {
                                let factory = factory.clone();
                                cx.spawn_in(window, async move |workspace, cx| {
                                    factory(workspace, cx.clone()).await;
                                })
                                .detach();
                            });
                        }
                    })
                    .log_err();
            }
        }
    });
    effects.effect(move |cx| {
        active.set(false);
        registry.borrow_mut().factories.remove(&id);
        for window in workspace_windows(cx) {
            window
                .update(cx, |multi_workspace, window, cx| {
                    let workspaces: Vec<_> = multi_workspace.workspaces().cloned().collect();
                    for workspace in workspaces {
                        workspace.update(cx, |workspace, cx| {
                            if let Some(panel) = workspace.panel::<P>(cx) {
                                workspace.remove_panel(&panel, window, cx);
                            }
                        });
                    }
                })
                .log_err();
        }
    });
}

/// Loads registered panels concurrently, then completes dock restoration.
pub fn initialize_panels(window: &mut Window, cx: &mut Context<Workspace>) -> Task<Result<()>> {
    let factories: Vec<_> = cx
        .try_global::<PanelFactoryRegistry>()
        .map(|registry| registry.0.borrow().factories.values().cloned().collect())
        .unwrap_or_default();
    cx.spawn_in(window, async move |workspace, cx| {
        futures::future::join_all(
            factories
                .into_iter()
                .map(|factory| factory(workspace.clone(), cx.clone())),
        )
        .await;
        workspace.update(cx, |workspace, cx| workspace.finish_dock_restoration(cx))?;
        Ok(())
    })
}

/// Ensures active modals of type `M` across all workspace windows are dismissed when `effects`
/// is disposed.
pub fn retain_workspace_modal<M: ModalView>(effects: &mut EffectScope) {
    effects.effect(|cx| {
        for window in workspace_windows(cx) {
            window
                .update(cx, |multi_workspace, window, cx| {
                    let workspaces: Vec<_> = multi_workspace.workspaces().cloned().collect();
                    for workspace in workspaces {
                        workspace.update(cx, |workspace, cx| {
                            if workspace.active_modal::<M>(cx).is_some() {
                                workspace.hide_modal(window, cx);
                            }
                        });
                    }
                })
                .log_err();
        }
    });
}

/// Ensures dock panels of type `P` across all workspace windows are closed when `effects` is
/// disposed.
pub fn retain_workspace_panel<P: Panel>(effects: &mut EffectScope) {
    effects.effect(|cx| {
        for window in workspace_windows(cx) {
            window
                .update(cx, |multi_workspace, window, cx| {
                    let workspaces: Vec<_> = multi_workspace.workspaces().cloned().collect();
                    for workspace in workspaces {
                        workspace.update(cx, |workspace, cx| {
                            workspace.close_panel::<P>(window, cx);
                        });
                    }
                })
                .log_err();
        }
    });
}

/// Ensures pane items of type `I` across all workspace panes (plus any `extra_panes` such as
/// docked panel panes) are closed when `effects` is disposed.
pub fn retain_pane_items<I: Item>(
    effects: &mut EffectScope,
    extra_panes: impl Fn(&Workspace, &App) -> Vec<Entity<Pane>> + 'static,
) {
    effects.effect(move |cx| {
        for window in workspace_windows(cx) {
            window
                .update(cx, |multi_workspace, window, cx| {
                    let workspaces: Vec<_> = multi_workspace.workspaces().cloned().collect();
                    for workspace in workspaces {
                        workspace.update(cx, |workspace, cx| {
                            let mut panes = workspace.panes().to_vec();
                            panes.extend(extra_panes(workspace, cx));
                            for pane in panes {
                                pane.update(cx, |pane, cx| {
                                    let matching_ids: HashSet<EntityId> = pane
                                        .items_of_type::<I>()
                                        .map(|item| item.entity_id())
                                        .collect();
                                    if !matching_ids.is_empty() {
                                        pane.close_items(window, cx, SaveIntent::Skip, &|id| {
                                            matching_ids.contains(&id)
                                        })
                                        .detach_and_log_err(cx);
                                    }
                                });
                            }
                        });
                    }
                })
                .log_err();
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use moon_kernel::{
        Plugin, PluginContext, PluginId, PluginManifest, verify_plugin_reversibility,
    };
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    #[gpui::test]
    fn panel_registrations_are_removed_with_their_effect_scopes(cx: &mut TestAppContext) {
        let mut first = EffectScope::default();
        let mut second = EffectScope::default();
        cx.update(|cx| {
            register_panel::<workspace::dock::test::TestPanel, _, _>(
                &mut first,
                cx,
                |_, _| async { Err(anyhow::anyhow!("unused test loader")) },
            );
            register_panel::<workspace::dock::test::TestPanel, _, _>(
                &mut second,
                cx,
                |_, _| async { Err(anyhow::anyhow!("unused test loader")) },
            );
            assert_eq!(
                cx.global::<PanelFactoryRegistry>()
                    .0
                    .borrow()
                    .factories
                    .len(),
                2
            );
            first.dispose(cx);
            assert_eq!(
                cx.global::<PanelFactoryRegistry>()
                    .0
                    .borrow()
                    .factories
                    .len(),
                1
            );
            second.dispose(cx);
            assert!(
                cx.global::<PanelFactoryRegistry>()
                    .0
                    .borrow()
                    .factories
                    .is_empty()
            );
        });
    }

    struct QuitGuardPlugin {
        id: &'static str,
        message: &'static str,
    }

    impl Plugin for QuitGuardPlugin {
        fn manifest(&self) -> PluginManifest {
            PluginManifest::new(
                PluginId::new_static(self.id),
                SharedString::new_static(self.id),
            )
        }

        fn activate(&self, plugin_context: &mut PluginContext<'_>, cx: &mut App) -> Result<()> {
            let message = self.message;
            register_quit_guard(plugin_context.effects(), cx, move |_| {
                Some(message.to_owned())
            });
            Ok(())
        }
    }

    struct ActivityPlugin {
        id: &'static str,
        activity: AgentActivity,
    }

    impl Plugin for ActivityPlugin {
        fn manifest(&self) -> PluginManifest {
            PluginManifest::new(
                PluginId::new_static(self.id),
                SharedString::new_static(self.id),
            )
        }

        fn activate(&self, plugin_context: &mut PluginContext<'_>, cx: &mut App) -> Result<()> {
            let activity = self.activity;
            register_agent_activity_provider(plugin_context.effects(), cx, move |_, _| {
                Some(activity)
            });
            Ok(())
        }
    }

    struct DummyTextGen {
        enabled: Arc<AtomicBool>,
    }

    impl TextGenerationService for DummyTextGen {
        fn is_enabled(&self, _cx: &App) -> bool {
            self.enabled.load(Ordering::SeqCst)
        }

        fn commit_message_instructions(&self, _cx: &App) -> Option<String> {
            Some("Keep it concise".to_owned())
        }

        fn commit_message_agent_label(&self, _cx: &App) -> Option<SharedString> {
            Some(SharedString::new_static("DummyAgent"))
        }

        fn commit_message_menu(
            &self,
            _languages: Arc<LanguageRegistry>,
            _window: &mut Window,
            _cx: &mut App,
        ) -> Option<Entity<ContextMenu>> {
            None
        }

        fn generate_commit_message(
            &self,
            _prompt: String,
            _work_directory: PathBuf,
            _languages: Arc<LanguageRegistry>,
            _cx: &mut App,
        ) -> Task<Result<String>> {
            Task::ready(Ok("Summary".to_owned()))
        }
    }

    struct TextGenPlugin {
        enabled: Arc<AtomicBool>,
    }

    impl Plugin for TextGenPlugin {
        fn manifest(&self) -> PluginManifest {
            PluginManifest::new(
                PluginId::new_static("test.text_gen"),
                SharedString::new_static("Test Text Gen"),
            )
            .provides_shared(&TEXT_GENERATION_SERVICE)
        }

        fn activate(&self, plugin_context: &mut PluginContext<'_>, _cx: &mut App) -> Result<()> {
            plugin_context.provide_shared(
                &TEXT_GENERATION_SERVICE,
                Arc::new(DummyTextGen {
                    enabled: self.enabled.clone(),
                }),
            )?;
            Ok(())
        }
    }

    #[gpui::test]
    fn multiple_quit_guards_compose_and_unwind_independently(cx: &mut TestAppContext) {
        let registry = cx.update(moon_kernel::init);
        registry
            .register(QuitGuardPlugin {
                id: "test.quit_a",
                message: "Agent running",
            })
            .unwrap();
        registry
            .register(QuitGuardPlugin {
                id: "test.quit_b",
                message: "Build running",
            })
            .unwrap();

        cx.update(|cx| registry.activate_all(cx)).unwrap();
        let warning = cx.update(|cx| workspace::quit_warning(cx)).unwrap();
        assert!(warning.contains("Agent running"));
        assert!(warning.contains("Build running"));

        cx.update(|cx| registry.deactivate_plugin(&PluginId::new_static("test.quit_a"), cx))
            .unwrap();
        assert_eq!(
            cx.update(|cx| workspace::quit_warning(cx)).as_deref(),
            Some("Build running")
        );

        cx.update(|cx| registry.deactivate_plugin(&PluginId::new_static("test.quit_b"), cx))
            .unwrap();
        assert_eq!(cx.update(|cx| workspace::quit_warning(cx)), None);
    }

    #[gpui::test]
    fn activity_providers_aggregate_notify_on_lifo_unload_and_reverse_cleanly(
        cx: &mut TestAppContext,
    ) {
        let registry = cx.update(moon_kernel::init);
        registry
            .register(ActivityPlugin {
                id: "test.activity_working",
                activity: AgentActivity::Working,
            })
            .unwrap();
        registry
            .register(ActivityPlugin {
                id: "test.activity_needs_input",
                activity: AgentActivity::NeedsInput,
            })
            .unwrap();

        let changes = cx.update(workspace::ensure_agent_activity_changes);
        let change_notifications = Arc::new(AtomicUsize::new(0));
        let _subscription = cx.update(|cx| {
            let change_notifications = change_notifications.clone();
            cx.observe(&changes, move |_, _| {
                change_notifications.fetch_add(1, Ordering::SeqCst);
            })
        });

        cx.update(|cx| registry.activate_all(cx)).unwrap();
        assert_eq!(
            cx.update(|cx| workspace::project_agent_activity(&[], cx)),
            Some(AgentActivity::NeedsInput)
        );

        // Deactivating the NeedsInput provider drops its subscription before firing `changes`,
        // so observers immediately see the downgraded Working activity.
        cx.update(|cx| {
            registry.deactivate_plugin(&PluginId::new_static("test.activity_needs_input"), cx)
        })
        .unwrap();
        assert_eq!(change_notifications.load(Ordering::SeqCst), 1);
        assert_eq!(
            cx.update(|cx| workspace::project_agent_activity(&[], cx)),
            Some(AgentActivity::Working)
        );

        cx.update(|cx| {
            registry.deactivate_plugin(&PluginId::new_static("test.activity_working"), cx)
        })
        .unwrap();
        assert_eq!(change_notifications.load(Ordering::SeqCst), 2);
        assert_eq!(
            cx.update(|cx| workspace::project_agent_activity(&[], cx)),
            None
        );

        cx.update(|cx| {
            verify_plugin_reversibility(
                &registry,
                &PluginId::new_static("test.activity_working"),
                |_, cx| {
                    assert_eq!(
                        workspace::project_agent_activity(&[], cx),
                        Some(AgentActivity::Working)
                    );
                    Ok(())
                },
                cx,
            )
            .unwrap();
        });
    }

    #[gpui::test]
    fn text_generation_service_resolves_only_when_active_and_enabled(cx: &mut TestAppContext) {
        let registry = cx.update(moon_kernel::init);
        let enabled = Arc::new(AtomicBool::new(true));
        registry
            .register(TextGenPlugin {
                enabled: enabled.clone(),
            })
            .unwrap();

        assert!(cx.update(|cx| text_generation_service(cx)).is_none());

        cx.update(|cx| {
            verify_plugin_reversibility(
                &registry,
                &PluginId::new_static("test.text_gen"),
                |_, cx| {
                    let service = text_generation_service(cx)
                        .ok_or_else(|| anyhow::anyhow!("missing text generation service"))?;
                    assert_eq!(
                        service.commit_message_agent_label(cx),
                        Some(SharedString::new_static("DummyAgent"))
                    );
                    enabled.store(false, Ordering::SeqCst);
                    assert!(text_generation_service(cx).is_none());
                    enabled.store(true, Ordering::SeqCst);
                    Ok(())
                },
                cx,
            )
            .unwrap();
        });

        assert!(cx.update(|cx| text_generation_service(cx)).is_none());
    }
}

#[cfg(test)]
mod v1_contract_tests {
    use super::*;

    #[gpui::test]
    fn registrations_and_scoped_notices_are_removed(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let mut scope = EffectScope::default();
            register_edge_rail(
                &mut scope,
                cx,
                EdgeRailSpec {
                    id: "rail".into(),
                    side: EdgeSide::Left,
                    width: gpui::px(44.0),
                    order: 0,
                    build: Rc::new(|_, _| panic!("rail is not rendered in this test")),
                    pending_badge: None,
                },
            );
            register_toast_anchor(&mut scope, cx, |_, _| None);
            register_center_layer(
                &mut scope,
                cx,
                CenterLayerSpec {
                    id: "layer".into(),
                    label: "Layer".into(),
                    order: 0,
                    build: Rc::new(|_, _, _| panic!("layer is not shown in this test")),
                    status: None,
                },
            );
            register_commit_guard(&mut scope, cx, |_, _| None);
            register_format_guard(&mut scope, cx, |_, _| FormatDecision::Allow);
            register_moon_bar_provider(
                &mut scope,
                cx,
                Rc::new(fakes::FakeMoonBarProvider {
                    mode: MoonBarMode::Files,
                    placeholder: "Files".into(),
                }),
            );
            post_notice_scoped(
                &mut scope,
                cx,
                Notice {
                    source: NoticeSource::Moon,
                    kind: NoticeKind::Info,
                    title: "Notice".into(),
                    body: None,
                    actions: Default::default(),
                    dedupe_key: None,
                    target: None,
                    created_at: std::time::Instant::now(),
                },
            );
            assert_eq!(workspace::center_layer::center_layers(cx).len(), 1);
            assert_eq!(edge_rails(cx).len(), 1);
            assert_eq!(
                workspace::edge_rail::total_width_on(workspace::edge_rail::EdgeSide::Left, cx),
                gpui::px(44.0)
            );
            assert_eq!(toast_anchors(cx).len(), 1);
            assert_eq!(workspace::moon_frame::toast_anchors(cx).len(), 1);
            assert_eq!(moon_bar_providers(cx).len(), 1);
            assert_eq!(with_notices(cx, |notices| notices.len()), Some(1));
            assert_eq!(
                workspace::toast_stack::notification_hub(cx)
                    .read(cx)
                    .history()
                    .len(),
                1
            );
            assert!(commit_guards(&[], cx).is_none());
            scope.dispose(cx);
            assert!(workspace::center_layer::center_layers(cx).is_empty());
            assert!(edge_rails(cx).is_empty());
            assert_eq!(
                workspace::edge_rail::total_width_on(workspace::edge_rail::EdgeSide::Left, cx),
                gpui::Pixels::ZERO
            );
            assert!(toast_anchors(cx).is_empty());
            assert!(workspace::moon_frame::toast_anchors(cx).is_empty());
            assert!(moon_bar_providers(cx).is_empty());
            assert_eq!(with_notices(cx, |notices| notices.len()), Some(0));
            assert!(
                workspace::toast_stack::notification_hub(cx)
                    .read(cx)
                    .history()
                    .is_empty()
            );
            let registry = cx.global::<V1Registry>().0.borrow();
            assert!(registry.commit.is_empty());
            assert!(registry.format.is_empty());
        });
    }

    #[test]
    fn recording_hub_tracks_posts_and_retractions() {
        let mut hub = fakes::RecordingNotificationHub::default();
        let notice = |title| Notice {
            source: NoticeSource::Moon,
            kind: NoticeKind::Info,
            title,
            body: None,
            actions: Default::default(),
            dedupe_key: None,
            target: None,
            created_at: std::time::Instant::now(),
        };
        let first = hub.post(notice("first".into()));
        let second = hub.post(notice("second".into()));
        assert_ne!(first, second);
        hub.retract(first);
        assert_eq!(hub.notices().len(), 1);
        assert_eq!(hub.notices()[&second].title.as_ref(), "second");
    }

    #[gpui::test]
    fn providers_are_removed_with_their_scope(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            let mut scope = EffectScope::default();
            let path = project::ProjectPath {
                worktree_id: settings::WorktreeId::from_usize(1),
                path: util::rel_path::RelPath::empty_arc(),
            };
            register_file_marker_provider(&mut scope, cx, |_, _| {
                Some(FileMarker::AgentConflicted {
                    agent: Some("Claude Code".into()),
                })
            });
            assert_eq!(
                file_markers(&path, cx).as_slice(),
                &[FileMarker::AgentConflicted {
                    agent: Some("Claude Code".into())
                }]
            );
            assert_eq!(
                workspace::markers::file_markers(&path, cx).as_slice(),
                &[workspace::markers::FileMarker::AgentConflicted {
                    agent: Some("Claude Code".into())
                }]
            );
            notify_file_markers_changed(vec![path.clone()], cx);
            assert_eq!(file_marker_changes(cx).read(cx).0, vec![path.clone()]);
            scope.dispose(cx);
            assert!(file_markers(&path, cx).is_empty());
            assert!(workspace::markers::file_markers(&path, cx).is_empty());
        });
    }
}

pub use moon_actions::moon_bar::MoonBarMode;

#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum FileMarker {
    /// `agent` is the display name of the agent behind the edits, when one agent made them all.
    AgentUnreviewed {
        count: u32,
        agent: Option<SharedString>,
    },
    AgentConflicted {
        agent: Option<SharedString>,
    },
}

pub struct GuardBlock {
    pub title: SharedString,
    pub detail: SharedString,
    pub primary: Box<dyn gpui::Action>,
}
#[non_exhaustive]
pub enum FormatDecision {
    Allow,
    Skip { reason: SharedString },
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EdgeSide {
    Left,
    Right,
}
pub struct EdgeRailSpec {
    pub id: SharedString,
    pub side: EdgeSide,
    pub width: gpui::Pixels,
    pub order: i32,
    pub build: Rc<dyn Fn(&mut Window, &mut App) -> gpui::AnyView>,
    pub pending_badge: Option<Rc<dyn Fn(&App) -> usize>>,
}

pub struct MoonBarQuery {
    pub text: SharedString,
    pub selection: Option<EditorSelectionRef>,
    pub active_path: Option<project::ProjectPath>,
}
pub struct EditorSelectionRef {
    pub path: project::ProjectPath,
    pub range: std::ops::Range<usize>,
}
#[non_exhaustive]
pub enum MoonBarTrailing {
    Text(SharedString),
    Marker(FileMarker),
}
#[non_exhaustive]
pub struct MoonBarItem {
    pub id: SharedString,
    pub icon: Option<ui::IconName>,
    pub label: SharedString,
    pub label_highlights: Vec<std::ops::Range<usize>>,
    pub detail: Option<SharedString>,
    pub trailing: Option<MoonBarTrailing>,
    pub group: Option<SharedString>,
}

impl MoonBarItem {
    /// Builds an item. `MoonBarItem` is `non_exhaustive`, so other crates use this
    /// constructor instead of a struct literal.
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            icon: None,
            label: label.into(),
            label_highlights: Vec::new(),
            detail: None,
            trailing: None,
            group: None,
        }
    }

    pub fn with_highlights(mut self, highlights: Vec<std::ops::Range<usize>>) -> Self {
        self.label_highlights = highlights;
        self
    }

    pub fn with_detail(mut self, detail: impl Into<SharedString>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn with_group(mut self, group: impl Into<SharedString>) -> Self {
        self.group = Some(group.into());
        self
    }

    pub fn with_icon(mut self, icon: ui::IconName) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn with_trailing(mut self, trailing: MoonBarTrailing) -> Self {
        self.trailing = Some(trailing);
        self
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ConfirmKind {
    Primary,
    Secondary,
}
pub trait MoonBarProvider: 'static {
    fn mode(&self) -> MoonBarMode;
    fn placeholder(&self) -> SharedString;
    fn query(
        &self,
        query: MoonBarQuery,
        window: &mut Window,
        cx: &mut App,
    ) -> Task<Vec<MoonBarItem>>;
    fn confirm(&self, item: &MoonBarItem, kind: ConfirmKind, window: &mut Window, cx: &mut App);
    fn render_preview(
        &self,
        _item: &MoonBarItem,
        _window: &mut Window,
        _cx: &mut App,
    ) -> Option<gpui::AnyElement> {
        None
    }
}

type MarkerProvider = Rc<dyn Fn(&project::ProjectPath, &App) -> Option<FileMarker>>;
type CommitGuard = Rc<dyn Fn(&[project::ProjectPath], &App) -> Option<GuardBlock>>;
type FormatGuard = Rc<dyn Fn(&project::ProjectPath, &App) -> FormatDecision>;
type ToastAnchor = Rc<dyn Fn(&Window, &App) -> Option<gpui::Bounds<gpui::Pixels>>>;
#[derive(Default)]
struct V1Entries {
    next: usize,
    markers: BTreeMap<usize, MarkerProvider>,
    commit: BTreeMap<usize, CommitGuard>,
    format: BTreeMap<usize, FormatGuard>,
    rails: BTreeMap<usize, Rc<EdgeRailSpec>>,
    anchors: BTreeMap<usize, ToastAnchor>,
    providers: BTreeMap<usize, Rc<dyn MoonBarProvider>>,
}
struct V1Registry(Rc<RefCell<V1Entries>>);
impl Global for V1Registry {}
fn v1_registry(cx: &mut App) -> Rc<RefCell<V1Entries>> {
    if let Some(registry) = cx.try_global::<V1Registry>() {
        return registry.0.clone();
    }
    let entries = Rc::new(RefCell::new(V1Entries::default()));
    cx.set_global(V1Registry(entries.clone()));
    entries
}
macro_rules! register_v1 {
    ($effects:expr, $cx:expr, $field:ident, $value:expr) => {{
        let registry = v1_registry($cx);
        let id = {
            let mut entries = registry.borrow_mut();
            let id = entries.next;
            entries.next += 1;
            entries.$field.insert(id, $value);
            id
        };
        $effects.effect(move |_| {
            registry.borrow_mut().$field.remove(&id);
        });
    }};
}
pub fn register_edge_rail(effects: &mut EffectScope, cx: &mut App, spec: EdgeRailSpec) {
    let spec = Rc::new(spec);
    let ws_side = match spec.side {
        EdgeSide::Left => workspace::edge_rail::EdgeSide::Left,
        EdgeSide::Right => workspace::edge_rail::EdgeSide::Right,
    };
    let ws_spec = workspace::edge_rail::EdgeRailSpec {
        id: spec.id.clone(),
        side: ws_side,
        width: spec.width,
        order: spec.order,
        build: spec.build.clone(),
        pending_badge: spec.pending_badge.clone(),
    };
    effects.effect(|cx| workspace::edge_rail::notify_edge_rails_changed(cx));
    let ws_sub = workspace::edge_rail::register_edge_rail(cx, ws_spec);
    effects.retain_subscription(ws_sub);
    register_v1!(effects, cx, rails, spec);
}
pub fn edge_rails(cx: &App) -> Vec<Rc<EdgeRailSpec>> {
    cx.try_global::<V1Registry>()
        .map(|r| r.0.borrow().rails.values().cloned().collect())
        .unwrap_or_default()
}
pub use workspace::center_layer::{CenterLayerSpec, LayerStatus, notify_center_layers_changed};

/// Registers a layer that covers the docks and panes, until `effects` is disposed.
pub fn register_center_layer(effects: &mut EffectScope, cx: &mut App, spec: CenterLayerSpec) {
    effects.effect(notify_center_layers_changed);
    let subscription = workspace::center_layer::register_center_layer(cx, spec);
    effects.retain_subscription(subscription);
}
pub fn register_toast_anchor(
    effects: &mut EffectScope,
    cx: &mut App,
    anchor: impl Fn(&Window, &App) -> Option<gpui::Bounds<gpui::Pixels>> + 'static,
) {
    let anchor: ToastAnchor = Rc::new(anchor);
    effects.effect(|cx| workspace::moon_frame::notify_toast_anchors_changed(cx));
    let ws_anchor = anchor.clone();
    let ws_sub =
        workspace::moon_frame::register_toast_anchor(cx, move |window, cx| ws_anchor(window, cx));
    effects.retain_subscription(ws_sub);
    register_v1!(effects, cx, anchors, anchor);
}
pub fn toast_anchors(cx: &App) -> Vec<ToastAnchor> {
    cx.try_global::<V1Registry>()
        .map(|r| r.0.borrow().anchors.values().cloned().collect())
        .unwrap_or_default()
}
pub fn register_file_marker_provider(
    effects: &mut EffectScope,
    cx: &mut App,
    provider: impl Fn(&project::ProjectPath, &App) -> Option<FileMarker> + 'static,
) {
    let provider: MarkerProvider = Rc::new(provider);
    let ws_provider = provider.clone();
    let ws_sub = workspace::markers::register_file_marker_provider(cx, move |path, cx| {
        ws_provider(path, cx).map(|marker| match marker {
            FileMarker::AgentUnreviewed { count, agent } => {
                workspace::markers::FileMarker::AgentUnreviewed { count, agent }
            }
            FileMarker::AgentConflicted { agent } => {
                workspace::markers::FileMarker::AgentConflicted { agent }
            }
        })
    });
    effects.effect(|cx| workspace::markers::notify_file_markers_changed(Vec::new(), cx));
    effects.retain_subscription(ws_sub);
    register_v1!(effects, cx, markers, provider);
}
pub fn file_markers(path: &project::ProjectPath, cx: &App) -> smallvec::SmallVec<[FileMarker; 2]> {
    let providers: Vec<_> = cx
        .try_global::<V1Registry>()
        .map(|r| r.0.borrow().markers.values().cloned().collect())
        .unwrap_or_default();
    providers
        .into_iter()
        .filter_map(|provider| provider(path, cx))
        .collect()
}
pub fn register_commit_guard(
    effects: &mut EffectScope,
    cx: &mut App,
    guard: impl Fn(&[project::ProjectPath], &App) -> Option<GuardBlock> + 'static,
) {
    register_v1!(effects, cx, commit, Rc::new(guard));
}
pub fn commit_guards(paths: &[project::ProjectPath], cx: &App) -> Option<GuardBlock> {
    let guards: Vec<_> = cx
        .try_global::<V1Registry>()
        .map(|r| r.0.borrow().commit.values().cloned().collect())
        .unwrap_or_default();
    guards.into_iter().find_map(|guard| guard(paths, cx))
}
pub fn register_format_guard(
    effects: &mut EffectScope,
    cx: &mut App,
    guard: impl Fn(&project::ProjectPath, &App) -> FormatDecision + 'static,
) {
    register_v1!(effects, cx, format, Rc::new(guard));
}
pub fn format_guards(path: &project::ProjectPath, cx: &App) -> FormatDecision {
    let guards: Vec<_> = cx
        .try_global::<V1Registry>()
        .map(|r| r.0.borrow().format.values().cloned().collect())
        .unwrap_or_default();
    guards
        .into_iter()
        .map(|guard| guard(path, cx))
        .find(|decision| matches!(decision, FormatDecision::Skip { .. }))
        .unwrap_or(FormatDecision::Allow)
}
pub fn register_moon_bar_provider(
    effects: &mut EffectScope,
    cx: &mut App,
    provider: Rc<dyn MoonBarProvider>,
) {
    register_v1!(effects, cx, providers, provider);
}
pub fn moon_bar_providers(cx: &App) -> Vec<Rc<dyn MoonBarProvider>> {
    cx.try_global::<V1Registry>()
        .map(|r| r.0.borrow().providers.values().cloned().collect())
        .unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NoticeId(u64);
#[non_exhaustive]
pub enum NoticeSource {
    Moon,
    Provider {
        id: SharedString,
        display: SharedString,
        icon: ui::IconName,
    },
    Lsp {
        name: SharedString,
    },
    Update,
    Git,
}
#[non_exhaustive]
pub enum NoticeKind {
    Info,
    Success,
    Warning,
    Error,
    AgentDone,
    AgentNeedsYou,
    AgentError,
    Progress { fraction: Option<f32> },
}
#[non_exhaustive]
pub enum NoticeActionStyle {
    PrimaryHuman,
    Secondary,
    Ghost,
    DangerGhost,
}
pub struct NoticeAction {
    pub label: SharedString,
    pub action: Box<dyn gpui::Action>,
    pub style: NoticeActionStyle,
    pub keybinding_context: Option<&'static str>,
}
#[non_exhaustive]
pub enum NoticeTarget {
    Session {
        session_id: String,
        tool_use_id: Option<String>,
    },
}
pub struct Notice {
    pub source: NoticeSource,
    pub kind: NoticeKind,
    pub title: SharedString,
    pub body: Option<SharedString>,
    pub actions: smallvec::SmallVec<[NoticeAction; 2]>,
    pub dedupe_key: Option<SharedString>,
    pub target: Option<NoticeTarget>,
    pub created_at: std::time::Instant,
}
#[derive(Default)]
struct NoticeRegistry {
    next: u64,
    notices: BTreeMap<NoticeId, Notice>,
    hub_ids: BTreeMap<NoticeId, workspace::toast_stack::moon_notify::NoticeId>,
}
impl Global for NoticeRegistry {}

fn to_hub_notice(notice: &Notice) -> workspace::toast_stack::moon_notify::Notice {
    use workspace::toast_stack::moon_notify as hub;
    let source = match &notice.source {
        NoticeSource::Moon => hub::NoticeSource::Moon,
        NoticeSource::Provider { id, display, icon } => hub::NoticeSource::Provider {
            id: id.clone(),
            display: display.clone(),
            icon: *icon,
        },
        NoticeSource::Lsp { name } => hub::NoticeSource::Lsp { name: name.clone() },
        NoticeSource::Update => hub::NoticeSource::Update,
        NoticeSource::Git => hub::NoticeSource::Git,
    };
    let kind = match notice.kind {
        NoticeKind::Info => hub::NoticeKind::Info,
        NoticeKind::Success => hub::NoticeKind::Success,
        NoticeKind::Warning => hub::NoticeKind::Warning,
        NoticeKind::Error => hub::NoticeKind::Error,
        NoticeKind::AgentDone => hub::NoticeKind::AgentDone,
        NoticeKind::AgentNeedsYou => hub::NoticeKind::AgentNeedsYou,
        NoticeKind::AgentError => hub::NoticeKind::AgentError,
        NoticeKind::Progress { fraction } => hub::NoticeKind::Progress { fraction },
    };
    let actions = notice
        .actions
        .iter()
        .map(|entry| hub::NoticeAction {
            label: entry.label.clone(),
            action: entry.action.boxed_clone(),
            style: match entry.style {
                NoticeActionStyle::PrimaryHuman => hub::NoticeActionStyle::PrimaryHuman,
                NoticeActionStyle::Secondary => hub::NoticeActionStyle::Secondary,
                NoticeActionStyle::Ghost => hub::NoticeActionStyle::Ghost,
                NoticeActionStyle::DangerGhost => hub::NoticeActionStyle::DangerGhost,
            },
            keybinding_context: entry.keybinding_context,
        })
        .collect();
    let target = notice.target.as_ref().map(|target| match target {
        NoticeTarget::Session {
            session_id,
            tool_use_id,
        } => hub::NoticeTarget::Session {
            session_id: SharedString::from(session_id.clone()),
            tool_use_id: tool_use_id.clone().map(SharedString::from),
        },
    });
    hub::Notice {
        source,
        kind,
        title: notice.title.clone(),
        body: notice.body.clone(),
        actions,
        dedupe_key: notice.dedupe_key.clone(),
        target,
        created_at: notice.created_at,
    }
}

pub fn post_notice(cx: &mut App, notice: Notice) -> NoticeId {
    let hub_notice = to_hub_notice(&notice);
    let hub_id = workspace::toast_stack::post_notice(cx, hub_notice);
    if cx.try_global::<NoticeRegistry>().is_none() {
        cx.set_global(NoticeRegistry::default());
    }
    cx.update_global::<NoticeRegistry, _>(|registry, _| {
        let id = NoticeId(registry.next);
        registry.next += 1;
        registry.notices.insert(id, notice);
        registry.hub_ids.insert(id, hub_id);
        id
    })
}
pub fn retract_notice(cx: &mut App, id: NoticeId) {
    let hub_id = if cx.try_global::<NoticeRegistry>().is_some() {
        cx.update_global::<NoticeRegistry, _>(|registry, _| {
            registry.notices.remove(&id);
            registry.hub_ids.remove(&id)
        })
    } else {
        None
    };
    if let Some(hub_id) = hub_id {
        workspace::toast_stack::retract_notice(cx, hub_id);
    }
}
pub fn post_notice_scoped(effects: &mut EffectScope, cx: &mut App, notice: Notice) -> NoticeId {
    let id = post_notice(cx, notice);
    effects.effect(move |cx| retract_notice(cx, id));
    id
}

pub struct FileMarkerChanges(pub Vec<project::ProjectPath>);
struct FileMarkerChangeRegistry(Entity<FileMarkerChanges>);
impl Global for FileMarkerChangeRegistry {}
pub fn file_marker_changes(cx: &mut App) -> Entity<FileMarkerChanges> {
    if let Some(registry) = cx.try_global::<FileMarkerChangeRegistry>() {
        return registry.0.clone();
    }
    let changes = cx.new(|_| FileMarkerChanges(Vec::new()));
    cx.set_global(FileMarkerChangeRegistry(changes.clone()));
    changes
}
pub fn notify_file_markers_changed(paths: Vec<project::ProjectPath>, cx: &mut App) {
    workspace::markers::notify_file_markers_changed(paths.clone(), cx);
    file_marker_changes(cx).update(cx, |changes, cx| {
        changes.0 = paths;
        cx.notify();
    });
}

pub fn with_notices<R>(cx: &App, read: impl FnOnce(&BTreeMap<NoticeId, Notice>) -> R) -> Option<R> {
    cx.try_global::<NoticeRegistry>()
        .map(|registry| read(&registry.notices))
}

#[cfg(any(test, feature = "test-support"))]
pub mod fakes {
    use super::*;

    #[derive(Default)]
    pub struct RecordingNotificationHub {
        notices: BTreeMap<NoticeId, Notice>,
        next: u64,
    }

    impl RecordingNotificationHub {
        pub fn post(&mut self, notice: Notice) -> NoticeId {
            let id = NoticeId(self.next);
            self.next += 1;
            self.notices.insert(id, notice);
            id
        }

        pub fn retract(&mut self, id: NoticeId) {
            self.notices.remove(&id);
        }

        pub fn notices(&self) -> &BTreeMap<NoticeId, Notice> {
            &self.notices
        }
    }

    pub struct FakeMoonBarProvider {
        pub mode: MoonBarMode,
        pub placeholder: SharedString,
    }
    impl MoonBarProvider for FakeMoonBarProvider {
        fn mode(&self) -> MoonBarMode {
            self.mode.clone()
        }
        fn placeholder(&self) -> SharedString {
            self.placeholder.clone()
        }
        fn query(
            &self,
            _query: MoonBarQuery,
            _window: &mut Window,
            _cx: &mut App,
        ) -> Task<Vec<MoonBarItem>> {
            Task::ready(Vec::new())
        }
        fn confirm(
            &self,
            _item: &MoonBarItem,
            _kind: ConfirmKind,
            _window: &mut Window,
            _cx: &mut App,
        ) {
        }
    }
}
