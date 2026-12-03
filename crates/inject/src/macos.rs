//! Keyboard and pointer injection in the signed-in Quartz session.

use core::ffi::c_void;
use core::ptr::{self, NonNull};

use crate::event::{
    ABS_RANGE, ABS_X, ABS_Y, BTN_LEFT, BTN_MIDDLE, BTN_RIGHT, Device, EV_ABS, EV_KEY, EV_REL,
    EV_SYN, Event, Locks, REL_HWHEEL_HI_RES, REL_WHEEL_HI_RES, REL_X, REL_Y, Sink,
};
use crate::handback::{Forward, Forwarding, PadWritten, Rumble};
use lowlat_core::pad::Inbound;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Point {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Rect {
    origin: Point,
    width: f64,
    height: f64,
}

#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    fn CGPreflightPostEventAccess() -> bool;
    fn CGRequestPostEventAccess() -> bool;
    fn CGGetActiveDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
    fn CGDisplayIsAsleep(id: u32) -> u32;
    fn CGDisplayBounds(id: u32) -> Rect;
    fn CGEventCreate(source: *const c_void) -> *mut c_void;
    fn CGEventGetLocation(event: NonNull<c_void>) -> Point;
    fn CGEventCreateKeyboardEvent(source: *const c_void, code: u16, down: bool) -> *mut c_void;
    fn CGEventKeyboardSetUnicodeString(event: NonNull<c_void>, len: usize, text: *const u16);
    fn CGEventCreateMouseEvent(
        source: *const c_void,
        kind: u32,
        point: Point,
        button: u32,
    ) -> *mut c_void;
    fn CGEventCreateScrollWheelEvent2(
        source: *const c_void,
        units: u32,
        wheel_count: u32,
        wheel1: i32,
        wheel2: i32,
        wheel3: i32,
    ) -> *mut c_void;
    fn CGEventSetIntegerValueField(event: NonNull<c_void>, field: u32, value: i64);
    fn CGEventSetFlags(event: NonNull<c_void>, flags: u64);
    fn CGEventSourceFlagsState(state: i32) -> u64;
    fn CGEventPost(tap: u32, event: NonNull<c_void>);
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    fn CFRelease(value: NonNull<c_void>);
}

fn desktop() -> Option<Rect> {
    let mut count = 0;
    // SAFETY: a null array requests the number of active displays.
    if unsafe { CGGetActiveDisplayList(0, ptr::null_mut(), &mut count) } != 0 || count == 0 {
        return None;
    }
    let mut ids = vec![0; count as usize];
    // SAFETY: ids has space for count IDs.
    if unsafe { CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut count) } != 0 {
        return None;
    }
    ids.truncate(count as usize);
    ids.into_iter()
        .filter(|&id| unsafe { CGDisplayIsAsleep(id) == 0 })
        .map(|id| unsafe { CGDisplayBounds(id) })
        .reduce(|a, b| {
            let x = a.origin.x.min(b.origin.x);
            let y = a.origin.y.min(b.origin.y);
            Rect {
                origin: Point { x, y },
                width: (a.origin.x + a.width).max(b.origin.x + b.width) - x,
                height: (a.origin.y + a.height).max(b.origin.y + b.height) - y,
            }
        })
}

fn pointer_location() -> Option<Point> {
    let event = NonNull::new(unsafe { CGEventCreate(ptr::null()) })?;
    // SAFETY: event is a live, owned Quartz event.
    unsafe {
        let point = CGEventGetLocation(event);
        CFRelease(event);
        Some(point)
    }
}

const SHIFT: u64 = 1 << 17;
const CONTROL: u64 = 1 << 18;
const OPTION: u64 = 1 << 19;
const COMMAND: u64 = 1 << 20;
const CAPS_LOCK: u64 = 1 << 16;

fn keycode(usage: i32) -> Option<u16> {
    // USB Keyboard/Keypad usages to the ANSI virtual key codes from
    // Carbon's Events.h. Quartz uses these physical codes across layouts.
    const LETTERS: [u16; 26] = [
        0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16,
        6,
    ];
    const DIGITS: [u16; 10] = [18, 19, 20, 21, 23, 22, 26, 28, 25, 29];
    const FUNCTIONS: [u16; 12] = [122, 120, 99, 118, 96, 97, 98, 100, 101, 109, 103, 111];
    const MODIFIERS: [u16; 8] = [59, 56, 58, 55, 62, 60, 61, 54];
    let index = |first| usize::try_from(usage - first).unwrap_or(usize::MAX);
    Some(match usage {
        4..=29 => *LETTERS.get(index(4))?,
        30..=39 => *DIGITS.get(index(30))?,
        40 => 36,
        41 => 53,
        42 => 51,
        43 => 48,
        44 => 49,
        45 => 27,
        46 => 24,
        47 => 33,
        48 => 30,
        49 => 42,
        51 => 41,
        52 => 39,
        53 => 50,
        54 => 43,
        55 => 47,
        56 => 44,
        57 => 57,
        58..=69 => *FUNCTIONS.get(index(58))?,
        73 => 114,
        74 => 115,
        75 => 116,
        76 => 117,
        77 => 119,
        78 => 121,
        79 => 124,
        80 => 123,
        81 => 125,
        82 => 126,
        83 => 71,
        84 => 75,
        85 => 67,
        86 => 78,
        87 => 69,
        88 => 76,
        89 => 83,
        90 => 84,
        91 => 85,
        92 => 86,
        93 => 87,
        94 => 88,
        95 => 89,
        96 => 91,
        97 => 92,
        98 => 82,
        99 => 65,
        103 => 81,
        224..=231 => *MODIFIERS.get(index(224))?,
        _ => return None,
    })
}

#[derive(Debug)]
pub struct Devices {
    may_post: bool,
    modifiers: u8,
    held: [Option<i32>; 256],
    buttons: u8,
    bounds: Option<Rect>,
    bounds_at: std::time::Instant,
    pad: Option<Forwarding>,
}

impl Devices {
    pub fn create(_: &str) -> Result<Self, core::convert::Infallible> {
        Ok(Self {
            may_post: unsafe { CGPreflightPostEventAccess() },
            modifiers: 0,
            held: [None; 256],
            buttons: 0,
            bounds: desktop(),
            bounds_at: std::time::Instant::now(),
            pad: None,
        })
    }

    pub fn forward_reports(&mut self, to: Forward) {
        self.pad = Some(Forwarding::new(to));
    }

    pub fn tick(&mut self) {
        if self.bounds_at.elapsed() >= std::time::Duration::from_secs(1) {
            self.bounds_at = std::time::Instant::now();
            self.bounds = desktop();
            self.may_post = unsafe { CGPreflightPostEventAccess() };
        }
    }

    pub fn rumble(&mut self) -> Option<Rumble> {
        None
    }

    pub fn written(&mut self) -> Option<PadWritten> {
        None
    }

    fn flags(&self) -> u64 {
        let mut flags = unsafe { CGEventSourceFlagsState(0) } & CAPS_LOCK;
        for (mask, flag) in [
            (0x11, CONTROL),
            (0x22, SHIFT),
            (0x44, OPTION),
            (0x88, COMMAND),
        ] {
            if self.modifiers & mask != 0 {
                flags |= flag;
            }
        }
        flags
    }

    fn post(&self, event: *mut c_void) {
        if let Some(event) = NonNull::new(event) {
            // SAFETY: event is an owned Quartz event, with a single reference.
            unsafe {
                CGEventSetFlags(event, self.flags());
                CGEventPost(0, event); // kCGHIDEventTap
                CFRelease(event);
            }
        }
    }

    fn keyboard(&mut self, events: &[Event]) {
        let mut usage = None;
        for event in events {
            match (event.kind, event.code) {
                // MSC_SCAN and EV_KEY are paired by the shared input expander.
                (4, 4) if event.value & !0xff == 0x0007_0000 => usage = Some(event.value & 0xff),
                (EV_KEY, key) => {
                    let down = event.value != 0;
                    let reported = usage.take();
                    let Some(held) = self.held.get_mut(usize::from(key)) else {
                        continue;
                    };
                    // Bulk releases from permission changes and disconnect
                    // carry the logical key only. Recover its physical key.
                    let usage = if down {
                        *held = reported;
                        reported
                    } else {
                        held.take().or(reported)
                    };
                    let Some(usage) = usage else { continue };
                    let Some(code) = keycode(usage) else { continue };
                    if (224..=231).contains(&usage) {
                        let mask = 1 << (usage - 224);
                        if down {
                            self.modifiers |= mask;
                        } else {
                            self.modifiers &= !mask;
                        }
                    }
                    self.post(unsafe { CGEventCreateKeyboardEvent(ptr::null(), code, down) });
                }
                _ => {}
            }
        }
    }

    fn pointer(&mut self, events: &[Event]) {
        let mut dx = 0;
        let mut dy = 0;
        let mut x = None;
        let mut y = None;
        let mut vertical = 0;
        let mut horizontal = 0;
        for event in events {
            match (event.kind, event.code) {
                (EV_REL, REL_X) => dx = event.value,
                (EV_REL, REL_Y) => dy = event.value,
                (EV_ABS, ABS_X) => x = Some(event.value),
                (EV_ABS, ABS_Y) => y = Some(event.value),
                (EV_REL, REL_WHEEL_HI_RES) => vertical = event.value,
                (EV_REL, REL_HWHEEL_HI_RES) => horizontal = event.value,
                (EV_KEY, BTN_LEFT | BTN_RIGHT | BTN_MIDDLE) => {
                    let button = u32::from(event.code - BTN_LEFT);
                    let down = event.value != 0;
                    let kind = match (button, down) {
                        (0, true) => 1,
                        (0, false) => 2,
                        (1, true) => 3,
                        (1, false) => 4,
                        (_, true) => 25,
                        (_, false) => 26,
                    };
                    if down {
                        self.buttons |= 1 << button;
                    } else {
                        self.buttons &= !(1 << button);
                    }
                    if let Some(point) = pointer_location() {
                        self.post(unsafe {
                            CGEventCreateMouseEvent(ptr::null(), kind, point, button)
                        });
                    }
                }
                (EV_SYN, _) => {
                    if (x.is_some() || y.is_some() || dx != 0 || dy != 0)
                        && let Some(mut point) = pointer_location()
                    {
                        point.x += f64::from(dx);
                        point.y += f64::from(dy);
                        if let Some(bounds) = self.bounds {
                            let unit = |value| f64::from(value) / f64::from(ABS_RANGE);
                            if let Some(x) = x {
                                point.x = bounds.origin.x + unit(x) * (bounds.width - 1.0);
                            }
                            if let Some(y) = y {
                                point.y = bounds.origin.y + unit(y) * (bounds.height - 1.0);
                            }
                        }
                        let (kind, button) = match self.buttons {
                            bits if bits & 1 != 0 => (6, 0),  // left dragged
                            bits if bits & 2 != 0 => (7, 1),  // right dragged
                            bits if bits & 4 != 0 => (27, 2), // other dragged
                            _ => (5, 0),                      // moved
                        };
                        let event =
                            unsafe { CGEventCreateMouseEvent(ptr::null(), kind, point, button) };
                        if let Some(event) = NonNull::new(event) {
                            unsafe {
                                if dx != 0 || dy != 0 {
                                    CGEventSetIntegerValueField(event, 4, i64::from(dx));
                                    CGEventSetIntegerValueField(event, 5, i64::from(dy));
                                }
                            }
                        }
                        self.post(event);
                    }
                    if vertical != 0 || horizontal != 0 {
                        // The wire uses 120 units per detent; Quartz's pixel
                        // units preserve partial detents on a trackpad.
                        self.post(unsafe {
                            CGEventCreateScrollWheelEvent2(
                                ptr::null(),
                                0,
                                2,
                                vertical / 4,
                                horizontal / 4,
                                0,
                            )
                        });
                    }
                    (dx, dy, x, y, vertical, horizontal) = (0, 0, None, None, 0, 0);
                }
                _ => {}
            }
        }
    }
}

impl Sink for Devices {
    fn emit(&mut self, device: Device, events: &[Event]) {
        if self.may_post {
            match device {
                Device::Keyboard => self.keyboard(events),
                Device::Pointer | Device::PointerAbsolute => self.pointer(events),
                _ => {}
            }
        }
    }

    fn text(&mut self, character: char) {
        if self.may_post {
            let mut utf16 = [0; 2];
            let text = character.encode_utf16(&mut utf16);
            for down in [true, false] {
                let event = unsafe { CGEventCreateKeyboardEvent(ptr::null(), 0, down) };
                if let Some(event) = NonNull::new(event) {
                    unsafe { CGEventKeyboardSetUnicodeString(event, text.len(), text.as_ptr()) };
                    self.post(event.as_ptr());
                }
            }
        }
    }

    fn host_locks(&self) -> Option<Locks> {
        Some(Locks {
            caps: self.flags() & CAPS_LOCK != 0,
            num: false,
        })
    }

    fn takes_reports(&self) -> bool {
        self.pad.is_some()
    }

    fn report(&mut self, pad: u32, inbound: &Inbound<'_>) {
        if let Some(forward) = &mut self.pad {
            forward.report(pad, inbound);
        }
    }

    fn unplug(&mut self, pad: u32) {
        if let Some(forward) = &mut self.pad {
            forward.unplug(pad);
        }
    }
}

pub fn console_takes_the_chord() -> bool {
    // Suppress this Linux-specific attention chord in the shared dispatcher.
    true
}

/// Ask macOS to present its system Accessibility permission prompt.
pub fn request_post_access() -> bool {
    unsafe { CGRequestPostEventAccess() }
}
