use super::*;
use archivefs_core::dat::updates::{ManagedDatUpdateFailureKind, RedumpBiosSystem};

fn id() -> ManagedDatSourceId {
    ManagedDatSourceId::redump_bios(RedumpBiosSystem::PlayStation)
}

#[test]
fn an_updated_catalogue_is_reported_and_reloads_the_library() {
    let (text, technical, changed) = summary(&Ok(vec![
        (
            id(),
            Ok(ManagedDatUpdateOutcome::Updated {
                upstream_revision: "r2".into(),
                sha256: String::new(),
            }),
        ),
        (
            ManagedDatSourceId::redump_bios(RedumpBiosSystem::Xbox),
            Ok(ManagedDatUpdateOutcome::UpToDate {
                upstream_revision: None,
            }),
        ),
    ]));
    assert_eq!(text, "1 DAT catalogues updated, 1 already up to date.");
    assert!(technical.is_none());
    assert!(changed);
}

#[test]
fn failures_are_explained_and_change_nothing() {
    let (text, technical, changed) = summary(&Ok(vec![(
        id(),
        Ok(ManagedDatUpdateOutcome::Failed {
            kind: ManagedDatUpdateFailureKind::Network,
            detail: "no route".into(),
        }),
    )]));
    assert!(text.contains("1 could not be updated now"), "{text}");
    assert!(technical.unwrap().contains("no route"));
    assert!(!changed);
    let (text, _, changed) = summary(&Ok(Vec::new()));
    assert_eq!(text, "No DAT catalogue was due an update.");
    assert!(!changed);
}

/// The run starts once per session when the library is ready, shows in
/// Activity while it runs, and a changed catalogue asks for a reload.
#[test]
fn it_runs_once_per_session_and_a_changed_catalogue_reloads() {
    let context = eframe::egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    app.start_dat_auto_update(move || {
        Ok(vec![(
            id(),
            Ok(ManagedDatUpdateOutcome::Updated {
                upstream_revision: "r2".into(),
                sha256: String::new(),
            }),
        )])
    });
    let job = app.dat_auto_update.job.expect("shown in Activity");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    let mut changed = false;
    while app.dat_auto_update.receiver.is_some() {
        assert!(
            std::time::Instant::now() < deadline,
            "the run never finished"
        );
        changed |= app.poll_dat_auto_update();
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    assert!(changed);
    assert!(!app.activity.jobs[&job].active());
}

fn updated() -> archivefs_core::Result<ManagedDatUpdateOutcome> {
    Ok(ManagedDatUpdateOutcome::Updated {
        upstream_revision: "r2".into(),
        sha256: String::new(),
    })
}

/// Every source's result goes through the stale-marking step; one that
/// fails keeps its "updated" (the library still reloads) and the error is
/// shown beside it. A source whose own update failed is reported, while
/// another source's update still counts.
#[test]
fn replaced_catalogues_have_old_results_marked_stale_and_failures_are_kept_apart() {
    let xbox = ManagedDatSourceId::redump_bios(RedumpBiosSystem::Xbox);
    let mut marked = Vec::new();
    let reported = with_old_results_marked_stale(
        vec![
            (id(), updated()),
            (
                xbox.clone(),
                Err(archivefs_core::ArchiveFsError::Config(
                    "bad state file".into(),
                )),
            ),
        ],
        |source, result| {
            marked.push((source.clone(), result.is_ok()));
            if *source == id() {
                Err("database is locked".into())
            } else {
                Ok(())
            }
        },
    );
    assert_eq!(marked, [(id(), true), (xbox.clone(), false)]);
    assert_eq!(reported.len(), 3);
    let (text, technical, changed) = summary(&Ok(reported));
    assert!(changed, "the installed update still reloads the library");
    assert!(text.starts_with("1 DAT catalogues updated"), "{text}");
    let technical = technical.unwrap();
    assert!(technical.contains("could not be marked stale: database is locked"));
    assert!(technical.contains("bad state file"));
}

/// The real marking step opens the library only for an installed update.
#[test]
fn the_real_marking_step_runs_only_for_an_installed_update() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("library.sqlite3");
    let up_to_date = Ok(ManagedDatUpdateOutcome::UpToDate {
        upstream_revision: None,
    });
    crate::dat_sources_page::mark_stale_after_managed_update(&database, &id(), &up_to_date)
        .unwrap();
    assert!(!database.exists());
    crate::dat_sources_page::mark_stale_after_managed_update(&database, &id(), &updated()).unwrap();
    assert!(database.exists());
}

#[test]
fn a_pack_check_says_what_it_ticked_or_why_it_could_not() {
    use archivefs_core::dat::tosec_release_pack::background::check_registered_packs;
    use archivefs_core::dat::tosec_release_pack::{PersistedTosecPack, inventory_release_pack};
    let temp = tempfile::tempdir().unwrap();
    let folder = temp.path().join("pack");
    std::fs::create_dir(&folder).unwrap();
    let put = |name: &str| {
        let file = format!("Commodore C64 - Games - {name} (TOSEC-v2021-01-01_CM).dat");
        std::fs::write(folder.join(file), name).unwrap();
    };
    put("A");
    let inventory = inventory_release_pack(&folder).unwrap();
    let pack = PersistedTosecPack {
        pack_id: inventory.pack_id,
        root_path: inventory.pack_root,
        imported_unix_seconds: 1,
        selections: [inventory.dats[0].selection_key()].into(),
        ticked_dats: Default::default(),
        away_dats: Default::default(),
        news: Vec::new(),
        dats: inventory.dats,
    };
    put("B");
    let owned = ["Commodore 64".to_string()].into();
    let report = check_registered_packs(&[pack], &temp.path().join("stamps"), &owned);
    let text = pack_check_summary(&report, &Ok(1));
    assert!(text.contains("1 new catalogue(s) are ticked"), "{text}");
    assert!(!text.contains("to see what each can verify"), "{text}");
    let text = pack_check_summary(&report, &Err("the disk is full".into()));
    assert!(
        text.contains("could not be updated (the disk is full)"),
        "{text}"
    );
    assert!(!text.contains("are ticked"), "{text}");
    let nothing = pack_check_summary(&Default::default(), &Ok(0));
    assert!(nothing.len() > 20, "never a bare full stop: {nothing}");
}
