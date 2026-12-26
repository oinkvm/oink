//! Platform-independent damping: normalized distance, sampled velocity/acceleration and rules.
//!
//! Callers choose WHERE a gesture applies and normalize displacement to screen diagonals.
//! This module defines WHAT must accumulate. Gesture lifetime, geometry, input ownership and
//! platform behavior deliberately stay with the caller. Timestamps are monotonic microseconds.
use oink_foundation::DeviceId;
use oink_foundation::input::ScreenEdge;
use serde::{Deserialize, Serialize};

/// Crossing rule. DepthOnly compares the threshold literally; EnergyDepth
/// uses bounded defaults for invalid numeric parameters.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DampingProfile {
    EnergyDepth {
        energy: f64,
        acceleration: f64,
        max_weight: f64,
        max_depth: f64,
    },
    DepthOnly {
        depth: f64,
    },
}

impl Default for DampingProfile {
    fn default() -> Self {
        Self::EnergyDepth {
            energy: 0.024,
            acceleration: 7.3,
            max_weight: 3.0,
            max_depth: 0.08,
        }
    }
}

/// A completed normalized sample. The sampler owns time windows; profiles own the response.
#[derive(Clone, Copy, Debug)]
pub struct DampingSample {
    pub depth: f64,
    pub velocity: f64,
    pub acceleration: f64,
    pub duration: f64,
    pub has_outward_motion: bool,
}

impl DampingProfile {
    /// Empty bins do not integrate the smoothing tail. DepthOnly needs no energy.
    pub fn energy_increment(self, sample: DampingSample) -> f64 {
        match self {
            Self::EnergyDepth {
                acceleration,
                max_weight,
                ..
            } if sample.has_outward_motion => {
                let weight =
                    (1.0 + sample.acceleration / positive(acceleration, 7.3)).clamp(0.0, positive(max_weight, 3.0));
                sample.velocity * sample.velocity * weight * sample.duration
            }
            _ => 0.0,
        }
    }

    pub fn crossed(self, depth: f64, energy: f64) -> bool {
        match self {
            Self::EnergyDepth {
                energy: threshold,
                max_depth,
                ..
            } => depth >= positive(max_depth, 0.08) || energy >= nonnegative(threshold, 0.024),
            Self::DepthOnly { depth: threshold } => depth >= threshold,
        }
    }

    /// Depth at which this rule is met whatever the speed.
    pub fn depth_limit(self) -> f64 {
        match self {
            Self::EnergyDepth { max_depth, .. } => positive(max_depth, 0.08),
            Self::DepthOnly { depth } => depth,
        }
    }

    /// Speed up to which distance alone decides: a steady push at `v` gathers energy `v * depth`,
    /// so below `energy / max_depth` the depth limit comes first. None if speed never matters.
    pub fn pace(self) -> Option<f64> {
        match self {
            Self::EnergyDepth { energy, .. } => {
                Some(nonnegative(energy, 0.024) / self.depth_limit()).filter(|pace| *pace > 0.0)
            }
            Self::DepthOnly { .. } => None,
        }
    }
}

/// An untimed depth accumulator for policies such as dragging. It shares the DepthOnly rule
/// without imposing the edge meter's sampling or gesture-reset semantics.
#[derive(Clone, Copy, Debug, Default)]
pub struct DampingDepth(f64);

impl DampingDepth {
    pub fn new(depth: f64) -> Self {
        Self(depth)
    }
    pub fn push(&mut self, delta: f64) {
        self.0 += delta;
    }
    pub fn crossed(self, threshold: f64) -> bool {
        DampingProfile::DepthOnly { depth: threshold }.crossed(self.0, 0.0)
    }
}

/// WHERE: a directed departing-device → receiving-device edge interval. Missing selectors
/// match all devices/displays. Fractions run top→bottom for vertical edges and left→right for
/// horizontal edges, inclusive. Invalid intervals never match. Input device is not the source.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DampingSegment {
    pub source: Option<DeviceId>,
    pub target: Option<DeviceId>,
    pub display: Option<String>,
    pub edge: ScreenEdge,
    pub start: f64,
    pub end: f64,
}

impl DampingSegment {
    pub(crate) fn matches(
        &self,
        source: DeviceId,
        target: DeviceId,
        display: &str,
        edge: ScreenEdge,
        fraction: f64,
    ) -> bool {
        self.source.is_none_or(|s| s == source)
            && self.target.is_none_or(|t| t == target)
            && self.display.as_ref().is_none_or(|d| d == display)
            && self.edge == edge
            && self.start.is_finite()
            && self.end.is_finite()
            && self.start >= 0.0
            && self.end <= 1.0
            && self.start <= self.end
            && fraction >= self.start
            && fraction <= self.end
    }
}

/// Binds a location to a rule; callers may reuse an identical profile on any number of segments.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DampingRule {
    pub segment: DampingSegment,
    pub profile: DampingProfile,
}

/// Advanced configuration; no UI. First matching manual rule overrides the platform
/// rule, on any OS. Without a manual match, platform regions retain their existing behavior.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DampingConfig {
    pub platform_profile: DampingProfile,
    pub rules: Vec<DampingRule>,
}

const BIN_US: u64 = 10_000;
const DT: f64 = 0.01;
/// How much unspent time push_paced keeps, in seconds: a few events of a slow or jittery source.
const SLACK: f64 = 0.05;

#[derive(Clone, Debug)]
pub struct DampingMeter {
    depth: f64,
    energy: f64,
    bin: u64,
    distance: f64,
    velocities: [f64; 3],
    accelerations: [f64; 3],
    velocity: f64,
    /// Distance counted by push_paced.
    paced: f64,
    /// Seconds of motion push_paced may still count, and the last event it saw.
    slack: f64,
    last: u64,
}

impl DampingMeter {
    pub fn new(now: u64) -> Self {
        Self {
            depth: 0.0,
            energy: 0.0,
            bin: now / BIN_US,
            distance: 0.0,
            velocities: [0.0; 3],
            accelerations: [0.0; 3],
            velocity: 0.0,
            paced: 0.0,
            slack: SLACK,
            last: now,
        }
    }

    /// Current net depth, in screen diagonals.
    pub fn depth(&self) -> f64 {
        self.depth
    }

    /// Accumulated normalized energy.
    pub fn energy(&self) -> f64 {
        self.energy
    }

    /// Move inward without contributing velocity or energy; callers own gesture reset policy.
    pub fn retreat(&mut self, du: f64) {
        self.depth -= du;
        self.paced = (self.paced - du).max(0.0);
    }

    fn finish_bin(&mut self, profile: DampingProfile) {
        self.velocities.rotate_right(1);
        self.velocities[0] = self.distance / DT;
        let v = self.velocities.iter().sum::<f64>() / 3.0;
        self.accelerations.rotate_right(1);
        self.accelerations[0] = (v - self.velocity) / DT;
        let a = self.accelerations.iter().sum::<f64>() / 3.0;
        self.energy += profile.energy_increment(DampingSample {
            depth: self.depth,
            velocity: v,
            acceleration: a,
            duration: DT,
            has_outward_motion: self.distance > 0.0,
        });
        self.velocity = v;
        self.distance = 0.0;
    }

    /// Add a nonnegative outward displacement in screen diagonals. Use retreat for inward motion.
    pub fn push(&mut self, du: f64, now: u64, profile: DampingProfile) -> bool {
        let bin = now / BIN_US;
        let elapsed = bin.saturating_sub(self.bin);
        // After six empty bins both finite windows are zero; bound work after arbitrarily long idle.
        for _ in 0..elapsed.min(7) {
            self.finish_bin(profile);
        }
        self.bin = self.bin.max(bin);
        self.depth += du;
        self.distance += du;
        profile.crossed(self.depth, self.energy)
    }

    /// Add an outward displacement towards a plain distance, `limit`, that a flick cannot buy.
    ///
    /// Motion counts only up to `pace` (diagonals per second), so a push at or above it needs the
    /// same time whatever its speed, and a slower one exactly `limit`. A fixed distance alone is
    /// not enough: the system's pointer acceleration makes a short flick cross most of a screen.
    /// SLACK keeps slow motion whole when its events arrive late or in bursts.
    pub fn push_paced(&mut self, du: f64, now: u64, limit: f64, pace: Option<f64>) -> bool {
        self.slack = (self.slack + now.saturating_sub(self.last) as f64 / 1e6).min(SLACK);
        self.last = self.last.max(now);
        let counted = match pace {
            Some(pace) => {
                let counted = du.min(self.slack * pace);
                self.slack -= counted / pace;
                counted
            }
            None => du,
        };
        self.depth += du;
        self.paced += counted;
        self.paced >= limit
    }

    /// Distance counted by push_paced, in screen diagonals.
    pub fn paced(&self) -> f64 {
        self.paced
    }
}

fn positive(value: f64, default: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        default
    }
}
pub(crate) fn nonnegative(value: f64, default: f64) -> f64 {
    if value.is_finite() && value >= 0.0 {
        value
    } else {
        default
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::RoutingSettings;

    #[test]
    fn accelerated_push_crosses_shallow_but_braking_does_not() {
        let cfg = RoutingSettings::default();
        let mut fast = DampingMeter::new(0);
        let mut crossed = false;
        for i in 0..20 {
            crossed = fast.push((i + 1) as f64 * 0.0015, i * BIN_US, cfg.edge_damping_profile());
            if crossed {
                break;
            }
        }
        assert!(crossed);
        assert!(fast.depth < 0.06, "depth = {}", fast.depth);
        let mut slow = DampingMeter::new(0);
        for i in 0..50 {
            assert!(!slow.push(0.0005 * (1.0 - i as f64 / 50.0), i * BIN_US, cfg.edge_damping_profile()));
        }
        let energy = slow.energy;
        assert!(!slow.push(0.0, 20_000_000, cfg.edge_damping_profile()));
        assert!(slow.energy < 0.024);
        assert!(slow.energy >= energy); // no decay
    }

    #[test]
    fn high_rate_jitter_and_duplicate_timestamps_do_not_amplify_energy() {
        let cfg = RoutingSettings {
            damping: DampingConfig {
                platform_profile: DampingProfile::EnergyDepth {
                    energy: 100.0,
                    acceleration: 7.3,
                    max_weight: 3.0,
                    max_depth: 10.0,
                },
                ..Default::default()
            },
            ..RoutingSettings::default()
        };
        let mut low = DampingMeter::new(0);
        let mut high = DampingMeter::new(0);
        for bin in 0..20 {
            let distance = (bin + 1) as f64 * 0.0001;
            low.push(distance, bin * BIN_US, cfg.edge_damping_profile());
            for event in 0..10 {
                // Bursts, repeated timestamps, and variable intra-bin spacing still sum identically.
                high.push(
                    distance / 10.0,
                    bin * BIN_US + event / 2 * 1700,
                    cfg.edge_damping_profile(),
                );
            }
        }
        low.push(0.0, 20 * BIN_US, cfg.edge_damping_profile());
        high.push(0.0, 20 * BIN_US, cfg.edge_damping_profile());
        assert!((low.depth - high.depth).abs() < 1e-12);
        assert!((low.energy - high.energy).abs() < 1e-12);
    }

    #[test]
    fn depth_alone_always_crosses_and_invalid_settings_are_safe() {
        let cfg = RoutingSettings {
            damping: DampingConfig {
                platform_profile: DampingProfile::EnergyDepth {
                    energy: f64::MAX,
                    acceleration: 7.3,
                    max_weight: 3.0,
                    max_depth: 0.08,
                },
                ..Default::default()
            },
            ..RoutingSettings::default()
        };
        let mut m = DampingMeter::new(0);
        assert!(!m.push(0.079, 0, cfg.edge_damping_profile()));
        assert!(m.push(0.0011, 0, cfg.edge_damping_profile()));
        let invalid = RoutingSettings {
            damping: DampingConfig {
                platform_profile: DampingProfile::EnergyDepth {
                    energy: f64::NAN,
                    acceleration: 0.0,
                    max_weight: -1.0,
                    max_depth: f64::INFINITY,
                },
                ..Default::default()
            },
            ..RoutingSettings::default()
        };
        let mut m = DampingMeter::new(0);
        assert!(!m.push(0.01, 0, invalid.edge_damping_profile()));
        assert!(!m.push(0.01, BIN_US, invalid.edge_damping_profile()));
        assert!(m.push(0.061, 2 * BIN_US, invalid.edge_damping_profile()));
    }

    /// Seconds and distance until High is met, for a push whose speed at `t` seconds is `speed(t)`,
    /// from a source reporting every `period` microseconds.
    fn paced(period: u64, seconds: f64, speed: impl Fn(f64) -> f64) -> Option<(f64, f64)> {
        let dock = DampingProfile::default();
        let mut meter = DampingMeter::new(0);
        let step = period as f64 / 1e6;
        (1..=(seconds / step) as u64)
            .find(|i| {
                let du = speed((i - 1) as f64 * step) * step;
                meter.push_paced(du, i * period, dock.depth_limit() * 3.0, dock.pace())
            })
            .map(|i| (i as f64 * step, meter.depth()))
    }

    #[test]
    fn a_paced_push_keeps_the_slow_distance_and_takes_as_long_at_any_higher_speed() {
        assert!((DampingProfile::default().pace().unwrap() - 0.3).abs() < 1e-12);
        // 1 kHz and 125 Hz mice, a 60 Hz trackpad and a source reporting every 40 ms.
        for period in [1_000, 8_000, 16_667, 40_000] {
            for v in [0.05, 0.1, 0.2, 0.29] {
                let (_, depth) = paced(period, 20.0, |_| v).unwrap();
                let step = v * period as f64 / 1e6;
                assert!(
                    (0.24 - 1e-9..=0.24 + step + 1e-9).contains(&depth),
                    "{period} us, v={v}: {depth}"
                );
            }
            for v in [0.5, 1.0, 3.0, 10.0] {
                let (time, _) = paced(period, 20.0, |_| v).unwrap();
                assert!((0.75 - 1e-9..=0.84).contains(&time), "{period} us, v={v}: {time}");
            }
        }
    }

    #[test]
    fn a_flick_never_meets_a_paced_push_however_far_it_goes() {
        for (seconds, peak) in [(0.12, 2.0), (0.2, 4.0), (0.3, 10.0), (0.5, 20.0)] {
            let flick = |t: f64| peak * (std::f64::consts::PI * t / seconds).sin().max(0.0);
            assert_eq!(paced(1_000, seconds, flick), None, "{seconds} s, peak {peak}");
        }
        // The old rule, three times where the push met Medium, let the first of them through.
        let dock = DampingProfile::default();
        let mut meter = DampingMeter::new(0);
        assert!((0..120_u64).any(|ms| {
            let v = 2.0 * (std::f64::consts::PI * ms as f64 / 120.0).sin();
            meter.push(v / 1000.0, ms * 1000, dock)
        }));
        assert!(meter.depth() * 3.0 < 2.0 * 0.12 * 2.0 / std::f64::consts::PI);
    }

    #[test]
    fn a_paced_push_survives_late_bursts_and_gives_distance_back() {
        // 0.2 diagonals per second, delivered as pairs of events with the same timestamp.
        let mut meter = DampingMeter::new(0);
        for i in 1..=100_u64 {
            for _ in 0..2 {
                meter.push_paced(0.2 * 0.008, i * 16_000, f64::INFINITY, Some(0.3));
            }
        }
        assert!((meter.paced() - meter.depth()).abs() < 1e-9);
        let before = meter.paced();
        meter.retreat(0.05);
        assert!((meter.paced() - (before - 0.05)).abs() < 1e-9);
        meter.retreat(9.0);
        assert_eq!(meter.paced(), 0.0);
        // Waiting at the edge saves up no more than SLACK.
        meter.push_paced(1.0, 60_000_000, 1.0, Some(0.3));
        assert!((meter.paced() - 0.3 * SLACK).abs() < 1e-9);
        // A rule without a speed term has nothing to cap.
        let mut plain = DampingMeter::new(0);
        assert_eq!(DampingProfile::DepthOnly { depth: 0.1 }.pace(), None);
        assert!(!plain.push_paced(0.29, 0, 0.3, None));
        assert!(plain.push_paced(0.02, 0, 0.3, None));
    }

    #[test]
    fn depth_only_has_no_energy_and_compares_threshold_literally() {
        let profile = DampingProfile::DepthOnly { depth: 0.024 };
        let mut meter = DampingMeter::new(0);
        let mut depth = DampingDepth::default();
        for (du, now, crossed) in [(0.012, 0, false), (0.0, 1_000_000, false), (0.012, 1_000_001, true)] {
            depth.push(du);
            assert_eq!(depth.crossed(0.024), crossed);
            assert_eq!(meter.push(du, now, profile), crossed);
            assert_eq!(meter.energy(), 0.0);
        }
        assert!(depth.crossed(0.0));
        assert!(depth.crossed(-1.0));
        assert!(!depth.crossed(f64::NAN));
        assert!(!depth.crossed(f64::INFINITY));
        assert_eq!(meter.distance, 0.012, "complete bins reset even for depth-only");
    }
}
