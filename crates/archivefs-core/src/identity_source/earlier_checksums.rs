//! Checksums RomM read at paths that a later import no longer lists.
//!
//! A new import replaces the one before it, and with it the only record of
//! what was at a path whose file has since moved. These are kept apart, in
//! files of their own beside the current import: one per replaced import,
//! written once and never changed. They only ever answer "which contents did
//! RomM read at this path"; nothing is shown or identified from them.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{BufReader, Write};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::cache::{CACHE_FILE_NAME, IdentityCache, IdentityCacheLocation};
use super::model::{HashAlgorithm, IdentityProvider};
use crate::catalogue_reconciliation::{StrongHash, StrongHashAlgorithm};

const DIRECTORY: &str = "earlier-checksums";
const FORMAT_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Kept {
    path: PathBuf,
    size_bytes: u64,
    sha1: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct KeptFile {
    format_version: u32,
    /// When the import they come from was made.
    imported_at_unix_seconds: i64,
    checksums: Vec<Kept>,
}

/// The largest file of checksums that is read.
const MAX_FILE_BYTES: u64 = 512 * 1024 * 1024;
/// What the name of a file the person added starts with.
const ADDED: &str = "added-";

impl KeptFile {
    /// Reads a file the person points to: one of these files, or a RomM
    /// import as EmuWiz saves it. Only paths, sizes and SHA-1s are taken.
    pub(crate) fn read(path: &Path) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct Import {
            provider: Option<String>,
            imported_at_unix_seconds: i64,
            records: Vec<ImportRecord>,
        }
        let no = |why: &str| Err(format!("{why} Nothing was changed."));
        match fs::metadata(path) {
            Ok(meta) if !meta.is_file() => return no("That is not a file."),
            Ok(meta) if meta.len() > MAX_FILE_BYTES => return no("That file is too large."),
            Ok(_) => {}
            Err(_) => return no("That file could not be opened."),
        }
        let Ok(bytes) = fs::read(path) else {
            return no("That file could not be read.");
        };
        let mut file = if let Ok(file) = serde_json::from_slice::<Self>(&bytes) {
            if file.format_version != FORMAT_VERSION {
                return no("That file was written by another version of EmuWiz.");
            }
            file
        } else if let Ok(import) = serde_json::from_slice::<Import>(&bytes) {
            if import.provider.is_some_and(|provider| provider != "romm") {
                return no("That file is an import from another service, not from RomM.");
            }
            Self {
                format_version: FORMAT_VERSION,
                imported_at_unix_seconds: import.imported_at_unix_seconds,
                checksums: import
                    .records
                    .into_iter()
                    .filter_map(|record| {
                        let sha1 = sha1_of(&record.hashes)?.to_string();
                        Some(Kept {
                            path: record.archivefs_path?,
                            size_bytes: record.file_size_bytes?,
                            sha1,
                        })
                    })
                    .collect(),
            }
        } else {
            return no("That file holds no RomM checksums that EmuWiz can read.");
        };
        file.checksums.retain(|kept| {
            kept.path.is_absolute()
                && StrongHash::new(StrongHashAlgorithm::Sha1, &kept.sha1).is_some()
        });
        if file.checksums.is_empty() {
            return no("That file holds no RomM checksums of your games.");
        }
        Ok(file)
    }

    pub(crate) fn len(&self) -> usize {
        self.checksums.len()
    }
}

/// The fields needed of a record of an import.
#[derive(Deserialize)]
struct ImportRecord {
    archivefs_path: Option<PathBuf>,
    file_size_bytes: Option<u64>,
    #[serde(default)]
    hashes: Vec<super::model::ExternalHash>,
}

/// SHA-1 by path and size. A path at which two different contents of one size
/// were read says nothing about either.
#[derive(Debug, Default)]
pub(crate) struct Checksums(HashMap<PathBuf, Vec<(u64, Option<String>)>>);

impl Checksums {
    fn add(&mut self, path: PathBuf, size: u64, sha1: &str) {
        let Some(hash) = StrongHash::new(StrongHashAlgorithm::Sha1, sha1) else {
            return;
        };
        let of_path = self.0.entry(path).or_default();
        match of_path.iter_mut().find(|(known, _)| *known == size) {
            None => of_path.push((size, Some(hash.hex))),
            Some((_, known)) if known.as_deref() == Some(hash.hex.as_str()) => {}
            Some((_, known)) => *known = None,
        }
    }

    pub(crate) fn add_all(&mut self, file: &KeptFile) {
        for kept in &file.checksums {
            self.add(kept.path.clone(), kept.size_bytes, &kept.sha1);
        }
    }

    pub(crate) fn sha1(&self, path: &Path, size: u64) -> Option<&str> {
        self.0
            .get(path)?
            .iter()
            .find(|(known, _)| *known == size)?
            .1
            .as_deref()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Where the kept checksums of one provider are.
pub(crate) struct EarlierChecksums {
    provider: PathBuf,
}

impl EarlierChecksums {
    pub(crate) fn of(location: &IdentityCacheLocation) -> Self {
        Self {
            provider: location.directory().to_path_buf(),
        }
    }

    /// RomM's, beside the library at `database`.
    pub(crate) fn beside(database: &Path) -> Option<Self> {
        let root = database.parent()?.join("identity");
        Some(Self::of(&IdentityCacheLocation::new(
            &root,
            IdentityProvider::Romm,
        )))
    }

    /// All of them. A file that cannot be read proves nothing.
    pub(crate) fn load(&self) -> Checksums {
        let mut all = Checksums::default();
        let Ok(entries) = fs::read_dir(self.provider.join(DIRECTORY)) else {
            return all;
        };
        for path in entries.filter_map(|entry| Some(entry.ok()?.path())) {
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let read = fs::File::open(&path)
                .ok()
                .and_then(|file| serde_json::from_reader::<_, KeptFile>(BufReader::new(file)).ok());
            match read {
                Some(file) if file.format_version == FORMAT_VERSION => {
                    all.add_all(&file);
                }
                _ => log::warn!("a file of earlier RomM checksums could not be read; left out"),
            }
        }
        all
    }

    /// What the current import says of the files it lists: only the fields
    /// needed, as an import can hold every game of a server.
    pub(crate) fn current_import(&self) -> Checksums {
        #[derive(Deserialize)]
        struct Import {
            records: Vec<ImportRecord>,
        }
        let mut all = Checksums::default();
        let import = fs::read(self.provider.join(CACHE_FILE_NAME))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Import>(&bytes).ok());
        for record in import.into_iter().flat_map(|import| import.records) {
            if let (Some(path), Some(size)) = (record.archivefs_path, record.file_size_bytes)
                && let Some(hash) = sha1_of(&record.hashes)
            {
                all.add(path, size, hash);
            }
        }
        all
    }

    /// Keeps `file`, which the person chose, beside the others. The same
    /// checksums added twice are one file. Returns its name.
    pub(crate) fn add(&self, file: &KeptFile) -> std::io::Result<String> {
        use sha2::{Digest, Sha256};
        let bytes = serde_json::to_vec(file)?;
        let digest: String = Sha256::digest(&bytes)
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let name = format!("{ADDED}{digest}.json");
        let directory = self.provider.join(DIRECTORY);
        fs::create_dir_all(&directory)?;
        let mut written = tempfile::NamedTempFile::new_in(&directory)?;
        written.write_all(&bytes)?;
        written.as_file().sync_all()?;
        match written.persist_noclobber(directory.join(&name)) {
            Ok(_) => Ok(name),
            Err(failed) if failed.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(name),
            Err(failed) => Err(failed.error),
        }
    }

    /// The names of the files the person added.
    pub(crate) fn added(&self) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(self.provider.join(DIRECTORY))
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| is_added(name))
            .collect();
        names.sort();
        names
    }

    /// Takes out one file the person added; never one EmuWiz kept itself.
    pub(crate) fn take_out(&self, name: &str) -> std::io::Result<()> {
        if !is_added(name) {
            return Err(std::io::ErrorKind::InvalidInput.into());
        }
        fs::remove_file(self.provider.join(DIRECTORY).join(name))
    }

    /// Before `next` replaces `previous`: keeps the checksums of the paths
    /// that `next` no longer lists with the same contents. Returns how many.
    pub(crate) fn keep_before_replacing(
        &self,
        previous: &IdentityCache,
        next: &IdentityCache,
    ) -> std::io::Result<usize> {
        let still: HashSet<(&Path, &str)> = next
            .records
            .iter()
            .filter_map(|record| {
                Some((record.archivefs_path.as_deref()?, sha1_of(&record.hashes)?))
            })
            .collect();
        let gone: BTreeMap<&Path, (u64, &str)> = previous
            .records
            .iter()
            .filter_map(|record| {
                let path = record.archivefs_path.as_deref()?;
                let hash = sha1_of(&record.hashes)?;
                (!still.contains(&(path, hash))).then_some((path, (record.file_size_bytes?, hash)))
            })
            .collect();
        if gone.is_empty() {
            return Ok(0);
        }
        let file = KeptFile {
            format_version: FORMAT_VERSION,
            imported_at_unix_seconds: previous.imported_at_unix_seconds,
            checksums: gone
                .iter()
                .map(|(path, (size, hash))| Kept {
                    path: path.to_path_buf(),
                    size_bytes: *size,
                    sha1: (*hash).to_string(),
                })
                .collect(),
        };
        let directory = self.provider.join(DIRECTORY);
        fs::create_dir_all(&directory)?;
        // One replaced import is one file, whatever happens on the way: it is
        // complete under its own name or not there.
        let mut written = tempfile::NamedTempFile::new_in(&directory)?;
        serde_json::to_writer(&mut written, &file)?;
        written.flush()?;
        written.as_file().sync_all()?;
        let mut number = 0;
        loop {
            let name = format!("import-{}-{number}.json", previous.imported_at_unix_seconds);
            match written.persist_noclobber(directory.join(name)) {
                Ok(_) => return Ok(gone.len()),
                Err(failed) if failed.error.kind() == std::io::ErrorKind::AlreadyExists => {
                    written = failed.file;
                    number += 1;
                }
                Err(failed) => return Err(failed.error),
            }
        }
    }
}

fn is_added(name: &str) -> bool {
    name.strip_prefix(ADDED)
        .and_then(|rest| rest.strip_suffix(".json"))
        .is_some_and(|digest| digest.len() == 16 && digest.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn sha1_of(hashes: &[super::model::ExternalHash]) -> Option<&str> {
    hashes
        .iter()
        .find(|hash| hash.algorithm == HashAlgorithm::Sha1)
        .map(|hash| hash.value.as_str())
}

#[cfg(test)]
#[path = "earlier_checksums_tests.rs"]
mod tests;
