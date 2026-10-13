//! Test-only, offline continuation of an independently approved Applied receipt.
//!
//! This is NOT a legacy discovery/migration API. The synthetic controller owns
//! the complete fixture lifecycle and excludes old writers. A real offline
//! exclusion mechanism is still a prerequisite; locks/digests are not proof of it.
use super::*;
use crate::dat::rename_apply::{identity::identity_matches, journal, journal_store};
use std::fs;
use std::io::Read;

pub(super) fn supported(base: &Authority) -> io::Result<()> {
    let tx = &base.transaction;
    if tx.state != TransactionState::Applied
        || tx.entries.is_empty()
        || !tx.created_directories.is_empty()
        || tx.recovery_resolution.is_some()
        || tx.recovery_resolved_at_unix.is_some()
        || tx.entries.iter().any(|e| {
            e.state != EntryState::Applied
                || e.operation != TransactionOperation::RenameMove
                || e.identity.kind != ObjectKind::RegularFile
                || e.identity.freshness.is_none()
        })
    {
        return Err(fail(
            "legacy continuation requires a complete Applied regular-file RenameMove receipt; missing/ambiguous evidence is not reconstructed",
        ));
    }
    Ok(())
}

// Preserve all legacy artifacts, including pending and displaced files. Charge
// actual blocks OR rounded logical bytes, plus the existing 8KiB/file allowance.
// Hashes establish continuity, NOT authentication or old-writer exclusion.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Evidence {
    root: PathBuf,
    entries: BTreeMap<PathBuf, ((u64, u64), u64, [u8; 32])>,
    pub(super) charge: u64,
}
impl Evidence {
    pub(super) fn capture(root: &Path) -> io::Result<Self> {
        let mut result = Self {
            root: root.into(),
            entries: BTreeMap::new(),
            charge: 0,
        };
        result.walk(root, 0)?;
        Ok(result)
    }
    fn walk(&mut self, path: &Path, depth: usize) -> io::Result<()> {
        if depth > 1 {
            return Err(fail("unexpected nested legacy evidence"));
        }
        let dir = open_dir(path)?;
        let id = identity(&dir)?;
        self.charge = add(self.charge, 8192)?;
        if self.charge > journal_store::compact_legacy_limit() {
            return Err(fail(
                "legacy directory evidence exceeds existing capacity limit",
            ));
        }
        self.entries.insert(path.into(), (id, 0, [0; 32]));
        for entry in fs::read_dir(at(&dir, "."))? {
            let entry = entry?;
            let named = path.join(entry.file_name());
            let metadata = fs::symlink_metadata(entry.path())?;
            if metadata.is_dir() {
                self.walk(&named, depth + 1)?;
                continue;
            }
            if !metadata.is_file() || metadata.nlink() != 1 {
                return Err(fail("foreign/symlink/hardlinked legacy evidence refused"));
            }
            let mut f = OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(entry.path())?;
            let before = f.metadata()?;
            if !before.is_file()
                || before.nlink() != 1
                || before.ino() != metadata.ino()
                || before.dev() != metadata.dev()
            {
                return Err(fail("legacy evidence identity changed"));
            }
            self.charge = add(
                self.charge,
                add(round(before.len())?.max(mul(before.blocks(), 512)?), 8192)?,
            )?;
            // Early bounded admission before reading any attacker-sized object.
            if self.charge > journal_store::compact_legacy_limit() {
                return Err(fail(
                    "legacy retained evidence exceeds existing capacity limit",
                ));
            }
            let mut hash = Sha256::new();
            let mut buffer = [0u8; 16384];
            let mut count = 0u64;
            loop {
                let n = f.read(&mut buffer)?;
                if n == 0 {
                    break;
                }
                count = add(count, n as u64)?;
                if count > before.len() {
                    return Err(fail("legacy evidence grew"));
                }
                hash.update(&buffer[..n]);
            }
            let after = f.metadata()?;
            let current = fs::symlink_metadata(&named)?;
            if count != before.len()
                || before.ctime() != after.ctime()
                || before.ctime_nsec() != after.ctime_nsec()
                || current.ino() != before.ino()
                || current.dev() != before.dev()
                || !current.is_file()
            {
                return Err(fail("legacy evidence changed while reading"));
            }
            self.entries.insert(
                named,
                ((before.dev(), before.ino()), count, hash.finalize().into()),
            );
        }
        if identity(&open_dir(path)?)? != id {
            return Err(fail("legacy evidence parent rebound"));
        }
        Ok(())
    }
    pub(super) fn unchanged(&self) -> io::Result<()> {
        if &Self::capture(&self.root)? != self {
            return Err(fail("legacy evidence changed; offline handoff refused"));
        }
        Ok(())
    }
    fn receipt_bytes(&self, path: &Path) -> io::Result<Vec<u8>> {
        if path.parent() != Some(self.root.as_path()) {
            return Err(fail("legacy receipt escaped evidence root"));
        }
        let expected = self
            .entries
            .get(path)
            .ok_or_else(|| fail("unrecorded legacy receipt"))?;
        if expected.1 > CAP {
            return Err(fail("legacy authority exceeds compact base bound"));
        }
        let directory = open_dir(&self.root)?;
        if self.entries.get(&self.root).map(|e| e.0) != Some(identity(&directory)?) {
            return Err(fail("legacy receipt parent rebound"));
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or_else(|| fail("invalid legacy receipt name"))?;
        let mut file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(at(&directory, name))?;
        let metadata = file.metadata()?;
        if !metadata.is_file() || metadata.nlink() != 1 || identity(&file)? != expected.0 {
            return Err(fail("legacy receipt identity changed"));
        }
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take(expected.1 + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 != expected.1
            || <[u8; 32]>::from(Sha256::digest(&bytes)) != expected.2
        {
            return Err(fail("legacy receipt bytes changed"));
        }
        Ok(bytes)
    }
}

// Only the isolated test controller calls this after independently approving
// the full receipt and controlling old-writer lifetime. `approved` is NOT read
// by this function from an untrusted journal. No mutation approval is issued.
// Subsequent Undo still needs the accepted signed, durable single-use grant.
pub(super) fn prepare(
    root: &Path,
    evidence: &Evidence,
    approved: &RenameTransaction,
) -> io::Result<Rc<Bridge>> {
    evidence.unchanged()?;
    let (receipts, problems) = journal::list_journals(&evidence.root);
    if !problems.is_empty() || receipts.len() != 1 || receipts[0] != *approved {
        return Err(fail(
            "legacy latest receipt does not match independently approved complete receipt",
        ));
    }
    let path = journal::journal_path(&evidence.root, &approved.transaction_id)
        .ok_or_else(|| fail("invalid legacy identity"))?;
    let bytes = evidence.receipt_bytes(&path)?;
    let base = Authority::decode_legacy(&bytes, CAP as usize).map_err(protocol)?;
    supported(&base)?;
    Bridge::confined(root, &base)?;
    if base.transaction != *approved {
        return Err(fail("legacy authority differs from approval"));
    }
    check_applied(&base)?;
    // Include the retained legacy tree, full preallocated V2 lifecycle, and a
    // conservative allowance for the independent controller/approval records.
    // The old checkpoint/entry limits remain unchanged; no new old-format
    // checkpoint is written. Existing V2 base/record bounds still apply.
    let controller = add(mul(bytes.len() as u64, 4)?, 256 * 1024)?;
    let growth = add(layout(&base, CAP)?.charge, controller)?;
    journal_store::compact_legacy_budget(&evidence.root, evidence.charge, growth)?;
    let b = Bridge::allocate(root, base, true)?;
    evidence.unchanged()?;
    check_applied(&b.base)?;
    Ok(b)
}
fn check_applied(base: &Authority) -> io::Result<()> {
    for e in &base.transaction.entries {
        match fs::symlink_metadata(&e.source_path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return Err(fail("cannot establish absent legacy source")),
        }
        let identity = crate::dat::rename_apply::identity::capture_identity(&e.destination_path)?;
        if !identity_matches(&e.identity, &identity) {
            return Err(fail("legacy destination identity differs"));
        }
    }
    Ok(())
}
