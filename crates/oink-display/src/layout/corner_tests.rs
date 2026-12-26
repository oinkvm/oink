//! Corner blocks: departures to another device only, decided per screen edge.
use super::*;
use crate::projection::{BlockedSpan, blocked_spans};

const A: DeviceId = DeviceId([1; 32]);
const B: DeviceId = DeviceId([2; 32]);

/// 1000 native units per plane unit.
fn screen(device: DeviceId, key: &str, rect: Rect) -> ScreenPlacement {
    ScreenPlacement {
        id: ScreenId::new(device, key),
        name: key.into(),
        local: Rect::new(rect.x * 1000.0, rect.y * 1000.0, rect.w * 1000.0, rect.h * 1000.0),
        rect,
        size_source: SizeSource::Manual,
        primary: true,
        builtin: false,
        device_hidden: false,
        screen_hidden: false,
        device_visibility_known: false,
        screen_visibility_known: false,
    }
}

/// `a1 | a2 | b`, each one plane unit wide and high.
fn row(percent: u8) -> Layout {
    let mut layout = Layout {
        screens: vec![
            screen(A, "a1", Rect::new(0.0, 0.0, 1.0, 1.0)),
            screen(A, "a2", Rect::new(1.0, 0.0, 1.0, 1.0)),
            screen(B, "b", Rect::new(2.0, 0.0, 1.0, 1.0)),
        ],
        ..Default::default()
    };
    layout.set_corner_block(A, percent);
    layout
}

/// Push right out of `key` at native height `y`; the screen reached, if any.
fn push(layout: &Layout, device: DeviceId, key: &str, y: f64, dx: f64) -> Option<String> {
    let topology = layout.topology(&Default::default());
    let id = ScreenId::new(device, key);
    let bounds = topology.screen(&id).unwrap().local;
    let x = if dx > 0.0 { bounds.right() - 0.5 } else { bounds.x + 0.5 };
    topology
        .exit_through_edge(
            &ScreenPos {
                screen: id,
                local: Point::new(x, y),
            },
            (dx, 0.0),
        )
        .map(|to| to.screen.display)
}

#[test]
fn corners_block_departure_and_the_boundary_itself_is_passable() {
    let layout = row(20);
    for (y, reached) in [
        (0.0, None),
        (99.0, None),
        (100.0, Some("b")),
        (500.0, Some("b")),
        (899.0, Some("b")),
        (901.0, None),
        (999.0, None),
    ] {
        assert_eq!(push(&layout, A, "a2", y, 5.0).as_deref(), reached, "y={y}");
    }
    for y in [0.0, 500.0, 999.0] {
        assert_eq!(push(&row(0), A, "a2", y, 5.0).as_deref(), Some("b"));
        assert_eq!(push(&row(100), A, "a2", y, 5.0), None);
    }
}

#[test]
fn entering_and_moving_between_own_screens_ignore_the_block() {
    for percent in [20, 100] {
        let layout = row(percent);
        for y in [0.0, 50.0, 500.0, 999.0] {
            assert_eq!(push(&layout, B, "b", y, -5.0).as_deref(), Some("a2"), "enter at {y}");
            assert_eq!(push(&layout, A, "a1", y, 5.0).as_deref(), Some("a2"));
            assert_eq!(push(&layout, A, "a2", y, -5.0).as_deref(), Some("a1"));
        }
    }
}

#[test]
fn each_screen_measures_its_own_edge() {
    let mut layout = Layout {
        screens: vec![
            screen(A, "short", Rect::new(0.0, 0.0, 1.0, 1.0)),
            screen(A, "tall", Rect::new(0.0, 1.0, 1.0, 2.0)),
            screen(B, "b", Rect::new(1.0, 0.0, 1.0, 3.0)),
        ],
        ..Default::default()
    };
    layout.set_corner_block(A, 20);
    assert_eq!(push(&layout, A, "short", 150.0, 5.0).as_deref(), Some("b"));
    assert_eq!(push(&layout, A, "short", 950.0, 5.0), None);
    assert_eq!(push(&layout, A, "tall", 1150.0, 5.0), None);
    assert_eq!(push(&layout, A, "tall", 1250.0, 5.0).as_deref(), Some("b"));
}

#[test]
fn sliding_out_of_a_blocked_corner_leaves_normally() {
    let topology = row(20).topology(&Default::default());
    let from = ScreenPos {
        screen: ScreenId::new(A, "a2"),
        local: Point::new(1999.5, 10.0),
    };
    let held = topology.step(&from, (0.05, 0.02)).unwrap();
    assert_eq!(held.to.screen.display, "a2");
    assert!(held.blocked_x);
    let slid = topology.step(&held.to, (0.0, 0.2)).unwrap();
    assert_eq!(slid.to.screen.display, "a2");
    let left = topology.step(&slid.to, (0.05, 0.0)).unwrap();
    assert_eq!(left.to.screen.display, "b");
}

#[test]
fn trigger_zones_never_reopen_a_blocked_stretch() {
    let mut layout = Layout {
        screens: vec![
            screen(A, "a", Rect::new(0.0, 0.0, 1.0, 1.0)),
            screen(B, "b", Rect::new(1.0, 0.1, 1.0, 0.8)),
        ],
        ..Default::default()
    };
    layout.settings.endpoint_reach = 50.0 / 686.0;
    layout.settings.portal_snap = 0.0;
    assert_eq!(push(&layout, A, "a", 60.0, 5.0).as_deref(), Some("b"), "near miss");
    for percent in [15, 30, 100] {
        layout.set_corner_block(A, percent);
        assert_eq!(push(&layout, A, "a", 60.0, 5.0), None, "{percent}%");
        let topology = layout.topology(&Default::default());
        let open = open_edge(0.0, 1.0, percent);
        for zone in topology.trigger_zones().iter().filter(|z| z.screen.device == A) {
            let (lo, hi) = open.expect("a fully blocked edge has no trigger zone");
            assert!(zone.from >= lo && zone.to <= hi, "{percent}%: {zone:?}");
        }
    }
}

#[test]
fn walls_turned_off_do_not_extend_a_channel_into_a_blocked_corner() {
    let mut layout = row(20);
    layout.settings.walls = false;
    assert_eq!(push(&layout, A, "a2", 50.0, 5.0), None);
    assert_eq!(push(&layout, A, "a2", 500.0, 5.0).as_deref(), Some("b"));
}

#[test]
fn physical_departures_use_the_same_ranges() {
    let topology = row(20).topology(&Default::default());
    let id = ScreenId::new(A, "a2");
    let right = |y| topology.departure_blocked(&id, Point::new(2.0, y), (0.1, 0.0));
    assert!(right(0.0) && right(0.05) && right(0.95));
    assert!(!right(0.1) && !right(0.5));
    // Moving inward from the same point is not a departure.
    assert!(!topology.departure_blocked(&id, Point::new(2.0, 0.05), (-0.1, 0.0)));
    assert!(!topology.departure_blocked(&ScreenId::new(B, "b"), Point::new(2.0, 0.05), (-0.1, 0.0)));
}

#[test]
fn the_value_is_sorted_clamped_and_forgotten_with_its_device() {
    let mut layout = row(0);
    assert!(layout.corner_blocks.is_empty());
    layout.set_corner_block(B, 30);
    layout.set_corner_block(A, 250);
    assert_eq!(
        layout.corner_blocks[0],
        CornerBlock {
            device: A,
            percent: 100
        }
    );
    assert_eq!(layout.corner_block(B), 30);
    layout.set_corner_block(A, 0);
    assert_eq!(layout.corner_blocks.len(), 1);
    layout.remove_device(B);
    assert!(layout.corner_blocks.is_empty());
}

/// Side, stretch and which ends turn onto a sibling's edge.
fn bands(screens: &[Rect], index: usize, percent: u8) -> Vec<(Side, f64, f64, bool, bool)> {
    blocked_spans(screens, percent)[index]
        .iter()
        .map(|s: &BlockedSpan| (s.side, s.from, s.to, s.turns_from, s.turns_to))
        .collect()
}

#[test]
fn projected_bands_cover_both_ends_of_every_edge() {
    let bounds = [Rect::new(-200.0, 100.0, 200.0, 100.0)];
    assert!(bands(&bounds, 0, 0).is_empty());
    let spans = bands(&bounds, 0, 20);
    assert_eq!(spans.len(), 8);
    for expected in [
        (Side::Top, -200.0, -180.0, false, false),
        (Side::Top, -20.0, 0.0, false, false),
        (Side::Left, 100.0, 110.0, false, false),
        (Side::Left, 190.0, 200.0, false, false),
    ] {
        assert!(spans.contains(&expected), "{expected:?} not in {spans:?}");
    }
    // One stretch per edge: nothing can break in its middle.
    let whole = bands(&bounds, 0, 100);
    assert_eq!(whole.len(), 4);
    assert!(whole.contains(&(Side::Bottom, -200.0, 0.0, false, false)));
}

#[test]
fn projected_bands_skip_the_seam_and_turn_onto_the_sibling() {
    // The left screen starts lower than the right one and ends below it.
    let desktop = [
        Rect::new(0.0, 100.0, 1000.0, 1000.0),
        Rect::new(1000.0, 0.0, 500.0, 900.0),
        // Close, but not touching.
        Rect::new(0.0, -510.0, 900.0, 500.0),
    ];
    let left = bands(&desktop, 0, 100);
    assert!(left.contains(&(Side::Top, 0.0, 1000.0, false, true)), "{left:?}");
    assert!(left.contains(&(Side::Right, 900.0, 1100.0, true, false)), "{left:?}");
    assert!(left.contains(&(Side::Bottom, 0.0, 1000.0, false, false)), "{left:?}");
    assert_eq!(left.len(), 4);
    let right = bands(&desktop, 1, 100);
    assert!(right.contains(&(Side::Left, 0.0, 100.0, false, true)), "{right:?}");
    assert!(
        right.contains(&(Side::Bottom, 1000.0, 1500.0, true, false)),
        "{right:?}"
    );
    // At 10 % the right screen's stretch ends before the joint.
    let right = bands(&desktop, 1, 10);
    assert!(right.contains(&(Side::Left, 0.0, 45.0, false, false)), "{right:?}");
}
