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
//! - **A codec whose frames tell their own length** (MP3, AAC with ADTS headers, FLAC by its checksum, AC-3, AMR) is held to
//!   it: what is no whole frame is left out.
//! - **One whose frames do not** (Opus, Vorbis, ALAC, AAC in MP4, WMA, PCM) is in containers alone that say where each packet
//!   ends. The packet is taken as the container has it; padding that Opus marks as such is zeroed. A WAV that does not say how
//!   long its sound is ends where the chunks after it begin ([`wav_sound`]).
//! - **A codec not listed is not copied** ([`Sound::of`]).
//!
//! The finished copy is read by the same functions, which find nothing to take out of it.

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
        if kept == 0 {
            return Err(Unreadable);
        }
        Ok((kept, false))
    }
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
    Some(words * 2)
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

/// The length of the FLAC frame that a packet is, or begins with where tags follow: its checksum ends it.
fn flac_frame(data: &[u8]) -> usize {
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
    const TAGS: [&[u8]; 3] = [b"TAG", b"APETAGEX", b"ID3"];
    if data.len() < 8 || data[0] != 0xff || data[1] & 0xfe != 0xf8 {
        return 0;
    }
    let mut sum = 0u16;
    for (at, byte) in data.iter().enumerate() {
        if sum == 0 && at > 0 && TAGS.iter().any(|tag| data[at..].starts_with(tag)) {
            return at;
        }
        sum = sum << 8 ^ TABLE[usize::from((sum >> 8) as u8 ^ byte)];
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

/// The most of a WAV without a length that is looked through for the end of its sound.
const WAV_MOST: u64 = 64 * 1024 * 1024;
/// Chunks that have words, and may come after the sound.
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
    if size != 0 && size != u64::from(u32::MAX) && size <= there || there == 0 {
        return Ok(WavSound::Said);
    }
    if there > WAV_MOST {
        return Ok(WavSound::Unknown);
    }
    let mut sound = Vec::new();
    file.seek(SeekFrom::Start(from))?;
    file.take(there).read_to_end(&mut sound)?;
    Ok(match words_after(&sound) {
        Some(end) if ends_in_chunks(&sound[end..]) => WavSound::Found(end as u64),
        Some(_) => WavSound::Unknown,
        None if has_tag(&sound) => WavSound::Unknown,
        None => WavSound::Found(there),
    })
}

/// Where the first chunk that may have words is.
fn words_after(sound: &[u8]) -> Option<usize> {
    let is_words = |four: &[u8]| WAV_WORDS.iter().any(|known| four == &known[..]);
    let starts = || (0..sound.len().saturating_sub(7)).filter(|at| is_words(&sound[*at..at + 4]));
    // of sound that looks like one, the one that is
    starts()
        .find(|at| ends_in_chunks(&sound[*at..]))
        .or_else(|| starts().next())
}

/// Whether chunk after chunk ends where the file does.
fn ends_in_chunks(mut rest: &[u8]) -> bool {
    while rest.len() > 1 {
        let Some(size) = rest.get(4..8) else { return false };
        let size = u32::from_le_bytes([size[0], size[1], size[2], size[3]]) as usize;
        let Some(after) = rest.get(size.saturating_add(8)..) else {
            return false;
        };
        rest = if size % 2 == 1 {
            after.get(1..).unwrap_or_default()
        } else {
            after
        };
    }
    true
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
