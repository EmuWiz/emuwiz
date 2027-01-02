//! "Rename by rule" on the Rename Games page: find-and-replace, a template or
//! a tidy-up of the current names for the games in scope. It needs no
//! verified catalogue identity and no master ROM root. Each row is the
//! one-game rename's own preview (journal, saves, library rebinding, Undo in
//! History), computed on a worker; nothing is read or changed on the GUI
//! thread, and nothing changes until the person confirms.
use std::sync::mpsc::{Receiver, TryRecvError};

use archivefs_core::dat::rom_organisation::game_rename::{DETAILS_MARK, RetroArchSaveLocations};
use archivefs_core::dat::rom_organisation::name_sources::{
    CandidateName, NAME_UNCHANGED, NameSource, PreviewControl, RuleGame, RuleRow,
    apply_by_rule_detailed, recheck_rule_candidate, rule_previews,
};
use eframe::egui;

use super::App;
use crate::rom_organisation_page::scope::OrganisationScope;
use crate::ui::page_kit;

/// Games applied per transaction. A smaller batch is one transaction and one
/// History entry; a larger one is applied in whole batches so progress and
/// Cancel work between them, and one Undo puts every batch back.
pub const APPLY_CHUNK: usize = 250;

/// The result of a game whose batch the person stopped before it began.
const NOT_STARTED: &str = "Not started: the rename stopped before it; it keeps its old name.";
/// A 7z or RAR found at Apply (by name or content): never renamed.
const KEPT_NAME: &str = "Kept its file name.";
/// The result of a kept game carries its reason after this marker, read once
/// in the worker: the window never opens a file to say why.
const KEPT_MARK: &str = "\u{1f}kept:";
/// Why a 7z or RAR was left out when the library could not be read for it.
const ARCHIVE_NOT_CHECKED: &str =
    "EmuWiz could not check it just now, so nothing about it was changed; try again";
/// A game its step renamed before the step stopped part-way (the step's
/// account follows the marker, said once).
const PART_RENAMED: &str = "\u{1f}part-renamed:";
/// How the start notice about an interrupted rename ends: it is cleared by
/// this once nothing is left to undo.
const INTERRUPTED_NOTICE_TAIL: &str =
    "Open Rename Games to finish or undo it, or look at it in History.";
/// A part that stopped as a whole: its one account is told once, never once
/// per game.
const PART_STOPPED: &str = "\u{1f}part-stopped:";
/// A game its step never reached before it stopped part-way: old name.
const NOT_REACHED: &str = "Not reached: the rename stopped part-way; it keeps its old name.";

/// The journalled transactions of `ids`, as they are now.
fn journals_of(
    journal_dir: &std::path::Path,
    ids: &[String],
) -> Vec<archivefs_core::dat::rename_apply::RenameTransaction> {
    let (all, _) = archivefs_core::dat::rename_apply::journal::list_journals(journal_dir);
    all.into_iter()
        .filter(|transaction| ids.contains(&transaction.transaction_id))
        .collect()
}

/// RetroArch playlists, gamelists, artwork and manuals follow the games that
/// were renamed. Never part of the rename: a failure is only reported.
///
/// A rename in many batches follows the artwork batch by batch (so a stop
/// part way leaves no finished batch without its artwork) and every game list
/// once at the end, over all the batches: [`follow::FollowStage`].
fn follow_renamed(
    journal_dir: &std::path::Path,
    ids: &[&str],
    stage: archivefs_core::dat::rom_organisation::playlist_follow::FollowStage,
) -> Option<String> {
    follow_renamed_except(journal_dir, ids, stage, None)
}

/// [`follow_renamed`], leaving alone the pictures `hold` names.
fn follow_renamed_except(
    journal_dir: &std::path::Path,
    ids: &[&str],
    stage: archivefs_core::dat::rom_organisation::playlist_follow::FollowStage,
    hold: Option<&archivefs_core::dat::rom_organisation::swap_groups::PictureHold>,
) -> Option<String> {
    use archivefs_core::dat::rom_organisation::playlist_follow as follow;
    let owned: Vec<String> = ids.iter().map(|id| id.to_string()).collect();
    let moves = journals_of(journal_dir, &owned)
        .iter()
        .flat_map(follow::applied_moves)
        .filter(|(from, to)| hold.is_none_or(|hold| !hold.holds(from, to)))
        .collect();
    let home = (!cfg!(test)).then(follow::home_folder).flatten();
    follow::follow_in_home_stage(
        stage,
        home.as_deref(),
        journal_dir,
        ids,
        follow::FollowKind::Follow,
        &moves,
    )
}

/// "N kept their file name: <why>": the reason was read once, in the worker,
/// and travels with the result (a 7z or RAR, or a file that could not be read
/// right now).
fn kept_files_line(kept: &[(std::path::PathBuf, String)]) -> String {
    let mut reasons: Vec<&str> = kept
        .iter()
        .map(|(_, reason)| reason.as_str())
        .filter(|reason| !reason.is_empty())
        .collect();
    reasons.sort_unstable();
    reasons.dedup();
    let why = match reasons.as_slice() {
        [one] => format!(": {one}"),
        [] => String::new(),
        many => format!(". Why: {}", many.join("; ")),
    };
    format!("{} kept their file name{why}.", kept.len())
}

/// The result text with the "N kept their file name" line: appended, never
/// replacing what was said about failures or games not started. Only when
/// nothing else is to be said does it stand alone.
fn with_kept_line(
    message: String,
    kept: &[(std::path::PathBuf, String)],
    nothing_else: bool,
) -> String {
    let line = kept_files_line(kept);
    if nothing_else {
        format!("{line} Nothing was renamed.")
    } else {
        archivefs_core::dat::rom_organisation::game_rename::summaries_first(&[message, line])
    }
}

/// What the person is told when an Apply ends: files, games, saves and sheet
/// texts counted truthfully; a deliberate stop reads as a stop (never as a
/// failure); real failures are summarised, not listed in full.
fn apply_message(
    done: &archivefs_core::dat::rom_organisation::game_rename::RenameCounts,
    not_started_games: usize,
    not_started_files: usize,
    failed: &[String],
) -> String {
    let plural =
        |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut text = format!(
        "Renamed {} ({}",
        plural(done.games, "game", "games"),
        plural(done.files(), "file", "files")
    );
    if done.saves > 0 {
        text.push_str(&format!(
            ", {} among them",
            plural(done.saves, "save", "saves")
        ));
    }
    if done.sheets > 0 {
        text.push_str(&format!(
            "; {} rewritten to match",
            plural(
                done.sheets,
                "playlist or cue text",
                "playlist and cue texts"
            )
        ));
    }
    text.push_str(").");
    if not_started_games > 0 {
        text = format!(
            "Stopped after {}; {} ({}) {} not started and {} unchanged.",
            plural(done.files(), "file", "files"),
            plural(not_started_games, "game", "games"),
            plural(not_started_files, "file", "files"),
            if not_started_games == 1 {
                "was"
            } else {
                "were"
            },
            if not_started_games == 1 { "is" } else { "are" },
        );
    }
    if !failed.is_empty() {
        let shown: Vec<&str> = failed.iter().take(3).map(String::as_str).collect();
        // Each game's sentence first; their technical details gathered last.
        let joined = archivefs_core::dat::rom_organisation::game_rename::summaries_first(&shown);
        let (said, details) = match joined.split_once(DETAILS_MARK) {
            Some((said, details)) => (said, Some(details)),
            None => (joined.as_str(), None),
        };
        text.push_str(&format!(
            " {} could not be renamed: {}{}",
            plural(failed.len(), "game", "games"),
            said,
            if failed.len() > shown.len() {
                format!(" (and {} more)", failed.len() - shown.len())
            } else {
                String::new()
            }
        ));
        if let Some(details) = details {
            text.push_str(DETAILS_MARK);
            text.push_str(details);
        }
    } else if done.games > 0 {
        text.push_str(" The Undo button on this page puts them all back.");
    }
    text
}

/// The steps of one Apply, run on the worker (a test runs it on its own
/// thread). Cancel is honoured between whole steps; a step left part-way, or
/// stopped because another EmuWiz program kept the writer gate closed, ends
/// the run: every later game is "not started".
#[allow(clippy::too_many_arguments)]
pub(super) fn apply_steps(
    db: &archivefs_core::Database,
    rows: &[RuleRow],
    keep_title: bool,
    chunk: usize,
    journal: &std::path::Path,
    saves: &archivefs_core::dat::rom_organisation::game_rename::RetroArchSaveLocations,
    control: &PreviewControl,
    followed: &std::sync::OnceLock<String>,
) -> Vec<(std::path::PathBuf, Result<String, String>)> {
    use archivefs_core::dat::rom_organisation::bulk_request::{BulkRequest, new_request_id};
    // The person pressed Apply on the preview shown: the
    // approval is for exactly those previews.
    let previews = rule_previews(rows, keep_title);
    // Games that trade names with others are renamed first, all together; the
    // rest is the request.
    let (swaps, previews): (Vec<_>, Vec<_>) = previews
        .into_iter()
        .partition(|preview| preview.swap.is_some());
    if previews.is_empty() {
        let operation = new_request_id();
        let _running =
            match archivefs_core::dat::rename_apply::mark_transaction_live(journal, &operation) {
                Ok(guard) => guard,
                Err(why) => {
                    return swaps
                        .iter()
                        .map(|preview| {
                            (preview.source.clone(), Err(format!("{PART_STOPPED}{why}")))
                        })
                        .collect();
                }
            };
        let earlier = apply_swaps(db, &swaps, &[], chunk, journal, saves, control, &operation);
        if let Some(text) = followed_account(journal, &earlier, &earlier.done, &earlier.lines, 1) {
            let _ = followed.set(text);
        }
        return earlier.done;
    }
    let request = BulkRequest::new(new_request_id(), &previews);
    let refused = |why: String| {
        previews
            .iter()
            .map(|preview| (preview.source.clone(), Err(format!("{PART_STOPPED}{why}"))))
            .collect()
    };
    // The whole request is on record before the first file moves, so a run
    // that stops anywhere can be finished later.
    if let Err(why) = request.save(journal) {
        return refused(format!(
            "The rename was not started, because EmuWiz could not write down what it was going to do. Check that the drive with your EmuWiz data has room and is connected. Nothing was changed. Technical details: {why}"
        ));
    }
    let _running =
        match archivefs_core::dat::rename_apply::mark_transaction_live(journal, &request.id) {
            Ok(guard) => guard,
            Err(why) => return refused(why),
        };
    let earlier = apply_swaps(
        db,
        &swaps,
        &previews,
        chunk,
        journal,
        saves,
        control,
        &request.id,
    );
    let run = Run {
        id: request.id,
        parts_before: 0,
        games: previews.len(),
        with_swaps: !swaps.is_empty(),
    };
    apply_parts(
        db, previews, &run, chunk, journal, saves, control, followed, earlier,
    )
}

/// What an earlier part of a run already did: the games' results and what
/// following them beside the games said.
#[derive(Default)]
pub(super) struct Earlier {
    done: Vec<(std::path::PathBuf, Result<String, String>)>,
    lines: Vec<String>,
    /// Every journal of the games that trade names: a game's result names only
    /// the one that finished it.
    swap_ids: Vec<String>,
    /// Pictures deliberately left where they were, to be said.
    held: Option<String>,
}

/// Said after an Apply that left pictures alone: never silently.
fn held_pictures_line(
    hold: &archivefs_core::dat::rom_organisation::swap_groups::PictureHold,
) -> Option<String> {
    let titles = hold.titles();
    if titles.is_empty() {
        return None;
    }
    let shown: Vec<&str> = titles.iter().take(3).copied().collect();
    Some(format!(
        "{} game{} share{} their name with another game file (another format of the same title). Their artwork and manuals were not moved and may now show for another version of the same title: {}{}. Nothing was deleted.",
        titles.len(),
        if titles.len() == 1 { "" } else { "s" },
        if titles.len() == 1 { "s" } else { "" },
        shown.join(", "),
        if titles.len() > shown.len() {
            format!(" and {} more", titles.len() - shown.len())
        } else {
            String::new()
        }
    ))
}

/// The games that trade names, renamed together (see
/// [`archivefs_core::dat::rom_organisation::swap_groups`]); their artwork
/// follows after each batch, the lists beside them once at the end by where
/// each game ended up.
#[allow(clippy::too_many_arguments)]
fn apply_swaps(
    db: &archivefs_core::Database,
    swaps: &[archivefs_core::dat::rom_organisation::game_rename::GameRenamePreview],
    others: &[archivefs_core::dat::rom_organisation::game_rename::GameRenamePreview],
    chunk: usize,
    journal: &std::path::Path,
    saves: &archivefs_core::dat::rom_organisation::game_rename::RetroArchSaveLocations,
    control: &PreviewControl,
    parent: &str,
) -> Earlier {
    use archivefs_core::dat::rom_organisation::playlist_follow as follow;
    if swaps.is_empty() {
        return Earlier::default();
    }
    let refs: Vec<_> = swaps.iter().collect();
    let hold = archivefs_core::dat::rom_organisation::swap_groups::PictureHold::of(swaps, others);
    let mut lines = Vec::new();
    control.steps.store(1, std::sync::atomic::Ordering::Relaxed);
    let applied = archivefs_core::dat::rom_organisation::swap_groups::apply_rings(
        &refs,
        db,
        journal,
        saves,
        chunk,
        &control.cancel,
        archivefs_core::dat::rom_organisation::swap_groups::Hooks {
            parent,
            after_batch: &mut |id| {
                if let Some(line) =
                    follow_renamed_except(journal, &[id], follow::FollowStage::Artwork, Some(&hold))
                {
                    lines.push(line);
                }
            },
            progress: &mut |now| {
                use archivefs_core::dat::rom_organisation::swap_groups::Stage;
                use std::sync::atomic::Ordering::Relaxed;
                control.swaps_began.get_or_init(std::time::Instant::now);
                control.steps.store(now.of, Relaxed);
                control.step.store(now.step, Relaxed);
                control.block_end.store(now.block_end, Relaxed);
                control.renamed_now.store(now.games_done, Relaxed);
                control.step_moves.store(now.moves, Relaxed);
                control.step_checked.store(now.checked, Relaxed);
                if let Ok(mut moved) = control.step_moved.lock() {
                    *moved = now.moved.clone();
                }
                // Told once per game while they are checked: their list is the
                // same then.
                if now.checked == 0 || now.stage != Stage::Preparing {
                    control.set_at_work(now.games);
                }
                control.phase.store(
                    match now.stage {
                        Stage::Preparing => 1,
                        Stage::Parking => 2,
                        Stage::Renaming => 3,
                        Stage::Updating => 4,
                    },
                    Relaxed,
                );
            },
        },
    );
    control.phase.store(0, std::sync::atomic::Ordering::Relaxed);
    control.set_at_work(&[]);
    if !applied.net_moves.is_empty() {
        let ids: Vec<&str> = applied.ids.iter().map(String::as_str).collect();
        let home = (!cfg!(test)).then(follow::home_folder).flatten();
        if let Some(line) = follow::follow_in_home_stage(
            follow::FollowStage::Lists,
            home.as_deref(),
            journal,
            &ids,
            follow::FollowKind::Follow,
            &applied.net_moves,
        ) {
            lines.push(line);
        }
    }
    Earlier {
        done: applied.results,
        lines,
        swap_ids: applied.ids,
        held: held_pictures_line(&hold),
    }
}

/// What followed the renamed games, as one account. A single ordinary batch
/// says its own line; several batches, or games that trade names, are counted
/// together from their History records, as their Undo is.
fn followed_account(
    journal: &std::path::Path,
    earlier: &Earlier,
    done: &[(std::path::PathBuf, Result<String, String>)],
    lines: &[String],
    steps: usize,
) -> Option<String> {
    use archivefs_core::dat::rom_organisation::playlist_follow as follow;
    let account = match lines {
        [line] if steps == 1 && earlier.swap_ids.is_empty() => Some(line.clone()),
        _ => {
            let mut ids: Vec<&String> = done
                .iter()
                .filter_map(|(_, result)| result.as_ref().ok())
                .chain(&earlier.swap_ids)
                .collect();
            ids.sort();
            ids.dedup();
            let events: Vec<_> = ids
                .iter()
                .flat_map(|id| follow::events_of(journal, id))
                .collect();
            let ids: Vec<&str> = ids.into_iter().map(String::as_str).collect();
            let said: Vec<String> = follow::summarise(&events, lines)
                .into_iter()
                .chain(
                    archivefs_core::dat::rom_organisation::by_name_follow::account(journal, &ids),
                )
                .collect();
            (!said.is_empty()).then(|| said.join(" "))
        }
    };
    let said: Vec<String> = earlier.held.clone().into_iter().chain(account).collect();
    (!said.is_empty())
        .then(|| archivefs_core::dat::rom_organisation::game_rename::summaries_first(&said))
}

/// Which request the parts of a run belong to.
struct Run {
    id: String,
    /// Parts it already has: the new ones are numbered on from them.
    parts_before: usize,
    /// Games in the whole request.
    games: usize,
    /// Set when games that trade names were renamed in the same Apply: the
    /// parts then name the operation, so one Undo covers both.
    with_swaps: bool,
}

/// The parts of one run, new or taken up again. The caller holds the request.
#[allow(clippy::too_many_arguments)]
fn apply_parts(
    db: &archivefs_core::Database,
    previews: Vec<archivefs_core::dat::rom_organisation::game_rename::GameRenamePreview>,
    run: &Run,
    chunk: usize,
    journal: &std::path::Path,
    saves: &archivefs_core::dat::rom_organisation::game_rename::RetroArchSaveLocations,
    control: &PreviewControl,
    followed: &std::sync::OnceLock<String>,
    earlier: Earlier,
) -> Vec<(std::path::PathBuf, Result<String, String>)> {
    use archivefs_core::dat::rom_organisation::game_rename::{ApprovalSurface, approve_preview};
    use archivefs_core::dat::rom_organisation::playlist_follow as follow;

    // A folder that stays as it is between two parts is listed once.
    let _listings = archivefs_core::dat::rom_organisation::game_rename::keep_operation_folders();
    let mut earlier = earlier;
    let mut done = std::mem::take(&mut earlier.done);
    done.reserve(previews.len());
    let mut applied = 0;
    let mut lines = std::mem::take(&mut earlier.lines);
    let mut followed_ids: Vec<String> = Vec::new();
    let steps = previews.len().div_ceil(chunk);
    control
        .steps
        .store(steps, std::sync::atomic::Ordering::Relaxed);
    // A step left part-way ends the run: nothing more is
    // started on top of names that are neither old nor new.
    let mut stopped_part_way = false;
    // Games renamed by the parts that finished; the part under way adds its
    // own as each record checkpoint is written.
    // Those that traded names in this same Apply stay counted.
    let mut renamed_before = if earlier.swap_ids.is_empty() {
        0
    } else {
        done.iter().filter(|(_, result)| result.is_ok()).count()
    };
    control
        .renamed_now
        .store(renamed_before, std::sync::atomic::Ordering::Relaxed);
    for (step, batch) in previews.chunks(chunk).enumerate() {
        control
            .step
            .store(step + 1, std::sync::atomic::Ordering::Relaxed);
        // Cancel is honoured only between whole batches,
        // never inside a transaction.
        if stopped_part_way || control.cancel.load(std::sync::atomic::Ordering::Relaxed) {
            for preview in batch {
                done.push((preview.source.clone(), Err(NOT_STARTED.to_string())));
            }
            continue;
        }
        control.set_at_work(&[batch[0].source.clone()]);
        // 7z and RAR archives keep their file names: named, never
        // counted as renamed, and the rest of the batch goes on.
        let (kept, batch): (Vec<_>, Vec<_>) = batch.iter().partition(|preview| {
            preview.name_policy() == archivefs_core::dat::rename_policy::NamePolicy::KeepsItsName
        });
        let mut keep =
            |preview: &archivefs_core::dat::rom_organisation::game_rename::GameRenamePreview,
             why: &str| {
                done.push((
                    preview.source.clone(),
                    Err(format!("{KEPT_NAME}{KEPT_MARK}{why}")),
                ));
            };
        for preview in &kept {
            let why = preview
                .keeps_its_name()
                .unwrap_or(archivefs_core::dat::rename_policy::KEEPS_ITS_NAME_WHY);
            keep(preview, why);
        }
        // Each remaining 7z or RAR is looked into now, so that one that may
        // not be renamed after all does not stop the others.
        let mounts = if batch.iter().any(|preview| preview.is_single_archive()) {
            archivefs_core::dat::archive_mounts::ArchiveMounts::load()
        } else {
            Default::default()
        };
        let batch: Vec<_> = batch
            .into_iter()
            .filter(
                |preview| match preview.archive_refusal(db, &mounts, &control.cancel) {
                    Ok(None) => true,
                    Ok(Some(why)) => {
                        keep(preview, why.why());
                        false
                    }
                    // Stopped: the rename itself says so.
                    Err(_) if control.cancel.load(std::sync::atomic::Ordering::Relaxed) => true,
                    // Only this game is left out; the others go on.
                    Err(error) => {
                        log::warn!("a 7z or RAR could not be checked before its rename: {error}");
                        keep(preview, ARCHIVE_NOT_CHECKED);
                        false
                    }
                },
            )
            .collect();
        if batch.is_empty() {
            continue;
        }
        let batch: Vec<_> = batch.into_iter().cloned().collect();
        let batch = batch.as_slice();
        let refs: Vec<_> = batch.iter().collect();
        let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
        // Every part carries its request; one part alone is shown and undone
        // as the single rename it is.
        let group = archivefs_core::dat::rom_organisation::game_rename::RenameGroup {
            id: run.id.clone(),
            step: run.parts_before + step + 1,
            of: run.parts_before + steps,
            games: run.games,
            parent: run.with_swaps.then(|| run.id.clone()),
        };
        let sources: std::collections::HashSet<std::path::PathBuf> =
            batch.iter().map(|preview| preview.source.clone()).collect();
        let live = control.renamed_now.clone();
        let at_work = control.at_work.clone();
        let before = renamed_before;
        let watch: archivefs_core::dat::rename_apply::gate_pause::RecordTold =
            std::sync::Arc::new(move |record| {
                let now = record
                    .entries
                    .iter()
                    .filter(|entry| {
                        entry.state == archivefs_core::dat::rename_apply::EntryState::Applied
                            && sources.contains(&entry.source_path)
                    })
                    .count();
                live.store(before + now, std::sync::atomic::Ordering::Relaxed);
                // One checkpoint covers several games, perhaps of more than
                // one system: all of them are being renamed until the next.
                // With none left the last ones stay named while their part
                // is finished.
                let under_way: Vec<_> = record
                    .entries
                    .iter()
                    .filter(|entry| {
                        entry.state == archivefs_core::dat::rename_apply::EntryState::Applying
                            && sources.contains(&entry.source_path)
                    })
                    .map(|entry| entry.source_path.clone())
                    .collect();
                if !under_way.is_empty()
                    && let Ok(mut at_work) = at_work.lock()
                {
                    *at_work = under_way;
                }
            });
        let detailed =
            archivefs_core::dat::rename_apply::gate_pause::watching_records(watch, || {
                apply_by_rule_detailed(
                    batch,
                    &approval,
                    db,
                    journal,
                    &std::sync::atomic::AtomicBool::new(false),
                    saves,
                    Some(&group),
                )
            });
        if detailed.is_ok() {
            renamed_before += batch.len();
            control
                .renamed_now
                .store(renamed_before, std::sync::atomic::Ordering::Relaxed);
        }
        applied += batch.len();
        control
            .done
            .store(applied, std::sync::atomic::Ordering::Relaxed);
        let result = detailed.clone().map_err(|stopped| stopped.message);
        match detailed {
            Err(archivefs_core::dat::rom_organisation::game_rename::BatchStopped {
                message,
                part_way: Some(part),
                ..
            }) => {
                stopped_part_way = true;
                for preview in batch {
                    let line = if part.renamed.contains(&preview.source) {
                        format!("{PART_RENAMED}{message}")
                    } else {
                        NOT_REACHED.to_string()
                    };
                    done.push((preview.source.clone(), Err(line)));
                }
            }
            Err(stopped) => {
                // The gate stayed closed: later steps would only wait and
                // stop the same way (review 2026-12-25 A1).
                stopped_part_way |= stopped.gate_closed;
                for preview in batch {
                    done.push((
                        preview.source.clone(),
                        Err(format!("{PART_STOPPED}{}", stopped.message)),
                    ));
                }
            }
            Ok(_) => {
                for preview in batch {
                    done.push((preview.source.clone(), result.clone()));
                }
            }
        }
        // Followed batch by batch, so closing the app part way
        // leaves no finished batch without its artwork.
        if let Ok(id) = &result {
            followed_ids.push(id.clone());
            let stage = if steps > 1 {
                follow::FollowStage::Artwork
            } else {
                follow::FollowStage::All
            };
            if let Some(line) = follow_renamed(journal, &[id], stage) {
                lines.push(line);
            }
        }
    }
    if steps > 1 && !followed_ids.is_empty() {
        let ids: Vec<&str> = followed_ids.iter().map(String::as_str).collect();
        if let Some(line) = follow_renamed(journal, &ids, follow::FollowStage::Lists) {
            lines.push(line);
        }
    }
    if let Some(text) = followed_account(journal, &earlier, &done, &lines, steps) {
        let _ = followed.set(text);
    }
    let kept: Vec<std::path::PathBuf> = done
        .iter()
        .filter(|(_, result)| result.as_ref().is_err_and(|why| why.starts_with(KEPT_NAME)))
        .map(|(path, _)| path.clone())
        .collect();
    archivefs_core::dat::rom_organisation::bulk_request::run_ended(journal, &run.id, &kept);
    done
}

/// What each game's rename changes, for the result message.
fn rename_counts<'a>(
    previews: impl Iterator<
        Item = &'a archivefs_core::dat::rom_organisation::game_rename::GameRenamePreview,
    >,
) -> std::collections::HashMap<
    std::path::PathBuf,
    archivefs_core::dat::rom_organisation::game_rename::RenameCounts,
> {
    previews
        .map(|preview| {
            (
                preview.source.clone(),
                archivefs_core::dat::rom_organisation::game_rename::RenameCounts {
                    games: 1,
                    disc_files: preview.disc_set.as_ref().map_or(0, |set| set.members.len()),
                    saves: preview.saves.len(),
                    sheets: preview
                        .disc_set
                        .as_ref()
                        .map_or(0, |set| set.rewrites.len()),
                    folders: usize::from(preview.folder.is_some()),
                    carried_on_undo: 0,
                },
            )
        })
        .collect()
}

/// What the preview worker sends the page.
pub(super) enum PreviewMsg {
    Rows(Vec<RuleRow>),
    /// What is installed for these games' systems, read on the worker (the
    /// read lists every installed catalogue: 4.7 s on the drawing thread the
    /// first time after a start).
    Needs(catalogue_route::Needs),
    /// The names saved for games their catalogues name differently, with
    /// what the person decided, read on the worker in one query.
    Names(name_choice::Saved),
    /// The games whose title EmuWiz set by itself, read on the worker.
    SetByItself(std::collections::HashSet<std::path::PathBuf>),
    Done,
}

fn fingerprint(state: &RuleState) -> u64 {
    use std::hash::{Hash, Hasher};
    let kept: Vec<RuleRow> = state
        .rows
        .iter()
        .filter(|row| state.in_this_rename(row))
        .cloned()
        .collect();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    format!("{:?}", rule_previews(&kept, state.keep_title)).hash(&mut hasher);
    hasher.finish()
}

/// The least height of the preview list: about three rows of detail, so the
/// list is never a one-row sliver; the page scrolls instead when the window is
/// short.
pub(super) const LIST_MIN_HEIGHT: f32 = 300.0;

/// Height for the preview list: what is left of the visible page below the
/// list's top, less the room the Rename button and the card's edge need, and
/// never less than [`LIST_MIN_HEIGHT`]. Pure, so it is testable.
pub(super) fn list_height(visible_bottom: f32, list_top: f32) -> f32 {
    let footer = page_kit::TARGET + 3.0 * page_kit::GAP;
    (visible_bottom - list_top - footer).max(LIST_MIN_HEIGHT)
}

/// Rows drawn per page of the preview (the preview itself has no cap).
pub(super) const PAGE_ROWS: usize = 100;

/// One game's outcome of an apply: its path and the History id or the reason.
type AppliedRow = (std::path::PathBuf, Result<String, String>);

#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub(super) enum RuleKind {
    FindReplace,
    Template,
    Cleanup,
    /// The verified catalogue name (the default: what Rename Games always did).
    #[default]
    Catalogue,
}

/// Which rows of the preview are listed. Drawing only: Apply always covers
/// every ready game that was not taken out, whatever is listed.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Default, Debug)]
pub(super) enum RowFilter {
    #[default]
    All,
    Ready,
    Review,
    LeftOut,
    /// Ready, with a name from a catalogue.
    Catalogue,
    /// Ready, with a name from a rule or typed.
    Yours,
    /// Has a name on offer to choose.
    Suggested,
    /// Has a suggested name that no catalogue verified.
    Guessed,
    /// A game that is read in place (a collection archive, a 7z or RAR) with a
    /// new library title ready: the file keeps its name.
    Titles,
    /// A better title is on offer or ready for it; its file name is another
    /// matter.
    BetterTitles,
    /// Also has a title on offer that EmuWiz does not use by itself.
    TitlesToCheck,
    /// Already named as the rule would name them.
    Unchanged,
    /// The file name stays: a verified game whose catalogue names no files, a
    /// 7z or RAR, or a game inside a collection archive.
    KeepsName,
    /// An arcade set: the emulator finds it by its file name, so the file
    /// name is fixed and only the title shown can change.
    ArcadeSet,
    /// Checked, and no catalogue gave it a name (missing files are never rows).
    NoMatch,
    /// Not checked against the catalogues yet.
    NotChecked,
    /// Checked before; its lists changed since, so it is checked again.
    CheckedBefore,
    /// A second copy of a game: its catalogue name is already the name of
    /// another copy beside it on the page. Nothing is renamed or merged.
    SecondCopy,
    /// No catalogue for its system is in use, so it cannot be checked.
    NeedsCatalogue,
    /// Its file changed since the check: it has to be verified again.
    FileChanged,
    /// Its storage cannot be reached now, by the collection's one count.
    OutOfReach,
    /// The storage is read-only here: the file cannot be renamed on disk.
    ReadOnlyHere,
    /// Not renamed for a reason of its own, said in its row.
    Other,
}

impl RowFilter {
    /// The pills that between them hold every game exactly once, in the
    /// order they are shown: their counts always add up to All.
    pub(super) const PARTS: [RowFilter; 15] = [
        RowFilter::Ready,
        RowFilter::Review,
        RowFilter::LeftOut,
        RowFilter::NotChecked,
        RowFilter::CheckedBefore,
        RowFilter::NoMatch,
        RowFilter::NeedsCatalogue,
        RowFilter::FileChanged,
        RowFilter::OutOfReach,
        RowFilter::ReadOnlyHere,
        RowFilter::KeepsName,
        RowFilter::ArcadeSet,
        RowFilter::SecondCopy,
        RowFilter::Unchanged,
        RowFilter::Other,
    ];
}

/// The one pill a game is counted under (owner 2027-01-01: "Never count one
/// game in multiple mutually exclusive identification categories", and a
/// system's games must all be accounted for). Every game gets exactly one.
pub(super) fn part_of(
    state: &RuleState,
    row: &RuleRow,
    unchanged_rows: &std::collections::HashMap<&std::path::Path, &str>,
) -> RowFilter {
    if row.preview.is_ok() {
        return if state.excluded.contains(&row.source) {
            RowFilter::LeftOut
        } else {
            RowFilter::Ready
        };
    }
    // Before the question for a decision: a second copy of a game leaves
    // nothing to decide, though its rename is refused like a real conflict.
    if is_extra_copy(row) || second_copy_in(unchanged_rows, row) {
        return RowFilter::SecondCopy;
    }
    if needs_decision(state, row) {
        return RowFilter::Review;
    }
    if arcade_set(row) {
        return RowFilter::ArcadeSet;
    }
    if unchanged(row) {
        return RowFilter::Unchanged;
    }
    match not_ready(state, row) {
        Some(NotReady::AwaitingFirstCheck) => RowFilter::NotChecked,
        Some(NotReady::CheckedBefore) => RowFilter::CheckedBefore,
        Some(NotReady::CheckedNoMatch) => RowFilter::NoMatch,
        Some(NotReady::NoSuitableCatalogue) => RowFilter::NeedsCatalogue,
        Some(NotReady::VerificationRequired) => RowFilter::FileChanged,
        Some(NotReady::OutOfReach) => RowFilter::OutOfReach,
        Some(NotReady::CannotRenameHere) => RowFilter::ReadOnlyHere,
        Some(NotReady::TitleOnly) => RowFilter::KeepsName,
        Some(NotReady::NeedsDecision) => RowFilter::Review,
        None if keeps_name(row) => RowFilter::KeepsName,
        None => RowFilter::Other,
    }
}

/// The catalogue name this row would take is already the file name of
/// another game on the page, which itself already has that name (needs no
/// change): a second copy of the same game, not a game to review.
/// The reasons the rows that cannot be renamed give, counted, for the log:
/// one line per reason (its first words, numbers and names left out), most
/// common first. Only counts and words of the program itself, never a path.
/// A reason as the log counts it: the words of the program, with every path
/// and number masked and a game's own name left out, so equal reasons count as
/// one. The planner's reason after "cannot be done:" is kept.
fn reason_key(why: &str) -> String {
    let cut = why
        .split(" Nothing was changed")
        .next()
        .unwrap_or(why)
        .split(" named ")
        .next()
        .unwrap_or(why)
        .split('(')
        .next()
        .unwrap_or(why);
    let words: Vec<String> = cut
        .split_whitespace()
        .map(|word| {
            if word.contains('/') {
                "<path>".to_string()
            } else {
                word.chars()
                    .map(|c| if c.is_ascii_digit() { '#' } else { c })
                    .collect()
            }
        })
        .collect();
    words.join(" ").chars().take(140).collect()
}

fn reasons_line(rows: &[RuleRow]) -> Vec<String> {
    let mut counts: std::collections::BTreeMap<String, usize> = std::collections::BTreeMap::new();
    for row in rows {
        if let Err(why) = &row.preview {
            let key = reason_key(why);
            *counts.entry(key).or_default() += 1;
        }
    }
    let mut counted: Vec<(String, usize)> = counts.into_iter().collect();
    counted.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
    counted
        .into_iter()
        .take(25)
        .map(|(why, n)| format!("{n} games cannot be renamed: {why}"))
        .collect()
}

#[cfg(test)]
mod reason_key_tests {
    use super::reason_key;

    #[test]
    fn the_planners_reason_is_kept_and_paths_and_names_are_not() {
        assert_eq!(
            reason_key(
                "This rename cannot be done: /home/u/games/zx/A.tap already exists. Nothing was changed."
            ),
            "This rename cannot be done: <path> already exists."
        );
        assert_eq!(
            reason_key(
                "Another game in this list would also be named Foo (1985).tap. Nothing was changed."
            ),
            "Another game in this list would also be"
        );
        assert_eq!(
            reason_key("Checked 12 games (2026-01-01)."),
            "Checked ## games"
        );
    }
}

#[cfg(test)]
pub(super) fn second_copy(state: &RuleState, row: &RuleRow) -> bool {
    let Some((dest, file)) = second_copy_destination(row) else {
        return false;
    };
    state
        .rows
        .iter()
        .any(|other| other.source == dest && other.current == file && unchanged(other))
}

/// The games that need no change, by place: what a second copy's destination
/// is looked up in. Made once for a count or a list, never once per row: a
/// system with tens of thousands of named games would otherwise look through
/// every row for every row, on each frame.
pub(super) fn unchanged_by_place(
    rows: &[RuleRow],
) -> std::collections::HashMap<&std::path::Path, &str> {
    rows.iter()
        .filter(|row| unchanged(row))
        .map(|row| (row.source.as_path(), row.current.as_str()))
        .collect()
}

/// [`second_copy`] against [`unchanged_by_place`].
pub(super) fn second_copy_in(
    unchanged_rows: &std::collections::HashMap<&std::path::Path, &str>,
    row: &RuleRow,
) -> bool {
    second_copy_destination(row).is_some_and(|(dest, file)| {
        unchanged_rows
            .get(dest.as_path())
            .is_some_and(|current| *current == file)
    })
}

/// Where this row's catalogue name would go, when its rename is only refused
/// because that place is taken: the place and the file name. `None` for any
/// other row. Reads only this row.
fn second_copy_destination(row: &RuleRow) -> Option<(std::path::PathBuf, String)> {
    let Err(why) = &row.preview else {
        return None;
    };
    if !why.contains("the destination already exists") || !from_catalogue(row) {
        return None;
    }
    let name = row.proposed.as_ref()?;
    let file = match row.source.extension().and_then(|e| e.to_str()) {
        Some(ext) => format!("{}.{ext}", name.stem),
        None => name.stem.clone(),
    };
    let dest = row.source.parent().map(|dir| dir.join(&file))?;
    (dest != row.source).then_some((dest, file))
}

/// A game already checked against the lists installed now, with a firm
/// answer (in no list, lists disagree, or no list has this kind of file).
/// Another check would say the same; another list can change it, and the
/// game is offered again by itself once its lists change.
pub(super) fn settled_against_current_lists(state: &RuleState, row: &RuleRow) -> bool {
    use archivefs_core::dat::game_check::CheckState;
    row.preview.is_err()
        && matches!(
            catalogue_route::state_of(state, row),
            Some(
                CheckState::AbsentFromCatalogues
                    | CheckState::Inconclusive
                    | CheckState::FormatNotSupported
            )
        )
}

/// What the page says where a check of settled games used to be offered.
pub(super) const ALREADY_CHECKED: &str =
    "Already checked against the current lists; add or update a list to try again.";

/// The games shown (system and filter) that a check can still help: not
/// ready, not left out, not title only (ScummVM, collections, 7z/RAR), with
/// a check state, and not already settled against the current lists (owner
/// 2027-01-01: no rechecks against unchanged catalogues). Missing files are
/// never rows.
pub(super) fn check_again_paths(state: &RuleState) -> Vec<std::path::PathBuf> {
    state
        .listed()
        .into_iter()
        .map(|index| &state.rows[index])
        .filter(|row| {
            row.preview.is_err()
                && !unchanged(row)
                && !keeps_name(row)
                && !arcade_set(row)
                && !state.excluded.contains(&row.source)
                && catalogue_route::state_of(state, row).is_some()
                && !settled_against_current_lists(state, row)
                // A game never checked is not checked "again": it is under
                // "Awaiting first check" only, with its own Check button;
                // so is one that waits to be checked again by its group.
                // One that cannot be reached cannot be read either.
                && !matches!(
                    not_ready(state, row),
                    Some(
                        NotReady::AwaitingFirstCheck
                            | NotReady::CheckedBefore
                            | NotReady::OutOfReach
                    )
                )
        })
        .map(|row| row.source.clone())
        .collect()
}

/// Which of the two check pills a row belongs to.
#[cfg(test)]
pub(super) fn check_pill(state: &RuleState, row: &RuleRow, filter: RowFilter) -> bool {
    if row.preview.is_ok() {
        return false;
    }
    // A game whose lists disagree is a decision, counted under Needs review
    // only: never also as "no catalogue match".
    if filter == RowFilter::NoMatch && needs_decision(state, row) {
        return false;
    }
    // The same answer as the "Not ready" line under the pills, so a pill and
    // the line can never count a game differently.
    matches!(
        (filter, not_ready(state, row)),
        (RowFilter::NoMatch, Some(NotReady::CheckedNoMatch))
            | (RowFilter::NotChecked, Some(NotReady::AwaitingFirstCheck))
    )
}

/// Draws one game's cover from its file, title and system, and answers the
/// file's size when the library holds it.
pub(super) type CoverPainter<'a> =
    dyn FnMut(&mut egui::Ui, &std::path::Path, &str, &str) -> Option<u64> + 'a;

#[derive(Default)]
pub(super) struct RuleState {
    /// Whole-list answers drawn every frame, kept for a moment on a long list.
    memo: std::cell::RefCell<frame_memo::FrameMemo>,
    /// The page showed an answer that waits for its turn to be worked out.
    old_answers: std::cell::Cell<Option<std::time::Instant>>,
    /// One of them is older than a change to the list: in the frame being
    /// drawn, and what the page says of it.
    behind: std::cell::Cell<bool>,
    behind_said: std::cell::Cell<bool>,
    /// Names suggested for games no catalogue verified, and the ones turned
    /// down. Never identity, never saved.
    suggestions: suggestions::Suggestions,
    pub kind: RuleKind,
    pub filter: RowFilter,
    /// List only this system; empty lists all.
    pub system: String,
    /// Each previewed game's system, for the filter and the cover.
    platforms: std::collections::HashMap<std::path::PathBuf, String>,
    /// Systems of these games with no catalogue installed, known before any
    /// check from what is installed (empty when that cannot be proven).
    no_catalogue_for: std::collections::BTreeSet<String>,
    /// Games whose storage cannot be reached, as the collection's one count
    /// placed them (the same answer Identify Games shows), and which count
    /// and how many library games that was read from.
    out_of_reach: std::collections::HashSet<std::path::PathBuf>,
    out_of_reach_from: (u64, usize),
    /// That count is being made again, or waits for its turn.
    counting_again: bool,
    /// The saved names and decisions for games their catalogues name
    /// differently, by the game's path.
    pub(super) saved_names: name_choice::Saved,
    /// The main list each system of these games still needs, read with
    /// `no_catalogue_for` (a disc system's Redump list for CHD images while
    /// only its TOSEC list is there, say).
    needed_lists:
        std::collections::BTreeMap<String, archivefs_core::dat::catalogue_support::NeededCatalogue>,
    /// Installed lists of these systems that cannot be used, named on the page.
    unusable_lists: std::collections::BTreeMap<String, Vec<crate::dat_catalogue_picker::Unusable>>,
    /// Systems no catalogue is known for: nobody is sent to look for one.
    no_list_known: std::collections::BTreeSet<String>,
    /// System -> the list of it that arrived since its games were checked:
    /// their check is offered again.
    lists_arrived: std::collections::BTreeMap<String, String>,
    /// The person went to the catalogues from here: what is installed is read
    /// again when this page is next drawn.
    pub(super) away_for_catalogues: bool,
    /// A list downloaded for this system is on its way into the catalogue
    /// list; its games are checked once it is there.
    entering: Option<String>,
    /// What the person pressed in a system's box, for the app to do.
    pub(super) route_asked: Option<catalogue_route::RouteAction>,
    /// What the person pressed in "Why nothing is ready", for the app to do.
    pub(super) why_asked: Option<why_not_ready::WhyAction>,
    /// Games in scope whose file is no longer at their place (marked
    /// missing): counted apart from the games needing work.
    pub(super) gone: std::collections::HashSet<std::path::PathBuf>,
    /// A game's system move (or its Undo) the person asked for on its row.
    pub(super) system_asked: Option<other_system::SystemAsk>,
    /// Games moved to another system from their row, and to which: the row
    /// says so and offers Undo.
    pub(super) moved_system: std::collections::HashMap<std::path::PathBuf, &'static str>,
    /// The list being downloaded for this system at the person's request.
    getting: Option<(String, Receiver<super::dat_auto_update::CatalogueRun>)>,
    /// Games whose system rests on more than their folder: a folder's name is
    /// no reason to offer them another one.
    system_from_the_game: std::collections::HashSet<std::path::PathBuf>,
    /// Each game's library id, for its cover.
    art_ids: std::collections::HashMap<std::path::PathBuf, i64>,
    pub find: String,
    pub replace: String,
    pub case_sensitive: bool,
    pub template: String,
    pub rows: Vec<RuleRow>,
    /// A name chosen for one game (typed, or one of its candidates): it
    /// replaces the rule's result for that game.
    pub overrides: std::collections::HashMap<std::path::PathBuf, NameSource>,
    /// Typed name being edited per game.
    pub typing: std::collections::HashMap<std::path::PathBuf, String>,
    /// "Keep the library title as it is" (default: the title follows the
    /// file name when it was made from it). A title the person set is never
    /// overwritten either way.
    pub keep_title: bool,
    /// Also rename each game's own folder when it holds only that game.
    pub with_folder: bool,
    /// History id of the last Apply on this page, for its one Undo.
    pub last_transaction: Vec<String>,
    /// What that Apply renamed, in words, shown beside its Undo button so the
    /// button always says which rename it puts back, whatever system is open.
    pub last_rename_words: String,
    /// The systems that rename touched (stored names). Its card is shown on a
    /// page of one of them, not pinned on every other system's page.
    pub last_rename_systems: std::collections::BTreeSet<String>,
    /// The person hid the card. History still holds the rename and its Undo.
    pub last_rename_hidden: bool,
    /// The interrupted-rename card is on this page now: a message may point
    /// to it only then.
    pub card_shown: bool,
    /// The last Undo of it did not finish: the card with its Undo is then
    /// needed to recover, so neither hiding it nor the open system matters.
    pub undo_unfinished: bool,
    /// Games taken out of this rename with their checkbox; Apply and its
    /// approval cover only the others.
    pub excluded: std::collections::HashSet<std::path::PathBuf>,
    /// The one system the question is about ("Rename selected system"); `None`
    /// is every ticked game. Set each time Rename is pressed.
    rename_only: Option<String>,
    /// While one system is renamed: the other systems' rows and the games left
    /// out of them, put back in the list when it is done.
    set_aside: Option<by_system::SetAside>,
    /// Title-only changes for games in read-only collection archives.
    pub(super) titles: titles::Titles,
    /// The page of the preview on show (rows are drawn a page at a time).
    pub page: usize,
    /// The "Rename N games?" question is open.
    pub confirming: bool,
    /// The library is being read: renaming waits until it is done.
    pub library_loading: bool,
    /// Rows on a page; 0 means [`PAGE_ROWS`].
    pub page_size: usize,
    /// The one row whose naming choices are open.
    pub open: Option<std::path::PathBuf>,
    /// Mr Wizzy for the advice line, when his picture has loaded.
    mascot: Option<egui::TextureId>,
    control: Option<std::sync::Arc<PreviewControl>>,
    total: usize,
    /// The permission check before a rename, and pending follow-ups.
    permissions: permissions::PermissionCheck,
    /// "Check these games": the games the catalogue cannot name yet.
    check_games: check_games::CheckGames,
    /// Rows that follow the saved checks by themselves.
    refresh: refresh::Refresh,
    rechecking: Option<Receiver<(std::path::PathBuf, Result<CandidateName, String>)>>,
    repreview: bool,
    /// When the rows on show were previewed: Apply refuses an older preview.
    pub previewed_at: Option<std::time::Instant>,
    last_paths: Vec<std::path::PathBuf>,
    undoing: Option<Receiver<Result<String, String>>>,
    /// Transactions an Undo from this page has just finished; the app settles
    /// any earlier failed or paused Undo attempt History still shows for them.
    pub(super) undone_transactions: Vec<String>,
    previewing: Option<Receiver<PreviewMsg>>,
    apply_control: Option<std::sync::Arc<PreviewControl>>,
    /// While an Apply runs: a writer gate that closes pauses it (said on
    /// the page), cancellable.
    apply_gate: Option<archivefs_core::dat::rename_apply::gate_pause::GatePause>,
    /// Games per Apply batch; 0 means [`APPLY_CHUNK`] (a test sets it small).
    pub apply_chunk: usize,
    apply_total: usize,
    /// What followed the renamed games (playlists, gamelists, artwork),
    /// set by the Apply worker before it reports.
    apply_follow: std::sync::Arc<std::sync::OnceLock<String>>,
    /// The Activity job of the running Apply.
    activity: Option<u64>,
    /// How the last Apply ended, for Activity: (something failed, stopped).
    apply_ended: (bool, bool),
    /// What each game of the running Apply renames, for the result message.
    apply_counts: std::collections::HashMap<
        std::path::PathBuf,
        archivefs_core::dat::rom_organisation::game_rename::RenameCounts,
    >,
    /// The games of the preview on show, to rebuild it when it has expired.
    last_games: Vec<RuleGame>,
    /// When the running preview began, and when it was last said to be quiet.
    preview_began: Option<std::time::Instant>,
    preview_quiet_said: Option<std::time::Instant>,
    /// Set while an expired preview is rebuilt for Apply: what it looked like.
    revalidating: Option<u64>,
    applying: Option<Receiver<Vec<AppliedRow>>>,
    /// An unfinished rename being taken up again (see [`resume`]).
    pub(super) resume: resume::Resume,
    pub message: Option<String>,
    /// Test seam: library database, History folder and save locations.
    pub paths: Option<(
        std::path::PathBuf,
        std::path::PathBuf,
        RetroArchSaveLocations,
    )>,
}

impl RuleState {
    /// What the chosen rule still needs typed before it can name any game.
    /// One question for the rule, never one refusal per game.
    pub fn waiting_for_text(&self) -> Option<&'static str> {
        match self.kind {
            RuleKind::FindReplace if self.find.is_empty() => Some("Type the text to find."),
            RuleKind::Template if self.template.trim().is_empty() => {
                Some("Type a template, for example {title}.")
            }
            _ => None,
        }
    }

    /// A different set of games is being opened (another system, a selection,
    /// folders). Nothing of the last set's view is carried over: the list
    /// filter returns to All, and a rule that was chosen but never filled in
    /// goes back to the catalogue name instead of being kept for every system.
    pub(super) fn for_new_scope(&mut self) {
        if self.waiting_for_text().is_some() {
            self.kind = RuleKind::Catalogue;
        }
        self.filter = RowFilter::All;
        self.system.clear();
        self.page = 0;
    }

    /// The rule that names the games now: the chosen one, or the verified
    /// catalogue name while the chosen rule is still waiting for its text.
    pub(super) fn effective_kind(&self) -> RuleKind {
        if self.waiting_for_text().is_some() {
            RuleKind::Catalogue
        } else {
            self.kind
        }
    }

    pub fn source(&self) -> NameSource {
        match self.effective_kind() {
            RuleKind::FindReplace => NameSource::FindReplace {
                find: self.find.clone(),
                replace: self.replace.clone(),
                case_sensitive: self.case_sensitive,
            },
            RuleKind::Template => NameSource::Template(self.template.clone()),
            RuleKind::Cleanup => NameSource::Cleanup,
            RuleKind::Catalogue => NameSource::Catalogue,
        }
    }

    /// A rename or its Undo is saving changes to the library.
    pub fn writing(&self) -> bool {
        self.applying.is_some() || self.undoing.is_some() || self.resume.busy()
    }

    /// The window says, every frame, whether the start is still carrying the
    /// earlier checks over to the installed lists: no check is offered then.
    /// Returns whether the state changed.
    pub fn set_carrying_over(&mut self, carrying: bool) -> bool {
        self.check_games.set_carrying_over(carrying)
    }

    /// Saved results moved to other list ids: rows follow, and no check is
    /// offered until they have (see [`Self::poll_refresh`]).
    pub fn hold_checks_until_rows_follow(&mut self) {
        self.check_games.set_settling(true);
        self.saved_checks_changed();
    }

    /// Checks exactly the games waiting for a check, on a worker. The
    /// preview is rebuilt when it finishes ([`Self::poll`]).
    pub fn start_check_games(&mut self) {
        let paths = check_games::unchecked_paths(&self.rows, &self.excluded, &self.check_games);
        match self.locations() {
            Ok((database, _, _)) => {
                let scope = check_games::scope_key(&self.rows);
                if let Some(said) = self.check_games.start(database, paths, scope).message() {
                    self.message = Some(said);
                }
            }
            Err(reason) => self.message = Some(reason),
        }
    }

    /// The listed games that are part of the rename: what "Read these files
    /// again" reads.
    fn to_read_again(&self) -> std::rc::Rc<Vec<std::path::PathBuf>> {
        let name = format!(
            "read-again:{:?}:{}:{}",
            self.filter,
            self.system,
            self.excluded.len()
        );
        self.memoised_exact(name, || std::rc::Rc::new(self.to_read_again_now()))
    }

    /// [`Self::to_read_again`] worked out now. Its kept answer knows only how
    /// many games are left out: one game put back and another left out would
    /// read the wrong one.
    fn to_read_again_now(&self) -> Vec<std::path::PathBuf> {
        self.listed()
            .iter()
            .filter_map(|index| self.rows.get(*index))
            .map(|row| &row.source)
            .filter(|path| !self.excluded.contains(*path))
            .cloned()
            .collect()
    }

    /// Reads the files of the listed games again, on a worker; the rows follow
    /// what is found ([`Self::poll`]).
    pub fn start_reading_again(&mut self) {
        let paths = self.to_read_again_now();
        match self.locations() {
            Ok((database, _, _)) => {
                let scope = check_games::scope_key(&self.rows);
                let started = self.check_games.start_reading_again(database, paths, scope);
                if let Some(said) = started.message() {
                    self.message = Some(said);
                }
            }
            Err(reason) => self.message = Some(reason),
        }
    }

    /// The last check's account, only while the games on the page are the ones
    /// it was made for.
    fn shown_summary(&self) -> Option<&check_games::Summary> {
        self.check_games
            .summary_for(self.memoised("scope".to_owned(), || check_games::scope_key(&self.rows)))
    }

    /// What the page is busy with, in the words the status bar uses after
    /// "EmuWiz is changing your library (...)". A real rename is only an
    /// apply or an Undo; a check of game names and the preview say what they are.
    pub fn busy_reason(&self) -> Option<&'static str> {
        if self.applying.is_some() {
            Some("a rename")
        } else if self.undoing.is_some() {
            Some("an Undo of a rename")
        } else if self.rechecking.is_some() || self.check_games.busy() {
            Some(super::rename_scope::CHECKING)
        } else if self.resume.busy() {
            Some("a rename that was interrupted")
        } else if self.titles.busy() {
            Some("library titles")
        } else if self.permissions.busy() {
            Some("finishing earlier renames")
        } else if self.busy() {
            Some(super::rename_scope::PREPARING)
        } else {
            None
        }
    }

    pub fn busy(&self) -> bool {
        self.busy_with_other_work() || self.refresh.asked()
    }

    /// Busy with anything but bringing rows up to date.
    pub(super) fn busy_with_other_work(&self) -> bool {
        self.rows_held() || self.check_games.busy()
    }

    /// [`Self::busy_with_other_work`] for work that saves: a preview that only
    /// reads the library is not that.
    pub(super) fn busy_saving(&self) -> bool {
        self.applying.is_some()
            || self.resume.busy()
            || self.undoing.is_some()
            || self.rechecking.is_some()
            || self.titles.busy()
            || self.check_games.busy()
    }

    /// Work during which no row may change. A check of the games is not: the
    /// names it has found appear in the list while it goes on.
    fn rows_held(&self) -> bool {
        self.previewing.is_some()
            || self.applying.is_some()
            || self.resume.busy()
            || self.undoing.is_some()
            || self.rechecking.is_some()
            || self.titles.busy()
    }

    fn locations(
        &self,
    ) -> Result<
        (
            std::path::PathBuf,
            std::path::PathBuf,
            RetroArchSaveLocations,
        ),
        String,
    > {
        match &self.paths {
            Some(paths) => Ok(paths.clone()),
            None => Ok((
                archivefs_core::default_database_path()
                    .map_err(|e| format!("Could not find the library: {e}"))?,
                archivefs_core::dat::rename_apply::journal::default_rename_transaction_dir()
                    .map_err(|e| format!("History is unavailable, so nothing was changed: {e}"))?,
                RetroArchSaveLocations::discover(),
            )),
        }
    }

    /// Whether a preview has been started on this page (so it can be made again).
    pub(super) fn has_preview(&self) -> bool {
        !self.last_games.is_empty()
    }

    /// Starts the read-only preview on a worker.
    pub fn start_preview(&mut self, games: Vec<RuleGame>) {
        self.message = None;
        self.rows.clear();
        self.another_list();
        self.begin_whole_preview();
        let (database, _, saves) = match self.locations() {
            Ok(paths) => paths,
            Err(reason) => {
                self.message = Some(reason);
                return;
            }
        };
        let source = self.source();
        let overrides = self.overrides.clone();
        let with_folder = self.with_folder;
        let control = std::sync::Arc::new(PreviewControl {
            collection_mounts: archivefs_core::dat::archive_mounts::ArchiveMounts::load(),
            ..Default::default()
        });
        self.control = Some(control.clone());
        self.total = games.len();
        self.page = 0;
        self.confirming = false;
        let (sender, receiver) = std::sync::mpsc::channel();
        self.last_games = games.clone();
        self.preview_began = Some(std::time::Instant::now());
        self.preview_quiet_said = None;
        log::info!("rename preview: started: {} games", games.len());
        self.platforms = games
            .iter()
            .map(|game| (game.path.clone(), game.platform.clone()))
            .collect();
        if !self.platforms.values().any(|name| *name == self.system) {
            self.system.clear();
        }
        let systems: Vec<String> = self.platforms.values().cloned().collect();
        std::thread::spawn(move || {
            if !cfg!(test) {
                let _ = sender.send(PreviewMsg::Needs(catalogue_route::read_needs(
                    systems.iter(),
                )));
            }
            match archivefs_core::Database::open_read_only(&database) {
                Ok(db) => {
                    let _ = sender.send(PreviewMsg::Names(name_choice::read(&db, &games)));
                    let _ = sender.send(PreviewMsg::SetByItself(titles::set_by_itself(&games)));
                    // Read from the person's settings, on the worker.
                    let lists = lists_in_use(&games);
                    let catalogues = lists
                        .as_ref()
                        .map(|loaded| loaded.configured())
                        .unwrap_or_default();
                    let systems_of = arcade_systems_of(&games);
                    archivefs_core::dat::rom_organisation::name_sources::preview_by_rule_streaming(
                        &db,
                        &games,
                        &source,
                        &overrides,
                        &catalogues,
                        1,
                        &saves,
                        with_folder,
                        Some(&control),
                        &mut |mut chunk| {
                            archivefs_core::dat::arcade_titles::name_rows(
                                &mut chunk,
                                |path| systems_of.get(path).map(String::as_str),
                                lists.as_ref(),
                                &catalogues,
                            );
                            titles::read_package_kinds(&chunk);
                            titles::probe_read_only(&chunk);
                            let _ = sender.send(PreviewMsg::Rows(chunk));
                        },
                    );
                }
                Err(error) => {
                    let rows = games
                        .iter()
                        .map(|game| RuleRow {
                            source: game.path.clone(),
                            title: game.title.clone(),
                            current: String::new(),
                            proposed: None,
                            candidates: Vec::new(),
                            agreed: None,
                            preview: Err(format!("Could not open the library: {error}")),
                            refusal: None,
                        })
                        .collect();
                    let _ = sender.send(PreviewMsg::Rows(rows));
                }
            }
            let _ = sender.send(PreviewMsg::Done);
        });
        self.previewing = Some(receiver);
    }

    /// Starts the apply of the reviewed rows on a worker.
    pub fn start_apply(&mut self) {
        let (database, journal, saves) = match self.locations() {
            Ok(paths) => paths,
            Err(reason) => {
                self.message = Some(reason);
                return;
            }
        };
        // A "Finish pending" that works in the same systems is still
        // running: wait for it. One working on other systems never holds this.
        let files = permissions::files_of(self);
        if self.permissions.holds(&files) {
            self.message = Some(
                "The artwork and game lists of an earlier rename of this system are still being finished. Try again in a moment. Nothing was changed.".into(),
            );
            return;
        }
        if self.previewed_at.is_none_or(|at| {
            at.elapsed() > archivefs_core::dat::rom_organisation::game_rename::APPROVAL_LIFETIME
        }) {
            // The preview is too old for its approval: rebuild it on the
            // worker with the same choices and apply only if it is identical.
            if self.last_games.is_empty() {
                self.message =
                    Some("Preview the names again, then rename. Nothing was changed.".into());
                return;
            }
            let before = fingerprint(self);
            let games = self.last_games.clone();
            self.start_preview(games);
            if self.previewing.is_some() {
                self.revalidating = Some(before);
            }
            return;
        }
        let rows = self.take_rows_to_rename();
        self.message = None;
        let keep_title = self.keep_title;
        let chunk = if self.apply_chunk == 0 {
            APPLY_CHUNK
        } else {
            self.apply_chunk
        };
        let control = std::sync::Arc::new(PreviewControl::default());
        self.apply_control = Some(control.clone());
        let gate = archivefs_core::dat::rename_apply::gate_pause::GatePause::told();
        self.apply_gate = Some(gate.clone());
        self.apply_total = rows.iter().filter(|row| row.preview.is_ok()).count();
        self.apply_counts = rename_counts(rows.iter().filter_map(|row| row.preview.as_ref().ok()));
        let (sender, receiver) = std::sync::mpsc::channel();
        self.apply_follow = Default::default();
        let followed = self.apply_follow.clone();
        std::thread::spawn(move || {
            let done = archivefs_core::dat::rename_apply::gate_pause::during(gate, || {
                match archivefs_core::Database::open_existing(&database) {
                    Ok(db) => apply_steps(
                        &db, &rows, keep_title, chunk, &journal, &saves, &control, &followed,
                    ),
                    Err(error) => vec![(
                        std::path::PathBuf::new(),
                        Err(format!("Could not open the library: {error}")),
                    )],
                }
            });
            let _ = sender.send(done);
        });
        self.applying = Some(receiver);
    }

    /// Collects a finished worker. Returns the renamed paths when an apply
    /// finished (the caller reloads the library).
    pub fn poll(&mut self) -> Option<Vec<std::path::PathBuf>> {
        if self.check_games.take_saved() {
            self.saved_checks_changed();
        }
        if let Some(result) = self.check_games.poll() {
            match result {
                // The same games, the same choices: only the names of the
                // games just checked are new.
                Ok(checked) => self.refresh_checked(checked),
                Err(reason) => {
                    self.message = Some(reason);
                    // What it saved before it failed counts.
                    self.saved_checks_changed();
                }
            }
        }
        self.poll_refresh();
        if let Some(line) = self.poll_permissions() {
            self.message = Some(line);
        }
        if let Some(changed) = self.poll_title_changes() {
            return Some(changed);
        }
        if let Some(receiver) = &self.previewing {
            let mut finished = false;
            loop {
                match receiver.try_recv() {
                    Ok(PreviewMsg::Rows(mut chunk)) => {
                        chunk.iter_mut().for_each(titles::hold_back_file_rename);
                        by_system::know_systems_of(&mut self.platforms, &self.last_games, &chunk);
                        self.rows.extend(chunk);
                    }
                    Ok(PreviewMsg::Names(names)) => self.saved_names = names,
                    Ok(PreviewMsg::SetByItself(games)) => self.titles.set_by_itself = games,
                    Ok(PreviewMsg::Needs(needs)) => {
                        self.no_catalogue_for = needs.none_for;
                        self.no_list_known = needs.unknown;
                        self.needed_lists = needs.needed;
                        self.unusable_lists = needs.unusable;
                    }
                    Ok(PreviewMsg::Done) | Err(TryRecvError::Disconnected) => {
                        finished = true;
                        break;
                    }
                    Err(TryRecvError::Empty) => break,
                }
            }
            if !finished
                && let Some(began) = self.preview_began
                && began.elapsed() >= std::time::Duration::from_secs(30)
                && self
                    .preview_quiet_said
                    .is_none_or(|said| said.elapsed() >= std::time::Duration::from_secs(30))
            {
                // Said every half minute while it runs: how far it is, and the
                // last game it answered for, so a long preview is never silent.
                self.preview_quiet_said = Some(std::time::Instant::now());
                log::info!(
                    "rename preview: running for {:.0} s: {} of {} games answered; last: {}",
                    began.elapsed().as_secs_f32(),
                    self.rows.len(),
                    self.total,
                    self.rows.last().map_or(String::from("none yet"), |row| row
                        .source
                        .display()
                        .to_string())
                );
            }
            if finished {
                if let Some(began) = self.preview_began.take() {
                    // The exact games that got no answer, when some did not.
                    let answered: std::collections::HashSet<&std::path::Path> =
                        self.rows.iter().map(|row| row.source.as_path()).collect();
                    let lacking: Vec<String> = self
                        .last_games
                        .iter()
                        .filter(|game| !answered.contains(game.path.as_path()))
                        .take(3)
                        .map(|game| game.path.display().to_string())
                        .collect();
                    for line in reasons_line(&self.rows) {
                        log::info!("rename preview: {line}");
                    }
                    log::info!(
                        "rename preview: finished in {:.1} s: {} of {} games answered{}",
                        began.elapsed().as_secs_f32(),
                        self.rows.len(),
                        self.total,
                        if lacking.is_empty() {
                            String::new()
                        } else {
                            format!(
                                "; not a row of their own (a disc of a set, or no answer): {}",
                                lacking.join(" | ")
                            )
                        }
                    );
                }
                let cancelled = self
                    .control
                    .as_ref()
                    .is_some_and(|c| c.cancel.load(std::sync::atomic::Ordering::Relaxed));
                if cancelled {
                    self.rows.clear();
                    self.revalidating = None;
                    self.message = Some("Preview cancelled. Nothing was changed.".into());
                }
                let marks = self.control.take().and_then(|control| {
                    let mut marks = control.marks.lock().ok()?;
                    Some(std::mem::take(&mut *marks))
                });
                self.whole_preview_done(marks.unwrap_or_default());
                self.previewed_at = Some(std::time::Instant::now());
                self.previewing = None;
                if let Some(before) = self.revalidating.take() {
                    if fingerprint(self) == before {
                        self.start_apply();
                    } else {
                        self.message = Some(
                            "Something changed since you looked; please check the preview again. Your choices were kept."
                                .into(),
                        );
                    }
                }
            }
        }
        if let Some(receiver) = &self.rechecking {
            match receiver.try_recv() {
                Ok((path, Ok(candidate))) => {
                    self.rechecking = None;
                    self.overrides
                        .insert(path, NameSource::Candidate(candidate));
                    self.repreview = true;
                    self.message =
                        Some("Rechecked: the file still matches its catalogue name.".into());
                }
                Ok((_, Err(why))) => {
                    self.rechecking = None;
                    self.message = Some(format!("Recheck: {why}. The name was not applied."));
                }
                Err(TryRecvError::Empty) => {}
                Err(TryRecvError::Disconnected) => self.rechecking = None,
            }
        }
        if let Some(changed) = self.poll_resume() {
            return Some(changed);
        }
        if let Some(receiver) = &self.undoing {
            let finished = match receiver.try_recv() {
                Ok(result) => Some(result),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Err("Undo stopped unexpectedly.".into())),
            };
            if let Some(result) = finished {
                self.undoing = None;
                self.apply_gate = None;
                match result {
                    Ok(message) => {
                        self.message = Some(message);
                        self.undone_transactions
                            .extend(self.last_transaction.iter().cloned());
                        self.last_transaction.clear();
                        self.last_rename_words.clear();
                        self.undo_unfinished = false;
                        self.rows.clear();
                        return Some(std::mem::take(&mut self.last_paths));
                    }
                    Err(why) => {
                        self.message = Some(why);
                        self.undo_unfinished = true;
                    }
                }
            }
        }
        let done = match &self.applying {
            Some(receiver) => match receiver.try_recv() {
                Ok(done) => Some(done),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some(Vec::new()),
            },
            None => None,
        };
        let done = done?;
        self.applying = None;
        let renamed: Vec<_> = done
            .iter()
            .filter(|(_, result)| result.is_ok())
            .map(|(path, _)| path.clone())
            .collect();
        self.apply_control = None;
        self.apply_gate = None;
        let mut ids: Vec<String> = Vec::new();
        for (_, result) in &done {
            if let Ok(id) = result
                && !ids.contains(id)
            {
                ids.push(id.clone());
            }
        }
        self.last_transaction = ids;
        // Undo covers the games a resumed rename had already renamed, too.
        let already = std::mem::take(&mut self.resume.already);
        self.last_rename_words = match (already, renamed.len()) {
            (0, _) | (_, 0) => self.describe_rename(&renamed),
            (already, now) => format!(
                "{} ({already} before it stopped, {now} after Resume)",
                games(already + now)
            ),
        };
        self.last_rename_systems = renamed
            .iter()
            .map(|path| self.platform_of(path))
            .filter(|platform| !platform.is_empty())
            .map(str::to_owned)
            .collect();
        if already > 0 {
            // Games renamed before the stop may be of other systems: not known
            // here, so the card is shown on every page.
            self.last_rename_systems.clear();
        }
        self.last_rename_hidden = false;
        self.undo_unfinished = false;
        self.last_paths = renamed.clone();
        self.put_other_systems_back();
        let mut done_counts =
            archivefs_core::dat::rom_organisation::game_rename::RenameCounts::default();
        let mut kept_paths: Vec<(std::path::PathBuf, String)> = Vec::new();
        let mut not_started_files = 0usize;
        let mut not_started_games = 0usize;
        let mut failed: Vec<String> = Vec::new();
        let mut part_lines: Vec<String> = Vec::new();
        for (path, result) in &done {
            let counts = self.apply_counts.get(path).copied().unwrap_or_default();
            match result {
                Ok(_) => {
                    done_counts.games += counts.games.max(1);
                    done_counts.disc_files += counts.disc_files;
                    done_counts.saves += counts.saves;
                    done_counts.sheets += counts.sheets;
                    done_counts.folders += counts.folders;
                }
                Err(why) if why.starts_with(KEPT_NAME) => {
                    let reason = why.split_once(KEPT_MARK).map_or("", |(_, r)| r).to_string();
                    kept_paths.push((path.clone(), reason));
                }
                Err(why) if why == NOT_STARTED || why == NOT_REACHED => {
                    not_started_games += 1;
                    not_started_files += counts.files().max(1);
                }
                Err(why) if why.starts_with(PART_RENAMED) => {
                    // ORACLE review R4: every stopped part is told, each once.
                    let line = why[PART_RENAMED.len()..].to_string();
                    if !part_lines.contains(&line) {
                        part_lines.push(line);
                    }
                }
                Err(why) if why.starts_with(PART_STOPPED) => {
                    // ORACLE review R4: every stopped part is told, each once.
                    let line = why[PART_STOPPED.len()..].to_string();
                    if !part_lines.contains(&line) {
                        part_lines.push(line);
                    }
                }
                // The file's name, not its whole path (CHRONOS J2).
                Err(why) => failed.push(format!(
                    "{}: {why}",
                    path.file_name().map_or_else(
                        || path.display().to_string(),
                        |name| name.to_string_lossy().into_owned()
                    )
                )),
            }
        }
        self.apply_ended = (
            !failed.is_empty() || done.is_empty() || !part_lines.is_empty(),
            not_started_games > 0,
        );
        let mut message =
            apply_message(&done_counts, not_started_games, not_started_files, &failed);
        if !part_lines.is_empty() {
            // Each stopped part's words, its technical details gathered at
            // the very end.
            let mut technicals = String::new();
            let mut words = Vec::new();
            for line in &part_lines {
                match line.split_once(" Technical details: ") {
                    Some((said, detail)) => {
                        words.push(said.to_string());
                        if !technicals.contains(detail) {
                            technicals.push_str(&format!(" Technical details: {detail}"));
                        }
                    }
                    None => words.push(line.clone()),
                }
            }
            let line = words.join(" Then: ");
            // Never "nothing was changed" when something was: the stopped
            // step's own account, then the rest of the run (F2).
            let rest = if not_started_games > 0 {
                format!(
                    " The rest ({}) were not started and keep their old names.",
                    games(not_started_games)
                )
            } else {
                String::new()
            };
            // Earlier parts that finished are told first, so "every game"
            // in the stopped part's account is never read as all of them.
            let first = if done_counts.games > 0 {
                format!(
                    "{} got their new names first (Undo in History puts them back). Then: ",
                    games(done_counts.games)
                )
            } else {
                String::new()
            };
            message = format!("{first}{line}{rest}{technicals}");
        }
        if !kept_paths.is_empty() {
            message = with_kept_line(
                message,
                &kept_paths,
                done_counts.games == 0 && failed.is_empty() && not_started_games == 0,
            );
        }
        if let Some(line) = self.apply_follow.get() {
            message = archivefs_core::dat::rom_organisation::game_rename::summaries_first(&[
                message.as_str(),
                line.as_str(),
            ]);
        }
        self.message = Some(self.resume.with_account(message));
        if let Ok((_, journal, _)) = self.locations() {
            self.permissions
                .refresh_pending(&journal, &self.last_transaction);
        }
        Some(renamed)
    }

    /// Lets a preview, and rows being made again, wait while a clean-up reads
    /// the same drives and list; they go on by themselves after it.
    pub(super) fn hold_previews(&self, hold: bool) {
        use std::sync::atomic::Ordering::Relaxed;
        // Only the preview's own control: an Apply has another and is never held.
        if self.previewing.is_some()
            && let Some(control) = &self.control
        {
            control.paused.store(hold, Relaxed);
        }
        self.refresh.hold(hold);
    }

    /// A preview, or rows being made again, wait for a clean-up.
    pub(super) fn preview_held(&self) -> bool {
        use std::sync::atomic::Ordering::Relaxed;
        (self.previewing.is_some()
            && self
                .control
                .as_ref()
                .is_some_and(|control| control.paused.load(Relaxed)))
            || self.refresh.held()
    }

    /// A preview that never ends, for tests of what is said meanwhile.
    #[cfg(test)]
    pub(super) fn pretend_previewing_for_test(&mut self) {
        let (send, receive) = std::sync::mpsc::channel();
        std::mem::forget(send);
        self.previewing = Some(receive);
        self.control = Some(std::sync::Arc::new(PreviewControl::default()));
    }

    /// Asks a running preview to stop between games.
    pub fn cancel_preview(&self) {
        if let Some(control) = &self.control {
            control
                .cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Asks a running Apply to stop before its next whole batch (and a step
    /// paused for the writer gate to stop waiting; nothing is written).
    pub fn cancel_apply(&self) {
        if let Some(control) = &self.apply_control {
            control
                .cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
        if let Some(gate) = &self.apply_gate {
            gate.cancel
                .store(true, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// Cancel was pressed while Apply or Undo waited for the writer gate.
    pub fn apply_gate_cancelled(&self) -> bool {
        self.apply_gate
            .as_ref()
            .is_some_and(|gate| gate.cancel.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// While a running Apply is paused because another EmuWiz program closed
    /// the writer gate: what the page says, and (for Advanced) which program
    /// it is by path and process number.
    pub fn apply_gate_waiting(&self) -> Option<(String, String)> {
        use archivefs_core::dat::rename_apply::gate_pause::{paused_detail, paused_sentence};
        let gate = self.apply_gate.as_ref()?;
        let refusal = gate.waiting.lock().ok()?.clone()?;
        Some((paused_sentence(&refusal), paused_detail(&refusal)))
    }

    pub fn apply_cancel_requested(&self) -> bool {
        self.apply_control
            .as_ref()
            .is_some_and(|control| control.cancel.load(std::sync::atomic::Ordering::Relaxed))
    }

    /// (batch being worked on, batches in all) while an Apply runs.
    pub fn apply_step(&self) -> Option<(usize, usize)> {
        self.apply_control.as_ref().map(|control| {
            (
                control.step.load(std::sync::atomic::Ordering::Relaxed),
                control.steps.load(std::sync::atomic::Ordering::Relaxed),
            )
        })
    }

    /// (games that already have their new names, games in all) while an
    /// Apply runs: counted inside the part under way too, never only whole
    /// parts (MORPHEUS/ORACLE 2026-12-25).
    pub fn apply_progress(&self) -> Option<(usize, usize)> {
        self.apply_control.as_ref().map(|control| {
            let swapping = control.snapshot(self.apply_total);
            let done = if swapping.active {
                swapping.games_done
            } else {
                control
                    .renamed_now
                    .load(std::sync::atomic::Ordering::Relaxed)
            };
            (done, self.apply_total)
        })
    }

    /// What the games that trade names are being given right now, in words,
    /// with a time left once enough is done to measure it.
    pub fn swap_phase_words(&self) -> Option<String> {
        let progress = self.apply_control.as_ref()?.snapshot(self.apply_total);
        progress.active.then_some(progress.words)
    }

    /// (games done, games in all) while a preview runs.
    pub fn progress(&self) -> Option<(usize, usize)> {
        self.control.as_ref().map(|control| {
            (
                control.done.load(std::sync::atomic::Ordering::Relaxed),
                self.total,
            )
        })
    }

    /// While a preview has been on one game for two seconds or more: what to
    /// say, so a count that stands still is never silent (owner 2027-01-01).
    pub fn slow_game_words(&self) -> Option<String> {
        let (path, waited) = self
            .control
            .as_ref()?
            .long_in_hand(std::time::Duration::from_secs(2))?;
        Some(slow_game_words(&path, waited))
    }

    /// Reads the file of a catalogue name that needs a recheck again, on a
    /// worker; a match makes the name applicable and previews again.
    pub fn start_recheck(&mut self, path: std::path::PathBuf, candidate: CandidateName) {
        let (sender, receiver) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let result = recheck_rule_candidate(&path, &candidate, None);
            let _ = sender.send((path, result));
        });
        self.rechecking = Some(receiver);
    }

    /// Starts the one Undo of the last Apply on a worker.
    /// Drops the transactions History reports as undone. They were undone
    /// from History, so this page must stop offering "Undo this rename" for
    /// them. Others stay. Returns whether anything was dropped.
    pub(super) fn forget_undone(&mut self, undone: &std::collections::BTreeSet<&str>) -> bool {
        let before = self.last_transaction.len();
        self.last_transaction
            .retain(|id| !undone.contains(id.as_str()));
        self.last_transaction.len() != before
    }

    /// "12 games on Commodore Amiga, renamed at 01:23": what an Undo of the
    /// last Apply puts back.
    /// Whether the last rename's card (words and Undo) belongs on the page now:
    /// not hidden, and the open games include a system it touched (or nothing
    /// is open, or the systems are not known).
    pub(super) fn last_rename_shown(&self) -> bool {
        let wanted_here = !self.last_rename_hidden
            && (self.last_rename_systems.is_empty()
                || self.rows.is_empty()
                || self.rows.iter().any(|row| {
                    self.last_rename_systems
                        .contains(self.platform_of(&row.source))
                }));
        !self.last_transaction.is_empty() && (self.undo_unfinished || wanted_here)
    }

    pub(super) fn describe_rename(&self, renamed: &[std::path::PathBuf]) -> String {
        let systems: std::collections::BTreeSet<&str> = renamed
            .iter()
            .map(|path| self.platform_of(path))
            .filter(|platform| !platform.is_empty())
            .map(archivefs_core::platform::display_name_for)
            .collect();
        let on = match systems.len() {
            0 => String::new(),
            1..=3 => format!(" on {}", systems.into_iter().collect::<Vec<_>>().join(", ")),
            many => format!(" on {many} systems"),
        };
        let (now, zone) = match time::OffsetDateTime::now_local() {
            Ok(now) => (now, ""),
            Err(_) => (time::OffsetDateTime::now_utc(), " UTC"),
        };
        format!(
            "{}{on}, renamed at {:02}:{:02}{zone}",
            if renamed.len() == 1 {
                "1 game".to_owned()
            } else {
                format!("{} games", renamed.len())
            },
            now.hour(),
            now.minute()
        )
    }

    pub fn start_undo(&mut self) {
        if self.last_transaction.is_empty() {
            return;
        }
        let ids = self.last_transaction.clone();
        let undo_ids = ids.clone();
        let journal = match self.locations() {
            Ok((_, journal, _)) => journal,
            Err(reason) => {
                self.message = Some(reason);
                return;
            }
        };
        let (sender, receiver) = std::sync::mpsc::channel();
        let gate = archivefs_core::dat::rename_apply::gate_pause::GatePause::told();
        self.apply_gate = Some(gate.clone());
        std::thread::spawn(move || {
            // The same Undo History uses: every batch, carrying on past one
            // that fails. What followed is then matched to what is on disk,
            // for every batch, however far an earlier attempt got. A writer
            // gate closed by another EmuWiz program pauses it, as for Apply.
            use archivefs_core::dat::rom_organisation::playlist_follow as follow;
            let result = archivefs_core::dat::rename_apply::gate_pause::during(gate, || {
                archivefs_core::dat::rom_organisation::game_rename::undo_rename_groups(
                    &journal,
                    &undo_ids,
                    &std::sync::atomic::AtomicBool::new(false),
                )
            });
            let line = {
                let home = (!cfg!(test)).then(follow::home_folder).flatten();
                let all: Vec<String> = follow::bulk_transactions(&journal, &ids)
                    .iter()
                    .map(|transaction| transaction.transaction_id.clone())
                    .collect();
                follow::finish_follows(home.as_deref(), &journal, Some(&all))
            };
            // Both summaries first, all technical details last, so the line
            // about what followed is never folded away with an error's details.
            let with_line = |message: String| match &line {
                Some(line) => {
                    archivefs_core::dat::rom_organisation::game_rename::summaries_first(&[
                        message,
                        line.clone(),
                    ])
                }
                None => message,
            };
            let _ = sender.send(result.map(with_line).map_err(with_line));
        });
        self.undoing = Some(receiver);
    }

    /// A list Rename Games asked for is on its way into the catalogue list.
    pub(super) fn entering_list(&self) -> bool {
        self.entering.is_some()
    }

    /// Checks again exactly the games of `platform` that waited for its list.
    fn recheck_system(&mut self, platform: &str) {
        let paths = catalogue_route::waiting_for_list(self, platform);
        match self.locations() {
            Ok((database, _, _)) => {
                let scope = check_games::scope_key(&self.rows);
                let started = self.check_games.start(database, paths.clone(), scope);
                // A press that started nothing keeps the offer and the answers.
                if !matches!(started, check_games::Started::AlreadyRunning(_)) {
                    self.lists_arrived.remove(platform);
                    self.check_games.forget(&paths);
                }
                if let Some(said) = started.message() {
                    self.message = Some(said);
                }
            }
            Err(reason) => self.message = Some(reason),
        }
    }

    /// Checks exactly `paths` ("Why nothing is ready"), also when an earlier
    /// check of them found nothing: their earlier outcome is forgotten.
    fn check_these(&mut self, paths: Vec<std::path::PathBuf>) {
        match self.locations() {
            Ok((database, _, _)) => {
                let scope = check_games::scope_key(&self.rows);
                let started = self.check_games.start(database, paths.clone(), scope);
                if started == check_games::Started::Yes {
                    self.check_games.forget(&paths);
                }
                if let Some(said) = started.message() {
                    self.message = Some(said);
                }
            }
            Err(reason) => self.message = Some(reason),
        }
    }

    fn platform_of(&self, path: &std::path::Path) -> &str {
        self.platforms.get(path).map_or("", String::as_str)
    }

    /// The rows the two filters leave on show.
    /// Whether the row is of the system chosen beside the list, if one is.
    fn in_chosen_system(&self, row: &RuleRow) -> bool {
        self.system.is_empty() || self.platform_of(&row.source) == self.system
    }

    fn listed(&self) -> Vec<usize> {
        let name = format!("listed:{:?}:{}", self.filter, self.system);
        self.memoised(name, || self.listed_now())
    }

    fn listed_now(&self) -> Vec<usize> {
        let unchanged_rows = RowFilter::PARTS
            .contains(&self.filter)
            .then(|| unchanged_by_place(&self.rows));
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                self.in_chosen_system(row)
                    && match self.filter {
                        RowFilter::All => true,
                        RowFilter::Catalogue => row.preview.is_ok() && from_catalogue(row),
                        RowFilter::Yours => row.preview.is_ok() && !from_catalogue(row),
                        RowFilter::Suggested => !row.candidates.is_empty(),
                        RowFilter::Guessed => self.suggestions.any(&row.source),
                        RowFilter::Titles => self.title_ready(row),
                        RowFilter::BetterTitles => titles::better_title(self, row),
                        RowFilter::TitlesToCheck => titles::open_offer(self, row).is_some(),
                        part => unchanged_rows
                            .as_ref()
                            .is_some_and(|index| part_of(self, row, index) == part),
                    }
            })
            .map(|(index, _)| index)
            .collect()
    }

    pub fn per_page(&self) -> usize {
        if self.page_size == 0 {
            PAGE_ROWS
        } else {
            self.page_size
        }
    }

    pub fn ready_count(&self) -> usize {
        self.memoised_exact("ready".to_owned(), || self.ready_count_now())
    }

    fn ready_count_now(&self) -> usize {
        if self.excluded.is_empty() {
            return self.rows.iter().filter(|row| row.preview.is_ok()).count();
        }
        self.rows
            .iter()
            .filter(|row| row.preview.is_ok() && !self.excluded.contains(&row.source))
            .count()
    }
}

/// The plain-words consequences of one previewed rename: folder, saves,
/// disc set, and what happens to the library title.
pub(super) fn preview_details(
    preview: &archivefs_core::dat::rom_organisation::game_rename::GameRenamePreview,
    keep_title: bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    if let Some(folder) = &preview.folder {
        let name = |path: &std::path::Path| {
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        };
        lines.push(format!(
            "Its folder is renamed too: {} to {}.",
            name(&folder.old_dir),
            name(&folder.new_dir)
        ));
    }
    if let Some(set) = &preview.disc_set {
        lines.push(format!(
            "Multi-disc set: {} other file(s) are renamed with it and {} sheet(s) are rewritten with the new names.",
            set.members.len(),
            set.rewrites.len()
        ));
    }
    if !preview.saves.is_empty() {
        lines.push(match preview.saves.len() {
            1 => "1 save file follows the new name.".to_string(),
            n => format!("{n} save files follow the new name."),
        });
    }
    lines.push(
        if keep_title {
            "The library title is kept as it is."
        } else {
            "The library title follows the file name when it was made from it."
        }
        .to_string(),
    );
    lines
}

impl App {
    /// The games the Rename Games page is scoped to, as rule input.
    fn rule_games(&self) -> Vec<RuleGame> {
        let ids: Vec<i64> = match self.canonical_organisation.scope() {
            Some(OrganisationScope::Games { games, .. })
            | Some(OrganisationScope::Platforms { games, .. }) => {
                games.iter().map(|game| game.archive_id).collect()
            }
            _ => Vec::new(),
        };
        split_gone(ids.into_iter().filter_map(|id| self.library.game(id))).0
    }

    /// Whether the scope holds a game, without copying the list: this is
    /// asked every frame.
    fn has_rule_games(&self) -> bool {
        match self.canonical_organisation.scope() {
            Some(OrganisationScope::Games { games, .. })
            | Some(OrganisationScope::Platforms { games, .. }) => games
                .iter()
                .any(|game| self.library.game(game.archive_id).is_some()),
            _ => false,
        }
    }

    /// The games in scope whose file is marked missing from its place.
    /// The ScummVM games in scope, with why each is title only.
    fn rule_games_scummvm(&self) -> std::collections::HashMap<std::path::PathBuf, &'static str> {
        self.rule_game_ids()
            .into_values()
            .filter_map(|id| self.library.game(id))
            .filter(|game| game.platform.eq_ignore_ascii_case("scummvm"))
            .map(|game| {
                (
                    game.archive.absolute_path.clone(),
                    titles::scummvm_reason_for(game.archive.platform_source.as_deref()),
                )
            })
            .collect()
    }

    /// The title each game's own file gave, where the library has one saved (a
    /// disc header, or the install inside an Amiga file). Never a catalogue
    /// name; no file is read here.
    fn rule_games_detected(
        &self,
    ) -> std::collections::HashMap<std::path::PathBuf, (String, titles::DetectedFrom)> {
        self.rule_game_ids()
            .into_values()
            .filter_map(|id| self.library.game(id))
            .filter_map(|game| {
                let title = titles::detected_of(game)?;
                Some((game.archive.absolute_path.clone(), title))
            })
            .collect()
    }

    fn rule_games_doubts(
        &self,
    ) -> (
        std::collections::HashMap<std::path::PathBuf, &'static str>,
        std::sync::Arc<archivefs_core::automatic_titles::TitleFacts>,
    ) {
        let doubts = (self.library.games.iter())
            .filter_map(|game| {
                let why = game.title_doubt?.words();
                Some((game.archive.absolute_path.clone(), why))
            })
            .collect();
        (doubts, std::sync::Arc::clone(&self.library.title_facts))
    }

    fn rule_games_known_by_themselves(&self) -> std::collections::HashSet<std::path::PathBuf> {
        self.rule_game_ids()
            .into_iter()
            .filter(|(_, id)| {
                self.library
                    .game(*id)
                    .is_some_and(other_system::from_the_game)
            })
            .map(|(path, _)| path)
            .collect()
    }

    fn rule_games_gone(&self) -> std::collections::HashSet<std::path::PathBuf> {
        split_gone(
            self.rule_game_ids()
                .into_values()
                .filter_map(|id| self.library.game(id)),
        )
        .1
    }

    fn rule_game_ids(&self) -> std::collections::HashMap<std::path::PathBuf, i64> {
        let ids: Vec<i64> = match self.canonical_organisation.scope() {
            Some(OrganisationScope::Games { games, .. })
            | Some(OrganisationScope::Platforms { games, .. }) => {
                games.iter().map(|game| game.archive_id).collect()
            }
            _ => Vec::new(),
        };
        ids.into_iter()
            .filter_map(|id| self.library.game(id))
            .map(|game| (game.archive.absolute_path.clone(), game.archive.id))
            .collect()
    }

    /// Starts the one preview for the games in scope (a worker).
    pub(super) fn start_rule_preview(&mut self) {
        let games = self.rule_games();
        if !games.is_empty() {
            self.rename_rule.art_ids = self.rule_game_ids();
            self.rename_rule.system_from_the_game = self.rule_games_known_by_themselves();
            self.rename_rule.gone = self.rule_games_gone();
            titles::set_scummvm(self.rule_games_scummvm());
            titles::set_detected(self.rule_games_detected());
            titles::set_doubts(self.rule_games_doubts());
            self.rename_rule.titles.detected_unread = self.library.checks_pending();
            self.rename_rule.start_preview(games);
        }
    }

    /// Collects the rename workers every frame, whatever page is open, and
    /// keeps Activity saying that an Apply is running.
    pub(super) fn poll_rename_rule(&mut self, ctx: &egui::Context) {
        // The library reads its known titles last, maybe after the preview
        // began: they are offered as soon as it has them.
        if self.rename_rule.titles.detected_unread && !self.library.checks_pending() {
            self.rename_rule.titles.detected_unread = false;
            titles::set_detected(self.rule_games_detected());
            titles::set_doubts(self.rule_games_doubts());
        }
        // Titles EmuWiz set by itself while this list stood: shown once the
        // library has them, without making the whole list again.
        if self.rename_rule.titles.behind
            && self.load_job.is_none()
            && !self.rename_rule.busy_with_other_work()
        {
            self.rename_rule.titles.behind = false;
            if self.rename_rule.has_preview() {
                let games = self.rule_games();
                self.rename_rule.titles_set_by_itself(&games);
            }
        }
        let finished = self.rename_rule.poll();
        self.note_games_out_of_reach();
        self.settle_earlier_undo_attempts();
        if !self.rename_rule.last_transaction.is_empty() {
            let undone: std::collections::BTreeSet<&str> = self
                .history_view
                .entries
                .iter()
                .filter(|entry| {
                    use super::history_view::Outcome;
                    matches!(entry.outcome, Outcome::Undone | Outcome::NothingChanged)
                })
                .map(|entry| entry.transaction_id.as_str())
                .collect();
            if !undone.is_empty() && self.rename_rule.forget_undone(&undone) {
                ctx.request_repaint();
            }
        }
        self.track_rename_activity();
        if let Some(renamed) = finished {
            // An Undo started from the interrupted-rename card reads History
            // (and so the card) again however it ended.
            let from_card = std::mem::take(&mut self.interrupted_rename_undoing);
            // A rename that did not finish (stopped part-way, or a part
            // stopped as a whole) reads History too, so the card it sends
            // the person to is there at once (window demonstration
            // 2026-12-25: the card appeared only after a restart).
            if !renamed.is_empty() || from_card || self.rename_rule.apply_ended.0 {
                self.game_rename.reload_pending = true;
                self.send(0, super::Command::LoadRepairHistory);
            }
            ctx.request_repaint();
        }
        if self.rename_rule.busy() {
            ctx.request_repaint_after(std::time::Duration::from_millis(100));
        }
    }

    /// Hands the page the games the collection's count found out of reach:
    /// once per count or library read, and without looking at any drive.
    fn note_games_out_of_reach(&mut self) {
        use archivefs_core::dat::collection_counts::WaitingFor;
        use archivefs_core::dat::game_check::CheckWhy;
        self.rename_rule.counting_again = self.auto_identify.counting_again();
        let Some(counts) = &self.auto_identify.counts else {
            return;
        };
        let from = (self.auto_identify.counts_made, self.library.games.len());
        if self.rename_rule.out_of_reach_from == from {
            return;
        }
        self.rename_rule.out_of_reach_from = from;
        let away = self
            .library
            .games
            .iter()
            .filter(|game| {
                counts
                    .by_game
                    .get(&game.archive.id)
                    .is_some_and(|check| check.why == CheckWhy::Waiting(WaitingFor::FileAccess))
            })
            .map(|game| game.archive.absolute_path.clone())
            .collect();
        self.rename_rule.set_out_of_reach(away);
    }

    /// An Undo that paused (library busy) and was finished from Rename Games
    /// leaves History pointing at the paused attempt and Activity counting it
    /// as needing attention. Once the Undo has really finished, say so there.
    pub(super) fn settle_earlier_undo_attempts(&mut self) {
        for transaction in std::mem::take(&mut self.rename_rule.undone_transactions) {
            if let Some(job) = self.history_view.undo_attempts.remove(&transaction) {
                self.activity.resolve_failed(
                    job,
                    "This Undo paused earlier and was finished from Rename Games. Nothing is left to do.".into(),
                );
            }
        }
    }

    fn track_rename_activity(&mut self) {
        match (self.rename_rule.apply_progress(), self.rename_rule.activity) {
            (Some(_), None) => {
                // Cancel stays on the Rename page, between whole batches.
                let id = self.activity.queue_with(
                    "Renaming games",
                    super::routes::Route::RenameGames,
                    super::activity::CancelPolicy::NotCancellable,
                );
                self.activity.start(id);
                self.rename_rule.activity = Some(id);
            }
            (None, Some(id)) => {
                let message = self.rename_rule.message.clone().unwrap_or_default();
                match self.rename_rule.apply_ended {
                    (true, _) => {
                        // What stopped it, file by file, is the detail.
                        let (summary, details) = crate::ui::page_kit::split_details(&message);
                        let details = details.unwrap_or_else(|| summary.to_string());
                        self.activity.finish(id, summary.to_string(), Some(details));
                    }
                    (false, true) => {
                        self.activity
                            .settle(id, message, super::activity::Settled::Stopped)
                    }
                    (false, false) => self.activity.finish(id, message, None),
                }
                self.rename_rule.activity = None;
            }
            _ => {}
        }
        if let (Some((done, total)), Some(id)) =
            (self.rename_rule.apply_progress(), self.rename_rule.activity)
        {
            let doing = self.rename_rule.systems_at_work().map_or_else(
                || "Renaming games".into(),
                |now| format!("Renaming games: {now}"),
            );
            let progress = super::activity::JobProgress::new(doing, "games")
                .with_total(total as u64)
                .at(done as u64);
            self.activity.update_progress(id, progress);
        }
    }

    pub(super) fn rename_rule_card(&mut self, ui: &mut egui::Ui) {
        let has_games = self.has_rule_games();
        let busy = self.rename_rule.busy()
            || self.canonical_organisation_job.is_some()
            // The Organise Library page is moving games or putting them back.
            || self.folder_check.organise.changing();
        self.rename_rule.card_shown = !busy && !self.interrupted_renames.is_empty();
        self.interrupted_rename_card(ui, busy);
        self.poll_rename_list(ui.ctx());
        if std::mem::take(&mut self.rename_rule.away_for_catalogues) {
            // Back from the catalogues: what is there now. A system whose
            // list arrived is offered its check again.
            if !cfg!(test) {
                let now = catalogue_route::read_needs(self.rename_rule.platforms.values());
                catalogue_route::take_new_needs(&mut self.rename_rule, now);
            }
            if let Some(platform) = self.rename_rule.entering.take() {
                if self.rename_rule.lists_arrived.contains_key(&platform) {
                    self.rename_rule.recheck_system(&platform);
                } else {
                    let display = archivefs_core::platform::display_name_for(&platform);
                    self.rename_rule.message = Some(format!(
                        "The list was added to your catalogues, but EmuWiz could not yet tell that it is for {display}. Look at it in DAT Catalogues, where its system can be set."
                    ));
                }
            }
        }
        if !self.rename_rule.permissions.checked {
            self.rename_rule.permissions.checked = true;
            if let Ok((_, journal, _)) = self.rename_rule.locations() {
                self.rename_rule
                    .permissions
                    .refresh_pending(&journal, &self.rename_rule.last_transaction);
            }
        }
        if !self.rename_rule.rows.is_empty() {
            self.ensure_artwork_index();
        }
        self.rename_rule.mascot = self.imagery.mascot(ui.ctx()).map(|texture| texture.id());
        self.rename_rule.library_loading = self.load_job.is_some();
        self.rename_rule.refresh_while_shown();
        if self.rename_rule.refresh.pending() {
            ui.ctx()
                .request_repaint_after(std::time::Duration::from_millis(250));
        }
        let ids = std::mem::take(&mut self.rename_rule.art_ids);
        let artwork = &mut self.artwork;
        let imagery = &mut self.imagery;
        let library = self.library.clone();
        let mut actions = show_rule_card(
            ui,
            &mut self.rename_rule,
            has_games,
            busy,
            &mut |ui, path, title, platform| {
                let id = ids.get(path).copied();
                draw_cover(ui, artwork, imagery, id, title, platform);
                id.and_then(|id| library.game(id))
                    .and_then(|game| game.archive.size_bytes)
            },
        );
        self.rename_rule.art_ids = ids;
        if let Some(asked) = self.rename_rule.route_asked.take() {
            self.rename_route(asked);
        }
        if let Some(asked) = self.rename_rule.why_asked.take() {
            self.rename_why(asked, ui.ctx());
        }
        if let Some(asked) = self.rename_rule.system_asked.take() {
            use other_system::SystemAsk;
            let path = match &asked {
                SystemAsk::Move { path, .. } | SystemAsk::Undo { path } => path.clone(),
            };
            if let Some(id) = self.rename_rule.art_ids.get(&path).copied()
                && self.review.assign_job.is_none()
            {
                match asked {
                    SystemAsk::Move { platform, .. } => {
                        self.start_system_assignment(id, platform);
                        self.rename_rule.moved_system.insert(path, platform);
                    }
                    SystemAsk::Undo { .. } => {
                        self.start_system_clear(id);
                        self.rename_rule.moved_system.remove(&path);
                    }
                }
            }
        }
        if actions.open_catalogues {
            self.rename_rule.away_for_catalogues = true;
            match check_games::first_system_without_catalogue(&self.rename_rule) {
                Some(system) => self.open_catalogue_for_system(
                    &system,
                    (super::routes::Route::RenameGames, "Back to Rename Games"),
                ),
                None => self.go(super::routes::Route::Section(super::routes::Section::Dat)),
            }
        }
        if actions.open_history {
            self.open_newest_history();
        }
        if actions.open_extra_copies {
            let rows = self
                .rename_rule
                .rows
                .iter()
                .filter(|row| is_extra_copy(row))
                .cloned()
                .collect();
            self.open_extra_copies(rows);
        }
        if actions.use_tidy {
            self.rename_rule.kind = RuleKind::Cleanup;
            actions.preview = true;
        }
        if actions.preview || actions.rechoose {
            self.rename_rule.art_ids = self.rule_game_ids();
            self.rename_rule.system_from_the_game = self.rule_games_known_by_themselves();
            let games = self.rule_games();
            self.rename_rule.start_preview(games);
        }
        if actions.apply && self.load_job.is_none() {
            if self.folder_check.organise.changing() {
                // Said on screen, never dropped quietly.
                self.rename_rule.message =
                    Some(super::rename_scope::ORGANISE_RUNNING_NOTICE.into());
            } else {
                self.rename_rule.start_apply();
                self.track_rename_activity();
            }
        }
        if actions.undo {
            self.rename_rule.start_undo();
        }
        if actions.refresh_romm {
            // From the rename window only names, paths and hashes are read again:
            // renaming needs nothing more, and the per-file lists are what made
            // this take hours. The full read stays on the RomM page.
            self.start_romm_library_operation(
                crate::gui_v2::romm_library::RommLibraryOperation::RefreshNames,
            );
        }
        if actions.finish_pending {
            self.rename_rule.start_finish_pending();
        }
        if actions.check_games {
            self.rename_rule.start_check_games();
        }
        if actions.read_again {
            self.rename_rule.start_reading_again();
        }
    }
}

impl super::App {
    /// History was read: keep the renames EmuWiz ended in the middle of, and
    /// say so once per start (never while a rename runs here).
    pub(super) fn interrupted_renames_read(
        &mut self,
        mut found: Vec<super::organise::InterruptedRename>,
    ) {
        // An Undo pressed on this page that was stopped has its own box here,
        // with the reasons and Undo; the card takes over after a restart.
        if self.rename_rule.undo_unfinished {
            let here = &self.rename_rule.last_transaction;
            found.retain(|rename| {
                rename.undo_stopped.is_none()
                    || !(here.contains(&rename.transaction_id)
                        || rename.batches.iter().any(|batch| here.contains(batch)))
            });
        }
        // Once nothing is left to undo, the message that sent the person
        // here goes too (window demonstration 2026-12-25: it stayed after
        // the card's Undo had put every name back).
        if found.is_empty()
            && self
                .notice
                .as_ref()
                .is_some_and(|notice| notice.message.ends_with(INTERRUPTED_NOTICE_TAIL))
        {
            self.notice = None;
        }
        // Games left out by choice are on the card, never announced again.
        if let Some(first) = found.first().filter(|first| !first.line.is_empty())
            && !self.interrupted_rename_told
            && !self.rename_rule.busy()
            && self.notice.is_none()
        {
            self.interrupted_rename_told = true;
            let line = match &first.open {
                Some(_) => resume::without_undo_words(&first.line),
                None => first.line.clone(),
            };
            let message = format!("{line} {INTERRUPTED_NOTICE_TAIL}");
            self.notice_action = Some((
                "Open Rename Games".into(),
                super::routes::Route::RenameGames,
                message.clone(),
            ));
            self.notice = Some(super::Notice {
                message,
                done: false,
                technical: format!("Transaction {}", first.transaction_id),
            });
        }
        self.interrupted_renames = found;
    }
}

/// "1 game", "3 games".
fn games(n: usize) -> String {
    format!("{n} {}", if n == 1 { "game" } else { "games" })
}

/// What the person decides from, built from the journal: when it stopped,
/// how many games have the new names and how many the old ones, what Undo
/// does, and that these games are not renamed again until then (EmuWiz
/// never changes a part-way rename's games twice). Time as History shows it.
pub(super) fn interrupted_choice_words(rename: &super::organise::InterruptedRename) -> String {
    if let Some(files) = &rename.undo_stopped {
        let names: Vec<_> = files
            .iter()
            .take(3)
            .filter_map(|file| Some(file.file_name()?.to_string_lossy()))
            .collect();
        let more = files.len().saturating_sub(names.len());
        return format!(
            "Still under {}: {}{}. Undo it tries again and says what is in the way. If a file is gone for good, choose Leave it as it is.",
            if files.len() == 1 {
                "its new name"
            } else {
                "their new names"
            },
            names.join(", "),
            if more > 0 {
                format!(" and {more} more")
            } else {
                String::new()
            },
        );
    }
    let when = super::history_view::format_time(rename.stopped_at_unix);
    let has = |n: usize| if n == 1 { "has" } else { "have" };
    let name = |n: usize| if n == 1 { "name" } else { "names" };
    let mut text = format!("It stopped part-way on {when}.");
    // With Resume on offer its own line counts the whole rename; numbers of
    // only the parts that were left open would not add up beside it.
    let counts = rename.open.as_ref().is_none_or(|open| open.left == 0);
    if counts && rename.renamed > 0 {
        text.push_str(&format!(
            " {} {} the new {}.",
            games(rename.renamed),
            has(rename.renamed),
            name(rename.renamed)
        ));
    }
    if rename.in_flight > 0 {
        // Window demonstration 2026-12-25: 160 had new names on disk, the
        // record had marked 128; never a count the record cannot prove.
        text.push_str(&format!(
            " {} {} being renamed when it stopped: each has either its new name or its old one, and {} checks each.",
            games(rename.in_flight),
            if rename.in_flight == 1 { "was" } else { "were" },
            if rename.open.is_some() {
                "EmuWiz"
            } else {
                "Undo"
            },
        ));
    }
    if counts && rename.not_reached > 0 {
        text.push_str(&format!(
            " {} {} not reached and still {} the old {}.",
            games(rename.not_reached),
            if rename.not_reached == 1 {
                "was"
            } else {
                "were"
            },
            has(rename.not_reached),
            name(rename.not_reached)
        ));
    }
    if rename.finished_renamed > 0 {
        // The real total before the press: Undo puts back every part of
        // this rename, the finished ones too.
        text.push_str(&format!(
            " Undo gives all {} of this rename their old names back, including the {} whose part had finished.",
            games(rename.renamed),
            rename.finished_renamed
        ));
    }
    if rename.open.is_none() {
        text.push_str(
            " These games are not renamed again until you press Undo: the old names come back and they can be renamed again.",
        );
    } else if rename.finished_renamed == 0 {
        text.push_str(" If you press Undo, the old names come back.");
    }
    text
}

/// Whether a row's name comes from a catalogue. A typed, rule or suggested
/// name is never called a catalogue match.
fn from_catalogue(row: &RuleRow) -> bool {
    row.proposed
        .as_ref()
        .is_some_and(|name| name.label.starts_with("catalogue "))
}

const COVER: egui::Vec2 = egui::vec2(66.0, 44.0);

/// A game's cover from what is already on this computer, else its system's
/// placeholder. Never asks a provider.
fn draw_cover(
    ui: &mut egui::Ui,
    artwork: &mut super::artwork::Artwork,
    imagery: &mut super::imagery::Imagery,
    game: Option<i64>,
    title: &str,
    platform: &str,
) {
    use super::artwork::Picture;
    let (rect, _) = ui.allocate_exact_size(COVER, egui::Sense::hover());
    let Some(game) = game.filter(|_| ui.is_rect_visible(rect)) else {
        return;
    };
    let key = artwork.request_local(game, super::media_sources::Kind::Cover);
    if let Some(Picture::Ready { texture, .. }) = artwork.pictures.get(&key) {
        // Fill the landscape box, cropping what does not fit its shape.
        let natural = texture.size_vec2();
        let box_shape = COVER.x / COVER.y;
        let shape = natural.x / natural.y;
        let shown = if shape > box_shape {
            egui::vec2(box_shape / shape, 1.0)
        } else {
            egui::vec2(1.0, shape / box_shape)
        };
        egui::Image::new((texture.id(), natural))
            .uv(egui::Rect::from_center_size(egui::pos2(0.5, 0.5), shown))
            .corner_radius(6)
            .paint_at(ui, rect);
    } else {
        let label = artwork.label(key);
        super::artwork_fallback::paint(ui, imagery, rect, title, platform, &label, false);
    }
}

/// What the person asked for on the one Rename Games card.
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CardActions {
    pub preview: bool,
    /// The Rename button was pressed: ask first.
    pub confirm: bool,
    pub apply: bool,
    pub undo: bool,
    pub rechoose: bool,
    /// "Finish pending artwork and game list updates".
    pub finish_pending: bool,
    /// Read RomM's list again before renaming.
    pub refresh_romm: bool,
    /// "Check these N games": check exactly the games waiting for a check.
    pub check_games: bool,
    /// "Read these files again": also where a saved check still holds.
    pub read_again: bool,
    /// "Open DAT Catalogues": no installed catalogue names these games.
    pub open_catalogues: bool,
    /// "Tidy up names instead": the way of naming that needs no catalogue.
    pub use_tidy: bool,
    /// Library titles were changed: open History at that change.
    pub open_history: bool,
    /// Show the extra copies in Duplicates.
    pub open_extra_copies: bool,
}

/// The rule leaves this name alone: nothing to do and nothing to look at.
fn unchanged(row: &RuleRow) -> bool {
    row.preview
        .as_ref()
        .err()
        .is_some_and(|why| why == NAME_UNCHANGED)
}

fn needs_review(row: &RuleRow) -> bool {
    row.preview.is_err() && !unchanged(row) && !keeps_name(row) && !is_extra_copy(row)
}

/// Which counted group a row is in (owner 2027-01-01): the shared grouping,
/// with the page's own read-only hold-back counted as "cannot be renamed
/// here".
pub(super) fn row_group(
    row: &RuleRow,
) -> archivefs_core::dat::rom_organisation::name_sources::RenameGroup {
    use archivefs_core::dat::rom_organisation::name_sources::RenameGroup;
    // The core does not know the page's read-only reason, so it is read
    // here first: such a game is never a decision.
    if row
        .preview
        .as_ref()
        .err()
        .is_some_and(|why| why == titles::READ_ONLY_SOURCE)
    {
        RenameGroup::CannotRenameHere
    } else {
        row.group()
    }
}

/// Why a game is not ready, as the page counts it. The core group says what
/// the rename found; what the check found comes from the one shared check
/// state (`catalogue_route::state_of`, the state the two check pills use), so
/// the line, the pills and the chips never disagree.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NotReady {
    /// Never read: the background identification gets to it.
    AwaitingFirstCheck,
    /// Read before; its lists changed since, so it is checked again.
    CheckedBefore,
    /// Its earlier check no longer holds (the file changed): read again.
    VerificationRequired,
    /// Checked, and no installed list has it: another list can change that,
    /// another check cannot.
    CheckedNoMatch,
    /// No installed list can check this game (none for its system, none
    /// chosen, or none that lists this kind of file).
    NoSuitableCatalogue,
    /// Its storage cannot be reached: nothing can be read until it is back.
    OutOfReach,
    CannotRenameHere,
    TitleOnly,
    /// Catalogues disagree, or the new name is taken.
    NeedsDecision,
}

impl NotReady {
    /// The group in the few words a row's chip has room for.
    pub(super) fn chip(self) -> &'static str {
        match self {
            Self::AwaitingFirstCheck => "Awaiting first check",
            Self::CheckedBefore => "Checked before",
            Self::VerificationRequired => "File changed",
            Self::CheckedNoMatch => "Checked: no match",
            Self::NoSuitableCatalogue => "Needs a catalogue",
            Self::OutOfReach => "Cannot be reached",
            Self::CannotRenameHere => "Read-only here",
            Self::TitleOnly => "Keeps its name",
            Self::NeedsDecision => "Needs a decision",
        }
    }
}

/// A game of a system that needs no catalogue check: an arcade set is named
/// by its set, and ScummVM recognises its own games. Never "not checked".
pub(super) fn needs_no_catalogue_check(row: &RuleRow) -> bool {
    use archivefs_core::dat::rom_organisation::name_sources::{
        ARCADE_KEEPS_ITS_NAME_ROW, ARCADE_SET_NAMED_ROW,
    };
    titles::scummvm_reason(&row.source).is_some()
        || row.preview.as_ref().err().is_some_and(|why| {
            why == ARCADE_SET_NAMED_ROW || why.starts_with(ARCADE_KEEPS_ITS_NAME_ROW)
        })
}

impl RuleState {
    /// The games whose storage cannot be reached; the pills follow a change.
    pub(super) fn set_out_of_reach(&mut self, away: std::collections::HashSet<std::path::PathBuf>) {
        if self.out_of_reach != away {
            self.out_of_reach = away;
            self.rows_made_again();
        }
    }
}

fn slow_game_words(path: &std::path::Path, waited: std::time::Duration) -> String {
    let name = path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    );
    format!(
        "Still on \u{201c}{name}\u{201d} ({} s): reading the library and the drive. If another \
         job is saving to the library, this waits for it to finish. Nothing is stuck and \
         nothing is changed.",
        waited.as_secs()
    )
}

/// The arcade games of a list, each with its system.
/// The lists in use, read from the person's settings on a worker. When they
/// cannot be read the page says so; it never just shows no names.
fn lists_in_use(
    games: &[archivefs_core::dat::rom_organisation::name_sources::RuleGame],
) -> Option<archivefs_core::dat::reaudit::ReauditCatalogues> {
    // Not under test: these would be the person's own.
    if cfg!(test) {
        return None;
    }
    archivefs_core::dat::reaudit::ReauditCatalogues::load_default()
        .map_err(|why| {
            log::warn!("rename preview: the lists in use could not be read: {why}");
            let systems: std::collections::BTreeSet<String> =
                arcade_systems_of(games).into_values().collect();
            archivefs_core::dat::arcade_titles::lists_not_read(&systems);
        })
        .ok()
}

fn arcade_systems_of(
    games: &[archivefs_core::dat::rom_organisation::name_sources::RuleGame],
) -> std::collections::HashMap<std::path::PathBuf, String> {
    games
        .iter()
        .filter(|game| {
            archivefs_core::dat::rename_policy::system_keeps_file_names(Some(&game.platform))
        })
        .map(|game| (game.path.clone(), game.platform.clone()))
        .collect()
}

/// An arcade set whose file name is fixed by the set (owner 2027-01-01: such
/// games are accounted for under one name, never as unchecked or a fault).
pub(super) fn arcade_set(row: &RuleRow) -> bool {
    use archivefs_core::dat::rom_organisation::name_sources::{
        ARCADE_KEEPS_ITS_NAME_ROW, ARCADE_SET_NAMED_ROW,
    };
    row.preview.as_ref().err().is_some_and(|why| {
        why == ARCADE_SET_NAMED_ROW || why.starts_with(ARCADE_KEEPS_ITS_NAME_ROW)
    })
}

/// A file that is several catalogue entries (an archive holding several
/// versions of a game): its file name is kept, its title can change.
pub(super) fn several_entries(row: &RuleRow) -> bool {
    row.preview.as_ref().err().is_some_and(|why| {
        archivefs_core::dat::rom_organisation::name_sources::is_checked_several_entries(why)
    })
}

/// How far a preview is: how many games were chosen, how many are listed with
/// their result, how many have one that is not listed yet (it comes with the
/// next part, or at the end when two games trade names), and how many are
/// still to come. The four always add up.
pub(super) fn progress_words(done: usize, total: usize, listed: usize) -> String {
    use super::browse_play::thousands;
    let listed = listed.min(total);
    let done = done.clamp(listed, total);
    let waiting = done - listed;
    let held = if waiting == 0 {
        String::new()
    } else {
        format!("{} worked out and listed soon, ", thousands(waiting))
    };
    format!(
        "{} games chosen: {} listed below, {held}{} still to come.",
        thousands(total),
        thousands(listed),
        thousands(total - done)
    )
}

/// What the page and Mr Wizzy say about arcade sets: how many keep their
/// file names, and apart from that how many shown titles can be improved.
/// `titled` of them show their list's full title already; `why_none` is why no
/// list gives any.
pub(super) fn arcade_sets_words(
    sets: usize,
    titles: usize,
    titled: usize,
    why_none: Option<&str>,
) -> Option<String> {
    let kept = match sets {
        0 => return None,
        1 => "This arcade set keeps its file name: the arcade set decides the name, so nothing \
              needs renaming on disk."
            .to_owned(),
        many => format!(
            "These {many} arcade sets keep their file names: the arcade set decides the name, \
             so nothing needs renaming on disk."
        ),
    };
    let kept = match titled {
        0 => kept,
        1 => format!("{kept} 1 already shows its full title."),
        many => format!("{kept} {many} already show their full title."),
    };
    Some(match titles {
        0 => match why_none.filter(|_| titled == 0) {
            Some(why) => format!("{kept} No full titles can be shown: {why}"),
            None => kept,
        },
        1 => format!("{kept} 1 display title can be improved without touching the file."),
        many => {
            format!("{kept} {many} display titles can be improved without touching the files.")
        }
    })
}

pub(super) fn not_ready(state: &RuleState, row: &RuleRow) -> Option<NotReady> {
    use archivefs_core::dat::game_check::CheckState;
    use archivefs_core::dat::rom_organisation::name_sources::RenameGroup;
    // Counted on its own line, never as "not ready".
    if row.preview.is_err() && needs_no_catalogue_check(row) {
        return None;
    }
    // The person already answered for this unchanged game: it keeps its
    // name and is not asked about again.
    if row.preview.is_err()
        && row.refusal.is_none()
        && name_choice::standing(&state.saved_names, &row.source)
            == Some(&archivefs_core::dat::name_preference::OwnerChoice::KeepCurrent)
    {
        return Some(NotReady::TitleOnly);
    }
    let group = row_group(row);
    // A row the rename itself refused (a real conflict) stays what the
    // refusal says; the check state speaks only for rows without one.
    if row.preview.is_err()
        && row.refusal.is_none()
        && matches!(
            group,
            RenameGroup::NotCheckedYet
                | RenameGroup::CheckedBefore
                | RenameGroup::CheckedNoMatch
                | RenameGroup::NeedsDecision
        )
    {
        if group != RenameGroup::CheckedBefore
            && matches!(
                state.check_games.outcome_of(&row.source),
                Some(check_games::GameOutcome::Outdated(_))
            )
        {
            return Some(NotReady::VerificationRequired);
        }
        match catalogue_route::state_of(state, row) {
            Some(CheckState::AbsentFromCatalogues) => return Some(NotReady::CheckedNoMatch),
            // Only lists that disagree leave a choice; any other check the
            // lists could not settle is an answer with nothing to decide.
            Some(CheckState::Inconclusive) => {
                let choice = matches!(
                    state.check_games.outcome_of(&row.source),
                    Some(check_games::GameOutcome::FitsSeveral)
                ) || row.preview.as_ref().err().is_some_and(|why| {
                    archivefs_core::dat::rom_organisation::name_sources::is_checked_needs_choice(
                        why,
                    )
                });
                return Some(if choice {
                    NotReady::NeedsDecision
                } else {
                    NotReady::CheckedNoMatch
                });
            }
            Some(CheckState::NotCheckedYet) => return Some(NotReady::AwaitingFirstCheck),
            Some(CheckState::CheckedBefore) => return Some(checked_before(row)),
            Some(
                CheckState::CatalogueNotInstalled
                | CheckState::CatalogueInstalledButUnassigned
                | CheckState::FormatNotSupported,
            ) => return Some(NotReady::NoSuitableCatalogue),
            Some(CheckState::StorageUnavailable) => return Some(NotReady::OutOfReach),
            _ => {}
        }
    }
    match group {
        RenameGroup::NotCheckedYet => Some(NotReady::AwaitingFirstCheck),
        RenameGroup::CheckedBefore => Some(checked_before(row)),
        RenameGroup::CannotRenameHere => Some(NotReady::CannotRenameHere),
        RenameGroup::TitleOnly => Some(NotReady::TitleOnly),
        RenameGroup::CheckedNoMatch => Some(NotReady::CheckedNoMatch),
        RenameGroup::NeedsDecision => Some(NotReady::NeedsDecision),
        RenameGroup::Ready | RenameGroup::LeftAsIs => None,
    }
}

/// The group of a game checked before: a changed file has its own.
fn checked_before(row: &RuleRow) -> NotReady {
    use archivefs_core::dat::rom_organisation::name_sources::is_checked_before_file_changed;
    match &row.preview {
        Err(why) if is_checked_before_file_changed(why) => NotReady::VerificationRequired,
        _ => NotReady::CheckedBefore,
    }
}

/// Only these are for the person to look at: real conflicts and names the
/// installed lists disagree about. A game that was checked and is in no
/// list, and one still waiting for its check, are not.
fn needs_decision(state: &RuleState, row: &RuleRow) -> bool {
    not_ready(state, row) == Some(NotReady::NeedsDecision)
}

/// A file whose wanted name is held by a file with exactly the same bytes:
/// left as it is, nothing to decide (the previewer proved the bytes).
pub(super) fn is_extra_copy(row: &RuleRow) -> bool {
    row.refusal == Some(archivefs_core::dat::rom_organisation::game_rename::RefusalKind::ExtraCopy)
}

/// The games of a rename list, and apart the paths of those whose file is
/// marked missing from its place: a missing file cannot be renamed, so it is
/// never a row; it is counted apart ("Why nothing is ready", Clean Up). A
/// game whose drive is only not connected is not marked missing and stays.
fn split_gone<'a>(
    games: impl Iterator<Item = &'a super::library::Game>,
) -> (Vec<RuleGame>, std::collections::HashSet<std::path::PathBuf>) {
    let mut gone = std::collections::HashSet::new();
    let mut listed = Vec::new();
    for game in games {
        if game.archive.last_verified_missing_at.is_some() {
            gone.insert(game.archive.absolute_path.clone());
        } else {
            listed.push(RuleGame {
                path: game.archive.absolute_path.clone(),
                title: game.title.clone(),
                platform: game.platform.clone(),
            });
        }
    }
    (listed, gone)
}

#[cfg(test)]
mod split_gone_tests {
    use super::*;
    use archivefs_core::PersistedArchive;

    fn archive(id: i64, path: &str, missing: bool) -> PersistedArchive {
        PersistedArchive {
            id,
            source_folder_id: 1,
            relative_path: path.into(),
            absolute_path: format!("/games/{path}").into(),
            archive_kind: "zip".into(),
            display_name: path.trim_end_matches(".zip").into(),
            normalized_name: path.to_lowercase(),
            size_bytes: Some(1),
            modified_time_unix_seconds: Some(1),
            platform: Some("PC Engine".into()),
            platform_source: Some("test".into()),
            last_known_health: "pending".into(),
            last_seen_at: "now".into(),
            last_verified_missing_at: missing.then(|| "2026-09-03T05:35:27Z".into()),
            identity_report: None,
        }
    }

    #[test]
    fn a_missing_file_is_never_a_rename_row_and_is_counted_apart() {
        let library = super::super::library::Library::new(vec![
            archive(1, "tg16/1943 Kai (Japan).zip", false),
            // Its own name: a same-name twin elsewhere would make it a replaced
            // (historical) row, never a game of the page at all.
            archive(2, "pcengine/Gone Game (Japan).zip", true),
            archive(3, "tg16/Bonk.zip", false),
        ]);
        let (listed, gone) = split_gone(library.games.iter());
        let mut paths: Vec<_> = listed.iter().map(|game| game.path.clone()).collect();
        paths.sort();
        assert_eq!(
            paths,
            vec![
                std::path::PathBuf::from("/games/tg16/1943 Kai (Japan).zip"),
                std::path::PathBuf::from("/games/tg16/Bonk.zip")
            ]
        );
        assert_eq!(
            gone,
            [std::path::PathBuf::from(
                "/games/pcengine/Gone Game (Japan).zip"
            )]
            .into()
        );
    }
}

/// The file keeps its name, which is no fault and asks nothing of the person.
fn keeps_name(row: &RuleRow) -> bool {
    use archivefs_core::dat::rom_organisation::game_rename::RefusalKind;
    if matches!(row.refusal, Some(RefusalKind::TitleOnly(_))) {
        return row.preview.is_err();
    }
    row.preview.as_ref().err().is_some_and(|why| {
        archivefs_core::dat::rom_organisation::name_sources::keeps_its_file_name(why)
            || archivefs_core::dat::rom_organisation::name_sources::is_checked_several_entries(why)
    })
}

impl super::App {
    /// What the person pressed in a system's box on Rename Games.
    fn rename_route(&mut self, asked: catalogue_route::RouteAction) {
        use catalogue_route::RouteAction;
        match asked {
            RouteAction::Import(platform, path) => {
                // The catalogue page imports it (its own check, save and
                // Undo), on this system, with the way back here.
                self.review.dat_pending_add = Some(path);
                self.rename_rule.away_for_catalogues = true;
                self.open_catalogue_for_system(
                    &platform,
                    (super::routes::Route::RenameGames, "Back to Rename Games"),
                );
            }
            RouteAction::Get(platform) => {
                let (sender, receiver) = std::sync::mpsc::channel();
                if !cfg!(test) {
                    let asked = platform.clone();
                    super::backend::spawn_worker(move || {
                        let _ = sender
                            .send(super::dat_auto_update::production_catalogues(Some(&asked)));
                    });
                }
                self.rename_rule.message = None;
                self.rename_rule.getting = Some((platform, receiver));
            }
            RouteAction::Recheck(platform) => self.rename_rule.recheck_system(&platform),
            RouteAction::Open(platform) => {
                self.rename_rule.away_for_catalogues = true;
                self.open_catalogue_for_system(
                    &platform,
                    (super::routes::Route::RenameGames, "Back to Rename Games"),
                );
            }
        }
    }

    /// What the person pressed in "Why nothing is ready".
    fn rename_why(&mut self, asked: why_not_ready::WhyAction, context: &egui::Context) {
        use why_not_ready::WhyAction;
        match asked {
            WhyAction::Route(route) => self.rename_route(route),
            WhyAction::Check(paths) => self.rename_rule.check_these(paths),
            WhyAction::CleanUp => super::cleanup_folders_ui::open(context),
            WhyAction::Folders => self.go(super::routes::Route::LibraryFolders),
            // Handled on the page itself (the tidy rule), never sent here.
            WhyAction::Tidy => {}
            WhyAction::UseList { platform, list } => {
                let outcome = self.use_list_for_system(&list, &platform, context);
                match outcome {
                    Ok(words) => {
                        self.rename_rule.message =
                            Some(format!("{words} DAT Catalogues can take this choice back."));
                        let paths: Vec<_> = self
                            .rename_rule
                            .rows
                            .iter()
                            .filter(|row| self.rename_rule.platform_of(&row.source) == platform)
                            .filter(|row| row.preview.is_err())
                            .map(|row| row.source.clone())
                            .collect();
                        self.rename_rule.check_these(paths);
                    }
                    Err(why) => self.rename_rule.message = Some(why),
                }
            }
        }
    }

    /// The catalogue page's workflows, made now when no page has needed them
    /// yet: they start empty in a new window, and this choice can be the
    /// first thing to want them (it said "not available now" before).
    fn ensure_catalogue_workflows(
        &mut self,
        context: &egui::Context,
    ) -> &mut super::native_workflows::NativeWorkflows {
        self.native_workflows.get_or_insert_with(|| {
            Box::new(super::native_workflows::NativeWorkflows::new(
                context.clone(),
            ))
        })
    }

    /// The person's choice of an installed list for a system, through the
    /// catalogue page's own writer (the same save and take-back as there).
    /// It marks nothing verified: the games are checked against it after.
    fn use_list_for_system(
        &mut self,
        list: &str,
        platform: &str,
        context: &egui::Context,
    ) -> Result<String, String> {
        self.ensure_catalogue_workflows(context)
            .app
            .ensure_dat_sources_page_loaded()
            .map_err(|error| format!("Not saved: {error}"))?;
        let page = self
            .catalogue_page()
            .ok_or_else(|| "Not saved: the catalogue list is not available now.".to_owned())?;
        page.assign_named_list(list, platform)
    }

    /// Every frame on Rename Games: a finished download joins the catalogue
    /// list.
    fn poll_rename_list(&mut self, context: &egui::Context) {
        let Some((platform, receiver)) = &self.rename_rule.getting else {
            return;
        };
        let run = match receiver.try_recv() {
            Ok(run) => run,
            Err(std::sync::mpsc::TryRecvError::Empty) => {
                context.request_repaint_after(std::time::Duration::from_millis(200));
                return;
            }
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                Err("the download stopped unexpectedly".into())
            }
        };
        let platform = platform.clone();
        self.rename_rule.getting = None;
        match run {
            Ok(report) if !report.added.is_empty() => {
                self.rename_rule.entering = Some(platform);
                self.enter_catalogues_for_rename(report.added);
                context.request_repaint();
            }
            run => {
                self.rename_rule.message =
                    Some(super::identity_review_page::get_catalogue::failure(&run));
            }
        }
    }

    /// The list Rename Games asked for is in the catalogue list, or not.
    pub(super) fn rename_list_entered(
        &mut self,
        result: Result<super::identity_review_page::get_catalogue::InList, String>,
    ) {
        match result {
            // Read again on the next frame; its games are checked then.
            Ok(_) => self.rename_rule.away_for_catalogues = true,
            Err(why) => {
                self.rename_rule.entering = None;
                self.rename_rule.message =
                    Some(super::identity_review_page::get_catalogue::not_added(&why));
            }
        }
    }
}

mod by_system;
mod catalogue_route;
mod check_games;
mod frame_memo;
mod name_choice;
pub(in crate::gui_v2) mod other_system;
mod permissions;
mod refresh;
#[cfg(test)]
mod refresh_tests;
pub(super) mod resume;
#[cfg(test)]
mod resume_tests;
mod suggestions;
pub(super) mod titles;
mod view;
mod waiting_status;
mod why_not_ready;
pub(super) use view::{setup_open, show_rule_card};

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::dat::rom_organisation::name_sources::CandidateStatus;

    /// "Use it and check these games" was the first thing to want the
    /// catalogue page in a new window: it found no workflows and said the
    /// list was "not available now".
    /// Made-up figures: every game is in one part.
    #[test]
    fn a_running_preview_says_chosen_listed_waiting_and_to_come() {
        assert_eq!(
            progress_words(30_020, 100_000, 30_000),
            "100,000 games chosen: 30,000 listed below, 20 worked out and listed soon, 69,980 still to come."
        );
        assert_eq!(
            progress_words(0, 9, 0),
            "9 games chosen: 0 listed below, 9 still to come."
        );
        // The list can be read a moment after the counter: never a minus.
        assert_eq!(
            progress_words(100, 300, 200),
            "300 games chosen: 200 listed below, 100 still to come."
        );
        let running = RuleState {
            control: Some(Default::default()),
            total: 300,
            ..Default::default()
        };
        assert_eq!(running.counts_line(), Some(frame_memo::COUNTS_SO_FAR));
        assert_eq!(RuleState::default().counts_line(), None);
    }

    #[test]
    fn choosing_a_list_in_a_new_window_makes_the_catalogue_workflows() {
        let context = egui::Context::default();
        let mut app = crate::gui_v2::tests::fixture(&context);
        app.native_workflows = None;
        app.ensure_catalogue_workflows(&context);
        assert!(app.native_workflows.is_some());
    }

    /// Reviewer B D3: the kept line is appended to failures and "not started",
    /// never replacing them.
    #[test]
    fn the_kept_line_is_appended_and_never_swallows_failures() {
        let kept = vec![(
            std::path::PathBuf::from("/nonexistent/Game.7z"),
            String::new(),
        )];
        let said = with_kept_line(
            "Renamed 0 games (0 files). 1 could not be renamed.".into(),
            &kept,
            false,
        );
        assert!(said.starts_with("Renamed 0 games"), "{said}");
        assert!(said.contains("could not be renamed"), "{said}");
        assert!(said.contains("1 kept their file name"), "{said}");
        let alone = with_kept_line("ignored".into(), &kept, true);
        assert!(alone.contains("Nothing was renamed."), "{alone}");
        assert!(!alone.contains("ignored"), "{alone}");
    }

    /// Find and replace previews and renames games with no catalogue match
    /// and no master ROM root, on the worker, and reports the outcome.
    #[test]
    fn find_and_replace_renames_games_without_a_catalogue_identity() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        std::fs::create_dir_all(root.join("nes")).unwrap();
        let game = root.join("nes").join("zelda_FINAL v2.nes");
        std::fs::write(&game, b"NES\x1a synthetic").unwrap();
        let database = temp.path().join("library.sqlite3");
        let mut db = archivefs_core::Database::open_or_create(&database).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let archive = archivefs_core::Archive::from_path_in_root(&game, &root).unwrap();
        let id = db
            .upsert_archive(folder, &root, &archive)
            .unwrap()
            .archive_id;
        db.set_manual_platform(id, "nes").unwrap();
        drop(db);

        let mut state = RuleState {
            kind: RuleKind::FindReplace,
            find: "_FINAL v2".into(),
            replace: "".into(),
            paths: Some((database, temp.path().join("journal"), Default::default())),
            ..Default::default()
        };
        state.start_preview(vec![RuleGame {
            path: game.clone(),
            title: "zelda_FINAL v2".into(),
            platform: "NES".into(),
        }]);
        let wait = |state: &mut RuleState| {
            for _ in 0..200 {
                let done = state.poll();
                if !state.busy() {
                    return done;
                }
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            panic!("worker did not finish");
        };
        wait(&mut state);
        assert_eq!(
            state.ready_count(),
            1,
            "{:?}",
            state.rows[0].preview.as_ref().err()
        );
        assert!(game.exists(), "a preview changes nothing");
        state.start_apply();
        let renamed = wait(&mut state).expect("apply finished");
        assert_eq!(renamed, vec![game.clone()]);
        assert!(root.join("nes").join("zelda.nes").exists() && !game.exists());
        assert!(
            state
                .message
                .as_deref()
                .unwrap()
                .starts_with("Renamed 1 game (1 file).")
        );
    }

    pub(super) struct Fixture {
        pub(super) temp: tempfile::TempDir,
        pub(super) root: std::path::PathBuf,
        pub(super) database: std::path::PathBuf,
    }

    /// A library with one game per `(folder, file)` (the folder inside `nes`).
    fn fixture(games: &[(&str, &str)]) -> (Fixture, Vec<RuleGame>) {
        fixture_with(games, &[])
    }

    /// As [`fixture`], with given text for some files (sheets) written first.
    pub(super) fn fixture_with(
        games: &[(&str, &str)],
        contents: &[(&str, &str)],
    ) -> (Fixture, Vec<RuleGame>) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        std::fs::create_dir_all(root.join("nes")).unwrap();
        let database = temp.path().join("library.sqlite3");
        let mut db = archivefs_core::Database::open_or_create(&database).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let mut out = Vec::new();
        for (dir, file) in games {
            let folder_path = if dir.is_empty() {
                root.join("nes")
            } else {
                root.join("nes").join(dir)
            };
            std::fs::create_dir_all(&folder_path).unwrap();
            let path = folder_path.join(file);
            let text = contents.iter().find(|(name, _)| name == file).map_or_else(
                || format!("NES\x1a synthetic {file}"),
                |(_, t)| t.to_string(),
            );
            std::fs::write(&path, text).unwrap();
            // A loose sheet is catalogued only after strict disc inspection;
            // these synthetic ones are stored as plain game images.
            let archive =
                archivefs_core::Archive::from_path_in_root(&path, &root).unwrap_or_else(|| {
                    let metadata = std::fs::symlink_metadata(&path).unwrap();
                    archivefs_core::Archive {
                        path: path.clone(),
                        kind: archivefs_core::ArchiveKind::DirectGameImage,
                        identity: archivefs_core::ArchiveIdentity::from_path(
                            &path,
                            &root,
                            Some(&metadata),
                        ),
                        health: archivefs_core::ArchiveHealth::Pending,
                    }
                });
            let id = db
                .upsert_archive(folder, &root, &archive)
                .unwrap()
                .archive_id;
            db.set_manual_platform(id, "nes").unwrap();
            out.push(RuleGame {
                title: path.file_stem().unwrap().to_string_lossy().into_owned(),
                path,
                platform: "NES".into(),
            });
        }
        (
            Fixture {
                temp,
                root,
                database,
            },
            out,
        )
    }

    pub(super) fn wait(state: &mut RuleState) -> Option<Vec<std::path::PathBuf>> {
        for _ in 0..2400 {
            let done = state.poll();
            if !state.busy() {
                return done;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        panic!("worker did not finish");
    }

    /// A game in a collection archive is never offered a file rename; its
    /// title can be changed, the file stays, and the change is recorded.
    #[test]
    fn a_collection_archive_game_gets_a_title_and_keeps_its_file() {
        use archivefs_core::library_titles::{TitleState, title_receipts};
        let (f, games) = fixture(&[("ratarmount", "gamez.nes"), ("", "plain_FINAL.nes")]);
        let inside = games[0].path.clone();
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "z".into();
        state.replace = " Z".into();
        state.start_preview(games);
        wait(&mut state);
        let row = state.rows.iter().find(|r| r.source == inside).unwrap();
        assert!(row.preview.is_err(), "no file rename is offered");
        assert_eq!(state.ready_count(), 0);
        // The rule itself offers a bulk title; no file is offered for rename.
        let pending = titles::pending(&state.rows, &state.excluded, state.kind, &state.titles);
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].2.text(), "game Z");

        state
            .titles
            .typed
            .insert(inside.clone(), "Game Z (USA)".into());
        state.start_title_changes();
        // The changed games are reported on the poll that collects the change,
        // while the refreshed preview is still being built.
        let mut changed = None;
        for _ in 0..2400 {
            changed = changed.or(state.poll());
            if !state.busy() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert_eq!(changed, Some(vec![inside.clone()]));
        assert!(inside.exists());
        let db = archivefs_core::Database::open_read_only(&f.database).unwrap();
        let title = db
            .load_archives()
            .unwrap()
            .into_iter()
            .find(|a| a.absolute_path == inside)
            .unwrap()
            .display_name;
        assert_eq!(title, "Game Z (USA)");
        let row = state.rows.iter().find(|r| r.source == inside).unwrap();
        assert_eq!(row.title, "Game Z (USA)");
        let receipts = title_receipts(&f.temp.path().join("title-changes"));
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].state, TitleState::Applied);
    }

    /// A 7z or RAR nobody has checked keeps its file name in Rename by rule;
    /// its title (only) changes, with its own Undo. A loose file of
    /// the same rule is still renamed.
    #[test]
    fn a_7z_and_a_rar_keep_their_file_names_and_only_their_titles_change() {
        use archivefs_core::library_titles::{TitleState, title_receipts};
        let (f, games) = fixture(&[
            ("", "Old_FINAL.7z"),
            ("", "Other_FINAL.rar"),
            ("", "Plain_FINAL.nes"),
        ]);
        let seven = games[0].path.clone();
        let rar = games[1].path.clone();
        let plain = games[2].path.clone();
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_FINAL".into();
        state.replace = "".into();
        state.start_preview(games);
        wait(&mut state);
        for archive in [&seven, &rar] {
            let row = state.rows.iter().find(|r| &r.source == archive).unwrap();
            assert_eq!(
                row.preview.as_ref().err(),
                Some(&archivefs_core::dat::single_archive_rename::TitleOnly::NotIdentified.row()),
                "no file rename is offered for {archive:?}"
            );
        }
        assert_eq!(state.ready_count(), 1, "only the loose file is renamed");
        let pending = titles::pending(&state.rows, &state.excluded, state.kind, &state.titles);
        assert_eq!(pending.len(), 2, "both archives are offered a new title");

        state.start_title_changes();
        for _ in 0..2400 {
            state.poll();
            if !state.busy() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        assert!(seven.exists() && rar.exists(), "the file names stay");
        let receipts_dir = f.temp.path().join("title-changes");
        let receipts = title_receipts(&receipts_dir);
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].state, TitleState::Applied);
        let title_of = |path: &std::path::Path| {
            archivefs_core::Database::open_read_only(&f.database)
                .unwrap()
                .load_archives()
                .unwrap()
                .into_iter()
                .find(|a| a.absolute_path == path)
                .unwrap()
                .display_name
        };
        assert_eq!(title_of(&seven), "Old");
        // Undo puts the titles back; the files never moved.
        let mut db = archivefs_core::Database::open_or_create(&f.database).unwrap();
        db.undo_title_changes(&receipts_dir, &receipts[0].id)
            .unwrap();
        drop(db);
        assert_eq!(title_of(&seven), "Old_FINAL");
        assert!(seven.exists() && rar.exists() && plain.exists());
    }

    pub(super) fn state_for(f: &Fixture) -> RuleState {
        RuleState {
            paths: Some((
                f.database.clone(),
                f.temp.path().join("journal"),
                Default::default(),
            )),
            ..Default::default()
        }
    }

    /// "Also rename a game's own folder" renames a game that has a folder of
    /// its own to itself and keeps the folder of one that shares it, saying why.
    #[test]
    fn the_folder_option_renames_own_folders_and_keeps_shared_ones() {
        let (f, games) = fixture(&[("Alpha_FINAL", "Alpha_FINAL.nes"), ("", "Beta_FINAL.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_FINAL".into();
        state.with_folder = true;
        state.start_preview(games);
        wait(&mut state);
        assert_eq!(state.ready_count(), 2, "{:?}", state.rows);
        let kept = state.rows[1].preview.as_ref().unwrap();
        assert!(
            kept.notes
                .iter()
                .any(|note| note.contains("folder is kept")),
            "{:?}",
            kept.notes
        );
        state.start_apply();
        wait(&mut state);
        assert!(f.root.join("nes").join("Alpha").join("Alpha.nes").exists());
        assert!(!f.root.join("nes").join("Alpha_FINAL").exists());
        assert!(f.root.join("nes").join("Beta.nes").exists());
    }

    /// "Keep the library title as it is" leaves the shown title alone.
    #[test]
    fn the_keep_title_option_leaves_the_library_title_as_it_is() {
        let (f, games) = fixture(&[("", "Gamma_FINAL.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_FINAL".into();
        state.keep_title = true;
        state.start_preview(games);
        wait(&mut state);
        state.start_apply();
        wait(&mut state);
        let db = archivefs_core::Database::open_read_only(&f.database).unwrap();
        let id = db
            .find_archive_id_by_absolute_path(&f.root.join("nes").join("Gamma.nes"))
            .unwrap()
            .expect("renamed game keeps its library entry");
        let title: String = rusqlite::Connection::open(&f.database)
            .unwrap()
            .query_row("SELECT display_name FROM archives WHERE id=?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        assert!(title.starts_with("Gamma_FINAL"), "{title}");
    }

    /// "Catalogue name" as the source for all games: a game with no verified
    /// check is listed with the reason and is not renamed.
    #[test]
    fn the_catalogue_source_lists_a_game_with_no_verified_name_with_its_reason() {
        let (f, games) = fixture(&[("", "Delta.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::Catalogue;
        state.start_preview(games);
        wait(&mut state);
        assert_eq!(state.ready_count(), 0);
        let why = state.rows[0].preview.as_ref().err().unwrap();
        assert!(why.contains("No verified catalogue name"), "{why}");
    }

    pub(super) fn card_frame(
        ctx: &egui::Context,
        state: &mut RuleState,
        events: Vec<egui::Event>,
    ) -> (egui::FullOutput, CardActions) {
        let mut actions = CardActions::default();
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 1600.0),
            )),
            events,
            ..Default::default()
        };
        let output = ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                let found = show_rule_card(ui, state, true, false, &mut |_, _, _, _| None);
                actions.preview |= found.preview;
                actions.apply |= found.apply;
                actions.undo |= found.undo;
                actions.rechoose |= found.rechoose;
                actions.check_games |= found.check_games;
                actions.read_again |= found.read_again;
                actions.open_catalogues |= found.open_catalogues;
            });
        });
        (output, actions)
    }

    /// The card inside a scrolling page, as on the Rename Games page, in a
    /// window of `pixels` at UI scale `zoom`.
    fn page_frame(
        ctx: &egui::Context,
        state: &mut RuleState,
        pixels: egui::Vec2,
        zoom: f32,
    ) -> egui::FullOutput {
        ctx.set_zoom_factor(zoom);
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(egui::Pos2::ZERO, pixels / zoom)),
            ..Default::default()
        };
        ctx.run(input, |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                // Scrolled to the end, where the list and the button are.
                egui::ScrollArea::vertical()
                    .stick_to_bottom(true)
                    .show(ui, |ui| {
                        show_rule_card(ui, state, true, false, &mut |_, _, _, _| None);
                    });
            });
        })
    }

    pub(super) fn all_text_rects(output: &egui::FullOutput, prefix: &str) -> Vec<egui::Rect> {
        fn walk(shape: &egui::Shape, prefix: &str, out: &mut Vec<egui::Rect>) {
            match shape {
                egui::Shape::Text(text) if text.galley.text().starts_with(prefix) => {
                    out.push(text.galley.rect.translate(text.pos.to_vec2()));
                }
                egui::Shape::Vec(nested) => nested.iter().for_each(|s| walk(s, prefix, out)),
                _ => {}
            }
        }
        let mut out = Vec::new();
        output
            .shapes
            .iter()
            .for_each(|c| walk(&c.shape, prefix, &mut out));
        out
    }

    /// A short window (1600x900) at 80% and 150%: the preview list keeps at
    /// least its minimum height (several rows, not a one-row sliver), and the
    /// Rename button sits below the list, never over it.
    #[test]
    fn the_preview_list_keeps_its_rows_and_the_button_never_overlaps_it() {
        for zoom in [0.8_f32, 1.5] {
            let mut state = RuleState {
                rows: (0..300).map(|n| synthetic_row(n, Vec::new())).collect(),
                ..Default::default()
            };
            let ctx = egui::Context::default();
            let size = egui::vec2(1600.0, 900.0);
            for _ in 0..3 {
                page_frame(&ctx, &mut state, size, zoom);
            }
            let output = page_frame(&ctx, &mut state, size, zoom);
            let rows = all_text_rects(&output, "game ");
            let button =
                text_rect(&output, "Rename ").or_else(|| text_rect(&output, "Rename 0 games"));
            assert!(rows.len() >= 3, "only {} rows drawn at {zoom}", rows.len());
            if let Some(button) = button {
                for row in &rows {
                    assert!(
                        row.top() >= button.bottom(),
                        "a row overlaps the Rename button at {zoom}: {row:?} vs {button:?}"
                    );
                }
            }
            let first = rows.iter().map(|r| r.top()).fold(f32::MAX, f32::min);
            let last = rows.iter().map(|r| r.bottom()).fold(f32::MIN, f32::max);
            assert!(
                last - first >= LIST_MIN_HEIGHT * 0.6,
                "the list shows only {:.0} points of rows at {zoom}",
                last - first
            );
        }
    }

    #[test]
    fn the_list_height_uses_the_room_left_and_never_less_than_the_minimum() {
        // Plenty of room: what is left, less the footer.
        assert!(list_height(1125.0, 300.0) > LIST_MIN_HEIGHT);
        assert!(
            (list_height(1125.0, 300.0) - (825.0 - page_kit::TARGET - 3.0 * page_kit::GAP)).abs()
                < 0.01
        );
        // Little or no room (the list starts near or below the window's
        // bottom, as at 150% on 900 px): the minimum, not a sliver.
        assert_eq!(list_height(600.0, 560.0), LIST_MIN_HEIGHT);
        assert_eq!(list_height(600.0, 900.0), LIST_MIN_HEIGHT);
    }

    pub(super) fn text_rect(output: &egui::FullOutput, needle: &str) -> Option<egui::Rect> {
        fn find(shape: &egui::Shape, needle: &str) -> Option<egui::Rect> {
            match shape {
                egui::Shape::Text(text) if text.galley.text().contains(needle) => {
                    Some(text.galley.rect.translate(text.pos.to_vec2()))
                }
                egui::Shape::Vec(nested) => nested.iter().find_map(|s| find(s, needle)),
                _ => None,
            }
        }
        output.shapes.iter().find_map(|c| find(&c.shape, needle))
    }

    /// Clicks the button whose text contains `label`; returns what it asked for.
    pub(super) fn click(ctx: &egui::Context, state: &mut RuleState, label: &str) -> CardActions {
        let (output, _) = card_frame(ctx, state, Vec::new());
        let at = text_rect(&output, label)
            .unwrap_or_else(|| panic!("no '{label}' on the page"))
            .center();
        let mut total = CardActions::default();
        for events in [
            vec![egui::Event::PointerMoved(at)],
            vec![egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            }],
            vec![egui::Event::PointerButton {
                pos: at,
                button: egui::PointerButton::Primary,
                pressed: false,
                modifiers: Default::default(),
            }],
            Vec::new(),
        ] {
            let (_, found) = card_frame(ctx, state, events);
            total.preview |= found.preview;
            total.apply |= found.apply;
            total.undo |= found.undo;
            total.check_games |= found.check_games;
            total.read_again |= found.read_again;
        }
        total
    }

    fn history_files(f: &Fixture) -> usize {
        std::fs::read_dir(f.temp.path().join("journal"))
            .map(|dir| {
                dir.flatten()
                    .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
                    .count()
            })
            .unwrap_or(0)
    }

    /// The unified page: one verified-catalogue game and one rule-renamed
    /// game in ONE preview, ONE Apply, ONE History entry, ONE Undo.
    #[test]
    fn one_preview_holds_a_verified_game_and_a_rule_game_with_one_apply_and_one_undo() {
        use archivefs_core::dat::rom_organisation::name_sources::CandidateName;
        let (f, games) = fixture(&[("", "alpha_X.nes"), ("", "beta_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.overrides.insert(
            games[0].path.clone(),
            NameSource::Candidate(CandidateName {
                stem: "Alpha The Verified".into(),
                label: "Verified catalogue".into(),
                status: CandidateStatus::Applicable,
                audited: None,
                disc_tracks: Vec::new(),
            }),
        );
        state.start_preview(games.clone());
        wait(&mut state);
        let ctx = egui::Context::default();
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "Alpha The Verified.nes").is_some());
        assert!(text_rect(&output, "beta.nes").is_some());
        assert!(text_rect(&output, "Ready to rename: 2").is_some());
        let asked = click(&ctx, &mut state, "Rename 2 games");
        assert!(!asked.apply && state.confirming, "it asks first");
        click(&ctx, &mut state, "Cancel");
        assert!(!state.confirming && f.root.join("nes").join("beta_X.nes").exists());
        click(&ctx, &mut state, "Rename 2 games");
        let asked = click(&ctx, &mut state, "Yes, rename 2 games");
        assert!(asked.apply, "one Apply button, then the answer");
        state.start_apply();
        wait(&mut state);
        assert!(f.root.join("nes").join("Alpha The Verified.nes").exists());
        assert!(f.root.join("nes").join("beta.nes").exists());
        assert_eq!(history_files(&f), 1, "one History entry");
        let asked = click(&ctx, &mut state, "Undo this rename");
        assert!(asked.undo, "one Undo button");
        state.start_undo();
        wait(&mut state);
        assert!(games[0].path.exists() && games[1].path.exists());
        assert!(!f.root.join("nes").join("beta.nes").exists());
    }

    /// Covers, manuals and the folder's gamelist follow a bulk rename from
    /// this page, and its Undo.
    #[test]
    fn artwork_beside_the_games_follows_the_bulk_rename_and_its_undo() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        let nes = root.join("nes");
        std::fs::create_dir_all(nes.join("covers")).unwrap();
        std::fs::create_dir_all(nes.join("manuals")).unwrap();
        let game = nes.join("zelda_old.nes");
        std::fs::write(&game, b"NES\x1a synthetic").unwrap();
        std::fs::write(nes.join("covers/zelda_old.png"), b"cover").unwrap();
        std::fs::write(nes.join("manuals/zelda_old.pdf"), b"manual").unwrap();
        let list = "<gameList><game><path>./zelda_old.nes</path>\
                    <image>./covers/zelda_old.png</image></game></gameList>";
        std::fs::write(nes.join("gamelist.xml"), list).unwrap();
        let database = temp.path().join("library.sqlite3");
        let mut db = archivefs_core::Database::open_or_create(&database).unwrap();
        db.register_source_folders(std::slice::from_ref(&root))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let archive = archivefs_core::Archive::from_path_in_root(&game, &root).unwrap();
        let id = db
            .upsert_archive(folder, &root, &archive)
            .unwrap()
            .archive_id;
        db.set_manual_platform(id, "nes").unwrap();
        drop(db);
        let mut state = RuleState {
            kind: RuleKind::FindReplace,
            find: "_old".into(),
            replace: "".into(),
            paths: Some((database, temp.path().join("journal"), Default::default())),
            ..Default::default()
        };
        state.start_preview(vec![RuleGame {
            path: game.clone(),
            title: "zelda_old".into(),
            platform: "NES".into(),
        }]);
        wait(&mut state);
        state.start_apply();
        wait(&mut state);
        let message = state.message.clone().unwrap();
        assert!(nes.join("covers/zelda.png").is_file(), "{message}");
        assert!(nes.join("manuals/zelda.pdf").is_file(), "{message}");
        let written = std::fs::read_to_string(nes.join("gamelist.xml")).unwrap();
        assert!(written.contains("./zelda.nes") && written.contains("covers/zelda.png"));
        state.start_undo();
        wait(&mut state);
        assert!(game.is_file());
        assert!(nes.join("covers/zelda_old.png").is_file());
        assert!(nes.join("manuals/zelda_old.pdf").is_file());
        assert_eq!(
            std::fs::read_to_string(nes.join("gamelist.xml")).unwrap(),
            list
        );
    }

    /// Two games that trade names, each with a cover and a screenshot in the
    /// folders beside them: the pictures go with their games, and one Undo
    /// puts games and pictures back (the pictures stayed swapped before).
    #[test]
    fn the_artwork_of_games_that_trade_names_follows_and_one_undo_puts_it_back() {
        use archivefs_core::dat::rom_organisation::name_sources::CandidateName;
        let (f, games) = fixture(&[("", "alpha.nes"), ("", "beta.nes")]);
        let nes = f.root.join("nes");
        for folder in ["covers", "screenshots"] {
            std::fs::create_dir_all(nes.join(folder)).unwrap();
            for name in ["alpha", "beta"] {
                std::fs::write(
                    nes.join(folder).join(format!("{name}.png")),
                    format!("{folder} of {name}"),
                )
                .unwrap();
            }
        }
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "never-matches".into();
        for (game, stem) in [(&games[0], "beta"), (&games[1], "alpha")] {
            state.overrides.insert(
                game.path.clone(),
                NameSource::Candidate(CandidateName {
                    stem: stem.into(),
                    label: "Verified catalogue".into(),
                    status: CandidateStatus::Applicable,
                    audited: None,
                    disc_tracks: Vec::new(),
                }),
            );
        }
        let listing = |nes: &std::path::Path| {
            let mut out = std::collections::BTreeMap::new();
            for folder in ["", "covers", "screenshots"] {
                for entry in std::fs::read_dir(nes.join(folder)).unwrap().flatten() {
                    if entry.path().is_file() {
                        out.insert(
                            format!("{folder}/{}", entry.file_name().to_string_lossy()),
                            std::fs::read_to_string(entry.path()).unwrap_or_default(),
                        );
                    }
                }
            }
            out
        };
        let before = listing(&nes);
        state.start_preview(games.clone());
        wait(&mut state);
        state.apply_chunk = 1;
        state.start_apply();
        wait(&mut state);
        let applied = state.message.clone().unwrap();
        assert!(applied.contains("4 artwork or manual file(s)"), "{applied}");
        let applied = listing(&nes);
        assert_ne!(applied, before, "{:?}", state.message);
        assert_eq!(applied["covers/alpha.png"], "covers of beta");
        assert_eq!(applied["screenshots/beta.png"], "screenshots of alpha");
        state.start_undo();
        wait(&mut state);
        let undone = state.message.clone().unwrap();
        assert!(undone.contains("4 artwork or manual file(s)"), "{undone}");
        assert_eq!(listing(&nes), before, "{:?}", state.message);
    }

    /// The same put back from History: its Undo looked only at which files
    /// stand where, and after a trade every old name holds a file again, so
    /// most of the moves were taken as not done.
    #[test]
    fn the_artwork_of_games_that_trade_names_goes_back_with_an_undo_from_history() {
        use archivefs_core::dat::rom_organisation::name_sources::CandidateName;
        let (f, games) = fixture(&[("", "alpha.nes"), ("", "beta.nes")]);
        let nes = f.root.join("nes");
        for folder in ["covers", "screenshots"] {
            std::fs::create_dir_all(nes.join(folder)).unwrap();
            for name in ["alpha", "beta"] {
                std::fs::write(
                    nes.join(folder).join(format!("{name}.png")),
                    format!("{folder} of {name}"),
                )
                .unwrap();
            }
        }
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "never-matches".into();
        for (game, stem) in [(&games[0], "beta"), (&games[1], "alpha")] {
            state.overrides.insert(
                game.path.clone(),
                NameSource::Candidate(CandidateName {
                    stem: stem.into(),
                    label: "Verified catalogue".into(),
                    status: CandidateStatus::Applicable,
                    audited: None,
                    disc_tracks: Vec::new(),
                }),
            );
        }
        let listing = |nes: &std::path::Path| {
            let mut out = std::collections::BTreeMap::new();
            for folder in ["", "covers", "screenshots"] {
                for entry in std::fs::read_dir(nes.join(folder)).unwrap().flatten() {
                    if entry.path().is_file() {
                        out.insert(
                            format!("{folder}/{}", entry.file_name().to_string_lossy()),
                            std::fs::read_to_string(entry.path()).unwrap_or_default(),
                        );
                    }
                }
            }
            out
        };
        let before = listing(&nes);
        state.start_preview(games.clone());
        wait(&mut state);
        state.apply_chunk = 1;
        state.start_apply();
        wait(&mut state);
        assert_ne!(listing(&nes), before, "{:?}", state.message);
        let journal = f.temp.path().join("journal");
        let record = archivefs_core::dat::rename_apply::journal::list_journals(&journal)
            .0
            .into_iter()
            .find(|one| one.transaction_id == state.last_transaction[0])
            .unwrap();
        let mut page = crate::rom_organisation_page::RomOrganisationPageState::default();
        page.configure_for_test(f.root.clone(), journal);
        page.select_history_transaction(&record);
        page.rollback();
        assert_eq!(listing(&nes), before, "{:?}", page.result_message());
    }

    /// Undo stopped after the games came back but before the artwork did (the
    /// app closed): pressing Undo again, or the next start, finishes it.
    #[test]
    fn an_undo_cut_short_is_finished_later() {
        use archivefs_core::dat::rom_organisation::playlist_follow as follow;
        let (f, games) = fixture(&[("", "zelda_old.nes")]);
        let nes = f.root.join("nes");
        std::fs::create_dir_all(nes.join("covers")).unwrap();
        std::fs::write(nes.join("covers/zelda_old.png"), b"cover").unwrap();
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_old".into();
        state.start_preview(games.clone());
        wait(&mut state);
        state.start_apply();
        wait(&mut state);
        assert!(nes.join("covers/zelda.png").is_file());
        let journal = f.temp.path().join("journal");
        let id = state.last_transaction[0].clone();
        // The core Undo alone: the games go back and nothing follows.
        archivefs_core::dat::rom_organisation::game_rename::undo_rename_by_id(
            &journal,
            &id,
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        assert!(games[0].path.is_file() && nes.join("covers/zelda.png").is_file());
        let line = follow::finish_follows(None, &journal, None);
        assert!(nes.join("covers/zelda_old.png").is_file(), "{line:?}");
        assert!(!nes.join("covers/zelda.png").exists());
        assert_eq!(follow::finish_follows(None, &journal, None), None);
    }

    /// The owner's psx shape: a one-entry playlist beside its disc image, with
    /// covers, a manual and a gamelist named after it. Renaming the game
    /// renames all of it together, and one Undo puts it all back.
    #[test]
    fn a_psx_game_with_a_one_entry_playlist_keeps_its_media_and_undoes_cleanly() {
        let (f, games) = fixture_with(
            &[("", "Crash (USA).chd"), ("", "Crash (USA).m3u")],
            &[("Crash (USA).m3u", "Crash (USA).chd\n")],
        );
        let nes = f.root.join("nes");
        for dir in ["covers", "manuals"] {
            std::fs::create_dir_all(nes.join(dir)).unwrap();
        }
        std::fs::write(nes.join("covers/Crash (USA).png"), b"cover").unwrap();
        std::fs::write(nes.join("manuals/Crash (USA).pdf"), b"manual").unwrap();
        let list = "<gameList><game><path>./Crash (USA).m3u</path><name>Crash</name>\
<image>./covers/Crash (USA).png</image><manual>./manuals/Crash (USA).pdf</manual></game></gameList>";
        std::fs::write(nes.join("gamelist.xml"), list).unwrap();
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "(USA)".into();
        state.replace = "(Europe)".into();
        state.start_preview(games[..1].to_vec());
        wait(&mut state);
        assert_eq!(
            state.ready_count(),
            1,
            "{:?}",
            state.rows[0].preview.as_ref().err()
        );
        state.start_apply();
        wait(&mut state);
        assert!(nes.join("Crash (Europe).chd").is_file());
        assert_eq!(
            std::fs::read_to_string(nes.join("Crash (Europe).m3u")).unwrap(),
            "Crash (Europe).chd\n"
        );
        assert!(nes.join("covers/Crash (Europe).png").is_file());
        assert!(nes.join("manuals/Crash (Europe).pdf").is_file());
        let text = std::fs::read_to_string(nes.join("gamelist.xml")).unwrap();
        assert!(
            text.contains("./Crash (Europe).m3u") && !text.contains("(USA)"),
            "{text}"
        );
        assert_eq!(history_files(&f), 1);
        state.start_undo();
        wait(&mut state);
        assert!(nes.join("Crash (USA).chd").is_file());
        assert!(nes.join("covers/Crash (USA).png").is_file());
        assert!(nes.join("manuals/Crash (USA).pdf").is_file());
        assert_eq!(
            std::fs::read_to_string(nes.join("gamelist.xml")).unwrap(),
            list
        );
    }

    /// A multi-disc set is one row that says what else it renames and
    /// rewrites; Apply and Undo treat it as one.
    #[test]
    fn a_disc_set_is_one_row_that_says_what_it_renames_and_undo_puts_it_back() {
        let sheet = |n: u8| {
            format!(
                "FILE \"Final ({n}).bin\" BINARY\n  TRACK 01 MODE2/2352\n    INDEX 01 00:00:00\n"
            )
        };
        let (f, games) = fixture_with(
            &[
                ("", "Final.m3u"),
                ("", "Final (1).cue"),
                ("", "Final (2).cue"),
            ],
            &[
                ("Final.m3u", "Final (1).cue\nFinal (2).cue\n"),
                ("Final (1).cue", &sheet(1)),
                ("Final (2).cue", &sheet(2)),
            ],
        );
        for n in [1, 2] {
            std::fs::write(f.root.join("nes").join(format!("Final ({n}).bin")), "track").unwrap();
        }
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "Final".into();
        state.replace = "Finale".into();
        state.start_preview(games[..1].to_vec());
        wait(&mut state);
        assert_eq!(
            state.ready_count(),
            1,
            "{:?}",
            state.rows[0].preview.as_ref().err()
        );
        let ctx = egui::Context::default();
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "Multi-disc set: 4 other file(s)").is_some());
        assert!(text_rect(&output, "3 sheet(s) are rewritten").is_some());
        state.start_apply();
        wait(&mut state);
        let text = std::fs::read_to_string(f.root.join("nes").join("Finale.m3u")).unwrap();
        assert_eq!(text, "Finale (1).cue\nFinale (2).cue\n");
        assert_eq!(history_files(&f), 1);
        state.start_undo();
        wait(&mut state);
        assert_eq!(
            std::fs::read_to_string(f.root.join("nes").join("Final.m3u")).unwrap(),
            "Final (1).cue\nFinal (2).cue\n"
        );
        assert!(f.root.join("nes").join("Final (2).bin").exists());
    }

    /// A game that cannot be renamed is listed with the reason in words and
    /// is not counted as ready; the others still apply.
    #[test]
    fn a_refused_game_is_listed_with_its_reason_in_words() {
        let (f, games) = fixture(&[("", "one_X.nes"), ("", "two_X.nes"), ("", "two.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.start_preview(games[..2].to_vec());
        wait(&mut state);
        assert_eq!(state.ready_count(), 1);
        let ctx = egui::Context::default();
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "Not renamed:").is_some());
        assert!(text_rect(&output, "Ready to rename: 1").is_some());
    }

    /// The box beside the headings ticks only the page on show, and the page
    /// says that the one Rename button covers every page.
    #[test]
    fn the_heading_checkbox_selects_every_listed_game() {
        let (f, games) = fixture(&[("", "a_X.nes"), ("", "b_X.nes"), ("", "c_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.start_preview(games);
        wait(&mut state);
        state.page_size = 2;
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "every ticked game on all 2 pages").is_some());
        click_named(&ctx, &mut state, "Select all listed games");
        assert_eq!(state.excluded.len(), 3, "every listed row, on every page");
        assert_eq!(state.ready_count(), 0);
    }

    /// A name the rule leaves alone is not something to review.
    #[test]
    fn an_unchanged_name_needs_no_review() {
        let (f, games) = fixture(&[("", "plain.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::Cleanup;
        state.start_preview(games);
        wait(&mut state);
        let ctx = egui::Context::default();
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "No change needed (1)").is_some());
        assert!(text_rect(&output, "Needs review (0)").is_some());
        assert!(text_rect(&output, "Not renamed:").is_none());
    }

    /// The longest status word must not push its row out of the columns.
    #[test]
    fn unchanged_rows_keep_the_same_columns_as_ready_ones() {
        let (f, games) = fixture(&[("", "plain.nes"), ("", "two__spaces_here.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::Cleanup;
        state.start_preview(games);
        wait(&mut state);
        let ctx = egui::Context::default();
        card_frame(&ctx, &mut state, Vec::new());
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "No change needed (1)").is_some());
        let buttons: Vec<f32> = output
            .shapes
            .iter()
            .filter_map(|clipped| match &clipped.shape {
                egui::Shape::Text(text) if text.galley.text() == "\u{2026}" => Some(text.pos.x),
                _ => None,
            })
            .collect();
        assert_eq!(buttons.len(), 2, "{buttons:?}");
        assert!((buttons[0] - buttons[1]).abs() < 1.0, "{buttons:?}");
    }

    /// The button for a title of one's own stands under the name: beside it,
    /// it pushed the "\u{2026}" menu, where a name is typed, out of the window.
    #[test]
    fn games_no_catalogue_knows_keep_their_menu_in_sight() {
        let (f, games) = fixture(&[("", "plain.nes"), ("", "two__spaces_here.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::Cleanup;
        state.start_preview(games);
        wait(&mut state);
        let menus = |state: &mut RuleState| {
            let ctx = egui::Context::default();
            card_frame(&ctx, state, Vec::new());
            let (output, _) = card_frame(&ctx, state, Vec::new());
            let menus: Vec<f32> = output
                .shapes
                .iter()
                .filter_map(|clipped| match &clipped.shape {
                    egui::Shape::Text(text) if text.galley.text() == "\u{2026}" => Some(text.pos.x),
                    _ => None,
                })
                .collect();
            let offered = text_rect(&output, "Give it a title yourself").is_some();
            (menus, offered)
        };
        let (before, offered) = menus(&mut state);
        assert!(!offered);
        assert_eq!(before.len(), 2, "{before:?}");
        let sources: Vec<std::path::PathBuf> =
            state.rows.iter().map(|row| row.source.clone()).collect();
        for source in sources {
            state
                .check_games
                .set_outcome(source, check_games::GameOutcome::NotInCatalogue);
        }
        let (after, offered) = menus(&mut state);
        assert!(offered, "the button is drawn");
        assert_eq!(after.len(), 2, "{after:?}");
        for (x, was) in after.iter().zip(&before) {
            assert!((x - was).abs() < 1.0, "{after:?} {before:?}");
        }
    }

    /// At 80% and 150% the header actions and chips are all drawn, inside the
    /// page, and none overlaps another.
    #[test]
    fn the_card_does_not_clip_or_overlap_at_80_and_150_percent() {
        for zoom in [0.8_f32, 1.5] {
            let (f, games) = fixture(&[("", "a_X.nes"), ("", "b_X.nes")]);
            let mut state = state_for(&f);
            state.kind = RuleKind::FindReplace;
            state.find = "_X".into();
            state.start_preview(games);
            wait(&mut state);
            let ctx = egui::Context::default();
            ctx.set_zoom_factor(zoom);
            card_frame(&ctx, &mut state, Vec::new());
            let (output, _) = card_frame(&ctx, &mut state, Vec::new());
            // The setup is folded into one line over a preview.
            assert_drawn(
                &output,
                &["Change rule", "Ready to rename: 2", "Rename 2 games"],
                zoom,
            );
            assert!(text_rect(&output, "Check names").is_none());
            // Change opens it again, with nothing removed.
            click(&ctx, &mut state, "Change rule");
            card_frame(&ctx, &mut state, Vec::new());
            let (output, _) = card_frame(&ctx, &mut state, Vec::new());
            assert_drawn(
                &output,
                &[
                    "Find and replace",
                    "Template",
                    "Tidy up names",
                    "Catalogue name",
                    "Check names",
                    "Ready to rename: 2",
                    "Rename 2 games",
                ],
                zoom,
            );
        }
    }

    /// Every label is on the page, inside it, and clear of the others.
    fn assert_drawn(output: &egui::FullOutput, labels: &[&str], zoom: f32) {
        let screen = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(1200.0, 1600.0));
        let rects: Vec<_> = labels
            .iter()
            .map(|label| {
                let rect =
                    text_rect(output, label).unwrap_or_else(|| panic!("{label} missing at {zoom}"));
                assert!(
                    screen.contains_rect(rect),
                    "{label} is clipped at {zoom}: {rect:?}"
                );
                rect
            })
            .collect();
        for (i, a) in rects.iter().enumerate() {
            for (j, b) in rects.iter().enumerate().skip(i + 1) {
                assert!(
                    !a.intersects(*b),
                    "{} overlaps {} at {zoom}",
                    labels[i],
                    labels[j]
                );
            }
        }
    }

    fn expire(state: &mut RuleState) {
        state.previewed_at = std::time::Instant::now()
            .checked_sub(archivefs_core::dat::rom_organisation::game_rename::APPROVAL_LIFETIME)
            .and_then(|t| t.checked_sub(std::time::Duration::from_secs(60)));
    }

    /// An expired preview is rebuilt on the worker with the same choices;
    /// when it comes out identical, Apply goes ahead with a fresh approval
    /// and the person's exclusions are kept.
    #[test]
    fn an_expired_identical_preview_is_rebuilt_and_applied_keeping_exclusions() {
        let (f, games) = fixture(&[("", "old_X.nes"), ("", "stay_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.start_preview(games.clone());
        wait(&mut state);
        state.excluded.insert(games[1].path.clone());
        expire(&mut state);
        state.start_apply();
        wait(&mut state);
        wait(&mut state);
        assert!(f.root.join("nes").join("old.nes").exists());
        assert!(games[1].path.exists(), "the excluded game stayed out");
    }

    /// When the rebuilt preview differs, nothing is applied, the new preview
    /// is shown in plain words and every choice is kept.
    #[test]
    fn an_expired_preview_that_changed_is_shown_again_and_keeps_choices() {
        let (f, games) = fixture(&[("", "old_X.nes"), ("", "stay_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.start_preview(games.clone());
        wait(&mut state);
        state.excluded.insert(games[1].path.clone());
        // Something changes on disk after the person looked.
        std::fs::write(f.root.join("nes").join("old.nes"), b"taken").unwrap();
        expire(&mut state);
        state.start_apply();
        wait(&mut state);
        assert!(
            state
                .message
                .as_deref()
                .unwrap()
                .contains("Something changed since you looked"),
            "{:?}",
            state.message
        );
        assert!(games[0].path.exists(), "nothing was renamed");
        assert!(state.excluded.contains(&games[1].path), "choices kept");
        assert!(!state.rows.is_empty(), "the new preview is on show");
    }

    /// A large apply runs in whole batches; Cancel stops before the next
    /// batch, never inside one, and one Undo puts every applied batch back.
    #[test]
    fn apply_in_batches_can_be_cancelled_between_batches_and_one_undo_restores_all() {
        let (f, games) = fixture(&[("", "a_X.nes"), ("", "b_X.nes"), ("", "c_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.apply_chunk = 1;
        state.start_preview(games.clone());
        wait(&mut state);
        state.start_apply();
        state.cancel_apply();
        wait(&mut state);
        let renamed = ["a", "b", "c"]
            .iter()
            .filter(|n| f.root.join("nes").join(format!("{n}.nes")).exists())
            .count();
        let untouched = games.iter().filter(|g| g.path.exists()).count();
        assert_eq!(renamed + untouched, 3, "every game is whole, old or new");
        assert_eq!(state.last_transaction.len(), renamed);
        if renamed > 0 {
            state.start_undo();
            wait(&mut state);
            assert!(
                games.iter().all(|g| g.path.exists()),
                "one Undo restores all"
            );
        }
    }

    /// Review 2026-12-25 F1/A4: another EmuWiz program keeps the writer gate
    /// closed from just after the first game of a three-step Apply is renamed.
    /// That step is left part-way; the run ends there: the later games are
    /// "not started" and keep their old names, and the stopped step says,
    /// per game, which has its new name. The old loop started the later steps.
    #[test]
    fn a_step_left_part_way_by_a_closed_gate_ends_the_bulk_run() {
        use archivefs_core::dat::rename_apply::{gate_pause, writer_gate};
        let (f, games) = fixture(&[("", "a_X.nes"), ("", "b_X.nes"), ("", "c_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.start_preview(games.clone());
        wait(&mut state);
        let (database, journal, saves) = state.locations().unwrap();
        let db = archivefs_core::Database::open_existing(&database).unwrap();

        // A fake process table: empty (gate open) until the first rename.
        let table = tempfile::tempdir().unwrap();
        writer_gate::set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let first = games[0].path.clone();
        let root = table.path().to_path_buf();
        gate_pause::hooks::BEFORE_CHECKPOINT.with(|hook| {
            *hook.borrow_mut() = Some(Box::new(move || {
                let process = root.join("4970002");
                if !first.exists() && !process.exists() {
                    let binary = root.join("bin").join("emuwiz-cli");
                    std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
                    std::fs::write(&binary, b"binary").unwrap();
                    std::fs::create_dir_all(&process).unwrap();
                    std::os::unix::fs::symlink(&binary, process.join("exe")).unwrap();
                    std::fs::write(
                        process.join("stat"),
                        "4970002 (emuwiz-cli) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 81 0 0",
                    )
                    .unwrap();
                }
            }))
        });
        let pause = gate_pause::GatePause {
            bound: std::time::Duration::from_millis(300),
            poll: std::time::Duration::from_millis(100),
            ..Default::default()
        };
        let control = PreviewControl::default();
        let followed = std::sync::OnceLock::new();
        let done = gate_pause::during(pause, || {
            apply_steps(
                &db,
                &state.rows,
                false,
                1,
                &journal,
                &saves,
                &control,
                &followed,
            )
        });
        gate_pause::hooks::BEFORE_CHECKPOINT.with(|hook| *hook.borrow_mut() = None);
        writer_gate::set_process_root_for_this_thread(None);

        assert_eq!(done.len(), 3, "{done:?}");
        let result = |path: &std::path::Path| {
            done.iter()
                .find(|(source, _)| source == path)
                .map(|(_, result)| result.clone())
                .unwrap()
        };
        let a = result(&games[0].path).unwrap_err();
        assert!(a.starts_with(PART_RENAMED), "{a}");
        assert!(a.contains("1 game has its new name"), "{a}");
        assert!(!games[0].path.exists(), "a has its new name");
        for game in &games[1..] {
            assert_eq!(
                result(&game.path),
                Err(NOT_STARTED.to_string()),
                "{}",
                game.path.display()
            );
            assert!(game.path.exists(), "old name kept: {}", game.path.display());
        }
    }

    /// Window demonstration 2026-12-25: another EmuWiz open from the start
    /// stops the first part as a whole. Its account is told once (one
    /// marker per game, not the message as a failure per game), the run ends
    /// there and nothing is renamed.
    #[test]
    fn a_part_stopped_as_a_whole_is_told_once() {
        use archivefs_core::dat::rename_apply::{gate_pause, writer_gate};
        let (f, games) = fixture(&[("", "a_X.nes"), ("", "b_X.nes"), ("", "c_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.start_preview(games.clone());
        wait(&mut state);
        let (database, journal, saves) = state.locations().unwrap();
        let db = archivefs_core::Database::open_existing(&database).unwrap();
        let table = tempfile::tempdir().unwrap();
        let process = table.path().join("4970003");
        let binary = table.path().join("bin").join("emuwiz-cli");
        std::fs::create_dir_all(binary.parent().unwrap()).unwrap();
        std::fs::write(&binary, b"binary").unwrap();
        std::fs::create_dir_all(&process).unwrap();
        std::os::unix::fs::symlink(&binary, process.join("exe")).unwrap();
        std::fs::write(
            process.join("stat"),
            "4970003 (emuwiz-cli) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 81 0 0",
        )
        .unwrap();
        writer_gate::set_process_root_for_this_thread(Some(table.path().to_path_buf()));
        let pause = gate_pause::GatePause {
            bound: std::time::Duration::from_millis(300),
            poll: std::time::Duration::from_millis(100),
            ..Default::default()
        };
        let control = PreviewControl::default();
        let followed = std::sync::OnceLock::new();
        let done = gate_pause::during(pause, || {
            apply_steps(
                &db,
                &state.rows,
                false,
                1,
                &journal,
                &saves,
                &control,
                &followed,
            )
        });
        writer_gate::set_process_root_for_this_thread(None);
        assert_eq!(done.len(), 3, "{done:?}");
        let first = done[0].1.clone().unwrap_err();
        assert!(first.starts_with(PART_STOPPED), "{first}");
        assert!(
            first.contains("another EmuWiz that could write to this library's folders"),
            "{first}"
        );
        for (path, result) in &done[1..] {
            assert_eq!(result, &Err(NOT_STARTED.to_string()), "{}", path.display());
        }
        assert!(games.iter().all(|g| g.path.exists()), "nothing renamed");
    }

    pub(super) fn synthetic_row(n: usize, candidates: Vec<CandidateName>) -> RuleRow {
        RuleRow {
            source: std::path::PathBuf::from(format!("/library/game {n}.nes")),
            title: format!("game {n}"),
            current: format!("game {n}.nes"),
            proposed: None,
            agreed: (candidates.len() == 1).then(|| candidates[0].clone()),
            candidates,
            preview: Err("Not renamed in this synthetic list.".into()),
            refusal: None,
        }
    }

    /// On read-only storage a game that is already named correctly, an extra
    /// copy and a checked game with no match keep their own reason: only a
    /// game that would be renamed is "cannot be renamed here".
    #[test]
    fn read_only_storage_does_not_relabel_games_with_nothing_to_rename() {
        use archivefs_core::dat::rom_organisation::name_sources as names;
        use archivefs_core::dat::rom_organisation::name_sources::RenameGroup;
        let held = |name: &str, why: String| {
            let mut row = synthetic_row(1, Vec::new());
            row.source = std::path::Path::new("/read-only-test-only").join(name);
            titles::mark_read_only_for_tests(&row.source);
            row.preview = Err(why);
            titles::hold_back_file_rename(&mut row);
            row
        };
        let named = held("named.gb", names::NAME_UNCHANGED.into());
        assert_eq!(named.preview.as_ref().unwrap_err(), names::NAME_UNCHANGED);
        assert_eq!(row_group(&named), RenameGroup::LeftAsIs);
        assert!(unchanged(&named));
        assert_eq!(titles::row_title_only_reason(&named), names::NAME_UNCHANGED);
        let no_match = held("nomatch.gb", names::checked_not_listed("2026-12-26"));
        assert_eq!(row_group(&no_match), RenameGroup::CheckedNoMatch);
        // The page's own read-only reason still groups as such.
        let mut would_rename = synthetic_row(2, Vec::new());
        would_rename.preview = Err(titles::READ_ONLY_SOURCE.into());
        assert_eq!(row_group(&would_rename), RenameGroup::CannotRenameHere);
    }

    /// What the preview says of one 7z stays to be read, whatever it is; a
    /// part of a split one has the reason its name gives.
    #[test]
    fn a_7z_whose_name_is_open_still_asks_for_the_choice() {
        use archivefs_core::dat::rom_organisation::name_sources as names;
        let shown_for = |name: &str, why: &str| {
            let mut row = synthetic_row(1, Vec::new());
            row.source = std::path::Path::new("/library").join(name);
            row.preview = Err(why.into());
            titles::hold_back_file_rename(&mut row);
            row.preview.unwrap_err()
        };
        let shown = |why: &str| shown_for("game 1.7z", why);
        let open = format!("{} (two names)", names::NAME_OPEN);
        assert_eq!(shown(&open), open);
        assert_eq!(shown(names::NO_VERIFIED_NAME), names::NO_VERIFIED_NAME);
        assert_eq!(shown("anything else"), "anything else");
        let part = shown_for("game 1.7z.001", "anything else");
        assert_eq!(part, names::KEEPS_ITS_NAME_ROW);
        // The row in the list says the same, never the reason of a split one.
        let in_row = |name: &str, why: &str| {
            let mut row = synthetic_row(1, Vec::new());
            row.source = std::path::Path::new("/library").join(name);
            row.preview = Err(why.into());
            assert!(titles::row_title_only(&row), "{name}");
            titles::row_title_only_reason(&row).to_string()
        };
        assert!(in_row("game 1.7z", names::NO_VERIFIED_NAME).contains("Check this game first"));
        assert_eq!(in_row("game 1.rar", "anything else"), "anything else");
        assert_eq!(in_row("game 1.7z.001", "x"), names::KEEPS_ITS_NAME_ROW);
        // An extracted game's program file keeps its name for its own reason.
        let mut row = synthetic_row(1, Vec::new());
        row.source = "/library/xbox/Made Up Game/default.xbe".into();
        titles::hold_back_file_rename(&mut row);
        assert_eq!(row.preview.unwrap_err(), names::FOLDER_GAME_ROW);
        // So does one part of a package that comes in several files.
        let mut row = synthetic_row(1, Vec::new());
        row.source = "/library/ps4/UP0000-CUSA00000_00-MADEUPGAME000000-A0100-V0100_1.pkg".into();
        titles::hold_back_file_rename(&mut row);
        assert_eq!(row.preview.unwrap_err(), names::SPLIT_PACKAGE_ROW);
        let mut row = synthetic_row(1, Vec::new());
        row.source = "/library/switch/Made Up Game.nsz".into();
        titles::hold_back_file_rename(&mut row);
        assert_eq!(row.preview.unwrap_err(), names::COMPRESSED_SWITCH_ROW);
    }

    /// Verified games whose catalogue names no files keep their names: that is
    /// said once and quietly, asks for no review and offers no check.
    #[test]
    fn verified_games_that_keep_their_names_need_no_review_and_no_check() {
        let mut rows: Vec<RuleRow> = (0..25).map(|n| synthetic_row(n, Vec::new())).collect();
        for row in &mut rows {
            row.preview = Err(archivefs_core::SOFTWARE_LIST_NAMES_NO_FILE.into());
        }
        let mut state = RuleState {
            kind: RuleKind::Catalogue,
            rows,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        card_frame(&ctx, &mut state, Vec::new());
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "Needs review (0)").is_some());
        assert!(text_rect(&output, "Keeps its name (25)").is_some());
        let line = "Nothing to rename: these 25 games are verified and keep their file names.";
        assert!(text_rect(&output, line).is_some());
        assert_eq!(
            all_text_rects(&output, "The catalogue that verified").len(),
            1
        );
        for wrong in [
            "Nothing is ready yet",
            "Not renamed",
            "Check these",
            "attention",
        ] {
            assert!(text_rect(&output, wrong).is_none(), "{wrong}");
        }
        assert!(
            check_games::unchecked_paths(&state.rows, &state.excluded, &state.check_games)
                .is_empty()
        );
        // One more that has to be looked at is the only one asked about.
        state.rows.push(synthetic_row(25, Vec::new()));
        card_frame(&ctx, &mut state, Vec::new());
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "Needs review (1)").is_some());
        assert!(text_rect(&output, "25 games are verified and keep their file names.").is_some());
    }

    /// A game filed under one system inside a folder naming another is
    /// offered the move on its row (the person decides; records only), and
    /// pressing it asks the app for exactly that move. A game in its own
    /// system's folder is offered nothing.
    #[test]
    fn a_game_in_a_folder_naming_another_system_is_offered_the_move_on_its_row() {
        let misfiled =
            std::path::PathBuf::from("/games/xbox/microsoft_xbox360_part1/Game Two (Europe).zip");
        let at_home = std::path::PathBuf::from("/games/xbox/Game One (USA).iso");
        let mut rows = Vec::new();
        for (n, path) in [&misfiled, &at_home].into_iter().enumerate() {
            let mut row = synthetic_row(n, Vec::new());
            row.source = path.clone();
            rows.push(row);
        }
        let mut state = RuleState {
            kind: RuleKind::Catalogue,
            rows,
            ..Default::default()
        };
        for path in [&misfiled, &at_home] {
            state.platforms.insert(path.clone(), "Xbox".into());
        }
        let ctx = egui::Context::default();
        card_frame(&ctx, &mut state, Vec::new());
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert_eq!(
            all_text_rects(&output, "Move it to Microsoft Xbox 360").len(),
            1,
            "offered once: on the misfiled game only"
        );
        assert!(
            text_rect(&output, "microsoft_xbox360_part1").is_some(),
            "the evidence is named"
        );

        click(&ctx, &mut state, "Move it to Microsoft Xbox 360");
        assert_eq!(
            state.system_asked,
            Some(other_system::SystemAsk::Move {
                path: misfiled.clone(),
                platform: "Xbox360",
            })
        );
        // Once moved, the row says so and offers Undo instead.
        state.system_asked = None;
        state.moved_system.insert(misfiled.clone(), "Xbox360");
        card_frame(&ctx, &mut state, Vec::new());
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "Moved to Microsoft Xbox 360.").is_some());
        assert!(text_rect(&output, "Move it to").is_none());
        click(&ctx, &mut state, "Undo the move");
        assert_eq!(
            state.system_asked,
            Some(other_system::SystemAsk::Undo { path: misfiled })
        );
    }

    /// The sentence above a list names its own reason: never "collection
    /// archives and 7z files" for arcade sets or for a mixed list.
    #[test]
    fn the_line_for_a_list_that_keeps_its_names_gives_the_right_reason() {
        use archivefs_core::dat::rom_organisation::name_sources as names;
        let kept = |file: &str, why: &str| {
            let mut row = synthetic_row(1, Vec::new());
            row.source = format!("/library/{file}").into();
            row.preview = Err(why.into());
            row
        };
        let arcade = kept("madeup.zip", names::ARCADE_SET_NAMED_ROW);
        let inside = kept("ratarmount/a.nes", names::IN_COLLECTION_ARCHIVE);
        let said = |rows: &[RuleRow]| titles::all_keep_their_names(rows);
        assert_eq!(said(&[]), None);
        assert_eq!(said(std::slice::from_ref(&arcade)), None);
        assert!(
            said(std::slice::from_ref(&inside)).is_some_and(|w| w.contains("collection archives"))
        );
        assert_eq!(said(&[inside, arcade]), None);
    }

    /// Many suggested titles and many accepted ones: both title buttons and
    /// the Rename button are on the page, and none lies on another.
    #[test]
    fn the_title_buttons_never_run_under_the_rename_button() {
        use archivefs_core::dat::rom_organisation::name_sources as names;
        let mut rows = Vec::new();
        for n in 0..12 {
            let mut row = synthetic_row(n, Vec::new());
            row.source = format!("/library/arcade/set{n}.zip").into();
            row.preview = Err(names::ARCADE_SET_NAMED_ROW.into());
            row.agreed = Some(names::CandidateName {
                stem: format!("Made Up Machine {n}"),
                label: "catalogue Test".into(),
                status: names::CandidateStatus::SuggestionOnly,
                audited: None,
                disc_tracks: Vec::new(),
            });
            rows.push(row);
        }
        let mut state = RuleState {
            kind: RuleKind::Catalogue,
            rows,
            ..Default::default()
        };
        for n in 0..5 {
            let path = state.rows[n].source.clone();
            state.titles.accepted.insert(path);
        }
        let ctx = egui::Context::default();
        card_frame(&ctx, &mut state, Vec::new());
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        let at = |words: &str| text_rect(&output, words).unwrap_or_else(|| panic!("{words}"));
        let buttons = [
            at("Use 7 suggested titles"),
            at("Change 5 library titles"),
            at("Rename 0 games"),
        ];
        for (n, one) in buttons.iter().enumerate() {
            for other in &buttons[n + 1..] {
                assert!(!one.expand(6.0).intersects(*other), "{one:?} {other:?}");
            }
        }
    }

    /// An Amiga image its own install names, in a file that may be renamed:
    /// the title is offered with where it came from, waits for the person,
    /// changes no file name and no count, and never stands before a verified
    /// name or a title the person chose.
    #[test]
    fn a_title_read_from_inside_is_offered_as_a_title_and_nothing_more() {
        use archivefs_core::dat::rom_organisation::name_sources as names;
        let row_of = |n: usize, why: &str| {
            let mut row = synthetic_row(n, Vec::new());
            row.source = format!("/library/amiga/MadeUp{n}_v1.0.hdf").into();
            row.current = format!("MadeUp{n}_v1.0.hdf");
            row.title = format!("MadeUp{n}_v1.0");
            row.preview = Err(why.into());
            row
        };
        let waiting = row_of(0, names::NO_VERIFIED_NAME);
        let mut chosen = row_of(1, names::NO_VERIFIED_NAME);
        chosen.title = "My own title".into();
        let mut verified = row_of(2, names::NAME_UNCHANGED);
        verified.agreed = Some(names::CandidateName {
            stem: "MadeUp2_v1.0".into(),
            label: "catalogue Test".into(),
            status: names::CandidateStatus::Applicable,
            audited: None,
            disc_tracks: Vec::new(),
        });
        let typed = row_of(3, names::NO_VERIFIED_NAME);
        // One whose file name can never change is offered it just the same.
        let mut mounted = row_of(4, names::NO_VERIFIED_NAME);
        mounted.source = "/mnt/ratarmount/amiga/MadeUp4_v1.0.hdf".into();
        let rows = vec![waiting, chosen, verified, typed, mounted];
        let inside = |row: &RuleRow| {
            let n = row.current.chars().find(char::is_ascii_digit).unwrap();
            let title = format!("Inside Title {n}");
            (row.source.clone(), (title, titles::DetectedFrom::Inside))
        };
        let found: std::collections::HashMap<_, _> = rows.iter().map(inside).collect();
        let mut state = RuleState {
            kind: RuleKind::Catalogue,
            rows: rows.clone(),
            ..Default::default()
        };
        let typed_path = rows[3].source.clone();
        state
            .titles
            .typed
            .insert(typed_path.clone(), "Typed".into());
        let counts = |state: &RuleState| {
            [
                RowFilter::NotChecked,
                RowFilter::Review,
                RowFilter::Ready,
                RowFilter::Titles,
                RowFilter::KeepsName,
                RowFilter::Catalogue,
            ]
            .map(|filter| view::count_now(state, filter))
        };
        titles::set_detected(Default::default());
        let without = counts(&state);
        titles::set_detected(found);
        assert_eq!(counts(&state), without, "no count changes");
        let offered = |state: &RuleState, n: usize| {
            titles::inside_to_offer(&state.rows[n], RuleKind::Catalogue, &state.titles)
        };
        assert_eq!(offered(&state, 0).as_deref(), Some("Inside Title 0"));
        assert_eq!(offered(&state, 1), None, "a chosen title stays");
        assert_eq!(offered(&state, 2), None, "a verified name counts first");
        assert_eq!(offered(&state, 3), None, "a typed title counts first");
        assert_eq!(offered(&state, 4).as_deref(), Some("Inside Title 4"));
        // Nothing is chosen by itself.
        let pending = |state: &RuleState| {
            titles::pending(&state.rows, &state.excluded, state.kind, &state.titles)
                .into_iter()
                .map(|(path, _, new)| (path, new.text().to_owned()))
                .collect::<Vec<_>>()
        };
        assert_eq!(pending(&state), [(typed_path.clone(), "Typed".into())]);
        let ctx = egui::Context::default();
        card_frame(&ctx, &mut state, Vec::new());
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        for said in [
            "Suggested title: Inside Title 0 (read from the file, not verified)",
            "Suggested title: Inside Title 4 (read from the file, not verified)",
            "Use 2 detected titles",
            "Rename 0 games",
        ] {
            assert!(text_rect(&output, said).is_some(), "{said}");
        }
        for other in ["Inside Title 1", "Inside Title 2", "Inside Title 3"] {
            assert!(text_rect(&output, other).is_none(), "{other}");
        }
        // Chosen for every game at once: only the two it was offered for.
        let all: Vec<_> = rows.iter().map(|row| row.source.clone()).collect();
        state.titles.detected.accept(all);
        assert_eq!(
            pending(&state),
            [
                (rows[0].source.clone(), "Inside Title 0".into()),
                (typed_path, "Typed".into()),
                (rows[4].source.clone(), "Inside Title 4".into()),
            ]
        );
        assert_eq!(
            format!("{:?}", state.rows),
            format!("{rows:?}"),
            "no row and no proposed name changes"
        );
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "Rename 0 games").is_some());
    }

    /// A 7z or RAR that may not be renamed is no fault of the file either.
    #[test]
    fn a_7z_or_rar_that_keeps_its_name_needs_no_review() {
        let mut rows: Vec<RuleRow> = (0..2).map(|n| synthetic_row(n, Vec::new())).collect();
        for (row, kind) in rows.iter_mut().zip(["7z", "rar"]) {
            use archivefs_core::dat::rom_organisation::game_rename::RefusalKind;
            let why = archivefs_core::dat::single_archive_rename::TitleOnly::NotIdentified;
            row.source.set_extension(kind);
            row.preview = Err(why.row());
            row.refusal = Some(RefusalKind::TitleOnly(why));
            titles::hold_back_file_rename(row);
        }
        let mut state = RuleState {
            kind: RuleKind::Catalogue,
            rows,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        card_frame(&ctx, &mut state, Vec::new());
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "Needs review (0)").is_some());
        assert!(text_rect(&output, "Keeps its name (2)").is_some());
        assert!(text_rect(&output, "Change their library titles instead").is_some());
        // One that still waits for its check goes on saying so.
        state.rows[0].preview =
            Err(archivefs_core::dat::rom_organisation::name_sources::NO_VERIFIED_NAME.into());
        state.rows[0].refusal = None;
        assert!(needs_review(&state.rows[0]) && !needs_review(&state.rows[1]));
    }

    /// A verified 7z whose title alone can change, beside a ZIP that is ready:
    /// it is offered its title and is nothing to look at, before the title is
    /// chosen and after.
    #[test]
    fn a_verified_7z_beside_a_ready_zip_asks_for_no_attention() {
        // A ZIP without files.
        let zip = format!("PK\x05\x06{}", "\0".repeat(18));
        let (f, games) = fixture_with(
            &[("", "kept.7z"), ("", "ready.zip")],
            &[("ready.zip", zip.as_str())],
        );
        let named = |stem: &str| CandidateName {
            stem: stem.into(),
            label: "catalogue No-Intro".into(),
            status: CandidateStatus::Applicable,
            audited: None,
            disc_tracks: Vec::new(),
        };
        for chosen in [false, true] {
            let mut state = state_for(&f);
            state.kind = RuleKind::Catalogue;
            let zip = NameSource::Candidate(named("Ready Game"));
            state.overrides.insert(games[1].path.clone(), zip);
            if chosen {
                let title = NameSource::Candidate(named("Kept Game"));
                state.overrides.insert(games[0].path.clone(), title);
            }
            state.start_preview(games.clone());
            wait(&mut state);
            let row = state
                .rows
                .iter_mut()
                .find(|row| row.source == games[0].path);
            let row = row.unwrap();
            // As the catalogue check leaves it: one name proved for the file.
            row.candidates = vec![named("Kept Game")];
            row.agreed = Some(named("Kept Game"));
            if !chosen {
                row.preview = Err(archivefs_core::SOFTWARE_LIST_NAMES_NO_FILE.into());
                titles::hold_back_file_rename(row);
            }
            assert_eq!(state.ready_count(), 1, "{:?}", state.rows);
            let ctx = egui::Context::default();
            card_frame(&ctx, &mut state, Vec::new());
            let (output, _) = card_frame(&ctx, &mut state, Vec::new());
            let shown = |what: &str| text_rect(&output, what).is_some();
            assert!(shown("Use \"Kept Game\""), "{chosen}");
            assert!(shown("Title only, the file keeps its name"), "{chosen}");
            assert!(shown("Needs review (0)"), "{chosen}");
            assert!(shown("Keeps its name (1)"), "{chosen}");
            // The filter only: the row's own chip now says its title is ready
            // (a verified read-only game is ready for a title change), and the
            // games with a title ready have a list of their own.
            assert_eq!(all_text_rects(&output, "Keeps its name").len(), 1);
            assert!(shown("Also: title changes (1)"), "{chosen}");
            assert_eq!(all_text_rects(&output, "Title ready").len(), 1);
            // The filter and the suggestions beside the list, and no chip.
            assert_eq!(all_text_rects(&output, "Needs review").len(), 2);
            assert!(!state.rows.iter().any(needs_review));
            assert!(shown(
                "I have new names for 1 game. Check them, then rename."
            ));
            assert!(!shown("your attention"), "{chosen}");
        }
    }

    /// A system is written as people know it, never as it is stored.
    #[test]
    fn the_system_is_named_as_people_know_it() {
        let mut state = RuleState {
            rows: (0..2).map(|n| synthetic_row(n, Vec::new())).collect(),
            ..Default::default()
        };
        for (row, system) in state.rows.iter().zip(["AmstradGX4000", "GameBoy"]) {
            state.platforms.insert(row.source.clone(), system.into());
        }
        let ctx = egui::Context::default();
        card_frame(&ctx, &mut state, Vec::new());
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "Amstrad GX4000").is_some());
        assert!(text_rect(&output, "AmstradGX4000").is_none());
    }

    /// Once no game waits for a check, the button's place offers to read the
    /// files again, for the games listed and not left out.
    #[test]
    fn checked_games_can_be_read_again_on_request() {
        let mut state = RuleState {
            kind: RuleKind::Catalogue,
            rows: (0..3).map(|n| synthetic_row(n, Vec::new())).collect(),
            ..Default::default()
        };
        state.excluded.insert(state.rows[0].source.clone());
        let wanted: Vec<_> = state.rows[1..].iter().map(|r| r.source.clone()).collect();
        assert_eq!(*state.to_read_again(), wanted);
        let ctx = egui::Context::default();
        let actions = click(&ctx, &mut state, check_games::READ_AGAIN);
        assert!(actions.read_again && !actions.check_games);
        state.rows[1].preview =
            Err(archivefs_core::dat::rom_organisation::name_sources::NO_VERIFIED_NAME.into());
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, check_games::READ_AGAIN).is_none());
        assert!(text_rect(&output, "Check this game").is_some());
    }

    /// Games with no catalogue name yet get the check right above the list, not
    /// only under Mr Wizzy's line: pressing it asks for exactly those games.
    #[test]
    fn the_check_button_sits_in_the_toolbar_and_asks_for_the_unchecked_games() {
        let mut rows: Vec<RuleRow> = (0..3).map(|n| synthetic_row(n, Vec::new())).collect();
        for row in &mut rows[..2] {
            row.preview =
                Err(archivefs_core::dat::rom_organisation::name_sources::NO_VERIFIED_NAME.into());
        }
        let mut state = RuleState {
            kind: RuleKind::Catalogue,
            rows,
            ..Default::default()
        };
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(
            text_rect(&output, "Check these 2 games").is_some(),
            "the check is offered where the games are listed"
        );
        let bounds = output
            .platform_output
            .accesskit_update
            .expect("an accessibility tree")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some("Check these 2 games"))
            .and_then(|(_, node)| node.bounds())
            .expect("the check button is a button on the page");
        let at = egui::pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        );
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        let (_, first) = card_frame(
            &ctx,
            &mut state,
            vec![egui::Event::PointerMoved(at), button(true)],
        );
        let (_, second) = card_frame(&ctx, &mut state, vec![button(false)]);
        assert!(
            first.check_games || second.check_games,
            "pressing the button asks for the check"
        );
        // A rule the person has filled in, which is not the catalogue, never
        // offers it.
        state.kind = RuleKind::FindReplace;
        state.find = "_".into();
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "Check these").is_none());
        // The same rule with nothing typed yet is named by the catalogue
        // meanwhile, so the check is still offered (it used to vanish).
        state.find.clear();
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&output, "Check these 2 games").is_some());
    }

    /// 20,000 games: every one has a row (no cap), the page draws only a
    /// bounded window, a frame stays quick, and Next page moves the window.
    #[test]
    fn a_preview_of_20000_games_is_drawn_a_page_at_a_time() {
        let mut state = RuleState {
            rows: (0..20_000).map(|n| synthetic_row(n, Vec::new())).collect(),
            ..Default::default()
        };
        let ctx = egui::Context::default();
        let started = std::time::Instant::now();
        let (output, _) = card_frame(&ctx, &mut state, Vec::new());
        let (output2, _) = card_frame(&ctx, &mut state, Vec::new());
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "two frames took {elapsed:?}"
        );
        assert!(text_rect(&output, "game 0.nes").is_some());
        assert!(text_rect(&output2, "game 0.nes").is_some());
        assert!(text_rect(&output2, "game 100.nes").is_none());
        assert!(text_rect(&output2, "of 200 (20000 games)").is_some());
        assert_eq!(state.rows.len(), 20_000, "nothing was dropped");
        state.page = 199;
        let (last, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&last, "of 200 (20000 games)").is_some());
        // The last page holds the last game.
        assert!(text_rect(&last, "game 19900.nes").is_some());
        // More rows to a page means fewer pages.
        state.page_size = 250;
        state.page = 0;
        let (bigger, _) = card_frame(&ctx, &mut state, Vec::new());
        assert!(text_rect(&bigger, "of 80 (20000 games)").is_some());
    }

    /// A game taken out with its checkbox is not renamed, and the one
    /// approval covers only the games that stay in.
    #[test]
    fn an_excluded_game_is_left_alone_by_apply() {
        let (f, games) = fixture(&[("", "keep_X.nes"), ("", "skip_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.start_preview(games.clone());
        wait(&mut state);
        assert_eq!(state.ready_count(), 2);
        state.excluded.insert(games[1].path.clone());
        assert_eq!(state.ready_count(), 1);
        state.start_apply();
        wait(&mut state);
        assert!(f.root.join("nes").join("keep.nes").exists());
        assert!(games[1].path.exists(), "the excluded game is untouched");
        assert!(!f.root.join("nes").join("skip.nes").exists());
        assert_eq!(history_files(&f), 1);
    }

    /// The Include checkbox is on the page for each renamable game.
    #[test]
    fn each_renamable_game_has_an_include_checkbox_on_the_page() {
        let (f, games) = fixture(&[("", "one_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.start_preview(games.clone());
        wait(&mut state);
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        click_named(&ctx, &mut state, "Include in this rename");
        assert!(state.excluded.contains(&games[0].path));
        click_named(&ctx, &mut state, "Include in this rename");
        assert!(state.excluded.is_empty());
    }

    /// Clicks the control with this accessible name (it shows no words).
    fn click_named(ctx: &egui::Context, state: &mut RuleState, name: &str) {
        let (output, _) = card_frame(ctx, state, Vec::new());
        let bounds = output
            .platform_output
            .accesskit_update
            .expect("an accessibility tree")
            .nodes
            .iter()
            .find(|(_, node)| node.label() == Some(name))
            .and_then(|(_, node)| node.bounds())
            .unwrap_or_else(|| panic!("no '{name}' on the page"));
        let at = egui::pos2(
            ((bounds.x0 + bounds.x1) / 2.0) as f32,
            ((bounds.y0 + bounds.y1) / 2.0) as f32,
        );
        let button = |pressed| egui::Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        card_frame(
            ctx,
            state,
            vec![egui::Event::PointerMoved(at), button(true)],
        );
        card_frame(ctx, state, vec![button(false)]);
    }

    /// A preview can be cancelled; nothing is shown and nothing changes.
    #[test]
    fn a_preview_can_be_cancelled_before_apply() {
        let (f, games) = fixture(&[("", "a_X.nes"), ("", "b_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.start_preview(games.clone());
        state.cancel_preview();
        wait(&mut state);
        assert!(state.rows.is_empty());
        assert!(state.message.as_deref().unwrap().contains("cancelled"));
        assert!(games[0].path.exists());
    }

    /// A catalogue name that needs a recheck shows a Recheck button; the
    /// recheck runs on a worker and a match makes the name usable.
    #[test]
    fn the_recheck_button_reads_the_file_again_and_offers_the_name() {
        use archivefs_core::dat::library_identity_summary::LibraryItemHashes;
        let (f, games) = fixture(&[("", "plain.nes")]);
        std::fs::write(&games[0].path, b"abc").unwrap();
        let candidate = CandidateName {
            stem: "Verified Name".into(),
            label: "catalogue Redump".into(),
            status: CandidateStatus::RecheckRequired,
            disc_tracks: Vec::new(),
            audited: Some(LibraryItemHashes {
                size_bytes: Some(3),
                crc32: Some("352441c2".into()),
                md5: Some("900150983cd24fb0d6963f7d28e17f72".into()),
                sha1: Some("a9993e364706816aba3e25717850c26c9cd0d89d".into()),
                sha256: None,
            }),
        };
        let mut state = state_for(&f);
        let mut row = synthetic_row(0, vec![candidate]);
        row.source = games[0].path.clone();
        state.rows = vec![row];
        let ctx = egui::Context::default();
        click(&ctx, &mut state, "Recheck \"Verified Name\"");
        wait(&mut state);
        assert!(
            matches!(
                state.overrides.get(&games[0].path),
                Some(NameSource::Candidate(c)) if c.status == CandidateStatus::Applicable
            ),
            "{:?}",
            state.message
        );
    }

    /// Verified catalogue names chosen for games of two systems apply as ONE
    /// transaction and one Undo puts both systems back.
    #[test]
    fn catalogue_names_for_games_of_two_systems_apply_together_with_one_undo() {
        let (f, games) = fixture(&[("snes", "one.nes"), ("mega", "two.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::Catalogue;
        for (game, name) in games.iter().zip(["Verified One", "Verified Two"]) {
            state.overrides.insert(
                game.path.clone(),
                NameSource::Candidate(CandidateName {
                    stem: name.into(),
                    label: "catalogue Redump".into(),
                    status: CandidateStatus::Applicable,
                    audited: None,
                    disc_tracks: Vec::new(),
                }),
            );
        }
        state.start_preview(games.clone());
        wait(&mut state);
        assert_eq!(state.ready_count(), 2, "{:?}", state.rows);
        state.start_apply();
        wait(&mut state);
        assert!(f.root.join("nes/snes/Verified One.nes").exists());
        assert!(f.root.join("nes/mega/Verified Two.nes").exists());
        assert_eq!(history_files(&f), 1, "one History entry");
        state.start_undo();
        wait(&mut state);
        assert!(games.iter().all(|g| g.path.exists()), "both systems back");
    }

    /// The REAL page apply (batches of 1) leaves one History row for the
    /// bulk rename, and one History Undo on a freshly loaded History (as
    /// after a restart) puts every batch back.
    #[test]
    fn a_three_batch_bulk_rename_is_one_history_row_and_one_undo_after_restart() {
        let (f, games) = fixture(&[("", "a_X.nes"), ("", "b_X.nes"), ("", "c_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.apply_chunk = 1;
        state.start_preview(games.clone());
        wait(&mut state);
        state.start_apply();
        wait(&mut state);
        assert_eq!(history_files(&f), 3, "one journal per batch");
        // Restart: History is read from disk only.
        let mut history = crate::repair_history_page::RepairHistoryPageState::load_with_journal_dir(
            f.temp.path().join("journal"),
        );
        let ids = crate::repair_history_page::state_visible_transaction_ids(&history);
        assert_eq!(ids.len(), 1, "one row for the whole bulk rename: {ids:?}");
        history.open_undo_confirmation(&ids[0]);
        assert!(
            history.undo_confirm.is_some(),
            "first click opens the confirmation"
        );
        history.confirm_undo();
        let started = std::time::Instant::now();
        while history.is_undo_running() && started.elapsed().as_secs() < 60 {
            history.poll_undo();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        history.poll_undo();
        assert!(history.undo_error.is_none(), "{:?}", history.undo_error);
        assert!(
            games.iter().all(|g| g.path.exists()),
            "one Undo restored every batch"
        );
    }

    /// Blue's History page after a restart: one row for a batched rename, one
    /// Undo from it, a partial Undo said truthfully and finished by a retry.
    #[test]
    fn blue_history_shows_a_bulk_rename_as_one_row_with_one_undo() {
        use super::super::history_view::Outcome;
        let (f, games) = fixture(&[("", "a_X.nes"), ("", "b_X.nes"), ("", "c_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.apply_chunk = 1;
        state.start_preview(games.clone());
        wait(&mut state);
        state.start_apply();
        wait(&mut state);
        assert_eq!(history_files(&f), 3, "one journal per batch");
        let journal = f.temp.path().join("journal");
        let restarted = || {
            let context = egui::Context::default();
            let mut app = super::super::tests::fixture(&context);
            app.canonical_organisation
                .configure_for_test(f.root.join("nes"), journal.clone());
            match super::super::backend::load_repair_history(&journal, &[]) {
                super::super::backend::Payload::RepairHistory { organisations, .. } => {
                    app.canonical_organisation_history = organisations.into();
                }
                _ => unreachable!("load_repair_history returns the history payload"),
            }
            app.refresh_history_model();
            (context, app)
        };
        let undo = |context: &egui::Context, app: &mut App| {
            assert_eq!(app.history_view.entries.len(), 1, "one row");
            let id = app.history_view.entries[0].transaction_id.clone();
            app.undo_organisation_from_history(&id);
            assert_eq!(app.history_view.notice, None);
            let started = std::time::Instant::now();
            while app.canonical_organisation_job.is_some() {
                assert!(started.elapsed().as_secs() < 60, "Undo did not finish");
                app.poll(context);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };

        let (context, mut app) = restarted();
        let row = &app.history_view.entries[0];
        assert!(
            row.summary.contains("3 games") && row.summary.contains("in one bulk rename"),
            "{}",
            row.summary
        );
        assert_eq!(row.transaction.entries.len(), 3);
        assert!(
            crate::rom_organisation_page::undo_confirmation_heading(&row.transaction)
                .contains("bulk rename of 3 games"),
        );
        // Something now sits where the LAST batch's old name was, the one
        // undone first: the other batches still go back, and the row says
        // what is and is not back. The preview still offers the Undo.
        std::fs::write(&games[2].path, "in the way").unwrap();
        let preview = super::super::history_view::check_undo_safety(row);
        assert!(preview.safe());
        assert!(
            preview
                .warnings
                .iter()
                .any(|warning| warning.starts_with("1 file cannot be put back")),
            "{:?}",
            preview.warnings
        );
        undo(&context, &mut app);
        assert!(games[0].path.exists() && games[1].path.exists());
        assert_eq!(std::fs::read(&games[2].path).unwrap(), b"in the way");
        let (context, mut app) = restarted();
        assert_eq!(app.history_view.entries.len(), 1, "still one row");
        assert_eq!(
            app.history_view.entries[0].outcome,
            Outcome::PartlyPutBack { back: 2, still: 1 }
        );
        std::fs::remove_file(&games[2].path).unwrap();
        undo(&context, &mut app);
        assert!(
            games.iter().all(|g| g.path.exists()),
            "History's Undo restored every batch"
        );
        let (_, app) = restarted();
        assert_eq!(app.history_view.entries.len(), 1);
        assert_eq!(app.history_view.entries[0].outcome, Outcome::Undone);
    }

    /// Owner 2027-01-02: one rename stood in History as two, the games that
    /// traded names beside the rest. One press of Rename is one row that says
    /// every game once, and its one Undo puts all of them back.
    #[test]
    fn blue_history_shows_games_that_trade_names_in_the_row_of_their_rename() {
        use super::super::history_view::Outcome;
        use archivefs_core::dat::rom_organisation::name_sources::CandidateName;
        let (f, games) = fixture_with(
            &[
                ("", "alpha.nes"),
                ("", "beta.nes"),
                ("", "gamma.nes"),
                ("", "delta.nes"),
            ],
            &[
                ("alpha.nes", "alpha"),
                ("beta.nes", "beta"),
                ("gamma.nes", "gamma"),
                ("delta.nes", "delta"),
            ],
        );
        let nes = f.root.join("nes");
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "never-matches".into();
        for (game, stem) in games.iter().zip(["beta", "alpha", "gamma 2", "delta 2"]) {
            state.overrides.insert(
                game.path.clone(),
                NameSource::Candidate(CandidateName {
                    stem: stem.into(),
                    label: "Verified catalogue".into(),
                    status: CandidateStatus::Applicable,
                    audited: None,
                    disc_tracks: Vec::new(),
                }),
            );
        }
        let holds = |name: &str| std::fs::read_to_string(nes.join(name)).unwrap_or_default();
        state.apply_chunk = 1;
        state.start_preview(games);
        wait(&mut state);
        state.start_apply();
        wait(&mut state);
        assert_eq!(holds("beta.nes"), "alpha", "{:?}", state.message);
        assert_eq!(holds("gamma 2.nes"), "gamma");

        let journal = f.temp.path().join("journal");
        let restarted = || {
            let context = egui::Context::default();
            let mut app = super::super::tests::fixture(&context);
            app.canonical_organisation
                .configure_for_test(nes.clone(), journal.clone());
            match super::super::backend::load_repair_history(&journal, &[]) {
                super::super::backend::Payload::RepairHistory { organisations, .. } => {
                    app.canonical_organisation_history = organisations.into();
                }
                _ => unreachable!("load_repair_history returns the history payload"),
            }
            app.refresh_history_model();
            (context, app)
        };
        let (context, mut app) = restarted();
        assert_eq!(app.history_view.entries.len(), 1, "one row");
        let row = &app.history_view.entries[0];
        assert!(row.summary.contains("4 games"), "{}", row.summary);
        let heading = crate::rom_organisation_page::undo_confirmation_heading(&row.transaction);
        assert!(heading.contains("puts 4 file(s) back"), "{heading}");
        assert!(heading.contains("bulk rename of 4 games"), "{heading}");
        assert!(super::super::history_view::check_undo_safety(row).safe());

        let undo = |context: &egui::Context, app: &mut App| {
            let id = app.history_view.entries[0].transaction_id.clone();
            app.undo_organisation_from_history(&id);
            assert_eq!(app.history_view.notice, None);
            let started = std::time::Instant::now();
            while app.canonical_organisation_job.is_some() {
                assert!(started.elapsed().as_secs() < 60, "Undo did not finish");
                app.poll(context);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        // Another file took the old name of a game of the one group: the
        // games of the other group go back all the same, the row stays and
        // says so, and its Undo finishes once the name is free.
        std::fs::write(nes.join("gamma.nes"), "in the way").unwrap();
        undo(&context, &mut app);
        assert_eq!(holds("alpha.nes"), "alpha");
        assert_eq!(holds("beta.nes"), "beta");
        assert_eq!(holds("gamma 2.nes"), "gamma");
        assert_eq!(holds("gamma.nes"), "in the way");
        let said: Vec<_> = app
            .history_view
            .undo_attempts
            .values()
            .map(|job| app.activity.jobs[job].summary.clone())
            .collect();
        assert!(
            said.iter().any(|words| {
                words.starts_with("Partly undone: 3 of 4 games are back under their old names.")
                    && words.contains("Still renamed: gamma 2.nes.")
            }),
            "the game left is named: {said:?}"
        );
        let (context, mut app) = restarted();
        assert_eq!(app.history_view.entries.len(), 1, "still one row");
        assert_eq!(
            app.history_view.entries[0].outcome,
            Outcome::PartlyPutBack { back: 3, still: 1 }
        );
        std::fs::remove_file(nes.join("gamma.nes")).unwrap();
        undo(&context, &mut app);
        for name in ["alpha", "beta", "gamma", "delta"] {
            assert_eq!(holds(&format!("{name}.nes")), name);
        }
        // A step's parking name is no game to check again.
        let jobs: Vec<_> = app.activity.jobs.values().map(|job| &job.title).collect();
        assert!(
            !jobs.iter().any(|title| title.contains("Re-checking")),
            "{jobs:?}"
        );
        let (_, app) = restarted();
        assert_eq!(app.history_view.entries.len(), 1);
        assert_eq!(app.history_view.entries[0].outcome, Outcome::Undone);
    }

    /// Activity says a rename is running, how far it is, and how it ended,
    /// also while another page is open.
    #[test]
    fn activity_follows_a_running_rename_whatever_page_is_open() {
        let (f, games) = fixture(&[("", "a_X.nes"), ("", "b_X.nes")]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.apply_chunk = 1;
        state.start_preview(games);
        wait(&mut state);
        let context = egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.rename_rule = state;
        app.rename_rule.start_apply();
        app.poll_rename_rule(&context);
        let id = app
            .rename_rule
            .activity
            .expect("a job for the running rename");
        assert!(app.activity.jobs[&id].active());
        let started = std::time::Instant::now();
        while app.rename_rule.activity.is_some() {
            assert!(started.elapsed().as_secs() < 60, "Apply did not finish");
            std::thread::sleep(std::time::Duration::from_millis(10));
            app.poll_rename_rule(&context);
        }
        let job = &app.activity.jobs[&id];
        assert!(!job.active());
        assert_eq!(job.status_label(), "Finished", "{}", job.summary);
    }

    /// One moved file leaves an Undo unfinished: after a restart the row is
    /// still under "Undo available" with plain words, and a second Undo (again
    /// after a restart) restores the rest. `chunk` 2 over four games is a bulk
    /// rename in two batches; `chunk` 250 is one transaction.
    fn retry_an_unfinished_undo(chunk: usize) {
        use super::super::history_view::{Outcome, UndoStatus};
        let (f, games) = fixture(&[
            ("", "a_X.nes"),
            ("", "b_X.nes"),
            ("", "c_X.nes"),
            ("", "d_X.nes"),
        ]);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = "_X".into();
        state.apply_chunk = chunk;
        state.start_preview(games.clone());
        wait(&mut state);
        state.start_apply();
        wait(&mut state);
        let journal = f.temp.path().join("journal");
        let restarted = || {
            let context = egui::Context::default();
            let mut app = super::super::tests::fixture(&context);
            app.canonical_organisation
                .configure_for_test(f.root.join("nes"), journal.clone());
            match super::super::backend::load_repair_history(&journal, &[]) {
                super::super::backend::Payload::RepairHistory { organisations, .. } => {
                    app.canonical_organisation_history = organisations.into();
                }
                _ => unreachable!("load_repair_history returns the history payload"),
            }
            app.refresh_history_model();
            (context, app)
        };
        let undo = || {
            let (context, mut app) = restarted();
            assert_eq!(app.history_view.entries.len(), 1);
            let row = &app.history_view.entries[0];
            assert_eq!(row.undo, UndoStatus::Available, "{}", row.summary);
            let preview = super::super::history_view::check_undo_safety(row);
            assert!(preview.safe(), "{:?}", preview.unavailable_because());
            let id = row.transaction_id.clone();
            app.undo_organisation_from_history(&id);
            assert_eq!(app.history_view.notice, None);
            let started = std::time::Instant::now();
            while app.canonical_organisation_job.is_some() {
                assert!(started.elapsed().as_secs() < 60, "Undo did not finish");
                app.poll(&context);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            // Also after an Undo that could not finish: files did go back.
            assert!(app.game_rename.reload_pending, "the library is read again");
            let page = &app.canonical_organisation;
            format!(
                "{} {}",
                page.error().unwrap_or_default(),
                page.result_message().unwrap_or_default()
            )
        };

        let moved = games[3].path.with_file_name("d.nes");
        let elsewhere = f.temp.path().join("moved-away.nes");
        std::fs::rename(&moved, &elsewhere).unwrap();
        // A later batch that was journalled but never renamed anything.
        if chunk == 2 {
            add_a_step_that_never_ran(&journal);
        }
        let said = undo();
        assert!(games[..3].iter().all(|g| g.path.exists()));
        assert!(said.contains("d.nes: it was moved or deleted"), "{said}");
        assert!(!said.contains("RolledBack {"), "{said}");
        std::fs::rename(&elsewhere, &moved).unwrap();
        undo();
        assert!(games.iter().all(|g| g.path.exists()), "everything restored");
        let (_, app) = restarted();
        assert_eq!(app.history_view.entries[0].outcome, Outcome::Undone);
    }

    fn add_a_step_that_never_ran(journal: &std::path::Path) {
        use archivefs_core::dat::rename_apply::journal::{journal_path, list_journals};
        use archivefs_core::dat::rename_apply::model::{EntryState, TransactionState};
        use archivefs_core::dat::rom_organisation::game_rename::{
            RENAME_GROUP_KEY, rename_group_of,
        };
        let mut step = list_journals(journal)
            .0
            .into_iter()
            .find(|step| rename_group_of(step).is_some_and(|group| group.step == 2))
            .unwrap();
        step.transaction_id = format!("{}-3", step.transaction_id);
        step.state = TransactionState::ApplyFailed;
        for entry in &mut step.entries {
            entry.state = EntryState::Planned;
            entry.unknown.get_mut(RENAME_GROUP_KEY).unwrap()["step"] = 3.into();
        }
        let path = journal_path(journal, &step.transaction_id).unwrap();
        std::fs::write(path, serde_json::to_vec(&step).unwrap()).unwrap();
        assert_eq!(list_journals(journal).0.len(), 3);
    }

    /// A rename left partly undone does not stop Undo of a later one.
    #[test]
    fn an_unfinished_undo_does_not_hold_up_a_later_rename() {
        let (f, games) = fixture(&[("", "a_X.nes"), ("", "b_X.nes"), ("", "c_X.nes")]);
        let rename = |games: Vec<_>| {
            let mut state = state_for(&f);
            state.kind = RuleKind::FindReplace;
            state.find = "_X".into();
            state.start_preview(games);
            wait(&mut state);
            state.start_apply();
            wait(&mut state);
        };
        rename(games[..2].to_vec());
        rename(games[2..].to_vec());
        std::fs::rename(
            games[1].path.with_file_name("b.nes"),
            f.temp.path().join("moved-away.nes"),
        )
        .unwrap();
        let journal = f.temp.path().join("journal");
        let context = egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.canonical_organisation
            .configure_for_test(f.root.join("nes"), journal.clone());
        // Oldest first: the two-file rename, then the later one.
        for files in [2, 1] {
            match super::super::backend::load_repair_history(&journal, &[]) {
                super::super::backend::Payload::RepairHistory { organisations, .. } => {
                    app.canonical_organisation_history = organisations.into();
                }
                _ => unreachable!("load_repair_history returns the history payload"),
            }
            app.refresh_history_model();
            let id = app
                .history_view
                .entries
                .iter()
                .find(|row| row.transaction.entries.len() == files)
                .unwrap()
                .transaction_id
                .clone();
            app.undo_organisation_from_history(&id);
            assert_eq!(app.history_view.notice, None);
            let started = std::time::Instant::now();
            while app.canonical_organisation_job.is_some() {
                assert!(started.elapsed().as_secs() < 60, "Undo did not finish");
                app.poll(&context);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        }
        assert!(
            games[0].path.exists(),
            "the rest of the first rename is back"
        );
        assert!(games[2].path.exists(), "the later rename is undone too");
    }

    /// An older rename that shares a name with a later unfinished Undo is
    /// refused with nothing changed, and goes through once that one is done.
    #[test]
    fn an_overlapping_older_rename_waits_for_the_unfinished_undo() {
        use archivefs_core::dat::rename_apply::journal::list_journals;
        let (f, games) = fixture(&[("", "a_X.nes"), ("", "b_X.nes")]);
        let rename = |games: Vec<RuleGame>, find: &str, replace: &str| {
            let mut state = state_for(&f);
            state.kind = RuleKind::FindReplace;
            state.find = find.into();
            state.replace = replace.into();
            state.start_preview(games);
            wait(&mut state);
            state.start_apply();
            wait(&mut state);
        };
        let journal = f.temp.path().join("journal");
        rename(games.clone(), "_X", "_M");
        let older = list_journals(&journal).0[0].transaction_id.clone();
        let mut renamed = games.clone();
        for game in &mut renamed {
            let name = game.path.file_name().unwrap().to_string_lossy();
            let name = name.replace("_X", "_M");
            game.path = game.path.with_file_name(name);
        }
        // Journals are ordered by the second they were written.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        rename(renamed, "_M", "");
        let newer = list_journals(&journal)
            .0
            .into_iter()
            .map(|journal| journal.transaction_id)
            .find(|id| *id != older)
            .unwrap();
        let moved = games[1].path.with_file_name("b.nes");
        let elsewhere = f.temp.path().join("moved-away.nes");
        std::fs::rename(&moved, &elsewhere).unwrap();
        let context = egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.canonical_organisation
            .configure_for_test(f.root.join("nes"), journal.clone());
        let undo = |app: &mut App, id: &str| {
            match super::super::backend::load_repair_history(&journal, &[]) {
                super::super::backend::Payload::RepairHistory { organisations, .. } => {
                    app.canonical_organisation_history = organisations.into();
                }
                _ => unreachable!("load_repair_history returns the history payload"),
            }
            app.refresh_history_model();
            app.undo_organisation_from_history(id);
            let started = std::time::Instant::now();
            while app.canonical_organisation_job.is_some() {
                assert!(started.elapsed().as_secs() < 60, "Undo did not finish");
                app.poll(&context);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            app.history_view.notice.clone().unwrap_or_default()
        };
        undo(&mut app, &newer);
        let half = games[0].path.with_file_name("a_M.nes");
        assert!(half.exists());
        let why = undo(&mut app, &older);
        assert!(why.contains("did not finish and needs"), "{why}");
        assert!(half.exists(), "nothing changed");
        std::fs::rename(&elsewhere, &moved).unwrap();
        undo(&mut app, &newer);
        assert_eq!(undo(&mut app, &older), "");
        assert!(games.iter().all(|g| g.path.exists()), "everything restored");
    }

    /// A later rename may not take a name the unfinished Undo still needs: it
    /// is refused with nothing changed, and the retry then restores the rest.
    #[test]
    fn a_later_rename_cannot_take_a_name_the_unfinished_undo_needs() {
        use archivefs_core::dat::rename_apply::journal::list_journals;
        let (f, games) = fixture(&[
            ("", "a_X.nes"),
            ("", "b_X.nes"),
            ("", "d_X.nes"),
            ("", "c.nes"),
        ]);
        let rename = |games: Vec<RuleGame>, find: &str, replace: &str| {
            let mut state = state_for(&f);
            state.kind = RuleKind::FindReplace;
            state.find = find.into();
            state.replace = replace.into();
            state.start_preview(games);
            wait(&mut state);
            state.start_apply();
            wait(&mut state);
        };
        let journal = f.temp.path().join("journal");
        rename(games[..3].to_vec(), "_X", "");
        let older = list_journals(&journal).0[0].transaction_id.clone();
        let context = egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.canonical_organisation
            .configure_for_test(f.root.join("nes"), journal.clone());
        let undo = |app: &mut App, id: &str| {
            match super::super::backend::load_repair_history(&journal, &[]) {
                super::super::backend::Payload::RepairHistory { organisations, .. } => {
                    app.canonical_organisation_history = organisations.into();
                }
                _ => unreachable!("load_repair_history returns the history payload"),
            }
            app.refresh_history_model();
            app.undo_organisation_from_history(id);
            let started = std::time::Instant::now();
            while app.canonical_organisation_job.is_some() {
                assert!(started.elapsed().as_secs() < 60, "Undo did not finish");
                app.poll(&context);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            let page = &app.canonical_organisation;
            format!(
                "{} {}",
                page.error().unwrap_or_default(),
                page.result_message().unwrap_or_default()
            )
        };
        let away = |name: &str| f.temp.path().join(format!("away-{name}"));
        let renamed = |name: &str| games[0].path.with_file_name(name);
        for name in ["b.nes", "d.nes"] {
            std::fs::rename(renamed(name), away(name)).unwrap();
        }
        undo(&mut app, &older);
        assert!(games[0].path.exists());
        // Journals are ordered by the second they were written.
        std::thread::sleep(std::time::Duration::from_millis(1100));
        rename(games[3..].to_vec(), "c", "b_X");
        assert!(games[3].path.exists(), "refused: c.nes is as it was");
        assert!(!games[1].path.exists(), "b's old name is still free");
        for name in ["b.nes", "d.nes"] {
            std::fs::rename(away(name), renamed(name)).unwrap();
        }
        undo(&mut app, &older);
        assert!(games.iter().all(|g| g.path.exists()), "everything restored");
    }

    #[test]
    fn blue_history_retries_an_unfinished_bulk_undo() {
        retry_an_unfinished_undo(2);
    }

    #[test]
    fn blue_history_retries_an_unfinished_single_undo() {
        retry_an_unfinished_undo(250);
    }

    /// Every file under `root`, with its bytes.
    pub(super) fn tree(
        root: &std::path::Path,
    ) -> std::collections::BTreeMap<std::path::PathBuf, Vec<u8>> {
        let mut out = std::collections::BTreeMap::new();
        let mut folders = vec![root.to_path_buf()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    folders.push(path);
                } else {
                    let bytes = std::fs::read(&path).unwrap();
                    out.insert(path.strip_prefix(root).unwrap().to_path_buf(), bytes);
                }
            }
        }
        out
    }

    /// Every file a `gamelist.xml` or `metadata.pegasus.txt` under `root`
    /// names that is not there.
    fn dangling(root: &std::path::Path) -> std::collections::BTreeSet<String> {
        let mut out = std::collections::BTreeSet::new();
        for (path, bytes) in tree(root) {
            let folder = root.join(path.parent().unwrap());
            let text = String::from_utf8_lossy(&bytes);
            let named: Vec<String> = match path.file_name().unwrap().to_str() {
                Some("gamelist.xml") => ["path", "image", "thumbnail", "screenshot", "manual"]
                    .iter()
                    .flat_map(|tag| {
                        text.split(&format!("<{tag}>"))
                            .skip(1)
                            .filter_map(|rest| rest.split_once("</"))
                            .map(|(value, _)| value.replace("&amp;", "&").replace("&apos;", "'"))
                            .collect::<Vec<_>>()
                    })
                    .collect(),
                Some("metadata.pegasus.txt") => text
                    .lines()
                    .filter_map(|line| line.split_once(": "))
                    .filter(|(key, _)| *key == "file" || key.starts_with("assets."))
                    .map(|(_, value)| value.to_string())
                    .collect(),
                _ => continue,
            };
            for value in named {
                if !folder.join(&value).exists() {
                    out.insert(format!("{}: {value}", path.display()));
                }
            }
        }
        out
    }

    fn write(root: &std::path::Path, file: &str, text: &str) -> std::path::PathBuf {
        let path = root.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    /// A library in `temp/games` with these files, `games` of them catalogued.
    fn library_with(files: &[(&str, &str)], games: &[&str]) -> (Fixture, Vec<RuleGame>) {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("games");
        for (file, text) in files {
            write(&root, file, text);
        }
        let database = temp.path().join("library.sqlite3");
        let out = catalogue(&root, &database, games);
        (
            Fixture {
                temp,
                root,
                database,
            },
            out,
        )
    }

    fn catalogue(
        root: &std::path::Path,
        database: &std::path::Path,
        games: &[&str],
    ) -> Vec<RuleGame> {
        let mut db = archivefs_core::Database::open_or_create(database).unwrap();
        db.register_source_folders(std::slice::from_ref(&root.to_path_buf()))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        games
            .iter()
            .map(|file| {
                let path = root.join(file);
                let system = file.split('/').next().unwrap().to_string();
                let archive = archivefs_core::Archive::from_path_in_root(&path, root)
                    .unwrap_or_else(|| {
                        let metadata = std::fs::symlink_metadata(&path).unwrap();
                        archivefs_core::Archive {
                            path: path.clone(),
                            kind: archivefs_core::ArchiveKind::DirectGameImage,
                            identity: archivefs_core::ArchiveIdentity::from_path(
                                &path,
                                root,
                                Some(&metadata),
                            ),
                            health: archivefs_core::ArchiveHealth::Pending,
                        }
                    });
                let id = db
                    .upsert_archive(folder, root, &archive)
                    .unwrap()
                    .archive_id;
                db.set_manual_platform(id, &system).unwrap();
                RuleGame {
                    title: path.file_stem().unwrap().to_string_lossy().into_owned(),
                    path,
                    platform: system,
                }
            })
            .collect()
    }

    fn apply(
        f: &Fixture,
        games: Vec<RuleGame>,
        find: &str,
        replace: &str,
        chunk: usize,
    ) -> RuleState {
        let mut state = state_for(f);
        state.kind = RuleKind::FindReplace;
        state.find = find.into();
        state.replace = replace.into();
        state.apply_chunk = chunk;
        state.with_folder = games
            .iter()
            .any(|game| game.path.parent().and_then(|p| p.file_name()) == game.path.file_stem());
        state.start_preview(games);
        wait(&mut state);
        state.start_apply();
        wait(&mut state);
        state
    }

    /// `<system>/<Game>/` with the covers and both lists in the system
    /// folder: a renamed game and folder keep them, and Undo restores every
    /// byte and leaves no copies of the lists behind.
    #[test]
    fn a_renamed_game_folder_keeps_the_system_covers_and_lists() {
        let (f, games) = library_with(
            &[
                ("nes/Alpha_old/Alpha_old.nes", "alpha"),
                ("nes/covers/Alpha_old.png", "cover"),
                ("nes/assets/covers/Alpha_old.png", "cover 2"),
                ("nes/manuals/Alpha_old.pdf", "manual"),
                (
                    "nes/gamelist.xml",
                    "<gameList><game><path>./Alpha_old/Alpha_old.nes</path>\
                     <thumbnail>./covers/Alpha_old.png</thumbnail>\
                     <manual>./manuals/Alpha_old.pdf</manual></game></gameList>",
                ),
                (
                    "nes/metadata.pegasus.txt",
                    "collection: NES\r\n\r\ngame: Alpha_old\r\nfile: Alpha_old/Alpha_old.nes\r\n\
                     assets.box_front: assets/covers/Alpha_old.png\r\n",
                ),
            ],
            &["nes/Alpha_old/Alpha_old.nes"],
        );
        let before = tree(&f.root);
        let mut state = apply(&f, games, "_old", "", 250);
        let message = state.message.clone().unwrap();
        for file in [
            "nes/Alpha/Alpha.nes",
            "nes/covers/Alpha.png",
            "nes/assets/covers/Alpha.png",
            "nes/manuals/Alpha.pdf",
        ] {
            assert!(f.root.join(file).is_file(), "{file}: {message}");
        }
        assert!(dangling(&f.root).is_empty(), "{:?}", dangling(&f.root));
        let pegasus = std::fs::read_to_string(f.root.join("nes/metadata.pegasus.txt")).unwrap();
        assert!(pegasus.contains("file: Alpha/Alpha.nes\r\n"), "{pegasus:?}");
        assert!(pegasus.contains("game: Alpha_old\r\n"), "titles are left");
        state.start_undo();
        wait(&mut state);
        assert_eq!(tree(&f.root), before, "{:?}", state.message);
    }

    /// The app stopped after the artwork was renamed but before the lists
    /// were: finishing later re-points them.
    #[test]
    fn lists_catch_up_when_only_the_artwork_was_renamed() {
        use archivefs_core::dat::rom_organisation::playlist_follow as follow;
        let list = "<gameList><game><path>./a_old.nes</path>\
                    <image>./covers/a_old.png</image></game></gameList>";
        let (f, games) = library_with(
            &[
                ("nes/a_old.nes", "a"),
                ("nes/covers/a_old.png", "cover"),
                ("nes/gamelist.xml", list),
            ],
            &["nes/a_old.nes"],
        );
        let mut state = apply(&f, games, "_old", "", 250);
        // As it was after the artwork and before the list.
        std::fs::write(f.root.join("nes/gamelist.xml"), list).unwrap();
        let journal = f.temp.path().join("journal");
        let id = state.last_transaction[0].clone();
        follow::mark_follow_pending(&journal, &id);
        follow::finish_follows(None, &journal, None);
        assert!(dangling(&f.root).is_empty(), "{:?}", dangling(&f.root));
        state.start_undo();
        wait(&mut state);
        assert_eq!(
            std::fs::read_to_string(f.root.join("nes/gamelist.xml")).unwrap(),
            list
        );
    }

    /// Several batches: one account that counts what was left behind, History
    /// shows the follow lines on the one row, and its Undo question names the
    /// artwork and lists.
    #[test]
    fn a_batched_rename_says_what_was_left_and_history_shows_it() {
        let (f, games) = library_with(
            &[
                ("nes/a_X.nes", "a"),
                ("nes/b_X.nes", "b"),
                ("nes/covers/a_X.png", "a"),
                ("nes/covers/b_X.png", "b"),
                // Taken: the cover of `b_X` keeps its name.
                ("nes/covers/b.png", "other"),
            ],
            &["nes/a_X.nes", "nes/b_X.nes"],
        );
        let state = apply(&f, games, "_X", "", 1);
        let message = state.message.clone().unwrap();
        assert!(message.contains("1 artwork or manual file(s)"), "{message}");
        assert!(message.contains("1 file was left as it is"), "{message}");
        assert!(message.contains("already exists"), "{message}");
        let journal = f.temp.path().join("journal");
        let context = egui::Context::default();
        let mut app = super::super::tests::fixture(&context);
        app.canonical_organisation
            .configure_for_test(f.root.join("nes"), journal.clone());
        match super::super::backend::load_repair_history(&journal, &[]) {
            super::super::backend::Payload::RepairHistory { organisations, .. } => {
                app.canonical_organisation_history = organisations.into();
            }
            _ => unreachable!("load_repair_history returns the history payload"),
        }
        app.refresh_history_model();
        assert_eq!(app.history_view.entries.len(), 1, "one row");
        let record = app.history_view.entries[0]
            .playlists
            .as_ref()
            .expect("the follow record");
        let lines = super::super::history_view::playlist_lines(record).join("\n");
        for name in ["a.png", "Left ", "b_X.png"] {
            assert!(lines.contains(name), "{name}: {lines}");
        }
    }

    /// The Dreamcast and Atari ST shapes of the real library: flat "(Disc N)"
    /// files with no playlist, and "(Disk N of M)[tags]" files, each with
    /// covers and manuals named by stem and a gamelist beside them.
    #[test]
    fn flat_disc_sets_and_tagged_disks_keep_their_media_and_undo_restores_every_byte() {
        let entry = |file: &str, art: &str| {
            format!(
                "<game><path>./{file}</path><thumbnail>./covers/{art}.png</thumbnail>\
                 <manual>./manuals/{art}.pdf</manual></game>"
            )
        };
        let dc = ["Quest (USA) (Disc 1).chd", "Quest (USA) (Disc 2).rvz"];
        let st = [
            "Gem (Europe) (Disk 1 of 2)[cr TLC].st",
            "Gem (Europe) (Disk 2 of 2)[cr TLC].st",
        ];
        let stems: Vec<String> = dc
            .iter()
            .chain(st.iter())
            .map(|file| file.rsplit_once('.').unwrap().0.to_string())
            .collect();
        let list = format!(
            "<gameList>{}</gameList>",
            dc.iter()
                .chain(st.iter())
                .zip(&stems)
                .map(|(file, stem)| entry(file, stem))
                .collect::<String>()
        );
        let mut files: Vec<(String, String)> = Vec::new();
        for file in dc.iter().chain(st.iter()) {
            files.push((format!("psx/{file}"), "disc".into()));
        }
        for stem in &stems {
            files.push((format!("psx/covers/{stem}.png"), "art".into()));
            files.push((format!("psx/manuals/{stem}.pdf"), "pdf".into()));
        }
        files.push(("psx/gamelist.xml".into(), list));
        let refs: Vec<(&str, &str)> = files
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        let games: Vec<String> = dc
            .iter()
            .chain(st.iter())
            .map(|file| format!("psx/{file}"))
            .collect();
        let games: Vec<&str> = games.iter().map(String::as_str).collect();
        let (f, rows) = library_with(&refs, &games);
        let before = tree(&f.root);
        let mut state = apply(&f, rows, " (", " [r] (", 250);
        let message = state.message.clone().unwrap();
        for file in [
            "psx/Quest [r] (USA) [r] (Disc 1).chd",
            "psx/Quest [r] (USA) [r] (Disc 2).rvz",
            "psx/Gem [r] (Europe) [r] (Disk 1 of 2)[cr TLC].st",
            "psx/Gem [r] (Europe) [r] (Disk 2 of 2)[cr TLC].st",
            "psx/covers/Quest [r] (USA) [r] (Disc 2).png",
            "psx/manuals/Quest [r] (USA) [r] (Disc 1).pdf",
            "psx/covers/Gem [r] (Europe) [r] (Disk 1 of 2)[cr TLC].png",
            "psx/manuals/Gem [r] (Europe) [r] (Disk 2 of 2)[cr TLC].pdf",
        ] {
            assert!(
                f.root.join(file).is_file(),
                "{file}: {message} {:?}",
                tree(&f.root).keys().collect::<Vec<_>>()
            );
        }
        assert!(dangling(&f.root).is_empty(), "{:?}", dangling(&f.root));
        state.start_undo();
        wait(&mut state);
        assert_eq!(tree(&f.root), before, "{:?}", state.message);
    }

    /// Real layouts: a one-line playlist beside its same-named image, numbered
    /// discs under one playlist, and "(Disk N of M)" files.
    #[test]
    fn multi_disc_layouts_keep_their_media_and_undo_restores_every_byte() {
        let entry = |file: &str, art: &str| {
            format!(
                "<game><path>./{file}</path><thumbnail>./covers/{art}.png</thumbnail>\
                 <manual>./manuals/{art}.pdf</manual></game>"
            )
        };
        let one = "Solo (USA)";
        let two = "Pair (USA)";
        let disk = "Tape (Japan)(Disk 1 of 2)";
        let list = format!(
            "<gameList>{}{}{}{}{}</gameList>",
            entry("Solo (USA).chd", one),
            entry("Solo (USA).m3u", one),
            entry("Pair (USA).m3u", two),
            entry("Pair (USA) (Disc 1).chd", two),
            entry("Tape (Japan)(Disk 1 of 2).dsk", disk),
        );
        let pegasus = "game: Solo\nfile: Solo (USA).m3u\nassets.box_front: assets/covers/Solo (USA).png\n\n\
                       game: Pair\nfiles:\n  Pair (USA).m3u\n  Pair (USA) (Disc 2).chd\n";
        let mut files = vec![
            ("psx/Solo (USA).m3u", "Solo (USA).chd\n"),
            ("psx/Solo (USA).chd", "solo"),
            (
                "psx/Pair (USA).m3u",
                "Pair (USA) (Disc 1).chd\nPair (USA) (Disc 2).chd\n",
            ),
            ("psx/Pair (USA) (Disc 1).chd", "one"),
            ("psx/Pair (USA) (Disc 2).chd", "two"),
            ("psx/Tape (Japan)(Disk 1 of 2).dsk", "tape"),
            ("psx/gamelist.xml", list.as_str()),
            ("psx/metadata.pegasus.txt", pegasus),
            ("psx/assets/covers/Solo (USA).png", "art"),
        ];
        let art: Vec<String> = [one, two, disk]
            .iter()
            .flat_map(|name| {
                [
                    format!("psx/covers/{name}.png"),
                    format!("psx/manuals/{name}.pdf"),
                ]
            })
            .collect();
        files.extend(art.iter().map(|file| (file.as_str(), "art")));
        let (f, games) = library_with(
            &files,
            &[
                "psx/Solo (USA).chd",
                "psx/Solo (USA).m3u",
                "psx/Pair (USA).m3u",
                "psx/Pair (USA) (Disc 1).chd",
                "psx/Pair (USA) (Disc 2).chd",
                "psx/Tape (Japan)(Disk 1 of 2).dsk",
            ],
        );
        let before = tree(&f.root);
        let mut state = apply(&f, games, " (", " [r] (", 250);
        let message = state.message.clone().unwrap();
        for file in [
            "psx/Solo [r] (USA).chd",
            "psx/Solo [r] (USA).m3u",
            "psx/Pair [r] (USA) (Disc 2).chd",
            "psx/covers/Solo [r] (USA).png",
            "psx/assets/covers/Solo [r] (USA).png",
            "psx/manuals/Pair [r] (USA).pdf",
        ] {
            assert!(f.root.join(file).is_file(), "{file}: {message}");
        }
        assert_eq!(
            std::fs::read_to_string(f.root.join("psx/Solo [r] (USA).m3u")).unwrap(),
            "Solo [r] (USA).chd\n"
        );
        assert!(dangling(&f.root).is_empty(), "{:?}", dangling(&f.root));
        state.start_undo();
        wait(&mut state);
        assert_eq!(tree(&f.root), before, "{:?}", state.message);
    }

    /// Run by hand on a disposable copy of real library folders (never the
    /// library): every game is renamed in batches, checked, and undone.
    #[test]
    #[ignore = "needs EMUWIZ_RENAME_COPY, a disposable copy under /tmp"]
    fn a_copy_of_the_real_library_is_renamed_and_put_back() {
        let root = std::path::PathBuf::from(std::env::var_os("EMUWIZ_RENAME_COPY").unwrap());
        let root = std::fs::canonicalize(root).unwrap();
        assert!(root.starts_with("/tmp"), "only a disposable copy");
        let before = tree(&root);
        let games: Vec<String> = before
            .keys()
            .filter(|path| {
                path.extension().is_some_and(|x| {
                    ["chd", "zip", "m3u", "dsk", "hdf", "cue", "nes"]
                        .iter()
                        .any(|known| x.eq_ignore_ascii_case(known))
                })
            })
            .map(|path| path.to_str().unwrap().to_string())
            .collect();
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("library.sqlite3");
        let names: Vec<&str> = games.iter().map(String::as_str).collect();
        let rows = catalogue(&root, &database, &names);
        let f = Fixture {
            temp,
            root: root.clone(),
            database,
        };
        let missing_before = dangling(&root);
        let mut state = state_for(&f);
        state.kind = RuleKind::FindReplace;
        state.find = " (".into();
        state.replace = " [r] (".into();
        state.with_folder = true;
        let started = std::time::Instant::now();
        let finish = |state: &mut RuleState| {
            loop {
                state.poll();
                if !state.busy() {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        };
        state.start_preview(rows);
        finish(&mut state);
        println!(
            "preview: {} games, {} ready, {:?}",
            games.len(),
            state.ready_count(),
            started.elapsed()
        );
        state.start_apply();
        finish(&mut state);
        println!("apply {:?}: {:?}", started.elapsed(), state.message);
        let after = tree(&root);
        let missing: Vec<_> = dangling(&root)
            .into_iter()
            .map(|line| line.replace(" [r] (", " ("))
            .filter(|line| !missing_before.contains(line))
            .collect();
        println!(
            "references broken by the rename: {} {:?}",
            missing.len(),
            &missing[..missing.len().min(10)]
        );
        let renamed = |folder: &str| {
            after
                .keys()
                .filter(|path| path.to_string_lossy().contains(folder))
                .filter(|path| path.to_string_lossy().contains(" [r] ("))
                .count()
        };
        println!(
            "renamed covers {} screenshots {} manuals {}",
            renamed("covers/"),
            renamed("screenshots/"),
            renamed("manuals/")
        );
        state.start_undo();
        finish(&mut state);
        println!("undo {:?}: {:?}", started.elapsed(), state.message);
        let restored = tree(&root);
        let differs: Vec<_> = before
            .keys()
            .chain(restored.keys())
            .filter(|path| before.get(*path) != restored.get(*path))
            .collect();
        assert!(
            differs.is_empty(),
            "{} differ: {:?}",
            differs.len(),
            &differs[..differs.len().min(10)]
        );
        assert!(missing.is_empty());
    }

    /// With only the second step's list follow-back done, the list is not
    /// yet as it was before the rename, so no copy of it may be removed.
    #[test]
    fn list_copies_stay_until_the_list_is_as_it_was_before_the_rename() {
        use archivefs_core::dat::rom_organisation::playlist_follow as follow;
        let list = "<gameList><game><path>./a_X.nes</path></game>\
                    <game><path>./b_X.nes</path></game></gameList>";
        let (f, games) = library_with(
            &[
                ("nes/a_X.nes", "a"),
                ("nes/b_X.nes", "b"),
                ("nes/gamelist.xml", list),
            ],
            &["nes/a_X.nes", "nes/b_X.nes"],
        );
        let state = apply(&f, games, "_X", "", 1);
        let journal = f.temp.path().join("journal");
        let copies = || {
            std::fs::read_dir(f.root.join("nes"))
                .unwrap()
                .flatten()
                .filter(|e| e.file_name().to_string_lossy().contains(".emuwiz-before-"))
                .count()
        };
        assert_eq!(copies(), 1, "one copy for the whole rename");
        // The games are all back; only the second step's list follows.
        archivefs_core::dat::rom_organisation::game_rename::undo_rename_group(
            &journal,
            state.last_transaction.last().unwrap(),
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let second = state.last_transaction.last().unwrap().clone();
        let back: std::collections::BTreeMap<_, _> =
            follow::bulk_transactions(&journal, std::slice::from_ref(&second))
                .iter()
                .filter(|t| t.transaction_id == second)
                .flat_map(|t| &t.entries)
                .map(|e| (e.destination_path.clone(), e.source_path.clone()))
                .collect();
        follow::follow_in_home(
            None,
            &journal,
            &[second.as_str()],
            follow::FollowKind::Undo,
            &back,
        );
        assert!(
            copies() >= 2,
            "the list is not the original yet: every copy stays"
        );
        // Every step followed back: the list is the original and the copies go.
        follow::finish_follows(None, &journal, Some(&state.last_transaction));
        assert_eq!(
            std::fs::read_to_string(f.root.join("nes/gamelist.xml")).unwrap(),
            list
        );
        assert_eq!(copies(), 0);
    }

    #[test]
    fn step_ids_sort_numerically() {
        let mut ids = vec!["bulk-10", "bulk-9", "bulk-100", "bulk-1"];
        ids.sort_by_key(|id| {
            archivefs_core::dat::rom_organisation::playlist_follow::natural_key(id)
        });
        assert_eq!(ids, ["bulk-1", "bulk-9", "bulk-10", "bulk-100"]);
    }
}

#[cfg(test)]
mod forget_undone_tests {
    use super::RuleState;
    use std::collections::BTreeSet;

    fn state(ids: &[&str]) -> RuleState {
        RuleState {
            last_transaction: ids.iter().map(|id| id.to_string()).collect(),
            ..RuleState::default()
        }
    }

    /// Undone from History: the Rename page stops offering Undo for that
    /// rename, and keeps offering it for renames History did not undo.
    #[test]
    fn a_rename_undone_in_history_is_no_longer_offered_for_undo_here() {
        let mut page = state(&["a", "b", "c"]);
        assert!(page.forget_undone(&BTreeSet::from(["b", "zzz"])));
        assert_eq!(page.last_transaction, ["a", "c"], "unrelated ones stay");
        assert!(!page.forget_undone(&BTreeSet::from(["other"])));
        assert_eq!(page.last_transaction, ["a", "c"]);
        assert!(page.forget_undone(&BTreeSet::from(["a", "c"])));
        assert!(page.last_transaction.is_empty(), "no Undo button is left");
    }

    #[test]
    fn nothing_undone_changes_nothing() {
        let mut page = state(&["a"]);
        assert!(!page.forget_undone(&BTreeSet::new()));
        assert_eq!(page.last_transaction, ["a"]);
    }
}

#[cfg(test)]
mod second_copy_tests {
    use super::*;
    use archivefs_core::dat::rom_organisation::name_sources::{CandidateName, CandidateStatus};

    fn row(file: &str, preview: &str, proposed: Option<&str>) -> RuleRow {
        RuleRow {
            source: std::path::PathBuf::from(format!("/games/bbc/{file}")),
            title: "Game".into(),
            current: file.into(),
            proposed: proposed.map(|stem| CandidateName {
                stem: stem.into(),
                label: "catalogue TOSEC".into(),
                status: CandidateStatus::Applicable,
                audited: None,
                disc_tracks: Vec::new(),
            }),
            candidates: Vec::new(),
            agreed: None,
            preview: Err(preview.into()),
            refusal: None,
        }
    }

    const TAKEN: &str =
        "This rename cannot be done: the destination already exists; nothing is overwritten";

    #[test]
    fn a_copy_whose_name_the_other_copy_already_has_is_a_second_copy_not_review() {
        let state = RuleState {
            rows: vec![
                row("3D Tanx (1984)(DKtronics).zip", NAME_UNCHANGED, None),
                row(
                    "3D Tanx (Europe).zip",
                    TAKEN,
                    Some("3D Tanx (1984)(DKtronics)"),
                ),
                // Taken by a file that is not a game of the page: not said to be a copy.
                row("Other (Europe).zip", TAKEN, Some("Other (1985)(Somebody)")),
            ],
            ..Default::default()
        };
        let copies: Vec<_> = state
            .rows
            .iter()
            .filter(|row| second_copy(&state, row))
            .map(|row| row.current.clone())
            .collect();
        assert_eq!(copies, ["3D Tanx (Europe).zip"]);
    }

    /// A system of tens of thousands of games, many of them second copies,
    /// is counted and listed on every frame: looking through every row for
    /// every row took minutes there. Same answers, in a moment.
    #[test]
    fn counting_and_listing_second_copies_does_not_look_through_every_row_for_each() {
        let games = 20_000;
        let mut rows = Vec::new();
        for n in 0..games {
            rows.push(row(
                &format!("Game {n} (1984)(Acme).zip"),
                NAME_UNCHANGED,
                None,
            ));
            rows.push(row(
                &format!("Game {n} (Europe).zip"),
                TAKEN,
                Some(&format!("Game {n} (1984)(Acme)")),
            ));
        }
        let state = RuleState {
            rows,
            filter: RowFilter::SecondCopy,
            ..Default::default()
        };
        let started = std::time::Instant::now();
        let counted = view::count_for_tests(&state, RowFilter::SecondCopy);
        let listed = state.listed().len();
        assert_eq!((counted, listed), (games, games));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "took {:?}",
            started.elapsed()
        );
    }

    /// The page asks for every pill, the list and the advice on every frame. On
    /// a long list those are kept while nothing changed: thirty asks in a frame
    /// look through the rows once.
    #[test]
    fn a_long_list_is_looked_through_once_for_many_asks_in_a_frame() {
        let rows = (0..frame_memo::LONG_LIST + 100)
            .map(|n| row(&format!("Game {n}.zip"), NAME_UNCHANGED, None))
            .collect();
        let state = RuleState {
            rows,
            filter: RowFilter::Unchanged,
            ..Default::default()
        };
        for _ in 0..30 {
            assert_eq!(state.listed().len(), frame_memo::LONG_LIST + 100);
            assert_eq!(
                view::count_for_tests(&state, RowFilter::Unchanged),
                frame_memo::LONG_LIST + 100
            );
        }
        assert_eq!(
            state.worked_out(),
            2,
            "one look for the list, one for the pill"
        );
        // A pass slower than any time limit is still kept: nothing changed.
        let before = state.worked_out();
        std::thread::sleep(std::time::Duration::from_millis(1100));
        state.listed();
        assert_eq!(state.worked_out(), before, "kept while nothing changed");
        // Another list is seen at once.
        state.another_list();
        state.listed();
        assert_eq!(state.worked_out(), before + 1);
        // A short list is always answered fresh.
        let short = RuleState {
            rows: vec![row("A.zip", NAME_UNCHANGED, None)],
            filter: RowFilter::Unchanged,
            ..Default::default()
        };
        for _ in 0..3 {
            short.listed();
        }
        assert_eq!(short.worked_out(), 0);
    }

    /// A preview only reads the library: it is work of the person, but it is
    /// not work that saves, so a count under way is not given up for it.
    #[test]
    fn a_preview_is_not_work_that_saves() {
        let (_sender, receiver) = std::sync::mpsc::channel();
        let state = RuleState {
            previewing: Some(receiver),
            ..Default::default()
        };
        assert!(state.busy_with_other_work(), "the page is busy");
        assert!(!state.busy_saving(), "but nothing is being saved");
        let (_sender, undo) = std::sync::mpsc::channel();
        let state = RuleState {
            undoing: Some(undo),
            ..Default::default()
        };
        assert!(state.busy_saving());
    }

    /// A preview made before the count finished shows games as "not checked
    /// yet"; when the count's results arrive they are judged again on their
    /// own, and a preview with nothing unnamed is left alone.
    #[test]
    fn a_finished_count_makes_a_preview_judge_its_unnamed_games_again() {
        let mut state = RuleState {
            rows: vec![row(
                "A.zip",
                archivefs_core::dat::rom_organisation::name_sources::NO_VERIFIED_NAME,
                None,
            )],
            ..Default::default()
        };
        state.count_arrived();
        assert!(state.will_look_at_unnamed());
        let mut named = RuleState {
            rows: vec![row("B.zip", NAME_UNCHANGED, None)],
            ..Default::default()
        };
        named.count_arrived();
        assert!(!named.will_look_at_unnamed());
    }

    #[test]
    fn the_indexed_answer_for_a_second_copy_is_the_single_row_answer() {
        let rows = vec![
            row("A (1984)(X).zip", NAME_UNCHANGED, None),
            row("A (Europe).zip", TAKEN, Some("A (1984)(X)")),
            row("B (Europe).zip", TAKEN, Some("B (1985)(Y)")),
            row("C (Europe).zip", NAME_UNCHANGED, None),
        ];
        let state = RuleState {
            rows,
            ..Default::default()
        };
        let index = unchanged_by_place(&state.rows);
        for row in &state.rows {
            assert_eq!(
                second_copy(&state, row),
                second_copy_in(&index, row),
                "{}",
                row.current
            );
        }
        assert_eq!(
            state
                .rows
                .iter()
                .filter(|row| second_copy_in(&index, row))
                .count(),
            1
        );
    }
}

#[cfg(test)]
mod scummvm_tests {
    use super::*;
    use archivefs_core::dat::rom_organisation::name_sources as names;

    #[test]
    fn a_scummvm_game_is_title_only_with_its_reason_and_never_waits_for_a_check() {
        let folder = std::path::PathBuf::from("/games/scummvm-test-only/Monkey Island");
        let guessed = std::path::PathBuf::from("/games/scummvm-test-only/Fan Game");
        titles::set_scummvm(
            [
                (
                    folder.clone(),
                    titles::scummvm_reason_for(Some("header_identity")),
                ),
                (
                    guessed.clone(),
                    titles::scummvm_reason_for(Some("heuristic-path-detector")),
                ),
            ]
            .into(),
        );
        let mut state = RuleState::default();
        for path in [&folder, &guessed] {
            let mut row = RuleRow {
                source: path.clone(),
                title: "Game".into(),
                current: "Game".into(),
                proposed: None,
                agreed: None,
                candidates: Vec::new(),
                preview: Err(names::NO_VERIFIED_NAME.into()),
                refusal: None,
            };
            titles::hold_back_file_rename(&mut row);
            state.platforms.insert(path.clone(), "scummvm".into());
            state.rows.push(row);
        }
        assert_eq!(
            state.rows[0].preview.as_ref().err().map(String::as_str),
            Some(names::SCUMMVM_ITSELF_ROW)
        );
        assert_eq!(
            state.rows[1].preview.as_ref().err().map(String::as_str),
            Some(names::SCUMMVM_NAME_MATCH_ROW)
        );
        for row in &state.rows {
            assert!(keeps_name(row) && !needs_review(row), "{:?}", row.preview);
            assert!(titles::title_only(&row.source));
            assert!(
                catalogue_route::state_of(&state, row).is_none(),
                "no Check button: a check can only fail"
            );
        }
        // A game kept as a folder: the preview found no file to rename.
        let ps3 = std::path::PathBuf::from("/games/ps3-test-only/BLES00001");
        let mut row = RuleRow {
            source: ps3.clone(),
            title: "Game".into(),
            current: "BLES00001".into(),
            proposed: None,
            agreed: None,
            candidates: Vec::new(),
            preview: Err(
                "This rename cannot be done: the source is not a supported file object".into(),
            ),
            refusal: None,
        };
        titles::hold_back_file_rename(&mut row);
        assert_eq!(
            row.preview.as_ref().err().map(String::as_str),
            Some(names::FOLDER_GAME_ROW)
        );
        assert!(keeps_name(&row) && !needs_review(&row) && titles::title_only(&ps3));
        // Any other game is untouched by it.
        assert!(titles::scummvm_reason(std::path::Path::new("/games/nes/a.nes")).is_none());
    }

    fn plain_row(path: &std::path::Path, title: &str) -> RuleRow {
        RuleRow {
            source: path.to_path_buf(),
            title: title.into(),
            current: title.into(),
            proposed: None,
            agreed: None,
            candidates: Vec::new(),
            preview: Err(names::NO_VERIFIED_NAME.into()),
            refusal: None,
        }
    }

    #[test]
    fn a_detected_title_waits_for_the_person_and_is_never_a_verified_name() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let locked = dir.path().join("locked");
        std::fs::create_dir(&locked).unwrap();
        let game = locked.join("disc.iso");
        std::fs::write(&game, b"x").unwrap();
        let open_game = dir.path().join("open.iso");
        std::fs::write(&open_game, b"x").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
        let (row, open_row) = (plain_row(&game, "disc"), plain_row(&open_game, "open"));
        titles::probe_read_only(&[row.clone(), open_row.clone()]);
        // Only a process that cannot write anyway (root) sees nothing to test.
        let root = unsafe { libc::geteuid() } == 0;
        if !root {
            assert!(
                titles::title_only(&game),
                "a read-only folder is title only"
            );
        }
        assert!(!titles::title_only(&open_game), "a writable game is not");
        titles::set_detected(
            [
                (
                    game.clone(),
                    ("Header Title".to_string(), titles::DetectedFrom::Header),
                ),
                (
                    open_game.clone(),
                    ("Other Title".to_string(), titles::DetectedFrom::Header),
                ),
            ]
            .into(),
        );
        let mut state = RuleState::default();
        // Nothing applies by itself.
        assert!(
            titles::pending(
                std::slice::from_ref(&row),
                &Default::default(),
                RuleKind::Catalogue,
                &state.titles
            )
            .is_empty()
        );
        state
            .titles
            .detected
            .accept([game.clone(), open_game.clone()]);
        let pending = titles::pending(
            &[row.clone(), open_row],
            &Default::default(),
            RuleKind::Catalogue,
            &state.titles,
        );
        if !root {
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].2.text(), "Header Title");
            assert!(matches!(pending[0].2, titles::NewTitle::Detected(_)));
            assert!(
                pending[0]
                    .2
                    .source_words()
                    .contains("not checked against a catalogue")
            );
        }
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn a_path_the_check_cannot_settle_is_neither_read_only_nor_missing() {
        let gone = std::path::PathBuf::from("/nonexistent-phoenix-test/dir/game.iso");
        titles::probe_read_only(&[plain_row(&gone, "game")]);
        assert!(!titles::title_only(&gone));
    }

    #[test]
    fn the_disc_header_title_is_read_from_the_saved_identity_report() {
        let mut image = vec![0u8; 0x400];
        image[0..6].copy_from_slice(b"SMNE01");
        image[0x18..0x1c].copy_from_slice(&[0x5d, 0x1c, 0x9e, 0xa3]);
        image[0x20..0x20 + 8].copy_from_slice(b"My Title");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.iso");
        std::fs::write(&path, &image).unwrap();
        let report =
            archivefs_core::game_identity::inspect_catalogued_game_identity(&path, Some("Wii"));
        assert_eq!(
            titles::detected_from_report(&report),
            Some(("My Title".to_string(), titles::DetectedFrom::Header))
        );
    }

    #[test]
    fn a_raw_n64_name_is_offered_only_where_the_title_is_still_the_file_name() {
        let bare = std::path::PathBuf::from("/games-n64-test/Star Fox 64.z64");
        let named = std::path::PathBuf::from("/games-n64-test/Zelda.z64");
        titles::set_detected(
            [
                (
                    bare.clone(),
                    ("STARFOX64".to_string(), titles::DetectedFrom::RawHeader),
                ),
                (
                    named.clone(),
                    ("ZELDA".to_string(), titles::DetectedFrom::RawHeader),
                ),
            ]
            .into(),
        );
        let bare_row = plain_row(&bare, "Star Fox 64");
        let mut named_row = plain_row(&named, "The Legend of Zelda: Ocarina of Time");
        named_row.current = "Zelda".into();
        assert_eq!(
            titles::detected_title(&bare_row).as_deref(),
            Some("STARFOX64")
        );
        assert_eq!(titles::detected_title(&named_row), None);
        // A header read as ordinary text (a disc) is not held back.
        titles::set_detected(
            [(
                named.clone(),
                ("Zelda Disc".to_string(), titles::DetectedFrom::Header),
            )]
            .into(),
        );
        assert_eq!(
            titles::detected_title(&named_row).as_deref(),
            Some("Zelda Disc")
        );
    }
}
