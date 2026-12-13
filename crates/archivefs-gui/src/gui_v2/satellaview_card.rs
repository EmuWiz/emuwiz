//! How to start a Satellaview broadcast, in Game Details: the player's own
//! Satellaview BIOS opens first and is entirely in Japanese. Whether that BIOS
//! is there is the readiness check's answer
//! ([`archivefs_core::satellaview`]).
use super::game_detail_blue::side_card;
use super::library::Game;
use eframe::egui;

const STEPS: [&str; 4] = [
    "Play opens the Satellaview's own menu first (it is in Japanese). It needs your own copy of the Satellaview BIOS, BS-X.bin, in RetroArch's system folder.",
    "The first time it asks for your name: press A to add a letter, then Start and A to finish. It is remembered.",
    "In the town, walk up to the pink house you start beside and press A.",
    "Choose the first line, then this broadcast's name, with A.",
];

pub(super) fn show(ui: &mut egui::Ui, game: &Game) {
    let broadcast = game.platform == archivefs_core::satellaview::PLATFORM
        && game
            .archive
            .absolute_path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("bs"));
    if !broadcast {
        return;
    }
    side_card(ui, "Satellaview broadcast", |ui| {
        for (number, step) in STEPS.iter().enumerate() {
            ui.label(format!("{}. {step}", number + 1));
        }
        ui.small("Broadcasts with live narration were made for a satellite signal that no longer exists, so some of their sound or timing can be missing.");
    });
}
