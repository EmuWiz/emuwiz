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
            // Through the check's gate: a drive that stopped answering
            // leaves this save without a time, never holds up the rest.
            let asked = record.path.clone();
            let modified = archivefs_core::bounded_paths::look(&record.path, move || {
                std::fs::symlink_metadata(asked)
                    .and_then(|found| found.modified())
                    .ok()
            })
            .answered()
            .flatten()?;
            let seconds = match modified.duration_since(UNIX_EPOCH) {
                Ok(after) => i64::try_from(after.as_secs()).ok()?,
                Err(before) => -i64::try_from(before.duration().as_secs()).ok()?,
            };
            Some((record.path.clone(), seconds))
        })
        .collect()
}

/// Which console's card a memory-card row is, for the rows whose emulator
/// keeps cards of several consoles (RetroArch). Read from the card's own
/// header, never from its size alone.
pub(super) type CardLooks = BTreeMap<PathBuf, super::card_picture::CardLook>;

/// What was known about a card file when its header was read: a changed
/// length, time or file (inode) means the header is read again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CardStamp {
    length: u64,
    modified_ns: i128,
    inode: u64,
}

fn card_stamp(path: &std::path::Path) -> Option<CardStamp> {
    let asked = path.to_path_buf();
    archivefs_core::bounded_paths::look(path, move || card_stamp_directly(&asked))
        .answered()
        .flatten()
}

fn card_stamp_directly(path: &std::path::Path) -> Option<CardStamp> {
    // Followed: a card kept behind a link is the file that is changed, and
    // the stamp must be that file's.
    let metadata = std::fs::metadata(path).ok()?;
    let modified_ns = match metadata.modified().ok()?.duration_since(UNIX_EPOCH) {
        Ok(after) => i128::try_from(after.as_nanos()).ok()?,
        Err(before) => -i128::try_from(before.duration().as_nanos()).ok()?,
    };
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&metadata);
    #[cfg(not(unix))]
    let inode = 0;
    Some(CardStamp {
        length: metadata.len(),
        modified_ns,
        inode,
    })
}

type CardLookCache = std::sync::Mutex<
    std::collections::HashMap<PathBuf, (CardStamp, Option<super::card_picture::CardLook>)>,
>;

/// Reads a card's header: `None` when the file could not be read (a drive
/// that is away), which is never remembered as "unknown".
fn read_card_header(
    path: &std::path::Path,
) -> Option<archivefs_core::memory_card_manager::CardFormat> {
    archivefs_core::memory_card_manager::discovery::sniff_format_checked(path).ok()
}

/// Names the console of each RetroArch memory card from the card's own
/// header (a few kilobytes, read-only, never its size alone). Worker thread
/// only. The answer is kept by path, length, time and file identity: a card
/// is read again only when one of those changed, so refreshing the Save
/// Centre does not open every card again. The memory lasts as long as the
/// program (no file on disk), so the first opening after a restart reads
/// each card once. A card whose kind the header does not tell has no entry
/// (its row shows the neutral card); a card that cannot be read is not
/// remembered at all.
pub(super) fn card_looks(
    records: &[PersistentStateRecord],
    stopped: &dyn Fn() -> bool,
) -> CardLooks {
    static KEPT: std::sync::OnceLock<CardLookCache> = std::sync::OnceLock::new();
    let read = |path: &std::path::Path| {
        let asked = path.to_path_buf();
        archivefs_core::bounded_paths::look(path, move || read_card_header(&asked))
            .answered()
            .flatten()
    };
    card_looks_with(records, KEPT.get_or_init(Default::default), &read, stopped)
}

fn card_looks_with(
    records: &[PersistentStateRecord],
    kept: &CardLookCache,
    read: &dyn Fn(&std::path::Path) -> Option<archivefs_core::memory_card_manager::CardFormat>,
    stopped: &dyn Fn() -> bool,
) -> CardLooks {
    use archivefs_core::memory_card_manager::CardFormat;
    use archivefs_core::persistent_state_inventory::{PersistentStateType, StateEmulator};
    let mut found = CardLooks::new();
    for record in records.iter().filter(|record| {
        record.emulator == StateEmulator::RetroArch
            && record.state_type == PersistentStateType::MemoryCard
    }) {
        if stopped() {
            // The caller discards a stopped check; no more cards are opened.
            break;
        }
        let Some(stamp) = card_stamp(&record.path) else {
            continue;
        };
        let known = kept
            .lock()
            .ok()
            .and_then(|kept| kept.get(&record.path).copied())
            .filter(|(then, _)| *then == stamp)
            .map(|(_, look)| look);
        let look = match known {
            Some(look) => look,
            None => {
                let Some(format) = read(&record.path) else {
                    continue;
                };
                let look = (format != CardFormat::NotACard)
                    .then(|| super::card_picture::CardLook::of(format));
                // Remembered only if the file is still the one that was read.
                if card_stamp(&record.path) == Some(stamp)
                    && let Ok(mut kept) = kept.lock()
                {
                    kept.insert(record.path.clone(), (stamp, look));
                }
                look
            }
        };
        if let Some(look) = look {
            found.insert(record.path.clone(), look);
        }
    }
    found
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
    /// One game's save found inside a memory card: listed so it can be
    /// found, never as a file of its own (owner 2026-12-26: a PCSX2 card's
    /// save read as a game save named after the card).
    SaveOnCard,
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
            PersistentStateType::NativeSave if record.container_path.is_some() => Self::SaveOnCard,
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
            Self::SaveOnCard => "Save on a memory card",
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
            Self::SaveOnCard => "One game's save, kept inside the memory card named here.",
            Self::SaveState => "A snapshot of the running game.",
            Self::MemoryCard => "Holds the saves of one or more games.",
            Self::SystemStorage => "The system's own storage, shared by several games.",
            Self::EmulatorSettings => "Emulator settings tied to one setup.",
            Self::ManagedElsewhere => "Kept by another service, not by EmuWiz.",
            Self::Unknown => "EmuWiz could not tell what this is.",
        }
    }
}

/// The name a card keeps for one of its saves (a PS2 save folder, a PS1
/// save's file name), from the inventory's own record of it.
pub(super) fn card_save_name(record: &PersistentStateRecord) -> Option<&str> {
    record.container_path.as_ref()?;
    record.warnings.iter().find_map(|line| {
        line.strip_prefix("validated PS2 card save directory: ")
            .or_else(|| line.strip_prefix("validated card entry: "))
            .map(str::trim)
            .filter(|name| !name.is_empty())
    })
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
    fn only_a_pcsx2_card_carries_the_snapshot_and_restore_block() {
        use super::super::card_restore::shows_restore_block;
        let path = std::path::Path::new("card.srm");
        let mut card = record(path, PersistentStateType::MemoryCard);
        // RetroArch (and every other emulator): no block repeated under each card.
        assert!(!shows_restore_block(&card));
        card.emulator = StateEmulator::Pcsx2;
        assert!(shows_restore_block(&card));
        card.container_path = Some(path.to_path_buf());
        assert!(
            !shows_restore_block(&card),
            "an entry inside a card is not the card"
        );
        let save = {
            let mut save = record(path, PersistentStateType::NativeSave);
            save.emulator = StateEmulator::Pcsx2;
            save
        };
        assert!(!shows_restore_block(&save));
    }

    #[test]
    fn a_retroarch_card_is_named_by_its_header_never_by_its_size() {
        use super::super::card_picture::CardLook;
        let dir = tempfile::tempdir().unwrap();
        let write = |name: &str, bytes: &[u8]| {
            let path = dir.path().join(name);
            std::fs::write(&path, bytes).unwrap();
            path
        };
        // Both are 128 KiB, the size of a PlayStation and of a Dreamcast card.
        let mut ps1 = vec![0u8; 131_072];
        ps1[..2].copy_from_slice(b"MC");
        let mut vmu = vec![0u8; 131_072];
        let offset = archivefs_core::memory_card_manager::vmu::VMU_ROOT_OFFSET;
        let mark = archivefs_core::memory_card_manager::vmu::VMU_ROOT_MARK;
        vmu[offset..offset + mark.len()].copy_from_slice(&mark);
        let ps1 = write("a.srm", &ps1);
        let vmu = write("b.srm", &vmu);
        let blank = write("c.srm", &vec![0u8; 131_072]);
        let other = record(
            &write("d.srm", b"not a card"),
            PersistentStateType::MemoryCard,
        );
        let save = record(&write("e.srm", b"MC"), PersistentStateType::NativeSave);
        let records = vec![
            record(&ps1, PersistentStateType::MemoryCard),
            record(&vmu, PersistentStateType::MemoryCard),
            record(&blank, PersistentStateType::MemoryCard),
            other,
            save,
        ];
        let kept = CardLookCache::default();
        let looks = card_looks_with(&records, &kept, &read_card_header, &|| false);
        assert_eq!(looks.get(&ps1), Some(&CardLook::Ps1));
        assert_eq!(looks.get(&vmu), Some(&CardLook::Vmu));
        // A card that cannot be told has no entry (its row shows the neutral
        // card), and a game save is not read at all.
        assert_eq!(looks.len(), 2, "{looks:?}");
        assert!(!looks.contains_key(&blank));
    }

    #[test]
    fn an_unchanged_card_is_not_opened_again_and_a_changed_one_is() {
        use super::super::card_picture::CardLook;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("card.srm");
        let mut ps1 = vec![0u8; 131_072];
        ps1[..2].copy_from_slice(b"MC");
        std::fs::write(&path, &ps1).unwrap();
        let records = vec![record(&path, PersistentStateType::MemoryCard)];
        let kept = CardLookCache::default();
        let reads = std::cell::Cell::new(0);
        let counting = |path: &std::path::Path| {
            reads.set(reads.get() + 1);
            read_card_header(path)
        };
        assert_eq!(
            card_looks_with(&records, &kept, &counting, &|| false).get(&path),
            Some(&CardLook::Ps1)
        );
        assert_eq!(
            card_looks_with(&records, &kept, &counting, &|| false).get(&path),
            Some(&CardLook::Ps1)
        );
        assert_eq!(
            reads.get(),
            1,
            "an unchanged card is not opened a second time"
        );
        // The same size with other contents and a new time: looked at again.
        let mut vmu = vec![0u8; 131_072];
        let offset = archivefs_core::memory_card_manager::vmu::VMU_ROOT_OFFSET;
        let mark = archivefs_core::memory_card_manager::vmu::VMU_ROOT_MARK;
        vmu[offset..offset + mark.len()].copy_from_slice(&mark);
        std::fs::write(&path, &vmu).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert_eq!(
            card_looks_with(&records, &kept, &counting, &|| false).get(&path),
            Some(&CardLook::Vmu)
        );
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn a_card_kept_behind_a_link_is_looked_at_again_when_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real.srm");
        let link = dir.path().join("linked.srm");
        std::fs::write(&target, vec![0u8; 131_072]).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        let records = vec![record(&link, PersistentStateType::MemoryCard)];
        let kept = CardLookCache::default();
        let reads = std::cell::Cell::new(0);
        let counting = |path: &std::path::Path| {
            reads.set(reads.get() + 1);
            read_card_header(path)
        };
        card_looks_with(&records, &kept, &counting, &|| false);
        card_looks_with(&records, &kept, &counting, &|| false);
        assert_eq!(reads.get(), 1);
        // The file behind the link changes; the link itself does not.
        std::fs::write(&target, vec![1u8; 131_072]).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
        std::fs::File::options()
            .write(true)
            .open(&target)
            .unwrap()
            .set_modified(later)
            .unwrap();
        card_looks_with(&records, &kept, &counting, &|| false);
        assert_eq!(reads.get(), 2, "the change behind the link was noticed");
    }

    #[test]
    fn a_card_that_changed_while_it_was_read_is_not_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("card.srm");
        std::fs::write(&path, vec![0u8; 131_072]).unwrap();
        let records = vec![record(&path, PersistentStateType::MemoryCard)];
        let kept = CardLookCache::default();
        let touching = |path: &std::path::Path| {
            let format = read_card_header(path);
            // Another program writes the card while it is being read.
            let later = std::time::SystemTime::now() + std::time::Duration::from_secs(120);
            std::fs::File::options()
                .write(true)
                .open(path)
                .unwrap()
                .set_modified(later)
                .unwrap();
            format
        };
        card_looks_with(&records, &kept, &touching, &|| false);
        assert!(kept.lock().unwrap().is_empty());
    }

    #[test]
    fn a_card_that_could_not_be_read_is_not_remembered_as_unknown() {
        use super::super::card_picture::CardLook;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("card.srm");
        let mut ps1 = vec![0u8; 131_072];
        ps1[..2].copy_from_slice(b"MC");
        std::fs::write(&path, &ps1).unwrap();
        let records = vec![record(&path, PersistentStateType::MemoryCard)];
        let kept = CardLookCache::default();
        // The drive is away while the card is looked at: no answer, none kept.
        let away = |_: &std::path::Path| None;
        assert!(card_looks_with(&records, &kept, &away, &|| false).is_empty());
        assert!(kept.lock().unwrap().is_empty());
        // Back again: the right answer.
        let looks = card_looks_with(&records, &kept, &read_card_header, &|| false);
        assert_eq!(looks.get(&path), Some(&CardLook::Ps1));
    }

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
