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

//! How long an MP3 or an ADTS file is, by its frames. A header that counts them (Xing, Info, VBRI) is believed when the
//! bytes that it says are those of the file: of two files put together it is only the first one's. Else the heads of all
//! frames are read one after the other, in a window of the file and for [`COUNT_FOR`] at the most, and nothing is decoded.
//! FFmpeg's own reading is not used for it: its parser holds all that it finds between two frames.

use std::io::{self, Read, Seek, SeekFrom};
use std::time::{Duration, Instant};

/// How long the frames of one file are counted: somebody waits for the book that it is of.
const COUNT_FOR: Duration = Duration::from_secs(2);
/// What is held of the file at once.
const WINDOW: usize = 128 * 1024;
/// The bytes that a header and its file may differ by, in a small file a hundredth of it: what a program counts of its own frame, and padding.
const NEAR: u64 = 8 * 1024;
/// What of a frame is looked at.
const HEAD: usize = 10;

#[derive(Debug, PartialEq, Eq)]
pub enum Length {
    /// Its header says it, as FFmpeg read it.
    Said,
    /// In milliseconds.
    Counted(u64),
    /// It could not be read, or not in time.
    Unknown,
}

/// The head of one frame.
struct Frame {
    size: usize,
    samples: u64,
    rate: u64,
    /// Where an MP3's first frame has the name of its count.
    side: Option<usize>,
    /// What all frames of a sound have in common.
    kind: [u8; 2],
}

impl Frame {
    fn of(head: &[u8]) -> Option<Self> {
        let head: [u8; 7] = head.get(..7)?.try_into().ok()?;
        let [first, second, third, fourth, fifth, sixth, seventh] = head;
        if first != 0xff || second & 0xe0 != 0xe0 {
            return None;
        }
        let kind = [second & 0xfe, third & 0x0c];
        if second & 0xf6 == 0xf0 {
            // ADTS
            const RATES: [u64; 13] = [
                96_000, 88_200, 64_000, 48_000, 44_100, 32_000, 24_000, 22_050, 16_000, 12_000, 11_025, 8_000, 7_350,
            ];
            let size = usize::from(fourth & 3) << 11 | usize::from(fifth) << 3 | usize::from(sixth >> 5);
            return (size > 7).then_some(Self {
                size,
                samples: 1024 * (u64::from(seventh & 3) + 1),
                rate: *RATES.get(usize::from((third >> 2) & 15))?,
                side: None,
                kind: [second & 0xfe, third & 0x3c],
            });
        }
        let version = (second >> 3) & 3;
        let layer = 4 - usize::from((second >> 1) & 3);
        let is_first = version == 3;
        if version == 1 || layer == 4 {
            return None;
        }
        let table: [u64; 14] = match (is_first, layer) {
            (true, 1) => [32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
            (true, 2) => [32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
            (true, _) => [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
            (false, 1) => [32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
            (false, _) => [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
        };
        let bits = table.get(usize::from(third >> 4).checked_sub(1)?)? * 1000;
        let halved = match version {
            3 => 0,
            2 => 1,
            _ => 2,
        };
        let rate = [44_100, 48_000, 32_000].get(usize::from((third >> 2) & 3))? >> halved;
        let samples: u64 = match (layer, is_first) {
            (1, _) => 384,
            (3, false) => 576,
            _ => 1152,
        };
        // the parts of a frame of layer 1 are of four bytes
        let slot = if layer == 1 { 4 } else { 1 };
        let padding = u64::from((third >> 1) & 1);
        let side = match (is_first, fourth >> 6 == 3) {
            (true, false) => 32,
            (true, true) | (false, false) => 17,
            (false, true) => 9,
        };
        Some(Self {
            size: usize::try_from((samples / 8 * bits / rate / slot + padding) * slot).ok()?,
            samples,
            rate,
            side: Some(4 + side),
            kind,
        })
    }

    /// How many bytes the count in this frame is of, 0 when it does not say; none when this frame is of sound.
    fn count(&self, bytes: &[u8]) -> Option<u64> {
        let long = |at: usize| Some(u64::from(u32::from_be_bytes(bytes.get(at..at + 4)?.try_into().ok()?)));
        let named = |at: usize, name: &[u8]| bytes.get(at..at + 4) == Some(name);
        let side = self.side?;
        if named(side, b"Xing") || named(side, b"Info") {
            let has_both = long(side + 4)? & 3 == 3 && long(side + 8)? > 0;
            return Some(if has_both { long(side + 12)? } else { 0 });
        }
        named(36, b"VBRI").then(|| long(46).unwrap_or(0))
    }
}

/// How many bytes an ID3v2 tag has that begins here.
fn tag(bytes: &[u8]) -> Option<u64> {
    match bytes.get(..HEAD) {
        Some([b'I', b'D', b'3', _, _, flags, size @ ..]) => {
            let foot = u64::from(flags & 0x10 != 0) * 10;
            Some(10 + foot + size.iter().fold(0, |sum, byte| sum << 7 | u64::from(byte & 0x7f)))
        }
        _ => None,
    }
}

pub fn length(mut file: impl Read + Seek) -> Length {
    match says_all(&mut file) {
        Ok(true) => Length::Said,
        Ok(false) => match file
            .seek(SeekFrom::Start(0))
            .and_then(|_| counted(&mut file, COUNT_FOR))
        {
            Ok(Some(duration_ms)) if duration_ms > 0 => Length::Counted(duration_ms),
            _ => Length::Unknown,
        },
        Err(_) => Length::Unknown,
    }
}

/// Whether the first frame counts the others, and all that the file has.
fn says_all(file: &mut (impl Read + Seek)) -> io::Result<bool> {
    let mut end = file.seek(SeekFrom::End(0))?;
    let mut read = |at: u64, most: u64| {
        let mut bytes = Vec::new();
        file.seek(SeekFrom::Start(at))?;
        file.by_ref().take(most).read_to_end(&mut bytes).map(|_| bytes)
    };
    let mut start = 0;
    let mut head = read(start, 4096)?;
    for _ in 0..4 {
        let Some(size) = tag(&head) else { break };
        start += size;
        head = read(start, 4096)?;
    }
    let Some((at, bytes)) = (0..head.len()).find_map(|at| {
        let own = &head[at..];
        Frame::of(own)?.count(own).map(|bytes| (at as u64, bytes))
    }) else {
        return Ok(false);
    };
    // the tags after the sound: that of old, and before it APE's
    if end >= 128 && read(end - 128, 3)? == b"TAG" {
        end -= 128;
    }
    if end >= 32 {
        let foot = read(end - 32, 32)?;
        if foot.starts_with(b"APETAGEX") {
            let long = |at: usize| {
                foot[at..at + 4]
                    .iter()
                    .rev()
                    .fold(0, |sum, byte| sum << 8 | u64::from(*byte))
            };
            end = end.saturating_sub(long(12) + (long(20) >> 31) * 32);
        }
    }
    Ok(bytes > 0 && end.saturating_sub(start + at).abs_diff(bytes) <= NEAR.min(bytes / 100))
}

/// How long all frames are together in milliseconds, or none when they are too many for the time.
fn counted(file: &mut impl Read, most: Duration) -> io::Result<Option<u64>> {
    let until = Instant::now() + most;
    let mut window: Vec<u8> = Vec::with_capacity(WINDOW);
    let (mut at, mut is_end) = (0, false);
    // what is still to be passed over
    let mut past = 0_u64;
    let mut nanos = 0_u128;
    let mut kind = None;
    loop {
        let step = usize::try_from(past).unwrap_or(usize::MAX).min(window.len() - at);
        at += step;
        past -= step as u64;
        // a frame and the head of the next one
        if !is_end && window.len() - at < 8192 {
            if Instant::now() > until {
                return Ok(None);
            }
            window.drain(..at);
            at = 0;
            let room = (WINDOW - window.len()) as u64;
            is_end = file.by_ref().take(room).read_to_end(&mut window)? == 0;
            continue;
        }
        if past > 0 {
            break;
        }
        let rest = &window[at..];
        if rest.len() < HEAD {
            break;
        }
        if let Some(size) = tag(rest) {
            past = size;
            continue;
        }
        let frame = Frame::of(rest).filter(|frame| {
            // the next one of a sound, or one that another follows or the end does
            kind == Some(frame.kind)
                || match rest.get(frame.size..) {
                    Some(next) if next.len() >= HEAD => {
                        tag(next).is_some() || Frame::of(next).is_some_and(|next| next.kind == frame.kind)
                    }
                    Some(_) => true,
                    None => false,
                }
        });
        if let Some(frame) = frame {
            if frame.count(rest).is_none() {
                nanos += u128::from(frame.samples) * 1_000_000_000 / u128::from(frame.rate);
            }
            kind = Some(frame.kind);
            past = frame.size as u64;
            continue;
        }
        kind = None;
        let other = rest[1..].iter().position(|byte| matches!(byte, 0xff | b'I'));
        at += other.map_or(rest.len(), |other| other + 1);
    }
    Ok(Some(u64::try_from(nanos / 1_000_000).unwrap_or(u64::MAX)))
}

#[cfg(test)]
#[path = "frames_tests.rs"]
mod tests;
