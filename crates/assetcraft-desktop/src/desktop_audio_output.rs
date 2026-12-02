//! CPAL device output. Decoding and resampling stay on the preview worker.
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, Stream, SupportedStreamConfig};
use craft::host::queue::Cancel;
use std::sync::{
    Arc,
    atomic::{AtomicU32, Ordering},
    mpsc::{self, TryRecvError, TrySendError},
};
use std::time::{Duration, Instant};

pub(super) struct Device {
    device: cpal::Device,
    config: SupportedStreamConfig,
    _host: cpal::Host,
}

enum Event {
    Started(Instant),
    Drained(Instant),
    Error(String),
}

struct Callback {
    audio: mpsc::Receiver<Vec<f32>>,
    recycle: mpsc::SyncSender<Vec<f32>>,
    events: mpsc::SyncSender<Event>,
    volume: Arc<AtomicU32>,
    cancel: Cancel,
    block: Vec<f32>,
    offset: usize,
    started: bool,
    drained: bool,
    rate: u32,
    channels: usize,
}

impl Device {
    pub(super) fn open() -> Result<Self, String> {
        let host = cpal::default_host();
        #[cfg(target_os = "linux")]
        if host.id() == cpal::HostId::PipeWire {
            return Self::from_host(host).or_else(|pw_err| {
                let alsa = cpal::host_from_id(cpal::HostId::Alsa)
                    .map_err(|alsa_err| format!("{pw_err}; ALSA fallback: {alsa_err}"))?;
                Self::from_host(alsa)
                    .map_err(|alsa_err| format!("{pw_err}; ALSA fallback: {alsa_err}"))
            });
        }
        Self::from_host(host)
    }

    fn from_host(host: cpal::Host) -> Result<Self, String> {
        let device = host
            .default_output_device()
            .ok_or_else(|| String::from("No default audio output device is available"))?;
        let config = device
            .default_output_config()
            .map_err(|error| error.to_string())?;
        if !(1..=64).contains(&config.channels())
            || !(1_000..=384_000).contains(&config.sample_rate())
        {
            return Err("The default audio device has an unsupported output configuration".into());
        }
        Ok(Self {
            device,
            config,
            _host: host,
        })
    }

    pub(super) fn rate(&self) -> u32 {
        self.config.sample_rate()
    }

    pub(super) fn channels(&self) -> usize {
        usize::from(self.config.channels())
    }

    pub(super) fn play(
        &self,
        cancel: &Cancel,
        volume: Arc<AtomicU32>,
        mut next_block: impl FnMut() -> Result<Option<Vec<f32>>, String>,
        mut on_start: impl FnMut(Instant),
    ) -> Result<(), String> {
        let Some(first) = next_block()? else {
            return Ok(());
        };
        if cancel.is_cancelled() {
            return Ok(());
        }
        let (sender, audio) = mpsc::sync_channel(8);
        let (recycle, spent) = mpsc::sync_channel(10);
        let (events, receiver) = mpsc::sync_channel(16);
        sender.try_send(first).map_err(|error| error.to_string())?;
        let callback = Callback {
            audio,
            recycle,
            events,
            volume,
            cancel: cancel.clone(),
            block: Vec::new(),
            offset: 0,
            started: false,
            drained: false,
            rate: self.rate(),
            channels: self.channels(),
        };
        let mut sender = Some(sender);
        let mut pending = None;
        fill_queue(&mut sender, &mut pending, &mut next_block, cancel)?;
        if cancel.is_cancelled() {
            return Ok(());
        }
        let stream = self.open_stream(callback)?;
        stream.play().map_err(|error| error.to_string())?;

        let mut started = false;
        let mut drained = None;
        let start_deadline = Instant::now() + Duration::from_secs(3);
        let poll_timeout = if self.rate() > 96_000 {
            Duration::from_millis(2)
        } else {
            Duration::from_millis(4)
        };
        while !cancel.is_cancelled() {
            // Free spent audio buffers on the worker thread instead of the RT audio thread.
            while spent.try_recv().is_ok() {}
            fill_queue(&mut sender, &mut pending, &mut next_block, cancel)?;
            match receiver.recv_timeout(poll_timeout) {
                Ok(Event::Started(instant)) => {
                    started = true;
                    on_start(instant);
                }
                Ok(Event::Drained(instant)) => drained = Some(instant),
                Ok(Event::Error(error)) => return Err(error),
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err("The audio output stream stopped".into());
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if !started && Instant::now() >= start_deadline {
                        return Err("The audio device did not start playback".into());
                    }
                }
            }
            let now = Instant::now();
            if started && drained.is_some_and(|end| now >= end) {
                break;
            }
        }
        Ok(())
    }

    fn open_stream(&self, callback: Callback) -> Result<Stream, String> {
        match self.config.sample_format() {
            SampleFormat::F32 => self.build::<f32>(callback),
            SampleFormat::F64 => self.build::<f64>(callback),
            SampleFormat::I8 => self.build::<i8>(callback),
            SampleFormat::I16 => self.build::<i16>(callback),
            SampleFormat::I24 => self.build::<cpal::I24>(callback),
            SampleFormat::I32 => self.build::<i32>(callback),
            SampleFormat::I64 => self.build::<i64>(callback),
            SampleFormat::U8 => self.build::<u8>(callback),
            SampleFormat::U16 => self.build::<u16>(callback),
            SampleFormat::U24 => self.build::<cpal::U24>(callback),
            SampleFormat::U32 => self.build::<u32>(callback),
            SampleFormat::U64 => self.build::<u64>(callback),
            format => Err(format!("Unsupported audio output sample format: {format}")),
        }
    }

    fn build<T: SizedSample + FromSample<f32>>(
        &self,
        mut callback: Callback,
    ) -> Result<Stream, String> {
        let errors = callback.events.clone();
        self.device
            .build_output_stream(
                self.config.config(),
                move |samples: &mut [T], info| callback.write(samples, info.timestamp()),
                move |error| {
                    if !matches!(
                        error.kind(),
                        cpal::ErrorKind::Xrun | cpal::ErrorKind::RealtimeDenied
                    ) {
                        let _ = errors.try_send(Event::Error(error.to_string()));
                    }
                },
                None,
            )
            .map_err(|error| error.to_string())
    }
}

fn fill_queue(
    sender: &mut Option<mpsc::SyncSender<Vec<f32>>>,
    pending: &mut Option<Vec<f32>>,
    next_block: &mut impl FnMut() -> Result<Option<Vec<f32>>, String>,
    cancel: &Cancel,
) -> Result<(), String> {
    while !cancel.is_cancelled()
        && let Some(tx) = sender.as_ref()
    {
        let next = match pending.take() {
            Some(block) => Some(block),
            None => next_block()?,
        };
        match next {
            Some(block) => match tx.try_send(block) {
                Ok(()) => {}
                Err(TrySendError::Full(block)) => {
                    *pending = Some(block);
                    break;
                }
                Err(TrySendError::Disconnected(_)) => {
                    return Err("The audio device disconnected".into());
                }
            },
            None => *sender = None,
        }
    }
    Ok(())
}

impl Callback {
    fn write<T: SizedSample + FromSample<f32>>(
        &mut self,
        output: &mut [T],
        timestamp: cpal::OutputStreamTimestamp,
    ) {
        output.fill(T::from_sample(0.0));
        if self.cancel.is_cancelled() || self.drained {
            return;
        }
        let now = Instant::now();
        let latency = timestamp.playback.duration_since(timestamp.callback);
        let playback = now.checked_add(latency).unwrap_or(now);
        let volume = f32::from_bits(self.volume.load(Ordering::Relaxed)).clamp(0.0, 1.0);
        let mut written = 0;
        let mut drained = None;
        while written < output.len() {
            if self.offset >= self.block.len() {
                if self.block.capacity() > 0 {
                    let spent = std::mem::take(&mut self.block);
                    if let Err(TrySendError::Full(spent) | TrySendError::Disconnected(spent)) =
                        self.recycle.try_send(spent)
                    {
                        self.block = spent;
                        break;
                    }
                }
                match self.audio.try_recv() {
                    Ok(next) => {
                        self.block = next;
                        self.offset = 0;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        let time = Duration::from_secs_f64(
                            (written / self.channels) as f64 / f64::from(self.rate),
                        );
                        let end = playback.checked_add(time).unwrap_or(playback);
                        drained = Some(end);
                        break;
                    }
                }
            }
            let remaining = self.block.len() - self.offset;
            let count = remaining.min(output.len() - written);
            for (dest, &sample) in output[written..written + count]
                .iter_mut()
                .zip(&self.block[self.offset..self.offset + count])
            {
                let sample = if sample.is_finite() { sample } else { 0.0 };
                *dest = T::from_sample((sample * volume).clamp(-1.0, 1.0));
            }
            self.offset += count;
            written += count;
        }
        if written > 0 && !self.started {
            let _ = self.events.try_send(Event::Started(playback));
            self.started = true;
        }
        if let Some(end) = drained {
            let _ = self.events.try_send(Event::Drained(end));
            self.drained = true;
        }
    }
}
