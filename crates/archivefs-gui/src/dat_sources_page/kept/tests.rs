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
    page.poll();
    let view = page.lend_view(None);
    page.give_back(view);
    page.file_looks.is_looking()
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

    page.draft.remove("list-7");
    assert_eq!(row(&page, "list-7"), None);
}

/// Changes one thing the page is made of. It must be seen, and be what working
/// everything out again would show.
fn changes(
    page: &mut DatSourcesPageState,
    what: &str,
    change: impl FnOnce(&mut DatSourcesPageState),
) {
    let shown = |page: &DatSourcesPageState| {
        let kept = page.take_kept();
        page.keep(kept.clone());
        kept
    };
    let before = shown(page);
    change(page);
    let after = shown(page);
    assert!(before != after, "{what}: nothing changed on the page");
    assert!(
        after == page.make_kept(),
        "{what}: the page shows the old state"
    );
}

fn report(id: &str) -> DatValidationReport {
    DatValidationReport {
        source_id: id.into(),
        path: format!("/{id}.dat"),
        kind: "DAT file",
        state: DatHealthState::Valid,
        files: Vec::new(),
        duplicate_identities: Vec::new(),
        skipped: Vec::new(),
        truncated: true,
        total_dat_files: None,
        summary: "1 entry".into(),
        entry_count: 1,
        rom_count: 1,
        formats: Vec::new(),
        path_refusal: None,
        parsed_observation: None,
        comparable_checksums: None,
    }
}

#[test]
fn every_single_input_is_shown_when_it_changes() {
    let folder = tempfile::tempdir().unwrap();
    let mut page = long_page(folder.path());
    let page = &mut page;
    let ps2 = archivefs_core::canonical_platform_for_alias("PS2").unwrap();
    let bios = ManagedDatSourceDescriptor::redump_bios(RedumpBiosSystem::PlayStation)
        .unwrap()
        .source_id()
        .clone();

    changes(page, "import", |page| {
        let path = folder.path().join("new.dat");
        std::fs::write(&path, "<datafile/>").unwrap();
        let new = DatSourceEntry::new("new".into(), "New".into(), path, DatSourceKind::File);
        page.draft.add(new).unwrap();
    });
    changes(page, "system", |page| {
        page.draft.get_mut("list-1").unwrap().platform = Some(ps2.into());
    });
    changes(page, "scope of the policy", |page| {
        page.policy_scope = Some(ps2.into());
    });
    changes(page, "result of a check in the list", |page| {
        let health = &mut page.draft.get_mut("list-2").unwrap().health;
        health.state = Some(DatHealthState::Valid);
        health.last_validated_unix_seconds = Some(1);
    });
    changes(page, "check finished", |page| {
        page.validated_awaiting_audit.insert("list-2".into());
    });
    changes(page, "report of a check", |page| {
        page.validations.insert("list-2".into(), report("list-2"));
    });
    changes(page, "warnings of a check", |page| {
        page.diagnostic_groups.insert(
            "list-2".into(),
            vec![DiagnosticGroupView {
                severity: DiagnosticSeverity::Warning,
                code: "odd",
                message: "odd".into(),
                occurrence_count: 1,
                affected_file_count: 1,
                occurrences: Vec::new(),
                occurrences_truncated: false,
                id: "odd".into(),
            }],
        );
    });
    changes(page, "coverage", |page| {
        page.coverage_cache.insert(
            "list-3".into(),
            CoverageCacheEntry {
                result: Err("unreadable".into()),
                missing_names: Vec::new(),
                missing_next_offset: 0,
                missing_has_more: false,
            },
        );
    });
    changes(page, "managed catalogue configured", |page| {
        page.managed_sources
            .add_mame_software_list("gamecom", ManagedDatUpdatePolicy::Manual)
            .unwrap();
    });
    changes(page, "managed status", |page| {
        page.managed_statuses
            .insert(managed_source_key(&bios), ManagedDatStatusView::Offline);
    });
    changes(page, "managed job", |page| {
        page.managed_job = Some(RunningManagedDatJob {
            source_id: bios.clone(),
            messages: std::sync::mpsc::channel().1,
        });
    });
    changes(page, "managed job ended", |page| page.managed_job = None);
    changes(page, "check or audit running", |page| {
        page.job = Some(RunningJob {
            kind: JobKind::Audit,
            source_id: "list-4".into(),
            cancel: Arc::default(),
            cancel_requested: false,
            messages: std::sync::mpsc::channel().1,
            latest: String::new(),
            started_at: Instant::now(),
            audit_progress: None,
            platform_display: None,
            bulk: None,
        });
    });
    changes(page, "check or audit ended", |page| page.job = None);
    changes(page, "replacement being read", |page| {
        page.mame_replacement_job = Some(RunningMameReplacementJob {
            source_id: "list-5".into(),
            messages: std::sync::mpsc::channel().1,
        });
    });
    changes(page, "replacement found", |page| {
        page.mame_replacement_candidate = Some(MameReplacementCandidate {
            source_id: "list-5".into(),
            path: folder.path().join("mame.dat"),
            file_name: "mame.dat".into(),
            size_bytes: None,
            ecosystem: None,
            version: None,
            sha256: None,
            validation_error: None,
            health: None,
        });
    });
    changes(page, "message", |page| {
        page.recognition_message = Some(Ok("done".into()));
    });
    changes(page, "all checks finished", |page| {
        page.recognition_checks_finished += 1;
    });
    changes(page, "saved", |page| page.saved = page.draft.clone());
    changes(page, "settings unreadable", |page| {
        page.load_error = Some("denied".into());
    });
}

/// Two inputs that show nothing by themselves in a list without catalogues of
/// theirs: each alone must have the page worked out again, once.
#[test]
fn a_new_no_intro_report_and_another_tosec_release_work_the_page_out_again() {
    use archivefs_core::identity_source::no_intro::report_no_intro_lifecycle;
    let folder = tempfile::tempdir().unwrap();
    let mut page = long_page(folder.path());
    let again = |page: &DatSourcesPageState| {
        let before = made(page);
        for _ in 0..2 {
            page.give_back(page.lend_view(None));
        }
        made(page) - before
    };
    assert_eq!(again(&page), 0);
    page.no_intro_status = Some(Arc::new(report_no_intro_lifecycle(&[])));
    assert_eq!(again(&page), 1, "a first No-Intro report");
    page.no_intro_status = Some(Arc::new(report_no_intro_lifecycle(&[])));
    assert_eq!(again(&page), 1, "a new No-Intro report");
    page.no_intro_status = None;
    assert_eq!(again(&page), 1, "no No-Intro report");
    page.tosec_managed_view.active_sha256 = Some("a".into());
    assert_eq!(again(&page), 1, "another TOSEC pack");
    page.tosec_managed_view.active_release = Some("2025-01-01".into());
    assert_eq!(again(&page), 1, "the name of its release");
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
