//! Multi-file games reached through a library link (a CUE or GDI sheet with
//! its tracks, or an M3U list of discs).
//!
//! An emulator looks for a sheet's tracks, and a list's discs, beside the path
//! it was given. For a link, that is the link's folder, while the files sit
//! beside the link's target. This module resolves the descriptor through the
//! link, reads it with the existing readers
//! ([`crate::ingestion::disc_sheet`], [`crate::platform_evidence_fusion::cue_m3u_parsing`])
//! in the target's own folder, passes every member through the same read
//! gate as the main file ([`crate::scan_links::game_file_target`]), and binds
//! each one.
//!
//! [`stage_linked_media`] then presents a complete layout. It uses one stable
//! folder per linked game under EmuWiz's managed launch data
//! (`linked-launch/<hash of the link path>/`). The folder holds:
//! - a symbolic link per member, named as the descriptor names it;
//! - a small managed copy of the descriptor, named as the library link is
//!   named. A sheet's bytes are copied verbatim; a list is written with the
//!   layout's own names.
//!
//! No disc image is copied, and nothing is written beside the link or beside
//! the target. The folder is the same on every launch, so emulators that key
//! settings, states or history on the content's full path keep one identity.
//! A per-game lock stops two launches of one game from racing.
//! [`retire_linked_media`] removes only the entries it created, and only after
//! proving each one by `lstat` (never following a link, never recursing into a
//! target). Anything else in the folder, such as a save or a memory card an
//! emulator wrote beside the content, is never removed, and the folder then
//! stays.
//!
//! Sandboxed launchers can bind [`LinkedMedia::members`] read-only at the
//! layout names instead of relying on the symbolic links.

use crate::safe_read::TrustedRoots;
use crate::scan_links::{self, TargetBinding};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};

/// The managed folder (under the app data directory) holding the layouts.
pub const LINKED_LAUNCH_DIR: &str = "linked-launch";
const MANIFEST: &str = ".emuwiz-linked-layout.json";
const MAX_DESCRIPTOR_BYTES: u64 = 1 << 20;
const MAX_DISCS: usize = 16;
const MAX_MEMBERS: usize = 400;

/// Where layouts live: `<data>/linked-launch`. An unavailable data folder
/// gives an empty path, which staging refuses.
pub fn linked_media_root() -> PathBuf {
    crate::app_dirs::data_path(LINKED_LAUNCH_DIR).unwrap_or_default()
}

/// The descriptor formats whose members an emulator looks for beside it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DescriptorKind {
    Cue,
    Gdi,
    M3u,
}

impl DescriptorKind {
    pub fn of(path: &Path) -> Option<Self> {
        let extension = path.extension()?.to_str()?;
        if extension.eq_ignore_ascii_case("cue") {
            Some(Self::Cue)
        } else if extension.eq_ignore_ascii_case("gdi") {
            Some(Self::Gdi)
        } else if extension.eq_ignore_ascii_case("m3u") {
            Some(Self::M3u)
        } else {
            None
        }
    }
}

/// Whether `path` is a library link to a multi-file descriptor (so it must be
/// launched through [`stage_linked_media`], not handed over as it is).
pub fn is_linked_descriptor(path: &Path) -> bool {
    DescriptorKind::of(path).is_some() && scan_links::runs_through_link(path)
}

/// One file of the layout: its name inside the layout folder, its real path
/// and the binding of the file as opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedMember {
    pub name: PathBuf,
    pub real: PathBuf,
    pub binding: TargetBinding,
}

/// A linked multi-file game, resolved and bound.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkedMedia {
    /// The library row: the link itself.
    pub link: PathBuf,
    pub kind: DescriptorKind,
    /// The real descriptor the link leads to.
    pub descriptor: LinkedMember,
    /// The exact bytes the layout's descriptor holds.
    pub descriptor_body: Vec<u8>,
    /// Every track or disc, in descriptor order (never the descriptor).
    pub members: Vec<LinkedMember>,
}

impl LinkedMedia {
    /// The name the launch file has inside the layout: the link's own name,
    /// so content-named saves keep the name they have today.
    pub fn launch_name(&self) -> PathBuf {
        PathBuf::from(self.link.file_name().unwrap_or_default())
    }

    /// Name → real path for every member, for sandboxed launchers that bind
    /// files read-only instead of following the layout's links.
    pub fn members(&self) -> impl Iterator<Item = (&Path, &Path)> {
        self.members
            .iter()
            .map(|member| (member.name.as_path(), member.real.as_path()))
    }

    /// Every real file the launch reads (descriptor first), for read-only
    /// grants. Never a folder.
    pub fn real_files(&self) -> Vec<&Path> {
        std::iter::once(self.descriptor.real.as_path())
            .chain(self.members.iter().map(|member| member.real.as_path()))
            .collect()
    }
}

/// The platform the library link's folders name, which picks the sheet rules
/// (the target's folders say nothing about the library's view of it).
fn platform_of(link: &Path) -> &'static str {
    crate::ingestion::disc_sheet::platform_above(link).unwrap_or("PSX")
}

/// Resolves a linked descriptor and every member it needs. `Ok(None)`: `link`
/// is not a link to a multi-file descriptor (launch it as before). `Err`
/// names the exact file and why: missing, unavailable storage, refused,
/// ambiguous or an unsupported layout.
pub fn resolve_linked_media(link: &Path) -> Result<Option<LinkedMedia>, String> {
    let Some(kind) = DescriptorKind::of(link) else {
        return Ok(None);
    };
    if !scan_links::runs_through_link(link) {
        return Ok(None);
    }
    let roots = scan_links::library_link_roots(link);
    let target = scan_links::game_file_target(link, &roots)
        .map_err(|refusal| format!("{} cannot be used: {}", link.display(), refusal.detail()))?;
    let binding = target.binding.clone();
    let mut file = target.file.into_file();
    if binding.size > MAX_DESCRIPTOR_BYTES {
        return Err(format!(
            "{} is too large to be a disc sheet or list",
            binding.target.display()
        ));
    }
    let mut bytes = Vec::with_capacity(binding.size as usize);
    (&mut file)
        .take(MAX_DESCRIPTOR_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("{} could not be read: {error}", binding.target.display()))?;
    if !binding.still_matches(&file) || bytes.len() as u64 != binding.size {
        return Err(format!(
            "{} changed while it was read; try again",
            binding.target.display()
        ));
    }
    let descriptor = LinkedMember {
        name: PathBuf::from(link.file_name().unwrap_or_default()),
        real: binding.target.clone(),
        binding,
    };
    let platform = platform_of(link);
    let mut members = Vec::new();
    let descriptor_body = match kind {
        DescriptorKind::Cue | DescriptorKind::Gdi => {
            if kind == DescriptorKind::Cue {
                withheld(link, &descriptor.real, platform)?;
            }
            members.extend(sheet_members(&descriptor.real, Path::new(""), platform)?);
            bytes
        }
        DescriptorKind::M3u => {
            let (body, discs) = list_members(&descriptor.real, &bytes, platform)?;
            members.extend(discs);
            body
        }
    };
    let mut names = BTreeSet::new();
    names.insert(descriptor.name.clone());
    for member in &members {
        if !names.insert(member.name.clone()) {
            return Err(format!(
                "{} names {} twice, so the files it needs are ambiguous",
                descriptor.real.display(),
                member.name.display()
            ));
        }
    }
    if members.len() > MAX_MEMBERS {
        return Err(format!(
            "{} names more files than a game can need",
            descriptor.real.display()
        ));
    }
    Ok(Some(LinkedMedia {
        link: link.to_path_buf(),
        kind,
        descriptor,
        descriptor_body,
        members,
    }))
}

/// A Dreamcast CUE is listed but not offered for Play, linked or not.
fn withheld(link: &Path, real: &Path, platform: &str) -> Result<(), String> {
    let reason = if platform == "Dreamcast" {
        crate::ingestion::disc_sheet::launch_withheld(link)
            .or_else(|| crate::ingestion::disc_sheet::launch_withheld(real))
            .or(Some(crate::ingestion::disc_sheet::CUE_WITHHELD))
    } else {
        crate::ingestion::disc_sheet::launch_withheld(real)
    };
    match reason {
        Some(reason) => Err(format!("{}: {reason}", link.display())),
        None => Ok(()),
    }
}

/// The tracks of one sheet, read in the sheet's REAL folder by the existing
/// strict reader (tracks beside the sheet, regular files, layout checked),
/// each bound as opened. `prefix` is where the sheet sits inside the layout.
fn sheet_members(sheet: &Path, prefix: &Path, platform: &str) -> Result<Vec<LinkedMember>, String> {
    let companions = crate::ingestion::disc_sheet::inspect_disc_sheet(sheet, platform)
        .map_err(|error| format!("{} cannot be played: {error}", sheet.display()))?;
    let folder = sheet.parent().unwrap_or(Path::new("/"));
    let mut members = Vec::new();
    for companion in companions {
        // The reader keeps tracks beside the sheet; refuse anything else.
        if companion.parent() != Some(folder) {
            return Err(format!(
                "{} is not beside {}",
                companion.display(),
                sheet.display()
            ));
        }
        let name = prefix.join(companion.file_name().unwrap_or_default());
        members.push(bind_member(&companion, folder, name)?);
    }
    Ok(members)
}

/// The discs an M3U lists, resolved against the list's REAL folder (no
/// absolute paths, no `..`: the existing parser refuses both). A disc may
/// itself be a link; a disc that is a sheet brings its tracks, read in that
/// sheet's own real folder. Returns the layout's list body and the members.
fn list_members(
    list: &Path,
    bytes: &[u8],
    platform: &str,
) -> Result<(Vec<u8>, Vec<LinkedMember>), String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|_| format!("{} is not a text list of discs", list.display()))?;
    let references =
        crate::platform_evidence_fusion::cue_m3u_parsing::parse_m3u_references(list, text);
    if references.is_empty() {
        return Err(format!("{} lists no discs", list.display()));
    }
    if references.len() > MAX_DISCS {
        return Err(format!(
            "{} lists more discs than a game has",
            list.display()
        ));
    }
    let folder = list.parent().unwrap_or(Path::new("/"));
    let mut body = String::new();
    let mut members = Vec::new();
    for reference in references {
        let Some(resolved) = reference.resolved.clone().filter(|_| reference.is_safe()) else {
            return Err(format!(
                "{} lists '{}', which is outside its own folder or unusable ({:?})",
                list.display(),
                reference.raw,
                reference.rejection
            ));
        };
        let name = PathBuf::from(&reference.raw);
        if name
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
        {
            return Err(format!(
                "{} lists '{}', which is not a plain relative name",
                list.display(),
                reference.raw
            ));
        }
        let disc = bind_member(&resolved, folder, name.clone())?;
        if matches!(
            DescriptorKind::of(&resolved),
            Some(DescriptorKind::Cue | DescriptorKind::Gdi)
        ) {
            if DescriptorKind::of(&resolved) == Some(DescriptorKind::Cue) {
                withheld(&resolved, &disc.real, platform)?;
            }
            let prefix = name.parent().unwrap_or(Path::new("")).to_path_buf();
            let tracks = sheet_members(&disc.real, &prefix, platform)?;
            members.push(disc);
            members.extend(tracks);
        } else if DescriptorKind::of(&resolved) == Some(DescriptorKind::M3u) {
            return Err(format!(
                "{} lists another list ({}); nested lists are not played",
                list.display(),
                reference.raw
            ));
        } else {
            members.push(disc);
        }
        body.push_str(&reference.raw);
        body.push('\n');
    }
    Ok((body.into_bytes(), members))
}

/// One member through the same gate as the main file: a regular, non-empty
/// file (a member that is itself a link is followed under the same rules),
/// never a refused place, never an unchecked remote mount; bound as opened.
fn bind_member(path: &Path, folder: &Path, name: PathBuf) -> Result<LinkedMember, String> {
    if !path.starts_with(folder) {
        return Err(format!(
            "{} is outside {}, the folder that names it",
            path.display(),
            folder.display()
        ));
    }
    let roots = TrustedRoots::from_paths([folder]).with_library_links();
    let target = scan_links::game_file_target(path, &roots)
        .map_err(|refusal| format!("{} cannot be used: {}", path.display(), refusal.detail()))?;
    Ok(LinkedMember {
        name,
        real: target.binding.target.clone(),
        binding: target.binding,
    })
}

/// For arcade sets: the folder of a linked set's real file, as an extra
/// read-only ROM path for the existing parent and BIOS resolution. Only when
/// the target passes the same read gate (never a refused place, never an
/// unchecked remote mount).
pub fn linked_rompath(link: &Path) -> Option<PathBuf> {
    if !scan_links::runs_through_link(link) {
        return None;
    }
    let binding = scan_links::linked_game_binding(link).ok()?;
    let folder = binding.target.parent()?.to_path_buf();
    scan_links::read_refused(&folder)
        .is_none()
        .then_some(folder)
}

// ---------------------------------------------------------------- staging

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum ManagedEntry {
    Link { name: PathBuf, target: PathBuf },
    Descriptor { name: PathBuf, sha256: String },
    Folder { name: PathBuf },
}

impl ManagedEntry {
    fn name(&self) -> &Path {
        match self {
            Self::Link { name, .. } | Self::Descriptor { name, .. } | Self::Folder { name } => name,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Manifest {
    record: String,
    link: PathBuf,
    entries: Vec<ManagedEntry>,
    /// When this layout was first made (seconds since the epoch). A layout
    /// reused for a later launch keeps its first time: a program that started
    /// before it cannot have been launched with the layout.
    #[serde(default)]
    created: Option<u64>,
}

const RECORD: &str = "emuwiz_linked_layout_v1";

/// A staged layout. Keep it for the whole launch (it holds the per-game
/// lock), recheck it just before spawn, and retire it after the emulator
/// exits.
#[derive(Debug)]
pub struct StagedLinkedMedia {
    pub dir: PathBuf,
    /// The file to hand to the emulator.
    pub launch_path: PathBuf,
    pub media: LinkedMedia,
    entries: Vec<ManagedEntry>,
    _lock: fs::File,
}

/// What a retirement removed and what it left (with why).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RetireReport {
    pub removed: Vec<PathBuf>,
    pub kept: Vec<(PathBuf, String)>,
    /// Layouts skipped because their lock stayed held: another launch has
    /// them, or something still holds a copy of the lock.
    pub busy: Vec<PathBuf>,
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn layout_key(link: &Path) -> String {
    sha256_hex(link.as_os_str().as_bytes())[..16].to_string()
}

/// A real folder (not a link), created owner-only if absent.
fn real_folder(path: &Path) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_dir() => Ok(()),
        Ok(_) => Err(format!("{} is not a plain folder", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(path)
                .map_err(|error| format!("{} could not be made: {error}", path.display()))?;
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))
                .map_err(|error| format!("{} could not be secured: {error}", path.display()))
        }
        Err(error) => Err(format!("{} cannot be examined: {error}", path.display())),
    }
}

fn lock_layout(base: &Path, key: &str) -> Result<fs::File, String> {
    lock_layout_within(base, key, LOCK_PATIENCE)
}

/// [`lock_layout`] with the wait given (the clean-up pass shares one budget).
fn lock_layout_within(
    base: &Path,
    key: &str,
    patience: std::time::Duration,
) -> Result<fs::File, String> {
    let path = base.join(format!("{key}.lock"));
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&path)
        .map_err(|error| format!("{} could not be opened: {error}", path.display()))?;
    // A lock another launch really holds is refused after a short wait. The
    // wait covers the moment after a launch let go: a child process that was
    // forked just then (by any thread) still has a copy of the descriptor
    // until it execs, and a flock lives as long as any copy does.
    let deadline = std::time::Instant::now() + patience;
    loop {
        // SAFETY: a valid, owned descriptor; result checked.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(file);
        }
        if std::time::Instant::now() >= deadline {
            return Err(
                "this game is already starting or running through EmuWiz, or EmuWiz is \
                        still tidying up after it: try again in a moment"
                    .into(),
            );
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

/// How long a busy layout lock is retried before it counts as really held.
const LOCK_PATIENCE: std::time::Duration = std::time::Duration::from_millis(500);

fn read_manifest(dir: &Path, link: &Path) -> Result<Vec<ManagedEntry>, String> {
    let path = dir.join(MANIFEST);
    match fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Ok(metadata) if metadata.file_type().is_file() && metadata.len() < 1 << 20 => {}
        _ => return Err(format!("{} is not EmuWiz's layout record", path.display())),
    }
    let text = fs::read(&path)
        .map_err(|error| format!("{} could not be read: {error}", path.display()))?;
    let manifest: Manifest = serde_json::from_slice(&text)
        .map_err(|_| format!("{} is not EmuWiz's layout record", path.display()))?;
    if manifest.record != RECORD || manifest.link != link {
        return Err(format!(
            "{} belongs to another game; it is left as it is",
            dir.display()
        ));
    }
    Ok(manifest.entries)
}

/// The creation time (seconds) the layout's own record holds, if it has one.
fn layout_created(dir: &Path) -> Option<u64> {
    let bytes = fs::read(dir.join(MANIFEST)).ok()?;
    serde_json::from_slice::<Manifest>(&bytes).ok()?.created
}

fn write_manifest(dir: &Path, link: &Path, entries: &[ManagedEntry]) -> Result<(), String> {
    // The first staging writes the time; a later write keeps it, and a record
    // that never had one stays without (the folder's birth time is then used).
    let created = if dir.join(MANIFEST).exists() {
        layout_created(dir)
    } else {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|since| since.as_secs())
    };
    let manifest = Manifest {
        record: RECORD.into(),
        link: link.to_path_buf(),
        entries: entries.to_vec(),
        created,
    };
    let bytes = serde_json::to_vec_pretty(&manifest).expect("a plain record serialises");
    replace_file(dir, &dir.join(MANIFEST), &bytes)
}

/// Writes `bytes` to a fresh temporary file beside `path` (exclusive, 0600,
/// fsync) and renames it over `path`.
fn replace_file(dir: &Path, path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    let temp = dir.join(format!(".emuwiz-tmp-{}-{}", std::process::id(), unique()));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&temp)
        .map_err(|error| format!("{} could not be written: {error}", temp.display()))?;
    let written = file.write_all(bytes).and_then(|()| file.sync_all());
    if let Err(error) = written.and_then(|()| fs::rename(&temp, path)) {
        let _ = fs::remove_file(&temp);
        return Err(format!("{} could not be written: {error}", path.display()));
    }
    Ok(())
}

fn replace_link(dir: &Path, path: &Path, target: &Path) -> Result<(), String> {
    let temp = dir.join(format!(".emuwiz-tmp-{}-{}", std::process::id(), unique()));
    std::os::unix::fs::symlink(target, &temp)
        .map_err(|error| format!("{} could not be made: {error}", temp.display()))?;
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(format!("{} could not be made: {error}", path.display()));
    }
    Ok(())
}

fn unique() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_nanos())
}

/// Whether the object at `path` is still exactly the entry recorded: a
/// symbolic link with the recorded target text, or a regular file with the
/// recorded bytes. Never follows anything.
fn proves(path: &Path, entry: &ManagedEntry) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    match entry {
        ManagedEntry::Link { target, .. } => {
            metadata.file_type().is_symlink()
                && fs::read_link(path).is_ok_and(|text| &text == target)
        }
        ManagedEntry::Descriptor { sha256, .. } => {
            metadata.file_type().is_file()
                && metadata.len() <= MAX_DESCRIPTOR_BYTES
                && fs::File::options()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                    .open(path)
                    .and_then(|mut file| {
                        let mut bytes = Vec::new();
                        file.read_to_end(&mut bytes).map(|_| bytes)
                    })
                    .is_ok_and(|bytes| &sha256_hex(&bytes) == sha256)
        }
        ManagedEntry::Folder { .. } => metadata.file_type().is_dir(),
    }
}

/// Builds (or rebuilds in place) the game's layout. Entries this layout made
/// before are replaced atomically. Anything else is left exactly as it is,
/// and staging refuses if it sits where a member must go. A managed copy that
/// something else changed is kept aside under a new name (never deleted).
pub fn stage_linked_media(root: &Path, media: &LinkedMedia) -> Result<StagedLinkedMedia, String> {
    crate::launch::media_handoff::validate_cache_root(root).map_err(|error| error.detail)?;
    if let Some(parent) = root.parent() {
        fs::create_dir_all(parent)
            .map_err(|error| format!("{} could not be made: {error}", parent.display()))?;
    }
    real_folder(root)?;
    let key = layout_key(&media.link);
    let lock = lock_layout(root, &key)?;
    let dir = root.join(&key);
    real_folder(&dir)?;
    let previous = read_manifest(&dir, &media.link)?;
    // Every record of a name: after an interrupted rebuild with a changed
    // target, both the old and the new may be what sits on disk.
    let was_ours = |name: &Path| -> Vec<&ManagedEntry> {
        previous
            .iter()
            .filter(|entry| entry.name() == name)
            .collect()
    };

    // Written before anything is made: if EmuWiz stops partway, the record
    // already names what may exist, so the next launch (or the crash cleanup)
    // can prove those links are its own instead of refusing the game for good
    // over files it cannot tell from someone else's.
    {
        let mut planned: Vec<ManagedEntry> = Vec::new();
        let mut seen_folders = BTreeSet::new();
        for member in &media.members {
            let mut parent = PathBuf::new();
            if let Some(folder) = member.name.parent() {
                for component in folder.components() {
                    parent.push(component);
                    if seen_folders.insert(parent.clone()) {
                        planned.push(ManagedEntry::Folder {
                            name: parent.clone(),
                        });
                    }
                }
            }
        }
        for member in &media.members {
            planned.push(ManagedEntry::Link {
                name: member.name.clone(),
                target: member.real.clone(),
            });
        }
        planned.push(ManagedEntry::Descriptor {
            name: media.launch_name(),
            sha256: sha256_hex(&media.descriptor_body),
        });
        // EmuWiz may have restarted while the game kept running from this
        // very layout. The same layout is simply used again; a changed one
        // (the library link or the disc sheet changed since) would replace
        // links a running program still reads, so it is refused instead.
        // Any difference counts: an entry that is new or made differently, and
        // also an entry that is no longer planned (a disc sheet edited to name
        // fewer files drops links a running program may still read).
        let changed = planned.iter().any(|new| !previous.contains(new))
            || previous.iter().any(|old| !planned.contains(old));
        if !previous.is_empty() && changed {
            match layout_use(&dir) {
                Use::No => {}
                Use::Provably => {
                    return Err(
                        "This game's disc is still in use by a program that is running, and the \
                         game's files have changed since it started. Close the emulator, then \
                         try again; nothing was changed."
                            .into(),
                    );
                }
                Use::CannotTell => {
                    return Err(
                        "EmuWiz can't be sure that no program still uses this game's disc, and \
                         the game's files have changed since it started. Close the emulator if \
                         it is open, and any Flatpak apps started since, then try again. \
                         Nothing was changed."
                            .into(),
                    );
                }
            }
        }
        // What was recorded before stays unless this layout names it again
        // the same way. A name that is now made differently (another link
        // target, another descriptor) keeps its old record beside the new
        // one until the rebuild is done: if EmuWiz stops between, either may
        // be on disk and each is provably its own.
        let intended = intended_entries(&previous, planned);
        write_manifest(&dir, &media.link, &intended)?;
    }

    let mut entries = Vec::new();
    let mut folders = BTreeSet::new();
    for member in &media.members {
        let mut parent = PathBuf::new();
        if let Some(folder) = member.name.parent() {
            for component in folder.components() {
                parent.push(component);
                if folders.insert(parent.clone()) {
                    real_folder(&dir.join(&parent))?;
                    entries.push(ManagedEntry::Folder {
                        name: parent.clone(),
                    });
                }
            }
        }
    }
    for member in &media.members {
        let path = dir.join(&member.name);
        let entry = ManagedEntry::Link {
            name: member.name.clone(),
            target: member.real.clone(),
        };
        occupied_by_other(&path, &was_ours(&member.name))?;
        replace_link(&dir, &path, &member.real)?;
        entries.push(entry);
    }
    let launch_name = media.launch_name();
    let launch_path = dir.join(&launch_name);
    let recorded_launch = was_ours(&launch_name);
    if launch_path.exists()
        && !recorded_launch.is_empty()
        && !recorded_launch
            .iter()
            .any(|entry| proves(&launch_path, entry))
        && recorded_launch
            .iter()
            .all(|entry| matches!(entry, ManagedEntry::Descriptor { .. }))
    {
        // Changed by something else (an emulator, a person): keep it.
        let aside = dir.join(format!(
            "{}.emuwiz-kept-{}",
            launch_name.display(),
            unique()
        ));
        fs::rename(&launch_path, &aside).map_err(|error| {
            format!("{} could not be kept aside: {error}", launch_path.display())
        })?;
    } else {
        occupied_by_other(&launch_path, &recorded_launch)?;
    }
    replace_file(&dir, &launch_path, &media.descriptor_body)?;
    entries.push(ManagedEntry::Descriptor {
        name: launch_name,
        sha256: sha256_hex(&media.descriptor_body),
    });

    // Entries the previous layout made that this one does not need.
    let current: BTreeSet<&Path> = entries.iter().map(ManagedEntry::name).collect();
    let stale: Vec<ManagedEntry> = previous
        .iter()
        .filter(|entry| !current.contains(entry.name()))
        .cloned()
        .collect();
    let mut leftovers = RetireReport::default();
    remove_entries(&dir, &stale, &mut leftovers);
    write_manifest(&dir, &media.link, &entries)?;
    Ok(StagedLinkedMedia {
        dir,
        launch_path,
        media: media.clone(),
        entries,
        _lock: lock,
    })
}

/// The record written before a rebuild: the old entries the new layout does
/// not make the same way, then the new ones.
fn intended_entries(previous: &[ManagedEntry], planned: Vec<ManagedEntry>) -> Vec<ManagedEntry> {
    let mut intended: Vec<ManagedEntry> = previous
        .iter()
        .filter(|old| !planned.iter().any(|new| new == *old))
        .cloned()
        .collect();
    intended.extend(planned);
    intended
}

/// Refuses when something this layout did not make sits at `path`.
fn occupied_by_other(path: &Path, recorded: &[&ManagedEntry]) -> Result<(), String> {
    match fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("{} cannot be examined: {error}", path.display())),
        Ok(_) if recorded.iter().any(|entry| proves(path, entry)) => Ok(()),
        Ok(_) => Err(format!(
            "{} holds a file EmuWiz did not put there; it is left as it is, so this layout \
             cannot be prepared",
            path.display()
        )),
    }
}

/// Removes proved entries only: files and links first, then folders deepest
/// first (a folder that still holds anything stays).
fn remove_entries(dir: &Path, entries: &[ManagedEntry], report: &mut RetireReport) {
    let mut folders = Vec::new();
    for entry in entries {
        let path = dir.join(entry.name());
        // A name recorded twice (an interrupted rebuild): the record that
        // proves what is there decides; the other is not a complaint.
        if !proves(&path, entry)
            && entries
                .iter()
                .any(|other| other.name() == entry.name() && other != entry && proves(&path, other))
        {
            continue;
        }
        if matches!(entry, ManagedEntry::Folder { .. }) {
            folders.push(path);
            continue;
        }
        if !path.exists() && fs::symlink_metadata(&path).is_err() {
            continue;
        }
        if proves(&path, entry) {
            match fs::remove_file(&path) {
                Ok(()) => report.removed.push(path),
                Err(error) => report.kept.push((path, error.to_string())),
            }
        } else {
            report
                .kept
                .push((path, "not the entry EmuWiz made; left as it is".into()));
        }
    }
    folders.sort_by_key(|path| std::cmp::Reverse(path.components().count()));
    for folder in folders {
        if fs::symlink_metadata(&folder).is_ok_and(|m| m.file_type().is_dir()) {
            match fs::remove_dir(&folder) {
                Ok(()) => report.removed.push(folder),
                Err(_) => report
                    .kept
                    .push((folder, "still holds files EmuWiz did not make".into())),
            }
        }
    }
}

/// Immediately before spawn: every member is still the file that was bound
/// (re-opened through the same gate), the descriptor is unchanged, and every
/// layout entry is still exactly what staging made.
pub fn recheck_linked_media(staged: &StagedLinkedMedia) -> Result<(), String> {
    let media = &staged.media;
    let now = scan_links::linked_game_binding(&media.link)?;
    if now.captured_identity() != media.descriptor.binding.captured_identity() {
        return Err(format!(
            "{} changed since it was checked; try again",
            media.descriptor.real.display()
        ));
    }
    for member in &media.members {
        let folder = member.real.parent().unwrap_or(Path::new("/"));
        let roots = TrustedRoots::from_paths([folder]).with_library_links();
        let current = scan_links::game_file_target(&member.real, &roots).map_err(|refusal| {
            format!(
                "{} cannot be used: {}",
                member.real.display(),
                refusal.detail()
            )
        })?;
        if current.binding.captured_identity() != member.binding.captured_identity() {
            return Err(format!(
                "{} changed since it was checked; try again",
                member.real.display()
            ));
        }
    }
    for entry in &staged.entries {
        if !proves(&staged.dir.join(entry.name()), entry) {
            return Err(format!(
                "{} was changed after it was prepared; try again",
                staged.dir.join(entry.name()).display()
            ));
        }
    }
    Ok(())
}

/// After the emulator exits: removes the entries this layout made (proved
/// first), its record, and the folder if nothing else is in it. A save or
/// any other file stays, with the folder. Releases the per-game lock.
///
/// A layout that a program still uses (another launch of the same game began
/// while an earlier one kept running after EmuWiz had been restarted) is left
/// as it is and reported busy: a later clean-up takes it. This looks at the
/// processes, so it does not belong on a window's thread: see
/// [`retire_linked_media_in_background`].
pub fn retire_linked_media(staged: StagedLinkedMedia) -> RetireReport {
    let mut report = RetireReport::default();
    if layout_in_use(&staged.dir) {
        report.busy.push(staged.dir.clone());
        return report;
    }
    retire_dir(&staged.dir, &staged.entries, &mut report);
    report
}

/// [`retire_linked_media`] on its own thread, for the places a window polls
/// every frame. The per-game lock is held until it has finished.
pub fn retire_linked_media_in_background(staged: StagedLinkedMedia) {
    let _ = std::thread::Builder::new()
        .name("linked-layout-retire".into())
        .spawn(move || {
            let _ = retire_linked_media(staged);
        });
}

fn retire_dir(dir: &Path, entries: &[ManagedEntry], report: &mut RetireReport) {
    remove_entries(dir, entries, report);
    let still_there: Vec<ManagedEntry> = entries
        .iter()
        .filter(|entry| fs::symlink_metadata(dir.join(entry.name())).is_ok())
        .cloned()
        .collect();
    let manifest = dir.join(MANIFEST);
    if still_there.is_empty() {
        let _ = fs::remove_file(&manifest);
    }
    if fs::remove_dir(dir).is_ok() {
        report.removed.push(dir.to_path_buf());
    }
}

/// Whether a program of this user may still be using the layout folder.
/// What cannot be determined counts as "in use", never as free: a layout left
/// a while costs nothing, one taken from a running game can break it.
///
/// An open file, the working folder or the command line inside the layout
/// always counts. A process that cannot be read (a long-running agent or a
/// program with file capabilities) and any Flatpak sandbox (which may see the
/// layout under another path) count too, unless the program started before
/// the layout was first made: it cannot have been launched with it. When
/// that is doubtful, it counts.
fn layout_in_use(dir: &Path) -> bool {
    layout_use(dir) != Use::No
}

/// What the look at the processes found for one layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Use {
    /// No program uses it.
    No,
    /// A program provably uses it: it has a file open in it, its working
    /// folder in it, or its command line names it.
    Provably,
    /// Nothing proves it, but it cannot be ruled out (a program or sandbox
    /// that could not be looked into, or a scan that did not finish).
    CannotTell,
}

fn layout_use(dir: &Path) -> Use {
    layouts_use(&[dir])
        .first()
        .copied()
        .unwrap_or(Use::CannotTell)
}

/// One scan over the processes for all the given layouts together.
fn layouts_in_use(dirs: &[&Path]) -> Vec<bool> {
    layouts_use(dirs)
        .into_iter()
        .map(|u| u != Use::No)
        .collect()
}

fn layouts_use(dirs: &[&Path]) -> Vec<Use> {
    // SAFETY: a plain system call without arguments.
    let euid = unsafe { libc::geteuid() };
    let probes: Vec<LayoutProbe> = dirs.iter().map(|dir| LayoutProbe::of(dir)).collect();
    layouts_use_within(proc_root(), probes, std::process::id(), euid, SCAN_LIMIT)
}

/// How long the look at the processes may take. One stuck entry (a program
/// hung inside the kernel, a dead mount) would otherwise keep every game that
/// reaches the clean-up at "already starting or running" until EmuWiz closes.
const SCAN_LIMIT: std::time::Duration = std::time::Duration::from_secs(3);

#[cfg(test)]
/// [`layouts_in_use_in`] on its own thread, given up on after `limit`: not
/// finished in time counts as in use, like anything else that cannot be told.
///
/// A scan that was given up on keeps its thread until the stuck entry lets go.
/// While one is still out for a process folder no other is started for it
/// (each would only add a thread that waits on the same entry): the answer is
/// "in use" at once.
fn layouts_in_use_within(
    proc_root: PathBuf,
    probes: Vec<LayoutProbe>,
    own_pid: u32,
    euid: u32,
    limit: std::time::Duration,
) -> Vec<bool> {
    layouts_use_within(proc_root, probes, own_pid, euid, limit)
        .into_iter()
        .map(|u| u != Use::No)
        .collect()
}

/// [`layouts_in_use_within`], saying also whether each use is proven.
fn layouts_use_within(
    proc_root: PathBuf,
    probes: Vec<LayoutProbe>,
    own_pid: u32,
    euid: u32,
    limit: std::time::Duration,
) -> Vec<Use> {
    use std::sync::atomic::{AtomicBool, Ordering};
    /// Scans given up on, by process folder, with whether each has ended.
    static GIVEN_UP: std::sync::Mutex<Vec<(PathBuf, std::sync::Arc<AtomicBool>)>> =
        std::sync::Mutex::new(Vec::new());
    let count = probes.len();
    {
        let mut given_up = GIVEN_UP.lock().unwrap_or_else(|e| e.into_inner());
        given_up.retain(|(_, ended)| !ended.load(Ordering::Acquire));
        if given_up.iter().any(|(root, _)| *root == proc_root) {
            return vec![Use::CannotTell; count];
        }
    }
    let ended = std::sync::Arc::new(AtomicBool::new(false));
    let (sender, receiver) = std::sync::mpsc::channel();
    let spawned = std::thread::Builder::new()
        .name("linked-layout-scan".into())
        .spawn({
            let ended = std::sync::Arc::clone(&ended);
            let root = proc_root.clone();
            move || {
                let answer = layouts_use_in(&root, &probes, own_pid, euid);
                ended.store(true, Ordering::Release);
                let _ = sender.send(answer);
            }
        });
    if spawned.is_err() {
        return vec![Use::CannotTell; count];
    }
    receiver.recv_timeout(limit).unwrap_or_else(|_| {
        if !ended.load(Ordering::Acquire) {
            GIVEN_UP
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push((proc_root, ended));
        }
        vec![Use::CannotTell; count]
    })
}

/// What the scan needs to know about one layout.
struct LayoutProbe {
    /// The folder as named and as it really is (the data folder can be a link).
    names: Vec<PathBuf>,
    /// When it was first made; `None` = unknown.
    created: Option<std::time::SystemTime>,
}

impl LayoutProbe {
    fn of(dir: &Path) -> Self {
        let mut names = vec![dir.to_path_buf()];
        if let Ok(real) = fs::canonicalize(dir)
            && real != dir
        {
            names.push(real);
        }
        Self {
            names,
            created: layout_creation(dir),
        }
    }
}

/// When the layout was first made, which never moves later (the folder's own
/// change time does, with any lock, temporary file or later launch): the time
/// its record holds, else the folder's birth time. A time in the future, or
/// none, is unknown.
fn layout_creation(dir: &Path) -> Option<std::time::SystemTime> {
    let seconds = layout_created(dir).or_else(|| {
        fs::metadata(dir)
            .ok()?
            .created()
            .ok()?
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .map(|since| since.as_secs())
    })?;
    let created = std::time::UNIX_EPOCH + std::time::Duration::from_secs(seconds);
    (created <= std::time::SystemTime::now()).then_some(created)
}

#[cfg(not(test))]
fn proc_root() -> PathBuf {
    PathBuf::from("/proc")
}

// Tests do not look at the real machine's processes (any other program's
// state would make them flaky) unless a test asks to: by default a folder
// with no processes in it.
#[cfg(test)]
thread_local! {
    pub(super) static TEST_PROC_ROOT: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
fn proc_root() -> PathBuf {
    TEST_PROC_ROOT.with(|root| {
        root.borrow().clone().unwrap_or_else(|| {
            let empty =
                std::env::temp_dir().join(format!("emuwiz-empty-proc-{}", std::process::id()));
            let _ = fs::create_dir_all(&empty);
            empty
        })
    })
}

fn gone(error: &std::io::Error) -> bool {
    matches!(error.kind(), std::io::ErrorKind::NotFound)
        || error.raw_os_error() == Some(libc::ESRCH)
}

/// The user a process belongs to, from its status file (the folder itself
/// belongs to root while the program is not dumpable).
fn process_user(base: &Path) -> Result<Option<u32>, std::io::Error> {
    let status = fs::read_to_string(base.join("status"))?;
    Ok(status
        .lines()
        .find_map(|line| line.strip_prefix("Uid:"))
        .and_then(|ids| ids.split_whitespace().nth(1))
        .and_then(|id| id.parse().ok()))
}

/// Whether the process started before `created`. `None` when that cannot be
/// told (the caller then counts the process as in use).
fn started_before(
    proc_root: &Path,
    base: &Path,
    created: Option<std::time::SystemTime>,
) -> Option<bool> {
    let created = created?;
    let stat = fs::read_to_string(base.join("stat")).ok()?;
    // The command name may hold spaces and brackets: fields start after the
    // last ')'; the start time is the 22nd field overall (the 20th from there).
    let fields: Vec<&str> = stat
        .get(stat.rfind(')')? + 1..)?
        .split_whitespace()
        .collect();
    let ticks: u64 = fields.get(19)?.parse().ok()?;
    let boot: u64 = fs::read_to_string(proc_root.join("stat"))
        .ok()?
        .lines()
        .find_map(|line| line.strip_prefix("btime "))?
        .trim()
        .parse()
        .ok()?;
    // SAFETY: a plain system call with a constant argument.
    let per_second = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) }).ok()?;
    if per_second == 0 {
        return None;
    }
    let started = std::time::UNIX_EPOCH
        + std::time::Duration::from_secs(boot)
        + std::time::Duration::from_millis(ticks.saturating_mul(1000) / per_second);
    // A margin of a second: clocks and rounding must not rule a program out.
    Some(started + std::time::Duration::from_secs(1) < created)
}

#[cfg(test)]
/// [`layouts_in_use`] over the given process folder (tests give a made-up one).
fn layouts_in_use_in(
    proc_root: &Path,
    layouts: &[LayoutProbe],
    own_pid: u32,
    euid: u32,
) -> Vec<bool> {
    layouts_use_in(proc_root, layouts, own_pid, euid)
        .into_iter()
        .map(|u| u != Use::No)
        .collect()
}

/// What cannot be told is [`Use::CannotTell`] for every layout not already
/// found to be used for certain.
fn unsure(found: Vec<Use>) -> Vec<Use> {
    found
        .into_iter()
        .map(|u| {
            if u == Use::Provably {
                u
            } else {
                Use::CannotTell
            }
        })
        .collect()
}

fn layouts_use_in(proc_root: &Path, layouts: &[LayoutProbe], own_pid: u32, euid: u32) -> Vec<Use> {
    let mut in_use = vec![Use::No; layouts.len()];
    let Ok(processes) = fs::read_dir(proc_root) else {
        return unsure(in_use);
    };
    for process in processes {
        if in_use.iter().all(|used| *used == Use::Provably) {
            break;
        }
        let Ok(process) = process else {
            return unsure(in_use);
        };
        let name = process.file_name();
        let Some(pid) = name
            .to_str()
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        else {
            continue;
        };
        let base = process.path();
        match process_user(&base) {
            Ok(Some(user)) if user != euid => continue,
            Ok(Some(_)) => {}
            Ok(None) => return unsure(in_use),
            Err(error) if gone(&error) => continue,
            Err(_) => return unsure(in_use),
        }
        // What this program shows about itself.
        let mut doubtful = false;
        let mut command = Vec::new();
        match fs::read(base.join("cmdline")) {
            Ok(bytes) => command = bytes,
            Err(error) if gone(&error) => continue,
            Err(_) => doubtful = true,
        }
        let mut places: Vec<PathBuf> = Vec::new();
        match fs::read_link(base.join("cwd")) {
            Ok(cwd) => places.push(cwd),
            Err(error) if gone(&error) => continue,
            Err(_) => doubtful = true,
        }
        match fs::read_dir(base.join("fd")) {
            Ok(descriptors) => {
                for descriptor in descriptors {
                    let Ok(descriptor) = descriptor else {
                        doubtful = true;
                        break;
                    };
                    match fs::read_link(descriptor.path()) {
                        Ok(target) => places.push(target),
                        Err(error) if gone(&error) => {}
                        Err(_) => doubtful = true,
                    }
                }
            }
            Err(error) if gone(&error) => {}
            Err(_) => doubtful = true,
        }
        // A Flatpak sandbox sees the layout under its own paths, and its
        // command line says nothing about it: it has its own `/.flatpak-info`
        // as its root. Any answer but "not there" is doubtful.
        match fs::metadata(base.join("root/.flatpak-info")) {
            Ok(_) => doubtful = true,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => doubtful = true,
        }
        let own = pid.parse::<u32>() == Ok(own_pid);
        for (index, layout) in layouts.iter().enumerate() {
            if in_use[index] == Use::Provably {
                continue;
            }
            // An open file, working folder or command line inside the layout
            // always counts.
            let uses = layout.names.iter().any(|name| {
                let needle = name.as_os_str().as_bytes();
                (!own && command.windows(needle.len()).any(|part| part == needle))
                    || places.iter().any(|place| place.starts_with(name))
            });
            // A program that could not be looked into, or that is a sandbox,
            // counts unless it started before the layout was first made (it
            // cannot then have been launched with it); when that is unknown,
            // it counts.
            if uses {
                in_use[index] = Use::Provably;
            } else if doubtful && started_before(proc_root, &base, layout.created) != Some(true) {
                in_use[index] = Use::CannotTell;
            }
        }
    }
    in_use
}

/// Crash recovery: retires every layout no launch holds (by its lock), using
/// its own record. A layout without a readable record is left as it is.
pub fn retire_idle_linked_layouts(root: &Path) -> RetireReport {
    retire_idle_linked_layouts_locking(root, &mut |key, patience| {
        let waited_from = std::time::Instant::now();
        let locked = lock_layout_within(root, key, patience);
        (locked, waited_from.elapsed())
    })
}

/// How a layout's lock is asked for: the layout's key and the waiting left;
/// the answer is the lock (or the refusal) and how long it waited.
type LayoutLocking<'a> =
    dyn FnMut(&str, std::time::Duration) -> (Result<fs::File, String>, std::time::Duration) + 'a;

/// [`retire_idle_linked_layouts`] with the locking given: it is asked for each
/// layout's lock with the waiting that is left, and answers with the lock (or
/// the refusal) and how long it waited. Tests count the waits through it.
fn retire_idle_linked_layouts_locking(root: &Path, lock: &mut LayoutLocking) -> RetireReport {
    let mut report = RetireReport::default();
    let Ok(listing) = fs::read_dir(root) else {
        return report;
    };
    // One waiting budget for the whole pass: each game that is really running
    // would otherwise add its own wait to the start of the next launch.
    let mut patience = LOCK_PATIENCE;
    let mut held: Vec<(PathBuf, String, fs::File)> = Vec::new();
    for entry in listing.flatten() {
        let dir = entry.path();
        let Some(key) = dir
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) || key.len() != 16 {
            continue;
        }
        let (locked, waited) = lock(&key, patience);
        patience = patience.saturating_sub(waited);
        match locked {
            Ok(lock) => held.push((dir, key, lock)),
            Err(_) => report.busy.push(dir),
        }
    }
    // EmuWiz may have died while the game kept running: a layout that a
    // program still uses (by its command line, its folder or an open file) is
    // never taken away from it. One look at the processes for all of them.
    let dirs: Vec<&Path> = held.iter().map(|(dir, _, _)| dir.as_path()).collect();
    let used = layouts_in_use(&dirs);
    for ((dir, key, _lock), used) in held.into_iter().zip(used) {
        if used {
            report.busy.push(dir);
            continue;
        }
        let manifest = dir.join(MANIFEST);
        let Some(entries) = fs::read(&manifest)
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Manifest>(&bytes).ok())
            .filter(|manifest| manifest.record == RECORD && layout_key(&manifest.link) == key)
            .map(|manifest| manifest.entries)
        else {
            report
                .kept
                .push((dir, "no layout record EmuWiz can prove".into()));
            continue;
        };
        retire_dir(&dir, &entries, &mut report);
    }
    report
}

#[cfg(test)]
#[path = "linked_media_tests.rs"]
mod tests;
