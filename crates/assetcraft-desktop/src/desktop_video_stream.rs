//! Indexed video playback. Packet access and codec state remain on the viewer worker.
use std::{collections::VecDeque, io, path::Path, sync::Arc};

use super::{
    ByteSource, Cancel, CodecId, CodecParams, File, Format, HybridVideoDecoder, MAX_SAMPLE_BYTES,
    ReadSeekSource, ThumbError, VideoFrame, avi, decode_keyframe, failed, isobmff, matroska,
    mpegts, mxf, open_movie, playback_decoder, playback_packet_safe, supported,
};
use crate::desktop_movie_audio::{
    AudioTrackInfo, is_supported_audio_codec, normalize_language, normalize_mp4_handler_name,
};
use assetcraft::local_file;
use assetcraft_hwvideo::PlaybackFrame;

const VIDEO_READ_BYTES: usize = 1 << 30;
const MAX_PACKETS_PER_UPDATE: usize = 360;
const MAX_PACKETS_PER_PLAYBACK_UPDATE: usize = 8;
const MAX_BUFFERED_FRAMES: usize = 32;
// Stop requesting more packets at this threshold. Retain the final decoder
// batch intact, since delayed pictures cannot be requested again individually.
const MAX_BUFFERED_BYTES: usize = 128 << 20;
fn frame_bytes(frame: &PlaybackFrame) -> usize {
    match frame {
        PlaybackFrame::Planar(f) => f
            .planes()
            .iter()
            .chain(f.alpha())
            .map(|p| {
                use craft::video::frame::Samples;
                match p.samples() {
                    Samples::U8(v) => v.len(),
                    Samples::U16(v) => v.len().saturating_mul(2),
                }
            })
            .fold(0usize, usize::saturating_add),
        PlaybackFrame::Biplanar(f) => {
            let v = f.view();
            v.y_plane.len().saturating_add(v.uv_plane.len())
        }
        #[cfg(target_os = "linux")]
        PlaybackFrame::GpuBuffer(f) => usize::try_from(f.buffer().size()).unwrap_or(usize::MAX),
    }
}
const DEFAULT_FRAME_NS: i64 = 33_333_333;
const PLAYBACK_EDGE: u32 = 1440;
const STILL_EDGE: u32 = 2160;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    Playback(u32),
    Still,
}

impl Quality {
    fn edge(self) -> u32 {
        match self {
            Self::Playback(edge) => edge.clamp(1, PLAYBACK_EDGE),
            Self::Still => STILL_EDGE,
        }
    }
}

enum Container {
    Mp4(isobmff::Mp4File),
    Mkv(Box<matroska::MkvFile>),
    Avi(avi::AviFile),
    Mxf(mxf::MxfFile),
    Ts(mpegts::File, Vec<u8>),
}

#[derive(Clone, Copy)]
struct Sample {
    ns: i64,
    duration_ns: i64,
    size: u64,
    key: bool,
    entry: u32,
}

pub struct Video {
    stream: ReadSeekSource<File>,
    container: Container,
    track: usize,
    rotation: u8,
    samples: Vec<Sample>,
    timeline: Arc<[i64]>,
    sorted_keys: Vec<(i64, usize)>,
    duration: i64,
    audio_tracks: Vec<AudioTrackInfo>,
    cursor: usize,
    decoder: Option<HybridVideoDecoder>,
    entry: u32,
    ready: VecDeque<Arc<PlaybackFrame>>,
    current: Option<Arc<PlaybackFrame>>,
    presented: Option<(i64, Quality)>,
    large: bool,
    draft: bool,
    drained: bool,
    #[cfg(target_os = "linux")]
    gpu_interop: Option<assetcraft_hwvideo::VulkanCudaInterop>,
}

pub enum FrameUpdate<T> {
    Pending,
    Progress(Box<T>),
    Ready(Option<Box<T>>),
}

pub(crate) struct PlaybackPicture {
    pub(crate) frame: Arc<PlaybackFrame>,
    pub(crate) rotation: u8,
    pub(crate) edge: u32,
}

fn render_planar<T>(
    picture: &PlaybackFrame,
    rotation: u8,
    edge: u32,
    render: fn(&VideoFrame, u8, u32) -> Result<T, ThumbError>,
) -> Result<T, ThumbError> {
    match picture {
        PlaybackFrame::Planar(frame) => render(frame, rotation, edge),
        PlaybackFrame::Biplanar(surface) => {
            render(&surface.to_planar().map_err(failed)?, rotation, edge)
        }
        #[cfg(target_os = "linux")]
        PlaybackFrame::GpuBuffer(gpu_frame) => {
            render(&gpu_frame.to_planar().map_err(failed)?, rotation, edge)
        }
    }
}

impl PlaybackPicture {
    pub fn pixels(&self) -> Result<craft::egui::ColorImage, ThumbError> {
        render_planar(&self.frame, self.rotation, self.edge, super::player_pixels)
    }

    pub fn timestamp(&self, fallback: i64) -> i64 {
        self.frame.pts().unwrap_or(fallback)
    }
}

impl Video {
    pub fn open(path: &Path, format: Format, cancel: &Cancel) -> Result<Self, ThumbError> {
        let file = local_file::open_read(path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ThumbError::Missing
            } else {
                failed(error)
            }
        })?;
        if !file.metadata().map_err(failed)?.is_file() {
            return Err(ThumbError::Missing);
        }
        let stream = ReadSeekSource::new(file.try_clone().map_err(failed)?).map_err(failed)?;
        let src = frame_source(&stream, cancel);
        let container = match format {
            Format::Mp4 | Format::Mov => Container::Mp4(open_movie(&file, cancel)?),
            Format::WebM | Format::Mkv => {
                let file = matroska::open_with(
                    &src,
                    &matroska::OpenOptions {
                        index_limit: None,
                        ..Default::default()
                    },
                )
                .map_err(failed)?;
                if !file.indexed {
                    return Err(failed("The video index exceeds the playback scan budget"));
                }
                Container::Mkv(Box::new(file))
            }
            Format::Avi => Container::Avi(avi::open(&src).map_err(failed)?),
            Format::Mxf => Container::Mxf(mxf::open(&src).map_err(failed)?),
            Format::MpegTs => {
                if src.len() > 512 << 20 {
                    return Err(failed(
                        "The transport stream exceeds the playback scan budget",
                    ));
                }
                let mut bytes = vec![0; src.len() as usize];
                src.read_at(0, &mut bytes).map_err(failed)?;
                let file = mpegts::open(bytes.as_slice()).map_err(failed)?;
                Container::Ts(file, bytes)
            }
            _ => return Err(ThumbError::Unsupported),
        };
        let track = container
            .video_track()
            .ok_or_else(|| failed("No playable video track"))?;
        let (samples, rotation, duration) = container.describe(track)?;
        let (mut timeline, mut sorted_keys) = (Vec::with_capacity(samples.len()), Vec::new());
        let origin = if matches!(container, Container::Ts(..)) {
            samples.iter().map(|sample| sample.ns).min().unwrap_or(0)
        } else {
            0
        };
        let mut samples = samples;
        for (i, sample) in samples.iter_mut().enumerate() {
            sample.ns = sample.ns.saturating_sub(origin);
            if sample.ns >= 0 {
                timeline.push(sample.ns);
            }
            if sample.key {
                sorted_keys.push((sample.ns, i));
            }
        }
        timeline.sort_unstable();
        timeline.dedup();
        sorted_keys.sort_unstable();
        // A later presentation frame may precede the selected keyframe in packet
        // order. Start early enough to decode it too, so playback can continue
        // forward after the seek without losing an earlier packet.
        let mut preceding_key = None;
        for (index, sample) in samples.iter().enumerate() {
            if sample.key {
                preceding_key = Some(index);
            }
            if let Some(key) = preceding_key
                && let Some(bucket) = sorted_keys
                    .partition_point(|&(pts, _)| pts <= sample.ns)
                    .checked_sub(1)
            {
                sorted_keys[bucket].1 = sorted_keys[bucket].1.min(key);
            }
        }
        let mut earliest = usize::MAX;
        for (_, index) in sorted_keys.iter_mut().rev() {
            earliest = earliest.min(*index);
            *index = earliest;
        }
        let Some(&last) = timeline.last() else {
            return Err(ThumbError::Unsupported);
        };
        if sorted_keys.is_empty()
            || !supported(
                container
                    .params(track, samples[sorted_keys[0].1].entry)
                    .codec,
            )
        {
            return Err(ThumbError::Unsupported);
        }
        let sample_end = samples
            .iter()
            .map(|s| s.ns.saturating_add(s.duration_ns.max(1)))
            .max()
            .unwrap_or(last);
        let duration = duration
            .unwrap_or(sample_end.max(last.saturating_add(DEFAULT_FRAME_NS)))
            .max(last.saturating_add(1));
        let audio_tracks = container.audio_tracks();
        let params = container.params(track, samples[sorted_keys[0].1].entry);
        let large = params.width.unwrap_or(0).max(params.height.unwrap_or(0)) > STILL_EDGE;
        Ok(Self {
            stream,
            container,
            track,
            rotation,
            samples,
            timeline: timeline.into(),
            sorted_keys,
            duration,
            audio_tracks,
            cursor: 0,
            decoder: None,
            entry: 0,
            ready: VecDeque::new(),
            current: None,
            presented: None,
            large,
            draft: false,
            drained: false,
            #[cfg(target_os = "linux")]
            gpu_interop: None,
        })
    }

    #[cfg(target_os = "linux")]
    #[allow(dead_code)]
    pub fn set_gpu_interop(&mut self, interop: Option<assetcraft_hwvideo::VulkanCudaInterop>) {
        self.gpu_interop = interop.clone();
        if let Some(decoder) = &mut self.decoder {
            decoder.set_gpu_interop(interop);
        }
    }

    pub fn timeline(&self) -> Arc<[i64]> {
        Arc::clone(&self.timeline)
    }
    pub fn duration(&self) -> i64 {
        self.duration
    }
    pub fn audio_tracks(&self) -> &[AudioTrackInfo] {
        &self.audio_tracks
    }
    pub fn default_audio_track(&self) -> Option<usize> {
        if self.audio_tracks.is_empty() {
            return None;
        }
        self.audio_tracks
            .iter()
            .position(|track| track.is_default)
            .or(Some(0))
    }

    /// Decode the frame shown at `target`, reusing the reference pictures when possible.
    pub fn frame<T>(
        &mut self,
        target: i64,
        seek: bool,
        quality: Quality,
        cancel: &Cancel,
        render: fn(&VideoFrame, u8, u32) -> Result<T, ThumbError>,
    ) -> Result<FrameUpdate<T>, ThumbError> {
        self.frame_with(target, seek, quality, cancel, |picture, rotation, edge| {
            render_planar(picture, rotation, edge, render)
        })
    }

    pub fn playback_picture(
        &mut self,
        target: i64,
        seek: bool,
        edge: u32,
        cancel: &Cancel,
    ) -> Result<FrameUpdate<PlaybackPicture>, ThumbError> {
        self.frame_with(
            target,
            seek,
            Quality::Playback(edge),
            cancel,
            |frame, rotation, preview_edge| {
                #[cfg(target_os = "linux")]
                let preview_edge = if matches!(frame.as_ref(), PlaybackFrame::GpuBuffer(_)) {
                    edge
                } else {
                    preview_edge
                };
                Ok(PlaybackPicture {
                    frame: Arc::clone(frame),
                    rotation,
                    edge: preview_edge,
                })
            },
        )
    }

    pub(crate) fn frame_with<T>(
        &mut self,
        target: i64,
        seek: bool,
        quality: Quality,
        cancel: &Cancel,
        render: impl Fn(&Arc<PlaybackFrame>, u8, u32) -> Result<T, ThumbError>,
    ) -> Result<FrameUpdate<T>, ThumbError> {
        let target = target.clamp(self.timeline[0], self.duration.saturating_sub(1));
        let expected = self.timeline[self
            .timeline
            .partition_point(|pts| *pts <= target)
            .saturating_sub(1)];
        // A clip whose first presentation frame is a keyframe can show it without
        // waiting for the playback decoder to fill its reorder buffer.
        if !seek
            && quality == Quality::Still
            && self.decoder.is_none()
            && self.presented.is_none()
            && expected == self.timeline[0]
            && let Ok(at) = self
                .sorted_keys
                .binary_search_by_key(&expected, |&(pts, _)| pts)
        {
            let index = self.sorted_keys[at].1;
            let sample = self.samples[index];
            if sample.ns == expected && sample.size <= MAX_SAMPLE_BYTES {
                let src = frame_source(&self.stream, cancel);
                let params = self.container.params(self.track, sample.entry);
                if let Ok(bytes) = self.container.packet(&src, self.track, index)
                    && let Ok(frame) = decode_keyframe(&params, &bytes, expected)
                    && let Ok(image) = render(
                        &Arc::new(PlaybackFrame::Planar(frame)),
                        self.rotation,
                        quality.edge(),
                    )
                {
                    self.presented = Some((expected, quality));
                    return Ok(FrameUpdate::Ready(Some(Box::new(image))));
                }
            }
        }
        let draft = self.large && matches!(quality, Quality::Playback(_));
        let key = self.sorted_keys[self
            .sorted_keys
            .partition_point(|&(pts, _)| pts <= target)
            .saturating_sub(1)]
        .1;
        let current = self.current.as_ref().and_then(|frame| frame.pts());
        if seek {
            self.presented = None;
        }
        // Keep usable reference pictures for forward steps in the same GOP.
        // A later keyframe lets a late decoder catch up without replaying the previous GOP.
        if self.decoder.is_none()
            || self.draft != draft
            || current.is_some_and(|at| target < at)
            || (seek && current.is_none())
            || (key > self.cursor
                && (seek || current.is_some_and(|at| target.saturating_sub(at) > 500_000_000)))
        {
            self.cursor = key;
            if self.draft != draft {
                self.decoder = None;
            } else if let Some(decoder) = &mut self.decoder
                && decoder.reset().is_err()
            {
                self.decoder = None;
            }
            self.ready.clear();
            self.current = None;
            self.presented = None;
            self.drained = false;
            self.draft = draft;
        }
        let src = frame_source(&self.stream, cancel);
        let mut batches = 0;
        let packet_budget = match quality {
            Quality::Playback(_) => MAX_PACKETS_PER_PLAYBACK_UPDATE,
            Quality::Still => MAX_PACKETS_PER_UPDATE,
        };
        let complete = loop {
            if cancel.is_cancelled() {
                return Err(ThumbError::Cancelled);
            }
            while self
                .ready
                .front()
                .is_some_and(|frame| frame.pts().unwrap_or(0) <= target)
            {
                let next = self.ready.pop_front();
                if next.as_ref().and_then(|frame| frame.pts())
                    >= self.current.as_ref().and_then(|frame| frame.pts())
                {
                    self.current = next;
                }
            }
            // An invisible or dropped picture can leave a timeline mark without a
            // matching output. Bound lookahead even if the decoder skips that PTS.
            if self.current.as_ref().and_then(|frame| frame.pts()) == Some(expected)
                || self.drained
                || self.ready.len() >= MAX_BUFFERED_FRAMES
                || self
                    .ready
                    .iter()
                    .map(|f| frame_bytes(f))
                    .fold(0usize, usize::saturating_add)
                    >= MAX_BUFFERED_BYTES
            {
                break true;
            }
            if batches == packet_budget {
                if quality == Quality::Still {
                    return Ok(FrameUpdate::Pending);
                }
                break false;
            }
            batches += 1;
            let frames = if let Some(sample) = self.samples.get(self.cursor).copied() {
                if sample.size > MAX_SAMPLE_BYTES {
                    return Err(failed("A video packet exceeds the playback limit"));
                }
                let bytes = self.container.packet(&src, self.track, self.cursor)?;
                let params = self.container.params(self.track, sample.entry);
                let fresh = self.decoder.is_none() || self.entry != sample.entry;
                if !playback_packet_safe(&params, &bytes, fresh || sample.key) {
                    return Err(failed(
                        "A video packet is unsupported or exceeds the decoder limits",
                    ));
                }
                if fresh {
                    let threads = if self.large {
                        // Parallel codec jobs retain full-resolution reference pictures.
                        // Scale the pool down above UHD to stay within the codec's store budget.
                        let pixels = u64::from(params.width.unwrap_or(1))
                            * u64::from(params.height.unwrap_or(1));
                        let limit = (16 * 3840 * 2160 / pixels.max(1)).clamp(1, 16) as usize;
                        std::thread::available_parallelism().map_or(1, |n| n.get().min(limit))
                    } else {
                        1
                    };
                    let mut decoder = playback_decoder(&params, threads)?;
                    decoder.set_draft(draft);
                    #[cfg(target_os = "linux")]
                    decoder.set_gpu_interop(self.gpu_interop.clone());
                    self.decoder = Some(decoder);
                    self.entry = sample.entry;
                }
                let Some(decoder) = &mut self.decoder else {
                    return Err(ThumbError::Unsupported);
                };
                self.cursor += 1;
                decoder.decode_playback(&bytes, sample.ns).map_err(failed)?
            } else {
                self.drained = true;
                self.decoder
                    .as_mut()
                    .ok_or(ThumbError::Unsupported)?
                    .flush_playback()
                    .map_err(failed)?
            };
            if self.ready.len().saturating_add(frames.len()) > MAX_BUFFERED_FRAMES * 2 {
                return Err(failed("Too many buffered video frames"));
            }
            self.ready.extend(frames.into_iter().map(Arc::new));
            self.ready
                .make_contiguous()
                .sort_by_key(|frame| frame.pts());
        };
        let frame = self.current.as_ref().or_else(|| self.ready.front());
        let Some(frame) = frame else {
            return if complete {
                Err(failed("No video frame at this position"))
            } else {
                Ok(FrameUpdate::Pending)
            };
        };
        let ns = frame.pts().unwrap_or(target);
        if self.presented == Some((ns, quality)) {
            return Ok(if complete {
                FrameUpdate::Ready(None)
            } else {
                FrameUpdate::Pending
            });
        }
        let image = render(frame, self.rotation, quality.edge())?;
        self.presented = Some((ns, quality));
        Ok(if complete {
            FrameUpdate::Ready(Some(Box::new(image)))
        } else {
            FrameUpdate::Progress(Box::new(image))
        })
    }
}

struct FrameSource<'a> {
    stream: &'a ReadSeekSource<File>,
    bytes_left: std::cell::Cell<usize>,
    reads_left: std::cell::Cell<usize>,
    cancel: &'a Cancel,
}

impl ByteSource for FrameSource<'_> {
    fn len(&self) -> u64 {
        self.stream.len()
    }

    fn read_at(&self, offset: u64, bytes: &mut [u8]) -> io::Result<()> {
        if self.cancel.is_cancelled() {
            return Err(io::Error::other("Video preview cancelled"));
        }
        let (Some(remaining), Some(reads)) = (
            self.bytes_left.get().checked_sub(bytes.len()),
            self.reads_left.get().checked_sub(1),
        ) else {
            return Err(io::Error::other("Video preview exceeded the read limit"));
        };
        self.bytes_left.set(remaining);
        self.reads_left.set(reads);
        self.stream.read_at(offset, bytes)
    }
}

fn frame_source<'a>(stream: &'a ReadSeekSource<File>, cancel: &'a Cancel) -> FrameSource<'a> {
    FrameSource {
        stream,
        bytes_left: std::cell::Cell::new(VIDEO_READ_BYTES),
        reads_left: std::cell::Cell::new(2_000_000),
        cancel,
    }
}

fn ticks_ns(ticks: i64, scale: u32) -> i64 {
    (i128::from(ticks) * 1_000_000_000 / i128::from(scale.max(1)))
        .clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64
}

impl Container {
    fn video_track(&self) -> Option<usize> {
        match self {
            Self::Mp4(file) => file.track_of_kind(isobmff::TrackKind::Video),
            Self::Mkv(file) => file
                .track_of_kind(matroska::TrackKind::Video)
                .filter(|&i| file.tracks[i].frames_readable()),
            Self::Avi(file) => file
                .streams
                .iter()
                .position(|stream| stream.kind == avi::StreamKind::Video),
            Self::Mxf(file) => file.track_of_kind(mxf::TrackKind::Picture),
            Self::Ts(file, _) => file.find(mpegts::Kind::Video, |_| true),
        }
    }

    fn audio_tracks(&self) -> Vec<AudioTrackInfo> {
        let mut tracks = Vec::new();
        match self {
            Self::Mp4(file) => {
                for (index, track) in file.tracks.iter().enumerate() {
                    if track.kind != isobmff::TrackKind::Audio
                        || track.samples.is_empty()
                        || track.timescale == 0
                    {
                        continue;
                    }
                    let params = track.codec_params();
                    if !is_supported_audio_codec(params.codec) {
                        continue;
                    }
                    let offset = track
                        .edits
                        .iter()
                        .take_while(|edit| edit.media_time < 0)
                        .fold(0i64, |total, edit| {
                            total.saturating_add(
                                i64::try_from(edit.segment_duration).unwrap_or(i64::MAX),
                            )
                        });
                    let ordinal = tracks.len() + 1;
                    tracks.push(AudioTrackInfo {
                        container_index: index,
                        ordinal,
                        title: normalize_mp4_handler_name(&track.handler_name),
                        language: normalize_language(&track.language),
                        codec: params.codec.name(),
                        channels: params.channels.filter(|&c| c > 0),
                        offset_ns: ticks_ns(offset, file.timescale),
                        is_default: track.enabled,
                    });
                }
            }
            Self::Mkv(file) => {
                for (index, track) in file.tracks.iter().enumerate() {
                    if track.kind != matroska::TrackKind::Audio
                        || !track.frames_readable()
                        || track.samples.is_empty()
                    {
                        continue;
                    }
                    let params = track.codec_params();
                    if !is_supported_audio_codec(params.codec) {
                        continue;
                    }
                    let Some(first) = track.samples.first() else {
                        continue;
                    };
                    let language = track
                        .language_bcp47
                        .as_deref()
                        .and_then(normalize_language)
                        .or_else(|| normalize_language(&track.language));
                    let title =
                        (!track.name.trim().is_empty()).then(|| track.name.trim().to_owned());
                    let ordinal = tracks.len() + 1;
                    tracks.push(AudioTrackInfo {
                        container_index: index,
                        ordinal,
                        title,
                        language,
                        codec: params.codec.name(),
                        channels: params.channels.filter(|&c| c > 0),
                        offset_ns: track.ticks_to_ns(first.pts),
                        is_default: track.default,
                    });
                }
            }
            Self::Avi(file) => {
                for (index, stream) in file.streams.iter().enumerate() {
                    if stream.kind != avi::StreamKind::Audio || stream.chunks.is_empty() {
                        continue;
                    }
                    let params = stream.codec_params();
                    if !is_supported_audio_codec(params.codec) {
                        continue;
                    }
                    let title = stream
                        .name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let ordinal = tracks.len() + 1;
                    tracks.push(AudioTrackInfo {
                        container_index: index,
                        ordinal,
                        title,
                        language: None,
                        codec: params.codec.name(),
                        channels: params.channels.filter(|&c| c > 0),
                        offset_ns: 0,
                        is_default: ordinal == 1,
                    });
                }
            }
            Self::Mxf(file) => {
                for (index, track) in file.tracks.iter().enumerate() {
                    if track.kind != mxf::TrackKind::Sound || track.samples.is_empty() {
                        continue;
                    }
                    let params = track.codec_params();
                    if !is_supported_audio_codec(params.codec) {
                        continue;
                    }
                    let title = track
                        .name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let ordinal = tracks.len() + 1;
                    tracks.push(AudioTrackInfo {
                        container_index: index,
                        ordinal,
                        title,
                        language: None,
                        codec: params.codec.name(),
                        channels: params.channels.filter(|&c| c > 0),
                        offset_ns: 0,
                        is_default: ordinal == 1,
                    });
                }
            }
            Self::Ts(..) => {}
        }
        tracks
    }

    fn describe(&self, track: usize) -> Result<(Vec<Sample>, u8, Option<i64>), ThumbError> {
        let (samples, rotation, duration) = match self {
            Self::Mp4(file) => {
                let track = &file.tracks[track];
                let samples = track
                    .samples
                    .iter()
                    .enumerate()
                    .map(|(i, s)| Sample {
                        ns: ticks_ns(track.presentation_pts(i).unwrap_or(s.pts), track.timescale),
                        duration_ns: ticks_ns(i64::from(s.duration), track.timescale),
                        size: u64::from(s.size),
                        key: s.is_sync,
                        entry: s.description_index,
                    })
                    .collect();
                let duration = (!matches!(file.duration, 0 | u64::MAX | 0xffff_ffff))
                    .then(|| i64::try_from(file.duration).ok())
                    .flatten()
                    .map(|d| ticks_ns(d, file.timescale))
                    .filter(|&d| d > 0);
                (samples, track.display_rotation().unwrap_or(0), duration)
            }
            Self::Mkv(file) => {
                let track = &file.tracks[track];
                let samples = track
                    .samples
                    .iter()
                    .enumerate()
                    .map(|(i, s)| Sample {
                        ns: track.ticks_to_ns(s.pts),
                        duration_ns: track.ticks_to_ns(i64::try_from(s.duration).unwrap_or(0)),
                        size: track.sample_size(i).unwrap_or(u64::MAX),
                        key: s.keyframe,
                        entry: 0,
                    })
                    .collect();
                let rotation = track
                    .video
                    .as_ref()
                    .and_then(|video| video.display_rotation())
                    .unwrap_or(0);
                (
                    samples,
                    rotation,
                    file.duration_ns().and_then(|d| i64::try_from(d).ok()),
                )
            }
            Self::Avi(file) => {
                let track = &file.streams[track];
                let intra = matches!(
                    track.codec_params().codec,
                    CodecId::Mjpeg | CodecId::ProRes | CodecId::Dnxhd
                );
                let samples = track
                    .chunks
                    .iter()
                    .enumerate()
                    .map(|(i, s)| Sample {
                        ns: ticks_ns(
                            (i as i64).saturating_mul(i64::from(track.scale)),
                            track.rate,
                        ),
                        duration_ns: ticks_ns(i64::from(track.scale), track.rate),
                        size: u64::from(s.size),
                        key: s.key || intra,
                        entry: 0,
                    })
                    .collect();
                (samples, 0, None)
            }
            Self::Mxf(file) => {
                let track = &file.tracks[track];
                let rate = track.edit_rate.as_f64();
                if rate <= 0.0 || !rate.is_finite() {
                    return Err(failed("Invalid MXF frame rate"));
                }
                let ns = |pts: i64| (pts as f64 * 1_000_000_000.0 / rate) as i64;
                let samples = track
                    .samples
                    .iter()
                    .map(|s| Sample {
                        ns: ns(s.pts.saturating_sub(track.first_edit_unit())),
                        duration_ns: ns(1),
                        size: u64::from(s.size),
                        key: s.key,
                        entry: 0,
                    })
                    .collect();
                (samples, 0, track.duration.map(ns))
            }
            Self::Ts(file, _) => {
                let samples = file.streams[track]
                    .units
                    .iter()
                    .filter(|unit| unit.pts.is_some())
                    .count();
                if samples != file.streams[track].units.len() {
                    return Err(failed("The transport stream has incomplete timestamps"));
                }
                (
                    file.streams[track]
                        .units
                        .iter()
                        .map(|unit| Sample {
                            ns: ticks_ns(unit.pts.unwrap_or_default(), 90_000),
                            duration_ns: DEFAULT_FRAME_NS,
                            size: u64::from(unit.size),
                            key: unit.key,
                            entry: 0,
                        })
                        .collect(),
                    0,
                    None,
                )
            }
        };
        Ok((samples, rotation, duration))
    }

    fn packet(
        &self,
        source: &FrameSource<'_>,
        track: usize,
        i: usize,
    ) -> Result<Vec<u8>, ThumbError> {
        match self {
            Self::Mp4(file) => file.read_sample(source, track, i).map_err(failed),
            Self::Mkv(file) => file.read_sample(source, track, i).map_err(failed),
            Self::Avi(file) => file.read_chunk(source, track, i).map_err(failed),
            Self::Mxf(file) => file.read_sample(source, track, i).map_err(failed),
            Self::Ts(file, bytes) => file.read_unit(bytes.as_slice(), track, i).map_err(failed),
        }
    }

    fn params(&self, track: usize, entry: u32) -> CodecParams {
        match self {
            Self::Mp4(file) => file.tracks[track].codec_params_for(entry),
            Self::Mkv(file) => file.tracks[track].codec_params(),
            Self::Avi(file) => file.streams[track].codec_params(),
            Self::Mxf(file) => file.tracks[track].codec_params(),
            Self::Ts(file, _) => file.streams[track].codec_params(),
        }
    }
}
