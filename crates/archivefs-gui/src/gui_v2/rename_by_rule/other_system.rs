//! Evidence on the page that a game belongs to another system than the one it
//! is filed under, for the Needs review row's "move it to ...?" offer.
//!
//! Pure: it reads only what the page already holds (the game's path and the
//! system the library gives it). It never reads the disk or the database and
//! never decides anything: the person chooses, and the move changes records
//! only, with its Undo.

use archivefs_core::dat::rom_organisation::name_sources::RuleRow;

use super::RuleState;

/// Another system the game's own evidence names, and that evidence in words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct OtherSystem {
    /// The system as the library stores it (for example "Xbox360").
    pub platform: String,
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
    let filed = archivefs_core::canonical_platform_for_alias(filed).unwrap_or(filed);
    let (folder, named) = nearest_folder_system(&row.source)?;
    if same_system(filed, named) {
        return None;
    }
    let display = archivefs_core::platform::display_name_for(named);
    let filed_display = archivefs_core::platform::display_name_for(filed);
    Some(OtherSystem {
        platform: named.to_owned(),
        why: format!(
            "It is filed under {filed_display}, but the folder it is in, \u{201c}{folder}\u{201d}, names {display}."
        ),
    })
}

/// The nearest folder above `path` that names a system, and that system. A
/// folder names a system when its whole name does, or when a run of the
/// words in it does ("microsoft_xbox360_f_part1" names Xbox 360). Runs of
/// fewer than four letters are not trusted: "gb" or "pc" in a folder name is
/// too often something else.
fn nearest_folder_system(path: &std::path::Path) -> Option<(String, &'static str)> {
    let folders = path.parent()?.components().rev();
    for component in folders {
        let std::path::Component::Normal(name) = component else {
            continue;
        };
        let name = name.to_string_lossy();
        if let Some(platform) = folder_names_system(&name) {
            return Some((name.into_owned(), platform));
        }
    }
    None
}

fn folder_names_system(name: &str) -> Option<&'static str> {
    if let Some(platform) = archivefs_core::platform::detect::platform_for_folder_name(name) {
        return Some(platform.id);
    }
    let words: Vec<&str> = name
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .collect();
    // Longest runs first, so "microsoft xbox 360" wins over "xbox".
    for length in (1..=words.len().min(3)).rev() {
        for run in words.windows(length) {
            let joined: String = run.concat();
            if joined.len() < 4 {
                continue;
            }
            if let Some(platform) =
                archivefs_core::platform::detect::platform_for_folder_name(&joined)
            {
                return Some(platform.id);
            }
        }
    }
    None
}

/// Whether two system names are the same system (PC Engine and TurboGrafx-16).
fn same_system(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
        || archivefs_core::platform::equivalent_platform_ids(a)
            .into_iter()
            .any(|same| same.eq_ignore_ascii_case(b))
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
