//! Scope enumeration, filesystem boundaries and result groups.
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::*;

fn enumerate(scope: &OrganisationScope, sources: &[PathBuf]) -> Option<ScopeEnumeration> {
    let mut ignore = |_: archivefs_core::job_progress::JobProgress| {};
    let mut progress = ProgressReporter::new(&mut ignore);
    enumerate_scope(scope, sources, None, &mut progress)
}

fn game(id: i64, path: &Path) -> ScopedGame {
    ScopedGame {
        archive_id: id,
        path: path.to_path_buf(),
        known_missing: false,
    }
}

fn write(path: &Path) -> PathBuf {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, b"rom").unwrap();
    path.to_path_buf()
}

/// Pretends `path` (and everything under it) is on device 4242.
fn other_device_under(path: PathBuf) {
    DEVICE_OVERRIDE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |p: &Path| {
            p.starts_with(&path).then_some(4242)
        }))
    });
}

fn no_device_override() {
    DEVICE_OVERRIDE.with(|hook| *hook.borrow_mut() = None);
}

#[test]
fn selected_games_never_read_an_unrelated_source() {
    let dir = tempfile::tempdir().unwrap();
    let gbc = dir.path().join("gbc");
    let unrelated = dir.path().join("unrelated");
    let a = write(&gbc.join("a.gbc"));
    // Any read of the unrelated source would fail and be reported.
    std::fs::create_dir_all(unrelated.join("locked")).unwrap();
    std::fs::set_permissions(
        unrelated.join("locked"),
        std::fs::Permissions::from_mode(0o000),
    )
    .unwrap();
    let scope = OrganisationScope::Games {
        games: vec![game(1, &a)],
        hidden_by_filter: 0,
    };
    let found = enumerate(&scope, &[gbc.clone(), unrelated.clone()]).unwrap();
    std::fs::set_permissions(
        unrelated.join("locked"),
        std::fs::Permissions::from_mode(0o755),
    )
    .unwrap();
    assert_eq!(
        found.files,
        vec![ScopedFile {
            path: a,
            archive_id: Some(1)
        }]
    );
    assert!(found.incomplete.is_empty(), "{:?}", found.incomplete);
}

#[test]
fn a_selected_game_that_is_gone_makes_the_scope_incomplete() {
    let dir = tempfile::tempdir().unwrap();
    let gbc = dir.path().join("gbc");
    std::fs::create_dir_all(&gbc).unwrap();
    let mut gone = game(1, &gbc.join("gone.gbc"));
    gone.known_missing = true; // picked games are strict even when known missing
    let scope = OrganisationScope::Games {
        games: vec![gone],
        hidden_by_filter: 0,
    };
    let found = enumerate(&scope, &[gbc]).unwrap();
    assert!(found.files.is_empty());
    assert_eq!(found.incomplete.len(), 1);
}

#[test]
fn a_platform_lists_known_missing_games_as_not_on_disk() {
    let dir = tempfile::tempdir().unwrap();
    let gbc = dir.path().join("gbc");
    let a = write(&gbc.join("a.gbc"));
    let mut gone = game(2, &gbc.join("gone.gbc"));
    gone.known_missing = true;
    let scope = OrganisationScope::Platforms {
        names: ["Game Boy Color".to_string()].into(),
        games: vec![game(1, &a), gone],
    };
    let found = enumerate(&scope, std::slice::from_ref(&gbc)).unwrap();
    assert_eq!(found.files.len(), 1);
    assert_eq!(found.not_on_disk, vec![gbc.join("gone.gbc")]);
    assert!(
        found.incomplete.is_empty(),
        "known missing is not incomplete"
    );
    // Missing without the Library knowing: incomplete, Apply stays off.
    std::fs::remove_file(&a).unwrap();
    let found = enumerate(&scope, &[gbc]).unwrap();
    assert_eq!(found.incomplete.len(), 1);
}

#[test]
fn a_game_on_another_filesystem_is_skipped_and_reported() {
    let dir = tempfile::tempdir().unwrap();
    let gbc = dir.path().join("gbc");
    let mounted = write(&gbc.join("mounted-archive/inner.gbc"));
    let plain = write(&gbc.join("plain.gbc"));
    other_device_under(gbc.join("mounted-archive"));
    let scope = OrganisationScope::Games {
        games: vec![game(1, &mounted), game(2, &plain)],
        hidden_by_filter: 0,
    };
    let found = enumerate(&scope, &[gbc]).unwrap();
    no_device_override();
    assert_eq!(found.files.len(), 1);
    assert_eq!(found.files[0].path, plain);
    assert_eq!(found.other_filesystems, vec![mounted]);
}

#[test]
fn a_game_outside_the_configured_sources_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let gbc = dir.path().join("gbc");
    std::fs::create_dir_all(&gbc).unwrap();
    let elsewhere = write(&dir.path().join("elsewhere/a.gbc"));
    let scope = OrganisationScope::Games {
        games: vec![game(1, &elsewhere)],
        hidden_by_filter: 0,
    };
    let found = enumerate(&scope, &[gbc]).unwrap();
    assert!(found.files.is_empty());
    assert_eq!(found.incomplete.len(), 1);
}

#[test]
fn a_folder_scope_has_no_file_limit_and_keeps_supporting_files_out() {
    let dir = tempfile::tempdir().unwrap();
    let gbc = dir.path().join("gbc");
    for i in 0..2_500 {
        write(&gbc.join(format!("sub{}/g{i}.gbc", i % 7)));
    }
    write(&gbc.join("media/cover.png"));
    let found = enumerate(&OrganisationScope::Folders(vec![gbc.clone()]), &[gbc]).unwrap();
    assert_eq!(found.files.len(), 2_500);
    assert!(found.incomplete.is_empty(), "{:?}", found.incomplete);
}

#[test]
fn a_folder_walk_never_enters_another_filesystem() {
    let dir = tempfile::tempdir().unwrap();
    let gbc = dir.path().join("gbc");
    write(&gbc.join("a.gbc"));
    write(&gbc.join("ratarmount-mount/inside.gbc"));
    other_device_under(gbc.join("ratarmount-mount"));
    let found = enumerate(
        &OrganisationScope::Folders(vec![gbc.clone()]),
        std::slice::from_ref(&gbc),
    )
    .unwrap();
    no_device_override();
    assert_eq!(found.files.len(), 1, "{:?}", found.files);
    assert_eq!(found.other_filesystems, vec![gbc.join("ratarmount-mount")]);
    assert!(found.incomplete.is_empty());
}

#[test]
fn a_folder_walk_never_follows_a_symlinked_folder() {
    let dir = tempfile::tempdir().unwrap();
    let gbc = dir.path().join("gbc");
    write(&gbc.join("a.gbc"));
    write(&dir.path().join("outside/b.gbc"));
    symlink(dir.path().join("outside"), gbc.join("linked")).unwrap();
    let found = enumerate(
        &OrganisationScope::Folders(vec![gbc.clone()]),
        std::slice::from_ref(&gbc),
    )
    .unwrap();
    let paths: Vec<_> = found.files.iter().map(|f| f.path.clone()).collect();
    // The link object itself is listed (and later refused: not a regular
    // file); nothing behind it is read.
    assert_eq!(paths, vec![gbc.join("a.gbc"), gbc.join("linked")]);
}

#[test]
fn a_folder_outside_the_configured_sources_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let gbc = dir.path().join("gbc");
    std::fs::create_dir_all(&gbc).unwrap();
    let elsewhere = dir.path().join("elsewhere");
    write(&elsewhere.join("a.gbc"));
    let found = enumerate(&OrganisationScope::Folders(vec![elsewhere]), &[gbc]).unwrap();
    assert!(found.files.is_empty());
    assert_eq!(found.incomplete.len(), 1);
    let mut picker = ScopePicker {
        folder_draft: dir.path().join("elsewhere").display().to_string(),
        ..Default::default()
    };
    picker.add_folder(&[dir.path().join("gbc")]);
    assert!(picker.folders.is_empty() && picker.folder_error.is_some());
}

#[test]
fn a_cancelled_enumeration_returns_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let gbc = dir.path().join("gbc");
    write(&gbc.join("a.gbc"));
    let cancel = AtomicBool::new(true);
    let mut ignore = |_: archivefs_core::job_progress::JobProgress| {};
    let mut progress = ProgressReporter::new(&mut ignore);
    let folders = OrganisationScope::Folders(vec![gbc.clone()]);
    assert!(
        enumerate_scope(
            &folders,
            std::slice::from_ref(&gbc),
            Some(&cancel),
            &mut progress
        )
        .is_none()
    );
    let games = OrganisationScope::Games {
        games: vec![game(1, &gbc.join("a.gbc"))],
        hidden_by_filter: 0,
    };
    assert!(enumerate_scope(&games, &[gbc], Some(&cancel), &mut progress).is_none());
}

#[test]
fn the_scope_fingerprint_and_label_change_with_the_scope() {
    let a = OrganisationScope::Games {
        games: vec![game(1, Path::new("/x/a.gbc"))],
        hidden_by_filter: 0,
    };
    let b = OrganisationScope::Games {
        games: vec![game(2, Path::new("/x/b.gbc"))],
        hidden_by_filter: 0,
    };
    let hidden = OrganisationScope::Games {
        games: vec![game(1, Path::new("/x/a.gbc"))],
        hidden_by_filter: 1,
    };
    assert_ne!(a.fingerprint(), b.fingerprint());
    assert_ne!(a.fingerprint(), hidden.fingerprint());
    assert!(hidden.label().contains("1 hidden by the Library filter"));
}

#[test]
fn saved_checks_map_to_honest_groups() {
    use archivefs_core::VerifiedDatName as V;
    let evidence = |name, current| archivefs_core::VerifiedDatEvidence {
        name,
        note: None,
        raw_sha1: None,
        has_current_check: current,
    };
    assert_eq!(SavedCheck::from_evidence(None), SavedCheck::Missing);
    assert_eq!(
        SavedCheck::from_evidence(Some(&evidence(V::None, true))),
        SavedCheck::NoMatch
    );
    assert_eq!(
        SavedCheck::from_evidence(Some(&evidence(V::None, false))),
        SavedCheck::NotCurrent
    );
    assert_eq!(
        SavedCheck::from_evidence(Some(&evidence(V::NotUsable("stale".into()), false))),
        SavedCheck::NotCurrent
    );
    assert_eq!(
        SavedCheck::from_evidence(Some(&evidence(V::NotUsable("ambiguous".into()), true))),
        SavedCheck::Other
    );
}

#[test]
fn rows_fall_into_the_six_groups() {
    use archivefs_core::dat::rom_organisation::{
        NEEDS_VERIFICATION_REASON, OrganisationPlanEntry, OrganisationStatus,
    };
    let entry = |status, reason: Option<&str>| OrganisationPlanEntry {
        source_identity: None,
        catalogue_binding: None,
        disc_set: None,
        source_path: "/x/a.gbc".into(),
        destination_path: "/x/A.gbc".into(),
        platform: None,
        platform_display_name: String::new(),
        platform_source: String::new(),
        slug: None,
        layout_folder: None,
        mode: OrganisationMode::RenameInPlace,
        content_classification: None,
        original_metadata: Default::default(),
        status,
        reason: reason.map(str::to_string),
        deferred_capture: None,
        conflict: None,
    };
    use OrganisationStatus as S;
    let group = |status, reason, check| rename_group(&entry(status, reason), None, check);
    assert_eq!(
        group(S::Suggested, None, SavedCheck::Other),
        RenameGroup::Ready
    );
    // Keeping its name is "already correct" only with a verified name.
    let verified = super::super::NameChoice {
        name: None,
        source: super::super::NameSource::VerifiedDat {
            catalogue: "c".into(),
        },
        note: None,
        skipped_archive: false,
    };
    assert_eq!(
        rename_group(
            &entry(S::AlreadyOrganised, None),
            Some(&verified),
            SavedCheck::Other
        ),
        RenameGroup::AlreadyCorrect
    );
    let original = super::super::NameChoice {
        source: super::super::NameSource::Original,
        ..verified.clone()
    };
    for (check, expected) in [
        (SavedCheck::Missing, RenameGroup::NeedsVerification),
        (SavedCheck::NotCurrent, RenameGroup::NeedsVerification),
        (SavedCheck::NoMatch, RenameGroup::NoCatalogueMatch),
        (SavedCheck::Other, RenameGroup::NoCatalogueMatch),
    ] {
        assert_eq!(
            rename_group(&entry(S::AlreadyOrganised, None), Some(&original), check),
            expected,
            "{check:?}"
        );
    }
    let skipped_archive = super::super::NameChoice {
        skipped_archive: true,
        ..original.clone()
    };
    assert_eq!(
        rename_group(
            &entry(S::AlreadyOrganised, None),
            Some(&skipped_archive),
            SavedCheck::Other
        ),
        RenameGroup::NoCatalogueMatch
    );
    assert_eq!(
        group(
            S::Blocked,
            Some(NEEDS_VERIFICATION_REASON),
            SavedCheck::Other
        ),
        RenameGroup::NeedsVerification
    );
    assert_eq!(
        group(S::Blocked, Some("x"), SavedCheck::Missing),
        RenameGroup::NeedsVerification
    );
    assert_eq!(
        group(S::Blocked, Some("x"), SavedCheck::NotCurrent),
        RenameGroup::NeedsVerification
    );
    assert_eq!(
        group(S::Blocked, Some("x"), SavedCheck::NoMatch),
        RenameGroup::NoCatalogueMatch
    );
    assert_eq!(
        group(S::Blocked, Some("save"), SavedCheck::Other),
        RenameGroup::Blocked
    );
    // Owner 2026-11-26: a destination conflict is its own group, separate
    // from safety or file blockers.
    assert_eq!(
        group(S::Conflict, None, SavedCheck::Other),
        RenameGroup::Conflict
    );
    assert_eq!(
        group(S::Unsupported, None, SavedCheck::Other),
        RenameGroup::Blocked
    );
}

#[test]
fn a_romm_named_row_says_it_is_a_hint_and_stays_blocked() {
    use archivefs_core::dat::rom_organisation::{
        NEEDS_VERIFICATION_REASON, OrganisationPlan, OrganisationPlanEntry, OrganisationStatus,
    };
    let entry = |path: &str| OrganisationPlanEntry {
        source_identity: None,
        catalogue_binding: None,
        disc_set: None,
        source_path: path.into(),
        destination_path: Path::new(path).with_file_name("Hint (USA).gbc"),
        platform: None,
        platform_display_name: String::new(),
        platform_source: String::new(),
        slug: None,
        layout_folder: None,
        mode: OrganisationMode::RenameInPlace,
        content_classification: None,
        original_metadata: Default::default(),
        status: OrganisationStatus::Blocked,
        reason: Some(NEEDS_VERIFICATION_REASON.into()),
        deferred_capture: None,
        conflict: None,
    };
    let mut plan = OrganisationPlan {
        master_root: "/x".into(),
        mode: OrganisationMode::RenameInPlace,
        content_policy: Default::default(),
        classifier_version: "test".into(),
        generation: 1,
        entries: vec![
            entry("/x/romm.gbc"),
            entry("/x/verified.gbc"),
            entry("/x/other.gbc"),
        ],
    };
    let choice = |source| super::super::NameChoice {
        name: Some("Hint (USA).gbc".into()),
        source,
        note: None,
        skipped_archive: false,
    };
    let choices = [
        (
            PathBuf::from("/x/romm.gbc"),
            choice(super::super::NameSource::Romm),
        ),
        (
            PathBuf::from("/x/verified.gbc"),
            choice(super::super::NameSource::VerifiedDat {
                catalogue: "c".into(),
            }),
        ),
    ]
    .into();
    explain_unverified_names(&mut plan, &choices);
    let reasons: Vec<_> = plan
        .entries
        .iter()
        .map(|e| e.reason.as_deref().unwrap())
        .collect();
    assert_eq!(
        reasons,
        [
            super::super::hint_gate::UNVERIFIED_HINT_REASON,
            NEEDS_VERIFICATION_REASON,
            super::super::hint_gate::UNVERIFIED_NAME_REASON,
        ]
    );
    assert!(
        plan.entries
            .iter()
            .all(|e| e.status == OrganisationStatus::Blocked)
    );
    // A current check that found no catalogue entry: "No catalogue match".
    let romm = &plan.entries[0];
    assert_eq!(
        rename_group(romm, choices.get(&romm.source_path), SavedCheck::NoMatch),
        RenameGroup::NoCatalogueMatch
    );
}

#[test]
fn idle_disk_priority_is_restored_afterwards() {
    // SAFETY: plain integer syscall on the calling thread.
    let before = unsafe { libc::syscall(libc::SYS_ioprio_get, IOPRIO_WHO_PROCESS, 0) };
    {
        let _idle = IdleDiskPriority::enter();
        let during = unsafe { libc::syscall(libc::SYS_ioprio_get, IOPRIO_WHO_PROCESS, 0) };
        assert_eq!(during >> IOPRIO_CLASS_SHIFT, IOPRIO_CLASS_IDLE);
    }
    let after = unsafe { libc::syscall(libc::SYS_ioprio_get, IOPRIO_WHO_PROCESS, 0) };
    assert_eq!(before, after);
}

/// Stage B (owner 2026-11-26): the banner names the kind of scope and exactly
/// what it covers, and says files keep their folders.
#[test]
fn the_scope_banner_names_the_platform_folder_or_games() {
    use std::collections::BTreeSet;
    let game = |id: i64| ScopedGame {
        archive_id: id,
        path: PathBuf::from(format!("/roms/gbc/{id}.gbc")),
        known_missing: false,
    };
    assert!(OrganisationScope::banner(None).starts_with("Renaming: nothing chosen yet"));
    let platforms = OrganisationScope::Platforms {
        names: BTreeSet::from(["Game Boy Color".to_string()]),
        games: vec![game(1), game(2)],
    };
    assert_eq!(
        OrganisationScope::banner(Some(&platforms)),
        "Renaming platform Nintendo Game Boy Color (2 games). Files stay in their folders; only their names change."
    );
    let by_id = OrganisationScope::Platforms {
        names: BTreeSet::from(["AmstradGX4000".to_string()]),
        games: vec![game(1)],
    };
    assert_eq!(by_id.label(), "Amstrad GX4000 (1 game)");
    let banner = OrganisationScope::banner(Some(&by_id));
    assert!(banner.starts_with("Renaming platform Amstrad GX4000 (1 game)."));
    let folder = OrganisationScope::Folders(vec![PathBuf::from("/roms/gbc")]);
    assert!(OrganisationScope::banner(Some(&folder)).starts_with("Renaming the folder /roms/gbc."));
    let folders =
        OrganisationScope::Folders(vec![PathBuf::from("/roms/a"), PathBuf::from("/roms/b")]);
    assert!(
        OrganisationScope::banner(Some(&folders))
            .starts_with("Renaming 2 folders: /roms/a, /roms/b.")
    );
    let games = OrganisationScope::Games {
        games: vec![game(3)],
        hidden_by_filter: 0,
    };
    assert!(OrganisationScope::banner(Some(&games)).starts_with("Renaming 1 selected game."));
}

/// Stage B review C5: a RomM hint never moves a row between groups. An
/// ambiguous check stays "No reliable catalogue match" with or without it.
#[test]
fn a_romm_hint_does_not_change_a_rows_group() {
    use archivefs_core::dat::rom_organisation::{OrganisationPlanEntry, OrganisationStatus as S};
    let row = |status, reason: Option<&str>| OrganisationPlanEntry {
        source_identity: None,
        catalogue_binding: None,
        disc_set: None,
        source_path: PathBuf::from("/g/a.gbc"),
        destination_path: PathBuf::from("/g/a.gbc"),
        platform: None,
        platform_display_name: String::new(),
        platform_source: String::new(),
        slug: None,
        layout_folder: None,
        mode: archivefs_core::dat::rom_organisation::OrganisationMode::RenameInPlace,
        content_classification: None,
        original_metadata: Default::default(),
        status,
        reason: reason.map(str::to_string),
        deferred_capture: None,
        conflict: None,
    };
    let hinted = row(S::Blocked, Some(super::hint_gate::UNVERIFIED_HINT_REASON));
    let plain = row(S::AlreadyOrganised, None);
    for check in [
        SavedCheck::Other,
        SavedCheck::NoMatch,
        SavedCheck::Missing,
        SavedCheck::NotCurrent,
    ] {
        assert_eq!(
            rename_group(&hinted, None, check),
            rename_group(&plain, None, check),
            "{check:?}"
        );
    }
    assert_eq!(
        rename_group(&hinted, None, SavedCheck::Other),
        RenameGroup::NoCatalogueMatch
    );
}

/// A gate on which `mounted` has stopped answering (one look left hanging).
fn gate_with_silent(
    mounted: &str,
) -> (
    std::sync::Arc<archivefs_core::bounded_paths::PathGate>,
    std::sync::mpsc::Sender<()>,
) {
    use archivefs_core::bounded_paths::PathGate;
    use archivefs_core::repair::duplicate_storage::StorageMap;
    let gate = std::sync::Arc::new(PathGate::with(
        StorageMap::from_mountinfo(&format!(
            "1 1 8:1 / / rw - ext4 /dev/a rw\n2 1 0:50 / {mounted} rw - nfs4 server:/x rw\n"
        )),
        std::time::Duration::from_millis(100),
        std::time::Duration::from_secs(5),
    ));
    let (release, held) = std::sync::mpsc::channel::<()>();
    let probe = PathBuf::from(format!("{mounted}/probe"));
    assert_eq!(gate.ask(&probe, move || held.recv().is_ok()), None);
    (gate, release)
}

#[test]
fn a_platform_preview_with_a_silent_source_names_it_and_reads_the_others() {
    // Bulk Rename's whole-platform preview: a game on a drive that does not
    // answer is named, never waited on; the working drive's games are read.
    let mounted = "/scoped-preview-silent-drive-test";
    let (gate, release) = gate_with_silent(mounted);
    let here = tempfile::tempdir().unwrap();
    let working = write(&here.path().join("gbc/game.gbc"));
    let silent_source = PathBuf::from(format!("{mounted}/snes"));
    let silent_game = silent_source.join("game.sfc");
    let scope = OrganisationScope::Platforms {
        names: BTreeSet::from(["Game Boy Color".to_string()]),
        games: vec![game(1, &silent_game), game(2, &working)],
    };
    let sources = vec![silent_source, here.path().join("gbc")];
    let started = std::time::Instant::now();
    let found = archivefs_core::bounded_paths::with_gate(&gate, || enumerate(&scope, &sources))
        .expect("not cancelled");
    assert!(started.elapsed() < std::time::Duration::from_secs(3));
    assert_eq!(
        found
            .files
            .iter()
            .map(|file| file.path.clone())
            .collect::<Vec<_>>(),
        vec![working.canonicalize().unwrap()]
    );
    assert!(
        found
            .incomplete
            .iter()
            .any(|reason| reason.contains("did not answer")),
        "{:?}",
        found.incomplete
    );
    release.send(()).unwrap();
}

#[test]
fn a_failed_device_look_is_incomplete_never_another_filesystem() {
    // The entries answered, then a separate look at a device failed: that
    // must block Apply (incomplete) or use what is in hand, never be filed
    // as "another filesystem" (which does not block Apply).
    let here = tempfile::tempdir().unwrap();
    let source = here.path().join("snes");
    let listed = write(&source.join("game.sfc"));
    let nested = write(&source.join("more/inner.sfc"));
    let fail_under =
        |path: Option<PathBuf>| DEVICE_LOOK_FAILS.with(|fails| *fails.borrow_mut() = path);

    // Chosen games: the source folder's device look fails.
    fail_under(Some(source.clone()));
    let games = OrganisationScope::Games {
        games: vec![game(1, &listed)],
        hidden_by_filter: 0,
    };
    let by_game = enumerate(&games, std::slice::from_ref(&source)).expect("not cancelled");
    // A folder walk: only the subfolder's device look fails.
    fail_under(Some(source.join("more")));
    let by_folder = enumerate(
        &OrganisationScope::Folders(vec![source.clone()]),
        std::slice::from_ref(&source),
    )
    .expect("not cancelled");
    fail_under(None);

    assert!(
        by_game.other_filesystems.is_empty(),
        "{:?}",
        by_game.other_filesystems
    );
    assert!(by_game.files.is_empty());
    assert!(
        by_game
            .incomplete
            .iter()
            .any(|reason| reason.contains("source folder")),
        "{:?}",
        by_game.incomplete
    );
    // The subfolder's device comes from the metadata in hand: walked.
    assert!(
        by_folder.other_filesystems.is_empty(),
        "{:?}",
        by_folder.other_filesystems
    );
    let walked: Vec<_> = by_folder
        .files
        .iter()
        .map(|file| file.path.clone())
        .collect();
    assert!(walked.contains(&nested), "{walked:?}");
}
