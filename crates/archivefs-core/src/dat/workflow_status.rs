//! The one status of catalogues and identification.
//!
//! The catalogue page, Activity and Mr Wizzy all read this and count nothing
//! themselves: what is going on, why it waits, the numbers, what needs the
//! person, and the one next step. There is no drawing in it. The sentences
//! are here too, so that every place says the same.
use std::path::PathBuf;

use super::catalogue_overview::{CatalogueOverview, ProblemKind};
use super::collection_counts::{CollectionCounts, WaitingFor};
use super::tosec_release_pack::attempts::{AttemptState, ImportAttempt};

/// What is known when the status is made. Everything has been counted
/// before, on a worker; making the status only puts it together.
#[derive(Debug, Clone, Default)]
pub struct StatusFacts {
    pub work: Option<Work>,
    pub hold: Option<HoldReason>,
    /// `None` until counted: a zero is never shown for "not counted yet".
    pub catalogues: Option<CatalogueOverview>,
    pub games: Option<GameCounts>,
    /// Counting them failed, so "counting" would be wrong as well.
    pub catalogues_unreadable: bool,
    pub games_unreadable: bool,
    pub systems_without_catalogue: Vec<SystemWithoutCatalogue>,
    pub unfinished_imports: Vec<ImportAttempt>,
    /// The catalogues EmuWiz downloads itself.
    pub downloads: Downloads,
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
                "Identification is paused while {game} is running, so nothing slows your game. It carries on by itself when it stops."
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
            Self::GameRunning { .. } => Some(Step::IdentifyAnyway),
            Self::PausedByYou => Some(Step::ResumeIdentification),
            Self::SwitchedOff => Some(Step::SwitchIdentificationOn),
            Self::OtherLibraryWork | Self::TriesAgain { .. } => None,
        }
    }
}

/// The games of the library, each in exactly one part.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct GameCounts {
    pub games: usize,
    pub verified: usize,
    /// Checked, and no catalogue settles them.
    pub checked_without_match: usize,
    pub need_choice: usize,
    /// Can be checked now, or must be checked again.
    pub to_check: usize,
    /// Cannot be checked now: no catalogue, no system, or no file.
    pub waiting: usize,
    /// Old places a file has left.
    pub moved: usize,
    /// Checked, and verified for the first time, since EmuWiz was opened.
    pub checked_now: usize,
    pub newly_verified: usize,
}

impl GameCounts {
    pub fn from_collection(counts: &CollectionCounts) -> Self {
        let all = &counts.all;
        Self {
            games: all.current_games,
            verified: all.verified,
            checked_without_match: all.arcade_sets_checked
                + all.checked_no_match
                + all.checked_unsettled,
            need_choice: all.needs_choice,
            to_check: all.ready_to_check + all.needs_checking_again,
            waiting: all.waiting_total() + all.unplaced,
            moved: all.file_moved,
            checked_now: 0,
            newly_verified: 0,
        }
    }
}

/// A system in the library that no installed catalogue covers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemWithoutCatalogue {
    pub system: String,
    pub games: usize,
}

/// The systems whose games wait for a catalogue, most games first.
pub fn systems_without_catalogue(counts: &CollectionCounts) -> Vec<SystemWithoutCatalogue> {
    let mut systems: Vec<_> = counts
        .by_system
        .iter()
        .filter_map(|(system, part)| {
            let games = *part.waiting.get(&WaitingFor::Catalogue)?;
            (games > 0).then(|| SystemWithoutCatalogue {
                system: system.clone(),
                games,
            })
        })
        .collect();
    systems.sort_by(|a, b| b.games.cmp(&a.games).then_with(|| a.system.cmp(&b.system)));
    systems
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
}

/// One thing the person may want to do, with the button that does it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Need {
    pub sentence: String,
    pub step: Step,
    /// Something is wrong or waits for the person. The others are offers:
    /// everything works without them.
    pub needed: bool,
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
    CheckForUpdates,
    DownloadUpdates {
        count: usize,
    },
    RetryDownloads,
    ShowCatalogueProblems,
    ChooseSystems,
    ChooseMatches,
    GetCatalogues,
    ShowOldEntries,
    IdentifyAnyway,
    ResumeIdentification,
    SwitchIdentificationOn,
}

impl Step {
    pub fn label(&self) -> String {
        match self {
            Self::ReadAgain => "Read them again".into(),
            Self::ImportPack { label, .. } => (*label).into(),
            Self::CheckForUpdates => "Check for updates".into(),
            Self::DownloadUpdates { count } => {
                format!("Download {}", counted(*count, "update", "updates"))
            }
            Self::RetryDownloads => "Try the downloads again".into(),
            Self::ShowCatalogueProblems => "Show and repair them".into(),
            Self::ChooseSystems => "Choose their systems".into(),
            Self::ChooseMatches => "Choose the right match".into(),
            Self::GetCatalogues => "Find catalogues for them".into(),
            Self::ShowOldEntries => "Show the old entries".into(),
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
    pub catalogues_unreadable: bool,
    pub games_unreadable: bool,
    pub systems_without_catalogue: Vec<SystemWithoutCatalogue>,
    pub downloads: Downloads,
    /// What is needed first, then the offers.
    pub needs: Vec<Need>,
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
        } else if !counted_all {
            (
                Overall::Counting,
                "Counting your catalogues and games\u{2026}".into(),
            )
        } else {
            let could = facts.systems_without_catalogue.len();
            let more = match could {
                0 => String::new(),
                n => format!(
                    " {} could still get a catalogue.",
                    counted(n, "system", "systems")
                ),
            };
            (Overall::Ready, format!("Everything is ready.{more}"))
        };
        Self {
            overall,
            headline,
            work: facts.work,
            hold: facts.hold,
            catalogues: facts.catalogues,
            games: facts.games,
            catalogues_unreadable: facts.catalogues_unreadable,
            games_unreadable: facts.games_unreadable,
            systems_without_catalogue: facts.systems_without_catalogue,
            downloads: facts.downloads,
            needs,
        }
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

    /// Catalogues and games, each counted and named on a line of its own.
    pub fn count_lines(&self) -> [String; 2] {
        let catalogues = match &self.catalogues {
            None if self.catalogues_unreadable => {
                "Catalogues: your catalogue list could not be read.".into()
            }
            None => "Catalogues: counting\u{2026}".into(),
            Some(c) => format!(
                "Catalogues: {} in your list, {} switched on. {} in use for {}, {} without a system.",
                number(c.in_list),
                number(c.switched_on),
                number(c.in_use),
                counted(c.systems.len(), "system", "systems"),
                number(c.without_system),
            ),
        };
        let games = match &self.games {
            None if self.games_unreadable => "Games: your library could not be read.".into(),
            None => "Games: counting\u{2026}".into(),
            Some(g) => format!(
                "Games: {} in your library. {} verified, {} checked without a match, {} still to check, {} waiting, {} to choose for.",
                number(g.games),
                number(g.verified),
                number(g.checked_without_match),
                number(g.to_check),
                number(g.waiting),
                number(g.need_choice),
            ),
        };
        [catalogues, games]
    }
}

fn needs(facts: &StatusFacts) -> Vec<Need> {
    let mut needs = Vec::new();
    let mut add = |needed: bool, sentence: String, step: Step| {
        needs.push(Need {
            sentence,
            step,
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
        if !parts.is_empty() {
            add(
                true,
                format!(
                    "{} switched on but cannot be used: {}.",
                    counted(catalogues.problems.len(), "catalogue is", "catalogues are"),
                    parts.join(", ")
                ),
                Step::ShowCatalogueProblems,
            );
        }
    }
    if let Some(games) = facts.games.as_ref().filter(|games| games.need_choice > 0) {
        add(
            true,
            format!(
                "{} more than one catalogue entry.",
                counted(games.need_choice, "game fits", "games fit")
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
    if downloads.never_compared > 0 {
        add(
            false,
            format!(
                "{} installed and not compared with the provider yet, so whether there is a newer version is not known.",
                counted(downloads.never_compared, "catalogue is", "catalogues are")
            ),
            Step::CheckForUpdates,
        );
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
                "{} in {} have no catalogue that lists them.",
                counted(games, "game", "games"),
                counted(facts.systems_without_catalogue.len(), "system", "systems")
            ),
            Step::GetCatalogues,
        );
    }
    if let Some(catalogues) = &facts.catalogues {
        if catalogues.without_system > 0 {
            add(
                false,
                format!(
                    "{} switched on without a system, so no games are checked against them.",
                    counted(catalogues.without_system, "catalogue is", "catalogues are")
                ),
                Step::ChooseSystems,
            );
        }
        if !catalogues.old_entries.is_empty() {
            add(
                false,
                format!(
                    "{} from folders that are no longer there. They are switched off and nothing is lost.",
                    counted(
                        catalogues.old_entries.len(),
                        "old catalogue entry is left",
                        "old catalogue entries are left"
                    )
                ),
                Step::ShowOldEntries,
            );
        }
    }
    needs.sort_by_key(|need| !need.needed);
    needs
}

fn need_you(n: usize) -> String {
    format!("{} you", counted(n, "thing needs", "things need"))
}

fn counted(n: usize, one: &str, many: &str) -> String {
    format!("{} {}", number(n), if n == 1 { one } else { many })
}

/// `146935` as `146,935`.
fn number(n: usize) -> String {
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
            assert!(line.ends_with("counting\u{2026}"), "{line}");
        }
        let status = WorkflowStatus::new(counted_facts());
        assert_eq!(status.overall, Overall::Ready);
        assert_eq!(status.headline, "Everything is ready.");
        assert_eq!(status.next_step(), None, "no button stands out");
        assert_eq!(status.why_paused(), None);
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
        assert!(games.contains("counting"), "{games}");
    }

    #[test]
    fn one_step_stands_out_and_offers_are_no_needs() {
        let mut facts = counted_facts();
        facts.downloads.never_compared = 11;
        if let Some(catalogues) = &mut facts.catalogues {
            catalogues.without_system = 278;
        }
        let status = WorkflowStatus::new(facts.clone());
        assert_eq!(status.overall, Overall::Ready);
        assert_eq!(status.next_step(), None);
        assert_eq!(status.needs.len(), 2, "still offered");
        assert_eq!(status.needs[0].step.label(), "Check for updates");

        // Games without a catalogue are named, though nothing is wrong.
        facts.systems_without_catalogue = vec![SystemWithoutCatalogue {
            system: "PC-88".into(),
            games: 9,
        }];
        assert_eq!(
            WorkflowStatus::new(facts.clone()).headline,
            "Everything is ready. 1 system could still get a catalogue."
        );

        facts.downloads.updates = 4;
        facts.games = Some(GameCounts {
            games: 146_935,
            need_choice: 1,
            ..Default::default()
        });
        let status = WorkflowStatus::new(facts);
        assert_eq!(status.headline, "2 things need you.");
        assert_eq!(status.next_step(), Some(&Step::ChooseMatches));
        assert_eq!(status.needs[1].step.label(), "Download 4 updates");
        assert!(status.count_lines()[1].contains("146,935"));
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
            total: Some(4743),
            at: None,
            can_cancel: true,
            stopping: false,
        });
        assert_eq!(
            WorkflowStatus::new(facts).headline,
            "Working: Importing a catalogue pack: unpacking, 1,200 of 4,743."
        );
    }
}
