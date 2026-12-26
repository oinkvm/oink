//! Edge selection and gesture lifetime; sampling/rules live in crate::damping.
use super::*;
use crate::damping::{DampingMeter, DampingProfile, nonnegative};
use oink_display::layout::CrossingResistance;
use oink_foundation::input::{EdgeResistanceRegion, ScreenCorner, ScreenEdge};

#[derive(Clone, Debug)]
pub(super) struct Resistance {
    screen: ScreenId,
    target: Option<ScreenId>,
    origin: DeviceId,
    normal: (f64, f64),
    rule: Option<usize>,
    /// The group's level as it applies to this push; Off for a manual or platform-only rule.
    level: CrossingResistance,
    profile: DampingProfile,
    meter: DampingMeter,
}

/// Longest pause between leaving an edge and hitting it again that still counts as a double
/// hit. 500 ms is the default double-click time of both macOS and Windows.
const SECOND_HIT_US: Micros = 500_000;

/// How far the pointer must back away, in screen diagonals (20 pt on a 16-inch laptop),
/// before touching the edge again is another hit. Pressing on, jitter and the drift of a hand
/// sliding along the edge stay within it.
const HIT_RETREAT: f64 = 0.01;

/// A refused push against a resisted edge, whatever makes it resist. Unlike Resistance it
/// outlives backing away from the edge. The geometry is resolved once, when the edge is hit,
/// so following the pointer needs no layout lookup.
#[derive(Clone, Debug)]
pub(super) struct EdgeHit {
    screen: ScreenId,
    origin: DeviceId,
    normal: (f64, f64),
    bounds: Rect,
    /// HIT_RETREAT in native units of the normal's axis.
    retreat: f64,
    /// The last outward push of this hit.
    last: Micros,
    backed_away: bool,
}

impl Router {
    /// Replace the platform snapshot; a real change invalidates the current push gesture.
    pub fn set_edge_resistance_regions(&mut self, regions: Vec<EdgeResistanceRegion>) {
        if self.edge_regions != regions {
            self.edge_regions = regions;
            self.forget_edge_pressure();
        }
    }

    /// Forget the current push and an earlier hit: the state they were made in is gone.
    pub(super) fn forget_edge_pressure(&mut self) {
        self.resistance = None;
        self.edge_hit = None;
    }

    /// The group's level for a plain pointer leaving this device. Drags keep their own rules
    /// even where buttons may cross (ButtonHandoff::Allow).
    fn crossing_level(&self) -> CrossingResistance {
        if self.pointer_buttons_held() {
            CrossingResistance::Off
        } else {
            self.layout.crossing_resistance()
        }
    }

    /// Select WHERE independently from WHAT; first matching manual segment wins on every OS.
    /// Everything that resists by itself (Dock, hot corner, protected destination) uses the
    /// platform profile at Medium, and a level uses the same profile at its own distance. So
    /// one meter at the level's distance is the strongest of them, never their sum.
    fn damping_rule(
        &self,
        p: &ScreenPos,
        n: (f64, f64),
        target: Option<&ScreenId>,
        level: CrossingResistance,
    ) -> Option<(Option<usize>, DampingProfile)> {
        if !self.cfg.settings.damping.rules.is_empty() {
            let config = &self.cfg.settings.damping;
            let edge = screen_edge(n);
            let b = self.displays.iter().find(|d| d.key == p.screen.display)?.bounds;
            let fraction = if n.0 != 0.0 {
                (p.local.y - b.y) / b.h
            } else {
                (p.local.x - b.x) / b.w
            };
            for (index, rule) in config.rules.iter().enumerate() {
                if rule.segment.matches(
                    p.screen.device,
                    target.map_or(self.me(), |s| s.device),
                    &p.screen.display,
                    edge,
                    fraction,
                ) {
                    return Some((Some(index), rule.profile));
                }
            }
        }
        (level != CrossingResistance::Off
            || target.is_some_and(|screen| screen != &p.screen && self.protected_entry(screen))
            || (self.cfg.os == Os::MacOS && self.reserved_edge(p, n)))
        .then(|| (None, self.cfg.settings.edge_damping_profile()))
    }

    fn reserved_edge(&self, p: &ScreenPos, n: (f64, f64)) -> bool {
        let Some(region) = self.edge_regions.iter().find(|r| r.display == p.screen.display) else {
            return false;
        };
        let edge = screen_edge(n);
        if region.edges.contains(&edge) {
            return true;
        }
        // Use the tangent's physical scale: layout axes need not have equal plane/point.
        let Some((b, k)) = self.resistance_geometry(p, (n.1, n.0)) else {
            return false;
        };
        let fraction = nonnegative(self.cfg.settings.edge_resistance_corner_fraction, 0.005);
        region.corners.iter().any(|corner| {
            let distance = match (edge, corner) {
                (ScreenEdge::Left | ScreenEdge::Right, ScreenCorner::TopLeft | ScreenCorner::TopRight)
                    if (edge == ScreenEdge::Left) == (*corner == ScreenCorner::TopLeft) =>
                {
                    p.local.y - b.y
                }
                (ScreenEdge::Left | ScreenEdge::Right, ScreenCorner::BottomLeft | ScreenCorner::BottomRight)
                    if (edge == ScreenEdge::Left) == (*corner == ScreenCorner::BottomLeft) =>
                {
                    b.bottom() - p.local.y
                }
                (ScreenEdge::Top | ScreenEdge::Bottom, ScreenCorner::TopLeft | ScreenCorner::BottomLeft)
                    if (edge == ScreenEdge::Top) == (*corner == ScreenCorner::TopLeft) =>
                {
                    p.local.x - b.x
                }
                (ScreenEdge::Top | ScreenEdge::Bottom, ScreenCorner::TopRight | ScreenCorner::BottomRight)
                    if (edge == ScreenEdge::Top) == (*corner == ScreenCorner::TopRight) =>
                {
                    b.right() - p.local.x
                }
                _ => return false,
            };
            distance >= 0.0 && distance * k <= fraction
        })
    }

    /// Geometry uses the layout rectangle, not the motion gain or the destination screen.
    fn resistance_geometry(&self, p: &ScreenPos, normal: (f64, f64)) -> Option<(Rect, f64)> {
        let b = self.displays.iter().find(|d| d.key == p.screen.display)?.bounds;
        let a = self
            .layout
            .to_plane(&ScreenPos::new(p.screen.clone(), Point::new(b.x, b.y)))?;
        let z = self
            .layout
            .to_plane(&ScreenPos::new(p.screen.clone(), Point::new(b.right(), b.bottom())))?;
        let (w, h) = ((z.x - a.x).abs(), (z.y - a.y).abs());
        let diagonal = w.hypot(h);
        let k = if normal.0 != 0.0 { w / b.w } else { h / b.h } / diagonal;
        (k.is_finite() && k > 0.0).then_some((b, k))
    }

    /// Keep a gesture on the same active portal or protected gap edge segment.
    /// Tangential motion does not add energy.
    pub(super) fn retain_resistance(&mut self, p: &ScreenPos, origin: DeviceId, delta: (f64, f64)) {
        if self.pointer_lock_escape_held() {
            self.forget_edge_pressure();
            return;
        }
        self.follow_edge_hit(p);
        let Some(r) = &self.resistance else { return };
        let n = r.normal;
        let valid = p.screen == r.screen
            && self
                .damping_rule(p, n, r.target.as_ref(), r.level)
                .is_some_and(|(rule, _)| rule == r.rule)
            && origin == r.origin
            && !self.leave_blocked()
            && self
                .resistance_geometry(p, n)
                .is_some_and(|(b, _)| edge_distance(b, p.local, n) <= EDGE_UNITS)
            && match &r.target {
                Some(target) => {
                    self.input_ready(target.device)
                        && self
                            .layout
                            .exit_through_edge(p, (n.0 * 2.0, n.1 * 2.0))
                            .is_some_and(|dst| dst.screen == *target)
                }
                None => {
                    self.gap_allowed()
                        && (r.level != CrossingResistance::Off || self.cfg.os == Os::MacOS && self.reserved_edge(p, n))
                }
            };
        if !valid {
            self.resistance = None;
            return;
        }
        let inward = delta.0 * n.0 + delta.1 * n.1;
        if inward < 0.0 {
            let k = self.resistance_geometry(p, n).unwrap().1;
            let r = self.resistance.as_mut().unwrap();
            r.meter.retreat(-inward * k);
            if r.meter.depth() <= 0.0 {
                self.resistance = None;
            }
        }
    }

    /// true = may hand off. DnD/blocked handoffs are handled before this function.
    pub(super) fn push_resistance(
        &mut self,
        origin: DeviceId,
        at: &ScreenPos,
        before: Option<&ScreenPos>,
        dst: &ScreenPos,
        delta: (f64, f64),
        now: Micros,
    ) -> bool {
        self.push_edge_resistance(origin, at, before, Some(dst), delta, now)
    }

    /// Gap travel has no selected destination. Reuse the platform's protected
    /// segments and damping profile; manual rules do not create system edges.
    /// The group's level covers every other edge: past it lies the open plane between devices.
    pub(super) fn push_gap_resistance(
        &mut self,
        origin: DeviceId,
        at: &ScreenPos,
        before: &ScreenPos,
        delta: (f64, f64),
        now: Micros,
    ) -> bool {
        let level = self.crossing_level();
        if level == CrossingResistance::Off
            && (self.cfg.os != Os::MacOS || !self.exit_normal(at, delta).is_some_and(|n| self.reserved_edge(at, n)))
        {
            self.resistance = None;
            return true;
        }
        self.push_edge_resistance(origin, at, Some(before), None, delta, now)
    }

    /// A push against this edge is being resisted.
    pub(super) fn resisting(&self, screen: &ScreenId, normal: (f64, f64)) -> bool {
        self.resistance
            .as_ref()
            .is_some_and(|r| r.normal == normal && r.screen == *screen)
    }

    /// Notice that the pointer has backed away from the edge it hit.
    fn follow_edge_hit(&mut self, p: &ScreenPos) {
        let Some(hit) = &self.edge_hit else { return };
        if hit.screen != p.screen || self.leave_blocked() {
            self.edge_hit = None;
        } else if edge_distance(hit.bounds, p.local, hit.normal) >= hit.retreat {
            self.edge_hit.as_mut().unwrap().backed_away = true;
        }
    }

    /// Record an outward push. true = the second hit on the same edge in quick succession:
    /// the pointer pushed, backed away, and came back within SECOND_HIT_US.
    fn hit_edge(
        &mut self,
        origin: DeviceId,
        screen: &ScreenId,
        normal: (f64, f64),
        (bounds, k): (Rect, f64),
        now: Micros,
    ) -> bool {
        if let Some(hit) = &mut self.edge_hit
            && hit.origin == origin
            && hit.normal == normal
            && hit.screen == *screen
        {
            if hit.backed_away && now.saturating_sub(hit.last) <= SECOND_HIT_US {
                return true;
            }
            // Still the same long push, or too late: this is the first hit again.
            hit.backed_away = false;
            hit.last = now;
            return false;
        }
        self.edge_hit = Some(EdgeHit {
            screen: screen.clone(),
            origin,
            normal,
            bounds,
            retreat: HIT_RETREAT / k,
            last: now,
            backed_away: false,
        });
        false
    }

    fn push_edge_resistance(
        &mut self,
        origin: DeviceId,
        at: &ScreenPos,
        before: Option<&ScreenPos>,
        dst: Option<&ScreenPos>,
        delta: (f64, f64),
        now: Micros,
    ) -> bool {
        if self.pointer_lock_escape_held() {
            self.forget_edge_pressure();
            return true;
        }
        let Some(normal) = self.exit_normal(at, delta) else {
            return true;
        };
        let level = self.crossing_level();
        let Some((rule, profile)) = self.damping_rule(at, normal, dst.map(|p| &p.screen), level) else {
            self.resistance = None;
            return true;
        };
        // A manual rule replaces the level on its segment, as it replaces the platform's rule.
        let level = if rule.is_some() { CrossingResistance::Off } else { level };
        let Some((bounds, k)) = self.resistance_geometry(at, normal) else {
            return true;
        };
        // An internal system seam cannot activate Dock/menu/hot corners, and the OS
        // moves between this device's own screens without asking us.
        if !dst.is_some_and(|p| self.protected_entry(&p.screen))
            && self
                .displays
                .iter()
                .any(|d| d.key != at.screen.display && native_seam(bounds, d.bounds, at.local, normal))
        {
            return true;
        }
        let target = dst.map(|p| p.screen.clone());
        let same = self.resistance.as_ref().is_some_and(|r| {
            r.screen == at.screen
                && r.target == target
                && r.origin == origin
                && r.normal == normal
                && r.rule == rule
                && r.level == level
        });
        if !same {
            self.resistance = Some(Resistance {
                screen: at.screen.clone(),
                target,
                origin,
                normal,
                rule,
                level,
                profile,
                meter: DampingMeter::new(now),
            });
        }
        let mut out = (delta.0 * normal.0 + delta.1 * normal.1).max(0.0);
        // The portion before reaching the edge is ordinary local movement, not push depth.
        if let Some(p) = before.filter(|p| p.screen == at.screen) {
            out = (out - (edge_distance(bounds, p.local, normal) - EDGE_UNITS).max(0.0)).max(0.0);
        }
        if out == 0.0 {
            return false;
        }
        if self.hit_edge(origin, &at.screen, normal, (bounds, k), now) {
            tracing::debug!(?normal, "edge resistance crossed by a second hit");
            self.forget_edge_pressure();
            return true;
        }
        let resistance = self.resistance.as_mut().unwrap();
        let meter = &mut resistance.meter;
        let profile = resistance.profile;
        let crossed = if level == CrossingResistance::High {
            meter.push_paced(out * k, now, profile.depth_limit() * level.distance(), profile.pace())
        } else {
            meter.push(out * k, now, profile)
        };
        if crossed {
            tracing::debug!(
                depth = meter.depth(),
                energy = meter.energy(),
                paced = meter.paced(),
                ?normal,
                "edge resistance crossed"
            );
        }
        crossed
    }
}

/// Only touching facing boundaries form a native seam. Sampling a point beyond
/// the edge can jump a small real gap and incorrectly exempt it from damping.
/// Tangent intervals are half-open, like native display containment.
pub(super) fn native_seam(source: Rect, other: Rect, at: Point, normal: (f64, f64)) -> bool {
    let (boundary, facing, tangent, start, end) = if normal.0 > 0.0 {
        (
            source.right(),
            other.x,
            at.y,
            source.y.max(other.y),
            source.bottom().min(other.bottom()),
        )
    } else if normal.0 < 0.0 {
        (
            source.x,
            other.right(),
            at.y,
            source.y.max(other.y),
            source.bottom().min(other.bottom()),
        )
    } else if normal.1 > 0.0 {
        (
            source.bottom(),
            other.y,
            at.x,
            source.x.max(other.x),
            source.right().min(other.right()),
        )
    } else {
        (
            source.y,
            other.bottom(),
            at.x,
            source.x.max(other.x),
            source.right().min(other.right()),
        )
    };
    (boundary - facing).abs() <= 1e-6 && tangent >= start && tangent < end
}

fn edge_distance(b: Rect, p: Point, n: (f64, f64)) -> f64 {
    if n.0 > 0.0 {
        b.right() - p.x
    } else if n.0 < 0.0 {
        p.x - b.x
    } else if n.1 > 0.0 {
        b.bottom() - p.y
    } else {
        p.y - b.y
    }
}

fn screen_edge(n: (f64, f64)) -> ScreenEdge {
    match n {
        (x, _) if x < 0.0 => ScreenEdge::Left,
        (x, _) if x > 0.0 => ScreenEdge::Right,
        (_, y) if y < 0.0 => ScreenEdge::Top,
        _ => ScreenEdge::Bottom,
    }
}

#[cfg(test)]
mod seam_tests {
    use super::*;

    #[test]
    fn native_seams_require_touching_boundaries_and_half_open_tangent_overlap() {
        // Translate the same geometry across both axes, including fractional
        // negative origins, and rotate the touching side through all four edges.
        for origin in [Point::new(0., 0.), Point::new(-1920.25, -1080.5)] {
            let source = Rect::new(origin.x, origin.y, 200., 100.);
            for (normal, touching, first, last) in [
                (
                    (0., 1.),
                    Rect::new(origin.x + 50., source.bottom(), 100., 80.),
                    Point::new(origin.x + 50., source.bottom() - 0.02),
                    Point::new(origin.x + 150., source.bottom() - 0.02),
                ),
                (
                    (0., -1.),
                    Rect::new(origin.x + 50., source.y - 80., 100., 80.),
                    Point::new(origin.x + 50., source.y),
                    Point::new(origin.x + 150., source.y),
                ),
                (
                    (1., 0.),
                    Rect::new(source.right(), origin.y + 25., 80., 50.),
                    Point::new(source.right() - 0.02, origin.y + 25.),
                    Point::new(source.right() - 0.02, origin.y + 75.),
                ),
                (
                    (-1., 0.),
                    Rect::new(source.x - 80., origin.y + 25., 80., 50.),
                    Point::new(source.x, origin.y + 25.),
                    Point::new(source.x, origin.y + 75.),
                ),
            ] {
                assert!(native_seam(source, touching, first, normal));
                assert!(!native_seam(source, touching, last, normal));
                for gap in [0.25, 1., 1.5, 2.] {
                    let other = Rect::new(
                        touching.x + normal.0 * gap,
                        touching.y + normal.1 * gap,
                        touching.w,
                        touching.h,
                    );
                    assert!(
                        !native_seam(source, other, first, normal),
                        "gap={gap}, normal={normal:?}"
                    );
                }
            }
        }
    }
}
