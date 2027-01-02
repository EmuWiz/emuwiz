//! The one status of catalogues and identification.
//!
//! The catalogue page, Activity and Mr Wizzy all read this and count nothing
//! themselves: what is going on, why it waits, the numbers, what needs the
//! person, and the one next step. There is no drawing in it. The sentences
//! are here too, so that every place says the same.
use std::path::{Path, PathBuf};

use super::catalogue_change::ChangeTally;
use super::catalogue_overview::{
    CatalogueOverview, OldEntry, ProblemKind, SwitchedOff, SystemChoice,
};
use super::collection_counts::{Buckets, CollectionCounts, WaitingFor};
use super::tosec_release_pack::attempts::{AttemptState, ImportAttempt};
use super::tosec_release_pack::change::PackChange;
use crate::game_identity::IdentityPlatform;
use serde::{Deserialize, Serialize};

/// How far a count of the games is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CountAt {
    /// Games, saved results and catalogues looked at so far.
    LookedAt(u64),
    /// Nothing has moved for long: some storage does not answer.
    StandsStill,
}

/// What is known when the status is made. Everything has been counted
/// before, on a worker; making the status only puts it together.
#[derive(Debug, Clone, Default)]
pub struct StatusFacts {
    pub work: Option<Work>,
    pub hold: Option<HoldReason>,
    /// `None` until counted: a zero is never shown for "not counted yet".
    pub catalogues: Option<CatalogueOverview>,
    pub games: Option<GameCounts>,
    /// `games` is the last known count and a newer one is on its way.
    pub games_updating: bool,
    /// How far that newer count is; `None` while it has not begun.
    pub games_count_at: Option<CountAt>,
    /// A newer count waits until the running game has ended.
    pub games_wait_for_game: bool,
    /// `games` was counted before EmuWiz was started this time.
    pub games_last_known: bool,
    /// The catalogues changed after `systems_without_catalogue` was counted:
    /// which of them the games wait for is not known now, and a number made of
    /// both would be wrong.
    pub lists_outdated: bool,
    /// The library was loaded again after that count, or the count is from
    /// before this start: the last number is shown as such. A button that
    /// acts on it names the lists as they are now, so it stays usable.
    pub lists_last_known: bool,
    /// Counting them failed, so "counting" would be wrong as well.
    pub catalogues_unreadable: bool,
    pub games_unreadable: bool,
    pub systems_without_catalogue: Vec<SystemWithoutCatalogue>,
    pub unfinished_imports: Vec<ImportAttempt>,
    /// An imported pack whose catalogues no game is checked against yet.
    pub ready_pack: Option<ReadyPack>,
    /// What the last change of the catalogues did to the results.
    pub change: Option<ChangeTally>,
    /// The catalogues EmuWiz downloads itself.
    pub downloads: Downloads,
}

/// A pack that is imported and waits for the person to start using it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyPack {
    pub pack_id: String,
    /// The catalogues in it that are ticked.
    pub catalogues: usize,
    /// What using it changes in the list.
    pub change: PackChange,
}

impl ReadyPack {
    /// What the page says beside TOSEC. `installed`: how many of its
    /// catalogues are in use.
    pub fn line(&self, installed: usize) -> String {
        match (installed, self.change.newer) {
            (0, _) => format!(
                "Your TOSEC pack is ready: {}.",
                counted(self.catalogues, "catalogue", "catalogues")
            ),
            (_, 0) => "A TOSEC pack with more catalogues is ready.".into(),
            _ => "A newer TOSEC pack is ready.".into(),
        }
    }
}

/// Work under way, with real numbers where the total is known.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Work {
    pub kind: WorkKind,
    pub done: usize,
    /// `None`: how much there is to do is not known.
    pub total: Option<usize>,
    /// The file or system it is at.
    pub at: Option<String>,
    pub can_cancel: bool,
    /// Cancel was asked for; it ends in a moment.
    pub stopping: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkKind {
    /// Importing a catalogue pack; `step` says which part.
    ImportingPack {
        step: String,
    },
    CheckingForUpdates,
    DownloadingUpdates,
    CheckingCatalogues,
    IdentifyingGames,
    CheckingSavedResults,
    /// Other catalogue work, in its own words.
    Other {
        what: String,
    },
}

impl Work {
    pub fn sentence(&self) -> String {
        if self.stopping {
            return "Stopping\u{2026} it ends in a moment. Finished results are kept.".into();
        }
        let what = match &self.kind {
            WorkKind::ImportingPack { step } => format!("Importing a catalogue pack: {step}"),
            WorkKind::CheckingForUpdates => "Checking for catalogue updates".into(),
            WorkKind::DownloadingUpdates => "Downloading catalogue updates".into(),
            WorkKind::CheckingCatalogues => "Checking your catalogues".into(),
            WorkKind::IdentifyingGames => "Identifying games".into(),
            WorkKind::CheckingSavedResults => "Checking saved results again".into(),
            WorkKind::Other { what } => what.trim_end_matches('.').to_string(),
        };
        let numbers = match self.total {
            Some(total) => format!(", {} of {}", number(self.done), number(total)),
            None => String::new(),
        };
        let at = self
            .at
            .as_ref()
            .map(|at| format!(" ({at})"))
            .unwrap_or_default();
        format!("{what}{numbers}{at}.")
    }
}

/// Why identification does not run although there may be something to do.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HoldReason {
    /// A game or an emulator is running.
    GameRunning {
        game: String,
    },
    /// The person pressed Pause.
    PausedByYou,
    /// Automatic identification is switched off.
    SwitchedOff,
    OtherLibraryWork,
    /// The last run could not go on; it tries again by itself.
    TriesAgain {
        why: String,
    },
}

impl HoldReason {
    pub fn sentence(&self) -> String {
        match self {
            Self::GameRunning { game } => format!(
                "Identification is paused {}",
                super::gaming_guard::paused_because(game)
            ),
            Self::PausedByYou => {
                "Identification is paused because you paused it. Finished results are kept.".into()
            }
            Self::SwitchedOff => {
                "Automatic identification is switched off, so games are checked only when you ask."
                    .into()
            }
            Self::OtherLibraryWork => {
                "Identification waits for other library work to finish, then carries on by itself."
                    .into()
            }
            Self::TriesAgain { why } => format!(
                "Identification waits and tries again by itself: {}.",
                why.trim().trim_end_matches('.')
            ),
        }
    }

    /// What the person can do about it now, where there is something.
    pub fn step(&self) -> Option<Step> {
        match self {
            // Gaming mode is the person's own word: ended by its switch.
            Self::GameRunning { game } if super::gaming_guard::is_gaming_mode(game) => None,
            Self::GameRunning { .. } => Some(Step::IdentifyAnyway),
            Self::PausedByYou => Some(Step::ResumeIdentification),
            Self::SwitchedOff => Some(Step::SwitchIdentificationOn),
            Self::OtherLibraryWork | Self::TriesAgain { .. } => None,
        }
    }
}

/// The games of the library, each in exactly one part.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GameCounts {
    pub games: usize,
    /// Of `games`: installed by an emulator itself, which no catalogue lists.
    /// The other games are each in one of the parts that follow.
    pub installed: usize,
    /// Switch updates and DLC: listed, but in none of the numbers here.
    pub updates_and_dlc: usize,
    /// A catalogue lists exactly this file, and it is unchanged since.
    pub verified: usize,
    /// The same, on storage that cannot show whether the file changed since.
    pub matched_before: usize,
    /// Of both: by an earlier revision of their catalogue; checked again with
    /// the one in use now, and counted until then.
    pub by_older_revision: usize,
    /// Recognised by ScummVM's own detector from the game folder's files.
    /// Identified, but not matched to a catalogue entry.
    pub by_scummvm: usize,
    /// Checked as whole sets against an arcade list.
    pub arcade_sets: usize,
    /// Of those: complete sets.
    pub arcade_complete: usize,
    /// Checked, and no catalogue settles them.
    pub checked_without_match: usize,
    pub need_choice: usize,
    /// Not checked yet, or to be checked again; EmuWiz does it by itself.
    pub to_check: usize,
    /// Of `to_check`: the last try did not finish, and the next one waits.
    pub tried_again: usize,
    /// Cannot be checked now: no catalogue, no system, or no file.
    pub waiting: usize,
    /// Why those wait.
    pub why_waiting: WhyWaiting,
    /// Old places a file has left; not part of `games`.
    pub moved: usize,
    /// Checked since EmuWiz was opened, and how many of those are verified,
    /// also when they were before.
    pub checked_now: usize,
    pub verified_now: usize,
}

/// One of the parts the games of the library are in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamePart {
    pub what: &'static str,
    pub games: String,
    /// Why, in a word or two, where the number alone says too little.
    pub short: Option<String>,
    /// What the number means.
    pub why: String,
}

const ARCADE_FILES: &str = "Arcade files";

/// See [`WorkflowStatus::game_parts`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameParts {
    /// "1,200 games".
    pub all: String,
    pub parts: Vec<GamePart>,
    /// Empty when there is nothing to add.
    pub note: String,
}

/// Why games cannot be checked now. All zero in a count that was kept by a
/// version that did not note it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WhyWaiting {
    /// No normal game list in use covers their system or their kind of file.
    pub no_catalogue: usize,
    pub system_unknown: usize,
    pub file_away: usize,
    /// Read only when the person allows it.
    pub on_network: usize,
}

impl WhyWaiting {
    /// What most of them wait for. `None` when none waits.
    fn in_a_word(&self) -> Option<String> {
        let all = [
            (self.no_catalogue, "for a catalogue"),
            (self.system_unknown, "for their system"),
            (self.file_away, "for their drive"),
            (self.on_network, "on network storage"),
        ];
        let most = all.iter().max_by_key(|(games, _)| *games)?;
        let others = all.iter().filter(|(games, _)| *games > 0).count() > 1;
        (most.0 > 0).then(|| match others {
            true => format!("mostly {}", most.1),
            false => most.1.to_string(),
        })
    }
}

impl GameCounts {
    pub fn from_collection(counts: &CollectionCounts) -> Self {
        let all = &counts.all;
        let wait = |why| all.waiting.get(&why).copied().unwrap_or(0);
        // Games that special lists do not name wait for a normal one. Those
        // still to be compared with them are to check, like all others.
        let (no_match, unsettled) = counts.compared_with_special_lists();
        let compared = no_match + unsettled;
        let checked = all.checked_no_match + all.checked_unsettled;
        let waiting = all.waiting_total() + all.unplaced;
        Self {
            // An old place of a file is no game: it would be in the total and
            // in none of the parts shown beside it.
            games: all.current_games.saturating_sub(all.file_moved) + counts.installed_games,
            installed: counts.installed_games,
            // Only those that are here, as the pages count games.
            updates_and_dlc: counts
                .updates_and_dlc
                .saturating_sub(counts.updates_and_dlc_missing),
            verified: all.verified.saturating_sub(all.verified_unconfirmed),
            matched_before: all.verified_unconfirmed,
            by_older_revision: all.verified_by_older,
            by_scummvm: all.identified_by_scummvm,
            arcade_sets: all.arcade_sets_checked,
            arcade_complete: all.arcade_sets_complete,
            checked_without_match: checked.saturating_sub(compared),
            need_choice: all.needs_choice,
            to_check: all.ready_to_check + all.tried_again_later + all.needs_checking_again,
            tried_again: all.tried_again_later + all.checked_again_later,
            waiting: waiting + compared,
            why_waiting: WhyWaiting {
                no_catalogue: wait(WaitingFor::Catalogue)
                    + wait(WaitingFor::KindNotListed)
                    + compared,
                system_unknown: wait(WaitingFor::SystemKnown),
                file_away: wait(WaitingFor::FileAccess),
                on_network: wait(WaitingFor::NetworkStorage),
            },
            moved: all.file_moved,
            checked_now: 0,
            verified_now: 0,
        }
    }
}

/// How many of the verified games stand by an earlier revision only.
fn older_revision(games: usize) -> String {
    format!(
        "{} verified by an earlier revision of {} catalogue and checked again with the new one",
        counted(games, "game is", "games are"),
        if games == 1 { "its" } else { "their" }
    )
}

/// "1,200 of 2,000 games verified.": the one sentence every page has.
pub fn verified_of(verified: usize, games: usize) -> String {
    format!(
        "{} of {} verified.",
        number(verified),
        counted(games, "game", "games")
    )
}

/// What the library on screen can say about its verified games.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum VerifiedNow {
    /// Still being read: no number is known yet.
    #[default]
    Reading,
    /// The saved results could not be read: there is no number.
    NotRead,
    /// Read, and there is no game.
    NoGames,
    Known {
        verified: usize,
        games: usize,
    },
    /// Read, and some games that were verified wait for a drive that is not
    /// connected: they cannot be proven now, so they are said and never
    /// counted as "0".
    Waiting {
        verified: usize,
        games: usize,
        waiting: usize,
    },
}

impl VerifiedNow {
    /// The number, where there is one: never 0 for "not known".
    pub fn number(self) -> Option<usize> {
        match self {
            Self::Known { verified, .. } => Some(verified),
            // None are proven now but some wait for a drive: not "0".
            Self::Waiting { verified: 0, .. } => None,
            Self::Waiting { verified, .. } => Some(verified),
            Self::NoGames => Some(0),
            Self::Reading | Self::NotRead => None,
        }
    }

    /// The sentence every page has. `last`: verified games and all games of
    /// the last count, never shown as the state of now. `None` without games.
    pub fn sentence(self, last: Option<(usize, usize)>) -> Option<String> {
        let last = last.filter(|(_, games)| *games > 0);
        let last = last.map(|(verified, games)| verified_of(verified, games));
        Some(match (self, last) {
            (Self::Known { verified, games }, _) => verified_of(verified, games),
            (
                Self::Waiting {
                    verified,
                    games,
                    waiting,
                },
                _,
            ) => {
                if verified == 0 {
                    // Never a bare "0 of N" while verified games are away.
                    format!(
                        "{} of {} were verified and wait for their drive.",
                        number(waiting),
                        counted(games, "game", "games")
                    )
                } else {
                    format!(
                        "{} {} more were verified and wait for their drive.",
                        verified_of(verified, games),
                        number(waiting)
                    )
                }
            }
            (Self::NoGames, _) => return None,
            (Self::Reading, Some(last)) => {
                format!("{last} Last known: the saved results are still being read.")
            }
            (Self::Reading, None) => {
                "Checking\u{2026} EmuWiz is reading which of your games are verified.".into()
            }
            (Self::NotRead, Some(last)) => {
                format!("{last} Last known: the saved results could not be read just now.")
            }
            (Self::NotRead, None) => {
                "EmuWiz could not read which of your games are verified.".into()
            }
        })
    }
}

/// Follows a number of games: ", plus 2 updates and DLC", or nothing for none.
pub fn plus_updates_and_dlc(left_out: usize) -> String {
    match left_out {
        0 => String::new(),
        1 => ", plus 1 update or DLC".into(),
        some => format!(", plus {} updates and DLC", number(some)),
    }
}

/// "12 installed games, not checked against catalogues".
pub fn installed_games(games: usize) -> String {
    format!(
        "{}, not checked against catalogues",
        counted(games, "installed game", "installed games")
    )
}

/// The last count, kept so that a start shows it at once.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LastCount {
    pub games: GameCounts,
    pub systems_without_catalogue: Vec<SystemWithoutCatalogue>,
    pub change: Option<ChangeTally>,
}

impl LastCount {
    pub fn from_collection(counts: &CollectionCounts) -> Self {
        Self {
            games: GameCounts::from_collection(counts),
            systems_without_catalogue: systems_without_catalogue(counts),
            change: counts.change,
        }
    }

    /// `None` when there is none, or it cannot be read: then it is counted.
    pub fn load(path: &Path) -> Option<Self> {
        serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
    }

    pub fn save(&self, path: &Path) -> crate::Result<()> {
        crate::atomic_write_text(path, &serde_json::to_string(self).unwrap_or_default())
    }
}

/// A system in the library with games that no normal game list covers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemWithoutCatalogue {
    pub system: String,
    pub games: usize,
    /// One is in use for the system, but does not name this kind of file.
    #[serde(default)]
    pub has_normal_list: bool,
}

/// Who publishes the normal game list of `system`, and where.
pub fn normal_list_from(system: &str) -> Option<(&'static str, &'static str)> {
    let nothing = crate::identity_attention::ReferenceInventory::default();
    let support =
        super::catalogue_support::platform_catalogue_support(system, &nothing, &Default::default());
    Some((support.ecosystems.first()?.label(), support.source_link?))
}

/// The systems whose games wait for a catalogue, most games first.
pub fn systems_without_catalogue(counts: &CollectionCounts) -> Vec<SystemWithoutCatalogue> {
    let mut systems: Vec<_> = counts
        .by_system
        .iter()
        .filter_map(|(system, part)| {
            let normal_list = counts.lists_for(system).map(|lists| lists.normal);
            let mut games = [WaitingFor::Catalogue, WaitingFor::KindNotListed]
                .iter()
                .filter_map(|why| part.waiting.get(why).copied())
                .reduce(|one, other| one + other);
            if normal_list == Some(false) {
                *games.get_or_insert(0) += part.checked_no_match + part.checked_unsettled;
            }
            let games = games.filter(|games| *games > 0)?;
            Some(SystemWithoutCatalogue {
                system: system.clone(),
                games,
                has_normal_list: normal_list == Some(true),
            })
        })
        .collect();
    systems.sort_by(|a, b| b.games.cmp(&a.games).then_with(|| a.system.cmp(&b.system)));
    systems
}

/// What came of systems whose only catalogues are the new ones: how many of
/// their games were checked and, when not all are verified, why. A catalogue in
/// use is easily taken for verified games. `None` while nothing was checked.
pub fn first_catalogues_line<'a>(systems: impl IntoIterator<Item = &'a Buckets>) -> Option<String> {
    let (mut verified, mut others) = (0, 0);
    let (mut to_check, mut later) = (0, 0);
    let mut why: std::collections::BTreeMap<&str, usize> = Default::default();
    for part in systems {
        verified += part.verified;
        let again = part.needs_checking_again;
        to_check += part.ready_to_check + again.saturating_sub(part.checked_again_later);
        later += part.tried_again_later + part.checked_again_later;
        let reasons = [
            ("not listed in them", part.checked_no_match),
            ("more than one entry fits", part.needs_choice),
            ("checked as whole arcade sets", part.arcade_sets_checked),
        ];
        let unsettled = part.unsettled_reasons.iter();
        for (reason, games) in reasons
            .into_iter()
            .chain(unsettled.map(|(reason, games)| (of_several(reason), *games)))
            .filter(|(_, games)| *games > 0)
        {
            *why.entry(reason).or_default() += games;
            others += games;
        }
    }
    if verified + others == 0 {
        return None;
    }
    let mut line = format!(
        "{} {} with the new catalogues: ",
        if to_check > 0 {
            "So far checked"
        } else {
            "Checked"
        },
        counted(verified + others, "game", "games"),
    );
    line += &match (verified, others) {
        (0, 1) => "it could not be verified".to_string(),
        (0, _) => "none could be verified".to_string(),
        (_, 0) => "all verified".to_string(),
        (n, _) => format!("{} verified", number(n)),
    };
    let mut why: Vec<_> = why.into_iter().collect();
    why.sort_by_key(|(_, games)| std::cmp::Reverse(*games));
    // The rest is under Details.
    let rest: usize = why.iter().skip(3).map(|(_, games)| games).sum();
    why.truncate(3);
    if !why.is_empty() {
        let mut why: Vec<String> = why
            .iter()
            .map(|(reason, games)| format!("{reason} ({})", number(*games)))
            .collect();
        if rest > 0 {
            why.push(format!("and {} for other reasons", number(rest)));
        }
        let others = if verified > 0 {
            " Why not the others"
        } else {
            " Why"
        };
        line += &format!(".{others}: {}", why.join("; "));
    }
    line.push('.');
    if to_check > 0 {
        line += &format!(" {} still to check.", number(to_check));
    }
    if later > 0 {
        line += &format!(
            " {} could not be read and will be tried again.",
            number(later)
        );
    }
    Some(line)
}

/// A reason that is worded for one game, where it stands for several.
fn of_several(reason: &str) -> &str {
    match reason {
        "its format is not covered by the catalogue" => "file format not covered",
        "its archive's contents could not be matched to a catalogue entry" => {
            "archive contents match no entry"
        }
        "no installed catalogue lists it in a way that can be matched" => {
            "no list gives a definite answer"
        }
        other => other,
    }
}

/// The catalogues EmuWiz downloads itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Downloads {
    pub installed: usize,
    pub not_installed: usize,
    /// A newer version is known.
    pub updates: usize,
    /// Never compared with the provider.
    pub never_compared: usize,
    pub failed: usize,
    /// Days until EmuWiz next looks for updates by itself, 0 for today.
    /// `None`: it does not, for any of them.
    pub next_check_in_days: Option<u64>,
}

/// One thing the person may want to do, with the button that does it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    pub sentence: String,
    pub step: Step,
    /// A second way to settle it.
    pub or: Option<Step>,
    /// Something is wrong or waits for the person. The others are offers:
    /// everything works without them.
    pub needed: bool,
}

impl Need {
    /// Only told under Details: nobody has to do anything about it. An offer
    /// about work that waits stays with the reason for the wait.
    pub fn in_details(&self) -> bool {
        !self.needed
            && matches!(
                self.step,
                Step::CheckForUpdates | Step::ShowUnused | Step::RemoveOldEntries { .. }
            )
    }
}

/// What a button does. Its label says that, not where it leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Reads the catalogue list and the library once more.
    ReadAgain,
    ImportPack {
        source: PathBuf,
        label: &'static str,
    },
    /// Start using the ticked catalogues of an imported pack.
    UseImported {
        pack_id: String,
    },
    CheckForUpdates,
    DownloadUpdates {
        count: usize,
    },
    RetryDownloads,
    ShowCatalogueProblems,
    /// Choose the file of this catalogue again; its old one is gone.
    FindFile {
        id: String,
        name: String,
    },
    ChooseSystems,
    /// Use these, each for the one system it names: catalogue and system.
    UseForNamedSystems {
        choices: Vec<(String, String)>,
        /// Others wait that name more than one system.
        others: bool,
    },
    /// Set the system each of these names for certain.
    SetSystems {
        ids: Vec<String>,
    },
    ChooseMatches,
    /// Switch these catalogues of the list on again.
    SwitchOn {
        ids: Vec<String>,
    },
    GetCatalogues,
    /// The catalogues the library does not need.
    ShowUnused,
    /// Take the old entries below this folder off the list, never a file.
    RemoveOldEntries {
        folder: PathBuf,
        count: usize,
    },
    /// The folder is somewhere else now.
    ChooseFolderAgain {
        folder: PathBuf,
    },
    IdentifyAnyway,
    ResumeIdentification,
    SwitchIdentificationOn,
}

impl Step {
    pub fn label(&self) -> String {
        match self {
            Self::ReadAgain => "Read them again".into(),
            Self::ImportPack { label, .. } => (*label).into(),
            Self::UseImported { .. } => "Use it".into(),
            Self::CheckForUpdates => "Check for updates".into(),
            Self::DownloadUpdates { count } => {
                format!("Download {}", counted(*count, "update", "updates"))
            }
            Self::RetryDownloads => "Try the downloads again".into(),
            Self::ShowCatalogueProblems => "Show and repair them".into(),
            Self::FindFile { .. } => "Find the file".into(),
            Self::ChooseSystems => "Review these lists".into(),
            Self::UseForNamedSystems {
                choices,
                others: false,
            } => format!("Use all {}", number(choices.len())),
            Self::UseForNamedSystems { choices, .. } => {
                format!("Use {} of them", number(choices.len()))
            }
            Self::SetSystems { ids } if ids.len() == 1 => "Set its system".into(),
            Self::SetSystems { .. } => "Set their systems".into(),
            Self::ChooseMatches => "Choose the titles".into(),
            Self::SwitchOn { ids } if ids.len() == 1 => "Switch it on".into(),
            Self::SwitchOn { .. } => "Switch them on".into(),
            Self::GetCatalogues => "Find catalogues for them".into(),
            Self::ShowUnused => "Show them".into(),
            Self::RemoveOldEntries { count: 1, .. } => "Remove this old entry".into(),
            Self::RemoveOldEntries { .. } => "Remove these old entries".into(),
            Self::ChooseFolderAgain { .. } => "Choose the folder again".into(),
            Self::IdentifyAnyway => "Identify now anyway".into(),
            Self::ResumeIdentification => "Resume".into(),
            Self::SwitchIdentificationOn => "Switch it on".into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Overall {
    Working,
    Paused,
    /// The first count is not done.
    Counting,
    NeedsYou,
    Ready,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowStatus {
    pub overall: Overall,
    /// The one sentence at the top.
    pub headline: String,
    pub work: Option<Work>,
    pub hold: Option<HoldReason>,
    pub catalogues: Option<CatalogueOverview>,
    pub games: Option<GameCounts>,
    pub games_updating: bool,
    /// How far that newer count is; `None` while it has not begun.
    pub games_count_at: Option<CountAt>,
    /// A newer count waits until the running game has ended.
    pub games_wait_for_game: bool,
    /// `games` was counted before EmuWiz was started this time.
    pub games_last_known: bool,
    /// See [`StatusFacts::lists_outdated`].
    pub lists_outdated: bool,
    /// See [`StatusFacts::lists_last_known`].
    pub lists_last_known: bool,
    pub catalogues_unreadable: bool,
    pub games_unreadable: bool,
    pub systems_without_catalogue: Vec<SystemWithoutCatalogue>,
    pub change: Option<ChangeTally>,
    pub downloads: Downloads,
    /// An imported pack that waits, and the systems it has more catalogues for.
    ready_pack: Option<(String, Vec<&'static str>)>,
    /// What is needed first, then the offers.
    pub needs: Vec<Need>,
}

/// Why EmuWiz asks before it uses catalogues whose header names a system: said
/// by the status and above the list it opens. `several`: one of them names more
/// than one system.
pub fn why_asked(number: usize, several: bool) -> String {
    let is = match number {
        1 => "It is not an ordinary game list",
        _ => "They are not ordinary game lists",
    };
    let which = match (several, number) {
        (false, _) => "",
        (true, 1) => ", or names more than one system",
        (true, _) => ", or name more than one system",
    };
    format!(
        "{is} (but updates, downloads or older dumps, for example){which}, so EmuWiz asks before using {}.",
        if number == 1 { "it" } else { "them" }
    )
}

impl WorkflowStatus {
    pub fn new(facts: StatusFacts) -> Self {
        let needs = needs(&facts);
        let needed = needs.iter().filter(|need| need.needed).count();
        let counted_all = facts.catalogues.is_some() && facts.games.is_some();
        let also = match needed {
            0 => String::new(),
            n => format!(" {}.", need_you(n)),
        };
        let (overall, headline) = if let Some(work) = &facts.work {
            (
                Overall::Working,
                format!("Working: {}{also}", work.sentence()),
            )
        } else if let Some(hold) = &facts.hold {
            (Overall::Paused, format!("{}{also}", hold.sentence()))
        } else if needed > 0 {
            (Overall::NeedsYou, format!("{}.", need_you(needed)))
        } else if !counted_all || facts.games_updating {
            // Still counting (or the counts are being updated): never
            // "Ready" over system cards that say "Checking…".
            (
                Overall::Counting,
                "Checking your catalogues and games\u{2026}".into(),
            )
        } else {
            let could = facts.systems_without_catalogue.len();
            let headline = match could {
                0 => "Everything is ready.".to_string(),
                n => format!(
                    "Ready, but games on {} have no normal game list yet.",
                    counted(n, "system", "systems")
                ),
            };
            (Overall::Ready, headline)
        };
        Self {
            overall,
            headline,
            work: facts.work,
            hold: facts.hold,
            catalogues: facts.catalogues,
            games: facts.games,
            games_updating: facts.games_updating,
            games_count_at: facts.games_count_at,
            games_wait_for_game: facts.games_wait_for_game,
            games_last_known: facts.games_last_known,
            lists_outdated: facts.lists_outdated,
            lists_last_known: facts.lists_last_known,
            catalogues_unreadable: facts.catalogues_unreadable,
            games_unreadable: facts.games_unreadable,
            systems_without_catalogue: facts.systems_without_catalogue,
            change: facts.change,
            downloads: facts.downloads,
            ready_pack: facts
                .ready_pack
                .map(|pack| (pack.pack_id, pack.change.systems)),
            needs,
        }
    }

    /// Using the pack that waits, when it has catalogues for this system.
    pub fn pack_for(&self, system: &str) -> Option<Step> {
        let (pack_id, systems) = self.ready_pack.as_ref()?;
        let has = systems.iter().any(|one| same_system(one, system));
        has.then(|| Step::UseImported {
            pack_id: pack_id.clone(),
        })
    }

    /// The catalogues [`Step::ChooseSystems`] is about, for the list it opens.
    pub fn systems_to_choose(&self) -> Vec<&SystemChoice> {
        self.catalogues
            .as_ref()
            .map_or_else(Vec::new, |catalogues| {
                for_waiting_games(&catalogues.choices, &self.systems_without_catalogue)
            })
    }

    /// The one button to stand out: the first thing that is needed. `None`
    /// when nothing is.
    pub fn next_step(&self) -> Option<&Step> {
        self.needs
            .iter()
            .find(|need| need.needed)
            .map(|need| &need.step)
    }

    /// The answer to "Why is identification paused?"; `None` when it is not.
    pub fn why_paused(&self) -> Option<String> {
        self.hold.as_ref().map(HoldReason::sentence)
    }

    /// What the catalogues do, and the games, each on a line of its own.
    pub fn count_lines(&self) -> [String; 2] {
        let catalogues = match &self.catalogues {
            None if self.catalogues_unreadable => {
                "Your catalogue list could not be read.".to_string()
            }
            None => "Checking your catalogues\u{2026}".into(),
            Some(c) => {
                let mut line = if c.in_use == 0 {
                    "No catalogue checks your games yet.".to_string()
                } else {
                    format!(
                        "{} your games on {}.",
                        counted(c.in_use, "catalogue checks", "catalogues check"),
                        counted(c.systems.len(), "system", "systems"),
                    )
                };
                if c.new > 0 {
                    line.push_str(&format!(
                        " {} read first; until then no game is checked with {}.",
                        counted(c.new, "new one must be", "new ones must be"),
                        if c.new == 1 { "it" } else { "them" }
                    ));
                }
                if let Some(others) = self.other_catalogues() {
                    line.push(' ');
                    line.push_str(&others);
                }
                line
            }
        };
        let games = match &self.games {
            None if self.games_unreadable => {
                "Your games could not be counted: the library could not be read.".into()
            }
            None => "Checking your games for the first time\u{2026}".into(),
            Some(g) if g.games == 0 && !self.games_unreadable => {
                "No games are scanned yet. They are checked by themselves once you add a game folder and scan it.".into()
            }
            Some(g) => {
                let mut line = format!(
                    "{}{}: {} verified, {} checked without a match, {} still to check, {} waiting",
                    counted(g.games, "game", "games"),
                    plus_updates_and_dlc(g.updates_and_dlc),
                    number(g.verified),
                    number(g.checked_without_match),
                    number(g.to_check),
                    number(g.waiting),
                );
                if g.arcade_sets > 0 {
                    line.push_str(&format!(
                        ", {} arcade files checked as whole sets",
                        number(g.arcade_sets)
                    ));
                }
                if g.matched_before > 0 {
                    line.push_str(&format!(", {} matched before", number(g.matched_before)));
                }
                if g.by_scummvm > 0 {
                    line.push_str(&format!(
                        ", {} identified by ScummVM itself",
                        number(g.by_scummvm)
                    ));
                }
                if g.need_choice > 0 {
                    line.push_str(&format!(", {} to choose for", number(g.need_choice)));
                }
                if g.by_older_revision > 0 {
                    line.push_str(&format!("; {}", older_revision(g.by_older_revision)));
                }
                if g.installed > 0 {
                    line.push_str(&format!(", {}", installed_games(g.installed)));
                }
                line.push('.');
                if self.games_unreadable {
                    line.push_str(" Last known: the library could not be read just now.");
                } else {
                    if self.games_last_known {
                        line.push_str(" Last known, from before EmuWiz was started.");
                    }
                    if self.games_wait_for_game {
                        line.push_str(" Paused while a game is running.");
                    } else if self.games_updating {
                        line.push_str(&self.counting_again());
                    }
                }
                line
            }
        };
        [catalogues, games]
    }

    /// What the newer count does now, so that nobody waits for a mere word.
    fn counting_again(&self) -> String {
        match self.games_count_at {
            Some(CountAt::StandsStill) => {
                " Counting them again waits for a drive that does not answer.".into()
            }
            Some(CountAt::LookedAt(0)) => " Counting them again\u{2026}".into(),
            Some(CountAt::LookedAt(entries)) => {
                let entries = usize::try_from(entries).unwrap_or(usize::MAX);
                format!(
                    " Counting them again\u{2026} {} looked at so far; with many games it takes some minutes.",
                    counted(entries, "entry", "entries")
                )
            }
            None if self.work.is_some() => {
                " They are counted again when the work above is done.".into()
            }
            None => " They are counted again in a moment.".into(),
        }
    }

    /// The one sentence about the games. `library`: what the library that is
    /// loaded says, as on every other page.
    pub fn verified_line(&self, library: VerifiedNow) -> String {
        let counted = self.games.as_ref().map(|g| (g.verified, g.games));
        // Counted in this run, and there is none.
        let none = counted.is_some_and(|(_, games)| games == 0) && !self.games_last_known;
        let said = match library {
            VerifiedNow::Reading if none => None,
            library => library.sentence(counted),
        };
        said.unwrap_or_else(|| self.count_lines()[1].clone())
    }

    /// The games in parts that add up to all of them, for number tiles, and
    /// what has to be said about their age. `None` while there is no count to
    /// show or no game.
    pub fn game_parts(&self) -> Option<GameParts> {
        let g = self.games.as_ref().filter(|g| g.games > 0)?;
        let mut parts = vec![
            (
                "Verified",
                g.verified,
                match g.by_older_revision {
                    0 => "A catalogue lists exactly this file.".to_string(),
                    n => format!(
                        "A catalogue lists exactly this file; {}.",
                        older_revision(n)
                    ),
                },
            ),
            (
                "In no catalogue",
                g.checked_without_match,
                "Checked: no catalogue in use settles what they are.".into(),
            ),
            (
                "Still to check",
                g.to_check,
                match g.tried_again {
                    0 => "EmuWiz checks these by itself.".to_string(),
                    n => format!(
                        "EmuWiz checks these by itself. For {} the last try did not finish; the next one follows later.",
                        number(n)
                    ),
                },
            ),
            (
                "Waiting",
                g.waiting,
                self.waiting_line()
                    .unwrap_or_else(|| "These cannot be checked now.".into()),
            ),
        ];
        if g.arcade_sets > 0 {
            parts.push((
                ARCADE_FILES,
                g.arcade_sets,
                format!(
                    "Arcade files are checked as whole sets. {} complete; for the other {}, files or another set they need are missing, or their check is out of date.",
                    counted(g.arcade_complete, "set is", "sets are"),
                    number(g.arcade_sets.saturating_sub(g.arcade_complete))
                ),
            ));
        }
        if g.by_scummvm > 0 {
            parts.push((
                "Identified by ScummVM",
                g.by_scummvm,
                "ScummVM's own detector recognised these game folders from their files. No catalogue applies, so no exact dump is claimed, and none says they play.".into(),
            ));
        }
        if g.matched_before > 0 {
            parts.push((
                "Matched before",
                g.matched_before,
                "A catalogue lists exactly what was read. They are on network storage or in an archive mount, which cannot show whether the file changed since.".into(),
            ));
        }
        if g.need_choice > 0 {
            parts.push((
                "For you to choose",
                g.need_choice,
                "More than one catalogue entry fits.".into(),
            ));
        }
        if g.installed > 0 {
            parts.push((
                "Installed",
                g.installed,
                format!(
                    "{}. An emulator installed them.",
                    installed_games(g.installed)
                ),
            ));
        }
        // The line ends its counts with a full stop; what follows is about them.
        let [_, line] = self.count_lines();
        let note = line.split_once(". ").map_or("", |(_, note)| note);
        Some(GameParts {
            all: counted(g.games, "game", "games"),
            parts: parts
                .into_iter()
                .map(|(what, games, why)| GamePart {
                    what,
                    games: number(games),
                    short: match what {
                        "Waiting" => g.why_waiting.in_a_word(),
                        ARCADE_FILES => {
                            Some(format!("{} complete sets", number(g.arcade_complete)))
                        }
                        _ => None,
                    },
                    why,
                })
                .collect(),
            note: note.to_string(),
        })
    }

    /// Why games wait, most first. `None` when none waits.
    pub fn waiting_line(&self) -> Option<String> {
        let why = &self.games.as_ref()?.why_waiting;
        let named: Vec<&str> = self
            .systems_without_catalogue
            .iter()
            .take(2)
            .map(|one| one.system.as_str())
            .collect();
        let named = match named.is_empty() {
            true => String::new(),
            false => format!(", such as {}", named.join(" and ")),
        };
        let of = |games| if games == 1 { "its" } else { "their" };
        let mut parts = [
            (
                why.no_catalogue,
                format!(
                    "no normal game list covers {} system or kind of file{named}",
                    of(why.no_catalogue)
                ),
            ),
            (
                why.system_unknown,
                format!("{} system is not known yet", of(why.system_unknown)),
            ),
            (
                why.file_away,
                format!("{} file can\u{2019}t be reached now", of(why.file_away)),
            ),
            (
                why.on_network,
                format!(
                    "{} on network storage or in an archive mount, which is read only if you allow it",
                    if why.on_network == 1 {
                        "it is"
                    } else {
                        "they are"
                    }
                ),
            ),
        ];
        parts.sort_by_key(|(games, _)| std::cmp::Reverse(*games));
        let parts: Vec<String> = parts
            .iter()
            .filter(|(games, _)| *games > 0)
            .map(|(games, why)| format!("{} because {why}", number(*games)))
            .collect();
        (!parts.is_empty()).then(|| format!("Waiting: {}.", parts.join("; ")))
    }

    /// What the last change of the catalogues did to the results. How many
    /// games lost theirs is always said, also when none did.
    pub fn change_line(&self) -> Option<String> {
        let change = self.change?;
        let new = counted(change.newly_verified, "game", "games");
        let done = self.work.is_none()
            && self.hold.is_none()
            && !self.games_updating
            && !self.games_wait_for_game
            && !self.games_last_known
            && self.catalogues.as_ref().is_none_or(|c| c.new == 0)
            && change.to_recheck == 0;
        if !done {
            let still = match change.to_recheck {
                0 => String::new(),
                n => format!(", {} still to be checked again", number(n)),
            };
            return Some(format!(
                "So far since the catalogues changed: {new} newly verified{still}."
            ));
        }
        let lost = match change.lost {
            0 => "none lost a verified result".to_string(),
            n => format!("{} lost a verified result", number(n)),
        };
        let away = match change.not_reachable {
            0 => String::new(),
            n => format!(
                " {} could not be checked again: {} can\u{2019}t be reached now.",
                number(n),
                if n == 1 { "the file" } else { "the files" }
            ),
        };
        let since_unknown = match change.since_unknown {
            0 => String::new(),
            n => format!(
                " {} hold any more. EmuWiz had not counted your games before the change, so it can\u{2019}t say since when.",
                counted(n, "saved result does not", "saved results do not")
            ),
        };
        Some(format!(
            "Since the catalogues changed: {new} newly verified, {lost}.{away}{since_unknown}"
        ))
    }

    /// What the catalogues in the list do that check no game: together with
    /// those that do, all of them. `None` when there is no other.
    fn other_catalogues(&self) -> Option<String> {
        let c = self.catalogues.as_ref()?;
        let others = c.in_list.saturating_sub(c.in_use);
        let waiting = &self.systems_without_catalogue;
        let to_set = for_waiting_games(&c.choices, waiting).len()
            + for_waiting_games(&c.certain, waiting).len();
        let to_set = to_set.min(c.without_system);
        // Which of them the games wait for is being counted.
        let (to_set, not_needed, no_system) = if self.lists_outdated {
            (0, 0, c.without_system)
        } else {
            (to_set, c.without_system - to_set, 0)
        };
        let is = |n: usize, one: &str, many: &str| {
            (n > 0).then(|| format!("{} {}", number(n), if n == 1 { one } else { many }))
        };
        let parts: Vec<String> = [
            is(no_system, "has no system set", "have no system set"),
            is(to_set, "waits for its system", "wait for their system"),
            is(
                not_needed,
                "is not needed for your games",
                "are not needed for your games",
            ),
            is(
                c.with_system.saturating_sub(c.in_use),
                "cannot be used yet",
                "cannot be used yet",
            ),
            is(
                c.in_list.saturating_sub(c.switched_on),
                "is switched off",
                "are switched off",
            ),
        ]
        .into_iter()
        .flatten()
        .collect();
        let (last, first) = parts.split_last()?;
        let parts = match first {
            [] => last.clone(),
            _ => format!("{} and {last}", first.join(", ")),
        };
        Some(format!(
            "Of the {} in your list, {parts}.",
            counted(others, "other", "others")
        ))
    }
}

/// The systems of the library whose games wait for a catalogue, and which a
/// catalogue without a system may be meant for. Only these are worth a
/// question to the person.
fn for_waiting_games<'a>(
    catalogues: &'a [SystemChoice],
    waiting: &[SystemWithoutCatalogue],
) -> Vec<&'a SystemChoice> {
    catalogues
        .iter()
        .filter(|choice| {
            choice
                .systems
                .iter()
                .any(|system| waiting.iter().any(|one| same_system(&one.system, system)))
        })
        .collect()
}

/// The catalogues that are switched off while games of their system wait for
/// one. Any other that is off is the person's own business.
fn switched_off_but_wanted<'a>(
    catalogues: &'a CatalogueOverview,
    waiting: &[SystemWithoutCatalogue],
) -> Vec<&'a SwitchedOff> {
    catalogues
        .switched_off
        .iter()
        .filter(|off| {
            waiting
                .iter()
                .any(|one| same_system(&one.system, &off.system))
        })
        .collect()
}

fn same_system(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b) || {
        let known = IdentityPlatform::from_catalogue(Some(a));
        known == IdentityPlatform::from_catalogue(Some(b))
            && known != IdentityPlatform::from_catalogue(None)
    }
}

fn needs(facts: &StatusFacts) -> Vec<Need> {
    let mut needs: Vec<Need> = Vec::new();
    let mut at_once = None;
    // A number that is being counted again is shown as such.
    let updating = if facts.games_updating || facts.games_last_known {
        " (updating\u{2026})"
    } else {
        ""
    };
    // The same for what depends on which systems the games wait for.
    let lists_updating = match (facts.lists_last_known, facts.games_updating) {
        (false, _) => "",
        (true, true) => " (updating\u{2026})",
        // Paused, or a game is running: nothing is on its way.
        (true, false) => " (last known)",
    };
    let mut add = |needed: bool, sentence: String, step: Step| {
        needs.push(Need {
            sentence,
            step,
            or: None,
            needed,
        });
    };
    let unreadable = match (facts.catalogues_unreadable, facts.games_unreadable) {
        (true, true) => Some("Your catalogue list and your library"),
        (true, false) => Some("Your catalogue list"),
        (false, true) => Some("Your library"),
        (false, false) => None,
    };
    if let Some(what) = unreadable {
        add(
            true,
            format!("{what} could not be read. Nothing was changed."),
            Step::ReadAgain,
        );
    }
    if let Some(pack) = &facts.ready_pack {
        let PackChange {
            added, newer, same, ..
        } = pack.change;
        let what = match (added, newer, same) {
            (_, 0, 0) => format!(
                "Your TOSEC pack is not in use yet: {} waiting.",
                counted(
                    pack.catalogues,
                    "imported catalogue is",
                    "imported catalogues are"
                )
            ),
            _ => {
                let mut parts = Vec::new();
                if added > 0 {
                    // Only using it finds one the person has as their own file.
                    let more = counted(added, "catalogue is added", "catalogues are added");
                    parts.push(format!("up to {more}"));
                }
                if newer > 0 {
                    parts.push(counted(
                        newer,
                        "newer version replaces an older one",
                        "newer versions replace older ones",
                    ));
                }
                if same > 0 {
                    parts.push(counted(
                        same,
                        "takes the place of the same one in your list",
                        "take the place of the same ones in your list",
                    ));
                }
                let last = parts.pop().unwrap_or_default();
                let all = if parts.is_empty() {
                    last
                } else {
                    format!("{} and {last}", parts.join(", "))
                };
                format!("Your TOSEC pack is not in use yet. If you use it, {all}.")
            }
        };
        // The games are checked without it as they were.
        add(
            false,
            format!(
                "{what} Your games are then checked again, and some results can change. You can undo this."
            ),
            Step::UseImported {
                pack_id: pack.pack_id.clone(),
            },
        );
    }
    for one in &facts.unfinished_imports {
        let name = one.source.file_name().map_or_else(
            || one.source.to_string_lossy(),
            |name| name.to_string_lossy(),
        );
        add(
            // One the person cancelled is settled; they can still have it.
            one.state != AttemptState::Cancelled,
            format!("Catalogue pack \u{201c}{name}\u{201d}: {}", one.text()),
            Step::ImportPack {
                source: one.source.clone(),
                label: one.button(),
            },
        );
    }
    let downloads = &facts.downloads;
    if downloads.failed > 0 {
        add(
            true,
            format!(
                "{} could not be checked or downloaded.",
                counted(downloads.failed, "catalogue", "catalogues")
            ),
            Step::RetryDownloads,
        );
    }
    if let Some(catalogues) = &facts.catalogues {
        let count = |kind| {
            catalogues
                .problems
                .iter()
                .filter(|problem| problem.what == kind)
                .count()
        };
        let parts: Vec<String> = [
            (count(ProblemKind::Missing), "with a missing file"),
            (count(ProblemKind::Unusable), "that cannot be read"),
            (count(ProblemKind::WrongSystem), "set to the wrong system"),
        ]
        .into_iter()
        .filter(|(count, _)| *count > 0)
        .map(|(count, what)| format!("{} {what}", number(count)))
        .collect();
        match catalogues.problems.as_slice() {
            [] => {}
            [one] => {
                let (why, step) = match one.what {
                    ProblemKind::Missing => (
                        format!("its file is missing. It was at {}.", one.path.display()),
                        Step::FindFile {
                            id: one.id.clone(),
                            name: one.name.clone(),
                        },
                    ),
                    ProblemKind::Unusable => (
                        "its file cannot be read as a catalogue.".into(),
                        Step::ShowCatalogueProblems,
                    ),
                    ProblemKind::WrongSystem => (
                        "it names something else than the system set for it.".into(),
                        Step::ShowCatalogueProblems,
                    ),
                };
                add(
                    true,
                    format!("\u{201c}{}\u{201d} can\u{2019}t be used: {why}", one.name),
                    step,
                );
            }
            many => add(
                true,
                format!(
                    "{} can\u{2019}t be used: {}.",
                    counted(many.len(), "catalogue", "catalogues"),
                    parts.join(", ")
                ),
                Step::ShowCatalogueProblems,
            ),
        }
        let certain = for_waiting_games(&catalogues.certain, &facts.systems_without_catalogue);
        if !certain.is_empty() && !facts.lists_outdated {
            add(
                false,
                if certain.len() == 1 {
                    format!(
                        "1 catalogue names a system whose games wait for one, but is not set to it{lists_updating}. Until then no game is checked with it."
                    )
                } else {
                    format!(
                        "{} catalogues name systems whose games wait for one, but are not set to them{lists_updating}. Until then no game is checked with them.",
                        number(certain.len())
                    )
                },
                Step::SetSystems {
                    ids: certain.iter().map(|one| one.id.clone()).collect(),
                },
            );
        }
        let choices = for_waiting_games(&catalogues.choices, &facts.systems_without_catalogue);
        if !choices.is_empty() && facts.lists_outdated {
            add(
                false,
                format!(
                    "Some catalogues for games you have are not in use yet. {}",
                    if facts.games_updating {
                        "EmuWiz is counting which ones\u{2026}"
                    } else {
                        "It counts which ones when identification goes on."
                    }
                ),
                Step::ChooseSystems,
            );
        } else if !choices.is_empty() {
            add(
                false,
                format!(
                    "{} not in use yet{lists_updating}. {}",
                    counted(
                        choices.len(),
                        "catalogue for games you have is",
                        "catalogues for games you have are"
                    ),
                    why_asked(
                        choices.len(),
                        choices.iter().any(|one| one.systems.len() > 1)
                    )
                ),
                Step::ChooseSystems,
            );
            let clear: Vec<(String, String)> = choices
                .iter()
                .filter_map(|one| match one.systems.as_slice() {
                    [system] => Some((one.id.clone(), system.clone())),
                    _ => None,
                })
                .collect();
            // One alone is as quick in the list.
            if clear.len() > 1 {
                at_once = Some(Step::UseForNamedSystems {
                    others: clear.len() < choices.len(),
                    choices: clear,
                });
            }
        }
    }
    if let Some(games) = facts.games.as_ref().filter(|games| games.need_choice > 0) {
        add(
            true,
            format!(
                "{} you to say which title is yours{updating}.",
                counted(games.need_choice, "game needs", "games need")
            ),
            Step::ChooseMatches,
        );
    }
    if downloads.updates > 0 {
        add(
            true,
            format!(
                "{} a newer version.",
                counted(downloads.updates, "catalogue has", "catalogues have")
            ),
            Step::DownloadUpdates {
                count: downloads.updates,
            },
        );
    }

    if let Some(step) = facts.hold.as_ref().and_then(HoldReason::step) {
        let sentence = facts.hold.as_ref().map(HoldReason::sentence);
        add(false, sentence.unwrap_or_default(), step);
    }
    if downloads.installed > 0 {
        let by_itself = downloads.next_check_in_days.map(|days| match days {
            0 => "EmuWiz looks for catalogue updates by itself, next time today.".to_string(),
            1 => "EmuWiz looks for catalogue updates by itself, next time tomorrow.".into(),
            days => {
                format!("EmuWiz looks for catalogue updates by itself, next time in {days} days.")
            }
        });
        let unknown = (downloads.never_compared > 0).then(|| {
            format!(
                "{} not compared with the provider yet, so whether there is a newer version is not known.",
                counted(downloads.never_compared, "catalogue is", "catalogues are")
            )
        });
        let sentence: Vec<String> = unknown.into_iter().chain(by_itself).collect();
        if !sentence.is_empty() {
            add(false, sentence.join(" "), Step::CheckForUpdates);
        }
    }
    if let Some(catalogues) = &facts.catalogues {
        let off = switched_off_but_wanted(catalogues, &facts.systems_without_catalogue);
        let sentence = match off.as_slice() {
            [] => None,
            _ if facts.lists_outdated => None,
            [one] => Some(format!(
                "\u{201c}{}\u{201d} is for {} games you have, but it is switched off{lists_updating}.",
                one.name, one.system
            )),
            many => Some(format!(
                "{} are for games you have, but they are switched off{lists_updating}.",
                counted(many.len(), "catalogue", "catalogues")
            )),
        };
        if let Some(sentence) = sentence {
            let ids = off.iter().map(|one| one.id.clone()).collect();
            add(false, sentence, Step::SwitchOn { ids });
        }
    }
    if !facts.systems_without_catalogue.is_empty() {
        let games: usize = facts
            .systems_without_catalogue
            .iter()
            .map(|system| system.games)
            .sum();
        add(
            false,
            format!(
                "{} in {} {}{updating}.",
                counted(games, "game", "games"),
                counted(facts.systems_without_catalogue.len(), "system", "systems"),
                if games == 1 {
                    "has no normal game list that covers it yet"
                } else {
                    "have no normal game list that covers them yet"
                }
            ),
            Step::GetCatalogues,
        );
    }
    if let Some(catalogues) = &facts.catalogues {
        let choices =
            for_waiting_games(&catalogues.choices, &facts.systems_without_catalogue).len();
        let certain =
            for_waiting_games(&catalogues.certain, &facts.systems_without_catalogue).len();
        let unused = catalogues.without_system.saturating_sub(choices + certain);
        if unused > 0 && facts.games.is_some() && !facts.lists_outdated {
            add(
                false,
                format!(
                    "{} not needed for your library: none of your games waits for {}{lists_updating}.",
                    counted(unused, "catalogue is", "catalogues are"),
                    if unused == 1 { "it" } else { "one of them" }
                ),
                Step::ShowUnused,
            );
        }
        let mut folders: Vec<(&Path, Vec<&OldEntry>)> = Vec::new();
        for entry in &catalogues.old_entries {
            let folder = entry.missing_folder.as_path();
            match folders.iter_mut().find(|(one, _)| *one == folder) {
                Some((_, entries)) => entries.push(entry),
                None => folders.push((folder, vec![entry])),
            }
        }
        for (folder, entries) in folders {
            let elsewhere = if entries.iter().all(|entry| entry.elsewhere.is_some()) {
                " You have the same catalogues elsewhere."
            } else {
                ""
            };
            needs.push(Need {
                sentence: format!(
                    "{} from a folder that is gone: {}. Switched off, and nothing is lost.{elsewhere}",
                    counted(entries.len(), "old entry", "old entries"),
                    folder.display()
                ),
                step: Step::RemoveOldEntries {
                    folder: folder.to_path_buf(),
                    count: entries.len(),
                },
                or: Some(Step::ChooseFolderAgain {
                    folder: folder.to_path_buf(),
                }),
                needed: false,
            });
        }
    }
    if let Some(step) = at_once
        && let Some(need) = needs
            .iter_mut()
            .find(|need| need.step == Step::ChooseSystems)
    {
        need.or = Some(std::mem::replace(&mut need.step, step));
    }
    needs.sort_by_key(|need| !need.needed);
    needs
}

fn need_you(n: usize) -> String {
    format!("{} you", counted(n, "thing needs", "things need"))
}

/// What taking an imported pack into use did, each number as it happened.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PackUsed {
    /// Catalogues of the pack that came to the list.
    pub added: usize,
    /// How many of those are switched off, and so are not read.
    pub off: usize,
    /// Entries of earlier packs that made way for one of them.
    pub replaced: usize,
    /// In the list already, so not added again.
    pub had: usize,
    /// Left out: not recognised as TOSEC catalogues.
    pub not_recognised: usize,
    /// Left out: the file or its place in the list cannot be used.
    pub unusable: usize,
}

impl PackUsed {
    pub fn sentence(&self) -> String {
        let mut said = match self.added {
            0 => "No catalogue of the pack was added.".to_string(),
            n if self.off >= n => counted(
                n,
                "catalogue of the pack was added. It is switched off.",
                "catalogues of the pack were added. They are switched off.",
            ),
            n if self.off > 0 => format!(
                "{} catalogues of the pack were added. {} switched off, the rest are being read now.",
                number(n),
                counted(self.off, "is", "are")
            ),
            n => counted(
                n,
                "catalogue of the pack was added and is being read now.",
                "catalogues of the pack were added and are being read now.",
            ),
        };
        let mut add = |n: usize, one: &str, many: &str| {
            if n > 0 {
                said.push(' ');
                said.push_str(&counted(n, one, many));
            }
        };
        add(
            self.replaced,
            "took the place of the same or an older one in your list.",
            "took the place of the same or older ones in your list.",
        );
        add(
            self.had,
            "was in your list already.",
            "were in your list already.",
        );
        add(
            self.not_recognised,
            "was not added: EmuWiz does not recognise it as a TOSEC catalogue yet.",
            "were not added: EmuWiz does not recognise them as TOSEC catalogues yet.",
        );
        add(
            self.unusable,
            "was not added: it cannot be used.",
            "were not added: they cannot be used.",
        );
        said
    }
}

fn counted(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", number(n), if n == 1 { one } else { many })
}

/// `1200` as `1,200`.
pub fn number(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counted_facts() -> StatusFacts {
        StatusFacts {
            catalogues: Some(CatalogueOverview::default()),
            games: Some(GameCounts::default()),
            ..Default::default()
        }
    }

    #[test]
    fn nothing_is_ready_or_zero_before_it_is_counted() {
        let status = WorkflowStatus::new(StatusFacts::default());
        assert_eq!(status.overall, Overall::Counting);
        for line in status.count_lines() {
            assert!(line.starts_with("Checking your"), "{line}");
        }
        let status = WorkflowStatus::new(counted_facts());
        assert_eq!(status.overall, Overall::Ready);
        assert_eq!(status.headline, "Everything is ready.");
        assert_eq!(status.next_step(), None, "no button stands out");
        assert_eq!(status.why_paused(), None);
    }

    /// While the game counts are being updated the headline says so, never
    /// "Ready" above system cards that say "Checking…" (owner, r10).
    #[test]
    fn the_headline_is_not_ready_while_the_games_are_being_updated() {
        let mut facts = counted_facts();
        facts.games_updating = true;
        let status = WorkflowStatus::new(facts.clone());
        assert_eq!(status.overall, Overall::Counting);
        assert!(!status.headline.contains("ready"), "{}", status.headline);
        facts.games_updating = false;
        assert_eq!(WorkflowStatus::new(facts).overall, Overall::Ready);
    }

    #[test]
    fn every_catalogue_of_the_list_is_accounted_for() {
        let mut facts = counted_facts();
        facts.catalogues = Some(CatalogueOverview {
            in_list: 500,
            switched_on: 490,
            with_system: 200,
            without_system: 290,
            in_use: 200,
            choices: vec![SystemChoice {
                id: "gb".into(),
                name: "gb".into(),
                systems: vec!["GameBoy".into()],
            }],
            ..Default::default()
        });
        facts.systems_without_catalogue = vec![SystemWithoutCatalogue {
            system: "GameBoy".into(),
            games: 5,
            ..Default::default()
        }];
        let [line, _] = WorkflowStatus::new(facts.clone()).count_lines();
        // 200 + 1 + 289 + 10 = 500.
        assert!(
            line.ends_with(
                "Of the 300 others in your list, 1 waits for its system, 289 are not needed \
                 for your games and 10 are switched off."
            ),
            "{line}"
        );
        if let Some(all) = &mut facts.catalogues {
            (all.in_list, all.switched_on, all.without_system) = (200, 200, 0);
            all.choices.clear();
        }
        let [line, _] = WorkflowStatus::new(facts).count_lines();
        assert!(!line.contains("in your list"), "{line}");
    }

    #[test]
    fn what_cannot_be_read_is_not_said_to_be_counting() {
        let status = WorkflowStatus::new(StatusFacts {
            catalogues_unreadable: true,
            ..Default::default()
        });
        assert_eq!(status.overall, Overall::NeedsYou);
        assert_eq!(status.next_step(), Some(&Step::ReadAgain));
        let [catalogues, games] = status.count_lines();
        assert!(catalogues.contains("could not be read"), "{catalogues}");
        assert!(games.starts_with("Checking"), "{games}");
    }

    #[test]
    fn one_step_stands_out_and_offers_are_no_needs() {
        let mut facts = counted_facts();
        facts.downloads.installed = 11;
        facts.downloads.never_compared = 11;
        facts.downloads.next_check_in_days = Some(3);
        if let Some(catalogues) = &mut facts.catalogues {
            catalogues.without_system = 290;
        }
        let status = WorkflowStatus::new(facts.clone());
        assert_eq!(status.overall, Overall::Ready);
        assert_eq!(status.next_step(), None);
        assert_eq!(status.needs.len(), 2, "still offered");
        assert_eq!(status.needs[0].step.label(), "Check for updates");
        assert!(status.needs.iter().all(Need::in_details));
        assert!(
            status.needs[1]
                .sentence
                .contains("290 catalogues are not needed")
        );

        // Games without a catalogue are named, though nothing is wrong.
        facts.systems_without_catalogue = vec![SystemWithoutCatalogue {
            system: "PC-88".into(),
            games: 9,
            ..Default::default()
        }];
        assert_eq!(
            WorkflowStatus::new(facts.clone()).headline,
            "Ready, but games on 1 system have no normal game list yet."
        );

        facts.downloads.updates = 4;
        facts.games = Some(GameCounts {
            games: 2_000,
            need_choice: 1,
            ..Default::default()
        });
        let status = WorkflowStatus::new(facts);
        assert_eq!(status.headline, "2 things need you.");
        assert_eq!(status.next_step(), Some(&Step::ChooseMatches));
        assert_eq!(status.needs[1].step.label(), "Download 4 updates");
        assert!(status.count_lines()[1].contains("2,000"));
    }

    #[test]
    fn only_a_system_with_waiting_games_is_worth_a_question() {
        let mut facts = counted_facts();
        if let Some(catalogues) = &mut facts.catalogues {
            catalogues.without_system = 300;
            catalogues.choices = [("md", "Mega Drive"), ("gb", "GameBoy")]
                .map(|(id, system)| SystemChoice {
                    id: id.into(),
                    name: id.into(),
                    systems: vec![system.into()],
                })
                .to_vec();
        }
        assert_eq!(WorkflowStatus::new(facts.clone()).next_step(), None);
        facts.systems_without_catalogue = vec![SystemWithoutCatalogue {
            system: "GameBoy".into(),
            games: 5,
            ..Default::default()
        }];
        let status = WorkflowStatus::new(facts.clone());
        // Everything works without them: an offer.
        assert_eq!(status.overall, Overall::Ready);
        assert_eq!(status.next_step(), None);
        assert_eq!(status.needs[0].step, Step::ChooseSystems);
        assert!(!status.needs[0].in_details());
        assert!(status.needs.iter().any(|need| need.step == Step::ShowUnused
            && need.sentence.starts_with("299 catalogues are not needed")));
        assert_eq!(status.systems_to_choose().len(), 1);

        // Two that name one system each are used in one press; one that names
        // several is left for the person.
        let mut more = facts.clone();
        let one = |id: &str, systems: &[&str]| SystemChoice {
            id: id.into(),
            name: id.into(),
            systems: systems.iter().map(|one| one.to_string()).collect(),
        };
        let choices = &mut more.catalogues.as_mut().unwrap().choices;
        *choices = vec![one("a", &["GameBoy"]), one("b", &["GameBoy"])];
        let need = WorkflowStatus::new(more.clone()).needs[0].clone();
        assert_eq!(need.step.label(), "Use all 2");
        assert_eq!(need.or, Some(Step::ChooseSystems));
        let choices = &mut more.catalogues.as_mut().unwrap().choices;
        choices.push(one("c", &["GameBoy", "Mega Drive"]));
        let need = WorkflowStatus::new(more).needs[0].clone();
        assert_eq!(need.step.label(), "Use 2 of them");
        let Step::UseForNamedSystems { choices, .. } = need.step else {
            panic!("{:?}", need.step);
        };
        assert!(choices.iter().all(|(id, _)| id != "c"), "{choices:?}");

        // One that names the system for certain is not for the person to
        // choose, and not one the library can do without.
        if let Some(catalogues) = &mut facts.catalogues {
            catalogues.certain = vec![SystemChoice {
                id: "sure".into(),
                name: "sure".into(),
                systems: vec!["GameBoy".into()],
            }];
        }
        let status = WorkflowStatus::new(facts);
        let ids = vec!["sure".into()];
        assert_eq!(status.needs[0].step, Step::SetSystems { ids });
        assert_eq!(status.systems_to_choose().len(), 1);
        assert!(status.needs.iter().any(|need| need.step == Step::ShowUnused
            && need.sentence.starts_with("298 catalogues are not needed")));
    }

    /// Undo gives many catalogues back at once, while the games were counted
    /// with them in use: what both say together is no number to show.
    #[test]
    fn a_number_that_is_being_counted_again_is_never_shown_as_a_fact() {
        let mut facts = counted_facts();
        let one = |id: &str, system: &str| SystemChoice {
            id: id.into(),
            name: id.into(),
            systems: vec![system.into()],
        };
        let catalogues = facts.catalogues.as_mut().unwrap();
        catalogues.without_system = 4;
        catalogues.choices = vec![
            one("a", "GameBoy"),
            one("b", "GameBoy"),
            one("c", "Mega Drive"),
        ];
        catalogues.certain = vec![one("d", "GameBoy")];
        facts.games.as_mut().unwrap().need_choice = 20;
        facts.systems_without_catalogue = vec![SystemWithoutCatalogue {
            system: "GameBoy".into(),
            games: 5,
            ..Default::default()
        }];
        let has = |status: &WorkflowStatus, words: &str| {
            let mut needs = status.needs.iter();
            needs.any(|need| need.sentence.contains(words))
        };
        facts.lists_outdated = true;
        facts.games_updating = true;
        let status = WorkflowStatus::new(facts.clone());
        let mut needs = status.needs.iter();
        let ask = needs
            .find(|need| need.step == Step::ChooseSystems)
            .expect("still offered");
        assert_eq!(ask.or, None, "no button for all");
        assert!(ask.sentence.ends_with("counting which ones\u{2026}"));
        assert!(!ask.sentence.contains(|one: char| one.is_ascii_digit()));
        assert!(!status.needs.iter().any(|need| matches!(
            need.step,
            Step::UseForNamedSystems { .. } | Step::SetSystems { .. } | Step::ShowUnused
        )));
        assert!(has(&status, "say which title is yours (updating\u{2026})."));
        assert!(has(&status, "covers them yet (updating\u{2026})."));
        assert!(!status.count_lines()[0].contains("not needed"));

        // Nothing is on its way while identification is paused.
        facts.games_updating = false;
        let status = WorkflowStatus::new(facts.clone());
        assert!(has(&status, "when identification goes on."));

        // Only the library was loaded again: the last number stays, as such.
        facts.lists_outdated = false;
        facts.lists_last_known = true;
        let status = WorkflowStatus::new(facts.clone());
        assert!(has(&status, "2 catalogues for games you have"));
        assert!(has(&status, "not in use yet (last known)."));
        facts.games_updating = true;
        let status = WorkflowStatus::new(facts.clone());
        assert!(has(&status, "not in use yet (updating\u{2026})."));

        facts.games_updating = false;
        facts.lists_last_known = false;
        let status = WorkflowStatus::new(facts);
        assert!(has(&status, "2 catalogues for games you have"));
        assert!(!has(&status, "updating"));
        let mut needs = status.needs.iter();
        assert!(needs.any(|need| need.step.label() == "Use all 2"));
    }

    #[test]
    fn old_entries_are_one_line_for_each_folder_with_both_ways_out() {
        let mut facts = counted_facts();
        let folder = PathBuf::from("/mnt/Pack");
        if let Some(catalogues) = &mut facts.catalogues {
            catalogues.old_entries = ["Atom", "BBC", "ST"]
                .map(|name| OldEntry {
                    id: name.into(),
                    name: name.into(),
                    path: folder.join(name),
                    missing_folder: folder.clone(),
                    elsewhere: Some("in a pack you have imported".into()),
                })
                .to_vec();
        }
        let status = WorkflowStatus::new(facts);
        let [need] = status.needs.as_slice() else {
            panic!("{:?}", status.needs)
        };
        assert!(need.in_details());
        assert!(need.sentence.starts_with("3 old entries from a folder"));
        assert!(need.sentence.contains("/mnt/Pack."), "{}", need.sentence);
        assert!(need.sentence.contains("elsewhere"));
        assert_eq!(need.step.label(), "Remove these old entries");
        assert_eq!(
            need.or.as_ref().map(Step::label).as_deref(),
            Some("Choose the folder again")
        );
    }

    /// Special lists alone (updates, discs outside Redump) are no reason to
    /// say that a system has its catalogue: its games still wait for one.
    #[test]
    fn a_system_with_only_special_lists_still_waits_for_a_normal_one() {
        let checked = Buckets {
            current_games: 10,
            verified: 1,
            checked_unsettled: 4,
            checked_no_match: 3,
            ready_to_check: 1,
            tried_again_later: 1,
            ..Default::default()
        };
        let mut all = checked.clone();
        all.current_games += 10;
        all.verified += 1;
        all.checked_unsettled += 4;
        all.checked_no_match += 3;
        all.ready_to_check += 1;
        all.tried_again_later += 1;
        use crate::dat::catalogue_selection::ListsInUse;
        let special = ListsInUse::default();
        let normal = ListsInUse {
            normal: true,
            ..special
        };
        let mut counts = CollectionCounts {
            archive_records: 20,
            all,
            by_system: [
                ("GameCube".to_string(), checked.clone()),
                ("NES".into(), checked),
            ]
            .into(),
            lists: [("GameCube".to_string(), special), ("NES".into(), normal)].into(),
            ..Default::default()
        };
        assert!(counts.is_consistent());
        let waits = SystemWithoutCatalogue {
            system: "GameCube".into(),
            games: 7,
            has_normal_list: false,
        };
        assert_eq!(systems_without_catalogue(&counts), [waits]);
        let parts = |of: &GameCounts| (of.checked_without_match, of.to_check, of.waiting);
        let games = GameCounts::from_collection(&counts);
        assert_eq!(parts(&games), (7, 4, 7));
        assert_eq!(games.why_waiting.no_catalogue, 7, "the same number");
        assert_eq!(games.tried_again, 2, "not checked yet, like the others");
        assert_eq!(games.verified + 7 + 4 + 7, games.games);

        // With a normal list they count as before.
        counts.lists.insert("GameCube".into(), normal);
        assert!(systems_without_catalogue(&counts).is_empty());
        assert_eq!(parts(&GameCounts::from_collection(&counts)), (14, 4, 0));

        let from = |system| normal_list_from(system).map(|(who, _)| who);
        assert_eq!(from("GameCube"), Some("Redump"));
        assert_eq!(from("NES"), Some("No-Intro"));
        assert_eq!(from("Nintendo 3DS"), Some("No-Intro"));
        assert_eq!(from("PlayStation Vita"), Some("No-Intro"));
    }

    /// Many catalogues in use and not one more verified game: it has to say why.
    #[test]
    fn new_catalogues_that_verify_nothing_say_why() {
        let one = |ready, again, reasons: &[(&str, usize)]| Buckets {
            ready_to_check: ready,
            tried_again_later: again,
            checked_unsettled: reasons.iter().map(|(_, games)| games).sum(),
            unsettled_reasons: reasons
                .iter()
                .map(|(why, games)| (why.to_string(), *games))
                .collect(),
            ..Default::default()
        };
        let line = |parts: &[&Buckets]| first_catalogues_line(parts.iter().copied());
        assert_eq!(line(&[]), None);
        assert_eq!(line(&[&one(9, 0, &[])]), None, "nothing checked yet");

        use crate::dat::collection_counts::plain_unsettled_reason;
        use crate::dat::library_verification::{MEMBERS_WITHOUT_RESULT, NOT_IN_CATALOGUE_FORMATS};
        let texts =
            [NOT_IN_CATALOGUE_FORMATS, MEMBERS_WITHOUT_RESULT, NOTHING].map(plain_unsettled_reason);
        let [format, archive, nothing] = texts.each_ref().map(String::as_str);
        const NOTHING: &str = "No catalogue of the system could give a definitive result for it";
        let (a, b) = (one(0, 0, &[(format, 3)]), one(0, 2, &[(format, 4)]));
        let none = Buckets {
            checked_no_match: 2_000,
            ..Default::default()
        };
        assert_eq!(
            line(&[&a, &b, &none]).unwrap(),
            "Checked 2,007 games with the new catalogues: none could be verified. \
             Why: not listed in them (2,000); file format not covered (7). \
             2 could not be read and will be tried again."
        );
        let mut some = one(5, 0, &[(format, 1)]);
        some.verified = 2;
        assert_eq!(
            line(&[&some]).unwrap(),
            "So far checked 3 games with the new catalogues: 2 verified. \
             Why not the others: file format not covered (1). 5 still to check."
        );
        // Only the largest three; a count between two states stops nothing.
        let mut many = one(0, 0, &[(format, 9), (archive, 8), (nothing, 7), ("odd", 2)]);
        many.checked_no_match = 1;
        many.checked_again_later = 1;
        assert_eq!(
            line(&[&many]).unwrap(),
            "Checked 27 games with the new catalogues: none could be verified. \
             Why: file format not covered (9); archive contents match no entry (8); \
             no list gives a definite answer (7); and 3 for other reasons. \
             1 could not be read and will be tried again."
        );
        some = Buckets {
            verified: 1,
            ..Default::default()
        };
        assert_eq!(
            line(&[&some]).unwrap(),
            "Checked 1 game with the new catalogues: all verified."
        );
    }

    #[test]
    fn a_switched_off_catalogue_is_offered_only_when_its_games_wait_for_one() {
        let off = |id: &str, system: &str| SwitchedOff {
            id: id.into(),
            name: format!("Nintendo - {system}"),
            system: system.into(),
        };
        let mut facts = counted_facts();
        facts.catalogues.as_mut().unwrap().switched_off =
            vec![off("gb", "Game Boy"), off("snes", "SNES")];
        // Nothing waits for them: that they are off is a choice.
        let status = WorkflowStatus::new(facts.clone());
        assert_eq!(status.headline, "Everything is ready.");
        assert!(status.needs.is_empty(), "{:?}", status.needs);

        facts.systems_without_catalogue = vec![SystemWithoutCatalogue {
            system: "Game Boy".into(),
            games: 1,
            ..Default::default()
        }];
        let status = WorkflowStatus::new(facts);
        assert_eq!(
            status.headline,
            "Ready, but games on 1 system have no normal game list yet."
        );
        let shown: Vec<_> = status
            .needs
            .iter()
            .filter(|need| !need.in_details())
            .collect();
        assert_eq!(shown.len(), 2, "{shown:?}");
        assert_eq!(
            shown[0].sentence,
            "\u{201c}Nintendo - Game Boy\u{201d} is for Game Boy games you have, but it is switched off."
        );
        assert_eq!(
            shown[0].step,
            Step::SwitchOn {
                ids: vec!["gb".into()]
            }
        );
        assert_eq!(shown[0].step.label(), "Switch it on");
        assert_eq!(
            shown[1].sentence,
            "1 game in 1 system has no normal game list that covers it yet."
        );
    }

    #[test]
    fn the_page_says_why_games_wait() {
        let mut counts = CollectionCounts::default();
        counts.all.waiting = [(WaitingFor::Catalogue, 5_000), (WaitingFor::FileAccess, 3)].into();
        let mut facts = counted_facts();
        assert_eq!(WorkflowStatus::new(facts.clone()).waiting_line(), None);
        facts.games = Some(GameCounts::from_collection(&counts));
        facts.systems_without_catalogue = [("Sharp X68000", 3_000), ("Amiga", 2_000)]
            .map(|(system, games)| SystemWithoutCatalogue {
                system: system.into(),
                games,
                ..Default::default()
            })
            .into();
        assert_eq!(
            WorkflowStatus::new(facts).waiting_line().unwrap(),
            "Waiting: 5,000 because no normal game list covers their system or kind of file, \
             such as Sharp X68000 and Amiga; 3 because their file can\u{2019}t be reached now."
        );
        let one = GameCounts {
            why_waiting: WhyWaiting {
                system_unknown: 1,
                on_network: 1,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(
            WorkflowStatus::new(StatusFacts {
                games: Some(one),
                ..counted_facts()
            })
            .waiting_line()
            .unwrap(),
            "Waiting: 1 because its system is not known yet; 1 because it is on network storage \
             or in an archive mount, which is read only if you allow it."
        );
        // A count kept by an earlier version has no reasons.
        let kept: GameCounts = serde_json::from_str(r#"{"games":9,"waiting":4}"#).unwrap();
        assert_eq!((kept.waiting, kept.why_waiting), (4, WhyWaiting::default()));
    }

    #[test]
    fn the_last_count_is_shown_while_a_new_one_is_made() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("count.json");
        assert_eq!(LastCount::load(&path), None);
        let last = LastCount {
            games: GameCounts {
                games: 20,
                verified: 15,
                ..Default::default()
            },
            ..Default::default()
        };
        last.save(&path).unwrap();
        assert_eq!(LastCount::load(&path), Some(last.clone()));
        let mut facts = counted_facts();
        facts.games = Some(last.games);
        facts.games_updating = true;
        let line = WorkflowStatus::new(facts.clone()).count_lines()[1].clone();
        assert!(line.contains("15 verified"), "{line}");
        let status = WorkflowStatus::new(facts.clone());
        assert_eq!(
            status.verified_line(VerifiedNow::Reading),
            "15 of 20 games verified. Last known: the saved results are still being read."
        );
        assert_eq!(
            status.verified_line(VerifiedNow::NotRead),
            "15 of 20 games verified. Last known: the saved results could not be read just now."
        );
        // Without a last count there is no number at all, so never a 0.
        let first = WorkflowStatus::new(StatusFacts::default());
        let said = first.verified_line(VerifiedNow::Reading);
        assert!(said.starts_with("Checking\u{2026}"), "{said}");
        let failed = first.verified_line(VerifiedNow::NotRead);
        assert!(failed.contains("could not read"), "{failed}");
        for said in [said, failed] {
            assert!(!said.chars().any(|c| c.is_ascii_digit()), "{said}");
        }
        // A 0 that was read stays one.
        let none = VerifiedNow::Known {
            verified: 0,
            games: 20,
        };
        assert_eq!(status.verified_line(none), "0 of 20 games verified.");
        // Verified games on a drive that is away: said, never "0 of N".
        let away = VerifiedNow::Waiting {
            verified: 0,
            games: 20,
            waiting: 12,
        };
        assert_eq!(
            status.verified_line(away),
            "12 of 20 games were verified and wait for their drive."
        );
        let some_away = VerifiedNow::Waiting {
            verified: 1_200,
            games: 2_000,
            waiting: 300,
        };
        assert_eq!(
            status.verified_line(some_away),
            "1,200 of 2,000 games verified. 300 more were verified and wait for their drive."
        );
        // The library that is loaded is newer than the last count.
        let loaded = VerifiedNow::Known {
            verified: 1_200,
            games: 2_000,
        };
        assert_eq!(
            status.verified_line(loaded),
            "1,200 of 2,000 games verified."
        );
        assert!(line.ends_with("counted again in a moment."), "{line}");
        for (at, says) in [
            (CountAt::LookedAt(1_000), "1,000 entries looked at so far"),
            (
                CountAt::StandsStill,
                "waits for a drive that does not answer",
            ),
        ] {
            facts.games_count_at = Some(at);
            let status = WorkflowStatus::new(facts.clone());
            assert!(status.count_lines()[1].contains(says), "{status:?}");
            assert!(status.game_parts().unwrap().note.contains(says));
        }
        facts.games_last_known = true;
        let line = WorkflowStatus::new(facts.clone()).count_lines()[1].clone();
        assert!(line.contains("Last known"), "{line}");
        facts.games_updating = false;
        facts.games_wait_for_game = true;
        let line = WorkflowStatus::new(facts.clone()).count_lines()[1].clone();
        assert!(line.contains("Last known"), "{line}");
        assert!(line.ends_with("Paused while a game is running."), "{line}");
        facts.games_unreadable = true;
        let line = WorkflowStatus::new(facts).count_lines()[1].clone();
        assert!(line.contains("could not be read just now"), "{line}");
        std::fs::write(&path, "no count").unwrap();
        assert_eq!(LastCount::load(&path), None);
    }

    #[test]
    fn a_pause_says_why_and_what_can_be_done() {
        let mut facts = counted_facts();
        facts.hold = Some(HoldReason::GameRunning {
            game: "Dolphin".into(),
        });
        let status = WorkflowStatus::new(facts.clone());
        assert_eq!(status.overall, Overall::Paused);
        assert!(status.why_paused().unwrap().contains("Dolphin is running"));
        assert_eq!(status.needs[0].step, Step::IdentifyAnyway);
        // Work under way is what the headline says, with its numbers.
        facts.work = Some(Work {
            kind: WorkKind::ImportingPack {
                step: "unpacking".into(),
            },
            done: 1200,
            total: Some(5_000),
            at: None,
            can_cancel: true,
            stopping: false,
        });
        assert_eq!(
            WorkflowStatus::new(facts).headline,
            "Working: Importing a catalogue pack: unpacking, 1,200 of 5,000."
        );
    }

    #[test]
    fn what_a_change_did_always_says_how_many_lost_their_result() {
        let mut facts = counted_facts();
        facts.change = Some(ChangeTally {
            newly_verified: 120,
            ..Default::default()
        });
        let line = |facts: &StatusFacts| WorkflowStatus::new(facts.clone()).change_line().unwrap();
        assert_eq!(
            line(&facts),
            "Since the catalogues changed: 120 games newly verified, none lost a verified result."
        );
        facts.change.as_mut().unwrap().since_unknown = 200;
        let said = line(&facts);
        assert!(said.contains("none lost a verified result."), "{said}");
        assert!(said.contains("200 saved results do not hold"), "{said}");
        facts.catalogues.as_mut().unwrap().new = 5;
        assert!(line(&facts).starts_with("So far"), "5 are not read yet");
        let lines = WorkflowStatus::new(facts.clone()).count_lines();
        assert!(
            lines[0].contains("5 new ones must be read first"),
            "{lines:?}"
        );
        facts.catalogues.as_mut().unwrap().new = 0;
        facts.change.as_mut().unwrap().lost = 3;
        assert!(line(&facts).contains("3 lost a verified result"));
        facts.change.as_mut().unwrap().to_recheck = 9;
        let so_far = line(&facts);
        assert!(so_far.starts_with("So far"), "{so_far}");
        assert!(so_far.contains("9 still to be checked again"), "{so_far}");
    }

    #[test]
    fn an_imported_pack_says_what_using_it_changes() {
        let mut facts = counted_facts();
        let a_pack = || ReadyPack {
            pack_id: "pack".into(),
            catalogues: 3_000,
            change: PackChange {
                added: 2_900,
                newer: 3,
                same: 54,
                systems: vec!["Sharp X68000"],
                ..Default::default()
            },
        };
        facts.ready_pack = Some(a_pack());
        let status = WorkflowStatus::new(facts.clone());
        assert_eq!(status.headline, "Everything is ready.", "an offer");
        // What needs the person comes before it.
        facts.downloads.failed = 1;
        let status = WorkflowStatus::new(facts);
        assert_eq!(status.next_step(), Some(&Step::RetryDownloads));
        assert_eq!(
            status.pack_for("Sharp X68000"),
            Some(Step::UseImported {
                pack_id: "pack".into()
            })
        );
        assert_eq!(status.pack_for("ScummVM"), None);
        let said = &status.needs[1].sentence;
        for part in [
            "Your TOSEC pack is not in use yet. If you use it, up to 2,900 catalogues are added, 3 newer versions replace older ones \
             and 54 take the place of the same ones in your list.",
            "some results can change",
            "You can undo this",
        ] {
            assert!(said.contains(part), "{said}");
        }
        assert_eq!(status.needs[1].step.label(), "Use it");
        let pack = a_pack();
        assert_eq!(pack.line(15), "A newer TOSEC pack is ready.");
        assert_eq!(pack.line(0), "Your TOSEC pack is ready: 3,000 catalogues.");
        let used = PackUsed {
            added: 2_900,
            off: 0,
            replaced: 54,
            had: 15,
            not_recognised: 80,
            unusable: 0,
        };
        assert_eq!(
            used.sentence(),
            "2,900 catalogues of the pack were added and are being read now. 54 took the place of the same or older \
             ones in your list. 15 were in your list already. 80 were not added: EmuWiz does not \
             recognise them as TOSEC catalogues yet."
        );
        let some_off = |added, off| {
            let used = PackUsed {
                added,
                off,
                ..Default::default()
            };
            used.sentence()
        };
        assert_eq!(
            some_off(3, 1),
            "3 catalogues of the pack were added. 1 is switched off, the rest are being read now."
        );
        assert_eq!(
            some_off(1, 1),
            "1 catalogue of the pack was added. It is switched off."
        );
    }
}
