//! Loose PlayStation CUE/BIN discs through the user's own steps, on synthetic
//! files and a private database: scan, add the DAT, Save, Validate, Audit,
//! reload, Game Details, Preview. Then one track changes.
use super::*;
use crate::multidisc_launch_view::tests::duckstation_candidate;
use crate::multidisc_launch_view::{MultiDiscLaunchContext, guidance, sets_from};
use archivefs_core::launch::MultiDiscLaunch;

const SECTOR: usize = 2352;

/// (entry, track-1 fill, sheet SHA-1, [track SHA-1s]) - SHA-1s precomputed
/// for the exact bytes `write_disc` produces.
const DISCS: [(&str, u8, &str, [&str; 2]); 2] = [
    (
        "Orbit Quest (USA) (Disc 1)",
        1,
        "c9f9bbfe0481613b94595770ac37156afdfcaba5",
        [
            "84250d15d6ba6ffd3fb3b50334633a97e4d3e9ba",
            "9120008bc9bd4f2fd95e6b660c25da0354165380",
        ],
    ),
    (
        "Orbit Quest (USA) (Disc 2)",
        2,
        "438ceaa428a131269dc094a4a88620b1233c1bc5",
        [
            "a8a7bc23a62c76c6e6f057cd42840e11bc9688a8",
            "c3627ed06f45e86bfdd55c8fa4022d3f244746e3",
        ],
    ),
];

fn sheet(entry: &str) -> String {
    format!(
        "FILE \"{entry} (Track 1).bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\nFILE \"{entry} (Track 2).bin\" BINARY\n  TRACK 02 AUDIO\n    INDEX 00 00:00:00\n    INDEX 01 00:00:10\n"
    )
}

fn tracks(entry: &str, fill: u8) -> [(String, Vec<u8>); 2] {
    [
        (format!("{entry} (Track 1).bin"), vec![fill; SECTOR * 20]),
        (
            format!("{entry} (Track 2).bin"),
            vec![fill.wrapping_add(100); SECTOR * 30],
        ),
    ]
}

fn dat() -> String {
    let games: String = DISCS
        .iter()
        .map(|(entry, fill, cue_sha1, track_sha1)| {
            let mut roms = format!(
                r#"<rom name="{entry}.cue" size="{}" sha1="{cue_sha1}"/>"#,
                sheet(entry).len()
            );
            for ((name, bytes), sha1) in tracks(entry, *fill).iter().zip(track_sha1) {
                roms.push_str(&format!(
                    r#"<rom name="{name}" size="{}" sha1="{sha1}"/>"#,
                    bytes.len()
                ));
            }
            format!(r#"<game name="{entry}">{roms}</game>"#)
        })
        .collect();
    format!(
        r#"<?xml version="1.0"?><datafile><header><name>Sony - PlayStation</name><version>2026-10-01</version><author>redump.org</author></header>{games}</datafile>"#
    )
}

/// Two catalogue-verified CUE/BIN discs after the user's own steps.
fn audited() -> (Fixture, PathBuf, PathBuf) {
    audited_from(false)
}

fn audited_from(managed: bool) -> (Fixture, PathBuf, PathBuf) {
    let fixture = Fixture::new();
    let games = fixture.dir("games/psx");
    // Local sheet names deliberately disagree with the catalogue's order.
    for ((entry, fill, ..), local) in DISCS.iter().zip(["second", "first"]) {
        std::fs::write(games.join(format!("{local}.cue")), sheet(entry)).unwrap();
        for (name, bytes) in tracks(entry, *fill) {
            std::fs::write(games.join(name), bytes).unwrap();
        }
    }
    let database_path = fixture.root.join("catalogue.sqlite3");
    let mut database = archivefs_core::Database::open_or_create(&database_path).unwrap();
    archivefs_core::scan_and_persist(
        &mut database,
        &archivefs_core::Config {
            configured_source_roots: Some(vec![fixture.root.join("games")]),
            source_folders: vec![fixture.root.join("games")],
            mount_root: fixture.root.join("mount"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        },
        "test",
    )
    .unwrap();
    // One entry per disc; no track is an entry.
    let mut rows: Vec<_> = database
        .load_archives()
        .unwrap()
        .into_iter()
        .map(|a| a.relative_path)
        .collect();
    rows.sort();
    assert_eq!(
        rows,
        [
            PathBuf::from("psx/first.cue"),
            PathBuf::from("psx/second.cue")
        ]
    );
    drop(database);

    let dat_path = fixture.write("redump.dat", &dat());
    let mut page = fixture.page_with_library(vec![fixture.root.join("games")]);
    page.database_path = Some(database_path.clone());
    if managed {
        let (id, sha) = install_managed(&fixture, &dat());
        page.managed_sources = load_managed_dat_sources_from(&page.managed_config_path).unwrap();
        page.apply(DatSourcesPageAction::VerifyCatalogue {
            reference: CatalogueRef::managed_current(id, sha),
            scan_root: fixture.root.join("games"),
        });
        run_to_completion(&mut page);
        assert!(page.audit_error.is_none(), "{:?}", page.audit_error);
    } else {
        page.apply(DatSourcesPageAction::AddFile { path: dat_path });
        page.apply(DatSourcesPageAction::Save);
        page.apply(DatSourcesPageAction::Validate {
            id: "redump".into(),
        });
        run_to_completion(&mut page);
        page.apply(DatSourcesPageAction::Audit {
            id: "redump".into(),
            scan_root: fixture.root.join("games"),
        });
        run_to_completion(&mut page);
    }

    (fixture, games, database_path)
}

fn load(fixture: &Fixture, database_path: &Path) -> crate::database_load::CachedLibrarySnapshot {
    let reopened = archivefs_core::Database::open_read_only(database_path).unwrap();
    crate::database_load::load_snapshot_with_catalogues(
        &reopened,
        database_path,
        &fixture.config_path,
        &catalogues(fixture),
    )
    .unwrap_or_else(|_| panic!("library snapshot"))
}

#[test]
fn verified_cue_bin_discs_reach_game_details_and_preview_and_a_changed_track_stops_them() {
    for managed in [false, true] {
        launch_and_changed_track(managed);
    }
}

fn launch_and_changed_track(managed: bool) {
    let (fixture, games, database_path) = audited_from(managed);
    let snapshot = || load(&fixture, &database_path);
    let first = games.join("first.cue");
    let second = games.join("second.cue");
    let loaded = snapshot();
    let sets = sets_from(&loaded.media_topology, &loaded.archives);
    let context = MultiDiscLaunchContext::for_content(&sets, &first, &loaded.archives)
        .expect("Game Details finds the verified set")
        .with_disc_members(&loaded.disc_members);
    let decision = context.decide(&duckstation_candidate(&first), None, false);
    let shown = guidance(context.sets.first().unwrap(), &first, Some(&decision));
    assert!(shown.order_verified, "{shown:?}");
    assert_eq!(shown.headline, "2-disc game · order verified");
    let order: Vec<_> = shown
        .discs
        .iter()
        .map(|d| d.path.clone().unwrap())
        .collect();
    assert_eq!(order, [second.clone(), first.clone()]);
    let MultiDiscLaunch::Playlist(playlist) = &decision else {
        panic!("{decision:?}")
    };
    assert_eq!(playlist.discs, [second.clone(), first.clone()]);

    // One track of disc 1 changes, same size: the saved order is no longer
    // used, and Preview no longer plans a playlist.
    let track = games.join("Orbit Quest (USA) (Disc 1) (Track 2).bin");
    let mut bytes = std::fs::read(&track).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(&track, bytes).unwrap();

    // Before any reload, with the snapshot that still says "verified":
    // Launch refuses the playlist Preview planned, and a fresh Preview no
    // longer plans one.
    let (handoff_sets, planned) = context.handoff(&decision).unwrap();
    let mut arguments = vec![
        std::ffi::OsString::from("-batch"),
        std::ffi::OsString::from("--"),
        first.clone().into_os_string(),
    ];
    let error = archivefs_core::launch::multidisc_launch::hand_over_playlist(
        &mut arguments,
        &first,
        &handoff_sets,
        &planned,
    )
    .unwrap_err();
    assert!(error.contains("changed"), "{error}");
    assert!(!planned.playlist_path.exists());
    match context.decide(&duckstation_candidate(&first), None, false) {
        MultiDiscLaunch::SingleDisc { reason } => {
            assert!(
                reason.contains("changed since the disc was verified"),
                "{reason}"
            )
        }
        other => panic!("{other:?}"),
    }
    let loaded = snapshot();
    assert!(
        loaded.media_topology.is_empty(),
        "{:?}",
        loaded.media_topology
    );
    let sets = sets_from(&loaded.media_topology, &loaded.archives);
    let still_playlist = MultiDiscLaunchContext::for_content(&sets, &first, &loaded.archives)
        .map(|context| context.decide(&duckstation_candidate(&first), None, false))
        .is_some_and(|decision| matches!(decision, MultiDiscLaunch::Playlist(_)));
    assert!(!still_playlist);
}

/// Blue's own Multi-disc games page and Game details show the saved,
/// catalogue-verified set after Blue's own library load. The local sheets are
/// called `first` and `second`: nothing in their names groups or orders them,
/// so only the saved set can. A changed track stops it being shown.
#[test]
fn blue_shows_the_saved_verified_set_on_the_multi_disc_page_and_in_game_details() {
    let (fixture, games, database_path) = audited();
    let first = games.join("first.cue");
    let second = games.join("second.cue");
    let shown = || crate::gui_v2::shown_after_library_load(&database_path, &catalogues(&fixture));
    let page = shown();
    // What Blue showed before it read saved sets: nothing for these files.
    assert_eq!(page.from_names_alone, 0);
    let (sets, details) = (page.sets, page.details);
    assert_eq!(sets.len(), 1, "{sets:?}");
    let (title, state, filename_only, paths) = &sets[0];
    assert_eq!(title, "Orbit Quest (USA)");
    assert_eq!(*state, "Complete set");
    assert!(!filename_only);
    assert_eq!(
        paths,
        &[second.display().to_string(), first.display().to_string()]
    );
    assert_eq!(details.len(), 2);
    for (path, discs) in &details {
        assert_eq!(
            discs.as_deref(),
            Some("2-disc game · order verified"),
            "{}",
            path.display()
        );
    }

    let track = games.join("Orbit Quest (USA) (Disc 1) (Track 2).bin");
    let mut bytes = std::fs::read(&track).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(&track, bytes).unwrap();
    let page = shown();
    let (sets, details) = (page.sets, page.details);
    assert!(sets.is_empty(), "{sets:?}");
    assert!(
        details.iter().all(|(_, discs)| discs.is_none()),
        "{details:?}"
    );
}

/// The same two discs, scanned but with no catalogue: nothing verifies them
/// and nothing in the names `first` and `second` groups them.
fn scanned_only() -> (Fixture, PathBuf, PathBuf) {
    let fixture = Fixture::new();
    let games = fixture.dir("games/psx");
    for ((entry, fill, ..), local) in DISCS.iter().zip(["second", "first"]) {
        std::fs::write(games.join(format!("{local}.cue")), sheet(entry)).unwrap();
        for (name, bytes) in tracks(entry, *fill) {
            std::fs::write(games.join(name), bytes).unwrap();
        }
    }
    // A third disc image of the same system that belongs to no set.
    std::fs::write(games.join("other.chd"), vec![7u8; 4096]).unwrap();
    let database_path = fixture.root.join("catalogue.sqlite3");
    let mut database = archivefs_core::Database::open_or_create(&database_path).unwrap();
    archivefs_core::scan_and_persist(
        &mut database,
        &archivefs_core::Config {
            configured_source_roots: Some(vec![fixture.root.join("games")]),
            source_folders: vec![fixture.root.join("games")],
            mount_root: fixture.root.join("mount"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        },
        "test",
    )
    .unwrap();
    drop(database);
    (fixture, games, database_path)
}

fn confirmations(database_path: &Path) -> Vec<Vec<PathBuf>> {
    use archivefs_core::media_set::player_confirmed::PlayerConfirmedStore;
    PlayerConfirmedStore::beside_database(database_path)
        .load()
        .unwrap()
        .iter()
        .map(|order| order.disc_paths())
        .collect()
}

/// A game EmuWiz does not recognise as a set at all: the player picks its
/// discs and orders them. It is then "Confirmed by you" on the Multi-disc
/// page and in Game details, Play gets the playlist in the player's order,
/// all of it again after a restart (every load here reads from disk only),
/// a changed file withdraws it, and Remove confirmation undoes it.
#[test]
fn discs_grouped_by_hand_are_confirmed_by_you_get_a_playlist_and_can_be_removed() {
    let (fixture, games, database_path) = scanned_only();
    let catalogues = catalogues(&fixture);
    let first = games.join("first.cue");
    let second = games.join("second.cue");
    let shown = || crate::gui_v2::shown_after_library_load(&database_path, &catalogues);
    let playlist = |start: &Path| {
        let loaded = load(&fixture, &database_path);
        let sets = sets_from(&loaded.media_topology, &loaded.archives);
        let context = MultiDiscLaunchContext::for_content(&sets, start, &loaded.archives)?
            .with_disc_members(&loaded.disc_members);
        let decision = context.decide(&duckstation_candidate(start), None, false);
        let shown = guidance(context.sets.first()?, start, Some(&decision));
        Some((decision, shown))
    };

    // Before: no set anywhere, so no playlist.
    let before = shown();
    assert!(before.sets.is_empty(), "{:?}", before.sets);
    assert_eq!(before.confirmed_orders_problem, None);
    assert!(playlist(&first).is_none());
    // The picker offers every disc image of the system, none of them taken.
    let rows = crate::gui_v2::picker_rows(&database_path, &catalogues, &first);
    let mut offered: Vec<_> = rows.iter().map(|(path, _)| path.clone()).collect();
    offered.sort();
    assert_eq!(
        offered,
        [first.clone(), games.join("other.chd"), second.clone()]
    );
    assert!(rows.iter().all(|(_, taken)| taken.is_none()), "{rows:?}");

    // The player says: `second` is disc 1, `first` is disc 2.
    let order = [second.clone(), first.clone()];
    let said =
        crate::gui_v2::confirm_as_the_page_does(&database_path, &catalogues, &order).unwrap();
    assert!(said.contains("confirmed by you"), "{said}");
    assert!(said.contains("No file was changed"), "{said}");
    assert_eq!(confirmations(&database_path), [order.to_vec()]);

    let after = shown();
    assert_eq!(after.sets.len(), 1, "{:?}", after.sets);
    let (_, state, filename_only, paths) = &after.sets[0];
    assert_eq!(*state, "Confirmed by you");
    assert!(!filename_only);
    assert_eq!(
        paths,
        &[second.display().to_string(), first.display().to_string()]
    );
    for (path, discs) in &after.details {
        let expected = (path != &games.join("other.chd"))
            .then(|| "2-disc game · order confirmed by you".to_string());
        assert_eq!(discs, &expected, "{}", path.display());
    }
    // Its discs are now shown as taken in the picker.
    let rows = crate::gui_v2::picker_rows(&database_path, &catalogues, &first);
    for (path, taken) in &rows {
        assert_eq!(
            taken.is_some(),
            path != &games.join("other.chd"),
            "{}",
            path.display()
        );
    }
    let again = crate::gui_v2::confirm_as_the_page_does(
        &database_path,
        &catalogues,
        &[first.clone(), games.join("other.chd")],
    )
    .unwrap_err();
    assert!(again.contains("confirmed by you"), "{again}");
    assert_eq!(confirmations(&database_path), [order.to_vec()]);

    // Play, from either disc: the playlist in the player's order, never
    // called verified.
    for start in [&first, &second] {
        let (decision, shown) = playlist(start).expect("a set for Play");
        let MultiDiscLaunch::Playlist(playlist) = &decision else {
            panic!("{decision:?}")
        };
        assert_eq!(playlist.discs, order);
        assert!(playlist.player_confirmed);
        assert!(shown.order_confirmed && !shown.order_verified, "{shown:?}");
        assert_eq!(shown.headline, "2-disc game · order confirmed by you");
        let note = shown.launch.unwrap();
        assert!(note.contains("the order you confirmed"), "{note}");
        assert!(!note.contains("in verified order"), "{note}");
    }

    // One track changes: the confirmation no longer counts anywhere.
    let track = games.join("Orbit Quest (USA) (Disc 1) (Track 2).bin");
    let original = std::fs::read(&track).unwrap();
    let mut bytes = original.clone();
    bytes.push(0);
    std::fs::write(&track, bytes).unwrap();
    assert!(shown().sets.is_empty());
    let no_playlist = playlist(&first)
        .is_none_or(|(decision, _)| !matches!(decision, MultiDiscLaunch::Playlist(_)));
    assert!(no_playlist);
    // It is kept, not deleted: the player confirms again or removes it.
    assert_eq!(confirmations(&database_path), [order.to_vec()]);

    // A disc whose track no longer fits its sheet cannot be confirmed.
    let refused =
        crate::gui_v2::confirm_as_the_page_does(&database_path, &catalogues, &order).unwrap_err();
    assert!(refused.contains("incomplete or unsafe"), "{refused}");
    assert_eq!(confirmations(&database_path), [order.to_vec()]);
    // The track is put back with its right content.
    std::fs::write(&track, &original).unwrap();
    // Confirm again with the file as it is now, then Remove confirmation.
    crate::gui_v2::confirm_as_the_page_does(&database_path, &catalogues, &order).unwrap();
    assert_eq!(shown().sets.len(), 1);
    let said = crate::gui_v2::remove_as_the_page_does(&database_path, &order).unwrap();
    assert!(said.contains("removed"), "{said}");
    assert!(confirmations(&database_path).is_empty());
    assert!(shown().sets.is_empty());
    assert!(playlist(&first).is_none());
}

/// After a restart Blue has loaded only its own library: no scan, no
/// confirmation and so no library snapshot on the launch side. Play must
/// still be given the whole game, from whichever disc's page it is pressed
/// (the card, Game Details, or the page "Go to Disc 2" opens), so EmuWiz
/// never starts one disc alone and RetroArch never gets a second save name.
#[test]
fn after_a_restart_play_still_gets_the_playlist_of_a_verified_and_of_a_confirmed_set() {
    // Catalogue-verified CUE/BIN set, local and managed catalogue.
    for managed in [false, true] {
        let (fixture, games, database_path) = audited_from(managed);
        let catalogues = catalogues(&fixture);
        let first = games.join("first.cue");
        let second = games.join("second.cue");
        let mut playlist_paths = Vec::new();
        for start in [&first, &second] {
            let context =
                crate::gui_v2::launch_context_after_blue_start(&database_path, &catalogues, start)
                    .expect("the verified set is known without a library snapshot");
            let decision = context.decide(&duckstation_candidate(start), None, false);
            let MultiDiscLaunch::Playlist(playlist) = &decision else {
                panic!("{decision:?}")
            };
            assert_eq!(playlist.discs, [second.clone(), first.clone()]);
            assert!(!playlist.player_confirmed);
            playlist_paths.push(playlist.playlist_path.clone());
            // The verified files of each CUE disc came along: Launch rechecks them.
            assert!(!playlist.audited_members.is_empty());
            // The same answer a loaded snapshot gives.
            let loaded = load(&fixture, &database_path);
            let sets = sets_from(&loaded.media_topology, &loaded.archives);
            let with_snapshot = MultiDiscLaunchContext::for_content(&sets, start, &loaded.archives)
                .unwrap()
                .with_disc_members(&loaded.disc_members)
                .decide(&duckstation_candidate(start), None, false);
            assert_eq!(decision, with_snapshot);
        }
        // One playlist, so one save name, whichever disc Play is pressed on.
        assert_eq!(playlist_paths[0], playlist_paths[1]);
    }

    // Discs grouped by hand, confirmed in an earlier session.
    let (fixture, games, database_path) = scanned_only();
    let catalogues = catalogues(&fixture);
    let first = games.join("first.cue");
    let second = games.join("second.cue");
    let other = games.join("other.chd");
    assert!(
        crate::gui_v2::launch_context_after_blue_start(&database_path, &catalogues, &first)
            .is_none()
    );
    let order = [second.clone(), first.clone()];
    crate::gui_v2::confirm_as_the_page_does(&database_path, &catalogues, &order).unwrap();
    let mut playlist_paths = Vec::new();
    for start in [&first, &second] {
        let context =
            crate::gui_v2::launch_context_after_blue_start(&database_path, &catalogues, start)
                .expect("the confirmed set is known without a library snapshot");
        let decision = context.decide(&duckstation_candidate(start), None, false);
        let MultiDiscLaunch::Playlist(playlist) = &decision else {
            panic!("{decision:?}")
        };
        assert_eq!(playlist.discs, order);
        assert!(playlist.player_confirmed);
        playlist_paths.push(playlist.playlist_path.clone());
    }
    assert_eq!(playlist_paths[0], playlist_paths[1]);
    // A game outside every set stays a plain single-file launch.
    assert!(
        crate::gui_v2::launch_context_after_blue_start(&database_path, &catalogues, &other)
            .is_none()
    );
    // Removing the confirmation is seen by the next library load.
    crate::gui_v2::remove_as_the_page_does(&database_path, &order).unwrap();
    assert!(
        crate::gui_v2::launch_context_after_blue_start(&database_path, &catalogues, &first)
            .is_none()
    );
}

/// A reload shows the previous snapshot under the new generation until it
/// finishes. The sets worked out from it must not be kept for the snapshot
/// that replaces it, or a confirmation just made stays unknown to Play.
#[test]
fn the_sets_of_a_replaced_snapshot_are_not_kept_for_the_new_one_of_the_same_generation() {
    use archivefs_core::media_set::player_confirmed::is_player_confirmed_set;
    let (fixture, games, database_path) = scanned_only();
    let catalogues = catalogues(&fixture);
    let before = load(&fixture, &database_path);
    let old = crate::multidisc_launch_view::library_sets(&before, 7);
    assert!(!old.iter().any(is_player_confirmed_set));
    crate::gui_v2::confirm_as_the_page_does(
        &database_path,
        &catalogues,
        &[games.join("second.cue"), games.join("first.cue")],
    )
    .unwrap();
    let after = load(&fixture, &database_path);
    let new = crate::multidisc_launch_view::library_sets(&after, 7);
    assert!(new.iter().any(is_player_confirmed_set), "{new:?}");
    // The same snapshot is still answered from the cache.
    let again = crate::multidisc_launch_view::library_sets(&after, 7);
    assert!(std::sync::Arc::ptr_eq(&new, &again));
}

/// A catalogue-verified set always wins: a confirmation for the same files
/// is refused by the page, and one that already exists is kept but unused.
#[test]
fn a_verified_set_wins_over_a_confirmation_which_is_kept_unused() {
    let (fixture, games, database_path) = audited();
    let catalogues = catalogues(&fixture);
    let first = games.join("first.cue");
    let second = games.join("second.cue");
    // The page offers no Add for a verified disc.
    let refused = crate::gui_v2::confirm_as_the_page_does(
        &database_path,
        &catalogues,
        &[first.clone(), second.clone()],
    )
    .unwrap_err();
    assert!(refused.contains("catalogue-verified"), "{refused}");
    assert!(confirmations(&database_path).is_empty());

    // A confirmation made before the catalogue verified the discs, in the
    // opposite order to the catalogue's.
    use archivefs_core::media_set::player_confirmed::{PlayerConfirmedOrder, PlayerConfirmedStore};
    let mine = [first.clone(), second.clone()];
    PlayerConfirmedStore::beside_database(&database_path)
        .confirm(PlayerConfirmedOrder::capture(&mine).unwrap())
        .unwrap();
    let page = crate::gui_v2::shown_after_library_load(&database_path, &catalogues);
    assert_eq!(page.sets.len(), 1, "{:?}", page.sets);
    assert_eq!(page.sets[0].1, "Complete set");
    assert_eq!(
        page.sets[0].3,
        [second.display().to_string(), first.display().to_string()],
        "the catalogue's order"
    );
    let loaded = load(&fixture, &database_path);
    assert_eq!(loaded.media_topology.len(), 1);
    assert!(loaded.media_topology[0].identity.verified);
    assert_eq!(confirmations(&database_path), [mine.to_vec()]);
}

/// A confirmations file EmuWiz cannot read: said plainly, nothing shown as
/// confirmed, Confirm refused, and the file left exactly as it is.
#[test]
fn an_unreadable_confirmations_file_is_reported_and_left_alone() {
    let (fixture, games, database_path) = scanned_only();
    let catalogues = catalogues(&fixture);
    let order = [games.join("second.cue"), games.join("first.cue")];
    crate::gui_v2::confirm_as_the_page_does(&database_path, &catalogues, &order).unwrap();
    let store = archivefs_core::media_set::player_confirmed::PlayerConfirmedStore::beside_database(
        &database_path,
    );
    std::fs::write(store.path(), "not what EmuWiz wrote").unwrap();

    let page = crate::gui_v2::shown_after_library_load(&database_path, &catalogues);
    assert!(page.sets.is_empty(), "{:?}", page.sets);
    let problem = page.confirmed_orders_problem.expect("the reason is shown");
    assert!(problem.contains("unavailable"), "{problem}");
    assert!(problem.contains("has not changed that file"), "{problem}");
    let refused =
        crate::gui_v2::confirm_as_the_page_does(&database_path, &catalogues, &order).unwrap_err();
    assert_eq!(refused, problem);
    assert!(crate::gui_v2::remove_as_the_page_does(&database_path, &order).is_err());
    assert_eq!(
        std::fs::read_to_string(store.path()).unwrap(),
        "not what EmuWiz wrote"
    );
    // The library itself still loads, and Play is the ordinary single disc.
    let loaded = load(&fixture, &database_path);
    assert_eq!(loaded.archives.len(), 3);
    assert!(loaded.media_topology.is_empty());
}

/// What a remount looks like to EmuWiz: the same bytes and modification time
/// under a new inode.
fn simulate_remount(path: &Path) {
    let modified = std::fs::metadata(path).unwrap().modified().unwrap();
    let staged = path.with_extension("remount");
    std::fs::copy(path, &staged).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&staged)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    std::fs::rename(&staged, path).unwrap();
}

#[test]
fn a_remounted_disc_asks_for_a_recheck_and_the_explicit_recheck_restores_it() {
    for managed in [false, true] {
        remounted_disc(managed);
    }
}

fn remounted_disc(managed: bool) {
    let (fixture, games, database_path) = audited_from(managed);
    let first = games.join("first.cue");
    simulate_remount(&first);
    for (name, _) in tracks(DISCS[1].0, DISCS[1].1) {
        simulate_remount(&games.join(name));
    }
    let loaded = load(&fixture, &database_path);
    let recheck = loaded
        .disc_recheck
        .get(&first)
        .expect("the remounted disc asks for a re-check")
        .clone();
    assert!(recheck.reason.contains("remounted"), "{}", recheck.reason);
    assert!(loaded.media_topology.is_empty(), "no order while uncertain");

    let message = crate::multidisc_launch_view::run_disc_recheck_with_catalogues(
        &database_path,
        &catalogues(&fixture),
        &recheck,
        &std::sync::atomic::AtomicBool::new(false),
    );
    assert!(message.starts_with("Re-checked: every file"), "{message}");

    let loaded = load(&fixture, &database_path);
    assert!(loaded.disc_recheck.is_empty());
    let sets = sets_from(&loaded.media_topology, &loaded.archives);
    let context = MultiDiscLaunchContext::for_content(&sets, &first, &loaded.archives)
        .unwrap()
        .with_disc_members(&loaded.disc_members);
    assert!(matches!(
        context.decide(&duckstation_candidate(&first), None, false),
        MultiDiscLaunch::Playlist(_)
    ));
}

fn catalogues(
    fixture: &Fixture,
) -> std::collections::HashMap<
    String,
    archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
> {
    let config = load_dat_sources_config_from(&fixture.config_path).unwrap_or_default();
    let (local, problems) = DatSourceRegistry::from_config(&config);
    assert!(problems.is_empty());
    let managed = load_managed_dat_sources_from(
        fixture
            .config_path
            .with_file_name("managed_dat_sources.toml"),
    )
    .unwrap();
    archivefs_core::dat::configured_catalogues::configured_catalogues(
        archivefs_core::dat::catalogue_selection::CatalogueInventoryInputs {
            local_registry: &local,
            managed_sources: &managed,
            managed_root: &fixture.config_path.with_file_name("managed-dats"),
            limits: DatLimits::default(),
        },
    )
}

fn install_managed(fixture: &Fixture, body: &str) -> (ManagedDatSourceId, String) {
    use sha2::{Digest, Sha256};
    let sha: String = Sha256::digest(body.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let descriptor = archivefs_core::dat::updates::ManagedDatSourceDescriptor::redump_games(
        RedumpGameSystem::PlayStation,
    )
    .unwrap()
    .with_update_policy(archivefs_core::dat::updates::ManagedDatUpdatePolicy::Manual);
    let state = ManagedDatState::new(&descriptor, ManagedDatSnapshot::new(&sha).unwrap()).unwrap();
    let root = fixture.config_path.with_file_name("managed-dats");
    let object = root
        .join(state.source_id.storage_relative_path())
        .join("objects")
        .join(&sha);
    std::fs::create_dir_all(object.parent().unwrap()).unwrap();
    std::fs::write(&object, body).unwrap();
    save_managed_dat_state(&root, &state).unwrap();
    let mut managed = archivefs_core::dat::managed_sources::ManagedDatSources::new();
    managed
        .add_redump_games(
            RedumpGameSystem::PlayStation,
            archivefs_core::dat::updates::ManagedDatUpdatePolicy::Manual,
        )
        .unwrap();
    archivefs_core::dat::managed_sources::save_managed_dat_sources_to(
        fixture
            .config_path
            .with_file_name("managed_dat_sources.toml"),
        &managed,
    )
    .unwrap();
    (descriptor.source_id().clone(), sha)
}

#[test]
fn current_source_identity_and_inventory_survive_validation_for_both_stores() {
    for managed in [false, true] {
        let (fixture, games, database_path) = audited_from(managed);
        let rows = catalogues(&fixture);
        let source = rows.values().next().unwrap();
        let database = archivefs_core::Database::open_read_only(&database_path).unwrap();
        assert_eq!(
            database
                .expected_dat_entry_count(&source.source_id)
                .unwrap(),
            2
        );
        assert_eq!(
            database
                .expected_dat_inventory_sha256(&source.source_id)
                .unwrap(),
            source.sha256
        );
        let loaded = load(&fixture, &database_path);
        for archive in &loaded.archives {
            let summary = &loaded.dat_identities[&archive.id][0];
            assert!(summary.is_verified());
            assert_eq!(
                summary.provenance_freshness,
                archivefs_core::dat::library_identity_summary::DatProvenanceFreshness::Current
            );
            assert_eq!(summary.source.catalogue_sha256, source.sha256);
            assert_eq!(
                summary.source.source_revision.as_deref(),
                Some("2026-10-01")
            );
            assert_eq!(summary.source.author.as_deref(), Some("redump.org"));
        }
        let evidence = database.current_library_dat_evidence(&rows).unwrap();
        assert_eq!(evidence.exact.len(), 2);
        // Each exact match carries the audited hashes it was made from.
        for archive_id in evidence.exact.keys() {
            assert!(
                evidence.exact_hashes[archive_id].sha1.is_some()
                    || evidence.exact_hashes[archive_id].crc32.is_some()
            );
        }
        drop(database);
        if !managed {
            let mut page = fixture.page_with_library(vec![fixture.root.join("games")]);
            page.database_path = Some(database_path.clone());
            page.apply(DatSourcesPageAction::Validate {
                id: "redump".into(),
            });
            run_to_completion(&mut page);
            let loaded = load(&fixture, &database_path);
            assert_eq!(
                loaded.media_topology.len(),
                1,
                "validating identical bytes must keep order"
            );
        }
        assert!(
            load(&fixture, &database_path)
                .disc_members
                .contains_key(&games.join("first.cue"))
        );
    }
}

#[test]
fn disabled_removed_and_changed_catalogues_withhold_verified_order_and_recheck() {
    for managed in [false, true] {
        for change in [
            "disabled",
            "removed",
            "version",
            "same-version",
            "missing-object",
            "corrupt-object",
        ] {
            let (fixture, games, database_path) = audited_from(managed);
            let old = catalogues(&fixture).into_values().next().unwrap();
            let first = games.join("first.cue");
            simulate_remount(&first);
            let recheck = load(&fixture, &database_path).disc_recheck[&first].clone();
            let body = match change {
                "version" => dat().replace("2026-10-01", "2026-10-02"),
                "same-version" => {
                    dat().replace("</datafile>", "<!-- changed snapshot --></datafile>")
                }
                _ => dat(),
            };
            if managed {
                let config = fixture
                    .config_path
                    .with_file_name("managed_dat_sources.toml");
                match change {
                    "disabled" => {
                        let mut sources =
                            archivefs_core::dat::managed_sources::ManagedDatSources::new();
                        sources
                            .add_redump_games(
                                RedumpGameSystem::PlayStation,
                                archivefs_core::dat::updates::ManagedDatUpdatePolicy::Disabled,
                            )
                            .unwrap();
                        archivefs_core::dat::managed_sources::save_managed_dat_sources_to(
                            &config, &sources,
                        )
                        .unwrap();
                    }
                    "removed" => {
                        std::fs::remove_file(config).unwrap();
                    }
                    "missing-object" => {
                        std::fs::remove_file(&old.path).unwrap();
                    }
                    "corrupt-object" => {
                        std::fs::write(&old.path, "invalid DAT bytes").unwrap();
                    }
                    _ => {
                        install_managed(&fixture, &body);
                    }
                }
            } else {
                match change {
                    "disabled" => {
                        let mut config =
                            load_dat_sources_config_from(&fixture.config_path).unwrap();
                        config.sources.as_mut().unwrap()[0].enabled = Some(false);
                        archivefs_core::dat::sources::save_dat_sources_config_to(
                            &fixture.config_path,
                            &config,
                        )
                        .unwrap();
                    }
                    "removed" => {
                        std::fs::remove_file(&fixture.config_path).unwrap();
                    }
                    "missing-object" => {
                        std::fs::remove_file(&old.path).unwrap();
                    }
                    "corrupt-object" => {
                        std::fs::write(&old.path, "invalid DAT bytes").unwrap();
                    }
                    _ => {
                        std::fs::write(&old.path, body).unwrap();
                    }
                }
            }
            let loaded = load(&fixture, &database_path);
            assert!(loaded.media_topology.is_empty(), "{managed} {change}");
            let rows = catalogues(&fixture);
            let database = archivefs_core::Database::open_read_only(&database_path).unwrap();
            // With other contents of its list a disc stays verified, by the
            // earlier revision only.
            // A damaged file of the person's own list says nothing against the
            // disc either; a managed one is not in use then.
            let changed = matches!(change, "version" | "same-version")
                || (!managed && change == "corrupt-object");
            let evidence = database.current_library_dat_evidence(&rows).unwrap();
            assert_eq!(evidence.exact.is_empty(), !changed, "{managed} {change}");
            let statuses = database.saved_dat_evidence_status(&rows).unwrap();
            assert!(
                (statuses.iter())
                    .all(|row| row.status != archivefs_core::SavedDatEvidenceStatus::Current),
                "{managed} {change}: {statuses:?}"
            );
            let message = crate::multidisc_launch_view::run_disc_recheck_with_catalogues(
                &database_path,
                &rows,
                &recheck,
                &AtomicBool::new(false),
            );
            assert!(
                !message.starts_with("Re-checked: every file"),
                "{managed} {change}: {message}"
            );
        }
    }
}

#[test]
fn reauditing_changed_bytes_does_not_reuse_old_topology_or_cached_health() {
    for (managed, same_version) in [(false, false), (true, false), (false, true), (true, true)] {
        let (fixture, _, path) = audited_from(managed);
        let old = load(&fixture, &path).media_topology;
        let rows = catalogues(&fixture);
        let source = rows.values().next().unwrap();
        let body = if same_version {
            dat().replace("</datafile>", "<!-- new bytes --></datafile>")
        } else {
            dat().replace("2026-10-01", "2026-10-02")
        };
        if !managed {
            // Historical arcade health may survive replacing a source's DAT.
            // The current file digest, not that old health label, is authority.
            let mut config = load_dat_sources_config_from(&fixture.config_path).unwrap();
            config.sources.as_mut().unwrap()[0].health_arcade_catalogue_revisions =
                Some(vec!["fbneo=old-validation".into()]);
            archivefs_core::dat::sources::save_dat_sources_config_to(&fixture.config_path, &config)
                .unwrap();
        }
        if managed {
            install_managed(&fixture, &body);
        } else {
            std::fs::write(&source.path, body).unwrap();
        }
        let rows = catalogues(&fixture);
        let source = rows.values().next().unwrap();
        let audit = archivefs_core::dat::sources::audit_run::run_dat_audit_with_cache(
            &archivefs_core::dat::sources::audit_run::DatAuditRequest {
                source_id: source.source_id.clone(),
                source_display_name: source.display_name.clone(),
                dat_path: source.path.clone(),
                dat_kind: source.kind,
                scan_root: fixture.root.join("games"),
                limits: DatLimits::default(),
                policy: None,
                platform: None,
            },
            &TrustedRoots::none(),
            &AtomicBool::new(false),
            &|_| {},
            archivefs_core::dat::sources::audit_cache::AuditCacheConfig::Disabled,
        )
        .unwrap();
        let mut database = archivefs_core::Database::open_or_create(&path).unwrap();
        database
            .persist_library_dat_identities_from_audit(&audit)
            .unwrap();
        assert!(
            load(&fixture, &path).media_topology.is_empty(),
            "old order must not acquire new catalogue evidence"
        );
        database.refresh_dat_disc_order(2).unwrap();
        let new = load(&fixture, &path).media_topology;
        assert_eq!(new.len(), 1);
        assert_ne!(old[0].identity.key, new[0].identity.key);
    }
}

#[test]
fn conflicting_managed_and_local_entry_names_never_supply_playlist_order() {
    let (fixture, games, path) = audited();
    let body = dat()
        .replace(
            "<game name=\"Orbit Quest (USA)",
            "<game name=\"Other Quest (USA)",
        )
        .replace("2026-10-01", "2026-10-02");
    let (id, sha) = install_managed(&fixture, &body);
    let mut page = fixture.page_with_library(vec![fixture.root.join("games")]);
    page.database_path = Some(path.clone());
    page.apply(DatSourcesPageAction::VerifyCatalogue {
        reference: CatalogueRef::managed_current(id, sha),
        scan_root: fixture.root.join("games"),
    });
    run_to_completion(&mut page);
    assert!(page.audit_error.is_none(), "{:?}", page.audit_error);
    let loaded = load(&fixture, &path);
    assert!(
        loaded
            .dat_identities
            .values()
            .all(|summaries| summaries.len() == 2)
    );
    assert!(loaded.media_topology.is_empty());
    let sets = sets_from(&loaded.media_topology, &loaded.archives);
    assert!(
        !MultiDiscLaunchContext::for_content(&sets, &games.join("first.cue"), &loaded.archives)
            .is_some_and(|context| matches!(
                context.with_disc_members(&loaded.disc_members).decide(
                    &duckstation_candidate(&games.join("first.cue")),
                    None,
                    false
                ),
                MultiDiscLaunch::Playlist(_)
            ))
    );
}

#[test]
fn stale_marks_and_legacy_missing_digests_do_not_acquire_current_evidence() {
    for managed in [false, true] {
        for legacy in [false, true] {
            let (fixture, _, path) = audited_from(managed);
            let rows = catalogues(&fixture);
            let source = rows.values().next().unwrap();
            let mut database = archivefs_core::Database::open_or_create(&path).unwrap();
            if legacy {
                for archive in database.load_archives().unwrap() {
                    let mut identity = database
                        .library_dat_identity_for_item(archive.id, &source.source_id)
                        .unwrap()
                        .unwrap();
                    identity.source.catalogue_sha256 = None;
                    database
                        .persist_library_dat_identity(archive.id, &identity)
                        .unwrap();
                }
            } else {
                database
                    .mark_library_dat_identities_stale_for_source(&source.source_id)
                    .unwrap();
            }
            assert!(
                database
                    .current_library_dat_evidence(&rows)
                    .unwrap()
                    .exact
                    .is_empty()
            );
            assert!(load(&fixture, &path).media_topology.is_empty());
        }
    }
}

#[test]
fn local_ids_cannot_impersonate_managed_evidence_after_removal() {
    let (fixture, _, path) = audited_from(true);
    let source = catalogues(&fixture).into_values().next().unwrap();
    std::fs::remove_file(
        fixture
            .config_path
            .with_file_name("managed_dat_sources.toml"),
    )
    .unwrap();
    let entry = archivefs_core::dat::sources::DatSourceEntry::new(
        source.source_id.clone(),
        "local collision".into(),
        source.path,
        source.kind,
    );
    let mut registry = DatSourceRegistry::new();
    assert!(
        registry.add(entry).is_err(),
        "managed audit IDs are outside the local registry ID grammar"
    );
    archivefs_core::dat::sources::save_dat_sources_config_to(
        &fixture.config_path,
        &registry.to_config(),
    )
    .unwrap();
    assert!(catalogues(&fixture).is_empty());
    assert!(load(&fixture, &path).media_topology.is_empty());
}

#[test]
fn production_config_paths_support_local_and_managed_disc_rechecks() {
    const CHILD: &str = "EMUWIZ_MANAGED_DAT_DEFAULT_PATH_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "dat_sources_page::tests::cue_bin_order::production_config_paths_support_local_and_managed_disc_rechecks", "--nocapture"])
            .env(CHILD, "1")
            .output().unwrap();
        assert!(
            output.status.success(),
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    // The repository constructor installs a new private HOME before main in
    // this child. No parallel test shares its default application directories.
    assert!(std::env::var("HOME").unwrap().contains("emuwiz-test-env/"));
    for managed in [false, true] {
        let (fixture, games, path) = audited_from(managed);
        if managed {
            let sources = load_managed_dat_sources_from(
                fixture
                    .config_path
                    .with_file_name("managed_dat_sources.toml"),
            )
            .unwrap();
            let descriptor = &sources.descriptors().unwrap()[0];
            let state = load_managed_dat_state(
                &fixture.config_path.with_file_name("managed-dats"),
                descriptor,
            )
            .unwrap();
            let root = archivefs_core::dat::updates::managed_dat_root().unwrap();
            let object = root
                .join(state.source_id.storage_relative_path())
                .join("objects")
                .join(&state.sha256);
            std::fs::create_dir_all(object.parent().unwrap()).unwrap();
            std::fs::write(object, dat()).unwrap();
            save_managed_dat_state(&root, &state).unwrap();
            archivefs_core::dat::managed_sources::save_managed_dat_sources_to(
                archivefs_core::dat::managed_sources::default_managed_dat_sources_config_path()
                    .unwrap(),
                &sources,
            )
            .unwrap();
        }
        let snapshot = || {
            let db = archivefs_core::Database::open_read_only(&path).unwrap();
            // Production supplies main config.toml here, rather than DAT Sources.
            crate::database_load::load_snapshot_from(
                &db,
                &path,
                &fixture.config_path.with_file_name("config.toml"),
            )
            .unwrap_or_else(|_| panic!("production snapshot"))
        };
        let loaded = snapshot();
        assert_eq!(loaded.media_topology.len(), 1);
        assert!(loaded.dat_identities.values().flatten().all(|summary| summary.is_verified()
            && summary.provenance_freshness == archivefs_core::dat::library_identity_summary::DatProvenanceFreshness::Current));
        let first = games.join("first.cue");
        simulate_remount(&first);
        let before = snapshot();
        assert!(before.media_topology.is_empty());
        let recheck = &before.disc_recheck[&first];
        let message = crate::multidisc_launch_view::run_disc_recheck(
            &path,
            &fixture.config_path,
            recheck,
            &AtomicBool::new(false),
        );
        assert!(message.starts_with("Re-checked: every file"), "{message}");
        let after = snapshot();
        assert_eq!(after.media_topology.len(), 1);
        assert!(after.disc_recheck.is_empty());
    }
}

/// Every byte of the library database and its SQLite side files.
fn database_bytes(database_path: &Path) -> Vec<(std::ffi::OsString, Vec<u8>)> {
    let name = database_path.file_name().unwrap().to_owned();
    let mut files: Vec<_> = std::fs::read_dir(database_path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(&*name.to_string_lossy())
        })
        .map(|entry| (entry.file_name(), std::fs::read(entry.path()).unwrap()))
        .collect();
    files.sort();
    files
}

fn unmarked_identity_rows(database_path: &Path) -> i64 {
    rusqlite::Connection::open(database_path)
        .unwrap()
        .query_row(
            "SELECT COUNT(*) FROM library_dat_identities WHERE revision_marked_stale = 0",
            [],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn apply_all_safe_matches_changes_settings_only_and_unchanged_entries_stay_verified() {
    let comment = "</datafile>";
    applied_after_a_changed_catalogue(comment, "<!-- changed snapshot --></datafile>", 0);
}

/// Never verified by the NEW catalogue without a check: the disc stands by the
/// older revision, and the check then says what is so.
#[test]
fn a_disc_whose_entry_changed_is_verified_by_the_older_revision_until_its_check() {
    let track = DISCS[0].3[1];
    let (fixture, database_path, mut page) =
        applied_after_a_changed_catalogue(track, &"7".repeat(40), 1);
    page.apply(DatSourcesPageAction::Audit {
        id: "redump".into(),
        scan_root: fixture.root.join("games"),
    });
    run_to_completion(&mut page);
    let database = archivefs_core::Database::open_read_only(&database_path).unwrap();
    let evidence = database
        .current_library_dat_evidence(&catalogues(&fixture))
        .unwrap();
    assert_eq!(evidence.exact.len(), 1, "{:?}", evidence.states);
}

/// A catalogue the person switched off or removed stays without effect: one
/// that comes in its place, under its id, brings none of its matches back.
#[test]
fn a_list_switched_off_or_removed_leaves_no_match_that_stands() {
    for removed in [false, true] {
        let (fixture, _games, database_path) = audited();
        let mut page = fixture.page_with_library(vec![fixture.root.join("games")]);
        page.database_path = Some(database_path.clone());
        let newer = fixture.write(
            "newer/redump.dat",
            &dat().replace(DISCS[0].3[1], &"7".repeat(40)),
        );
        if removed {
            page.apply(DatSourcesPageAction::Remove {
                id: "redump".into(),
            });
            page.apply(DatSourcesPageAction::Save);
            page.apply(DatSourcesPageAction::AddFile { path: newer });
            assert!(page.draft.get("redump").is_some(), "the same id again");
        } else {
            page.apply(DatSourcesPageAction::SetEnabled {
                id: "redump".into(),
                enabled: false,
            });
            page.apply(DatSourcesPageAction::Save);
            page.draft.get_mut("redump").unwrap().path = newer;
        }
        page.apply(DatSourcesPageAction::Save);
        assert!(page.action_error.is_none(), "{:?}", page.action_error);
        let rows = catalogues(&fixture);
        let database = archivefs_core::Database::open_read_only(&database_path).unwrap();
        let statuses = database.saved_dat_evidence_status(&rows).unwrap();
        assert!(!statuses.is_empty());
        assert!(
            !statuses.iter().any(|row| row.status.counts()
                && row.status != archivefs_core::SavedDatEvidenceStatus::Current),
            "removed {removed}: {statuses:?}"
        );
        let evidence = database.current_library_dat_evidence(&rows).unwrap();
        // The disc whose entry is the same may be verified by the new list.
        assert!(evidence.exact.len() <= usize::from(removed));
    }
}

/// EmuWiz updated a catalogue by itself, and one disc's entry changed in it:
/// both discs stay verified, at once and at the next start.
#[test]
fn an_updated_catalogue_keeps_its_verified_discs() {
    let (fixture, _games, database_path) = audited_from(true);
    let newer = dat().replace(DISCS[0].3[1], &"7".repeat(40));
    let (id, sha256) = install_managed(&fixture, &newer);
    let updated = Ok(ManagedDatUpdateOutcome::Updated {
        upstream_revision: "newer".into(),
        sha256,
    });
    for _ in 0..2 {
        mark_stale_after_managed_update(&database_path, &id, &updated).unwrap();
        let evidence = archivefs_core::Database::open_read_only(&database_path)
            .unwrap()
            .current_library_dat_evidence(&catalogues(&fixture))
            .unwrap();
        assert_eq!(evidence.exact.len(), 2);
    }
}

/// EmuWiz was closed before the results of a switched-off list were looked at:
/// the next start still knows that none of them stands.
#[test]
fn a_switched_off_list_is_remembered_over_a_restart() {
    for noted in [true, false] {
        let (fixture, _games, database_path) = audited();
        let newer = fixture.write(
            "newer/redump.dat",
            &dat().replace(DISCS[0].3[1], &"7".repeat(40)),
        );
        // Saved without a library: nothing has looked at the results yet.
        let mut page = fixture.page_with_library(vec![fixture.root.join("games")]);
        page.database_path = None;
        let entry = page.draft.get_mut("redump").unwrap();
        entry.enabled = false;
        entry.path = newer;
        page.apply(DatSourcesPageAction::Save);
        assert!(page.action_error.is_none(), "{:?}", page.action_error);
        drop(page);
        let note = if noted {
            r#"{"still_to_carry":["redump"],"taken_back":["redump"]}"#
        } else {
            r#"{"still_to_carry":["redump"]}"#
        };
        std::fs::write(
            fixture.config_path.with_file_name("suggested_systems.json"),
            note,
        )
        .unwrap();
        let mut page = fixture
            .page_with_library(vec![fixture.root.join("games")])
            .with_database_path(Some(database_path.clone()));
        assert!(page.results_are_moving());
        let until = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while page.results_are_moving() {
            assert!(std::time::Instant::now() < until, "it ends");
            page.poll();
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let database = archivefs_core::Database::open_read_only(&database_path).unwrap();
        let evidence = database
            .current_library_dat_evidence(&catalogues(&fixture))
            .unwrap();
        // Without that note they would be taken for a list an import let go.
        assert_eq!(evidence.exact.is_empty(), noted);
    }
}

/// Both discs are verified; then `from` is `to` in the catalogue, and the
/// safe matches are applied. `older`: the discs that wait for a check.
fn applied_after_a_changed_catalogue(
    from: &str,
    to: &str,
    older: usize,
) -> (Fixture, PathBuf, DatSourcesPageState) {
    let (fixture, _games, database_path) = audited();
    // The catalogue has no system set, so it is a safe match once checked.
    let mut config = load_dat_sources_config_from(&fixture.config_path).unwrap();
    for source in config.sources.as_mut().unwrap() {
        source.platform = None;
    }
    archivefs_core::dat::sources::save_dat_sources_config_to(&fixture.config_path, &config)
        .unwrap();
    {
        let database = archivefs_core::Database::open_read_only(&database_path).unwrap();
        let evidence = database
            .current_library_dat_evidence(&catalogues(&fixture))
            .unwrap();
        assert_eq!(evidence.exact.len(), 2, "both discs start verified");
    }

    // The catalogue file is replaced by different bytes with the same name
    // and version, then checked again.
    let path = catalogues(&fixture).into_values().next().unwrap().path;
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&path, dat().replace(from, to)).unwrap();
    let mut page = fixture.page_with_library(vec![fixture.root.join("games")]);
    page.database_path = Some(database_path.clone());
    page.apply(DatSourcesPageAction::ValidateAll);
    run_to_completion(&mut page);
    let preview = page.view().recognition.safe.clone();
    assert_eq!(preview.len(), 1, "{preview:?}");

    let library_before = database_bytes(&database_path);
    let unmarked = unmarked_identity_rows(&database_path);
    assert_eq!(unmarked, 2, "no verified disc is marked for a changed list");
    page.apply(DatSourcesPageAction::ApplyRecognisedSystems { preview });
    assert!(
        matches!(&page.view().recognition.message, Some(Ok(_))),
        "{:?}",
        page.view().recognition.message
    );
    let (registry, _) = DatSourceRegistry::from_config(
        &load_dat_sources_config_from(&fixture.config_path).unwrap(),
    );
    assert_eq!(registry.entries()[0].platform.as_deref(), Some("PSX"));
    assert!(registry.entries()[0].recognition_receipt.is_some());
    // Apply wrote catalogue settings and the Undo receipt only: the library
    // database, its verification rows and their stale marks are untouched.
    assert_eq!(database_bytes(&database_path), library_before);
    assert_eq!(unmarked_identity_rows(&database_path), unmarked);
    assert!(page.action_error.is_none(), "{:?}", page.action_error);

    // Both discs count on every page; one whose entry changed by the older
    // revision, never as a match of the new one.
    let rows = catalogues(&fixture);
    let database = archivefs_core::Database::open_read_only(&database_path).unwrap();
    let evidence = database.current_library_dat_evidence(&rows).unwrap();
    assert_eq!(evidence.exact.len(), 2, "{:?}", evidence.states);
    let by_older = database
        .saved_dat_evidence_status(&rows)
        .unwrap()
        .iter()
        .filter(|row| row.status == archivefs_core::SavedDatEvidenceStatus::OlderRevision)
        .count();
    assert_eq!(by_older, older);
    drop(database);

    page.apply(DatSourcesPageAction::Save);
    assert!(page.action_error.is_none(), "{:?}", page.action_error);
    assert_eq!(unmarked_identity_rows(&database_path), 2);
    (fixture, database_path, page)
}
