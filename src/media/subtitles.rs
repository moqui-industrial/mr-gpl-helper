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

//! `subtitles`: the subtitles inside a film that are text, taken out in one reading of the file, as lines of
//! [`SubtitleCue`] (mr-moqui's docs/interfaces/Media-Helper.md, "The subtitles of a film"). No decoder is needed: the packets
//! of SubRip and WebVTT are their text, those of MP4 have it after its length, and those of ASS (SubStation Alpha) say an
//! event, whose text is made to that of SubRip. Subtitles that are pictures (of a DVD or a Blu-ray) are not text and are
//! passed over.
//!
//! What a cue says is the file's. It is cut to a length and has no control characters but the ends of its lines; the
//! server cleans it as it does a subtitle file.

use ff::codec::packet::side_data::Type as Beside;
use ff::{codec, media, Packet, Rational};
use ffmpeg_next as ff;
use moqui_media::proto::{Encoded, SubtitleCue, Subtitles, MAX_CUE_TEXT, MAX_SUBTITLES_BYTES};

use super::av;
use super::files::JobFiles;
use super::job::{Job, JobError, JobResult};
use super::transcode::shared_start_us;

/// How a stream's packets have their text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Form {
    Text,
    /// Two bytes of length before it, and what it looks like after.
    Mp4,
    /// An event: fields, the text last.
    Ass,
}

fn form(id: codec::Id) -> Option<Form> {
    match id {
        codec::Id::SUBRIP | codec::Id::SRT | codec::Id::TEXT | codec::Id::WEBVTT => Some(Form::Text),
        codec::Id::MOV_TEXT => Some(Form::Mp4),
        codec::Id::ASS | codec::Id::SSA => Some(Form::Ass),
        _ => None,
    }
}

/// A subtitle without an end is shown so long.
const SHOWN_MS: u64 = 5000;

pub fn run(job: &mut Job, files: &JobFiles, request: &Subtitles) -> JobResult<Encoded> {
    job.progress(0, None);
    let mut input = av::open_job_input(job, files, &request.input)?;
    let mut streams: Vec<(usize, Form, Rational)> = Vec::new();
    let mut played = Vec::new();
    for stream in input.streams() {
        let parameters = stream.parameters();
        match parameters.medium() {
            media::Type::Subtitle => {
                if let Some(form) = form(parameters.id()) {
                    streams.push((stream.index(), form, stream.time_base()));
                }
            }
            media::Type::Video | media::Type::Audio => played.push((stream.index(), stream.time_base())),
            _ => {}
        }
    }
    let total_ms = av::duration_ms(&input);
    let indexes: Vec<usize> = played.iter().map(|(index, _)| *index).collect();
    let micros = Rational::new(1, 1_000_000);
    let start = shared_start_us(&input, &indexes).max(0);
    let mut output = files.create_output(&request.output, job.id)?;
    let mut written = 0u64;
    let mut end_ms = None;
    let mut packet = Packet::empty();
    let mut bad = 0u32;
    while !streams.is_empty() {
        job.check()?;
        match av::read_packet(&mut packet, &mut input) {
            Ok(()) => {}
            Err(ff::Error::Eof) => break,
            Err(ff::Error::InvalidData) if bad < 1000 => {
                bad += 1;
                continue;
            }
            // what was read of a film that ends early is there
            Err(ff::Error::InvalidData) => break,
            Err(err) => return Err(job.ff(JobError::BadInput, "reading the input", err)),
        }
        let from = packet.stream();
        let at = |time_base: Rational| {
            let ts = packet.pts().or(packet.dts())?;
            Some(ts.saturating_sub(av::rescale(start, micros, time_base)))
        };
        if let Some((_, base)) = played.iter().find(|(index, _)| *index == from) {
            if let Some(at) = at(*base) {
                job.progress(av::ms(at, *base), total_ms);
            }
            job.hold();
            continue;
        }
        let Some((_, form, base)) = streams.iter().find(|(index, _, _)| *index == from) else {
            continue;
        };
        let (Some(at), Some(data)) = (at(*base), packet.data()) else {
            continue;
        };
        let text = text(*form, data);
        if text.is_empty() {
            continue;
        }
        let start_ms = av::ms(at, *base);
        let length = av::ms(packet.duration(), *base);
        let cue = SubtitleCue {
            stream: u32::try_from(from).unwrap_or(u32::MAX),
            start_ms,
            end_ms: start_ms.saturating_add(if length > 0 { length } else { SHOWN_MS }),
            text: placed(&packet) + &text,
        };
        end_ms = end_ms.max(Some(cue.end_ms));
        let line = cue
            .encode()
            .map_err(|err| JobError::Internal(format!("a subtitle was not written: {err}")))?;
        written += line.len() as u64 + 1;
        if written > MAX_SUBTITLES_BYTES {
            return Err(JobError::BadInput(
                "the film has more subtitles than a job takes".to_string(),
            ));
        }
        output.write_all(line.as_bytes())?;
        output.write_all(b"\n")?;
    }
    let bytes = output.commit()?;
    Ok(Encoded {
        job: job.id,
        output: request.output.clone(),
        bytes,
        duration_ms: end_ms,
        container: "subtitles".to_string(),
        ..Encoded::default()
    })
}

/// A place at the top that WebVTT says beside the text, as SubRip says it within.
fn placed(packet: &Packet) -> String {
    let settings = packet
        .side_data()
        .find(|beside| beside.kind() == Beside::WebVTTSettings)
        .map(|beside| String::from_utf8_lossy(beside.data()).into_owned())
        .unwrap_or_default();
    let line = settings.split_whitespace().find_map(|part| part.strip_prefix("line:"));
    let is_above = line.is_some_and(|line| {
        let number = line.split(['%', ',']).next().unwrap_or("").parse::<f32>();
        number.is_ok_and(|number| number >= 0.0 && number < if line.contains('%') { 34.0 } else { 5.0 })
    });
    if is_above {
        "{\\an8}".to_string()
    } else {
        String::new()
    }
}

fn text(form: Form, data: &[u8]) -> String {
    match form {
        Form::Text => cut(&String::from_utf8_lossy(data)),
        Form::Mp4 => cut(&mp4(data)),
        Form::Ass => {
            // ReadOrder, Layer, Style, Name, three margins, Effect, and all that follows is the text
            let line = String::from_utf8_lossy(data);
            line.splitn(9, ',')
                .nth(8)
                .map_or_else(String::new, |text| cut(&ass(text)))
        }
    }
}

/// The text of a sample of 3GPP timed text: UTF-8, or UTF-16 with its mark.
fn mp4(data: &[u8]) -> String {
    let Some((head, rest)) = data.split_first_chunk::<2>() else {
        return String::new();
    };
    let text = &rest[..usize::from(u16::from_be_bytes(*head)).min(rest.len())];
    match text {
        [0xfe, 0xff, wide @ ..] => {
            let units = wide.as_chunks::<2>().0.iter().map(|unit| u16::from_be_bytes(*unit));
            char::decode_utf16(units)
                .map(|c| c.unwrap_or(char::REPLACEMENT_CHARACTER))
                .collect()
        }
        _ => String::from_utf8_lossy(text).into_owned(),
    }
}

/// The text of an event of ASS as SubRip has it: `\N` ends a line, `{\b1}`, `{\i1}` and `{\u1}` are tags, `{\an8}` and the
/// like stay as a place, any other override goes, and so does what is drawn (`{\p1}`).
fn ass(text: &str) -> String {
    let mut made = String::new();
    let mut place = None;
    let mut open: Vec<char> = Vec::new();
    let mut is_drawn = false;
    let mut rest = text;
    while let Some(next) = rest.chars().next() {
        if next == '{' {
            if let Some(end) = rest.find('}') {
                for said in rest[1..end].split('\\').skip(1).map(str::trim) {
                    if let Some(number) = said.strip_prefix("an").and_then(|number| number.parse::<u8>().ok()) {
                        place = place.or(Some(number).filter(|number| (1..=9).contains(number)));
                    } else if let Some(size) = said.strip_prefix('p').and_then(|size| size.parse::<u8>().ok()) {
                        is_drawn = size > 0;
                    } else if said.starts_with('r') {
                        close(&mut made, &mut open, None);
                    } else {
                        let tag = said.chars().next().filter(|tag| "biu".contains(*tag));
                        let number = said.get(1..).and_then(|number| number.parse::<u16>().ok());
                        if let (Some(tag), Some(number)) = (tag, number) {
                            close(&mut made, &mut open, Some(tag));
                            // a weight of a letter is 100 to 900
                            if number == 1 || (tag == 'b' && number >= 600) {
                                made.push_str(&format!("<{tag}>"));
                                open.push(tag);
                            }
                        }
                    }
                }
                rest = &rest[end + 1..];
                continue;
            }
        }
        let (part, taken) = match rest.get(..2) {
            Some("\\N") => ("\n", 2),
            Some("\\n") => (" ", 2),
            Some("\\h") => ("\u{a0}", 2),
            _ => (&rest[..next.len_utf8()], next.len_utf8()),
        };
        if !is_drawn {
            made.push_str(part);
        }
        rest = &rest[taken..];
    }
    close(&mut made, &mut open, None);
    let is_said = made.replace("<b>", "").replace("<i>", "").replace("<u>", "");
    let is_said = is_said.replace("</b>", "").replace("</i>", "").replace("</u>", "");
    if is_said.trim().is_empty() {
        return String::new();
    }
    match place {
        Some(place) if place != 2 => format!("{{\\an{place}}}{made}"),
        _ => made,
    }
}

/// Ends the tag that is open, or all; those within it go on.
fn close(made: &mut String, open: &mut Vec<char>, tag: Option<char>) {
    let from = match tag {
        Some(tag) => match open.iter().position(|one| *one == tag) {
            Some(from) => from,
            None => return,
        },
        None => 0,
    };
    let within = open.split_off(from);
    for tag in within.iter().rev() {
        made.push_str(&format!("</{tag}>"));
    }
    if let Some(ended) = tag {
        for tag in within.into_iter().filter(|one| *one != ended) {
            made.push_str(&format!("<{tag}>"));
            open.push(tag);
        }
    }
}

/// Lines without empty ones or other control characters, and no longer than a cue may be.
fn cut(text: &str) -> String {
    let mut made = String::new();
    for line in text.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        let line: String = line.chars().filter(|c| !c.is_control()).collect();
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if !made.is_empty() {
            made.push('\n');
        }
        for c in line.chars() {
            if made.len() + c.len_utf8() > MAX_CUE_TEXT {
                return made;
            }
            made.push(c);
        }
    }
    made
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_of_each_form_is_that_of_subrip() {
        let of = |form, text: &str| super::text(form, text.as_bytes());
        assert_eq!(of(Form::Text, "<i>Hello</i>\r\nBob\0\n\n"), "<i>Hello</i>\nBob");
        assert_eq!(of(Form::Mp4, "\0\u{5}Hello and its styles"), "Hello");
        assert_eq!(super::text(Form::Mp4, &[0, 6, 0xfe, 0xff, 0, b'H', 0, b'i']), "Hi");
        assert_eq!(super::text(Form::Mp4, &[0]), "");
        let event = |text: &str| of(Form::Ass, &format!("0,0,Default,,0,0,0,,{text}"));
        assert_eq!(event("{\\i1}Well, now{\\i0}\\NBob"), "<i>Well, now</i>\nBob");
        assert_eq!(event("{\\an8\\pos(10,20)\\c&HFF&}Above"), "{\\an8}Above");
        assert_eq!(event("{\\b1\\i1}both{\\b0} one"), "<b><i>both</i></b><i> one</i>");
        assert_eq!(event("{\\p1}m 0 0 l 10 0 10 10{\\p0}"), "");
        assert_eq!(event("{ not closed"), "{ not closed");
        assert_eq!(of(Form::Ass, "0,0,Default"), "");
        assert!(of(Form::Text, &"é".repeat(MAX_CUE_TEXT)).len() <= MAX_CUE_TEXT);
    }
}
