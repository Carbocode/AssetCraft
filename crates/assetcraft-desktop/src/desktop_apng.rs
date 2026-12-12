use craft::host::queue::Cancel;
use craft::image_codecs::{AnimationFrame, ChannelLayout, CodecError, Format, Image, Limits};
use image::codecs::png::PngDecoder;
use image::{AnimationDecoder, ImageDecoder};
use std::io::{BufRead, Seek};

pub(super) fn decode(
    reader: impl BufRead + Seek,
    limits: Limits,
    frame_limit: usize,
    cancel: &Cancel,
) -> Result<Vec<AnimationFrame>, CodecError> {
    let malformed = |error: image::ImageError| CodecError::Malformed {
        format: Format::Png,
        message: error.to_string(),
    };
    let mut image_limits = image::Limits::default();
    image_limits.max_image_width = Some(limits.max_width);
    image_limits.max_image_height = Some(limits.max_height);
    image_limits.max_alloc = Some(limits.max_alloc);
    let mut decoder = PngDecoder::with_limits(reader, image_limits).map_err(malformed)?;
    if !decoder.is_apng().map_err(malformed)? {
        return Ok(Vec::new());
    }
    let (width, height) = decoder.dimensions();
    let pixels = u64::from(width) * u64::from(height);
    // The compositor keeps the current and previous canvases and a working subframe.
    let canvas_bytes = pixels.saturating_mul(4);
    let working_bytes = pixels.saturating_mul(32);
    let over_budget = || CodecError::LimitExceeded("Animated PNG preview memory limit".into());
    if pixels > limits.max_pixels || working_bytes.saturating_add(canvas_bytes) > limits.max_alloc {
        return Err(over_budget());
    }
    let profile = decoder.icc_profile().map_err(malformed)?;
    let mut frames = Vec::new();
    for frame in decoder
        .apng()
        .map_err(malformed)?
        .into_frames()
        .take(frame_limit)
    {
        if cancel.is_cancelled() {
            break;
        }
        let frame_bytes =
            canvas_bytes.saturating_add(profile.as_ref().map_or(0, |p| p.len() as u64));
        if working_bytes.saturating_add(frame_bytes.saturating_mul(frames.len() as u64 + 1))
            > limits.max_alloc
        {
            return Err(over_budget());
        }
        let frame = frame.map_err(malformed)?;
        let (numerator, denominator) = frame.delay().numer_denom_ms();
        let delay_ms = ((u64::from(numerator) + u64::from(denominator) / 2)
            / u64::from(denominator.max(1))) as u32;
        let pixels = frame.into_buffer();
        let mut image = Image::from_u8(width, height, ChannelLayout::Rgba, pixels.into_raw())?;
        image.icc = profile.clone();
        frames.push(AnimationFrame { image, delay_ms });
    }
    Ok(frames)
}
