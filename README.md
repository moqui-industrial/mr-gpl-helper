# mr-gpl-helper

Helper programs for [mr-moqui](https://github.com/moqui/mr-moqui) that carry GPL and similarly licensed dependencies,
kept out of mr-moqui's own binaries. mr-moqui is CC0 and never links GPL code; where a feature needs a GPL library
(a radio's client API, for one), the code that links it lives here, in one binary with a subcommand per helper, and
mr-moqui runs it as a separate process. The executable is `moqui-gpl-helper`, named as mr-moqui's `moqui-ml-helper`
is; the repository and the crate are `mr-gpl-helper`.

Helpers:

- [`meshtastic`](#meshtastic): a radio running Meshtastic, over USB serial or TCP, for Chat's Mesh.
- [`media`](#media): FFmpeg, for probing, thumbnails and transcoding (feature `media`).

Each first closes its own memory: no core file, and on Linux the process is not dumpable, so the system hands no core to
a crash program (`core_pattern` with a `|`) and no other process of its user reads its memory.

## The GPL boundary

- This repository is **GPL-3.0** ([LICENSE](LICENSE)); so is every binary built from it.
- mr-moqui **starts the helper as a program** and talks to it over standard input and output in JSON lines; it never
  links it. The helper's standard error is its log.
- The protocol is mr-moqui's (CC0): the types come from mr-moqui's `moqui-mesh` crate (`helper::proto`, feature
  `helper-proto`), which this program links, so both sides share one definition. A CC0 crate may be linked into GPL
  code; nothing flows the other way. See mr-moqui's `docs/interfaces/Mesh-Helper.md`.
- `deny.toml` lists the licences allowed here, all GPL-3.0-compatible: `cargo deny check licenses`.

## Install

mr-moqui's packages carry it beside `moqui`, as a separate program with its source offer; mr-moqui's source release
carries this repository and the tarballs its FFmpeg is built from. Three ways to have it:

- **In a package.** `./moq archive` and the desktop app build it and put `moqui-gpl-helper` beside `moqui` (unless
  `--no-gpl-helper`), with `moqui-gpl-helper-SOURCE-OFFER.txt`.
- **With mr-moqui's build.** `./moq build` in a mr-moqui checkout keeps this repository at `helpers/mr-gpl-helper`
  (ignored by mr-moqui's git, kept in lockstep by `./moq git pull`), builds it whenever the build includes the mesh,
  and puts `moqui-gpl-helper` beside the `moqui` binary, where the server looks first. `./moq build --no-gpl-helper`
  leaves it out.
- **On its own:** `cargo install --git https://github.com/moqui/mr-gpl-helper`, then the server finds it on the
  `PATH`, or where the conf setting `chat/mesh@helper-command` names it.

## Build and test

```sh
cargo build --release
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --check
cargo deny check licenses
```

The media helper is a cargo feature, off by default, so the build above needs no FFmpeg. It links the static FFmpeg
`scripts/build-ffmpeg.sh [--h264] <prefix>` builds from pinned and checksummed tarballs, starting from
`--disable-everything` with an explicit enable list (the script's header says what it needs and does):

```sh
scripts/build-ffmpeg.sh target/gpl-helper/ffmpeg-8.0.4
export PKG_CONFIG_PATH=$PWD/target/gpl-helper/ffmpeg-8.0.4/lib/pkgconfig   # and FFMPEG_DIR unset
cargo build --release --features media
cargo test --features media
cargo clippy --all-targets --features media -- -D warnings
```

ffmpeg-sys-next copies the static libraries into its own build: after rebuilding the prefix in place, run
`cargo clean -p ffmpeg-sys-next`. Building needs pkg-config and libclang (bindgen reads FFmpeg's headers).

The toolchain is pinned in `rust-toolchain.toml`, matching mr-moqui's. `moqui-mesh` (the helper protocol's types,
CC0) and `moqui-media` (the media helper's) are git dependencies pinned to a mr-moqui revision, so this repository
builds on its own; built from a mr-moqui checkout, moq patches them to that checkout's `crates/` so both sides speak
the same protocol. Move the pin
forward when the protocol changes: edit the `rev` in `Cargo.toml`, then `cargo update -p moqui-mesh`.

## meshtastic

```sh
moqui-gpl-helper meshtastic --serial /dev/ttyACM0
moqui-gpl-helper meshtastic --tcp 192.168.1.40          # port 4403 by default
moqui-gpl-helper meshtastic --tcp radio.local:4403 --ack-timeout 90 -v
```

- `--serial <path>`: the radio's USB serial port, at 115,200 baud. `--tcp <host[:port]>`: its Wi-Fi or Ethernet API
  port. One of the two.
- `--ack-timeout <secs>`: how long a direct message waits for its acknowledgement (default 120).
- `-v`, `--verbose`: debug lines in the log too.
- Exit status: 0 when its standard input closed or mr-moqui said `shutdown`, 1 for bad arguments, 2 when mr-moqui's
  hello named no protocol version it speaks, 3 when its standard output closed.

It connects, asks the radio for its configuration and node list, and then translates between the radio's client API
and mr-moqui's helper protocol: the radio's identity (node number as `!xxxxxxxx`, names, public key), its nodes as
contacts, its channels (index, name and role, never a key), text messages each way (direct, with PKC when the
recipient's key is known, and on a channel; one that names a public key is sent to that key, or refused when the
radio holds another or none for the node), delivery outcomes from the mesh's acknowledgements, positions, device
metrics, and the radio's name and fixed position. A lost link is reported and reconnected with backoff. It exits
when its standard input closes. The facts it rests on, and what is still to be checked on a radio, are in
[docs/meshtastic-facts.md](docs/meshtastic-facts.md).

- **TCP takes the radio from others.** A radio serves one TCP client at a time, and a new one closes the last: the
  stock app connecting over Wi-Fi takes the radio from the helper, and the helper's reconnect takes it back. The
  reconnect backs off (1 s doubling to 60 s, reset only after a minute up) so the two do not fight every second;
  run one client per radio.
- **Trust in `pkc`.** A `pkc` message is one the radio decrypted with the sender's key, and the helper reports the
  key the radio says. That is only as trustworthy as the link to the radio: USB serial is the trusted link; TCP has
  no authentication or encryption, so over it `pkc` is as good as the LAN. A message that came through an MQTT
  gateway is never `pkc`, and keys heard in node info over the mesh are never taken (only the radio's own node list
  and a PKC message's decryption key are).
- `set_position` sets the radio's fixed position; its `precision_m` is not sent (the radio blurs what it broadcasts
  by its own channel settings).

Nothing secret reaches mr-moqui or the log: the channel keys, the radio's private key and the Wi-Fi and MQTT
passwords, which the radio sends during its handshake, are dropped, and message text is never logged. They are also
zeroed in the helper's memory, as a best effort: the frames and the decoded messages are, but not every copy an
allocator or a library may have made on the way.

Meshtastic® is a registered trademark of Meshtastic LLC. Meshtastic software components are released under various
licenses, see GitHub for details. No warranty is provided - use at your own risk.

The subcommand's name, `meshtastic`, says what the radio runs, as descriptive use; it is not the name of this program
or of any product of ours.

## media

```sh
moqui-gpl-helper media --root /var/lib/moqui/runtime/tmp/media
moqui-gpl-helper media -v
```

- `--root <dir>`: a directory every job's directories must lie within (may be given more than once; mr-moqui passes
  its media directories). Landlock applies only with `--root`, on Linux: before it reads anything the helper holds
  itself to reading, writing, making, removing and renaming files under its roots (no executing, no devices, FIFOs,
  sockets or links), reading `/proc/self`, no TCP, and (Landlock's ABI 6 and 9) no Unix socket or signal outside
  itself; a kernel without Landlock is a warning in its log. Without a root, or on macOS, each job is held by the
  helper's path checks alone.
- With or without a root it leaves no core dump, as every helper, and on 64-bit Linux a seccomp filter refuses it any
  new socket; it speaks on its standard input and output alone.
- `--require-sandbox`: no job without Landlock (a kernel that has only a part of what it asks counts as having it) and the
  seccomp filter. Where one is missing, or no root is given, the hello is answered `refused` with the reason and the helper
  ends, so on macOS and Windows it takes no job at all. mr-moqui passes it when its conf's `media@require-sandbox` is on.
- `-v`, `--verbose`: debug lines in the log, and FFmpeg's own errors.
- Exit status: 0 when its standard input closed or mr-moqui said `shutdown`, 1 for bad arguments, 2 when mr-moqui's
  hello named no protocol version it speaks, 3 when its standard output closed, 4 when `--require-sandbox` refused.

It speaks mr-moqui's media helper protocol (mr-moqui's `docs/interfaces/Media-Helper.md`, types from `moqui-media`),
one job at a time: a second while one runs is answered `busy`, and `cancel` stops a job between packets or inside a
read. The hello sets the memory limit (`setrlimit` on Linux; on macOS the server watches the helper's memory) and is
answered with the FFmpeg version, the decoders and encoders of the build, the hardware encoders it found working of
those allowed, the presets it makes, and what of its limits on itself does not hold on this system (`missing`: Landlock, the
seccomp filter, core dumps, the memory limit).

- **A source in windows** (protocol 3, `src/media/window.rs`): a job whose `dirs` name its input as `windowed` has no file of
  it. The helper asks for the parts FFmpeg reads with `read` lines, one at a time, and takes each from the job's window file
  once mr-moqui answers `window`: 64 KiB somewhere new, up to 1 MiB where it reads on, the last four kept. So a probe of a
  long film reads its index and first frames alone. A part mr-moqui does not have fails the job, and a `cancel` ends the wait.
- `probe`: container, duration, bit rate; each stream's codec, size, rotation (from the display matrix), frame rate,
  sample rate, channels, bit rate, duration, language, title, what it is for (the default, forced, for the hard of hearing), and its
  codec as a browser is asked for it (`avc1.640028`; `src/media/codecs.rs`); tags (the container's, then those of the audio stream of a file
  with no video, where Ogg and Opus keep them), chapters, and whether there is cover art. A sound whose file does not say its length (an MP3
  without a count of its frames) is read, two seconds at the most, and its frames
  counted (`src/media/frames.rs`), as is one whose header counts less than the file has: two files put together. Past that time the length is FFmpeg's guess and the audio stream has none.
- `thumbnail`: a JPEG or PNG of the frame at a time, or of the best of the first milliseconds (the keyframes and six frames
  across the window, scored by the variance of their brightness), turned upright and fitted into the box. WebP is
  answered `not_available`: the build has no WebP encoder.
- An input file over its job's `max_input_bytes` is `bad_input` before FFmpeg reads it; an output is written to at most the job's
  `max_output_bytes`, and the job is then `unsupported` and leaves no file; decoders and encoders use the
  hello's `threads` (at most 16; 4 at most when it says none).
- `transcode` by preset: `web-video` (WebM, VP9 and Opus; MP4, H.264 and AAC with `web_format` `mp4` in the
  `h264` build), `web-audio` (MP3; M4A with `mp4`), `voice-ogg` (Ogg Opus, mono, loudness made even), `phone-wav`
  (16-bit PCM WAV, mono, at the rate asked, 8 kHz by default, loudness made even), `poster` (a JPEG frame up to 1920),
  and the admin's presets from the hello (`src/media/presets.rs` has the table). Size, bit rates and a trim are
  parameters. `web-video` keeps the picture (`keep_video`) or the sound (`keep_audio`) as it is coded, where MP4 (H.264, HEVC, AV1, VP9; AAC,
  MP3, Opus, FLAC, AC-3) or WebM (VP8, VP9, AV1; Opus, Vorbis) holds it, else it is `unsupported` (protocol 5): so a film that lacks
  only another container or sound takes the time of reading it. HEVC is named `hvc1`, as players of Apple want it, unless its
  packets have the decoder's parameters too.
- `pcm`: 16 kHz mono signed 16-bit little-endian, no header, of the whole sound or of a part of it (protocol 6).
  `waveform`: as many peaks (0 to 255) as asked.
- `frames` (protocol 6, `src/media/looks.rs`): pictures of a film for a model that sees, at the times asked or evenly over a
  part, as small JPEGs one after the other in one file. It reads forward, and seeks to the keyframe before a time only
  where that is ahead; once a seek goes back, as in a film with one keyframe, it reads on without seeking.
- `strip` (protocol 4, `src/media/strip.rs`): a video or sound file copied without its metadata: the streams as they are, into MP4,
  M4A, WebM, Matroska, Ogg, WAV or MP3. Of what the file says only its turn, color, languages and the times of its chapters go
  along, and of music the title, artist, album and track. Streams of data, subtitles, attachments and covers are left out, and what a
  camera wrote inside the picture's own data is overwritten (`src/media/scrub.rs`, by a list of what is kept). Sound is held to
  its codec's frames, so that tags between them stay behind, and a frame that was cut off with them (`src/media/sound.rs`). What a trimmed film does not show stays hidden, or is
  left out (`src/media/edits.rs`). A codec that is not looked into is `unsupported`. The copy is read again to its end before the job answers.
- `subtitles` (protocol 5, `src/media/subtitles.rs`): the subtitles inside a film that are text (SubRip, WebVTT, ASS, those of MP4), all
  tracks in one file, a JSON line for each with its stream, its times and its text as SubRip has it. No decoder is needed. Those that
  are pictures are passed over.
- `compose`: a call recording laid out into one video (`web-video`) or its sound alone (`web-audio`): each period's
  cameras in a grid, or a screen share large with the cameras in a strip, the server's name PNG under each picture and
  the person's card PNG wherever they have no picture, never made-up frames; each frame placed at its segment's
  offset plus its own time in its file; the periods' mixed sound made continuous (silence in its gaps); the periods one
  after another; a long recording's periods in a JSON file of the job's inputs (`periods_file`), read and checked as
  a line's (`src/media/compose.rs`).

**Files.** The helper checks every path itself (links resolved, inside the job's directories, inside its roots) and
opens each file itself: FFmpeg gets the helper's file handles (or its reader of windows), no path, no protocol
(`protocol_whitelist=none`), and only the demuxers and decoders the helper lists, with mov's data references off, so a playlist inside a file (HLS or
concat in an AVI, the known file-read attack) opens nothing. Outputs are written under a temporary name in the work
directory and renamed when complete; a failed or cancelled job leaves nothing. Errors and logs never hold a path or
anything the file holds; FFmpeg's own log is off unless `-v`, and SVT-AV1's is held to errors. Decoders take
pictures of at most 64 MP. An admin's preset may name only a single-file container (webm, matroska,
mp4, ipod, mov, ogg, opus, mp3, wav), no option whose name says it names a file (file, path, log, stats, params,
opts, key and the like), and a filter that is one plain chain of filters that change a picture or sound in place.

**Licences.** The helper is GPL-3.0. The FFmpeg of the default build is LGPLv3 (`--enable-version3`, with libvpx,
SVT-AV1, dav1d and Opus, BSD, and LAME, LGPL): it encodes only royalty-free codecs. The `h264` feature is for the
operator's build (`scripts/build-ffmpeg.sh --h264`), which adds x264 (GPL-2.0-or-later) and FFmpeg's AAC encoder, and
makes that FFmpeg GPLv3. `system-ffmpeg` builds against the system's shared FFmpeg libraries instead (a packager's
option), FFmpeg 8.0 or later, whose updates are then the system's to bring; the helper's demuxer, decoder and protocol
lists hold it to what it means to read. ffmpeg-next and
ffmpeg-sys-next are WTFPL, a named exception in `deny.toml`. A shipped helper carries the source offer for this
repository and the pinned tarballs of FFmpeg and each library built into it.
