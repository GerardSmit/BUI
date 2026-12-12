/* Native window host (Win32). Other platforms: kit_window_x11.c (X11),
 * kit_window_null.c (none).
 *
 * A plain HWND that owns a BuiRaster and drives a BKContext: mouse and
 * keyboard messages go straight to BK_* input, redraw requests coalesce into
 * one posted render message, and the damaged tiles are blitted with
 * BUI_raster_present_native. Nothing on the input -> render -> present path
 * leaves C. Animations run vsync-paced (DwmFlush).
 *
 * SPDX-License-Identifier: GPL-2.0-or-later */

#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include "kit_intern.h"

#ifdef _WIN32

#  ifndef UNICODE
#    define UNICODE
#  endif
#  define WIN32_LEAN_AND_MEAN
#  include <windows.h>
#  include <dwmapi.h>   /* types only: the calls go through dwm_proc */
#  include <shellapi.h> /* types only: SHAppBarMessage is loaded when needed */
#  include <windowsx.h>

#  include "kit_ime_win32.h"

#  define WM_BK_RENDER (WM_APP + 1)
#  define WM_BK_MOVE (WM_APP + 2)    /* "move": the interactive move, outside the input handler */
#  define WM_BK_SYSMENU (WM_APP + 3) /* "sysmenu": the system menu at client point lp */
#  define ID_TIP 1
#  define ID_ANIM 2
#  define ID_WAKE 3 /* BK_TIMER_CUSTOM: custom nodes' frames */
#  define ID_GPU 4  /* checks the GPU device until it is ready */
#  define ID_USER_BASE 1000

/* How a transparent window shows its frame: UpdateLayeredWindow copies the software raster
 * (every frame, on the CPU); LAYER_GPU presents the Direct3D 11 frames to the window and DWM
 * blends their alpha (blur-behind), and falls back to LAYER_ULW without the device. */
enum { LAYER_NONE = 0, LAYER_ULW = 1, LAYER_GPU = 2 };

struct BKWindow {
  HWND hwnd;
  /* "confine": the client rectangle the pointer is held in while the window is active (0 x 0: none) */
  int confine_x, confine_y, confine_w, confine_h;
  int confine_held;
  BKContext *ctx;
  BKHost prev; /* the host's own callbacks (emit) */
  BuiRaster *raster;
  BKWindowCallbacks cb;
  int render_pending, frames, cursor, tip_id, next_timer, tracking, full;
  int want_frame, frame_vsync; /* BK_window_request_frame */
  LARGE_INTEGER frame_start;    /* when the last animation frame began */
  float scale;
  int min_w, min_h, max_w, max_h; /* client size limits (logical px; 0 = none) */
  int fixed_w, fixed_h;           /* axes the user may not resize (Tk's resizable) */
  int user_sizing;                /* inside a user move/resize loop */
  DWORD style;                    /* framed style restored by "override" 0 */
  int override;                   /* "override": no frame */
  int caption;                    /* "caption": the client area covers the title bar */
  RECT caption_max;               /* "caption_max_*": the app's maximise button (client px) */
  int nc_tracking;                /* TME_NONCLIENT leave tracking over caption_max */
  int frame_color;                /* "frame_color": 0xRRGGBB + 1, 0 for the system's */
  int layered;                    /* "transparent": a LAYER_* way to show per-pixel alpha */
  BYTE opacity;                   /* "alpha" as 0..255 */
  struct {                        /* LAYER_ULW: the frame as a DIB section */
    HDC dc;
    HBITMAP bmp, old;
    uint32_t *bits;
    int w, h;
  } layer;
  BKImeWin32 ime;                 /* the IME (GHOST_ImeWin32) */
  WPARAM last_vk;                 /* the virtual key of the last WM_KEYDOWN */
  struct WinTimer {               /* armed timers: reopen() moves them to the new window */
    UINT_PTR id;
    ULONGLONG due; /* GetTickCount64 */
  } *timers;
  int ntimers;
};

static int g_open = 0;

static void timer_arm(BKWindow *win, UINT_PTR id, UINT ms)
{
  int i = 0;
  while (i < win->ntimers && win->timers[i].id != id) {
    i++;
  }
  if (i == win->ntimers) {
    struct WinTimer *t = realloc(win->timers, sizeof(*t) * (size_t)(i + 1));
    if (t) {
      win->timers = t;
      win->ntimers++;
    }
    else {
      i = -1; /* not tracked: it only misses a reopen */
    }
  }
  if (i >= 0) {
    win->timers[i].id = id;
    win->timers[i].due = GetTickCount64() + ms;
  }
  SetTimer(win->hwnd, id, ms, NULL);
}

static void timer_kill(BKWindow *win, UINT_PTR id)
{
  KillTimer(win->hwnd, id);
  for (int i = 0; i < win->ntimers; i++) {
    if (win->timers[i].id == id) {
      win->timers[i] = win->timers[--win->ntimers];
      return;
    }
  }
}

/* The window handle changed: arm the timers again on it, for their time that is left. */
static void timers_rearm(BKWindow *win)
{
  const ULONGLONG now = GetTickCount64();
  for (int i = 0; i < win->ntimers; i++) {
    const ULONGLONG due = win->timers[i].due;
    SetTimer(win->hwnd, win->timers[i].id, (UINT)(due > now ? due - now : 1), NULL);
  }
}

/* Wake BK_window_run's GetMessage without WM_QUIT: a quit message would also
 * end any other loop on this thread (e.g. a Tk mainloop in the same app). */
static void wake_loop(void)
{
  PostThreadMessageW(GetCurrentThreadId(), WM_NULL, 0, 0);
}
static int g_quit = 0;
static int g_keep_alive = 0;
static int (*g_stop)(void) = NULL;

/* -- cross-thread wake: a message-only window on the loop's thread ------------------- */
#  define WM_BK_WAKE (WM_APP + 7)
static HWND g_wake_hwnd = NULL;
static void (*g_wake_cb)(void) = NULL;
static volatile LONG g_wake_pending = 0;
static void dpi_awareness(void);

static LRESULT CALLBACK wake_proc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp)
{
  if (msg == WM_BK_WAKE) {
    InterlockedExchange(&g_wake_pending, 0); /* wakes after this point post again */
    BK_image_poll(); /* decoded images: damage what shows them */
    if (g_wake_cb) {
      g_wake_cb();
    }
    return 0;
  }
  return DefWindowProcW(hwnd, msg, wp, lp);
}

int bk_window_wake_ready(void)
{
  if (g_wake_hwnd) {
    return 1;
  }
  dpi_awareness(); /* the message-only window can be the process's first HWND */
  WNDCLASSW wc = {0};
  wc.lpfnWndProc = wake_proc;
  wc.hInstance = GetModuleHandleW(NULL);
  wc.lpszClassName = L"BUIKitWake";
  RegisterClassW(&wc); /* fails harmlessly when already registered */
  g_wake_hwnd = CreateWindowExW(0, L"BUIKitWake", L"", 0, 0, 0, 0, 0, HWND_MESSAGE, NULL,
                                wc.hInstance, NULL);
  return g_wake_hwnd != NULL;
}

int BK_window_wake_init(void (*cb)(void))
{
  g_wake_cb = cb;
  return bk_window_wake_ready();
}

void BK_window_wake(void)
{
  if (g_wake_hwnd && InterlockedExchange(&g_wake_pending, 1) == 0) {
    PostMessageW(g_wake_hwnd, WM_BK_WAKE, 0, 0);
  }
}

void BK_window_set_keep_alive(int on)
{
  g_keep_alive = on;
}
static const wchar_t *k_class = L"BUIKitWindow";

int BK_window_supported(void)
{
  return 1;
}

/* A user32 function newer than the oldest Windows the kit runs on (NULL where it is missing). */
static FARPROC user32_proc(const char *name)
{
  HMODULE user32 = GetModuleHandleW(L"user32.dll");
  return user32 ? GetProcAddress(user32, name) : NULL;
}

static void dpi_awareness(void)
{
  static int done = 0;
  if (done) {
    return;
  }
  done = 1;
  typedef BOOL(WINAPI * SetCtx)(HANDLE);
  SetCtx set_ctx = (SetCtx)(void *)user32_proc("SetProcessDpiAwarenessContext");
  if (!set_ctx) {
    SetProcessDPIAware();
  }
  else if (!set_ctx((HANDLE)-4 /* PER_MONITOR_AWARE_V2 */) && GetLastError() == ERROR_INVALID_PARAMETER) {
    set_ctx((HANDLE)-3 /* PER_MONITOR_AWARE on Windows 10 before 1703 */);
  }
}

/* Use the system DPI only until Windows has chosen a monitor for the window. */
static UINT window_dpi(HWND hwnd)
{
  typedef UINT(WINAPI * GetDpi)(HWND);
  GetDpi get = (GetDpi)(void *)user32_proc("GetDpiForWindow");
  const UINT dpi = (get && hwnd) ? get(hwnd) : 0;
  if (dpi) {
    return dpi;
  }
  HDC dc = GetDC(NULL);
  const int system_dpi = GetDeviceCaps(dc, LOGPIXELSX);
  ReleaseDC(NULL, dc);
  return system_dpi > 0 ? (UINT)system_dpi : 96;
}

static float window_dpi_scale(UINT dpi)
{
  const char *env = getenv("BUI_UI_SCALE");
  const float fixed = env ? (float)atof(env) : 0.0f;
  return BK_CLAMP(fixed > 0 ? fixed : dpi / 96.0f, 0.5f, 4.0f);
}

/* The sizing border's thickness at the window's DPI: the band along the top of a client-drawn
 * caption that resizes the window, as the system's border does on the other edges. */
static int frame_thickness(HWND hwnd)
{
  typedef int(WINAPI * MetricsFn)(int, UINT);
  MetricsFn metrics = (MetricsFn)(void *)user32_proc("GetSystemMetricsForDpi");
  if (!metrics) {
    return GetSystemMetrics(SM_CYFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER);
  }
  const UINT dpi = window_dpi(hwnd);
  return metrics(SM_CYFRAME, dpi) + metrics(SM_CXPADDEDBORDER, dpi);
}

/* Client rectangle `r` grown to the window rectangle with `style`'s frame, at the window's DPI
 * (the system DPI before the window exists). A client-drawn caption has no title bar to add:
 * WM_NCCALCSIZE gives the client area the window's top. */
static void frame_rect(const BKWindow *win, RECT *r, DWORD style)
{
  typedef BOOL(WINAPI * AdjustFn)(LPRECT, DWORD, BOOL, DWORD, UINT);
  AdjustFn adjust = (AdjustFn)(void *)user32_proc("AdjustWindowRectExForDpi");
  const LONG top = r->top;
  if (adjust && win->hwnd) {
    adjust(r, style, FALSE, 0, window_dpi(win->hwnd));
  }
  else {
    AdjustWindowRect(r, style, FALSE);
  }
  if (win->caption) {
    r->top = top;
  }
}

/* A maximised window whose client area covers the whole monitor keeps an auto-hide taskbar from
 * showing: leave the taskbar a sliver on its edge to show from (as the system frame does). */
static void autohide_taskbar_gap(HWND hwnd, RECT *client)
{
  typedef UINT_PTR(WINAPI * AppBarFn)(DWORD, PAPPBARDATA);
  static AppBarFn appbar = NULL;
  static int loaded = 0;
  if (!loaded) {
    loaded = 1;
    HMODULE shell = LoadLibraryW(L"shell32.dll");
    appbar = shell ? (AppBarFn)(void *)GetProcAddress(shell, "SHAppBarMessage") : NULL;
  }
  APPBARDATA state = {sizeof(state)};
  if (!appbar || !(appbar(ABM_GETSTATE, &state) & ABS_AUTOHIDE)) {
    return;
  }
  MONITORINFO mi = {sizeof(mi)};
  if (!GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mi)) {
    return;
  }
  enum { GAP = 2 };
  static const UINT edges[4] = {ABE_LEFT, ABE_TOP, ABE_RIGHT, ABE_BOTTOM};
  for (int i = 0; i < 4; i++) {
    APPBARDATA bar = {sizeof(bar)};
    bar.uEdge = edges[i];
    bar.rc = mi.rcMonitor; /* ABM_GETAUTOHIDEBAREX: the bar on this edge of this monitor */
    if (!appbar(ABM_GETAUTOHIDEBAREX, &bar)) {
      continue;
    }
    switch (edges[i]) {
      case ABE_LEFT:
        client->left += GAP;
        break;
      case ABE_TOP:
        client->top += GAP;
        break;
      case ABE_RIGHT:
        client->right -= GAP;
        break;
      default:
        client->bottom -= GAP;
        break;
    }
  }
}

static wchar_t *utf8_to_wide(const char *s)
{
  const int n = MultiByteToWideChar(CP_UTF8, 0, s ? s : "", -1, NULL, 0);
  wchar_t *w = (wchar_t *)malloc(sizeof(wchar_t) * (size_t)n);
  MultiByteToWideChar(CP_UTF8, 0, s ? s : "", -1, w, n);
  return w;
}

static char *wide_to_utf8(const wchar_t *w, int len)
{
  const int n = WideCharToMultiByte(CP_UTF8, 0, w, len, NULL, 0, NULL, NULL);
  char *s = (char *)malloc((size_t)n + 1);
  WideCharToMultiByte(CP_UTF8, 0, w, len, s, n, NULL, NULL);
  s[n] = 0;
  return s;
}

/* -- host services -- */

static void host_request(void *data)
{
  BKWindow *win = (BKWindow *)data;
  if (win->hwnd && !win->render_pending) {
    win->render_pending = 1;
    PostMessageW(win->hwnd, WM_BK_RENDER, 0, 0);
  }
}

static HCURSOR cursor_handle(int c)
{
  LPCWSTR id = IDC_ARROW;
  switch (c) {
    case BK_CURSOR_EW:
      id = IDC_SIZEWE;
      break;
    case BK_CURSOR_NS:
      id = IDC_SIZENS;
      break;
    case BK_CURSOR_TEXT:
      id = IDC_IBEAM;
      break;
    case BK_CURSOR_CROSSHAIR:
      id = IDC_CROSS;
      break;
    case BK_CURSOR_HAND:
      id = IDC_HAND;
      break;
    case BK_CURSOR_MOVE:
      id = IDC_SIZEALL;
      break;
    case BK_CURSOR_NESW:
      id = IDC_SIZENESW;
      break;
    case BK_CURSOR_NWSE:
      id = IDC_SIZENWSE;
      break;
    case BK_CURSOR_NOT_ALLOWED:
      id = IDC_NO;
      break;
    case BK_CURSOR_WAIT:
      id = IDC_WAIT;
      break;
    case BK_CURSOR_PROGRESS:
      id = IDC_APPSTARTING;
      break;
    case BK_CURSOR_NONE:
      return NULL;
  }
  return LoadCursorW(NULL, id);
}

/* Holds the pointer in the confine rectangle (screen coordinates), or lets it go. */
static void apply_confine(BKWindow *win, int active)
{
  if (!active || win->confine_w <= 0 || win->confine_h <= 0 || !win->hwnd || IsIconic(win->hwnd)) {
    if (win->confine_held) {
      ClipCursor(NULL);
      win->confine_held = 0;
    }
    return;
  }
  POINT o = {win->confine_x, win->confine_y};
  ClientToScreen(win->hwnd, &o);
  const RECT r = {o.x, o.y, o.x + win->confine_w, o.y + win->confine_h};
  win->confine_held = ClipCursor(&r) != 0;
}

static void host_set_cursor(void *data, int cursor)
{
  BKWindow *win = (BKWindow *)data;
  win->cursor = cursor;
  SetCursor(cursor_handle(cursor));
}

static void host_warp(void *data, int x, int y)
{
  BKWindow *win = (BKWindow *)data;
  POINT p = {x, y};
  ClientToScreen(win->hwnd, &p);
  SetCursorPos(p.x, p.y);
}

static char *host_clipboard_get(void *data)
{
  BKWindow *win = (BKWindow *)data;
  char *out = NULL;
  if (!OpenClipboard(win->hwnd)) {
    return NULL;
  }
  HANDLE h = GetClipboardData(CF_UNICODETEXT);
  if (h) {
    const wchar_t *w = (const wchar_t *)GlobalLock(h);
    if (w) {
      out = wide_to_utf8(w, -1);
      GlobalUnlock(h);
    }
  }
  CloseClipboard();
  return out;
}

static void host_clipboard_set(void *data, const char *text)
{
  BKWindow *win = (BKWindow *)data;
  wchar_t *w = utf8_to_wide(text);
  const size_t bytes = (wcslen(w) + 1) * sizeof(wchar_t);
  if (OpenClipboard(win->hwnd)) {
    EmptyClipboard();
    HGLOBAL h = GlobalAlloc(GMEM_MOVEABLE, bytes);
    if (h) {
      memcpy(GlobalLock(h), w, bytes);
      GlobalUnlock(h);
      SetClipboardData(CF_UNICODETEXT, h);
    }
    CloseClipboard();
  }
  free(w);
}

static void host_schedule(void *data, int ms, int timer)
{
  BKWindow *win = (BKWindow *)data;
  if (timer == BK_TIMER_CUSTOM) { /* its own timer: tooltips keep theirs */
    timer_arm(win, ID_WAKE, (UINT)(ms > 0 ? ms : 1));
    return;
  }
  win->tip_id = timer;
  timer_arm(win, ID_TIP, (UINT)ms);
}

static void host_emit(void *data, BKNode *node, int kind, void *ref, double a, double b)
{
  BKWindow *win = (BKWindow *)data;
  if (win->prev.emit) {
    win->prev.emit(win->prev.data, node, kind, ref, a, b);
  }
}

/* -- rendering -- */

static FARPROC dwm_proc(const char *name)
{
  static HMODULE dwm = NULL;
  static int loaded = 0;
  if (!loaded) {
    loaded = 1;
    dwm = LoadLibraryW(L"dwmapi.dll");
  }
  return dwm ? GetProcAddress(dwm, name) : NULL;
}

static HRESULT dwm_attribute(HWND hwnd, DWORD attr, const void *value, DWORD size)
{
  typedef HRESULT(WINAPI * SetFn)(HWND, DWORD, LPCVOID, DWORD);
  SetFn set = (SetFn)(void *)dwm_proc("DwmSetWindowAttribute");
  return set ? set(hwnd, attr, value, size) : E_NOTIMPL;
}

/* "frame_color": the frame's border and title bar colour where DWM takes one (Windows 11), and its
 * dark style (Windows 10 2004+, 11) for a dark colour; 0: the system's. The DWMWA_* numbers are
 * spelled out: older SDKs do not name them. */
static void apply_frame_color(BKWindow *win)
{
  enum { DARK = 20, DARK_BEFORE_2004 = 19, BORDER_COLOR = 34, CAPTION_COLOR = 35 };
  const int on = win->frame_color != 0;
  const unsigned rgb = on ? (unsigned)(win->frame_color - 1) : 0u;
  const BYTE r = (BYTE)(rgb >> 16), g = (BYTE)(rgb >> 8), b = (BYTE)rgb;
  const BOOL dark = on && (r * 299 + g * 587 + b * 114) < 128 * 1000; /* Rec. 601 luma */
  if (FAILED(dwm_attribute(win->hwnd, DARK, &dark, sizeof(dark)))) {
    dwm_attribute(win->hwnd, DARK_BEFORE_2004, &dark, sizeof(dark));
  }
  const COLORREF color = on ? RGB(r, g, b) : 0xFFFFFFFFu; /* DWMWA_COLOR_DEFAULT */
  dwm_attribute(win->hwnd, BORDER_COLOR, &color, sizeof(color));
  dwm_attribute(win->hwnd, CAPTION_COLOR, &color, sizeof(color));
}

typedef HRESULT(WINAPI *DwmFlushFn)(void);

static void vsync(void)
{
  static DwmFlushFn flush = NULL;
  static int loaded = 0;
  if (!loaded) {
    loaded = 1;
    flush = (DwmFlushFn)(void *)dwm_proc("DwmFlush");
  }
  if (flush) {
    flush();
  }
  else {
    Sleep(8);
  }
}

/* The primary display's refresh interval in ms. */
static double refresh_ms(void)
{
  static double ms = 0.0;
  if (ms <= 0.0) {
    DEVMODEW dm;
    memset(&dm, 0, sizeof(dm));
    dm.dmSize = sizeof(dm);
    const int hz = EnumDisplaySettingsW(NULL, ENUM_CURRENT_SETTINGS, &dm) ? (int)dm.dmDisplayFrequency : 0;
    ms = 1000.0 / (hz > 1 ? hz : 60);
  }
  return ms;
}

/* The device starts on a worker thread. The timer switches the window over when it is ready. */
static void gpu_attach(BKWindow *win)
{
  if (BUI_raster_gpu_attach(win->raster, win->hwnd, 0)) {
    timer_arm(win, ID_GPU, (UINT)refresh_ms());
  }
}

/* Milliseconds since the current animation frame began. */
static double frame_ms(const BKWindow *win)
{
  LARGE_INTEGER now, freq;
  QueryPerformanceCounter(&now);
  QueryPerformanceFrequency(&freq);
  return (double)(now.QuadPart - win->frame_start.QuadPart) * 1000.0 / (double)freq.QuadPart;
}

/* Tells the platform what the kit's IME state needs (wm_window.cc WM_window_IME_begin / _reposition /
 * _end): on while a field takes text, restarted when another field takes over, the candidate
 * window following the caret. BK_ime_state reports only changes, so this costs nothing otherwise. */
static void ime_sync(BKWindow *win)
{
  BKImeState s;
  if (!BK_ime_state(win->ctx, &s)) {
    return;
  }
  if (!s.enabled) {
    bk_ime_win32_end(&win->ime, win->hwnd);
    return;
  }
  if (s.restart) {
    bk_ime_win32_end(&win->ime, win->hwnd); /* textedit_ime_begin ends first, then begins */
  }
  bk_ime_win32_begin(&win->ime, win->hwnd, s.x, s.y, s.x, s.y, s.restart != 0);
}

/* The raster on screen: a layered window shows the whole frame, the others the damage. */
static void gpu_window_check(BKWindow *win);

static void layer_free(BKWindow *win)
{
  if (win->layer.old) {
    SelectObject(win->layer.dc, win->layer.old);
  }
  if (win->layer.bmp) {
    DeleteObject(win->layer.bmp);
  }
  if (win->layer.dc) {
    DeleteDC(win->layer.dc);
  }
  memset(&win->layer, 0, sizeof(win->layer));
}

/* The DIB section at the frame's size; true when it was made now (its pixels are empty). */
static bool layer_fit(BKWindow *win, int w, int h)
{
  if (win->layer.bmp && win->layer.w == w && win->layer.h == h) {
    return false;
  }
  layer_free(win);
  BITMAPINFO bmi;
  memset(&bmi, 0, sizeof(bmi));
  bmi.bmiHeader.biSize = sizeof(BITMAPINFOHEADER);
  bmi.bmiHeader.biWidth = w;
  bmi.bmiHeader.biHeight = -h; /* top-down, like the raster */
  bmi.bmiHeader.biPlanes = 1;
  bmi.bmiHeader.biBitCount = 32;
  bmi.bmiHeader.biCompression = BI_RGB;
  win->layer.dc = CreateCompatibleDC(NULL);
  win->layer.bmp = win->layer.dc ? CreateDIBSection(win->layer.dc, &bmi, DIB_RGB_COLORS,
                                                    (void **)&win->layer.bits, NULL, 0) :
                                   NULL;
  if (!win->layer.bmp) {
    layer_free(win);
    return false;
  }
  win->layer.old = (HBITMAP)SelectObject(win->layer.dc, win->layer.bmp);
  win->layer.w = w;
  win->layer.h = h;
  return true;
}

/* LAYER_ULW: the changed pixels go to the DIB, which UpdateLayeredWindow then shows whole.
 * The raster is premultiplied 0xAARRGGBB, as ULW_ALPHA with AC_SRC_ALPHA needs. */
static void present_layered(BKWindow *win, int full)
{
  BuiRaster *r = win->raster;
  const int w = BUI_raster_width(r), h = BUI_raster_height(r);
  const uint32_t *pix = BUI_raster_pixels(r);
  if (w <= 0 || h <= 0 || !pix) {
    return;
  }
  full |= layer_fit(win, w, h);
  if (!win->layer.bmp) {
    return;
  }
  const int(*rects)[4];
  const int n = BUI_raster_damage(r, &rects);
  if (full) {
    memcpy(win->layer.bits, pix, (size_t)w * (size_t)h * sizeof(uint32_t));
  }
  for (int i = 0; i < n && !full; i++) {
    for (int y = rects[i][1]; y < rects[i][1] + rects[i][3]; y++) {
      memcpy(win->layer.bits + (size_t)y * w + rects[i][0], pix + (size_t)y * w + rects[i][0],
             (size_t)rects[i][2] * sizeof(uint32_t));
    }
  }
  const BLENDFUNCTION blend = {AC_SRC_OVER, 0, win->opacity, AC_SRC_ALPHA};
  const POINT src = {0, 0};
  SIZE size = {w, h}; /* a layered window's surface follows this size, not the window's */
  UpdateLayeredWindow(win->hwnd, NULL, NULL, &size, win->layer.dc, &src, 0,
                      (BLENDFUNCTION *)&blend, ULW_ALPHA);
}

static void present(BKWindow *win, int full)
{
  if (win->layered == LAYER_ULW) {
    present_layered(win, full);
  }
  else {
    BUI_raster_present_native(win->raster, win->hwnd, full);
  }
}

static void do_render(BKWindow *win)
{
  gpu_window_check(win);
  RECT rc;
  GetClientRect(win->hwnd, &rc);
  const int w = BK_MAX(1, rc.right - rc.left), h = BK_MAX(1, rc.bottom - rc.top);
  const int resized = BUI_raster_width(win->raster) != w || BUI_raster_height(win->raster) != h;
  /* BUI_PROFILE: kit raster and present times, averaged over 60 frames */
  static int prof = -1;
  static double acc_render, acc_present;
  static int acc_n;
  LARGE_INTEGER t0, t1, t2, freq;
  if (prof < 0) {
    prof = getenv("BUI_PROFILE") != NULL;
  }
  QueryPerformanceCounter(&t0);
  if (BUI_raster_gpu_poll(win->raster)) {
    win->full = 1; /* the renderer changed: its frame starts empty */
  }
  const int regions = BK_render(win->ctx, win->raster, w, h, win->full);
  ime_sync(win); /* the draw placed the caret */
  QueryPerformanceCounter(&t1);
  const int full = resized || win->full;
  win->full = 0;
  if (regions || full) {
    present(win, full);
    win->frames++;
  }
  QueryPerformanceCounter(&t2);
  if (prof) {
    QueryPerformanceFrequency(&freq);
    acc_render += (double)(t1.QuadPart - t0.QuadPart) * 1000.0 / (double)freq.QuadPart;
    acc_present += (double)(t2.QuadPart - t1.QuadPart) * 1000.0 / (double)freq.QuadPart;
    if (++acc_n == 60) {
      fprintf(stderr, "kit ms: raster %.2f  present %.2f  (%dx%d)\n", acc_render / 60,
              acc_present / 60, w, h);
      acc_render = acc_present = 0;
      acc_n = 0;
    }
  }
  if (BK_animating(win->ctx)) {
    vsync(); /* pace animation frames to the display */
    host_request(win);
  }
}

/* -- input mapping -- */

static int mods_now(WPARAM wp, int mouse)
{
  int m = 0;
  if (GetKeyState(VK_SHIFT) < 0) {
    m |= BK_SHIFT;
  }
  if (GetKeyState(VK_CONTROL) < 0) {
    m |= BK_CTRL;
  }
  if (GetKeyState(VK_MENU) < 0) {
    m |= BK_ALT;
  }
  if (mouse && (wp & MK_LBUTTON)) {
    m |= BK_BUTTON1;
  }
  return m;
}

static const char *vk_keysym(WPARAM vk, char *buf)
{
  switch (vk) {
    case VK_LEFT: return "Left";
    case VK_RIGHT: return "Right";
    case VK_UP: return "Up";
    case VK_DOWN: return "Down";
    case VK_HOME: return "Home";
    case VK_END: return "End";
    case VK_PRIOR: return "Prior";
    case VK_NEXT: return "Next";
    case VK_RETURN: return "Return";
    case VK_ESCAPE: return "Escape";
    case VK_BACK: return "BackSpace";
    case VK_DELETE: return "Delete";
    case VK_TAB: return "Tab";
    case VK_INSERT: return "Insert";
    case VK_SHIFT: return "Shift_L";
    case VK_CONTROL: return "Control_L";
    case VK_MENU: return "Alt_L";
    case VK_SUBTRACT: return "KP_Subtract";
    case VK_OEM_MINUS: return "minus";
    case VK_SPACE: return "space";
  }
  if (vk >= VK_F1 && vk <= VK_F24) {
    snprintf(buf, 8, "F%d", (int)(vk - VK_F1 + 1));
    return buf;
  }
  if ((vk >= 'A' && vk <= 'Z') || (vk >= '0' && vk <= '9')) {
    buf[0] = (char)((vk >= 'A' && vk <= 'Z') ? vk - 'A' + 'a' : vk);
    buf[1] = 0;
    return buf;
  }
  return NULL;
}

/* -- client-drawn caption ("caption") -- */

/* A screen point (mouse wheel and WM_NC* messages) in client pixels. */
static POINT client_point(HWND hwnd, LPARAM lp)
{
  POINT p = {GET_X_LPARAM(lp), GET_Y_LPARAM(lp)};
  ScreenToClient(hwnd, &p);
  return p;
}

static void mouse_press(BKWindow *win, int x, int y, int mods)
{
  SetCapture(win->hwnd);
  SetFocus(win->hwnd);
  BK_press(win->ctx, x, y, mods);
}

/* The client area covers the title bar; the system frame keeps its sizing borders at the sides and
 * bottom (with the shadow, snapping and the window buttons' keyboard shortcuts). Maximised, the
 * window hangs past the monitor by the frame on every side: the top is inset like the sides. */
static void caption_calc_size(HWND hwnd, WPARAM wp, LPARAM lp)
{
  NCCALCSIZE_PARAMS *p = (NCCALCSIZE_PARAMS *)lp;
  const RECT outer = p->rgrc[0];
  DefWindowProcW(hwnd, WM_NCCALCSIZE, wp, lp);
  RECT *client = &p->rgrc[0];
  client->top = outer.top;
  if (IsZoomed(hwnd) && !IsIconic(hwnd)) {
    client->top += client->left - outer.left;
    autohide_taskbar_gap(hwnd, client);
  }
}

/* The system answers for its borders; in the client area the top band resizes (there is no
 * border above it) and the app's maximise button answers HTMAXBUTTON (Windows 11's snap layouts). */
static LRESULT caption_hit_test(BKWindow *win, HWND hwnd, WPARAM wp, LPARAM lp)
{
  const LRESULT hit = DefWindowProcW(hwnd, WM_NCHITTEST, wp, lp);
  if (hit != HTCLIENT) {
    return hit;
  }
  const POINT p = client_point(hwnd, lp);
  const DWORD style = (DWORD)GetWindowLongPtrW(hwnd, GWL_STYLE);
  if (!IsZoomed(hwnd) && (style & WS_THICKFRAME) && !win->fixed_h && p.y < frame_thickness(hwnd)) {
    return HTTOP;
  }
  return PtInRect(&win->caption_max, p) ? HTMAXBUTTON : HTCLIENT;
}

/* The window's system menu at screen point `at`, its items enabled as the window's state allows. */
static void show_system_menu(HWND hwnd, POINT at)
{
  HMENU menu = GetSystemMenu(hwnd, FALSE);
  if (!menu) {
    return;
  }
  const BOOL zoomed = IsZoomed(hwnd);
  const DWORD style = (DWORD)GetWindowLongPtrW(hwnd, GWL_STYLE);
  const UINT cmds[5] = {SC_RESTORE, SC_MOVE, SC_SIZE, SC_MINIMIZE, SC_MAXIMIZE};
  const int on[5] = {zoomed || IsIconic(hwnd), !zoomed, !zoomed && (style & WS_THICKFRAME) != 0,
                     (style & WS_MINIMIZEBOX) != 0, !zoomed && (style & WS_MAXIMIZEBOX) != 0};
  for (int i = 0; i < 5; i++) {
    EnableMenuItem(menu, cmds[i], MF_BYCOMMAND | (on[i] ? MF_ENABLED : MF_GRAYED));
  }
  SetMenuDefaultItem(menu, SC_CLOSE, FALSE);
  const UINT align = GetSystemMetrics(SM_MENUDROPALIGNMENT) ? TPM_RIGHTALIGN : TPM_LEFTALIGN;
  const UINT cmd = (UINT)TrackPopupMenu(menu, TPM_RETURNCMD | TPM_RIGHTBUTTON | align, at.x, at.y, 0,
                                        hwnd, NULL);
  if (cmd) {
    PostMessageW(hwnd, WM_SYSCOMMAND, cmd, 0);
  }
}

/* A system loop (move, menu) swallowed the release of the button that started it: give the kit
 * that release, so its press does not stay held. The loop may have closed the window. */
static void release_after_loop(HWND hwnd, int button)
{
  BKWindow *win = (BKWindow *)GetWindowLongPtrW(hwnd, GWLP_USERDATA);
  if (!win || !win->hwnd) {
    return;
  }
  POINT p;
  GetCursorPos(&p);
  ScreenToClient(hwnd, &p);
  if (button == 1) {
    ReleaseCapture();
    BK_release(win->ctx, p.x, p.y, mods_now(0, 0));
  }
  else {
    BK_button(win->ctx, p.x, p.y, button, 1, mods_now(0, 0));
  }
}

/* The mouse button held now (1 left, 3 right, 0 none), for release_after_loop. */
static int held_button(void)
{
  return GetKeyState(VK_LBUTTON) < 0 ? 1 : GetKeyState(VK_RBUTTON) < 0 ? 3 : 0;
}

static LRESULT window_message(BKWindow *win, HWND hwnd, UINT msg, WPARAM wp, LPARAM lp)
{
  BKContext *ctx = win->ctx;
  switch (msg) {
    case WM_BK_RENDER:
      if (win->want_frame && win->cb.on_frame) {
        /* render_pending is still set: edits made here join this frame */
        win->want_frame = 0;
        QueryPerformanceCounter(&win->frame_start);
        win->cb.on_frame(win->cb.data, win);
        if (!win->hwnd) { /* the frame callback can close the window (as on X11, Wayland and Cocoa) */
          return 0;
        }
      }
      win->render_pending = 0;
      do_render(win);
      if (win->want_frame) { /* the host asked for the next frame */
        bk_frame_ms = frame_ms(win);
        bk_frame_budget_ms = win->frame_vsync ? refresh_ms() : 0.0;
        if (win->frame_vsync && bk_frame_ms < refresh_ms() - 1.5) {
          vsync(); /* early: wait for the next refresh; late: start right away */
        }
        host_request(win);
      }
      else {
        bk_frame_ms = 0.0; /* the animation ended */
      }
      return 0;
    case WM_PAINT: {
      PAINTSTRUCT ps;
      BeginPaint(hwnd, &ps);
      EndPaint(hwnd, &ps);
      win->full = 1;
      do_render(win);
      return 0;
    }
    case WM_ERASEBKGND:
      if (win->layered == LAYER_GPU) { /* zero alpha: DWM blends the surface with what is behind */
        RECT rc;
        GetClientRect(hwnd, &rc);
        PatBlt((HDC)wp, 0, 0, rc.right, rc.bottom, BLACKNESS);
      }
      return 1;
    case WM_SIZE:
      if (GetActiveWindow() == hwnd) {
        apply_confine(win, 1);
      }
      if (win->user_sizing && wp != SIZE_MINIMIZED) {
        /* Paint the new client area inside the system's modal sizing loop. Shrinking
         * need not expose any pixels, and posted renders can trail the drag. */
        RedrawWindow(hwnd, NULL, NULL, RDW_INVALIDATE | RDW_UPDATENOW);
      }
      else {
        host_request(win);
      }
      return 0;
    case WM_MOVE:
      if (GetActiveWindow() == hwnd) {
        apply_confine(win, 1);
      }
      break;
    case WM_DPICHANGED: {
      /* SetWindowPos can paint synchronously during a drag. Measure at the new DPI first. */
      win->scale = window_dpi_scale(HIWORD(wp));
      BK_set_scale(win->scale);
      BK_node_relayout(ctx->root);
      const RECT *r = (const RECT *)lp;
      SetWindowPos(hwnd, NULL, r->left, r->top, r->right - r->left, r->bottom - r->top,
                   SWP_NOZORDER | SWP_NOACTIVATE);
      return 0;
    }
    case WM_NCCALCSIZE:
      if (win->caption && wp) {
        caption_calc_size(hwnd, wp, lp);
        return 0;
      }
      break;
    case WM_NCHITTEST:
      if (win->caption) {
        return caption_hit_test(win, hwnd, wp, lp);
      }
      break;
    /* the app's maximise button answers HTMAXBUTTON: its pointer input is the app's, as in the
     * client area (the system's own button tracking would maximise on release by itself) */
    case WM_NCMOUSEMOVE:
      if (wp == HTMAXBUTTON) {
        if (!win->nc_tracking) {
          TRACKMOUSEEVENT t = {sizeof(t), TME_LEAVE | TME_NONCLIENT, hwnd, 0};
          TrackMouseEvent(&t);
          win->nc_tracking = 1;
        }
        const POINT p = client_point(hwnd, lp);
        BK_motion(ctx, p.x, p.y, mods_now(0, 0));
      }
      break;
    case WM_NCMOUSELEAVE:
      win->nc_tracking = 0;
      if (GetCapture() != hwnd) {
        BK_motion(ctx, -100000, -100000, 0);
      }
      break;
    case WM_NCLBUTTONDOWN:
      if (wp == HTMAXBUTTON) {
        const POINT p = client_point(hwnd, lp);
        mouse_press(win, p.x, p.y, mods_now(MK_LBUTTON, 1));
        return 0;
      }
      break;
    case WM_NCLBUTTONUP:
      if (wp == HTMAXBUTTON) {
        const POINT p = client_point(hwnd, lp);
        ReleaseCapture();
        BK_release(ctx, p.x, p.y, mods_now(0, 0));
        return 0;
      }
      break;
    case WM_BK_MOVE: {
      POINT p;
      GetCursorPos(&p);
      ReleaseCapture();
      /* the system's move loop, as from a title bar: Aero Snap, drag-to-restore; returns when the
       * button is released */
      SendMessageW(hwnd, WM_NCLBUTTONDOWN, HTCAPTION, MAKELPARAM(p.x, p.y));
      release_after_loop(hwnd, 1);
      return 0;
    }
    case WM_BK_SYSMENU: {
      POINT p = {GET_X_LPARAM(lp), GET_Y_LPARAM(lp)};
      ClientToScreen(hwnd, &p);
      show_system_menu(hwnd, p);
      if (wp) {
        release_after_loop(hwnd, (int)wp);
      }
      return 0;
    }
    case WM_SETCURSOR:
      if (LOWORD(lp) == HTCLIENT) {
        SetCursor(cursor_handle(win->cursor));
        return TRUE;
      }
      break;
    case WM_MOUSEMOVE:
      if (!win->tracking) {
        TRACKMOUSEEVENT t = {sizeof(t), TME_LEAVE, hwnd, 0};
        TrackMouseEvent(&t);
        win->tracking = 1;
      }
      BK_motion(ctx, GET_X_LPARAM(lp), GET_Y_LPARAM(lp), mods_now(wp, 1));
      return 0;
    case WM_MOUSELEAVE:
      win->tracking = 0;
      if (GetCapture() != hwnd) {
        BK_motion(ctx, -100000, -100000, 0);
      }
      return 0;
    case WM_LBUTTONDOWN:
      mouse_press(win, GET_X_LPARAM(lp), GET_Y_LPARAM(lp), mods_now(wp, 1));
      return 0;
    case WM_LBUTTONUP:
      ReleaseCapture();
      BK_release(ctx, GET_X_LPARAM(lp), GET_Y_LPARAM(lp), mods_now(wp, 1));
      return 0;
    case WM_RBUTTONDOWN:
      BK_context_menu(ctx, GET_X_LPARAM(lp), GET_Y_LPARAM(lp), mods_now(wp, 1));
      return 0;
    case WM_RBUTTONUP:
    case WM_MBUTTONDOWN:
    case WM_MBUTTONUP:
      BK_button(ctx, GET_X_LPARAM(lp), GET_Y_LPARAM(lp), msg == WM_RBUTTONUP ? 3 : 2,
                msg != WM_MBUTTONDOWN, mods_now(wp, 1));
      return 0;
    case WM_KEYUP:
    case WM_SYSKEYUP: {
      char buf[8];
      const char *ks = vk_keysym(wp, buf);
      if (ks) {
        BK_key_release(ctx, ks, mods_now(0, 0));
      }
      break;
    }
    case WM_ENTERSIZEMOVE:
    case WM_EXITSIZEMOVE:
      win->user_sizing = msg == WM_ENTERSIZEMOVE;
      break;
    case WM_GETMINMAXINFO: {
      MINMAXINFO *mm = (MINMAXINFO *)lp;
      if (win->user_sizing && (win->fixed_w || win->fixed_h)) { /* only the user is limited */
        RECT wr;
        GetWindowRect(hwnd, &wr);
        if (win->fixed_w) {
          mm->ptMinTrackSize.x = mm->ptMaxTrackSize.x = wr.right - wr.left;
        }
        if (win->fixed_h) {
          mm->ptMinTrackSize.y = mm->ptMaxTrackSize.y = wr.bottom - wr.top;
        }
        return 0;
      }
      const DWORD style = (DWORD)GetWindowLongPtrW(hwnd, GWL_STYLE);
      if (win->min_w || win->min_h) {
        RECT r = {0, 0, (LONG)(win->min_w * win->scale), (LONG)(win->min_h * win->scale)};
        frame_rect(win, &r, style);
        mm->ptMinTrackSize.x = win->min_w ? r.right - r.left : mm->ptMinTrackSize.x;
        mm->ptMinTrackSize.y = win->min_h ? r.bottom - r.top : mm->ptMinTrackSize.y;
      }
      if (win->max_w || win->max_h) {
        RECT r = {0, 0, (LONG)(win->max_w * win->scale), (LONG)(win->max_h * win->scale)};
        frame_rect(win, &r, style);
        mm->ptMaxTrackSize.x = win->max_w ? r.right - r.left : mm->ptMaxTrackSize.x;
        mm->ptMaxTrackSize.y = win->max_h ? r.bottom - r.top : mm->ptMaxTrackSize.y;
      }
      return 0;
    }
    case WM_MOUSEWHEEL: {
      const POINT p = client_point(hwnd, lp);
      /* precise: touchpads send fractions of a notch (WHEEL_DELTA) */
      BK_scroll(ctx, p.x, p.y, 0.0f, (float)GET_WHEEL_DELTA_WPARAM(wp) / WHEEL_DELTA,
                mods_now(0, 0));
      return 0;
    }
    case WM_MOUSEHWHEEL: { /* tilt wheel / sideways swipe: > 0 right */
      const POINT p = client_point(hwnd, lp);
      BK_scroll(ctx, p.x, p.y, (float)GET_WHEEL_DELTA_WPARAM(wp) / WHEEL_DELTA, 0.0f,
                mods_now(0, 0));
      return 0;
    }
    /* -- input methods: GHOST_SystemWin32.cc's IME cases, see kit_ime_win32.h -- */
    case WM_INPUTLANGCHANGE:
      bk_ime_win32_update_input_language(&win->ime);
      bk_ime_win32_update_conversion_status(&win->ime, hwnd);
      break;
    case WM_IME_NOTIFY: /* conversion status when the IME or its input mode changes */
      if (wp == IMN_SETOPENSTATUS || wp == IMN_SETCONVERSIONMODE) {
        bk_ime_win32_update_conversion_status(&win->ime, hwnd);
      }
      break;
    case WM_IME_SETCONTEXT:
      bk_ime_win32_update_input_language(&win->ime);
      bk_ime_win32_update_conversion_status(&win->ime, hwnd);
      bk_ime_win32_create_window(&win->ime, hwnd);
      bk_ime_win32_cleanup_composition(&win->ime, hwnd);
      bk_ime_win32_check_first(&win->ime, hwnd);
      break;
    case WM_IME_STARTCOMPOSITION: {
      BKImeEvent e;
      bk_ime_win32_create_window(&win->ime, hwnd);
      bk_ime_win32_reset_composition(&win->ime);
      bk_ime_win32_empty_event(&win->ime, &e);
      BK_ime_event(ctx, BK_IME_COMPOSITION_START, &e);
      return 0; /* no DefWindowProc: the kit draws the composition, not the system */
    }
    case WM_IME_COMPOSITION: {
      BKImeEvent e;
      bk_ime_win32_update_window(&win->ime, hwnd);
      bk_ime_win32_update_info(&win->ime, hwnd, &e);
      BK_ime_event(ctx, BK_IME_COMPOSITION, &e);
      return 0;
    }
    case WM_IME_ENDCOMPOSITION: {
      BKImeEvent e;
      bk_ime_win32_reset_composition(&win->ime);
      bk_ime_win32_destroy_window(&win->ime, hwnd);
      bk_ime_win32_empty_event(&win->ime, &e);
      BK_ime_event(ctx, BK_IME_COMPOSITION_END, &e);
      return 0;
    }
    case WM_KEYDOWN:
    case WM_SYSKEYDOWN: {
      win->last_vk = wp;
      char buf[8];
      const int mods = mods_now(0, 0);
      const char *ks = vk_keysym(wp, buf);
      const int is_char_key = ks && ((wp >= 'A' && wp <= 'Z') || (wp >= '0' && wp <= '9') ||
                                     wp == VK_SPACE || wp == VK_OEM_MINUS);
      /* printable keys arrive as WM_CHAR unless Ctrl/Alt are held */
      if (ks && (!is_char_key || (mods & (BK_CTRL | BK_ALT)))) {
        if (BK_key(ctx, "", ks, mods)) {
          return 0;
        }
      }
      if (msg == WM_SYSKEYDOWN) {
        break; /* Alt+F4 and the system menu */
      }
      return 0;
    }
    case WM_CHAR: {
      static wchar_t high = 0;
      wchar_t wc[3] = {(wchar_t)wp, 0, 0};
      if (wp >= 0xD800 && wp <= 0xDBFF) {
        high = (wchar_t)wp;
        return 0;
      }
      if (wp >= 0xDC00 && wp <= 0xDFFF && high) {
        wc[0] = high;
        wc[1] = (wchar_t)wp;
        high = 0;
      }
      if (wc[0] < 32 || wc[0] == 127 || (GetKeyState(VK_CONTROL) < 0 && GetKeyState(VK_MENU) >= 0)) {
        return 0; /* control characters: handled as keys */
      }
      /* a character key the IME handles itself must not also be typed (IsImeKeyEvent) */
      if (wc[0] < 0x80 &&
          bk_ime_win32_is_ime_key_event(&win->ime, (char)wc[0], win->last_vk == VK_DECIMAL))
      {
        return 0;
      }
      char *text = wide_to_utf8(wc, -1);
      const char *keysym = (text[0] == ' ' && !text[1]) ? "space" :
                           (text[0] == '-' && !text[1]) ? "minus" :
                                                          text;
      BK_key(ctx, text, keysym, mods_now(0, 0));
      free(text);
      return 0;
    }
    case WM_TIMER:
      if (wp == ID_TIP) {
        timer_kill(win, ID_TIP);
        BK_timer(ctx, win->tip_id);
      }
      else if (wp == ID_WAKE) {
        timer_kill(win, ID_WAKE);
        BK_timer(ctx, BK_TIMER_CUSTOM);
      }
      else if (wp == ID_GPU) {
        /* a GPU device that is ready switches an idle window over too */
        if (!BUI_raster_gpu_pending(win->raster)) {
          timer_kill(win, ID_GPU);
        }
        else if (BUI_raster_gpu_poll(win->raster)) {
          timer_kill(win, ID_GPU);
          win->full = 1;
          host_request(win);
        }
        gpu_window_check(win);
      }
      else if (wp >= ID_USER_BASE) {
        timer_kill(win, wp);
        if (win->cb.on_timer) {
          win->cb.on_timer(win->cb.data, win, (int)(wp - ID_USER_BASE));
        }
      }
      return 0;
    case WM_ACTIVATE:
      apply_confine(win, LOWORD(wp) != WA_INACTIVE); /* Windows drops the clip on deactivation */
      bk_window_focus(win->ctx, win, &win->cb, LOWORD(wp) != WA_INACTIVE);
      break;
    case WM_CLOSE:
      if (win->cb.on_close && !win->cb.on_close(win->cb.data, win)) {
        return 0;
      }
      DestroyWindow(hwnd);
      return 0;
    case WM_DESTROY:
      apply_confine(win, 0);
      win->hwnd = NULL;
      if (--g_open <= 0) {
        wake_loop();
      }
      return 0;
  }
  return DefWindowProcW(hwnd, msg, wp, lp);
}

static LRESULT CALLBACK wndproc(HWND hwnd, UINT msg, WPARAM wp, LPARAM lp)
{
  BKWindow *win = (BKWindow *)GetWindowLongPtrW(hwnd, GWLP_USERDATA);
  if (!win) {
    return DefWindowProcW(hwnd, msg, wp, lp);
  }
  /* Drawing and input share the kit's widget metrics. A nested message can belong
   * to another monitor, so restore the calling window's scale on return. */
  const float previous = BK_scale();
  BK_set_scale(win->scale);
  const LRESULT result = window_message(win, hwnd, msg, wp, lp);
  BK_set_scale(previous);
  return result;
}

BKWindow *BK_window_new(BKContext *ctx, const char *title, int width, int height)
{
  dpi_awareness();
  static int registered = 0;
  HINSTANCE inst = GetModuleHandleW(NULL);
  if (!registered) {
    WNDCLASSEXW wc = {sizeof(wc)};
    wc.lpfnWndProc = wndproc;
    wc.hInstance = inst;
    wc.hCursor = NULL; /* WM_SETCURSOR */
    wc.lpszClassName = k_class;
    wc.hIcon = LoadIconW(NULL, (LPCWSTR)IDI_APPLICATION);
    if (!RegisterClassExW(&wc)) {
      return NULL;
    }
    registered = 1;
  }
  BKWindow *win = (BKWindow *)calloc(1, sizeof(BKWindow));
  bk_ime_win32_init(&win->ime);
  win->ctx = ctx;
  win->prev = ctx->host;
  win->raster = BUI_raster_create(1, 1);
  win->next_timer = 1;
  win->opacity = 255;
  const UINT initial_dpi = window_dpi(NULL);
  win->scale = window_dpi_scale(initial_dpi);
  RECT r = {0, 0, (LONG)(width * win->scale), (LONG)(height * win->scale)};
  AdjustWindowRect(&r, WS_OVERLAPPEDWINDOW, FALSE);
  wchar_t *wt = utf8_to_wide(title);
  win->hwnd = CreateWindowExW(0, k_class, wt, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN,
                              CW_USEDEFAULT, CW_USEDEFAULT, r.right - r.left, r.bottom - r.top,
                              NULL, NULL, inst, NULL);
  free(wt);
  if (!win->hwnd) {
    BUI_raster_free(win->raster);
    free(win);
    return NULL;
  }
  SetWindowLongPtrW(win->hwnd, GWLP_USERDATA, (LONG_PTR)win);
  g_open++;
  const UINT dpi = window_dpi(win->hwnd);
  if (dpi != initial_dpi) {
    win->scale = window_dpi_scale(dpi);
    BK_window_set_size(win, width, height);
  }
  BK_set_scale(win->scale);
  if (BUI_gpu_default()) {
    gpu_attach(win);
  }
  BKHost host = {win,           host_request,       host_set_cursor, host_warp,
                 host_clipboard_get, host_clipboard_set, host_schedule, host_emit};
  BK_context_set_host(ctx, &host);
  return win;
}

void BK_window_free(BKWindow *win)
{
  if (!win) {
    return;
  }
  if (win->hwnd) {
    SetWindowLongPtrW(win->hwnd, GWLP_USERDATA, 0);
    DestroyWindow(win->hwnd);
    if (--g_open <= 0) {
      wake_loop();
    }
  }
  if (win->ctx) {
    BK_context_set_host(win->ctx, &win->prev);
  }
  layer_free(win);
  BUI_raster_free(win->raster);
  bk_ime_win32_free(&win->ime);
  free(win->timers);
  free(win);
}

void BK_window_set_callbacks(BKWindow *win, const BKWindowCallbacks *cb)
{
  win->cb = *cb;
}

void BK_window_show(BKWindow *win)
{
  if (win->hwnd) {
    ShowWindow(win->hwnd, SW_SHOW);
    UpdateWindow(win->hwnd);
  }
}

void BK_window_close(BKWindow *win)
{
  if (win->hwnd) {
    DestroyWindow(win->hwnd);
  }
}

int BK_window_is_open(BKWindow *win)
{
  return win && win->hwnd != NULL;
}

void BK_window_set_title(BKWindow *win, const char *title)
{
  if (win->hwnd) {
    wchar_t *w = utf8_to_wide(title);
    SetWindowTextW(win->hwnd, w);
    free(w);
  }
}

void BK_window_set_size(BKWindow *win, int width, int height)
{
  if (!win->hwnd) {
    return;
  }
  RECT r = {0, 0, (LONG)(width * win->scale), (LONG)(height * win->scale)};
  frame_rect(win, &r, (DWORD)GetWindowLongPtrW(win->hwnd, GWL_STYLE));
  SetWindowPos(win->hwnd, NULL, 0, 0, r.right - r.left, r.bottom - r.top,
               SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE);
}

void BK_window_get_size(BKWindow *win, int *w, int *h)
{
  RECT rc = {0, 0, 0, 0};
  if (win->hwnd) {
    GetClientRect(win->hwnd, &rc);
  }
  *w = rc.right;
  *h = rc.bottom;
}

BuiRaster *BK_window_raster(BKWindow *win)
{
  return win->raster;
}

void BK_window_set_gpu(BKWindow *win, int on)
{
  if (win && on && win->layered != LAYER_ULW) { /* that way of showing alpha is software */
    gpu_attach(win);
    host_request(win);
  }
}

int BK_window_gpu(BKWindow *win)
{
  return win && BUI_raster_is_gpu(win->raster);
}

int BK_window_frames(BKWindow *win)
{
  return win->frames;
}

void BK_window_render_now(BKWindow *win)
{
  if (win->hwnd) {
    const float previous = BK_scale();
    BK_set_scale(win->scale);
    win->render_pending = 0;
    do_render(win);
    BK_set_scale(previous);
  }
}

int BK_window_timer(BKWindow *win, int ms)
{
  const int id = win->next_timer++;
  if (win->hwnd) {
    timer_arm(win, ID_USER_BASE + (UINT_PTR)id, (UINT)BK_MAX(0, ms));
  }
  return id;
}

void BK_window_request_frame(BKWindow *win, int vsync)
{
  win->want_frame = 1;
  win->frame_vsync = vsync;
  host_request(win);
}

void BK_window_cancel_timer(BKWindow *win, int id)
{
  if (win->hwnd) {
    timer_kill(win, ID_USER_BASE + (UINT_PTR)id);
  }
}

void *BK_window_handle(BKWindow *win)
{
  return win->hwnd;
}

static void set_style(HWND hwnd, DWORD style)
{
  SetWindowLongPtrW(hwnd, GWL_STYLE, (LONG_PTR)(style | (GetWindowLongPtrW(hwnd, GWL_STYLE) &
                                                         WS_VISIBLE)));
  SetWindowPos(hwnd, NULL, 0, 0, 0, 0,
               SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED);
}

/* No frame while "override" or "transparent" is on: a layered window is drawn from the
 * raster alone. */
static void set_frame(BKWindow *win)
{
  if (!win->style) {
    win->style = (DWORD)GetWindowLongPtrW(win->hwnd, GWL_STYLE) & ~WS_VISIBLE;
  }
  set_style(win->hwnd,
            (win->override || win->layered) ? WS_POPUP | WS_CLIPCHILDREN : win->style);
}

/* The "alpha" of a window that is not transparent: one opacity for the whole window. */
static void set_opacity(BKWindow *win)
{
  const LONG_PTR ex = GetWindowLongPtrW(win->hwnd, GWL_EXSTYLE);
  SetWindowLongPtrW(win->hwnd, GWL_EXSTYLE, ex | WS_EX_LAYERED);
  SetLayeredWindowAttributes(win->hwnd, 0, win->opacity, LWA_ALPHA);
}

/* The same window made again with other extended styles (UpdateLayeredWindow fails once
 * SetLayeredWindowAttributes was used: WS_EX_LAYERED must be made again). */
static int reopen(BKWindow *win, LONG_PTR ex)
{
  HWND old = win->hwnd;
  RECT rc;
  wchar_t title[256];
  GetWindowRect(old, &rc);
  GetWindowTextW(old, title, 256);
  const LONG_PTR style = GetWindowLongPtrW(old, GWL_STYLE);
  HWND h = CreateWindowExW((DWORD)ex, k_class, title, (DWORD)(style & ~WS_VISIBLE), rc.left,
                           rc.top, rc.right - rc.left, rc.bottom - rc.top, NULL, NULL,
                           GetModuleHandleW(NULL), NULL);
  if (!h) {
    return 0;
  }
  SetWindowLongPtrW(old, GWLP_USERDATA, 0); /* the old window's messages end here */
  SetWindowLongPtrW(h, GWLP_USERDATA, (LONG_PTR)win);
  win->hwnd = h;
  timers_rearm(win);
  if (win->frame_color) {
    apply_frame_color(win);
  }
  DestroyWindow(old);
  if (style & WS_VISIBLE) {
    ShowWindow(h, SW_SHOW);
  }
  return 1;
}

/* Per-pixel alpha for a window drawn by the GPU: DWM uses the alpha channel of the surface that
 * Present fills (DwmEnableBlurBehindWindow over the whole client area). */
static void set_blur_behind(HWND hwnd, int on)
{
  typedef HRESULT(WINAPI * BlurFn)(HWND, const DWM_BLURBEHIND *);
  BlurFn blur = (BlurFn)(void *)dwm_proc("DwmEnableBlurBehindWindow");
  if (blur) {
    DWM_BLURBEHIND bb = {
        DWM_BB_ENABLE | DWM_BB_BLURREGION, on, CreateRectRgn(0, 0, -1, -1), FALSE};
    blur(hwnd, &bb);
    DeleteObject(bb.hRgnBlur);
  }
}

/* "transparent": per-pixel alpha. The raster keeps alpha and has no frame to draw (the
 * window has none either). The GPU renderer stays only with LAYER_GPU. */
static void set_layering(BKWindow *win, int mode)
{
  if (mode == win->layered) {
    return;
  }
  const int gpu = BUI_raster_is_gpu(win->raster) || BUI_raster_gpu_pending(win->raster);
  const LONG_PTR old_ex = GetWindowLongPtrW(win->hwnd, GWL_EXSTYLE);
  const LONG_PTR ex = (mode == LAYER_ULW) ? old_ex | WS_EX_LAYERED :
                                            old_ex & ~(LONG_PTR)WS_EX_LAYERED;
  BUI_raster_gpu_release(win->raster); /* the device holds the swap chain of the old window */
  if (ex != old_ex && !reopen(win, ex)) {
    if (gpu) {
      gpu_attach(win);
    }
    return;
  }
  if (win->layered == LAYER_ULW) {
    layer_free(win);
  }
  if (win->layered == LAYER_GPU) {
    set_blur_behind(win->hwnd, FALSE);
  }
  win->layered = mode;
  BUI_raster_set_alpha(win->raster, mode != LAYER_NONE);
  set_frame(win);
  if (mode == LAYER_GPU) {
    set_blur_behind(win->hwnd, TRUE);
  }
  if (mode == LAYER_NONE && win->opacity != 255) {
    set_opacity(win);
  }
  if (mode == LAYER_GPU || (mode == LAYER_NONE && gpu)) {
    gpu_attach(win); /* made with the alpha setting above */
  }
  win->full = 1;
  host_request(win);
}

static void set_transparent(BKWindow *win, int on)
{
  const int gpu = BUI_raster_is_gpu(win->raster) || BUI_raster_gpu_pending(win->raster);
  set_layering(win, !on ? LAYER_NONE : gpu ? LAYER_GPU : LAYER_ULW);
}

/* A LAYER_GPU window shows nothing without its device (it failed to start, or was lost): the
 * software raster takes over through UpdateLayeredWindow. */
static void gpu_window_check(BKWindow *win)
{
  if (win->layered == LAYER_GPU && !BUI_raster_is_gpu(win->raster) &&
      !BUI_raster_gpu_pending(win->raster))
  {
    set_layering(win, LAYER_ULW);
  }
}

/* "caption": the client area covers the title bar (or not), keeping the client size. */
static void set_caption(BKWindow *win, int on)
{
  if (win->caption == on) {
    return;
  }
  RECT r;
  GetClientRect(win->hwnd, &r);
  win->caption = on;
  UINT flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE;
  if (IsZoomed(win->hwnd) || IsIconic(win->hwnd)) {
    flags |= SWP_NOSIZE; /* the restored size is the system's */
  }
  else {
    frame_rect(win, &r, (DWORD)GetWindowLongPtrW(win->hwnd, GWL_STYLE));
  }
  SetWindowPos(win->hwnd, NULL, 0, 0, r.right - r.left, r.bottom - r.top, flags);
}

void BK_window_wm(BKWindow *win, const char *key, double a, double b)
{
  HWND h = win->hwnd;
  if (!h) {
    return;
  }
  if (!strcmp(key, "pos")) {
    SetWindowPos(h, NULL, (int)a, (int)b, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
  }
  else if (!strcmp(key, "minsize") || !strcmp(key, "maxsize")) {
    int *w = key[1] == 'i' ? &win->min_w : &win->max_w, *hh = key[1] == 'i' ? &win->min_h :
                                                                              &win->max_h;
    *w = (int)a;
    *hh = (int)b;
  }
  else if (!strcmp(key, "resizable")) {
    DWORD style = (DWORD)GetWindowLongPtrW(h, GWL_STYLE) & ~WS_VISIBLE;
    if (style & WS_CAPTION) {
      style = (a || b) ? (style | WS_THICKFRAME | WS_MAXIMIZEBOX) :
                         (style & ~(WS_THICKFRAME | WS_MAXIMIZEBOX));
      set_style(h, style);
    }
    win->fixed_w = a == 0.0;
    win->fixed_h = b == 0.0;
  }
  else if (!strcmp(key, "topmost")) {
    SetWindowPos(h, a ? HWND_TOPMOST : HWND_NOTOPMOST, 0, 0, 0, 0,
                 SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
  }
  else if (!strcmp(key, "alpha")) {
    win->opacity = (BYTE)(BK_CLAMP(a, 0.0, 1.0) * 255.0 + 0.5);
    if (win->layered == LAYER_ULW) { /* the next present scales the frame */
      win->full = 1;
      host_request(win);
    }
    else if (win->layered == LAYER_NONE) { /* GPU frames with alpha are not scaled */
      set_opacity(win);
    }
  }
  else if (!strcmp(key, "override")) {
    win->override = a != 0.0;
    set_frame(win);
  }
  else if (!strcmp(key, "transparent")) {
    set_transparent(win, a != 0.0);
  }
  else if (!strcmp(key, "caption")) {
    set_caption(win, a != 0.0);
  }
  else if (!strcmp(key, "caption_max_pos")) { /* applied with caption_max_size */
    win->caption_max.left = (LONG)a;
    win->caption_max.top = (LONG)b;
  }
  else if (!strcmp(key, "caption_max_size")) { /* 0 x 0: no maximise button */
    win->caption_max.right = win->caption_max.left + (LONG)BK_MAX(a, 0.0);
    win->caption_max.bottom = win->caption_max.top + (LONG)BK_MAX(b, 0.0);
  }
  else if (!strcmp(key, "move")) { /* while the left button is down: after the press returned */
    if (GetKeyState(VK_LBUTTON) < 0) {
      PostMessageW(h, WM_BK_MOVE, 0, 0);
    }
  }
  else if (!strcmp(key, "sysmenu")) { /* at client pixel (a, b), after the press returned */
    PostMessageW(h, WM_BK_SYSMENU, (WPARAM)held_button(), MAKELPARAM((int)a, (int)b));
  }
  else if (!strcmp(key, "frame_color")) { /* 0xRRGGBB, < 0 the system's */
    win->frame_color = a < 0.0 ? 0 : ((int)a & 0xFFFFFF) + 1;
    apply_frame_color(win);
  }
  else if (!strcmp(key, "state")) {
    static const int show[4] = {SW_RESTORE, SW_MINIMIZE, SW_HIDE, SW_MAXIMIZE};
    ShowWindow(h, show[BK_CLAMP((int)a, 0, 3)]);
  }
  else if (!strcmp(key, "lift") || !strcmp(key, "lower")) {
    SetWindowPos(h, key[1] == 'i' ? HWND_TOP : HWND_BOTTOM, 0, 0, 0, 0,
                 SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
  }
  else if (!strcmp(key, "disabled")) { /* modal dialogs disable their parent */
    EnableWindow(h, a == 0.0);
  }
  else if (!strcmp(key, "focus")) {
    SetForegroundWindow(h);
    SetFocus(h);
  }
  else if (!strcmp(key, "warp")) { /* the pointer to client pixel (a, b) */
    host_warp(win, (int)a, (int)b);
  }
  else if (!strcmp(key, "confine_pos")) { /* the confine rectangle's client origin; confine_size applies it */
    win->confine_x = (int)a;
    win->confine_y = (int)b;
  }
  else if (!strcmp(key, "confine_size")) { /* its size in client pixels; 0 x 0 lets the pointer go */
    win->confine_w = (int)a;
    win->confine_h = (int)b;
    apply_confine(win, GetActiveWindow() == h);
  }
}

int BK_window_wm_get(BKWindow *win, const char *key, double *r_a, double *r_b)
{
  *r_a = *r_b = 0.0;
  if (!strcmp(key, "wheel_lines")) {
    UINT lines;
    if (!SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, &lines, 0)) {
      return 0;
    }
    *r_a = lines;
    return 1;
  }
  if (!strcmp(key, "screen")) {
    *r_a = GetSystemMetrics(SM_CXSCREEN);
    *r_b = GetSystemMetrics(SM_CYSCREEN);
    return 1;
  }
  if (!strcmp(key, "pointer")) {
    POINT p;
    GetCursorPos(&p);
    *r_a = p.x;
    *r_b = p.y;
    return 1;
  }
  if (!strcmp(key, "scale")) {
    *r_a = win ? win->scale : 1.0;
    return 1;
  }
  if (!win || !win->hwnd) {
    return 0;
  }
  if (!strcmp(key, "pos")) { /* client origin on screen */
    POINT p = {0, 0};
    ClientToScreen(win->hwnd, &p);
    *r_a = p.x;
    *r_b = p.y;
    return 1;
  }
  if (!strcmp(key, "state")) {
    *r_a = IsIconic(win->hwnd) ? 1 : !IsWindowVisible(win->hwnd) ? 2 : IsZoomed(win->hwnd) ? 3 :
                                                                                           0;
    return 1;
  }
  return 0;
}

void BK_window_set_stop_check(int (*stop)(void))
{
  g_stop = stop;
}

void BK_window_quit(void)
{
  g_quit = 1;
  wake_loop();
}

void BK_window_run(void)
{
  g_quit = 0;
  MSG msg;
  while ((g_open > 0 || g_keep_alive) && !g_quit && GetMessageW(&msg, NULL, 0, 0) > 0) {
    TranslateMessage(&msg);
    DispatchMessageW(&msg);
    if (g_stop && g_stop()) {
      break;
    }
  }
}

int BK_window_pump(void)
{
  MSG msg;
  while (PeekMessageW(&msg, NULL, 0, 0, PM_REMOVE)) {
    if (msg.message == WM_QUIT) {
      break;
    }
    TranslateMessage(&msg);
    DispatchMessageW(&msg);
    if (g_stop && g_stop()) {
      break;
    }
  }
  return g_open;
}

#endif /* _WIN32 */
