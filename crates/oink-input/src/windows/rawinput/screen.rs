//! A native WM_POINTER consumer can prevent mouse promotion entirely. Observe
//! the screen digitizer independently, without changing the target window.
//! Only accept complete, parallel finger frames with a verified pixel mapping.

use super::{PAGE_DIGITIZER, USAGE_CONTACT_COUNT, USAGE_TOUCHSCREEN};
use windows::Win32::Devices::HumanInterfaceDevice::{
    HIDP_BUTTON_CAPS, HIDP_CAPS, HIDP_STATUS_SUCCESS, HIDP_STATUS_USAGE_NOT_FOUND, HIDP_VALUE_CAPS, HidP_GetCaps,
    HidP_GetSpecificButtonCaps, HidP_GetSpecificValueCaps, HidP_GetUsageValue, HidP_GetUsages, HidP_Input,
    PHIDP_PREPARSED_DATA,
};
use windows::Win32::Foundation::{HANDLE, POINT, RECT};
use windows::Win32::UI::Controls::{POINTER_DEVICE_INFO, POINTER_DEVICE_TYPE_TOUCH};
use windows::Win32::UI::Input::Pointer::{GetPointerDevice, GetPointerDeviceRects};

const DESKTOP: u16 = 1;
const X: u16 = 0x30;
const Y: u16 = 0x31;
const TIP: u16 = 0x42;
const CONFIDENCE: u16 = 0x47;
const CONTACT_ID: u16 = 0x51;

#[derive(Debug)]
struct Slot {
    link: u16,
    confidence: bool,
    x: (i32, i32),
    y: (i32, i32),
}

#[derive(Debug, Default)]
pub(super) struct Screen {
    slots: Vec<Slot>,
    primary: Option<u32>,
}

fn pixel(value: u32, range: (i32, i32), start: i32, end: i32) -> Option<i32> {
    let (min, max) = range;
    let value = i32::try_from(value).ok()?;
    if min < 0 || min >= max || !(min..=max).contains(&value) || start >= end {
        return None;
    }
    // LogicalMax is inclusive. Injection on Win10 uses the screen width
    // itself as X maximum. Clamp the endpoint into the half-open pixel rect.
    let fraction = f64::from(value - min) / f64::from(max - min);
    Some(
        (f64::from(start) + fraction * (f64::from(end) - f64::from(start)))
            .round()
            .min(f64::from(end - 1)) as i32,
    )
}

fn mapping(device: HANDLE) -> Option<RECT> {
    let mut info = POINTER_DEVICE_INFO::default();
    let mut digitizer = RECT::default();
    let mut display = RECT::default();
    // SAFETY: both APIs validate the input device handle and write to stack outputs.
    unsafe {
        GetPointerDevice(device, &mut info).ok()?;
        // DISPLAYCONFIG_ROTATION_IDENTITY. Do not guess at rotation/calibration.
        if info.device != device || info.pointerDeviceType != POINTER_DEVICE_TYPE_TOUCH || info.displayOrientation != 1
        {
            return None;
        }
        GetPointerDeviceRects(device, &mut digitizer, &mut display).ok()?;
    }
    Some(display)
}

fn valid_tip(usages: &[u16], confidence: bool) -> bool {
    usages.contains(&TIP) && (!confidence || usages.contains(&CONFIDENCE))
}

impl Screen {
    // SAFETY: pp must reference the live preparsed data for this HID device.
    pub(super) unsafe fn describe(pp: PHIDP_PREPARSED_DATA) -> Option<Self> {
        let mut desc = HIDP_CAPS::default();
        // SAFETY: caller owns pp, all arrays are valid for the supplied counts.
        unsafe {
            if HidP_GetCaps(pp, &mut desc) != HIDP_STATUS_SUCCESS
                || desc.UsagePage != PAGE_DIGITIZER
                || desc.Usage != USAGE_TOUCHSCREEN
            {
                return None;
            }
            let mut xs = [HIDP_VALUE_CAPS::default(); 32];
            let mut count = xs.len() as u16;
            if HidP_GetSpecificValueCaps(
                HidP_Input,
                Some(DESKTOP),
                None,
                Some(X),
                xs.as_mut_ptr(),
                &mut count,
                pp,
            ) != HIDP_STATUS_SUCCESS
            {
                return None;
            }
            let mut slots = Vec::new();
            for x in xs.get(..usize::from(count))? {
                let link = x.LinkCollection;
                let mut y = HIDP_VALUE_CAPS::default();
                let mut n = 1;
                if link == 0
                    || !x.IsAbsolute
                    || HidP_GetSpecificValueCaps(HidP_Input, Some(DESKTOP), Some(link), Some(Y), &mut y, &mut n, pp)
                        != HIDP_STATUS_SUCCESS
                    || n != 1
                    || !y.IsAbsolute
                {
                    return None;
                }
                let mut cap = HIDP_BUTTON_CAPS::default();
                let mut n = 1;
                let confidence = match HidP_GetSpecificButtonCaps(
                    HidP_Input,
                    Some(PAGE_DIGITIZER),
                    Some(link),
                    Some(CONFIDENCE),
                    &mut cap,
                    &mut n,
                    pp,
                ) {
                    HIDP_STATUS_SUCCESS => true,
                    HIDP_STATUS_USAGE_NOT_FOUND => false,
                    _ => return None,
                };
                slots.push(Slot {
                    link,
                    confidence,
                    x: (x.LogicalMin, x.LogicalMax),
                    y: (y.LogicalMin, y.LogicalMax),
                });
            }
            Some(Self { slots, primary: None })
        }
    }

    fn select(&mut self, first: Option<(u32, POINT)>, same: Option<POINT>) -> Option<(POINT, bool)> {
        if first.is_none() {
            self.primary = None;
            return None;
        }
        if self.primary.is_some() {
            // Never promote a second finger after the first lifts.
            return same.map(|pt| (pt, false));
        }
        let (id, pt) = first?;
        self.primary = Some(id);
        Some((pt, true))
    }

    // SAFETY: pp must describe this device, remain alive for the call, and
    // report must contain exactly one report returned for it by Windows.
    pub(super) unsafe fn read(
        &mut self,
        device: HANDLE,
        pp: PHIDP_PREPARSED_DATA,
        report: &mut [u8],
    ) -> Option<(POINT, bool)> {
        let value = |buf: &[u8], page, link, usage| {
            let mut v = 0;
            // SAFETY: the supplied report and preparsed data belong to this device.
            (unsafe { HidP_GetUsageValue(HidP_Input, page, link, usage, &mut v, pp, buf) } == HIDP_STATUS_SUCCESS)
                .then_some(v)
        };
        let count = value(report, PAGE_DIGITIZER, None, USAGE_CONTACT_COUNT)? as usize;
        // Zero may be a continuation of a hybrid frame. UP is a contact
        // with Tip Switch clear, not necessarily a report with count zero.
        if count == 0 {
            return None;
        }
        let slots = self.slots.get(..count)?;
        let display = mapping(device)?;
        let mut first = None;
        let mut same = None;
        for slot in slots {
            let link = Some(slot.link);
            let mut usages = [0u16; 16];
            let mut n = usages.len() as u32;
            // SAFETY: live pp and a writable array for n usage IDs. Windows
            // takes a mutable report pointer, backed by the owned Raw buffer.
            if unsafe {
                HidP_GetUsages(
                    HidP_Input,
                    PAGE_DIGITIZER,
                    link,
                    usages.as_mut_ptr(),
                    &mut n,
                    pp,
                    report,
                )
            } != HIDP_STATUS_SUCCESS
            {
                return None;
            }
            if !valid_tip(usages.get(..n as usize)?, slot.confidence) {
                continue;
            }
            let id = value(report, PAGE_DIGITIZER, link, CONTACT_ID)?;
            let pt = POINT {
                x: pixel(value(report, DESKTOP, link, X)?, slot.x, display.left, display.right)?,
                y: pixel(value(report, DESKTOP, link, Y)?, slot.y, display.top, display.bottom)?,
            };
            first.get_or_insert((id, pt));
            if self.primary == Some(id) {
                same = Some(pt);
            }
        }
        self.select(first, same)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win10_injected_frame_maps_to_first_hit_and_negative_secondary_pixels() {
        assert_eq!(pixel(143, (0, 1024), 0, 1024), Some(143));
        assert_eq!(pixel(176, (0, 768), 0, 768), Some(176));
        assert_eq!(pixel(512, (0, 1024), -1920, 0), Some(-960));
        assert_eq!(pixel(1024, (0, 1024), -1920, 0), Some(-1));
        assert_eq!(pixel(1025, (0, 1024), 0, 1024), None);
        assert_eq!(pixel(0, (0, 0), 0, 1024), None);
    }

    #[test]
    fn tip_requires_confidence_only_when_advertised() {
        assert!(valid_tip(&[66, 50], false));
        assert!(!valid_tip(&[66, 50], true));
        assert!(valid_tip(&[TIP, CONFIDENCE], true));
        assert!(!valid_tip(&[CONFIDENCE], true));
        assert!(!valid_tip(&[], false));
    }

    #[test]
    fn late_arrival_does_not_turn_the_first_update_into_a_second_press() {
        use super::super::{Digitizer, RawTracker};
        use windows::Win32::UI::WindowsAndMessaging::{GIDC_ARRIVAL, GIDC_REMOVAL};

        let mut tracker = RawTracker::default();
        let mut screen = Screen::default();
        let start = POINT { x: 143, y: 176 };
        let moved = POINT { x: 140, y: 176 };
        assert_eq!(screen.select(Some((0, start)), None), Some((start, true)));
        tracker.digitizers.insert(7, Digitizer::Screen(Vec::new(), screen));
        tracker.device_changed(7, GIDC_ARRIVAL);
        let Some(Digitizer::Screen(_, screen)) = tracker.digitizers.get_mut(&7) else {
            panic!("arrival discarded a live contact");
        };
        assert_eq!(screen.select(Some((0, moved)), Some(moved)), Some((moved, false)));
        tracker.device_changed(7, GIDC_REMOVAL);
        assert!(!tracker.digitizers.contains_key(&7));
        // A failed descriptor lookup before arrival must still be invalidated.
        tracker.digitizers.insert(7, Digitizer::Other);
        tracker.device_changed(7, GIDC_ARRIVAL);
        assert!(!tracker.digitizers.contains_key(&7));
    }

    #[test]
    fn one_press_per_gesture_even_with_reordered_contacts_and_reused_ids() {
        let mut s = Screen::default();
        let a = POINT { x: 143, y: 176 };
        let b = POINT { x: 228, y: 176 };
        assert_eq!(s.select(Some((0, a)), None), Some((a, true)));
        assert_eq!(s.select(Some((1, b)), Some(a)), Some((a, false)));
        assert_eq!(s.select(Some((1, b)), None), None);
        assert_eq!(s.select(None, None), None);
        assert_eq!(s.select(Some((0, b)), None), Some((b, true)));
    }
}
