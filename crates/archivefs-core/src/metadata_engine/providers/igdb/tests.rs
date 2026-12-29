use super::super::super::evidence::{GameEvidence, GameKey, VerifiedName};
use super::super::super::http::HttpRequest;
use super::*;
use std::collections::VecDeque;
use std::path::Path;

// Not real credentials: plain test words in the shape the key file holds.
const TEST_KEY: &str = "notarealclientid:notarealsecret";

const GAMES: &str = r#"[
  {"id": 1070, "name": "Super Mario World", "summary": "Mario rides a dinosaur.",
   "first_release_date": 659145600, "platforms": [19],
   "cover": {"id": 1, "image_id": "co1abc"},
   "screenshots": [{"image_id": "sc1"}, {"image_id": "../evil"}, {"image_id": "sc3"}],
   "artworks": [{"image_id": "ar1"}],
   "genres": [{"name": "Platform"}, {"name": "Adventure"}],
   "involved_companies": [
     {"developer": true, "publisher": false, "company": {"name": "Nintendo EAD"}},
     {"developer": false, "publisher": true, "company": {"name": "Nintendo"}}]}
]"#;

#[derive(Clone)]
struct Seen {
    url: String,
    body: String,
    headers: Vec<(String, String)>,
    bearer: Option<String>,
}

/// An in-memory transport: answers in order and remembers what it was asked.
struct Fake {
    answers: RefCell<VecDeque<(u16, String)>>,
    seen: RefCell<Vec<Seen>>,
    /// Every request fails as a broken connection would.
    broken: bool,
}

impl Fake {
    fn new(answers: &[(u16, &str)]) -> Self {
        Self {
            answers: RefCell::new(answers.iter().map(|(s, b)| (*s, b.to_string())).collect()),
            seen: RefCell::new(Vec::new()),
            broken: false,
        }
    }

    fn broken() -> Self {
        Self {
            broken: true,
            ..Self::new(&[])
        }
    }
}

impl EngineTransport for Fake {
    fn get(&self, _request: &HttpRequest<'_>) -> Result<HttpReply, String> {
        Err("IGDB is never asked with a GET".to_string())
    }

    fn post(&self, request: &HttpPostRequest<'_>) -> Result<HttpReply, String> {
        self.seen.borrow_mut().push(Seen {
            url: request.url.to_string(),
            body: String::from_utf8_lossy(request.body).into_owned(),
            headers: request
                .headers
                .iter()
                .map(|(n, v)| (n.to_string(), v.to_string()))
                .collect(),
            bearer: request.bearer.map(str::to_string),
        });
        if self.broken {
            return Err("the connection failed".to_string());
        }
        let (status, body) = self
            .answers
            .borrow_mut()
            .pop_front()
            .expect("an unexpected extra request");
        Ok(HttpReply {
            status,
            retry_after_seconds: None,
            validator: None,
            content_range_start: None,
            body: Box::new(std::io::Cursor::new(body.into_bytes())),
        })
    }
}

fn token(expires_in: u64) -> String {
    format!(
        r#"{{"access_token":"fake-app-token","expires_in":{expires_in},"token_type":"bearer"}}"#
    )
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

fn ask(provider: &Igdb<'_>, ids: &BTreeMap<Provider, String>, now: u64) -> ScrapeOutcome {
    let evidence = evidence();
    provider.lookup(
        &ScrapeQuery {
            evidence: &evidence,
            provider_ids: ids,
            want_fields: FIELDS,
            want_assets: ASSETS,
        },
        now,
    )
}

fn igdb(fake: &Fake) -> Igdb<'_> {
    Igdb::new(fake, ProviderKey::parse(TEST_KEY))
        .with_bases("http://127.0.0.1/v4", "http://127.0.0.1/token")
}

#[test]
fn a_search_signs_in_once_and_returns_fields_and_approved_pictures() {
    let fake = Fake::new(&[(200, &token(3_600)), (200, GAMES), (200, GAMES)]);
    let provider = igdb(&fake);
    let none = BTreeMap::new();
    let ScrapeOutcome::Found(found) = ask(&provider, &none, 1_000) else {
        panic!("expected the game");
    };
    let game = &found[0];
    assert_eq!(game.basis, Some(MatchBasis::TitlePlatform));
    assert_eq!(game.provider_game_id.as_deref(), Some("1070"));
    assert_eq!(game.platform.as_deref(), Some("SNES"));
    assert_eq!(
        game.fields[&MetadataField::Description],
        "Mario rides a dinosaur."
    );
    assert_eq!(game.fields[&MetadataField::ReleaseDate], "1990-11-21");
    assert_eq!(game.fields[&MetadataField::Genre], "Platform, Adventure");
    assert_eq!(game.fields[&MetadataField::Developer], "Nintendo EAD");
    assert_eq!(game.fields[&MetadataField::Publisher], "Nintendo");
    let urls: Vec<&str> = game.assets.iter().map(|a| a.url.as_str()).collect();
    assert_eq!(
        urls,
        [
            "https://images.igdb.com/igdb/image/upload/t_cover_big/co1abc.jpg",
            "https://images.igdb.com/igdb/image/upload/t_screenshot_big/sc1.jpg",
            "https://images.igdb.com/igdb/image/upload/t_screenshot_big/sc3.jpg",
            "https://images.igdb.com/igdb/image/upload/t_1080p/ar1.jpg",
        ],
        "the picture id with a path in it is dropped"
    );
    // A second lookup uses the same token: no second sign-in.
    let _ = ask(&provider, &none, 1_100);
    let seen = fake.seen.borrow();
    assert_eq!(seen.len(), 3, "one sign-in and two queries");
    assert_eq!(seen[0].url, "http://127.0.0.1/token");
    assert!(seen[0].body.contains("grant_type=client_credentials"));
    assert_eq!(seen[1].bearer.as_deref(), Some("fake-app-token"));
    assert!(
        seen[1]
            .headers
            .iter()
            .any(|(n, v)| n == "Client-ID" && v == "notarealclientid")
    );
    assert!(
        seen[1].body.starts_with("search \"Super Mario World"),
        "{}",
        seen[1].body
    );
    assert!(
        seen[1].body.contains("where platforms = (19)"),
        "{}",
        seen[1].body
    );
    // The secret is only ever in the sign-in's body, never in an address.
    assert!(seen.iter().all(|s| !s.url.contains("notarealsecret")));
    assert!(seen[1..].iter().all(|s| !s.body.contains("notarealsecret")));
}

#[test]
fn a_token_close_to_expiring_is_renewed_before_it_is_used() {
    let fake = Fake::new(&[
        (200, &token(3_600)),
        (200, GAMES),
        (200, &token(3_600)),
        (200, GAMES),
    ]);
    let provider = igdb(&fake);
    let none = BTreeMap::new();
    let _ = ask(&provider, &none, 1_000);
    // Valid until 4_600; within the renewal margin at 4_400.
    let _ = ask(&provider, &none, 4_400);
    let seen = fake.seen.borrow();
    assert_eq!(seen.len(), 4);
    assert_eq!(seen[2].url, "http://127.0.0.1/token", "renewed first");
}

#[test]
fn a_game_id_from_another_provider_is_asked_by_id() {
    let fake = Fake::new(&[(200, &token(3_600)), (200, GAMES)]);
    let provider = igdb(&fake);
    let ids = BTreeMap::from([(Provider::Igdb, "1070".to_string())]);
    let ScrapeOutcome::Found(found) = ask(&provider, &ids, 1_000) else {
        panic!("expected the game");
    };
    assert_eq!(found[0].basis, Some(MatchBasis::ProviderIdFromHash));
    assert!(fake.seen.borrow()[1].body.contains("where id = 1070;"));
    // A hostile id never reaches the query.
    let fake = Fake::new(&[(200, &token(3_600)), (200, "[]")]);
    let provider = igdb(&fake);
    let ids = BTreeMap::from([(Provider::Igdb, "1; drop".to_string())]);
    assert_eq!(ask(&provider, &ids, 1_000), ScrapeOutcome::NotFound);
    assert!(fake.seen.borrow()[1].body.starts_with("search "));
}

#[test]
fn no_key_or_a_malformed_key_makes_no_request_and_says_how_to_fix_it() {
    let fake = Fake::new(&[]);
    let provider = Igdb::new(&fake, Err("no IGDB key file is set".to_string()));
    let outcome = ask(&provider, &BTreeMap::new(), 1_000);
    assert!(
        matches!(outcome, ScrapeOutcome::NotConfigured { .. }),
        "{outcome:?}"
    );
    let provider = Igdb::new(&fake, ProviderKey::parse("onlyonepart"));
    let ScrapeOutcome::NotConfigured { detail } = ask(&provider, &BTreeMap::new(), 1_000) else {
        panic!("a one-part key is not usable");
    };
    assert!(detail.contains("client-id:client-secret"), "{detail}");
    assert!(!detail.contains("onlyonepart"), "never echoes the key");
    assert!(fake.seen.borrow().is_empty());
}

#[test]
fn refusals_are_told_apart_and_never_carry_a_credential() {
    // Twitch refuses the sign-in.
    let fake = Fake::new(&[(400, r#"{"message":"invalid client secret"}"#)]);
    let provider = igdb(&fake);
    let outcome = ask(&provider, &BTreeMap::new(), 1_000);
    let ScrapeOutcome::NotConfigured { detail } = &outcome else {
        panic!("{outcome:?}");
    };
    assert!(!detail.contains("notarealsecret") && !detail.contains("notarealclientid"));
    // Too many requests: paused, not an error.
    let fake = Fake::new(&[(200, &token(3_600)), (429, "")]);
    let provider = igdb(&fake);
    let outcome = ask(&provider, &BTreeMap::new(), 1_000);
    assert!(
        matches!(
            outcome,
            ScrapeOutcome::RateLimited {
                retry_after_seconds: Some(_),
                ..
            }
        ),
        "{outcome:?}"
    );
    // A refused token is forgotten, so the next lookup signs in again.
    let fake = Fake::new(&[
        (200, &token(3_600)),
        (401, ""),
        (200, &token(3_600)),
        (200, "[]"),
    ]);
    let provider = igdb(&fake);
    let first = ask(&provider, &BTreeMap::new(), 1_000);
    assert!(
        matches!(first, ScrapeOutcome::NotConfigured { .. }),
        "{first:?}"
    );
    assert_eq!(
        ask(&provider, &BTreeMap::new(), 1_001),
        ScrapeOutcome::NotFound
    );
    assert_eq!(fake.seen.borrow().len(), 4);
    // A query the service refuses is not blamed on the credentials.
    let fake = Fake::new(&[(200, &token(3_600)), (400, "")]);
    let provider = igdb(&fake);
    let outcome = ask(&provider, &BTreeMap::new(), 1_000);
    assert!(
        matches!(outcome, ScrapeOutcome::Unavailable { .. }),
        "{outcome:?}"
    );
}

#[test]
fn a_title_with_quotes_cannot_break_the_query_and_dates_are_calendar_dates() {
    assert_eq!(quoted("Say \"Hi\" \\ there"), "\"Say  Hi    there\"");
    assert_eq!(date_of(0), "1970-01-01");
    assert_eq!(date_of(659_145_600), "1990-11-21");
    assert_eq!(date_of(951_782_400), "2000-02-29");
    assert_eq!(date_of(-86_400), "1969-12-31");
}

#[test]
fn igdb_data_is_credited_and_is_not_passed_on_to_other_programs() {
    assert!(!may_export());
    assert!(!Provider::Igdb.may_export());
    assert!(CREDIT.contains("IGDB"));
}

#[test]
fn neither_the_secret_nor_the_token_is_in_any_text_the_provider_can_produce() {
    // Every way a lookup can fail, asked with a token that was handed out.
    let transport_fails = Fake::broken();
    let cases: Vec<Fake> = vec![
        // sign-in refused
        Fake::new(&[(400, r#"{"message":"invalid client secret notarealsecret"}"#)]),
        Fake::new(&[(401, "notarealsecret")]),
        // an answer that is not what was expected, after sign-in
        Fake::new(&[(200, &token(3_600)), (200, "not json fake-app-token")]),
        // the token is refused on a query (expired or revoked)
        Fake::new(&[(200, &token(3_600)), (401, "fake-app-token")]),
        // too many requests, a server error, a refused query
        Fake::new(&[(200, &token(3_600)), (429, "")]),
        Fake::new(&[(200, &token(3_600)), (500, "fake-app-token")]),
        Fake::new(&[(200, &token(3_600)), (400, "notarealsecret")]),
        // a sign-in answer without a token
        Fake::new(&[(200, r#"{"expires_in": 5}"#)]),
    ];
    for fake in cases.iter().chain([&transport_fails]) {
        let provider = igdb(fake);
        let outcome = ask(&provider, &BTreeMap::new(), 1_000);
        let text = format!("{outcome:?}");
        for secret in ["notarealsecret", "fake-app-token", "notarealclientid"] {
            assert!(!text.contains(secret), "{secret} appeared in {text}");
        }
    }
    // Neither is ever shown by the provider's own debug-like surfaces.
    let key = ProviderKey::parse(TEST_KEY).unwrap();
    assert!(!format!("{key:?}").contains("notarealsecret"));
}

#[test]
fn the_connection_test_signs_in_and_asks_one_tiny_query() {
    let fake = Fake::new(&[
        (
            200,
            r#"{"access_token":"not-a-real-token","expires_in":5000}"#,
        ),
        (200, "[]"),
    ]);
    let igdb = Igdb::new(&fake, ProviderKey::parse(TEST_KEY));
    assert!(igdb.check_key(100).is_ok());
    assert_eq!(fake.seen.borrow()[1].body, "fields name; limit 1;");

    let refused = Fake::new(&[(400, "{}")]);
    let igdb = Igdb::new(&refused, ProviderKey::parse(TEST_KEY));
    let Err(ScrapeOutcome::NotConfigured { detail }) = igdb.check_key(100) else {
        panic!("a refused sign-in is a configuration problem");
    };
    assert!(!detail.contains("notarealsecret"), "{detail}");
    assert_eq!(refused.seen.borrow().len(), 1);
}
