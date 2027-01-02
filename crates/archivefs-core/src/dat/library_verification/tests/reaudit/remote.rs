//! Checks of many games never read network or archive-mounted storage by
//! themselves: first-time checks and re-checks, by system, by plan and by
//! folder. Each runs on pretended weak storage, and again on a real FUSE
//! mount of a local synthetic archive where Ratarmount is installed.
use super::first_matching::{inputs_for, plan_with, run_with};
use super::*;
use crate::dat::archive_mounts::ArchiveMounts;
use crate::dat::reaudit::{
    FirstMatchPlan, FirstMatchScope, FirstMatchWait, plan_first_matching_in, plan_reaudit_for_game,
    plan_reaudit_with_remote,
};
use crate::dat::sources::audit_run::{DatAuditError, DatAuditOutcome};
use crate::dat::sources::audit_targets::{
    AuditTargets, RemoteCount, RemoteFiles, catalogue_audit_targets_with, remote_cost,
};
use crate::identity_source::hashing::{forget_session_reads_under, is_remote, storage_is_weak};
use crate::recovery::prepared_media::{FILESYSTEM_OVERRIDE, Filesystem};

/// Game 1 is local; games 2 and 3 are on remote storage. All are listed.
struct World {
    f: Fixture,
    remote: PathBuf,
    mounted: bool,
}

impl Drop for World {
    fn drop(&mut self) {
        FILESYSTEM_OVERRIDE.with(|hook| *hook.borrow_mut() = None);
        set_archive_mounts(None);
        if self.mounted {
            let _ = std::process::Command::new("fusermount3")
                .args(["-u", "-z"])
                .arg(&self.remote)
                .status();
        }
    }
}

const BYTES: u64 = 2 * "synthetic tape number 0001".len() as u64;

/// The archive mounts previews see on this thread (`None`: the real ones).
fn set_archive_mounts(mounts: Option<ArchiveMounts>) {
    crate::dat::library_verification::ARCHIVE_MOUNTS_OVERRIDE
        .with(|hook| *hook.borrow_mut() = mounts);
}

/// `point` as an archive mount serving `backing`, whose own filesystem is
/// `backing_fs` (`ext4`: a local archive), looked at once when `answers`.
fn archive_mount(point: &Path, backing: &Path, backing_fs: &str, answers: bool) -> ArchiveMounts {
    let parent = backing.parent().unwrap();
    let info = format!(
        "36 35 98:0 / / rw - ext4 /dev/sda1 rw\n\
         40 36 0:60 / {} rw - {backing_fs} backing rw\n\
         41 36 0:61 / {} rw,nosuid,nodev - fuse FuseMount rw,user_id=1000\n",
        parent.display(),
        point.display(),
    );
    let processes = vec![vec![
        "/usr/bin/python3".to_string(),
        "/usr/local/bin/ratarmount".to_string(),
        "-o".to_string(),
        "allow_other".to_string(),
        backing.display().to_string(),
        point.display().to_string(),
    ]];
    let mut mounts = ArchiveMounts::parse_with(&info, &processes);
    if answers {
        mounts.probe(std::time::Duration::from_secs(3));
    }
    mounts
}

fn pretend_remote(remote: &Path) {
    let remote = remote.to_path_buf();
    FILESYSTEM_OVERRIDE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |path: &Path| {
            Some(Filesystem {
                device: 1,
                id: (!path.starts_with(&remote)).then_some(7),
            })
        }));
    });
}

impl World {
    fn new(fuse: bool) -> Option<Self> {
        let f = Fixture::new();
        f.write_games_dat(3, "v1");
        let remote = f.root.join("remote");
        std::fs::create_dir(&remote).unwrap();
        f.add(1, "g0000.tap", Some(&body(0)), Some("ZX Spectrum"));
        let mut w = Self {
            f,
            remote,
            mounted: false,
        };
        // These tests are about storage EmuWiz may not read by itself: no
        // mount here counts as a local archive collection unless a test says
        // so (`as_local_archive`).
        set_archive_mounts(Some(ArchiveMounts::default()));
        if fuse {
            w.mount()?;
        } else {
            for n in [1, 2] {
                std::fs::write(w.remote.join(format!("g{n:04}.tap")), body(n)).unwrap();
            }
            pretend_remote(&w.remote);
        }
        for n in [1usize, 2] {
            let name = format!("remote/g{n:04}.tap");
            w.f.add(n as i64 + 1, &name, None, Some("ZX Spectrum"));
            assert!(storage_is_weak(&w.path(n)), "{name} is not weak storage");
        }
        assert!(!storage_is_weak(&w.f.root.join("g0000.tap")));
        Some(w)
    }
    /// A local archive of the two games, mounted with Ratarmount.
    fn mount(&mut self) -> Option<()> {
        use std::process::{Command, Stdio};
        let archive = self.f.dir.path().join("games.zip");
        let mut zip = zip::ZipWriter::new(std::fs::File::create(&archive).unwrap());
        for n in [1, 2] {
            zip.start_file(
                format!("g{n:04}.tap"),
                zip::write::SimpleFileOptions::default(),
            )
            .unwrap();
            zip.write_all(&body(n)).unwrap();
        }
        zip.finish().unwrap();
        let mounted = Command::new("ratarmount")
            .arg(&archive)
            .arg(&self.remote)
            .env("HOME", self.f.dir.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        self.mounted = true;
        let until = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while !self.path(1).exists() {
            let ran = mounted.as_ref().is_ok_and(|status| status.success());
            if !ran || std::time::Instant::now() > until {
                assert!(
                    std::env::var_os("EMUWIZ_REQUIRE_FUSE_FIXTURE").is_none(),
                    "the Ratarmount fixture could not be mounted: {mounted:?}"
                );
                eprintln!("skipped: no Ratarmount/FUSE here");
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Some(())
    }
    fn path(&self, n: usize) -> PathBuf {
        self.remote.join(format!("g{n:04}.tap"))
    }
    /// The remote folder is an answering archive mount of a local archive.
    fn as_local_archive(&self) {
        set_archive_mounts(Some(archive_mount(
            &self.remote,
            &self.f.dir.path().join("games.zip"),
            "ext4",
            true,
        )));
    }
    fn preview_scoped(&self, include_remote: bool, local_archives: bool) -> VerificationPreview {
        preview_library_verification_scoped(
            self.f.resolved(),
            self.f.db.clone(),
            "ZX Spectrum".into(),
            None,
            include_remote,
            local_archives,
        )
        .unwrap()
    }
    /// How many remote games this process has read. A full read of a file
    /// on weak storage is always recorded, where mounts can be told apart.
    fn read(&self) -> usize {
        [1, 2]
            .into_iter()
            .filter(|n| crate::identity_source::hashing::session_read(&self.path(*n)).is_some())
            .count()
    }
    fn forget(&self) {
        forget_session_reads_under(&self.f.root);
    }
    fn saved(&self) -> BTreeMap<i64, String> {
        let conn = rusqlite::Connection::open(&self.f.db).unwrap();
        conn.prepare("SELECT archive_id, verification_state FROM library_dat_identities")
            .unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }
    fn first(&self, scope: FirstMatchScope<'_>) -> FirstMatchPlan {
        self.f.sized();
        let registry = self.f.registry();
        let inputs = inputs_for(&registry, &self.f);
        let configured = crate::dat::configured_catalogues::configured_catalogues(inputs);
        plan_first_matching_in(
            &self.f.db,
            &configured,
            &|platform| {
                crate::dat::catalogue_selection::resolve_catalogue_for_platform(platform, inputs)
            },
            &|id| crate::dat::configured_catalogues::resolve_configured_catalogue(id, inputs),
            scope,
        )
        .unwrap()
    }
    fn run_first(&self, plan: &ReauditPlan) -> ReauditReport {
        let registry = self.f.registry();
        let cancel = AtomicBool::new(false);
        run_with(
            &self.f.db,
            inputs_for(&registry, &self.f),
            plan,
            10,
            &cancel,
            &|_| {},
        )
    }
    fn recheck(&self, plan: &ReauditPlan) -> ReauditReport {
        self.f
            .reaudit_with(plan, 10, &AtomicBool::new(false), &|_| {})
            .unwrap()
    }
    fn execute(&self, preview: VerificationPreview) -> VerificationTotals {
        preview
            .execute(&TrustedRoots::none(), &AtomicBool::new(false), &|_| {})
            .unwrap()
    }
    fn preview_with_remote(&self) -> VerificationPreview {
        preview_library_verification_with_remote(
            self.f.resolved(),
            self.f.db.clone(),
            "ZX Spectrum".into(),
            None,
        )
        .unwrap()
    }
}

fn counted(games: usize, bytes: u64) -> RemoteCount {
    RemoteCount { games, bytes }
}

/// Reads are recorded only where the kernel tells mounts apart.
fn expected_reads(n: usize) -> usize {
    if crate::catalogue_health::mount_ids_are_unique() {
        n
    } else {
        0
    }
}

fn on_each_storage(test: impl Fn(&World)) {
    for fuse in [false, true] {
        if let Some(world) = World::new(fuse) {
            test(&world);
        }
    }
}

#[test]
fn check_games_skips_remote_games_until_they_are_included() {
    on_each_storage(|w| {
        // A first-time check of the whole system.
        let preview = w.f.preview();
        assert_eq!((preview.selected_games, preview.eligible_games), (3, 1));
        assert_eq!(preview.remote_skipped, counted(2, BYTES));
        assert_eq!(preview.remote_included, RemoteCount::default());
        let totals = w.execute(preview);
        assert_eq!((totals.verified, totals.saved), (1, 1));
        // Skipped is its own thing: not failed, not unmatched.
        assert_eq!(
            (totals.no_match, totals.ambiguous, totals.errors),
            (0, 0, 0)
        );
        assert_eq!((totals.not_checked, totals.remote_skipped), (2, 2));
        assert!(totals.unchecked.iter().all(|u| u.reason == REMOTE_NOT_READ));
        assert_eq!(w.saved().into_keys().collect::<Vec<_>>(), [1]);
        assert_eq!(w.read(), 0);

        // Included, the count and the size come before any read.
        let preview = w.preview_with_remote();
        assert_eq!(preview.remote_included, counted(2, BYTES));
        assert_eq!(preview.remote_skipped, RemoteCount::default());
        assert_eq!(preview.eligible_games, 3);
        assert_eq!(w.read(), 0);
        let totals = w.execute(preview);
        assert_eq!((totals.verified, totals.remote_skipped), (3, 0));
        assert_eq!(w.read(), expected_reads(2));

        // A re-check of the whole system skips them again, and leaves their
        // saved results exactly as they were.
        w.forget();
        let before = w.f.dat_rows().len();
        let totals = w.execute(w.f.preview());
        assert_eq!((totals.verified, totals.remote_skipped), (1, 2));
        assert_eq!(w.f.dat_rows().len(), before);
        assert_eq!(w.read(), 0);
    });
}

#[test]
fn one_remote_game_can_always_be_checked() {
    on_each_storage(|w| {
        let one = preview_game_verification(
            w.f.resolved(),
            w.f.db.clone(),
            "ZX Spectrum".into(),
            2,
            w.path(1),
        )
        .unwrap();
        assert_eq!(w.execute(one).verified, 1);
        assert_eq!(w.read(), expected_reads(1));
        assert_eq!(w.saved().into_keys().collect::<Vec<_>>(), [2]);

        // By plan: first-time for one game, and a re-check of one game.
        w.forget();
        let first = w.first(FirstMatchScope {
            game: Some(3),
            ..Default::default()
        });
        assert_eq!(first.plan.games(), 1);
        assert_eq!(w.run_first(&first.plan).verified, 1);
        assert_eq!(w.read(), expected_reads(1));
        w.forget();
        let again = plan_reaudit_for_game(&w.f.db, &w.f.configured(), 2).unwrap();
        assert_eq!(again.games(), 1);
        assert_eq!(w.recheck(&again).verified, 1);
        assert_eq!(w.read(), expected_reads(1));
    });
}

#[test]
fn only_remote_games_is_a_skip_not_a_failure() {
    on_each_storage(|w| {
        let conn = rusqlite::Connection::open(&w.f.db).unwrap();
        conn.execute("DELETE FROM platform_assignments WHERE archive_id = 1", [])
            .unwrap();
        let preview = w.f.preview();
        assert_eq!(preview.eligible_games, 0);
        assert!(!preview.lists_none_of_these_formats());
        let totals = w.execute(preview);
        assert_eq!((totals.remote_skipped, totals.errors), (2, 0));
        assert_eq!(w.read(), 0);
    });
}

#[test]
fn first_time_plans_skip_remote_games_until_they_are_included() {
    on_each_storage(|w| {
        w.f.sized();
        let registry = w.f.registry();
        let first = plan_with(&w.f.db, inputs_for(&registry, &w.f));
        assert_eq!(first.plan.games(), 1);
        assert_eq!(first.remote_skipped, counted(2, BYTES));
        assert_eq!(first.plan.remote_included(), RemoteCount::default());
        let waiting: Vec<_> = first.waiting.iter().map(|w| (&w.wait, w.games)).collect();
        assert_eq!(waiting, [(&FirstMatchWait::RemoteStorage, 2)]);
        let report = w.run_first(&first.plan);
        assert_eq!((report.verified, report.not_checked.len()), (1, 0));
        assert_eq!(w.read(), 0);

        let first = w.first(FirstMatchScope {
            include_remote: true,
            ..Default::default()
        });
        assert_eq!(first.plan.remote_included(), counted(2, BYTES));
        assert_eq!(first.remote_skipped, RemoteCount::default());
        // A limit leaves games out of the confirmed count as well.
        assert_eq!(
            first.clone().truncated(1).plan.remote_included(),
            counted(1, BYTES / 2)
        );
        assert_eq!(w.read(), 0);
        assert_eq!(w.run_first(&first.plan).verified, 2);
        assert_eq!(w.read(), expected_reads(2));
    });
}

/// r13: a ZIP on network storage a plan leaves out is not opened to learn
/// its kind (it could never be noted, so every count opened it again). It
/// waits as remote storage, not read: never as 'no catalogue available'.
/// Included, it is opened and judged by its kind as before.
#[test]
fn a_remote_zip_left_out_is_not_opened_for_its_kind() {
    use std::sync::atomic::Ordering;
    let w = World::new(false).unwrap();
    let zip = crate::synthetic_media::stored_zip(&[("disk.hdf", b"hard disk image")]);
    std::fs::write(w.remote.join("disk.zip"), zip).unwrap();
    w.f.add(4, "remote/disk.zip", None, Some("ZX Spectrum"));
    assert!(storage_is_weak(&w.remote.join("disk.zip")));
    let notes = crate::dat::zip_kinds::ZipKinds::beside(&w.f.db);
    let before = notes.opened.load(Ordering::Relaxed);

    let left_out = w.first(FirstMatchScope::default());
    assert!(
        matches!(
            left_out.waiting_games.get(&4),
            Some((_, FirstMatchWait::RemoteStorage))
        ),
        "{:?}",
        left_out.waiting_games.get(&4)
    );
    assert_eq!(notes.opened.load(Ordering::Relaxed), before, "not opened");

    let included = w.first(FirstMatchScope {
        include_remote: true,
        ..Default::default()
    });
    assert!(
        matches!(
            included.waiting_games.get(&4),
            Some((_, FirstMatchWait::KindNotListed))
        ),
        "{:?}",
        included.waiting_games.get(&4)
    );
    assert_eq!(
        notes.opened.load(Ordering::Relaxed),
        before + 1,
        "opened once"
    );
}

#[test]
fn recheck_plans_skip_remote_games_until_they_are_included() {
    on_each_storage(|w| {
        w.execute(w.preview_with_remote());
        w.f.strip_proof();
        w.forget();
        let before = w.f.dat_rows();

        let plan = w.f.plan();
        assert_eq!((plan.games(), plan.saved_rows), (1, 3));
        assert_eq!(plan.remote_skipped(), counted(2, BYTES));
        let tally = plan.tally();
        assert_eq!((tally.skipped, tally.skipped_remote), (2, 2));
        assert!(tally.is_consistent());
        let report = w.recheck(&plan);
        assert_eq!((report.verified, report.not_checked.len()), (1, 0));
        assert_eq!((report.no_match, report.contradictions.len()), (0, 0));
        let after = report.tally(&plan);
        assert!(after.is_consistent());
        assert_eq!((after.failed, after.skipped_remote), (0, 2));
        assert_eq!(w.read(), 0);
        assert_eq!(w.f.dat_rows().len(), before.len());

        let plan = plan_reaudit_with_remote(&w.f.db, &w.f.configured()).unwrap();
        assert_eq!(plan.remote_included(), counted(2, BYTES));
        assert_eq!(plan.remote_skipped(), RemoteCount::default());
        assert_eq!(w.read(), 0);
        assert_eq!(w.recheck(&plan).verified, 2);
        assert_eq!(w.read(), expected_reads(2));
    });
}

/// The plan only covers what was remote when the person confirmed it.
#[test]
fn a_game_that_became_remote_after_planning_is_not_read() {
    let w = World::new(false).unwrap();
    FILESYSTEM_OVERRIDE.with(|hook| *hook.borrow_mut() = None);
    let first = w.first(FirstMatchScope::default());
    assert_eq!(first.plan.games(), 3);
    pretend_remote(&w.remote);
    let report = w.run_first(&first.plan);
    assert_eq!(report.verified, 1);
    assert_eq!(report.not_checked.len(), 2);
    assert!(
        report
            .not_checked
            .iter()
            .all(|n| n.reason == REMOTE_NOT_READ)
    );
    assert_eq!(w.read(), 0);
}

/// A local disc sheet whose track is on remote storage is a remote read.
#[test]
fn a_local_disc_sheet_does_not_pull_in_a_remote_track() {
    let w = World::new(false).unwrap();
    let header = "Sega - Mega CD &amp; Sega CD";
    std::fs::write(
        &w.f.dat,
        format!("<datafile><header><name>{header}</name><description>{header}</description><version>1</version><author>redump.org</author><homepage>redump.org</homepage><url>http://redump.org/</url></header><game name=\"G\"><rom name=\"G.cue\" size=\"1\" sha1=\"0000000000000000000000000000000000000001\"/><rom name=\"G.bin\" size=\"1\" sha1=\"0000000000000000000000000000000000000002\"/></game></datafile>"),
    )
    .unwrap();
    // The track is its own mount: a file bound over, say.
    let track = w.f.root.join("G.bin");
    std::fs::write(&track, vec![0u8; 2352]).unwrap();
    pretend_remote(&track);
    let cue = b"FILE \"G.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";
    let system = crate::canonical_platform_for_alias("Sega CD").unwrap();
    w.f.add(9, "G.cue", Some(cue), Some(system));
    let preview =
        preview_library_verification(w.f.resolved(), w.f.db.clone(), system.into(), None).unwrap();
    assert_eq!(preview.eligible_games, 0);
    assert_eq!(preview.remote_skipped, counted(1, 2352));
    assert!(preview.targets.files.is_empty());
    let preview = preview_library_verification_with_remote(
        w.f.resolved(),
        w.f.db.clone(),
        system.into(),
        None,
    )
    .unwrap();
    assert_eq!(preview.eligible_games, 1);
    assert_eq!(preview.remote_included, counted(1, 2352));
    assert!(preview.targets.files.contains(&track));
    assert!(crate::identity_source::hashing::session_read(&track).is_none());
}

fn folder(
    w: &World,
    root: &Path,
    targets: &AuditTargets,
) -> Result<DatAuditOutcome, DatAuditError> {
    let request =
        w.f.resolved()
            .to_dat_audit_request(root.to_path_buf(), DatLimits::default(), None);
    run_dat_audit_with_targets(
        &request,
        &TrustedRoots::none(),
        &AtomicBool::new(false),
        &|_| {},
        AuditCacheConfig::Disabled,
        targets,
    )
}

#[test]
fn folder_audits_skip_remote_files_until_they_are_included() {
    on_each_storage(|w| {
        for walk in [AuditTargets::FolderWalk, AuditTargets::FolderWalkGamesOnly] {
            let outcome = folder(w, &w.f.root, &walk).unwrap();
            assert_eq!(outcome.report.summary.exact, 1);
            assert_eq!(outcome.report.summary.not_in_dat, 0);
            assert!(outcome.unhashed.is_empty());
            assert_eq!(outcome.population.remote_skipped, 2);
            assert_eq!(outcome.population.remote_skipped_bytes, BYTES);
        }
        assert!(matches!(
            folder(w, &w.remote, &AuditTargets::FolderWalk),
            Err(DatAuditError::OnlyRemote {
                files: 2,
                bytes: BYTES
            })
        ));
        assert_eq!(w.read(), 0);
        // One file the person pointed at.
        let one = folder(w, &w.path(1), &AuditTargets::FolderWalk).unwrap();
        assert_eq!(one.report.summary.exact, 1);
        assert_eq!(w.read(), expected_reads(1));
        // Other files or another size than were confirmed: still skipped.
        w.forget();
        let wrong = AuditTargets::FolderWalkGamesOnlyWithRemote(counted(2, BYTES - 1));
        let outcome = folder(w, &w.f.root, &wrong).unwrap();
        assert_eq!(outcome.population.remote_skipped, 2);
        assert_eq!(w.read(), 0);
        // Included after confirmation.
        let confirmed = AuditTargets::FolderWalkGamesOnlyWithRemote(counted(2, BYTES));
        let all = folder(w, &w.f.root, &confirmed).unwrap();
        assert_eq!(all.report.summary.exact, 3);
        assert_eq!(all.population.remote_skipped, 0);
        assert_eq!(w.read(), expected_reads(2));
    });
}

/// "Identify my games": one pass over the whole library.
#[test]
fn identifying_many_games_lists_remote_ones_without_reading_them() {
    use crate::folder_platform_check::{Candidate, check_candidates, check_candidates_with};
    on_each_storage(|w| {
        let candidates: Vec<Candidate> = [w.f.root.join("g0000.tap"), w.path(1), w.path(2)]
            .into_iter()
            .enumerate()
            .map(|(n, path)| Candidate {
                archive_id: n as i64 + 1,
                title: format!("game {n}"),
                path,
                assigned: String::new(),
                assigned_source: None,
            })
            .collect();
        let (trusted, cancel) = (TrustedRoots::none(), AtomicBool::new(false));
        let out = check_candidates(&candidates, 0, 9, &[], &trusted, &cancel, &mut |_| {});
        assert_eq!(out.checked, 3);
        let remote: Vec<i64> = out.remote.iter().map(|r| r.archive_id).collect();
        assert_eq!(remote, [2, 3]);
        assert_eq!(out.remote.iter().map(|r| r.bytes).sum::<u64>(), BYTES);
        // Not unknown, not unreadable: there is simply no result for them.
        assert_eq!((out.unreadable, out.missing, out.skipped), (0, 0, 0));
        assert!(out.unknown.iter().all(|u| u.archive_id == 1));
        let with = |remote: bool, local_archives: bool| {
            check_candidates_with(
                &candidates,
                0,
                9,
                &[],
                &trusted,
                &cancel,
                remote,
                local_archives,
                &mut |_| {},
            )
        };
        let out = with(true, false);
        assert!(out.remote.is_empty());
        assert_eq!(out.remote_read, [2, 3]);
        assert_eq!(out.unknown.len(), 3);
        // The setting for local archive collections lets nothing else in.
        assert_eq!(with(false, true).remote.len(), 2);
        // In a collection whose archives are on this computer's own disk the
        // games are read with the others, unless that is switched off.
        w.as_local_archive();
        let out = with(false, true);
        assert!(out.remote.is_empty() && out.remote_read.is_empty());
        assert_eq!(out.unknown.len(), 3);
        assert_eq!(with(false, false).remote.len(), 2);
    });
}

const CUE: &[u8] = b"FILE \"D.bin\" BINARY\n  TRACK 01 MODE1/2352\n    INDEX 01 00:00:00\n";

/// A disc's tracks are part of what is confirmed, and nothing but the disc
/// sheet is opened to learn them.
#[test]
fn a_remote_disc_is_confirmed_with_its_tracks() {
    let w = World::new(false).unwrap();
    let (cue, bin) = (w.remote.join("D.cue"), w.remote.join("D.bin"));
    std::fs::write(&cue, CUE).unwrap();
    std::fs::write(&bin, vec![0u8; 2352]).unwrap();
    let sheet = CUE.len() as u64;
    assert_eq!(remote_cost(&cue, false), Some(sheet));
    assert_eq!(remote_cost(&cue, true), Some(sheet + 2352));
    let audit = |remote: RemoteFiles| {
        let targets = catalogue_audit_targets_with([cue.clone()], &w.f.root, remote);
        folder(&w, &w.f.root, &AuditTargets::Catalogue(targets))
    };
    let only = |result: Result<DatAuditOutcome, DatAuditError>| match result {
        Err(DatAuditError::OnlyRemote { files, bytes }) => (files, bytes),
        other => panic!("{other:?}"),
    };
    assert_eq!(only(audit(RemoteFiles::Skip)), (1, sheet));
    // Confirming the sheet finds the track, and asks for that as well.
    let first = RemoteFiles::Confirmed(counted(1, sheet));
    assert_eq!(only(audit(first)), (2, sheet + 2352));
    let all = audit(RemoteFiles::Confirmed(counted(2, sheet + 2352))).unwrap();
    assert_eq!(all.files_scanned, 2);

    // Plans: the same sizes.
    w.f.add(8, "remote/D.cue", None, Some("ZX Spectrum"));
    let first = w.first(FirstMatchScope {
        include_remote: true,
        ..Default::default()
    });
    assert_eq!(
        first.plan.remote_included(),
        counted(3, BYTES + sheet + 2352)
    );
}

#[test]
fn plans_include_a_local_sheet_with_its_remote_track() {
    let w = World::new(false).unwrap();
    let track = w.f.root.join("D.bin");
    std::fs::write(&track, vec![0u8; 2352]).unwrap();
    w.f.add(8, "D.cue", Some(CUE), Some("ZX Spectrum"));
    let remote = w.remote.clone();
    FILESYSTEM_OVERRIDE.with(|hook| {
        *hook.borrow_mut() = Some(Box::new(move |path: &Path| {
            let far = path.starts_with(&remote) || path == track;
            Some(Filesystem {
                device: 1,
                id: (!far).then_some(7),
            })
        }));
    });
    let skipping = w.first(FirstMatchScope::default());
    assert_eq!(skipping.remote_skipped, counted(3, BYTES + 2352));
    let including = w.first(FirstMatchScope {
        include_remote: true,
        ..Default::default()
    });
    assert_eq!(including.plan.remote_included(), counted(3, BYTES + 2352));
    // Folder audits leave the sheet out together with its track.
    let outcome = folder(&w, &w.f.root, &AuditTargets::FolderWalk).unwrap();
    assert_eq!(outcome.population.remote_skipped, 4);
    assert!(outcome.report.entries.len() == 1, "{:?}", outcome.report);
}

/// A set of catalogues is read once and saved once per catalogue.
#[test]
fn a_set_of_catalogues_confirms_every_read_it_can_make() {
    let w = World::new(false).unwrap();
    std::fs::write(w.remote.join("p.gb"), b"abcd").unwrap();
    w.f.add(8, "remote/p.gb", None, Some("Game Boy"));
    let first = w.first(FirstMatchScope {
        include_remote: true,
        platform: Some("Game Boy"),
        ..Default::default()
    });
    assert_eq!(first.plan.groups[0].pool.len(), 2);
    assert_eq!(first.plan.remote_included(), counted(1, 4 * 4));
}

/// Size and storage are those of what a link leads to; a broken one is not
/// called remote.
#[test]
fn links_count_as_what_they_lead_to() {
    let w = World::new(false).unwrap();
    let link = w.f.root.join("link.tap");
    std::os::unix::fs::symlink(w.path(1), &link).unwrap();
    let broken = w.f.root.join("broken.tap");
    std::os::unix::fs::symlink(w.f.root.join("nowhere.tap"), &broken).unwrap();
    assert!(!is_remote(&broken));
    let outcome = folder(&w, &w.f.root, &AuditTargets::FolderWalk).unwrap();
    // The pretended mount is found by path only; a real one follows links.
    let linked = u64::from(is_remote(&link));
    assert_eq!(outcome.population.remote_skipped, 2 + linked as usize);
    assert_eq!(
        outcome.population.remote_skipped_bytes,
        BYTES + linked * BYTES / 2
    );
    assert!(
        outcome
            .unhashed
            .iter()
            .any(|u| u.path.ends_with("broken.tap"))
    );
    if let Some(w) = World::new(true) {
        let link = w.f.root.join("link.tap");
        std::os::unix::fs::symlink(w.path(1), &link).unwrap();
        let outcome = folder(&w, &w.f.root, &AuditTargets::FolderWalk).unwrap();
        assert_eq!(outcome.population.remote_skipped, 3);
        assert_eq!(outcome.population.remote_skipped_bytes, BYTES / 2 * 3);
        assert_eq!(w.read(), 0);
    }
}

/// Archives are read as files and again for their members.
#[test]
fn an_archive_counts_for_each_of_its_reads() {
    let w = World::new(false).unwrap();
    let path = w.remote.join("p.zip");
    std::fs::write(&path, b"not read").unwrap();
    assert_eq!(remote_cost(&path, true), Some(24));
    let outcome = folder(&w, &w.f.root, &AuditTargets::FolderWalk).unwrap();
    assert_eq!(outcome.population.remote_skipped_bytes, BYTES + 24);
}

/// Two saved results of one remote game are one game to include, and no
/// result that "cannot be checked".
#[test]
fn several_results_of_a_remote_game_are_one_game() {
    let blocked = |source: &str| crate::dat::reaudit::ReauditBlocked {
        archive_id: 5,
        source_id: source.into(),
        path: "/far/g.tap".into(),
        saved_verdict: "verified_single_match".into(),
        status: None,
        size_bytes: Some(10),
        block: crate::dat::reaudit::ReauditBlock::RemoteStorage,
    };
    let plan = ReauditPlan {
        blocked: vec![blocked("a"), blocked("b")],
        saved_rows: 2,
        ..Default::default()
    };
    assert_eq!(plan.remote_skipped(), counted(1, 10));
    let tally = plan.tally();
    assert_eq!((tally.skipped, tally.skipped_remote), (2, 2));
}

/// A local archive collection (an archive mount backed by a local archive,
/// answering) is local work: a check of many games reads it unless the
/// person switched that off, and then says exactly why it was skipped.
#[test]
fn local_archive_collections_are_read_unless_switched_off() {
    let w = World::new(false).unwrap();
    w.as_local_archive();
    let preview = w.f.preview();
    assert_eq!((preview.selected_games, preview.eligible_games), (3, 3));
    assert_eq!(preview.local_archive_included, counted(2, BYTES));
    assert_eq!(preview.local_archive_skipped, RemoteCount::default());
    assert_eq!(preview.remote_included, RemoteCount::default());
    assert_eq!(preview.remote_skipped, RemoteCount::default());
    assert!(preview.exclusions.is_empty(), "{:?}", preview.exclusions);
    let totals = w.execute(preview);
    assert_eq!((totals.verified, totals.saved), (3, 3));
    assert_eq!(
        (totals.remote_skipped, totals.local_archive_skipped),
        (0, 0)
    );
    assert_eq!(w.read(), expected_reads(2));

    // Switched off: skipped with the switch named, not failed, not unmatched,
    // and the saved results stay exactly as they were.
    w.forget();
    // Game 1 is local and is checked again; games 2 and 3 are skipped.
    let skipped = |w: &World| {
        w.f.dat_rows()
            .into_iter()
            .filter(|(archive, _)| *archive != 1)
            .collect::<Vec<_>>()
    };
    let before = skipped(&w);
    assert_eq!(before.len(), 2);
    let preview = w.preview_scoped(false, false);
    assert_eq!(preview.eligible_games, 1);
    assert_eq!(preview.local_archive_skipped, counted(2, BYTES));
    assert_eq!(preview.remote_skipped, counted(2, BYTES));
    assert_eq!(preview.local_archive_included, RemoteCount::default());
    assert!(
        preview
            .exclusions
            .iter()
            .all(|e| e.reason == LOCAL_ARCHIVE_NOT_READ)
    );
    assert!(LOCAL_ARCHIVE_NOT_READ.contains("Include games in local archive collections"));
    let totals = w.execute(preview);
    assert_eq!(
        (
            totals.verified,
            totals.remote_skipped,
            totals.local_archive_skipped
        ),
        (1, 2, 2)
    );
    assert_eq!((totals.no_match, totals.errors), (0, 0));
    assert_eq!(skipped(&w), before);
    assert_eq!(w.read(), 0);

    // Confirming all remote storage includes them too.
    let preview = w.preview_scoped(true, false);
    assert_eq!(preview.eligible_games, 3);
    assert_eq!(preview.local_archive_included, counted(2, BYTES));
}

/// Only an archive mount proven local and answering is local work. One whose
/// archives sit on other FUSE or network storage, or that has not answered,
/// stays remote: skipped by a check of many games, as before.
#[test]
fn an_archive_mount_not_proven_local_stays_remote() {
    let w = World::new(false).unwrap();
    let backing = w.f.dir.path().join("games.zip");
    for (fs, answers) in [("fuse.rclone", true), ("nfs4", true), ("ext4", false)] {
        set_archive_mounts(Some(archive_mount(&w.remote, &backing, fs, answers)));
        let preview = w.f.preview();
        assert_eq!(preview.eligible_games, 1, "{fs} answers={answers}");
        assert_eq!(preview.remote_skipped, counted(2, BYTES));
        assert_eq!(preview.local_archive_skipped, RemoteCount::default());
        assert_eq!(preview.local_archive_included, RemoteCount::default());
        assert!(
            preview
                .exclusions
                .iter()
                .all(|e| e.reason == REMOTE_NOT_READ)
        );
    }
    assert_eq!(w.read(), 0);
}

/// On a real Ratarmount mount of a local archive (where FUSE is available),
/// the system's own mounts are used: the games are read and verified by a
/// check of many games, and the archive is never written.
#[test]
fn a_real_ratarmount_collection_of_a_local_archive_is_checked() {
    let Some(w) = World::new(true) else {
        return;
    };
    set_archive_mounts(None);
    let archive = w.f.dir.path().join("games.zip");
    let before = std::fs::read(&archive).unwrap();
    let preview = w.f.preview();
    assert_eq!(preview.eligible_games, 3, "{:?}", preview.exclusions);
    assert_eq!(preview.local_archive_included.games, 2);
    let totals = w.execute(preview);
    assert_eq!(totals.verified, 3);
    assert_eq!(std::fs::read(&archive).unwrap(), before);
}

/// An archive there is not even asked what is in it, unless the person wants it
/// checked.
#[test]
fn a_large_archive_on_remote_storage_is_not_opened_unasked() {
    use crate::dat::library_verification::tests::{ASKED_FOR_CONTENTS, SIZES_INSIDE};
    let w = World::new(false).unwrap();
    let zip = crate::synthetic_media::stored_zip(&[("game.tap", body(1).as_slice())]);
    std::fs::write(w.remote.join("large.zip"), zip).unwrap();
    w.f.add(4, "remote/large.zip", None, Some("ZX Spectrum"));
    let reason = |p: &VerificationPreview| {
        let of = p.exclusions.iter().find(|e| e.path.ends_with("large.zip"));
        of.expect("it is listed").reason.clone()
    };
    SIZES_INSIDE.set(Some((0, 5)));
    let by_itself = w.preview_scoped(false, true);
    let opened_by_itself = ASKED_FOR_CONTENTS.get();
    let asked = w.preview_scoped(true, true);
    SIZES_INSIDE.set(None);
    assert_eq!((opened_by_itself, ASKED_FOR_CONTENTS.get()), (0, 1));
    assert_eq!(reason(&by_itself), REMOTE_NOT_READ);
    assert_eq!(by_itself.remote_skipped.games, 3);
    assert!(
        reason(&asked).contains("the limit is"),
        "{}",
        reason(&asked)
    );
    assert_eq!(asked.remote_included.games, 2);
}

/// A game link into remote storage is treated like a game file kept there
/// (owner, 2027-01-02: links to authorised game storage are followed): a check
/// of many games leaves it alone, and it is read where the person asked.
#[test]
fn a_link_into_remote_storage_is_read_only_when_asked_for() {
    let w = World::new(false).unwrap();
    let target = w.remote.join("g0001.tap");
    let link = w.f.root.join("link.tap");
    std::os::unix::fs::symlink("remote/other.tap", &link).unwrap();
    std::fs::copy(&target, w.remote.join("other.tap")).unwrap();
    w.f.add(4, "link.tap", None, Some("ZX Spectrum"));

    let by_itself = w.preview_scoped(false, true);
    let excluded = by_itself.exclusions.iter().find(|e| e.path == link);
    assert_eq!(
        excluded.expect("the link is listed").reason,
        REMOTE_NOT_READ
    );
    assert!(!by_itself.eligible_paths().any(|p| p == link));
    assert_eq!(by_itself.remote_skipped.games, 3);

    let asked = w.preview_scoped(true, true);
    assert!(asked.eligible_paths().any(|p| p == link));
    assert_eq!(asked.remote_included.games, 3);

    // A game below a linked folder that leads there is treated the same.
    std::os::unix::fs::symlink("remote", w.f.root.join("linked")).unwrap();
    std::fs::copy(&target, w.remote.join("below.tap")).unwrap();
    w.f.add(5, "linked/below.tap", None, Some("ZX Spectrum"));
    let below = w.f.root.join("linked/below.tap");
    let by_itself = w.preview_scoped(false, true);
    let excluded = by_itself.exclusions.iter().find(|e| e.path == below);
    assert_eq!(excluded.expect("it is listed").reason, REMOTE_NOT_READ);
    assert_eq!(by_itself.remote_skipped.games, 4);
    let asked = w.preview_scoped(true, true);
    assert!(asked.eligible_paths().any(|p| p == below));
    assert_eq!(asked.remote_included.games, 4);

    // A link to nothing stays unread, with its reason.
    std::fs::remove_file(w.remote.join("other.tap")).unwrap();
    let gone = w.preview_scoped(true, true);
    assert!(gone.exclusions.iter().any(|e| e.path == link));
    assert!(!gone.eligible_paths().any(|p| p == link));
}
