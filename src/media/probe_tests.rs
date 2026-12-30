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

/// The count is in the first frame behind the tags; the same words in a tag are none.
#[test]
fn an_mp3_says_its_count_in_its_first_frame() {
    let tag = |text: &[u8]| {
        [
            b"ID3\x03\0\0\0\0\x01",
            &[u8::try_from(text.len() - 128).unwrap()][..],
            text,
        ]
        .concat()
    };
    let frame = |name: &[u8]| [&[0xff, 0xfb, 0x90, 0x64][..], &[0; 32], name, &[0; 60]].concat();
    let long = [&b"Info"[..], &[0; 150]].concat();
    let has = |bytes: Vec<u8>| has_count(std::io::Cursor::new(bytes));
    assert!(has(frame(b"Xing")));
    assert!(has([tag(&long), frame(b"Info")].concat()));
    assert!(!has([tag(&long), frame(&[0; 4])].concat()));
    assert!(!has(Vec::new()));
}

/// The container's tags win over its sound's; the stream's own language and handler are none; the list keeps its most.
#[test]
fn a_streams_tags_come_after_the_containers() {
    let mut own = tags([("TITLE", "The file's")].into_iter());
    let sound = [
        ("title", "The stream's"),
        ("Artist", "Ann"),
        ("language", "eng"),
        ("handler_name", "SoundHandler"),
    ];
    add_tags(&mut own, sound.into_iter());
    let all: Vec<(&str, &str)> = own.iter().map(|(key, value)| (key.as_str(), value.as_str())).collect();
    assert_eq!(all, [("artist", "Ann"), ("title", "The file's")]);
    let many: Vec<(String, String)> = (0..2 * MAX_TAGS).map(|n| (format!("k{n}"), "v".to_string())).collect();
    add_tags(&mut own, many.iter().map(|(key, value)| (key.as_str(), value.as_str())));
    assert_eq!(own.len(), MAX_TAGS);
}
