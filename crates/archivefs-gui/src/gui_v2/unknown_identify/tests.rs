//! Unknown Games inventory and batch lookup against fake Hasheous answers
//! only; no test contacts Hasheous. File tests read synthetic files in a
//! temporary folder. The one live pilot is `#[ignore]`d and opt-in.
use super::super::library::Library;
use super::super::tests::archive;
use super::*;
use crate::selected_evidence_page::run_hasheous_check;
use archivefs_core::dat::library_identity_summary::LibraryItemHashes;
use archivefs_core::identity_source::hasheous::client::{
    HasheousConfig, HasheousHttpResponse, HasheousRequestError, HasheousTransport,
};
use archivefs_core::safe_read::TrustedRoots;
use std::path::{Path, PathBuf};

fn sha1_hex(bytes: &[u8]) -> String {
    use sha1::Digest;
    sha1::Sha1::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn found(title: &str, platform: &str) -> String {
    format!(
        r#"{{"platform": {{"name": "{platform}"}},
            "signatures": {{"NoIntros": [{{"game": {{"name": "{title}"}}}}]}}}}"#
    )
}

/// One canned HTTP answer for one request.
struct Canned(Result<HasheousHttpResponse, HasheousRequestError>);

impl HasheousTransport for Canned {
    fn post_json(&self, _: &str, _: &[u8]) -> Result<HasheousHttpResponse, HasheousRequestError> {
        self.0.clone()
    }
}

/// A fake Hasheous: answers by SHA-1 (404 for anything unlisted) through the
/// real request and answer conversion, and records every SHA-1 it was sent.
#[derive(Clone, Default)]
struct Fake {
    answers: Arc<Mutex<HashMap<String, Result<HasheousHttpResponse, HasheousRequestError>>>>,
    sent: Arc<Mutex<Vec<String>>>,
}

impl Fake {
    fn answer(&self, sha1: &str, body: &str) {
        self.answers.lock().unwrap().insert(
            sha1.to_string(),
            Ok(HasheousHttpResponse {
                status: 200,
                body: body.as_bytes().to_vec(),
                retry_after_secs: None,
            }),
        );
    }
    fn fail(&self, sha1: &str, error: HasheousRequestError) {
        self.answers
            .lock()
            .unwrap()
            .insert(sha1.to_string(), Err(error));
    }
    fn sent(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }
    fn lookup(&self) -> Lookup {
        let fake = self.clone();
        Arc::new(move |sha1| {
            fake.sent.lock().unwrap().push(sha1.to_string());
            let answer = fake
                .answers
                .lock()
                .unwrap()
                .get(sha1.as_str())
                .cloned()
                .unwrap_or(Ok(HasheousHttpResponse {
                    status: 404,
                    body: Vec::new(),
                    retry_after_secs: None,
                }));
            let config = HasheousConfig {
                enabled: true,
                ..HasheousConfig::default()
            };
            run_hasheous_check(&config, &Canned(answer), sha1)
        })
    }
}

fn deps(fake: &Fake, root: Option<&Path>) -> Deps {
    let root = root.map(Path::to_path_buf);
    Deps {
        lookup: fake.lookup(),
        roots: Arc::new(move || match &root {
            Some(root) => TrustedRoots::from_paths([root.clone()]),
            None => TrustedRoots::none(),
        }),
        cache: Cache::default(),
        interval: Duration::ZERO,
    }
}

fn game(id: i64, title: &str, platform: Option<&str>) -> Game {
    Library::new(vec![archive(id, title, platform)])
        .games
        .remove(0)
}

/// An unidentified game with a saved whole-file SHA-1.
fn saved(id: i64, platform: Option<&str>, sha1: &str) -> Game {
    let mut game = game(id, &format!("Mystery {id}"), platform);
    game.saved_hashes = Some(LibraryItemHashes {
        sha1: Some(sha1.to_string()),
        ..LibraryItemHashes::default()
    });
    game
}

/// A game whose Library row describes `path` exactly as it is now.
fn on_disk(id: i64, platform: Option<&str>, path: &Path) -> Game {
    let mut row = archive(id, &format!("Disk {id}"), platform);
    let seen = FileFingerprint::observe(path).unwrap();
    row.absolute_path = path.to_path_buf();
    row.relative_path = path.file_name().unwrap().into();
    row.size_bytes = Some(seen.size_bytes);
    row.modified_time_unix_seconds = seen.modified_unix_seconds;
    Library::new(vec![row]).games.remove(0)
}

/// Every row either scope would look up, uncapped.
fn both_scopes_all(rows: &[Row]) -> Vec<Row> {
    let mut out = batch(rows, Scope::Unidentified, usize::MAX);
    out.extend(batch(rows, Scope::Unverified, usize::MAX));
    out
}

/// Every row either scope would look up, unidentified first.
fn both_scopes(rows: &[Row]) -> Vec<Row> {
    let mut out = batch(rows, Scope::Unidentified, BATCH_CAP);
    out.extend(batch(rows, Scope::Unverified, BATCH_CAP));
    out
}

fn run(rows: &[Row], deps: &Deps) -> (Vec<ItemResult>, Totals) {
    let mut out = Vec::new();
    let cancel = AtomicBool::new(false);
    let totals = run_batch(rows, deps, &cancel, &mut |item| out.push(item));
    (out, totals)
}

/// A 16 KiB PRG + 8 KiB CHR iNES ROM, optionally with a trainer.
fn nes_rom(trainer: bool) -> (Vec<u8>, Vec<u8>) {
    let mut header = vec![0_u8; 16];
    header[..4].copy_from_slice(b"NES\x1a");
    header[4] = 1;
    header[5] = 1;
    if trainer {
        header[6] = 0b100;
    }
    let payload: Vec<u8> = (0..24 * 1024).map(|i| (i % 253) as u8).collect();
    let mut file = header;
    if trainer {
        file.extend(std::iter::repeat_n(0xEE, 512));
    }
    file.extend_from_slice(&payload);
    (file, payload)
}

const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const SHA_C: &str = "cccccccccccccccccccccccccccccccccccccccc";

#[test]
fn inventory_separates_unidentified_unverified_metadata_and_unreadable() {
    let unknown_system = saved(1, None, SHA_A);
    let unknown_title = saved(2, Some("GB"), SHA_B);
    let mut identified = game(3, "Known", Some("GB"));
    identified.identified = true;
    let unreadable = {
        let mut row = archive(4, "Disc", None);
        row.absolute_path = "/fixture/Disc.chd".into();
        Library::new(vec![row]).games.remove(0)
    };
    let zip_no_system = {
        let mut row = archive(5, "Zipped", None);
        row.absolute_path = "/fixture/Zipped.zip".into();
        Library::new(vec![row]).games.remove(0)
    };
    let zip_disc_system = {
        let mut row = archive(7, "Zipped disc", Some("PS2"));
        row.absolute_path = "/fixture/Zipped disc.zip".into();
        Library::new(vec![row]).games.remove(0)
    };
    let zip_cartridge = {
        let mut row = archive(8, "Zipped cart", Some("GB"));
        row.absolute_path = "/fixture/Zipped cart.zip".into();
        Library::new(vec![row]).games.remove(0)
    };
    let mut dat_exact = game(6, "Exact", Some("GB"));
    dat_exact.dat_exact = Some(None);
    let mut catalogue_no_match = saved(9, Some("GB"), SHA_C);
    catalogue_no_match.dat_state = Some(archivefs_core::LibraryDatState::NoMatch);
    let mut probable = saved(10, Some("GB"), SHA_C);
    probable.dat_state = Some(archivefs_core::LibraryDatState::Probable);
    let rows = inventory(&[
        unknown_system,
        unknown_title,
        identified,
        unreadable,
        zip_no_system,
        dat_exact,
        zip_disc_system,
        zip_cartridge,
        catalogue_no_match,
        probable,
    ]);
    let kinds: Vec<(i64, Kind)> = rows.iter().map(|r| (r.archive_id, r.kind)).collect();
    assert_eq!(
        kinds,
        vec![
            (1, Kind::Unidentified),
            (2, Kind::UnverifiedIdentity),
            (3, Kind::MissingMetadata),
            (4, Kind::Unreadable),
            (5, Kind::Unreadable),
            (6, Kind::MissingMetadata),
            (7, Kind::Unreadable),
            (8, Kind::UnverifiedIdentity),
            (9, Kind::Unidentified),
            (10, Kind::UnverifiedIdentity),
        ]
    );
    assert!(rows[6].skip.unwrap().contains("cartridge systems"));
    assert_eq!(rows[7].skip, None);
    assert_eq!(rows[2].skip, Some(METADATA_ONLY));
    assert_eq!(rows[4].skip, Some(ZIP_UNKNOWN_SYSTEM));
    assert!(rows[3].skip.is_some());
    // Unidentified games are their own batch; the wider unverified library
    // is a separate, optional one. Verified games are never looked up.
    let ids = |scope| {
        let mut ids: Vec<i64> = batch(&rows, scope, BATCH_CAP)
            .iter()
            .map(|r| r.archive_id)
            .collect();
        ids.sort();
        ids
    };
    assert_eq!(ids(Scope::Unidentified), vec![1, 9]);
    assert_eq!(ids(Scope::Unverified), vec![2, 8, 10]);
    assert_eq!(counts(&rows).get(&Kind::Unreadable), Some(&3));
}

#[test]
fn a_batch_is_capped_and_takes_each_system_in_turn() {
    let mut games = Vec::new();
    for id in 0..150 {
        let platform = if id < 140 { "GB" } else { "NES" };
        games.push(saved(id, Some(platform), SHA_A));
    }
    let rows = inventory(&games);
    let picked = batch(&rows, Scope::Unverified, BATCH_CAP);
    assert_eq!(picked.len(), BATCH_CAP);
    let nes = picked
        .iter()
        .filter(|row| row.platform == "Nintendo Entertainment System" || row.platform == "NES")
        .count();
    assert_eq!(nes, 10, "every game of the smaller system is included");
}

#[test]
fn results_are_matched_unmatched_ambiguous_or_failed_with_attribution() {
    let fake = Fake::default();
    fake.answer(SHA_A, &found("Fixture Quest (Europe)", "Nintendo Game Boy"));
    fake.answer(
        SHA_C,
        r#"{"signatures": {"NoIntros": [{"game": {"name": "One (World)"}}],
                           "TOSEC": [{"game": {"name": "Another (1990)"}}]}}"#,
    );
    let games = [
        saved(1, Some("GB"), SHA_A),
        saved(2, Some("GB"), SHA_B),
        saved(3, Some("GB"), SHA_C),
    ];
    let rows = both_scopes(&inventory(&games));
    let (results, totals) = run(&rows, &deps(&fake, None));
    let by_id = |id| results.iter().find(|r| r.archive_id == id).unwrap();
    assert_eq!(by_id(1).outcome, Outcome::Matched);
    let proposal = by_id(1).proposal.clone().unwrap();
    assert_eq!(proposal.title, "Fixture Quest (Europe)");
    assert_eq!(proposal.platform.as_deref(), Some("Nintendo Game Boy"));
    assert_eq!(proposal.sources, vec!["No-Intro".to_string()]);
    assert_eq!(proposal.matched_by, vec![HashBasis::Saved]);
    assert!(attribution(&by_id(1).candidates[0]).contains("reported by Hasheous from No-Intro"));
    assert_eq!(by_id(2).outcome, Outcome::Unmatched);
    assert_eq!(by_id(3).outcome, Outcome::Ambiguous);
    assert!(by_id(3).proposal.is_none());
    assert_eq!(totals.requests, 3);
    assert_eq!(totals.stopped, None);
}

#[test]
fn only_a_settled_match_becomes_a_labelled_hasheous_suggestion() {
    use archivefs_core::dat::current_dat_identity::{CandidateNameStatus, CandidateSource};
    let fake = Fake::default();
    fake.answer(SHA_A, &found("Fixture Quest (Europe)", "Nintendo Game Boy"));
    fake.answer(
        SHA_C,
        r#"{"signatures": {"NoIntros": [{"game": {"name": "One (World)"}}],
                           "TOSEC": [{"game": {"name": "Another (1990)"}}]}}"#,
    );
    let games = [
        saved(1, Some("GB"), SHA_A),
        saved(2, Some("GB"), SHA_B),
        saved(3, Some("GB"), SHA_C),
    ];
    let rows = both_scopes(&inventory(&games));
    let (results, _) = run(&rows, &deps(&fake, None));
    let suggestion = hasheous_suggestion_for(&results, 1).expect("matched game");
    assert_eq!(suggestion.name, "Fixture Quest (Europe)");
    assert!(suggestion.source_label.starts_with("Hasheous suggestion"));
    assert!(suggestion.source_label.contains("saved whole-file SHA-1"));
    assert!(
        suggestion
            .source_label
            .contains("title relayed from No-Intro")
    );
    assert!(suggestion.source_label.contains("not verified"));
    assert_eq!(suggestion.source, CandidateSource::Hasheous);
    assert_eq!(suggestion.status, CandidateNameStatus::SuggestionOnly);
    assert!(hasheous_suggestion_for(&results, 2).is_none(), "unmatched");
    assert!(hasheous_suggestion_for(&results, 3).is_none(), "ambiguous");
    assert!(hasheous_suggestion_for(&results, 99).is_none(), "not asked");
}

/// The real pilot case: a game the Library records as Amiga, which No-Intro
/// and TOSEC (via Hasheous) agree is a ZX Spectrum game.
#[test]
fn agreeing_sources_on_another_system_are_a_system_disagreement_not_a_match() {
    let fake = Fake::default();
    fake.answer(
        SHA_A,
        r#"{"platform": {"name": "Sinclair ZX Spectrum"},
            "signatures": {"NoIntros": [{"game": {"name": "Terminator 2 - Judgment Day"}}],
                           "TOSEC": [{"game": {"name": "Terminator 2 - Judgment Day"}}]}}"#,
    );
    let mut amiga = saved(1, Some("Amiga"), SHA_A);
    amiga.title = "Terminator 2 - Judgment Day (Europe)".into();
    let rows = both_scopes(&inventory(&[amiga]));
    let (results, _) = run(&rows, &deps(&fake, None));
    let result = &results[0];
    assert_eq!(result.outcome, Outcome::SystemDisagrees);
    assert_eq!(
        result.system,
        Some(SystemCheck::Disagrees {
            library: "Amiga",
            hasheous: "ZX Spectrum",
        })
    );
    // Kept for review, with the sources' internal agreement visible.
    let proposal = result.proposal.as_ref().unwrap();
    assert_eq!(
        proposal.sources,
        vec!["No-Intro".to_string(), "TOSEC".to_string()]
    );
    assert!(
        result
            .system
            .as_ref()
            .unwrap()
            .label()
            .contains("Review only")
    );
    let systems = tally(&results);
    let amiga = systems.values().next().unwrap();
    assert_eq!((amiga.system_disagrees, amiga.matched), (1, 0));
}

#[test]
fn systems_are_compared_as_canonical_identities() {
    // A display name and the Library's own id are the same system.
    assert!(matches!(
        check_system("GB", Some("Nintendo Game Boy")),
        SystemCheck::Agrees { .. }
    ));
    assert!(matches!(
        check_system(UNKNOWN_PLATFORM, Some("Nintendo Game Boy")),
        SystemCheck::CannotCompare(NO_LIBRARY_SYSTEM)
    ));
    assert_eq!(
        check_system("GB", None),
        SystemCheck::CannotCompare(NO_HASHEOUS_SYSTEM)
    );
    assert_eq!(
        check_system("GB", Some("Fixture Console 9000")),
        SystemCheck::CannotCompare(HASHEOUS_SYSTEM_UNRECOGNISED)
    );
}

#[test]
fn a_match_with_no_comparable_system_is_kept_apart_from_an_agreeing_one() {
    let fake = Fake::default();
    fake.answer(SHA_A, &found("Fixture Quest (Europe)", "Nintendo Game Boy"));
    fake.answer(SHA_B, &found("Mystery Disk (World)", "Nintendo Game Boy"));
    let games = [saved(1, Some("GB"), SHA_A), saved(2, None, SHA_B)];
    let (results, _) = run(&both_scopes(&inventory(&games)), &deps(&fake, None));
    let by_id = |id| results.iter().find(|r| r.archive_id == id).unwrap();
    assert!(matches!(by_id(1).system, Some(SystemCheck::Agrees { .. })));
    assert_eq!(
        by_id(2).system,
        Some(SystemCheck::CannotCompare(NO_LIBRARY_SYSTEM))
    );
    assert_eq!(by_id(2).outcome, Outcome::Matched);
}

#[test]
fn naming_styles_of_one_title_are_not_ambiguous() {
    let fake = Fake::default();
    fake.answer(
        SHA_A,
        r#"{"signatures": {"NoIntros": [{"game": {"name": "Fixture Quest (Europe)"}}],
                           "TOSEC": [{"game": {"name": "Fixture Quest (1991)(Fixture Soft)"}}]}}"#,
    );
    let rows = both_scopes(&inventory(&[saved(1, Some("GB"), SHA_A)]));
    let (results, _) = run(&rows, &deps(&fake, None));
    assert_eq!(results[0].outcome, Outcome::Matched);
    assert_eq!(
        results[0].proposal.as_ref().unwrap().sources,
        vec!["No-Intro".to_string(), "TOSEC".to_string()]
    );
}

#[test]
fn a_repeated_sha1_is_answered_from_memory_within_and_across_batches() {
    let fake = Fake::default();
    fake.answer(SHA_A, &found("Twin (World)", "Nintendo Game Boy"));
    let games = [saved(1, Some("GB"), SHA_A), saved(2, Some("GB"), SHA_A)];
    let rows = both_scopes(&inventory(&games));
    let deps = deps(&fake, None);
    let (results, totals) = run(&rows, &deps);
    assert_eq!(totals.requests, 1);
    assert_eq!(totals.cache_hits, 1);
    assert!(results[1].answers[0].cached);
    let (_, again) = run(&rows, &deps);
    assert_eq!(again.requests, 0);
    assert_eq!(fake.sent(), vec![SHA_A.to_string()]);
}

#[test]
fn a_rate_limit_stops_the_batch_and_nothing_more_is_sent() {
    let fake = Fake::default();
    fake.fail(
        SHA_A,
        HasheousRequestError::RateLimited {
            status: 429,
            retry_after_secs: Some(60),
        },
    );
    let games = [
        saved(1, Some("GB"), SHA_A),
        saved(2, Some("GB"), SHA_B),
        saved(3, Some("GB"), SHA_C),
    ];
    let rows = both_scopes(&inventory(&games));
    let deps = deps(&fake, None);
    let (results, totals) = run(&rows, &deps);
    assert_eq!(fake.sent(), vec![SHA_A.to_string()]);
    assert!(matches!(results[0].outcome, Outcome::Failed(_)));
    assert!(matches!(&results[1].outcome, Outcome::Skipped(why) if why.starts_with("Not sent")));
    assert!(matches!(results[2].outcome, Outcome::Skipped(_)));
    assert!(totals.stopped.is_some());
    // Hasheous's Retry-After is kept and said in words, and the request that
    // was refused was authenticated or anonymous exactly as configured: it
    // never falls back to anonymous.
    assert_eq!(totals.retry_after_secs, Some(60));
    assert!(
        totals
            .stopped
            .as_deref()
            .is_some_and(|why| why.contains("60 seconds")),
        "{:?}",
        totals.stopped
    );
    // A failure is never cached: the next batch asks again.
    assert!(deps.cache.lock().unwrap().is_empty());
}

#[test]
fn cancelling_sends_nothing_further() {
    let fake = Fake::default();
    let rows = both_scopes(&inventory(&[saved(1, Some("GB"), SHA_A)]));
    let cancel = AtomicBool::new(true);
    let mut out = Vec::new();
    run_batch(&rows, &deps(&fake, None), &cancel, &mut |item| {
        out.push(item)
    });
    assert!(fake.sent().is_empty());
    assert_eq!(out[0].outcome, Outcome::Skipped(CANCELLED.to_string()));
}

#[test]
fn requests_are_paced() {
    let fake = Fake::default();
    let games = [saved(1, Some("GB"), SHA_A), saved(2, Some("GB"), SHA_B)];
    let rows = both_scopes(&inventory(&games));
    let mut deps = deps(&fake, None);
    deps.interval = Duration::from_millis(120);
    let started = Instant::now();
    run(&rows, &deps);
    assert!(started.elapsed() >= Duration::from_millis(120));
}

#[test]
fn an_nes_rom_is_looked_up_whole_first_then_by_its_rom_data() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, payload) = nes_rom(true);
    let path = dir.path().join("mystery.nes");
    std::fs::write(&path, &bytes).unwrap();
    let fake = Fake::default();
    fake.answer(
        &sha1_hex(&payload),
        &found("Fixture Kart (USA)", "Nintendo Entertainment System"),
    );
    let rows = both_scopes(&inventory(&[on_disk(1, None, &path)]));
    assert_eq!(rows[0].kind, Kind::Unidentified);
    let (results, totals) = run(&rows, &deps(&fake, Some(dir.path())));
    assert_eq!(fake.sent(), vec![sha1_hex(&bytes), sha1_hex(&payload)]);
    assert_eq!(totals.requests, 2);
    let result = &results[0];
    assert_eq!(result.outcome, Outcome::Matched);
    assert!(result.recovered_by_payload);
    assert_eq!(result.answers[0].basis, HashBasis::WholeFile);
    assert_eq!(
        result.answers[1].basis,
        HashBasis::NesPayload {
            revision: NesHeaderRevision::INes,
            trainer: true
        }
    );
    assert!(
        result.proposal.as_ref().unwrap().matched_by[0]
            .label()
            .contains("without its iNES header and trainer")
    );
    // No path or file name ever reaches Hasheous.
    assert!(fake.sent().iter().all(|sent| !sent.contains("mystery")));
    let systems = tally(&results);
    let tally = systems.values().next().unwrap();
    assert_eq!((tally.recovered_by_payload, tally.payload_lookups), (1, 1));
}

#[test]
fn disagreeing_whole_file_and_rom_data_answers_are_ambiguous() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, payload) = nes_rom(false);
    let path = dir.path().join("pair.nes");
    std::fs::write(&path, &bytes).unwrap();
    let fake = Fake::default();
    fake.answer(
        &sha1_hex(&bytes),
        &found("Hack Title (Hack)", "Nintendo Entertainment System"),
    );
    fake.answer(
        &sha1_hex(&payload),
        &found("Original (Japan)", "Nintendo Entertainment System"),
    );
    let rows = both_scopes(&inventory(&[on_disk(1, Some("NES"), &path)]));
    let (results, _) = run(&rows, &deps(&fake, Some(dir.path())));
    assert_eq!(results[0].outcome, Outcome::Ambiguous);
    assert_eq!(results[0].candidates.len(), 2);
    assert!(!results[0].recovered_by_payload);
}

#[test]
fn an_nes_file_whose_header_does_not_validate_gets_no_second_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let (mut bytes, _) = nes_rom(false);
    bytes.push(0); // one byte more than the header declares
    let path = dir.path().join("odd.nes");
    std::fs::write(&path, &bytes).unwrap();
    let fake = Fake::default();
    let rows = both_scopes(&inventory(&[on_disk(1, None, &path)]));
    let (results, totals) = run(&rows, &deps(&fake, Some(dir.path())));
    assert_eq!(totals.requests, 1);
    assert_eq!(results[0].outcome, Outcome::Unmatched);
    assert!(results[0].nes_note.as_deref().unwrap().contains("declares"));
}

#[test]
fn only_a_loose_nes_file_is_offered_the_rom_data_lookup() {
    let dir = tempfile::tempdir().unwrap();
    let (bytes, _) = nes_rom(false);
    let mut games = Vec::new();
    for (id, name) in [(1, "cart.nes"), (2, "disk.fds"), (3, "cart.zip")] {
        let path = dir.path().join(name);
        std::fs::write(&path, &bytes).unwrap();
        games.push(on_disk(id, Some("NES"), &path));
    }
    let offered: Vec<(i64, bool)> = inventory(&games)
        .iter()
        .map(|row| (row.archive_id, row.nes_file.is_some()))
        .collect();
    assert_eq!(offered, vec![(1, true), (2, false), (3, false)]);
}

#[test]
fn a_file_that_changed_since_the_scan_is_not_read_or_sent() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("changed.gb");
    std::fs::write(&path, b"first").unwrap();
    let game = on_disk(1, Some("GB"), &path);
    std::fs::write(&path, b"second, longer").unwrap();
    let fake = Fake::default();
    let rows = both_scopes(&inventory(&[game]));
    let (results, _) = run(&rows, &deps(&fake, Some(dir.path())));
    assert!(fake.sent().is_empty());
    assert!(matches!(results[0].outcome, Outcome::Failed(_)));
}

#[test]
fn unmatched_share_counts_only_definite_answers() {
    let fake = Fake::default();
    fake.answer(SHA_A, &found("Seen (World)", "Nintendo Game Boy"));
    let games = [saved(1, Some("GB"), SHA_A), saved(2, Some("GB"), SHA_B)];
    let rows = both_scopes(&inventory(&games));
    let (results, _) = run(&rows, &deps(&fake, None));
    let systems = tally(&results);
    assert_eq!(
        systems.values().next().unwrap().unmatched_percent(),
        Some(50)
    );
}

/// The live pilot: reads a Library database copy, looks up one capped batch
/// on the real Hasheous and writes a plain report. Opt-in only:
/// `EMUWIZ_UNKNOWN_PILOT_DB=<copy> EMUWIZ_UNKNOWN_PILOT_OUT=<file> cargo test
/// ... unknown_identify::tests::live_pilot -- --ignored`.
#[test]
#[ignore = "contacts hasheous.org; run by hand against a database copy"]
fn live_pilot() {
    use std::fmt::Write as _;
    let db = PathBuf::from(std::env::var("EMUWIZ_UNKNOWN_PILOT_DB").expect("database copy"));
    let out = PathBuf::from(std::env::var("EMUWIZ_UNKNOWN_PILOT_OUT").expect("report path"));
    let library = super::super::backend::load_library(&db).expect("library loads");
    let mut rows = inventory(&library.games);
    // Optional: one system only, to sample it properly.
    if let Ok(platform) = std::env::var("EMUWIZ_UNKNOWN_PILOT_PLATFORM") {
        rows.retain(|row| row.platform == platform);
    }
    if std::env::var("EMUWIZ_UNKNOWN_PILOT_LOOSE_NES").is_ok() {
        rows.retain(|row| row.nes_file.is_some());
    }
    let scope = match std::env::var("EMUWIZ_UNKNOWN_PILOT_SCOPE").as_deref() {
        Ok("unverified") => Scope::Unverified,
        _ => Scope::Unidentified,
    };
    let picked = batch(&rows, scope, BATCH_CAP);
    let deps = Deps {
        lookup: hasheous_check::live_lookup(),
        roots: hasheous_check::configured_roots(),
        cache: Cache::default(),
        interval: MIN_REQUEST_INTERVAL,
    };
    let started = Instant::now();
    let (results, totals) = run(&picked, &deps);
    let mut report = String::new();
    let _ = writeln!(report, "library games: {}", library.games.len());
    let _ = writeln!(
        report,
        "loose NES-type files among eligible: {}",
        both_scopes_all(&rows)
            .iter()
            .filter(|row| row.nes_file.is_some())
            .count()
    );
    for (kind, count) in counts(&rows) {
        let _ = writeln!(report, "inventory {}: {count}", kind.label());
    }
    let mut skips: BTreeMap<&str, usize> = BTreeMap::new();
    for row in rows.iter().filter(|r| scope.includes(r.kind)) {
        if let Some(why) = row.skip {
            *skips.entry(why).or_default() += 1;
        }
    }
    for (why, count) in skips {
        let _ = writeln!(report, "not eligible ({count}): {why}");
    }
    let _ = writeln!(
        report,
        "scope: {scope:?}  eligible: {}  batch: {}  requests: {}  cache hits: {}  stopped: {:?}  seconds: {}",
        batch(&rows, scope, usize::MAX).len(),
        picked.len(),
        totals.requests,
        totals.cache_hits,
        totals.stopped,
        started.elapsed().as_secs()
    );
    for (system, t) in tally(&results) {
        let _ = writeln!(
            report,
            "system {system}: looked_up {} matched_system_agrees {} matched_not_compared {} system_disagrees {} unmatched {} ({:?}%) ambiguous {} skipped {} failed {} nes_payload_lookups {} recovered_by_payload {}",
            t.looked_up,
            t.matched,
            t.matched_not_compared,
            t.system_disagrees,
            t.unmatched,
            t.unmatched_percent(),
            t.ambiguous,
            t.skipped,
            t.failed,
            t.payload_lookups,
            t.recovered_by_payload
        );
    }
    for result in &results {
        let _ = writeln!(
            report,
            "item {}\t{}\t{}\t{}\t{}\t{}\t{}\t{}",
            result.archive_id,
            result.platform,
            result.kind.label(),
            result.title,
            match &result.outcome {
                Outcome::Skipped(why) | Outcome::Failed(why) =>
                    format!("{}: {why}", result.outcome.label()),
                other => other.label().to_string(),
            },
            result
                .system
                .as_ref()
                .map(SystemCheck::label)
                .unwrap_or_default(),
            result
                .candidates
                .iter()
                .map(attribution)
                .collect::<Vec<_>>()
                .join(" | "),
            result
                .answers
                .iter()
                .map(|a| format!(
                    "{} {}={}",
                    a.basis.label(),
                    a.sha1,
                    hasheous_check::status_line(&a.outcome)
                ))
                .chain(result.nes_note.clone())
                .collect::<Vec<_>>()
                .join(" | ")
        );
    }
    std::fs::write(&out, report).expect("report written");
}

#[test]
fn a_refused_key_is_explained_and_stops_the_batch_without_going_anonymous() {
    use crate::selected_evidence_page::HasheousCheckOutcome;
    let refused = hasheous_check::status_line(&HasheousCheckOutcome::KeyProblem(
        "Hasheous did not accept your key.".into(),
    ));
    assert!(refused.contains("Your Hasheous key"), "{refused}");
    assert!(refused.contains("did not accept"), "{refused}");
    // Any non-answer outcome is a failure that stops the batch (see
    // `decide` and the request loop): it is never read as "no match".
    for outcome in [
        HasheousCheckOutcome::KeyProblem("x".into()),
        HasheousCheckOutcome::AuthRefused,
    ] {
        assert!(super::failure(&outcome).is_some());
    }
}

#[test]
fn the_default_batch_size_is_one_of_the_choices() {
    assert!(super::BATCH_SIZES.contains(&super::BATCH_CAP));
    assert!(super::BATCH_SIZES.windows(2).all(|pair| pair[0] < pair[1]));
}

#[test]
fn cancel_pressed_while_waiting_between_requests_sends_nothing_more() {
    let fake = Fake::default();
    let games = [saved(1, Some("GB"), SHA_A), saved(2, Some("GB"), SHA_B)];
    let rows = both_scopes(&inventory(&games));
    let mut deps = deps(&fake, None);
    deps.interval = Duration::from_millis(400);
    let cancel = AtomicBool::new(false);
    let mut out = Vec::new();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(120));
            cancel.store(true, Ordering::SeqCst);
        });
        run_batch(&rows, &deps, &cancel, &mut |item| out.push(item));
    });
    assert_eq!(
        fake.sent(),
        vec![SHA_A.to_string()],
        "the request after the pacing wait must not be sent once Cancel was pressed"
    );
    assert!(
        matches!(out[1].outcome, Outcome::Skipped(_)),
        "{:?}",
        out[1].outcome
    );
}

#[test]
fn the_next_batch_moves_on_to_games_not_yet_looked_up() {
    let fake = Fake::default();
    fake.answer(SHA_A, &found("Fixture Quest (Europe)", "Nintendo Game Boy"));
    let games = [saved(1, Some("GB"), SHA_A), saved(2, Some("GB"), SHA_B)];
    let all = inventory(&games);
    let mut state = State::with(deps(&fake, None));
    let first = both_scopes(&all);
    let (results, _) = run(&first[..1], &deps(&fake, None));
    state.run = Some(Run {
        total: 1,
        results,
        totals: None,
        receiver: None,
        cancel: Arc::new(AtomicBool::new(false)),
    });
    state.record_settled();
    let left: Vec<i64> = state.unsettled(&all).iter().map(|r| r.archive_id).collect();
    assert_eq!(left, vec![2], "a settled game is not offered again");
    // A later batch replaces the run; the earlier suggestion stays readable.
    state.run = None;
    assert_eq!(
        state.suggestion_for(1).map(|s| s.name),
        Some("Fixture Quest (Europe)".to_string())
    );
}

#[test]
fn a_failed_game_is_offered_again_by_the_next_batch() {
    let fake = Fake::default();
    fake.fail(
        SHA_A,
        HasheousRequestError::RateLimited {
            status: 429,
            retry_after_secs: None,
        },
    );
    let games = [saved(1, Some("GB"), SHA_A)];
    let all = inventory(&games);
    let mut state = State::with(deps(&fake, None));
    let (results, _) = run(&both_scopes(&all), &deps(&fake, None));
    state.run = Some(Run {
        total: 1,
        results,
        totals: None,
        receiver: None,
        cancel: Arc::new(AtomicBool::new(false)),
    });
    state.record_settled();
    assert_eq!(state.unsettled(&all).len(), 1);
}

#[test]
fn an_in_place_edit_of_a_game_changes_the_library_stamp() {
    let mut games = vec![saved(1, Some("GB"), SHA_A)];
    let before = super::page::library_stamp(&games);
    // What Game Details does when a saved proof is disproved: same allocation.
    games[0].saved_hashes = None;
    games[0].dat_proof_invalidated = true;
    assert_ne!(super::page::library_stamp(&games), before);
}
