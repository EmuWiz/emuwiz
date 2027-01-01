use std::collections::BTreeSet;
use std::sync::atomic::AtomicBool;

use super::*;
use crate::dat::rename_apply::model::TransactionState;
use crate::repair::quarantine::{
    apply_quarantine_transaction, build_quarantine_transaction, rollback_quarantine_transaction,
};

/// A folder whose parent is private too: the folder above a game is read for
/// disc sheets, and other tests leave broken ones in the shared temporary one.
struct Room {
    _outer: tempfile::TempDir,
    path: std::path::PathBuf,
}

impl Room {
    fn path(&self) -> &std::path::Path {
        &self.path
    }
}

fn room() -> Room {
    let outer = tempfile::tempdir().unwrap();
    let path = outer.path().join("room");
    std::fs::create_dir(&path).unwrap();
    Room {
        _outer: outer,
        path,
    }
}

fn trusted_for(dir: &std::path::Path) -> TrustedRoots {
    TrustedRoots::from_paths([dir])
}

// --- 1: identical size+hash form one group ---------------------------------

#[test]
fn two_files_with_identical_size_and_hash_form_one_exact_group() {
    let temp = room();
    let a = temp.path().join("a.bin");
    let b = temp.path().join("b.bin");
    std::fs::write(&a, b"identical content").unwrap();
    std::fs::write(&b, b"identical content").unwrap();
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(
        &[a.clone(), b.clone()],
        &trusted,
        &[],
        &BTreeSet::new(),
        None,
    );

    assert_eq!(report.groups.len(), 1, "{:?}", report.groups);
    assert_eq!(report.groups[0].members.len(), 2);
    assert_eq!(report.groups[0].size_bytes, 17);
    assert!(report.excluded.is_empty());
}

// --- 2: same size, different hash never groups ------------------------------

#[test]
fn same_size_different_hash_does_not_group() {
    let temp = room();
    let a = temp.path().join("a.bin");
    let b = temp.path().join("b.bin");
    std::fs::write(&a, b"aaaaaaaaaaaaaaaaaa").unwrap();
    std::fs::write(&b, b"bbbbbbbbbbbbbbbbbb").unwrap();
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(&[a, b], &trusted, &[], &BTreeSet::new(), None);

    assert!(report.groups.is_empty(), "{:?}", report.groups);
}

// --- 3: same DAT identity, different bytes never groups ---------------------
//
// This module never even looks at DAT identity - grouping is purely by
// full-file hash - so two files that a DAT audit would call the "same
// game/rom" but whose bytes differ can never land in one exact group
// regardless of what any catalogue says.

#[test]
fn same_dat_identity_different_bytes_does_not_group() {
    let temp = room();
    let a = temp.path().join("Sonic (Europe) [corrupt-copy-1].bin");
    let b = temp.path().join("Sonic (Europe) [corrupt-copy-2].bin");
    std::fs::write(&a, b"corrupt bytes one!").unwrap();
    std::fs::write(&b, b"corrupt bytes two!").unwrap();
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(&[a, b], &trusted, &[], &BTreeSet::new(), None);

    assert!(report.groups.is_empty(), "{:?}", report.groups);
}

// --- 4: ZIP and its matching loose member never group -----------------------

#[test]
fn a_zip_and_its_matching_loose_member_do_not_group_as_exact_files() {
    let temp = room();
    let loose = temp.path().join("game.bin");
    std::fs::write(&loose, b"the-rom-bytes").unwrap();
    // A trivial stand-in "zip": in reality this would be a real ZIP
    // container, but the point under test is purely that the *outer
    // file's own bytes* (whatever they are) never equal the inner
    // member's bytes byte-for-byte, so this module's pure full-file hash
    // comparison can never conflate them - no ZIP-specific code path
    // exists in this module at all.
    let zip = temp.path().join("game.zip");
    std::fs::write(&zip, b"PK\x03\x04-not-the-same-bytes-as-the-loose-member").unwrap();
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(&[loose, zip], &trusted, &[], &BTreeSet::new(), None);

    assert!(report.groups.is_empty(), "{:?}", report.groups);
}

// --- 5: N64 byte order variants never group ---------------------------------

#[test]
fn n64_alternate_byte_orders_are_not_exact_duplicates() {
    let temp = room();
    let big_endian = temp.path().join("game.z64");
    let byte_swapped = temp.path().join("game.v64");
    std::fs::write(&big_endian, [0x80, 0x37, 0x12, 0x40]).unwrap();
    std::fs::write(&byte_swapped, [0x37, 0x80, 0x40, 0x12]).unwrap();
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(
        &[big_endian, byte_swapped],
        &trusted,
        &[],
        &BTreeSet::new(),
        None,
    );

    assert!(report.groups.is_empty(), "{:?}", report.groups);
}

// --- 6: NES headered/unheadered never group ---------------------------------

#[test]
fn headered_and_unheadered_nes_are_not_exact_duplicates() {
    let temp = room();
    let headered = temp.path().join("game.nes");
    let unheadered = temp.path().join("game.unheadered.nes");
    let mut headered_bytes = vec![0x4E, 0x45, 0x53, 0x1A, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    let body = vec![0xAA; 32];
    headered_bytes.extend_from_slice(&body);
    std::fs::write(&headered, &headered_bytes).unwrap();
    std::fs::write(&unheadered, &body).unwrap();
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(
        &[headered, unheadered],
        &trusted,
        &[],
        &BTreeSet::new(),
        None,
    );

    assert!(report.groups.is_empty(), "{:?}", report.groups);
}

// --- 7: deterministic retained-copy recommendation uses trusted-root evidence

#[test]
fn deterministic_retained_copy_uses_trusted_root_evidence() {
    let temp = room();
    let trusted_copy = temp.path().join("trusted").join("game.bin");
    let other_copy = temp.path().join("elsewhere").join("game.bin");
    std::fs::create_dir_all(trusted_copy.parent().unwrap()).unwrap();
    std::fs::create_dir_all(other_copy.parent().unwrap()).unwrap();
    std::fs::write(&trusted_copy, b"same bytes everywhere").unwrap();
    std::fs::write(&other_copy, b"same bytes everywhere").unwrap();
    let trusted = trusted_for(temp.path());
    let trusted_root = temp.path().join("trusted");

    let report = scan_exact_duplicates(
        &[trusted_copy.clone(), other_copy.clone()],
        &trusted,
        &[trusted_root],
        &BTreeSet::new(),
        None,
    );

    assert_eq!(report.groups.len(), 1);
    assert_eq!(
        report.groups[0].recommendation,
        CanonicalRecommendation::TrustedRoot(trusted_copy.clone())
    );
    assert_eq!(report.groups[0].redundant_paths, vec![other_copy]);
    assert_eq!(report.groups[0].readiness, GroupQuarantineReadiness::Safe);
}

// --- 8: no trusted/elected distinction requires user choice -----------------

#[test]
fn no_trusted_or_elected_distinction_requires_user_choice_not_path_sorting() {
    let temp = room();
    let a = temp.path().join("aaa.bin");
    let z = temp.path().join("zzz.bin");
    std::fs::write(&a, b"tied bytes, no evidence").unwrap();
    std::fs::write(&z, b"tied bytes, no evidence").unwrap();
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(&[a, z], &trusted, &[], &BTreeSet::new(), None);

    assert_eq!(report.groups.len(), 1);
    assert_eq!(
        report.groups[0].recommendation,
        CanonicalRecommendation::RequiresUserChoice
    );
    assert!(report.groups[0].redundant_paths.is_empty());
    assert!(matches!(
        report.groups[0].readiness,
        GroupQuarantineReadiness::NeedsReview(_)
    ));
}

// --- 9/10/11: multi-file companion protection -------------------------------

#[test]
fn a_cue_companion_cannot_be_quarantined_independently() {
    let temp = room();
    // Release A: cue + bin, kept in place (not deduplicated away).
    let bin_a = temp.path().join("a.bin");
    std::fs::write(&bin_a, b"disc-bytes").unwrap();
    let cue_a = temp.path().join("a.cue");
    std::fs::write(&cue_a, "FILE \"a.bin\" BINARY\n").unwrap();
    // A trusted-root duplicate of just the BIN's bytes, unowned by any
    // launcher - trusted-root evidence would otherwise make this the
    // recommended retained copy, which would pick `bin_a` (the CUE's own
    // companion) as redundant. That must be blocked, not silently allowed.
    let trusted_dir = temp.path().join("trusted");
    std::fs::create_dir_all(&trusted_dir).unwrap();
    let bin_dup = trusted_dir.join("standalone-copy.bin");
    std::fs::write(&bin_dup, b"disc-bytes").unwrap();
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(
        &[bin_a.clone(), cue_a, bin_dup],
        &trusted,
        &[trusted_dir],
        &BTreeSet::new(),
        None,
    );

    let group = report
        .groups
        .iter()
        .find(|g| g.members.iter().any(|m| m.path == bin_a))
        .expect("bin group present");
    assert!(group.redundant_paths.contains(&bin_a));
    assert!(
        matches!(group.readiness, GroupQuarantineReadiness::Blocked(_)),
        "{:?}",
        group.readiness
    );
}

#[test]
fn a_gdi_track_cannot_be_quarantined_independently() {
    let temp = room();
    let track = temp.path().join("track01.bin");
    std::fs::write(&track, b"gdi-track-bytes").unwrap();
    let gdi = temp.path().join("game.gdi");
    std::fs::write(&gdi, "1\n1 0 4 2352 track01.bin 0\n").unwrap();
    let trusted_dir = temp.path().join("trusted");
    std::fs::create_dir_all(&trusted_dir).unwrap();
    let track_dup = trusted_dir.join("track01-copy.bin");
    std::fs::write(&track_dup, b"gdi-track-bytes").unwrap();
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(
        &[track.clone(), gdi, track_dup],
        &trusted,
        &[trusted_dir],
        &BTreeSet::new(),
        None,
    );

    let group = report
        .groups
        .iter()
        .find(|g| g.members.iter().any(|m| m.path == track))
        .expect("track group present");
    assert!(group.redundant_paths.contains(&track));
    assert!(
        matches!(group.readiness, GroupQuarantineReadiness::Blocked(_)),
        "{:?}",
        group.readiness
    );
}

#[test]
fn an_m3u_member_cannot_be_quarantined_independently() {
    let temp = room();
    let disc1 = temp.path().join("disc1.chd");
    std::fs::write(&disc1, b"disc-one-bytes").unwrap();
    let m3u = temp.path().join("game.m3u");
    std::fs::write(&m3u, "disc1.chd\n").unwrap();
    let trusted_dir = temp.path().join("trusted");
    std::fs::create_dir_all(&trusted_dir).unwrap();
    let disc1_dup = trusted_dir.join("disc1-elsewhere.chd");
    std::fs::write(&disc1_dup, b"disc-one-bytes").unwrap();
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(
        &[disc1.clone(), m3u, disc1_dup],
        &trusted,
        &[trusted_dir],
        &BTreeSet::new(),
        None,
    );

    let group = report
        .groups
        .iter()
        .find(|g| g.members.iter().any(|m| m.path == disc1))
        .expect("disc group present");
    assert!(group.redundant_paths.contains(&disc1));
    assert!(
        matches!(group.readiness, GroupQuarantineReadiness::Blocked(_)),
        "{:?}",
        group.readiness
    );
}

// --- 12: ambiguous shared companion blocks automatic quarantine -------------

#[test]
fn an_ambiguous_shared_companion_blocks_automatic_quarantine() {
    let temp = room();
    let shared = temp.path().join("shared_track.bin");
    std::fs::write(&shared, b"shared-track-bytes").unwrap();
    let cue1 = temp.path().join("one.cue");
    std::fs::write(&cue1, "FILE \"shared_track.bin\" BINARY\n").unwrap();
    let cue2 = temp.path().join("two.cue");
    std::fs::write(&cue2, "FILE \"shared_track.bin\" BINARY\n").unwrap();
    let trusted_dir = temp.path().join("trusted");
    std::fs::create_dir_all(&trusted_dir).unwrap();
    let shared_dup = trusted_dir.join("shared_track_copy.bin");
    std::fs::write(&shared_dup, b"shared-track-bytes").unwrap();
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(
        &[shared.clone(), cue1, cue2, shared_dup],
        &trusted,
        &[trusted_dir],
        &BTreeSet::new(),
        None,
    );

    let group = report
        .groups
        .iter()
        .find(|g| g.members.iter().any(|m| m.path == shared))
        .expect("shared-track group present");
    assert!(group.redundant_paths.contains(&shared));
    assert!(
        matches!(group.readiness, GroupQuarantineReadiness::Blocked(_)),
        "{:?}",
        group.readiness
    );
}

// --- 13: preview reports exact reclaimable bytes without double counting ---

#[test]
fn reclaimable_bytes_are_exact_and_never_double_counted() {
    let temp = room();
    let a = temp.path().join("a.bin");
    let b = temp.path().join("b.bin");
    let c = temp.path().join("c.bin");
    std::fs::write(&a, [1u8; 100]).unwrap();
    std::fs::write(&b, [1u8; 100]).unwrap();
    std::fs::write(&c, [1u8; 100]).unwrap();
    let trusted = trusted_for(temp.path());
    let trusted_root = temp.path().to_path_buf();

    let report = scan_exact_duplicates(
        &[a, b, c],
        &trusted,
        &[trusted_root],
        &BTreeSet::new(),
        None,
    );

    assert_eq!(report.groups.len(), 1);
    // All three are inside the same trusted root, so trusted-root evidence
    // does not distinguish a unique one - user choice required, zero
    // redundant paths, zero reclaimable bytes counted for this group.
    assert_eq!(report.groups[0].reclaimable_bytes, 0);
    assert_eq!(report.total_reclaimable_bytes(), 0);
}

#[test]
fn reclaimable_bytes_count_each_redundant_file_exactly_once_when_resolved() {
    let temp = room();
    let trusted_copy = temp.path().join("trusted").join("a.bin");
    let other1 = temp.path().join("other1.bin");
    let other2 = temp.path().join("other2.bin");
    std::fs::create_dir_all(trusted_copy.parent().unwrap()).unwrap();
    std::fs::write(&trusted_copy, [7u8; 50]).unwrap();
    std::fs::write(&other1, [7u8; 50]).unwrap();
    std::fs::write(&other2, [7u8; 50]).unwrap();
    let trusted = trusted_for(temp.path());
    let trusted_root = temp.path().join("trusted");

    let report = scan_exact_duplicates(
        &[trusted_copy, other1, other2],
        &trusted,
        &[trusted_root],
        &BTreeSet::new(),
        None,
    );

    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].reclaimable_bytes, 100);
    assert_eq!(report.total_reclaimable_bytes(), 100);
}

// --- 14/15/16/17/18: apply/collision/rollback/idempotent reapply, via the
// existing quarantine transaction engine unchanged ---------------------------

struct LiveGroup {
    temp: Room,
    trusted_root: std::path::PathBuf,
    retained: std::path::PathBuf,
    redundant: std::path::PathBuf,
    unrelated: std::path::PathBuf,
}

fn live_two_copy_group() -> LiveGroup {
    let temp = room();
    let trusted_dir = temp.path().join("trusted");
    std::fs::create_dir_all(&trusted_dir).unwrap();
    let retained = trusted_dir.join("game.bin");
    let redundant = temp.path().join("elsewhere").join("game.bin");
    std::fs::create_dir_all(redundant.parent().unwrap()).unwrap();
    std::fs::write(&retained, b"kept content, byte for byte").unwrap();
    std::fs::write(&redundant, b"kept content, byte for byte").unwrap();
    let unrelated = temp.path().join("elsewhere").join("unrelated.bin");
    std::fs::write(&unrelated, b"totally different file").unwrap();
    LiveGroup {
        temp,
        trusted_root: trusted_dir,
        retained,
        redundant,
        unrelated,
    }
}

#[test]
fn apply_moves_only_approved_redundant_copies() {
    let live = live_two_copy_group();
    let trusted_roots = TrustedRoots::from_paths([live.temp.path()]);
    let mut cache = DuplicateHashCache::new();
    let report = scan_exact_duplicates(
        &[live.retained.clone(), live.redundant.clone()],
        &trusted_roots,
        std::slice::from_ref(&live.trusted_root),
        &BTreeSet::new(),
        None,
    );
    assert_eq!(report.groups.len(), 1);
    let group = &report.groups[0];
    assert_eq!(group.readiness, GroupQuarantineReadiness::Safe);

    let proposals = build_exact_duplicate_group_proposals(
        group,
        &live.trusted_root,
        &mut cache,
        &trusted_roots,
        None,
    )
    .expect("proposals");
    assert_eq!(proposals.len(), 1);

    let mut transaction = build_quarantine_transaction(
        &proposals,
        &live.retained,
        &live.trusted_root,
        0,
        &mut cache,
        &trusted_roots,
        None,
    )
    .expect("transaction");

    let journal_dir = live.temp.path().join("journal");
    std::fs::create_dir_all(&journal_dir).unwrap();
    let cancel = AtomicBool::new(false);
    apply_quarantine_transaction(
        &mut transaction,
        &live.retained,
        &live.trusted_root,
        0,
        trusted_roots.clone(),
        &journal_dir,
        &cancel,
        &mut cache,
    )
    .expect("apply");

    assert!(live.retained.exists(), "retained copy stays in place");
    assert!(!live.redundant.exists(), "redundant copy was moved");
    assert!(live.unrelated.exists(), "unrelated file untouched");
    assert_eq!(transaction.state, TransactionState::Applied);
}

#[test]
fn an_existing_destination_collision_blocks_the_transaction() {
    let live = live_two_copy_group();
    let trusted_roots = TrustedRoots::from_paths([live.temp.path()]);
    let mut cache = DuplicateHashCache::new();
    let report = scan_exact_duplicates(
        &[live.retained.clone(), live.redundant.clone()],
        &trusted_roots,
        std::slice::from_ref(&live.trusted_root),
        &BTreeSet::new(),
        None,
    );
    let group = &report.groups[0];
    let proposals = build_exact_duplicate_group_proposals(
        group,
        &live.trusted_root,
        &mut cache,
        &trusted_roots,
        None,
    )
    .unwrap();
    let mut transaction = build_quarantine_transaction(
        &proposals,
        &live.retained,
        &live.trusted_root,
        0,
        &mut cache,
        &trusted_roots,
        None,
    )
    .unwrap();

    // Pre-create the destination so the move collides.
    let destination = transaction.entries[0].destination_path.clone();
    std::fs::create_dir_all(destination.parent().unwrap()).unwrap();
    std::fs::write(&destination, b"already occupied").unwrap();

    let journal_dir = live.temp.path().join("journal");
    std::fs::create_dir_all(&journal_dir).unwrap();
    let cancel = AtomicBool::new(false);
    let result = apply_quarantine_transaction(
        &mut transaction,
        &live.retained,
        &live.trusted_root,
        0,
        trusted_roots.clone(),
        &journal_dir,
        &cancel,
        &mut cache,
    );

    assert!(result.is_err(), "collision must refuse the transaction");
    assert!(
        live.redundant.exists(),
        "source must remain untouched on refusal"
    );
}

#[test]
fn an_induced_failure_rolls_back_every_move_in_the_batch() {
    let temp = room();
    let trusted_dir = temp.path().join("trusted");
    std::fs::create_dir_all(&trusted_dir).unwrap();
    let retained = trusted_dir.join("game.bin");
    std::fs::write(&retained, b"content shared by three copies!").unwrap();
    let redundant1 = temp.path().join("r1").join("game.bin");
    let redundant2 = temp.path().join("r2").join("game.bin");
    std::fs::create_dir_all(redundant1.parent().unwrap()).unwrap();
    std::fs::create_dir_all(redundant2.parent().unwrap()).unwrap();
    std::fs::write(&redundant1, b"content shared by three copies!").unwrap();
    std::fs::write(&redundant2, b"content shared by three copies!").unwrap();
    let trusted_roots = TrustedRoots::from_paths([temp.path()]);
    let mut cache = DuplicateHashCache::new();

    let report = scan_exact_duplicates(
        &[retained.clone(), redundant1.clone(), redundant2.clone()],
        &trusted_roots,
        std::slice::from_ref(&trusted_dir),
        &BTreeSet::new(),
        None,
    );
    let group = &report.groups[0];
    let proposals = build_exact_duplicate_group_proposals(
        group,
        &trusted_dir,
        &mut cache,
        &trusted_roots,
        None,
    )
    .unwrap();
    let mut transaction = build_quarantine_transaction(
        &proposals,
        &retained,
        &trusted_dir,
        0,
        &mut cache,
        &trusted_roots,
        None,
    )
    .unwrap();

    // Induce a failure on the second entry by removing its source before
    // apply reaches it - the second entry's own live re-proof will refuse.
    let second_entry_source = transaction.entries[1].source_path.clone();
    std::fs::remove_file(&second_entry_source).unwrap();

    let journal_dir = temp.path().join("journal");
    std::fs::create_dir_all(&journal_dir).unwrap();
    let cancel = AtomicBool::new(false);
    let apply_result = apply_quarantine_transaction(
        &mut transaction,
        &retained,
        &trusted_dir,
        0,
        trusted_roots.clone(),
        &journal_dir,
        &cancel,
        &mut cache,
    );
    // The apply loop stops at the failing entry rather than erroring the
    // whole call; the first entry may already be Applied.
    let _ = apply_result;

    let rollback =
        rollback_quarantine_transaction(&mut transaction, &journal_dir, &cancel, &trusted_dir)
            .expect("rollback");
    let _ = rollback;

    assert!(retained.exists(), "retained copy untouched throughout");
    assert!(
        redundant1.exists(),
        "first entry restored to its original path"
    );
}

#[test]
fn reapplying_an_identical_plan_is_idempotent() {
    let live = live_two_copy_group();
    let trusted_roots = TrustedRoots::from_paths([live.temp.path()]);
    let mut cache = DuplicateHashCache::new();
    let report = scan_exact_duplicates(
        &[live.retained.clone(), live.redundant.clone()],
        &trusted_roots,
        std::slice::from_ref(&live.trusted_root),
        &BTreeSet::new(),
        None,
    );
    let group = &report.groups[0];
    let proposals = build_exact_duplicate_group_proposals(
        group,
        &live.trusted_root,
        &mut cache,
        &trusted_roots,
        None,
    )
    .unwrap();
    let mut transaction = build_quarantine_transaction(
        &proposals,
        &live.retained,
        &live.trusted_root,
        0,
        &mut cache,
        &trusted_roots,
        None,
    )
    .unwrap();
    let journal_dir = live.temp.path().join("journal");
    std::fs::create_dir_all(&journal_dir).unwrap();
    let cancel = AtomicBool::new(false);
    apply_quarantine_transaction(
        &mut transaction,
        &live.retained,
        &live.trusted_root,
        0,
        trusted_roots.clone(),
        &journal_dir,
        &cancel,
        &mut cache,
    )
    .unwrap();
    let after_first = std::fs::read(&transaction.entries[0].destination_path).unwrap();

    // Re-running the exact same scan now (source already moved) must not
    // find a new redundant copy, and must not disturb the quarantined file.
    let rescanned = scan_exact_duplicates(
        std::slice::from_ref(&live.retained),
        &trusted_roots,
        std::slice::from_ref(&live.trusted_root),
        &BTreeSet::new(),
        None,
    );
    assert!(
        rescanned.groups.is_empty(),
        "only one copy remains; nothing to group"
    );
    let after_rescan = std::fs::read(&transaction.entries[0].destination_path).unwrap();
    assert_eq!(after_first, after_rescan);
}

// --- 20: existing unrelated source files remain untouched -------------------

#[test]
fn unrelated_source_files_are_never_touched_by_a_scan() {
    let live = live_two_copy_group();
    let trusted_roots = TrustedRoots::from_paths([live.temp.path()]);
    let before = std::fs::read(&live.unrelated).unwrap();

    let _report = scan_exact_duplicates(
        &[
            live.retained.clone(),
            live.redundant.clone(),
            live.unrelated.clone(),
        ],
        &trusted_roots,
        std::slice::from_ref(&live.trusted_root),
        &BTreeSet::new(),
        None,
    );

    let after = std::fs::read(&live.unrelated).unwrap();
    assert_eq!(before, after);
    assert!(live.unrelated.exists());
}

// --- excluded candidates are reported, never silently dropped ---------------

#[test]
fn a_missing_candidate_is_reported_as_excluded_not_silently_dropped() {
    let temp = room();
    let missing = temp.path().join("does-not-exist.bin");
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(
        std::slice::from_ref(&missing),
        &trusted,
        &[],
        &BTreeSet::new(),
        None,
    );

    assert!(report.groups.is_empty());
    assert_eq!(report.excluded.len(), 1);
    assert_eq!(report.excluded[0].path, missing);
}

// --- elected-library evidence, when trusted-root evidence does not decide --

#[test]
fn elected_library_membership_recommends_a_retained_copy_when_no_trusted_root_wins() {
    let temp = room();
    let elected = temp.path().join("elected.bin");
    let other = temp.path().join("other.bin");
    std::fs::write(&elected, b"same bytes for both").unwrap();
    std::fs::write(&other, b"same bytes for both").unwrap();
    let trusted = trusted_for(temp.path());
    let mut elected_paths = BTreeSet::new();
    elected_paths.insert(elected.clone());

    let report = scan_exact_duplicates(
        &[elected.clone(), other.clone()],
        &trusted,
        &[],
        &elected_paths,
        None,
    );

    assert_eq!(report.groups.len(), 1);
    assert_eq!(
        report.groups[0].recommendation,
        CanonicalRecommendation::ElectedLibrary(elected)
    );
    assert_eq!(report.groups[0].redundant_paths, vec![other]);
}

// --- Live-shape end-to-end: scan -> preview -> quarantine apply -> rollback
//
// A temporary directory tree shaped like the real chaotic collection: a
// flattened loose ROM, a nested per-game ZIP-shaped duplicate (a distinct
// outer file whose own bytes never equal the loose ROM's - no real ZIP
// container is needed to prove that distinction, since it holds for any
// two files with different bytes), a byte-identical duplicate of the
// loose ROM inside a designated trusted root, one CUE/BIN release, and one
// completely unrelated same-directory file that must never be touched.

#[test]
fn live_shape_scan_preview_apply_and_rollback() {
    let temp = room();
    let flat_dir = temp.path().join("flat");
    let nested_dir = temp.path().join("nested").join("SomeGame");
    let trusted_dir = temp.path().join("trusted-root");
    std::fs::create_dir_all(&flat_dir).unwrap();
    std::fs::create_dir_all(&nested_dir).unwrap();
    std::fs::create_dir_all(&trusted_dir).unwrap();

    // Flattened loose file, and a byte-identical redundant copy sitting in
    // the designated trusted root (so the scan has real evidence to pick a
    // canonical copy from - never alphabetical).
    let loose = flat_dir.join("Some Game (USA).bin");
    std::fs::write(&loose, b"the-actual-rom-bytes-of-some-game").unwrap();
    let trusted_copy = trusted_dir.join("Some Game (USA).bin");
    std::fs::write(&trusted_copy, b"the-actual-rom-bytes-of-some-game").unwrap();

    // A nested "per-game archive" representation - a different container
    // whose own bytes are never equal to the loose ROM's, exactly the
    // "ZIP vs loose ROM" case that must never be called an exact
    // duplicate.
    let archive_alternate = nested_dir.join("Some Game (USA).zip");
    std::fs::write(&archive_alternate, b"PK\x03\x04-different-container-bytes").unwrap();

    // One CUE/BIN release, self-contained and untouched by any duplicate.
    let cue_bin = flat_dir.join("Another Game.bin");
    std::fs::write(&cue_bin, b"another-games-disc-bytes").unwrap();
    let cue = flat_dir.join("Another Game.cue");
    std::fs::write(&cue, "FILE \"Another Game.bin\" BINARY\n").unwrap();

    // One completely unrelated file sharing a directory with candidates -
    // must never be scanned into any group or moved.
    let unrelated = flat_dir.join("readme.txt");
    std::fs::write(&unrelated, b"not a rom at all").unwrap();

    let candidates = vec![
        loose.clone(),
        trusted_copy.clone(),
        archive_alternate.clone(),
        cue_bin.clone(),
        cue.clone(),
        unrelated.clone(),
    ];
    let trusted_roots_evidence = vec![trusted_dir.clone()];
    let trusted = TrustedRoots::from_paths([temp.path()]);
    let mut cache = DuplicateHashCache::new();

    // --- Scan / report ------------------------------------------------
    let report = scan_exact_duplicates(
        &candidates,
        &trusted,
        &trusted_roots_evidence,
        &BTreeSet::new(),
        None,
    );

    assert_eq!(report.groups.len(), 1, "{:?}", report.groups);
    let group = &report.groups[0];
    assert_eq!(
        group.recommendation,
        CanonicalRecommendation::TrustedRoot(trusted_copy.clone())
    );
    assert_eq!(group.redundant_paths, vec![loose.clone()]);
    assert_eq!(group.readiness, GroupQuarantineReadiness::Safe);
    assert_eq!(group.multi_file, MultiFileProtection::NotMultiFile);
    assert_eq!(
        group.reclaimable_bytes,
        b"the-actual-rom-bytes-of-some-game".len() as u64
    );
    assert!(report.excluded.is_empty());

    // --- Preview: build proposals + transaction, mutating nothing ------
    let proposals =
        build_exact_duplicate_group_proposals(group, &trusted_dir, &mut cache, &trusted, None)
            .expect("proposals");
    assert_eq!(proposals.len(), 1);
    assert_eq!(proposals[0].source_path, loose);

    let mut transaction = build_quarantine_transaction(
        &proposals,
        &trusted_copy,
        &trusted_dir,
        0,
        &mut cache,
        &trusted,
        None,
    )
    .expect("transaction");
    assert!(loose.exists(), "preview must not move anything yet");

    // --- Explicit apply -------------------------------------------------
    let journal_dir = temp.path().join("journal");
    std::fs::create_dir_all(&journal_dir).unwrap();
    let cancel = AtomicBool::new(false);
    apply_quarantine_transaction(
        &mut transaction,
        &trusted_copy,
        &trusted_dir,
        0,
        trusted.clone(),
        &journal_dir,
        &cancel,
        &mut cache,
    )
    .expect("apply");

    assert!(!loose.exists(), "redundant loose copy was quarantined");
    assert!(trusted_copy.exists(), "trusted-root copy retained");
    assert!(archive_alternate.exists(), "alternate container untouched");
    assert!(cue_bin.exists(), "CUE/BIN release untouched");
    assert!(cue.exists(), "CUE launcher untouched");
    assert!(unrelated.exists(), "unrelated file untouched");
    assert_eq!(
        std::fs::read(&unrelated).unwrap(),
        b"not a rom at all",
        "unrelated file content untouched"
    );

    // --- Rollback restores the exact original path ----------------------
    let rollback =
        rollback_quarantine_transaction(&mut transaction, &journal_dir, &cancel, &trusted_dir)
            .expect("rollback");
    let _ = rollback;
    assert!(loose.exists(), "rollback restored the exact original path");
    assert_eq!(
        std::fs::read(&loose).unwrap(),
        b"the-actual-rom-bytes-of-some-game"
    );
    assert!(
        trusted_copy.exists(),
        "retained copy still present after rollback"
    );
}

// --- corrected evidence model: SHA-256 is the sole authority --------------

#[test]
fn triple_legacy_hashes_alone_do_not_authorize_quarantine_without_sha256() {
    // A real hash collision can't be constructed for a test, so this proves
    // the authorization boundary directly on the one pure predicate that
    // decides group membership: two pieces of evidence that agree on every
    // legacy field (crc32/md5/sha1 are not even part of `FullFileIdentity`)
    // but disagree on SHA-256 must never be treated as a match.
    let a = FullFileIdentity {
        size_bytes: 4096,
        sha256: "a".repeat(64),
    };
    let b = FullFileIdentity {
        size_bytes: 4096,
        sha256: "b".repeat(64),
    };
    assert!(!exact_bytes_match(&a, &b));

    // And the same size with a differing SHA-256, from real files whose
    // legacy triple happens to already have narrowed them together, must
    // not be able to reach the same group: forcing a legacy-hash collision
    // is infeasible, so this instead proves the scan pipeline never even
    // looks at the legacy triple to decide `sha256_buckets` membership -
    // only `(size_bytes, sha256)` from `hash_full_file_sha256` does.
    let temp = room();
    let one = temp.path().join("one.bin");
    let two = temp.path().join("two.bin");
    std::fs::write(&one, b"aaaaaaaaaaaaaaaa").unwrap();
    std::fs::write(&two, b"bbbbbbbbbbbbbbbb").unwrap();
    let trusted = trusted_for(temp.path());
    let identity_one = hash_full_file_sha256(&one, &trusted, None).unwrap();
    let identity_two = hash_full_file_sha256(&two, &trusted, None).unwrap();
    assert_eq!(identity_one.size_bytes, identity_two.size_bytes);
    assert_ne!(identity_one.sha256, identity_two.sha256);
    assert!(!exact_bytes_match(&identity_one, &identity_two));
}

#[test]
fn matching_sha256_and_size_authorizes_an_exact_group() {
    let temp = room();
    let a = temp.path().join("a.bin");
    let b = temp.path().join("b.bin");
    std::fs::write(&a, b"byte-for-byte identical payload").unwrap();
    std::fs::write(&b, b"byte-for-byte identical payload").unwrap();
    let trusted = trusted_for(temp.path());

    let identity_a = hash_full_file_sha256(&a, &trusted, None).unwrap();
    let identity_b = hash_full_file_sha256(&b, &trusted, None).unwrap();
    assert!(exact_bytes_match(&identity_a, &identity_b));
    assert_eq!(
        identity_a.sha256.len(),
        64,
        "SHA-256 is 32 bytes hex-encoded"
    );

    let report = scan_exact_duplicates(&[a, b], &trusted, &[], &BTreeSet::new(), None);
    assert_eq!(report.groups.len(), 1);
    assert_eq!(report.groups[0].sha256, identity_a.sha256);
    assert_eq!(report.groups[0].size_bytes, identity_a.size_bytes);
}

#[cfg(unix)]
#[test]
fn full_hash_refuses_an_opened_replacement_even_after_original_path_is_restored() {
    let temp = room();
    let path = temp.path().join("recording.rzx");
    let replacement = temp.path().join("replacement.rzx");
    let held_original = temp.path().join("held-original.rzx");
    std::fs::write(&path, b"original bytes").unwrap();
    std::fs::write(&replacement, b"replacement!!!").unwrap();
    let clicked = FileFingerprint::observe(&path).unwrap();

    // Model a filesystem whose final metadata is indistinguishable from the
    // clicked stamp. The opened descriptor is the only remaining distinction.
    let observations = std::cell::Cell::new(0);
    let result = hash_full_file_sha256_inner(
        &path,
        &TrustedRoots::none(),
        None,
        Some(&clicked),
        |_| {
            observations.set(observations.get() + 1);
            Some(clicked.clone())
        },
        || {
            std::fs::rename(&path, &held_original).unwrap();
            std::fs::rename(&replacement, &path).unwrap();
        },
        || {
            std::fs::rename(&path, &replacement).unwrap();
            std::fs::rename(&held_original, &path).unwrap();
        },
    );
    assert!(matches!(result, Err(FullHashRefusal::ChangedWhileReading)));
    assert_eq!(
        observations.get(),
        1,
        "the opened-object check must refuse before hashing"
    );
    let restored = FileFingerprint::observe(&path).unwrap();
    assert_eq!(
        restored.object.unwrap().device,
        clicked.object.unwrap().device
    );
    assert_eq!(
        restored.object.unwrap().inode,
        clicked.object.unwrap().inode
    );
    assert_eq!(std::fs::read(&path).unwrap(), b"original bytes");
}

#[test]
fn archive_member_hashes_never_substitute_for_outer_file_sha256() {
    // hash_full_file_sha256 must hash the physical ZIP itself, never look
    // inside it - a ZIP containing an identical inner member as some loose
    // file must never be treated as an "exact duplicate" of that member,
    // because their outer-file SHA-256 values are never equal (the ZIP
    // carries container framing bytes the loose member does not).
    let temp = room();
    let loose = temp.path().join("game.bin");
    std::fs::write(&loose, b"the-actual-rom-bytes").unwrap();

    let zip_path = temp.path().join("game.zip");
    {
        use zip::ZipWriter;
        use zip::write::SimpleFileOptions;
        let file = std::fs::File::create(&zip_path).unwrap();
        let mut writer = ZipWriter::new(file);
        writer
            .start_file("game.bin", SimpleFileOptions::default())
            .unwrap();
        std::io::Write::write_all(&mut writer, b"the-actual-rom-bytes").unwrap();
        writer.finish().unwrap();
    }
    let trusted = trusted_for(temp.path());

    let loose_identity = hash_full_file_sha256(&loose, &trusted, None).unwrap();
    let zip_identity = hash_full_file_sha256(&zip_path, &trusted, None).unwrap();
    assert_ne!(
        loose_identity.sha256, zip_identity.sha256,
        "the ZIP's own outer-file SHA-256 must never equal its member's SHA-256"
    );
    assert!(!exact_bytes_match(&loose_identity, &zip_identity));

    let report = scan_exact_duplicates(&[loose, zip_path], &trusted, &[], &BTreeSet::new(), None);
    assert!(report.groups.is_empty(), "{:?}", report.groups);
}

#[test]
fn a_file_mutated_after_preview_blocks_apply() {
    let live = live_two_copy_group();
    let trusted_roots = TrustedRoots::from_paths([live.temp.path()]);
    let mut cache = DuplicateHashCache::new();
    let report = scan_exact_duplicates(
        &[live.retained.clone(), live.redundant.clone()],
        &trusted_roots,
        std::slice::from_ref(&live.trusted_root),
        &BTreeSet::new(),
        None,
    );
    assert_eq!(report.groups.len(), 1);
    let group = &report.groups[0];
    assert_eq!(group.readiness, GroupQuarantineReadiness::Safe);

    // The redundant copy is mutated after the scan/preview but before the
    // proposal/apply step - simulating a file changing between preview and
    // apply.
    std::fs::write(
        &live.redundant,
        b"mutated after preview, not the same bytes",
    )
    .unwrap();

    let outcome = build_exact_duplicate_group_proposals(
        group,
        &live.trusted_root,
        &mut cache,
        &trusted_roots,
        None,
    );

    assert!(
        outcome.is_err(),
        "a file that changed since preview must block the whole group, not just itself"
    );
    assert!(live.redundant.exists(), "nothing was moved");
    assert!(live.retained.exists(), "nothing was moved");
    assert_eq!(
        std::fs::read(&live.redundant).unwrap(),
        b"mutated after preview, not the same bytes"
    );
}

#[test]
fn a_retained_copy_mutated_after_preview_also_blocks_apply() {
    let live = live_two_copy_group();
    let trusted_roots = TrustedRoots::from_paths([live.temp.path()]);
    let mut cache = DuplicateHashCache::new();
    let report = scan_exact_duplicates(
        &[live.retained.clone(), live.redundant.clone()],
        &trusted_roots,
        std::slice::from_ref(&live.trusted_root),
        &BTreeSet::new(),
        None,
    );
    let group = &report.groups[0];

    // This time the *retained* ("keeper") copy is the one that changes -
    // just as unsafe to build a move plan against as the redundant side.
    std::fs::write(&live.retained, b"the keeper itself changed too").unwrap();

    let outcome = build_exact_duplicate_group_proposals(
        group,
        &live.trusted_root,
        &mut cache,
        &trusted_roots,
        None,
    );

    assert!(outcome.is_err());
    assert!(live.redundant.exists());
    assert!(live.retained.exists());
}

// --- apply_user_choice: the GUI's honest path out of RequiresUserChoice ----

#[test]
fn a_user_choice_on_an_undecided_group_becomes_safe_and_labelled_as_chosen() {
    let temp = room();
    let a = temp.path().join("aaa.bin");
    let z = temp.path().join("zzz.bin");
    std::fs::write(&a, b"tied bytes, no evidence").unwrap();
    std::fs::write(&z, b"tied bytes, no evidence").unwrap();
    let trusted = trusted_for(temp.path());
    let report = scan_exact_duplicates(
        &[a.clone(), z.clone()],
        &trusted,
        &[],
        &BTreeSet::new(),
        None,
    );
    assert_eq!(
        report.groups[0].recommendation,
        CanonicalRecommendation::RequiresUserChoice
    );

    let chosen = apply_user_choice(&report.groups[0], &z).expect("valid choice");
    assert_eq!(
        chosen.recommendation,
        CanonicalRecommendation::UserChosen(z.clone())
    );
    assert!(chosen.recommendation.reason().contains("chosen"));
    assert_eq!(chosen.redundant_paths, vec![a]);
    assert_eq!(chosen.readiness, GroupQuarantineReadiness::Safe);
}

#[test]
fn a_user_choice_naming_a_path_outside_the_group_is_refused() {
    let temp = room();
    let a = temp.path().join("aaa.bin");
    let z = temp.path().join("zzz.bin");
    let outsider = temp.path().join("not_in_group.bin");
    std::fs::write(&a, b"tied bytes, no evidence").unwrap();
    std::fs::write(&z, b"tied bytes, no evidence").unwrap();
    let trusted = trusted_for(temp.path());
    let report = scan_exact_duplicates(&[a, z], &trusted, &[], &BTreeSet::new(), None);

    let result = apply_user_choice(&report.groups[0], &outsider);
    assert!(result.is_err());
}

#[test]
fn a_user_choice_on_a_blocked_multi_file_group_stays_blocked() {
    let temp = room();
    let shared = temp.path().join("shared_track.bin");
    std::fs::write(&shared, b"shared-track-bytes").unwrap();
    let cue1 = temp.path().join("one.cue");
    std::fs::write(&cue1, "FILE \"shared_track.bin\" BINARY\n").unwrap();
    let cue2 = temp.path().join("two.cue");
    std::fs::write(&cue2, "FILE \"shared_track.bin\" BINARY\n").unwrap();
    let trusted_dir = temp.path().join("trusted");
    std::fs::create_dir_all(&trusted_dir).unwrap();
    let shared_dup = trusted_dir.join("shared_track_copy.bin");
    std::fs::write(&shared_dup, b"shared-track-bytes").unwrap();
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(
        &[shared.clone(), cue1, cue2, shared_dup.clone()],
        &trusted,
        &[trusted_dir],
        &BTreeSet::new(),
        None,
    );
    let group = report
        .groups
        .iter()
        .find(|g| g.members.iter().any(|m| m.path == shared))
        .expect("shared-track group present");
    // This group is already Blocked by multi-file protection, not merely
    // NeedsReview - a manual choice must never bypass that safety check.
    assert!(matches!(
        group.readiness,
        GroupQuarantineReadiness::Blocked(_)
    ));

    let chosen = apply_user_choice(group, &shared_dup).expect("valid choice");
    assert!(
        matches!(chosen.readiness, GroupQuarantineReadiness::Blocked(_)),
        "{:?}",
        chosen.readiness
    );
}

// --- progress and cancellation ----------------------------------------------

#[test]
fn the_scan_reports_real_phases_in_order_with_known_totals() {
    use crate::job_progress::{JobProgress, ProgressReporter};
    let temp = room();
    let mut files = Vec::new();
    for (name, body) in [("a", "same"), ("b", "same"), ("c", "different")] {
        let path = temp.path().join(name);
        std::fs::write(&path, body).unwrap();
        files.push(path);
    }
    let trusted = trusted_for(temp.path());
    let mut seen: Vec<JobProgress> = Vec::new();
    let report = {
        let mut sink = |progress| seen.push(progress);
        let mut reporter = ProgressReporter::new(&mut sink);
        scan_exact_duplicates_reporting(
            &files,
            &trusted,
            &[],
            &BTreeSet::new(),
            None,
            &mut reporter,
        )
        .unwrap()
    };
    assert_eq!(report.groups.len(), 1);
    let mut phases: Vec<&str> = seen.iter().map(|p| p.phase.as_str()).collect();
    phases.dedup();
    assert_eq!(
        phases,
        [
            "Comparing file sizes",
            "Hashing candidate files",
            "Comparing matching files",
            "Building results"
        ]
    );
    let hashing = seen
        .iter()
        .filter(|p| p.phase.starts_with("Hashing"))
        .next_back()
        .unwrap();
    // "c" has a size of its own, so it is never read.
    assert_eq!((hashing.completed, hashing.total), (2, Some(2)));
    assert_eq!(report.files_examined, 3);
    assert_eq!(report.storage.hashed_files, 2);
    let comparing = seen
        .iter()
        .filter(|p| p.phase.starts_with("Comparing"))
        .next_back()
        .unwrap();
    assert_eq!((comparing.completed, comparing.total), (2, Some(2)));
    assert!(
        seen.iter()
            .all(|p| p.total.is_none_or(|t| p.completed <= t))
    );
}

#[test]
fn a_cancelled_scan_stops_between_files_changes_nothing_and_returns_no_partial_report() {
    use crate::job_progress::ProgressReporter;
    let temp = room();
    let mut files = Vec::new();
    for index in 0..5 {
        let path = temp.path().join(format!("f{index}"));
        std::fs::write(&path, "same").unwrap();
        files.push(path);
    }
    let before: Vec<_> = files.iter().map(|p| std::fs::read(p).unwrap()).collect();
    let trusted = trusted_for(temp.path());
    let cancel = AtomicBool::new(false);
    let mut hashed_when_cancelled = 0u64;
    let result = {
        let mut sink = |progress: crate::job_progress::JobProgress| {
            if progress.phase.starts_with("Hashing") && progress.completed >= 2 {
                hashed_when_cancelled = progress.completed;
                cancel.store(true, std::sync::atomic::Ordering::Relaxed);
            }
        };
        let mut reporter = ProgressReporter::with_interval(&mut sink, std::time::Duration::ZERO);
        scan_exact_duplicates_reporting(
            &files,
            &trusted,
            &[],
            &BTreeSet::new(),
            Some(&cancel),
            &mut reporter,
        )
    };
    assert_eq!(result.unwrap_err(), ScanCancelled);
    assert!(hashed_when_cancelled < 5, "it stopped before finishing");
    let after: Vec<_> = files.iter().map(|p| std::fs::read(p).unwrap()).collect();
    assert_eq!(before, after, "scanning never writes");
    // already cancelled before it starts: no work at all
    let mut ignore = |_| {};
    let mut reporter = ProgressReporter::new(&mut ignore);
    assert_eq!(
        scan_exact_duplicates_reporting(
            &files,
            &trusted,
            &[],
            &BTreeSet::new(),
            Some(&cancel),
            &mut reporter
        )
        .unwrap_err(),
        ScanCancelled
    );
}

#[test]
fn progress_reporting_on_a_large_synthetic_scan_is_throttled_and_does_not_slow_it() {
    use crate::job_progress::{JobProgress, ProgressReporter};
    let temp = room();
    let files: Vec<_> = (0..3000)
        .map(|index| {
            let path = temp.path().join(format!("f{index}.bin"));
            std::fs::write(&path, format!("unique {index}")).unwrap();
            path
        })
        .collect();
    let trusted = trusted_for(temp.path());
    let plain_start = std::time::Instant::now();
    let plain = scan_exact_duplicates(&files, &trusted, &[], &BTreeSet::new(), None);
    let plain_time = plain_start.elapsed();
    let mut updates: Vec<JobProgress> = Vec::new();
    let start = std::time::Instant::now();
    let reported = {
        let mut sink = |progress| updates.push(progress);
        let mut reporter = ProgressReporter::new(&mut sink);
        scan_exact_duplicates_reporting(
            &files,
            &trusted,
            &[],
            &BTreeSet::new(),
            None,
            &mut reporter,
        )
        .unwrap()
    };
    let reported_time = start.elapsed();
    assert_eq!(plain.files_examined, reported.files_examined);
    assert!(
        updates.len() < 100,
        "{} updates for 3000 files",
        updates.len()
    );
    assert!(
        reported_time < plain_time * 3 + std::time::Duration::from_millis(500),
        "reporting {reported_time:?} vs plain {plain_time:?}"
    );
}

// --- Regression fixtures from the 2026-10-09 OpenROM feature-delta audit -----
//
// Unsafe behaviour prevented: a "one game, one ROM" pass that clusters files
// by a title with every `(...)`/`[...]` tag and the extension stripped. That
// makes Disc 2 a "duplicate" of Disc 1, a `.bin` a duplicate of its own
// `.cue`, and every regional or revision variant a duplicate of the first
// one, and then moves the "losers" away. Here a duplicate is only ever a
// byte-identical file; names, tags and extensions are never evidence.

/// Every file shares one clean title and is the same size, so only content
/// can tell them apart.
fn one_title_many_releases(dir: &std::path::Path) -> Vec<PathBuf> {
    let files: [(&str, &[u8]); 9] = [
        ("Game (USA) (Disc 1).bin", b"disc-one-payload"),
        ("Game (USA) (Disc 2).bin", b"disc-two-payload"),
        ("Game (USA).cue", b"FILE \"g.bin\" BIN"),
        ("Game (USA).bin", b"usa-data-payload"),
        ("Game (Europe).bin", b"eur-data-payload"),
        ("Game (Japan) [!].bin", b"jpn-data-payload"),
        ("Game (USA) (Rev 1).bin", b"usa-rev1-payload"),
        ("Game [b1].bin", b"bad-dump-payload"),
        ("Game.bin", b"untagged-payload"),
    ];
    files
        .into_iter()
        .map(|(name, bytes)| {
            assert_eq!(bytes.len(), 16, "{name}: sizes must not distinguish");
            let path = dir.join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        })
        .collect()
}

#[test]
fn regression_discs_companions_and_regional_variants_are_never_exact_duplicates() {
    let temp = room();
    let files = one_title_many_releases(temp.path());
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(&files, &trusted, &[], &BTreeSet::new(), None);

    assert!(
        report.groups.is_empty(),
        "same title, different bytes must never group: {:?}",
        report.groups
    );
    assert!(report.excluded.is_empty(), "{:?}", report.excluded);
    assert_eq!(report.files_examined, files.len());
    assert_eq!(report.total_reclaimable_bytes(), 0);
    // Nothing was moved, renamed or collected into a "duplicates" folder.
    for file in &files {
        assert!(file.is_file(), "{} must stay in place", file.display());
    }
    assert_eq!(
        std::fs::read_dir(temp.path()).unwrap().count(),
        files.len(),
        "the scan created nothing"
    );
}

/// The converse must also hold, or the test above would pass for a scanner
/// that never groups anything: a genuine byte-identical copy is still found,
/// and it is the *only* thing found among the look-alike names.
#[test]
fn regression_only_the_byte_identical_copy_groups_among_look_alike_names() {
    let temp = room();
    let mut files = one_title_many_releases(temp.path());
    let copy = temp.path().join("Totally Different Name (World).rom");
    std::fs::write(&copy, b"disc-two-payload").unwrap();
    files.push(copy.clone());
    let trusted = trusted_for(temp.path());

    let report = scan_exact_duplicates(&files, &trusted, &[], &BTreeSet::new(), None);

    assert_eq!(report.groups.len(), 1, "{:?}", report.groups);
    let mut members: Vec<_> = report.groups[0]
        .members
        .iter()
        .map(|member| member.path.clone())
        .collect();
    members.sort();
    let mut expected = vec![temp.path().join("Game (USA) (Disc 2).bin"), copy];
    expected.sort();
    assert_eq!(members, expected, "grouped by bytes, not by name");
}

// --- PROJECT JANUS J1 --------------------------------------------------------

fn scan(files: &[PathBuf], root: &Path) -> ExactDuplicateScanReport {
    scan_exact_duplicates(files, &trusted_for(root), &[], &BTreeSet::new(), None)
}

fn put(root: &Path, name: &str, body: &[u8]) -> PathBuf {
    let path = root.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, body).unwrap();
    path
}

#[test]
fn only_same_size_files_with_equal_samples_are_read_completely() {
    let temp = room();
    let big = 600 * 1024;
    let mut other = vec![1_u8; big];
    other[big / 2 + 100] = 2;
    let mut sneaky = vec![1_u8; big];
    sneaky[10] = 9; // same size, same middle sample, different content
    let files = [
        put(temp.path(), "a", &vec![1_u8; big]),
        put(temp.path(), "b", &vec![1_u8; big]),
        put(temp.path(), "other", &other),
        put(temp.path(), "sneaky", &sneaky),
        put(temp.path(), "alone", &vec![1_u8; big + 1]),
        put(temp.path(), "empty1", b""),
        put(temp.path(), "empty2", b""),
    ];
    let report = scan(&files, temp.path());
    assert_eq!(report.groups.len(), 1);
    assert_eq!(
        report.groups[0]
            .members
            .iter()
            .map(|member| member.path.clone())
            .collect::<Vec<_>>(),
        files[..2].to_vec()
    );
    assert_eq!(report.files_examined, 7);
    assert_eq!(report.storage.same_size_files, 4);
    assert_eq!(report.storage.hashed_files, 3, "\"other\" was ruled out");
    assert_eq!(report.storage.hashed_bytes, 3 * big as u64);
}

#[test]
fn links_are_not_second_copies() {
    let temp = room();
    let a = put(temp.path(), "a.bin", &[7; 8192]);
    let hard = temp.path().join("hard.bin");
    std::fs::hard_link(&a, &hard).unwrap();
    let soft = temp.path().join("soft.bin");
    std::os::unix::fs::symlink(&a, &soft).unwrap();
    let report = scan(&[a.clone(), hard.clone(), soft.clone()], temp.path());
    assert!(report.groups.is_empty(), "one file on disk, three names");
    assert_eq!((report.storage.hard_links, report.storage.symlinks), (1, 1));

    // With one real second copy: only that one is redundant, and a name that
    // a link points at is never the one that moves.
    let b = put(temp.path(), "b.bin", &[7; 8192]);
    let report = scan(
        &[a.clone(), hard.clone(), soft.clone(), b.clone()],
        temp.path(),
    );
    let group = &report.groups[0];
    assert_eq!(group.redundant_bytes(), 8192);
    let keep_a = apply_user_choice(group, &a).unwrap();
    assert_eq!(keep_a.redundant_paths, std::slice::from_ref(&b));
    assert_eq!(keep_a.readiness, GroupQuarantineReadiness::Safe);
    assert_eq!(keep_a.recoverable_bytes, 8192);
    let keep_b = apply_user_choice(group, &b).unwrap();
    assert!(
        matches!(&keep_b.readiness, GroupQuarantineReadiness::Blocked(why) if why.contains("link")),
        "{:?}",
        keep_b.readiness
    );
}

#[test]
fn choosing_a_keeper_never_moves_part_of_a_disc_set_even_one_outside_the_library() {
    let temp = room();
    let track = put(temp.path(), "set/Game.bin", b"track-bytes");
    // The CUE is on disk but is not a library candidate.
    put(temp.path(), "set/Game.cue", b"FILE \"Game.bin\" BINARY\n");
    let stray = put(temp.path(), "stray/Game.bin", b"track-bytes");
    let report = scan(&[track.clone(), stray.clone()], temp.path());
    let group = &report.groups[0];
    let wrong = apply_user_choice(group, &stray).unwrap();
    assert!(
        matches!(&wrong.readiness, GroupQuarantineReadiness::Blocked(why) if why.contains("disc set")),
        "{:?}",
        wrong.readiness
    );
    let right = recommend_keeper(group, &BTreeSet::new(), true);
    assert_eq!(right.recommendation.retained_path(), Some(track.as_path()));
    assert_eq!(right.readiness, GroupQuarantineReadiness::Safe);

    // A set that starts to depend on the stray copy after the scan is noticed.
    put(temp.path(), "stray/New.cue", b"FILE \"Game.bin\" BINARY\n");
    let error = build_exact_duplicate_group_proposals(
        &right,
        temp.path(),
        &mut DuplicateHashCache::new(),
        &trusted_for(temp.path()),
        None,
    )
    .unwrap_err();
    assert!(error.contains("disc set"), "{error}");

    // Two copies that both belong to sets: no choice is ever offered.
    let report = scan(&[track, stray], temp.path());
    let both = recommend_keeper(&report.groups[0], &BTreeSet::new(), true);
    assert!(matches!(
        both.readiness,
        GroupQuarantineReadiness::Blocked(_)
    ));
}

#[test]
fn identical_playlists_and_ccd_images_are_set_members() {
    let temp = room();
    let one = put(temp.path(), "a/Game.m3u", b"Game (Disc 1).chd\n");
    let two = put(temp.path(), "b/Game.m3u", b"Game (Disc 1).chd\n");
    let img = put(temp.path(), "c/Game.img", b"image");
    put(temp.path(), "c/Game.ccd", b"[CloneCD]");
    let loose = put(temp.path(), "d/Game.img", b"image");
    let report = scan(&[one, two, img.clone(), loose], temp.path());
    for group in &report.groups {
        let advised = recommend_keeper(group, &BTreeSet::new(), true);
        if group.size_bytes == 5 {
            assert_eq!(advised.recommendation.retained_path(), Some(img.as_path()));
        } else {
            assert!(matches!(
                advised.readiness,
                GroupQuarantineReadiness::Blocked(_)
            ));
        }
    }
    assert_eq!(report.groups.len(), 2);
}

#[test]
fn a_keeper_is_suggested_only_from_agreeing_evidence() {
    let temp = room();
    let original = put(temp.path(), "Game (USA).z64", b"rom");
    let copy = put(temp.path(), "Game (USA) (copy 1).z64", b"rom");
    let group = scan(&[original.clone(), copy.clone()], temp.path())
        .groups
        .remove(0);
    let none = BTreeSet::new();
    let advised = recommend_keeper(&group, &none, true);
    assert_eq!(
        advised.recommendation.retained_path(),
        Some(original.as_path())
    );
    assert_eq!(advised.redundant_paths, std::slice::from_ref(&copy));
    // Verified copy agrees, then disagrees.
    let verified = BTreeSet::from([original.clone()]);
    assert!(
        recommend_keeper(&group, &verified, true)
            .recommendation
            .retained_path()
            .is_some()
    );
    let verified = BTreeSet::from([copy.clone()]);
    assert!(
        recommend_keeper(&group, &verified, true)
            .recommendation
            .retained_path()
            .is_none()
    );
    // Two systems: the person decides.
    assert!(
        recommend_keeper(&group, &none, false)
            .recommendation
            .retained_path()
            .is_none()
    );
    // The person may override the suggestion.
    let chosen = apply_user_choice(&advised, &copy).unwrap();
    assert_eq!(chosen.redundant_paths, std::slice::from_ref(&original));
    assert_eq!(
        chosen.recommendation,
        CanonicalRecommendation::UserChosen(copy)
    );

    // A protected group stays protected whatever is chosen.
    let mut arcade = group.clone();
    protect_group(&mut arcade, "arcade");
    assert!(matches!(
        apply_user_choice(&arcade, &original).unwrap().readiness,
        GroupQuarantineReadiness::Blocked(_)
    ));
    assert!(
        recommend_keeper(&arcade, &none, true)
            .recommendation
            .retained_path()
            .is_none()
    );
}

#[test]
fn regions_revisions_and_translations_with_equal_bytes_get_no_suggestion() {
    let temp = room();
    for (index, (left, right)) in [
        ("Game (USA).bin", "Game (Europe).bin"),
        ("Game (USA).bin", "Game (USA) (Rev 1).bin"),
        ("Game (Japan).bin", "Game (Japan) [T-En].bin"),
        ("Game (Disc 1).bin", "Game (Disc 2).bin"),
        ("Game (1991).bin", "Game.bin"),
    ]
    .into_iter()
    .enumerate()
    {
        let root = temp.path().join(index.to_string());
        let a = put(&root, left, b"same bytes");
        let b = put(&root, right, b"same bytes");
        let group = scan(&[a.clone(), b], &root).groups.remove(0);
        assert!(!members_share_one_name(&group), "{left} / {right}");
        let verified = BTreeSet::from([a]);
        assert!(
            recommend_keeper(&group, &verified, true)
                .recommendation
                .retained_path()
                .is_none(),
            "{left} / {right}"
        );
    }
    for name in [
        "Game (copy)",
        "Game (copy 12)",
        "Game - Copy",
        "Game - Copy (2)",
        "Game (1)",
        "Game(2)",
    ] {
        assert_eq!(without_copy_marker(name), Some("Game"), "{name}");
    }
    assert_eq!(without_copy_marker("Game (Disc 1)"), None);
    assert_eq!(without_copy_marker("(1)"), None);
}

#[test]
fn a_keeper_on_weaker_storage_never_replaces_a_local_copy() {
    let temp = room();
    let here = put(temp.path(), "here/Game.bin", b"rom");
    let far = put(temp.path(), "far/Game.bin", b"rom");
    let mut group = scan(&[here.clone(), far.clone()], temp.path())
        .groups
        .remove(0);
    for class in [
        StorageClass::Network,
        StorageClass::Virtual,
        StorageClass::Unknown,
    ] {
        for member in &mut group.members {
            if member.path == far {
                member.storage.class = class;
            }
        }
        let advised = recommend_keeper(&group, &BTreeSet::from([far.clone()]), true);
        assert_ne!(advised.recommendation.retained_path(), Some(far.as_path()));
        let forced = apply_user_choice(&group, &far).unwrap();
        assert!(
            matches!(forced.readiness, GroupQuarantineReadiness::Blocked(_)),
            "{class:?}"
        );
    }
}

#[test]
fn a_keeper_that_disappeared_or_changed_stops_the_whole_group() {
    let temp = room();
    let keep = put(temp.path(), "Game.z64", b"rom!");
    let copy = put(temp.path(), "Game (copy 1).z64", b"rom!");
    let group = scan(&[keep.clone(), copy.clone()], temp.path())
        .groups
        .remove(0);
    let advised = recommend_keeper(&group, &BTreeSet::new(), true);
    let attempt = || {
        build_exact_duplicate_group_proposals(
            &advised,
            temp.path(),
            &mut DuplicateHashCache::new(),
            &trusted_for(temp.path()),
            None,
        )
    };
    assert_eq!(attempt().unwrap().len(), 1);
    std::fs::write(&keep, b"mod!").unwrap();
    assert!(attempt().is_err(), "changed content, same size");
    std::fs::remove_file(&keep).unwrap();
    assert!(attempt().unwrap_err().contains("copy to keep"));
    std::os::unix::fs::symlink(&copy, &keep).unwrap();
    assert!(attempt().unwrap_err().contains("symlink"));
    assert!(copy.is_file());
}

#[test]
fn a_link_the_library_does_not_list_still_protects_its_target() {
    let temp = room();
    let original = put(temp.path(), "Game.z64", b"rom");
    let copy = put(temp.path(), "Game (copy 1).z64", b"rom");
    let group = scan(&[original.clone(), copy.clone()], temp.path())
        .groups
        .remove(0);
    let advised = recommend_keeper(&group, &BTreeSet::new(), true);
    assert_eq!(advised.redundant_paths, std::slice::from_ref(&copy));

    // A relative link appears beside them, unknown to the library.
    std::os::unix::fs::symlink("./Game (copy 1).z64", temp.path().join("link")).unwrap();
    let error = build_exact_duplicate_group_proposals(
        &advised,
        temp.path(),
        &mut DuplicateHashCache::new(),
        &trusted_for(temp.path()),
        None,
    )
    .unwrap_err();
    assert!(error.contains("link"), "{error}");
    let group = scan(&[original.clone(), copy], temp.path())
        .groups
        .remove(0);
    assert!(
        recommend_keeper(&group, &BTreeSet::new(), true)
            .recommendation
            .retained_path()
            .is_none(),
        "the link and the copy marker disagree"
    );
    assert!(matches!(
        apply_user_choice(&group, &original).unwrap().readiness,
        GroupQuarantineReadiness::Blocked(_)
    ));
}

fn mounted(root: &Path, extra: &str) -> StorageMap {
    use std::os::unix::fs::MetadataExt;
    let dev = std::fs::metadata(root).unwrap().dev();
    StorageMap::from_mountinfo(&format!(
        "1 0 {}:{} / / rw - ext4 /dev/x rw\n{extra}",
        libc::major(dev),
        libc::minor(dev)
    ))
}

fn scan_mounted(map: &StorageMap, files: &[PathBuf], root: &Path) -> ExactDuplicateScanReport {
    let mut ignore = |_: crate::job_progress::JobProgress| {};
    scan_on(
        map,
        files,
        files,
        &trusted_for(root),
        &[],
        &BTreeSet::new(),
        None,
        &mut crate::job_progress::ProgressReporter::new(&mut ignore),
    )
    .unwrap()
}

#[test]
fn remote_and_pooled_files_are_never_read_by_a_scan() {
    for kind in ["fuse.rclone", "fuse.mergerfs", "fuse", "fuse.glusterfs"] {
        let temp = room();
        let local = put(temp.path(), "local/Game.z64", b"rom");
        let remote = put(temp.path(), "pool/Game.z64", b"rom");
        let mount = format!(
            "2 1 0:9 / {} rw - {kind} r: rw\n",
            temp.path().join("pool").display()
        );
        let report = scan_mounted(&mounted(temp.path(), &mount), &[local, remote], temp.path());
        assert!(report.groups.is_empty(), "{kind}");
        assert_eq!(report.storage.hashed_files, 0, "{kind}");
        assert_eq!(report.storage.skipped_remote, 1, "{kind}");
    }
}

#[test]
fn a_mount_that_appears_or_a_weaker_keeper_is_refused_at_proposal_time() {
    let temp = room();
    let keep = put(temp.path(), "keep/Game.z64", b"rom");
    let copy = put(temp.path(), "copy/Game.z64", b"rom");
    let plain = mounted(temp.path(), "");
    let group = scan_mounted(&plain, &[keep.clone(), copy.clone()], temp.path())
        .groups
        .remove(0);
    let chosen = apply_user_choice(&group, &keep).unwrap();
    let propose = |map: &StorageMap| {
        proposals_on(
            map,
            &chosen,
            temp.path(),
            (&[], &[]),
            &mut DuplicateHashCache::new(),
            &trusted_for(temp.path()),
            None,
        )
    };
    assert_eq!(propose(&plain).unwrap().len(), 1);
    let at = |folder: &str, kind: &str| {
        mounted(
            temp.path(),
            &format!(
                "2 1 0:9 / {} rw - {kind} x rw\n",
                temp.path().join(folder).display()
            ),
        )
    };
    for map in [
        at("keep", "fuse.rclone"),
        at("copy", "fuse.rclone"),
        at("keep", "nfs4"),
    ] {
        assert!(propose(&map).is_err());
    }
    assert!(propose(&StorageMap::default()).is_err(), "no mount table");
    assert!(copy.is_file());
}

#[test]
fn the_move_itself_refuses_a_keeper_that_is_gone_or_linked() {
    let temp = room();
    let keep = put(temp.path(), "Game.z64", b"rom");
    let copy = put(temp.path(), "Game (copy 1).z64", b"rom");
    let map = StorageMap::load();
    check_keeper_before_move(&map, &keep, &copy).unwrap();
    std::fs::remove_file(&keep).unwrap();
    std::fs::hard_link(&copy, &keep).unwrap();
    assert!(
        check_keeper_before_move(&map, &keep, &copy)
            .unwrap_err()
            .contains("hard link")
    );
}

#[test]
fn a_scan_made_choice_never_moves_a_file_a_link_points_at() {
    let temp = room();
    let trusted_dir = temp.path().join("trusted");
    let keep = put(temp.path(), "trusted/Game.z64", b"rom");
    let copy = put(temp.path(), "other/Game.z64", b"rom");
    let link = temp.path().join("far/away/deep/L.z64");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&copy, &link).unwrap();
    let run = |files: &[PathBuf]| {
        scan_exact_duplicates(
            files,
            &trusted_for(temp.path()),
            std::slice::from_ref(&trusted_dir),
            &BTreeSet::new(),
            None,
        )
        .groups
        .remove(0)
        .readiness
    };
    assert_eq!(
        run(&[keep.clone(), copy.clone()]),
        GroupQuarantineReadiness::Safe
    );
    assert!(matches!(
        run(&[keep, copy, link]),
        GroupQuarantineReadiness::Blocked(_)
    ));
}

#[test]
fn a_set_with_a_sheet_that_cannot_be_read_is_never_split() {
    for (name, body) in [
        ("Game.m3u", &b"caf\xe9 disc.chd\n"[..]),
        (
            "Game.cue",
            b"FILE \"gone.bin\" BINARY\nFILE \"Disc 1.chd\" BINARY\n",
        ),
    ] {
        let temp = room();
        let in_set = put(temp.path(), "a/Disc 1.chd", b"disc");
        let other = put(temp.path(), "b/Disc 1.chd", b"disc");
        let before = scan(&[in_set.clone(), other.clone()], temp.path())
            .groups
            .remove(0);
        let chosen = apply_user_choice(&before, &other).unwrap();
        assert_eq!(chosen.readiness, GroupQuarantineReadiness::Safe);
        put(temp.path(), &format!("a/{name}"), body);
        let error = build_exact_duplicate_group_proposals(
            &chosen,
            temp.path(),
            &mut DuplicateHashCache::new(),
            &trusted_for(temp.path()),
            None,
        )
        .unwrap_err();
        assert!(error.contains("disc set"), "{error}");
        let now = scan(&[in_set, other.clone()], temp.path()).groups.remove(0);
        assert!(matches!(
            apply_user_choice(&now, &other).unwrap().readiness,
            GroupQuarantineReadiness::Blocked(_)
        ));
    }
}

#[test]
fn a_sheet_beside_another_matched_file_is_read_again_before_a_move() {
    let temp = room();
    let keep = put(temp.path(), "keep/B.chd", b"disc two");
    let copy = put(temp.path(), "psx/Game (Disc 2)/B.chd", b"disc two");
    let other = put(temp.path(), "psx/Game (Disc 1)/A.chd", b"one");
    let group = scan(&[keep.clone(), copy.clone()], temp.path())
        .groups
        .remove(0);
    let chosen = apply_user_choice(&group, &keep).unwrap();
    let propose = |nearby: &[std::path::PathBuf]| {
        build_exact_duplicate_group_proposals_in(
            &chosen,
            temp.path(),
            &[],
            nearby,
            &mut DuplicateHashCache::new(),
            &trusted_for(temp.path()),
            None,
        )
    };
    assert!(propose(std::slice::from_ref(&other)).is_ok());
    put(
        temp.path(),
        "psx/Game (Disc 1)/Game.m3u",
        b"A.chd\n../Game (Disc 2)/B.chd\n",
    );
    let error = propose(&[other]).unwrap_err();
    assert!(error.contains("Game.m3u"), "{error}");
    assert!(copy.is_file());
}

#[test]
fn a_hard_linked_match_is_kept_among_the_places_to_read_again() {
    let temp = room();
    let a = put(temp.path(), "x/one/A.chd", b"one");
    let hard = temp.path().join("downloads-A.chd");
    std::fs::hard_link(&a, &hard).unwrap();
    let report = scan(&[a.clone(), hard.clone()], temp.path());
    assert!(report.groups.is_empty());
    assert_eq!(
        report.matched.iter().collect::<BTreeSet<_>>(),
        BTreeSet::from([&a, &hard])
    );
}

// ---------------------------------------------------------------------------
// Copies known from saved checksums, and a check of some files only
// ---------------------------------------------------------------------------

#[test]
fn saved_checksums_list_groups_that_cannot_move_until_they_are_compared() {
    let temp = room();
    let one = put(temp.path(), "Game (World).gb", b"cartridge");
    let two = put(temp.path(), "Game.gb", b"cartridge");
    let changed = put(temp.path(), "Game old.gb", b"another size");
    let files = [one.clone(), two.clone(), changed.clone()];
    let saved = [SavedCopies {
        checksum: "abc".into(),
        paths: files.to_vec(),
    }];
    let mut ignore = |_| {};
    let listed = list_saved_duplicates(
        &saved,
        &files,
        None,
        &mut crate::job_progress::ProgressReporter::new(&mut ignore),
    )
    .unwrap();
    assert_eq!(listed.groups.len(), 1);
    assert_eq!(listed.storage.hashed_files, 0, "no file is read");
    let group = &listed.groups[0];
    assert!(group.known_by_saved_checksum());
    assert!(group.members.iter().all(|member| member.path != changed));
    let chosen = apply_user_choice(group, &one).unwrap();
    assert_eq!(chosen.readiness, GroupQuarantineReadiness::Safe);
    let refused = build_exact_duplicate_group_proposals(
        &chosen,
        temp.path(),
        &mut DuplicateHashCache::new(),
        &trusted_for(temp.path()),
        None,
    );
    assert!(refused.unwrap_err().contains("not been compared again"));
}

#[test]
fn a_check_of_some_files_still_sees_what_the_rest_of_the_library_links_to() {
    let temp = room();
    let one = put(temp.path(), "a/Game.gb", b"cartridge");
    let two = put(temp.path(), "b/Game.gb", b"cartridge");
    let link = temp.path().join("far/away/Game.gb");
    std::fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&two, &link).unwrap();
    let mut ignore = |_| {};
    let report = scan_exact_duplicates_among(
        &[one.clone(), two.clone()],
        &[one, two.clone(), link],
        &trusted_for(temp.path()),
        None,
        &mut crate::job_progress::ProgressReporter::new(&mut ignore),
    )
    .unwrap();
    let linked = report.groups[0].members.iter().find(|m| m.path == two);
    assert!(linked.unwrap().linked_from.is_some());
    let advised = recommend_keeper(&report.groups[0], &BTreeSet::new(), true);
    assert_eq!(advised.recommendation.retained_path(), Some(two.as_path()));
}

#[test]
fn the_copy_with_its_catalogue_name_is_suggested_although_the_others_have_other_names() {
    let temp = room();
    let right = put(temp.path(), "Game (World).gb", b"cartridge");
    let other = put(temp.path(), "GAME1.gb", b"cartridge");
    let report = scan(&[right.clone(), other.clone()], temp.path());
    let both = BTreeSet::from([right.clone(), other.clone()]);
    let named = BTreeSet::from([right.clone()]);
    let advised = recommend_named_keeper(&report.groups[0], &both, &named, true);
    assert_eq!(
        advised.recommendation.retained_path(),
        Some(right.as_path())
    );
    assert!(advised.recommendation.reason().contains("catalogue"));
    assert_eq!(advised.redundant_paths, [other.clone()]);
    // Nothing singles one out: no name, or two right ones, or two systems.
    for (named, same_system) in [
        (BTreeSet::new(), true),
        (both.clone(), true),
        (named, false),
    ] {
        let none = recommend_named_keeper(&report.groups[0], &both, &named, same_system);
        assert_eq!(none.recommendation.retained_path(), None);
    }
    // Something depends on the other one: no suggestion against it.
    let mut needed = report.groups[0].clone();
    for member in &mut needed.members {
        if member.path == other {
            member.own_saves = 1;
        }
    }
    let none = recommend_named_keeper(&needed, &both, &BTreeSet::from([right]), true);
    assert_eq!(none.recommendation.retained_path(), None);
}
