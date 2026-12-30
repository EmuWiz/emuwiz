//! Evidence on the page that a game belongs to another system than the one it
//! is filed under, for the Needs review row's "move it to ...?" offer.
//!
//! Pure: it reads only what the page already holds (the game's path and the
//! system the library gives it). It never reads the disk or the database and
//! never decides anything: the person chooses, and the move changes records
//! only, with its Undo.

use archivefs_core::dat::rom_organisation::name_sources::RuleRow;

use super::RuleState;

/// What the person asked of a game's system on its row: the move the
/// evidence offers, or its Undo. Records only; the app runs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::gui_v2) enum SystemAsk {
    Move {
        path: std::path::PathBuf,
        platform: &'static str,
    },
    Undo {
        path: std::path::PathBuf,
    },
}

/// Another system the game's own evidence names, and that evidence in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OtherSystem {
    /// The system as the library stores it (for example "Xbox360").
    pub platform: &'static str,
    /// Why, in plain English, naming the evidence.
    pub why: String,
}

/// The other system this game's evidence names, or `None` unless that
/// evidence is strong. Today's evidence: the nearest folder above the game
/// that names a system names a different one than the game is filed under
/// (a "microsoft_xbox360" folder inside an "xbox" folder). A folder that names
/// the game's own system, or an equivalent name of it, means nothing is offered.
pub(super) fn other_system_hint(state: &RuleState, row: &RuleRow) -> Option<OtherSystem> {
    let filed = state.platform_of(&row.source);
    if filed.is_empty() || filed == crate::gui_v2::library::UNKNOWN_PLATFORM {
        return None;
    }
    let (named, folder) =
        archivefs_core::platform::other_system::other_system_from_folders(&row.source, filed)?;
    let filed = archivefs_core::canonical_platform_for_alias(filed).unwrap_or(filed);
    let display = archivefs_core::platform::display_name_for(named);
    let filed_display = archivefs_core::platform::display_name_for(filed);
    Some(OtherSystem {
        platform: named,
        why: format!(
            "It is filed under {filed_display}, but the folder it is in, \u{201c}{folder}\u{201d}, names {display}."
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn row(path: &str) -> RuleRow {
        RuleRow {
            source: PathBuf::from(path),
            title: String::new(),
            current: String::new(),
            proposed: None,
            candidates: Vec::new(),
            agreed: None,
            preview: Err(String::new()),
            refusal: None,
        }
    }

    fn state_with(path: &str, platform: &str) -> RuleState {
        let mut state = RuleState::default();
        state
            .platforms
            .insert(PathBuf::from(path), platform.to_owned());
        state
    }

    #[test]
    fn an_xbox_360_folder_inside_the_xbox_folder_is_offered_xbox_360() {
        let path = "/games/xbox/microsoft_xbox360_f_part1/Fable II (USA, Europe).zip";
        let hint = other_system_hint(&state_with(path, "Xbox"), &row(path))
            .expect("the folder names Xbox 360");
        assert_eq!(hint.platform, "Xbox360");
        assert!(
            hint.why.contains("microsoft_xbox360_f_part1"),
            "{}",
            hint.why
        );
    }

    #[test]
    fn nothing_is_offered_without_strong_evidence() {
        // Its own system's folder: nothing to offer.
        let path = "/games/xbox/Fable - The Lost Chapters (USA).iso";
        assert_eq!(
            other_system_hint(&state_with(path, "Xbox"), &row(path)),
            None
        );
        // The nearest folder names the filed system; an outer one does not count.
        let path = "/games/xbox360/xbox/Halo (USA).iso";
        assert_eq!(
            other_system_hint(&state_with(path, "Xbox"), &row(path)),
            None
        );
        // A folder that names no system, and a game of unknown system.
        let path = "/games/misc/Fable III (USA, Europe).zip";
        assert_eq!(
            other_system_hint(&state_with(path, "Xbox"), &row(path)),
            None
        );
        let path = "/games/xbox360/Fable III.zip";
        assert_eq!(other_system_hint(&RuleState::default(), &row(path)), None);
    }
}
