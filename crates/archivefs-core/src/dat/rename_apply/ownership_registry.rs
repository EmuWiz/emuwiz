//! Disabled, Linux administrator-owned registration foundation.
//!
//! Approval and store binding descriptors come from trusted service configuration,
//! never a journal or client request. UID 0 is the issuer boundary reused from
//! the protected-service experiment. No mutation permission is returned here.
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Component, Path, PathBuf};

const HEADER: usize = 4096;
const SLOT: usize = 65536;
const COUNT: usize = 64;
const ALLOCATION: usize = HEADER + SLOT * COUNT;
const MAX_OBJECTS: usize = 100;
const MAGIC: &[u8; 8] = b"EWOWN001";
const NAME: &str = "ownership-v1.bin";

fn refuse(message: &str) -> io::Error {
    io::Error::other(message)
}
/// True only for the host's initial user namespace identity map: exactly one
/// line mapping inside 0 to outside 0 across the full 32-bit range. A
/// namespaced "root" (for example `unshare -Ur`) maps a real unprivileged uid
/// to 0 and must never be accepted as host authority.
fn initial_user_namespace(map: &str) -> bool {
    let mut lines = map.lines().map(str::trim).filter(|line| !line.is_empty());
    let (Some(line), None) = (lines.next(), lines.next()) else {
        return false;
    };
    let mut fields = line.split_whitespace();
    matches!(
        (fields.next(), fields.next(), fields.next(), fields.next()),
        (Some("0"), Some("0"), Some("4294967295"), None)
    )
}
fn administrator() -> io::Result<()> {
    if unsafe { libc::geteuid() } != 0 {
        return Err(refuse(
            "trusted ownership requires an administrator service",
        ));
    }
    // Effective UID 0 alone is not host authority: refuse unless the identity map
    // proves the initial user namespace. Unreadable or unusual maps fail closed.
    match std::fs::read_to_string("/proc/self/uid_map") {
        Ok(map) if initial_user_namespace(&map) => Ok(()),
        _ => Err(refuse(
            "trusted ownership requires the host's initial user namespace",
        )),
    }
}
fn protected(file: &File, directory: bool) -> io::Result<()> {
    administrator()?;
    let m = file.metadata()?;
    if m.uid() != 0
        || m.mode() & 0o077 != 0
        || (directory && !m.is_dir())
        || (!directory && (!m.is_file() || m.nlink() != 1))
    {
        return Err(refuse("untrusted ownership configuration or store"));
    }
    Ok(())
}
fn at(dir: &File, name: &str, flags: i32) -> io::Result<File> {
    let name = std::ffi::CString::new(name).map_err(|_| refuse("invalid name"))?;
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK,
            0o600,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
// Walk by descriptors: no journal-supplied root, symlink or parent traversal.
fn open_absolute(path: &Path, directory: bool) -> io::Result<File> {
    if !path.is_absolute() || path.as_os_str().len() > 4096 {
        return Err(refuse("invalid approved absolute path"));
    }
    let parts: Vec<_> = path.components().collect();
    let mut current = File::open("/")?;
    for (index, part) in parts.iter().enumerate().skip(1) {
        let Component::Normal(name) = part else {
            return Err(refuse("non-normal approved path"));
        };
        let name = name
            .to_str()
            .ok_or_else(|| refuse("non-UTF8 approved path"))?;
        let flags = libc::O_RDONLY
            | if index + 1 < parts.len() || directory {
                libc::O_DIRECTORY
            } else {
                0
            };
        current = at(&current, name, flags)?;
    }
    Ok(current)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Object {
    dev: u64,
    ino: u64,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
    digest: [u8; 32],
}
fn facts(file: &File) -> io::Result<Object> {
    let m = file.metadata()?;
    if !m.is_file() || m.len() > 1024 * 1024 * 1024 {
        return Err(refuse(
            "only bounded regular-file registration is supported",
        ));
    }
    Ok(Object {
        dev: m.dev(),
        ino: m.ino(),
        size: m.len(),
        modified: (m.mtime(), m.mtime_nsec()),
        changed: (m.ctime(), m.ctime_nsec()),
        digest: [0; 32],
    })
}
fn observe(path: &Path) -> io::Result<Object> {
    let file = open_absolute(path, false)?;
    let mut before = facts(&file)?;
    let mut hash = Sha256::new();
    let mut offset = 0;
    let mut buffer = [0; 65536];
    while offset < before.size {
        let count = file.read_at(
            &mut buffer[..(before.size - offset).min(65536) as usize],
            offset,
        )?;
        if count == 0 {
            return Err(refuse("source shortened during registration"));
        }
        hash.update(&buffer[..count]);
        offset += count as u64;
    }
    if before != facts(&file)? {
        return Err(refuse("source changed during registration"));
    }
    before.digest = hash.finalize().into();
    Ok(before)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Location {
    dev: u64,
    ino: u64,
    name: String,
}
fn location(path: &Path) -> io::Result<Location> {
    let parent = open_absolute(path.parent().ok_or_else(|| refuse("missing parent"))?, true)?;
    let m = parent.metadata()?;
    let name = path
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or_else(|| refuse("invalid leaf"))?;
    if name.len() > 255 {
        return Err(refuse("leaf too long"));
    }
    Ok(Location {
        dev: m.dev(),
        ino: m.ino(),
        name: name.into(),
    })
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ApprovedMove {
    source: PathBuf,
    destination: PathBuf,
    object: Object,
    source_slot: Location,
    destination_slot: Location,
}
impl ApprovedMove {
    /// Observation for an independent administrator's original approved plan.
    /// This does not issue approval or register ownership.
    pub fn observe(source: &Path, destination: &Path) -> io::Result<Self> {
        Ok(Self {
            source: source.into(),
            destination: destination.into(),
            object: observe(source)?,
            source_slot: location(source)?,
            destination_slot: location(destination)?,
        })
    }
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    version: u32,
    registration: String,
    original_transaction: String,
    moves: Vec<ApprovedMove>,
}
impl Approval {
    /// Administrator provisioning only. Service clients must never call this
    /// with journal-derived context; there is no client issuance endpoint.
    pub fn provision(
        registration: String,
        original_transaction: String,
        moves: Vec<ApprovedMove>,
    ) -> io::Result<Self> {
        administrator()?;
        let value = Self {
            version: 1,
            registration,
            original_transaction,
            moves,
        };
        value.validate()?;
        Ok(value)
    }
    fn validate(&self) -> io::Result<()> {
        if self.version != 1
            || self.registration.len() != 32
            || !self.registration.bytes().all(|b| b.is_ascii_hexdigit())
            || self.original_transaction.is_empty()
            || self.original_transaction.len() > 256
            || self.moves.is_empty()
            || self.moves.len() > MAX_OBJECTS
        {
            return Err(refuse("invalid bounded administrator approval"));
        }
        if serde_json::to_vec(self)?.len() > SLOT - 64 {
            return Err(refuse("approval payload limit"));
        }
        for (index, entry) in self.moves.iter().enumerate() {
            if entry.source == entry.destination
                || self.moves[..index]
                    .iter()
                    .any(|other| overlaps(entry, other))
            {
                return Err(refuse("conflicting approved operations"));
            }
        }
        Ok(())
    }
}
fn overlaps(a: &ApprovedMove, b: &ApprovedMove) -> bool {
    (a.object.dev, a.object.ino) == (b.object.dev, b.object.ino)
        || [a.source_slot.clone(), a.destination_slot.clone()]
            .iter()
            .any(|p| p == &b.source_slot || p == &b.destination_slot)
}
fn protected_json<T: serde::de::DeserializeOwned>(file: &File) -> io::Result<T> {
    protected(file, false)?;
    let len = file.metadata()?.len();
    if len == 0 || len > SLOT as u64 {
        return Err(refuse("protected configuration size"));
    }
    let mut bytes = vec![0; len as usize];
    file.read_exact_at(&mut bytes, 0)?;
    Ok(serde_json::from_slice(&bytes)?)
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    directory: (u64, u64),
    store: (u64, u64),
    epoch: [u8; 32],
}
impl Binding {
    /// Load from independently protected service configuration, not recovery data.
    pub fn load(file: &File) -> io::Result<Self> {
        protected_json(file)
    }
}
pub struct Registry {
    directory: File,
    file: File,
    binding: Binding,
    pid: u32,
}
struct Lock<'a>(&'a File, u32);
impl Drop for Lock<'_> {
    fn drop(&mut self) {
        if self.1 == std::process::id() {
            unsafe {
                libc::flock(self.0.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}
fn lock(file: &File) -> io::Result<Lock<'_>> {
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(Lock(file, std::process::id()))
}
impl Registry {
    /// Explicit administrator initialization. Failure leaves evidence in place;
    /// never retries by truncating/replacing an existing registry.
    pub fn initialize(directory: File, epoch: [u8; 32]) -> io::Result<Binding> {
        protected(&directory, true)?;
        if epoch == [0; 32] {
            return Err(refuse("missing trusted epoch"));
        }
        let file = at(
            &directory,
            NAME,
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL,
        )?;
        let result = unsafe { libc::posix_fallocate(file.as_raw_fd(), 0, ALLOCATION as i64) };
        if result != 0 {
            return Err(io::Error::from_raw_os_error(result));
        }
        let mut header = [0; HEADER];
        header[..8].copy_from_slice(MAGIC);
        header[8..40].copy_from_slice(&epoch);
        file.write_all_at(&header, 0)?;
        file.sync_all()?;
        directory.sync_all()?;
        let d = directory.metadata()?;
        let f = file.metadata()?;
        Ok(Binding {
            directory: (d.dev(), d.ino()),
            store: (f.dev(), f.ino()),
            epoch,
        })
    }
    pub fn open(directory: File, binding: Binding) -> io::Result<Self> {
        protected(&directory, true)?;
        // A new open description gives independent processes/handles real locks.
        let file = at(&directory, NAME, libc::O_RDWR)?;
        let registry = Self {
            directory,
            file,
            binding,
            pid: std::process::id(),
        };
        registry.verify()?;
        {
            let _guard = lock(&registry.file)?;
            registry.records()?;
        }
        Ok(registry)
    }
    fn verify(&self) -> io::Result<()> {
        administrator()?;
        if self.pid != std::process::id() {
            return Err(refuse("fork-inherited registry authority"));
        }
        protected(&self.directory, true)?;
        protected(&self.file, false)?;
        let d = self.directory.metadata()?;
        let f = self.file.metadata()?;
        let named = at(&self.directory, NAME, libc::O_RDONLY)?.metadata()?;
        if (d.dev(), d.ino()) != self.binding.directory
            || (f.dev(), f.ino()) != self.binding.store
            || (named.dev(), named.ino()) != self.binding.store
            || f.len() != ALLOCATION as u64
        {
            return Err(refuse("registry identity or allocation changed"));
        }
        let mut header = [0; HEADER];
        self.file.read_exact_at(&mut header, 0)?;
        if &header[..8] != MAGIC
            || header[8..40] != self.binding.epoch
            || header[40..].iter().any(|v| *v != 0)
        {
            return Err(refuse("registry header/epoch conflict"));
        }
        Ok(())
    }
    fn records(&self) -> io::Result<Vec<Approval>> {
        let mut result: Vec<Approval> = Vec::new();
        let mut empty = false;
        for index in 0..COUNT {
            let mut slot = vec![0; SLOT];
            self.file
                .read_exact_at(&mut slot, (HEADER + index * SLOT) as u64)?;
            if slot.iter().all(|v| *v == 0) {
                empty = true;
                continue;
            }
            let length = u32::from_le_bytes(slot[..4].try_into().unwrap()) as usize;
            if empty || slot[SLOT - 1] != 0xa5 || length == 0 || length > SLOT - 64 {
                return Err(refuse(
                    "interrupted, reordered or oversized ownership record; preserve store",
                ));
            }
            let payload = &slot[4..4 + length];
            if slot[4 + length..SLOT - 33].iter().any(|v| *v != 0)
                || slot[SLOT - 33..SLOT - 1] != record_digest(&self.binding, index, payload)
            {
                return Err(refuse("corrupt ownership record"));
            }
            let approval: Approval = serde_json::from_slice(payload)?;
            approval.validate()?;
            if result.iter().any(|old| {
                old.registration == approval.registration
                    || old
                        .moves
                        .iter()
                        .any(|a| approval.moves.iter().any(|b| overlaps(a, b)))
            }) {
                return Err(refuse("conflicting ownership records"));
            }
            result.push(approval);
        }
        Ok(result)
    }
    /// Durable ownership registration, not permission to perform any ROM I/O.
    pub fn register(&mut self, administrator_approval: &File) -> io::Result<()> {
        self.register_inner(administrator_approval, |_| Ok(()))
    }
    fn register_inner(
        &mut self,
        approval: &File,
        mut boundary: impl FnMut(u8) -> io::Result<()>,
    ) -> io::Result<()> {
        self.verify()?;
        let _guard = lock(&self.file)?;
        let approval: Approval = protected_json(approval)?;
        approval.validate()?;
        let records = self.records()?;
        if records.iter().any(|old| old == &approval) {
            self.file.sync_all()?;
            return Ok(());
        }
        if records.len() == COUNT
            || records.iter().any(|old| {
                old.registration == approval.registration
                    || old
                        .moves
                        .iter()
                        .any(|a| approval.moves.iter().any(|b| overlaps(a, b)))
            })
        {
            return Err(refuse("ownership conflict or bounded registry full"));
        }
        for entry in &approval.moves {
            if entry.object != observe(&entry.source)?
                || entry.source_slot != location(&entry.source)?
                || entry.destination_slot != location(&entry.destination)?
            {
                return Err(refuse("approved object/path identity changed"));
            }
            let parent = open_absolute(entry.destination.parent().unwrap(), true)?;
            match at(&parent, &entry.destination_slot.name, libc::O_RDONLY) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                _ => return Err(refuse("approved destination is not absent")),
            }
        }
        let payload = serde_json::to_vec(&approval)?;
        let index = records.len();
        let mut slot = vec![0; SLOT];
        slot[..4].copy_from_slice(&(payload.len() as u32).to_le_bytes());
        slot[4..4 + payload.len()].copy_from_slice(&payload);
        slot[SLOT - 33..SLOT - 1].copy_from_slice(&record_digest(&self.binding, index, &payload));
        let offset = (HEADER + index * SLOT) as u64;
        boundary(0)?;
        self.file.write_all_at(&slot, offset)?;
        boundary(1)?;
        self.file.sync_all()?;
        boundary(2)?;
        self.file.write_all_at(&[0xa5], offset + SLOT as u64 - 1)?;
        boundary(3)?;
        self.file.sync_all()?;
        boundary(4)?;
        self.verify()?;
        Ok(())
    }
    /// Lookup by actual object identity, unaffected by journal/transaction labels.
    /// Empty means unregistered, NEVER legacy permission or mutation approval.
    pub fn owners_of(&mut self, file: &File) -> io::Result<Vec<String>> {
        self.verify()?;
        let _guard = lock(&self.file)?;
        let object = facts(file)?;
        Ok(self
            .records()?
            .iter()
            .filter(|record| {
                record
                    .moves
                    .iter()
                    .any(|entry| (entry.object.dev, entry.object.ino) == (object.dev, object.ino))
            })
            .map(|record| record.registration.clone())
            .collect())
    }
    pub fn owners_of_location(&mut self, path: &Path) -> io::Result<Vec<String>> {
        self.verify()?;
        let _guard = lock(&self.file)?;
        let slot = location(path)?;
        Ok(self
            .records()?
            .iter()
            .filter(|record| {
                record
                    .moves
                    .iter()
                    .any(|entry| entry.source_slot == slot || entry.destination_slot == slot)
            })
            .map(|record| record.registration.clone())
            .collect())
    }
}
fn record_digest(binding: &Binding, index: usize, payload: &[u8]) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(b"EmuWiz ownership framing v1");
    hash.update(binding.epoch);
    hash.update((index as u64).to_le_bytes());
    hash.update(payload);
    hash.finalize().into()
}

#[cfg(test)]
#[path = "ownership_registry_tests.rs"]
mod tests;
