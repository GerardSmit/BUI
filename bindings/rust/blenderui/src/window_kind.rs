//! Window kinds, decorations and layer-shell options (gpui's `WindowKind`,
//! `WindowDecorations` and `layer_shell`), sent to the host as window requests.

use std::ffi::CStr;
use std::ops::BitOr;

use crate::geometry::Pixels;

/// What a window is for (gpui's `WindowKind`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum WindowKind {
    #[default]
    Normal,
    /// No frame, above other windows.
    PopUp,
    /// Above other windows ("topmost"). A Wayland toplevel cannot ask for this:
    /// use [`WindowKind::LayerShell`] there.
    Floating,
    /// A wlr-layer-shell surface (Wayland compositors with layer shell: KDE Plasma,
    /// wlroots). Elsewhere it is a normal window.
    LayerShell(LayerShellOptions),
}

/// Who draws the window frame (gpui's `WindowDecorations`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowDecorations {
    /// The system's frame.
    #[default]
    Server,
    /// No frame: the app draws everything (no system resizing, snapping or shadow).
    Client,
    /// The system's frame without its title bar, where the system lets the app draw the title bar
    /// (Windows): the window still resizes, snaps, minimises and casts its shadow, and the app's
    /// title bar moves it ([`WindowControlArea`], [`Window::start_window_move`]). Elsewhere (X11,
    /// Wayland, macOS) the system's frame stays, as with [`WindowDecorations::Server`]; see
    /// [`Window::client_titlebar`].
    ///
    /// [`Window::start_window_move`]: crate::Window::start_window_move
    /// [`Window::client_titlebar`]: crate::Window::client_titlebar
    ClientTitlebar,
}

/// What part of a client-drawn title bar an element is (gpui's `WindowControlArea`), set with
/// [`Div::window_control_area`]. It acts in windows with [`Window::client_titlebar`] only.
///
/// [`Div::window_control_area`]: crate::Div::window_control_area
/// [`Window::client_titlebar`]: crate::Window::client_titlebar
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowControlArea {
    /// Moves the window as a title bar does: a left press on the element, or on a part of it
    /// without pointer listeners of its own, starts a move, a double click maximises or restores,
    /// a right press shows the window menu.
    Drag,
    /// The app's maximise button: on Windows 11 hovering it shows the system's snap layouts.
    /// Its clicks are the app's, as for any element.
    Max,
}

/// A layer-shell layer, bottom-most first.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Layer {
    Background = 0,
    Bottom = 1,
    Top = 2,
    #[default]
    Overlay = 3,
}

/// Whether a layer surface takes the keyboard.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum KeyboardInteractivity {
    #[default]
    None = 0,
    Exclusive = 1,
    OnDemand = 2,
}

/// Screen edges a layer surface sticks to: `Anchor::TOP | Anchor::LEFT`. Anchored to both
/// edges of an axis, the surface fills that axis.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Anchor(u8);

impl Anchor {
    pub const TOP: Anchor = Anchor(1);
    pub const BOTTOM: Anchor = Anchor(2);
    pub const LEFT: Anchor = Anchor(4);
    pub const RIGHT: Anchor = Anchor(8);
}

impl Anchor {
    /// The edges as the host's bit mask.
    pub(crate) const fn bits(self) -> u8 {
        self.0
    }
}

impl BitOr for Anchor {
    type Output = Anchor;

    fn bitor(self, rhs: Anchor) -> Anchor {
        Anchor(self.0 | rhs.0)
    }
}

/// gpui's `LayerShellOptions`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LayerShellOptions {
    pub layer: Layer,
    pub anchor: Anchor,
    /// Space the compositor keeps free for the surface (a panel); `None`: none.
    pub exclusive_zone: Option<Pixels>,
    pub keyboard_interactivity: KeyboardInteractivity,
}

/// A window request: key, then the two numbers `BK_window_wm` takes.
pub(crate) type Request = (&'static CStr, f64, f64);

impl WindowKind {
    /// The window requests that make a new window of this kind and decoration.
    pub(crate) fn requests(self, decorations: WindowDecorations) -> impl Iterator<Item = Request> {
        let (first, second) = match self {
            WindowKind::Normal => (None, None),
            WindowKind::PopUp | WindowKind::Floating => (Some((c"topmost", 1.0, 0.0)), None),
            WindowKind::LayerShell(o) => (
                Some((
                    c"layer",
                    f64::from(o.layer as u8),
                    f64::from(o.keyboard_interactivity as u8),
                )),
                Some((
                    c"anchor",
                    f64::from(o.anchor.bits()),
                    f64::from(o.exclusive_zone.map_or(0.0, |z| z.0)),
                )),
            ),
        };
        let frame = match self.frame(decorations) {
            HostFrame::System => None,
            HostFrame::NoTitlebar => Some((c"caption", 1.0, 0.0)),
            HostFrame::None => Some((c"override", 1.0, 0.0)),
        };
        [first, second, frame].into_iter().flatten()
    }

    /// The frame a window of this kind and decoration asks for: a pop-up has none, whatever the
    /// decoration.
    pub(crate) fn frame(self, decorations: WindowDecorations) -> HostFrame {
        match decorations {
            _ if self == WindowKind::PopUp => HostFrame::None,
            WindowDecorations::Server => HostFrame::System,
            WindowDecorations::Client => HostFrame::None,
            WindowDecorations::ClientTitlebar => HostFrame::NoTitlebar,
        }
    }
}

/// The frame the host gives a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HostFrame {
    System,
    /// The system's frame, its title bar drawn by the app ("caption"; Windows only).
    NoTitlebar,
    None,
}

impl HostFrame {
    /// Whether the app draws this frame's title bar on this platform.
    pub(crate) const fn client_titlebar(self) -> bool {
        matches!(self, HostFrame::NoTitlebar) && cfg!(windows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::px;

    fn requests(kind: WindowKind, decorations: WindowDecorations) -> Vec<Request> {
        kind.requests(decorations).collect()
    }

    #[test]
    fn normal_window_sends_nothing() {
        assert!(requests(WindowKind::Normal, WindowDecorations::Server).is_empty());
    }

    #[test]
    fn floating_is_topmost_and_pop_up_has_no_frame() {
        assert_eq!(
            requests(WindowKind::Floating, WindowDecorations::Server),
            [(c"topmost", 1.0, 0.0)]
        );
        assert_eq!(
            requests(WindowKind::PopUp, WindowDecorations::Server),
            [(c"topmost", 1.0, 0.0), (c"override", 1.0, 0.0)]
        );
        assert_eq!(
            requests(WindowKind::Normal, WindowDecorations::Client),
            [(c"override", 1.0, 0.0)]
        );
    }

    #[test]
    fn client_titlebar_keeps_the_frame_and_asks_for_the_caption() {
        assert_eq!(
            requests(WindowKind::Normal, WindowDecorations::ClientTitlebar),
            [(c"caption", 1.0, 0.0)]
        );
        assert_eq!(
            requests(WindowKind::Floating, WindowDecorations::ClientTitlebar),
            [(c"topmost", 1.0, 0.0), (c"caption", 1.0, 0.0)]
        );
    }

    #[test]
    fn pop_up_has_no_frame_whatever_the_decoration() {
        assert_eq!(
            requests(WindowKind::PopUp, WindowDecorations::ClientTitlebar),
            [(c"topmost", 1.0, 0.0), (c"override", 1.0, 0.0)]
        );
        assert!(!WindowKind::PopUp.frame(WindowDecorations::ClientTitlebar).client_titlebar());
    }

    #[test]
    fn only_windows_draws_the_client_titlebar() {
        let frame = |d| WindowKind::Normal.frame(d).client_titlebar();
        assert_eq!(frame(WindowDecorations::ClientTitlebar), cfg!(windows));
        assert!(!frame(WindowDecorations::Server));
        assert!(!frame(WindowDecorations::Client));
    }

    #[test]
    fn layer_shell_sends_layer_then_anchor() {
        let kind = WindowKind::LayerShell(LayerShellOptions {
            layer: Layer::Top,
            anchor: Anchor::TOP | Anchor::LEFT,
            exclusive_zone: Some(px(24.0)),
            keyboard_interactivity: KeyboardInteractivity::OnDemand,
        });
        assert_eq!(
            requests(kind, WindowDecorations::Server),
            [(c"layer", 2.0, 2.0), (c"anchor", 5.0, 24.0)]
        );
    }
}
