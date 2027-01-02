//! Why one game has no verified result, in one plain sentence, and what fixes it.
//!
//! The reasons are not a second list: they are the parts that
//! [collection_counts](super::collection_counts) already places every game in
//! (its [Buckets], and [WaitingFor] for the games that wait). The counting pass
//! places each current game in exactly one part; [check_of] reads that one part
//! back as a [GameCheck], so a game's sentence and the collection's numbers can
//! never disagree. Nothing here reads a game or the library.
use super::collection_counts::{
    Buckets, REASON_DIFFERENT_NAMES, REASON_FORMAT_NOT_COVERED, REASON_LISTED_TWICE,
    REASON_NOT_MATCHABLE, WaitingFor,
};

/// Why a game is not verified (never given for a verified game).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CheckWhy {
    /// A catalogue is ready and can check it now.
    Ready,
    /// The last try could not read it; tried again by itself.
    TriedAgainLater,
    /// Checked against the installed catalogues; none lists it.
    NoMatch,
    /// Checked, but the catalogues could not settle it; the reason in words.
    Unsettled(String),
    /// More than one catalogue entry fits; waits for a choice.
    NeedsChoice,
    /// A scan found the file gone from this place (an old location).
    FileMoved,
    /// An earlier result no longer applies (the file or a catalogue changed).
    NeedsCheckingAgain,
    /// The same, and the last try did not finish; tried again by itself.
    CheckedAgainLater,
    /// Cannot be checked yet, for a stated reason.
    Waiting(WaitingFor),
}

/// What every page calls a game that was checked and has to be checked again,
/// because its lists or its file changed since. Never "awaiting first check".
pub const CHECKED_BEFORE: &str = "checked before, to be checked again";

/// When a game whose last try did not finish is read again.
const NEXT_TRY: &str = "EmuWiz tries it again by itself, a day after that try, or a week when it took too long several times. You can also check it now.";

/// The existing action that fixes it. The page maps each to its own button;
/// none of them acts by itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckFix {
    /// Check this one game now (its existing one-game check).
    CheckNow,
    /// Choose which catalogue entry it is.
    ChooseMatch,
    /// Open the game's own evidence page: why the catalogues could not settle
    /// it, where there is nothing to choose between.
    SeeEvidence,
    /// Choose which system the game is for (on the game's own review page).
    SetSystem,
    /// Add a catalogue that lists this kind of game.
    AddCatalogue,
    /// Reconnect the drive or folder the file lives on.
    ReconnectStorage,
}

/// Where a game stands, for a page that must never offer the same check twice:
/// the one answer a window needs from [CheckWhy].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckKind {
    /// Not read yet, or an earlier result no longer applies: a check is the
    /// next step.
    NeverChecked,
    /// Read, but no installed catalogue can identify this kind of file. Another
    /// check gives the same answer; a different catalogue is the next step.
    CheckedUnsupported,
    /// Read, and the catalogues could not settle it (or it waits for a choice).
    /// The reason is the next step, not the same check.
    Inconclusive,
    /// Read, and no installed catalogue lists it.
    AbsentFromCatalogue,
    /// Cannot be checked until something else is done (a system, a catalogue,
    /// the drive); that is its own fix, never "check again".
    Blocked,
}

/// What a person is told about a game's identification. One list for every
/// page: a page says what this says and offers what [`CheckState::next_step`]
/// names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckState {
    /// Never read.
    NotCheckedYet,
    /// Read before, and its answer has to be confirmed again: its lists or
    /// its file changed since.
    CheckedBefore,
    /// The game's file is gone from where the library has it.
    FileMissingFromDisk,
    /// The drive or folder the file lives on cannot be reached now.
    StorageUnavailable,
    /// On network storage, which is read only when the person asks: it waits
    /// for nobody's turn.
    ReadWhenAsked,
    /// No catalogue for this system is installed.
    CatalogueNotInstalled,
    /// Catalogues that fit this system are installed, but none is assigned to it.
    CatalogueInstalledButUnassigned,
    /// No installed catalogue lists this kind of file or checksum.
    FormatNotSupported,
    /// Read and compared, but the catalogues could not settle it.
    Inconclusive,
    /// Read and compared with the installed catalogues: none lists it.
    AbsentFromCatalogues,
    /// Matched a catalogue entry by full hash.
    Verified,
}

/// What a page offers for a [`CheckState`]. Only a game never checked, or one
/// whose answer no longer applies, is offered a check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NextStep {
    CheckNow,
    Nothing,
    ReconnectStorage,
    /// Get the catalogue this system needs (download where allowed, otherwise
    /// the official source and an import).
    GetCatalogue,
    AssignCatalogue,
    /// Add a catalogue that lists this kind of file or checksum.
    AddCatalogueForFormat,
    SeeEvidence,
    /// Give it a title yourself, or look for a better catalogue.
    NameItYourself,
}

impl CheckState {
    pub fn next_step(self) -> NextStep {
        match self {
            Self::NotCheckedYet | Self::CheckedBefore | Self::ReadWhenAsked => NextStep::CheckNow,
            Self::Verified => NextStep::Nothing,
            Self::FileMissingFromDisk | Self::StorageUnavailable => NextStep::ReconnectStorage,
            Self::CatalogueNotInstalled => NextStep::GetCatalogue,
            Self::CatalogueInstalledButUnassigned => NextStep::AssignCatalogue,
            Self::FormatNotSupported => NextStep::AddCatalogueForFormat,
            Self::Inconclusive => NextStep::SeeEvidence,
            Self::AbsentFromCatalogues => NextStep::NameItYourself,
        }
    }

    /// The few words a badge has room for, the same on every page.
    pub fn label(self) -> &'static str {
        match self {
            Self::NotCheckedYet => "Awaiting first check",
            Self::CheckedBefore => "Checked before",
            Self::FileMissingFromDisk => "File not found",
            Self::StorageUnavailable => "Cannot be reached",
            Self::ReadWhenAsked => "On network storage",
            Self::CatalogueNotInstalled | Self::CatalogueInstalledButUnassigned => {
                "No catalogue in use"
            }
            Self::FormatNotSupported => "Kind of file not listed",
            Self::Inconclusive => "Checked, not settled",
            Self::AbsentFromCatalogues => "No catalogue match",
            Self::Verified => "Verified",
        }
    }

    /// Why there is no answer yet, for a game without a saved result.
    pub fn no_answer_yet(self) -> &'static str {
        match self {
            Self::CheckedBefore => "Checked before, to be checked again.",
            Self::StorageUnavailable | Self::FileMissingFromDisk => {
                "Its file cannot be reached now, so it cannot be checked."
            }
            Self::ReadWhenAsked => "On network storage: it is read when you ask.",
            Self::FormatNotSupported => "No installed catalogue covers this kind of file.",
            Self::CatalogueNotInstalled | Self::CatalogueInstalledButUnassigned => {
                "No catalogue for this system is in use."
            }
            _ => "Awaiting its first check against a catalogue.",
        }
    }
}

/// What is installed for a game's system, known only to the caller that counts
/// the catalogues.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogueSupply {
    NoneInstalled,
    InstalledUnassigned,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameCheck {
    pub why: CheckWhy,
}

impl GameCheck {
    /// [`Self::sentence`] about the game at `path`: of an `.rvz` file the disc
    /// inside was compared, not the file.
    pub fn sentence_for(&self, path: &std::path::Path) -> String {
        if self.why == CheckWhy::NoMatch && super::rvz_disc::is_rvz(path) {
            return "Checked against your catalogues: this disc is in none of the lists.".into();
        }
        self.sentence()
    }

    /// One plain sentence for an ordinary person.
    pub fn sentence(&self) -> String {
        match &self.why {
            CheckWhy::Ready => {
                "Not checked yet. A catalogue is ready, so it can be checked now.".into()
            }
            CheckWhy::TriedAgainLater => {
                format!("Not checked yet: the last try did not finish. {NEXT_TRY}")
            }
            CheckWhy::NoMatch => {
                "Checked against your catalogues: none of them lists this file.".into()
            }
            CheckWhy::Unsettled(reason) => format!("Checked, but not settled: {reason}."),
            CheckWhy::NeedsChoice => {
                "More than one catalogue entry fits this game, so it waits for your choice.".into()
            }
            CheckWhy::FileMoved => {
                "This is an old location: the file has moved on. EmuWiz keeps the record and nothing is lost."
                    .into()
            }
            CheckWhy::NeedsCheckingAgain => {
                "An earlier check no longer applies because the file or a catalogue changed. It needs checking again."
                    .into()
            }
            CheckWhy::CheckedAgainLater => format!(
                "An earlier check no longer applies because the file or a catalogue changed, and the last try to check it again did not finish. {NEXT_TRY}"
            ),
            CheckWhy::Waiting(WaitingFor::SystemKnown) => {
                "Not checked yet: EmuWiz does not know which system this game is for.".into()
            }
            CheckWhy::Waiting(WaitingFor::Catalogue) => {
                "Not checked yet: no installed catalogue lists this kind of game, so nothing is read."
                    .into()
            }
            CheckWhy::Waiting(WaitingFor::KindNotListed) => {
                "Not checked yet: no installed catalogue covers this kind of file, so nothing is read. Another catalogue can change that, another check cannot."
                    .into()
            }
            CheckWhy::Waiting(WaitingFor::FileAccess) => {
                "Not checked yet: the file cannot be reached right now (it is missing or its drive is not connected)."
                    .into()
            }
            CheckWhy::Waiting(WaitingFor::NetworkStorage) => {
                "Not checked yet: it is on network or archive-mounted storage, which is read only when you ask or turn that on."
                    .into()
            }
        }
    }

    /// Which of the five places the game is in; [None] for a game that is
    /// not waiting for anything (moved away).
    pub fn kind(&self) -> Option<CheckKind> {
        Some(match &self.why {
            CheckWhy::Ready
            | CheckWhy::TriedAgainLater
            | CheckWhy::NeedsCheckingAgain
            | CheckWhy::CheckedAgainLater
            | CheckWhy::Waiting(WaitingFor::NetworkStorage) => CheckKind::NeverChecked,
            CheckWhy::Waiting(_) => CheckKind::Blocked,
            CheckWhy::NoMatch => CheckKind::AbsentFromCatalogue,
            CheckWhy::Unsettled(reason)
                if reason == REASON_FORMAT_NOT_COVERED || reason == REASON_NOT_MATCHABLE =>
            {
                CheckKind::CheckedUnsupported
            }
            CheckWhy::Unsettled(_) | CheckWhy::NeedsChoice => CheckKind::Inconclusive,
            CheckWhy::FileMoved => return None,
        })
    }

    /// Where the game stands. A verified game has no [`GameCheck`]
    /// ([`check_of`] gives [None]); it is [`CheckState::Verified`].
    pub fn state(&self, supply: CatalogueSupply) -> CheckState {
        match &self.why {
            CheckWhy::Ready
            | CheckWhy::TriedAgainLater
            | CheckWhy::Waiting(WaitingFor::SystemKnown) => CheckState::NotCheckedYet,
            CheckWhy::Waiting(WaitingFor::NetworkStorage) => CheckState::ReadWhenAsked,
            CheckWhy::Waiting(WaitingFor::KindNotListed) => CheckState::FormatNotSupported,
            CheckWhy::NeedsCheckingAgain | CheckWhy::CheckedAgainLater => CheckState::CheckedBefore,
            CheckWhy::FileMoved => CheckState::FileMissingFromDisk,
            CheckWhy::Waiting(WaitingFor::FileAccess) => CheckState::StorageUnavailable,
            CheckWhy::Waiting(WaitingFor::Catalogue) => match supply {
                CatalogueSupply::NoneInstalled => CheckState::CatalogueNotInstalled,
                CatalogueSupply::InstalledUnassigned => CheckState::CatalogueInstalledButUnassigned,
            },
            CheckWhy::NoMatch => CheckState::AbsentFromCatalogues,
            CheckWhy::Unsettled(reason)
                if reason == REASON_FORMAT_NOT_COVERED || reason == REASON_NOT_MATCHABLE =>
            {
                CheckState::FormatNotSupported
            }
            CheckWhy::Unsettled(_) | CheckWhy::NeedsChoice => CheckState::Inconclusive,
        }
    }

    /// The existing action that solves it, where there is one.
    pub fn fix(&self) -> Option<CheckFix> {
        match &self.why {
            CheckWhy::Ready
            | CheckWhy::TriedAgainLater
            | CheckWhy::NeedsCheckingAgain
            | CheckWhy::CheckedAgainLater
            | CheckWhy::Waiting(WaitingFor::NetworkStorage) => Some(CheckFix::CheckNow),
            CheckWhy::NeedsChoice => Some(CheckFix::ChooseMatch),
            // Only two unsettled reasons leave entries to choose between.
            CheckWhy::Unsettled(reason)
                if reason == REASON_DIFFERENT_NAMES || reason == REASON_LISTED_TWICE =>
            {
                Some(CheckFix::ChooseMatch)
            }
            CheckWhy::Unsettled(reason)
                if reason == REASON_FORMAT_NOT_COVERED || reason == REASON_NOT_MATCHABLE =>
            {
                Some(CheckFix::AddCatalogue)
            }
            CheckWhy::Unsettled(_) => Some(CheckFix::SeeEvidence),
            CheckWhy::Waiting(WaitingFor::SystemKnown) => Some(CheckFix::SetSystem),
            CheckWhy::Waiting(WaitingFor::Catalogue | WaitingFor::KindNotListed) => {
                Some(CheckFix::AddCatalogue)
            }
            CheckWhy::Waiting(WaitingFor::FileAccess) => Some(CheckFix::ReconnectStorage),
            CheckWhy::NoMatch | CheckWhy::FileMoved => None,
        }
    }
}

/// Where a game's storage stands, as its own fact. Never merged into the
/// identification: a game on a drive that is away is not unidentified.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum StorageState {
    /// No source gives this yet.
    #[default]
    Unknown,
    /// The file is where the library says.
    Present,
    /// The file moved on: an old location.
    FolderMoved,
    /// Its storage is away (not mounted or not reachable).
    NotMounted,
    /// Its source was retired.
    SourceRetired,
}

/// The separate facts about one game that no page may merge into one label
/// (owner 2026-12-27). A page words its sentence from these; none is ever
/// upgraded into another. A field is empty where no source records it yet.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GameFacts {
    /// The contents were verified by checksum: against which list (name and
    /// version, as the saved result names them).
    pub contents_verified_against: Option<String>,
    /// A suggested identity (a hint or a lookup): never verified.
    pub suggested_identity: Option<String>,
    /// The person chose this identity.
    pub confirmed_by_person: bool,
    pub storage: StorageState,
    /// Whether the set version suits the chosen emulator (no source yet).
    pub emulator_compatibility: Option<String>,
    /// The owner confirmed it plays (no source yet).
    pub playability_confirmed: bool,
}

/// One game's whole identification state: where it stands (the one decision
/// behind every count) and the separate facts. The counts, the one-game check
/// and every page read this; none computes its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GameState {
    pub placed: super::collection_counts::Placed,
    pub facts: GameFacts,
}

impl GameState {
    /// The game's check as a window shows it; [None] for a verified game, an
    /// arcade set or a game nothing could place.
    pub fn check(&self) -> Option<GameCheck> {
        self.placed.why().map(|why| GameCheck { why })
    }

    /// Where a game without a verified result stands, for a badge. [None] where
    /// [`Self::check`] gives none: what verified it says more.
    pub fn open_state(&self) -> Option<CheckState> {
        self.check()
            .map(|check| check.state(CatalogueSupply::NoneInstalled))
    }
}

/// Reads one game's placement back: [Buckets] with only that game in it, as the
/// counting pass builds it. [None] for a verified game, an arcade set or a game
/// nothing could place (nothing to explain).
pub fn check_of(one: &Buckets) -> Option<GameCheck> {
    let why = if one.verified > 0 || one.arcade_sets_checked > 0 {
        return None;
    } else if one.checked_no_match > 0 {
        CheckWhy::NoMatch
    } else if one.checked_unsettled > 0 {
        CheckWhy::Unsettled(
            one.unsettled_reasons
                .keys()
                .next()
                .cloned()
                .unwrap_or_else(|| super::collection_counts::plain_unsettled_reason("")),
        )
    } else if one.needs_choice > 0 {
        CheckWhy::NeedsChoice
    } else if one.file_moved > 0 {
        CheckWhy::FileMoved
    } else if one.checked_again_later > 0 {
        CheckWhy::CheckedAgainLater
    } else if one.needs_checking_again > 0 {
        CheckWhy::NeedsCheckingAgain
    } else if one.tried_again_later > 0 {
        CheckWhy::TriedAgainLater
    } else if one.ready_to_check > 0 {
        CheckWhy::Ready
    } else {
        CheckWhy::Waiting(*one.waiting.keys().next()?)
    };
    Some(GameCheck { why })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(edit: impl FnOnce(&mut Buckets)) -> Buckets {
        let mut b = Buckets {
            current_games: 1,
            ..Default::default()
        };
        edit(&mut b);
        b
    }

    #[test]
    fn a_verified_game_has_nothing_to_explain() {
        assert_eq!(check_of(&one(|b| b.verified = 1)), None);
        assert_eq!(check_of(&one(|b| b.arcade_sets_checked = 1)), None);
        assert_eq!(check_of(&one(|b| b.unplaced = 1)), None);
    }

    #[test]
    fn every_waiting_reason_has_a_sentence_and_the_right_fix() {
        for (wait, fix) in [
            (WaitingFor::SystemKnown, CheckFix::SetSystem),
            (WaitingFor::Catalogue, CheckFix::AddCatalogue),
            (WaitingFor::FileAccess, CheckFix::ReconnectStorage),
            (WaitingFor::NetworkStorage, CheckFix::CheckNow),
            (WaitingFor::KindNotListed, CheckFix::AddCatalogue),
        ] {
            let check = check_of(&one(|b| {
                b.waiting.insert(wait, 1);
            }))
            .unwrap();
            assert_eq!(check.why, CheckWhy::Waiting(wait));
            assert!(check.sentence().starts_with("Not checked yet:"), "{wait:?}");
            assert_eq!(check.fix(), Some(fix), "{wait:?}");
        }
    }

    #[test]
    fn checked_games_are_never_offered_the_same_check_again() {
        let unsupported = check_of(&one(|b| {
            b.checked_unsettled = 1;
            b.unsettled_reasons.insert(REASON_NOT_MATCHABLE.into(), 1);
        }))
        .unwrap();
        assert_eq!(unsupported.kind(), Some(CheckKind::CheckedUnsupported));
        assert_eq!(unsupported.fix(), Some(CheckFix::AddCatalogue));
        let covered = check_of(&one(|b| {
            b.checked_unsettled = 1;
            b.unsettled_reasons
                .insert(REASON_FORMAT_NOT_COVERED.into(), 1);
        }))
        .unwrap();
        assert_eq!(covered.kind(), Some(CheckKind::CheckedUnsupported));
        let inconclusive = check_of(&one(|b| {
            b.checked_unsettled = 1;
            b.unsettled_reasons.insert(REASON_LISTED_TWICE.into(), 1);
        }))
        .unwrap();
        assert_eq!(inconclusive.kind(), Some(CheckKind::Inconclusive));
        let absent = check_of(&one(|b| b.checked_no_match = 1)).unwrap();
        assert_eq!(absent.kind(), Some(CheckKind::AbsentFromCatalogue));
        let never = check_of(&one(|b| b.ready_to_check = 1)).unwrap();
        assert_eq!(never.kind(), Some(CheckKind::NeverChecked));
        let blocked = check_of(&one(|b| {
            b.waiting.insert(WaitingFor::Catalogue, 1);
        }))
        .unwrap();
        assert_eq!(blocked.kind(), Some(CheckKind::Blocked));
        // Only a game that was never checked is offered a check.
        for check in [&unsupported, &covered, &inconclusive, &absent, &blocked] {
            assert_ne!(check.fix(), Some(CheckFix::CheckNow));
        }
    }

    #[test]
    fn only_a_game_never_checked_is_offered_a_check_and_each_state_is_told_apart() {
        for state in [
            CheckState::NotCheckedYet,
            CheckState::CheckedBefore,
            CheckState::FileMissingFromDisk,
            CheckState::StorageUnavailable,
            CheckState::ReadWhenAsked,
            CheckState::CatalogueNotInstalled,
            CheckState::CatalogueInstalledButUnassigned,
            CheckState::FormatNotSupported,
            CheckState::Inconclusive,
            CheckState::AbsentFromCatalogues,
            CheckState::Verified,
        ] {
            assert_eq!(
                state.next_step() == NextStep::CheckNow,
                matches!(
                    state,
                    CheckState::NotCheckedYet
                        | CheckState::CheckedBefore
                        | CheckState::ReadWhenAsked
                )
            );
        }
        let none = CatalogueSupply::NoneInstalled;
        // Never read, and read before: two states, side by side.
        let never = check_of(&one(|b| b.ready_to_check = 1)).unwrap();
        assert_eq!(never.state(none), CheckState::NotCheckedYet);
        for later in [0, 1] {
            let before = check_of(&one(|b| {
                b.needs_checking_again = 1;
                b.checked_again_later = later;
            }))
            .unwrap();
            assert_eq!(before.state(none), CheckState::CheckedBefore);
        }
        let waiting = |wait| {
            check_of(&one(|b| {
                b.waiting.insert(wait, 1);
            }))
            .unwrap()
        };
        let no_catalogue = waiting(WaitingFor::Catalogue);
        assert_eq!(no_catalogue.state(none), CheckState::CatalogueNotInstalled);
        assert_eq!(
            no_catalogue.state(CatalogueSupply::InstalledUnassigned),
            CheckState::CatalogueInstalledButUnassigned
        );
        assert_eq!(
            waiting(WaitingFor::FileAccess).state(none),
            CheckState::StorageUnavailable
        );
        // Left out by rule, each for its own reason: neither waits its turn.
        assert_eq!(
            waiting(WaitingFor::NetworkStorage).state(none),
            CheckState::ReadWhenAsked
        );
        assert_eq!(
            waiting(WaitingFor::KindNotListed).state(none),
            CheckState::FormatNotSupported
        );
        let moved = check_of(&one(|b| b.file_moved = 1)).unwrap();
        assert_eq!(moved.state(none), CheckState::FileMissingFromDisk);
        let unsupported = check_of(&one(|b| {
            b.checked_unsettled = 1;
            b.unsettled_reasons.insert(REASON_NOT_MATCHABLE.into(), 1);
        }))
        .unwrap();
        assert_eq!(unsupported.state(none), CheckState::FormatNotSupported);
        let absent = check_of(&one(|b| b.checked_no_match = 1)).unwrap();
        assert_eq!(absent.state(none), CheckState::AbsentFromCatalogues);
    }

    #[test]
    fn an_unsettled_game_says_why_in_the_counts_own_words() {
        let check = check_of(&one(|b| {
            b.checked_unsettled = 1;
            b.unsettled_reasons
                .insert("the catalogue lists it more than once".into(), 1);
        }))
        .unwrap();
        assert_eq!(
            check.sentence(),
            "Checked, but not settled: the catalogue lists it more than once."
        );
        assert_eq!(check.fix(), Some(CheckFix::ChooseMatch));
    }

    #[test]
    fn an_unsettled_game_with_nothing_to_choose_between_is_not_offered_a_choice() {
        let check = check_of(&one(|b| {
            b.checked_unsettled = 1;
            b.unsettled_reasons.insert(
                "its archive's contents could not be matched to a catalogue entry".into(),
                1,
            );
        }))
        .unwrap();
        assert_eq!(check.fix(), Some(CheckFix::SeeEvidence));
    }

    #[test]
    fn checked_with_no_match_or_moved_away_has_no_button() {
        let no_match = check_of(&one(|b| b.checked_no_match = 1)).unwrap();
        let moved = check_of(&one(|b| b.file_moved = 1)).unwrap();
        assert_eq!((no_match.fix(), moved.fix()), (None, None));
        assert!(moved.sentence().contains("nothing is lost"));
    }

    #[test]
    fn ready_and_changed_games_point_at_the_one_game_check() {
        let ready = check_of(&one(|b| b.ready_to_check = 1)).unwrap();
        let again = check_of(&one(|b| b.needs_checking_again = 1)).unwrap();
        let later = check_of(&one(|b| {
            b.needs_checking_again = 1;
            b.checked_again_later = 1;
        }))
        .unwrap();
        assert!(later.sentence().contains("a day after that try"));
        assert_eq!(later.fix(), Some(CheckFix::CheckNow));
        assert_eq!(ready.fix(), Some(CheckFix::CheckNow));
        assert_eq!(again.fix(), Some(CheckFix::CheckNow));
    }
}
