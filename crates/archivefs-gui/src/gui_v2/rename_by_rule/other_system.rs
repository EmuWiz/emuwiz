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
///
/// A folder's name only ever corrects another folder's: a game whose system
/// was read from the game itself, found in a catalogue or chosen by the person
/// is offered nothing ([`from_the_game`]).
pub(super) fn other_system_hint(state: &RuleState, row: &RuleRow) -> Option<OtherSystem> {
    let filed = state.platform_of(&row.source);
    if filed.is_empty() || filed == crate::gui_v2::library::UNKNOWN_PLATFORM {
        return None;
    }
    if state.system_from_the_game.contains(&row.source) {
        return None;
    }
    let (named, folder) =
        archivefs_core::platform::other_system::other_system_from_folders(&row.source, filed)?;
    // A PlayStation package is never moved or flagged because its original
    // game belongs to another system (owner 2027-01-01): a Classic or
    // converted package sits with the system that plays it.
    if playstation_package(&row.source, filed, named) {
        return None;
    }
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

impl RuleState {
    /// The library was read again: each listed game has the system the library
    /// gives it now, so the row, its system's count and the next look at its
    /// name follow a move (or its Undo), wherever it was made. Cheap where
    /// nothing changed; reads no disk.
    fn systems_follow(&mut self, library: &crate::gui_v2::library::Library) {
        let changed: std::collections::HashMap<std::path::PathBuf, String> = self
            .art_ids
            .iter()
            .filter_map(|(path, id)| {
                let game = library.game(*id)?;
                let known = self.platforms.get(path)?;
                (game.archive.absolute_path == *path && game.platform != *known)
                    .then(|| (path.clone(), game.platform.clone()))
            })
            .collect();
        if changed.is_empty() {
            return;
        }
        for game in &mut self.last_games {
            if let Some(system) = changed.get(&game.path) {
                game.platform.clone_from(system);
            }
        }
        // A playlist has no place in the library: it has its discs' system, so
        // it is asked again where a disc beside it moved.
        let folders: std::collections::HashSet<_> =
            changed.keys().filter_map(|path| path.parent()).collect();
        let listed = &self.art_ids;
        self.platforms.retain(|path, _| {
            listed.contains_key(path) || path.parent().is_none_or(|at| !folders.contains(at))
        });
        drop(folders);
        self.platforms.extend(changed);
        super::by_system::know_systems_of(&mut self.platforms, &self.last_games, &self.rows);
        // Of the games listed, which the page's choice of games may no longer be.
        self.system_from_the_game = self
            .art_ids
            .iter()
            .filter(|(_, id)| library.game(**id).is_some_and(from_the_game))
            .map(|(path, _)| path.clone())
            .collect();
        if !self.platforms.values().any(|name| *name == self.system) {
            self.system.clear();
        }
        // The counts of each system are made from these.
        self.rows_made_again();
    }
}

impl crate::gui_v2::App {
    /// See [`RuleState::systems_follow`].
    pub(in crate::gui_v2) fn rename_systems_follow_library(&mut self) {
        self.rename_rule.systems_follow(&self.library);
    }
}

/// Whether the game's system rests on more than where the game lies.
pub(in crate::gui_v2) fn from_the_game(game: &crate::gui_v2::library::Game) -> bool {
    game.dat_exact.is_some()
        || game
            .archive
            .platform_source
            .as_deref()
            .is_some_and(|source| !archivefs_core::system_is_only_from_a_folder(source))
}

/// A PlayStation system, by the name the library shows for it.
fn playstation(platform: &str) -> bool {
    let canonical = archivefs_core::canonical_platform_for_alias(platform).unwrap_or(platform);
    archivefs_core::platform::display_name_for(canonical).contains("PlayStation")
}

/// A package file of a PlayStation system, or any game whose two systems
/// are both PlayStation ones.
fn playstation_package(path: &std::path::Path, filed: &str, named: &str) -> bool {
    let package = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("pkg"));
    (playstation(filed) && playstation(named))
        || (package && (playstation(filed) || playstation(named)))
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

    /// A PlayStation package in a folder that names another system is left
    /// where it is filed; other systems keep the offer.
    #[test]
    fn a_playstation_package_is_never_offered_another_system() {
        let path = "/games/ps4/ps2/UP0000-CUSA00000_00-MADEUPCLASSIC000-A0100-V0100.pkg";
        assert_eq!(
            other_system_hint(&state_with(path, "PS4"), &row(path)),
            None
        );
        let path = "/games/ps3/psx/Made Up Classic/EBOOT.PBP";
        assert_eq!(
            other_system_hint(&state_with(path, "PS3"), &row(path)),
            None
        );
        let path = "/games/xbox/ps3/made-up.pkg";
        assert_eq!(
            other_system_hint(&state_with(path, "Xbox"), &row(path)),
            None
        );
        assert!(playstation("PS2") && playstation("PSP") && !playstation("Xbox"));
    }

    /// An Xbox 360 game, known from its disc image, in a folder named "xbox":
    /// the folder's name is no reason to offer the Xbox.
    #[test]
    fn a_folder_name_never_speaks_against_what_the_game_itself_says() {
        let path = "/games/xbox/Made Up Quest III (USA, Europe).zip";
        for (source, offered) in [
            ("confirmed_folder", true),
            ("folder_alias", true),
            ("folder_name_auto", true),
            ("disc_image_layout", false),
            ("header_identity", false),
            ("registry_detector", false),
            ("archive_member_structure", false),
            ("verified_dat", false),
            (archivefs_core::MANUAL_PLATFORM_SOURCE, false),
        ] {
            let library =
                crate::gui_v2::library::Library::new(vec![archivefs_core::PersistedArchive {
                    id: 1,
                    source_folder_id: 1,
                    relative_path: "xbox/Made Up Quest III (USA, Europe).zip".into(),
                    absolute_path: path.into(),
                    archive_kind: "zip".into(),
                    display_name: "Made Up Quest III (USA, Europe)".into(),
                    normalized_name: "made up quest iii".into(),
                    size_bytes: Some(1),
                    modified_time_unix_seconds: Some(1),
                    platform: Some("Xbox360".into()),
                    platform_source: Some(source.into()),
                    last_known_health: "pending".into(),
                    last_seen_at: "now".into(),
                    last_verified_missing_at: None,
                    identity_report: None,
                }]);
            let game = library.game(1).expect("the game");
            let mut state = state_with(path, "Xbox360");
            state.system_from_the_game = [game]
                .into_iter()
                .filter(|game| from_the_game(game))
                .map(|game| game.archive.absolute_path.clone())
                .collect();
            let hint = other_system_hint(&state, &row(path));
            assert_eq!(hint.is_some(), offered, "{source}: {hint:?}");
        }
    }

    /// After a move the row names the new system as soon as the library is
    /// read again, without "Check names"; after Undo the old one, and the
    /// question is back.
    #[test]
    fn a_moved_games_row_follows_the_library_and_its_undo() {
        let path = "/games/xbox/microsoft_xbox360_f_part1/Made Up Quest (USA).zip";
        let library = |system: &str, source: &str| {
            std::sync::Arc::new(crate::gui_v2::library::Library::new(vec![
                archivefs_core::PersistedArchive {
                    id: 1,
                    source_folder_id: 1,
                    relative_path: "xbox/microsoft_xbox360_f_part1/Made Up Quest (USA).zip".into(),
                    absolute_path: path.into(),
                    archive_kind: "zip".into(),
                    display_name: "Made Up Quest (USA)".into(),
                    normalized_name: "made up quest".into(),
                    size_bytes: Some(1),
                    modified_time_unix_seconds: Some(1),
                    platform: Some(system.into()),
                    platform_source: Some(source.into()),
                    last_known_health: "pending".into(),
                    last_seen_at: "now".into(),
                    last_verified_missing_at: None,
                    identity_report: None,
                },
            ]))
        };
        let context = eframe::egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        app.library = library("Xbox", "folder_alias");
        let game = app.library.game(1).expect("the game");
        let filed = game.platform.clone();
        app.rename_rule.last_games = vec![super::super::RuleGame {
            path: PathBuf::from(path),
            title: String::new(),
            platform: filed.clone(),
        }];
        app.rename_rule.platforms.insert(path.into(), filed.clone());
        app.rename_rule.art_ids.insert(path.into(), 1);
        app.rename_rule.system = filed.clone();
        let playlist = "/games/xbox/microsoft_xbox360_f_part1/Made Up Quest (USA).m3u";
        app.rename_rule.rows = vec![row(path), row(playlist)];
        app.rename_rule
            .platforms
            .insert(playlist.into(), filed.clone());
        assert!(other_system_hint(&app.rename_rule, &row(path)).is_some());

        app.library = library("Xbox360", archivefs_core::MANUAL_PLATFORM_SOURCE);
        app.complete_library_is_in();
        let moved = app.library.game(1).expect("the game").platform.clone();
        assert_ne!(moved, filed);
        assert_eq!(app.rename_rule.platform_of(path.as_ref()), moved);
        assert_eq!(app.rename_rule.last_games[0].platform, moved);
        assert_eq!(app.rename_rule.platform_of(playlist.as_ref()), moved);
        // Chosen by the person, though the page's choice of games is empty.
        assert!(
            app.rename_rule
                .system_from_the_game
                .contains(std::path::Path::new(path))
        );
        assert!(app.rename_rule.system.is_empty(), "no game of it is left");
        assert_eq!(other_system_hint(&app.rename_rule, &row(path)), None);
        let times = app.rename_rule.times_made_again();
        app.complete_library_is_in();
        assert_eq!(app.rename_rule.times_made_again(), times, "nothing changed");

        app.library = library("Xbox", "folder_alias");
        app.complete_library_is_in();
        assert_eq!(app.rename_rule.platform_of(path.as_ref()), filed);
        assert!(other_system_hint(&app.rename_rule, &row(path)).is_some());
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
