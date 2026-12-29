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

//! What a recorder writes inside the coded picture itself, taken out in place: a copy of a stream ([`super::strip`]) carries
//! its packets as they are, and a camera may have put its own words among them. AVCHD camcorders write the date and the
//! place into the H.264 stream, and encoders their name and settings.
//!
//! - **What is kept is listed, not what goes.** Of the messages of an H.264 or HEVC stream (SEI) only those stay that a
//!   decoder or a screen needs: buffering and timing, frame packing, turning, HDR and closed captions. Every other is
//!   overwritten, whatever its number.
//! - **In place.** A message's bytes are overwritten and no size changes, so nothing of the container has to follow, and a
//!   packet stays the packet the demuxer gave. The decoder passes over a message of a kind it does not know.
//! - **A codec not listed here is not copied** ([`Coded::of`]): nobody has looked at what its pictures may say.
//!
//! The same functions read the finished copy again: they answer whether they changed anything, and of a clean stream they
//! change nothing.

use std::ops::Range;

use ffmpeg_next::codec::Id;

/// How the pictures of a stream are written, as far as words may be among them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coded {
    /// H.264 or HEVC: units after a length of so many bytes, or after start codes (0).
    Units {
        hevc: bool,
        length: usize,
    },
    /// MPEG-1, MPEG-2, MPEG-4 part 2 and VC-1: units after start codes.
    StartCodes(StartCodes),
    Av1,
    /// A JPEG for each picture.
    Jpeg,
    /// Nothing but the picture.
    Plain,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StartCodes {
    Mpeg2,
    Mpeg4,
    Vc1,
}

/// The stream is not what its codec says, so what is in it is not known.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Unreadable;

type Scrubbed = Result<bool, Unreadable>;

impl Coded {
    /// How a video codec's pictures are written, with the private data its container keeps for it; none for a codec that
    /// is not looked into.
    pub fn of(id: Id, private: &[u8]) -> Option<Coded> {
        Some(match id {
            Id::H264 => Coded::Units {
                hevc: false,
                length: match private {
                    [1, _, _, _, sizes, _, _, ..] => usize::from(sizes & 3) + 1,
                    _ => 0,
                },
            },
            Id::HEVC => Coded::Units {
                hevc: true,
                length: if is_hvcc(private) {
                    usize::from(private[21] & 3) + 1
                } else {
                    0
                },
            },
            Id::MPEG1VIDEO | Id::MPEG2VIDEO => Coded::StartCodes(StartCodes::Mpeg2),
            Id::MPEG4 => Coded::StartCodes(StartCodes::Mpeg4),
            Id::VC1 => Coded::StartCodes(StartCodes::Vc1),
            Id::AV1 => Coded::Av1,
            Id::MJPEG => Coded::Jpeg,
            Id::VP8
            | Id::VP9
            | Id::H263
            | Id::MSMPEG4V2
            | Id::MSMPEG4V3
            | Id::WMV1
            | Id::WMV2
            | Id::WMV3
            | Id::PRORES => Coded::Plain,
            _ => return None,
        })
    }

    /// Overwrites what a packet says beside its picture. Whether there was anything.
    ///
    /// # Errors
    ///
    /// A packet that is not written as its codec is.
    pub fn packet(self, data: &mut [u8]) -> Scrubbed {
        match self {
            Coded::Units { hevc, length: 0 } => {
                let mut changed = false;
                for unit in after_start_codes(data) {
                    changed |= picture_unit(&mut data[unit], hevc);
                }
                Ok(changed)
            }
            Coded::Units { hevc, length } => {
                let mut changed = false;
                let mut at = 0;
                while at < data.len() {
                    let size = data.get(at..at + length).ok_or(Unreadable)?;
                    let size = size.iter().fold(0usize, |size, byte| (size << 8) | usize::from(*byte));
                    let start = at + length;
                    let unit = data.get_mut(start..start.saturating_add(size)).ok_or(Unreadable)?;
                    changed |= picture_unit(unit, hevc);
                    at = start + size;
                }
                Ok(changed)
            }
            Coded::StartCodes(kind) => {
                let mut changed = false;
                for unit in after_start_codes(data) {
                    changed |= words_unit(&mut data[unit], kind);
                }
                Ok(changed)
            }
            Coded::Av1 => obus(data),
            Coded::Jpeg => jpegs(data),
            Coded::Plain => Ok(false),
        }
    }
}

/// The private data that a container keeps for a stream, without words; none where it has none as it is.
///
/// # Errors
///
/// Private data that is not what its codec's is.
pub fn private_data(id: Id, data: &[u8]) -> Result<Option<Vec<u8>>, Unreadable> {
    let mut clean = data.to_vec();
    let changed = match id {
        Id::HEVC if is_hvcc(data) => hvcc(&mut clean)?,
        Id::H264 if data.first() == Some(&1) => false,
        // the header of `av1C`, then OBUs
        Id::AV1 if data.first() == Some(&0x81) && data.len() > 4 => obus(&mut clean[4..])?,
        Id::AV1 => false,
        Id::MJPEG => false,
        Id::VORBIS => return vorbis(data).map(|clean| (clean != data).then_some(clean)),
        Id::FLAC => return flac(data).map(|clean| (clean.len() != data.len()).then(|| clean.to_vec())),
        _ => match Coded::of(id, &[]) {
            Some(coded @ (Coded::Units { .. } | Coded::StartCodes(_))) => coded.packet(&mut clean)?,
            _ => false,
        },
    };
    Ok(changed.then_some(clean))
}

/// `hvcC`, as FFmpeg tells it from start codes.
fn is_hvcc(data: &[u8]) -> bool {
    data.len() >= 23 && (data[0] != 0 || data[1] != 0 || data[2] > 1)
}

fn hvcc(data: &mut [u8]) -> Scrubbed {
    let mut changed = false;
    let mut at = 23;
    let two = |data: &[u8], at: usize| -> Result<usize, Unreadable> {
        let bytes = data.get(at..at + 2).ok_or(Unreadable)?;
        Ok(usize::from(bytes[0]) << 8 | usize::from(bytes[1]))
    };
    for _ in 0..data[22] {
        let count = two(data, at + 1)?;
        at += 3;
        for _ in 0..count {
            let size = two(data, at)?;
            at += 2;
            changed |= picture_unit(data.get_mut(at..at + size).ok_or(Unreadable)?, true);
            at += size;
        }
    }
    Ok(changed)
}

/// Where the units after each `00 00 01` are, without the zeros before the next.
fn after_start_codes(data: &[u8]) -> Vec<Range<usize>> {
    let mut starts = Vec::new();
    let mut at = 0;
    while at + 3 <= data.len() {
        if data[at + 2] > 1 {
            at += 3;
        } else if data[at..at + 3] == [0, 0, 1] {
            starts.push(at + 3);
            at += 3;
        } else {
            at += 1;
        }
    }
    let ends = starts.iter().skip(1).map(|start| start - 3).chain([data.len()]);
    starts
        .iter()
        .zip(ends)
        .map(|(&start, end)| {
            let zeros = data[start..end].iter().rev().take_while(|byte| **byte == 0).count();
            start..end - zeros
        })
        .collect()
}

// ---- H.264 and HEVC ----

/// The messages of an H.264 stream that stay: buffering, timing, filler, recovery, scenes and stills, frame packing,
/// turning, HDR (mastering display, light level, transfer, ambient light).
const H264_KEPT: &[usize] = &[0, 1, 3, 6, 9, 10, 11, 45, 47, 137, 144, 147, 148];
/// Those of an HEVC stream: the same, its structure and its hashes, alpha, and the two pictures of a spatial video.
const HEVC_KEPT: &[usize] = &[
    0, 1, 3, 6, 45, 47, 128, 129, 130, 131, 132, 133, 134, 135, 137, 144, 147, 148, 160, 161, 162, 163, 164, 165, 166,
    167, 168, 176,
];

/// Registered messages (ITU-T T.35) that stay, by how they begin: closed captions, the active part of the picture,
/// HDR10+, Dolby Vision and HDR Vivid.
const REGISTERED_KEPT: &[&[u8]] = &[
    &[0xb5, 0x00, 0x31, b'G', b'A', b'9', b'4'],
    &[0xb5, 0x00, 0x31, b'D', b'T', b'G', b'1'],
    &[0xb5, 0x00, 0x3c, 0x00, 0x01, 0x04],
    &[0xb5, 0x00, 0x3b, 0x00, 0x00, 0x08, 0x00],
    &[0x26, 0x00, 0x04, 0x00, 0x05],
];

/// The registered message of a user (ITU-T T.35).
const REGISTERED: usize = 4;

fn picture_unit(unit: &mut [u8], hevc: bool) -> bool {
    let Some(first) = unit.first().copied() else {
        return false;
    };
    if hevc {
        // 62 and 63 are Dolby Vision's
        match (first >> 1) & 0x3f {
            39 | 40 => messages(unit.get_mut(2..).unwrap_or_default(), HEVC_KEPT),
            41..=61 => overwrite(unit.get_mut(2..).unwrap_or_default(), None),
            _ => false,
        }
    } else {
        match first & 0x1f {
            6 => messages(&mut unit[1..], H264_KEPT),
            0 | 24..=31 => overwrite(&mut unit[1..], None),
            _ => false,
        }
    }
}

/// The messages of a unit: each a kind, a size, and so many bytes, not counting the `03` that keeps two zeros from being
/// a start code. One that does not fit is overwritten to the end.
fn messages(unit: &mut [u8], kept: &[usize]) -> bool {
    // where the bytes of the message are, without those
    let mut bytes = Vec::with_capacity(unit.len());
    let mut zeros = 0;
    for (at, byte) in unit.iter().enumerate() {
        if zeros >= 2 && *byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if *byte == 0 { zeros + 1 } else { 0 };
        bytes.push(at);
    }
    // the end: a bit that is set, and zeros
    while bytes.last().is_some_and(|at| unit[*at] == 0) {
        bytes.pop();
    }
    if bytes.last().is_some_and(|at| unit[*at] == 0x80) {
        bytes.pop();
    }
    let mut changed = false;
    let mut at = 0;
    while at < bytes.len() {
        let mut number = || {
            let mut sum = 0usize;
            loop {
                let byte = unit[*bytes.get(at)?];
                at += 1;
                sum += usize::from(byte);
                if byte != 0xff {
                    return Some(sum);
                }
            }
        };
        let kind = number();
        let size = number();
        let (Some(kind), Some(size)) = (kind, size) else { break };
        let end = at.saturating_add(size);
        let whole = end <= bytes.len();
        let message = &bytes[at..end.min(bytes.len())];
        let stays = whole
            && (kept.contains(&kind)
                || kind == REGISTERED
                    && REGISTERED_KEPT.iter().any(|known| {
                        known.len() <= size && known.iter().zip(message).all(|(byte, at)| unit[*at] == *byte)
                    }));
        if !stays {
            changed |= overwrite(unit, Some(message));
        }
        at = end;
    }
    changed
}

/// Overwrites the bytes of `unit` (those at `places`, or all) with ones. A `00 00 03` stays: its last byte is not counted
/// as one of the message, and without the zeros before it it would be.
fn overwrite(unit: &mut [u8], places: Option<&[usize]>) -> bool {
    let size = unit.len();
    let mut changed = false;
    let mut put = |at: usize| {
        let guard = |from: Option<usize>| from.is_some_and(|from| unit.get(from..from + 3) == Some(&[0, 0, 3]));
        if unit[at] != 0xff && !(guard(Some(at)) || guard(at.checked_sub(1)) || guard(at.checked_sub(2))) {
            unit[at] = 0xff;
            changed = true;
        }
    };
    match places {
        Some(places) => places.iter().copied().for_each(&mut put),
        None => (0..size).for_each(&mut put),
    }
    changed
}

// ---- MPEG-1, MPEG-2, MPEG-4 part 2, VC-1 ----

/// User data of MPEG-1 and MPEG-2 that stays: closed captions and the active part of the picture.
const MPEG2_KEPT: &[&[u8]] = &[b"GA94", b"DTG1"];
/// That of MPEG-4: an encoder's name, by which decoders know what to put right.
const MPEG4_KEPT: &[&[u8]] = &[b"DivX", b"XviD", b"Lavc", b"FFmpeg"];
/// The most of a name.
const MOST_NAME: usize = 40;

/// A unit after a start code, its first byte the code's.
fn words_unit(unit: &mut [u8], kind: StartCodes) -> bool {
    let Some((code, words)) = unit.split_first_mut() else {
        return false;
    };
    let stays = match (kind, *code) {
        (StartCodes::Mpeg2, 0xb2) => MPEG2_KEPT.iter().any(|known| words.starts_with(known)),
        (StartCodes::Mpeg4, 0xb2) => {
            words.len() <= MOST_NAME && MPEG4_KEPT.iter().any(|known| words.starts_with(known))
        }
        (StartCodes::Vc1, 0x1b..=0x1f) => false,
        _ => true,
    };
    if stays || words.iter().all(|byte| *byte == 0xff) {
        return false;
    }
    words.fill(0xff);
    true
}

// ---- AV1 ----

const OBU_METADATA: u8 = 5;
const OBU_PADDING: u8 = 15;

/// A number of AV1 (leb128) and what follows it.
fn leb128(data: &[u8]) -> Option<(usize, &[u8])> {
    let mut value = 0usize;
    for (at, byte) in data.iter().take(8).enumerate() {
        value |= usize::from(byte & 0x7f).checked_shl(u32::try_from(at * 7).ok()?)?;
        if byte & 0x80 == 0 {
            return Some((value, &data[at + 1..]));
        }
    }
    None
}

/// The units of an AV1 packet: metadata that is not HDR, the layers' or captions becomes padding, which is empty.
fn obus(data: &mut [u8]) -> Scrubbed {
    let mut changed = false;
    let mut at = 0;
    while at < data.len() {
        let header = data[at];
        let start = at + 1 + usize::from(header & 4 != 0);
        let body = if header & 2 == 0 {
            start..data.len()
        } else {
            let (size, rest) = leb128(data.get(start..).ok_or(Unreadable)?).ok_or(Unreadable)?;
            let from = data.len() - rest.len();
            from..from.saturating_add(size)
        };
        let end = body.end;
        let unit = data.get_mut(body).ok_or(Unreadable)?;
        let kind = (header >> 3) & 15;
        let goes = match kind {
            OBU_METADATA => match leb128(unit) {
                Some((1..=3, _)) => false,
                Some((REGISTERED, message)) => !REGISTERED_KEPT.iter().any(|known| message.starts_with(known)),
                _ => true,
            },
            OBU_PADDING => true,
            _ => false,
        };
        if goes {
            if let Some((last, padding)) = unit.split_last_mut() {
                if *last != 0x80 || padding.iter().any(|byte| *byte != 0xff) {
                    padding.fill(0xff);
                    *last = 0x80;
                    changed = true;
                }
            }
            changed |= kind != OBU_PADDING;
            data[at] = header & 0x87 | OBU_PADDING << 3;
        }
        at = end;
    }
    Ok(changed)
}

// ---- Motion JPEG ----

/// The pictures of a packet (one, or two of an interlaced film): of their segments only those that say how to decode
/// stay, a color profile among them, and nothing after the last picture.
fn jpegs(data: &mut [u8]) -> Scrubbed {
    let mut changed = false;
    let mut at = 0;
    loop {
        if !data[at..].starts_with(&[0xff, 0xd8]) {
            // what follows a picture is no part of one
            if at == 0 {
                return Err(Unreadable);
            }
            changed |= zero(&mut data[at..]);
            return Ok(changed);
        }
        at += 2;
        loop {
            // to the next marker, over the picture's own data
            while at + 1 < data.len() && !(data[at] == 0xff && !matches!(data[at + 1], 0 | 0xd0..=0xd7 | 0xff)) {
                at += 1;
            }
            if at + 1 >= data.len() {
                return Ok(changed);
            }
            let marker = data[at + 1];
            at += 2;
            if marker == 0xd9 {
                break;
            }
            if marker == 0x01 {
                continue;
            }
            let size = data.get(at..at + 2).ok_or(Unreadable)?;
            let size = usize::from(size[0]) << 8 | usize::from(size[1]);
            let end = at + size;
            let segment = data.get_mut(at + 2..end).ok_or(Unreadable)?;
            let words = match marker {
                // JFIF or AVI1, without its small picture
                0xe0 => segment.get_mut(14..).unwrap_or_default(),
                0xe2 if segment.starts_with(b"ICC_PROFILE\0") => &mut [],
                0xe1..=0xed | 0xef | 0xfe => segment,
                _ => &mut [],
            };
            changed |= zero(words);
            at = end;
        }
        // a second picture may start on the next even place
        while at < data.len() && matches!(data[at], 0 | 0xff) && !data[at..].starts_with(&[0xff, 0xd8]) {
            at += 1;
        }
        if at == data.len() {
            return Ok(changed);
        }
    }
}

fn zero(words: &mut [u8]) -> bool {
    let changed = words.iter().any(|byte| *byte != 0);
    words.fill(0);
    changed
}

// ---- Sound ----

/// Vorbis' three headers with an empty one in the place of the second, which has the tags.
fn vorbis(data: &[u8]) -> Result<Vec<u8>, Unreadable> {
    let (first, last) = if data.starts_with(&[0, 30]) {
        let mut parts = Vec::new();
        let mut rest = data;
        for _ in 0..3 {
            let (size, after) = rest.split_at_checked(2).ok_or(Unreadable)?;
            let size = usize::from(size[0]) << 8 | usize::from(size[1]);
            let (part, after) = after.split_at_checked(size).ok_or(Unreadable)?;
            parts.push(part);
            rest = after;
        }
        (parts[0], parts[2])
    } else {
        let mut rest = data.strip_prefix(&[2]).ok_or(Unreadable)?;
        let mut sizes = [0usize; 2];
        for size in &mut sizes {
            loop {
                let (byte, after) = rest.split_first().ok_or(Unreadable)?;
                rest = after;
                *size += usize::from(*byte);
                if *byte != 0xff {
                    break;
                }
            }
        }
        let (first, rest) = rest.split_at_checked(sizes[0]).ok_or(Unreadable)?;
        let (_, last) = rest.split_at_checked(sizes[1]).ok_or(Unreadable)?;
        (first, last)
    };
    if !first.starts_with(b"\x01vorbis") || !last.starts_with(b"\x05vorbis") {
        return Err(Unreadable);
    }
    let size = u8::try_from(first.len())
        .ok()
        .filter(|size| *size < 255)
        .ok_or(Unreadable)?;
    // no vendor, no words, the bit that ends it
    const EMPTY: &[u8; 16] = b"\x03vorbis\0\0\0\0\0\0\0\0\x01";
    let mut clean = vec![2, size, 16];
    clean.extend_from_slice(first);
    clean.extend_from_slice(EMPTY);
    clean.extend_from_slice(last);
    Ok(clean)
}

/// FLAC's stream information alone, of a file's header that has tags and pictures behind it.
fn flac(data: &[u8]) -> Result<&[u8], Unreadable> {
    const SIZE: usize = 34;
    let data = data.strip_prefix(b"fLaC").unwrap_or(data);
    if data.len() == SIZE {
        return Ok(data);
    }
    match data {
        [kind, 0, 0, 34, rest @ ..] if kind & 0x7f == 0 => rest.get(..SIZE).ok_or(Unreadable),
        _ => Err(Unreadable),
    }
}

#[cfg(test)]
#[path = "scrub_tests.rs"]
mod tests;
