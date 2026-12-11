//! Off-screen windows: layout, painting and interaction end to end.

use blenderui::prelude::*;

fn pixel(img: &(usize, usize, Vec<u32>), x: usize, y: usize) -> u32 {
    img.2[y * img.0 + x]
}

fn open<V: Render>(cx: &mut App, w: f32, h: f32, v: V) -> WindowHandle<V> {
    let opts = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: point(px(0.0), px(0.0)),
            size: size(px(w), px(h)),
        })),
        ..Default::default()
    };
    cx.open_window(opts, |_, cx| cx.new(|_| v)).unwrap()
}

struct Boxes;

impl Render for Boxes {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        body()
            .m_0()
            .child(div().id("red").w(px(50.0)).h(px(30.0)).bg(rgb(0xff0000)))
            .child(
                div().id("row").flex().gap(px(10.0)).child(div().id("a").size(px(20.0)).bg(rgb(0x00ff00)))
                    .child(div().id("b").flex_1().h(px(20.0)).bg(rgb(0x0000ff))),
            )
            .child(div().id("styled").style("width: 40px; height: 10px; background: #ffff00; margin-left: 5px"))
    }
}

#[test]
fn block_and_flex_layout_paint() {
    Application::headless().run(|cx| {
        let win = open(cx, 200.0, 100.0, Boxes);
        let id = win.id;
        let img = cx.draw(id);
        assert!(img.0 > 0);
        let s = img.0 as f32 / 200.0; // device pixels per logical pixel
        let b = cx.element_bounds(id, "red").unwrap();
        assert_eq!((b.origin.x, b.origin.y, b.size.width, b.size.height), (0.0, 0.0, 50.0, 30.0));
        let a = cx.element_bounds(id, "a").unwrap();
        let bb = cx.element_bounds(id, "b").unwrap();
        assert_eq!(a.origin.y, 30.0);
        assert_eq!(bb.origin.x, 30.0);
        assert_eq!(bb.size.width, 170.0);
        let st = cx.element_bounds(id, "styled").unwrap();
        assert_eq!((st.origin.x, st.origin.y, st.size.width), (5.0, 50.0, 40.0));
        let at = |x: f32, y: f32| pixel(&img, (x * s) as usize, (y * s) as usize);
        assert_eq!(at(10.0, 10.0), 0xff0000);
        assert_eq!(at(35.0, 40.0), 0x0000ff);
        assert_eq!(at(10.0, 40.0), 0x00ff00);
        assert_eq!(at(20.0, 55.0), 0xffff00);
        assert_eq!(at(150.0, 90.0), 0xffffff); // html background: browser default
    });
}

struct Counter {
    count: i32,
    changed: String,
}

impl Render for Counter {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .child(
                div().id("plus").w(px(60.0)).h(px(20.0)).bg(rgb(0x4772b3))
                    .hover(|s| s.bg(rgb(0xffffff)))
                    .on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                        this.count += 1;
                        cx.notify();
                    })),
            )
            .child(p().id("label").child(format!("count {}", self.count)))
            .child(button().id("btn").child("Add").on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.count += 10;
                cx.notify();
            })))
            .child(input().id("check").input_type("checkbox").on_change(cx.listener(
                |this, e: &ChangeEvent, _, cx| {
                    this.changed = format!("checked={}", e.checked);
                    cx.notify();
                },
            )))
    }
}

#[test]
fn clicks_hover_and_widgets() {
    Application::headless().run(|cx| {
        let win = open(cx, 300.0, 200.0, Counter { count: 0, changed: String::new() });
        let id = win.id;
        cx.draw(id);
        let plus = cx.element_bounds(id, "plus").unwrap();
        cx.simulate_click(id, plus.origin.x + 5.0, plus.origin.y + 5.0);
        cx.simulate_click(id, plus.origin.x + 5.0, plus.origin.y + 5.0);
        assert_eq!(win.root().read(cx).count, 2);
        // :hover style from .hover(|s| ...)
        let img = cx.draw(id);
        let s = img.0 as f32 / 300.0;
        let at = |x: f32, y: f32| pixel(&img, (x * s) as usize, (y * s) as usize);
        assert_eq!(at(plus.origin.x + 30.0, plus.origin.y + 10.0), 0xffffff);
        // a real Blender button
        let btn = cx.element_bounds(id, "btn").unwrap();
        assert!(btn.size.width > 20.0 && btn.size.height >= 18.0, "{btn:?}");
        cx.simulate_click(id, btn.origin.x + btn.size.width / 2.0, btn.origin.y + btn.size.height / 2.0);
        assert_eq!(win.root().read(cx).count, 12);
        let check = cx.element_bounds(id, "check").unwrap();
        cx.simulate_click(id, check.origin.x + 8.0, check.origin.y + check.size.height / 2.0);
        assert_eq!(win.root().read(cx).changed, "checked=true");
    });
}

struct Page;

impl Render for Page {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        html()
            .child(head().child(style().child(
                "body { margin: 0 } .card > p:first-child { color: #ff0000 } #wrap { width: 100px; }
                 ul li:nth-child(2) { height: 33px } @media (max-width: 100px) { #wrap { width: 1px } }",
            )))
            .child(body().child(
                div().id("wrap")
                    .child(div().class("card").child(p().id("first").child("one two three four five six seven")))
                    .child(ul().child(li().child("a")).child(li().id("second").child("b"))),
            ))
    }
}

#[test]
fn stylesheets_and_inline_wrapping() {
    Application::headless().run(|cx| {
        let win = open(cx, 400.0, 300.0, Page);
        let id = win.id;
        cx.draw(id);
        let wrap = cx.element_bounds(id, "wrap").unwrap();
        assert_eq!(wrap.size.width, 100.0);
        let first = cx.element_bounds(id, "first").unwrap();
        // seven words cannot fit 100px on one line: they wrap
        assert!(first.size.height > 30.0, "{first:?}");
        let second = cx.element_bounds(id, "second").unwrap();
        assert_eq!(second.size.height, 33.0);
    });
}

struct Tables;

impl Render for Tables {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        body().m_0()
            .child(style().child("#t { border-spacing: 10px 4px; width: 200px } caption { caption-side: bottom }
                                  #g { display: grid; grid: auto-flow 30px / 50px 50px; width: 100px }"))
            .child(table().id("t")
                .child(caption().id("cap").child("cap"))
                .child(tbody().child(tr().id("r1").child(td().id("c1").child("a")).child(td().id("c2").child("b")))
                    .child(tr().id("r2").child(td().child("c")).child(td().child("d")))))
            .child(div().id("g").children((0..4).map(|k| div().id(format!("g{k}")))))
    }
}

#[test]
fn tables_captions_and_grid_shorthand() {
    Application::headless().run(|cx| {
        let win = open(cx, 300.0, 300.0, Tables);
        let id = win.id;
        cx.draw(id);
        let c1 = cx.element_bounds(id, "c1").unwrap();
        let c2 = cx.element_bounds(id, "c2").unwrap();
        let r1 = cx.element_bounds(id, "r1").unwrap();
        let r2 = cx.element_bounds(id, "r2").unwrap();
        assert_eq!(c1.origin.x, 10.0, "spacing pads the table");
        assert_eq!(c2.origin.x - (c1.origin.x + c1.size.width), 10.0, "horizontal spacing");
        assert_eq!(r2.origin.y - (r1.origin.y + r1.size.height), 4.0, "vertical spacing");
        let cap = cx.element_bounds(id, "cap").unwrap();
        assert!(cap.origin.y > r2.origin.y, "caption-side: bottom");
        let g3 = cx.element_bounds(id, "g3").unwrap();
        assert_eq!((g3.origin.x - cx.element_bounds(id, "g").unwrap().origin.x, g3.size.height), (50.0, 30.0));
    });
}

struct Paint;

impl Render for Paint {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        body().m_0().child(
            canvas(|b, p| {
                p.fill(b, rgb(0x232323));
                p.quad(b, 6.0, rgba(0x4772b380), rgb(0x4772b3), 1.0);
                p.line(&[(b.origin.x, b.origin.y), (b.origin.x + 80.0, b.origin.y + 40.0)], white(), 2.0);
                p.oval(Bounds { origin: point(150.0, 10.0), size: size(20.0, 20.0) }, red(), black(), 1.0);
                p.text(b.origin.x + 4.0, b.origin.y + 4.0, "hello", 13.0, white());
            })
            .id("cv")
            .w(px(200.0))
            .h(px(100.0)),
        )
    }
}

#[test]
fn canvas_painter() {
    Application::headless().run(|cx| {
        let win = open(cx, 220.0, 120.0, Paint);
        let img = cx.draw(win.id);
        let s = img.0 as f32 / 220.0;
        let at = |x: f32, y: f32| pixel(&img, (x * s) as usize, (y * s) as usize);
        assert_eq!(cx.element_bounds(win.id, "cv").unwrap().size.width, 200.0);
        assert_eq!(at(160.0, 20.0), 0xff0000, "oval");
        assert_ne!(at(100.0, 80.0), 0x303030, "filled");
    });
}

#[test]
fn css_macro_matches_runtime_css() {
    use blenderui::css::Prop;
    let compiled = css!("display: flex; padding: 4px 8px; color: #e6a23c !important; --x: 1");
    assert_eq!(compiled.len(), 4);
    assert_eq!(compiled[0].prop, Prop::named("display"));
    assert_eq!(compiled[2].prop, Prop::named("color"));
    assert!(compiled[2].important);
    assert!(compiled[3].prop.is_custom());
    assert_eq!(compiled[3].prop.name(), "--x");
    let parsed = blenderui::css::parse_declarations("display: flex; padding: 4px 8px; color: #e6a23c !important; --x: 1");
    for (a, b) in compiled.iter().zip(&parsed) {
        assert_eq!(a, b); // same tokens, whether parsed at compile time or run time
    }
}

struct SheetHover;

impl Render for SheetHover {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        body().m_0()
            .child(style().child(".b { background: #ff0000 } .b:hover { background: #00ff00 } .b:hover + .b { background: #0000ff }"))
            .child(div().class("b").id("one").w(px(40.0)).h(px(20.0)))
            .child(div().class("b").id("two").w(px(40.0)).h(px(20.0)))
    }
}

#[test]
fn stylesheet_hover_restyles_across_frames() {
    Application::headless().run(|cx| {
        let win = open(cx, 100.0, 60.0, SheetHover);
        let at = |cx: &mut App, x: f32, y: f32| {
            let img = cx.draw(win.id);
            let s = img.0 as f32 / 100.0;
            pixel(&img, (x * s) as usize, (y * s) as usize)
        };
        assert_eq!(at(cx, 10.0, 10.0), 0xff0000);
        assert_eq!(at(cx, 10.0, 30.0), 0xff0000);
        cx.simulate_mouse_move(win.id, 10.0, 10.0); // hover the first box
        assert_eq!(at(cx, 10.0, 10.0), 0x00ff00);
        assert_eq!(at(cx, 10.0, 30.0), 0x0000ff, "sibling selector sees the hover");
        cx.simulate_mouse_move(win.id, 90.0, 55.0); // leave
        assert_eq!(at(cx, 10.0, 10.0), 0xff0000);
        assert_eq!(at(cx, 10.0, 30.0), 0xff0000);
    });
}

struct HidesCursor {
    hidden: bool,
}

impl Render for HidesCursor {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let cursor = if self.hidden { "cursor: none" } else { "cursor: crosshair" };
        body().m_0().child(div().id("view").w(px(80.0)).h(px(40.0)).style(cursor))
    }
}

#[test]
fn a_hovered_element_that_restyles_its_cursor_changes_it_without_the_pointer_leaving() {
    Application::headless().run(|cx| {
        let win = open(cx, 100.0, 60.0, HidesCursor { hidden: false });
        cx.draw(win.id);
        cx.simulate_mouse_move(win.id, 10.0, 10.0);
        assert_eq!(cx.window_cursor(win.id), Some(4), "the crosshair over the view");
        win.update(cx, |v, _, cx| {
            v.hidden = true;
            cx.notify();
        });
        cx.draw(win.id);
        assert_eq!(cx.window_cursor(win.id), Some(7), "hidden while the pointer stays over the same element");
    });
}

/// A view whose layout changes from state to state.
struct Morph {
    step: usize,
}

impl Render for Morph {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let s = self.step;
        let labels: Vec<String> = match s % 5 {
            0 => vec!["a".into(), "bbbbbbbb".into(), "c".into()],
            1 => vec!["a".into(), "b".into(), "c".into()],
            2 => vec!["a".into(), "c".into()],
            3 => vec!["c".into(), "a".into(), "b b b b b b b b b b b b b".into(), "d".into()],
            _ => vec![format!("{s}"); 6],
        };
        body().m_0()
            .child(div().flex().gap(px(4.0)).p(px(4.0)).bg(rgb(0x202020))
                .children(labels.into_iter().enumerate().map(|(k, t)| {
                    div().id(format!("item{k}")).px(px(6.0)).py(px(2.0)).bg(rgb(0x4772b3 + k as u32 * 0x101010))
                        .rounded(px(3.0)).child(t)
                })))
            .child(div().w(px(if s % 2 == 0 { 120.0 } else { 220.0 })).h(px(20.0)).bg(rgb(0xe6a23c)))
            .child(p().w(px(150.0)).child(if s % 3 == 0 { "short" } else { "a much longer paragraph that wraps over several lines" }))
    }
}

#[test]
fn incremental_frames_match_fresh_renders() {
    Application::headless().run(|cx| {
        let live = open(cx, 400.0, 200.0, Morph { step: 0 });
        cx.draw(live.id);
        for step in 1..12 {
            live.root().update(cx, |m, _| m.step = step);
            cx.notify_all();
            let incremental = cx.draw(live.id);
            let fresh = open(cx, 400.0, 200.0, Morph { step });
            let reference = cx.draw(fresh.id);
            assert!(incremental.2 == reference.2, "step {step}: incremental frame differs from a fresh render");
        }
    });
}

struct Number {
    number: Option<f64>,
}

impl Render for Number {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        body().m_0().child(NumberField().id("n").attr("value", "5").on_change(cx.listener(
            |this, e: &ChangeEvent, _, cx| {
                this.number = Some(e.number);
                cx.notify();
            },
        )))
    }
}

/// Backspace over a Blender field goes back to the value it was made with (not to zero).
#[test]
fn backspace_resets_to_the_value_the_field_was_made_with() {
    Application::headless().run(|cx| {
        let win = open(cx, 300.0, 100.0, Number { number: None });
        let id = win.id;
        cx.draw(id);
        let n = cx.element_bounds(id, "n").unwrap();
        let (x, y) = (n.origin.x + n.size.width / 2.0, n.origin.y + n.size.height / 2.0);
        cx.simulate_drag(id, (x, y), (x + 60.0, y));
        let moved = win.root().read(cx).number.expect("the drag changes the value");
        assert!((moved - 5.0).abs() > 0.01, "the drag should change the value, got {moved}");
        cx.simulate_mouse_move(id, x, y);
        cx.simulate_key(id, "", "BackSpace");
        let back = win.root().read(cx).number.unwrap();
        assert!((back - 5.0).abs() < 1e-9, "Backspace should give 5, got {back}");
    });
}

/// A field squeezed out of a clipping box (an area made smaller than its form) shows only the
/// part inside the box: nothing over what is below it, and no clicks there.
#[test]
fn a_widget_cut_by_its_box_draws_and_takes_clicks_only_inside_it() {
    struct Cut {
        number: Option<f64>,
    }
    impl Render for Cut {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            body().m_0().bg(rgb(0x000000)).child(
                div().id("box").h(px(30.0)).w(px(200.0)).overflow_hidden().child(div().h(px(26.0))).child(
                    NumberField().id("n").w(px(120.0)).attr("value", "5").on_change(cx.listener(|this, e: &ChangeEvent, _, cx| {
                        this.number = Some(e.number);
                        cx.notify();
                    })),
                ),
            )
        }
    }
    Application::headless().run(|cx| {
        let win = open(cx, 300.0, 100.0, Cut { number: None });
        let (w, _, px_) = cx.draw(win.id);
        let n = cx.element_bounds(win.id, "n").unwrap();
        assert!(n.origin.y < 30.0 && n.origin.y + n.size.height > 34.0, "the field reaches past the box: {n:?}");
        let below = (n.origin.y + n.size.height - 3.0) as usize;
        let row: Vec<u32> = (n.origin.x as usize + 10..(n.origin.x + n.size.width) as usize - 10).map(|x| px_[below * w + x]).collect();
        let page = px_[below * w + w - 5];
        assert!(row.iter().all(|&p| p == page), "nothing of the field shows below its box (page {page:x}): {row:x?}");
        let (x, y) = (n.origin.x + n.size.width / 2.0, n.origin.y + n.size.height - 3.0);
        cx.simulate_drag(win.id, (x, y), (x + 60.0, y));
        assert_eq!(win.root().read(cx).number, None, "a drag below the box does not reach the field");
        let y = n.origin.y + 2.0;
        cx.simulate_drag(win.id, (x, y), (x + 60.0, y));
        assert!(win.root().read(cx).number.is_some(), "its visible part still works");
    });
}

/// Every builder call moves the element: rarely used parts stay out of line.
#[test]
fn element_stays_small() {
    assert!(std::mem::size_of::<Div>() <= 136, "Div is {} bytes", std::mem::size_of::<Div>());
}

/// A replaced element shows the last source it was given.
#[test]
fn canvas_image_and_video_sources() {
    struct Pic;
    impl Render for Pic {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            body().m_0().child(img().id("pic").w(px(4.0)).h(px(4.0)).image_rgba(1, 1, [0u8, 0, 255, 255]))
        }
    }
    Application::headless().run(|cx| {
        let win = open(cx, 20.0, 20.0, Pic);
        let img = cx.draw(win.id);
        let s = img.0 / 20;
        assert_eq!(pixel(&img, s, s), 0x0000ff, "the image's pixel shows");
    });
}

struct ReadsItsOwnWidth {
    width: f32,
    seen: Vec<f32>,
}

impl Render for ReadsItsOwnWidth {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let measured = window.bounds_of("panel").map(|b| b.size.width).unwrap_or(0.0);
        self.seen.push(measured);
        div()
            .child(div().id("panel").w(px(self.width)).h(px(20.0)).bg(rgb(0x202020)).on_click(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.width = 160.0;
                cx.notify();
            })))
            .child(div().id("readout").w(px(measured)).h(px(10.0)).bg(rgb(0xff0000)))
    }
}

#[test]
fn bounds_of_is_current_after_an_element_resizes() {
    Application::headless().run(|cx| {
        let win = open(cx, 300.0, 100.0, ReadsItsOwnWidth { width: 80.0, seen: Vec::new() });
        let id = win.id;
        cx.draw(id);
        assert_eq!(win.root().read(cx).seen.last(), Some(&80.0));
        let panel = cx.element_bounds(id, "panel").unwrap();
        cx.simulate_click(id, panel.origin.x + 5.0, panel.origin.y + 5.0);
        let img = cx.draw(id);
        assert_eq!(win.root().read(cx).seen.last(), Some(&160.0));
        let readout = cx.element_bounds(id, "readout").unwrap();
        assert_eq!(readout.size.width, 160.0);
        let s = img.0 as f32 / 300.0;
        let (x, y) = (readout.origin.x + 150.0, readout.origin.y + 5.0);
        assert_eq!(pixel(&img, (x * s) as usize, (y * s) as usize), 0xff0000, "the painted frame shows the current width");
    });
}
