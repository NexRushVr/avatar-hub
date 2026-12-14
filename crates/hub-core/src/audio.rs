use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample};

use crate::{Error, Result};

const WAV_RATE: u32 = 16_000;

#[derive(Default)]
struct Recording {
    samples: Vec<f32>,
    error: Option<cpal::Error>,
}

pub struct Recorder {
    stream: cpal::Stream,
    data: Arc<Mutex<Recording>>,
    channels: u16,
    rate: u32,
}

impl Recorder {
    pub fn start() -> Result<Self> {
        let device = cpal::default_host()
            .default_input_device()
            .ok_or_else(|| Error::Other("no default microphone".into()))?;
        let supported = device.default_input_config().map_err(capture_error)?;
        let config = supported.config();
        let data = Arc::new(Mutex::new(Recording::default()));
        let stream = match supported.sample_format() {
            SampleFormat::I8 => input_stream::<i8>(&device, config, &data),
            SampleFormat::I16 => input_stream::<i16>(&device, config, &data),
            SampleFormat::I24 => input_stream::<cpal::I24>(&device, config, &data),
            SampleFormat::I32 => input_stream::<i32>(&device, config, &data),
            SampleFormat::I64 => input_stream::<i64>(&device, config, &data),
            SampleFormat::U8 => input_stream::<u8>(&device, config, &data),
            SampleFormat::U16 => input_stream::<u16>(&device, config, &data),
            SampleFormat::U32 => input_stream::<u32>(&device, config, &data),
            SampleFormat::U64 => input_stream::<u64>(&device, config, &data),
            SampleFormat::F32 => input_stream::<f32>(&device, config, &data),
            SampleFormat::F64 => input_stream::<f64>(&device, config, &data),
            format => {
                return Err(Error::Other(format!(
                    "unsupported microphone sample format: {format:?}"
                )))
            }
        }?;
        stream.play().map_err(capture_error)?;
        Ok(Self {
            stream,
            data,
            channels: config.channels,
            rate: config.sample_rate,
        })
    }

    pub fn stop(self, out_wav: &Path) -> Result<Duration> {
        drop(self.stream);
        let mut data = self
            .data
            .lock()
            .map_err(|_| Error::Other("microphone buffer poisoned".into()))?;
        if let Some(error) = data.error.take() {
            return Err(capture_error(error));
        }
        let pcm = to_mono_16k(&data.samples, self.channels, self.rate);
        write_wav_16k(out_wav, &pcm)?;
        Ok(Duration::from_secs_f64(
            pcm.len() as f64 / f64::from(WAV_RATE),
        ))
    }
}

fn input_stream<T: SizedSample>(
    device: &cpal::Device,
    config: cpal::StreamConfig,
    data: &Arc<Mutex<Recording>>,
) -> Result<cpal::Stream>
where
    f32: FromSample<T>,
{
    let audio = Arc::clone(data);
    let errors = Arc::clone(data);
    device
        .build_input_stream(
            config,
            move |samples: &[T], _| {
                if let Ok(mut data) = audio.lock() {
                    data.samples
                        .extend(samples.iter().map(|&sample| sample.to_sample::<f32>()));
                }
            },
            move |error| {
                if let Ok(mut data) = errors.lock() {
                    data.error.get_or_insert(error);
                }
            },
            None,
        )
        .map_err(capture_error)
}

fn capture_error(error: cpal::Error) -> Error {
    Error::Other(format!("microphone: {error}"))
}

pub fn to_mono_16k(samples: &[f32], channels: u16, rate: u32) -> Vec<i16> {
    if channels == 0 || rate == 0 {
        return Vec::new();
    }
    let mono: Vec<_> = samples
        .chunks_exact(usize::from(channels))
        .map(|frame| {
            frame.iter().map(|&sample| f64::from(sample)).sum::<f64>() / f64::from(channels)
        })
        .collect();
    let frames = (mono.len() as u64 * u64::from(WAV_RATE) / u64::from(rate)) as usize;
    let step = f64::from(rate) / f64::from(WAV_RATE);
    (0..frames)
        .map(|i| {
            let start = i as f64 * step;
            let first = start.floor() as usize;
            let sample = if rate <= WAV_RATE {
                let next = mono[(first + 1).min(mono.len() - 1)];
                mono[first] + start.fract() * (next - mono[first])
            } else {
                // Average the input interval for this output frame before decimating.
                let end = (start + step).min(mono.len() as f64);
                let interval = &mono[first..end.ceil() as usize];
                interval
                    .iter()
                    .enumerate()
                    .map(|(index, sample)| {
                        let left = (first + index) as f64;
                        sample * (end.min(left + 1.0) - start.max(left))
                    })
                    .sum::<f64>()
                    / (end - start)
            };
            (sample * 32768.0).round() as i16
        })
        .collect()
}

pub fn note_audio_path(data_dir: &Path, note_id: i64) -> PathBuf {
    data_dir.join("notes-audio").join(format!("{note_id}.wav"))
}

pub fn write_wav_16k(path: &Path, pcm: &[i16]) -> Result<()> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: WAV_RATE,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    let wav_error = |error| Error::Other(format!("write WAV {}: {error}", path.display()));
    let mut output = hound::WavWriter::create(path, spec).map_err(wav_error)?;
    for &sample in pcm {
        output.write_sample(sample).map_err(wav_error)?;
    }
    output.finalize().map_err(wav_error)
}
