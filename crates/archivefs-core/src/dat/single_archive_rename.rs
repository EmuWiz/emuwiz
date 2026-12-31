//! When one 7z or RAR file may get another file name.
//!
//! Owner decision (28 December 2026): the outer name of a local archive that
//! holds one game may change when its identity, structure and dependencies are
//! established; its bytes never do. Collections, archives mounted in place,
//! read-only and remote sources, split archives and uncertain games keep
//! their file name, and only their library title may change.
//!
//! [`super::rename_policy`] judges a path alone and keeps refusing every 7z
//! and RAR: a route that brings no evidence renames none. A route that has
//! the library at hand asks here. The refusal is a kind, not a sentence, so
//! nothing has to read the words. Nothing here writes.

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

use super::archive_mounts::ArchiveMounts;
use super::library_identity_summary::{DatVerificationState, DiscFileState};
use crate::Database;
use crate::archive_member::{Format, ListError, ResolveRequest, list_members, resolve_member};

/// Why a 7z or RAR keeps its file name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TitleOnly {
    /// No check has matched this file to one game.
    NotIdentified,
    /// It was matched, and is not the file that was checked any more.
    ChangedSinceCheck,
    /// It holds more than one game, or files that may be others.
    SeveralGames,
    /// One part of an archive in several files.
    Split,
    /// It is mounted in place, or lies inside an archive that is.
    Mounted,
    /// On a network or other storage that cannot show a change.
    Remote,
    ReadOnly,
    /// Encrypted, damaged, or not the kind of archive its name says.
    Unreadable,
}

impl TitleOnly {
    /// Why, as the end of a sentence.
    #[must_use]
    pub fn why(self) -> &'static str {
        match self {
            Self::NotIdentified => {
                "EmuWiz has not matched this archive to one game yet; check the game first"
            }
            Self::ChangedSinceCheck => {
                "this archive is not the file EmuWiz checked any more; check the game again"
            }
            Self::SeveralGames => {
                "this archive holds more than one game, or files EmuWiz cannot place"
            }
            Self::Split => {
                "this archive comes in several files, which are only found together by their names"
            }
            Self::Mounted => {
                "this archive is, or may be, in use by a folder that shows archives as folders (Ratarmount), so its name must stay"
            }
            Self::Remote => {
                "this archive is on storage where EmuWiz cannot confirm that the file is unchanged"
            }
            Self::ReadOnly => "EmuWiz may not change names in this folder",
            Self::Unreadable => {
                "EmuWiz could not read what is inside this archive, or it is not what its name says"
            }
        }
    }

    /// The words of a row in a list of games.
    #[must_use]
    pub fn row(self) -> String {
        format!("Title only: {}.", self.why())
    }

    /// The words when one rename is refused.
    #[must_use]
    pub fn refusal(self) -> String {
        format!(
            "{}: {}. Nothing was changed.",
            super::rename_policy::KEEPS_ITS_NAME,
            self.why()
        )
    }
}

/// How far a planned rename of a 7z or RAR has been proved. A plan without
/// this mark (any other route, an older build) renames none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SingleArchive {
    /// The library's own records allow it: enough for a preview.
    Shown,
    /// Everything was looked at again at Apply ([`may_rename`]).
    Confirmed,
}

/// Whether the file at `path` is named like one whole 7z or RAR, so that its
/// evidence is worth asking for. Decides nothing else.
#[must_use]
pub fn may_ask(path: &Path) -> bool {
    named_as_one_archive(path).is_ok()
}

/// The archive mounts, for previews: read again after a few seconds, so that
/// a list of many games does not read them once for each. Apply never uses it.
pub(crate) fn mounts_for_preview() -> std::sync::Arc<ArchiveMounts> {
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};
    static KEPT: Mutex<Option<(Instant, Arc<ArchiveMounts>)>> = Mutex::new(None);
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, mounts)) = &*kept
        && at.elapsed() < Duration::from_secs(5)
    {
        return Arc::clone(mounts);
    }
    let mounts = Arc::new(ArchiveMounts::load());
    *kept = Some((Instant::now(), Arc::clone(&mounts)));
    mounts
}

/// Files that go with a game and are not one.
const PAPERS: &[&str] = &[
    "txt", "nfo", "diz", "md", "pdf", "url", "htm", "html", "sfv", "md5", "sha1", "jpg", "jpeg",
    "png", "gif",
];

/// Whether `path` is a single archive by its name: `.7z` or `.rar`, and not a
/// part of a split one.
fn named_as_one_archive(path: &Path) -> Result<Format, TitleOnly> {
    let name = path.file_name().and_then(|name| name.to_str());
    let lower = name.ok_or(TitleOnly::Unreadable)?.to_ascii_lowercase();
    if let Some(stem) = lower.strip_suffix(".rar") {
        let part = stem.rsplit_once(".part").map(|(_, number)| number);
        if part.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
            return Err(TitleOnly::Split);
        }
        Ok(Format::Rar)
    } else if lower.ends_with(".7z") {
        Ok(Format::SevenZip)
    } else if super::rename_policy::name_says_7z_or_rar(&lower) {
        Err(TitleOnly::Split)
    } else {
        Err(TitleOnly::Unreadable)
    }
}

/// Whether a later part of the archive lies beside it.
fn has_parts_beside_it(path: &Path) -> bool {
    let with = |suffix: &str| {
        let mut name = path.as_os_str().to_owned();
        name.push(suffix);
        PathBuf::from(name)
    };
    let parts = [
        path.with_extension("r00"),
        path.with_extension("R00"),
        path.with_extension("r01"),
        path.with_extension("R01"),
        with(".001"),
        with(".002"),
    ];
    parts.iter().any(|part| part.symlink_metadata().is_ok())
}

/// What the library knows, without opening the archive: for a preview of many
/// rows. `Ok` is no permission yet; [`may_rename`] looks again when the
/// rename is made.
pub fn known(
    db: &Database,
    archive_id: i64,
    path: &Path,
    mounts: &ArchiveMounts,
) -> crate::Result<Result<(), TitleOnly>> {
    Ok(checked_member(db, archive_id, path, mounts)?.map(|_| ()))
}

/// [`known`], with the member the check matched, when it names one.
fn checked_member(
    db: &Database,
    archive_id: i64,
    path: &Path,
    mounts: &ArchiveMounts,
) -> crate::Result<Result<Option<String>, TitleOnly>> {
    if let Err(why) = named_as_one_archive(path) {
        return Ok(Err(why));
    }
    if mounts.may_serve(path) {
        return Ok(Err(TitleOnly::Mounted));
    }
    let mut worst = TitleOnly::NotIdentified;
    for row in db.library_dat_identities_for_item(archive_id)? {
        if !matches!(
            row.verification_state,
            DatVerificationState::VerifiedSingleMatch { .. }
        ) {
            continue;
        }
        match row.file_state_for_path(path) {
            DiscFileState::Unchanged => {
                return Ok(Ok(row.archive_member.map(|member| member.member_name)));
            }
            DiscFileState::IdentityUncertain(_) => worst = TitleOnly::Remote,
            _ if worst == TitleOnly::NotIdentified => worst = TitleOnly::ChangedSinceCheck,
            _ => {}
        }
    }
    Ok(Err(worst))
}

/// Everything, just before the rename and on a worker: [`known`], the folder,
/// the parts beside it, and the archive's own table of contents.
pub fn may_rename(
    db: &Database,
    archive_id: i64,
    path: &Path,
    platform: &str,
    mounts: &ArchiveMounts,
    cancel: &AtomicBool,
) -> crate::Result<Result<(), TitleOnly>> {
    let member = match checked_member(db, archive_id, path, mounts)? {
        Ok(member) => member,
        Err(why) => return Ok(Err(why)),
    };
    Ok(one_local_game(path, platform, member.as_deref(), cancel))
}

/// Whether the archive at `path` is one whole, local, writable archive with
/// one game of `platform` in it: the member the check matched, if it names one.
fn one_local_game(
    path: &Path,
    platform: &str,
    checked: Option<&str>,
    cancel: &AtomicBool,
) -> Result<(), TitleOnly> {
    let named = named_as_one_archive(path)?;
    // A link is a name for a file that lies elsewhere.
    let regular = path.symlink_metadata().is_ok_and(|meta| meta.is_file());
    if !regular {
        return Err(TitleOnly::Unreadable);
    }
    if has_parts_beside_it(path) {
        return Err(TitleOnly::Split);
    }
    if crate::identity_source::hashing::is_remote(path) {
        return Err(TitleOnly::Remote);
    }
    if !path.parent().is_some_and(may_write_in) {
        return Err(TitleOnly::ReadOnly);
    }
    let listing = list_members(path, cancel).map_err(|error| match error {
        ListError::Unsupported(_) | ListError::Unreadable(_) => TitleOnly::Unreadable,
    })?;
    if listing.format != named {
        return Err(TitleOnly::Unreadable);
    }
    if listing.members.iter().any(|m| m.encrypted || m.is_link) {
        return Err(TitleOnly::Unreadable);
    }
    // No title and no catalogue hint: those would pick one game of several.
    let request = ResolveRequest {
        platform,
        title: None,
        catalogue: None,
        archive_id: None,
    };
    let game = resolve_member(&listing, &request).map_err(|_| TitleOnly::SeveralGames)?;
    if checked.is_some_and(|checked| {
        checked != game.member.name && !game.companions.iter().any(|c| c.name == checked)
    }) {
        return Err(TitleOnly::ChangedSinceCheck);
    }
    let placed = |member: &crate::archive_member::MemberInfo| {
        member.is_dir
            || member.index == game.member.index
            || game.companions.iter().any(|c| c.index == member.index)
            || member.name.rsplit_once('.').is_some_and(|(_, extension)| {
                PAPERS
                    .iter()
                    .any(|paper| extension.eq_ignore_ascii_case(paper))
            })
    };
    if listing.members.iter().all(placed) {
        Ok(())
    } else {
        Err(TitleOnly::SeveralGames)
    }
}

/// Whether this program may change names in `folder` (a read-only mount says no).
fn may_write_in(folder: &Path) -> bool {
    use crate::daedalus::evidence::{PathRole, observe_path_access};
    folder.canonicalize().is_ok_and(|folder| {
        observe_path_access(PathRole::SaveDirectory, &folder).writable == Some(true)
    })
}

#[cfg(test)]
#[path = "single_archive_rename_tests.rs"]
mod tests;
