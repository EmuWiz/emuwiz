//! SteamGridDB artwork (cover, background, logo, icon), with the user's own key.
//!
//! SteamGridDB knows games by name only and cannot tell platforms apart, so
//! a name search is never more than a suggestion. The one proven route is a
//! SteamGridDB game id that Hasheous mapped from the file's hash.
//!
//! Artwork is community-made. Only still images are requested, with the
//! provider's own adult and humour filters set to exclude both.

use std::collections::BTreeMap;

use serde::Deserialize;

use super::super::assets::approved_hosts;
use super::super::evidence::{MatchBasis, title_key};
use super::super::http::{EngineTransport, HttpRequest, MAX_JSON_BYTES, approved_https_url};
use super::super::keys::ProviderKey;
use super::super::provider::{
    AssetReference, Capabilities, ProviderCandidate, ScrapeOutcome, ScrapeProvider, ScrapeQuery,
};
use crate::metadata_aggregation::{AssetKind, Provider};

pub const API_BASE: &str = "https://www.steamgriddb.com/api/v2";

/// Shown wherever providers are credited.
pub const CREDIT: &str = "Artwork from SteamGridDB (steamgriddb.com), made by its community. \
                          Shown inside EmuWiz only; not exported to other programs.";

const ASSETS: &[AssetKind] = &[
    AssetKind::CoverFront,
    AssetKind::HeroBackground,
    AssetKind::Logo,
    AssetKind::Icon,
];

/// Still pictures only, with the provider's adult and humour filters on.
const FILTERS: [(&str, &str); 3] = [("types", "static"), ("nsfw", "false"), ("humor", "false")];

fn endpoint(kind: AssetKind) -> Option<&'static str> {
    match kind {
        AssetKind::CoverFront => Some("grids"),
        AssetKind::HeroBackground => Some("heroes"),
        AssetKind::Logo => Some("logos"),
        AssetKind::Icon => Some("icons"),
        _ => None,
    }
}

#[derive(Debug, Default, Deserialize)]
struct Envelope<T> {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    data: Option<T>,
}

#[derive(Debug, Default, Deserialize)]
struct Game {
    id: u64,
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct Picture {
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    thumb: Option<String>,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
    /// One word or a list of words: the public client library says a list,
    /// which is not verified against a real answer, so either is read.
    #[serde(default)]
    style: serde_json::Value,
}

impl Picture {
    fn is_styled(&self, style: &str) -> bool {
        match &self.style {
            serde_json::Value::String(one) => one == style,
            serde_json::Value::Array(many) => many.iter().any(|one| one == style),
            _ => false,
        }
    }

    /// How far down this picture goes as `kind`; lower is better. Pictures
    /// of equal rank keep the provider's own order, best scored first.
    fn rank(&self, kind: AssetKind) -> (u8, u8) {
        match kind {
            // A box stands upright; a wide banner does only if nothing else.
            AssetKind::CoverFront => {
                let shape = match (self.width, self.height) {
                    (Some(width), Some(height)) if height > width => 0,
                    (Some(width), Some(height)) if height == width => 1,
                    (Some(_), Some(_)) => 2,
                    _ => 1,
                };
                (shape, u8::from(self.is_styled("blurred")))
            }
            // The publisher's own logo or icon before a fan's.
            AssetKind::Logo | AssetKind::Icon => (u8::from(!self.is_styled("official")), 0),
            _ => (0, 0),
        }
    }
}

/// Icons also come as Windows `.ico` files, which the artwork cache does not
/// take: only addresses naming a picture it does are offered.
fn is_still_picture(url: &str) -> bool {
    let path = url.split(['?', '#']).next().unwrap_or_default();
    let lower = path.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".webp"]
        .iter()
        .any(|end| lower.ends_with(end))
}

/// How many pictures of one kind are offered for the person to choose from.
/// Each preview is a request of its own.
pub const MAX_CHOICES: usize = 8;

/// One picture the person can choose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Choice {
    pub url: String,
    /// A small version to look at; the picture itself when there is none.
    pub preview: String,
}

fn approved_picture(url: &str) -> bool {
    approved_https_url(url, approved_hosts(Provider::SteamGridDb)).is_ok() && is_still_picture(url)
}

/// The host of the pictures, when there are pictures and every one of them is
/// somewhere EmuWiz does not allow. A host name only, never a whole address.
fn refused_host(pictures: &[Picture]) -> Option<String> {
    let mut urls = pictures
        .iter()
        .filter_map(|picture| picture.url.as_deref())
        .filter(|url| is_still_picture(url))
        .peekable();
    urls.peek()?;
    let allowed = approved_hosts(Provider::SteamGridDb);
    let mut refused = None;
    for url in urls {
        if approved_https_url(url, allowed).is_ok() {
            return None;
        }
        refused = refused.or_else(|| {
            url::Url::parse(url)
                .ok()
                .and_then(|url| url.host_str().map(|host| host.chars().take(80).collect()))
        });
    }
    refused.or_else(|| Some("an unreadable address".to_string()))
}

pub struct SteamGridDb<'a> {
    transport: &'a dyn EngineTransport,
    key: Result<ProviderKey, String>,
    base: String,
}

impl<'a> SteamGridDb<'a> {
    pub fn new(transport: &'a dyn EngineTransport, key: Result<ProviderKey, String>) -> Self {
        Self {
            transport,
            key,
            base: API_BASE.to_string(),
        }
    }

    /// Tests only: talk to a local test server instead of the real API.
    #[cfg(test)]
    pub(crate) fn with_base(mut self, base: &str) -> Self {
        self.base = base.to_string();
        self
    }

    fn get<T: serde::de::DeserializeOwned + Default>(
        &self,
        key: &ProviderKey,
        segments: &[&str],
        parameters: &[(&str, &str)],
    ) -> Result<Option<T>, ScrapeOutcome> {
        let unavailable = |detail: String| ScrapeOutcome::Unavailable {
            detail: format!("SteamGridDB: {detail}"),
        };
        let mut url = url::Url::parse(&self.base)
            .map_err(|_| unavailable("the request could not be built".to_string()))?;
        url.path_segments_mut()
            .map_err(|_| unavailable("the request could not be built".to_string()))?
            .extend(segments);
        url.query_pairs_mut().extend_pairs(parameters);
        let reply = key
            .with_value(|value| {
                self.transport.get(&HttpRequest {
                    url: url.as_str(),
                    bearer: Some(value),
                    range_start: None,
                    if_range: None,
                })
            })
            .map_err(unavailable)?;
        match reply.status {
            200 => {}
            404 => return Ok(None),
            401 | 403 => {
                return Err(ScrapeOutcome::NotConfigured {
                    detail: "SteamGridDB did not accept the API key".to_string(),
                });
            }
            429 => {
                return Err(ScrapeOutcome::RateLimited {
                    retry_after_seconds: reply.retry_after_seconds,
                    detail: "SteamGridDB asked EmuWiz to slow down".to_string(),
                });
            }
            status => return Err(unavailable(format!("the provider answered HTTP {status}"))),
        }
        let bytes = reply.read_limited(MAX_JSON_BYTES).map_err(unavailable)?;
        let envelope: Envelope<T> = serde_json::from_slice(&bytes)
            .map_err(|_| unavailable("the answer was not in the expected form".to_string()))?;
        Ok(envelope.success.then_some(envelope.data).flatten())
    }

    /// One small search, to learn whether the provider accepts the key.
    pub fn check_key(&self) -> Result<(), ScrapeOutcome> {
        let key = self
            .key
            .as_ref()
            .map_err(|detail| ScrapeOutcome::NotConfigured {
                detail: detail.clone(),
            })?;
        match self.get::<Vec<Game>>(key, &["search", "autocomplete", "tetris"], &[])? {
            Some(_) => Ok(()),
            None => Err(ScrapeOutcome::Unavailable {
                detail: "SteamGridDB: the answer was not in the expected form".to_string(),
            }),
        }
    }

    fn loaded_key(&self) -> Result<&ProviderKey, ScrapeOutcome> {
        self.key
            .as_ref()
            .map_err(|detail| ScrapeOutcome::NotConfigured {
                detail: detail.clone(),
            })
    }

    /// The provider's games for a name the person typed or accepted: id and
    /// name. They choose; nothing is matched by itself.
    pub fn search(&self, title: &str) -> Result<Vec<(String, String)>, ScrapeOutcome> {
        let games: Vec<Game> = self
            .get(self.loaded_key()?, &["search", "autocomplete", title], &[])?
            .unwrap_or_default();
        Ok(games
            .into_iter()
            .filter_map(|game| game.name.map(|name| (game.id.to_string(), name)))
            .collect())
    }

    /// The first pictures of one kind for a game found by [`Self::search`].
    pub fn choices(&self, game_id: &str, kind: AssetKind) -> Result<Vec<Choice>, ScrapeOutcome> {
        let Some(endpoint) = endpoint(kind) else {
            return Ok(Vec::new());
        };
        if game_id.is_empty() || !game_id.bytes().all(|byte| byte.is_ascii_digit()) {
            return Ok(Vec::new());
        }
        let mut pictures: Vec<Picture> = self
            .get(self.loaded_key()?, &[endpoint, "game", game_id], &FILTERS)?
            .unwrap_or_default();
        pictures.sort_by_key(|picture| picture.rank(kind));
        if let Some(host) = refused_host(&pictures) {
            return Err(ScrapeOutcome::Unavailable {
                detail: format!(
                    "SteamGridDB: the key and the game were accepted, but its pictures are at \
                     an address EmuWiz does not allow ({host}), so none was downloaded"
                ),
            });
        }
        Ok(pictures
            .into_iter()
            .filter_map(|picture| {
                let url = picture.url.filter(|url| approved_picture(url))?;
                let preview = picture
                    .thumb
                    .filter(|thumb| approved_picture(thumb))
                    .unwrap_or_else(|| url.clone());
                Some(Choice { url, preview })
            })
            .take(MAX_CHOICES)
            .collect())
    }

    /// The bytes of one preview. No key is sent to the picture host.
    pub fn preview(&self, choice: &Choice) -> Result<Vec<u8>, String> {
        let url = approved_https_url(&choice.preview, approved_hosts(Provider::SteamGridDb))?;
        let reply = self.transport.get(&HttpRequest::get(url.as_str()))?;
        if reply.status != 200 {
            return Err(format!("the picture host answered HTTP {}", reply.status));
        }
        reply.read_limited(MAX_JSON_BYTES)
    }

    fn pictures(
        &self,
        key: &ProviderKey,
        game_id: &str,
        wanted: &[AssetKind],
    ) -> Result<Vec<AssetReference>, ScrapeOutcome> {
        let mut assets = Vec::new();
        // One request a kind: shapes and styles are chosen from the answer.
        for &kind in ASSETS {
            let Some(endpoint) = endpoint(kind) else {
                continue;
            };
            if !wanted.contains(&kind) {
                continue;
            }
            let pictures: Vec<Picture> = self
                .get(key, &[endpoint, "game", game_id], &FILTERS)?
                .unwrap_or_default();
            // The provider lists its best-scored picture first.
            if let Some(url) = pictures
                .into_iter()
                .filter(|picture| picture.url.as_deref().is_some_and(approved_picture))
                .min_by_key(|picture| picture.rank(kind))
                .and_then(|picture| picture.url)
            {
                assets.push(AssetReference {
                    kind,
                    url,
                    region: None,
                });
            }
        }
        Ok(assets)
    }
}

impl ScrapeProvider for SteamGridDb<'_> {
    fn id(&self) -> Provider {
        Provider::SteamGridDb
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            fields: &[],
            assets: ASSETS,
            provider_ids: false,
        }
    }

    fn lookup(&self, query: &ScrapeQuery<'_>, _now_unix_seconds: u64) -> ScrapeOutcome {
        let key = match &self.key {
            Ok(key) => key,
            Err(detail) => {
                return ScrapeOutcome::NotConfigured {
                    detail: detail.clone(),
                };
            }
        };
        let by_id = query
            .provider_ids
            .get(&Provider::SteamGridDb)
            .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()));
        let (game_id, title, basis) = if let Some(id) = by_id {
            (id.clone(), None, MatchBasis::ProviderIdFromHash)
        } else {
            let Some(title) = query.evidence.search_title() else {
                return ScrapeOutcome::NotApplicable {
                    detail: "the game has no title to search for".to_string(),
                };
            };
            let games: Vec<Game> = match self.get(key, &["search", "autocomplete", &title], &[]) {
                Ok(games) => games.unwrap_or_default(),
                Err(outcome) => return outcome,
            };
            // Prefer the result with the same title; else the provider's
            // first. The title is passed on only when exactly one has it, so
            // one of several namesakes is never used by itself.
            let wanted = title_key(&title);
            let namesake =
                |game: &&Game| game.name.as_deref().map(title_key).as_deref() == Some(&wanted);
            let several = games.iter().filter(namesake).count() > 1;
            let Some(game) = games.iter().find(namesake).or(games.first()) else {
                return ScrapeOutcome::NotFound;
            };
            (
                game.id.to_string(),
                game.name.clone().filter(|_| !several),
                MatchBasis::TitleOnly,
            )
        };
        let assets = match self.pictures(key, &game_id, query.want_assets) {
            Ok(assets) => assets,
            Err(outcome) => return outcome,
        };
        if assets.is_empty() {
            return ScrapeOutcome::NotFound;
        }
        ScrapeOutcome::Found(vec![ProviderCandidate {
            provider_game_id: Some(game_id),
            title,
            platform: None,
            basis: Some(basis),
            fields: BTreeMap::new(),
            assets,
            provider_ids: BTreeMap::new(),
        }])
    }
}

#[cfg(test)]
mod tests {
    use super::super::super::evidence::{GameEvidence, GameKey};
    use super::super::super::http::UreqEngineTransport;
    use super::super::super::http::test_server::{Response, TestServer};
    use super::*;
    use std::path::Path;

    // Not a real key: a plain test word.
    const TEST_KEY: &str = "test-key-value";

    fn server() -> TestServer {
        TestServer::start(|request| {
            if request.header("authorization") != Some("Bearer test-key-value") {
                return Response::status(401);
            }
            let path = request.path.as_str();
            if path.starts_with("/api/v2/search/autocomplete/") {
                Response::ok(
                    r#"{"success":true,"data":[
                        {"id":11,"name":"Super Mario World 2"},
                        {"id":5248889,"name":"Super Mario World"}]}"#,
                )
            } else if path.starts_with("/api/v2/grids/game/5248889") {
                Response::ok(
                    r#"{"success":true,"data":[
                        {"id":1,"url":"https://evil.example.org/grid.png"},
                        {"id":2,"url":"https://cdn2.steamgriddb.com/grid/abc.png"},
                        {"id":3,"url":"https://cdn2.steamgriddb.com/grid/def.png"}]}"#,
                )
            } else if path.starts_with("/api/v2/heroes/game/5248889") {
                Response::ok(r#"{"success":true,"data":[]}"#)
            } else if path.starts_with("/api/v2/logos/game/5248889") {
                Response::ok(
                    r#"{"success":true,"data":[{"id":9,"url":"https://cdn2.steamgriddb.com/logo/x.png"}]}"#,
                )
            } else {
                Response::status(404)
            }
        })
    }

    fn evidence() -> GameEvidence {
        let mut evidence = GameEvidence::new(GameKey::from_path(Path::new("/games/smw.sfc")));
        evidence.platform = Some("SNES".to_string());
        evidence.title_hint = Some("Super Mario World (USA)".to_string());
        evidence.send_unverified_name = true;
        evidence
    }

    fn ask(provider: &SteamGridDb<'_>, ids: &BTreeMap<Provider, String>) -> ScrapeOutcome {
        provider.lookup(
            &ScrapeQuery {
                evidence: &evidence(),
                provider_ids: ids,
                want_fields: &[],
                want_assets: ASSETS,
            },
            0,
        )
    }

    #[test]
    fn an_id_from_a_hash_lookup_is_proven_and_only_approved_pictures_are_offered() {
        let server = server();
        let transport = UreqEngineTransport::new();
        let base = format!("{}/api/v2", server.origin);
        let provider = SteamGridDb::new(&transport, ProviderKey::parse(TEST_KEY)).with_base(&base);
        let ids = BTreeMap::from([(Provider::SteamGridDb, "5248889".to_string())]);
        let ScrapeOutcome::Found(candidates) = ask(&provider, &ids) else {
            panic!("expected artwork");
        };
        let game = &candidates[0];
        assert_eq!(game.basis, Some(MatchBasis::ProviderIdFromHash));
        assert_eq!(
            game.assets,
            vec![
                AssetReference {
                    kind: AssetKind::CoverFront,
                    url: "https://cdn2.steamgriddb.com/grid/abc.png".to_string(),
                    region: None,
                },
                AssetReference {
                    kind: AssetKind::Logo,
                    url: "https://cdn2.steamgriddb.com/logo/x.png".to_string(),
                    region: None,
                },
            ]
        );
        let paths = server.paths();
        assert_eq!(paths.len(), 4, "no search when the id is known: {paths:?}");
        assert!(paths[0].ends_with("types=static&nsfw=false&humor=false"));
        assert!(paths.iter().all(|path| !path.contains(TEST_KEY)));
    }

    #[test]
    fn an_upright_cover_and_an_official_logo_are_preferred() {
        let server = TestServer::start(|request| {
            let body = if request.path.contains("/grids/") {
                r#"{"success":true,"data":[
                    {"url":"https://cdn2.steamgriddb.com/grid/wide.png","width":920,"height":430},
                    {"url":"https://cdn2.steamgriddb.com/grid/soft.png","width":600,"height":900,"style":"blurred"},
                    {"url":"https://cdn2.steamgriddb.com/grid/tall.png","width":600,"height":900,"style":["alternate"]},
                    {"url":"https://cdn2.steamgriddb.com/grid/later.png","width":600,"height":900}]}"#
            } else {
                r#"{"success":true,"data":[
                    {"url":"https://cdn2.steamgriddb.com/logo/fan.png","style":"white"},
                    {"url":"https://cdn2.steamgriddb.com/logo/own.png","style":["official"]}]}"#
            };
            Response::ok(body)
        });
        let transport = UreqEngineTransport::new();
        let base = format!("{}/api/v2", server.origin);
        let provider = SteamGridDb::new(&transport, ProviderKey::parse(TEST_KEY)).with_base(&base);
        let ids = BTreeMap::from([(Provider::SteamGridDb, "7".to_string())]);
        let outcome = provider.lookup(
            &ScrapeQuery {
                evidence: &evidence(),
                provider_ids: &ids,
                want_fields: &[],
                want_assets: &[AssetKind::CoverFront, AssetKind::Logo],
            },
            0,
        );
        let ScrapeOutcome::Found(candidates) = outcome else {
            panic!("expected artwork");
        };
        let urls: Vec<&str> = candidates[0]
            .assets
            .iter()
            .map(|asset| asset.url.as_str())
            .collect();
        assert_eq!(
            urls,
            [
                "https://cdn2.steamgriddb.com/grid/tall.png",
                "https://cdn2.steamgriddb.com/logo/own.png",
            ]
        );
    }

    #[test]
    fn an_icon_the_cache_cannot_keep_is_passed_over() {
        let server = TestServer::start(|request| {
            assert!(request.path.starts_with("/api/v2/icons/game/7"));
            Response::ok(
                r#"{"success":true,"data":[
                    {"url":"https://cdn2.steamgriddb.com/icon/a.ico","style":"official"},
                    {"url":"https://cdn2.steamgriddb.com/icon/b.PNG","style":"custom"}]}"#,
            )
        });
        let transport = UreqEngineTransport::new();
        let base = format!("{}/api/v2", server.origin);
        let provider = SteamGridDb::new(&transport, ProviderKey::parse(TEST_KEY)).with_base(&base);
        let ids = BTreeMap::from([(Provider::SteamGridDb, "7".to_string())]);
        let outcome = provider.lookup(
            &ScrapeQuery {
                evidence: &evidence(),
                provider_ids: &ids,
                want_fields: &[],
                want_assets: &[AssetKind::Icon],
            },
            0,
        );
        let ScrapeOutcome::Found(candidates) = outcome else {
            panic!("expected an icon");
        };
        assert_eq!(candidates[0].assets.len(), 1);
        assert_eq!(candidates[0].assets[0].kind, AssetKind::Icon);
        assert_eq!(
            candidates[0].assets[0].url,
            "https://cdn2.steamgriddb.com/icon/b.PNG"
        );
    }

    #[test]
    fn an_unverified_file_name_is_not_sent_unless_the_caller_allows_it() {
        let server = server();
        let transport = UreqEngineTransport::new();
        let base = format!("{}/api/v2", server.origin);
        let provider = SteamGridDb::new(&transport, ProviderKey::parse(TEST_KEY)).with_base(&base);
        let mut private = evidence();
        private.send_unverified_name = false;
        let outcome = provider.lookup(
            &ScrapeQuery {
                evidence: &private,
                provider_ids: &BTreeMap::new(),
                want_fields: &[],
                want_assets: ASSETS,
            },
            0,
        );
        assert!(matches!(outcome, ScrapeOutcome::NotApplicable { .. }));
        assert!(server.paths().is_empty(), "no request may be made");
    }

    #[test]
    fn a_name_search_picks_the_same_title_and_is_title_only() {
        let server = server();
        let transport = UreqEngineTransport::new();
        let base = format!("{}/api/v2", server.origin);
        let provider = SteamGridDb::new(&transport, ProviderKey::parse(TEST_KEY)).with_base(&base);
        let ScrapeOutcome::Found(candidates) = ask(&provider, &BTreeMap::new()) else {
            panic!("expected a candidate");
        };
        assert_eq!(candidates[0].basis, Some(MatchBasis::TitleOnly));
        assert_eq!(candidates[0].provider_game_id.as_deref(), Some("5248889"));
        assert_eq!(candidates[0].title.as_deref(), Some("Super Mario World"));
        assert!(server.paths()[0].starts_with("/api/v2/search/autocomplete/Super%20Mario%20World"));
    }

    #[test]
    fn one_of_several_namesakes_is_offered_without_a_title() {
        let server = TestServer::start(|request| {
            if request.path.starts_with("/api/v2/search/autocomplete/") {
                Response::ok(
                    r#"{"success":true,"data":[
                        {"id":11,"name":"Super Mario World"},
                        {"id":12,"name":"Super Mario World"}]}"#,
                )
            } else if request.path.starts_with("/api/v2/grids/game/11") {
                Response::ok(
                    r#"{"success":true,"data":[{"id":2,"url":"https://cdn2.steamgriddb.com/grid/abc.png"}]}"#,
                )
            } else {
                Response::ok(r#"{"success":true,"data":[]}"#)
            }
        });
        let transport = UreqEngineTransport::new();
        let base = format!("{}/api/v2", server.origin);
        let provider = SteamGridDb::new(&transport, ProviderKey::parse(TEST_KEY)).with_base(&base);
        let ScrapeOutcome::Found(candidates) = ask(&provider, &BTreeMap::new()) else {
            panic!("expected a candidate");
        };
        assert_eq!(candidates[0].title, None);
    }

    #[test]
    fn a_missing_or_refused_key_and_a_rate_limit_are_reported_as_such() {
        let server = server();
        let transport = UreqEngineTransport::new();
        let base = format!("{}/api/v2", server.origin);
        let none =
            SteamGridDb::new(&transport, ProviderKey::load("SteamGridDB", None)).with_base(&base);
        assert!(matches!(
            ask(&none, &BTreeMap::new()),
            ScrapeOutcome::NotConfigured { .. }
        ));
        assert!(server.paths().is_empty());
        let wrong =
            SteamGridDb::new(&transport, ProviderKey::parse("another-test-word")).with_base(&base);
        let outcome = ask(&wrong, &BTreeMap::new());
        assert!(matches!(outcome, ScrapeOutcome::NotConfigured { .. }));
        assert!(!format!("{outcome:?}").contains("another-test-word"));

        let limited = TestServer::start(|_| Response::status(429));
        let base = format!("{}/api/v2", limited.origin);
        let provider = SteamGridDb::new(&transport, ProviderKey::parse(TEST_KEY)).with_base(&base);
        assert!(matches!(
            ask(&provider, &BTreeMap::new()),
            ScrapeOutcome::RateLimited { .. }
        ));
    }

    #[test]
    fn checking_a_key_takes_one_small_request() {
        let server = server();
        let transport = UreqEngineTransport::new();
        let base = format!("{}/api/v2", server.origin);
        let provider = SteamGridDb::new(&transport, ProviderKey::parse(TEST_KEY)).with_base(&base);
        // The fixture answers any search.
        assert_eq!(provider.check_key(), Ok(()));
        assert_eq!(server.paths().len(), 1);
        let wrong =
            SteamGridDb::new(&transport, ProviderKey::parse("another-test-word")).with_base(&base);
        assert!(matches!(
            wrong.check_key(),
            Err(ScrapeOutcome::NotConfigured { .. })
        ));
    }

    #[test]
    fn the_person_is_offered_the_games_and_their_pictures() {
        let server = server();
        let transport = UreqEngineTransport::new();
        let base = format!("{}/api/v2", server.origin);
        let provider = SteamGridDb::new(&transport, ProviderKey::parse(TEST_KEY)).with_base(&base);
        let games = provider.search("Super Mario World").unwrap();
        assert_eq!(
            games[1],
            ("5248889".to_string(), "Super Mario World".to_string())
        );
        let choices = provider.choices("5248889", AssetKind::CoverFront).unwrap();
        // The unapproved host is left out; with no preview, the picture itself.
        assert_eq!(choices.len(), 2);
        assert_eq!(choices[0].preview, choices[0].url);
        assert_eq!(
            provider.choices("../1", AssetKind::CoverFront),
            Ok(Vec::new())
        );
        assert_eq!(server.paths().len(), 2);
    }

    #[test]
    fn a_game_the_provider_does_not_know_is_not_found() {
        let server = TestServer::start(|_| Response::ok(r#"{"success":true,"data":[]}"#));
        let transport = UreqEngineTransport::new();
        let base = format!("{}/api/v2", server.origin);
        let provider = SteamGridDb::new(&transport, ProviderKey::parse(TEST_KEY)).with_base(&base);
        assert_eq!(ask(&provider, &BTreeMap::new()), ScrapeOutcome::NotFound);
    }
    #[test]
    fn pictures_at_an_address_that_is_not_allowed_are_reported_with_its_host() {
        let picture = |url: &str| Picture {
            url: Some(url.to_string()),
            ..Picture::default()
        };
        assert_eq!(
            refused_host(&[picture("https://pictures.example/grid/a.png")]),
            Some("pictures.example".to_string())
        );
        assert_eq!(
            refused_host(&[
                picture("https://pictures.example/grid/a.png"),
                picture("https://cdn2.steamgriddb.com/grid/b.png"),
            ]),
            None
        );
        assert_eq!(refused_host(&[]), None);
    }
}
