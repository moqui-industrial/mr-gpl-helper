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

//! `probe`: what a file is. Every string from the file (tags, chapter titles, languages) has its control characters
//! made spaces and is cut to the protocol's bounds; the lists are cut to theirs, and the answer is fitted to a line
//! (`Probed::fit`).
//!
//! A sound whose file does not say how long it is (an MP3 without a count of its frames, ADTS) has only FFmpeg's guess
//! by the bit rate of its start, which a variable rate makes wrong by far. Its frames are counted instead (`frames.rs`), for a moment; where that ends before the file does, the guess
//! stands for the file, and its sound has no length.

use std::collections::BTreeMap;

use ff::format::context::Input;
use ff::format::stream::Disposition;
use ff::{codec, format, media, Rational};
use ffmpeg_next as ff;
use moqui_media::proto::{
    Chapter, MediaInfo, Probe, Probed, StreamInfo, StreamKind, MAX_CHAPTERS, MAX_CODEC, MAX_NAME, MAX_STREAMS,
    MAX_TAGS, MAX_TAG_VALUE,
};

use super::av;
use super::codecs::{codec_string, Picture};
use super::files::JobFiles;
use super::frames::{self, Length};
use super::job::{checked, clean, Job, JobResult};

pub fn run(job: &mut Job, files: &JobFiles, probe: &Probe) -> JobResult<Probed> {
    job.progress(0, None);
    let input = av::open_job_input(job, files, &probe.input)?;
    job.check()?;
    let mut info = info(&input);
    let length = match info.container.as_str() {
        "mp3" | "aac" => frames::length(files.open_input(&probe.input, job.cancel_flag())?),
        _ => Length::Said,
    };
    job.check()?;
    let counted = match length {
        Length::Said => None,
        Length::Counted(duration_ms) => Some(Some(duration_ms)),
        Length::Unknown => Some(None),
    };
    if let Some(counted) = counted {
        info.duration_ms = counted.or(info.duration_ms);
        // of a guess the sound says nothing, by which who asks knows it
        for sound in info
            .streams
            .iter_mut()
            .filter(|stream| stream.kind == StreamKind::Audio)
        {
            sound.duration_ms = counted;
        }
    }
    Ok(Probed { job: job.id, info }.fit())
}

/// What an opened input is.
pub fn info(input: &Input) -> MediaInfo {
    let mut info = MediaInfo {
        container: clean(input.format().name(), MAX_NAME),
        duration_ms: av::duration_ms(input),
        bit_rate: u64::try_from(input.bit_rate()).ok().filter(|rate| *rate > 0),
        ..MediaInfo::default()
    };
    for stream in input.streams().take(MAX_STREAMS) {
        let attached = stream.disposition().contains(format::stream::Disposition::ATTACHED_PIC);
        info.cover_art |= attached;
        info.streams.push(stream_info(input, &stream));
    }
    info.tags = tags(input.metadata().iter());
    // Ogg and Opus keep a recording's title and artist on its audio stream. A video's sound has a name of its own there
    // ("Commentary"), which is not the file's.
    if av::best_stream(input, media::Type::Video).is_none() {
        let sound = av::best_stream(input, media::Type::Audio).and_then(|index| input.stream(index));
        if let Some(sound) = sound {
            add_tags(&mut info.tags, sound.metadata().iter());
        }
    }
    for chapter in input.chapters().take(MAX_CHAPTERS) {
        let base = chapter.time_base();
        let start_ms = av::ms(chapter.start(), base);
        let end_ms = av::ms(chapter.end(), base).max(start_ms);
        let title = chapter.metadata().get("title").map(|title| clean(title, MAX_TAG_VALUE));
        info.chapters.push(Chapter {
            start_ms,
            end_ms,
            title,
        });
    }
    info
}

fn stream_info(input: &Input, stream: &format::stream::Stream) -> StreamInfo {
    let parameters = stream.parameters();
    let medium = parameters.medium();
    let disposition = stream.disposition();
    let kind = match medium {
        media::Type::Video => StreamKind::Video,
        media::Type::Audio => StreamKind::Audio,
        media::Type::Subtitle => StreamKind::Subtitle,
        media::Type::Attachment => StreamKind::Attachment,
        _ => StreamKind::Data,
    };
    let mut info = StreamInfo {
        index: u32::try_from(stream.index()).unwrap_or(u32::MAX),
        kind,
        codec: clean(parameters.id().name(), MAX_CODEC),
        bit_rate: u64::try_from(parameters.bit_rate()).ok().filter(|rate| *rate > 0),
        duration_ms: (stream.duration() > 0).then(|| av::ms(stream.duration(), stream.time_base())),
        language: stream
            .metadata()
            .get("language")
            .map(|language| clean(language, MAX_NAME))
            .filter(|language| !language.is_empty() && language != "und"),
        title: stream
            .metadata()
            .get("title")
            .map(|title| clean(title, MAX_NAME))
            .filter(|title| !title.is_empty()),
        is_default: disposition.contains(Disposition::DEFAULT),
        is_forced: disposition.contains(Disposition::FORCED),
        is_hearing_impaired: disposition.intersects(Disposition::HEARING_IMPAIRED | Disposition::CAPTIONS),
        ..StreamInfo::default()
    };
    let id = parameters.id();
    // Sizes, rates and channels through a decoder context made from the parameters (not opened): ffmpeg-next has no
    // getters on the parameters themselves.
    if let Ok(context) = codec::context::Context::from_parameters(parameters) {
        let private = context.extradata().unwrap_or_default().to_vec();
        match medium {
            media::Type::Video => {
                let mut picture = None;
                if let Ok(video) = context.decoder().video() {
                    picture = Some(Picture {
                        width: video.width(),
                        height: video.height(),
                        rate: stream.avg_frame_rate(),
                        pixel: video.format(),
                    });
                    info.width = Some(video.width()).filter(|side| *side > 0 && *side <= 65_535);
                    info.height = Some(video.height()).filter(|side| *side > 0 && *side <= 65_535);
                }
                let rotation = av::stream_rotation(input, stream.index());
                info.rotation = (rotation != 0).then_some(rotation);
                info.frame_rate = frame_rate(stream.avg_frame_rate()).or_else(|| frame_rate(stream.rate()));
                info.codec_string = codec_string(id, &private, picture);
            }
            media::Type::Audio => {
                if let Ok(audio) = context.decoder().audio() {
                    info.sample_rate = Some(audio.rate()).filter(|rate| *rate > 0 && *rate <= 768_000);
                    info.channels = Some(u32::from(audio.channels())).filter(|count| *count > 0 && *count <= 64);
                }
                info.codec_string = codec_string(id, &private, None);
            }
            _ => {}
        }
    }
    info
}

fn frame_rate(rate: Rational) -> Option<f64> {
    if rate.numerator() <= 0 || rate.denominator() <= 0 {
        return None;
    }
    let fps = f64::from(rate.numerator()) / f64::from(rate.denominator());
    (fps.is_finite() && fps > 0.0 && fps <= 1000.0).then_some(fps)
}

/// What a container says of a stream itself rather than of what is heard: not a file's tags.
const STREAM_KEYS: &[&str] = &["language", "handler_name", "vendor_id"];

/// A file's tags: keys lowercase, at most [`MAX_TAGS`]; a key that is empty or too long is passed over.
pub fn tags<'a>(pairs: impl Iterator<Item = (&'a str, &'a str)>) -> BTreeMap<String, String> {
    let mut tags = BTreeMap::new();
    for (key, value) in pairs {
        if tags.len() >= MAX_TAGS {
            break;
        }
        let key = checked(key).to_lowercase();
        if key.is_empty() || key.len() > MAX_NAME || key.chars().any(char::is_control) {
            continue;
        }
        tags.insert(key, clean(value, MAX_TAG_VALUE));
    }
    tags
}

/// The tags of a file's audio stream beside the container's `tags`, which win, within the same bounds.
fn add_tags<'a>(own: &mut BTreeMap<String, String>, pairs: impl Iterator<Item = (&'a str, &'a str)>) {
    for (key, value) in tags(pairs) {
        if own.len() >= MAX_TAGS {
            break;
        }
        if !STREAM_KEYS.contains(&key.as_str()) {
            own.entry(key).or_insert(value);
        }
    }
}

#[cfg(test)]
#[path = "probe_tests.rs"]
mod tests;
