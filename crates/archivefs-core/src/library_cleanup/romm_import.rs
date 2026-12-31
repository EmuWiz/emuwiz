//! Checksums of an earlier RomM import, added by the person if they want to.
//! They only help to recognise games that moved: which contents RomM read at
//! a place whose file has gone. A preview says how many old records they would
//! resolve before anything is kept. Nothing is downloaded, no metadata is read
//! or changed, and what was added can be taken out again.

use std::collections::HashSet;
use std::path::Path;
use std::sync::atomic::AtomicBool;

use super::CleanupProgress;
use crate::bounded_paths::PathGate;
use crate::identity_source::earlier_checksums::{EarlierChecksums, KeptFile};
use crate::{ArchiveFsError, Database, Result};

/// What a file of checksums would add.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecksumPreview {
    file: KeptFile,
    /// Checksums in the file.
    pub checksums: usize,
    /// Old records that would be shown to have moved, and are not now.
    pub resolves: usize,
}

fn kept_for(db: &Database) -> Result<EarlierChecksums> {
    EarlierChecksums::beside(db.path())
        .ok_or_else(|| ArchiveFsError::Config("The library's folder is not known.".into()))
}

/// Reads `file` and counts what it would resolve. Changes nothing.
pub fn preview(
    db: &Database,
    gate: &PathGate,
    file: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(CleanupProgress),
) -> Result<ChecksumPreview> {
    let file = KeptFile::read(file).map_err(ArchiveFsError::Config)?;
    let _once = crate::catalogue_supersession::read_journals_once();
    let proven = |more: Option<&KeptFile>| -> Result<HashSet<i64>> {
        let follow = super::Follow::new(cancel, progress);
        let looked = super::classified(db, gate, None, true, more, &follow)?;
        let clear = looked.clear.iter().filter(|m| m.basis.is_proof());
        Ok(clear.map(|m| m.old).collect())
    };
    let now = proven(None)?;
    let with = proven(Some(&file))?;
    Ok(ChecksumPreview {
        checksums: file.len(),
        resolves: with.difference(&now).count(),
        file,
    })
}

/// Keeps the checksums of `preview` for the clean-up.
pub fn add(db: &Database, preview: &ChecksumPreview) -> Result<()> {
    kept_for(db)?.add(&preview.file).map_err(|error| {
        ArchiveFsError::Config(format!("The checksums could not be kept: {error}"))
    })?;
    Ok(())
}

/// How many files of checksums the person has added.
pub fn added(database: &Path) -> usize {
    EarlierChecksums::beside(database).map_or(0, |kept| kept.added().len())
}

/// Takes out every file the person added. What EmuWiz kept itself, RomM's
/// current import and the library stay as they are.
pub fn take_out(db: &Database) -> Result<usize> {
    let kept = kept_for(db)?;
    let names = kept.added();
    for name in &names {
        kept.take_out(name).map_err(|error| {
            ArchiveFsError::Config(format!("The checksums could not be taken out: {error}"))
        })?;
    }
    Ok(names.len())
}
