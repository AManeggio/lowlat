//! Desktop audio capture is unavailable on macOS.

use std::sync::{Mutex, mpsc};

use super::{Error, Output, Settings};

#[derive(Debug)]
pub(super) struct Stop;

impl Stop {
    pub(super) fn new() -> Result<Self, Error> {
        Err(Error::Unavailable)
    }

    pub(super) fn request(&self) {}
}

pub(super) fn prepare() -> Result<(), Error> {
    Ok(())
}

pub(super) fn run(
    _settings: &Settings,
    _stop: &Stop,
    _device: &Mutex<String>,
    report: &mpsc::Sender<Result<(), Error>>,
    _sink: impl FnMut(&[u8]),
) {
    let _ = report.send(Err(Error::Unavailable));
}

pub fn outputs() -> Vec<Output> {
    Vec::new()
}
