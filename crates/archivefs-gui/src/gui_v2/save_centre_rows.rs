//! What a Save Centre row says about one save, save state or memory card, in
//! a player's words: what kind of thing it is, which emulator keeps it and
//! when it last changed. Pure data from the inventory the existing worker
//! already gathered; nothing here touches a file except
//! [`modified_times`], which runs on that worker, never on the page thread.
//! Which game a row belongs to, and what can be done with it, stay decided by
//! the existing association and restore code (`saves_states`).
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use archivefs_core::persistent_state_inventory::{PersistentStateRecord, PersistentStateType};

/// When each listed save last changed (seconds since the epoch). A save whose
/// time cannot be read simply has no entry: no date is shown, nothing is guessed.
pub(super) type Modified = BTreeMap<PathBuf, i64>;

/// Reads the last-changed time of every record. Worker thread only: it
/// stats each path, which may sit on a slow or removable drive. A link is not
/// followed, so the time is that of the entry the emulator itself wrote.
pub(super) fn modified_times(records: &[PersistentStateRecord]) -> Modified {
    records
        .iter()
        .filter_map(|record| {
            let modified = std::fs::symlink_metadata(&record.path)
                .ok()?
                .modified()
                .ok()?;
            let seconds = match modified.duration_since(UNIX_EPOCH) {
                Ok(after) => i64::try_from(after.as_secs()).ok()?,
                Err(before) => -i64::try_from(before.duration().as_secs()).ok()?,
            };
            Some((record.path.clone(), seconds))
        })
        .collect()
}

/// The library game a save is verifiably tied to, for its name and cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RowGame {
    pub id: i64,
    pub title: String,
    pub platform: String,
}

pub(super) type RowGames = BTreeMap<PathBuf, RowGame>;

/// Orders saves newest first by when they last changed; a save whose time
/// is unknown goes last. Equal times keep the inventory's own order.
pub(super) fn newest_first(records: &mut [PersistentStateRecord], modified: &Modified) {
    records.sort_by(|a, b| modified.get(&b.path).cmp(&modified.get(&a.path)));
}

/// Ties each record to its game by the existing identity rule
/// (`saves_states::record_belongs_to_game`) and nothing weaker: a file name
/// never names a game here. Candidate games come from an index of the
/// library's own verified identities and cartridge paths, so this is one
/// pass over the library, not one per save.
pub(super) fn confirmed_games(
    records: &[PersistentStateRecord],
    library: &[super::library::Game],
) -> RowGames {
    use archivefs_core::game_identity::IdentityStatus;
    use std::collections::HashMap;
    let mut by_path: HashMap<&std::path::Path, Vec<&super::library::Game>> = HashMap::new();
    let mut by_identity: HashMap<
        (archivefs_core::game_identity::IdentityKind, &str),
        Vec<&super::library::Game>,
    > = HashMap::new();
    for game in library {
        by_path
            .entry(game.archive.absolute_path.as_path())
            .or_default()
            .push(game);
        if let Some(report) = game.archive.identity_report.as_ref() {
            for evidence in &report.evidence {
                if evidence.status == IdentityStatus::Verified
                    && let Some(value) = evidence.value.as_deref()
                {
                    by_identity
                        .entry((evidence.kind, value))
                        .or_default()
                        .push(game);
                }
            }
        }
    }
    let mut found = RowGames::new();
    for record in records {
        let mut candidates: Vec<&super::library::Game> = Vec::new();
        if let Some(origin) = record.sram_origin.as_ref() {
            candidates.extend(
                by_path
                    .get(origin.context.cartridge.path.as_path())
                    .into_iter()
                    .flatten(),
            );
        }
        for identity in &record.game_identity {
            if identity.status == IdentityStatus::Verified
                && let Some(value) = identity.value.as_deref()
            {
                candidates.extend(
                    by_identity
                        .get(&(identity.kind, value))
                        .into_iter()
                        .flatten(),
                );
            }
        }
        // Exactly one game, and the full existing rule agrees: otherwise the
        // row stays unmatched (two games for one save are never guessed between).
        candidates.sort_by_key(|game| game.archive.id);
        candidates.dedup_by_key(|game| game.archive.id);
        if let [game] = candidates.as_slice()
            && super::saves_states::record_belongs_to_game(record, game)
        {
            found.insert(
                record.path.clone(),
                RowGame {
                    id: game.archive.id,
                    title: game.title.clone(),
                    platform: game.platform.clone(),
                },
            );
        }
    }
    found
}

/// The kind of thing a row is, for its icon, heading and plain description.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SaveKind {
    GameSave,
    SaveState,
    MemoryCard,
    SystemStorage,
    EmulatorSettings,
    ManagedElsewhere,
    Unknown,
}

impl SaveKind {
    pub(super) fn of(record: &PersistentStateRecord) -> Self {
        match record.state_type {
            PersistentStateType::NativeSave => Self::GameSave,
            PersistentStateType::SaveState => Self::SaveState,
            PersistentStateType::MemoryCard => Self::MemoryCard,
            PersistentStateType::NandOrVirtualDisk => Self::SystemStorage,
            PersistentStateType::ConfigBoundState => Self::EmulatorSettings,
            PersistentStateType::CloudManaged => Self::ManagedElsewhere,
            PersistentStateType::Unknown => Self::Unknown,
        }
    }
    /// The short heading a row shows.
    pub(super) fn heading(self) -> &'static str {
        match self {
            Self::GameSave => "Game save",
            Self::SaveState => "Save state",
            Self::MemoryCard => "Memory card",
            Self::SystemStorage => "System storage",
            Self::EmulatorSettings => "Emulator settings",
            Self::ManagedElsewhere => "Managed elsewhere",
            Self::Unknown => "Unknown",
        }
    }
    /// One plain sentence about it (the longer reasons live under Advanced).
    pub(super) fn description(self) -> &'static str {
        match self {
            Self::GameSave => "Your progress in the game.",
            Self::SaveState => "A snapshot of the running game.",
            Self::MemoryCard => "Holds the saves of one or more games.",
            Self::SystemStorage => "The system's own storage, shared by several games.",
            Self::EmulatorSettings => "Emulator settings tied to one setup.",
            Self::ManagedElsewhere => "Kept by another service, not by EmuWiz.",
            Self::Unknown => "EmuWiz could not tell what this is.",
        }
    }
}

/// How long ago `then` was, in a player's words, at `now` (both seconds
/// since the epoch). A time in the future reads as just now rather than
/// showing a negative age.
pub(super) fn plain_age(now: i64, then: i64) -> String {
    let seconds = now.saturating_sub(then).max(0);
    let plural = |n: i64, unit: &str| format!("{n} {unit}{} ago", if n == 1 { "" } else { "s" });
    match seconds {
        0..=59 => "Just now".to_string(),
        60..=3_599 => plural(seconds / 60, "minute"),
        3_600..=86_399 => plural(seconds / 3_600, "hour"),
        86_400..=2_591_999 => plural(seconds / 86_400, "day"),
        2_592_000..=31_103_999 => plural(seconds / 2_592_000, "month"),
        _ => plural(seconds / 31_104_000, "year"),
    }
}

/// The date a row shows: how long ago it changed, or nothing when unknown.
pub(super) fn date_label(
    modified: &Modified,
    record: &PersistentStateRecord,
    now: i64,
) -> Option<String> {
    modified.get(&record.path).map(|then| plain_age(now, *then))
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::persistent_state_inventory::{
        PortabilityClass, StateEmulator, StatePathOrigin,
    };

    fn record(path: &std::path::Path, state_type: PersistentStateType) -> PersistentStateRecord {
        PersistentStateRecord {
            sram_origin: None,
            emulator: StateEmulator::RetroArch,
            selected_installation: None,
            state_type,
            game_identity: Vec::new(),
            path: path.to_path_buf(),
            container_path: None,
            slot_profile_account: None,
            emulator_version: None,
            firmware_context: None,
            portability_class: PortabilityClass::SafeToCopy,
            source_path_origin: StatePathOrigin::Configured,
            provenance: String::new(),
            sha256: None,
            size_bytes: 0,
            warnings: Vec::new(),
        }
    }

    /// Review C B1: a state the worker did not match is "not known yet" on
    /// the page; nothing builds a candidate for every library game while the
    /// page draws (that froze the window with the kept last check: 81% of
    /// the window thread at 2,994 saves and 146,952 games).
    #[test]
    fn the_page_never_works_out_a_name_match_itself() {
        use super::super::saves_states::{NameMatches, listed_name_match, matched_by_name};
        use archivefs_core::save_library::state_names::{Associations, FilenameMatch};
        let state = record(
            std::path::Path::new("/states/Some Game.state"),
            PersistentStateType::SaveState,
        );
        assert!(matched_by_name(&state));
        // The library is not needed: an empty one is passed, and a game of
        // the same name would not be looked for either.
        let none = listed_name_match(&state, &[], &Associations::default(), &NameMatches::new());
        assert_eq!(none, None, "not known yet, never worked out here");
        let mut found = NameMatches::new();
        found.insert(state.path.clone(), FilenameMatch::Unique(5));
        assert_eq!(
            listed_name_match(&state, &[], &Associations::default(), &found),
            Some(FilenameMatch::Unique(5))
        );
    }

    /// ORACLE 2026-12-23: the Save Centre lists the newest save first; one
    /// whose time is unknown goes last, and equal times keep their order.
    #[test]
    fn saves_are_listed_newest_first() {
        let path = std::path::Path::new;
        let mut records = vec![
            record(path("/s/a.srm"), PersistentStateType::NativeSave),
            record(path("/s/b.srm"), PersistentStateType::NativeSave),
            record(path("/s/c.srm"), PersistentStateType::NativeSave),
            record(path("/s/d.srm"), PersistentStateType::NativeSave),
        ];
        let mut modified = Modified::new();
        modified.insert(PathBuf::from("/s/a.srm"), 100);
        modified.insert(PathBuf::from("/s/b.srm"), 300);
        modified.insert(PathBuf::from("/s/d.srm"), 100);
        newest_first(&mut records, &modified);
        let order: Vec<_> = records
            .iter()
            .map(|r| r.path.display().to_string())
            .collect();
        assert_eq!(order, ["/s/b.srm", "/s/a.srm", "/s/d.srm", "/s/c.srm"]);
    }

    #[test]
    fn ages_read_in_plain_words() {
        let now = 1_000_000_000;
        assert_eq!(plain_age(now, now), "Just now");
        assert_eq!(plain_age(now, now + 500), "Just now", "future is just now");
        assert_eq!(plain_age(now, now - 60), "1 minute ago");
        assert_eq!(plain_age(now, now - 3 * 3_600), "3 hours ago");
        assert_eq!(plain_age(now, now - 86_400), "1 day ago");
        assert_eq!(plain_age(now, now - 45 * 86_400), "1 month ago");
        assert_eq!(plain_age(now, now - 800 * 86_400), "2 years ago");
    }

    #[test]
    fn every_kind_has_a_heading_and_a_sentence() {
        let dir = std::path::Path::new("/saves/a.srm");
        for state_type in [
            PersistentStateType::NativeSave,
            PersistentStateType::SaveState,
            PersistentStateType::MemoryCard,
            PersistentStateType::NandOrVirtualDisk,
            PersistentStateType::ConfigBoundState,
            PersistentStateType::CloudManaged,
            PersistentStateType::Unknown,
        ] {
            let kind = SaveKind::of(&record(dir, state_type));
            assert!(!kind.heading().is_empty() && kind.description().ends_with('.'));
        }
        assert_eq!(
            SaveKind::of(&record(dir, PersistentStateType::SaveState)).heading(),
            "Save state"
        );
    }

    /// The worker reads each save's time; one that cannot be read has no date
    /// and the row shows none.
    #[test]
    fn times_come_from_the_files_and_a_missing_file_has_no_date() {
        let dir = tempfile::tempdir().unwrap();
        let present = dir.path().join("game.srm");
        std::fs::write(&present, b"save").unwrap();
        let missing = dir.path().join("gone.srm");
        let records = vec![
            record(&present, PersistentStateType::NativeSave),
            record(&missing, PersistentStateType::NativeSave),
        ];
        let modified = modified_times(&records);
        let now = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        assert_eq!(
            date_label(&modified, &records[0], now).as_deref(),
            Some("Just now")
        );
        assert_eq!(date_label(&modified, &records[1], now), None);
    }
}
