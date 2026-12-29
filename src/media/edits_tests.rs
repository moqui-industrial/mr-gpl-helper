use std::io::Cursor;

use super::*;

fn part(kind: &[u8; 4], body: &[u8]) -> Vec<u8> {
    let size = u32::try_from(body.len() + 8).unwrap();
    [&size.to_be_bytes()[..], kind, body].concat()
}

fn numbers(all: &[u32]) -> Vec<u8> {
    all.iter().flat_map(|number| number.to_be_bytes()).collect()
}

/// A film of a track in units of 90000 a second, and an edit list in those of 1000.
fn film(edits: &[[u32; 2]]) -> Vec<Shown> {
    let mut list = vec![0, u32::try_from(edits.len()).unwrap()];
    for [duration, from] in edits {
        list.extend([*duration, *from, 0x0001_0000]);
    }
    let track = [
        part(b"tkhd", &numbers(&[0, 0, 0, 7])),
        part(b"edts", &part(b"elst", &numbers(&list))),
        part(b"mdia", &part(b"mdhd", &numbers(&[0, 0, 0, 90_000]))),
    ]
    .concat();
    let moov = [part(b"mvhd", &numbers(&[0, 0, 0, 1000])), part(b"trak", &track)].concat();
    let file = [part(b"ftyp", b"isom"), part(b"mdat", &[1; 30]), part(b"moov", &moov)].concat();
    let len = file.len() as u64;
    shown(&mut Cursor::new(file), len).unwrap()
}

#[test]
fn an_edit_list_says_what_is_shown() {
    let one = |pieces, start, end| {
        vec![Shown {
            track: 7,
            pieces,
            start,
            end,
            scale: 1000,
        }]
    };
    // three seconds from the second one on, half a second late
    assert_eq!(film(&[[500, u32::MAX], [3000, 90_000]]), one(1, 500, Some(3500)));
    // one that goes on where the last ended is the same piece
    assert_eq!(film(&[[1000, 0], [1000, 90_000]]), one(1, 0, Some(2000)));
    assert_eq!(film(&[[1000, 0], [1000, 270_000]]), one(2, 0, Some(2000)));
    assert_eq!(film(&[[0, 3000]]), one(1, 0, None));
    assert!(shown(&mut Cursor::new(b"RIFF....WAVE".to_vec()), 12)
        .unwrap()
        .is_empty());
}

#[test]
fn a_compressed_index_is_not_read() {
    let file = part(b"moov", &part(b"cmov", &[0; 8]));
    let len = file.len() as u64;
    let err = shown(&mut Cursor::new(file), len).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::Unsupported);
}
