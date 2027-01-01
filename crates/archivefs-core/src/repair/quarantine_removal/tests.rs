use super::*;
use crate::dat::rename_apply::{journal::read_journal, rollback_transaction, write_journal};
use crate::repair::{
    KEPT_COPY_KEY, KeeperEvidence, apply_quarantine_transaction, build_quarantine_transaction,
    plan_duplicate_quarantine, rollback_quarantine_transaction,
};

struct Aside {
    dir: tempfile::TempDir,
    receipt: RenameTransaction,
    kept: PathBuf,
}

impl Aside {
    /// Three identical copies, two of them moved into quarantine.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let journals = root.join("journal");
        std::fs::create_dir_all(&journals).unwrap();
        let paths = ["a/Game.gb", "b/Game.gb", "c/Game.gb"].map(|name| {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, vec![7_u8; 9000]).unwrap();
            path
        });
        let evidence: Vec<KeeperEvidence> = paths
            .iter()
            .enumerate()
            .map(|(index, path)| KeeperEvidence {
                path: path.clone(),
                already_canonical: index == 0,
                verified_confident: index == 0,
                dat_source_id: None,
                dat_source_display: None,
                game_name: None,
                rom_name: None,
                verdict_label: None,
            })
            .collect();
        let trusted = TrustedRoots::from_paths([root]);
        let mut cache = DuplicateHashCache::new();
        let plan = plan_duplicate_quarantine(&evidence, root, &trusted, &mut cache, None).unwrap();
        let mut receipt = build_quarantine_transaction(
            &plan.proposals,
            &paths[0],
            root,
            1,
            &mut cache,
            &trusted,
            None,
        )
        .unwrap();
        for entry in &mut receipt.entries {
            entry.unknown.insert(
                KEPT_COPY_KEY.into(),
                paths[0].to_string_lossy().into_owned().into(),
            );
        }
        let receipt = apply_quarantine_transaction(
            &mut receipt,
            &paths[0],
            root,
            1,
            trusted,
            &journals,
            &AtomicBool::new(false),
            &mut cache,
        )
        .unwrap()
        .transaction;
        assert_eq!(receipt.entries.len(), 2);
        let [kept, ..] = paths;
        Self { dir, receipt, kept }
    }
    fn journals(&self) -> PathBuf {
        self.dir.path().join("journal")
    }
    fn at(&self, index: usize) -> PathBuf {
        self.receipt.entries[index].destination_path.clone()
    }
    fn remove(&mut self, only: &[PathBuf]) -> Result<RemovalOutcome, String> {
        let root = self.dir.path().to_path_buf();
        remove_from_quarantine(
            &mut self.receipt,
            &root.join("journal"),
            &root,
            &only.iter().cloned().collect(),
            &TrustedRoots::from_paths([&root]),
            &AtomicBool::new(false),
        )
    }
    fn on_disk(&self) -> RenameTransaction {
        let journals = self.journals();
        let id = &self.receipt.transaction_id;
        read_journal(&crate::dat::rename_apply::journal::journal_path(&journals, id).unwrap())
            .unwrap()
    }
}

#[test]
fn only_the_named_file_goes_and_the_other_can_still_be_put_back() {
    let mut aside = Aside::new();
    let (gone, stays) = (aside.at(0), aside.at(1));
    let outcome = aside.remove(std::slice::from_ref(&gone)).unwrap();
    assert_eq!(outcome.removed, [gone.clone()]);
    assert!(outcome.refused.is_empty() && outcome.freed >= 9000);
    assert!(!gone.exists() && stays.exists() && aside.kept.exists());
    let recorded = aside.on_disk();
    assert_eq!(removed_for_good(&recorded.entries[0]), Some(outcome.freed));
    assert_eq!(removed_for_good(&recorded.entries[1]), None);

    // What an older EmuWiz runs: the ordinary Undo, which knows no such mark.
    let (older, home_older) = (
        aside.dir.path().join("older"),
        aside.receipt.entries[1].source_path.clone(),
    );
    std::fs::create_dir(&older).unwrap();
    let mut as_older = recorded.clone();
    as_older.entries[0].unknown.remove(REMOVED_KEY);
    write_journal(&older, &as_older).unwrap();
    let back = rollback_transaction(&mut as_older, &older, &AtomicBool::new(false)).unwrap();
    assert!(back.result.failed().is_empty() && home_older.exists());
    std::fs::rename(&home_older, &stays).unwrap();

    let home = aside.receipt.entries[1].source_path.clone();
    let journals = aside.journals();
    let undone = rollback_quarantine_transaction(
        &mut aside.receipt,
        &journals,
        &AtomicBool::new(false),
        aside.dir.path(),
    )
    .unwrap();
    assert!(undone.rollback.result.failed().is_empty());
    assert!(home.exists() && !stays.exists());
    assert_eq!(
        removed_for_good(&aside.on_disk().entries[0]),
        Some(outcome.freed)
    );
    // Repair History then asks for nothing more about this receipt.
    let settled = aside.on_disk();
    assert!(crate::dat::rename_apply::classify_recovery_cleanup(&settled).is_stale());
    assert!(crate::repair::reverify_transaction(&settled).is_empty());
    // Asked for again, there is nothing left to do.
    assert!(aside.remove(&[gone]).unwrap().removed.is_empty());
}

#[test]
fn nothing_goes_without_an_identical_kept_copy_or_for_another_file() {
    // The kept copy is gone.
    let mut aside = Aside::new();
    let path = aside.at(0);
    std::fs::rename(&aside.kept, aside.dir.path().join("moved.gb")).unwrap();
    let outcome = aside.remove(std::slice::from_ref(&path)).unwrap();
    assert_eq!(outcome.refused.len(), 1);
    assert!(path.exists() && outcome.removed.is_empty());
    // It is back, with other contents.
    std::fs::write(&aside.kept, vec![8_u8; 9000]).unwrap();
    let outcome = aside.remove(std::slice::from_ref(&path)).unwrap();
    assert_eq!(outcome.refused.len(), 1);
    assert!(path.exists());
    // The kept name now leads to the quarantined file itself.
    std::fs::remove_file(&aside.kept).unwrap();
    std::fs::hard_link(&path, &aside.kept).unwrap();
    assert_eq!(
        aside
            .remove(std::slice::from_ref(&path))
            .unwrap()
            .refused
            .len(),
        1
    );
    assert!(path.exists());

    // Another file, with the same contents, lies where ours did.
    let mut aside = Aside::new();
    let path = aside.at(0);
    std::fs::remove_file(&path).unwrap();
    std::fs::write(&path, vec![7_u8; 9000]).unwrap();
    assert_eq!(
        aside
            .remove(std::slice::from_ref(&path))
            .unwrap()
            .refused
            .len(),
        1
    );
    assert!(path.exists());
    assert_eq!(removed_for_good(&aside.on_disk().entries[0]), None);
}

#[test]
fn a_second_name_of_the_file_means_no_space_is_freed() {
    let mut aside = Aside::new();
    let path = aside.at(0);
    std::fs::hard_link(&path, aside.dir.path().join("another name.gb")).unwrap();
    let outcome = aside.remove(&[path]).unwrap();
    assert_eq!((outcome.removed.len(), outcome.freed), (1, 0));
}

#[test]
fn a_run_cut_off_between_record_and_removal_is_settled_from_the_disk() {
    let mut aside = Aside::new();
    let (gone, stays) = (aside.at(0), aside.at(1));
    let journals = aside.journals();
    let mut journal = VerifiedJournal::open(&mut aside.receipt, &journals).unwrap();
    for entry in &mut aside.receipt.entries {
        mark(entry, 12288, false);
    }
    journal.save(&mut aside.receipt).unwrap();
    drop(journal);
    std::fs::remove_file(&gone).unwrap();
    // Undo settles it too, and the file that is still there goes back.
    let home = aside.receipt.entries[1].source_path.clone();
    let undone = rollback_quarantine_transaction(
        &mut aside.receipt,
        &journals,
        &AtomicBool::new(false),
        aside.dir.path(),
    )
    .unwrap();
    assert!(undone.rollback.result.failed().is_empty());
    assert!(home.exists() && !stays.exists());
    let recorded = aside.on_disk();
    assert_eq!(removed_for_good(&recorded.entries[0]), Some(12288));
    assert!(!recorded.entries[1].unknown.contains_key(REMOVED_KEY));
}

#[test]
fn a_cut_off_run_is_settled_and_counted_once() {
    let mut aside = Aside::new();
    let gone = aside.at(0);
    let journals = aside.journals();
    assert_eq!(settle_cut_off(&mut aside.receipt, &journals), Ok(None));
    let mut journal = VerifiedJournal::open(&mut aside.receipt, &journals).unwrap();
    for entry in &mut aside.receipt.entries {
        mark(entry, 12288, false);
    }
    journal.save(&mut aside.receipt).unwrap();
    drop(journal);
    std::fs::remove_file(&gone).unwrap();
    assert_eq!(
        settle_cut_off(&mut aside.receipt, &journals),
        Ok(Some((1, 1)))
    );
    let recorded = aside.on_disk();
    assert_eq!(removed_for_good(&recorded.entries[0]), Some(12288));
    assert!(!recorded.entries[1].unknown.contains_key(REMOVED_KEY));
    assert_eq!(settle_cut_off(&mut aside.receipt, &journals), Ok(None));
}
