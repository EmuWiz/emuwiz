//! IGDB (owned by Twitch), with the user's own Twitch application.
//!
//! IGDB is reached only with a POST query, and only with a short-lived app
//! token that Twitch hands out for the user's own Client ID and Secret. The
//! key (entered once, kept in the private secrets folder and read with
//! `ProviderKey::load_private`) holds both on one line as `client-id:client-secret`. The token
//! is held in memory for this run only (never written anywhere), is renewed
//! before it expires, and is never part of any error text or log. The secret
//! goes in the token request's body, never in an address.
//!
//! Two ways to find a game:
//!
//! 1. by IGDB game id, when another provider (RomM) already holds one;
//! 2. by title restricted to the platform. Such a result is only ever a
//!    suggestion unless its title is the verified catalogue name.
//!
//! Terms (owner decision 2026-12-29): non-commercial use with the user's own
//! credentials; IGDB's data and pictures may be cached locally; they are NOT
//! passed on to other programs (see [`may_export`]); and IGDB is credited
//! wherever its data is shown ([`CREDIT`]).

use std::cell::RefCell;
use std::collections::BTreeMap;

use serde::Deserialize;

use super::super::assets::approved_hosts;
use super::super::evidence::MatchBasis;
use super::super::http::{
    EngineTransport, HttpPostRequest, HttpReply, MAX_JSON_BYTES, approved_https_url,
};
use super::super::keys::ProviderKey;
use super::super::limiter::{ProviderLimits, RequestLimiter};
use super::super::provider::{
    AssetReference, Capabilities, ProviderCandidate, ScrapeOutcome, ScrapeProvider, ScrapeQuery,
};
use crate::metadata_aggregation::{AssetKind, MetadataField, Provider};

pub const API_BASE: &str = "https://api.igdb.com/v4";
pub const TOKEN_URL: &str = "https://id.twitch.tv/oauth2/token";
const API_HOSTS: &[&str] = &["api.igdb.com"];
const TOKEN_HOSTS: &[&str] = &["id.twitch.tv"];
const IMAGE_BASE: &str = "https://images.igdb.com/igdb/image/upload";
const MAX_CANDIDATES: usize = 5;
const MAX_SCREENSHOTS: usize = 4;
const MAX_ARTWORKS: usize = 2;
/// A token is renewed this long before Twitch says it expires.
const RENEW_BEFORE_SECONDS: u64 = 300;
const RATE_PAUSE_SECONDS: u64 = 10;

/// The credit shown wherever IGDB's data or pictures appear.
pub const CREDIT: &str = "Game data and pictures from IGDB.com. Used for personal, \
non-commercial purposes with your own Twitch application; kept on this computer and \
not passed on to other programs.";

/// What IGDB allows: 4 requests a second (so 240 a minute) and at most 8
/// open at once; 4 are used. No daily or unsuccessful-request cap is published.
pub const LIMITS: ProviderLimits = ProviderLimits {
    max_concurrent: 4,
    per_minute: Some(240),
    per_day: None,
    unsuccessful_per_day: None,
};

/// Tells the shared limiter IGDB's allowance. The one place that knows it.
pub fn register_limits(limiter: &RequestLimiter) {
    limiter.set_limits(Provider::Igdb, LIMITS);
}

/// IGDB's data is kept here and is not exported to other programs until the
/// owner says otherwise: `Provider::may_export` is the one place that says so.
pub const fn may_export() -> bool {
    Provider::Igdb.may_export()
}

/// Canonical EmuWiz platform -> IGDB platform ids. A wrong or missing id
/// can only make a search find nothing: a result is never accepted without
/// its title matching.
const PLATFORMS: &[(&str, &[u32])] = &[
    ("PC", &[6]),
    ("DOS", &[13]),
    ("Amiga", &[16]),
    ("AmigaCD32", &[114]),
    ("Commodore 64", &[15]),
    ("ZX Spectrum", &[26]),
    ("Amstrad CPC", &[25]),
    ("MSX", &[27]),
    ("NES", &[18]),
    ("SNES", &[19]),
    ("N64", &[4]),
    ("GameCube", &[21]),
    ("Wii", &[5]),
    ("WiiU", &[41]),
    ("Switch", &[130]),
    ("Game Boy", &[33]),
    ("Game Boy Color", &[22]),
    ("Game Boy Advance", &[24]),
    ("Nintendo DS", &[20]),
    ("Nintendo 3DS", &[37]),
    ("PSX", &[7]),
    ("PS2", &[8]),
    ("PS3", &[9]),
    ("PS4", &[48]),
    ("PSP", &[38]),
    ("PlayStation Vita", &[46]),
    ("Xbox", &[11]),
    ("Xbox360", &[12]),
    ("MasterSystem", &[64]),
    ("MegaDrive", &[29]),
    ("GameGear", &[35]),
    ("Sega CD", &[78]),
    ("Sega 32X", &[30]),
    ("Saturn", &[32]),
    ("Dreamcast", &[23]),
    ("Atari2600", &[59]),
    ("Atari7800", &[60]),
    ("Atari Jaguar", &[62]),
    ("Atari Lynx", &[61]),
    ("Arcade", &[52]),
    ("NeoGeo", &[80]),
    ("Neo Geo CD", &[136]),
    ("PC Engine", &[86]),
    ("TurboGrafx-16", &[86]),
    ("PC Engine CD", &[150]),
    ("3DO", &[50]),
    ("ColecoVision", &[68]),
    ("Intellivision", &[67]),
];

const FIELDS: &[MetadataField] = &[
    MetadataField::Description,
    MetadataField::ReleaseDate,
    MetadataField::Genre,
    MetadataField::Developer,
    MetadataField::Publisher,
];

const ASSETS: &[AssetKind] = &[
    AssetKind::CoverFront,
    AssetKind::Screenshot,
    AssetKind::HeroBackground,
];

/// What is asked of IGDB for a game.
const QUERY_FIELDS: &str = "name,summary,first_release_date,platforms,cover.image_id,\
screenshots.image_id,artworks.image_id,genres.name,\
involved_companies.developer,involved_companies.publisher,involved_companies.company.name";

fn platform_ids(platform: &str) -> Option<&'static [u32]> {
    PLATFORMS
        .iter()
        .find(|(id, _)| *id == platform)
        .map(|(_, ids)| *ids)
}

fn canonical_platform(ids: &[u32], prefer: Option<&str>) -> Option<&'static str> {
    let mut matches = PLATFORMS
        .iter()
        .filter(|(_, own)| own.iter().any(|id| ids.contains(id)))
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
struct TokenAnswer {
    #[serde(default)]
    access_token: Option<String>,
    #[serde(default)]
    expires_in: Option<u64>,
}

#[derive(Debug, Default, Deserialize)]
struct Game {
    id: u64,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    first_release_date: Option<i64>,
    #[serde(default)]
    platforms: Vec<u32>,
    #[serde(default)]
    cover: Option<Picture>,
    #[serde(default)]
    screenshots: Vec<Picture>,
    #[serde(default)]
    artworks: Vec<Picture>,
    #[serde(default)]
    genres: Vec<Named>,
    #[serde(default)]
    involved_companies: Vec<Involvement>,
}

#[derive(Debug, Default, Deserialize)]
struct Picture {
    #[serde(default)]
    image_id: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct Named {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct Involvement {
    #[serde(default)]
    developer: bool,
    #[serde(default)]
    publisher: bool,
    #[serde(default)]
    company: Option<Named>,
}

struct Token {
    value: String,
    valid_until: u64,
}

pub struct Igdb<'a> {
    transport: &'a dyn EngineTransport,
    key: Result<ProviderKey, String>,
    token: RefCell<Option<Token>>,
    api_base: String,
    token_url: String,
}

/// The two halves of the key file, held only while a request is made.
fn credentials(key: &ProviderKey) -> Option<(String, String)> {
    key.with_value(|value| {
        let (id, secret) = value.trim().split_once(':')?;
        let valid = |part: &str| {
            !part.is_empty()
                && part.len() <= 128
                && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
        };
        (valid(id) && valid(secret)).then(|| (id.to_string(), secret.to_string()))
    })
}

/// An IGDB image id is letters and digits only.
fn image_url(size: &str, picture: &Picture) -> Option<String> {
    let id = picture.image_id.as_deref()?;
    (!id.is_empty() && id.len() <= 64 && id.bytes().all(|byte| byte.is_ascii_alphanumeric()))
        .then(|| format!("{IMAGE_BASE}/{size}/{id}.jpg"))
}

/// `YYYY-MM-DD` of a Unix time (UTC), from the civil calendar.
fn date_of(unix: i64) -> String {
    let days = unix.div_euclid(86_400) + 719_468;
    let era = days.div_euclid(146_097);
    let day_of_era = days.rem_euclid(146_097);
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_part = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_part + 2) / 5 + 1;
    let month = if month_part < 10 {
        month_part + 3
    } else {
        month_part - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// A title as a quoted query string: quotes and backslashes made safe.
fn quoted(title: &str) -> String {
    let clean: String = title
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .map(|c| if c == '"' || c == '\\' { ' ' } else { c })
        .collect();
    format!("\"{}\"", clean.trim())
}

impl<'a> Igdb<'a> {
    pub fn new(transport: &'a dyn EngineTransport, key: Result<ProviderKey, String>) -> Self {
        Self {
            transport,
            key,
            token: RefCell::new(None),
            api_base: API_BASE.to_string(),
            token_url: TOKEN_URL.to_string(),
        }
    }

    /// Tests only: talk to local addresses instead of the real service.
    #[cfg(test)]
    pub(crate) fn with_bases(mut self, api: &str, token_url: &str) -> Self {
        self.api_base = api.to_string();
        self.token_url = token_url.to_string();
        self
    }

    fn unavailable(detail: &str) -> ScrapeOutcome {
        ScrapeOutcome::Unavailable {
            detail: format!("IGDB: {detail}"),
        }
    }

    /// `sign_in`: the token request, where a 400 means the Client ID or
    /// Secret is wrong; for a query a 400 is a fault of the request itself.
    fn refuse_by_status(reply: &HttpReply, what: &str, sign_in: bool) -> Option<ScrapeOutcome> {
        match reply.status {
            200 => None,
            400 if !sign_in => Some(Self::unavailable("the service refused the query")),
            400 | 401 | 403 => Some(ScrapeOutcome::NotConfigured {
                detail: format!(
                    "IGDB did not accept the Client ID and Secret ({what}). Check the key file and \
                     that the Twitch application is still there"
                ),
            }),
            429 => Some(ScrapeOutcome::RateLimited {
                retry_after_seconds: reply.retry_after_seconds.or(Some(RATE_PAUSE_SECONDS)),
                detail: "IGDB asked for fewer requests".to_string(),
            }),
            status => Some(Self::unavailable(&format!(
                "the service answered HTTP {status}"
            ))),
        }
    }

    /// A valid app token, fetched or renewed when missing or about to expire.
    fn token(&self, now: u64) -> Result<String, ScrapeOutcome> {
        if let Some(token) = &*self.token.borrow()
            && token.valid_until > now + RENEW_BEFORE_SECONDS
        {
            return Ok(token.value.clone());
        }
        let key = self
            .key
            .as_ref()
            .map_err(|detail| ScrapeOutcome::NotConfigured {
                detail: detail.clone(),
            })?;
        let Some((client_id, secret)) = credentials(key) else {
            return Err(ScrapeOutcome::NotConfigured {
                detail: "the IGDB key must hold the Twitch application's Client ID and \
                         Client Secret on one line, as client-id:client-secret"
                    .to_string(),
            });
        };
        check_address(&self.token_url, TOKEN_HOSTS).map_err(|detail| Self::unavailable(&detail))?;
        let body =
            format!("client_id={client_id}&client_secret={secret}&grant_type=client_credentials");
        let reply = self
            .transport
            .post(&HttpPostRequest {
                url: &self.token_url,
                bearer: None,
                headers: &[],
                content_type: "application/x-www-form-urlencoded",
                body: body.as_bytes(),
            })
            .map_err(|detail| Self::unavailable(&detail))?;
        if let Some(outcome) = Self::refuse_by_status(&reply, "Twitch sign-in", true) {
            return Err(outcome);
        }
        let bytes = reply
            .read_limited(MAX_JSON_BYTES)
            .map_err(|detail| Self::unavailable(&detail))?;
        let answer: TokenAnswer = serde_json::from_slice(&bytes)
            .map_err(|_| Self::unavailable("the sign-in answer was not in the expected form"))?;
        let Some(value) = answer.access_token.filter(|value| !value.is_empty()) else {
            return Err(Self::unavailable("the sign-in answer had no access token"));
        };
        let valid_until = now + answer.expires_in.unwrap_or(3_600);
        *self.token.borrow_mut() = Some(Token {
            value: value.clone(),
            valid_until,
        });
        Ok(value)
    }

    /// The smallest check of the person's own credentials: a sign-in and one
    /// tiny query. The refusal says which part failed and holds no secret.
    pub fn check_key(&self, now_unix_seconds: u64) -> Result<(), ScrapeOutcome> {
        self.games("fields name; limit 1;", now_unix_seconds)
            .map(|_| ())
    }

    /// One query to the games endpoint.
    fn games(&self, query: &str, now: u64) -> Result<Vec<Game>, ScrapeOutcome> {
        let token = self.token(now)?;
        let (client_id, _) = self
            .key
            .as_ref()
            .ok()
            .and_then(credentials)
            .ok_or_else(|| Self::unavailable("the credentials are not available"))?;
        let url = format!("{}/games", self.api_base);
        check_address(&url, API_HOSTS).map_err(|detail| Self::unavailable(&detail))?;
        let reply = self
            .transport
            .post(&HttpPostRequest {
                url: &url,
                bearer: Some(&token),
                headers: &[
                    ("Client-ID", client_id.as_str()),
                    ("Accept", "application/json"),
                ],
                content_type: "text/plain",
                body: query.as_bytes(),
            })
            .map_err(|detail| Self::unavailable(&detail))?;
        if matches!(reply.status, 401 | 403) {
            // The token was refused: forget it, so the next request asks again.
            *self.token.borrow_mut() = None;
        }
        if let Some(outcome) = Self::refuse_by_status(&reply, "request", false) {
            return Err(outcome);
        }
        let bytes = reply
            .read_limited(MAX_JSON_BYTES)
            .map_err(|detail| Self::unavailable(&detail))?;
        serde_json::from_slice(&bytes)
            .map_err(|_| Self::unavailable("the answer was not in the expected form"))
    }

    fn candidate(game: Game, basis: MatchBasis, query: &ScrapeQuery<'_>) -> ProviderCandidate {
        let mut fields = BTreeMap::new();
        let mut put = |field: MetadataField, value: Option<String>| {
            if query.want_fields.contains(&field)
                && let Some(value) = value.map(|value| value.trim().to_string())
                && !value.is_empty()
            {
                fields.insert(field, value);
            }
        };
        put(MetadataField::Description, game.summary.clone());
        put(
            MetadataField::ReleaseDate,
            game.first_release_date.map(date_of),
        );
        let names = |list: Vec<String>| (!list.is_empty()).then(|| list.join(", "));
        put(
            MetadataField::Genre,
            names(
                game.genres
                    .iter()
                    .filter_map(|genre| genre.name.clone())
                    .collect(),
            ),
        );
        let company = |developer: bool| {
            names(
                game.involved_companies
                    .iter()
                    .filter(|involved| {
                        if developer {
                            involved.developer
                        } else {
                            involved.publisher
                        }
                    })
                    .filter_map(|involved| involved.company.as_ref()?.name.clone())
                    .collect(),
            )
        };
        put(MetadataField::Developer, company(true));
        put(MetadataField::Publisher, company(false));
        let mut assets = Vec::new();
        let mut add = |kind: AssetKind, url: Option<String>| {
            if query.want_assets.contains(&kind)
                && let Some(url) = url
                && approved_https_url(&url, approved_hosts(Provider::Igdb)).is_ok()
            {
                assets.push(AssetReference::new(kind, url));
            }
        };
        add(
            AssetKind::CoverFront,
            game.cover
                .as_ref()
                .and_then(|picture| image_url("t_cover_big", picture)),
        );
        for picture in game.screenshots.iter().take(MAX_SCREENSHOTS) {
            add(
                AssetKind::Screenshot,
                image_url("t_screenshot_big", picture),
            );
        }
        for picture in game.artworks.iter().take(MAX_ARTWORKS) {
            add(AssetKind::HeroBackground, image_url("t_1080p", picture));
        }
        ProviderCandidate {
            provider_game_id: Some(game.id.to_string()),
            title: game.name,
            platform: canonical_platform(&game.platforms, query.evidence.platform.as_deref())
                .map(str::to_string),
            basis: Some(basis),
            fields,
            assets,
            provider_ids: BTreeMap::new(),
        }
    }
}

/// The address check for a provider's own endpoint; the local test server
/// speaks plain HTTP, so tests skip it.
fn check_address(url: &str, hosts: &[&str]) -> Result<(), String> {
    if cfg!(test) {
        return Ok(());
    }
    approved_https_url(url, hosts).map(|_| ())
}

impl ScrapeProvider for Igdb<'_> {
    fn id(&self) -> Provider {
        Provider::Igdb
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            fields: FIELDS,
            assets: ASSETS,
            provider_ids: false,
        }
    }

    fn lookup(&self, query: &ScrapeQuery<'_>, now_unix_seconds: u64) -> ScrapeOutcome {
        if let Err(detail) = &self.key {
            return ScrapeOutcome::NotConfigured {
                detail: detail.clone(),
            };
        }
        let by_id = query.provider_ids.get(&Provider::Igdb).filter(|id| {
            !id.is_empty() && id.len() <= 18 && id.bytes().all(|b| b.is_ascii_digit())
        });
        let (text, basis) = if let Some(id) = by_id {
            (
                format!("fields {QUERY_FIELDS}; where id = {id}; limit 1;"),
                MatchBasis::ProviderIdFromHash,
            )
        } else {
            let Some(platforms) = query.evidence.platform.as_deref().and_then(platform_ids) else {
                return ScrapeOutcome::NotApplicable {
                    detail: "IGDB has no platform EmuWiz can match this one to".to_string(),
                };
            };
            let Some(title) = query.evidence.search_title() else {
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
                format!(
                    "search {}; fields {QUERY_FIELDS}; where platforms = ({platforms}); limit {MAX_CANDIDATES};",
                    quoted(&title)
                ),
                MatchBasis::TitlePlatform,
            )
        };
        let games = match self.games(&text, now_unix_seconds) {
            Ok(games) => games,
            Err(outcome) => return outcome,
        };
        if games.is_empty() {
            return ScrapeOutcome::NotFound;
        }
        ScrapeOutcome::Found(
            games
                .into_iter()
                .take(MAX_CANDIDATES)
                .map(|game| Self::candidate(game, basis, query))
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests;
