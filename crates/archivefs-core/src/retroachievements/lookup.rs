//! Looking one game up on RetroAchievements, only when the owner asks.
//!
//! RetroAchievements is a community service, so nothing about the owner's
//! library is sent to it:
//!
//! 1. **Which game it is** is worked out on this computer. On the owner's
//!    click, EmuWiz fetches the public list of the game's console once (the
//!    console number is the only thing sent), keeps it for a month, and
//!    looks for the game's checksum in it. For the consoles listed in
//!    [`CONSOLES`], RetroAchievements' documented checksum of a ROM is the MD5
//!    of the headerless ROM, which is exactly what the catalogue's exact match
//!    records, so the verified checksum is used and no file is read.
//! 2. **Progress**: one call for that game and the owner's own account.
//!
//! "Recognised by RetroAchievements" is a link to their game page, never
//! catalogue verification, and it never changes an identity. The key travels
//! as a query parameter (the service's own design), so no address is ever
//! returned, logged or shown: errors name the call only.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{MAX_TEXT_BYTES, ParseError};
use crate::metadata_engine::http::{EngineTransport, HttpRequest};
use crate::metadata_engine::keys::ProviderKey;

pub const API_BASE: &str = "https://retroachievements.org/API/";
/// A console's game list is kept this long before it is fetched again.
pub const GAME_LIST_MAX_AGE_SECONDS: i64 = 30 * 24 * 60 * 60;
const MAX_GAME_LIST_BYTES: usize = 48 * 1024 * 1024;
const MAX_PROGRESS_BYTES: usize = 4 * 1024 * 1024;
const MAX_LISTED_GAMES: usize = 100_000;
const MAX_ACHIEVEMENTS: usize = super::MAX_ACHIEVEMENTS;
const ACCOUNT_FILE_NAME: &str = "retroachievements-account.json";
const MAX_ACCOUNT_BYTES: u64 = 4 * 1024;

/// EmuWiz platform id -> RetroAchievements console number, for the consoles
/// whose documented checksum is the MD5 of the headerless ROM (copier
/// headers removed, Nintendo 64 in big-endian order): the same bytes a
/// No-Intro catalogue entry describes. Consoles with their own disc method
/// (PlayStation and other CD systems) are not here yet.
pub const CONSOLES: &[(&str, u32)] = &[
    ("MegaDrive", 1),
    ("N64", 2),
    ("SNES", 3),
    ("Game Boy", 4),
    ("Game Boy Advance", 5),
    ("Game Boy Color", 6),
    ("NES", 7),
    ("PC Engine", 8),
    ("MasterSystem", 11),
    ("GameGear", 15),
    ("Atari2600", 25),
];

pub fn console_for_platform(platform: &str) -> Option<u32> {
    CONSOLES
        .iter()
        .find(|(id, _)| *id == platform)
        .map(|(_, console)| *console)
}

/// One game in a console's list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ListedGame {
    pub id: u32,
    pub title: String,
    pub num_achievements: u32,
    pub points: u32,
    /// Lower-case MD5s RetroAchievements supports for this game.
    pub hashes: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsoleGameList {
    pub console_id: u32,
    pub fetched_at_unix_seconds: i64,
    pub games: Vec<ListedGame>,
}

impl ConsoleGameList {
    pub fn is_fresh(&self, now: i64) -> bool {
        now >= self.fetched_at_unix_seconds
            && now < self.fetched_at_unix_seconds + GAME_LIST_MAX_AGE_SECONDS
    }
}

fn text(value: &serde_json::Value) -> Option<String> {
    let text = value.as_str()?.trim();
    (!text.is_empty() && text.len() <= MAX_TEXT_BYTES).then(|| text.to_string())
}

/// Numbers sometimes arrive as strings ("12").
fn number(value: &serde_json::Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|n| u32::try_from(n).ok())
        .or_else(|| value.as_str()?.trim().parse().ok())
}

fn is_md5(value: &str) -> bool {
    value.len() == 32 && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Parses an `API_GetGameList` answer (with `h=1`).
pub fn parse_game_list(
    bytes: &[u8],
    console_id: u32,
    now: i64,
) -> Result<ConsoleGameList, ParseError> {
    if bytes.len() > MAX_GAME_LIST_BYTES {
        return Err(ParseError::TooLarge);
    }
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| ParseError::Malformed(e.to_string()))?;
    let items = value
        .as_array()
        .ok_or_else(|| ParseError::Malformed("the game list is not a list".into()))?;
    if items.len() > MAX_LISTED_GAMES {
        return Err(ParseError::TooLarge);
    }
    let mut games = Vec::with_capacity(items.len());
    for item in items {
        let Some(object) = item.as_object() else {
            continue;
        };
        let (Some(id), Some(title)) = (
            object.get("ID").and_then(number),
            object.get("Title").and_then(text),
        ) else {
            continue;
        };
        // A game listed for another console is not this console's game.
        if object
            .get("ConsoleID")
            .and_then(number)
            .is_some_and(|listed| listed != console_id)
        {
            continue;
        }
        let hashes = object
            .get("Hashes")
            .and_then(|value| value.as_array())
            .map(|hashes| {
                hashes
                    .iter()
                    .filter_map(|hash| hash.as_str())
                    .map(|hash| hash.trim().to_ascii_lowercase())
                    .filter(|hash| is_md5(hash))
                    .collect()
            })
            .unwrap_or_default();
        games.push(ListedGame {
            id,
            title,
            num_achievements: object.get("NumAchievements").and_then(number).unwrap_or(0),
            points: object.get("Points").and_then(number).unwrap_or(0),
            hashes,
        });
    }
    Ok(ConsoleGameList {
        console_id,
        fetched_at_unix_seconds: now,
        games,
    })
}

pub fn game_list_cache_path(data_root: &Path, console_id: u32) -> PathBuf {
    data_root
        .join("retroachievements")
        .join(format!("console-{console_id}.json"))
}

pub fn load_game_list(path: &Path) -> Option<ConsoleGameList> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_GAME_LIST_BYTES as u64 {
        return None;
    }
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

pub fn save_game_list(path: &Path, list: &ConsoleGameList) -> Result<(), String> {
    let bytes = serde_json::to_vec(list).map_err(|e| e.to_string())?;
    write_atomically(path, &bytes)
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "the file has no folder".to_string())?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let temporary = path.with_extension(format!("tmp-{}", std::process::id()));
    std::fs::write(&temporary, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&temporary, path).map_err(|e| {
        let _ = std::fs::remove_file(&temporary);
        e.to_string()
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recognition {
    NotListed,
    /// The checksum belongs to more than one listed game: none is chosen.
    Several(Vec<u32>),
    Recognised(ListedGame),
}

pub fn recognise(list: &ConsoleGameList, md5: &str) -> Recognition {
    let wanted = md5.trim().to_ascii_lowercase();
    if !is_md5(&wanted) {
        return Recognition::NotListed;
    }
    let found: Vec<&ListedGame> = list
        .games
        .iter()
        .filter(|game| game.hashes.iter().any(|hash| *hash == wanted))
        .collect();
    let ids: BTreeSet<u32> = found.iter().map(|game| game.id).collect();
    match ids.len() {
        0 => Recognition::NotListed,
        1 => Recognition::Recognised(found[0].clone()),
        _ => Recognition::Several(ids.into_iter().collect()),
    }
}

/// One achievement, with whether the owner has earned it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarnedAchievement {
    pub id: u32,
    pub title: String,
    pub description: Option<String>,
    pub points: u32,
    /// When it was earned (the service's own text), if it was.
    pub earned: Option<String>,
    pub earned_hardcore: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameProgress {
    pub game_id: u32,
    pub title: String,
    pub num_achievements: u32,
    pub awarded: u32,
    pub awarded_hardcore: u32,
    /// The service's own percentage text, e.g. "12.00%".
    pub completion: Option<String>,
    pub achievements: Vec<EarnedAchievement>,
}

/// Parses an `API_GetGameInfoAndUserProgress` answer.
pub fn parse_progress(bytes: &[u8]) -> Result<GameProgress, ParseError> {
    if bytes.len() > MAX_PROGRESS_BYTES {
        return Err(ParseError::TooLarge);
    }
    let value: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| ParseError::Malformed(e.to_string()))?;
    let object = value
        .as_object()
        .ok_or_else(|| ParseError::Malformed("the answer is not an object".into()))?;
    let game_id = object
        .get("ID")
        .and_then(number)
        .ok_or(ParseError::InvalidField("ID"))?;
    let title = object
        .get("Title")
        .and_then(text)
        .ok_or(ParseError::InvalidField("Title"))?;
    let mut ordered = Vec::new();
    if let Some(map) = object.get("Achievements").and_then(|v| v.as_object()) {
        if map.len() > MAX_ACHIEVEMENTS {
            return Err(ParseError::TooManyAchievements);
        }
        for item in map.values() {
            let Some(o) = item.as_object() else {
                return Err(ParseError::Malformed("achievement is not an object".into()));
            };
            let achievement = EarnedAchievement {
                id: o
                    .get("ID")
                    .and_then(number)
                    .ok_or(ParseError::InvalidField("achievement ID"))?,
                title: o
                    .get("Title")
                    .and_then(text)
                    .ok_or(ParseError::InvalidField("achievement Title"))?,
                description: o.get("Description").and_then(text),
                points: o.get("Points").and_then(number).unwrap_or(0),
                earned: o.get("DateEarned").and_then(text),
                earned_hardcore: o.get("DateEarnedHardcore").and_then(text),
            };
            let order = o.get("DisplayOrder").and_then(number).unwrap_or(u32::MAX);
            ordered.push((order, achievement));
        }
    }
    ordered.sort_by_key(|(order, achievement)| (*order, achievement.id));
    let achievements: Vec<EarnedAchievement> = ordered
        .into_iter()
        .map(|(_, achievement)| achievement)
        .collect();
    let earned = achievements
        .iter()
        .filter(|a| a.earned.is_some() || a.earned_hardcore.is_some())
        .count() as u32;
    Ok(GameProgress {
        game_id,
        title,
        num_achievements: object
            .get("NumAchievements")
            .and_then(number)
            .unwrap_or(achievements.len() as u32),
        awarded: object
            .get("NumAwardedToUser")
            .and_then(number)
            .unwrap_or(earned),
        awarded_hardcore: object
            .get("NumAwardedToUserHardcore")
            .and_then(number)
            .unwrap_or(0),
        completion: object.get("UserCompletion").and_then(text),
        achievements,
    })
}

/// The owner's RetroAchievements user name. Not secret, but personal: it is
/// kept in the settings folder and never logged. The key is kept apart, in
/// the private key folder ([`crate::metadata_engine::keys`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub username: String,
}

/// A user name as the service allows them: letters, digits and a few marks.
pub fn valid_username(name: &str) -> bool {
    let name = name.trim();
    (1..=32).contains(&name.len())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

pub fn account_path(config_root: &Path) -> PathBuf {
    config_root.join(ACCOUNT_FILE_NAME)
}

pub fn load_account(config_root: &Path) -> Option<Account> {
    let path = account_path(config_root);
    let metadata = std::fs::symlink_metadata(&path).ok()?;
    if !metadata.file_type().is_file() || metadata.len() > MAX_ACCOUNT_BYTES {
        return None;
    }
    let account: Account = serde_json::from_slice(&std::fs::read(&path).ok()?).ok()?;
    valid_username(&account.username).then_some(account)
}

pub fn save_account(config_root: &Path, username: &str) -> Result<(), String> {
    if !valid_username(username) {
        return Err(
            "That user name has characters RetroAchievements user names do not use.".to_string(),
        );
    }
    let bytes = serde_json::to_vec_pretty(&Account {
        username: username.trim().to_string(),
    })
    .map_err(|e| e.to_string())?;
    write_atomically(&account_path(config_root), &bytes)
}

pub fn remove_account(config_root: &Path) -> Result<(), String> {
    match std::fs::remove_file(account_path(config_root)) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(_) => Err("the account setting could not be removed".to_string()),
    }
}

/// Why a lookup did not finish, in plain words. Never holds an address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookupError {
    KeyRefused,
    /// Held by EmuWiz's request limiter or slowed down by the service.
    Held {
        retry_after_seconds: Option<u64>,
    },
    Unavailable(String),
    Unreadable(String),
}

impl LookupError {
    pub fn message(&self) -> String {
        match self {
            Self::KeyRefused => {
                "RetroAchievements did not accept the web API key. Check it on your RetroAchievements control panel and enter it again.".to_string()
            }
            Self::Held {
                retry_after_seconds: Some(seconds),
            } => format!("Too many requests just now. Try again in {seconds} seconds."),
            Self::Held { .. } => "Too many requests just now. Try again in a minute.".to_string(),
            Self::Unavailable(detail) => format!("RetroAchievements could not be reached ({detail})."),
            Self::Unreadable(call) => {
                format!("RetroAchievements answered {call} in a form EmuWiz does not understand.")
            }
        }
    }
}

pub struct Client<'a> {
    transport: &'a dyn EngineTransport,
    key: &'a ProviderKey,
    base: String,
}

impl<'a> Client<'a> {
    pub fn new(transport: &'a dyn EngineTransport, key: &'a ProviderKey) -> Self {
        Self {
            transport,
            key,
            base: API_BASE.to_string(),
        }
    }

    /// Tests only: a local test server instead of the service.
    pub fn with_base(mut self, base: &str) -> Self {
        self.base = base.to_string();
        self
    }

    fn get(
        &self,
        call: &str,
        parameters: &[(&str, &str)],
        limit: usize,
    ) -> Result<Vec<u8>, LookupError> {
        let mut url = url::Url::parse(&format!("{}{call}", self.base)).map_err(|_| {
            LookupError::Unavailable(format!("{call}: the request could not be built"))
        })?;
        self.key.with_value(|value| {
            let mut query = url.query_pairs_mut();
            query.append_pair("y", value);
            for (name, value) in parameters {
                query.append_pair(name, value);
            }
        });
        let reply = self
            .transport
            .get(&HttpRequest::get(url.as_str()))
            .map_err(|error| LookupError::Unavailable(format!("{call}: {error}")))?;
        match reply.status {
            200 => {}
            401 | 403 => return Err(LookupError::KeyRefused),
            429 => {
                return Err(LookupError::Held {
                    retry_after_seconds: reply.retry_after_seconds,
                });
            }
            status => {
                return Err(LookupError::Unavailable(format!(
                    "{call} answered HTTP {status}"
                )));
            }
        }
        reply
            .read_limited(limit)
            .map_err(|error| LookupError::Unavailable(format!("{call}: {error}")))
    }

    pub fn game_list(&self, console_id: u32, now: i64) -> Result<ConsoleGameList, LookupError> {
        const CALL: &str = "API_GetGameList.php";
        let console = console_id.to_string();
        let bytes = self.get(CALL, &[("i", &console), ("h", "1")], MAX_GAME_LIST_BYTES)?;
        parse_game_list(&bytes, console_id, now).map_err(|_| LookupError::Unreadable(CALL.into()))
    }

    pub fn progress(&self, game_id: u32, username: &str) -> Result<GameProgress, LookupError> {
        const CALL: &str = "API_GetGameInfoAndUserProgress.php";
        let game = game_id.to_string();
        let bytes = self.get(
            CALL,
            &[("g", &game), ("u", username.trim())],
            MAX_PROGRESS_BYTES,
        )?;
        parse_progress(&bytes).map_err(|_| LookupError::Unreadable(CALL.into()))
    }
}

/// What the owner sees after "Check achievements".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckOutcome {
    /// EmuWiz cannot yet work out RetroAchievements' checksum for this console.
    ConsoleNotSupported,
    /// The game has no exact catalogue match, so there is no checksum to use.
    NotVerified,
    /// RetroAchievements does not list this exact version.
    NotListed,
    Several(Vec<u32>),
    Recognised {
        game: ListedGame,
        /// `None` when the game has no achievements or no account is set.
        progress: Option<GameProgress>,
    },
}

/// One owner-requested check. `md5` is the checksum of the exact catalogue
/// match; `data_root` holds the cached console lists.
pub fn check_game(
    client: &Client<'_>,
    platform: &str,
    md5: Option<&str>,
    username: Option<&str>,
    data_root: &Path,
    now: i64,
) -> Result<CheckOutcome, LookupError> {
    let Some(console) = console_for_platform(platform) else {
        return Ok(CheckOutcome::ConsoleNotSupported);
    };
    let Some(md5) = md5.filter(|md5| is_md5(md5.trim())) else {
        return Ok(CheckOutcome::NotVerified);
    };
    let path = game_list_cache_path(data_root, console);
    let list = match load_game_list(&path)
        .filter(|list| list.console_id == console && list.is_fresh(now))
    {
        Some(list) => list,
        None => {
            let list = client.game_list(console, now)?;
            // A list that cannot be kept is still used for this check.
            if let Err(error) = save_game_list(&path, &list) {
                log::warn!("RetroAchievements: console list not kept: {error}");
            }
            list
        }
    };
    match recognise(&list, md5) {
        Recognition::NotListed => Ok(CheckOutcome::NotListed),
        Recognition::Several(ids) => Ok(CheckOutcome::Several(ids)),
        Recognition::Recognised(game) => {
            let progress = match username.filter(|name| valid_username(name)) {
                Some(name) if game.num_achievements > 0 => Some(client.progress(game.id, name)?),
                _ => None,
            };
            Ok(CheckOutcome::Recognised { game, progress })
        }
    }
}

/// The game's page on the service, for a link.
pub fn game_page_url(game_id: u32) -> String {
    format!("https://retroachievements.org/game/{game_id}")
}

#[cfg(test)]
#[path = "lookup_tests.rs"]
mod tests;
