//! Quartz display modes scoped to the lifetime of the calling process.

use core::ffi::c_void;
use core::ptr::{self, NonNull};

use super::{Display, Mode};

unsafe extern "C" {
    fn lowlat_mac_display_modes(display: u32) -> *mut c_void;
    fn CFRelease(value: NonNull<c_void>);
    fn CFArrayGetCount(array: NonNull<c_void>) -> isize;
    fn CFArrayGetValueAtIndex(array: NonNull<c_void>, index: isize) -> *const c_void;
    fn CGDisplayCopyDisplayMode(display: u32) -> *mut c_void;
    fn CGDisplayModeGetWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeGetHeight(mode: *const c_void) -> usize;
    fn CGDisplayModeGetPixelWidth(mode: *const c_void) -> usize;
    fn CGDisplayModeGetPixelHeight(mode: *const c_void) -> usize;
    fn CGDisplayModeGetRefreshRate(mode: *const c_void) -> f64;
    fn CGDisplayModeIsUsableForDesktopGUI(mode: *const c_void) -> bool;
    fn CGBeginDisplayConfiguration(config: &mut *mut c_void) -> i32;
    fn CGConfigureDisplayWithDisplayMode(
        config: NonNull<c_void>,
        display: u32,
        mode: *const c_void,
        options: *const c_void,
    ) -> i32;
    fn CGCancelDisplayConfiguration(config: NonNull<c_void>) -> i32;
    fn CGCompleteDisplayConfiguration(config: NonNull<c_void>, scope: u32) -> i32;
}

/// The display's pixel raster, logical desktop size, and refresh rate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct PhysicalMode {
    pub width: u32,
    pub height: u32,
    pub hz: u32,
    pub logical_width: u32,
    pub logical_height: u32,
}

impl PhysicalMode {
    fn read(raw: *const c_void, swap: bool) -> Option<Self> {
        // SAFETY: raw names a live CGDisplayMode held by a copied array or a
        // retained current-mode reference for the duration of this call.
        let (width, height, logical_width, logical_height, refresh) = unsafe {
            (
                u32::try_from(CGDisplayModeGetPixelWidth(raw)).ok()?,
                u32::try_from(CGDisplayModeGetPixelHeight(raw)).ok()?,
                u32::try_from(CGDisplayModeGetWidth(raw)).ok()?,
                u32::try_from(CGDisplayModeGetHeight(raw)).ok()?,
                CGDisplayModeGetRefreshRate(raw),
            )
        };
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "round Quartz's fractional refresh to the same integer used for capture"
        )]
        let hz = refresh.round() as u32;
        let mode = if swap {
            Self {
                width: height,
                height: width,
                logical_width: logical_height,
                logical_height: logical_width,
                hz,
            }
        } else {
            Self {
                width,
                height,
                logical_width,
                logical_height,
                hz,
            }
        };
        (mode.width > 0 && mode.height > 0).then_some(mode)
    }

    fn hidpi(self) -> bool {
        self.width > self.logical_width
    }

    fn rank(self, current: Self) -> (bool, bool, u32, u32, u32) {
        (
            self.hz == current.hz,
            self.hidpi() == current.hidpi(),
            self.hz,
            self.logical_width,
            self.logical_height,
        )
    }
}

impl core::fmt::Display for PhysicalMode {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "{}x{}", self.width, self.height)?;
        if self.hz > 0 {
            write!(f, "@{}", self.hz)?;
        }
        write!(
            f,
            " (desktop {}x{} points",
            self.logical_width, self.logical_height
        )?;
        if self.hz == 0 {
            write!(f, ", refresh automatic or unspecified")?;
        }
        write!(f, ")")
    }
}

/// An exact raster size, with an optional refresh rate in hertz.
#[derive(Debug, Clone, Copy)]
pub struct Request {
    pub width: u32,
    pub height: u32,
    pub hz: Option<u32>,
}

impl Request {
    fn matches(self, mode: PhysicalMode) -> bool {
        (self.width, self.height) == (mode.width, mode.height)
            && self.hz.is_none_or(|hz| hz == mode.hz)
    }
}

impl core::str::FromStr for Request {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self, Error> {
        let positive = |text: &str| text.parse::<u32>().ok().filter(|&n| n > 0);
        let (size, hz) = match value.split_once('@') {
            Some((size, hz)) => (size, Some(positive(hz).ok_or(Error::InvalidRequest)?)),
            None => (value, None),
        };
        let (w, h) = size.split_once('x').ok_or(Error::InvalidRequest)?;
        Ok(Self {
            width: positive(w).ok_or(Error::InvalidRequest)?,
            height: positive(h).ok_or(Error::InvalidRequest)?,
            hz,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    InvalidRequest,
    NoDisplay,
    NoModes,
    Unsupported,
    Quartz(i32),
}

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidRequest => {
                f.write_str("expected WIDTHxHEIGHT[@HZ] with positive integers")
            }
            Self::NoDisplay => f.write_str("the selected display is unavailable"),
            Self::NoModes => f.write_str("Quartz returned no usable display modes"),
            Self::Unsupported => {
                f.write_str("the display does not offer that pixel resolution and refresh rate")
            }
            Self::Quartz(status) => {
                write!(f, "Quartz refused the display change (status {status})")
            }
        }
    }
}

impl core::error::Error for Error {}

struct Retained(NonNull<c_void>);

impl Drop for Retained {
    fn drop(&mut self) {
        // SAFETY: both Copy functions used here transfer one CF reference.
        unsafe { CFRelease(self.0) };
    }
}

struct Catalog {
    display: Mode,
    modes: Retained,
    current: PhysicalMode,
    swap: bool,
}

impl Catalog {
    fn open(wanted: Option<&str>) -> Result<Self, Error> {
        let display = Display::locate(wanted).ok_or(Error::NoDisplay)?;
        // SAFETY: these Copy APIs return retained references, or null.
        let (current, modes) = unsafe {
            let current =
                Retained(NonNull::new(CGDisplayCopyDisplayMode(display.id)).ok_or(Error::NoModes)?);
            let modes =
                Retained(NonNull::new(lowlat_mac_display_modes(display.id)).ok_or(Error::NoModes)?);
            (current, modes)
        };
        let raw = current.0.as_ptr();
        let unrotated = PhysicalMode::read(raw, false).ok_or(Error::NoModes)?;
        // The capture seam already accounts for panels reporting portrait
        // modes in their native landscape orientation.
        let swap = (unrotated.width, unrotated.height) == (display.height, display.width)
            && unrotated.width != unrotated.height;
        Ok(Self {
            display,
            modes,
            current: PhysicalMode::read(raw, swap).ok_or(Error::NoModes)?,
            swap,
        })
    }

    fn entries(&self) -> impl Iterator<Item = (*const c_void, PhysicalMode)> {
        // SAFETY: the retained array owns each non-null CGDisplayMode ref,
        // and the index cannot exceed its length.
        let count = unsafe { CFArrayGetCount(self.modes.0) };
        (0..count).filter_map(|index| {
            let raw = unsafe { CFArrayGetValueAtIndex(self.modes.0, index) };
            if raw.is_null() || !(unsafe { CGDisplayModeIsUsableForDesktopGUI(raw) }) {
                return None;
            }
            Some((raw, PhysicalMode::read(raw, self.swap)?))
        })
    }

    fn apply(&self, mode: *const c_void) -> Result<(), Error> {
        let mut config = ptr::null_mut();
        // SAFETY: the config transaction is completed or canceled exactly
        // once, and mode remains alive in the retained catalog throughout.
        unsafe {
            status(CGBeginDisplayConfiguration(&mut config))?;
            let config = NonNull::new(config).ok_or(Error::NoModes)?;
            if let Err(error) = status(CGConfigureDisplayWithDisplayMode(
                config,
                self.display.id,
                mode,
                ptr::null(),
            )) {
                CGCancelDisplayConfiguration(config);
                return Err(error);
            }
            const FOR_APP_ONLY: u32 = 0;
            status(CGCompleteDisplayConfiguration(config, FOR_APP_ONLY))
        }
    }
}

fn status(status: i32) -> Result<(), Error> {
    if status == 0 {
        Ok(())
    } else {
        Err(Error::Quartz(status))
    }
}

/// List the real modes available for a capture output, plus its current mode.
pub fn list(wanted: Option<&str>) -> Result<(String, PhysicalMode, Vec<PhysicalMode>), Error> {
    let catalog = Catalog::open(wanted)?;
    let mut modes: Vec<_> = catalog.entries().map(|(_, mode)| mode).collect();
    modes.push(catalog.current);
    modes.sort_unstable();
    modes.dedup();
    Ok((catalog.display.name(), catalog.current, modes))
}

/// Set the display's actual mode for the life of the calling process.
pub fn set(wanted: Option<&str>, request: Request) -> Result<(String, PhysicalMode), Error> {
    let catalog = Catalog::open(wanted)?;
    // A size-only request that already matches can leave the display alone
    // even if the WindowServer omits its current mode from the public list.
    if request.matches(catalog.current) {
        return Ok((catalog.display.name(), catalog.current));
    }

    let (raw, mode) = catalog
        .entries()
        .filter(|(_, mode)| request.matches(*mode))
        .max_by_key(|(_, mode)| mode.rank(catalog.current))
        .ok_or(Error::Unsupported)?;
    catalog.apply(raw)?;
    Ok((catalog.display.name(), mode))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_an_exact_pixel_mode_and_optional_refresh() {
        let mode: Request = "1920x1080@60".parse().unwrap();
        assert_eq!((mode.width, mode.height, mode.hz), (1920, 1080, Some(60)));
        assert_eq!("1280x720".parse::<Request>().unwrap().hz, None);
        for invalid in [
            "0x1080",
            "1920x0",
            "1920x1080@0",
            "1920x1080@",
            "1920x1080@60@120",
        ] {
            assert!(invalid.parse::<Request>().is_err(), "{invalid}");
        }
    }

    #[test]
    fn mode_selection_preserves_refresh_then_hidpi() {
        let current = PhysicalMode {
            width: 3600,
            height: 2338,
            hz: 60,
            logical_width: 1800,
            logical_height: 1169,
        };
        let hidpi = PhysicalMode {
            width: 1920,
            height: 1200,
            hz: 60,
            logical_width: 960,
            logical_height: 600,
        };
        let one_x = PhysicalMode {
            logical_width: 1920,
            logical_height: 1200,
            ..hidpi
        };
        let fast = PhysicalMode { hz: 120, ..hidpi };
        assert!(hidpi.rank(current) > one_x.rank(current));
        assert!(hidpi.rank(current) > fast.rank(current));
        let request: Request = "1920x1200@120".parse().unwrap();
        assert!(request.matches(fast));
        assert!(!request.matches(hidpi));
    }
}
