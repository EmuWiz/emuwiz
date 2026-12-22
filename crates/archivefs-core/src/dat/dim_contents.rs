//! Raw Sharp X68000 disks compared with a catalogue that lists DIM images.
//!
//! A `.dim` file is a 256-byte header followed by the same bytes a raw
//! `.hdm`/`.xdf` image holds. TOSEC lists the DIM images, so a raw image never
//! matched by whole-file hash. Here the header is put in front of the raw
//! image **in memory only**, and the result is compared:
//!
//! - Verified only when header + the person's own disk has exactly the size
//!   and SHA-1 of the catalogue entry. The algorithm says so
//!   ([`ALGORITHM`]); it is never an ordinary whole-file match, so nothing
//!   treats the file as a `.dim` and it keeps its own extension.
//! - A few catalogued images carry a header EmuWiz cannot rebuild. Their
//!   CRC32 still shows which disk it is; that is likely, never verified.
//! - A game on several disks counts only when every disk of it matched
//!   ([`judge_archive`]).
//!
//! The file itself is only read. It is read a second time only when its known
//! CRC32 says that the catalogue has its DIM image.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use md5::Md5;
use sha1::Sha1;
use sha1::digest::Digest;

use super::archive::{ArchiveMemberStatus, ArchivePassCompletion};
use super::audit::{AuditVerdict, KnownFileEvidence, audit_one};
use super::index::DatIndex;
use super::model::DatEcosystem;
use super::sources::audit_run::{
    DatArchiveAudit, DatArchiveMemberAudit, DatAuditOutcome, safe_archive_member_name,
};
use crate::identity_source::hashing::{Crc32, FileFingerprint, HASH_CHUNK_BYTES};
use crate::safe_read::{TrustedRoots, open_bounded_read};

pub const PLATFORM: &str = "Sharp X68000";
/// How a match through the added header is recorded.
pub const ALGORITHM: &str = "SHA-1 with DIM header";
pub const VERIFIED: &str = "Verified: same disk contents as the catalogue's DIM image.";
pub const VERIFIED_DETAIL: &str =
    "Your file is a raw disk image without the DIM header. EmuWiz did not change it.";
/// How a detail begins when only part of a game's disks matched.
pub const PARTLY: &str = "Partly matched: ";

const RAW_EXTENSIONS: [&str; 3] = ["hdm", "xdf", "2hd"];
/// 77 cylinders x 2 sides x 8 sectors x 1024 bytes.
const RAW_SIZE: u64 = 77 * 2 * 8 * 1024;
const HEADER_SIZE: usize = 256;
/// What [`header`] in front of a raw image of [`RAW_SIZE`] does to its CRC32
/// (CRC32 is linear, so it is the same for every disk).
const CRC_CHANGE: u32 = 0x93ef_ae94;
/// The same for the other headers found in the published lists (62 disks of
/// 2,963). Their bytes are not known.
pub(crate) const OTHER_CRC_CHANGES: [u32; 3] = [0xba0c_4533, 0x990a_ccd6, 0x2447_8ef6];

/// The header of a 2HD image: media type 0, all 154 tracks present, the
/// signature, and 0x16 at 0xFE (<https://pc98.org/project/doc/dim.html>).
pub(crate) fn header() -> [u8; HEADER_SIZE] {
    let mut header = [0; HEADER_SIZE];
    header[1..155].fill(1);
    header[0xab..0xb8].copy_from_slice(b"DIFC HEADER  ");
    header[0xfe] = 0x16;
    header
}

pub(crate) fn is_x68000(platform: Option<&str>) -> bool {
    platform.and_then(crate::canonical_platform_for_alias) == Some(PLATFORM)
}

/// Whether the name is one raw images have. The size decides the rest.
pub(crate) fn raw_disk_name(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            RAW_EXTENSIONS
                .iter()
                .any(|raw| extension.eq_ignore_ascii_case(raw))
        })
}

/// `formats` as they count when lists and files are compared by extension: a
/// DIM image and a raw disk can be the same disk.
pub(crate) fn with_raw_disks(mut formats: BTreeSet<String>) -> BTreeSet<String> {
    if formats.contains("dim") {
        formats.extend(RAW_EXTENSIONS.map(String::from));
    }
    formats
}

/// The same the other way round, for the files a person has.
pub(crate) fn with_dim(mut formats: BTreeSet<String>) -> BTreeSet<String> {
    if RAW_EXTENSIONS.iter().any(|raw| formats.contains(*raw)) {
        formats.insert("dim".into());
    }
    formats
}

/// Hashes the header and then everything written to it.
pub(crate) struct WithHeader {
    crc: Crc32,
    md5: Md5,
    sha1: Sha1,
    disk: u64,
}

impl WithHeader {
    fn new() -> Self {
        let mut hashes = Self {
            crc: Crc32::new(),
            md5: Md5::new(),
            sha1: Sha1::new(),
            disk: 0,
        };
        hashes.add(&header());
        hashes
    }

    fn add(&mut self, bytes: &[u8]) {
        self.crc.update(bytes);
        self.md5.update(bytes);
        self.sha1.update(bytes);
    }

    fn finish(self, name: &Path) -> Option<KnownFileEvidence> {
        let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
        (self.disk == RAW_SIZE).then(|| {
            evidence(name)
                .with_crc32(self.crc.finish_hex())
                .with_md5(hex(&self.md5.finalize()))
                .with_sha1(hex(&self.sha1.finalize()))
        })
    }
}

impl Write for WithHeader {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.add(bytes);
        self.disk += bytes.len() as u64;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What the catalogue would be asked about: the DIM image of this disk.
fn evidence(name: &Path) -> KnownFileEvidence {
    let name = name.to_string_lossy().into_owned();
    KnownFileEvidence::new(name.clone(), name).with_size(RAW_SIZE + HEADER_SIZE as u64)
}

/// Compares a disk that matched nothing by its own hashes. `read` hands over
/// the disk's bytes, and is called only when the catalogue has a DIM image
/// with the CRC32 this disk would have. `None`: nothing new was found.
pub(crate) fn compare(
    name: &Path,
    size: u64,
    crc32: &str,
    index: &DatIndex,
    read: impl FnOnce(&mut WithHeader) -> bool,
) -> Option<(AuditVerdict, KnownFileEvidence)> {
    if size != RAW_SIZE || !raw_disk_name(name) {
        return None;
    }
    let crc = u32::from_str_radix(crc32.trim(), 16).ok()?;
    let listed = |change: u32| {
        let value = format!("{:08x}", crc ^ change);
        index
            .lookup_crc32(&value)
            .iter()
            .any(|entry| entry.size_bytes == Some(RAW_SIZE + HEADER_SIZE as u64))
            .then_some(value)
    };
    if listed(CRC_CHANGE).is_none() {
        let known = evidence(name).with_crc32(OTHER_CRC_CHANGES.into_iter().find_map(listed)?);
        let verdict = audit_one(&known, index);
        return matches!(verdict, AuditVerdict::Probable { .. }).then_some((verdict, known));
    }
    let mut hashes = WithHeader::new();
    if !read(&mut hashes) {
        return None;
    }
    let known = hashes.finish(name)?;
    let verdict = match audit_one(&known, index) {
        AuditVerdict::Exact {
            game_name,
            rom_name,
            algorithm,
        } if algorithm.contains("SHA-1") => AuditVerdict::Exact {
            game_name,
            rom_name,
            algorithm: ALGORITHM,
        },
        // An entry without a SHA-1 proves nothing here.
        AuditVerdict::Exact {
            game_name,
            rom_name,
            ..
        }
        | AuditVerdict::Probable {
            game_name,
            rom_name,
        } => AuditVerdict::Probable {
            game_name,
            rom_name,
        },
        AuditVerdict::ExactMultipleCandidates {
            count, game_names, ..
        }
        | AuditVerdict::ProbableMultipleCandidates {
            count, game_names, ..
        } => AuditVerdict::Ambiguous {
            detail: format!(
                "the catalogue lists the same disk {count} times ({})",
                game_names.join(", ")
            ),
        },
        verdict @ AuditVerdict::Ambiguous { .. } => verdict,
        _ => return None,
    };
    Some((verdict, known))
}

/// Hands a loose file's bytes to `hashes`, if it is still the exact file the
/// audit read before.
pub(crate) fn read_file(
    path: &Path,
    trusted: &TrustedRoots,
    cancel: &AtomicBool,
    audited: &FileFingerprint,
    hashes: &mut WithHeader,
) -> bool {
    if FileFingerprint::observe(path).as_ref() != Some(audited) {
        return false;
    }
    let Ok(file) = open_bounded_read(path, trusted) else {
        return false;
    };
    let mut file = file.into_file();
    #[cfg(unix)]
    {
        let same = |opened| {
            audited
                .object
                .as_ref()
                .is_some_and(|stamp| stamp.same_object(&opened))
        };
        if !file.metadata().is_ok_and(same) {
            return false;
        }
    }
    let mut buffer = vec![0_u8; HASH_CHUNK_BYTES];
    loop {
        if cancel.load(Ordering::Relaxed) {
            return false;
        }
        match file.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) if hashes.write_all(&buffer[..read]).is_ok() => {}
            _ => return false,
        }
    }
    FileFingerprint::observe(path).as_ref() == Some(audited)
}

/// Which disk of which game a TOSEC entry is, from its name:
/// `Game (1990)(Maker)(Disk 1 of 2)(Disk A)[a2]`. The label after the number
/// and the mark of an alternate dump differ between the disks of one game;
/// any other mark (cracked, hacked, ...) must be the same on all.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct GameDisks {
    title: String,
    of: u32,
}

/// `None` when the name counts its disks in a way that is not understood.
fn disk_of(name: &str) -> Option<(GameDisks, u32)> {
    let Some(start) = name.find("(Disk ").filter(|_| name.contains(" of ")) else {
        let title = name.to_string();
        return Some((GameDisks { title, of: 1 }, 1));
    };
    let (count, rest) = name[start + "(Disk ".len()..].split_once(')')?;
    let (number, of) = count.split_once(" of ")?;
    let (number, of): (u32, u32) = (number.parse().ok()?, of.parse().ok()?);
    if number == 0 || number > of {
        return None;
    }
    let mut title = name[..start].trim_end().to_string();
    for mark in rest.split('[').skip(1) {
        let mark = mark.split(']').next().unwrap_or(mark);
        let alternate = mark
            .strip_prefix('a')
            .is_some_and(|n| n.chars().all(|c| c.is_ascii_digit()));
        if !alternate {
            title.push_str(&format!("[{mark}]"));
        }
    }
    Some((GameDisks { title, of }, number))
}

fn numbers(numbers: &[u32]) -> String {
    let list: Vec<String> = numbers.iter().map(u32::to_string).collect();
    let word = if numbers.len() == 1 { "disk" } else { "disks" };
    format!("{word} {}", list.join(", "))
}

/// What an archive with X68000 disks is according to a TOSEC catalogue, and
/// the member that stands for it. TOSEC lists every disk as an entry of its
/// own, so the disks are counted here. `None`: nothing can be said, or the
/// archive holds several whole games.
pub(crate) fn judge_archive<'a>(
    outcome: &DatAuditOutcome,
    archive: &'a DatArchiveAudit,
) -> Option<(&'a DatArchiveMemberAudit, AuditVerdict)> {
    if !is_x68000(outcome.platform.as_deref())
        || outcome.catalogue_ecosystem != Some(DatEcosystem::Tosec)
        || archive.completion != ArchivePassCompletion::Complete
        || archive.outer_identity.is_none()
    {
        return None;
    }
    let mut games: BTreeMap<GameDisks, BTreeSet<u32>> = BTreeMap::new();
    let mut first: Option<(u32, &DatArchiveMemberAudit)> = None;
    let mut likely = Vec::new();
    let mut unlisted = Vec::new();
    for member in &archive.members {
        let name = member.evidence.member_name_display.as_str();
        if member.evidence.is_nested_archive || !safe_archive_member_name(name) {
            return None;
        }
        match (&member.evidence.status, &member.verdict) {
            (ArchiveMemberStatus::EmptyFile, _) => {}
            (
                ArchiveMemberStatus::HashComplete,
                Some(
                    verdict @ (AuditVerdict::Exact { game_name, .. }
                    | AuditVerdict::Probable { game_name, .. }),
                ),
            ) => {
                let (game, number) = disk_of(game_name)?;
                games.entry(game).or_default().insert(number);
                if matches!(verdict, AuditVerdict::Probable { .. }) {
                    likely.push(name);
                }
                if first.is_none_or(|(known, _)| number < known) {
                    first = Some((number, member));
                }
            }
            (ArchiveMemberStatus::HashComplete, Some(AuditVerdict::Ambiguous { detail })) => {
                let detail = format!("{name}: {detail}");
                return Some((member, AuditVerdict::Ambiguous { detail }));
            }
            (
                ArchiveMemberStatus::HashComplete,
                Some(AuditVerdict::NotInDat | AuditVerdict::NoUsableEvidence),
            ) => {
                if !super::library_identity_projection::is_ancillary_name(name) {
                    unlisted.push(name);
                }
            }
            _ => return None,
        }
    }
    let (_, member) = first?;
    let whole = |(game, disks): (&GameDisks, &BTreeSet<u32>)| disks.len() == game.of as usize;
    if unlisted.is_empty() && games.iter().all(whole) {
        if games.len() > 1 {
            return None;
        }
        let verdict = match member.verdict.clone()? {
            AuditVerdict::Exact {
                game_name,
                rom_name,
                ..
            } if !likely.is_empty() => AuditVerdict::Probable {
                game_name,
                rom_name,
            },
            verdict => verdict,
        };
        return Some((member, verdict));
    }
    let mut parts: Vec<String> = games
        .iter()
        .map(|(game, disks)| {
            let here: Vec<u32> = disks.iter().copied().collect();
            let missing: Vec<u32> = (1..=game.of).filter(|n| !disks.contains(n)).collect();
            if missing.is_empty() {
                format!("{}: all {} disk(s) match", game.title, game.of)
            } else {
                format!(
                    "{}: {} of {} match, {} not found",
                    game.title,
                    numbers(&here),
                    game.of,
                    numbers(&missing)
                )
            }
        })
        .collect();
    if !likely.is_empty() {
        parts.push(format!("only likely: {}", likely.join(", ")));
    }
    if !unlisted.is_empty() {
        parts.push(format!("not in this catalogue: {}", unlisted.join(", ")));
    }
    let detail = format!("{PARTLY}{}.", parts.join("; "));
    Some((member, AuditVerdict::Ambiguous { detail }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_header_changes_every_crc_the_same_way() {
        for seed in [0_u8, 7] {
            let disk: Vec<u8> = (0..RAW_SIZE)
                .map(|i| (i as u8).wrapping_mul(seed))
                .collect();
            let mut raw = Crc32::new();
            raw.update(&disk);
            let raw = u32::from_str_radix(&raw.finish_hex(), 16).unwrap();
            let mut dim = Crc32::new();
            dim.update(&header());
            dim.update(&disk);
            let dim = u32::from_str_radix(&dim.finish_hex(), 16).unwrap();
            assert_eq!(raw ^ dim, CRC_CHANGE);
        }
    }

    #[test]
    fn the_disks_of_one_game_are_told_from_other_games() {
        let of = |name: &str| disk_of(name);
        let (game, number) = of("Game (1990)(Maker)(Disk 1 of 2)(Disk A)[a2]").unwrap();
        assert_eq!(
            (game.title.as_str(), game.of, number),
            ("Game (1990)(Maker)", 2, 1)
        );
        assert_eq!(
            of("Game (1990)(Maker)(Disk 2 of 2)(Disk B)").unwrap().0,
            game
        );
        for other in [
            "Game (1990)(Maker)(Disk 2 of 2)[cr X]",
            "Game (1991)(Maker)(Disk 2 of 2)",
            "Game (1990)(Maker)(Disk 2 of 3)",
        ] {
            assert_ne!(of(other).unwrap().0, game, "{other}");
        }
        assert_eq!(of("Game (1990)(Maker)[a]").unwrap().0.of, 1);
        assert_eq!(of("Game (1990)(Maker)(Disk 1 & 2 of 2)"), None);
    }
}
