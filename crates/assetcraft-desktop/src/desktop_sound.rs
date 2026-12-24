//! Stream Craft-decoded PCM to the default desktop audio device.
#[path = "desktop_audio_output.rs"]
mod output;

use crate::desktop_movie_audio::MovieAudio;
use assetcraft::{Format, local_file};
use craft::audio::{DecodeOptions, Decoder, wav_range::WavRange};
use craft::audio_dsp::{
    channels::{Layout, Mixdown, convert_owned},
    resample::StreamResampler,
};
use craft::host::{
    Host, Wake,
    queue::{Cancel, JobQueue, Priority, QueueOptions},
};
use craft::media::ReadSeekSource;
use std::{
    collections::VecDeque,
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering},
    },
    time::Instant,
};

pub struct Sound {
    jobs: JobQueue<u64, Result<(), String>>,
    key: u64,
    volume: Arc<AtomicU32>,
    started: Arc<Mutex<Option<(u64, Instant)>>>,
    wake: Wake,
}

impl Sound {
    pub fn new(host: &Host, wake: Wake) -> Self {
        Self {
            jobs: JobQueue::new(
                host.jobs_shared().clone(),
                wake.clone(),
                QueueOptions {
                    lanes: 1,
                    name: "Play preview audio",
                    ..Default::default()
                },
            ),
            key: 0,
            volume: Arc::new(AtomicU32::new(1.0f32.to_bits())),
            started: Arc::new(Mutex::new(None)),
            wake,
        }
    }

    pub fn start(
        &mut self,
        path: PathBuf,
        format: Format,
        position: i64,
        offset: i64,
        audio_track: Option<usize>,
    ) {
        self.stop();
        let key = self.key;
        let started = Arc::clone(&self.started);
        let wake = self.wake.clone();
        let volume = Arc::clone(&self.volume);
        self.jobs.submit(key, Priority::VISIBLE, move |cancel| {
            let source = PcmSource::open(&path, format, position, offset, audio_track, cancel)?;
            let device = output::Device::open()?;
            let mut pcm = ResampledPcm::new(source, device.rate(), device.channels());
            device.play(
                cancel,
                volume,
                || pcm.next_block(cancel),
                |instant| {
                    if let Ok(mut started) = started.lock() {
                        *started = Some((key, instant));
                        wake.wake();
                    }
                },
            )
        });
    }

    pub fn stop(&mut self) {
        self.key = self.key.wrapping_add(1);
        self.jobs.reprioritize(|_, _| None);
    }

    pub fn set_volume(&self, volume: f64) {
        self.volume
            .store((volume as f32).to_bits(), Ordering::Relaxed);
    }

    pub fn receive_start(&self) -> Option<Instant> {
        self.started
            .lock()
            .ok()?
            .take()
            .and_then(|(key, at)| (self.key == key).then_some(at))
    }

    pub fn receive_completion(&self) -> Option<Result<(), String>> {
        std::iter::from_fn(|| self.jobs.try_recv())
            .find(|result| result.key == self.key)
            .map(|result| result.result)
    }
}

impl Drop for Sound {
    fn drop(&mut self) {
        self.stop();
    }
}

pub(super) struct PcmSource {
    reader: AudioReader,
    rate: u32,
    channels: usize,
    silence: u64,
    decoded: Vec<f32>,
    samples: VecDeque<f32>,
    consumed: u64,
    eof: bool,
}

impl PcmSource {
    pub(super) fn open(
        path: &Path,
        format: Format,
        position: i64,
        offset: i64,
        audio_track: Option<usize>,
        cancel: &Cancel,
    ) -> Result<Self, String> {
        let mut reader = AudioReader::open(path, format, audio_track, cancel)?;
        let (rate, channels, _) = reader.info();
        if channels == 0 || channels > 8 || !(8_000..=192_000).contains(&rate) {
            return Err("Audio channel count or sample rate is outside the playback range".into());
        }
        let relative = position.saturating_sub(offset);
        let frames =
            (u128::from(relative.unsigned_abs()) * u128::from(rate) / 1_000_000_000) as u64;
        if relative > 0 {
            reader.seek(frames)?;
        }
        Ok(Self {
            reader,
            rate,
            channels: usize::from(channels),
            silence: if relative < 0 { frames } else { 0 },
            decoded: Vec::new(),
            samples: VecDeque::new(),
            consumed: 0,
            eof: false,
        })
    }

    fn pull(&mut self, start: i64, count: usize, cancel: &Cancel) -> Result<Vec<Vec<f32>>, String> {
        let mut planar = vec![vec![0.0; count]; self.channels];
        let leading = (start.min(0).unsigned_abs() as usize).min(count);
        let start = start.max(0) as u64;
        if self.eof {
            return Ok(planar);
        }
        // Downsampling can advance past frames that the resampler will never request.
        let gap = start
            .checked_sub(self.consumed)
            .ok_or("Non-sequential audio read")? as usize;
        let span = gap + count - leading;
        let padded = self.silence.min(span as u64) as usize;
        self.silence -= padded as u64;
        self.consumed += padded as u64;
        for frame in padded..span {
            if cancel.is_cancelled() || self.eof {
                break;
            }
            if self.samples.is_empty() {
                self.decoded.clear();
                if !self.reader.read_pcm(&mut self.decoded)? {
                    self.eof = true;
                    break;
                }
                if self.decoded.is_empty() || !self.decoded.len().is_multiple_of(self.channels) {
                    return Err("The decoder returned an invalid audio block".into());
                }
                self.samples.extend(self.decoded.iter().copied());
            }
            for channel in &mut planar {
                let sample = self.samples.pop_front().unwrap_or_default();
                if frame >= gap {
                    channel[leading + frame - gap] = sample;
                }
            }
            self.consumed += 1;
        }
        Ok(planar)
    }
}

pub(super) struct ResampledPcm {
    source: PcmSource,
    resampler: Option<StreamResampler>,
    rate: u32,
    channels: usize,
    position: i64,
}

impl ResampledPcm {
    pub(super) fn new(source: PcmSource, rate: u32, channels: usize) -> Self {
        let resampler = (source.rate != rate).then(|| StreamResampler::new(source.rate, rate));
        Self {
            source,
            resampler,
            rate,
            channels,
            position: 0,
        }
    }

    pub(super) fn next_block(&mut self, cancel: &Cancel) -> Result<Option<Vec<f32>>, String> {
        const BLOCK: usize = 1024;
        let mut planar = if let Some(resampler) = &mut self.resampler {
            let mut error = None;
            let block = resampler.process(self.position, BLOCK, |start, frames| {
                match self.source.pull(start, frames, cancel) {
                    Ok(samples) => samples,
                    Err(failure) => {
                        error = Some(failure);
                        Vec::new()
                    }
                }
            });
            if let Some(error) = error {
                return Err(error);
            }
            block
        } else {
            self.source.pull(self.position, BLOCK, cancel)?
        };
        let frames = if self.source.eof {
            let source_frames = self.source.consumed
                + u64::from(self.resampler.is_some() && self.source.consumed > 0);
            let total = (u128::from(source_frames) * u128::from(self.rate))
                .div_ceil(u128::from(self.source.rate));
            total
                .saturating_sub(self.position as u128)
                .min(BLOCK as u128) as usize
        } else {
            BLOCK
        };
        if frames == 0 {
            return Ok(None);
        }
        self.position += frames as i64;
        if self.channels != planar.len() {
            let layout = Layout::from_channels(self.channels);
            if Layout::from_channels(planar.len()).channels() != planar.len() {
                return Err(format!(
                    "Cannot convert {} audio channels to {} without channel layout information",
                    planar.len(),
                    self.channels
                ));
            }
            // For an output with more channels than Craft can map, use the
            // stereo front pair and leave the other device channels silent.
            planar = convert_owned(planar, layout, Mixdown::default());
        }
        let mut interleaved = Vec::with_capacity(frames * self.channels);
        for frame in 0..frames {
            for channel in 0..self.channels {
                interleaved.push(planar.get(channel).map_or(0.0, |samples| samples[frame]));
            }
        }
        Ok(Some(interleaved))
    }
}

enum AudioReader {
    Movie(Box<MovieAudio>),
    Decode(Box<Decoder<'static>>),
    Wav {
        wav: WavRange<ReadSeekSource<File>>,
        at: u64,
    },
}

impl AudioReader {
    fn open(
        path: &Path,
        format: Format,
        audio_track: Option<usize>,
        cancel: &Cancel,
    ) -> Result<Self, String> {
        let file = local_file::open_read(path).map_err(|e| e.to_string())?;
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        if !metadata.is_file() {
            return Err(String::from("Original unavailable"));
        }
        if matches!(
            format,
            Format::Mp4 | Format::Mov | Format::Mkv | Format::WebM | Format::Avi | Format::Mxf
        ) {
            return Ok(Self::Movie(Box::new(MovieAudio::open_track(
                file,
                format,
                audio_track,
                cancel,
            )?)));
        }
        if metadata.len() > crate::desktop_video::AUDIO_FALLBACK_MAX_BYTES {
            if format != Format::Wav {
                // Some Craft fallback decoders read the entire file.
                return Err(String::from("Audio preview exceeds the file size limit"));
            }
            let source = ReadSeekSource::new(file).map_err(|e| e.to_string())?;
            let wav = WavRange::open(source, 64, 384_000).map_err(|e| e.to_string())?;
            return Ok(Self::Wav { wav, at: 0 });
        }
        Decoder::open(
            file,
            path.extension()
                .and_then(|ext| ext.to_str())
                .or(Some(format.as_str())),
            &DecodeOptions::default(),
        )
        .map(|decoder| Self::Decode(Box::new(decoder)))
        .map_err(|e| e.to_string())
    }

    fn info(&self) -> (u32, u16, Option<u64>) {
        match self {
            Self::Decode(decoder) => {
                let info = decoder.info();
                (
                    info.sample_rate,
                    info.channels,
                    decoder.length_known().then_some(info.frames),
                )
            }
            Self::Movie(movie) => movie.info(),
            Self::Wav { wav, .. } => (wav.rate, wav.channels, Some(wav.frames)),
        }
    }

    fn seek(&mut self, frame: u64) -> Result<(), String> {
        match self {
            Self::Movie(movie) => {
                movie.seek(frame);
                Ok(())
            }
            Self::Decode(decoder) => decoder.seek(frame).map(|_| ()).map_err(|e| e.to_string()),
            Self::Wav { wav, at } => {
                *at = frame.min(wav.frames);
                Ok(())
            }
        }
    }

    fn read_pcm(&mut self, samples: &mut Vec<f32>) -> Result<bool, String> {
        let mut write = |sample: f32| samples.push(sample);
        match self {
            Self::Movie(movie) => return movie.read(&mut write),
            Self::Decode(decoder) => loop {
                let Some(block) = decoder.next_block().map_err(|e| e.to_string())? else {
                    return Ok(false);
                };
                if block.frames() == 0 {
                    continue;
                }
                for frame in 0..block.frames() {
                    for channel in &block.channels {
                        write(channel[frame]);
                    }
                }
                break;
            },
            Self::Wav { wav, at } => {
                let count = wav.frames.saturating_sub(*at).min(2048);
                if count == 0 {
                    return Ok(false);
                }
                let raw = wav
                    .read_frames(*at, *at + count - 1)
                    .map_err(|e| e.to_string())?;
                for frame in 0..count as usize {
                    for channel in 0..usize::from(wav.channels) {
                        write(wav.sample(&raw, frame, channel));
                    }
                }
                *at += count;
            }
        }
        Ok(true)
    }
}

pub fn duration(path: &Path, format: Format, cancel: &Cancel) -> Result<i64, String> {
    let reader = AudioReader::open(path, format, None, cancel)?;
    let (rate, _, frames) = reader.info();
    frames
        .filter(|_| rate > 0)
        .and_then(|frames| {
            i64::try_from(u128::from(frames) * 1_000_000_000 / u128::from(rate)).ok()
        })
        .filter(|duration| *duration > 0)
        .ok_or_else(|| String::from("Duration is unavailable for this audio stream"))
}
