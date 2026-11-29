//! Images through the kit's decoders: every format, `<img>` and canvas
//! files decoded off the UI thread (leaks: image_memory.rs).

use blenderui::prelude::*;
use blenderui::{sys, Image};

fn fixture(name: &str) -> String {
    format!("{}/../../../tests/images/{name}", env!("CARGO_MANIFEST_DIR")).replace('\\', "/")
}

#[test]
fn every_format_decodes() {
    for (name, w, h) in [("quad.png", 8, 6), ("quad.jpg", 8, 6), ("quad.webp", 8, 6), ("quad_lossy.webp", 8, 6),
                         ("quad.gif", 8, 6), ("quad.bmp", 8, 6), ("quad.tga", 8, 6), ("quad.qoi", 8, 6),
                         ("quad.hdr", 8, 6), ("quad.ppm", 8, 6), ("halves.svg", 16, 12), ("anim.gif", 8, 8),
                         ("anim.webp", 8, 8)] {
        let img = Image::open(&fixture(name)).unwrap_or_else(|| panic!("{name}"));
        assert_eq!((img.width, img.height), (w, h), "{name}");
        let bytes = std::fs::read(fixture(name)).unwrap();
        let small = Image::decode(&bytes, 4, 4).unwrap();
        assert!(small.width <= 4 && small.height <= 4, "{name} at size");
    }
    let png = Image::open(&fixture("quad.png")).unwrap();
    assert_eq!(&png.to_rgba()[..4], &[255, 0, 0, 255]);
    let copy = Image::from_rgba(png.width, png.height, &png.to_rgba()).unwrap();
    assert_eq!(copy.to_rgba(), png.to_rgba());
    assert!(Image::decode(b"not an image", 0, 0).is_none());
    assert!(Image::from_rgba(4, 4, &[0; 8]).is_none(), "short pixels rejected at the boundary");
}

struct Files;
impl Render for Files {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let png = fixture("quad.png");
        div()
            .child(img().id("img").src(png.clone()).w(px(16.0)).h(px(12.0)))
            .child(canvas(move |b, p| p.image_file(Bounds { origin: point(b.origin.x, b.origin.y), size: size(16.0, 12.0) }, &png))
                .id("cv")
                .w(px(16.0))
                .h(px(12.0)))
    }
}

#[test]
fn img_and_canvas_files_load_off_thread() {
    Application::headless().run(|cx| {
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.0), px(0.0)), size: size(px(64.0), px(64.0)) })),
            ..Default::default()
        };
        let win = cx.open_window(opts, |_, cx| cx.new(|_| Files)).unwrap();
        // draw waits for the decodes it started: the pixels are there
        let (pw, _, px) = cx.draw(win.id);
        let at = |x: usize, y: usize| px[y * pw + x] & 0xffffff;
        let b = cx.element_bounds(win.id, "img").unwrap();
        let (x0, y0) = (b.origin.x as usize, b.origin.y as usize);
        assert_eq!(at(x0 + 1, y0 + 1), 0xff0000, "<img> top left red");
        assert_eq!(at(x0 + 14, y0 + 10), 0xffffff, "<img> bottom right white");
        let c = cx.element_bounds(win.id, "cv").unwrap();
        assert_eq!(at(c.origin.x as usize + 1, c.origin.y as usize + 1), 0xff0000, "canvas image_file top left red");
        let mut st = sys::BKImageStats::default();
        // SAFETY: plain stats read.
        unsafe { sys::BK_image_stats(&raw mut st) };
        assert!(st.decoded >= 1 && st.pending == 0, "{st:?}");
        // a settled redraw decodes nothing new
        let decoded = st.decoded;
        cx.draw(win.id);
        unsafe { sys::BK_image_stats(&raw mut st) };
        assert_eq!(st.decoded, decoded);
    });
}

struct Anim;
impl Render for Anim {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let gif = fixture("anim.gif");
        div()
            .child(img().id("play").src(gif.clone()).w(px(16.0)).h(px(16.0)))
            .child(img().id("held").src(gif).attr("frame", "2").w(px(16.0)).h(px(16.0)))
    }
}

#[test]
fn img_animations_play_or_hold_a_frame() {
    Application::headless().run(|cx| {
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.0), px(0.0)), size: size(px(64.0), px(64.0)) })),
            ..Default::default()
        };
        let win = cx.open_window(opts, |_, cx| cx.new(|_| Anim)).unwrap();
        let at = |cx: &mut App, id: &str| {
            let b = cx.element_bounds(win.id, id).unwrap();
            let (pw, _, px) = cx.draw(win.id);
            px[(b.origin.y as usize + 4) * pw + b.origin.x as usize + 4] & 0xffffff
        };
        // the anim.gif frames are red, green, blue
        let blue = |c: u32| c & 0xff >= 0xf0 && (c >> 16) & 0xff < 0x10;
        let first = at(cx, "play");
        assert!(blue(at(cx, "held")), "frame=\"2\" holds the blue frame");
        let mut seen = vec![first];
        for _ in 0..6 {
            std::thread::sleep(std::time::Duration::from_millis(60));
            let c = at(cx, "play");
            if !seen.contains(&c) {
                seen.push(c);
            }
        }
        assert!(seen.len() >= 2, "it plays: {seen:x?}");
        assert!(blue(at(cx, "held")));
    });
}

#[test]
fn animation_frames_into_a_texture() {
    let bytes = std::fs::read(fixture("anim.webp")).unwrap();
    let mut anim = blenderui::Animation::new(&bytes, 4, 4).expect("an animation");
    assert_eq!((anim.width, anim.height, anim.frames), (8, 8, 3));
    let (first, delay) = anim.next_frame().unwrap();
    assert_eq!((first.width, first.height, delay.as_millis()), (4, 4, 100));
    let tex = first.texture();
    assert!(tex > 0);
    let (second, _) = anim.next_frame().unwrap();
    assert!(second.update_texture(tex));
    assert_ne!(first.to_rgba(), second.to_rgba());
    // SAFETY: frees the texture made above.
    unsafe { sys::BUI_texture_free(tex) };
    assert!(blenderui::Animation::new(b"GIF89a", 0, 0).is_none());
}

struct Live(std::sync::Arc<Image>);
impl Render for Live {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().child(img().id("live").image(self.0.clone()).w(px(16.0)).h(px(12.0)))
    }
}

#[test]
fn write_rgba_rewrites_a_shown_image_in_place() {
    let solid = |rgb: [u8; 3]| [rgb[0], rgb[1], rgb[2], 255].repeat(8 * 6);
    let live = std::sync::Arc::new(Image::from_rgba(8, 6, &solid([255, 0, 0])).unwrap());
    assert!(!live.write_rgba(&solid([0, 0, 255])[4..]), "a short buffer is rejected");
    assert!(!live.write_rgba(&[0; 8 * 6 * 4 + 4]), "another size is rejected");
    assert_eq!(&live.to_rgba()[..4], &[255, 0, 0, 255], "a rejected write changes nothing");
    Application::headless().run(|cx| {
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.0), px(0.0)), size: size(px(64.0), px(64.0)) })),
            ..Default::default()
        };
        let shown = live.clone();
        let win = cx.open_window(opts, move |_, cx| cx.new(|_| Live(shown))).unwrap();
        let center = |cx: &mut App| {
            let b = cx.element_bounds(win.id, "live").unwrap();
            let (pw, _, px) = cx.draw(win.id);
            px[(b.origin.y as usize + 6) * pw + b.origin.x as usize + 8] & 0xffffff
        };
        assert_eq!(center(cx), 0xff0000);
        let before = blenderui::image_stats();
        for (rgb, want) in [([0, 0, 255], 0x0000ff), ([0, 255, 0], 0x00ff00)] {
            assert!(live.write_rgba(&solid(rgb)));
            assert_eq!(center(cx), want, "the next draw shows the new pixels");
        }
        let after = blenderui::image_stats();
        assert_eq!(after.textures, before.textures, "no new texture: {after:?}");
    });
}

struct Counted {
    image: std::sync::Arc<Image>,
    renders: std::rc::Rc<std::cell::Cell<u32>>,
}
impl Render for Counted {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.renders.set(self.renders.get() + 1);
        div().child(div().id("label").child("frame"))
            .child(img().id("live").image(self.image.clone()).w(px(128.0)).h(px(64.0)))
    }
}

#[test]
fn repaint_redraws_a_rewritten_image_without_rendering_the_view() {
    let solid = |rgb: [u8; 3]| [rgb[0], rgb[1], rgb[2], 255].repeat(128 * 64);
    let live = std::sync::Arc::new(Image::from_rgba(128, 64, &solid([255, 0, 0])).unwrap());
    let renders = std::rc::Rc::new(std::cell::Cell::new(0));
    Application::headless().run(|cx| {
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.0), px(0.0)), size: size(px(400.0), px(300.0)) })),
            ..Default::default()
        };
        let view = Counted { image: live.clone(), renders: renders.clone() };
        let win = cx.open_window(opts, move |_, cx| cx.new(|_| view)).unwrap();
        let center = |cx: &mut App| {
            let b = cx.element_bounds(win.id, "live").unwrap();
            let (pw, _, px) = cx.draw(win.id);
            px[(b.origin.y as usize + 32) * pw + b.origin.x as usize + 64] & 0xffffff
        };
        assert_eq!(center(cx), 0xff0000);
        assert_eq!(cx.draw_damage(win.id), Vec::<[i32; 4]>::new(), "an idle window redraws nothing");
        let rendered = renders.get();
        assert!(rendered >= 1);

        let scale = win.update(cx, |_, w, _| w.scale_factor()).unwrap();
        let b = cx.element_bounds(win.id, "live").unwrap();
        // the image's box in device pixels, out to the raster's 64 x 32 damage tiles
        let (x0, y0) = ((b.origin.x * scale).floor() as i32 / 64 * 64, (b.origin.y * scale).floor() as i32 / 32 * 32);
        let x1 = (((b.origin.x + b.size.width) * scale).ceil() as i32 + 63) / 64 * 64;
        let y1 = (((b.origin.y + b.size.height) * scale).ceil() as i32 + 31) / 32 * 32;
        for (rgb, want) in [([0, 0, 255], 0x0000ff), ([0, 255, 0], 0x00ff00)] {
            assert!(live.write_rgba(&solid(rgb)));
            win.update(cx, |_, w, _| {
                w.repaint();
                assert!(!w.needs_render(), "a repaint is not a render");
            });
            let damage = cx.draw_damage(win.id);
            assert!(!damage.is_empty(), "the image is redrawn");
            for [x, y, w, h] in damage {
                assert!(x >= x0 && y >= y0 && x + w <= x1 && y + h <= y1,
                        "only the image is redrawn: {:?} in {:?}", [x, y, w, h], [x0, y0, x1, y1]);
            }
            assert_eq!(center(cx), want, "the repaint shows the new pixels");
        }
        assert_eq!(renders.get(), rendered, "the view did not render again");

        win.update(cx, |_, w, _| w.repaint());
        assert_eq!(cx.draw_damage(win.id), Vec::<[i32; 4]>::new(), "nothing was written: nothing to redraw");

        // a window that renders anyway renders in full
        assert!(live.write_rgba(&solid([255, 255, 0])));
        win.update(cx, |_, w, _| {
            w.refresh();
            w.repaint();
            assert!(w.needs_render());
        });
        assert_eq!(center(cx), 0xffff00);
        assert_eq!(renders.get(), rendered + 1);
    });
}
