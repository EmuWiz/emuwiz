//! Ratarmount: the tool that lets EmuWiz play straight from archives. It is
//! not an emulator and never appears in an emulator list, choice, count or
//! setup. It has its own install root (`<data>/tools`), so the managed
//! emulator tree (`<data>/emulators`) never contains it.
//!
//! Only the official release file of the Ratarmount project, picked by its
//! exact name (`ratarmount-<version>-x86_64.AppImage`, the version being the
//! release's own) and only when the release publishes its SHA-256. A Ratarmount
//! the person has configured or put on their PATH is never replaced, edited or
//! bypassed: the managed one is used only when the default command is not found.
use super::*;

pub const ID: &str = "ratarmount";
pub const PROJECT_URL: &str = "https://github.com/mxmlnkn/ratarmount";
pub const RELEASE_URL: &str = "https://api.github.com/repos/mxmlnkn/ratarmount/releases/latest";

/// The only description of where this tool is downloaded from. Not in
/// [`EMULATOR_DOWNLOAD_CATALOGUE`] on purpose.
pub const SPEC: EmulatorDownloadSpec = EmulatorDownloadSpec {
    id: ID,
    display_name: "Ratarmount",
    profile_name: "Ratarmount",
    distribution: EmulatorDistribution::GithubAppImage,
    official_project: "Ratarmount",
    project_url: PROJECT_URL,
    github_api_url: Some(RELEASE_URL),
    flatpak_id: None,
    asset_prefix: Some("ratarmount-"),
    installed_binary: "ratarmount.AppImage",
};

/// Where the tool's own install root is, inside EmuWiz's data folder.
#[must_use]
pub fn install_root(data_dir: &Path) -> PathBuf {
    data_dir.join("tools")
}

/// The one file name this release must offer: `ratarmount-1.3.0-x86_64.AppImage`
/// for tag `v1.3.0`. The slim build, other processors and signatures never match.
#[must_use]
pub fn expected_asset_name(tag: &str) -> Option<String> {
    let version = tag.strip_prefix('v').unwrap_or(tag);
    let plain = !version.is_empty()
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()));
    plain.then(|| format!("ratarmount-{version}-x86_64.AppImage"))
}

/// What would be installed, and how big the file is as the release says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub plan: EmulatorDownloadPlan,
    pub size_bytes: Option<u64>,
}

#[derive(Deserialize, Default)]
struct Sizes {
    #[serde(default)]
    assets: Vec<SizedAsset>,
}

#[derive(Deserialize)]
struct SizedAsset {
    name: String,
    #[serde(default)]
    size: Option<u64>,
}

/// What this release would install, read-only. Nothing is written.
pub fn resolve_plan(
    root: &Path,
    transport: &dyn EmulatorDownloadTransport,
    options: &EmulatorDownloadOptions,
) -> Result<Offer, DownloadError> {
    ensure_not_cancelled(options)?;
    validate_endpoint_url(RELEASE_URL, &SPEC, EndpointKind::Metadata, true)?;
    let mut bytes = Vec::new();
    download_with_redirects(
        RELEASE_URL,
        &SPEC,
        EndpointKind::Metadata,
        transport,
        &mut bytes,
        options,
    )?;
    if bytes.is_empty() {
        return Err(DownloadError::InvalidRelease(
            "release metadata response was empty".into(),
        ));
    }
    let release: EmulatorRelease = serde_json::from_slice(&bytes).map_err(|error| {
        DownloadError::InvalidRelease(format!("release metadata is invalid: {error}"))
    })?;
    let sizes: Sizes = serde_json::from_slice(&bytes).unwrap_or_default();
    let release = select_release(std::slice::from_ref(&release), options.release_policy)?;
    let wanted = expected_asset_name(&release.tag_name).ok_or_else(|| {
        DownloadError::InvalidAsset("the release's version is not a plain number".into())
    })?;
    let matching: Vec<&ReleaseAsset> = release
        .assets
        .iter()
        .filter(|asset| asset.name == wanted)
        .collect();
    let [asset] = matching.as_slice() else {
        return Err(DownloadError::InvalidAsset(format!(
            "expected exactly one file named {wanted}, found {}",
            matching.len()
        )));
    };
    let url = url::Url::parse(&asset.download_url)
        .map_err(|_| DownloadError::InvalidAsset("the file's address is malformed".into()))?;
    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || !url.path().starts_with("/mxmlnkn/ratarmount/releases/")
    {
        return Err(DownloadError::InvalidAsset(
            "the file's address is not the project's own GitHub release".into(),
        ));
    }
    let expected_sha256 = asset
        .digest
        .as_deref()
        .map(normalize_sha256_digest)
        .transpose()?;
    if expected_sha256.is_none() {
        return Err(DownloadError::InvalidAsset(
            "the release publishes no SHA-256 for this file, so it is not installed".into(),
        ));
    }
    let destination_path = managed_appimage_destination(root, &SPEC);
    let replaces_existing_managed = matches!(
        fs::symlink_metadata(&destination_path),
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink()
    ) && destination_path.parent().is_some_and(is_emuwiz_managed);
    let size_bytes = sizes
        .assets
        .iter()
        .find(|sized| sized.name == asset.name)
        .and_then(|sized| sized.size);
    let plan = EmulatorDownloadPlan {
        asset_size: None,
        emulator_id: ID.into(),
        display_name: SPEC.display_name.into(),
        distribution: EmulatorDistribution::GithubAppImage,
        official_project: SPEC.official_project.into(),
        project_url: PROJECT_URL.into(),
        release_tag: release.tag_name,
        release_name: release.name,
        asset_name: asset.name.clone(),
        asset_url: asset.download_url.clone(),
        expected_sha256,
        upstream_digest: asset.digest.clone(),
        destination_path,
        selection_policy: options.release_policy,
        replaces_existing_managed,
    };
    Ok(Offer { plan, size_bytes })
}

/// Downloads, checks and installs exactly what an approved plan names. The file
/// is hashed against the published SHA-256 before it is put in place; an
/// existing file not made by EmuWiz is never touched.
pub fn install(
    root: &Path,
    plan: &EmulatorDownloadPlan,
    transport: &dyn EmulatorDownloadTransport,
    options: &EmulatorDownloadOptions,
) -> Result<EmulatorDownloadReceipt, DownloadError> {
    let Some(expected) = plan.expected_sha256.as_deref() else {
        return Err(DownloadError::InvalidAsset(
            "no published SHA-256: nothing is installed".into(),
        ));
    };
    if plan.emulator_id != ID
        || plan.destination_path != managed_appimage_destination(root, &SPEC)
        || expected_asset_name(&plan.release_tag).as_deref() != Some(plan.asset_name.as_str())
    {
        return Err(DownloadError::Unsupported(
            "this plan is not a Ratarmount install for this folder; check again".into(),
        ));
    }
    ensure_not_cancelled(options)?;
    let directory = prepare_install_directory(root, &SPEC)?;
    let temporary = create_download_temporary(&directory, SPEC.installed_binary)?;
    let result = (|| {
        let mut output = OpenOptions::new()
            .append(true)
            .open(&temporary)
            .map_err(io_error)?;
        let response = download_with_redirects(
            &plan.asset_url,
            &SPEC,
            EndpointKind::Asset,
            transport,
            &mut output,
            options,
        )?;
        output.sync_all().map_err(io_error)?;
        drop(output);
        if response.bytes_received == 0 {
            return Err(DownloadError::InvalidAsset("the download was empty".into()));
        }
        ensure_not_cancelled(options)?;
        let validation = validate_appimage_file(&temporary)?;
        if validation.size_bytes != response.bytes_received {
            return Err(DownloadError::TruncatedTransfer {
                expected: response.bytes_received,
                received: validation.size_bytes,
            });
        }
        if !expected.eq_ignore_ascii_case(&validation.sha256) {
            return Err(DownloadError::ChecksumMismatch {
                expected: expected.to_string(),
                actual: validation.sha256,
            });
        }
        let destination = install_validated_file(
            &directory,
            &SPEC,
            &temporary,
            &validation.sha256,
            &plan.release_tag,
            Some(expected),
        )?;
        Ok(EmulatorDownloadReceipt {
            emulator_id: ID.into(),
            release_tag: plan.release_tag.clone(),
            asset_name: plan.asset_name.clone(),
            installed_path: destination,
            sha256: validation.sha256,
            upstream_digest: plan.upstream_digest.clone(),
            digest_verified: true,
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// The Ratarmount EmuWiz installed, when it is there and made by EmuWiz.
#[must_use]
pub fn managed_program(root: &Path) -> Option<PathBuf> {
    managed_appimage_install(root, &SPEC)
}

/// The version of the Ratarmount EmuWiz installed (its release tag), when it is
/// there and made by EmuWiz; `None` otherwise.
#[must_use]
pub fn installed_version(root: &Path) -> Option<String> {
    managed_program(root)?;
    let record = root.join("emulators").join(ID).join("install.json");
    let recorded: InstallProvenance = serde_json::from_slice(&fs::read(record).ok()?).ok()?;
    (recorded.emulator == ID).then_some(recorded.version)
}

/// Which Ratarmount EmuWiz runs. What the person configured always wins: a
/// name other than the plain default is returned as it is (a wrong path stays a
/// wrong setting). The plain default `ratarmount` is returned as it is when it
/// is on the PATH; only when it is not, the one EmuWiz installed is used.
#[must_use]
pub fn resolved_program(configured: &str, root: &Path) -> String {
    if configured != ID || crate::command_available(configured) {
        return configured.to_string();
    }
    managed_program(root).map_or_else(|| configured.to_string(), |path| path.display().to_string())
}

/// [`resolved_program`] for this installation's own data folder.
#[must_use]
pub fn resolved_ratarmount(configured: &str) -> String {
    match crate::app_dirs::data_dir() {
        Ok(data) => resolved_program(configured, &install_root(&data)),
        Err(_) => configured.to_string(),
    }
}

/// The Ratarmount EmuWiz installed in this installation's data folder.
#[must_use]
pub(crate) fn own_program() -> Option<String> {
    let data = crate::app_dirs::data_dir().ok()?;
    managed_program(&install_root(&data)).map(|path| path.display().to_string())
}

/// Whether a FUSE mount made by a Ratarmount is active, from the text of
/// `/proc/mounts`.
#[must_use]
pub fn mount_active_in(proc_mounts: &str) -> bool {
    proc_mounts.lines().any(|line| {
        let mut fields = line.split_whitespace();
        let source = fields.next().unwrap_or_default();
        let kind = fields.nth(1).unwrap_or_default();
        source == "ratarmount" || (kind.starts_with("fuse") && kind.contains("ratarmount"))
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RemoveRefusal {
    /// A mount made by Ratarmount is still active: nothing is removed or unmounted.
    MountActive,
    /// Not made by EmuWiz, or changed since: left exactly as it is.
    NotOurs(String),
    Io(String),
}

impl RemoveRefusal {
    #[must_use]
    pub fn sentence(&self) -> String {
        match self {
            Self::MountActive => "Ratarmount is in use right now (an archive is mounted through it). Close the game or release the mount first; EmuWiz will not unmount anything by force.".into(),
            Self::NotOurs(why) => format!("EmuWiz left this alone: {why}"),
            Self::Io(why) => format!("Could not remove it: {why}"),
        }
    }
}

/// Removes only what EmuWiz installed: the program file and its install
/// record, when the record is there and the file still is exactly what it
/// recorded. Refused while a Ratarmount mount is active.
pub fn remove(root: &Path, proc_mounts: &str) -> Result<(), RemoveRefusal> {
    if mount_active_in(proc_mounts) {
        return Err(RemoveRefusal::MountActive);
    }
    let directory = root.join("emulators").join(ID);
    let record = directory.join("install.json");
    let program = directory.join(SPEC.installed_binary);
    if !is_emuwiz_managed(&directory) {
        return Err(RemoveRefusal::NotOurs(
            "there is no EmuWiz install record here".into(),
        ));
    }
    let recorded: InstallProvenance = fs::read(&record)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .ok_or_else(|| RemoveRefusal::NotOurs("its install record cannot be read".into()))?;
    if recorded.emulator != ID {
        return Err(RemoveRefusal::NotOurs(
            "the record is for something else".into(),
        ));
    }
    match fs::symlink_metadata(&program) {
        Ok(meta) if meta.is_file() && !meta.file_type().is_symlink() => {
            let bytes = fs::read(&program).map_err(|e| RemoveRefusal::Io(e.to_string()))?;
            if sha256_hex(&bytes) != recorded.sha256 {
                return Err(RemoveRefusal::NotOurs(
                    "the file is no longer the one EmuWiz installed".into(),
                ));
            }
            fs::remove_file(&program).map_err(|e| RemoveRefusal::Io(e.to_string()))?;
        }
        Ok(_) => {
            return Err(RemoveRefusal::NotOurs("it is not a plain file".into()));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(RemoveRefusal::Io(error.to_string())),
    }
    fs::remove_file(&record).map_err(|e| RemoveRefusal::Io(e.to_string()))?;
    // The folder only if nothing else is in it.
    let _ = fs::remove_dir(&directory);
    Ok(())
}

/// The result of the harmless look after an install.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartLook {
    Starts(String),
    DoesNotStart(String),
}

/// Starts `program --version` once, in a throwaway home, with no display and a
/// time limit, and says plainly whether it answers. It mounts nothing.
#[must_use]
pub fn start_look(program: &Path, limit: std::time::Duration) -> StartLook {
    use std::process::{Command, Stdio};
    let Ok(home) = tempfile::Builder::new()
        .prefix("emuwiz-ratarmount-look-")
        .tempdir()
    else {
        return StartLook::DoesNotStart("a temporary folder could not be made".into());
    };
    let spawned = Command::new(program)
        .arg("--version")
        .env_clear()
        .env("HOME", home.path())
        .env("PATH", "/usr/bin:/bin")
        .current_dir(home.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    let Ok(mut child) = spawned else {
        return StartLook::DoesNotStart(
            "the program could not be started on this computer (wrong processor or not allowed to run)".into(),
        );
    };
    let started = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if started.elapsed() > limit => {
                let _ = child.kill();
                let _ = child.wait();
                return StartLook::DoesNotStart("it did not answer in time".into());
            }
            Ok(None) => std::thread::sleep(std::time::Duration::from_millis(20)),
            Err(error) => return StartLook::DoesNotStart(error.to_string()),
        }
    }
    let Ok(output) = child.wait_with_output() else {
        return StartLook::DoesNotStart("its answer could not be read".into());
    };
    let text = |bytes: &[u8]| String::from_utf8_lossy(&bytes[..bytes.len().min(2000)]).to_string();
    let (out, err) = (text(&output.stdout), text(&output.stderr));
    if output.status.success() && out.bytes().any(|b| b.is_ascii_digit()) {
        return StartLook::Starts(out.lines().next().unwrap_or_default().trim().to_string());
    }
    let lower = err.to_ascii_lowercase();
    StartLook::DoesNotStart(if lower.contains("fuse") {
        "it needs FUSE (libfuse2), which this computer does not have".into()
    } else {
        "it started but did not give a version".into()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::Mutex;

    struct Transport {
        responses: Mutex<VecDeque<Vec<u8>>>,
        calls: Mutex<Vec<String>>,
    }

    impl EmulatorDownloadTransport for Transport {
        fn get(
            &self,
            url: &str,
            _maximum_bytes: u64,
            destination: &mut dyn Write,
            _context: EmulatorTransferContext<'_>,
        ) -> Result<EmulatorHttpResponse, DownloadError> {
            self.calls.lock().unwrap().push(url.to_string());
            let body = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("no response");
            destination.write_all(&body).map_err(io_error)?;
            Ok(EmulatorHttpResponse {
                status: 200,
                content_length: Some(body.len() as u64),
                location: None,
                bytes_received: body.len() as u64,
            })
        }
    }

    fn transport(responses: Vec<Vec<u8>>) -> Transport {
        Transport {
            responses: Mutex::new(responses.into()),
            calls: Mutex::new(Vec::new()),
        }
    }

    fn image() -> Vec<u8> {
        let mut bytes = vec![0u8; MIN_APPIMAGE_BYTES];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes
    }

    fn asset(name: &str, digest: Option<String>) -> ReleaseAsset {
        ReleaseAsset {
            size: None,
            name: name.into(),
            download_url: format!(
                "https://github.com/mxmlnkn/ratarmount/releases/download/v1.3.0/{name}"
            ),
            digest,
        }
    }

    fn release_json(assets: Vec<ReleaseAsset>) -> Vec<u8> {
        serde_json::to_vec(&EmulatorRelease {
            tag_name: "v1.3.0".into(),
            name: Some("Made-up release".into()),
            draft: false,
            prerelease: false,
            published_at: None,
            assets,
        })
        .unwrap()
    }

    fn digest_of(bytes: &[u8]) -> String {
        format!("sha256:{}", sha256_hex(bytes))
    }

    fn full() -> String {
        "ratarmount-1.3.0-x86_64.AppImage".into()
    }

    #[test]
    fn only_the_exact_full_x86_64_file_of_the_release_is_picked() {
        assert_eq!(expected_asset_name("v1.3.0").unwrap(), full());
        assert_eq!(expected_asset_name("1.3.0").unwrap(), full());
        for bad in ["", "v", "v1.3.0-rc1", "latest", "v1..3", "v1.3/../x"] {
            assert_eq!(expected_asset_name(bad), None, "{bad}");
        }
        let root = tempfile::tempdir().unwrap();
        let bytes = image();
        let all = vec![
            asset(
                "ratarmount-1.3.0-slim-x86_64.AppImage",
                Some(digest_of(b"s")),
            ),
            asset("ratarmount-1.3.0-aarch64.AppImage", Some(digest_of(b"a"))),
            asset(&full(), Some(digest_of(&bytes))),
        ];
        let t = transport(vec![release_json(all)]);
        let offer = resolve_plan(root.path(), &t, &EmulatorDownloadOptions::default()).unwrap();
        let plan = offer.plan;
        assert_eq!(offer.size_bytes, None);
        assert_eq!(plan.asset_name, full());
        assert_eq!(plan.expected_sha256.unwrap(), sha256_hex(&bytes));
        assert!(!plan.replaces_existing_managed);
        // Resolving wrote nothing.
        assert!(fs::read_dir(root.path()).unwrap().next().is_none());

        // None, or the slim build only: nothing is picked.
        let t = transport(vec![release_json(vec![asset(
            "ratarmount-1.3.0-slim-x86_64.AppImage",
            Some(digest_of(b"s")),
        )])]);
        assert!(resolve_plan(root.path(), &t, &EmulatorDownloadOptions::default()).is_err());
        // Two files by that exact name: nothing is picked.
        let twice = vec![
            asset(&full(), Some(digest_of(b"1"))),
            asset(&full(), Some(digest_of(b"2"))),
        ];
        let t = transport(vec![release_json(twice)]);
        assert!(resolve_plan(root.path(), &t, &EmulatorDownloadOptions::default()).is_err());
    }

    #[test]
    fn the_offer_names_the_size_the_release_publishes() {
        let root = tempfile::tempdir().unwrap();
        let body = serde_json::to_vec(&serde_json::json!({
            "tag_name": "v1.3.0",
            "assets": [{
                "name": full(),
                "browser_download_url": format!(
                    "https://github.com/mxmlnkn/ratarmount/releases/download/v1.3.0/{}",
                    full()
                ),
                "digest": digest_of(b"x"),
                "size": 95_988_216u64,
            }],
        }))
        .unwrap();
        let t = transport(vec![body]);
        let offer = resolve_plan(root.path(), &t, &EmulatorDownloadOptions::default()).unwrap();
        assert_eq!(offer.size_bytes, Some(95_988_216));
    }

    #[test]
    fn a_release_without_a_published_checksum_is_not_installed() {
        let root = tempfile::tempdir().unwrap();
        let t = transport(vec![release_json(vec![asset(&full(), None)])]);
        let error = resolve_plan(root.path(), &t, &EmulatorDownloadOptions::default())
            .unwrap_err()
            .to_string();
        assert!(error.contains("SHA-256"), "{error}");
    }

    #[test]
    fn a_file_from_another_place_is_refused() {
        let root = tempfile::tempdir().unwrap();
        let mut other = asset(&full(), Some(digest_of(b"x")));
        other.download_url = "https://example.invalid/ratarmount-1.3.0-x86_64.AppImage".into();
        let t = transport(vec![release_json(vec![other])]);
        assert!(resolve_plan(root.path(), &t, &EmulatorDownloadOptions::default()).is_err());
    }

    fn installed(root: &Path) -> EmulatorDownloadReceipt {
        let bytes = image();
        let t = transport(vec![
            release_json(vec![asset(&full(), Some(digest_of(&bytes)))]),
            bytes,
        ]);
        let options = EmulatorDownloadOptions::default();
        let plan = resolve_plan(root, &t, &options).unwrap().plan;
        install(root, &plan, &t, &options).unwrap()
    }

    #[test]
    fn install_checks_the_file_and_keeps_it_apart_from_the_emulators() {
        let data = tempfile::tempdir().unwrap();
        let root = install_root(data.path());
        let receipt = installed(&root);
        assert!(receipt.digest_verified);
        assert_eq!(managed_program(&root).unwrap(), receipt.installed_path);
        assert_eq!(installed_version(&root).as_deref(), Some("v1.3.0"));
        // Not in the managed emulator tree, so no emulator list can show it.
        assert!(!data.path().join("emulators").exists());
        let found = crate::managed_emulator_install::enumerate_managed_installations(data.path());
        assert!(found.entries.is_empty(), "{found:?}");
        assert!(
            EMULATOR_DOWNLOAD_CATALOGUE.iter().all(|spec| spec.id != ID),
            "Ratarmount is not an emulator"
        );
        assert!(emulator_download_spec(ID).is_none());
    }

    #[test]
    fn a_wrong_checksum_installs_nothing() {
        let root = tempfile::tempdir().unwrap();
        let bytes = image();
        let mut tampered = bytes.clone();
        tampered[10] = 1;
        let t = transport(vec![
            release_json(vec![asset(&full(), Some(digest_of(&bytes)))]),
            tampered,
        ]);
        let options = EmulatorDownloadOptions::default();
        let plan = resolve_plan(root.path(), &t, &options).unwrap().plan;
        assert!(matches!(
            install(root.path(), &plan, &t, &options),
            Err(DownloadError::ChecksumMismatch { .. })
        ));
        assert!(managed_program(root.path()).is_none());
        let directory = root.path().join("emulators").join(ID);
        assert!(
            fs::read_dir(&directory).is_err() || fs::read_dir(&directory).unwrap().next().is_none(),
            "no leftover file"
        );
    }

    #[test]
    fn an_own_ratarmount_always_wins_and_a_wrong_setting_stays_wrong() {
        let data = tempfile::tempdir().unwrap();
        let root = install_root(data.path());
        installed(&root);
        let managed = managed_program(&root).unwrap().display().to_string();
        // A name or path the person chose is returned untouched, even when it is missing.
        assert_eq!(
            resolved_program("/nowhere/ratarmount", &root),
            "/nowhere/ratarmount"
        );
        assert_eq!(resolved_program("my-ratarmount", &root), "my-ratarmount");
        // The plain default, not found anywhere: the managed one is used.
        let default_found = crate::command_available("ratarmount");
        if !default_found {
            assert_eq!(resolved_program("ratarmount", &root), managed);
        } else {
            assert_eq!(resolved_program("ratarmount", &root), "ratarmount");
        }
        // With nothing installed the default stays as it is.
        let empty = tempfile::tempdir().unwrap();
        assert_eq!(resolved_program("ratarmount", empty.path()), "ratarmount");
    }

    #[test]
    fn a_mount_made_by_ratarmount_is_recognised_in_the_mount_table() {
        let idle = "/dev/nvme0n1p2 / ext4 rw 0 0\ntmpfs /tmp tmpfs rw 0 0\n";
        let busy = "ratarmount /tmp/emuwiz-mount-1 fuse.ratarmount ro,nosuid,nodev 0 0\n";
        let other = "gvfsd-fuse /run/user/1000/gvfs fuse.gvfsd-fuse rw 0 0\n";
        assert!(!mount_active_in(idle));
        assert!(!mount_active_in(other));
        assert!(mount_active_in(busy));
        assert!(mount_active_in(&format!("{idle}{busy}")));
    }

    #[test]
    fn remove_takes_away_only_what_emuwiz_installed_and_never_while_a_mount_is_active() {
        let data = tempfile::tempdir().unwrap();
        let root = install_root(data.path());
        let receipt = installed(&root);
        // A neighbour file in the same folder is not ours and stays.
        let neighbour = receipt.installed_path.parent().unwrap().join("notes.txt");
        fs::write(&neighbour, b"mine").unwrap();
        let busy = "ratarmount /tmp/m fuse.ratarmount ro 0 0\n";
        assert_eq!(remove(&root, busy), Err(RemoveRefusal::MountActive));
        assert!(
            receipt.installed_path.exists(),
            "nothing removed while mounted"
        );
        assert!(RemoveRefusal::MountActive.sentence().contains("in use"));

        // A file that changed since the install is left alone.
        fs::OpenOptions::new()
            .append(true)
            .open(&receipt.installed_path)
            .unwrap()
            .write_all(b"changed")
            .unwrap();
        assert!(matches!(remove(&root, ""), Err(RemoveRefusal::NotOurs(_))));
        assert!(receipt.installed_path.exists());
        // Put back exactly: removed, the neighbour kept.
        let file = fs::OpenOptions::new()
            .write(true)
            .open(&receipt.installed_path)
            .unwrap();
        file.set_len(MIN_APPIMAGE_BYTES as u64).unwrap();
        remove(&root, "").unwrap();
        assert!(!receipt.installed_path.exists());
        assert!(neighbour.exists());
        assert!(managed_program(&root).is_none());
    }

    #[test]
    fn remove_never_touches_a_ratarmount_it_did_not_install() {
        let data = tempfile::tempdir().unwrap();
        let root = install_root(data.path());
        let directory = root.join("emulators").join(ID);
        fs::create_dir_all(&directory).unwrap();
        let theirs = directory.join(SPEC.installed_binary);
        fs::write(&theirs, b"their own copy").unwrap();
        assert!(matches!(remove(&root, ""), Err(RemoveRefusal::NotOurs(_))));
        assert!(theirs.exists());
    }

    #[cfg(unix)]
    #[test]
    fn the_start_look_names_what_went_wrong_in_plain_words() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let script = |name: &str, body: &str| {
            let path = dir.path().join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        let limit = std::time::Duration::from_secs(10);
        assert!(matches!(
            start_look(&script("ok", "echo 'ratarmount 1.3.0'"), limit),
            StartLook::Starts(line) if line.contains("1.3.0")
        ));
        let fuse = start_look(
            &script(
                "nofuse",
                "echo 'dlopen(): error loading libfuse.so.2' >&2; exit 127",
            ),
            limit,
        );
        assert!(
            matches!(&fuse, StartLook::DoesNotStart(why) if why.contains("FUSE")),
            "{fuse:?}"
        );
        assert!(matches!(
            start_look(&dir.path().join("missing"), limit),
            StartLook::DoesNotStart(_)
        ));
        let slow = start_look(
            &script("slow", "sleep 5"),
            std::time::Duration::from_millis(200),
        );
        assert!(
            matches!(&slow, StartLook::DoesNotStart(why) if why.contains("in time")),
            "{slow:?}"
        );
    }
}
