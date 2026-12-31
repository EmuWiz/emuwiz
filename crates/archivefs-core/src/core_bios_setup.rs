//! Putting the player's own BIOS files where a RetroArch core looks for them.
//!
//! One remembered BIOS folder (see [`crate::bios_folder`]) is the source. The
//! destination is RetroArch's system folder, which the caller reads from the
//! installation's own settings. Setup is a preview first, then a COPY:
//!
//! * a file is never moved, and the original is only ever read;
//! * a file that is already there with the same bytes is left alone;
//! * a file that is already there with other bytes is a conflict, shown and
//!   never overwritten;
//! * the copy is journalled so Undo removes only what this setup created, and
//!   only while the file is still the one it wrote.
//!
//! A file is "verified" when its MD5 is on the known list, "probably" when only
//! its name matches (said so, never presented as verified), and "different"
//! when its name matches but its checksum does not: such a file is not copied.

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

use md5::Md5;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// One file a core wants.
#[derive(Debug, Clone, Copy)]
pub struct CoreBiosFile {
    /// The name the core looks for.
    pub name: &'static str,
    /// Other names the same file is commonly kept under in a collection.
    pub also_called: &'static [&'static str],
    /// Known MD5s (lower-case hex); empty when no reviewed list exists.
    pub md5: &'static [&'static str],
}

/// One system's core and where its files go under RetroArch's system folder.
#[derive(Debug, Clone, Copy)]
pub struct CoreBiosSystem {
    /// The platform name the library uses.
    pub system: &'static str,
    pub core: &'static str,
    /// A folder inside the system folder; empty for the system folder itself.
    pub subdir: &'static str,
    pub files: &'static [CoreBiosFile],
}

const fn file(name: &'static str) -> CoreBiosFile {
    CoreBiosFile {
        name,
        also_called: &[],
        md5: &[],
    }
}

const fn checked(name: &'static str, md5: &'static [&'static str]) -> CoreBiosFile {
    CoreBiosFile {
        name,
        also_called: &[],
        md5,
    }
}

/// Reviewed against each core's published requirements.
pub const CORE_BIOS: &[CoreBiosSystem] = &[
    CoreBiosSystem {
        system: "Sharp X68000",
        core: "px68k",
        subdir: "keropi",
        files: &[
            file("iplrom.dat"),
            file("cgrom.dat"),
            file("iplrom30.dat"),
            file("iplromco.dat"),
            file("iplromxv.dat"),
        ],
    },
    CoreBiosSystem {
        system: "NEC PC-8801",
        // The names are the ones the core itself declares (its .info file) and that
        // EmuWiz's own readiness check looks for: the check is exact-case.
        core: "quasi88",
        subdir: "quasi88",
        files: &[
            file("n88.rom"),
            file("n88_0.rom"),
            file("n88_1.rom"),
            file("n88_2.rom"),
            file("n88_3.rom"),
            file("n88n.rom"),
            file("disk.rom"),
            file("n88knj1.rom"),
            file("n88knj2.rom"),
            file("n88jisho.rom"),
            file("n88sub.rom"),
            file("n80.rom"),
            file("font.rom"),
        ],
    },
    CoreBiosSystem {
        system: "Saturn",
        core: "mednafen_saturn",
        subdir: "",
        files: &[
            checked("sega_101.bin", &["85ec9ca47d8f6807718151cbcca8b964"]),
            checked("mpr-17933.bin", &["3240872c70984b6cbfda1586cab68dbe"]),
        ],
    },
    CoreBiosSystem {
        system: "PC Engine CD",
        core: "mednafen_pce_fast",
        subdir: "",
        files: &[checked(
            "syscard3.pce",
            &["38179df8f4ac870017db21ebcbf53114"],
        )],
    },
    CoreBiosSystem {
        system: "Neo Geo CD",
        core: "neocd",
        subdir: "neocd",
        files: &[
            file("neocd.bin"),
            file("neocd_f.rom"),
            file("neocd_sf.rom"),
            file("neocd_z.rom"),
            file("neocd_sz.rom"),
        ],
    },
    CoreBiosSystem {
        system: "Atari Lynx",
        core: "handy",
        subdir: "",
        files: &[checked(
            "lynxboot.img",
            &["fcd403db69f54290b51035d82f835e7b"],
        )],
    },
    CoreBiosSystem {
        system: "ColecoVision",
        core: "gearcoleco",
        subdir: "",
        files: &[CoreBiosFile {
            name: "colecovision.rom",
            also_called: &["bioscv.rom"],
            md5: &["2c66f5911e5b42b8ebe113403548eee7"],
        }],
    },
    CoreBiosSystem {
        system: "Atari7800",
        core: "prosystem",
        subdir: "",
        files: &[
            checked("7800 BIOS (U).rom", &["0763f1ffb006ddbe32e52d497ee848ae"]),
            checked("7800 BIOS (E).rom", &["397bb566584be7b9764e7a68974c4263"]),
        ],
    },
];

#[must_use]
pub fn system_for(system: &str) -> Option<&'static CoreBiosSystem> {
    CORE_BIOS
        .iter()
        .find(|entry| entry.system.eq_ignore_ascii_case(system))
}

/// How sure we are the file is the right one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Evidence {
    /// The checksum is on the known list.
    Verified,
    /// Only the name matches; no known list for this file.
    Probably,
    /// The name matches but the checksum is not a known one: not copied.
    Different,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Step {
    /// Will be copied.
    Copy,
    /// Already there with the same bytes.
    AlreadyThere,
    /// There with other bytes: shown, never overwritten.
    Conflict,
    /// The remembered folder does not hold it.
    NotInFolder,
    /// In the folder, but not the file the core wants (see [`Evidence`]).
    NotCopied,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlanItem {
    pub name: String,
    pub source: Option<PathBuf>,
    pub destination: PathBuf,
    pub step: Step,
    pub evidence: Option<Evidence>,
}

impl PlanItem {
    /// One plain sentence for the preview.
    #[must_use]
    pub fn sentence(&self) -> String {
        let how = match self.evidence {
            Some(Evidence::Verified) => "checked against the known file",
            Some(Evidence::Probably) => "probably the right one (matched by name only)",
            Some(Evidence::Different) => "not the usual file (its checksum differs)",
            None => "",
        };
        match self.step {
            Step::Copy => format!("Copy {} - {how}", self.name),
            Step::AlreadyThere => format!("{} is already there", self.name),
            Step::Conflict => format!(
                "{} is already there but is a different file; it is left as it is",
                self.name
            ),
            Step::NotInFolder => format!("{} is not in your BIOS folder", self.name),
            Step::NotCopied => format!("{} is {how}; it is not copied", self.name),
        }
    }
}

const SEARCH_DEPTH: usize = 3;

/// First ordinary file called `name` (any letter case) under `folder`, nearest
/// first. Links are never followed or returned.
fn find_in_folder(folder: &Path, names: &[&str]) -> Option<PathBuf> {
    let mut level = vec![folder.to_path_buf()];
    for _ in 0..=SEARCH_DEPTH {
        let mut next = Vec::new();
        for dir in &level {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            let mut entries: Vec<_> = entries.flatten().collect();
            entries.sort_by_key(fs::DirEntry::file_name);
            for entry in entries {
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_symlink() {
                    continue;
                }
                if kind.is_dir() {
                    next.push(entry.path());
                } else if kind.is_file() {
                    let found = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if names.iter().any(|n| n.to_ascii_lowercase() == found) {
                        return Some(entry.path());
                    }
                }
            }
        }
        level = next;
    }
    None
}

fn hashes(path: &Path) -> std::io::Result<(String, String)> {
    let mut input = fs::File::open(path)?;
    let (mut md5, mut sha) = (Md5::new(), Sha256::new());
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let n = input.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        md5.update(&buffer[..n]);
        sha.update(&buffer[..n]);
    }
    Ok((hex(&md5.finalize()), hex(&sha.finalize())))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Read-only: what setup would do for `system`, copying from `bios_folder`
/// into `system_dir` (RetroArch's system folder). `None` for a system with no
/// reviewed entry.
#[must_use]
pub fn preview(bios_folder: &Path, system_dir: &Path, system: &str) -> Option<Vec<PlanItem>> {
    let entry = system_for(system)?;
    let target_dir = if entry.subdir.is_empty() {
        system_dir.to_path_buf()
    } else {
        system_dir.join(entry.subdir)
    };
    Some(
        entry
            .files
            .iter()
            .map(|wanted| plan_one(bios_folder, &target_dir, wanted))
            .collect(),
    )
}

fn plan_one(bios_folder: &Path, target_dir: &Path, wanted: &CoreBiosFile) -> PlanItem {
    let destination = target_dir.join(wanted.name);
    let mut names = vec![wanted.name];
    names.extend(wanted.also_called);
    let Some(source) = find_in_folder(bios_folder, &names) else {
        return PlanItem {
            name: wanted.name.into(),
            source: None,
            destination,
            step: Step::NotInFolder,
            evidence: None,
        };
    };
    let mut item = PlanItem {
        name: wanted.name.into(),
        source: Some(source.clone()),
        destination: destination.clone(),
        step: Step::Copy,
        evidence: Some(Evidence::Probably),
    };
    let Ok((md5, sha)) = hashes(&source) else {
        item.step = Step::NotInFolder;
        item.evidence = None;
        return item;
    };
    if !wanted.md5.is_empty() {
        item.evidence = Some(if wanted.md5.contains(&md5.as_str()) {
            Evidence::Verified
        } else {
            item.step = Step::NotCopied;
            Evidence::Different
        });
        if item.step == Step::NotCopied {
            return item;
        }
    }
    // Whatever is at the destination decides the step; a link there is a
    // conflict, never followed.
    match fs::symlink_metadata(&destination) {
        Err(_) => {}
        Ok(meta) if meta.file_type().is_file() => {
            item.step = match hashes(&destination) {
                Ok((_, there)) if there == sha => Step::AlreadyThere,
                _ => Step::Conflict,
            };
        }
        Ok(_) => item.step = Step::Conflict,
    }
    item
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CopiedFile {
    pub destination: PathBuf,
    pub sha256: String,
    /// True when this setup also created the folder it sits in.
    pub made_folder: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
pub struct SetupJournal {
    pub copied: Vec<CopiedFile>,
}

/// Copies every `Copy` step of `items`. `system_dir` must already exist (it is
/// RetroArch's own folder; setup never invents it). Nothing is overwritten.
/// The journal is written after every file, so an interruption still lets Undo
/// find what was copied.
pub fn apply(
    items: &[PlanItem],
    system_dir: &Path,
    journal_file: &Path,
) -> Result<SetupJournal, String> {
    match fs::symlink_metadata(system_dir) {
        Ok(meta) if meta.file_type().is_dir() => {}
        _ => {
            return Err(format!(
                "RetroArch's system folder {} is not an ordinary folder, so nothing was copied.",
                system_dir.display()
            ));
        }
    }
    let mut journal = SetupJournal::default();
    for item in items.iter().filter(|item| item.step == Step::Copy) {
        let Some(source) = &item.source else { continue };
        let folder = item
            .destination
            .parent()
            .ok_or("the destination has no folder")?;
        let made_folder = if folder.exists() {
            false
        } else {
            fs::create_dir(folder)
                .map_err(|e| format!("could not make {}: {e}", folder.display()))?;
            true
        };
        let mut input = fs::File::open(source)
            .map_err(|e| format!("could not read {}: {e}", source.display()))?;
        // create_new: never replaces a file that appeared since the preview.
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&item.destination)
            .map_err(|e| format!("did not copy {}: {e}", item.name))?;
        let copied = std::io::copy(&mut input, &mut output).and_then(|_| output.sync_all());
        drop(output);
        if let Err(error) = copied {
            // Only the file just created by this call.
            let _ = fs::remove_file(&item.destination);
            return Err(format!("copying {} failed: {error}", item.name));
        }
        let (_, sha256) = hashes(&item.destination).map_err(|e| e.to_string())?;
        journal.copied.push(CopiedFile {
            destination: item.destination.clone(),
            sha256,
            made_folder,
        });
        save_journal(journal_file, &journal)?;
    }
    Ok(journal)
}

fn save_journal(file: &Path, journal: &SetupJournal) -> Result<(), String> {
    let text = serde_json::to_string_pretty(journal).map_err(|e| e.to_string())?;
    let temp = file.with_extension("tmp");
    let mut out = fs::File::create(&temp).map_err(|e| e.to_string())?;
    out.write_all(text.as_bytes()).map_err(|e| e.to_string())?;
    out.sync_all().map_err(|e| e.to_string())?;
    fs::rename(&temp, file).map_err(|e| e.to_string())
}

/// Removes only what the journal says was copied, and only a file that still
/// has the bytes written. A changed file is kept and counted. Folders this
/// setup made are removed only when empty. Returns (removed, kept).
pub fn undo(journal_file: &Path) -> Result<(usize, usize), String> {
    let text = fs::read_to_string(journal_file).map_err(|e| e.to_string())?;
    let journal: SetupJournal = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let (mut removed, mut kept) = (0, 0);
    for copied in journal.copied.iter().rev() {
        let same = fs::symlink_metadata(&copied.destination)
            .is_ok_and(|meta| meta.file_type().is_file())
            && hashes(&copied.destination).is_ok_and(|(_, sha)| sha == copied.sha256);
        if same && fs::remove_file(&copied.destination).is_ok() {
            removed += 1;
            if copied.made_folder
                && let Some(folder) = copied.destination.parent()
            {
                // Fails (and is left) unless the folder is empty.
                let _ = fs::remove_dir(folder);
            }
        } else {
            kept += 1;
        }
    }
    if kept == 0 {
        let _ = fs::remove_file(journal_file);
    }
    Ok((removed, kept))
}

/// A folder EmuWiz found that looks like the player's BIOS collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Proposal {
    pub folder: PathBuf,
    /// How many of the files the cores want it holds (by name).
    pub recognised: usize,
}

/// Folders named by a MAME settings file's `rompath` line (the first
/// `rompath` only; `;` separates folders, and ones that are not absolute are
/// ignored). Pure text: nothing is read from disk.
#[must_use]
pub fn folders_from_mame_ini(text: &str) -> Vec<PathBuf> {
    text.lines()
        .filter_map(|line| line.trim().strip_prefix("rompath"))
        .find(|rest| rest.starts_with(char::is_whitespace))
        .map(|rest| {
            rest.trim()
                .split(';')
                .map(|folder| PathBuf::from(folder.trim().trim_matches('"')))
                .filter(|folder| folder.is_absolute())
                .collect()
        })
        .unwrap_or_default()
}

const MAX_ENTRIES_LOOKED_AT: usize = 20_000;

/// How many distinct BIOS file names from [`CORE_BIOS`] the folder holds,
/// looking at most [`SEARCH_DEPTH`] folders down and at a bounded number of
/// entries. Links are not followed.
#[must_use]
pub fn recognised_files(folder: &Path) -> usize {
    use std::collections::BTreeSet;
    let wanted: BTreeSet<String> = CORE_BIOS
        .iter()
        .flat_map(|system| system.files)
        .flat_map(|f| std::iter::once(f.name).chain(f.also_called.iter().copied()))
        .map(str::to_ascii_lowercase)
        .collect();
    let mut found = BTreeSet::new();
    let mut level = vec![folder.to_path_buf()];
    let mut looked = 0;
    for _ in 0..=SEARCH_DEPTH {
        let mut next = Vec::new();
        for dir in &level {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                looked += 1;
                if looked > MAX_ENTRIES_LOOKED_AT {
                    return found.len();
                }
                let Ok(kind) = entry.file_type() else {
                    continue;
                };
                if kind.is_dir() {
                    next.push(entry.path());
                } else if kind.is_file() {
                    let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
                    if wanted.contains(&name) {
                        found.insert(name);
                    }
                }
            }
        }
        level = next;
    }
    found.len()
}

/// The best folder among `candidates` (the one holding most recognised
/// files), or `None` when none holds any. Read-only.
#[must_use]
pub fn propose_collection(candidates: &[PathBuf]) -> Option<Proposal> {
    candidates
        .iter()
        .filter(|folder| folder.is_dir())
        .map(|folder| Proposal {
            folder: folder.clone(),
            recognised: recognised_files(folder),
        })
        .filter(|proposal| proposal.recognised > 0)
        .max_by_key(|proposal| proposal.recognised)
}

#[cfg(test)]
mod tests;
