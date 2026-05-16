use std::{
    fmt,
    fs::File,
    io::ErrorKind,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use rubato::{
    Resampler, SincFixedIn, SincInterpolationParameters, SincInterpolationType, WindowFunction,
};
use serde::Serialize;
use symphonia::{
    core::{
        audio::SampleBuffer, codecs::DecoderOptions, errors::Error as SymphoniaError,
        formats::FormatOptions, io::MediaSourceStream, meta::MetadataOptions, probe::Hint,
    },
    default::{get_codecs, get_probe},
};

use crate::{
    audio::PlaybackBuffer,
    project::{AudioPair, BatchProject},
};

const MAX_ALIGNMENT_SECONDS: f32 = 2.0;
const CORRELATION_SECONDS: f32 = 30.0;
const MIN_USABLE_FRAMES: usize = 1024;

#[derive(Clone)]
pub struct CachedGroup {
    pub name: String,
    pub a_path: PathBuf,
    pub b_path: PathBuf,
    pub trials: usize,
    pub a: PlaybackBuffer,
    pub b: PlaybackBuffer,
    pub report: ProcessingReport,
}

impl fmt::Debug for CachedGroup {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CachedGroup")
            .field("name", &self.name)
            .field("a_path", &self.a_path)
            .field("b_path", &self.b_path)
            .field("trials", &self.trials)
            .field("report", &self.report)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProcessingReport {
    pub sample_rate: u32,
    pub frames: usize,
    pub duration_seconds: f64,
    pub alignment_lag_samples: i64,
    pub alignment_lag_ms: f64,
    pub rms_a_before_gain: f32,
    pub rms_b_before_gain: f32,
    pub gain_a: f32,
    pub gain_b: f32,
    pub gain_a_db: f32,
    pub gain_b_db: f32,
}

pub fn process_project(project: BatchProject, output_sample_rate: u32) -> Result<Vec<CachedGroup>> {
    project.validate()?;

    project
        .groups
        .into_iter()
        .enumerate()
        .map(|(index, group)| {
            process_group(group, index + 1, project.default_trials, output_sample_rate)
        })
        .collect()
}

fn process_group(
    group: AudioPair,
    group_index: usize,
    default_trials: usize,
    output_sample_rate: u32,
) -> Result<CachedGroup> {
    let name = if group.name.trim().is_empty() {
        format!("Group {group_index}")
    } else {
        group.name.clone()
    };

    let decoded_a = decode_to_stereo_at_rate(&group.a, output_sample_rate)
        .with_context(|| format!("failed to decode A for {name}: {}", group.a.display()))?;
    let decoded_b = decode_to_stereo_at_rate(&group.b, output_sample_rate)
        .with_context(|| format!("failed to decode B for {name}: {}", group.b.display()))?;

    let lag_samples = estimate_alignment_lag(&decoded_a, &decoded_b, output_sample_rate);
    let (mut aligned_a, mut aligned_b, frames) =
        align_and_trim(&decoded_a, &decoded_b, lag_samples)?;

    if frames < MIN_USABLE_FRAMES {
        bail!("{name} is too short after alignment");
    }

    let rms_a = rms(&aligned_a);
    let rms_b = rms(&aligned_b);
    let (gain_a, gain_b) = loudness_match_gains(rms_a, rms_b);
    let trials = group.resolved_trials(default_trials);

    apply_gain(&mut aligned_a, gain_a);
    apply_gain(&mut aligned_b, gain_b);

    let report = ProcessingReport {
        sample_rate: output_sample_rate,
        frames,
        duration_seconds: frames as f64 / output_sample_rate as f64,
        alignment_lag_samples: lag_samples,
        alignment_lag_ms: lag_samples as f64 * 1000.0 / output_sample_rate as f64,
        rms_a_before_gain: rms_a,
        rms_b_before_gain: rms_b,
        gain_a,
        gain_b,
        gain_a_db: gain_to_db(gain_a),
        gain_b_db: gain_to_db(gain_b),
    };

    Ok(CachedGroup {
        name: name.clone(),
        a_path: group.a,
        b_path: group.b,
        trials,
        a: PlaybackBuffer::new(format!("{name} A"), aligned_a),
        b: PlaybackBuffer::new(format!("{name} B"), aligned_b),
        report,
    })
}

fn decode_to_stereo_at_rate(path: &Path, target_sample_rate: u32) -> Result<Vec<f32>> {
    let decoded = decode_file_to_stereo(path)?;

    if decoded.sample_rate == target_sample_rate {
        Ok(decoded.samples)
    } else {
        resample_sinc_stereo(&decoded.samples, decoded.sample_rate, target_sample_rate)
    }
}

struct DecodedAudio {
    sample_rate: u32,
    samples: Vec<f32>,
}

fn decode_file_to_stereo(path: &Path) -> Result<DecodedAudio> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    let media_source = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();

    if let Some(extension) = path.extension().and_then(|value| value.to_str()) {
        hint.with_extension(extension);
    }

    let probed = get_probe()
        .format(
            &hint,
            media_source,
            &FormatOptions::default(),
            &MetadataOptions::default(),
        )
        .context("failed to probe audio format")?;
    let mut format = probed.format;
    let track = format
        .default_track()
        .context("audio file has no default track")?;
    let track_id = track.id;
    let codec_params = &track.codec_params;
    let mut decoder = get_codecs()
        .make(codec_params, &DecoderOptions::default())
        .context("failed to create decoder")?;

    let mut output = Vec::new();
    let mut sample_rate = codec_params.sample_rate.unwrap_or(0);

    loop {
        let packet = match format.next_packet() {
            Ok(packet) => packet,
            Err(SymphoniaError::IoError(err)) if err.kind() == ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err).context("failed to read audio packet"),
        };

        if packet.track_id() != track_id {
            continue;
        }

        let decoded = match decoder.decode(&packet) {
            Ok(decoded) => decoded,
            Err(SymphoniaError::DecodeError(_)) => continue,
            Err(err) => return Err(err).context("failed to decode audio packet"),
        };

        let spec = *decoded.spec();
        sample_rate = spec.rate;
        let channels = spec.channels.count();
        let mut sample_buffer = SampleBuffer::<f32>::new(decoded.capacity() as u64, spec);
        sample_buffer.copy_interleaved_ref(decoded);
        append_as_stereo(sample_buffer.samples(), channels, &mut output);
    }

    if output.is_empty() {
        bail!("decoded audio contains no samples");
    }

    if sample_rate == 0 {
        bail!("decoded audio has no sample rate");
    }

    Ok(DecodedAudio {
        sample_rate,
        samples: output,
    })
}

fn append_as_stereo(input: &[f32], channels: usize, output: &mut Vec<f32>) {
    if channels == 0 {
        return;
    }

    for frame in input.chunks(channels) {
        let left = frame[0];
        let right = if channels == 1 {
            frame[0]
        } else {
            frame.get(1).copied().unwrap_or(left)
        };

        output.push(left);
        output.push(right);
    }
}

fn resample_sinc_stereo(samples: &[f32], from_rate: u32, to_rate: u32) -> Result<Vec<f32>> {
    if samples.is_empty() || from_rate == to_rate {
        return Ok(samples.to_vec());
    }

    let input_frames = samples.len() / 2;
    if input_frames == 0 {
        return Ok(Vec::new());
    }

    let output_frames = ((input_frames as u128 * to_rate as u128 + from_rate as u128 / 2)
        / from_rate as u128)
        .max(1) as usize;
    let mut input = deinterleave_stereo(samples);
    let ratio = to_rate as f64 / from_rate as f64;
    let chunk_size = input_frames.clamp(1, 4096);
    let params = SincInterpolationParameters {
        sinc_len: 256,
        f_cutoff: 0.95,
        oversampling_factor: 256,
        interpolation: SincInterpolationType::Cubic,
        window: WindowFunction::BlackmanHarris2,
    };
    let mut resampler = SincFixedIn::<f32>::new(ratio, 1.0, params, chunk_size, 2)
        .context("failed to create high-quality sinc resampler")?;
    let output_delay = resampler.output_delay();
    let needed_frames = output_frames + output_delay;
    let mut output = vec![
        Vec::with_capacity(needed_frames + chunk_size),
        Vec::with_capacity(needed_frames + chunk_size),
    ];
    let mut position = 0usize;

    while input_frames - position >= chunk_size {
        let input_chunk = [
            &input[0][position..position + chunk_size],
            &input[1][position..position + chunk_size],
        ];
        let chunk = resampler
            .process(&input_chunk[..], None)
            .context("sinc resampling failed")?;
        append_resampled_channels(&mut output, chunk);
        position += chunk_size;
    }

    if position < input_frames {
        let input_chunk = [&input[0][position..], &input[1][position..]];
        let chunk = resampler
            .process_partial(Some(&input_chunk[..]), None)
            .context("sinc resampling of final partial chunk failed")?;
        append_resampled_channels(&mut output, chunk);
    }

    let mut flush_attempts = 0usize;
    while output[0].len() < needed_frames && flush_attempts < 32 {
        let before = output[0].len();
        let chunk = resampler
            .process_partial(None::<&[Vec<f32>]>, None)
            .context("sinc resampling flush failed")?;
        append_resampled_channels(&mut output, chunk);

        if output[0].len() == before {
            break;
        }

        flush_attempts += 1;
    }

    if output[0].len() < needed_frames || output[1].len() < needed_frames {
        bail!(
            "sinc resampler produced too few frames: expected at least {}, got {}",
            needed_frames,
            output[0].len().min(output[1].len())
        );
    }

    input.clear();
    Ok(interleave_stereo(
        &output[0][output_delay..output_delay + output_frames],
        &output[1][output_delay..output_delay + output_frames],
    ))
}

fn deinterleave_stereo(samples: &[f32]) -> Vec<Vec<f32>> {
    let frames = samples.len() / 2;
    let mut channels = vec![Vec::with_capacity(frames), Vec::with_capacity(frames)];

    for frame in samples.chunks_exact(2) {
        channels[0].push(frame[0]);
        channels[1].push(frame[1]);
    }

    channels
}

fn append_resampled_channels(output: &mut [Vec<f32>], chunk: Vec<Vec<f32>>) {
    for (channel_output, channel_chunk) in output.iter_mut().zip(chunk) {
        channel_output.extend(channel_chunk);
    }
}

fn interleave_stereo(left: &[f32], right: &[f32]) -> Vec<f32> {
    let frames = left.len().min(right.len());
    let mut output = Vec::with_capacity(frames * 2);

    for frame in 0..frames {
        output.push(left[frame]);
        output.push(right[frame]);
    }

    output
}

fn estimate_alignment_lag(a: &[f32], b: &[f32], sample_rate: u32) -> i64 {
    let factor = (sample_rate as usize / 750).max(16);
    let max_source_frames = ((sample_rate as f32) * CORRELATION_SECONDS) as usize;
    let a_mono = downsample_mono(a, factor, max_source_frames);
    let b_mono = downsample_mono(b, factor, max_source_frames);

    if a_mono.len() < 32 || b_mono.len() < 32 {
        return 0;
    }

    let max_lag = (((sample_rate as f32) * MAX_ALIGNMENT_SECONDS) as usize / factor)
        .min(a_mono.len().saturating_sub(8))
        .min(b_mono.len().saturating_sub(8));

    if max_lag == 0 {
        return 0;
    }

    let mut best_lag = 0isize;
    let mut best_score = f32::NEG_INFINITY;

    for lag in -(max_lag as isize)..=(max_lag as isize) {
        let score = normalized_cross_correlation(&a_mono, &b_mono, lag);
        if score > best_score {
            best_score = score;
            best_lag = lag;
        }
    }

    best_lag as i64 * factor as i64
}

fn downsample_mono(samples: &[f32], factor: usize, max_frames: usize) -> Vec<f32> {
    let frames = (samples.len() / 2).min(max_frames);
    let mut output = Vec::with_capacity(frames / factor + 1);

    for start in (0..frames).step_by(factor) {
        let end = (start + factor).min(frames);
        let mut sum = 0.0f32;

        for frame in start..end {
            let idx = frame * 2;
            sum += (samples[idx] + samples[idx + 1]) * 0.5;
        }

        output.push(sum / (end - start) as f32);
    }

    remove_mean(&mut output);
    output
}

fn remove_mean(values: &mut [f32]) {
    if values.is_empty() {
        return;
    }

    let mean = values.iter().sum::<f32>() / values.len() as f32;
    for value in values {
        *value -= mean;
    }
}

fn normalized_cross_correlation(a: &[f32], b: &[f32], lag: isize) -> f32 {
    let (a_start, b_start) = if lag >= 0 {
        (0usize, lag as usize)
    } else {
        ((-lag) as usize, 0usize)
    };

    if a_start >= a.len() || b_start >= b.len() {
        return f32::NEG_INFINITY;
    }

    let len = (a.len() - a_start).min(b.len() - b_start);
    if len < 8 {
        return f32::NEG_INFINITY;
    }

    let mut dot = 0.0f32;
    let mut energy_a = 0.0f32;
    let mut energy_b = 0.0f32;

    for i in 0..len {
        let av = a[a_start + i];
        let bv = b[b_start + i];
        dot += av * bv;
        energy_a += av * av;
        energy_b += bv * bv;
    }

    dot / (energy_a.mul_add(energy_b, 1.0e-12).sqrt())
}

fn align_and_trim(a: &[f32], b: &[f32], lag_samples: i64) -> Result<(Vec<f32>, Vec<f32>, usize)> {
    let trim_a = if lag_samples < 0 {
        (-lag_samples) as usize
    } else {
        0
    };
    let trim_b = if lag_samples > 0 {
        lag_samples as usize
    } else {
        0
    };
    let frames_a = a.len() / 2;
    let frames_b = b.len() / 2;

    if trim_a >= frames_a || trim_b >= frames_b {
        bail!("alignment removed all usable audio");
    }

    let frames = (frames_a - trim_a).min(frames_b - trim_b);
    let a_start = trim_a * 2;
    let b_start = trim_b * 2;
    let sample_len = frames * 2;

    Ok((
        a[a_start..a_start + sample_len].to_vec(),
        b[b_start..b_start + sample_len].to_vec(),
        frames,
    ))
}

fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }

    let sum = samples.iter().map(|sample| sample * sample).sum::<f32>();
    (sum / samples.len() as f32).sqrt()
}

fn loudness_match_gains(rms_a: f32, rms_b: f32) -> (f32, f32) {
    const FLOOR: f32 = 1.0e-8;

    if rms_a <= FLOOR || rms_b <= FLOOR {
        return (1.0, 1.0);
    }

    if rms_a > rms_b {
        ((rms_b / rms_a).min(1.0), 1.0)
    } else if rms_b > rms_a {
        (1.0, (rms_a / rms_b).min(1.0))
    } else {
        (1.0, 1.0)
    }
}

fn apply_gain(samples: &mut [f32], gain: f32) {
    if (gain - 1.0).abs() < f32::EPSILON {
        return;
    }

    for sample in samples {
        *sample *= gain;
    }
}

fn gain_to_db(gain: f32) -> f32 {
    if gain <= 0.0 {
        f32::NEG_INFINITY
    } else {
        20.0 * gain.log10()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sinc_resampler_preserves_expected_stereo_length() {
        let input_frames = 4410;
        let mut samples = Vec::with_capacity(input_frames * 2);

        for frame in 0..input_frames {
            let phase = frame as f32 / 44_100.0 * 440.0 * std::f32::consts::TAU;
            let value = phase.sin() * 0.25;
            samples.push(value);
            samples.push(-value);
        }

        let output = resample_sinc_stereo(&samples, 44_100, 48_000).unwrap();

        assert_eq!(output.len(), 4800 * 2);
        assert!(output.iter().all(|sample| sample.is_finite()));
    }
}
