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

//! `moqui-gpl-helper media`: FFmpeg for mr-moqui, through the media helper protocol (mr-moqui's
//! docs/interfaces/Media-Helper.md, plans/Media.md §2.2). One job at a time: probe a file, make a thumbnail, give the frames of a film, transcode
//! by a preset, compose a call recording, decode to PCM, measure a waveform, copy a file without its metadata.
//!
//! - **Files.** A job names absolute paths inside the directories it declares. The helper checks each file itself
//!   ([`files`]: the real path, links resolved, inside the job's directories) and opens it itself; FFmpeg reads and
//!   writes only through the helper's own handles (custom I/O; an output at most the job's `max_output_bytes`), with no
//!   protocol it may open and only the demuxers and decoders listed in [`av`], so a playlist inside a file cannot make
//!   it open anything else. Outputs are written to a temporary name in the work directory and renamed when complete; a failed or cancelled job leaves none.
//! - **Windows.** An input may be one mr-moqui keeps and gives the job the parts of that it asks for ([`window`]); FFmpeg
//!   reads it through the same custom I/O.
//! - **Limits.** On Linux the process holds itself with Landlock to the roots it is started with (`--root`, before
//!   it reads anything) and sets the hello's memory limit as its address-space limit; on macOS the server watches its
//!   resident memory ([`sandbox`]).
//! - **Presets, not options.** A transcode names a built-in preset or an admin's from the hello ([`presets`]); no
//!   request carries an FFmpeg option or a filter.
//!
//! Modules: [`session`] (the loop and the job thread), [`files`], [`av`] (FFmpeg: inputs, decoders, filter chains,
//! what the build has), [`probe`], [`picture`] (thumbnails and posters), [`looks`] (many frames for a model), [`transcode`], [`compose`] (a recording in one video), [`audio`] (PCM and waveforms),
//! [`presets`], [`sandbox`], [`window`] (inputs in windows), [`strip`] (a copy without metadata), [`scrub`] and [`sound`] (what
//! is said inside a coded picture and among sound), [`edits`] (what of a trimmed film is shown), [`subtitles`] (those inside a film)
//! and [`codecs`] (how a browser is asked for a stream).

pub mod audio;
pub mod av;
pub mod codecs;
pub mod compose;
pub mod edits;
pub mod files;
mod frames;
mod job;
pub mod looks;
pub mod picture;
pub mod presets;
pub mod probe;
pub mod sandbox;
pub mod scrub;
mod session;
pub mod sound;
pub mod strip;
pub mod subtitles;
pub mod transcode;
pub mod window;

use std::io::{Read, Write};
use std::path::PathBuf;
use std::time::Duration;

/// How the helper runs. The defaults are the program's; the tests shorten the progress interval.
#[derive(Clone, Debug)]
pub struct Options {
    /// Directories every job's directories must lie within; on Linux also what Landlock allows (applied by the
    /// program before [`run`], never by `run` itself). Empty: no root, the job's own directories alone.
    pub roots: Vec<PathBuf>,
    /// Why the helper takes no job: the sandbox it was told to require (`--require-sandbox`) does not hold it. The hello
    /// is answered with this, and the helper ends.
    pub refuse: Option<String>,
    /// What of the helper's limits on itself does not hold on this system: the hello tells the server.
    pub missing: Vec<String>,
    /// Set the hello's memory limit on this process (`setrlimit` on Linux). Off in tests, which run in the test
    /// process.
    pub apply_limits: bool,
    /// The least time between two progress lines of a job.
    pub progress_interval: Duration,
    /// How long `shutdown` or the end of input waits for a cancelled job to clean up before the helper ends anyway.
    pub cancel_grace: Duration,
    /// Tests only: a transcode waits after its first packet until it is cancelled; honoured
    /// only by a build with the feature `fake`.
    pub hold_jobs: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            roots: Vec::new(),
            refuse: None,
            missing: Vec::new(),
            apply_limits: true,
            progress_interval: Duration::from_millis(250),
            cancel_grace: Duration::from_secs(5),
            hold_jobs: false,
        }
    }
}

/// Why the helper ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    /// Standard input closed, or a `shutdown`.
    Done,
    /// mr-moqui's hello named no version this helper speaks.
    Version,
    /// Standard output closed: mr-moqui is gone.
    OutputClosed,
    /// The sandbox the helper was told to require does not hold it ([`Options::refuse`]).
    Unconfined,
}

impl Exit {
    pub fn code(self) -> i32 {
        match self {
            Exit::Done => 0,
            Exit::Version => moqui_media::proto::EXIT_VERSION,
            Exit::OutputClosed => 3,
            Exit::Unconfined => 4,
        }
    }
}

/// Starts FFmpeg's libraries, with their own log kept to errors (verbose) or nothing: the helper logs what a job did,
/// and FFmpeg's lines are not bounded by it. Called once before [`run`]; calling it again does no harm.
pub fn init(verbose: bool) {
    av::init(verbose);
}

/// Runs the helper until its input closes or mr-moqui says `shutdown`: requests from `input`, lines to `output`.
pub fn run(options: Options, input: Box<dyn Read + Send>, output: Box<dyn Write + Send>) -> Exit {
    av::init(false);
    session::Session::new(options, output).run(input)
}
