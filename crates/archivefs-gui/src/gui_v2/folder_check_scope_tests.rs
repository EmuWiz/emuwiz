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
