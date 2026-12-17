//! Safe, reusable staging of one archive member (the game chosen by
//! [`crate::archive_member::resolve_member`]) into a content-addressed cache.
//!
//! * The archive is only read, through one pinned handle, and is checked
//!   again afterwards: if it changed while it was being read nothing is kept.
//! * The member is streamed to a private temporary file inside the cache
//!   while its SHA-1 is computed, bounded by a size limit, cancellable, with
//!   progress. It is kept only once complete (and equal to the catalogue's
//!   hash when there is one), under its own hash, so the same game from any
//!   archive, or the same archive again, is extracted once.
//! * A cached file is re-read and re-hashed before it is trusted, so a
//!   damaged or tampered cache entry heals itself instead of being played.
//! * The cache is bounded ([`trim_cache`]) and only ever removes folders
//!   this module made.
//!
//! Covers ZIP, TAR, GZ, 7z and RAR. 7z goes through the hardened
//! `SevenZArchiveSource::stream_member` (preflight and size, ratio and
//! cumulative limits already applied) and RAR through the pinned-fd 7-Zip
//! reader (`RarSession::read_member_to`); both write only into the private
//! cache, never beside the archive.

use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use sha1::{Digest, Sha1};
use sha2::Sha256;

use crate::archive_member::{Confidence, Format, MemberKey, ResolvedMember, safe_member_name};
use crate::game_identity::{StableFileMetadata, open_read_only_regular, still_same_file};
use crate::safe_read::TrustedRoots;

/// Marks a folder as this module's cache. [`trim_cache`] refuses any other.
pub const CACHE_MARKER: &str = ".emuwiz-member-cache";
const CHUNK: usize = 256 * 1024;

/// What to stage.
pub struct StageRequest<'a> {
    pub archive: &'a Path,
    /// The listing's format ([`crate::archive_member::MemberListing::format`]).
    pub format: Format,
    pub member: &'a ResolvedMember,
    /// The catalogue's SHA-1 for this member (lower-case hex), when it has
    /// one. A member that does not match it is refused.
    pub expected_sha1: Option<&'a str>,
    /// The cache folder (made if absent).
    pub cache_dir: &'a Path,
    /// The largest member that is extracted.
    pub max_member_bytes: u64,
    /// The cache is trimmed to this size after a successful staging.
    pub max_cache_bytes: u64,
}

/// A member ready to be played from, read-only.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedMember {
    pub path: PathBuf,
    pub size: u64,
    pub sha1: String,
    /// [`Confidence::HashVerified`] when the member's own hash was read and
    /// equals the catalogue's; otherwise what the resolver said.
    pub confidence: Confidence,
    /// The key with the member's hash filled in.
    pub key: MemberKey,
    /// Served from the cache: nothing was unpacked.
    pub from_cache: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StageError {
    /// Not an archive: the game file itself is the thing to play.
    NotAnArchive,
    /// Refused for safety, with the reason.
    Refused(String),
    /// The member is not the catalogue's file.
    HashMismatch {
        expected: String,
        found: String,
    },
    TooLarge {
        size: u64,
        limit: u64,
    },
    Unreadable(String),
    Cancelled,
}

impl StageError {
    /// A sentence for the person, with the next step.
    pub fn explain(&self) -> String {
        match self {
            Self::NotAnArchive => {
                "This game is a plain file, so there is nothing to unpack.".into()
            }
            Self::Refused(why) => {
                format!("This game could not be opened safely from its archive: {why}.")
            }
            Self::HashMismatch { .. } => {
                "The file inside the archive is not the exact version this game was checked as, \
                 so it was not used."
                    .into()
            }
            Self::TooLarge { size, limit } => format!(
                "The game inside the archive is {} MB, more than the {} MB EmuWiz will unpack.",
                size / 1_000_000,
                limit / 1_000_000
            ),
            Self::Unreadable(why) => format!(
                "The archive could not be read ({why}). It may be damaged or still being copied."
            ),
            Self::Cancelled => "Cancelled.".into(),
        }
    }
}

fn unreadable(error: impl std::fmt::Display) -> StageError {
    StageError::Unreadable(error.to_string())
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    bytes
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn valid_sha1(text: &str) -> bool {
    text.len() == 40 && text.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Stages the member as `request` says. `progress` is told bytes done of bytes
/// expected (when the format records the size).
pub fn stage_member(
    request: &StageRequest<'_>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<StagedMember, StageError> {
    match request.format {
        Format::Loose => return Err(StageError::NotAnArchive),
        Format::Zip | Format::Tar | Format::Gzip | Format::SevenZip | Format::Rar => {}
    }
    let member = &request.member.member;
    if member.is_dir || member.is_link || member.encrypted || !safe_member_name(&member.name) {
        return Err(StageError::Refused("the member is not a plain file".into()));
    }
    let file_name = member.file_name().to_string();
    if let Some(expected) = request.expected_sha1
        && !valid_sha1(expected)
    {
        return Err(StageError::Refused(
            "the catalogue hash is malformed".into(),
        ));
    }
    if let Some(size) = member.size
        && size > request.max_member_bytes
    {
        return Err(StageError::TooLarge {
            size,
            limit: request.max_member_bytes,
        });
    }

    let trusted = TrustedRoots::none();
    let mut archive =
        open_read_only_regular(request.archive, &trusted).map_err(StageError::Unreadable)?;
    let before = StableFileMetadata::from_file(&archive).map_err(unreadable)?;
    prepare_cache(request.cache_dir)?;

    // Known by the catalogue, or remembered from an earlier staging of this
    // very archive and member.
    let lookup = lookup_path(request.cache_dir, &before, request);
    let candidate = request
        .expected_sha1
        .map(str::to_string)
        .or_else(|| read_lookup(&lookup));
    if let Some(sha1) = candidate.as_deref().filter(|sha1| valid_sha1(sha1))
        && let Some(staged) = cached(request, sha1, &file_name, cancel, progress)?
    {
        return Ok(staged);
    }

    // Unpack to a private file inside the cache, hashing as it goes.
    let temp_dir = request.cache_dir.join("tmp");
    std::fs::create_dir_all(&temp_dir).map_err(unreadable)?;
    let mut temp = tempfile::Builder::new()
        .prefix("member-")
        .tempfile_in(&temp_dir)
        .map_err(unreadable)?;
    let (size, sha1) = unpack(request, &mut archive, temp.as_file_mut(), cancel, progress)?;
    if !still_same_file(request.archive, &trusted, &before) {
        return Err(StageError::Refused(
            "the archive changed while it was being read".into(),
        ));
    }
    if let Some(expected) = request.expected_sha1
        && expected != sha1
    {
        return Err(StageError::HashMismatch {
            expected: expected.to_string(),
            found: sha1,
        });
    }
    temp.as_file().sync_all().map_err(unreadable)?;
    let folder = content_folder(request.cache_dir, &sha1);
    std::fs::create_dir_all(&folder).map_err(unreadable)?;
    let path = folder.join(&file_name);
    set_read_only(temp.path())?;
    temp.persist(&path)
        .map_err(|error| unreadable(error.error))?;
    write_lookup(&lookup, &sha1);
    let _ = trim_cache(request.cache_dir, request.max_cache_bytes);
    Ok(finish(request, path, size, sha1, false))
}

fn finish(
    request: &StageRequest<'_>,
    path: PathBuf,
    size: u64,
    sha1: String,
    from_cache: bool,
) -> StagedMember {
    let confidence = if request.expected_sha1 == Some(sha1.as_str()) {
        Confidence::HashVerified
    } else {
        request.member.confidence
    };
    StagedMember {
        key: MemberKey {
            sha1: Some(sha1.clone()),
            ..request.member.key.clone()
        },
        path,
        size,
        sha1,
        confidence,
        from_cache,
    }
}

/// The cached copy for `sha1`, if it is there and still hashes to `sha1`.
fn cached(
    request: &StageRequest<'_>,
    sha1: &str,
    file_name: &str,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<Option<StagedMember>, StageError> {
    let path = content_folder(request.cache_dir, sha1).join(file_name);
    let Ok(metadata) = std::fs::symlink_metadata(&path) else {
        return Ok(None);
    };
    if !metadata.is_file() {
        return Ok(None);
    }
    let Ok(mut file) = File::open(&path) else {
        return Ok(None);
    };
    let mut digest = Sha1::new();
    let mut buffer = vec![0_u8; CHUNK];
    let mut done = 0_u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(StageError::Cancelled);
        }
        let count = match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return Ok(None),
        };
        digest.update(&buffer[..count]);
        done += count as u64;
        progress(done, Some(metadata.len()));
    }
    // A cached copy that no longer hashes to its name is not trusted.
    if hex(digest.finalize()) != sha1 || done != metadata.len() {
        return Ok(None);
    }
    Ok(Some(finish(request, path, done, sha1.to_string(), true)))
}

fn unpack(
    request: &StageRequest<'_>,
    archive: &mut File,
    out: &mut File,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(u64, String), StageError> {
    let member = &request.member.member;
    let limit = request.max_member_bytes;
    let declared = member.size;
    match request.format {
        Format::Zip => {
            let mut zip =
                crate::zip_open::open_zip_for_use(archive.try_clone().map_err(unreadable)?)
                    .map_err(unreadable)?;
            let entry = zip.by_index(member.index).map_err(unreadable)?;
            let name = crate::zip_member_name::owned(entry.name()).map_err(unreadable)?;
            if name != member.name {
                return Err(StageError::Refused(
                    "the archive changed since it was listed".into(),
                ));
            }
            copy_stream(entry, out, limit, declared, cancel, progress)
        }
        Format::Gzip => {
            archive.rewind().map_err(unreadable)?;
            let decoder = flate2::read::GzDecoder::new(archive.try_clone().map_err(unreadable)?);
            copy_stream(decoder, out, limit, declared, cancel, progress)
        }
        Format::Tar => {
            archive.rewind().map_err(unreadable)?;
            let mut tar = tar::Archive::new(archive.try_clone().map_err(unreadable)?);
            for (index, entry) in tar.entries().map_err(unreadable)?.enumerate() {
                if index != member.index {
                    continue;
                }
                let entry = entry.map_err(unreadable)?;
                let name = entry
                    .path()
                    .map_err(unreadable)?
                    .to_string_lossy()
                    .into_owned();
                if name != member.name || !entry.header().entry_type().is_file() {
                    return Err(StageError::Refused(
                        "the archive changed since it was listed".into(),
                    ));
                }
                return copy_stream(entry, out, limit, declared, cancel, progress);
            }
            Err(StageError::Refused("the member is no longer there".into()))
        }
        Format::SevenZip => unpack_sevenz(request, out, cancel, progress),
        Format::Rar => unpack_rar(request, out, cancel, progress),
        Format::Loose => unreachable!("handled by the caller"),
    }
}

/// How long one RAR member may take through the external 7-Zip.
const RAR_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// Writes what an archive reader hands over to the private file, hashing it.
struct Collector<'a> {
    out: &'a mut File,
    digest: Sha1,
    done: u64,
    declared: Option<u64>,
    progress: &'a mut dyn FnMut(u64, Option<u64>),
}

impl Collector<'_> {
    fn push(&mut self, chunk: &[u8]) -> io::Result<()> {
        self.digest.update(chunk);
        self.out.write_all(chunk)?;
        self.done += chunk.len() as u64;
        (self.progress)(self.done, self.declared);
        Ok(())
    }

    fn finish(self) -> Result<(u64, String), StageError> {
        if let Some(declared) = self.declared
            && self.done != declared
        {
            return Err(StageError::Refused(format!(
                "the member is {} bytes but the archive says {declared}",
                self.done
            )));
        }
        Ok((self.done, hex(self.digest.finalize())))
    }
}

fn unpack_sevenz(
    request: &StageRequest<'_>,
    out: &mut File,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(u64, String), StageError> {
    use crate::dat::archive::hash::MemberStreamError;
    use crate::dat::archive::limits::ArchiveLimits;
    use crate::dat::archive::sevenz::SevenZArchiveSource;

    let member = &request.member.member;
    let parent = request
        .archive
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .ok_or_else(|| StageError::Unreadable("the archive's folder cannot be read".into()))?;
    let trusted = TrustedRoots::from_paths([parent]);
    let mut source =
        SevenZArchiveSource::open(request.archive, &trusted, ArchiveLimits::default(), cancel)
            .map_err(|error| StageError::Unreadable(plain_7z_error(&error)))?;
    // The listing and this read must be of the same member.
    let listed = source
        .member_metadata()
        .nth(member.index)
        .map(|(name, size)| (name.to_string(), size));
    if listed
        .as_ref()
        .map(|(name, size)| (name.as_str(), Some(*size)))
        != Some((member.name.as_str(), member.size))
    {
        return Err(StageError::Refused(
            "the archive changed since it was listed".into(),
        ));
    }
    let mut collector = Collector {
        out,
        digest: Sha1::new(),
        done: 0,
        declared: member.size,
        progress,
    };
    source
        .stream_member(
            member.index,
            request.max_member_bytes,
            cancel,
            &mut |chunk| collector.push(chunk),
        )
        .map_err(|error| match error {
            MemberStreamError::Cancelled => StageError::Cancelled,
            MemberStreamError::TooLarge { limit } => StageError::TooLarge {
                size: member.size.unwrap_or(limit),
                limit,
            },
            MemberStreamError::Io(_) => {
                StageError::Unreadable("the 7z archive could not be read while unpacking".into())
            }
        })?;
    collector.finish()
}

/// A sentence for a 7z failure (the detail is not shown to the person).
pub(crate) fn plain_7z_error(error: &crate::dat::archive::ArchiveMemberSourceError) -> String {
    use crate::dat::archive::ArchiveMemberSourceError as E;
    match error {
        E::Encrypted => "the 7z archive is password-protected",
        E::Corrupt { .. } => "the 7z archive looks damaged",
        E::RefusedLimits {
            reason: "compression ratio",
        } => {
            "the 7z archive's file list is compressed far more than normal, so EmuWiz will \
              not open it safely; extracting it once with 7-Zip works"
        }
        E::RefusedLimits { .. } | E::Unsupported { .. } => {
            "the 7z archive is larger or more complex than EmuWiz opens safely"
        }
        _ => "the 7z archive could not be read",
    }
    .to_string()
}

/// A sentence for a RAR failure; the technical detail goes to the debug log.
pub(crate) fn plain_rar_error(error: &crate::dat::archive::rar::RarError) -> String {
    use crate::dat::archive::rar::RarError as E;
    log::debug!("RAR failure: {error:?}");
    match error {
        E::EncryptedArchive => "the RAR archive is password-protected",
        E::InvalidSignature
        | E::CorruptArchive { .. }
        | E::HashMismatch
        | E::SizeMismatch { .. } => "the RAR archive looks damaged",
        E::Timeout => "reading the RAR archive took too long",
        E::SelectionChanged => "the archive changed since it was listed",
        E::UnsupportedArchive { .. } => "EmuWiz cannot open this kind of RAR archive yet",
        _ => "the RAR archive could not be read",
    }
    .to_string()
}

fn unpack_rar(
    request: &StageRequest<'_>,
    out: &mut File,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(u64, String), StageError> {
    use crate::dat::archive::rar::{RarError, RarProvider};

    let member = &request.member.member;
    let provider = RarProvider::discover(RAR_TIMEOUT).map_err(|_| {
        StageError::Unreadable("opening a RAR archive needs 7-Zip to be installed".into())
    })?;
    let session = provider
        .open(request.archive, RAR_TIMEOUT)
        .map_err(|error| StageError::Unreadable(plain_rar_error(&error)))?;
    let listed = session.members.get(member.index);
    if listed.map(|listed| (listed.path.replace('\\', "/"), Some(listed.size)))
        != Some((member.name.clone(), member.size))
    {
        return Err(StageError::Refused(
            "the archive changed since it was listed".into(),
        ));
    }
    let mut collector = Collector {
        out,
        digest: Sha1::new(),
        done: 0,
        declared: member.size,
        progress,
    };
    let mut cancelled = false;
    let result = session.read_member_to(
        member.index,
        request.max_member_bytes,
        RAR_TIMEOUT,
        &mut |chunk| {
            if cancel.load(Ordering::Relaxed) {
                cancelled = true;
                return Err("cancelled".to_string());
            }
            collector.push(chunk).map_err(|error| error.to_string())
        },
    );
    if cancelled {
        return Err(StageError::Cancelled);
    }
    match result {
        Ok(_) => {}
        Err(RarError::MemberTooLarge { declared, limit }) => {
            return Err(StageError::TooLarge {
                size: declared,
                limit,
            });
        }
        Err(RarError::OutputLimitExceeded { limit }) => {
            return Err(StageError::TooLarge {
                size: limit.saturating_add(1),
                limit,
            });
        }
        Err(error) => return Err(StageError::Unreadable(plain_rar_error(&error))),
    }
    collector.finish()
}

/// Copies at most `limit` bytes, hashing them; the result must be exactly
/// `declared` bytes when the archive says how many.
fn copy_stream(
    reader: impl Read,
    out: &mut File,
    limit: u64,
    declared: Option<u64>,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64, Option<u64>),
) -> Result<(u64, String), StageError> {
    let mut reader = reader.take(limit.saturating_add(1));
    let mut digest = Sha1::new();
    let mut buffer = vec![0_u8; CHUNK];
    let mut done = 0_u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(StageError::Cancelled);
        }
        let count = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(unreadable(error)),
        };
        done += count as u64;
        if done > limit {
            return Err(StageError::TooLarge { size: done, limit });
        }
        digest.update(&buffer[..count]);
        out.write_all(&buffer[..count]).map_err(unreadable)?;
        progress(done, declared);
    }
    if let Some(declared) = declared
        && done != declared
    {
        return Err(StageError::Refused(format!(
            "the member is {done} bytes but the archive says {declared}"
        )));
    }
    Ok((done, hex(digest.finalize())))
}

fn prepare_cache(cache: &Path) -> Result<(), StageError> {
    std::fs::create_dir_all(cache).map_err(unreadable)?;
    let marker = cache.join(CACHE_MARKER);
    if !marker.exists() {
        std::fs::write(&marker, b"EmuWiz archive member cache. Safe to delete.\n")
            .map_err(unreadable)?;
    }
    Ok(())
}

fn content_folder(cache: &Path, sha1: &str) -> PathBuf {
    cache.join("content").join(&sha1[..2]).join(sha1)
}

fn lookup_path(cache: &Path, archive: &StableFileMetadata, request: &StageRequest<'_>) -> PathBuf {
    let member = &request.member.member;
    let mut digest = Sha256::new();
    digest.update(format!(
        "{archive:?}|{}|{}|{:?}",
        member.index, member.name, member.crc32
    ));
    cache.join("lookup").join(hex(digest.finalize()))
}

fn read_lookup(path: &Path) -> Option<String> {
    let text = std::fs::read_to_string(path).ok()?;
    let text = text.trim();
    valid_sha1(text).then(|| text.to_string())
}

fn write_lookup(path: &Path, sha1: &str) {
    if let Some(parent) = path.parent()
        && std::fs::create_dir_all(parent).is_ok()
    {
        let _ = std::fs::write(path, sha1);
    }
}

fn set_read_only(path: &Path) -> Result<(), StageError> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o444)).map_err(unreadable)
}

/// Removes the oldest unpacked games until the cache is at most `max_bytes`.
/// Only a folder with [`CACHE_MARKER`] is touched, and only inside its own
/// `content`, `lookup` and `tmp` folders. Returns the bytes freed.
pub fn trim_cache(cache: &Path, max_bytes: u64) -> io::Result<u64> {
    if !cache.join(CACHE_MARKER).is_file() {
        return Ok(0);
    }
    let mut entries: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    let content = cache.join("content");
    let Ok(prefixes) = std::fs::read_dir(&content) else {
        return Ok(0);
    };
    for prefix in prefixes.flatten() {
        let Ok(games) = std::fs::read_dir(prefix.path()) else {
            continue;
        };
        for game in games.flatten() {
            let path = game.path();
            let (mut size, mut newest) = (0_u64, std::time::SystemTime::UNIX_EPOCH);
            if let Ok(files) = std::fs::read_dir(&path) {
                for file in files.flatten() {
                    if let Ok(meta) = file.metadata() {
                        size += meta.len();
                        newest = newest.max(meta.modified().unwrap_or(newest));
                    }
                }
            }
            entries.push((newest, size, path));
        }
    }
    let total: u64 = entries.iter().map(|(_, size, _)| *size).sum();
    if total <= max_bytes {
        return Ok(0);
    }
    entries.sort();
    let (mut freed, mut left) = (0_u64, total);
    for (_, size, path) in entries {
        if left <= max_bytes {
            break;
        }
        // Folders were made by this module, files in them made read-only.
        if let Ok(files) = std::fs::read_dir(&path) {
            for file in files.flatten() {
                let _ = std::fs::remove_file(file.path());
            }
        }
        if std::fs::remove_dir(&path).is_ok() {
            freed += size;
            left -= size;
        }
    }
    Ok(freed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive_member::{ResolveRequest, list_game_source, list_members, resolve_member};

    fn sha1_of(bytes: &[u8]) -> String {
        hex(Sha1::digest(bytes))
    }

    fn zip_with(dir: &Path, files: &[(&str, &[u8])]) -> PathBuf {
        let path = dir.join("games.zip");
        let mut writer = zip::ZipWriter::new(File::create(&path).unwrap());
        for (name, bytes) in files {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
        path
    }

    struct Staged<'a> {
        archive: &'a Path,
        cache: &'a Path,
        expected: Option<&'a str>,
        limit: u64,
        cache_cap: u64,
    }

    fn stage(spec: &Staged<'_>) -> Result<StagedMember, StageError> {
        let listing = list_game_source(spec.archive, &AtomicBool::new(false)).unwrap();
        let resolved = resolve_member(
            &listing,
            &ResolveRequest {
                platform: "SNES",
                title: None,
                catalogue: None,
                archive_id: Some(3),
            },
        )
        .unwrap();
        stage_member(
            &StageRequest {
                archive: spec.archive,
                format: listing.format,
                member: &resolved,
                expected_sha1: spec.expected,
                cache_dir: spec.cache,
                max_member_bytes: spec.limit,
                max_cache_bytes: spec.cache_cap,
            },
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
    }

    fn spec<'a>(archive: &'a Path, cache: &'a Path) -> Staged<'a> {
        Staged {
            archive,
            cache,
            expected: None,
            limit: 1 << 20,
            cache_cap: 1 << 30,
        }
    }

    #[test]
    fn a_zip_member_is_unpacked_once_and_served_from_the_cache_after() {
        let folder = tempfile::tempdir().unwrap();
        let zip = zip_with(folder.path(), &[("Game.sfc", b"the game bytes")]);
        let cache = folder.path().join("cache");
        let first = stage(&spec(&zip, &cache)).unwrap();
        assert!(!first.from_cache);
        assert_eq!(std::fs::read(&first.path).unwrap(), b"the game bytes");
        assert_eq!(first.sha1, sha1_of(b"the game bytes"));
        assert_eq!(first.key.sha1.as_deref(), Some(first.sha1.as_str()));
        assert_eq!(first.key.archive_id, Some(3));
        let second = stage(&spec(&zip, &cache)).unwrap();
        assert!(
            second.from_cache,
            "the same archive and member is not unpacked twice"
        );
        assert_eq!(second.path, first.path);
        // The original archive was only read.
        assert!(zip.is_file());
    }

    #[test]
    fn the_same_game_from_another_archive_shares_one_cached_copy() {
        let folder = tempfile::tempdir().unwrap();
        let one = zip_with(folder.path(), &[("Game.sfc", b"shared bytes")]);
        let two_dir = folder.path().join("other");
        std::fs::create_dir(&two_dir).unwrap();
        let two = zip_with(
            &two_dir,
            &[("Game.sfc", b"shared bytes"), ("notes.txt", b"x")],
        );
        let cache = folder.path().join("cache");
        let hash = sha1_of(b"shared bytes");
        let mut first = spec(&one, &cache);
        first.expected = Some(&hash);
        let a = stage(&first).unwrap();
        let mut second = spec(&two, &cache);
        second.expected = Some(&hash);
        let b = stage(&second).unwrap();
        assert_eq!(a.path, b.path);
        assert!(b.from_cache);
        assert_eq!(b.confidence, Confidence::HashVerified);
    }

    #[test]
    fn a_member_that_is_not_the_catalogues_file_is_refused_and_leaves_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let zip = zip_with(folder.path(), &[("Game.sfc", b"a different dump")]);
        let cache = folder.path().join("cache");
        let wanted = sha1_of(b"the dump the catalogue knows");
        let mut request = spec(&zip, &cache);
        request.expected = Some(&wanted);
        let error = stage(&request).unwrap_err();
        assert!(matches!(error, StageError::HashMismatch { .. }));
        assert_nothing_kept(&cache);
    }

    #[test]
    fn a_member_over_the_limit_is_refused_before_it_is_unpacked() {
        let folder = tempfile::tempdir().unwrap();
        let zip = zip_with(folder.path(), &[("Game.sfc", &[7_u8; 4096])]);
        let cache = folder.path().join("cache");
        let mut request = spec(&zip, &cache);
        request.limit = 1024;
        assert!(matches!(
            stage(&request),
            Err(StageError::TooLarge {
                size: 4096,
                limit: 1024
            })
        ));
    }

    #[test]
    fn a_damaged_cache_entry_is_not_trusted_and_heals() {
        let folder = tempfile::tempdir().unwrap();
        let zip = zip_with(folder.path(), &[("Game.sfc", b"good bytes")]);
        let cache = folder.path().join("cache");
        let first = stage(&spec(&zip, &cache)).unwrap();
        let mut permissions = std::fs::metadata(&first.path).unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o644);
        std::fs::set_permissions(&first.path, permissions).unwrap();
        std::fs::write(&first.path, b"tampered!!").unwrap();
        let again = stage(&spec(&zip, &cache)).unwrap();
        assert!(!again.from_cache, "the damaged copy was not served");
        assert_eq!(std::fs::read(&again.path).unwrap(), b"good bytes");
    }

    #[test]
    fn a_cancel_stops_unpacking_and_keeps_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let zip = zip_with(folder.path(), &[("Game.sfc", &[1_u8; 4096])]);
        let cache = folder.path().join("cache");
        let listing = list_game_source(&zip, &AtomicBool::new(false)).unwrap();
        let resolved = resolve_member(
            &listing,
            &ResolveRequest {
                platform: "SNES",
                title: None,
                catalogue: None,
                archive_id: None,
            },
        )
        .unwrap();
        let result = stage_member(
            &StageRequest {
                archive: &zip,
                format: listing.format,
                member: &resolved,
                expected_sha1: None,
                cache_dir: &cache,
                max_member_bytes: 1 << 20,
                max_cache_bytes: 1 << 30,
            },
            &AtomicBool::new(true),
            &mut |_, _| {},
        );
        assert_eq!(result, Err(StageError::Cancelled));
        assert_nothing_kept(&cache);
    }

    #[test]
    fn progress_reports_bytes_done_of_the_declared_size() {
        let folder = tempfile::tempdir().unwrap();
        let zip = zip_with(folder.path(), &[("Game.sfc", &[9_u8; 1000])]);
        let cache = folder.path().join("cache");
        let listing = list_game_source(&zip, &AtomicBool::new(false)).unwrap();
        let resolved = resolve_member(
            &listing,
            &ResolveRequest {
                platform: "SNES",
                title: None,
                catalogue: None,
                archive_id: None,
            },
        )
        .unwrap();
        let mut seen = Vec::new();
        stage_member(
            &StageRequest {
                archive: &zip,
                format: listing.format,
                member: &resolved,
                expected_sha1: None,
                cache_dir: &cache,
                max_member_bytes: 1 << 20,
                max_cache_bytes: 1 << 30,
            },
            &AtomicBool::new(false),
            &mut |done, total| seen.push((done, total)),
        )
        .unwrap();
        assert_eq!(seen.last(), Some(&(1000, Some(1000))));
    }

    #[test]
    fn tar_and_gz_members_are_unpacked_too() {
        let folder = tempfile::tempdir().unwrap();
        let tar_path = folder.path().join("set.tar");
        let mut builder = tar::Builder::new(File::create(&tar_path).unwrap());
        let mut header = tar::Header::new_gnu();
        header.set_size(5);
        header.set_cksum();
        builder
            .append_data(&mut header, "dir/Game.sfc", &b"tar!!"[..])
            .unwrap();
        builder.finish().unwrap();
        drop(builder);
        let cache = folder.path().join("cache");
        let staged = stage(&spec(&tar_path, &cache)).unwrap();
        assert_eq!(std::fs::read(&staged.path).unwrap(), b"tar!!");
        assert!(staged.path.ends_with("Game.sfc"));

        let gz = folder.path().join("Other.sfc.gz");
        let mut writer =
            flate2::write::GzEncoder::new(File::create(&gz).unwrap(), flate2::Compression::fast());
        writer.write_all(b"gz!!!").unwrap();
        writer.finish().unwrap();
        let staged = stage(&spec(&gz, &cache)).unwrap();
        assert_eq!(std::fs::read(&staged.path).unwrap(), b"gz!!!");
    }

    #[test]
    fn a_loose_file_is_not_unpacked() {
        let folder = tempfile::tempdir().unwrap();
        let plain = folder.path().join("Game.sfc");
        std::fs::write(&plain, b"plain").unwrap();
        let cache = folder.path().join("cache");
        assert_eq!(
            stage(&spec(&plain, &cache)).unwrap_err(),
            StageError::NotAnArchive
        );
    }

    /// Nothing from a refused or stopped staging may stay in the cache: not a
    /// finished file, not a half-written temporary one.
    fn assert_nothing_kept(cache: &Path) {
        for folder in ["content", "tmp"] {
            let path = cache.join(folder);
            if !path.exists() {
                continue;
            }
            let left: Vec<_> = std::fs::read_dir(&path)
                .unwrap()
                .flatten()
                .map(|entry| entry.path())
                .collect();
            assert!(left.is_empty(), "{folder} still holds {left:?}");
        }
    }

    /// Bytes that do not compress, so a fixture is not mistaken for a bomb.
    fn noise(len: usize) -> Vec<u8> {
        let mut state = 0x2545_F491_4F6C_DD1D_u64;
        (0..len)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                (state >> 24) as u8
            })
            .collect()
    }

    fn sevenz_with(dir: &Path, files: &[(&str, &[u8])]) -> PathBuf {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
        let path = dir.join("games.7z");
        let mut writer = ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
        for (name, bytes) in files {
            let mut entry = ArchiveEntry::new_file(name);
            entry.size = bytes.len() as u64;
            writer
                .push_archive_entry(entry, Some(std::io::Cursor::new(*bytes)))
                .unwrap();
        }
        writer.finish().unwrap();
        path
    }

    #[test]
    fn a_7z_member_is_unpacked_after_the_members_before_it_and_cached() {
        let folder = tempfile::tempdir().unwrap();
        // A real 7-Zip archive: the readme comes before the game, solid.
        let Some(archive) = real_7zip(folder.path(), false) else {
            return; // NOT RUN, announced and explicitly allowed
        };
        let before = std::fs::read(&archive).unwrap();
        let cache = folder.path().join("cache");
        let first = stage(&spec(&archive, &cache)).unwrap();
        assert_eq!(std::fs::read(&first.path).unwrap(), noise(40_000));
        assert!(!first.from_cache);
        assert!(first.path.starts_with(&cache));
        let second = stage(&spec(&archive, &cache)).unwrap();
        assert!(second.from_cache);
        assert_eq!(second.sha1, first.sha1);
        assert_eq!(
            std::fs::read(&archive).unwrap(),
            before,
            "the archive is only read"
        );
    }

    #[test]
    fn a_7z_member_with_the_wrong_catalogue_hash_is_refused_and_leaves_nothing() {
        let folder = tempfile::tempdir().unwrap();
        let archive = sevenz_with(folder.path(), &[("Game.sfc", b"seven zip game")]);
        let cache = folder.path().join("cache");
        let wanted = "0".repeat(40);
        let mut request = spec(&archive, &cache);
        request.expected = Some(&wanted);
        assert!(matches!(
            stage(&request).unwrap_err(),
            StageError::HashMismatch { .. }
        ));
        assert_nothing_kept(&cache);
    }

    #[test]
    fn a_7z_member_over_the_limit_is_refused_before_it_is_decoded() {
        let folder = tempfile::tempdir().unwrap();
        let archive = sevenz_with(folder.path(), &[("Game.sfc", &noise(50_000))]);
        let cache = folder.path().join("cache");
        let mut request = spec(&archive, &cache);
        request.limit = 1_000;
        assert!(matches!(
            stage(&request).unwrap_err(),
            StageError::TooLarge { .. }
        ));
        assert_nothing_kept(&cache);
    }

    /// Makes a 7z with the real 7-Zip. When 7-Zip is not installed this FAILS
    /// (a skipped test would read as a pass); set `EMUWIZ_ALLOW_NO_7ZIP=1` to
    /// accept that on a machine without it, which prints a NOT RUN marker and
    /// returns `None`.
    fn real_7zip(dir: &Path, header_compression: bool) -> Option<PathBuf> {
        let tool = ["7z", "7zz", "7za"].into_iter().find(|tool| {
            std::process::Command::new(tool)
                .arg("i")
                .output()
                .is_ok_and(|output| output.status.success())
        });
        let Some(tool) = tool else {
            assert!(
                std::env::var_os("EMUWIZ_ALLOW_NO_7ZIP").is_some(),
                "7-Zip is not installed, so the real-7z tests cannot run; install it or set \
                 EMUWIZ_ALLOW_NO_7ZIP=1 to accept NOT RUN"
            );
            eprintln!("NOT RUN: real 7-Zip tests (7-Zip is not installed)");
            return None;
        };
        std::fs::write(dir.join("Game.sfc"), noise(40_000)).unwrap();
        std::fs::write(dir.join("readme.txt"), noise(3_000)).unwrap();
        let archive = dir.join(if header_compression {
            "hc.7z"
        } else {
            "nohc.7z"
        });
        let status = std::process::Command::new(tool)
            .current_dir(dir)
            .args([
                "a",
                "-bd",
                if header_compression {
                    "-mhc=on"
                } else {
                    "-mhc=off"
                },
            ])
            .arg(&archive)
            .args(["Game.sfc", "readme.txt"])
            .output()
            .ok()?
            .status;
        status.success().then_some(archive)
    }

    #[test]
    fn a_real_7zip_archive_with_the_default_header_compression_is_unpacked() {
        let folder = tempfile::tempdir().unwrap();
        let Some(archive) = real_7zip(folder.path(), true) else {
            return; // NOT RUN, announced and explicitly allowed
        };
        // 7-Zip's default compressed header is decoded under hard caps.
        let listing = list_members(&archive, &AtomicBool::new(false)).unwrap();
        assert_eq!(listing.format, Format::SevenZip);
        let index = listing
            .members
            .iter()
            .position(|member| member.name.ends_with(".sfc") || member.name.ends_with(".bin"))
            .unwrap_or(0);
        let cache = folder.path().join("cache");
        let staged = stage_forced(&archive, &listing, index, &cache).unwrap();
        assert_eq!(std::fs::metadata(&staged.path).unwrap().len(), staged.size);
    }

    /// A genuine RAR 5 archive made by real RAR tools (libarchive's test
    /// suite), tracked in the repository. Only ever read.
    fn rar_fixture(name: &str) -> PathBuf {
        PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/fixtures/rar")).join(name)
    }

    /// The member a real game list would not choose by name: forced by index.
    fn forced_member(
        listing: &crate::archive_member::MemberListing,
        index: usize,
    ) -> ResolvedMember {
        ResolvedMember {
            member: listing.members[index].clone(),
            confidence: Confidence::OnlyCandidate,
            companions: Vec::new(),
            disagrees_with_catalogue: false,
            key: MemberKey {
                archive_id: None,
                member_name: listing.members[index].name.clone(),
                sha1: None,
            },
        }
    }

    fn stage_forced(
        archive: &Path,
        listing: &crate::archive_member::MemberListing,
        index: usize,
        cache: &Path,
    ) -> Result<StagedMember, StageError> {
        stage_member(
            &StageRequest {
                archive,
                format: listing.format,
                member: &forced_member(listing, index),
                expected_sha1: None,
                cache_dir: cache,
                max_member_bytes: 1 << 20,
                max_cache_bytes: 1 << 30,
            },
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
    }

    #[test]
    fn a_real_rar_member_is_staged_and_matches_an_independent_7zip_extraction() {
        let archive = rar_fixture("test_read_format_rar5_multiple_files.rar");
        let before = std::fs::read(&archive).unwrap();
        let folder = tempfile::tempdir().unwrap();
        let cache = folder.path().join("cache");
        let listing = list_members(&archive, &AtomicBool::new(false)).unwrap();
        assert_eq!(listing.format, Format::Rar);
        assert_eq!(listing.members.len(), 4);
        let index = listing
            .members
            .iter()
            .position(|member| member.name == "test3.bin")
            .unwrap();
        let first = stage_forced(&archive, &listing, index, &cache).unwrap();
        assert!(!first.from_cache);
        assert!(first.path.starts_with(&cache));

        // An independent extraction of the same member by 7-Zip itself.
        let tool = ["7z", "7zz", "7za"]
            .into_iter()
            .find(|tool| std::process::Command::new(tool).output().is_ok())
            .expect("a capable 7-Zip must be installed");
        let reference = std::process::Command::new(tool)
            .args(["x", "-so", "-bd"])
            .arg(&archive)
            .arg("test3.bin")
            .output()
            .unwrap();
        assert!(reference.status.success());
        let staged = std::fs::read(&first.path).unwrap();
        assert_eq!(staged.len(), 4096);
        assert_eq!(
            staged, reference.stdout,
            "the staged bytes are 7-Zip's bytes"
        );

        let second = stage_forced(&archive, &listing, index, &cache).unwrap();
        assert!(second.from_cache);
        assert_eq!(second.sha1, first.sha1);
        assert_eq!(
            std::fs::read(&archive).unwrap(),
            before,
            "the archive is only read"
        );
    }

    #[test]
    fn a_real_rar_with_a_symlink_or_hardlink_never_stages_one_as_a_file() {
        for name in [
            "test_read_format_rar5_symlink.rar",
            "test_read_format_rar5_hardlink.rar",
        ] {
            let archive = rar_fixture(name);
            let folder = tempfile::tempdir().unwrap();
            let cache = folder.path().join("cache");
            match list_members(&archive, &AtomicBool::new(false)) {
                // Refused when it is opened ...
                Err(_) => {}
                // ... or every link member is refused when staged.
                Ok(listing) => {
                    for (index, member) in listing.members.iter().enumerate() {
                        if member.name.contains("link") {
                            assert!(
                                stage_forced(&archive, &listing, index, &cache).is_err(),
                                "{name}: staged {}",
                                member.name
                            );
                        }
                    }
                }
            }
            assert_nothing_kept(&cache);
        }
    }

    #[test]
    fn a_cancelled_7z_unpack_leaves_nothing_behind() {
        let folder = tempfile::tempdir().unwrap();
        let archive = sevenz_with(folder.path(), &[("Game.sfc", &noise(400_000))]);
        let cache = folder.path().join("cache");
        let listing = list_game_source(&archive, &AtomicBool::new(false)).unwrap();
        let resolved = resolve_member(
            &listing,
            &ResolveRequest {
                platform: "SNES",
                title: None,
                catalogue: None,
                archive_id: None,
            },
        )
        .unwrap();
        let cancel = AtomicBool::new(false);
        let error = stage_member(
            &StageRequest {
                archive: &archive,
                format: listing.format,
                member: &resolved,
                expected_sha1: None,
                cache_dir: &cache,
                max_member_bytes: 1 << 20,
                max_cache_bytes: 1 << 30,
            },
            &cancel,
            &mut |_, _| cancel.store(true, Ordering::Relaxed),
        )
        .unwrap_err();
        assert_eq!(error, StageError::Cancelled);
        assert_nothing_kept(&cache);
    }

    #[test]
    fn a_member_with_a_path_that_escapes_is_never_written_outside_the_cache() {
        let folder = tempfile::tempdir().unwrap();
        let archive = sevenz_with(folder.path(), &[("../../escape.sfc", b"evil")]);
        let cache = folder.path().join("cache");
        let listing = list_game_source(&archive, &AtomicBool::new(false)).unwrap();
        // The resolver never chooses it ...
        assert!(
            resolve_member(
                &listing,
                &ResolveRequest {
                    platform: "SNES",
                    title: None,
                    catalogue: None,
                    archive_id: None,
                },
            )
            .is_err()
        );
        // ... and staging it by force still refuses.
        let forced = ResolvedMember {
            member: listing.members[0].clone(),
            confidence: Confidence::OnlyCandidate,
            companions: Vec::new(),
            disagrees_with_catalogue: false,
            key: MemberKey {
                archive_id: None,
                member_name: listing.members[0].name.clone(),
                sha1: None,
            },
        };
        let error = stage_member(
            &StageRequest {
                archive: &archive,
                format: listing.format,
                member: &forced,
                expected_sha1: None,
                cache_dir: &cache,
                max_member_bytes: 1 << 20,
                max_cache_bytes: 1 << 30,
            },
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(matches!(error, StageError::Refused(_)), "{error:?}");
        assert!(!folder.path().parent().unwrap().join("escape.sfc").exists());
        assert!(!folder.path().join("escape.sfc").exists());
        assert_nothing_kept(&cache);
    }

    #[test]
    fn a_file_that_is_not_a_rar_or_7z_is_said_so_without_a_panic() {
        let folder = tempfile::tempdir().unwrap();
        let junk = folder.path().join("Game.rar");
        std::fs::write(&junk, b"this is not an archive at all").unwrap();
        let cache = folder.path().join("cache");
        let listing = crate::archive_member::MemberListing {
            format: Format::Rar,
            members: vec![crate::archive_member::MemberInfo {
                index: 0,
                name: "Game.sfc".into(),
                size: Some(4),
                crc32: None,
                is_dir: false,
                encrypted: false,
                is_link: false,
            }],
            truncated: false,
        };
        let resolved = resolve_member(
            &listing,
            &ResolveRequest {
                platform: "SNES",
                title: None,
                catalogue: None,
                archive_id: None,
            },
        )
        .unwrap();
        let error = stage_member(
            &StageRequest {
                archive: &junk,
                format: Format::Rar,
                member: &resolved,
                expected_sha1: None,
                cache_dir: &cache,
                max_member_bytes: 1 << 20,
                max_cache_bytes: 1 << 30,
            },
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap_err();
        assert!(matches!(error, StageError::Unreadable(_)), "{error:?}");
    }

    #[test]
    fn trimming_removes_the_oldest_games_first_and_only_in_a_marked_cache() {
        let folder = tempfile::tempdir().unwrap();
        let cache = folder.path().join("cache");
        let a = zip_with(folder.path(), &[("A.sfc", &[1_u8; 600])]);
        let first = stage(&spec(&a, &cache)).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(30));
        let other = folder.path().join("two");
        std::fs::create_dir(&other).unwrap();
        let b = zip_with(&other, &[("B.sfc", &[2_u8; 600])]);
        let second = stage(&spec(&b, &cache)).unwrap();
        let freed = trim_cache(&cache, 700).unwrap();
        assert_eq!(freed, 600);
        assert!(!first.path.exists(), "the older game went first");
        assert!(second.path.exists());

        let stranger = folder.path().join("not-a-cache");
        std::fs::create_dir_all(stranger.join("content/aa/bb")).unwrap();
        std::fs::write(stranger.join("content/aa/bb/file"), [0_u8; 100]).unwrap();
        assert_eq!(trim_cache(&stranger, 0).unwrap(), 0);
        assert!(stranger.join("content/aa/bb/file").exists());
    }
}
