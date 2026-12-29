//! What a ZIP's own index says about the disc image in it, read without
//! opening the image: at most three small reads, whatever the archive's size.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

/// A full-size original Xbox disc image.
const XBOX_DISC_BYTES: u64 = 7_825_162_240;
/// Full-size Xbox 360 disc images (two XGD2 layouts and XGD3).
const XBOX_360_DISC_BYTES: [u64; 3] = [7_835_492_352, 7_838_695_424, 8_738_846_720];
/// An archive with more entries than this is not a single zipped disc.
pub const MAX_ONE_DISC_ENTRIES: usize = 8;

/// The console a full-size disc image is laid out for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum XboxDisc {
    Xbox,
    Xbox360,
}

/// The console whose full disc images have exactly this size. It says what
/// the disc is made for, never which game it is.
#[must_use]
pub fn xbox_disc_of_size(bytes: u64) -> Option<XboxDisc> {
    if bytes == XBOX_DISC_BYTES {
        Some(XboxDisc::Xbox)
    } else if XBOX_360_DISC_BYTES.contains(&bytes) {
        Some(XboxDisc::Xbox360)
    } else {
        None
    }
}

/// The one Xbox or Xbox 360 disc image in the ZIP at `path`. `None` when the
/// ZIP could not be looked into, `Some(None)` when it holds no such image.
#[must_use]
pub fn xbox_disc_in_zip(path: &Path) -> Option<Option<XboxDisc>> {
    let mut file =
        crate::safe_read::open_bounded_read(path, &crate::safe_read::TrustedRoots::none())
            .ok()?
            .into_file();
    let members = zip_index(&mut file, MAX_ONE_DISC_ENTRIES)?;
    let mut discs = members.iter().filter(|(name, _)| {
        Path::new(name)
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("iso"))
    });
    Some(match (discs.next(), discs.next()) {
        (Some((_, bytes)), None) => xbox_disc_of_size(*bytes),
        _ => None,
    })
}

/// The index at the end of a ZIP is at most this large here; a longer one is
/// not a single zipped disc.
const MAX_ZIP_INDEX_BYTES: u64 = 256 * 1024;
/// The end record with the longest allowed comment, plus the ZIP64 locator.
const ZIP_TAIL_BYTES: u64 = 22 + 65_535 + 20;

fn le32(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from(u32::from_le_bytes(
        bytes.get(at..at + 4)?.try_into().ok()?,
    )))
}

fn le64(bytes: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?))
}

fn le16(bytes: &[u8], at: usize) -> Option<usize> {
    Some(usize::from(u16::from_le_bytes(
        bytes.get(at..at + 2)?.try_into().ok()?,
    )))
}

fn read_at(file: &mut File, offset: u64, length: u64) -> Option<Vec<u8>> {
    let mut bytes = vec![0_u8; usize::try_from(length).ok()?];
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

/// Each member's name and uncompressed size, from the ZIP's index alone: the
/// file's tail, then the index it points to (ZIP64 included). `None` for a
/// longer index than one disc has, or one that cannot be read.
pub fn zip_index(file: &mut File, max_entries: usize) -> Option<Vec<(String, u64)>> {
    let length = file.metadata().ok()?.len();
    let tail_start = length.saturating_sub(ZIP_TAIL_BYTES);
    let tail = read_at(file, tail_start, length - tail_start)?;
    let end = tail
        .windows(4)
        .rposition(|window| window == b"PK\x05\x06")?;
    let mut entries = le16(&tail, end + 10)? as u64;
    let mut index_bytes = le32(&tail, end + 12)?;
    let mut index_offset = le32(&tail, end + 16)?;
    if entries == 0xffff || index_bytes == 0xffff_ffff || index_offset == 0xffff_ffff {
        let locator = end.checked_sub(20)?;
        if tail.get(locator..locator + 4)? != b"PK\x06\x07" {
            return None;
        }
        let record = read_at(file, le64(&tail, locator + 8)?, 56)?;
        if record.get(..4)? != b"PK\x06\x06" {
            return None;
        }
        entries = le64(&record, 32)?;
        index_bytes = le64(&record, 40)?;
        index_offset = le64(&record, 48)?;
    }
    if entries > max_entries as u64 || index_bytes > MAX_ZIP_INDEX_BYTES {
        return None;
    }
    let index = read_at(file, index_offset, index_bytes)?;
    let mut members = Vec::new();
    let mut at = 0;
    for _ in 0..entries {
        if index.get(at..at + 4)? != b"PK\x01\x02" {
            return None;
        }
        let mut bytes = le32(&index, at + 24)?;
        let (name_length, extra_length, comment_length) = (
            le16(&index, at + 28)?,
            le16(&index, at + 30)?,
            le16(&index, at + 32)?,
        );
        let name = String::from_utf8_lossy(index.get(at + 46..at + 46 + name_length)?).into_owned();
        if bytes == 0xffff_ffff {
            // ZIP64: the real size is the first value of extra field 0x0001.
            let extra = index.get(at + 46 + name_length..at + 46 + name_length + extra_length)?;
            let mut field = 0;
            loop {
                let (id, size) = (le16(extra, field)?, le16(extra, field + 2)?);
                if id == 0x0001 {
                    bytes = le64(extra, field + 4)?;
                    break;
                }
                field += 4 + size;
            }
        }
        members.push((name, bytes));
        at += 46 + name_length + extra_length + comment_length;
    }
    Some(members)
}

#[cfg(test)]
pub(crate) fn zip64_with_one_disc(path: &Path, disc_bytes: u64) {
    let name = b"Game (Europe).iso";
    let mut extra = vec![0x01, 0x00, 16, 0];
    extra.extend(disc_bytes.to_le_bytes());
    extra.extend(1_000_u64.to_le_bytes());
    let mut entry = b"PK\x01\x02".to_vec();
    entry.extend([0_u8; 16]);
    entry.extend(0xffff_ffff_u32.to_le_bytes());
    entry.extend(0xffff_ffff_u32.to_le_bytes());
    entry.extend((name.len() as u16).to_le_bytes());
    entry.extend((extra.len() as u16).to_le_bytes());
    entry.extend([0_u8; 14]);
    entry.extend(name);
    entry.extend(&extra);
    let data = vec![0_u8; 1_000];
    let index_offset = data.len() as u64;
    let mut record = b"PK\x06\x06".to_vec();
    record.extend(44_u64.to_le_bytes());
    record.extend([0_u8; 12]);
    record.extend(1_u64.to_le_bytes());
    record.extend(1_u64.to_le_bytes());
    record.extend((entry.len() as u64).to_le_bytes());
    record.extend(index_offset.to_le_bytes());
    let mut locator = b"PK\x06\x07".to_vec();
    locator.extend(0_u32.to_le_bytes());
    locator.extend((index_offset + entry.len() as u64).to_le_bytes());
    locator.extend(1_u32.to_le_bytes());
    let mut end = b"PK\x05\x06".to_vec();
    end.extend([0_u8; 4]);
    end.extend(0xffff_u16.to_le_bytes());
    end.extend(0xffff_u16.to_le_bytes());
    end.extend(0xffff_ffff_u32.to_le_bytes());
    end.extend(0xffff_ffff_u32.to_le_bytes());
    end.extend(0_u16.to_le_bytes());
    std::fs::write(path, [data, entry, record, locator, end].concat()).unwrap();
}
