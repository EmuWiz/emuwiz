//! A game its catalogues name differently: the proposed names side by side,
//! each with its region, revision and catalogue, and the three answers the
//! person has (owner 2027-01-01): use one, keep the current name, or decide
//! later.
//!
//! The region and revision words come from the shared preference rule in
//! the core (`dat::name_preference`), the same the DAT Catalogue Centre
//! prints; nothing is read from a file or a list for this.

use eframe::egui;

use std::path::{Path, PathBuf};

use archivefs_core::SavedNameCandidates;
use archivefs_core::dat::name_preference::{OwnerChoice, OwnerDecision};
use archivefs_core::dat::rom_organisation::name_sources::{CandidateName, CandidateStatus};

use crate::ui::page_kit;
use crate::ui::theme::blue;

use super::RuleRow;

/// The saved names and decisions, by the game's path.
pub(super) type Saved = std::collections::HashMap<PathBuf, SavedNameCandidates>;

/// Reads those of the listed games in one query. A library that cannot answer
/// has none: the page keeps its plain text.
pub(super) fn read(
    db: &archivefs_core::Database,
    games: &[archivefs_core::dat::rom_organisation::name_sources::RuleGame],
) -> Saved {
    db.name_candidates_at(&games.iter().map(|game| game.path.clone()).collect())
        .unwrap_or_default()
        .into_iter()
        .map(|saved| (saved.path.clone(), saved))
        .collect()
}

/// The person's decision for this game, while it still holds.
pub(super) fn standing<'a>(saved: &'a Saved, path: &Path) -> Option<&'a OwnerChoice> {
    saved
        .get(path)
        .and_then(SavedNameCandidates::standing_decision)
        .map(|decision| &decision.choice)
}

/// Saves a decision (or takes it back with `None`) off the window thread and
/// keeps the page's copy in step, so the answer shows at once. What comes back
/// says when the library has it: only then can the game's row be made again.
pub(super) fn decide(
    saved: &mut Saved,
    database: PathBuf,
    path: &Path,
    choice: Option<OwnerChoice>,
) -> Option<std::sync::mpsc::Receiver<()>> {
    let game = saved.get_mut(path)?;
    game.decision = choice
        .clone()
        .map(|choice| OwnerDecision::new(choice, &game.file, &game.candidates));
    let id = game.archive_id;
    let (done, saved) = std::sync::mpsc::channel();
    crate::gui_v2::backend::spawn_worker(move || {
        let saved =
            archivefs_core::Database::open_existing(&database).and_then(|mut db| match choice {
                Some(choice) => db.set_name_decision(id, choice),
                None => db.clear_name_decision(id),
            });
        if let Err(error) = saved {
            log::warn!("the name decision was not saved: {error}");
        }
        let _ = done.send(());
    });
    Some(saved)
}

/// Whether the row is ready under the name the person chose for it: it says
/// so, and the choice can be taken back.
pub(super) fn ready_as_chosen(saved: &Saved, row: &RuleRow) -> bool {
    row.preview.is_ok()
        && row.agreed.is_none()
        && matches!(standing(saved, &row.source), Some(OwnerChoice::Use(_)))
}

/// One proposed name as the person sees it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Shown {
    pub name: String,
    pub region: String,
    pub revision: String,
    pub source: String,
    /// Which file of an archive this name is for, where the check noted it.
    pub member: Option<String>,
}

/// The saved names of a game as shown.
pub(super) fn shown_saved(game: &SavedNameCandidates) -> Vec<Shown> {
    game.candidates
        .iter()
        .map(|candidate| {
            let (region, revision) = candidate.region_and_revision();
            Shown {
                name: candidate.entry_name.clone(),
                region: region.unwrap_or_else(|| NOT_STATED.to_owned()),
                revision: revision.unwrap_or_else(|| NOT_STATED.to_owned()),
                source: candidate.catalogue.clone(),
                member: candidate.member.clone(),
            }
        })
        .collect()
}

/// The preview's own names of a row as shown.
pub(super) fn shown_row(row: &RuleRow) -> Vec<Shown> {
    row.candidates
        .iter()
        .map(|candidate| {
            let (region, revision) = region_and_revision(candidate);
            Shown {
                name: candidate.stem.clone(),
                region,
                revision,
                // The label says "catalogue ..."; "Source:" already does.
                source: candidate
                    .label
                    .strip_prefix("catalogue ")
                    .unwrap_or(&candidate.label)
                    .to_owned(),
                member: None,
            }
        })
        .collect()
}

/// What the person answered for one game: the name by its place in the row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer {
    Use(usize),
    KeepCurrent,
    Later,
}

/// The line for a game the person already answered for.
pub(super) fn answered_words(choice: &OwnerChoice) -> String {
    match choice {
        OwnerChoice::Use(key) => format!("You chose the name \"{}\".", key.entry_name),
        OwnerChoice::KeepCurrent => "You chose to keep the current name.".to_owned(),
        OwnerChoice::Deferred => "You chose to decide later.".to_owned(),
    }
}

pub(super) const ASK_AGAIN: &str = "Ask me again";

pub(super) const USE: &str = "Use this name";
pub(super) const KEEP: &str = "Keep the current name";
pub(super) const LATER: &str = "Decide later";
const NOT_STATED: &str = "not stated";

/// Whether the row is one to show this way: two or more names that can be
/// used as they are.
pub(super) fn applies(row: &RuleRow) -> bool {
    row.candidates
        .iter()
        .filter(|c| c.status == CandidateStatus::Applicable)
        .count()
        >= 2
        && row
            .candidates
            .iter()
            .all(|c| c.status == CandidateStatus::Applicable)
}

/// The region and the revision a catalogue name states, in the words the
/// shared preference rule gives both pages.
pub(super) fn region_and_revision(candidate: &CandidateName) -> (String, String) {
    let shared = archivefs_core::dat::name_preference::NameCandidate {
        source_id: String::new(),
        catalogue: candidate.label.clone(),
        entry_name: candidate.stem.clone(),
        size: None,
        sha1: None,
        md5: None,
        crc: None,
        member: None,
    };
    let (region, revision) = shared.region_and_revision();
    (
        region.unwrap_or_else(|| NOT_STATED.to_owned()),
        revision.unwrap_or_else(|| NOT_STATED.to_owned()),
    )
}

fn fact(ui: &mut egui::Ui, what: &str, value: &str) {
    ui.label(
        egui::RichText::new(format!("{what}: {value}"))
            .size(page_kit::SMALL)
            .color(blue::SECONDARY_TEXT),
    );
}

/// Draws the names side by side and the two other answers under them.
pub(super) fn show(ui: &mut egui::Ui, names: &[Shown]) -> Option<Answer> {
    let mut answer = None;
    ui.horizontal_wrapped(|ui| {
        for (at, shown) in names.iter().enumerate() {
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_max_width(360.0);
                ui.vertical(|ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&shown.name)
                                .size(page_kit::BODY)
                                .color(blue::PRIMARY_TEXT),
                        )
                        .wrap(),
                    );
                    fact(ui, "Region", &shown.region);
                    fact(ui, "Revision", &shown.revision);
                    fact(ui, "Source", &shown.source);
                    if let Some(member) = &shown.member {
                        fact(ui, "File in the archive", member);
                    }
                    if ui.button(USE).clicked() {
                        answer = Some(Answer::Use(at));
                    }
                });
            });
        }
    });
    ui.horizontal_wrapped(|ui| {
        if ui.button(KEEP).clicked() {
            answer = Some(Answer::KeepCurrent);
        }
        if ui.button(LATER).clicked() {
            answer = Some(Answer::Later);
        }
    });
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Size, last writing, last change of the entry, device and inode.
    const FILE_A: &str = "10:1:2:3:4";

    fn named(stem: &str) -> CandidateName {
        CandidateName {
            stem: stem.into(),
            label: "catalogue Test".into(),
            status: CandidateStatus::Applicable,
            audited: None,
            disc_tracks: Vec::new(),
        }
    }

    #[test]
    fn the_choice_shows_region_and_revision_and_says_when_a_name_states_none() {
        let read = |stem: &str| {
            let (region, revision) = region_and_revision(&named(stem));
            format!("{region} / {revision}")
        };
        assert_eq!(read("Made Up Game"), "not stated / not stated");
        assert!(read("Made Up Game (Europe) (Rev 1)").starts_with("Europe / "));
        assert!(!read("Made Up Game (Europe) (Rev 1)").ends_with(NOT_STATED));
    }

    #[test]
    fn only_a_game_with_two_usable_names_is_shown_side_by_side() {
        let mut row = super::super::tests::synthetic_row(1, Vec::new());
        assert!(!applies(&row));
        row.candidates = vec![named("Made Up Game (World)")];
        assert!(!applies(&row));
        row.candidates.push(named("Made Up Game (Europe)"));
        assert!(applies(&row));
        row.candidates[1].status = CandidateStatus::RecheckRequired;
        assert!(!applies(&row));
    }

    fn saved_game(decision: Option<OwnerChoice>) -> SavedNameCandidates {
        use archivefs_core::dat::name_preference::NameCandidate;
        let candidate = |source: &str, name: &str| NameCandidate {
            source_id: source.into(),
            catalogue: format!("Test list {source}"),
            entry_name: name.into(),
            size: None,
            sha1: None,
            md5: None,
            crc: None,
            member: None,
        };
        let candidates = vec![
            candidate("1", "Made Up Game (World)"),
            candidate("2", "Made Up Game (Europe)"),
        ];
        SavedNameCandidates {
            archive_id: 1,
            path: "/library/game 1.nes".into(),
            file: FILE_A.into(),
            decision: decision.map(|choice| OwnerDecision::new(choice, FILE_A, &candidates)),
            candidates,
            noted_at: "2027-01-01".into(),
            decided_at: None,
        }
    }

    /// A game the person chose to keep as it is named is not a decision any
    /// more; one they deferred still is; a changed file asks again.
    #[test]
    fn a_remembered_answer_is_not_asked_again_while_the_game_is_unchanged() {
        use super::super::{NotReady, RuleState, not_ready};
        let mut row = super::super::tests::synthetic_row(1, Vec::new());
        row.preview = Err(
            archivefs_core::dat::rom_organisation::name_sources::checked_needs_choice("2027-01-01"),
        );
        let mut state = RuleState::default();
        state
            .saved_names
            .insert(row.source.clone(), saved_game(None));
        assert_eq!(not_ready(&state, &row), Some(NotReady::NeedsDecision));
        assert_eq!(standing(&state.saved_names, &row.source), None);
        let shown = shown_saved(&state.saved_names[&row.source]);
        assert_eq!(shown.len(), 2);
        assert_eq!(shown[1].source, "Test list 2");
        assert_eq!(shown[1].region, "Europe");

        state.saved_names.insert(
            row.source.clone(),
            saved_game(Some(OwnerChoice::KeepCurrent)),
        );
        assert_eq!(not_ready(&state, &row), Some(NotReady::TitleOnly));
        assert!(!super::super::needs_decision(&state, &row));
        assert!(super::super::view::kept_by_choice(&state, &row));

        state
            .saved_names
            .insert(row.source.clone(), saved_game(Some(OwnerChoice::Deferred)));
        assert_eq!(not_ready(&state, &row), Some(NotReady::NeedsDecision));
        assert_eq!(
            standing(&state.saved_names, &row.source),
            Some(&OwnerChoice::Deferred)
        );
        assert!(!super::super::view::kept_by_choice(&state, &row));

        // A rename alone (only the entry changed) keeps the answer.
        let mut renamed = saved_game(Some(OwnerChoice::KeepCurrent));
        renamed.file = "10:1:9:3:4".into();
        state.saved_names.insert(row.source.clone(), renamed);
        assert_eq!(not_ready(&state, &row), Some(NotReady::TitleOnly));

        // The file changed since: the answer no longer stands.
        let mut changed = saved_game(Some(OwnerChoice::KeepCurrent));
        changed.file = "11:1:2:3:4".into();
        state.saved_names.insert(row.source.clone(), changed);
        assert_eq!(standing(&state.saved_names, &row.source), None);
        assert_eq!(not_ready(&state, &row), Some(NotReady::NeedsDecision));
    }
}
