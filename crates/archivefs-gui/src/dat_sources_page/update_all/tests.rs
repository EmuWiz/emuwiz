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
    page.managed_config_path = temp.path().join("managed.toml");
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
