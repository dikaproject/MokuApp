//! The window of the task card: a separate top-most tool window that a click never activates, with
//! the island's own composition drawing on a translucent dark tint.
//!
//! * The window is a plain non-layered popup owned by the island's main window, `WS_EX_NOACTIVATE`
//!   and `WS_EX_NOREDIRECTIONBITMAP`. DWM supplies the rounded corners (`DWMWCP_ROUND`), the shadow and
//!   the hairline border, and the shadow lies outside the window, so there is no click-through shadow to
//!   cut out. The window takes mouse input itself (no separate hit window) and hands it on as [`Mouse`]
//!   events.
//! * The content is a [`Node`] (the UI kit's tree) laid out and rasterised by the island's own
//!   [`Gfx`] into one composition sprite, over a flat tint from `[appearance] material`. The window
//!   makes its `DesktopWindowTarget` on the island's own `Compositor` and draws through a shared handle
//!   of the island's `Gfx` ([`Gfx::share`]): it builds no Direct3D / Direct2D device of its own, so
//!   showing the card is cheap, and nothing of it is resident while it is hidden (dropping a
//!   [`CardWindow`] frees its window, visuals, surfaces and caches).
//! * What is behind the content is a [`Backdrop`]. The look the card ships with is [`Backdrop::Tint`]:
//!   the tint alone at the island's no-blur opacities (Dark 0.72 / 0.88, Black 0.90 / 0.95). Windows
//!   11's acrylic (`DWMWA_SYSTEMBACKDROP_TYPE = DWMSBT_TRANSIENTWINDOW`, client area extended into the
//!   frame) is wired up as well, but DWM paints it as a flat grey, not a blur, on a window that is never
//!   the active one, and this card never is (Task 3 spike): see [`SYSTEM_ACRYLIC`].
//!
//! Compositor animations (keyed sprites' motion, the island's other `Live` items) are not part of this
//! window: ops and keyed ops are drawn once, as they are. The one live item it has is the caret of its
//! text field: a sprite the compositor blinks by itself, so nothing ticks while the field has the keyboard.
//!
//! The window never takes the keyboard by itself: `WM_MOUSEACTIVATE` says no. Only while the text field
//! has it (`App::focus_input_in`) the window is activatable, and the island's keyboard code
//! (`shell::keyboard`) gets its messages first.

use std::sync::OnceLock;

use moku_core::config::Material;
use windows::UI::Color;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{AnimationIterationBehavior, CompositionBrush, CompositionDrawingSurface, CompositionStretch, Compositor, ContainerVisual, SpriteVisual};
use windows::Wdk::System::SystemServices::RtlGetVersion;
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromRect};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::SystemInformation::OSVERSIONINFOW;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, TME_LEAVE, TRACKMOUSEEVENT, TrackMouseEvent};
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, HSTRING, Interface, PCWSTR, Result, h, w};
use windows_numerics::{Vector2, Vector3};

use crate::app::with_app_or_defer;
use crate::i18n::tr;
use crate::scene::gfx::Gfx;
use crate::ui::layout::{self, Hit, Laid, Live, Measure};
use crate::ui::{Node, Rect, Rgba};

/// What is behind the card's content.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Backdrop {
    /// Windows 11's acrylic, drawn by DWM.
    Acrylic,
    /// No system backdrop: the tint alone, at the island's no-blur opacities.
    Tint,
}

/// The first Windows 11 build that has `DWMWA_SYSTEMBACKDROP_TYPE` (22H2).
pub const MIN_BUILD: u32 = 22621;

/// The backdrop for a Windows build and the "Transparency effects" setting. Pure.
pub fn backdrop_for(build: u32, transparency_on: bool) -> Backdrop {
    if build >= MIN_BUILD && transparency_on { Backdrop::Acrylic } else { Backdrop::Tint }
}

/// Does the card sit on Windows' acrylic? Not yet: the spike showed DWM drawing it as a flat grey (the
/// fallback of an inactive window), never a blur, on this never-active window, in every variant the
/// plan listed (`WS_EX_NOREDIRECTIONBITMAP` off, `DWMSBT_MAINWINDOW`) and with no content at all. So the
/// card ships on [`Backdrop::Tint`], which is the plan's fallback look, and this stays off until a way to
/// get the blur is found. `MOKU_TASKS_BACKDROP=acrylic` (with `MOKU_DEBUG=1`) shows the acrylic path
/// anyway, where the system offers it.
pub const SYSTEM_ACRYLIC: bool = false;

/// The backdrop to use. `system` is what Windows offers ([`backdrop_for`]). With `MOKU_DEBUG=1`,
/// `MOKU_TASKS_BACKDROP=tint` forces the tint (the look of "Transparency effects" turned off, on a
/// machine that has acrylic) and `acrylic` asks for the system's; nothing else is read. Pure.
fn chosen_backdrop(debug: Option<&str>, var: Option<&str>, system: Backdrop, ship_acrylic: bool) -> Backdrop {
    match var.filter(|_| debug == Some("1")) {
        Some(v) if v.eq_ignore_ascii_case("tint") => Backdrop::Tint,
        Some(v) if v.eq_ignore_ascii_case("acrylic") => system,
        _ if ship_acrylic => system,
        _ => Backdrop::Tint,
    }
}

/// The real Windows build (`RtlGetVersion`, which a manifest cannot make lie), read once.
fn windows_build() -> u32 {
    static BUILD: OnceLock<u32> = OnceLock::new();
    *BUILD.get_or_init(|| {
        let mut v = OSVERSIONINFOW { dwOSVersionInfoSize: size_of::<OSVERSIONINFOW>() as u32, ..Default::default() };
        // SAFETY: `v` is a valid OSVERSIONINFOW with its size set.
        let _ = unsafe { RtlGetVersion(&mut v) };
        v.dwBuildNumber
    })
}

/// Settings → Personalization → Colors → "Transparency effects" (`EnableTransparency`, read only).
/// Windows' default is on, so a missing value counts as on.
fn transparency_on() -> bool {
    let (mut v, mut size) = (1u32, 4u32);
    // SAFETY: `v` is 4 bytes, `size` says so.
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("EnableTransparency"),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as _),
            Some(&mut size),
        )
    };
    r != ERROR_SUCCESS || v != 0
}

/// What Windows offers right now: acrylic on Windows 11 22H2 or later with "Transparency effects" on.
fn system_backdrop() -> Backdrop {
    backdrop_for(windows_build(), transparency_on())
}

fn backdrop_now() -> Backdrop {
    let (debug, var) = (std::env::var("MOKU_DEBUG").ok(), std::env::var("MOKU_TASKS_BACKDROP").ok());
    chosen_backdrop(debug.as_deref(), var.as_deref(), system_backdrop(), SYSTEM_ACRYLIC)
}

/// Does Windows offer its acrylic right now? (Windows 11 22H2 or later (build 22621), and "Transparency
/// effects" on.) Whether the card uses it is [`SYSTEM_ACRYLIC`].
pub fn backdrop_available() -> bool {
    system_backdrop() == Backdrop::Acrylic
}

/// Opacity of the dark tint over the acrylic, which already darkens and blurs by itself.
const ACRYLIC_DARK: f32 = 0.35;

/// The tint over the backdrop: colour (`0xRRGGBB`) and opacity, for the compact card (`panel` false) or
/// the expanded one. Over [`Backdrop::Tint`] it is the island's no-blur glass (Dark 0.72 / 0.88, Black
/// 0.90 / 0.95); over acrylic Dark is light (35 %) and Black stays near-opaque as on the island. Pure.
pub fn tint(material: Material, backdrop: Backdrop, panel: bool) -> (u32, f32) {
    let (hex, pill, big) = match (backdrop, material) {
        (Backdrop::Tint, m) => crate::scene::glass_tint(m, false),
        (Backdrop::Acrylic, Material::Dark) => (0x0B0B14, ACRYLIC_DARK, ACRYLIC_DARK),
        (Backdrop::Acrylic, Material::Black) => crate::scene::glass_tint(Material::Black, true),
    };
    (hex, if panel { big } else { pill })
}

fn color_of(hex: u32, a: f32) -> Color {
    Color { A: (a * 255.0).round() as u8, R: (hex >> 16) as u8, G: (hex >> 8) as u8, B: hex as u8 }
}

fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}

/// A size in DIP as whole physical pixels at `scale`: what the window's client area is.
pub fn px_size(w: f32, h: f32, scale: f32) -> (i32, i32) {
    (((w * scale).round() as i32).max(1), ((h * scale).round() as i32).max(1))
}

/// The work area (the monitor without the taskbar) of the monitor nearest to `mon`, physical px.
pub fn work_area(mon: RECT) -> RECT {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    // SAFETY: `mon` and `info` are valid for the calls.
    unsafe {
        let m = MonitorFromRect(&mon, MONITOR_DEFAULTTONEAREST);
        if GetMonitorInfoW(m, &mut info).as_bool() { info.rcWork } else { mon }
    }
}

/// Mouse input the card window got, positions in DIP from its top-left corner.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mouse {
    Move,
    /// Left button pressed (the window holds the mouse until it is released).
    Down,
    Up,
    /// Wheel notches, positive = away from the user.
    Wheel(f32),
    /// The pointer left the window.
    Leave,
    /// The mouse was taken from the window mid-press (another window grabbed it): the press is over.
    Cancel,
}

// ---- the window ----------------------------------------------------------------------------------

const CLASS: PCWSTR = w!("MokuTaskCard");
const WM_MOUSELEAVE: u32 = 0x02A3;

/// A window that is destroyed with it.
struct Hwnd(HWND);

impl Drop for Hwnd {
    fn drop(&mut self) {
        // SAFETY: the window was created by this thread; destroying a destroyed window only fails.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

pub struct CardWindow {
    // Dropped in this order: what draws, then the composition target, then the window.
    gfx: Gfx,
    /// The caret of the focused text field, above everything.
    caret: Option<SpriteVisual>,
    /// The picture on the content sprite and its size in pixels: drawn into again while the size holds.
    picture: Option<(CompositionDrawingSurface, (u32, u32))>,
    content: SpriteVisual,
    tint: SpriteVisual,
    root: ContainerVisual,
    target: Option<DesktopWindowTarget>,
    c: Compositor,
    hwnd: Hwnd,
    scale: f32,
    material: Material,
    backdrop: Backdrop,
    panel: bool,
    /// The caret blinks (Windows' animation effects are on and the caret blink time is not 0).
    blink: bool,
    laid: Laid,
}

impl CardWindow {
    /// A hidden card window owned by `owner` (the island's main window), drawing at `scale` (physical
    /// px per DIP). `c` is the island's compositor (`Island::compositor`) and `gfx` a shared handle of
    /// its `Gfx` (`Gfx::share`). Nothing is visible until [`present`](Self::present) and
    /// [`show`](Self::show).
    pub fn create(owner: HWND, scale: f32, material: Material, c: Compositor, gfx: Gfx) -> Result<CardWindow> {
        let hwnd = Hwnd(create_hwnd(owner, scale)?);
        // SAFETY: our window; the string outlives the call.
        let _ = unsafe { SetWindowTextW(hwnd.0, &HSTRING::from(tr("Tugas Moku", "Moku tasks"))) };
        // SAFETY: the window is ours; every attribute value outlives its call.
        unsafe {
            let on = BOOL(1);
            let _ = DwmSetWindowAttribute(hwnd.0, DWMWA_USE_IMMERSIVE_DARK_MODE, &on as *const _ as _, 4);
            let round = DWMWCP_ROUND;
            let _ = DwmSetWindowAttribute(hwnd.0, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as _, 4);
            // The glass reaches under the whole client area, where the content is drawn.
            let all = MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 };
            let _ = DwmExtendFrameIntoClientArea(hwnd.0, &all);
        }
        let backdrop = apply_backdrop(hwnd.0, backdrop_now());

        // SAFETY: `hwnd` belongs to this thread, which is the one the island's compositor runs on.
        let target = unsafe { c.cast::<ICompositorDesktopInterop>()?.CreateDesktopWindowTarget(hwnd.0, true)? };
        let root = c.CreateContainerVisual()?;
        root.SetScale(Vector3 { X: scale, Y: scale, Z: 1.0 })?;
        target.SetRoot(&root)?;
        let tint = c.CreateSpriteVisual()?;
        let content = c.CreateSpriteVisual()?;
        root.Children()?.InsertAtTop(&tint)?;
        root.Children()?.InsertAtTop(&content)?;
        let me = CardWindow { gfx, caret: None, picture: None, content, tint, root, target: Some(target), c, hwnd, scale, material, backdrop, panel: false, blink: true, laid: Laid::default() };
        me.apply_tint()?;
        Ok(me)
    }

    pub fn hwnd(&self) -> HWND {
        self.hwnd.0
    }

    pub fn backdrop(&self) -> Backdrop {
        self.backdrop
    }

    /// Size of `node` offered `max_w` DIP, measured with the card's own fonts.
    pub fn measure(&self, node: &Node, max_w: f32) -> (f32, f32) {
        layout::measure(node, &self.gfx as &dyn Measure, max_w)
    }

    /// Lay `node` out into `w` × `h` DIP (snapped to whole pixels) and draw it. The window's client
    /// area should be [`px_size`] of the same size: the content is drawn 1:1, so text stays crisp.
    pub fn present(&mut self, node: &Node, w: f32, h: f32) -> Result<()> {
        let s = self.scale;
        let (pw, ph) = px_size(w, h, s);
        let (w, h) = (pw as f32 / s, ph as f32 / s);
        let mut laid = Laid::default();
        layout::place(node, Rect::new(0.0, 0.0, w, h), &self.gfx, &mut laid, 1.0);
        let gfx = &self.gfx;
        let paint = |ctx: &crate::scene::gfx::Ctx| {
            gfx.paint(ctx, &laid.ops)?;
            // Keyed nodes have ops of their own; here they are part of the picture.
            for k in &laid.keyed {
                gfx.paint(ctx, &k.ops)?;
            }
            Ok(())
        };
        // The same size as the last picture: draw into its surface again (the clock redraws every second);
        // another size or scale: a new surface and brush.
        let px = Gfx::surface_px(w, h, s);
        match &self.picture {
            Some((surface, at)) if *at == px => gfx.draw_into(surface, s, paint)?,
            _ => {
                let surface = gfx.surface(w, h, s, paint)?;
                let brush = self.c.CreateSurfaceBrushWithSurface(&surface)?;
                brush.SetStretch(CompositionStretch::Fill)?;
                self.content.SetBrush(&brush)?;
                self.picture = Some((surface, px));
            }
        }
        self.content.SetSize(v2(w, h))?;
        self.tint.SetSize(v2(w, h))?;
        self.root.SetSize(v2(w, h))?;
        let caret = laid.live.iter().find_map(|l| if let Live::Caret { r, color } = l { Some((*r, *color)) } else { None });
        self.laid = laid;
        gfx.clear_measure_cache();
        self.set_caret(caret)
    }

    /// Put the caret of the focused text field where it is (or take it away): a sprite snapped to whole
    /// pixels, blinking on the compositor like the island's (`scene`), so no timer or redraw is needed.
    fn set_caret(&mut self, caret: Option<(Rect, Rgba)>) -> Result<()> {
        if let Some(old) = self.caret.take() {
            self.root.Children()?.Remove(&old)?;
        }
        let Some((r, col)) = caret else { return Ok(()) };
        let s = self.scale;
        let v = self.c.CreateSpriteVisual()?;
        let c = Color { A: (col.a * 255.0) as u8, R: (col.r * 255.0) as u8, G: (col.g * 255.0) as u8, B: (col.b * 255.0) as u8 };
        v.SetBrush(&self.c.CreateColorBrushWithColor(c)?)?;
        v.SetSize(v2((r.w * s).round().max(1.0) / s, (r.h * s).round() / s))?;
        v.SetOffset(Vector3 { X: (r.x * s).round() / s, Y: (r.y * s).round() / s, Z: 0.0 })?;
        // SAFETY: plain Win32 getter.
        let blink = unsafe { GetCaretBlinkTime() };
        if self.blink && blink != 0 && blink != u32::MAX {
            let half = blink.clamp(200, 1200) as f32;
            let a = self.c.CreateScalarKeyFrameAnimation()?;
            let lin = self.c.CreateLinearEasingFunction()?;
            // On for half the time, off for half (about 10 ms edges); solid when the caret is made, so
            // a caret that was just moved or typed after never starts dark.
            for (t, o) in [(0.0, 1.0), (0.49, 1.0), (0.5, 0.0), (0.99, 0.0), (1.0, 1.0)] {
                a.InsertKeyFrameWithEasingFunction(t, o, &lin)?;
            }
            a.SetDuration(windows::Foundation::TimeSpan { Duration: (2.0 * half * 10_000.0) as i64 })?;
            a.SetIterationBehavior(AnimationIterationBehavior::Forever)?;
            v.StartAnimation(h!("Opacity"), &a)?;
        }
        self.root.Children()?.InsertAtTop(&v)?;
        self.caret = Some(v);
        Ok(())
    }

    /// Where the caret is (DIP from the card's top-left): the IME's candidate window goes there.
    pub fn caret_rect(&self) -> Option<Rect> {
        self.laid.live.iter().find_map(|l| if let Live::Caret { r, .. } = l { Some(*r) } else { None })
    }

    /// The caret blinks only while Windows' animation effects are on (`false`: a steady caret).
    pub fn set_blink(&mut self, on: bool) {
        self.blink = on;
    }

    /// What the card has to press: every hit region of the last picture, in DIP.
    pub fn hits(&self) -> &[Hit] {
        &self.laid.hits
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Forget the text formats and measurements of the views that were on screen (the card shrank).
    pub fn forget_text(&self) {
        self.gfx.clear_text_caches();
    }

    /// The action id of the widget under a point (DIP from the card's top-left), if any.
    pub fn hit(&self, x: f32, y: f32) -> Option<String> {
        hit_in(&self.laid, x, y)
    }

    /// Put the window at `rect_px` (physical px, virtual desktop) and show it without activating it.
    pub fn show(&mut self, rect_px: RECT) {
        // SAFETY: our window.
        unsafe {
            let _ = SetWindowPos(self.hwnd.0, Some(HWND_TOPMOST), rect_px.left, rect_px.top, rect_px.right - rect_px.left, rect_px.bottom - rect_px.top, SWP_NOACTIVATE);
            let _ = ShowWindow(self.hwnd.0, SW_SHOWNOACTIVATE);
        }
    }

    /// The window's rectangle on the virtual desktop, physical px.
    pub fn rect(&self) -> RECT {
        let mut r = RECT::default();
        // SAFETY: our window.
        unsafe {
            let _ = GetWindowRect(self.hwnd.0, &mut r);
        }
        r
    }

    /// Move the window (not its size) to `(x, y)`: a card being dragged.
    pub fn move_to(&mut self, x: i32, y: i32) {
        // SAFETY: our window.
        unsafe {
            let _ = SetWindowPos(self.hwnd.0, None, x, y, 0, 0, SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER);
        }
    }

    pub fn hide(&mut self) {
        // SAFETY: our window.
        unsafe {
            let _ = ShowWindow(self.hwnd.0, SW_HIDE);
        }
    }

    /// The island moved to a monitor with another DPI (or `island.scale` changed): draw at `scale` from
    /// now on. The picture on screen is still the old one until [`present`](Self::present) draws again
    /// and [`show`](Self::show) gives the window its new pixel size.
    pub fn set_scale(&mut self, scale: f32) {
        if (scale - self.scale).abs() < 0.001 {
            return;
        }
        self.scale = scale;
        let _ = self.root.SetScale(Vector3 { X: scale, Y: scale, Z: 1.0 });
        // SAFETY: our window; the wndproc reads the scale back from here.
        unsafe {
            SetWindowLongPtrW(self.hwnd.0, GWLP_USERDATA, scale.to_bits() as isize);
        }
    }

    /// The compact card (default) or the expanded one: the tint is a little stronger over the bigger area.
    pub fn set_panel(&mut self, panel: bool) {
        if self.panel != panel {
            self.panel = panel;
            let _ = self.apply_tint();
        }
    }

    /// Windows changed "Transparency effects" or the composition (`WM_SETTINGCHANGE`,
    /// `WM_DWMCOMPOSITIONCHANGED` on the main window): take the backdrop that fits now.
    pub fn refresh_backdrop(&mut self) {
        let now = apply_backdrop(self.hwnd.0, backdrop_now());
        if now != self.backdrop {
            self.backdrop = now;
            let _ = self.apply_tint();
        }
    }

    fn apply_tint(&self) -> Result<()> {
        let (hex, a) = tint(self.material, self.backdrop, self.panel);
        self.tint.SetBrush(&self.c.CreateColorBrushWithColor(color_of(hex, a))?)
    }
}

impl Drop for CardWindow {
    fn drop(&mut self) {
        // The window goes before the compositor that draws into it is released.
        self.hide();
        self.target = None;
        let _ = self.root.Children().and_then(|c| c.RemoveAll());
        // The picture was made by the island's graphics device: let go of it. The device gives its
        // memory back later, not on every hide (`show.rs`: once the card stayed hidden for a while).
        let _ = self.content.SetBrush(None::<&CompositionBrush>);
        self.picture = None;
    }
}

/// Give the window the `wanted` backdrop; returns what it has (the tint when DWM refuses the acrylic).
fn apply_backdrop(hwnd: HWND, wanted: Backdrop) -> Backdrop {
    if wanted == Backdrop::Acrylic {
        if set_backdrop(hwnd, Backdrop::Acrylic) {
            return Backdrop::Acrylic;
        }
        log_warn!("tasks: the system backdrop was refused, the card uses its tint");
    }
    set_backdrop(hwnd, Backdrop::Tint);
    Backdrop::Tint
}

/// Set or remove the system backdrop; false when DWM refuses.
fn set_backdrop(hwnd: HWND, backdrop: Backdrop) -> bool {
    let kind = if backdrop == Backdrop::Acrylic { DWMSBT_TRANSIENTWINDOW } else { DWMSBT_NONE };
    // SAFETY: our window; the value is a DWM_SYSTEMBACKDROP_TYPE (4 bytes).
    unsafe { DwmSetWindowAttribute(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, &kind as *const _ as _, 4).is_ok() }
}

fn hit_in(laid: &Laid, x: f32, y: f32) -> Option<String> {
    laid.hit_at(x, y).map(|h| h.action.clone())
}

fn create_hwnd(owner: HWND, scale: f32) -> Result<HWND> {
    // SAFETY: plain window creation on the UI thread; the class is registered once (again: harmless).
    unsafe {
        let inst = GetModuleHandleW(None)?;
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: inst.into(), lpszClassName: CLASS, hCursor: LoadCursorW(None, IDC_ARROW)?, ..Default::default() };
        RegisterClassW(&wc);
        let ex = WS_EX_TOOLWINDOW | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP;
        let hwnd = CreateWindowExW(ex, CLASS, w!("Moku Tugas"), WS_POPUP, 0, 0, 1, 1, Some(owner), None, Some(inst.into()), None)?;
        // The wndproc turns pixels into DIP with this (an f32 in the window's user data).
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, scale.to_bits() as isize);
        Ok(hwnd)
    }
}

fn lparam_xy(lp: LPARAM) -> (i32, i32) {
    ((lp.0 & 0xffff) as i16 as i32, ((lp.0 >> 16) & 0xffff) as i16 as i32)
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: a window procedure on the UI thread; every call below is on `hwnd`.
    unsafe {
        let scale = f32::from_bits(GetWindowLongPtrW(hwnd, GWLP_USERDATA) as u32).max(0.01);
        let send = |m: Mouse, px: (i32, i32)| {
            let (x, y) = (px.0 as f32 / scale, px.1 as f32 / scale);
            // Deferred, not dropped, while the app is busy (a click during a modal loop).
            with_app_or_defer(move |a| super::on_card_mouse(a, m, x, y));
        };
        // While the text field has the keyboard (the window is activatable then): keys, IME, `WM_ACTIVATE`.
        if let Some(r) = crate::shell::keyboard::on_message(hwnd, msg, wp, lp) {
            return r;
        }
        match msg {
            // A click never takes the foreground; only the text field does (`keyboard`, above).
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_CAPTURECHANGED => {
                send(Mouse::Cancel, (0, 0));
                LRESULT(0)
            }
            WM_ERASEBKGND => LRESULT(1),
            WM_MOUSEMOVE => {
                // Windows reports the pointer leaving only for a pointer that is over the window: tracking
                // one that is not (a move that was posted, not made) would end the visit at once.
                let (mut p, mut r) = (POINT::default(), RECT::default());
                if GetCursorPos(&mut p).is_ok() && GetWindowRect(hwnd, &mut r).is_ok() && p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom {
                    let mut tme = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: hwnd, dwHoverTime: 0 };
                    let _ = TrackMouseEvent(&mut tme);
                }
                send(Mouse::Move, lparam_xy(lp));
                LRESULT(0)
            }
            WM_MOUSELEAVE => {
                send(Mouse::Leave, (0, 0));
                LRESULT(0)
            }
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => {
                let _ = SetCapture(hwnd);
                send(Mouse::Down, lparam_xy(lp));
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                send(Mouse::Up, lparam_xy(lp));
                let _ = ReleaseCapture();
                LRESULT(0)
            }
            WM_MOUSEWHEEL => {
                let notches = ((wp.0 >> 16) & 0xffff) as i16 as f32 / 120.0;
                // Wheel coordinates are screen coordinates.
                let (sx, sy) = lparam_xy(lp);
                let mut p = POINT { x: sx, y: sy };
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut p);
                send(Mouse::Wheel(notches), (p.x, p.y));
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

// ---- debug: the pointer, as messages (MOKU_DEBUG=1) ------------------------------------------------

/// Post a pointer message to the card's own window, at `(x, y)` physical px from its top-left corner:
/// what `mokuctl debug click tasks.debug_mouse:<move|down|up|click|leave|wheel|wheeldown>:<x>:<y>` does, so the whole
/// pointer path (hover, click, drag) can be exercised without the real pointer (nothing of it is touched).
pub(crate) fn post_mouse(card: &CardWindow, kind: &str, x: i32, y: i32) {
    let at = LPARAM(((y as isize) << 16) | (x as isize & 0xffff));
    let hwnd = Some(card.hwnd.0);
    // SAFETY: our window.
    unsafe {
        match kind {
            "move" => drop(PostMessageW(hwnd, WM_MOUSEMOVE, WPARAM(0), at)),
            "down" => drop(PostMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(1), at)),
            "up" => drop(PostMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), at)),
            "click" => {
                drop(PostMessageW(hwnd, WM_MOUSEMOVE, WPARAM(0), at));
                drop(PostMessageW(hwnd, WM_LBUTTONDOWN, WPARAM(1), at));
                drop(PostMessageW(hwnd, WM_LBUTTONUP, WPARAM(0), at));
            }
            "leave" => drop(PostMessageW(hwnd, WM_MOUSELEAVE, WPARAM(0), LPARAM(0))),
            "wheel" | "wheeldown" => {
                // One notch up (+120) or down (-120), at the window's position on the screen.
                let r = card.rect();
                let screen = (((r.top + y) as isize) << 16) | ((r.left + x) as isize & 0xffff);
                let delta = if kind == "wheel" { 120i16 } else { -120i16 };
                drop(PostMessageW(hwnd, WM_MOUSEWHEEL, WPARAM((delta as u16 as usize) << 16), LPARAM(screen)));
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::glass_tint;
    use crate::ui::layout::tests::Fake;

    #[test]
    fn backdrop_needs_22621() {
        // (build, transparency on) → backdrop
        let table = [
            (19045, true, Backdrop::Tint),  // Windows 10 22H2
            (22000, true, Backdrop::Tint),  // Windows 11 21H2: no DWMWA_SYSTEMBACKDROP_TYPE
            (22620, true, Backdrop::Tint),  // one build short
            (22621, true, Backdrop::Acrylic), // Windows 11 22H2
            (26100, true, Backdrop::Acrylic), // 24H2 and later
            (22621, false, Backdrop::Tint), // "Transparency effects" off
            (26300, false, Backdrop::Tint),
            (0, true, Backdrop::Tint), // build unknown: no guessing
        ];
        for (build, on, want) in table {
            assert_eq!(backdrop_for(build, on), want, "build {build}, transparency {on}");
        }
    }

    #[test]
    fn tint_opacity_matches_island() {
        // The fallback is the island's glass without blur: the same numbers, pill and panel.
        for material in [Material::Dark, Material::Black] {
            let (hex, pill, panel) = glass_tint(material, false);
            assert_eq!(tint(material, Backdrop::Tint, false), (hex, pill));
            assert_eq!(tint(material, Backdrop::Tint, true), (hex, panel));
        }
        assert_eq!(tint(Material::Dark, Backdrop::Tint, false), (0x0B0B14, 0.72));
        assert_eq!(tint(Material::Dark, Backdrop::Tint, true), (0x0B0B14, 0.88));
        assert_eq!(tint(Material::Black, Backdrop::Tint, false), (0x000000, 0.90));
        assert_eq!(tint(Material::Black, Backdrop::Tint, true), (0x000000, 0.95));
        // Over acrylic: Dark is a light tint, Black stays near-opaque like the island's.
        assert_eq!(tint(Material::Dark, Backdrop::Acrylic, false), (0x0B0B14, ACRYLIC_DARK));
        assert_eq!(tint(Material::Dark, Backdrop::Acrylic, true), (0x0B0B14, ACRYLIC_DARK));
        assert_eq!(tint(Material::Black, Backdrop::Acrylic, false), (0x000000, 0.90));
        assert_eq!(tint(Material::Black, Backdrop::Acrylic, true), (0x000000, 0.95));
        // Over acrylic the tint never covers more than over no backdrop at all.
        for material in [Material::Dark, Material::Black] {
            assert!(tint(material, Backdrop::Acrylic, false).1 <= tint(material, Backdrop::Tint, false).1);
        }
    }

    #[test]
    fn the_card_ships_on_the_tint_and_the_override_is_debug_only() {
        use Backdrop::{Acrylic, Tint};
        // Shipping: the tint, whatever the system offers, until acrylic is switched on.
        assert!(!SYSTEM_ACRYLIC, "the spike found no blur: the tint is the look");
        for system in [Acrylic, Tint] {
            assert_eq!(chosen_backdrop(None, None, system, SYSTEM_ACRYLIC), Tint);
        }
        // Acrylic switched on: the system's choice (never acrylic where Windows does not offer it).
        assert_eq!(chosen_backdrop(None, None, Acrylic, true), Acrylic);
        assert_eq!(chosen_backdrop(None, None, Tint, true), Tint);
        // MOKU_DEBUG=1 + MOKU_TASKS_BACKDROP: tint forces the fallback look, acrylic asks for the system's.
        assert_eq!(chosen_backdrop(Some("1"), Some("tint"), Acrylic, true), Tint);
        assert_eq!(chosen_backdrop(Some("1"), Some("TINT"), Acrylic, true), Tint);
        assert_eq!(chosen_backdrop(Some("1"), Some("acrylic"), Acrylic, false), Acrylic);
        assert_eq!(chosen_backdrop(Some("1"), Some("acrylic"), Tint, false), Tint, "never acrylic where the system has none");
        // Without MOKU_DEBUG=1 the variable is not read at all; other values change nothing.
        assert_eq!(chosen_backdrop(None, Some("tint"), Acrylic, true), Acrylic);
        assert_eq!(chosen_backdrop(Some("0"), Some("acrylic"), Acrylic, false), Tint);
        assert_eq!(chosen_backdrop(Some("1"), Some("mica"), Acrylic, true), Acrylic);
        assert_eq!(chosen_backdrop(Some("1"), None, Acrylic, true), Acrylic);
    }

    #[test]
    fn a_point_finds_the_action_of_the_button_under_it() {
        use crate::ui::{caption, col, color, icon, icons, progress, row, stack, text};
        let pause = stack([icon(icons::PAUSE).font_size(11.0)]).size(28.0, 28.0).bg(color::BLUE).capsule().action("tasks.pause");
        let titles = col([text("Desain logo").semibold(), caption("Kopi Senja")]).gap(1.0).grow(1.0);
        let node = col([row([pause, titles, text("1:24:10").font_size(17.0).semibold()]).gap(10.0).fill_w(), progress(0.7)]).gap(8.0).pad4(14.0, 12.0, 14.0, 12.0).w(290.0);
        let ((w, h), laid) = layout::layout(&node, &Fake, 0.0, 0.0, 290.0);
        assert_eq!(w, 290.0, "the card is as wide as asked");
        assert!(h > 40.0 && h < 120.0, "a compact card: {h}");
        let button = laid.hits.first().expect("a button").rect;
        assert_eq!(hit_in(&laid, button.cx(), button.cy()).as_deref(), Some("tasks.pause"));
        assert_eq!(hit_in(&laid, button.x + 1.0, button.y + 1.0).as_deref(), Some("tasks.pause"));
        // Outside it (the corner of the card, the clock) there is nothing to press.
        assert_eq!(hit_in(&laid, 1.0, 1.0), None);
        assert_eq!(hit_in(&laid, 290.0 - 2.0, button.cy()), None);
        assert_eq!(hit_in(&laid, -5.0, -5.0), None);
    }

    #[test]
    fn the_client_area_is_whole_pixels() {
        assert_eq!(px_size(290.0, 64.0, 1.0), (290, 64));
        assert_eq!(px_size(290.0, 64.0, 1.5), (435, 96));
        assert_eq!(px_size(290.0, 63.3, 1.25), (363, 79));
        assert_eq!(px_size(0.0, 0.0, 2.0), (1, 1), "never an empty window");
    }
}
