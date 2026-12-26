//! Which of the player's games a Museum exhibit can be explored with.
//!
//! One rule ([`reach`]) decides for every Explore button: on an exhibit, in
//! Game Details and in the Cheats Centre. It reads the matches the Museum has
//! already worked out ([`super::museum_library`]) and hashes nothing;
//! `research_launch::prepare` still checks the game itself before it starts.
use std::collections::HashMap;
use std::path::PathBuf;

use archivefs_core::patch_manager::{
    EXPLORE_MAME, KnownAccess, KnownDiscovery, KnownExploration, KnownFit, KnownGap, KnownLoading,
    KnownTier,
};

use super::library::Game;

/// Programs whose games are discs or folders, of which the library rarely has
/// the checksum, and the NES cores, whose list counts some games without the
/// file's header. Explore works it out first and refuses any other version.
const CHECKED_FIRST: [&str; 6] = [
    "pcsx_rearmed_libretro",
    "pcsx2",
    "scummvm",
    EXPLORE_MAME,
    "fceumm_libretro",
    "mesen_libretro",
];

/// How far one copy gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Reach {
    /// Its saved checksum is the one the exhibit was verified on.
    Exact,
    /// Nothing speaks against it; the checksum is worked out before it starts.
    CheckFirst,
    No,
}

pub(super) fn reach(entry: &KnownDiscovery, fit: KnownFit) -> Reach {
    let checked = |launch: &archivefs_core::patch_manager::KnownLaunch| {
        CHECKED_FIRST.contains(&launch.core.as_str())
    };
    match fit {
        KnownFit::Exact => Reach::Exact,
        KnownFit::Unchecked if entry.launch.as_ref().is_some_and(checked) => Reach::CheckFirst,
        _ => Reach::No,
    }
}

/// Only a verified discovery with a recipe is offered; notes and leads that
/// merely carry launch data stay cards to read.
/// A recipe with its own steps, and every arcade one, is offered only when this
/// build can carry all of them out.
pub(super) fn explorable(entry: &KnownDiscovery) -> bool {
    entry.tier() == Some(KnownTier::Verified)
        && entry.compat_limit().is_none()
        && entry.restoration_blocked().is_none()
        && entry.launch.as_ref().is_some_and(|launch| {
            (launch.methods.is_empty() && launch.core != EXPLORE_MAME)
                || entry.access() == KnownAccess::OpensByItself
        })
}

/// The same for an exhibit, which is labelled before a copy is known: one
/// tested only in an emulator core stays on its game's own page.
pub(super) fn exhibit_explorable(entry: &KnownDiscovery) -> bool {
    explorable(entry) && entry.playable_gap().is_none()
}

/// What an exhibit is to the player, before any copy is looked at.
// Superseded on screen by the core's ActivationWay; kept for its tests.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Way {
    /// Opens inside the discovery.
    Direct,
    /// Starts the game; the steps on screen lead there.
    Guided,
    /// Puts back something the released game left out.
    Restoration,
    Read,
}

#[allow(dead_code)]
impl Way {
    pub(super) fn of(entry: &KnownDiscovery) -> Self {
        let starts_there = |launch: &archivefs_core::patch_manager::KnownLaunch| {
            launch.activation().is_some()
                || !launch.state_sha256.trim().is_empty()
                || launch.core_options.contains_key("start-number")
        };
        if entry.category == "restoration" {
            Self::Restoration
        } else if !exhibit_explorable(entry) {
            Self::Read
        } else if ["play", "straight_in"].contains(&entry.explore.as_str())
            || entry.launch.as_ref().is_some_and(starts_there)
        {
            Self::Direct
        } else {
            Self::Guided
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Direct => "Opens directly",
            Self::Guided => "Guided: follow the steps",
            Self::Restoration => "Restoration",
            Self::Read => "To read",
        }
    }
}

/// The one plain answer to "can I use this?", before any copy is looked at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Standing {
    /// Tested here, and EmuWiz can start it or add its code.
    Working,
    /// The same, but only part of what it leads to was seen working, or none yet.
    Partly,
    /// Tested here; the player does it by hand.
    Steps,
    /// Published, reported or suspected: nobody here has made it work.
    NotTested,
    /// Something is known to stop it.
    NotSupported,
}

impl Standing {
    pub(super) fn of(entry: &KnownDiscovery) -> Self {
        if entry.compat_limit().is_some()
            || entry.restoration_blocked().is_some()
            || entry.launch_unreadable
        {
            Self::NotSupported
        } else if entry.tier() != Some(KnownTier::Verified) {
            Self::NotTested
        } else if explorable(entry)
            || archivefs_core::cheat_finder::code_export::not_offered(entry).is_none()
        {
            // Its recipe is complete, it ran in the real emulator program, and
            // what it leads to was seen.
            if entry.playable_gap().is_none() && seen_working(entry) {
                Self::Working
            } else {
                Self::Partly
            }
        } else {
            Self::Steps
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Working => "Researched and verified",
            Self::Partly => "Partly verified in research",
            Self::Steps => "Tested: follow the steps",
            Self::NotTested => "Not tested",
            Self::NotSupported => "Not supported yet",
        }
    }

    pub(super) fn tone(self) -> crate::ui::page_kit::Chip {
        use crate::ui::page_kit::Chip;
        match self {
            Self::Working => Chip::Good,
            Self::Steps => Chip::Neutral,
            Self::Partly | Self::NotTested => Chip::Attention,
            Self::NotSupported => Chip::Problem,
        }
    }
}

/// What it leads to was seen in the running game, in whatever emulator.
fn seen_working(entry: &KnownDiscovery) -> bool {
    entry.exploration_level() == KnownExploration::Verified
        || entry.exploration.is_empty() && entry.verification == "emulator_verified"
}

/// How it was confirmed, in one sentence.
pub(super) fn confirmed(entry: &KnownDiscovery) -> String {
    match entry.tier() {
        Some(KnownTier::Verified) => {}
        Some(KnownTier::ResearchNote) => {
            return "Found in research. Not tried in the game here.".into();
        }
        Some(KnownTier::Lead) => return "Only suspected. Nobody has confirmed it.".into(),
        _ => return "Only reported by others. Nobody here has tried it.".into(),
    }
    let place = match entry.launch.as_ref().map_or("", |l| l.core.as_str()) {
        EXPLORE_MAME => "MAME",
        "scummvm" => "ScummVM",
        "pcsx2" => "PCSX2",
        _ if entry.loading_level() == KnownLoading::RetroArch => "RetroArch",
        "" => return "Checked here. See how it was tested.".into(),
        _ => "the emulator core only, not yet in RetroArch",
    };
    match Standing::of(entry) {
        Standing::Working | Standing::Partly if seen_working(entry) => {
            format!("Seen working in the real game, in {place}.")
        }
        Standing::Partly if entry.exploration_level() == KnownExploration::NotReproduced => {
            format!("It loads in {place}, but what it leads to could not be seen again.")
        }
        Standing::Partly if entry.exploration_level() == KnownExploration::Partly => {
            format!("Partly seen working, in {place}.")
        }
        Standing::Partly => {
            format!("It loads in {place}. What it leads to has not been checked yet.")
        }
        _ => format!("Checked in {place}."),
    }
}

/// What the player calls the thing that is checked first.
pub(super) fn checked_thing(entry: &KnownDiscovery) -> &'static str {
    match &entry.launch {
        Some(launch) if ["pcsx_rearmed_libretro", "pcsx2"].contains(&launch.core.as_str()) => {
            "disc"
        }
        _ => "game",
    }
}

/// One library game that shares an exhibit's game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OwnedCopy {
    pub title: String,
    pub path: PathBuf,
    fit: KnownFit,
    gap: Option<KnownGap>,
    /// Why its file cannot be opened now.
    away: Option<&'static str>,
}

/// What an exhibit can offer.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Offer<'a> {
    /// These copies fit: never empty, and more than one is the player's choice.
    Copies {
        copies: Vec<&'a OwnedCopy>,
        checked_first: bool,
    },
    /// None does, and why.
    No(String),
}

/// One of the player's own games, to play a discovery in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct OwnGame {
    pub title: String,
    pub file: PathBuf,
    /// Its checksum is the one the discovery was made for.
    pub exact: bool,
    /// The library's number for it, to look up its own cover.
    pub game: i64,
}

/// The library's copies of each discovery's game, for one list.
#[derive(Debug, Default)]
pub(super) struct Copies {
    /// For the exhibits Explore can open.
    explore: HashMap<String, Vec<OwnedCopy>>,
    /// For every discovery: the player's own games it may work with. Never one
    /// known to be another version.
    own: HashMap<String, Vec<OwnGame>>,
}

/// An id is not promised to be there or to be unique.
fn key(entry: &KnownDiscovery) -> String {
    [&entry.id, &entry.system, &entry.game, &entry.title]
        .map(String::as_str)
        .join("\n")
}

impl Copies {
    pub(super) fn add(
        &mut self,
        entry: &KnownDiscovery,
        game: &Game,
        fit: KnownFit,
        gap: Option<KnownGap>,
    ) {
        if fit != KnownFit::Other && game.not_here().is_none() {
            self.own.entry(key(entry)).or_default().push(OwnGame {
                title: game.title.clone(),
                file: game.archive.absolute_path.clone(),
                exact: fit == KnownFit::Exact,
                game: game.archive.id,
            });
        }
        if exhibit_explorable(entry) {
            self.explore.entry(key(entry)).or_default().push(OwnedCopy {
                title: game.title.clone(),
                path: game.archive.absolute_path.clone(),
                fit,
                gap,
                away: game.not_here(),
            });
        }
    }

    /// The player's own games to play this discovery in.
    pub(super) fn own(&self, entry: &KnownDiscovery) -> &[OwnGame] {
        self.own.get(&key(entry)).map_or(&[][..], Vec::as_slice)
    }

    /// The library game whose own cover stands in for this exhibit when it has
    /// no screenshot: an exact copy first, else the first of the player's games.
    pub(super) fn cover_game(&self, entry: &KnownDiscovery) -> Option<i64> {
        let own = self.own(entry);
        own.iter()
            .find(|game| game.exact)
            .or(own.first())
            .map(|game| game.game)
    }

    /// How well the player's best copy fits this exhibit: an exact copy beats a
    /// possible one beats the same title; no copy is `Other`.
    pub(super) fn best_fit(&self, entry: &KnownDiscovery) -> KnownFit {
        let all = self.explore.get(&key(entry)).map_or(&[][..], Vec::as_slice);
        [KnownFit::Exact, KnownFit::Partial, KnownFit::Unchecked]
            .into_iter()
            .find(|wanted| all.iter().any(|copy| copy.fit == *wanted))
            .unwrap_or(KnownFit::Other)
    }

    /// Where an exhibit goes in its room: what can be opened now comes first,
    /// then what another game would open, then what is only for reading.
    pub(super) fn place(&self, entry: &KnownDiscovery) -> u8 {
        if !exhibit_explorable(entry) {
            return if entry.tier() == Some(KnownTier::Verified) {
                2
            } else {
                3
            };
        }
        u8::from(!matches!(self.offer(entry), Offer::Copies { .. }))
    }

    /// An exact copy is always preferred to one that has to be checked.
    pub(super) fn offer(&self, entry: &KnownDiscovery) -> Offer<'_> {
        let all = self.explore.get(&key(entry)).map_or(&[][..], Vec::as_slice);
        for wanted in [Reach::Exact, Reach::CheckFirst] {
            let copies: Vec<&OwnedCopy> = all
                .iter()
                .filter(|copy| copy.away.is_none() && reach(entry, copy.fit) == wanted)
                .collect();
            if !copies.is_empty() {
                return Offer::Copies {
                    copies,
                    checked_first: wanted == Reach::CheckFirst,
                };
            }
        }
        let away = all
            .iter()
            .filter(|copy| reach(entry, copy.fit) != Reach::No);
        if let Some((copy, why)) = away.filter_map(|copy| Some((copy, copy.away?))).next() {
            return Offer::No(format!(
                "Your copy cannot be opened now: {why} ({}).",
                copy.title
            ));
        }
        let nearest = all.iter().min_by_key(|copy| copy.fit);
        Offer::No(match nearest.and_then(|copy| copy.gap.as_ref()) {
            Some(gap) => gap.explain(),
            None => format!(
                "None of your games match. This needs {} ({}).",
                entry.game, entry.system
            ),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gui_v2::library::{Library, VerifiedContent};
    use crate::gui_v2::museum_library::look;
    use crate::gui_v2::tests::archive;
    use archivefs_core::patch_manager::{KnownDiscoveries, parse_known_discoveries};

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn list(system: &str, core: &str) -> KnownDiscoveries {
        let text = serde_json::json!({"version": 2, "entries": [{
            "id": "warp", "system": system, "game": "Zed (USA)", "title": "Warp room",
            "tier": "verified", "sha1": SHA, "verification": "retroarch_verified",
            "launch": {"core": core, "rom_sha1": SHA},
        }]});
        parse_known_discoveries(text.to_string().as_bytes()).unwrap()
    }

    fn library(platform: &str, names: &[&str]) -> Library {
        let mut library = Library::new(
            (1..)
                .zip(names)
                .map(|(id, name)| archive(id, name, Some(platform)))
                .collect(),
        );
        for (at, game) in library.games.iter_mut().enumerate() {
            game.archive.absolute_path = format!("/games/{at}/{}", game.title).into();
        }
        library
    }

    fn identify(game: &mut Game, sha1: &str) {
        game.verified_content = Some(Box::new(VerifiedContent {
            names: Vec::new(),
            sha1: Some(sha1.into()),
            sha256: None,
        }));
    }

    /// The folders offered and whether they are checked first, or the reason.
    fn offered(list: &KnownDiscoveries, library: &Library) -> Result<(Vec<String>, bool), String> {
        let answer = look(library, list);
        match answer.copies.offer(list.search("", 9)[0]) {
            Offer::Copies {
                copies,
                checked_first,
            } => {
                let path = |copy: &&OwnedCopy| {
                    let folder = copy.path.parent().unwrap();
                    folder.file_name().unwrap().to_string_lossy().into_owned()
                };
                Ok((copies.iter().map(path).collect(), checked_first))
            }
            Offer::No(why) => Err(why),
        }
    }

    #[test]
    fn the_exact_copy_is_chosen_and_several_exact_ones_are_the_players_choice() {
        let list = list("Sega - Mega Drive - Genesis", "genesis_plus_gx_libretro");
        let mut games = library("MegaDrive", &["Zed (USA)", "renamed", "Zed (Europe)"]);
        identify(&mut games.games[1], SHA);
        assert_eq!(offered(&list, &games), Ok((vec!["1".into()], false)));
        identify(&mut games.games[0], SHA);
        let both = Ok((vec!["0".into(), "1".into()], false));
        assert_eq!(offered(&list, &games), both);
    }

    #[test]
    fn a_cartridge_that_is_not_confirmed_is_explained_and_never_offered() {
        let list = list("Sega - Mega Drive - Genesis", "genesis_plus_gx_libretro");
        let why = |names: &[&str]| offered(&list, &library("MegaDrive", names)).unwrap_err();
        assert!(why(&["Zed (USA)"]).contains("Identify it"));
        assert!(why(&["Zed (Europe)"]).contains("another region"));
        assert!(why(&["Other (USA)"]).contains("This needs Zed (USA)"));
        assert!(why(&[]).contains("None of your games match"));
        let mut other = library("MegaDrive", &["Zed (USA)"]);
        identify(&mut other.games[0], &"f".repeat(40));
        assert!(offered(&list, &other).unwrap_err().contains("checksum"));
    }

    #[test]
    fn a_nes_game_with_another_checksum_is_checked_first() {
        let list = list("Nintendo - Nintendo Entertainment System", "mesen_libretro");
        let mut games = library("NES", &["Zed (USA)"]);
        identify(&mut games.games[0], &"f".repeat(40));
        assert_eq!(offered(&list, &games), Ok((vec!["0".into()], true)));
        let mut other = library("NES", &["Zed (Europe)"]);
        identify(&mut other.games[0], &"f".repeat(40));
        assert!(
            offered(&list, &other)
                .unwrap_err()
                .contains("another region")
        );
    }

    #[test]
    fn discs_and_game_folders_without_a_checksum_are_checked_first() {
        for (system, core, platform) in [
            ("Sony - PlayStation", "pcsx_rearmed_libretro", "PSX"),
            ("Sony - PlayStation 2", "pcsx2", "PS2"),
            ("ScummVM", "scummvm", "ScummVM"),
        ] {
            let list = list(system, core);
            let mut games = library(platform, &["Zed (USA)", "Zed (USA)"]);
            let both = Ok((vec!["0".into(), "1".into()], true));
            assert_eq!(offered(&list, &games), both, "{system}");
            // Once one is known to be exact, there is nothing left to ask.
            identify(&mut games.games[1], SHA);
            let exact = Ok((vec!["1".into()], false));
            assert_eq!(offered(&list, &games), exact, "{system}");
        }
    }

    #[test]
    fn what_can_be_opened_now_comes_first() {
        let list = list("Sega - Mega Drive - Genesis", "genesis_plus_gx_libretro");
        let place = |games: &Library| {
            let answer = look(games, &list);
            answer.copies.place(list.search("", 9)[0])
        };
        let mut owned = library("MegaDrive", &["Zed (USA)"]);
        identify(&mut owned.games[0], SHA);
        let other = library("MegaDrive", &["Zed (Europe)"]);
        assert!(place(&owned) < place(&other));
        assert_eq!(place(&other), place(&library("MegaDrive", &[])));
    }

    #[test]
    fn every_discovery_has_one_plain_standing_and_only_proven_ones_say_working() {
        let base = |more: serde_json::Value| {
            let mut json = serde_json::json!({
                "id": "a", "system": "Sega - Mega Drive - Genesis", "game": "Zed (USA)",
                "title": "Warp", "tier": "verified", "sha1": SHA,
                "verification": "retroarch_verified",
                "native": {"format": "retroarch_cht", "code": "ABCD-1234"},
                "launch": {"core": "genesis_plus_gx_libretro", "rom_sha1": SHA,
                           "verified_with": "RetroArch 1.22.2"},
            });
            for (key, value) in more.as_object().unwrap() {
                json[key] = value.clone();
            }
            Standing::of(&serde_json::from_value(json).unwrap())
        };
        let seen = serde_json::json!({"exploration": "verified"});
        assert_eq!(base(seen), Standing::Working);
        // Only in the test host so far, however well it went there.
        let host = serde_json::json!({
            "exploration": "verified", "verification": "emulator_verified"
        });
        assert_eq!(base(host), Standing::Partly);
        for part in ["partly", "not_reproduced", "untested", ""] {
            let part = serde_json::json!({"exploration": part});
            assert_eq!(base(part), Standing::Partly);
        }
        assert_eq!(base(serde_json::json!({"launch": null})), Standing::Steps);
        assert_eq!(
            base(serde_json::json!({"compat_issue": "The core cannot draw it"})),
            Standing::NotSupported
        );
        for tier in ["known_untested", "lead", "research_note"] {
            assert_eq!(base(serde_json::json!({"tier": tier})), Standing::NotTested);
        }
    }

    /// Also a discovery Explore cannot open leads to the player's own game, and
    /// never to one known to be another version.
    #[test]
    fn a_discovery_to_read_still_names_the_players_own_game() {
        let list = list("Sega - Mega Drive - Genesis", "genesis_plus_gx_libretro");
        let mut library = library("MegaDrive", &["Zed (USA)"]);
        let entry = list.search("", 1)[0].clone();
        assert_eq!(look(&library, &list).copies.own(&entry).len(), 1);
        identify(&mut library.games[0], &"f".repeat(40));
        assert!(look(&library, &list).copies.own(&entry).is_empty());
    }

    /// An exhibit without a screenshot borrows the cover of the player's own
    /// game: the exact copy when there is one, never a game of another version.
    #[test]
    fn the_cover_comes_from_the_players_own_exact_copy_first() {
        let list = list("Sega - Mega Drive - Genesis", "genesis_plus_gx_libretro");
        let none = library("MegaDrive", &["Other game"]);
        let mut games = library("MegaDrive", &["Zed (USA)", "Zed (USA)"]);
        let entry = list.search("", 1)[0].clone();
        assert_eq!(look(&games, &list).copies.cover_game(&entry), Some(1));
        identify(&mut games.games[1], SHA);
        assert_eq!(look(&games, &list).copies.cover_game(&entry), Some(2));
        assert_eq!(look(&none, &list).copies.cover_game(&entry), None);
    }

    #[test]
    fn exhibits_say_how_they_open() {
        let way = |extra: serde_json::Value| {
            let mut entry = serde_json::json!({
                "id": "warp", "system": "ScummVM", "game": "Zed", "title": "Warp room",
                "tier": "verified", "sha1": SHA, "verification": "launch_verified",
                "launch": {"core": "scummvm", "rom_sha1": SHA},
            });
            for (key, value) in extra.as_object().unwrap() {
                entry[key] = value.clone();
            }
            let text = serde_json::json!({"version": 2, "entries": [entry]}).to_string();
            let list = parse_known_discoveries(text.as_bytes()).unwrap();
            Way::of(list.search("", 9)[0])
        };
        assert_eq!(way(serde_json::json!({})), Way::Guided);
        assert_eq!(way(serde_json::json!({"explore": "play"})), Way::Direct);
        let numbered = serde_json::json!({"launch": {
            "core": "scummvm", "rom_sha1": SHA, "core_options": {"start-number": "193"}}});
        assert_eq!(way(numbered), Way::Direct);
        let untested = serde_json::json!({"verification": "emulator_verified"});
        assert_eq!(way(untested), Way::Read);
        assert_eq!(way(serde_json::json!({"launch": null})), Way::Read);
        let restored = serde_json::json!({"category": "restoration"});
        assert_eq!(way(restored), Way::Restoration);
    }

    #[test]
    fn a_copy_on_storage_that_is_away_is_named_not_started() {
        let list = list("ScummVM", "scummvm");
        let mut games = library("ScummVM", &["Zed (USA)"]);
        games.games[0].storage = Some(archivefs_core::catalogue_health::FolderState::Away);
        assert!(
            offered(&list, &games)
                .unwrap_err()
                .contains("not connected")
        );
    }
}
