use super::*;
use std::collections::BTreeMap;
use std::io::Write;
use tempfile::tempdir;

const SPC: u32 = 32; // 16 KiB clusters, as on a console drive
const CLUSTER: u64 = SPC as u64 * 512;

/// A drive as the console sees it: only the bytes written are kept.
#[derive(Default)]
struct Disk {
    writes: BTreeMap<u64, Vec<u8>>,
}

impl Disk {
    fn put(&mut self, at: u64, bytes: &[u8]) {
        self.writes.insert(at, bytes.to_vec());
    }

    fn layout() -> (u64, u64) {
        let clusters = DATA_PARTITION_SIZE / CLUSTER;
        let fat = ((clusters + 1) * 4).next_multiple_of(SUPERBLOCK_BYTES);
        let fat_offset = DATA_PARTITION_OFFSET + SUPERBLOCK_BYTES;
        (fat_offset, fat_offset + fat)
    }

    fn link(&mut self, cluster: u32, next: u32) {
        let (fat, _) = Self::layout();
        self.put(fat + u64::from(cluster) * 4, &next.to_le_bytes());
    }

    fn cluster(&mut self, cluster: u32, bytes: &[u8]) {
        let (_, data) = Self::layout();
        self.put(data + u64::from(cluster - 1) * CLUSTER, bytes);
    }

    fn sparse_raw(&self, path: &Path) {
        let mut file = File::create(path).unwrap();
        file.set_len(DATA_PARTITION_OFFSET + DATA_PARTITION_SIZE)
            .unwrap();
        for (at, bytes) in &self.writes {
            file.seek(SeekFrom::Start(*at)).unwrap();
            file.write_all(bytes).unwrap();
        }
    }

    /// A qcow2 (version 3, 64 KiB clusters) holding exactly the clusters
    /// written; everything else reads as zeros.
    fn qcow2(&self, path: &Path, tweak: impl Fn(&mut Vec<u8>, &mut BTreeMap<u64, u64>)) {
        let bits = 16u32;
        let cs = 1u64 << bits;
        let size = DATA_PARTITION_OFFSET + DATA_PARTITION_SIZE;
        let per_l2 = cs / 8;
        let l1_size = size.div_ceil(per_l2 * cs);
        // Virtual cluster -> its bytes.
        let mut clusters: BTreeMap<u64, Vec<u8>> = BTreeMap::new();
        for (at, bytes) in &self.writes {
            for (i, b) in bytes.iter().enumerate() {
                let v = at + i as u64;
                clusters
                    .entry(v / cs)
                    .or_insert_with(|| vec![0; cs as usize])[(v % cs) as usize] = *b;
            }
        }
        let mut next_host = 2 * cs; // 0 header, 1 L1
        let mut l2_host: BTreeMap<u64, u64> = BTreeMap::new();
        let mut l2: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
        let mut data: Vec<(u64, Vec<u8>)> = Vec::new();
        for (vc, bytes) in &clusters {
            let l1i = vc / per_l2;
            l2_host.entry(l1i).or_insert_with(|| {
                let at = next_host;
                next_host += cs;
                at
            });
            let host = next_host;
            next_host += cs;
            l2.entry(l1i).or_insert_with(|| vec![0; per_l2 as usize])[(vc % per_l2) as usize] =
                host | (1 << 63);
            data.push((host, bytes.clone()));
        }
        let mut header = vec![0u8; 104];
        header[..4].copy_from_slice(&QCOW2_MAGIC);
        header[4..8].copy_from_slice(&3u32.to_be_bytes());
        header[20..24].copy_from_slice(&bits.to_be_bytes());
        header[24..32].copy_from_slice(&size.to_be_bytes());
        header[36..40].copy_from_slice(&(l1_size as u32).to_be_bytes());
        header[40..48].copy_from_slice(&cs.to_be_bytes());
        header[96..100].copy_from_slice(&4u32.to_be_bytes());
        header[100..104].copy_from_slice(&104u32.to_be_bytes());
        let mut l1_entries: BTreeMap<u64, u64> =
            l2_host.iter().map(|(i, h)| (*i, *h | (1 << 63))).collect();
        tweak(&mut header, &mut l1_entries);
        let mut file = File::create(path).unwrap();
        file.write_all(&header).unwrap();
        let mut l1 = vec![0u8; (l1_size * 8) as usize];
        for (i, e) in &l1_entries {
            l1[(*i * 8) as usize..(*i * 8 + 8) as usize].copy_from_slice(&e.to_be_bytes());
        }
        file.seek(SeekFrom::Start(cs)).unwrap();
        file.write_all(&l1).unwrap();
        for (i, table) in &l2 {
            file.seek(SeekFrom::Start(l2_host[i])).unwrap();
            let raw: Vec<u8> = table.iter().flat_map(|e| e.to_be_bytes()).collect();
            file.write_all(&raw).unwrap();
        }
        for (host, bytes) in &data {
            file.seek(SeekFrom::Start(*host)).unwrap();
            file.write_all(bytes).unwrap();
        }
    }
}

fn entry(name: &str, directory: bool, first: u32, size: u32) -> Vec<u8> {
    let mut e = vec![0u8; DIR_ENTRY];
    e[0] = name.len() as u8;
    e[1] = if directory { 0x10 } else { 0 };
    e[2..2 + name.len()].copy_from_slice(name.as_bytes());
    e[0x2C..0x30].copy_from_slice(&first.to_le_bytes());
    e[0x30..0x34].copy_from_slice(&size.to_le_bytes());
    e
}

fn folder(entries: &[Vec<u8>]) -> Vec<u8> {
    let mut out: Vec<u8> = entries.concat();
    out.extend_from_slice(&[0xFF; DIR_ENTRY]);
    out
}

fn utf16(text: &str) -> Vec<u8> {
    let mut out = vec![0xFF, 0xFE];
    out.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    out
}

const END: u32 = 0xFFFF_FFFF;

/// One game ("Halo", 4D530004) with one save ("Campaign") of three files,
/// one of them spanning two clusters; a deleted entry; and a game folder
/// with settings only.
fn console_drive() -> (Disk, Vec<u8>) {
    let mut d = Disk::default();
    let mut sb = vec![0u8; 18];
    sb[..4].copy_from_slice(b"FATX");
    sb[4..8].copy_from_slice(&0x1234_5678u32.to_le_bytes());
    sb[8..12].copy_from_slice(&SPC.to_le_bytes());
    sb[12..16].copy_from_slice(&1u32.to_le_bytes());
    d.put(DATA_PARTITION_OFFSET, &sb);
    let title_meta = utf16("TitleName=Halo\r\n");
    let save_meta = utf16("Name=Campaign\r\n");
    let data: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
    let mut deleted = entry("OLD", false, 9, 10);
    deleted[0] = 0xE5;
    d.cluster(1, &folder(&[entry("UDATA", true, 2, 0)]));
    d.cluster(
        2,
        &folder(&[
            entry("4D530004", true, 3, 0),
            entry("41560017", true, 10, 0),
        ]),
    );
    d.cluster(
        3,
        &folder(&[
            entry("TitleMeta.xbx", false, 4, title_meta.len() as u32),
            deleted,
            entry("0123456789AB", true, 5, 0),
        ]),
    );
    d.cluster(4, &title_meta);
    d.cluster(
        5,
        &folder(&[
            entry("SaveMeta.xbx", false, 6, save_meta.len() as u32),
            entry("SaveImage.xbx", false, 11, 5),
            entry("save.dat", false, 7, data.len() as u32),
        ]),
    );
    d.cluster(6, &save_meta);
    d.cluster(7, &data[..CLUSTER as usize]);
    d.cluster(8, &data[CLUSTER as usize..]);
    d.cluster(10, &folder(&[entry("TitleImage.xbx", false, 12, 3)]));
    d.cluster(11, b"image");
    d.cluster(12, b"pic");
    for (cluster, next) in [
        (1, END),
        (2, END),
        (3, END),
        (4, END),
        (5, END),
        (6, END),
        (7, 8),
        (8, END),
        (10, END),
        (11, END),
        (12, END),
    ] {
        d.link(cluster, next);
    }
    (d, data)
}

fn check_listing(listing: &DriveListing) {
    assert_eq!(listing.saves.len(), 1, "{listing:?}");
    let save = &listing.saves[0];
    assert_eq!(save.title_id, "4D530004");
    assert_eq!(save.title_name.as_deref(), Some("Halo"));
    assert_eq!(save.save_id, "0123456789AB");
    assert_eq!(save.save_name.as_deref(), Some("Campaign"));
    assert_eq!(save.files.len(), 3);
    assert_eq!(
        listing.titles_without_saves,
        vec![("41560017".to_string(), None)]
    );
}

fn digest(path: &Path) -> (Vec<u8>, std::time::SystemTime) {
    use sha2::{Digest, Sha256};
    let bytes = std::fs::read(path).unwrap();
    (
        Sha256::digest(&bytes).to_vec(),
        std::fs::metadata(path).unwrap().modified().unwrap(),
    )
}

#[test]
fn the_saves_on_a_raw_drive_are_listed_with_their_names_and_the_drive_is_unchanged() {
    let temp = tempdir().unwrap();
    let image = temp.path().join("xbox_hdd.img");
    console_drive().0.sparse_raw(&image);
    let before = std::fs::metadata(&image).unwrap().modified().unwrap();
    let listing = list_saves(&image).unwrap();
    assert_eq!(listing.format, ImageFormat::Raw);
    check_listing(&listing);
    assert_eq!(
        std::fs::metadata(&image).unwrap().modified().unwrap(),
        before
    );
}

#[test]
fn a_qcow2_drive_lists_the_same_saves_and_one_save_exports_byte_for_byte() {
    let temp = tempdir().unwrap();
    let image = temp.path().join("xbox_hdd.qcow2");
    let (disk, data) = console_drive();
    disk.qcow2(&image, |_, _| {});
    let before = digest(&image);
    let listing = list_saves(&image).unwrap();
    assert_eq!(listing.format, ImageFormat::Qcow2);
    check_listing(&listing);
    let out = temp.path().join("exported");
    std::fs::create_dir(&out).unwrap();
    let folder = export_save(&image, "4d530004", "0123456789ab", &out).unwrap();
    assert_eq!(folder, out.join("4D530004-0123456789AB"));
    assert_eq!(std::fs::read(folder.join("save.dat")).unwrap(), data);
    assert_eq!(
        std::fs::read(folder.join("SaveImage.xbx")).unwrap(),
        b"image"
    );
    // A second export never overwrites the first.
    assert!(export_save(&image, "4D530004", "0123456789AB", &out).is_err());
    assert_eq!(digest(&image), before, "the drive is only read");
    assert_eq!(
        export_save(&image, "4D530004", "FFFFFFFFFFFF", &out),
        Err(XboxDriveError::NotFound)
    );
}

#[test]
fn anything_not_an_xbox_drive_is_refused() {
    let temp = tempdir().unwrap();
    let small = temp.path().join("notes.img");
    std::fs::write(&small, b"not a drive").unwrap();
    assert_eq!(
        list_saves(&small).err(),
        Some(XboxDriveError::NotRecognised)
    );
    // Right size, no FATX: still refused.
    let blank = temp.path().join("blank.img");
    Disk::default().sparse_raw(&blank);
    assert_eq!(
        list_saves(&blank).err(),
        Some(XboxDriveError::NotRecognised)
    );
}

#[test]
fn qcow2_features_this_reader_does_not_follow_are_refused() {
    let temp = tempdir().unwrap();
    let (disk, _) = console_drive();
    let backing = temp.path().join("backing.qcow2");
    disk.qcow2(&backing, |h, _| {
        h[8..16].copy_from_slice(&200u64.to_be_bytes())
    });
    assert_eq!(
        list_saves(&backing).err(),
        Some(XboxDriveError::Unsupported("a backing file"))
    );
    let encrypted = temp.path().join("encrypted.qcow2");
    disk.qcow2(&encrypted, |h, _| {
        h[32..36].copy_from_slice(&2u32.to_be_bytes())
    });
    assert_eq!(
        list_saves(&encrypted).err(),
        Some(XboxDriveError::Unsupported("qcow2 encryption"))
    );
    let external = temp.path().join("external.qcow2");
    disk.qcow2(&external, |h, _| {
        h[72..80].copy_from_slice(&0b100u64.to_be_bytes())
    });
    assert!(matches!(
        list_saves(&external).err(),
        Some(XboxDriveError::Unsupported(_))
    ));
}

#[test]
fn a_looping_cluster_chain_is_reported_as_damage_not_followed() {
    let temp = tempdir().unwrap();
    let (mut disk, _) = console_drive();
    disk.link(7, 8);
    disk.link(8, 7);
    let image = temp.path().join("loop.img");
    disk.sparse_raw(&image);
    // Listing does not read file contents; exporting does and refuses.
    assert!(list_saves(&image).is_ok());
    let out = temp.path().join("out");
    std::fs::create_dir(&out).unwrap();
    assert!(matches!(
        export_save(&image, "4D530004", "0123456789AB", &out),
        Err(XboxDriveError::Damaged(_))
    ));
    assert!(
        !out.join("4D530004-0123456789AB").exists(),
        "nothing half written"
    );
}

#[test]
fn xbx_metadata_is_read_as_utf16_or_plain_text() {
    assert_eq!(
        meta_value(&utf16("TitleName=Halo 2\r\n"), "TitleName").as_deref(),
        Some("Halo 2")
    );
    assert_eq!(
        meta_value(b"Name=Slot 1\r\n", "Name").as_deref(),
        Some("Slot 1")
    );
    assert_eq!(meta_value(b"Other=1", "Name"), None);
}

struct Sees(EmulatorQuiescence);
impl QuiescenceProvider for Sees {
    fn observe(&self, binding: &DirectorySaveBinding) -> EmulatorQuiescence {
        assert_eq!(binding.emulator, "xemu");
        self.0
    }
}

/// Two xemu installations sharing one drive list it once; a running xemu
/// (or one EmuWiz cannot rule out) keeps every drive unread.
#[test]
fn every_xemu_drive_is_read_once_and_never_while_xemu_runs() {
    let temp = tempdir().unwrap();
    let image = temp.path().join("xbox_hdd.qcow2");
    console_drive().0.qcow2(&image, |_, _| {});
    let drives = vec![
        ("flatpak".to_string(), image.clone()),
        ("xemu-kvm".to_string(), image.clone()),
    ];
    let found = saves_on_drives(&drives, Some("xemu-kvm"), &Sees(EmulatorQuiescence::Closed));
    assert_eq!(found.len(), 1);
    assert_eq!(
        found[0].used_by,
        vec!["flatpak".to_string(), "xemu-kvm".to_string()]
    );
    assert!(found[0].in_use_by_play);
    let halo = saves_for_title(&found, "4d530004");
    assert_eq!(halo.len(), 1);
    assert_eq!(halo[0].1.save_name.as_deref(), Some("Campaign"));
    assert!(saves_for_title(&found, "41560017").is_empty());
    for state in [EmulatorQuiescence::Running, EmulatorQuiescence::Unknown] {
        let found = saves_on_drives(&drives, None, &Sees(state));
        assert!(found[0].listing.is_err(), "{state:?}");
    }
}

/// Putting a whole drive back names every save it touches, game by game:
/// the one played since goes back in time, a newer save is lost, a deleted
/// one comes back, and a save with the same name and size but different
/// bytes is still seen as changed.
#[test]
fn a_whole_drive_restore_lists_every_save_it_would_change() {
    let temp = tempdir().unwrap();
    let (backup_disk, data) = console_drive();
    let backup = temp.path().join("backup.qcow2");
    backup_disk.qcow2(&backup, |_, _| {});
    // Since the backup the Halo save was played: same size, new bytes.
    let (mut now_disk, _) = console_drive();
    let mut played = data.clone();
    played[5] ^= 0xFF;
    now_disk.cluster(7, &played[..CLUSTER as usize]);
    let current = temp.path().join("current.img");
    now_disk.sparse_raw(&current);
    let lines = compare_drives(&current, &backup).unwrap();
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].change, SaveChange::GoesBack);
    assert_eq!(lines[0].save.save_name.as_deref(), Some("Campaign"));
    // Same drive both ways: nothing changes.
    let same = compare_drives(&backup, &backup).unwrap();
    assert_eq!(same[0].change, SaveChange::Unchanged);
    // A drive without the save: putting the backup back brings it back,
    // and the other way round it would be lost.
    let (mut empty_disk, _) = console_drive();
    empty_disk.cluster(3, &folder(&[]));
    let empty = temp.path().join("empty.img");
    empty_disk.sparse_raw(&empty);
    assert_eq!(
        compare_drives(&empty, &backup).unwrap()[0].change,
        SaveChange::ComesBack
    );
    assert_eq!(
        compare_drives(&backup, &empty).unwrap()[0].change,
        SaveChange::Lost
    );
}

fn first_save_bytes(image: &Path) -> Vec<u8> {
    let out = tempdir().unwrap();
    let folder = export_save(image, "4D530004", "0123456789AB", out.path()).unwrap();
    std::fs::read(folder.join("save.dat")).unwrap()
}

/// The whole journey on a drive: back it up, play on, see exactly which
/// save goes back in time, put the backup back, then Undo to the played
/// drive. Nothing happens while xemu runs.
#[test]
fn a_whole_drive_goes_back_and_undo_returns_the_later_progress() {
    let temp = leasable_tempdir();
    let drive = temp.path().join("xemu").join("xbox_hdd.qcow2");
    std::fs::create_dir(drive.parent().unwrap()).unwrap();
    let (disk, data) = console_drive();
    disk.qcow2(&drive, |_, _| {});
    let snapshots = temp.path().join("snapshots");
    let backups = temp.path().join("restore-backups");
    let receipts = temp.path().join("restore-receipts");
    let closed = Sees(EmulatorQuiescence::Closed);
    let running = Sees(EmulatorQuiescence::Running);
    let eeprom = temp.path().join("xemu").join("eeprom.bin");
    std::fs::write(&eeprom, [7u8; 256]).unwrap();
    let consoles = temp.path().join("consoles");
    let context = DriveContext {
        drive: &drive,
        profile: "xemu-kvm",
        eeprom: Some(&eeprom),
        snapshot_root: &snapshots,
        console_root: &consoles,
        restore_backups: &backups,
    };
    assert!(backup_drive(&context, &running).is_err());
    let backup = backup_drive(&context, &closed).unwrap();
    assert_eq!(drive_backups(&drive, &snapshots), vec![backup.clone()]);
    assert!(drive_backups(&snapshots.join("elsewhere.qcow2"), &snapshots).is_empty());

    // Played since: the save's bytes change.
    let (mut played_disk, _) = console_drive();
    let mut played = data.clone();
    played[0] ^= 0xFF;
    played_disk.cluster(7, &played[..CLUSTER as usize]);
    std::fs::remove_file(&drive).unwrap();
    played_disk.qcow2(&drive, |_, _| {});
    assert_eq!(first_save_bytes(&drive), played);

    let preview = preview_drive_restore(&backup, &context, &closed).unwrap();
    assert_eq!(preview.console, ConsoleMatch::Same);
    assert_eq!(preview.lines.len(), 1);
    assert_eq!(preview.lines[0].change, SaveChange::GoesBack);
    assert!(
        restore_drive(
            &backup,
            &preview,
            &context,
            &backups,
            &receipts,
            &running,
            1_800_000_000
        )
        .is_err()
    );
    assert_eq!(
        first_save_bytes(&drive),
        played,
        "nothing changed while xemu ran"
    );
    let done = restore_drive(
        &backup,
        &preview,
        &context,
        &backups,
        &receipts,
        &closed,
        1_800_000_000,
    )
    .unwrap();
    assert!(!done.opened_during);
    let swap = done.swap;
    assert_eq!(first_save_bytes(&drive), data);
    // The drive as it was just before the restore is kept untouched, as an
    // ordinary backup that can be put back like any other.
    assert!(
        done.before
            .manifest
            .snapshot_id
            .ends_with(BEFORE_RESTORE_SUFFIX)
    );
    assert_eq!(
        first_save_bytes(&done.before.storage_path.join("files/xbox_hdd.qcow2")),
        played
    );
    assert_eq!(drive_backups(&drive, &snapshots).len(), 2);
    assert!(preview.space.enough());
    assert_eq!(
        preview.space.disks.len(),
        1,
        "every place is on one disk here, so the needs are added up"
    );
    let size = std::fs::metadata(&drive).unwrap().len();
    assert!(preview.space.disks[0].needed >= 2 * size);
    // A kept backup is deleted only for exactly this drive, when asked.
    assert!(
        delete_drive_backup(
            &done.before,
            &temp.path().join("other.qcow2"),
            &snapshots,
            &consoles
        )
        .is_err()
    );
    let kept_before = done.before.clone();
    // The stored backup is untouched and no staged copy is left beside the drive.
    assert!(backup.storage_path.join("files/xbox_hdd.qcow2").is_file());
    assert_eq!(
        std::fs::read_dir(drive.parent().unwrap()).unwrap().count(),
        2,
        "only the drive and the EEPROM: no staged copy left"
    );
    let listed = drive_restores(&drive, &backups, &receipts);
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].transaction_id, swap.receipt.transaction_id);

    undo_drive_restore(&swap.receipt, &closed).unwrap();
    assert_eq!(first_save_bytes(&drive), played);
    delete_drive_backup(&kept_before, &drive, &snapshots, &consoles).unwrap();
    assert!(!kept_before.storage_path.exists());
    assert_eq!(drive_backups(&drive, &snapshots), vec![backup.clone()]);

    // A different console identity now is said before any confirmation.
    std::fs::write(&eeprom, [8u8; 256]).unwrap();
    let preview = preview_drive_restore(&backup, &context, &closed).unwrap();
    assert_eq!(preview.console, ConsoleMatch::Different);
    let unknown = DriveContext {
        eeprom: None,
        ..context
    };
    let preview = preview_drive_restore(&backup, &unknown, &closed).unwrap();
    assert_eq!(preview.console, ConsoleMatch::Unknown);
}

/// A backup of one drive is never put onto another, and a confirmation
/// for one drive's state is refused once the drive has changed.
#[test]
fn a_drive_backup_only_goes_back_onto_the_same_unchanged_drive() {
    let temp = leasable_tempdir();
    let closed = Sees(EmulatorQuiescence::Closed);
    let (disk, _) = console_drive();
    let drive = temp.path().join("xbox_hdd.qcow2");
    disk.qcow2(&drive, |_, _| {});
    let other = temp.path().join("other.qcow2");
    disk.qcow2(&other, |_, _| {});
    let (snapshots, consoles) = (temp.path().join("s"), temp.path().join("c"));
    let b = temp.path().join("b");
    fn with<'a>(drive: &'a Path, roots: &'a (PathBuf, PathBuf, PathBuf)) -> DriveContext<'a> {
        DriveContext {
            drive,
            profile: "flatpak",
            eeprom: None,
            snapshot_root: &roots.0,
            console_root: &roots.1,
            restore_backups: &roots.2,
        }
    }
    let roots = (snapshots.clone(), consoles.clone(), b.clone());

    let backup = backup_drive(&with(&drive, &roots), &closed).unwrap();
    assert!(preview_drive_restore(&backup, &with(&other, &roots), &closed).is_err());
    let mut preview = preview_drive_restore(&backup, &with(&drive, &roots), &closed).unwrap();
    // Pretend the drive was different when the person confirmed.
    preview.decision.replace_sha256 = "0".repeat(64);
    assert!(
        restore_drive(
            &backup,
            &preview,
            &with(&drive, &roots),
            &b,
            &temp.path().join("r"),
            &closed,
            1
        )
        .is_err()
    );
    assert_eq!(
        std::fs::read_dir(temp.path())
            .unwrap()
            .filter(|e| {
                e.as_ref()
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("emuwiz-restore")
            })
            .count(),
        0,
        "a refused restore leaves no staged copy"
    );
}

/// Another process opening the drive for writing while a long step runs:
/// the kernel holds it back until the lease is released. The step notices
/// within moments, releases the lease so that program is not frozen (the
/// kernel would otherwise wait `fs.lease-break-time`, 45 s here), and the
/// step's last check fails, so nothing is changed. The same check is what
/// reports a write open that arrives just before the rename.
#[test]
fn a_program_opening_the_drive_for_writing_stops_the_step_and_is_not_held_up() {
    use std::time::{Duration, Instant};
    let temp = leasable_tempdir();
    let drive = temp.path().join("xbox_hdd.qcow2");
    std::fs::write(&drive, b"drive").unwrap();
    let closed = Sees(EmulatorQuiescence::Closed);
    let held = DriveClosed::prove(&closed, &drive).unwrap();
    // Never passes silently: without a kernel lease this test proves
    // nothing, so a machine that grants none must say so.
    assert!(
        held.kernel_backed(),
        "no kernel lease was granted on {}; this test needs one",
        drive.display()
    );
    assert!(held.still_closed());
    let waited = held.guard(|| {
        // A separate process opens the drive for writing (appending
        // nothing): `: >>` is held back by the kernel while the lease lasts.
        let started = Instant::now();
        let mut writer = std::process::Command::new("sh")
            .arg("-c")
            .arg(": >> \"$1\"")
            .arg("sh")
            .arg(&drive)
            .spawn()
            .unwrap();
        // The long step keeps running meanwhile.
        loop {
            if writer.try_wait().unwrap().is_some() {
                break started.elapsed();
            }
            assert!(
                started.elapsed() < Duration::from_secs(10),
                "writer held up"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    assert!(
        waited < Duration::from_secs(5),
        "released promptly: {waited:?}"
    );
    assert!(!held.still_closed(), "the step must not carry on");
    assert!(!held.lease_intact());
    assert_eq!(std::fs::read(&drive).unwrap(), b"drive");
}

// ------------------------------------------------- review #1183 (B1 to B6)

/// A temporary folder where the kernel grants file leases, as on a
/// player's disk: the usual temporary folder, or else /dev/shm (tmpfs).
/// Some build containers keep /tmp on overlayfs, where EmuWiz rightly
/// never trusts a lease. Panics, never skips, when neither works.
fn leasable_tempdir() -> tempfile::TempDir {
    use crate::memory_card_inventory::restore_guard::{CardLeaseAttempt, CardWriteLease};
    let grants = |dir: &tempfile::TempDir| {
        let probe = dir.path().join("probe");
        std::fs::write(&probe, b"probe").unwrap();
        let held = matches!(
            CardWriteLease::acquire(&probe, None),
            CardLeaseAttempt::Held(_)
        );
        std::fs::remove_file(&probe).unwrap();
        held
    };
    let usual = tempdir().unwrap();
    if grants(&usual) {
        return usual;
    }
    let shm = tempfile::tempdir_in("/dev/shm").expect("no lease-capable temporary folder");
    assert!(
        grants(&shm),
        "the kernel grants no file lease in {} or {}; these tests need one",
        usual.path().display(),
        shm.path().display()
    );
    shm
}

/// One restore set up on a fresh qcow2 drive: backed up, then played on.
struct Journey {
    temp: tempfile::TempDir,
    drive: PathBuf,
    snapshots: PathBuf,
    consoles: PathBuf,
    backups: PathBuf,
    receipts: PathBuf,
    data: Vec<u8>,
    played: Vec<u8>,
    backup: crate::save_snapshots::SaveSnapshot,
    /// Each restore runs at a later time (its kept copy is named by it).
    now: std::cell::Cell<u64>,
}

impl Journey {
    fn new() -> Self {
        let temp = leasable_tempdir();
        let drive = temp.path().join("xemu").join("xbox_hdd.qcow2");
        std::fs::create_dir(drive.parent().unwrap()).unwrap();
        let (disk, data) = console_drive();
        disk.qcow2(&drive, |_, _| {});
        let root = |name: &str| temp.path().join(name);
        let (snapshots, consoles, backups, receipts) = (
            root("snapshots"),
            root("consoles"),
            root("restore-backups"),
            root("restore-receipts"),
        );
        let backup = backup_drive(
            &DriveContext {
                drive: &drive,
                profile: "xemu-kvm",
                eeprom: None,
                snapshot_root: &snapshots,
                console_root: &consoles,
                restore_backups: &backups,
            },
            &Sees(EmulatorQuiescence::Closed),
        )
        .unwrap();
        let mut played = data.clone();
        played[0] ^= 0xFF;
        let (mut played_disk, _) = console_drive();
        played_disk.cluster(7, &played[..CLUSTER as usize]);
        std::fs::remove_file(&drive).unwrap();
        played_disk.qcow2(&drive, |_, _| {});
        Self {
            temp,
            drive,
            snapshots,
            consoles,
            backups,
            receipts,
            data,
            played,
            backup,
            now: std::cell::Cell::new(1_800_000_000),
        }
    }
    fn context(&self) -> DriveContext<'_> {
        DriveContext {
            drive: &self.drive,
            profile: "xemu-kvm",
            eeprom: None,
            snapshot_root: &self.snapshots,
            console_root: &self.consoles,
            restore_backups: &self.backups,
        }
    }
    fn preview(&self, observer: &dyn QuiescenceProvider) -> Result<DriveRestorePreview, String> {
        preview_drive_restore(&self.backup, &self.context(), observer)
    }
    fn restore(
        &self,
        preview: &DriveRestorePreview,
        observer: &dyn QuiescenceProvider,
    ) -> Result<DriveRestoreDone, String> {
        restore_drive(
            &self.backup,
            preview,
            &self.context(),
            &self.backups,
            &self.receipts,
            observer,
            {
                self.now.set(self.now.get() + 1);
                self.now.get()
            },
        )
    }
    fn beside_drive(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.drive.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }
}

/// Closed until the n-th question, then running: the last check before the
/// exchange must be what refuses (removing that check fails this test).
struct StartsAt {
    asked: std::cell::Cell<usize>,
    at: usize,
}
impl QuiescenceProvider for StartsAt {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        self.asked.set(self.asked.get() + 1);
        if self.asked.get() >= self.at {
            EmulatorQuiescence::Running
        } else {
            EmulatorQuiescence::Closed
        }
    }
}

#[test]
fn xemu_starting_at_the_last_moment_stops_the_restore_and_changes_nothing() {
    let j = Journey::new();
    let preview = j.preview(&Sees(EmulatorQuiescence::Closed)).unwrap();
    // Count the questions a whole restore asks, then start xemu just
    // before the last one.
    let counting = StartsAt {
        asked: std::cell::Cell::new(0),
        at: usize::MAX,
    };
    j.restore(&preview, &counting).unwrap();
    let asked = counting.asked.get();
    let j = Journey::new();
    let preview = j.preview(&Sees(EmulatorQuiescence::Closed)).unwrap();
    // The proof at the start, the backup's own check, and the swap's final
    // `still_safe` are all asked; the final one is the swap's last.
    let late = StartsAt {
        asked: std::cell::Cell::new(0),
        at: asked - 1,
    };
    let refused = j.restore(&preview, &late);
    assert!(refused.is_err(), "{refused:?}");
    assert_eq!(
        first_save_bytes(&j.drive),
        j.played,
        "the drive is unchanged"
    );
    assert!(
        !j.beside_drive()
            .iter()
            .any(|n| n.contains("emuwiz-restore")),
        "no staged copy left: {:?}",
        j.beside_drive()
    );
}

/// B1: a program opening the new drive right after the exchange (and
/// writing to it) is never answered by putting the old drive back under it.
#[test]
fn a_program_opening_the_new_drive_at_once_is_never_rolled_back_under() {
    use crate::save_snapshots::large_file_swap::AFTER_RENAME;
    let j = Journey::new();
    let closed = Sees(EmulatorQuiescence::Closed);
    let held = DriveClosed::prove(&closed, &j.drive).unwrap();
    assert!(held.kernel_backed(), "this test needs a kernel lease");
    drop(held);
    let preview = j.preview(&closed).unwrap();
    let drive = j.drive.clone();
    let exchanged = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let seen = exchanged.clone();
    AFTER_RENAME.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move || {
            seen.store(true, std::sync::atomic::Ordering::SeqCst);
            // Held back by the lease until EmuWiz releases it, then writes.
            let status = std::process::Command::new("sh")
                .arg("-c")
                .arg("printf x >> \"$1\"")
                .arg("sh")
                .arg(&drive)
                .spawn()
                .unwrap();
            std::mem::forget(status);
            std::thread::sleep(std::time::Duration::from_millis(300));
        }))
    });
    let result = j.restore(&preview, &closed);
    AFTER_RENAME.with(|hook| hook.borrow_mut().take());
    let message = result.unwrap_err();
    assert!(
        exchanged.load(std::sync::atomic::Ordering::SeqCst),
        "the restore stopped before the exchange, so this test proves nothing: {message}"
    );
    // Not reversed: the backup's drive is in place (plus what the program
    // wrote), and the message does not claim nothing changed.
    assert!(!message.starts_with("Nothing was changed"), "{message}");
    let bytes = std::fs::read(&j.drive).unwrap();
    let kept = std::fs::read(j.backup.storage_path.join("files/xbox_hdd.qcow2")).unwrap();
    assert!(
        bytes.starts_with(&kept),
        "the restored drive was not put back"
    );
}

/// B3: interrupted after the new drive is in place, the result says so.
#[test]
fn a_restore_interrupted_after_the_exchange_says_the_drive_was_changed() {
    use crate::save_snapshots::large_file_swap::{STOP, Stop};
    let j = Journey::new();
    let closed = Sees(EmulatorQuiescence::Closed);
    let preview = j.preview(&closed).unwrap();
    STOP.set(Some(Stop::AfterPlace));
    let message = j.restore(&preview, &closed).unwrap_err();
    assert!(message.contains("WAS changed"), "{message}");
    assert_eq!(first_save_bytes(&j.drive), j.data);
}

/// Interrupted after the backup, before the exchange: nothing changed, and
/// the drive keeps one name (no leftover link locks it out of leases).
#[test]
fn a_restore_interrupted_before_the_exchange_changes_nothing_and_can_run_again() {
    use crate::save_snapshots::large_file_swap::{STOP, Stop};
    use std::os::unix::fs::MetadataExt;
    let j = Journey::new();
    let closed = Sees(EmulatorQuiescence::Closed);
    let preview = j.preview(&closed).unwrap();
    STOP.set(Some(Stop::AfterBackup));
    let message = j.restore(&preview, &closed).unwrap_err();
    assert!(!message.contains("WAS changed"), "{message}");
    assert_eq!(first_save_bytes(&j.drive), j.played);
    assert_eq!(std::fs::metadata(&j.drive).unwrap().nlink(), 1);
    // A staged copy left by a crash is recognised and removed next time.
    std::fs::write(
        j.drive
            .parent()
            .unwrap()
            .join(".xbox_hdd.qcow2.emuwiz-restore-17"),
        b"left over",
    )
    .unwrap();
    let preview = j.preview(&closed).unwrap();
    let done = j.restore(&preview, &closed).unwrap();
    assert_eq!(done.leftovers_removed, 1);
    assert_eq!(first_save_bytes(&j.drive), j.data);
}

/// Undo keeps the drive's permissions, refuses after xemu has been used
/// since (naming why), and a finished restore is not offered again.
#[test]
fn undo_keeps_permissions_refuses_after_play_and_is_offered_once() {
    use std::os::unix::fs::PermissionsExt;
    let j = Journey::new();
    let closed = Sees(EmulatorQuiescence::Closed);
    std::fs::set_permissions(&j.drive, std::fs::Permissions::from_mode(0o600)).unwrap();
    let preview = j.preview(&closed).unwrap();
    let done = j.restore(&preview, &closed).unwrap();
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&j.drive), 0o600);

    // Played since: Undo would lose it, so it is refused with the reason.
    let mut drive_bytes = std::fs::read(&j.drive).unwrap();
    let restored = drive_bytes.clone();
    drive_bytes.push(1);
    std::fs::write(&j.drive, &drive_bytes).unwrap();
    let why = undo_drive_restore(&done.swap.receipt, &closed).unwrap_err();
    assert!(why.contains("changed since this restore"), "{why}");
    std::fs::write(&j.drive, &restored).unwrap();

    undo_drive_restore(&done.swap.receipt, &closed).unwrap();
    assert_eq!(first_save_bytes(&j.drive), j.played);
    assert_eq!(mode(&j.drive), 0o600, "Undo keeps the permissions");
    assert!(drive_restores(&j.drive, &j.backups, &j.receipts).is_empty());
}

/// B2 and linked drives: a drive with a second name, or reached through a
/// symbolic link, is never replaced; the reason is said.
#[test]
fn linked_drives_are_not_replaced() {
    let j = Journey::new();
    let closed = Sees(EmulatorQuiescence::Closed);
    let other = j.temp.path().join("second-name.qcow2");
    std::fs::hard_link(&j.drive, &other).unwrap();
    let why = j.preview(&closed).unwrap_err();
    assert!(why.contains("hard link"), "{why}");
    std::fs::remove_file(&other).unwrap();

    let real = j.temp.path().join("real.qcow2");
    std::fs::rename(&j.drive, &real).unwrap();
    std::os::unix::fs::symlink(&real, &j.drive).unwrap();
    let why = j.preview(&closed).unwrap_err();
    assert!(why.contains("link"), "{why}");
}

/// B6: a drive file over 4 GB is not offered a backup, with the reason.
#[test]
fn a_drive_over_four_gigabytes_is_not_offered_a_backup() {
    let temp = tempdir().unwrap();
    let drive = temp.path().join("xbox_hdd.img");
    let file = std::fs::File::create(&drive).unwrap();
    file.set_len(crate::save_snapshots::MAX_SNAPSHOT_BYTES + 1)
        .unwrap();
    let why = drive_backup_limit(&drive).unwrap();
    assert!(why.contains("4 GB"), "{why}");
    let snapshots = temp.path().join("s");
    let refused = backup_drive(
        &DriveContext {
            drive: &drive,
            profile: "xemu-kvm",
            eeprom: None,
            snapshot_root: &snapshots,
            console_root: &temp.path().join("c"),
            restore_backups: &temp.path().join("b"),
        },
        &Sees(EmulatorQuiescence::Closed),
    );
    assert_eq!(refused.unwrap_err(), why);
    assert!(!snapshots.exists());
}

/// B4: folders inside a save are listed, exported and compared, never
/// dropped; a cluster chain running into a free cluster is damage.
#[test]
fn folders_inside_a_save_are_kept_and_a_chain_into_a_free_cluster_is_damage() {
    let temp = tempdir().unwrap();
    let (mut disk, _) = console_drive();
    // Save folder 5 gains a subfolder "levels" (cluster 13) with one file.
    disk.cluster(
        5,
        &folder(&[
            entry(
                "SaveMeta.xbx",
                false,
                6,
                utf16(
                    "Name=Campaign
",
                )
                .len() as u32,
            ),
            entry("SaveImage.xbx", false, 11, 5),
            entry("save.dat", false, 7, 20_000),
            entry("levels", true, 13, 0),
        ]),
    );
    disk.cluster(13, &folder(&[entry("level1.bin", false, 14, 4)]));
    disk.cluster(14, b"lvl1");
    disk.link(13, END);
    disk.link(14, END);
    let image = temp.path().join("sub.img");
    disk.sparse_raw(&image);
    let listing = list_saves(&image).unwrap();
    assert!(
        listing.saves[0]
            .files
            .iter()
            .any(|(name, size)| name == "levels/level1.bin" && *size == 4),
        "{:?}",
        listing.saves[0].files
    );
    let out = temp.path().join("out");
    std::fs::create_dir(&out).unwrap();
    let folder_out = export_save(&image, "4D530004", "0123456789AB", &out).unwrap();
    assert_eq!(
        std::fs::read(folder_out.join("levels/level1.bin")).unwrap(),
        b"lvl1"
    );

    // The same drive with only the nested file changed: the change is seen.
    let mut changed = disk;
    changed.cluster(14, b"lvl2");
    let other = temp.path().join("sub2.img");
    changed.sparse_raw(&other);
    let lines = compare_drives(&other, &image).unwrap();
    assert!(
        lines.iter().any(|l| l.change == SaveChange::GoesBack),
        "{lines:?}"
    );

    // A chain whose next link is a free cluster is damage, not an end.
    let (mut broken, _) = console_drive();
    broken.link(7, 9); // cluster 9 is free (its link is 0)
    let image = temp.path().join("free.img");
    broken.sparse_raw(&image);
    let out = temp.path().join("out2");
    std::fs::create_dir(&out).unwrap();
    assert!(matches!(
        export_save(&image, "4D530004", "0123456789AB", &out),
        Err(XboxDriveError::Damaged(_))
    ));
}

/// B5: xemu's own snapshots inside the drive are counted for the warning.
#[test]
fn the_restore_preview_counts_xemus_own_snapshots() {
    let j = Journey::new();
    let preview = j.preview(&Sees(EmulatorQuiescence::Closed)).unwrap();
    assert_eq!(preview.emulator_snapshots, Some(0));
    let mut bytes = std::fs::read(&j.drive).unwrap();
    bytes[60..64].copy_from_slice(&2u32.to_be_bytes());
    let elsewhere = j.temp.path().join("snap.qcow2");
    std::fs::write(&elsewhere, &bytes).unwrap();
    assert_eq!(emulator_snapshot_count(&elsewhere), Some(2));
}

/// Where the system grants no lease on the drive, a restore (and an Undo)
/// is refused with the real reason, and nothing changes. Reading and
/// backing up still work on the process scan alone.
#[test]
fn without_a_kernel_lease_a_drive_is_never_replaced() {
    use crate::memory_card_inventory::restore_guard::LEASES_DISABLED;
    let j = Journey::new();
    let closed = Sees(EmulatorQuiescence::Closed);
    LEASES_DISABLED.with(|off| off.set(true));
    let preview = j.preview(&closed);
    let refused = preview.as_ref().map(|p| j.restore(p, &closed));
    LEASES_DISABLED.with(|off| off.set(false));
    let why = refused.unwrap().unwrap_err();
    assert!(why.contains("did not grant EmuWiz a lease"), "{why}");
    assert_eq!(first_save_bytes(&j.drive), j.played, "nothing changed");
}

/// N1: Undo stays offered while the drive holds what the restore put there,
/// whatever marker an earlier Undo left: after restoring the same backup
/// again (the same record is reused), and after an Undo that failed before
/// it changed anything.
#[test]
fn undo_stays_offered_until_it_has_really_happened() {
    let j = Journey::new();
    let closed = Sees(EmulatorQuiescence::Closed);
    // Restore, Undo, then the same restore again: its Undo is offered.
    let preview = j.preview(&closed).unwrap();
    let done = j.restore(&preview, &closed).unwrap();
    undo_drive_restore(&done.swap.receipt, &closed).unwrap();
    assert_eq!(first_save_bytes(&j.drive), j.played);
    let preview = j.preview(&closed).unwrap();
    let again = j.restore(&preview, &closed).unwrap();
    let offered = drive_restores(&j.drive, &j.backups, &j.receipts);
    assert_eq!(offered.len(), 1, "the repeated restore's Undo is offered");
    let undone = undo_drive_restore(&offered[0], &closed).unwrap();
    assert!(!undone.opened_during);
    assert_eq!(first_save_bytes(&j.drive), j.played);
    assert!(drive_restores(&j.drive, &j.backups, &j.receipts).is_empty());

    // An Undo that fails before the exchange (the copy it puts back cannot
    // be read) changes nothing, says so, and is offered again.
    let preview = j.preview(&closed).unwrap();
    j.restore(&preview, &closed).unwrap();
    let receipt = drive_restores(&j.drive, &j.backups, &j.receipts)
        .pop()
        .unwrap();
    fn find(folder: &Path, name: &str) -> Option<PathBuf> {
        for entry in std::fs::read_dir(folder).ok()?.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if let Some(found) = find(&path, name) {
                    return Some(found);
                }
            } else if path.file_name().is_some_and(|n| n == name) {
                return Some(path);
            }
        }
        None
    }
    let kept = find(
        receipt.backup_snapshot_path.as_ref().unwrap(),
        "xbox_hdd.qcow2",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o000)).unwrap();
    if std::fs::read(&kept).is_ok() {
        // Root reads any file, so the unreadable backup cannot be made here.
        eprintln!(
            "NOT RUN: the unreadable-backup part of this test (the test runs as root, which can read any file)"
        );
    } else {
        let why = undo_drive_restore(&receipt, &closed).unwrap_err();
        assert!(why.starts_with("Nothing was changed"), "{why}");
        assert_eq!(first_save_bytes(&j.drive), j.data);
        assert_eq!(
            drive_restores(&j.drive, &j.backups, &j.receipts).len(),
            1,
            "the failed Undo is offered again"
        );
    }
    std::fs::set_permissions(&kept, std::fs::Permissions::from_mode(0o600)).unwrap();
    undo_drive_restore(&receipt, &closed).unwrap();
    assert_eq!(first_save_bytes(&j.drive), j.played);
    let _ = again;
}

/// A save over EmuWiz's limits is not damage: it is listed as too big,
/// the other saves are still listed and the drive is still backed up.
#[test]
fn a_save_too_big_to_read_is_listed_and_the_drive_still_backed_up() {
    let temp = tempdir().unwrap();
    let (mut disk, _) = console_drive();
    // A second save (cluster 15) whose one file claims 300 MB.
    disk.cluster(
        3,
        &folder(&[
            entry("0123456789AB", true, 5, 0),
            entry("BA9876543210", true, 15, 0),
        ]),
    );
    disk.cluster(
        15,
        &folder(&[entry("huge.bin", false, 16, 300 * 1024 * 1024)]),
    );
    disk.link(15, END);
    disk.link(16, END);
    // qcow2, as xemu keeps it: a raw drive is too big to back up.
    let image = temp.path().join("xbox_hdd.qcow2");
    disk.qcow2(&image, |_, _| {});
    let listing = list_saves(&image).unwrap();
    assert_eq!(listing.saves.len(), 2, "{listing:?}");
    let huge = listing
        .saves
        .iter()
        .find(|s| s.save_id == "BA9876543210")
        .unwrap();
    assert!(huge.too_large.as_deref().is_some_and(|w| w.contains("MB")));
    let normal = listing
        .saves
        .iter()
        .find(|s| s.save_id == "0123456789AB")
        .unwrap();
    assert_eq!(normal.too_large, None);
    assert_eq!(normal.files.len(), 3);
    let root = |name: &str| temp.path().join(name);
    let (snapshots, consoles, backups) = (root("s"), root("c"), root("b"));
    backup_drive(
        &DriveContext {
            drive: &image,
            profile: "xemu-kvm",
            eeprom: None,
            snapshot_root: &snapshots,
            console_root: &consoles,
            restore_backups: &backups,
        },
        &Sees(EmulatorQuiescence::Closed),
    )
    .unwrap();
}

/// A full disk: the preview says how much is needed where, and the restore
/// is refused before anything changes.
#[test]
fn a_full_disk_stops_the_restore_before_anything_changes() {
    use super::whole_drive::FREE_BYTES;
    let j = Journey::new();
    let closed = Sees(EmulatorQuiescence::Closed);
    let preview = j.preview(&closed).unwrap();
    FREE_BYTES.with(|free| free.set(Some(1024)));
    let short = j.preview(&closed);
    let refused = j.restore(&preview, &closed);
    FREE_BYTES.with(|free| free.set(None));
    let short = short.unwrap();
    assert!(!short.space.enough(), "{:?}", short.space);
    let why = refused.unwrap_err();
    assert!(
        why.starts_with("Not enough free space") && why.contains("Nothing was changed"),
        "{why}"
    );
    assert_eq!(first_save_bytes(&j.drive), j.played);
    assert!(drive_restores(&j.drive, &j.backups, &j.receipts).is_empty());
    assert!(
        !j.beside_drive()
            .iter()
            .any(|n| n.contains("emuwiz-restore")),
        "{:?}",
        j.beside_drive()
    );
}

/// Undo interrupted right after the earlier drive was put in place: the
/// player is told the drive WAS changed (it is the earlier drive, complete),
/// never that nothing changed, and the finished Undo is not offered again.
#[test]
fn an_undo_failing_after_its_rename_says_the_drive_was_changed() {
    use crate::save_snapshots::UNDO_FAILS_AFTER_RENAME;
    let j = Journey::new();
    let closed = Sees(EmulatorQuiescence::Closed);
    let preview = j.preview(&closed).unwrap();
    let done = j.restore(&preview, &closed).unwrap();
    UNDO_FAILS_AFTER_RENAME.with(|fail| fail.set(true));
    let why = undo_drive_restore(&done.swap.receipt, &closed).unwrap_err();
    UNDO_FAILS_AFTER_RENAME.with(|fail| fail.set(false));
    assert!(why.starts_with("The Undo WAS done"), "{why}");
    assert!(!why.contains("Kept before the restore"), "{why}");
    assert_eq!(first_save_bytes(&j.drive), j.played);
    assert!(drive_restores(&j.drive, &j.backups, &j.receipts).is_empty());
}

/// The disk filling up part way through the restore's copy: nothing on the
/// drive changes, the half-written copy is removed, and the restore can run
/// again once there is room.
#[test]
fn a_disk_filling_during_the_restore_copy_changes_nothing() {
    use super::whole_drive::DRIVE_COPY_FAILS_MIDWAY;
    let j = Journey::new();
    let closed = Sees(EmulatorQuiescence::Closed);
    let preview = j.preview(&closed).unwrap();
    DRIVE_COPY_FAILS_MIDWAY.with(|fail| fail.set(true));
    let refused = j.restore(&preview, &closed);
    DRIVE_COPY_FAILS_MIDWAY.with(|fail| fail.set(false));
    let why = refused.unwrap_err();
    assert!(
        why.contains("the disk is full") && why.ends_with("Nothing was changed."),
        "{why}"
    );
    assert_eq!(first_save_bytes(&j.drive), j.played);
    assert!(drive_restores(&j.drive, &j.backups, &j.receipts).is_empty());
    assert!(
        !j.beside_drive()
            .iter()
            .any(|n| n.contains("emuwiz-restore")),
        "{:?}",
        j.beside_drive()
    );
    let preview = j.preview(&closed).unwrap();
    j.restore(&preview, &closed).unwrap();
    assert_eq!(first_save_bytes(&j.drive), j.data);
}

/// The disk filling up part way through Undo's copy: the restored drive
/// stays as it is, the player is told nothing changed, and Undo is still
/// offered and works once there is room.
#[test]
fn a_disk_filling_during_the_undo_copy_changes_nothing() {
    use crate::save_snapshots::COPY_FAILS_MIDWAY;
    let j = Journey::new();
    let closed = Sees(EmulatorQuiescence::Closed);
    let preview = j.preview(&closed).unwrap();
    let done = j.restore(&preview, &closed).unwrap();
    COPY_FAILS_MIDWAY.with(|fail| fail.set(true));
    let refused = undo_drive_restore(&done.swap.receipt, &closed);
    COPY_FAILS_MIDWAY.with(|fail| fail.set(false));
    let why = refused.unwrap_err();
    assert!(why.starts_with("Nothing was changed"), "{why}");
    assert_eq!(first_save_bytes(&j.drive), j.data);
    assert_eq!(drive_restores(&j.drive, &j.backups, &j.receipts).len(), 1);
    assert!(
        !j.beside_drive().iter().any(|n| n.contains("undo")),
        "{:?}",
        j.beside_drive()
    );
    undo_drive_restore(&done.swap.receipt, &closed).unwrap();
    assert_eq!(first_save_bytes(&j.drive), j.played);
}

// ---------------------------------------------------------------------------
// One game's backup
// ---------------------------------------------------------------------------

/// The save file's folder entry with an attribute and three timestamps, so
/// a backup can be seen keeping them byte for byte.
fn dated_save_entry(size: u32) -> Vec<u8> {
    let mut e = entry("save.dat", false, 7, size);
    e[1] = 0x01; // read-only
    e[0x34..0x38].copy_from_slice(&0x5A21_6C3Bu32.to_le_bytes());
    e[0x38..0x3C].copy_from_slice(&0x5A22_7D4Cu32.to_le_bytes());
    e[0x3C..0x40].copy_from_slice(&0x5A23_8E5Du32.to_le_bytes());
    e
}

/// `console_drive` plus game data for Halo (`TDATA/4D530004/dlc.bin`) and a
/// dated save entry.
fn game_drive() -> (Disk, Vec<u8>, Vec<u8>) {
    let (mut d, data) = console_drive();
    let save_meta_len = utf16("Name=Campaign\r\n").len() as u32;
    let dated = dated_save_entry(data.len() as u32);
    d.cluster(
        5,
        &folder(&[
            entry("SaveMeta.xbx", false, 6, save_meta_len),
            entry("SaveImage.xbx", false, 11, 5),
            dated.clone(),
        ]),
    );
    d.cluster(
        1,
        &folder(&[entry("UDATA", true, 2, 0), entry("TDATA", true, 13, 0)]),
    );
    d.cluster(13, &folder(&[entry("4D530004", true, 14, 0)]));
    d.cluster(14, &folder(&[entry("dlc.bin", false, 15, 4)]));
    d.cluster(15, b"DLC!");
    for cluster in [13, 14, 15] {
        d.link(cluster, END);
    }
    (d, data, dated)
}

fn sha_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

fn hex_of(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

#[test]
fn one_games_saves_are_backed_up_with_checksums_and_entries_and_the_drive_is_only_read() {
    let temp = tempdir().unwrap();
    let image = temp.path().join("xbox_hdd.qcow2");
    let (disk, data, dated) = game_drive();
    disk.qcow2(&image, |_, _| {});
    let before = digest(&image);
    let root = temp.path().join(GAME_BACKUP_FOLDER);
    let closed = Sees(EmulatorQuiescence::Closed);

    let sizes = measure_game(&image, "4d530004").unwrap();
    assert_eq!(sizes.title_name.as_deref(), Some("Halo"));
    assert_eq!(sizes.saves_files, 4);
    let title_data = sizes.title_data.clone().unwrap();
    assert_eq!((title_data.bytes, title_data.files), (4, 1));
    assert!(!title_data.is_large() && title_data.too_large.is_none());
    assert!(
        measure_game(&image, "41560017")
            .unwrap()
            .title_data
            .is_none(),
        "a game without game data says so"
    );

    // Saves only.
    let saves_only = backup_game(&image, "4d530004", false, &root, 100, &closed).unwrap();
    let m = &saves_only.manifest;
    assert_eq!(m.title_id, "4D530004");
    assert_eq!(m.title_name.as_deref(), Some("Halo"));
    assert_eq!(m.title_data, TitleDataChoice::NotIncluded);
    assert_eq!(m.drive, image);
    assert_eq!(m.drive_sha256, sha_hex(&std::fs::read(&image).unwrap()));
    assert!(m.items.iter().all(|i| i.path.starts_with("UDATA/4D530004")));
    let save = m
        .items
        .iter()
        .find(|i| i.path == "UDATA/4D530004/0123456789AB/save.dat")
        .unwrap();
    assert_eq!(save.sha256.as_deref(), Some(sha_hex(&data).as_str()));
    assert_eq!(
        save.fatx_entry,
        hex_of(&dated),
        "attributes and timestamps kept"
    );
    assert!(
        m.items
            .iter()
            .any(|i| i.folder && i.path == "UDATA/4D530004/0123456789AB")
    );
    assert_eq!(saves_only.save_count(), 1);
    assert_eq!(
        std::fs::read(
            saves_only
                .folder
                .join("UDATA/4D530004/0123456789AB/save.dat")
        )
        .unwrap(),
        data
    );
    assert_eq!(
        std::fs::read(saves_only.folder.join(GAME_BACKUP_MANIFEST))
            .map(|b| serde_json::from_slice::<GameBackupManifest>(&b).unwrap())
            .unwrap(),
        *m
    );

    // With the game's data, as a separate choice; the first backup stays.
    let with_data = backup_game(&image, "4D530004", true, &root, 200, &closed).unwrap();
    assert_eq!(with_data.manifest.title_data, TitleDataChoice::Included);
    assert_eq!(
        std::fs::read(with_data.folder.join("TDATA/4D530004/dlc.bin")).unwrap(),
        b"DLC!"
    );
    assert_eq!(
        game_backups(&root, "4d530004"),
        vec![with_data.clone(), saves_only.clone()],
        "newest first, nothing replaced"
    );
    assert!(game_backups(&root, "41560017").is_empty());
    // A game folder with settings only has no save to back up.
    assert!(backup_game(&image, "41560017", true, &root, 300, &closed).is_err());

    // xemu running: refused, nothing new kept.
    assert!(
        backup_game(
            &image,
            "4D530004",
            false,
            &root,
            400,
            &Sees(EmulatorQuiescence::Running)
        )
        .is_err()
    );
    assert_eq!(game_backups(&root, "4D530004").len(), 2);
    assert_eq!(digest(&image), before, "the drive was only read");
}

#[test]
fn a_drive_opened_during_the_copy_is_refused_and_nothing_is_kept() {
    let temp = tempdir().unwrap();
    let image = temp.path().join("xbox_hdd.qcow2");
    game_drive().0.qcow2(&image, |_, _| {});
    let root = temp.path().join(GAME_BACKUP_FOLDER);
    // Closed at the start, running by the check after the copy.
    let starts = StartsAt {
        asked: std::cell::Cell::new(0),
        at: 2,
    };
    let refused = backup_game(&image, "4D530004", true, &root, 100, &starts);
    assert!(refused.unwrap_err().contains("was not kept"));
    assert!(game_backups(&root, "4D530004").is_empty());
    let left: Vec<_> = std::fs::read_dir(root.join("4D530004"))
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert!(left.is_empty(), "no unfinished copy left: {left:?}");
}

/// EmuWiz dev.10.4 and dev.10.5 list drive backups from the snapshot root
/// (and its checked copies) only: a game backup must never appear there as
/// a whole drive, so it is never offered as one to restore.
#[test]
fn older_emuwiz_never_lists_a_game_backup_as_a_drive_backup() {
    use crate::save_snapshots::history::{list_snapshots, list_snapshots_and_checked_copies};
    let temp = tempdir().unwrap();
    let image = temp.path().join("xbox_hdd.qcow2");
    game_drive().0.qcow2(&image, |_, _| {});
    let snapshots = temp.path().join("snapshots");
    let root = game_backup_root_beside(&snapshots);
    assert_eq!(root, temp.path().join(GAME_BACKUP_FOLDER));
    assert_ne!(
        root,
        crate::save_snapshots::checked_copy_root_beside(&snapshots)
    );
    let made = backup_game(
        &image,
        "4D530004",
        true,
        &root,
        100,
        &Sees(EmulatorQuiescence::Closed),
    )
    .unwrap();
    assert!(made.folder.starts_with(&root));
    assert!(list_snapshots(&snapshots).snapshots.is_empty());
    assert!(
        list_snapshots_and_checked_copies(&snapshots)
            .snapshots
            .is_empty()
    );
    // Even pointed straight at the game backups, the snapshot history
    // (which reads only `manifest.json`) finds nothing to restore.
    assert!(list_snapshots(&root).snapshots.is_empty());
    assert!(drive_backups(&image, &snapshots).is_empty());
    assert!(drive_backups(&image, &root).is_empty());
}

/// Only the game's own data is damaged: its saves are still measured and
/// backed up, and the reason is kept for the page to show.
#[test]
fn damaged_game_data_never_blocks_backing_up_the_saves() {
    let temp = tempdir().unwrap();
    let image = temp.path().join("xbox_hdd.qcow2");
    let (mut disk, data, _) = game_drive();
    disk.cluster(14, &folder(&[entry("dl/c.bin", false, 15, 4)]));
    disk.qcow2(&image, |_, _| {});
    let sizes = measure_game(&image, "4D530004").unwrap();
    assert_eq!(sizes.saves_files, 4, "the saves are still measured");
    let title_data = sizes.title_data.unwrap();
    assert!(
        title_data.damaged.is_some() && title_data.too_large.is_none(),
        "{title_data:?}"
    );
    let root = temp.path().join(GAME_BACKUP_FOLDER);
    let made = backup_game(
        &image,
        "4D530004",
        false,
        &root,
        100,
        &Sees(EmulatorQuiescence::Closed),
    )
    .unwrap();
    assert_eq!(made.manifest.title_data, TitleDataChoice::NotIncluded);
    assert_eq!(
        std::fs::read(made.folder.join("UDATA/4D530004/0123456789AB/save.dat")).unwrap(),
        data
    );
}

/// A damaged folder listing the same save folder twice is refused, never
/// merged into one folder that looks like a good backup.
#[test]
fn a_save_folder_listed_twice_is_refused_not_merged() {
    let temp = tempdir().unwrap();
    let image = temp.path().join("xbox_hdd.qcow2");
    let (mut disk, _, _) = game_drive();
    let title_meta = utf16("TitleName=Halo\r\n");
    disk.cluster(
        3,
        &folder(&[
            entry("TitleMeta.xbx", false, 4, title_meta.len() as u32),
            entry("0123456789AB", true, 5, 0),
            entry("0123456789AB", true, 16, 0),
        ]),
    );
    disk.cluster(16, &folder(&[entry("other.dat", false, 17, 5)]));
    disk.cluster(17, b"other");
    disk.link(16, END);
    disk.link(17, END);
    disk.qcow2(&image, |_, _| {});
    let root = temp.path().join(GAME_BACKUP_FOLDER);
    let why = backup_game(
        &image,
        "4D530004",
        false,
        &root,
        100,
        &Sees(EmulatorQuiescence::Closed),
    )
    .unwrap_err();
    assert!(why.contains("twice"), "{why}");
    assert!(game_backups(&root, "4D530004").is_empty());
    assert_eq!(
        std::fs::read_dir(root.join("4D530004")).unwrap().count(),
        0,
        "no unfinished copy left"
    );
}

/// Cancel keeps nothing and leaves the drive as it was.
#[test]
fn a_cancelled_game_backup_keeps_nothing() {
    use std::sync::atomic::AtomicBool;
    let temp = tempdir().unwrap();
    let image = temp.path().join("xbox_hdd.qcow2");
    game_drive().0.qcow2(&image, |_, _| {});
    let before = digest(&image);
    let root = temp.path().join(GAME_BACKUP_FOLDER);
    let why = backup_game_cancellable(
        &image,
        "4D530004",
        true,
        &root,
        100,
        &Sees(EmulatorQuiescence::Closed),
        &AtomicBool::new(true),
    )
    .unwrap_err();
    assert_eq!(why, GAME_BACKUP_CANCELLED);
    assert!(game_backups(&root, "4D530004").is_empty());
    let left = std::fs::read_dir(root.join("4D530004"))
        .map(|d| d.count())
        .unwrap_or(0);
    assert_eq!(left, 0, "no unfinished copy left");
    assert_eq!(digest(&image), before);
}

/// Too little free space is refused before anything is copied.
#[test]
fn a_game_backup_without_room_is_refused_before_copying() {
    use super::whole_drive::FREE_BYTES;
    let temp = tempdir().unwrap();
    let image = temp.path().join("xbox_hdd.qcow2");
    game_drive().0.qcow2(&image, |_, _| {});
    let root = temp.path().join(GAME_BACKUP_FOLDER);
    FREE_BYTES.with(|free| free.set(Some(1024)));
    let refused = backup_game(
        &image,
        "4D530004",
        true,
        &root,
        100,
        &Sees(EmulatorQuiescence::Closed),
    );
    FREE_BYTES.with(|free| free.set(None));
    let why = refused.unwrap_err();
    assert!(why.starts_with("Not enough free space"), "{why}");
    assert!(why.contains("Nothing was copied"), "{why}");
    assert_eq!(std::fs::read_dir(root.join("4D530004")).unwrap().count(), 0);
}

/// Review of #1235 (F1): the drive changes after the save folders were
/// listed but before the first hash, on a drive without a kernel lease (a
/// network drive). Both hashes then match, so only listing again after the
/// first hash notices: refused, nothing kept.
#[test]
fn a_drive_changed_between_listing_and_hashing_is_refused_and_nothing_is_kept() {
    use super::game_backup::AFTER_FIRST_LISTING;
    use crate::memory_card_inventory::restore_guard::LEASES_DISABLED;
    fn shorter_save(image: &Path) {
        let (mut disk, _, _) = game_drive();
        let save_meta_len = utf16("Name=Campaign\r\n").len() as u32;
        disk.cluster(
            5,
            &folder(&[
                entry("SaveMeta.xbx", false, 6, save_meta_len),
                entry("SaveImage.xbx", false, 11, 5),
                dated_save_entry(100),
            ]),
        );
        disk.qcow2(image, |_, _| {});
    }
    let temp = tempdir().unwrap();
    let image = temp.path().join("xbox_hdd.qcow2");
    game_drive().0.qcow2(&image, |_, _| {});
    let root = temp.path().join(GAME_BACKUP_FOLDER);
    LEASES_DISABLED.with(|off| off.set(true));
    AFTER_FIRST_LISTING.with(|hook| hook.set(Some(shorter_save)));
    let refused = backup_game(
        &image,
        "4D530004",
        false,
        &root,
        100,
        &Sees(EmulatorQuiescence::Closed),
    );
    AFTER_FIRST_LISTING.with(|hook| hook.set(None));
    LEASES_DISABLED.with(|off| off.set(false));
    let why = refused.unwrap_err();
    assert!(
        why.contains("drive changed") && why.contains("nothing was kept"),
        "{why}"
    );
    assert!(game_backups(&root, "4D530004").is_empty());
    assert_eq!(
        std::fs::read_dir(root.join("4D530004")).unwrap().count(),
        0,
        "no unfinished copy left"
    );
}

/// Review of #1235 (b): a damaged drive listing the game's folder twice
/// (two UDATA/<title id> or two TDATA folders) is refused as damage, never
/// one of them picked.
#[test]
fn a_title_folder_listed_twice_is_refused_as_damage() {
    let temp = tempdir().unwrap();
    let root = temp.path().join(GAME_BACKUP_FOLDER);
    let closed = Sees(EmulatorQuiescence::Closed);

    let twice = temp.path().join("udata_twice.qcow2");
    let (mut disk, _, _) = game_drive();
    disk.cluster(
        2,
        &folder(&[
            entry("4D530004", true, 3, 0),
            entry("4d530004", true, 10, 0),
        ]),
    );
    disk.qcow2(&twice, |_, _| {});
    let why = backup_game(&twice, "4D530004", false, &root, 100, &closed).unwrap_err();
    assert!(why.contains("UDATA/4D530004 twice"), "{why}");
    assert!(measure_game(&twice, "4D530004").is_err());

    let tdata_twice = temp.path().join("tdata_twice.qcow2");
    let (mut disk, _, _) = game_drive();
    disk.cluster(
        1,
        &folder(&[
            entry("UDATA", true, 2, 0),
            entry("TDATA", true, 13, 0),
            entry("TDATA", true, 13, 0),
        ]),
    );
    disk.qcow2(&tdata_twice, |_, _| {});
    let why = backup_game(&tdata_twice, "4D530004", true, &root, 200, &closed).unwrap_err();
    assert!(why.contains("TDATA twice"), "{why}");
    // The saves alone are still offered, with the reason.
    let sizes = measure_game(&tdata_twice, "4D530004").unwrap();
    assert!(
        sizes
            .title_data
            .and_then(|t| t.damaged)
            .is_some_and(|d| d.contains("TDATA twice"))
    );
    assert!(game_backups(&root, "4D530004").is_empty());
}

/// A second whole-drive backup "B" of the journey's drive whose first save
/// differs from both the played drive (X) and the journey's backup (A); the
/// drive is left as the played one. Backups are named by the second, so this
/// one waits a moment past the journey's.
fn second_backup(j: &Journey) -> (crate::save_snapshots::SaveSnapshot, Vec<u8>) {
    let mut other = j.data.clone();
    other[1] ^= 0x5A;
    let played = std::fs::read(&j.drive).unwrap();
    let (mut disk, _) = console_drive();
    disk.cluster(7, &other[..CLUSTER as usize]);
    std::fs::remove_file(&j.drive).unwrap();
    disk.qcow2(&j.drive, |_, _| {});
    std::thread::sleep(std::time::Duration::from_millis(1100));
    let b = backup_drive(&j.context(), &Sees(EmulatorQuiescence::Closed)).unwrap();
    let wanted = first_save_bytes(&j.drive);
    std::fs::remove_file(&j.drive).unwrap();
    std::fs::write(&j.drive, played).unwrap();
    (b, wanted)
}

fn restore_backup(j: &Journey, snapshot: &crate::save_snapshots::SaveSnapshot) {
    let closed = Sees(EmulatorQuiescence::Closed);
    let preview = preview_drive_restore(snapshot, &j.context(), &closed).unwrap();
    j.now.set(j.now.get() + 1);
    restore_drive(
        snapshot,
        &preview,
        &j.context(),
        &j.backups,
        &j.receipts,
        &closed,
        j.now.get(),
    )
    .unwrap();
}

/// Review B1 (2026-12-24), Xbox drive: each Undo takes the first listed
/// record, as the page's "Undo last drive restore" does.
fn undo_first_listed(j: &Journey) {
    let first = drive_restores(&j.drive, &j.backups, &j.receipts)
        .into_iter()
        .next()
        .expect("an Undo is offered");
    undo_drive_restore(&first, &Sees(EmulatorQuiescence::Closed)).unwrap();
}

/// X, then A, B, A: three Undos end at the played drive X.
#[test]
fn three_drive_undos_after_restoring_a_b_a_reach_the_played_drive() {
    let j = Journey::new();
    let (b, b_bytes) = second_backup(&j);
    for snapshot in [&j.backup, &b, &j.backup] {
        restore_backup(&j, snapshot);
    }
    for expected in [&b_bytes, &j.data, &j.played] {
        undo_first_listed(&j);
        assert_eq!(&first_save_bytes(&j.drive), expected);
    }
}

/// X, then A, B, A, B (the second A to B reuses the first one's record):
/// four Undos end at the played drive X.
#[test]
fn four_drive_undos_after_restoring_a_b_a_b_reach_the_played_drive() {
    let j = Journey::new();
    let (b, b_bytes) = second_backup(&j);
    for snapshot in [&j.backup, &b, &j.backup, &b] {
        restore_backup(&j, snapshot);
    }
    for expected in [&j.data, &b_bytes, &j.data, &j.played] {
        undo_first_listed(&j);
        assert_eq!(&first_save_bytes(&j.drive), expected);
    }
}

/// ORACLE 2026-12-24: P, then A, B, A; Undo; A again (the third restore's
/// record is reused and stands, though `.undone` is still beside it). The
/// Undos then give B, A, P: a restore made again is never passed over.
#[test]
fn a_drive_restore_made_again_after_its_undo_is_undone_first() {
    let j = Journey::new();
    let (b, b_bytes) = second_backup(&j);
    for snapshot in [&j.backup, &b, &j.backup] {
        restore_backup(&j, snapshot);
    }
    undo_first_listed(&j);
    assert_eq!(first_save_bytes(&j.drive), b_bytes);
    restore_backup(&j, &j.backup);
    for expected in [&b_bytes, &j.data, &j.played] {
        undo_first_listed(&j);
        assert_eq!(&first_save_bytes(&j.drive), expected);
    }
}
