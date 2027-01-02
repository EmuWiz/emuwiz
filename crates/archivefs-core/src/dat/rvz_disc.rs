//! The GameCube disc inside an `.rvz` file, hashed as a catalogue lists it.
//!
//! Redump lists a GameCube disc as one `.iso`. Dolphin's `.rvz` holds the same
//! disc in compressed pieces and leaves out the filler the disc was padded
//! with, keeping only the numbers the filler is made from. Here the disc is put
//! together again piece by piece and hashed; nothing is written anywhere.
//!
//! The file is not trusted. Every size it states is compared with what a
//! GameCube disc can hold before memory is taken, one piece is held at a time,
//! and anything that does not add up is a refusal, never a shorter disc. The
//! `nod` crate reads this format too, but it takes the sizes of a piece's parts
//! from inside the compressed data without a limit, so it is used only to
//! compare with in the tests. A wrong disc cannot verify anything either way:
//! only the exact SHA-1 of the whole disc counts.
//!
//! Left out, and never guessed: Wii discs in `.rvz`, and `.wbfs`.
//!
//! Format: Dolphin's `docs/WiaAndRvz.md` (CC0).

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use md5::Md5;
use sha1::Sha1;
use sha1::digest::Digest;

use crate::chd_redump::{ObservedTrack, SubchannelState, TrackHashes};
use crate::dat::model::DatGameEntry;
use crate::identity_source::hashing::Crc32;

/// The system this reads discs of.
pub const PLATFORM: &str = "GameCube";

/// The saved reason when the disc inside could not be put together. Never
/// used for a disc that was read and is in no list.
pub const NOT_READ: &str = "Could not be read: this .rvz file is damaged, cut short or does not hold a GameCube disc EmuWiz can read";

/// The same, as the rest of a sentence.
pub const NOT_READ_CAUSE: &str = "this .rvz file could not be read: it is damaged, cut short or does not hold a GameCube disc EmuWiz can read";

/// The saved reason when nothing is wrong with the file, but EmuWiz does not
/// read its kind. Never said to be damage.
pub const NOT_SUPPORTED: &str = "Not compared: EmuWiz does not read this kind of .rvz file yet (a Wii disc, or packed by another method)";

/// The same, as the rest of a sentence.
pub const NOT_SUPPORTED_CAUSE: &str =
    "EmuWiz does not read this kind of .rvz file yet (a Wii disc, or packed by another method)";

/// A GameCube disc is never larger.
const LARGEST_DISC: u64 = 1_459_978_240;
/// Filler starts anew, and raw data is laid out, in blocks of this size.
const SECTOR: u64 = 0x8000;
const SMALLEST_PIECE: u64 = SECTOR;
const LARGEST_PIECE: u64 = 2 * 1024 * 1024;
const FILE_HEADER: usize = 0x48;
const DISC_HEADER: usize = 0xdc;
/// The start of the disc, kept in the header as well.
const DISC_START: usize = 0x80;
const SPAN_ENTRY: usize = 24;
const PIECE_ENTRY: usize = 12;
/// A GameCube disc is one span; a few more are allowed for.
const MOST_SPANS: u64 = 64;

/// Whether `path` is named as an `.rvz` file.
pub fn is_rvz(path: &Path) -> bool {
    path.extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("rvz"))
}

/// Whether `path` is a disc this reads, as its name and system say.
pub fn is_gamecube_rvz(path: &Path, platform: Option<&str>) -> bool {
    is_rvz(path) && platform == Some(PLATFORM)
}

/// Whether these entries list discs as Redump does (`.iso`), so the disc in an
/// `.rvz` file can be compared with them. A list of `.rvz` files themselves is
/// compared with the file as it is.
pub fn lists_discs(games: &[DatGameEntry]) -> bool {
    let lists = |wanted: &[&str]| {
        games.iter().flat_map(|game| &game.roms).any(|rom| {
            Path::new(&rom.name)
                .extension()
                .is_some_and(|extension| wanted.iter().any(|w| extension.eq_ignore_ascii_case(w)))
        })
    };
    lists(&["iso", "gcm"]) && !lists(&["rvz"])
}

/// Why the disc in a file has no hashes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RvzRefusal {
    /// Stopped; nothing about the file is concluded.
    Cancelled,
    /// The storage failed during the read. It says nothing about the file,
    /// which is read again later.
    Storage(String),
    /// A kind of `.rvz` this does not read, and which; no fault of the file.
    NotSupported(&'static str),
    /// It could not be put together, and why (for the log and the tests).
    NotRead(String),
}

fn bad<T>(why: impl Into<String>) -> Result<T, RvzRefusal> {
    Err(RvzRefusal::NotRead(why.into()))
}

/// A failed read or seek. Every read stays within the length the file
/// was seen to have, so an early end is the storage's doing too.
fn storage(what: &'static str) -> impl Fn(std::io::Error) -> RvzRefusal {
    move |error| RvzRefusal::Storage(format!("{what}: {error}"))
}

fn be32(bytes: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(bytes[at..at + 4].try_into().expect("four bytes"))
}

fn be64(bytes: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
}

fn hex(bytes: impl AsRef<[u8]>) -> String {
    let bytes = bytes.as_ref().iter();
    bytes.map(|byte| format!("{byte:02x}")).collect()
}

/// The disc in `file` as the one file a catalogue lists.
pub(crate) fn read_gamecube_disc(
    file: &mut (impl Read + Seek),
    cancel: &AtomicBool,
) -> Result<ObservedTrack, RvzRefusal> {
    let (mut crc, mut md5, mut sha1) = (Crc32::new(), Md5::new(), Sha1::new());
    let size = each_piece(file, cancel, &mut |piece| {
        crc.update(piece);
        md5.update(piece);
        sha1.update(piece);
    })?;
    let sha1 = hex(sha1.finalize());
    Ok(ObservedTrack {
        number: 1,
        track_type: "DVD".into(),
        mode: "DVD".into(),
        form: None,
        // At most 712,880.
        frames: (size / 2048) as u32,
        pregap: None,
        subchannel: SubchannelState::Absent,
        hashes: Some(TrackHashes {
            crc32: Some(crc.finish_hex()),
            md5: Some(hex(md5.finalize())),
            sha1: Some(sha1.clone()),
        }),
        file_sha1s: vec![sha1],
        unsupported_reason: None,
    })
}

/// A part of the disc whose pieces follow each other.
struct Span {
    start: u64,
    end: u64,
    first_piece: usize,
}

/// Gives the whole disc in order, piece by piece, and returns its size.
fn each_piece(
    file: &mut (impl Read + Seek),
    cancel: &AtomicBool,
    give: &mut dyn FnMut(&[u8]),
) -> Result<u64, RvzRefusal> {
    let length = file.seek(SeekFrom::End(0)).map_err(storage("its size"))?;
    if length < (FILE_HEADER + DISC_HEADER) as u64 {
        return bad("shorter than its own header");
    }
    let mut header = [0_u8; FILE_HEADER + DISC_HEADER];
    file.seek(SeekFrom::Start(0))
        .map_err(storage("its start"))?;
    file.read_exact(&mut header)
        .map_err(storage("its header"))?;
    let (head, disc) = header.split_at(FILE_HEADER);
    if head[..4] != *b"RVZ\x01" {
        return bad("not an RVZ file");
    }
    if Sha1::digest(&head[..0x34])[..] != head[0x34..0x48] {
        return bad("its header is damaged");
    }
    if be32(head, 0x0c) as usize != DISC_HEADER {
        return Err(RvzRefusal::NotSupported("another version"));
    }
    if Sha1::digest(disc)[..] != head[0x10..0x24] {
        return bad("its disc header is damaged");
    }
    // The kind first: a Wii disc has another size, and no fault.
    match be32(disc, 0) {
        1 => {}
        2 => return Err(RvzRefusal::NotSupported("a Wii disc")),
        _ => return bad("neither a GameCube nor a Wii disc"),
    }
    let size = be64(head, 0x24);
    if !(SECTOR..=LARGEST_DISC).contains(&size) {
        return bad("its disc is not the size of a GameCube disc");
    }
    if be64(head, 0x2c) != length {
        return bad("the file is not as long as it says");
    }
    if be32(disc, 0x90) != 0 {
        return bad("a GameCube disc with Wii parts");
    }
    let zstd = match be32(disc, 4) {
        0 => false,
        5 => true,
        2..=4 => return Err(RvzRefusal::NotSupported("bzip2, LZMA or LZMA2")),
        _ => return bad("packed by a method that does not exist"),
    };
    let piece_size = u64::from(be32(disc, 0x0c));
    if piece_size > LARGEST_PIECE && piece_size.is_multiple_of(LARGEST_PIECE) {
        return Err(RvzRefusal::NotSupported("pieces larger than 2 MiB"));
    }
    if !(SMALLEST_PIECE..=LARGEST_PIECE).contains(&piece_size) || !piece_size.is_power_of_two() {
        return bad("its pieces have a size that is not allowed");
    }
    let spans = u64::from(be32(disc, 0xb4));
    let pieces = u64::from(be32(disc, 0xc4));
    if spans == 0 || spans > MOST_SPANS || pieces > size.div_ceil(piece_size) + spans {
        return bad("it lists more pieces than its disc has");
    }
    let table = |file: &mut _, at, stored: u32, wanted: usize| {
        let stored = stored_part(file, length, at, u64::from(stored), (wanted + 4096) as u64)?;
        let table = if zstd {
            unpacked(&stored, wanted)?
        } else {
            stored
        };
        match table.len() == wanted {
            true => Ok(table),
            false => bad("one of its lists is not as long as it says"),
        }
    };
    let span_table = table(
        file,
        be64(disc, 0xb8),
        be32(disc, 0xc0),
        spans as usize * SPAN_ENTRY,
    )?;
    let piece_table = table(
        file,
        be64(disc, 0xc8),
        be32(disc, 0xd0),
        pieces as usize * PIECE_ENTRY,
    )?;
    let spans = spans_of(&span_table, size, piece_size, pieces)?;

    let start = &disc[0x10..0x10 + DISC_START];
    // What one piece may take, packed or not: a part of filler costs 72 bytes.
    let most = 2 * piece_size + SECTOR;
    let mut piece = Vec::with_capacity(piece_size as usize);
    for span in spans {
        let mut at = span.start;
        let mut index = span.first_piece;
        while at < span.end {
            if cancel.load(Ordering::Relaxed) {
                return Err(RvzRefusal::Cancelled);
            }
            let entry = &piece_table[index * PIECE_ENTRY..][..PIECE_ENTRY];
            let wanted = piece_size.min(span.end - at) as usize;
            let flagged = be32(entry, 4);
            let stored = u64::from(flagged & 0x7fff_ffff);
            let packed = be32(entry, 8) as usize;
            piece.clear();
            if stored == 0 {
                piece.resize(wanted, 0);
            } else {
                let offset = u64::from(be32(entry, 0)) * 4;
                let bytes = stored_part(file, length, offset, stored, most)?;
                if packed as u64 > most {
                    return bad("a piece says it is larger than it can be");
                }
                let holds = if packed > 0 { packed } else { wanted };
                let bytes = if zstd && flagged & 0x8000_0000 != 0 {
                    unpacked(&bytes, holds)?
                } else {
                    bytes
                };
                if bytes.len() != holds {
                    return bad("a piece is not as long as it says");
                }
                if packed > 0 {
                    put_filler_back(&bytes, wanted, &mut piece)?;
                } else {
                    piece.extend_from_slice(&bytes);
                }
            }
            if at == 0 {
                // The header's copy is the disc's own start (as Dolphin reads it).
                piece[..DISC_START].copy_from_slice(start);
            }
            give(&piece);
            at += wanted as u64;
            index += 1;
        }
    }
    Ok(size)
}

/// The spans of the table, which must cover the whole disc in order, without
/// a gap, and name only pieces there are.
fn spans_of(
    table: &[u8],
    size: u64,
    piece_size: u64,
    pieces: u64,
) -> Result<Vec<Span>, RvzRefusal> {
    let mut covered = 0;
    let mut spans = Vec::new();
    for entry in table.chunks_exact(SPAN_ENTRY) {
        let (offset, length) = (be64(entry, 0), be64(entry, 8));
        let (first, count) = (u64::from(be32(entry, 16)), u64::from(be32(entry, 20)));
        let Some(end) = offset.checked_add(length).filter(|end| *end <= size) else {
            return bad("a part of the disc lies past its end");
        };
        // A span begins at a whole block: the bytes before it are in its
        // first piece (the disc's first 128 bytes, in practice).
        let start = offset - offset % SECTOR;
        if start != covered || end <= start || (end != size && end % SECTOR != 0) {
            return bad("its parts do not make a whole disc");
        }
        if count != (end - start).div_ceil(piece_size) || first + count > pieces {
            return bad("a part of the disc has the wrong number of pieces");
        }
        spans.push(Span {
            start,
            end,
            first_piece: first as usize,
        });
        covered = end;
    }
    match covered == size {
        true => Ok(spans),
        false => bad("its parts do not make a whole disc"),
    }
}

/// `stored` bytes of the file, when they lie in it and are not more than `most`.
fn stored_part(
    file: &mut (impl Read + Seek),
    length: u64,
    at: u64,
    stored: u64,
    most: u64,
) -> Result<Vec<u8>, RvzRefusal> {
    if stored > most || at.checked_add(stored).is_none_or(|end| end > length) {
        return bad("a part lies outside the file");
    }
    let mut bytes = vec![0; stored as usize];
    file.seek(SeekFrom::Start(at)).map_err(storage("a part"))?;
    file.read_exact(&mut bytes).map_err(storage("a part"))?;
    Ok(bytes)
}

/// The contents of one Zstandard stream: at most `wanted` bytes are taken (one
/// more is read, to see that there is no more). The decoder itself keeps what
/// the stream asks it to remember, which it limits to 128 MiB.
fn unpacked(stored: &[u8], wanted: usize) -> Result<Vec<u8>, RvzRefusal> {
    let mut out = Vec::with_capacity(wanted + 1);
    ruzstd::decoding::StreamingDecoder::new(stored)
        .map_err(|error| RvzRefusal::NotRead(format!("a piece: {error}")))?
        .take(wanted as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|error| RvzRefusal::NotRead(format!("a piece: {error}")))?;
    if out.len() > wanted {
        return bad("a piece holds more than it says");
    }
    Ok(out)
}

/// Writes the piece whose filler was left out: parts of real bytes, and parts
/// of which only the filler's 17 starting numbers were kept.
fn put_filler_back(packed: &[u8], wanted: usize, piece: &mut Vec<u8>) -> Result<(), RvzRefusal> {
    let mut rest = packed;
    while !rest.is_empty() {
        let Some((size, after)) = rest.split_at_checked(4) else {
            return bad("a piece ends within a part");
        };
        let size = be32(size, 0);
        let length = (size & 0x7fff_ffff) as usize;
        if length > wanted - piece.len() {
            return bad("the parts of a piece are more than the piece");
        }
        let filler = size & 0x8000_0000 != 0;
        let Some((part, after)) =
            after.split_at_checked(if filler { Filler::SEED_BYTES } else { length })
        else {
            return bad("a piece ends within a part");
        };
        if filler {
            let skip = piece.len() % SECTOR as usize;
            Filler::from_seed(part, skip).write(length, piece);
        } else {
            piece.extend_from_slice(part);
        }
        rest = after;
    }
    match piece.len() == wanted {
        true => Ok(()),
        false => bad("the parts of a piece are less than the piece"),
    }
}

/// The filler of a GameCube disc: a lagged Fibonacci generator.
struct Filler {
    words: [u32; Self::WORDS],
    /// The next byte of `words` to give.
    at: usize,
}

impl Filler {
    const WORDS: usize = 521;
    const LAG: usize = 32;
    const SEEDS: usize = 17;
    const SEED_BYTES: usize = Self::SEEDS * 4;

    /// `skip` (less than a block) is where in its block the filler begins.
    fn from_seed(seed: &[u8], skip: usize) -> Self {
        let mut words = [0_u32; Self::WORDS];
        for (word, bytes) in words.iter_mut().zip(seed.chunks_exact(4)) {
            *word = be32(bytes, 0);
        }
        for i in Self::SEEDS..Self::WORDS {
            words[i] = (words[i - 17] << 23) ^ (words[i - 16] >> 9) ^ words[i - 1];
        }
        // The second byte of each word is taken two bits higher.
        for word in &mut words {
            *word = (*word & 0xff00_ffff) | ((*word >> 2) & 0x00ff_0000);
        }
        let mut filler = Self { words, at: 0 };
        for _ in 0..4 + skip / (Self::WORDS * 4) {
            filler.forward();
        }
        filler.at = skip % (Self::WORDS * 4);
        filler
    }

    fn forward(&mut self) {
        for i in 0..Self::LAG {
            self.words[i] ^= self.words[i + Self::WORDS - Self::LAG];
        }
        for i in Self::LAG..Self::WORDS {
            self.words[i] ^= self.words[i - Self::LAG];
        }
    }

    fn write(&mut self, length: usize, out: &mut Vec<u8>) {
        let end = out.len() + length;
        while out.len() < end {
            if self.at == Self::WORDS * 4 {
                self.forward();
                self.at = 0;
            }
            let word = self.words[self.at / 4].to_be_bytes();
            let from = self.at % 4;
            let give = (4 - from).min(end - out.len());
            out.extend_from_slice(&word[from..from + give]);
            self.at += give;
        }
    }
}

#[cfg(test)]
#[path = "rvz_disc_tests.rs"]
pub(crate) mod tests;
