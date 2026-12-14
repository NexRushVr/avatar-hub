use std::thread;
use std::time::Duration;

use hub_core::audio::{to_mono_16k, write_wav_16k, Recorder};
use tempfile::tempdir_in;

#[test]
fn resample_48k_stereo_to_16k_mono() {
    let samples = [0.75, -0.25].repeat(48_000);
    let pcm = to_mono_16k(&samples, 2, 48_000);
    assert_eq!(pcm.len(), 16_000);
    assert!(pcm.iter().all(|&sample| (sample - 8192).abs() <= 1));
}

#[test]
fn wav_header() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = dir.path().join("notes-audio/1.wav");
    let pcm = [-32768, -400, 0, 400, 32767];
    write_wav_16k(&path, &pcm).unwrap();
    let mut reader = hound::WavReader::open(path).unwrap();
    let spec = reader.spec();
    assert_eq!(spec.channels, 1);
    assert_eq!(spec.sample_rate, 16_000);
    assert_eq!(spec.bits_per_sample, 16);
    assert_eq!(spec.sample_format, hound::SampleFormat::Int);
    assert_eq!(
        reader
            .samples::<i16>()
            .collect::<Result<Vec<_>, _>>()
            .unwrap(),
        pcm
    );
}

#[test]
#[ignore = "requires a real default microphone"]
fn live_record_2s() {
    let dir = tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let path = dir.path().join("notes-audio/1.wav");
    let recorder = Recorder::start().unwrap();
    thread::sleep(Duration::from_secs(2));
    let duration = recorder.stop(&path).unwrap();
    assert!((Duration::from_secs(1)..=Duration::from_secs(3)).contains(&duration));
    assert_eq!(
        hound::WavReader::open(path).unwrap().spec().sample_rate,
        16_000
    );
}
