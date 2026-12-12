//! Compressed source and seek metadata are shared. Decoder state lives on one worker only.
use crate::{desktop_apng, desktop_documents::failed, desktop_extra::PreparedLottie};
use assetcraft::Format;
use craft::{
    browse::thumbs::ThumbError,
    host::queue::Cancel,
    image_codecs::{ChannelLayout, Image},
};
use image::{AnimationDecoder, ImageDecoder};
use std::{io::Cursor, sync::Arc};
#[path = "desktop_animation/lottie.rs"]
mod lottie;
#[path = "desktop_animation/scan.rs"]
pub(crate) mod scan;
#[path = "desktop_animation/session.rs"]
mod session;
pub(crate) use session::AnimationSession;

const BUDGET: u64 = 128 << 20;
const LOOKAHEAD: u64 = 2;
const MAX_EDGE: u32 = 32_768;
const MAX_PIXELS: u64 = 100_000_000;

type Bytes = Arc<[u8]>;
enum AnimationSource {
    WebP(Bytes),
    Gif(Bytes),
    Apng(Bytes),
    Lottie(PreparedLottie),
}
pub(crate) struct AnimationTimeline {
    pub timestamps_ns: Arc<[i64]>,
    pub duration_ns: i64,
    pub stored_size: (u32, u32),
    pub display_size: (u32, u32),
    pub orientation: u16,
    pub loop_count: u32,
    capacity: usize,
}
pub(crate) struct Animation {
    source: AnimationSource,
    pub timeline: Arc<AnimationTimeline>,
}
pub(crate) struct Builder {
    pub size: (u32, u32),
    orientation: u16,
    pub loops: u32,
    pub starts: Vec<i64>,
    duration: i64,
}
impl Builder {
    pub fn new(size: (u32, u32), orientation: u16) -> Self {
        Self {
            size,
            orientation,
            loops: 0,
            starts: Vec::new(),
            duration: 0,
        }
    }
    fn push_ms(&mut self, ms: u32) -> Result<(), ThumbError> {
        self.push_ns(i64::from(ms) * 1_000_000)
    }
    pub fn push_ns(&mut self, ns: i64) -> Result<(), ThumbError> {
        if self.starts.len() >= 100_000 {
            return Err(failed("Animation exceeds 100,000 frames"));
        }
        let start = self.duration;
        self.duration = start
            .checked_add(ns.max(20_000_000))
            .ok_or_else(scan::invalid)?;
        self.starts.push(start);
        Ok(())
    }
    pub fn finish(self, reserved_canvases: u64) -> Result<Option<AnimationTimeline>, ThumbError> {
        if self.starts.len() < 2 {
            return Ok(None);
        }
        let (w, h) = self.size;
        let pixels = u64::from(w) * u64::from(h);
        if w > MAX_EDGE || h > MAX_EDGE || pixels == 0 || pixels > MAX_PIXELS {
            return Err(scan::invalid());
        }
        // Reserve decoder canvases, conversion scratch and the frame handed to egui.
        // Remaining slots hold the requested frame and up to two future frames.
        let capacity = (BUDGET / (pixels * 4))
            .saturating_sub(reserved_canvases)
            .min(1 + LOOKAHEAD) as usize;
        if capacity == 0 {
            return Err(failed("Animation exceeds the 128 MiB working memory limit"));
        }
        Ok(Some(AnimationTimeline {
            timestamps_ns: self.starts.into(),
            duration_ns: self.duration,
            stored_size: self.size,
            display_size: if (5..=8).contains(&self.orientation) {
                (h, w)
            } else {
                self.size
            },
            orientation: self.orientation,
            loop_count: self.loops,
            capacity,
        }))
    }
}
pub(crate) fn check(cancel: &Cancel) -> Result<(), ThumbError> {
    if cancel.is_cancelled() {
        Err(ThumbError::Cancelled)
    } else {
        Ok(())
    }
}
pub(crate) fn limits() -> image::Limits {
    let mut l = image::Limits::default();
    l.max_alloc = Some(BUDGET);
    l.max_image_width = Some(MAX_EDGE);
    l.max_image_height = Some(MAX_EDGE);
    l
}
impl Animation {
    pub fn prepare(
        bytes: &[u8],
        format: Format,
        edge: u32,
        cancel: &Cancel,
    ) -> Result<Option<Self>, ThumbError> {
        check(cancel)?;
        let (timeline, source): (_, fn(Bytes) -> AnimationSource) = match format {
            Format::WebP => (scan::webp(bytes, cancel)?, AnimationSource::WebP),
            Format::Gif => (scan::gif(bytes, cancel)?, AnimationSource::Gif),
            Format::Png => (desktop_apng::scan(bytes, cancel)?, AnimationSource::Apng),
            Format::Lottie | Format::DotLottie => {
                let clip = PreparedLottie::prepare(bytes, format, edge, cancel)?;
                return Ok(lottie::timeline(&clip)?.map(|timeline| Self {
                    timeline: Arc::new(timeline),
                    source: AnimationSource::Lottie(clip),
                }));
            }
            _ => return Ok(None),
        };
        Ok(timeline.map(|timeline| Self {
            timeline: Arc::new(timeline),
            source: source(bytes.into()),
        }))
    }
    pub fn stream(&self) -> Result<Stream<'_>, ThumbError> {
        let decoder = match &self.source {
            AnimationSource::WebP(b) => {
                let mut d = image_webp::WebPDecoder::new(Cursor::new(b.clone())).map_err(failed)?;
                d.set_memory_limit(BUDGET as usize);
                let loops = match d.loop_count() {
                    image_webp::LoopCount::Forever => 0,
                    image_webp::LoopCount::Times(n) => u32::from(n.get()),
                };
                if !d.is_animated()
                    || loops != self.timeline.loop_count
                    || d.dimensions() != self.timeline.stored_size
                    || d.num_frames() as usize != self.timeline.timestamps_ns.len()
                {
                    return Err(scan::invalid());
                }
                Decoder::WebP(Box::new(d))
            }
            AnimationSource::Gif(b) => {
                let mut d =
                    image::codecs::gif::GifDecoder::new(Cursor::new(b.clone())).map_err(failed)?;
                d.set_limits(limits()).map_err(failed)?;
                Decoder::Frames(d.into_frames())
            }
            AnimationSource::Apng(b) => Decoder::Frames(desktop_apng::frames(b.clone())?),
            AnimationSource::Lottie(clip) => Decoder::Lottie(clip),
        };
        Ok(Stream { decoder, next: 0 })
    }
}
enum Decoder<'a> {
    WebP(Box<image_webp::WebPDecoder<Cursor<Bytes>>>),
    Frames(image::Frames<'static>),
    Lottie(&'a PreparedLottie),
}
pub(crate) struct Stream<'a> {
    decoder: Decoder<'a>,
    next: usize,
}
impl Stream<'_> {
    pub fn read(&mut self, index: usize, cancel: &Cancel) -> Result<Image, ThumbError> {
        check(cancel)?;
        if let Decoder::Lottie(clip) = self.decoder {
            return clip.render_at(index, cancel);
        }
        if self.next > index {
            return Err(scan::invalid());
        }
        loop {
            check(cancel)?;
            let result = match &mut self.decoder {
                Decoder::WebP(d) => {
                    let (w, h) = d.dimensions();
                    let mut pixels = vec![0; d.output_buffer_size().ok_or_else(scan::invalid)?];
                    d.read_frame(&mut pixels).map_err(failed)?;
                    Image::from_u8(
                        w,
                        h,
                        if d.has_alpha() {
                            ChannelLayout::Rgba
                        } else {
                            ChannelLayout::Rgb
                        },
                        pixels,
                    )
                    .map_err(failed)?
                }
                Decoder::Frames(frames) => {
                    let f = frames
                        .next()
                        .ok_or_else(scan::invalid)?
                        .map_err(failed)?
                        .into_buffer();
                    Image::from_u8(f.width(), f.height(), ChannelLayout::Rgba, f.into_raw())
                        .map_err(failed)?
                }
                Decoder::Lottie(_) => return Err(scan::invalid()),
            };
            self.next += 1;
            if self.next > index {
                return Ok(result);
            }
        }
    }
}

#[cfg(test)]
#[path = "desktop_animation/tests.rs"]
mod tests;
