
#[cfg(test)]
mod eval_check {
    use super::*;
    use crate::{Context, Render, TestAppContext, canvas, div, prelude::*, px, size};
    use std::{cell::RefCell, rc::Rc, time::Duration};

    struct CheckView {
        deltas: Rc<RefCell<Vec<f32>>>,
        opacities: Rc<RefCell<Vec<f32>>>,
    }

    impl Render for CheckView {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (deltas, opacities) = (self.deltas.clone(), self.opacities.clone());
            let paint = canvas(
                |_, _, _| {},
                move |_, _, window, _| opacities.borrow_mut().push(window.element_opacity()),
            );
            div().size_full().child(
                div().size_full().child(paint.size_full()).with_animation(
                    "once",
                    Animation::new(Duration::from_millis(400)),
                    move |this, delta| {
                        deltas.borrow_mut().push(delta);
                        this
                    },
                ),
            )
        }
    }

    fn next_frame(window: &crate::WindowHandle<CheckView>, cx: &mut TestAppContext) -> usize {
        window
            .update(cx, |_, window, cx| {
                let callbacks = window.next_frame_callbacks.take();
                let count = callbacks.len();
                for callback in callbacks {
                    callback(window, cx);
                }
                count
            })
            .unwrap()
    }

    #[gpui::test]
    fn the_end_state_fades_in(cx: &mut TestAppContext) {
        assert_eq!(crate::REDUCED_MOTION_CROSSFADE, Duration::from_millis(120));
        cx.update(|cx| cx.set_reduce_motion(true));
        let deltas = Rc::new(RefCell::new(Vec::new()));
        let opacities = Rc::new(RefCell::new(Vec::new()));
        let window = cx.open_window(size(px(100.), px(100.)), {
            let (deltas, opacities) = (deltas.clone(), opacities.clone());
            move |_, _| CheckView { deltas, opacities }
        });
        cx.run_until_parked();
        assert_eq!(opacities.borrow().last(), Some(&0.0));
        cx.executor().advance_clock(Duration::from_millis(60));
        assert_eq!(next_frame(&window, cx), 1);
        cx.run_until_parked();
        assert!((opacities.borrow().last().unwrap() - 0.5).abs() < 1e-3);
        cx.executor().advance_clock(Duration::from_millis(120));
        assert_eq!(next_frame(&window, cx), 1);
        cx.run_until_parked();
        assert_eq!(opacities.borrow().last(), Some(&1.0));
        assert_eq!(next_frame(&window, cx), 0);
        assert!(deltas.borrow().iter().all(|delta| *delta == 1.0));
    }
}
