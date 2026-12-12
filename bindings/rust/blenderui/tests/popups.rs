//! Popup menus and tooltips in off-screen windows: opened from listeners, picked by clicking a
//! row, timed by the virtual clock.

use std::time::Duration;

use blenderui::prelude::*;

fn open<V: Render>(cx: &mut App, w: f32, h: f32, v: V) -> WindowHandle<V> {
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.0), px(0.0)), size: size(px(w), px(h)) })),
        ..Default::default()
    };
    cx.open_window(opts, |_, cx| cx.new(|_| v)).unwrap()
}

fn centre(b: Bounds<f32>) -> (f32, f32) {
    (b.origin.x + b.size.width / 2.0, b.origin.y + b.size.height / 2.0)
}

#[derive(Default)]
struct Menus {
    picked: Vec<usize>,
}

fn rows() -> Vec<PopupItem<'static>> {
    vec![
        PopupItem::action(10, "Open").shortcut("Ctrl O"),
        PopupItem::action(11, "Save").enabled(false),
        PopupItem::Separator,
        PopupItem::action(12, "Wrap").checked(true),
        PopupItem::submenu("Recent", vec![PopupItem::action(20, "first.txt"), PopupItem::action(21, "second.txt")]),
    ]
}

impl Render for Menus {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pick = cx.weak_entity();
        let at = cx.weak_entity();
        div()
            .size_full()
            .child(div().id("file").w(px(40.0)).h(px(20.0)).bg(rgb(0x404040)).on_click(cx.listener(
                move |_, _: &ClickEvent, window, _| {
                    window.open_menu(PopupAnchor::Below("file"), &rows(), move |id, _, app| {
                        pick.update(app, |m, cx| {
                            m.picked.push(id);
                            cx.notify();
                        });
                    });
                },
            )))
            .child(div().id("field-host").p(px(4.0)).child(TextField().id("field").value("text")))
            .on_mouse_down(MouseButton::Right, cx.listener(move |_, e: &MouseDownEvent, window, _| {
                window.open_menu(PopupAnchor::At(e.position), &rows(), move |id, _, app| {
                    at.update(app, |m, _| m.picked.push(id + 100));
                });
            }))
            .child(format!("picked {:?}", self.picked))
    }
}

#[test]
fn a_menu_opens_below_its_anchor_and_reports_the_picked_row() {
    Application::headless().run(|cx| {
        let win = open(cx, 300.0, 200.0, Menus::default());
        cx.draw(win.id);
        let file = cx.element_bounds(win.id, "file").unwrap();
        assert!(cx.menu_rows(win.id).is_empty(), "no menu before the click");
        let (x, y) = centre(file);
        cx.simulate_click(win.id, x, y);
        assert!(cx.window(win.id).unwrap().has_popup());
        let rows = cx.menu_rows(win.id);
        let texts: Vec<&str> = rows.iter().map(|r| r.text.as_str()).collect();
        assert_eq!(texts, ["Open", "Save", "-", "Wrap", "Recent"]);
        // below the anchor, left edges aligned (the menu's padding inside it)
        let open_row = rows[0].bounds;
        assert!(open_row.origin.y >= file.origin.y + file.size.height, "{open_row:?} below {file:?}");
        assert!((open_row.origin.x - file.origin.x).abs() <= 8.0, "{open_row:?} aligned with {file:?}");
        assert!(cx.simulate_menu_pick(win.id, "Open"));
        assert!(!cx.window(win.id).unwrap().has_popup(), "a pick closes the menu");
        assert_eq!(win.root().read(cx).picked, [10]);
    });
}

#[derive(Default)]
struct Choices {
    picked: Vec<usize>,
}

impl Render for Choices {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let pick = cx.weak_entity();
        div().size_full().child(div().id("mode").w(px(40.0)).h(px(20.0)).on_click(cx.listener(move |_, _: &ClickEvent, window, _| {
            let pick = pick.clone();
            let rows = [PopupItem::heading("Mode"), PopupItem::action(1, "Fast").radio(true), PopupItem::action(2, "Exact").radio(false)];
            window.open_menu(PopupAnchor::Below("mode"), &rows, move |id, _, app| {
                pick.update(app, |m, _| m.picked.push(id));
            });
        })))
    }
}

#[test]
fn a_checkbox_can_pick_a_different_action_from_its_label() {
    Application::headless().run(|cx| {
        let win = open(cx, 410.0, 260.0, Menus::default());
        cx.draw(win.id);
        let show = |cx: &mut App| {
            win.update(cx, |_, window, cx| {
                let pick = cx.weak_entity();
                let items = [
                    PopupItem::action(10, "Panel").check_action(true, 11),
                    PopupItem::action(20, "Panel two").check_action(false, 21),
                    PopupItem::action(30, "Disabled").check_action(true, 31).enabled(false),
                    PopupItem::action(40, "Ordinary").checked(true),
                ];
                window.open_menu(PopupAnchor::Below("file"), &items, move |id, _, app| {
                    pick.update(app, |m, _| m.picked.push(id));
                });
            });
            cx.menu_rows(win.id)
        };
        let check = |b: Bounds<f32>| (b.origin.x + 0.6 * b.size.height, centre(b).1);
        let rows = show(cx);
        let (x, y) = check(rows[2].bounds);
        cx.simulate_click(win.id, x, y);
        assert!(win.root().read(cx).picked.is_empty());
        let (x, y) = check(rows[0].bounds);
        cx.simulate_mouse_move(win.id, centre(rows[0].bounds).0, y);
        cx.draw_damage(win.id);
        cx.simulate_mouse_move(win.id, x, y);
        assert!(!cx.draw_damage(win.id).is_empty(), "entering the checkbox repaints the same row");
        cx.simulate_click(win.id, x, y);
        assert!(!cx.window(win.id).unwrap().has_popup());
        assert_eq!(win.root().read(cx).picked, [11]);
        show(cx);
        assert!(cx.simulate_menu_pick(win.id, "Panel"));
        let rows = show(cx);
        let (x, y) = check(rows[1].bounds);
        cx.simulate_click(win.id, x, y);
        let rows = show(cx);
        let (x, y) = check(rows[3].bounds);
        cx.simulate_click(win.id, x, y);
        show(cx);
        cx.simulate_key(win.id, "", "Down");
        cx.simulate_key(win.id, " ", "space");
        show(cx);
        cx.simulate_key(win.id, "", "Down");
        cx.simulate_key(win.id, "", "Return");
        assert_eq!(win.root().read(cx).picked, [11, 10, 21, 40, 11, 10]);
    });
}

#[test]
fn persistent_checks_keep_the_highlight_and_search_until_a_command_is_picked() {
    Application::headless().run(|cx| {
        let win = open(cx, 520.0, 260.0, Menus::default());
        cx.draw(win.id);
        win.update(cx, |_, window, cx| {
            let pick = cx.weak_entity();
            let rows = [
                PopupItem::action(10, "Start Paused").checked(false).keep_open(),
                PopupItem::action(20, "Panel").check_action(true, 21).keep_open(),
                PopupItem::submenu("Options", vec![PopupItem::action(30, "Wrap").checked(false).keep_open()]),
            ];
            window.open_menu(PopupAnchor::Below("file"), &rows, move |id, _, app| {
                pick.update(app, |m, _| m.picked.push(id));
            });
        });
        // Compare a scanline through the checkbox with the same row highlighted each time.
        let mark = |cx: &mut App, b: Bounds<f32>| -> [u32; 8] {
            let (width, _, pixels) = cx.draw(win.id);
            let x = b.origin.x + 0.6 * b.size.height;
            let at = centre(b).1 as usize * width + x as usize;
            pixels[at - 4..at + 4].try_into().unwrap()
        };
        let rows = cx.menu_rows(win.id);
        cx.simulate_key(win.id, "", "Down");
        let before = mark(cx, rows[0].bounds);
        cx.simulate_key(win.id, " ", "space");
        assert_ne!(mark(cx, rows[0].bounds), before);
        cx.simulate_key(win.id, "", "Return");
        assert_eq!(mark(cx, rows[0].bounds), before);
        assert_eq!(cx.menu_rows(win.id), rows, "repeated picks keep the same highlighted row");
        assert_eq!(win.root().read(cx).picked, [10, 10]);

        cx.simulate_key(win.id, "wrap", "w");
        let filtered = cx.menu_rows(win.id);
        assert_eq!(filtered.len(), 1);
        assert!(filtered[0].text.ends_with("Wrap"));
        let before = mark(cx, filtered[0].bounds);
        cx.simulate_key(win.id, "", "Return");
        assert_eq!(cx.menu_rows(win.id), filtered, "the search remains active");
        let after = mark(cx, filtered[0].bounds);
        assert_ne!(after, before);
        cx.simulate_key(win.id, "", "Escape");
        assert_eq!(cx.menu_rows(win.id), rows, "Escape clears the search first");
        cx.simulate_key(win.id, "wrap", "w");
        assert_eq!(mark(cx, filtered[0].bounds), after, "a new search sees the updated submenu check");
        cx.simulate_key(win.id, "", "Escape");

        cx.simulate_key(win.id, "", "Down");
        cx.simulate_key(win.id, "", "Down");
        cx.simulate_key(win.id, " ", "space");
        assert_eq!(cx.menu_rows(win.id), rows, "the separate checkbox keeps its menu");
        cx.simulate_key(win.id, "", "Return");
        assert_eq!(win.root().read(cx).picked, [10, 10, 30, 21, 20]);
        assert!(!cx.window(win.id).unwrap().has_popup(), "activating the label closes the menu");
    });
}

#[test]
fn a_heading_names_its_choices_and_is_never_picked() {
    Application::headless().run(|cx| {
        let win = open(cx, 300.0, 200.0, Choices::default());
        cx.draw(win.id);
        let (x, y) = centre(cx.element_bounds(win.id, "mode").unwrap());
        cx.simulate_click(win.id, x, y);
        let texts: Vec<String> = cx.menu_rows(win.id).into_iter().map(|r| r.text).collect();
        assert_eq!(texts, ["Mode", "Fast", "Exact"], "the heading is a row of its own");
        assert!(cx.simulate_menu_pick(win.id, "Mode"));
        assert!(win.root().read(cx).picked.is_empty(), "a heading picks nothing");
        assert!(cx.window(win.id).unwrap().has_popup(), "and leaves the menu open");
        cx.simulate_key(win.id, "", "Down");
        cx.simulate_key(win.id, "", "Return");
        cx.run_pending();
        assert_eq!(win.root().read(cx).picked, [1], "the keys step over the heading to the first choice");
    });
}

#[test]
fn a_disabled_row_does_not_pick_and_a_submenu_row_opens_its_rows() {
    Application::headless().run(|cx| {
        // wide enough for the submenu beside its row (with no room it opens over the menu)
        let win = open(cx, 500.0, 200.0, Menus::default());
        cx.draw(win.id);
        let (x, y) = centre(cx.element_bounds(win.id, "file").unwrap());
        cx.simulate_click(win.id, x, y);
        assert!(cx.simulate_menu_pick(win.id, "Save"));
        assert!(win.root().read(cx).picked.is_empty(), "a disabled row picks nothing");
        assert!(cx.simulate_menu_pick(win.id, "Recent"));
        let texts: Vec<String> = cx.menu_rows(win.id).into_iter().map(|r| r.text).collect();
        assert_eq!(texts, ["first.txt", "second.txt"]);
        assert!(cx.simulate_menu_pick(win.id, "second.txt"));
        assert_eq!(win.root().read(cx).picked, [21]);
    });
}

#[test]
fn a_context_menu_opens_at_the_pointer_above_widgets_and_a_click_outside_closes_it() {
    Application::headless().run(|cx| {
        let win = open(cx, 300.0, 200.0, Menus::default());
        cx.draw(win.id);
        let field = cx.element_bounds(win.id, "field").unwrap();
        // a right press at the field's left: the menu covers the field (the kit's top layer)
        let (x, y) = (field.origin.x + 2.0, field.origin.y - 2.0);
        cx.simulate_right_click(win.id, x, y);
        let rows = cx.menu_rows(win.id);
        assert_eq!(rows.len(), 5);
        let first = rows[0].bounds;
        assert!(first.origin.y >= y - 1.0 && (first.origin.x - x).abs() <= 8.0, "{first:?} at ({x}, {y})");
        assert!(first.origin.y < field.origin.y + field.size.height, "the menu covers the field");
        // a click outside closes the menu and picks nothing
        cx.simulate_click(win.id, 290.0, 190.0);
        assert!(!cx.window(win.id).unwrap().has_popup());
        assert!(win.root().read(cx).picked.is_empty());
        cx.simulate_right_click(win.id, x, y);
        assert!(cx.simulate_menu_pick(win.id, "Wrap"));
        assert_eq!(win.root().read(cx).picked, [112]);
    });
}

struct Tips;

impl Render for Tips {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .child(div().id("tipped").w(px(60.0)).h(px(20.0)).title("Saves the file\nCtrl S"))
            .child(div().id("plain").w(px(60.0)).h(px(20.0)))
            .child(Button().id("btn").title("A widget's tip").child("Go"))
    }
}

#[test]
fn a_title_shows_the_kits_tooltip_after_the_delay_and_hides_on_leave() {
    Application::headless().run(|cx| {
        let win = open(cx, 300.0, 200.0, Tips);
        cx.draw(win.id);
        let (tx, ty) = centre(cx.element_bounds(win.id, "tipped").unwrap());
        let (px_, py_) = centre(cx.element_bounds(win.id, "plain").unwrap());
        // headless windows show none unless asked
        cx.simulate_mouse_move(win.id, tx, ty);
        cx.advance_clock(Duration::from_secs(1));
        assert!(!cx.tooltip_visible(win.id));
        cx.set_tooltips(win.id, true);
        cx.simulate_mouse_move(win.id, tx, ty + 1.0);
        cx.advance_clock(Duration::from_millis(300));
        assert!(!cx.tooltip_visible(win.id), "not before the delay");
        cx.advance_clock(Duration::from_millis(300));
        assert!(cx.tooltip_visible(win.id), "after the delay");
        let before = cx.draw(win.id);
        // onto a box without a title: hidden, and nothing comes back
        cx.simulate_mouse_move(win.id, px_, py_);
        assert!(!cx.tooltip_visible(win.id));
        cx.advance_clock(Duration::from_secs(1));
        assert!(!cx.tooltip_visible(win.id));
        let after = cx.draw(win.id);
        assert_ne!(before.2, after.2, "the tooltip was drawn");
        // a native widget's title
        let (bx, by) = centre(cx.element_bounds(win.id, "btn").unwrap());
        cx.simulate_mouse_move(win.id, bx, by);
        cx.advance_clock(Duration::from_millis(600));
        assert!(cx.tooltip_visible(win.id));
        // a click hides it
        cx.simulate_click(win.id, bx, by);
        assert!(!cx.tooltip_visible(win.id));
    });
}

/// A box whose title and width change as it counts.
struct Ticking {
    n: u32,
}

impl Render for Ticking {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let label = format!("{}s", self.n);
        div().size_full().child(div().id("clock").w(px(40.0 + self.n as f32)).h(px(20.0)).title(format!("Running for {label}")).child(label))
    }
}

#[test]
fn a_shown_tooltip_stays_while_its_box_changes_its_title() {
    Application::headless().run(|cx| {
        let win = open(cx, 300.0, 200.0, Ticking { n: 1 });
        cx.set_tooltips(win.id, true);
        cx.draw(win.id);
        let (x, y) = centre(cx.element_bounds(win.id, "clock").unwrap());
        cx.simulate_mouse_move(win.id, x, y);
        cx.advance_clock(Duration::from_millis(600));
        assert!(cx.tooltip_visible(win.id));
        for n in 2..5 {
            win.update(cx, |t, _, cx| {
                t.n = n;
                cx.notify();
            });
            cx.draw(win.id);
            assert!(cx.tooltip_visible(win.id), "still shown at {n}s");
        }
    });
}
