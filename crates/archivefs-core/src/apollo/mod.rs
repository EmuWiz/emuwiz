//! APOLLO: the intelligent emulator assistant.
//!
//! A person picks a friendly picture style ("Classic CRT", "Smooth HD", ...)
//! and APOLLO turns it into settings the *installed* emulator really
//! supports. Nothing here edits an emulator's own configuration: the chosen
//! style is remembered by EmuWiz (per game, or as the default for a system)
//! and handed to the emulator as launch options, so the person's own
//! emulator settings stay exactly as they were and "Use my emulator's own
//! settings" always gets them back.
//!
//! * [`presets`] - the friendly styles and their descriptions.
//! * [`store`] - the remembered choices, with Undo.
//! * [`fsuae`] - FS-UAE: which shaders this installation ships, and how each
//!   style maps onto FS-UAE options.
//! * [`mame`] - MAME: which bundled screen chains this installation has, and
//!   the launch-only options for each style.
//! * [`dolphin`] - Dolphin (GameCube, Wii): per-start `-C` options, nothing
//!   written, the player's own per-game settings win.
//! * [`retroarch`] - RetroArch: which shader presets this installation has,
//!   and the launch-only arguments for each style.
//!
//! A style the installed emulator cannot show is never offered, and a
//! remembered style that stops being supported (for example after an
//! emulator update) is skipped with a warning; it never blocks Play.

pub mod dolphin;
pub mod duckstation;
pub mod fsuae;
pub mod mame;
pub mod pcsx2;
pub mod presets;
pub(crate) mod private_section;
pub mod retroarch;
pub mod store;

pub use presets::VisualPreset;
pub use store::{
    DisplayChoice, DisplayChoiceScope, DisplayChoiceSource, DisplayPresetsFile,
    clear_display_choice_at, default_display_presets_path, effective_display_choice,
    load_display_presets_at, set_display_choice_at, undo_display_change_at,
};

/// The emulator id used for FS-UAE choices, matching the launch adapter id.
pub const FSUAE_EMULATOR_ID: &str = "fsuae";
/// The emulator id used for RetroArch choices (any core).
pub const RETROARCH_EMULATOR_ID: &str = "retroarch";

#[cfg(test)]
mod tests;
