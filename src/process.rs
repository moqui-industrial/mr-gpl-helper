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

//! What every helper sets on its own process before it reads anything, as the server does on its own: a crash or another
//! process of the user does not give away what it holds (a radio's keys and messages, a user's file).

/// No core file (every Unix, the hard limit kept), and on Linux not dumpable: no core goes to a program the system names
/// (`core_pattern` with a `|`) either, and no other process of the user reads this one's memory. What could not be set,
/// for the log; the helper goes on.
pub fn close_memory() -> Vec<String> {
    #[allow(unused_mut)]
    let mut missing = Vec::new();
    #[cfg(unix)]
    {
        use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
        let held = getrlimit(Resource::Core);
        let none = Rlimit {
            current: Some(0),
            maximum: held.maximum,
        };
        if let Err(err) = setrlimit(Resource::Core, none) {
            missing.push(format!("core dumps are not turned off: {err}"));
        }
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::process::{set_dumpable_behavior, DumpableBehavior};
        if let Err(err) = set_dumpable_behavior(DumpableBehavior::NotDumpable) {
            missing.push(format!("the process is not closed to the user's others: {err}"));
        }
    }
    missing
}

#[cfg(all(test, unix))]
#[path = "process_tests.rs"]
mod tests;
