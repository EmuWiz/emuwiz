use super::*;
use archivefs_core::dreamcast_boot_evidence::ip_bin::product_crc16;
use archivefs_core::dreamcast_extent_patch::ExtentCoordinates;
use std::collections::BTreeMap;
use std::fs;

/// Every file under `root` with its bytes: "the original is unchanged".
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut out = BTreeMap::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                out.insert(path.clone(), fs::read(path).unwrap());
            }
        }
    }
    out
}

fn saturn_system_id() -> Vec<u8> {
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

/// An IPS patch that sets one byte and keeps the file's length.
fn ips(source: &[u8], offset: usize, value: u8) -> Vec<u8> {
    let mut patch = b"PATCH".to_vec();
    patch.extend(&((source.len() - 1) as u32).to_be_bytes()[1..]);
    patch.extend(1_u16.to_be_bytes());
    patch.push(source[source.len() - 1]);
    patch.extend(&(offset as u32).to_be_bytes()[1..]);
    patch.extend(1_u16.to_be_bytes());
    patch.push(value);
    patch.extend(b"EOF");
    patch
}

struct Saturn {
    temp: tempfile::TempDir,
    folder: PathBuf,
    cue: PathBuf,
    patch: PathBuf,
}

static GO: AtomicBool = AtomicBool::new(false);

impl Saturn {
    fn home(&self) -> PathBuf {
        self.temp.path().join("library")
    }
}

/// Copies beside the game, so no test touches EmuWiz's own folders.
fn beside(parent: &Path, bound: &Path) -> Place {
    Place {
        system: None,
        chosen: None,
        beside: parent.to_owned(),
        bound: bound.to_owned(),
    }
}

fn saturn() -> Saturn {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("library/Game (Japan)");
    fs::create_dir_all(&folder).unwrap();
    let cue = folder.join("game.cue");
    fs::write(
        &cue,
        concat!(
            "FILE \"data.bin\" BINARY\n TRACK 01 MODE1/2048\n INDEX 00 00:00:00\n INDEX 01 00:00:10\n",
            "FILE \"audio.bin\" BINARY\n TRACK 02 AUDIO\n INDEX 01 00:00:00\n POSTGAP 00:00:02\n"
        ),
    )
    .unwrap();
    let mut data = vec![0x11; 2048 * 20];
    data[2048 * 10..2048 * 10 + 256].copy_from_slice(&saturn_system_id());
    fs::write(folder.join("data.bin"), &data).unwrap();
    fs::write(folder.join("audio.bin"), vec![0x55; 2352 * 2]).unwrap();
    fs::write(folder.join("notes.txt"), b"a small sidecar is allowed").unwrap();
    let patch = temp.path().join("patches/fix.ips");
    fs::create_dir_all(patch.parent().unwrap()).unwrap();
    fs::write(&patch, ips(&data, 30000, 0x33)).unwrap();
    Saturn {
        temp,
        folder,
        cue,
        patch,
    }
}

#[test]
fn saturn_patch_makes_a_new_verified_copy_lists_it_and_undo_keeps_everything() {
    let f = saturn();
    let before = snapshot(&f.folder);
    let patch_before = fs::read(&f.patch).unwrap();
    let reviewed = saturn::review(&f.cue, &f.patch, Some(1), &f.home(), &GO).unwrap();
    let library = f.temp.path().join("library");
    assert_eq!(reviewed.destination, library.join("Game (Japan) - patched"));
    // Preview writes nothing at all.
    assert!(!reviewed.destination.exists());
    assert!(records(&library, &f.folder).found.is_empty());
    assert!(
        reviewed
            .lines
            .iter()
            .any(|line| line.contains("cannot prove it was made for this exact disc")),
        "an IPS patch must be shown as unproven"
    );

    let applied = apply(&reviewed).unwrap();
    assert_eq!(applied.destination, reviewed.destination);
    let patched = fs::read(applied.destination.join("data.bin")).unwrap();
    assert_eq!(patched[30000], 0x33);
    assert_eq!(patched.len(), 2048 * 20);
    assert_eq!(
        fs::read(applied.destination.join("audio.bin")).unwrap(),
        vec![0x55; 2352 * 2]
    );
    assert_eq!(
        fs::read(applied.destination.join("Game (Japan) - patched.cue")).unwrap(),
        fs::read(&f.cue).unwrap()
    );
    assert_eq!(snapshot(&f.folder), before, "original set unchanged");
    assert_eq!(fs::read(&f.patch).unwrap(), patch_before);

    // History: exactly this game's operation, Published.
    let history = records(&library, &f.folder);
    assert_eq!((history.unreadable, history.unchecked), (0, 0));
    assert!(history.unfinished.is_empty());
    let found = history.found;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].journal, applied.journal);
    assert_eq!(found[0].state, Ok(TreePatchState::Published));
    assert!(
        records(&library, &library.join("Another Game"))
            .found
            .is_empty()
    );

    // The same Preview cannot publish twice.
    assert!(apply(&reviewed).is_err());
    assert_eq!(
        snapshot(&applied.destination)[&applied.destination.join("data.bin")][30000],
        0x33
    );

    // Undo: out of the library, bytes kept, original still unchanged.
    run(Action::Undo, &applied.journal).unwrap();
    assert!(!applied.destination.exists());
    let found = records(&library, &f.folder).found;
    assert_eq!(found[0].state, Ok(TreePatchState::Staged));
    assert_eq!(
        fs::read(found[0].staging.join("data.bin")).unwrap()[30000],
        0x33
    );
    assert_eq!(snapshot(&f.folder), before);
    // A second Undo changes nothing and says so.
    assert!(
        run(Action::Undo, &applied.journal)
            .unwrap_err()
            .starts_with("Nothing was changed.")
    );
    // Publish again from History.
    run(Action::Publish, &applied.journal).unwrap();
    assert_eq!(
        fs::read(applied.destination.join("data.bin")).unwrap()[30000],
        0x33
    );
    assert_eq!(snapshot(&f.folder), before);
}

/// Another game's finished patch journal in the same library folder.
fn other_games_journal(library: &Path) -> PathBuf {
    let other = library.join("Other Game");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("disc.bin"), b"another game").unwrap();
    let plan =
        tree::TreePatchPlan::review(&[other], &library.join("Other Game - patched")).unwrap();
    tree::prepare(
        &plan,
        |staging| fs::write(staging.join("disc.bin"), b"another game, patched"),
        |_| Ok(()),
    )
    .unwrap()
    .journal_path
}

#[test]
fn checking_one_discs_copies_verifies_only_that_discs_journals() {
    let f = saturn();
    let library = f.temp.path().join("library");
    let applied =
        apply(&saturn::review(&f.cue, &f.patch, Some(1), &f.home(), &GO).unwrap()).unwrap();
    let other = other_games_journal(&library);
    let verified = std::cell::RefCell::new(Vec::new());
    let history = records_with(&library, &f.folder, |journal| {
        verified.borrow_mut().push(journal.to_owned());
        tree::inspect(journal).map_err(|error| error.to_string())
    });
    assert_eq!(*verified.borrow(), vec![applied.journal.clone()]);
    assert!(!verified.borrow().contains(&other));
    assert_eq!(history.found.len(), 1);
    assert_eq!(history.found[0].state, Ok(TreePatchState::Published));
    assert_eq!((history.unreadable, history.unchecked), (0, 0));
    // The other game's copy is still intact and still its own.
    assert_eq!(tree::inspect(&other).unwrap(), TreePatchState::Staged);
}

#[test]
fn unfinished_copies_and_journals_past_the_limit_are_reported_not_dropped() {
    let f = saturn();
    let library = f.temp.path().join("library");
    // A staging folder with no journal: a copy that never finished.
    let orphan = library.join(".emuwiz-patch-tree-orphan");
    fs::create_dir(&orphan).unwrap();
    fs::write(orphan.join("data.bin"), b"partial").unwrap();
    let history = records(&library, &f.folder);
    assert_eq!(history.unfinished, vec![orphan.clone()]);
    assert_eq!(history.unchecked, 0);
    // A staged copy that has its journal is not "unfinished".
    other_games_journal(&library);
    assert_eq!(
        records(&library, &f.folder).unfinished,
        vec![orphan.clone()]
    );
    for n in 0..MAX_JOURNALS + 3 {
        fs::write(library.join(format!("{JOURNAL_PREFIX}~{n:04}.json")), b"{}").unwrap();
    }
    let history = records(&library, &f.folder);
    assert_eq!(history.unchecked, 4);
    assert_eq!(history.unreadable, MAX_JOURNALS - 1);
    // Listing never removes or changes anything.
    assert_eq!(fs::read(orphan.join("data.bin")).unwrap(), b"partial");
}

#[test]
fn saturn_review_refuses_wrong_disc_shared_folder_ssp_and_stale_preview() {
    let f = saturn();
    let before = snapshot(f.temp.path());
    // The person says the patch is for another disc.
    let wrong = saturn::review(&f.cue, &f.patch, Some(2), &f.home(), &GO)
        .err()
        .unwrap();
    assert!(wrong.contains("disc 1 by its own header"), "{wrong}");
    // SSP packages are refused by Core.
    let ssp = f.temp.path().join("patches/fix.ssp");
    fs::copy(&f.patch, &ssp).unwrap();
    assert!(saturn::review(&f.cue, &ssp, Some(1), &f.home(), &GO).is_err());
    fs::remove_file(&ssp).unwrap();
    assert_eq!(snapshot(f.temp.path()), before, "refusals write nothing");

    // A changed patch after Preview: Apply refuses, nothing is published.
    let reviewed = saturn::review(&f.cue, &f.patch, Some(1), &f.home(), &GO).unwrap();
    let original = snapshot(&f.folder);
    let mut other = fs::read(&f.patch).unwrap();
    let last = other.len() - 4;
    other[last] ^= 0x01;
    fs::write(&f.patch, other).unwrap();
    let stale = apply(&reviewed).unwrap_err();
    assert!(stale.starts_with("Nothing was published"), "{stale}");
    assert!(!reviewed.destination.exists());
    assert_eq!(snapshot(&f.folder), original);

    // Another disc in the same folder: the whole-folder copy is refused.
    fs::write(f.folder.join("other game.cue"), b"FILE \"x.bin\" BINARY\n").unwrap();
    let shared = saturn::review(&f.cue, &f.patch, Some(1), &f.home(), &GO)
        .err()
        .unwrap();
    assert!(shared.contains("folder of their own"), "{shared}");
}

#[test]
fn an_existing_patched_folder_is_never_reused_or_replaced() {
    let f = saturn();
    let library = f.temp.path().join("library");
    fs::create_dir(library.join("Game (Japan) - patched")).unwrap();
    fs::write(library.join("Game (Japan) - patched/keep.txt"), b"mine").unwrap();
    let reviewed = saturn::review(&f.cue, &f.patch, Some(1), &f.home(), &GO).unwrap();
    assert_eq!(
        reviewed.destination,
        library.join("Game (Japan) - patched 2")
    );
    apply(&reviewed).unwrap();
    assert_eq!(
        fs::read(library.join("Game (Japan) - patched/keep.txt")).unwrap(),
        b"mine"
    );
}

fn both32(b: &mut [u8], n: u32) {
    b[..4].copy_from_slice(&n.to_le_bytes());
    b[4..8].copy_from_slice(&n.to_be_bytes());
}
fn both16(b: &mut [u8], n: u16) {
    b[..2].copy_from_slice(&n.to_le_bytes());
    b[2..4].copy_from_slice(&n.to_be_bytes());
}
fn iso_record(name: &[u8], lba: u32, size: u32, dir: bool) -> Vec<u8> {
    let n = (33 + name.len() + 1) & !1;
    let mut b = vec![0; n];
    b[0] = n as u8;
    both32(&mut b[2..10], lba);
    both32(&mut b[10..18], size);
    b[25] = if dir { 2 } else { 0 };
    both16(&mut b[28..32], 1);
    b[32] = name.len() as u8;
    b[33..33 + name.len()].copy_from_slice(name);
    b
}
/// A minimal cooked GD-ROM data track: IP.BIN, one ISO9660 volume, two files.
fn gd_data_track() -> Vec<u8> {
    let bias = 45000;
    let mut b = vec![0; 32 * 2048];
    b[..256].fill(b' ');
    b[..16].copy_from_slice(b"SEGA SEGAKATANA ");
    b[16..32].copy_from_slice(b"SEGA ENTERPRISES");
    b[32..48].copy_from_slice(b"0000 GD-ROM1/1  ");
    b[48] = b'J';
    b[56..64].copy_from_slice(b"0000000 ");
    b[64..74].copy_from_slice(b"T-1234M   ");
    b[74..80].copy_from_slice(b"V1.000");
    b[80..88].copy_from_slice(b"20000101");
    b[96..108].copy_from_slice(b"1ST_READ.BIN");
    b[128..138].copy_from_slice(b"TEST TITLE");
    let crc = format!("{:04X}", product_crc16(&b[64..80]));
    b[32..36].copy_from_slice(crc.as_bytes());
    let p = &mut b[16 * 2048..17 * 2048];
    p[0] = 1;
    p[1..6].copy_from_slice(b"CD001");
    p[6] = 1;
    both32(&mut p[80..88], bias + 32);
    both16(&mut p[120..124], 1);
    both16(&mut p[124..128], 1);
    both16(&mut p[128..132], 2048);
    both32(&mut p[132..140], 10);
    p[140..144].copy_from_slice(&(bias + 18).to_le_bytes());
    p[148..152].copy_from_slice(&(bias + 19).to_be_bytes());
    p[156..190].copy_from_slice(&iso_record(&[0], bias + 20, 2048, true));
    let t = &mut b[17 * 2048..18 * 2048];
    t[0] = 255;
    t[1..6].copy_from_slice(b"CD001");
    t[6] = 1;
    for (block, be) in [(18, false), (19, true)] {
        let t = &mut b[block * 2048..block * 2048 + 10];
        t[0] = 1;
        let lba = bias + 20;
        t[2..6].copy_from_slice(&if be {
            lba.to_be_bytes()
        } else {
            lba.to_le_bytes()
        });
        t[6..8].copy_from_slice(&if be {
            1u16.to_be_bytes()
        } else {
            1u16.to_le_bytes()
        });
    }
    let mut cursor = 20 * 2048;
    for r in [
        iso_record(&[0], bias + 20, 2048, true),
        iso_record(&[1], bias + 20, 2048, true),
        iso_record(b"1ST_READ.BIN;1", bias + 21, 3000, false),
        iso_record(b"KEEP.DAT;1", bias + 23, 16, false),
    ] {
        b[cursor..cursor + r.len()].copy_from_slice(&r);
        cursor += r.len();
    }
    b[21 * 2048..21 * 2048 + 3000].fill(0x41);
    b[23 * 2048..23 * 2048 + 16].fill(0x5a);
    b
}

struct Gdi {
    temp: tempfile::TempDir,
    folder: PathBuf,
    descriptor: PathBuf,
    replacement: PathBuf,
}
fn gdi_set() -> Gdi {
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("library/Disc");
    fs::create_dir_all(&folder).unwrap();
    fs::write(folder.join("track01.bin"), vec![0x11; 2 * 2048]).unwrap();
    fs::write(folder.join("track02.raw"), vec![0x77; 3 * 2352]).unwrap();
    fs::write(folder.join("track03.bin"), gd_data_track()).unwrap();
    let descriptor = folder.join("disc.gdi");
    fs::write(
        &descriptor,
        "3\n1 0 4 2048 track01.bin 0\n2 450 0 2352 track02.raw 0\n3 45000 4 2048 track03.bin 0\n",
    )
    .unwrap();
    let replacement = temp.path().join("new/1ST_READ.BIN");
    fs::create_dir_all(replacement.parent().unwrap()).unwrap();
    fs::write(&replacement, vec![0x42; 3000]).unwrap();
    Gdi {
        temp,
        folder,
        descriptor,
        replacement,
    }
}

#[test]
fn gdi_file_replacement_makes_a_new_copy_and_undo_leaves_the_original_alone() {
    let f = gdi_set();
    let before = snapshot(&f.folder);
    let library = f.temp.path().join("library");
    let source = gdi::inspect(&f.descriptor, ExtentCoordinates::DiscLba).unwrap();
    let reviewed = gdi::review(
        &source,
        "1ST_READ.BIN",
        &f.replacement,
        &f.temp.path().join("library"),
    )
    .unwrap();
    assert_eq!(reviewed.destination, library.join("Disc - patched"));
    assert!(!reviewed.destination.exists());

    let applied = apply(&reviewed).unwrap();
    let old = fs::read(f.folder.join("track03.bin")).unwrap();
    let new = fs::read(applied.destination.join("track03.bin")).unwrap();
    assert_eq!(new[21 * 2048..21 * 2048 + 3000], vec![0x42; 3000][..]);
    assert_eq!(new[..21 * 2048], old[..21 * 2048]);
    assert_eq!(new[21 * 2048 + 3000..], old[21 * 2048 + 3000..]);
    assert_eq!(
        fs::read(applied.destination.join("track02.raw")).unwrap(),
        vec![0x77; 3 * 2352]
    );
    assert_eq!(snapshot(&f.folder), before, "original GDI set unchanged");

    let found = records(&library, &f.descriptor).found;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].state, Ok(TreePatchState::Published));
    run(Action::Undo, &applied.journal).unwrap();
    assert!(!applied.destination.exists());
    assert_eq!(
        records(&library, &f.descriptor).found[0].state,
        Ok(TreePatchState::Staged)
    );
    assert_eq!(snapshot(&f.folder), before);
}

#[test]
fn gdi_review_refuses_wrong_length_unknown_file_wrong_coordinates_and_stale_source() {
    let f = gdi_set();
    let before = snapshot(f.temp.path());
    assert!(gdi::inspect(&f.descriptor, ExtentCoordinates::TrackRelativeLba).is_err());
    let source = gdi::inspect(&f.descriptor, ExtentCoordinates::DiscLba).unwrap();
    assert!(
        gdi::review(
            &source,
            "MISSING.BIN",
            &f.replacement,
            &f.temp.path().join("library")
        )
        .is_err()
    );
    // KEEP.DAT is 16 bytes; the replacement is 3000.
    let length = gdi::review(
        &source,
        "KEEP.DAT",
        &f.replacement,
        &f.temp.path().join("library"),
    )
    .err()
    .unwrap();
    assert!(length.contains("same byte length"), "{length}");
    assert_eq!(snapshot(f.temp.path()), before, "refusals write nothing");

    // The disc changes after Preview: Apply refuses and publishes nothing.
    let reviewed = gdi::review(
        &source,
        "1ST_READ.BIN",
        &f.replacement,
        &f.temp.path().join("library"),
    )
    .unwrap();
    fs::write(f.folder.join("track02.raw"), vec![0x78; 3 * 2352]).unwrap();
    let stale = apply(&reviewed).unwrap_err();
    assert!(stale.starts_with("Nothing was published"), "{stale}");
    assert!(!reviewed.destination.exists());
}

/// The panel offers nothing to apply until Core has reviewed a Preview, and
/// Apply stays disabled until the person confirms it.
#[test]
fn workflow_panel_needs_a_preview_and_an_explicit_confirmation() {
    let f = saturn();
    let shared = Shared::default();
    let library = f.temp.path().join("library");
    let render = |shared: &Shared| {
        let context = egui::Context::default();
        let output = context.run(Default::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_workflow(ui, shared, "I confirm", &beside(&library, &f.folder));
            });
        });
        format!("{:?}", output.shapes)
    };
    let empty = render(&shared);
    assert!(!empty.contains("Create patched copy"));
    assert!(empty.contains("Patched copies of this disc"));
    shared.lock().unwrap().reviewed =
        Some(saturn::review(&f.cue, &f.patch, Some(1), &f.home(), &GO).unwrap());
    let preview = render(&shared);
    assert!(preview.contains("Original modified: NO"));
    assert!(preview.contains("Create patched copy"));
    assert!(!shared.lock().unwrap().confirmed);
    assert!(!library.join("Game (Japan) - patched").exists());
    // What decides is in sight; full paths and checksums wait under Details.
    for shown in [
        "New folder: Game (Japan) - patched",
        "this is disc 1 by its own header",
        "cannot prove it was made for this exact disc",
        "Details",
    ] {
        assert!(preview.contains(shown), "{shown}");
    }
    assert!(!preview.contains("SHA-256"));
    assert!(!preview.contains(f.temp.path().to_str().unwrap()));
    let state = shared.lock().unwrap();
    let details = state.reviewed.as_ref().unwrap().details.join("\n");
    drop(state);
    assert!(details.contains(f.patch.to_str().unwrap()));
    assert_eq!(details.matches("SHA-256").count(), 2);
    // Changing an input throws the Preview away.
    shared.lock().unwrap().clear_review();
    assert!(!render(&shared).contains("Create patched copy"));
}

#[test]
fn what_undo_did_is_brought_into_view_once() {
    let f = saturn();
    let shared = Shared::default();
    let library = f.temp.path().join("library");
    let context = egui::Context::default();
    let offset = || {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(600.0, 300.0),
            )),
            ..Default::default()
        };
        let mut offset = 0.0;
        let _ = context.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let page = egui::ScrollArea::vertical().animated(false).show(ui, |ui| {
                    ui.add_space(2000.0);
                    show_workflow(ui, &shared, "I confirm", &beside(&library, &f.folder));
                    ui.add_space(2000.0);
                });
                offset = page.state.offset.y;
            });
        });
        offset
    };
    assert_eq!(offset(), 0.0);
    {
        let mut state = shared.lock().unwrap();
        state.note = Some(UNDONE.into());
        state.note_is_new = true;
    }
    offset();
    let seen = offset();
    assert!((1700.0..2200.0).contains(&seen), "{seen}");
    // Only once: afterwards the page is the person's to scroll.
    assert!(!shared.lock().unwrap().note_is_new);
}

fn render_workflow(shared: &Shared, parent: &Path, bound: &Path) -> String {
    let context = egui::Context::default();
    let output = context.run(Default::default(), |ctx| {
        egui::CentralPanel::default().show(ctx, |ui| {
            show_workflow(ui, shared, "I confirm", &beside(parent, bound));
        });
    });
    format!("{:?}", output.shapes)
}

#[test]
fn a_preview_that_lands_after_an_input_change_is_dropped() {
    let f = saturn();
    let shared = Shared::default();
    let library = f.temp.path().join("library");
    // Preview is clicked with "disc 1" typed, and the worker starts hashing.
    let started = shared.lock().unwrap().begin_review().unwrap();
    assert!(
        shared.lock().unwrap().begin_review().is_none(),
        "one review at a time"
    );
    let reviewed = saturn::review(&f.cue, &f.patch, Some(1), &f.home(), &GO).unwrap();
    // The person changes the disc number before the worker finishes.
    shared.lock().unwrap().clear_review();
    shared
        .lock()
        .unwrap()
        .finish_review(started, Ok(reviewed.clone()));
    {
        let state = shared.lock().unwrap();
        assert!(state.reviewed.is_none(), "the stale preview is not stored");
        assert!(!state.busy && !state.confirmed && state.error.is_none());
    }
    let panel = render_workflow(&shared, &library, &f.folder);
    assert!(!panel.contains("Create patched copy"));
    assert!(!panel.contains("I confirm"), "nothing to confirm");
    // A stale failure is dropped the same way.
    let started = shared.lock().unwrap().begin_review().unwrap();
    shared.lock().unwrap().clear_review();
    shared
        .lock()
        .unwrap()
        .finish_review(started, Err("for the old inputs".into()));
    assert!(shared.lock().unwrap().error.is_none());

    // A review of the inputs still on screen is kept, and says what the
    // person declared.
    let started = shared.lock().unwrap().begin_review().unwrap();
    shared.lock().unwrap().finish_review(started, Ok(reviewed));
    let panel = render_workflow(&shared, &library, &f.folder);
    assert!(panel.contains("Patch declared for disc 1"));
    assert!(panel.contains("Create patched copy"));
    assert!(!shared.lock().unwrap().confirmed);
    assert!(!library.join("Game (Japan) - patched").exists());
}

#[test]
fn a_failed_apply_spends_the_preview() {
    let f = saturn();
    let shared = Shared::default();
    let library = f.temp.path().join("library");
    let started = shared.lock().unwrap().begin_review().unwrap();
    let reviewed = saturn::review(&f.cue, &f.patch, Some(1), &f.home(), &GO).unwrap();
    shared.lock().unwrap().finish_review(started, Ok(reviewed));
    shared.lock().unwrap().confirmed = true;
    shared.lock().unwrap().busy = true;
    shared.lock().unwrap().finish_apply(
        Err("could not be published".into()),
        records(&library, &f.folder),
    );
    {
        let state = shared.lock().unwrap();
        assert!(state.reviewed.is_none() && !state.confirmed && !state.busy);
        assert_eq!(state.error.as_deref(), Some("could not be published"));
    }
    // No second click is possible without a new Preview.
    let panel = render_workflow(&shared, &library, &f.folder);
    assert!(!panel.contains("Create patched copy"));
    assert!(panel.contains("could not be published"));
}

#[test]
fn a_gdi_read_that_lands_after_the_coordinates_change_is_dropped() {
    let f = gdi_set();
    let mut inputs = gdi::Inputs {
        coordinates: Some(ExtentCoordinates::DiscLba),
        inspecting: true,
        ..Default::default()
    };
    let started = inputs.invalidate();
    let source = gdi::inspect(&f.descriptor, ExtentCoordinates::DiscLba).unwrap();
    // The radio is switched while the disc is still being read.
    inputs.coordinates = Some(ExtentCoordinates::TrackRelativeLba);
    let newer = inputs.invalidate();
    inputs.finish_inspect(started, Ok(source.clone()));
    assert!(
        inputs.source.is_none(),
        "a read for the old choice is dropped"
    );
    inputs.finish_inspect(started, Err("old failure".into()));
    assert!(inputs.error.is_none());
    // A read for the current choice is kept.
    inputs.inspecting = true;
    inputs.finish_inspect(newer, Ok(source.clone()));
    assert!(inputs.source.is_some() && !inputs.inspecting);
    // The preview names the coordinates the files were read with.
    let reviewed = gdi::review(
        &source,
        "1ST_READ.BIN",
        &f.replacement,
        &f.temp.path().join("library"),
    )
    .unwrap();
    assert!(
        reviewed
            .lines
            .iter()
            .any(|line| line == "File positions counted from: the start of the disc")
    );
}

/// Core can report an error after the rename that published or withdrew the
/// copy (the folder sync or the check after it). The message must follow the
/// state the journal shows now, never claim that nothing changed when the
/// copy moved.
#[test]
fn an_error_after_the_rename_reports_what_actually_happened() {
    use std::io::Error;
    let late = "folder sync failed";
    // The copy reached the library before the error: say it is published.
    let published = after_error(
        Action::Publish,
        late,
        Some(TreePatchState::Staged),
        Ok(TreePatchState::Published),
    )
    .unwrap();
    assert!(published.starts_with(PUBLISHED), "{published}");
    assert!(published.contains(late), "{published}");
    // Undo had moved it out before the error: say it is undone.
    let undone = after_error(
        Action::Undo,
        late,
        Some(TreePatchState::Published),
        Ok(TreePatchState::Staged),
    )
    .unwrap();
    assert!(undone.starts_with(UNDONE), "{undone}");
    assert!(undone.contains(late), "{undone}");
    // The rename never happened: nothing changed.
    for (action, still) in [
        (Action::Publish, TreePatchState::Staged),
        (Action::Undo, TreePatchState::Published),
    ] {
        let refused = after_error(action, late, Some(still), Ok(still)).unwrap_err();
        assert!(refused.starts_with(NOTHING_CHANGED), "{refused}");
    }
    // Already in the target state before this attempt (a second Undo, a
    // second Publish): Core refused, nothing moved.
    for (action, already) in [
        (Action::Undo, TreePatchState::Staged),
        (Action::Publish, TreePatchState::Published),
    ] {
        let refused = after_error(action, late, Some(already), Ok(already)).unwrap_err();
        assert!(refused.starts_with(NOTHING_CHANGED), "{refused}");
    }
    // The state cannot be read: say it is unknown, never "nothing changed".
    for action in [Action::Publish, Action::Undo] {
        let unknown =
            after_error(action, late, None, Err(Error::other("tree changed"))).unwrap_err();
        assert!(!unknown.contains(NOTHING_CHANGED), "{unknown}");
        assert!(unknown.contains("could not confirm"), "{unknown}");
    }
}

/// The fixture disc, moved into one ZIP the way many collections keep it.
fn zipped(f: &Saturn, device: &[u8; 8]) -> PathBuf {
    use std::io::Write;
    let path = f.temp.path().join("library/Zipped Game (v1.0) (Japan).zip");
    let mut writer = zip::ZipWriter::new(fs::File::create(&path).unwrap());
    for name in ["game.cue", "data.bin", "audio.bin"] {
        let mut bytes = fs::read(f.folder.join(name)).unwrap();
        if name == "data.bin" {
            bytes[2048 * 10 + 0x38..2048 * 10 + 0x40].copy_from_slice(device);
        }
        writer
            .start_file(name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(&bytes).unwrap();
    }
    writer.finish().unwrap();
    path
}

/// A game kept as a ZIP is patched without unpacking it by hand: the ZIP stays
/// as it is, only the finished copy remains, and Undo and putting the copy
/// back still work after the working folder is gone.
#[test]
fn a_zipped_saturn_game_gets_a_patched_copy_with_undo_and_no_leftovers() {
    let f = saturn();
    let source = zipped(&f, b"CD-1/1  ");
    let library = f.temp.path().join("own");
    fs::create_dir(&library).unwrap();
    let games = snapshot(&f.home());
    let before = fs::read(&source).unwrap();

    // One disc, so nobody has to type a disc number.
    let reviewed = saturn::review(&source, &f.patch, None, &library, &GO).unwrap();
    let work = reviewed.work.clone().unwrap();
    assert!(work.is_dir());
    assert_eq!(
        reviewed.destination,
        library.join("Zipped Game (v1.0) (Japan) - patched")
    );
    // The working folder of the check on screen is not called abandoned.
    let shared = Shared::default();
    {
        let mut state = shared.lock().unwrap();
        state.history = Some(records(&library, &source));
        assert_eq!(state.history.as_ref().unwrap().unfinished, [work.clone()]);
        state.reviewed = Some(reviewed.clone());
    }
    assert!(!render_workflow(&shared, &library, &source).contains("Unfinished copies"));
    drop(shared);

    let applied = apply(&reviewed).unwrap();
    assert!(!work.exists(), "the working folder is removed");
    assert_eq!(
        fs::read(applied.destination.join("data.bin")).unwrap()[30000],
        0x33
    );
    assert_eq!(fs::read(&source).unwrap(), before);
    assert!(apply(&reviewed).is_err(), "one check makes one copy");

    let history = records(&library, &source);
    assert!(history.unfinished.is_empty());
    assert_eq!(history.found.len(), 1);
    assert_eq!(history.found[0].state, Ok(TreePatchState::Published));
    run(Action::Undo, &applied.journal).unwrap();
    assert!(!applied.destination.exists());
    run(Action::Publish, &applied.journal).unwrap();
    assert!(
        applied
            .destination
            .join("Zipped Game (v1.0) (Japan) - patched.cue")
            .is_file()
    );
    assert_eq!(fs::read(&source).unwrap(), before);
    assert_eq!(snapshot(&f.home()), games, "the game folder is only read");
}

#[test]
fn a_zipped_disc_of_several_asks_which_disc_and_a_dropped_check_cleans_up() {
    let f = saturn();
    let source = zipped(&f, b"CD-2/3  ");
    let library = f.temp.path().join("library");
    let before = snapshot(&library);
    let asked = saturn::review(&source, &f.patch, None, &library, &GO)
        .err()
        .unwrap();
    assert!(asked.contains("3 discs and this is disc 2"), "{asked}");
    assert_eq!(snapshot(&library), before);
    drop(saturn::review(&source, &f.patch, Some(2), &library, &GO).unwrap());
    assert_eq!(snapshot(&library), before);

    // A cut-off download says so and changes nothing.
    let whole = fs::read(&source).unwrap();
    fs::write(&source, &whole[..whole.len() / 2]).unwrap();
    let broken = saturn::review(&source, &f.patch, Some(2), &library, &GO)
        .err()
        .unwrap();
    assert!(broken.contains("ZIP is damaged or incomplete"), "{broken}");
    assert_eq!(fs::read_dir(&library).unwrap().count(), 2);
}

#[test]
fn copies_go_to_emuwiz_own_folder_unless_another_is_chosen() {
    let mut place = Place {
        system: Some("Saturn"),
        ..beside(Path::new("/games"), Path::new("/games/Game.zip"))
    };
    let data = archivefs_core::app_dirs::data_dir().unwrap();
    assert_eq!(
        place.folder().unwrap(),
        data.join("derived-patches/games/Saturn")
    );
    place.chosen = Some("/other/place".into());
    assert_eq!(place.folder().unwrap(), Path::new("/other/place/Saturn"));
    place.chosen = Some("/other/saturn".into());
    assert_eq!(place.folder().unwrap(), Path::new("/other/saturn"));
    // Never inside the game's own folder, and nothing is created there.
    let f = saturn();
    place.bound = f.folder.clone();
    place.chosen = Some(f.folder.join("copies"));
    assert!(place.prepare().unwrap_err().contains("own folder"));
    assert!(!f.folder.join("copies").exists());
}

/// A library of its own: the game folders in `sources`, and no games yet.
fn library_of(root: &Path, sources: &[&Path]) -> (PathBuf, PathBuf) {
    let (config, database) = (root.join("config.toml"), root.join("library.sqlite3"));
    fs::create_dir_all(root.join("mount")).unwrap();
    fs::write(
        &config,
        format!(
            "source_folders = []\nmount_root = \"{}\"\nratarmount_bin = \"ratarmount\"\n",
            root.join("mount").display()
        ),
    )
    .unwrap();
    for source in sources {
        archivefs_core::add_source_folder_at(&config, &database, source).unwrap();
    }
    (config, database)
}

fn game_folders(config: &Path) -> Vec<PathBuf> {
    archivefs_core::load_source_folder_configs_from(config)
        .unwrap()
        .into_iter()
        .map(|source| source.path)
        .collect()
}

fn listed(database: &Path) -> Vec<PathBuf> {
    archivefs_core::Database::open_read_only(database)
        .unwrap()
        .load_archives()
        .unwrap()
        .into_iter()
        .map(|row| row.absolute_path)
        .collect()
}

fn put_copy(f: &Saturn, folder: &Path) -> PathBuf {
    let copy = folder.join("Game - patched");
    fs::create_dir_all(&copy).unwrap();
    for name in ["game.cue", "data.bin", "audio.bin"] {
        fs::copy(f.folder.join(name), copy.join(name)).unwrap();
    }
    copy
}

/// A copy put inside a game folder is listed at once, so it can be opened and
/// played, without adding that folder again: every game in it would be listed
/// twice.
#[test]
fn a_copy_inside_a_game_folder_is_listed_without_adding_the_folder_again() {
    let f = saturn();
    let root = fs::canonicalize(f.temp.path()).unwrap();
    let games = root.join("games");
    fs::create_dir_all(games.join("Saturn")).unwrap();
    fs::rename(&f.folder, games.join("Saturn/Game")).unwrap();
    let f = Saturn {
        folder: games.join("Saturn/Game"),
        ..f
    };
    let (config, database) = library_of(&root.join("profile"), &[&games]);
    archivefs_core::scan_source_folder_at(&config, &database, &games, "test").unwrap();
    let before = listed(&database);
    assert_eq!(before.len(), 1);

    let copy = put_copy(&f, &games.join("Saturn"));
    assert_eq!(
        place::update_library_at(&config, &database, &copy),
        LibraryUpdate::Read
    );
    assert_eq!(game_folders(&config), [games.clone()]);
    let now = listed(&database);
    assert_eq!(now.len(), 2, "{now:?}");
    assert!(now.contains(&before[0]));
    assert!(now.iter().any(|row| row.starts_with(&copy)));

    // The next search finds the same games, once each.
    archivefs_core::scan_source_folder_at(&config, &database, &games, "test").unwrap();
    assert_eq!(listed(&database), now);

    // Undo takes the copy off the list at once, and only the copy.
    let present = || -> Vec<PathBuf> {
        archivefs_core::Database::open_read_only(&database)
            .unwrap()
            .load_archives()
            .unwrap()
            .into_iter()
            .filter(|row| row.last_verified_missing_at.is_none())
            .map(|row| row.absolute_path)
            .collect()
    };
    let kept = root.join("kept");
    fs::rename(&copy, &kept).unwrap();
    assert_eq!(
        place::update_library_at(&config, &database, &copy),
        LibraryUpdate::Read
    );
    assert_eq!(present(), before);
    // Asked again, there is no entry left to take off, and the page says so.
    let again = place::update_library_at(&config, &database, &copy);
    assert_eq!(again, LibraryUpdate::NoneFound);
    let said = library_note(Action::Undo, Some(&again)).unwrap();
    assert!(
        said.starts_with("If it is still in your Game Library"),
        "{said}"
    );
    // Put back, it is listed again, once.
    fs::rename(&kept, &copy).unwrap();
    assert_eq!(
        place::update_library_at(&config, &database, &copy),
        LibraryUpdate::Read
    );
    assert_eq!(present(), now);
    assert_eq!(game_folders(&config), [games]);
}

/// The same when the game folder is written as a link to it.
#[test]
fn a_game_folder_written_as_a_link_is_not_added_again() {
    let f = saturn();
    let root = fs::canonicalize(f.temp.path()).unwrap();
    let games = root.join("games");
    let copy = put_copy(&f, &games.join("Saturn"));
    let link = root.join("link");
    std::os::unix::fs::symlink(&games, &link).unwrap();
    let (config, database) = library_of(&root.join("profile"), &[&games]);
    let text = fs::read_to_string(&config).unwrap();
    fs::write(
        &config,
        text.replace(games.to_str().unwrap(), link.to_str().unwrap()),
    )
    .unwrap();
    assert_eq!(game_folders(&config), [link.clone()]);
    assert_eq!(
        place::update_library_at(&config, &database, &copy),
        LibraryUpdate::Later
    );
    assert_eq!(game_folders(&config), [link]);
}

/// A switched-off game folder keeps its games listed: a folder inside it, or
/// exactly it, is not added either, and the page says when the copy shows up.
#[test]
fn a_folder_in_a_switched_off_game_folder_is_not_added() {
    let f = saturn();
    let root = fs::canonicalize(f.temp.path()).unwrap();
    let games = root.join("games");
    let copy = put_copy(&f, &games.join("Saturn"));
    let (config, database) = library_of(&root.join("profile"), &[&games]);
    archivefs_core::scan_source_folder_at(&config, &database, &games, "test").unwrap();
    let before = listed(&database);
    assert_eq!(before.len(), 1);
    archivefs_core::set_source_folder_enabled_at(&config, &database, &games, false).unwrap();

    let inner = put_copy(&f, &games.join("Other"));
    let exact = put_copy(&f, &games);
    for new in [&inner, &exact] {
        let update = place::update_library_at(&config, &database, new);
        let folder = games.clone();
        let listed = false;
        assert_eq!(update, LibraryUpdate::SwitchedOff { folder, listed });
        let said = library_note(Action::Publish, Some(&update)).unwrap();
        assert!(said.contains("once the game folder"), "{said}");
        assert_eq!(library_note(Action::Undo, Some(&update)), None);
    }
    // Listed before the folder was switched off: Undo says it still is.
    fs::rename(&copy, root.join("kept")).unwrap();
    let update = place::update_library_at(&config, &database, &copy);
    let said = library_note(Action::Undo, Some(&update)).unwrap();
    assert!(said.contains("still lists it"), "{said}");
    assert_eq!(game_folders(&config), [games]);
    assert_eq!(listed(&database), before, "one row per game");
}

/// "games2" is not inside "games", and only the system's folder is added, not
/// the whole folder that was chosen. A folder that holds a game folder is not.
#[test]
fn only_a_folder_new_to_the_library_is_added() {
    let f = saturn();
    let root = fs::canonicalize(f.temp.path()).unwrap();
    let games = root.join("games");
    fs::create_dir_all(&games).unwrap();
    let copy = put_copy(&f, &root.join("games2/Saturn"));
    let (config, database) = library_of(&root.join("profile"), &[&games]);
    assert_eq!(
        place::update_library_at(&config, &database, &copy),
        LibraryUpdate::Read
    );
    let added = root.join("games2/Saturn");
    assert_eq!(game_folders(&config), [games, added.clone()]);
    assert!(listed(&database).iter().any(|row| row.starts_with(&copy)));

    let outer = put_copy(&f, &root.join("games2"));
    let update = place::update_library_at(&config, &database, &outer);
    assert_eq!(update, LibraryUpdate::NotAdded(root.join("games2")));
    assert_eq!(game_folders(&config).len(), 2);
    assert!(
        library_note(Action::Publish, Some(&update))
            .unwrap()
            .contains("twice")
    );
}

/// A drive that ignores case has one "saturn" folder: its own spelling is used.
#[test]
fn an_existing_folder_keeps_its_spelling() {
    let names = |list: &[&str]| list.iter().map(|name| name.into()).collect::<Vec<_>>();
    let pick = |list: &[&str]| place::spelled(&names(list), "Saturn");
    assert_eq!(pick(&["Games", "saturn"]), Some("saturn".into()));
    assert_eq!(pick(&["SATURN", "Saturn"]), Some("Saturn".into()));
    assert_eq!(pick(&["Saturn 2", "PS1"]), None);

    let _data = archivefs_core::test_environment::isolate_test_data();
    let f = saturn();
    let chosen = fs::canonicalize(f.temp.path()).unwrap().join("drive");
    fs::create_dir_all(chosen.join("saturn")).unwrap();
    let place = Place {
        system: Some("Saturn"),
        chosen: Some(chosen.clone()),
        ..beside(&f.home(), &f.folder)
    };
    assert_eq!(place.prepare().unwrap(), chosen.join("saturn"));
    assert!(!chosen.join("Saturn").exists());
    assert!(place.searched().contains(&chosen.join("saturn")));
}

/// Undo of a copy the library never listed adds no game folder.
#[test]
fn undo_never_adds_a_game_folder() {
    let f = saturn();
    let root = fs::canonicalize(f.temp.path()).unwrap();
    let games = root.join("games");
    fs::create_dir_all(&games).unwrap();
    fs::create_dir_all(root.join("other/Saturn")).unwrap();
    let (config, database) = library_of(&root.join("profile"), &[&games]);
    let gone = root.join("other/Saturn/Game - patched");
    let update = place::update_library_at(&config, &database, &gone);
    assert_eq!(library_note(Action::Undo, Some(&update)), None);
    assert_eq!(game_folders(&config), [games]);
}

/// After EmuWiz was closed, copies in a folder chosen earlier are still found.
#[test]
fn a_folder_chosen_earlier_is_searched_after_a_restart() {
    let _data = archivefs_core::test_environment::isolate_test_data();
    let f = saturn();
    let chosen = fs::canonicalize(f.temp.path()).unwrap().join("elsewhere");
    let mut place = Place {
        system: Some("Saturn"),
        ..beside(&f.home(), &f.folder)
    };
    place.chosen = Some(chosen.clone());
    assert_eq!(place.prepare().unwrap(), chosen.join("Saturn"));
    // A damaged, cut-off line hides neither what is before nor after it.
    let file = archivefs_core::app_dirs::data_dir()
        .unwrap()
        .join("derived-patches/chosen-folders.txt");
    let mut bytes = fs::read(&file).unwrap();
    bytes.extend(b"\xff\xfe cut off");
    fs::write(&file, bytes).unwrap();
    let second = chosen.join("second");
    place.chosen = Some(second.clone());
    assert_eq!(place.prepare().unwrap(), second.join("Saturn"));
    assert!(place.searched().contains(&chosen.join("Saturn")));
    place.chosen = Some(chosen.clone());
    place.prepare().unwrap();
    place.chosen = None;
    assert!(place.searched().contains(&second.join("Saturn")));
    let searched = place.searched();
    let found = searched.iter().filter(|at| **at == chosen.join("Saturn"));
    assert_eq!(found.count(), 1, "{searched:?}");
}

#[test]
fn undo_says_when_the_library_list_is_not_up_to_date_yet() {
    let said = library_note(Action::Undo, Some(&LibraryUpdate::Later)).unwrap();
    assert!(said.contains("Search for Games"), "{said}");
    assert_eq!(library_note(Action::Undo, Some(&LibraryUpdate::Read)), None);
    assert_eq!(library_note(Action::Undo, None), None);
}

/// A drive that stops answering must not hold the page: Cancel frees it at
/// once, a new check can start, and the old answer is dropped.
#[test]
fn cancel_frees_the_page_while_a_check_is_stuck() {
    let f = saturn();
    let shared = Shared::default();
    let context = egui::Context::default();
    let (stuck, release) = std::sync::mpsc::channel::<()>();
    let (done, finished) = std::sync::mpsc::channel();
    start_review(&shared, &context, Vec::new(), move |_| {
        let _ = release.recv();
        done.send(()).unwrap();
        Err("from the stuck check".into())
    });
    let home = f.home();
    assert!(render_workflow(&shared, &home, &f.folder).contains("Cancel"));
    shared.lock().unwrap().cancel_check();
    assert!(!shared.lock().unwrap().busy);

    let generation = shared.lock().unwrap().begin_review().unwrap();
    stuck.send(()).unwrap();
    finished.recv().unwrap();
    {
        let mut state = shared.lock().unwrap();
        assert!(state.busy && state.error.is_none(), "still the new check");
        state.finish_review(generation, Err("from the new check".into()));
        assert_eq!(state.error.as_deref(), Some("from the new check"));
    }
    let gone = require_answering(&[home.join("Gone.zip")]).unwrap_err();
    assert!(gone.contains("drive is connected"), "{gone}");
}
