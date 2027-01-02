use super::super::super::evidence::{GameEvidence, GameKey, VerifiedName};
use super::super::super::http::UreqEngineTransport;
use super::super::super::http::test_server::{Response, TestServer};
use super::*;
use std::path::Path;

// Not a real key: a plain test word.
const TEST_KEY: &str = "test-key-value";

const BY_ID: &str = r#"{
  "code": 200, "status": "Success",
  "data": {"count": 1, "games": [{
    "id": 1018, "game_title": "Super Mario World", "release_date": "1990-11-21",
    "platform": 6, "players": 2, "overview": "Mario rides a dinosaur.",
    "developers": [6037], "genres": [15, 1], "publishers": [3]
  }]},
  "include": {"boxart": {
    "base_url": {"original": "https://cdn.thegamesdb.net/images/original/"},
    "data": {"1018": [
      {"id": 1, "type": "boxart", "side": "front", "filename": "boxart/front/1018-1.jpg"},
      {"id": 2, "type": "boxart", "side": "back", "filename": "boxart/back/1018-1.jpg"}
    ]}
  }},
  "remaining_monthly_allowance": 2990, "extra_allowance": 0
}"#;

const IMAGES: &str = r#"{
  "code": 200, "status": "Success",
  "data": {"count": 3, "base_url": {"original": "https://cdn.thegamesdb.net/images/original/"},
    "images": {"1018": [
      {"id": 5, "type": "screenshot", "filename": "screenshots/1018-1.jpg"},
      {"id": 6, "type": "clearlogo", "filename": "clearlogo/1018.png"},
      {"id": 7, "type": "fanart", "filename": "../../evil.jpg"}
    ]}},
  "remaining_monthly_allowance": 2989
}"#;

const SEARCH: &str = r#"{
  "code": 200, "status": "Success",
  "data": {"count": 2, "games": [
    {"id": 2000, "game_title": "Super Mario World 2: Yoshi's Island", "platform": 6},
    {"id": 1018, "game_title": "Super Mario World", "platform": 6, "genres": [15]}
  ]},
  "include": {"boxart": {
    "base_url": {"original": "https://evil.example.org/images/"},
    "data": {"1018": [{"type": "boxart", "side": "front", "filename": "boxart/front/1018-1.jpg"}]}
  }},
  "remaining_monthly_allowance": 10
}"#;

fn server() -> TestServer {
    TestServer::start(|request| {
        let path = request.path.as_str();
        if path.starts_with("/v1/Games/ByGameID") {
            Response::ok(BY_ID)
        } else if path.starts_with("/v1/Games/Images") {
            Response::ok(IMAGES)
        } else if path.starts_with("/v1/Games/ByGameName") {
            Response::ok(SEARCH)
        } else if path.starts_with("/v1/Genres") {
            Response::ok(
                r#"{"data":{"count":2,"genres":{"1":{"id":1,"name":"Action"},"15":{"id":15,"name":"Platform"}}}}"#,
            )
        } else if path.starts_with("/v1/Developers") {
            Response::ok(
                r#"{"data":{"count":1,"developers":{"6037":{"id":6037,"name":"Nintendo EAD"}}}}"#,
            )
        } else if path.starts_with("/v1/Publishers") {
            Response::ok(r#"{"data":{"count":1,"publishers":{"3":{"id":3,"name":"Nintendo"}}}}"#)
        } else {
            Response::status(404)
        }
    })
}

fn evidence() -> GameEvidence {
    let mut evidence = GameEvidence::new(GameKey::from_path(Path::new("/games/smw.sfc")));
    evidence.platform = Some("SNES".to_string());
    evidence.verified = Some(VerifiedName {
        name: "Super Mario World (USA)".to_string(),
        source: "No-Intro".to_string(),
    });
    evidence
}

fn ask(
    provider: &TheGamesDb<'_>,
    evidence: &GameEvidence,
    ids: &BTreeMap<Provider, String>,
) -> ScrapeOutcome {
    provider.lookup(
        &ScrapeQuery {
            evidence,
            provider_ids: ids,
            want_fields: FIELDS,
            want_assets: ASSETS,
        },
        1_000,
    )
}

#[test]
fn a_game_id_from_a_hash_lookup_returns_named_fields_and_approved_artwork() {
    let server = server();
    let root = tempfile::tempdir().unwrap();
    let transport = UreqEngineTransport::new();
    let provider = TheGamesDb::new(&transport, ProviderKey::parse(TEST_KEY), root.path())
        .with_base(&server.origin);
    let ids = BTreeMap::from([(Provider::TheGamesDb, "1018".to_string())]);
    let ScrapeOutcome::Found(candidates) = ask(&provider, &evidence(), &ids) else {
        panic!("expected the game");
    };
    let game = &candidates[0];
    assert_eq!(game.basis, Some(MatchBasis::ProviderIdFromHash));
    assert_eq!(game.provider_game_id.as_deref(), Some("1018"));
    assert_eq!(game.platform.as_deref(), Some("SNES"));
    assert_eq!(
        game.fields[&MetadataField::Description],
        "Mario rides a dinosaur."
    );
    assert_eq!(game.fields[&MetadataField::ReleaseDate], "1990-11-21");
    assert_eq!(game.fields[&MetadataField::Players], "2");
    assert_eq!(game.fields[&MetadataField::Genre], "Platform, Action");
    assert_eq!(game.fields[&MetadataField::Developer], "Nintendo EAD");
    assert_eq!(game.fields[&MetadataField::Publisher], "Nintendo");
    let kinds: Vec<AssetKind> = game.assets.iter().map(|asset| asset.kind).collect();
    assert_eq!(
        kinds,
        vec![
            AssetKind::CoverFront,
            AssetKind::CoverBack,
            AssetKind::Screenshot,
            AssetKind::Logo
        ],
        "the traversal file name is dropped"
    );
    assert_eq!(
        game.assets[0].url,
        "https://cdn.thegamesdb.net/images/original/boxart/front/1018-1.jpg"
    );
    // The key went in the query of every request and nowhere else.
    let paths = server.paths();
    assert!(
        paths
            .iter()
            .all(|path| path.contains("apikey=test-key-value"))
    );
    assert!(paths[0].starts_with("/v1/Games/ByGameID?"));
    assert!(paths[0].contains("id=1018"));

    // The name lists are kept: a second game costs no list requests.
    let before = server.paths().len();
    ask(&provider, &evidence(), &ids);
    let after = server.paths();
    assert_eq!(after.len() - before, 2, "{after:?}");
    let saved = std::fs::read_to_string(root.path().join(NAMES_FILE_NAME)).unwrap();
    assert!(saved.contains("Nintendo EAD"));
    assert!(!saved.contains(TEST_KEY));
}

#[test]
fn a_title_search_is_restricted_to_the_platform_and_foreign_image_hosts_are_dropped() {
    let server = server();
    let root = tempfile::tempdir().unwrap();
    let transport = UreqEngineTransport::new();
    let provider = TheGamesDb::new(&transport, ProviderKey::parse(TEST_KEY), root.path())
        .with_base(&server.origin);
    let ScrapeOutcome::Found(candidates) = ask(&provider, &evidence(), &BTreeMap::new()) else {
        panic!("expected candidates");
    };
    assert_eq!(candidates.len(), 2);
    assert!(
        candidates
            .iter()
            .all(|c| c.basis == Some(MatchBasis::TitlePlatform))
    );
    let search = &server.paths()[0];
    assert!(search.starts_with("/v1/Games/ByGameName?"), "{search}");
    assert!(search.contains("name=Super+Mario+World&"), "{search}");
    assert!(search.contains("filter%5Bplatform%5D=6"), "{search}");
    // Box art on a host that is not TheGamesDB's is never offered; the extra
    // image request went to the exact-title game only.
    let exact = &candidates[1];
    assert_eq!(exact.title.as_deref(), Some("Super Mario World"));
    assert!(
        exact
            .assets
            .iter()
            .all(|asset| asset.url.starts_with("https://cdn.thegamesdb.net/"))
    );
    assert!(
        exact
            .assets
            .iter()
            .any(|asset| asset.kind == AssetKind::Screenshot)
    );
    assert!(candidates[0].assets.is_empty());

    // With the engine's rule, only the exact verified title is accepted.
    use super::super::super::evidence::{CandidateIdentity, MatchDecision, decide};
    let decisions: Vec<MatchDecision> = candidates
        .iter()
        .map(|candidate| {
            decide(
                &evidence(),
                &CandidateIdentity {
                    title: candidate.title.as_deref(),
                    platform: candidate.platform.as_deref(),
                    basis: candidate.basis.unwrap(),
                },
            )
        })
        .collect();
    assert!(matches!(decisions[0], MatchDecision::Suggestion { .. }));
    assert_eq!(decisions[1], MatchDecision::Accepted);
}

#[test]
fn without_a_key_no_request_is_made() {
    let server = server();
    let root = tempfile::tempdir().unwrap();
    let transport = UreqEngineTransport::new();
    let provider = TheGamesDb::new(
        &transport,
        ProviderKey::load("TheGamesDB", None),
        root.path(),
    )
    .with_base(&server.origin);
    assert!(matches!(
        ask(&provider, &evidence(), &BTreeMap::new()),
        ScrapeOutcome::NotConfigured { .. }
    ));
    assert!(server.paths().is_empty());
}

#[test]
fn automatic_work_leaves_the_last_and_the_bought_requests_to_the_person() {
    // Its answers say 10 requests are left this month.
    let server = server();
    let root = tempfile::tempdir().unwrap();
    let transport = UreqEngineTransport::new();
    let provider = |automatic| {
        TheGamesDb::new(&transport, ProviderKey::parse(TEST_KEY), root.path())
            .with_base(&server.origin)
            .automatic(automatic)
    };
    let asked = || server.requests.lock().unwrap().len();
    let nothing = BTreeMap::new();
    ask(&provider(true), &evidence(), &nothing);
    let first = asked();
    assert!(first > 0);
    // Also after a restart: a new one reads the same note.
    assert!(matches!(
        ask(&provider(true), &evidence(), &nothing),
        ScrapeOutcome::NotApplicable { .. }
    ));
    assert_eq!(asked(), first);
    assert!(matches!(
        ask(&provider(false), &evidence(), &nothing),
        ScrapeOutcome::Found(_)
    ));
    assert!(asked() > first);
    let until = || -> u64 {
        std::fs::read_to_string(root.path().join(USED_UP_FILE_NAME))
            .unwrap()
            .parse()
            .unwrap()
    };
    assert!(until() <= now_unix() + ALLOWANCE_PAUSE_SECONDS);
    // A day later it looks once more whether a new month has begun.
    std::fs::write(root.path().join(USED_UP_FILE_NAME), "1").unwrap();
    let before = asked();
    ask(&provider(true), &evidence(), &nothing);
    assert!(asked() > before);
    // None left: that look itself would take a bought one, so it waits for
    // the new month.
    let none = TestServer::start(|_| {
        Response::ok(
            r#"{"data":{"games":[]},"remaining_monthly_allowance":0,"extra_allowance":50}"#,
        )
    });
    std::fs::write(root.path().join(USED_UP_FILE_NAME), "1").unwrap();
    let emptied = TheGamesDb::new(&transport, ProviderKey::parse(TEST_KEY), root.path())
        .with_base(&none.origin)
        .automatic(true);
    ask(&emptied, &evidence(), &nothing);
    assert!(until() > now_unix() + 30 * ALLOWANCE_PAUSE_SECONDS);
    // The person took the last one: automatic work knows it beforehand.
    std::fs::remove_file(root.path().join(USED_UP_FILE_NAME)).unwrap();
    ask(&emptied.automatic(false), &evidence(), &nothing);
    let before = asked();
    ask(&provider(true), &evidence(), &nothing);
    assert_eq!(asked(), before);
}

#[test]
fn when_the_month_starts_anew_is_read_however_it_is_written() {
    for (timer, seconds) in [("7200", 7200), ("\"7200\"", 7200), ("7200.5", 7200)] {
        let server = TestServer::start(move |_| {
            Response::ok(format!(
                r#"{{"data":{{"games":[]}},"remaining_monthly_allowance":0,
                    "allowance_refresh_timer":{timer}}}"#
            ))
        });
        let root = tempfile::tempdir().unwrap();
        let transport = UreqEngineTransport::new();
        let provider = TheGamesDb::new(&transport, ProviderKey::parse(TEST_KEY), root.path())
            .with_base(&server.origin);
        let now = now_unix();
        assert_eq!(
            ask(&provider, &evidence(), &BTreeMap::new()),
            ScrapeOutcome::NotFound
        );
        let until: u64 = std::fs::read_to_string(root.path().join(USED_UP_FILE_NAME))
            .unwrap()
            .parse()
            .unwrap();
        assert!(
            (now + seconds..now + seconds + 60).contains(&until),
            "{timer}"
        );
    }
}

#[test]
fn refusals_and_errors_never_echo_the_key_or_the_address() {
    for (status, expect_limited) in [(403, true), (429, true), (500, false), (401, false)] {
        let server = TestServer::start(move |_| Response::status(status));
        let root = tempfile::tempdir().unwrap();
        let transport = UreqEngineTransport::new();
        let provider = TheGamesDb::new(&transport, ProviderKey::parse(TEST_KEY), root.path())
            .with_base(&server.origin);
        let outcome = ask(&provider, &evidence(), &BTreeMap::new());
        let text = format!("{outcome:?}");
        assert!(!text.contains(TEST_KEY), "{text}");
        assert!(!text.contains("apikey"), "{text}");
        assert!(!text.contains(&server.origin), "{text}");
        assert_eq!(
            matches!(outcome, ScrapeOutcome::RateLimited { .. }),
            expect_limited,
            "{status}: {text}"
        );
        assert!(!matches!(
            outcome,
            ScrapeOutcome::NotFound | ScrapeOutcome::Found(_)
        ));
    }
}

#[test]
fn an_empty_result_is_not_found_and_an_unmapped_platform_is_not_asked() {
    let server = TestServer::start(|_| Response::ok(r#"{"data":{"count":0,"games":[]}}"#));
    let root = tempfile::tempdir().unwrap();
    let transport = UreqEngineTransport::new();
    let provider = TheGamesDb::new(&transport, ProviderKey::parse(TEST_KEY), root.path())
        .with_base(&server.origin);
    assert_eq!(
        ask(&provider, &evidence(), &BTreeMap::new()),
        ScrapeOutcome::NotFound
    );
    let mut other = evidence();
    other.platform = Some("ScummVM".to_string());
    assert!(matches!(
        ask(&provider, &other, &BTreeMap::new()),
        ScrapeOutcome::NotApplicable { .. }
    ));
    assert_eq!(server.paths().len(), 1);
}

#[test]
fn every_mapped_platform_is_a_canonical_platform_id() {
    for (platform, _) in PLATFORMS {
        assert!(
            crate::platform::platform_by_id(platform).is_some(),
            "{platform} is not a canonical platform id"
        );
    }
    assert_eq!(canonical_platform(34, Some("PC Engine")), Some("PC Engine"));
    assert_eq!(canonical_platform(34, None), Some("TurboGrafx-16"));
    assert_eq!(canonical_platform(36, Some("MegaDrive")), Some("MegaDrive"));
    assert_eq!(canonical_platform(99_999, None), None);
}
