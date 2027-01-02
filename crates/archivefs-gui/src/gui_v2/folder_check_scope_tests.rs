//! The Organise Library page says which records it looks at and why each of
//! the others is left out; the reasons always add up to the records.

use super::folder_check::{candidates_of, scope_of};
use super::library::Library;
use super::tests::archive;

#[test]
fn every_record_is_in_exactly_one_part_and_the_checked_part_is_what_is_read() {
    let mut chosen = archive(3, "Chosen", Some("NES"));
    chosen.platform_source = Some("manual".into());
    // The shared fixture marks every system as chosen by hand; only one is.
    let mut rows = vec![
        archive(1, "Cartridge", Some("NES")),
        archive(2, "No system", None),
        chosen,
        archive(4, "Hard disk", Some("ZX Spectrum")),
    ];
    for row in &mut rows {
        if row.id != 3 {
            row.platform_source = None;
        }
    }
    let library = Library::new(rows);
    let scope = scope_of(&library.games, 5, 7);
    assert_eq!(scope.records, library.games.len() + 5 + 7);
    assert_eq!(scope.accounted(), scope.records);
    assert_eq!(scope.chosen_by_hand, 1);
    assert_eq!(scope.other_systems, 1);
    assert_eq!(scope.older_versions, 5);
    assert_eq!(scope.removed_locations, 7);
    // The explanation describes exactly the games the check reads.
    assert_eq!(scope.checked, candidates_of(&library.games).len());
    assert_eq!(scope.checked, 2);
    let text = scope.text();
    assert!(text.contains("Of 16 library records"), "{text}");
}

/// Organise Library counts its scope on the window thread when it opens:
/// each system name is looked up once per pass, never once per game (that
/// held the window for most of a second on a 147,000-game library), and the
/// counts are the same as judging every game on its own.
#[test]
fn the_scope_looks_each_system_name_up_once_and_counts_the_same() {
    use super::folder_check::{Judge, scope_judged};
    let names = [
        Some("NES"),
        Some("Nintendo - Super Nintendo"),
        Some("ZX Spectrum"),
        None,
    ];
    let rows: Vec<_> = (0..2000)
        .map(|id| {
            let mut row = archive(id, &format!("Game {id}"), names[id as usize % names.len()]);
            row.platform_source = None;
            row
        })
        .collect();
    let library = Library::new(rows);
    let mut judge = Judge::new();
    let scope = scope_judged(&library.games, 0, 0, &mut judge);
    let distinct: std::collections::HashSet<&str> = library
        .games
        .iter()
        .map(|game| game.platform.as_str())
        .collect();
    assert_eq!(judge.lookups(), distinct.len());
    // The same counts as judging each game on its own.
    let cartridge = archivefs_core::folder_platform_check::cartridge_platforms();
    let other = library
        .games
        .iter()
        .filter(|game| {
            archivefs_core::canonical_platform_for_alias(&game.platform)
                .is_some_and(|system| !cartridge.contains(&system))
        })
        .count();
    assert_eq!(scope.other_systems, other);
    assert_eq!(scope.checked, library.games.len() - other);
    assert_eq!(scope.checked, candidates_of(&library.games).len());
}

/// Reading games on network and archive-mounted storage in the background is
/// the person's own standing choice: off until they switch it on, kept across
/// restarts, and its wording never promises a match.
#[test]
fn background_reading_of_remote_storage_is_off_until_chosen_and_is_remembered() {
    use super::auto_identify::{State, remote_offer_text};
    assert!(!State::default().include_remote);
    let preferences = super::backend::Preferences::default();
    assert!(!preferences.auto_identify_remote);
    let saved = serde_json::to_string(&preferences).unwrap();
    assert!(
        !saved.contains("auto_identify_remote"),
        "default not written"
    );
    let on = super::backend::Preferences {
        auto_identify_remote: true,
        ..preferences
    };
    let round: super::backend::Preferences =
        serde_json::from_str(&serde_json::to_string(&on).unwrap()).unwrap();
    assert!(round.auto_identify_remote);
    let text = remote_offer_text(12, true);
    assert!(text.contains("never made verified"), "{text}");
    assert!(remote_offer_text(12, false).contains("only read when you ask"));
}

/// A check of the whole library is in the settings only while it runs. A
/// version that does not know a setting opens the file all the same and keeps
/// the settings it knows: this type refuses no unknown one.
#[test]
fn a_whole_library_check_is_kept_only_while_it_runs_and_unknown_settings_are_no_error() {
    use super::backend::Preferences;
    let none = serde_json::to_string(&Preferences::default()).unwrap();
    assert!(!none.contains("identify_whole_library"), "{none}");
    let running = Preferences {
        identify_whole_library: true,
        identify_whole_library_local_only: true,
        welcome_dismissed: true,
        ..Default::default()
    };
    let saved = serde_json::to_string(&running).unwrap();
    let round: Preferences = serde_json::from_str(&saved).unwrap();
    assert!(round.identify_whole_library && round.identify_whole_library_local_only);
    let unknown = saved.replace("identify_whole_library", "a_later_setting");
    let older: Preferences = serde_json::from_str(&unknown).unwrap();
    assert!(older.welcome_dismissed && !older.identify_whole_library);
}

/// Games in local archive collections are read in the background unless the
/// person switched that off; the choice is kept across restarts, only a
/// change from the default is written, and switching it drops plans made
/// with the other choice.
#[test]
fn local_archive_collections_are_read_until_switched_off_and_the_choice_is_kept() {
    use super::auto_identify::{LOCAL_ARCHIVES_TOGGLE, State};
    assert!(State::default().include_local_archives);
    let preferences = super::backend::Preferences::default();
    assert!(preferences.auto_identify_local_archives);
    let saved = serde_json::to_string(&preferences).unwrap();
    assert!(
        !saved.contains("auto_identify_local_archives"),
        "default not written"
    );
    let older: super::backend::Preferences = serde_json::from_str("{}").unwrap();
    assert!(older.auto_identify_local_archives, "absent means on");
    let off = super::backend::Preferences {
        auto_identify_local_archives: false,
        ..preferences
    };
    let round: super::backend::Preferences =
        serde_json::from_str(&serde_json::to_string(&off).unwrap()).unwrap();
    assert!(!round.auto_identify_local_archives);
    let mut state = State::default();
    let now = std::time::Instant::now();
    state.set_include_local_archives(false, now);
    assert!(!state.include_local_archives);
    state.set_include_local_archives(true, now);
    assert!(state.include_local_archives);
    assert_eq!(
        LOCAL_ARCHIVES_TOGGLE,
        "Include games in local archive collections in background identification"
    );
}

/// The click on "Identify my games" builds the list to read on the window
/// thread; for a 60,000-game library that must stay far under the owner's
/// one-second limit (r8 froze 7.3 s on 32,522 records, mostly copying them).
#[test]
fn listing_what_to_identify_stays_fast_on_a_large_library() {
    let rows: Vec<_> = (0..60_000)
        .map(|id| {
            let mut row = archive(id, &format!("Game {id}"), Some("NES"));
            row.platform_source = None;
            row
        })
        .collect();
    let library = Library::new(rows);
    let started = std::time::Instant::now();
    let listed = candidates_of(&library.games);
    let took = started.elapsed();
    assert_eq!(listed.len(), 60_000);
    assert!(took < std::time::Duration::from_secs(1), "took {took:?}");
}
