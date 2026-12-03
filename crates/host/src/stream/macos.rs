//! VideoToolbox feeds the existing guest, congestion and packetization loop.

use core::ffi::c_void;
use core::ptr::{self, NonNull};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use lowlat_common::clock::{self, Time};
use lowlat_core::control::status;
use lowlat_encode::{Encoder, Poll};

use super::{
    Backend, Codec, Config, DISPLAY_WAIT, Declared, Exit, FromDevice, Join, Quality, Roster,
    Shared, encode_loop, settle_pace, start_bps,
};
use crate::display::{Capturable, Display, Registration};

#[derive(Debug, Default)]
pub(super) struct Own {}

impl Own {
    pub(super) fn idle(&mut self, _: &Shared, _: &Config) {}
    pub(super) fn prepare(&mut self, _: &Shared, _: &Config, _: Option<Declared>) {}
    pub(super) fn streaming(&mut self) {}
}

#[derive(Debug)]
pub(super) struct MemoryClock;

impl MemoryClock {
    pub(super) fn new(_: bool) -> Self {
        Self
    }
}

pub(super) fn chroma_census(_: &Config) -> Result<(), &'static str> {
    Err("the macOS host captures in 8-bit 4:2:0")
}

/// Fit within the requested bounds, preserving the display's aspect ratio.
/// Round down to even dimensions for the two chroma planes.
fn scaled((width, height): (u32, u32), (max_width, max_height): (u32, u32)) -> (u32, u32) {
    let (width, height) = (u64::from(width), u64::from(height));
    let limit = |max: u32, native: u64| {
        if max == 0 {
            native
        } else {
            u64::from(max).min(native)
        }
    };
    let (w, h) = (limit(max_width, width), limit(max_height, height));
    let (w, h) = if w * height <= h * width {
        (w, w * height / width)
    } else {
        (h * width / height, h)
    };
    (
        u32::try_from(w & !1).unwrap(),
        u32::try_from(h & !1).unwrap(),
    )
}

pub(super) fn build(
    shared: &Arc<Shared>,
    arrivals: &mpsc::Receiver<Join>,
    config: &Config,
    roster: &mut Roster,
    _: &mut Own,
    _: &MemoryClock,
) -> Exit {
    if config.backend == Some(Backend::Open) || config.ten_bit || config.chroma_444 {
        return Exit::Failed(status::ENCODER_UNAVAILABLE);
    }
    let mut config = config.clone();
    let mut display = None;
    if config.display {
        let began = Time::now();
        let mode = loop {
            if shared.stopping.load(std::sync::atomic::Ordering::Acquire) != 0 {
                return Exit::Stopped;
            }
            if let Some(mode) = Display::locate(config.output.as_deref()) {
                break mode;
            }
            if clock::elapsed_ms(began) >= DISPLAY_WAIT.as_secs_f64() * 1000.0 {
                return Exit::NoDisplay;
            }
            std::thread::sleep(Duration::from_millis(250));
        };
        if Display::capturable() != Capturable::Yes {
            return Exit::Failed(status::CAPTURE_UNAVAILABLE);
        }
        (config.width, config.height) =
            scaled((mode.width, mode.height), (config.width, config.height));
        config.fps = settle_pace(shared, shared.asked_fps(), mode.hz);
        if config.width < 2 || config.height < 2 {
            lowlat_common::log_error!("stream: scaled output is too small for NV12");
            return Exit::Failed(status::CAPTURE_UNAVAILABLE);
        }
        match Display::open(mode, config.width, config.height, config.fps) {
            Ok(source) => display = Some(source),
            Err(error) => {
                lowlat_common::log_error!("stream: {error}");
                return Exit::Failed(status::CAPTURE_UNAVAILABLE);
            }
        }
    } else {
        config.fps = settle_pace(shared, shared.asked_fps(), 0);
    }
    let mut encoder = match VideoToolbox::new(
        config.width,
        config.height,
        config.fps,
        start_bps(&config),
        config.codec,
        config.quality,
    ) {
        Ok(encoder) => encoder,
        Err(error) => {
            lowlat_common::log_error!("stream: {error}");
            return Exit::Failed(status::ENCODER_UNAVAILABLE);
        }
    };

    lowlat_common::log_info!(
        "stream: VideoToolbox hardware {:?}, {}x{} at {} fps",
        config.codec,
        config.width,
        config.height,
        config.fps
    );
    shared.publish_picture(config.width, config.height);
    encode_loop(
        shared,
        arrivals,
        config,
        roster,
        &mut encoder,
        display.as_mut(),
        None,
    )
}

unsafe extern "C" {
    fn lowlat_mac_encoder_open(
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        hevc: bool,
        fast: bool,
        error: &mut i32,
    ) -> *mut c_void;
    fn lowlat_mac_encoder_close(encoder: NonNull<c_void>);
    fn lowlat_mac_encoder_bitrate(encoder: NonNull<c_void>, bitrate: u32) -> i32;
    fn lowlat_mac_encoder_submit(
        encoder: NonNull<c_void>,
        pixel: NonNull<c_void>,
        keyframe: bool,
    ) -> i32;
    fn lowlat_mac_encoder_synthetic(
        encoder: NonNull<c_void>,
        y: *const u8,
        y_stride: usize,
        uv: *const u8,
        uv_stride: usize,
        keyframe: bool,
    ) -> i32;
    fn lowlat_mac_encoder_poll(
        encoder: NonNull<c_void>,
        sample: &mut *mut c_void,
        requested_keyframe: &mut bool,
    ) -> i32;
    fn lowlat_mac_encoder_wait(encoder: NonNull<c_void>, seconds: f64);
    fn lowlat_mac_sample_keyframe(sample: NonNull<c_void>) -> bool;
    fn CFRelease(value: NonNull<c_void>);
    fn CMSampleBufferGetFormatDescription(sample: NonNull<c_void>) -> *const c_void;
    fn CMSampleBufferGetDataBuffer(sample: NonNull<c_void>) -> *const c_void;
    fn CMBlockBufferGetDataLength(buffer: *const c_void) -> usize;
    fn CMBlockBufferCopyDataBytes(
        buffer: *const c_void,
        offset: usize,
        length: usize,
        destination: *mut u8,
    ) -> i32;
    fn CMVideoFormatDescriptionGetH264ParameterSetAtIndex(
        format: *const c_void,
        index: usize,
        data: &mut *const u8,
        size: &mut usize,
        count: *mut usize,
        nal_length: *mut i32,
    ) -> i32;
    fn CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(
        format: *const c_void,
        index: usize,
        data: &mut *const u8,
        size: &mut usize,
        count: *mut usize,
        nal_length: *mut i32,
    ) -> i32;
}

#[derive(Debug, Clone, Copy)]
struct Error(&'static str, i32);

impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "VideoToolbox {} (status {})", self.0, self.1)
    }
}

impl core::error::Error for Error {}

fn checked(code: i32, operation: &'static str) -> Result<(), Error> {
    if code == 0 {
        Ok(())
    } else {
        Err(Error(operation, code))
    }
}

const START_CODE: [u8; 4] = [0, 0, 0, 1];

fn append_nals(dst: &mut Vec<u8>, mut encoded: &[u8], nal_length: usize) -> Option<()> {
    if !(1..=4).contains(&nal_length) || encoded.is_empty() {
        return None;
    }
    while !encoded.is_empty() {
        let (length, rest) = encoded.split_at_checked(nal_length)?;
        let length = length
            .iter()
            .fold(0usize, |value, &byte| (value << 8) | usize::from(byte));
        let (nal, rest) = rest.split_at_checked(length)?;
        if nal.is_empty() {
            return None;
        }
        dst.extend_from_slice(&START_CODE);
        dst.extend_from_slice(nal);
        encoded = rest;
    }
    Some(())
}

struct Sample(NonNull<c_void>);

impl Drop for Sample {
    fn drop(&mut self) {
        // SAFETY: encoder_poll transferred a single retained sample.
        unsafe { CFRelease(self.0) };
    }
}

impl Sample {
    fn write(
        &self,
        codec: Codec,
        scratch: &mut Vec<u8>,
        output: &mut Vec<u8>,
    ) -> Result<bool, Error> {
        // SAFETY: the format, parameters and block buffer are all borrowed
        // from this retained sample for the duration of the call.
        unsafe {
            let format = CMSampleBufferGetFormatDescription(self.0);
            let block = CMSampleBufferGetDataBuffer(self.0);
            if format.is_null() || block.is_null() {
                return Err(Error("returned an incomplete sample", 0));
            }
            let keyframe = lowlat_mac_sample_keyframe(self.0);
            let parameter = match codec {
                Codec::H264 => CMVideoFormatDescriptionGetH264ParameterSetAtIndex,
                Codec::H265 => CMVideoFormatDescriptionGetHEVCParameterSetAtIndex,
            };
            let mut data = ptr::null();
            let mut size = 0;
            let mut count = 0;
            let mut nal_length = 0;
            checked(
                parameter(format, 0, &mut data, &mut size, &mut count, &mut nal_length),
                "could not read codec parameters",
            )?;
            output.clear();
            if keyframe {
                for index in 0..count {
                    if index > 0 {
                        checked(
                            parameter(
                                format,
                                index,
                                &mut data,
                                &mut size,
                                ptr::null_mut(),
                                ptr::null_mut(),
                            ),
                            "could not read codec parameters",
                        )?;
                    }
                    if data.is_null() || size == 0 {
                        return Err(Error("returned an empty parameter set", 0));
                    }
                    output.extend_from_slice(&START_CODE);
                    output.extend_from_slice(core::slice::from_raw_parts(data, size));
                }
            }
            scratch.resize(CMBlockBufferGetDataLength(block), 0);
            checked(
                CMBlockBufferCopyDataBytes(block, 0, scratch.len(), scratch.as_mut_ptr()),
                "could not copy the coded sample",
            )?;
            append_nals(output, scratch, usize::try_from(nal_length).unwrap_or(0))
                .ok_or(Error("returned malformed NAL units", 0))?;
            Ok(keyframe)
        }
    }
}

#[derive(Debug)]
struct VideoToolbox {
    encoder: NonNull<c_void>,
    codec: Codec,
    size: (u32, u32),
    scratch: Vec<u8>,
    output: Vec<u8>,
    failure: Option<Error>,
}

impl VideoToolbox {
    fn new(
        width: u32,
        height: u32,
        fps: u32,
        bitrate: u32,
        codec: Codec,
        quality: Quality,
    ) -> Result<Self, Error> {
        if width < 2
            || height < 2
            || width % 2 != 0
            || height % 2 != 0
            || fps == 0
            || i32::try_from(width).is_err()
            || i32::try_from(height).is_err()
            || i32::try_from(fps).is_err()
        {
            return Err(Error(
                "requires even, positive dimensions and a positive frame rate",
                0,
            ));
        }
        let mut status = 0;
        // SAFETY: all inputs are values, and status is writable.
        let encoder = unsafe {
            lowlat_mac_encoder_open(
                width,
                height,
                fps,
                bitrate,
                codec == Codec::H265,
                quality == Quality::LowestLatency,
                &mut status,
            )
        };
        Ok(Self {
            encoder: NonNull::new(encoder).ok_or(Error("hardware encoder unavailable", status))?,
            codec,
            size: (width, height),
            scratch: Vec::new(),
            output: Vec::new(),
            failure: None,
        })
    }

    fn submitted(&mut self, status: i32) -> Result<(), Error> {
        if let Err(error) = checked(status, "could not queue a frame") {
            if status == 1 || self.failure.is_some() {
                return Err(error);
            }
            // Give the loop one submission to collect so it sees a terminal
            // error even when the first native submission fails.
            lowlat_common::log_error!("stream: {error}");
            self.failure = Some(error);
        }
        Ok(())
    }
}

impl FromDevice for VideoToolbox {
    fn submit_from_device(&mut self, input: &Registration, force_keyframe: bool) -> bool {
        // SAFETY: the encoder and captured pixel buffer are both live.
        let status = unsafe { lowlat_mac_encoder_submit(self.encoder, input.0, force_keyframe) };
        self.submitted(status).is_ok()
    }
}

impl Encoder for VideoToolbox {
    type Error = Error;

    fn submit(
        &mut self,
        frame: &lowlat_capture::Frame<'_>,
        force_keyframe: bool,
    ) -> Result<(), Error> {
        let (w, h) = (frame.width as usize, frame.height as usize);
        if (frame.width, frame.height) != self.size
            || frame.luma.stride < w
            || frame.chroma.stride < w
            || frame.luma.bytes.len() / frame.luma.stride < h
            || frame.chroma.bytes.len() / frame.chroma.stride < h / 2
        {
            return Err(Error("received incompatible synthetic planes", 0));
        }
        // SAFETY: the two planes contain all rows read by the native copy.
        let status = unsafe {
            lowlat_mac_encoder_synthetic(
                self.encoder,
                frame.luma.bytes.as_ptr(),
                frame.luma.stride,
                frame.chroma.bytes.as_ptr(),
                frame.chroma.stride,
                force_keyframe,
            )
        };
        self.submitted(status)
    }

    fn poll(&mut self) -> Result<Poll<'_>, Error> {
        if let Some(error) = self.failure {
            return Err(error);
        }
        let mut sample = ptr::null_mut();
        let mut requested_keyframe = false;
        // SAFETY: poll writes one owned sample pointer when returning zero.
        let status =
            unsafe { lowlat_mac_encoder_poll(self.encoder, &mut sample, &mut requested_keyframe) };
        if status == 2 {
            return Ok(Poll::Dropped { requested_keyframe });
        }
        if status == 1 {
            return Ok(Poll::Pending);
        }
        let result = checked(status, "failed to encode a frame").and_then(|()| {
            let sample = Sample(NonNull::new(sample).ok_or(Error("returned no sample", 0))?);
            sample.write(self.codec, &mut self.scratch, &mut self.output)
        });
        match result {
            Ok(keyframe) => Ok(Poll::Ready {
                bitstream: &self.output,
                keyframe,
            }),
            Err(error) => {
                lowlat_common::log_error!("stream: {error}");
                self.failure = Some(error);
                Err(error)
            }
        }
    }

    fn reconfigure(&mut self, bitrate: u32) -> Result<(), Error> {
        checked(
            unsafe { lowlat_mac_encoder_bitrate(self.encoder, bitrate) },
            "could not set bitrate",
        )
    }

    fn wait_finished(&mut self, limit: Duration) -> bool {
        unsafe { lowlat_mac_encoder_wait(self.encoder, limit.as_secs_f64()) };
        true
    }
}

impl Drop for VideoToolbox {
    fn drop(&mut self) {
        // SAFETY: this is the only owner of the compression session.
        unsafe { lowlat_mac_encoder_close(self.encoder) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scale_fits_box_without_upscaling_and_keeps_even_dimensions() {
        assert_eq!(scaled((3840, 2160), (1280, 720)), (1280, 720));
        assert_eq!(scaled((3024, 1964), (1280, 720)), (1108, 720));
        assert_eq!(scaled((2160, 3840), (0, 720)), (404, 720));
        assert_eq!(scaled((640, 481), (1920, 1080)), (640, 480));
        assert_eq!(scaled((3024, 1964), (0, 0)), (3024, 1964));
    }

    #[test]
    fn parses_length_prefixed_nals_and_rejects_truncation() {
        let mut output = Vec::new();
        assert!(append_nals(&mut output, &[0, 2, 0x65, 3, 0, 1, 0x23], 2).is_some());
        assert_eq!(output, [0, 0, 0, 1, 0x65, 3, 0, 0, 0, 1, 0x23]);
        assert!(append_nals(&mut output, &[0, 3, 0x65], 2).is_none());
    }
    fn encode_one(encoder: &mut VideoToolbox) -> (Vec<u8>, bool) {
        let until = std::time::Instant::now() + Duration::from_secs(2);
        loop {
            match encoder.poll().unwrap() {
                Poll::Ready {
                    bitstream,
                    keyframe,
                } => return (bitstream.to_vec(), keyframe),
                Poll::Dropped { .. } => panic!("the hardware dropped a test frame"),
                Poll::Pending => {
                    assert!(std::time::Instant::now() < until, "encoder did not finish");
                    encoder.wait_finished(Duration::from_millis(10));
                }
            }
        }
    }

    #[test]
    #[ignore = "requires a Mac with VideoToolbox hardware encoding"]
    fn hardware_encodes_and_refreshes_both_codecs() {
        for (codec, parameter, idr, mask) in
            [(Codec::H264, 7, 5, 31), (Codec::H265, 0x40, 19 << 1, 126)]
        {
            // The stream writes these directly to the Parsec packetizer.
            let mut encoder =
                VideoToolbox::new(1280, 720, 60, 4_000_000, codec, Quality::LowestLatency).unwrap();
            let mut generator = lowlat_capture::synthetic::Synthetic::new(1280, 720);
            for index in 0..16 {
                if index == 8 {
                    encoder.reconfigure(2_000_000).unwrap();
                }
                let force_keyframe = index % 8 == 0;
                let frame = generator.acquire();
                encoder.submit(&frame, force_keyframe).unwrap();
                let (bytes, keyframe) = encode_one(&mut encoder);
                assert!(bytes.starts_with(&START_CODE));
                if force_keyframe {
                    assert!(keyframe, "the requested keyframe was not delivered");
                    assert_eq!(
                        bytes[4] & mask,
                        parameter,
                        "the access unit lacks codec parameters"
                    );
                    assert!(
                        bytes.windows(5).any(|nal| {
                            nal.starts_with(&START_CODE)
                                && (nal[4] & mask == idr
                                    || (codec == Codec::H265 && nal[4] & mask == (20 << 1)))
                        }),
                        "the forced refresh lacked an IDR"
                    );
                }
            }
        }
    }

    #[test]
    #[ignore = "requires a signed-in Mac with Screen Recording permission"]
    fn screencapturekit_feeds_scaled_surfaces_to_hardware() {
        assert_eq!(Display::capturable(), Capturable::Yes);
        let mode = Display::locate(None).unwrap();
        for bounds in [(1280, 720), (640, 480)] {
            let (width, height) = scaled((mode.width, mode.height), bounds);
            let mut display = Display::open(mode, width, height, 60).unwrap();
            let mut encoder = VideoToolbox::new(
                width,
                height,
                60,
                4_000_000,
                Codec::H264,
                Quality::LowestLatency,
            )
            .unwrap();
            let until = std::time::Instant::now() + Duration::from_secs(3);
            while display.wait_present(20).is_none() {
                assert!(
                    std::time::Instant::now() < until,
                    "no ScreenCaptureKit frames"
                );
            }
            display.acquire().unwrap();
            assert!(display.converted().unwrap().unwrap().changed);
            let frame = display.presented().unwrap();
            assert_eq!(frame.size(), (width as usize, height as usize));
            assert!(encoder.submit_from_device(frame, true));
            let (bytes, keyframe) = encode_one(&mut encoder);
            assert!(keyframe);
            assert!(bytes.starts_with(&START_CODE));
        }
    }
}
