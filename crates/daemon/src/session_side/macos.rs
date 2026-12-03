//! The macOS host runs directly in the signed-in session.

use std::collections::{HashMap, HashSet};

use lowlat_host::Admission;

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

pub(crate) fn ask_mode(_: &str, _: Option<(u32, u32)>, _: Option<u8>) -> Result<(), &'static str> {
    Err("macOS display modes are set in System Settings; use --stream-size to scale the stream")
}
