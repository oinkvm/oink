//! Corner block decisions in the router, for native and forwarded input.
use super::trigger_tests::{A, B, SOURCE, owners, setup};
use super::*;
use crate::display_layout::TopologyLayout;
use oink_display::layout::{Layout, SpeedMode};

/// A's right edge leads to B from native y 250; 60 % closes 0–300 and 700–1000.
const BLOCKED_Y: f64 = 275.;
const OPEN_Y: f64 = 350.;
/// Hand motion for `OPEN_Y - BLOCKED_Y`: five native units per 1/686, gain 2.
const SLIDE: f64 = (OPEN_Y - BLOCKED_Y) / 5. / 2. / 686.;

fn block(r: &mut Router, layout: &mut Layout, device: DeviceId, percent: u8) {
    layout.set_corner_block(device, percent);
    r.set_layout(Arc::new(TopologyLayout::from_layout(
        layout,
        &owners(SpeedMode::Physical),
    )));
}

fn left(r: &Router) -> bool {
    r.focus().holder != r.me() || r.pointer_in_gap()
}

#[test]
fn a_blocked_corner_holds_the_pointer_and_sliding_out_leaves_at_once() {
    for gap in [false, true] {
        for remote in [false, true] {
            let (mut r, mut l) = setup(false, gap, SpeedMode::Physical);
            block(&mut r, &mut l, A, 60);
            r.set_cursor(Point::new(999., BLOCKED_Y));
            let push = |r: &mut Router, y: f64, now| {
                if remote {
                    r.remote_motion(SOURCE, 5. / 686., 0., now);
                } else {
                    r.local_motion(25., 0., Some(Point::new(999., y)), now);
                }
            };
            for now in 1..20 {
                push(&mut r, BLOCKED_Y, now);
                assert!(!left(&r), "gap={gap} remote={remote}");
                assert!(r.resistance.is_none(), "a blocked push must not collect resistance");
            }
            if remote {
                r.remote_motion(SOURCE, 0., SLIDE, 20);
            }
            push(&mut r, OPEN_Y, 21);
            assert!(left(&r), "gap={gap} remote={remote}");
        }
    }
}

#[test]
fn a_fully_blocked_device_is_left_only_by_an_explicit_move() {
    for gap in [false, true] {
        let (mut r, mut l) = setup(false, gap, SpeedMode::Physical);
        block(&mut r, &mut l, A, 100);
        for (now, y) in [(1, 5.), (2, 500.), (3, 995.)] {
            r.set_cursor(Point::new(999., y));
            r.local_motion(200., 0., Some(Point::new(999., y)), now);
            r.remote_motion(SOURCE, 40. / 686., 0., now);
            assert!(!left(&r), "y={y}");
        }
        r.move_pointer_to(B).unwrap();
        assert_eq!(r.focus().holder, B);
    }
}

#[test]
fn another_device_enters_a_blocked_stretch_as_usual() {
    let (mut r, mut l) = setup(true, false, SpeedMode::Physical);
    block(&mut r, &mut l, A, 100);
    // B's left edge at native y 50 faces A's right edge at y 300, blocked for A.
    r.set_cursor(Point::new(0.5, 50.));
    r.remote_motion(SOURCE, -5. / 686., 0., 1);
    assert_eq!(r.focus().holder, A);
}

#[test]
fn a_blocked_push_leaves_no_progress_for_the_open_part() {
    use crate::damping::{DampingConfig, DampingProfile, DampingRule, DampingSegment};
    let (mut r, mut l) = setup(false, false, SpeedMode::Physical);
    block(&mut r, &mut l, A, 60);
    r.cfg.settings.damping = DampingConfig {
        rules: vec![DampingRule {
            segment: DampingSegment {
                source: None,
                target: None,
                display: None,
                edge: oink_foundation::input::ScreenEdge::Right,
                start: 0.,
                end: 1.,
            },
            profile: DampingProfile::default(),
        }],
        ..Default::default()
    };
    r.set_cursor(Point::new(999., BLOCKED_Y));
    for now in 1..100 {
        r.remote_motion(SOURCE, 5. / 686., 0., now);
    }
    assert!(r.resistance.is_none());
    assert!(r.edge_hit.is_none(), "a blocked push is not the first of two hits");
    r.remote_motion(SOURCE, 0., SLIDE, 100);
    r.remote_motion(SOURCE, 0.2 / 686., 0., 101);
    assert_eq!(r.focus().holder, A, "the open edge starts its own resistance");
}

#[test]
fn a_held_drag_is_not_offered_from_a_blocked_corner() {
    for (y, state) in [(BLOCKED_Y, "idle"), (OPEN_Y, "probing")] {
        let (mut r, mut l) = setup(false, false, SpeedMode::Physical);
        block(&mut r, &mut l, A, 60);
        r.set_dnd_available(true);
        r.test_message(B, Message::Dnd(crate::dnd::DndMsg::Caps { enabled: true }), 0);
        r.set_cursor(Point::new(999., y));
        r.local_button(MouseButton::Left, true);
        r.local_motion(100., 0., Some(Point::new(999., y)), 1);
        assert_eq!(r.dnd_state_name(), state, "y={y}");
        assert_eq!(r.focus().holder, A);
    }
}

#[test]
fn a_cursor_placed_in_a_blocked_corner_does_not_leave_from_its_last_position() {
    for gap in [false, true] {
        let (mut r, mut l) = setup(false, gap, SpeedMode::Physical);
        block(&mut r, &mut l, A, 60);
        // The last known position is on the open part; an application then puts
        // the cursor on the blocked part, or into the middle of the screen.
        for at in [Point::new(999., BLOCKED_Y), Point::new(500., 500.)] {
            r.set_cursor(Point::new(999., OPEN_Y));
            r.local_motion(25., 0., Some(at), 1);
            assert!(!left(&r), "gap={gap} at={at:?}");
            assert_eq!(r.local_pointer(), Some(at));
        }
    }
}

#[test]
fn a_large_diagonal_step_is_judged_where_it_meets_the_edge() {
    // (last position, step): the path meets the right edge at the given height.
    let blocked = [((960., 320.), (80., -80.), 280.), ((999., BLOCKED_Y), (25., 75.), 278.)];
    let open = [((960., 260.), (80., 160.), 340.), ((960., 420.), (80., -80.), 380.)];
    for gap in [false, true] {
        for remote in [false, true] {
            // Stitched native motion uses the position the system reports after the
            // step, which has already slid along the edge.
            for (from, step, height, leaves) in blocked
                .iter()
                .map(|(from, step, y)| (*from, *step, *y, !gap && !remote && from.1 + step.1 >= 300.))
                .chain(open.iter().map(|(from, step, y)| (*from, *step, *y, true)))
            {
                let (mut r, mut l) = setup(false, gap, SpeedMode::Physical);
                block(&mut r, &mut l, A, 60);
                r.set_cursor(Point::new(from.0, from.1));
                if remote {
                    r.remote_motion(SOURCE, step.0 / 10. / 686., step.1 / 10. / 686., 1);
                } else {
                    let to = Point::new((from.0 + step.0).min(999.), from.1 + step.1);
                    r.local_motion(step.0, step.1, Some(to), 1);
                }
                assert_eq!(
                    left(&r),
                    leaves,
                    "gap={gap} remote={remote} from={from:?} step={step:?}, edge at {height}"
                );
            }
        }
    }
}
