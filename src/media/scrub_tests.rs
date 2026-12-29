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

use super::*;

/// A unit after its length in four bytes.
fn unit(body: &[u8]) -> Vec<u8> {
    [&u32::try_from(body.len()).unwrap().to_be_bytes()[..], body].concat()
}

fn has(data: &[u8], words: &[u8]) -> bool {
    data.windows(words.len()).any(|part| part == words)
}

const AVCC: &[u8] = &[
    1, 0x64, 0, 0x28, 0xff, 0xe1, 0, 2, 0x67, 9, 1, 0, 2, 0x68, 8, 0xfd, 0xf8, 0xf8, 0,
];

/// The words a camera or an encoder wrote are gone; timing, captions and the picture are as they were, and so is the size.
#[test]
fn an_h264_packet_keeps_what_a_decoder_needs() {
    let said = b"MDPM+48.8577";
    let mut message = vec![6, 1, 2, 0x11, 0x22];
    // the user's own, with zeros and the byte that keeps them from being a start code
    message.extend([5, 16 + 14]);
    message.extend([7; 16]);
    message.extend(said);
    message.extend([0, 0, 3, 1]);
    // 14 counted: 12 of words, two zeros; the 1 is the next message's kind
    message.extend([2, 0x33, 0x44]);
    let captions = [&[4u8, 8, 0xb5, 0, 0x31][..], b"GA94", &[9]].concat();
    message.extend(captions.clone());
    message.push(0x80);
    let picture = [0x65, 5, 6, 7, 0, 0, 3, 1];
    let packet = [unit(&message), unit(&picture)].concat();
    let coded = Coded::of(Id::H264, AVCC).unwrap();
    let mut clean = packet.clone();
    assert_eq!(coded.packet(&mut clean), Ok(true));
    assert_eq!(clean.len(), packet.len());
    assert!(!has(&clean, b"MDPM") && !has(&clean, b"8577") && !has(&clean, &[7, 7]));
    assert!(has(&clean, &[1, 2, 0x11, 0x22, 5, 30]) && has(&clean, &[1, 2, 0x33, 0x44]));
    assert!(has(&clean, &captions) && clean.ends_with(&unit(&picture)));
    assert_eq!(coded.packet(&mut clean), Ok(false), "nothing is left to take out");

    // the same after start codes, as a camcorder's file has it
    let mut stream = [&[0, 0, 0, 1][..], &message, &[0, 0, 1], &picture].concat();
    let coded = Coded::of(Id::H264, &[]).unwrap();
    assert_eq!(coded.packet(&mut stream), Ok(true));
    assert!(!has(&stream, b"MDPM") && stream.ends_with(&picture));
    // a length past the packet
    assert_eq!(
        Coded::of(Id::H264, AVCC).unwrap().packet(&mut [0, 0, 1, 0, 6]),
        Err(Unreadable)
    );
}

/// The parameters of a stream stay as they are, and what no decoder needs is a filler of the standard's.
#[test]
fn a_stream_has_its_parameters_and_its_pictures() {
    assert_eq!(private_data(Id::H264, AVCC), Ok(None));
    let picture = [0x65, 5, 6, 7];
    let mut packet = [unit(&[0x10, 1, 2, 3]), unit(&picture)].concat();
    let coded = Coded::of(Id::H264, AVCC).unwrap();
    assert_eq!(coded.packet(&mut packet), Ok(true));
    assert_eq!(packet, [unit(&[12, 0xff, 0xff, 0x80]), unit(&picture)].concat());
    assert_eq!(coded.packet(&mut packet), Ok(false));
}

/// Units that only some streams have stay in those.
#[test]
fn a_unit_that_the_stream_needs_stays() {
    let parts = [unit(&[0x62, 1, 2]), unit(&[0x63, 3, 4]), unit(&[0x64, 5, 6])].concat();
    let mut packet = parts.clone();
    assert_eq!(Coded::of(Id::H264, AVCC).unwrap().packet(&mut packet), Ok(false));
    assert_eq!(packet, parts);

    let mut private = vec![1; 21];
    private.extend([3, 0]);
    let coded = Coded::of(Id::HEVC, &private).unwrap();
    let mapping = unit(&[62 << 1, 1, 7, 8]);
    let mut packet = [unit(&[1 << 1, 1, 9]), mapping.clone()].concat();
    let dolby = coded.with_dolby(&[1, 0, 16, 9, 1, 0]);
    assert_eq!(dolby.packet(&mut packet), Ok(false));
    assert!(packet.ends_with(&mapping));
    assert_eq!(coded.packet(&mut packet), Ok(true), "no stream of Dolby Vision");
    // a leading picture by itself
    assert_eq!(coded.packet(&mut unit(&[9 << 1, 1, 9])), Ok(false));
}

/// An encoder's words in the private data of an HEVC stream, beside its parameter sets.
#[test]
fn hevc_private_data_loses_its_words() {
    let set = [0x42, 1, 1, 2, 3];
    let words = [&[0x4e, 1, 5, 20][..], &[9; 16], b"x265", &[0x80]].concat();
    let mut private = vec![1; 21];
    private.extend([3, 2]);
    for (kind, body) in [(33u8, &set[..]), (39, &words[..])] {
        private.extend([kind, 0, 1, 0, u8::try_from(body.len()).unwrap()]);
        private.extend(body);
    }
    let clean = private_data(Id::HEVC, &private).unwrap().unwrap();
    assert!(!has(&clean, b"x265") && has(&clean, &set) && clean.len() == private.len());
    assert_eq!(private_data(Id::HEVC, &clean), Ok(None));
}

#[test]
fn av1_metadata_becomes_padding_but_for_hdr() {
    let light = [0x2a, 5, 1, 1, 2, 3, 0x80];
    let own = [&[0x2a, 9, 4, 0xb5, 9, 9][..], b"here", &[0x80]].concat();
    let picture = [0x32, 3, 1, 2, 3];
    let mut packet = [&light[..], &own, &picture].concat();
    assert_eq!(Coded::Av1.packet(&mut packet), Ok(true));
    assert!(packet.starts_with(&light) && packet.ends_with(&picture) && !has(&packet, b"here"));
    assert_eq!(packet[light.len()], 0x7a, "padding");
    assert_eq!(Coded::Av1.packet(&mut packet), Ok(false));
}

#[test]
fn a_jpeg_of_a_film_keeps_what_it_is_decoded_by() {
    let jpeg = [
        &[0xff, 0xd8, 0xff, 0xe1, 0, 12][..],
        b"Exif\0\0here",
        &[0xff, 0xdb, 0, 4, 1, 2, 0xff, 0xda, 0, 3, 1, 5, 0xff, 0, 6, 0xff, 0xd9],
        b"after",
    ]
    .concat();
    let mut clean = jpeg.clone();
    assert_eq!(Coded::Jpeg.packet(&mut clean), Ok(true));
    assert!(!has(&clean, b"Exif") && !has(&clean, b"after") && has(&clean, &jpeg[16..33]));
    assert_eq!(Coded::Jpeg.packet(&mut clean), Ok(false));
}

#[test]
fn the_headers_of_sound_lose_their_tags() {
    let headers = [
        &[2, 9, 17][..],
        b"\x01vorbis..",
        b"\x03vorbis+48.8+2.29",
        b"\x05vorbis-codes",
    ]
    .concat();
    let clean = private_data(Id::VORBIS, &headers).unwrap().unwrap();
    assert!(!has(&clean, b"48.8") && has(&clean, b"\x01vorbis..") && clean.ends_with(b"\x05vorbis-codes"));
    assert_eq!(private_data(Id::VORBIS, &clean), Ok(None));
    let flac = [&b"fLaC\0\0\0\x22"[..], &[7; 34], b"\x84\0\0\x04here"].concat();
    assert_eq!(private_data(Id::FLAC, &flac), Ok(Some(vec![7; 34])));
    // a codec whose pictures nobody has looked into
    assert_eq!(Coded::of(Id::DVVIDEO, &[]), None);
}
