//! One shared way to see inside an archive and to choose the game in it.
//!
//! Every feature that meets an archived game (launch, Explore, cheats and
//! mods, saves, recents, artwork, identification) asks here instead of
//! choosing a member for itself:
//!
//! 1. [`list_members`] reads the archive's own table of contents (nothing is
//!    decompressed, nothing is written) for ZIP, 7z, RAR, TAR and GZ.
//! 2. [`resolve_member`] picks the member that is "the game" for a platform,
//!    using catalogue evidence first, then the member's name against the
//!    game's title, and says how sure it is ([`Confidence`]). When it cannot
//!    choose it says so in plain English ([`Unresolved::explain`]) and names
//!    what it found. An archive with several games is never guessed at.
//! 3. [`MemberKey`] is the stable identity of the game inside the archive:
//!    it does not change with a temporary staged path, and a rename or move
//!    of the archive keeps the member and hash part.
//!
//! This module only reads. Staging a chosen member for a session is done by
//! the stagers, which confirm the member's strong hash on the file they
//! actually read and may then treat the member as [`Confidence::HashVerified`].

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use crate::dat::archive::limits::ArchiveLimits;
use crate::dat::archive::rar::RarProvider;
use crate::dat::archive::sevenz::SevenZArchiveSource;
use crate::platform::platform_by_id;
use crate::safe_read::TrustedRoots;

/// The most members read from one archive.
pub const MAX_LISTED_MEMBERS: usize = 50_000;
/// The longest member name kept.
const MAX_MEMBER_NAME_BYTES: usize = 4096;
/// The most path components in a member name.
const MAX_MEMBER_COMPONENTS: usize = 64;
/// How long a listing through an outside program may take.
const LIST_TIMEOUT: Duration = Duration::from_secs(5);
/// How many member names an explanation lists.
const NAMES_IN_EXPLANATION: usize = 6;

/// The kinds of archive that can be listed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    Zip,
    SevenZip,
    Rar,
    Tar,
    /// One gzip-compressed file (not a `.tar.gz`).
    Gzip,
    /// Not an archive: the file itself is the game. Lets every caller treat
    /// a loose file and an archived one the same way.
    Loose,
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Self::Zip => "ZIP",
            Self::SevenZip => "7z",
            Self::Rar => "RAR",
            Self::Tar => "TAR",
            Self::Gzip => "GZ",
            Self::Loose => "file",
        }
    }
}

/// What one archive member is, as its table of contents says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberInfo {
    /// Position in the archive's own order. Names can repeat in a ZIP, so
    /// the index is part of the member's identity.
    pub index: usize,
    /// The path inside the archive, `/`-separated, checked for safety.
    pub name: String,
    /// The uncompressed size, when the format records it.
    pub size: Option<u64>,
    /// The stored CRC-32, when the format records it. A hint for choosing a
    /// member: never proof of what the content is.
    pub crc32: Option<u32>,
    pub is_dir: bool,
    pub encrypted: bool,
    /// A link, not a file. Never chosen.
    pub is_link: bool,
}

impl MemberInfo {
    fn usable_file(&self) -> bool {
        !self.is_dir && !self.encrypted && !self.is_link
    }

    /// The final part of the name.
    pub fn file_name(&self) -> &str {
        self.name.rsplit('/').next().unwrap_or(&self.name)
    }

    fn stem(&self) -> &str {
        let name = self.file_name();
        name.rsplit_once('.').map_or(name, |(stem, _)| stem)
    }

    fn extension(&self) -> Option<String> {
        self.file_name()
            .rsplit_once('.')
            .map(|(_, extension)| extension.to_ascii_lowercase())
    }
}

/// An archive's table of contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MemberListing {
    pub format: Format,
    pub members: Vec<MemberInfo>,
    /// The archive has more members than were read. Nothing is chosen from
    /// a partial listing.
    pub truncated: bool,
}

/// Why an archive could not be listed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListError {
    /// Not a kind of archive EmuWiz can look inside.
    Unsupported(String),
    /// Looked like a supported archive but could not be read.
    Unreadable(String),
}

impl ListError {
    /// A sentence for the person, with the next step.
    pub fn explain(&self) -> String {
        match self {
            Self::Unsupported(why) => {
                format!("{why} Extract the game next to the archive, then try again.")
            }
            Self::Unreadable(why) => format!(
                "This archive could not be read ({why}). It may be damaged, encrypted or still \
                 being copied."
            ),
        }
    }
}

/// What kind of archive `path` is, from its first bytes (a wrong extension
/// does not fool it); a `.tar` is recognised by its header.
pub fn detect_format(path: &Path) -> Result<Format, ListError> {
    let mut file = File::open(path).map_err(|error| ListError::Unreadable(error.to_string()))?;
    let mut head = vec![0_u8; 512];
    let mut have = 0;
    while have < head.len() {
        match file.read(&mut head[have..]) {
            Ok(0) => break,
            Ok(count) => have += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => return Err(ListError::Unreadable(error.to_string())),
        }
    }
    head.truncate(have);
    let starts = |magic: &[u8]| head.starts_with(magic);
    if starts(b"PK\x03\x04") || starts(b"PK\x05\x06") {
        Ok(Format::Zip)
    } else if starts(&[0x37, 0x7A, 0xBC, 0xAF, 0x27, 0x1C]) {
        Ok(Format::SevenZip)
    } else if starts(b"Rar!\x1a\x07") {
        Ok(Format::Rar)
    } else if starts(&[0x1F, 0x8B]) {
        Ok(Format::Gzip)
    } else if head.len() >= 262 && &head[257..262] == b"ustar" {
        Ok(Format::Tar)
    } else {
        Err(ListError::Unsupported(
            "This is not a ZIP, 7z, RAR, TAR or GZ archive that EmuWiz can look inside.".into(),
        ))
    }
}

/// [`list_members`] for anything that holds a game: an archive is listed, and
/// a plain file is a listing of one member (itself), so the choice, the key
/// and the confidence work the same whichever the game is stored as.
pub fn list_game_source(path: &Path, cancel: &AtomicBool) -> Result<MemberListing, ListError> {
    match list_members(path, cancel) {
        // Only a file that is not an archive at all is a game by itself; an
        // archive EmuWiz recognises but cannot open must say so, never be
        // mistaken for a loose game file.
        Err(ListError::Unsupported(_)) if path.is_file() && detect_format(path).is_err() => {
            let meta = std::fs::metadata(path)
                .map_err(|error| ListError::Unreadable(error.to_string()))?;
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or_else(|| ListError::Unreadable("the file name is not text".into()))?
                .to_string();
            Ok(MemberListing {
                format: Format::Loose,
                members: vec![MemberInfo {
                    index: 0,
                    name,
                    size: Some(meta.len()),
                    crc32: None,
                    is_dir: false,
                    encrypted: false,
                    is_link: false,
                }],
                truncated: false,
            })
        }
        other => other,
    }
}

/// Reads the table of contents of `archive`. Nothing is decompressed or
/// written. `cancel` is honoured by the formats that scan.
pub fn list_members(archive: &Path, cancel: &AtomicBool) -> Result<MemberListing, ListError> {
    let format = detect_format(archive)?;
    let (members, truncated) = match format {
        Format::Zip => list_zip(archive)?,
        Format::Tar => list_tar(archive)?,
        Format::SevenZip => list_sevenz(archive, cancel)?,
        Format::Rar => list_rar(archive)?,
        Format::Gzip => (list_gzip(archive), false),
        Format::Loose => unreachable!("detect_format never answers Loose"),
    };
    Ok(MemberListing {
        format,
        members,
        truncated,
    })
}

/// A member name that is safe to use and to show: relative, no `..`, no
/// backslashes or drive letters, not absurdly long or deep.
pub fn safe_member_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_MEMBER_NAME_BYTES
        && !name.contains('\\')
        && !name.contains('\0')
        && !name.starts_with('/')
        && !name.as_bytes().get(1).is_some_and(|byte| *byte == b':')
        && name.split('/').count() <= MAX_MEMBER_COMPONENTS
        && name
            .trim_end_matches('/')
            .split('/')
            .all(|part| !part.is_empty() && part != "." && part != "..")
}

fn list_zip(path: &Path) -> Result<(Vec<MemberInfo>, bool), ListError> {
    let file = File::open(path).map_err(|error| ListError::Unreadable(error.to_string()))?;
    let mut archive = crate::zip_open::open_zip(file)
        .map_err(|error| ListError::Unreadable(error.to_string()))?;
    let count = archive.len();
    let mut members = Vec::new();
    for index in 0..count.min(MAX_LISTED_MEMBERS) {
        let entry = archive
            .by_index_raw(index)
            .map_err(|error| ListError::Unreadable(error.to_string()))?;
        let name = crate::zip_member_name::owned(entry.name())
            .map_err(|error| ListError::Unreadable(error.to_string()))?;
        let is_link = entry
            .unix_mode()
            .is_some_and(|mode| mode & 0o170000 == 0o120000);
        members.push(MemberInfo {
            index,
            name,
            size: Some(entry.size()),
            crc32: Some(entry.crc32()),
            is_dir: entry.is_dir(),
            encrypted: entry.encrypted(),
            is_link,
        });
    }
    Ok((members, count > MAX_LISTED_MEMBERS))
}

fn list_tar(path: &Path) -> Result<(Vec<MemberInfo>, bool), ListError> {
    let file = File::open(path).map_err(|error| ListError::Unreadable(error.to_string()))?;
    let mut archive = tar::Archive::new(file);
    let mut members = Vec::new();
    let mut truncated = false;
    for (index, entry) in archive
        .entries_with_seek()
        .map_err(|error| ListError::Unreadable(error.to_string()))?
        .enumerate()
    {
        if index == MAX_LISTED_MEMBERS {
            truncated = true;
            break;
        }
        let entry = entry.map_err(|error| ListError::Unreadable(error.to_string()))?;
        let name = entry
            .path()
            .map_err(|error| ListError::Unreadable(error.to_string()))?
            .to_string_lossy()
            .into_owned();
        let kind = entry.header().entry_type();
        members.push(MemberInfo {
            index,
            name,
            size: Some(entry.header().size().unwrap_or(0)),
            crc32: None,
            is_dir: kind.is_dir(),
            encrypted: false,
            is_link: kind.is_symlink() || kind.is_hard_link(),
        });
    }
    Ok((members, truncated))
}

fn list_sevenz(path: &Path, cancel: &AtomicBool) -> Result<(Vec<MemberInfo>, bool), ListError> {
    let parent = path
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .ok_or_else(|| ListError::Unreadable("the archive's folder cannot be read".into()))?;
    let trusted = TrustedRoots::from_paths([parent]);
    let source = SevenZArchiveSource::open(path, &trusted, ArchiveLimits::default(), cancel)
        .map_err(sevenz_list_error)?;
    let mut members = Vec::new();
    let mut truncated = false;
    for (index, (name, size)) in source.member_metadata().enumerate() {
        if index == MAX_LISTED_MEMBERS {
            truncated = true;
            break;
        }
        members.push(MemberInfo {
            index,
            name: name.to_string(),
            size: Some(size),
            crc32: source.member_stored_crc32(index),
            is_dir: name.ends_with('/'),
            encrypted: false,
            is_link: source.member_is_link(index),
        });
    }
    Ok((members, truncated))
}

/// A sentence for why a 7z could not be opened, with what can be done.
fn sevenz_list_error(error: crate::dat::archive::ArchiveMemberSourceError) -> ListError {
    use crate::dat::archive::ArchiveMemberSourceError as E;
    match error {
        E::Unsupported { detail } if detail.contains("7z header form") => ListError::Unsupported(
            "This 7z archive stores its file list in a form EmuWiz does not open. Extract \
                 it once with 7-Zip to use it."
                .into(),
        ),
        E::Unsupported { .. } => {
            ListError::Unsupported("EmuWiz cannot open this kind of 7z archive yet.".into())
        }
        E::Encrypted => ListError::Unsupported(
            "This 7z archive is password-protected, and EmuWiz never opens those.".into(),
        ),
        E::Cancelled => ListError::Unreadable("Opening the archive was stopped.".into()),
        E::RefusedLimits {
            reason: "compression ratio",
        } => ListError::Unsupported(
            "This 7z archive's file list is compressed far more than normal, so EmuWiz will \
             not open it safely. Extract it once with 7-Zip to use it."
                .into(),
        ),
        E::RefusedLimits { .. } => ListError::Unsupported(
            "This 7z archive is larger or more complex than EmuWiz opens safely. Extract it \
             once with 7-Zip to use it."
                .into(),
        ),
        E::Corrupt { .. } => ListError::Unreadable(
            "This 7z archive looks damaged, so EmuWiz did not open it.".into(),
        ),
        _ => ListError::Unreadable("EmuWiz could not read this 7z archive.".into()),
    }
}

fn list_rar(path: &Path) -> Result<(Vec<MemberInfo>, bool), ListError> {
    let provider = RarProvider::discover(LIST_TIMEOUT).map_err(|_| {
        ListError::Unsupported("Opening a RAR archive needs 7-Zip to be installed.".into())
    })?;
    let session = provider.open(path, LIST_TIMEOUT).map_err(|error| {
        ListError::Unreadable(crate::archive_member_stage::plain_rar_error(&error))
    })?;
    let truncated = session.members.len() > MAX_LISTED_MEMBERS;
    let members = session
        .members
        .iter()
        .take(MAX_LISTED_MEMBERS)
        .map(|member| MemberInfo {
            index: member.stable_index,
            name: member.path.replace('\\', "/"),
            size: Some(member.size),
            crc32: member
                .crc
                .as_deref()
                .and_then(|text| u32::from_str_radix(text.trim(), 16).ok()),
            is_dir: member.path.ends_with('/') || member.path.ends_with('\\'),
            encrypted: member.encrypted,
            is_link: false,
        })
        .collect();
    Ok((members, truncated))
}

/// A `.gz` holds one file, named like the archive without the `.gz`.
fn list_gzip(path: &Path) -> Vec<MemberInfo> {
    let name = path
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or("game")
        .to_string();
    vec![MemberInfo {
        index: 0,
        name,
        size: None,
        crc32: None,
        is_dir: false,
        encrypted: false,
        is_link: false,
    }]
}

/// What the catalogue already knows about the member that identifies a game
/// (from its saved identity: member name and index, and the member's
/// checksums).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CatalogueHint {
    pub member_name: Option<String>,
    pub member_index: Option<usize>,
    pub crc32: Option<u32>,
    /// The member's SHA-1, kept lower-case, when the catalogue has it.
    pub sha1: Option<String>,
}

/// What to choose a member for.
#[derive(Debug, Clone, Copy)]
pub struct ResolveRequest<'a> {
    /// The platform's id, as the library records it.
    pub platform: &'a str,
    /// The game's title, to tell games apart in an archive of several.
    pub title: Option<&'a str>,
    pub catalogue: Option<&'a CatalogueHint>,
    /// The archive's library row, when it has one, for the stable key.
    pub archive_id: Option<i64>,
}

/// How sure the choice is. Callers that change a game (cheats, mods, saves)
/// should insist on [`Confidence::HashVerified`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    /// Chosen by being the only playable file; nothing confirms it.
    OnlyCandidate,
    /// Chosen because its name matches the game's title.
    NameMatched,
    /// The catalogue's recorded member (name, or stored checksum) is this
    /// one. The strong hash is confirmed when the member is staged.
    CatalogueMatched,
    /// The member's strong hash was read and equals the catalogue's. Only the
    /// stagers set this, after reading the member itself.
    HashVerified,
}

/// The game's identity inside its archive, independent of any temporary
/// path. The text form is stable and can be stored.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct MemberKey {
    pub archive_id: Option<i64>,
    pub member_name: String,
    /// The member's SHA-1 when it is known (from the catalogue or a read).
    pub sha1: Option<String>,
}

impl MemberKey {
    /// `archive:<id>|member:<name>|sha1:<hash>`, with absent parts left out.
    /// The member name is percent-escaped so `|` cannot break the format.
    pub fn as_text(&self) -> String {
        let mut text = String::new();
        if let Some(id) = self.archive_id {
            text.push_str(&format!("archive:{id}|"));
        }
        text.push_str("member:");
        for byte in self.member_name.bytes() {
            match byte {
                b'|' | b'%' | b'\n' | b'\r' => text.push_str(&format!("%{byte:02X}")),
                _ => text.push(byte as char),
            }
        }
        if let Some(sha1) = &self.sha1 {
            text.push_str(&format!("|sha1:{sha1}"));
        }
        text
    }
}

/// The member that is the game, with how sure the choice is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedMember {
    pub member: MemberInfo,
    pub confidence: Confidence,
    /// Other files that belong with it (the tracks of a disc image, the
    /// other files in its folder), for stagers that need the whole set.
    pub companions: Vec<MemberInfo>,
    /// The catalogue named a different member than the one chosen.
    pub disagrees_with_catalogue: bool,
    pub key: MemberKey,
}

/// Why no member could be chosen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Unresolved {
    /// The listing is incomplete.
    Truncated,
    /// The platform is missing or not one EmuWiz knows.
    UnknownPlatform,
    /// Nothing in the archive is a game file for this platform.
    NoPlayableMember {
        platform: String,
        found: Vec<String>,
    },
    /// More than one game file fits and nothing settles which.
    Ambiguous { candidates: Vec<String> },
}

impl Unresolved {
    /// A sentence for the person, with the next step.
    pub fn explain(&self) -> String {
        match self {
            Self::Truncated => {
                "This archive has too many files to look through completely, so EmuWiz will not \
                 choose one."
                    .into()
            }
            Self::UnknownPlatform => {
                "This game's system is not known yet, so EmuWiz cannot tell which file in the \
                 archive is the game. Identify the game first."
                    .into()
            }
            Self::NoPlayableMember { platform, found } => format!(
                "Nothing in this archive is a game file for {platform}. It holds: {}.",
                names_for_sentence(found)
            ),
            Self::Ambiguous { candidates } => format!(
                "This archive holds more than one game ({}). EmuWiz will not guess; pick the one \
                 you want, or extract it next to the archive.",
                names_for_sentence(candidates)
            ),
        }
    }
}

fn names_for_sentence(names: &[String]) -> String {
    let shown: Vec<&str> = names
        .iter()
        .take(NAMES_IN_EXPLANATION)
        .map(String::as_str)
        .collect();
    let more = names.len().saturating_sub(shown.len());
    let mut text = shown.join(", ");
    if text.is_empty() {
        text.push_str("nothing");
    }
    if more > 0 {
        text.push_str(&format!(" and {more} more"));
    }
    text
}

/// Words of a title, for comparing it with a file name: lower case, letters
/// and digits only, with bracketed tags (region, revision, dump marks) and
/// the extension left out.
fn title_words(text: &str) -> String {
    let mut depth = 0_u32;
    let mut out = String::new();
    for character in text.chars() {
        match character {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            c if depth == 0 && c.is_alphanumeric() => out.extend(c.to_lowercase()),
            _ => {}
        }
    }
    out
}

/// Chooses the member of `listing` that is the game for `request`.
///
/// Order: the catalogue's recorded member (by stored checksum or name), then
/// the one member whose name matches the title, then the one playable file
/// there is. Several equally good members, or none, is [`Unresolved`]:
/// nothing is guessed.
pub fn resolve_member(
    listing: &MemberListing,
    request: &ResolveRequest<'_>,
) -> Result<ResolvedMember, Unresolved> {
    if listing.truncated {
        return Err(Unresolved::Truncated);
    }
    let platform = platform_by_id(request.platform).ok_or(Unresolved::UnknownPlatform)?;
    let playable: Vec<&MemberInfo> = listing
        .members
        .iter()
        .filter(|member| member.usable_file() && safe_member_name(&member.name))
        .filter(|member| {
            member
                .extension()
                .is_some_and(|extension| platform.accepts_extension(&extension))
        })
        .collect();
    let playable = without_covered_tracks(playable, &listing.members);
    if playable.is_empty() {
        return Err(Unresolved::NoPlayableMember {
            platform: platform.display_name.to_string(),
            found: listing
                .members
                .iter()
                .filter(|member| !member.is_dir)
                .map(|member| member.name.clone())
                .collect(),
        });
    }
    let chosen = |member: &MemberInfo, confidence, disagrees| {
        let sha1 = request
            .catalogue
            .and_then(|hint| hint.sha1.clone())
            .filter(|_| confidence == Confidence::CatalogueMatched);
        Ok(ResolvedMember {
            companions: companions_of(listing, member),
            key: MemberKey {
                archive_id: request.archive_id,
                member_name: member.name.clone(),
                sha1,
            },
            member: member.clone(),
            confidence,
            disagrees_with_catalogue: disagrees,
        })
    };
    let names = |members: &[&MemberInfo]| -> Vec<String> {
        members.iter().map(|member| member.name.clone()).collect()
    };

    // 1. The catalogue's own record of which member matched.
    let mut disagrees = false;
    if let Some(hint) = request.catalogue {
        let by_crc: Vec<&MemberInfo> = hint
            .crc32
            .map(|crc| {
                playable
                    .iter()
                    .copied()
                    .filter(|member| member.crc32 == Some(crc))
                    .collect()
            })
            .unwrap_or_default();
        let by_name: Vec<&MemberInfo> = hint
            .member_name
            .as_deref()
            .map(|name| {
                playable
                    .iter()
                    .copied()
                    .filter(|member| member.name == name)
                    .filter(|member| hint.member_index.is_none_or(|index| member.index == index))
                    .collect()
            })
            .unwrap_or_default();
        let found = if by_crc.is_empty() { by_name } else { by_crc };
        match found.as_slice() {
            [one] => return chosen(one, Confidence::CatalogueMatched, false),
            [] => disagrees = hint.crc32.is_some() || hint.member_name.is_some(),
            several => {
                return Err(Unresolved::Ambiguous {
                    candidates: names(several),
                });
            }
        }
    }

    // 2. The member named like the game.
    if let Some(title) = request.title {
        let wanted = title_words(title);
        if !wanted.is_empty() {
            let named: Vec<&MemberInfo> = playable
                .iter()
                .copied()
                .filter(|member| title_words(member.stem()) == wanted)
                .collect();
            match named.as_slice() {
                [one] => return chosen(one, Confidence::NameMatched, disagrees),
                [] => {}
                several => {
                    return Err(Unresolved::Ambiguous {
                        candidates: names(several),
                    });
                }
            }
        }
    }

    // 3. The only game file there is.
    match playable.as_slice() {
        [one] => chosen(one, Confidence::OnlyCandidate, disagrees),
        several => Err(Unresolved::Ambiguous {
            candidates: names(several),
        }),
    }
}

/// A playlist stands for the discs it lists, and a disc sheet for its track
/// files, so those are not separate games.
fn without_covered_tracks<'a>(
    playable: Vec<&'a MemberInfo>,
    all: &'a [MemberInfo],
) -> Vec<&'a MemberInfo> {
    // A playlist is not one of the platform's own extensions, but where the
    // platform's discs are in the archive it is the game that lists them.
    if !playable.is_empty() {
        let playlists: Vec<&MemberInfo> = all
            .iter()
            .filter(|member| member.usable_file() && safe_member_name(&member.name))
            .filter(|member| member.extension().as_deref() == Some("m3u"))
            .collect();
        if !playlists.is_empty() {
            return playlists;
        }
    }
    let has = |extensions: &[&str]| {
        playable.iter().any(|member| {
            member
                .extension()
                .is_some_and(|extension| extensions.contains(&extension.as_str()))
        })
    };
    let keep: &[&str] = if has(&["m3u"]) {
        &["m3u"]
    } else if has(&["cue", "gdi", "toc", "ccd"]) {
        &["cue", "gdi", "toc", "ccd", "iso", "chd", "cso", "pbp"]
    } else {
        return playable;
    };
    playable
        .into_iter()
        .filter(|member| {
            member
                .extension()
                .is_some_and(|extension| keep.contains(&extension.as_str()))
        })
        .collect()
}

/// The files that go with a chosen member: for a disc sheet or playlist,
/// every other file in its folder; for a plain game, none.
fn companions_of(listing: &MemberListing, chosen: &MemberInfo) -> Vec<MemberInfo> {
    let is_set = matches!(
        chosen.extension().as_deref(),
        Some("cue" | "gdi" | "m3u" | "toc" | "ccd")
    );
    if !is_set {
        return Vec::new();
    }
    let folder = chosen
        .name
        .rsplit_once('/')
        .map_or("", |(folder, _)| folder);
    listing
        .members
        .iter()
        .filter(|member| member.usable_file() && member.index != chosen.index)
        .filter(|member| member.name.rsplit_once('/').map_or("", |(f, _)| f) == folder)
        .cloned()
        .collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_very_high_compression_ratio_is_explained_in_plain_words() {
        let error = sevenz_list_error(
            crate::dat::archive::ArchiveMemberSourceError::RefusedLimits {
                reason: "compression ratio",
            },
        );
        let ListError::Unsupported(text) = error else {
            panic!("expected Unsupported");
        };
        assert!(text.contains("compressed far more than normal"), "{text}");
        assert!(text.contains("Extract it once with 7-Zip"), "{text}");
    }

    use super::*;
    use std::io::Write;

    fn member(index: usize, name: &str, crc32: Option<u32>) -> MemberInfo {
        MemberInfo {
            index,
            name: name.into(),
            size: Some(1024),
            crc32,
            is_dir: false,
            encrypted: false,
            is_link: false,
        }
    }

    fn listing(members: Vec<MemberInfo>) -> MemberListing {
        MemberListing {
            format: Format::Zip,
            members,
            truncated: false,
        }
    }

    fn ask<'a>(platform: &'a str, title: Option<&'a str>) -> ResolveRequest<'a> {
        ResolveRequest {
            platform,
            title,
            catalogue: None,
            archive_id: Some(7),
        }
    }

    #[test]
    fn the_only_game_file_is_chosen_and_ignores_other_files() {
        let archive = listing(vec![
            member(0, "readme.txt", None),
            member(1, "Super Game (USA).sfc", None),
        ]);
        let found = resolve_member(&archive, &ask("SNES", None)).unwrap();
        assert_eq!(found.member.name, "Super Game (USA).sfc");
        assert_eq!(found.confidence, Confidence::OnlyCandidate);
        assert_eq!(found.key.archive_id, Some(7));
        assert!(found.companions.is_empty());
    }

    #[test]
    fn two_games_are_never_guessed_at_and_both_are_named() {
        let archive = listing(vec![
            member(0, "Alpha.sfc", None),
            member(1, "Beta.sfc", None),
        ]);
        let Err(Unresolved::Ambiguous { candidates }) =
            resolve_member(&archive, &ask("SNES", None))
        else {
            panic!("an archive of two games must not be guessed at");
        };
        assert_eq!(candidates, ["Alpha.sfc", "Beta.sfc"]);
        let sentence = Unresolved::Ambiguous { candidates }.explain();
        assert!(sentence.contains("Alpha.sfc") && sentence.contains("Beta.sfc"));
    }

    #[test]
    fn the_title_picks_one_game_out_of_several_and_ignores_tags() {
        let archive = listing(vec![
            member(0, "Alpha (Europe).sfc", None),
            member(1, "Beta Quest (USA) (Rev 1).sfc", None),
        ]);
        let found = resolve_member(&archive, &ask("SNES", Some("Beta Quest"))).unwrap();
        assert_eq!(found.member.name, "Beta Quest (USA) (Rev 1).sfc");
        assert_eq!(found.confidence, Confidence::NameMatched);
    }

    #[test]
    fn the_catalogues_member_wins_over_the_title_and_the_name() {
        let archive = listing(vec![
            member(0, "Alpha.sfc", Some(0x1111_1111)),
            member(1, "Beta.sfc", Some(0x2222_2222)),
        ]);
        let hint = CatalogueHint {
            crc32: Some(0x2222_2222),
            sha1: Some("abc".into()),
            ..Default::default()
        };
        let request = ResolveRequest {
            catalogue: Some(&hint),
            ..ask("SNES", Some("Alpha"))
        };
        let found = resolve_member(&archive, &request).unwrap();
        assert_eq!(found.member.name, "Beta.sfc");
        assert_eq!(found.confidence, Confidence::CatalogueMatched);
        assert_eq!(found.key.sha1.as_deref(), Some("abc"));
        assert!(found.confidence < Confidence::HashVerified);
    }

    #[test]
    fn a_catalogue_that_names_another_member_is_reported_not_trusted() {
        let archive = listing(vec![member(0, "Only.sfc", Some(1))]);
        let hint = CatalogueHint {
            member_name: Some("Missing.sfc".into()),
            ..Default::default()
        };
        let request = ResolveRequest {
            catalogue: Some(&hint),
            ..ask("SNES", None)
        };
        let found = resolve_member(&archive, &request).unwrap();
        assert_eq!(found.confidence, Confidence::OnlyCandidate);
        assert!(found.disagrees_with_catalogue);
        assert_eq!(found.key.sha1, None, "no hash is claimed without a match");
    }

    #[test]
    fn a_disc_sheet_covers_its_tracks_and_travels_with_them() {
        let archive = listing(vec![
            member(0, "Game/Game.cue", None),
            member(1, "Game/Game (Track 1).bin", None),
            member(2, "Game/Game (Track 2).bin", None),
            member(3, "Other/notes.txt", None),
        ]);
        let found = resolve_member(&archive, &ask("PSX", None)).unwrap();
        assert_eq!(found.member.name, "Game/Game.cue");
        let tracks: Vec<_> = found.companions.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(
            tracks,
            ["Game/Game (Track 1).bin", "Game/Game (Track 2).bin"]
        );
    }

    #[test]
    fn a_playlist_stands_for_the_discs_it_lists() {
        let archive = listing(vec![
            member(0, "Game (Disc 1).cue", None),
            member(1, "Game (Disc 1).bin", None),
            member(2, "Game (Disc 2).cue", None),
            member(3, "Game (Disc 2).bin", None),
            member(4, "Game.m3u", None),
        ]);
        let found = resolve_member(&archive, &ask("PSX", None)).unwrap();
        assert_eq!(found.member.name, "Game.m3u");
        assert_eq!(found.companions.len(), 4);
    }

    #[test]
    fn two_disc_sheets_without_a_playlist_are_two_games() {
        let archive = listing(vec![
            member(0, "A.cue", None),
            member(1, "A.bin", None),
            member(2, "B.cue", None),
            member(3, "B.bin", None),
        ]);
        assert!(matches!(
            resolve_member(&archive, &ask("PSX", None)),
            Err(Unresolved::Ambiguous { .. })
        ));
    }

    #[test]
    fn links_folders_encrypted_and_unsafe_names_are_never_chosen() {
        let mut link = member(0, "Link.sfc", None);
        link.is_link = true;
        let mut locked = member(1, "Locked.sfc", None);
        locked.encrypted = true;
        let mut folder = member(2, "Folder.sfc", None);
        folder.is_dir = true;
        let archive = listing(vec![
            link,
            locked,
            folder,
            member(3, "../Escape.sfc", None),
            member(4, "C:/Drive.sfc", None),
            member(5, "a\\b.sfc", None),
        ]);
        let Err(Unresolved::NoPlayableMember { found, .. }) =
            resolve_member(&archive, &ask("SNES", None))
        else {
            panic!("none of these may be chosen");
        };
        assert!(!found.is_empty(), "the sentence names what was found");
    }

    #[test]
    fn a_partial_listing_or_unknown_platform_chooses_nothing() {
        let mut archive = listing(vec![member(0, "Game.sfc", None)]);
        assert_eq!(
            resolve_member(&archive, &ask("No Such System", None)),
            Err(Unresolved::UnknownPlatform)
        );
        archive.truncated = true;
        assert_eq!(
            resolve_member(&archive, &ask("SNES", None)),
            Err(Unresolved::Truncated)
        );
    }

    #[test]
    fn the_key_text_is_stable_and_survives_odd_names() {
        let key = MemberKey {
            archive_id: Some(12),
            member_name: "Odd|Name%.sfc".into(),
            sha1: Some("da39".into()),
        };
        assert_eq!(
            key.as_text(),
            "archive:12|member:Odd%7CName%25.sfc|sha1:da39"
        );
        let moved = MemberKey {
            archive_id: None,
            ..key
        };
        assert_eq!(moved.as_text(), "member:Odd%7CName%25.sfc|sha1:da39");
    }

    fn write_zip(path: &Path, files: &[(&str, &[u8])]) {
        let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, bytes) in files {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer
            .add_directory("dir/", zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.finish().unwrap();
    }

    #[test]
    fn a_zip_is_listed_with_sizes_and_checksums_without_reading_it_out() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("odd-name.bin");
        write_zip(&path, &[("Game.sfc", b"hello world"), ("notes.txt", b"hi")]);
        let found = list_members(&path, &AtomicBool::new(false)).unwrap();
        assert_eq!(
            found.format,
            Format::Zip,
            "found by its bytes, not its name"
        );
        let game = &found.members[0];
        assert_eq!((game.name.as_str(), game.size), ("Game.sfc", Some(11)));
        assert_eq!(
            game.crc32,
            Some(crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC).checksum(b"hello world"))
        );
        assert!(found.members.iter().any(|member| member.is_dir));
        let chosen = resolve_member(&found, &ask("SNES", None)).unwrap();
        assert_eq!(chosen.member.name, "Game.sfc");
    }

    /// The checksum is the one the 7z header states: with the contents
    /// damaged the listing is the same, which also shows they are not read.
    #[test]
    fn a_7z_is_listed_with_the_checksums_it_stores() {
        use sevenz_rust2::{ArchiveEntry, ArchiveWriter};
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("set.7z");
        let mut writer = ArchiveWriter::new(File::create(&path).unwrap()).unwrap();
        let files: [(&str, &[u8]); 2] = [("Game.32x", b"hello world"), ("notes.txt", b"hi")];
        for (name, bytes) in files {
            let mut entry = ArchiveEntry::new_file(name);
            entry.size = bytes.len() as u64;
            writer
                .push_archive_entry(entry, Some(std::io::Cursor::new(bytes)))
                .unwrap();
        }
        writer.finish().unwrap();
        let listed = || {
            list_members(&path, &AtomicBool::new(false))
                .unwrap()
                .members
                .into_iter()
                .map(|member| (member.name, member.size, member.crc32))
                .collect::<Vec<_>>()
        };
        let crc = crc::Crc::<u32>::new(&crc::CRC_32_ISO_HDLC);
        let expected: Vec<_> = files
            .iter()
            .map(|(name, bytes)| {
                (
                    name.to_string(),
                    Some(bytes.len() as u64),
                    Some(crc.checksum(bytes)),
                )
            })
            .collect();
        assert_eq!(listed(), expected);
        // The packed contents start right after the 32-byte signature header.
        let mut raw = std::fs::read(&path).unwrap();
        raw[33] ^= 0xFF;
        std::fs::write(&path, raw).unwrap();
        assert_eq!(listed(), expected);
    }

    #[test]
    fn a_tar_is_listed_with_its_folders_and_a_gz_is_one_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("set.tar");
        let mut builder = tar::Builder::new(File::create(&path).unwrap());
        let mut header = tar::Header::new_gnu();
        header.set_size(4);
        header.set_cksum();
        builder
            .append_data(&mut header, "games/Game.sfc", &b"data"[..])
            .unwrap();
        builder.finish().unwrap();
        drop(builder);
        let found = list_members(&path, &AtomicBool::new(false)).unwrap();
        assert_eq!(found.format, Format::Tar);
        assert_eq!(found.members[0].name, "games/Game.sfc");
        assert_eq!(found.members[0].size, Some(4));

        let gz = folder.path().join("Game.sfc.gz");
        let mut writer =
            flate2::write::GzEncoder::new(File::create(&gz).unwrap(), flate2::Compression::fast());
        writer.write_all(b"data").unwrap();
        writer.finish().unwrap();
        let found = list_members(&gz, &AtomicBool::new(false)).unwrap();
        assert_eq!(found.format, Format::Gzip);
        assert_eq!(found.members[0].name, "Game.sfc");
        let chosen = resolve_member(&found, &ask("SNES", None)).unwrap();
        assert_eq!(chosen.member.name, "Game.sfc");
    }

    #[test]
    fn something_that_is_not_an_archive_is_said_so_plainly() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("plain.sfc");
        std::fs::write(&path, b"not an archive at all").unwrap();
        let error = list_members(&path, &AtomicBool::new(false)).unwrap_err();
        assert!(matches!(error, ListError::Unsupported(_)));
        assert!(error.explain().contains("Extract the game"));
    }
}
