//! The macOS host runs directly in the signed-in session.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use lowlat_host::{Admission, display::modes};

use crate::{app, service::Introduced};

#[derive(Debug)]
pub(crate) struct Side;

impl Side {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn pass(
        &mut self,
        _: &mut Admission,
        _: &app::Settings,
        _: &HashMap<String, Introduced>,
        _: &HashSet<String>,
    ) {
    }
}

pub(crate) fn session() -> ! {
    eprintln!("lowlatd runs directly in the signed-in macOS session");
    std::process::exit(2);
}

pub(crate) fn tray() -> ! {
    eprintln!("lowlatd has no macOS tray");
    std::process::exit(2);
}

pub(crate) fn clipboard(_: &[u8]) -> bool {
    false
}

/// Display configuration may take a while, so keep one request outstanding
/// on a blocking thread while signaling and existing guests keep running.
pub(crate) fn ask_mode(
    output: &str,
    size: Option<(u32, u32)>,
    rotation: Option<u8>,
) -> Result<(), &'static str> {
    static CHANGING: AtomicBool = AtomicBool::new(false);

    let Some((width, height)) = size else {
        return Err("remote display rotation is unavailable on macOS");
    };
    if rotation.is_some() {
        return Err("remote display rotation is unavailable on macOS");
    }
    if output.is_empty() {
        return Err("no capture output is active");
    }
    if CHANGING.swap(true, Ordering::AcqRel) {
        return Err("a macOS display change is already outstanding");
    }
    let output = output.to_owned();
    let change = std::thread::Builder::new()
        .name("lowlatd-mode".to_owned())
        .spawn(move || {
            match modes::set(
                Some(&output),
                modes::Request {
                    width,
                    height,
                    hz: None,
                },
            ) {
                Ok((id, mode)) => {
                    lowlat_common::log_info!("lowlatd: {id} set to {mode} until the host exits")
                }
                Err(error) => {
                    lowlat_common::log_warn!("lowlatd: {output} refused {width}x{height}, {error}")
                }
            }
            CHANGING.store(false, Ordering::Release);
        });
    if change.is_err() {
        CHANGING.store(false, Ordering::Release);
        return Err("could not start the macOS display change");
    }
    Ok(())
}
