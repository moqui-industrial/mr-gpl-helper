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

use std::io::Cursor;

use super::*;

/// Frames of 26 ms and 417 bytes each, 128 kbit/s in stereo.
fn sound(count: usize) -> Vec<u8> {
    [&[0xff, 0xfb, 0x90, 0x64][..], &[0; 413]].concat().repeat(count)
}

/// A first frame that says how many bytes the sound has.
fn head(bytes: usize) -> Vec<u8> {
    let mut frame = sound(1);
    frame[36..40].copy_from_slice(b"Info");
    frame[43] = 3;
    frame[44..48].copy_from_slice(&100_u32.to_be_bytes());
    frame[48..52].copy_from_slice(&u32::try_from(bytes).unwrap().to_be_bytes());
    frame
}

fn tagged(text: &[u8]) -> Vec<u8> {
    [
        b"ID3\x03\0\0\0\0\x01",
        &[u8::try_from(text.len() - 128).unwrap()][..],
        text,
    ]
    .concat()
}

fn of(parts: &[Vec<u8>]) -> Length {
    length(Cursor::new(parts.concat()))
}

#[test]
fn a_count_is_believed_when_it_is_of_all_that_the_file_has() {
    let whole = [head(101 * 417), sound(100)].concat();
    let ape = {
        let mut foot = b"APETAGEX\xd0\x07\0\0".to_vec();
        foot.extend(20_032_u32.to_le_bytes());
        foot.extend([0; 16]);
        [vec![1; 20_000], foot].concat()
    };
    let old = [&b"TAG"[..], &[0; 125]].concat();
    let text = tagged(&[&b"Info"[..], &[0; 150]].concat());
    assert_eq!(of(std::slice::from_ref(&whole)), Length::Said);
    assert_eq!(of(&[text.clone(), whole.clone(), ape, old]), Length::Said);
    // two files put together, and one whose tag alone has the word
    assert_eq!(of(&[whole.clone(), text.clone(), whole]), Length::Counted(5224));
    assert_eq!(of(&[text, sound(100)]), Length::Counted(2612));
}

#[test]
fn frames_are_counted_over_what_is_none_and_no_longer_than_a_moment() {
    assert_eq!(of(&[sound(50), vec![0; 300_000], sound(50)]), Length::Counted(2612));
    assert_eq!(of(&[vec![0; 1000]]), Length::Unknown);
    // ADTS: 1024 values at 44,100 a second
    let adts = [&[0xff, 0xf1, 0x50, 0x80, 0x0c, 0x9f, 0xfc][..], &[0; 93]].concat();
    assert_eq!(of(&[adts.repeat(100)]), Length::Counted(2321));
    assert_eq!(counted(&mut io::repeat(0), Duration::from_millis(20)).unwrap(), None);
}
