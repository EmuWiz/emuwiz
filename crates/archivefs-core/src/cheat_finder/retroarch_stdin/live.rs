//! Phase 4 Stage A, N3: which program and core are really running.
//!
//! **Tier A, for the reviewer.** A binding holds for one exact emulator and
//! core file. [`LiveProcess::record`] hashes the executable behind
//! `/proc/<pid>/exe` (the running file itself, whatever its path is now) and
//! requires the recorded core file to be mapped in that process, by device
//! and inode, with no other mapped core. [`LiveProcess::unchanged`] repeats
//! the identity part before every write; [`LiveCore`] joins it to the
//! session's core check, so the write gate refuses when either fails.
//! A sandbox launcher is not RetroArch: its executable does not match, and
//! nothing is written.

use std::fs;
use std::io::Read;
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

use sha2::{Digest, Sha256};

use super::session::CoreIdentity;
use crate::cheat_finder::write::CoreCheck;

/// Device, inode, size, modification and change time.
type Stamp = (u64, u64, u64, (i64, i64), (i64, i64));

/// The largest program or map listing that is read.
#[cfg(not(test))]
const EXE_LIMIT: u64 = 256 * 1024 * 1024;
/// A debug test program is far larger than RetroArch.
#[cfg(test)]
const EXE_LIMIT: u64 = 8 * 1024 * 1024 * 1024;
const MAPS_LIMIT: u64 = 16 * 1024 * 1024;

fn stamp(m: &fs::Metadata) -> Stamp {
    (
        m.dev(),
        m.ino(),
        m.size(),
        (m.mtime(), m.mtime_nsec()),
        (m.ctime(), m.ctime_nsec()),
    )
}

#[derive(Debug, Clone)]
pub struct LiveProcess {
    proc: PathBuf,
    exe: Stamp,
    exe_sha256: String,
    /// Device and inode of the core the session recorded.
    core: (u64, u64),
}

impl LiveProcess {
    /// `pid` is the emulator, or the launcher that started it (Flatpak).
    pub fn record(pid: u32, core: (u64, u64)) -> Result<Self, String> {
        let pid = with_core(pid, core).unwrap_or(pid);
        let proc = PathBuf::from(format!("/proc/{pid}"));
        let no = |e: std::io::Error| format!("the running emulator could not be read: {e}");
        let mut file = fs::File::open(proc.join("exe")).map_err(no)?;
        let exe = stamp(&file.metadata().map_err(no)?);
        let mut hash = Sha256::new();
        let mut buf = vec![0u8; 1 << 20];
        let mut left = EXE_LIMIT;
        loop {
            let n = file.read(&mut buf).map_err(no)?;
            if n == 0 {
                break;
            }
            left = left
                .checked_sub(n as u64)
                .ok_or("the running emulator is too large to check")?;
            hash.update(&buf[..n]);
        }
        let live = Self {
            proc,
            exe,
            exe_sha256: hash.finalize().iter().map(|b| format!("{b:02x}")).collect(),
            core,
        };
        live.check()?;
        Ok(live)
    }

    pub fn exe_sha256(&self) -> &str {
        &self.exe_sha256
    }

    /// The same program is running and the recorded core is the one mapped.
    pub fn check(&self) -> Result<(), String> {
        let no = |e: std::io::Error| format!("the running emulator could not be read: {e}");
        if stamp(&fs::metadata(self.proc.join("exe")).map_err(no)?) != self.exe {
            return Err("another program is running, or its file changed".into());
        }
        let mut maps = Vec::new();
        fs::File::open(self.proc.join("maps"))
            .map_err(no)?
            .take(MAPS_LIMIT + 1)
            .read_to_end(&mut maps)
            .map_err(no)?;
        if maps.len() as u64 > MAPS_LIMIT {
            return Err("the running emulator's memory list is too long".into());
        }
        mapped(&String::from_utf8_lossy(&maps), self.core)
    }
}

/// The process at or below `pid` that has loaded `core`.
fn with_core(pid: u32, core: (u64, u64)) -> Option<u32> {
    const MOST: usize = 64;
    let mut look = vec![pid];
    let mut at = 0;
    while let Some(&pid) = look.get(at) {
        at += 1;
        let maps = fs::read(format!("/proc/{pid}/maps")).unwrap_or_default();
        if mapped(&String::from_utf8_lossy(&maps), core).is_ok() {
            return Some(pid);
        }
        let Ok(threads) = fs::read_dir(format!("/proc/{pid}/task")) else {
            continue;
        };
        for thread in threads.flatten() {
            let children = fs::read_to_string(thread.path().join("children")).unwrap_or_default();
            look.extend(
                children
                    .split_whitespace()
                    .filter_map(|c| c.parse::<u32>().ok()),
            );
        }
        look.truncate(MOST);
    }
    None
}

/// `maps` has code of the file `core` (device, inode), and of no other file
/// named like a core.
fn mapped(maps: &str, core: (u64, u64)) -> Result<(), String> {
    let mut found = false;
    for line in maps.lines() {
        // start-end perms offset major:minor inode [path]
        let mut f = line.split_ascii_whitespace();
        let (Some(_), Some(perms), Some(_), Some(dev), Some(ino)) =
            (f.next(), f.next(), f.next(), f.next(), f.next())
        else {
            continue;
        };
        if !perms.contains('x') {
            continue;
        }
        let Some((major, minor)) = dev.split_once(':') else {
            continue;
        };
        let (Ok(major), Ok(minor), Ok(ino)) = (
            u32::from_str_radix(major, 16),
            u32::from_str_radix(minor, 16),
            ino.parse::<u64>(),
        ) else {
            continue;
        };
        if (libc::makedev(major, minor), ino) == core {
            found = true;
        } else if line.contains("_libretro.") {
            return Err("another core is loaded than the one this session recorded".into());
        }
    }
    if found {
        Ok(())
    } else {
        Err("the core this session recorded is not the one that is loaded".into())
    }
}

/// The session's core check with the live one.
pub struct LiveCore<'a> {
    pub core: &'a CoreIdentity,
    pub live: &'a LiveProcess,
}

impl CoreCheck for LiveCore<'_> {
    fn core_unchanged(&self) -> bool {
        self.core.core_unchanged() && self.live.check().is_ok()
    }

    fn core_hash_unchanged(&self) -> bool {
        self.core.core_hash_unchanged()
    }

    fn options_unchanged(&self) -> bool {
        self.core.options_unchanged()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exe_id() -> (u64, u64) {
        let m = fs::metadata("/proc/self/exe").unwrap();
        (m.dev(), m.ino())
    }

    #[test]
    fn the_running_program_and_its_core_are_recorded_and_a_swap_is_refused() {
        // This test's own program stands in for the core: it is mapped.
        let pid = std::process::id();
        let live = LiveProcess::record(pid, exe_id()).unwrap();
        assert_eq!(live.exe_sha256().len(), 64);
        live.check().unwrap();

        // A swapped core: the same bytes in another file are not mapped.
        let dir = tempfile::tempdir().unwrap();
        let copy = dir.path().join("core_libretro.so");
        fs::write(&copy, b"another core").unwrap();
        let m = fs::metadata(&copy).unwrap();
        assert!(LiveProcess::record(pid, (m.dev(), m.ino())).is_err());

        // Another program.
        let mut other = live.clone();
        other.exe.1 ^= 1;
        assert!(other.check().is_err());
        other.proc = PathBuf::from("/proc/0");
        assert!(other.check().is_err());
    }

    #[test]
    fn only_the_recorded_core_may_be_mapped() {
        let id = (libc::makedev(0xfd, 0), 1234);
        let good = "7f-80 r-xp 0000 fd:00 1234    /x/snes9x_libretro.so\n";
        mapped(good, id).unwrap();
        for bad in [
            String::new(),
            good.replace("r-xp", "r--p"),
            good.replace("1234", "1235"),
            good.replace("fd:00", "fd:01"),
            format!("{good}81-82 r-xp 0000 fd:00 99 /x/other_libretro.so\n"),
            good.replace("fd:00", "zz"),
        ] {
            assert!(mapped(&bad, id).is_err(), "{bad}");
        }
    }
}
