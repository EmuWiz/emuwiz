//! One rule for "nobody but the person running EmuWiz can change this file or
//! folder".
//!
//! True only when all of these hold:
//! - the owner is the effective user (root may own it only where the caller
//!   accepts system files, and then nobody at all may have group or world
//!   write);
//! - it is not writable by everyone;
//! - it is writable by its group only when that group is the person's own
//!   effective group, shown private (no other member listed, no other account
//!   has it as its primary group; a missing or unreadable line shows nothing
//!   and refuses), and the object carries no access-control list (a named
//!   entry could let another account write although the group is private).
//!
//! Callers say which of these failed, so a sentence is only ever as strong as
//! what was shown: "other users can write" only when it is true, and "could
//! not confirm" when it is only unproven.

use std::os::unix::fs::MetadataExt;
use std::os::unix::io::AsRawFd;
use std::path::{Path, PathBuf};

/// Owner, group and permission bits of the object being judged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Facts {
    pub owner: u32,
    pub group: u32,
    pub mode: u32,
}

impl Facts {
    pub(crate) fn of(metadata: &std::fs::Metadata) -> Self {
        Self {
            owner: metadata.uid(),
            group: metadata.gid(),
            mode: metadata.mode(),
        }
    }
}

/// Whether the object carries an access-control list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Acl {
    /// No access list (also "not supported here").
    Absent,
    Present,
    /// Looking failed for another reason: nothing is shown.
    Unknown,
}

/// The effective user and group the rule is judged for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Who {
    pub user: u32,
    pub group: u32,
}

impl Who {
    pub(crate) fn this_process() -> Self {
        // SAFETY: plain id lookups with no preconditions.
        unsafe {
            Self {
                user: libc::geteuid(),
                group: libc::getegid(),
            }
        }
    }
}

/// The group and passwd files a group is proven private from. Injectable, so
/// tests (and the writer gate's fake process table) carry their own.
#[derive(Clone, Debug)]
pub(crate) struct Accounts {
    pub group_file: PathBuf,
    pub passwd_file: PathBuf,
}

impl Accounts {
    pub(crate) fn system() -> Self {
        Self {
            group_file: PathBuf::from("/etc/group"),
            passwd_file: PathBuf::from("/etc/passwd"),
        }
    }
}

/// The id a jail or container shows for an owner it has no mapping for.
const OVERFLOW_ID: u32 = 65534;

/// What the rule found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// Nobody but the person (and root) can change it.
    OnlyYou,
    /// Another account owns it (and the caller does not accept root here).
    OtherOwner,
    /// The owner shows as the overflow id (what a jail or container shows
    /// for root): who owns it cannot be told from in here, which is not the
    /// same as it being unsafe.
    OwnerNotShown,
    /// Everyone can write to it, or root's file is group- or world-writable.
    WorldWritable,
    /// Its group can write and that group is not the person's own, or it
    /// provably has other members.
    SharedGroup,
    /// Its group can write; the person's own group could not be shown to be
    /// theirs alone (account files unreadable or no entry for it).
    GroupNotShown,
    /// Its group can write and it carries an access list.
    HasAccessList,
    /// Its group can write; the access list could not be looked at.
    AccessListNotShown,
}

impl Verdict {
    pub(crate) fn is_safe(self) -> bool {
        self == Self::OnlyYou
    }

    /// True when it is shown that someone else can write; false when it is
    /// only unproven that they cannot.
    pub(crate) fn others_can_write(self) -> bool {
        matches!(
            self,
            Self::OtherOwner | Self::WorldWritable | Self::SharedGroup | Self::HasAccessList
        )
    }
}

/// The rule itself, on explicit facts. `acl` is looked at only when the group
/// can write (an access list's mask is the group bits, so without group write
/// no named entry can write either). `root_ok`: the caller accepts files owned
/// by root, provided nobody else can write to them.
pub(crate) fn judge(
    facts: Facts,
    acl: impl FnOnce() -> Acl,
    root_ok: bool,
    who: Who,
    accounts: &Accounts,
) -> Verdict {
    if facts.owner == OVERFLOW_ID && who.user != OVERFLOW_ID {
        return Verdict::OwnerNotShown;
    }
    if facts.owner == 0 && who.user != 0 {
        if !root_ok {
            return Verdict::OtherOwner;
        }
        return if facts.mode & 0o022 == 0 {
            Verdict::OnlyYou
        } else {
            Verdict::WorldWritable
        };
    }
    if facts.owner != who.user {
        return Verdict::OtherOwner;
    }
    if facts.mode & 0o002 != 0 {
        return Verdict::WorldWritable;
    }
    if facts.mode & 0o020 == 0 {
        return Verdict::OnlyYou;
    }
    if facts.group != who.group {
        return Verdict::SharedGroup;
    }
    match group_is_private(who.group, who.user, accounts) {
        Private::No => return Verdict::SharedGroup,
        Private::NotShown => return Verdict::GroupNotShown,
        Private::Yes => {}
    }
    match acl() {
        Acl::Absent => Verdict::OnlyYou,
        Acl::Present => Verdict::HasAccessList,
        Acl::Unknown => Verdict::AccessListNotShown,
    }
}

/// [`judge`] for a path, as this process.
pub(crate) fn judge_path(path: &Path, root_ok: bool) -> Verdict {
    match std::fs::metadata(path) {
        Ok(metadata) => judge(
            Facts::of(&metadata),
            || acl_of_path(path),
            root_ok,
            Who::this_process(),
            &Accounts::system(),
        ),
        Err(_) => Verdict::AccessListNotShown,
    }
}

/// [`judge`] for an open file or folder, from its descriptor, as this process.
pub(crate) fn judge_open_file(file: &std::fs::File, root_ok: bool) -> Verdict {
    match file.metadata() {
        Ok(metadata) => judge(
            Facts::of(&metadata),
            || acl_of_fd(file),
            root_ok,
            Who::this_process(),
            &Accounts::system(),
        ),
        Err(_) => Verdict::AccessListNotShown,
    }
}

const ACL_ATTRIBUTE: &[u8] = b"system.posix_acl_access\0";

fn acl_from(result: isize) -> Acl {
    if result >= 0 {
        return Acl::Present;
    }
    match std::io::Error::last_os_error().raw_os_error() {
        // No such attribute, or the filesystem has none: no access list.
        Some(libc::ENODATA | libc::ENOTSUP) => Acl::Absent,
        _ => Acl::Unknown,
    }
}

pub(crate) fn acl_of_path(path: &Path) -> Acl {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c_path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return Acl::Unknown;
    };
    // SAFETY: both strings are NUL-terminated; a null buffer of size 0 only
    // asks for the attribute's size.
    let result = unsafe {
        libc::getxattr(
            c_path.as_ptr(),
            ACL_ATTRIBUTE.as_ptr().cast(),
            std::ptr::null_mut(),
            0,
        )
    };
    acl_from(result)
}

pub(crate) fn acl_of_fd(file: &impl AsRawFd) -> Acl {
    // Through the descriptor's own link, so it also works for a descriptor
    // opened only to name the object (O_PATH), which `fgetxattr` refuses.
    acl_of_path(Path::new(&format!("/proc/self/fd/{}", file.as_raw_fd())))
}

enum Private {
    Yes,
    No,
    NotShown,
}

/// A user-private group: no other member is listed for it in the group file
/// and no other account has it as its primary group. Unreadable files, or no
/// entry for the group, mean it cannot be shown.
fn group_is_private(gid: u32, uid: u32, accounts: &Accounts) -> Private {
    let (Ok(groups), Ok(passwd)) = (
        std::fs::read_to_string(&accounts.group_file),
        std::fs::read_to_string(&accounts.passwd_file),
    ) else {
        return Private::NotShown;
    };
    let own_name = passwd.lines().find_map(|line| {
        let f: Vec<&str> = line.split(':').collect();
        (f.len() >= 4 && f[2].parse() == Ok(uid)).then_some(f[0])
    });
    let Some(own_name) = own_name else {
        return Private::NotShown;
    };
    let mut listed = false;
    for line in groups.lines() {
        let f: Vec<&str> = line.split(':').collect();
        if f.len() >= 4 && f[2].parse() == Ok(gid) {
            listed = true;
            if f[3]
                .split(',')
                .any(|member| !member.is_empty() && member != own_name)
            {
                return Private::No;
            }
        }
    }
    let others_with_primary = passwd.lines().any(|line| {
        let f: Vec<&str> = line.split(':').collect();
        f.len() >= 4 && f[3].parse() == Ok(gid) && f[2].parse() != Ok(uid)
    });
    if others_with_primary {
        Private::No
    } else if listed {
        Private::Yes
    } else {
        Private::NotShown
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ME: u32 = 1000;
    const MY_GROUP: u32 = 1000;
    const WHO: Who = Who {
        user: ME,
        group: MY_GROUP,
    };

    /// Fake account files: the person `me` (1000, primary group 1000) and
    /// whatever extra lines a test adds.
    fn accounts(extra_group: &str, extra_passwd: &str) -> (tempfile::TempDir, Accounts) {
        let dir = tempfile::tempdir().unwrap();
        let group = dir.path().join("group");
        let passwd = dir.path().join("passwd");
        std::fs::write(&group, format!("me:x:1000:\n{extra_group}")).unwrap();
        std::fs::write(
            &passwd,
            format!("me:x:1000:1000::/home/me:/bin/sh\n{extra_passwd}"),
        )
        .unwrap();
        (
            dir,
            Accounts {
                group_file: group,
                passwd_file: passwd,
            },
        )
    }

    fn facts(owner: u32, group: u32, mode: u32) -> Facts {
        Facts { owner, group, mode }
    }

    fn judged(f: Facts, acl: Acl, root_ok: bool, accounts: &Accounts) -> Verdict {
        judge(f, || acl, root_ok, WHO, accounts)
    }

    #[test]
    fn a_755_file_of_mine_is_only_mine() {
        let (_dir, a) = accounts("", "");
        let v = judged(facts(ME, MY_GROUP, 0o755), Acl::Absent, false, &a);
        assert_eq!(v, Verdict::OnlyYou);
    }

    #[test]
    fn a_775_file_with_my_private_group_is_only_mine() {
        let (_dir, a) = accounts("", "");
        let v = judged(facts(ME, MY_GROUP, 0o775), Acl::Absent, false, &a);
        assert_eq!(v, Verdict::OnlyYou);
    }

    #[test]
    fn a_775_file_whose_group_lists_another_member_is_shared() {
        let dir = tempfile::tempdir().unwrap();
        let group = dir.path().join("group");
        let passwd = dir.path().join("passwd");
        std::fs::write(&group, "me:x:1000:guest\n").unwrap();
        std::fs::write(&passwd, "me:x:1000:1000::/home/me:/bin/sh\n").unwrap();
        let a = Accounts {
            group_file: group,
            passwd_file: passwd,
        };
        let v = judged(facts(ME, MY_GROUP, 0o775), Acl::Absent, false, &a);
        assert_eq!(v, Verdict::SharedGroup);
        assert!(v.others_can_write());
    }

    #[test]
    fn a_775_file_whose_group_is_another_accounts_primary_group_is_shared() {
        let (_dir, a) = accounts("", "guest:x:1001:1000::/home/guest:/bin/sh\n");
        let v = judged(facts(ME, MY_GROUP, 0o775), Acl::Absent, false, &a);
        assert_eq!(v, Verdict::SharedGroup);
    }

    #[test]
    fn a_775_file_with_an_unreadable_group_file_is_not_shown_and_refused() {
        let accounts = Accounts {
            group_file: PathBuf::from("/nonexistent/group"),
            passwd_file: PathBuf::from("/nonexistent/passwd"),
        };
        let v = judged(facts(ME, MY_GROUP, 0o775), Acl::Absent, false, &accounts);
        assert_eq!(v, Verdict::GroupNotShown);
        assert!(!v.is_safe());
        assert!(!v.others_can_write());
    }

    #[test]
    fn a_777_file_is_refused() {
        let (_dir, a) = accounts("", "");
        let v = judged(facts(ME, MY_GROUP, 0o777), Acl::Absent, false, &a);
        assert_eq!(v, Verdict::WorldWritable);
    }

    #[test]
    fn an_owner_shown_as_the_overflow_id_is_refused_as_not_identifiable() {
        let (_dir, a) = accounts("", "");
        let v = judged(facts(65534, MY_GROUP, 0o755), Acl::Absent, true, &a);
        assert_eq!(v, Verdict::OwnerNotShown);
        assert!(!v.is_safe());
        assert!(!v.others_can_write());
    }

    #[test]
    fn a_file_of_another_owner_is_refused() {
        let (_dir, a) = accounts("", "");
        let v = judged(facts(1001, MY_GROUP, 0o755), Acl::Absent, false, &a);
        assert_eq!(v, Verdict::OtherOwner);
    }

    #[test]
    fn a_root_755_file_passes_only_where_the_caller_allows_root() {
        let (_dir, a) = accounts("", "");
        assert_eq!(
            judged(facts(0, 0, 0o755), Acl::Absent, true, &a),
            Verdict::OnlyYou
        );
        assert_eq!(
            judged(facts(0, 0, 0o755), Acl::Absent, false, &a),
            Verdict::OtherOwner
        );
    }

    #[test]
    fn a_root_775_file_is_refused_even_where_root_is_allowed() {
        let (_dir, a) = accounts("", "");
        let v = judged(facts(0, 0, 0o775), Acl::Absent, true, &a);
        assert_eq!(v, Verdict::WorldWritable);
    }

    #[test]
    fn a_775_file_with_my_private_group_and_an_access_list_is_refused() {
        let (_dir, a) = accounts("", "");
        let v = judged(facts(ME, MY_GROUP, 0o775), Acl::Present, false, &a);
        assert_eq!(v, Verdict::HasAccessList);
        let v = judged(facts(ME, MY_GROUP, 0o775), Acl::Unknown, false, &a);
        assert_eq!(v, Verdict::AccessListNotShown);
        assert!(!v.others_can_write());
    }

    #[test]
    fn the_access_list_is_only_looked_at_when_the_group_can_write() {
        let (_dir, a) = accounts("", "");
        let v = judge(
            facts(ME, MY_GROUP, 0o755),
            || panic!("no need to look"),
            false,
            WHO,
            &a,
        );
        assert_eq!(v, Verdict::OnlyYou);
    }

    #[cfg(unix)]
    #[test]
    fn a_real_file_without_an_access_list_reads_as_absent() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f");
        std::fs::write(&file, b"x").unwrap();
        assert_eq!(acl_of_path(&file), Acl::Absent);
        let open = std::fs::File::open(&file).unwrap();
        assert_eq!(acl_of_fd(&open), Acl::Absent);
    }
}
