//! No tool that plans a change to files is ever handed an installed game.
//! Each test gives the tool one ordinary game and one installed game: the
//! ordinary one is taken (so the test would notice a tool that takes
//! nothing), the installed one never.

use std::collections::BTreeSet;

use super::library::{Game, Library};
use super::tests::archive;
use crate::rom_organisation_page::scope::OrganisationScope;
use archivefs_core::{INSTALLED_GAME_ARCHIVE_KIND, PersistedArchive};

const ORDINARY: i64 = 1;
const INSTALLED: i64 = 2;

fn installed_row(platform: Option<&str>) -> PersistedArchive {
    let mut row = archive(INSTALLED, "Installed Game", platform);
    row.archive_kind = INSTALLED_GAME_ARCHIVE_KIND.into();
    row.relative_path = "NPEB00747".into();
    row.absolute_path = "/profile/dev_hdd0/game/NPEB00747".into();
    row.size_bytes = None;
    row.modified_time_unix_seconds = None;
    row
}

fn library(platform: Option<&str>) -> Library {
    let library = Library::new(vec![
        archive(ORDINARY, "Ordinary Game", platform),
        installed_row(platform),
    ]);
    // Both are games of the Library.
    assert_eq!(library.games.len(), 2);
    assert!(library.game(INSTALLED).unwrap().is_installed_game());
    assert!(!library.game(ORDINARY).unwrap().is_installed_game());
    library
}

fn only_the_ordinary_game(taken: Vec<i64>, tool: &str) {
    assert_eq!(taken, [ORDINARY], "{tool}");
}

#[test]
fn installed_games_are_never_in_the_rows_given_to_file_tools() {
    let library = library(Some("PS3"));
    only_the_ordinary_game(
        library
            .file_games()
            .iter()
            .map(|game| game.archive.id)
            .collect(),
        "the rows for duplicates and every other file tool",
    );
}

#[test]
fn rename_and_organise_scopes_never_hold_an_installed_game() {
    let library = library(Some("PS3"));
    // A hand-picked selection (Rename selected, Rename the shown games).
    let picked: Vec<&Game> = library.games.iter().collect();
    only_the_ordinary_game(
        super::rename_scope::scoped_games(picked.into_iter())
            .iter()
            .map(|game| game.archive_id)
            .collect(),
        "a selection",
    );
    // A whole system.
    let platform = library.game(INSTALLED).unwrap().platform.clone();
    let scope = super::rename_scope::platform_scope(&library, &BTreeSet::from([platform]));
    let OrganisationScope::Platforms { games, .. } = scope else {
        panic!("a platform scope");
    };
    only_the_ordinary_game(
        games.iter().map(|game| game.archive_id).collect(),
        "a system",
    );
}

#[test]
fn organise_my_games_never_offers_to_move_an_installed_game() {
    // Both have a system chosen by hand and sit outside that system's folder.
    let library = library(Some("PS3"));
    only_the_ordinary_game(
        super::organise::chosen_games(&library.games)
            .iter()
            .map(|game| game.archive_id)
            .collect(),
        "Organise my games",
    );
}

#[test]
fn the_folder_check_never_reads_or_moves_an_installed_game() {
    let mut rows = vec![
        archive(ORDINARY, "Ordinary Game", None),
        installed_row(None),
    ];
    for row in &mut rows {
        row.platform_source = None;
    }
    let library = Library::new(rows);
    only_the_ordinary_game(
        super::folder_check::candidates_of(&library.games)
            .iter()
            .map(|candidate| candidate.archive_id)
            .collect(),
        "the folder check",
    );
}

#[test]
fn archive_and_loose_duplicate_cleanup_never_lists_an_installed_game() {
    let library = library(Some("PS3"));
    let ordinary = library
        .game(ORDINARY)
        .unwrap()
        .archive
        .absolute_path
        .clone();
    let listed: Vec<_> = super::zip_loose_duplicates::candidates(&library.games, None)
        .into_iter()
        .map(|candidate| candidate.path)
        .collect();
    assert_eq!(listed, [ordinary]);
}

#[test]
fn one_per_game_never_treats_an_installed_game_as_a_version_to_set_aside() {
    let library = library(Some("PS3"));
    only_the_ordinary_game(
        super::one_per_game::version_candidates(&library)
            .map(|game| game.archive.id)
            .collect(),
        "One per Game",
    );
}

/// A library database with one ordinary PS3 file and what RPCS3 has
/// installed, read the way Blue reads it.
struct InstalledLibrary {
    path: std::path::PathBuf,
}

impl InstalledLibrary {
    const ROOT: &'static str = "/profiles/rpcs3/dev_hdd0/game";

    fn new() -> Self {
        Self {
            path: super::tests::own_library_database(),
        }
    }

    fn look(&self, listed: bool, titles: &[(&str, &str)]) {
        use archivefs_core::launch::installed_game::{
            InstalledFolderReport, InstalledGameIdentity, InstalledGameRecord, InstallerKind,
        };
        let report = InstalledFolderReport {
            install_root: Self::ROOT.into(),
            listed,
            complete: true,
            records: titles
                .iter()
                .map(|(title_id, title)| InstalledGameRecord {
                    identity: InstalledGameIdentity {
                        installer: InstallerKind::Rpcs3,
                        platform: "PS3".into(),
                        stable_id: (*title_id).into(),
                    },
                    title: Some((*title).into()),
                    version: None,
                    install_folder: std::path::Path::new(Self::ROOT).join(title_id),
                    startable: Ok(()),
                })
                .collect(),
            not_judged: Vec::new(),
        };
        archivefs_core::Database::open_existing(&self.path)
            .unwrap()
            .sync_installed_game_folders(InstallerKind::Rpcs3, &[report])
            .unwrap();
    }

    fn load(&self) -> Library {
        super::backend::load_library_with_catalogues(&self.path, &Default::default()).unwrap()
    }
}

fn titles(library: &Library, filter: &super::library::Filter) -> Vec<String> {
    library
        .filter(filter)
        .into_iter()
        .map(|index| library.games[index].title.clone())
        .collect()
}

#[test]
fn installed_games_are_in_the_main_library_views_searches_and_the_ps3_filter() {
    let fixture = InstalledLibrary::new();
    fixture.look(
        true,
        &[("NPEB00747", "Alpha Quest"), ("NPUB30196", "Beta Run")],
    );
    let library = fixture.load();
    assert_eq!(library.games.len(), 2);
    let game = library
        .games
        .iter()
        .find(|game| game.title == "Alpha Quest")
        .unwrap();
    assert!(game.is_installed_game());
    assert_eq!(game.status(), "Installed");
    assert!(!game.attention);
    // Counted under its system, found by the system filter and by search.
    assert_eq!(library.platforms.get(&game.platform), Some(&2));
    let mut filter = super::library::Filter {
        platform: game.platform.clone(),
        ..Default::default()
    };
    assert_eq!(titles(&library, &filter), ["Alpha Quest", "Beta Run"]);
    filter.search = "beta".into();
    assert_eq!(titles(&library, &filter), ["Beta Run"]);
    // The "Installed" view lists installed games, whatever the system.
    let installed_only = super::library::Filter {
        installed_only: true,
        ..Default::default()
    };
    assert_eq!(
        titles(&library, &installed_only),
        ["Alpha Quest", "Beta Run"]
    );
    let ordinary = Library::new(vec![archive(ORDINARY, "Ordinary Game", Some("PS3"))]);
    assert!(titles(&ordinary, &installed_only).is_empty());
    // It is a choice for this session and is never written to the saved view.
    let saved = serde_json::to_string(&installed_only).unwrap();
    assert!(!saved.contains("installed"), "{saved}");
    // Never kept back as an old location, although its folder is not one
    // of the configured ones (and here does not even exist).
    assert!(library.retired.is_empty() && library.historical.is_empty());
    // And never among the rows the file tools read.
    assert!(library.file_games().is_empty());
    let stored = &library.installed[&game.archive.id];
    assert_eq!(stored.identity.stable_id, "NPEB00747");
}

#[test]
fn an_unreadable_profile_keeps_the_entry_as_could_not_be_checked_across_reloads() {
    let fixture = InstalledLibrary::new();
    fixture.look(true, &[("NPEB00747", "Alpha Quest")]);
    let before = fixture.load().games[0].archive.id;
    fixture.look(false, &[]);
    let library = fixture.load();
    assert_eq!(library.games.len(), 1);
    let game = &library.games[0];
    assert_eq!(game.archive.id, before);
    assert_eq!(game.status(), "Could not be checked");
    assert!(game.installed_unchecked);
    // Readable again: the same entry, playable.
    fixture.look(true, &[("NPEB00747", "Alpha Quest")]);
    let library = fixture.load();
    assert_eq!(library.games[0].archive.id, before);
    assert_eq!(library.games[0].status(), "Installed");
}

#[test]
fn remove_from_emuwiz_hides_the_entry_across_reloads_and_show_again_restores_it() {
    use archivefs_core::launch::installed_game::{InstalledGameIdentity, InstallerKind};
    let fixture = InstalledLibrary::new();
    let both = [("NPEB00747", "Alpha Quest"), ("NPUB30196", "Beta Run")];
    fixture.look(true, &both);
    let before = fixture.load();
    let alpha = before
        .games
        .iter()
        .find(|game| game.title == "Alpha Quest")
        .unwrap()
        .archive
        .id;
    let identity = InstalledGameIdentity {
        installer: InstallerKind::Rpcs3,
        platform: "PS3".into(),
        stable_id: "NPEB00747".into(),
    };
    let set = |hidden: bool| {
        archivefs_core::Database::open_existing(&fixture.path)
            .unwrap()
            .set_installed_game_hidden(&identity, hidden)
            .unwrap();
    };
    set(true);
    // RPCS3 is looked at again; the game is still installed there.
    fixture.look(true, &both);
    let library = fixture.load();
    assert_eq!(library.games.len(), 1);
    assert_eq!(library.games[0].title, "Beta Run");
    // Still known, as hidden, for "Hidden installed games".
    assert!(library.installed[&alpha].hidden);
    set(false);
    let library = fixture.load();
    assert_eq!(library.games.len(), 2);
    assert!(
        library
            .game(alpha)
            .is_some_and(|game| game.title == "Alpha Quest")
    );
    assert!(!library.installed[&alpha].hidden);
}

#[test]
fn a_package_and_its_installation_are_one_card_and_the_package_is_never_lost() {
    use super::library::Filter;
    let library = library(Some("PS3"));
    // Not yet known to be the same game: both are listed.
    assert_eq!(
        titles(&library, &Filter::default()),
        ["Installed Game", "Ordinary Game"]
    );
    // The package's own header named the installed game: one card.
    let joined = Filter {
        installed_twins: std::sync::Arc::new([(ORDINARY, INSTALLED)].into()),
        ..Default::default()
    };
    assert_eq!(titles(&library, &joined), ["Installed Game"]);
    // The same in a collection that holds both.
    let both = [ORDINARY, INSTALLED].into();
    let listed: Vec<i64> = library
        .filter_members(&joined, &both)
        .into_iter()
        .map(|index| library.games[index].archive.id)
        .collect();
    assert_eq!(listed, [INSTALLED]);
    // Where the installed game is not listed, the package still is: in a
    // collection holding only the package, and under a search that finds
    // only the package.
    let listed: Vec<i64> = library
        .filter_members(&joined, &[ORDINARY].into())
        .into_iter()
        .map(|index| library.games[index].archive.id)
        .collect();
    assert_eq!(listed, [ORDINARY]);
    let search = Filter {
        search: "ordinary".into(),
        ..joined.clone()
    };
    assert_eq!(titles(&library, &search), ["Ordinary Game"]);
    // The join is worked out again after each load and never saved, and the
    // file tools still see the package.
    let saved = serde_json::to_string(&joined).unwrap();
    assert!(!saved.contains("twins"), "{saved}");
    only_the_ordinary_game(
        library
            .file_games()
            .iter()
            .map(|game| game.archive.id)
            .collect(),
        "file tools",
    );
}

#[test]
fn toggling_installed_in_browse_play_refreshes_the_list_at_once() {
    let context = eframe::egui::Context::default();
    let mut app = super::tests::fixture(&context);
    app.library = std::sync::Arc::new(library(Some("PS3")));
    app.loaded = true;
    assert_eq!(app.browse_play_indices().len(), 2);
    // The short-window View menu only flips the flag, then resets scroll.
    app.filter.installed_only = true;
    app.browse_play_reset_scroll();
    let shown: Vec<i64> = app
        .browse_play_indices()
        .iter()
        .map(|at| app.library.games[*at].archive.id)
        .collect();
    assert_eq!(
        shown,
        [INSTALLED],
        "Installed view keeps only installed games"
    );
    app.filter.installed_only = false;
    assert_eq!(app.browse_play_indices().len(), 2);
}

#[test]
fn the_artwork_filter_keeps_only_the_games_the_coverage_store_names() {
    use super::library::Filter;
    let library = library(Some("PS3"));
    assert_eq!(
        titles(&library, &Filter::default()),
        ["Installed Game", "Ordinary Game"]
    );
    let only_ordinary = Filter {
        artwork_matching: Some(std::sync::Arc::new([ORDINARY].into())),
        ..Default::default()
    };
    assert_eq!(titles(&library, &only_ordinary), ["Ordinary Game"]);
    let nothing = Filter {
        artwork_matching: Some(std::sync::Arc::default()),
        ..Default::default()
    };
    assert!(titles(&library, &nothing).is_empty());
}
