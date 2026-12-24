use super::*;
use archivefs_core::Database;
use archivefs_core::dat::sources::{DatSourceEntry, DatSourceKind, DatSourceRegistry};
use archivefs_core::safe_read::TrustedRoots;
use std::os::unix::ffi::OsStrExt;

struct Fixture {
    _dir: tempfile::TempDir,
    db: PathBuf,
    inventory: CatalogueInventorySnapshot,
    selection: Selection,
}
impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("roms");
        std::fs::create_dir(&root).unwrap();
        let dat = dir.path().join("gb.dat");
        std::fs::write(&dat,r#"<datafile><header><name>Nintendo - Game Boy</name><author>No-Intro</author><version>synthetic</version></header><game name="Synthetic"><rom name="game.gb" size="4" sha1="81fe8bfe87576c3ecb22426f8e57847382917acf"/></game></datafile>"#).unwrap();
        let rom = root.join("game.gb");
        std::fs::write(&rom, b"abcd").unwrap();
        let db = dir.path().join("library.sqlite3");
        Database::open_or_create(&db).unwrap();
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute("INSERT INTO source_folders(id,path,first_seen_at,last_seen_in_config_at) VALUES(1,?1,'now','now')",[root.as_os_str().as_bytes()]).unwrap();
        conn.execute("INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,first_seen_at,last_seen_at,created_at,updated_at) VALUES(1,1,?1,?2,?1,'direct_game_image','Synthetic','synthetic','now','now','now','now')",rusqlite::params![b"game.gb".as_slice(),rom.as_os_str().as_bytes()]).unwrap();
        conn.execute("INSERT INTO platform_assignments(archive_id,platform,source,is_current,assigned_at) VALUES(1,'Game Boy','manual',1,'now')",[]).unwrap();
        let mut registry = DatSourceRegistry::default();
        registry
            .add(DatSourceEntry::new(
                "test".into(),
                "Synthetic".into(),
                dat,
                DatSourceKind::File,
            ))
            .unwrap();
        let inventory = CatalogueInventorySnapshot {
            local_registry: registry,
            managed_sources: Default::default(),
            managed_root: dir.path().join("managed"),
        };
        let selection = Selection {
            platform: "Game Boy".into(),
            catalogue: CatalogueRef::local("test"),
            collection: None,
            database: Some(db.clone()),
            source_binding: "test".into(),
        };
        Self {
            _dir: dir,
            db,
            inventory,
            selection,
        }
    }
    fn preview(&self) -> Box<VerificationPreview> {
        Box::new(
            preview_library_verification(
                resolve_catalogue(&self.selection.catalogue, self.inventory.inputs()).unwrap(),
                self.db.clone(),
                "Game Boy".into(),
                None,
            )
            .unwrap(),
        )
    }
}
fn finish(c: &mut Controller) {
    let until = Instant::now() + std::time::Duration::from_secs(10);
    while c.busy() {
        c.poll();
        assert!(Instant::now() < until, "worker timed out");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
}
#[test]
fn terminal_completion_is_not_lost_or_reclassified_as_disconnect() {
    let (sender, receiver) = mpsc::channel();
    let mut c = Controller::default();
    c.receiver = Some(receiver);
    sender.send(Message::Progress("hashing".into())).unwrap();
    sender
        .send(Message::Finished(Ok(Box::new(VerificationTotals {
            verified: 1,
            ..Default::default()
        }))))
        .unwrap();
    drop(sender);
    c.poll();
    assert!(!c.busy());
    assert!(c.saved);
    assert_eq!(c.totals.as_ref().unwrap().verified, 1);
    assert!(c.error.is_none());
}
#[test]
fn changed_system_catalogue_collection_database_or_source_invalidates_confirmation() {
    let f = Fixture::new();
    for change in 0..5 {
        let mut c = Controller::default();
        c.select(f.selection.clone());
        c.preview = Some(f.preview());
        let mut changed = f.selection.clone();
        match change {
            0 => changed.platform = "Game Boy Color".into(),
            1 => changed.catalogue = CatalogueRef::local("another"),
            2 => changed.collection = Some(PathBuf::from("/other")),
            3 => changed.database = Some(PathBuf::from("/other.sqlite3")),
            _ => changed.source_binding = "changed source".into(),
        };
        c.select(changed);
        assert!(c.preview.is_none());
    }
}
fn frame(
    ctx: &egui::Context,
    c: &mut Controller,
    f: &Fixture,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024.0, 600.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                c.show(
                    ui,
                    Some(f.inventory.clone()),
                    Some(f.db.clone()),
                    TrustedRoots::none(),
                    true,
                );
            });
        },
    )
}
fn button(output: &egui::FullOutput, label: &str) -> egui::Pos2 {
    output
        .shapes
        .iter()
        .find_map(|s| match &s.shape {
            egui::Shape::Text(t) if t.galley.text() == label => Some(t.pos + t.galley.size() / 2.0),
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing button {label}"))
}
fn click(ctx: &egui::Context, c: &mut Controller, f: &Fixture, label: &str) {
    let output = frame(ctx, c, f, vec![]);
    let pos = button(&output, label);
    assert!(pos.y < 560.0, "primary action outside 1024×600: {pos:?}");
    frame(
        ctx,
        c,
        f,
        vec![
            egui::Event::PointerMoved(pos),
            egui::Event::PointerButton {
                pos,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            },
        ],
    );
    frame(
        ctx,
        c,
        f,
        vec![egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        }],
    );
}
#[test]
fn gui_preview_then_confirm_is_required_before_database_writes() {
    let f = Fixture::new();
    let mut c = Controller::default();
    c.select(f.selection.clone());
    let ctx = egui::Context::default();
    frame(&ctx, &mut c, &f, vec![]);
    click(&ctx, &mut c, &f, "Preview verification");
    finish(&mut c);
    assert!(c.preview.is_some(), "{:?}", c.error);
    assert!(
        Database::open_read_only(&f.db)
            .unwrap()
            .library_dat_identities_for_item(1)
            .unwrap()
            .is_empty()
    );
    click(&ctx, &mut c, &f, "Confirm verification");
    finish(&mut c);
    assert_eq!(c.totals.as_ref().unwrap().verified, 1);
    let evidence = Database::open_read_only(&f.db)
        .unwrap()
        .library_dat_identities_for_item(1)
        .unwrap();
    assert_eq!(evidence.len(), 1);
    assert!(evidence[0].source.catalogue_sha256.is_some());
}
#[test]
fn confirm_button_accepts_keyboard_at_1024_by_600() {
    let f = Fixture::new();
    let mut c = Controller::default();
    c.select(f.selection.clone());
    c.preview = Some(f.preview());
    let ctx = egui::Context::default();
    frame(&ctx, &mut c, &f, vec![]);
    let key = |key| egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Default::default(),
    };
    frame(&ctx, &mut c, &f, vec![key(egui::Key::Tab)]);
    frame(&ctx, &mut c, &f, vec![key(egui::Key::Enter)]);
    assert!(c.busy(), "Enter must confirm focused native button");
    finish(&mut c);
    assert_eq!(c.totals.as_ref().unwrap().verified, 1);
}

/// The whole Check My Games page of the fixture's system, with a preview that
/// waits for its confirmation.
fn previewed_page(f: &Fixture) -> (DatSourcesPageState, DatSourcesPageUi) {
    let root = f._dir.path();
    let mut page = DatSourcesPageState::load_with_transaction_dir_and_managed_paths(
        root.join("sources.toml"),
        vec![root.join("roms")],
        TrustedRoots::none(),
        root.join("journals"),
        root.join("managed.toml"),
        root.join("managed"),
    );
    page.draft = f.inventory.local_registry.clone();
    page.start_validate("test".into());
    let until = Instant::now() + std::time::Duration::from_secs(10);
    while page.is_busy() {
        page.poll();
        assert!(Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    page.poll();
    let mut other = page.draft.get("test").unwrap().clone();
    other.id = "other".into();
    let other_path = root.join("other.dat");
    std::fs::copy(&other.path, &other_path).unwrap();
    other.path = other_path;
    other.display_name = "Other installed catalogue".into();
    page.draft.add(other).unwrap();
    page.saved = page.draft.clone();
    let inventory = CatalogueInventorySnapshot {
        local_registry: page.draft.clone(),
        ..f.inventory.clone()
    };
    let mut state = DatSourcesPageUi::default();
    state.simple.open_verification(
        CatalogueRef::local("test"),
        Some("Game Boy".into()),
        root.join("roms"),
    );
    state.catalogue_picker.ensure_loaded_with(inventory.clone());
    while state.catalogue_picker.loading {
        state.catalogue_picker.poll();
        assert!(Instant::now() < until);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    let selection = Selection {
        collection: Some(root.join("roms")),
        source_binding: format!("{:?}", inventory.local_registry.get("test")),
        ..f.selection.clone()
    };
    state.simple.verification.select(selection.clone());
    state.simple.verification.preview = Some(Box::new(
        preview_library_verification(
            resolve_catalogue(&selection.catalogue, inventory.inputs()).unwrap(),
            f.db.clone(),
            "Game Boy".into(),
            selection.collection.clone(),
        )
        .unwrap(),
    ));
    (page, state)
}

#[test]
fn full_blue_platform_page_keeps_confirm_visible_at_1024_by_600() {
    let f = Fixture::new();
    let (page, mut state) = previewed_page(&f);
    let ctx = egui::Context::default();
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024.0, 600.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                super::super::simple::show_with_inputs(
                    ui,
                    &page.view(),
                    &mut state,
                    Some(f.db.clone()),
                    TrustedRoots::none(),
                );
            });
        },
    );
    let pos = button(&output, "Confirm verification");
    assert!(pos.y < 560.0, "full page primary below viewport: {pos:?}");
    assert!(
        Database::open_read_only(&f.db)
            .unwrap()
            .library_dat_identities_for_item(1)
            .unwrap()
            .is_empty()
    );
}

#[test]
fn source_cards_preserve_arcade_member_audits_and_discovery_but_bound_rom_verification() {
    use archivefs_core::dat::catalogue_selection::LocalCatalogueMemberRef;
    let dir = tempfile::tempdir().unwrap();
    let catalogue_root = dir.path().join("catalogues");
    std::fs::create_dir(&catalogue_root).unwrap();
    let mut registry = DatSourceRegistry::default();
    let mut entry = DatSourceEntry::new(
        "arcade".into(),
        "Arcade".into(),
        catalogue_root,
        DatSourceKind::Folder,
    );
    entry.platform = Some("Arcade".into());
    registry.add(entry).unwrap();
    let action = DatSourcesPageAction::VerifyCatalogue {
        reference: CatalogueRef::Local {
            source_id: "arcade".into(),
            member: Some(LocalCatalogueMemberRef {
                relative_path: PathBuf::from("member.dat"),
            }),
        },
        scan_root: PathBuf::from("/disposable/roms"),
    };
    assert!(source_card_selection(&action, &registry, &[], false).is_none());
    registry.get_mut("arcade").unwrap().platform = Some("Game Boy".into());
    let (reference, platform, collection) =
        source_card_selection(&action, &registry, &[], false).unwrap();
    assert_eq!(platform.as_deref(), Some("Game Boy"));
    assert_eq!(collection, PathBuf::from("/disposable/roms"));
    assert!(matches!(
        reference,
        CatalogueRef::Local {
            member: Some(_),
            ..
        }
    ));
    assert!(source_card_selection(&action, &registry, &[], true).is_none());
}

// ---- Shared verified-game fixture: assignment after confirmed verification ----

fn fixture_inventory(
    game: &crate::gui_v2::verified_game_fixture::VerifiedGame,
    assigned: Option<&str>,
) -> CatalogueInventorySnapshot {
    let config = archivefs_core::dat::sources::load_dat_sources_config_from(
        game.profile.join("dat_sources.toml"),
    )
    .unwrap();
    let (mut local_registry, problems) = DatSourceRegistry::from_config(&config);
    assert!(problems.is_empty(), "{problems:?}");
    if let Some(platform) = assigned {
        let mut entry = local_registry
            .get(crate::gui_v2::verified_game_fixture::DAT_SOURCE_ID)
            .unwrap()
            .clone();
        entry.platform = Some(platform.into());
        local_registry.remove(&entry.id);
        local_registry.add(entry).unwrap();
    }
    CatalogueInventorySnapshot {
        local_registry,
        managed_sources: Default::default(),
        managed_root: game.profile.join("managed-dats"),
    }
}

fn fixture_selection(
    game: &crate::gui_v2::verified_game_fixture::VerifiedGame,
    platform: &str,
) -> Selection {
    Selection {
        platform: platform.into(),
        catalogue: CatalogueRef::local(crate::gui_v2::verified_game_fixture::DAT_SOURCE_ID),
        collection: Some(game.roms.clone()),
        database: Some(game.database.clone()),
        source_binding: "fixture".into(),
    }
}

#[test]
fn preview_alone_offers_no_assignment_and_a_confirmed_compatible_verification_does() {
    use crate::gui_v2::verified_game_fixture::{DAT_SOURCE_ID, RomState, VerifiedGame};
    let game = VerifiedGame::unregistered(RomState::Normal);
    game.register_source();
    game.scan();
    let mut c = Controller::default();
    c.select(fixture_selection(&game, "SNES"));
    c.start_preview(fixture_inventory(&game, None), game.database.clone(), false);
    finish(&mut c);
    assert!(c.preview.is_some(), "{:?}", c.error);
    assert!(
        c.assignable().is_none(),
        "a preview must not establish an assignment"
    );
    assert_eq!(c.completions(), 0);
    c.confirm(TrustedRoots::from_paths([&game.roms]));
    finish(&mut c);
    assert!(c.error.is_none(), "{:?}", c.error);
    assert_eq!(c.totals.as_ref().unwrap().verified, 1);
    assert_eq!(c.completions(), 1);
    assert_eq!(
        c.assignable(),
        Some(&(DAT_SOURCE_ID.to_string(), "SNES".to_string()))
    );
    assert!(
        game.verified_platform().is_some(),
        "the saved evidence verifies the game"
    );
}

#[test]
fn an_incompatible_or_disagreeing_catalogue_can_never_be_offered_for_assignment() {
    use crate::gui_v2::verified_game_fixture::{RomState, VerifiedGame};
    let game = VerifiedGame::unregistered(RomState::Normal);
    game.register_source();
    game.scan();
    // The DAT header names SNES; another system is refused by the preview.
    for (selected, assigned) in [("Game Boy Color", None), ("SNES", Some("NES"))] {
        let mut c = Controller::default();
        c.select(fixture_selection(&game, selected));
        c.start_preview(
            fixture_inventory(&game, assigned),
            game.database.clone(),
            false,
        );
        finish(&mut c);
        assert!(
            c.preview.is_none(),
            "{selected}/{assigned:?} must be refused"
        );
        assert!(c.error.is_some());
        c.confirm(TrustedRoots::from_paths([&game.roms]));
        finish(&mut c);
        assert!(c.assignable().is_none(), "{selected}/{assigned:?}");
        assert_eq!(c.completions(), 0);
    }
}

fn screen(ctx: &egui::Context, c: &mut Controller, f: &Fixture) -> String {
    frame(ctx, c, f, vec![])
        .shapes
        .iter()
        .filter_map(|s| match &s.shape {
            egui::Shape::Text(t) => Some(t.galley.text().to_string()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Check Games on a real FUSE mount: the first check and a later re-check
/// skip the mounted game; including it is a separate, confirmed step.
#[test]
fn a_mounted_game_is_skipped_until_it_is_included_and_confirmed() {
    let f = Fixture::new();
    let remote = f.db.parent().unwrap().join("roms/remote");
    let game = remote.join("far.gb");
    let Some(_mount) =
        crate::remote_fixture::mount(f.db.parent().unwrap(), &remote, &[("far.gb", b"abcd")])
    else {
        return;
    };
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    conn.execute("INSERT INTO archives(id,source_folder_id,relative_path,absolute_path_cached,file_name_cached,archive_kind,display_name,normalized_name,first_seen_at,last_seen_at,created_at,updated_at) VALUES(2,1,?1,?2,?1,'direct_game_image','Far','far','now','now','now','now')",rusqlite::params![b"remote/far.gb".as_slice(),game.as_os_str().as_bytes()]).unwrap();
    conn.execute("INSERT INTO platform_assignments(archive_id,platform,source,is_current,assigned_at) VALUES(2,'Game Boy','manual',1,'now')",[]).unwrap();
    let ctx = egui::Context::default();
    let mut c = Controller::default();
    c.select(f.selection.clone());
    for _first_check_then_recheck in 0..2 {
        c.start_preview(f.inventory.clone(), f.db.clone(), false);
        finish(&mut c);
        let text = screen(&ctx, &mut c, &f);
        assert!(text.contains("1 eligible games"), "{text}");
        assert!(
            text.contains("Skipped: 1 on network or archive-mounted storage (4 bytes)"),
            "{text}"
        );
        click(&ctx, &mut c, &f, "Confirm verification");
        finish(&mut c);
        let totals = c.totals.as_ref().unwrap();
        assert_eq!(
            (
                totals.verified,
                totals.no_match,
                totals.errors,
                totals.remote_skipped
            ),
            (1, 0, 0, 1)
        );
        let text = screen(&ctx, &mut c, &f);
        assert!(text.contains("Verification complete"), "{text}");
        assert!(text.contains("Not checked: 0 · Errors: 0"), "{text}");
        assert!(
            text.contains("Skipped: 1 on network or archive-mounted storage."),
            "{text}"
        );
        assert!(!crate::remote_fixture::was_read(&game));
        c.totals = None;
    }
    // Including it only previews again: count and size, nothing read.
    c.start_preview(f.inventory.clone(), f.db.clone(), false);
    finish(&mut c);
    click(&ctx, &mut c, &f, "Include them…");
    finish(&mut c);
    let text = screen(&ctx, &mut c, &f);
    assert!(
        text.contains("1 of these games (4 bytes) are on network or archive-mounted storage"),
        "{text}"
    );
    assert!(!crate::remote_fixture::was_read(&game));
    click(
        &ctx,
        &mut c,
        &f,
        "Confirm verification, reading 4 bytes from remote storage",
    );
    finish(&mut c);
    assert_eq!(c.totals.as_ref().unwrap().verified, 2);
}

/// One frame of the whole page in a low window, inside a scroller as in Blue.
fn page_frame(
    ctx: &egui::Context,
    page: &DatSourcesPageState,
    state: &mut DatSourcesPageUi,
    f: &Fixture,
    offset: Option<f32>,
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1024.0, 240.0),
            )),
            events,
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let mut scroll = egui::ScrollArea::vertical().auto_shrink([false, false]);
                if let Some(offset) = offset {
                    scroll = scroll.vertical_scroll_offset(offset);
                }
                scroll.show(ui, |ui| {
                    super::super::simple::show_with_inputs(
                        ui,
                        &page.view(),
                        state,
                        Some(f.db.clone()),
                        TrustedRoots::none(),
                    );
                });
            });
        },
    )
}

/// Where a text that starts with `start` stands, if all of it can be seen.
fn in_view(output: &egui::FullOutput, start: &str) -> Option<egui::Pos2> {
    output.shapes.iter().find_map(|s| match &s.shape {
        egui::Shape::Text(t) if t.galley.text().starts_with(start) => {
            let area = egui::Rect::from_min_size(t.pos, t.galley.size());
            s.clip_rect.contains_rect(area).then(|| area.center())
        }
        _ => None,
    })
}

/// Runs frames until the check has ended and the page has come to rest.
fn page_after_check(
    ctx: &egui::Context,
    page: &DatSourcesPageState,
    state: &mut DatSourcesPageUi,
    f: &Fixture,
) -> egui::FullOutput {
    let until = Instant::now() + std::time::Duration::from_secs(10);
    while state.simple.verification.busy() {
        page_frame(ctx, page, state, f, None, vec![]);
        assert!(Instant::now() < until, "worker timed out");
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    for _ in 0..90 {
        page_frame(ctx, page, state, f, None, vec![]);
    }
    page_frame(ctx, page, state, f, None, vec![])
}

/// Scrolls down until the button is in view and presses it there.
fn scroll_to_and_press(
    ctx: &egui::Context,
    page: &DatSourcesPageState,
    state: &mut DatSourcesPageUi,
    f: &Fixture,
    label: &str,
) {
    let pos = (1..60)
        .find_map(|step| {
            let offset = Some(step as f32 * 20.0);
            page_frame(ctx, page, state, f, offset, vec![]);
            let output = page_frame(ctx, page, state, f, None, vec![]);
            in_view(&output, label)
        })
        .expect("scrolling reaches the button");
    let press = |pressed| egui::Event::PointerButton {
        pos,
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    let down = vec![egui::Event::PointerMoved(pos), press(true)];
    page_frame(ctx, page, state, f, None, down);
    page_frame(ctx, page, state, f, None, vec![press(false)]);
}

/// After "Confirm verification" the page used to stand at its top again, with
/// the result out of sight below.
#[test]
fn the_page_shows_the_result_of_a_confirmed_check_and_then_stays_put() {
    let f = Fixture::new();
    let (page, mut state) = previewed_page(&f);
    let ctx = egui::Context::default();
    page_frame(&ctx, &page, &mut state, &f, None, vec![]);
    let top = page_frame(&ctx, &page, &mut state, &f, None, vec![]);
    assert!(
        in_view(&top, "Preview: ").is_none(),
        "the result's place must be below the first screen for this test"
    );
    scroll_to_and_press(&ctx, &page, &mut state, &f, "Confirm verification");
    assert!(state.simple.verification.busy(), "the check was confirmed");

    let output = page_after_check(&ctx, &page, &mut state, &f);
    assert_eq!(
        state.simple.verification.totals.as_ref().unwrap().verified,
        1
    );
    assert!(
        in_view(&output, "This check verified 1 game. No game is left over.").is_some(),
        "the result is in view"
    );

    // Once only: whoever scrolls up afterwards is not pulled back.
    page_frame(&ctx, &page, &mut state, &f, Some(0.0), vec![]);
    for _ in 0..30 {
        page_frame(&ctx, &page, &mut state, &f, None, vec![]);
    }
    let output = page_frame(&ctx, &page, &mut state, &f, None, vec![]);
    assert!(in_view(&output, "Check My Games").is_some());
}

#[test]
fn the_page_shows_a_finished_preview_with_its_confirm_button() {
    let f = Fixture::new();
    let (page, mut state) = previewed_page(&f);
    state.simple.verification.preview = None;
    let ctx = egui::Context::default();
    page_frame(&ctx, &page, &mut state, &f, None, vec![]);
    scroll_to_and_press(&ctx, &page, &mut state, &f, "Preview verification");
    assert!(state.simple.verification.busy(), "the preview was started");
    let output = page_after_check(&ctx, &page, &mut state, &f);
    assert!(in_view(&output, "Preview: Game Boy").is_some());
    assert!(in_view(&output, "Confirm verification").is_some());
}

#[test]
fn a_cancelled_or_failed_check_brings_its_reason_into_view() {
    let f = Fixture::new();
    for reason in [
        "Cancelled. No verification results saved.",
        "Catalogue bytes changed. Preview again; no results saved.",
    ] {
        let (page, mut state) = previewed_page(&f);
        let ctx = egui::Context::default();
        page_frame(&ctx, &page, &mut state, &f, None, vec![]);
        let (sender, receiver) = mpsc::channel();
        let check = &mut state.simple.verification;
        check.preview = None;
        check.receiver = Some(receiver);
        check.cancel = Some(Arc::new(AtomicBool::new(false)));
        page_frame(&ctx, &page, &mut state, &f, None, vec![]);
        sender.send(Message::Finished(Err(reason.into()))).unwrap();
        let output = page_after_check(&ctx, &page, &mut state, &f);
        assert!(in_view(&output, reason).is_some(), "{reason}");
    }
}

#[test]
fn the_result_sentence_says_what_is_left_and_never_calls_games_new() {
    let say = |verified, no_match, ambiguous, not_checked, remote_skipped| {
        result_sentence(&VerificationTotals {
            verified,
            no_match,
            ambiguous,
            not_checked,
            remote_skipped,
            ..Default::default()
        })
    };
    assert_eq!(
        say(3, 2, 0, 1, 0),
        "This check verified 3 games. 2 were not found in this catalogue, 1 could not be checked."
    );
    assert_eq!(
        say(1, 1, 2, 0, 0),
        "This check verified 1 game. 1 was not found in this catalogue, 2 have no clear match."
    );
    assert_eq!(
        say(3, 0, 0, 0, 0),
        "This check verified 3 games. No game is left over."
    );
    // Skipped games are left, and have their own line.
    assert_eq!(say(3, 0, 0, 2, 2), "This check verified 3 games.");
    assert_eq!(say(0, 0, 0, 0, 0), "This check verified no games.");
}
