//! A game its catalogues name differently: the proposed names side by side,
//! each with its region, revision and catalogue, and the three answers the
//! person has (owner 2027-01-01): use one, keep the current name, or decide
//! later.
//!
//! The region and revision words come from the shared preference rule in
//! the core (`dat::name_preference`), the same the DAT Catalogue Centre
//! prints; nothing is read from a file or a list for this.

use eframe::egui;

use archivefs_core::dat::rom_organisation::name_sources::{CandidateName, CandidateStatus};

use crate::ui::page_kit;
use crate::ui::theme::blue;

use super::RuleRow;

/// What the person answered for one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Answer {
    Use(Box<CandidateName>),
    KeepCurrent,
    Later,
}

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
        // Only the region and the revision are asked here.
        member: None,
        entry_name: candidate.stem.clone(),
        size: None,
        sha1: None,
        md5: None,
        crc: None,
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
pub(super) fn show(ui: &mut egui::Ui, row: &RuleRow) -> Option<Answer> {
    let mut answer = None;
    ui.horizontal_wrapped(|ui| {
        for candidate in &row.candidates {
            let (region, revision) = region_and_revision(candidate);
            egui::Frame::group(ui.style()).show(ui, |ui| {
                ui.set_max_width(360.0);
                ui.vertical(|ui| {
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(&candidate.stem)
                                .size(page_kit::BODY)
                                .color(blue::PRIMARY_TEXT),
                        )
                        .wrap(),
                    );
                    fact(ui, "Region", &region);
                    fact(ui, "Revision", &revision);
                    fact(ui, "Source", &candidate.label);
                    if ui.button(USE).clicked() {
                        answer = Some(Answer::Use(Box::new(candidate.clone())));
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
}
