//! A ZIP holding one MSX or MSX2 cartridge, played by openMSX as it is stored.
//!
//! openMSX reads a ZIP of one ROM image directly, and its Play re-checks the
//! member (and the identity, verified or launch-only) before starting, so this
//! is another exception to "standalone emulators stay off archived content",
//! after Mesen's zipped NES cartridge and Stella's Atari 2600 ZIP.

use archivefs_core::launch;

/// Whether `content` is the focused game's ZIP on the zipped-cartridge route,
/// resolved as MSX or MSX2, and holding exactly one member that system's
/// cartridge check accepts.
pub(crate) fn stages_zipped_msx_cartridge(
    identity: &launch::CanonicalIdentityStatus,
    content: &launch::LaunchContentRef,
    focused: Option<&std::path::Path>,
) -> bool {
    let launch::CanonicalIdentityStatus::Resolved(resolved) = identity else {
        return false;
    };
    let platform = resolved.platform_id.as_str();
    matches!(platform, "MSX" | "MSX2")
        && content.provenance == launch::ZIPPED_CARTRIDGE_PROVENANCE
        && content.resolved_path.as_deref() == focused
        // Asked through the shared bounded worker, never a blocking archive
        // read on the interface thread. Still checking is "not yet".
        && focused.is_some_and(|path| {
            crate::emulator_setup::media_checks::cartridge(path, platform)
                == crate::emulator_setup::media_checks::Checked::Known(Some(true))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_staged_without_a_resolved_msx_identity() {
        let content = launch::LaunchContentRef {
            kind: Some(launch::LaunchContentKind::Cartridge),
            container: Some(launch::LaunchContainerKind::PlainFile),
            resolved_path: Some("/g/a.zip".into()),
            requires_mount: false,
            provenance: launch::ZIPPED_CARTRIDGE_PROVENANCE.to_string(),
        };
        let focused = std::path::Path::new("/g/a.zip");
        assert!(!stages_zipped_msx_cartridge(
            &launch::CanonicalIdentityStatus::Unknown,
            &content,
            Some(focused)
        ));
    }
}
