//! S1: a rename may use a saved catalogue name only while the saved check is
//! current, unique and a single match.
use super::*;
use crate::database::{
    DatNameDecision, SavedDatEvidenceStatus as Status, SavedDatNameRow, VerifiedDatName,
    decide_dat_name, decide_verified_dat_name,
};

const MATCHING: &[u8] = b"matching synthetic tape";

fn name_of(f: &Fixture, id: i64) -> VerifiedDatName {
    f.sized();
    Database::open_read_only(&f.db)
        .unwrap()
        .verified_dat_name_for_archive(id, &f.configured())
        .unwrap()
}

fn verified_fixture() -> Fixture {
    let f = Fixture::new();
    f.add(1, "a.tap", Some(MATCHING), Some("ZX Spectrum"));
    f.add(2, "b.tap", Some(b"different tape"), Some("ZX Spectrum"));
    // No system: never checked, so no saved row at all.
    f.add(3, "c.tap", Some(b"never checked"), None);
    let t = f.run();
    assert_eq!((t.verified, t.no_match), (1, 1));
    f
}

#[test]
fn a_current_single_match_gives_the_catalogue_file_name() {
    let f = verified_fixture();
    assert_eq!(
        name_of(&f, 1),
        VerifiedDatName::Usable {
            rom_name: "Synthetic.tap".into(),
            game_name: "Synthetic".into(),
            dat_source_id: "synthetic".into(),
            through_archive_member: false,
        }
    );
    // A genuine "not in this catalogue" and an unchecked game give no name.
    assert_eq!(name_of(&f, 2), VerifiedDatName::None);
    assert_eq!(name_of(&f, 3), VerifiedDatName::None);
}

#[test]
fn a_file_changed_after_the_check_gives_no_name() {
    let f = verified_fixture();
    std::fs::write(f.root.join("a.tap"), b"rewritten after the check!!").unwrap();
    assert!(
        matches!(name_of(&f, 1), VerifiedDatName::NotUsable(r) if r.contains("file has changed"))
    );
    // The same bytes written back are a new object: still not usable.
    std::fs::remove_file(f.root.join("a.tap")).unwrap();
    std::fs::write(f.root.join("a.tap"), MATCHING).unwrap();
    assert!(matches!(name_of(&f, 1), VerifiedDatName::NotUsable(_)));
}

#[test]
fn a_changed_or_missing_catalogue_gives_no_name() {
    let mut f = verified_fixture();
    f.write_dat("Sinclair ZX Spectrum - Games - [TAP] (revised)");
    assert!(matches!(name_of(&f, 1), VerifiedDatName::NotUsable(r) if r.contains("catalogue")));
    // A catalogue that is no longer configured at all.
    let unconfigured = Database::open_read_only(&f.db)
        .unwrap()
        .verified_dat_name_for_archive(1, &Default::default())
        .unwrap();
    assert!(matches!(unconfigured, VerifiedDatName::NotUsable(r) if r.contains("not available")));
}

#[test]
fn evidence_saved_before_full_proof_gives_no_name() {
    let f = verified_fixture();
    f.strip_proof();
    assert!(
        matches!(name_of(&f, 1), VerifiedDatName::NotUsable(r) if r.contains("check the game again"))
    );
}

fn row(source: &str, status: Status, verdict: &str, rom: Option<&str>) -> SavedDatNameRow {
    SavedDatNameRow {
        dat_source_id: source.into(),
        status,
        saved_verdict: verdict.into(),
        canonical_rom_name: rom.map(Into::into),
        canonical_dat_name: rom.map(|r| r.trim_end_matches(".gba").into()),
        through_archive_member: false,
        ecosystem: None,
        person_choice: false,
        loose_disc: false,
        rank: 1,
        exact: true,
        same_kind: true,
        file_stem: None,
        names_by: Default::default(),
        also_listed_as: Vec::new(),
    }
}

/// `game (listed file)` of a list of this rank.
fn ranked(source: &str, rank: u8, name: &str) -> SavedDatNameRow {
    let mut row = row(source, Status::Current, "verified_single_match", Some(name));
    row.rank = rank;
    row
}

fn unproved(mut row: SavedDatNameRow) -> SavedDatNameRow {
    row.status = Status::ContentUnconfirmed;
    row
}

/// What a rename does with these rows, whatever order they come in.
fn decided(rows: &[SavedDatNameRow]) -> DatNameDecision {
    let answer = decide_dat_name(rows);
    let mut turned = rows.to_vec();
    for _ in 0..rows.len() {
        turned.rotate_left(1);
        assert_eq!(decide_dat_name(&turned), answer);
    }
    turned.reverse();
    assert_eq!(decide_dat_name(&turned), answer);
    answer
}

fn proved(rows: &[SavedDatNameRow]) -> String {
    match decided(rows) {
        DatNameDecision::Proved(name) => name.rom_name,
        other => panic!("{other:?}"),
    }
}

/// A MAME software list verifies a file but its short code never names one,
/// alone or beside another list, chosen by the person or not. An arcade set
/// keeps its short name, which there is the file name.
#[test]
fn a_short_code_never_names_a_file() {
    use crate::dat::model::DatEcosystem as E;
    let of = |ecosystem, row: SavedDatNameRow| SavedDatNameRow {
        ecosystem: Some(ecosystem),
        ..row
    };
    let code = of(E::MAMESoftwareList, ranked("list", 1, "barb2.gba"));
    let chosen = SavedDatNameRow {
        person_choice: true,
        ..code.clone()
    };
    let unclear = SavedDatNameRow {
        saved_verdict: "ambiguous_multiple_candidates".into(),
        ..code.clone()
    };
    let no_intro = of(E::NoIntro, ranked("other", 0, "Barbarian II (Europe).gba"));
    for only in [code.clone(), chosen.clone(), unproved(code.clone())] {
        assert_eq!(
            decided(&[only]),
            DatNameDecision::NotUsable(crate::database::SOFTWARE_LIST_NAMES_NO_FILE.into())
        );
    }
    for beside in [code, chosen, unclear.clone()] {
        assert_eq!(
            proved(&[beside, no_intro.clone()]),
            "Barbarian II (Europe).gba"
        );
    }
    assert!(matches!(
        decided(&[unclear]),
        DatNameDecision::NotUsable(why) if why.contains("more than one")
    ));
    let arcade = of(E::MAMEArcade, ranked("arcade", 1, "barb2.gba"));
    assert_eq!(proved(&[arcade]), "barb2.gba");
}

/// Whether a file is verified is asked apart from its name. Unconfirmed storage
/// or a person's own choice proves nothing, and takes no other proof away.
#[test]
fn a_proved_check_counts_whatever_is_said_about_the_name() {
    use crate::dat::model::DatEcosystem as E;
    use crate::database::proving_catalogues;
    let of = |ecosystem, row: SavedDatNameRow| SavedDatNameRow {
        ecosystem: Some(ecosystem),
        ..row
    };
    let choice = |row: &SavedDatNameRow| SavedDatNameRow {
        person_choice: true,
        ..row.clone()
    };
    let by = |sources: &[&str]| {
        Some(
            sources
                .iter()
                .map(|one| one.to_string())
                .collect::<Vec<_>>(),
        )
    };
    let code = of(E::MAMESoftwareList, ranked("list", 1, "barb2.gba"));
    let named = of(E::NoIntro, ranked("named", 0, "Barbarian II (Europe).gba"));
    let other = of(E::Tosec, ranked("other", 1, "Another Game (1990)(Pub).gba"));
    let unclear = row(
        "unclear",
        Status::Current,
        "ambiguous_multiple_candidates",
        None,
    );
    let no_match = row("nothing", Status::Current, "no_match", None);

    assert_eq!(proving_catalogues(&[]), None);
    assert_eq!(proving_catalogues(std::slice::from_ref(&code)), by(&[]));
    assert_eq!(proving_catalogues(&[code.clone(), no_match]), by(&[]));
    assert_eq!(
        proving_catalogues(&[other.clone(), code.clone(), named.clone()]),
        by(&["named", "other"])
    );
    for nothing in [
        unproved(code.clone()),
        unproved(named.clone()),
        choice(&code),
        choice(&named),
    ] {
        assert_eq!(proving_catalogues(&[nothing]), None);
    }
    // The name is open or the person's own, the file is verified all the same.
    for beside in [unproved(other.clone()), choice(&other)] {
        assert_eq!(proving_catalogues(&[beside, named.clone()]), by(&["named"]));
    }
    assert_eq!(proving_catalogues(&[choice(&other), code.clone()]), by(&[]));
    // A current check that contradicts it.
    assert_eq!(proving_catalogues(&[code, unclear.clone()]), None);
    assert_eq!(proving_catalogues(&[named, unclear]), None);
}

#[test]
fn names_of_one_release_give_the_primary_lists_name() {
    let no_intro = ranked("a", 0, "Racer (USA).gba");
    let tosec = ranked("b", 1, "Racer (1991)(Pub)(US).gba");
    assert_eq!(
        proved(&[no_intro.clone(), tosec.clone()]),
        "Racer (USA).gba"
    );
    // The number of a third list, or of the primary one itself, stays out.
    let numbered = ranked("c", 0, "2921 - Racer (USA).gba");
    let all = [no_intro.clone(), tosec.clone(), numbered.clone()];
    assert_eq!(proved(&all), "Racer (USA).gba");
    let plain = ranked("d", 1, "Racer (USA).gba");
    let all = [tosec.clone(), numbered, plain];
    assert_eq!(proved(&all), "Racer (USA).gba");

    // Lists of equal rank: the choice stays open, and says so.
    let mut other = no_intro.clone();
    other.rank = 1;
    let open = |rows: &[SavedDatNameRow], why: &str| {
        let answer = decided(rows);
        assert!(
            matches!(&answer, DatNameDecision::Open(text) if text.contains(why)),
            "{answer:?}"
        );
    };
    open(&[other, tosec.clone()], "neither goes first");
    // Whatever the rank: another release, region, side, date or state.
    for name in [
        "Racer 2 (1991)(Pub)(US).gba",
        "Racer (1991)(Pub)(JP).gba",
        "Racer (1991)(Pub)(US)(Side B).gba",
        "Racer (1991)(Pub)(US)(beta).gba",
        "Racer (1991)(Pub)(US)[h].gba",
        "Racer Rev 1 (1991)(Pub)(US).gba",
        "Racer (1991)(Pub)(US)(Disk 1 of 2).gba",
    ] {
        open(&[no_intro.clone(), ranked("b", 1, name)], "disagree");
    }
    // Not proved by SHA-1 or SHA-256 in both: only equal names agree.
    let mut weaker = tosec.clone();
    weaker.exact = false;
    open(&[no_intro.clone(), weaker], "disagree");
    let mut numbered = ranked("b", 1, "2921 - Racer (USA).gba");
    numbered.exact = false;
    open(&[no_intro.clone(), numbered], "disagree");
    let mut same = ranked("b", 1, "Racer (USA).gba");
    same.exact = false;
    assert_eq!(proved(&[no_intro, same]), "Racer (USA).gba");
}

#[test]
fn a_proved_name_does_not_outvote_a_really_different_one() {
    let game = ranked("a", 1, "Game.gba");
    let other = unproved(ranked("b", 1, "Other.gba"));
    assert!(matches!(
        decided(&[game.clone(), other]),
        DatNameDecision::Open(_)
    ));
    // Only a number apart: the proved one, as it is.
    let numbered = ranked("a", 1, "2921 - Game.gba");
    assert_eq!(
        proved(&[numbered, unproved(game.clone())]),
        "2921 - Game.gba"
    );
    // Nothing proved: the name waits for the file to be read again.
    assert!(matches!(
        decided(&[unproved(game.clone())]),
        DatNameDecision::Recheck(name) if name.stem == "Game"
    ));
    // An unproved "several" counts as well.
    let several = unproved(row(
        "b",
        Status::Current,
        "ambiguous_multiple_candidates",
        None,
    ));
    assert!(matches!(
        decided(&[game, several]),
        DatNameDecision::Open(_)
    ));
}

#[test]
fn one_file_name_under_two_games_names_neither() {
    let game = |source: &str, title: &str, member| {
        let mut row = ranked(source, 1, "rom.gba");
        row.canonical_dat_name = Some(title.into());
        row.through_archive_member = member;
        row
    };
    for member in [false, true] {
        let answer = decided(&[game("a", "Game", member), game("b", "Other", member)]);
        assert!(matches!(answer, DatNameDecision::Open(_)), "{answer:?}");
    }
}

#[test]
fn a_file_keeps_what_its_listed_name_says_and_its_own_kind() {
    // The side stands in the file's name, not in the game's.
    let side = |source: &str| {
        let mut row = ranked(source, 1, "Game (USA) (Side A).gba");
        row.canonical_dat_name = Some("Game (USA)".into());
        row
    };
    assert_eq!(proved(&[side("a"), side("b")]), "Game (USA) (Side A).gba");
    // An archive and a disc are the whole game.
    let mut archive = side("a");
    archive.through_archive_member = true;
    let mut disc = side("a");
    disc.loose_disc = true;
    for whole in [archive, disc] {
        assert!(matches!(
            decided(&[whole]),
            DatNameDecision::Proved(name) if name.stem == "Game (USA)"
        ));
    }
    // The primary list calls the same bytes another kind of file.
    let mut primary = ranked("a", 0, "Racer (USA).a26");
    primary.canonical_dat_name = Some("Racer (USA)".into());
    primary.same_kind = false;
    let tosec = ranked("b", 1, "Racer (1991)(Pub)(US).gba");
    assert_eq!(proved(&[primary, tosec]), "Racer (USA).gba");
}

#[test]
fn a_rename_says_so_when_the_title_is_the_persons_choice() {
    let mut chosen = row("a", Status::Current, "verified_single_match", None);
    chosen.canonical_dat_name = Some("Mid-Garts (Japan)".into());
    chosen.person_choice = true;
    let VerifiedDatName::NotUsable(why) = decide_verified_dat_name(&[chosen]) else {
        panic!("a chosen title has no catalogue file name to rename by");
    };
    assert!(why.contains("you chose this title yourself"), "{why}");
    assert!(why.contains("choose again"), "{why}");
}

#[test]
fn the_rule_refuses_ambiguity_disagreement_and_missing_names() {
    use VerifiedDatName as V;
    let ok = row(
        "a",
        Status::Current,
        "verified_single_match",
        Some("Game (USA).gba"),
    );
    assert!(matches!(
        decide_verified_dat_name(std::slice::from_ref(&ok)),
        V::Usable { .. }
    ));
    // Two catalogues agreeing is still one name.
    let same = row(
        "b",
        Status::Current,
        "verified_single_match",
        Some("Game (USA).gba"),
    );
    assert!(matches!(
        decide_verified_dat_name(&[ok.clone(), same]),
        V::Usable { .. }
    ));
    // Disagreeing catalogues: never pick one.
    let other = row(
        "b",
        Status::Current,
        "verified_single_match",
        Some("Game (Europe).gba"),
    );
    assert!(
        matches!(decide_verified_dat_name(&[ok.clone(), other]), V::NotUsable(r) if r.contains("disagree"))
    );
    // A release number in front is no other name, in either order.
    let numbered = row(
        "b",
        Status::Current,
        "verified_single_match",
        Some("z002 - Game (USA).gba"),
    );
    for rows in [
        [ok.clone(), numbered.clone()],
        [numbered.clone(), ok.clone()],
    ] {
        let V::Usable {
            rom_name,
            game_name,
            dat_source_id,
            ..
        } = decide_verified_dat_name(&rows)
        else {
            panic!("the plain name is usable");
        };
        assert_eq!(
            (&*rom_name, &*game_name, &*dat_source_id),
            ("Game (USA).gba", "Game (USA)", "a")
        );
    }
    // A plain name whose check is out of date names nothing: only the
    // numbered one is known to be right now.
    let mut old = ok.clone();
    old.status = Status::CatalogueChanged;
    for rows in [[old.clone(), numbered.clone()], [numbered.clone(), old]] {
        assert!(matches!(
            decide_verified_dat_name(&rows),
            V::Usable { game_name, .. } if game_name == "z002 - Game (USA)"
        ));
    }
    // One file name, but one list numbers the game: a ZIP is named after the
    // game, and gets the plain name in either order.
    let mut zipped = numbered.clone();
    zipped.canonical_rom_name = ok.canonical_rom_name.clone();
    zipped.through_archive_member = true;
    for rows in [[ok.clone(), zipped.clone()], [zipped, ok.clone()]] {
        let V::Usable {
            game_name,
            dat_source_id,
            through_archive_member,
            ..
        } = decide_verified_dat_name(&rows)
        else {
            panic!("the plain name is usable");
        };
        assert_eq!(
            (&*game_name, &*dat_source_id, through_archive_member),
            ("Game (USA)", "a", true)
        );
    }
    // Two numbers and no plain name: nothing to choose by.
    let twenty = row(
        "a",
        Status::Current,
        "verified_single_match",
        Some("2921 - Game (USA).gba"),
    );
    assert!(matches!(
        decide_verified_dat_name(&[numbered, twenty]),
        V::NotUsable(_)
    ));
    // A current "more than one possible match" beside a match: refuse.
    // The persisted "several candidates" verdict refuses like "conflicting".
    let ambiguous = row("b", Status::Current, "ambiguous_multiple_candidates", None);
    assert!(
        matches!(decide_verified_dat_name(&[ok.clone(), ambiguous]), V::NotUsable(r) if r.contains("more than one"))
    );
    // A match through an archive member is reported as such.
    let mut member = ok.clone();
    member.through_archive_member = true;
    assert!(matches!(
        decide_verified_dat_name(&[member]),
        V::Usable {
            through_archive_member: true,
            ..
        }
    ));
    let conflict = row("b", Status::Current, "conflicting", None);
    assert!(matches!(
        decide_verified_dat_name(&[ok.clone(), conflict]),
        V::NotUsable(_)
    ));
    // A match without a recorded file name: refuse rather than guess.
    let unnamed = row("a", Status::Current, "verified_single_match", None);
    assert!(matches!(
        decide_verified_dat_name(&[unnamed]),
        V::NotUsable(_)
    ));
    // A stale match never counts, even beside a current no-match.
    let stale = row(
        "a",
        Status::CatalogueChanged,
        "verified_single_match",
        Some("Game (USA).gba"),
    );
    let negative = row("b", Status::Current, "no_match", None);
    assert!(matches!(
        decide_verified_dat_name(&[stale, negative.clone()]),
        V::NotUsable(_)
    ));
    // A current no-match alone, or nothing at all: no name and no complaint.
    assert_eq!(decide_verified_dat_name(&[negative]), V::None);
    assert_eq!(decide_verified_dat_name(&[]), V::None);
}

#[test]
fn reading_only_referenced_catalogues_gives_the_same_rows() {
    use crate::dat::configured_catalogues::configured_catalogues_among;
    let f = verified_fixture();
    let mut registry = DatSourceRegistry::default();
    registry
        .add(DatSourceEntry::new(
            "synthetic".into(),
            "Synthetic TOSEC".into(),
            f.dat.clone(),
            DatSourceKind::File,
        ))
        .unwrap();
    let among = |wanted: Option<&std::collections::HashSet<String>>| {
        configured_catalogues_among(
            CatalogueInventoryInputs {
                local_registry: &registry,
                managed_sources: &Default::default(),
                managed_root: f.dir.path(),
                limits: DatLimits::default(),
            },
            wanted,
        )
    };
    let full = f.configured();
    let index = Database::open_read_only(&f.db)
        .unwrap()
        .saved_dat_row_index()
        .unwrap();
    // Two checked games have rows; the unchecked one has none.
    assert_eq!(index.0, [1, 2].into_iter().collect());
    assert_eq!(index.1, ["synthetic".to_string()].into_iter().collect());
    let restricted = among(Some(&index.1));
    assert_eq!(
        restricted.keys().collect::<Vec<_>>(),
        full.keys().collect::<Vec<_>>()
    );
    assert_eq!(restricted["synthetic"].sha256, full["synthetic"].sha256);
    assert!(among(Some(&Default::default())).is_empty());
    assert!(among(Some(&["other".to_string()].into_iter().collect())).is_empty());
    // The name decision is identical with the restricted map.
    let db = Database::open_read_only(&f.db).unwrap();
    assert_eq!(
        db.verified_dat_name_for_archive(1, &restricted).unwrap(),
        db.verified_dat_name_for_archive(1, &full).unwrap()
    );
}

fn sha1_hex(bytes: &[u8]) -> String {
    use sha1::Digest;
    sha1::Sha1::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn batched(
    f: &Fixture,
    ids: &[i64],
) -> std::collections::HashMap<i64, crate::database::VerifiedDatEvidence> {
    f.sized();
    Database::open_read_only(&f.db)
        .unwrap()
        .verified_dat_names_for_archives(ids, &f.configured())
        .unwrap()
}

#[test]
fn the_batched_names_equal_the_one_item_names() {
    let f = verified_fixture();
    let all = batched(&f, &[1, 2, 3, 99]);
    for id in [1, 2] {
        assert_eq!(all[&id].name, name_of(&f, id), "item {id}");
    }
    // Never checked, or not in the library: no saved row, so absent.
    assert!(!all.contains_key(&3) && !all.contains_key(&99));
    // The usable name carries the raw SHA-1 of the very file it describes.
    assert_eq!(
        all[&1].raw_sha1.as_deref(),
        Some(sha1_hex(MATCHING).as_str())
    );
    // No name, no SHA-1 to rename by.
    assert_eq!(all[&2].raw_sha1, None);
    // A file changed after its check: neither a name nor a SHA-1.
    std::fs::write(f.root.join("a.tap"), b"rewritten after the check!!").unwrap();
    let changed = batched(&f, &[1]);
    assert_eq!(changed[&1].name, name_of(&f, 1));
    assert!(matches!(changed[&1].name, VerifiedDatName::NotUsable(_)));
    assert_eq!(changed[&1].raw_sha1, None);
}

#[test]
fn an_archive_member_match_carries_the_outer_files_sha1_never_the_members() {
    let f = Fixture::new();
    f.zip("z.zip", "inner.tap", MATCHING);
    f.add(4, "z.zip", None, Some("ZX Spectrum"));
    f.run();
    let evidence = &batched(&f, &[4])[&4];
    assert!(
        matches!(
            &evidence.name,
            VerifiedDatName::Usable {
                through_archive_member: true,
                ..
            }
        ),
        "{:?}",
        evidence.name
    );
    let outer = std::fs::read(f.root.join("z.zip")).unwrap();
    assert_eq!(
        evidence.raw_sha1.as_deref(),
        Some(sha1_hex(&outer).as_str())
    );
    assert_ne!(
        evidence.raw_sha1.as_deref(),
        Some(sha1_hex(MATCHING).as_str())
    );
}

/// The names the Museum and One per game take from a match: a title, never
/// the short code of a MAME software list. The file stays verified.
#[test]
fn a_short_code_is_no_entry_name_of_a_verified_file() {
    let f = verified_fixture();
    let names = || {
        let evidence = f.evidence();
        assert!(evidence.exact.contains_key(&1), "verified");
        let entries = evidence.exact_entries.get(&1).cloned().unwrap_or_default();
        let names = entries.into_iter().map(|entry| entry.game_name);
        names.collect::<Vec<_>>()
    };
    assert_eq!(names(), ["Synthetic"]);
    let mut db = Database::open_or_create(&f.db).unwrap();
    let mut saved = db.library_dat_identities_for_item(1).unwrap().remove(0);
    saved.source.ecosystem = Some(crate::dat::model::DatEcosystem::MAMESoftwareList);
    db.persist_library_dat_identity(1, &saved).unwrap();
    db.close().unwrap();
    assert!(names().is_empty());
}

/// The system a verified match gives a game for launch: only the recorded
/// one, only from a SHA-1 or SHA-256 match, and only while the file is the
/// very one that was matched.
#[test]
fn a_verified_match_states_the_recorded_system_until_the_file_changes() {
    let f = verified_fixture();
    // As a scan records it; without a size no saved row is current.
    rusqlite::Connection::open(&f.db)
        .unwrap()
        .execute(
            "UPDATE archives SET size_bytes = ?1 WHERE id = 1",
            [MATCHING.len() as i64],
        )
        .unwrap();
    let system = || {
        Database::open_read_only(&f.db)
            .unwrap()
            .current_library_dat_evidence(&f.configured())
            .unwrap()
            .verified_systems
            .get(&1)
            .cloned()
    };
    let path = f.root.join(name_on_disk(&f));
    let before = system().expect("a current match to the recorded system");
    assert_eq!(before.current_for(&path), Some("ZX Spectrum"));
    assert_eq!(before.changed_since_verified(&path), None, "unchanged");
    assert_eq!(before.current_for(&f.dat), None, "another file");

    // A row that says the match is ambiguous, weaker or for another system.
    let edit = |change: &dyn Fn(&mut serde_json::Value)| {
        let conn = rusqlite::Connection::open(&f.db).unwrap();
        let bytes: Vec<u8> = conn
            .query_row(
                "SELECT facts_json FROM library_dat_identities WHERE archive_id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        let mut facts: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        change(&mut facts);
        conn.execute(
            "UPDATE library_dat_identities SET facts_json = ?1 WHERE archive_id = 1",
            [serde_json::to_vec(&facts).unwrap()],
        )
        .unwrap();
        let answer = system();
        conn.execute(
            "UPDATE library_dat_identities SET facts_json = ?1 WHERE archive_id = 1",
            [bytes],
        )
        .unwrap();
        answer
    };
    let saved = |change: &dyn Fn(
        &mut crate::dat::library_identity_summary::PersistedLibraryDatIdentity,
    )| {
        edit(&|facts| {
            let mut row = serde_json::from_value(facts.clone()).unwrap();
            change(&mut row);
            *facts = serde_json::to_value(row).unwrap();
        })
    };
    use crate::dat::library_identity_summary::DatVerificationState as V;
    assert!(
        saved(&|row| row.verification_state = V::VerifiedSingleMatch {
            algorithm: "MD5".into()
        })
        .is_none()
    );
    assert!(saved(&|row| row.verification_state = V::Probable).is_none());
    assert!(
        saved(&|row| row.source.configured_platform = Some("Amstrad CPC".into())).is_none(),
        "a catalogue whose system is in doubt"
    );
    assert!(saved(&|_| {}).is_some(), "restored");

    // The game is now filed under another system.
    let conn = rusqlite::Connection::open(&f.db).unwrap();
    conn.execute(
        "UPDATE platform_assignments SET platform = 'Amstrad CPC' WHERE archive_id = 1",
        [],
    )
    .unwrap();
    assert!(system().is_none());
    conn.execute(
        "UPDATE platform_assignments SET platform = 'ZX Spectrum' WHERE archive_id = 1",
        [],
    )
    .unwrap();

    // Rewriting the file, even with the same bytes, withdraws the answer.
    let bytes = std::fs::read(&path).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(&path, bytes).unwrap();
    assert_eq!(before.current_for(&path), None);
    // The refusal can then say the verified file was changed.
    assert_eq!(before.changed_since_verified(&path), Some("ZX Spectrum"));
    std::fs::remove_file(&path).unwrap();
    assert_eq!(before.current_for(&path), None);
    assert_eq!(before.changed_since_verified(&path), None, "missing");
}

fn name_on_disk(f: &Fixture) -> String {
    std::fs::read_dir(&f.root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .find(|name| std::fs::read(f.root.join(name)).unwrap() == MATCHING)
        .unwrap()
}

/// The verified-name rule and the rename candidate source (which reads
/// `current_dat_identities`) are the same rule: a name is offered in exactly
/// the cases `verified_dat_name_for_archive` calls usable (file unchanged,
/// catalogue configured, saved check fresh), and the same name.
#[test]
fn the_verified_name_and_the_rename_candidates_agree_in_every_state() {
    use crate::dat::rom_organisation::name_sources::{
        NameSource, RuleGame, catalogue_candidates, preview_by_rule,
    };
    fn both(
        f: &Fixture,
        configured: &std::collections::HashMap<
            String,
            crate::dat::configured_catalogues::ConfiguredCatalogue,
        >,
    ) -> (VerifiedDatName, Vec<String>) {
        f.sized();
        let db = Database::open_read_only(&f.db).unwrap();
        let verified = db.verified_dat_name_for_archive(1, configured).unwrap();
        let stems = catalogue_candidates(&db, 1, &f.root.join("a.tap"), configured)
            .into_iter()
            .map(|candidate| candidate.stem)
            .collect();
        (verified, stems)
    }
    let mut f = verified_fixture();
    let (verified, stems) = both(&f, &f.configured());
    assert!(
        matches!(&verified, VerifiedDatName::Usable { game_name, .. } if stems == [game_name.clone()]),
        "{verified:?} {stems:?}"
    );
    // A second list that puts a release number before the name.
    for (id, title) in [
        ("a-numbered", "z002 - Synthetic"),
        ("z-numbered", "2921 - Synthetic"),
    ] {
        let f = verified_fixture();
        let mut configured = f.configured();
        let mut second = configured["synthetic"].clone();
        second.source_id = id.into();
        configured.insert(id.into(), second);
        let mut db = Database::open_or_create(&f.db).unwrap();
        let mut row = db
            .library_dat_identity_for_item(1, "synthetic")
            .unwrap()
            .unwrap();
        row.source.source_id = id.into();
        row.canonical.canonical_dat_name = Some(title.into());
        row.canonical.canonical_rom_name = Some(format!("{title}.tap"));
        db.persist_library_dat_identity(1, &row).unwrap();
        let (verified, stems) = both(&f, &configured);
        assert_eq!(stems.len(), 2, "{stems:?}");
        let VerifiedDatName::Usable { game_name, .. } = verified else {
            panic!("{verified:?}");
        };
        assert_eq!(game_name, "Synthetic");
        // Rename by rule offers that name too, without asking which.
        let rows = preview_by_rule(
            &db,
            &[RuleGame {
                path: f.root.join("a.tap"),
                title: "a".into(),
                platform: "ZX Spectrum".into(),
            }],
            &NameSource::Catalogue,
            &Default::default(),
            &configured,
            0,
            &Default::default(),
            false,
        );
        assert_eq!(rows[0].proposed.as_ref().unwrap().stem, "Synthetic");
        assert_eq!(rows[0].candidates.len(), 2, "both can still be chosen");
    }
    // Catalogue no longer configured: neither offers a name.
    let (verified, stems) = both(&f, &Default::default());
    assert!(
        matches!(verified, VerifiedDatName::NotUsable(_)) && stems.is_empty(),
        "{stems:?}"
    );
    // Catalogue changed after the check.
    f.write_dat("Sinclair ZX Spectrum - Games - [TAP] (revised)");
    let (verified, stems) = both(&f, &f.configured());
    assert!(
        matches!(verified, VerifiedDatName::NotUsable(_)) && stems.is_empty(),
        "{stems:?}"
    );
    // File changed after the check.
    let f = verified_fixture();
    std::fs::write(f.root.join("a.tap"), b"rewritten after the check!!").unwrap();
    let (verified, stems) = both(&f, &f.configured());
    assert!(
        matches!(verified, VerifiedDatName::NotUsable(_)) && stems.is_empty(),
        "{stems:?}"
    );
}

/// Rename Games, end to end: a list made before the check, the check, only the
/// checked games' rows made again, the rename, and its Undo. The saved check
/// then still names the game: nothing has to be checked again.
#[test]
fn after_a_check_only_the_checked_rows_change_and_the_rename_undoes() {
    use crate::dat::rename_apply::list_journals;
    use crate::dat::rom_organisation::game_rename::{
        ApprovalSurface, approve_preview, undo_rename_by_id,
    };
    use crate::dat::rom_organisation::name_sources::{
        NO_VERIFIED_NAME, NameSource, PreviewControl, RuleGame, apply_by_rule, preview_by_rule,
        preview_rows_again, rule_previews,
    };
    let f = Fixture::new();
    // Taken in as a scan does, so the games can be renamed.
    let mut db = Database::open_or_create(&f.db).unwrap();
    db.register_source_folders(std::slice::from_ref(&f.root))
        .unwrap();
    let folder = db.list_source_folders().unwrap()[0].id;
    for (name, body, platform) in [
        ("a.tap", MATCHING, Some("ZX Spectrum")),
        ("c.tap", b"never checked", None),
    ] {
        std::fs::write(f.root.join(name), body).unwrap();
        let archive = crate::Archive::from_path_in_root(f.root.join(name), &f.root).unwrap();
        let id = db
            .upsert_archive(folder, &f.root, &archive)
            .unwrap()
            .archive_id;
        if let Some(platform) = platform {
            db.set_manual_platform(id, platform).unwrap();
        }
    }
    let configured = f.configured();
    let games: Vec<RuleGame> = ["a.tap", "c.tap"]
        .iter()
        .map(|name| RuleGame {
            path: f.root.join(name),
            title: "title".into(),
            platform: "ZX Spectrum".into(),
        })
        .collect();
    let paths: Vec<_> = games.iter().map(|game| game.path.clone()).collect();
    let whole = || {
        preview_by_rule(
            &db,
            &games,
            &NameSource::Catalogue,
            &Default::default(),
            &configured,
            1,
            &Default::default(),
            false,
        )
    };
    let refused = |row: &crate::dat::rom_organisation::name_sources::RuleRow| {
        row.preview
            .as_ref()
            .err()
            .is_some_and(|why| why == NO_VERIFIED_NAME)
    };
    let before = whole();
    assert!(before.iter().all(refused), "{before:?}");
    let marks = db.dat_evidence_marks(&paths).unwrap();
    assert_eq!(marks.len(), 2);
    // The queries a long preview keeps: they hold nobody up, and what a check
    // saves meanwhile is seen by the next question.
    let ids: Vec<i64> = (paths.iter())
        .map(|path| db.find_archive_id_by_absolute_path(path).unwrap().unwrap())
        .collect();
    let mut kept = db.saved_check_queries().unwrap();
    let mut as_asked_alone = || {
        for (id, path) in ids.iter().zip(&paths) {
            let mark = kept.mark(*id).unwrap();
            assert_eq!(mark, db.dat_evidence_mark(*id).unwrap(), "{path:?}");
            assert_eq!(
                kept.name_decision(*id, &configured).unwrap(),
                db.dat_name_decision(*id, &configured).unwrap(),
                "{path:?}"
            );
        }
        kept.mark(ids[0]).unwrap()
    };
    let unchecked = as_asked_alone();

    assert_eq!(f.run().verified, 1);
    assert_ne!(as_asked_alone(), unchecked);
    let now = db.dat_evidence_marks(&paths).unwrap();
    let changed: std::collections::HashSet<_> = paths
        .iter()
        .filter(|path| now[*path] != marks[*path])
        .cloned()
        .collect();
    assert_eq!(changed, [paths[0].clone()].into(), "only the game checked");
    let control = PreviewControl::default();
    let reads = crate::dat::rename_apply::identity::full_reads();
    let mut rows = Vec::new();
    preview_rows_again(
        &db,
        &games,
        &changed,
        Default::default(),
        &NameSource::Catalogue,
        &Default::default(),
        &configured,
        1,
        &Default::default(),
        false,
        &control,
        &mut |made| rows.extend(made),
    );
    assert_eq!(
        crate::dat::rename_apply::identity::full_reads(),
        reads,
        "a game just checked is not read again to show its name"
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(control.marks.lock().unwrap()[&paths[0]], now[&paths[0]]);
    let previews = rule_previews(&rows, false);
    assert_eq!(previews.len(), 1, "{:?}", rows[0].preview.as_ref().err());
    assert_eq!(previews[0].new_file_name, "Synthetic.tap");

    let journal = f.dir.path().join("journal");
    let go_on = AtomicBool::new(false);
    let approval = approve_preview(
        &previews.iter().collect::<Vec<_>>(),
        ApprovalSurface::RenamePageButton,
    );
    let id = apply_by_rule(
        &previews,
        &approval,
        &db,
        &journal,
        &go_on,
        &Default::default(),
    )
    .unwrap();
    assert!(!paths[0].exists());
    assert_eq!(
        std::fs::read(f.root.join("Synthetic.tap")).unwrap(),
        MATCHING
    );
    assert_eq!(list_journals(&journal).0.len(), 1);
    // The saved check moved with the game: it is verified under its new name.
    let game = db
        .find_archive_id_by_absolute_path(&f.root.join("Synthetic.tap"))
        .unwrap()
        .unwrap();
    assert!(matches!(
        db.verified_dat_name_for_archive(game, &configured).unwrap(),
        VerifiedDatName::Usable { .. }
    ));
    undo_rename_by_id(&journal, &id, &go_on).unwrap();
    assert_eq!(std::fs::read(&paths[0]).unwrap(), MATCHING);
    assert!(!f.root.join("Synthetic.tap").exists());
    let after = whole();
    let offered = after[0].preview.as_ref().map(|p| p.new_file_name.as_str());
    assert_eq!(offered, Ok("Synthetic.tap"), "no second check is needed");
    assert!(refused(&after[1]));
}

/// The single rename (`verified_dat_name_for_archive`), Quick Rename's batch
/// and Rename by rule answer alike for one file in every case.
#[test]
fn every_rename_gives_the_same_answer_for_one_file() {
    use crate::dat::library_identity_summary::DatVerificationState as State;
    use crate::dat::model::DatEcosystem as Provider;
    use crate::dat::rom_organisation::name_sources::{
        NAME_OPEN, NameSource, RuleGame, preview_by_rule,
    };
    let sha1 = || State::VerifiedSingleMatch {
        algorithm: "SHA-1".into(),
    };
    let md5 = State::VerifiedSingleMatch {
        algorithm: "MD5".into(),
    };
    let several = State::AmbiguousMultipleCandidates {
        algorithm: "SHA-1".into(),
        candidate_count: 2,
    };
    let (no_intro, tosec) = (Provider::NoIntro, Provider::Tosec);
    // First list's name, second list's provider, name and answer; the result.
    let cases = [
        (
            "Game (USA)",
            tosec,
            "Game (USA)",
            sha1(),
            Some("Game (USA)"),
        ),
        (
            "Game (USA)",
            tosec,
            "2921 - Game (USA)",
            sha1(),
            Some("Game (USA)"),
        ),
        (
            "2921 - Game (USA)",
            tosec,
            "Game (USA)",
            sha1(),
            Some("Game (USA)"),
        ),
        (
            "Game (USA)",
            tosec,
            "Game (1991)(Pub)(US)",
            sha1(),
            Some("Game (USA)"),
        ),
        (
            "Game (1991)(Pub)(US)",
            no_intro,
            "Game (1991)(Other)(US)",
            sha1(),
            None,
        ),
        ("Game (USA)", no_intro, "Game (USA) (En)", sha1(), None),
        ("Game (USA)", tosec, "Other (1991)(Pub)(US)", sha1(), None),
        ("Game (USA)", tosec, "2921 - Game (USA)", md5, None),
        ("Game (USA)", tosec, "Game (USA)", several, None),
    ];
    for (first, provider, second, state, expected) in cases {
        for id in ["a-second", "z-second"] {
            let f = verified_fixture();
            let mut configured = f.configured();
            let mut list = configured["synthetic"].clone();
            list.source_id = id.into();
            configured.insert(id.into(), list);
            let mut db = Database::open_or_create(&f.db).unwrap();
            let mut row = db
                .library_dat_identity_for_item(1, "synthetic")
                .unwrap()
                .unwrap();
            let mut save = |id: &str, provider, name: &str, state: &State| {
                row.source.source_id = id.into();
                row.source.ecosystem = Some(provider);
                row.canonical.canonical_dat_name = Some(name.into());
                row.canonical.canonical_rom_name = Some(format!("{name}.tap"));
                row.verification_state = state.clone();
                db.persist_library_dat_identity(1, &row).unwrap();
            };
            save("synthetic", no_intro, first, &sha1());
            save(id, provider, second, &state);
            f.sized();
            let say = format!("{first} / {second} / {id}");
            let named = |answer: VerifiedDatName| match answer {
                VerifiedDatName::Usable { rom_name, .. } => {
                    Some(rom_name.trim_end_matches(".tap").to_string())
                }
                _ => None,
            };
            let single = db.verified_dat_name_for_archive(1, &configured).unwrap();
            assert_eq!(named(single).as_deref(), expected, "single: {say}");
            let mut batch = db
                .verified_dat_names_for_archives(&[1], &configured)
                .unwrap();
            let batch = batch.remove(&1).unwrap().name;
            assert_eq!(named(batch).as_deref(), expected, "batch: {say}");
            let rows = preview_by_rule(
                &db,
                &[RuleGame {
                    path: f.root.join("a.tap"),
                    title: "a".into(),
                    platform: "ZX Spectrum".into(),
                }],
                &NameSource::Catalogue,
                &Default::default(),
                &configured,
                0,
                &Default::default(),
                false,
            );
            let by_rule = rows[0].proposed.as_ref().map(|one| one.stem.as_str());
            assert_eq!(by_rule, expected, "by rule: {say}");
            if expected.is_none() {
                let why = rows[0].preview.as_ref().unwrap_err();
                assert!(why.starts_with(NAME_OPEN), "{say}: {why}");
                assert!(!rows[0].candidates.is_empty(), "{say}");
            }
        }
    }
}

/// The catalogue lists the same bytes twice, and the person says which title
/// theirs is. Every rename then uses that title, also beside another
/// catalogue that would go first; after Undo it asks again.
#[test]
fn a_title_the_person_chose_names_the_file_in_every_rename() {
    use crate::dat::library_identity_summary::DatVerificationState as State;
    use crate::dat::rom_organisation::name_sources::{
        NAME_OPEN, NameSource, RuleGame, preview_by_rule,
    };
    let f = Fixture::new();
    let hash = "3841bbf35b3033e9f06b30c4d6f9d9127a8288b3";
    let entry = |name: &str| {
        format!(
            "<game name=\"{name}\"><rom name=\"{name}.tap\" size=\"23\" sha1=\"{hash}\"/></game>"
        )
    };
    let header = "Sinclair ZX Spectrum - Games - [TAP]";
    let (first, theirs) = ("Racer (1991)(Pub)(Side A)", "Racer (1991)(Pub)(Dual)");
    std::fs::write(
        &f.dat,
        format!(
            "<datafile><header><name>{header}</name><description>{header}</description><version>synthetic-1</version><author>TOSEC</author></header>{}{}</datafile>",
            entry(first),
            entry(theirs)
        ),
    )
    .unwrap();
    f.add(1, "a.tap", Some(MATCHING), Some("ZX Spectrum"));
    f.run();
    f.sized();
    let configured = f.configured();
    let game = [RuleGame {
        path: f.root.join("a.tap"),
        title: "a".into(),
        platform: "ZX Spectrum".into(),
    }];
    // What each rename says: the single one, and by rule.
    let names = |configured: &std::collections::HashMap<_, _>| {
        let db = Database::open_read_only(&f.db).unwrap();
        let single = match db.verified_dat_name_for_archive(1, configured).unwrap() {
            VerifiedDatName::Usable { rom_name, .. } => Ok(rom_name),
            other => Err(format!("{other:?}")),
        };
        let rows = preview_by_rule(
            &db,
            &game,
            &NameSource::Catalogue,
            &Default::default(),
            configured,
            0,
            &Default::default(),
            false,
        );
        let by_rule = match &rows[0].proposed {
            Some(one) => Ok(one.stem.clone()),
            None => Err(rows[0].preview.as_ref().unwrap_err().clone()),
        };
        (single, by_rule)
    };
    let asks = |(single, by_rule): (Result<String, String>, Result<String, String>)| {
        assert!(single.is_err(), "{single:?}");
        assert!(!by_rule.unwrap_err().is_empty());
    };
    asks(names(&configured));

    let mut db = Database::open_or_create(&f.db).unwrap();
    db.choose_library_dat_title(1, "synthetic", theirs).unwrap();
    let chosen = || (Ok(format!("{theirs}.tap")), Ok(theirs.to_string()));
    assert_eq!(names(&configured), chosen());

    // Another catalogue, of the kind that names files first, says otherwise.
    let mut both = configured.clone();
    let mut second = both["synthetic"].clone();
    second.source_id = "a-second".into();
    both.insert("a-second".into(), second);
    let mut row = db
        .library_dat_identity_for_item(1, "synthetic")
        .unwrap()
        .unwrap();
    row.source.source_id = "a-second".into();
    row.source.ecosystem = Some(crate::dat::model::DatEcosystem::NoIntro);
    row.person_choice = None;
    row.canonical.canonical_dat_name = Some("Other (USA)".into());
    row.canonical.canonical_rom_name = Some("Other (USA).tap".into());
    assert!(matches!(
        row.verification_state,
        State::VerifiedSingleMatch { .. }
    ));
    db.persist_library_dat_identity(1, &row).unwrap();
    assert_eq!(names(&both), chosen());

    db.undo_library_dat_title_choice(1, "synthetic").unwrap();
    let (single, by_rule) = names(&both);
    assert!(single.is_err(), "{single:?}");
    assert!(by_rule.unwrap_err().starts_with(NAME_OPEN));
}

/// A MAME software list verifies a file but never names it (its short code is
/// not a file name); another list that verified it still can. An arcade set
/// keeps its short name, which there is the file name.
#[test]
fn a_mame_software_list_verifies_but_never_names_the_file() {
    use crate::dat::model::DatEcosystem;
    let list = |ecosystem| SavedDatNameRow {
        ecosystem: Some(ecosystem),
        ..row(
            "list",
            Status::Current,
            "verified_single_match",
            Some("barb2.gba"),
        )
    };
    match decide_verified_dat_name(&[list(DatEcosystem::MAMESoftwareList)]) {
        VerifiedDatName::NotUsable(reason) => {
            assert!(reason.contains("file name is kept"), "{reason}")
        }
        other => panic!("a software list must not name the file: {other:?}"),
    }
    assert!(matches!(
        decide_verified_dat_name(&[list(DatEcosystem::MAMEArcade)]),
        VerifiedDatName::Usable { .. }
    ));
    let named = SavedDatNameRow {
        ecosystem: Some(DatEcosystem::NoIntro),
        ..row(
            "other",
            Status::Current,
            "verified_single_match",
            Some("Barbarian II (1990)(Ocean).gba"),
        )
    };
    match decide_verified_dat_name(&[list(DatEcosystem::MAMESoftwareList), named]) {
        VerifiedDatName::Usable { rom_name, .. } => {
            assert_eq!(rom_name, "Barbarian II (1990)(Ocean).gba")
        }
        other => panic!("another catalogue may still name it: {other:?}"),
    }
}

/// A file that already has its release number in its name keeps it, whether or
/// not another list has the same name without it.
#[test]
fn a_release_number_in_the_file_name_is_never_taken_off() {
    let mut rows = vec![
        ranked("plain", 0, "Star Miner (Europe).gba"),
        ranked("numbered", 0, "0123 - Star Miner (Europe).gba"),
    ];
    let mut called = |stem: &str| {
        for row in &mut rows {
            row.file_stem = Some(stem.into());
        }
        proved(&rows)
    };
    assert_eq!(called("star miner"), "Star Miner (Europe).gba");
    assert_eq!(called("Star Miner (Europe)"), "Star Miner (Europe).gba");
    assert_eq!(
        called("0123 - Star Miner (Europe)"),
        "0123 - Star Miner (Europe).gba"
    );
    // Another number is not this release's.
    assert_eq!(
        called("0124 - Star Miner (Europe)"),
        "Star Miner (Europe).gba"
    );
}

/// What another catalogue calls the same contents is kept with the saved
/// result, and changes nothing else in it.
#[test]
fn another_catalogues_name_is_kept_word_for_word_with_the_saved_match() {
    use crate::dat::library_identity_summary::CatalogueListing;
    let f = verified_fixture();
    let mut db = Database::open_or_create(&f.db).unwrap();
    let mut before = db.library_dat_identities_for_item(1).unwrap();
    let source = before[0].source.source_id.clone();
    let listed = vec![CatalogueListing {
        catalogue: "Years".into(),
        provider: Some(crate::dat::model::DatEcosystem::Tosec),
        name: "Star Miner (1988)(Acme)[a][0123]".into(),
        file: None,
    }];
    let about = |archive_id: i64, source_id: &str| crate::database::OtherCatalogueNames {
        archive_id,
        source_id: source_id.into(),
        name: before[0].canonical.canonical_dat_name.clone(),
        hashes: before[0].audited_hashes.clone(),
        listed: listed.clone(),
    };
    // Saved again since, from other contents or under another name: these
    // names are not about that result.
    let mut other_contents = about(1, &source);
    other_contents.hashes.sha1 = Some("0".repeat(40));
    let mut other_name = about(1, &source);
    other_name.name = Some("Another Game".into());
    let rows = [
        about(1, "no such list"),
        about(999, &source),
        other_contents,
        other_name,
    ];
    assert_eq!(db.record_other_catalogue_names(&rows).unwrap(), 0);
    assert_eq!(db.library_dat_identities_for_item(1).unwrap(), before);
    let rows = [about(1, &source)];
    assert_eq!(db.record_other_catalogue_names(&rows).unwrap(), 1);
    before[0].also_listed_as = listed;
    let after = db.library_dat_identities_for_item(1).unwrap();
    assert_eq!(after, before);
    // A build that does not know a field reads the rest.
    let mut newer = serde_json::to_value(&after[0]).unwrap();
    newer["a_later_field"] = serde_json::json!(["x"]);
    let read: crate::dat::library_identity_summary::PersistedLibraryDatIdentity =
        serde_json::from_value(newer).unwrap();
    assert_eq!(read, after[0]);
}

/// "Name my games by" only picks among names proved for these contents, and
/// says so when the chosen list has none.
#[test]
fn a_naming_choice_picks_the_list_and_says_when_it_cannot() {
    use crate::dat::library_identity_summary::CatalogueListing;
    use crate::dat::model::DatEcosystem;
    use crate::dat::naming_preference::{KEEPS_YOUR_NAMES, NamesBy};
    let list = |source: &str, name: &str, by: NamesBy| {
        let mut row = ranked(source, 0, &format!("{name}.gba"));
        row.ecosystem = Some(DatEcosystem::NoIntro);
        row.file_stem = Some("0123 - Star Miner (Europe)".into());
        row.names_by = by;
        row.also_listed_as = vec![CatalogueListing {
            catalogue: "Years".into(),
            provider: Some(DatEcosystem::Tosec),
            name: "Star Miner (1988)(Acme)[0123]".into(),
            file: Some("Star Miner (1988)(Acme)[0123].gba".into()),
        }];
        row
    };
    let rows = |by| {
        [
            list("numbers", "0123 - Star Miner (Europe)", by),
            list("plain", "Star Miner (Europe)", by),
        ]
    };
    let name = |by| match decided(&rows(by)) {
        DatNameDecision::Proved(name) => name,
        other => panic!("{other:?}"),
    };
    let stem = |by| name(by).stem;
    // Not asked: the number the file has stays. Asked for plain names: it goes.
    assert_eq!(stem(NamesBy::Automatic), "0123 - Star Miner (Europe)");
    assert_eq!(stem(NamesBy::NoIntroNumbered), "0123 - Star Miner (Europe)");
    assert_eq!(stem(NamesBy::NoIntro), "Star Miner (Europe)");
    let theirs = name(NamesBy::Tosec);
    assert_eq!(theirs.rom_name, "Star Miner (1988)(Acme)[0123].gba");
    assert_eq!(theirs.recorded_from.unwrap().catalogue, "Years");
    assert_eq!(theirs.note, None);
    // Redump does not have it: the automatic name, and why.
    let instead = name(NamesBy::Redump);
    assert_eq!(instead.stem, "0123 - Star Miner (Europe)");
    assert!(instead.note.unwrap().contains("Redump has no single name"));
    let kept = decided(&rows(NamesBy::KeepMine));
    assert_eq!(kept, DatNameDecision::NotUsable(KEEPS_YOUR_NAMES.into()));
    // A title the person chose for this game goes before the system's choice.
    let mut mine = rows(NamesBy::Tosec);
    mine[1].person_choice = true;
    assert_eq!(proved(&mine), "Star Miner (Europe).gba");
    // A recorded name without an exact match behind it is not used.
    let mut weak = list("plain", "Star Miner (Europe)", NamesBy::Tosec);
    weak.exact = false;
    match decided(&[weak]) {
        DatNameDecision::Proved(name) => assert!(name.recorded_from.is_none()),
        other => panic!("{other:?}"),
    }
}

/// A rename that stopped goes on with the names the person approved, also when
/// they chose other names for the system since.
#[test]
fn a_resumed_rename_keeps_the_approved_names_after_the_naming_choice_changed() {
    use crate::dat::configured_catalogues::named_as_chosen;
    use crate::dat::library_identity_summary::CatalogueListing;
    use crate::dat::naming_preference::{KEEPS_YOUR_NAMES, NamesBy, NamingPreference};
    use crate::dat::rom_organisation::bulk_request::{BulkRequest, TakeUp, settle_and_check};
    use crate::dat::rom_organisation::name_sources::{NameSource, RuleGame, preview_by_rule};
    let f = Fixture::new();
    // Taken in as a scan does, so the game can be renamed.
    let mut db = Database::open_or_create(&f.db).unwrap();
    db.register_source_folders(std::slice::from_ref(&f.root))
        .unwrap();
    let folder = db.list_source_folders().unwrap()[0].id;
    std::fs::write(f.root.join("a.tap"), MATCHING).unwrap();
    let archive = crate::Archive::from_path_in_root(f.root.join("a.tap"), &f.root).unwrap();
    let id = db
        .upsert_archive(folder, &f.root, &archive)
        .unwrap()
        .archive_id;
    db.set_manual_platform(id, "ZX Spectrum").unwrap();
    assert_eq!(f.run().verified, 1);
    let saved = db.library_dat_identities_for_item(id).unwrap().remove(0);
    let row = crate::database::OtherCatalogueNames {
        archive_id: id,
        source_id: saved.source.source_id.clone(),
        name: saved.canonical.canonical_dat_name.clone(),
        hashes: saved.audited_hashes.clone(),
        listed: vec![CatalogueListing {
            catalogue: "Another list".into(),
            provider: Some(crate::dat::model::DatEcosystem::Redump),
            name: "Theirs (Europe)".into(),
            file: Some("Theirs (Europe).tap".into()),
        }],
    };
    assert_eq!(db.record_other_catalogue_names(&[row]).unwrap(), 1);
    let game = [RuleGame {
        path: f.root.join("a.tap"),
        title: "a".into(),
        platform: "ZX Spectrum".into(),
    }];
    let previewed = |by: NamesBy| {
        let mut choice = NamingPreference::default();
        choice.set_system("ZX Spectrum", Some(by));
        preview_by_rule(
            &db,
            &game,
            &NameSource::Catalogue,
            &Default::default(),
            &named_as_chosen(f.configured(), choice),
            0,
            &Default::default(),
            false,
        )
        .remove(0)
        .preview
    };
    let approved = previewed(NamesBy::Redump).unwrap();
    assert_eq!(approved.destination, f.root.join("Theirs (Europe).tap"));
    // Stopped before its first game; then the choice changes, twice.
    let scratch = tempfile::tempdir().unwrap();
    let journal = scratch.path().join("journal");
    std::fs::create_dir(&journal).unwrap();
    let request = BulkRequest::new("bulk-1".into(), std::slice::from_ref(&approved));
    request.save(&journal).unwrap();
    assert_eq!(
        previewed(NamesBy::KeepMine).unwrap_err(),
        KEEPS_YOUR_NAMES,
        "a new preview follows the new choice"
    );
    let automatic = previewed(NamesBy::Automatic).unwrap();
    assert_eq!(automatic.destination, f.root.join("Synthetic.tap"));
    let ready = settle_and_check(
        &db,
        &journal,
        "bulk-1",
        &Default::default(),
        None,
        TakeUp::Waiting,
    )
    .unwrap();
    assert!(ready.problems.is_empty(), "{:?}", ready.problems);
    let goes_on: Vec<_> = ready.previews.iter().map(|one| &one.destination).collect();
    assert_eq!(goes_on, [&approved.destination]);
}

/// The single rename and the rename by rule both follow the choice made for
/// the game's own system, and nothing saved changes with it.
#[test]
fn every_rename_follows_the_naming_choice_of_the_games_system() {
    use crate::dat::configured_catalogues::named_as_chosen;
    use crate::dat::library_identity_summary::CatalogueListing;
    use crate::dat::naming_preference::{KEEPS_YOUR_NAMES, NamesBy, NamingPreference};
    use crate::dat::rom_organisation::name_sources::{NameSource, RuleGame, preview_by_rule};
    let f = verified_fixture();
    f.sized();
    let mut db = Database::open_or_create(&f.db).unwrap();
    let saved = db.library_dat_identities_for_item(1).unwrap().remove(0);
    let row = crate::database::OtherCatalogueNames {
        archive_id: 1,
        source_id: saved.source.source_id.clone(),
        name: saved.canonical.canonical_dat_name.clone(),
        hashes: saved.audited_hashes.clone(),
        listed: vec![CatalogueListing {
            catalogue: "Another list".into(),
            provider: Some(crate::dat::model::DatEcosystem::Redump),
            name: "Theirs (Europe)".into(),
            file: Some("Theirs (Europe).tap".into()),
        }],
    };
    assert_eq!(db.record_other_catalogue_names(&[row]).unwrap(), 1);
    let before = db.library_dat_identities_for_item(1).unwrap();
    let game = [RuleGame {
        path: f.root.join("a.tap"),
        title: "a".into(),
        platform: "ZX Spectrum".into(),
    }];
    let names = |system: &str, by: NamesBy| {
        let mut choice = NamingPreference::default();
        choice.set_system(system, Some(by));
        let lists = named_as_chosen(f.configured(), choice);
        let single = match db.verified_dat_name_for_archive(1, &lists).unwrap() {
            VerifiedDatName::Usable {
                rom_name,
                dat_source_id,
                ..
            } => Ok((rom_name, dat_source_id)),
            VerifiedDatName::NotUsable(why) => Err(why),
            VerifiedDatName::None => Err("none".into()),
        };
        let rows = preview_by_rule(
            &db,
            &game,
            &NameSource::Catalogue,
            &Default::default(),
            &lists,
            0,
            &Default::default(),
            false,
        );
        let by_rule = match &rows[0].proposed {
            Some(one) => Ok((one.stem.clone(), one.label.clone())),
            None => Err(rows[0].preview.as_ref().unwrap_err().clone()),
        };
        (single, by_rule)
    };
    let (single, by_rule) = names("ZX Spectrum", NamesBy::Redump);
    let theirs = ("Theirs (Europe).tap".into(), "Another list".into());
    assert_eq!(single, Ok(theirs));
    let theirs = ("Theirs (Europe)".into(), "catalogue Another list".into());
    assert_eq!(by_rule, Ok(theirs));
    let (single, by_rule) = names("ZX Spectrum", NamesBy::KeepMine);
    assert_eq!(single, Err(KEEPS_YOUR_NAMES.into()));
    assert_eq!(by_rule, Err(KEEPS_YOUR_NAMES.into()));
    // Another system's choice is not this game's.
    let (single, by_rule) = names("Amiga", NamesBy::Redump);
    assert_eq!(single.unwrap().0, "Synthetic.tap");
    assert_eq!(by_rule.unwrap().0, "Synthetic");
    assert_eq!(db.library_dat_identities_for_item(1).unwrap(), before);
}
