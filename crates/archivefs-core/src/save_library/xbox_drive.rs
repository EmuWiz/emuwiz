//! Original Xbox saves inside an xemu virtual hard drive, read only.
//!
//! xemu keeps the console's hard drive in one image file, either qcow2 (its
//! default) or a raw disk. The saves are on the FATX data partition (E:), in
//! `UDATA/<title id>/<save id>/`, with the game's name in
//! `UDATA/<title id>/TitleMeta.xbx` and the save's in `SaveMeta.xbx`.
//!
//! Everything here only reads, through bounded reads of a file opened
//! read-only. Anything not recognised (another image format, a qcow2 with
//! encryption, compression, a backing file or an external data file, a
//! damaged FATX) is refused rather than guessed. Writing into a drive is not
//! done here.

use std::collections::{BTreeSet, HashMap};
use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

/// The E: (data) partition of an Xbox hard drive, in bytes.
///
/// Note for any future writer: xboxdevwiki's Hard Drive table gives E: as
/// 0x1_31F0_0000 bytes, larger than the size used here. Reading is unaffected
/// (nothing beyond this size is read), but code that allocates clusters must
/// stay below the smaller of the two until the real size is confirmed.
pub const DATA_PARTITION_OFFSET: u64 = 0xABE8_0000;
pub const DATA_PARTITION_SIZE: u64 = 0x1_312D_6000;

const SECTOR: u64 = 512;
const SUPERBLOCK_BYTES: u64 = 0x1000;
const DIR_ENTRY: usize = 64;
const MAX_NAME: usize = 42;
/// Bounds that keep a damaged drive from making a read endless.
const MAX_DIR_ENTRIES: usize = 16_384;
const MAX_META_BYTES: u64 = 64 * 1024;
/// Largest single file `export_save` copies (an Xbox save is small).
pub const MAX_EXPORT_FILE: u64 = 64 * 1024 * 1024;
/// The most one save may hold in all, read into memory at once.
const MAX_SAVE_BYTES: u64 = 256 * 1024 * 1024;
/// Folders inside a save, at most this deep, and at most this many files.
const MAX_SAVE_DEPTH: usize = 8;
const MAX_SAVE_FILES: usize = 4_096;
const MAX_L2_CACHE: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageFormat {
    Qcow2,
    Raw,
}

#[derive(Debug, PartialEq, Eq)]
pub enum XboxDriveError {
    /// Not a qcow2 image, nor a raw drive with a FATX data partition.
    NotRecognised,
    /// A qcow2 feature this reader does not follow (named).
    Unsupported(&'static str),
    /// The data partition or its file table is damaged (what was found).
    Damaged(String),
    /// The save asked for is not on the drive.
    NotFound,
    /// A save bigger than EmuWiz reads (what): not damage, only a limit.
    TooLarge(String),
    Io(String),
}

impl std::fmt::Display for XboxDriveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotRecognised => write!(
                f,
                "this file is not an Xbox hard drive EmuWiz can read (neither qcow2 nor a raw drive)"
            ),
            Self::Unsupported(what) => {
                write!(f, "this drive uses {what}, which EmuWiz does not read")
            }
            Self::Damaged(what) => write!(f, "the drive's save partition looks damaged ({what})"),
            Self::NotFound => write!(f, "that save is not on this drive"),
            Self::TooLarge(what) => write!(f, "{what}, more than EmuWiz reads in one save"),
            Self::Io(what) => write!(f, "the drive could not be read: {what}"),
        }
    }
}
impl std::error::Error for XboxDriveError {}

fn io(error: std::io::Error) -> XboxDriveError {
    XboxDriveError::Io(error.to_string())
}

// ---------------------------------------------------------------------------
// The image: raw, or qcow2 without backing, encryption or compression
// ---------------------------------------------------------------------------

struct Qcow2 {
    cluster_bits: u32,
    l1: Vec<u64>,
    size: u64,
    l2_cache: HashMap<u64, Vec<u64>>,
}

/// A read-only view of the drive as the console sees it.
pub struct Drive {
    file: File,
    format: ImageFormat,
    qcow2: Option<Qcow2>,
    len: u64,
}

const QCOW2_MAGIC: [u8; 4] = [b'Q', b'F', b'I', 0xfb];
const L2_OFFSET_MASK: u64 = 0x00ff_ffff_ffff_fe00;

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes(b[at..at + 4].try_into().unwrap())
}
fn be64(b: &[u8], at: usize) -> u64 {
    u64::from_be_bytes(b[at..at + 8].try_into().unwrap())
}
fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}

impl Drive {
    /// Opens `image` read-only and recognises its format; refuses anything else.
    pub fn open(image: &Path) -> Result<Self, XboxDriveError> {
        let mut file = File::open(image).map_err(io)?;
        let len = file.metadata().map_err(io)?.len();
        let mut head = [0u8; 104];
        let got = read_up_to(&mut file, 0, &mut head)?;
        if got >= 72 && head[..4] == QCOW2_MAGIC {
            let qcow2 = Self::qcow2_header(&mut file, &head[..got], len)?;
            let mut drive = Self {
                file,
                format: ImageFormat::Qcow2,
                qcow2: Some(qcow2),
                len,
            };
            drive.check_fatx()?;
            return Ok(drive);
        }
        let mut drive = Self {
            file,
            format: ImageFormat::Raw,
            qcow2: None,
            len,
        };
        if len < DATA_PARTITION_OFFSET + DATA_PARTITION_SIZE {
            return Err(XboxDriveError::NotRecognised);
        }
        drive
            .check_fatx()
            .map_err(|_| XboxDriveError::NotRecognised)?;
        Ok(drive)
    }

    pub fn format(&self) -> ImageFormat {
        self.format
    }

    fn qcow2_header(file: &mut File, h: &[u8], len: u64) -> Result<Qcow2, XboxDriveError> {
        let version = be32(h, 4);
        if !(2..=3).contains(&version) {
            return Err(XboxDriveError::Unsupported("an unknown qcow2 version"));
        }
        if be64(h, 8) != 0 || be32(h, 16) != 0 {
            return Err(XboxDriveError::Unsupported("a backing file"));
        }
        let cluster_bits = be32(h, 20);
        if !(9..=21).contains(&cluster_bits) {
            return Err(XboxDriveError::Damaged("qcow2 cluster size".into()));
        }
        let size = be64(h, 24);
        if be32(h, 32) != 0 {
            return Err(XboxDriveError::Unsupported("qcow2 encryption"));
        }
        let l1_size = u64::from(be32(h, 36));
        let l1_offset = be64(h, 40);
        if version == 3 {
            if h.len() < 104 {
                return Err(XboxDriveError::Damaged("qcow2 header".into()));
            }
            // Bit 0 dirty and bit 3 (compression type) are harmless for
            // reading uncompressed clusters; anything else is refused.
            let incompatible = be64(h, 72);
            if incompatible & 0b10 != 0 {
                return Err(XboxDriveError::Damaged("qcow2 marked corrupt".into()));
            }
            if incompatible & 0b100 != 0 {
                return Err(XboxDriveError::Unsupported("an external qcow2 data file"));
            }
            if incompatible & !0b1001 != 0 {
                return Err(XboxDriveError::Unsupported(
                    "qcow2 features EmuWiz does not know",
                ));
            }
        }
        let l2_entries = 1u64 << (cluster_bits - 3);
        let needed = size.div_ceil(l2_entries << cluster_bits);
        if l1_size < needed || l1_size > 1 << 20 || l1_offset.saturating_add(l1_size * 8) > len {
            return Err(XboxDriveError::Damaged("qcow2 L1 table".into()));
        }
        let mut raw = vec![0u8; (l1_size * 8) as usize];
        file.seek(SeekFrom::Start(l1_offset)).map_err(io)?;
        file.read_exact(&mut raw).map_err(io)?;
        let l1 = raw.chunks_exact(8).map(|c| be64(c, 0)).collect();
        Ok(Qcow2 {
            cluster_bits,
            l1,
            size,
            l2_cache: HashMap::new(),
        })
    }

    /// The drive's size as the console sees it.
    pub fn virtual_size(&self) -> u64 {
        self.qcow2.as_ref().map_or(self.len, |q| q.size)
    }

    /// Reads `buf.len()` bytes at virtual offset `at`. Unallocated qcow2
    /// clusters read as zeros (there is no backing file).
    pub fn read_at(&mut self, at: u64, buf: &mut [u8]) -> Result<(), XboxDriveError> {
        if at
            .checked_add(buf.len() as u64)
            .is_none_or(|end| end > self.virtual_size())
        {
            return Err(XboxDriveError::Damaged(
                "a read past the end of the drive".into(),
            ));
        }
        if self.qcow2.is_none() {
            self.file.seek(SeekFrom::Start(at)).map_err(io)?;
            return self.file.read_exact(buf).map_err(io);
        }
        let mut done = 0usize;
        while done < buf.len() {
            let offset = at + done as u64;
            let (cluster_size, host) = self.qcow2_host(offset)?;
            let within = offset % cluster_size;
            let take = ((cluster_size - within) as usize).min(buf.len() - done);
            let part = &mut buf[done..done + take];
            match host {
                None => part.fill(0),
                Some(host) => {
                    let host = host + within;
                    if host + take as u64 > self.len {
                        return Err(XboxDriveError::Damaged(
                            "a qcow2 cluster past the end of the file".into(),
                        ));
                    }
                    self.file.seek(SeekFrom::Start(host)).map_err(io)?;
                    self.file.read_exact(part).map_err(io)?;
                }
            }
            done += take;
        }
        Ok(())
    }

    /// (cluster size, host offset of the cluster holding `offset`; `None`
    /// when it reads as zeros).
    fn qcow2_host(&mut self, offset: u64) -> Result<(u64, Option<u64>), XboxDriveError> {
        let len = self.len;
        let q = self.qcow2.as_mut().expect("qcow2 drive");
        let cluster_size = 1u64 << q.cluster_bits;
        let l2_bits = q.cluster_bits - 3;
        let l1_index = (offset >> (q.cluster_bits + l2_bits)) as usize;
        let l2_index = ((offset >> q.cluster_bits) & ((1 << l2_bits) - 1)) as usize;
        let l1_entry = *q
            .l1
            .get(l1_index)
            .ok_or_else(|| XboxDriveError::Damaged("qcow2 L1 index".into()))?;
        let l2_offset = l1_entry & L2_OFFSET_MASK;
        if l2_offset == 0 {
            return Ok((cluster_size, None));
        }
        if !q.l2_cache.contains_key(&l2_offset) {
            if l2_offset + cluster_size > len {
                return Err(XboxDriveError::Damaged("qcow2 L2 table".into()));
            }
            let mut raw = vec![0u8; cluster_size as usize];
            self.file.seek(SeekFrom::Start(l2_offset)).map_err(io)?;
            self.file.read_exact(&mut raw).map_err(io)?;
            if q.l2_cache.len() >= MAX_L2_CACHE {
                q.l2_cache.clear();
            }
            q.l2_cache
                .insert(l2_offset, raw.chunks_exact(8).map(|c| be64(c, 0)).collect());
        }
        let entry = q.l2_cache[&l2_offset][l2_index];
        if entry & (1 << 62) != 0 {
            return Err(XboxDriveError::Unsupported("compressed qcow2 clusters"));
        }
        // Version 3 "reads as zeros" flag, or no cluster at all.
        let host = entry & L2_OFFSET_MASK;
        if entry & 1 != 0 || host == 0 {
            return Ok((cluster_size, None));
        }
        Ok((cluster_size, Some(host)))
    }

    fn check_fatx(&mut self) -> Result<(), XboxDriveError> {
        Fatx::open(self).map(|_| ())
    }
}

fn read_up_to(file: &mut File, at: u64, buf: &mut [u8]) -> Result<usize, XboxDriveError> {
    file.seek(SeekFrom::Start(at)).map_err(io)?;
    let mut got = 0;
    while got < buf.len() {
        match file.read(&mut buf[got..]).map_err(io)? {
            0 => break,
            n => got += n,
        }
    }
    Ok(got)
}

// ---------------------------------------------------------------------------
// The FATX data partition
// ---------------------------------------------------------------------------

struct Fatx {
    cluster_size: u64,
    root_cluster: u32,
    clusters: u32,
    wide: bool,
    fat_offset: u64,
    data_offset: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Entry {
    name: String,
    directory: bool,
    first_cluster: u32,
    size: u32,
    /// The folder entry exactly as it is on the drive (attributes and all
    /// three timestamps included), for a backup that keeps them.
    raw: [u8; DIR_ENTRY],
}

/// A cluster in use pointing at a free one: the chain is broken.
fn free_link() -> XboxDriveError {
    XboxDriveError::Damaged("a cluster chain runs into a free cluster".into())
}

impl Fatx {
    fn open(drive: &mut Drive) -> Result<Self, XboxDriveError> {
        let base = DATA_PARTITION_OFFSET;
        if drive.virtual_size() < base + DATA_PARTITION_SIZE {
            return Err(XboxDriveError::Damaged(
                "the drive is smaller than an Xbox drive".into(),
            ));
        }
        let mut sb = [0u8; 18];
        drive.read_at(base, &mut sb)?;
        if &sb[..4] != b"FATX" {
            return Err(XboxDriveError::Damaged(
                "no FATX signature on the data partition".into(),
            ));
        }
        let sectors_per_cluster = u64::from(le32(&sb, 8));
        if !matches!(sectors_per_cluster, 1 | 2 | 4 | 8 | 16 | 32 | 64 | 128) {
            return Err(XboxDriveError::Damaged("cluster size".into()));
        }
        let cluster_size = sectors_per_cluster * SECTOR;
        let clusters = DATA_PARTITION_SIZE / cluster_size;
        let wide = clusters >= 0xFFF0;
        let entry_bytes = if wide { 4 } else { 2 };
        let fat_bytes = ((clusters + 1) * entry_bytes).next_multiple_of(SUPERBLOCK_BYTES);
        let root_cluster = le32(&sb, 12);
        let clusters =
            u32::try_from(clusters).map_err(|_| XboxDriveError::Damaged("cluster count".into()))?;
        if root_cluster == 0 || root_cluster > clusters {
            return Err(XboxDriveError::Damaged("root folder cluster".into()));
        }
        Ok(Self {
            cluster_size,
            root_cluster,
            clusters,
            wide,
            fat_offset: base + SUPERBLOCK_BYTES,
            data_offset: base + SUPERBLOCK_BYTES + fat_bytes,
        })
    }

    fn next(&self, drive: &mut Drive, cluster: u32) -> Result<Option<u32>, XboxDriveError> {
        if self.wide {
            let mut b = [0u8; 4];
            drive.read_at(self.fat_offset + u64::from(cluster) * 4, &mut b)?;
            let v = u32::from_le_bytes(b);
            if v == 0 {
                return Err(free_link());
            }
            Ok((v < 0xFFFF_FFF0).then_some(v))
        } else {
            let mut b = [0u8; 2];
            drive.read_at(self.fat_offset + u64::from(cluster) * 2, &mut b)?;
            let v = u16::from_le_bytes(b);
            if v == 0 {
                return Err(free_link());
            }
            Ok((v < 0xFFF0).then_some(u32::from(v)))
        }
    }

    /// The clusters of a chain, refusing loops, out-of-range links and links
    /// into a free cluster (a chain must end with the end marker).
    fn chain(
        &self,
        drive: &mut Drive,
        first: u32,
        limit: usize,
    ) -> Result<Vec<u32>, XboxDriveError> {
        let mut chain = Vec::new();
        let mut seen = BTreeSet::new();
        let mut at = Some(first);
        while let Some(cluster) = at {
            if cluster == 0 || cluster > self.clusters || !seen.insert(cluster) {
                return Err(XboxDriveError::Damaged("a broken cluster chain".into()));
            }
            chain.push(cluster);
            if chain.len() > limit {
                return Err(XboxDriveError::Damaged("an over-long cluster chain".into()));
            }
            at = self.next(drive, cluster)?;
        }
        Ok(chain)
    }

    fn cluster_offset(&self, cluster: u32) -> u64 {
        self.data_offset + u64::from(cluster - 1) * self.cluster_size
    }

    fn list(&self, drive: &mut Drive, first: u32) -> Result<Vec<Entry>, XboxDriveError> {
        let per_cluster = (self.cluster_size as usize) / DIR_ENTRY;
        let limit = MAX_DIR_ENTRIES.div_ceil(per_cluster);
        let mut entries = Vec::new();
        let mut buf = vec![0u8; self.cluster_size as usize];
        for cluster in self.chain(drive, first, limit)? {
            drive.read_at(self.cluster_offset(cluster), &mut buf)?;
            for raw in buf.chunks_exact(DIR_ENTRY) {
                let name_len = raw[0];
                if name_len == 0x00 || name_len == 0xFF {
                    return Ok(entries);
                }
                if name_len == 0xE5 {
                    continue; // deleted
                }
                let name_len = usize::from(name_len);
                if name_len > MAX_NAME {
                    return Err(XboxDriveError::Damaged("a folder entry name".into()));
                }
                let name = String::from_utf8_lossy(&raw[2..2 + name_len]).into_owned();
                entries.push(Entry {
                    name,
                    directory: raw[1] & 0x10 != 0,
                    first_cluster: le32(raw, 0x2C),
                    size: le32(raw, 0x30),
                    raw: raw.try_into().expect("a folder entry is 64 bytes"),
                });
                if entries.len() > MAX_DIR_ENTRIES {
                    return Err(XboxDriveError::Damaged("too many folder entries".into()));
                }
            }
        }
        Ok(entries)
    }

    fn read_file(
        &self,
        drive: &mut Drive,
        entry: &Entry,
        max: u64,
    ) -> Result<Vec<u8>, XboxDriveError> {
        let size = u64::from(entry.size);
        if size > max {
            return Err(XboxDriveError::Damaged(format!(
                "{} is larger than expected",
                entry.name
            )));
        }
        if size == 0 {
            return Ok(Vec::new());
        }
        let clusters = size.div_ceil(self.cluster_size) as usize;
        let chain = self.chain(drive, entry.first_cluster, clusters)?;
        if chain.len() < clusters {
            return Err(XboxDriveError::Damaged(format!(
                "{} is cut short",
                entry.name
            )));
        }
        let mut out = vec![0u8; size as usize];
        for (i, cluster) in chain.iter().take(clusters).enumerate() {
            let start = i * self.cluster_size as usize;
            let end = (start + self.cluster_size as usize).min(out.len());
            drive.read_at(self.cluster_offset(*cluster), &mut out[start..end])?;
        }
        Ok(out)
    }

    /// Streams a file's bytes into `out`, one cluster at a time, and
    /// returns their SHA-256. The same checks as [`Fatx::read_file`].
    fn copy_file(
        &self,
        drive: &mut Drive,
        entry: &Entry,
        out: &mut dyn std::io::Write,
    ) -> Result<[u8; 32], XboxDriveError> {
        use sha2::{Digest, Sha256};
        let mut hash = Sha256::new();
        let size = u64::from(entry.size);
        if size > 0 {
            let clusters = size.div_ceil(self.cluster_size) as usize;
            let chain = self.chain(drive, entry.first_cluster, clusters)?;
            if chain.len() < clusters {
                return Err(XboxDriveError::Damaged(format!(
                    "{} is cut short",
                    entry.name
                )));
            }
            let mut buf = vec![0u8; self.cluster_size as usize];
            let mut left = size;
            for cluster in chain.iter().take(clusters) {
                let n = left.min(self.cluster_size) as usize;
                drive.read_at(self.cluster_offset(*cluster), &mut buf[..n])?;
                hash.update(&buf[..n]);
                out.write_all(&buf[..n]).map_err(io)?;
                left -= n as u64;
            }
        }
        Ok(hash.finalize().into())
    }

    fn find(
        &self,
        drive: &mut Drive,
        folder: u32,
        name: &str,
    ) -> Result<Option<Entry>, XboxDriveError> {
        Ok(self
            .list(drive, folder)?
            .into_iter()
            .find(|e| e.name.eq_ignore_ascii_case(name)))
    }
}

/// The value of `key` in an Xbox `.xbx` metadata file (UTF-16LE `Key=Value`
/// lines, sometimes plain ASCII).
fn meta_value(bytes: &[u8], key: &str) -> Option<String> {
    let utf16 = (bytes.len() >= 2 && bytes[1] == 0) || bytes.starts_with(&[0xFF, 0xFE]);
    let text = if utf16 {
        let units: Vec<u16> = bytes
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    };
    text.trim_start_matches('\u{feff}')
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once('=')?;
            k.trim()
                .eq_ignore_ascii_case(key)
                .then(|| v.trim().to_string())
        })
        .filter(|v| !v.is_empty())
}

fn is_hex_id(name: &str, len: usize) -> bool {
    name.len() == len && name.bytes().all(|b| b.is_ascii_hexdigit())
}

// ---------------------------------------------------------------------------
// What callers see
// ---------------------------------------------------------------------------

/// One game's save on the drive.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XboxSave {
    /// The game's title ID (8 hex digits), from the folder the console made.
    pub title_id: String,
    /// The game's name from its `TitleMeta.xbx`, when it has one.
    pub title_name: Option<String>,
    /// The save's folder name on the drive (12 hex digits).
    pub save_id: String,
    /// The save's name from its `SaveMeta.xbx`, when it has one.
    pub save_name: Option<String>,
    pub files: Vec<(String, u64)>,
    pub size_bytes: u64,
    /// Why EmuWiz does not read this save's files (it is bigger than it
    /// reads), if so: it is still listed, and the drive still backed up.
    pub too_large: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveListing {
    pub format: ImageFormat,
    pub saves: Vec<XboxSave>,
    /// Title folders on the drive that hold no save (game settings only).
    pub titles_without_saves: Vec<(String, Option<String>)>,
}

/// Every game's saves on the drive at `image`. Reads only.
pub fn list_saves(image: &Path) -> Result<DriveListing, XboxDriveError> {
    let mut drive = Drive::open(image)?;
    let fatx = Fatx::open(&mut drive)?;
    let mut listing = DriveListing {
        format: drive.format(),
        saves: Vec::new(),
        titles_without_saves: Vec::new(),
    };
    let Some(udata) = fatx.find(&mut drive, fatx.root_cluster, "UDATA")? else {
        return Ok(listing);
    };
    if !udata.directory {
        return Err(XboxDriveError::Damaged("UDATA is not a folder".into()));
    }
    for title in fatx.list(&mut drive, udata.first_cluster)? {
        if !title.directory || !is_hex_id(&title.name, 8) {
            continue;
        }
        let entries = fatx.list(&mut drive, title.first_cluster)?;
        let title_name = match entries
            .iter()
            .find(|e| !e.directory && e.name.eq_ignore_ascii_case("TitleMeta.xbx"))
        {
            Some(meta) => fatx
                .read_file(&mut drive, meta, MAX_META_BYTES)
                .ok()
                .and_then(|b| meta_value(&b, "TitleName")),
            None => None,
        };
        let mut any = false;
        for save in entries
            .iter()
            .filter(|e| e.directory && is_hex_id(&e.name, 12))
        {
            // One save over the limits is listed as such; it never hides the
            // other saves or stops the drive from being backed up.
            let (files, too_large) = match save_files(&mut drive, &fatx, save.first_cluster) {
                Ok(files) => (files, None),
                Err(XboxDriveError::TooLarge(what)) => (Vec::new(), Some(what)),
                Err(error) => return Err(error),
            };
            let save_name = match files
                .iter()
                .map(|(_, e)| e)
                .find(|e| e.name.eq_ignore_ascii_case("SaveMeta.xbx"))
            {
                Some(meta) => fatx
                    .read_file(&mut drive, meta, MAX_META_BYTES)
                    .ok()
                    .and_then(|b| meta_value(&b, "Name")),
                None => None,
            };
            any = true;
            listing.saves.push(XboxSave {
                title_id: title.name.to_ascii_uppercase(),
                title_name: title_name.clone(),
                save_id: save.name.to_ascii_uppercase(),
                save_name,
                size_bytes: files.iter().map(|(_, f)| u64::from(f.size)).sum(),
                files: files
                    .iter()
                    .map(|(path, f)| (path.clone(), u64::from(f.size)))
                    .collect(),
                too_large,
            });
        }
        if !any {
            listing
                .titles_without_saves
                .push((title.name.to_ascii_uppercase(), title_name));
        }
    }
    Ok(listing)
}

/// Whether `image` is an Xbox drive EmuWiz can read at all (its format and
/// the save partition's header), without reading any save: enough for a
/// whole-drive backup, which copies the file as it is.
pub fn recognise_drive(image: &Path) -> Result<ImageFormat, XboxDriveError> {
    let mut drive = Drive::open(image)?;
    Fatx::open(&mut drive)?;
    Ok(drive.format())
}

/// Copies one save's files out of the drive into a new folder
/// `<destination>/<title id>-<save id>` (refused if it exists). The drive is
/// only read; nothing is ever written back into it.
pub fn export_save(
    image: &Path,
    title_id: &str,
    save_id: &str,
    destination: &Path,
) -> Result<PathBuf, XboxDriveError> {
    if !is_hex_id(title_id, 8) || !is_hex_id(save_id, 12) {
        return Err(XboxDriveError::NotFound);
    }
    let mut drive = Drive::open(image)?;
    let fatx = Fatx::open(&mut drive)?;
    let contents = save_contents(&mut drive, &fatx, title_id, save_id)?;
    let target = destination.join(format!(
        "{}-{}",
        title_id.to_ascii_uppercase(),
        save_id.to_ascii_uppercase()
    ));
    std::fs::create_dir(&target).map_err(io)?;
    for (name, bytes) in contents {
        // Folders inside the save are made as they come (paths checked in
        // `save_files`: plain names joined by "/").
        if let Some(folder) = Path::new(&name).parent()
            && !folder.as_os_str().is_empty()
        {
            std::fs::create_dir_all(target.join(folder)).map_err(io)?;
        }
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(target.join(&name))
            .map_err(io)?;
        std::io::Write::write_all(&mut out, &bytes).map_err(io)?;
        out.sync_all().map_err(io)?;
    }
    Ok(target)
}

/// One save's files (name, bytes), in the drive's order.
fn save_contents(
    drive: &mut Drive,
    fatx: &Fatx,
    title_id: &str,
    save_id: &str,
) -> Result<Vec<(String, Vec<u8>)>, XboxDriveError> {
    let folder = |found: Option<Entry>| {
        found
            .filter(|e| e.directory)
            .ok_or(XboxDriveError::NotFound)
    };
    let udata = folder(fatx.find(drive, fatx.root_cluster, "UDATA")?)?;
    let title = folder(fatx.find(drive, udata.first_cluster, title_id)?)?;
    let save = folder(fatx.find(drive, title.first_cluster, save_id)?)?;
    let mut contents = Vec::new();
    for (path, file) in save_files(drive, fatx, save.first_cluster)? {
        contents.push((path, fatx.read_file(drive, &file, MAX_EXPORT_FILE)?));
    }
    Ok(contents)
}

/// Every file in a save, folders inside it included, as ("a/b/name",
/// entry). Names come from the drive: plain names only. Refused, never
/// silently cut short, past [`MAX_SAVE_DEPTH`], [`MAX_SAVE_FILES`] or
/// [`MAX_SAVE_BYTES`] in all.
fn save_files(
    drive: &mut Drive,
    fatx: &Fatx,
    first_cluster: u32,
) -> Result<Vec<(String, Entry)>, XboxDriveError> {
    fn walk(
        drive: &mut Drive,
        fatx: &Fatx,
        cluster: u32,
        prefix: &str,
        depth: usize,
        out: &mut Vec<(String, Entry)>,
        total: &mut u64,
    ) -> Result<(), XboxDriveError> {
        if depth > MAX_SAVE_DEPTH {
            return Err(XboxDriveError::TooLarge(format!(
                "folders nested more than {MAX_SAVE_DEPTH} deep"
            )));
        }
        for entry in fatx.list(drive, cluster)? {
            if entry.name.is_empty()
                || entry.name.contains(['/', '\\', '\0'])
                || entry.name == "."
                || entry.name == ".."
            {
                return Err(XboxDriveError::Damaged("a file name in the save".into()));
            }
            let path = format!("{prefix}{}", entry.name);
            if entry.directory {
                walk(
                    drive,
                    fatx,
                    entry.first_cluster,
                    &format!("{path}/"),
                    depth + 1,
                    out,
                    total,
                )?;
                continue;
            }
            *total = total.saturating_add(u64::from(entry.size));
            if out.len() >= MAX_SAVE_FILES {
                return Err(XboxDriveError::TooLarge(format!(
                    "more than {MAX_SAVE_FILES} files"
                )));
            }
            if *total > MAX_SAVE_BYTES {
                return Err(XboxDriveError::TooLarge(format!(
                    "more than {} MB",
                    MAX_SAVE_BYTES / (1024 * 1024)
                )));
            }
            out.push((path, entry));
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(drive, fatx, first_cluster, "", 0, &mut out, &mut 0)?;
    Ok(out)
}

/// Fingerprint of one save's contents: SHA-256 over each file's name,
/// length and bytes, in name order.
fn save_fingerprint(
    drive: &mut Drive,
    fatx: &Fatx,
    title_id: &str,
    save_id: &str,
) -> Result<[u8; 32], XboxDriveError> {
    use sha2::{Digest, Sha256};
    let mut contents = save_contents(drive, fatx, title_id, save_id)?;
    contents.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hash = Sha256::new();
    for (name, bytes) in contents {
        hash.update((name.len() as u64).to_le_bytes());
        hash.update(name.as_bytes());
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(&bytes);
    }
    Ok(hash.finalize().into())
}

/// What putting a whole drive back would do to one save.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveChange {
    /// On the drive now, not in the backup: it would be lost.
    Lost,
    /// In both, with different contents: it would go back in time.
    GoesBack,
    /// Only in the backup: it would come back.
    ComesBack,
    /// Identical in both.
    Unchanged,
}

/// One save and what a whole-drive restore would do to it. `save` is the
/// drive's copy for `Lost`, `GoesBack` and `Unchanged`, the backup's for
/// `ComesBack`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveRestoreLine {
    pub save: XboxSave,
    pub change: SaveChange,
}

/// Every save on both drives and what replacing `current` with `backup`
/// would do to it. Each save's files are read and compared, so a save that
/// merely kept its name and size is still seen as changed. Both images are
/// only read.
pub fn compare_drives(
    current: &Path,
    backup: &Path,
) -> Result<Vec<DriveRestoreLine>, XboxDriveError> {
    let now = list_saves(current)?;
    let then = list_saves(backup)?;
    let mut now_drive = Drive::open(current)?;
    let now_fatx = Fatx::open(&mut now_drive)?;
    let mut then_drive = Drive::open(backup)?;
    let then_fatx = Fatx::open(&mut then_drive)?;
    let same = |a: &XboxSave, b: &XboxSave| {
        a.title_id.eq_ignore_ascii_case(&b.title_id) && a.save_id.eq_ignore_ascii_case(&b.save_id)
    };
    let mut lines = Vec::new();
    for save in &now.saves {
        let change = match then.saves.iter().find(|old| same(old, save)) {
            None => SaveChange::Lost,
            // A save too big to read cannot be compared: the whole drive
            // goes back, so it is counted as going back.
            Some(old) if save.too_large.is_some() || old.too_large.is_some() => {
                SaveChange::GoesBack
            }
            Some(old) => {
                let a = save_fingerprint(&mut now_drive, &now_fatx, &save.title_id, &save.save_id)?;
                let b = save_fingerprint(&mut then_drive, &then_fatx, &old.title_id, &old.save_id)?;
                if a == b {
                    SaveChange::Unchanged
                } else {
                    SaveChange::GoesBack
                }
            }
        };
        lines.push(DriveRestoreLine {
            save: save.clone(),
            change,
        });
    }
    for old in &then.saves {
        if !now.saves.iter().any(|save| same(save, old)) {
            lines.push(DriveRestoreLine {
                save: old.clone(),
                change: SaveChange::ComesBack,
            });
        }
    }
    Ok(lines)
}

// ---------------------------------------------------------------------------
// Every xemu's drive, read only while xemu is closed
// ---------------------------------------------------------------------------

use crate::memory_card_inventory::restore_guard::{CardLeaseAttempt, CardWriteLease};
use crate::save_snapshots::SaveArtifactType;
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider, ResolvedSaveGame,
};

/// The binding the process scan is asked about for one drive: any xemu
/// running, or any program holding the drive open, keeps it unread.
pub fn drive_binding(drive: &Path) -> DirectorySaveBinding {
    DirectorySaveBinding {
        game: ResolvedSaveGame::Unique("xbox hard drive".into()),
        emulator: "xemu".into(),
        profile: drive.to_string_lossy().into_owned(),
        artifact_type: SaveArtifactType::Other,
    }
}

/// Proof that no xemu runs and nothing has the drive open, kept alive while
/// this is held.
///
/// What the kernel proves (`card_lease`, fcntl(2) `F_SETLEASE`): when the
/// proof is taken, a write lease is granted, so at that instant no process
/// of any user had the drive open at all, readers included; it is then
/// downgraded to a read lease, which other readers may share and which any
/// open of the drive for writing (or a truncate) breaks. So: nothing had the
/// drive open when we started, and nothing has opened it for writing since.
/// Under it the process scan leaves the open-file question for processes
/// this account cannot inspect (root's, other users', containers': most of
/// them on a server) to the kernel and refuses on emulator identity only.
/// Where no lease can be taken (another owner, an untrusted filesystem, a
/// link) the strict scan decides alone and any uninspectable process
/// refuses.
///
/// A program opening the drive for writing is held back by the kernel
/// until the lease is released (at most `fs.lease-break-time`). [`guard`]
/// watches for that while a long step runs and releases the lease within
/// about 50 ms, so xemu is not held up; the step then fails its last check
/// and changes nothing.
///
/// [`guard`]: DriveClosed::guard
pub struct DriveClosed<'a> {
    observer: &'a dyn QuiescenceProvider,
    drive: PathBuf,
    lease: std::sync::Mutex<Option<CardWriteLease>>,
    had_lease: bool,
    /// The lease was broken and has been released for the opener.
    broken: std::sync::atomic::AtomicBool,
    /// A lease on the new drive file a restore is about to move into place,
    /// so a program opening it right after the exchange is seen too.
    incoming: std::sync::Mutex<Option<CardWriteLease>>,
    incoming_leased: std::sync::atomic::AtomicBool,
    incoming_broken: std::sync::atomic::AtomicBool,
}

fn refusal(state: EmulatorQuiescence) -> String {
    match state {
        EmulatorQuiescence::Closed => String::new(),
        EmulatorQuiescence::Running => {
            "xemu is running. Close it first; EmuWiz never uses a drive xemu may be using.".into()
        }
        EmulatorQuiescence::CardInUse => {
            "Another program has this drive open. Close it first.".into()
        }
        EmulatorQuiescence::Unknown => {
            "EmuWiz could not confirm that xemu is closed and nothing has the drive open, so nothing was done.".into()
        }
    }
}

fn lock_lease(
    lease: &std::sync::Mutex<Option<CardWriteLease>>,
) -> std::sync::MutexGuard<'_, Option<CardWriteLease>> {
    lease
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Releases a broken lease at once, so the program opening the drive is not
/// held up. True if it was broken (now or before).
fn release_if_broken(
    lease: &std::sync::Mutex<Option<CardWriteLease>>,
    broken: &std::sync::atomic::AtomicBool,
) -> bool {
    let mut held = lock_lease(lease);
    if held.as_ref().is_some_and(|lease| !lease.intact()) {
        *held = None;
        broken.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    broken.load(std::sync::atomic::Ordering::SeqCst)
}

/// How often a running step looks for a lease break.
const BREAK_POLL: std::time::Duration = std::time::Duration::from_millis(50);

impl<'a> DriveClosed<'a> {
    pub fn prove(observer: &'a dyn QuiescenceProvider, drive: &Path) -> Result<Self, String> {
        let binding = drive_binding(drive);
        let (state, lease) = match CardWriteLease::acquire(drive, None) {
            CardLeaseAttempt::Held(lease) => (
                observer.observe_under_card_lease(&binding, &lease),
                Some(lease),
            ),
            CardLeaseAttempt::Writers => (EmulatorQuiescence::CardInUse, None),
            CardLeaseAttempt::Changed => (EmulatorQuiescence::Unknown, None),
            CardLeaseAttempt::Unavailable => (observer.observe(&binding), None),
        };
        if state != EmulatorQuiescence::Closed {
            return Err(refusal(state));
        }
        Ok(Self {
            observer,
            drive: drive.to_path_buf(),
            had_lease: lease.is_some(),
            lease: std::sync::Mutex::new(lease),
            broken: std::sync::atomic::AtomicBool::new(false),
            incoming: std::sync::Mutex::new(None),
            incoming_leased: std::sync::atomic::AtomicBool::new(false),
            incoming_broken: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Also lease `file`, the new drive a restore will move into place (it
    /// keeps its inode through the rename, so the lease follows it). Taken
    /// whenever the drive itself is kernel-leased; without that, only the
    /// process scan speaks, as for the drive.
    pub fn lease_incoming(&self, file: &Path) -> Result<(), String> {
        if !self.had_lease {
            return Ok(());
        }
        match CardWriteLease::acquire(file, None) {
            CardLeaseAttempt::Held(lease) => {
                *lock_lease(&self.incoming) = Some(lease);
                self.incoming_leased
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            }
            _ => Err("EmuWiz could not take a lease on the new drive file, so it cannot prove nothing opens it during the exchange. Nothing was changed.".into()),
        }
    }

    /// Ends the lease on the new drive (after the exchange), saying whether
    /// it was intact until then. Its open descriptor would otherwise stop
    /// any fresh lease on the drive, including a new proof of closure.
    pub fn release_incoming(&self) -> bool {
        let intact = self.incoming_intact();
        *lock_lease(&self.incoming) = None;
        intact
    }

    /// Nothing has opened the new drive file for writing since it was
    /// leased (true when it was never leased: see [`Self::lease_incoming`]).
    pub fn incoming_intact(&self) -> bool {
        !self
            .incoming_leased
            .load(std::sync::atomic::Ordering::SeqCst)
            || !release_if_broken(&self.incoming, &self.incoming_broken)
    }

    fn lease(&self) -> std::sync::MutexGuard<'_, Option<CardWriteLease>> {
        lock_lease(&self.lease)
    }

    fn release_if_broken(&self) -> bool {
        release_if_broken(&self.lease, &self.broken)
    }

    /// Runs a long step (copying or hashing a whole drive) while watching
    /// for a lease break; a break releases the lease within [`BREAK_POLL`].
    /// The step itself runs to its end; its last check then fails.
    pub fn guard<T>(&self, step: impl FnOnce() -> T) -> T {
        if !self.had_lease {
            return step();
        }
        let done = std::sync::atomic::AtomicBool::new(false);
        // Only the lease and the flag go to the watcher (the observer need
        // not be shareable between threads).
        let (lease, broken) = (&self.lease, &self.broken);
        let (incoming, incoming_broken) = (&self.incoming, &self.incoming_broken);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::SeqCst) {
                    // Each broken lease is released at once for its opener.
                    let old = release_if_broken(lease, broken);
                    let new = release_if_broken(incoming, incoming_broken);
                    if old && new {
                        return;
                    }
                    std::thread::sleep(BREAK_POLL);
                }
            });
            let result = step();
            done.store(true, std::sync::atomic::Ordering::SeqCst);
            result
        })
    }

    /// Nothing opened the drive for writing since, and no xemu started.
    pub fn still_closed(&self) -> bool {
        if self.release_if_broken() || !self.incoming_intact() {
            return false;
        }
        let binding = drive_binding(&self.drive);
        match self.lease().as_ref() {
            Some(lease) => {
                self.observer.observe_under_card_lease(&binding, lease)
                    == EmulatorQuiescence::Closed
            }
            None if self.had_lease => false,
            None => self.observer.observe(&binding) == EmulatorQuiescence::Closed,
        }
    }

    /// After the exchange: the drive's name now holds the new file, so only
    /// its own lease (taken before the exchange) and a scan under that lease
    /// speak. The old drive's lease is on a file that is no longer the drive.
    pub fn still_closed_after_exchange(&self) -> bool {
        if !self.incoming_intact() {
            return false;
        }
        let binding = drive_binding(&self.drive);
        match lock_lease(&self.incoming).as_ref() {
            Some(lease) => {
                self.observer.observe_under_card_lease(&binding, lease)
                    == EmulatorQuiescence::Closed
            }
            None if self.had_lease => false,
            None => self.observer.observe(&binding) == EmulatorQuiescence::Closed,
        }
    }

    /// The leased drive was not opened for writing since (true without a
    /// lease: then only the scan speaks).
    pub fn lease_intact(&self) -> bool {
        !self.release_if_broken()
    }

    /// Whether the kernel lease backs this proof (for the result text).
    pub fn kernel_backed(&self) -> bool {
        self.had_lease
    }
}

/// One drive and what is on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveSaves {
    pub drive: PathBuf,
    /// The xemu installations that use this drive (profile ids), the one
    /// Play uses first when it is among them.
    pub used_by: Vec<String>,
    /// Whether Play's xemu uses this drive.
    pub in_use_by_play: bool,
    /// The saves, or why they were not read (in plain words).
    pub listing: Result<DriveListing, String>,
    /// Not read because xemu or another program had it open (or that could
    /// not be ruled out): worth looking again once it is closed, which
    /// costs only the process check until then.
    pub busy: bool,
}

/// The saves on every xemu drive in `drives` ((profile id, drive), the one
/// Play uses first). Each drive is read once, and only after the process
/// scan proves no xemu is running and nothing holds it open.
pub fn saves_on_drives(
    drives: &[(String, PathBuf)],
    play_profile: Option<&str>,
    observer: &dyn QuiescenceProvider,
) -> Vec<DriveSaves> {
    let mut out: Vec<DriveSaves> = Vec::new();
    for (profile, drive) in drives {
        if let Some(known) = out.iter_mut().find(|d| d.drive == *drive) {
            known.used_by.push(profile.clone());
            known.in_use_by_play |= play_profile == Some(profile.as_str());
            continue;
        }
        let mut busy = false;
        let listing = match DriveClosed::prove(observer, drive) {
            Err(why) => {
                busy = true;
                Err(why)
            }
            Ok(held) => held
                .guard(|| list_saves(drive))
                .map_err(|e| e.to_string())
                .and_then(|listing| {
                    if held.still_closed() {
                        Ok(listing)
                    } else {
                        busy = true;
                        Err("xemu or another program opened the drive while it was being read. Close it and look again.".into())
                    }
                }),
        };
        out.push(DriveSaves {
            drive: drive.clone(),
            used_by: vec![profile.clone()],
            in_use_by_play: play_profile == Some(profile.as_str()),
            listing,
            busy,
        });
    }
    out
}

/// The saves on `drives` that belong to the game with this verified Xbox
/// title ID: the console names each game's save folder after its title ID.
pub fn saves_for_title<'a>(
    drives: &'a [DriveSaves],
    title_id: &str,
) -> Vec<(&'a DriveSaves, &'a XboxSave)> {
    drives
        .iter()
        .filter_map(|d| d.listing.as_ref().ok().map(|l| (d, l)))
        .flat_map(|(d, l)| {
            l.saves
                .iter()
                .filter(move |s| s.title_id.eq_ignore_ascii_case(title_id))
                .map(move |s| (d, s))
        })
        .collect()
}

mod game_backup;
pub use game_backup::{
    GAME_BACKUP_CANCELLED, GAME_BACKUP_FOLDER, GAME_BACKUP_MANIFEST, GameBackup, GameBackupItem,
    GameBackupManifest, GameSizes, LARGE_TITLE_DATA_BYTES, TitleDataChoice, TitleDataSize,
    backup_game, backup_game_cancellable, game_backup_root_beside, game_backups, measure_game,
};
mod whole_drive;
pub use whole_drive::{
    BEFORE_RESTORE_SUFFIX, ConsoleMatch, DRIVE_BACKUP_IDENTITY, DiskNeed, DriveContext,
    DriveRestoreDone, DriveRestorePreview, DriveUndoDone, DriveUndoError, RestoreSpace,
    backup_drive, delete_drive_backup, drive_backup_limit, drive_backups, drive_change_limit,
    drive_restores, emulator_snapshot_count, preview_drive_restore, restore_drive,
    undo_drive_restore,
};

#[cfg(test)]
mod tests;
