//! H.264 encoding with OpenH264.
//!
//! This calls OpenH264 directly. Its safe wrapper, the `openh264` crate, refuses pictures over 2160
//! pixels high, such as the screen of a 16-inch MacBook Pro, and can't set how many slices a picture
//! is cut into, which large screens need to be encoded on several threads.

use std::{io, ptr, slice};

use openh264_sys2::{
    CAMERA_VIDEO_REAL_TIME, CONSTANT_ID, ENCODER_OPTION_TRACE_LEVEL, ISVCEncoder, RC_QUALITY_MODE,
    SEncParamExt, SFrameBSInfo, SM_FIXEDSLCNUM_SLICE, SSourcePicture, WELS_LOG_QUIET,
    source::APILoader, videoFormatI420,
};

use crate::picture::Picture;

/// Larger pictures are cut into slices, which are encoded at the same time. One thread is enough for
/// 1080p.
const PIXELS_PER_SLICE: usize = 1920 * 1088;

/// Players can only jump to a key frame, and each costs as much as a whole still picture.
const SECONDS_PER_KEY_FRAME: u32 = 4;

pub struct Encoder {
    /// Made by `WelsCreateSVCEncoder` and destroyed on drop.
    raw: *mut ISVCEncoder,
    size: (usize, usize),
    /// Describes the last encoded picture, which is in memory that OpenH264 owns.
    output: Box<SFrameBSInfo>,
}

/// Calls a function of the encoder. Only for a `raw` that came from `WelsCreateSVCEncoder` and is
/// not destroyed yet, with pointers that are valid during the call.
macro_rules! call {
    ($raw:expr, $function:ident $(, $argument:expr)*) => {
        match (**$raw).$function {
            Some(function) => check(function($raw $(, $argument)*)),
            None => check(-1),
        }
    };
}

fn check(code: i32) -> io::Result<()> {
    if code == 0 {
        return Ok(());
    }
    Err(io::Error::other(format!(
        "the H.264 encoder failed with code {code}"
    )))
}

impl Encoder {
    pub fn new((width, height): (usize, usize), fps: u32) -> io::Result<Self> {
        let mut raw = ptr::null_mut();
        // SAFETY: the pointer is valid, and OpenH264 stores the new encoder there.
        check(unsafe { APILoader::WelsCreateSVCEncoder(&mut raw) })?;
        if raw.is_null() {
            return Err(io::Error::other("the H.264 encoder could not be created"));
        }
        // From here on, dropping this destroys the encoder.
        let encoder = Self {
            raw,
            size: (width, height),
            output: Box::default(),
        };

        let mut quiet = WELS_LOG_QUIET;
        // SAFETY: `raw` was just created. This option reads one 32-bit integer.
        unsafe {
            call!(
                raw,
                SetOption,
                ENCODER_OPTION_TRACE_LEVEL,
                (&raw mut quiet).cast()
            )
        }?;

        let mut settings = SEncParamExt::default();
        // SAFETY: `raw` was just created, and `settings` is a place to write the defaults to.
        unsafe { call!(raw, GetDefaultParams, &mut settings) }?;

        // About 9 Mbit/s for 1080p30. Text needs far less. This only limits full-screen video,
        // where the quality may then drop to the higher `Qp`.
        let bits_per_second = width as f64 * height as f64 * f64::from(fps) * 0.15;
        settings.iTargetBitrate = bits_per_second as i32;
        settings.iRCMode = RC_QUALITY_MODE;
        settings.iMinQp = 20;
        settings.iMaxQp = 32;
        // The mode for screens makes smaller files but takes more than twice as long. Text looks
        // the same in both.
        settings.iUsageType = CAMERA_VIDEO_REAL_TIME;
        settings.iPicWidth = width as i32;
        settings.iPicHeight = height as i32;
        settings.fMaxFrameRate = fps as f32;
        settings.uiIntraPeriod = fps.saturating_mul(SECONDS_PER_KEY_FRAME);
        // Key frames repeat the same parameters, so the one copy in the MP4's index fits them all.
        settings.eSpsPpsIdStrategy = CONSTANT_ID;
        let slices = (width * height).div_ceil(PIXELS_PER_SLICE);
        settings.iMultipleThreadIdc = slices as u16;
        // Both of these could make a small change on screen go missing.
        settings.bEnableFrameSkip = false;
        settings.bEnableBackgroundDetection = false;

        let layer = &mut settings.sSpatialLayers[0];
        layer.iVideoWidth = settings.iPicWidth;
        layer.iVideoHeight = settings.iPicHeight;
        layer.fFrameRate = settings.fMaxFrameRate;
        layer.iSpatialBitrate = settings.iTargetBitrate;
        layer.iMaxSpatialBitrate = settings.iTargetBitrate;
        layer.sSliceArgument.uiSliceMode = SM_FIXEDSLCNUM_SLICE;
        layer.sSliceArgument.uiSliceNum = slices as u32;
        // What `Picture` holds: BT.709 primaries, the sRGB curve, the BT.709 matrix, and the
        // limited range.
        layer.bVideoSignalTypePresent = true;
        layer.bColorDescriptionPresent = true;
        layer.uiColorPrimaries = 1;
        layer.uiTransferCharacteristics = 13;
        layer.uiColorMatrix = 1;
        layer.bFullRange = false;

        // SAFETY: `raw` was just created, and OpenH264 copies the settings.
        unsafe { call!(raw, InitializeExt, &settings) }?;
        Ok(encoder)
    }

    /// Encodes a picture of the size given to [`Encoder::new`], and passes on each unit of the
    /// result. A unit starts with zeros and a one.
    pub fn encode(
        &mut self,
        picture: &Picture,
        millis: u64,
        mut unit: impl FnMut(&[u8]),
    ) -> io::Result<()> {
        if picture.size() != self.size {
            return Err(io::Error::other(
                "the picture doesn't have the size of the video",
            ));
        }
        let (width, height) = (self.size.0 as i32, self.size.1 as i32);
        let [luma, blue, red] = picture.planes().map(|plane| plane.as_ptr().cast_mut());
        let source = SSourcePicture {
            iColorFormat: videoFormatI420,
            iStride: [width, width / 2, width / 2, 0],
            pData: [luma, blue, red, ptr::null_mut()],
            iPicWidth: width,
            iPicHeight: height,
            uiTimeStamp: millis as i64,
            ..Default::default()
        };
        // SAFETY: `raw` lives as long as `self` and was initialised by `new`. The planes have the
        // size and strides given here, and the encoder only reads them, during this call.
        unsafe { call!(self.raw, EncodeFrame, &source, &mut *self.output) }?;

        for layer in self
            .output
            .sLayerInfo
            .iter()
            .take(self.output.iLayerNum as usize)
        {
            // SAFETY: the encoder filled in `iNalCount` lengths here. They stay valid until its
            // next call, which needs `&mut self`.
            let lengths =
                unsafe { slice::from_raw_parts(layer.pNalLengthInByte, layer.iNalCount as usize) };
            let mut start = layer.pBsBuf;
            for length in lengths {
                // SAFETY: the units follow each other in the buffer, with these lengths. It stays
                // valid for as long as the lengths do.
                unit(unsafe { slice::from_raw_parts(start, *length as usize) });
                // SAFETY: this is at most the end of the last unit.
                start = unsafe { start.add(*length as usize) };
            }
        }
        Ok(())
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: `raw` came from `WelsCreateSVCEncoder`, and nothing uses it after this. OpenH264
        // allows `Uninitialize` even when the encoder was never initialised.
        unsafe {
            let _ = call!(self.raw, Uninitialize);
            APILoader::WelsDestroySVCEncoder(self.raw);
        }
    }
}
