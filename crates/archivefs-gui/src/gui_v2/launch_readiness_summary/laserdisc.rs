//! A laserdisc (Daphne) game needs more than its verified ROM set: a framefile
//! and the video files it names. Said on the readiness card beside the other
//! checks, in three separate statements (owner 2026-12-27): the ROM set is
//! verified or not (Game Details' identity), the required media are found or
//! not (here), and the game has been confirmed to play or not (only the
//! owner's own launch says that, so it is never said here).
//!
//! The files are read on the shared background worker; until it has answered
//! nothing is added, and nothing is ever blocked by this note.

use super::GameReadinessSummary;
use crate::emulator_setup::media_checks::{self, Checked};
use std::path::Path;

pub(crate) fn note(summary: &mut GameReadinessSummary, path: &Path, filed_system: Option<&str>) {
    if !filed_system.is_some_and(|system| system.eq_ignore_ascii_case("Daphne")) {
        return;
    }
    let line = match media_checks::laserdisc(path) {
        Checked::Known(Some(found)) => found.files_line(),
        Checked::Known(None) => {
            archivefs_core::dat::daphne_playability::nothing_found_line_for_media()
        }
        Checked::Checking | Checked::Failed(_) => return,
    };
    add(summary, line);
}

fn add(summary: &mut GameReadinessSummary, line: String) {
    if line.starts_with("May not start") && !summary.warnings.contains(&line) {
        summary.warnings.push(line.clone());
    }
    if !summary.details.contains(&line) {
        summary.details.push(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_media_is_a_warning_and_present_media_is_never_a_claim_to_play() {
        let mut summary = super::super::not_started_summary();
        add(
            &mut summary,
            "May not start: framefile missing; no video file found.".into(),
        );
        assert_eq!(summary.warnings.len(), 1);
        let mut found = super::super::not_started_summary();
        add(
            &mut found,
            "Required media found (framefile present, 1 video file(s) present). Not yet confirmed to play."
                .into(),
        );
        assert!(found.warnings.is_empty());
        assert_eq!(found.details.len(), 1);
    }

    #[test]
    fn only_a_daphne_game_is_asked() {
        let mut summary = super::super::not_started_summary();
        note(&mut summary, Path::new("/nowhere/x.zip"), Some("SNES"));
        assert!(summary.details.is_empty() && summary.warnings.is_empty());
    }
}
