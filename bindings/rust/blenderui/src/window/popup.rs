//! Popup menus and tooltips: the kit's own (Blender's `interface_region_menu_popup.cc` and
//! `interface_region_tooltip.cc`), drawn in the window's top layer above the page and its
//! widgets.
//!
//! A menu asked for from a listener opens at the window's next render, when the anchor's box is
//! known again (a listener runs while the frame is lent out) and the kit has finished the input
//! that ran the listener. A picked row comes back as a `BK_EV_CALL` through the kit's `emit`,
//! queued and dispatched like every other kit event.
//!
//! Tooltips: a widget's `title` is its kit "description"; for the page's own boxes the window
//! tells the kit the title and box under the pointer ([`sys::BK_node_set_tip`]), and the kit
//! times, places and draws the tip as for a widget.

use std::borrow::Cow;
use std::cell::Cell;
use std::ffi::{c_char, c_int, c_void, CStr, CString};

use super::{App, Window, WindowId};
use crate::geometry::{point, size, Bounds, Pixels, Point};
use crate::layout::{id_key, Key};
use blenderui_sys as sys;

/// One row of a popup menu ([`Window::open_menu`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PopupItem<'a> {
    /// A row that can be picked: the menu's `on_pick` gets its `id`.
    Action {
        id: usize,
        label: Cow<'a, str>,
        /// Shown right-aligned (`Ctrl+S`); display only.
        shortcut: Option<Cow<'a, str>>,
        /// `Some`: a check box or a radio mark, on or off.
        mark: Option<MenuMark>,
        enabled: bool,
    },
    /// A row that opens its rows beside it.
    Submenu { label: Cow<'a, str>, items: Vec<PopupItem<'a>>, enabled: bool },
    /// The dimmed name of the rows under it, up to the next heading or separator; never picked.
    Heading(Cow<'a, str>),
    Separator,
}

/// The mark at the start of an action row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MenuMark {
    /// A setting of its own: a check box.
    Check(bool),
    /// A check box with an action separate from the row's label.
    CheckAction { on: bool, id: usize },
    /// A check box that toggles in place, optionally with its own action.
    Toggle { on: bool, check_id: Option<usize> },
    /// One choice of several: a round mark with a dot on the chosen one.
    Radio(bool),
}

impl<'a> PopupItem<'a> {
    pub fn action(id: usize, label: impl Into<Cow<'a, str>>) -> Self {
        PopupItem::Action { id, label: label.into(), shortcut: None, mark: None, enabled: true }
    }

    pub fn heading(label: impl Into<Cow<'a, str>>) -> Self {
        PopupItem::Heading(label.into())
    }

    pub fn submenu(label: impl Into<Cow<'a, str>>, items: Vec<PopupItem<'a>>) -> Self {
        PopupItem::Submenu { label: label.into(), items, enabled: true }
    }

    /// The shortcut shown on an action row.
    #[must_use]
    pub fn shortcut(mut self, keys: impl Into<Cow<'a, str>>) -> Self {
        if let PopupItem::Action { shortcut, .. } = &mut self {
            *shortcut = Some(keys.into());
        }
        self
    }

    /// A check box on an action row.
    #[must_use]
    pub fn checked(self, on: bool) -> Self {
        self.mark(MenuMark::Check(on))
    }

    /// Clicking the box or pressing Space picks `id`. Clicking the label or
    /// pressing Enter still picks the action row's original id.
    #[must_use]
    pub fn check_action(self, on: bool, id: usize) -> Self {
        self.mark(MenuMark::CheckAction { on, id })
    }

    /// After `checked` or `check_action`, toggle the mark without dismissing
    /// the menu. A separate label action still closes it.
    #[must_use]
    pub fn keep_open(mut self) -> Self {
        if let Self::Action { mark: Some(mark), .. } = &mut self {
            *mark = match *mark {
                MenuMark::Check(on) => MenuMark::Toggle { on, check_id: None },
                MenuMark::CheckAction { on, id } => MenuMark::Toggle { on, check_id: Some(id) },
                other => other,
            };
        }
        self
    }

    /// A radio mark on an action row: `on` for the chosen one of its choices.
    #[must_use]
    pub fn radio(self, on: bool) -> Self {
        self.mark(MenuMark::Radio(on))
    }

    #[must_use]
    pub fn mark(mut self, to: MenuMark) -> Self {
        if let PopupItem::Action { mark, .. } = &mut self {
            *mark = Some(to);
        }
        self
    }

    /// A disabled row is drawn dimmed and cannot be picked or opened.
    #[must_use]
    pub fn enabled(mut self, on: bool) -> Self {
        if let PopupItem::Action { enabled, .. } | PopupItem::Submenu { enabled, .. } = &mut self {
            *enabled = on;
        }
        self
    }
}

/// Where a popup menu opens.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PopupAnchor<'a> {
    /// Below the element with this `.id()`, left edges aligned and at least as wide; above it
    /// when there is no room below. At the pointer when no such element was rendered.
    Below(&'a str),
    /// At a point in logical pixels (a context menu).
    At(Point<Pixels>),
}

/// A row of an open menu, for tests ([`App::menu_rows`]).
#[derive(Clone, Debug, PartialEq)]
pub struct MenuRow {
    /// The label; "-" for a separator.
    pub text: String,
    /// Logical pixels in the window.
    pub bounds: Bounds<f32>,
}

type OnPick = Box<dyn Fn(usize, bool, &mut Window, &mut App)>;

/// The kit's rows of a menu: `top` and the submenus' arrays point into `strings` and `levels`,
/// whose heap buffers stay put while this value moves.
struct Spec {
    top: Vec<sys::BKMenuSpec>,
    _levels: Vec<Vec<sys::BKMenuSpec>>,
    _strings: Vec<CString>,
}

impl Spec {
    fn new(items: &[PopupItem<'_>], actions: &mut Vec<[usize; 2]>) -> Spec {
        let (mut strings, mut levels) = (Vec::new(), Vec::new());
        let top = rows(items, &mut strings, &mut levels, actions);
        Spec { top, _levels: levels, _strings: strings }
    }
}

fn keep(s: &str, strings: &mut Vec<CString>) -> *const c_char {
    let c = CString::new(s.replace('\0', "")).unwrap_or_default();
    let p = c.as_ptr();
    strings.push(c);
    p
}

fn rows(items: &[PopupItem<'_>], strings: &mut Vec<CString>, levels: &mut Vec<Vec<sys::BKMenuSpec>>,
        actions: &mut Vec<[usize; 2]>)
        -> Vec<sys::BKMenuSpec> {
    let blank = sys::BKMenuSpec {
        text: std::ptr::null(),
        icon: 0,
        shortcut: std::ptr::null(),
        checked: -1,
        enabled: 1,
        ref_: std::ptr::null_mut(),
        sub: std::ptr::null(),
        nsub: 0,
        fn_: None,
        data: std::ptr::null_mut(),
    };
    items.iter().map(|it| match it {
        PopupItem::Separator => blank,
        PopupItem::Heading(label) => sys::BKMenuSpec { text: keep(label, strings), checked: sys::BK_MENU_HEADING, ..blank },
        PopupItem::Action { id, label, shortcut, mark, enabled } => {
            let checkbox = |on: bool, action: Option<usize>, flags| {
                let state = match action {
                    Some(_) if on => sys::BK_MENU_CHECK_ACTION_ON,
                    Some(_) => sys::BK_MENU_CHECK_ACTION_OFF,
                    None => c_int::from(on),
                };
                (state | flags, action.unwrap_or(*id))
            };
            let (checked, check_id) = match *mark {
                None => (-1, *id),
                Some(MenuMark::Radio(on)) => (if on { sys::BK_MENU_RADIO_ON } else { sys::BK_MENU_RADIO_OFF }, *id),
                Some(MenuMark::Check(on)) => checkbox(on, None, 0),
                Some(MenuMark::CheckAction { on, id }) => checkbox(on, Some(id), 0),
                Some(MenuMark::Toggle { on, check_id }) => checkbox(on, check_id, sys::BK_MENU_KEEP_OPEN),
            };
            // A stable, one-based row token survives filtering and nested menus.
            actions.push([*id, check_id]);
            sys::BKMenuSpec {
                text: keep(label, strings),
                shortcut: shortcut.as_deref().map_or(std::ptr::null(), |s| keep(s, strings)),
                checked,
                enabled: c_int::from(*enabled),
                ref_: actions.len() as *mut c_void,
                ..blank
            }
        }
        PopupItem::Submenu { label, items, enabled } => {
            let sub = rows(items, strings, levels, actions);
            let (ptr, n) = (sub.as_ptr(), sub.len() as c_int);
            levels.push(sub);
            sys::BKMenuSpec { text: keep(label, strings), enabled: c_int::from(*enabled), sub: ptr, nsub: n, ..blank }
        }
    }).collect()
}

enum Place {
    Below(Key),
    At(f32, f32),
}

/// A window's popup and tooltip state.
#[derive(Default)]
pub(super) struct Popups {
    /// Asked for, opened at the next render.
    pending: Option<(Spec, Place, OnPick)>,
    /// The `on_pick` of the menu opened last.
    on_pick: Option<OnPick>,
    /// What the canvas's tip was last set to: (element, text, box in device pixels).
    tip: Option<(Key, String, [c_int; 4])>,
}

impl Window {
    /// Open a popup menu of `items` at `anchor`; `on_pick` runs with the `id` of the action row
    /// the user picks (on the UI thread, like a listener: update state and notify from it).
    /// Nothing runs when the menu is dismissed or the row is disabled. It replaces any open popup
    /// and opens at the window's next render.
    pub fn open_menu(&mut self, anchor: PopupAnchor<'_>, items: &[PopupItem<'_>],
                     on_pick: impl Fn(usize, &mut Window, &mut App) + 'static) {
        let place = match anchor {
            PopupAnchor::Below(id) => Place::Below(id_key(id)),
            PopupAnchor::At(p) => Place::At(p.x.0, p.y.0),
        };
        let mut actions = Vec::new();
        let spec = Spec::new(items, &mut actions);
        let pick: OnPick = Box::new(move |row, checkbox, window, app| {
            if let Some(ids) = actions.get(row) {
                on_pick(ids[usize::from(checkbox)], window, app);
            }
        });
        self.popups.pending = Some((spec, place, pick));
        self.dirty = true;
    }

    /// Close every popup of the window (menus, dropdown lists, pickers) and drop a menu asked
    /// for but not opened yet.
    pub fn close_popups(&mut self) {
        self.popups.pending = None;
        self.popups.on_pick = None;
        // SAFETY: the window's live context.
        unsafe { sys::BK_close_popups(self.ctx) };
    }

    /// Whether a popup is open, or a menu will open at the next render.
    pub fn has_popup(&self) -> bool {
        // SAFETY: the window's live context.
        self.popups.pending.is_some() || unsafe { sys::BK_popup_count(self.ctx) } > 0
    }

    /// Whether a tooltip is shown.
    pub fn tooltip_visible(&self) -> bool {
        // SAFETY: the window's live context.
        unsafe { sys::BK_tooltip_visible(self.ctx) != 0 }
    }

    /// Opens the menu asked for, now that the frame is back (from `rebuild`).
    pub(super) fn open_pending_popup(&mut self) {
        let Some((spec, place, on_pick)) = self.popups.pending.take() else { return };
        let s = self.scale;
        let (px_, py_) = self.pointer;
        let bounds = match place {
            Place::Below(key) => self.frame.as_ref()
                .and_then(|f| f.by_key().get(&key).map(|&i| f.nodes[i].bounds)),
            Place::At(..) => None,
        };
        let rect = match (bounds, place) {
            (Some(b), _) => [b.origin.x, b.origin.y, b.size.width, b.size.height],
            (None, Place::At(x, y)) => [x, y, 0.0, 0.0],
            (None, Place::Below(_)) => [px_.max(0.0), py_.max(0.0), 0.0, 0.0],
        }
        .map(|v| (v * s).round() as c_int);
        self.popups.on_pick = Some(on_pick);
        // SAFETY: a live context and canvas; the rows and their strings live through the call
        // (the kit copies them) and their refs are plain numbers it only hands back.
        unsafe {
            sys::BK_open_menu_below(self.ctx, self.canvas, spec.top.as_ptr(), spec.top.len() as c_int,
                                    std::ptr::null(), rect.as_ptr());
        }
    }

    /// A menu row was picked (`BK_EV_CALL`, its ref in `a`).
    pub(super) fn menu_picked(&mut self, token: f64, checkbox: bool, app: &mut App) {
        let row = (token as usize).wrapping_sub(1);
        let Some(f) = self.popups.on_pick.take() else { return };
        f(row, checkbox, self, app);
        if self.popups.on_pick.is_none() {
            self.popups.on_pick = Some(f);
        }
        self.dirty = true;
    }

    /// Tells the kit the title of the deepest element on `path` (under the pointer) that has one.
    pub(super) fn sync_tip(&mut self, path: &[Key]) {
        let Some(f) = &self.frame else { return };
        let by_key = f.by_key();
        let hit = path.iter().rev().find_map(|k| {
            let i = *by_key.get(k)?;
            f.attr(i, "title").filter(|t| !t.is_empty()).map(|t| (*k, t, f.nodes[i].bounds))
        });
        let s = self.scale;
        let now = hit.map(|(k, t, b)| {
            (k, t, [b.origin.x, b.origin.y, b.size.width, b.size.height].map(|v| (v * s).round() as c_int))
        });
        let same = match (&self.popups.tip, &now) {
            (Some((k0, t0, r0)), Some((k, t, r))) => k0 == k && t0 == t && r0 == r,
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        // The same element with a new title or box (a live count, a growing label) keeps its tip.
        let same_element = matches!((&self.popups.tip, &now), (Some((k0, ..)), Some((k, ..))) if k0 == k);
        let text = now.as_ref().map(|(_, t, _)| CString::new(t.replace('\0', "")).unwrap_or_default());
        let (text, rect) = (text.as_ref().map_or(std::ptr::null(), |c| c.as_ptr()), now.as_ref().map_or(std::ptr::null(), |(_, _, r)| r.as_ptr()));
        // SAFETY: the window's live canvas; the kit copies the text and the box.
        unsafe {
            if same_element {
                sys::BK_node_update_tip(self.canvas, text, rect);
            } else {
                sys::BK_node_set_tip(self.canvas, text, rect);
            }
        }
        self.popups.tip = now.map(|(k, t, r)| (k, t.to_owned(), r));
    }

    /// The rows of the topmost open menu.
    fn menu_rows(&self) -> Vec<MenuRow> {
        let s = self.scale;
        // SAFETY: the window's live context; popups and their row texts are read (and copied)
        // before anything can close them.
        unsafe {
            let Some(menu) = (0..sys::BK_popup_count(self.ctx)).rev()
                .map(|i| sys::BK_popup(self.ctx, i))
                .find(|&n| CStr::from_ptr(sys::BK_node_type(n)) == c"menu") else { return Vec::new() };
            (0..sys::BK_menu_row_count(menu)).map(|i| {
                let mut r = [0 as c_int; 4];
                sys::BK_menu_row_rect(menu, i, r.as_mut_ptr());
                let [x, y, w, h] = r.map(|v| v as f32 / s);
                MenuRow {
                    text: CStr::from_ptr(sys::BK_menu_row_text(menu, i)).to_string_lossy().into_owned(),
                    bounds: Bounds { origin: point(x, y), size: size(w, h) },
                }
            }).collect()
        }
    }
}

thread_local! {
    /// Headless windows' armed tooltip timers: (window, kit timer, milliseconds left), run down by
    /// [`App::advance_clock`].
    static TIP_TIMERS: Cell<Vec<(usize, c_int, f64)>> = const { Cell::new(Vec::new()) };
}

/// `BKHost.schedule` of a headless window that shows tooltips: the tooltip's timer waits for
/// virtual time; the custom nodes' frame timer stays off as it is without a schedule.
unsafe extern "C" fn on_schedule(data: *mut c_void, ms: c_int, timer: c_int) {
    const BK_TIMER_CUSTOM: c_int = -1;
    if timer == BK_TIMER_CUSTOM {
        return;
    }
    let window = data as usize;
    TIP_TIMERS.with(|t| {
        let mut v = t.take();
        v.retain(|(w, ..)| *w != window);
        v.push((window, timer, f64::from(ms)));
        t.set(v);
    });
}

impl App {
    /// Show tooltips in a headless window: after the kit's delay of virtual time
    /// ([`App::advance_clock`]) with the pointer resting on an element with a `title`. Headless
    /// windows show none otherwise; native windows always do.
    pub fn set_tooltips(&mut self, window: WindowId, on: bool) {
        let Some(w) = self.windows.get(window.0).and_then(|w| w.as_deref()) else { return };
        if w.native.is_some() {
            return;
        }
        let host = sys::BKHost { schedule: if on { Some(on_schedule) } else { None }, ..super::kit_host(window.0) };
        // SAFETY: the window's live context; the kit copies the host.
        unsafe { sys::BK_context_set_host(w.ctx, &host) };
        if !on {
            TIP_TIMERS.with(|t| {
                let mut v = t.take();
                v.retain(|(w, ..)| *w != window.0);
                t.set(v);
            });
        }
    }

    /// Runs headless tooltip timers down by `ms`, firing those that are due.
    pub(super) fn advance_tip_timers(&mut self, ms: f64) {
        let due: Vec<(usize, c_int)> = TIP_TIMERS.with(|t| {
            let mut v = t.take();
            for e in &mut v {
                e.2 -= ms;
            }
            let due = v.iter().filter(|e| e.2 <= 0.0).map(|e| (e.0, e.1)).collect();
            v.retain(|e| e.2 > 0.0);
            t.set(v);
            due
        });
        for (window, timer) in due {
            if let Some(w) = self.windows.get(window).and_then(|w| w.as_deref()) {
                // SAFETY: the window's live context.
                unsafe { sys::BK_timer(w.ctx, timer) };
            }
        }
    }

    /// The rows of the window's topmost open menu (none when no menu is open), placed as drawn.
    pub fn menu_rows(&mut self, window: WindowId) -> Vec<MenuRow> {
        self.flush();
        let placed = self.window(window).is_some_and(|w| {
            let rows = w.menu_rows();
            rows.is_empty() || rows.iter().any(|r| r.bounds.size.width > 0.0)
        });
        if !placed {
            // a headless context places popups when it first renders
            self.draw(window);
        }
        self.window(window).map(Window::menu_rows).unwrap_or_default()
    }

    /// Click the row labelled `label` of the window's topmost open menu. False when no open
    /// menu has such a row.
    pub fn simulate_menu_pick(&mut self, window: WindowId, label: &str) -> bool {
        let Some(row) = self.menu_rows(window).into_iter().find(|r| r.text == label) else { return false };
        let b = row.bounds;
        self.simulate_click(window, b.origin.x + b.size.width / 2.0, b.origin.y + b.size.height / 2.0);
        true
    }

    /// Press and release the right button at (x, y), as a native window passes it on (a
    /// context-menu press, then the raw release).
    pub fn simulate_right_click(&mut self, window: WindowId, x: f32, y: f32) {
        self.simulate_mouse_move(window, x, y);
        // SAFETY (both): the window's live context, as for every simulated input.
        self.input(window, |ctx, s| unsafe {
            sys::BK_context_menu(ctx, (x * s) as c_int, (y * s) as c_int, 0);
        });
        self.input(window, |ctx, s| unsafe {
            sys::BK_button(ctx, (x * s) as c_int, (y * s) as c_int, 3, 1, 0);
        });
    }

    /// Whether the window shows a tooltip.
    pub fn tooltip_visible(&mut self, window: WindowId) -> bool {
        self.flush();
        self.window(window).is_some_and(Window::tooltip_visible)
    }
}
