//! The microphone and speakers: 48 kHz mono in 20 ms frames, which is what
//! the call's Opus stream carries, converted to whatever the devices use.

use std::collections::VecDeque;
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, Sample, SampleFormat, SizedSample, Stream, StreamConfig};
use serde::{Deserialize, Serialize};

pub const RATE: u32 = 48_000;
/// Samples in one 20 ms frame.
pub const FRAME: usize = 960;
/// Playback drops the oldest sound beyond this, so the call never lags far behind.
const MAX_QUEUED: usize = RATE as usize / 4;

/// Sound waiting to be played, at [`RATE`], and a copy of what was played
/// for the echo canceller.
#[derive(Clone, Default)]
pub struct Playback {
    queue: Arc<Mutex<VecDeque<f32>>>,
    played: Arc<Mutex<VecDeque<f32>>>,
}

impl Playback {
    pub fn push(&self, samples: &[f32]) {
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        queue.extend(samples);
        let excess = queue.len().saturating_sub(MAX_QUEUED);
        queue.drain(..excess);
    }

    #[cfg(test)]
    fn queued(&self) -> usize {
        self.queue
            .lock()
            .map(|queue| queue.len())
            .unwrap_or_default()
    }

    /// Move what was played since last time into `out`.
    pub fn take_played(&self, out: &mut Vec<f32>) {
        if let Ok(mut played) = self.played.lock() {
            out.extend(played.drain(..));
        }
    }

    pub(super) fn pop(&self, out: &mut [f32]) {
        match self.queue.lock() {
            Ok(mut queue) => {
                for sample in out.iter_mut() {
                    *sample = queue.pop_front().unwrap_or(0.0);
                }
            }
            Err(_) => out.fill(0.0),
        }
        // Silence counts too: the echo canceller needs the whole timeline.
        if let Ok(mut played) = self.played.lock() {
            played.extend(out.iter());
            let excess = played.len().saturating_sub(RATE as usize);
            played.drain(..excess);
        }
    }
}

/// Open audio devices; sound stops when this is dropped.
pub struct Devices {
    _input: Stream,
    _output: Stream,
}

/// A microphone or speakers, as the user picks them.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct AudioDevice {
    pub id: String,
    pub name: String,
}

/// The devices for calls; `None` is whatever the system uses.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioChoice {
    pub microphone: Option<AudioDevice>,
    pub speakers: Option<AudioDevice>,
}

/// What there is to choose from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AudioDevices {
    pub microphones: Vec<AudioDevice>,
    pub speakers: Vec<AudioDevice>,
}

/// The connected devices. This asks the sound server, so not on the UI thread.
pub fn devices() -> AudioDevices {
    let host = cpal::default_host();
    let mut found = AudioDevices {
        microphones: host
            .input_devices()
            .map(|devices| devices.filter_map(|device| described(&device)).collect())
            .unwrap_or_default(),
        speakers: host
            .output_devices()
            .map(|devices| devices.filter_map(|device| described(&device)).collect())
            .unwrap_or_default(),
    };
    // PulseAudio also lists what each speaker plays as a source.
    found
        .microphones
        .retain(|device| !device.id.ends_with(".monitor"));
    for devices in [&mut found.microphones, &mut found.speakers] {
        devices.sort_by_key(|device| device.name.to_lowercase());
    }
    found
}

fn described(device: &cpal::Device) -> Option<AudioDevice> {
    let id = device.id().ok()?.to_string();
    let name = device
        .description()
        .map_or_else(|_| id.clone(), |description| description.name().to_owned());
    Some(AudioDevice { id, name })
}

/// Where the system's default devices are taken from. On Linux that is ALSA,
/// whose default follows along when the system's changes during a call.
fn default_host() -> cpal::Host {
    #[cfg(target_os = "linux")]
    if let Ok(host) = cpal::host_from_id(cpal::HostId::Alsa) {
        return host;
    }
    cpal::default_host()
}

/// Start the chosen microphone and speakers, or the system's where a chosen
/// one does not work; the second value then says so. The microphone's 20 ms
/// frames go to `frames`; what is pushed to `playback` is played.
pub fn open(
    choice: &AudioChoice,
    playback: &Playback,
    frames: &SyncSender<Vec<f32>>,
) -> Result<(Devices, Option<String>), String> {
    let (input, input_problem) = open_chosen(
        choice.microphone.as_ref(),
        |host| {
            host.input_devices()
                .ok()?
                .find_map(chosen(&choice.microphone))
        },
        || {
            default_host()
                .default_input_device()
                .ok_or("No microphone was found")
        },
        |device| open_input(device, frames.clone()),
    )?;
    let (output, output_problem) = open_chosen(
        choice.speakers.as_ref(),
        |host| {
            host.output_devices()
                .ok()?
                .find_map(chosen(&choice.speakers))
        },
        || {
            default_host()
                .default_output_device()
                .ok_or("No speakers or headphones were found")
        },
        |device| open_output(device, playback.clone()),
    )?;
    Ok((
        Devices {
            _input: input,
            _output: output,
        },
        input_problem.or(output_problem),
    ))
}

/// Picks the wanted device out of a list.
fn chosen(wanted: &Option<AudioDevice>) -> impl FnMut(cpal::Device) -> Option<cpal::Device> {
    move |device| {
        let id = device.id().ok()?.to_string();
        wanted
            .as_ref()
            .is_some_and(|wanted| wanted.id == id)
            .then_some(device)
    }
}

fn open_chosen(
    wanted: Option<&AudioDevice>,
    find: impl Fn(&cpal::Host) -> Option<cpal::Device>,
    default: impl Fn() -> Result<cpal::Device, &'static str>,
    open: impl Fn(&cpal::Device) -> Result<Stream, String>,
) -> Result<(Stream, Option<String>), String> {
    let start = |device: &cpal::Device| {
        let stream = open(device)?;
        stream.play().map_err(|error| error.to_string())?;
        Ok::<_, String>(stream)
    };
    let mut problem = None;
    if let Some(wanted) = wanted {
        match find(&cpal::default_host())
            .ok_or_else(|| String::from("it is not connected"))
            .and_then(|device| start(&device))
        {
            Ok(stream) => return Ok((stream, None)),
            Err(error) => {
                problem = Some(format!(
                    "Using the system default instead of {}: {error}",
                    wanted.name
                ));
            }
        }
    }
    Ok((start(&default()?)?, problem))
}

/// What to ask a sound server for: it converts to anything, but buffers
/// seconds of sound unless told not to.
fn server_config(device: &cpal::Device) -> Option<StreamConfig> {
    #[cfg(target_os = "linux")]
    if device
        .id()
        .is_ok_and(|id| id.host() == cpal::HostId::PulseAudio)
    {
        return Some(StreamConfig {
            channels: 1,
            sample_rate: RATE,
            buffer_size: cpal::BufferSize::Fixed(FRAME as u32),
        });
    }
    let _ = device;
    None
}

fn open_input(device: &cpal::Device, frames: SyncSender<Vec<f32>>) -> Result<Stream, String> {
    if let Some(config) = server_config(device) {
        return input_stream::<f32>(device, config, frames);
    }
    let supported = device
        .default_input_config()
        .map_err(|error| format!("The microphone cannot be opened: {error}"))?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    match format {
        SampleFormat::F32 => input_stream::<f32>(device, config, frames),
        SampleFormat::I16 => input_stream::<i16>(device, config, frames),
        SampleFormat::I32 => input_stream::<i32>(device, config, frames),
        SampleFormat::U16 => input_stream::<u16>(device, config, frames),
        other => Err(format!(
            "The microphone's {other} samples are not supported"
        )),
    }
}

fn input_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    frames: SyncSender<Vec<f32>>,
) -> Result<Stream, String>
where
    T: SizedSample,
    f32: FromSample<T>,
{
    let channels = config.channels.max(1) as usize;
    let mut resampler = Resampler::new(config.sample_rate, RATE);
    let mut mono = Vec::new();
    let mut resampled = Vec::new();
    let mut frame = Vec::with_capacity(FRAME);
    device
        .build_input_stream(
            config,
            move |data: &[T], _| {
                mono.clear();
                mono.extend(data.chunks(channels).map(|samples| {
                    samples
                        .iter()
                        .map(|&sample| f32::from_sample(sample))
                        .sum::<f32>()
                        / channels as f32
                }));
                resampled.clear();
                resampler.process(&mono, &mut resampled);
                for &sample in &resampled {
                    frame.push(sample);
                    if frame.len() == FRAME {
                        let full = std::mem::replace(&mut frame, Vec::with_capacity(FRAME));
                        // A stalled sender loses sound rather than the call.
                        if let Err(TrySendError::Disconnected(_)) = frames.try_send(full) {
                            return;
                        }
                    }
                }
            },
            |error| eprintln!("Microphone error: {error}"),
            None,
        )
        .map_err(|error| format!("The microphone cannot be opened: {error}"))
}

fn open_output(device: &cpal::Device, playback: Playback) -> Result<Stream, String> {
    if let Some(config) = server_config(device) {
        return output_stream::<f32>(device, config, playback);
    }
    let supported = device
        .default_output_config()
        .map_err(|error| format!("The speakers cannot be opened: {error}"))?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    match format {
        SampleFormat::F32 => output_stream::<f32>(device, config, playback),
        SampleFormat::I16 => output_stream::<i16>(device, config, playback),
        SampleFormat::I32 => output_stream::<i32>(device, config, playback),
        SampleFormat::U16 => output_stream::<u16>(device, config, playback),
        other => Err(format!("The speakers' {other} samples are not supported")),
    }
}

fn output_stream<T>(
    device: &cpal::Device,
    config: StreamConfig,
    playback: Playback,
) -> Result<Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = config.channels.max(1) as usize;
    let mut resampler = Resampler::new(RATE, config.sample_rate);
    let mut source = Vec::new();
    let mut resampled: VecDeque<f32> = VecDeque::new();
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _| {
                let wanted = data.len() / channels;
                while resampled.len() < wanted {
                    // Enough 48 kHz sound for what is missing, plus one sample
                    // so rounding never leaves the loop short.
                    let need = ((wanted - resampled.len()) as f64 / resampler.step).ceil() as usize;
                    source.resize(need.max(1), 0.0);
                    playback.pop(&mut source);
                    let mut out = Vec::new();
                    resampler.process(&source, &mut out);
                    resampled.extend(out);
                }
                for frame in data.chunks_mut(channels) {
                    let sample = T::from_sample(resampled.pop_front().unwrap_or(0.0));
                    frame.fill(sample);
                }
            },
            |error| eprintln!("Speaker error: {error}"),
            None,
        )
        .map_err(|error| format!("The speakers cannot be opened: {error}"))
}

/// Linear-interpolation sample rate conversion for a continuous stream.
struct Resampler {
    /// Input samples per output sample.
    step: f64,
    /// Where the next output sample falls, counting the previous call's last
    /// input sample as index 0.
    position: f64,
    last: f32,
}

impl Resampler {
    fn new(from: u32, to: u32) -> Self {
        Self {
            step: from as f64 / to.max(1) as f64,
            position: 1.0,
            last: 0.0,
        }
    }

    fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if input.is_empty() {
            return;
        }
        if self.step == 1.0 {
            out.extend_from_slice(input);
            return;
        }
        let at = |index: usize| {
            if index == 0 {
                self.last
            } else {
                input[index - 1]
            }
        };
        while self.position <= input.len() as f64 {
            let index = self.position.floor() as usize;
            let fraction = (self.position - index as f64) as f32;
            let a = at(index);
            let b = if index < input.len() {
                at(index + 1)
            } else {
                a
            };
            out.push(a + (b - a) * fraction);
            self.position += self.step;
        }
        self.position -= input.len() as f64;
        self.last = input[input.len() - 1];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_keeps_the_rate_across_calls() {
        let mut down = Resampler::new(48_000, 16_000);
        let mut up = Resampler::new(16_000, 48_000);
        let mut low = Vec::new();
        let mut high = Vec::new();
        for _ in 0..50 {
            let mut chunk = Vec::new();
            down.process(&[0.5; 960], &mut chunk);
            up.process(&chunk, &mut high);
            low.extend(chunk);
        }
        assert!((low.len() as i64 - 16_000).abs() <= 1, "{}", low.len());
        assert!((high.len() as i64 - 48_000).abs() <= 3, "{}", high.len());
        assert!(
            high[100..]
                .iter()
                .all(|&sample| (sample - 0.5).abs() < 1e-6)
        );
    }

    /// Opens real devices: a monitor of the speakers, which hears only what
    /// they play, and the speakers themselves, playing silence. Run by hand
    /// with `BETTER_SLACK_TEST_SINK=<sink name> cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn chosen_devices_carry_sound_promptly() {
        let sink = std::env::var("BETTER_SLACK_TEST_SINK").unwrap();
        println!("{:#?}", devices());
        let device = |id: String| {
            Some(AudioDevice {
                id,
                name: "test".into(),
            })
        };
        let choice = AudioChoice {
            microphone: device(format!("pulseaudio:{sink}.monitor")),
            speakers: device(format!("pulseaudio:{sink}")),
        };
        let playback = Playback::default();
        let (frames, received) = std::sync::mpsc::sync_channel(500);
        let mut counts = Vec::new();
        for _ in 0..2 {
            let (open, problem) = open(&choice, &playback, &frames).unwrap();
            assert_eq!(problem, None);
            // Let it settle, then count a second of it.
            std::thread::sleep(std::time::Duration::from_secs(1));
            let mut played = Vec::new();
            playback.take_played(&mut played);
            received.try_iter().count();
            std::thread::sleep(std::time::Duration::from_secs(1));
            played.clear();
            playback.take_played(&mut played);
            counts.push((received.try_iter().count(), played.len()));
            drop(open);
        }
        println!("frames and samples in a second: {counts:?}");
        for (heard, played) in counts {
            assert!((45..=55).contains(&heard), "{heard}");
            assert!((43_000..=53_000).contains(&played), "{played}");
        }
        let missing = AudioChoice {
            speakers: device("pulseaudio:gone".into()),
            ..choice
        };
        let (_open, problem) = open(&missing, &playback, &frames).unwrap();
        assert!(problem.unwrap().contains("not connected"));
    }

    #[test]
    fn playback_never_falls_far_behind() {
        let playback = Playback::default();
        for _ in 0..100 {
            playback.push(&[0.1; FRAME]);
        }
        assert_eq!(playback.queued(), MAX_QUEUED);
        let mut out = [1.0; 4];
        let idle = Playback::default();
        idle.pop(&mut out);
        assert_eq!(out, [0.0; 4]);
        let mut played = Vec::new();
        idle.take_played(&mut played);
        assert_eq!(played, [0.0; 4], "silence is played too");
        idle.take_played(&mut played);
        assert_eq!(played.len(), 4, "taken only once");
    }
}
