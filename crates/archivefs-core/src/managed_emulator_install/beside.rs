//! Install a second copy of an emulator BESIDE the player's own.
//!
//! A new program is put into EmuWiz's own tree under the data folder. The
//! player's existing installation is never opened for writing, the `current`
//! pointer and the player's preference are never touched: the new copy starts
//! only when the player chooses it. Every irreversible step is written to a
//! small journal first, so a crash is finished or rolled back at the next start
//! and never leaves a half-made copy behind.
//!
//! States: Planned (journal only) → Staged (the verified program sits in
//! `.staging-<id>`) → Published (the whole staged folder was renamed to
//! `<id>` without replacing anything) → Registered (manifest written). A
//! Registered journal stays as the record Undo works from.

use super::*;
use std::os::unix::fs::{MetadataExt, PermissionsExt};

pub mod history;
mod shared;
pub use history::*;
pub use shared::*;

const JOURNAL_PREFIX: &str = ".beside-";
const JOURNAL_SUFFIX: &str = ".json";
const STAGING_PREFIX: &str = ".staging-";

#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub enum BesideState {
    Planned,
    Staged,
    Published,
    Registered,
    /// Undo has started: it finishes removing exactly what was created.
    Removing,
}

/// Whether the copy plays with the ordinary settings and saves of the
/// emulator (Shared) or with a folder of its own (Separate). Recorded with the
/// copy so Play always knows it.
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
pub enum BesideProfile {
    #[default]
    Shared,
    Separate,
}

#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct BesideJournal {
    #[serde(default)]
    pub profile: BesideProfile,
    /// What Play used before this copy was chosen (the saved choice of the
    /// emulator), kept so Undo can go back to it. `None`: nothing was chosen,
    /// or it was never recorded; Play then asks.
    #[serde(default)]
    pub earlier_choice: Option<crate::emulator_install_choice::Choice>,
    /// `earlier_choice` was recorded when the copy was chosen (so `None`
    /// there means nothing had been chosen); `false` when never recorded.
    #[serde(default)]
    pub choice_recorded: bool,
    /// What the SEPARATE-copy layer of the saved choices said when this copy
    /// was chosen (`earlier_choice` is the OLD layer's). The two layers are
    /// kept in two files so that dev.10.6, which knows only the old one, acts
    /// on nothing it does not understand.
    #[serde(default)]
    pub earlier_separate: Option<crate::emulator_install_choice::Choice>,
    /// SHARED copy: the id of the backup of the ordinary settings and saves
    /// made before this copy first started. The common start refuses a shared
    /// copy without one.
    #[serde(default)]
    pub shared_backup_id: Option<String>,
    pub install_id: String,
    pub emulator_id: String,
    pub version: String,
    pub binary_name: String,
    pub state: BesideState,
    /// What the verified program must hash to (set once staged).
    pub exe_sha256: Option<String>,
    /// The manifest to write; set once staged.
    pub manifest: Option<ManagedInstallManifest>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BesideRecovery {
    /// Nothing was created (or it was removed): the attempt is gone.
    RolledBack,
    /// The copy was complete and is now registered.
    Finished,
    /// Undo was finished.
    UndoFinished,
    /// Something does not match the journal: left exactly as it is.
    NeedsAttention(String),
}

#[cfg(test)]
thread_local! {
    static STOP_AFTER: std::cell::Cell<Option<BesideState>> = const { std::cell::Cell::new(None) };
}

/// Tests only: pretend the process died right after `state` was saved.
fn crashed(state: BesideState) -> Result<(), ManagedInstallError> {
    #[cfg(test)]
    if STOP_AFTER.with(|c| c.get()) == Some(state) {
        return Err(ManagedInstallError::Io("simulated crash".into()));
    }
    let _ = state;
    Ok(())
}

fn io(error: impl std::fmt::Display) -> ManagedInstallError {
    ManagedInstallError::Io(error.to_string())
}

fn journal_path(installs: &Path, id: &str) -> PathBuf {
    installs.join(format!("{JOURNAL_PREFIX}{id}{JOURNAL_SUFFIX}"))
}

fn staging_path(installs: &Path, id: &str) -> PathBuf {
    installs.join(format!("{STAGING_PREFIX}{id}"))
}

fn sync_dir(path: &Path) -> Result<(), ManagedInstallError> {
    File::open(path).and_then(|d| d.sync_all()).map_err(io)
}

fn save(installs: &Path, journal: &BesideJournal) -> Result<(), ManagedInstallError> {
    let bytes = serde_json::to_vec_pretty(journal)
        .map_err(|e| ManagedInstallError::Manifest(e.to_string()))?;
    write_atomic(&journal_path(installs, &journal.install_id), &bytes)?;
    sync_dir(installs)
}

fn load(path: &Path) -> Result<BesideJournal, ManagedInstallError> {
    let meta = fs::symlink_metadata(path).map_err(io)?;
    if !meta.is_file() || meta.len() > MANAGED_INSTALL_MAX_MANIFEST_BYTES * 4 {
        return Err(ManagedInstallError::Manifest(
            "the record is not a plain file of a sensible size".into(),
        ));
    }
    let journal: BesideJournal = serde_json::from_slice(&fs::read(path).map_err(io)?)
        .map_err(|e| ManagedInstallError::Manifest(e.to_string()))?;
    check_journal(path, &journal)?;
    Ok(journal)
}

/// A record is only believed when every name in it is a plain name and is the
/// one EmuWiz itself would have chosen: it is used to build paths that are
/// removed, so nothing in it may point anywhere else.
fn check_journal(path: &Path, journal: &BesideJournal) -> Result<(), ManagedInstallError> {
    let bad = |what: &str| {
        ManagedInstallError::Manifest(format!("the record holds an unexpected {what}"))
    };
    validate_component(&journal.install_id).map_err(|_| bad("name"))?;
    validate_component(&journal.emulator_id).map_err(|_| bad("emulator"))?;
    validate_component(&journal.binary_name).map_err(|_| bad("program name"))?;
    let expected = format!("{JOURNAL_PREFIX}{}{JOURNAL_SUFFIX}", journal.install_id);
    if path.file_name().and_then(|n| n.to_str()) != Some(expected.as_str()) {
        return Err(bad("name"));
    }
    let spec = emulator_download_spec(&journal.emulator_id).ok_or_else(|| bad("emulator"))?;
    if journal.binary_name != spec.installed_binary {
        return Err(bad("program name"));
    }
    Ok(())
}

/// Every folder from the data root down to `installs` is a real directory of
/// this user that nobody else can write to; nothing is a link.
fn check_tree(data_root: &Path, installs: &Path) -> Result<(), ManagedInstallError> {
    // SAFETY: geteuid has no preconditions and cannot fail.
    let me = unsafe { libc::geteuid() };
    for dir in installs.ancestors() {
        let meta = fs::symlink_metadata(dir).map_err(io)?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(ManagedInstallError::InvalidPath(format!(
                "not a real folder: {}",
                dir.display()
            )));
        }
        if dir.starts_with(data_root)
            && (meta.uid() != me || !crate::emulator_update::directory_is_private(dir))
        {
            return Err(ManagedInstallError::InvalidPath(format!(
                "the folder {} is not private to this user",
                dir.display()
            )));
        }
        if dir == data_root {
            break;
        }
    }
    Ok(())
}

/// Atomic no-clobber rename of a whole folder.
fn rename_noreplace(from: &Path, to: &Path) -> Result<(), ManagedInstallError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let a = CString::new(from.as_os_str().as_bytes()).map_err(io)?;
    let b = CString::new(to.as_os_str().as_bytes()).map_err(io)?;
    // SAFETY: both are valid NUL-terminated paths that outlive the call.
    let rc = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io(std::io::Error::last_os_error()))
    }
}

fn plain_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && !m.file_type().is_symlink())
}

/// The folder holds exactly these names (and nothing else).
fn holds_only(dir: &Path, names: &[&str]) -> bool {
    let Ok(read) = fs::read_dir(dir) else {
        return false;
    };
    let mut seen = 0;
    for entry in read {
        let Ok(entry) = entry else { return false };
        let name = entry.file_name().to_string_lossy().into_owned();
        let regular = entry.file_type().is_ok_and(|t| t.is_file());
        if !regular || !names.contains(&name.as_str()) {
            return false;
        }
        seen += 1;
    }
    seen <= names.len()
}

/// Puts one verified official release into the EmuWiz-owned tree, beside
/// whatever is installed, when [`beside_offer`] allows this kind for this
/// emulator. Nothing that starts or is preferred changes.
pub fn install_beside_with(
    data_root: &Path,
    plan: &EmulatorDownloadPlan,
    transport: &dyn EmulatorDownloadTransport,
    options: &EmulatorDownloadOptions,
    installing_emuwiz_version: Option<String>,
    profile: BesideProfile,
) -> Result<ManagedInstallManifest, ManagedInstallError> {
    beside_offer(&plan.emulator_id, profile).map_err(ManagedInstallError::Unsupported)?;
    install_beside_unchecked(
        data_root,
        plan,
        transport,
        options,
        installing_emuwiz_version,
        profile,
    )
}

/// Whether a copy of this kind may be installed beside for this emulator:
/// `Ok`, or the reason in plain words. The one answer every page shows and
/// the installer itself obeys. SHARED waits for its protection (a verified
/// backup of the ordinary settings and saves before the copy's first start,
/// and the warning about going back to an older version). SEPARATE is only
/// for emulators measured to keep everything in their own folder, and waits
/// until every EmuWiz feature stops writing to the ordinary folder while such
/// a copy is chosen.
pub fn beside_offer(emulator_id: &str, profile: BesideProfile) -> Result<(), String> {
    beside_offer_at(emulator_id, profile, None)
}

/// [`beside_offer`] with the folder of the ordinary settings given (tests; the
/// app passes `None` and the person's own folder is used for SHARED).
pub fn beside_offer_at(
    emulator_id: &str,
    profile: BesideProfile,
    shared_root: Option<&Path>,
) -> Result<(), String> {
    let Some(spec) = emulator_download_spec(emulator_id) else {
        return Err("EmuWiz does not know this emulator.".into());
    };
    if spec.distribution != EmulatorDistribution::GithubAppImage
        || crate::emulator_download::is_link_only(spec.id)
    {
        return Err(if crate::emulator_download::is_link_only(spec.id) {
            format!(
                "EmuWiz does not download {} itself, so it cannot install a second version.",
                spec.display_name
            )
        } else {
            format!(
                "EmuWiz cannot install a second version of {}: it has no official download EmuWiz can check.",
                spec.display_name
            )
        });
    }
    match profile {
        BesideProfile::Shared => match shared_root {
            Some(root) => shared_offer_at(spec.id, root),
            None if !SHARED_READY => Err(
                "A second version that shares your existing settings and saves is not available yet: EmuWiz must first be able to back them up safely."
                    .into(),
            ),
            None => {
                shared_version_check(spec.id)?;
                shared_offer_at(spec.id, &shared_profile_root(spec.id)?)
            }
        },
        // Installing and choosing it works, but Play cannot start it: the
        // offer would promise what the Play button then refuses.
        BesideProfile::Separate if PLAY_REFUSES_THE_DOWNLOAD.contains(&spec.id) => Err(format!(
            "EmuWiz cannot start games with the official {} download yet, so it does not offer a second version of it.",
            spec.display_name
        )),
        BesideProfile::Separate if SEPARATE_MEASURED.contains(&spec.id) && SEPARATE_PROTECTED => {
            Ok(())
        }
        BesideProfile::Separate if SEPARATE_MEASURED.contains(&spec.id) => Err(format!(
            "A second {} with its own settings and saves is not available yet: EmuWiz's cheats, picture styles and restore must first stop writing to the ordinary folder while it is chosen.",
            spec.display_name
        )),
        BesideProfile::Separate if matches!(spec.id, "pcsx2" | "rpcs3") => Err(format!(
            "{} is an emulator EmuWiz knows, but a second version of it is not offered yet: EmuWiz's own settings, patch and save tools cannot yet tell two versions apart. Your current {} is unchanged and keeps working.",
            spec.display_name, spec.display_name
        )),
        BesideProfile::Separate => Err(format!(
            "{} is an emulator EmuWiz knows, but a second version of it is not offered yet: EmuWiz has not yet shown that {} keeps its settings and saves in a folder of its own, so a separate copy could not be kept apart safely. Your current {} is unchanged and keeps working.",
            spec.display_name, spec.display_name, spec.display_name
        )),
    }
}

/// Emulators measured to write only into a moved HOME (first start, second
/// start, nothing outside): evidence in the owner ledger, 2026-12-25.
const SEPARATE_MEASURED: &[&str] = &["ppsspp", "cemu"];
/// Measured, but Play refuses the kind of program EmuWiz downloads (Cemu's
/// AppImage: `runtime_profile_refusal` on the launch page asks for a native program).
/// Take an entry out only once Play has started that download in the window.
const PLAY_REFUSES_THE_DOWNLOAD: &[&str] = &["cemu"];
/// Every EmuWiz feature that writes an emulator's settings or saves asks the
/// shared question first (R4). Flip only when that is in.
const SEPARATE_PROTECTED: bool = true;
/// The SHARED kind is reachable from the app only when this is true: the backup
/// of the ordinary settings and saves must first be safe and its page must
/// exist. Tests that give the ordinary folder are not affected.
const SHARED_READY: bool = false;

/// The installer without the offer check: the tests use it, and
/// [`install_beside_with`] runs it once the offer allows.
pub(crate) fn install_beside_unchecked(
    data_root: &Path,
    plan: &EmulatorDownloadPlan,
    transport: &dyn EmulatorDownloadTransport,
    options: &EmulatorDownloadOptions,
    installing_emuwiz_version: Option<String>,
    profile: BesideProfile,
) -> Result<ManagedInstallManifest, ManagedInstallError> {
    let spec = emulator_download_spec(&plan.emulator_id)
        .ok_or_else(|| ManagedInstallError::Unsupported("unknown emulator".into()))?;
    let Some(expected) = plan.expected_sha256.clone() else {
        return Err(ManagedInstallError::Verification(
            "this release publishes no checksum, so EmuWiz will not install it".into(),
        ));
    };
    if plan.distribution != EmulatorDistribution::GithubAppImage
        || crate::emulator_download::is_link_only(&plan.emulator_id)
    {
        return Err(ManagedInstallError::Verification(
            "only an official AppImage with a published checksum can be installed beside".into(),
        ));
    }
    validate_owned_root(data_root)?;
    let owned = managed_install_root(data_root, &plan.emulator_id)?;
    ensure_directory(&data_root.join("emulators"))?;
    ensure_directory(&owned)?;
    let installs = install_base(&owned);
    ensure_directory(&installs)?;
    check_tree(data_root, &installs)?;
    let id = EmulatorInstallationId::generate(&plan.emulator_id, &plan.release_tag, &expected);
    validate_component(&id.0)?;
    let final_dir = installs.join(&id.0);
    let staging = staging_path(&installs, &id.0);
    if fs::symlink_metadata(&final_dir).is_ok() || fs::symlink_metadata(&staging).is_ok() {
        return Err(ManagedInstallError::Io(
            "the new copy's name is taken".into(),
        ));
    }
    let mut journal = BesideJournal {
        profile,
        earlier_choice: None,
        choice_recorded: false,
        earlier_separate: None,
        shared_backup_id: None,
        install_id: id.0.clone(),
        emulator_id: plan.emulator_id.clone(),
        version: plan.release_tag.clone(),
        binary_name: spec.installed_binary.to_string(),
        state: BesideState::Planned,
        exe_sha256: None,
        manifest: None,
    };
    save(&installs, &journal)?;
    crashed(BesideState::Planned)?;
    let undo_attempt = |installs: &Path, id: &str| {
        let _ = fs::remove_dir_all(staging_path(installs, id));
        let _ = fs::remove_file(journal_path(installs, id));
        let _ = sync_dir(installs);
    };
    let staged = (|| {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&staging)
            .map_err(io)?;
        let mut staged_plan = plan.clone();
        staged_plan.destination_path =
            crate::emulator_download::managed_appimage_destination(&staging, spec);
        let receipt = download_and_install_resolved(&staging, &staged_plan, transport, options)
            .map_err(|e| ManagedInstallError::Io(e.to_string()))?;
        // The downloader keeps its own layout (<root>/emulators/<id>/<file>):
        // the one file moves up, the downloader's own record goes (the manifest
        // written at the end replaces it) and then its empty folders, so the
        // staged folder is exactly what will be published. Anything else left
        // there keeps the folder from being removed and stops the install.
        let binary = staging.join(spec.installed_binary);
        if receipt.installed_path != staged_plan.destination_path {
            return Err(ManagedInstallError::Verification(
                "the download went somewhere unexpected".into(),
            ));
        }
        fs::rename(&receipt.installed_path, &binary).map_err(io)?;
        let inner = staging.join("emulators").join(spec.id);
        fs::remove_file(inner.join("install.json")).map_err(io)?;
        fs::remove_dir(&inner).map_err(io)?;
        fs::remove_dir(staging.join("emulators")).map_err(io)?;
        let (size, hash) = executable_hash(&binary)?;
        if hash != expected {
            return Err(ManagedInstallError::Verification(
                "the download does not match its published checksum".into(),
            ));
        }
        let mut head = [0u8; 4];
        File::open(&binary)
            .and_then(|mut f| f.read_exact(&mut head))
            .map_err(io)?;
        if &head != b"\x7fELF" {
            return Err(ManagedInstallError::Verification(
                "the download is not a program file".into(),
            ));
        }
        if !holds_only(&staging, &[spec.installed_binary]) {
            return Err(ManagedInstallError::Verification(
                "the download left unexpected files".into(),
            ));
        }
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).map_err(io)?;
        sync_dir(&staging)?;
        Ok((size, hash))
    })();
    let (size, hash) = match staged {
        Ok(v) => v,
        Err(error) => {
            undo_attempt(&installs, &id.0);
            return Err(error);
        }
    };
    let manifest = ManagedInstallManifest {
        manifest_schema_version: MANAGED_INSTALL_MANIFEST_SCHEMA_VERSION,
        emulator_id: plan.emulator_id.clone(),
        install_id: id.clone(),
        ownership_state: ManagedOwnershipState::Managed,
        install_type: InstallationType::Managed,
        installed_version: plan.release_tag.clone(),
        channel: BuildChannel::Stable,
        architecture: "x86_64".into(),
        platform: "linux".into(),
        install_root: final_dir.clone(),
        executable_path: final_dir.join(spec.installed_binary),
        official_source: plan.project_url.clone(),
        artifact_provenance: plan.asset_url.clone(),
        artifact_filename: plan.asset_name.clone(),
        artifact_size_bytes: size,
        artifact_sha256: hash.clone(),
        installed_executable_sha256: hash.clone(),
        installation_timestamp_unix: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs(),
        installing_emuwiz_version,
        // Installing beside links to nothing: the running copy is not changed.
        previous_managed_install: None,
        update_eligibility: "provenance_verified".into(),
    };
    journal.state = BesideState::Staged;
    journal.exe_sha256 = Some(hash);
    journal.manifest = Some(manifest.clone());
    if let Err(error) = save(&installs, &journal) {
        undo_attempt(&installs, &id.0);
        return Err(error);
    }
    crashed(BesideState::Staged)?;
    // Last look before the one step that makes it real.
    if let Err(error) = check_tree(data_root, &installs)
        .and_then(|()| rename_noreplace(&staging, &final_dir))
        .and_then(|()| sync_dir(&installs))
    {
        undo_attempt(&installs, &id.0);
        return Err(error);
    }
    journal.state = BesideState::Published;
    save(&installs, &journal)?;
    crashed(BesideState::Published)?;
    finish_registration(&installs, &mut journal)?;
    Ok(manifest)
}

/// Published → Registered: the manifest is written inside the new folder.
fn finish_registration(
    installs: &Path,
    journal: &mut BesideJournal,
) -> Result<(), ManagedInstallError> {
    let manifest = journal
        .manifest
        .clone()
        .ok_or_else(|| ManagedInstallError::Manifest("the record has no manifest".into()))?;
    let dir = installs.join(&journal.install_id);
    let (_, hash) = executable_hash(&dir.join(&journal.binary_name))?;
    if Some(&hash) != journal.exe_sha256.as_ref() {
        return Err(ManagedInstallError::Verification(
            "the new program no longer matches what was verified".into(),
        ));
    }
    // A separate copy's own folder lies OUTSIDE the copy's folder (Undo keeps
    // it: it may hold new saves). Its two parents exist from the start, as in
    // any home, because some emulators do not create them.
    if journal.profile == BesideProfile::Separate {
        make_profile_folder(&profile_dir_in(installs, &journal.install_id))?;
    }
    let bytes = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| ManagedInstallError::Manifest(e.to_string()))?;
    write_atomic(&manifest_path(&dir), &bytes)?;
    sync_dir(&dir)?;
    journal.state = BesideState::Registered;
    save(installs, journal)
}

fn profile_dir_in(installs: &Path, install_id: &str) -> PathBuf {
    installs
        .parent()
        .unwrap_or(installs)
        .join("profiles")
        .join(install_id)
}

/// Where a separate copy's own settings and saves live (`HOME` for its
/// starts); beside `installs/`, never inside the copy's folder.
pub fn profile_dir(data_root: &Path, emulator_id: &str, install_id: &str) -> PathBuf {
    data_root
        .join("emulators")
        .join(emulator_id)
        .join("profiles")
        .join(install_id)
}

fn make_profile_folder(dir: &Path) -> Result<(), ManagedInstallError> {
    use std::os::unix::fs::DirBuilderExt;
    for sub in [".config", ".local/share"] {
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir.join(sub))
            .map_err(io)?;
    }
    Ok(())
}

fn installs_dirs(data_root: &Path) -> Vec<PathBuf> {
    let Ok(read) = fs::read_dir(data_root.join("emulators")) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = read
        .filter_map(Result::ok)
        .map(|e| e.path().join("installs"))
        .filter(|p| plain_dir(p))
        .collect();
    dirs.sort();
    dirs
}

fn journals_in(installs: &Path) -> Vec<(PathBuf, Result<BesideJournal, ManagedInstallError>)> {
    let Ok(read) = fs::read_dir(installs) else {
        return Vec::new();
    };
    let mut out: Vec<_> = read
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy();
                n.starts_with(JOURNAL_PREFIX) && n.ends_with(JOURNAL_SUFFIX)
            })
        })
        .map(|p| {
            let j = load(&p);
            (p, j)
        })
        .collect();
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// The finished copies installed beside the player's own, for the page's list
/// (only records of a tree that passes the same checks Undo makes).
pub fn registered_beside(data_root: &Path) -> Vec<BesideJournal> {
    let mut out = Vec::new();
    for installs in installs_dirs(data_root) {
        if check_tree(data_root, &installs).is_err() {
            continue;
        }
        for (_, journal) in journals_in(&installs) {
            if let Ok(journal) = journal
                && journal.state == BesideState::Registered
            {
                out.push(journal);
            }
        }
    }
    out
}

/// Where the program of one registered copy is.
pub fn beside_program(data_root: &Path, journal: &BesideJournal) -> PathBuf {
    data_root
        .join("emulators")
        .join(&journal.emulator_id)
        .join("installs")
        .join(&journal.install_id)
        .join(&journal.binary_name)
}

/// Chooses a copy installed beside as the program Play uses for its emulator:
/// the existing choice store, no second one. What was chosen before is kept
/// in the copy's record, so Undo can go back to it. Installing a copy never
/// calls this; only the player's "use this version" does. The caller then
/// tells the readiness code the choice changed, as every other choice does.
/// [`BesideChosen::OnlyThisRun`] must be said on the page
/// ([`crate::emulator_install_choice::CHOICE_NOT_SAVED_SENTENCE`]).
pub fn choose_beside(
    data_root: &Path,
    emulator_id: &str,
    install_id: &str,
) -> Result<BesideChosen, ManagedInstallError> {
    use crate::emulator_install_choice::{
        Choice, choices_unreadable, get, old_layer_choice, same_program, separate_choice,
        set_checked, set_separate_checked,
    };
    validate_component(install_id)?;
    let installs = install_base(&managed_install_root(data_root, emulator_id)?);
    check_tree(data_root, &installs)?;
    let mut journal = load(&journal_path(&installs, install_id))?;
    if journal.emulator_id != emulator_id
        || journal.install_id != install_id
        || journal.state != BesideState::Registered
    {
        return Err(ManagedInstallError::Stale(
            "this copy is not a finished installation EmuWiz made beside yours".into(),
        ));
    }
    if choices_unreadable().is_some() {
        return Err(ManagedInstallError::Stale(
            "EmuWiz cannot read your saved emulator choices, so it will not change them".into(),
        ));
    }
    let program = beside_program(data_root, &journal);
    let now = get(emulator_id);
    let already = matches!(&now, Some(Choice::Path { path }) if same_program(path, &program));
    if !already {
        journal.earlier_choice = old_layer_choice(emulator_id);
        journal.earlier_separate = separate_choice(emulator_id);
        journal.choice_recorded = true;
        save(&installs, &journal)?;
    }
    // A copy with its OWN settings and saves goes into the second file only
    // (the old file, which dev.10.6 acts on, is not touched); any other copy
    // is an ordinary choice, which also replaces a separate one.
    let chosen = Some(Choice::Path { path: program });
    let saved = if journal.profile == BesideProfile::Separate {
        set_separate_checked(emulator_id, chosen)
    } else {
        set_checked(emulator_id, chosen)
    };
    Ok(match saved {
        Ok(()) => BesideChosen::Saved,
        Err(_) => BesideChosen::OnlyThisRun,
    })
}

/// How far a choice made by [`choose_beside`] reaches.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BesideChosen {
    Saved,
    /// The choices file could not be written: it holds until EmuWiz closes.
    OnlyThisRun,
}

/// What Play will use after this copy is undone, in plain words, for the
/// sentence shown BEFORE the press.
pub fn undo_preview(journal: &BesideJournal, data_root: &Path) -> String {
    let choice = undo_preview_choice(journal, data_root);
    if journal.profile == BesideProfile::Shared {
        format!("{choice} {SHARED_UNDO_NOTE}")
    } else {
        choice
    }
}

fn undo_preview_choice(journal: &BesideJournal, data_root: &Path) -> String {
    let program = beside_program(data_root, journal);
    if !is_chosen(&journal.emulator_id, &program) {
        return "Play keeps using what it uses now.".into();
    }
    match undo_choice_outcome(journal) {
        ChoiceAfterUndo::Back(crate::emulator_install_choice::Choice::Path { path }) => format!(
            "This version is the one Play uses. After the undo Play goes back to {}.",
            path.display()
        ),
        ChoiceAfterUndo::Back(crate::emulator_install_choice::Choice::Flatpak { app_id }) => format!(
            "This version is the one Play uses. After the undo Play goes back to the Flatpak {app_id}."
        ),
        ChoiceAfterUndo::NothingBefore => "This version is the one Play uses. After the undo Play works again as it did before you chose this version.".into(),
        ChoiceAfterUndo::Gone => "This version is the one Play uses. After the undo Play goes back to your own copy, which can't be found now. Your choice is kept for when it is back.".into(),
        ChoiceAfterUndo::Unknown => "This version is the one Play uses. After the undo Play follows its usual rule: it uses the only copy left, or asks when there are several.".into(),
    }
}

enum ChoiceAfterUndo {
    Back(crate::emulator_install_choice::Choice),
    NothingBefore,
    /// The earlier choice is a program that cannot be found now (kept as it is).
    Gone,
    Unknown,
}

fn undo_choice_outcome(journal: &BesideJournal) -> ChoiceAfterUndo {
    use crate::emulator_install_choice::Choice;
    if !journal.choice_recorded {
        return ChoiceAfterUndo::Unknown;
    }
    // What Play used before: a separate choice wins over the old one.
    match journal
        .earlier_separate
        .clone()
        .or_else(|| journal.earlier_choice.clone())
    {
        None => ChoiceAfterUndo::NothingBefore,
        Some(Choice::Path { path }) if path.is_file() => {
            ChoiceAfterUndo::Back(Choice::Path { path })
        }
        Some(Choice::Path { .. }) => ChoiceAfterUndo::Gone,
        Some(flatpak @ Choice::Flatpak { .. }) => ChoiceAfterUndo::Back(flatpak),
    }
}

fn is_chosen(emulator_id: &str, program: &Path) -> bool {
    use crate::emulator_install_choice::{Choice, get, same_program};
    matches!(get(emulator_id), Some(Choice::Path { path }) if same_program(&path, program))
}

/// Before the record of a copy being undone is deleted (by the Undo itself or
/// by recovery finishing it): when Play was using that copy, it goes back to
/// the earlier choice; otherwise the choice is cleared (Play's usual rule
/// again). Never an automatic pick made here.
fn restore_choice(installs: &Path, journal: &BesideJournal) {
    use crate::emulator_install_choice::{
        Choice, old_layer_choice, replace_layers_if_unchanged, same_program, separate_choice,
    };
    let emulator = journal.emulator_id.as_str();
    let program = installs
        .join(&journal.install_id)
        .join(&journal.binary_name);
    let is_it = |layer: &Option<Choice>| matches!(layer, Some(Choice::Path { path }) if same_program(path, &program));
    // A person may press another choice while this runs on a worker: the
    // press wins, and what is left of this copy is looked at once more.
    for _ in 0..8 {
        let seen = (old_layer_choice(emulator), separate_choice(emulator));
        let (in_old, in_separate) = (is_it(&seen.0), is_it(&seen.1));
        if !in_separate && !in_old {
            return;
        }
        // An ordinary copy: the old file goes back to what it said, even when
        // that program is away now: a choice is never cleared because its
        // program was not found ("the chosen copy cannot be found" handling
        // takes over, and the choice is kept for when it is back). For a copy
        // with its own settings the old file is left as it is.
        let old = if in_old {
            journal
                .earlier_choice
                .clone()
                .filter(|_| journal.choice_recorded)
        } else {
            seen.0.clone()
        };
        // The earlier separate choice goes back while its program exists, or
        // the entry goes; another separate copy chosen later stays chosen.
        let separate = if in_separate || seen.1.is_none() {
            journal
                .earlier_separate
                .clone()
                .filter(|choice| !matches!(choice, Choice::Path { path } if !path.is_file()))
        } else {
            seen.1.clone()
        };
        if replace_layers_if_unchanged(emulator, &seen, (old, separate)) {
            return;
        }
    }
}

/// The one sentence a feature gives when it is stopped because the version
/// installed beside (with its own settings and saves) is the one Play uses.
pub const SEPARATE_CHOSEN_SENTENCE: &str = "Not available for the version installed beside yours; it keeps its own settings and saves. It is available again after you choose your existing version.";

/// The shared question (R4), asked by every feature that writes an emulator's
/// settings or saves, at its own entry: is the program Play uses for this
/// emulator a copy installed beside with its OWN settings and saves? Then the
/// feature must not write (it would change the ordinary folder, which that
/// copy does not use). Cheap and silent for everybody who never installed such
/// a copy. Fails closed: with such a copy present and the saved choices
/// unreadable, the answer is yes.
#[must_use]
pub fn separate_copy_chosen(emulator_id: &str) -> bool {
    match crate::app_dirs::data_dir() {
        Ok(root) => separate_copy_chosen_in(&root, emulator_id),
        Err(_) => false,
    }
}

/// [`separate_copy_chosen`] for one data folder.
#[must_use]
pub fn separate_copy_chosen_in(data_root: &Path, emulator_id: &str) -> bool {
    use crate::emulator_install_choice::{choices_unreadable, chosen_program, same_program};
    let wanted = emulator_id.to_ascii_lowercase();
    let separate: Vec<BesideJournal> = registered_beside(data_root)
        .into_iter()
        .filter(|j| j.profile == BesideProfile::Separate && j.emulator_id == wanted)
        .collect();
    if separate.is_empty() {
        return false;
    }
    if choices_unreadable().is_some() {
        return true;
    }
    let Some(chosen) = chosen_program(&wanted) else {
        return false;
    };
    separate
        .iter()
        .any(|j| same_program(&chosen, &beside_program(data_root, j)))
}

/// What a start of `executable` must add to the child's environment so a
/// copy installed beside with its OWN settings and saves keeps everything in
/// its own folder: `HOME` and the XDG folders. Empty for every other program.
/// `Err` (no start) when the copy is such a copy and its folder is missing or
/// unsafe: it never falls back to the ordinary folder.
pub fn separate_start_environment(
    executable: &Path,
) -> Result<Vec<(std::ffi::OsString, std::ffi::OsString)>, String> {
    let Ok(root) = crate::app_dirs::data_dir() else {
        // No data folder to look in: a program that lies in a copy's own
        // folder is never started on the ordinary one.
        return if looks_like_a_copy_beside(executable) {
            Err("EmuWiz could not find its own folder, so it cannot tell how to start this version. Nothing was started.".into())
        } else {
            Ok(Vec::new())
        };
    };
    separate_start_environment_in(&root, executable)
}

/// [`separate_start_environment`] for one data folder.
pub fn separate_start_environment_in(
    data_root: &Path,
    executable: &Path,
) -> Result<Vec<(std::ffi::OsString, std::ffi::OsString)>, String> {
    separate_start_environment_with(data_root, executable, SHARED_READY)
}

/// Said when a copy that shares the ordinary settings is asked to start while
/// that kind is not ready.
pub const SHARED_NOT_READY_START_SENTENCE: &str = "This version would share your settings and saves, which EmuWiz cannot back up safely yet, so it was not started. Nothing was changed.";

/// Whether a program path lies in a copy's own folder
/// (`.../emulators/<id>/installs/<install-id>/...`).
fn looks_like_a_copy_beside(executable: &Path) -> bool {
    let parts: Vec<_> = executable
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    parts
        .windows(3)
        .any(|w| w[0] == "emulators" && w[2] == "installs")
}

/// [`separate_start_environment_in`] with the readiness of the SHARED kind
/// given (tests prove the shared start as it will be once it is ready).
pub(crate) fn separate_start_environment_with(
    data_root: &Path,
    executable: &Path,
    shared_ready: bool,
) -> Result<Vec<(std::ffi::OsString, std::ffi::OsString)>, String> {
    use crate::emulator_install_choice::same_program;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    record_check(data_root, executable)?;
    // A record without a profile reads as SHARED; while that kind is not
    // ready nothing of it starts (it would use the ordinary folder).
    if !shared_ready
        && registered_beside(data_root).iter().any(|j| {
            j.profile == BesideProfile::Shared
                && same_program(executable, &beside_program(data_root, j))
        })
    {
        return Err(SHARED_NOT_READY_START_SENTENCE.into());
    }
    // A shared copy starts only when the backup of the ordinary settings and
    // saves it needs is recorded (the same check for Play and "open once").
    if registered_beside(data_root).iter().any(|j| {
        j.profile == BesideProfile::Shared
            && j.shared_backup_id.is_none()
            && same_program(executable, &beside_program(data_root, j))
    }) {
        return Err(SHARED_NO_BACKUP_SENTENCE.into());
    }
    let Some(journal) = registered_beside(data_root).into_iter().find(|j| {
        j.profile == BesideProfile::Separate
            && same_program(executable, &beside_program(data_root, j))
    }) else {
        return Ok(Vec::new());
    };
    // Nothing in the copy's own install folder may redirect its settings
    // (AppImage portable folders, a portable marker): they would move them out
    // of the profile folder. EmuWiz never creates one; one found means no start.
    if let Some(folder) = executable.parent() {
        let file = executable
            .file_name()
            .map(|f| f.to_string_lossy().into_owned())
            .unwrap_or_default();
        let marker = [
            format!("{file}.home"),
            format!("{file}.config"),
            "portable".to_string(),
            "portable.txt".to_string(),
            "portable.ini".to_string(),
        ]
        .iter()
        .any(|n| fs::symlink_metadata(folder.join(n)).is_ok());
        if marker {
            return Err("This version keeps its own settings and saves, but a portable marker lies beside its program, which would move them out of its own folder, so it was not started. Remove the marker or install the version again.".into());
        }
    }
    let dir = profile_dir(data_root, &journal.emulator_id, &journal.install_id);
    let refuse = |why: &str| {
        format!(
            "This version keeps its own settings and saves, but its folder {why}, so it was not started. Nothing was changed."
        )
    };
    let real_dir = |p: &Path| {
        fs::symlink_metadata(p)
            .map(|m| m.file_type().is_dir() && m.mode() & 0o022 == 0)
            .unwrap_or(false)
    };
    if !real_dir(&dir) || !real_dir(&dir.join(".config")) || !real_dir(&dir.join(".local/share")) {
        return Err(refuse("is missing or not safe"));
    }
    for sub in [".cache", ".local/state"] {
        let p = dir.join(sub);
        if fs::symlink_metadata(&p).is_err() {
            fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&p)
                .map_err(|_| refuse("cannot be completed"))?;
        }
        if !real_dir(&p) {
            return Err(refuse("is not safe"));
        }
    }
    let var = |k: &str, v: PathBuf| (k.into(), v.into_os_string());
    Ok(vec![
        var("HOME", dir.clone()),
        var("XDG_CONFIG_HOME", dir.join(".config")),
        var("XDG_DATA_HOME", dir.join(".local/share")),
        var("XDG_CACHE_HOME", dir.join(".cache")),
        var("XDG_STATE_HOME", dir.join(".local/state")),
    ])
}

/// [`separate_copy_chosen`] for a write whose emulator is only known by the
/// name written into a snapshot or record (any letter case, or a longer
/// label such as an adapter's name) or, when that is missing, by the folder
/// it lands in: a path that names the emulator counts. Fails closed: with a
/// separate copy chosen, an unknown target that looks like its folder is
/// refused, and so is one that lies inside the copy's own folder.
#[must_use]
pub fn separate_copy_chosen_for(emulator: Option<&str>, path: &Path) -> bool {
    separate_copy_chosen_among(SEPARATE_MEASURED, emulator, path, None)
}

/// [`separate_copy_chosen_for`] for the emulators `ids`, asking the copies
/// registered in `data_root` (the app's own data folder when `None`).
fn separate_copy_chosen_among(
    ids: &[&str],
    emulator: Option<&str>,
    path: &Path,
    data_root: Option<&Path>,
) -> bool {
    let name = emulator.map(str::to_ascii_lowercase);
    let path_text = path.to_string_lossy().to_ascii_lowercase();
    ids.iter().any(|id| {
        let by_name = name.as_deref().is_some_and(|n| n.starts_with(id));
        let by_path = name.is_none() && path_text.contains(id);
        (by_name || by_path)
            && match data_root {
                Some(root) => separate_copy_chosen_in(root, id),
                None => separate_copy_chosen(id),
            }
    })
}

/// The folders (home, config, data) the settings of the program Play uses for
/// `emulator_id` are judged in, when that program is a copy installed beside
/// with its OWN settings and saves: its profile folder, never the ordinary
/// one. `None` for every other case. Does not create or check the folder; a
/// start does that.
#[must_use]
pub fn separate_profile_roots(emulator_id: &str) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let root = crate::app_dirs::data_dir().ok()?;
    let chosen = crate::emulator_install_choice::chosen_program(emulator_id)?;
    separate_profile_roots_in(&root, emulator_id, &chosen)
}

/// [`separate_profile_roots`] for a given data folder and chosen program: the
/// copy's own folders only while the chosen program IS that copy; the
/// ordinary program (the way back) gives `None`, so Play uses the ordinary
/// folders.
pub fn separate_profile_roots_in(
    root: &Path,
    emulator_id: &str,
    chosen: &Path,
) -> Option<(PathBuf, PathBuf, PathBuf)> {
    let root = root.to_path_buf();
    let journal = registered_beside(&root).into_iter().find(|j| {
        j.profile == BesideProfile::Separate
            && j.emulator_id.eq_ignore_ascii_case(emulator_id)
            && crate::emulator_install_choice::same_program(chosen, &beside_program(&root, j))
    })?;
    let dir = profile_dir(&root, &journal.emulator_id, &journal.install_id);
    Some((dir.clone(), dir.join(".config"), dir.join(".local/share")))
}

/// What Play says when it finds no settings for the chosen copy installed
/// beside with its own settings and saves: a fresh copy has none until it was
/// opened once in its own folder. `None` for every other program.
#[must_use]
pub fn first_start_sentence(emulator_id: &str) -> Option<&'static str> {
    separate_profile_roots(emulator_id)
        .map(|_| "Open this version once to set it up, then Play works.")
}

/// How Undo of a copy changes the saved choice (for the History entry).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BesideChoiceChange {
    /// Play was not using this copy: the choice stays as it is.
    Unchanged,
    /// Play went back to the earlier choice (in plain words: a path or Flatpak).
    WentBack(String),
    /// The choice was cleared: Play follows its usual rule again. Whatever it
    /// then uses by that rule is automatic, never stored as the person's choice.
    Cleared,
}

/// [`BesideChoiceChange`] an Undo of `journal` will make, read BEFORE the undo.
#[must_use]
pub fn undo_choice_change(journal: &BesideJournal, data_root: &Path) -> BesideChoiceChange {
    use crate::emulator_install_choice::Choice;
    if !is_chosen(&journal.emulator_id, &beside_program(data_root, journal)) {
        return BesideChoiceChange::Unchanged;
    }
    match undo_choice_outcome(journal) {
        ChoiceAfterUndo::Back(Choice::Path { path }) => {
            BesideChoiceChange::WentBack(path.display().to_string())
        }
        ChoiceAfterUndo::Back(Choice::Flatpak { app_id }) => {
            BesideChoiceChange::WentBack(format!("the Flatpak {app_id}"))
        }
        _ => BesideChoiceChange::Cleared,
    }
}

/// "Open this version once to set it up": starts the copy installed beside
/// WITHOUT a game and without arguments, so its first start creates its own
/// settings. It goes through the one common start, so a copy with its OWN
/// settings and saves gets its own folder (`HOME` and the XDG folders), and an
/// unsafe or missing folder means no start. Only a finished copy EmuWiz made
/// beside, never any other program. The caller owns the returned process
/// (EmuWiz neither waits for it nor stops it).
pub fn open_beside_once(
    data_root: &Path,
    emulator_id: &str,
    install_id: &str,
) -> Result<crate::launch::process_spawn::WatchedProcess, String> {
    validate_component(install_id).map_err(|e| e.to_string())?;
    let installs =
        install_base(&managed_install_root(data_root, emulator_id).map_err(|e| e.to_string())?);
    check_tree(data_root, &installs).map_err(|e| e.to_string())?;
    let journal = load(&journal_path(&installs, install_id)).map_err(|e| e.to_string())?;
    if journal.emulator_id != emulator_id
        || journal.install_id != install_id
        || journal.state != BesideState::Registered
    {
        return Err("This is not a finished copy EmuWiz installed beside yours.".into());
    }
    let program = beside_program(data_root, &journal);
    let regular = fs::symlink_metadata(&program).is_ok_and(|m| m.is_file());
    if !regular {
        return Err("The copy's program is missing, so it was not started.".into());
    }
    // The one start's own refusals, asked here too so that nothing is spawned
    // for a shared copy without its backup.
    separate_start_environment_in(data_root, &program)?;
    crate::launch::process_spawn::spawn_watched_process(
        &crate::launch::process_spawn::PreparedProcessCommand {
            executable: program,
            arguments: Vec::new(),
            working_directory: None,
        },
    )
    .map_err(|e| format!("The copy could not be started: {e}"))
}

/// Run at start only (never while an install is running in this process: it
/// would roll back that install's own journal): every unfinished beside install is finished or rolled back.
pub fn recover_beside(data_root: &Path) -> Vec<(String, BesideRecovery)> {
    recover_beside_by_emulator(data_root)
        .into_iter()
        .map(|(_, name, what)| (name, what))
        .collect()
}

/// [`recover_beside`], each result with the emulator whose folder it was found
/// in (the folder's name), so a page can show it beside that emulator.
pub fn recover_beside_by_emulator(data_root: &Path) -> Vec<(String, String, BesideRecovery)> {
    let mut report: Vec<(String, String, BesideRecovery)> = Vec::new();
    for installs in installs_dirs(data_root) {
        let emulator = installs
            .parent()
            .and_then(Path::file_name)
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        if check_tree(data_root, &installs).is_err() {
            continue;
        }
        for (path, journal) in journals_in(&installs) {
            let name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            let mut journal = match journal {
                Ok(j) if validate_component(&j.install_id).is_ok() => j,
                Ok(_) | Err(_) => {
                    report.push((
                        emulator.clone(),
                        name,
                        BesideRecovery::NeedsAttention("the record cannot be read".into()),
                    ));
                    continue;
                }
            };
            let id = journal.install_id.clone();
            let outcome = recover_one(&installs, &mut journal);
            if let Some(outcome) = outcome {
                report.push((emulator.clone(), id, outcome));
            }
        }
    }
    report
}

fn recover_one(installs: &Path, journal: &mut BesideJournal) -> Option<BesideRecovery> {
    let id = journal.install_id.clone();
    let dir = installs.join(&id);
    let staging = staging_path(installs, &id);
    let exe_matches = |d: &Path| {
        executable_hash(&d.join(&journal.binary_name))
            .ok()
            .is_some_and(|(_, h)| Some(&h) == journal.exe_sha256.as_ref())
    };
    match journal.state {
        BesideState::Registered => None,
        BesideState::Planned => Some(roll_back(installs, &id)),
        BesideState::Staged => {
            // The rename may have happened just before the crash.
            if !plain_dir(&staging) && plain_dir(&dir) && exe_matches(&dir) {
                journal.state = BesideState::Published;
                if save(installs, journal).is_err() {
                    return Some(BesideRecovery::NeedsAttention(
                        "the record could not be saved".into(),
                    ));
                }
                Some(complete(installs, journal))
            } else if plain_dir(&dir) {
                Some(BesideRecovery::NeedsAttention(
                    "a folder with the new copy's name exists but does not match; left as it is"
                        .into(),
                ))
            } else {
                Some(roll_back(installs, &id))
            }
        }
        BesideState::Published => Some(complete(installs, journal)),
        BesideState::Removing => Some(match remove_created(installs, journal) {
            Ok(()) => BesideRecovery::UndoFinished,
            Err(e) => BesideRecovery::NeedsAttention(e.to_string()),
        }),
    }
}

fn roll_back(installs: &Path, id: &str) -> BesideRecovery {
    let staging = staging_path(installs, id);
    if plain_dir(&staging) {
        // The staging folder is one EmuWiz made with this id and only ever
        // holds the one downloaded file.
        if fs::remove_dir_all(&staging).is_err() {
            return BesideRecovery::NeedsAttention(
                "the half-made copy could not be removed".into(),
            );
        }
    }
    let _ = fs::remove_file(journal_path(installs, id));
    let _ = sync_dir(installs);
    BesideRecovery::RolledBack
}

fn complete(installs: &Path, journal: &mut BesideJournal) -> BesideRecovery {
    match finish_registration(installs, journal) {
        Ok(()) => BesideRecovery::Finished,
        Err(e) => BesideRecovery::NeedsAttention(e.to_string()),
    }
}

/// Removes exactly the two files EmuWiz put there, then the folder (which only
/// goes if it is empty), then the record.
fn remove_created(installs: &Path, journal: &BesideJournal) -> Result<(), ManagedInstallError> {
    restore_choice(installs, journal);
    let dir = installs.join(&journal.install_id);
    if plain_dir(&dir) {
        if !holds_only(&dir, &[journal.binary_name.as_str(), "manifest.json"]) {
            return Err(ManagedInstallError::Stale(
                "the folder holds something EmuWiz did not put there; nothing was removed".into(),
            ));
        }
        for name in [journal.binary_name.as_str(), "manifest.json"] {
            match fs::remove_file(dir.join(name)) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(io(e)),
            }
        }
        fs::remove_dir(&dir).map_err(io)?;
        sync_dir(installs)?;
    }
    fs::remove_file(journal_path(installs, &journal.install_id)).map_err(io)?;
    sync_dir(installs)
}

/// Undo one beside install. Refused (and nothing changed) when the copy is
/// the one that starts, is chosen in any way, is running, or is not exactly
/// what EmuWiz put there.
pub fn undo_beside(
    data_root: &Path,
    emulator_id: &str,
    install_id: &str,
    chosen: &dyn Fn(&Path) -> Option<String>,
    running: &dyn Fn() -> bool,
) -> Result<(), ManagedInstallError> {
    validate_component(install_id)?;
    let owned = managed_install_root(data_root, emulator_id)?;
    let installs = install_base(&owned);
    check_tree(data_root, &installs)?;
    let mut journal = load(&journal_path(&installs, install_id))?;
    if journal.install_id != install_id
        || journal.emulator_id != emulator_id
        || journal.state != BesideState::Registered
    {
        return Err(ManagedInstallError::Stale(
            "this copy is not a finished installation EmuWiz made beside yours".into(),
        ));
    }
    let dir = installs.join(install_id);
    let exe = dir.join(&journal.binary_name);
    if let Some(target) = current_target(&owned)?
        && target.file_name().is_some_and(|n| n == install_id)
    {
        return Err(ManagedInstallError::Stale(
            "this copy is the one that starts; choose another first".into(),
        ));
    }
    if let Some(reason) = chosen(&exe) {
        return Err(ManagedInstallError::Stale(format!(
            "this copy is {reason}; choose another first"
        )));
    }
    // A program somebody deleted cannot be running from there or have been
    // changed: the rest of the copy is still removed, never a dead end.
    let gone = |path: &Path| {
        fs::symlink_metadata(path).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    };
    let program_gone = gone(&exe);
    if !program_gone {
        if running() {
            return Err(ManagedInstallError::Stale(
                "this emulator is running; close it first".into(),
            ));
        }
        let (_, hash) = executable_hash(&exe)?;
        if Some(&hash) != journal.exe_sha256.as_ref() {
            return Err(ManagedInstallError::Stale(
                "the program was changed since EmuWiz installed it; it is left as it is".into(),
            ));
        }
    }
    // Looked at BEFORE the state changes: a folder with something of the
    // player's in it is refused and stays an ordinary finished copy, never
    // stuck half-undone.
    let plain_dir = fs::symlink_metadata(&dir).is_ok_and(|m| m.file_type().is_dir());
    if !gone(&dir)
        && (!plain_dir || !holds_only(&dir, &[journal.binary_name.as_str(), "manifest.json"]))
    {
        return Err(ManagedInstallError::Stale(
            "the folder holds something EmuWiz did not put there; nothing was removed".into(),
        ));
    }
    journal.state = BesideState::Removing;
    save(&installs, &journal)?;
    remove_created(&installs, &journal)
}

#[cfg(test)]
mod separate_proof_tests;
#[cfg(test)]
mod tests;
