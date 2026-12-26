//! Red bands for the stretches a corner block closes, in UI points before
//! native pixel scaling. Same edge bar and inward wash as a layout projection.
//!
//! Every band has its own window. Around a corner two bands would leave a hole or
//! add up their washes, so a pixel belongs to one band only and is shaded by its
//! distance to the nearest stretch of the screen.
use super::*;
use oink_display::layout::Side;

/// The interface's danger token (`--ok-danger`), equal in light and dark.
const RED: Color = Color::rgb(240.0, 68.0, 82.0);
const BAR: f64 = 4.0;
const WASH: f64 = 16.0;

/// A band in physical pixels of the desktop: `[x0, x1) × [y0, y1)`.
#[derive(Clone, Copy, Debug)]
struct Band {
    side: Side,
    /// Ends of the stretch along its edge; the band can reach around a turn.
    from: f64,
    to: f64,
    turns_from: bool,
    turns_to: bool,
    x: (i64, i64),
    y: (i64, i64),
}

impl Band {
    fn new(span: &BlockedSpan, screen: Rect, scale: f64, depth: f64) -> Self {
        let px = |v: f64| (v * scale).round();
        let (left, right) = (px(screen.x), px(screen.right()));
        let (top, bottom) = (px(screen.y), px(screen.bottom()));
        let (from, to) = (px(span.from), px(span.to));
        let vertical = span.side.is_vertical();
        let (lo, hi) = if vertical { (top, bottom) } else { (left, right) };
        let start = if span.turns_from { from - depth } else { from };
        let end = if span.turns_to { to + depth } else { to };
        let along = (start.max(lo) as i64, end.min(hi) as i64);
        let across = match span.side {
            Side::Left => (left, (left + depth).min(right)),
            Side::Right => ((right - depth).max(left), right),
            Side::Top => (top, (top + depth).min(bottom)),
            Side::Bottom => ((bottom - depth).max(top), bottom),
        };
        let across = (across.0 as i64, across.1 as i64);
        let (x, y) = if vertical { (across, along) } else { (along, across) };
        Self {
            side: span.side,
            from,
            to,
            turns_from: span.turns_from,
            turns_to: span.turns_to,
            x,
            y,
        }
    }
    fn contains(&self, x: i64, y: i64) -> bool {
        (self.x.0..self.x.1).contains(&x) && (self.y.0..self.y.1).contains(&y)
    }
    /// Distance of a pixel centre from the stretch, square around a turn.
    fn distance(&self, x: i64, y: i64) -> f64 {
        let (cx, cy) = (x as f64 + 0.5, y as f64 + 0.5);
        let (across, along) = match self.side {
            Side::Left => (cx - self.x.0 as f64, cy),
            Side::Right => (self.x.1 as f64 - cx, cy),
            Side::Top => (cy - self.y.0 as f64, cx),
            Side::Bottom => (self.y.1 as f64 - cy, cx),
        };
        let (before, after) = (self.from - along, along - self.to);
        if across < 0.0 || before > 0.0 && !self.turns_from || after > 0.0 && !self.turns_to {
            return f64::INFINITY;
        }
        across.max(before).max(after)
    }
}

pub(super) fn raster(edges: &BlockedEdges) -> Vec<Frame> {
    let scale = edges.pixels_per_unit;
    if !scale.is_finite() || !(0.5..=4.0).contains(&scale) {
        return Vec::new();
    }
    render(edges, scale, platform::annotation_unit(edges.screen))
}

fn render(edges: &BlockedEdges, scale: f64, unit: f64) -> Vec<Frame> {
    let px = scale * unit;
    let mut bands = edges
        .spans
        .iter()
        .map(|span| Band::new(span, edges.screen, scale, (WASH * px).round()))
        .collect::<Vec<_>>();
    bands.sort_by_key(|band| band.side.is_vertical());
    bands
        .iter()
        .enumerate()
        .filter_map(|(index, band)| {
            let w = usize::try_from(band.x.1 - band.x.0).ok()?;
            let h = usize::try_from(band.y.1 - band.y.0).ok()?;
            if w == 0 || h == 0 || w.checked_mul(h)? > 32_000_000 {
                return None;
            }
            let mut pixels = vec![0; w * h];
            for (row, y) in (band.y.0..band.y.1).enumerate() {
                for (column, x) in (band.x.0..band.x.1).enumerate() {
                    if bands[..index].iter().any(|other| other.contains(x, y)) {
                        continue;
                    }
                    let d = bands.iter().map(|b| b.distance(x, y)).fold(f64::INFINITY, f64::min) / px;
                    let alpha = if d <= BAR {
                        1.0
                    } else {
                        0.32 * (1.0 - (d - BAR) / (WASH - BAR)).clamp(0.0, 1.0)
                    };
                    pixels[row * w + column] = over(0, RED, alpha);
                }
            }
            Some(Frame {
                bounds: Rect::new(
                    band.x.0 as f64 / scale,
                    band.y.0 as f64 / scale,
                    w as f64 / scale,
                    h as f64 / scale,
                ),
                width: w,
                height: h,
                pixels,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    const OPAQUE: u32 = 0xFFF0_4452;

    /// Every painted pixel of a desktop; panics when two windows paint the same one.
    fn paint(screens: &[Rect], percent: u8, scale: f64) -> BTreeMap<(i64, i64), u32> {
        let mut painted = BTreeMap::new();
        for (spans, screen) in oink_display::projection::blocked_spans(screens, percent)
            .into_iter()
            .zip(screens)
        {
            let edges = BlockedEdges {
                spans,
                pixels_per_unit: scale,
                screen: *screen,
            };
            for frame in render(&edges, scale, 1.0) {
                let b = frame.bounds;
                assert!(b.x >= screen.x - 1e-9 && b.right() <= screen.right() + 1e-9);
                assert!(b.y >= screen.y - 1e-9 && b.bottom() <= screen.bottom() + 1e-9);
                let (x0, y0) = ((b.x * scale).round() as i64, (b.y * scale).round() as i64);
                for (i, pixel) in frame.pixels.iter().enumerate().filter(|(_, p)| **p != 0) {
                    let at = (x0 + (i % frame.width) as i64, y0 + (i / frame.width) as i64);
                    assert!(painted.insert(at, *pixel).is_none(), "{at:?} painted twice");
                }
            }
        }
        painted
    }

    /// Pixels of the desktop within the bar's width of its outside, corners included.
    fn border(screens: &[Rect], scale: f64) -> Vec<(i64, i64)> {
        let px = |v: f64| (v * scale).round() as i64;
        let inside = |x: i64, y: i64| {
            screens
                .iter()
                .any(|s| (px(s.x)..px(s.right())).contains(&x) && (px(s.y)..px(s.bottom())).contains(&y))
        };
        let bar = (BAR * scale) as i64;
        let mut pixels = Vec::new();
        for s in screens {
            for y in px(s.y)..px(s.bottom()) {
                for x in px(s.x)..px(s.right()) {
                    let near = [
                        (-bar, 0),
                        (bar, 0),
                        (0, -bar),
                        (0, bar),
                        (-bar, -bar),
                        (bar, -bar),
                        (-bar, bar),
                        (bar, bar),
                    ];
                    if near.iter().any(|(dx, dy)| !inside(x + dx, y + dy)) {
                        pixels.push((x, y));
                    }
                }
            }
        }
        pixels
    }

    #[test]
    fn a_fully_blocked_desktop_has_one_unbroken_border() {
        let single = vec![Rect::new(-160.0, 100.0, 160.0, 120.0)];
        // A step at the top and at the bottom of the joint.
        let stepped = vec![Rect::new(0.0, 40.0, 150.0, 90.0), Rect::new(150.0, 0.0, 120.0, 160.0)];
        // Level tops, a shorter screen below, and a corner in the middle.
        let corner = vec![
            Rect::new(0.0, 0.0, 100.0, 80.0),
            Rect::new(100.0, 0.0, 120.0, 80.0),
            Rect::new(0.0, 80.0, 60.0, 70.0),
        ];
        for screens in [single, stepped, corner] {
            for scale in [1.0, 1.5, 2.0] {
                let painted = paint(&screens, 100, scale);
                let border = border(&screens, scale);
                for at in &border {
                    assert_eq!(
                        painted.get(at),
                        Some(&OPAQUE),
                        "gap at {at:?}, scale {scale}: {screens:?}"
                    );
                }
                let opaque = painted.values().filter(|p| **p == OPAQUE).count();
                assert_eq!(opaque, border.len(), "scale {scale}: {screens:?}");
            }
        }
    }

    #[test]
    fn a_partly_blocked_edge_ends_square_and_fades_inward() {
        let screens = [Rect::new(0.0, 0.0, 400.0, 300.0)];
        let painted = paint(&screens, 20, 1.0);
        assert_eq!(painted.get(&(39, 0)), Some(&OPAQUE));
        assert_eq!(painted.get(&(40, 0)), None);
        assert_eq!(painted.get(&(0, 29)), Some(&OPAQUE));
        assert_eq!(painted.get(&(0, 30)), None);
        let alpha = |x, y| painted.get(&(x, y)).map_or(0, |p| p >> 24);
        assert!(alpha(30, 5) > alpha(30, 10) && alpha(30, 10) > alpha(30, 14));
        assert_eq!(alpha(30, 16), 0);
    }
}
