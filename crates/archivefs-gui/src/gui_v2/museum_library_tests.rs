use super::*;
use crate::gui_v2::library::VerifiedContent;
use crate::gui_v2::tests::archive;
use archivefs_core::dat::library_identity_summary::LibraryItemHashes;
use archivefs_core::patch_manager::parse_known_discoveries;

const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

fn list() -> Arc<KnownDiscoveries> {
    let text = format!(
        r#"{{"version":2,"entries":[
        {{"id":"zed","system":"Nintendo - Game Boy Advance","game":"Zed (USA)","title":"x","tier":"verified","sha1":"{SHA}"}},
        {{"id":"yak","system":"Nintendo - Game Boy Advance","game":"Yak (Japan)","title":"x","tier":"lead"}}
        ]}}"#
    );
    Arc::new(parse_known_discoveries(text.as_bytes()).unwrap())
}

fn library(names: &[&str]) -> Library {
    Library::new(
        names
            .iter()
            .enumerate()
            .map(|(at, name)| archive(at as i64 + 1, name, Some("Game Boy Advance")))
            .collect(),
    )
}

/// Waits for the running look, as the next frames would.
fn settle(
    state: &mut InLibrary,
    context: &egui::Context,
    library: &Arc<Library>,
    list: &Arc<KnownDiscoveries>,
) {
    state.follow(context, library, list);
    for _ in 0..2000 {
        if state.running.is_none() {
            return;
        }
        std::thread::sleep(Duration::from_millis(5));
        state.follow(context, library, list);
    }
    panic!("the look did not finish");
}

#[test]
fn a_game_added_or_identified_later_finds_its_discovery_without_an_import() {
    let context = egui::Context::default();
    let list = list();
    let mut state = InLibrary::default();
    let before = Arc::new(library(&["Yak (USA)"]));
    settle(&mut state, &context, &before, &list);
    let answer = state.answer.as_ref().unwrap();
    assert_eq!((answer.games.len(), answer.verified), (1, 0));
    assert_eq!((answer.games[0].possible, answer.games[0].other), (1, 1));
    // The same library is not looked through again.
    state.follow(&context, &before, &list);
    assert!(state.running.is_none());
    // A scan added one: same list, nothing imported.
    let added = Arc::new(library(&["Yak (USA)", "Zed (USA)"]));
    settle(&mut state, &context, &added, &list);
    let answer = state.answer.as_ref().unwrap();
    assert_eq!((answer.games.len(), answer.verified), (2, 0));
    assert_eq!(answer.games[0].title, "Zed (USA)", "nearest first");
    // It is identified: the possible match is now verified.
    let mut identified = added;
    Arc::make_mut(&mut identified).games[1].verified_content = Some(Box::new(VerifiedContent {
        names: vec!["Zed (USA)".into()],
        sha1: Some(SHA.into()),
        sha256: None,
    }));
    settle(&mut state, &context, &identified, &list);
    let answer = state.answer.as_ref().unwrap();
    assert_eq!((answer.games[0].verified, answer.games[0].possible), (1, 0));
}

#[test]
fn an_archives_own_checksum_is_not_called_the_games() {
    let mut library = library(&["Zed (USA)"]);
    let game = &mut library.games[0];
    game.saved_hashes = Some(LibraryItemHashes {
        sha1: Some("f".repeat(40)),
        ..LibraryItemHashes::default()
    });
    game.archive.absolute_path = "/fixture/Zed (USA).gba".into();
    assert!(known_game(game).content_hashed);
    for outside in ["zip", "7Z", "chd"] {
        game.archive.absolute_path = format!("/fixture/Zed (USA).{outside}").into();
        assert!(!known_game(game).content_hashed, "{outside}");
    }
    game.verified_content = Some(Box::new(VerifiedContent {
        names: Vec::new(),
        sha1: Some(SHA.into()),
        sha256: None,
    }));
    let known = known_game(game);
    assert!(known.content_hashed);
    assert_eq!(known.sha1s[0], SHA);
}

#[test]
fn an_open_exhibit_page_takes_in_a_later_identification() {
    let mut view = crate::gui_v2::known_discoveries_view::KnownView::default();
    let mut library = library(&["Zed (USA)"]);
    view.set_museum_game(library.game(1));
    library.games[0].verified_content = Some(Box::new(VerifiedContent {
        names: Vec::new(),
        sha1: Some(SHA.into()),
        sha256: None,
    }));
    view.update_museum_game(&library);
    assert_eq!(view.museum_game(), Some(1));
    assert_eq!(view.museum_facts().unwrap().sha1s, [SHA]);
}

#[test]
fn the_copies_of_one_game_are_one_row_in_the_museum_list() {
    let found = |id: i64, title: &str, platform: &str, verified: usize| Found {
        id,
        title: title.into(),
        platform: platform.into(),
        verified,
        possible: 1,
        other: 0,
        copies: 1,
    };
    let rows = one_row_per_game(vec![
        found(1, "6-Pak (USA)", "MegaDrive", 5),
        found(2, "6-Pak (USA).md", "MegaDrive", 5),
        found(3, "6-Pak (USA)", "Game Gear", 1),
        found(4, "Dr. Mario", "NES", 1),
        found(5, "Dr. Mario", "NES", 1),
    ]);
    let names: Vec<_> = rows.iter().map(|row| (row.id, row.copies)).collect();
    // The same name on another platform stays its own game; a name that merely
    // contains a dot is not cut.
    assert_eq!(names, vec![(1, 2), (3, 1), (4, 2)]);
    assert_eq!(
        rows[0].verified, 5,
        "copies are not added up as if they were more exhibits"
    );
    assert_eq!(same_game_title("Mr. Nutz"), "mr. nutz");
    assert_eq!(same_game_title("Game [!].z64"), "game [!]");
}

fn found(id: i64, platform: &str, title: &str) -> Found {
    Found {
        id,
        title: title.into(),
        platform: platform.into(),
        verified: 1,
        possible: 0,
        other: 0,
        copies: 1,
    }
}

/// The selected game opens its exhibits when the Museum has a row for it, also
/// when the row is another copy of the same game; any other game does not.
#[test]
fn the_museum_knows_whether_it_has_something_for_the_selected_game() {
    let rows = [found(4, "snes", "Moss Kingdom (World).sfc")];
    assert!(has_row(&rows, 4, "snes", "Moss Kingdom (World).sfc"));
    assert!(has_row(&rows, 9, "snes", "Moss Kingdom (World)"));
    assert!(!has_row(&rows, 9, "megadrive", "Moss Kingdom (World)"));
    assert!(!has_row(&rows, 9, "snes", "Tin Robot Parade (Europe)"));
    assert!(!has_row(&[], 4, "snes", "Moss Kingdom (World).sfc"));
}
