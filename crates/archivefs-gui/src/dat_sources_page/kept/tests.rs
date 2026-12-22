use super::*;
use std::time::{Duration, Instant};

/// A page with a long list, whose files have been looked at.
fn long_page(root: &Path) -> DatSourcesPageState {
    let mut list = DatSourceRegistry::default();
    for number in 0..260 {
        let path = root.join(format!("{number}.dat"));
        std::fs::write(&path, "<datafile/>").unwrap();
        let name = format!("list-{number}");
        list.add(DatSourceEntry::new(
            name.clone(),
            name,
            path,
            DatSourceKind::File,
        ))
        .unwrap();
    }
    let config = root.join("dat_sources.toml");
    archivefs_core::dat::sources::config::save_dat_sources_config_to(&config, &list.to_config())
        .unwrap();
    let mut page = DatSourcesPageState::load_with_transaction_dir(
        config,
        Vec::new(),
        TrustedRoots::none(),
        root.join("journal"),
    );
    let begun = Instant::now();
    loop {
        let looking = frame(&mut page);
        if !looking
            && !page.is_busy()
            && page.catalogue_check.is_none()
            && page.status_counts.settled()
        {
            return page;
        }
        assert!(begun.elapsed().as_secs() < 30, "never settled");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// What the window does for one picture.
fn frame(page: &mut DatSourcesPageState) -> bool {
    let changed = page.poll();
    let also = page.managed_state_files();
    let looking = page
        .file_looks
        .poll(&page.storage, &page.draft, also, changed);
    let view = page.lend_view(None);
    page.give_back(view);
    looking
}

fn made(page: &DatSourcesPageState) -> usize {
    page.keeper.borrow().made
}

#[test]
fn nothing_is_worked_out_again_while_nothing_changes() {
    let folder = tempfile::tempdir().unwrap();
    let mut page = long_page(folder.path());
    let before = made(&page);
    for _ in 0..200 {
        frame(&mut page);
    }
    assert_eq!(made(&page), before);
}

#[test]
fn every_change_is_shown_in_the_next_picture() {
    let folder = tempfile::tempdir().unwrap();
    let mut page = long_page(folder.path());
    let row = |page: &DatSourcesPageState, id: &str| {
        let kept = page.lend_view(None);
        let row = kept.rows.iter().find(|row| row.id == id).cloned();
        assert_eq!(kept, page.view_of(page.make_kept(), None));
        page.give_back(kept);
        row
    };
    assert!(row(&page, "list-7").unwrap().enabled);

    page.draft.get_mut("list-7").unwrap().enabled = false;
    let changed = row(&page, "list-7").unwrap();
    assert!(!changed.enabled && changed.changed);
    assert!(page.lend_view(None).dirty);

    page.draft = page.saved.clone();
    assert!(row(&page, "list-7").unwrap().enabled);
    assert!(!page.lend_view(None).dirty);

    page.validated_awaiting_audit.insert("list-8".into());
    page.policy_scope = Some("PS2".into());
    page.load_error = Some("denied".into());
    row(&page, "list-8").unwrap();

    page.draft.remove("list-7");
    assert_eq!(row(&page, "list-7"), None);
}

#[test]
fn a_file_that_goes_away_is_noticed() {
    let folder = tempfile::tempdir().unwrap();
    let mut page = long_page(folder.path());
    let (before, made_before) = (page.file_looks.changes(), made(&page));
    std::fs::remove_file(folder.path().join("7.dat")).unwrap();
    let begun = Instant::now();
    while page.file_looks.changes() == before {
        frame(&mut page);
        assert!(begun.elapsed().as_secs() < 30, "never noticed");
        std::thread::sleep(Duration::from_millis(20));
    }
    frame(&mut page);
    assert_eq!(made(&page), made_before + 1);
}
