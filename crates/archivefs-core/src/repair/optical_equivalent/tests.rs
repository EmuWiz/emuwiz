use std::sync::atomic::AtomicBool;

use tempfile::tempdir;

use super::*;
use crate::chd_logical_media::{MODE1_USER_DATA_OFFSET, RAW_SECTOR_BYTES};
use crate::safe_read::TrustedRoots;

fn sector(value: u8) -> Vec<u8> {
    let mut bytes = vec![0u8; RAW_SECTOR_BYTES];
    bytes[..12].copy_from_slice(&crate::raw_cd_sector::SYNC_PATTERN);
    bytes[15] = 1;
    bytes[MODE1_USER_DATA_OFFSET..MODE1_USER_DATA_OFFSET + 2048].fill(value);
    bytes
}

fn chd_for(sectors: &[Vec<u8>]) -> Vec<u8> {
    let unit = RAW_SECTOR_BYTES as u32;
    let hunk = unit * sectors.len() as u32;
    let payload = format!(
        "TRACK:1 TYPE:MODE1_RAW SUBTYPE:NONE FRAMES:{} PREGAP:0 PGTYPE:NONE PGSUB:NONE POSTGAP:0",
        sectors.len()
    );
    let meta_offset = 124u64;
    let map_offset = meta_offset + 16 + payload.len() as u64;
    let data_offset = (map_offset + 4).div_ceil(hunk as u64) * hunk as u64;
    let mut chd = vec![0u8; data_offset as usize];
    chd[..8].copy_from_slice(b"MComprHD");
    chd[8..12].copy_from_slice(&124u32.to_be_bytes());
    chd[12..16].copy_from_slice(&5u32.to_be_bytes());
    chd[32..40].copy_from_slice(&(hunk as u64).to_be_bytes());
    chd[40..48].copy_from_slice(&map_offset.to_be_bytes());
    chd[48..56].copy_from_slice(&meta_offset.to_be_bytes());
    chd[56..60].copy_from_slice(&hunk.to_be_bytes());
    chd[60..64].copy_from_slice(&unit.to_be_bytes());
    let p = meta_offset as usize;
    chd[p..p + 4].copy_from_slice(b"CHT2");
    chd[p + 5..p + 8].copy_from_slice(&(payload.len() as u32).to_be_bytes()[1..]);
    chd[p + 16..p + 16 + payload.len()].copy_from_slice(payload.as_bytes());
    chd[map_offset as usize..map_offset as usize + 4]
        .copy_from_slice(&(data_offset / hunk as u64).to_be_bytes()[4..]);
    for raw in sectors {
        chd.extend_from_slice(raw);
    }
    chd
}

#[test]
fn matching_cue_bin_and_chd_form_one_group_with_atomic_cue_bin_members() {
    let dir = tempdir().unwrap();
    let cue = dir.path().join("Disc ü.cue");
    let bin = dir.path().join("Track ü.bin");
    let chd = dir.path().join("Disc.chd");
    let payload = [0x11u8; 2048 * 2];
    std::fs::write(&bin, payload).unwrap();
    std::fs::write(
        &cue,
        "FILE \"Track ü.bin\" BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\n",
    )
    .unwrap();
    std::fs::write(&chd, chd_for(&[sector(0x11), sector(0x11)])).unwrap();
    let trusted = TrustedRoots::from_paths([dir.path()]);
    let report = scan_optical_equivalent_duplicates(
        &[cue.clone(), bin.clone(), chd.clone()],
        &trusted,
        None,
    );
    assert_eq!(report.groups.len(), 1);
    let group = &report.groups[0];
    assert_eq!(group.preferred, chd);
    assert_eq!(group.quarantine_candidates, vec![cue, bin]);
    assert_eq!(
        group.projected_savings,
        std::fs::metadata(group.cue_bin.files[0].path.clone())
            .unwrap()
            .len()
            + std::fs::metadata(group.cue_bin.files[1].path.clone())
                .unwrap()
                .len()
    );
}

#[test]
fn unsupported_and_malformed_optical_candidates_are_excluded() {
    let dir = tempdir().unwrap();
    let cue = dir.path().join("bad.cue");
    std::fs::write(
        &cue,
        "FILE \"missing.bin\" BINARY\nTRACK 01 MODE1/2352\nINDEX 01 00:00:00\n",
    )
    .unwrap();
    let chd = dir.path().join("bad.chd");
    std::fs::write(&chd, b"not a chd").unwrap();
    let report = scan_optical_equivalent_duplicates(
        &[cue.clone(), chd.clone()],
        &TrustedRoots::from_paths([dir.path()]),
        None,
    );
    assert!(report.groups.is_empty());
    assert_eq!(report.excluded.len(), 2);
}

#[test]
fn a_refused_disc_is_sorted_as_not_supported_unreadable_or_not_a_chd() {
    use crate::optical_fingerprint::OpticalExclusionKind;
    let dir = tempdir().unwrap();
    // A data track followed by an audio track: a real disc form, not damage.
    let mixed = dir.path().join("mixed.cue");
    std::fs::write(dir.path().join("mixed.bin"), vec![0x22u8; 2048 + 2352]).unwrap();
    std::fs::write(
        &mixed,
        "FILE \"mixed.bin\" BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\nTRACK 02 AUDIO\nINDEX 01 00:00:01\n",
    )
    .unwrap();
    // The sheet names a file that is not there.
    let missing = dir.path().join("missing.cue");
    std::fs::write(
        &missing,
        "FILE \"gone.bin\" BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\n",
    )
    .unwrap();
    // Named .chd, filled with zeros like an unfinished download.
    let zeros = dir.path().join("zeros.chd");
    std::fs::write(&zeros, [0u8; 4096]).unwrap();
    // A CHD cut off inside its header.
    let cut = dir.path().join("cut.chd");
    std::fs::write(&cut, b"MComprHD").unwrap();
    let report = scan_optical_equivalent_duplicates(
        &[mixed.clone(), missing.clone(), zeros.clone(), cut.clone()],
        &TrustedRoots::from_paths([dir.path()]),
        None,
    );
    assert!(report.groups.is_empty());
    let kind_of = |path: &std::path::Path| {
        let found = report
            .excluded
            .iter()
            .find(|excluded| excluded.path == path)
            .unwrap_or_else(|| panic!("{} was not reported", path.display()));
        assert!(!found.plain_reason.is_empty());
        (found.kind, found.plain_reason.clone())
    };
    let (kind, words) = kind_of(&mixed);
    assert_eq!(
        kind,
        OpticalExclusionKind::NotSupportedForComparison,
        "{words}"
    );
    assert!(words.contains("cannot compare yet"), "{words}");
    assert_eq!(kind_of(&missing).0, OpticalExclusionKind::CouldNotBeRead);
    let (kind, words) = kind_of(&zeros);
    assert_eq!(kind, OpticalExclusionKind::NotAChdFile, "{words}");
    assert!(!words.contains("magic"), "{words}");
    assert_eq!(kind_of(&cut).0, OpticalExclusionKind::CouldNotBeRead);
}

#[test]
fn stale_or_missing_cue_bin_is_refused_before_any_move() {
    let dir = tempdir().unwrap();
    let cue = dir.path().join("disc.cue");
    let bin = dir.path().join("track.bin");
    let chd = dir.path().join("disc.chd");
    std::fs::write(&bin, [0x11u8; 2048]).unwrap();
    std::fs::write(
        &cue,
        "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\n",
    )
    .unwrap();
    std::fs::write(&chd, chd_for(&[sector(0x11)])).unwrap();
    let trusted = TrustedRoots::from_paths([dir.path()]);
    let group = scan_optical_equivalent_duplicates(&[cue.clone(), chd.clone()], &trusted, None)
        .groups
        .remove(0);
    std::fs::remove_file(&bin).unwrap();
    let result = apply_optical_equivalent_group(
        &group,
        dir.path(),
        trusted,
        &dir.path().join("journal"),
        &AtomicBool::new(false),
    );
    assert!(matches!(
        result,
        Err(RepairExecutionError::StaleSource { .. })
    ));
    assert!(cue.exists());
}

#[test]
fn apply_quarantines_cue_and_bin_together_and_rolls_back() {
    let dir = tempdir().unwrap();
    let cue = dir.path().join("disc.cue");
    let bin = dir.path().join("track.bin");
    let chd = dir.path().join("disc.chd");
    std::fs::write(&bin, [0x11u8; 2048]).unwrap();
    std::fs::write(
        &cue,
        "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\n",
    )
    .unwrap();
    std::fs::write(&chd, chd_for(&[sector(0x11)])).unwrap();
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let trusted = TrustedRoots::from_paths([dir.path()]);
    let group = scan_optical_equivalent_duplicates(&[cue.clone(), chd.clone()], &trusted, None)
        .groups
        .into_iter()
        .next()
        .unwrap();
    let cancel = AtomicBool::new(false);
    let mut result =
        apply_optical_equivalent_group(&group, dir.path(), trusted, &journal, &cancel).unwrap();
    assert!(!cue.exists());
    assert!(!bin.exists());
    assert!(chd.exists());
    rollback_optical_equivalent_group(&mut result.transaction, &journal, &cancel).unwrap();
    assert!(cue.exists());
    assert!(bin.exists());
}

fn scan_single_track(cue_text: &str, bin_bytes: &[u8], chd_sectors: &[Vec<u8>]) -> usize {
    let dir = tempdir().unwrap();
    let cue = dir.path().join("disc.cue");
    let bin = dir.path().join("track.bin");
    let chd = dir.path().join("disc.chd");
    std::fs::write(&bin, bin_bytes).unwrap();
    std::fs::write(&cue, cue_text).unwrap();
    std::fs::write(&chd, chd_for(chd_sectors)).unwrap();
    let report = scan_optical_equivalent_duplicates(
        &[cue, chd],
        &TrustedRoots::from_paths([dir.path()]),
        None,
    );
    report.groups.len()
}

#[test]
fn stored_index_00_pregap_is_not_equivalent_to_a_program_only_chd() {
    // BIN = 2 pregap sectors (0x22) + 2 program sectors (0x11); the CHD holds only the program.
    let mut bin = vec![0x22u8; 2048 * 2];
    bin.extend_from_slice(&[0x11u8; 2048 * 2]);
    let groups = scan_single_track(
        "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2048\nINDEX 00 00:00:00\nINDEX 01 00:00:02\n",
        &bin,
        &[sector(0x11), sector(0x11)],
    );
    assert_eq!(
        groups, 0,
        "stored pregap must block quarantine of the CUE/BIN"
    );
}

#[test]
fn requested_pregap_and_postgap_and_unaccounted_leading_sectors_block_equivalence() {
    let program = [0x11u8; 2048 * 2];
    let chd = [sector(0x11), sector(0x11)];
    for text in [
        "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2048\nPREGAP 00:02:00\nINDEX 01 00:00:00\n",
        "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\nPOSTGAP 00:02:00\n",
        "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\nINDEX 02 00:00:01\n",
    ] {
        assert_eq!(scan_single_track(text, &program, &chd), 0, "{text}");
    }
    // Control: the same payload without any gap declaration still groups.
    assert_eq!(
        scan_single_track(
            "FILE \"track.bin\" BINARY\nTRACK 01 MODE1/2048\nINDEX 01 00:00:00\n",
            &program,
            &chd
        ),
        1
    );
}

#[test]
fn job10_optical_ids_separate_crc_collisions_and_full_content_identities() {
    let a = Path::new("roms/96b47251062a0edc.bin");
    let b = Path::new("roms/b78b2442aae112bc.bin");
    assert_eq!(
        crate::identity_source::hashing::Crc32::of(a.to_str().unwrap().as_bytes()),
        crate::identity_source::hashing::Crc32::of(b.to_str().unwrap().as_bytes())
    );
    let content = "a".repeat(64);
    let first = optical_proposal_id(&content, a).unwrap();
    assert_ne!(first, optical_proposal_id(&content, b).unwrap());
    assert_eq!(first, optical_proposal_id(&content, a).unwrap());
    assert_ne!(
        first,
        optical_proposal_id(&format!("{}b", "a".repeat(63)), a).unwrap()
    );
    let long = PathBuf::from("deep/".repeat(500)).join("track.bin");
    assert!(optical_proposal_id(&content, &long).unwrap().as_str().len() <= 128);
}

// ---- Discs with more than one track (compared track by track) ----

/// One of the synthetic CHDs made with chdman (see
/// `tests/fixtures/chd_cdrom/README.md`), copied beside the test's sheets.
fn chdman_fixture(name: &str, into: &Path) -> PathBuf {
    let to = into.join(name);
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/chd_cdrom")
            .join(name),
        &to,
    )
    .unwrap();
    to
}

/// A raw MODE1 track as those fixtures were made from: sector `k` with a sync
/// pattern, MSF `00:02:frame(k)`, mode 1, user byte `j` = `(k*31 + j*7 + add) % 251`.
fn raw_data_track(frames: usize, frame: impl Fn(usize) -> u8, add: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(frames * RAW_SECTOR_BYTES);
    for k in 0..frames {
        let mut bytes = vec![0u8; RAW_SECTOR_BYTES];
        bytes[..12].copy_from_slice(&crate::raw_cd_sector::SYNC_PATTERN);
        bytes[13] = 2;
        bytes[14] = frame(k);
        bytes[15] = 1;
        for (j, byte) in bytes[MODE1_USER_DATA_OFFSET..MODE1_USER_DATA_OFFSET + 2048]
            .iter_mut()
            .enumerate()
        {
            *byte = ((k * 31 + j * 7 + add) % 251) as u8;
        }
        out.extend_from_slice(&bytes);
    }
    out
}

/// An audio track of those fixtures: byte `j` of frame `k` is `(k*13 + j*5 + add) % 253`.
fn audio_track(frames: usize, add: usize) -> Vec<u8> {
    (0..frames)
        .flat_map(|k| (0..RAW_SECTOR_BYTES).map(move |j| ((k * 13 + j * 5 + add) % 253) as u8))
        .collect()
}

/// `redump-two-track.chd`: a 17-frame data track and a 20-frame audio track
/// whose first 10 frames are its pregap, kept in the image.
fn two_track_files() -> (Vec<u8>, Vec<u8>) {
    (raw_data_track(17, |k| k as u8, 0), audio_track(20, 0))
}

const TWO_TRACK_SHEET_PER_FILE: &str = "FILE \"Orbit (Track 1).bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\nFILE \"Orbit (Track 2).bin\" BINARY\n  TRACK 02 AUDIO\n    INDEX 00 00:00:00\n    INDEX 01 00:00:10\n";
const TWO_TRACK_SHEET_ONE_FILE: &str = "FILE \"Orbit.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n  TRACK 02 AUDIO\n    INDEX 00 00:00:17\n    INDEX 01 00:00:27\n";

#[test]
fn a_data_and_audio_disc_is_compared_track_by_track_with_its_chd() {
    let dir = tempdir().unwrap();
    let chd = chdman_fixture("redump-two-track.chd", dir.path());
    let (data, audio) = two_track_files();
    // One .bin per track, as Redump has it.
    let per_file = dir.path().join("per-file");
    std::fs::create_dir(&per_file).unwrap();
    let cue = per_file.join("Orbit.cue");
    let (bin1, bin2) = (
        per_file.join("Orbit (Track 1).bin"),
        per_file.join("Orbit (Track 2).bin"),
    );
    std::fs::write(&bin1, &data).unwrap();
    std::fs::write(&bin2, &audio).unwrap();
    std::fs::write(&cue, TWO_TRACK_SHEET_PER_FILE).unwrap();
    // The same disc as one .bin with both tracks.
    let one_file = dir.path().join("one-file");
    std::fs::create_dir(&one_file).unwrap();
    let single_cue = one_file.join("Orbit.cue");
    std::fs::write(
        one_file.join("Orbit.bin"),
        [data.clone(), audio.clone()].concat(),
    )
    .unwrap();
    std::fs::write(&single_cue, TWO_TRACK_SHEET_ONE_FILE).unwrap();
    let trusted = TrustedRoots::from_paths([dir.path()]);
    let report = scan_optical_equivalent_duplicates(
        &[cue.clone(), single_cue.clone(), chd.clone()],
        &trusted,
        None,
    );
    assert!(report.excluded.is_empty(), "{:?}", report.excluded);
    assert_eq!(report.groups.len(), 2, "{:?}", report.groups);
    let group = report
        .groups
        .iter()
        .find(|group| group.cue_bin.fingerprint.source == cue)
        .unwrap();
    assert_eq!(group.preferred, chd);
    assert_eq!(group.structure.track_count, 2);
    assert_eq!(group.structure.logical_sector_count, 37);
    // The sheet and every file it names go together.
    assert_eq!(group.quarantine_candidates, vec![cue, bin1, bin2]);
    assert!(
        report
            .groups
            .iter()
            .any(|group| group.cue_bin.fingerprint.source == single_cue)
    );
}

#[test]
fn one_different_audio_byte_or_a_missing_track_is_never_the_same_disc() {
    let dir = tempdir().unwrap();
    let chd = chdman_fixture("redump-two-track.chd", dir.path());
    let (data, mut audio) = two_track_files();
    let last = audio.len() - 1;
    audio[last] ^= 1;
    let cue = dir.path().join("Orbit.cue");
    std::fs::write(dir.path().join("Orbit (Track 1).bin"), &data).unwrap();
    std::fs::write(dir.path().join("Orbit (Track 2).bin"), &audio).unwrap();
    std::fs::write(&cue, TWO_TRACK_SHEET_PER_FILE).unwrap();
    // Only the data track, which matches the CHD's first track exactly.
    let data_only = dir.path().join("data-only.cue");
    std::fs::write(dir.path().join("data-only.bin"), &data).unwrap();
    std::fs::write(
        &data_only,
        "FILE \"data-only.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n",
    )
    .unwrap();
    let report = scan_optical_equivalent_duplicates(
        &[cue, data_only, chd],
        &TrustedRoots::from_paths([dir.path()]),
        None,
    );
    // All three were read; none is the same disc as another.
    assert!(report.excluded.is_empty(), "{:?}", report.excluded);
    assert_eq!(report.files_examined, 3);
    assert!(report.groups.is_empty(), "{:?}", report.groups);
}

#[test]
fn a_dreamcast_gd_rom_chd_is_compared_with_its_per_track_files() {
    let dir = tempdir().unwrap();
    let chd = chdman_fixture("gdrom-synthetic.chd", dir.path());
    let gd_frame = |track: usize| move |k: usize| ((track * 7 + k) % 75) as u8;
    std::fs::write(
        dir.path().join("gd (Track 1).bin"),
        raw_data_track(10, gd_frame(1), 113),
    )
    .unwrap();
    std::fs::write(dir.path().join("gd (Track 2).bin"), audio_track(8, 2)).unwrap();
    std::fs::write(
        dir.path().join("gd (Track 3).bin"),
        raw_data_track(12, gd_frame(3), 115),
    )
    .unwrap();
    std::fs::write(dir.path().join("gd (Track 4).bin"), audio_track(6, 4)).unwrap();
    let cue = dir.path().join("gd.cue");
    std::fs::write(
        &cue,
        "REM SINGLE-DENSITY AREA\nFILE \"gd (Track 1).bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\nFILE \"gd (Track 2).bin\" BINARY\n  TRACK 02 AUDIO\n    INDEX 01 00:00:00\nREM HIGH-DENSITY AREA\nFILE \"gd (Track 3).bin\" BINARY\n  TRACK 03 MODE1/2352\n    INDEX 01 00:00:00\nFILE \"gd (Track 4).bin\" BINARY\n  TRACK 04 AUDIO\n    INDEX 01 00:00:00\n",
    )
    .unwrap();
    let report = scan_optical_equivalent_duplicates(
        &[cue.clone(), chd.clone()],
        &TrustedRoots::from_paths([dir.path()]),
        None,
    );
    assert!(report.excluded.is_empty(), "{:?}", report.excluded);
    assert_eq!(report.groups.len(), 1, "{:?}", report.groups);
    assert_eq!(report.groups[0].structure.track_count, 4);
    assert_eq!(report.groups[0].structure.logical_sector_count, 36);
    assert_eq!(report.groups[0].quarantine_candidates.len(), 5);
}

#[test]
fn a_one_track_raw_sheet_is_compared_with_its_chd_on_the_raw_sectors() {
    let dir = tempdir().unwrap();
    let chd = chdman_fixture("cdzs.chd", dir.path());
    let bcd = |k: usize| ((k / 10) * 16 + k % 10) as u8;
    let mut bin = raw_data_track(16, bcd, 0);
    let cue = dir.path().join("one.cue");
    std::fs::write(
        &cue,
        "FILE \"one.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n",
    )
    .unwrap();
    std::fs::write(dir.path().join("one.bin"), &bin).unwrap();
    let trusted = TrustedRoots::from_paths([dir.path()]);
    let report = scan_optical_equivalent_duplicates(&[cue.clone(), chd.clone()], &trusted, None);
    assert!(report.excluded.is_empty(), "{:?}", report.excluded);
    assert_eq!(report.groups.len(), 1, "{:?}", report.groups);
    // A byte outside the 2048 user bytes (the sector's error-correction
    // area) differs: the raw sectors are not the same, so no match.
    bin[RAW_SECTOR_BYTES - 1] ^= 1;
    std::fs::write(dir.path().join("one.bin"), &bin).unwrap();
    let report = scan_optical_equivalent_duplicates(&[cue, chd], &trusted, None);
    assert!(report.groups.is_empty(), "{:?}", report.groups);
}

#[test]
fn a_multi_track_sheet_and_all_its_files_are_set_aside_together_and_put_back() {
    let dir = tempdir().unwrap();
    let chd = chdman_fixture("redump-two-track.chd", dir.path());
    let (data, audio) = two_track_files();
    let cue = dir.path().join("Orbit.cue");
    let (bin1, bin2) = (
        dir.path().join("Orbit (Track 1).bin"),
        dir.path().join("Orbit (Track 2).bin"),
    );
    std::fs::write(&bin1, &data).unwrap();
    std::fs::write(&bin2, &audio).unwrap();
    std::fs::write(&cue, TWO_TRACK_SHEET_PER_FILE).unwrap();
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let trusted = TrustedRoots::from_paths([dir.path()]);
    let group = scan_optical_equivalent_duplicates(&[cue.clone(), chd.clone()], &trusted, None)
        .groups
        .into_iter()
        .next()
        .unwrap();
    let cancel = AtomicBool::new(false);
    // The audio track changes after the check: nothing is moved.
    let mut changed = audio.clone();
    changed[0] ^= 1;
    std::fs::write(&bin2, &changed).unwrap();
    let refused =
        apply_optical_equivalent_group(&group, dir.path(), trusted.clone(), &journal, &cancel);
    assert!(matches!(
        refused,
        Err(RepairExecutionError::StaleSource { .. })
    ));
    assert!(cue.exists() && bin1.exists() && bin2.exists());
    std::fs::write(&bin2, &audio).unwrap();
    let mut result =
        apply_optical_equivalent_group(&group, dir.path(), trusted, &journal, &cancel).unwrap();
    assert!(!cue.exists() && !bin1.exists() && !bin2.exists());
    assert!(chd.exists());
    rollback_optical_equivalent_group(&mut result.transaction, &journal, &cancel).unwrap();
    assert!(cue.exists() && bin1.exists() && bin2.exists());
    assert_eq!(std::fs::read(&bin2).unwrap(), audio);
}

#[test]
fn chds_that_hold_the_same_disc_are_grouped_and_no_chd_is_both_kept_and_set_aside() {
    let dir = tempdir().unwrap();
    let first = chdman_fixture("redump-two-track.chd", dir.path());
    let (second, third) = (
        dir.path().join("Orbit (EU).chd"),
        dir.path().join("Orbit (Europe).chd"),
    );
    std::fs::copy(&first, &second).unwrap();
    std::fs::copy(&first, &third).unwrap();
    // Another disc altogether takes no part.
    let other = chdman_fixture("gdrom-synthetic.chd", dir.path());
    let journal = dir.path().join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    let trusted = TrustedRoots::from_paths([dir.path()]);
    let report = scan_optical_equivalent_duplicates(
        &[first.clone(), other.clone(), second.clone(), third.clone()],
        &trusted,
        None,
    );
    assert!(report.excluded.is_empty(), "{:?}", report.excluded);
    assert_eq!(report.files_examined, 4);
    assert_eq!(report.groups.len(), 2, "{:?}", report.groups);
    for group in &report.groups {
        assert_eq!(group.preferred, first);
        assert_eq!(group.cue_bin.kind, OpticalRepresentation::Chd);
    }
    let set_aside: Vec<_> = report
        .groups
        .iter()
        .flat_map(|group| group.quarantine_candidates.clone())
        .collect();
    assert_eq!(set_aside, vec![second.clone(), third.clone()]);
    // The person may keep the other one instead.
    let other_way = report.groups[0].keeping_the_other_chd().unwrap();
    assert_eq!(other_way.preferred, second);
    assert_eq!(other_way.quarantine_candidates, vec![first.clone()]);
    // Setting one aside moves that CHD only, and Undo puts it back.
    let cancel = AtomicBool::new(false);
    let mut result =
        apply_optical_equivalent_group(&report.groups[0], dir.path(), trusted, &journal, &cancel)
            .unwrap();
    assert!(!second.exists());
    assert!(first.exists() && third.exists() && other.exists());
    rollback_optical_equivalent_group(&mut result.transaction, &journal, &cancel).unwrap();
    assert!(second.exists());
}

/// The files of `redump-two-track.chd` beside it, with `sheet` as their CUE.
fn two_track_scan(dir: &Path, chd: &Path, sheet: &str) -> OpticalEquivalentScanReport {
    let (data, audio) = two_track_files();
    let cue = dir.join("Orbit.cue");
    std::fs::write(dir.join("Orbit (Track 1).bin"), &data).unwrap();
    std::fs::write(dir.join("Orbit (Track 2).bin"), &audio).unwrap();
    std::fs::write(&cue, sheet).unwrap();
    scan_optical_equivalent_duplicates(
        &[cue, chd.to_path_buf()],
        &TrustedRoots::from_paths([dir]),
        None,
    )
}

/// The same bytes with the pregap ending elsewhere are another disc layout:
/// setting the sheet aside would lose where the music starts.
#[test]
fn the_same_bytes_with_another_pregap_end_are_not_the_same_disc() {
    let dir = tempdir().unwrap();
    let chd = chdman_fixture("redump-two-track.chd", dir.path());
    let same = two_track_scan(dir.path(), &chd, TWO_TRACK_SHEET_PER_FILE);
    assert_eq!(same.groups.len(), 1, "{:?}", same.excluded);
    for moved in [
        TWO_TRACK_SHEET_PER_FILE.replace("INDEX 01 00:00:10", "INDEX 01 00:00:11"),
        TWO_TRACK_SHEET_PER_FILE
            .replace("    INDEX 00 00:00:00\n", "")
            .replace("INDEX 01 00:00:10", "INDEX 01 00:00:00"),
    ] {
        let report = two_track_scan(dir.path(), &chd, &moved);
        assert!(report.excluded.is_empty(), "{:?}", report.excluded);
        assert!(report.groups.is_empty(), "{moved}");
    }
}

#[test]
fn index_marks_a_chd_does_not_keep_are_refused() {
    let dir = tempdir().unwrap();
    let chd = chdman_fixture("redump-two-track.chd", dir.path());
    let sheet = format!("{TWO_TRACK_SHEET_PER_FILE}    INDEX 02 00:00:15\n");
    let report = two_track_scan(dir.path(), &chd, &sheet);
    assert!(report.groups.is_empty());
    assert_eq!(report.excluded.len(), 1, "{:?}", report.excluded);
    assert!(report.excluded[0].reason.contains("index marks"));
    assert_eq!(
        report.excluded[0].kind,
        OpticalExclusionKind::NotSupportedForComparison
    );
}

/// A CHD that stores subchannel data holds more than the sectors compared.
#[test]
fn a_chd_with_subchannel_data_is_refused() {
    let dir = tempdir().unwrap();
    let chd = chdman_fixture("redump-two-track.chd", dir.path());
    let mut bytes = std::fs::read(&chd).unwrap();
    let plain = b"SUBTYPE:NONE";
    let at = bytes
        .windows(plain.len())
        .position(|window| window == plain)
        .expect("the track list is stored as text");
    bytes[at..at + plain.len()].copy_from_slice(b"SUBTYPE:RW_R");
    std::fs::write(&chd, bytes).unwrap();
    let report = two_track_scan(dir.path(), &chd, TWO_TRACK_SHEET_PER_FILE);
    assert!(report.groups.is_empty());
    assert_eq!(report.excluded.len(), 1, "{:?}", report.excluded);
    assert!(
        report.excluded[0].reason.contains("subchannel"),
        "{}",
        report.excluded[0].reason
    );
}

/// Nor is it the same disc as a CHD of the same sectors without that data.
#[test]
fn two_chds_that_differ_only_in_subchannel_data_are_not_grouped() {
    let dir = tempdir().unwrap();
    let plain_folder = dir.path().join("plain");
    std::fs::create_dir(&plain_folder).unwrap();
    for name in ["redump-two-track.chd", "cdzs.chd"] {
        let with = chdman_fixture(name, dir.path());
        let without = chdman_fixture(name, &plain_folder);
        let trusted = TrustedRoots::from_paths([dir.path()]);
        let candidates = [with.clone(), without];
        let same = scan_optical_equivalent_duplicates(&candidates, &trusted, None);
        assert_eq!(same.groups.len(), 1, "{name}: {:?}", same.excluded);
        let mut bytes = std::fs::read(&with).unwrap();
        let none = b"SUBTYPE:NONE";
        let at = bytes
            .windows(none.len())
            .position(|window| window == none)
            .expect("the track list is stored as text");
        bytes[at..at + none.len()].copy_from_slice(b"SUBTYPE:RW_R");
        std::fs::write(&with, bytes).unwrap();
        let report = scan_optical_equivalent_duplicates(&candidates, &trusted, None);
        assert!(report.groups.is_empty(), "{name}: {:?}", report.groups);
        assert_eq!(report.excluded.len(), 1, "{name}: {:?}", report.excluded);
        assert_eq!(report.excluded[0].path, with);
    }
}

/// A `.sbi` or `.sub` beside either copy belongs to it and would be parted
/// from it; another disc's file changes nothing.
#[test]
fn a_subchannel_file_beside_either_copy_is_refused() {
    for (name, offered) in [
        ("Other game.sbi", true),
        ("Orbit.sbi", false),
        ("orbit (track 1).SUB", false),
        ("redump-two-track.sbi", false),
    ] {
        let dir = tempdir().unwrap();
        let chd = chdman_fixture("redump-two-track.chd", dir.path());
        std::fs::write(dir.path().join(name), b"SBI\0").unwrap();
        let report = two_track_scan(dir.path(), &chd, TWO_TRACK_SHEET_PER_FILE);
        assert_eq!(report.groups.len(), usize::from(offered), "{name}");
        assert_eq!(report.excluded.len(), usize::from(!offered), "{name}");
        if let Some(refused) = report.excluded.first() {
            assert_eq!(
                refused.kind,
                OpticalExclusionKind::NotSupportedForComparison
            );
            assert!(
                refused.plain_reason.contains(name),
                "{}",
                refused.plain_reason
            );
        }
    }
}
