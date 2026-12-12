use super::*;
use crate::prelude::{body, canvas_with, ParentElement, Styled};

#[derive(Default)]
struct Panel {
    renders: usize,
    painted_width: Cell<Option<f32>>,
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.renders += 1;
        let measured = window.bounds_of("panel").map(|b| b.size.width);
        let panel = cx.entity();
        body().m_0().child(
            canvas_with(move |_, _, app| panel.read(app).painted_width.set(measured))
                .id("panel").w_full().h(px(20.0)),
        )
    }
}

#[test]
fn each_resize_paints_with_current_bounds_before_dispatch_returns() {
    Application::headless().run(|cx| {
        let win = cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Panel::default())).unwrap();
        cx.draw_damage(win.id);
        cx.with_window(win.id.0, |w, app| {
            // No flush or timer between events: a drag can keep changing size before either runs.
            for (width, height) in [(400, 200), (640, 280), (320, 180), (320, 180), (0, 180), (320, 0)] {
                let panel = win.root().read(app);
                let before = panel.renders;
                let previous = w.phys;
                panel.painted_width.set(None);
                w.dispatch(RawEvent {
                    window: w.id, node: w.canvas, kind: sys::BK_EV_CONFIGURE, text: String::new(),
                    a: f64::from(width), b: f64::from(height),
                }, app);
                let panel = win.root().read(app);
                if width == 0 || height == 0 || (width, height) == previous {
                    assert_eq!(w.phys, previous);
                    assert_eq!(panel.renders, before);
                } else {
                    assert_eq!(w.phys, (width, height));
                    let painted = panel.painted_width.get().expect("the resize painted the panel");
                    assert!((painted - w.viewport().0).abs() < 1.0, "stale panel width {painted} at {width}px");
                }
            }
        }).unwrap();
    });
}
