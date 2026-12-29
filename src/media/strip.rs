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

//! A video or sound file without its metadata: its picture and its sound copied, not coded again, into a new file that
//! says nothing of where, when, with what or by whom it was made (mr-moqui's docs/interfaces/Media-Helper.md, "A copy without
//! metadata").
//!
//! - **The new file is written from what is kept**, not cleaned of what goes: the best video stream, the sound, how the
//!   picture is turned and its color, a sound's language, where chapters begin and end, and of music its title, artist, album
//!   and track. A stream of data (a phone's track of places), subtitles (a drone writes its position there), attachments and
//!   covers are left behind.
//! - **The words of a sound file** are kept only of one that names an artist or an album. The title alone is a recorder's,
//!   which names a recording by the place.
//! - **What a camera writes inside the coded picture** is overwritten ([`super::scrub`]).
//! - **Read again.** The finished file is opened and read to its end by the same rules before the job answers. One that
//!   says more than it may, or is not what was copied, is removed.
//!
//! Sizes: FFmpeg keeps the index of the new file in memory, some hundred bytes a packet, and writes the rest as it comes; the
//! source is read in windows. A film of several GB takes the time of reading and writing it, and no more memory.

use std::fs;

use ff::format::context::{Input, Output, StreamIo};
use ff::format::stream::Disposition;
use ff::{codec, encoder, format, media, Dictionary, Packet, Rational};
use ffmpeg_next as ff;
use moqui_media::proto::{Encoded, Strip};

use super::av;
use super::files::{InputFile, JobFiles};
use super::job::{Job, JobError, JobResult};
use super::probe;
use super::scrub::{self, Coded};
use super::transcode::shared_start_us;

/// The tags of music that stay.
const TAGS: &[&str] = &["title", "artist", "album", "track"];
/// Those of them without which a file is no music, but a recording.
const MUSIC: &[&str] = &["artist", "album"];
/// Packets that are not what their codec says are left out; more than one in this many, and the file is damaged.
const DAMAGED: u64 = 100;
/// How far the end of the copy, read again, may be from the end that was written.
const END_MARGIN_MS: u64 = 1000;

/// A container the copy may be in: FFmpeg's muxer, and its name with a picture and without one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Container {
    muxer: &'static str,
    video: &'static str,
    sound: &'static str,
}

const MP4: Container = Container {
    muxer: "mp4",
    video: "mp4",
    sound: "m4a",
};
const WEBM: Container = Container {
    muxer: "webm",
    video: "webm",
    sound: "webm",
};
const MATROSKA: Container = Container {
    muxer: "matroska",
    video: "matroska",
    sound: "matroska",
};
const OGG: Container = Container {
    muxer: "ogg",
    video: "ogg",
    sound: "ogg",
};
const WAV: Container = Container {
    muxer: "wav",
    video: "wav",
    sound: "wav",
};
const MP3: Container = Container {
    muxer: "mp3",
    video: "mp3",
    sound: "mp3",
};

/// The containers to try for a file of the demuxer `name`, the likest first, and whether its streams are given to it as they
/// are or [`renamed`]. MP4 is what browsers play, and Matroska takes what MP4 does not (the sound of old cameras).
fn containers(name: &str) -> &'static [(Container, bool)] {
    let is = |known: &str| name.split(',').any(|part| part == known);
    if is("matroska") || is("webm") {
        &[(WEBM, false), (MATROSKA, false)]
    } else if is("ogg") {
        &[(OGG, false), (MATROSKA, false)]
    } else if is("wav") {
        &[(WAV, false), (MATROSKA, false)]
    } else if is("mp3") {
        &[(MP3, false)]
    } else if is("mpegts") {
        &[(MP4, false), (MP4, true), (MATROSKA, false)]
    } else {
        &[(MP4, false), (MATROSKA, false)]
    }
}

/// A stream's parameters without the name that its container gives its codec, which another container may refuse: what a
/// camcorder's or a broadcast's stream says of itself. None where the stream says more, which would be lost.
fn renamed(stream: &Copied) -> Option<codec::Parameters> {
    if stream.says_more {
        return None;
    }
    let context = codec::context::Context::from_parameters(stream.parameters.clone()).ok()?;
    let private = context.extradata().map(<[u8]>::to_vec);
    let mut parameters = codec::Parameters::new();
    parameters.set_medium(stream.parameters.medium());
    parameters.set_id(stream.parameters.id());
    let mut plain = codec::context::Context::from_parameters(parameters).ok()?;
    plain.set_extradata(private);
    if stream.coded.is_some() {
        let from = context.decoder().video().ok()?;
        let mut to = plain.encoder().video().ok()?;
        to.set_width(from.width());
        to.set_height(from.height());
        to.set_format(from.format());
        to.set_aspect_ratio(from.aspect_ratio());
        to.set_colorspace(from.color_space());
        to.set_color_range(from.color_range());
        to.set_color_primaries(from.color_primaries());
        to.set_color_transfer_characteristic(from.color_transfer_characteristic());
        Some(codec::Parameters::from(to))
    } else {
        let from = context.decoder().audio().ok()?;
        let mut to = plain.encoder().audio().ok()?;
        to.set_rate(i32::try_from(from.rate()).ok()?);
        to.set_channel_layout(av::layout_of(from.channel_layout(), from.channels()));
        to.set_format(from.format());
        Some(codec::Parameters::from(to))
    }
}

/// A stream that is copied.
struct Copied {
    index: usize,
    /// How its pictures are written; none for sound.
    coded: Option<Coded>,
    codec: String,
    parameters: codec::Parameters,
    time_base: Rational,
    frame_rate: Rational,
    language: Option<String>,
    /// It has more of its own than its size and private data, as how it is turned.
    says_more: bool,
    /// How much earlier its packets are in the copy, in its time base.
    shift: i64,
    /// Its time base in the copy.
    out_time_base: Rational,
    last_dts: Option<i64>,
    packets: u64,
    left_out: u64,
    end_ms: u64,
}

/// What a file says that the copy says too.
struct Kept {
    tags: Vec<(String, String)>,
    chapters: Vec<(i64, i64, Rational)>,
    rotation: i32,
    has_video: bool,
}

pub fn run(job: &mut Job, files: &JobFiles, request: &Strip) -> JobResult<Encoded> {
    job.progress(0, None);
    let mut input = open(job, files.open_input(&request.input, job.cancel_flag())?)?;
    let mut streams = select(&input)?;
    let kept = kept(&input, &streams);
    let total_ms = av::duration_ms(&input);

    let mut why = None;
    for (container, anew) in containers(input.format().name()) {
        let mut output = files.create_output(&request.output, job.id)?;
        let file = output
            .take_file()
            .ok_or_else(|| JobError::Internal("an output's file was already taken".to_string()))?;
        let mut octx = match header(file, container, *anew, &mut streams, &kept) {
            Ok(octx) => octx,
            // the next container may take these streams
            Err(err) => {
                why = Some(err);
                continue;
            }
        };
        copy(job, &mut input, &mut octx, &mut streams, total_ms)?;
        octx.write_trailer()
            .map_err(|err| job.ff(JobError::Internal, "the muxer's trailer", err))?;
        drop(octx);
        drop(input);
        let bytes = output.commit()?;
        if let Err(err) = check(job, files, &request.output, &streams, &kept) {
            if let Ok(path) = files.output_path(&request.output) {
                let _ = fs::remove_file(path);
            }
            return Err(err);
        }
        let video = streams.iter().find(|stream| stream.coded.is_some());
        let sound = streams.iter().find(|stream| stream.coded.is_none());
        return Ok(Encoded {
            job: job.id,
            output: request.output.clone(),
            bytes,
            duration_ms: streams.iter().map(|stream| stream.end_ms).max(),
            width: None,
            height: None,
            container: if kept.has_video {
                container.video
            } else {
                container.sound
            }
            .to_string(),
            video_codec: video.map(|stream| stream.codec.clone()),
            audio_codec: sound.map(|stream| stream.codec.clone()),
        });
    }
    Err(why.unwrap_or_else(|| JobError::Unsupported("no container for a copy of the file".to_string())))
}

/// The input, with times made for packets that have none (AVI).
fn open(job: &Job, file: InputFile) -> JobResult<Input> {
    av::open_input_with(file, job.cancel_flag(), &[("fflags", "+genpts")])
}

/// Whether a stream is a picture that belongs to the file and not to a film: a cover.
fn is_attached(stream: &format::stream::Stream) -> bool {
    stream.disposition().contains(Disposition::ATTACHED_PIC)
}

/// Where the picture and sound begin, in microseconds, when that is after 0 (a recording of a camcorder or a broadcast):
/// the copy begins there. What is before 0 is of the first frames' decoding, and stays before it.
fn start_us(input: &Input) -> i64 {
    let streams: Vec<usize> = input
        .streams()
        .filter(|stream| matches!(stream.parameters().medium(), media::Type::Video | media::Type::Audio))
        .filter(|stream| !is_attached(stream))
        .map(|stream| stream.index())
        .collect();
    shared_start_us(input, &streams).max(0)
}

/// A stream's parameters on the way back from the context in which its private data was changed.
struct Changed(codec::Context);

impl AsRef<codec::Context> for Changed {
    fn as_ref(&self) -> &codec::Context {
        &self.0
    }
}

/// The best video stream and every stream of sound that FFmpeg knows, their private data without words.
fn select(input: &Input) -> JobResult<Vec<Copied>> {
    let video = av::best_stream(input, media::Type::Video);
    let start = start_us(input);
    let mut streams = Vec::new();
    for stream in input.streams() {
        let mut parameters = stream.parameters();
        let id = parameters.id();
        let is_video = Some(stream.index()) == video && !is_attached(&stream);
        if !(is_video || parameters.medium() == media::Type::Audio) || id == codec::Id::None {
            continue;
        }
        let name = id.name().to_string();
        let mut context = codec::context::Context::from_parameters(parameters.clone())
            .map_err(|err| JobError::BadInput(format!("a stream's parameters: {err}")))?;
        let private = context.extradata().unwrap_or_default().to_vec();
        let coded = if is_video {
            let coded = Coded::of(id, &private);
            Some(coded.ok_or_else(|| JobError::Unsupported(format!("{name} is not looked into for metadata")))?)
        } else {
            None
        };
        if !private.is_empty() {
            let clean = scrub::private_data(id, &private)
                .map_err(|_| JobError::BadInput("a stream's private data is not its codec's".to_string()))?;
            if let Some(clean) = clean {
                context.set_extradata(Some(clean));
                parameters = codec::Parameters::from(Changed(context));
            }
        }
        streams.push(Copied {
            index: stream.index(),
            coded,
            codec: name,
            parameters,
            time_base: stream.time_base(),
            frame_rate: stream.avg_frame_rate(),
            language: language(&stream),
            says_more: stream.side_data().next().is_some(),
            shift: av::rescale(start, Rational::new(1, 1_000_000), stream.time_base()),
            out_time_base: stream.time_base(),
            last_dts: None,
            packets: 0,
            left_out: 0,
            end_ms: 0,
        });
    }
    if streams.is_empty() {
        return Err(JobError::BadInput(
            "the input has no picture or sound to copy".to_string(),
        ));
    }
    Ok(streams)
}

/// A stream's language where it is a code, as `eng`; anything else is words.
fn language(stream: &format::stream::Stream) -> Option<String> {
    let metadata = stream.metadata();
    let language = metadata.get("language")?;
    (language.len() == 3 && language != "und" && language.bytes().all(|byte| byte.is_ascii_lowercase()))
        .then(|| language.to_string())
}

fn kept(input: &Input, streams: &[Copied]) -> Kept {
    let video = streams.iter().find(|stream| stream.coded.is_some());
    let mut tags = Vec::new();
    if video.is_none() {
        let said = probe::info(input).tags;
        if MUSIC.iter().any(|key| said.contains_key(*key)) {
            tags.extend(
                TAGS.iter()
                    .filter_map(|key| Some(((*key).to_string(), said.get(*key)?.clone())))
                    .filter(|(_, value)| !value.is_empty() && !is_place(value)),
            );
        }
    }
    let start = start_us(input);
    Kept {
        tags,
        chapters: input
            .chapters()
            .map(|chapter| {
                let base = chapter.time_base();
                let shift = av::rescale(start, Rational::new(1, 1_000_000), base);
                let from = chapter.start().saturating_sub(shift).max(0);
                (from, chapter.end().saturating_sub(shift).max(from), base)
            })
            .collect(),
        rotation: video.map_or(0, |stream| av::stream_rotation(input, stream.index)),
        has_video: video.is_some(),
    }
}

/// Whether a text has coordinates in it, as `+48.8577+002.2950/` or `48.8577, 2.2950`: two numbers in a row, each with three
/// digits or more after its point.
fn is_place(text: &str) -> bool {
    let mut numbers = 0;
    for part in text
        .split(|c: char| !(c.is_ascii_digit() || c == '.'))
        .filter(|part| !part.is_empty())
    {
        let exact = part.split_once('.').is_some_and(|(whole, rest)| {
            (1..=3).contains(&whole.len()) && rest.len() >= 3 && rest.bytes().all(|byte| byte.is_ascii_digit())
        });
        numbers = if exact { numbers + 1 } else { 0 };
        if numbers == 2 {
            return true;
        }
    }
    false
}

/// A new file of `container` with its header written: the streams, and nothing said but what is kept.
fn header(
    file: super::files::OutputWriter,
    container: &Container,
    anew: bool,
    streams: &mut [Copied],
    kept: &Kept,
) -> JobResult<Output> {
    let unsupported = |err: ff::Error| JobError::Unsupported(format!("no container for a copy of the streams: {err}"));
    let io = StreamIo::from_write_seek(file)
        .map_err(|err| JobError::Internal(format!("an output could not be wrapped: {err}")))?;
    let mut octx = format::output_to_stream(io, None, Some(container.muxer))
        .map_err(|_| JobError::NotAvailable("this build has no muxer for the copy's container".to_string()))?;
    for stream in streams.iter() {
        let parameters = if anew {
            renamed(stream)
                .ok_or_else(|| JobError::Unsupported("no container for a copy of the streams".to_string()))?
        } else {
            stream.parameters.clone()
        };
        let mut out = octx
            .add_stream(encoder::find(codec::Id::None))
            .map_err(|err| JobError::Internal(format!("the muxer's stream: {err}")))?;
        out.set_parameters(parameters);
        out.set_time_base(stream.time_base);
        if stream.coded.is_some() {
            out.set_avg_frame_rate(stream.frame_rate);
        }
        if let Some(language) = &stream.language {
            let mut said = Dictionary::new();
            said.set("language", language);
            out.set_metadata(said);
        }
    }
    if !kept.tags.is_empty() {
        let mut said = Dictionary::new();
        for (key, value) in &kept.tags {
            said.set(key, value);
        }
        octx.set_metadata(said);
    }
    for (at, (start, end, base)) in (1i64..).zip(&kept.chapters) {
        octx.add_chapter(at, *base, *start, *end, "")
            .map_err(|err| JobError::Internal(format!("a chapter: {err}")))?;
    }
    let mut options = Dictionary::new();
    // no writer's version, date or identity of the file
    options.set("fflags", "+bitexact");
    // a stream keeps the name another container gave its codec, and MP4 what it says of Dolby Vision
    options.set("strict", "unofficial");
    options.set("rf64", "auto");
    options.set("protocol_whitelist", "none");
    octx.write_header_with(options).map_err(unsupported)?;
    for (at, stream) in streams.iter_mut().enumerate() {
        stream.out_time_base = octx.stream(at).map_or(stream.time_base, |out| out.time_base());
    }
    Ok(octx)
}

/// Every packet of the streams, in the order the file has them.
fn copy(
    job: &mut Job,
    input: &mut Input,
    octx: &mut Output,
    streams: &mut [Copied],
    total_ms: Option<u64>,
) -> JobResult<()> {
    let mut packet = Packet::empty();
    let mut bad = 0u32;
    loop {
        job.check()?;
        match av::read_packet(&mut packet, input) {
            Ok(()) => {}
            Err(ff::Error::Eof) => break,
            Err(ff::Error::InvalidData) => {
                bad += 1;
                if bad > 1000 {
                    return Err(JobError::BadInput("the input is corrupt".to_string()));
                }
                continue;
            }
            Err(err) => return Err(job.ff(JobError::BadInput, "reading the input", err)),
        }
        let from = packet.stream();
        let Some((to, stream)) = streams.iter_mut().enumerate().find(|(_, stream)| stream.index == from) else {
            continue;
        };
        if let Some(coded) = stream.coded {
            if packet.data_mut().is_some_and(|data| coded.packet(data).is_err()) {
                stream.left_out += 1;
                continue;
            }
        }
        times(stream, &mut packet);
        stream.packets += 1;
        let end = packet
            .pts()
            .or(packet.dts())
            .unwrap_or(0)
            .saturating_add(packet.duration());
        stream.end_ms = stream.end_ms.max(av::ms(end, stream.out_time_base));
        job.progress(stream.end_ms, total_ms);
        packet.set_stream(to);
        packet.set_position(-1);
        packet
            .write_interleaved(octx)
            .map_err(|err| job.ff(JobError::Unsupported, "the muxer", err))?;
        job.hold();
    }
    for stream in streams.iter() {
        if stream.left_out > stream.packets / DAMAGED {
            return Err(JobError::BadInput("a stream is not what its codec says".to_string()));
        }
    }
    if streams.iter().all(|stream| stream.packets == 0) {
        return Err(JobError::BadInput("the input has no picture or sound".to_string()));
    }
    Ok(())
}

/// A packet's times in the copy: from the file's start, in the copy's time base, each decoded after the one before.
fn times(stream: &mut Copied, packet: &mut Packet) {
    let earlier = |ts: Option<i64>| ts.map(|ts| ts.saturating_sub(stream.shift));
    packet.set_pts(earlier(packet.pts()));
    packet.set_dts(earlier(packet.dts()));
    packet.rescale_ts(stream.time_base, stream.out_time_base);
    // one with a time of its picture alone is given that of its decoding by the muxer, which knows how pictures are ordered
    if packet.pts().is_none() {
        packet.set_pts(packet.dts());
    }
    if let (Some(dts), Some(last)) = (packet.dts(), stream.last_dts) {
        if dts <= last {
            packet.set_dts(Some(last + 1));
            packet.set_pts(packet.pts().map(|pts| pts.max(last + 1)));
        }
    }
    stream.last_dts = packet.dts().or(stream.last_dts);
}

/// The finished file, read as anybody would read it: that it says nothing but what is kept, and is what was copied.
fn check(job: &mut Job, files: &JobFiles, path: &str, streams: &[Copied], kept: &Kept) -> JobResult<()> {
    let says = |what: &str| JobError::Unsupported(format!("the copy is not kept, as it still says {what}"));
    let differs = |what: &str| JobError::Unsupported(format!("the copy is not kept, as {what}"));
    let mut copy = open(job, files.open_made(path, job.cancel_flag())?)?;
    if let Some(what) = said(&copy, kept) {
        return Err(says(what));
    }
    let made: Vec<_> = copy
        .streams()
        .filter(|stream| matches!(stream.parameters().medium(), media::Type::Video | media::Type::Audio))
        .map(|stream| {
            let parameters = stream.parameters();
            let id = parameters.id();
            let is_video = parameters.medium() == media::Type::Video;
            let private = codec::context::Context::from_parameters(parameters)
                .ok()
                .and_then(|context| context.extradata().map(<[u8]>::to_vec))
                .unwrap_or_default();
            (stream.index(), stream.time_base(), id, is_video, private)
        })
        .collect();
    if made.len() != streams.iter().filter(|stream| stream.packets > 0).count() {
        return Err(differs("a stream is missing"));
    }
    if kept.has_video
        && av::best_stream(&copy, media::Type::Video).map(|index| av::stream_rotation(&copy, index))
            != Some(kept.rotation)
    {
        return Err(differs("its picture is turned another way"));
    }
    let in_ogg = copy.format().name() == "ogg";
    for (_, _, id, _, private) in &made {
        // the tags of a sound in Ogg are in its headers, which are looked at above as the file's
        if in_ogg && *id == codec::Id::VORBIS {
            continue;
        }
        if !private.is_empty() && !matches!(scrub::private_data(*id, private), Ok(None)) {
            return Err(says("something in a stream's private data"));
        }
    }
    let mut end_ms = 0;
    let mut packet = Packet::empty();
    loop {
        job.check()?;
        match av::read_packet(&mut packet, &mut copy) {
            Ok(()) => {}
            Err(ff::Error::Eof) => break,
            Err(err) => return Err(job.ff(JobError::Internal, "reading the copy again", err)),
        }
        let from = packet.stream();
        let Some((_, base, id, is_video, private)) = made.iter().find(|stream| stream.0 == from) else {
            continue;
        };
        let end = packet
            .pts()
            .or(packet.dts())
            .unwrap_or(0)
            .saturating_add(packet.duration());
        end_ms = end_ms.max(av::ms(end, *base));
        job.progress(end_ms, None);
        if *is_video {
            let clean = Coded::of(*id, private)
                .zip(packet.data_mut())
                .is_none_or(|(coded, data)| coded.packet(data) == Ok(false));
            if !clean {
                return Err(says("something inside its picture"));
            }
        }
    }
    let written = streams.iter().map(|stream| stream.end_ms).max().unwrap_or(0);
    if end_ms.abs_diff(written) > END_MARGIN_MS {
        return Err(differs("it ends at another time"));
    }
    Ok(())
}

/// What the opened copy says beyond what is kept, if anything. Only what is known to say nothing passes.
fn said(copy: &Input, kept: &Kept) -> Option<&'static str> {
    // of a sound in Ogg the file's tags are the stream's
    let is_kept = |key: &str, value: &str| {
        kept.tags
            .iter()
            .any(|(name, words)| key.eq_ignore_ascii_case(name) && (words == value || value.is_empty()))
    };
    let of_file = copy.metadata().iter().all(|(key, value)| match key {
        "major_brand" | "minor_version" | "compatible_brands" => value.len() <= 64,
        "encoder" => is_writer(value),
        _ => is_kept(key, value),
    });
    if !of_file {
        return Some("something in its metadata");
    }
    let mut data = 0;
    for stream in copy.streams() {
        match stream.parameters().medium() {
            media::Type::Video if !is_attached(&stream) => {}
            media::Type::Audio => {}
            // the chapters' track, which MP4 has beside the list
            media::Type::Data | media::Type::Subtitle if !kept.chapters.is_empty() && data == 0 => data += 1,
            _ => return Some("something in another stream"),
        }
        let of_stream = stream.metadata().iter().all(|(key, value)| match key {
            "language" => value.len() == 3,
            "handler_name" => matches!(value, "VideoHandler" | "SoundHandler" | "SubtitleHandler" | ""),
            "vendor_id" => matches!(value, "[0][0][0][0]" | "FFMP"),
            "encoder" => is_writer(value),
            // Matroska's
            "DURATION" => value
                .bytes()
                .all(|byte| byte.is_ascii_digit() || matches!(byte, b':' | b'.')),
            _ => is_kept(key, value),
        });
        if !of_stream {
            return Some("something of a stream");
        }
    }
    let of_chapters = copy
        .chapters()
        .any(|chapter| chapter.metadata().iter().any(|(_, value)| !value.is_empty()));
    of_chapters.then_some("something of a chapter")
}

/// FFmpeg's own name, without a version.
fn is_writer(value: &str) -> bool {
    matches!(value, "Lavf" | "Lavc" | "ffmpeg")
}

#[cfg(test)]
#[path = "strip_tests.rs"]
mod tests;
