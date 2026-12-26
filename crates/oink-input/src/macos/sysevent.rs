//! Read and synthesize system media/brightness keys and touchpad gesture events.
//!
//! **系统定义事件**（`NX_SYSDEFINED`，CGEvent 类型 14，subtype 8 = `NX_SUBTYPE_AUX_CONTROL_BUTTONS`）：键类型、
//! 按下 / 抬起、重复标志在 `data1` 里（`keymap::AuxKey`）。CGEvent 没有公开的字段读 subtype / data1，
//! 直接读写 CGEvent 私有字段 83 / 149 / 150（subtype / data1 / data2），不进入 AppKit。
//! `+[NSEvent eventWithCGEvent:]` 会处理 Caps Lock 输入源切换，在 tap 线程触发 HIToolbox 主队列断言。
//! 这些字段不能回退到 NSEvent 转换。
//! 原 NSEvent 合成路径于 2026-09-29 实测音量、亮度生效；这里保留相同的 subtype / data1 / data2、
//! flags 与 HID 投递位置。新旧字段于 macOS 26.6.2 / 14.7.8 对照一致；实体媒体键转发另行验收。
//!
//! **手势**：WindowServer 把触摸板识别好的手势作为私有类型的 CGEvent 分发，字段号是私有的
//! （`kCGSEventTypeField` = 55、`kCGEventGestureHIDType` = 110 …；开源的 Mac Mouse Fix 用同样的字段模拟
//! 调度中心与切换 Space，这里只参考它的机制，代码独立编写）：
//! - Dock 轻扫：类型 30（`kCGSEventDockControl`），HID 类型 23（`kIOHIDEventTypeDockSwipe`），
//!   轻扫种类（123、165：1 左右、2 上下、3 捏合）、阶段（132、134：`IOHIDEventPhaseBits`）、累计进度（124，
//!   135 是它的 float32 位）、结束速度（129、130）。macOS 26 及以前在 Dock 控制事件后跟一个类型 29 的手势事件。
//!   三轴都要结合字段 136（invertedFromDevice）解释进度和速度。横竖保留原值和标记。Pinch 在
//!   136=1 时负进度显示桌面；136=0 时负进度打开 Apps。线上统一为正 = 张开、负 = 捏合，
//!   截获按 136 归一化。macOS 27 的 Dock 控制重放需要附带 IOHIDEvent，见 `create_hid_dock_swipe`。
//! - 捏合、旋转、智能缩放：类型 29（`kCGSEventGesture`），HID 类型 8（缩放，113 = 放大量）、5（旋转，
//!   114 = 角度）、22（智能缩放）。
//!
//! 合成的事件都带本项目的注入标记（`kCGEventSourceUserData` = `MAGIC`），截获回调据此跳过。

use std::ffi::c_void;
use std::sync::OnceLock;

use objc2::rc::{Allocated, Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject};
use objc2::{msg_send, sel};
use objc2_core_foundation::CFRetained;
use objc2_core_graphics::{CGEvent, CGEventField, CGEventFlags, CGEventTapLocation, CGEventType};
use objc2_foundation::NSProcessInfo;
use oink_foundation::input::{Gesture, GesturePhase, SwipeAxis};

use super::inject::MAGIC;
use super::keymap::{AuxKey, NX_SUBTYPE_AUX_CONTROL_BUTTONS};
use super::system::find_symbol;

/// CGEvent 类型：系统定义事件。
pub(crate) const TYPE_SYSDEFINED: u32 = 14;
/// CGEvent 类型：手势（`kCGSEventGesture`，= `NSEventTypeGesture`）。
pub(crate) const TYPE_GESTURE: u32 = 29;
/// CGEvent 类型：Dock 控制（`kCGSEventDockControl`）。
pub(crate) const TYPE_DOCK_CONTROL: u32 = 30;

/// 私有字段号（见模块说明）。
mod field {
    pub const EVENT_TYPE: u32 = 55;
    pub const SUBTYPE: u32 = 83;
    pub const DATA1: u32 = 149;
    pub const DATA2: u32 = 150;
    pub const HID_TYPE: u32 = 110;
    pub const ZOOM: u32 = 113;
    pub const ROTATION: u32 = 114;
    pub const SWIPE_MOTION: u32 = 123;
    pub const SWIPE_PROGRESS: u32 = 124;
    pub const SWIPE_EXIT_VX: u32 = 129;
    pub const SWIPE_EXIT_VY: u32 = 130;
    pub const PHASE: u32 = 132;
    pub const SWIPE_PHASE: u32 = 134;
    pub const SWIPE_PROGRESS_F32: u32 = 135;
    pub const SWIPE_INVERTED_FROM_DEVICE: u32 = 136;
    pub const SWIPE_MOTION_2: u32 = 165;
}

/// `IOHIDEventType`。
mod hid_type {
    pub const ROTATION: i64 = 5;
    pub const ZOOM: i64 = 8;
    pub const VELOCITY: u32 = 9;
    pub const ZOOM_TOGGLE: i64 = 22;
    pub const DOCK_SWIPE: i64 = 23;
}

mod hid_field {
    // IOHIDEvent fields use the event type as their high word.
    pub const MOTION: u32 = 0x17_0001;
    pub const PROGRESS: u32 = 0x17_0002;
    pub const FLAVOR: u32 = 0x17_0005;
    pub const VELOCITY_X: u32 = 0x09_0000;
    pub const VELOCITY_Y: u32 = 0x09_0001;
}

const HID_PHASE_SHIFT: u32 = 24;
const DOCK_PRIMARY_FLAVOR: i64 = 3;

unsafe extern "C" {
    fn mach_absolute_time() -> u64;
}

/// `IOHIDEventPhaseBits`。
mod phase_bits {
    pub const BEGAN: i64 = 1;
    pub const CHANGED: i64 = 2;
    pub const ENDED: i64 = 4;
    pub const CANCELLED: i64 = 8;
}

/// 读取系统定义事件里的辅助键（媒体键、亮度键等）。不是 `NX_SUBTYPE_AUX_CONTROL_BUTTONS` 时为 `None`。
pub(crate) fn read_aux_key(ev: &CGEvent) -> Option<AuxKey> {
    // DATA1/DATA2 access asserts for some other system subtypes; always gate first.
    if CGEvent::r#type(Some(ev)).0 != TYPE_SYSDEFINED
        || CGEvent::integer_value_field(Some(ev), CGEventField(field::SUBTYPE))
            != i64::from(NX_SUBTYPE_AUX_CONTROL_BUTTONS)
    {
        return None;
    }
    AuxKey::parse(CGEvent::integer_value_field(Some(ev), CGEventField(field::DATA1)))
}

/// Create without AppKit, including on the injection worker. Keep the same flags/data2 as NSEvent.
fn create_aux_key(key: AuxKey) -> Option<CFRetained<CGEvent>> {
    let ev = CGEvent::new(None)?;
    CGEvent::set_type(Some(&ev), CGEventType(TYPE_SYSDEFINED));
    CGEvent::set_flags(Some(&ev), CGEventFlags(if key.pressed { 0xA00 } else { 0xB00 }));
    for (field, value) in [
        (field::SUBTYPE, i64::from(NX_SUBTYPE_AUX_CONTROL_BUTTONS)),
        (field::DATA1, key.data1()),
        (field::DATA2, -1),
    ] {
        CGEvent::set_integer_value_field(Some(&ev), CGEventField(field), value);
    }
    CGEvent::set_integer_value_field(Some(&ev), CGEventField::EventSourceUserData, MAGIC);
    Some(ev)
}

/// 投递一个辅助键事件（系统像实体键一样处理：调节音量 / 亮度并弹出提示、控制播放）。
pub(crate) fn post_aux_key(key: AuxKey) -> bool {
    post_aux_key_with_flags(key, 0)
}

/// Carry the source modifiers on the system-defined event itself. Injecting modifier
/// keystrokes would disturb the exit device's foreground application. The existing
/// NX subtype/data encoding is unchanged; Option+Shift uses normal CGEvent flags.
pub(crate) fn post_aux_key_with_flags(key: AuxKey, modifiers: u64) -> bool {
    let Some(ev) = create_aux_key(key) else {
        return false;
    };
    CGEvent::set_flags(Some(&ev), CGEventFlags(CGEvent::flags(Some(&ev)).0 | modifiers));
    CGEvent::post(CGEventTapLocation::HIDEventTap, Some(&ev));
    true
}

/// Preserve the native Caps gesture, including its hold interval. HIToolbox owns
/// the long-press transition to ABC + lock and the return to the previous input
/// source when unlocking. Merely setting the IOKit lock leaves Pinyin selected:
/// on macOS 14.7.8 it turns even AlphaShift-tagged A/B/C into lowercase text.
/// A short pair posted only on release also loses this long-press state. Native
/// DOWN/UP restores it without TIS calls, synthetic waits or foreground changes.
/// Ordinary lock mode and source capture remain separate. Verified against the
/// native NX path on macOS 26.6.2; the physical-keyboard reference also enters ABC.
pub(crate) fn post_caps_transition(pressed: bool) -> bool {
    post_aux_key(AuxKey {
        key: 4, // NX_KEYTYPE_CAPS_LOCK, IOKit/hidsystem/ev_keymap.h
        pressed,
        repeat: false,
    })
}

fn phase_from_bits(bits: i64) -> Option<GesturePhase> {
    Some(match bits {
        phase_bits::BEGAN => GesturePhase::Began,
        phase_bits::CHANGED => GesturePhase::Changed,
        phase_bits::ENDED => GesturePhase::Ended,
        phase_bits::CANCELLED => GesturePhase::Cancelled,
        // MayBegin（128，手指放上还没动）与未知的值不上报。
        _ => return None,
    })
}

fn phase_to_bits(p: GesturePhase) -> i64 {
    match p {
        GesturePhase::Began => phase_bits::BEGAN,
        GesturePhase::Changed => phase_bits::CHANGED,
        GesturePhase::Ended => phase_bits::ENDED,
        GesturePhase::Cancelled => phase_bits::CANCELLED,
    }
}

fn swipe_motion(axis: SwipeAxis) -> i64 {
    match axis {
        SwipeAxis::Horizontal => 1,
        SwipeAxis::Vertical => 2,
        SwipeAxis::Pinch => 3,
    }
}

/// 从手势类事件的字段翻译出手势（纯函数：`int` / `dbl` 读字段）。不是能转发的手势时为 `None`
/// （例如只携带触点的手势事件、Dock 控制事件后面的伴随事件、`MayBegin`）。
pub(crate) fn parse_gesture(ty: u32, int: impl Fn(u32) -> i64, dbl: impl Fn(u32) -> f64) -> Option<Gesture> {
    let hid = int(field::HID_TYPE);
    match (ty, hid) {
        (TYPE_DOCK_CONTROL, hid_type::DOCK_SWIPE) => {
            let axis = match int(field::SWIPE_MOTION) {
                1 => SwipeAxis::Horizontal,
                2 => SwipeAxis::Vertical,
                3 => SwipeAxis::Pinch,
                _ => return None,
            };
            let phase = phase_from_bits(int(field::PHASE))?;
            let velocity = if phase.is_end() {
                match axis {
                    SwipeAxis::Vertical => dbl(field::SWIPE_EXIT_VY),
                    _ => dbl(field::SWIPE_EXIT_VX),
                }
            } else {
                0.0
            };
            // SkyLight flips all Dock axes. Only Pinch already has normalized v1
            // values. Keep the other two axes byte-compatible and carry their bit.
            let flags = int(field::SWIPE_INVERTED_FROM_DEVICE);
            let inverted = flags & 1 != 0;
            // Wire convention: positive = spread/show desktop, negative = pinch/Apps.
            let direction = if axis == SwipeAxis::Pinch && flags != 0 {
                -1.0
            } else {
                1.0
            };
            Some(Gesture::DockSwipe {
                axis,
                phase,
                progress: dbl(field::SWIPE_PROGRESS) * direction,
                velocity: velocity * direction,
                inverted: (axis != SwipeAxis::Pinch).then_some(inverted),
            })
        }
        (TYPE_GESTURE, hid_type::ZOOM) => Some(Gesture::Magnify {
            phase: phase_from_bits(int(field::PHASE))?,
            amount: dbl(field::ZOOM),
        }),
        (TYPE_GESTURE, hid_type::ROTATION) => Some(Gesture::Rotate {
            phase: phase_from_bits(int(field::PHASE))?,
            degrees: dbl(field::ROTATION),
        }),
        (TYPE_GESTURE, hid_type::ZOOM_TOGGLE) => Some(Gesture::SmartMagnify),
        _ => None,
    }
}

/// 一个待投递的事件：类型与字段（`true` = 按 double 写）。
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Synth {
    pub ty: u32,
    pub fields: Vec<(u32, f64, bool)>,
}

/// 手势 → 要投递的事件序列（纯函数，单元测试核对字段）。
pub(crate) fn synth_gesture(g: &Gesture) -> Vec<Synth> {
    let i = |f: u32, v: i64| (f, v as f64, false);
    let d = |f: u32, v: f64| (f, v, true);
    match *g {
        Gesture::DockSwipe {
            axis,
            phase,
            progress,
            velocity,
            inverted,
        } => {
            let motion = swipe_motion(axis);
            // Dock interprets pinch progress using field 136. Always synthesize the natural
            // direction form; invert both progress and exit velocity from the wire convention.
            let (progress, velocity) = if axis == SwipeAxis::Pinch {
                (-progress, -velocity)
            } else {
                (progress, velocity)
            };
            let bits = phase_to_bits(phase);
            let mut fields = vec![
                i(field::EVENT_TYPE, i64::from(TYPE_DOCK_CONTROL)),
                i(field::HID_TYPE, hid_type::DOCK_SWIPE),
                i(field::PHASE, bits),
                i(field::SWIPE_PHASE, bits),
                d(field::SWIPE_PROGRESS, progress),
                i(field::SWIPE_PROGRESS_F32, i64::from((progress as f32).to_bits())),
                i(field::SWIPE_MOTION, motion),
                i(field::SWIPE_MOTION_2, motion),
            ];
            // Dock on 26.6.2 interprets progress and 136 as a pair. Retain the
            // source representation for swipes, including explicit false.
            if axis == SwipeAxis::Pinch || inverted.unwrap_or(axis == SwipeAxis::Vertical) {
                fields.push(i(field::SWIPE_INVERTED_FROM_DEVICE, 1));
            }
            if phase.is_end() {
                fields.push(d(field::SWIPE_EXIT_VX, velocity));
                fields.push(d(field::SWIPE_EXIT_VY, velocity));
            }
            vec![
                Synth {
                    ty: TYPE_DOCK_CONTROL,
                    fields,
                },
                Synth {
                    ty: TYPE_GESTURE,
                    fields: vec![i(field::EVENT_TYPE, i64::from(TYPE_GESTURE))],
                },
            ]
        }
        Gesture::Magnify { phase, amount } => vec![Synth {
            ty: TYPE_GESTURE,
            fields: vec![
                i(field::EVENT_TYPE, i64::from(TYPE_GESTURE)),
                i(field::HID_TYPE, hid_type::ZOOM),
                i(field::PHASE, phase_to_bits(phase)),
                d(field::ZOOM, amount),
            ],
        }],
        Gesture::Rotate { phase, degrees } => vec![Synth {
            ty: TYPE_GESTURE,
            fields: vec![
                i(field::EVENT_TYPE, i64::from(TYPE_GESTURE)),
                i(field::HID_TYPE, hid_type::ROTATION),
                i(field::PHASE, phase_to_bits(phase)),
                d(field::ROTATION, degrees),
            ],
        }],
        Gesture::SmartMagnify => vec![Synth {
            ty: TYPE_GESTURE,
            fields: vec![
                i(field::EVENT_TYPE, i64::from(TYPE_GESTURE)),
                i(field::HID_TYPE, hid_type::ZOOM_TOGGLE),
            ],
        }],
    }
}

type AttachHidEvent = unsafe extern "C" fn(&CGEvent, *const c_void);

fn dock_swipe_hid_api() -> Option<(&'static AnyClass, AttachHidEvent)> {
    static API: OnceLock<Option<(&'static AnyClass, AttachHidEvent)>> = OnceLock::new();
    *API.get_or_init(|| {
        let class = AnyClass::get(c"HIDEvent")?;
        for selector in [
            sel!(initWithType:timestamp:senderID:),
            sel!(setOptions:),
            sel!(setIntegerValue:forField:),
            sel!(setDoubleValue:forField:),
            sel!(appendEvent:),
        ] {
            class.instance_method(selector)?;
        }
        let attach = find_symbol(c"SLEventSetIOHIDEvent");
        if attach.is_null() {
            return None;
        }
        // SAFETY: SkyLight exports SLEventSetIOHIDEvent(CGEventRef, IOHIDEventRef).
        Some((class, unsafe {
            std::mem::transmute::<*mut c_void, AttachHidEvent>(attach)
        }))
    })
}

fn new_hid_event(class: &AnyClass, kind: u32, timestamp: u64) -> Option<Retained<AnyObject>> {
    // SAFETY: HIDEvent's initializer is checked in dock_swipe_hid_api. It takes a
    // u32 IOHIDEventType, a u64 Mach timestamp and a u64 sender ID (0 for synthetic).
    unsafe {
        let allocated: Allocated<AnyObject> = msg_send![class, alloc];
        msg_send![allocated, initWithType: kind, timestamp: timestamp, senderID: 0_u64]
    }
}

// On 26.6.2 and 27.2.1 SkyLight copies HID 0x170002 to CG 124, but
// negates it and both velocity components when setting CG 136. WindowManager
// on 27 consumes the attached HID, so copying CG progress (or setting 136 on
// the wrapper) sends the opposite horizontal gesture when natural scrolling
// is enabled. Undo that transform for both axes. Unmarked non-Mac sources
// retain their old convention. Pinch already carries device direction.
fn hid_swipe_sign(axis: SwipeAxis, inverted: Option<bool>) -> f64 {
    if axis != SwipeAxis::Pinch && inverted.unwrap_or(axis == SwipeAxis::Vertical) {
        -1.0
    } else {
        1.0
    }
}

/// WindowManager on macOS 27.2.1 drops a type-30 CGEvent if its attached IOHIDEvent is null.
/// Use a single type-30 wrapper with a DockSwipe payload. The old type-29 companion carries
/// no gesture of its own. Posting delayed terminal frames can terminate a subsequent swipe.
/// The payload has been read back on macOS 26.6.2 and 27.2.1.
fn create_hid_dock_swipe(
    axis: SwipeAxis,
    phase: GesturePhase,
    progress: f64,
    velocity: f64,
    inverted: Option<bool>,
) -> Option<CFRetained<CGEvent>> {
    let (class, attach) = dock_swipe_hid_api()?;
    let direction = hid_swipe_sign(axis, inverted);
    let ev = CGEvent::new(None)?;
    CGEvent::set_type(Some(&ev), CGEventType(TYPE_DOCK_CONTROL));
    autoreleasepool(|_| {
        // SAFETY: mach_absolute_time is callable from the injection worker.
        let timestamp = unsafe { mach_absolute_time() };
        let hid = new_hid_event(class, hid_type::DOCK_SWIPE as u32, timestamp)?;
        // SAFETY: these HIDEvent selectors and their argument widths match the
        // IOKit ABI. The wrapper retains the attached HIDEvent and its child.
        unsafe {
            let options = (phase_to_bits(phase) as u32) << HID_PHASE_SHIFT;
            let _: () = msg_send![&hid, setOptions: options];
            let _: () = msg_send![&hid, setIntegerValue: swipe_motion(axis), forField: hid_field::MOTION];
            let _: () = msg_send![&hid, setIntegerValue: DOCK_PRIMARY_FLAVOR, forField: hid_field::FLAVOR];
            let _: () = msg_send![&hid, setDoubleValue: progress * direction, forField: hid_field::PROGRESS];
            if phase.is_end() {
                let child = new_hid_event(class, hid_type::VELOCITY, timestamp)?;
                let velocity = velocity * direction;
                let _: () = msg_send![&child, setDoubleValue: velocity, forField: hid_field::VELOCITY_X];
                let _: () = msg_send![&child, setDoubleValue: velocity, forField: hid_field::VELOCITY_Y];
                let _: () = msg_send![&hid, appendEvent: &*child];
            }
            attach(&ev, Retained::as_ptr(&hid).cast());
        }
        CGEvent::set_integer_value_field(Some(&ev), CGEventField::EventSourceUserData, MAGIC);
        Some(ev)
    })
}

fn post_gesture_frame(ev: &CGEvent, g: &Gesture, frame: usize) {
    tracing::debug!(
        ?g,
        frame,
        event_type = CGEvent::r#type(Some(ev)).0,
        timestamp_ns = CGEvent::timestamp(Some(ev)),
        "gesture injection: posting native frame (delivery unconfirmed)"
    );
    CGEvent::post(CGEventTapLocation::SessionEventTap, Some(ev));
}

fn uses_hid_dock_swipe() -> bool {
    static HID_DOCK_SWIPE: OnceLock<bool> = OnceLock::new();
    *HID_DOCK_SWIPE.get_or_init(|| NSProcessInfo::processInfo().operatingSystemVersion().majorVersion >= 27)
}

/// 投递合成的手势事件（位置取当前光标，应用内手势发给光标下的窗口）。
pub(crate) fn post_gesture(g: &Gesture) -> bool {
    if let Gesture::DockSwipe {
        axis,
        phase,
        progress,
        velocity,
        inverted,
    } = *g
        && uses_hid_dock_swipe()
    {
        let Some(ev) = create_hid_dock_swipe(axis, phase, progress, velocity, inverted) else {
            tracing::warn!(?g, "gesture injection: could not construct DockSwipe HID event");
            return false;
        };
        post_gesture_frame(&ev, g, 0);
        return true;
    }
    for (frame, s) in synth_gesture(g).into_iter().enumerate() {
        let Some(ev): Option<CFRetained<CGEvent>> = CGEvent::new(None) else {
            tracing::warn!(
                ?g,
                frame,
                "gesture injection: event allocation failed; sequence may be incomplete"
            );
            return false;
        };
        CGEvent::set_type(Some(&ev), CGEventType(s.ty));
        for (f, v, dbl) in s.fields {
            if dbl {
                CGEvent::set_double_value_field(Some(&ev), CGEventField(f), v);
            } else {
                CGEvent::set_integer_value_field(Some(&ev), CGEventField(f), v as i64);
            }
        }
        CGEvent::set_integer_value_field(Some(&ev), CGEventField::EventSourceUserData, MAGIC);
        post_gesture_frame(&ev, g, frame);
    }
    true
}

#[cfg(all(test, debug_assertions))]
mod tests {
    use super::*;
    use objc2_core_foundation::{CFArray, CFType};
    use std::collections::HashMap;
    use std::ptr::NonNull;

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOHIDEventGetType(event: &CFType) -> u32;
        fn IOHIDEventGetPhase(event: &CFType) -> u16;
        fn IOHIDEventGetIntegerValue(event: &CFType, field: u32) -> isize;
        fn IOHIDEventGetDoubleValue(event: &CFType, field: u32) -> f64;
        fn IOHIDEventGetChildren(event: &CFType) -> *const CFArray<CFType>;
    }

    #[test]
    fn dock_swipe_hid_payload_survives_cg_serialization() {
        type CopyHidEvent = unsafe extern "C" fn(&CGEvent) -> *mut CFType;
        let copy = find_symbol(c"CGEventCopyIOHIDEvent");
        if !uses_hid_dock_swipe() && (copy.is_null() || dock_swipe_hid_api().is_none()) {
            return;
        }
        assert!(!copy.is_null());
        // SAFETY: CoreGraphics exports CGEventCopyIOHIDEvent(CGEventRef) -> IOHIDEventRef.
        let copy = unsafe { std::mem::transmute::<*mut c_void, CopyHidEvent>(copy) };

        for (axis, motion, inverted, sign) in [
            (SwipeAxis::Horizontal, 1, None, 1.0),
            (SwipeAxis::Vertical, 2, None, -1.0),
            (SwipeAxis::Pinch, 3, None, 1.0),
            (SwipeAxis::Horizontal, 1, Some(true), -1.0),
            (SwipeAxis::Horizontal, 1, Some(false), 1.0),
            (SwipeAxis::Vertical, 2, Some(true), -1.0),
            (SwipeAxis::Vertical, 2, Some(false), 1.0),
        ] {
            for (phase, bits) in [
                (GesturePhase::Began, 1),
                (GesturePhase::Changed, 2),
                (GesturePhase::Ended, 4),
                (GesturePhase::Cancelled, 8),
            ] {
                let event = create_hid_dock_swipe(axis, phase, 0.5, -2.25, inverted).unwrap();
                assert_eq!(
                    CGEvent::integer_value_field(Some(&event), CGEventField::EventSourceUserData),
                    MAGIC
                );
                let data = CGEvent::new_data(None, Some(&event)).unwrap();
                let restored = CGEvent::from_data(None, Some(&data)).unwrap();
                for event in [&*event, &*restored] {
                    assert_eq!(CGEvent::r#type(Some(event)).0, TYPE_DOCK_CONTROL);
                    // SAFETY: Copy returns an owned IOHIDEvent (a CF object). All child
                    // pointers are borrowed from it and used before it is released.
                    unsafe {
                        let hid = CFRetained::from_raw(NonNull::new(copy(event)).unwrap());
                        assert_eq!(IOHIDEventGetType(&hid), 23);
                        assert_eq!(IOHIDEventGetPhase(&hid), bits);
                        assert_eq!(IOHIDEventGetIntegerValue(&hid, hid_field::MOTION), motion);
                        assert_eq!(IOHIDEventGetIntegerValue(&hid, hid_field::FLAVOR), 3);
                        assert_eq!(IOHIDEventGetDoubleValue(&hid, hid_field::PROGRESS), 0.5 * sign);
                        let children = IOHIDEventGetChildren(&hid).as_ref();
                        let count = children.map_or(0, CFArray::len);
                        assert_eq!(count, usize::from(phase.is_end()));
                        if phase.is_end() {
                            let child = children.unwrap().get(0).unwrap();
                            assert_eq!(IOHIDEventGetType(&child), 9);
                            assert_eq!(IOHIDEventGetDoubleValue(&child, hid_field::VELOCITY_X), -2.25 * sign);
                            assert_eq!(IOHIDEventGetDoubleValue(&child, hid_field::VELOCITY_Y), -2.25 * sign);
                        }
                    }
                }
            }
        }
    }

    // Runs on libtest's worker, with no AppKit main loop and no event posting.
    #[test]
    fn aux_fields_roundtrip_on_background_thread() {
        assert!(!super::super::main_queue::is_main_thread());
        for key in [0, 1, 2, 3, 7, 16, 17, 18, 19, 20, 21, 22, 23, 4, 0xffff] {
            for pressed in [false, true] {
                for repeat in [false, true] {
                    let key = AuxKey { key, pressed, repeat };
                    let ev = create_aux_key(key).unwrap();
                    assert_eq!(read_aux_key(&ev), Some(key));
                    // Even when Command is held in the injector/system state,
                    // brightness must carry only the native NX direction flags.
                    assert_eq!(CGEvent::flags(Some(&ev)).0, if pressed { 0xa00 } else { 0xb00 });
                    assert_eq!(
                        CGEvent::integer_value_field(Some(&ev), CGEventField::EventSourceUserData),
                        MAGIC
                    );
                    assert_eq!(CGEvent::integer_value_field(Some(&ev), CGEventField(field::DATA2)), -1);
                    CGEvent::set_integer_value_field(Some(&ev), CGEventField(field::SUBTYPE), 7);
                    assert_eq!(read_aux_key(&ev), None);
                    CGEvent::set_integer_value_field(Some(&ev), CGEventField(field::SUBTYPE), 8);
                    CGEvent::set_type(Some(&ev), CGEventType::KeyDown);
                    assert_eq!(read_aux_key(&ev), None);
                }
            }
        }
    }

    fn fields_of(s: &Synth) -> (HashMap<u32, i64>, HashMap<u32, f64>) {
        let mut ints = HashMap::new();
        let mut dbls = HashMap::new();
        for &(f, v, d) in &s.fields {
            if d {
                dbls.insert(f, v);
            } else {
                ints.insert(f, v as i64);
            }
        }
        (ints, dbls)
    }

    /// 合成的事件再按截获的规则解析，得到原来的手势（Mac → Mac 重放不失真）。
    #[test]
    fn synthesized_gestures_parse_back() {
        let cases = [
            Gesture::DockSwipe {
                axis: SwipeAxis::Vertical,
                phase: GesturePhase::Changed,
                progress: -0.35,
                velocity: 0.0,
                inverted: Some(true),
            },
            Gesture::DockSwipe {
                axis: SwipeAxis::Horizontal,
                phase: GesturePhase::Ended,
                progress: 0.8,
                velocity: 1.5,
                inverted: Some(false),
            },
            Gesture::DockSwipe {
                axis: SwipeAxis::Pinch,
                phase: GesturePhase::Began,
                progress: 0.0,
                velocity: 0.0,
                inverted: None,
            },
            Gesture::Magnify {
                phase: GesturePhase::Changed,
                amount: 0.05,
            },
            Gesture::Rotate {
                phase: GesturePhase::Ended,
                degrees: -3.5,
            },
            Gesture::SmartMagnify,
        ];
        for g in cases {
            let synth = synth_gesture(&g);
            let (ints, dbls) = fields_of(&synth[0]);
            let parsed = parse_gesture(
                synth[0].ty,
                |f| ints.get(&f).copied().unwrap_or(0),
                |f| dbls.get(&f).copied().unwrap_or(0.0),
            );
            assert_eq!(parsed, Some(g), "{synth:?}");
            // Dock 轻扫后面的伴随事件不是手势（不会重复上报）。
            for extra in &synth[1..] {
                let (ints, dbls) = fields_of(extra);
                assert_eq!(
                    parse_gesture(
                        extra.ty,
                        |f| ints.get(&f).copied().unwrap_or(0),
                        |f| dbls.get(&f).copied().unwrap_or(0.0)
                    ),
                    None
                );
            }
        }
    }

    #[test]
    fn dock_swipe_capture_matches_local_device_on_cg26_and_hid27_targets() {
        // SkyLight on both source versions applies the same transform. Exercise
        // both directions, including the recorded 26 horizontal end magnitude.
        for (source_os, raw, exit_speed) in [(26, -1.00579833984375, -1.09320068359375), (27, 0.625, 1.25)] {
            for axis in [SwipeAxis::Horizontal, SwipeAxis::Vertical] {
                for (source, target) in [(false, false), (false, true), (true, false), (true, true)] {
                    let sign = if source { -1. } else { 1. };
                    for phase in [
                        GesturePhase::Began,
                        GesturePhase::Changed,
                        GesturePhase::Ended,
                        GesturePhase::Cancelled,
                    ] {
                        let speed = if phase.is_end() { exit_speed } else { 0. };
                        let exit = if axis == SwipeAxis::Horizontal {
                            field::SWIPE_EXIT_VX
                        } else {
                            field::SWIPE_EXIT_VY
                        };
                        let captured = parse_gesture(
                            TYPE_DOCK_CONTROL,
                            |f| match f {
                                field::HID_TYPE => hid_type::DOCK_SWIPE,
                                field::SWIPE_MOTION => swipe_motion(axis),
                                field::PHASE => phase_to_bits(phase),
                                field::SWIPE_INVERTED_FROM_DEVICE => i64::from(source),
                                _ => 0,
                            },
                            |f| match f {
                                field::SWIPE_PROGRESS => raw * sign,
                                f if f == exit => speed * sign,
                                _ => 0.,
                            },
                        )
                        .unwrap();
                        let Gesture::DockSwipe {
                            progress,
                            velocity,
                            inverted,
                            ..
                        } = captured
                        else {
                            panic!()
                        };
                        assert_eq!((progress, velocity, inverted), (raw * sign, speed * sign, Some(source)));
                        // 26 Dock uses the progress/136 pair. Compare to a local
                        // gesture encoded with the target's own preference.
                        let (ints, dbls) = fields_of(&synth_gesture(&captured)[0]);
                        let reversed = ints.get(&field::SWIPE_INVERTED_FROM_DEVICE).copied().unwrap_or(0) == 1;
                        let cg = (dbls[&field::SWIPE_PROGRESS], dbls.get(&exit).copied().unwrap_or(0.));
                        let local = if target { (-raw, -speed) } else { (raw, speed) };
                        let equivalent = if reversed == target { cg } else { (-cg.0, -cg.1) };
                        assert_eq!(equivalent, local, "{source_os}→26 {axis:?}");
                        // 27 receives the signed HID values before CG inversion.
                        let hid = hid_swipe_sign(axis, inverted);
                        assert_eq!(
                            (progress * hid, velocity * hid),
                            (raw, speed),
                            "{source_os}→27 {axis:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn pinch_capture_normalizes_both_device_directions() {
        for inverted in [0, 1] {
            for canonical in [-0.7, 0.7] {
                for phase in [
                    GesturePhase::Began,
                    GesturePhase::Changed,
                    GesturePhase::Ended,
                    GesturePhase::Cancelled,
                ] {
                    let direction = if inverted == 1 { -1.0 } else { 1.0 };
                    let ints = HashMap::from([
                        (field::HID_TYPE, hid_type::DOCK_SWIPE),
                        (field::SWIPE_MOTION, 3),
                        (field::PHASE, phase_to_bits(phase)),
                        (field::SWIPE_INVERTED_FROM_DEVICE, inverted),
                    ]);
                    let raw_velocity = canonical * 6.0 * direction;
                    let g = parse_gesture(
                        TYPE_DOCK_CONTROL,
                        |f| ints.get(&f).copied().unwrap_or(0),
                        |f| match f {
                            field::SWIPE_PROGRESS => canonical * direction,
                            field::SWIPE_EXIT_VX => raw_velocity,
                            _ => 0.0,
                        },
                    );
                    assert_eq!(
                        g,
                        Some(Gesture::DockSwipe {
                            axis: SwipeAxis::Pinch,
                            phase,
                            progress: canonical,
                            velocity: if phase.is_end() { canonical * 6.0 } else { 0.0 },
                            inverted: None,
                        })
                    );
                    use crate::win_actions::{GestureMapper, WinAction};
                    let actions = GestureMapper::default().map(&g.unwrap());
                    let expected = if phase == GesturePhase::Ended && canonical < 0.0 {
                        vec![WinAction::Shortcut(vec![oink_foundation::input::KeyCode::LEFT_GUI])]
                    } else {
                        // With no foreground Start/search surface, opening the
                        // pinch is a no-op. Non-ended phases never commit.
                        Vec::new()
                    };
                    assert_eq!(actions, expected);
                }
            }
        }
    }

    #[test]
    fn pinch_replay_uses_natural_direction_with_consistent_progress_and_velocity() {
        for progress in [-0.7, 0.7] {
            for phase in [
                GesturePhase::Began,
                GesturePhase::Changed,
                GesturePhase::Ended,
                GesturePhase::Cancelled,
            ] {
                let velocity = if phase.is_end() { progress * 6.0 } else { 0.0 };
                let g = Gesture::DockSwipe {
                    axis: SwipeAxis::Pinch,
                    phase,
                    progress,
                    velocity,
                    inverted: None,
                };
                let synth = synth_gesture(&g);
                let (ints, dbls) = fields_of(&synth[0]);
                assert_eq!(ints[&field::SWIPE_INVERTED_FROM_DEVICE], 1);
                assert_eq!(dbls[&field::SWIPE_PROGRESS], -progress);
                assert_eq!(
                    ints[&field::SWIPE_PROGRESS_F32],
                    i64::from((-progress as f32).to_bits())
                );
                if phase.is_end() {
                    assert_eq!(dbls[&field::SWIPE_EXIT_VX], -velocity);
                    assert_eq!(dbls[&field::SWIPE_EXIT_VY], -velocity);
                }
                assert_eq!(
                    parse_gesture(
                        synth[0].ty,
                        |f| ints.get(&f).copied().unwrap_or(0),
                        |f| dbls.get(&f).copied().unwrap_or(0.0)
                    ),
                    Some(g)
                );
            }
        }
    }

    #[test]
    fn dock_swipe_fields() {
        let s = synth_gesture(&Gesture::DockSwipe {
            axis: SwipeAxis::Vertical,
            phase: GesturePhase::Ended,
            progress: -1.0,
            velocity: -2.0,
            inverted: None,
        });
        assert_eq!(s.len(), 2);
        assert_eq!(s[0].ty, TYPE_DOCK_CONTROL);
        let (ints, dbls) = fields_of(&s[0]);
        assert_eq!(ints[&field::HID_TYPE], hid_type::DOCK_SWIPE);
        assert_eq!(ints[&field::PHASE], phase_bits::ENDED);
        assert_eq!(ints[&field::SWIPE_MOTION], 2);
        assert_eq!(ints[&field::SWIPE_PROGRESS_F32], i64::from((-1.0f32).to_bits()));
        assert_eq!(dbls[&field::SWIPE_EXIT_VY], -2.0);
        assert_eq!(s[1].ty, TYPE_GESTURE);
    }

    #[test]
    fn may_begin_and_touch_only_events_are_not_gestures() {
        let int = |ints: HashMap<u32, i64>| move |f: u32| ints.get(&f).copied().unwrap_or(0);
        // MayBegin（128）不上报。
        let ints = HashMap::from([(field::HID_TYPE, hid_type::ZOOM), (field::PHASE, 128)]);
        assert_eq!(parse_gesture(TYPE_GESTURE, int(ints), |_| 0.0), None);
        // 只携带触点的手势事件（HID 类型 0）。
        assert_eq!(parse_gesture(TYPE_GESTURE, |_| 0, |_| 0.0), None);
        // 类型 30 但不是 Dock 轻扫。
        let ints = HashMap::from([(field::HID_TYPE, hid_type::ZOOM), (field::PHASE, 2)]);
        assert_eq!(parse_gesture(TYPE_DOCK_CONTROL, int(ints), |_| 0.0), None);
    }
}
