use std::io::Cursor;

use super::*;

/// 128 kbit/s at 44.1 kHz, 417 bytes.
fn mp3() -> Vec<u8> {
    let mut frame = vec![0x55; 417];
    frame[..4].copy_from_slice(&[0xff, 0xfb, 0x90, 0x00]);
    frame
}

/// Frames as long as their headers say, one or several to a packet.
#[test]
fn frames_are_as_long_as_they_say() {
    assert_eq!(mpeg_frame(&mp3()), Some(417));
    // MPEG 2 at 22.05 kHz, 64 kbit/s; layer 2 at 48 kHz, 192 kbit/s
    assert_eq!(mpeg_frame(&[0xff, 0xf3, 0x80, 0]), Some(208));
    assert_eq!(mpeg_frame(&[0xff, 0xfd, 0xa4, 0]), Some(576));
    assert_eq!(adts_frame(&[0xff, 0xf1, 0x50, 0x80, 0x02, 0x1f, 0xfc]), Some(16));
    // 384 kbit/s at 48 kHz; E-AC-3 of 768 bytes; each with the checksum at its end
    let summed = |head: [u8; 6], size: usize| {
        let mut frame = vec![5; size - 2];
        frame[..6].copy_from_slice(&head);
        let sum = frame[2..].iter().fold(0, |sum, byte| checksum(sum, *byte));
        [frame, sum.to_be_bytes().to_vec()].concat()
    };
    let ac3 = summed([0x0b, 0x77, 0, 0, 0x1c, 0x40], 1536);
    assert_eq!(ac3_frame(&ac3), Some(1536));
    let eac3 = summed([0x0b, 0x77, 0x01, 0x7f, 0x3f, 0x86], 768);
    assert_eq!(ac3_frame(&eac3), Some(768));
    assert_eq!(amr_frame(&[0x3c], false), Some(32));
    let mut two = [mp3(), mp3()].concat();
    assert_eq!(Sound::Mpeg.packet(&mut two), Ok((834, false)));
    assert_eq!(Sound::Mpeg.packet(&mut b"no sound".to_vec()), Err(Unreadable));
}

#[test]
fn padding_of_opus_is_zeros() {
    let mut packet = vec![0x7b, 0x41, 3, 9, 9, 9, 1, 0, 1];
    assert_eq!(Sound::Opus.packet(&mut packet), Ok((9, true)));
    assert_eq!(packet, [0x7b, 0x41, 3, 9, 9, 9, 0, 0, 0]);
    assert_eq!(Sound::Opus.packet(&mut packet), Ok((9, false)));
}

#[test]
fn a_wav_says_how_long_its_sound_is_or_goes_to_the_end() {
    let sound = [7u8; 40];
    let wav = |size: u32, after: &[u8]| {
        let head = [&b"RIFF\0\0\0\0WAVEfmt \x02\0\0\0\x01\0data"[..], &size.to_le_bytes()].concat();
        let file = [&head[..], &sound, after].concat();
        let len = file.len() as u64;
        wav_sound(&mut Cursor::new(file), len).unwrap()
    };
    assert_eq!(wav(40, b"LIST\x04\0\0\0abcd"), WavSound::Said);
    assert_eq!(wav(u32::MAX, b""), WavSound::Found(40));
    assert_eq!(
        wav(u32::MAX, b"LIST\x04\0\0\0abcdid3 \x02\0\0\0ab"),
        WavSound::Found(40)
    );
    // chunks of any name end the sound, where its size counts them too
    assert_eq!(wav(52, b"guan\x04\0\0\0abcd"), WavSound::Found(40));
}

#[test]
fn amr_ends_with_its_last_frame() {
    let frames = [&[0x3c][..], &[0x91, 2].repeat(16)[1..]].concat().repeat(3);
    let file = [b"#!AMR\n", &frames[..]].concat();
    let len = file.len() as u64;
    assert_eq!(amr_sound(&mut Cursor::new(file), len).unwrap(), Some(96));
    assert_eq!(amr_sound(&mut Cursor::new(b"RIFF....WAVE"), 12).unwrap(), None);
}

#[test]
fn a_frame_of_aac_is_followed_by_another_or_the_end() {
    let frame = |fill: u8| [&[0xff, 0xf1, 0x50, 0x80, 0x02, 0x1f, 0xfc][..], &[fill; 9]].concat();
    let followed = Followed::read(&mut Cursor::new([frame(1), frame(2)].concat())).unwrap();
    assert!(followed.has(&frame(1)) && followed.has(&frame(2)) && !followed.has(&frame(3)));
}
