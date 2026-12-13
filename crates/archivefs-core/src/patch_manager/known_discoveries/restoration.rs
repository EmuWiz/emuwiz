//! The Restoration Vault's part of a discovery: who made the restored
//! content, how it is brought back, and what was and was not tested.
//!
//! An optional `restoration` object on an ordinary entry, so there is one
//! list and one launcher. Reading it switches nothing on. Whatever is missing
//! or not understood is reported as not stated, never as the generous answer.
use serde::{Deserialize, Deserializer};

use super::{KnownDiscovery, lenient_text, safe_picture, text_list};

/// Who made the restored CONTENT. How it is switched on is told separately by
/// [`KnownRestoration::change`], so the two are never mixed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum RestorationOrigin {
    Original,
    OurChange,
    Community,
    #[default]
    Unknown,
}

impl RestorationOrigin {
    pub const ALL: [Self; 4] = [
        Self::Original,
        Self::OurChange,
        Self::Community,
        Self::Unknown,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Self::Original => "Original developer content",
            Self::OurChange => "Our own change",
            Self::Community => "Community enhancement",
            Self::Unknown => "Origin unknown",
        }
    }
}

/// What trying it does to the player's saves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrySaves {
    /// A session folder of its own.
    Separate,
    /// The game cannot save at all.
    None,
    #[default]
    NotStated,
}

/// One exact game version it fits.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct RestorationVersion {
    #[serde(default, deserialize_with = "lenient_text")]
    pub sha1: String,
    #[serde(default, deserialize_with = "lenient_text")]
    pub revision: String,
}

/// The most rooms read for one restoration.
const MAX_ROOMS: usize = 512;

/// One place in a restoration that has its own picture and its own start.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct RestorationRoom {
    #[serde(default, deserialize_with = "lenient_text")]
    pub id: String,
    #[serde(default, deserialize_with = "text")]
    pub title: String,
    /// How a player gets there, in words.
    #[serde(default, deserialize_with = "text")]
    pub how: String,
    /// For the launcher only, never shown.
    #[serde(default, deserialize_with = "text")]
    pub code: String,
    #[serde(default, deserialize_with = "text")]
    picture: String,
    #[serde(default, deserialize_with = "text")]
    pub note: String,
}

impl RestorationRoom {
    /// Its screenshot beside the list, when the name is a plain safe one.
    pub fn picture(&self) -> Option<&str> {
        safe_picture(&self.picture).then_some(self.picture.as_str())
    }
}

/// A short text; anything else becomes empty.
fn text<'de, D: Deserializer<'de>>(deserializer: D) -> Result<String, D::Error> {
    let lines = text_list(deserializer)?;
    Ok(lines.into_iter().next().unwrap_or_default())
}

/// Rooms keep their order. One without an id or title, or with an id already
/// used, is left out: a start must never mean two places.
fn rooms<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<RestorationRoom>, D::Error> {
    let serde_json::Value::Array(items) = serde_json::Value::deserialize(d)? else {
        return Ok(Vec::new());
    };
    let mut seen = std::collections::HashSet::new();
    Ok(items
        .into_iter()
        .take(MAX_ROOMS)
        .filter_map(|item| serde_json::from_value::<RestorationRoom>(item).ok())
        .filter(|room| !room.id.is_empty() && !room.title.trim().is_empty())
        .filter(|room| seen.insert(room.id.clone()))
        .collect())
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
struct Saves {
    #[serde(default, rename = "try", deserialize_with = "lenient_text")]
    on_try: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct KnownRestoration {
    #[serde(default, deserialize_with = "lenient_text")]
    origin: String,
    #[serde(default, deserialize_with = "text_list")]
    pub origin_note: Vec<String>,
    /// How it is brought back, in plain words.
    #[serde(default, deserialize_with = "text_list")]
    pub change: Vec<String>,
    #[serde(default, deserialize_with = "text_list")]
    credit: Vec<String>,
    #[serde(default, deserialize_with = "text_list")]
    link: Vec<String>,
    #[serde(default, deserialize_with = "text_list")]
    licence: Vec<String>,
    #[serde(default, rename = "use", deserialize_with = "lenient_text")]
    purpose: String,
    /// What a player will notice.
    #[serde(default, deserialize_with = "text_list")]
    pub notice: Vec<String>,
    #[serde(default, deserialize_with = "text_list")]
    pub tested: Vec<String>,
    #[serde(default, deserialize_with = "text_list")]
    pub not_tested: Vec<String>,
    #[serde(default, deserialize_with = "text_list")]
    pub known_issues: Vec<String>,
    /// Abilities the emulator must have, in the shared vocabulary.
    #[serde(default, deserialize_with = "text_list")]
    pub needs: Vec<String>,
    /// Why one exact emulator build is needed, when it is.
    #[serde(default, deserialize_with = "text_list")]
    pub pinned_build: Vec<String>,
    #[serde(default, deserialize_with = "lenient_text")]
    enhancement: String,
    #[serde(default, deserialize_with = "text_list")]
    pub save_note: Vec<String>,
    #[serde(default, deserialize_with = "lenient_list")]
    pub versions: Vec<RestorationVersion>,
    #[serde(default, deserialize_with = "rooms")]
    pub rooms: Vec<RestorationRoom>,
    #[serde(default, deserialize_with = "lenient_object")]
    saves: Saves,
}

/// A part that is not understood becomes empty instead of losing the entry.
fn lenient_object<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: serde::de::DeserializeOwned + Default,
{
    let value = serde_json::Value::deserialize(deserializer)?;
    Ok(serde_json::from_value(value).unwrap_or_default())
}

fn lenient_list<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<RestorationVersion>, D::Error> {
    let serde_json::Value::Array(items) = serde_json::Value::deserialize(d)? else {
        return Ok(Vec::new());
    };
    Ok(items
        .into_iter()
        .take(32)
        .filter_map(|item| serde_json::from_value(item).ok())
        .collect())
}

/// An entry that carries the object at all is a restoration, even when the
/// object itself cannot be read: then everything about it is not stated.
pub(super) fn optional<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<KnownRestoration>, D::Error> {
    let value = serde_json::Value::deserialize(deserializer)?;
    if value.is_null() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_value(value).unwrap_or_default()))
}

fn stated(lines: &[String]) -> Option<&str> {
    lines
        .iter()
        .map(|line| line.trim())
        .find(|line| !line.is_empty())
}

impl KnownRestoration {
    pub fn origin(&self) -> RestorationOrigin {
        match self.origin.as_str() {
            "original" => RestorationOrigin::Original,
            "our_change" => RestorationOrigin::OurChange,
            "community" => RestorationOrigin::Community,
            _ => RestorationOrigin::Unknown,
        }
    }

    /// Made for a normal playthrough; anything else is only a quick look.
    pub fn whole_game(&self) -> bool {
        self.purpose == "whole_game"
    }

    pub fn credit(&self) -> Option<&str> {
        stated(&self.credit)
    }

    /// Only an ordinary web address is ever offered to open.
    pub fn link(&self) -> Option<&str> {
        stated(&self.link)
            .filter(|link| link.starts_with("https://") && !link.contains(char::is_whitespace))
    }

    pub fn licence(&self) -> Option<&str> {
        stated(&self.licence)
    }

    pub fn try_saves(&self) -> TrySaves {
        match self.saves.on_try.as_str() {
            "separate" => TrySaves::Separate,
            "none" => TrySaves::None,
            _ => TrySaves::NotStated,
        }
    }

    /// Why this may not be started at all, whatever game and emulator are
    /// there. Other people's work needs its credit, source and licence.
    pub fn blocked(&self) -> Option<&'static str> {
        (self.origin() == RestorationOrigin::Community
            && (self.credit().is_none() || self.link().is_none() || self.licence().is_none()))
        .then_some("You can read about this one, but it can't be started until its author, source and licence are all recorded.")
    }

    /// Whether it may ever be offered as an optional enhancement: fully
    /// validated, made for the whole game, with its effect on saves stated.
    /// This is permission to show a switch, never to turn it on.
    pub fn may_keep_on(&self) -> bool {
        self.enhancement == "validated"
            && self.whole_game()
            && stated(&self.save_note).is_some()
            && self.origin() != RestorationOrigin::Unknown
            && self.blocked().is_none()
    }
}

impl KnownDiscovery {
    /// Why this entry may not be started, when its restoration says so.
    pub fn restoration_blocked(&self) -> Option<&'static str> {
        self.restoration.as_ref()?.blocked()
    }
}

#[cfg(test)]
mod tests {
    use super::super::parse_known_discoveries;
    use super::*;

    fn read(restoration: &str) -> KnownRestoration {
        let list = format!(
            r#"{{"version":2,"entries":[{{"id":"r","system":"s","game":"g","tier":"verified","title":"t","restoration":{restoration}}}]}}"#
        );
        let list = parse_known_discoveries(list.as_bytes()).unwrap();
        list.search("", 5)[0].restoration.clone().unwrap()
    }

    #[test]
    fn anything_missing_or_unknown_is_never_read_as_the_generous_answer() {
        for unclear in [
            "{}",
            "[]",
            "7",
            r#"{"origin":"Original","use":"all","enhancement":"yes","saves":{"try":"fine"}}"#,
            r#"{"origin":["original","community"],"use":true,"enhancement":1,"saves":"none"}"#,
            r#"{"origin":"developer","versions":"all"}"#,
        ] {
            let found = read(unclear);
            assert_eq!(found.origin(), RestorationOrigin::Unknown, "{unclear}");
            assert!(!found.whole_game(), "{unclear}");
            assert!(!found.may_keep_on(), "{unclear}");
            assert_eq!(found.try_saves(), TrySaves::NotStated, "{unclear}");
            assert!(found.versions.is_empty(), "{unclear}");
        }
    }

    #[test]
    fn an_ordinary_entry_is_not_a_restoration() {
        let list = parse_known_discoveries(
            br#"{"version":2,"entries":[{"system":"s","game":"g","tier":"verified","title":"t"},
                {"system":"s","game":"g","tier":"verified","title":"t","restoration":null}]}"#,
        )
        .unwrap();
        assert_eq!(list.len(), 2);
        assert!(list.search("", 5).iter().all(|e| e.restoration.is_none()));
    }

    #[test]
    fn all_rooms_are_read_and_an_unclear_one_is_left_out() {
        let mut rooms: Vec<serde_json::Value> = (0..81)
            .map(|i| {
                serde_json::json!({"id": format!("r{i}"), "title": format!("Room {i}"),
                    "code": "4053D32B", "picture": format!("r{i}.png")})
            })
            .collect();
        let count = |rooms: &[serde_json::Value]| {
            read(&serde_json::json!({ "rooms": rooms }).to_string())
                .rooms
                .len()
        };
        assert_eq!(count(&rooms), 81);
        rooms.push(serde_json::json!({"id": "r1", "title": "The same id again"}));
        rooms.push(serde_json::json!({"id": "x"}));
        rooms.push(serde_json::json!("text"));
        assert_eq!(count(&rooms), 81);
        let found = read(
            r#"{"rooms":[{"id":"a","title":"A","picture":"../../secret.png"},{"id":"b","title":"B","picture":"b.png"}]}"#,
        );
        assert_eq!(found.rooms[0].picture(), None);
        assert_eq!(found.rooms[1].picture(), Some("b.png"));
        assert!(read("{}").rooms.is_empty());
        assert!(read(r#"{"rooms":{"a":1}}"#).rooms.is_empty());
    }

    #[test]
    fn keeping_it_on_needs_validation_a_whole_game_and_a_save_note() {
        let full = r#"{"origin":"original","use":"whole_game","enhancement":"validated","save_note":"Your saves work as before."}"#;
        assert!(read(full).may_keep_on());
        for (from, to) in [
            ("whole_game", "demo"),
            ("validated", "tested"),
            ("Your saves work as before.", " "),
            ("original", "unknown"),
            ("original", "community"),
        ] {
            let less = full.replace(from, to);
            assert!(!read(&less).may_keep_on(), "{less}");
        }
    }

    #[test]
    fn community_work_needs_credit_source_and_licence_before_it_can_start() {
        let full = r#"{"origin":"community","credit":"A. Maker","link":"https://example.org/p","licence":"MIT"}"#;
        assert_eq!(read(full).blocked(), None);
        for (from, to) in [
            ("A. Maker", ""),
            ("https://example.org/p", "file:///etc/passwd"),
            ("MIT", ""),
        ] {
            assert!(read(&full.replace(from, to)).blocked().is_some(), "{from}");
        }
        assert_eq!(read(r#"{"origin":"original"}"#).blocked(), None);
    }
}
