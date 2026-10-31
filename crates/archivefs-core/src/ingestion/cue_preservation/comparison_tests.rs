use super::*;
use std::cell::RefCell;
use std::fs::FileTimes;

type ReadHook = Box<dyn FnMut(&Path, u64)>;
thread_local! {
    static READ_HOOK: RefCell<Option<ReadHook>> = RefCell::new(None);
}

pub(super) fn after_source_read(path: &Path, bytes: u64) {
    READ_HOOK.with(|hook| {
        if let Some(hook) = hook.borrow_mut().as_mut() {
            hook(path, bytes);
        }
    });
}

struct HookGuard;
impl HookGuard {
    fn install(hook: impl FnMut(&Path, u64) + 'static) -> Self {
        READ_HOOK.with(|slot| assert!(slot.replace(Some(Box::new(hook))).is_none()));
        Self
    }
}
impl Drop for HookGuard {
    fn drop(&mut self) {
        READ_HOOK.with(|slot| slot.replace(None));
    }
}

const SINGLE: &str = "FILE \"disc.bin\" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n";

struct Fixture {
    _dir: tempfile::TempDir,
    cue: PathBuf,
    bin: PathBuf,
}
impl Fixture {
    fn new(value: u8) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let cue = dir.path().join("disc.cue");
        let bin = dir.path().join("disc.bin");
        std::fs::write(&bin, vec![value; 8192]).unwrap();
        std::fs::write(&cue, SINGLE).unwrap();
        Self {
            _dir: dir,
            cue,
            bin,
        }
    }
    fn evidence(&self) -> Result<DiscLayoutEvidence, CuePreservationError> {
        let evidence = collect_cue_preservation(&self.cue);
        assert!(evidence.is_ok());
        evidence
    }
}

fn edit_restoring_mtime(path: &Path) {
    use std::io::{Seek, SeekFrom, Write};
    let before = std::fs::metadata(path).unwrap();
    let mut file = File::options().write(true).open(path).unwrap();
    file.seek(SeekFrom::Start(4096)).unwrap();
    file.write_all(&[9]).unwrap();
    file.set_times(FileTimes::new().set_modified(before.modified().unwrap()))
        .unwrap();
    let after = std::fs::metadata(path).unwrap();
    assert_eq!(before.len(), after.len());
    assert_eq!(before.modified().unwrap(), after.modified().unwrap());
}

fn replace(path: &Path) {
    let replacement = path.with_file_name("replacement.bin");
    std::fs::write(&replacement, vec![1; 8192]).unwrap();
    std::fs::rename(replacement, path).unwrap();
}

fn assert_indeterminate(result: CuePreservationComparison) {
    assert_eq!(result.outcome, CueComparisonOutcome::Indeterminate);
    assert_eq!(result.programs_match, None);
    assert!(result.differences.is_empty());
    assert!(!result.refusals.is_empty());
}

fn on_first_read(trigger: PathBuf, mut mutation: impl FnMut() + 'static) -> HookGuard {
    let mut fired = false;
    HookGuard::install(move |path, _| {
        if path == trigger && !fired {
            fired = true;
            mutation();
        }
    })
}

#[test]
fn left_changes_during_right_validation_with_same_size_and_restored_mtime() {
    let left = Fixture::new(1);
    let right = Fixture::new(1);
    let a = left.evidence();
    let b = right.evidence();
    let bin = left.bin.clone();
    let _hook = on_first_read(right.bin.clone(), move || edit_restoring_mtime(&bin));
    assert_indeterminate(compare_cue_evidence(&a, &b));
}

#[test]
fn right_changes_during_left_validation_with_same_size_and_restored_mtime() {
    let left = Fixture::new(1);
    let right = Fixture::new(1);
    let a = left.evidence();
    let b = right.evidence();
    let bin = right.bin.clone();
    let _hook = on_first_read(left.bin.clone(), move || edit_restoring_mtime(&bin));
    assert_indeterminate(compare_cue_evidence(&a, &b));
}

#[test]
fn atomic_replacement_of_either_operand_during_the_other_validation() {
    for left_is_victim in [true, false] {
        let left = Fixture::new(1);
        let right = Fixture::new(1);
        let a = left.evidence();
        let b = right.evidence();
        let (victim, trigger) = if left_is_victim {
            (left.bin.clone(), right.bin.clone())
        } else {
            (right.bin.clone(), left.bin.clone())
        };
        let _hook = on_first_read(trigger, move || replace(&victim));
        assert_indeterminate(compare_cue_evidence(&a, &b));
    }
}

#[test]
fn final_pair_sweep_rejects_left_replacement_during_final_right_content_read() {
    let left = Fixture::new(1);
    let right = Fixture::new(1);
    let a = left.evidence();
    let b = right.evidence();
    let victim = left.bin.clone();
    let trigger = right.bin.clone();
    let mut reads = 0;
    let _hook = HookGuard::install(move |path, _| {
        if path == trigger {
            reads += 1;
            if reads == 2 {
                replace(&victim);
            }
        }
    });
    assert_indeterminate(compare_cue_evidence(&a, &b));
}

#[test]
fn source_relationship_change_during_other_operand_validation() {
    let left = Fixture::new(1);
    let right = Fixture::new(1);
    let link = left._dir.path().join("link.bin");
    std::os::unix::fs::symlink("disc.bin", &link).unwrap();
    std::fs::write(&left.cue, SINGLE.replace("disc.bin", "link.bin")).unwrap();
    std::fs::write(left._dir.path().join("other.bin"), vec![1; 8192]).unwrap();
    let a = left.evidence();
    let b = right.evidence();
    let _hook = on_first_read(right.bin.clone(), move || {
        let replacement = link.with_file_name("new-link.bin");
        std::os::unix::fs::symlink("other.bin", &replacement).unwrap();
        std::fs::rename(replacement, &link).unwrap();
    });
    assert_indeterminate(compare_cue_evidence(&a, &b));
}

#[test]
fn two_stable_identical_operands_remain_equivalent() {
    let left = Fixture::new(1);
    let right = Fixture::new(1);
    let a = left.evidence();
    let b = right.evidence();
    for _ in 0..3 {
        let result = compare_cue_evidence(&a, &b);
        assert_eq!(result.outcome, CueComparisonOutcome::Equivalent);
        assert_eq!(result.programs_match, Some(true));
        assert!(result.differences.is_empty());
        assert!(result.refusals.is_empty());
    }
}

#[test]
fn two_stable_different_operands_remain_different() {
    let left = Fixture::new(1);
    let right = Fixture::new(2);
    let a = left.evidence();
    let b = right.evidence();
    for _ in 0..3 {
        let result = compare_cue_evidence(&a, &b);
        assert_eq!(result.outcome, CueComparisonOutcome::Different);
        assert_eq!(result.programs_match, Some(false));
        assert!(result.refusals.is_empty());
        assert!(
            result
                .differences
                .contains(&CueLayoutDifference::SourceContent { ordinal: 0 })
        );
        assert!(
            result
                .differences
                .contains(&CueLayoutDifference::ProgramContent { track: 1 })
        );
    }
}

#[test]
fn evidence_stale_before_comparison_is_indeterminate() {
    let left = Fixture::new(1);
    let right = Fixture::new(1);
    let a = left.evidence();
    let b = right.evidence();
    edit_restoring_mtime(&left.bin);
    assert_indeterminate(compare_cue_evidence(&a, &b));
}

#[test]
fn equal_observed_metadata_does_not_replace_content_proof() {
    let left = Fixture::new(1);
    let right = Fixture::new(1);
    let mut a = left.evidence();
    let b = right.evidence();
    validate_evidence(a.as_ref().unwrap()).unwrap();
    validate_evidence(b.as_ref().unwrap()).unwrap();
    edit_restoring_mtime(&left.bin);
    // Model metadata equality using the file's real current metadata and the
    // independently captured earlier digest. No timestamp is fabricated.
    a.as_mut().unwrap().sources[0].identity =
        identity(&std::fs::metadata(&left.bin).unwrap()).unwrap();
    assert_eq!(
        open_source(&left.bin).unwrap().1,
        a.as_ref().unwrap().sources[0].identity
    );
    // Challenge finalisation itself after successful initial validation.
    // A metadata-only pair sweep would accept this coarse-metadata model.
    assert_eq!(
        revalidate_comparison_pair(a.as_ref().unwrap(), b.as_ref().unwrap()),
        vec![changed(&left.bin)]
    );
    assert_indeterminate(compare_cue_evidence(&a, &b));
}

#[test]
fn change_immediately_before_final_verification_is_indeterminate() {
    let left = Fixture::new(1);
    let right = Fixture::new(1);
    let a = left.evidence();
    let b = right.evidence();
    assert_indeterminate(compare_with(&a, &b, || edit_restoring_mtime(&left.bin)));
}

#[test]
fn missing_operand_immediately_before_final_verification_is_indeterminate() {
    let left = Fixture::new(1);
    let right = Fixture::new(1);
    let a = left.evidence();
    let b = right.evidence();
    assert_indeterminate(compare_with(&a, &b, || {
        std::fs::remove_file(&right.bin).unwrap()
    }));
}

// ---- Writable shared mappings: a content change that no metadata can show ----

/// A pre-existing `MAP_SHARED | PROT_WRITE` mapping of a file. A store through
/// it changes the page cache without a new device/inode/size/mtime/ctime, so
/// no metadata sweep can see it.
struct SharedWriteMap {
    base: *mut libc::c_void,
    len: usize,
    _file: File,
}
impl SharedWriteMap {
    fn new(path: &Path) -> Self {
        use std::os::fd::AsRawFd;
        let file = File::options().read(true).write(true).open(path).unwrap();
        let len = file.metadata().unwrap().len() as usize;
        // SAFETY: a fresh mapping of an open regular file; length from its metadata.
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        assert_ne!(base, libc::MAP_FAILED, "mmap failed");
        Self {
            base,
            len,
            _file: file,
        }
    }
    fn store(&self, offset: usize, byte: u8) {
        assert!(offset < self.len);
        // SAFETY: offset is inside the live mapping created above.
        unsafe { (self.base as *mut u8).add(offset).write_volatile(byte) };
    }
}
impl Drop for SharedWriteMap {
    fn drop(&mut self) {
        // SAFETY: unmapping exactly the region mapped in `new`.
        unsafe { libc::munmap(self.base, self.len) };
    }
}

/// Fire `mutation` on the SECOND full read of `trigger`: the first is the
/// initial validation, the second is the final content pass of the pair.
fn on_second_read(trigger: PathBuf, mut mutation: impl FnMut() + 'static) -> HookGuard {
    let mut reads = 0u32;
    HookGuard::install(move |path, _| {
        if path == trigger {
            reads += 1;
            if reads == 2 {
                mutation();
            }
        }
    })
}

#[test]
fn mapped_write_between_left_final_read_and_right_final_read_is_never_equivalent() {
    // Regression for the independent review's remaining P1: a store through a
    // pre-existing writable shared mapping lands after left's final content
    // read, while right's final read is in progress. Metadata is unchanged, so
    // before the fix this returned Equivalent / programs_match Some(true).
    let left = Fixture::new(1);
    let right = Fixture::new(1);
    // Map and dirty the page BEFORE the evidence is captured: the first store
    // after mapping legitimately updates mtime/ctime (page_mkwrite); later
    // stores to the already-dirty page do not until writeback.
    let map = SharedWriteMap::new(&left.bin);
    map.store(4096, 1);
    let a = left.evidence();
    let b = right.evidence();
    let before = std::fs::metadata(&left.bin).unwrap();
    let _hook = on_second_read(right.bin.clone(), move || map.store(4096, 9));
    let result = compare_cue_evidence(&a, &b);
    let after = std::fs::metadata(&left.bin).unwrap();
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            (
                before.ino(),
                before.len(),
                before.mtime(),
                before.ctime(),
                before.ctime_nsec()
            ),
            (
                after.ino(),
                after.len(),
                after.mtime(),
                after.ctime(),
                after.ctime_nsec()
            ),
            "the mapped store must be invisible to metadata for this regression to mean anything"
        );
    }
    assert_ne!(result.outcome, CueComparisonOutcome::Equivalent);
    assert_ne!(result.programs_match, Some(true));
}

fn mapped_fixture_pair() -> (Fixture, Fixture, SharedWriteMap) {
    let left = Fixture::new(1);
    let right = Fixture::new(1);
    let map = SharedWriteMap::new(&left.bin);
    map.store(4096, 1); // dirty the page before capture, as in the regression
    (left, right, map)
}

#[test]
fn a_writable_shared_mapping_makes_equivalence_unprovable_even_without_a_store() {
    let (left, right, map) = mapped_fixture_pair();
    let (a, b) = (left.evidence(), right.evidence());
    let result = compare_cue_evidence(&a, &b);
    assert_indeterminate(CuePreservationComparison {
        // `assert_indeterminate` also requires empty differences, which holds.
        ..result.clone()
    });
    assert!(matches!(
        result.refusals.as_slice(),
        [CuePreservationError::FreshnessUnprovable { path, .. }] if *path == left.bin
    ));
    assert_eq!(result.programs_match, None);
    // Once the mapping is gone the same evidence compares normally again.
    drop(map);
    let again = compare_cue_evidence(&a, &b);
    assert_eq!(again.outcome, CueComparisonOutcome::Equivalent);
    assert_eq!(again.programs_match, Some(true));
}

#[test]
fn mappings_that_cannot_alter_the_file_do_not_block_equivalence() {
    use std::os::fd::AsRawFd;
    let left = Fixture::new(1);
    let right = Fixture::new(1);
    let (a, b) = (left.evidence(), right.evidence());
    let file = File::options()
        .read(true)
        .write(true)
        .open(&left.bin)
        .unwrap();
    let readonly = File::open(&left.bin).unwrap();
    let map = |prot, flags, fd: &File| {
        // SAFETY: fresh mapping of an open file, unmapped below.
        let base =
            unsafe { libc::mmap(std::ptr::null_mut(), 8192, prot, flags, fd.as_raw_fd(), 0) };
        assert_ne!(base, libc::MAP_FAILED);
        base
    };
    let private_writable = map(libc::PROT_READ | libc::PROT_WRITE, libc::MAP_PRIVATE, &file);
    let shared_readonly = map(libc::PROT_READ, libc::MAP_SHARED, &readonly);
    let result = compare_cue_evidence(&a, &b);
    // SAFETY: unmapping exactly what was mapped above.
    unsafe {
        libc::munmap(private_writable, 8192);
        libc::munmap(shared_readonly, 8192);
    }
    assert_eq!(result.outcome, CueComparisonOutcome::Equivalent);
    assert_eq!(result.programs_match, Some(true));
}

#[test]
fn a_difference_is_still_reported_when_a_mapping_makes_sameness_unprovable() {
    let left = Fixture::new(1);
    let right = Fixture::new(2);
    let _map = SharedWriteMap::new(&left.bin);
    let (a, b) = (left.evidence(), right.evidence());
    let result = compare_cue_evidence(&a, &b);
    assert_eq!(result.outcome, CueComparisonOutcome::Different);
    assert!(!result.differences.is_empty());
    assert_ne!(result.programs_match, Some(true));
}

#[test]
fn maps_lines_are_classified_by_permissions_device_and_inode() {
    use std::os::unix::fs::MetadataExt;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");
    std::fs::write(&path, b"x").unwrap();
    let meta = std::fs::metadata(&path).unwrap();
    let files = [(meta.dev(), meta.ino(), path.clone())];
    let dev = format!(
        "{:02x}:{:02x}",
        libc::major(meta.dev()),
        libc::minor(meta.dev())
    );
    let line = |perms: &str, dev: &str, inode: u64| {
        format!("7f0000000000-7f0000001000 {perms} 00000000 {dev} {inode}   /some/file")
    };
    let hit = |l: String| maps_line_writes_shared(&l, &files).is_some();
    assert!(hit(line("rw-s", &dev, meta.ino())));
    assert!(hit(line("-w-s", &dev, meta.ino())));
    assert!(!hit(line("rw-p", &dev, meta.ino())), "private mapping");
    assert!(
        !hit(line("r--s", &dev, meta.ino())),
        "read-only shared mapping"
    );
    assert!(!hit(line("rw-s", &dev, meta.ino() + 1)), "other inode");
    assert!(!hit(line("rw-s", "ff:ff", meta.ino())), "other device");
    assert!(!hit(line("rw-s", &dev, 0)), "anonymous");
    assert!(!hit("garbage".into()));
}
