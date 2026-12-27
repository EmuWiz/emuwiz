use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::*;
use crate::identity_source::path_map::{PathMapping, PathMappings, ProviderPathKind};
use crate::identity_source::romm::normalise::{NormalisationReport, normalise_rom};

const CRC: &str = "4a3df3ca";
const MD5: &str = "a39fba5fe056ae0fb25ded19f1cdaeed";
const SHA1: &str = "5f110864af252462e144aa01a7a6ecb88d2a4eb1";

fn mappings() -> PathMappings {
    PathMappings::validate(
        &[PathMapping {
            provider_prefix: "roms".to_string(),
            archivefs_prefix: PathBuf::from("/lib"),
            provider_aliases: Vec::new(),
        }],
        &[],
        ProviderPathKind::ProviderRelative,
    )
    .unwrap()
}

/// A RomM entry as RomM 5.3.1 reports it: `roms/<platform>/<file>`.
fn rom(id: u64, platform_id: u64, slug: &str, file: &str, hashed: bool) -> ExternalIdentityRecord {
    rom_with(id, platform_id, slug, file, hashed, json!({}))
}

/// [`rom`] with extra RomM fields (`missing_from_fs`, `files`, ...).
fn rom_with(
    id: u64,
    platform_id: u64,
    slug: &str,
    file: &str,
    hashed: bool,
    extra: Value,
) -> ExternalIdentityRecord {
    let mut value: Value = json!({
        "id": id,
        "platform_id": platform_id,
        "platform_slug": slug,
        "platform_display_name": slug.to_uppercase(),
        "fs_path": format!("roms/{slug}"),
        "fs_name": file,
        "fs_size_bytes": 4,
        "name": "Game"
    });
    if hashed {
        value["crc_hash"] = json!(CRC);
        value["md5_hash"] = json!(MD5);
        value["sha1_hash"] = json!(SHA1);
    }
    for (key, field) in extra.as_object().unwrap() {
        value[key] = field.clone();
    }
    let mut report = NormalisationReport::default();
    normalise_rom(&value, "server", &mappings(), 1, &mut report).unwrap()
}

fn cache(records: Vec<ExternalIdentityRecord>, imported_at: i64) -> IdentityCache {
    IdentityCache {
        format_version: crate::identity_source::cache::CACHE_FORMAT_VERSION,
        provider: crate::identity_source::model::IdentityProvider::Romm,
        server_id: "server".to_string(),
        server_version: None,
        source_fingerprint: "test".to_string(),
        imported_at_unix_seconds: imported_at,
        platforms: Vec::new(),
        records,
        rejected_hashes: Vec::new(),
        unknown_platforms: Vec::new(),
        server_reported_total: None,
    }
}

fn moves(pairs: &[(&str, &str)]) -> BTreeMap<PathBuf, PathBuf> {
    pairs
        .iter()
        .map(|(a, b)| (PathBuf::from(a), PathBuf::from(b)))
        .collect()
}

fn only(predictions: &[Prediction], new: &str) -> Prediction {
    predictions
        .iter()
        .find(|p| p.new == Path::new(new))
        .cloned()
        .unwrap_or_else(|| panic!("no prediction for {new}: {predictions:?}"))
}

/// A rename in the same platform folder, with all three hashes: RomM keeps
/// the entry. A game RomM does not list gets no prediction.
#[test]
fn a_same_platform_rename_keeps_the_entry() {
    let snes = rom(1, 10, "snes", "Game.sfc", true);
    assert_eq!(
        snes.archivefs_path.as_deref(),
        Some(Path::new("/lib/snes/Game.sfc"))
    );
    let cache = cache(vec![snes, rom(2, 11, "nes", "Other.nes", true)], 1);
    let found = predict(
        &cache,
        &moves(&[
            ("/lib/snes/Game.sfc", "/lib/snes/Game (USA).sfc"),
            ("/lib/snes/Unknown.sfc", "/lib/snes/Unknown (USA).sfc"),
        ]),
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].outcome, Outcome::Continues);
    assert_eq!(found[0].rom_id, "1");
    let line = prediction_line(&found[0]);
    assert!(
        line.starts_with("RomM (predicted) Game (USA).sfc: keeps its entry"),
        "{line}"
    );
}

/// Each case RomM cannot follow is told apart, with its reason.
#[test]
fn each_case_rom_m_cannot_follow_is_named() {
    let cache = cache(
        vec![
            rom(1, 10, "snes", "Cross.sfc", true),
            rom(2, 10, "snes", "Hashless.sfc", false),
            rom(3, 11, "nes", "Other.nes", true),
            rom(4, 10, "snes", "Taken.sfc", true),
            rom(5, 10, "snes", "Taker.sfc", true),
            rom(6, 10, "snes", "Outside.sfc", true),
            rom(7, 10, "snes", "Sub.sfc", true),
        ],
        1,
    );
    // Rom 4 and 5 share hashes in this fixture, so take them alone below.
    let found = predict(
        &cache,
        &moves(&[
            ("/lib/snes/Cross.sfc", "/lib/nes/Cross.nes"),
            ("/lib/snes/Hashless.sfc", "/lib/snes/Hashless (USA).sfc"),
            ("/lib/snes/Outside.sfc", "/elsewhere/Outside.sfc"),
            ("/lib/snes/Sub.sfc", "/lib/snes/Hacks/Sub.sfc"),
        ]),
    );
    assert_eq!(
        only(&found, "/lib/nes/Cross.nes").outcome,
        Outcome::CrossPlatform
    );
    assert_eq!(
        only(&found, "/lib/snes/Hashless (USA).sfc").outcome,
        Outcome::MissingHashes
    );
    assert_eq!(
        only(&found, "/elsewhere/Outside.sfc").outcome,
        Outcome::OutsideRomm
    );
    let sub = only(&found, "/lib/snes/Hacks/Sub.sfc");
    assert_eq!(sub.outcome, Outcome::OutsideRomm);
    assert!(sub.why.contains("directly in its platform folder"));

    let taken = predict(
        &cache,
        &moves(&[("/lib/snes/Taker.sfc", "/lib/snes/Taken.sfc")]),
    );
    assert_eq!(taken[0].outcome, Outcome::NameTaken);
    // A forecast from an old list says how old, and claims nothing certain.
    assert!(taken[0].why.contains("read on "), "{}", taken[0].why);
    assert!(!taken[0].why.contains("stays missing"), "{}", taken[0].why);
    assert!(!taken[0].new.to_string_lossy().ends_with('/'));

    // Two identical games moved together on one platform: ambiguous.
    let both = predict(
        &cache,
        &moves(&[
            ("/lib/snes/Taken.sfc", "/lib/snes/A.sfc"),
            ("/lib/snes/Taker.sfc", "/lib/snes/B.sfc"),
        ]),
    );
    assert!(
        both.iter().all(|p| p.outcome == Outcome::Ambiguous),
        "{both:?}"
    );
    // A folder that is not one of RomM's platform folders.
    let unknown = predict(
        &cache,
        &moves(&[("/lib/snes/Cross.sfc", "/lib/Misc/Cross.sfc")]),
    );
    assert_eq!(unknown[0].outcome, Outcome::OutsideRomm);
    assert!(unknown[0].why.contains("not a RomM platform folder"));
}

/// Owner 2026-12-03: bulk moves and their Undo. An Undo before RomM's
/// records are imported again finds RomM still naming the original file, so
/// its entry stays; after an import, the Undo is predicted like any move.
#[test]
fn bulk_moves_and_their_undo_are_predicted() {
    let records = vec![
        rom(1, 10, "snes", "A.sfc", true),
        rom(2, 11, "nes", "B.nes", false),
    ];
    let forward = moves(&[
        ("/lib/snes/A.sfc", "/lib/snes/A (USA).sfc"),
        ("/lib/nes/B.nes", "/lib/nes/B (USA).nes"),
    ]);
    let before = cache(records, 1);
    let found = predict(&before, &forward);
    assert_eq!(found.len(), 2);
    let back: BTreeMap<PathBuf, PathBuf> = forward
        .iter()
        .map(|(a, b)| (b.clone(), a.clone()))
        .collect();
    let undo = predict(&before, &back);
    assert_eq!(undo.len(), 2, "{undo:?}");
    assert!(undo.iter().all(|p| p.outcome == Outcome::Continues));
    assert!(undo[0].why.contains("has not seen the earlier change"));
}

/// History: a prediction is confirmed only by an import after the change.
#[test]
fn only_a_later_import_confirms() {
    let prediction = Prediction {
        old: "/lib/snes/Game.sfc".into(),
        new: "/lib/snes/Game (USA).sfc".into(),
        rom_id: "1".into(),
        server_id: Some("server".into()),
        outcome: Outcome::Continues,
        why: "x".into(),
    };
    let same = cache(vec![rom(1, 10, "snes", "Game.sfc", true)], 100);
    assert_eq!(confirm(&same, &prediction, 200), Confirmation::NotYet);
    // Imported later, but RomM has not scanned yet: still the old name.
    assert_eq!(confirm(&same, &prediction, 50), Confirmation::NotYet);
    let kept = cache(vec![rom(1, 10, "snes", "Game (USA).sfc", true)], 300);
    assert_eq!(confirm(&kept, &prediction, 200), Confirmation::Kept);
    let fresh = cache(vec![rom(9, 10, "snes", "Game (USA).sfc", true)], 300);
    assert_eq!(
        confirm(&fresh, &prediction, 200),
        Confirmation::NewEntry { rom_id: "9".into() }
    );
    assert_eq!(
        confirm(&cache(Vec::new(), 300), &prediction, 200),
        Confirmation::NotListed
    );
    let line = confirmation_line(&prediction, &Confirmation::Kept);
    assert!(line.starts_with("RomM (confirmed by the last import)"));
    let pending = confirmation_line(&prediction, &Confirmation::NotYet);
    assert!(pending.contains("(predicted)") && pending.contains("not confirmed yet"));
}

/// Codex #719: once RomM reports the old file missing it has scanned; with
/// nothing at the new name, History says so instead of waiting for a scan.
#[test]
fn a_scan_that_marked_the_old_file_missing_is_not_waiting() {
    let prediction = Prediction {
        old: "/lib/snes/Game.sfc".into(),
        new: "/lib/snes/Hacks/Game.sfc".into(),
        rom_id: "1".into(),
        server_id: Some("server".into()),
        outcome: Outcome::OutsideRomm,
        why: "x".into(),
    };
    let missing = rom_with(
        1,
        10,
        "snes",
        "Game.sfc",
        true,
        json!({"missing_from_fs": true}),
    );
    assert_eq!(
        confirm(&cache(vec![missing], 300), &prediction, 200),
        Confirmation::NotListed
    );
    let present = rom(1, 10, "snes", "Game.sfc", true);
    assert_eq!(
        confirm(&cache(vec![present], 300), &prediction, 200),
        Confirmation::NotYet
    );
}

/// Codex #719: RomM keeps one record per game, with its other files in
/// `related_files`; a game of several files is never promised continuity.
#[test]
fn a_multi_file_game_in_one_record_is_not_promised_its_entry() {
    let disc = rom_with(
        1,
        10,
        "psx",
        "Game.cue",
        true,
        json!({"has_multiple_files": true,
               "files": [{"file_name": "Game.cue"}, {"file_name": "Game (Track 1).bin"}]}),
    );
    assert!(disc.related_files.len() > 1, "{:?}", disc.related_files);
    let found = predict(
        &cache(vec![disc], 1),
        &moves(&[("/lib/psx/Game.cue", "/lib/psx/Game (USA).cue")]),
    );
    assert_eq!(found[0].outcome, Outcome::MissingHashes, "{found:?}");
}

/// Codex #719: an entry RomM already reports missing with the same hashes on
/// the same platform is another candidate, so the match is ambiguous and the
/// moved game's entry is not promised.
#[test]
fn an_identical_missing_entry_makes_the_match_ambiguous() {
    let moved = rom(1, 10, "snes", "Game.sfc", true);
    let earlier = rom_with(
        2,
        10,
        "snes",
        "Gone.sfc",
        true,
        json!({"missing_from_fs": true}),
    );
    let found = predict(
        &cache(vec![moved.clone(), earlier], 1),
        &moves(&[("/lib/snes/Game.sfc", "/lib/snes/Game (USA).sfc")]),
    );
    assert_eq!(found[0].outcome, Outcome::Ambiguous, "{found:?}");
    assert!(found[0].why.contains("does not keep this one"));
    // The same entry missing on another platform is not a candidate.
    let elsewhere = rom_with(
        3,
        11,
        "nes",
        "Gone.nes",
        true,
        json!({"missing_from_fs": true}),
    );
    let found = predict(
        &cache(vec![moved, elsewhere], 1),
        &moves(&[("/lib/snes/Game.sfc", "/lib/snes/Game (USA).sfc")]),
    );
    assert_eq!(found[0].outcome, Outcome::Continues, "{found:?}");
}

/// Codex #727: an entry RomM reports missing at the new name (the original
/// one, met while undoing a rename) never confirms the change.
#[test]
fn a_missing_entry_at_the_new_name_confirms_nothing() {
    let undo = Prediction {
        old: "/lib/snes/Game (USA).sfc".into(),
        new: "/lib/snes/Game.sfc".into(),
        rom_id: "1".into(),
        server_id: Some("server".into()),
        outcome: Outcome::Continues,
        why: "x".into(),
    };
    let original = rom_with(
        1,
        10,
        "snes",
        "Game.sfc",
        true,
        json!({"missing_from_fs": true}),
    );
    let renamed = rom(1, 10, "snes", "Game (USA).sfc", true);
    assert_eq!(
        confirm(&cache(vec![original.clone(), renamed], 300), &undo, 200),
        Confirmation::NotYet,
        "RomM still lists the other name as present: it has not scanned since"
    );
    assert_eq!(
        confirm(&cache(vec![original], 300), &undo, 200),
        Confirmation::NotListed
    );
}

/// Codex #727: only an import from the server that made the prediction
/// confirms it; a prediction that does not name its server is never
/// confirmed.
#[test]
fn only_the_same_rom_m_server_confirms() {
    let mut prediction = Prediction {
        old: "/lib/snes/Game.sfc".into(),
        new: "/lib/snes/Game (USA).sfc".into(),
        rom_id: "1".into(),
        server_id: Some("server".into()),
        outcome: Outcome::Continues,
        why: "x".into(),
    };
    let mut other = cache(vec![rom(1, 10, "snes", "Game (USA).sfc", true)], 300);
    assert_eq!(confirm(&other, &prediction, 200), Confirmation::Kept);
    other.server_id = "another server".into();
    assert_eq!(confirm(&other, &prediction, 200), Confirmation::OtherServer);
    other.server_id = "server".into();
    prediction.server_id = None;
    assert_eq!(confirm(&other, &prediction, 200), Confirmation::OtherServer);
    let old: Prediction = serde_json::from_value(json!({
        "old": "/lib/snes/Game.sfc", "new": "/lib/snes/Game (USA).sfc",
        "rom_id": "1", "outcome": "continues", "why": "x"
    }))
    .unwrap();
    assert_eq!(
        old.server_id, None,
        "records written before this still read"
    );
    let line = confirmation_line(&prediction, &Confirmation::OtherServer);
    assert!(line.contains("(predicted)") && line.contains("another RomM server"));
    // Predictions name the server whose records made them.
    let found = predict(
        &cache(vec![rom(1, 10, "snes", "Game.sfc", true)], 1),
        &moves(&[("/lib/snes/Game.sfc", "/lib/snes/Game (USA).sfc")]),
    );
    assert_eq!(found[0].server_id.as_deref(), Some("server"));
}

/// The age of RomM's list is read from the first lines of what is on disk.
#[test]
fn the_day_the_list_was_read_comes_from_the_published_import() {
    use crate::identity_source::cache::IdentityCacheLocation;
    use crate::identity_source::model::IdentityProvider;
    let root = tempfile::tempdir().unwrap();
    let place = IdentityCacheLocation::new(root.path(), IdentityProvider::Romm);
    assert_eq!(place.imported_at(), None);
    std::fs::create_dir_all(place.directory()).unwrap();
    let head = r#"{"format_version":1,"imported_at_unix_seconds":1796314280,"records":["#;
    std::fs::write(place.cache_path(), head).unwrap();
    assert_eq!(
        place.imported_at().map(read_on).as_deref(),
        Some("2026-12-03")
    );
}
