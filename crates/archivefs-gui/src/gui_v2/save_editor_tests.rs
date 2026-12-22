use super::*;
use archivefs_core::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider,
};
use std::fs;

/// A Zelda save built from the documented layout: file 1, three hearts.
fn zelda() -> Vec<u8> {
    let mut save = vec![0u8; 0x2000];
    save[0x3E5] = 0xAA;
    save[0x3E6] = 0x55;
    save[0x36C] = 0x18;
    save[0x36D] = 0x18;
    let sum = save[..0x4FE].chunks_exact(2).fold(0x5A5Au16, |sum, w| {
        sum.wrapping_sub(u16::from_le_bytes([w[0], w[1]]))
    });
    save[0x4FE..0x500].copy_from_slice(&sum.to_le_bytes());
    save
}

struct Scene {
    _home: tempfile::TempDir,
    ctx: egui::Context,
    state: State,
    save: PathBuf,
}

fn scene() -> Scene {
    let home = tempfile::tempdir().unwrap();
    let saves = home.path().join(".config/retroarch/saves");
    fs::create_dir_all(&saves).unwrap();
    fs::write(home.path().join(".config/retroarch/retroarch.cfg"), "").unwrap();
    let save = saves.join("Game.srm");
    fs::write(&save, zelda()).unwrap();
    let data = home.path().join("emuwiz");
    let state = State::for_home(
        home.path(),
        Dirs {
            staging: data.join("staging"),
            backups: data.join("backups"),
            receipts: data.join("receipts"),
        },
    );
    Scene {
        _home: home,
        ctx: egui::Context::default(),
        state,
        save,
    }
}

fn wait(scene: &mut Scene) {
    for _ in 0..500 {
        scene.state.poll(&scene.ctx);
        if scene.state.job.is_none() {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    panic!("the worker did not finish");
}

fn visible(scene: &mut Scene) -> String {
    fn text(shape: &egui::epaint::Shape, output: &mut String) {
        match shape {
            egui::epaint::Shape::Text(text) => {
                output.push_str(text.galley.text());
                output.push('\n');
            }
            egui::epaint::Shape::Vec(shapes) => shapes.iter().for_each(|shape| text(shape, output)),
            _ => {}
        }
    }
    let state = &mut scene.state;
    let output = scene.ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 2400.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| show(ui, state));
        },
    );
    let mut all = String::new();
    for clipped in output.shapes {
        text(&clipped.shape, &mut all);
    }
    all
}

fn read(scene: &mut Scene) {
    scene.state.started = true;
    scene.state.refresh(&scene.ctx.clone());
    wait(scene);
    scene
        .state
        .open_path(&scene.ctx.clone(), scene.save.clone());
    wait(scene);
}

/// Read, and its release chosen.
fn opened(scene: &mut Scene) {
    read(scene);
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    let usa = release::chosen(document, "usa");
    document.identify(usa).unwrap();
}

#[test]
fn the_page_lists_opens_and_shows_named_values() {
    let mut scene = scene();
    opened(&mut scene);
    let text = visible(&mut scene);
    for expected in [
        "RetroArch saves EmuWiz can edit (1)",
        "Checksums correct",
        "Rupees",
        "Heart containers",
        "Sword",
        "No changes yet.",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
}

#[test]
fn original_and_proposed_values_are_shown_and_nothing_is_written() {
    let mut scene = scene();
    opened(&mut scene);
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    let result = document.set("file.0.rupees", &Value::Number(777));
    scene.state.edited(result);
    let text = visible(&mut scene);
    for expected in [
        "Proposed changes",
        "Original",
        "Proposed",
        "777",
        "Replace the save…",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert!(
        !text.contains("Replace this save?"),
        "confirmation needs a preview first"
    );
    assert_eq!(fs::read(&scene.save).unwrap(), zelda());
    // A refused value is explained and not kept.
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    let result = document.set("file.0.rupees", &Value::Number(1000));
    scene.state.edited(result);
    assert!(visible(&mut scene).contains("must be between 0 and 999"));
}

#[test]
fn the_hex_and_compare_tabs_show_differences() {
    let mut scene = scene();
    opened(&mut scene);
    scene.state.tab = Tab::Hex;
    assert!(visible(&mut scene).contains("00000000"));
    let mut other = zelda();
    other[0x360] = 5;
    other[0x4FE] = other[0x4FE].wrapping_sub(5);
    let path = scene.save.with_file_name("other.srm");
    fs::write(&path, other).unwrap();
    scene.state.compare_with(&scene.ctx.clone(), path);
    wait(&mut scene);
    scene.state.tab = Tab::Compare;
    let text = visible(&mut scene);
    assert!(
        text.contains("The other save") && text.contains("Rupees"),
        "{text}"
    );
}

#[test]
fn an_unsupported_file_is_refused_in_plain_words() {
    let mut scene = scene();
    let path = scene.save.with_file_name("noise.bin");
    fs::write(&path, b"not a save at all").unwrap();
    scene.state.started = true;
    scene.state.open_path(&scene.ctx.clone(), path);
    wait(&mut scene);
    assert!(scene.state.opened.is_none());
    assert!(visible(&mut scene).contains("does not recognise this"));
}

#[test]
fn a_write_that_may_have_happened_is_never_called_unchanged() {
    assert_eq!(
        failed_write("Not replaced", (false, "x".into())).0,
        Notice::NotDone
    );
    let (notice, text) = failed_write("Not replaced", (true, "x".into()));
    assert_eq!(notice, Notice::Check);
    assert!(!text.contains("Not replaced") && text.contains("restore-backups"));
}

#[test]
fn an_edit_withdraws_the_confirmation() {
    let mut scene = scene();
    opened(&mut scene);
    let edit = |scene: &mut Scene, value| {
        let document = &mut scene.state.opened.as_mut().unwrap().document;
        let result = document.set("file.0.rupees", &Value::Number(value));
        scene.state.edited(result);
    };
    edit(&mut scene, 5);
    scene.state.preview(&scene.ctx.clone());
    // Edited while the check was running.
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    document.set("file.0.rupees", &Value::Number(6)).unwrap();
    wait(&mut scene);
    assert!(scene.state.prepared.is_none());
    scene.state.preview(&scene.ctx.clone());
    wait(&mut scene);
    assert!(scene.state.prepared.is_some(), "{:?}", scene.state.message);
    edit(&mut scene, 7);
    assert!(scene.state.prepared.is_none());
    assert!(!visible(&mut scene).contains("Replace this save?"));
    assert_eq!(fs::read(&scene.save).unwrap(), zelda());
}

#[test]
fn the_save_state_warning_is_shown_before_and_at_confirmation() {
    let mut scene = scene();
    opened(&mut scene);
    let warned = |scene: &mut Scene| {
        let text = visible(scene)
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        text.contains("Older save states may overwrite your edited save.")
            && text.contains("the game's own Continue or Load menu.")
            && text.contains("Automatic save-state loading can also cause this.")
    };
    assert!(!warned(&mut scene), "nothing to commit yet");
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    let result = document.set("file.0.rupees", &Value::Number(5));
    scene.state.edited(result);
    assert!(warned(&mut scene), "beside the commit buttons");
    scene.state.preview(&scene.ctx.clone());
    wait(&mut scene);
    assert!(scene.state.prepared.is_some());
    assert!(warned(&mut scene), "at the confirmation");
}

#[test]
fn a_worker_that_dies_while_writing_is_never_called_unchanged() {
    for (writing, expected) in [(true, Notice::Check), (false, Notice::NotDone)] {
        let mut scene = scene();
        opened(&mut scene);
        let (sender, receiver) = mpsc::channel();
        drop(sender);
        scene.state.job = Some(receiver);
        scene.state.writing = writing;
        scene.state.poll(&scene.ctx.clone());
        assert_eq!(scene.state.message.as_ref().unwrap().0, expected);
        assert_eq!(
            scene.state.job.is_some(),
            writing,
            "a write is looked at again"
        );
        wait(&mut scene);
        assert!(scene.state.opened.is_some());
    }
}

#[test]
fn a_search_shows_only_the_values_it_names() {
    let mut scene = scene();
    opened(&mut scene);
    scene.state.find = "LINK rup".into();
    let text = visible(&mut scene);
    assert!(
        text.contains("Rupees") && !text.contains("Hookshot"),
        "{text}"
    );
    scene.state.find = "no such value".into();
    assert!(visible(&mut scene).contains("No value has that name."));
}

/// A Super Mario 64 save as the game lays it out, with one started file.
fn mario() -> Vec<u8> {
    let mut save = vec![0u8; 0x200];
    for file in 0..8 {
        save[file * 0x38 + 0x34..][..4].copy_from_slice(&[0x44, 0x41, 0x00, 0x85]);
    }
    for copy in [0, 0x38] {
        save[copy + 0xB] = 1;
        save[copy + 0x37] = 0x86;
    }
    save[0x1DC..0x1DE].copy_from_slice(b"HI");
    save
}

#[test]
fn a_save_of_unknown_release_is_shown_and_becomes_editable_by_choice_or_rom() {
    let mut scene = scene();
    fs::write(&scene.save, mario()).unwrap();
    read(&mut scene);
    let text = visible(&mut scene);
    for expected in [
        "View only",
        "Choose it below, or pick the ROM",
        "Back up unchanged…",
        "Best coin score",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    let document = scene.state.opened.as_ref().unwrap().document.clone();
    scene.state.identify(release::chosen(&document, "japan"));
    let text = visible(&mut scene);
    assert!(text.contains("Can be edited") && text.contains("Japan, chosen by you"));
    let rom = scene.save.with_file_name("elsewhere.z64");
    let mut header = vec![0u8; 0x1000];
    header[..4].copy_from_slice(&[0x80, 0x37, 0x12, 0x40]);
    header[0x3B..0x3F].copy_from_slice(b"NSMP");
    fs::write(&rom, &header).unwrap();
    scene.state.identify_from(&scene.ctx.clone(), rom.clone());
    wait(&mut scene);
    let text = visible(&mut scene);
    assert!(
        text.contains("Europe, from the header of elsewhere.z64"),
        "{text}"
    );
    // A ROM of another game settles nothing and leaves the choice as it was.
    header[0x3B..0x3F].copy_from_slice(b"NZLP");
    fs::write(&rom, &header).unwrap();
    scene.state.identify_from(&scene.ctx.clone(), rom);
    wait(&mut scene);
    let text = visible(&mut scene);
    assert!(
        text.contains("another game") && text.contains("Can be edited"),
        "{text}"
    );
    // The choice survives reading the same save again.
    scene.state.reopen(&scene.ctx.clone());
    wait(&mut scene);
    assert!(visible(&mut scene).contains("Can be edited"));
    // Opening the file again asks again: it may be another save by now.
    read(&mut scene);
    assert!(visible(&mut scene).contains("View only"));
}

#[test]
fn a_file_that_cannot_be_edited_can_still_be_looked_at_and_copied() {
    let mut scene = scene();
    opened(&mut scene);
    let other = scene.save.with_file_name("notes.bin");
    fs::write(&other, b"not a save at all").unwrap();
    scene.state.open_path(&scene.ctx.clone(), other.clone());
    wait(&mut scene);
    let text = visible(&mut scene);
    assert!(text.contains("Not a save EmuWiz can edit"), "{text}");
    assert!(
        text.contains("Back up unchanged…") && text.contains("6E 6F 74"),
        "{text}"
    );
    let copy = other.with_file_name("notes (backup).bin");
    scene
        .state
        .export_unchanged(&scene.ctx.clone(), other.clone(), copy.clone());
    wait(&mut scene);
    assert!(visible(&mut scene).contains("Unchanged copy written and checked"));
    assert_eq!(fs::read(copy).unwrap(), fs::read(other).unwrap());
}

/// A Pokémon Red save with one started file and no Pokémon.
fn red() -> Vec<u8> {
    let mut save = vec![0u8; 0x8000];
    save[0x2598..0x259A].copy_from_slice(&[0x80, 0x50]);
    save[0x25F6..0x25F8].copy_from_slice(&[0x81, 0x50]);
    for end in [0x25CA, 0x2F2D, 0x30C1] {
        save[end] = 0xFF;
    }
    let sum = save[0x2598..0x3523]
        .iter()
        .fold(0u8, |sum, byte| sum.wrapping_add(*byte));
    save[0x3523] = !sum;
    save
}

struct Closed;

impl QuiescenceProvider for Closed {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Closed
    }
}

#[test]
fn an_untried_release_is_replaced_only_after_a_tick() {
    let mut scene = scene();
    fs::write(&scene.save, red()).unwrap();
    read(&mut scene);
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    let other = release::chosen(document, "other");
    document.identify(other).unwrap();
    let result = document.set("money", &Value::Number(5));
    scene.state.edited(result);
    assert!(visible(&mut scene).contains("Can be edited, not fully tested"));
    scene.state.accepts_untried = true;
    scene.state.preview(&scene.ctx.clone());
    wait(&mut scene);
    assert!(!scene.state.accepts_untried, "ticked anew each time");
    // Whether an emulator runs on this machine is not the point here.
    let dirs = scene.state.dirs().unwrap();
    let opened = scene.state.opened.as_ref().unwrap();
    let prepared = commit::prepare(opened, &scene.state.found, &dirs, &Closed).unwrap();
    scene.state.prepared = Some(Box::new(prepared));
    assert!(
        visible(&mut scene)
            .contains("Blue in other languages was not fully tested. Replace my save anyway")
    );
    scene.state.apply(&scene.ctx.clone());
    wait(&mut scene);
    let (notice, text) = scene.state.message.clone().unwrap();
    assert_eq!(notice, Notice::NotDone);
    assert!(text.contains("was not accepted"), "{text}");
    assert_eq!(fs::read(&scene.save).unwrap(), red());
    wait(&mut scene);
}

#[test]
fn a_value_no_game_has_shown_is_labelled_before_and_after_the_edit() {
    let mut scene = scene();
    fs::write(&scene.save, red()).unwrap();
    read(&mut scene);
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    let usa = release::chosen(document, "usa");
    document.identify(usa).unwrap();
    let marks = |scene: &mut Scene| {
        visible(scene)
            .matches("edit not tested in the game")
            .count()
    };
    assert_eq!(marks(&mut scene), 1, "the Game Corner coins");
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    let result = document.set("coins", &Value::Number(5));
    scene.state.edited(result);
    assert_eq!(marks(&mut scene), 2, "and their proposed value");
    let opened = scene.state.opened.as_ref().unwrap();
    let changes = opened.document.changes();
    assert_eq!(
        untried_consent(None, &changes),
        "Game Corner coins was not fully tested. Replace my save anyway"
    );
}

/// A save no built-in format knows, and a template of the person's for it.
fn quest_scene() -> (
    Scene,
    PathBuf,
    archivefs_core::save_editor::template::Template,
) {
    use archivefs_core::save_editor::template::{
        ByteOrder, Encoding, Kind, Template, TemplateField,
    };
    let scene = scene();
    let path = scene.save.with_file_name("Quest.srm");
    let mut bytes: Vec<u8> = (0..4096u32).map(|i| (i * 7 % 251) as u8).collect();
    bytes[0x40] = 3;
    fs::write(&path, &bytes).unwrap();
    // RetroArch's history ties Quest.srm to one game file.
    let history = scene
        ._home
        .path()
        .join(".config/retroarch/content_history.lpl");
    fs::write(
        scene._home.path().join(".config/retroarch/retroarch.cfg"),
        format!("content_history_path = \"{}\"\n", history.display()),
    )
    .unwrap();
    fs::write(
        &history,
        r#"{"version":"1.5","items":[{"path":"/roms/quest/Quest.gb","label":"","core_path":"/cores/x_libretro.so","core_name":"X","crc32":"","db_name":""}]}"#,
    )
    .unwrap();
    let mut template = Template::new("Quest values", 4096);
    template.game = "Quest".into();
    template.recognise.games.push("game file Quest.gb".into());
    template.fields.push(TemplateField {
        id: "lives".into(),
        label: "Lives".into(),
        group: String::new(),
        at: 0x40,
        size: 1,
        order: ByteOrder::Little,
        encoding: Encoding::Binary,
        bits: None,
        kind: Kind::Number { min: 0, max: 99 },
    });
    (scene, path, template)
}

#[test]
fn a_users_template_opens_view_only_until_accepted_and_is_never_shown_as_verified() {
    let (mut scene, path, template) = quest_scene();
    let store = scene.state.templates.clone().unwrap();
    store.save(&template, None).unwrap();
    scene.state.started = true;
    scene.state.refresh(&scene.ctx.clone());
    wait(&mut scene);
    assert!(visible(&mut scene).contains("Quest (user template)"));
    scene.state.open_path(&scene.ctx.clone(), path.clone());
    wait(&mut scene);
    let text = visible(&mut scene);
    for expected in [
        "User-defined template",
        "Not verified by EmuWiz",
        "View only",
        "Accept this template",
        "Lives",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert!(!text.contains("Checksums correct"));
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    assert!(document.set("lives", &Value::Number(9)).is_err());
    scene.state.accept_template(&scene.ctx.clone());
    wait(&mut scene);
    assert!(store.accepted(&template));
    let text = visible(&mut scene);
    assert!(text.contains("Accepted by you") && text.contains("User-defined template"));
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    document.set("lives", &Value::Number(9)).unwrap();
    assert_eq!(
        fs::read(&path).unwrap()[0x40],
        3,
        "nothing is written by an edit"
    );
}

#[test]
fn a_template_not_linked_to_the_saves_game_waits_for_confirmation() {
    let (mut scene, path, mut template) = quest_scene();
    template.recognise.games.clear();
    let store = scene.state.templates.clone().unwrap();
    let stored = store.save(&template, None).unwrap();
    store.accept(&stored.template).unwrap();
    scene.state.started = true;
    scene.state.refresh(&scene.ctx.clone());
    wait(&mut scene);
    let text = visible(&mut scene);
    assert!(!text.contains("Quest (user template)"), "{text}");
    assert!(text.contains("Not linked to a template"), "{text}");
    // Accepted, the same size, yet not opened with it on its own.
    scene.state.open_path(&scene.ctx.clone(), path.clone());
    wait(&mut scene);
    assert!(scene.state.opened.is_none());
    assert!(visible(&mut scene).contains("Open with “Quest values”…"));
    scene.state.choosing = Some(stored);
    let text = visible(&mut scene);
    for expected in [
        "Use this template for this save?",
        "is not linked to any game yet",
        "this save belongs to game file Quest.gb",
        "Use it once",
        "Use it and link it to game file Quest.gb",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert!(
        scene.state.opened.is_none(),
        "nothing opens until confirmed"
    );
    assert!(
        !text.contains("Remember it for this save"),
        "a save of a known game is linked by its game, not its file"
    );
}

#[test]
fn an_unidentified_save_can_remember_its_template_and_then_opens_without_asking() {
    let (mut scene, path, mut template) = quest_scene();
    template.recognise.games.clear();
    // No play history: EmuWiz cannot tell which game the save is.
    fs::write(
        scene._home.path().join(".config/retroarch/retroarch.cfg"),
        "",
    )
    .unwrap();
    let store = scene.state.templates.clone().unwrap();
    let stored = store.save(&template, None).unwrap();
    scene.state.started = true;
    scene.state.refresh(&scene.ctx.clone());
    wait(&mut scene);
    scene.state.open_path(&scene.ctx.clone(), path.clone());
    wait(&mut scene);
    assert!(scene.state.opened.is_none());
    scene.state.choosing = Some(stored.clone());
    let text = visible(&mut scene);
    for expected in [
        "EmuWiz cannot tell which game this save belongs to",
        "Use it once",
        "Remember it for this save",
        "Cancel",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert!(!text.contains("link it to"), "no game to link to");

    // Remembered: the next opening asks nothing, and the choice can be undone.
    let context = scene
        .state
        .found
        .saves
        .iter()
        .find(|save| save.path == path)
        .unwrap()
        .context
        .clone();
    store
        .remember(
            &path,
            &archivefs_core::save_editor::template::store::Remembered {
                template: stored.key.clone(),
                context,
            },
        )
        .unwrap();
    scene.state.choosing = None;
    scene.state.refresh(&scene.ctx.clone());
    wait(&mut scene);
    assert!(visible(&mut scene).contains("remembered for this save"));
    scene.state.open_path(&scene.ctx.clone(), path.clone());
    wait(&mut scene);
    assert!(
        scene.state.opened.is_some(),
        "opened with the remembered template"
    );
    let text = visible(&mut scene);
    for expected in [
        "Remembered for this save, not verified",
        "Change template…",
        "Forget remembered template",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert!(!text.contains("Use this template for this save?"));
    assert!(text.contains("Your templates ("), "the template list");
}

#[test]
fn a_file_no_format_knows_offers_the_templates_that_fit_it() {
    let (mut scene, path, template) = quest_scene();
    let store = scene.state.templates.clone().unwrap();
    let elsewhere = scene._home.path().join("Quest copy.sav");
    fs::copy(&path, &elsewhere).unwrap();
    scene.state.started = true;
    scene.state.refresh(&scene.ctx.clone());
    wait(&mut scene);
    scene.state.open_path(&scene.ctx.clone(), elsewhere.clone());
    wait(&mut scene);
    assert!(visible(&mut scene).contains("None of your own templates fits this file"));
    store.save(&template, None).unwrap();
    scene.state.refresh(&scene.ctx.clone());
    wait(&mut scene);
    assert!(visible(&mut scene).contains("Open with “Quest values”"));
}

#[test]
fn a_working_copy_opens_named_as_one_beside_the_original_it_came_from() {
    // Owner 2026-12-22: the copy on this computer opens in the Save Editor,
    // clearly not the save the game uses, and is found as such however it is
    // opened (EmuWiz's record of the copy, not its name).
    let mut scene = scene();
    read(&mut scene);
    let local = scene._home.path().join("this-computer");
    fs::create_dir(&local).unwrap();
    let copy_path = local.join("Game.srm");
    fs::write(&copy_path, zelda()).unwrap();
    let records = scene._home.path().join("emuwiz/save-working-copies");
    let record = archivefs_core::save_storage_guard::record_working_copy(
        &records,
        &scene.save,
        &archivefs_core::save_storage_guard::LocalCopy {
            path: copy_path.clone(),
            sha256: String::new(),
            bytes: 0,
        },
    )
    .unwrap();
    scene.state.copies_root = Some(records);
    scene.state.open_path(&scene.ctx.clone(), copy_path.clone());
    wait(&mut scene);
    assert_eq!(scene.state.working_copy.as_ref(), Some(&record));
    let text = visible(&mut scene);
    for expected in [
        "Working copy, not the save the game uses",
        "but the game still uses the original save at",
        "copy the working copy over the original",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    // Opening the original again is the original, not the copy.
    scene
        .state
        .open_path(&scene.ctx.clone(), scene.save.clone());
    wait(&mut scene);
    assert!(scene.state.working_copy.is_none());
    assert!(!visible(&mut scene).contains("Working copy"));
}

#[test]
fn a_save_on_a_drive_emuwiz_cannot_watch_says_so_before_any_change_is_prepared() {
    let mut scene = scene();
    opened(&mut scene);
    scene.state.where_for_tests(
        Some(archivefs_core::save_storage_guard::UnwatchableSave {
            filesystem: "SMB".into(),
            cannot_copy: None,
        }),
        None,
    );
    let document = &mut scene.state.opened.as_mut().unwrap().document;
    let result = document.set("file.0.rupees", &Value::Number(777));
    scene.state.edited(result);
    let text = visible(&mut scene);
    for expected in [
        "This save can't be changed here",
        "EmuWiz can't change saves in this folder.",
        "Advanced details",
        "Save an edited copy",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert!(
        !text.to_lowercase().contains("close the emulator"),
        "{text}"
    );
    assert_eq!(fs::read(&scene.save).unwrap(), zelda());
}
