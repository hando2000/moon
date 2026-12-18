use gpui::{AnyElement, App, AvailableSpace, Pixels, Point, Window, div, point, prelude::*, px};
use std::time::Duration;
use theme::ActiveTheme;

use crate::{Editor, display_map::ToDisplayPoint, element::PositionMap};

use crate::hunk_source::AGENT_CURSOR_LIFETIME;

fn label_opacity(age: Duration, distance: u32) -> Option<f32> {
    (age < AGENT_CURSOR_LIFETIME).then_some(if distance < 2 { 0.4 } else { 1. })
}

fn label_left(end: Pixels, width: Pixels, right: Pixels) -> Pixels {
    (end + px(8.)).min(right - width)
}

pub(crate) struct Label {
    pub element: AnyElement,
    pub row: crate::DisplayRow,
    pub width: Pixels,
    pub text_right: Option<Pixels>,
}

pub(crate) fn layout(
    editor: &gpui::Entity<Editor>,
    snapshot: &crate::EditorSnapshot,
    rows: std::ops::Range<crate::DisplayRow>,
    available: Pixels,
    line_height: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Option<Label> {
    let editor = editor.read(cx);
    if !editor.mode().is_full() {
        return None;
    }
    let app = &*cx;
    let sources = editor.external_hunk_sources();
    let (cursor, row) = editor
        .buffer()
        .read(cx)
        .all_buffers_iter()
        .flat_map(|buffer| {
            sources
                .iter()
                .filter_map(move |source| source.agent_cursor(&buffer, app))
        })
        .filter_map(|cursor| {
            let anchor = snapshot
                .buffer_snapshot()
                .anchor_in_excerpt(cursor.anchor)?;
            let row = anchor.to_display_point(&snapshot.display_snapshot).row();
            rows.contains(&row).then_some((cursor, row))
        })
        .max_by_key(|(cursor, _)| cursor.at)?;
    let human = editor
        .selections
        .newest_anchor()
        .head()
        .to_display_point(&snapshot.display_snapshot)
        .row();
    let opacity = label_opacity(cursor.at.elapsed(), row.0.abs_diff(human.0))?;
    if available < px(20.) {
        return None;
    }
    let colors = cx.theme().moon();
    let mut label = div()
        .px_1()
        .max_w(available.min(px(140.)))
        .truncate()
        .rounded_sm()
        .text_size(line_height * 0.65)
        .line_height(line_height)
        .bg(colors.agent_cursor)
        .text_color(colors.text_on_agent)
        .opacity(opacity)
        .child(cursor.name)
        .into_any_element();
    let size = label.layout_as_root(AvailableSpace::min_size(), window, cx);
    Some(Label {
        element: label,
        row,
        width: size.width,
        text_right: None,
    })
}

pub(crate) fn prepaint(
    mut label: Label,
    map: &PositionMap,
    origin: Point<Pixels>,
    right_margin: Pixels,
    window: &mut Window,
    cx: &mut App,
) -> Option<Label> {
    let row = label.row;
    let line = map
        .line_layouts
        .get(row.0.checked_sub(map.visible_row_range.start.0)? as usize)?;
    let bounds = map.text_hitbox.bounds;
    let end = origin.x + line.width - Pixels::from(map.scroll_pixel_position.x);
    let right = bounds.right() - right_margin;

    let x = label_left(end, label.width, right).max(bounds.left());
    let y = origin.y + map.line_height * row.0 as f32 - Pixels::from(map.scroll_pixel_position.y);
    window.with_absolute_element_offset(point(x, y), |window| label.element.prepaint(window, cx));
    label.text_right = (x < end + px(8.)).then_some((x - px(8.)).max(bounds.left()));
    Some(label)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agent_label_fades_near_selection_and_expires() {
        assert_eq!(label_opacity(Duration::ZERO, 0), Some(0.4));
        assert_eq!(label_opacity(Duration::from_millis(1499), 1), Some(0.4));
        assert_eq!(label_opacity(Duration::ZERO, 2), Some(1.));
        assert_eq!(label_opacity(Duration::from_millis(1500), 3), None);
    }

    #[test]
    fn agent_label_leaves_eight_pixels_or_uses_right_margin() {
        assert_eq!(label_left(px(20.), px(40.), px(100.)), px(28.));
        assert_eq!(label_left(px(200.), px(40.), px(100.)), px(60.));
    }
}
