//! Settles an ES-DE artwork rename that stopped between a gamelist tag and
//! its picture.
//!
//! The change is recorded in History (`PlaylistEvent::tag_steps`) before the
//! first tag is written: the gamelist, its fingerprint before and after, each
//! tag's text before and after, and each picture with its identity. A stop
//! part-way leaves the gamelist and the pictures each at one of their two
//! names. On start-up this looks at what is really there and writes only when
//! the state is exactly one it recorded:
//!
//! - gamelist as it was after the change, picture still at its old name: the
//!   picture is renamed (or, when the new name is taken, the tag is put back);
//! - an Undo of such a half step: the tag is put back, so the result is the
//!   whole old state;
//! - anything else, including a gamelist ES-DE changed since: nothing is
//!   changed and History says why;
//! - ES-DE open, or the gamelist or media folder not answering: nothing is
//!   changed and it stays open for the next start.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use super::playlist_follow::{
    FollowKind, PlaylistEvent, Target, append_event, events_of, record_event_for, record_folder,
};
use crate::dat::rename_apply::noclobber::rename_noreplace;
use crate::es_de_gamelist_relink::{replace_checked, seal};
use crate::es_de_media_follow::identity;
use crate::es_de_media_tags::{TagStep, fingerprint, swap_tags};
use crate::retroarch_playlist_relink::RelinkReport;

/// Where one picture is now.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Where {
    /// At its first name, the second free.
    First,
    /// At its second name, the first free: the very file recorded.
    Second,
    /// Both names are taken.
    Both,
    /// Neither is there (or the file is not the recorded one).
    Other,
}

fn present(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok()
}

fn locate(from: &Path, to: &Path, identity_of: (u64, u64, u64)) -> Where {
    match (present(from), present(to)) {
        (true, false) if identity(from) == Some(identity_of) => Where::First,
        (false, true) if identity(to) == Some(identity_of) => Where::Second,
        (true, true) => Where::Both,
        _ => Where::Other,
    }
}

/// Whether a planned event with gamelist steps has no completed event of its
/// kind after it.
fn is_open(events: &[PlaylistEvent], at: usize) -> bool {
    let event = &events[at];
    event.planned
        && event.target == Target::EsDeMedia
        && !event.tag_steps.is_empty()
        && !events[at + 1..].iter().any(|later| {
            later.target == Target::EsDeMedia && later.kind == event.kind && !later.planned
        })
}

/// How many gamelist changes of `history_ids` are still open.
pub(super) fn open_steps(journal_dir: &Path, history_ids: &[&str]) -> usize {
    history_ids
        .iter()
        .map(|id| {
            let events = events_of(journal_dir, id);
            (0..events.len()).filter(|&at| is_open(&events, at)).count()
        })
        .sum()
}

enum Outcome {
    /// Nothing was changed and nothing is wrong: the normal follow redoes it.
    Untouched,
    /// Made whole; the pictures now at their second name.
    Settled(Vec<(PathBuf, PathBuf)>, Vec<(u64, u64, u64)>, String),
    /// Nothing changed, and why (the person sees this in History).
    Hold(String),
    /// A folder or file did not answer: try again next start.
    Wait,
}

fn settle_step(step: &TagStep, reverse: bool, stamp: u64) -> Outcome {
    let Ok(first) = seal(&step.gamelist) else {
        return Outcome::Wait;
    };
    let now = fingerprint(&first.bytes);
    let tag_new = if now == step.after_sha {
        true
    } else if now == step.before_sha {
        false
    } else {
        return Outcome::Hold(format!(
            "{} has changed since this rename was made (ES-DE or an editor wrote it), so nothing was changed. The picture and its tag may name different files; check them before the next rename.",
            step.gamelist.display()
        ));
    };
    let spots: Vec<Where> = step
        .pictures
        .iter()
        .map(|(from, to, id)| locate(from, to, *id))
        .collect();
    if spots.contains(&Where::Other)
        && step
            .pictures
            .iter()
            .all(|(f, t, _)| !present(f) && !present(t))
    {
        // The media folder is probably not there at all.
        return Outcome::Wait;
    }
    let write = |pairs: &[(String, String)]| -> Result<(), String> {
        let text = std::str::from_utf8(&first.bytes).map_err(|_| "not UTF-8 text".to_string())?;
        match swap_tags(text, pairs)? {
            Some(new_text) => replace_checked(&step.gamelist, &first, &new_text, stamp).map(|_| ()),
            None => Err("the tag was not found".into()),
        }
    };
    let unfit = || {
        Outcome::Hold(format!(
            "A picture and its tag in {} are not in a state EmuWiz recorded (a file was moved or replaced), so nothing was changed.",
            step.gamelist.display()
        ))
    };
    let swapped = |forward: bool| -> Vec<(String, String)> {
        step.tags
            .iter()
            .map(|(old, new)| {
                if forward {
                    (old.clone(), new.clone())
                } else {
                    (new.clone(), old.clone())
                }
            })
            .collect()
    };
    if !reverse {
        // Target: the second name, tag and picture.
        if !tag_new {
            return if spots.iter().all(|w| *w == Where::First) {
                Outcome::Untouched
            } else {
                unfit()
            };
        }
        if spots.iter().any(|w| matches!(w, Where::Other)) {
            return unfit();
        }
        let mut done = Vec::new();
        let mut identities = Vec::new();
        let mut back = Vec::new();
        for (((from, to, id), spot), tag) in step.pictures.iter().zip(&spots).zip(&step.tags) {
            match spot {
                Where::Second => {
                    done.push((from.clone(), to.clone()));
                    identities.push(*id);
                }
                Where::First => match rename_noreplace(from, to) {
                    Ok(()) => {
                        done.push((from.clone(), to.clone()));
                        identities.push(*id);
                    }
                    Err(_) => back.push((tag.1.clone(), tag.0.clone())),
                },
                Where::Both => back.push((tag.1.clone(), tag.0.clone())),
                Where::Other => {}
            }
        }
        if !back.is_empty()
            && let Err(why) = write(&back)
        {
            return Outcome::Hold(format!(
                "A picture could not be renamed because its new name is taken, and its tag in {} could not be put back ({why}). Nothing else was changed.",
                step.gamelist.display()
            ));
        }
        let said = if back.is_empty() {
            format!(
                "Finished an interrupted rename of ES-DE artwork named in {}.",
                step.gamelist.display()
            )
        } else {
            format!(
                "An interrupted rename of ES-DE artwork was settled: {} picture(s) could not take their new name, so their tags in {} were put back.",
                back.len(),
                step.gamelist.display()
            )
        };
        Outcome::Settled(done, identities, said)
    } else {
        // Target: the first name, tag and picture.
        if !tag_new {
            return if spots.iter().all(|w| *w == Where::First) {
                Outcome::Settled(Vec::new(), Vec::new(), String::new())
            } else {
                unfit()
            };
        }
        if spots
            .iter()
            .any(|w| matches!(w, Where::Both | Where::Other))
        {
            return unfit();
        }
        for ((from, to, _), spot) in step.pictures.iter().zip(&spots) {
            if *spot == Where::Second && rename_noreplace(to, from).is_err() {
                return Outcome::Hold(format!(
                    "{} could not be renamed back, so nothing more was changed.",
                    to.display()
                ));
            }
        }
        match write(&swapped(false)) {
            Ok(()) => Outcome::Settled(
                Vec::new(),
                Vec::new(),
                format!(
                    "Undid an interrupted rename of ES-DE artwork: the pictures and their tags in {} have their old names.",
                    step.gamelist.display()
                ),
            ),
            Err(why) => Outcome::Hold(format!(
                "The pictures are back, but their tags in {} could not be put back ({why}).",
                step.gamelist.display()
            )),
        }
    }
}

/// Settles every open gamelist change of `history_ids` for a run of `kind`
/// (an Undo drives an open follow back to the old names; anything else
/// finishes it). Returns the lines for the outcome message.
pub(super) fn settle_open_steps(
    journal_dir: &Path,
    history_ids: &[&str],
    kind: FollowKind,
    es_de_running: bool,
) -> Vec<String> {
    let mut lines = Vec::new();
    let stamp = crate::dat::sources::now_unix();
    for id in history_ids {
        let events = events_of(journal_dir, id);
        for at in 0..events.len() {
            if !is_open(&events, at) {
                continue;
            }
            if es_de_running {
                lines.push("ES-DE may be open, so an interrupted artwork rename was left as it is until it is closed.".into());
                continue;
            }
            let event = &events[at];
            let reverse = kind == FollowKind::Undo && event.kind == FollowKind::Follow;
            let moves: BTreeMap<PathBuf, PathBuf> = event.moves.iter().cloned().collect();
            let mut report = RelinkReport::default();
            let mut said = Vec::new();
            let mut hold: Vec<String> = Vec::new();
            let mut waiting = false;
            let mut acted = false;
            for step in &event.tag_steps {
                match settle_step(step, reverse, stamp) {
                    Outcome::Untouched => {}
                    Outcome::Settled(done, identities, line) => {
                        acted = true;
                        report.items += done.len();
                        report.rewritten.extend(done);
                        report.identities.extend(identities);
                        if !line.is_empty() {
                            said.push(line);
                        }
                    }
                    Outcome::Hold(why) => hold.push(why),
                    Outcome::Wait => waiting = true,
                }
            }
            if waiting || (!acted && hold.is_empty()) {
                // Waiting, or nothing to settle (the normal follow redoes it).
                continue;
            }
            if !hold.is_empty() {
                // Left open, with the reason, once.
                let again = events
                    .iter()
                    .any(|e| e.planned && e.skipped.iter().any(|(_, w)| hold.contains(w)));
                if !again {
                    let note = PlaylistEvent {
                        target: Target::EsDeMedia,
                        kind: event.kind,
                        at_unix: stamp,
                        moves: event.moves.clone(),
                        retroarch_running: false,
                        items: 0,
                        rewritten: Vec::new(),
                        skipped: hold
                            .iter()
                            .map(|why| (event.tag_steps[0].gamelist.clone(), why.clone()))
                            .collect(),
                        planned: true,
                        identities: Vec::new(),
                        moved_entries: Vec::new(),
                        romm: Vec::new(),
                        tag_steps: Vec::new(),
                    };
                    let _ = append_event(&record_folder(journal_dir), id, &note);
                }
                lines.extend(hold);
                continue;
            }
            if let Some(why) = record_event_for(
                Target::EsDeMedia,
                journal_dir,
                &[id],
                event.kind,
                &moves,
                &report,
            ) {
                lines.push(why);
            }
            lines.extend(said);
        }
    }
    lines
}

#[cfg(test)]
#[path = "playlist_follow_tags_tests.rs"]
mod tests;
