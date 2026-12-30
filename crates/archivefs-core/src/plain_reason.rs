//! One shape for "why this could not be done": what happened, why that stops
//! the operation, what the person can do, and the developer's own words kept
//! apart.
//!
//! A refusal is written where it happens ([`Refusal::say`]) and travels as
//! text, through journals too. A code in its technical details lets a page,
//! or Mr Wizzy, read the same structure back ([`Reason::read`]) without
//! guessing from the sentence. Whether files were changed is for the caller
//! to say: a preview changes none, a run knows what it did.

pub use crate::dat::rom_organisation::game_rename::DETAILS_MARK;

/// What a person can do about a refusal. A page shows only those it offers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ReasonAction {
    /// Make a new preview.
    LookAgain,
    /// Scan the game folder the file is in.
    ScanFolder,
    /// See which game folders are switched on and connected.
    ReviewFolders,
    /// See the library entries whose file is gone.
    ReviewMissing,
    /// Check this game against its catalogue again.
    RecheckGame,
    /// Give this game another name.
    ChooseAnotherName,
}

/// Why the library refuses a move or a rename.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Refusal {
    ChangedSincePreview,
    FileChanged,
    NotListed,
    ListedTwice,
    NameInLibrary,
    NameKept,
    CheckOfAnotherGame,
    FolderOff,
    FolderAway,
    OutsideFolders,
    OtherLibrary,
    NotSaved,
}

impl Refusal {
    pub const ALL: [Self; 12] = [
        Self::ChangedSincePreview,
        Self::FileChanged,
        Self::NotListed,
        Self::ListedTwice,
        Self::NameInLibrary,
        Self::NameKept,
        Self::CheckOfAnotherGame,
        Self::FolderOff,
        Self::FolderAway,
        Self::OutsideFolders,
        Self::OtherLibrary,
        Self::NotSaved,
    ];

    /// Never changed once released: journals hold it.
    fn code(self) -> &'static str {
        match self {
            Self::ChangedSincePreview => "changed-since-preview",
            Self::FileChanged => "file-changed",
            Self::NotListed => "not-listed",
            Self::ListedTwice => "listed-twice",
            Self::NameInLibrary => "name-in-library",
            Self::NameKept => "name-kept",
            Self::CheckOfAnotherGame => "check-of-another-game",
            Self::FolderOff => "folder-off",
            Self::FolderAway => "folder-away",
            Self::OutsideFolders => "outside-folders",
            Self::OtherLibrary => "other-library",
            Self::NotSaved => "not-saved",
        }
    }

    pub fn what(self) -> &'static str {
        match self {
            Self::ChangedSincePreview => {
                "Your library was scanned or changed after this preview was made."
            }
            Self::FileChanged => {
                "This file's size or date is not what your library recorded for it."
            }
            Self::NotListed => "Your library does not list this file at its present place.",
            Self::ListedTwice => "Your library lists this file more than once.",
            Self::NameInLibrary => {
                "Another game in your library already has this name in this folder."
            }
            Self::NameKept => {
                "This name still belongs to an older library entry whose file is gone."
            }
            Self::CheckOfAnotherGame => {
                "A saved catalogue check for this file's place belongs to another game."
            }
            Self::FolderOff => "This game's folder is switched off or was taken out of EmuWiz.",
            Self::FolderAway => {
                "This game's folder cannot be reached, or another drive is in its place."
            }
            Self::OutsideFolders => {
                "This file, or its new place, is not inside a game folder that is switched on."
            }
            Self::OtherLibrary => "This was prepared in another copy of your EmuWiz library.",
            Self::NotSaved => "EmuWiz could not record this change safely.",
        }
    }

    pub fn why(self) -> &'static str {
        match self {
            Self::ChangedSincePreview => {
                "The preview is out of date, so look again to get a new one."
            }
            Self::FileChanged => {
                "It may be a different file now. Scan its game folder, then look again."
            }
            Self::NotListed => {
                "Without its entry, EmuWiz cannot keep its saves and artwork with it. Scan its game folder, then look again."
            }
            Self::ListedTwice => {
                "EmuWiz cannot tell which entry to rename. Scan its game folder, then look again."
            }
            Self::NameInLibrary => {
                "Using it again would mix up the two games. Choose another name, or scan the game folder if that game is no longer there."
            }
            Self::NameKept => {
                "EmuWiz keeps that entry with anything saved for it. If it is this game, renamed outside EmuWiz, scan its game folder: EmuWiz connects the two when it is certain."
            }
            Self::CheckOfAnotherGame => {
                "EmuWiz cannot tell which game that check describes. Check this game again."
            }
            Self::FolderOff => {
                "EmuWiz changes only files in folders you switched on. Switch it on in Game folders to go on."
            }
            Self::FolderAway => {
                "EmuWiz does not touch a drive it does not recognise. Connect the right drive, then look again."
            }
            Self::OutsideFolders => {
                "EmuWiz changes only files in folders you added. Add the folder, or choose another place."
            }
            Self::OtherLibrary => {
                "It does not fit the library in use now, so look again to get a new preview."
            }
            Self::NotSaved => {
                "It stopped, so that your library and your files still agree. Try again."
            }
        }
    }

    pub fn actions(self) -> &'static [ReasonAction] {
        use ReasonAction as A;
        match self {
            Self::ChangedSincePreview | Self::OtherLibrary | Self::NotSaved => &[A::LookAgain],
            Self::FileChanged | Self::NotListed | Self::ListedTwice => {
                &[A::ScanFolder, A::LookAgain]
            }
            Self::NameInLibrary => &[A::ChooseAnotherName, A::ScanFolder],
            Self::NameKept => &[A::ScanFolder, A::ReviewMissing, A::ChooseAnotherName],
            Self::CheckOfAnotherGame => &[A::RecheckGame],
            Self::FolderOff | Self::OutsideFolders => &[A::ReviewFolders],
            Self::FolderAway => &[A::ReviewFolders, A::LookAgain],
        }
    }

    /// The refusal as one message. `technical` is for a developer.
    pub fn say(self, technical: impl AsRef<str>) -> String {
        format!(
            "{} {}{DETAILS_MARK}{} [reason: {}]",
            self.what(),
            self.why(),
            technical.as_ref().trim(),
            self.code()
        )
    }

    fn of(message: &str) -> Option<Self> {
        let at = message.rfind("[reason: ")? + "[reason: ".len();
        let code = message[at..].split(']').next()?;
        Self::ALL.into_iter().find(|refusal| refusal.code() == code)
    }
}

/// A refusal message read back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reason {
    /// What a person reads: what happened and why that stops it.
    pub said: String,
    /// Known when the message was written by [`Refusal::say`].
    pub refusal: Option<Refusal>,
    pub actions: Vec<ReasonAction>,
    /// For the closed "Technical details".
    pub technical: Option<String>,
}

impl Reason {
    /// A message without a code keeps its words; nothing is made up for it.
    pub fn read(message: &str) -> Self {
        let refusal = Refusal::of(message);
        // The database's own words, whoever passed them on.
        let lower = message.to_lowercase();
        if refusal.is_none()
            && (lower.contains("database is locked") || lower.contains("database is busy"))
        {
            return Self {
                said: "EmuWiz was saving something else in your library at that moment. Look again in a moment."
                    .into(),
                refusal,
                actions: vec![ReasonAction::LookAgain],
                technical: Some(message.trim().to_string()),
            };
        }
        let (said, technical) = match message.split_once(DETAILS_MARK) {
            Some((said, details)) => (said, Some(details.replace(DETAILS_MARK, "\n"))),
            None => (message, None),
        };
        let actions = match refusal {
            Some(refusal) => refusal.actions().to_vec(),
            None if crate::dat::rename_apply::preflight::says_name_is_taken(said) => {
                vec![ReasonAction::ChooseAnotherName, ReasonAction::LookAgain]
            }
            None => Vec::new(),
        };
        Self {
            said: said.trim().to_string(),
            refusal,
            actions,
            technical,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_refusal_reads_back_as_itself_and_uses_no_developer_words() {
        for refusal in Refusal::ALL {
            let message = refusal.say("catalogue association changed at /x/y");
            let read = Reason::read(&message);
            assert_eq!(read.refusal, Some(refusal));
            assert_eq!(read.said, format!("{} {}", refusal.what(), refusal.why()));
            assert!(!read.actions.is_empty(), "{refusal:?} is a dead end");
            assert!(
                read.technical
                    .unwrap()
                    .contains("association changed at /x/y")
            );
            // As a journal or a longer message carries it.
            let inside = Reason::read(&format!("The rename did not complete ({message})."));
            assert_eq!(inside.refusal, Some(refusal));
            let said = read.said.to_lowercase();
            for word in [
                "fingerprint",
                "association",
                "collision",
                "stale",
                "binding",
                "identity",
                "digest",
                "journal",
                "transaction",
                "sidecar",
                "regenerate",
                "database",
            ] {
                assert!(!said.contains(word), "{refusal:?}: {word}");
            }
        }
    }

    #[test]
    fn a_message_without_a_code_keeps_its_words_and_promises_nothing() {
        let read = Reason::read("The folder already has that name. Nothing was changed.");
        assert_eq!(
            read.said,
            "The folder already has that name. Nothing was changed."
        );
        assert_eq!((read.refusal, read.technical), (None, None));
        assert!(read.actions.is_empty());
        let busy = Reason::read("database is locked");
        assert!(!busy.said.contains("database"), "{}", busy.said);
        assert_eq!(busy.technical.as_deref(), Some("database is locked"));
    }
}
