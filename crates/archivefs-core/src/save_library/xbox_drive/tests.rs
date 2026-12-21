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
    let temp = tempdir().unwrap();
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
    assert!(preview.space.beside_drive_needed > 0);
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
    let temp = tempdir().unwrap();
    let closed = Sees(EmulatorQuiescence::Closed);
    let (disk, _) = console_drive();
    let drive = temp.path().join("xbox_hdd.qcow2");
    disk.qcow2(&drive, |_, _| {});
    let other = temp.path().join("other.qcow2");
    disk.qcow2(&other, |_, _| {});
    let (snapshots, consoles) = (temp.path().join("s"), temp.path().join("c"));
    fn context<'a>(drive: &'a Path, snapshots: &'a Path, consoles: &'a Path) -> DriveContext<'a> {
        DriveContext {
            drive,
            profile: "flatpak",
            eeprom: None,
            snapshot_root: snapshots,
            console_root: consoles,
        }
    }
    let backup = backup_drive(&context(&drive, &snapshots, &consoles), &closed).unwrap();
    assert!(
        preview_drive_restore(&backup, &context(&other, &snapshots, &consoles), &closed).is_err()
    );
    let mut preview =
        preview_drive_restore(&backup, &context(&drive, &snapshots, &consoles), &closed).unwrap();
    // Pretend the drive was different when the person confirmed.
    preview.decision.replace_sha256 = "0".repeat(64);
    assert!(
        restore_drive(
            &backup,
            &preview,
            &context(&drive, &snapshots, &consoles),
            &temp.path().join("b"),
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
    let temp = tempdir().unwrap();
    let drive = temp.path().join("xbox_hdd.qcow2");
    std::fs::write(&drive, b"drive").unwrap();
    let closed = Sees(EmulatorQuiescence::Closed);
    let held = DriveClosed::prove(&closed, &drive).unwrap();
    if !held.kernel_backed() {
        // No lease on this filesystem: the strict scan decides instead.
        return;
    }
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
