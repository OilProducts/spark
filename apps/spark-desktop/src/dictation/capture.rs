use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig};

pub(super) const MAX_SECONDS: u64 = 60;

#[derive(Default)]
pub(super) struct Audio {
    pub rate: u32,
    pub samples: Vec<f32>,
    error: Option<String>,
}

impl Audio {
    pub(super) fn append<T: Sample>(&mut self, data: &[T], channels: usize)
    where
        f32: FromSample<T>,
    {
        let remaining = self.rate as usize * MAX_SECONDS as usize - self.samples.len();
        self.samples
            .extend(data.chunks_exact(channels).take(remaining).map(|frame| {
                frame
                    .iter()
                    .map(|sample| sample.to_sample::<f32>())
                    .sum::<f32>()
                    / channels as f32
            }));
    }
}

pub(super) struct Recording {
    stream: Stream,
    audio: Arc<Mutex<Audio>>,
}

impl Recording {
    pub fn start() -> Result<Self, String> {
        let device = cpal::default_host()
            .default_input_device()
            .ok_or("No microphone found. Check your input device.")?;
        let input = device.default_input_config().map_err(|e| {
            format!("Cannot access the microphone. Check microphone permissions. {e}")
        })?;
        let config = input.config();
        match input.sample_format() {
            SampleFormat::F32 => Self::open::<f32>(&device, &config),
            SampleFormat::F64 => Self::open::<f64>(&device, &config),
            SampleFormat::I16 => Self::open::<i16>(&device, &config),
            SampleFormat::I24 => Self::open::<cpal::I24>(&device, &config),
            SampleFormat::I32 => Self::open::<i32>(&device, &config),
            SampleFormat::U16 => Self::open::<u16>(&device, &config),
            format => Err(format!(
                "Unsupported microphone format {format}. Choose a different input device."
            )),
        }
    }

    fn open<T: SizedSample>(device: &cpal::Device, config: &StreamConfig) -> Result<Self, String>
    where
        f32: FromSample<T>,
    {
        let channels = usize::from(config.channels);
        let rate = config.sample_rate;
        let audio = Arc::new(Mutex::new(Audio {
            rate,
            samples: Vec::with_capacity(rate as usize * MAX_SECONDS as usize),
            error: None,
        }));
        let data = audio.clone();
        let error = audio.clone();
        let stream = device
            .build_input_stream(
                config,
                move |samples: &[T], _| {
                    if let Ok(mut clip) = data.lock() {
                        clip.append(samples, channels);
                    }
                },
                move |e| {
                    if let Ok(mut clip) = error.lock() {
                        clip.error = Some(format!("Microphone input failed: {e}"));
                    }
                },
                None,
            )
            .map_err(|e| {
                format!("Cannot open the microphone. Check microphone permissions. {e}")
            })?;
        stream
            .play()
            .map_err(|e| format!("Cannot start the microphone: {e}"))?;
        Ok(Self { stream, audio })
    }

    pub fn finish(self) -> Result<Audio, String> {
        drop(self.stream);
        let mut audio = self.audio.lock().map_err(|_| "Microphone input failed.")?;
        if let Some(error) = audio.error.take() {
            return Err(error);
        }
        Ok(std::mem::take(&mut *audio))
    }
}
