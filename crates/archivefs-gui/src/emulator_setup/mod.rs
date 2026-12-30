//! Emulator Setup / Profile Discovery GUI ownership, extracted out of
//! `main.rs`.
//!
//! - `state`: the profile-discovery state enums (RetroArch, PCSX2,
//!   Dolphin, Dolphin-local, PCSX2-launch, Flycast, PCSX2-firmware,
//!   Xenia) plus their small presentation-label helpers.
//! - `controller`: the `ArchiveFsApp` methods that own profile discovery
//!   (scan/poll for every adapter), RPCS3/PCSX2 launch-readiness status
//!   loading, ScummVM detection/readiness, the RetroArch core-folder
//!   override, and the Emulator Setup page's action dispatch + the
//!   Launch Readiness input builder.
//!
//! `main.rs` still owns the `retroarch_profiles`/`pcsx2_profiles`/
//! `dolphin_profiles`/... fields on `ArchiveFsApp` (as before Part 1's
//! precedent for `cheat_workflow`) and routes into these methods; it no
//! longer owns the profile-discovery types or the bulk of the Emulator
//! Setup logic.
//!
//! Managed install/update GUI state for PCSX2/PPSSPP/DuckStation/RPCS3/
//! xemu already lived entirely in `emulator_download_page.rs`, not in
//! `main.rs`, so Part 2 does not need to move it.

pub(crate) mod amiga_adf;
pub(crate) mod amstrad_cpc;
pub(crate) mod answers;
pub(crate) mod archive_member;
pub(crate) mod azahar_homebrew;
pub(crate) mod beebjit;
pub(crate) mod cemu;
pub(crate) mod chosen_copy;
mod controller;
pub(crate) mod dosbox_folder;
pub(crate) mod firmware_answers;
pub(crate) mod flatpak_save_grants;
pub(crate) mod flycast_gdi;
pub(crate) mod hatari;
pub(crate) mod hatari_dat;
pub(crate) mod media_checks;
pub(crate) mod mesen;
pub(crate) mod native_program;
pub(crate) mod openmsx_zip;
pub(crate) mod play_copy;
pub(crate) mod pocket;
pub(crate) mod prepared_media;
pub(crate) mod profile_resolution;
// The hand-over of facts about installed programs; its first users (the chosen-copy look, xemu) follow.
#[allow(dead_code)]
pub(crate) mod program_facts;
pub(crate) mod readiness_input;
pub(crate) mod ryujinx;
#[cfg(target_os = "linux")]
pub(crate) mod shadps4;
mod state;
pub(crate) mod stella_zip;
pub(crate) mod unverified_media;
pub(crate) mod vita3k_library;
pub(crate) mod xemu_drive;
pub(crate) mod xroar_cassette;
pub(crate) mod zx_snapshot;

/// Whether the object at `path` has the shape the catalogued `kind` promises
/// for loose content: a regular file, or - only for an extracted arcade set -
/// a directory. The directory case is still classified as
/// `ExtractedArcadeSet` content, so RetroArch cores refuse it with the true
/// reason instead of the row being treated as an unavailable file.
pub(crate) fn catalogued_content_shape_ok(
    kind: archivefs_core::ArchiveKind,
    path: &std::path::Path,
) -> bool {
    matches!(
        media_checks::facts(path),
        media_checks::Checked::Known(Some(facts)) if facts.is_file
            || (matches!(
                kind,
                archivefs_core::ArchiveKind::ArcadeSetDirectory
                    | archivefs_core::ArchiveKind::GameDirectory
            ) && facts.is_dir)
    )
}

#[allow(unused_imports)]
pub(crate) use controller::*;
pub(crate) use state::*;

/// The saved choices and the Flatpak stand-in are process-wide: tests that
/// change them take this lock, one at a time.
#[cfg(test)]
pub(crate) fn xemu_test_lock() -> std::sync::MutexGuard<'static, ()> {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    LOCK.lock().unwrap_or_else(|e| e.into_inner())
}
