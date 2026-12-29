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

//! An input read in windows: a source mr-moqui keeps, of which a job is given the parts it asks for (mr-moqui's
//! docs/interfaces/Media-Helper.md "Sources in windows"). The job's thread asks with a `read` line and waits; the loop
//! ([`super::session`]) hands it the `window` that answers, and the bytes are read from the job's window file, which
//! lies in its input directory as any input does. Nothing here needs more of the sandbox than a copied input.
//!
//! - **What is kept** ([`WindowedInput`]): the last few windows, [`KEPT`] of at most [`MAX_WINDOW`] bytes, since FFmpeg
//!   reads a file with its sound and picture apart from two places by turns.
//! - **How much is asked for.** A read somewhere new asks for [`FIRST`] bytes; one that goes on from a window asks for
//!   twice that window's, up to [`MAX_WINDOW`]. So a probe of a long film asks for its index and little else, and a
//!   transcode soon has whole windows.
//! - **Waiting** ends with a cancel, which the end of standard input is too; a source that gives nothing is
//!   mr-moqui's to end, by the job's limits.
//! - **A window mr-moqui does not have** (the source changed, or cannot be read) fails the job, whatever FFmpeg made of
//!   the read that failed ([`WindowPort::failed`], [`super::files::JobFiles::held`]).

use std::collections::VecDeque;
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use moqui_media::proto::{FromHelper, ReadWindow, Window, MAX_WINDOW};

use super::session::Out;

/// The bytes a read somewhere new asks for.
pub const FIRST: u32 = 64 * 1024;
/// The windows kept.
pub const KEPT: usize = 4;
/// How often a job waiting for its window looks whether it was cancelled.
const LOOK_EVERY: Duration = Duration::from_millis(50);

/// Where a job asks for windows, and the answers come: one asked for at a time.
#[derive(Clone)]
pub struct WindowPort(Arc<Port>);

struct Port {
    job: u64,
    out: Out,
    /// The number of the last window asked for, and the answers.
    asked: Mutex<(u64, Receiver<Window>)>,
    failed: AtomicBool,
}

impl WindowPort {
    pub(super) fn new(job: u64, out: Out, answers: Receiver<Window>) -> WindowPort {
        WindowPort(Arc::new(Port {
            job,
            out,
            asked: Mutex::new((0, answers)),
            failed: AtomicBool::new(false),
        }))
    }

    /// A window was not to be had, so the job fails.
    pub fn failed(&self) -> bool {
        self.0.failed.load(Ordering::Relaxed)
    }

    /// `bytes` from `offset`, read from the window file `file` into `into` once mr-moqui says they are there.
    fn fetch(
        &self,
        file: &mut File,
        offset: u64,
        bytes: u32,
        cancel: &AtomicBool,
        into: &mut Vec<u8>,
    ) -> io::Result<()> {
        // held for the whole of it: the window file has one window at a time
        let mut asked = self.0.asked.lock().unwrap_or_else(PoisonError::into_inner);
        asked.0 += 1;
        let read = asked.0;
        let line = FromHelper::Read(ReadWindow {
            job: self.0.job,
            read,
            offset,
            bytes,
        });
        if !self.0.out.write(&line) {
            cancel.store(true, Ordering::Relaxed);
        }
        let window = loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(io::Error::other("cancelled"));
            }
            match asked.1.recv_timeout(LOOK_EVERY) {
                Ok(window) if window.read == read => break window,
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(self.fail()),
            }
        };
        if window.bytes != Some(bytes) {
            return Err(self.fail());
        }
        into.clear();
        file.seek(SeekFrom::Start(0))
            .and_then(|_| file.take(u64::from(bytes)).read_to_end(into))
            .ok()
            .filter(|got| *got == bytes as usize)
            .map(|_| ())
            .ok_or_else(|| self.fail())
    }

    fn fail(&self) -> io::Error {
        self.0.failed.store(true, Ordering::Relaxed);
        io::Error::other("the source could not be read")
    }
}

/// A window kept: where it starts, and its bytes.
struct Kept {
    start: u64,
    bytes: Vec<u8>,
}

impl Kept {
    fn end(&self) -> u64 {
        self.start + self.bytes.len() as u64
    }
}

/// An input in windows, as [`super::files::InputFile`] reads it.
pub struct WindowedInput {
    port: WindowPort,
    file: File,
    len: u64,
    /// The windows kept, the one read last first.
    kept: VecDeque<Kept>,
}

impl WindowedInput {
    /// The source of `len` bytes whose windows come in `file`.
    pub(super) fn new(port: WindowPort, file: File, len: u64) -> WindowedInput {
        WindowedInput {
            port,
            file,
            len,
            kept: VecDeque::with_capacity(KEPT),
        }
    }

    /// Bytes from `at`, which is before the end, into `buf`: as many as the window there has.
    pub(super) fn read_at(&mut self, at: u64, buf: &mut [u8], cancel: &AtomicBool) -> io::Result<usize> {
        let holds = |kept: &Kept| kept.start <= at && at < kept.end();
        let window = match self
            .kept
            .iter()
            .position(holds)
            .and_then(|found| self.kept.remove(found))
        {
            Some(window) => window,
            None => self.ask(at, cancel)?,
        };
        let from = usize::try_from(at - window.start).unwrap_or(usize::MAX);
        let piece = window.bytes.get(from..).unwrap_or_default();
        let count = piece.len().min(buf.len());
        buf[..count].copy_from_slice(&piece[..count]);
        self.kept.push_front(window);
        Ok(count)
    }

    fn ask(&mut self, at: u64, cancel: &AtomicBool) -> io::Result<Kept> {
        let goes_on = self.kept.iter().find(|kept| kept.end() == at);
        let size = goes_on.map_or(FIRST, |kept| {
            u32::try_from(kept.bytes.len())
                .unwrap_or(MAX_WINDOW)
                .saturating_mul(2)
                .clamp(FIRST, MAX_WINDOW)
        });
        let left = u32::try_from(self.len - at).unwrap_or(u32::MAX);
        // the oldest one's memory is used again
        let mut bytes = Vec::new();
        if self.kept.len() >= KEPT {
            bytes = self.kept.pop_back().map(|kept| kept.bytes).unwrap_or_default();
        }
        self.port
            .fetch(&mut self.file, at, size.min(left), cancel, &mut bytes)?;
        Ok(Kept { start: at, bytes })
    }
}
