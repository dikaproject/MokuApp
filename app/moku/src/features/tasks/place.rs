//! Where the task card goes: one of the four corners of the work area of the island's monitor (the
//! monitor without the taskbar), a margin in from both edges. Pure (physical pixels, the virtual
//! desktop's coordinates) and unit-tested; `show.rs` turns the result into a window position.

use moku_core::config::Corner;

use crate::shell::monitors::IRect;

impl IRect {
    /// Do the two rectangles share any pixel?
    fn intersects(&self, o: IRect) -> bool {
        self.l < o.r && o.l < self.r && self.t < o.b && o.t < self.b
    }
}

/// Where a card `size_px` (width, height) sits in `corner` of `work_area`, `margin` px from the edges.
///
/// A top corner never covers the island: when the card would overlap `island` (its resting rectangle,
/// empty when unknown) it drops below it. The card always stays inside the work area; one taller than
/// the work area starts at the top margin (and is cut at the bottom).
pub fn rect_for(corner: Corner, work_area: IRect, size_px: (i32, i32), island: IRect, margin: i32) -> IRect {
    let (w, h) = (size_px.0.max(1), size_px.1.max(1));
    let work = work_area;
    let left = matches!(corner, Corner::TopLeft | Corner::BottomLeft);
    let top = matches!(corner, Corner::TopLeft | Corner::TopRight);
    let x = if left { work.l + margin } else { work.r - margin - w };
    let mut y = if top { work.t + margin } else { work.b - margin - h };
    // A top corner leaves the island its room: below it when the two would overlap.
    if top && island.r > island.l && island.b > island.t && IRect::new(x, y, x + w, y + h).intersects(island) {
        y = island.b + margin;
    }
    // Inside the work area, always; too tall for it, it starts at the top and the bottom is cut.
    let x = x.min(work.r - margin - w).max(work.l + margin);
    let y = y.min(work.b - margin - h).max(work.t + margin);
    IRect::new(x, y, x + w, y + h)
}

/// The corner of `work_area` nearest to `center`: what a dragged card snaps to when it is let go.
/// The middle of the work area counts as the bottom right.
pub fn nearest_corner(work_area: IRect, center: (i32, i32)) -> Corner {
    // Doubled, so the middle needs no rounding.
    let left = 2 * center.0 < work_area.l + work_area.r;
    let top = 2 * center.1 < work_area.t + work_area.b;
    match (top, left) {
        (true, true) => Corner::TopLeft,
        (true, false) => Corner::TopRight,
        (false, true) => Corner::BottomLeft,
        (false, false) => Corner::BottomRight,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 1920 x 1080 monitor with a 48 px taskbar at the bottom.
    const WORK: IRect = IRect::new(0, 0, 1920, 1032);
    /// The island's resting pill at 100 %: 94 x 36, 8 from the top, centred.
    const PILL: IRect = IRect::new(913, 8, 1007, 44);
    const NO_ISLAND: IRect = IRect::new(0, 0, 0, 0);

    fn inside(r: IRect, work: IRect, margin: i32) -> bool {
        r.l >= work.l + margin && r.t >= work.t + margin && r.r <= work.r - margin && r.b <= work.b - margin
    }

    #[test]
    fn top_right_inside_work_area() {
        let r = rect_for(Corner::TopRight, WORK, (290, 64), PILL, 12);
        assert_eq!(r, IRect::new(1920 - 12 - 290, 12, 1920 - 12, 12 + 64));
        assert!(inside(r, WORK, 12));
        // The other corners: flush with the margins, the bottom ones above the taskbar.
        assert_eq!(rect_for(Corner::TopLeft, WORK, (290, 64), PILL, 12), IRect::new(12, 12, 302, 76));
        assert_eq!(rect_for(Corner::BottomLeft, WORK, (290, 64), PILL, 12), IRect::new(12, 1032 - 12 - 64, 302, 1032 - 12));
        assert_eq!(rect_for(Corner::BottomRight, WORK, (290, 64), PILL, 12), IRect::new(1618, 956, 1908, 1020));
        // A taller (expanded) card keeps its corner: the top ones stay put, the bottom ones grow upwards.
        assert_eq!(rect_for(Corner::TopRight, WORK, (290, 400), PILL, 12).t, 12);
        assert_eq!(rect_for(Corner::BottomRight, WORK, (290, 400), PILL, 12).b, 1020);
        // A monitor to the left of the primary one has negative coordinates.
        let left = IRect::new(-1280, 0, 0, 672);
        let r = rect_for(Corner::TopRight, left, (290, 64), NO_ISLAND, 12);
        assert_eq!(r, IRect::new(-302, 12, -12, 76));
    }

    #[test]
    fn top_corner_avoids_island() {
        // A narrow monitor: the island's pill reaches over both top corners' cards.
        let work = IRect::new(0, 0, 600, 800);
        let island = IRect::new(150, 8, 450, 44);
        let right = rect_for(Corner::TopRight, work, (290, 64), island, 12);
        assert_eq!((right.l, right.t), (298, island.b + 12), "dropped below the island, same column");
        let left = rect_for(Corner::TopLeft, work, (290, 64), island, 12);
        assert_eq!((left.l, left.t), (12, island.b + 12));
        // The bottom corners do not care about the island.
        assert_eq!(rect_for(Corner::BottomRight, work, (290, 64), island, 12).t, 800 - 12 - 64);
        // Room beside the island: the card stays at the top.
        assert_eq!(rect_for(Corner::TopRight, WORK, (290, 64), PILL, 12).t, 12);
        // An island that is not above the card (taller monitor edge, card below it) changes nothing.
        let far = IRect::new(150, 8, 450, 44);
        let r = rect_for(Corner::TopRight, IRect::new(0, 100, 600, 900), (290, 64), far, 12);
        assert_eq!(r.t, 112);
        // Unknown island (empty rectangle): nothing to avoid.
        assert_eq!(rect_for(Corner::TopRight, work, (290, 64), NO_ISLAND, 12).t, 12);
        // Dropped but too tall for the room left: it is pulled back inside the work area.
        let tall = rect_for(Corner::TopRight, IRect::new(0, 0, 600, 200), (290, 150), island, 12);
        assert!(tall.b <= 200 - 12, "{tall:?}");
    }

    #[test]
    fn per_monitor_dpi_sizes_stay_inside() {
        // A 1920 x 1008 laptop panel at 150 %: the work area is 1280 x 672 DIP-scaled... in pixels it is
        // what the monitor reports; the card's sizes are DIP x 1.5 and the margin 12 DIP x 1.5.
        let work = IRect::new(0, 0, 1280, 672);
        let margin = 18;
        for size in [(435, 102), (435, 96), (435, 400), (435, 636)] {
            for corner in [Corner::TopLeft, Corner::TopRight, Corner::BottomLeft, Corner::BottomRight] {
                let r = rect_for(corner, work, size, NO_ISLAND, margin);
                assert!(inside(r, work, margin), "{corner:?} {size:?} -> {r:?}");
                assert_eq!((r.w(), r.h()), size, "the size never changes");
            }
        }
        // Taller than the work area: it starts at the top margin and never leaves through the top or the sides.
        for corner in [Corner::TopRight, Corner::BottomLeft] {
            let r = rect_for(corner, work, (435, 900), NO_ISLAND, margin);
            assert_eq!(r.t, margin, "{corner:?}");
            assert!(r.l >= work.l && r.r <= work.r);
        }
    }

    #[test]
    fn nearest_corner_quadrants() {
        let work = IRect::new(0, 0, 1000, 600);
        assert_eq!(nearest_corner(work, (100, 80)), Corner::TopLeft);
        assert_eq!(nearest_corner(work, (900, 80)), Corner::TopRight);
        assert_eq!(nearest_corner(work, (100, 520)), Corner::BottomLeft);
        assert_eq!(nearest_corner(work, (900, 520)), Corner::BottomRight);
        // Just either side of the middle lines.
        assert_eq!(nearest_corner(work, (499, 299)), Corner::TopLeft);
        assert_eq!(nearest_corner(work, (501, 301)), Corner::BottomRight);
        // The exact middle is the bottom right; a centre outside the work area still has a corner.
        assert_eq!(nearest_corner(work, (500, 300)), Corner::BottomRight);
        assert_eq!(nearest_corner(work, (-500, -500)), Corner::TopLeft);
        assert_eq!(nearest_corner(work, (5000, 5000)), Corner::BottomRight);
        // A monitor that does not start at the origin.
        let second = IRect::new(1920, 0, 3000, 600);
        assert_eq!(nearest_corner(second, (2000, 100)), Corner::TopLeft);
        assert_eq!(nearest_corner(second, (2900, 100)), Corner::TopRight);
    }
}
