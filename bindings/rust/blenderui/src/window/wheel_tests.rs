use super::*;
use crate::prelude::{body, div, style, ParentElement, TextField};

struct Form;

impl Render for Form {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        body()
            .child(style().child("
                body { margin: 0 }
                #form { --row: 22px; height: 180px; line-height: calc(var(--row) + 2px); overflow-y: auto }
                #content { height: 1500px }
            "))
            .child(div().id("form").child(div().id("content").child(TextField().id("name"))))
    }
}

#[cfg(windows)]
#[test]
fn windows_exposes_the_current_wheel_setting() {
    let (mut lines, mut unused) = (0.0, 0.0);
    // SAFETY: this system-wide query accepts a null window and two writable numbers.
    let known = unsafe {
        sys::BK_window_wm_get(std::ptr::null_mut(), c"wheel_lines".as_ptr(), &raw mut lines, &raw mut unused)
    };
    assert_ne!(known, 0);
    assert_eq!(lines, f64::from(lines as u32));
    eprintln!("Windows wheel lines per notch: {lines}");
}

#[test]
fn precise_wheel_over_a_native_field_uses_the_event_position() {
    Application::headless().run(|cx| {
        let win = cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Form)).unwrap();
        cx.draw_damage(win.id);
        let field = cx.element_bounds(win.id, "name").unwrap();
        let x = field.origin.x + field.size.width / 2.0;
        let y = field.origin.y + field.size.height / 2.0;
        cx.simulate_mouse_move(win.id, 12.0, 250.0);
        for (dy, expected) in [(-0.25, 10.0), (-2.5, 110.0), (0.5, 90.0)] {
            cx.input(win.id, |ctx, s| {
                // SAFETY: input supplies the live context with this window's scale.
                unsafe { sys::BK_scroll(ctx, (x * s) as i32, (y * s) as i32, 0.0, dy, 0) };
            });
            assert_eq!(cx.window(win.id).unwrap().scroll_offset("form").1, expected);
        }
    });
}

#[test]
fn wheel_preferences_apply_to_each_delta_before_the_next_frame() {
    Application::headless().run(|cx| {
        let win = cx.open_window(WindowOptions::default(), |_, cx| cx.new(|_| Form)).unwrap();
        cx.draw_damage(win.id);
        win.update(cx, |_, window, _| {
            let path = window.path_at(10.0, 90.0);
            for (lines, notches, expected) in [
                (3, 1.0, 72.0),
                (3, 0.25, 90.0),
                (0, 2.0, 90.0),
                (1, -1.0, 66.0),
                (u32::MAX, 1.0, 246.0),
                (100, 1.0, 426.0),
                (3, -10.0, 0.0),
            ] {
                window.scroll_by(&path, notches, false, Some(lines));
                assert_eq!(window.scroll_offset("form").1, expected);
            }
        });
    });
}
