use std::cell::RefCell;
use std::path::Path;

use super::super::assets::{AssetCache, test_png};
use super::super::evidence::VerifiedName;
use super::super::http::UreqEngineTransport;
use super::super::http::test_server::{Response, TestServer};
use super::super::provider::{AssetReference, Capabilities};
use super::super::provider_registry::details_not_asked;
use super::super::store::{Suggestion, resolve_game, suggestions};
use super::*;
use crate::metadata_aggregation::AggregationInput;

type Answer = Box<dyn FnMut(&ScrapeQuery<'_>) -> ScrapeOutcome>;

/// A provider that answers from a script and counts how often it is asked.
struct Fake {
    id: Provider,
    fields: &'static [MetadataField],
    assets: &'static [AssetKind],
    provider_ids: bool,
    answer: RefCell<Answer>,
    calls: RefCell<Vec<String>>,
}

impl Fake {
    fn new(
        id: Provider,
        fields: &'static [MetadataField],
        assets: &'static [AssetKind],
        answer: impl FnMut(&ScrapeQuery<'_>) -> ScrapeOutcome + 'static,
    ) -> Self {
        Self {
            id,
            fields,
            assets,
            provider_ids: false,
            answer: RefCell::new(Box::new(answer)),
            calls: RefCell::new(Vec::new()),
        }
    }

    fn calls(&self) -> usize {
        self.calls.borrow().len()
    }
}

impl ScrapeProvider for Fake {
    fn id(&self) -> Provider {
        self.id
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            fields: self.fields,
            assets: self.assets,
            provider_ids: self.provider_ids,
        }
    }

    fn lookup(&self, query: &ScrapeQuery<'_>, _now: u64) -> ScrapeOutcome {
        self.calls.borrow_mut().push(format!(
            "{}|{:?}|{:?}",
            query.evidence.key.as_str(),
            query.want_fields,
            query.provider_ids
        ));
        (self.answer.borrow_mut())(query)
    }
}

fn candidate(
    basis: MatchBasis,
    title: &str,
    fields: &[(MetadataField, &str)],
) -> ProviderCandidate {
    ProviderCandidate {
        provider_game_id: Some("1".to_string()),
        title: Some(title.to_string()),
        platform: Some("SNES".to_string()),
        basis: Some(basis),
        fields: fields
            .iter()
            .map(|(field, value)| (*field, value.to_string()))
            .collect(),
        ..Default::default()
    }
}

fn game(name: &str) -> GameEvidence {
    let mut evidence = GameEvidence::new(GameKey::from_path(Path::new(name)));
    evidence.platform = Some("SNES".to_string());
    evidence.title_hint = Some("Super Mario World".to_string());
    evidence.sha1 = Some("6b47bb75d16514b6a476aa0c73a683a2a4c18765".to_string());
    evidence
}

fn fields_only(fields: &[MetadataField]) -> ScrapeRequest {
    ScrapeRequest {
        want_fields: fields.to_vec(),
        want_assets: Vec::new(),
    }
}

struct Fixture {
    root: tempfile::TempDir,
    store: MetadataStore,
    assets: AssetCache,
    policy: ProviderPolicy,
}

impl Fixture {
    fn new(order: &[&str]) -> Self {
        let root = tempfile::tempdir().unwrap();
        let mut policy = ProviderPolicy::default();
        policy.set_order_from_slugs(order).unwrap();
        // These tests are about the engine, not the person's agreement; the
        // agreement itself is tested in `provider_registry`.
        for provider in super::super::policy::SCRAPE_PROVIDERS {
            policy.set_consent(provider, true);
        }
        Self {
            store: MetadataStore::new(root.path()),
            assets: AssetCache::new(root.path()),
            policy,
            root,
        }
    }

    fn scraper<'a>(&'a self, providers: Vec<&'a dyn ScrapeProvider>) -> Scraper<'a> {
        Scraper::new(&self.store, &self.assets, &self.policy, providers)
    }

    fn resolved(&self, evidence: &GameEvidence) -> crate::metadata_aggregation::ResolvedMetadata {
        resolve_game(
            &self.store.load(&evidence.key).unwrap(),
            &self.assets,
            AggregationInput::default(),
            &self.policy,
        )
    }
}

const GENRE_DESC: &[MetadataField] = &[MetadataField::Genre, MetadataField::Description];
const GENRE: &[MetadataField] = &[MetadataField::Genre];

#[test]
fn the_next_provider_is_asked_only_for_what_is_still_missing() {
    let fixture = Fixture::new(&["thegamesdb", "romm", "steamgriddb"]);
    let first = Fake::new(Provider::TheGamesDb, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![candidate(
            MatchBasis::Hash,
            "Super Mario World",
            &[(MetadataField::Genre, "Platform")],
        )])
    });
    let second = Fake::new(Provider::Romm, GENRE_DESC, &[], |_| {
        ScrapeOutcome::Found(vec![candidate(
            MatchBasis::LinkedLibraryRecord,
            "Super Mario World",
            &[
                (MetadataField::Genre, "Platformer (RomM)"),
                (MetadataField::Description, "A dinosaur helps."),
            ],
        )])
    });
    let third = Fake::new(Provider::SteamGridDb, GENRE_DESC, &[], |_| {
        panic!("nothing is missing by the time the third provider is reached")
    });
    let scraper = fixture.scraper(vec![&first, &second, &third]);
    let evidence = game("/games/smw.sfc");
    let report = scraper
        .scrape_game(
            &evidence,
            &KnownFacts::default(),
            &fields_only(GENRE_DESC),
            100,
            None,
        )
        .unwrap();
    assert_eq!(report.lookups, 2);
    assert!(report.missing_fields.is_empty());
    // The second provider was asked for the description only.
    assert!(second.calls.borrow()[0].contains("[Description]"));
    let resolved = fixture.resolved(&evidence);
    assert_eq!(resolved.fields[&MetadataField::Genre].value, "Platform");
    assert_eq!(
        resolved.fields[&MetadataField::Description]
            .provenance
            .provider,
        Provider::Romm
    );
    assert_eq!(
        resolved.fields[&MetadataField::Genre]
            .provenance
            .retrieved_at_unix_seconds,
        100
    );
}

#[test]
fn a_second_run_asks_nobody_and_not_found_is_remembered_until_it_expires() {
    let fixture = Fixture::new(&["thegamesdb", "romm"]);
    let knows = Fake::new(Provider::TheGamesDb, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![candidate(
            MatchBasis::Hash,
            "Super Mario World",
            &[(MetadataField::Genre, "Platform")],
        )])
    });
    let does_not = Fake::new(Provider::Romm, GENRE_DESC, &[], |_| ScrapeOutcome::NotFound);
    let scraper = fixture.scraper(vec![&knows, &does_not]);
    let evidence = game("/games/smw.sfc");
    let request = fields_only(GENRE_DESC);
    let known = KnownFacts::default();
    scraper
        .scrape_game(&evidence, &known, &request, 100, None)
        .unwrap();
    assert_eq!((knows.calls(), does_not.calls()), (1, 1));

    let report = scraper
        .scrape_game(&evidence, &known, &request, 200, None)
        .unwrap();
    assert_eq!(report.lookups, 0);
    assert_eq!((knows.calls(), does_not.calls()), (1, 1));
    assert!(
        report
            .steps
            .contains(&(Provider::Romm, ProviderStep::NotFoundRecently))
    );
    assert_eq!(report.missing_fields, vec![MetadataField::Description]);

    let later = 100 + fixture.policy.not_found_seconds() + 1;
    let report = scraper
        .scrape_game(&evidence, &known, &request, later, None)
        .unwrap();
    assert_eq!(report.lookups, 1);
    assert_eq!((knows.calls(), does_not.calls()), (1, 2));
}

#[test]
fn corrections_known_facts_and_verified_identity_are_never_asked_for() {
    let fixture = Fixture::new(&["thegamesdb"]);
    let provider = Fake::new(
        Provider::TheGamesDb,
        &[
            MetadataField::Title,
            MetadataField::Genre,
            MetadataField::Developer,
            MetadataField::Publisher,
        ],
        &[],
        |_| panic!("everything wanted is already known"),
    );
    let scraper = fixture.scraper(vec![&provider]);
    let mut evidence = game("/games/smw.sfc");
    evidence.verified = Some(VerifiedName {
        name: "Super Mario World (USA)".to_string(),
        source: "No-Intro".to_string(),
    });
    fixture
        .store
        .update(&evidence.key, |record| {
            record.set_manual_field(MetadataField::Genre, "My genre", 1);
            Ok(())
        })
        .unwrap();
    let mut known = KnownFacts::default();
    known.fields.insert(MetadataField::Developer);
    let request = fields_only(&[
        MetadataField::Title,
        MetadataField::Genre,
        MetadataField::Developer,
    ]);
    let report = scraper
        .scrape_game(&evidence, &known, &request, 100, None)
        .unwrap();
    assert_eq!(report.lookups, 0);
    assert!(report.missing_fields.is_empty());
}

#[test]
fn a_refresh_asks_again_but_keeps_corrections_and_confirmed_suggestions() {
    let mut fixture = Fixture::new(&["thegamesdb", "steamgriddb"]);
    let accepted = Fake::new(Provider::TheGamesDb, GENRE_DESC, &[], {
        let mut round = 0;
        move |_| {
            round += 1;
            ScrapeOutcome::Found(vec![candidate(
                MatchBasis::Hash,
                "Super Mario World",
                &[(
                    MetadataField::Description,
                    if round == 1 { "old" } else { "new" },
                )],
            )])
        }
    });
    let guess = Fake::new(Provider::SteamGridDb, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![candidate(
            MatchBasis::TitleOnly,
            "Super Mario World Deluxe",
            &[(MetadataField::Genre, "Guessed genre")],
        )])
    });
    let evidence = game("/games/smw.sfc");
    let request = fields_only(GENRE_DESC);
    let known = KnownFacts::default();
    {
        let scraper = fixture.scraper(vec![&accepted, &guess]);
        let report = scraper
            .scrape_game(&evidence, &known, &request, 100, None)
            .unwrap();
        assert_eq!(report.suggestions, 1);
        assert_eq!(report.missing_fields, vec![MetadataField::Genre]);
    }
    fixture
        .store
        .update(&evidence.key, |record| {
            record.confirm(Provider::SteamGridDb, 150)?;
            record.set_manual_field(MetadataField::Description, "Mine", 150);
            Ok(())
        })
        .unwrap();
    fixture.policy.mode = ScrapeMode::Refresh;
    {
        let scraper = fixture.scraper(vec![&accepted, &guess]);
        // Ask for a field nobody has, so the refresh has a reason to run.
        let request = fields_only(&[
            MetadataField::Genre,
            MetadataField::Description,
            MetadataField::Players,
        ]);
        scraper
            .scrape_game(&evidence, &known, &request, 200, None)
            .unwrap();
    }
    let record = fixture.store.load(&evidence.key).unwrap();
    assert_eq!(
        record.providers[&Provider::TheGamesDb].fields[&MetadataField::Description],
        "new"
    );
    assert_eq!(
        record.providers[&Provider::TheGamesDb].fetched_at_unix_seconds,
        200
    );
    assert!(matches!(
        record.providers[&Provider::SteamGridDb].state,
        RecordState::Confirmed {
            at_unix_seconds: 150
        }
    ));
    let resolved = fixture.resolved(&evidence);
    assert_eq!(resolved.fields[&MetadataField::Description].value, "Mine");
    assert_eq!(
        resolved.fields[&MetadataField::Genre].value,
        "Guessed genre"
    );
}

#[test]
fn an_uncertain_match_is_kept_for_review_and_the_next_provider_still_fills_the_gap() {
    let fixture = Fixture::new(&["thegamesdb", "romm"]);
    let uncertain = Fake::new(Provider::TheGamesDb, GENRE_DESC, &[], |_| {
        ScrapeOutcome::Found(vec![
            // Another platform: dropped.
            ProviderCandidate {
                platform: Some("MegaDrive".to_string()),
                ..candidate(MatchBasis::TitlePlatform, "Super Mario World", &[])
            },
            candidate(
                MatchBasis::TitlePlatform,
                "Super Mario World 2",
                &[(MetadataField::Genre, "Wrong game's genre")],
            ),
        ])
    });
    let linked = Fake::new(Provider::Romm, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![candidate(
            MatchBasis::LinkedLibraryRecord,
            "Super Mario World",
            &[(MetadataField::Genre, "Platform")],
        )])
    });
    let scraper = fixture.scraper(vec![&uncertain, &linked]);
    let evidence = game("/games/smw.sfc");
    let report = scraper
        .scrape_game(
            &evidence,
            &KnownFacts::default(),
            &fields_only(GENRE),
            100,
            None,
        )
        .unwrap();
    assert!(matches!(
        report.steps[0],
        (Provider::TheGamesDb, ProviderStep::Suggested { .. })
    ));
    assert_eq!(
        fixture.resolved(&evidence).fields[&MetadataField::Genre].value,
        "Platform"
    );
    let record = fixture.store.load(&evidence.key).unwrap();
    let pending = suggestions(&record, None);
    assert_eq!(pending.len(), 1);
    assert!(matches!(
        &pending[0],
        Suggestion::UnconfirmedMatch { provider: Provider::TheGamesDb, title: Some(title), .. }
            if title == "Super Mario World 2"
    ));
    // Asked once; the stored suggestion stands on the next run.
    let report = scraper
        .scrape_game(
            &evidence,
            &KnownFacts::default(),
            &fields_only(GENRE_DESC),
            200,
            None,
        )
        .unwrap();
    assert!(
        report
            .steps
            .contains(&(Provider::TheGamesDb, ProviderStep::AlreadyAsked))
    );
    assert_eq!(uncertain.calls(), 1);
}

#[test]
fn a_verified_game_keeps_its_catalogue_name_and_a_differing_provider_title_is_only_noted() {
    let fixture = Fixture::new(&["romm"]);
    let romm = Fake::new(Provider::Romm, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![candidate(
            MatchBasis::LinkedLibraryRecord,
            "Super Mario Bros. 4",
            &[(MetadataField::Genre, "Platform")],
        )])
    });
    let scraper = fixture.scraper(vec![&romm]);
    let mut evidence = game("/games/smw.sfc");
    let verified = VerifiedName {
        name: "Super Mario World (USA)".to_string(),
        source: "No-Intro".to_string(),
    };
    evidence.verified = Some(verified.clone());
    scraper
        .scrape_game(
            &evidence,
            &KnownFacts::default(),
            &fields_only(GENRE),
            100,
            None,
        )
        .unwrap();
    let record = fixture.store.load(&evidence.key).unwrap();
    let base = AggregationInput {
        metadata: vec![crate::metadata_aggregation::MetadataCandidate {
            field: MetadataField::Title,
            value: verified.name.clone(),
            provenance: crate::metadata_aggregation::Provenance {
                provider: Provider::Local,
                source_class: crate::metadata_aggregation::SourceClass::VerifiedIdentity,
                retrieved_at_unix_seconds: 0,
                detail: "No-Intro".to_string(),
                cache_path: None,
            },
        }],
        ..Default::default()
    };
    let resolved = resolve_game(&record, &fixture.assets, base, &fixture.policy);
    assert_eq!(
        resolved.fields[&MetadataField::Title].value,
        "Super Mario World (USA)"
    );
    assert_eq!(resolved.fields[&MetadataField::Genre].value, "Platform");
    assert_eq!(
        suggestions(&record, Some(&verified)),
        vec![Suggestion::TitleDiffers {
            provider: Provider::Romm,
            provider_title: "Super Mario Bros. 4".to_string(),
            verified_name: "Super Mario World (USA)".to_string(),
        }]
    );
}

#[test]
fn a_rate_limited_provider_is_left_alone_for_the_rest_of_the_run_and_others_carry_on() {
    let fixture = Fixture::new(&["thegamesdb", "romm"]);
    let limited = Fake::new(Provider::TheGamesDb, GENRE, &[], |_| {
        ScrapeOutcome::RateLimited {
            retry_after_seconds: Some(600),
            detail: "monthly allowance used".to_string(),
        }
    });
    let fallback = Fake::new(Provider::Romm, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![candidate(
            MatchBasis::LinkedLibraryRecord,
            "Any",
            &[(MetadataField::Genre, "Platform")],
        )])
    });
    let scraper = fixture.scraper(vec![&limited, &fallback]);
    let request = fields_only(GENRE);
    let known = KnownFacts::default();
    let first = scraper
        .scrape_game(&game("/games/a.sfc"), &known, &request, 100, None)
        .unwrap();
    assert!(matches!(first.steps[0].1, ProviderStep::RateLimited { .. }));
    assert!(first.missing_fields.is_empty());
    let second = scraper
        .scrape_game(&game("/games/b.sfc"), &known, &request, 200, None)
        .unwrap();
    assert_eq!(
        second.steps[0],
        (Provider::TheGamesDb, ProviderStep::Paused)
    );
    assert_eq!(limited.calls(), 1);
    // After the pause it is asked again; "rate limited" was never stored as
    // "not found".
    scraper
        .scrape_game(
            &game("/games/c.sfc"),
            &known,
            &fields_only(GENRE),
            100 + 601,
            None,
        )
        .unwrap();
    assert_eq!(limited.calls(), 2);
    assert!(
        fixture
            .store
            .load(&game("/games/a.sfc").key)
            .unwrap()
            .not_found
            .is_empty()
    );
}

#[test]
fn ids_from_a_hash_lookup_are_handed_to_later_providers() {
    let fixture = Fixture::new(&["hasheous", "thegamesdb"]);
    let mut bridge = Fake::new(Provider::Hasheous, &[], &[], |_| {
        let mut found = candidate(MatchBasis::Hash, "Super Mario World", &[]);
        found
            .provider_ids
            .insert(Provider::TheGamesDb, "1018".to_string());
        ScrapeOutcome::Found(vec![found])
    });
    bridge.provider_ids = true;
    let by_id = Fake::new(Provider::TheGamesDb, GENRE, &[], |query| {
        assert_eq!(
            query
                .provider_ids
                .get(&Provider::TheGamesDb)
                .map(String::as_str),
            Some("1018")
        );
        ScrapeOutcome::Found(vec![candidate(
            MatchBasis::ProviderIdFromHash,
            "Super Mario World",
            &[(MetadataField::Genre, "Platform")],
        )])
    });
    let scraper = fixture.scraper(vec![&bridge, &by_id]);
    let evidence = game("/games/smw.sfc");
    let report = scraper
        .scrape_game(
            &evidence,
            &KnownFacts::default(),
            &fields_only(GENRE),
            100,
            None,
        )
        .unwrap();
    assert_eq!(report.lookups, 2);
    assert!(report.missing_fields.is_empty());
    let record = fixture.store.load(&evidence.key).unwrap();
    assert_eq!(
        record.providers[&Provider::TheGamesDb].basis,
        MatchBasis::ProviderIdFromHash
    );
    // The bridge is not asked again once the ids are stored.
    scraper
        .scrape_game(
            &evidence,
            &KnownFacts::default(),
            &fields_only(GENRE_DESC),
            200,
            None,
        )
        .unwrap();
    assert_eq!(bridge.calls(), 1);
}

#[test]
fn ids_offered_by_an_unproven_match_are_not_kept() {
    let fixture = Fixture::new(&["romm"]);
    let romm = Fake::new(Provider::Romm, GENRE, &[], |_| {
        let mut found = candidate(MatchBasis::LinkedLibraryRecord, "Any", &[]);
        found
            .provider_ids
            .insert(Provider::TheGamesDb, "5".to_string());
        ScrapeOutcome::Found(vec![found])
    });
    let scraper = fixture.scraper(vec![&romm]);
    let evidence = game("/games/smw.sfc");
    scraper
        .scrape_game(
            &evidence,
            &KnownFacts::default(),
            &fields_only(GENRE),
            100,
            None,
        )
        .unwrap();
    assert!(
        fixture
            .store
            .load(&evidence.key)
            .unwrap()
            .provider_ids
            .is_empty()
    );
}

const COVER: &[AssetKind] = &[AssetKind::CoverFront];

fn with_cover(basis: MatchBasis, url: String) -> ProviderCandidate {
    let mut found = candidate(basis, "Super Mario World", &[]);
    found.assets.push(AssetReference {
        kind: AssetKind::CoverFront,
        url,
        region: None,
    });
    found
}

#[test]
fn artwork_falls_back_to_the_next_provider_when_the_first_does_not_have_the_file() {
    let server = TestServer::start(|request| match request.path.as_str() {
        "/second/cover.png" => Response::ok(test_png(64)),
        _ => Response::status(404),
    });
    let fixture = Fixture::new(&["libretro-thumbnails", "thegamesdb"]);
    let origin = server.origin.clone();
    let first = Fake::new(Provider::LibretroThumbnails, &[], COVER, move |_| {
        ScrapeOutcome::Found(vec![with_cover(
            MatchBasis::Hash,
            format!("{origin}/first/cover.png"),
        )])
    });
    let origin = server.origin.clone();
    let second = Fake::new(Provider::TheGamesDb, &[], COVER, move |_| {
        ScrapeOutcome::Found(vec![with_cover(
            MatchBasis::Hash,
            format!("{origin}/second/cover.png"),
        )])
    });
    let transport = UreqEngineTransport::new();
    let downloader =
        AssetDownloader::new(&fixture.assets, &transport).with_test_origin(&server.origin);
    let queue = DownloadQueue::new(fixture.root.path());
    let scraper = fixture
        .scraper(vec![&first, &second])
        .with_downloads(Some(&downloader), Some(&queue));
    let evidence = game("/games/smw.sfc");
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: COVER.to_vec(),
    };
    let report = scraper
        .scrape_game(&evidence, &KnownFacts::default(), &request, 100, None)
        .unwrap();
    assert_eq!(report.downloaded, 1);
    assert!(report.missing_assets.is_empty());
    let resolved = fixture.resolved(&evidence);
    assert_eq!(
        resolved.artwork[&AssetKind::CoverFront].provenance.provider,
        Provider::TheGamesDb
    );
    // The missing file is remembered: a second run makes no request at all.
    let before = server.paths().len();
    let report = scraper
        .scrape_game(&evidence, &KnownFacts::default(), &request, 200, None)
        .unwrap();
    assert_eq!((report.lookups, report.downloaded), (0, 0));
    assert_eq!(server.paths().len(), before);
    assert!(
        queue
            .load()
            .unwrap()
            .failed
            .iter()
            .any(|failed| failed.provider == Provider::LibretroThumbnails)
    );
}

#[test]
fn artwork_already_on_disk_or_chosen_by_the_user_is_not_fetched() {
    let fixture = Fixture::new(&["thegamesdb"]);
    let provider = Fake::new(Provider::TheGamesDb, &[], COVER, |_| {
        panic!("the cover is already there")
    });
    let scraper = fixture.scraper(vec![&provider]);
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: COVER.to_vec(),
    };
    let mut known = KnownFacts::default();
    known.assets.insert(AssetKind::CoverFront);
    scraper
        .scrape_game(&game("/games/a.sfc"), &known, &request, 100, None)
        .unwrap();

    let evidence = game("/games/b.sfc");
    let mine = fixture.root.path().join("mine.png");
    std::fs::write(&mine, test_png(1)).unwrap();
    fixture
        .store
        .update(&evidence.key, |record| {
            record.set_manual_asset(AssetKind::CoverFront, &mine, 1);
            Ok(())
        })
        .unwrap();
    scraper
        .scrape_game(&evidence, &KnownFacts::default(), &request, 100, None)
        .unwrap();
    assert_eq!(provider.calls(), 0);
}

#[test]
fn no_request_is_made_for_a_picture_a_local_source_already_supplies() {
    use super::super::cache_index::LocalArtwork;
    let fixture = Fixture::new(&["steamgriddb", "thegamesdb"]);
    let provider = Fake::new(Provider::SteamGridDb, &[], COVER, |_| {
        panic!("the cover is already held from a local source")
    });
    let other = Fake::new(Provider::TheGamesDb, &[], COVER, |_| {
        panic!("the cover is already held from a local source")
    });
    let evidence = game("/games/local.sfc");
    let front_end = fixture.root.path().join("front-end-cover.png");
    std::fs::write(&front_end, test_png(7)).unwrap();
    fixture
        .assets
        .adopt_local(LocalArtwork {
            key: evidence.key.clone(),
            kind: AssetKind::CoverFront,
            region: None,
            provider: Provider::Local,
            path: front_end,
        })
        .unwrap();
    let scraper = fixture.scraper(vec![&provider, &other]);
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: COVER.to_vec(),
    };
    scraper
        .scrape_game(&evidence, &KnownFacts::default(), &request, 100, None)
        .unwrap();
    assert_eq!((provider.calls(), other.calls()), (0, 0));
}

#[test]
fn a_temporary_download_failure_is_queued_and_finishes_on_a_later_queue_run() {
    let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&attempts);
    let server = TestServer::start(move |_| {
        if counter.fetch_add(1, Ordering::SeqCst) == 0 {
            Response::status(503)
        } else {
            Response::ok(test_png(32))
        }
    });
    let fixture = Fixture::new(&["thegamesdb", "steamgriddb"]);
    let origin = server.origin.clone();
    let provider = Fake::new(Provider::TheGamesDb, &[], COVER, move |_| {
        ScrapeOutcome::Found(vec![with_cover(
            MatchBasis::Hash,
            format!("{origin}/cover.png"),
        )])
    });
    let other = Fake::new(Provider::SteamGridDb, &[], COVER, |_| {
        panic!("a queued cover must not be fetched from another provider as well")
    });
    let transport = UreqEngineTransport::new();
    let downloader =
        AssetDownloader::new(&fixture.assets, &transport).with_test_origin(&server.origin);
    let queue = DownloadQueue::new(fixture.root.path());
    let scraper = fixture
        .scraper(vec![&provider, &other])
        .with_downloads(Some(&downloader), Some(&queue));
    let evidence = game("/games/smw.sfc");
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: COVER.to_vec(),
    };
    let report = scraper
        .scrape_game(&evidence, &KnownFacts::default(), &request, 100, None)
        .unwrap();
    assert_eq!((report.downloaded, report.queued), (0, 1));
    assert!(fixture.resolved(&evidence).artwork.is_empty());
    let run = queue.run(&downloader, 100, 10, None).unwrap();
    assert_eq!(run.completed, 1);
    assert_eq!(
        fixture.resolved(&evidence).artwork[&AssetKind::CoverFront]
            .provenance
            .provider,
        Provider::TheGamesDb
    );
}

/// Answers as the real providers do: only with what was asked for.
fn answers_what_is_wanted(query: &ScrapeQuery<'_>) -> ScrapeOutcome {
    let mut found = candidate(MatchBasis::Hash, "Super Mario World", &[]);
    for field in query.want_fields {
        found.fields.insert(*field, format!("{field:?}"));
    }
    for kind in query.want_assets {
        found.assets.push(AssetReference {
            kind: *kind,
            url: format!("https://example.invalid/{kind:?}.png"),
            region: None,
        });
    }
    ScrapeOutcome::Found(vec![found])
}

#[test]
fn a_search_for_a_cover_alone_leaves_nothing_out_of_a_later_full_one() {
    let fixture = Fixture::new(&["igdb"]);
    let provider = Fake::new(
        Provider::Igdb,
        GENRE_DESC,
        COVER_LOGO,
        answers_what_is_wanted,
    );
    let scraper = fixture.scraper(vec![&provider]);
    let evidence = game("/games/smw.sfc");
    let cover = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: COVER.to_vec(),
    };
    let look = |request: &ScrapeRequest| {
        scraper
            .scrape_game(&evidence, &KnownFacts::default(), request, 100, None)
            .unwrap();
        fixture.store.load(&evidence.key).unwrap()
    };
    let record = look(&cover);
    // A later run for details is not done with it, also when Libretro, which
    // has none, answered; without a provider of details it is.
    let may_ask = [Provider::LibretroThumbnails, Provider::Igdb];
    assert!(details_not_asked(&record, &may_ask));
    let mut libretro = record.clone();
    let held = libretro.providers.remove(&Provider::Igdb).unwrap();
    libretro.asked_for.clear();
    libretro
        .providers
        .insert(Provider::LibretroThumbnails, held);
    assert!(details_not_asked(&libretro, &may_ask));
    assert!(!details_not_asked(&libretro, &may_ask[..1]));
    look(&cover);
    assert_eq!(provider.calls(), 1, "the same question is not repeated");
    look(&fields_only(GENRE));
    let record = look(&ScrapeRequest::default());
    let held = &record.providers[&Provider::Igdb];
    for field in GENRE_DESC {
        assert!(held.fields.contains_key(field), "{field:?}");
    }
    for kind in COVER_LOGO {
        assert!(held.assets.iter().any(|asset| asset.kind == *kind));
    }
    assert!(record.asked_for.is_empty(), "asked for all it offers");
    assert!(!details_not_asked(&record, &may_ask));
    let calls = provider.calls();
    look(&ScrapeRequest::default());
    assert_eq!(provider.calls(), calls);
}

#[test]
fn no_cover_there_does_not_answer_for_the_logo() {
    let fixture = Fixture::new(&["steamgriddb"]);
    let provider = Fake::new(Provider::SteamGridDb, &[], COVER_LOGO, |query| {
        if query.want_assets.contains(&AssetKind::Logo) {
            answers_what_is_wanted(query)
        } else {
            ScrapeOutcome::NotFound
        }
    });
    let scraper = fixture.scraper(vec![&provider]);
    let evidence = game("/games/smw.sfc");
    let look = |want: &[AssetKind]| {
        let request = ScrapeRequest {
            want_fields: Vec::new(),
            want_assets: want.to_vec(),
        };
        scraper
            .scrape_game(&evidence, &KnownFacts::default(), &request, 100, None)
            .unwrap();
        provider.calls()
    };
    assert_eq!(look(COVER), 1);
    assert_eq!(look(COVER), 1, "not found is remembered");
    assert_eq!(look(COVER_LOGO), 2);
}

#[test]
fn what_was_not_there_is_looked_for_again_after_the_set_time_and_not_before() {
    let fixture = Fixture::new(&["igdb", "steamgriddb"]);
    let day = 86_400;
    let later = fixture.policy.not_found_seconds();
    assert_eq!(later, 30 * day);
    // One knows the game and has no logo, the other does not know it.
    let knows = Fake::new(Provider::Igdb, &[], COVER_LOGO, |query| {
        let mut found = with_cover(MatchBasis::Hash, "https://example.invalid/c.png".into());
        found
            .assets
            .retain(|asset| query.want_assets.contains(&asset.kind));
        ScrapeOutcome::Found(vec![found])
    });
    let unknown = Fake::new(Provider::SteamGridDb, &[], COVER_LOGO, |_| {
        ScrapeOutcome::NotFound
    });
    let scraper = fixture.scraper(vec![&knows, &unknown]);
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: COVER_LOGO.to_vec(),
    };
    let look = |now| {
        scraper
            .scrape_game(
                &game("/games/smw.sfc"),
                &KnownFacts::default(),
                &request,
                now,
                None,
            )
            .unwrap();
        (knows.calls(), unknown.calls())
    };
    let start = 100 * day;
    assert_eq!(look(start), (1, 1));
    assert_eq!(look(start + later - 1), (1, 1));
    assert_eq!(look(start + later), (2, 2));
    assert_eq!(look(start + later + day), (2, 2), "then the time runs anew");
}

#[test]
fn a_later_answer_about_another_game_does_not_push_out_the_one_in_use() {
    let fixture = Fixture::new(&["igdb"]);
    let mut asked = 0;
    let provider = Fake::new(Provider::Igdb, &[], COVER_LOGO, move |_| {
        asked += 1;
        let mut found = with_cover(
            MatchBasis::Hash,
            format!("https://example.invalid/{asked}.png"),
        );
        found.provider_game_id = Some(asked.to_string());
        ScrapeOutcome::Found(vec![found])
    });
    let scraper = fixture.scraper(vec![&provider]);
    let evidence = game("/games/smw.sfc");
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: COVER_LOGO.to_vec(),
    };
    let start = fixture.policy.not_found_seconds();
    for now in [start, 2 * start, 2 * start + 1] {
        scraper
            .scrape_game(&evidence, &KnownFacts::default(), &request, now, None)
            .unwrap();
    }
    assert_eq!(provider.calls(), 2);
    let record = fixture.store.load(&evidence.key).unwrap();
    let held = &record.providers[&Provider::Igdb];
    assert_eq!(held.provider_game_id.as_deref(), Some("1"));
    assert_eq!(held.assets[0].url, "https://example.invalid/1.png");
}

#[test]
fn only_the_named_providers_are_asked() {
    let fixture = Fixture::new(&["igdb", "steamgriddb"]);
    let first = Fake::new(Provider::Igdb, &[], COVER, |_| {
        panic!("not among those that may be asked")
    });
    let second = Fake::new(Provider::SteamGridDb, &[], COVER, answers_what_is_wanted);
    let scraper = fixture.scraper(vec![&first, &second]);
    scraper.ask_only(vec![Provider::SteamGridDb]);
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: COVER.to_vec(),
    };
    scraper
        .scrape_game(
            &game("/games/smw.sfc"),
            &KnownFacts::default(),
            &request,
            100,
            None,
        )
        .unwrap();
    assert_eq!(second.calls(), 1);
}

#[test]
fn a_cover_that_could_not_be_fetched_is_fetched_at_the_next_look() {
    let attempts = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&attempts);
    let server = TestServer::start(move |_| {
        if counter.fetch_add(1, Ordering::SeqCst) < 2 {
            Response::status(503)
        } else {
            Response::ok(test_png(32))
        }
    });
    let fixture = Fixture::new(&["thegamesdb", "steamgriddb"]);
    let origin = server.origin.clone();
    let provider = Fake::new(Provider::TheGamesDb, &[], COVER, move |_| {
        ScrapeOutcome::Found(vec![with_cover(
            MatchBasis::Hash,
            format!("{origin}/cover.png"),
        )])
    });
    let other = Fake::new(Provider::SteamGridDb, &[], COVER, |_| {
        panic!("the cover is only late, so nobody else is asked for it")
    });
    let transport = UreqEngineTransport::new();
    let downloader =
        AssetDownloader::new(&fixture.assets, &transport).with_test_origin(&server.origin);
    let queue = DownloadQueue::new(fixture.root.path());
    let scraper = fixture
        .scraper(vec![&provider, &other])
        .with_downloads(Some(&downloader), Some(&queue));
    let evidence = game("/games/smw.sfc");
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: COVER.to_vec(),
    };
    let look = |now| {
        scraper
            .scrape_game(&evidence, &KnownFacts::default(), &request, now, None)
            .unwrap()
    };
    for now in [100, 200] {
        let report = look(now);
        assert_eq!((report.downloaded, report.deferred), (0, 1), "not finished");
    }
    let report = look(300);
    assert_eq!((report.downloaded, report.deferred), (1, 0));
    assert!(queue.load().unwrap().pending.is_empty());
    assert_eq!(provider.calls(), 1, "the lookup itself is not repeated");
}

#[test]
fn a_cover_held_back_by_its_provider_does_not_count_as_finished() {
    let server = TestServer::start(|_| {
        let mut response = Response::status(429);
        response
            .headers
            .push(("Retry-After".to_string(), "120".to_string()));
        response
    });
    let fixture = Fixture::new(&["steamgriddb"]);
    let origin = server.origin.clone();
    let provider = Fake::new(Provider::SteamGridDb, &[], COVER, move |_| {
        ScrapeOutcome::Found(vec![with_cover(
            MatchBasis::Hash,
            format!("{origin}/cover.png"),
        )])
    });
    let transport = UreqEngineTransport::new();
    let downloader =
        AssetDownloader::new(&fixture.assets, &transport).with_test_origin(&server.origin);
    let queue = DownloadQueue::new(fixture.root.path());
    let scraper = fixture
        .scraper(vec![&provider])
        .with_downloads(Some(&downloader), Some(&queue));
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: COVER.to_vec(),
    };
    for now in [1_000, 1_010, 1_119] {
        let report = scraper
            .scrape_game(
                &game("/games/smw.sfc"),
                &KnownFacts::default(),
                &request,
                now,
                None,
            )
            .unwrap();
        assert_eq!((report.downloaded, report.deferred), (0, 1), "at {now}");
        assert_eq!(server.paths().len(), 1);
    }
    scraper
        .scrape_game(
            &game("/games/smw.sfc"),
            &KnownFacts::default(),
            &request,
            1_121,
            None,
        )
        .unwrap();
    assert_eq!(
        server.paths().len(),
        2,
        "asked again once its time has come"
    );
}

#[test]
fn a_bulk_run_continues_where_it_was_stopped_without_repeating_lookups() {
    let fixture = Fixture::new(&["thegamesdb"]);
    let cancel = std::sync::Arc::new(AtomicBool::new(false));
    let stop_after = std::sync::Arc::clone(&cancel);
    let provider = Fake::new(Provider::TheGamesDb, GENRE, &[], {
        let mut seen = 0;
        move |_| {
            seen += 1;
            if seen == 2 {
                stop_after.store(true, Ordering::SeqCst);
            }
            ScrapeOutcome::Found(vec![candidate(
                MatchBasis::Hash,
                "Any",
                &[(MetadataField::Genre, "Platform")],
            )])
        }
    });
    let scraper = fixture.scraper(vec![&provider]);
    let items: Vec<BulkItem> = (0..5)
        .map(|index| BulkItem {
            evidence: game(&format!("/games/{index}.sfc")),
            known: KnownFacts::default(),
        })
        .collect();
    let request = fields_only(GENRE);
    let job = bulk_job_path(fixture.root.path());
    let mut seen = Vec::new();
    let state = scraper
        .run_bulk(
            &items,
            &request,
            &job,
            &|| 100,
            Some(&cancel),
            &mut |state| seen.push(state.next_index),
        )
        .unwrap();
    assert!(!state.finished);
    assert_eq!(state.next_index, 2);
    assert_eq!(provider.calls(), 2);

    cancel.store(false, Ordering::SeqCst);
    let state = scraper
        .run_bulk(&items, &request, &job, &|| 200, None, &mut |_| {})
        .unwrap();
    assert!(state.finished);
    assert_eq!((state.next_index, state.total, state.lookups), (5, 5, 5));
    assert_eq!(
        provider.calls(),
        5,
        "the first two games were not asked about again"
    );

    // A finished job run again starts over, and missing-only asks nobody.
    let state = scraper
        .run_bulk(&items, &request, &job, &|| 300, None, &mut |_| {})
        .unwrap();
    assert!(state.finished);
    assert_eq!(state.lookups, 0);
    assert_eq!(provider.calls(), 5);
    assert_eq!(seen, vec![1, 2]);
}

#[test]
fn a_provider_without_a_client_or_configuration_is_reported_and_skipped() {
    let fixture = Fixture::new(&["thegamesdb", "romm"]);
    let unconfigured = Fake::new(Provider::TheGamesDb, GENRE, &[], |_| {
        ScrapeOutcome::NotConfigured {
            detail: "no API key file is set".to_string(),
        }
    });
    let scraper = fixture.scraper(vec![&unconfigured]);
    let evidence = game("/games/smw.sfc");
    let report = scraper
        .scrape_game(
            &evidence,
            &KnownFacts::default(),
            &fields_only(GENRE),
            100,
            None,
        )
        .unwrap();
    assert!(matches!(
        report.steps[0].1,
        ProviderStep::NotConfigured { .. }
    ));
    assert_eq!(report.steps[1], (Provider::Romm, ProviderStep::NoClient));
    assert_eq!(report.missing_fields, vec![MetadataField::Genre]);
    assert!(fixture.store.load(&evidence.key).unwrap().is_empty());
}

/// Blocker B1, case 1: the user dismisses a result that was accepted by
/// hash; a refresh gets the same accepted answer again.
#[test]
fn a_refresh_never_brings_back_a_result_the_user_dismissed() {
    let mut fixture = Fixture::new(&["thegamesdb"]);
    let provider = Fake::new(Provider::TheGamesDb, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![ProviderCandidate {
            provider_ids: BTreeMap::from([(Provider::SteamGridDb, "99".to_string())]),
            ..candidate(
                MatchBasis::ProviderIdFromHash,
                "Super Mario World",
                &[(MetadataField::Genre, "Platform")],
            )
        }])
    });
    let evidence = game("/games/smw.sfc");
    let request = fields_only(GENRE);
    let known = KnownFacts::default();
    fixture
        .scraper(vec![&provider])
        .scrape_game(&evidence, &known, &request, 100, None)
        .unwrap();
    assert_eq!(
        fixture.resolved(&evidence).fields[&MetadataField::Genre].value,
        "Platform"
    );
    fixture
        .store
        .update(&evidence.key, |record| {
            record.provider_ids.clear();
            record.dismiss(Provider::TheGamesDb, 150)
        })
        .unwrap();
    assert!(fixture.resolved(&evidence).fields.is_empty());

    fixture.policy.mode = ScrapeMode::Refresh;
    let report = fixture
        .scraper(vec![&provider])
        .scrape_game(&evidence, &known, &request, 200, None)
        .unwrap();
    assert_eq!(provider.calls(), 2, "the refresh did ask again");
    assert_eq!(
        report.steps[0],
        (Provider::TheGamesDb, ProviderStep::AlreadyAsked)
    );
    let record = fixture.store.load(&evidence.key).unwrap();
    assert_eq!(
        record.providers[&Provider::TheGamesDb].state,
        RecordState::Dismissed {
            at_unix_seconds: 150
        }
    );
    assert!(
        fixture.resolved(&evidence).fields.is_empty(),
        "dismissed data is not used"
    );
    assert!(
        record.provider_ids.is_empty(),
        "a dismissed record's ids are not trusted"
    );
    assert_eq!(report.missing_fields, vec![MetadataField::Genre]);
}

/// Blocker B1, case 2: the user confirms game A; a later id mapping makes
/// the provider answer with game B.
#[test]
fn a_confirmed_game_and_its_artwork_survive_a_later_answer_for_another_game() {
    let server = TestServer::start(|_| Response::ok(test_png(64)));
    let mut fixture = Fixture::new(&["steamgriddb"]);
    let origin = server.origin.clone();
    let provider = Fake::new(Provider::SteamGridDb, &[], COVER, {
        let mut round = 0;
        move |_| {
            round += 1;
            let (id, basis, picture) = if round == 1 {
                ("A", MatchBasis::TitleOnly, "/a.png")
            } else {
                ("B", MatchBasis::ProviderIdFromHash, "/b.png")
            };
            ScrapeOutcome::Found(vec![ProviderCandidate {
                provider_game_id: Some(id.to_string()),
                assets: vec![AssetReference {
                    kind: AssetKind::CoverFront,
                    url: format!("{origin}{picture}"),
                    region: None,
                }],
                ..candidate(basis, "Super Mario World Deluxe", &[])
            }])
        }
    });
    let evidence = game("/games/smw.sfc");
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: COVER.to_vec(),
    };
    let known = KnownFacts::default();
    let transport = UreqEngineTransport::new();
    let downloader =
        AssetDownloader::new(&fixture.assets, &transport).with_test_origin(&server.origin);
    let report = fixture
        .scraper(vec![&provider])
        .with_downloads(Some(&downloader), None)
        .scrape_game(&evidence, &known, &request, 100, None)
        .unwrap();
    assert_eq!(report.suggestions, 1);
    fixture
        .store
        .update(&evidence.key, |record| {
            record.confirm(Provider::SteamGridDb, 150)
        })
        .unwrap();
    // The confirmed picture is downloaded on the next run.
    let report = fixture
        .scraper(vec![&provider])
        .with_downloads(Some(&downloader), None)
        .scrape_game(&evidence, &known, &request, 160, None)
        .unwrap();
    assert_eq!(report.downloaded, 1);
    let cover = fixture.resolved(&evidence).artwork[&AssetKind::CoverFront]
        .path
        .clone();
    let confirmed =
        fixture.store.load(&evidence.key).unwrap().providers[&Provider::SteamGridDb].clone();
    assert_eq!(confirmed.provider_game_id.as_deref(), Some("A"));

    fixture.policy.mode = ScrapeMode::Refresh;
    // Ask for something still missing so the refresh has a reason to ask.
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: vec![AssetKind::CoverFront, AssetKind::Logo],
    };
    let logo_too = Fake::new(Provider::SteamGridDb, &[], COVER_LOGO, {
        let origin = server.origin.clone();
        move |_| {
            ScrapeOutcome::Found(vec![ProviderCandidate {
                provider_game_id: Some("B".to_string()),
                assets: vec![AssetReference {
                    kind: AssetKind::CoverFront,
                    url: format!("{origin}/b.png"),
                    region: None,
                }],
                ..candidate(MatchBasis::ProviderIdFromHash, "Another Game", &[])
            }])
        }
    });
    fixture
        .scraper(vec![&logo_too])
        .with_downloads(Some(&downloader), None)
        .scrape_game(&evidence, &known, &request, 200, None)
        .unwrap();
    assert_eq!(logo_too.calls(), 1, "the refresh did ask");
    let after =
        fixture.store.load(&evidence.key).unwrap().providers[&Provider::SteamGridDb].clone();
    assert_eq!(after, confirmed, "game A is kept exactly as confirmed");
    assert_eq!(
        fixture.resolved(&evidence).artwork[&AssetKind::CoverFront].path,
        cover
    );
    assert!(cover.is_file());
    assert!(!server.paths().contains(&"/b.png".to_string()));
}

const COVER_LOGO: &[AssetKind] = &[AssetKind::CoverFront, AssetKind::Logo];

/// S2: a correction or a review made while a provider is being asked (here
/// from inside the lookup, as another process would) is not overwritten
/// when the scrape saves.
#[test]
fn a_correction_made_during_a_lookup_is_not_lost_when_the_scrape_saves() {
    let fixture = Fixture::new(&["thegamesdb", "romm"]);
    let evidence = game("/games/smw.sfc");
    // An earlier suggestion from RomM that the user reviews mid-scrape.
    fixture
        .store
        .update(&evidence.key, |record| {
            record.put_provider_record(
                Provider::Romm,
                ProviderRecord {
                    provider_game_id: Some("5".to_string()),
                    title: Some("Super Mario World".to_string()),
                    fetched_at_unix_seconds: 1,
                    basis: MatchBasis::TitleOnly,
                    state: RecordState::Suggested {
                        reason: "title only".to_string(),
                    },
                    fields: BTreeMap::from([(MetadataField::Description, "romm text".to_string())]),
                    assets: Vec::new(),
                },
            );
            Ok(())
        })
        .unwrap();
    let other_process = MetadataStore::new(fixture.root.path());
    let key = evidence.key.clone();
    let slow = Fake::new(Provider::TheGamesDb, GENRE, &[], move |_| {
        other_process
            .update(&key, |record| {
                record.set_manual_field(MetadataField::Developer, "My Dev", 150);
                record.confirm(Provider::Romm, 150)
            })
            .unwrap();
        ScrapeOutcome::Found(vec![candidate(
            MatchBasis::Hash,
            "Super Mario World",
            &[(MetadataField::Genre, "Platform")],
        )])
    });
    fixture
        .scraper(vec![&slow])
        .scrape_game(
            &evidence,
            &KnownFacts::default(),
            &fields_only(GENRE),
            100,
            None,
        )
        .unwrap();
    let record = fixture.store.load(&evidence.key).unwrap();
    assert_eq!(
        record.manual_fields[&MetadataField::Developer].value,
        "My Dev"
    );
    assert_eq!(
        record.providers[&Provider::Romm].state,
        RecordState::Confirmed {
            at_unix_seconds: 150
        }
    );
    assert_eq!(
        record.providers[&Provider::TheGamesDb].fields[&MetadataField::Genre],
        "Platform"
    );
    // One job at a time: a second long run is refused while one holds the lock.
    let job = crate::metadata_engine::EngineLock::try_job(fixture.root.path()).unwrap();
    assert!(crate::metadata_engine::EngineLock::try_job(fixture.root.path()).is_err());
    drop(job);
    crate::metadata_engine::EngineLock::try_job(fixture.root.path()).unwrap();
}

/// S3: two different provider records that both match the verified name by
/// title ("Tetris (USA)" and "Tetris (USA) (Tengen)" are both "Tetris").
#[test]
fn two_records_with_the_same_title_are_suggestions_not_an_acceptance() {
    let fixture = Fixture::new(&["thegamesdb"]);
    let tetris = |id: &str, genre: &'static str| ProviderCandidate {
        provider_game_id: Some(id.to_string()),
        ..candidate(
            MatchBasis::TitlePlatform,
            "Tetris",
            &[(MetadataField::Genre, genre)],
        )
    };
    let both = Fake::new(Provider::TheGamesDb, GENRE, &[], move |_| {
        ScrapeOutcome::Found(vec![tetris("100", "Nintendo's"), tetris("200", "Tengen's")])
    });
    let mut evidence = game("/games/tetris.nes");
    evidence.verified = Some(VerifiedName {
        name: "Tetris (USA) (Tengen)".to_string(),
        source: "No-Intro".to_string(),
    });
    let report = fixture
        .scraper(vec![&both])
        .scrape_game(
            &evidence,
            &KnownFacts::default(),
            &fields_only(GENRE),
            100,
            None,
        )
        .unwrap();
    assert!(matches!(
        &report.steps[0],
        (Provider::TheGamesDb, ProviderStep::Suggested { reason }) if reason.contains("more than one")
    ));
    assert!(fixture.resolved(&evidence).fields.is_empty());
    let record = fixture.store.load(&evidence.key).unwrap();
    assert!(!record.providers[&Provider::TheGamesDb].state.is_used());
    assert_eq!(suggestions(&record, evidence.verified.as_ref()).len(), 1);

    // One such record alone is still accepted.
    let fixture = Fixture::new(&["thegamesdb"]);
    let one = Fake::new(Provider::TheGamesDb, GENRE, &[], move |_| {
        ScrapeOutcome::Found(vec![ProviderCandidate {
            provider_game_id: Some("200".to_string()),
            ..candidate(
                MatchBasis::TitlePlatform,
                "Tetris",
                &[(MetadataField::Genre, "Tengen's")],
            )
        }])
    });
    fixture
        .scraper(vec![&one])
        .scrape_game(
            &evidence,
            &KnownFacts::default(),
            &fields_only(GENRE),
            100,
            None,
        )
        .unwrap();
    assert_eq!(
        fixture.resolved(&evidence).fields[&MetadataField::Genre].value,
        "Tengen's"
    );
}

/// R1: a wrong id from a hash lookup. Dismissing the result it led to drops
/// the id, and the same lookup cannot teach it again.
#[test]
fn a_dismissed_by_id_result_is_never_asked_for_by_that_id_again() {
    let mut fixture = Fixture::new(&["hasheous", "thegamesdb"]);
    // It claims a field too, so a refresh has a reason to repeat the lookup.
    let mut mapping = Fake::new(Provider::Hasheous, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![ProviderCandidate {
            provider_game_id: None,
            platform: None,
            provider_ids: BTreeMap::from([
                (Provider::TheGamesDb, "666".to_string()),
                (Provider::SteamGridDb, "777".to_string()),
            ]),
            ..candidate(MatchBasis::Hash, "Super Mario World", &[])
        }])
    });
    mapping.provider_ids = true;
    let by_id = Fake::new(Provider::TheGamesDb, GENRE, &[], |query| {
        match query.provider_ids.get(&Provider::TheGamesDb) {
            Some(id) => ScrapeOutcome::Found(vec![ProviderCandidate {
                provider_game_id: Some(id.clone()),
                ..candidate(
                    MatchBasis::ProviderIdFromHash,
                    "A Different Game",
                    &[(MetadataField::Genre, "Wrong")],
                )
            }]),
            None => ScrapeOutcome::NotFound,
        }
    });
    let evidence = game("/games/smw.sfc");
    let request = fields_only(GENRE);
    let known = KnownFacts::default();
    fixture
        .scraper(vec![&mapping, &by_id])
        .scrape_game(&evidence, &known, &request, 100, None)
        .unwrap();
    assert_eq!(
        fixture.resolved(&evidence).fields[&MetadataField::Genre].value,
        "Wrong"
    );
    assert!(by_id.calls.borrow()[0].contains("666"));

    fixture
        .store
        .update(&evidence.key, |record| {
            record.dismiss(Provider::TheGamesDb, 150)
        })
        .unwrap();
    let record = fixture.store.load(&evidence.key).unwrap();
    assert!(!record.provider_ids.contains_key(&Provider::TheGamesDb));
    assert_eq!(record.provider_ids[&Provider::SteamGridDb], "777");
    assert!(!record.may_learn_provider_id(Provider::TheGamesDb, "666"));

    // A normal run asks nobody again and uses nothing.
    fixture
        .scraper(vec![&mapping, &by_id])
        .scrape_game(&evidence, &known, &request, 200, None)
        .unwrap();
    assert_eq!((mapping.calls(), by_id.calls()), (1, 1));
    assert!(fixture.resolved(&evidence).fields.is_empty());

    // A refresh repeats the hash lookup, which offers the same id again.
    fixture.policy.mode = ScrapeMode::Refresh;
    fixture
        .scraper(vec![&mapping, &by_id])
        .scrape_game(&evidence, &known, &request, 300, None)
        .unwrap();
    assert_eq!((mapping.calls(), by_id.calls()), (2, 2));
    assert!(
        !by_id.calls.borrow()[1].contains("666"),
        "the provider must not be asked by the dismissed id"
    );
    let record = fixture.store.load(&evidence.key).unwrap();
    assert!(!record.provider_ids.contains_key(&Provider::TheGamesDb));
    assert!(!record.providers[&Provider::TheGamesDb].state.is_used());
    assert!(fixture.resolved(&evidence).fields.is_empty());

    // Dismissing the hash lookup itself drops every id it supplied.
    fixture
        .store
        .update(&evidence.key, |record| {
            record.dismiss(Provider::Hasheous, 400)
        })
        .unwrap();
    let record = fixture.store.load(&evidence.key).unwrap();
    assert!(record.provider_ids.is_empty());
    assert!(!record.may_learn_provider_id(Provider::SteamGridDb, "777"));
    fixture
        .scraper(vec![&mapping, &by_id])
        .scrape_game(&evidence, &known, &request, 500, None)
        .unwrap();
    assert!(
        fixture
            .store
            .load(&evidence.key)
            .unwrap()
            .provider_ids
            .is_empty()
    );
}

/// Codex thread 1: what a disabled provider supplied is not shown, so it
/// must still count as missing and the next provider must be asked.
#[test]
fn what_a_disabled_provider_supplied_still_counts_as_missing() {
    let mut fixture = Fixture::new(&["thegamesdb", "romm"]);
    let first = Fake::new(Provider::TheGamesDb, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![candidate(
            MatchBasis::Hash,
            "Super Mario World",
            &[(MetadataField::Genre, "tgdb genre")],
        )])
    });
    let second = Fake::new(Provider::Romm, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![candidate(
            MatchBasis::LinkedLibraryRecord,
            "Super Mario World",
            &[(MetadataField::Genre, "romm genre")],
        )])
    });
    let evidence = game("/games/smw.sfc");
    let request = fields_only(GENRE);
    let known = KnownFacts::default();
    let report = fixture
        .scraper(vec![&first, &second])
        .scrape_game(&evidence, &known, &request, 100, None)
        .unwrap();
    assert!(report.missing_fields.is_empty());
    assert_eq!((first.calls(), second.calls()), (1, 0));

    fixture.policy.disabled.insert(Provider::TheGamesDb);
    assert!(fixture.resolved(&evidence).fields.is_empty());
    let report = fixture
        .scraper(vec![&first, &second])
        .scrape_game(&evidence, &known, &request, 200, None)
        .unwrap();
    assert_eq!(
        (first.calls(), second.calls()),
        (1, 1),
        "the next provider is asked; the disabled one is not"
    );
    assert!(report.missing_fields.is_empty());
    assert_eq!(
        fixture.resolved(&evidence).fields[&MetadataField::Genre].value,
        "romm genre"
    );
}

/// Codex thread 2: a provider asked only for the logo answers only about the
/// logo; the cover it gave before must survive.
#[test]
fn a_refresh_for_one_kind_of_artwork_keeps_the_other_kinds() {
    let server = TestServer::start(|_| Response::ok(test_png(64)));
    let mut fixture = Fixture::new(&["steamgriddb"]);
    let origin = server.origin.clone();
    // Like SteamGridDB: answers only for the kinds it is asked for.
    let provider = Fake::new(Provider::SteamGridDb, &[], COVER_LOGO, move |query| {
        ScrapeOutcome::Found(vec![ProviderCandidate {
            provider_game_id: Some("5".to_string()),
            assets: query
                .want_assets
                .iter()
                .map(|kind| AssetReference {
                    kind: *kind,
                    url: format!("{origin}/{}.png", kind.slug()),
                    region: None,
                })
                .collect(),
            ..candidate(MatchBasis::ProviderIdFromHash, "Super Mario World", &[])
        }])
    });
    let evidence = game("/games/smw.sfc");
    let known = KnownFacts::default();
    let transport = UreqEngineTransport::new();
    let downloader =
        AssetDownloader::new(&fixture.assets, &transport).with_test_origin(&server.origin);
    let wanting = |kinds: &[AssetKind]| ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: kinds.to_vec(),
    };
    fixture
        .scraper(vec![&provider])
        .with_downloads(Some(&downloader), None)
        .scrape_game(&evidence, &known, &wanting(COVER), 100, None)
        .unwrap();
    let cover = fixture.resolved(&evidence).artwork[&AssetKind::CoverFront]
        .path
        .clone();

    fixture.policy.mode = ScrapeMode::Refresh;
    let report = fixture
        .scraper(vec![&provider])
        .with_downloads(Some(&downloader), None)
        .scrape_game(&evidence, &known, &wanting(COVER_LOGO), 200, None)
        .unwrap();
    assert_eq!(provider.calls(), 2);
    assert_eq!(report.downloaded, 1, "only the logo is fetched");
    let record = fixture.store.load(&evidence.key).unwrap();
    let kinds: BTreeSet<AssetKind> = record.providers[&Provider::SteamGridDb]
        .assets
        .iter()
        .map(|asset| asset.kind)
        .collect();
    assert_eq!(
        kinds,
        BTreeSet::from([AssetKind::CoverFront, AssetKind::Logo])
    );
    let resolved = fixture.resolved(&evidence);
    assert_eq!(resolved.artwork[&AssetKind::CoverFront].path, cover);
    assert!(resolved.artwork.contains_key(&AssetKind::Logo));
    assert!(report.missing_assets.is_empty());
}

/// Codex thread 3: a rate limit met while downloading a picture keeps the
/// provider's wait and pauses the provider for the rest of a bulk run.
#[test]
fn a_rate_limited_download_pauses_the_provider_for_the_rest_of_the_run() {
    let server = TestServer::start(|_| {
        let mut response = Response::status(429);
        response
            .headers
            .push(("Retry-After".to_string(), "120".to_string()));
        response
    });
    let fixture = Fixture::new(&["steamgriddb"]);
    let origin = server.origin.clone();
    let provider = Fake::new(Provider::SteamGridDb, &[], COVER, move |_| {
        ScrapeOutcome::Found(vec![ProviderCandidate {
            assets: vec![AssetReference {
                kind: AssetKind::CoverFront,
                url: format!("{origin}/cover.png"),
                region: None,
            }],
            ..candidate(MatchBasis::ProviderIdFromHash, "Any", &[])
        }])
    });
    let transport = UreqEngineTransport::new();
    let downloader =
        AssetDownloader::new(&fixture.assets, &transport).with_test_origin(&server.origin);
    let queue = DownloadQueue::new(fixture.root.path());
    let scraper = fixture
        .scraper(vec![&provider])
        .with_downloads(Some(&downloader), Some(&queue));
    let items: Vec<BulkItem> = (0..3)
        .map(|index| BulkItem {
            evidence: game(&format!("/games/{index}.sfc")),
            known: KnownFacts::default(),
        })
        .collect();
    let request = ScrapeRequest {
        want_fields: Vec::new(),
        want_assets: COVER.to_vec(),
    };
    let state = scraper
        .run_bulk(
            &items,
            &request,
            &bulk_job_path(fixture.root.path()),
            &|| 1_000,
            None,
            &mut |_| {},
        )
        .unwrap();
    assert!(state.finished);
    assert_eq!(server.paths().len(), 1, "one refused download, then none");
    assert_eq!(
        provider.calls(),
        1,
        "the paused provider is not asked again"
    );
    assert_eq!(state.queued, 1);
    let pending = queue.load().unwrap().pending;
    assert_eq!(pending.len(), 1);
    assert_eq!(
        pending[0].not_before_unix_seconds, 1_120,
        "the provider's own wait is kept"
    );

    // A stored record of the paused provider is queued, not requested.
    let report = scraper
        .scrape_game(&items[0].evidence, &items[0].known, &request, 1_010, None)
        .unwrap();
    assert_eq!(report.downloaded, 0);
    assert_eq!(server.paths().len(), 1);
}

/// The library of the batch tests: `count` games, each with a hash.
fn library(count: usize) -> Vec<GameEvidence> {
    (0..count)
        .map(|index| game(&format!("/games/{index:04}.sfc")))
        .collect()
}

/// Runs the next batch (or every batch) of `games` with `scraper`.
fn run_batches(
    scraper: &Scraper<'_>,
    fixture: &Fixture,
    games: &[GameEvidence],
    batch_size: usize,
    all_batches: bool,
    now: u64,
) -> super::batches::LibraryRunReport {
    let name = |game: &GameEvidence| game.key.as_str().to_string();
    let done = |game: &GameEvidence| {
        fixture
            .store
            .load(&game.key)
            .is_ok_and(|record| record.has_provider_answers())
    };
    let mut item = |game: &GameEvidence| BulkItem {
        evidence: game.clone(),
        known: KnownFacts::default(),
    };
    scraper
        .run_library(
            super::batches::LibraryRun {
                games,
                name: &name,
                done: &done,
                item: &mut item,
                selection: "all",
                batch_size,
                offset: 0,
                again: false,
                all_batches,
            },
            &fields_only(GENRE),
            fixture.root.path(),
            &|| now,
            None,
            &mut |_, _| {},
        )
        .unwrap()
}

fn genre_provider() -> Fake {
    Fake::new(Provider::TheGamesDb, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![candidate(
            MatchBasis::Hash,
            "Any",
            &[(MetadataField::Genre, "Platform")],
        )])
    })
}

fn asked_games(provider: &Fake) -> Vec<String> {
    provider
        .calls
        .borrow()
        .iter()
        .map(|call| call.split('|').next().unwrap().to_string())
        .collect()
}

/// Owner 2026-12-04: 200 games is the default batch, not a maximum, and a
/// larger library must still be practical.
#[test]
fn a_library_larger_than_a_batch_is_finished_batch_by_batch_without_asking_twice() {
    assert_eq!(super::batches::DEFAULT_BATCH_SIZE, 200);
    let games = library(450);

    // One batch per run: each later run continues after the last batch.
    let fixture = Fixture::new(&["thegamesdb"]);
    let provider = genre_provider();
    let scraper = fixture.scraper(vec![&provider]);
    let sizes: Vec<(usize, bool)> = (0..3)
        .map(|_| {
            let report = run_batches(&scraper, &fixture, &games, 200, false, 100);
            assert!(!report.stopped);
            (report.games, report.pass_complete)
        })
        .collect();
    assert_eq!(sizes, vec![(200, false), (200, false), (50, true)]);
    let asked = asked_games(&provider);
    assert_eq!(asked.len(), 450);
    assert_eq!(
        asked
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        450,
        "no game was asked about twice"
    );
    // Everything is done: a further run asks nobody.
    let report = run_batches(&scraper, &fixture, &games, 200, false, 100);
    assert_eq!((report.games, report.lookups), (0, 0));
    assert!(report.pass_complete);
    assert_eq!(provider.calls(), 450);

    // --all: the same library in one run, three batches.
    let fixture = Fixture::new(&["thegamesdb"]);
    let provider = genre_provider();
    let scraper = fixture.scraper(vec![&provider]);
    let report = run_batches(&scraper, &fixture, &games, 200, true, 100);
    assert_eq!(
        (report.batches, report.games, report.lookups),
        (3, 450, 450)
    );
    assert!(report.pass_complete);
    assert_eq!(
        asked_games(&provider)
            .iter()
            .collect::<std::collections::BTreeSet<_>>()
            .len(),
        450
    );
}

#[test]
fn a_rate_limit_pause_holds_across_the_batch_boundary_and_into_the_next_run() {
    let games = library(450);
    let fixture = Fixture::new(&["thegamesdb"]);
    let provider = Fake::new(Provider::TheGamesDb, GENRE, &[], {
        let mut answered = 0;
        move |_| {
            answered += 1;
            if answered == 150 {
                ScrapeOutcome::RateLimited {
                    retry_after_seconds: Some(3_600),
                    detail: "slow down".to_string(),
                }
            } else {
                ScrapeOutcome::Found(vec![candidate(
                    MatchBasis::Hash,
                    "Any",
                    &[(MetadataField::Genre, "Platform")],
                )])
            }
        }
    });

    // Run 1, --all: limited at game 150 of batch 1; the rest of batch 1
    // and all of batches 2 and 3 do not ask the paused provider.
    let scraper = fixture
        .scraper(vec![&provider])
        .with_saved_pauses(fixture.root.path())
        .unwrap();
    let report = run_batches(&scraper, &fixture, &games, 200, true, 1_000);
    assert_eq!(report.batches, 3);
    assert_eq!(provider.calls(), 150, "paused across both batch boundaries");
    assert_eq!(
        scraper.paused_until(Provider::TheGamesDb, 1_000),
        Some(4_600),
        "the provider's own wait is kept"
    );

    // Run 2, a new scraper before the wait is over: the saved pause holds.
    let scraper = fixture
        .scraper(vec![&provider])
        .with_saved_pauses(fixture.root.path())
        .unwrap();
    let report = run_batches(&scraper, &fixture, &games, 200, false, 2_000);
    assert_eq!(
        report.games, 200,
        "the next pass reaches the games without a result"
    );
    assert_eq!(provider.calls(), 150, "nobody asked while paused");

    // Run 3, after the wait: the games still without a result are asked,
    // each once; the 149 answered games are never asked again.
    let scraper = fixture
        .scraper(vec![&provider])
        .with_saved_pauses(fixture.root.path())
        .unwrap();
    assert_eq!(scraper.paused_until(Provider::TheGamesDb, 4_601), None);
    let report = run_batches(&scraper, &fixture, &games, 200, true, 4_601);
    assert!(report.pass_complete);
    let asked = asked_games(&provider);
    assert_eq!(asked.len(), 150 + 301);
    let mut counts = std::collections::BTreeMap::<&str, usize>::new();
    for key in &asked {
        *counts.entry(key.as_str()).or_default() += 1;
    }
    let twice: Vec<&&str> = counts
        .iter()
        .filter(|(_, count)| **count > 1)
        .map(|(key, _)| key)
        .collect();
    assert_eq!(
        twice.len(),
        1,
        "only the game that met the rate limit is asked again"
    );
    assert_eq!(counts.len(), 450);
}

/// Owner demo (Codex thread on #762): a game corrected by hand before it
/// was identified keeps every choice once identification supplies a SHA-1,
/// and a second run changes nothing.
#[test]
fn a_corrected_game_keeps_every_choice_after_it_gains_a_hash() {
    let fixture = Fixture::new(&["thegamesdb", "steamgriddb"]);
    let file = Path::new("/games/Unidentified Game.sfc");
    let picture = fixture.root.path().join("my-cover.png");
    std::fs::write(&picture, test_png(16)).unwrap();

    // Before identification the game is keyed by its path.
    let path_key = GameKey::from_path(file);
    fixture
        .store
        .update(&path_key, |record| {
            record.set_manual_field(MetadataField::Title, "My Own Title", 1);
            record.set_manual_asset(AssetKind::CoverFront, &picture, 1);
            for (provider, id) in [(Provider::TheGamesDb, "7"), (Provider::SteamGridDb, "8")] {
                record.put_provider_record(
                    provider,
                    ProviderRecord {
                        provider_game_id: Some(id.to_string()),
                        title: Some("Guess".to_string()),
                        fetched_at_unix_seconds: 1,
                        basis: MatchBasis::TitlePlatform,
                        state: RecordState::Suggested {
                            reason: "title".to_string(),
                        },
                        fields: BTreeMap::from([(MetadataField::Genre, "Puzzle".to_string())]),
                        assets: Vec::new(),
                    },
                );
            }
            record.dismiss(Provider::TheGamesDb, 2)?;
            record.confirm(Provider::SteamGridDb, 2)
        })
        .unwrap();

    // Identification supplies a SHA-1: the game's key changes.
    let mut evidence = game("/games/Unidentified Game.sfc");
    evidence.key = GameKey::from_sha1(evidence.sha1.as_deref().unwrap()).unwrap();
    evidence.local_path = Some(file.to_path_buf());
    let scraper = fixture.scraper(Vec::new());
    let nothing_wanted = fields_only(&[]);
    scraper
        .scrape_game(&evidence, &KnownFacts::default(), &nothing_wanted, 10, None)
        .unwrap();

    let record = fixture.store.load(&evidence.key).unwrap();
    assert_eq!(
        record.manual_fields[&MetadataField::Title].value,
        "My Own Title"
    );
    assert_eq!(record.manual_assets[&AssetKind::CoverFront].path, picture);
    assert!(matches!(
        record.providers[&Provider::TheGamesDb].state,
        RecordState::Dismissed { .. }
    ));
    assert!(matches!(
        record.providers[&Provider::SteamGridDb].state,
        RecordState::Confirmed { .. }
    ));
    assert_eq!(record.conflict_count(), 0);
    let resolved = fixture.resolved(&evidence);
    assert_eq!(resolved.fields[&MetadataField::Title].value, "My Own Title");
    assert_eq!(resolved.artwork[&AssetKind::CoverFront].path, picture);
    assert!(!fixture.store.record_path(&path_key).exists());

    // A second run changes nothing on disk.
    let snapshot = |root: &Path| {
        let mut files: Vec<(std::path::PathBuf, Vec<u8>)> = Vec::new();
        let mut folders = vec![root.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(&folder).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    folders.push(path);
                } else if path.extension().and_then(|e| e.to_str()) != Some("lock") {
                    files.push((path.clone(), std::fs::read(&path).unwrap()));
                }
            }
        }
        files.sort();
        files
    };
    let before = snapshot(fixture.root.path());
    scraper
        .scrape_game(&evidence, &KnownFacts::default(), &nothing_wanted, 20, None)
        .unwrap();
    assert_eq!(snapshot(fixture.root.path()), before);
}

/// Nothing about a linked game whose real file is outside the game folders
/// is sent to a provider; once its link is authorised it is looked up like
/// any other game.
#[test]
fn a_linked_game_outside_the_game_folders_is_not_asked_about_until_authorised() {
    use crate::scan_links::OnlineLinkGrants;
    let fixture = Fixture::new(&["thegamesdb"]);
    let provider = Fake::new(Provider::TheGamesDb, GENRE, &[], |_| {
        ScrapeOutcome::NotFound
    });
    let scraper = fixture.scraper(vec![&provider]);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    std::fs::create_dir_all(root.join("library")).unwrap();
    std::fs::create_dir_all(root.join("elsewhere")).unwrap();
    std::fs::write(root.join("elsewhere/game.sfc"), b"rom").unwrap();
    let link = root.join("library/game.sfc");
    std::os::unix::fs::symlink(root.join("elsewhere/game.sfc"), &link).unwrap();
    let mut evidence = game(link.to_str().unwrap());
    evidence.local_path = Some(link.clone());
    let scrape = || {
        scraper
            .scrape_game(
                &evidence,
                &KnownFacts::default(),
                &fields_only(GENRE),
                100,
                None,
            )
            .unwrap()
    };

    crate::scan_links::set_test_grants(Some(OnlineLinkGrants::default()));
    let report = scrape();
    assert!(matches!(
        report.steps[0].1,
        ProviderStep::NotApplicable { .. }
    ));
    assert_eq!(provider.calls(), 0, "a provider was asked about the game");

    let mut grants = OnlineLinkGrants::default();
    grants.authorise(&link).unwrap();
    crate::scan_links::set_test_grants(Some(grants));
    let report = scrape();
    crate::scan_links::set_test_grants(None);
    assert_eq!(report.steps[0].1, ProviderStep::NotFound);
    assert_eq!(provider.calls(), 1);
}

fn igdb_record(id: &str, title: &str) -> ProviderCandidate {
    ProviderCandidate {
        provider_game_id: Some(id.to_string()),
        ..candidate(
            MatchBasis::TitlePlatform,
            title,
            &[(MetadataField::Genre, "Platform")],
        )
    }
}

fn scrape_genre(fixture: &Fixture, provider: &Fake, evidence: &GameEvidence) -> ScrapeReport {
    fixture
        .scraper(vec![provider])
        .scrape_game(
            evidence,
            &KnownFacts::default(),
            &fields_only(GENRE),
            100,
            None,
        )
        .unwrap()
}

#[test]
fn one_exact_igdb_title_and_platform_is_used_without_verifying_the_game() {
    let fixture = Fixture::new(&["igdb"]);
    let igdb = Fake::new(Provider::Igdb, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![
            igdb_record("2", "Super Mario World 2"),
            igdb_record("1", "Super Mario World"),
        ])
    });
    let evidence = game("/games/smw.sfc");
    scrape_genre(&fixture, &igdb, &evidence);
    let record = fixture.store.load(&evidence.key).unwrap();
    assert!(record.providers[&Provider::Igdb].state.is_used());
    let resolved = fixture.resolved(&evidence);
    assert_eq!(resolved.fields[&MetadataField::Genre].value, "Platform");
    // The match is the provider's record only: it names nothing and verifies
    // nothing.
    assert!(!resolved.fields.contains_key(&MetadataField::Title));
    assert!(!resolved.fields.contains_key(&MetadataField::Platform));
    assert!(evidence.verified.is_none());
}

#[test]
fn two_igdb_records_of_one_title_are_held_for_an_unverified_game() {
    let fixture = Fixture::new(&["igdb"]);
    let igdb = Fake::new(Provider::Igdb, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![
            igdb_record("1", "Super Mario World"),
            igdb_record("2", "Super Mario World"),
        ])
    });
    let evidence = game("/games/smw.sfc");
    scrape_genre(&fixture, &igdb, &evidence);
    let record = fixture.store.load(&evidence.key).unwrap();
    assert!(!record.providers[&Provider::Igdb].state.is_used());
}

#[test]
fn a_steamgriddb_title_is_used_only_when_it_is_the_games_own() {
    for (title, used) in [("Super Mario World", true), ("Super Mario World 2", false)] {
        let fixture = Fixture::new(&["steamgriddb"]);
        let grid = Fake::new(Provider::SteamGridDb, GENRE, &[], move |_| {
            ScrapeOutcome::Found(vec![ProviderCandidate {
                platform: None,
                ..candidate(MatchBasis::TitleOnly, title, &[])
            }])
        });
        let evidence = game("/games/smw.sfc");
        scrape_genre(&fixture, &grid, &evidence);
        let record = fixture.store.load(&evidence.key).unwrap();
        assert_eq!(
            record.providers[&Provider::SteamGridDb].state.is_used(),
            used,
            "{title}"
        );
    }
}

#[test]
fn a_match_held_by_an_earlier_version_is_asked_about_once_more() {
    let fixture = Fixture::new(&["igdb"]);
    let evidence = game("/games/smw.sfc");
    let mut record = fixture.store.load(&evidence.key).unwrap();
    record.put_provider_record(
        Provider::Igdb,
        ProviderRecord {
            provider_game_id: Some("1".to_string()),
            title: Some("Super Mario World".to_string()),
            fetched_at_unix_seconds: 1,
            basis: MatchBasis::TitlePlatform,
            state: RecordState::Suggested {
                reason: HELD_BEFORE_AUTOMATIC[0].to_string(),
            },
            fields: Default::default(),
            assets: Vec::new(),
        },
    );
    fixture.store.save_merged(&mut record).unwrap();
    let igdb = Fake::new(Provider::Igdb, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![
            igdb_record("1", "Super Mario World"),
            igdb_record("2", "Super Mario World"),
        ])
    });
    scrape_genre(&fixture, &igdb, &evidence);
    scrape_genre(&fixture, &igdb, &evidence);
    assert_eq!(igdb.calls(), 1);
}

#[test]
fn a_held_file_name_match_is_used_once_the_name_may_be_used() {
    let fixture = Fixture::new(&["libretro-thumbnails"]);
    let libretro = Fake::new(Provider::LibretroThumbnails, GENRE, &[], |_| {
        ScrapeOutcome::Found(vec![ProviderCandidate {
            title: None,
            ..candidate(MatchBasis::VerifiedNamePlatform, "", &[])
        }])
    });
    let mut evidence = game("/games/smw.sfc");
    scrape_genre(&fixture, &libretro, &evidence);
    let used = |fixture: &Fixture, evidence: &GameEvidence| {
        fixture.store.load(&evidence.key).unwrap().providers[&Provider::LibretroThumbnails]
            .state
            .is_used()
    };
    assert!(!used(&fixture, &evidence));
    // Still not verified and not asked for: it stays held, without a lookup.
    scrape_genre(&fixture, &libretro, &evidence);
    assert_eq!(libretro.calls(), 1);
    evidence.verified = Some(VerifiedName {
        name: "Super Mario World (USA)".to_string(),
        source: "No-Intro".to_string(),
    });
    scrape_genre(&fixture, &libretro, &evidence);
    assert!(used(&fixture, &evidence));
    assert_eq!(libretro.calls(), 2);
}

#[test]
fn verification_uses_a_held_name_match_from_the_stored_answer_without_asking() {
    let fixture = Fixture::new(&["libretro-thumbnails"]);
    let libretro = Fake::new(Provider::LibretroThumbnails, GENRE, &[], |_| {
        ScrapeOutcome::NotFound
    });
    let mut evidence = game("/games/smw.sfc");
    let mut record = fixture.store.load(&evidence.key).unwrap();
    record.put_provider_record(
        Provider::LibretroThumbnails,
        ProviderRecord {
            provider_game_id: Some("System/Super Mario World (USA)".to_string()),
            title: None,
            fetched_at_unix_seconds: 1,
            basis: MatchBasis::VerifiedNamePlatform,
            state: RecordState::Suggested {
                reason: HELD_FILE_NAME.to_string(),
            },
            fields: Default::default(),
            assets: Vec::new(),
        },
    );
    record.not_found.insert(Provider::Igdb, 1);
    fixture.store.save_merged(&mut record).unwrap();
    assert!(!needs_another_look(&record, &evidence));
    evidence.verified = Some(VerifiedName {
        name: "Super Mario World (USA)".to_string(),
        source: "No-Intro".to_string(),
    });
    assert!(needs_another_look(&record, &evidence));
    scrape_genre(&fixture, &libretro, &evidence);
    let after = fixture.store.load(&evidence.key).unwrap();
    assert!(
        after.providers[&Provider::LibretroThumbnails]
            .state
            .is_used()
    );
    assert!(after.not_found.is_empty(), "the old not-found is stale");
    assert_eq!(libretro.calls(), 0);
    assert!(!needs_another_look(&after, &evidence));
}
