//! A ZIP holding one Atari 2600 cartridge, played by Stella as it is stored.
//!
//! Readiness keeps every standalone emulator off archived content except
//! where the emulator itself opens that archive. Stella reads a ZIP of one
//! cartridge directly, and its Play re-checks the member before starting, so
//! this is the second exception after Mesen's zipped NES cartridge.

use archivefs_core::launch;

/// Whether `content` is the focused game's ZIP on the zipped-cartridge route,
/// resolved as Atari 2600, and holding exactly one member the Atari 2600
/// cartridge check accepts.
pub(crate) fn stages_zipped_atari_2600(
    identity: &launch::CanonicalIdentityStatus,
    content: &launch::LaunchContentRef,
    focused: Option<&std::path::Path>,
) -> bool {
    matches!(identity, launch::CanonicalIdentityStatus::Resolved(resolved) if resolved.platform_id == "Atari2600")
        && content.provenance == launch::ZIPPED_CARTRIDGE_PROVENANCE
        && content.resolved_path.as_deref() == focused
        // Asked through the shared bounded worker, never a blocking archive
        // read on the interface thread. Still checking is "not yet".
        && focused.is_some_and(|path| {
            crate::emulator_setup::media_checks::cartridge(path, "Atari2600")
                == crate::emulator_setup::media_checks::Checked::Known(Some(true))
        })
}
