//! ScreenCaptureKit delivers the most recent complete frame as an NV12 surface.

use core::ffi::c_void;
use core::ptr::NonNull;
use std::time::Duration;

use lowlat_capture::{Placement, Pointer};
use lowlat_common::clock::Time;
use lowlat_core::video::Rotation;

use super::{Acquired, Capturable, Selectable};

#[path = "macos_mode.rs"]
pub mod modes;

#[repr(C)]
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub(crate) struct Mode {
    id: u32,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) hz: u32,
    x: i32,
    y: i32,
    points_wide: u32,
    points_high: u32,
}

unsafe extern "C" {
    fn CGGetActiveDisplayList(max: u32, ids: *mut u32, count: *mut u32) -> i32;
    fn CGMainDisplayID() -> u32;
    fn lowlat_mac_display(id: u32, mode: *mut Mode) -> bool;
    fn lowlat_mac_capture_authorized(request: bool) -> bool;
    fn lowlat_mac_capture_open(id: u32, width: u32, height: u32, fps: u32) -> *mut c_void;
    fn lowlat_mac_capture_close(capture: NonNull<c_void>);
    fn lowlat_mac_capture_live(capture: NonNull<c_void>) -> bool;
    fn lowlat_mac_capture_wait(capture: NonNull<c_void>, ms: u32) -> bool;
    fn lowlat_mac_capture_take(capture: NonNull<c_void>, age_ns: &mut u64) -> *mut c_void;
    fn CVPixelBufferRelease(pixel: NonNull<c_void>);
    #[cfg(test)]
    fn CVPixelBufferGetWidth(pixel: NonNull<c_void>) -> usize;
    #[cfg(test)]
    fn CVPixelBufferGetHeight(pixel: NonNull<c_void>) -> usize;
}

impl Mode {
    fn read(id: u32) -> Option<Self> {
        let mut mode = Self::default();
        // SAFETY: the bridge writes this repr(C) record only on success.
        unsafe { lowlat_mac_display(id, &mut mode) }.then_some(mode)
    }

    fn name(self) -> String {
        format!("display-{}", self.id)
    }

    fn list() -> Vec<Self> {
        let mut count = 0;
        // SAFETY: a null array requests the number of active displays.
        if unsafe { CGGetActiveDisplayList(0, core::ptr::null_mut(), &mut count) } != 0
            || count == 0
        {
            return Vec::new();
        }
        let mut ids = vec![0; count as usize];
        // SAFETY: ids has space for count display IDs.
        if unsafe { CGGetActiveDisplayList(count, ids.as_mut_ptr(), &mut count) } != 0 {
            return Vec::new();
        }
        ids.truncate(count as usize);
        let main = unsafe { CGMainDisplayID() };
        ids.sort_by_key(|&id| (id != main, id));
        ids.into_iter().filter_map(Self::read).collect()
    }

    fn placement(self, all: &[Self]) -> Option<Placement> {
        let left = all.iter().map(|mode| i64::from(mode.x)).min()?;
        let top = all.iter().map(|mode| i64::from(mode.y)).min()?;
        let right = all
            .iter()
            .map(|mode| i64::from(mode.x) + i64::from(mode.points_wide))
            .max()?;
        let bottom = all
            .iter()
            .map(|mode| i64::from(mode.y) + i64::from(mode.points_high))
            .max()?;
        Some(Placement {
            x: u32::try_from(i64::from(self.x) - left).ok()?,
            y: u32::try_from(i64::from(self.y) - top).ok()?,
            width: self.points_wide,
            height: self.points_high,
            desktop_width: u32::try_from(right - left).ok()?,
            desktop_height: u32::try_from(bottom - top).ok()?,
            // ScreenCaptureKit delivers the image already rotated.
            rotation: Rotation::None,
        })
    }
}

#[derive(Debug)]
pub struct Error;

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("ScreenCaptureKit could not capture this display")
    }
}

impl core::error::Error for Error {}

/// A retained CVPixelBuffer. VideoToolbox keeps its own reference as needed
/// after submission.
#[derive(Debug)]
pub struct Registration(pub(crate) NonNull<c_void>);

#[cfg(test)]
impl Registration {
    pub(crate) fn size(&self) -> (usize, usize) {
        unsafe {
            (
                CVPixelBufferGetWidth(self.0),
                CVPixelBufferGetHeight(self.0),
            )
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        // SAFETY: capture_take transferred one retained CVPixelBuffer.
        unsafe { CVPixelBufferRelease(self.0) };
    }
}

#[derive(Debug)]
pub struct Display {
    capture: NonNull<c_void>,
    mode: Mode,
    name: String,
    place: Option<Placement>,
    current: Option<Registration>,
    acquired: Option<Acquired>,
    checked: Time,
    until_tick: Option<Duration>,
}

impl Display {
    pub fn outputs() -> Vec<Selectable> {
        let modes = Mode::list();
        modes
            .iter()
            .map(|&mode| Selectable {
                id: mode.name(),
                connector: mode.name(),
                width: mode.width,
                height: mode.height,
                refresh_hz: mode.hz,
                place: mode.placement(&modes),
            })
            .collect()
    }

    pub fn preferred() -> Option<String> {
        Mode::list().first().map(|mode| mode.name())
    }

    pub fn capturable() -> Capturable {
        if Mode::list().is_empty() {
            Capturable::NothingLit
        } else if unsafe { lowlat_mac_capture_authorized(false) } {
            Capturable::Yes
        } else {
            Capturable::NotReachable
        }
    }

    /// Ask macOS to present its system Screen Recording permission prompt.
    pub fn request_capture_access() -> bool {
        unsafe { lowlat_mac_capture_authorized(true) }
    }

    pub(crate) fn locate(wanted: Option<&str>) -> Option<Mode> {
        Mode::list()
            .into_iter()
            .find(|mode| wanted.is_none_or(|id| mode.name() == id))
    }

    pub(crate) fn open(mode: Mode, width: u32, height: u32, fps: u32) -> Result<Self, Error> {
        let capture = NonNull::new(unsafe { lowlat_mac_capture_open(mode.id, width, height, fps) })
            .ok_or(Error)?;
        Ok(Self {
            capture,
            mode,
            name: mode.name(),
            place: mode.placement(&Mode::list()),
            current: None,
            acquired: None,
            checked: Time::now(),
            until_tick: None,
        })
    }

    pub(crate) fn place(&self) -> Option<Placement> {
        self.place
    }

    pub(crate) fn moved(&mut self) -> Option<Placement> {
        let place = Mode::read(self.mode.id)?.placement(&Mode::list());
        if place == self.place {
            return None;
        }
        self.place = place;
        place
    }

    pub(crate) fn selected(&self) -> Option<&str> {
        Some(&self.name)
    }

    pub(crate) fn attached(&self) -> bool {
        (unsafe { lowlat_mac_capture_live(self.capture) }) && Mode::read(self.mode.id).is_some()
    }

    pub(crate) fn take_resize(&mut self) -> bool {
        if lowlat_common::clock::elapsed_ms(self.checked) < 1000.0 {
            return false;
        }
        self.checked = Time::now();
        Mode::read(self.mode.id).is_some_and(|mode| {
            (mode.width, mode.height, mode.hz) != (self.mode.width, self.mode.height, self.mode.hz)
        })
    }

    pub(crate) fn acquire(&mut self) -> Result<Time, Error> {
        let mut age_ns = 0;
        // SAFETY: the live capture owns the queue, and a non-null result
        // transfers the queue's buffer reference.
        let pixel = unsafe { lowlat_mac_capture_take(self.capture, &mut age_ns) };
        let now = Time::now();
        if let Some(pixel) = NonNull::new(pixel) {
            let at = now.checked_sub(Duration::from_nanos(age_ns)).unwrap_or(now);
            self.current = Some(Registration(pixel));
            self.acquired = Some(Acquired {
                at,
                changed: true,
                composed_before_ms: None,
                keyframe: false,
            });
            Ok(at)
        } else if unsafe { lowlat_mac_capture_live(self.capture) } {
            Ok(now)
        } else {
            Err(Error)
        }
    }

    pub(crate) fn converted(&mut self) -> Result<Option<Acquired>, Error> {
        Ok(self.acquired.take())
    }

    pub(crate) fn presented(&self) -> Option<&Registration> {
        self.current.as_ref()
    }

    // Stream callbacks pace capture. The shared loop still caps the rate
    // and uses the last frame for refreshes when the screen is idle.
    pub(crate) fn arm_vblank(&self) -> Result<(), Error> {
        Ok(())
    }

    pub(crate) fn waits_for_composition(&self) -> bool {
        true
    }

    pub(crate) fn wait_present(&mut self, timeout_ms: i32) -> Option<bool> {
        let mut timeout = u32::try_from(timeout_ms).unwrap_or(0);
        if let Some(until_tick) = self.until_tick.take() {
            timeout = timeout.min(
                u32::try_from(until_tick.as_millis())
                    .unwrap_or(u32::MAX)
                    .max(1),
            );
        }
        unsafe { lowlat_mac_capture_wait(self.capture, timeout) }.then_some(true)
    }

    pub(crate) fn refresh_ms(&self) -> Option<f64> {
        None
    }

    pub(crate) fn wait_early(&mut self, until_ms: f64) {
        self.until_tick = Some(Duration::from_secs_f64(until_ms / 1000.0));
    }

    pub(crate) fn poke(&mut self) -> Result<(), Error> {
        Ok(())
    }

    // The captured frame already contains the cursor.
    pub(crate) fn pointer(&mut self) -> Option<Pointer> {
        None
    }

    pub(crate) fn pointer_image(&self) -> &[u8] {
        &[]
    }

    pub(crate) fn relative(&self) -> bool {
        false
    }

    pub(crate) fn set_pointer_turn(&mut self, _: Rotation) {}
}

impl Drop for Display {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the native capture handle.
        unsafe { lowlat_mac_capture_close(self.capture) };
    }
}
