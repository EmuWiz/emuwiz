//! A suggestion for a save that is not tied to a game: what the save's own
//! contents say about the game that wrote it (the Save Editor's per-game
//! format recognisers, through `archivefs_core::save_library::save_evidence`).
//!
//! This is a SUGGESTION, never an identity: it names a game, not which copy
//! the library holds, and nothing is assigned, moved or changed by it. The
//! worker reads each unmatched save once (read-only, no links followed, bounded
//! size); the page only draws what the worker found.

use archivefs_core::persistent_state_inventory::{PersistentStateRecord, PersistentStateType};
use archivefs_core::save_library::save_evidence::{
    Integrity, SaveContentEvidence, file_content_evidence,
};
use eframe::egui;
use std::{collections::BTreeMap, path::PathBuf};

/// Reading is bounded so a huge inventory cannot stall the worker.
const MAX_READS: usize = 400;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Confidence {
    /// The save names its release and every checksum matches.
    Strong,
    /// The save's layout is this game's, with nothing more to confirm it.
    Likely,
    /// A weaker or conflicting sign: damaged, checksums differ, or several games.
    Possible,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ContentHint {
    pub confidence: Confidence,
    /// "Looks like a Pokémon Red save (Game Boy)".
    pub headline: String,
    /// The evidence, in plain words.
    pub evidence: String,
}

pub(super) type ContentHints = BTreeMap<PathBuf, ContentHint>;

/// Worker: a hint for each save with no recorded game that has readable,
/// recognisable contents.
pub(super) fn content_hints(records: &[PersistentStateRecord]) -> ContentHints {
    records
        .iter()
        .filter(|record| wants_hint(record))
        .take(MAX_READS)
        .filter_map(|record| {
            let asked = record.path.clone();
            let evidence = archivefs_core::bounded_paths::look(&record.path, move || {
                file_content_evidence(&asked)
            })
            .answered()?;
            hint_for(&evidence).map(|hint| (record.path.clone(), hint))
        })
        .collect()
}

/// A card entry's path is the whole card, which holds other games' saves, so
/// its contents say nothing about that one entry.
fn wants_hint(record: &PersistentStateRecord) -> bool {
    record.state_type == PersistentStateType::NativeSave
        && record.container_path.is_none()
        && record.game_identity.is_empty()
}

pub(super) fn hint_for(evidence: &SaveContentEvidence) -> Option<ContentHint> {
    match evidence {
        SaveContentEvidence::Blank | SaveContentEvidence::Unknown => None,
        SaveContentEvidence::Recognised {
            game,
            platform,
            names_release,
            integrity,
        } => {
            let (confidence, evidence) = match (names_release, integrity) {
                (true, Integrity::ChecksumsMatch) => (
                    Confidence::Strong,
                    "The save names the release that wrote it, and its own checksums match.",
                ),
                (_, Integrity::ChecksumsDiffer) => (
                    Confidence::Possible,
                    "The layout is this game's, but its checksums do not match: it may be damaged or edited.",
                ),
                (true, _) => (
                    Confidence::Strong,
                    "The save names the release that wrote it.",
                ),
                (false, Integrity::ChecksumsMatch) => (
                    Confidence::Likely,
                    "The layout is this game's and its own checksums match. A layout names a game, not which copy.",
                ),
                (false, Integrity::NoChecksum) => (
                    Confidence::Likely,
                    "The layout is this game's. A layout names a game, not which copy.",
                ),
            };
            Some(ContentHint {
                confidence,
                headline: format!("Looks like a {game} save ({platform})"),
                evidence: evidence.to_string(),
            })
        }
        SaveContentEvidence::Damaged { game } => Some(ContentHint {
            confidence: Confidence::Possible,
            headline: format!("May be a damaged {game} save"),
            evidence: "The structure is this game's but the save is damaged.".to_string(),
        }),
        SaveContentEvidence::Ambiguous(games) => Some(ContentHint {
            confidence: Confidence::Possible,
            headline: format!("Could be a save from: {}", games.join(", ")),
            evidence: "More than one game's save layout accepts these bytes.".to_string(),
        }),
    }
}

impl Confidence {
    pub(super) fn label(self) -> &'static str {
        match self {
            Confidence::Strong => "Strong suggestion",
            Confidence::Likely => "Likely",
            Confidence::Possible => "Possible",
        }
    }
}

/// The suggestion line under a save that has no game yet. Nothing is
/// assigned by it; the player decides.
pub(super) fn show(ui: &mut egui::Ui, hint: &ContentHint) {
    use crate::ui::page_kit::{self, Chip};
    ui.horizontal_wrapped(|ui| {
        page_kit::status_chip(
            ui,
            hint.confidence.label(),
            match hint.confidence {
                Confidence::Strong => Chip::Good,
                Confidence::Likely => Chip::Neutral,
                Confidence::Possible => Chip::Attention,
            },
        );
        ui.label(egui::RichText::new(&hint.headline).strong());
    })
    .response
    .on_hover_text(format!(
        "{} A suggestion only: EmuWiz has not matched this save to a game and changes nothing.",
        hint.evidence
    ));
    ui.label(
        egui::RichText::new(format!(
            "{} Suggestion only: nothing is assigned until you confirm.",
            hint.evidence
        ))
        .size(page_kit::SMALL)
        .color(crate::ui::theme::blue::SECONDARY_TEXT),
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn recognised(names_release: bool, integrity: Integrity) -> SaveContentEvidence {
        SaveContentEvidence::Recognised {
            game: "Test Game",
            platform: "Test Platform",
            names_release,
            integrity,
        }
    }

    #[test]
    fn a_card_entry_never_takes_the_whole_cards_suggestion() {
        use archivefs_core::persistent_state_inventory::{
            PortabilityClass, StateEmulator, StatePathOrigin,
        };
        let mut record = PersistentStateRecord {
            sram_origin: None,
            emulator: StateEmulator::DuckStation,
            selected_installation: None,
            state_type: PersistentStateType::NativeSave,
            game_identity: Vec::new(),
            path: "/fixture/card.mcd".into(),
            container_path: None,
            slot_profile_account: None,
            emulator_version: None,
            firmware_context: None,
            portability_class: PortabilityClass::SafeToCopy,
            source_path_origin: StatePathOrigin::Configured,
            provenance: "fixture".into(),
            sha256: None,
            size_bytes: 0,
            warnings: Vec::new(),
        };
        assert!(wants_hint(&record));
        record.container_path = Some(record.path.clone());
        assert!(!wants_hint(&record));
    }

    #[test]
    fn a_blank_or_unknown_save_gets_no_suggestion() {
        assert_eq!(hint_for(&SaveContentEvidence::Blank), None);
        assert_eq!(hint_for(&SaveContentEvidence::Unknown), None);
    }

    #[test]
    fn only_a_save_that_names_its_release_with_matching_checksums_is_strong() {
        let strong = hint_for(&recognised(true, Integrity::ChecksumsMatch)).unwrap();
        assert_eq!(strong.confidence, Confidence::Strong);
        for weaker in [
            recognised(false, Integrity::ChecksumsMatch),
            recognised(false, Integrity::NoChecksum),
        ] {
            assert_eq!(hint_for(&weaker).unwrap().confidence, Confidence::Likely);
        }
        let differing = hint_for(&recognised(true, Integrity::ChecksumsDiffer)).unwrap();
        assert_eq!(differing.confidence, Confidence::Possible);
    }

    #[test]
    fn damaged_and_ambiguous_saves_are_only_possible_and_name_every_candidate() {
        let damaged = hint_for(&SaveContentEvidence::Damaged { game: "A" }).unwrap();
        assert_eq!(damaged.confidence, Confidence::Possible);
        let many = hint_for(&SaveContentEvidence::Ambiguous(vec!["A", "B"])).unwrap();
        assert_eq!(many.confidence, Confidence::Possible);
        assert!(many.headline.contains('A') && many.headline.contains('B'));
    }

    #[test]
    fn no_wording_calls_a_suggestion_verified() {
        for e in [
            recognised(true, Integrity::ChecksumsMatch),
            SaveContentEvidence::Damaged { game: "A" },
        ] {
            let hint = hint_for(&e).unwrap();
            let all = format!("{} {}", hint.headline, hint.evidence).to_lowercase();
            assert!(!all.contains("verified") && !all.contains("confirmed"));
        }
    }
}
