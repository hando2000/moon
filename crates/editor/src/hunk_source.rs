use std::{cell::RefCell, collections::BTreeMap, ops::Range, rc::Rc};

use gpui::{AnyElement, App, Context, Entity, SharedString, Subscription, Window};
use language::Buffer;
use text::Anchor;

use crate::Editor;

pub trait ExternalHunkSource: 'static {
    fn hunks_in(
        &self,
        buffer: &Entity<Buffer>,
        range: Range<Anchor>,
        cx: &App,
    ) -> Vec<ExternalHunk>;
    fn render_controls(
        &self,
        hunk: &ExternalHunk,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<AnyElement>;
}

#[derive(Clone, Debug)]
pub struct HunkStyle {
    pub rail_color_token: SharedString,
    pub background_color_token: SharedString,
    pub fade: f32,
}

#[derive(Clone, Debug)]
pub struct ExternalHunk {
    pub range: Range<Anchor>,
    pub style: HunkStyle,
    pub key_context: &'static str,
}

#[derive(Default)]
pub(crate) struct HunkSources {
    next_id: u64,
    sources: Rc<RefCell<BTreeMap<u64, Rc<dyn ExternalHunkSource>>>>,
}

impl HunkSources {
    fn insert(&mut self, source: Rc<dyn ExternalHunkSource>) -> Subscription {
        let id = self.next_id;
        self.next_id += 1;
        self.sources.borrow_mut().insert(id, source);
        let sources = Rc::downgrade(&self.sources);
        Subscription::new(move || {
            if let Some(sources) = sources.upgrade() {
                sources.borrow_mut().remove(&id);
            }
        })
    }
}

impl Editor {
    pub fn add_external_hunk_source(
        &mut self,
        source: Rc<dyn ExternalHunkSource>,
        cx: &mut Context<Self>,
    ) -> Subscription {
        let subscription = self.external_hunk_sources.insert(source);
        cx.notify();
        subscription
    }

    pub fn external_hunk_sources(&self) -> Vec<Rc<dyn ExternalHunkSource>> {
        self.external_hunk_sources
            .sources
            .borrow()
            .values()
            .cloned()
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct EmptySource;
    impl ExternalHunkSource for EmptySource {
        fn hunks_in(
            &self,
            _buffer: &Entity<Buffer>,
            _range: Range<Anchor>,
            _cx: &App,
        ) -> Vec<ExternalHunk> {
            Vec::new()
        }
        fn render_controls(
            &self,
            _hunk: &ExternalHunk,
            _window: &mut Window,
            _cx: &mut App,
        ) -> Option<AnyElement> {
            None
        }
    }

    #[test]
    fn source_registration_lasts_until_subscription_drops() {
        let mut sources = HunkSources::default();
        let first = sources.insert(Rc::new(EmptySource));
        let second = sources.insert(Rc::new(EmptySource));
        assert_eq!(sources.sources.borrow().len(), 2);
        drop(first);
        assert_eq!(sources.sources.borrow().len(), 1);
        drop(second);
        assert!(sources.sources.borrow().is_empty());
    }

    #[test]
    fn subscription_can_outlive_sources() {
        let subscription = HunkSources::default().insert(Rc::new(EmptySource));
        drop(subscription);
    }
}
