use std::rc::Rc;

use agent_spi::{AgentProfileId, SessionDirectory, SessionDirectoryEvent, SessionTarget};
use gpui::{App, Context, Entity, IntoElement, Render, SharedString, Subscription, Window};
use settings::Settings as _;

use crate::{AgentChatSettings, session::AgentStore};

use super::model::{self, ProviderEntry};
use super::scene::{self, OrbitRailHandlers, OrbitRailItem, OrbitRailScene};

pub(crate) struct OrbitRail {
    directory: Entity<SessionDirectory>,
    _subscriptions: Vec<Subscription>,
}

impl OrbitRail {
    pub(crate) fn new(directory: Entity<SessionDirectory>, cx: &mut Context<Self>) -> Self {
        let sessions = cx.subscribe(
            &directory,
            |_rail, _directory, _event: &SessionDirectoryEvent, cx| {
                cx.notify();
            },
        );
        let provider_status = agent_spi::ensure_provider_status_changes(cx);
        let availability = cx.observe(&provider_status, |_rail, _changes, cx| cx.notify());
        Self {
            directory,
            _subscriptions: vec![sessions, availability],
        }
    }
}

/// The providers the rail offers, in registry order, each with its state before any session.
fn rail_providers(cx: &App) -> Vec<(AgentProfileId, scene::OrbitAvatarState)> {
    let status = agent_spi::provider_status(cx);
    AgentChatSettings::get_global(cx)
        .visible_agents(cx)
        .into_iter()
        .filter_map(|provider| {
            let state = match &status {
                Some(status) => model::availability_state(&status.status(&provider))?,
                None => scene::OrbitAvatarState::Idle,
            };
            Some((provider, state))
        })
        .collect()
}

fn rail_sessions(directory: &Entity<SessionDirectory>, cx: &App) -> Vec<model::RailEntry> {
    let store = AgentStore::try_global(cx);
    directory
        .read(cx)
        .0
        .sessions(cx)
        .into_iter()
        .map(|summary| {
            let updated_at = store
                .as_ref()
                .and_then(|store| {
                    store
                        .read(cx)
                        .sessions_metadata()
                        .find(|metadata| metadata.id == summary.handle.0.as_ref())
                        .map(|metadata| metadata.updated_at)
                })
                .unwrap_or(0);
            model::RailEntry {
                handle: summary.handle,
                provider: summary.provider,
                phase: summary.phase,
                pending_review: summary.pending_review,
                finished_while_away: summary.finished_while_away,
                updated_at,
            }
        })
        .collect()
}

fn activate_provider(
    entry: &ProviderEntry,
    directory: &Entity<SessionDirectory>,
    window: &mut Window,
    cx: &mut App,
) {
    match &entry.target {
        Some(handle) => {
            let api = directory.read(cx).0.clone();
            api.focus(SessionTarget::Session(handle.clone()), window, cx);
        }
        None => {
            let provider = entry.provider.clone();
            super::with_workspace(window, cx, move |workspace, window, cx| {
                super::open_session_with(workspace, provider, window, cx);
            });
        }
    }
}

impl Render for OrbitRail {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let selected = super::focused_provider(window, cx).or_else(|| super::default_provider(cx));
        let entries =
            model::collapse_by_provider(&rail_providers(cx), &rail_sessions(&self.directory, cx));
        let (visible, overflow) = model::arrange_providers(entries, selected.as_ref());
        let registry = agent_spi::agent_registry(cx);
        let items = visible
            .iter()
            .map(|entry| OrbitRailItem {
                provider: SharedString::from(entry.provider.to_string()),
                name: registry.display_name(&entry.provider),
                logo: Some(model::provider_logo(&entry.provider, cx)),
                state: entry.state,
                pending_review: entry.pending_review,
                selected: selected.as_ref() == Some(&entry.provider),
            })
            .collect();
        let usage = usage_snapshot(window, cx);
        let context_fraction = usage
            .context
            .and_then(|snapshot| snapshot.fraction())
            .map(|fraction| fraction as f32);
        let usage_fraction =
            model::usage_arc_fraction(model::displayed_usage_arc(usage.quota, context_fraction));
        let rail_scene = OrbitRailScene {
            items,
            hidden: overflow.len(),
            usage_fraction,
            usage_tone: model::usage_tone(usage_fraction),
            usage_label: model::usage_tooltip(
                usage.context,
                usage.quota,
                usage.quota_label.as_deref(),
            )
            .into(),
            frozen_orbit_angle: None,
        };
        let handlers = OrbitRailHandlers {
            on_select: Some(Rc::new({
                let directory = self.directory.clone();
                move |provider: &SharedString, window: &mut Window, cx: &mut App| {
                    let Some(entry) = visible
                        .iter()
                        .find(|entry| entry.provider.to_string() == provider.as_ref())
                    else {
                        return;
                    };
                    activate_provider(entry, &directory, window, cx);
                }
            })),
            on_overflow: Some(Rc::new({
                let directory = self.directory.clone();
                move |window: &mut Window, cx: &mut App| {
                    let Some(entry) = overflow.first() else {
                        return;
                    };
                    activate_provider(entry, &directory, window, cx);
                }
            })),
            on_new_session: Some(Rc::new(|window: &mut Window, cx: &mut App| {
                super::with_workspace(window, cx, |workspace, window, cx| {
                    super::open_new_session(workspace, window, cx);
                });
            })),
        };
        scene::orbit_rail(rail_scene, handlers)
    }
}

struct UsageSnapshot {
    quota: Option<f32>,
    quota_label: Option<String>,
    context: Option<agent_spi::ContextSnapshot>,
}

fn usage_snapshot(window: &Window, cx: &App) -> UsageSnapshot {
    let store = AgentStore::try_global(cx);
    let (quota, quota_label) = store
        .as_ref()
        .and_then(|store| fullest_quota(store.read(cx), cx))
        .map(|(fraction, label)| (Some(fraction), Some(label)))
        .unwrap_or((None, None));
    let context = focused_context(window, cx);
    UsageSnapshot {
        quota,
        quota_label,
        context,
    }
}

fn fullest_quota(store: &AgentStore, cx: &App) -> Option<(f32, String)> {
    let mut fullest: Option<(f32, String)> = None;
    for kind in agent_spi::agent_registry(cx).profile_ids() {
        let Some(usage) = store
            .plan_usage(&kind)
            .and_then(|state| state.usage.as_ref())
        else {
            continue;
        };
        for window in &usage.windows {
            let fraction = window.used_fraction.clamp(0.0, 1.0);
            let replace = fullest
                .as_ref()
                .is_none_or(|(current, _)| fraction > *current);
            if replace {
                fullest = Some((fraction, window.label.clone()));
            }
        }
    }
    fullest
}

fn focused_context(window: &Window, cx: &App) -> Option<agent_spi::ContextSnapshot> {
    let id = super::focused_session_id(window, cx)?;
    let store = AgentStore::try_global(cx)?;
    let session = store.read(cx).loaded_session(&id)?;
    session.read(cx).metadata().context
}
