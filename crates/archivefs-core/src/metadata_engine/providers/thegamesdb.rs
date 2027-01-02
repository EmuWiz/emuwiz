//! TheGamesDB, with the user's own API key.
//!
//! Two ways to find a game, strongest first:
//!
//! 1. by TheGamesDB game id, when Hasheous mapped one from the file's hash;
//! 2. by title restricted to the platform. Such a result is accepted only
//!    when its title is the verified catalogue name; otherwise it is kept as
//!    a suggestion.
//!
//! The key travels in the query string, which is how this API is defined, so
//! no error or log text here ever includes a request address. Every answer
//! reports the key's remaining monthly allowance; when it reaches zero the
//! provider reports itself rate limited and is left alone.
//!
//! Developer, publisher and genre arrive as numbers. Their names are fetched
//! once per list and kept in a small file under the engine root.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::super::assets::approved_hosts;
use super::super::evidence::{MatchBasis, title_key};
use super::super::http::{EngineTransport, HttpRequest, MAX_JSON_BYTES, approved_https_url};
use super::super::keys::ProviderKey;
use super::super::now_unix;
use super::super::provider::{
    AssetReference, Capabilities, ProviderCandidate, ScrapeOutcome, ScrapeProvider, ScrapeQuery,
};
use crate::metadata_aggregation::{AssetKind, MetadataField, Provider};

pub const API_BASE: &str = "https://api.thegamesdb.net";
pub const NAMES_FILE_NAME: &str = "thegamesdb-names.json";
const NAMES_MAX_AGE_SECONDS: u64 = 30 * 24 * 60 * 60;
const MAX_CANDIDATES: usize = 5;
const ALLOWANCE_PAUSE_SECONDS: u64 = 24 * 60 * 60;
/// Requests of each month that automatic work leaves for the person.
const KEPT_FOR_THE_PERSON: i64 = 100;
const MONTH_SECONDS: u64 = 31 * 24 * 60 * 60;
const USED_UP_FILE_NAME: &str = "thegamesdb-month-used-up";

/// Canonical EmuWiz platform id -> TheGamesDB platform ids.
const PLATFORMS: &[(&str, &[u32])] = &[
    ("PC", &[1]),
    ("GameCube", &[2]),
    ("N64", &[3]),
    ("Game Boy", &[4]),
    ("Game Boy Advance", &[5]),
    ("SNES", &[6]),
    ("NES", &[7]),
    ("Nintendo DS", &[8]),
    ("Wii", &[9]),
    ("PSX", &[10]),
    ("PS2", &[11]),
    ("PS3", &[12]),
    ("PSP", &[13]),
    ("Xbox", &[14]),
    ("Xbox360", &[15]),
    ("Dreamcast", &[16]),
    ("Saturn", &[17]),
    ("MegaDrive", &[18, 36]),
    ("GameGear", &[20]),
    ("Sega CD", &[21]),
    ("Atari2600", &[22]),
    ("Arcade", &[23]),
    ("NeoGeo", &[24]),
    ("3DO", &[25]),
    ("Atari5200", &[26]),
    ("Atari7800", &[27]),
    ("Atari Jaguar", &[28]),
    ("ColecoVision", &[31]),
    ("Intellivision", &[32]),
    ("Sega 32X", &[33]),
    ("TurboGrafx-16", &[34]),
    ("PC Engine", &[34]),
    ("MasterSystem", &[35]),
    ("WiiU", &[38]),
    ("PlayStation Vita", &[39]),
    ("Commodore 64", &[40]),
    ("Game Boy Color", &[41]),
    ("Amiga", &[4911]),
    ("Nintendo 3DS", &[4912]),
    ("ZX Spectrum", &[4913]),
    ("Amstrad CPC", &[4914]),
    ("Switch", &[4971]),
];

const FIELDS: &[MetadataField] = &[
    MetadataField::Description,
    MetadataField::ReleaseDate,
    MetadataField::Players,
    MetadataField::Genre,
    MetadataField::Developer,
    MetadataField::Publisher,
];

const ASSETS: &[AssetKind] = &[
    AssetKind::CoverFront,
    AssetKind::CoverBack,
    AssetKind::Screenshot,
    AssetKind::TitleScreen,
    AssetKind::Logo,
    AssetKind::HeroBackground,
];

fn platform_ids(platform: &str) -> Option<&'static [u32]> {
    PLATFORMS
        .iter()
        .find(|(id, _)| *id == platform)
        .map(|(_, ids)| *ids)
}

/// The canonical platform for a TheGamesDB platform id. When two canonical
/// ids share one (PC Engine / TurboGrafx-16), `prefer` breaks the tie.
fn canonical_platform(id: u32, prefer: Option<&str>) -> Option<&'static str> {
    let mut matches = PLATFORMS
        .iter()
        .filter(|(_, ids)| ids.contains(&id))
        .map(|(canonical, _)| *canonical);
    let first = matches.next()?;
    if Some(first) == prefer {
        return Some(first);
    }
    Some(
        matches
            .find(|canonical| Some(*canonical) == prefer)
            .unwrap_or(first),
    )
}

#[derive(Debug, Default, Deserialize)]
struct Envelope<D, I = serde_json::Value> {
    #[serde(default)]
    data: Option<D>,
    #[serde(default)]
    include: Option<I>,
    #[serde(default)]
    remaining_monthly_allowance: Option<i64>,
    #[serde(default)]
    extra_allowance: Option<i64>,
    /// Seconds until the monthly requests are given anew.
    #[serde(default)]
    allowance_refresh_timer: Option<serde_json::Value>,
}

#[derive(Debug, Default, Deserialize)]
struct GamesData {
    #[serde(default)]
    games: Vec<Game>,
}

#[derive(Debug, Default, Deserialize)]
struct Game {
    id: u64,
    #[serde(default)]
    game_title: Option<String>,
    #[serde(default)]
    release_date: Option<String>,
    #[serde(default)]
    platform: Option<u32>,
    #[serde(default)]
    players: Option<u32>,
    #[serde(default)]
    overview: Option<String>,
    #[serde(default)]
    developers: Option<Vec<u32>>,
    #[serde(default)]
    genres: Option<Vec<u32>>,
    #[serde(default)]
    publishers: Option<Vec<u32>>,
}

#[derive(Debug, Default, Deserialize)]
struct GamesInclude {
    #[serde(default)]
    boxart: Option<ImageSet>,
}

#[derive(Debug, Default, Deserialize)]
struct ImageSet {
    #[serde(default)]
    base_url: Option<BaseUrl>,
    #[serde(default, alias = "images")]
    data: Option<BTreeMap<String, Vec<Image>>>,
}

#[derive(Debug, Default, Deserialize)]
struct BaseUrl {
    #[serde(default)]
    original: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct Image {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    side: Option<String>,
    #[serde(default)]
    filename: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct Named {
    #[serde(default)]
    name: Option<String>,
}

/// Names for TheGamesDB's numeric genre, developer and publisher ids.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NameLists {
    #[serde(default)]
    pub genres: BTreeMap<u32, String>,
    #[serde(default)]
    pub developers: BTreeMap<u32, String>,
    #[serde(default)]
    pub publishers: BTreeMap<u32, String>,
    /// When each list was last fetched (list name -> Unix seconds).
    #[serde(default)]
    pub fetched_at: BTreeMap<String, u64>,
}

pub struct TheGamesDb<'a> {
    transport: &'a dyn EngineTransport,
    key: Result<ProviderKey, String>,
    names_path: PathBuf,
    names: RefCell<Option<NameLists>>,
    base: String,
    /// Work nobody asked for; see [`Self::automatic`].
    automatic: bool,
    /// Holds the time until which nothing is asked automatically.
    used_up_path: PathBuf,
}

impl<'a> TheGamesDb<'a> {
    /// `key` is the outcome of loading the user's key file: a provider with
    /// no usable key answers "not configured" and never makes a request.
    pub fn new(
        transport: &'a dyn EngineTransport,
        key: Result<ProviderKey, String>,
        engine_root: &Path,
    ) -> Self {
        Self {
            transport,
            key,
            names_path: engine_root.join(NAMES_FILE_NAME),
            names: RefCell::new(None),
            base: API_BASE.to_string(),
            automatic: false,
            used_up_path: engine_root.join(USED_UP_FILE_NAME),
        }
    }

    /// For automatic work. The key's "extra allowance" can be bought and does
    /// not come back, so it is left for the person, with the last of the
    /// month's own requests: from then on nothing more is asked until a new
    /// month begins, or, where the answer does not say when, but for one look
    /// a day while any are left.
    pub fn automatic(mut self, automatic: bool) -> Self {
        self.automatic = automatic;
        self
    }

    fn note_what_is_left(
        &self,
        left: i64,
        refresh: Option<&serde_json::Value>,
    ) -> std::io::Result<()> {
        if left > KEPT_FOR_THE_PERSON {
            // A new month.
            if self.rest_is_for_the_person() {
                std::fs::write(&self.used_up_path, "0")?;
            }
            return Ok(());
        }
        let refresh = refresh.and_then(|value| match value {
            serde_json::Value::String(text) => text.trim().parse::<f64>().ok(),
            other => other.as_f64(),
        });
        let wait = match refresh {
            Some(seconds) if seconds >= 1.0 => (seconds as u64).min(MONTH_SECONDS),
            // With none left, even one look would use a bought request.
            _ if left <= 0 => MONTH_SECONDS,
            _ => ALLOWANCE_PAUSE_SECONDS,
        };
        std::fs::write(&self.used_up_path, (now_unix() + wait).to_string())
    }

    fn rest_is_for_the_person(&self) -> bool {
        std::fs::read_to_string(&self.used_up_path)
            .ok()
            .and_then(|until| until.trim().parse::<u64>().ok())
            .is_some_and(|until| now_unix() < until)
    }

    /// Tests only: talk to a local test server instead of the real API.
    #[cfg(test)]
    pub(crate) fn with_base(mut self, base: &str) -> Self {
        self.base = base.to_string();
        self
    }

    fn get<D: serde::de::DeserializeOwned + Default, I: serde::de::DeserializeOwned + Default>(
        &self,
        key: &ProviderKey,
        path: &str,
        parameters: &[(&str, &str)],
    ) -> Result<Envelope<D, I>, ScrapeOutcome> {
        let unavailable = |detail: String| ScrapeOutcome::Unavailable {
            detail: format!("TheGamesDB: {detail}"),
        };
        if self.automatic && self.rest_is_for_the_person() {
            // Not a failure: it is simply not asked now.
            return Err(ScrapeOutcome::NotApplicable {
                detail: "this month's TheGamesDB requests are nearly used up; the rest are kept \
                         for you"
                    .to_string(),
            });
        }
        let mut url = url::Url::parse(&format!("{}{path}", self.base))
            .map_err(|_| unavailable("the request could not be built".to_string()))?;
        key.with_value(|value| {
            let mut query = url.query_pairs_mut();
            query.append_pair("apikey", value);
            for (name, value) in parameters {
                query.append_pair(name, value);
            }
        });
        let reply = self
            .transport
            .get(&HttpRequest::get(url.as_str()))
            .map_err(unavailable)?;
        match reply.status {
            200 => {}
            401 => {
                return Err(ScrapeOutcome::NotConfigured {
                    detail: "TheGamesDB did not accept the API key".to_string(),
                });
            }
            403 | 429 => {
                return Err(ScrapeOutcome::RateLimited {
                    retry_after_seconds: reply
                        .retry_after_seconds
                        .or(Some(ALLOWANCE_PAUSE_SECONDS)),
                    detail: "TheGamesDB refused the request: the key's monthly allowance is used up or the key is not valid".to_string(),
                });
            }
            status => return Err(unavailable(format!("the provider answered HTTP {status}"))),
        }
        let bytes = reply.read_limited(MAX_JSON_BYTES).map_err(unavailable)?;
        let envelope: Envelope<D, I> = serde_json::from_slice(&bytes)
            .map_err(|_| unavailable("the answer was not in the expected form".to_string()))?;
        if let Some(left) = envelope.remaining_monthly_allowance {
            // Also after the person's own requests: they may take the last one.
            let noted = self.note_what_is_left(left, envelope.allowance_refresh_timer.as_ref());
            if self.automatic {
                noted.map_err(|error| unavailable(format!("could not be noted: {error}")))?;
            }
        }
        Ok(envelope)
    }

    fn load_names(&self) {
        if self.names.borrow().is_none() {
            let loaded = super::super::read_json::<NameLists>(&self.names_path, 16 * 1024 * 1024)
                .ok()
                .flatten()
                .unwrap_or_default();
            *self.names.borrow_mut() = Some(loaded);
        }
    }

    /// Names for `ids` from one list, fetching the list when an id is not
    /// known and the list has not been fetched recently. A failure to fetch
    /// leaves the field out; it never fails the game.
    fn names_for(&self, key: &ProviderKey, list: &str, ids: &[u32], now: u64) -> Option<String> {
        if ids.is_empty() {
            return None;
        }
        self.load_names();
        let pick = |names: &NameLists| -> BTreeMap<u32, String> {
            match list {
                "Genres" => names.genres.clone(),
                "Developers" => names.developers.clone(),
                _ => names.publishers.clone(),
            }
        };
        let (known, fetched_at) = {
            let names = self.names.borrow();
            let names = names.as_ref()?;
            (pick(names), names.fetched_at.get(list).copied())
        };
        let complete = ids.iter().all(|id| known.contains_key(id));
        let fresh = fetched_at.is_some_and(|at| now < at.saturating_add(NAMES_MAX_AGE_SECONDS));
        let known = if complete || fresh {
            known
        } else {
            let fetched: Option<BTreeMap<u32, String>> = self
                .get::<BTreeMap<String, serde_json::Value>, serde_json::Value>(
                    key,
                    &format!("/v1/{list}"),
                    &[],
                )
                .ok()
                .and_then(|envelope| envelope.data)
                // `data` is `{"count": n, "<list>": {"<id>": {...}}}`.
                .and_then(|mut data| data.remove(&list.to_ascii_lowercase()))
                .and_then(|entries| serde_json::from_value::<BTreeMap<String, Named>>(entries).ok())
                .map(|entries| {
                    entries
                        .into_iter()
                        .filter_map(|(id, named)| {
                            Some((id.parse().ok()?, named.name?.trim().to_string()))
                        })
                        .filter(|(_, name): &(u32, String)| !name.is_empty())
                        .collect()
                });
            match fetched {
                Some(fetched) => {
                    let mut names = self.names.borrow_mut();
                    let names = names.as_mut()?;
                    match list {
                        "Genres" => names.genres = fetched.clone(),
                        "Developers" => names.developers = fetched.clone(),
                        _ => names.publishers = fetched.clone(),
                    }
                    names.fetched_at.insert(list.to_string(), now);
                    let _ = super::super::write_json(&self.names_path, names);
                    fetched
                }
                None => known,
            }
        };
        let joined = ids
            .iter()
            .filter_map(|id| known.get(id).map(String::as_str))
            .collect::<Vec<_>>()
            .join(", ");
        (!joined.is_empty()).then_some(joined)
    }

    fn asset(base: Option<&BaseUrl>, kind: AssetKind, image: &Image) -> Option<AssetReference> {
        let base = base?.original.as_deref()?;
        let filename = image.filename.as_deref()?.trim_start_matches('/');
        if filename.is_empty() || filename.contains("..") {
            return None;
        }
        let url = format!("{}/{filename}", base.trim_end_matches('/'));
        approved_https_url(&url, approved_hosts(Provider::TheGamesDb)).ok()?;
        Some(AssetReference {
            kind,
            url,
            region: None,
        })
    }

    fn candidate(
        &self,
        key: &ProviderKey,
        game: Game,
        boxart: Option<&ImageSet>,
        basis: MatchBasis,
        query: &ScrapeQuery<'_>,
        now: u64,
    ) -> ProviderCandidate {
        let mut fields = BTreeMap::new();
        let mut put = |field: MetadataField, value: Option<String>| {
            if query.want_fields.contains(&field)
                && let Some(value) = value.map(|value| value.trim().to_string())
                && !value.is_empty()
            {
                fields.insert(field, value);
            }
        };
        put(MetadataField::Description, game.overview.clone());
        put(MetadataField::ReleaseDate, game.release_date.clone());
        put(
            MetadataField::Players,
            game.players
                .filter(|players| *players > 0)
                .map(|players| players.to_string()),
        );
        for (field, list, ids) in [
            (MetadataField::Genre, "Genres", &game.genres),
            (MetadataField::Developer, "Developers", &game.developers),
            (MetadataField::Publisher, "Publishers", &game.publishers),
        ] {
            if query.want_fields.contains(&field) {
                let names = self.names_for(key, list, ids.as_deref().unwrap_or_default(), now);
                put(field, names);
            }
        }
        let mut assets = Vec::new();
        if let Some(boxart) = boxart
            && let Some(images) = boxart
                .data
                .as_ref()
                .and_then(|data| data.get(&game.id.to_string()))
        {
            for image in images {
                let kind = match image.side.as_deref() {
                    Some("front") => AssetKind::CoverFront,
                    Some("back") => AssetKind::CoverBack,
                    _ => continue,
                };
                assets.extend(Self::asset(boxart.base_url.as_ref(), kind, image));
            }
        }
        ProviderCandidate {
            provider_game_id: Some(game.id.to_string()),
            title: game.game_title,
            platform: game
                .platform
                .and_then(|id| canonical_platform(id, query.evidence.platform.as_deref()))
                .map(str::to_string),
            basis: Some(basis),
            fields,
            assets,
            provider_ids: BTreeMap::new(),
        }
    }

    /// Screenshots, title screen, logo and background for one game: one
    /// extra request, made only when one of those kinds is wanted.
    fn more_images(
        &self,
        key: &ProviderKey,
        game_id: &str,
        wanted: &[AssetKind],
    ) -> Vec<AssetReference> {
        let types: Vec<&str> = [
            (AssetKind::Screenshot, "screenshot"),
            (AssetKind::TitleScreen, "titlescreen"),
            (AssetKind::Logo, "clearlogo"),
            (AssetKind::HeroBackground, "fanart"),
        ]
        .into_iter()
        .filter(|(kind, _)| wanted.contains(kind))
        .map(|(_, name)| name)
        .collect();
        if types.is_empty() {
            return Vec::new();
        }
        let Ok(envelope) = self.get::<ImageSet, serde_json::Value>(
            key,
            "/v1/Games/Images",
            &[("games_id", game_id), ("filter[type]", &types.join(","))],
        ) else {
            return Vec::new();
        };
        let Some(set) = envelope.data else {
            return Vec::new();
        };
        set.data
            .as_ref()
            .and_then(|data| data.get(game_id))
            .into_iter()
            .flatten()
            .filter_map(|image| {
                let kind = match image.kind.as_deref() {
                    Some("screenshot") => AssetKind::Screenshot,
                    Some("titlescreen") => AssetKind::TitleScreen,
                    Some("clearlogo") => AssetKind::Logo,
                    Some("fanart") => AssetKind::HeroBackground,
                    _ => return None,
                };
                Self::asset(set.base_url.as_ref(), kind, image)
            })
            .collect()
    }
}

impl ScrapeProvider for TheGamesDb<'_> {
    fn id(&self) -> Provider {
        Provider::TheGamesDb
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            fields: FIELDS,
            assets: ASSETS,
            provider_ids: false,
        }
    }

    fn lookup(&self, query: &ScrapeQuery<'_>, now_unix_seconds: u64) -> ScrapeOutcome {
        let key = match &self.key {
            Ok(key) => key,
            Err(detail) => {
                return ScrapeOutcome::NotConfigured {
                    detail: detail.clone(),
                };
            }
        };
        let evidence = query.evidence;
        let fields = "players,publishers,genres,overview";
        let by_id = query
            .provider_ids
            .get(&Provider::TheGamesDb)
            .filter(|id| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()));
        let (envelope, basis) = if let Some(id) = by_id {
            (
                self.get::<GamesData, GamesInclude>(
                    key,
                    "/v1/Games/ByGameID",
                    &[("id", id), ("fields", fields), ("include", "boxart")],
                ),
                MatchBasis::ProviderIdFromHash,
            )
        } else {
            let Some(platforms) = evidence.platform.as_deref().and_then(platform_ids) else {
                return ScrapeOutcome::NotApplicable {
                    detail: "TheGamesDB has no platform EmuWiz can match this one to".to_string(),
                };
            };
            let Some(title) = evidence.search_title() else {
                return ScrapeOutcome::NotApplicable {
                    detail: "the game has no title to search for".to_string(),
                };
            };
            let platforms = platforms
                .iter()
                .map(u32::to_string)
                .collect::<Vec<_>>()
                .join(",");
            (
                self.get::<GamesData, GamesInclude>(
                    key,
                    "/v1/Games/ByGameName",
                    &[
                        ("name", &title),
                        ("filter[platform]", &platforms),
                        ("fields", fields),
                        ("include", "boxart"),
                    ],
                ),
                MatchBasis::TitlePlatform,
            )
        };
        let envelope = match envelope {
            Ok(envelope) => envelope,
            Err(outcome) => return outcome,
        };
        let allowance_left = envelope.remaining_monthly_allowance.unwrap_or(1)
            + envelope.extra_allowance.unwrap_or(0);
        let games = envelope.data.map(|data| data.games).unwrap_or_default();
        if games.is_empty() {
            return ScrapeOutcome::NotFound;
        }
        let boxart = envelope
            .include
            .as_ref()
            .and_then(|include| include.boxart.as_ref());
        let mut candidates: Vec<ProviderCandidate> = games
            .into_iter()
            .take(MAX_CANDIDATES)
            .map(|game| self.candidate(key, game, boxart, basis, query, now_unix_seconds))
            .collect();
        // The extra image request is spent on one game only: the single
        // result, or the one whose title is the title searched for; and only
        // while the key has allowance left.
        let wanted_title = evidence.search_title().map(|title| title_key(&title));
        let target = if candidates.len() == 1 {
            Some(0)
        } else {
            candidates.iter().position(|candidate| {
                candidate.title.as_deref().map(title_key) == wanted_title
                    && candidate.platform.is_some()
            })
        };
        if let Some(target) = target
            && allowance_left > 0
            && let Some(id) = candidates[target].provider_game_id.clone()
        {
            let more = self.more_images(key, &id, query.want_assets);
            candidates[target].assets.extend(more);
        }
        ScrapeOutcome::Found(candidates)
    }
}

#[cfg(test)]
mod tests;
