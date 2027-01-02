//! RetroArch playlists follow a game EmuWiz renamed or moved, and follow it
//! back when that is undone. The rewriting itself is
//! [`crate::retroarch_playlist_relink`] (JSON playlists only, a kept backup
//! beside each file, an atomic replace, nothing while RetroArch runs); this
//! module only decides which paths changed.
//!
//! Each change is recorded for History in a linked record keyed by the
//! History id ([`record_folder`]), with the backups, the entries changed,
//! the playlists not changed and why, for the rename and for its Undo.
//!
//! A playlist is never part of the game's change: a playlist that cannot be
//! updated is reported, and never stops, rolls back or blocks the game's own
//! rename, move or Undo.

use super::follow_waiting::{self, Waiting};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::dat::rename_apply::model::{EntryState, RenameTransaction};
use crate::retroarch_playlist_relink::{
    RelinkReport, playlist_dirs, relink_playlists_with, retroarch_is_running,
};

/// Old path to new path for every entry this transaction moved: applied,
/// gone from its old path and present at its new one. An entry that left
/// its file where it was (a linked library builds a link to it) moved
/// nothing, so a playlist naming the old path is still right.
pub fn applied_moves(transaction: &RenameTransaction) -> BTreeMap<PathBuf, PathBuf> {
    transaction
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::Applied)
        .filter(|entry| entry.source_path != entry.destination_path)
        .filter(|entry| is_back(&entry.source_path, &entry.destination_path))
        .map(|entry| (entry.source_path.clone(), entry.destination_path.clone()))
        .collect()
}

/// New path to old path for every entry an Undo put back: applied (or left
/// by an earlier failed Undo) before this Undo, rolled back by it (the rollback engine checked the file is the one
/// that was moved), back at its old path and gone from the new one. Only
/// playlist items at exactly those new paths are pointed back, so an item
/// added or changed elsewhere is never clobbered.
pub fn undone_moves(
    before: &RenameTransaction,
    after: &RenameTransaction,
) -> BTreeMap<PathBuf, PathBuf> {
    let applied: BTreeMap<(&Path, &Path), ()> = before
        .entries
        .iter()
        .filter(|entry| undo_can_move_back(entry.state))
        .map(|entry| {
            (
                (
                    entry.source_path.as_path(),
                    entry.destination_path.as_path(),
                ),
                (),
            )
        })
        .collect();
    after
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::RolledBack)
        .filter(|entry| entry.source_path != entry.destination_path)
        .filter(|entry| {
            applied.contains_key(&(
                entry.source_path.as_path(),
                entry.destination_path.as_path(),
            ))
        })
        .filter(|entry| is_back(&entry.destination_path, &entry.source_path))
        .map(|entry| (entry.destination_path.clone(), entry.source_path.clone()))
        .collect()
}

/// Lists, artwork and stored pictures after an Undo of a whole rename:
/// `before` and `after` are its steps as recorded before and after that Undo.
/// Done by [`finish_follows`], which takes the steps of games that traded
/// names from the records: once all is back each old name holds a file again,
/// so the files alone read as if nothing had moved. Only the steps this Undo
/// put something back of, or that still wait: one followed earlier is not
/// turned round again.
pub fn follow_undone_steps(
    home: Option<&Path>,
    journal_dir: &Path,
    before: &[RenameTransaction],
    after: &[RenameTransaction],
) -> Option<String> {
    let put_back = |was: &RenameTransaction| {
        (after.iter())
            .filter(|now| now.transaction_id == was.transaction_id)
            .any(|now| {
                let moved: BTreeSet<(&Path, &Path)> = (was.entries.iter())
                    .filter(|entry| undo_can_move_back(entry.state))
                    .map(|entry| {
                        (
                            entry.source_path.as_path(),
                            entry.destination_path.as_path(),
                        )
                    })
                    .collect();
                now.entries.iter().any(|entry| {
                    entry.state == EntryState::RolledBack
                        && moved.contains(&(
                            entry.source_path.as_path(),
                            entry.destination_path.as_path(),
                        ))
                })
            })
    };
    let ids: Vec<String> = before
        .iter()
        .filter(|was| follow_is_pending(journal_dir, &was.transaction_id) || put_back(was))
        .map(|was| was.transaction_id.clone())
        .collect();
    if ids.is_empty() {
        return None;
    }
    finish_follows(home, journal_dir, Some(&ids))
}

/// Whether an entry in this state before the Undo may still be at its new
/// path, so that this Undo can be the one that put it back: applied, or an
/// earlier Undo that was interrupted or failed (for example on an occupied
/// path) and is retried now. Already rolled back, skipped or never applied
/// entries were not moved by this Undo.
fn undo_can_move_back(state: EntryState) -> bool {
    matches!(
        state,
        EntryState::Applied
            | EntryState::Applying
            | EntryState::RollingBack
            | EntryState::RollbackFailed
    )
}

/// The thing at `new` is gone and something is at `old` again.
pub fn is_back(new: &Path, old: &Path) -> bool {
    std::fs::symlink_metadata(new).is_err() && std::fs::symlink_metadata(old).is_ok()
}

/// Which list a recorded change was made to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum Target {
    /// RetroArch playlists (records written before ES-DE support say nothing,
    /// which reads as this).
    #[default]
    RetroArch,
    /// ES-DE gamelists.
    EsDe,
    /// ES-DE's downloaded artwork (covers, screenshots, videos, ...):
    /// `rewritten` holds each file renamed (from, to).
    EsDeMedia,
    /// RomM: nothing is written; `romm` holds what RomM is predicted to do
    /// with each moved game's entry, for History to confirm after the next
    /// import of RomM's records.
    Romm,
    /// Artwork and manuals kept beside the games: `rewritten` holds each file
    /// renamed (from, to).
    RomMedia,
    /// A `gamelist.xml` beside the games: `rewritten` holds (file, backup).
    RomGamelist,
}

/// Which way a playlist change went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FollowKind {
    /// Playlists followed a rename or move.
    Follow,
    /// Playlists followed an Undo back.
    Undo,
}

/// One playlist change, as recorded for History.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistEvent {
    /// RetroArch playlists or ES-DE gamelists.
    #[serde(default)]
    pub target: Target,
    pub kind: FollowKind,
    pub at_unix: u64,
    /// The paths followed (from, to).
    pub moves: Vec<(PathBuf, PathBuf)>,
    /// Nothing was written: RetroArch (or, for gamelists, ES-DE) was open.
    pub retroarch_running: bool,
    /// Playlist entries re-pointed.
    pub items: usize,
    /// Each playlist rewritten, with the backup kept beside it.
    pub rewritten: Vec<(PathBuf, PathBuf)>,
    /// Each playlist not rewritten, with why.
    pub skipped: Vec<(PathBuf, String)>,
    /// Recorded before the change was made: `rewritten` lists what was about
    /// to be done. A planned event with no completed one after it means the
    /// change may have stopped part-way (each file is at one of its names).
    #[serde(default)]
    pub planned: bool,
    /// See [`RelinkReport::identities`].
    #[serde(default)]
    pub identities: Vec<(u64, u64, u64)>,
    /// See [`RelinkReport::moved_entries`].
    #[serde(default)]
    pub moved_entries: Vec<(PathBuf, String)>,
    /// RomM only: each moved game's predicted outcome.
    #[serde(default)]
    pub romm: Vec<crate::identity_source::romm::continuity::Prediction>,
    /// ES-DE artwork named by a gamelist tag: each gamelist change, recorded
    /// before the first change so a stop part-way can be settled from what
    /// is really there (see `playlist_follow_tags`).
    #[serde(default)]
    pub tag_steps: Vec<crate::es_de_media_tags::TagStep>,
}

/// Every playlist change made for one History entry (a rename or
/// organisation transaction, or a folder move), oldest first. A record of its
/// own beside the journals, linked by the History id: a sealed journal is
/// never changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlaylistRecord {
    pub version: u32,
    pub history_id: String,
    pub events: Vec<PlaylistEvent>,
}

const RECORD_VERSION: u32 = 1;

/// Where the records for `journal_dir`'s History entries live: a folder
/// beside it (never inside it, so journal readers never see them).
pub fn record_folder(journal_dir: &Path) -> PathBuf {
    let name = journal_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "journal".into());
    journal_dir.with_file_name(format!("{name}-retroarch-playlists"))
}

fn record_path(folder: &Path, history_id: &str) -> Option<PathBuf> {
    let safe = !history_id.is_empty()
        && history_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    safe.then(|| folder.join(format!("{history_id}.json")))
}

/// The playlist record for `history_id`, if any playlist change was made.
pub fn load_record(folder: &Path, history_id: &str) -> Result<Option<PlaylistRecord>, String> {
    let Some(path) = record_path(folder, history_id) else {
        return Ok(None);
    };
    match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| format!("the playlist record could not be read: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(format!("the playlist record could not be read: {error}")),
    }
}

pub(super) fn append_event(
    folder: &Path,
    history_id: &str,
    event: &PlaylistEvent,
) -> Result<(), String> {
    let path =
        record_path(folder, history_id).ok_or("the History id is not usable as a record name")?;
    let mut record = load_record(folder, history_id)?.unwrap_or(PlaylistRecord {
        version: RECORD_VERSION,
        history_id: history_id.to_string(),
        events: Vec::new(),
    });
    // An app that is still open says nothing new: the first time is enough.
    if event.retroarch_running
        && record
            .events
            .iter()
            .rev()
            .find(|earlier| earlier.target == event.target)
            .is_some_and(|last| {
                last.retroarch_running && last.kind == event.kind && last.moves == event.moves
            })
    {
        return Ok(());
    }
    record.events.push(event.clone());
    std::fs::create_dir_all(folder).map_err(|error| error.to_string())?;
    let text = serde_json::to_string_pretty(&record).map_err(|error| error.to_string())?;
    crate::atomic_write_text(&path, &text).map_err(|error| error.to_string())
}

/// Records one playlist change under every History id it belongs to. `None`
/// when recorded; otherwise why not, for the outcome message (a playlist
/// record never blocks the game's change).
pub fn record_event(
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
    report: &RelinkReport,
) -> Option<String> {
    record_event_for(
        Target::RetroArch,
        journal_dir,
        history_ids,
        kind,
        moves,
        report,
    )
}

/// [`record_event`] for either target.
pub fn record_event_for(
    target: Target,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
    report: &RelinkReport,
) -> Option<String> {
    if moves.is_empty() {
        return None;
    }
    let event = PlaylistEvent {
        target,
        kind,
        at_unix: crate::dat::sources::now_unix(),
        moves: moves
            .iter()
            .map(|(from, to)| (from.clone(), to.clone()))
            .collect(),
        retroarch_running: report.retroarch_running,
        items: report.items,
        rewritten: report.rewritten.clone(),
        skipped: report.skipped.clone(),
        planned: false,
        identities: report.identities.clone(),
        moved_entries: report.moved_entries.clone(),
        romm: Vec::new(),
        tag_steps: Vec::new(),
    };
    let folder = record_folder(journal_dir);
    let failed: Vec<String> = history_ids
        .iter()
        .filter_map(|id| append_event(&folder, id, &event).err())
        .collect();
    (!failed.is_empty()).then(|| {
        format!(
            "The {} change could not be recorded in History ({}); the backups beside each file remain.",
            match target {
                Target::RetroArch => "RetroArch playlist",
                Target::EsDe => "ES-DE gamelist",
                Target::EsDeMedia => "ES-DE artwork",
                Target::Romm => "RomM prediction",
                Target::RomMedia => "artwork",
                Target::RomGamelist => "gamelist.xml",
            },
            failed.join("; ")
        )
    })
}

/// Records, under each History id, what RomM is predicted to do with each
/// moved game's entry (read from `cache`, EmuWiz's last import of RomM's
/// records), and returns the preview-style lines. Nothing is sent to RomM.
pub fn record_romm_predictions(
    cache: &crate::identity_source::cache::IdentityCache,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    use crate::identity_source::romm::continuity;
    let predictions = continuity::predict(cache, moves);
    if predictions.is_empty() {
        return None;
    }
    let event = PlaylistEvent {
        target: Target::Romm,
        kind,
        at_unix: crate::dat::sources::now_unix(),
        moves: moves
            .iter()
            .map(|(from, to)| (from.clone(), to.clone()))
            .collect(),
        retroarch_running: false,
        items: 0,
        rewritten: Vec::new(),
        skipped: Vec::new(),
        planned: false,
        identities: Vec::new(),
        moved_entries: Vec::new(),
        romm: predictions.clone(),
        tag_steps: Vec::new(),
    };
    let folder = record_folder(journal_dir);
    let failed: Vec<String> = history_ids
        .iter()
        .filter_map(|id| append_event(&folder, id, &event).err())
        .collect();
    let kept = predictions
        .iter()
        .filter(|p| p.outcome == continuity::Outcome::Continues)
        .count();
    let mut line = format!(
        "RomM (predicted, nothing sent to RomM, from its list as EmuWiz read it on {}): {kept} of {} entr{} kept at RomM's next scan; History confirms it after the next import of RomM's records.",
        continuity::read_on(cache.imported_at_unix_seconds),
        predictions.len(),
        if predictions.len() == 1 { "y" } else { "ies" }
    );
    for prediction in predictions
        .iter()
        .filter(|p| p.outcome != continuity::Outcome::Continues)
    {
        line.push(' ');
        line.push_str(&continuity::prediction_line(prediction));
        line.push('.');
    }
    if !failed.is_empty() {
        line.push_str(&format!(
            " The prediction could not be recorded in History ({}).",
            failed.join("; ")
        ));
    }
    Some(line)
}

/// When EmuWiz last read RomM's list; `None` when it never did.
pub fn romm_list_read_at() -> Option<i64> {
    use crate::identity_source::cache::IdentityCacheLocation;
    use crate::identity_source::model::IdentityProvider;
    let root = crate::identity_source::settings::default_identity_root().ok()?;
    IdentityCacheLocation::new(&root, IdentityProvider::Romm).imported_at()
}

/// EmuWiz's last import of RomM's records, when there is a usable one.
pub fn romm_cache() -> Option<crate::identity_source::cache::IdentityCache> {
    use crate::identity_source::cache::{IdentityCacheLocation, load_cache};
    use crate::identity_source::model::IdentityProvider;
    let root = crate::identity_source::settings::default_identity_root().ok()?;
    load_cache(
        &IdentityCacheLocation::new(&root, IdentityProvider::Romm),
        None,
    )
    .ok()
}

/// Records, under each History id, the artwork renames about to be made,
/// before any is made. `None` when recorded; otherwise why not (then nothing
/// is renamed).
pub fn record_planned(
    target: Target,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
    planned: &[(PathBuf, PathBuf)],
    identities: &[(u64, u64, u64)],
) -> Option<String> {
    record_planned_steps(
        target,
        journal_dir,
        history_ids,
        kind,
        moves,
        planned,
        identities,
        &[],
    )
}

/// [`record_planned`] also recording each gamelist tag change that goes with
/// the renames.
#[allow(clippy::too_many_arguments)]
pub fn record_planned_steps(
    target: Target,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
    planned: &[(PathBuf, PathBuf)],
    identities: &[(u64, u64, u64)],
    steps: &[crate::es_de_media_tags::TagStep],
) -> Option<String> {
    let event = PlaylistEvent {
        target,
        kind,
        at_unix: crate::dat::sources::now_unix(),
        moves: moves
            .iter()
            .map(|(from, to)| (from.clone(), to.clone()))
            .collect(),
        retroarch_running: false,
        items: 0,
        rewritten: planned.to_vec(),
        skipped: Vec::new(),
        planned: true,
        identities: identities.to_vec(),
        moved_entries: Vec::new(),
        romm: Vec::new(),
        tag_steps: steps.to_vec(),
    };
    let folder = record_folder(journal_dir);
    let failed: Vec<String> = history_ids
        .iter()
        .filter_map(|id| append_event(&folder, id, &event).err())
        .collect();
    (!failed.is_empty()).then(|| failed.join("; "))
}

/// Follows `moves` in the playlists in `dirs`, records the outcome under each
/// History id, and returns the line for the outcome message.
pub fn follow_and_record(
    dirs: &[PathBuf],
    retroarch_running: bool,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    if moves.is_empty() {
        return None;
    }
    let report = relink_playlists_with(dirs, moves, retroarch_running);
    let lines: Vec<String> = summary_line(&report)
        .into_iter()
        .chain(record_event(journal_dir, history_ids, kind, moves, &report))
        .collect();
    (!lines.is_empty()).then(|| lines.join(" "))
}

/// Follows `moves` in the ES-DE gamelists under `es_de_root` (paths relative
/// to `rom_roots`), records the outcome under each History id, and returns
/// the line for the outcome message.
pub fn follow_gamelists_and_record(
    es_de_root: &Path,
    rom_roots: &[PathBuf],
    es_de_running: bool,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    follow_gamelists_stage(
        es_de_root,
        rom_roots,
        es_de_running,
        journal_dir,
        history_ids,
        history_ids,
        kind,
        moves,
    )
}

/// [`follow_gamelists_and_record`] reading what was recorded under
/// `history_ids` and recording the outcome under `record_ids`.
#[allow(clippy::too_many_arguments)]
fn follow_gamelists_stage(
    es_de_root: &Path,
    rom_roots: &[PathBuf],
    es_de_running: bool,
    journal_dir: &Path,
    history_ids: &[&str],
    record_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    use crate::es_de_gamelist_relink as es_de;
    if moves.is_empty() || !es_de_root.join("gamelists").is_dir() {
        return None;
    }
    // An Undo moves an entry back to its old system only if it is still
    // exactly as it was written there.
    let expected = (kind == FollowKind::Undo).then(|| recorded_entries(journal_dir, history_ids));
    let report = es_de::relink_gamelists_checked(
        es_de_root,
        rom_roots,
        moves,
        es_de_running,
        expected.as_ref(),
    );
    let lines: Vec<String> = es_de::summary_line(&report)
        .into_iter()
        .chain(record_event_for(
            Target::EsDe,
            journal_dir,
            record_ids,
            kind,
            moves,
            &report,
        ))
        .collect();
    (!lines.is_empty()).then(|| lines.join(" "))
}

/// Renames ES-DE's artwork under `media_root` to follow `moves` (games in
/// `rom_roots`), recording the planned renames under each History id before
/// any is made and the outcome after. Returns the line for the outcome
/// message. Nothing is renamed while ES-DE may be open, or when the plan
/// could not be recorded first.
#[allow(clippy::too_many_arguments)]
pub fn follow_media_and_record(
    media_root: &Path,
    gamelists: &Path,
    rom_roots: &[PathBuf],
    es_de_running: bool,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    use crate::es_de_media_follow as media;
    if moves.is_empty() || !media_root.is_dir() {
        return None;
    }
    // An Undo moves back only the renames recorded for these History
    // entries, each only if it is still the same file; it never plans
    // from names.
    let plan = match kind {
        FollowKind::Follow => media::plan(media_root, gamelists, rom_roots, moves),
        FollowKind::Undo => media::undo_plan(&of_games(
            recorded_artwork(Target::EsDeMedia, journal_dir, history_ids),
            moves,
        )),
    };
    if plan.renames.is_empty() && plan.refused.is_empty() {
        return None;
    }
    let mut tag_notes: Vec<String> = Vec::new();
    let report = if es_de_running {
        RelinkReport {
            retroarch_running: true,
            ..RelinkReport::default()
        }
    } else if plan.renames.is_empty() {
        media::apply(&plan)
    } else {
        // Worked out first, written to History, and only then made: the
        // gamelist tags, then the pictures.
        let prep = media::prepare_following_tags(&plan, media_root, gamelists, rom_roots);
        if prep.plan.renames.is_empty() {
            media::apply(&prep.plan)
        } else if let Some(why) = record_planned_steps(
            Target::EsDeMedia,
            journal_dir,
            history_ids,
            kind,
            moves,
            &prep.plan.renames,
            &prep.plan.identities,
            &prep.steps,
        ) {
            return Some(format!(
                "ES-DE artwork was not renamed, because the change could not be recorded in History first ({why}); it keeps the previous name."
            ));
        } else {
            let (report, notes) =
                media::execute_following_tags(prep, media_root, crate::dat::sources::now_unix());
            tag_notes = notes;
            report
        }
    };
    let lines: Vec<String> = media::summary_line(&report)
        .into_iter()
        .chain(tag_notes)
        .chain(record_event_for(
            Target::EsDeMedia,
            journal_dir,
            history_ids,
            kind,
            moves,
            &report,
        ))
        .collect();
    (!lines.is_empty()).then(|| lines.join(" "))
}

/// Every artwork rename recorded for `history_ids` (planned or made, with
/// the file's identity), newest first, once each.
pub(super) fn recorded_artwork(
    target: Target,
    journal_dir: &Path,
    history_ids: &[&str],
) -> Vec<(PathBuf, PathBuf, (u64, u64, u64))> {
    let folder = record_folder(journal_dir);
    let mut seen = std::collections::BTreeSet::new();
    let mut out = Vec::new();
    for id in history_ids {
        let Ok(Some(record)) = load_record(&folder, id) else {
            continue;
        };
        for event in record.events.iter().rev() {
            if event.target != target || event.kind != FollowKind::Follow {
                continue;
            }
            for (at, (from, to)) in event.rewritten.iter().enumerate() {
                let Some(identity) = event.identities.get(at).copied() else {
                    continue;
                };
                if seen.insert((from.clone(), to.clone())) {
                    out.push((from.clone(), to.clone(), identity));
                }
            }
        }
    }
    out
}

/// Renames the artwork and manuals kept beside the games, then re-points the
/// `gamelist.xml` there, recording both under each History id (the planned
/// renames before any is made). Nothing is changed while ES-DE may be open.
/// Returns the line for the outcome message.
pub fn follow_folder_and_record(
    es_de_running: bool,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    follow_folder_stage(
        FollowStage::All,
        es_de_running,
        journal_dir,
        history_ids,
        history_ids,
        kind,
        moves,
        moves,
    )
}

/// [`follow_folder_and_record`] for one [`FollowStage`].
/// `list_moves` is what the lists beside the games follow.
#[allow(clippy::too_many_arguments)]
fn follow_folder_stage(
    stage: FollowStage,
    es_de_running: bool,
    journal_dir: &Path,
    history_ids: &[&str],
    record_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
    list_moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    use crate::es_de_media_follow as media;
    let plan = match kind {
        // The lists are re-pointed by their own stage, after the artwork.
        _ if stage == FollowStage::Lists => media::MediaPlan::default(),
        FollowKind::Follow => crate::rom_folder_media::plan(moves),
        // Beside the games, the file must also be in that game's folder.
        FollowKind::Undo => {
            let folders = base_folders(moves);
            media::undo_plan(
                &of_games(
                    recorded_artwork(Target::RomMedia, journal_dir, history_ids),
                    moves,
                )
                .into_iter()
                .filter(|(_, to, _)| folders.iter().any(|folder| to.starts_with(folder)))
                .collect::<Vec<_>>(),
            )
        }
    };
    let lists = lists_beside(list_moves);
    let has_media = !plan.renames.is_empty() || !plan.refused.is_empty();
    if !has_media && lists.is_empty() {
        return None;
    }
    if es_de_running && stage == FollowStage::Lists {
        // The artwork stage said so, and recorded it.
        return None;
    }
    if es_de_running {
        let report = RelinkReport {
            retroarch_running: true,
            ..RelinkReport::default()
        };
        record_event_for(
            Target::RomMedia,
            journal_dir,
            history_ids,
            kind,
            moves,
            &report,
        );
        return Some(
            "ES-DE may be open, so the artwork, manuals and gamelist beside the games were not changed. It will be finished the next time EmuWiz starts with ES-DE closed."
                .into(),
        );
    }
    let mut lines = Vec::new();
    let mut pointed = list_moves.clone();
    pointed.extend(crate::rom_folder_media::folder_moves(list_moves));
    // Media an interrupted earlier run renamed, so its lists still catch up.
    pointed.extend(renamed_before(journal_dir, history_ids, kind, list_moves));
    if has_media {
        if !plan.renames.is_empty()
            && let Some(why) = record_planned(
                Target::RomMedia,
                journal_dir,
                history_ids,
                kind,
                moves,
                &plan.renames,
                &plan.identities,
            )
        {
            return Some(format!(
                "The artwork and manuals beside the games were not renamed, because the change could not be recorded in History first ({why})."
            ));
        }
        let report = media::apply(&plan);
        pointed.extend(report.rewritten.iter().cloned());
        if report.items > 0 {
            lines.push(format!(
                "{} artwork or manual file{} beside the games renamed.",
                report.items,
                if report.items == 1 { "" } else { "s" }
            ));
        }
        if !report.skipped.is_empty() {
            lines.push(format!(
                "{} left with the previous name: {}.",
                report.skipped.len(),
                skipped_words(&report.skipped)
            ));
        }
        lines.extend(record_event_for(
            Target::RomMedia,
            journal_dir,
            history_ids,
            kind,
            moves,
            &report,
        ));
    }
    if stage == FollowStage::Artwork {
        return (!lines.is_empty()).then(|| lines.join(" "));
    }
    let report = relink_folder_gamelists(&lists, &pointed);
    if report.items > 0 {
        lines.push(format!(
            "{} gamelist.xml or metadata.pegasus.txt entr{} beside the games re-pointed.",
            report.items,
            if report.items == 1 { "y" } else { "ies" }
        ));
    }
    if !report.skipped.is_empty() {
        lines.push(format!("Not changed {}.", skipped_words(&report.skipped)));
    }
    if !report.rewritten.is_empty() || !report.skipped.is_empty() {
        lines.extend(record_event_for(
            Target::RomGamelist,
            journal_dir,
            record_ids,
            kind,
            list_moves,
            &report,
        ));
    }
    (!lines.is_empty()).then(|| lines.join(" "))
}

fn relink_folder_gamelists(
    lists: &[PathBuf],
    renames: &BTreeMap<PathBuf, PathBuf>,
) -> RelinkReport {
    use crate::es_de_gamelist_relink as es_de;
    let mut report = RelinkReport::default();
    let stamp = crate::dat::sources::now_unix();
    for file in lists {
        // Real collections have game lists of tens of megabytes.
        let outcome = es_de::seal_within(file, 128 * 1024 * 1024).and_then(|first| {
            let text = std::str::from_utf8(&first.bytes).map_err(|_| "not UTF-8 text")?;
            let folder = file.parent().unwrap_or(Path::new(""));
            match list_text(file, text, folder, renames)? {
                Some((new_text, count)) => es_de::replace_checked(file, &first, &new_text, stamp)
                    .map(|backup| Some((backup, count))),
                None => Ok(None),
            }
        });
        match outcome {
            Ok(Some((backup, count))) => {
                report.items += count;
                report.rewritten.push((file.clone(), backup));
            }
            Ok(None) => {}
            Err(why) => report.skipped.push((file.clone(), why)),
        }
    }
    report
}

/// The folders whose media and lists may name a game of `moves`.
fn base_folders(moves: &BTreeMap<PathBuf, PathBuf>) -> std::collections::BTreeSet<PathBuf> {
    // One look per pair of folders: a bulk rename has thousands of games.
    let mut seen = std::collections::BTreeSet::new();
    moves
        .iter()
        .filter(|(old, new)| seen.insert((old.parent(), new.parent())))
        .flat_map(|(old, new)| crate::rom_folder_media::bases(old, new))
        .collect()
}

/// The artwork and manual renames a rename of `moves` needs beside the games,
/// telling its progress and honouring a cancel.
pub(super) fn media_beside_watching(
    moves: &BTreeMap<PathBuf, PathBuf>,
    progress: &mut dyn FnMut(usize, usize),
    cancel: &std::sync::atomic::AtomicBool,
) -> Vec<(PathBuf, PathBuf)> {
    crate::rom_folder_media::plan_watching(moves, progress, cancel, false).renames
}

/// The game lists in those folders.
pub(super) fn lists_beside(moves: &BTreeMap<PathBuf, PathBuf>) -> Vec<PathBuf> {
    base_folders(moves)
        .iter()
        .flat_map(|folder| crate::rom_folder_media::LISTS.map(|list| folder.join(list)))
        .filter(|list| std::fs::symlink_metadata(list).is_ok())
        .collect()
}

fn list_text(
    file: &Path,
    text: &str,
    folder: &Path,
    renames: &BTreeMap<PathBuf, PathBuf>,
) -> Result<Option<(String, usize)>, String> {
    if file.extension().is_some_and(|x| x == "xml") {
        crate::rom_folder_media::gamelist_text(text, folder, renames)
    } else {
        crate::rom_folder_media::pegasus_text(text, folder, renames)
    }
}

/// The artwork renames of `moves` (in the direction of `kind`) that are
/// recorded and already made.
fn renamed_before(
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> BTreeMap<PathBuf, PathBuf> {
    let recorded = recorded_artwork(Target::RomMedia, journal_dir, history_ids);
    let recorded: Vec<(PathBuf, PathBuf)> = match kind {
        FollowKind::Follow => {
            let pairs = stem_pairs(moves.iter());
            recorded
                .into_iter()
                .filter(|(from, to, _)| pairs.contains(&(stem_of(from), stem_of(to))))
                .map(|(from, to, _)| (from, to))
                .collect()
        }
        FollowKind::Undo => of_games(recorded, moves)
            .into_iter()
            .map(|(from, to, _)| (to, from))
            .collect(),
    };
    recorded
        .into_iter()
        .filter(|(gone, now)| is_back(gone, now))
        .collect()
}

/// After an Undo put a whole rename back: a list that is byte for byte what
/// it was before the rename needs none of the copies EmuWiz made of it, so
/// they are removed. A list that differs in any way keeps them all.
fn retire_list_backups(journal_dir: &Path, history_ids: &[&str]) {
    let ids: Vec<String> = history_ids.iter().map(|id| id.to_string()).collect();
    let transactions = bulk_transactions(journal_dir, &ids);
    if transactions.is_empty() || transactions.iter().any(|t| !applied_moves(t).is_empty()) {
        return;
    }
    let folder = record_folder(journal_dir);
    // list -> (backup, made by the rename rather than by the Undo), the
    // steps in the order they were applied.
    let mut lists: BTreeMap<PathBuf, Vec<(PathBuf, bool)>> = BTreeMap::new();
    let mut ordered: Vec<&RenameTransaction> = transactions.iter().collect();
    ordered.sort_by_key(|t| {
        (
            super::game_rename::rename_group_of(t).map_or(0, |group| group.step),
            t.created_at_unix,
            natural_key(&t.transaction_id),
        )
    });
    for transaction in ordered {
        let Ok(Some(record)) = load_record(&folder, &transaction.transaction_id) else {
            continue;
        };
        for event in record.events {
            if matches!(event.target, Target::RomGamelist | Target::EsDe) {
                for (list, backup) in event.rewritten {
                    lists
                        .entry(list)
                        .or_default()
                        .push((backup, event.kind == FollowKind::Follow));
                }
            }
        }
    }
    for (list, backups) in lists {
        let Ok(now) = std::fs::read(&list) else {
            continue;
        };
        let prefix = match list.file_name() {
            Some(name) => format!("{}.emuwiz-before-", name.to_string_lossy()),
            None => continue,
        };
        let ours = |backup: &Path| {
            backup.parent() == list.parent()
                && backup
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().starts_with(&prefix))
                && std::fs::symlink_metadata(backup).is_ok_and(|meta| meta.is_file())
        };
        // Only the first copy taken by the rename is the list as it was
        // before it; a later one holds some steps already renamed.
        let restored = backups
            .iter()
            .find(|(_, of_rename)| *of_rename)
            .is_some_and(|(backup, _)| {
                ours(backup) && std::fs::read(backup).is_ok_and(|was| was == now)
            });
        if restored {
            for (backup, _) in &backups {
                if ours(backup) {
                    // Best effort: a copy left behind harms nothing.
                    let _ = std::fs::remove_file(backup);
                }
            }
        }
    }
}

/// Only the recorded renames belonging to a game in `moves` (new -> old, the
/// games an Undo actually put back), so a partly failed Undo leaves the files
/// of the games still renamed, and their record for a retry.
fn of_games(
    recorded: Vec<(PathBuf, PathBuf, (u64, u64, u64))>,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Vec<(PathBuf, PathBuf, (u64, u64, u64))> {
    // Each recorded file against every move would be quadratic in a bulk
    // rename of thousands of games: look the stems up in a set instead.
    let pairs = stem_pairs(moves.iter().map(|(new, old)| (old, new)));
    recorded
        .into_iter()
        .filter(|(from, to, _)| pairs.contains(&(stem_of(from), stem_of(to))))
        .collect()
}

fn stem_of(path: &Path) -> Option<std::ffi::OsString> {
    let stem = path.file_stem().map(std::ffi::OsString::from)?;
    // A kept alternative belongs to the game its name is built on.
    Some(crate::rom_folder_media::without_alternative(&stem).0)
}

/// The (old stem, new stem) of each move, for a quick look-up.
fn stem_pairs<'a>(
    moves: impl Iterator<Item = (&'a PathBuf, &'a PathBuf)>,
) -> std::collections::HashSet<(Option<std::ffi::OsString>, Option<std::ffi::OsString>)> {
    moves
        .map(|(old, new)| (stem_of(old), stem_of(new)))
        .collect()
}

/// The journalled transactions of `ids`, plus every other step of the same
/// bulk rename, which one group Undo also puts back.
pub fn bulk_transactions(journal_dir: &Path, ids: &[String]) -> Vec<RenameTransaction> {
    use super::game_rename::rename_group_of;
    let (all, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    let groups: std::collections::BTreeSet<String> = all
        .iter()
        .filter(|transaction| ids.contains(&transaction.transaction_id))
        .filter_map(|transaction| rename_group_of(transaction).map(|group| group.id))
        .collect();
    all.into_iter()
        .filter(|transaction| {
            ids.contains(&transaction.transaction_id)
                || rename_group_of(transaction).is_some_and(|group| groups.contains(&group.id))
        })
        .collect()
}

/// Notes that the playlists, gamelists and artwork of `history_id` still have
/// to follow its rename or Undo. Written before anything moves; cleared only
/// once they have, so whatever stops that (the app closing, ES-DE being open,
/// a failed write) is picked up by [`finish_follows`].
pub fn mark_follow_pending(journal_dir: &Path, history_id: &str) {
    // Best effort: without it only the retry is lost.
    let _ = marked_follow_pending(journal_dir, history_id);
}

/// [`mark_follow_pending`] right before a rename or Undo moves its first
/// file, so that one cut short there is caught up at the next start. Call
/// [`Self::nothing_moved`] when it then changed nothing.
#[must_use]
pub struct NotedBefore {
    journal_dir: PathBuf,
    history_id: String,
    owed_already: bool,
}

impl NotedBefore {
    pub fn note(journal_dir: &Path, history_id: &str) -> Self {
        let owed_already = follow_is_pending(journal_dir, history_id);
        mark_follow_pending(journal_dir, history_id);
        Self {
            journal_dir: journal_dir.to_path_buf(),
            history_id: history_id.to_string(),
            owed_already,
        }
    }

    /// Takes the note back, unless it was there for an earlier step.
    pub fn nothing_moved(self) {
        if !self.owed_already {
            clear_follow_pending(&self.journal_dir, &self.history_id);
        }
    }
}

/// [`mark_follow_pending`], saying whether the mark is there now.
fn marked_follow_pending(journal_dir: &Path, history_id: &str) -> bool {
    let folder = record_folder(journal_dir);
    record_path(&folder, history_id).is_some_and(|path| {
        std::fs::create_dir_all(&folder).is_ok_and(|()| {
            static MARKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_nanos());
            // Never the same twice: see [`MARKS_READ`].
            let text = format!(
                "marked {now} {} {}",
                std::process::id(),
                MARKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            write_mark(history_id, &path.with_extension("pending"), text.as_bytes())
        })
    })
}

thread_local! {
    /// While [`finish_follows`] runs on this thread: each mark as it was
    /// before the journals were read. A mark that differs now was written by
    /// a rename or an Undo that began meanwhile, so what was read is out of
    /// date for it: that mark is neither removed nor given a reason.
    static MARKS_READ: std::cell::RefCell<Option<BTreeMap<String, Option<Vec<u8>>>>> =
        const { std::cell::RefCell::new(None) };
}

/// Ends [`MARKS_READ`] however its follow ends.
struct MarksRead;

impl MarksRead {
    fn begin(journal_dir: &Path, ids: &[String]) -> Self {
        let folder = record_folder(journal_dir);
        let read = ids
            .iter()
            .filter_map(|id| {
                let mark = record_path(&folder, id)?.with_extension("pending");
                Some((id.clone(), std::fs::read(mark).ok()))
            })
            .collect();
        MARKS_READ.with(|marks| *marks.borrow_mut() = Some(read));
        Self
    }
}

impl Drop for MarksRead {
    fn drop(&mut self) {
        MARKS_READ.with(|marks| *marks.borrow_mut() = None);
    }
}

/// Runs `work` as [`finish_follows`] does its own, after reading the marks.
#[cfg(test)]
pub(super) fn while_following(journal_dir: &Path, ids: &[&str], work: impl FnOnce()) {
    let ids: Vec<String> = ids.iter().map(ToString::to_string).collect();
    let _marks = MarksRead::begin(journal_dir, &ids);
    work();
}

fn marked_again(history_id: &str, mark: &Path) -> bool {
    MARKS_READ.with(|marks| {
        marks
            .borrow()
            .as_ref()
            .and_then(|marks| marks.get(history_id))
            .is_some_and(|read| *read != std::fs::read(mark).ok())
    })
}

/// Writes a mark, unless a rename or an Undo wrote it since it was read.
pub(super) fn write_mark(history_id: &str, mark: &Path, text: &[u8]) -> bool {
    if marked_again(history_id, mark) {
        return true;
    }
    let written = std::fs::write(mark, text).is_ok();
    MARKS_READ.with(|marks| {
        if let Some(read) = marks
            .borrow_mut()
            .as_mut()
            .and_then(|marks| marks.get_mut(history_id))
        {
            *read = std::fs::read(mark).ok();
        }
    });
    written
}

/// Whether `history_id` still owes its lists and artwork.
pub(super) fn follow_is_pending(journal_dir: &Path, history_id: &str) -> bool {
    record_path(&record_folder(journal_dir), history_id)
        .is_some_and(|path| path.with_extension("pending").exists())
}

pub(super) fn clear_follow_pending(journal_dir: &Path, history_id: &str) {
    if let Some(path) = record_path(&record_folder(journal_dir), history_id) {
        let mark = path.with_extension("pending");
        if !marked_again(history_id, &mark) {
            let _ = std::fs::remove_file(mark);
        }
    }
}

/// How many renames still owe their artwork, game lists or playlists.
pub fn pending_follow_count(journal_dir: &Path) -> usize {
    pending_follows(journal_dir).len()
}

/// The ids of the renames whose artwork or lists still wait.
pub fn pending_follow_ids(journal_dir: &Path) -> Vec<String> {
    pending_follows(journal_dir)
}

pub(super) fn pending_follows(journal_dir: &Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(record_folder(journal_dir)) else {
        return Vec::new();
    };
    let mut ids: Vec<String> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|x| x == "pending"))
        .filter_map(|entry| Some(entry.path().file_stem()?.to_str()?.to_string()))
        .filter(|id| !super::follow_settled::is_settled(journal_dir, id))
        .collect();
    ids.sort_by_key(|id| natural_key(id));
    ids
}

/// A sort key that puts "step-9" before "step-10".
pub fn natural_key(text: &str) -> Vec<(bool, u64, String)> {
    let mut parts: Vec<(bool, u64, String)> = Vec::new();
    for ch in text.chars() {
        let digit = ch.is_ascii_digit();
        match parts.last_mut() {
            Some((is_number, number, word)) if *is_number == digit => {
                if digit {
                    *number = number
                        .saturating_mul(10)
                        .saturating_add(u64::from(ch.to_digit(10).unwrap_or(0)));
                } else {
                    word.push(ch);
                }
            }
            _ => parts.push((
                digit,
                if digit {
                    u64::from(ch.to_digit(10).unwrap_or(0))
                } else {
                    0
                },
                if digit { String::new() } else { ch.to_string() },
            )),
        }
    }
    parts
}

/// New path to old path for every rename of `transaction` that is undone now,
/// whenever that happened.
fn moves_now_back(transaction: &RenameTransaction) -> BTreeMap<PathBuf, PathBuf> {
    transaction
        .entries
        .iter()
        .filter(|entry| entry.state == EntryState::RolledBack)
        .filter(|entry| {
            matches!(
                entry.operation,
                crate::dat::rename_apply::model::TransactionOperation::RenameMove
            )
        })
        .filter(|entry| entry.source_path != entry.destination_path)
        .filter(|entry| is_back(&entry.destination_path, &entry.source_path))
        .map(|entry| (entry.destination_path.clone(), entry.source_path.clone()))
        .collect()
}

/// Makes the lists and artwork match what each rename's files are now: every
/// one still pending, or (`only`) those transactions, pending or not. Safe to
/// run again: what already matches is left alone.
pub fn finish_follows(
    home: Option<&Path>,
    journal_dir: &Path,
    only: Option<&[String]>,
) -> Option<String> {
    let asked: Vec<&str> = only.into_iter().flatten().map(String::as_str).collect();
    let _one_at_a_time = follow_turn_or_mark(journal_dir, &asked)?;
    let ids = match only {
        Some(ids) => ids.to_vec(),
        None => pending_follows(journal_dir),
    };
    if ids.is_empty() {
        return None;
    }
    let _marks = MarksRead::begin(journal_dir, &ids);
    // Read as for display: each folder a journal names is looked at through
    // the storage gate, so a silent drive holds its rename back (its mark
    // stays, below) instead of holding the whole catch-up until it answers
    // (window 2026-12-24: Finish pending waited as long as the drive did).
    let (journals, unreadable) = {
        use crate::dat::rename_apply::journal::{display_read::DisplayRead, list_journals};
        // Afresh: what is read here decides writes, so no answer kept from
        // an earlier display read is used.
        let _bounded = DisplayRead::begin_fresh();
        list_journals(journal_dir)
    };
    let before: Vec<usize> = ids
        .iter()
        .map(|id| events_of(journal_dir, id).len())
        .collect();
    let mut lines = Vec::new();
    // Many batches: the artwork follows batch by batch, then each list is
    // re-pointed once for all of them (see [`FollowStage`]).
    let staged = ids.len() > 1;
    // (history id, moves) of the batches whose lists are still to follow.
    let mut later: [Vec<LaterBatch<'_>>; 2] = [Vec::new(), Vec::new()];
    let mut games_away = unreadable
        .iter()
        .any(|problem| crate::dat::rename_apply::journal::drive_did_not_answer(problem));
    // Renames with a game whose whereabouts are not settled (at neither
    // name, or a different file at each): the others follow, the mark stays
    // and is never removed meanwhile.
    let mut unsettled: Vec<(&str, Waiting)> = Vec::new();
    // Steps of a finished (or wholly put back) ring whose moves come from the
    // journals: their artwork is not worked out again from names when History
    // already records it followed (see [`artwork_already_followed`]).
    let mut ring_steps = Rings::default();
    let mut followed = ListEvents::new();
    for id in &ids {
        let Some(transaction) = journals.iter().find(|j| &j.transaction_id == id) else {
            // Gone for good only when every journal could be read: one that
            // could not be read now may be this rename's, so its mark stays.
            if unreadable.is_empty() {
                clear_follow_pending(journal_dir, id);
            }
            continue;
        };
        // Where the games are now is asked through the storage gate: on a
        // drive that is away (silent, disconnected, or not there at all)
        // nothing can be told, so the mark stays for a later catch-up.
        let Some(GamesNow {
            forward,
            back,
            unsettled: unsettled_here,
        }) = moves_where_games_answer(transaction)
        else {
            games_away = true;
            follow_waiting::note(
                journal_dir,
                id,
                &Waiting::DriveAway,
                &transaction
                    .entries
                    .iter()
                    .map(|entry| (entry.source_path.clone(), entry.destination_path.clone()))
                    .collect(),
            );
            continue;
        };
        // A ring of games that trade names moves a file through a free name:
        // after it, a step's old or new name is held by another game's file,
        // which "where the files are now" reads as not put back or not
        // settled. The journal says what each step did, so for a whole ring
        // that is finished (or wholly put back) the steps' own moves stand.
        let (forward, back, unsettled_here) = match ring_moves(transaction, &journals) {
            Some((forward, back)) => {
                ring_steps.steps.insert(id.as_str());
                if !back.is_empty() {
                    let lists = lists_back(journal_dir, transaction, &journals, &mut followed);
                    ring_steps.lists.insert(id.as_str(), lists);
                }
                (forward, back, None)
            }
            None => (forward, back, unsettled_here),
        };
        if let Some(why) = unsettled_here {
            unsettled.push((id.as_str(), why));
        } else if forward.is_empty() && back.is_empty() {
            clear_follow_pending(journal_dir, id);
        }
        for (slot, (kind, moves)) in [(FollowKind::Undo, back), (FollowKind::Follow, forward)]
            .into_iter()
            .enumerate()
        {
            if staged && !moves.is_empty() {
                // Artwork follows below, in step order.
                later[slot].push((id.as_str(), group_step(transaction), moves));
            } else {
                // A ring step whose artwork History already records as
                // followed goes on with the lists only: the pictures are not
                // moved a second time (a name is free again, or held by
                // another game's picture, once the ring is over).
                let stage = if ring_steps.contains(id.as_str())
                    && artwork_already_followed(journal_dir, id, kind, &moves)
                {
                    FollowStage::Lists
                } else {
                    FollowStage::All
                };
                lines.extend(follow_in_home_locked(
                    stage,
                    home,
                    journal_dir,
                    &[id.as_str()],
                    &unsettled,
                    kind,
                    &moves,
                    &ring_steps,
                    &[],
                ));
            }
        }
    }
    for (kind, batches) in [FollowKind::Undo, FollowKind::Follow]
        .into_iter()
        .zip(later)
    {
        if batches.is_empty() {
            continue;
        }
        let mut batches = batches;
        // Steps of one group apply in step order (Undo: last first): the
        // moves are composed in that order, so a game that went through a
        // temporary name is re-pointed to where it ended up.
        batches.sort_by(|a, b| a.1.0.cmp(&b.1.0).then(a.1.1.cmp(&b.1.1)));
        if kind == FollowKind::Undo {
            batches.sort_by(|a, b| a.1.0.cmp(&b.1.0).then(b.1.1.cmp(&a.1.1)));
        }
        for (id, _, moves) in &batches {
            if ring_steps.contains(*id) && artwork_already_followed(journal_dir, id, kind, moves) {
                continue;
            }
            lines.extend(follow_in_home_locked(
                FollowStage::Artwork,
                home,
                journal_dir,
                &[*id],
                &unsettled,
                kind,
                moves,
                &ring_steps,
                &[],
            ));
        }
        let history_ids: Vec<&str> = batches.iter().map(|(id, _, _)| *id).collect();
        let own: Vec<(&str, &BTreeMap<PathBuf, PathBuf>)> =
            batches.iter().map(|(id, _, moves)| (*id, moves)).collect();
        let moves = compose_moves(batches.iter().map(|(_, _, moves)| moves.clone()));
        lines.extend(follow_in_home_locked(
            FollowStage::Lists,
            home,
            journal_dir,
            &history_ids,
            &unsettled,
            kind,
            &moves,
            &ring_steps,
            &own,
        ));
    }
    if games_away {
        lines.push(GAMES_AWAY.to_string());
    }
    // A line said by every batch (lists left for later) is said once.
    let mut said = std::collections::BTreeSet::new();
    lines.retain(|line| said.insert(line.clone()));
    // Many batches: one account of the whole, not each batch's lines.
    if ids.len() > 1 {
        let new: Vec<PlaylistEvent> = ids
            .iter()
            .zip(before)
            .flat_map(|(id, seen)| events_of(journal_dir, id).split_off(seen))
            .collect();
        // The account counts what followed; that some games' drive is away
        // is said as well, or those renames would wait unmentioned.
        let all: Vec<&str> = ids.iter().map(String::as_str).collect();
        let said: Vec<String> = summarise(&new, &lines)
            .into_iter()
            .chain(super::by_name_follow::account(journal_dir, &all))
            .collect();
        let summary = (!said.is_empty()).then(|| said.join(" "));
        return match (summary, games_away) {
            (Some(summary), true) => Some(format!("{summary} {GAMES_AWAY}")),
            (None, true) => Some(GAMES_AWAY.to_string()),
            (summary, false) => summary,
        };
    }
    (!lines.is_empty()).then(|| lines.join(" "))
}

/// What History records of the artwork and manuals beside the games for this
/// step: `None` when no change of that kind was really done, otherwise
/// `Some(first file left behind)`. The latest done event of the kind decides,
/// so a picture repair that records a later event without leftovers ends it.
/// With `moves`, the event must cover every one of them. Only used for a step
/// of a finished ring: there the file at a name is another game's once the
/// ring is over, so working the pictures out from names again would move
/// correct ones a second time (three seen on the owner's Spectrum run); what
/// an earlier pass left alone cannot be planned from names afterwards and
/// belongs to the picture repair.
fn followed_artwork(
    journal_dir: &Path,
    id: &str,
    kind: FollowKind,
    moves: Option<&BTreeMap<PathBuf, PathBuf>>,
) -> Option<Option<PathBuf>> {
    events_of(journal_dir, id)
        .iter()
        .rev()
        .find(|event| {
            event.target == Target::RomMedia
                && event.kind == kind
                && !event.planned
                && moves.is_none_or(|moves| {
                    moves
                        .iter()
                        .all(|(from, to)| event.moves.iter().any(|(f, t)| f == from && t == to))
                })
        })
        // What a repair left on purpose (see [`super::follow_left`]) is not
        // left behind by the follow: only any other skipped file is.
        .map(|event| {
            event
                .skipped
                .iter()
                .find(|(_, why)| super::follow_left::Left::from_recorded(why).is_none())
                .map(|(file, _)| file.clone())
        })
}

/// [`followed_artwork`] as a yes or no: the pictures are not worked out again.
fn artwork_already_followed(
    journal_dir: &Path,
    id: &str,
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> bool {
    followed_artwork(journal_dir, id, kind, Some(moves)).is_some()
}

/// The lists of games: each kind follows a rename, and its Undo, by itself.
const LISTS: [Target; 3] = [Target::RetroArch, Target::EsDe, Target::RomGamelist];

/// Steps of games that traded names, whose moves come from the journals.
#[derive(Default)]
struct Rings<'a> {
    steps: BTreeSet<&'a str>,
    /// For a step of a trade wholly put back: what each kind of list (see
    /// [`LISTS`]) still has to follow so that it names every game of that
    /// trade as before. The same for every step of one trade.
    lists: BTreeMap<&'a str, [BTreeMap<PathBuf, PathBuf>; 3]>,
}

impl Rings<'_> {
    fn contains(&self, id: &str) -> bool {
        self.steps.contains(id)
    }

    /// The part of `moves` the lists of this kind are to follow.
    fn for_lists<'m>(
        &self,
        target: Target,
        kind: FollowKind,
        history_ids: &[&str],
        own: &[(&str, &BTreeMap<PathBuf, PathBuf>)],
        moves: &'m BTreeMap<PathBuf, PathBuf>,
    ) -> std::borrow::Cow<'m, BTreeMap<PathBuf, PathBuf>> {
        use std::borrow::Cow;
        let known = LISTS.iter().position(|one| *one == target);
        let back: Vec<&BTreeMap<PathBuf, PathBuf>> = (history_ids.iter())
            .filter_map(|id| self.lists.get(id).zip(known).map(|(all, at)| &all[at]))
            .collect();
        if kind != FollowKind::Undo || back.is_empty() {
            return Cow::Borrowed(moves);
        }
        let mut wanted = compose_moves(
            (own.iter())
                .filter(|(id, _)| !self.lists.contains_key(id))
                .map(|(_, moves)| (*moves).clone()),
        );
        for lists in back {
            wanted.extend(lists.iter().map(|(from, to)| (from.clone(), to.clone())));
        }
        Cow::Owned(wanted)
    }
}

/// What the lists followed, by rename: each change once, in the order made.
type ListEvents = BTreeMap<String, Vec<PlaylistEvent>>;

/// Every change really made to a list for the renames in `journals`, in the
/// order made. One recorded under several ids is listed once. Within one
/// second a rename comes before its Undo, and the steps in their own order
/// (an Undo takes the last step first).
fn list_events(journal_dir: &Path, journals: &[&RenameTransaction]) -> Vec<PlaylistEvent> {
    let mut all: Vec<(usize, PlaylistEvent)> = Vec::new();
    for journal in journals {
        let (_, step) = group_step(journal);
        for event in events_of(journal_dir, &journal.transaction_id) {
            let changed = !event.planned
                && !event.retroarch_running
                && !event.rewritten.is_empty()
                && LISTS.contains(&event.target);
            if changed && !all.iter().any(|(_, known)| *known == event) {
                all.push((step, event));
            }
        }
    }
    all.sort_by_key(|(step, event)| match event.kind {
        FollowKind::Follow => (event.at_unix, false, *step),
        FollowKind::Undo => (event.at_unix, true, usize::MAX - *step),
    });
    all.into_iter().map(|(_, event)| event).collect()
}

/// What each kind of list still has to follow once the trade `step` is part
/// of is wholly put back: the reverse of everything recorded as done to it.
/// Both names of a trade are in the lists before and after, so the lists
/// cannot tell by themselves. Nothing where they never followed (the app was
/// open, a drive was away) or are back already; the rest where an earlier
/// Undo put back only part.
fn lists_back(
    journal_dir: &Path,
    step: &RenameTransaction,
    journals: &[RenameTransaction],
    followed: &mut ListEvents,
) -> [BTreeMap<PathBuf, PathBuf>; 3] {
    let Some(operation) =
        super::game_rename::rename_group_of(step).map(|group| group.operation().to_string())
    else {
        return Default::default();
    };
    let names = ring_of(step, journals).1;
    // Lists that follow together are recorded under one step of the rename,
    // so all of its steps are looked at.
    let events = followed.entry(operation).or_insert_with_key(|operation| {
        let same: Vec<&RenameTransaction> = (journals.iter())
            .filter(|other| {
                super::game_rename::rename_group_of(other)
                    .is_some_and(|group| group.operation() == operation)
            })
            .collect();
        list_events(journal_dir, &same)
    });
    LISTS.map(|target| {
        compose_moves(
            (events.iter())
                .filter(|event| event.target == target)
                .map(|event| {
                    (event.moves.iter())
                        .filter(|(from, to)| names.contains(from) || names.contains(to))
                        .cloned()
                        .collect()
                }),
        )
        .into_iter()
        .map(|(from, to)| (to, from))
        .collect()
    })
}

/// The steps of the trade `transaction` is part of, and every name in them:
/// those of its group it shares a name with. The other games of the same
/// rename say nothing of this trade, and one of them that an Undo could not
/// put back does not leave it unfinished.
fn ring_of<'a>(
    transaction: &'a RenameTransaction,
    journals: &'a [RenameTransaction],
) -> (Vec<&'a RenameTransaction>, BTreeSet<PathBuf>) {
    let names_of = |journal: &RenameTransaction| -> Vec<PathBuf> {
        (journal.entries.iter())
            .flat_map(|entry| [entry.source_path.clone(), entry.destination_path.clone()])
            .collect()
    };
    let mut names: BTreeSet<PathBuf> = names_of(transaction).into_iter().collect();
    let mut steps = vec![transaction];
    let Some(group) = super::game_rename::rename_group_of(transaction) else {
        return (steps, names);
    };
    let mut others: Vec<&RenameTransaction> = journals
        .iter()
        .filter(|journal| journal.transaction_id != transaction.transaction_id)
        .filter(|journal| {
            super::game_rename::rename_group_of(journal).is_some_and(|other| other.id == group.id)
        })
        .collect();
    loop {
        let (joined, rest): (Vec<_>, Vec<_>) = others.into_iter().partition(|journal| {
            (journal.entries.iter()).any(|entry| {
                names.contains(&entry.source_path) || names.contains(&entry.destination_path)
            })
        });
        others = rest;
        if joined.is_empty() {
            return (steps, names);
        }
        for journal in joined {
            names.extend(names_of(journal));
            steps.push(journal);
        }
    }
}

/// The moves of one step of a ring of games that trade names, when the whole
/// ring is finished or wholly put back: `(forward, back)`, each straight from
/// the journal. `None` for any other rename, or a ring part-way (the files
/// then say where things are).
pub(super) fn ring_moves(
    transaction: &RenameTransaction,
    journals: &[RenameTransaction],
) -> Option<(BTreeMap<PathBuf, PathBuf>, BTreeMap<PathBuf, PathBuf>)> {
    super::game_rename::rename_group_of(transaction)?;
    let (steps, _) = ring_of(transaction, journals);
    let swaps = steps.iter().any(|journal| {
        journal.entries.iter().any(|entry| {
            entry
                .destination_path
                .to_string_lossy()
                .contains(" (swapping")
        })
    });
    if !swaps {
        return None;
    }
    let moves = |state: EntryState| -> Vec<(&PathBuf, &PathBuf)> {
        transaction
            .entries
            .iter()
            .filter(|entry| entry.state == state)
            .filter(|entry| {
                matches!(
                    entry.operation,
                    crate::dat::rename_apply::model::TransactionOperation::RenameMove
                )
            })
            .filter(|entry| entry.source_path != entry.destination_path)
            .map(|entry| (&entry.source_path, &entry.destination_path))
            .collect()
    };
    let every = |state: EntryState| {
        steps.iter().all(|journal| {
            journal
                .entries
                .iter()
                .filter(|entry| {
                    matches!(
                        entry.operation,
                        crate::dat::rename_apply::model::TransactionOperation::RenameMove
                    )
                })
                .all(|entry| entry.state == state)
        })
    };
    // A run that was stopped part-way and then put back: what moved is
    // RolledBack, what the stop never reached is still Planned and what was left out is
    // Skipped (nothing to follow back for either). That is "wholly put back" for the pictures too.
    let put_back_all = {
        let mut any_rolled_back = false;
        let only_these = steps.iter().all(|journal| {
            journal
                .entries
                .iter()
                .filter(|entry| {
                    matches!(
                        entry.operation,
                        crate::dat::rename_apply::model::TransactionOperation::RenameMove
                    )
                })
                .all(|entry| match entry.state {
                    EntryState::RolledBack => {
                        any_rolled_back = true;
                        true
                    }
                    // Never moved (not reached, or left out as a conflict):
                    // nothing to follow back.
                    EntryState::Planned | EntryState::Skipped => true,
                    _ => false,
                })
        });
        only_these && any_rolled_back
    };
    if every(EntryState::RolledBack) || put_back_all {
        let back = moves(EntryState::RolledBack)
            .into_iter()
            .map(|(old, new)| (new.clone(), old.clone()))
            .collect();
        Some((BTreeMap::new(), back))
    } else if every(EntryState::Applied) {
        let forward = moves(EntryState::Applied)
            .into_iter()
            .map(|(old, new)| (old.clone(), new.clone()))
            .collect();
        Some((forward, BTreeMap::new()))
    } else {
        None
    }
}

/// A batch whose lists follow later: history id, (group, step), moves.
type LaterBatch<'a> = (&'a str, (String, usize), BTreeMap<PathBuf, PathBuf>);

/// The group a rename belongs to and its step (`("", 0)` for a rename alone).
fn group_step(transaction: &RenameTransaction) -> (String, usize) {
    super::game_rename::rename_group_of(transaction)
        .map_or((String::new(), 0), |group| (group.id, group.step))
}

/// The moves of several renames applied one after the other, as one map:
/// x->a then a->b is x->b; a move nothing leads to is added; a game back
/// where it began is dropped. Each rename's moves happen at once, so they
/// are looked up against what came before them only.
pub(crate) fn compose_moves(
    steps: impl IntoIterator<Item = BTreeMap<PathBuf, PathBuf>>,
) -> BTreeMap<PathBuf, PathBuf> {
    let mut all: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    for step in steps {
        let ends: BTreeMap<PathBuf, PathBuf> = all
            .iter()
            .map(|(from, to)| (to.clone(), from.clone()))
            .collect();
        for (from, to) in step {
            if from == to {
                continue;
            }
            let began = ends.get(&from).cloned().unwrap_or(from);
            if began == to {
                all.remove(&began);
            } else {
                all.insert(began, to);
            }
        }
    }
    all
}

/// Said by [`finish_follows`] when some renamed games' drive is away.
pub const GAMES_AWAY: &str = "Some renamed games are on a drive that is not there or did not answer, so their lists were not updated yet; EmuWiz keeps them noted and updates them once that drive answers.";

/// Where a rename's games are now, as [`moves_where_games_answer`] found it.
struct GamesNow {
    /// [`applied_moves`].
    forward: BTreeMap<PathBuf, PathBuf>,
    /// [`moves_now_back`].
    back: BTreeMap<PathBuf, PathBuf>,
    /// [`not_settled`].
    unsettled: Option<Waiting>,
}

/// [`applied_moves`] and [`moves_now_back`] of `transaction`, and whether a
/// game's whereabouts are not settled ([`not_settled`]), looked at through the
/// storage gate. `None` when a renamed game's drive does not
/// answer, is disconnected, or neither its old nor its new folder is there:
/// then where the files are cannot be told (never taken as "nothing moved").
fn moves_where_games_answer(transaction: &RenameTransaction) -> Option<GamesNow> {
    use crate::bounded_paths::{PathGate, Storage, current_gate, storage_of, with_gate};
    let moved: Vec<(&Path, &Path)> = transaction
        .entries
        .iter()
        .filter(|entry| entry.source_path != entry.destination_path)
        .filter_map(|entry| {
            Some((
                entry.source_path.parent()?,
                entry.destination_path.parent()?,
            ))
        })
        .collect();
    let first = moved.first().map(|(old, _)| old.to_path_buf());
    let gate = current_gate().unwrap_or_else(|| std::sync::Arc::new(PathGate::new()));
    with_gate(&gate, || {
        let mut judged: BTreeMap<&Path, Storage> = BTreeMap::new();
        for (old, new) in &moved {
            let mut there = false;
            for folder in [*old, *new] {
                let storage = *judged.entry(folder).or_insert_with(|| storage_of(folder));
                match storage {
                    Storage::NotAnswering | Storage::Disconnected => return None,
                    Storage::Present => there = true,
                    Storage::Missing | Storage::NoPermission | Storage::Unreadable => {}
                }
            }
            if !there {
                return None;
            }
        }
        let Some(first) = first else {
            return Some(GamesNow {
                forward: applied_moves(transaction),
                back: moves_now_back(transaction),
                unsettled: not_settled(transaction),
            });
        };
        let owned = transaction.clone();
        crate::look_through_a_gate(&first, move || GamesNow {
            forward: applied_moves(&owned),
            back: moves_now_back(&owned),
            unsettled: not_settled(&owned),
        })
    })
}

/// Why a renamed (or put back) game's whereabouts are not settled: its move
/// is still under way or was cut short ([`Waiting::RenameUnfinished`]), or its
/// file is at neither its old nor its new name, or a different file is at
/// each (something new saved under the old name). `None`: settled. Renames
/// that move a file only, as [`moves_now_back`]: a link, or a name differing only in case on a
/// drive that ignores case, is one file at both names and settles.
pub(super) fn not_settled(transaction: &RenameTransaction) -> Option<Waiting> {
    use std::os::unix::fs::MetadataExt;
    let mut lost = false;
    for entry in transaction
        .entries
        .iter()
        .filter(|entry| {
            matches!(
                entry.state,
                EntryState::Applied
                    | EntryState::RolledBack
                    | EntryState::Applying
                    | EntryState::RollingBack
            )
        })
        .filter(|entry| {
            matches!(
                entry.operation,
                crate::dat::rename_apply::model::TransactionOperation::RenameMove
            )
        })
        .filter(|entry| entry.source_path != entry.destination_path)
    {
        if matches!(entry.state, EntryState::Applying | EntryState::RollingBack) {
            return Some(Waiting::RenameUnfinished);
        }
        lost |= match (
            std::fs::symlink_metadata(&entry.source_path),
            std::fs::symlink_metadata(&entry.destination_path),
        ) {
            (Err(_), Err(_)) => true,
            (Ok(old), Ok(new)) => (old.dev(), old.ino()) != (new.dev(), new.ino()),
            _ => false,
        };
    }
    lost.then_some(Waiting::GamesNotFound)
}

/// Every follow event recorded for one History id, oldest first.
pub fn events_of(journal_dir: &Path, history_id: &str) -> Vec<PlaylistEvent> {
    load_record(&record_folder(journal_dir), history_id)
        .ok()
        .flatten()
        .map(|record| record.events)
        .unwrap_or_default()
}

/// What followed a rename of several batches, from their History records:
/// how much was changed and everything that was not. `lines` are the batch
/// lines; only those saying History could not record something are repeated.
pub fn summarise(events: &[PlaylistEvent], lines: &[String]) -> Option<String> {
    let (mut media, mut lists, mut playlists, mut romm, mut held) = (0, 0, 0, 0, 0);
    // A picture that went by way of a temporary name, or in several steps, is
    // one picture: counted by the file it is, not by its moves.
    let mut pictures = std::collections::BTreeSet::new();
    let mut left: Vec<String> = Vec::new();
    for event in events.iter().filter(|event| !event.planned) {
        match event.target {
            Target::RomMedia | Target::EsDeMedia => {
                let known = event.identities.len() == event.rewritten.len()
                    && event.identities.iter().all(|id| *id != (0, 0, 0));
                if known && !event.identities.is_empty() {
                    let undo = event.kind == FollowKind::Undo;
                    pictures.extend(event.identities.iter().map(|id| (undo, *id)));
                } else {
                    media += event.items;
                }
            }
            Target::RomGamelist | Target::EsDe => lists += event.items,
            Target::RetroArch => playlists += event.items,
            Target::Romm => romm += event.romm.len(),
        }
        held += usize::from(event.retroarch_running);
        // The file's name and why, never its whole path: the short summary
        // says how many, the technical details list them.
        left.extend(event.skipped.iter().map(|(file, why)| {
            format!(
                "{} ({why})",
                file.file_name().map_or_else(
                    || file.display().to_string(),
                    |name| name.to_string_lossy().into_owned()
                )
            )
        }));
    }
    media += pictures.len();
    let mut said = Vec::new();
    if media + lists + playlists > 0 {
        said.push(format!(
            "Followed: {media} artwork or manual file(s), {lists} game list entr(ies), {playlists} playlist entr(ies)."
        ));
    }
    if held > 0 {
        said.push(format!(
            "ES-DE or RetroArch was open {held} time(s), so those files were not changed; EmuWiz finishes them by itself once it is closed."
        ));
    }
    left.sort();
    left.dedup();
    let mut details = String::new();
    if !left.is_empty() {
        said.push(format!(
            "{} file{} left as {} (not changed; your originals are kept).",
            left.len(),
            if left.len() == 1 { " was" } else { "s were" },
            if left.len() == 1 { "it is" } else { "they are" },
        ));
        details = format!(" Technical details: {}.", left.join("; "));
    }
    if romm > 0 {
        said.push(format!(
            "RomM: {romm} prediction(s) recorded in History; nothing was sent to RomM."
        ));
    }
    let mut unrecorded: Vec<&String> = lines
        .iter()
        .filter(|line| {
            line.contains("could not be recorded")
                // Lists left for later: said once, never lost in the account.
                || [
                    HOME_LISTS_WAIT,
                    HOME_LISTS_WAIT_UNDO,
                    HOME_LISTS_NOT_NOTED,
                    HOME_LISTS_NOT_NOTED_UNDO,
                ]
                .contains(&line.as_str())
        })
        .collect();
    unrecorded.dedup();
    said.extend(unrecorded.into_iter().cloned());
    (!said.is_empty()).then(|| format!("{}{details}", said.join(" ")))
}

/// [`what_still_waits`] for another module (the picture repair): `None` says
/// nothing of the rename's lists or pictures is left to do, read now and
/// changing nothing. Games that trade names are judged by the paths no move
/// leads to, as the follow itself does.
#[allow(dead_code)] // used by picture_repair once that merge lands
pub(super) fn still_waits(
    home: Option<&Path>,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<Waiting> {
    what_still_waits(
        home,
        journal_dir,
        history_ids,
        kind,
        moves,
        &Rings::default(),
    )
}

/// What is left to do for `moves`, if anything: a list held by an open app, or
/// a file or gamelist beside the games that still has the other name.
fn what_still_waits(
    home: Option<&Path>,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
    rings: &Rings<'_>,
) -> Option<Waiting> {
    use crate::es_de_gamelist_relink as es_de;
    if let Some(home) = home
        && es_de::es_de_root(home).join("gamelists").is_dir()
        && es_de::es_de_may_be_running()
    {
        return Some(Waiting::EsDeOpen);
    }
    // An open RetroArch holds back only its own playlists: the pictures,
    // manuals and other lists are judged first, and it is named last, when
    // the playlists are all that is left.
    let playlists_wait =
        home.is_some_and(|home| !playlist_dirs(home).is_empty() && retroarch_is_running());
    if super::playlist_follow_tags::open_steps(journal_dir, history_ids) > 0 {
        return Some(Waiting::HalfDone);
    }
    // A list or picture that could not be changed, by its folder when that is
    // why.
    let held = |file: &Path, otherwise: Waiting| match file.parent() {
        Some(folder) if folder.is_dir() && !follow_waiting::may_change(folder) => {
            Waiting::Folder(folder.to_path_buf())
        }
        _ => otherwise,
    };
    // The person's own RetroArch playlists and ES-DE gamelists: done only
    // when each could be read and none still names a path these moves left.
    // A path that is also another game's new name (games that trade names)
    // is named by a correctly rewritten list as well: only a path that no
    // move leads to can show a list left behind.
    let taken: std::collections::HashSet<&PathBuf> = moves.values().collect();
    let left_behind: std::collections::BTreeSet<PathBuf> = moves
        .keys()
        .filter(|old| !taken.contains(old))
        .cloned()
        .collect();
    if let Some(home) = home
        && let Some(list) = home_list_left(home, &left_behind, playlists_wait)
    {
        return Some(held(&list, Waiting::List(list.clone())));
    }
    // A list entry of a game whose old name another game took cannot be told
    // from its neighbour's by name: only the others show a list left behind.
    let mut pointed: BTreeMap<PathBuf, PathBuf> = moves
        .iter()
        .filter(|(old, _)| !taken.contains(old))
        .map(|(old, new)| (old.clone(), new.clone()))
        .collect();
    pointed.extend(crate::rom_folder_media::folder_moves(moves));
    pointed.extend(renamed_before(journal_dir, history_ids, kind, moves));
    // Steps of a finished ring whose pictures History records as followed are
    // not judged by name (each name holds another game's picture): what an
    // earlier pass left alone is the picture repair's work, and keeps the mark.
    let followed: Option<Vec<Option<PathBuf>>> = (!history_ids.is_empty()
        && history_ids.iter().all(|id| rings.contains(id)))
    .then(|| {
        history_ids
            .iter()
            .map(|id| followed_artwork(journal_dir, id, kind, None))
            .collect()
    })
    .flatten();
    let left = if followed.is_some() {
        Default::default()
    } else {
        match kind {
            FollowKind::Follow => crate::rom_folder_media::plan(moves),
            FollowKind::Undo => crate::es_de_media_follow::undo_plan(&of_games(
                recorded_artwork(Target::RomMedia, journal_dir, history_ids),
                moves,
            )),
        }
    };
    // After a repair, a failure of its own is said as one, with what was said
    // of it.
    let repaired = |id: &&str| {
        ["settled", "repaired"]
            .iter()
            .any(|kind| super::follow_settled::file(journal_dir, id, kind).exists())
    };
    let failed = followed.is_some().then(|| {
        history_ids.iter().copied().filter(repaired).find_map(|id| {
            let event = events_of(journal_dir, id).into_iter().rev().find(|event| {
                event.target == Target::RomMedia && event.kind == kind && !event.planned
            })?;
            super::follow_left::first_failure(&event.skipped).cloned()
        })
    });
    if let Some((file, why)) = failed.flatten() {
        return Some(Waiting::Failed { file, why });
    }
    if let Some(file) = followed.iter().flatten().flatten().next() {
        return Some(held(file, Waiting::Artwork(file.clone())));
    }
    if let Some((file, _)) = left.renames.first() {
        return Some(held(file, Waiting::Artwork(file.clone())));
    }
    // A picture that cannot go back because another file sits at its old name
    // (the other part of a ring is not back yet) is still owed: the mark stays.
    if let Some(file) = left.blocked.first() {
        return Some(held(file, Waiting::Artwork(file.clone())));
    }
    if let Some(list) = lists_beside(moves).into_iter().find(|list| {
        let Ok(text) = std::fs::read_to_string(list) else {
            return true;
        };
        let folder = list.parent().unwrap_or(Path::new(""));
        !matches!(list_text(list, &text, folder, &pointed), Ok(None))
    }) {
        return Some(held(&list, Waiting::List(list.clone())));
    }
    // Everything else is done: the mark stays until the playlists really
    // have been tried with RetroArch closed.
    (playlists_wait || super::by_name_follow::waits(journal_dir, history_ids))
        .then_some(Waiting::RetroArchOpen)
}

/// The first RetroArch playlist or ES-DE gamelist under `home` that could not
/// be opened or still names a path in `left` (what these moves left
/// behind). A list that never named these games does not hold the mark.
fn home_list_left(
    home: &Path,
    left: &std::collections::BTreeSet<PathBuf>,
    skip_playlists: bool,
) -> Option<PathBuf> {
    use crate::es_de_gamelist_relink as es_de;
    if left.is_empty() {
        return None;
    }
    let opens = |file: &Path| std::fs::File::open(file).is_ok();
    // While RetroArch is open its playlists are not looked at: they wait
    // for it by name, not as a list that could not be read.
    let dirs = if skip_playlists {
        Vec::new()
    } else {
        playlist_dirs(home)
    };
    // A playlist that opens but is not RetroArch's JSON form (damaged, half
    // written, the old six-line form) is not read by the listing below: it
    // holds the mark when its raw text names a file these moves left.
    let names: Vec<String> = left
        .iter()
        .filter_map(|path| Some(path.file_name()?.to_string_lossy().into_owned()))
        .collect();
    for dir in &dirs {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return Some(dir.clone());
        };
        for file in entries.flatten().map(|entry| entry.path()) {
            if !file
                .extension()
                .is_some_and(|x| x.eq_ignore_ascii_case("lpl"))
                || !file.is_file()
            {
                continue;
            }
            let Ok(bytes) = std::fs::read(&file) else {
                return Some(file);
            };
            let parsed = serde_json::from_slice::<serde_json::Value>(&bytes)
                .ok()
                .is_some_and(|value| value.get("items").is_some_and(|items| items.is_array()));
            if !parsed {
                let text = String::from_utf8_lossy(&bytes);
                if names.iter().any(|name| text.contains(name.as_str())) {
                    return Some(file);
                }
            }
        }
    }
    // The playlist that names a game, not the game.
    if let Some(list) = crate::retroarch_playlist_relink::playlists_listing(&dirs, left)
        .into_values()
        .flatten()
        .next()
    {
        return Some(list);
    }
    let root = es_de::es_de_root(home);
    match std::fs::read_dir(root.join("gamelists")) {
        Ok(systems) => {
            let unopened = systems
                .flatten()
                .map(|system| system.path().join("gamelist.xml"))
                .find(|list| list.is_file() && !opens(list));
            if unopened.is_some() {
                return unopened;
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(_) => return Some(root.join("gamelists")),
    }
    crate::emulator_environment::es_de_metadata::gamelists_listing(
        &root,
        &es_de::rom_roots(home),
        left,
    )
    .into_values()
    .flatten()
    .next()
}

/// Every gamelist entry recorded as moved to another system for
/// `history_ids`, by the game's new path, exactly as it was written.
fn recorded_entries(journal_dir: &Path, history_ids: &[&str]) -> BTreeMap<PathBuf, String> {
    let folder = record_folder(journal_dir);
    let mut out = BTreeMap::new();
    for id in history_ids {
        let Ok(Some(record)) = load_record(&folder, id) else {
            continue;
        };
        for event in &record.events {
            if event.target == Target::EsDe && event.kind == FollowKind::Follow {
                for (path, element) in &event.moved_entries {
                    out.insert(path.clone(), element.clone());
                }
            }
        }
    }
    out
}

/// Which part of a follow runs. A bulk rename in many batches renames the
/// artwork batch by batch, then re-points every game list once, so a list of
/// many megabytes is read, backed up and rewritten once for the whole rename
/// instead of once per batch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FollowStage {
    /// Artwork and lists, in one go.
    All,
    /// Only the artwork and manuals: nothing is marked complete.
    Artwork,
    /// Only the lists and playlists (after the artwork stage of the same
    /// moves), then the follow is complete.
    Lists,
}

/// [`follow_and_record`] and [`follow_gamelists_and_record`] for the
/// person's own RetroArch (native and Flatpak playlists under `home`) and
/// ES-DE (`~/ES-DE`), and the artwork and gamelist kept beside the games.
/// `home` is `None` when unknown, and in tests, which never reach the
/// person's own playlists or gamelists; the games' own folders still follow.
pub fn follow_in_home(
    home: Option<&Path>,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    let _one_at_a_time = follow_turn_or_mark(journal_dir, history_ids)?;
    follow_in_home_locked(
        FollowStage::All,
        home,
        journal_dir,
        history_ids,
        &[],
        kind,
        moves,
        &Rings::default(),
        &[],
    )
}

/// [`follow_in_home`] for one [`FollowStage`]. The `Lists` stage takes the
/// moves of every batch at once and every one of their History ids; the
/// outcome is recorded under the first id only, so that adding up the events
/// of all the ids counts each entry once.
pub fn follow_in_home_stage(
    stage: FollowStage,
    home: Option<&Path>,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    let _one_at_a_time = follow_turn_or_mark(journal_dir, history_ids)?;
    follow_in_home_locked(
        stage,
        home,
        journal_dir,
        history_ids,
        &[],
        kind,
        moves,
        &Rings::default(),
        &[],
    )
}

/// Following changes the records, the artwork and the lists beside the games.
/// The start-up catch-up and a rename or Undo started meanwhile would
/// otherwise plan the same renames and append to the same record at once, so
/// one follows at a time in this process; the later one waits its turn.
static FOLLOWING: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One follow at a time across processes too: a second EmuWiz (or the
/// start-up catch-up of one) and a rename in another would otherwise plan the
/// same renames and append to the same records at once. Held for as long as
/// the value lives.
pub(super) struct FollowTurn {
    _in_process: std::sync::MutexGuard<'static, ()>,
    _file: Option<std::fs::File>,
}

/// How long another process may hold the turn before this follow gives up.
/// Giving up is safe: the pending marker stays and the follow is finished
/// later (the next start, or Finish pending updates).
const TURN_WAIT: std::time::Duration = std::time::Duration::from_secs(120);

/// [`follow_turn`]; when the turn is not obtained in time, every History id
/// is marked pending so that the catch-up finishes it later.
fn follow_turn_or_mark(journal_dir: &Path, history_ids: &[&str]) -> Option<FollowTurn> {
    let turn = follow_turn(journal_dir);
    if turn.is_none() {
        for id in history_ids {
            mark_follow_pending(journal_dir, id);
        }
    }
    turn
}

pub(super) fn follow_turn(journal_dir: &Path) -> Option<FollowTurn> {
    follow_turn_within(journal_dir, TURN_WAIT)
}

fn follow_turn_within(journal_dir: &Path, wait: std::time::Duration) -> Option<FollowTurn> {
    use std::os::fd::AsRawFd;
    // The same time limit for this process's turn as for another's: a
    // confirm on the window thread never waits for ever.
    let started = std::time::Instant::now();
    let guard = loop {
        match FOLLOWING.try_lock() {
            Ok(guard) => break guard,
            Err(std::sync::TryLockError::Poisoned(poisoned)) => break poisoned.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) if started.elapsed() >= wait => return None,
            Err(std::sync::TryLockError::WouldBlock) => {
                std::thread::sleep(std::time::Duration::from_millis(50))
            }
        }
    };
    let folder = record_folder(journal_dir);
    // No folder to lock in (nothing recorded yet and it cannot be made):
    // there is nothing another process could be following either.
    let file = std::fs::create_dir_all(&folder).ok().and_then(|()| {
        std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(folder.join(".follow.lock"))
            .ok()
    });
    if let Some(file) = &file {
        // SAFETY: `file` is open for the whole call.
        while unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            if started.elapsed() >= wait {
                return None;
            }
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
    }
    Some(FollowTurn {
        _in_process: guard,
        _file: file,
    })
}

/// `keep`: ids whose mark stays even when this follow is complete (a game
/// whose whereabouts are not settled); their mark is never removed here.
/// `rings`: ids of finished-ring steps, whose pictures are not judged by name.
#[allow(clippy::too_many_arguments)]
fn follow_in_home_locked(
    stage: FollowStage,
    home: Option<&Path>,
    journal_dir: &Path,
    history_ids: &[&str],
    keep: &[(&str, Waiting)],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
    rings: &Rings<'_>,
    own: &[(&str, &BTreeMap<PathBuf, PathBuf>)],
) -> Option<String> {
    if moves.is_empty() {
        return None;
    }
    // The person's own lists (RetroArch playlists, ES-DE's gamelists, ROM
    // folder and artwork) are read and written directly, so the folders they
    // live in are asked first through the storage gate (only asked: the
    // reading and writing never run where they could be given up and then
    // write later, in the middle of an Undo). One that does not answer: none
    // of them is read or written now, the pending mark stays, and
    // `finish_follows` does it later from where the files are then.
    if let Some(home) = home
        && home_lists_not_answering(home)
    {
        // Marked here, whoever called (Organise and its Undo set no mark
        // beforehand): the catch-up finds it. Only a mark really written is
        // promised.
        let marked = history_ids
            .iter()
            .all(|id| marked_follow_pending(journal_dir, id));
        for id in history_ids {
            follow_waiting::note(journal_dir, id, &Waiting::DriveAway, moves);
        }
        return Some(
            match (kind, marked) {
                (FollowKind::Undo, true) => HOME_LISTS_WAIT_UNDO,
                (FollowKind::Follow, true) => HOME_LISTS_WAIT,
                (FollowKind::Undo, false) => HOME_LISTS_NOT_NOTED_UNDO,
                (FollowKind::Follow, false) => HOME_LISTS_NOT_NOTED,
            }
            .to_string(),
        );
    }
    let es_de_open = home.is_some() && crate::es_de_gamelist_relink::es_de_may_be_running();
    // Without a home folder (tests) no ES-DE of the person's is in play, so
    // whatever else runs on this computer is not looked at.
    let recorded_under = if stage == FollowStage::Lists {
        &history_ids[..history_ids.len().min(1)]
    } else {
        history_ids
    };
    let mut lines: Vec<String> = Vec::new();
    // First of all: an artwork rename that stopped between a gamelist tag and
    // its picture is settled from what is really there.
    if home.is_some()
        && stage != FollowStage::Lists
        && super::playlist_follow_tags::open_steps(journal_dir, history_ids) > 0
    {
        lines.extend(super::playlist_follow_tags::settle_open_steps(
            journal_dir,
            history_ids,
            kind,
            es_de_open,
        ));
    }
    // The old order: playlists and ES-DE's gamelists, ES-DE's artwork, then
    // the artwork and lists beside the games.
    if let Some(home) = home
        && stage != FollowStage::Artwork
    {
        lines.extend(follow_home_lists(
            home,
            journal_dir,
            history_ids,
            recorded_under,
            kind,
            &rings.for_lists(Target::RetroArch, kind, history_ids, own, moves),
            &rings.for_lists(Target::EsDe, kind, history_ids, own, moves),
        ));
    }
    if let Some(home) = home
        && stage != FollowStage::Lists
    {
        lines.extend(follow_home_artwork(
            home,
            journal_dir,
            history_ids,
            kind,
            moves,
        ));
    }
    if home.is_some() {
        // Once per rename, under its own id. The lists of many renames come
        // after their artwork: only what is not done yet is looked at again.
        let steps: Vec<(&str, &BTreeMap<PathBuf, PathBuf>)> = match stage {
            FollowStage::Lists if history_ids.len() > 1 => own.to_vec(),
            _ => history_ids.iter().map(|id| (*id, moves)).collect(),
        };
        lines.extend(super::by_name_follow::follow(
            &super::by_name_follow::places_now(),
            retroarch_is_running(),
            journal_dir,
            &steps,
            kind,
        ));
    }
    lines.extend(follow_folder_stage(
        stage,
        es_de_open,
        journal_dir,
        history_ids,
        recorded_under,
        kind,
        moves,
        &rings.for_lists(Target::RomGamelist, kind, history_ids, own, moves),
    ));
    if stage != FollowStage::Artwork {
        lines.extend(home.and_then(|_| {
            romm_cache().and_then(|cache| {
                record_romm_predictions(&cache, journal_dir, recorded_under, kind, moves)
            })
        }));
        // EmuWiz's own pictures of the games. Before the marks are cleared,
        // so that one cut short here is caught up; when it cannot be written
        // the marks are set again below. Nothing waits for it or fails with
        // it. Tests never write the person's own store.
        let pictures = match home {
            Some(_) if !cfg!(test) => {
                crate::metadata_engine::default_engine_root().and_then(|root| {
                    note_stored_pictures(&root, journal_dir, history_ids, own, kind, moves)
                })
            }
            _ => Ok(()),
        };
        // Many renames judged together (the lists of a catch-up) are still
        // each judged on their own moves: one rename's left-over file is
        // never written into another's mark, whatever system it is of. When
        // nothing waits for all of them together, nothing waits for any.
        let together = what_still_waits(home, journal_dir, history_ids, kind, moves, rings);
        for id in history_ids {
            let own_waits;
            let waits = match own.iter().find(|(one, _)| one == id) {
                Some((_, own_moves)) if together.is_some() && history_ids.len() > 1 => {
                    own_waits = what_still_waits(home, journal_dir, &[id], kind, own_moves, rings);
                    own_waits.as_ref()
                }
                _ => together.as_ref(),
            };
            let kept = keep.iter().find(|(kept, _)| kept == id);
            // A game not settled (its rename unfinished, or at neither name)
            // is said before an open RetroArch, which holds back only the
            // playlists.
            let why = match (waits, kept.map(|(_, why)| why)) {
                (Some(Waiting::RetroArchOpen), Some(unsettled)) => Some(unsettled),
                (waits, kept) => waits.or(kept),
            };
            match why {
                Some(why) => follow_waiting::note(journal_dir, id, why, moves),
                None => clear_follow_pending(journal_dir, id),
            }
        }
        if let Err(error) = pictures {
            log::warn!("the stored pictures of renamed games do not follow yet: {error}");
            for id in history_ids {
                mark_follow_pending(journal_dir, id);
            }
        }
        if kind == FollowKind::Undo {
            retire_list_backups(journal_dir, history_ids);
        }
    }
    (!lines.is_empty()).then(|| lines.join(" "))
}

/// When the game at `from` was moved away, by the first of these renames (or
/// Undos) that did. Read from the records alone: no drive is looked at.
fn left_at(journal_dir: &Path, history_ids: &[&str], kind: FollowKind, from: &Path) -> Option<u64> {
    #[derive(serde::Deserialize)]
    struct Record {
        entries: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        source_path: PathBuf,
        destination_path: PathBuf,
        applied_at_unix: Option<u64>,
        rolled_back_at_unix: Option<u64>,
    }
    history_ids.iter().find_map(|id| {
        let file = crate::dat::rename_apply::journal::journal_path(journal_dir, id)?;
        let record: Record = serde_json::from_slice(&std::fs::read(file).ok()?).ok()?;
        record.entries.iter().find_map(|entry| match kind {
            FollowKind::Undo => (entry.destination_path == from)
                .then_some(entry.rolled_back_at_unix)
                .flatten(),
            _ => (entry.source_path == from)
                .then_some(entry.applied_at_unix)
                .flatten(),
        })
    })
}

/// Pictures EmuWiz downloaded, and those chosen by hand, are stored under a
/// game's place when it has no checksum: that place follows the game. One
/// write for all of the renames; each under its own History id when the ids
/// have their `own` moves.
fn note_stored_pictures(
    engine_root: &Path,
    journal_dir: &Path,
    history_ids: &[&str],
    own: &[(&str, &BTreeMap<PathBuf, PathBuf>)],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Result<(), String> {
    let store = crate::metadata_engine::store::MetadataStore::new(engine_root);
    let undo = kind == FollowKind::Undo;
    let when = |from: &Path| left_at(journal_dir, history_ids, kind, from);
    if own.is_empty() {
        return store.note_renames(&[(history_ids, moves)], undo, &when);
    }
    let steps: Vec<_> = (own.iter())
        .map(|(id, moves)| (std::slice::from_ref(id), *moves))
        .collect();
    store.note_renames(&steps, undo, &when)
}

/// Said when the person's own lists were left for later: what is promised is
/// exactly when [`finish_follows`] runs (the next start, or "Finish pending
/// artwork and game list updates"; an Undo of this rename runs it too).
pub const HOME_LISTS_WAIT: &str = "The games were renamed. RetroArch, ES-DE or RomM lists on a drive that did not answer were not updated yet; EmuWiz updates them the next time it starts once that drive answers, or when you choose Finish pending artwork and game list updates.";
/// The same after an Undo.
pub const HOME_LISTS_WAIT_UNDO: &str = "The games were put back. RetroArch, ES-DE or RomM lists on a drive that did not answer were not updated yet; EmuWiz updates them the next time it starts once that drive answers, or when you choose Finish pending artwork and game list updates.";

/// Said when the lists were left and the note for later could not be written.
pub const HOME_LISTS_NOT_NOTED: &str = "The games were renamed. RetroArch, ES-DE or RomM lists on a drive that did not answer were not updated, and EmuWiz could not note this for later: those lists still name the old files.";
/// The same after an Undo.
pub const HOME_LISTS_NOT_NOTED_UNDO: &str = "The games were put back. RetroArch, ES-DE or RomM lists on a drive that did not answer were not updated, and EmuWiz could not note this for later: those lists may still name the new files.";

/// Whether a folder the person's own lists live in does not answer (or its
/// drive is disconnected): `home`'s RetroArch playlist folders, ES-DE's
/// folder, its ROM folder (as set) and its artwork folder. Asked through the
/// caller's storage gate, or one of its own.
pub fn home_lists_not_answering(home: &Path) -> bool {
    use crate::bounded_paths::{PathGate, Storage, current_gate, storage_of, with_gate};
    use crate::es_de_gamelist_relink as es_de;
    let gate = current_gate().unwrap_or_else(|| std::sync::Arc::new(PathGate::new()));
    with_gate(&gate, || {
        let asked = home.to_path_buf();
        // Reading ES-DE's settings is itself a look at the home drive.
        let Some(folders) = crate::look_through_a_gate(home, move || {
            let es_de_root = es_de::es_de_root(&asked);
            let rom_root =
                crate::emulator_environment::es_de_metadata::configured_rom_directory(&es_de_root)
                    .unwrap_or_else(|| asked.join("ROMs"));
            let mut folders = vec![
                asked.join(".config/retroarch"),
                asked.join(".var/app/org.libretro.RetroArch/config/retroarch"),
                crate::es_de_media_follow::media_root(&asked),
                rom_root,
                es_de_root,
            ];
            folders.dedup();
            folders
        }) else {
            return true;
        };
        folders.iter().any(|folder| {
            matches!(
                storage_of(folder),
                Storage::NotAnswering | Storage::Disconnected
            )
        })
    })
}

/// The person's own RetroArch playlists and ES-DE gamelists.
fn follow_home_lists(
    home: &Path,
    journal_dir: &Path,
    history_ids: &[&str],
    record_ids: &[&str],
    kind: FollowKind,
    playlist_moves: &BTreeMap<PathBuf, PathBuf>,
    gamelist_moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    use crate::es_de_gamelist_relink as es_de;
    let es_de_root = es_de::es_de_root(home);
    let lines: Vec<String> = follow_and_record(
        &playlist_dirs(home),
        retroarch_is_running(),
        journal_dir,
        record_ids,
        kind,
        playlist_moves,
    )
    .into_iter()
    .chain(
        es_de_root
            .join("gamelists")
            .is_dir()
            .then(|| {
                follow_gamelists_stage(
                    &es_de_root,
                    &es_de::rom_roots(home),
                    es_de::es_de_may_be_running(),
                    journal_dir,
                    history_ids,
                    record_ids,
                    kind,
                    gamelist_moves,
                )
            })
            .flatten(),
    )
    .collect();
    (!lines.is_empty()).then(|| lines.join(" "))
}

/// The person's own ES-DE artwork.
fn follow_home_artwork(
    home: &Path,
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    moves: &BTreeMap<PathBuf, PathBuf>,
) -> Option<String> {
    use crate::es_de_gamelist_relink as es_de;
    let es_de_root = es_de::es_de_root(home);
    follow_media_and_record(
        &crate::es_de_media_follow::media_root(home),
        &es_de_root.join("gamelists"),
        &es_de::rom_roots(home),
        es_de::es_de_may_be_running(),
        journal_dir,
        history_ids,
        kind,
        moves,
    )
}

/// The person's home folder for [`follow_in_home`]; `None` when unknown.
pub fn home_folder() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// One line for an outcome message, or `None` when no playlist was involved.
pub fn summary_line(report: &RelinkReport) -> Option<String> {
    if report.retroarch_running {
        return Some(
            "RetroArch is open, so its playlists were not updated: they still list the previous file name. It will be finished the next time EmuWiz starts with RetroArch closed."
                .into(),
        );
    }
    let mut parts = Vec::new();
    if report.items > 0 {
        parts.push(format!(
            "{} RetroArch playlist entr{} updated in {} playlist{} (a backup of each is kept beside it)",
            report.items,
            if report.items == 1 { "y" } else { "ies" },
            report.rewritten.len(),
            if report.rewritten.len() == 1 { "" } else { "s" },
        ));
    }
    if !report.skipped.is_empty() {
        parts.push(format!(
            "{} RetroArch playlist{} not updated: {}",
            report.skipped.len(),
            if report.skipped.len() == 1 { "" } else { "s" },
            skipped_words(&report.skipped)
        ));
    }
    (!parts.is_empty()).then(|| format!("{}.", parts.join(". ")))
}

/// Files that were not changed, each with its reason: the first three, then
/// "and N more", so a notice about a thousand files stays one readable line.
/// The full list stays in the follow record.
pub(crate) fn skipped_words(skipped: &[(PathBuf, String)]) -> String {
    const SHOWN: usize = 3;
    let mut words: Vec<String> = skipped
        .iter()
        .take(SHOWN)
        .map(|(file, why)| format!("{} ({why})", file.display()))
        .collect();
    if skipped.len() > SHOWN {
        words.push(format!("and {} more", skipped.len() - SHOWN));
    }
    words.join("; ")
}

// Tested end to end with real renames in `game_rename_tests.rs`.

#[cfg(test)]
mod tests {
    use super::*;

    /// Two games traded names through a free one in three renames, followed
    /// together and then one by one again: each keeps the picture chosen for
    /// it, and Undo of all three puts it back.
    #[test]
    fn pictures_chosen_by_hand_follow_games_that_trade_names_in_steps() {
        use crate::metadata_aggregation::AssetKind::CoverFront;
        use crate::metadata_engine::{evidence::GameKey, store::MetadataStore};
        let engine = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(engine.path());
        for game in ["/g/a", "/g/b"] {
            store
                .update(&GameKey::from_path(Path::new(game)), |record| {
                    record.set_manual_asset(CoverFront, Path::new(&format!("{game}.png")), 1);
                    Ok(())
                })
                .unwrap();
        }
        let shown = |game: &str| {
            let record = store.find(None, Path::new(game)).unwrap().unwrap();
            record.manual_assets[&CoverFront].path.display().to_string()
        };
        let one = |from: &str, to: &str| BTreeMap::from([(PathBuf::from(from), to.into())]);
        let steps = [
            one("/g/a", "/g/t"),
            one("/g/b", "/g/a"),
            one("/g/t", "/g/b"),
        ];
        let own: Vec<(&str, &BTreeMap<PathBuf, PathBuf>)> =
            ["1", "2", "3"].into_iter().zip(&steps).collect();
        let ids = ["1", "2", "3"];
        let all = compose_moves(steps.iter().cloned());
        note_stored_pictures(
            engine.path(),
            engine.path(),
            &ids,
            &own,
            FollowKind::Follow,
            &all,
        )
        .unwrap();
        for (id, moves) in &own {
            note_stored_pictures(
                engine.path(),
                engine.path(),
                &[*id],
                &[],
                FollowKind::Follow,
                moves,
            )
            .unwrap();
        }
        assert_eq!(shown("/g/a"), "/g/b.png");
        assert_eq!(shown("/g/b"), "/g/a.png");
        let back = [
            one("/g/b", "/g/t"),
            one("/g/a", "/g/b"),
            one("/g/t", "/g/a"),
        ];
        let own: Vec<(&str, &BTreeMap<PathBuf, PathBuf>)> =
            ["3", "2", "1"].into_iter().zip(&back).collect();
        let all = compose_moves(back.iter().cloned());
        note_stored_pictures(
            engine.path(),
            engine.path(),
            &ids,
            &own,
            FollowKind::Undo,
            &all,
        )
        .unwrap();
        assert_eq!(shown("/g/a"), "/g/a.png");
        assert_eq!(shown("/g/b"), "/g/b.png");
    }

    #[test]
    fn a_long_list_of_files_not_changed_is_cut_to_three_and_a_count() {
        let many: Vec<(PathBuf, String)> = (0..1000)
            .map(|n| {
                (
                    PathBuf::from(format!("/g/{n}.png")),
                    "in the way".to_string(),
                )
            })
            .collect();
        let words = skipped_words(&many);
        assert_eq!(
            words,
            "/g/0.png (in the way); /g/1.png (in the way); /g/2.png (in the way); and 997 more"
        );
        assert!(!words.contains("/g/3.png"));
        assert_eq!(
            skipped_words(&many[..2]),
            "/g/0.png (in the way); /g/1.png (in the way)"
        );
        assert_eq!(skipped_words(&[]), "");
    }

    fn step(moves: &[(&str, &str)]) -> BTreeMap<PathBuf, PathBuf> {
        moves
            .iter()
            .map(|(from, to)| (PathBuf::from(from), PathBuf::from(to)))
            .collect()
    }

    #[test]
    fn a_ring_through_a_temporary_name_follows_to_where_each_game_ended() {
        let two = compose_moves([
            step(&[("A", "A.tmp")]),
            step(&[("B", "A")]),
            step(&[("A.tmp", "B")]),
        ]);
        assert_eq!(two, step(&[("A", "B"), ("B", "A")]));
        let three = compose_moves([
            step(&[("A", "T")]),
            step(&[("C", "A")]),
            step(&[("B", "C")]),
            step(&[("T", "B")]),
        ]);
        assert_eq!(three, step(&[("A", "B"), ("B", "C"), ("C", "A")]));
        assert!(three.values().all(|to| to != Path::new("T")));
        let undone = compose_moves([step(&[("B", "A.tmp")]), step(&[("A", "B")])]);
        assert_eq!(undone, step(&[("B", "A.tmp"), ("A", "B")]));
    }

    use crate::dat::rename_apply::model::{
        ObjectIdentity, ObjectKind, TransactionEntry, TransactionOperation, TransactionState,
    };

    fn entry(from: &Path, to: &Path, state: EntryState) -> TransactionEntry {
        TransactionEntry {
            source_path: from.to_path_buf(),
            destination_path: to.to_path_buf(),
            original_basename: "a".into(),
            proposed_basename: "b".into(),
            identity: ObjectIdentity {
                size_bytes: 1,
                modified_unix: 0,
                kind: ObjectKind::RegularFile,
                ino: 1,
                dev: 1,
                freshness: None,
            },
            operation: TransactionOperation::RenameMove,
            preflight_passed: true,
            preflight_failures: Vec::new(),
            state,
            failure_reason: None,
            applied_at_unix: None,
            rolled_back_at_unix: None,
            unknown: Default::default(),
        }
    }

    fn transaction(entries: Vec<TransactionEntry>) -> RenameTransaction {
        RenameTransaction {
            transaction_id: "t".into(),
            plan_generation: 1,
            classifier_version: None,
            created_at_unix: 0,
            source_scan_root: String::new(),
            state: TransactionState::Applied,
            entries,
            created_directories: Vec::new(),
            recovery_resolution: None,
            recovery_resolved_at_unix: None,
            unknown: Default::default(),
        }
    }

    /// Codex P2 on #669: an Undo that first failed (the old path was
    /// occupied) and then succeeded on retry still points playlists back.
    /// An entry already rolled back before this Undo, or never applied, is
    /// not this Undo's to follow.
    #[test]
    fn a_retried_undo_after_a_failed_one_points_playlists_back() {
        let temp = tempfile::tempdir().unwrap();
        let path = |name: &str| temp.path().join(name);
        for name in ["retried-old", "earlier-old", "skipped-old"] {
            std::fs::write(path(name), b"x").unwrap();
        }
        let before = transaction(vec![
            entry(
                &path("retried-old"),
                &path("retried-new"),
                EntryState::RollbackFailed,
            ),
            entry(
                &path("earlier-old"),
                &path("earlier-new"),
                EntryState::RolledBack,
            ),
            entry(
                &path("skipped-old"),
                &path("skipped-new"),
                EntryState::Skipped,
            ),
        ]);
        let after = transaction(vec![
            entry(
                &path("retried-old"),
                &path("retried-new"),
                EntryState::RolledBack,
            ),
            entry(
                &path("earlier-old"),
                &path("earlier-new"),
                EntryState::RolledBack,
            ),
            entry(
                &path("skipped-old"),
                &path("skipped-new"),
                EntryState::RolledBack,
            ),
        ]);
        let back = undone_moves(&before, &after);
        assert_eq!(
            back,
            BTreeMap::from([(path("retried-new"), path("retried-old"))])
        );
    }
}

/// Whether `backup` is where and how EmuWiz names the copy it keeps beside
/// `list`: the record's paths are data, never trusted to point anywhere.
fn is_kept_copy(list: &Path, backup: &Path) -> bool {
    let (Some(name), Some(copy)) = (list.file_name(), backup.file_name()) else {
        return false;
    };
    backup.parent() == list.parent()
        && copy
            .to_string_lossy()
            .starts_with(&format!("{}.emuwiz-before-", name.to_string_lossy()))
}

/// A copy EmuWiz kept of a game list or playlist before a rename changed it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListBackup {
    pub backup: PathBuf,
    /// The list it is a copy of.
    pub list: PathBuf,
    pub history_id: String,
    pub size: u64,
    pub modified_unix: i64,
    /// Its rename is not fully undone, so Undo may still need this copy.
    pub needed_for_undo: bool,
}

/// Whether the kept copy recorded under `id` is still needed for Undo. A
/// multi-batch rename keeps one copy of each list, recorded under its first
/// step, so it stays needed while any step of the same group is not undone,
/// not only that first step. A journal that cannot be found is never proof.
fn copy_needed(id: &str, journals: &[RenameTransaction]) -> bool {
    use crate::dat::rename_apply::model::TransactionState::RolledBack;
    let Some(own) = journals.iter().find(|t| t.transaction_id == id) else {
        return true;
    };
    if own.state != RolledBack {
        return true;
    }
    let Some(group) = super::game_rename::rename_group_of(own) else {
        return false;
    };
    journals.iter().any(|other| {
        other.state != RolledBack
            && super::game_rename::rename_group_of(other).is_some_and(|g| g.id == group.id)
    })
}

/// Every kept copy of a list made by a recorded rename, newest first. Read
/// only. A copy is "needed for Undo" until its rename is fully undone (or no
/// longer in History).
pub fn list_backups(journal_dir: &Path) -> Vec<ListBackup> {
    use std::os::unix::fs::MetadataExt;
    let folder = record_folder(journal_dir);
    let Ok(entries) = std::fs::read_dir(&folder) else {
        return Vec::new();
    };
    let (journals, _) = crate::dat::rename_apply::journal::list_journals(journal_dir);
    let pending = pending_follows(journal_dir);
    let mut out = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().is_none_or(|x| x != "json") {
            continue;
        }
        let Some(id) = path
            .file_stem()
            .and_then(|s| s.to_str())
            .map(str::to_string)
        else {
            continue;
        };
        let Ok(Some(record)) = load_record(&folder, &id) else {
            continue;
        };
        // Needed unless its rename is fully undone with nothing left to
        // follow. A journal that cannot be found or read is never proof.
        let needed = pending.contains(&id) || copy_needed(&id, &journals);
        for event in record.events {
            if !matches!(
                event.target,
                Target::RomGamelist | Target::EsDe | Target::RetroArch
            ) {
                continue;
            }
            for (list, backup) in event.rewritten {
                let Ok(meta) = std::fs::symlink_metadata(&backup) else {
                    continue;
                };
                if meta.file_type().is_file()
                    && is_kept_copy(&list, &backup)
                    && seen.insert(backup.clone())
                {
                    out.push(ListBackup {
                        size: meta.len(),
                        modified_unix: meta.mtime(),
                        backup,
                        list,
                        history_id: id.clone(),
                        needed_for_undo: needed,
                    });
                }
            }
        }
    }
    out.sort_by(|a, b| {
        b.modified_unix
            .cmp(&a.modified_unix)
            .then(a.backup.cmp(&b.backup))
    });
    out
}

/// Deletes one kept list copy: only one that [`list_backups`] lists, that
/// Undo no longer needs, and only when `typed_name` is exactly its file name.
pub fn delete_list_backup(
    journal_dir: &Path,
    backup: &Path,
    typed_name: &str,
) -> Result<(), String> {
    let all = list_backups(journal_dir);
    let Some(found) = all.iter().find(|b| b.backup == backup) else {
        return Err("That file is not a copy EmuWiz kept for a rename.".into());
    };
    if !is_kept_copy(&found.list, &found.backup) {
        return Err("That file is not where EmuWiz keeps its copies, so it was kept.".into());
    }
    if found.needed_for_undo {
        return Err("Undo for that rename may still need this copy, so it was kept.".into());
    }
    if backup.file_name().map(|n| n.to_string_lossy()) != Some(typed_name.into()) {
        return Err("The name did not match, so nothing was deleted.".into());
    }
    std::fs::remove_file(backup).map_err(|e| format!("could not delete it: {e}"))
}

#[cfg(test)]
mod list_backup_tests {
    use super::*;

    #[test]
    fn only_a_copy_beside_its_list_with_the_expected_name_is_one() {
        let list = Path::new("/g/acorn/gamelist.xml");
        assert!(is_kept_copy(
            list,
            Path::new("/g/acorn/gamelist.xml.emuwiz-before-17")
        ));
        assert!(!is_kept_copy(list, Path::new("/etc/passwd")));
        assert!(!is_kept_copy(
            list,
            Path::new("/g/other/gamelist.xml.emuwiz-before-17")
        ));
        assert!(!is_kept_copy(list, Path::new("/g/acorn/notes.txt")));
    }

    fn record(journal: &Path, id: &str, list: &Path, backup: &Path) {
        let folder = record_folder(journal);
        std::fs::create_dir_all(&folder).unwrap();
        let event = PlaylistEvent {
            target: Target::RomGamelist,
            kind: FollowKind::Follow,
            at_unix: 1,
            moves: Vec::new(),
            retroarch_running: false,
            items: 1,
            rewritten: vec![(list.to_path_buf(), backup.to_path_buf())],
            skipped: Vec::new(),
            planned: false,
            identities: Vec::new(),
            moved_entries: Vec::new(),
            romm: Vec::new(),
            tag_steps: Vec::new(),
        };
        append_event(&folder, id, &event).unwrap();
    }

    #[test]
    fn a_copy_is_needed_when_its_journal_cannot_be_found() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        std::fs::create_dir_all(&journal).unwrap();
        let list = dir.path().join("gamelist.xml");
        let backup = dir.path().join("gamelist.xml.emuwiz-before-1");
        std::fs::write(&backup, b"old").unwrap();
        record(&journal, "gone", &list, &backup);
        let found = list_backups(&journal);
        assert_eq!(found.len(), 1);
        assert!(found[0].needed_for_undo, "no journal is never proof");
        let refused = delete_list_backup(&journal, &backup, "gamelist.xml.emuwiz-before-1");
        assert!(refused.is_err() && backup.exists());
    }

    #[test]
    fn a_record_pointing_outside_its_folder_is_never_listed_or_deleted() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        std::fs::create_dir_all(&journal).unwrap();
        let list = dir.path().join("gamelist.xml");
        let stranger = dir.path().join("precious.txt");
        std::fs::write(&stranger, b"keep").unwrap();
        record(&journal, "evil", &list, &stranger);
        assert!(list_backups(&journal).is_empty());
        assert!(delete_list_backup(&journal, &stranger, "precious.txt").is_err());
        assert!(stranger.exists());
    }

    fn step(
        root: &Path,
        id: &str,
        group: &str,
        n: usize,
        state: crate::dat::rename_apply::model::TransactionState,
    ) -> RenameTransaction {
        use crate::dat::rename_apply::model::{EntryState, TransactionEntry, TransactionOperation};
        let source = root.join(format!("{id}.bin"));
        std::fs::write(&source, id).unwrap();
        let mut entry = TransactionEntry {
            identity: crate::dat::rename_apply::identity::capture_identity(&source).unwrap(),
            original_basename: format!("{id}.bin"),
            proposed_basename: format!("{id}-new.bin"),
            destination_path: root.join(format!("{id}-new.bin")),
            source_path: source,
            operation: TransactionOperation::RenameMove,
            preflight_passed: false,
            preflight_failures: Vec::new(),
            state: EntryState::Planned,
            failure_reason: None,
            applied_at_unix: None,
            rolled_back_at_unix: None,
            unknown: Default::default(),
        };
        let marker = super::super::game_rename::RenameGroup {
            id: group.into(),
            step: n,
            of: 3,
            games: 3,
            parent: None,
        };
        entry.unknown.insert(
            super::super::game_rename::RENAME_GROUP_KEY.into(),
            serde_json::to_value(marker).unwrap(),
        );
        RenameTransaction {
            transaction_id: id.into(),
            plan_generation: 1,
            classifier_version: None,
            created_at_unix: n as u64,
            source_scan_root: root.to_string_lossy().into_owned(),
            state,
            entries: vec![entry],
            created_directories: Vec::new(),
            recovery_resolution: None,
            recovery_resolved_at_unix: None,
            unknown: Default::default(),
        }
    }

    /// The one pre-rename list copy of a multi-batch rename is recorded under
    /// its first step. Undoing only that step must not make it deletable
    /// while later steps are still applied.
    #[test]
    fn the_shared_copy_stays_needed_while_any_step_of_its_rename_is_not_undone() {
        use crate::dat::rename_apply::model::TransactionState::{Applied, RolledBack};
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let journals = vec![
            step(root, "one", "g", 1, RolledBack),
            step(root, "two", "g", 2, Applied),
            step(root, "other", "h", 1, RolledBack),
        ];
        assert!(copy_needed("one", &journals), "step 2 is still applied");
        assert!(
            !copy_needed("other", &journals),
            "a finished, separate rename"
        );
        let all_back = vec![
            step(root, "one", "g", 1, RolledBack),
            step(root, "two", "g", 2, RolledBack),
        ];
        assert!(!copy_needed("one", &all_back));
        assert!(copy_needed("missing", &journals));
    }

    /// A follow in this process holds the turn (the start-up catch-up, say):
    /// a confirm on the window thread waits only as long as for another
    /// process, then gives up and leaves the follow marked for later.
    #[test]
    fn a_follow_held_in_this_process_is_waited_for_only_up_to_the_limit() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let (held, release) = (
            std::sync::Arc::new(std::sync::Barrier::new(2)),
            std::sync::mpsc::channel::<()>(),
        );
        let (release_tx, release_rx) = release;
        let holder = {
            let held = held.clone();
            std::thread::spawn(move || {
                let _theirs = FOLLOWING.lock().unwrap_or_else(|p| p.into_inner());
                held.wait();
                let _ = release_rx.recv();
            })
        };
        held.wait();
        let started = std::time::Instant::now();
        let short = std::time::Duration::from_millis(300);
        assert!(follow_turn_within(&journal, short).is_none());
        assert!(started.elapsed() < std::time::Duration::from_secs(3));
        // Through the callers' path every History id is marked for later.
        let turn = {
            let turn = follow_turn_within(&journal, short);
            if turn.is_none() {
                mark_follow_pending(&journal, "waiting-id");
            }
            turn
        };
        assert!(turn.is_none());
        assert_eq!(pending_follow_count(&journal), 1);
        release_tx.send(()).unwrap();
        holder.join().unwrap();
        // FOLLOWING is shared with every other test in this process, any of
        // which may be following right now: free again, within a long limit.
        assert!(
            follow_turn_within(&journal, std::time::Duration::from_secs(30)).is_some(),
            "free again"
        );
    }

    /// A follow in another process holds the turn: this one waits, then gives
    /// up without touching anything (the pending marker stays for later).
    #[test]
    fn a_follow_waits_for_another_process_and_gives_up_without_touching_anything() {
        use std::os::fd::AsRawFd;
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("journal");
        let folder = record_folder(&journal);
        std::fs::create_dir_all(&folder).unwrap();
        let other = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(folder.join(".follow.lock"))
            .unwrap();
        // Another open file description, as another process would hold.
        assert_eq!(unsafe { libc::flock(other.as_raw_fd(), libc::LOCK_EX) }, 0);
        let _mine = FOLLOWING.lock().unwrap_or_else(|p| p.into_inner());
        drop(_mine);
        let short = std::time::Duration::from_millis(300);
        assert!(follow_turn_within(&journal, short).is_none());
        drop(other);
        assert!(follow_turn_within(&journal, short).is_some());
    }
}

#[cfg(test)]
mod account_tests {
    use super::*;

    fn pictures(kind: FollowKind, moves: &[(&str, &str, u64)]) -> PlaylistEvent {
        PlaylistEvent {
            target: Target::RomMedia,
            kind,
            at_unix: 0,
            moves: Vec::new(),
            retroarch_running: false,
            items: moves.len(),
            rewritten: moves
                .iter()
                .map(|(from, to, _)| (PathBuf::from(from), PathBuf::from(to)))
                .collect(),
            skipped: Vec::new(),
            planned: false,
            identities: moves.iter().map(|(_, _, inode)| (1, *inode, 5)).collect(),
            moved_entries: Vec::new(),
            romm: Vec::new(),
            tag_steps: Vec::new(),
        }
    }

    #[test]
    fn a_picture_moved_by_way_of_a_temporary_name_is_counted_once() {
        let events = [
            pictures(FollowKind::Follow, &[("a", "t", 1), ("b", "a", 2)]),
            pictures(FollowKind::Follow, &[("t", "b", 1)]),
        ];
        let said = summarise(&events, &[]).unwrap();
        assert!(
            said.contains("Followed: 2 artwork or manual file(s)"),
            "{said}"
        );
    }

    #[test]
    fn lists_left_for_later_are_still_said_in_the_account() {
        let said = summarise(&[], &[HOME_LISTS_WAIT.to_string()]).unwrap();
        assert_eq!(said, HOME_LISTS_WAIT);
    }
}
