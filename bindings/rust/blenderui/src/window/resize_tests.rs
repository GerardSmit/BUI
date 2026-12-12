use super::*;
use crate::prelude::{body, canvas_with, div, style, ParentElement, Styled};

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

struct DensityProbe;

impl Render for DensityProbe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        body().m_0()
            .child(style().child("
                #probe { width: 80px; height: 20px }
                @media (min-resolution: 1.5dppx) { #probe { width: 160px } }
            "))
            .child(div().id("probe"))
    }
}

#[test]
fn kit_reports_a_scale_change_even_at_the_same_pixel_size() {
    Application::headless().run(|cx| {
        let win = cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| DensityProbe)).unwrap();
        cx.draw_damage(win.id);
        let w = cx.window(win.id).unwrap();
        let (width, height) = w.phys;
        // SAFETY: this test owns the UI thread and the window's raster already exists.
        // Restore the kit scale before inspecting the configure events from the render.
        unsafe {
            let original = sys::BK_scale();
            sys::BK_set_scale(if original == 1.5 { 1.0 } else { 1.5 });
            sys::BK_render(w.ctx, w.raster, width, height, 0);
            sys::BK_set_scale(original);
        }
        let event = std::iter::from_fn(queue_pop)
            .find(|e| e.node == w.canvas && e.kind == sys::BK_EV_CONFIGURE)
            .expect("the logical size changed even though the canvas has the same pixel bounds");
        assert_eq!((event.a as i32, event.b as i32), (width, height));
    });
}

#[test]
fn scale_changes_update_the_viewport_and_resolution_queries_per_window() {
    Application::headless().run(|cx| {
        let open = |cx: &mut App| {
            cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| DensityProbe)).unwrap().id
        };
        let moving = open(cx);
        let fixed = open(cx);
        cx.with_window(fixed.0, |w, app| w.configure((600, 300), 1.25, app)).unwrap();
        for (physical, scale, logical, width) in [
            ((600, 300), 1.0, (600.0, 300.0), 80.0),
            ((600, 300), 1.5, (400.0, 200.0), 160.0),
            ((600, 300), 1.0, (600.0, 300.0), 80.0),
            // Same logical viewport as before, but the media query must still change.
            ((900, 450), 1.5, (600.0, 300.0), 160.0),
        ] {
            cx.with_window(moving.0, |w, app| {
                w.configure(physical, scale, app);
                assert_eq!(w.viewport(), logical);
                assert_eq!(w.bounds_of("probe").unwrap().size.width, width);
            }).unwrap();
            cx.with_window(fixed.0, |w, app| {
                w.rebuild(app);
                assert_eq!(w.viewport(), (480.0, 240.0));
                assert_eq!(w.bounds_of("probe").unwrap().size.width, 80.0);
            }).unwrap();
        }
    });
}
