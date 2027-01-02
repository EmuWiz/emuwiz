//! What followed each rename is read beside the window. Made-up records only.

use super::*;
use crate::gui_v2::history_view::tests::{item, tx};
use archivefs_core::dat::rename_apply::model::{EntryState, TransactionState};
use archivefs_core::dat::rom_organisation::playlist_follow::{FollowKind, record_event};
use archivefs_core::retroarch_playlist_relink::RelinkReport;

fn renamed(id: &str) -> RenameTransaction {
    tx(
        id,
        TransactionState::Applied,
        vec![item("/g/Old.nes", "/g/New.nes", EntryState::Applied)],
    )
}

fn listed(renames: &[RenameTransaction]) -> Vec<HistoryEntry> {
    renames
        .iter()
        .map(|one| HistoryEntry::from_transaction(one, Source::CanonicalOrganisation, None))
        .collect()
}

fn follow(journals: &Path, id: &str) {
    let moves = BTreeMap::from([(PathBuf::from("/g/Old.nes"), PathBuf::from("/g/New.nes"))]);
    let report = RelinkReport {
        items: 1,
        rewritten: vec![(PathBuf::from("/ra/NES.lpl"), PathBuf::from("/ra/NES.lpl.b"))],
        ..RelinkReport::default()
    };
    assert_eq!(
        record_event(journals, &[id], FollowKind::Follow, &moves, &report),
        None
    );
}

fn until_read(records: &mut HistoryFollow, entries: &mut [HistoryEntry]) {
    let context = egui::Context::default();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while records.reading() {
        assert!(std::time::Instant::now() < end, "never finished");
        records.poll(&context, entries);
        std::thread::sleep(std::time::Duration::from_millis(2));
    }
    assert!(!records.failed);
}

/// The window froze while hundreds of megabytes of these records were read
/// (found 2027-01-02): the list stands first, and a library read again reads only
/// what changed.
#[test]
fn what_followed_is_added_later_and_only_changed_records_are_read_again() {
    let temp = tempfile::tempdir().unwrap();
    let journals = temp.path().join("rename-transactions");
    std::fs::create_dir_all(&journals).unwrap();
    let renames = [renamed("one"), renamed("two")];
    follow(&journals, "one");
    follow(&journals, "two");
    let cheats = playlist_follow::record_folder(&journals).join("one.by-name");
    std::fs::write(
        &cheats,
        r#"{"games":{},"moved":[["/c/Old.cht","/c/New.cht"]],"left":[]}"#,
    )
    .unwrap();

    let mut records = HistoryFollow::default();
    let mut entries = listed(&renames);
    records.list_changed(&mut entries, &renames, &journals);
    assert!(records.reading(), "says that it still reads");
    assert!(entries.iter().all(|entry| entry.playlists.is_none()));
    until_read(&mut records, &mut entries);
    assert!(entries.iter().all(|entry| entry.playlists.is_some()));
    // A rename's row says what became of its cheat files.
    let said = entries[0].by_name.as_deref().unwrap_or_default();
    assert!(said.contains("was renamed with its game"), "{said}");
    assert_eq!(entries[1].by_name, None);

    // The library is read again after one record changed.
    follow(&journals, "two");
    let before = entries;
    let mut entries = listed(&renames);
    records.list_changed(&mut entries, &renames, &journals);
    assert!(entries[0].playlists.is_some(), "what is known stays shown");
    until_read(&mut records, &mut entries);
    let same = |at: usize| {
        Arc::ptr_eq(
            before[at].playlists.as_ref().unwrap(),
            entries[at].playlists.as_ref().unwrap(),
        )
    };
    assert!(same(0), "the unchanged record was not read again");
    assert!(!same(1));
    let events = |entry: &HistoryEntry| {
        entry
            .playlists
            .as_deref()
            .unwrap()
            .as_ref()
            .unwrap()
            .events
            .len()
    };
    assert_eq!((events(&before[1]), events(&entries[1])), (1, 2));
}

#[test]
fn a_list_made_again_while_reading_starts_no_second_reader_and_is_read_after_it() {
    let temp = tempfile::tempdir().unwrap();
    let journals = temp.path().join("rename-transactions");
    std::fs::create_dir_all(&journals).unwrap();
    let renames = [renamed("one"), renamed("two")];
    follow(&journals, "one");
    follow(&journals, "two");
    let context = egui::Context::default();

    let mut records = HistoryFollow::default();
    let mut entries = listed(&renames[..1]);
    // A reader that has not answered yet.
    let (answer, waiting) = channel();
    records.job = Some(waiting);
    records.list_changed(&mut entries, &renames[..1], &journals);
    let mut entries = listed(&renames);
    records.list_changed(&mut entries, &renames, &journals);
    records.poll(&context, &mut entries);
    assert!(records.wanted.is_some(), "waits for the first reader");
    answer.send(Records::new()).unwrap();
    until_read(&mut records, &mut entries);
    assert!(entries.iter().all(|entry| entry.playlists.is_some()));
}

/// A reader that ends without an answer leaves no spinner and no held Undo.
#[test]
fn a_reader_that_ends_without_an_answer_is_said() {
    let mut records = HistoryFollow::default();
    let (answer, waiting) = channel::<Records>();
    records.job = Some(waiting);
    drop(answer);
    records.poll(&egui::Context::default(), &mut []);
    assert!(!records.reading() && records.failed);
}
