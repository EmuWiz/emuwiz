//! Disposable game files and shared inventory projections; no live config or database.
use super::*;
use archivefs_core::PersistedArchive;
use archivefs_core::dat::catalogue_selection::{CatalogueInventoryInputs, EvidenceValue};
use archivefs_core::dat::managed_sources::ManagedDatSources;
use archivefs_core::dat::sources::{
    DatHealthState, DatSourceEntry, DatSourceKind, DatSourceRegistry,
};
use eframe::egui;

struct Fixture {
    _dir: tempfile::TempDir,
    game: Game,
    catalogues: Vec<InstalledCatalogueSummary>,
}

fn fixture(platform: &str, extension: &str) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(format!("game.{extension}"));
    std::fs::write(&path, b"disposable game content").unwrap();
    let metadata = std::fs::metadata(&path).unwrap();
    let game = Game::from_archive(PersistedArchive {
        id: 1,
        source_folder_id: 1,
        relative_path: path.file_name().unwrap().into(),
        absolute_path: path,
        archive_kind: "direct_game_image".into(),
        display_name: "Game".into(),
        normalized_name: "game".into(),
        size_bytes: Some(metadata.len()),
        modified_time_unix_seconds: Some(
            metadata
                .modified()
                .unwrap()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_secs() as i64,
        ),
        platform: Some(platform.into()),
        platform_source: Some("fixture".into()),
        last_known_health: "pending".into(),
        last_seen_at: "fixture".into(),
        last_verified_missing_at: None,
        identity_report: None,
    });
    let dat = dir.path().join("catalogue.dat");
    std::fs::write(
        &dat,
        "<datafile><header><name>Fixture</name></header></datafile>",
    )
    .unwrap();
    // A recorded validation is fixture evidence, never derived from the count
    // of installed catalogues. The guidance layer itself must not parse DATs.
    let mut entry = DatSourceEntry::new(
        "fixture".into(),
        "Fixture DAT".into(),
        dat,
        DatSourceKind::File,
    );
    entry.platform = Some(platform.into());
    entry.health.state = Some(DatHealthState::Valid);
    let mut registry = DatSourceRegistry::new();
    registry.add(entry).unwrap();
    let catalogues = list_installed_catalogues(CatalogueInventoryInputs {
        local_registry: &registry,
        managed_sources: &ManagedDatSources::new(),
        managed_root: dir.path(),
        limits: Default::default(),
    });
    assert_eq!(catalogues[0].availability, CatalogueAvailability::Ready);
    Fixture {
        _dir: dir,
        game,
        catalogues,
    }
}

const SYSTEMS: [(&str, &str); 4] = [
    ("BBC Micro", "ssd"),
    ("Amiga", "adf"),
    ("ZX Spectrum", "tzx"),
    ("PS1", "cue"),
];

#[test]
fn ready_dat_installation_never_verifies_any_of_the_four_systems() {
    for (platform, extension) in SYSTEMS {
        let f = fixture(platform, extension);
        let result = explain(
            &f.game,
            true,
            true,
            0,
            DatProvenanceFreshness::Unknown,
            Ok(&f.catalogues),
            None,
        );
        assert_eq!(result.reason, "Audit not yet performed", "{platform}");
        assert_eq!(result.action, Action::Audit);
        assert!(result.explanation.contains("do not check game content"));
        assert!(result.explanation.contains("preview eligible files"));
        // A one-game action opens the one-game check, never the platform.
        assert_eq!(
            result.action.route(&f.game),
            super::super::routes::Route::GameCheck(f.game.archive.id)
        );
    }
}

#[test]
fn every_system_has_truthful_guidance_for_assignment_validation_and_audit_results() {
    for (platform, extension) in SYSTEMS {
        let mut f = fixture(platform, extension);
        let missing = explain(
            &f.game,
            true,
            true,
            0,
            DatProvenanceFreshness::Unknown,
            Ok(&[]),
            None,
        );
        assert_eq!(
            (missing.reason, missing.action),
            ("No trusted DAT configured", Action::SelectDat)
        );
        let saved = f.catalogues[0].availability.clone();
        for availability in [
            CatalogueAvailability::NeedsValidation {
                reason: "Not validated yet".into(),
            },
            CatalogueAvailability::Missing {
                reason: "Catalogue file is missing".into(),
            },
            CatalogueAvailability::Corrupt {
                reason: "Invalid DAT".into(),
            },
            CatalogueAvailability::StaleManagedState {
                reason: "Snapshot unavailable".into(),
            },
        ] {
            f.catalogues[0].availability = availability;
            let result = explain(
                &f.game,
                true,
                true,
                0,
                DatProvenanceFreshness::Unknown,
                Ok(&f.catalogues),
                None,
            );
            assert_eq!(result.reason, "Catalogue not validated or unavailable");
            assert_eq!(result.action, Action::Validate);
        }
        f.catalogues[0].availability = saved;
        f.game.dat_state = Some(LibraryDatState::NoMatch);
        let result = explain(
            &f.game,
            true,
            true,
            1,
            DatProvenanceFreshness::Unknown,
            Ok(&f.catalogues),
            None,
        );
        assert_eq!(
            (result.reason, result.action),
            ("No catalogue match", Action::Recheck)
        );
        assert!(
            result
                .explanation
                .contains("does not prove the file is corrupt")
        );
        for weak in [
            LibraryDatState::Probable,
            LibraryDatState::Ambiguous,
            LibraryDatState::Verified,
        ] {
            f.game.dat_state = Some(weak);
            assert_eq!(
                explain(
                    &f.game,
                    true,
                    true,
                    1,
                    DatProvenanceFreshness::Unknown,
                    Ok(&f.catalogues),
                    None
                )
                .reason,
                "Audit needs review"
            );
        }
        f.game.dat_exact = Some(Some("TOSEC"));
        let result = explain(
            &f.game,
            true,
            true,
            1,
            DatProvenanceFreshness::Current,
            Ok(&f.catalogues),
            None,
        );
        assert_eq!((result.reason, result.action), ("Verified", Action::Review));
        assert_eq!(
            result.action.route(&f.game),
            super::super::routes::Route::ReviewIdentity(1)
        );
    }
}

#[test]
fn changed_missing_or_stale_evidence_overrides_a_saved_exact_flag() {
    for (platform, extension) in SYSTEMS {
        let mut f = fixture(platform, extension);
        f.game.dat_exact = Some(None);
        for (present, unchanged, stale) in [
            (false, false, false),
            (true, false, false),
            (true, true, true),
        ] {
            let result = explain(
                &f.game,
                present,
                unchanged,
                1,
                if stale {
                    DatProvenanceFreshness::Stale
                } else {
                    DatProvenanceFreshness::Unknown
                },
                Ok(&f.catalogues),
                None,
            );
            assert_eq!(
                (result.reason, result.action),
                ("File evidence stale or changed", Action::Recheck)
            );
        }
    }
}

#[test]
fn explicit_preview_exclusion_is_preserved_without_guessing_from_media_extension() {
    for (platform, extension) in SYSTEMS {
        let f = fixture(platform, extension);
        let result = explain(
            &f.game,
            true,
            true,
            0,
            DatProvenanceFreshness::Unknown,
            Ok(&f.catalogues),
            Some("not represented by the selected catalogue"),
        );
        assert_eq!(
            result.reason,
            "File format unsupported for exact verification"
        );
        assert!(
            result
                .explanation
                .contains("not represented by the selected catalogue")
        );
        assert_eq!(result.action, Action::SelectDat);
        // No exclusion from the owning preview means eligibility is unknown,
        // not an invented format refusal based on SSD/ADF/TZX/CUE suffixes.
        assert_eq!(
            explain(
                &f.game,
                true,
                true,
                0,
                DatProvenanceFreshness::Unknown,
                Ok(&f.catalogues),
                None
            )
            .reason,
            "Audit not yet performed"
        );
    }
}

#[test]
fn hundreds_of_unrelated_or_unresolved_catalogues_do_not_assign_a_dat() {
    let mut f = fixture("BBC Micro", "ssd");
    f.catalogues[0].platform = EvidenceValue::Assigned("Amiga".into());
    let mut rows = vec![f.catalogues[0].clone(); 400];
    rows[1].platform = EvidenceValue::Unknown;
    rows[2].platform = EvidenceValue::Ambiguous(vec!["BBC Micro".into(), "Amiga".into()]);
    let mut disabled = f.catalogues[0].clone();
    disabled.platform = EvidenceValue::Confirmed("BBC Micro".into());
    disabled.enabled = false;
    rows.push(disabled);
    let result = explain(
        &f.game,
        true,
        true,
        0,
        DatProvenanceFreshness::Unknown,
        Ok(&rows),
        None,
    );
    assert_eq!(result.reason, "Catalogue system coverage unresolved");
    assert_eq!(result.action, Action::SelectDat);
}

#[test]
fn an_unusable_saved_check_or_inventory_error_is_not_not_checked_or_no_match() {
    let f = fixture("Amiga", "adf");
    assert_eq!(
        explain(
            &f.game,
            true,
            true,
            1,
            DatProvenanceFreshness::Unknown,
            Ok(&f.catalogues),
            None
        )
        .reason,
        "Audit has no usable exact result"
    );
    assert_eq!(
        explain(
            &f.game,
            true,
            true,
            0,
            DatProvenanceFreshness::Unknown,
            Err("unreadable inventory"),
            None
        )
        .reason,
        "Catalogue status unavailable"
    );
}

#[test]
fn guidance_rendering_names_the_reason_and_navigation_action() {
    let context = egui::Context::default();
    let f = fixture("PS1", "cue");
    let guidance = explain(
        &f.game,
        true,
        true,
        0,
        DatProvenanceFreshness::Unknown,
        Ok(&f.catalogues),
        None,
    );
    let output = context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 500.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show(ui, &guidance, Action::Audit, None, false);
            });
        },
    );
    fn gather(shape: &egui::Shape, texts: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(t) => texts.push(t.galley.text().to_string()),
            egui::Shape::Vec(shapes) => {
                for shape in shapes {
                    gather(shape, texts);
                }
            }
            _ => (),
        }
    }
    let mut texts = Vec::new();
    for shape in output.shapes {
        gather(&shape.shape, &mut texts);
    }
    assert!(
        texts
            .iter()
            .any(|t| t == "Catalogue check: Not checked yet"),
        "{texts:?}"
    );
    // The one-game check has one button, under "More for this game"; the
    // card names it rather than repeating it.
    assert!(!texts.iter().any(|t| t == "Verify this game"), "{texts:?}");
    assert!(
        texts
            .iter()
            .any(|t| t == "To check it, use Verify this game under More for this game."),
        "{texts:?}"
    );
    assert!(texts.iter().any(|t| t == "Technical details"));
    // Catalogue details stay behind the collapsed section, and a ready
    // catalogue is never presented as a verified game.
    assert!(!texts.iter().any(|t| t.contains("Audit not yet performed")));
    assert!(
        !texts
            .iter()
            .any(|t| t.starts_with("Catalogue check: Verified"))
    );
    assert!(
        texts
            .iter()
            .any(|t| t.contains("Whether it can launch is shown separately")),
        "{texts:?}"
    );
}

#[test]
fn navigation_discards_pending_and_loaded_game_guidance() {
    let mut state = State {
        game: Some(1),
        result: Some(unavailable()),
        ..State::default()
    };
    state.invalidate();
    assert!(state.game.is_none() && state.result.is_none() && state.receiver.is_none());
}

#[test]
fn the_card_points_at_the_one_game_check_and_offers_no_second_button() {
    let context = egui::Context::default();
    let f = fixture("BBC Micro", "ssd");
    let guidance = explain(
        &f.game,
        true,
        true,
        0,
        DatProvenanceFreshness::Unknown,
        Ok(&f.catalogues),
        None,
    );
    let mut button = None;
    let mut clicked = false;
    let mut frame = |events| {
        context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(640.0, 500.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    // The same show function the Game Details dispatch uses.
                    clicked = show(ui, &guidance, Action::Audit, None, false);
                });
            },
        )
    };
    let output = frame(vec![]);
    fn find(shape: &egui::Shape) -> Option<egui::Pos2> {
        match shape {
            egui::Shape::Text(t)
                if t.galley.text()
                    == "To check it, use Verify this game under More for this game." =>
            {
                Some(t.pos + t.galley.size() / 2.0)
            }
            egui::Shape::Vec(shapes) => shapes.iter().find_map(find),
            _ => None,
        }
    }
    for shape in output.shapes {
        button = button.or_else(|| find(&shape.shape));
    }
    let position = button.expect("the card names the one-game check");
    let _ = frame(vec![
        egui::Event::PointerMoved(position),
        egui::Event::PointerButton {
            pos: position,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: egui::Modifiers::default(),
        },
    ]);
    let _ = frame(vec![egui::Event::PointerButton {
        pos: position,
        button: egui::PointerButton::Primary,
        pressed: false,
        modifiers: egui::Modifiers::default(),
    }]);
    // Plain text: clicking it starts nothing and navigates nowhere.
    assert!(!clicked);
    assert_eq!(guidance.action, Action::Audit);
    assert_eq!(
        guidance.action.route(&f.game),
        super::super::routes::Route::GameCheck(f.game.archive.id)
    );
}

#[test]
fn unknown_freshness_and_a_later_scan_never_renew_a_saved_exact_audit() {
    let mut f = fixture("PS1", "cue");
    f.game.dat_exact = Some(None);
    // Even an unchanged/latest scan comparison does not prove that the file
    // still matches the audit snapshot. Current must come from its owner.
    let result = explain(
        &f.game,
        true,
        true,
        1,
        DatProvenanceFreshness::Unknown,
        Ok(&f.catalogues),
        None,
    );
    assert_eq!(result.reason, "Saved exact match; freshness needs checking");
    assert_eq!(result.action, Action::Recheck);
}

#[test]
fn aggregate_folders_and_non_game_catalogues_need_selection_not_repeat_validation() {
    let mut f = fixture("BBC Micro", "ssd");
    f.catalogues[0].availability = CatalogueAvailability::AggregateFolder {
        note: "Several catalogues".into(),
    };
    let result = explain(
        &f.game,
        true,
        true,
        0,
        DatProvenanceFreshness::Unknown,
        Ok(&f.catalogues),
        None,
    );
    assert_eq!(result.action, Action::SelectDat);
    f.catalogues[0].availability = CatalogueAvailability::Ready;
    f.catalogues[0].capabilities.verify = false;
    assert_eq!(
        explain(
            &f.game,
            true,
            true,
            0,
            DatProvenanceFreshness::Unknown,
            Ok(&f.catalogues),
            None
        )
        .action,
        Action::SelectDat
    );
}

#[test]
fn a_stale_saved_exact_audit_is_not_cleared_by_an_unrelated_unknown_audit() {
    use super::super::dat_exact_tests;
    let fixture = dat_exact_tests::fixture(&["Exact".into()]);
    dat_exact_tests::audit_and_save(&fixture);
    let library = dat_exact_tests::load_library(&fixture.db).unwrap();
    let game = library
        .games
        .iter()
        .find(|g| g.dat_exact.is_some())
        .unwrap();
    let mut database = Database::open_or_create(&fixture.db).unwrap();
    let mut original = database
        .library_dat_identities_for_item(game.archive.id)
        .unwrap()
        .remove(0);
    original.source.source_revision = Some("old".into());
    database
        .persist_library_dat_identity(game.archive.id, &original)
        .unwrap();
    let mut unrelated = original.clone();
    unrelated.source.source_id = "unrelated".into();
    database
        .persist_library_dat_identity(game.archive.id, &unrelated)
        .unwrap();
    database
        .mark_library_dat_identity_stale_for_source_revision(
            &original.source.source_id,
            Some("changed"),
        )
        .unwrap();
    let (count, stale) = saved_evidence(game, &database).unwrap();
    assert_eq!(count, 2);
    assert!(stale);
    // A stale mark wins over the Library's earlier current decision.
    assert_eq!(freshness(game, stale), DatProvenanceFreshness::Stale);
}

#[test]
fn changed_cue_companions_are_stale_even_when_the_sheet_is_unchanged() {
    use super::super::dat_exact_tests;
    use archivefs_core::identity_source::hashing::FileFingerprint;
    let fixture = dat_exact_tests::fixture(&["Exact".into()]);
    dat_exact_tests::audit_and_save(&fixture);
    let library = dat_exact_tests::load_library(&fixture.db).unwrap();
    let game = library
        .games
        .iter()
        .find(|g| g.dat_exact.is_some())
        .unwrap();
    let mut database = Database::open_or_create(&fixture.db).unwrap();
    let mut saved = database
        .library_dat_identities_for_item(game.archive.id)
        .unwrap()
        .remove(0);
    let companion = fixture.db.parent().unwrap().join("track.bin");
    std::fs::write(&companion, b"original track").unwrap();
    saved.disc_members = vec![
        FileFingerprint::observe(&game.archive.absolute_path).unwrap(),
        FileFingerprint::observe(&companion).unwrap(),
    ];
    database
        .persist_library_dat_identity(game.archive.id, &saved)
        .unwrap();
    // Every recorded member still matches: the Library's current proof holds.
    assert_eq!(
        freshness(game, saved_evidence(game, &database).unwrap().1),
        DatProvenanceFreshness::Current
    );
    std::fs::write(&companion, b"changed track with another length").unwrap();
    assert_eq!(
        freshness(game, saved_evidence(game, &database).unwrap().1),
        DatProvenanceFreshness::Stale
    );
}

/// Owner, 2027-01-02: "Keep genuine verification distinct from metadata-based
/// cache reuse."
#[test]
fn a_verified_game_says_when_its_file_was_read_and_when_it_was_not_read_again() {
    use super::super::dat_exact_tests;
    let fixture = dat_exact_tests::fixture(&["Exact".into()]);
    dat_exact_tests::audit_and_save(&fixture);
    let library = dat_exact_tests::load_library(&fixture.db).unwrap();
    let game = library
        .games
        .iter()
        .find(|g| g.dat_exact.is_some())
        .unwrap();
    let mut database = Database::open_or_create(&fixture.db).unwrap();
    let mut saved = database
        .library_dat_identities_for_item(game.archive.id)
        .unwrap()
        .remove(0);
    saved.audited_at = "2026-12-22T10:00:00Z".into();
    saved.saved_without_read_at = None;
    database
        .persist_library_dat_identity(game.archive.id, &saved)
        .unwrap();
    assert_eq!(
        last_read(game, &database).unwrap(),
        "EmuWiz read this file on 2026-12-22."
    );
    saved.saved_without_read_at = Some("2027-01-02T10:00:00Z".into());
    database
        .persist_library_dat_identity(game.archive.id, &saved)
        .unwrap();
    let said = last_read(game, &database).unwrap();
    assert!(said.contains("last read this file on 2026-12-22"), "{said}");
    assert!(said.contains("not read again"), "{said}");
    let shown = card_text(
        &Guidance {
            checked: Some(said.clone()),
            ..guidance("Verified", "", Action::Review)
        },
        true,
    );
    assert!(shown.iter().any(|line| line.contains("not read again")));
    // Checked again against one of two lists: the file was read, whatever the
    // other list's result was saved from.
    saved.source.source_id = "another-list".into();
    saved.saved_without_read_at = None;
    saved.audited_at = "2027-01-03T10:00:00Z".into();
    database
        .persist_library_dat_identity(game.archive.id, &saved)
        .unwrap();
    assert_eq!(
        last_read(game, &database).unwrap(),
        "EmuWiz read this file on 2027-01-03."
    );
}

/// The counts can be older than the page: of a verified game the card says
/// neither "That check settled nothing" nor "Not checked yet".
#[test]
fn an_older_count_never_calls_a_verified_game_unsettled() {
    use archivefs_core::dat::game_check::CheckWhy;
    let read = Some("EmuWiz read this file on 2026-12-22.".to_string());
    let verified = Guidance {
        checked: read.clone(),
        ..guidance("Verified", "", Action::Review)
    };
    assert_eq!(worth_another_check(&verified), None);
    assert!(verified_since_the_count(&verified, &CheckWhy::Ready));
    assert!(!verified_since_the_count(
        &verified,
        &CheckWhy::NeedsCheckingAgain
    ));
    let unsettled = Guidance {
        checked: read,
        ..guidance(NO_USABLE_RESULT, "", Action::Recheck)
    };
    assert!(worth_another_check(&unsettled).is_some());
    assert!(!verified_since_the_count(&unsettled, &CheckWhy::Ready));
}

#[test]
fn configuration_coverage_and_unattempted_check_are_distinct_without_changing_identity() {
    let mut f = fixture("BBC Micro", "ssd");
    let explain_rows = |rows: &[InstalledCatalogueSummary]| {
        explain(
            &f.game,
            true,
            true,
            0,
            DatProvenanceFreshness::Unknown,
            Ok(rows),
            None,
        )
    };
    assert_eq!(explain_rows(&[]).reason, "No trusted DAT configured");
    assert_eq!(
        explain_rows(&f.catalogues).reason,
        "Audit not yet performed"
    );
    let mut disabled = f.catalogues.clone();
    disabled[0].enabled = false;
    assert_eq!(
        explain_rows(&disabled).reason,
        "Configured DAT unavailable or disabled"
    );
    let mut other = f.catalogues.clone();
    other[0].platform = EvidenceValue::Assigned("Amiga".into());
    let gap = explain_rows(&other);
    assert_eq!(gap.reason, "Catalogue does not cover this system");
    assert!(gap.explanation.contains("not a mismatch"));
    other[0].platform = EvidenceValue::Unknown;
    assert_eq!(
        explain_rows(&other).reason,
        "Catalogue system coverage unresolved"
    );
    assert!(f.game.dat_exact.is_none());
    assert!(f.game.dat_state.is_none());
    // A real completed result remains separate from every configuration state.
    f.game.dat_state = Some(archivefs_core::LibraryDatState::NoMatch);
    assert_eq!(
        explain(
            &f.game,
            true,
            true,
            1,
            DatProvenanceFreshness::Current,
            Ok(&f.catalogues),
            None
        )
        .reason,
        "No catalogue match"
    );
}

#[test]
fn every_guidance_reason_maps_to_one_plain_outcome_without_inventing_verification() {
    for (reason, outcome) in [
        ("Verified", Outcome::Verified),
        ("No catalogue match", Outcome::NotRecognised),
        ("Audit not yet performed", Outcome::NotCheckedYet),
        ("No trusted DAT configured", Outcome::NeedsSetup),
        (
            "Configured DAT unavailable or disabled",
            Outcome::NeedsSetup,
        ),
        ("Catalogue does not cover this system", Outcome::NeedsSetup),
        ("Catalogue system coverage unresolved", Outcome::NeedsSetup),
        ("Catalogue selection required", Outcome::NeedsSetup),
        (
            "Catalogue not validated or unavailable",
            Outcome::NeedsSetup,
        ),
        ("Catalogue status unavailable", Outcome::NeedsSetup),
        ("File evidence stale or changed", Outcome::NeedsAttention),
        ("Audit needs review", Outcome::NeedsAttention),
        ("Audit has no usable exact result", Outcome::NeedsAttention),
        (
            "Saved exact match; freshness needs checking",
            Outcome::NeedsAttention,
        ),
        (
            "File format unsupported for exact verification",
            Outcome::NeedsAttention,
        ),
        ("Verification evidence unavailable", Outcome::NeedsAttention),
        ("Title known, not verified", Outcome::TitleKnown),
        ("a reason added later", Outcome::NeedsAttention),
    ] {
        assert_eq!(Outcome::of(reason), outcome, "{reason}");
    }
}

#[test]
fn a_ready_catalogue_or_missing_setup_is_never_shown_as_verified() {
    let f = fixture("PS1", "cue");
    let ready = explain(
        &f.game,
        true,
        true,
        0,
        DatProvenanceFreshness::Unknown,
        Ok(&f.catalogues),
        None,
    );
    assert_eq!(Outcome::of(ready.reason), Outcome::NotCheckedYet);
    let none = explain(
        &f.game,
        true,
        true,
        0,
        DatProvenanceFreshness::Unknown,
        Ok(&[]),
        None,
    );
    assert_eq!(Outcome::of(none.reason), Outcome::NeedsSetup);
    assert_eq!(none.action.label(), "Set up verification");
    for outcome in [
        Outcome::NotCheckedYet,
        Outcome::NeedsSetup,
        Outcome::NeedsAttention,
        Outcome::NotRecognised,
    ] {
        assert_ne!(outcome.headline(), "Verified");
    }
}

/// The production pipeline's verified game, loaded the way Blue loads it.
fn verified_game() -> (
    archivefs_core::verified_game_fixture::VerifiedGameFixture,
    Game,
) {
    let fixture = archivefs_core::verified_game_fixture::VerifiedGameFixture::build().unwrap();
    let library = super::super::verified_game_fixture_tests::load(&fixture);
    let game = library
        .games
        .iter()
        .find(|g| g.archive.absolute_path == fixture.rom_path)
        .expect("fixture game in the library")
        .clone();
    assert!(game.dat_exact.is_some(), "the fixture is verified");
    (fixture, game)
}

fn card(
    fixture: &archivefs_core::verified_game_fixture::VerifiedGameFixture,
    game: &Game,
) -> DatProvenanceFreshness {
    let database = Database::open_read_only(&fixture.database_path).unwrap();
    freshness(game, saved_evidence(game, &database).unwrap().1)
}

fn card_outcome(
    verified: &archivefs_core::verified_game_fixture::VerifiedGameFixture,
    game: &Game,
) -> Outcome {
    let database = Database::open_read_only(&verified.database_path).unwrap();
    let (checks, stale) = saved_evidence(game, &database).unwrap();
    // A validated catalogue for the game's system, so the outcome turns on
    // the saved evidence alone, not on catalogue setup.
    let ready = fixture(&game.platform, "gba");
    Outcome::of(
        explain(
            game,
            true,
            true,
            checks,
            freshness(game, stale),
            Ok(&ready.catalogues),
            None,
        )
        .reason,
    )
}

#[test]
fn card_freshness_matches_core_for_a_freshly_verified_game() {
    let (fixture, game) = verified_game();
    let database = Database::open_read_only(&fixture.database_path).unwrap();
    let checks = database
        .library_dat_identities_for_item(game.archive.id)
        .unwrap();
    let core = database
        .library_dat_identity_summary_for_item(
            game.archive.id,
            &checks[0].source.source_id,
            None,
            None,
            true,
        )
        .unwrap()
        .expect("core summary");
    assert_eq!(core.provenance_freshness, DatProvenanceFreshness::Current);
    assert_eq!(card(&fixture, &game), DatProvenanceFreshness::Current);
    assert_eq!(card_outcome(&fixture, &game), Outcome::Verified);
}

#[test]
fn a_saved_exact_flag_without_saved_proof_is_never_current() {
    let (fixture, mut game) = verified_game();
    // A flag with no saved row behind it (another archive's evidence).
    game.archive.id = -1;
    assert_ne!(card(&fixture, &game), DatProvenanceFreshness::Current);
    assert_ne!(card_outcome(&fixture, &game), Outcome::Verified);
}

#[test]
fn legacy_proof_without_file_and_catalogue_fingerprints_is_never_current() {
    let (fixture, game) = verified_game();
    let mut saved = fixture.persisted_identity().unwrap().unwrap();
    saved.audit_file = None;
    saved.disc_members.clear();
    saved.source.catalogue_sha256 = None;
    Database::open_or_create(&fixture.database_path)
        .unwrap()
        .persist_library_dat_identity(game.archive.id, &saved)
        .unwrap();
    // The flag loaded before the proof was lost must not carry over...
    assert_ne!(card(&fixture, &game), DatProvenanceFreshness::Current);
    assert_ne!(card_outcome(&fixture, &game), Outcome::Verified);
    // ...and a fresh Library load does not set it at all.
    let reloaded = super::super::verified_game_fixture_tests::load(&fixture);
    let again = reloaded
        .games
        .iter()
        .find(|g| g.archive.id == game.archive.id)
        .unwrap();
    assert!(again.dat_exact.is_none());
    assert_eq!(card(&fixture, again), DatProvenanceFreshness::Unknown);
}

#[test]
fn a_missing_or_changed_file_after_load_is_never_current() {
    let (fixture, game) = verified_game();
    let mut bytes = std::fs::read(&fixture.rom_path).unwrap();
    bytes[0] ^= 0xff;
    std::fs::write(&fixture.rom_path, &bytes).unwrap();
    assert_ne!(card(&fixture, &game), DatProvenanceFreshness::Current);
    std::fs::remove_file(&fixture.rom_path).unwrap();
    assert_ne!(card(&fixture, &game), DatProvenanceFreshness::Current);
    assert_ne!(card_outcome(&fixture, &game), Outcome::Verified);
}

/// A remount can give an unchanged file a new file-system object. That is
/// not proof of the same content, so it fails closed until re-checked.
#[test]
fn same_content_as_a_new_file_object_is_not_current() {
    let (fixture, game) = verified_game();
    let bytes = std::fs::read(&fixture.rom_path).unwrap();
    let mtime = std::fs::metadata(&fixture.rom_path)
        .unwrap()
        .modified()
        .unwrap();
    let replacement = fixture.rom_path.with_extension("tmp");
    std::fs::write(&replacement, &bytes).unwrap();
    std::fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(mtime)
        .unwrap();
    std::fs::rename(&replacement, &fixture.rom_path).unwrap();
    let recorded = fixture
        .persisted_identity()
        .unwrap()
        .unwrap()
        .audit_file
        .expect("recorded file");
    assert!(matches!(
        archivefs_core::dat::library_identity_summary::DiscFileState::of(&recorded),
        archivefs_core::dat::library_identity_summary::DiscFileState::IdentityUncertain(_)
    ));
    assert_ne!(card(&fixture, &game), DatProvenanceFreshness::Current);
    let reloaded = super::super::verified_game_fixture_tests::load(&fixture);
    assert!(
        reloaded
            .games
            .iter()
            .all(|g| g.archive.id != game.archive.id || g.dat_exact.is_none())
    );
}

#[test]
fn a_stale_mark_wins_over_a_loaded_exact_flag() {
    let (fixture, game) = verified_game();
    let saved = fixture.persisted_identity().unwrap().unwrap();
    Database::open_or_create(&fixture.database_path)
        .unwrap()
        .mark_library_dat_identity_stale_for_source_revision(
            &saved.source.source_id,
            Some("changed"),
        )
        .unwrap();
    assert_eq!(card(&fixture, &game), DatProvenanceFreshness::Stale);
    assert_ne!(card_outcome(&fixture, &game), Outcome::Verified);
}

/// While the read-only worker has not answered, a verified-flagged game
/// shows only the loading line: nothing on the card says Verified.
#[test]
fn the_unloaded_card_never_says_verified() {
    let (_fixture, game) = verified_game();
    let context = eframe::egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    let (_sender, receiver) = mpsc::channel();
    app.review.verification_guidance = State {
        game: Some(game.archive.id),
        receiver: Some(receiver),
        ..State::default()
    };
    let output = context.run(eframe::egui::RawInput::default(), |context| {
        eframe::egui::CentralPanel::default().show(context, |ui| {
            app.detail_verification_guidance(ui, &game);
        });
    });
    let mut texts = Vec::new();
    for clipped in &output.shapes {
        collect_text(&clipped.shape, &mut texts);
    }
    assert!(
        texts
            .iter()
            .any(|t| t.contains("checking verification guidance")),
        "{texts:?}"
    );
    assert!(!texts.iter().any(|t| t.contains("Verified")), "{texts:?}");
    assert!(app.review.verification_guidance.result.is_none());
}

fn collect_text(shape: &eframe::egui::Shape, texts: &mut Vec<String>) {
    match shape {
        eframe::egui::Shape::Text(text) => texts.push(text.galley.text().to_string()),
        eframe::egui::Shape::Vec(shapes) => {
            for shape in shapes {
                collect_text(shape, texts);
            }
        }
        _ => (),
    }
}

#[test]
fn each_reason_a_game_is_unchecked_opens_the_page_that_fixes_it_and_never_acts() {
    use super::super::routes::{Route, Section};
    use archivefs_core::dat::game_check::CheckFix;
    let game = fixture("ZX Spectrum", "tap").game;
    let id = game.archive.id;
    let button = |fix| why_unchecked_button(fix, &game);
    assert_eq!(
        button(CheckFix::ChooseMatch),
        Some(("Choose the match", Route::ReviewIdentity(id)))
    );
    assert_eq!(
        button(CheckFix::AddCatalogue),
        Some(("Get a catalogue", Route::Section(Section::Dat)))
    );
    assert_eq!(
        button(CheckFix::ReconnectStorage),
        Some(("Open game folders", Route::LibraryFolders))
    );
    // The game's own page, not the general Detect Systems page.
    assert_eq!(
        button(CheckFix::SetSystem),
        Some(("Choose the system", Route::ReviewIdentity(id)))
    );
    assert_eq!(
        button(CheckFix::SeeEvidence),
        Some(("See why", Route::ReviewIdentity(id)))
    );
    // The one-game check already has its one button, which the card points at.
    assert_eq!(button(CheckFix::CheckNow), None);
}

#[test]
fn another_version_in_the_catalogue_is_shown_as_likely_and_never_for_a_verified_game() {
    let game = fixture("Amiga", "lha").game;
    let found = archivefs_core::dat::other_version::other_version(
        "Pirates_v1.4_0552.lha",
        ["Pirates_v1.5_0552.lha"],
    );
    assert!(found.is_some());
    for (reason, shown) in [
        ("Audit has no usable exact result", true),
        ("Verified", false),
    ] {
        let context = eframe::egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.review.verification_guidance = State {
            game: Some(game.archive.id),
            result: Some(guidance(reason, "", Action::Recheck)),
            other_version: found.clone(),
            ..State::default()
        };
        let output = context.run(eframe::egui::RawInput::default(), |context| {
            eframe::egui::CentralPanel::default().show(context, |ui| {
                app.detail_verification_guidance(ui, &game);
            });
        });
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            collect_text(&clipped.shape, &mut texts);
        }
        let text = texts.join(" ");
        assert_eq!(
            text.contains("you likely have version 1.4"),
            shown,
            "{text}"
        );
        assert_eq!(
            text.contains("You can keep the game as it is."),
            shown,
            "{text}"
        );
    }
}

/// After a check the page says what was checked and what came out, with the
/// version directly below, and never "Not checked yet".
#[test]
fn a_checked_game_says_what_was_checked_and_not_that_it_was_not() {
    let game = fixture("Amiga", "lha").game;
    let context = eframe::egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    app.review.verification_guidance = State {
        game: Some(game.archive.id),
        result: Some(Guidance {
            checked: Some("Checked on 2026-12-22 with \u{201c}Commodore - Amiga\u{201d}.".into()),
            ..guidance(CHECKED_WITHOUT_MATCH, "the saved words", Action::Recheck)
        }),
        other_version: archivefs_core::dat::other_version::other_version(
            "EvilDawn_v1.0.lha",
            ["EvilDawn_v1.1.lha"],
        ),
        ..State::default()
    };
    let output = context.run(eframe::egui::RawInput::default(), |context| {
        eframe::egui::CentralPanel::default().show(context, |ui| {
            app.detail_verification_guidance(ui, &game);
        });
    });
    let mut texts = Vec::new();
    for clipped in &output.shapes {
        collect_text(&clipped.shape, &mut texts);
    }
    let at = |start: &str| {
        texts
            .iter()
            .position(|text| text.starts_with(start))
            .unwrap_or_else(|| panic!("no {start}: {texts:#?}"))
    };
    let order = [
        at("Catalogue check: Checked, no certain match"),
        at("Checked on 2026-12-22 with"),
        at("Going by the file name, you likely have version 1.0"),
        at("You can keep the game as it is."),
        at("To check it again, use"),
        at("Technical details"),
    ];
    assert!(order.is_sorted(), "{texts:#?}");
    let all = texts.join(" ");
    assert!(!all.contains("Not checked yet"), "{all}");
    assert!(!all.contains("the saved words"), "{all}");
}

#[test]
fn the_card_offers_one_button_and_names_it_for_what_it_really_does() {
    use super::super::routes::Route;
    use archivefs_core::dat::game_check::CheckFix;
    let game = fixture("ZX Spectrum", "tap").game;
    let id = game.archive.id;
    let one_game = Action::one_game_check(&game, None);
    // Ready to check: a "Check now" right on the card, the game's own check.
    assert_eq!(
        card_button(CheckFix::CheckNow, &game, one_game, None),
        Some(("Check now", one_game.route(&game)))
    );
    // Choosing says so only where choosing verifies the game.
    assert_eq!(
        card_button(CheckFix::ChooseMatch, &game, one_game, Some(true)),
        Some(("Choose the match", Route::ReviewIdentity(id)))
    );
    assert_eq!(
        card_button(CheckFix::ChooseMatch, &game, one_game, Some(false)),
        Some(("See the possible matches", Route::ReviewIdentity(id)))
    );
    // Nothing saved to show: no button, rather than an empty page.
    assert_eq!(
        card_button(CheckFix::ChooseMatch, &game, one_game, None),
        None
    );
    // Every other fix keeps its own page and label.
    assert_eq!(
        card_button(CheckFix::SetSystem, &game, one_game, None),
        Some(("Choose the system", Route::ReviewIdentity(id)))
    );
}

/// Checking again would find the same short code. The way on is a catalogue
/// with file names, where the system has one that is not in use.
#[test]
fn a_game_only_a_software_list_verified_is_not_sent_to_check_again() {
    use archivefs_core::dat::model::DatEcosystem;
    let (verified, game) = verified_game();
    let mut database = Database::open_or_create(&verified.database_path).unwrap();
    assert!(!only_short_codes(&game, &database), "a list with names");
    let mut saved = verified.persisted_identity().unwrap().unwrap();
    saved.source.ecosystem = Some(DatEcosystem::MAMESoftwareList);
    // Such a list counts only for the system a person set for it.
    saved.source.configured_platform = Some(game.platform.clone());
    let outcome = database
        .persist_library_dat_identity(game.archive.id, &saved)
        .unwrap();
    assert_eq!(format!("{outcome:?}"), "Updated");
    assert!(only_short_codes(&game, &database));

    // No-Intro has a list for this system, and none is in use.
    let add = without_a_name("Game Boy Advance", &[]);
    assert_eq!((add.reason, add.action), ("Verified", Action::AddCatalogue));
    assert_eq!(
        Action::one_game_check(&game, Some(&add)),
        Action::AddCatalogue
    );
    assert!(
        add.explanation.to_lowercase().contains("file name"),
        "{}",
        add.explanation
    );
    // No provider of names for this one: the saved result, never a check.
    let none = without_a_name("Amstrad GX4000", &[]);
    assert_eq!(
        Action::one_game_check(&game, Some(&none)),
        Action::Review,
        "{none:?}"
    );
    // An ordinary verified game keeps its button.
    assert_eq!(Action::one_game_check(&game, None), Action::Recheck);
}

/// Everything the drawn card says, as plain text.
fn drawn(
    headline: &str,
    sentence: &str,
    button: Option<(&'static str, super::super::routes::Route)>,
) -> Vec<String> {
    let context = eframe::egui::Context::default();
    let output = context.run(eframe::egui::RawInput::default(), |context| {
        eframe::egui::CentralPanel::default().show(context, |ui| {
            show_one_problem(ui, headline, sentence, button.clone());
        });
    });
    let mut texts = Vec::new();
    for clipped in &output.shapes {
        collect_text(&clipped.shape, &mut texts);
    }
    texts
}

#[test]
fn nothing_to_choose_is_said_on_the_drawn_card_with_one_reason_and_see_why() {
    use super::super::routes::Route;
    // No saved result (several catalogues, or a member of an archive).
    let archive = choice_card(None, "Games/Orbit Quest.zip");
    let catalogues = choice_card(None, "Games/Orbit Quest.dsk");
    assert_eq!(
        archive,
        ChoiceCard::Explained(
            "EmuWiz cannot offer a choice for games inside an archive yet.".into()
        )
    );
    assert_eq!(
        catalogues,
        ChoiceCard::Explained(
            "Several catalogues cover this system, so EmuWiz cannot offer a choice yet.".into()
        )
    );
    // Several entries that are not one title listed again never say so.
    // (Core: match_case ignores a title listed twice; the card's wording
    // follows the saved state, see choice_card.)
    // A bad dump or a part of a disc is a conflicting saved result: its own
    // sentence (core test: a_bad_dump_or_a_part_of_a_disc_offers_no_choice_and_says_why).
    let sentence = "The catalogue knows this exact file, but lists it as a bad dump, so EmuWiz does not mark it as verified. You can still play it.".to_string();
    for text in [
        "EmuWiz cannot offer a choice for games inside an archive yet.",
        sentence.as_str(),
    ] {
        let texts = drawn(
            "Checked, not settled",
            text,
            Some(("See why", Route::ReviewIdentity(1))),
        );
        assert!(texts.iter().any(|t| t == text), "{texts:?}");
        assert!(texts.iter().any(|t| t == "See why"), "{texts:?}");
        assert!(
            !texts.iter().any(|t| t == "Choose the match"
                || t == "See the possible matches"
                || t.contains("Needs your choice")),
            "{texts:?}"
        );
    }
}

#[test]
fn the_card_never_says_needs_setup_for_a_game_with_no_system() {
    use archivefs_core::dat::collection_counts::WaitingFor;
    use archivefs_core::dat::game_check::CheckWhy;
    assert_eq!(
        card_headline(&CheckWhy::Waiting(WaitingFor::SystemKnown)),
        "Needs a system"
    );
    for why in [
        CheckWhy::Ready,
        CheckWhy::NoMatch,
        CheckWhy::NeedsChoice,
        CheckWhy::FileMoved,
        CheckWhy::NeedsCheckingAgain,
        CheckWhy::Unsettled("x".into()),
        CheckWhy::Waiting(WaitingFor::Catalogue),
        CheckWhy::Waiting(WaitingFor::FileAccess),
        CheckWhy::Waiting(WaitingFor::NetworkStorage),
    ] {
        assert_ne!(card_headline(&why), "Needs setup");
    }
}

#[test]
fn a_known_bad_dump_shows_the_evidence_and_never_asks_for_another_check() {
    let mut f = fixture("PS1", "cue");
    f.game.dat_state = Some(LibraryDatState::KnownBadDump);
    let result = explain(
        &f.game,
        true,
        true,
        1,
        DatProvenanceFreshness::Unknown,
        Ok(&f.catalogues),
        None,
    );
    assert_eq!(
        result.reason,
        archivefs_core::dat::title_choice::KNOWN_BAD_DUMP
    );
    assert_eq!(
        result.explanation,
        archivefs_core::dat::title_choice::KNOWN_BAD_DUMP_ANY_SENTENCE
    );
    assert_eq!(result.action, Action::Review);
    assert_eq!(
        result.action.route(&f.game),
        super::super::routes::Route::ReviewIdentity(1)
    );
}

/// A count from before the last check must not say "Not checked yet" over its
/// answer, and the likely other version stands below the card with one button.
/// Once a catalogue was added or updated, the check is that button again.
#[test]
fn an_older_count_never_hides_what_the_last_check_said() {
    use archivefs_core::dat::game_check::{CheckWhy, GameCheck};
    let game = fixture("Amiga", "lha").game;
    let weak = || CheckWhy::Unsettled("only a weak checksum matched".into());
    let settled = "Catalogue check: Checked, no certain match";
    let again = "Catalogue check: Worth checking again";
    for (why, action, headline, button) in [
        (
            CheckWhy::Ready,
            Action::AddCatalogue,
            settled,
            "Add a catalogue",
        ),
        (
            CheckWhy::NeedsCheckingAgain,
            Action::AddCatalogue,
            settled,
            "Add a catalogue",
        ),
        (CheckWhy::Ready, Action::Recheck, again, "Check now"),
        (
            CheckWhy::NeedsCheckingAgain,
            Action::Recheck,
            "Catalogue check: Checked before, to be checked again",
            "Check now",
        ),
        (
            weak(),
            Action::Recheck,
            "Catalogue check: Checked, not settled",
            "See why",
        ),
    ] {
        let context = eframe::egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.review.verification_guidance = State {
            game: Some(game.archive.id),
            result: Some(Guidance {
                checked: Some("Checked on 2026-12-22 with \u{201c}Amiga\u{201d}.".into()),
                ..guidance(CHECKED_WITHOUT_MATCH, "the saved words", action)
            }),
            other_version: archivefs_core::dat::other_version::other_version(
                "EvilDawn_v1.0.lha",
                ["EvilDawn_v1.1.lha"],
            ),
            ..State::default()
        };
        let mut counts = archivefs_core::dat::collection_counts::CollectionCounts::default();
        counts.by_game.insert(game.archive.id, GameCheck { why });
        app.auto_identify.counts = Some(counts);
        let output = context.run(eframe::egui::RawInput::default(), |context| {
            eframe::egui::CentralPanel::default().show(context, |ui| {
                app.detail_verification_guidance(ui, &game);
            });
        });
        let mut texts = Vec::new();
        for clipped in &output.shapes {
            collect_text(&clipped.shape, &mut texts);
        }
        assert!(texts.iter().any(|text| text == headline), "{texts:#?}");
        let all = texts.join(" ");
        assert!(!all.contains("Not checked yet"), "{all}");
        assert_eq!(all.matches("you likely have version 1.0").count(), 1);
        let buttons: Vec<_> = ["Add a catalogue", "Check now", "See why"]
            .into_iter()
            .filter(|label| texts.iter().any(|text| text == label))
            .collect();
        assert_eq!(buttons, [button], "{texts:#?}");
    }
}

/// What the page draws for a verified game while the counts are from before
/// its check: when the file was read, and nothing of a check still to come.
#[test]
fn a_verified_games_card_shows_nothing_of_an_older_count() {
    use archivefs_core::dat::game_check::{CheckWhy, GameCheck};
    let game = fixture("Amiga", "lha").game;
    let context = egui::Context::default();
    let mut app = super::super::tests::fixture(&context);
    app.review.verification_guidance = State {
        game: Some(game.archive.id),
        result: Some(Guidance {
            checked: Some("EmuWiz read this file on 2026-12-22.".into()),
            ..guidance("Verified", "the saved words", Action::Review)
        }),
        ..State::default()
    };
    let mut counts = archivefs_core::dat::collection_counts::CollectionCounts::default();
    let why = CheckWhy::Ready;
    counts.by_game.insert(game.archive.id, GameCheck { why });
    app.auto_identify.counts = Some(counts);
    let output = context.run(egui::RawInput::default(), |context| {
        egui::CentralPanel::default().show(context, |ui| {
            app.detail_verification_guidance(ui, &game);
        });
    });
    let mut texts = Vec::new();
    for clipped in &output.shapes {
        collect_text(&clipped.shape, &mut texts);
    }
    let all = texts.join(" ");
    assert!(
        all.contains("EmuWiz read this file on 2026-12-22."),
        "{all}"
    );
    for untrue in [
        "settled nothing",
        "Not checked yet",
        "can be checked now",
        "Check now",
    ] {
        assert!(!all.contains(untrue), "{untrue}: {all}");
    }
}

/// Everything the card puts on screen for one answer.
fn card_text(guidance: &Guidance, identity_verified: bool) -> Vec<String> {
    let context = egui::Context::default();
    let output = context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(640.0, 500.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show(ui, guidance, Action::SelectDat, None, identity_verified);
            });
        },
    );
    fn gather(shape: &egui::Shape, texts: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(t) => texts.push(t.galley.text().to_string()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| gather(shape, texts)),
            _ => (),
        }
    }
    let mut texts = Vec::new();
    for shape in output.shapes {
        gather(&shape.shape, &mut texts);
    }
    texts
}

#[test]
fn a_verified_game_is_never_asked_to_set_up_a_catalogue() {
    let f = fixture("PS1", "cue");
    // No catalogue at all: the card's answer is "no game list yet".
    let guidance = explain(
        &f.game,
        true,
        true,
        0,
        DatProvenanceFreshness::Unknown,
        Ok(&[]),
        None,
    );
    assert_eq!(Outcome::of(guidance.reason), Outcome::NeedsSetup);

    let verified = card_text(&guidance, true);
    assert!(
        verified.iter().any(|t| t == "Catalogue check: not needed"),
        "{verified:?}"
    );
    assert!(
        !verified.iter().any(|t| t.contains("Needs setup")
            || t.contains("Set up")
            || t.contains("needs a trusted")),
        "{verified:?}"
    );
    assert!(
        !verified.iter().any(|t| t == guidance.action.label()),
        "{verified:?}"
    );

    // The same answer for a game that is not verified still says what is
    // missing and offers the way there.
    let unverified = card_text(&guidance, false);
    assert!(
        unverified
            .iter()
            .any(|t| t == "Catalogue check: No game list for this system yet"),
        "{unverified:?}"
    );
    assert!(
        unverified.iter().any(|t| t == guidance.action.label()),
        "{unverified:?}"
    );
}

#[test]
fn the_one_problem_card_does_not_ask_a_verified_game_for_a_game_list() {
    use archivefs_core::dat::collection_counts::WaitingFor;
    use archivefs_core::dat::game_check::CheckWhy;
    let no_list = CheckWhy::Waiting(WaitingFor::Catalogue);
    assert!(verified_needs_no_catalogue(&no_list, true));
    // Not verified: it is still asked, and any other problem is still shown.
    assert!(!verified_needs_no_catalogue(&no_list, false));
    for other in [CheckWhy::Ready, CheckWhy::NoMatch, CheckWhy::NeedsChoice] {
        assert!(!verified_needs_no_catalogue(&other, true), "{other:?}");
    }
}

#[test]
fn the_sentence_under_the_card_heading_does_not_repeat_it_and_says_what_to_do() {
    use archivefs_core::dat::collection_counts::WaitingFor;
    use archivefs_core::dat::game_check::{CheckWhy, GameCheck};
    let said = |why| card_sentence(&GameCheck { why });
    assert_eq!(
        said(CheckWhy::Ready),
        "A catalogue is ready, so it can be checked now."
    );
    assert_eq!(
        said(CheckWhy::Waiting(WaitingFor::Catalogue)),
        "None of your catalogues covers this system yet."
    );
    // Other reasons keep their one shared sentence.
    let other = GameCheck {
        why: CheckWhy::NoMatch,
    };
    assert_eq!(card_sentence(&other), other.sentence());
}

#[test]
fn get_a_catalogue_opens_the_page_for_the_games_system_only_when_it_is_known() {
    use crate::gui_v2::routes::{Route, Section};
    let known = fixture("PSX", "cue").game;
    let route = Route::Section(Section::Dat);
    assert!(opens_catalogues_for(&route, &known));
    // Another page is never turned into the catalogues page.
    assert!(!opens_catalogues_for(
        &Route::ReviewIdentity(known.archive.id),
        &known
    ));
    // A game with no known system has none to open the page for.
    let unknown = fixture("Not a real system", "bin").game;
    assert!(!opens_catalogues_for(&route, &unknown));
}

#[test]
fn a_disc_in_an_rvz_file_that_no_list_has_is_called_a_disc() {
    use std::path::Path;
    let none = || Guidance {
        checked: Some("Checked on 2027-01-02 with 1 catalogue.".into()),
        ..guidance("No catalogue match", "not listed", Action::AddCatalogue)
    };
    let disc = about_the_disc(none(), Path::new("/games/Disc.rvz"));
    assert!(
        disc.explanation
            .contains("this disc is in none of the lists"),
        "{}",
        disc.explanation
    );
    assert_eq!(disc.reason, "No catalogue match");
    assert_eq!(about_the_disc(none(), Path::new("/games/Game.sfc")), none());
}
