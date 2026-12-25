//! "Set up" opens Emulator Setup at the emulator the button was about.
//!
//! A button names the emulator with [`request`]; the next time Emulator Setup
//! draws that emulator's card, the card is scrolled into view and outlined for
//! a moment. Without a request, or for an emulator the page doesn't list, the
//! page opens as it always did.
use eframe::egui;

/// Draws that bring the card into view: the heights of the cards above it
/// settle during the first ones.
const SCROLL_DRAWS: u8 = 3;
/// How long the outline stays.
const OUTLINE_SECONDS: f64 = 2.5;
/// A request the page never answered is forgotten, so a later visit to the
/// page doesn't jump.
const WAIT_SECONDS: f64 = 20.0;

#[derive(Clone, Debug)]
struct Target {
    emulator: String,
    since: f64,
    draws: u8,
}

fn key() -> egui::Id {
    egui::Id::new("emulator_setup_target")
}

/// "fs-uae", "FS-UAE" and "FSUAE" are one emulator here.
fn same(a: &str, b: &str) -> bool {
    let plain = |name: &str| -> String {
        name.chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|letter| letter.to_ascii_lowercase())
            .collect()
    };
    plain(a) == plain(b)
}

/// Emulator Setup opens at this emulator's card.
pub(super) fn request(context: &egui::Context, emulator: &str) {
    let target = Target {
        emulator: emulator.to_owned(),
        since: context.input(|input| input.time),
        draws: 0,
    };
    context.data_mut(|data| data.insert_temp(key(), target));
}

/// The way to Emulator Setup, opening at this emulator's card.
pub(super) fn route(context: &egui::Context, emulator: &str) -> super::routes::Route {
    request(context, emulator);
    super::routes::Route::Section(super::routes::Section::Emulators)
}

/// The emulator a game's "Set up emulator" is about: the chosen one a held
/// game waits for ("Fix <emulator>"), else its only option, or the first
/// emulator for its system when nothing is installed. With several options it
/// can't be told, so the page opens as before.
pub(super) fn for_game(
    input: &crate::launch_readiness_page::LaunchReadinessInput,
) -> Option<&'static str> {
    use archivefs_core::launch::{LaunchBlockerKind, LaunchTarget};
    let crate::launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = input else {
        return None;
    };
    if let Some(held) = super::launch_readiness_summary::held_adapter(plan) {
        return Some(held);
    }
    let mut options = plan.candidates.iter().filter(|candidate| {
        !candidate
            .blockers
            .iter()
            .any(|blocker| blocker.kind == LaunchBlockerKind::NoInstallationCandidate)
    });
    match (options.next(), options.next()) {
        (Some(only), None) => Some(match &only.target {
            LaunchTarget::Standalone { adapter_id, .. } => adapter_id,
            LaunchTarget::RetroArchCore { .. } => "RetroArch",
        }),
        (None, _) => Some(
            archivefs_core::launch::launch_compatibility_for_platform(
                plan.platform_id.as_deref()?,
            )?
            .standalone_adapters
            .first()
            .copied()
            .unwrap_or("RetroArch"),
        ),
        _ => None,
    }
}

/// The emulator whose cheats a system's panel shows, when it is a single one.
pub(super) fn for_cheats(platform: Option<&str>) -> Option<&'static str> {
    match platform? {
        "PS2" => Some("PCSX2"),
        "GameCube" | "Wii" => Some("Dolphin"),
        _ => None,
    }
}

/// The requested emulator when it has no installation here: its card in this
/// list says only that, while the list below has the card where its program is
/// chosen. The request is then done. `installed` answers for one emulator of
/// this list, `None` for one it doesn't have.
pub(super) fn take_not_installed(
    ui: &egui::Ui,
    installed: impl Fn(&dyn Fn(&str) -> bool) -> Option<bool>,
) -> Option<&'static str> {
    let target = ui.data(|data| data.get_temp::<Target>(key()))?;
    let is_wanted = |id: &str| same(&target.emulator, id);
    if target.draws > 0
        || ui.input(|input| input.time) - target.since > WAIT_SECONDS
        || installed(&is_wanted) != Some(false)
    {
        return None;
    }
    let adapter = archivefs_core::launch::LAUNCH_COMPATIBILITY
        .iter()
        .flat_map(|system| system.standalone_adapters.iter().copied())
        .find(|adapter| is_wanted(adapter))?;
    ui.data_mut(|data| data.remove::<Target>(key()));
    Some(adapter)
}

/// Whether any button asked for an emulator and the page has not answered yet.
pub(super) fn any_requested(ui: &egui::Ui) -> bool {
    ui.data(|data| data.get_temp::<Target>(key())).is_some()
}

/// Whether a button asked for this emulator and the page has not answered yet:
/// its card opens on its own the first time the page is drawn.
pub(super) fn is_requested(ui: &egui::Ui, emulator: &str) -> bool {
    ui.data(|data| data.get_temp::<Target>(key()))
        .is_some_and(|target| same(&target.emulator, emulator))
}

/// Called after each emulator's card is drawn, with the card's place.
pub(super) fn reveal(ui: &egui::Ui, emulator: &str, card: egui::Rect) {
    let Some(mut target) = ui.data(|data| data.get_temp::<Target>(key())) else {
        return;
    };
    let now = ui.input(|input| input.time);
    let limit = if target.draws == 0 {
        WAIT_SECONDS
    } else {
        OUTLINE_SECONDS
    };
    if now - target.since > limit {
        ui.data_mut(|data| data.remove::<Target>(key()));
        return;
    }
    if !same(&target.emulator, emulator) {
        return;
    }
    if target.draws == 0 {
        target.since = now;
    }
    if target.draws < SCROLL_DRAWS {
        target.draws += 1;
        ui.scroll_to_rect(card, Some(egui::Align::TOP));
        ui.ctx().request_repaint();
    }
    ui.painter().rect_stroke(
        card,
        6.0,
        egui::Stroke::new(2.0_f32, ui.visuals().selection.stroke.color),
        egui::StrokeKind::Inside,
    );
    ui.ctx()
        .request_repaint_after(std::time::Duration::from_millis(250));
    ui.data_mut(|data| data.insert_temp(key(), target));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_whatever_their_case_and_punctuation() {
        assert!(same("fs-uae", "FS-UAE"));
        assert!(same("pcsx2", "PCSX2"));
        assert!(!same("mesen", "RMG"));
    }
}
