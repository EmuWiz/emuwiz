use super::*;
use crate::gui_v2::saves_states::{
    KEPT_FROM_LAST_CHECK, SavesStatesState, folder_mounts, roots_that_answer,
};
use archivefs_core::bounded_paths::{PathGate, Storage};
use archivefs_core::persistent_state_inventory::{
    PersistentStateInventory, PersistentStateRecord, PersistentStateRoot, PersistentStateType,
    PortabilityClass, StateEmulator, StatePathOrigin,
};
use archivefs_core::repair::duplicate_storage::StorageMap;
use eframe::egui;

fn record(path: &str, kept: bool) -> PersistentStateRecord {
    PersistentStateRecord {
        sram_origin: None,
        emulator: StateEmulator::RetroArch,
        selected_installation: None,
        state_type: PersistentStateType::NativeSave,
        game_identity: Vec::new(),
        path: path.into(),
        container_path: None,
        slot_profile_account: None,
        emulator_version: None,
        firmware_context: None,
        portability_class: PortabilityClass::SafeToCopy,
        source_path_origin: StatePathOrigin::Configured,
        provenance: "fixture".into(),
        sha256: None,
        size_bytes: 1,
        warnings: if kept {
            vec![KEPT_FROM_LAST_CHECK.into()]
        } else {
            Vec::new()
        },
    }
}

fn gate(table: &str) -> PathGate {
    PathGate::with(
        StorageMap::from_mountinfo(table),
        std::time::Duration::from_millis(300),
        std::time::Duration::MAX,
    )
}

/// A pulled-out drive is offered with its drive; Forget takes its folders
/// out of the record file, and the next check no longer finds it
/// disconnected (so keeps none of its saves); plugged in again, it is
/// remembered as before. Save files are never touched.
#[test]
fn a_forgotten_drive_is_no_longer_kept_and_is_found_again_when_back() {
    let with_usb =
        "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 8:49 / /media-forget-test rw - vfat /dev/d rw\n";
    let without_usb = "1 1 8:1 / / rw - ext4 /dev/a rw\n";
    let drive = PathBuf::from("/media-forget-test");
    let folder = drive.join("retroarch/saves");
    let roots = || {
        vec![PersistentStateRoot::configured(
            StateEmulator::RetroArch,
            folder.clone(),
            None,
        )]
    };
    let records = tempfile::tempdir().unwrap();
    let file = records.path().join("save-folder-mounts.json");
    // A save file of the person's elsewhere: never touched.
    let own_save = records.path().join("kept-elsewhere.srm");
    std::fs::write(&own_save, b"progress").unwrap();
    // Answered once on the USB drive; another folder is on the system drive.
    let first = gate(with_usb);
    first.note_answered(&folder);
    let mut known = first.remembered_mounts();
    known.insert(PathBuf::from("/home/user/saves"), PathBuf::from("/"));
    folder_mounts::write(&file, &known).unwrap();

    // Pulled out: disconnected, offered with its drive.
    let pulled = gate(without_usb);
    pulled.remember_mounts(folder_mounts::read(&file));
    let missing = |_: PathBuf| Storage::Missing;
    let (_, silent) = roots_that_answer(roots(), &pulled, missing);
    assert_eq!(silent.disconnected, [(folder.clone(), drive.clone())]);
    assert_eq!(
        drives(&silent.disconnected),
        [(drive.clone(), vec![folder.clone()])]
    );

    // Forget: only that drive's folders leave the record.
    let taken = folder_mounts::forget(Some(&file), &drive).unwrap();
    assert!(taken >= 1);
    let left = folder_mounts::read(&file);
    assert!(left.values().all(|mount| *mount != drive), "{left:?}");
    assert_eq!(
        left.get(Path::new("/home/user/saves")),
        Some(&PathBuf::from("/"))
    );
    assert_eq!(std::fs::read(&own_save).unwrap(), b"progress");

    // The next check, drive still away: not disconnected, nothing kept.
    let next = gate(without_usb);
    next.remember_mounts(folder_mounts::read(&file));
    let (answering, silent) = roots_that_answer(roots(), &next, missing);
    assert_eq!(answering.len(), 1);
    assert!(silent.folders.is_empty() && silent.disconnected.is_empty());

    // A check that was already running writes back what it remembered:
    // the forgotten drive stays out while it is away...
    folder_mounts::keep_checked(&file, pulled.remembered_mounts(), |point| {
        pulled.has_mount(point)
    })
    .unwrap();
    assert!(
        folder_mounts::read(&file)
            .values()
            .all(|mount| *mount != drive)
    );
    // ...and, plugged in again, it answers and is remembered as before.
    let back = gate(with_usb);
    back.note_answered(&folder);
    folder_mounts::keep_checked(&file, back.remembered_mounts(), |point| {
        back.has_mount(point)
    })
    .unwrap();
    assert_eq!(folder_mounts::read(&file).get(&folder), Some(&drive));
}

/// Only the drive's saves kept from the last check leave the list (with
/// their dates, matches and pictures, and the note naming its folder);
/// saves read this time and saves on other drives stay.
#[test]
fn forgetting_takes_only_that_drives_kept_saves_off_the_list() {
    let drive = PathBuf::from("/media-forget-list");
    let folder = drive.join("saves");
    let other = "/media-forget-other/saves/b.srm";
    let mut inventory = PersistentStateInventory {
        records: vec![
            record("/media-forget-list/saves/a.srm", true),
            record("/media-forget-list/saves/read-now.srm", false),
            record(other, true),
        ],
        warnings: vec![
            format!(
                "RetroArch: {} {}",
                folder.display(),
                crate::gui_v2::saves_states::DISCONNECTED
            ),
            format!(
                "RetroArch: /media-forget-other/saves {}",
                crate::gui_v2::saves_states::DISCONNECTED
            ),
        ],
        roots_inspected: 2,
        read_only: true,
    };
    let mut modified = super::super::save_centre_rows::Modified::new();
    modified.insert("/media-forget-list/saves/a.srm".into(), 1);
    modified.insert(other.into(), 2);
    let mut matches = crate::gui_v2::saves_states::NameMatches::new();
    let mut looks = super::super::save_centre_rows::CardLooks::new();
    let taken = forget_in_list(
        &mut inventory,
        &mut modified,
        &mut matches,
        &mut looks,
        &drive,
        std::slice::from_ref(&folder),
    );
    assert_eq!(taken, 1);
    let left: Vec<_> = inventory.records.iter().map(|r| r.path.clone()).collect();
    assert_eq!(
        left,
        [
            PathBuf::from("/media-forget-list/saves/read-now.srm"),
            PathBuf::from(other)
        ]
    );
    assert_eq!(modified.len(), 1);
    assert_eq!(inventory.warnings.len(), 1);
    assert!(inventory.warnings[0].contains("/media-forget-other/"));
}

/// The page: Forget is asked first, explained, refused while a check runs,
/// and then changes the list and the offered drives.
#[test]
fn forget_is_confirmed_first_and_waits_for_a_running_check() {
    let drive = PathBuf::from("/media-forget-page");
    let folder = drive.join("saves");
    let mut saves = SavesStatesState {
        inventory: Some(PersistentStateInventory {
            records: vec![record("/media-forget-page/saves/a.srm", true)],
            warnings: Vec::new(),
            roots_inspected: 1,
            read_only: true,
        }),
        ..Default::default()
    };
    saves.forget.disconnected = vec![(folder, drive.clone())];
    let context = egui::Context::default();
    let ask = |request: Request| context.data_mut(|data| data.insert_temp(request_id(), request));

    ask(Request::Ask(drive.clone()));
    apply(&context, &mut saves);
    assert_eq!(saves.forget.asked.as_ref(), Some(&drive));
    ask(Request::Cancel);
    apply(&context, &mut saves);
    assert!(saves.forget.asked.is_none());

    // A check is running: nothing is forgotten.
    saves.loading = true;
    ask(Request::Forget(drive.clone()));
    apply(&context, &mut saves);
    assert_eq!(saves.inventory.as_ref().unwrap().records.len(), 1);
    assert_eq!(saves.forget.disconnected.len(), 1);

    saves.loading = false;
    ask(Request::Forget(drive.clone()));
    apply(&context, &mut saves);
    assert!(saves.inventory.as_ref().unwrap().records.is_empty());
    assert!(saves.forget.disconnected.is_empty());
    let done = saves.forget.done.clone().unwrap();
    assert!(done.contains("No file was deleted"), "{done}");
    assert!(EXPLAIN.contains("No save file, backup or snapshot is deleted"));
}

/// A folder that does not answer (slow, not disconnected) is never offered.
#[test]
fn a_drive_that_does_not_answer_is_not_offered() {
    let silent_gate =
        gate("1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / /net-forget-test rw - nfs4 a:/x rw\n");
    let folder = PathBuf::from("/net-forget-test/saves");
    let (release, held) = std::sync::mpsc::channel::<()>();
    let roots = vec![PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        folder,
        None,
    )];
    let held = std::sync::Arc::new(std::sync::Mutex::new(held));
    let (_, silent) = roots_that_answer(roots, &silent_gate, move |_| {
        let _ = held.lock().map(|held| held.recv());
        Storage::Present
    });
    let _ = release.send(());
    assert_eq!(silent.folders.len(), 1);
    assert!(silent.disconnected.is_empty());
}

#[test]
fn the_forgotten_sentence_counts_in_plain_words() {
    let drive = Path::new("/media/user/Old drive");
    assert_eq!(
        forgotten(drive, 1),
        "Forgot /media/user/Old drive: 1 save, save state or memory card from it is no longer listed. No file was deleted."
    );
    assert_eq!(
        forgotten(drive, 222),
        "Forgot /media/user/Old drive: 222 saves, save states and memory cards from it are no longer listed. No file was deleted."
    );
    assert!(!forgotten(drive, 0).contains("(s)"));
}

/// The Save Centre tiles count game saves, save states and memory cards
/// apart; the drive's own lines give one total of all three, so they say so
/// (outside read 2026-12-25: "217 game saves" beside "222 saves").
#[test]
fn a_drives_total_names_every_kind_it_counts() {
    assert_eq!(kept_items(1), "1 save, save state or memory card");
    assert_eq!(kept_items(222), "222 saves, save states and memory cards");
    assert!(!kept_items(5).starts_with("5 saves listed"));
}
