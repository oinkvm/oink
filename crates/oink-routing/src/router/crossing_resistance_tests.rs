//! The group's crossing-resistance level, with the production topology and an explicit clock.
//! These check the rules; how a level feels under a real hand is accepted separately.
use super::*;
use crate::damping::{DampingConfig, DampingProfile, DampingRule, DampingSegment};
use crate::display_layout::TopologyLayout;
use oink_display::layout::{
    CrossingResistance::{self, High, Medium, Off},
    Layout, ScreenPlacement, SizeSource,
};
use oink_foundation::input::{EdgeResistanceRegion, ScreenCorner, ScreenEdge};

const ME: DeviceId = DeviceId([1; 32]);
const RIGHT: DeviceId = DeviceId([2; 32]);
const BELOW: DeviceId = DeviceId([3; 32]);
/// Only a mouse: it drives the pointer from another device and has no screen here.
const MOUSE: DeviceId = DeviceId([4; 32]);

const MAIN: Rect = Rect::new(0., 0., 1000., 1000.);
/// Where the OS stops a cursor pushed against the right or bottom edge.
const EDGE: f64 = 999.98;
/// The Dock rule's depth limit on this screen: 8% of its 1414-unit diagonal.
const DOCK: f64 = 113.137;
const TICK: Micros = 10_000;

fn placement(device: DeviceId, key: &str, local: Rect, plane: Rect) -> ScreenPlacement {
    ScreenPlacement {
        id: oink_display::layout::ScreenId::new(device, key),
        name: key.into(),
        local,
        rect: Rect::new(plane.x / 686., plane.y / 686., plane.w / 686., plane.h / 686.),
        size_source: SizeSource::Manual,
        primary: true,
        builtin: false,
        device_hidden: false,
        screen_hidden: false,
        device_visibility_known: false,
        screen_visibility_known: false,
    }
}

fn display(key: &str, bounds: Rect) -> DisplayInfo {
    DisplayInfo {
        key: key.into(),
        name: key.into(),
        bounds,
        pixel_width: bounds.w as u32,
        pixel_height: bounds.h as u32,
        reference_extent: None,
        rotation_deg: 0,
        is_primary: key == "main",
        is_builtin: false,
        is_virtual: false,
    }
}

struct Rig {
    r: Router,
    /// The cursor as the OS reports it, clamped to `bounds`.
    at: Point,
    bounds: Rect,
    now: Micros,
    /// Drive with another device's mouse instead of this one's.
    remote: bool,
}

/// One square screen here (1000 native units = 200 plane units) plus `others`.
fn rig_with(os: Os, level: CrossingResistance, gap: bool, remote: bool, others: Vec<ScreenPlacement>) -> Rig {
    let mut displays = vec![display("main", MAIN)];
    displays.extend(
        others
            .iter()
            .filter(|s| s.id.device == ME)
            .map(|s| display(&s.id.display, s.local)),
    );
    let peers: std::collections::BTreeSet<_> = others.iter().map(|s| s.id.device).filter(|d| *d != ME).collect();
    let mut layout = Layout {
        screens: vec![placement(ME, "main", MAIN, Rect::new(0., 0., 200., 200.))],
        ..Default::default()
    };
    layout.screens.extend(others);
    layout.settings.gap_travel = gap;
    layout.settings.crossing_resistance = level;
    let cfg = RouterConfig::new(
        oink_foundation::session::Boot {
            device_id: ME,
            nonce: [1; 16],
        },
        "local",
        os,
    );
    let mut r = Router::new(cfg, Arc::new(TopologyLayout::from_layout(&layout, &Default::default())));
    r.set_local_displays(displays);
    for peer in peers.into_iter().chain([MOUSE]) {
        r.test_connect(peer, 0);
        r.peers.get_mut(&peer).unwrap().focus_ready = true;
    }
    r.set_game_mode(GameMode::Off);
    let mut rig = Rig {
        r,
        at: Point::new(0., 0.),
        bounds: MAIN,
        now: 1_000_000,
        remote,
    };
    rig.place(EDGE, 500.);
    rig
}

fn rig(os: Os, level: CrossingResistance, gap: f64, remote: bool) -> Rig {
    let right = placement(RIGHT, "screen", MAIN, Rect::new(200. + gap, 0., 200., 200.));
    rig_with(os, level, gap > 0., remote, vec![right])
}

impl Rig {
    fn place(&mut self, x: f64, y: f64) {
        self.at = Point::new(x, y);
        self.r.set_cursor(self.at);
        self.r.drain_outputs();
    }

    /// The pointer no longer belongs to one of this device's screens.
    fn left(&self) -> bool {
        self.r.focus().holder != ME || self.r.pointer_in_gap()
    }

    /// One 10 ms step in native units; true once the pointer has left.
    fn step(&mut self, dx: f64, dy: f64) -> bool {
        self.now += TICK;
        if self.remote {
            let screen = self.r.pointer.clone().unwrap().screen;
            let scale = self.r.layout.reference_per_native_unit(&screen).unwrap();
            self.r.remote_motion(MOUSE, dx * scale, dy * scale, self.now);
            self.at = self.r.pointer.clone().unwrap().local;
        } else {
            self.at = Point::new(
                (self.at.x + dx).clamp(self.bounds.x, self.bounds.right() - 0.02),
                (self.at.y + dy).clamp(self.bounds.y, self.bounds.bottom() - 0.02),
            );
            self.r.local_motion(dx, dy, Some(self.at), self.now);
        }
        self.r.drain_outputs();
        self.left()
    }

    /// Distance pushed right, in steps of `dx`, before the pointer leaves.
    fn push_out(&mut self, dx: f64) -> f64 {
        for i in 1..=2000 {
            if self.step(dx, 0.) {
                return dx * f64::from(i);
            }
        }
        panic!("never left");
    }
}

/// Every combination the level must treat alike.
fn cases() -> Vec<(Os, f64, bool)> {
    let mut all = Vec::new();
    for os in [Os::MacOS, Os::Windows] {
        for gap in [0., 20.] {
            for remote in [false, true] {
                all.push((os, gap, remote));
            }
        }
    }
    all
}

fn protect_right(r: &mut Router) {
    r.set_edge_resistance_regions(vec![EdgeResistanceRegion {
        display: "main".into(),
        edges: vec![ScreenEdge::Right],
        corners: vec![],
    }]);
}

#[test]
fn off_leaves_at_once_and_high_needs_three_slow_medium_pushes_at_any_speed() {
    for (os, gap, remote) in cases() {
        let case = format!("{os:?} gap={gap} remote={remote}");
        assert_eq!(rig(os, Off, gap, remote).push_out(2.), 2., "{case}");
        // Slow pushes meet the depth limit, fast ones the energy rule.
        for dx in [2., 6., 20.] {
            let medium = rig(os, Medium, gap, remote).push_out(dx);
            let high = rig(os, High, gap, remote).push_out(dx);
            if dx == 2. {
                assert!((DOCK..=DOCK + 4.).contains(&medium), "{case}: {medium}");
                assert!((high - medium * 3.).abs() <= dx * 3., "{case}: {medium} then {high}");
            } else {
                // Above the pace only time counts: about 0.8 s, one step per 10 ms.
                let steps = high / dx;
                assert!((70.0..=84.0).contains(&steps), "{case} dx={dx}: {steps} steps");
            }
        }
    }
}

#[test]
fn both_directions_use_the_level_of_the_shared_layout() {
    use super::trigger_tests::{SOURCE, owners, setup};
    use oink_display::layout::SpeedMode;
    for back in [false, true] {
        // One layout on both devices; only the router whose screen is left differs.
        let pushes = |level| {
            let (mut r, mut layout) = setup(back, false, SpeedMode::Physical);
            layout.settings.crossing_resistance = level;
            let owners = owners(SpeedMode::Physical);
            r.set_layout(Arc::new(TopologyLayout::from_layout(&layout, &owners)));
            let (x, step) = if back { (0.5, -0.2) } else { (999., 0.2) };
            r.set_cursor(Point::new(x, 500.));
            let mut count = 0;
            while r.focus().holder == r.me() {
                count += 1;
                assert!(count < 2000, "back={back} {level:?}");
                r.remote_motion(SOURCE, step / 686., 0., count * TICK);
            }
            count
        };
        assert_eq!(pushes(Off), 1, "back={back}");
        let medium = pushes(Medium);
        assert!(medium > 10, "back={back}: {medium}");
        assert!(pushes(High) > medium * 2, "back={back}");
    }
}

#[test]
fn a_flick_leaves_at_medium_but_not_at_high() {
    for (os, gap, remote) in cases() {
        for (level, leaves) in [(Medium, true), (High, false)] {
            let mut rig = rig(os, level, gap, remote);
            // 0.12 s at more than four diagonals per second: half a screen past the edge.
            let left = (0..12).any(|_| rig.step(60., 0.));
            assert_eq!(left, leaves, "{os:?} gap={gap} remote={remote} {level:?}");
        }
    }
}

#[test]
fn medium_equals_the_dock_edge_and_protected_edges_do_not_stack() {
    for (_, gap, remote) in cases().into_iter().filter(|(os, ..)| *os == Os::MacOS) {
        for dx in [2., 20.] {
            let mut dock = rig(Os::MacOS, Off, gap, remote);
            protect_right(&mut dock.r);
            let dock = dock.push_out(dx);
            for level in [Medium, High] {
                let plain = rig(Os::MacOS, level, gap, remote).push_out(dx);
                let mut both = rig(Os::MacOS, level, gap, remote);
                protect_right(&mut both.r);
                // A locked destination protects the same channel a third time.
                both.r.input_message(
                    RIGHT,
                    Message::Control(ControlMsg::EntryProtection {
                        state: crate::control::EntryProtection {
                            locked: true,
                            ..Default::default()
                        },
                    }),
                    1,
                );
                assert_eq!(both.push_out(dx), plain, "gap={gap} remote={remote} {level:?}");
                if level == Medium {
                    assert_eq!(plain, dock);
                } else if dx == 2. {
                    assert!((plain - dock * 3.).abs() <= dx * 3., "{dock} then {plain}");
                }
            }
        }
    }
}

/// Everything that resists without the group's level, on the right edge.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Source {
    Dock,
    HotCorner,
    LockedTarget,
    GameTarget,
    ConfinedTarget,
    ManualRule,
}

fn resisted_by(source: Source, level: CrossingResistance, gap: f64, remote: bool) -> Rig {
    // The platform regions exist only on a Mac; the others must not depend on it.
    let os = if matches!(source, Source::Dock | Source::HotCorner) {
        Os::MacOS
    } else {
        Os::Windows
    };
    let mut rig = rig(os, level, gap, remote);
    let protect = |r: &mut Router, state: crate::control::EntryProtection| {
        r.input_message(RIGHT, Message::Control(ControlMsg::EntryProtection { state }), 1);
    };
    match source {
        Source::Dock => protect_right(&mut rig.r),
        Source::HotCorner => {
            rig.r.set_edge_resistance_regions(vec![EdgeResistanceRegion {
                display: "main".into(),
                edges: vec![],
                corners: vec![ScreenCorner::TopRight],
            }]);
            rig.place(EDGE, 3.);
        }
        Source::LockedTarget => protect(
            &mut rig.r,
            crate::control::EntryProtection {
                locked: true,
                ..Default::default()
            },
        ),
        Source::GameTarget => protect(
            &mut rig.r,
            crate::control::EntryProtection {
                game: true,
                ..Default::default()
            },
        ),
        Source::ConfinedTarget => protect(
            &mut rig.r,
            crate::control::EntryProtection {
                passive_displays: vec!["screen".into()],
                ..Default::default()
            },
        ),
        Source::ManualRule => {
            rig.r.cfg.settings.damping.rules = vec![DampingRule {
                segment: DampingSegment {
                    source: None,
                    target: None,
                    display: None,
                    edge: ScreenEdge::Right,
                    start: 0.,
                    end: 1.,
                },
                profile: DampingProfile::default(),
            }];
        }
    }
    rig
}

#[test]
fn every_source_takes_the_strongest_level_and_yields_to_two_hits_or_escape() {
    use Source::*;
    for source in [Dock, HotCorner, LockedTarget, GameTarget, ConfinedTarget, ManualRule] {
        for (gap, remote) in [(0., false), (0., true), (20., false), (20., true)] {
            if source == ManualRule && gap > 0. {
                continue; // Manual rules never made a gap departure resist.
            }
            for level in [Off, Medium, High] {
                let case = format!("{source:?} {level:?} gap={gap} remote={remote}");
                let rig = || resisted_by(source, level, gap, remote);
                // A manual rule replaces the level; the others never fall below Medium.
                let times = if level == High && source != ManualRule { 3. } else { 1. };
                let pushed = rig().push_out(2.);
                assert!((DOCK * times..=DOCK * times + 6.).contains(&pushed), "{case}: {pushed}");

                let mut hits = rig();
                assert!(!hits.step(4., 0.), "{case}");
                assert!(!hits.step(-30., 0.), "{case}");
                assert!(hits.step(40., 0.), "second hit: {case}");
                assert!(hits.r.edge_hit.is_none(), "{case}");

                let mut late = rig();
                assert!(!late.step(4., 0.), "{case}");
                assert!(!late.step(-30., 0.), "{case}");
                late.now += 600_000;
                assert!(!late.step(40., 0.), "too late to be a second hit: {case}");

                let mut escape = rig();
                assert!(!escape.step(4., 0.), "{case}");
                let held = Message::Control(ControlMsg::LockEscape { held: true });
                escape.r.input_message(MOUSE, held, escape.now);
                assert!(escape.step(1., 0.), "escape: {case}");
            }
        }
    }
}

#[test]
fn an_edge_without_any_resistance_stays_immediate_and_untracked_when_off() {
    // The menu bar's edge has no resistance of its own: only a level adds one.
    let above = || vec![placement(RIGHT, "screen", MAIN, Rect::new(0., -200., 200., 200.))];
    for remote in [false, true] {
        for level in [Off, Medium] {
            let mut rig = rig_with(Os::MacOS, level, false, remote, above());
            protect_right(&mut rig.r);
            rig.place(500., 0.);
            assert_eq!(rig.step(0., -2.), level == Off, "{level:?} remote={remote}");
            assert_eq!(rig.r.edge_hit.is_none(), level == Off);
            assert_eq!(rig.r.resistance.is_none(), level == Off);
        }
    }
}

#[test]
fn hitting_the_edge_twice_leaves_at_every_level() {
    for (os, gap, remote) in cases() {
        for level in [Medium, High] {
            let mut rig = rig(os, level, gap, remote);
            let case = format!("{os:?} gap={gap} remote={remote} {level:?}");
            assert!(!rig.step(4., 0.), "{case}");
            assert!(!rig.step(4., 0.), "{case}");
            assert!(!rig.step(-30., 0.), "{case}");
            assert!(!rig.step(25., 0.), "still short of the edge: {case}");
            assert!(rig.step(15., 0.), "second hit: {case}");
            assert!(rig.r.edge_hit.is_none() && rig.r.resistance.is_none(), "{case}");
        }
    }
}

#[test]
fn the_second_hit_must_follow_within_half_a_second_of_leaving_the_edge() {
    for (pause, leaves) in [(500_000, true), (500_001, false)] {
        let mut rig = rig(Os::MacOS, Medium, 0., false);
        assert!(!rig.step(4., 0.));
        let hit = rig.now;
        assert!(!rig.step(-30., 0.));
        rig.now = hit + pause - TICK;
        assert_eq!(rig.step(40., 0.), leaves, "pause={pause}");
        if !leaves {
            // The late hit starts over as a first one.
            assert!(!rig.step(-30., 0.));
            assert!(rig.step(40., 0.));
        }
    }
    // A long first push counts from when it ended, not from when it began.
    let mut rig = rig(Os::MacOS, High, 0., false);
    for _ in 0..100 {
        assert!(!rig.step(1., 0.));
    }
    assert!(!rig.step(-30., 0.));
    assert!(rig.step(40., 0.));
}

#[test]
fn one_long_push_jitter_and_sliding_along_the_edge_are_not_two_hits() {
    for remote in [false, true] {
        // One long push with pauses.
        let mut long = rig(Os::MacOS, Medium, 0., remote);
        for _ in 0..50 {
            assert!(!long.step(2., 0.));
            long.now += 200_000;
        }
        // A trembling hand on the edge.
        let mut jitter = rig(Os::MacOS, Medium, 0., remote);
        for _ in 0..300 {
            assert!(!jitter.step(3., 0.));
            assert!(!jitter.step(-3., 0.));
        }
        // Following a scroll bar, drifting up to 10 units inward and back.
        let mut slide = rig(Os::MacOS, Medium, 0., remote);
        slide.place(EDGE, 100.);
        for _ in 0..40 {
            assert!(!slide.step(1., 5.));
            assert!(!slide.step(-10., 5.));
            assert!(!slide.step(10., 5.));
        }
    }
}

#[test]
fn hits_on_another_edge_from_another_mouse_or_before_a_change_do_not_count() {
    let screens = || {
        vec![
            placement(RIGHT, "screen", MAIN, Rect::new(200., 0., 200., 200.)),
            placement(BELOW, "screen", MAIN, Rect::new(0., 200., 200., 200.)),
        ]
    };
    let mut other_edge = rig_with(Os::MacOS, Medium, false, false, screens());
    other_edge.place(EDGE, 980.);
    assert!(!other_edge.step(4., 0.));
    assert!(!other_edge.step(-30., 0.));
    assert!(!other_edge.step(0., 40.), "right, then bottom");
    assert!(!other_edge.step(0., -30.));
    assert!(other_edge.step(0., 40.), "bottom twice");
    assert_eq!(other_edge.r.focus().holder, BELOW);

    let mut other_mouse = rig(Os::MacOS, Medium, 0., false);
    assert!(!other_mouse.step(4., 0.));
    assert!(!other_mouse.step(-30., 0.));
    other_mouse.remote = true;
    assert!(!other_mouse.step(40., 0.));

    for change in 0..3 {
        let mut rig = rig(Os::MacOS, Medium, 0., false);
        assert!(!rig.step(4., 0.));
        assert!(!rig.step(-30., 0.));
        match change {
            0 => rig.r.set_settings(rig.r.config().settings.clone()),
            1 => {
                rig.r.set_paused(true);
                rig.r.set_paused(false);
            }
            _ => {
                // Moving with a button held is a drag, not half of a double hit.
                rig.r.local_button(MouseButton::Left, true);
                assert!(!rig.step(-5., 0.));
                rig.r.local_button(MouseButton::Left, false);
            }
        }
        assert!(rig.r.edge_hit.is_none(), "change={change}");
        rig.r.peers.get_mut(&RIGHT).unwrap().focus_ready = true;
        assert!(!rig.step(45., 0.), "change={change}");
    }
}

#[test]
fn holding_escape_leaves_at_once_and_releasing_it_restores_the_full_push() {
    for (os, gap, remote) in cases() {
        for remote_keyboard in [false, true] {
            let mut rig = rig(os, High, gap, remote);
            rig.r.set_hotkeys(vec![HotkeyBinding {
                chord: crate::Chord {
                    mods: Mods::NONE,
                    key: KeyCode::LEFT_ALT,
                },
                action: "lock_escape".into(),
            }]);
            let escape = |Rig { r, now, .. }: &mut Rig, held: bool| {
                if remote_keyboard {
                    r.input_message(MOUSE, Message::Control(ControlMsg::LockEscape { held }), *now);
                } else {
                    r.on_local_event(
                        &CapturedEvent {
                            time_us: *now,
                            physical: true,
                            source: SourceKind::Keyboard,
                            cursor: None,
                            event: InputEvent::Key {
                                code: KeyCode::LEFT_ALT,
                                pressed: held,
                            },
                        },
                        *now,
                    );
                }
            };
            let case = format!("{os:?} gap={gap} remote={remote} remote_keyboard={remote_keyboard}");
            for _ in 0..100 {
                assert!(!rig.step(2., 0.), "{case}");
            }
            escape(&mut rig, true);
            escape(&mut rig, false);
            for _ in 0..100 {
                assert!(!rig.step(2., 0.), "an earlier push must not carry over: {case}");
            }
            escape(&mut rig, true);
            assert!(rig.step(1., 0.), "{case}");
        }
    }
}

#[test]
fn screens_of_this_device_never_resist_each_other() {
    let second = Rect::new(1000., 0., 1000., 1000.);
    for remote in [false, true] {
        for gap in [0., 20.] {
            let screens = vec![
                placement(ME, "second", second, Rect::new(200. + gap, 0., 200., 200.)),
                placement(RIGHT, "screen", MAIN, Rect::new(400. + gap * 2., 0., 200., 200.)),
            ];
            let mut rig = rig_with(Os::MacOS, High, gap > 0., remote, screens);
            // The OS moves its own mouse across the seam.
            rig.bounds = Rect::new(0., 0., 2000., 1000.);
            rig.step(2., 0.);
            assert_eq!(rig.r.focus().holder, ME);
            if remote && gap > 0. {
                assert!(rig.r.pointer_in_gap());
            } else {
                assert_eq!(rig.r.pointer.as_ref().unwrap().screen.display, "second");
            }
            assert!(rig.r.edge_hit.is_none());
            // The far screen's outer edge does lead to another device.
            rig.r.gap_cancel();
            rig.place(1999.98, 500.);
            assert!(!rig.step(2., 0.), "gap={gap} remote={remote}");
            assert!(rig.r.edge_hit.is_some());
        }
    }
}

#[test]
fn an_edge_that_faces_no_screen_accumulates_across_native_cursor_readbacks() {
    // The taller neighbour leaves open space below this screen. macOS reports the parked
    // cursor on the last point, not where it was sent, before every remote packet.
    let taller = placement(RIGHT, "screen", MAIN, Rect::new(220., 0., 200., 300.));
    let mut rig = rig_with(Os::MacOS, Medium, true, true, vec![taller]);
    rig.place(500., EDGE);
    let mut pushed = 0.;
    while !rig.step(0., 2.) {
        pushed += 2.;
        assert!(pushed < 2. * DOCK, "pressure was lost to the readback");
        assert!(rig.r.reconcile_target_cursor(Point::new(500., 999.)));
    }
    assert!((DOCK..=DOCK + 4.).contains(&(pushed + 2.)), "{pushed}");
}

#[test]
fn a_gap_keeps_its_distance_once_the_edge_is_passed() {
    for remote in [false, true] {
        let steps_to_land = |level| {
            let mut rig = rig(Os::MacOS, level, 20., remote);
            rig.push_out(12.);
            let mut steps = 1;
            while rig.r.focus().holder == ME {
                rig.step(12., 0.);
                steps += 1;
                assert!(steps < 100);
            }
            steps
        };
        let plain = steps_to_land(Off);
        assert_eq!(plain, 9, "100 native units of gap");
        assert_eq!(steps_to_land(Medium), plain, "remote={remote}");
        assert_eq!(steps_to_land(High), plain, "remote={remote}");
    }
}

#[test]
fn tangential_motion_at_a_corner_builds_no_pressure() {
    for remote in [false, true] {
        let screens = vec![
            placement(RIGHT, "screen", MAIN, Rect::new(200., 0., 200., 200.)),
            placement(BELOW, "screen", MAIN, Rect::new(0., 200., 200., 200.)),
        ];
        let mut rig = rig_with(Os::MacOS, Medium, false, remote, screens);
        rig.place(EDGE, 990.);
        // Up and down the right edge without reaching the bottom one.
        for _ in 0..200 {
            assert!(!rig.step(0., -8.));
            assert!(!rig.step(0., 8.));
        }
        assert!(rig.r.edge_hit.is_none());
        let pushed = rig.push_out(2.);
        assert!((DOCK..=DOCK + 4.).contains(&pushed), "remote={remote}: {pushed}");
        assert_eq!(rig.r.focus().holder, RIGHT);
    }
}

#[test]
fn buttons_shortcuts_game_mode_and_a_local_mouse_ignore_the_level() {
    // A held button blocks the edge as before; the push does not count towards leaving.
    let mut held = rig(Os::MacOS, Medium, 0., false);
    held.r.local_button(MouseButton::Left, true);
    for _ in 0..100 {
        assert!(!held.step(4., 0.));
    }
    assert!(held.r.resistance.is_none() && held.r.edge_hit.is_none());

    // Where buttons may cross, a drag does so without the level's push.
    let mut allow = rig(Os::MacOS, High, 0., false);
    allow.r.cfg.settings.button_handoff = ButtonHandoff::Allow;
    allow.r.local_button(MouseButton::Left, true);
    assert!(allow.step(2., 0.));

    let mut shortcut = rig(Os::MacOS, High, 0., false);
    shortcut.r.move_pointer_to(RIGHT).unwrap();
    assert_eq!(shortcut.r.focus().holder, RIGHT);

    let mut game = rig(Os::MacOS, Medium, 0., false);
    assert!(!game.step(4., 0.));
    game.r.set_game_mode(GameMode::On);
    assert!(game.r.edge_hit.is_none());
    for _ in 0..100 {
        assert!(!game.step(4., 0.));
    }
    assert!(game.r.resistance.is_none() && game.r.edge_hit.is_none());

    let mut local = rig(Os::MacOS, Medium, 0., false);
    let mut settings = local.r.config().settings.clone();
    settings.mouse_mode = InputMode::Local;
    local.r.set_settings(settings);
    for _ in 0..100 {
        assert!(!local.step(4., 0.));
    }
    assert!(local.r.resistance.is_none() && local.r.edge_hit.is_none());
}

#[test]
fn a_manual_rule_replaces_the_level_on_its_segment() {
    let mut rig = rig(Os::Windows, High, 0., false);
    rig.r.cfg.settings.damping = DampingConfig {
        rules: vec![DampingRule {
            segment: DampingSegment {
                source: None,
                target: None,
                display: None,
                edge: ScreenEdge::Right,
                start: 0.,
                end: 0.4,
            },
            profile: DampingProfile::DepthOnly { depth: 0. },
        }],
        ..Default::default()
    };
    assert!(!rig.step(2., 0.), "outside the segment the level applies");
    rig.place(EDGE, 200.);
    assert!(rig.step(2., 0.));
}
