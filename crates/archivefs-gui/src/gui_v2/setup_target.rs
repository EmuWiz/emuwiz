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
    let alone = Alone {
        emulator: target.emulator.clone(),
        since: target.since,
        drawn: None,
        found: false,
    };
    context.data_mut(|data| {
        data.insert_temp(key(), target);
        data.insert_temp(alone_key(), alone);
    });
}

/// The emulator whose own page Emulator Setup shows: everything about it in
/// one place and nothing about the others. It lasts while that page stays
/// open; coming back without a button's request shows every emulator again.
#[derive(Clone, Debug)]
struct Alone {
    emulator: String,
    since: f64,
    /// The pass that last drew the page for it, `None` until the first one.
    drawn: Option<u64>,
    /// Whether a copy of it was found on this computer.
    found: bool,
}

fn alone_key() -> egui::Id {
    egui::Id::new("emulator_setup_alone")
}

/// Called once at the start of each draw of Emulator Setup: the emulator it is
/// about, or `None` for all of them. `known` answers whether the page has
/// anything for an emulator; one it knows nothing about never empties it.
pub(super) fn open_page(
    context: &egui::Context,
    known: impl FnOnce(&dyn Fn(&str) -> bool) -> bool,
) -> Option<String> {
    let mut alone = context.data(|data| data.get_temp::<Alone>(alone_key()))?;
    let pass = context.cumulative_pass_nr();
    let stays = match alone.drawn {
        Some(drawn) => pass <= drawn + 1,
        None => context.input(|input| input.time) - alone.since <= WAIT_SECONDS,
    };
    if !stays || !known(&|id: &str| about(&alone.emulator, id)) {
        context.data_mut(|data| data.remove::<Alone>(alone_key()));
        return None;
    }
    alone.drawn = Some(pass);
    let emulator = alone.emulator.clone();
    context.data_mut(|data| data.insert_temp(alone_key(), alone));
    Some(emulator)
}

/// Whether the page drawn in this pass is one emulator's own page.
pub(crate) fn is_alone(context: &egui::Context) -> bool {
    shown_alone(context).is_some()
}

/// Says, on one emulator's own page, whether a copy of it was found. The page
/// then opens at its top, where its name and the way back are; one without a
/// copy opens at the card that sets it up.
pub(super) fn note_found(ui: &egui::Ui, found: bool) {
    let context = ui.ctx();
    if let Some(mut alone) = context.data(|data| data.get_temp::<Alone>(alone_key())) {
        alone.found = found;
        context.data_mut(|data| data.insert_temp(alone_key(), alone));
    }
    let Some(mut target) = context.data(|data| data.get_temp::<Target>(key())) else {
        return;
    };
    if !found {
        return;
    }
    target.draws += 1;
    let top = ui.cursor().min - egui::vec2(0.0, 2000.0);
    ui.scroll_to_rect(
        egui::Rect::from_min_size(top, egui::vec2(1.0, 1.0)),
        Some(egui::Align::TOP),
    );
    context.request_repaint();
    context.data_mut(|data| {
        if target.draws < SCROLL_DRAWS {
            data.insert_temp(key(), target);
        } else {
            data.remove::<Target>(key());
        }
    });
}

/// Whether this is one emulator's own page and a copy of it was found.
pub(crate) fn alone_and_found(context: &egui::Context) -> bool {
    is_alone(context)
        && context
            .data(|data| data.get_temp::<Alone>(alone_key()))
            .is_some_and(|alone| alone.found)
}

/// Whether `id` is left out because the page is about another emulator.
pub(crate) fn hides(context: &egui::Context, id: &str) -> bool {
    shown_alone(context).is_some_and(|emulator| !about(&emulator, id))
}

fn shown_alone(context: &egui::Context) -> Option<String> {
    context
        .data(|data| data.get_temp::<Alone>(alone_key()))
        .filter(|alone| alone.drawn == Some(context.cumulative_pass_nr()))
        .map(|alone| alone.emulator)
}

/// [`same`], and the lanes that are the same program under another id.
pub(super) fn about(emulator: &str, id: &str) -> bool {
    let program = |id: &str| match id {
        "amiga_whdload" => "amiberry".to_owned(),
        "mame_software" => "mame".to_owned(),
        "dosbox-staging" | "DOSBox Staging" => "dosbox".to_owned(),
        other => other.to_owned(),
    };
    same(&program(emulator), &program(id))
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
    // Its own page has nothing above the card to scroll past.
    if alone_and_found(ui.ctx()) {
        return;
    }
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

    #[test]
    fn one_program_under_two_ids_is_one_emulator() {
        assert!(about("Amiberry", "amiga_whdload"));
        assert!(about("MAME", "mame_software"));
        assert!(about("DOSBox", "dosbox-staging"));
        assert!(!about("Amiberry", "fsuae"));
    }

    #[test]
    fn one_emulators_page_lasts_until_the_page_is_left() {
        let context = egui::Context::default();
        let draw = |page_open: bool, known: bool| {
            let mut shown = None;
            let _ = context.run(egui::RawInput::default(), |context| {
                if page_open {
                    shown = open_page(context, |is| known && is("PCSX2"));
                    assert_eq!(hides(context, "Dolphin"), shown.is_some());
                    assert!(!hides(context, "pcsx2"));
                }
            });
            shown
        };
        assert_eq!(draw(true, true), None, "nobody asked for one");
        request(&context, "pcsx2");
        assert_eq!(draw(true, true).as_deref(), Some("pcsx2"));
        assert_eq!(draw(true, true).as_deref(), Some("pcsx2"));
        assert_eq!(draw(false, true), None);
        assert_eq!(draw(true, true), None, "left and came back: all of them");
        request(&context, "pcsx2");
        assert_eq!(draw(true, false), None, "an unknown one never empties it");
    }
}
