//! Tests for save continuity. Every save here is synthetic and lives in a
//! temporary folder; no test looks at a real emulator profile.

mod baseline;
mod crash_evidence;
mod device;
mod discover;
mod emuwiz_marks;
mod exit_tracking;
mod observer;
mod session;
mod status;
mod store;

use super::model::InUse;
use super::store::{
    CaptureFile, CaptureReason, CaptureRequest, ContainedSave, InUseObserver, Provenance,
    SnapshotStore,
};
use std::fs;
use std::path::{Path, PathBuf};

/// An observer that always gives the same answer.
pub(super) struct Fixed(pub InUse);

/// `Fixed` stands for a save on storage with a kernel lease (ext4 and the
/// like): its copies are watched, so a closed answer gives a verified copy.
impl InUseObserver for Fixed {
    fn observe(&self, _: &str, _: &Path) -> InUse {
        self.0
    }
    fn guard<'a>(&'a self, _: &'a str, _: &'a Path) -> Box<dyn super::store::CopyGuard + 'a> {
        Box::new(Watched(self.0))
    }
}

struct Watched(InUse);
impl super::store::CopyGuard for Watched {
    fn state(&self) -> InUse {
        self.0
    }
    fn kernel_watched(&self) -> bool {
        true
    }
}

/// The same answer on storage without a kernel lease (network, FUSE,
/// overlay, ZFS): closure rests on looking alone.
pub(super) struct Unwatched(pub InUse);
impl InUseObserver for Unwatched {
    fn observe(&self, _: &str, _: &Path) -> InUse {
        self.0
    }
}

pub(super) const CLOSED: Fixed = Fixed(InUse::NotDetected);

pub(super) fn provenance(device: &str, emulator: &str, root: &Path) -> Provenance {
    Provenance {
        device_id: device.to_string(),
        emulator: emulator.to_string(),
        profile: "native".to_string(),
        emulator_version: None,
        platform: None,
        source_root: root.to_path_buf(),
    }
}

pub(super) fn request(device: &str, files: &[&Path], time: i64) -> CaptureRequest {
    let root = files[0].parent().unwrap();
    CaptureRequest {
        provenance: provenance(device, "PCSX2", root),
        files: files
            .iter()
            .map(|path| CaptureFile {
                name: path.file_name().unwrap().to_string_lossy().into_owned(),
                source: path.to_path_buf(),
            })
            .collect(),
        contained_saves: Vec::new(),
        reason: CaptureReason::Manual,
        session_id: None,
        allow_unproven_closure: false,
        captured_unix: Some(time),
        structure: super::status::StructureCheck::NotChecked {
            why: "synthetic test file".to_string(),
        },
        preceding_session: super::status::PrecedingSession::unknown("no session in this test"),
        expected_sha256: Default::default(),
        expected_folder_sha256: None,
    }
}

pub(super) fn save(key: &str, fingerprint: &str) -> ContainedSave {
    ContainedSave {
        key: key.to_string(),
        name: key.rsplit(':').next().unwrap().to_string(),
        product_code: None,
        title: None,
        fingerprint: fingerprint.to_string(),
    }
}

pub(super) struct Bench {
    pub dir: tempfile::TempDir,
    pub store: SnapshotStore,
}

impl Bench {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let store = SnapshotStore::open(&dir.path().join("store")).unwrap();
        fs::create_dir(dir.path().join("saves")).unwrap();
        Self { dir, store }
    }

    /// A bench in a folder where the kernel grants leases: the usual
    /// temporary folder, else /dev/shm. Fails (never skips) when neither
    /// does, so a lease test cannot pass without a lease.
    pub fn leasable() -> Self {
        use crate::memory_card_inventory::restore_guard::{CardLeaseAttempt, CardWriteLease};
        let grants = |dir: &Path| {
            let probe = dir.join("lease-probe");
            fs::write(&probe, b"x").unwrap();
            let held = matches!(
                CardWriteLease::acquire(&probe, None),
                CardLeaseAttempt::Held(_)
            );
            fs::remove_file(&probe).unwrap();
            held
        };
        let dir = [
            tempfile::tempdir().ok(),
            tempfile::tempdir_in("/dev/shm").ok(),
        ]
        .into_iter()
        .flatten()
        .find(|dir| grants(dir.path()))
        .expect("this test needs a folder where the kernel grants file leases");
        // GitLab's containers grant leases only on a 64 MB /dev/shm, which the
        // real 64 MiB free-space reserve would refuse before any lease is
        // tried. The reserve is not what these tests are about (it has its
        // own tests); the lease is.
        let store = SnapshotStore::open(&dir.path().join("store"))
            .unwrap()
            .with_reserve_for_tests(8 * 1024 * 1024);
        fs::create_dir(dir.path().join("saves")).unwrap();
        Self { dir, store }
    }

    pub fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.dir.path().join("saves").join(name);
        fs::write(&path, bytes).unwrap();
        path
    }
}

/// Every regular file under `root`, with its bytes: "did anything change?".
pub(super) fn tree(root: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir).unwrap().flatten() {
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                out.push((path.clone(), fs::read(&path).unwrap()));
            }
        }
    }
    out.sort();
    out
}
