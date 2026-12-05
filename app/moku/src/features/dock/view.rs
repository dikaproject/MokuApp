//! Moku Dock: the view. A glass strip at the bottom of the primary monitor with the Start button, the
//! pinned apps, a thin separator and the running apps, on the island's compositor.
//!
//! * **Windows.** A transparent, click-through *visual* window (the island's pattern: layered,
//!   transparent, no redirection bitmap) hosts the composition tree through a `DesktopWindowTarget` made
//!   on the island's compositor, drawing with a shared handle of its `Gfx`. A separate *hit* window takes
//!   the pointer: it is shaped with `SetWindowRgn` to the glass at rest and grows to the magnified area
//!   only while the pointer is inside. A third, invisible *strip* window is the appbar (it reserves the
//!   rest height of the dock at the bottom of the screen) and the owner of the right-click menu.
//! * **Motion.** Every icon is one container (offset and scale, with an 80 ms implicit animation) holding
//!   one sprite (its picture, drawn once from the 128 px cache, and the bounce). A pointer move sets
//!   offsets and scales and nothing is drawn again. The glass is one shape that follows the strip.
//! * **Pointer.** Hover, click, middle click, shift click, drag to reorder and the right-click menu
//!   end up in [`Intent`]s that the dock carries out after the view is put back (they call back into it).
//!
//! The geometry, hit testing and drag arithmetic are plain code at the top (unit-tested); the rest is the
//! thin Windows part.

use std::time::{Duration, Instant};

use moku_core::config::{Animations, Material};
use windows::Foundation::TimeSpan;
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    AnimationIterationBehavior, CompositionBrush, CompositionColorBrush, CompositionEasingFunction, CompositionObject, CompositionRoundedRectangleGeometry, CompositionStretch, Compositor, ContainerVisual, ImplicitAnimationCollection,
    ShapeVisual, SpriteVisual,
};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_BORDER_COLOR, DWMWA_COLOR_NONE, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND, DwmSetWindowAttribute};
use windows::Win32::Graphics::Gdi::{CreateRoundRectRgn, GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromPoint, SetWindowRgn};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, KEYEVENTF_KEYUP, ReleaseCapture, SendInput, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent, VIRTUAL_KEY, VK_LWIN, VK_SHIFT, VK_X};
use windows::Win32::UI::WindowsAndMessaging::{
    CS_DBLCLKS, CreateWindowExW, DefWindowProcW, DestroyWindow, GetCursorPos, GetWindowRect, HWND_TOPMOST, IDC_ARROW, LWA_ALPHA, LoadCursorW, MA_NOACTIVATE, RegisterClassW, SW_HIDE, SW_SHOWNOACTIVATE, SWP_NOACTIVATE, SetCursor,
    SetLayeredWindowAttributes, SetWindowPos, ShowWindow, WINDOW_EX_STYLE, WM_CAPTURECHANGED, WM_CLOSE, WM_DISPLAYCHANGE, WM_DPICHANGED, WM_ERASEBKGND, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK,
    WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_RBUTTONUP, WM_SETCURSOR, WM_SETTINGCHANGE, WNDCLASSW, WNDPROC, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
    WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{Interface, PCWSTR, Result, h, w};
use windows_numerics::{Vector2, Vector3};

use super::appbar::{self, Event, WM_DOCK_APPBAR};
use super::menu::{self, Cmd, Entry};
use super::icons::Picture;
use super::model::{self, AppKey, Item, Pin};
use super::{DockState, act, pins};
use crate::app::{App, TimerId, with_app, with_app_or_defer};
use crate::i18n::tr;
use crate::scene::gfx::Gfx;
use crate::shell::monitors::IRect;
use crate::ui::layout::{Measure, Op};
use crate::ui::{Font, Image, Rect, Rgba, TextSpec, Weight, color};

// ---- geometry (pure, DIP) ---------------------------------------------------------------------------------------

/// Space left and right of the slots inside the glass.
pub const PAD_X: f32 = 10.0;
/// Space above the icons inside the glass.
pub const PAD_TOP: f32 = 8.0;
/// Space below the icons inside the glass: the running dot lives here.
pub const DOT_ZONE: f32 = 11.0;
/// Space between the glass and the bottom of the strip the dock reserves.
pub const BOTTOM_MARGIN: f32 = 6.0;
/// Width of the separator between pinned and running apps.
pub const SEP_W: f32 = 11.0;
/// Corner radius of the glass.
pub const RADIUS: f32 = 18.0;
/// How far a bouncing icon rises, as a part of its size.
pub const BOUNCE_K: f32 = 0.5;
/// Room above the magnified icons for the name label.
pub const LABEL_ZONE: f32 = 34.0;
/// The widest the name label gets.
pub const LABEL_MAX_W: f32 = 220.0;

/// Where everything is, in DIP, in the visual window's own coordinates (origin top-left). The
/// window is as wide as the dock plus room at the sides for the strip widening under the pointer and
/// for the label, and as tall as the glass plus the room the magnified icons rise into; the dock is
/// centred in it and its bottom is the window's bottom.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub icon: f32,
    /// Slot width: the icon and the gap to the next one.
    pub base: f32,
    /// The Start button and the items.
    pub slots: usize,
    /// The first slot after the separator, when there is one (pins and running apps both exist).
    pub sep_before: Option<usize>,
    /// The scale of the icon under the pointer.
    pub peak: f32,
    /// The glass at rest.
    pub glass: Rect,
    /// The height the appbar reserves: the glass and the margin under it.
    pub strip_h: f32,
    pub win_w: f32,
    pub win_h: f32,
    /// Where icons sit (their bottom edge).
    pub baseline: f32,
    /// How far the glass may widen on each side under the pointer.
    pub ext: f32,
}

/// Where one slot is under the pointer: its left edge and the scale of its icon.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotPos {
    pub x: f32,
    pub scale: f32,
}

/// What the pointer is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Start,
    /// An item, by its index in the dock's item list.
    Item(usize),
}

/// The gap between two icons.
pub fn gap(icon: f32) -> f32 {
    (icon / 8.0).round()
}

/// How far the glass widens on each side under the pointer, at most, and a little more.
fn reach(base: f32, peak: f32) -> f32 {
    ((peak - 1.0) * base * 1.3).ceil() + 6.0
}

/// The layout for `items` icons of which the first `pinned` are pinned, icons of `icon` DIP and a
/// magnification of `magnification` percent (0 to 100).
pub fn layout(items: usize, pinned: usize, icon: f32, magnification: f32) -> Layout {
    let base = icon + gap(icon);
    let slots = items + 1;
    let sep_before = (pinned > 0 && items > pinned).then_some(1 + pinned);
    let peak = 1.0 + magnification.clamp(0.0, 100.0) / 100.0;
    let glass_w = 2.0 * PAD_X + slots as f32 * base + if sep_before.is_some() { SEP_W } else { 0.0 };
    let glass_h = PAD_TOP + icon + DOT_ZONE;
    let ext = reach(base, peak);
    let side = ext.max(LABEL_MAX_W / 2.0 + 8.0);
    let above = (peak * icon * (1.0 + BOUNCE_K) + LABEL_ZONE - icon - PAD_TOP).ceil().max(LABEL_ZONE);
    let strip_h = glass_h + BOTTOM_MARGIN;
    Layout {
        icon,
        base,
        slots,
        sep_before,
        peak,
        glass: Rect::new(side, above, glass_w, glass_h),
        strip_h,
        win_w: glass_w + 2.0 * side,
        win_h: above + strip_h,
        baseline: above + PAD_TOP + icon,
        ext,
    }
}

/// The space the separator takes in front of slot `i`.
fn sep_shift(l: &Layout, i: usize) -> f32 {
    if l.sep_before.is_some_and(|s| i >= s) { SEP_W } else { 0.0 }
}

/// The left edge of slot `i` at rest.
pub fn rest_x(l: &Layout, i: usize) -> f32 {
    l.glass.x + PAD_X + i as f32 * l.base + sep_shift(l, i)
}

/// The pointer's place along the slots, with the separator taken out (the model knows slots only).
fn slot_space(l: &Layout, x: f32) -> f32 {
    let rel = x - (l.glass.x + PAD_X);
    match l.sep_before {
        Some(s) => {
            let at = s as f32 * l.base;
            if rel >= at + SEP_W {
                rel - SEP_W
            } else if rel > at {
                at
            } else {
                rel
            }
        }
        None => rel,
    }
}

/// The slots under a pointer at `pointer_x` (window DIP; `None`: at rest).
pub fn slot_positions(l: &Layout, pointer_x: Option<f32>) -> Vec<SlotPos> {
    let amount = (l.peak - 1.0) * 100.0;
    let rel = pointer_x.map(|x| slot_space(l, x));
    super::model::magnify(l.slots, l.base, rel, amount).into_iter().enumerate().map(|(i, (x, scale))| SlotPos { x: l.glass.x + PAD_X + x + sep_shift(l, i), scale }).collect()
}

/// The icon's rectangle in slot `p`: it grows from the baseline, centred in its slot.
pub fn icon_rect(l: &Layout, p: SlotPos) -> Rect {
    let size = p.scale * l.icon;
    let cx = p.x + p.scale * l.base / 2.0;
    Rect::new(cx - size / 2.0, l.baseline - size, size, size)
}

/// The glass around `slots`.
pub fn glass_rect(l: &Layout, slots: &[SlotPos]) -> Rect {
    let (Some(first), Some(last)) = (slots.first(), slots.last()) else { return l.glass };
    let left = first.x - PAD_X;
    let right = last.x + last.scale * l.base + PAD_X;
    Rect::new(left, l.glass.y, right - left, l.glass.h)
}

/// The part of the window the pointer keeps the dock magnified in: the glass, the room it widens into
/// and the height of a magnified icon.
pub fn expanded_rect(l: &Layout) -> Rect {
    let top = (l.baseline - l.peak * l.icon - 6.0).max(0.0);
    let bottom = l.glass.y + l.glass.h;
    Rect::new(l.glass.x - l.ext, top, l.glass.w + 2.0 * l.ext, bottom - top)
}

/// What is under `(x, y)` (window DIP), by the magnified slots: the column of a slot from the top of its
/// icon down to the bottom of the glass.
pub fn hit_item(l: &Layout, slots: &[SlotPos], x: f32, y: f32) -> Option<Target> {
    let bottom = l.glass.y + l.glass.h;
    slots.iter().enumerate().find_map(|(i, p)| {
        let on = x >= p.x && x < p.x + p.scale * l.base && y >= l.baseline - p.scale * l.icon && y < bottom;
        on.then(|| if i == 0 { Target::Start } else { Target::Item(i - 1) })
    })
}

/// The window's rectangle (physical px) for the strip the system granted: centred on it, its bottom on
/// the strip's bottom.
pub fn window_rect(strip: IRect, win_w: f32, win_h: f32, scale: f32) -> IRect {
    let (w, h) = (((win_w * scale).round() as i32).max(1), ((win_h * scale).round() as i32).max(1));
    let l = strip.l + (strip.w() - w) / 2;
    IRect::new(l, strip.b - h, l + w, strip.b)
}

/// Where a dragged pinned item would land: the number of the other pinned items whose centre is left of
/// `x`. `centres` are the rest centres of the pinned items, in order.
pub fn drag_target_index(from: usize, centres: &[f32], x: f32) -> usize {
    centres.iter().enumerate().filter(|(i, c)| *i != from && **c < x).count()
}

/// Which pinned item sits in each place while item `from` is dragged to place `to`: `order[place] =
/// item`.
pub fn drag_order(pinned: usize, from: usize, to: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..pinned).collect();
    if from < pinned {
        let moved = order.remove(from);
        order.insert(to.min(order.len()), moved);
    }
    order
}


// ---- the live view --------------------------------------------------------------------------------------------------

/// How long an icon takes to move to where the pointer puts it.
const MOVE_MS: f32 = 80.0;
/// The name label shows when the pointer has rested on an icon this long.
const LABEL_DWELL: Duration = Duration::from_millis(200);
/// A press that moves this many physical px sideways starts a drag.
const DRAG_PX: i32 = 6;
/// The running dot: its size and the gap under the icon.
const DOT: f32 = 4.0;
const DOT_GAP: f32 = 3.0;
/// Buoy orange: the dot of an app that asks for attention.
const BUOY: u32 = 0xFF6A2B;
const WM_MOUSELEAVE: u32 = 0x02A3;

const CLASS_VISUAL: PCWSTR = w!("MokuDockVisual");
const CLASS_HIT: PCWSTR = w!("MokuDockHit");
const CLASS_STRIP: PCWSTR = w!("MokuDockStrip");

fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

fn v3(x: f32, y: f32) -> Vector3 {
    Vector3 { X: x, Y: y, Z: 0.0 }
}

fn v3s(s: f32) -> Vector3 {
    Vector3 { X: s, Y: s, Z: 1.0 }
}

fn ms(t: f32) -> TimeSpan {
    TimeSpan { Duration: (t * 10_000.0) as i64 }
}

fn col(hex: u32, a: f32) -> Color {
    Color { A: (a * 255.0).round() as u8, R: (hex >> 16) as u8, G: (hex >> 8) as u8, B: hex as u8 }
}

/// A window that is destroyed with it.
struct Hwnd(HWND);

impl Drop for Hwnd {
    fn drop(&mut self) {
        // SAFETY: the window was made by this thread; destroying a destroyed window only fails.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

/// What the running dot of an icon says.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Dot {
    Off,
    Dim,
    Bright,
    Flash,
}

/// The dot of an item: nothing for an app that does not run; brighter for the one in front; Buoy orange and
/// pulsing while one of its windows asks for attention.
pub fn dot_of(item: &Item) -> Dot {
    if item.windows.is_empty() {
        Dot::Off
    } else if item.flashing {
        Dot::Flash
    } else if item.foreground {
        Dot::Bright
    } else {
        Dot::Dim
    }
}

/// One icon: a container the pointer moves and scales, holding the sprite with the picture (which also
/// bounces), and the dot under it.
struct ItemView {
    key: Option<AppKey>,
    slot: ContainerVisual,
    icon: SpriteVisual,
    dot: ShapeVisual,
    dot_brush: CompositionColorBrush,
    /// Pixels of the picture on the sprite (0: none yet).
    px: u32,
    /// The picture on the sprite is the tile of an app without a shell icon ([`fallback_glyph`]), not its icon.
    tile: bool,
    bouncing: bool,
    /// Placed once: from now on its moves are animated.
    armed: bool,
    dot_kind: Dot,
}

/// The glass: one rounded rectangle (tint, top highlight and hairline) that follows the strip.
struct Glass {
    visual: ShapeVisual,
    geo: CompositionRoundedRectangleGeometry,
    armed: bool,
    size: Option<(f32, f32)>,
}

struct Label {
    sprite: SpriteVisual,
    /// What the picture on it says, and for which target.
    shown: Option<(Target, String)>,
    w: f32,
    h: f32,
    visible: bool,
}

/// What the view knows of each item between two updates.
#[derive(Clone, Debug)]
struct Meta {
    key: AppKey,
    name: String,
    pinned: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Button {
    Left,
    Middle,
}

#[derive(Clone, Copy, Debug)]
struct Drag {
    /// The item (and the pin) being dragged, and the place it would land in.
    item: usize,
    to: usize,
    /// The pointer's x in window DIP.
    x: f32,
}

struct Press {
    target: Option<Target>,
    button: Button,
    shift: bool,
    from: (i32, i32),
    /// A running app was dragged sideways: nothing happens on release.
    cancelled: bool,
    drag: Option<Drag>,
}

/// What a pointer gesture asks the dock to do. Carried out once the view is back in the dock's state.
#[derive(Clone, Debug, PartialEq)]
pub enum Intent {
    /// The Start button.
    Start,
    /// A click on an icon (`shift`: a new instance).
    Click { key: AppKey, shift: bool },
    /// A pinned icon was dropped in another place.
    Reorder { from: usize, to: usize },
}

/// The settings the view is built for: a change of any of them builds it again.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Wants {
    icon: u32,
    material: Material,
    full: bool,
}

impl Wants {
    fn of(app: &App) -> Wants {
        // Read from the config, not from the island: `on_config` runs before the island takes the new motion setting.
        let anim = App::scene_opts(app.config()).anim;
        Wants { icon: app.config().dock.icon_size, material: app.config().appearance.material, full: anim == Animations::Full }
    }
}

pub struct DockView {
    items: Vec<ItemView>,
    start: ItemView,
    sep: SpriteVisual,
    sep_armed: bool,
    glass: Glass,
    label: Label,
    root: ContainerVisual,
    target: Option<DesktopWindowTarget>,
    anim: Option<ImplicitAnimationCollection>,
    c: Compositor,
    gfx: Gfx,
    wants: Wants,
    mag: f32,
    icon: f32,
    scale: f32,
    scale_override: Option<f32>,
    layout: Layout,
    metas: Vec<Meta>,
    /// The visual window's rectangle on the screen, physical px.
    win: IRect,
    /// Where the pointer is in window DIP, while it is on the dock.
    pointer: Option<(f32, f32)>,
    /// The last pointer position seen, physical px (the debug release uses it).
    last_px: (i32, i32),
    /// The hit window reaches the magnified area (the pointer is in).
    expanded: bool,
    hover: Option<Target>,
    /// Where the slots are going (the targets of the animations).
    pos: Vec<SlotPos>,
    label_timer: Option<TimerId>,
    press: Option<Press>,
    shown: bool,
    fullscreen: bool,
    trim_timer: Option<TimerId>,
    trimmed: Option<Instant>,
    // The windows go last: they are destroyed after everything that draws on them.
    visual: Hwnd,
    hit: Hwnd,
    strip: Hwnd,
}

fn primary_scale() -> f32 {
    // SAFETY: plain getters on the primary monitor.
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let (mut dx, mut dy) = (96u32, 96u32);
        if GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy).is_ok() { (dx as f32 / 96.0).max(1.0) } else { 1.0 }
    }
}

/// Where the strip would be without the appbar: the bottom of the primary monitor's work area.
fn fallback_strip(h_px: i32) -> IRect {
    // SAFETY: plain getters on the primary monitor.
    unsafe {
        let mon = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        let _ = GetMonitorInfoW(mon, &mut info);
        let r = info.rcWork;
        IRect::new(r.left, r.bottom - h_px, r.right, r.bottom)
    }
}

fn make_window(class: PCWSTR, ex: WINDOW_EX_STYLE, proc: WNDPROC) -> Result<HWND> {
    // SAFETY: plain window creation on the UI thread; registering a class twice only fails.
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let wc = WNDCLASSW { style: CS_DBLCLKS, lpfnWndProc: proc, hInstance: inst.into(), lpszClassName: class, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() };
        RegisterClassW(&wc);
        CreateWindowExW(ex, class, w!("Moku Dock"), WS_POPUP, 0, 0, 1, 1, None, None, Some(inst.into()), None)
    }
}

/// The three windows: the transparent one the picture is on, the one that takes the pointer and the
/// invisible one that holds the room at the screen edge.
fn make_windows() -> Result<(Hwnd, Hwnd, Hwnd)> {
    let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP;
    let visual = Hwnd(make_window(CLASS_VISUAL, ex | WS_EX_LAYERED | WS_EX_TRANSPARENT, Some(visual_proc))?);
    // SAFETY: our window; the attribute values outlive their calls.
    unsafe {
        // The island's own recipe for a transparent top-level window: layered at full alpha, no rounding, no border.
        SetLayeredWindowAttributes(visual.0, COLORREF(0), 255, LWA_ALPHA)?;
        let corner = DWMWCP_DONOTROUND;
        let _ = DwmSetWindowAttribute(visual.0, DWMWA_WINDOW_CORNER_PREFERENCE, &corner as *const _ as _, 4);
        let none: u32 = DWMWA_COLOR_NONE;
        let _ = DwmSetWindowAttribute(visual.0, DWMWA_BORDER_COLOR, &none as *const _ as _, 4);
    }
    let hit = Hwnd(make_window(CLASS_HIT, ex, Some(hit_proc))?);
    let strip = Hwnd(make_window(CLASS_STRIP, WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, Some(strip_proc))?);
    Ok((visual, hit, strip))
}

/// 80 ms to where a move or a scale puts a visual, with the ease the island uses.
fn implicit_animations(c: &Compositor) -> Result<ImplicitAnimationCollection> {
    let coll = c.CreateImplicitAnimationCollection()?;
    let ease: CompositionEasingFunction = c.CreateCubicBezierEasingFunction(v2(0.2, 0.8), v2(0.2, 1.0))?.cast()?;
    for prop in [h!("Offset"), h!("Scale")] {
        let a = c.CreateVector3KeyFrameAnimation()?;
        a.SetTarget(prop)?;
        a.InsertExpressionKeyFrameWithEasingFunction(1.0, h!("this.FinalValue"), &ease)?;
        a.SetDuration(ms(MOVE_MS))?;
        coll.Insert(prop, &a)?;
    }
    Ok(coll)
}

fn make_glass(c: &Compositor, material: Material, glass_h: f32) -> Result<Glass> {
    let geo = c.CreateRoundedRectangleGeometry()?;
    geo.SetCornerRadius(v2(RADIUS, RADIUS))?;
    // A shape visual clips to its size: the glass sits one DIP inside it, so the hairline is not cut off.
    geo.SetOffset(v2(1.0, 1.0))?;
    let (hex, a, _) = crate::scene::glass_tint(material, false);
    let fill = c.CreateSpriteShapeWithGeometry(&geo)?;
    fill.SetFillBrush(&c.CreateColorBrushWithColor(col(hex, a))?)?;
    // The top inner highlight: white ~11 % fading out over ~24 DIP.
    let hi = c.CreateSpriteShapeWithGeometry(&geo)?;
    let grad = c.CreateLinearGradientBrush()?;
    grad.SetStartPoint(v2(0.0, 0.0))?;
    grad.SetEndPoint(v2(0.0, 1.0))?;
    let stops = grad.ColorStops()?;
    for (o, al) in [(0.0, 0.11), ((24.0 / glass_h).min(1.0), 0.0), (1.0, 0.0)] {
        stops.Append(&c.CreateColorGradientStopWithOffsetAndColor(o, col(0xffffff, al))?)?;
    }
    hi.SetFillBrush(&grad)?;
    // The hairline border: white ~16 %.
    let rim = c.CreateSpriteShapeWithGeometry(&geo)?;
    rim.SetStrokeBrush(&c.CreateColorBrushWithColor(col(0xffffff, 0.16))?)?;
    rim.SetStrokeThickness(1.0)?;
    let visual = c.CreateShapeVisual()?;
    let shapes = visual.Shapes()?;
    shapes.Append(&fill)?;
    shapes.Append(&hi)?;
    shapes.Append(&rim)?;
    Ok(Glass { visual, geo, armed: false, size: None })
}

fn make_item(c: &Compositor, icon: f32, key: Option<AppKey>) -> Result<ItemView> {
    let slot = c.CreateContainerVisual()?;
    // Icons grow from their bottom edge, centred.
    slot.SetCenterPoint(v3(icon / 2.0, icon))?;
    let sprite = c.CreateSpriteVisual()?;
    sprite.SetSize(v2(icon, icon))?;
    slot.Children()?.InsertAtTop(&sprite)?;
    let geo = c.CreateEllipseGeometry()?;
    geo.SetCenter(v2(DOT / 2.0, DOT / 2.0))?;
    geo.SetRadius(v2(DOT / 2.0, DOT / 2.0))?;
    let shape = c.CreateSpriteShapeWithGeometry(&geo)?;
    let dot_brush = c.CreateColorBrushWithColor(col(0xffffff, 0.55))?;
    shape.SetFillBrush(&dot_brush)?;
    let dot = c.CreateShapeVisual()?;
    dot.Shapes()?.Append(&shape)?;
    dot.SetSize(v2(DOT, DOT))?;
    dot.SetIsVisible(false)?;
    Ok(ItemView { key, slot, icon: sprite, dot, dot_brush, px: 0, tile: false, bouncing: false, armed: false, dot_kind: Dot::Off })
}

/// Does the sprite need its picture drawn (again)? `drawn` is what is on it: the pixels (0: nothing) and whether
/// that is the tile; `px` and `tile` what it should show. A tile gives way to the icon when it arrives (an icon
/// that failed to load and was asked for again), at the same size. Pure.
fn redraw_needed(drawn: (u32, bool), px: u32, tile: bool) -> bool {
    drawn != (px, tile)
}

/// Draw `img` (premultiplied BGRA) once into a `px` x `px` surface and put it on `sprite`.
fn put_picture(c: &Compositor, gfx: &Gfx, sprite: &SpriteVisual, img: &Image, px: u32) -> Result<()> {
    let side = px as f32;
    let surface = gfx.surface(side, side, 1.0, |ctx| gfx.paint(ctx, &[Op::Image { r: Rect::new(0.0, 0.0, side, side), radius: 0.0, img: img.clone() }]))?;
    let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
    brush.SetStretch(CompositionStretch::Fill)?;
    sprite.SetBrush(&brush)
}

/// The Windows logo: four panes with a small gap, in the middle of a `side` x `side` tile. (Segoe Fluent
/// Icons has no Windows logo: every code point of it was looked at.)
fn windows_logo(side: f32) -> Vec<Op> {
    let logo = side * 0.44;
    let gap = (side * 0.035).max(1.0);
    let pane = (logo - gap) / 2.0;
    let (x0, y0) = ((side - logo) / 2.0, (side - logo) / 2.0);
    let mut out = Vec::with_capacity(4);
    for (cx, cy) in [(0.0, 0.0), (1.0, 0.0), (0.0, 1.0), (1.0, 1.0)] {
        out.push(Op::Fill { r: Rect::new(x0 + cx * (pane + gap), y0 + cy * (pane + gap), pane, pane), radius: side * 0.012, color: Rgba::hex(0xffffff, 0.95) });
    }
    out
}

/// The picture of an app the shell has no icon for: a soft tile with a small window on it (an outline and its
/// title bar), so the slot is never an empty gap that still takes clicks. In a `side` x `side` tile.
fn fallback_glyph(side: f32) -> Vec<Op> {
    let tile = Rect::new(0.0, 0.0, side, side);
    let (w, h) = (side * 0.50, side * 0.38);
    let win = Rect::new((side - w) / 2.0, (side - h) / 2.0, w, h);
    let bar = Rect::new(win.x, win.y, win.w, side * 0.10);
    vec![
        Op::Fill { r: tile, radius: side * 0.23, color: Rgba::hex(0xffffff, 0.10) },
        Op::Stroke { r: tile, radius: side * 0.23, color: Rgba::hex(0xffffff, 0.14), width: 1.0, dashed: false },
        Op::Stroke { r: win, radius: side * 0.05, color: Rgba::hex(0xffffff, 0.55), width: (side * 0.025).max(1.0), dashed: false },
        Op::Fill { r: bar, radius: side * 0.03, color: Rgba::hex(0xffffff, 0.55) },
    ]
}

/// Draw [`fallback_glyph`] on `sprite`.
fn put_fallback(c: &Compositor, gfx: &Gfx, sprite: &SpriteVisual, px: u32) -> Result<()> {
    let side = px as f32;
    let ops = fallback_glyph(side);
    let surface = gfx.surface(side, side, 1.0, |ctx| gfx.paint(ctx, &ops))?;
    let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
    brush.SetStretch(CompositionStretch::Fill)?;
    sprite.SetBrush(&brush)
}

/// The Start button's picture: the Windows logo on a soft tile.
fn put_start(c: &Compositor, gfx: &Gfx, sprite: &SpriteVisual, px: u32) -> Result<()> {
    let side = px as f32;
    let tile = Rect::new(0.0, 0.0, side, side);
    let mut ops = vec![Op::Fill { r: tile, radius: side * 0.23, color: Rgba::hex(0xffffff, 0.10) }, Op::Stroke { r: tile, radius: side * 0.23, color: Rgba::hex(0xffffff, 0.14), width: 1.0, dashed: false }];
    ops.extend(windows_logo(side));
    let surface = gfx.surface(side, side, 1.0, |ctx| gfx.paint(ctx, &ops))?;
    let brush = c.CreateSurfaceBrushWithSurface(&surface)?;
    brush.SetStretch(CompositionStretch::Fill)?;
    sprite.SetBrush(&brush)
}

impl DockView {
    /// A hidden dock for `items`: the three windows, the composition tree, nothing placed yet.
    pub fn create(app: &App, items: &[Item]) -> Result<DockView> {
        let wants = Wants::of(app);
        let icon = wants.icon as f32;
        let mag = if wants.full { app.config().dock.magnification as f32 } else { 0.0 };
        let layout = layout(items.len(), model::separator_at(items), icon, mag);
        let (visual, hit, strip) = make_windows()?;
        let c = app.scene.compositor();
        let gfx = app.scene.gfx.share();
        // SAFETY: `visual` belongs to this thread, which is the one the island's compositor runs on.
        let target = unsafe { c.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(visual.0, true)? };
        let root = c.CreateContainerVisual()?;
        target.SetRoot(&root)?;
        let glass = make_glass(&c, wants.material, layout.glass.h)?;
        root.Children()?.InsertAtTop(&glass.visual)?;
        let sep = c.CreateSpriteVisual()?;
        sep.SetBrush(&c.CreateColorBrushWithColor(col(0xffffff, 0.22))?)?;
        sep.SetSize(v2(1.0, (icon * 0.7).round()))?;
        sep.SetIsVisible(false)?;
        root.Children()?.InsertAtTop(&sep)?;
        let start = make_item(&c, icon, None)?;
        root.Children()?.InsertAtTop(&start.slot)?;
        let label = c.CreateSpriteVisual()?;
        label.SetIsVisible(false)?;
        let anim = if wants.full { Some(implicit_animations(&c)?) } else { None };
        let scale = primary_scale();
        root.SetScale(v3s(scale))?;
        Ok(DockView {
            items: vec![],
            start,
            sep,
            sep_armed: false,
            glass,
            label: Label { sprite: label, shown: None, w: 0.0, h: 0.0, visible: false },
            root,
            target: Some(target),
            anim,
            c,
            gfx,
            wants,
            mag,
            icon,
            scale,
            scale_override: None,
            layout,
            metas: vec![],
            win: IRect::default(),
            pointer: None,
            last_px: (0, 0),
            expanded: false,
            hover: None,
            pos: vec![],
            label_timer: None,
            press: None,
            shown: false,
            fullscreen: false,
            trim_timer: None,
            trimmed: None,
            visual,
            hit,
            strip,
        })
    }

    /// The window that stands for the room at the screen edge (the appbar) and owns the menu.
    pub fn strip_hwnd(&self) -> HWND {
        self.strip.0
    }

    fn strip_h_px(&self) -> i32 {
        (self.layout.strip_h * self.scale).round() as i32
    }

    /// Bring everything in line with `items`: the layout, the sprites, the pictures, the dots, the
    /// bounces, the window and the region.
    fn update(&mut self, app: &mut App, items: &[Item]) {
        self.scale = self.scale_override.unwrap_or_else(primary_scale);
        let pinned = model::separator_at(items);
        self.metas = items.iter().map(|i| Meta { key: i.key.clone(), name: i.name.clone(), pinned: i.pinned.is_some() }).collect();
        self.layout = layout(items.len(), pinned, self.icon, self.mag);
        let h_px = self.strip_h_px();
        if let Some(bar) = app.state_mut::<DockState>().appbar.as_mut()
            && bar.height() != h_px
        {
            bar.place(h_px);
        }
        let drew = self.sync_items(app, items);
        self.place(app);
        if let Err(e) = self.apply() {
            log_warn!("dock: cannot place the icons: {e}");
        }
        self.sync_dots(app, items);
        self.sync_visibility(app);
        if drew {
            self.request_trim(app);
        }
    }

    /// One sprite per item (kept by the app's key), and a picture on every sprite whose icon is here.
    /// True when a picture was drawn.
    fn sync_items(&mut self, app: &App, items: &[Item]) -> bool {
        let mut pool: Vec<ItemView> = std::mem::take(&mut self.items);
        let mut next: Vec<ItemView> = Vec::with_capacity(items.len());
        for it in items {
            let found = pool.iter().position(|v| v.key.as_ref().is_some_and(|k| k.same_app(&it.key)));
            let iv = match found {
                Some(p) => pool.swap_remove(p),
                None => match self.new_item(it) {
                    Ok(v) => v,
                    Err(e) => {
                        log_warn!("dock: cannot make an icon: {e}");
                        continue;
                    }
                },
            };
            next.push(iv);
        }
        for gone in pool {
            if let Ok(children) = self.root.Children() {
                let _ = children.Remove(&gone.slot);
                let _ = children.Remove(&gone.dot);
            }
        }
        self.items = next;
        let px = self.picture_px();
        let mut drew = false;
        if self.start.px != px {
            match put_start(&self.c, &self.gfx, &self.start.icon, px) {
                Ok(()) => {
                    self.start.px = px;
                    drew = true;
                }
                Err(e) => log_warn!("dock: cannot draw the Start button: {e}"),
            }
        }
        let icons = &app.state::<DockState>().icons;
        for (iv, it) in self.items.iter_mut().zip(items) {
            // The icon, or, when the shell has none, a tile (never an empty slot); nothing while it is on its way.
            let picture = icons.picture(&it.key);
            let tile = matches!(picture, Picture::Fallback);
            if matches!(picture, Picture::Wait) || !redraw_needed((iv.px, iv.tile), px, tile) {
                continue;
            }
            let drawn = match picture {
                Picture::Icon(img) => put_picture(&self.c, &self.gfx, &iv.icon, img, px),
                _ => put_fallback(&self.c, &self.gfx, &iv.icon, px),
            };
            match drawn {
                Ok(()) => {
                    (iv.px, iv.tile) = (px, tile);
                    drew = true;
                }
                Err(e) => log_warn!("dock: cannot draw an icon: {e}"),
            }
        }
        drew
    }

    fn new_item(&self, it: &Item) -> Result<ItemView> {
        let v = make_item(&self.c, self.icon, Some(it.key.clone()))?;
        let children = self.root.Children()?;
        children.InsertAtTop(&v.slot)?;
        children.InsertAtTop(&v.dot)?;
        Ok(v)
    }

    /// The side of the pictures in pixels: the biggest an icon gets on screen, never more than the cache has.
    fn picture_px(&self) -> u32 {
        ((self.icon * self.scale * self.layout.peak).ceil() as u32).clamp(32, super::icons::DOCK_ICON_PX)
    }

    /// Put the window where the system granted the room, sized for the layout; the pointer region follows.
    fn place(&mut self, app: &App) {
        let l = &self.layout;
        let strip = app.state::<DockState>().appbar.as_ref().and_then(|b| b.rect()).unwrap_or_else(|| fallback_strip(self.strip_h_px()));
        let rect = window_rect(strip, l.win_w, l.win_h, self.scale);
        if rect != self.win {
            // SAFETY: our windows. No SWP_SHOWWINDOW: showing is `sync_visibility`'s.
            unsafe {
                let _ = SetWindowPos(self.visual.0, Some(HWND_TOPMOST), rect.l, rect.t, rect.w(), rect.h(), SWP_NOACTIVATE);
                let _ = SetWindowPos(self.hit.0, Some(HWND_TOPMOST), rect.l, rect.t, rect.w(), rect.h(), SWP_NOACTIVATE);
            }
            self.win = rect;
        }
        let _ = self.root.SetScale(v3s(self.scale));
        self.apply_region();
    }

    /// The pointer's window: the glass at rest, the magnified area while the pointer is in.
    fn apply_region(&self) {
        let s = self.scale;
        let l = &self.layout;
        let (r, radius) = if self.expanded { (expanded_rect(l), 10.0) } else { (l.glass, RADIUS) };
        let px = |v: f32| (v * s).round() as i32;
        let rad = px(radius) * 2;
        // SAFETY: our window; the system owns the region once it is set.
        unsafe {
            let rgn = CreateRoundRectRgn(px(r.x), px(r.y), px(r.x + r.w) + 1, px(r.y + r.h) + 1, rad, rad);
            SetWindowRgn(self.hit.0, Some(rgn), true);
        }
    }

    /// Where the slots and the glass are now: magnified around the pointer, at rest, or the way a drag
    /// arranges them. The third is the dragged slot and where its centre is.
    fn current(&self) -> (Vec<SlotPos>, Rect, Option<(usize, f32)>) {
        let l = &self.layout;
        if let Some(Press { drag: Some(d), .. }) = &self.press {
            let rest = slot_positions(l, None);
            let pinned = self.metas.iter().take_while(|m| m.pinned).count();
            let mut pos = rest.clone();
            for (place, item) in drag_order(pinned, d.item, d.to).into_iter().enumerate() {
                if let (Some(slot), Some(at)) = (pos.get_mut(1 + item), rest.get(1 + place)) {
                    *slot = *at;
                }
            }
            let half = l.base / 2.0;
            let (lo, hi) = (rest.get(1).map_or(0.0, |p| p.x + half), rest.get(pinned).map_or(0.0, |p| p.x + half));
            return (pos, glass_rect(l, &rest), Some((1 + d.item, d.x.clamp(lo, hi.max(lo)))));
        }
        let pos = slot_positions(l, self.pointer.filter(|_| self.expanded).map(|p| p.0));
        let glass = glass_rect(l, &pos);
        (pos, glass, None)
    }

    /// [`apply`](Self::apply), with a failure in the log.
    fn reapply(&mut self) {
        if let Err(e) = self.apply() {
            log_warn!("dock: cannot move the icons: {e}");
        }
    }

    /// Set the offsets and scales (the compositor animates them), the glass and the separator.
    fn apply(&mut self) -> Result<()> {
        let (pos, glass, dragged) = self.current();
        let (icon, base, baseline, sep_before) = (self.layout.icon, self.layout.base, self.layout.baseline, self.layout.sep_before);
        for (i, p) in pos.iter().enumerate() {
            let iv = if i == 0 {
                &mut self.start
            } else {
                match self.items.get_mut(i - 1) {
                    Some(v) => v,
                    None => break,
                }
            };
            let cx = match dragged {
                Some((d, x)) if d == i => x,
                _ => p.x + p.scale * base / 2.0,
            };
            iv.slot.SetScale(v3s(p.scale))?;
            iv.slot.SetOffset(v3(cx - icon / 2.0, baseline - icon))?;
            iv.dot.SetOffset(v3(cx - DOT / 2.0, baseline + DOT_GAP))?;
            if !iv.armed {
                iv.armed = true;
                if let Some(a) = &self.anim {
                    iv.slot.SetImplicitAnimations(a)?;
                    iv.dot.SetImplicitAnimations(a)?;
                }
            }
        }
        self.glass.visual.SetOffset(v3(glass.x - 1.0, glass.y - 1.0))?;
        self.glass.visual.SetSize(v2(self.layout.win_w, glass.h + 2.0))?;
        if self.glass.size != Some((glass.w, glass.h)) {
            if self.glass.armed && self.anim.is_some() {
                let a = self.c.CreateVector2KeyFrameAnimation()?;
                a.InsertKeyFrame(1.0, v2(glass.w, glass.h))?;
                a.SetDuration(ms(MOVE_MS))?;
                self.glass.geo.cast::<CompositionObject>()?.StartAnimation(h!("Size"), &a)?;
            } else {
                self.glass.geo.SetSize(v2(glass.w, glass.h))?;
            }
            self.glass.size = Some((glass.w, glass.h));
        }
        if !self.glass.armed {
            self.glass.armed = true;
            if let Some(a) = &self.anim {
                self.glass.visual.SetImplicitAnimations(a)?;
            }
        }
        match sep_before.and_then(|s| pos.get(s)) {
            Some(p) => {
                let h = (icon * 0.7).round();
                self.sep.SetOffset(v3(p.x - SEP_W / 2.0 - 0.5, baseline - icon / 2.0 - h / 2.0))?;
                self.sep.SetIsVisible(true)?;
                if !self.sep_armed {
                    self.sep_armed = true;
                    if let Some(a) = &self.anim {
                        self.sep.SetImplicitAnimations(a)?;
                    }
                }
            }
            None => self.sep.SetIsVisible(false)?,
        }
        self.pos = pos;
        self.place_label();
        Ok(())
    }

    /// The dots under the icons and the bounce of the ones that were just launched.
    fn sync_dots(&mut self, app: &App, items: &[Item]) {
        let full = self.wants.full;
        let bounces = &app.state::<DockState>().bounces;
        for (i, (iv, it)) in self.items.iter_mut().zip(items).enumerate() {
            let want = dot_of(it);
            if want != iv.dot_kind
                && let Err(e) = set_dot(iv, want, full, &self.c)
            {
                log_warn!("dock: cannot set the dot of icon {i}: {e}");
            }
            let bounce = full && bounces.is_bouncing(&it.key);
            if bounce != iv.bouncing {
                let r = if bounce { start_bounce(&self.c, iv, self.icon) } else { stop_bounce(iv) };
                match r {
                    Ok(()) => iv.bouncing = bounce,
                    Err(e) => log_warn!("dock: cannot {} the bounce of icon {i}: {e}", if bounce { "start" } else { "stop" }),
                }
            }
        }
    }

    /// Show the windows when the dock should be on screen (the island is, and no full-screen app is).
    fn sync_visibility(&mut self, app: &App) {
        let want = !app.is_hidden() && !self.fullscreen;
        if want == self.shown {
            return;
        }
        self.shown = want;
        // SAFETY: our windows.
        unsafe {
            let cmd = if want { SW_SHOWNOACTIVATE } else { SW_HIDE };
            let _ = ShowWindow(self.visual.0, cmd);
            let _ = ShowWindow(self.hit.0, cmd);
        }
        if !want {
            self.press = None;
            self.pointer = None;
            self.expanded = false;
            self.hover = None;
            self.hide_label();
            self.apply_region();
            self.reapply();
        }
    }

    // ---- the name label ------------------------------------------------------------------------------------

    fn label_text(&self, t: Target) -> Option<String> {
        match t {
            Target::Start => Some(tr("Mulai", "Start").to_string()),
            Target::Item(i) => self.metas.get(i).map(|m| m.name.clone()),
        }
    }

    /// Draw the label for `t` (when it is not drawn for it already) and put it above the icon.
    fn show_label(&mut self, t: Target) -> Result<()> {
        let Some(text) = self.label_text(t) else {
            self.hide_label();
            return Ok(());
        };
        if self.label.shown.as_ref() != Some(&(t, text.clone())) {
            let spec = TextSpec { s: text.clone(), font: Font::Text, size: 12.5, weight: Weight::Semibold, color: color::WHITE, max_lines: 1, align: 0.5 };
            let (tw, th) = (&self.gfx as &dyn Measure).text(&spec, LABEL_MAX_W - 20.0);
            let (w, h) = ((tw + 20.0).ceil(), (th + 10.0).ceil().max(24.0));
            let whole = Rect::new(0.0, 0.0, w, h);
            let ops = [
                Op::Fill { r: whole, radius: h / 2.0, color: Rgba::hex(0x0B0B14, 0.90) },
                Op::Stroke { r: whole, radius: h / 2.0, color: Rgba::hex(0xffffff, 0.16), width: 1.0, dashed: false },
                Op::Text { r: Rect::new(10.0, 0.0, w - 20.0, h), t: spec },
            ];
            let surface = self.gfx.surface(w, h, self.scale, |ctx| self.gfx.paint(ctx, &ops))?;
            let brush = self.c.CreateSurfaceBrushWithSurface(&surface)?;
            brush.SetStretch(CompositionStretch::Fill)?;
            self.label.sprite.SetBrush(&brush)?;
            self.label.sprite.SetSize(v2(w, h))?;
            self.label.w = w;
            self.label.h = h;
            self.label.shown = Some((t, text));
        }
        if !self.label.visible {
            self.label.visible = true;
            let children = self.root.Children()?;
            let _ = children.Remove(&self.label.sprite);
            children.InsertAtTop(&self.label.sprite)?;
            self.label.sprite.SetOpacity(0.0)?;
            self.label.sprite.SetIsVisible(true)?;
            if self.wants.full {
                let a = self.c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(1.0, 1.0)?;
                a.SetDuration(ms(MOVE_MS + 40.0))?;
                self.label.sprite.StartAnimation(h!("Opacity"), &a)?;
            } else {
                self.label.sprite.SetOpacity(1.0)?;
            }
        }
        self.place_label();
        Ok(())
    }

    /// The label sits centred above the icon it names, 8 DIP over its top, inside the window.
    fn place_label(&self) {
        if !self.label.visible {
            return;
        }
        let Some((t, _)) = &self.label.shown else { return };
        let slot = match t {
            Target::Start => 0,
            Target::Item(i) => i + 1,
        };
        let Some(p) = self.pos.get(slot) else { return };
        let r = icon_rect(&self.layout, *p);
        let x = (r.x + r.w / 2.0 - self.label.w / 2.0).clamp(4.0, (self.layout.win_w - 4.0 - self.label.w).max(4.0));
        let _ = self.label.sprite.SetOffset(v3(x, (r.y - 8.0 - self.label.h).max(0.0)));
    }

    fn hide_label(&mut self) {
        if self.label.visible {
            self.label.visible = false;
            let _ = self.label.sprite.SetIsVisible(false);
            let _ = self.label.sprite.StopAnimation(h!("Opacity"));
            let _ = self.label.sprite.SetBrush(None::<&CompositionBrush>);
            self.label.shown = None;
        }
    }

    // ---- trimming --------------------------------------------------------------------------------------------

    /// Ask for the graphics device to give back what the pictures used: a moment from now, at most every
    /// 30 s (the task card's rule, [`crate::features::tasks::show::trim_wait`]).
    fn request_trim(&mut self, app: &mut App) {
        if self.trim_timer.is_some() {
            return;
        }
        let wait = crate::features::tasks::show::trim_wait(self.trimmed.map(|t| t.elapsed()));
        self.trim_timer = Some(app.after(wait, trim_due));
    }
}

impl Drop for DockView {
    fn drop(&mut self) {
        // SAFETY: our windows.
        unsafe {
            let _ = ShowWindow(self.visual.0, SW_HIDE);
            let _ = ShowWindow(self.hit.0, SW_HIDE);
        }
        // The compositor target goes before the window it draws on.
        self.target = None;
        let _ = self.root.Children().and_then(|c| c.RemoveAll());
    }
}

fn trim_due(app: &mut App) {
    with_view(app, |v, _| {
        v.trim_timer = None;
        // A pointer on the dock is using the pictures: the next time the pointer leaves asks again.
        if v.pointer.is_some() {
            return;
        }
        v.gfx.trim();
        v.trimmed = Some(Instant::now());
    });
}

fn set_dot(iv: &mut ItemView, kind: Dot, full: bool, c: &Compositor) -> Result<()> {
    let _ = iv.dot.StopAnimation(h!("Opacity"));
    iv.dot.SetOpacity(1.0)?;
    match kind {
        Dot::Off => iv.dot.SetIsVisible(false)?,
        Dot::Dim | Dot::Bright => {
            iv.dot_brush.SetColor(col(0xffffff, if kind == Dot::Bright { 1.0 } else { 0.55 }))?;
            iv.dot.SetIsVisible(true)?;
        }
        Dot::Flash => {
            iv.dot_brush.SetColor(col(BUOY, 1.0))?;
            iv.dot.SetIsVisible(true)?;
            if full {
                let a = c.CreateScalarKeyFrameAnimation()?;
                a.InsertKeyFrame(0.0, 1.0)?;
                a.InsertKeyFrame(0.5, 0.3)?;
                a.InsertKeyFrame(1.0, 1.0)?;
                a.SetDuration(ms(1000.0))?;
                a.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
                iv.dot.StartAnimation(h!("Opacity"), &a)?;
            }
        }
    }
    iv.dot_kind = kind;
    Ok(())
}

/// Two bounces in 1.2 s, round and round, until the dock stops it (the window appeared, or 5 s passed).
fn start_bounce(c: &Compositor, iv: &ItemView, icon: f32) -> Result<()> {
    let j = -(icon * 0.42);
    let up: CompositionEasingFunction = c.CreateCubicBezierEasingFunction(v2(0.2, 0.8), v2(0.2, 1.0))?.cast()?;
    let down: CompositionEasingFunction = c.CreateCubicBezierEasingFunction(v2(0.8, 0.0), v2(0.8, 0.2))?.cast()?;
    let a = c.CreateScalarKeyFrameAnimation()?;
    a.InsertKeyFrame(0.0, 0.0)?;
    a.InsertKeyFrameWithEasingFunction(0.14, j, &up)?;
    a.InsertKeyFrameWithEasingFunction(0.28, 0.0, &down)?;
    a.InsertKeyFrameWithEasingFunction(0.37, j * 0.55, &up)?;
    a.InsertKeyFrameWithEasingFunction(0.46, 0.0, &down)?;
    a.InsertKeyFrame(1.0, 0.0)?;
    a.SetDuration(ms(1200.0))?;
    a.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
    iv.icon.StartAnimation(h!("Offset.Y"), &a)
}

fn stop_bounce(iv: &ItemView) -> Result<()> {
    let _ = iv.icon.StopAnimation(h!("Offset.Y"));
    iv.icon.SetOffset(v3(0.0, 0.0))
}

// ---- the dock's side: life cycle, pointer, intents ----------------------------------------------------------------

/// Take the view out of the dock's state for the call, so that it can use `app` freely, and put it back.
/// Nothing that can end up in [`update`] may run inside `f` (the view is not there to be updated): such
/// work is returned as an [`Intent`] and done afterwards.
fn with_view<R>(app: &mut App, f: impl FnOnce(&mut DockView, &mut App) -> R) -> Option<R> {
    let mut v = app.state_mut::<DockState>().view.take()?;
    let r = f(&mut v, app);
    app.state_mut::<DockState>().view = Some(v);
    Some(r)
}

/// Build the dock if it is not there (or is built for other settings) and reserve its room. Call it after
/// the taskbar was brought in line with the config (`appbar::sync_taskbar`), so the room is asked for in the
/// right place the first time.
pub fn ensure(app: &mut App) {
    if app.run_mode != crate::app::RunMode::Interactive || app.hit_hwnd().is_none() {
        return;
    }
    let wants = Wants::of(app);
    if app.state::<DockState>().view.as_ref().is_some_and(|v| v.wants != wants) {
        teardown(app);
    }
    if app.state::<DockState>().view.is_some() {
        // Only the magnification can have changed: the window has room for any of them.
        let mag = if wants.full { app.config().dock.magnification as f32 } else { 0.0 };
        if with_view(app, |v, _| std::mem::replace(&mut v.mag, mag) != mag).unwrap_or(false) {
            super::changed(app);
        }
        return;
    }
    let items = super::current_items(app);
    let view = match DockView::create(app, &items) {
        Ok(v) => v,
        Err(e) => return log_warn!("dock: cannot create the dock window: {e}"),
    };
    let strip = appbar::attach(app, view.strip_hwnd(), view.strip_h_px());
    if strip.is_none() {
        log_warn!("dock: the dock could not reserve its room; it floats over the work area");
    }
    app.state_mut::<DockState>().view = Some(view);
    super::changed(app);
}

/// Remove the view: its timers, its windows (after the room was given back).
pub fn teardown(app: &mut App) {
    // The appbar's window is the view's: the room is given back before it is destroyed.
    appbar::detach(app);
    let Some(mut v) = app.state_mut::<DockState>().view.take() else { return };
    for t in [v.label_timer.take(), v.trim_timer.take()].into_iter().flatten() {
        app.cancel_timer(t);
    }
    drop(v);
}

/// The dock's inputs changed (the items, the icons, the room, the bounces): draw again.
pub fn update(app: &mut App, items: &[Item]) {
    with_view(app, |v, app| v.update(app, items));
}

/// The island was hidden or shown (a full-screen app, a pause, a capture).
pub fn sync_visibility(app: &mut App) {
    with_view(app, |v, app| v.sync_visibility(app));
}

/// The dock hides for a full-screen app (`on`) or comes back, as it is told (the debug action `debug_fullscreen`
/// says it as it is; the appbar's word goes through [`appbar::fullscreen_holds`] first, see [`on_appbar_message`]).
pub fn set_fullscreen(app: &mut App, on: bool) {
    with_view(app, |v, app| {
        v.fullscreen = on;
        v.sync_visibility(app);
    });
}

/// A window came to the front (the tracker saw an activation): a full-screen hint that cannot hold any more
/// (the desktop, an ordinary window) ends, as the island's own does ([`appbar::fullscreen_holds`]).
pub fn foreground_changed(app: &mut App) {
    with_view(app, |v, app| {
        if v.fullscreen && !appbar::fullscreen_holds(true, crate::shell::foreground_rules_out_fullscreen()) {
            v.fullscreen = false;
            v.sync_visibility(app);
        }
    });
}

/// A message the strip window got (the appbar's callback, a display or work-area change): one
/// re-placement for the burst, and the dock hides for a full-screen app. The shell hints full screen for the
/// desktop too (Win+D), so the hint is filtered like the island's.
fn on_appbar_message(app: &mut App, msg: u32, wp: WPARAM, lp: LPARAM) {
    if let Some(Event::Fullscreen(on)) = appbar::handle_message(app, msg, wp, lp) {
        set_fullscreen(app, appbar::fullscreen_holds(on, crate::shell::foreground_rules_out_fullscreen()));
    }
}

/// The display or the DPI changed: place the dock on the primary monitor again, at its scale.
pub fn on_display_changed(app: &mut App) {
    if app.state::<DockState>().view.is_none() {
        return;
    }
    appbar::handle_message(app, WM_DISPLAYCHANGE, WPARAM(0), LPARAM(0));
    super::changed(app);
}

/// The pointer moved over the hit window (`x`, `y`: physical px from its top-left corner).
pub fn pointer_move(app: &mut App, x: i32, y: i32) {
    let intent = with_view(app, |v, app| v.pointer_move(app, x, y)).flatten();
    if let Some(i) = intent {
        run(app, i);
    }
}

pub fn pointer_leave(app: &mut App) {
    with_view(app, |v, app| v.pointer_leave(app));
}

pub fn button_down(app: &mut App, x: i32, y: i32, button: Button, shift: bool) {
    with_view(app, |v, _| v.button_down(x, y, button, shift));
}

pub fn button_up(app: &mut App, x: i32, y: i32, button: Button) {
    let intent = with_view(app, |v, _| v.button_up(x, y, button)).flatten();
    if let Some(i) = intent {
        run(app, i);
    }
}

pub fn button_cancel(app: &mut App) {
    with_view(app, |v, _| {
        if v.press.take().is_some() {
            v.reapply();
        }
    });
}

fn label_due(app: &mut App) {
    with_view(app, |v, _| {
        v.label_timer = None;
        if v.press.is_none()
            && v.pointer.is_some()
            && let Some(t) = v.hover
            && let Err(e) = v.show_label(t)
        {
            log_warn!("dock: cannot show the label: {e}");
        }
    });
}

impl DockView {
    fn to_dip(&self, x: i32, y: i32) -> (f32, f32) {
        (x as f32 / self.scale, y as f32 / self.scale)
    }

    fn pointer_move(&mut self, app: &mut App, x_px: i32, y_px: i32) -> Option<Intent> {
        self.last_px = (x_px, y_px);
        let (x, y) = self.to_dip(x_px, y_px);
        self.pointer = Some((x, y));
        if self.press.is_some() {
            self.drag_move(x_px);
            return None;
        }
        if !self.expanded {
            self.expanded = true;
            self.apply_region();
        }
        if let Err(e) = self.apply() {
            log_warn!("dock: cannot move the icons: {e}");
        }
        let t = hit_item(&self.layout, &self.pos, x, y);
        self.hover_changed(app, t);
        None
    }

    fn hover_changed(&mut self, app: &mut App, t: Option<Target>) {
        if t == self.hover {
            return;
        }
        self.hover = t;
        if let Some(id) = self.label_timer.take() {
            app.cancel_timer(id);
        }
        match t {
            None => self.hide_label(),
            // Moving from one icon to the next with the label up: it follows at once; otherwise it waits.
            Some(t) if self.label.visible => {
                if let Err(e) = self.show_label(t) {
                    log_warn!("dock: cannot show the label: {e}");
                }
            }
            Some(_) => self.label_timer = Some(app.after(LABEL_DWELL, label_due)),
        }
    }

    fn pointer_leave(&mut self, app: &mut App) {
        // A press holds the pointer (capture): its leave comes after it.
        if self.press.is_some() {
            return;
        }
        self.pointer = None;
        self.expanded = false;
        self.hover = None;
        if let Some(id) = self.label_timer.take() {
            app.cancel_timer(id);
        }
        self.hide_label();
        self.apply_region();
        if let Err(e) = self.apply() {
            log_warn!("dock: cannot move the icons back: {e}");
        }
        self.request_trim(app);
    }

    fn button_down(&mut self, x_px: i32, y_px: i32, button: Button, shift: bool) {
        let (x, y) = self.to_dip(x_px, y_px);
        let target = hit_item(&self.layout, &self.pos, x, y);
        self.hide_label();
        self.press = Some(Press { target, button, shift, from: (x_px, y_px), cancelled: false, drag: None });
    }

    /// The pointer moved with a button down: a pinned icon dragged more than [`DRAG_PX`] sideways follows
    /// the pointer, a running one is let alone (the press is cancelled).
    fn drag_move(&mut self, x_px: i32) {
        let x = x_px as f32 / self.scale;
        let pinned = self.metas.iter().take_while(|m| m.pinned).count();
        let Some(press) = self.press.as_mut() else { return };
        if press.cancelled || press.button != Button::Left {
            return;
        }
        if press.drag.is_none() && (x_px - press.from.0).abs() > DRAG_PX {
            match press.target {
                Some(Target::Item(i)) if self.metas.get(i).is_some_and(|m| m.pinned) => {
                    press.drag = Some(Drag { item: i, to: i, x });
                    if let Some(iv) = self.items.get(i) {
                        // The dragged icon is in the hand: no lag.
                        let _ = iv.slot.SetImplicitAnimations(None::<&ImplicitAnimationCollection>);
                    }
                }
                Some(Target::Item(_)) => press.cancelled = true,
                _ => {}
            }
        }
        let l = &self.layout;
        if let Some(d) = press.drag.as_mut() {
            let centres: Vec<f32> = (0..pinned).map(|i| rest_x(l, 1 + i) + l.base / 2.0).collect();
            d.x = x;
            d.to = drag_target_index(d.item, &centres, x);
            self.reapply();
        }
    }

    fn button_up(&mut self, x_px: i32, y_px: i32, button: Button) -> Option<Intent> {
        if self.press.as_ref().is_none_or(|p| p.button != button) {
            return None;
        }
        let press = self.press.take()?;
        if let Some(d) = press.drag {
            if let Some(iv) = self.items.get(d.item)
                && let Some(a) = &self.anim
            {
                let _ = iv.slot.SetImplicitAnimations(a);
            }
            self.reapply();
            return (d.item != d.to).then_some(Intent::Reorder { from: d.item, to: d.to });
        }
        if press.cancelled {
            return None;
        }
        let (x, y) = self.to_dip(x_px, y_px);
        let up = hit_item(&self.layout, &self.pos, x, y);
        // A click counts when the press and the release are on the same icon.
        if up != press.target {
            return None;
        }
        match (press.target?, button) {
            (Target::Start, Button::Left) => Some(Intent::Start),
            (Target::Start, Button::Middle) => None,
            (Target::Item(i), Button::Left) => self.metas.get(i).map(|m| Intent::Click { key: m.key.clone(), shift: press.shift }),
            (Target::Item(i), Button::Middle) => self.metas.get(i).map(|m| Intent::Click { key: m.key.clone(), shift: true }),
        }
    }
}

/// Carry out what a gesture asked.
fn run(app: &mut App, intent: Intent) {
    match intent {
        Intent::Start => open_start(),
        Intent::Click { key, shift } => {
            let Some(item) = super::current_items(app).into_iter().find(|i| i.key.same_app(&key)) else { return };
            let fg = app.state::<DockState>().tracker.as_ref().and_then(|t| t.foreground());
            let click = model::click(&item, fg, shift);
            act::run(app, &item, click);
        }
        Intent::Reorder { from, to } => {
            pins::reorder(&mut app.state_mut::<DockState>().pins, from, to);
            save_pins(app);
            super::refresh_lnks(app);
            super::changed(app);
        }
    }
}

/// Write `dock.json` soon (a burst of changes is one write, on the writer thread).
pub fn save_pins(app: &mut App) {
    app.save_later("dock", |app| {
        let json = serde_json::to_vec_pretty(&app.state::<DockState>().pins).ok()?;
        Some((pins::file(), json))
    });
}

// ---- the Start button ---------------------------------------------------------------------------------------------

fn key_input(vk: VIRTUAL_KEY, up: bool) -> INPUT {
    INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, wScan: 0, dwFlags: if up { KEYEVENTF_KEYUP } else { KEYBD_EVENT_FLAGS(0) }, time: 0, dwExtraInfo: 0 } } }
}

fn send(inputs: &[INPUT]) {
    // SAFETY: plain input injection of the user's own click (the Start button), like `hot_corners`.
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent != inputs.len() as u32 {
        log_warn!("dock: SendInput sent {sent} of {} events", inputs.len());
    }
}

/// A tap of the Windows key: the Start menu.
pub fn open_start() {
    send(&[key_input(VK_LWIN, false), key_input(VK_LWIN, true)]);
}

/// Win+X: the power-user menu.
pub fn open_win_x() {
    send(&[key_input(VK_LWIN, false), key_input(VK_X, false), key_input(VK_X, true), key_input(VK_LWIN, true)]);
}

// ---- the right-click menu -----------------------------------------------------------------------------------------

/// What a right click asks for, made while the app is borrowed.
pub enum Prepared {
    /// The Start button: Win+X.
    WinX,
    /// The menu of an icon: its key, its lines, the window that owns the menu and where it opens (screen px).
    Menu { key: AppKey, entries: Vec<Entry>, owner: HWND, at: (i32, i32) },
}

fn prepare_menu(app: &mut App, x_px: i32, y_px: i32) -> Option<Prepared> {
    let (hit, owner) = with_view(app, |v, _| {
        let (x, y) = v.to_dip(x_px, y_px);
        let t = hit_item(&v.layout, &v.pos, x, y)?;
        let slot = match t {
            Target::Start => 0,
            Target::Item(i) => i + 1,
        };
        let r = icon_rect(&v.layout, *v.pos.get(slot)?);
        let at = (v.win.l + ((r.x + r.w / 2.0) * v.scale).round() as i32, v.win.t + (r.y * v.scale).round() as i32 - 4);
        let key = match t {
            Target::Item(i) => v.metas.get(i).map(|m| m.key.clone()),
            Target::Start => None,
        };
        Some(((t, key, at), v.strip_hwnd()))
    })
    .flatten()?;
    match hit {
        (Target::Start, _, _) => Some(Prepared::WinX),
        (Target::Item(_), Some(key), at) => {
            let item = super::current_items(app).into_iter().find(|i| i.key.same_app(&key))?;
            let tracker = app.state::<DockState>().tracker.as_ref();
            let titles: Vec<(isize, String)> = item.windows.iter().filter_map(|h| tracker?.windows().iter().find(|w| w.hwnd == *h).map(|w| (*h, w.title.clone()))).collect();
            Some(Prepared::Menu { key, entries: menu::entries(&item, &titles), owner, at })
        }
        _ => None,
    }
}

/// A right click on the hit window (`x`, `y`: physical px). The menu is a modal loop of its own, so it
/// runs with the app free (not inside a borrow); what the user picked is done afterwards.
fn right_click(x: i32, y: i32) {
    let Some(prepared) = with_app(|a| prepare_menu(a, x, y)).flatten() else { return };
    match prepared {
        Prepared::WinX => open_win_x(),
        Prepared::Menu { key, entries, owner, at } => {
            let chosen = menu::track(owner, &entries, at);
            // The menu may have eaten the pointer's leave.
            with_app_or_defer(move |a| {
                recheck_pointer(a);
                if let Some(cmd) = chosen.cmd {
                    // A launch from the menu: the window that was in front gets the foreground back if it fails.
                    if cmd == Cmd::NewWindow {
                        act::remember_foreground(a, chosen.before);
                    }
                    run_cmd(a, &key, cmd);
                }
            });
        }
    }
}

/// After a menu: is the pointer still on the dock? If not, it left.
fn recheck_pointer(app: &mut App) {
    let outside = with_view(app, |v, _| {
        let mut p = POINT::default();
        let mut r = RECT::default();
        // SAFETY: plain getters on our window.
        let ok = unsafe { GetCursorPos(&mut p).is_ok() && GetWindowRect(v.hit.0, &mut r).is_ok() };
        let (x, y) = ((p.x - r.left) as f32 / v.scale, (p.y - r.top) as f32 / v.scale);
        let area = if v.expanded { expanded_rect(&v.layout) } else { v.layout.glass };
        !ok || x < area.x || x >= area.x + area.w || y < area.y || y >= area.y + area.h
    })
    .unwrap_or(false);
    if outside {
        pointer_leave(app);
    }
}

fn run_cmd(app: &mut App, key: &AppKey, cmd: Cmd) {
    let Some(item) = super::current_items(app).into_iter().find(|i| i.key.same_app(key)) else { return };
    match cmd {
        Cmd::Window(h) => {
            act::activate(h);
        }
        Cmd::NewWindow => {
            let click = if item.windows.is_empty() { model::Click::Launch } else { model::Click::NewInstance };
            act::run(app, &item, click);
        }
        Cmd::Pin => {
            // A running app is pinned by what it is: its AUMID when that is its key, else its program.
            let target = match &item.key {
                AppKey::Aumid(a) => a.clone(),
                AppKey::Path(p) => p.clone(),
            };
            if pins::pin(&mut app.state_mut::<DockState>().pins, Pin { name: item.name.clone(), target }) {
                save_pins(app);
                super::refresh_lnks(app);
                super::changed(app);
            }
        }
        Cmd::Unpin => {
            if let Some(idx) = item.pinned
                && pins::unpin(&mut app.state_mut::<DockState>().pins, idx).is_some()
            {
                save_pins(app);
                super::refresh_lnks(app);
                super::changed(app);
            }
        }
        Cmd::Close => {
            act::close(&item);
        }
    }
}

// ---- the windows' procedures --------------------------------------------------------------------------------------

fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32)
}

/// The transparent window: never takes input (it is click-through) and is never activated.
extern "system" fn visual_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        // A tool that closes the window would destroy it under `DockView`: only `Drop` destroys it.
        WM_CLOSE => LRESULT(0),
        // SAFETY: the default procedure of our own window.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

/// The window the pointer works on. A click never activates it.
extern "system" fn hit_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: a window procedure on the UI thread; every call below is on `hwnd`.
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            // A tool that closes the window would destroy it under `DockView`: only `Drop` destroys it.
            WM_CLOSE => LRESULT(0),
            WM_SETCURSOR => {
                if let Ok(c) = LoadCursorW(None, IDC_ARROW) {
                    SetCursor(Some(c));
                }
                LRESULT(1)
            }
            WM_MOUSEMOVE => {
                // Windows reports the pointer leaving only for one that is over the window.
                let (mut p, mut r) = (POINT::default(), RECT::default());
                if GetCursorPos(&mut p).is_ok() && GetWindowRect(hwnd, &mut r).is_ok() && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom {
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                }
                let (x, y) = lparam_xy(lp);
                with_app_or_defer(move |a| pointer_move(a, x, y));
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                with_app_or_defer(pointer_leave);
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => {
                let _ = SetCapture(hwnd);
                let (x, y) = lparam_xy(lp);
                let button = if msg == WM_MBUTTONDOWN || msg == WM_MBUTTONDBLCLK { Button::Middle } else { Button::Left };
                let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
                with_app_or_defer(move |a| button_down(a, x, y, button, shift));
                LRESULT(0)
            }
            WM_LBUTTONUP | WM_MBUTTONUP => {
                let (x, y) = lparam_xy(lp);
                let button = if msg == WM_MBUTTONUP { Button::Middle } else { Button::Left };
                // The press is handled before the capture is let go: releasing it sends `WM_CAPTURECHANGED`.
                with_app_or_defer(move |a| button_up(a, x, y, button));
                // The leave of a pointer that was held (captured) was not acted on: look where it is now.
                with_app_or_defer(recheck_pointer);
                let _ = ReleaseCapture();
                LRESULT(0)
            }
            WM_CAPTURECHANGED => {
                with_app_or_defer(button_cancel);
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                let (x, y) = lparam_xy(lp);
                right_click(x, y);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

/// The invisible window that holds the room (the appbar) and owns the menu: it takes the appbar's
/// callback, the display and work-area changes, and Explorer's `TaskbarCreated`.
extern "system" fn strip_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let created = crate::shell::tray::taskbar_created();
    if created != 0 && msg == created {
        with_app_or_defer(appbar::on_taskbar_created);
        return LRESULT(0);
    }
    match msg {
        WM_DOCK_APPBAR | WM_SETTINGCHANGE | WM_DISPLAYCHANGE | WM_DPICHANGED => {
            with_app_or_defer(move |a| on_appbar_message(a, msg, wp, lp));
            LRESULT(0)
        }
        // Closed from outside, the strip window would be destroyed under the appbar (Explorer drops it, and the dock
        // stays broken until it is toggled): only `Drop` destroys it.
        WM_CLOSE => LRESULT(0),
        // SAFETY: the default procedure of our own window.
        _ => unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
}

// ---- debug (MOKU_DEBUG=1 only): the pointer played through the dock's own code path ---------------------------------

/// The slots are numbered from the Start button (0). Where the pointer would be to rest on slot `slot` of
/// the dock, as physical px from the window's top-left corner.
fn debug_point(app: &App, slot: usize) -> Option<(i32, i32)> {
    let v = app.state::<DockState>().view.as_ref()?;
    let rest = slot_positions(&v.layout, None);
    let p = rest.get(slot)?;
    Some((((p.x + v.layout.base / 2.0) * v.scale).round() as i32, ((v.layout.baseline - v.layout.icon / 2.0) * v.scale).round() as i32))
}

/// `dock.debug_*` actions of the view, for the live checks: `debug_state` (logs where everything is),
/// `debug_hover:<slot|off>`, `debug_click:<slot>[:m|:s]` (middle, shift), `debug_drag:<from>:<to>[:hold]` and
/// `debug_release`, `debug_menu:<slot>[:<ms>]` (a right click; the menu is closed after `ms`),
/// `debug_cmd:<slot>:<new|pin|unpin|close>` (what a menu line does), `debug_scale:<factor|off>`,
/// `debug_bounce:<slot>`, `debug_dot:<slot>:<flash|bright|dim|off>`, `debug_hidden:<on|off>` (the island hides like for a capture) and
/// `debug_fullscreen:<on|off>` (the appbar's word for a full-screen app). Returns whether it was one of these.
pub fn debug(app: &mut App, name: &str, arg: Option<&str>) -> bool {
    let mut parts = arg.unwrap_or("").split(':');
    let (first, second, third) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let slot = |s: &str| s.parse::<usize>().ok();
    match name {
        "debug_state" => {
            let Some(v) = app.state::<DockState>().view.as_ref() else {
                log_info!("dock debug: no view");
                return true;
            };
            let bar = app.state::<DockState>().appbar.as_ref().map(|b| (b.rect().map(|r| [r.l, r.t, r.r, r.b]), b.height()));
            // SAFETY: plain getters; only the class name and the pid of the foreground window are read.
            let (fg_class, fg_pid) = unsafe {
                let f = windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow();
                let mut buf = [0u16; 64];
                let n = windows::Win32::UI::WindowsAndMessaging::GetClassNameW(f, &mut buf);
                let mut pid = 0u32;
                windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId(f, Some(&mut pid));
                (String::from_utf16_lossy(&buf[..n.max(0) as usize]), pid)
            };
            let json = serde_json::json!({
                "window": [v.win.l, v.win.t, v.win.r, v.win.b],
                "scale": v.scale,
                "icon": v.icon,
                "magnification": v.mag,
                "slots": v.layout.slots,
                "win_dip": [v.layout.win_w, v.layout.win_h],
                "glass": [v.layout.glass.x, v.layout.glass.y, v.layout.glass.w, v.layout.glass.h],
                "strip_h": v.layout.strip_h,
                "appbar": bar.map(|(r, h)| serde_json::json!({"rect": r, "h": h})),
                "shown": v.shown,
                "fullscreen": v.fullscreen,
                "expanded": v.expanded,
                "pos": v.pos.iter().map(|p| [(p.x * 10.0).round() / 10.0, (p.scale * 100.0).round() / 100.0]).collect::<Vec<_>>(),
                "pins": app.state::<DockState>().pins.iter().map(|p| p.name.clone()).collect::<Vec<_>>(),
                "press": v.press.as_ref().map(|p| format!("{:?} drag={:?} cancelled={}", p.target, p.drag.map(|d| (d.item, d.to)), p.cancelled)),
                "pointer": v.pointer,
                "hover": format!("{:?}", v.hover),
                "label": v.label.visible,
                "pictures": v.items.iter().filter(|i| i.px > 0).count(),
                "items": v.items.len(),
                "bouncing": v.items.iter().filter(|i| i.bouncing).count(),
                "dots": v.items.iter().filter(|i| i.dot_kind != Dot::Off).count(),
                "foreground_class": fg_class,
                "foreground_pid": fg_pid,
                "own_pid": std::process::id(),
            });
            log_info!("dock debug: state {json}");
        }
        "debug_hover" => {
            if first == "off" {
                pointer_leave(app);
            } else if let Some((x, y)) = slot(first).and_then(|s| debug_point(app, s)) {
                pointer_move(app, x, y);
            }
        }
        "debug_click" => {
            if let Some((x, y)) = slot(first).and_then(|s| debug_point(app, s)) {
                let button = if second == "m" { Button::Middle } else { Button::Left };
                pointer_move(app, x, y);
                button_down(app, x, y, button, second == "s");
                button_up(app, x, y, button);
            }
        }
        "debug_drag" => {
            if let (Some((x0, y)), Some((x1, _))) = (slot(first).and_then(|s| debug_point(app, s)), slot(second).and_then(|s| debug_point(app, s))) {
                pointer_move(app, x0, y);
                button_down(app, x0, y, Button::Left, false);
                for step in 1..=10 {
                    pointer_move(app, x0 + (x1 - x0) * step / 10, y);
                }
                if third != "hold" {
                    button_up(app, x1, y, Button::Left);
                }
            }
        }
        "debug_release" => {
            let at = app.state::<DockState>().view.as_ref().map(|v| v.last_px);
            if let Some((x, y)) = at {
                button_up(app, x, y, Button::Left);
            }
        }
        "debug_menu" => {
            if let Some((x, y)) = slot(first).and_then(|s| debug_point(app, s)) {
                let hwnd = app.state::<DockState>().view.as_ref().map(|v| v.hit.0);
                let hold = second.parse::<u64>().unwrap_or(900);
                if let Some(h) = hwnd {
                    // The menu is a modal loop: it opens from the window procedure, with the app free, and a timer
                    // of the app closes it (`EndMenu`), so nothing waits for a click.
                    app.after(Duration::from_millis(hold), |_| {
                        // SAFETY: closes the menu of this thread, if there is one.
                        unsafe {
                            let _ = windows::Win32::UI::WindowsAndMessaging::EndMenu();
                        }
                    });
                    // SAFETY: a posted message to our own window.
                    unsafe {
                        let _ = windows::Win32::UI::WindowsAndMessaging::PostMessageW(Some(h), WM_RBUTTONUP, WPARAM(0), LPARAM(((y as isize) << 16) | (x as isize & 0xffff)));
                    }
                }
            }
        }
        "debug_cmd" => {
            let key = slot(first).and_then(|s| s.checked_sub(1)).and_then(|i| app.state::<DockState>().view.as_ref()?.metas.get(i).map(|m| m.key.clone()));
            let cmd = match second {
                "new" => Some(Cmd::NewWindow),
                "pin" => Some(Cmd::Pin),
                "unpin" => Some(Cmd::Unpin),
                "close" => Some(Cmd::Close),
                _ => None,
            };
            if let (Some(key), Some(cmd)) = (key, cmd) {
                run_cmd(app, &key, cmd);
            }
        }
        "debug_scale" => {
            let f = first.parse::<f32>().ok().filter(|f| (0.5..=4.0).contains(f));
            with_view(app, |v, _| v.scale_override = f);
            super::changed(app);
        }
        "debug_bounce" => {
            let key = slot(first).and_then(|s| s.checked_sub(1)).and_then(|i| app.state::<DockState>().view.as_ref()?.metas.get(i).map(|m| m.key.clone()));
            if let Some(key) = key {
                // A bounce nobody ends but the 5 s timer: the app has "1000 windows" already.
                app.state_mut::<DockState>().bounces.start(key, 1000, Instant::now());
                app.after(act::BOUNCE_MAX + Duration::from_millis(50), act::update_bounces);
                super::changed(app);
            }
        }
        // The dot of an item as if the model said so (until the next change of the items): the pulse can be seen without a window that flashes.
        "debug_dot" => {
            let kind = match second {
                "flash" => Some(Dot::Flash),
                "bright" => Some(Dot::Bright),
                "dim" => Some(Dot::Dim),
                "off" => Some(Dot::Off),
                _ => None,
            };
            if let (Some(i), Some(kind)) = (slot(first).and_then(|s| s.checked_sub(1)), kind) {
                with_view(app, |v, _| {
                    let (full, c) = (v.wants.full, v.c.clone());
                    if let Some(iv) = v.items.get_mut(i) {
                        let _ = set_dot(iv, kind, full, &c);
                    }
                });
            }
        }
        "debug_hidden" => app.hide_island(first == "on"),
        "debug_fullscreen" => set_fullscreen(app, first == "on"),
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const ICON: f32 = 48.0;

    /// An app the shell has no icon for is drawn as a tile, never left as an empty slot, and the tile gives way to
    /// the icon when that arrives later.
    #[test]
    fn a_slot_without_an_icon_gets_a_tile_that_gives_way_to_the_icon() {
        let ops = fallback_glyph(128.0);
        assert!(!ops.is_empty(), "something is drawn");
        let inside = |r: Rect| r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= 128.0 && r.y + r.h <= 128.0;
        for op in &ops {
            match op {
                Op::Fill { r, .. } | Op::Stroke { r, .. } => assert!(inside(*r), "{r:?} is inside the tile"),
                other => panic!("only fills and strokes: {other:?}"),
            }
        }
        // The tile is the whole slot; the window glyph sits in its middle.
        assert!(matches!(&ops[0], Op::Fill { r, .. } if r.w == 128.0 && r.h == 128.0));
        let Op::Stroke { r: win, .. } = &ops[2] else { panic!("the window outline comes third") };
        assert!((win.x * 2.0 + win.w - 128.0).abs() < 0.01 && (win.y * 2.0 + win.h - 128.0).abs() < 0.01, "centred: {win:?}");
        // Small sizes keep a visible stroke.
        assert!(matches!(&fallback_glyph(32.0)[2], Op::Stroke { width, .. } if *width >= 1.0));
        // Redraw only when what is on the sprite is not what is wanted: another size, or tile against icon.
        assert!(redraw_needed((0, false), 96, false), "nothing drawn yet");
        assert!(redraw_needed((0, false), 96, true));
        assert!(!redraw_needed((96, true), 96, true), "the tile is up and stays");
        assert!(!redraw_needed((96, false), 96, false));
        assert!(redraw_needed((96, true), 96, false), "the icon arrived: it replaces the tile at the same size");
        assert!(redraw_needed((96, false), 128, false), "another size");
    }

    #[test]
    fn layout_centres_strip_and_reserves_start_slot() {
        // Three pins and two running apps, the default size and magnification.
        let l = layout(5, 3, ICON, 60.0);
        assert_eq!(l.slots, 6, "the Start button is a slot of its own, ahead of the items");
        assert_eq!(l.base, 54.0);
        assert_eq!(l.sep_before, Some(4), "after the Start button and the three pins");
        assert_eq!(l.glass.w, 2.0 * PAD_X + 6.0 * 54.0 + SEP_W);
        assert_eq!(l.glass.h, PAD_TOP + ICON + DOT_ZONE);
        // The dock is centred in its window, and the bottom of the strip is the bottom of the window.
        assert_eq!(2.0 * l.glass.x + l.glass.w, l.win_w);
        assert_eq!(l.glass.y + l.glass.h + BOTTOM_MARGIN, l.win_h);
        assert_eq!(l.strip_h, l.glass.h + BOTTOM_MARGIN, "the appbar reserves the rest height only");
        assert_eq!(l.baseline, l.glass.y + PAD_TOP + ICON);
        // The Start button is the first slot; the separator pushes the slots after it.
        assert_eq!(rest_x(&l, 0), l.glass.x + PAD_X);
        assert_eq!(rest_x(&l, 1), l.glass.x + PAD_X + 54.0);
        assert_eq!(rest_x(&l, 3), l.glass.x + PAD_X + 3.0 * 54.0);
        assert_eq!(rest_x(&l, 4), l.glass.x + PAD_X + 4.0 * 54.0 + SEP_W);
        // At rest every slot is a plain icon, centred in its slot, sitting on the baseline.
        let rest = slot_positions(&l, None);
        assert_eq!(rest.len(), 6);
        assert!(rest.iter().all(|p| p.scale == 1.0));
        let r0 = icon_rect(&l, rest[0]);
        assert_eq!((r0.x, r0.y, r0.w, r0.h), (rest_x(&l, 0) + 3.0, l.baseline - ICON, ICON, ICON));
        assert_eq!(glass_rect(&l, &rest), l.glass, "the glass at rest is the layout's");
        // The rest strip does not depend on how many apps run; only its width does.
        let start_only = layout(0, 0, ICON, 60.0);
        assert_eq!((start_only.slots, start_only.sep_before), (1, None));
        assert_eq!((start_only.glass.h, start_only.strip_h, start_only.win_h), (l.glass.h, l.strip_h, l.win_h));
        // No separator without pins, or without running apps that are not pinned.
        assert_eq!(layout(2, 0, ICON, 60.0).sep_before, None);
        assert_eq!(layout(3, 3, ICON, 60.0).sep_before, None);
        assert_eq!(layout(3, 3, ICON, 60.0).glass.w, 2.0 * PAD_X + 4.0 * 54.0);
        // The window leaves room above for icons at their peak scale (with the bounce and the label) ...
        assert!(l.baseline - l.peak * ICON * (1.0 + BOUNCE_K) >= LABEL_ZONE - 1.0, "{l:?}");
        assert_eq!(l.peak, 1.6);
        // ... and none for magnification when it is off.
        let flat = layout(5, 3, ICON, 0.0);
        assert_eq!(flat.peak, 1.0);
        assert!(flat.win_h < l.win_h);
        // The window sits on the strip the system granted, centred, its bottom on the strip's bottom.
        let strip = IRect::new(0, 959, 1920, 1032);
        let w = window_rect(strip, l.win_w, l.win_h, 1.0);
        assert_eq!(w.b, 1032);
        assert_eq!(w.w(), l.win_w.round() as i32);
        assert!((w.l + w.r - 1920).abs() <= 1, "centred on the monitor (a pixel off when the width is odd)");
        // At 150 % the window is 1.5 times as big in pixels, and still centred on its bottom.
        let w15 = window_rect(strip, l.win_w, l.win_h, 1.5);
        assert_eq!((w15.w(), w15.h()), ((l.win_w * 1.5).round() as i32, (l.win_h * 1.5).round() as i32));
        assert_eq!(w15.b, 1032);
        assert!((w15.l + w15.r - 1920).abs() <= 1);
        // A monitor that does not start at the origin.
        let w2 = window_rect(IRect::new(-1920, 100, 0, 200), 400.0, 150.0, 1.0);
        assert_eq!((w2.l, w2.r, w2.b), (-1160, -760, 200));
        // Other sizes keep the same rules (the size setting is 32 to 80).
        for icon in [32.0, 64.0, 80.0] {
            let l = layout(7, 4, icon, 100.0);
            assert_eq!(l.base, icon + (icon / 8.0).round());
            assert_eq!(2.0 * l.glass.x + l.glass.w, l.win_w);
            assert_eq!(l.glass.y + l.glass.h + BOTTOM_MARGIN, l.win_h);
            assert!(l.glass.x >= l.ext && l.glass.x >= LABEL_MAX_W / 2.0, "room at the sides: {l:?}");
        }
    }

    #[test]
    fn hit_maps_pointer_to_item_with_magnified_rects() {
        let l = layout(4, 3, ICON, 60.0);
        let rest = slot_positions(&l, None);
        let mid_y = l.baseline - ICON / 2.0;
        let centre = |i: usize, s: &[SlotPos]| s[i].x + s[i].scale * l.base / 2.0;
        // At rest each slot is hit by its own column; slot 0 is the Start button, slot 1 the first item.
        assert_eq!(hit_item(&l, &rest, centre(0, &rest), mid_y), Some(Target::Start));
        assert_eq!(hit_item(&l, &rest, centre(1, &rest), mid_y), Some(Target::Item(0)));
        assert_eq!(hit_item(&l, &rest, centre(3, &rest), mid_y), Some(Target::Item(2)));
        assert_eq!(hit_item(&l, &rest, centre(4, &rest), mid_y), Some(Target::Item(3)), "after the separator");
        // The separator itself, and what is left or right of the dock, is nothing.
        let sep_x = rest_x(&l, 4) - SEP_W / 2.0;
        assert_eq!(hit_item(&l, &rest, sep_x, mid_y), None);
        assert_eq!(hit_item(&l, &rest, l.glass.x - 4.0, mid_y), None);
        assert_eq!(hit_item(&l, &rest, l.glass.x + l.glass.w + 4.0, mid_y), None);
        // Above the icons and below the glass is nothing either.
        assert_eq!(hit_item(&l, &rest, centre(2, &rest), l.baseline - ICON - 1.0), None);
        assert_eq!(hit_item(&l, &rest, centre(2, &rest), l.glass.y + l.glass.h + 1.0), None);
        // The pointer over item 1 (slot 2) magnifies it: its icon is taller than at rest, so a point above
        // the resting icon is on it now.
        let p = centre(2, &rest);
        let big = slot_positions(&l, Some(p));
        assert!(big[2].scale > 1.55 && big[2].scale <= 1.6 + 1e-4, "{:?}", big[2]);
        let above_rest = l.baseline - ICON - 8.0;
        assert_eq!(hit_item(&l, &big, centre(2, &big), above_rest), Some(Target::Item(1)), "on the magnified icon");
        assert_eq!(hit_item(&l, &rest, centre(2, &rest), above_rest), None, "the same point misses the resting one");
        // A neighbour that grows less is only as tall as it grew.
        let top_of = |i: usize| icon_rect(&l, big[i]).y;
        assert!(top_of(2) < top_of(1) && top_of(1) < top_of(0), "the icons fall off with distance");
        assert_eq!(hit_item(&l, &big, centre(0, &big), top_of(0) - 1.0), None);
        assert_eq!(hit_item(&l, &big, centre(0, &big), top_of(0) + 1.0), Some(Target::Start));
        // Edge to edge: wherever the pointer goes along the glass (but the separator) it is on some slot,
        // and it is on the slot whose magnified column holds it.
        let mut x = l.glass.x + 1.0;
        while x < l.glass.x + l.glass.w - 1.0 {
            let s = slot_positions(&l, Some(x));
            let g = glass_rect(&l, &s);
            let probe = (x - l.glass.x) + g.x; // the same fraction along, but inside the widened glass
            let hit = hit_item(&l, &s, probe.clamp(g.x + PAD_X + 1.0, g.x + g.w - PAD_X - 1.0), l.baseline - 1.0);
            let on_sep = s.iter().enumerate().any(|(i, p)| l.sep_before == Some(i) && (probe.clamp(g.x + PAD_X + 1.0, g.x + g.w - PAD_X - 1.0) - (p.x - SEP_W / 2.0)).abs() <= SEP_W / 2.0 + 0.01);
            assert!(hit.is_some() || on_sep, "x={x} probe={probe} slots={s:?}");
            x += 5.0;
        }
        // The magnified strip stays centred on the same middle and is wider than at rest.
        let s = slot_positions(&l, Some(centre(0, &rest)));
        let (g, g0) = (glass_rect(&l, &s), l.glass);
        assert!(g.w > g0.w && ((g.x + g.w / 2.0) - (g0.x + g0.w / 2.0)).abs() < 1e-3, "{g:?} vs {g0:?}");
        assert_eq!((g.y, g.h), (g0.y, g0.h), "the glass does not grow taller");
        // The pointer past the separator is measured in the slots, so the icon under it peaks.
        let past = slot_positions(&l, Some(centre(4, &rest)));
        let peak_slot = (0..past.len()).max_by(|a, b| past[*a].scale.total_cmp(&past[*b].scale));
        assert_eq!(peak_slot, Some(4));
        // Magnification off: nothing grows, wherever the pointer is.
        let flat = layout(4, 3, ICON, 0.0);
        assert!(slot_positions(&flat, Some(100.0)).iter().all(|p| p.scale == 1.0));
        // The part of the window that keeps the magnification up reaches the top of the biggest icon.
        let e = expanded_rect(&l);
        assert!(e.x < l.glass.x && e.x + e.w > l.glass.x + l.glass.w && e.y <= l.baseline - l.peak * ICON);
        assert_eq!(e.y + e.h, l.glass.y + l.glass.h);
    }

    #[test]
    fn the_dot_says_running_in_front_and_asking_for_attention() {
        let item = |windows: &[isize], foreground: bool, flashing: bool| Item { key: AppKey::path(r"c:.exe"), name: "A".into(), pinned: None, windows: windows.to_vec(), foreground, flashing };
        assert_eq!(dot_of(&item(&[], false, false)), Dot::Off, "an app that does not run has no dot");
        assert_eq!(dot_of(&item(&[3], false, false)), Dot::Dim);
        assert_eq!(dot_of(&item(&[3, 4], true, false)), Dot::Bright, "the one in front is brighter");
        assert_eq!(dot_of(&item(&[3], false, true)), Dot::Flash);
        assert_eq!(dot_of(&item(&[3], true, true)), Dot::Flash, "asking for attention wins");
        assert_eq!(dot_of(&item(&[], false, true)), Dot::Off, "nothing runs: nothing to flash");
    }

    #[test]
    fn drag_reorder_target_index() {
        // Five pins, centres every 54 px from 30.
        let c: Vec<f32> = (0..5).map(|i| 30.0 + 54.0 * i as f32).collect();
        // Item 0 dragged right: the places it passes.
        assert_eq!(drag_target_index(0, &c, 10.0), 0, "still at the start");
        assert_eq!(drag_target_index(0, &c, 100.0), 1, "past the centre of item 1");
        assert_eq!(drag_target_index(0, &c, 140.0), 2);
        assert_eq!(drag_target_index(0, &c, 9000.0), 4, "never beyond the last pin");
        // Item 3 dragged left.
        assert_eq!(drag_target_index(3, &c, 9000.0), 4);
        assert_eq!(drag_target_index(3, &c, 150.0), 3, "back where it was");
        assert_eq!(drag_target_index(3, &c, 100.0), 2);
        assert_eq!(drag_target_index(3, &c, 40.0), 1, "past item 0's centre");
        assert_eq!(drag_target_index(3, &c, -500.0), 0);
        // The dragged item's own centre does not count.
        assert_eq!(drag_target_index(2, &c, 138.0), 2);
        assert_eq!(drag_target_index(2, &c, 80.0), 1);
        // Degenerate: one pin, none.
        assert_eq!(drag_target_index(0, &c[..1], 500.0), 0);
        assert_eq!(drag_target_index(0, &[], 500.0), 0);
        // The others slide aside: who sits where while 1 is dragged to 3, and 3 to 0.
        assert_eq!(drag_order(5, 1, 3), vec![0, 2, 3, 1, 4]);
        assert_eq!(drag_order(5, 3, 0), vec![3, 0, 1, 2, 4]);
        assert_eq!(drag_order(5, 2, 2), vec![0, 1, 2, 3, 4], "no move");
        assert_eq!(drag_order(3, 0, 9), vec![1, 2, 0], "past the end is the end");
        // The result of the drop is what `pins::reorder` makes of it: the pin ends up at the index.
        let mut pins: Vec<usize> = (0..5).collect();
        let (from, to) = (1, 3);
        let moved = pins.remove(from);
        pins.insert(to, moved);
        assert_eq!(pins, drag_order(5, from, to));
    }
}
