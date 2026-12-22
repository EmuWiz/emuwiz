use super::*;

fn page(root: &Path) -> DatSourcesPageState {
    let journal = root.join("journal");
    std::fs::create_dir_all(&journal).unwrap();
    DatSourcesPageState::load_with_transaction_dir(
        root.join("dat_sources.toml"),
        Vec::new(),
        TrustedRoots::none(),
        journal,
    )
}

#[test]
fn a_failed_download_link_reads_as_plain_english_with_retry_and_import() {
    let (text, failed) = plain_result(&Ok(ManagedDatUpdateOutcome::Failed {
        kind: ManagedDatUpdateFailureKind::InvalidResponse,
        detail: "the Redump download page does not list a BIOS catalogue for Microsoft Xbox".into(),
    }));
    assert!(failed);
    assert!(text.contains("Retry"), "{text}");
    assert!(text.contains("Import"), "{text}");
    assert!(text.contains("current copy was kept"), "{text}");
    assert!(!text.contains("InvalidResponse"));
}

#[test]
fn successes_are_not_failures() {
    for outcome in [
        ManagedDatUpdateOutcome::UpToDate {
            upstream_revision: None,
        },
        ManagedDatUpdateOutcome::Updated {
            upstream_revision: "2026-12-01".into(),
            sha256: "a".repeat(64),
        },
    ] {
        assert!(!plain_result(&Ok(outcome)).1);
    }
    assert!(plain_result(&Ok(ManagedDatUpdateOutcome::Offline)).1);
}

#[test]
fn the_weekly_switch_and_counts_cover_every_configured_source() {
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    page.managed_sources
        .add_redump_bios(
            archivefs_core::dat::updates::RedumpBiosSystem::Xbox,
            ManagedDatUpdatePolicy::Manual,
        )
        .unwrap();
    page.managed_sources
        .add_redump_bios(
            archivefs_core::dat::updates::RedumpBiosSystem::PlayStation,
            ManagedDatUpdatePolicy::Manual,
        )
        .unwrap();
    let view = page.view();
    let counts = count_catalogues(view.redump_bios_rows.iter());
    assert_eq!(counts.missing, 2, "{counts:?}");
    assert_eq!(counts.failed, 0);

    // An installed catalogue that was never checked is "not checked yet",
    // never "up to date": currency is unknown until a provider check says so.
    let mut installed = view.redump_bios_rows[0].clone();
    installed.configured = true;
    installed.installed = true;
    installed.status = ManagedDatStatusView::Idle;
    let counts = count_catalogues([&installed]);
    assert_eq!(counts.installed, 1);
    assert_eq!(counts.unchecked, 1, "{counts:?}");
    assert_eq!(counts.up_to_date, 0, "{counts:?}");
    installed.status = ManagedDatStatusView::UpToDate;
    let counts = count_catalogues([&installed]);
    assert_eq!((counts.up_to_date, counts.unchecked), (1, 0));

    page.set_all_update_policy(true);
    let view = page.view();
    assert!(
        view.redump_bios_rows
            .iter()
            .filter(|row| row.configured)
            .all(|row| row.update_policy == ManagedDatUpdatePolicy::Automatic)
    );
    page.set_all_update_policy(false);
    assert!(
        page.view()
            .redump_bios_rows
            .iter()
            .filter(|row| row.configured)
            .all(|row| row.update_policy == ManagedDatUpdatePolicy::Manual)
    );
}

#[test]
fn a_failed_pack_import_removes_what_it_unpacked_so_a_retry_works() {
    use std::io::Write;
    let temp = tempfile::tempdir().unwrap();
    let zip_path = temp.path().join("TOSEC-pack.zip");
    let mut writer = zip::ZipWriter::new(std::fs::File::create(&zip_path).unwrap());
    writer
        .start_file(
            "TOSEC/Acorn Archimedes/Acorn Archimedes - Games - [ADF] (TOSEC-v2025-01-01_CM).dat",
            zip::write::SimpleFileOptions::default(),
        )
        .unwrap();
    writer.write_all(b"<datafile/>").unwrap();
    writer.finish().unwrap();
    let parent = temp.path().join("unpacked");
    std::fs::create_dir_all(&parent).unwrap();

    let mut page = page(temp.path());
    page.tosec_load_error = Some("unreadable".into());
    page.import_pack_one_step_in(zip_path.clone(), Some(&parent));
    assert!(page.tosec_packs.is_empty());
    assert!(
        std::fs::read_dir(&parent).unwrap().next().is_none(),
        "the failed import's unpacked folder is removed"
    );
    // The retry is not refused as "already imported".
    page.tosec_load_error = None;
    page.tosec_action_error = None;
    page.import_pack_one_step_in(zip_path, Some(&parent));
    assert!(
        page.tosec_action_error.is_none()
            || !page
                .tosec_action_error
                .as_ref()
                .unwrap()
                .contains("already imported")
    );
}

#[test]
fn a_source_with_no_automatic_download_is_add_manually_not_failed() {
    let outcome = ManagedDatUpdateOutcome::Failed {
        kind: ManagedDatUpdateFailureKind::UnsupportedAcquisition,
        detail: String::new(),
    };
    let (text, failed) = plain_result(&Ok(outcome.clone()));
    assert!(!failed, "{text}");
    assert!(text.contains("Import"));
    assert_eq!(
        managed_dat_status_from_outcome(outcome),
        ManagedDatStatusView::ManualOnly
    );
    assert!(
        managed_dat_status_presentation(&ManagedDatStatusView::ManualOnly)
            .0
            .starts_with("Add manually")
    );
}

#[test]
fn recommended_setup_changes_nothing_until_confirmed() {
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    let before = page.managed_sources.clone();
    page.apply(DatSourcesPageAction::PreviewRecommendedCatalogues);
    assert!(page.view().recommended_preview);
    assert_eq!(
        page.managed_sources.descriptors().unwrap().len(),
        before.descriptors().unwrap().len()
    );
    page.apply(DatSourcesPageAction::CancelRecommendedCatalogues);
    assert!(!page.view().recommended_preview);
}

#[test]
fn the_libretro_route_is_a_labelled_browser_download_never_an_automatic_source() {
    assert!(LIBRETRO_NOTE.contains("CC-BY-SA-4.0"));
    assert!(LIBRETRO_NOTE.contains("not Redump-verified"));
    assert!(LIBRETRO_NOTE.contains("download"));
    assert!(LIBRETRO_NOTE.contains("Add the libretro lists"));
    assert!(LIBRETRO_REDUMP_LINK.starts_with("https://github.com/libretro/libretro-database/"));
}

#[test]
fn recommended_setup_never_adds_the_optional_libretro_lists() {
    let temp = tempfile::tempdir().unwrap();
    let mut page = page(temp.path());
    page.set_up_recommended();
    let managed = format!("{:?}", page.managed_sources.descriptors().unwrap());
    assert!(!managed.to_lowercase().contains("libretro"), "{managed}");
    assert!(!temp.path().join("custom_dat_sources.json").exists());
}

#[test]
fn the_validation_summary_counts_unknown_as_unchecked_and_lists_failures() {
    let base = DatSourceRowView::default();
    let row = |state: DatHealthState, stale: bool| {
        let mut row = base.clone();
        row.catalogue_use = CatalogueUse::InUse;
        row.health_state = state;
        row.health_stale = stale;
        row.health_detail = Some("detail".into());
        row
    };
    let rows = vec![
        row(DatHealthState::Valid, false),
        row(DatHealthState::Valid, true),
        row(DatHealthState::NotChecked, false),
        row(DatHealthState::ValidWithWarnings, false),
        row(DatHealthState::Unreadable, false),
    ];
    let summary = validation_summary(&rows);
    assert_eq!(
        (
            summary.in_use,
            summary.in_use_with_notes,
            summary.need_attention,
            summary.not_checked
        ),
        (1, 1, 1, 2)
    );
    assert_eq!(summary.attention.len(), 1);
    assert!(summary.attention[0].technical.contains("detail"));
}

#[test]
fn a_catalogue_no_system_uses_is_never_counted_as_in_use() {
    let row = |name: &str, catalogue_use: CatalogueUse| DatSourceRowView {
        display_name: name.into(),
        health_state: DatHealthState::Valid,
        platform_display: Some("Game Boy".into()),
        catalogue_use,
        ..Default::default()
    };
    let rows = vec![
        row("used", CatalogueUse::InUse),
        row("no system", CatalogueUse::NoSystem),
        row(
            "refused",
            CatalogueUse::Refused {
                says: "Sega Game Gear games".into(),
            },
        ),
        row("off", CatalogueUse::SwitchedOff),
    ];
    let summary = validation_summary(&rows);
    assert_eq!(
        summary.line(),
        "1 in use \u{b7} 0 in use, with notes \u{b7} 0 need attention \u{b7} 0 not checked yet \
         \u{b7} 2 imported, not used by any system yet \u{b7} 1 switched off"
    );
    assert_eq!(summary.unused[0].name, "no system");
    assert!(summary.unused[0].reason.contains("Choose its system"));
    assert!(
        summary.unused[1].reason.contains("Sega Game Gear games"),
        "{:?}",
        summary.unused[1]
    );
}
