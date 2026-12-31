/*
 * This file is part of mr-gpl-helper.
 *
 * mr-gpl-helper is free software: you can redistribute it and/or modify it under the terms of the GNU General Public
 * License as published by the Free Software Foundation, version 3.
 *
 * mr-gpl-helper is distributed in the hope that it will be useful, but WITHOUT ANY WARRANTY; without even the implied
 * warranty of MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License along with mr-gpl-helper. If not, see
 * <https://www.gnu.org/licenses/>.
 */

//! `pcm` and `waveform`: a file's sound decoded and resampled to mono by a filter chain (`aresample`, `aformat`).
//!
//! - `pcm`: [`PCM_RATE`] mono signed 16-bit little-endian with no header, written raw; of a part, when the job names one.
//! - `waveform`: the sound at [`WAVEFORM_RATE`] in bins of [`BIN_SAMPLES`] samples (10 ms), each its largest
//!   absolute sample; then as many peaks as asked, each the largest of its share of the bins (or, for a file shorter
//!   than the peaks asked, the bin it falls in), 0 to 255 of full scale. The bins are halved (pairs merged) past
//!   [`MAX_BINS`], so a long file costs bounded memory.

use ff::{frame, media};
use ffmpeg_next as ff;
use moqui_media::proto::{Encoded, Pcm, Peaks, Waveform, PCM_RATE};

use super::av::{self, Chain};
use super::files::JobFiles;
use super::job::{Job, JobError, JobResult};
use super::picture;

/// The rate the waveform's sound is measured at.
pub const WAVEFORM_RATE: u32 = 8_000;
/// The samples of a bin: 10 ms at [`WAVEFORM_RATE`].
pub const BIN_SAMPLES: usize = 80;
/// The most bins held; past it neighbours are merged.
pub const MAX_BINS: usize = 1 << 20;

pub fn pcm(job: &mut Job, files: &JobFiles, request: &Pcm) -> JobResult<Encoded> {
    let mut output = files.create_output(&request.output, job.id)?;
    let mut samples = 0u64;
    let spec = format!("aresample={PCM_RATE},aformat=sample_fmts=s16:channel_layouts=mono");
    let part = (request.start_ms.unwrap_or(0), request.end_ms);
    decode_audio(job, files, &request.input, part, &spec, |frame| {
        let count = frame.samples();
        let bytes = frame
            .data(0)
            .get(..count * 2)
            .ok_or_else(|| JobError::Internal("a resampled frame is short".to_string()))?;
        samples += count as u64;
        output.write_all(bytes)
    })?;
    if samples == 0 {
        return Err(JobError::BadInput("the input's sound decoded to nothing".to_string()));
    }
    let bytes = output.commit()?;
    Ok(Encoded {
        job: job.id,
        output: request.output.clone(),
        bytes,
        duration_ms: Some(samples * 1000 / u64::from(PCM_RATE)),
        width: None,
        height: None,
        container: "s16le".to_string(),
        video_codec: None,
        audio_codec: Some("pcm_s16le".to_string()),
    })
}

pub fn waveform(job: &mut Job, files: &JobFiles, request: &Waveform) -> JobResult<Peaks> {
    let mut bins = Bins::default();
    let spec = format!("aresample={WAVEFORM_RATE},aformat=sample_fmts=flt:channel_layouts=mono");
    decode_audio(job, files, &request.input, (0, None), &spec, |frame| {
        let count = frame.samples();
        let data = frame.data(0);
        for sample in data.get(..count * 4).unwrap_or_default().as_chunks::<4>().0 {
            bins.add(f32::from_ne_bytes(*sample));
        }
        Ok(())
    })?;
    let duration_ms = bins.samples * 1000 / u64::from(WAVEFORM_RATE);
    let values = bins.finish();
    if values.is_empty() {
        return Err(JobError::BadInput("the input's sound decoded to nothing".to_string()));
    }
    Ok(Peaks {
        job: job.id,
        peaks: peaks(&values, request.peaks as usize),
        duration_ms: Some(duration_ms),
    })
}

/// Each bin's largest absolute sample, 0 to 1.
#[derive(Debug, Default)]
pub struct Bins {
    values: Vec<f32>,
    current: f32,
    in_current: usize,
    /// Samples a bin holds now (doubled at each merge).
    per_bin: usize,
    pub samples: u64,
}

impl Bins {
    pub fn add(&mut self, sample: f32) {
        if self.per_bin == 0 {
            self.per_bin = BIN_SAMPLES;
        }
        let level = if sample.is_finite() { sample.abs().min(1.0) } else { 0.0 };
        self.current = self.current.max(level);
        self.in_current += 1;
        self.samples += 1;
        if self.in_current >= self.per_bin {
            self.values.push(self.current);
            self.current = 0.0;
            self.in_current = 0;
            if self.values.len() >= MAX_BINS {
                self.values = self
                    .values
                    .chunks(2)
                    .map(|pair| pair.iter().copied().fold(0.0, f32::max))
                    .collect();
                self.per_bin *= 2;
            }
        }
    }

    pub fn finish(mut self) -> Vec<f32> {
        if self.in_current > 0 {
            self.values.push(self.current);
        }
        self.values
    }
}

/// `count` peaks over `values`, 0 to 255.
pub fn peaks(values: &[f32], count: usize) -> Vec<u8> {
    let to_byte = |level: f32| (level * 255.0).round().clamp(0.0, 255.0) as u8;
    let len = values.len();
    if len == 0 || count == 0 {
        return Vec::new();
    }
    (0..count)
        .map(|i| {
            let start = (i * len / count).min(len - 1);
            let end = ((i + 1) * len / count).clamp(start + 1, len);
            to_byte(values[start..end].iter().copied().fold(0.0, f32::max))
        })
        .collect()
}

/// The part of a file's best audio stream (from, and to where it is said, in ms) decoded through `spec` (a chain ending in
/// `aformat`), its frames to `each`.
fn decode_audio<F>(
    job: &mut Job,
    files: &JobFiles,
    path: &str,
    (from_ms, to_ms): (u64, Option<u64>),
    spec: &str,
    mut each: F,
) -> JobResult<()>
where
    F: FnMut(&frame::Audio) -> JobResult<()>,
{
    let mut input = av::open_job_input(job, files, path)?;
    let index = av::best_stream(&input, media::Type::Audio)
        .ok_or_else(|| JobError::BadInput("the input has no audio stream".to_string()))?;
    let (time_base, start) = input
        .stream(index)
        .map(|stream| (stream.time_base(), av::start_of(&stream)))
        .ok_or_else(|| JobError::Internal("a stream disappeared".to_string()))?;
    let total = av::duration_ms(&input);
    let mut decoder = av::audio_decoder(&input, index, job.threads())?;
    let mut trim = String::new();
    if from_ms > 0 || to_ms.is_some() {
        let began = start as f64 * f64::from(time_base);
        trim = format!("atrim=start={}", began + from_ms as f64 / 1000.0);
        if let Some(to_ms) = to_ms {
            trim += &format!(":end={}", began + to_ms as f64 / 1000.0);
        }
        trim.push(',');
        if from_ms > 0 {
            let at = (began * 1_000_000.0) as i64 + i64::try_from(from_ms.saturating_mul(1000)).unwrap_or(i64::MAX / 2);
            // a file that cannot seek is read from its start
            let _ = input.seek(at, ..at);
        }
    }
    let spec = &(trim + spec);
    let mut chain = Chain::audio(&decoder, time_base, spec)
        .map_err(|err| JobError::Internal(format!("the sound's filters: {err}")))?;
    let layout = av::layout_of(decoder.channel_layout(), decoder.channels());
    let mut out = frame::Audio::empty();
    job.progress(0, total);
    picture::decode(
        job,
        &mut input,
        index,
        &mut decoder,
        total,
        time_base,
        start,
        |frame: &frame::Audio| {
            let mut frame = frame.clone();
            let ts = frame.timestamp();
            frame.set_pts(ts);
            if frame.channel_layout().is_empty() {
                frame.set_channel_layout(layout);
            }
            let more = match chain.push(Some(&frame)) {
                Ok(()) => true,
                Err(ff::Error::Eof) => false,
                Err(err) => return Err(JobError::BadInput(format!("the sound: {err}"))),
            };
            while chain.pull(&mut out) {
                each(&out)?;
            }
            Ok(more)
        },
    )?;
    match chain.push(None) {
        Ok(()) | Err(ff::Error::Eof) => {}
        Err(err) => return Err(JobError::Internal(format!("the sound's filters: {err}"))),
    }
    while chain.pull(&mut out) {
        each(&out)?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "audio_tests.rs"]
mod tests;
