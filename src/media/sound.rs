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

//! What of a packet of sound is sound, for a copy without metadata ([`super::strip`]). Tags of a sound file lie between
//! its frames and after the last, and FFmpeg hands some of them on as a part of a packet.
//!
//! - **A codec whose frames tell their own length** (MP3, AAC with ADTS headers, AMR) is held to it: what is no whole frame is left
//!   out, and a frame with a tag in it. In a file of nothing but frames ([`is_bare`]) one that no other follows at once goes too: a frame that was cut
//!   off counts what comes after it as its own. For AAC that is read from the file itself ([`Followed`]). FLAC, AC-3 and E-AC-3 have a checksum at
//!   their end, which says that they are whole.
//! - **One whose frames do not** (Opus, Vorbis, ALAC, AAC in MP4, WMA, PCM) is in containers alone that say where each packet
//!   ends. The packet is taken as the container has it; padding that Opus marks as such is zeroed. A WAV that does not say how
//!   long its sound is, or says it wrong, ends where the chunks after it begin ([`wav_sound`]). The pages of Ogg have a checksum, which FFmpeg holds
//!   them to.
//! - **A codec not listed is not copied** ([`Sound::of`]).
//!
//! The finished copy is read by the same functions, which find nothing to take out of it.

use std::collections::HashSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::io::{self, Read, Seek, SeekFrom};

use ffmpeg_next::codec::Id;

use super::scrub::Unreadable;

/// How the packets of a stream of sound are held to what they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sound {
    /// MPEG layers 1 to 3.
    Mpeg,
    /// AAC: frames with ADTS headers, or, where the container keeps what they would say, one by itself.
    Aac {
        alone: bool,
    },
    Flac,
    /// AC-3 and E-AC-3.
    Ac3,
    Amr {
        wide: bool,
    },
    /// One or two channels, so one packet's rules.
    Opus,
    Vorbis,
    /// What the container says is a packet.
    Held,
}

impl Sound {
    /// The rule for a codec, with the private data its container keeps for it; none for a codec that has none.
    pub fn of(id: Id, private: &[u8]) -> Option<Sound> {
        Some(match id {
            Id::MP1 | Id::MP2 | Id::MP3 => Sound::Mpeg,
            Id::AAC => Sound::Aac {
                alone: !private.is_empty(),
            },
            Id::FLAC => Sound::Flac,
            Id::AC3 | Id::EAC3 => Sound::Ac3,
            Id::AMR_NB => Sound::Amr { wide: false },
            Id::AMR_WB => Sound::Amr { wide: true },
            Id::OPUS if private.get(18).is_none_or(|family| *family == 0) => Sound::Opus,
            Id::VORBIS => Sound::Vorbis,
            Id::OPUS | Id::ALAC | Id::WMAV1 | Id::WMAV2 | Id::WMAPRO | Id::GSM_MS => Sound::Held,
            _ if is_samples(id) => Sound::Held,
            _ => return None,
        })
    }

    /// How many bytes of a packet, from its start, are sound, and whether some of those were overwritten.
    ///
    /// # Errors
    ///
    /// A packet that does not begin with sound.
    pub fn packet(self, data: &mut [u8]) -> Result<(usize, bool), Unreadable> {
        let kept = match self {
            Sound::Mpeg => frames(data, mpeg_frame),
            Sound::Aac { .. } if adts_frame(data).is_some() => frames(data, adts_frame),
            Sound::Aac { alone } => usize::from(alone) * data.len(),
            Sound::Flac => flac_frame(data),
            Sound::Ac3 => frames(data, ac3_frame),
            Sound::Amr { wide } => frames(data, |data| amr_frame(data, wide)),
            Sound::Opus => return Ok((data.len(), opus_padding(data)?)),
            // the first bit of a header, which has the tags, is set
            Sound::Vorbis => data.first().map_or(0, |first| usize::from(first & 1 == 0) * data.len()),
            Sound::Held => data.len(),
        };
        let is_cut = match self {
            Sound::Mpeg | Sound::Aac { .. } => holds_tag(&data[..kept]),
            Sound::Amr { .. } => holds_tag(&data[..kept]) || has_letters(&data[..kept]),
            _ => false,
        };
        if kept == 0 || is_cut {
            return Err(Unreadable);
        }
        Ok((kept, false))
    }

    /// Whether nothing after this packet is told to be sound: a frame of AMR begins with one byte, as many a letter is.
    pub fn is_over(self, data: &[u8]) -> bool {
        matches!(self, Sound::Amr { wide } if amr_frame(data, wide).is_none())
    }
}

/// Whether FFmpeg reads a file of this demuxer frame after frame, with nothing of a container between them, and says rightly
/// where each is.
pub fn is_bare(demuxer: &str) -> bool {
    matches!(demuxer, "mp3" | "amr" | "amrnb" | "amrwb")
}

/// Whether twelve bytes one after another are letters, digits or signs, and not one or two again and again, which sound hardly
/// ever has.
fn has_letters(frame: &[u8]) -> bool {
    frame.windows(12).any(|part| {
        part.iter().all(|byte| matches!(byte, b' '..=b'~')) && part.iter().collect::<HashSet<_>>().len() > 3
    })
}

/// Whether the last frame of a file is sound as far as can be told. No frame after it says that it was not cut off and ends
/// with a part of a text by chance, so one with letters is none, but for the name that an encoder fills its frames with.
pub fn is_last(frame: &[u8]) -> bool {
    !has_letters(frame) || frame.windows(4).any(|four| four == b"LAME" || four == b"Lavc")
}

/// PCM and ADPCM.
fn is_samples(id: Id) -> bool {
    let name = id.name();
    name.starts_with("pcm_") || name.starts_with("adpcm_")
}

/// The length of the whole frames that a packet begins with.
fn frames(data: &[u8], frame: impl Fn(&[u8]) -> Option<usize>) -> usize {
    let mut at = 0;
    while let Some(size) = frame(&data[at..]) {
        if size == 0 || size > data.len() - at {
            break;
        }
        at += size;
    }
    at
}

/// The length that the header of an MPEG frame says; none of one that says none ("free format").
fn mpeg_frame(data: &[u8]) -> Option<usize> {
    const FIRST: [[usize; 14]; 3] = [
        [32, 64, 96, 128, 160, 192, 224, 256, 288, 320, 352, 384, 416, 448],
        [32, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384],
        [32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320],
    ];
    const SECOND: [[usize; 14]; 2] = [
        [32, 48, 56, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256],
        [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160],
    ];
    let header = data.get(..4)?;
    if header[0] != 0xff || header[1] & 0xe0 != 0xe0 {
        return None;
    }
    // of MPEG 1, 2 and 2.5 by how often their rate is halved
    let halved = match (header[1] >> 3) & 3 {
        3 => 0,
        2 => 1,
        0 => 2,
        _ => return None,
    };
    let layer = 4 - usize::from((header[1] >> 1) & 3);
    let rate = [44_100usize, 48_000, 32_000].get(usize::from((header[2] >> 2) & 3))? >> halved;
    let place = usize::from(header[2] >> 4).checked_sub(1)?;
    let bits = 1000
        * match (halved, layer) {
            (0, 1..=3) => *FIRST[layer - 1].get(place)?,
            (_, 1) => *SECOND[0].get(place)?,
            (_, 2 | 3) => *SECOND[1].get(place)?,
            _ => return None,
        };
    let padded = usize::from((header[2] >> 1) & 1);
    Some(match (halved, layer) {
        (_, 1) => (12 * bits / rate + padded) * 4,
        (1.., 3) => 72 * bits / rate + padded,
        _ => 144 * bits / rate + padded,
    })
}

fn adts_frame(data: &[u8]) -> Option<usize> {
    let header = data.get(..7)?;
    if header[0] != 0xff || header[1] & 0xf6 != 0xf0 {
        return None;
    }
    let size = usize::from(header[3] & 3) << 11 | usize::from(header[4]) << 3 | usize::from(header[5] >> 5);
    (size > 7).then_some(size)
}

/// The frames of a file of AAC with ADTS headers that end where another begins, or the file. FFmpeg goes on after a frame at
/// the next header it finds, and does not say that it passed something over: its positions leave that out.
pub struct Followed(HashSet<u64>);

impl Followed {
    /// # Errors
    ///
    /// The file cannot be read.
    pub fn read(file: &mut impl Read) -> io::Result<Followed> {
        // the size of a frame has 13 bits, and a header after it 7 bytes
        const NEED: usize = (1 << 13) + 7;
        const PART: usize = 1 << 18;
        let mut found = HashSet::new();
        let mut data = Vec::new();
        let mut at = 0;
        let mut is_all = false;
        loop {
            if !is_all && data.len() - at < NEED {
                data.drain(..at);
                at = 0;
                is_all = file.by_ref().take(PART as u64).read_to_end(&mut data)? < PART;
            }
            let rest = &data[at..];
            if rest.is_empty() {
                return Ok(Followed(found));
            }
            let whole = adts_frame(rest).filter(|size| {
                rest.len() == *size && is_last(rest)
                    || rest.get(*size..).is_some_and(|after| adts_frame(after).is_some())
            });
            if let Some(size) = whole {
                found.insert(Followed::name(&rest[..size]));
            }
            at += whole.unwrap_or(1);
        }
    }

    pub fn has(&self, frame: &[u8]) -> bool {
        self.0.contains(&Followed::name(frame))
    }

    fn name(frame: &[u8]) -> u64 {
        let mut name = DefaultHasher::new();
        frame.hash(&mut name);
        name.finish()
    }
}

fn ac3_frame(data: &[u8]) -> Option<usize> {
    const KBPS: [usize; 19] = [
        32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320, 384, 448, 512, 576, 640,
    ];
    let header = data.get(..6)?;
    if header[..2] != [0x0b, 0x77] {
        return None;
    }
    let words = match header[5] >> 3 {
        0..=10 => {
            let kbps = *KBPS.get(usize::from(header[4] & 0x3f) >> 1)?;
            match header[4] >> 6 {
                0 => 2 * kbps,
                1 => 320 * kbps / 147 + usize::from(header[4] & 1),
                2 => 3 * kbps,
                _ => return None,
            }
        }
        11..=16 => (usize::from(header[2] & 7) << 8 | usize::from(header[3])) + 1,
        _ => return None,
    };
    // all but the two bytes it begins with are under the checksum at its end
    let frame = data.get(..words * 2)?;
    (frame[2..].iter().fold(0, |sum, byte| checksum(sum, *byte)) == 0).then_some(frame.len())
}

fn amr_frame(data: &[u8], wide: bool) -> Option<usize> {
    const NARROW: [usize; 9] = [13, 14, 16, 18, 20, 21, 27, 32, 6];
    const WIDE: [usize; 10] = [18, 24, 33, 37, 41, 47, 51, 59, 61, 6];
    let first = *data.first()?;
    if first & 0x83 != 0 {
        return None;
    }
    let kind = usize::from(first >> 3);
    let sizes: &[usize] = if wide { &WIDE } else { &NARROW };
    // 15: nothing to send
    if kind == 15 {
        return Some(1);
    }
    sizes.get(kind).copied()
}

/// The checksum of FLAC and AC-3 (CRC-16, 0x8005) as one byte goes on from `sum`; 0 after bytes that end in their own.
fn checksum(sum: u16, byte: u8) -> u16 {
    const TABLE: [u16; 256] = {
        let mut table = [0u16; 256];
        let mut at = 0;
        while at < 256 {
            let mut sum = (at as u16) << 8;
            let mut bit = 0;
            while bit < 8 {
                sum = if sum & 0x8000 == 0 { sum << 1 } else { sum << 1 ^ 0x8005 };
                bit += 1;
            }
            table[at] = sum;
            at += 1;
        }
        table
    };
    sum << 8 ^ TABLE[usize::from((sum >> 8) as u8 ^ byte)]
}

/// The length of the FLAC frame that a packet is, or begins with where tags follow: its checksum ends it.
fn flac_frame(data: &[u8]) -> usize {
    const TAGS: [&[u8]; 3] = [b"TAG", b"APETAGEX", b"ID3"];
    if data.len() < 8 || data[0] != 0xff || data[1] & 0xfe != 0xf8 {
        return 0;
    }
    let mut sum = 0u16;
    for (at, byte) in data.iter().enumerate() {
        if sum == 0 && at > 0 && TAGS.iter().any(|tag| data[at..].starts_with(tag)) {
            return at;
        }
        sum = checksum(sum, *byte);
    }
    if sum == 0 {
        data.len()
    } else {
        0
    }
}

/// Zeroes the padding of an Opus packet, whose length the packet says (RFC 6716, 3.2.5). Whether there was other than that.
fn opus_padding(data: &mut [u8]) -> Result<bool, Unreadable> {
    let kind = *data.first().ok_or(Unreadable)?;
    if kind & 3 != 3 || data.get(1).ok_or(Unreadable)? & 0x40 == 0 {
        return Ok(false);
    }
    let mut padding = 0;
    let mut at = 2;
    loop {
        let byte = *data.get(at).ok_or(Unreadable)?;
        at += 1;
        if byte != 0xff {
            padding += usize::from(byte);
            break;
        }
        padding += 254;
    }
    let from = data.len().checked_sub(padding).filter(|from| *from >= at);
    let padding = &mut data[from.ok_or(Unreadable)?..];
    let changed = padding.iter().any(|byte| *byte != 0);
    padding.fill(0);
    Ok(changed)
}

/// The private data that a container keeps for a stream of sound, held to what its codec's has; none where it is so already.
///
/// # Errors
///
/// Private data that is not what its codec's is, or has room for words.
pub fn private_data(id: Id, data: &[u8]) -> Result<Option<Vec<u8>>, Unreadable> {
    let kept = match id {
        Id::AAC => {
            // a layout of channels of its own (0) has room for words
            let long = data.len() >= 2 && (u16::from(data[0]) << 8 | u16::from(data[1])) >> 7 & 15 == 15;
            let channels = if long { data.get(4) } else { data.get(1) }.ok_or(Unreadable)?;
            if data.len() > 16 || channels >> 3 & 15 == 0 || data[0] >> 3 == 31 {
                return Err(Unreadable);
            }
            data.len()
        }
        Id::OPUS if data.starts_with(b"OpusHead") => match (data.get(18), data.get(9)) {
            (Some(0), _) => 19,
            (Some(_), Some(channels)) => 21 + usize::from(*channels),
            _ => return Err(Unreadable),
        },
        Id::ALAC if data.get(4..8) == Some(b"alac") => 36,
        // which decoders read
        Id::WMAV1 | Id::WMAV2 | Id::WMAPRO if data.len() <= 18 => data.len(),
        // samples of a block
        Id::ADPCM_IMA_WAV | Id::GSM_MS if data.len() == 2 => 2,
        Id::OPUS | Id::ALAC | Id::WMAV1 | Id::WMAV2 | Id::WMAPRO => return Err(Unreadable),
        // of the others a decoder needs none
        _ => 0,
    };
    let clean = data.get(..kept).ok_or(Unreadable)?;
    Ok((clean.len() != data.len()).then(|| clean.to_vec()))
}

/// How much of the end of a WAV is looked through for chunks after its sound.
const WAV_MOST: u64 = 64 * 1024 * 1024;
/// Chunks that have words, by which one that is broken off is known.
const WAV_WORDS: [&[u8; 4]; 9] = [
    b"LIST", b"id3 ", b"ID3 ", b"bext", b"iXML", b"axml", b"_PMX", b"cue ", b"DISP",
];

/// How a WAV says how long its sound is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WavSound {
    /// In its header, or it is no WAV.
    Said,
    /// It does not, as one that was written while it was recorded: so many bytes are sound.
    Found(u64),
    /// It does not, and where its sound ends cannot be told.
    Unknown,
}

/// Where the sound of a WAV ends. FFmpeg reads one that does not say so to the end of the file, chunks of words among it.
///
/// # Errors
///
/// The file cannot be read.
pub fn wav_sound(file: &mut (impl Read + Seek), len: u64) -> io::Result<WavSound> {
    let mut head = [0; 12];
    if file.read_exact(&mut head).is_err()
        || !matches!(&head[..4], b"RIFF" | b"RF64" | b"BW64")
        || &head[8..] != b"WAVE"
    {
        return Ok(WavSound::Said);
    }
    let mut at = 12u64;
    let mut long = None;
    let (from, size) = loop {
        let mut chunk = [0; 8];
        file.seek(SeekFrom::Start(at))?;
        if file.read_exact(&mut chunk).is_err() {
            return Ok(WavSound::Said);
        }
        let size = u32::from_le_bytes([chunk[4], chunk[5], chunk[6], chunk[7]]);
        match &chunk[..4] {
            b"ds64" => {
                let mut sizes = [0; 16];
                file.read_exact(&mut sizes)?;
                let [.., a, b, c, d, e, f, g, h] = sizes;
                long = Some(u64::from_le_bytes([a, b, c, d, e, f, g, h]));
            }
            b"data" => break (at + 8, long.filter(|_| size == u32::MAX).unwrap_or(u64::from(size))),
            _ => {}
        }
        at += 8 + u64::from(size) + u64::from(size & 1);
    };
    let there = len.saturating_sub(from);
    if there == 0 {
        return Ok(WavSound::Said);
    }
    // the size may be wrong, and count chunks as sound
    let said = (size != 0 && size != u64::from(u32::MAX) && size <= there).then_some(size);
    let before = there.saturating_sub(WAV_MOST);
    let mut last = Vec::new();
    file.seek(SeekFrom::Start(from + before))?;
    file.take(there - before).read_to_end(&mut last)?;
    let chunks = (0..last.len().saturating_sub(7)).find(|at| ends_in_chunks(&last[*at..]));
    let chunks = chunks.map(|at| before + at as u64);
    Ok(match (said, chunks) {
        (Some(size), Some(chunks)) if chunks < size => WavSound::Found(chunks),
        (Some(_), _) => WavSound::Said,
        (None, Some(chunks)) => WavSound::Found(chunks),
        (None, None) if before > 0 || has_words(&last) => WavSound::Unknown,
        (None, None) => WavSound::Found(there),
    })
}

/// Whether chunk after chunk ends where the file does, whatever their names are.
fn ends_in_chunks(mut rest: &[u8]) -> bool {
    while rest.len() > 1 {
        let Some((head, body)) = rest.split_at_checked(8) else {
            return false;
        };
        if !head[..4].iter().all(|byte| matches!(byte, b' '..=b'~')) {
            return false;
        }
        let size = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
        let Some(after) = body.get(size..) else { return false };
        rest = if size % 2 == 1 {
            after.get(1..).unwrap_or_default()
        } else {
            after
        };
    }
    true
}

/// Whether a chunk of words that is broken off, or a tag of another kind of file, is in it.
fn has_words(sound: &[u8]) -> bool {
    has_tag(sound)
        || sound
            .windows(4)
            .any(|four| WAV_WORDS.iter().any(|known| four == &known[..]))
}

/// How many bytes of a raw file of AMR are frames, by its end; none for another file. A frame begins with one byte that
/// says its size, as many a letter does, so the end of the frames cannot be told by them: what may be text there, or a tag,
/// is none, and a few frames with it that look so.
///
/// # Errors
///
/// The file cannot be read.
pub fn amr_sound(file: &mut (impl Read + Seek), len: u64) -> io::Result<Option<u64>> {
    const MOST: u64 = 1024 * 1024;
    const LEAST: usize = 8;
    let mut head = Vec::new();
    file.by_ref().take(9).read_to_end(&mut head)?;
    let from = if head.starts_with(b"#!AMR-WB\n") {
        9
    } else if head.starts_with(b"#!AMR\n") {
        6
    } else {
        return Ok(None);
    };
    let there = len.saturating_sub(from);
    let before = there.saturating_sub(MOST);
    let mut last = Vec::new();
    file.seek(SeekFrom::Start(from + before))?;
    file.take(there - before).read_to_end(&mut last)?;
    let mut end = (0..last.len()).find(|at| is_tag(&last[*at..])).unwrap_or(last.len());
    if last.len() >= 128 && last[last.len() - 128..].starts_with(b"TAG") {
        end = end.min(last.len() - 128);
    }
    let text = last[..end].iter().rev().take_while(|byte| is_text(**byte)).count();
    if text >= LEAST {
        end -= text;
    }
    Ok(Some(before + end as u64))
}

/// A byte that a text may have, in whatever letters.
fn is_text(byte: u8) -> bool {
    matches!(byte, 0 | b'\t' | b'\n' | b'\r' | b' '..)
}

/// Whether a tag begins here that tells itself: ID3v2 by its version and its flags, or APE.
fn is_tag(data: &[u8]) -> bool {
    data.starts_with(b"APETAGEX")
        || data.starts_with(b"ID3")
            && data.get(3).is_none_or(|version| (2..=4).contains(version))
            && data.get(4).is_none_or(|revision| *revision != 0xff)
            && data.get(5).is_none_or(|flags| flags & 0x0f == 0)
}

/// Whether a frame has a tag in it: it was cut off, and its length counts what came after it. `TAG` is three bytes, which sound
/// may have too, so its words are looked at.
fn holds_tag(frame: &[u8]) -> bool {
    (0..frame.len()).any(|at| {
        let rest = &frame[at..];
        // the last two bytes of 128 are numbers
        is_tag(rest) || rest.starts_with(b"TAG") && rest[3..].iter().take(122).all(|byte| is_text(*byte))
    })
}

/// Whether tags of MP3 files end it, or one that is in none.
fn has_tag(sound: &[u8]) -> bool {
    let last = |size: usize| sound.len().checked_sub(size).map_or(&[][..], |from| &sound[from..]);
    last(128).starts_with(b"TAG")
        || last(160).windows(8).any(|part| part == b"APETAGEX")
        || last(10).starts_with(b"3DI")
}

#[cfg(test)]
#[path = "sound_tests.rs"]
mod tests;
