//! A tester's working notes on an entry (launch lines, display numbers, file
//! hashes, key lists) are not instructions for a person. They are kept, but
//! behind a closed "Technical details" header; the card shows one plain
//! sentence and what to do next.
use eframe::egui;

use crate::ui::page_kit as kit;
use crate::ui::theme::blue;

/// Words that only appear in a tester's log of a run, never in a recipe
/// written for a player.
const LOG_MARKERS: [&str; 12] = [
    "xdotool",
    "xvfb",
    "virtual display",
    "scratchpad",
    "scratch home",
    "--nofilesystem",
    "--unshare",
    "libgl_",
    "flatpak org.",
    "sha-256",
    " || ",
    "headless",
];

/// A text is a working log when it is long and carries log words, or when it
/// is plainly a machine's command line. Short ordinary notes stay as they are.
pub(super) fn is_working_log(text: &str) -> bool {
    let lower = text.to_lowercase();
    let hits = LOG_MARKERS.iter().filter(|m| lower.contains(*m)).count();
    hits >= 2 || (hits >= 1 && text.chars().count() > 400)
}

/// True when the entry's own text or any of its step lines is a working log.
pub(super) fn has_working_log(text: &str, steps: &[String]) -> bool {
    is_working_log(text) || is_working_log(&steps.join("\n"))
}

/// One plain sentence for the card. The data's own emulator-limit sentence is
/// used when it has one; otherwise a fixed sentence says what the notes are.
pub(super) fn plain_summary(limit: Option<&str>) -> String {
    match limit.map(|l| l.trim().trim_end_matches('.').trim()) {
        Some(limit) if !limit.is_empty() => {
            format!("This one cannot be tried yet: {limit}.")
        }
        _ => "The tester's notes on this one are technical, so they are kept below.".to_string(),
    }
}

/// What the person can do about it.
pub(super) fn next_step(offers_code: bool, explore_offered: bool) -> &'static str {
    if offers_code {
        "Next step: use the code below."
    } else if explore_offered {
        "Next step: press Explore."
    } else {
        "Nothing to do here yet: EmuWiz cannot start this one, and there is no code to copy. \
         Open Technical details if you want to look into it yourself."
    }
}

/// Draw the summary, the next step, and the closed header with everything raw.
pub(super) fn show(
    ui: &mut egui::Ui,
    id: &str,
    limit: Option<&str>,
    offers_code: bool,
    explore_offered: bool,
    text: &str,
    steps: &[String],
) {
    ui.label(
        egui::RichText::new(plain_summary(limit))
            .size(kit::BODY)
            .color(blue::PRIMARY_TEXT),
    );
    ui.label(
        egui::RichText::new(next_step(offers_code, explore_offered))
            .size(kit::SMALL)
            .color(blue::SECONDARY_TEXT),
    );
    let mut all = String::new();
    if !text.is_empty() {
        all.push_str(text);
    }
    for step in steps.iter().filter(|s| !text.contains(s.as_str())) {
        if !all.is_empty() {
            all.push('\n');
        }
        all.push_str(step);
    }
    egui::CollapsingHeader::new(egui::RichText::new("Technical details").size(kit::SMALL))
        .id_salt((id, "working-notes"))
        .show(ui, |ui| {
            ui.label(
                egui::RichText::new(&all)
                    .monospace()
                    .size(kit::SMALL)
                    .color(blue::SECONDARY_TEXT),
            );
            crate::gui_v2::copy_button::copy_button(ui, "Copy technical details", &all);
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    // Built from the shapes seen in a real note, with invented values.
    const LOG: &str = "Launched in RetroArch with SaveType tried as 'None'; pak1=memory. The \
        notice screen appears, then the screen goes black. || LAUNCH: RetroArch 1.0 (flatpak \
        org.example.App) with a core copy (SHA-256 00aa), virtual display :96 (Xvfb 640x480), \
        scratchpad HOME. Keys (xdotool): z=A. Real profile untouched.";

    #[test]
    fn a_testers_log_is_recognised() {
        assert!(is_working_log(LOG));
    }

    #[test]
    fn an_ordinary_note_stays_as_it_is() {
        assert!(!is_working_log(
            "A TEST MENU left in the cartridge lists the game's maps. Hold Start on the title \
             screen and press A, then B."
        ));
        assert!(!is_working_log("The headless run was fine."));
    }

    #[test]
    fn the_steps_count_as_well_as_the_text() {
        let steps: Vec<String> = LOG.split("; ").map(String::from).collect();
        assert!(has_working_log("short", &steps));
        assert!(!has_working_log("short", &["Hold L+R".to_string()]));
    }

    #[test]
    fn the_summary_is_one_plain_sentence_without_a_double_stop() {
        let s = plain_summary(Some(
            "Emulator compatibility issue in RetroArch (black screen).",
        ));
        assert_eq!(
            s,
            "This one cannot be tried yet: Emulator compatibility issue in RetroArch (black \
             screen)."
        );
        assert!(!s.contains(".."));
        assert!(plain_summary(None).contains("kept below"));
    }

    #[test]
    fn the_next_step_never_leaves_a_dead_end() {
        assert!(next_step(true, false).contains("code below"));
        assert!(next_step(false, true).contains("Explore"));
        assert!(next_step(false, false).contains("Technical details"));
    }
}
