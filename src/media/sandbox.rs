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

//! The helper's limits on itself (plans/Media.md §2.2 "Processes", D27), each through a safe API and each logged, never
//! fatal, where the system does not have it; with `--require-sandbox` the helper takes no job without Landlock and the
//! filter against new sockets ([`super::Options::refuse`]).
//!
//! - **No core dump** ([`no_core_dumps`], every Unix): a crash does not write what a file held to disk.
//! - **Landlock** (Linux, [`restrict`]): once, before the helper reads anything, the process is held to reading and
//!   writing under its roots (`--root`, the server's media directories, which every job's directories must lie
//!   within), reading `/proc/self` (its own memory figure), no TCP, no abstract Unix socket and no signal outside
//!   itself, and on a kernel with Landlock's ABI 9 no pathname Unix socket. Landlock only ever tightens and cannot be
//!   lifted, so it is set once for the roots, not per job; each job is then held to its own directories by
//!   [`super::files`]. On a kernel without Landlock the path checks alone hold it.
//! - **No new socket** ([`no_new_sockets`], Linux on x86_64, aarch64 and riscv64): a seccomp filter answers `socket` (and
//!   `io_uring_setup`, whose operations a filter cannot see) with an error. It covers what Landlock before its ABI 9 does
//!   not, a pathname Unix socket, and UDP. The helper reads files and speaks on its standard input and output alone,
//!   and its FFmpeg has no network and no devices, so nothing it does needs one.
//! - **Memory** (Linux, [`set_memory_limit`]): the hello's `memory_limit_mb` as the address-space limit
//!   (`RLIMIT_AS`); an allocation past it fails, and FFmpeg's failure ends the job. macOS enforces no such limit: the
//!   server watches the helper's resident memory, which [`resident_bytes`] reports on Linux only.

use std::path::PathBuf;

/// No core dump, its hard limit kept.
#[cfg(unix)]
pub fn no_core_dumps() -> Result<(), String> {
    use rlimit::Resource;
    Resource::CORE
        .get_hard()
        .and_then(|hard| Resource::CORE.set(0, hard))
        .map_err(|err| err.to_string())
}

/// Core dumps are a Unix's.
#[cfg(not(unix))]
pub fn no_core_dumps() -> Result<(), String> {
    Ok(())
}

/// No socket made from here on by this thread or one it starts: `socket` and `io_uring_setup` answer `EACCES`.
#[cfg(all(target_os = "linux", target_pointer_width = "64"))]
pub fn no_new_sockets() -> Result<(), String> {
    use std::collections::BTreeMap;

    use seccompiler::{apply_filter, BpfProgram, SeccompAction, SeccompFilter, TargetArch};
    let arch = TargetArch::try_from(std::env::consts::ARCH).map_err(|err| err.to_string())?;
    // a system call with no conditions is matched at every call
    let refused = BTreeMap::from([(libc::SYS_socket, Vec::new()), (libc::SYS_io_uring_setup, Vec::new())]);
    let filter = SeccompFilter::new(
        refused,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EACCES.unsigned_abs()),
        arch,
    )
    .and_then(BpfProgram::try_from)
    .map_err(|err| err.to_string())?;
    apply_filter(&filter).map_err(|err| err.to_string())
}

/// seccomp's filter is built for Linux on a 64-bit machine.
#[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
pub fn no_new_sockets() -> Result<(), String> {
    Err("not available on this system (Linux on a 64-bit machine only)".to_string())
}

/// Holds the process to `roots`, `/proc/self` (read), no TCP and, where the kernel can, no Unix socket and no signal
/// outside itself. Under the roots it may read, write, make and remove
/// files and directories, truncate and rename (temporary outputs); not execute, make devices, FIFOs, sockets or
/// links, or use device ioctls. Whether it is enforced, and how, for the log.
#[cfg(target_os = "linux")]
pub fn restrict(roots: &[PathBuf]) -> Result<(bool, &'static str), String> {
    use landlock::{
        make_bitflags, path_beneath_rules, Access, AccessFs, AccessNet, CompatLevel, Compatible, Ruleset, RulesetAttr,
        RulesetCreatedAttr, RulesetStatus, Scope, ABI,
    };
    // ABI 9 handles connecting to a pathname Unix socket (granted nowhere); an older kernel takes what it has
    let abi = ABI::V9;
    let denied = make_bitflags!(AccessFs::{
        Execute | MakeChar | MakeBlock | MakeFifo | MakeSock | MakeSym | IoctlDev | ResolveUnix
    });
    let allowed = AccessFs::from_all(abi) & !denied;
    let status = Ruleset::default()
        .set_compatibility(CompatLevel::BestEffort)
        .handle_access(AccessFs::from_all(abi))
        .and_then(|ruleset| ruleset.handle_access(AccessNet::from_all(abi)))
        .and_then(|ruleset| ruleset.scope(Scope::from_all(abi)))
        .and_then(|ruleset| ruleset.create())
        .and_then(|ruleset| ruleset.add_rules(path_beneath_rules(roots, allowed)))
        .and_then(|ruleset| ruleset.add_rules(path_beneath_rules(["/proc/self"], AccessFs::from_read(abi))))
        .and_then(|ruleset| ruleset.restrict_self())
        .map_err(|err| err.to_string())?;
    Ok(match status.ruleset {
        RulesetStatus::FullyEnforced => (true, "fully enforced"),
        RulesetStatus::PartiallyEnforced => (true, "partly enforced (a kernel without every Landlock ABI it asks)"),
        RulesetStatus::NotEnforced => (false, "not supported by this kernel"),
    })
}

/// Landlock is Linux's; elsewhere the path checks hold a job alone.
#[cfg(not(target_os = "linux"))]
pub fn restrict(_roots: &[PathBuf]) -> Result<(bool, &'static str), String> {
    Ok((false, "not available on this system (Linux only)"))
}

/// The address-space limit, in MiB.
#[cfg(target_os = "linux")]
pub fn set_memory_limit(mb: u64) -> Result<&'static str, String> {
    let bytes = mb.saturating_mul(1024 * 1024);
    rlimit::setrlimit(rlimit::Resource::AS, bytes, bytes)
        .map(|()| "set")
        .map_err(|err| err.to_string())
}

/// macOS enforces no address-space limit: the server watches the helper's resident memory instead.
#[cfg(not(target_os = "linux"))]
pub fn set_memory_limit(_mb: u64) -> Result<&'static str, String> {
    Ok("left to the server (this system enforces none)")
}

/// The process's resident memory in bytes (`VmRSS` of `/proc/self/status`), where it can be read.
#[cfg(target_os = "linux")]
pub fn resident_bytes() -> Option<u64> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|line| line.starts_with("VmRSS:"))?;
    let kb: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kb * 1024)
}

#[cfg(not(target_os = "linux"))]
pub fn resident_bytes() -> Option<u64> {
    None
}
