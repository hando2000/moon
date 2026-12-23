
#[cfg(test)]
mod eval_check {
    use crate::{DisplaySize, DisplayText};
    use gpui::{IntoElement, ParentElement as _, Render, Window, div};

    #[test]
    fn the_sizes_match_the_design() {
        for (size, font, line, italic) in [
            (DisplaySize::XLarge, 56.0, 64.0, false),
            (DisplaySize::Large, 40.0, 48.0, false),
            (DisplaySize::Medium, 28.0, 36.0, true),
        ] {
            assert_eq!((size.font_px(), size.line_px(), size.italic()), (font, line, italic));
        }
    }

    struct Titles;

    impl Render for Titles {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            div()
                .child(DisplayText::new("Large"))
                .child(DisplayText::new("Medium").size(DisplaySize::Medium).italic(false))
        }
    }

    #[gpui::test]
    fn titles_can_be_drawn(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| theme::init(theme::LoadThemes::JustBase, cx));
        cx.add_window(|_, _| Titles);
        cx.run_until_parked();
    }
}
