use super::*;
use std::fs;

fn seven_zip(path: &Path, files: &[&str]) {
    use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
    let mut writer = ArchiveWriter::new(fs::File::create(path).unwrap()).unwrap();
    for name in files {
        let bytes = name.as_bytes();
        let mut entry = ArchiveEntry::new_file(name);
        entry.size = bytes.len() as u64;
        writer
            .push_archive_entry(entry, Some(std::io::Cursor::new(bytes)))
            .unwrap();
    }
    writer.finish().unwrap();
}

/// What is said of an archive holding `files`, matched by `checked`.
fn said(files: &[&str], checked: Option<&str>) -> Result<(), TitleOnly> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Made Up Game.7z");
    seven_zip(&path, files);
    let before = fs::read(&path).unwrap();
    let said = one_local_game(&path, "SNES", checked, &AtomicBool::new(false));
    assert_eq!(fs::read(&path).unwrap(), before, "only read");
    said
}

#[test]
fn one_game_with_its_papers_may_be_renamed() {
    assert_eq!(said(&["Game.sfc"], Some("Game.sfc")), Ok(()));
    assert_eq!(said(&["Game.sfc"], None), Ok(()));
    assert_eq!(said(&["Game.sfc", "read me.TXT", "box.png"], None), Ok(()));
}

#[test]
fn a_collection_or_an_archive_with_other_files_keeps_its_name() {
    let several = Err(TitleOnly::SeveralGames);
    assert_eq!(said(&["One.sfc", "Two.sfc"], Some("One.sfc")), several);
    // The game is known, but nobody can say what the other file is.
    assert_eq!(said(&["Game.sfc", "other.xyz"], None), several);
    assert_eq!(said(&["other.xyz"], None), several);
}

#[test]
fn an_archive_that_holds_another_game_than_was_checked_keeps_its_name() {
    assert_eq!(
        said(&["New.sfc"], Some("Old.sfc")),
        Err(TitleOnly::ChangedSinceCheck)
    );
}

#[test]
fn parts_of_a_split_archive_keep_their_names() {
    for name in [
        "Game.part1.rar",
        "Game.part02.RAR",
        "Game.r00",
        "Game.7z.001",
    ] {
        assert_eq!(
            named_as_one_archive(Path::new(name)),
            Err(TitleOnly::Split),
            "{name}"
        );
    }
    for name in ["Game.rar", "The part.rar", "Game.part.rar"] {
        assert_eq!(
            named_as_one_archive(Path::new(name)),
            Ok(Format::Rar),
            "{name}"
        );
    }
    assert_eq!(
        named_as_one_archive(Path::new("Game.7Z")),
        Ok(Format::SevenZip)
    );
    // The first file of an old split RAR is named like a whole one.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("Game.rar");
    fs::write(&path, b"Rar!\x1a\x07\x01\x00").unwrap();
    fs::write(dir.path().join("Game.r00"), b"x").unwrap();
    assert_eq!(
        one_local_game(&path, "SNES", None, &AtomicBool::new(false)),
        Err(TitleOnly::Split)
    );
}

#[test]
fn a_damaged_or_misnamed_archive_or_a_link_keeps_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let never = AtomicBool::new(false);
    let unreadable = Err(TitleOnly::Unreadable);
    let damaged = dir.path().join("Damaged.7z");
    fs::write(&damaged, [0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C, 0, 0]).unwrap();
    assert_eq!(one_local_game(&damaged, "SNES", None, &never), unreadable);
    let whole = dir.path().join("Whole.7z");
    seven_zip(&whole, &["Game.sfc"]);
    let misnamed = dir.path().join("Misnamed.rar");
    fs::copy(&whole, &misnamed).unwrap();
    assert_eq!(one_local_game(&misnamed, "SNES", None, &never), unreadable);
    let link = dir.path().join("Link.7z");
    std::os::unix::fs::symlink(&whole, &link).unwrap();
    assert_eq!(one_local_game(&link, "SNES", None, &never), unreadable);
}

#[test]
fn an_archive_nobody_checked_or_that_is_mounted_keeps_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
    let path = root.join("Game.7z");
    seven_zip(&path, &["Game.sfc"]);
    let none = ArchiveMounts::default();
    assert_eq!(
        known(&db, 1, &path, &none).unwrap(),
        Err(TitleOnly::NotIdentified)
    );
    let info = format!("1 2 0:1 / {}/shown rw - fuse ratarmount rw", root.display());
    let program = vec![vec![
        "ratarmount".to_string(),
        path.display().to_string(),
        format!("{}/shown", root.display()),
    ]];
    let mounts = ArchiveMounts::parse_with(&info, &program);
    assert_eq!(
        known(&db, 1, &path, &mounts).unwrap(),
        Err(TitleOnly::Mounted)
    );
    // Which archive a mount serves cannot always be told: then none is moved.
    let unknown = ArchiveMounts::parse_with(&info, &[]);
    assert_eq!(
        known(&db, 1, &path, &unknown).unwrap(),
        Err(TitleOnly::Mounted)
    );
    let inside = root.join("shown/Game.7z");
    assert_eq!(
        known(&db, 1, &inside, &mounts).unwrap(),
        Err(TitleOnly::Mounted)
    );
}

/// Renames through the one-game rename, whose Apply every list uses.
mod renamed {
    use super::super::super::library_identity_summary as saved;
    use super::*;
    use crate::dat::rom_organisation::game_rename::{
        ApprovalSurface, GameRenamePreview, Refusal, RefusalKind, RetroArchSaveLocations,
        apply_game_rename, approve_preview, preview_rename_refusal, undo_rename_by_id,
    };
    use crate::identity_source::hashing::FileFingerprint;
    use crate::recovery::prepared_media::{FILESYSTEM_OVERRIDE, Filesystem};
    use sha2::{Digest, Sha256};

    /// Folders for temporary files say nothing of their drive on some hosts.
    struct OrdinaryDisk;
    impl OrdinaryDisk {
        fn pretend() -> Self {
            let disk = |_: &Path| {
                Some(Filesystem {
                    device: 1,
                    id: Some(42),
                })
            };
            FILESYSTEM_OVERRIDE.with(|hook| *hook.borrow_mut() = Some(Box::new(disk)));
            Self
        }
    }
    impl Drop for OrdinaryDisk {
        fn drop(&mut self) {
            FILESYSTEM_OVERRIDE.with(|hook| *hook.borrow_mut() = None);
        }
    }

    struct Lib {
        _disk: OrdinaryDisk,
        _dir: tempfile::TempDir,
        root: PathBuf,
        db: Database,
        id: i64,
        game: PathBuf,
    }

    /// A 7z of `files` in the library, on `platform`, matched by `Game.sfc`.
    fn library(files: &[&str], platform: &str) -> Lib {
        let disk = OrdinaryDisk::pretend();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let games = root.join("games");
        fs::create_dir_all(&games).unwrap();
        let game = games.join("Old Name.7z");
        seven_zip(&game, files);
        let mut db = Database::open_or_create(root.join("library.sqlite3")).unwrap();
        db.register_source_folders(std::slice::from_ref(&games))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let archive = crate::Archive::from_path_in_root(&game, &games).unwrap();
        let id = db
            .upsert_archive(folder, &games, &archive)
            .unwrap()
            .archive_id;
        db.set_manual_platform(id, platform).unwrap();
        let mut lib = Lib {
            _disk: disk,
            _dir: dir,
            root,
            db,
            id,
            game,
        };
        lib.checked();
        lib
    }

    impl Lib {
        /// The file as it is now was matched to one game.
        fn checked(&mut self) {
            let sha1 = "a94a8fe5ccb19ba61c4c0873d391e987982fbbd3".to_string();
            let row = saved::PersistedLibraryDatIdentity {
                verification_state: DatVerificationState::VerifiedSingleMatch {
                    algorithm: "SHA-1".into(),
                },
                source: saved::DatSourceProvenance {
                    source_id: "src".into(),
                    source_name: "Made Up".into(),
                    ecosystem: None,
                    variant: None,
                    source_revision: Some("v1".into()),
                    catalogue_sha256: Some("aa11".into()),
                    author: None,
                    configured_platform: Some("SNES".into()),
                    catalogue_names: vec!["cat".into()],
                    dat_path: "/dats/src.dat".into(),
                },
                canonical: saved::DatCanonicalIdentity {
                    canonical_dat_name: Some("Made Up Game (USA)".into()),
                    canonical_rom_name: Some("Made Up Game (USA).sfc".into()),
                    region: None,
                    revision: None,
                },
                hash_evidence: saved::DatHashEvidenceSummary {
                    matched_algorithm: Some("SHA-1".into()),
                    matched_value: Some(sha1.clone()),
                    available_algorithms: vec!["SHA-1".into()],
                },
                ambiguous_candidates: Vec::new(),
                candidate_provenance: Vec::new(),
                matched_entries: vec![saved::DurableDatEntryRef {
                    source_id: "src".into(),
                    game_name: "Made Up Game (USA)".into(),
                    rom_name: Some("Made Up Game (USA).sfc".into()),
                    checksums: vec![("SHA-1".into(), sha1.clone())],
                }],
                audited_hashes: saved::LibraryItemHashes {
                    size_bytes: Some(fs::metadata(&self.game).unwrap().len()),
                    crc32: None,
                    md5: None,
                    sha1: Some(sha1),
                    sha256: None,
                },
                audited_at: "2026-06-01T00:00:00Z".into(),
                completeness: saved::DatAuditCompleteness::Exhaustive,
                archive_member: Some(saved::ArchiveMemberProvenance {
                    member_name: "Game.sfc".into(),
                    member_index: 0,
                    archive_format: "7z".into(),
                    algorithm: "SHA-1".into(),
                    cue_sheet_differs: false,
                }),
                disc_members: Vec::new(),
                disc_member_hashes: Vec::new(),
                audit_file: FileFingerprint::observe(&self.game),
                raw_disks_as_dim: false,
                saved_without_read_at: None,
                also_listed_as: Vec::new(),
                person_choice: None,
            };
            self.db.persist_library_dat_identity(self.id, &row).unwrap();
        }

        fn preview(&self, name: &str) -> Result<GameRenamePreview, Refusal> {
            let saves = RetroArchSaveLocations::default();
            preview_rename_refusal(&self.db, &self.game, name, 1, &saves, false)
        }

        fn apply(&self, preview: &GameRenamePreview) -> Result<String, String> {
            apply_game_rename(
                preview,
                &approve_preview(&[preview], ApprovalSurface::RenamePageButton),
                &self.db,
                &self.root.join("journal"),
                &AtomicBool::new(false),
                &RetroArchSaveLocations::default(),
            )
            .map(|outcome| outcome.transaction.transaction_id)
        }

        fn is_at(&self, path: &Path) -> bool {
            self.db.find_archive_id_by_absolute_path(path).unwrap() == Some(self.id)
        }
    }

    fn sum(path: &Path) -> Vec<u8> {
        Sha256::digest(fs::read(path).unwrap()).to_vec()
    }

    fn held(result: Result<GameRenamePreview, Refusal>) -> (Option<RefusalKind>, String) {
        let refusal = result.map(|_| ()).unwrap_err();
        (refusal.kind, refusal.reason)
    }

    #[test]
    fn one_checked_game_gets_its_name_with_the_same_bytes_and_undo_puts_it_back() {
        let lib = library(&["Game.sfc", "readme.txt"], "SNES");
        let before = sum(&lib.game);
        let preview = lib.preview("Made Up Game (USA)").unwrap();
        assert!(preview.is_single_archive());
        assert!(lib.game.exists(), "a preview changes nothing");
        let id = lib.apply(&preview).unwrap();
        let new = lib.game.with_file_name("Made Up Game (USA).7z");
        assert!(!lib.game.exists());
        assert_eq!(sum(&new), before);
        assert!(lib.is_at(&new), "the same library entry");

        undo_rename_by_id(&lib.root.join("journal"), &id, &AtomicBool::new(false)).unwrap();
        assert!(!new.exists());
        assert_eq!(sum(&lib.game), before);
        assert!(lib.is_at(&lib.game));
    }

    #[test]
    fn its_retroarch_save_goes_with_it_and_comes_back() {
        let lib = library(&["Game.sfc"], "SNES");
        let save = lib.game.with_extension("srm");
        fs::write(&save, b"progress").unwrap();
        let id = lib.apply(&lib.preview("New Name").unwrap()).unwrap();
        let moved = lib.game.with_file_name("New Name.srm");
        assert_eq!(fs::read(&moved).unwrap(), b"progress");
        assert!(!save.exists());
        undo_rename_by_id(&lib.root.join("journal"), &id, &AtomicBool::new(false)).unwrap();
        assert_eq!(fs::read(&save).unwrap(), b"progress");
        assert!(lib.game.exists() && !moved.exists());
    }

    /// CALIBURN C3: the second look refuses, so neither the game nor its
    /// save gets another name.
    #[test]
    fn when_the_second_look_refuses_the_save_stays_with_its_game() {
        let lib = library(&["Game.sfc", "Second.sfc"], "SNES");
        let save = lib.game.with_extension("srm");
        fs::write(&save, b"progress").unwrap();
        let preview = lib.preview("New Name").unwrap();
        let error = lib.apply(&preview).unwrap_err();
        assert!(error.contains(TitleOnly::SeveralGames.why()), "{error}");
        assert!(lib.game.exists() && lib.is_at(&lib.game));
        assert_eq!(fs::read(&save).unwrap(), b"progress");
        for name in ["New Name.7z", "New Name.srm"] {
            assert!(!lib.game.with_file_name(name).exists(), "{name}");
        }
    }

    /// CALIBURN C1: a plan that was written down and read back is unproved.
    #[test]
    fn a_plan_read_back_no_longer_says_an_archive_was_confirmed() {
        use crate::dat::rom_organisation::{
            OrganisationMode, OrganisationPlan, confirm_bulk_archives, kept_file_names,
            show_bulk_archives,
        };
        let lib = library(&["Game.sfc"], "SNES");
        let approved = std::collections::BTreeSet::from([lib.game.to_string_lossy().into_owned()]);
        let mut plan = bulk_plan(&lib, "New Name.7z", OrganisationMode::RenameInPlace);
        show_bulk_archives(&mut plan, &lib.db).unwrap();
        confirm_bulk_archives(&mut plan, &approved, &lib.db, &AtomicBool::new(false)).unwrap();
        assert!(kept_file_names(&plan, &approved).is_empty());
        let text = serde_json::to_string(&plan).unwrap();
        let read: OrganisationPlan = serde_json::from_str(&text).unwrap();
        assert_eq!(kept_file_names(&read, &approved), [lib.game.clone()]);
    }

    /// The plan of the bulk page for this one file, in `mode`.
    fn bulk_plan(
        lib: &Lib,
        name: &str,
        mode: crate::dat::rom_organisation::OrganisationMode,
    ) -> crate::dat::rom_organisation::OrganisationPlan {
        use crate::dat::rom_organisation::{
            OrganisationCandidate, OrganisationPlanRequest, build_organisation_plan,
            build_rename_plan_from_evidence,
        };
        let rename = mode == crate::dat::rom_organisation::OrganisationMode::RenameInPlace;
        let evidence = lib.db.current_platform_identity_evidence(lib.id, 1);
        let candidates = [OrganisationCandidate {
            source_path: lib.game.clone(),
            resolution: crate::platform::identity::resolve_platform_identity(1, evidence.unwrap()),
            canonical_name: rename.then(|| name.to_string()),
            content_classification: None,
            original_metadata: Default::default(),
        }];
        let master = lib.root.join("master");
        fs::create_dir_all(&master).unwrap();
        let request = OrganisationPlanRequest {
            master_root: if rename { &lib.root } else { &master },
            mode,
            content_policy: crate::dat::classification::ContentSelectionPolicy::AllEntries,
            candidates: &candidates,
            generation: 1,
            unknown_folder: None,
            preferred_folders: None,
            link_target_roots: None,
        };
        if !rename {
            return build_organisation_plan(&request);
        }
        let digest = sha1::Sha1::digest(fs::read(&lib.game).unwrap());
        let raw = digest.iter().map(|b| format!("{b:02x}")).collect();
        let raw = std::collections::HashMap::from([(lib.game.clone(), raw)]);
        let mut ignore = |_: crate::job_progress::JobProgress| {};
        let mut progress = crate::job_progress::ProgressReporter::new(&mut ignore);
        build_rename_plan_from_evidence(&request, &raw, None, &mut progress).unwrap()
    }

    #[test]
    fn the_bulk_page_renames_it_with_its_save_only_after_both_looks() {
        use crate::dat::rom_organisation::rename_guard::bulk_save_entries;
        use crate::dat::rom_organisation::{
            OrganisationMode, OrganisationStatus, build_organisation_transaction,
            confirm_bulk_archives, kept_file_names, prepare_organisation_catalogue,
            show_bulk_archives,
        };
        let never = AtomicBool::new(false);
        let lib = library(&["Game.sfc"], "SNES");
        fs::write(lib.game.with_extension("srm"), b"progress").unwrap();
        let approved = std::collections::BTreeSet::from([lib.game.to_string_lossy().into_owned()]);
        let saves = |plan: &_| {
            let found = bulk_save_entries(&lib.db, plan, &approved, &Default::default());
            found.unwrap().entries.len()
        };
        let mode = OrganisationMode::RenameInPlace;

        // Without the look at the library's records the row is refused.
        let mut plan = bulk_plan(&lib, "New Name.7z", mode);
        prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
        assert_eq!(plan.entries[0].status, OrganisationStatus::Unsupported);

        let mut plan = bulk_plan(&lib, "New Name.7z", mode);
        show_bulk_archives(&mut plan, &lib.db).unwrap();
        prepare_organisation_catalogue(&mut plan, &lib.db).unwrap();
        assert_eq!(plan.entries[0].status, OrganisationStatus::Suggested);
        // Shown is not enough at Apply: name and save stay.
        assert_eq!(kept_file_names(&plan, &approved), [lib.game.clone()]);
        assert_eq!(saves(&plan), 0);
        assert!(build_organisation_transaction(&plan, &approved, 1).is_err());

        let held = confirm_bulk_archives(&mut plan, &approved, &lib.db, &never).unwrap();
        assert_eq!(held, []);
        assert!(kept_file_names(&plan, &approved).is_empty());
        assert_eq!(saves(&plan), 1);
        let built = build_organisation_transaction(&plan, &approved, 1).unwrap();
        assert_eq!(built.entries.len(), 1);
        assert_eq!(
            built.entries[0].destination_path,
            lib.game.with_file_name("New Name.7z")
        );
    }

    #[test]
    fn the_bulk_page_says_why_one_keeps_its_name_and_a_move_still_moves_it() {
        use crate::dat::rom_organisation::{
            OrganisationMode, OrganisationStatus, confirm_bulk_archives, kept_file_names,
            show_bulk_archives,
        };
        let never = AtomicBool::new(false);
        let mode = OrganisationMode::RenameInPlace;
        let lib = library(&["Game.sfc", "Second.sfc"], "SNES");
        let approved = std::collections::BTreeSet::from([lib.game.to_string_lossy().into_owned()]);
        let mut plan = bulk_plan(&lib, "New Name.7z", mode);
        show_bulk_archives(&mut plan, &lib.db).unwrap();
        let held = confirm_bulk_archives(&mut plan, &approved, &lib.db, &never).unwrap();
        assert_eq!(held, [(lib.game.clone(), TitleOnly::SeveralGames)]);
        assert_eq!(kept_file_names(&plan, &approved), [lib.game.clone()]);

        // Changed since it was checked: said in the preview.
        fs::remove_file(&lib.game).unwrap();
        seven_zip(&lib.game, &["Game.sfc", "Second.sfc", "Third.sfc"]);
        let mut plan = bulk_plan(&lib, "New Name.7z", mode);
        show_bulk_archives(&mut plan, &lib.db).unwrap();
        assert_eq!(plan.entries[0].status, OrganisationStatus::Unsupported);
        let why = TitleOnly::ChangedSinceCheck.refusal();
        assert_eq!(plan.entries[0].reason.as_deref(), Some(why.as_str()));

        // A move into its system's folder, under the name it has.
        let mut plan = bulk_plan(&lib, "", OrganisationMode::MoveRealFile);
        show_bulk_archives(&mut plan, &lib.db).unwrap();
        let entry = &plan.entries[0];
        assert_eq!(entry.status, OrganisationStatus::Suggested, "{entry:?}");
        assert_eq!(entry.destination_path.file_name(), lib.game.file_name());
        assert_ne!(entry.destination_path, lib.game);
    }

    #[test]
    fn what_changed_after_the_preview_is_found_before_the_rename() {
        // Another archive under the same name.
        let lib = library(&["Game.sfc"], "SNES");
        let preview = lib.preview("New Name").unwrap();
        fs::remove_file(&lib.game).unwrap();
        seven_zip(&lib.game, &["Game.sfc", "Second.sfc"]);
        assert!(lib.apply(&preview).is_err());
        assert!(lib.game.exists());
        let kind = Some(RefusalKind::TitleOnly(TitleOnly::ChangedSinceCheck));
        assert_eq!(held(lib.preview("New Name")).0, kind);

        // A later part of a split archive appeared beside it.
        let lib = library(&["Game.sfc"], "SNES");
        let preview = lib.preview("New Name").unwrap();
        fs::write(lib.game.with_file_name("Old Name.7z.002"), b"x").unwrap();
        let said = lib.apply(&preview).unwrap_err();
        assert!(said.contains(TitleOnly::Split.why()), "{said}");
        assert!(lib.game.exists());
    }

    #[test]
    fn what_only_the_inside_shows_is_refused_at_apply() {
        let lib = library(&["Game.sfc", "Second.sfc"], "SNES");
        let preview = lib.preview("New Name").unwrap();
        let never = AtomicBool::new(false);
        let mounts = ArchiveMounts::default();
        let why = preview.archive_refusal(&lib.db, &mounts, &never).unwrap();
        assert_eq!(why, Some(TitleOnly::SeveralGames));
        let said = lib.apply(&preview).unwrap_err();
        assert!(said.contains(TitleOnly::SeveralGames.why()), "{said}");
        assert!(lib.game.exists());
    }

    #[test]
    fn an_arcade_archive_and_a_plan_without_evidence_keep_their_names() {
        let lib = library(&["Game.sfc"], "Daphne");
        assert!(lib.preview("New Name").is_err());

        // A preview of an older build, or of a route that never asked.
        let lib = library(&["Game.sfc"], "SNES");
        let mut preview = lib.preview("New Name").unwrap();
        for entry in &mut preview.plan.entries {
            entry.deferred_capture.as_mut().unwrap().single_archive = None;
        }
        assert!(lib.apply(&preview).is_err());
        assert!(lib.game.exists());
    }

    #[test]
    fn an_archive_nobody_checked_says_so_by_its_kind() {
        let lib = library(&["Game.sfc"], "SNES");
        let other = lib.game.with_file_name("Unchecked.7z");
        seven_zip(&other, &["Game.sfc"]);
        let games = lib.root.join("games");
        let mut db = Database::open_or_create(lib.db.path()).unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let archive = crate::Archive::from_path_in_root(&other, &games).unwrap();
        db.upsert_archive(folder, &games, &archive).unwrap();
        let saves = RetroArchSaveLocations::default();
        let (kind, said) = held(preview_rename_refusal(&db, &other, "New", 1, &saves, false));
        let not = TitleOnly::NotIdentified;
        assert_eq!(kind, Some(RefusalKind::TitleOnly(not)));
        assert_eq!(said, not.refusal());
    }
}
