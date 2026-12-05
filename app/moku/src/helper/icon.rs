//! Shell icons for the helper process: `IShellItemImageFactory` pulls in the shell's heavy
//! libraries (windows.storage, thumbnail handlers, the image factory), so this only ever runs
//! in the short-lived helper, never in the island.

use std::ffi::c_void;

use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{IShellItem, IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY};
use windows::core::{HSTRING, Interface};

use super::pack::{ICON_PX, Icon, downscale};

/// A COM apartment for the current thread (released when dropped).
pub struct Com(bool);

impl Com {
    pub fn init() -> Com {
        Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

/// The icon the shell shows for `parsing_name` (a file path, a `.lnk`, `shell:AppsFolder\<AUMID>`),
/// `px` pixels square. Icon only, no thumbnail. Blocking; needs COM on the thread ([`Com`]).
///
/// At [`ICON_PX`] or less (the launcher) the shell's bitmap is just shrunk to fit. Above it (the
/// dock, 128) the bitmap is made into a clean square tile: see [`fit_icon`].
pub fn shell_icon(parsing_name: &str, px: u32) -> Option<Icon> {
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(parsing_name), None).ok()?;
        let f: IShellItemImageFactory = item.cast().ok()?;
        let hbmp = f.GetImage(SIZE { cx: px as i32, cy: px as i32 }, SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK).ok()?;
        let icon = bitmap_to_icon(hbmp, px);
        let _ = DeleteObject(hbmp.into());
        icon
    }
}

unsafe fn bitmap_to_icon(hbmp: HBITMAP, px: u32) -> Option<Icon> {
    unsafe {
        let mut bm = BITMAP::default();
        if GetObjectW(hbmp.into(), size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut c_void)) == 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
        if w <= 0 || h <= 0 || w > 512 || h > 512 {
            return None;
        }
        let mut bi = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default() },
            ..Default::default()
        };
        let mut raw = vec![0u8; (w * h * 4) as usize];
        let dc = GetDC(None);
        let got = GetDIBits(dc, hbmp, 0, h as u32, Some(raw.as_mut_ptr() as *mut c_void), &mut bi, DIB_RGB_COLORS);
        ReleaseDC(None, dc);
        if got != h {
            return None;
        }
        if px > ICON_PX {
            // The factory hands back straight alpha at these sizes.
            return fit_icon(&premultiply_straight(raw), w as u32, h as u32, px);
        }
        let raw = premultiply(raw);
        let (tw, th, bgra) = downscale(&raw, w as u32, h as u32, px, px);
        Some(Icon { w: tw as u16, h: th as u16, bgra })
    }
}

/// Shell bitmaps are usually premultiplied; a pixel brighter than its alpha means straight alpha,
/// and no alpha at all means an opaque (old-style) icon.
pub fn premultiply(mut px: Vec<u8>) -> Vec<u8> {
    if px.chunks_exact(4).all(|p| p[3] == 0) {
        px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        return px;
    }
    let straight = px.chunks_exact(4).any(|p| p[0] > p[3] || p[1] > p[3] || p[2] > p[3]);
    if straight {
        for p in px.chunks_exact_mut(4) {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = ((*c as u32 * a + 127) / 255) as u8;
            }
        }
    }
    px
}

/// Straight-alpha BGRA to the premultiplied BGRA the packs hold. Always multiplies (the 128 px
/// bitmaps are known to be straight, and [`premultiply`]'s guess misses dark icons); a bitmap with
/// no alpha at all is opaque.
pub fn premultiply_straight(mut px: Vec<u8>) -> Vec<u8> {
    if px.chunks_exact(4).all(|p| p[3] == 0) {
        px.chunks_exact_mut(4).for_each(|p| p[3] = 255);
        return px;
    }
    for p in px.chunks_exact_mut(4) {
        let a = p[3] as u32;
        for c in &mut p[..3] {
            *c = ((*c as u32 * a + 127) / 255) as u8;
        }
    }
    px
}

/// A pixel with more alpha than this is part of the picture; fainter ones are the shell's
/// anti-aliasing and shadow fuzz, which must not stop the centring.
const CONTENT_ALPHA: u8 = 16;

type Rect = (u32, u32, u32, u32);

/// Where the picture is: the box round every pixel with alpha over [`CONTENT_ALPHA`], ignoring
/// `inset` pixels at each edge. `(x0, y0, x1, y1)`, the end exclusive.
fn content_rect(px: &[u8], w: u32, h: u32, inset: u32) -> Option<Rect> {
    if w <= 2 * inset || h <= 2 * inset {
        return None;
    }
    let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
    for y in inset..h - inset {
        for x in inset..w - inset {
            if px[((y * w + x) * 4 + 3) as usize] > CONTENT_ALPHA {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    (x1 > 0).then_some((x0, y0, x1, y1))
}

/// Does the bitmap have a one pixel frame on all four edges? (Nine tenths of an edge is enough:
/// rounded corners.)
fn has_frame(px: &[u8], w: u32, h: u32) -> bool {
    if w < 3 || h < 3 {
        return false;
    }
    let solid = |x: u32, y: u32| px[((y * w + x) * 4 + 3) as usize] > CONTENT_ALPHA;
    let edge = |n: u32, count: u32| count * 10 >= n * 9;
    edge(w, (0..w).filter(|&x| solid(x, 0)).count() as u32)
        && edge(w, (0..w).filter(|&x| solid(x, h - 1)).count() as u32)
        && edge(h, (0..h).filter(|&y| solid(0, y)).count() as u32)
        && edge(h, (0..h).filter(|&y| solid(w - 1, y)).count() as u32)
}

/// The shell's answer for an app that only has a small icon: a glyph of 36 px or so in a *framed*
/// tile of the size asked for, and no flag makes it ask the app for more. This is the glyph's box
/// when the bitmap is such a tile: a frame on all four edges and, inside it, a picture that is at
/// most half the tile wide and half as tall.
fn framed_glyph(px: &[u8], w: u32, h: u32) -> Option<Rect> {
    if !has_frame(px, w, h) {
        return None;
    }
    let r = content_rect(px, w, h, 1)?;
    ((r.2 - r.0) * 2 <= w && (r.3 - r.1) * 2 <= h).then_some(r)
}

/// Scale `src` (premultiplied BGRA, `w` by `h`) to `tw` by `th`: a box filter when shrinking
/// ([`downscale`]), bilinear otherwise.
fn resize(src: &[u8], w: u32, h: u32, tw: u32, th: u32) -> Vec<u8> {
    if (tw, th) == (w, h) {
        return src.to_vec();
    }
    if tw < w && th < h {
        return downscale(src, w, h, tw, th).2;
    }
    let mut out = vec![0u8; (tw * th * 4) as usize];
    let (sx, sy) = (w as f32 / tw as f32, h as f32 / th as f32);
    for ty in 0..th {
        let fy = ((ty as f32 + 0.5) * sy - 0.5).clamp(0.0, (h - 1) as f32);
        let (y0, wy) = (fy as u32, fy.fract());
        let y1 = (y0 + 1).min(h - 1);
        for tx in 0..tw {
            let fx = ((tx as f32 + 0.5) * sx - 0.5).clamp(0.0, (w - 1) as f32);
            let (x0, wx) = (fx as u32, fx.fract());
            let x1 = (x0 + 1).min(w - 1);
            let at = |x: u32, y: u32, c: usize| src[((y * w + x) * 4) as usize + c] as f32;
            for c in 0..4 {
                let top = at(x0, y0, c) + (at(x1, y0, c) - at(x0, y0, c)) * wx;
                let bottom = at(x0, y1, c) + (at(x1, y1, c) - at(x0, y1, c)) * wx;
                out[((ty * tw + tx) * 4) as usize + c] = (top + (bottom - top) * wy + 0.5) as u8;
            }
        }
    }
    out
}

/// Make the shell's bitmap (premultiplied BGRA, `w` by `h`) the `size` by `size` tile the dock
/// draws, with the picture in the middle:
/// * a small glyph in a framed tile ([`framed_glyph`]) is cropped out of its frame and enlarged
///   until it is as wide (or as tall) as the tile;
/// * anything else keeps its size, shrunk only if it is bigger than the tile (the shell may hand
///   back more than it was asked for), and is centred by the box round its visible pixels. A
///   portrait glyph (UWP glyphs can be 96 by 128) stays portrait; nothing is stretched.
///
/// `None` when there is nothing to see or the buffer is not `w * h * 4` bytes.
pub fn fit_icon(px: &[u8], w: u32, h: u32, size: u32) -> Option<Icon> {
    if w == 0 || h == 0 || size == 0 || size > u16::MAX as u32 || px.len() != w as usize * h as usize * 4 {
        return None;
    }
    let (r, enlarge) = match framed_glyph(px, w, h) {
        Some(r) => (r, true),
        None => (content_rect(px, w, h, 0)?, false),
    };
    let (cw, ch) = (r.2 - r.0, r.3 - r.1);
    let mut crop = Vec::with_capacity((cw * ch * 4) as usize);
    for y in r.1..r.3 {
        crop.extend_from_slice(&px[((y * w + r.0) * 4) as usize..((y * w + r.2) * 4) as usize]);
    }
    let fit = size as f32 / cw.max(ch) as f32;
    let scale = if enlarge { fit } else { fit.min(1.0) };
    let (tw, th) = (((cw as f32 * scale).round() as u32).clamp(1, size), ((ch as f32 * scale).round() as u32).clamp(1, size));
    let scaled = resize(&crop, cw, ch, tw, th);
    let mut bgra = vec![0u8; (size * size * 4) as usize];
    let (ox, oy) = ((size - tw) / 2, (size - th) / 2);
    for y in 0..th {
        let from = (y * tw * 4) as usize;
        let to = (((oy + y) * size + ox) * 4) as usize;
        bgra[to..to + (tw * 4) as usize].copy_from_slice(&scaled[from..from + (tw * 4) as usize]);
    }
    Some(Icon { w: size as u16, h: size as u16, bgra })
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: [u8; 4] = [0, 0, 255, 255];
    const GREY: [u8; 4] = [128, 128, 128, 255];

    fn canvas(w: u32, h: u32) -> Vec<u8> {
        vec![0; (w * h * 4) as usize]
    }

    /// Fill `rect` = (x0, y0, x1, y1), the end exclusive.
    fn put(px: &mut [u8], w: u32, rect: (u32, u32, u32, u32), c: [u8; 4]) {
        for y in rect.1..rect.3 {
            for x in rect.0..rect.2 {
                px[((y * w + x) * 4) as usize..][..4].copy_from_slice(&c);
            }
        }
    }

    /// A 1 px border round the whole bitmap.
    fn frame(px: &mut [u8], w: u32, h: u32, c: [u8; 4]) {
        put(px, w, (0, 0, w, 1), c);
        put(px, w, (0, h - 1, w, h), c);
        put(px, w, (0, 0, 1, h), c);
        put(px, w, (w - 1, 0, w, h), c);
    }

    fn at(icon: &Icon, x: u32, y: u32) -> [u8; 4] {
        let o = ((y * icon.w as u32 + x) * 4) as usize;
        [icon.bgra[o], icon.bgra[o + 1], icon.bgra[o + 2], icon.bgra[o + 3]]
    }

    /// Where the icon has anything you can see (alpha over 16): (x0, y0, x1, y1), the end exclusive.
    fn extent(icon: &Icon) -> Option<(u32, u32, u32, u32)> {
        let (mut x0, mut y0, mut x1, mut y1) = (u32::MAX, u32::MAX, 0, 0);
        for y in 0..icon.h as u32 {
            for x in 0..icon.w as u32 {
                if at(icon, x, y)[3] > 16 {
                    (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
                }
            }
        }
        (x1 > 0).then_some((x0, y0, x1, y1))
    }

    #[test]
    fn straight_alpha_is_premultiplied_premultiplied_is_kept_alpha_less_is_opaque() {
        assert_eq!(premultiply(vec![200, 100, 50, 128]), vec![100, 50, 25, 128]);
        assert_eq!(premultiply(vec![100, 50, 25, 128]), vec![100, 50, 25, 128]);
        assert_eq!(premultiply(vec![1, 2, 3, 0]), vec![1, 2, 3, 255]);
    }

    #[test]
    fn the_sized_path_always_premultiplies_straight_alpha() {
        assert_eq!(premultiply_straight(vec![200, 100, 50, 128]), vec![100, 50, 25, 128]);
        // A dark pixel, which `premultiply` cannot tell from a premultiplied one, is multiplied too.
        assert_eq!(premultiply_straight(vec![30, 30, 30, 128, 255, 255, 255, 255, 9, 9, 9, 0]), vec![15, 15, 15, 128, 255, 255, 255, 255, 0, 0, 0, 0]);
        // No alpha anywhere: an opaque icon, colours kept.
        assert_eq!(premultiply_straight(vec![1, 2, 3, 0, 4, 5, 6, 0]), vec![1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(premultiply_straight(vec![]).is_empty());
    }

    #[test]
    fn a_portrait_glyph_is_centred_and_not_stretched() {
        // UWP glyphs can be 96 x 128 of content, here pushed against the left edge of the tile.
        let mut src = canvas(128, 128);
        put(&mut src, 128, (0, 0, 96, 128), RED);
        let icon = fit_icon(&src, 128, 128, 128).expect("an icon");
        assert_eq!((icon.w, icon.h, icon.bgra.len()), (128, 128, 128 * 128 * 4));
        assert_eq!(extent(&icon), Some((16, 0, 112, 128)), "still 96 wide and 128 tall, now in the middle");
        assert_eq!(at(&icon, 16, 50), RED, "moved, not resampled");
        assert_eq!(at(&icon, 15, 50)[3], 0);
        // Content smaller than the tile (and no frame) is centred at its own size, not enlarged.
        let mut small = canvas(128, 128);
        put(&mut small, 128, (10, 10, 70, 70), RED);
        let icon = fit_icon(&small, 128, 128, 128).expect("an icon");
        assert_eq!(extent(&icon), Some((34, 34, 94, 94)));
        // A bitmap that is not square still comes out as a square tile.
        let mut wide = canvas(128, 64);
        put(&mut wide, 128, (0, 0, 128, 64), RED);
        let icon = fit_icon(&wide, 128, 64, 128).expect("an icon");
        assert_eq!((icon.w, icon.h), (128, 128));
        assert_eq!(extent(&icon), Some((0, 32, 128, 96)));
    }

    #[test]
    fn a_small_glyph_in_a_framed_tile_is_cropped_and_enlarged() {
        // The shell's answer for an app that only has a small icon: a ~36 px glyph in a framed 128 tile.
        let mut src = canvas(128, 128);
        frame(&mut src, 128, 128, GREY);
        put(&mut src, 128, (30, 50, 66, 86), RED);
        let icon = fit_icon(&src, 128, 128, 128).expect("an icon");
        assert_eq!((icon.w, icon.h), (128, 128));
        assert_eq!(extent(&icon), Some((0, 0, 128, 128)), "the glyph now fills the tile");
        for (x, y) in [(0, 0), (127, 0), (0, 127), (127, 127), (64, 64), (0, 64)] {
            assert_eq!(at(&icon, x, y), RED, "({x}, {y}): no frame is left");
        }
        // A glyph that is not square keeps its shape: as wide as the tile, centred up and down.
        let mut src = canvas(128, 128);
        frame(&mut src, 128, 128, GREY);
        put(&mut src, 128, (30, 60, 66, 80), RED);
        let icon = fit_icon(&src, 128, 128, 128).expect("an icon");
        let (x0, y0, x1, y1) = extent(&icon).expect("content");
        assert_eq!((x0, x1), (0, 128));
        assert!((70..=72).contains(&(y1 - y0)), "20/36 of 128 is 71: {y0}..{y1}");
        assert!((y0 as i32 - (128 - y1) as i32).abs() <= 1, "centred: {y0}..{y1}");
        // The edge of "small": half the tile counts, a little more is a real icon with a border.
        for (side, framed) in [(64u32, true), (65, false), (80, false), (20, true)] {
            let mut src = canvas(128, 128);
            frame(&mut src, 128, 128, GREY);
            let o = (128 - side) / 2;
            put(&mut src, 128, (o, o, o + side, o + side), RED);
            let icon = fit_icon(&src, 128, 128, 128).expect("an icon");
            assert_eq!(at(&icon, 0, 0), if framed { RED } else { GREY }, "a {side} px glyph, framed = {framed}");
        }
        // Without a frame on all four edges it is just a small icon, kept as it is.
        let mut open = canvas(128, 128);
        frame(&mut open, 128, 128, GREY);
        put(&mut open, 128, (0, 0, 128, 1), [0, 0, 0, 0]);
        put(&mut open, 128, (30, 50, 66, 86), RED);
        let icon = fit_icon(&open, 128, 128, 128).expect("an icon");
        assert_eq!(at(&icon, 64, 64), RED, "the glyph is where it was, give or take the one row the missing edge frees");
        assert_eq!(extent(&icon), Some((0, 0, 128, 127)), "the side frame is still there: nothing was cropped or enlarged");
        assert_eq!(at(&icon, 0, 64), GREY);
    }

    #[test]
    fn a_full_size_icon_is_left_alone() {
        // Full bleed with a border, as some packaged apps have: nothing to crop, bit for bit the same.
        let mut src = canvas(128, 128);
        put(&mut src, 128, (0, 0, 128, 128), RED);
        frame(&mut src, 128, 128, GREY);
        let icon = fit_icon(&src, 128, 128, 128).expect("an icon");
        assert_eq!(icon.bgra, src);
        // Semi-transparent pixels survive untouched (they are already premultiplied).
        let mut soft = canvas(128, 128);
        put(&mut soft, 128, (8, 8, 120, 120), [10, 20, 30, 40]);
        let icon = fit_icon(&soft, 128, 128, 128).expect("an icon");
        assert_eq!(at(&icon, 64, 64), [10, 20, 30, 40]);
    }

    #[test]
    fn a_bigger_bitmap_is_shrunk_to_fit() {
        // The shell may hand back more than asked for (BIGGERSIZEOK).
        let mut big = canvas(256, 256);
        put(&mut big, 256, (0, 0, 256, 256), RED);
        let icon = fit_icon(&big, 256, 256, 128).expect("an icon");
        assert_eq!((icon.w, icon.h), (128, 128));
        assert!(icon.bgra.chunks_exact(4).all(|p| p == RED), "a flat colour stays flat");
        let mut tall = canvas(256, 192);
        put(&mut tall, 256, (0, 0, 256, 192), RED);
        let icon = fit_icon(&tall, 256, 192, 128).expect("an icon");
        assert_eq!((icon.w, icon.h), (128, 128));
        assert_eq!(extent(&icon), Some((0, 16, 128, 112)), "128 x 96 in the middle");
    }

    #[test]
    fn nothing_to_show_is_no_icon() {
        assert!(fit_icon(&canvas(128, 128), 128, 128, 128).is_none(), "fully transparent");
        assert!(fit_icon(&canvas(128, 128), 128, 128, 0).is_none());
        assert!(fit_icon(&[1, 2, 3], 128, 128, 128).is_none(), "a buffer of the wrong size");
        assert!(fit_icon(&[], 0, 0, 128).is_none());
        // Nearly invisible pixels do not count as content (they would stop the centring).
        let mut faint = canvas(128, 128);
        put(&mut faint, 128, (0, 0, 1, 1), [1, 1, 1, 3]);
        put(&mut faint, 128, (50, 50, 60, 60), RED);
        let icon = fit_icon(&faint, 128, 128, 128).expect("an icon");
        assert_eq!(extent(&icon), Some((59, 59, 69, 69)));
    }

    /// A real shell icon (reads only), in this test process, which is a helper in miniature.
    #[test]
    fn the_shell_gives_an_icon_for_a_system_file() {
        let _com = Com::init();
        let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let icon = shell_icon(&format!(r"{sys}\System32\notepad.exe"), ICON_PX).expect("an icon");
        assert!(icon.w > 0 && icon.w <= 48 && icon.bgra.len() == icon.w as usize * icon.h as usize * 4);
        assert!(icon.bgra.chunks_exact(4).any(|p| p[3] > 0), "not fully transparent");
    }

    /// The dock's size, from the real shell: explorer.exe has real 128 px art (the spike measured it).
    #[test]
    fn the_shell_gives_a_128_px_premultiplied_square_for_explorer() {
        let _com = Com::init();
        let sys = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into());
        let icon = shell_icon(&format!(r"{sys}\explorer.exe"), 128).expect("an icon");
        assert_eq!((icon.w, icon.h, icon.bgra.len()), (128, 128, 128 * 128 * 4));
        assert!(icon.bgra.chunks_exact(4).any(|p| p[3] > 0), "not fully transparent");
        assert!(icon.bgra.chunks_exact(4).all(|p| p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3]), "premultiplied: no colour is brighter than its alpha");
        let (x0, y0, x1, y1) = extent(&icon).expect("content");
        assert!(x1 - x0 >= 64 && y1 - y0 >= 64, "real art, not a small glyph: {x0}..{x1} x {y0}..{y1}");
        assert!(((x0 + x1) as i32 - 128).abs() <= 2, "centred: {x0}..{x1}");
    }
}
