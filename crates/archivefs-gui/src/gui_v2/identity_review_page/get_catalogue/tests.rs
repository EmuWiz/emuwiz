use super::*;
use crate::gui_v2::identity_review::review_for;
use crate::gui_v2::tests::{frame, review_app, text};
use std::sync::Arc;

fn page(platform: &str, data_missing: bool) -> (egui::Context, App) {
    let context = egui::Context::default();
    let mut app = review_app(&context, vec![(1, "Game", platform)]);
    if data_missing {
        Arc::make_mut(&mut app.library).identity_context.inventory = Some(Default::default());
    }
    app.router.current = crate::gui_v2::routes::Route::ReviewIdentity(1);
    (context, app)
}

fn shown(context: &egui::Context, app: &mut App) -> String {
    text(&frame(context, app, [1280.0, 1400.0])).join("\n")
}

/// Hands the ended check's answer to the page, which then reads the game's
/// saved record again; that is done at once, without a worker or a database.
fn take_answer(context: &egui::Context, app: &mut App) {
    app.poll_get_catalogue(context);
    app.review.knowledge_for = Some(1);
}

/// The one system whose list EmuWiz may download itself today.
const DOWNLOADED: &str = "Sharp X68000";

#[test]
fn a_missing_catalogue_offers_the_download_where_the_provider_allows_it() {
    let (context, mut app) = page(DOWNLOADED, true);
    let review = review_for(&app.library.games[0], &app.library.identity_context, None);
    assert!(matches!(
        review.state,
        ReviewState::NoData {
            reference_source_exists: true
        }
    ));
    let strings = shown(&context, &mut app);
    assert!(strings.contains(&get_label(DOWNLOADED)), "{strings}");
    assert!(strings.contains(&import_label(DOWNLOADED)), "{strings}");
}

#[test]
fn a_system_without_an_allowed_download_offers_the_import() {
    for platform in ["SNES"] {
        assert_eq!(downloadable(platform), None, "{platform}");
        let (context, mut app) = page(platform, true);
        let strings = shown(&context, &mut app);
        assert!(!strings.contains(&get_label(platform)), "{strings}");
        assert!(strings.contains(&import_label(platform)), "{strings}");
    }
}

/// Redump-folder lists of disc systems come through the libretro mirror (owner 2026-12-28);
/// the import stays beside the download.
#[test]
fn a_disc_system_downloads_through_the_libretro_mirror_and_still_offers_the_import() {
    for platform in ["PSX", "GameCube", "Xbox"] {
        assert_eq!(downloadable(platform), Some("Redump"), "{platform}");
        let (context, mut app) = page(platform, true);
        let strings = shown(&context, &mut app);
        assert!(strings.contains(&import_label(platform)), "{strings}");
    }
}

#[test]
fn a_game_never_compared_can_be_checked_from_the_same_page() {
    let (context, mut app) = page("SNES", false);
    let strings = shown(&context, &mut app);
    assert!(strings.contains(CHECK_NOW), "{strings}");
    assert!(!strings.contains(&get_label("SNES")), "{strings}");
}

#[test]
fn a_download_that_fails_says_why_and_leaves_the_button() {
    let (context, mut app) = page(DOWNLOADED, true);
    app.start_get_catalogue(1, || Err("offline".into()));
    let start = std::time::Instant::now();
    while app.review.get_catalogue.fetching.is_some() {
        assert!(start.elapsed().as_secs() < 30);
        app.poll_get_catalogue(&context);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let strings = shown(&context, &mut app);
    assert!(strings.contains("offline"), "{strings}");
    assert!(strings.contains(&get_label(DOWNLOADED)), "{strings}");
    assert!(app.game_dat_check.target.is_none(), "nothing was checked");
}

/// Every end of the check that saved nothing is said on the page.
#[test]
fn a_check_that_saved_no_answer_says_why() {
    use crate::gui_v2::game_dat_check::{Finished, State as Check};
    let ended = |finding| {
        Stage::Finished(Box::new(Finished {
            finding,
            totals: Default::default(),
            weak_storage: None,
            skipped: Vec::new(),
            other_version: None,
            still_confirmed: false,
        }))
    };
    for (stage, said) in [
        (
            ended(Finding::NotChecked("Format not represented".into())),
            "Format not represented",
        ),
        (
            ended(Finding::NotChecked("Any reason".into())),
            "Any reason",
        ),
        (ended(Finding::NoMatch), "is not in the catalogue"),
        (ended(Finding::Ambiguous), "more than once"),
        (Stage::Failed("It broke".into()), "It broke"),
        (Stage::Choose, "No catalogue that is ready"),
    ] {
        let (context, mut app) = page("SNES", false);
        let target = Target::of(&app.library.games[0]);
        app.game_dat_check = Check::ended_by_itself(target, stage);
        take_answer(&context, &mut app);
        let strings = shown(&context, &mut app);
        assert!(strings.contains(said), "{said}: {strings}");
        assert!(strings.contains(CHECK_NOW), "{strings}");
    }
}

/// A catalogue in the person's list: its file name, the system its header
/// names, the system saved for it, and whether it is switched on.
type Listed = (&'static str, &'static str, Option<&'static str>, bool);

/// Presses "Check this game now" with these catalogues installed, and returns
/// the page's text once that check has ended.
fn checked_with(platform: &str, lists: &[Listed]) -> String {
    let (context, mut app) = page(platform, false);
    let before = shown(&context, &mut app);
    assert!(before.contains(CHECK_NOW), "{before}");
    check(&context, &mut app, lists);
    shown(&context, &mut app)
}

/// A catalogue whose file is deleted after EmuWiz read it.
const DELETED: &str = "deleted.dat";

fn check(context: &egui::Context, app: &mut App, lists: &[Listed]) {
    use crate::dat_catalogue_picker::CatalogueInventorySnapshot;
    use crate::gui_v2::game_dat_check::Inputs;
    use archivefs_core::dat::sources::{
        DatSourceEntry, DatSourceKind, DatSourceRegistry, validation::validate_dat_source,
    };
    let folder = tempfile::tempdir().unwrap();
    let mut registry = DatSourceRegistry::new();
    for (file, header, system, enabled) in lists {
        let path = folder.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let tosec = if header.contains(" - Games - [") {
            "<category>TOSEC</category><homepage>TOSEC</homepage>"
        } else {
            ""
        };
        std::fs::write(
            &path,
            format!(
                "<?xml version=\"1.0\"?><datafile><header><name>{header}</name>\
                 <description>{header}</description>{tosec}\
                 <version>1</version></header>\
                 <game name=\"Other\"><description>Other</description>\
                 <rom name=\"Other.bin\" size=\"1\" crc=\"00000000\" sha1=\"{}\"/>\
                 </game></datafile>",
                "0".repeat(40)
            ),
        )
        .unwrap();
        let mut entry = DatSourceEntry::new(
            registry.suggest_id(&path),
            path.file_name().unwrap().to_string_lossy().into_owned(),
            path,
            DatSourceKind::File,
        );
        entry.platform = system.map(str::to_string);
        entry.health = validate_dat_source(&entry, Default::default())
            .0
            .to_health(&entry.path, entry.kind);
        entry.enabled = *enabled;
        let written = entry.path.clone();
        registry.add(entry).unwrap();
        if *file == DELETED {
            std::fs::remove_file(written).unwrap();
        }
    }
    let inputs = Inputs {
        database: folder.path().join("library.sqlite3"),
        inventory: CatalogueInventorySnapshot {
            local_registry: registry,
            managed_sources: Default::default(),
            managed_root: folder.path().join("managed"),
        },
        trusted: archivefs_core::safe_read::TrustedRoots::none(),
    };
    let target = Target::of(&app.library.games[0]);
    assert!(
        app.game_dat_check
            .check_by_itself(target, move || Ok(inputs))
    );
    let start = std::time::Instant::now();
    while app.game_dat_check.busy() {
        assert!(start.elapsed().as_secs() < 30);
        app.game_dat_check.poll();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    take_answer(context, app);
}

const GAME_BOY: Listed = ("my-list.dat", "My list", Some("Game Boy"), true);
const C64: Listed = (
    "c64.dat",
    "Commodore C64 - Games - [TAP]",
    Some("Commodore 64"),
    true,
);
const NO_SYSTEM: Listed = ("unknown.dat", "Some list", None, true);

/// Lists of other systems, or of none, never leave the page without a way to
/// get this system's own.
#[test]
fn a_check_that_finds_no_catalogue_for_the_system_offers_to_get_one() {
    for (platform, offer) in [
        (DOWNLOADED, get_label(DOWNLOADED)),
        ("SNES", import_label("SNES")),
    ] {
        for lists in [
            &[GAME_BOY][..],
            &[C64],
            &[NO_SYSTEM],
            &[GAME_BOY, C64, NO_SYSTEM],
        ] {
            let strings = checked_with(platform, lists);
            assert!(strings.contains(NOT_COVERED), "{lists:?}: {strings}");
            assert!(strings.contains(&offer), "{lists:?}: {strings}");
            assert!(strings.contains(CHECK_NOW), "{lists:?}: {strings}");
        }
    }
}

/// The header of the list EmuWiz downloads.
const X68000_GAMES: &str = "Sharp - X68000";

/// Where EmuWiz keeps a list it downloaded.
const OWN: &str = "managed/custom/libretro-x68000/objects/own.dat";

/// The list EmuWiz downloaded is installed but not used: getting it again would
/// change nothing, so the page says why and opens the list instead.
#[test]
fn a_check_whose_only_catalogue_is_not_used_says_why() {
    for (system, enabled, why) in [
        (Some(DOWNLOADED), false, "is switched off"),
        (None, false, "is switched off"),
        (Some("Commodore 64"), true, "it is set to Commodore 64"),
        (Some("Commodore 64"), false, "it is set to Commodore 64"),
    ] {
        let own = (OWN, X68000_GAMES, system, enabled);
        let strings = checked_with(DOWNLOADED, &[C64, own]);
        assert!(strings.contains("“own.dat” covers this"), "{strings}");
        assert!(strings.contains(why), "{system:?} {enabled}: {strings}");
        assert!(strings.contains(OPEN_CATALOGUES), "{strings}");
        assert!(strings.contains(CHECK_NOW), "{strings}");
        assert!(!strings.contains(&get_label(DOWNLOADED)), "{strings}");
    }
}

/// A switched-off list from the person's own TOSEC pack, for another disk
/// format than the game: that one is named, and the download stays possible.
#[test]
fn a_switched_off_list_of_the_persons_own_leaves_the_download_beside_it() {
    let hdm = "Sharp X68000 - Games - [HDM]";
    for system in [Some(DOWNLOADED), None] {
        let pack = ("hdm.dat", hdm, system, false);
        let strings = checked_with(DOWNLOADED, &[C64, pack]);
        assert!(strings.contains("“hdm.dat” covers this"), "{strings}");
        assert!(strings.contains(OPEN_CATALOGUES), "{strings}");
        assert!(strings.contains(&get_label(DOWNLOADED)), "{strings}");
        // With EmuWiz's own list there as well, that one is named instead.
        let own = (OWN, X68000_GAMES, None, false);
        let strings = checked_with(DOWNLOADED, &[pack, own]);
        assert!(strings.contains("“own.dat” covers this"), "{strings}");
        assert!(!strings.contains(&get_label(DOWNLOADED)), "{strings}");
    }
}

/// Switching these on would not help, so they don't stand in the way.
#[test]
fn a_list_that_holds_no_games_or_is_gone_does_not_hide_the_download() {
    let applications = "Sharp X68000 - Applications - [DIM]";
    for list in [
        ("own.dat", applications, None, false),
        ("own.dat", applications, Some(DOWNLOADED), false),
        (DELETED, X68000_GAMES, None, false),
        (DELETED, X68000_GAMES, Some(DOWNLOADED), false),
    ] {
        let strings = checked_with(DOWNLOADED, &[C64, list]);
        assert!(strings.contains(NOT_COVERED), "{list:?}: {strings}");
        assert!(
            strings.contains(&get_label(DOWNLOADED)),
            "{list:?}: {strings}"
        );
    }
}

/// "Get" found the list in the catalogue list already and the check still
/// cannot use it: the page does not offer the same step again.
#[test]
fn getting_a_list_that_is_already_there_does_not_go_round_in_a_circle() {
    let (context, mut app) = page(DOWNLOADED, false);
    app.review.get_catalogue.in_list_before = Some(1);
    check(&context, &mut app, &[C64]);
    let strings = shown(&context, &mut app);
    assert!(strings.contains(CANNOT_BE_USED), "{strings}");
    assert!(strings.contains(OPEN_CATALOGUES), "{strings}");
    assert!(!strings.contains(&get_label(DOWNLOADED)), "{strings}");
}

#[test]
fn a_downloaded_file_that_is_gone_is_said_with_the_import_beside_it() {
    let (context, mut app) = page(DOWNLOADED, true);
    let report = archivefs_core::dat::auto_catalogues::RunReport {
        gone: vec!["Sharp - X68000".into()],
        ..Default::default()
    };
    app.start_get_catalogue(1, move || Ok(report));
    let start = std::time::Instant::now();
    while app.review.get_catalogue.fetching.is_some() {
        assert!(start.elapsed().as_secs() < 30);
        app.poll_get_catalogue(&context);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    let strings = shown(&context, &mut app);
    assert!(strings.contains("no longer on this computer"), "{strings}");
    assert!(strings.contains(&import_label(DOWNLOADED)), "{strings}");
    assert!(!strings.contains(&get_label(DOWNLOADED)), "{strings}");
}

/// The answer was about the system the game had then.
#[test]
fn moving_the_game_to_another_system_clears_what_was_said() {
    let (context, mut app) = page(DOWNLOADED, false);
    check(&context, &mut app, &[C64]);
    assert!(shown(&context, &mut app).contains(NOT_COVERED));
    Arc::make_mut(&mut app.library).games[0].platform = "SNES".into();
    let strings = shown(&context, &mut app);
    assert!(!strings.contains(NOT_COVERED), "{strings}");
    assert!(strings.contains(CHECK_NOW), "{strings}");
    assert!(!strings.contains(&import_label("SNES")), "{strings}");
}

/// The catalogue arrives while another game is being checked.
#[test]
fn a_check_that_has_to_wait_for_another_says_so() {
    let (context, mut app) = page("SNES", false);
    app.game_dat_check.stage = Stage::Running("Reading".into());
    app.catalogue_entered(1, Ok(InList::New));
    let strings = shown(&context, &mut app);
    assert!(strings.contains(OTHER_CHECK_RUNS), "{strings}");
}
