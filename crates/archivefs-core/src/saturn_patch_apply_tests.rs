use super::*;
use crate::patch_output_recovery::tree::{TreePatchState, inspect, publish, undo};
use crate::standalone_patch::{build_standalone_patch_apply_plan, prepare_standalone_patch_output};
fn var(mut value: u64) -> Vec<u8> {
    let mut encoded = Vec::new();
    loop {
        let byte = (value & 0x7f) as u8;
        value >>= 7;
        if value == 0 {
            encoded.push(byte | 0x80);
            break;
        }
        encoded.push(byte);
        value -= 1;
    }
    encoded
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn system_id() -> Vec<u8> {
    let mut bytes = vec![b' '; 0x100];
    bytes[..16].copy_from_slice(b"SEGA SEGASATURN ");
    bytes[0x10..0x20].copy_from_slice(b"SEGA ENTERPRISES");
    bytes[0x20..0x2a].copy_from_slice(b"T-1234G   ");
    bytes[0x2a..0x30].copy_from_slice(b"V1.000");
    bytes[0x30..0x38].copy_from_slice(b"19960101");
    bytes[0x38..0x40].copy_from_slice(b"CD-1/1  ");
    bytes[0x40..0x4a].copy_from_slice(b"JTU       ");
    bytes
}

fn patch_bytes(format: &str, source: &[u8], offset: usize, value: u8) -> Vec<u8> {
    let mut target = source.to_vec();
    target[offset] = value;
    match format {
        "ips" => {
            let mut patch = b"PATCH".to_vec();
            patch.extend(((source.len() - 1) as u32).to_be_bytes()[1..].iter());
            patch.extend((1_u16).to_be_bytes());
            patch.push(source[source.len() - 1]);
            patch.extend((offset as u32).to_be_bytes()[1..].iter());
            patch.extend((1_u16).to_be_bytes());
            patch.push(value);
            patch.extend(b"EOF");
            patch
        }
        "bps" => {
            let mut body = Vec::new();
            body.extend(var(((offset as u64 - 1) << 2) | 0));
            body.extend(var(1));
            body.push(value);
            body.extend(var((((source.len() - offset - 1) as u64 - 1) << 2) | 0));
            let mut patch = b"BPS1".to_vec();
            patch.extend(var(source.len() as u64));
            patch.extend(var(target.len() as u64));
            patch.push(0x80);
            patch.extend(body);
            patch.extend(crc32(source).to_le_bytes());
            patch.extend(crc32(&target).to_le_bytes());
            let patch_crc = crc32(&patch);
            patch.extend(patch_crc.to_le_bytes());
            patch
        }
        "ups" => {
            let mut patch = b"UPS1".to_vec();
            patch.extend(var(source.len() as u64));
            patch.extend(var(target.len() as u64));
            patch.extend(var(offset as u64));
            patch.push(source[offset] ^ value);
            patch.push(0);
            patch.extend(crc32(source).to_le_bytes());
            patch.extend(crc32(&target).to_le_bytes());
            let patch_crc = crc32(&patch);
            patch.extend(patch_crc.to_le_bytes());
            patch
        }
        "ppf" => {
            // PPF 3.0: magic, method 2, description, four flag bytes.
            let mut patch = b"PPF30\x02".to_vec();
            patch.resize(60, 0);
            patch.extend((offset as u64).to_le_bytes());
            patch.push(1);
            patch.push(value);
            patch
        }
        _ => panic!("unknown fixture format"),
    }
}

pub(crate) fn fixture() -> (tempfile::TempDir, SaturnPatchPlan, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("source");
    fs::create_dir(&root).unwrap();
    fs::create_dir(root.join("empty")).unwrap();
    let cue = root.join("game.cue");
    fs::write(&cue, concat!("REM COMMENT \"kept annotation\"\nTITLE \"Reviewed disc\"\n", "FILE \"data.bin\" BINARY\n TRACK 01 MODE1/2048\n INDEX 00 00:00:00\n INDEX 01 00:00:10\n", "FILE \"audio.bin\" BINARY\n TRACK 02 AUDIO\n INDEX 01 00:00:00\n POSTGAP 00:00:02\n")).unwrap();
    let mut data = vec![0x11; 2048 * 20];
    data[2048 * 10..2048 * 10 + 256].copy_from_slice(&system_id());
    fs::write(root.join("data.bin"), &data).unwrap();
    fs::write(root.join("audio.bin"), vec![0x55; 2352 * 2]).unwrap();
    fs::write(root.join("notes.txt"), b"unchanged").unwrap();
    let patch = temp.path().join("patch.ips");
    fs::write(&patch, patch_bytes("ips", &data, 30000, 0x33)).unwrap();
    let manifest = inspect_saturn_disc(&cue).unwrap();
    let binding = binding(&manifest, &patch);
    let destination = temp.path().join("published");
    let plan = review_saturn_patch(&patch, &destination, &binding).unwrap();
    (temp, plan, destination)
}
fn binding(manifest: &SaturnDiscManifest, patch: &Path) -> SaturnPatchBinding {
    let component = manifest
        .components
        .iter()
        .find(|c| c.path.ends_with("data.bin"))
        .unwrap();
    SaturnPatchBinding {
        manifest: manifest.clone(),
        target: SaturnPatchTarget::ComponentBin {
            component: component.path.clone(),
            sha256: component.sha256.clone(),
        },
        patch_sha256: file_content(patch, MAX_PATCH_BYTES).unwrap().sha256,
        track_number: 1,
        disc_ordinal: 1,
        patch_disc_ordinal: 1,
    }
}
#[test]
fn all_supported_formats_preserve_audio_layout_and_sources() {
    for format in ["ips", "bps", "ups", "ppf"] {
        let (_temp, initial, destination) = fixture();
        let source = fs::read(initial.source.join("data.bin")).unwrap();
        fs::write(&initial.patch, patch_bytes(format, &source, 30000, 0x33)).unwrap();
        let plan = review_saturn_patch(
            &initial.patch,
            &destination,
            &binding(&initial.manifest, &initial.patch),
        )
        .unwrap();
        let patch_before = fs::read(&plan.patch).unwrap();
        let modified = fs::metadata(plan.source.join("data.bin"))
            .unwrap()
            .modified()
            .unwrap();
        let prepared = plan.prepare().unwrap();
        assert_eq!(
            inspect(&prepared.journal_path).unwrap(),
            TreePatchState::Staged
        );
        publish(&prepared.journal_path).unwrap();
        assert_eq!(
            inspect(&prepared.journal_path).unwrap(),
            TreePatchState::Published
        );
        assert_eq!(fs::read(destination.join("data.bin")).unwrap()[30000], 0x33);
        assert_eq!(
            fs::read(destination.join("audio.bin")).unwrap(),
            fs::read(plan.source.join("audio.bin")).unwrap()
        );
        assert_eq!(
            fs::read(destination.join("published - patched.cue")).unwrap(),
            fs::read(plan.source.join("game.cue")).unwrap()
        );
        plan.original
            .verify(&plan.source, MAX_SOURCE_BYTES)
            .unwrap();
        assert_eq!(fs::read(&plan.patch).unwrap(), patch_before);
        assert_eq!(
            fs::metadata(plan.source.join("data.bin"))
                .unwrap()
                .modified()
                .unwrap(),
            modified
        );
    }
}
/// An IPS patch for a disc that is patched already writes the bytes that are
/// there: no second copy is made of it.
#[test]
fn a_patch_that_changes_nothing_makes_no_copy() {
    let (_temp, initial, destination) = fixture();
    let source = fs::read(initial.source.join("data.bin")).unwrap();
    fs::write(
        &initial.patch,
        patch_bytes("ips", &source, 30000, source[30000]),
    )
    .unwrap();
    let error = review_saturn_patch(
        &initial.patch,
        &destination,
        &binding(&initial.manifest, &initial.patch),
    )
    .err()
    .unwrap()
    .to_string();
    assert!(error.contains("This patch changes nothing"), "{error}");
    assert!(!destination.exists());
    assert!(nothing_staged_beside(&destination));
}
/// A patch whose result does not match its own checksum is refused at the
/// check, not after a whole disc was copied; and a cancelled check stops
/// before the patch is tried.
#[test]
fn a_patch_that_cannot_be_applied_is_refused_before_any_copy() {
    let (temp, initial, destination) = fixture();
    let source = fs::read(initial.source.join("data.bin")).unwrap();
    let good = patch_bytes("bps", &source, 30000, 0x33);
    let path = temp.path().join("patch.bps");
    let check = |bytes: &[u8], cancel: bool| {
        fs::write(&path, bytes).unwrap();
        let cancel = AtomicBool::new(cancel);
        let binding = binding(&initial.manifest, &path);
        review_saturn_patch_unless(&cancel, &path, &destination, &binding, None)
            .map(|_| ())
            .map_err(|error| error.to_string())
    };
    assert_eq!(check(&good, false), Ok(()));
    assert!(check(&good, true).unwrap_err().contains("cancelled"));

    let mut wrong = good;
    let end = wrong.len();
    wrong[end - 8] ^= 0xff;
    let whole = crc32(&wrong[..end - 4]).to_le_bytes();
    wrong[end - 4..].copy_from_slice(&whole);
    assert!(check(&wrong, false).is_err());
    assert!(!destination.exists());
    assert!(nothing_staged_beside(&destination));
}
#[test]
fn shared_recovery_collision_undo_republish_and_corruption() {
    let (_temp, plan, destination) = fixture();
    let prepared = plan.prepare().unwrap(); // stop/crash before publish, durable receipt
    assert_eq!(
        inspect(&prepared.journal_path).unwrap(),
        TreePatchState::Staged
    );
    fs::create_dir(&destination).unwrap();
    fs::write(destination.join("owner"), b"keep").unwrap();
    assert!(publish(&prepared.journal_path).is_err());
    assert_eq!(fs::read(destination.join("owner")).unwrap(), b"keep");
    fs::remove_file(destination.join("owner")).unwrap();
    fs::remove_dir(&destination).unwrap();
    publish(&prepared.journal_path).unwrap(); // stop/crash after publish: no private completion record
    assert_eq!(
        inspect(&prepared.journal_path).unwrap(),
        TreePatchState::Published
    );
    undo(&prepared.journal_path).unwrap();
    assert_eq!(
        inspect(&prepared.journal_path).unwrap(),
        TreePatchState::Staged
    );
    assert!(undo(&prepared.journal_path).is_err());
    publish(&prepared.journal_path).unwrap();
    fs::write(destination.join("audio.bin"), b"changed").unwrap();
    assert!(undo(&prepared.journal_path).is_err());
    assert!(destination.exists());
}
#[test]
fn stale_dependencies_refuse_before_patcher() {
    for change in [
        "patch",
        "target",
        "added",
        "removed",
        "renamed",
        "cue",
        "destination",
    ] {
        let (_temp, plan, destination) = fixture();
        match change {
            "patch" => fs::write(&plan.patch, b"changed").unwrap(),
            "target" => fs::write(plan.source.join("data.bin"), b"changed").unwrap(),
            "added" => fs::write(plan.source.join("new"), b"new").unwrap(),
            "removed" => fs::remove_file(plan.source.join("notes.txt")).unwrap(),
            "renamed" => {
                fs::rename(plan.source.join("notes.txt"), plan.source.join("renamed")).unwrap()
            }
            "cue" => fs::write(plan.source.join("game.cue"), b"changed").unwrap(),
            _ => fs::create_dir(&destination).unwrap(),
        }
        let called = std::cell::Cell::new(false);
        assert!(
            tree::prepare(
                &plan.tree,
                |_| {
                    called.set(true);
                    Ok(())
                },
                |_| Ok(())
            )
            .is_err(),
            "{change}"
        );
        assert!(!called.get(), "{change}");
        assert!(plan.prepare().is_err(), "{change}");
    }
}
#[test]
fn wrong_component_track_ordinal_and_manifest_refused() {
    let (_temp, plan, destination) = fixture();
    for change in ["identity", "track", "audio", "logical", "ordinal", "cue"] {
        let mut b = binding(&plan.manifest, &plan.patch);
        match change {
            "identity" => {
                if let SaturnPatchTarget::ComponentBin { sha256, .. } = &mut b.target {
                    *sha256 = "0".repeat(64);
                }
            }
            "track" => b.track_number = 2,
            "audio" => {
                let c = b
                    .manifest
                    .components
                    .iter()
                    .find(|c| c.path.ends_with("audio.bin"))
                    .unwrap();
                b.target = SaturnPatchTarget::ComponentBin {
                    component: c.path.clone(),
                    sha256: c.sha256.clone(),
                };
                b.track_number = 2;
            }
            "logical" => {
                b.target = SaturnPatchTarget::LogicalDataTrack {
                    track_number: 1,
                    sha256: b.manifest.tracks[0].data_logical_sha256.clone().unwrap(),
                }
            }
            "ordinal" => b.patch_disc_ordinal = 2,
            _ => b.manifest.descriptor_sha256 = "0".repeat(64),
        }
        assert!(
            review_saturn_patch(&plan.patch, &destination, &b).is_err(),
            "{change}"
        );
    }
}
#[test]
fn explicit_ips_truncation_remains_canonical_and_cannot_publish() {
    let (_temp, plan, destination) = fixture();
    let mut patch = fs::read(&plan.patch).unwrap();
    patch.extend([0, 0, 1]);
    fs::write(&plan.patch, patch).unwrap();
    let inspection = inspect_standalone_patch(&plan.patch).unwrap();
    let engine = build_standalone_patch_apply_plan(
        &inspection,
        plan.source.join("data.bin"),
        &destination,
        destination.parent().unwrap(),
    )
    .unwrap();
    assert_eq!(
        prepare_standalone_patch_output(&engine)
            .unwrap()
            .bytes
            .len(),
        1
    );
    let review = review_saturn_patch(
        &plan.patch,
        &destination,
        &binding(&plan.manifest, &plan.patch),
    );
    assert!(review.is_err(), "refused before anything is copied");
    assert!(!destination.exists());
    assert!(nothing_staged_beside(&destination));
}
#[test]
fn unsupported_ssp_chd_xdelta_malformed_and_image_refused() {
    let (temp, plan, destination) = fixture();
    for (name, bytes) in [
        ("opaque.ssp", b"PATCH".as_slice()),
        ("patch.xdelta", b"\xd6\xc3\xc4\0".as_slice()),
        ("unknown.patch", b"unknown".as_slice()),
        ("bad.ips", b"PATCH\0".as_slice()),
    ] {
        let path = temp.path().join(name);
        fs::write(&path, bytes).unwrap();
        assert!(
            review_saturn_patch(&path, &destination, &binding(&plan.manifest, &path)).is_err(),
            "{name}"
        );
    }
    let mut b = binding(&plan.manifest, &plan.patch);
    b.manifest.source_descriptor = temp.path().join("disc.chd");
    assert!(review_saturn_patch(&plan.patch, &destination, &b).is_err());
}
#[test]
fn patched_native_identity_or_layout_corruption_refused() {
    for (offset, value) in [
        (20480, b'X'),
        (20480 + 0x20, b'X'),
        (20480 + 0x2a, b'X'),
        (20480 + 0x40, b'E'),
    ] {
        let (_temp, plan, destination) = fixture();
        let data = fs::read(plan.source.join("data.bin")).unwrap();
        fs::write(&plan.patch, patch_bytes("ips", &data, offset, value)).unwrap();
        let review = review_saturn_patch(
            &plan.patch,
            &destination,
            &binding(&plan.manifest, &plan.patch),
        )
        .unwrap();
        assert!(review.prepare().is_err());
        assert!(!destination.exists());
    }
    for member in ["audio.bin", "game.cue", "unexpected"] {
        let (_temp, plan, destination) = fixture();
        let content = RefCell::new(None);
        let result = tree::prepare(
            &plan.tree,
            |stage| {
                *content.borrow_mut() = Some(plan.produce(stage)?);
                fs::write(stage.join(member), b"changed")?;
                Ok(())
            },
            |stage| plan.verify(stage, content.borrow().as_ref().unwrap()),
        );
        assert!(result.is_err());
        assert!(!destination.exists());
    }
}
#[test]
fn native_ordinal_and_logical_size_policy_refused() {
    let (_temp, plan, destination) = fixture();
    assert!(plan.max_total_bytes() <= MAX_SOURCE_BYTES + MAX_PATCH_BYTES);
    let mut b = binding(&plan.manifest, &plan.patch);
    b.disc_ordinal = 2;
    b.patch_disc_ordinal = 2;
    assert!(review_saturn_patch(&plan.patch, &destination, &b).is_err());
    let b = binding(&plan.manifest, &plan.patch);
    fs::File::create(&plan.patch)
        .unwrap()
        .set_len(MAX_PATCH_BYTES + 1)
        .unwrap();
    assert!(review_saturn_patch(&plan.patch, &destination, &b).is_err());
    fs::File::create(plan.source.join("sparse"))
        .unwrap()
        .set_len(MAX_SOURCE_BYTES + 1)
        .unwrap();
    assert!(Contents::read(&plan.source, MAX_SOURCE_BYTES).is_err());
}

#[test]
fn free_space_is_checked_before_the_copy() {
    let temp = tempfile::tempdir().unwrap();
    require_free_space(temp.path(), 0).unwrap();
    let error = require_free_space(temp.path(), u64::MAX / 2).unwrap_err();
    assert!(error.to_string().contains("not enough free space"));
    assert!(require_free_space(&temp.path().join("missing"), 0).is_err());
}

/// No hidden staging folder and no journal beside the destination.
fn nothing_staged_beside(destination: &Path) -> bool {
    fs::read_dir(destination.parent().unwrap())
        .unwrap()
        .all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".emuwiz-patch-tree-")
        })
}

#[test]
fn low_space_in_the_destination_folder_is_refused_before_any_write() {
    let (_temp, initial, destination) = fixture();
    let source = fs::read(initial.source.join("data.bin")).unwrap();
    fs::write(&initial.patch, patch_bytes("ips", &source, 30000, 0x33)).unwrap();
    let plan = review_saturn_patch(
        &initial.patch,
        &destination,
        &binding(&initial.manifest, &initial.patch),
    )
    .unwrap();
    let error = plan.prepare_needing(u64::MAX / 2).unwrap_err();
    assert!(error.to_string().contains("not enough free space"));
    assert!(nothing_staged_beside(&destination));
    assert!(!destination.exists());
    // The same plan still applies once there is room.
    plan.prepare().unwrap();
    assert!(!nothing_staged_beside(&destination));
}

/// A retail-sized data track: 520 MiB, above the old 512 MiB cap. The source
/// is sparse, but the copy and the hashing are real (about 0.5 GiB written,
/// 1.1 GiB of memory, minutes in a debug build), so it runs on request:
/// `cargo test -- --ignored retail_sized`.
#[test]
#[ignore = "writes about 0.5 GiB and needs about 1.1 GiB of memory"]
fn retail_sized_data_track_above_the_old_cap_is_patched() {
    use std::os::unix::fs::FileExt;
    const TRACK_BYTES: u64 = 520 * 1024 * 1024;
    const { assert!(TRACK_BYTES > 512 * 1024 * 1024 && TRACK_BYTES <= MAX_COMPONENT_BYTES) };
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("source");
    fs::create_dir(&root).unwrap();
    let cue = root.join("game.cue");
    fs::write(
        &cue,
        "FILE \"data.bin\" BINARY\n TRACK 01 MODE1/2048\n INDEX 01 00:00:00\n",
    )
    .unwrap();
    let data = fs::File::create(root.join("data.bin")).unwrap();
    data.set_len(TRACK_BYTES).unwrap();
    data.write_all_at(&system_id(), 0).unwrap();
    drop(data);
    // One byte at 3 MiB; IPS output keeps the base length.
    let patch = temp.path().join("patch.ips");
    fs::write(&patch, b"PATCH\x30\x00\x00\x00\x01\x33EOF").unwrap();
    let manifest = inspect_saturn_disc(&cue).unwrap();
    let destination = temp.path().join("published");
    let plan = review_saturn_patch(&patch, &destination, &binding(&manifest, &patch)).unwrap();
    let prepared = plan.prepare().unwrap();
    publish(&prepared.journal_path).unwrap();
    let output = fs::File::open(destination.join("data.bin")).unwrap();
    assert_eq!(output.metadata().unwrap().len(), TRACK_BYTES);
    let mut byte = [0u8; 1];
    output.read_exact_at(&mut byte, 0x30_0000).unwrap();
    assert_eq!(byte, [0x33]);
    let original = fs::File::open(root.join("data.bin")).unwrap();
    original.read_exact_at(&mut byte, 0x30_0000).unwrap();
    assert_eq!(byte, [0], "original unchanged");
    undo(&prepared.journal_path).unwrap();
    assert!(!destination.exists());
}

fn raw_fixture(mode2: bool) -> (tempfile::TempDir, SaturnPatchPlan, PathBuf) {
    use crate::raw_cd_sector::{RAW_SECTOR_BYTES, SYNC_PATTERN};
    let (temp, cooked, destination) = fixture();
    let source = fs::read(cooked.source.join("data.bin")).unwrap();
    let header = if mode2 { 24 } else { 16 };
    let mut raw = Vec::new();
    for sector in source.chunks_exact(2048) {
        let mut bytes = vec![0; RAW_SECTOR_BYTES];
        bytes[..12].copy_from_slice(&SYNC_PATTERN);
        bytes[15] = if mode2 { 2 } else { 1 };
        bytes[header..header + 2048].copy_from_slice(sector);
        raw.extend(bytes);
    }
    fs::write(cooked.source.join("data.bin"), &raw).unwrap();
    let cue = cooked.source.join("game.cue");
    let text = fs::read_to_string(&cue).unwrap().replace(
        "MODE1/2048",
        if mode2 { "MODE2/2352" } else { "MODE1/2352" },
    );
    fs::write(&cue, text).unwrap();
    let manifest = inspect_saturn_disc(&cue).unwrap();
    fs::write(
        &cooked.patch,
        patch_bytes("ips", &raw, 11 * 2352 + header + 300, 0x33),
    )
    .unwrap();
    let plan = review_saturn_patch(
        &cooked.patch,
        &destination,
        &binding(&manifest, &cooked.patch),
    )
    .unwrap();
    (temp, plan, destination)
}
#[test]
fn raw_component_payload_patches_preserve_sector_headers() {
    for mode2 in [false, true] {
        let (_temp, plan, destination) = raw_fixture(mode2);
        let prepared = plan.prepare().unwrap();
        publish(&prepared.journal_path).unwrap();
        plan.verify_raw_headers(&destination).unwrap();
        let header = if mode2 { 24 } else { 16 };
        assert_eq!(
            fs::read(destination.join("data.bin")).unwrap()[11 * 2352 + header + 300],
            0x33
        );
        plan.original
            .verify(&plan.source, MAX_SOURCE_BYTES)
            .unwrap();
    }
}
#[test]
fn raw_sector_mode_address_and_xa_subheader_changes_refused() {
    for (mode2, offset, value) in [(false, 12, 1), (false, 15, 2), (true, 16, 1)] {
        let (_temp, plan, destination) = raw_fixture(mode2);
        let raw = fs::read(plan.source.join("data.bin")).unwrap();
        fs::write(
            &plan.patch,
            patch_bytes("ips", &raw, 11 * 2352 + offset, value),
        )
        .unwrap();
        let review = review_saturn_patch(
            &plan.patch,
            &destination,
            &binding(&plan.manifest, &plan.patch),
        )
        .unwrap();
        assert!(review.prepare().is_err());
        assert!(!destination.exists());
    }
    let (_temp, plan, destination) = raw_fixture(true);
    let cue = plan.source.join("game.cue");
    fs::write(
        &cue,
        fs::read_to_string(&cue)
            .unwrap()
            .replace("MODE2/2352", "MODE1/2352"),
    )
    .unwrap();
    let manifest = inspect_saturn_disc(&cue).unwrap();
    assert!(
        review_saturn_patch(&plan.patch, &destination, &binding(&manifest, &plan.patch)).is_err()
    );
}
#[test]
fn cue_admission_refuses_dropped_semantics_and_unicode_directives_without_panic() {
    let (_temp, plan, destination) = fixture();
    let cue = plan.source.join("game.cue");
    let original = fs::read_to_string(&cue).unwrap();
    for line in [
        "INDEX 02 00:00:12",
        "FLAGS PRE",
        "REM SESSION 2",
        "未知结构",
        "FILE \"data.bin\" MOTOROLA",
    ] {
        fs::write(&cue, format!("{original}\n{line}\n")).unwrap();
        // Supply fresh matching evidence for directives the inspection parser
        // silently drops, so only admission (not a stale hash) refuses them.
        let manifest = if line.is_ascii() {
            inspect_saturn_disc(&cue).unwrap()
        } else {
            plan.manifest.clone()
        };
        assert!(
            review_saturn_patch(&plan.patch, &destination, &binding(&manifest, &plan.patch))
                .is_err(),
            "{line}"
        );
    }
    fs::write(&cue, original.replace("Reviewed disc", "遊戯ディスク")).unwrap();
    let manifest = inspect_saturn_disc(&cue).unwrap();
    let reviewed =
        review_saturn_patch(&plan.patch, &destination, &binding(&manifest, &plan.patch)).unwrap();
    reviewed.prepare().unwrap();
}

fn fresh_published() -> (tempfile::TempDir, Vec<PathBuf>, PathBuf, PreparedTreePatch) {
    let (temp, plan, destination) = fixture();
    let prepared = plan.prepare().unwrap();
    (
        temp,
        vec![plan.source.clone(), plan.patch.clone()],
        destination,
        prepared,
    )
}
#[test]
fn shared_contract_published_changes_never_gain_undo_authority() {
    crate::optical_patch_tree::contract::published_changes_never_gain_undo_authority(
        &fresh_published,
    );
}
#[test]
fn shared_contract_interruption_recovery_and_input_immutability() {
    crate::optical_patch_tree::contract::lifecycle_after_interruption_and_stale_plans_keep_inputs_intact(
        &fresh_published,
        &|inputs| {
            // Change the reviewed patch after review.
            let mut bytes = fs::read(&inputs[1]).unwrap();
            let last = bytes.len() - 1;
            bytes[last] ^= 1;
            fs::write(&inputs[1], bytes).unwrap();
        },
    );
    // Changing an untouched audio component is stale too.
    let (_temp, plan, destination) = fixture();
    let prepared = plan.prepare().unwrap();
    let audio = fs::read_dir(&plan.source)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .find(|path| {
            path.extension().is_some_and(|e| e == "bin") && *path != plan.source.join(&plan.target)
        })
        .expect("fixture has an audio component");
    fs::write(&audio, b"changed audio").unwrap();
    assert!(publish(&prepared.journal_path).is_err());
    assert!(!destination.exists());
}
#[test]
fn ips_record_past_eof_grows_in_the_engine_but_never_publishes() {
    let (_temp, plan, destination) = fixture();
    let before = crate::optical_patch_tree::contract::snapshot(&plan.source);
    let size = fs::metadata(plan.source.join("data.bin")).unwrap().len();
    // One IPS record exactly at EOF: the canonical engine grows the output.
    let mut patch = b"PATCH".to_vec();
    patch.extend(&(size as u32).to_be_bytes()[1..]);
    patch.extend([0, 1, 0x33]);
    patch.extend(b"EOF");
    fs::write(&plan.patch, &patch).unwrap();
    let inspection = inspect_standalone_patch(&plan.patch).unwrap();
    let engine = build_standalone_patch_apply_plan(
        &inspection,
        plan.source.join("data.bin"),
        &destination,
        destination.parent().unwrap(),
    )
    .unwrap();
    assert_eq!(
        prepare_standalone_patch_output(&engine)
            .unwrap()
            .bytes
            .len() as u64,
        size + 1
    );
    // The fixed-layout backend must refuse that growth (the optical layout
    // would silently change), at review or at preparation.
    let result = review_saturn_patch(
        &plan.patch,
        &destination,
        &binding(&plan.manifest, &plan.patch),
    )
    .and_then(|review| review.prepare());
    assert!(result.is_err());
    assert!(!destination.exists());
    assert_eq!(
        crate::optical_patch_tree::contract::snapshot(&plan.source),
        before
    );
}

#[test]
fn a_copy_takes_its_folders_name_only_when_the_sheet_says_nothing() {
    let copy = Path::new("/library/Example Racer (Japan) - patched 2");
    assert_eq!(
        output_cue_name("GAME", copy),
        "Example Racer (Japan) - patched 2.cue"
    );
    assert_eq!(
        output_cue_name("disc", Path::new("/library/Example")),
        "Example - patched.cue"
    );
    assert_eq!(
        output_cue_name("Example Racer (Japan) (Disc 1)", copy),
        "Example Racer (Japan) (Disc 1) - patched.cue"
    );
    // A folder name with no room left for ".cue" keeps the sheet's own.
    let long = PathBuf::from(format!("/library/{} - patched", "x".repeat(245)));
    assert_eq!(output_cue_name("game", &long), "game - patched.cue");
}

#[test]
fn a_copy_made_under_the_older_sheet_name_is_still_undone_and_put_back() {
    let (_temp, mut plan, destination) = fixture();
    plan.output_cue = "game - patched.cue".into();
    let journal = plan.prepare().unwrap().journal_path;
    publish(&journal).unwrap();
    let old = destination.join("game - patched.cue");
    let sheet = fs::read(&old).unwrap();
    undo(&journal).unwrap();
    assert!(!destination.exists());
    assert_eq!(inspect(&journal).unwrap(), TreePatchState::Staged);
    publish(&journal).unwrap();
    assert_eq!(inspect(&journal).unwrap(), TreePatchState::Published);
    assert_eq!(fs::read(&old).unwrap(), sheet);
}
