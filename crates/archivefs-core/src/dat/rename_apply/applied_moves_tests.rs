use super::super::journal::{remove_journal, write_journal};
use super::*;

struct Lib {
    _temp: tempfile::TempDir,
    base: PathBuf,
    journals: PathBuf,
}

impl Lib {
    fn new() -> Self {
        crate::test_environment::isolate_test_data();
        let temp = tempfile::tempdir().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        for folder in ["a", "b", "c"] {
            std::fs::create_dir(base.join(folder)).unwrap();
        }
        Self {
            journals: base.join("journals"),
            _temp: temp,
            base,
        }
    }
    fn journal(&self, id: &str, from: &str, to: &str, state: &str) -> RenameTransaction {
        serde_json::from_value(serde_json::json!({
            "transaction_id": id, "plan_generation": 0, "created_at_unix": 1,
            "source_scan_root": self.base, "state": "applied",
            "entries": [{
                "source_path": self.base.join(from), "destination_path": self.base.join(to),
                "original_basename": "x", "proposed_basename": "y",
                "identity": {"size_bytes": 1, "modified_unix": 1, "kind": "regular_file"},
                "state": state
            }]
        }))
        .unwrap()
    }
    fn write(&self, journal: &RenameTransaction) {
        write_journal(&self.journals, journal).unwrap();
    }
    fn a_move(&self, from: &str, to: &str) -> (PathBuf, PathBuf) {
        (self.base.join(from), self.base.join(to))
    }
    /// The answer, and how many journals were read for it.
    fn ask(&self) -> (Moves, usize) {
        JOURNALS_READ.with(|count| count.set(0));
        let moves = applied_moves(&self.journals);
        (moves, JOURNALS_READ.with(std::cell::Cell::get))
    }
}

#[test]
fn only_a_changed_journal_is_read_again() {
    let lib = Lib::new();
    assert_eq!(lib.ask(), (Vec::new(), 0), "no history yet");
    lib.write(&lib.journal("1-0", "a/one", "b/one", "applied"));
    lib.write(&lib.journal("2-0", "a/two", "b/two", "applied"));
    let (one, two) = (lib.a_move("a/one", "b/one"), lib.a_move("a/two", "b/two"));
    let both = vec![one.clone(), two.clone()];
    assert_eq!(lib.ask(), (both.clone(), 2));
    assert_eq!(lib.ask(), (both.clone(), 0));

    // A new rename, and then its Undo.
    lib.write(&lib.journal("3-0", "b/two", "c/two", "applied"));
    let mut all = both.clone();
    all.push(lib.a_move("b/two", "c/two"));
    assert_eq!(lib.ask(), (all, 1));
    lib.write(&lib.journal("3-0", "b/two", "c/two", "rolled_back"));
    assert_eq!(lib.ask(), (both, 1));

    // One taken out of History is no longer known.
    remove_journal(&lib.journals, "1-0").unwrap();
    assert_eq!(lib.ask(), (vec![two], 0));
    lib.write(&lib.journal("4-0", "a/one", "b/one", "applied"));
    assert_eq!(lib.ask().0.last(), Some(&one));
}

/// What is remembered is what the journal says, never where its folders are:
/// a folder that is a link to elsewhere now takes its journal out, and back.
#[cfg(unix)]
#[test]
fn a_redirected_folder_is_noticed_without_reading_the_journal() {
    let lib = Lib::new();
    lib.write(&lib.journal("1-0", "a/one", "b/one", "applied"));
    let known = vec![lib.a_move("a/one", "b/one")];
    assert_eq!(lib.ask(), (known.clone(), 1));
    let (folder, aside) = (lib.base.join("b"), lib.base.join("aside"));
    std::fs::rename(&folder, &aside).unwrap();
    assert_eq!(lib.ask(), (known.clone(), 0), "away is not redirected");
    std::os::unix::fs::symlink(&aside, &folder).unwrap();
    assert_eq!(lib.ask(), (Vec::new(), 0));
    assert!(list_journals(&lib.journals).0.is_empty(), "as a fresh read");
    std::fs::remove_file(&folder).unwrap();
    std::fs::rename(&aside, &folder).unwrap();
    assert_eq!(lib.ask(), (known, 0));
}

#[test]
fn a_damaged_journal_is_left_out_and_looked_at_every_time() {
    let lib = Lib::new();
    lib.write(&lib.journal("1-0", "a/one", "b/one", "applied"));
    std::fs::write(lib.journals.join("2-0.json"), "not a journal").unwrap();
    let known = vec![lib.a_move("a/one", "b/one")];
    assert_eq!(lib.ask(), (known.clone(), 2));
    assert_eq!(lib.ask(), (known, 1));
}

/// One look asks for the history many times: it is read once, and what comes
/// after that look is read anew.
#[test]
fn one_operation_reads_the_history_once() {
    let lib = Lib::new();
    lib.write(&lib.journal("1-0", "a/one", "b/one", "applied"));
    let one = vec![lib.a_move("a/one", "b/one")];
    let whole = ReadOnce::start();
    assert_eq!(lib.ask(), (one.clone(), 1));
    lib.write(&lib.journal("2-0", "a/two", "b/two", "applied"));
    drop(ReadOnce::start());
    assert_eq!(lib.ask(), (one, 0), "one inside another ends nothing");
    drop(whole);
    assert_eq!(lib.ask().0.len(), 2);
}

#[test]
fn moves_come_in_the_order_of_their_times_not_of_their_names() {
    let lib = Lib::new();
    let mut later = lib.journal("1-0", "a/one", "b/one", "applied");
    later.created_at_unix = 20;
    let mut earlier = lib.journal("2-0", "b/one", "c/one", "applied");
    earlier.created_at_unix = 10;
    lib.write(&later);
    lib.write(&earlier);
    assert_eq!(
        applied_moves_in_order(std::slice::from_ref(&lib.journals)),
        vec![lib.a_move("b/one", "c/one"), lib.a_move("a/one", "b/one")]
    );
}
