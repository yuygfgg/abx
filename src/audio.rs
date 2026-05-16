use std::sync::{Arc, Mutex};

use anyhow::{Context, Result, bail};
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

#[derive(Clone)]
pub struct PlaybackBuffer {
    pub label: String,
    pub samples: Arc<Vec<f32>>,
    pub frames: usize,
}

impl PlaybackBuffer {
    pub fn new(label: impl Into<String>, samples: Vec<f32>) -> Self {
        let frames = samples.len() / 2;

        Self {
            label: label.into(),
            samples: Arc::new(samples),
            frames,
        }
    }
}

pub struct AudioEngine {
    _stream: cpal::Stream,
    shared: Arc<Mutex<PlaybackState>>,
    sample_rate: u32,
    fade_frames: usize,
}

#[derive(Debug, Clone, Copy)]
pub struct LoopInfo {
    pub start_seconds: f32,
    pub end_seconds: f32,
    pub length_seconds: f32,
}

impl AudioEngine {
    pub fn new() -> Result<Self> {
        let host = cpal::default_host();
        let device = host
            .default_output_device()
            .context("no default output audio device found")?;
        let supported_config = device
            .default_output_config()
            .context("failed to read default output config")?;
        let sample_format = supported_config.sample_format();
        let stream_config: cpal::StreamConfig = supported_config.into();
        let output_channels = stream_config.channels as usize;
        let sample_rate = stream_config.sample_rate.0;
        let fade_frames = ((sample_rate as f32) * 0.005).round().max(1.0) as usize;
        let shared = Arc::new(Mutex::new(PlaybackState::default()));

        let stream = match sample_format {
            cpal::SampleFormat::F32 => {
                build_stream::<f32>(&device, &stream_config, output_channels, shared.clone())?
            }
            cpal::SampleFormat::I16 => {
                build_stream::<i16>(&device, &stream_config, output_channels, shared.clone())?
            }
            cpal::SampleFormat::U16 => {
                build_stream::<u16>(&device, &stream_config, output_channels, shared.clone())?
            }
            _ => bail!("unsupported output sample format: {sample_format:?}"),
        };

        stream.play().context("failed to start output stream")?;

        Ok(Self {
            _stream: stream,
            shared,
            sample_rate,
            fade_frames,
        })
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn play(&self, buffer: &PlaybackBuffer) {
        let mut state = self.shared.lock().expect("audio state lock poisoned");

        if state.position >= buffer.frames {
            state.position = 0;
        }

        let next = buffer.samples.clone();
        let same_buffer = state
            .current
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, &next));

        if same_buffer {
            state.playing = true;
            return;
        }

        if state.playing {
            if let Some(from) = state.current.clone() {
                state.fade = Some(FadeState {
                    from,
                    to: next.clone(),
                    frame: 0,
                    total: self.fade_frames,
                });
            }
        } else {
            state.fade = None;
        }

        state.current = Some(next);
        state.playing = true;
    }

    pub fn restart_and_play(&self, buffer: &PlaybackBuffer) {
        let mut state = self.shared.lock().expect("audio state lock poisoned");
        state.position = state.loop_start_for(buffer.frames).unwrap_or(0);
        state.current = Some(buffer.samples.clone());
        state.fade = None;
        state.playing = true;
    }

    pub fn set_loop_window(&self, window_seconds: f32) -> Option<LoopInfo> {
        let mut state = self.shared.lock().expect("audio state lock poisoned");
        let window_frames =
            ((window_seconds.max(0.001)) * self.sample_rate as f32).round() as usize;

        state.set_loop_window(window_frames, self.sample_rate)
    }

    pub fn clear_loop(&self) {
        let mut state = self.shared.lock().expect("audio state lock poisoned");
        state.loop_range = None;
    }

    pub fn pause(&self) {
        let mut state = self.shared.lock().expect("audio state lock poisoned");
        state.playing = false;
        state.fade = None;
    }

    pub fn stop(&self) {
        let mut state = self.shared.lock().expect("audio state lock poisoned");
        state.playing = false;
        state.position = 0;
        state.fade = None;
        state.loop_range = None;
    }
}

#[derive(Default)]
struct PlaybackState {
    current: Option<Arc<Vec<f32>>>,
    fade: Option<FadeState>,
    loop_range: Option<LoopRange>,
    position: usize,
    playing: bool,
}

#[derive(Clone, Copy)]
struct LoopRange {
    start: usize,
    end: usize,
}

struct FadeState {
    from: Arc<Vec<f32>>,
    to: Arc<Vec<f32>>,
    frame: usize,
    total: usize,
}

impl PlaybackState {
    fn next_frame(&mut self) -> (f32, f32) {
        if !self.playing {
            return (0.0, 0.0);
        }

        let Some(current) = self.current.as_ref() else {
            self.playing = false;
            return (0.0, 0.0);
        };
        let current_frames = current.len() / 2;

        if let Some(range) = self.clamped_loop_range(current_frames) {
            if self.position >= range.end {
                self.position = range.start;
            }
        } else if self.position >= current_frames {
            self.playing = false;
            self.fade = None;
            return (0.0, 0.0);
        }

        let frame_index = self.position;
        let mut clear_fade = false;
        let out = if let Some(fade) = self.fade.as_mut() {
            let t = (fade.frame as f32 / fade.total as f32).clamp(0.0, 1.0);
            let (from_l, from_r) = read_stereo(&fade.from, frame_index);
            let (to_l, to_r) = read_stereo(&fade.to, frame_index);

            fade.frame += 1;
            if fade.frame >= fade.total {
                clear_fade = true;
            }

            (
                from_l.mul_add(1.0 - t, to_l * t),
                from_r.mul_add(1.0 - t, to_r * t),
            )
        } else {
            read_stereo(current, frame_index)
        };

        if clear_fade {
            self.fade = None;
        }

        self.position += 1;
        out
    }

    fn set_loop_window(&mut self, window_frames: usize, sample_rate: u32) -> Option<LoopInfo> {
        let current = self.current.as_ref()?;
        let frames = current.len() / 2;

        if frames == 0 {
            return None;
        }

        let window_frames = window_frames.max(1).min(frames);
        let anchor = self
            .loop_range
            .map(|range| range.end)
            .unwrap_or(self.position)
            .clamp(1, frames);
        let start = anchor.saturating_sub(window_frames);
        let end = anchor.max(start + 1).min(frames);
        let range = LoopRange { start, end };

        self.loop_range = Some(range);
        self.position = range.start;
        self.playing = true;

        Some(LoopInfo {
            start_seconds: range.start as f32 / sample_rate as f32,
            end_seconds: range.end as f32 / sample_rate as f32,
            length_seconds: (range.end - range.start) as f32 / sample_rate as f32,
        })
    }

    fn loop_start_for(&self, frames: usize) -> Option<usize> {
        self.clamped_loop_range(frames).map(|range| range.start)
    }

    fn clamped_loop_range(&self, frames: usize) -> Option<LoopRange> {
        let range = self.loop_range?;

        if frames == 0 {
            return None;
        }

        let start = range.start.min(frames - 1);
        let end = range.end.min(frames).max(start + 1);

        Some(LoopRange { start, end })
    }
}

fn read_stereo(samples: &[f32], frame: usize) -> (f32, f32) {
    let idx = frame * 2;
    if idx + 1 >= samples.len() {
        (0.0, 0.0)
    } else {
        (samples[idx], samples[idx + 1])
    }
}

fn build_stream<T>(
    device: &cpal::Device,
    config: &cpal::StreamConfig,
    output_channels: usize,
    shared: Arc<Mutex<PlaybackState>>,
) -> Result<cpal::Stream>
where
    T: cpal::Sample + cpal::SizedSample + cpal::FromSample<f32>,
{
    let err_fn = |err| eprintln!("audio output stream error: {err}");

    device
        .build_output_stream(
            config,
            move |output: &mut [T], _| write_output(output, output_channels, &shared),
            err_fn,
            None,
        )
        .context("failed to build output stream")
}

fn write_output<T>(output: &mut [T], output_channels: usize, shared: &Arc<Mutex<PlaybackState>>)
where
    T: cpal::Sample + cpal::FromSample<f32>,
{
    let mut state = shared.lock().expect("audio state lock poisoned");

    for frame in output.chunks_mut(output_channels) {
        let (left, right) = state.next_frame();
        let mono = (left + right) * 0.5;

        match frame.len() {
            0 => {}
            1 => frame[0] = T::from_sample(mono.clamp(-1.0, 1.0)),
            _ => {
                frame[0] = T::from_sample(left.clamp(-1.0, 1.0));
                frame[1] = T::from_sample(right.clamp(-1.0, 1.0));
                for extra in frame.iter_mut().skip(2) {
                    *extra = T::from_sample(0.0);
                }
            }
        }
    }
}
