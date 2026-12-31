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

//! `frames`: many frames of a film as small JPEGs, one after the other in one file, for a model that sees pictures.
//!
//! The times are the job's, or as many evenly over a part of the film, each from the middle of its share. The input is sought
//! to the keyframe before a time only where that is ahead of what was decoded: frames near each other are read on to, and a
//! film whose seeks go back (one keyframe, or no index) is read through once. Each frame is that shown at its time.

use ff::{decoder, frame, media, Packet, Rational};
use ffmpeg_next as ff;
use moqui_media::proto::{FrameInfo, Framed, Frames, ImageFormat};

use super::av;
use super::files::JobFiles;
use super::job::{Job, JobError, JobResult};
use super::picture::{frame_ms, render};

/// Nearer than this a time is read on to and not sought: a second has a keyframe seldom.
const READ_ON_MS: u64 = 1000;
/// The most corrupt packets passed over.
const MOST_BAD: u32 = 1000;

/// `count` times over the part from `start` to `end`, each in the middle of its share.
pub fn spread_times(start: u64, end: u64, count: u32) -> Vec<u64> {
    let (length, count) = (u128::from(end.saturating_sub(start)), u128::from(count));
    let mut times: Vec<u64> = (0..count)
        .map(|n| start + u64::try_from(length * (2 * n + 1) / (2 * count)).unwrap_or(u64::MAX - start))
        .collect();
    times.dedup();
    times
}

pub fn run(job: &mut Job, files: &JobFiles, request: &Frames) -> JobResult<Framed> {
    let mut film = Film::open(job, files, &request.input)?;
    let times = if request.times_ms.is_empty() {
        let start = request.start_ms.unwrap_or(0);
        let end = match (request.end_ms, film.total) {
            (Some(end), Some(total)) => end.min(total),
            (Some(end), None) => end,
            (None, Some(total)) => total,
            (None, None) => {
                return Err(JobError::Unsupported(
                    "the film does not say how long it is, so its frames are asked by their times".to_string(),
                ))
            }
        };
        if end <= start {
            return Err(JobError::BadInput("the part is past the film's end".to_string()));
        }
        spread_times(start, end, request.count)
    } else {
        request.times_ms.clone()
    };
    let mut output = files.create_output(&request.output, job.id)?;
    let mut frames: Vec<FrameInfo> = Vec::new();
    for (n, time) in times.iter().enumerate() {
        job.progress(n as u64, Some(times.len() as u64));
        job.hold();
        let Some(shown) = film.at(job, *time)? else { break };
        let at_ms = film.ms(&shown);
        if frames.last().is_some_and(|last| last.at_ms == at_ms) {
            continue;
        }
        let (bytes, width, height) = render(
            &film.decoder,
            film.time_base,
            &shown,
            film.rotation,
            request.max_width,
            request.max_height,
            ImageFormat::Jpeg,
        )?;
        output.write_all(&bytes)?;
        frames.push(FrameInfo {
            at_ms,
            width,
            height,
            bytes: bytes.len() as u64,
        });
    }
    if frames.is_empty() {
        return Err(JobError::BadInput("no frame of the video could be decoded".to_string()));
    }
    output.commit()?;
    Ok(Framed {
        job: job.id,
        output: request.output.clone(),
        frames,
        duration_ms: film.total,
    })
}

/// A film read forward: the frame shown at the last time asked, and the one after it.
struct Film {
    input: ff::format::context::Input,
    index: usize,
    decoder: decoder::Video,
    time_base: Rational,
    start: i64,
    total: Option<u64>,
    rotation: i32,
    shown: Option<frame::Video>,
    next: Option<frame::Video>,
    ended: bool,
    /// A seek went back behind what was read: no other is tried.
    no_seeks: bool,
    bad: u32,
}

impl Film {
    fn open(job: &Job, files: &JobFiles, path: &str) -> JobResult<Film> {
        let input = av::open_job_input(job, files, path)?;
        let index = av::best_stream(&input, media::Type::Video)
            .ok_or_else(|| JobError::BadInput("the input has no video stream".to_string()))?;
        let (time_base, start) = input
            .stream(index)
            .map(|stream| (stream.time_base(), av::start_of(&stream)))
            .ok_or_else(|| JobError::Internal("a stream disappeared".to_string()))?;
        Ok(Film {
            decoder: av::video_decoder(&input, index, job.threads())?,
            rotation: av::stream_rotation(&input, index),
            total: av::duration_ms(&input),
            input,
            index,
            time_base,
            start,
            shown: None,
            next: None,
            ended: false,
            no_seeks: false,
            bad: 0,
        })
    }

    fn ms(&self, frame: &frame::Video) -> u64 {
        frame_ms(frame, self.time_base, self.start)
    }

    /// The frame shown at `time`: the last that is not after it, or the first of the film.
    fn at(&mut self, job: &Job, time: u64) -> JobResult<Option<frame::Video>> {
        let ahead = self.next.as_ref().or(self.shown.as_ref()).map(|frame| self.ms(frame));
        if !self.no_seeks && time > ahead.unwrap_or(0).saturating_add(READ_ON_MS) {
            self.seek(job, time, ahead)?;
        }
        loop {
            if self.next.is_none() {
                self.next = self.decode(job)?;
            }
            match &self.next {
                Some(next) if self.shown.is_none() || self.ms(next) <= time => self.shown = self.next.take(),
                _ => return Ok(self.shown.clone()),
            }
        }
    }

    /// To the keyframe before `time`, where that is ahead of `ahead`, what was read.
    fn seek(&mut self, job: &Job, time: u64, ahead: Option<u64>) -> JobResult<()> {
        let at = i64::try_from(time.saturating_mul(1000)).unwrap_or(i64::MAX);
        let began = av::rescale(self.start, self.time_base, Rational::new(1, ff::ffi::AV_TIME_BASE));
        let at = at.saturating_add(began);
        if self.input.seek(at, ..at).is_err() {
            // where it stands then is not known, and it reads on from there
            self.no_seeks = true;
            return Ok(());
        }
        self.decoder.flush();
        let last = self.next.take().or(self.shown.take());
        self.ended = false;
        self.next = self.decode(job)?;
        if self.next.is_none() {
            // past the last frame, which stays
            self.shown = last;
        }
        let landed = self.next.as_ref().map(|frame| self.ms(frame));
        if landed.is_none() || ahead.is_some_and(|ahead| landed.is_some_and(|landed| landed <= ahead)) {
            self.no_seeks = true;
        }
        Ok(())
    }

    /// The next frame, none at the end.
    fn decode(&mut self, job: &Job) -> JobResult<Option<frame::Video>> {
        let mut frame = frame::Video::empty();
        let mut packet = Packet::empty();
        loop {
            job.check()?;
            if self.decoder.receive_frame(&mut frame).is_ok() {
                return Ok(Some(frame));
            }
            if self.ended {
                return Ok(None);
            }
            match av::read_packet(&mut packet, &mut self.input) {
                Ok(()) if packet.stream() != self.index => {}
                Ok(()) => match self.decoder.send_packet(&packet) {
                    Ok(()) => {}
                    Err(ff::Error::InvalidData) => self.passed_over()?,
                    Err(err) => return Err(job.ff(JobError::BadInput, "decoding", err)),
                },
                Err(ff::Error::Eof) => {
                    self.ended = true;
                    let _ = self.decoder.send_eof();
                }
                Err(ff::Error::InvalidData) => self.passed_over()?,
                Err(err) => return Err(job.ff(JobError::BadInput, "reading the input", err)),
            }
        }
    }

    fn passed_over(&mut self) -> JobResult<()> {
        self.bad += 1;
        if self.bad > MOST_BAD {
            return Err(JobError::BadInput("the stream is corrupt".to_string()));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "looks_tests.rs"]
mod tests;
