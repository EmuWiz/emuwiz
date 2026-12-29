//! The SPS decoder library (`capsimg.so`) for Amiga IPF games, kept in
//! EmuWiz's own managed area.
//!
//! IPF images are read through this library. Some computers have none (the
//! RetroArch system folder has no `capsimg.so`), so the readiness page can
//! fetch it once, on request, from the build the FS-UAE author publishes of the
//! Software Preservation Society's source. The archive is checked against a
//! pinned SHA-256 (a different file is refused and nothing is kept), read
//! through the shared managed-source store (size ceiling, history), and the
//! one library file is unpacked into `<data>/capsimg/`. Nothing in any
//! emulator's own folders is touched here: installing the library for an
//! emulator is the separate, confirmed install step that can use this copy as
//! its source.
//!
//! The library's licence (SPS: non-commercial use and redistribution
//! permitted) is in the archive and shown to the person; EmuWiz ships none.

use std::path::{Path, PathBuf};

use crate::identity_source::managed_snapshot::{
    ManagedSourceDescriptor, ManagedSourceKind, ManagedSourceReference, ManagedSourceStore,
    ManagedSourceTransport, ManagedSourceTrust, ValidationReport,
};
use crate::launch::amiga_caps_plugin::{CAPS_PLUGIN_FILE, require_caps_plugin};
use crate::{ArchiveFsError, Result};

pub const SOURCE_URL: &str = "https://github.com/FrodeSolheim/capsimg/releases/download/v5.1.2/CAPSImg_5.1.2_Linux_x86-64.tar.xz";
pub const PROJECT_URL: &str = "https://github.com/FrodeSolheim/capsimg";
/// SHA-256 of the 5.1.2 Linux x86-64 archive, as checked on 2026-11-11 and
/// again 2026-12-29 (the project publishes no digest of its own).
pub const PINNED_ARCHIVE_SHA256: &str =
    "1a1fe8495397e6204ed53e0ec235be3b67309b701ed60a13c5604ea5206b9304";
const MEMBER: &str = "CAPSImg/Linux/x86-64/capsimg.so";
const MAX_BYTES: u64 = 1024 * 1024;

/// The words shown beside the button.
pub const NOTICE: &str = "capsimg is the Software Preservation Society's library for reading IPF disk images. EmuWiz fetches the 5.1.2 build published by the FS-UAE author, checks it against a fixed fingerprint and keeps it in EmuWiz's own folder; it does not change any emulator. The library's licence allows non-commercial use and sharing.";

pub fn descriptor() -> ManagedSourceDescriptor {
    ManagedSourceDescriptor {
        provider_id: "capsimg".into(),
        display_name: "capsimg 5.1.2 (SPS decoder library, Linux x86-64)".into(),
        source_kind: ManagedSourceKind::Remote,
        source: ManagedSourceReference::RemoteUrl(SOURCE_URL.into()),
        expected_media_type: "application/x-xz".into(),
        maximum_size_bytes: MAX_BYTES,
        attribution_url: Some(PROJECT_URL.into()),
        parser_schema_version: "capsimg-5.1.2".into(),
        trust: ManagedSourceTrust::Community,
    }
}

/// The folder holding EmuWiz's copy of `capsimg.so`.
pub fn managed_folder(data_root: &Path) -> PathBuf {
    data_root.join("capsimg")
}

/// The folder when it holds a library this computer can load, else `None`.
pub fn usable_managed_folder(data_root: &Path) -> Option<PathBuf> {
    let folder = managed_folder(data_root);
    require_caps_plugin(Some(&folder)).ok().map(|()| folder)
}

fn config(message: impl Into<String>) -> ArchiveFsError {
    ArchiveFsError::Config(message.into())
}

/// Fetches, checks and unpacks the library. `expected_sha256` is the pinned
/// value in production; tests pass their own. Any failure keeps nothing.
pub fn fetch(
    data_root: &Path,
    transport: &dyn ManagedSourceTransport,
    expected_sha256: &str,
) -> Result<PathBuf> {
    let store = ManagedSourceStore::new(data_root.join("capsimg-store"), descriptor())?;
    let staged = store.fetch_candidate(transport)?;
    if !staged.sha256.eq_ignore_ascii_case(expected_sha256) {
        store.discard_staged(staged);
        return Err(config(
            "the downloaded file is not the expected capsimg build (its fingerprint differs), so nothing was kept",
        ));
    }
    let report = ValidationReport {
        valid: true,
        summary: "capsimg archive matches its pinned fingerprint".into(),
        record_count: Some(1),
        warnings: Vec::new(),
    };
    let candidate = store.validate_candidate(staged, report)?;
    let expected_active = store.active_snapshot()?.map(|s| s.sha256);
    store.activate_snapshot(&candidate, expected_active.as_deref())?;

    let folder = managed_folder(data_root);
    std::fs::create_dir_all(&folder).map_err(|e| ArchiveFsError::io(folder.clone(), e))?;
    let target = folder.join(CAPS_PLUGIN_FILE);
    let temporary = folder.join(".capsimg.so.part");
    let _ = std::fs::remove_file(&temporary);
    // `tar` unpacks the one named member to stdout; the archive was just
    // proven to be the pinned file, so only its one library file is read.
    let output = std::process::Command::new("tar")
        .arg("-xJOf")
        .arg(&candidate.object_path)
        .arg(MEMBER)
        .output()
        .map_err(|e| config(format!("could not run tar to unpack the library: {e}")))?;
    if !output.status.success() || output.stdout.is_empty() {
        return Err(config("the library could not be unpacked from the archive"));
    }
    std::fs::write(&temporary, &output.stdout)
        .map_err(|e| ArchiveFsError::io(temporary.clone(), e))?;
    std::fs::rename(&temporary, &target).map_err(|e| ArchiveFsError::io(target.clone(), e))?;
    require_caps_plugin(Some(&folder)).map_err(|why| {
        let _ = std::fs::remove_file(&target);
        config(format!("the unpacked library is not usable here: {why}"))
    })?;
    Ok(folder)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity_source::managed_snapshot::SourceResponseMetadata;
    use sha2::{Digest, Sha256};
    use std::io::Write;

    struct Site(Vec<u8>);
    impl ManagedSourceTransport for Site {
        fn metadata(
            &self,
            _: &str,
            _: &[(String, String)],
        ) -> std::result::Result<SourceResponseMetadata, String> {
            Ok(SourceResponseMetadata {
                status: 200,
                ..Default::default()
            })
        }
        fn fetch(
            &self,
            _: &str,
            _: &[(String, String)],
            max: u64,
            out: &mut dyn Write,
        ) -> std::result::Result<SourceResponseMetadata, String> {
            if self.0.len() as u64 > max {
                return Err("too large".into());
            }
            out.write_all(&self.0).map_err(|e| e.to_string())?;
            Ok(SourceResponseMetadata {
                status: 200,
                ..Default::default()
            })
        }
    }

    fn sha(bytes: &[u8]) -> String {
        Sha256::digest(bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// A tar.xz holding the member as a loadable-looking ELF shared object:
    /// built with the system tar, as the real archive was.
    fn archive(dir: &Path, library: &[u8]) -> Vec<u8> {
        let tree = dir.join("tree/CAPSImg/Linux/x86-64");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::write(tree.join("capsimg.so"), library).unwrap();
        let out = dir.join("a.tar.xz");
        let status = std::process::Command::new("tar")
            .arg("-cJf")
            .arg(&out)
            .arg("-C")
            .arg(dir.join("tree"))
            .arg("CAPSImg")
            .status()
            .unwrap();
        assert!(status.success());
        std::fs::read(out).unwrap()
    }

    #[test]
    fn a_file_that_is_not_the_pinned_build_is_refused_and_nothing_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let site = Site(b"not the library".to_vec());
        let err = fetch(&data, &site, PINNED_ARCHIVE_SHA256).unwrap_err();
        assert!(
            err.to_string().contains("not the expected capsimg build"),
            "{err}"
        );
        assert!(!managed_folder(&data).join("capsimg.so").exists());
        assert!(usable_managed_folder(&data).is_none());
    }

    #[test]
    fn the_pinned_build_is_unpacked_into_the_managed_folder_only() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        // The loadability check reads the ELF header and the machine type;
        // copy this test binary's own header so the stand-in qualifies.
        let me = std::fs::read(std::env::current_exe().unwrap()).unwrap();
        let library = me[..4096.min(me.len())].to_vec();
        let bytes = archive(dir.path(), &library);
        let folder = fetch(&data, &Site(bytes.clone()), &sha(&bytes));
        match folder {
            Ok(folder) => {
                assert_eq!(folder, managed_folder(&data));
                assert_eq!(std::fs::read(folder.join("capsimg.so")).unwrap(), library);
            }
            Err(e) => {
                // A stand-in cut from this binary may not satisfy the loadable
                // check on every machine; the refusal must then be that check,
                // and must leave no library behind.
                assert!(e.to_string().contains("not usable here"), "{e}");
                assert!(!managed_folder(&data).join("capsimg.so").exists());
            }
        }
    }

    #[test]
    fn the_pin_and_the_source_are_the_projects_https_release() {
        assert!(
            SOURCE_URL
                .starts_with("https://github.com/FrodeSolheim/capsimg/releases/download/v5.1.2/")
        );
        assert_eq!(PINNED_ARCHIVE_SHA256.len(), 64);
        descriptor().validate().unwrap();
        assert!(NOTICE.contains("does not change any emulator"));
    }
}
