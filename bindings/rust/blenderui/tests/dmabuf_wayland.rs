//! DMA_BUF images on a Wayland subsurface (`Image::from_dmabufs`), against a
//! real compositor: a headless sway on the render node, three gbm buffers
//! filled with known colours, a native window showing them, and grim
//! screenshots of the output. Skips (with the reason) without sway, grim, a
//! render node or libgbm.
#![cfg(target_os = "linux")]

use std::ffi::{c_char, c_int, c_void, CString};
use std::io::{BufRead, BufReader};
use std::os::fd::{FromRawFd, OwnedFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use blenderui::prelude::*;
use blenderui::{DmaBufPlane, Image, MemoryState};

const RENDER_NODE: &str = "/dev/dri/renderD128";
const AB24: u32 = u32::from_le_bytes(*b"AB24");
const XB24: u32 = u32::from_le_bytes(*b"XB24");
const MOD_INVALID: u64 = 0x00ff_ffff_ffff_ffff;
const W: u32 = 320;
const H: u32 = 180;
const IMAGE_AT: (f32, f32) = (40.0, 40.0);
const MENU: (f32, f32, f32, f32) = (100.0, 90.0, 120.0, 60.0);
const COLOURS: [[u8; 3]; 3] = [[0xe0, 0x20, 0x20], [0x20, 0xc0, 0x40], [0x30, 0x50, 0xf0]];
const MENU_RGB: [u8; 3] = [0xf0, 0xf0, 0xf0];
const BACKGROUND: [u8; 3] = [0x20, 0x20, 0x28];

struct Sway {
    child: Child,
    socket: String,
    dir: PathBuf,
}

impl Sway {
    fn start(dir: &Path) -> Option<Self> {
        let config = dir.join("sway.conf");
        std::fs::write(&config, "default_border none\ndefault_floating_border none\nxwayland disable\n\
            output * bg #000000 solid_color\noutput * resolution 800x600 scale 1\n").ok()?;
        let runtime = std::env::var("XDG_RUNTIME_DIR").ok()?;
        let mut child = Command::new("sway")
            .args(["-V", "--unsupported-gpu", "-c"]).arg(&config)
            .env_remove("WAYLAND_DISPLAY").env_remove("DISPLAY").env_remove("SWAYSOCK")
            .env("XDG_RUNTIME_DIR", runtime)
            .env("WLR_BACKENDS", "headless").env("WLR_LIBINPUT_NO_DEVICES", "1")
            .env("WLR_RENDER_DRM_DEVICE", RENDER_NODE).env("WLR_RENDERER", "gles2")
            .stdout(Stdio::null()).stderr(Stdio::piped())
            .spawn().ok()?;
        let (tx, rx) = mpsc::channel();
        let log = child.stderr.take()?;
        std::thread::spawn(move || {
            for line in BufReader::new(log).lines().map_while(Result::ok) {
                if let Some((_, name)) = line.split_once("Running compositor on wayland display '") {
                    let _ = tx.send(name.trim_end_matches('\'').to_string());
                }
            }
        });
        match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(socket) => Some(Self { child, socket, dir: dir.to_path_buf() }),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                None
            }
        }
    }

    /// The output as straight RGBA rows, with its width.
    fn screenshot(&self, name: &str) -> (Vec<u8>, usize, PathBuf) {
        let path = self.dir.join(format!("{name}.png"));
        let ok = Command::new("grim").arg(&path).env("WAYLAND_DISPLAY", &self.socket).status()
            .is_ok_and(|s| s.success());
        assert!(ok, "grim failed");
        let image = Image::open(path.to_str().unwrap()).expect("the screenshot decodes");
        (image.to_rgba(), image.width as usize, path)
    }
}

impl Drop for Sway {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn rgb_at(shot: &(Vec<u8>, usize, PathBuf), x: f32, y: f32) -> [u8; 3] {
    let i = (y as usize * shot.1 + x as usize) * 4;
    [shot.0[i], shot.0[i + 1], shot.0[i + 2]]
}

fn near(a: [u8; 3], b: [u8; 3]) -> bool {
    a.iter().zip(b).all(|(&x, y)| x.abs_diff(y) <= 6)
}

unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(lib: *mut c_void, name: *const c_char) -> *mut c_void;
}

/// libgbm, loaded at run time.
struct Gbm {
    device: *mut c_void,
    bo_create: unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32) -> *mut c_void,
    bo_create_with_modifiers: unsafe extern "C" fn(*mut c_void, u32, u32, u32, *const u64, u32) -> *mut c_void,
    bo_get_fd: unsafe extern "C" fn(*mut c_void) -> c_int,
    bo_get_plane_count: unsafe extern "C" fn(*mut c_void) -> c_int,
    bo_get_stride_for_plane: unsafe extern "C" fn(*mut c_void, c_int) -> u32,
    bo_get_offset: unsafe extern "C" fn(*mut c_void, c_int) -> u32,
    bo_get_modifier: unsafe extern "C" fn(*mut c_void) -> u64,
    bo_map: unsafe extern "C" fn(*mut c_void, u32, u32, u32, u32, u32, *mut u32, *mut *mut c_void) -> *mut c_void,
    bo_unmap: unsafe extern "C" fn(*mut c_void, *mut c_void),
}

// SAFETY: the device is used by the driver thread alone.
unsafe impl Send for Gbm {}

/// One frame: its fd, plane layout and modifier.
struct Frame {
    fd: OwnedFd,
    planes: Vec<DmaBufPlane>,
    modifier: u64,
}

impl Gbm {
    fn open() -> Option<Self> {
        // SAFETY: dlopen/dlsym of libgbm's documented entry points, cast to
        // their C signatures; the render node fd stays open with the device.
        unsafe {
            let lib = dlopen(c"libgbm.so.1".as_ptr(), 2);
            if lib.is_null() {
                return None;
            }
            let sym = |name: &str| {
                let name = CString::new(name).unwrap();
                let p = dlsym(lib, name.as_ptr());
                (!p.is_null()).then_some(p)
            };
            let node = std::fs::OpenOptions::new().read(true).write(true).open(RENDER_NODE).ok()?;
            let create_device: unsafe extern "C" fn(c_int) -> *mut c_void = std::mem::transmute(sym("gbm_create_device")?);
            let device = create_device(std::os::fd::IntoRawFd::into_raw_fd(node));
            if device.is_null() {
                return None;
            }
            Some(Self {
                device,
                bo_create: std::mem::transmute(sym("gbm_bo_create")?),
                bo_create_with_modifiers: std::mem::transmute(sym("gbm_bo_create_with_modifiers")?),
                bo_get_fd: std::mem::transmute(sym("gbm_bo_get_fd")?),
                bo_get_plane_count: std::mem::transmute(sym("gbm_bo_get_plane_count")?),
                bo_get_stride_for_plane: std::mem::transmute(sym("gbm_bo_get_stride_for_plane")?),
                bo_get_offset: std::mem::transmute(sym("gbm_bo_get_offset")?),
                bo_get_modifier: std::mem::transmute(sym("gbm_bo_get_modifier")?),
                bo_map: std::mem::transmute(sym("gbm_bo_map")?),
                bo_unmap: std::mem::transmute(sym("gbm_bo_unmap")?),
            })
        }
    }

    /// A W x H buffer of `fourcc` with one of `modifiers`, every pixel `rgb`.
    fn frame(&self, fourcc: u32, modifiers: &[u64], rgb: [u8; 3]) -> Option<Frame> {
        const USE_RENDERING: u32 = 1 << 2;
        const TRANSFER_WRITE: u32 = 1 << 1;
        let explicit: Vec<u64> = if modifiers.contains(&0) {
            vec![0]
        } else {
            modifiers.iter().copied().filter(|&m| m != MOD_INVALID).collect()
        };
        // SAFETY: gbm calls on a live device; the mapping is W x H rows of
        // `stride` bytes, written then unmapped before the fd is shared.
        unsafe {
            let bo = if explicit.is_empty() {
                (self.bo_create)(self.device, W, H, fourcc, USE_RENDERING)
            } else {
                (self.bo_create_with_modifiers)(self.device, W, H, fourcc, explicit.as_ptr(), explicit.len() as u32)
            };
            if bo.is_null() {
                eprintln!("gbm_bo_create failed for {explicit:x?}");
                return None;
            }
            let (mut stride, mut data) = (0u32, std::ptr::null_mut());
            let map = (self.bo_map)(bo, 0, 0, W, H, TRANSFER_WRITE, &raw mut stride, &raw mut data);
            if map.is_null() {
                eprintln!("gbm_bo_map failed");
                return None;
            }
            for y in 0..H as usize {
                let row = std::slice::from_raw_parts_mut(map.cast::<u8>().add(y * stride as usize), W as usize * 4);
                for px in row.chunks_exact_mut(4) {
                    px.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 0xff]);
                }
            }
            (self.bo_unmap)(bo, data);
            let planes = (0..(self.bo_get_plane_count)(bo))
                .map(|i| DmaBufPlane { offset: u64::from((self.bo_get_offset)(bo, i)),
                                       stride: u64::from((self.bo_get_stride_for_plane)(bo, i)) })
                .collect();
            let fd = (self.bo_get_fd)(bo);
            let modifier = if explicit.is_empty() { MOD_INVALID } else { (self.bo_get_modifier)(bo) };
            (fd >= 0).then(|| Frame { fd: OwnedFd::from_raw_fd(fd), planes, modifier })
        }
    }
}

#[derive(Default)]
struct Shared {
    image: Option<Arc<Image>>,
    menu: bool,
}

struct GameView(Arc<Mutex<Shared>>);

impl Render for GameView {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let s = self.0.lock().unwrap();
        let bg = rgb(u32::from_be_bytes([0, BACKGROUND[0], BACKGROUND[1], BACKGROUND[2]]));
        let mut root = div().w(px(800.0)).h(px(600.0)).relative().bg(bg);
        if let Some(image) = &s.image {
            root = root.child(div().absolute().left(px(IMAGE_AT.0)).top(px(IMAGE_AT.1))
                .child(img().id("game").image(image.clone()).w(px(W as f32)).h(px(H as f32))));
        }
        if s.menu {
            let menu_bg = rgb(u32::from_be_bytes([0, MENU_RGB[0], MENU_RGB[1], MENU_RGB[2]]));
            root = root.child(div().id("menu").absolute().left(px(MENU.0)).top(px(MENU.1))
                .w(px(MENU.2)).h(px(MENU.3)).bg(menu_bg).rounded_md().shadow_lg());
        }
        root
    }
}

/// Runs `f` on the UI thread and returns what it returned.
fn on_ui<T: Send + 'static>(ui: &blenderui::UiSender, f: impl FnOnce(&mut App) -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    assert!(ui.send(move |cx| {
        let _ = tx.send(f(cx));
    }));
    rx.recv_timeout(Duration::from_secs(10)).expect("the UI thread answers")
}

/// Runs `f` on the window, on the UI thread.
fn in_window<T: Send + 'static>(ui: &blenderui::UiSender, win: &WindowHandle<GameView>,
                                f: impl FnOnce(&mut Window) -> T + Send + 'static) -> T {
    let win = win.clone();
    on_ui(ui, move |cx| win.update(cx, |_, w, _| f(w)).unwrap())
}

fn wait_until(what: &str, mut f: impl FnMut() -> bool) {
    let start = Instant::now();
    while !f() {
        assert!(start.elapsed() < Duration::from_secs(5), "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn a_wayland_window_composites_dmabuf_frames_on_a_subsurface() {
    let missing: Vec<&str> = [("sway", "sway"), ("grim", "grim")].iter()
        .filter(|(_, bin)| !Command::new("which").arg(bin).stdout(Stdio::null()).status().is_ok_and(|s| s.success()))
        .map(|(n, _)| *n).collect();
    if !missing.is_empty() || !Path::new(RENDER_NODE).exists() {
        eprintln!("skip: needs sway, grim and {RENDER_NODE} (missing: {missing:?})");
        return;
    }
    let Some(gbm) = Gbm::open() else {
        eprintln!("skip: no libgbm device on {RENDER_NODE}");
        return;
    };
    let dir = std::env::temp_dir().join(format!("bui-dmabuf-test-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let Some(sway) = Sway::start(&dir) else {
        eprintln!("skip: headless sway did not start");
        return;
    };
    // SAFETY: this test binary runs this one test; nothing reads the
    // environment concurrently before the application starts.
    unsafe {
        std::env::set_var("WAYLAND_DISPLAY", &sway.socket);
        std::env::remove_var("DISPLAY");
        std::env::remove_var("BUI_UI_SCALE");
    }

    let shared = Arc::new(Mutex::new(Shared::default()));
    let result: Arc<Mutex<Option<std::thread::Result<()>>>> = Arc::default();
    let (view_state, done) = (shared.clone(), result.clone());
    Application::new().run(move |cx| {
        let opts = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds { origin: point(px(0.0), px(0.0)), size: size(px(800.0), px(600.0)) })),
            ..Default::default()
        };
        let win = cx.open_window(opts, move |_, cx| cx.new(|_| GameView(view_state))).unwrap();
        let ui = cx.ui_sender();
        std::thread::spawn(move || {
            let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| drive(&ui, &gbm, &sway, &shared, win)));
            *done.lock().unwrap() = Some(outcome);
            let _ = ui.send(|cx| cx.quit());
        });
    });
    match result.lock().unwrap().take() {
        Some(Ok(())) => {}
        Some(Err(panic)) => std::panic::resume_unwind(panic),
        None => panic!("the driver never finished"),
    }
}

fn drive(ui: &blenderui::UiSender, gbm: &Gbm, sway: &Sway, shared: &Arc<Mutex<Shared>>, win: WindowHandle<GameView>) {
    wait_until("the first frame", || in_window(ui, &win, |w| w.presented_frames() > 0));
    let feedback = on_ui(ui, |_| blenderui::dmabuf_feedback()).expect("sway has linux-dmabuf");
    let (fourcc, modifiers) = feedback.formats.iter().find(|(f, _)| *f == AB24)
        .or_else(|| feedback.formats.iter().find(|(f, _)| *f == XB24))
        .cloned().expect("the feedback lists AB24 or XB24");
    eprintln!("feedback: main device {:#x}, {} formats; {} modifiers for {:?}", feedback.main_device,
              feedback.formats.len(), modifiers.len(), std::str::from_utf8(&fourcc.to_le_bytes()).unwrap());

    let frames: Vec<Frame> = COLOURS.iter().map(|&c| gbm.frame(fourcc, &modifiers, c).expect("gbm allocates")).collect();
    let planes = frames[0].planes.clone();
    let modifier = frames[0].modifier;
    let image = Arc::new(Image::from_dmabufs(frames.into_iter().map(|f| f.fd).collect(), planes, fourcc, modifier, W, H)
        .expect("a valid layout"));
    let view = image.clone();
    let state = shared.clone();
    in_window(ui, &win, move |w| {
        state.lock().unwrap().image = Some(view);
        w.refresh();
    });
    wait_until("the subsurface", || image.memory_state() != MemoryState::Pending);
    assert_eq!(image.memory_state(), MemoryState::Ready, "sway took the buffers");

    let game = {
        let win = win.clone();
        on_ui(ui, move |cx| cx.element_bounds(win.id, "game")).expect("the image is laid out")
    };
    let at = (game.origin.x, game.origin.y);
    let centre = (at.0 + W as f32 / 2.0, at.1 + H as f32 / 2.0);
    let corner = (at.0 + W as f32 - 2.0, at.1 + H as f32 - 2.0);
    let shows = |name: &str, want: [u8; 3]| {
        let start = Instant::now();
        loop {
            let shot = sway.screenshot(name);
            let got = [rgb_at(&shot, centre.0, centre.1), rgb_at(&shot, corner.0, corner.1)];
            if got.iter().all(|&c| near(c, want)) {
                return shot;
            }
            assert!(start.elapsed() < Duration::from_secs(3), "{name}: {got:?} where {want:?} should show ({})",
                    shot.2.display());
            std::thread::sleep(Duration::from_millis(30));
        }
    };
    let first = shows("frame0", COLOURS[0]);
    assert!(near(rgb_at(&first, at.0 + W as f32 + 40.0, at.1 + H as f32 + 40.0), BACKGROUND),
            "the window around it is drawn as before ({})", first.2.display());
    assert!(near(rgb_at(&first, at.0 - 2.0, centre.1), BACKGROUND), "nothing spills left of the element");
    assert!(near(rgb_at(&first, at.0 + W as f32 + 2.0, centre.1), BACKGROUND), "nor right of it");
    assert!(near(rgb_at(&first, at.0 + W as f32 - 1.0, at.1 + H as f32 - 1.0), COLOURS[0]), "the last pixel is the image's");
    assert!(image.take_released().is_empty(), "the memory shown is nobody's to write");

    let before = in_window(ui, &win, |w| w.presented_frames());
    let flip = |index: usize| {
        let image = image.clone();
        in_window(ui, &win, move |w| {
            assert!(image.show_memory(index));
            w.repaint();
        });
    };
    flip(1);
    shows("frame1", COLOURS[1]);
    let after = in_window(ui, &win, |w| w.presented_frames());
    assert_eq!(after, before, "a new game frame commits the subsurface alone, not the window");
    let mut released = Vec::new();
    wait_until("the compositor's release of frame 0", || {
        released.extend(image.take_released());
        !released.is_empty()
    });
    assert_eq!(released, vec![0], "the earlier memory comes back, once");
    std::thread::sleep(Duration::from_millis(100));
    assert!(image.take_released().is_empty(), "and only once");

    let state = shared.clone();
    in_window(ui, &win, move |w| {
        state.lock().unwrap().menu = true;
        w.refresh();
    });
    let menu = {
        let win = win.clone();
        wait_until("the menu's layout", || {
            let win = win.clone();
            on_ui(ui, move |cx| cx.element_bounds(win.id, "menu")).is_some()
        });
        on_ui(ui, move |cx| cx.element_bounds(win.id, "menu")).unwrap()
    };
    let inside_menu = (menu.origin.x + MENU.2 / 2.0, menu.origin.y + MENU.3 / 2.0);
    let start = Instant::now();
    loop {
        let shot = sway.screenshot("menu");
        if near(rgb_at(&shot, inside_menu.0, inside_menu.1), MENU_RGB) {
            assert!(near(rgb_at(&shot, corner.0, corner.1), COLOURS[1]), "the game shows around the menu");
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(3), "the menu over the game view is visible ({})", shot.2.display());
        std::thread::sleep(Duration::from_millis(30));
    }
    flip(2);
    let start = Instant::now();
    loop {
        let shot = sway.screenshot("frame2-menu");
        if near(rgb_at(&shot, inside_menu.0, inside_menu.1), MENU_RGB) && near(rgb_at(&shot, corner.0, corner.1), COLOURS[2]) {
            eprintln!("screenshot: {}", shot.2.display());
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(3), "the menu stays over a new game frame ({})", shot.2.display());
        std::thread::sleep(Duration::from_millis(30));
    }
    wait_until("the release of frame 1", || image.take_released() == vec![1]);

    let state = shared.clone();
    in_window(ui, &win, move |w| {
        state.lock().unwrap().image = None;
        w.refresh();
    });
    let start = Instant::now();
    loop {
        let shot = sway.screenshot("closed");
        if near(rgb_at(&shot, corner.0, corner.1), BACKGROUND) {
            break;
        }
        assert!(start.elapsed() < Duration::from_secs(3), "a view without the image drops its subsurface ({})", shot.2.display());
        std::thread::sleep(Duration::from_millis(30));
    }
}
