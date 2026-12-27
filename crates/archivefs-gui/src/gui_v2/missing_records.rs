//! What the "N missing" of a system is made of. The count in the system list
//! was only a number; this says which records it is, where each was last
//! seen, and which old records were matched to a file at a new place. It is a
//! read-only view of what the Library already holds: nothing is deleted,
//! forgotten, merged or moved from here.
use std::collections::BTreeSet;

use eframe::egui;

use super::library::Library;
use crate::ui::page_kit;
use crate::ui::theme::blue;

/// Most lines drawn per section; the rest are counted.
const MOST_LINES: usize = 200;

/// A record whose file is not where it was last seen, and was not matched.
pub(super) struct MissingLine {
    pub title: String,
    pub last_path: String,
    pub why: &'static str,
}

/// An old record that was matched to a file at its new place.
pub(super) struct MatchedLine {
    pub title: String,
    pub old_path: String,
    pub new_path: String,
    pub why: &'static str,
}

/// The records of these systems that are known to be missing.
pub(super) fn missing_lines(library: &Library, systems: &BTreeSet<String>) -> Vec<MissingLine> {
    let mut lines: Vec<MissingLine> = library
        .games
        .iter()
        .filter(|game| systems.contains(&game.platform) && game.known_missing())
        .map(|game| MissingLine {
            title: game.title.clone(),
            last_path: game.archive.absolute_path.display().to_string(),
            why: game
                .not_here()
                .unwrap_or("Not at the place it was last seen"),
        })
        .collect();
    lines.sort_by(|a, b| a.title.cmp(&b.title).then(a.last_path.cmp(&b.last_path)));
    lines
}

/// The old records of these systems that a current record replaces, with the
/// reason in words.
pub(super) fn matched_lines(library: &Library, systems: &BTreeSet<String>) -> Vec<MatchedLine> {
    let mut lines: Vec<MatchedLine> = library
        .historical
        .iter()
        .filter(|old| systems.contains(&old.platform))
        .filter_map(|old| {
            let link = library.historical_links.get(&old.archive.id)?;
            let now = library.game(link.current_id)?;
            Some(MatchedLine {
                title: old.title.clone(),
                old_path: old.archive.absolute_path.display().to_string(),
                new_path: now.archive.absolute_path.display().to_string(),
                why: link.evidence.describe(),
            })
        })
        .collect();
    lines.sort_by(|a, b| a.title.cmp(&b.title).then(a.old_path.cmp(&b.old_path)));
    lines
}

fn count_words(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// The collapsed card under the system chooser. Nothing is drawn when the
/// chosen systems have no missing record and no matched one.
pub(super) fn show(ui: &mut egui::Ui, library: &Library, systems: &BTreeSet<String>) {
    let missing = missing_lines(library, systems);
    let matched = matched_lines(library, systems);
    if missing.is_empty() && matched.is_empty() {
        return;
    }
    let title = match (missing.len(), matched.len()) {
        (0, matched) => format!(
            "{}: where they went",
            count_words(matched, "old record", "old records")
        ),
        (missing, 0) => format!(
            "{}: what are they?",
            count_words(missing, "missing record", "missing records")
        ),
        (missing, matched) => format!(
            "{} and {}: what are they?",
            count_words(missing, "missing record", "missing records"),
            count_words(matched, "matched old record", "matched old records")
        ),
    };
    egui::CollapsingHeader::new(egui::RichText::new(title).size(page_kit::BODY))
        .id_salt("rename-missing-records")
        .default_open(false)
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(
                    "These are records in your library. No game file is deleted, \
                     renamed or moved from here, and nothing is forgotten.",
                )
                .size(page_kit::SMALL),
            );
            egui::ScrollArea::vertical()
                .id_salt("rename-missing-records-scroll")
                .max_height(280.0)
                .min_scrolled_height(200.0)
                .show(ui, |ui| {
                    if !missing.is_empty() {
                        section(ui, "Still missing", &missing, |ui, line| {
                            ui.label(egui::RichText::new(&line.title).strong());
                            ui.label(
                                egui::RichText::new(format!(
                                    "{}. Last seen at {}",
                                    line.why, line.last_path
                                ))
                                .size(page_kit::SMALL)
                                .color(blue::SECONDARY_TEXT),
                            );
                        });
                        ui.label(
                            egui::RichText::new(
                                "If a file was moved or renamed outside EmuWiz, scan its folder \
                                 again; EmuWiz matches it when it can prove it is the same file.",
                            )
                            .size(page_kit::SMALL),
                        );
                    }
                    if !matched.is_empty() {
                        section(ui, "Matched to their new place", &matched, |ui, line| {
                            ui.label(egui::RichText::new(&line.title).strong());
                            ui.label(
                                egui::RichText::new(format!(
                                    "Was {}. Now {}. Because {}.",
                                    line.old_path, line.new_path, line.why
                                ))
                                .size(page_kit::SMALL)
                                .color(blue::SECONDARY_TEXT),
                            );
                        });
                    }
                });
        });
    ui.add_space(page_kit::GAP);
}

fn section<T>(ui: &mut egui::Ui, heading: &str, lines: &[T], draw: impl Fn(&mut egui::Ui, &T)) {
    ui.add_space(4.0);
    ui.label(
        egui::RichText::new(format!("{heading} ({})", lines.len()))
            .size(page_kit::H3)
            .strong(),
    );
    for line in lines.iter().take(MOST_LINES) {
        draw(ui, line);
        ui.add_space(2.0);
    }
    if lines.len() > MOST_LINES {
        ui.label(
            egui::RichText::new(format!("and {} more", lines.len() - MOST_LINES))
                .size(page_kit::SMALL),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::PersistedArchive;

    fn archive(id: i64, path: &str, missing: bool) -> PersistedArchive {
        PersistedArchive {
            id,
            source_folder_id: 1,
            relative_path: path.into(),
            absolute_path: format!("/fixture/{path}").into(),
            archive_kind: "zip".into(),
            display_name: path.trim_end_matches(".zip").into(),
            normalized_name: path.trim_end_matches(".zip").to_lowercase(),
            size_bytes: Some(10),
            modified_time_unix_seconds: Some(1),
            platform: Some("SNES".into()),
            platform_source: Some("fixture".into()),
            last_known_health: "pending".into(),
            last_seen_at: "fixture".into(),
            last_verified_missing_at: missing.then(|| "2026-09-06T07:44:16Z".to_owned()),
            identity_report: None,
        }
    }

    #[test]
    fn the_list_names_only_the_missing_records_of_the_chosen_systems() {
        let mut library = Library::default();
        library.games = vec![
            super::super::library::Game::from_archive(archive(1, "gone.zip", true)),
            super::super::library::Game::from_archive(archive(2, "here.zip", false)),
        ];
        let systems: BTreeSet<String> = [library.games[0].platform.clone()].into();
        let lines = missing_lines(&library, &systems);
        assert_eq!(lines.len(), 1, "only the record whose file is gone");
        assert_eq!(lines[0].title, library.games[0].title);
        assert!(lines[0].last_path.ends_with("gone.zip"));
        assert_eq!(lines[0].why, "Missing file");
        // Another system's page does not list it.
        let other: BTreeSet<String> = ["Sega Saturn".to_owned()].into();
        assert!(missing_lines(&library, &other).is_empty());
        assert!(matched_lines(&library, &systems).is_empty());
    }
}
