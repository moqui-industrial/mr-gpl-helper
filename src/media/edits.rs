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

//! Which part of a track an MP4 or MOV shows (its edit list), for a copy without metadata ([`super::strip`]). A film that was
//! trimmed in a phone still has all that was cut away, marked as not shown; FFmpeg hands those packets on with a mark that a
//! program cannot read through its safe interface, so what is shown is read here from the file itself.

use std::io::{self, Read, Seek, SeekFrom, Write};

/// What an edit list shows of a track.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shown {
    /// The track's number, which is FFmpeg's of its stream.
    pub track: u32,
    /// How many pieces of the track one after another.
    pub pieces: usize,
    /// When the first begins and the last ends, in the film's units; no end where the list leaves it open.
    pub start: u64,
    pub end: Option<u64>,
    /// How many of those are a second.
    pub scale: u32,
}

/// The most edits of a track that are read: a list has one or two.
const MOST_EDITS: u32 = 10_000;
/// Boxes in one box that are looked at.
const MOST_BOXES: usize = 100_000;

/// What each track with an edit list shows; none for a file that is no MP4.
///
/// # Errors
///
/// The file cannot be read, or its lists are not what they are to be; [`io::ErrorKind::Unsupported`] for an old QuickTime file whose index
/// is compressed.
pub fn shown(file: &mut (impl Read + Seek), len: u64) -> io::Result<Vec<Shown>> {
    let Some(moov) = first(file, 0..len, b"moov")? else {
        return Ok(Vec::new());
    };
    // an index that is compressed is not read here, and FFmpeg reads it
    if first(file, moov.clone(), b"cmov")?.is_some() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let scale = match first(file, moov.clone(), b"mvhd")? {
        Some(header) => scale_of(file, header.start)?,
        None => return Ok(Vec::new()),
    };
    let mut all = Vec::new();
    for (kind, track) in boxes(file, moov)? {
        if &kind != b"trak" {
            continue;
        }
        let Some(list) = first(file, track.clone(), b"edts")? else {
            continue;
        };
        let Some(list) = first(file, list, b"elst")? else {
            continue;
        };
        let Some(header) = first(file, track.clone(), b"tkhd")? else {
            continue;
        };
        let Some(media) = first(file, track, b"mdia")? else {
            continue;
        };
        let Some(media) = first(file, media, b"mdhd")? else {
            continue;
        };
        let long = number(file, header.start, 1)? == 1;
        let number_of = number(file, header.start + if long { 20 } else { 12 }, 4)?;
        let media_scale = scale_of(file, media.start)?;
        if let Some(shown) = pieces(file, list.start, scale, media_scale)? {
            all.push(Shown {
                track: u32::try_from(number_of).unwrap_or(0),
                ..shown
            });
        }
    }
    Ok(all)
}

/// Names the HEVC of an MP4 `hvc1`, which says that its parameters are in the index alone, where FFmpeg's muxer calls it
/// `hev1`: players of Apple take nothing else. Only for a file whose packets have none of them.
///
/// # Errors
///
/// The file cannot be read or written.
pub fn name_hvc1(file: &mut (impl Read + Write + Seek), len: u64) -> io::Result<()> {
    let Some(moov) = first(file, 0..len, b"moov")? else {
        return Ok(());
    };
    for (kind, track) in boxes(file, moov)? {
        if &kind != b"trak" {
            continue;
        }
        let mut within = Some(track);
        for part in [b"mdia", b"minf", b"stbl", b"stsd"] {
            within = match within {
                Some(range) => first(file, range, part)?,
                None => None,
            };
        }
        // the first entry, after the version and the count, its kind after its size
        let Some(at) = within.map(|table| table.start + 12) else {
            continue;
        };
        if number(file, at, 4)? == u64::from(u32::from_be_bytes(*b"hev1")) {
            file.seek(SeekFrom::Start(at))?;
            file.write_all(b"hvc1")?;
        }
    }
    file.flush()
}

/// The list at `at`: empty edits, by which a track begins later, and pieces. None where it shows no piece.
fn pieces(file: &mut (impl Read + Seek), at: u64, scale: u32, media_scale: u32) -> io::Result<Option<Shown>> {
    let long = number(file, at, 1)? == 1;
    let count = number(file, at + 4, 4)?;
    if count > u64::from(MOST_EDITS) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let width: u8 = if long { 8 } else { 4 };
    let mut shown: Option<Shown> = None;
    let mut time = 0u64;
    // where in the track a piece would go on from the one before it
    let mut next = 0u128;
    for edit in 0..count {
        let at = at + 8 + edit * (2 * u64::from(width) + 4);
        let duration = number(file, at, width)?;
        let from = number(file, at + u64::from(width), width)?;
        let is_empty = from == if long { u64::MAX } else { u64::from(u32::MAX) };
        let end = time.saturating_add(duration);
        if !is_empty {
            let length = u128::from(duration) * u128::from(media_scale) / u128::from(scale.max(1));
            // a unit of the film's
            let close = u128::from(media_scale / scale.max(1)) + 1;
            let shown = shown.get_or_insert(Shown {
                track: 0,
                pieces: 0,
                start: time,
                end: None,
                scale,
            });
            if shown.pieces == 0 || u128::from(from).abs_diff(next) > close {
                shown.pieces += 1;
            }
            shown.end = (duration > 0).then_some(end);
            next = u128::from(from) + length;
        }
        time = end;
    }
    Ok(shown)
}

/// The units a second that `mvhd` and `mdhd` have in the same place.
fn scale_of(file: &mut (impl Read + Seek), at: u64) -> io::Result<u32> {
    let long = number(file, at, 1)? == 1;
    Ok(u32::try_from(number(file, at + if long { 20 } else { 12 }, 4)?).unwrap_or(0))
}

/// A number of `width` bytes, at most 8.
fn number(file: &mut (impl Read + Seek), at: u64, width: u8) -> io::Result<u64> {
    let mut bytes = [0; 8];
    file.seek(SeekFrom::Start(at))?;
    file.read_exact(&mut bytes[8 - usize::from(width)..])?;
    Ok(u64::from_be_bytes(bytes))
}

type Range = std::ops::Range<u64>;

fn first(file: &mut (impl Read + Seek), within: Range, kind: &[u8; 4]) -> io::Result<Option<Range>> {
    let mut found = walk(file, within, |found| found == kind)?;
    Ok(found.pop().filter(|(found, _)| found == kind).map(|(_, body)| body))
}

fn boxes(file: &mut (impl Read + Seek), within: Range) -> io::Result<Vec<([u8; 4], Range)>> {
    walk(file, within, |_| false)
}

/// The boxes of a box, each its kind and where its body is, up to the one that `is_last`, which is then the last.
/// A file that ends early has those that are there.
fn walk(
    file: &mut (impl Read + Seek),
    within: Range,
    is_last: impl Fn(&[u8; 4]) -> bool,
) -> io::Result<Vec<([u8; 4], Range)>> {
    let mut found = Vec::new();
    let mut at = within.start;
    for _ in 0..MOST_BOXES {
        if within.end.saturating_sub(at) < 8 {
            break;
        }
        let kind = u32::try_from(number(file, at + 4, 4)?).unwrap_or(0).to_be_bytes();
        let (head, size) = match number(file, at, 4)? {
            0 => (8, within.end - at),
            1 => (16, number(file, at + 8, 8)?),
            size => (8, size),
        };
        if size < head {
            break;
        }
        let end = at.saturating_add(size).min(within.end);
        let last = is_last(&kind);
        if last {
            found.clear();
        }
        found.push((kind, at + head..end));
        if last {
            return Ok(found);
        }
        at = end;
    }
    Ok(found)
}

#[cfg(test)]
#[path = "edits_tests.rs"]
mod tests;
