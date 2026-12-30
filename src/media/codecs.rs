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

//! What a browser is asked whether it plays a stream: the codec's name with its profile and level (RFC 6381, and the
//! bindings of each codec to its container), read from the private data that the container keeps. A browser that is
//! asked for `video/mp4; codecs="hvc1.2.4.L153.B0"` answers for that very file and not for the codec in general.

use ff::{codec, format, Rational};
use ffmpeg_next as ff;

/// How a picture is coded, for the codecs whose private data does not say it.
#[derive(Clone, Copy, Debug)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rate: Rational,
    pub pixel: format::Pixel,
}

/// The codec string of a stream; none where browsers have no name for it, or its private data is not what it is to be.
pub fn codec_string(id: codec::Id, private: &[u8], picture: Option<Picture>) -> Option<String> {
    Some(match id {
        codec::Id::H264 => {
            let [profile, compatible, level] = h264(private)?;
            format!("avc1.{profile:02x}{compatible:02x}{level:02x}")
        }
        codec::Id::HEVC => hevc(private)?,
        codec::Id::AV1 => av1(private)?,
        codec::Id::VP9 => vp9(picture?)?,
        codec::Id::VP8 => "vp8".to_string(),
        codec::Id::AAC => format!("mp4a.40.{}", aac(private)),
        codec::Id::MP3 => "mp3".to_string(),
        codec::Id::OPUS => "opus".to_string(),
        codec::Id::VORBIS => "vorbis".to_string(),
        codec::Id::FLAC => "flac".to_string(),
        codec::Id::AC3 => "ac-3".to_string(),
        codec::Id::EAC3 => "ec-3".to_string(),
        _ => return None,
    })
}

/// Profile, compatibility and level: of `avcC`, or of the sequence parameters between start codes.
fn h264(private: &[u8]) -> Option<[u8; 3]> {
    if private.first() == Some(&1) {
        return private.get(1..4)?.try_into().ok();
    }
    let at = private
        .windows(4)
        .position(|part| part[..3] == [0, 0, 1] && part[3] & 0x1f == 7)?;
    private.get(at + 4..at + 7)?.try_into().ok()
}

/// From `hvcC` (ISO/IEC 14496-15, annex E): profile, the flags of what it is compatible with, tier and level, constraints.
fn hevc(private: &[u8]) -> Option<String> {
    let head = private.get(..13).filter(|head| head[0] == 1)?;
    let space = ["", "A", "B", "C"][usize::from(head[1] >> 6)];
    let compatible = u32::from_be_bytes(head[2..6].try_into().ok()?).reverse_bits();
    let tier = if head[1] & 0x20 == 0 { 'L' } else { 'H' };
    let mut text = format!("hvc1.{space}{}.{compatible:X}.{tier}{}", head[1] & 0x1f, head[12]);
    let constraints = &head[6..12];
    let said = constraints
        .iter()
        .rposition(|byte| *byte != 0)
        .map_or(0, |last| last + 1);
    for byte in &constraints[..said] {
        text.push_str(&format!(".{byte:X}"));
    }
    Some(text)
}

/// From `av1C`: profile, level and tier, bits.
fn av1(private: &[u8]) -> Option<String> {
    let head = private.get(..3).filter(|head| head[0] == 0x81)?;
    let tier = if head[2] & 0x80 == 0 { 'M' } else { 'H' };
    let bits = match (head[2] & 0x40 != 0, head[2] & 0x20 != 0) {
        (false, _) => 8,
        (true, false) => 10,
        (true, true) => 12,
    };
    Some(format!("av01.{}.{:02}{tier}.{bits:02}", head[1] >> 5, head[1] & 0x1f))
}

/// The levels of VP9: ten times the level, the most samples of light a second and in a picture.
const VP9_LEVELS: &[(u8, u64, u64)] = &[
    (10, 829_440, 36_864),
    (11, 2_764_800, 73_728),
    (20, 4_608_000, 122_880),
    (21, 9_216_000, 245_760),
    (30, 20_736_000, 552_960),
    (31, 36_864_000, 983_040),
    (40, 83_558_400, 2_228_224),
    (41, 160_432_128, 2_228_224),
    (50, 311_951_360, 8_912_896),
    (51, 588_251_136, 8_912_896),
    (52, 1_176_502_272, 8_912_896),
    (60, 1_176_502_272, 35_651_584),
    (61, 2_353_004_544, 35_651_584),
];

/// Its containers say no level (Matroska) or one that FFmpeg does not hand on: that which the picture needs.
fn vp9(picture: Picture) -> Option<String> {
    let descriptor = picture.pixel.descriptor()?;
    let name = descriptor.name();
    let bits = if name.contains("12") {
        12
    } else if name.contains("10") {
        10
    } else {
        8
    };
    let is_420 = (descriptor.log2_chroma_w(), descriptor.log2_chroma_h()) == (1, 1);
    let profile = u8::from(!is_420) + if bits > 8 { 2 } else { 0 };
    let size = u64::from(picture.width) * u64::from(picture.height);
    let (frames, seconds) = (picture.rate.numerator().max(0), picture.rate.denominator().max(1));
    let rate = size * u64::try_from(frames).ok()? / u64::try_from(seconds).ok()?;
    let level = VP9_LEVELS
        .iter()
        .find(|(_, most_rate, most_size)| rate <= *most_rate && size <= *most_size)
        .map_or(62, |(level, _, _)| *level);
    Some(format!("vp09.{profile:02}.{level}.{bits:02}"))
}

/// The kind of AAC of an AudioSpecificConfig; plain AAC where there is none.
fn aac(private: &[u8]) -> u8 {
    let Some([first, second]) = private.get(..2) else {
        return 2;
    };
    match first >> 3 {
        0 => 2,
        31 => 32 + ((first & 7) << 3 | second >> 5),
        kind => kind,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stream_is_named_as_browsers_name_it() {
        let named = |id, private: &[u8]| codec_string(id, private, None);
        assert_eq!(
            named(codec::Id::H264, &[1, 0x64, 0, 0x28, 0xff]).as_deref(),
            Some("avc1.640028")
        );
        let between_codes = [0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1e, 0xd9];
        assert_eq!(named(codec::Id::H264, &between_codes).as_deref(), Some("avc1.42c01e"));
        assert_eq!(named(codec::Id::H264, &[]), None);
        let main10 = [1, 0x02, 0x20, 0, 0, 0, 0x90, 0, 0, 0, 0, 0, 153, 0xf0];
        assert_eq!(named(codec::Id::HEVC, &main10).as_deref(), Some("hvc1.2.4.L153.90"));
        assert_eq!(named(codec::Id::HEVC, &main10[..10]), None);
        assert_eq!(
            named(codec::Id::AV1, &[0x81, 0x08, 0x4c, 0]).as_deref(),
            Some("av01.0.08M.10")
        );
        assert_eq!(named(codec::Id::AAC, &[0x11, 0x90]).as_deref(), Some("mp4a.40.2"));
        assert_eq!(named(codec::Id::AAC, &[]).as_deref(), Some("mp4a.40.2"));
        assert_eq!(named(codec::Id::MPEG4, &[1, 2, 3]), None);
        let picture = |width, height, rate, pixel| Picture {
            width,
            height,
            rate: Rational::new(rate, 1),
            pixel,
        };
        let vp9 = |picture| codec_string(codec::Id::VP9, &[], Some(picture)).unwrap();
        assert_eq!(vp9(picture(1920, 1080, 30, format::Pixel::YUV420P)), "vp09.00.40.08");
        assert_eq!(
            vp9(picture(3840, 2160, 60, format::Pixel::YUV420P10LE)),
            "vp09.02.51.10"
        );
    }
}
