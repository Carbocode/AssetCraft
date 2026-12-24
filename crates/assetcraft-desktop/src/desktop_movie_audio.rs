//! Range-backed streaming audio for MP4, QuickTime, Matroska/WebM, AVI, and MXF playback.
use assetcraft::Format;
use craft::audio::{LOOKAHEAD_PACKETS, TrackDecoder};
use craft::host::queue::Cancel;
use craft::media::{ByteSource, CodecId, ReadSeekSource, avi, isobmff, matroska, mxf};
use std::fs::File;

const MAX_PACKET_BYTES: u32 = 16 << 20;
const MAX_PREROLL_PACKETS: usize = 512;

/// Metadata describing a playable audio track inside a video container.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioTrackInfo {
    /// Index of the audio track in the container's track or stream list.
    pub container_index: usize,
    /// 1-based ordinal among playable audio tracks in the file.
    pub ordinal: usize,
    /// Optional human-readable track title.
    pub title: Option<String>,
    /// Optional normalized language code (BCP-47 or ISO 639-2).
    pub language: Option<String>,
    /// Human-readable audio codec name (e.g. "AAC", "Opus").
    pub codec: &'static str,
    /// Optional channel count reported by the container.
    pub channels: Option<u16>,
    /// Start offset in nanoseconds relative to the video timeline.
    pub offset_ns: i64,
    /// Whether the container flags this track as default/enabled.
    pub is_default: bool,
}

impl AudioTrackInfo {
    /// Human-readable label for the video player's audio track selector menu.
    pub fn display_label(&self) -> String {
        let mut parts = Vec::new();
        if let Some(title) = self.title.as_deref().filter(|s| !s.is_empty()) {
            parts.push(title.to_owned());
        }
        if let Some(lang) = self.language.as_deref() {
            let lang_text = match language_display_name(lang) {
                Some(name) => format!("{name} ({lang})"),
                None => lang.to_owned(),
            };
            let duplicate = self.title.as_deref().is_some_and(|title| {
                title.eq_ignore_ascii_case(lang)
                    || language_display_name(lang).is_some_and(|n| title.eq_ignore_ascii_case(n))
            });
            if !duplicate {
                parts.push(lang_text);
            }
        }
        let mut detail = self.codec.to_owned();
        if let Some(ch) = self.channels.filter(|&c| c > 0) {
            let ch_label = match ch {
                1 => String::from("Mono"),
                2 => String::from("Stereo"),
                6 => String::from("5.1"),
                8 => String::from("7.1"),
                n => format!("{n} ch"),
            };
            detail.push_str(" · ");
            detail.push_str(&ch_label);
        }
        if parts.is_empty() {
            format!("Track {} — {detail}", self.ordinal)
        } else {
            format!("Track {}: {} — {detail}", self.ordinal, parts.join(" · "))
        }
    }
}

pub(crate) fn is_supported_audio_codec(codec: CodecId) -> bool {
    matches!(
        codec,
        CodecId::Aac
            | CodecId::Opus
            | CodecId::Alac
            | CodecId::Mp3
            | CodecId::Pcm
            | CodecId::Flac
            | CodecId::Vorbis
    )
}

pub(crate) fn normalize_language(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('\0');
    if trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("und")
        || trimmed.eq_ignore_ascii_case("unknown")
        || trimmed.eq_ignore_ascii_case("zxx")
        || trimmed.eq_ignore_ascii_case("none")
    {
        return None;
    }
    Some(trimmed.to_owned())
}

pub(crate) fn normalize_mp4_handler_name(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_end_matches('\0');
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "soundhandler"
            | "core media audio"
            | "apple sound media handler"
            | "sound media handler"
            | "audiohandler"
    ) || lower.starts_with("isomedia ")
        || lower.starts_with("gpac ")
        || lower.starts_with("bento4 ")
    {
        return None;
    }
    Some(trimmed.to_owned())
}

pub(crate) fn language_display_name(code: &str) -> Option<&'static str> {
    let primary = code
        .split(['-', '_'])
        .next()
        .unwrap_or(code)
        .to_ascii_lowercase();
    match primary.as_str() {
        "en" | "eng" => Some("English"),
        "ja" | "jpn" => Some("Japanese"),
        "es" | "spa" => Some("Spanish"),
        "fr" | "fra" | "fre" => Some("French"),
        "de" | "deu" | "ger" => Some("German"),
        "it" | "ita" => Some("Italian"),
        "pt" | "por" => Some("Portuguese"),
        "zh" | "zho" | "chi" => Some("Chinese"),
        "ko" | "kor" => Some("Korean"),
        "ru" | "rus" => Some("Russian"),
        "ar" | "ara" => Some("Arabic"),
        "hi" | "hin" => Some("Hindi"),
        "nl" | "nld" | "dut" => Some("Dutch"),
        "pl" | "pol" => Some("Polish"),
        "sv" | "swe" => Some("Swedish"),
        "tr" | "tur" => Some("Turkish"),
        "uk" | "ukr" => Some("Ukrainian"),
        "vi" | "vie" => Some("Vietnamese"),
        "th" | "tha" => Some("Thai"),
        "cs" | "ces" | "cze" => Some("Czech"),
        "da" | "dan" => Some("Danish"),
        "fi" | "fin" => Some("Finnish"),
        "el" | "ell" | "gre" => Some("Greek"),
        "he" | "heb" => Some("Hebrew"),
        "hu" | "hun" => Some("Hungarian"),
        "id" | "ind" => Some("Indonesian"),
        "no" | "nor" | "nob" | "nno" => Some("Norwegian"),
        "ro" | "ron" | "rum" => Some("Romanian"),
        _ => None,
    }
}

enum AudioContainer {
    Mp4(isobmff::Mp4File),
    Mkv(Box<matroska::MkvFile>),
    Avi(avi::AviFile),
    Mxf(mxf::MxfFile),
}

pub(super) struct MovieAudio {
    source: ReadSeekSource<File>,
    container: AudioContainer,
    track: usize,
    decoder: TrackDecoder,
    packet_frames: Vec<u64>,
    next: usize,
    from: u64,
    skip: u64,
    end: u64,
}

struct OpenedAudio {
    container: AudioContainer,
    source: ReadSeekSource<File>,
    track: usize,
    params: craft::media::CodecParams,
    count: usize,
}

impl MovieAudio {
    pub(super) fn open_track(
        file: File,
        format: Format,
        track_index: Option<usize>,
        cancel: &Cancel,
    ) -> Result<Self, String> {
        let OpenedAudio {
            container,
            source,
            track,
            params,
            count,
        } = match format {
            Format::Mp4 | Format::Mov => Self::open_mp4(file, track_index, cancel)?,
            Format::Mkv | Format::WebM => Self::open_mkv(file, track_index)?,
            Format::Avi => Self::open_avi(file, track_index)?,
            Format::Mxf => Self::open_mxf(file, track_index)?,
            _ => return Err(String::from("Unsupported streaming audio container")),
        };
        let mut lookahead = Vec::with_capacity(count.min(LOOKAHEAD_PACKETS));
        for index in 0..count.min(LOOKAHEAD_PACKETS) {
            if cancel.is_cancelled() {
                return Err(String::from("Audio open cancelled"));
            }
            lookahead.push(read_packet(&container, &source, track, index)?);
        }
        let packets = lookahead.iter().map(Vec::as_slice).collect::<Vec<_>>();
        let decoder = TrackDecoder::new(&params, &packets).map_err(|error| error.to_string())?;
        let rate = decoder.sample_rate();
        let (packet_frames, skip, end) = match &container {
            AudioContainer::Mp4(movie) => {
                let audio = &movie.tracks[track];
                let base = audio.samples[0].dts;
                let frames: Vec<u64> = audio
                    .samples
                    .iter()
                    .map(|sample| {
                        ticks_to_frames(
                            sample.dts.saturating_sub(base).unsigned_abs(),
                            audio.timescale,
                            rate,
                        )
                    })
                    .collect();
                let last = audio
                    .samples
                    .last()
                    .ok_or_else(|| String::from("No audio packets"))?;
                let media_end = ticks_to_frames(
                    last.dts
                        .saturating_sub(base)
                        .unsigned_abs()
                        .saturating_add(u64::from(last.duration)),
                    audio.timescale,
                    rate,
                );
                let edit = match audio.edits.as_slice() {
                    [edit] => Some(edit),
                    [empty, edit] if empty.media_time < 0 => Some(edit),
                    _ => None,
                };
                let (skip, end) = edit
                    .filter(|edit| {
                        edit.media_time >= 0
                            && edit.media_rate == 0x0001_0000
                            && movie.timescale > 0
                    })
                    .map_or((0, media_end), |edit| {
                        let skip =
                            ticks_to_frames(edit.media_time.unsigned_abs(), audio.timescale, rate);
                        let end = if edit.segment_duration == 0 {
                            media_end
                        } else {
                            skip.saturating_add(ticks_to_frames(
                                edit.segment_duration,
                                movie.timescale,
                                rate,
                            ))
                            .min(media_end)
                        };
                        (skip, end)
                    });
                (frames, skip, end)
            }
            AudioContainer::Mkv(movie) => {
                let audio = &movie.tracks[track];
                let base_ns = audio
                    .samples
                    .first()
                    .map_or(0, |sample| audio.ticks_to_ns(sample.pts));
                let frames: Vec<u64> = audio
                    .samples
                    .iter()
                    .map(|sample| {
                        let ns =
                            audio.ticks_to_ns(sample.pts).saturating_sub(base_ns).max(0) as u64;
                        ns_to_frames(ns, rate)
                    })
                    .collect();
                let last_ns = audio.samples.last().map_or(0, |sample| {
                    let start = audio.ticks_to_ns(sample.pts).saturating_sub(base_ns).max(0);
                    let dur = audio
                        .ticks_to_ns(i64::try_from(sample.duration).unwrap_or(0))
                        .max(0);
                    start.saturating_add(dur) as u64
                });
                let total_ns = movie.duration_ns().unwrap_or(last_ns).max(last_ns);
                (frames, 0, ns_to_frames(total_ns, rate))
            }
            AudioContainer::Avi(movie) => {
                let audio = &movie.streams[track];
                let scale = audio.scale.max(1);
                let avi_rate = audio.rate.max(1);
                let frames: Vec<u64> = (0..audio.chunks.len())
                    .map(|i| {
                        ticks_to_frames((i as u64).saturating_mul(u64::from(scale)), avi_rate, rate)
                    })
                    .collect();
                let end = ticks_to_frames(
                    (audio.chunks.len() as u64).saturating_mul(u64::from(scale)),
                    avi_rate,
                    rate,
                );
                (frames, 0, end)
            }
            AudioContainer::Mxf(movie) => {
                let audio = &movie.tracks[track];
                let edit_rate = audio.edit_rate.as_f64();
                let edit_rate = if edit_rate > 0.0 && edit_rate.is_finite() {
                    edit_rate
                } else {
                    25.0
                };
                let base = audio.samples.first().map_or(0, |s| s.pts);
                let frames: Vec<u64> = audio
                    .samples
                    .iter()
                    .map(|sample| {
                        let ticks = sample.pts.saturating_sub(base).max(0) as f64;
                        ((ticks / edit_rate) * f64::from(rate)).round().max(0.0) as u64
                    })
                    .collect();
                let end = audio.samples.last().map_or(0, |sample| {
                    let ticks = sample.pts.saturating_sub(base).saturating_add(1).max(0) as f64;
                    ((ticks / edit_rate) * f64::from(rate)).round().max(0.0) as u64
                });
                (frames, 0, end)
            }
        };
        let mut reader = Self {
            source,
            container,
            track,
            decoder,
            packet_frames,
            next: 0,
            from: skip,
            skip,
            end,
        };
        reader.seek(0);
        Ok(reader)
    }

    fn open_mp4(
        file: File,
        track_index: Option<usize>,
        cancel: &Cancel,
    ) -> Result<OpenedAudio, String> {
        let movie = crate::desktop_video::open_movie(&file, cancel)
            .map_err(|error| format!("Could not read the audio index: {error:?}"))?;
        let source = ReadSeekSource::new(file).map_err(|error| error.to_string())?;
        let track = match track_index {
            Some(index)
                if movie
                    .tracks
                    .get(index)
                    .is_some_and(|t| t.kind == isobmff::TrackKind::Audio) =>
            {
                index
            }
            Some(_) => return Err(String::from("Selected audio track is unavailable")),
            None => movie
                .track_of_kind(isobmff::TrackKind::Audio)
                .ok_or_else(|| String::from("No audio track"))?,
        };
        let audio = &movie.tracks[track];
        if audio.samples.is_empty()
            || audio.timescale == 0
            || audio.samples.iter().any(|sample| {
                sample.size > MAX_PACKET_BYTES
                    || sample
                        .offset
                        .checked_add(u64::from(sample.size))
                        .is_none_or(|end| end > source.len())
            })
            || !audio.samples.is_sorted_by_key(|sample| sample.dts)
        {
            return Err(String::from(
                "Movie audio packets exceed the preview limits",
            ));
        }
        let params = audio.codec_params();
        let count = audio.samples.len();
        Ok(OpenedAudio {
            container: AudioContainer::Mp4(movie),
            source,
            track,
            params,
            count,
        })
    }

    fn open_mkv(file: File, track_index: Option<usize>) -> Result<OpenedAudio, String> {
        let source = ReadSeekSource::new(file).map_err(|error| error.to_string())?;
        let movie = matroska::open_with(
            &source,
            &matroska::OpenOptions {
                index_limit: None,
                ..Default::default()
            },
        )
        .map_err(|error| error.to_string())?;
        if !movie.indexed {
            return Err(String::from("Matroska audio index is unavailable"));
        }
        let track = match track_index {
            Some(index)
                if movie
                    .tracks
                    .get(index)
                    .is_some_and(|t| t.kind == matroska::TrackKind::Audio) =>
            {
                index
            }
            Some(_) => return Err(String::from("Selected audio track is unavailable")),
            None => movie
                .track_of_kind(matroska::TrackKind::Audio)
                .ok_or_else(|| String::from("No audio track"))?,
        };
        let audio = &movie.tracks[track];
        if !audio.frames_readable() || audio.samples.is_empty() {
            return Err(String::from("No readable audio packets"));
        }
        let params = audio.codec_params();
        let count = audio.samples.len();
        Ok(OpenedAudio {
            container: AudioContainer::Mkv(Box::new(movie)),
            source,
            track,
            params,
            count,
        })
    }

    fn open_avi(file: File, track_index: Option<usize>) -> Result<OpenedAudio, String> {
        let source = ReadSeekSource::new(file).map_err(|error| error.to_string())?;
        let movie = avi::open(&source).map_err(|error| error.to_string())?;
        let track = match track_index {
            Some(index)
                if movie
                    .streams
                    .get(index)
                    .is_some_and(|stream| stream.kind == avi::StreamKind::Audio) =>
            {
                index
            }
            Some(_) => return Err(String::from("Selected audio track is unavailable")),
            None => movie
                .streams
                .iter()
                .position(|stream| stream.kind == avi::StreamKind::Audio)
                .ok_or_else(|| String::from("No audio track"))?,
        };
        let audio = &movie.streams[track];
        if audio.chunks.is_empty() {
            return Err(String::from("No audio packets"));
        }
        let params = audio.codec_params();
        let count = audio.chunks.len();
        Ok(OpenedAudio {
            container: AudioContainer::Avi(movie),
            source,
            track,
            params,
            count,
        })
    }

    fn open_mxf(file: File, track_index: Option<usize>) -> Result<OpenedAudio, String> {
        let source = ReadSeekSource::new(file).map_err(|error| error.to_string())?;
        let movie = mxf::open(&source).map_err(|error| error.to_string())?;
        let track = match track_index {
            Some(index)
                if movie
                    .tracks
                    .get(index)
                    .is_some_and(|t| t.kind == mxf::TrackKind::Sound) =>
            {
                index
            }
            Some(_) => return Err(String::from("Selected audio track is unavailable")),
            None => movie
                .track_of_kind(mxf::TrackKind::Sound)
                .ok_or_else(|| String::from("No audio track"))?,
        };
        let audio = &movie.tracks[track];
        if audio.samples.is_empty() {
            return Err(String::from("No audio packets"));
        }
        let params = audio.codec_params();
        let count = audio.samples.len();
        Ok(OpenedAudio {
            container: AudioContainer::Mxf(movie),
            source,
            track,
            params,
            count,
        })
    }

    pub(super) fn info(&self) -> (u32, u16, Option<u64>) {
        (
            self.decoder.sample_rate(),
            self.decoder.channels(),
            Some(self.end.saturating_sub(self.skip)),
        )
    }

    pub(super) fn seek(&mut self, frame: u64) {
        self.from = self.skip.saturating_add(frame).min(self.end);
        let decode_from = self.from.saturating_sub(self.decoder.preroll() as u64);
        self.next = self
            .packet_frames
            .partition_point(|&start| start <= decode_from)
            .saturating_sub(1);
        self.decoder.reset();
    }

    pub(super) fn read(&mut self, write: &mut impl FnMut(f32)) -> Result<bool, String> {
        for _ in 0..MAX_PREROLL_PACKETS {
            if self.next >= self.packet_frames.len() || self.from >= self.end {
                return Ok(false);
            }
            let start = self.packet_frames[self.next];
            if start >= self.end {
                return Ok(false);
            }
            let packet = read_packet(&self.container, &self.source, self.track, self.next)?;
            self.next += 1;
            let block = self
                .decoder
                .decode(&packet)
                .map_err(|error| error.to_string())?;
            let from = self.from.saturating_sub(start).min(block.frames() as u64) as usize;
            let end = (self.end - start).min(block.frames() as u64) as usize;
            if from < end {
                for frame in from..end {
                    for channel in &block.channels {
                        write(channel[frame]);
                    }
                }
                return Ok(true);
            }
        }
        Err(String::from("Audio seek exceeds the preview packet limit"))
    }
}

fn read_packet(
    container: &AudioContainer,
    source: &ReadSeekSource<File>,
    track: usize,
    index: usize,
) -> Result<Vec<u8>, String> {
    match container {
        AudioContainer::Mp4(movie) => movie
            .read_sample(source, track, index)
            .map_err(|error| error.to_string()),
        AudioContainer::Mkv(movie) => movie
            .read_sample(source, track, index)
            .map_err(|error| error.to_string()),
        AudioContainer::Avi(movie) => movie
            .read_chunk(source, track, index)
            .map_err(|error| error.to_string()),
        AudioContainer::Mxf(movie) => movie
            .read_sample(source, track, index)
            .map_err(|error| error.to_string()),
    }
}

fn ticks_to_frames(ticks: u64, scale: u32, rate: u32) -> u64 {
    if scale == 0 {
        return 0;
    }
    u64::try_from(u128::from(ticks) * u128::from(rate) / u128::from(scale)).unwrap_or(u64::MAX)
}

fn ns_to_frames(ns: u64, rate: u32) -> u64 {
    u64::try_from(u128::from(ns) * u128::from(rate) / 1_000_000_000).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn movie_audio_rejects_unsupported_format_and_corrupt_containers() {
        let cancel = Cancel::default();
        for format in [
            Format::Mp4,
            Format::Mov,
            Format::Mkv,
            Format::WebM,
            Format::Avi,
            Format::Mxf,
            Format::Png,
        ] {
            let mut tmp = tempfile::NamedTempFile::new().unwrap();
            tmp.write_all(b"not a valid media container").unwrap();
            let file = File::open(tmp.path()).unwrap();
            assert!(
                MovieAudio::open_track(file, format, None, &cancel).is_err(),
                "expected error for corrupt {format:?}"
            );
        }
    }

    #[test]
    fn time_conversion_helpers_do_not_overflow() {
        assert_eq!(ns_to_frames(1_000_000_000, 48_000), 48_000);
        assert_eq!(ticks_to_frames(90_000, 90_000, 48_000), 48_000);
        assert_eq!(ticks_to_frames(100, 0, 48_000), 0);
    }
}
