//! The core's sound, played through the computer's default sound device and resampled to its rate. When
//! there's no sound device the samples are simply let go, and the core is still paced by the clock.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

/// At most this much sound waits to be played, so it never falls far behind the picture.
const MOST_WAITING_SECONDS: f64 = 0.2;

pub struct Audio {
    output: Option<Output>,
    /// The core's sample rate.
    from_rate: f64,
    /// Where the resampler is between the core's last two samples, from 0 to 1.
    phase: f64,
    last: (f32, f32),
    pub muted: bool,
}

struct Output {
    _stream: cpal::Stream,
    queue: Arc<Mutex<VecDeque<f32>>>,
    rate: f64,
}

impl Audio {
    pub fn open(from_rate: f64, silent: bool) -> Audio {
        let output = if silent { None } else { Output::open() };
        if output.is_none() && !silent {
            eprintln!("limoniter-retro: no sound device; carrying on silently");
        }
        Audio { output, from_rate: if from_rate > 0.0 { from_rate } else { 44100.0 }, phase: 0.0, last: (0.0, 0.0), muted: false }
    }

    pub fn set_rate(&mut self, from_rate: f64) {
        if from_rate > 0.0 {
            self.from_rate = from_rate;
        }
    }

    pub fn clear(&mut self) {
        if let Some(output) = &self.output {
            output.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clear();
        }
    }

    /// Takes the core's interleaved stereo samples, resampling them by straight lines between each pair.
    pub fn push(&mut self, samples: &[i16]) {
        let Some(output) = &self.output else { return };
        if self.muted {
            return;
        }
        let step = self.from_rate / output.rate;
        let mut queue = output.queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let most = (output.rate * MOST_WAITING_SECONDS) as usize * 2;
        for pair in samples.as_chunks::<2>().0 {
            let next = (f32::from(pair[0]) / 32768.0, f32::from(pair[1]) / 32768.0);
            while self.phase < 1.0 {
                let t = self.phase as f32;
                queue.push_back(self.last.0 + (next.0 - self.last.0) * t);
                queue.push_back(self.last.1 + (next.1 - self.last.1) * t);
                self.phase += step;
            }
            self.phase -= 1.0;
            self.last = next;
        }
        while queue.len() > most {
            queue.pop_front();
        }
    }
}

impl Output {
    fn open() -> Option<Output> {
        let device = cpal::default_host().default_output_device()?;
        let supported = device.default_output_config().ok()?;
        let config = supported.config();
        let channels = usize::from(config.channels).max(1);
        let queue = Arc::new(Mutex::new(VecDeque::with_capacity(config.sample_rate as usize)));
        let stream = match supported.sample_format() {
            SampleFormat::F32 => play::<f32>(&device, &config, queue.clone(), channels),
            SampleFormat::I16 => play::<i16>(&device, &config, queue.clone(), channels),
            SampleFormat::U16 => play::<u16>(&device, &config, queue.clone(), channels),
            SampleFormat::I32 => play::<i32>(&device, &config, queue.clone(), channels),
            _ => None,
        }?;
        stream.play().ok()?;
        Some(Output { _stream: stream, queue, rate: f64::from(config.sample_rate) })
    }
}

fn play<T: SizedSample + FromSample<f32>>(device: &cpal::Device, config: &cpal::StreamConfig, queue: Arc<Mutex<VecDeque<f32>>>, channels: usize) -> Option<cpal::Stream> {
    device
        .build_output_stream::<T, _, _>(
            *config,
            move |data: &mut [T], _| {
                let mut queue = queue.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                for frame in data.chunks_mut(channels) {
                    let (left, right) = if queue.len() >= 2 { (queue.pop_front().unwrap_or(0.0), queue.pop_front().unwrap_or(0.0)) } else { (0.0, 0.0) };
                    for (channel, sample) in frame.iter_mut().enumerate() {
                        *sample = T::from_sample(if channel % 2 == 0 { left } else { right });
                    }
                }
            },
            |error| eprintln!("limoniter-retro: sound: {error}"),
            None,
        )
        .ok()
}
