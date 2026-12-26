//! Windows policy, independent of Win32. Sampling and input only supply facts.
//! Motion that starts between two qualifying samples and stays hidden for
//! 100 ms enters (the macOS debounce); two consecutive failing samples exit.
//! A cursor showing on the screen's outermost pixel is not a failing sample.
//! Full-screen players and slides hide an idle cursor and show it again a
//! frame or two after it moves, so a single hidden sample after the first
//! move is not capture: a Windows test machine on 2026-11-11 entered and left
//! within 50–100 ms.

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MotionBatch {
    first: Option<u64>,
    last: Option<u64>,
}

impl MotionBatch {
    /// Record once per nonzero physical report or successful remote injection.
    pub fn record(&mut self, now: u64) {
        self.first.get_or_insert(now);
        self.last = Some(now);
    }
}

/// Hidden motion must last this long before it counts as capture.
const ENTER_US: u64 = 100_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowsSample {
    /// Same monotonic clock as the motion timestamps, independent of router time.
    pub sampled_at: u64,
    pub fullscreen: bool,
    /// The pointer is on the outermost pixel of the foreground window's monitor.
    pub at_edge: bool,
    /// Drained since the preceding platform sample. Never replay a batch.
    pub motion: MotionBatch,
}

impl WindowsSample {
    /// A cursor showing on the outermost pixel of a full-screen window says
    /// nothing about the game. Unreal Engine answers WM_NCHITTEST there with
    /// HTNOWHERE, so Windows, not the game, picks the cursor: a click shows the
    /// system arrow even though the game keeps its own cursor hidden (measured
    /// 2026-12-23: 0 of 502 samples inside the screen, 62% on the last row, up
    /// to 0.7 s). An invisible cursor drifts to the edge and rests there, so
    /// reading the arrow as a release opened the edge under the pointer.
    /// Such a sample holds a confirmed capture; it never helps to enter one. A
    /// game that really releases the pointer exits once it moves off the edge.
    pub(super) fn edge_arrow(&self, s: &super::CaptureSample) -> bool {
        self.fullscreen && self.at_edge && !s.hidden
    }
}

/// Ignore zero displacement, buttons, wheels and invalid remote deltas.
pub fn nonzero_motion(dx: f64, dy: f64) -> bool {
    dx.is_finite() && dy.is_finite() && (dx != 0. || dy != 0.)
}

/// CURSOR_SUPPRESSED is touch/pen suppression, never capture evidence.
pub fn cursor_hidden(showing: bool, suppressed: bool, transparent: Option<bool>) -> bool {
    !suppressed && (!showing || transparent == Some(true))
}

/// Both renders must preserve RGB on black AND white, including AND/XOR cursors.
/// Alpha bytes in a GDI destination are not visibility evidence.
pub fn unchanged_render(pixels: &[u32], background: u32) -> bool {
    !pixels.is_empty() && pixels.iter().all(|p| p & 0x00ff_ffff == background)
}

#[derive(Clone, Copy, Debug)]
pub struct Bounds {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl Bounds {
    fn valid(self) -> bool {
        self.right > self.left && self.bottom > self.top
    }

    pub fn covers(self, monitor: Self) -> bool {
        self.valid()
            && monitor.valid()
            && self.left <= monitor.left
            && self.top <= monitor.top
            && self.right >= monitor.right
            && self.bottom >= monitor.bottom
    }

    /// On the first or last pixel row or column, not merely near it.
    pub fn outermost_pixel(self, x: i32, y: i32) -> bool {
        self.valid()
            && (self.left..self.right).contains(&x)
            && (self.top..self.bottom).contains(&y)
            && (x == self.left || x == self.right - 1 || y == self.top || y == self.bottom - 1)
    }

    pub fn confined(self, desktop: Self) -> bool {
        self.valid()
            && desktop.valid()
            && desktop.covers(self)
            && (i64::from(self.right) - i64::from(self.left) < i64::from(desktop.right) - i64::from(desktop.left)
                || i64::from(self.bottom) - i64::from(self.top) < i64::from(desktop.bottom) - i64::from(desktop.top))
    }
}

#[derive(Debug, Default)]
pub(super) struct Detector {
    foreground: Option<u64>,
    previous: Option<(u64, bool)>,
    /// First move while the cursor stayed hidden; cleared when it shows.
    hidden_motion_since: Option<u64>,
    pub active: bool,
}

impl Detector {
    pub fn update(&mut self, s: super::CaptureSample, w: WindowsSample) -> bool {
        if self.foreground != Some(s.foreground) {
            *self = Self::default();
        }
        self.foreground = Some(s.foreground);
        if self.active && w.edge_arrow(&s) {
            return true;
        }
        let evidence = s.hidden && s.application_hidden != Some(false) && (s.confined || w.fullscreen);
        if let Some((previous_at, previous_evidence)) = self.previous {
            if evidence && previous_evidence {
                // The batch is drained under the same lock used to timestamp
                // this sample. Only movement after the preceding sample counts;
                // old/replayed batches cannot acquire a new capture interval.
                let within = |t: u64| previous_at < t && t <= w.sampled_at;
                if let (Some(first), Some(last)) = (w.motion.first, w.motion.last)
                    && within(last)
                {
                    self.hidden_motion_since.get_or_insert(first.max(previous_at + 1));
                }
                if self
                    .hidden_motion_since
                    .is_some_and(|since| w.sampled_at.saturating_sub(since) >= ENTER_US)
                {
                    self.active = true;
                }
            } else if !evidence && !previous_evidence {
                self.active = false;
            }
        }
        if !evidence {
            self.hidden_motion_since = None;
        }
        self.previous = Some((w.sampled_at, evidence));
        self.active
    }
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use crate::pointer_capture::{CaptureDetector, CaptureSample};
    use oink_foundation::Point;

    fn sample(now: u64, hidden: bool, fullscreen: bool, confined: bool, moves: &[u64]) -> CaptureSample {
        let mut motion = MotionBatch::default();
        for &t in moves {
            motion.record(t);
        }
        CaptureSample {
            windows: Some(WindowsSample {
                sampled_at: now,
                fullscreen,
                at_edge: false,
                motion,
            }),
            hidden,
            application_hidden: Some(hidden),
            confined,
            position: Point::new(100., 100.),
            motion_serial: 0,
            motion_observable: false,
            foreground: 42,
        }
    }
    fn feed(d: &mut CaptureDetector, s: CaptureSample) -> bool {
        d.update(Some(s), true, false, s.windows.unwrap().sampled_at)
    }
    /// Hidden motion from start + 25 ms, still hidden at start + 150 ms.
    fn enter(d: &mut CaptureDetector, start: u64, fullscreen: bool, confined: bool) {
        assert!(!feed(d, sample(start, true, fullscreen, confined, &[])));
        assert!(!feed(
            d,
            sample(start + 50_000, true, fullscreen, confined, &[start + 25_000])
        ));
        assert!(!feed(
            d,
            sample(start + 100_000, true, fullscreen, confined, &[start + 75_000])
        ));
        assert!(feed(d, sample(start + 150_000, true, fullscreen, confined, &[])));
    }

    #[test]
    fn hidden_motion_for_100_ms_enters() {
        for (fullscreen, confined) in [(true, false), (false, true), (true, true)] {
            let mut d = CaptureDetector::default();
            enter(&mut d, 0, fullscreen, confined);
        }
    }

    #[test]
    fn a_cursor_shown_again_shortly_after_moving_never_enters() {
        // Windows test machine, 2026-11-11: a full-screen app hid the idle cursor; the first
        // sample after the move still saw it hidden, the next one visible.
        let mut d = CaptureDetector::default();
        for i in 0..40 {
            assert!(!feed(&mut d, sample(i * 50_000, true, true, false, &[])));
        }
        assert!(!feed(
            &mut d,
            sample(2_000_000, true, true, false, &[1_990_000, 1_998_000])
        ));
        assert!(!feed(
            &mut d,
            sample(2_050_000, false, true, false, &[2_010_000, 2_040_000])
        ));
        assert!(!feed(&mut d, sample(2_100_000, false, true, false, &[2_090_000])));
        // Hidden again later, with fresh motion: the 100 ms starts over.
        assert!(!feed(&mut d, sample(3_000_000, true, true, false, &[])));
        assert!(!feed(&mut d, sample(3_050_000, true, true, false, &[3_020_000])));
        assert!(feed(&mut d, sample(3_150_000, true, true, false, &[])));
    }

    #[test]
    fn two_qualifying_samples_without_motion_do_not_enter() {
        let mut d = CaptureDetector::default();
        assert!(!feed(&mut d, sample(0, true, true, false, &[])));
        assert!(!feed(&mut d, sample(50_000, true, true, false, &[])));
    }

    #[test]
    fn two_failing_samples_exit() {
        let mut d = CaptureDetector::default();
        enter(&mut d, 0, true, false);
        assert!(feed(&mut d, sample(200_000, false, true, false, &[])));
        assert!(!feed(&mut d, sample(250_000, false, true, false, &[])));
    }

    fn at_edge(mut s: CaptureSample) -> CaptureSample {
        s.windows.as_mut().unwrap().at_edge = true;
        s
    }

    #[test]
    fn an_arrow_on_the_outermost_pixel_does_not_exit() {
        // Unreal Engine, full screen, 2026-12-23: clicks with the hidden pointer
        // resting on the last row showed the system arrow for up to 0.7 s.
        let mut d = CaptureDetector::default();
        enter(&mut d, 0, true, false);
        for i in 4..40 {
            assert!(feed(&mut d, at_edge(sample(i * 50_000, false, true, false, &[]))));
        }
        assert!(feed(&mut d, sample(2_000_000, true, true, false, &[])));
        // The same cursor away from the edge is the game's own choice (a menu).
        assert!(feed(&mut d, sample(2_050_000, false, true, false, &[])));
        assert!(!feed(&mut d, sample(2_100_000, false, true, false, &[])));
    }

    #[test]
    fn the_edge_neither_completes_nor_cancels_a_pending_exit() {
        let mut d = CaptureDetector::default();
        enter(&mut d, 0, true, false);
        assert!(feed(&mut d, sample(200_000, false, true, false, &[])));
        assert!(feed(&mut d, at_edge(sample(250_000, false, true, false, &[]))));
        assert!(!feed(&mut d, sample(300_000, false, true, false, &[])));
    }

    #[test]
    fn the_edge_does_not_hold_other_exits_or_help_entry() {
        // Window no longer full screen.
        let mut d = CaptureDetector::default();
        enter(&mut d, 0, true, false);
        assert!(feed(&mut d, at_edge(sample(200_000, false, false, false, &[]))));
        assert!(!feed(&mut d, at_edge(sample(250_000, false, false, false, &[]))));
        // Another foreground window.
        enter(&mut d, 300_000, true, false);
        let mut other = at_edge(sample(500_000, false, true, false, &[]));
        other.foreground += 1;
        assert!(!feed(&mut d, other));
        // Touch or pen input is not an arrow drawn over the game.
        let mut d = CaptureDetector::default();
        enter(&mut d, 0, true, false);
        for (now, active) in [(200_000, true), (250_000, false)] {
            let mut touch = at_edge(sample(now, true, true, false, &[]));
            touch.application_hidden = Some(false);
            assert_eq!(feed(&mut d, touch), active);
        }
        // A video player that shows its cursor at the edge still never enters.
        let mut d = CaptureDetector::default();
        assert!(!feed(&mut d, at_edge(sample(0, true, true, false, &[]))));
        assert!(!feed(&mut d, at_edge(sample(50_000, true, true, false, &[25_000]))));
        assert!(!feed(&mut d, at_edge(sample(100_000, false, true, false, &[75_000]))));
        assert!(!feed(&mut d, at_edge(sample(150_000, true, true, false, &[]))));
        assert!(!feed(&mut d, at_edge(sample(500_000, true, true, false, &[]))));
    }

    #[test]
    fn outermost_pixel_is_exactly_one_pixel_wide() {
        let monitor = Bounds {
            left: -1920,
            top: 0,
            right: 0,
            bottom: 1080,
        };
        for (x, y) in [(-1920, 500), (-1, 500), (-900, 0), (-900, 1079), (-1, 1079)] {
            assert!(monitor.outermost_pixel(x, y));
        }
        for (x, y) in [(-1919, 500), (-2, 500), (-900, 1), (-900, 1078), (0, 500), (-900, 1080)] {
            assert!(!monitor.outermost_pixel(x, y));
        }
    }

    #[test]
    fn one_failing_sample_does_not_exit() {
        let mut d = CaptureDetector::default();
        enter(&mut d, 0, true, false);
        assert!(feed(&mut d, sample(200_000, false, true, false, &[])));
        assert!(feed(&mut d, sample(250_000, true, true, false, &[])));
        assert!(feed(&mut d, sample(300_000, false, true, false, &[])));
    }

    #[test]
    fn hidden_or_transparent_excluding_touch_and_pen() {
        assert!(cursor_hidden(false, false, None));
        assert!(cursor_hidden(true, false, Some(true)));
        assert!(!cursor_hidden(true, false, Some(false)));
        assert!(!cursor_hidden(true, false, None));
        for showing in [false, true] {
            for transparent in [None, Some(false), Some(true)] {
                assert!(!cursor_hidden(showing, true, transparent));
            }
        }
        // The trail still sees an invisible cursor when touch/pen suppresses it.
        // The separate eligibility flag must veto capture even with moving input.
        let mut d = CaptureDetector::default();
        for i in 0..30 {
            let t = i * 50_000;
            let mut s = sample(t, true, true, true, &[t]);
            s.application_hidden = Some(cursor_hidden(false, true, Some(true)));
            assert!(!feed(&mut d, s));
        }
    }

    #[test]
    fn transparent_render_checks_rgb_on_both_backgrounds() {
        assert!(unchanged_render(&[0, 0xff00_0000], 0));
        assert!(unchanged_render(&[0x00ff_ffff, 0xffff_ffff], 0x00ff_ffff));
        // Solid black/white, partially visible and invert/XOR images aren't blank.
        assert!(!unchanged_render(&[0], 0x00ff_ffff));
        assert!(!unchanged_render(&[0x00ff_ffff], 0));
        assert!(!unchanged_render(&[0, 1], 0));
        assert!(!unchanged_render(&[], 0));
    }

    #[test]
    fn fullscreen_and_clip_geometry_including_negative_desktop_and_one_pixel() {
        let desktop = Bounds {
            left: -1920,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let monitor = Bounds { right: 0, ..desktop };
        assert!(monitor.covers(monitor)); // exclusive or borderless full-screen bounds
        assert!(desktop.covers(monitor)); // spanning window
        assert!(
            !Bounds {
                bottom: 1040,
                ..monitor
            }
            .covers(monitor)
        ); // taskbar remains
        assert!(!Bounds { right: -1, ..monitor }.covers(monitor));
        assert!(monitor.confined(desktop)); // one monitor of multi-monitor desktop
        assert!(
            Bounds {
                left: 100,
                top: 100,
                right: 101,
                bottom: 101
            }
            .confined(desktop)
        );
        assert!(!desktop.confined(desktop));
        assert!(
            !Bounds {
                right: -1920,
                ..desktop
            }
            .confined(desktop)
        );
        assert!(
            !Bounds {
                left: -3000,
                right: -2999,
                ..desktop
            }
            .confined(desktop)
        );
    }

    #[test]
    fn all_three_conditions_required_and_either_scope_is_sufficient() {
        for fullscreen in [false, true] {
            for confined in [false, true] {
                let mut d = CaptureDetector::default();
                if fullscreen || confined {
                    enter(&mut d, 0, fullscreen, confined);
                } else {
                    for i in 0..30 {
                        let t = i * 50_000;
                        assert!(!feed(&mut d, sample(t, true, false, false, &[t])));
                    }
                }
                let mut d = CaptureDetector::default();
                for i in 0..30 {
                    let t = i * 50_000;
                    assert!(!feed(&mut d, sample(t, false, fullscreen, confined, &[t])));
                }
            }
        }
    }

    #[test]
    fn hidden_idle_never_enters_but_confirmed_capture_survives_idle() {
        let mut d = CaptureDetector::default();
        for i in 0..50 {
            assert!(!feed(&mut d, sample(i * 50_000, true, true, true, &[])));
        }
        enter(&mut d, 3_000_000, true, false);
        assert!(feed(&mut d, sample(9_000_000, true, true, false, &[])));
    }

    #[test]
    fn fullscreen_video_slides_and_typing_reveal_on_move_do_not_enter() {
        for confined in [false, true] {
            let mut d = CaptureDetector::default();
            for cycle in 0..4 {
                let base = cycle * 1_000_000;
                for i in 0..10 {
                    assert!(!feed(&mut d, sample(base + i * 50_000, true, true, confined, &[])));
                }
                for i in 10..20 {
                    let t = base + i * 50_000;
                    assert!(!feed(&mut d, sample(t, false, true, confined, &[t - 25_000, t])));
                }
            }
        }
    }

    #[test]
    fn one_move_enters_once_the_cursor_stayed_hidden_for_100_ms() {
        for gap in [1, 50_000, 150_000, 1_000_000] {
            let mut d = CaptureDetector::default();
            assert!(!feed(&mut d, sample(0, true, true, false, &[])));
            assert!(!feed(&mut d, sample(gap, true, true, false, &[gap])));
            assert!(!feed(&mut d, sample(gap + 99_999, true, true, false, &[])));
            assert!(feed(&mut d, sample(gap + 100_000, true, true, false, &[])));
        }
    }

    #[test]
    fn movement_before_the_first_sample_or_outside_the_interval_cannot_enter() {
        let mut d = CaptureDetector::default();
        assert!(!feed(&mut d, sample(50_000, true, true, false, &[25_000])));
        assert!(!feed(&mut d, sample(100_000, true, true, false, &[])));
        assert!(!feed(&mut d, sample(150_000, true, true, false, &[25_000])));
        assert!(!feed(&mut d, sample(200_000, true, true, false, &[150_000])));
        assert!(!feed(&mut d, sample(250_000, true, true, false, &[300_000])));
        assert!(!feed(&mut d, sample(300_000, true, true, false, &[275_000])));
        assert!(feed(&mut d, sample(375_000, true, true, false, &[])));
    }

    #[test]
    fn one_failing_sample_breaks_the_entry_pair() {
        let mut d = CaptureDetector::default();
        assert!(!feed(&mut d, sample(0, true, true, false, &[])));
        assert!(!feed(&mut d, sample(50_000, false, true, false, &[25_000])));
        assert!(!feed(&mut d, sample(100_000, true, true, false, &[75_000])));
        assert!(!feed(&mut d, sample(150_000, true, true, false, &[125_000])));
        assert!(feed(&mut d, sample(225_000, true, true, false, &[])));
    }

    #[test]
    fn foreground_focus_pause_off_and_missing_sample_clear_all_evidence() {
        let mut d = CaptureDetector::default();
        enter(&mut d, 0, true, false);
        let mut changed = sample(350_000, true, true, false, &[350_000]);
        changed.foreground += 1;
        assert!(!feed(&mut d, changed));
        for missing in [false, true] {
            let mut d = CaptureDetector::default();
            enter(&mut d, 0, false, true);
            let s = sample(350_000, true, false, true, &[350_000]);
            // The service marks focus-away, pause and Windows manual modes ineligible.
            assert!(!d.update(if missing { None } else { Some(s) }, missing, false, 350_000));
            enter(&mut d, 400_000, false, true);
        }
    }

    #[test]
    fn losing_fullscreen_and_clip_exits_but_either_one_keeps_capture() {
        let mut d = CaptureDetector::default();
        enter(&mut d, 0, true, false);
        assert!(feed(&mut d, sample(350_000, true, false, true, &[])));
        assert!(feed(&mut d, sample(400_000, true, false, false, &[])));
        assert!(!feed(&mut d, sample(600_000, true, false, false, &[])));
    }

    #[test]
    fn always_hidden_slides_and_custom_cursor_apps_are_known_false_positives() {
        // This policy cannot distinguish them from a full-screen game. Use Off.
        let mut d = CaptureDetector::default();
        enter(&mut d, 0, true, false);
    }
}

#[cfg(all(test, debug_assertions))]
mod motion_tests {
    use super::*;

    #[test]
    fn nonzero_physical_and_remote_deltas_share_the_same_evidence() {
        assert!(nonzero_motion(1., 0.));
        assert!(nonzero_motion(0., -0.5));
        assert!(!nonzero_motion(0., -0.));
        assert!(!nonzero_motion(f64::NAN, 1.));
        assert!(!nonzero_motion(1., f64::INFINITY));
        let mut batch = MotionBatch::default();
        for (now, dx, dy) in [(0, 1., 0.), (50_000, 0., 0.), (100_000, 0., 1.)] {
            if nonzero_motion(dx, dy) {
                batch.record(now);
            }
        }
        assert_eq!(batch.last, Some(100_000));
    }
}
