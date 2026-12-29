//! Option C: cheats for a loose ADF applied by the running emulator, for one
//! start only. Nothing is written to the disk image, to saves or to the
//! emulator's own settings.
//!
//! This turns the plan (which trainers are for this exact disk and release)
//! and the person's switches into a short script of emulator commands, and
//! says per emulator what it can and cannot express. A trainer whose guard or
//! timing the emulator cannot express is "unsupported on <emulator>" and is
//! never applied blind.
//!
//! Which route is used: the commands are **passed to the one running process
//! for that start** (Amiberry's local control socket, one line per command).
//! No file is written for the emulator. The person's choices (which trainers
//! are switched on for which disk) are kept by EmuWiz in its own folder; they
//! are replayed at each start.
//!
//! Evidence: the command forms come from the installed programs' own text
//! (`PHOENIX-AMIGA-CHEAT-INTERFACES.md`). No cheat has yet been shown working
//! in a jailed run, so every trainer reads "untested" until a run is recorded.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::model::{AmigaMemoryWidth, AmigaMemoryWrite, AmigaTrainer, AmigaTrainerTiming};
use super::plan::{AmigaTrainerBlocker, AmigaTrainerPlan, AmigaTrainerSelection};

/// The emulators an Amiga disk can be started in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AmigaEmulator {
    Amiberry,
    FsUae,
    LibretroPuae,
}

impl AmigaEmulator {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Amiberry => "Amiberry",
            Self::FsUae => "FS-UAE",
            Self::LibretroPuae => "RetroArch (PUAE core)",
        }
    }
}

/// Whether the cheat has been seen working in a real run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum TrainerProof {
    /// Seen working in a recorded run on this emulator.
    Tested,
    /// Expressible, but no recorded run yet.
    Untested,
    /// This emulator cannot express it.
    Unsupported,
}

impl TrainerProof {
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Tested => "Tested",
            Self::Untested => "Untested",
            Self::Unsupported => "Not supported",
        }
    }
}

/// A trainer's standing for one emulator, in plain words for the panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TrainerStanding {
    pub index: usize,
    pub title: String,
    /// `Some` when it is not for this disk or release.
    pub not_for_this_version: Option<String>,
    pub proof: TrainerProof,
    /// Why this emulator cannot express it, when `proof` is `Unsupported`.
    pub unsupported_reason: Option<String>,
    /// Whether the person has it switched on for this disk.
    pub switched_on: bool,
}

/// A stable name for a trainer inside one trainer file: what it writes, not
/// where it sat in the file, so a re-ordered file keeps the person's choice.
#[must_use]
pub fn trainer_key(trainer: &AmigaTrainer) -> String {
    let mut hash = Sha256::new();
    hash.update(trainer.title.as_bytes());
    for write in &trainer.writes {
        hash.update(write.address.to_be_bytes());
        hash.update(write.value.to_be_bytes());
        hash.update([write.width.bytes() as u8]);
    }
    let digest = hash.finalize();
    digest[..8]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Which trainers are switched on for which disk (by whole-image SHA-256).
/// Kept in EmuWiz's own folder, never beside the image.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrainerChoices {
    #[serde(default)]
    on: BTreeMap<String, BTreeSet<String>>,
    /// Recorded runs: `disk sha256 -> emulator -> trainer keys` seen working.
    #[serde(default)]
    tested: BTreeMap<String, BTreeMap<AmigaEmulator, BTreeSet<String>>>,
}

const CHOICES_FILE: &str = "amiga-adf-trainer-choices.json";
const MAX_CHOICES_BYTES: u64 = 1024 * 1024;

impl TrainerChoices {
    pub fn load(folder: &Path) -> Result<Self, String> {
        let path = folder.join(CHOICES_FILE);
        match std::fs::symlink_metadata(&path) {
            Ok(meta) if meta.file_type().is_file() && meta.len() <= MAX_CHOICES_BYTES => {
                let text = std::fs::read_to_string(&path)
                    .map_err(|_| "the trainer choices could not be read".to_string())?;
                serde_json::from_str(&text)
                    .map_err(|_| "the trainer choices file is damaged".to_string())
            }
            Ok(_) => Err("the trainer choices file is not an ordinary file".to_string()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(_) => Err("the trainer choices could not be checked".to_string()),
        }
    }

    pub fn save(&self, folder: &Path) -> Result<(), String> {
        let path: PathBuf = folder.join(CHOICES_FILE);
        let temporary = folder.join(format!(".{CHOICES_FILE}.new"));
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        std::fs::write(&temporary, text)
            .and_then(|()| std::fs::rename(&temporary, &path))
            .map_err(|_| "the trainer choices could not be saved".to_string())
    }

    #[must_use]
    pub fn is_on(&self, disk_sha256: &str, key: &str) -> bool {
        self.on
            .get(disk_sha256)
            .is_some_and(|keys| keys.contains(key))
    }

    pub fn set(&mut self, disk_sha256: &str, key: &str, on: bool) {
        let keys = self.on.entry(disk_sha256.to_string()).or_default();
        if on {
            keys.insert(key.to_string());
        } else {
            keys.remove(key);
        }
        if keys.is_empty() {
            self.on.remove(disk_sha256);
        }
    }

    /// Records that a run showed this trainer working on this emulator.
    pub fn record_tested(&mut self, disk_sha256: &str, emulator: AmigaEmulator, key: &str) {
        self.tested
            .entry(disk_sha256.to_string())
            .or_default()
            .entry(emulator)
            .or_default()
            .insert(key.to_string());
    }

    fn is_tested(&self, disk_sha256: &str, emulator: AmigaEmulator, key: &str) -> bool {
        self.tested
            .get(disk_sha256)
            .and_then(|by_emulator| by_emulator.get(&emulator))
            .is_some_and(|keys| keys.contains(key))
    }
}

/// Why `emulator` cannot express this trainer, or `None` when it can.
#[must_use]
pub fn unsupported_on(trainer: &AmigaTrainer, emulator: AmigaEmulator) -> Option<String> {
    match emulator {
        AmigaEmulator::FsUae => {
            return Some(
                "FS-UAE has no control socket: its debugger would have to be driven through the \
                 process's console, which EmuWiz does not do"
                    .to_string(),
            );
        }
        AmigaEmulator::LibretroPuae => {
            return Some(
                "which cheat forms the RetroArch PUAE core honours is not established".to_string(),
            );
        }
        AmigaEmulator::Amiberry => {}
    }
    if trainer.writes.is_empty() {
        return Some("it has nothing to write".to_string());
    }
    if trainer
        .writes
        .iter()
        .any(|write| write.timing == AmigaTrainerTiming::Unknown)
    {
        return Some(
            "the source does not say when it should be applied, and a cheat is never applied \
             blind"
                .to_string(),
        );
    }
    None
}

/// One command for the emulator. The lines are fixed forms with numbers only:
/// nothing from the trainer file is ever placed in a command as text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RuntimeStep {
    /// Read the value first; the write that follows is skipped when it does
    /// not equal `expected` (the trainer's own guard).
    Guard {
        address: u32,
        width: AmigaMemoryWidth,
        expected: u32,
    },
    Write {
        address: u32,
        width: AmigaMemoryWidth,
        value: u32,
    },
    /// Keep the value in place (the debugger's watchpoint with the freeze
    /// flag), for a cheat that must hold every frame.
    Freeze {
        watchpoint: u32,
        address: u32,
        width: AmigaMemoryWidth,
        value: u32,
    },
}

impl RuntimeStep {
    /// The Amiberry control-socket line.
    #[must_use]
    pub fn amiberry_line(&self) -> String {
        match *self {
            Self::Guard { address, width, .. } => {
                format!("READ_MEM {address:#010x} {}", width.bytes())
            }
            Self::Write {
                address,
                width,
                value,
            } => format!("WRITE_MEM {address:#010x} {} {value:#x}", width.bytes()),
            Self::Freeze {
                watchpoint,
                address,
                width,
                value,
            } => format!(
                "MONITOR w {watchpoint} {address:#010x} {} W F V{value:#x}",
                width.bytes()
            ),
        }
    }
}

/// What to send for one start, in order, after the machine is running.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StartScript {
    pub steps: Vec<(usize, RuntimeStep)>,
    /// The trainers that went into it, by index.
    pub included: Vec<usize>,
}

fn steps_for(trainer: &AmigaTrainer, next_watchpoint: &mut u32) -> Vec<RuntimeStep> {
    let mut steps = Vec::new();
    for write in &trainer.writes {
        let AmigaMemoryWrite {
            width,
            address,
            value,
            original,
            timing,
        } = *write;
        if let Some(expected) = original {
            steps.push(RuntimeStep::Guard {
                address,
                width,
                expected,
            });
        }
        if timing == AmigaTrainerTiming::EveryFrame {
            steps.push(RuntimeStep::Freeze {
                watchpoint: *next_watchpoint,
                address,
                width,
                value,
            });
            *next_watchpoint += 1;
        } else {
            steps.push(RuntimeStep::Write {
                address,
                width,
                value,
            });
        }
    }
    steps
}

/// The standing of every trainer for `emulator`, and the script for the ones
/// that are for this disk, expressible, and switched on. The image is not
/// opened here: the plan already holds its checksum.
#[must_use]
pub fn build_start(
    plan: &AmigaTrainerPlan,
    trainers: &[AmigaTrainer],
    choices: &TrainerChoices,
    emulator: AmigaEmulator,
) -> (Vec<TrainerStanding>, StartScript) {
    let disk = plan.media_sha256.as_str();
    let mut standings = Vec::new();
    let mut script = StartScript::default();
    let mut watchpoint = 0u32;
    for trainer in trainers {
        let key = trainer_key(trainer);
        let assessment = plan.assessment(trainer.index);
        let not_for_this_version = assessment.and_then(|assessment| {
            assessment
                .blockers
                .iter()
                .find(|blocker| {
                    matches!(
                        blocker,
                        AmigaTrainerBlocker::ReleaseMismatch
                            | AmigaTrainerBlocker::RevisionMismatch
                            | AmigaTrainerBlocker::RegionMismatch
                            | AmigaTrainerBlocker::MediaNotTargeted
                            | AmigaTrainerBlocker::WrongDisk { .. }
                    )
                })
                .map(|_| "Not for this version of the game".to_string())
        });
        let usable_plan = assessment.is_some_and(|assessment| assessment.can_plan());
        let unsupported_reason = unsupported_on(trainer, emulator);
        let proof = if unsupported_reason.is_some() {
            TrainerProof::Unsupported
        } else if choices.is_tested(disk, emulator, &key) {
            TrainerProof::Tested
        } else {
            TrainerProof::Untested
        };
        let switched_on = choices.is_on(disk, &key);
        let selected = assessment
            .is_some_and(|assessment| assessment.selection != AmigaTrainerSelection::NotChosen)
            || plan.selected.contains(&trainer.index);
        if switched_on
            && usable_plan
            && selected
            && not_for_this_version.is_none()
            && unsupported_reason.is_none()
        {
            for step in steps_for(trainer, &mut watchpoint) {
                script.steps.push((trainer.index, step));
            }
            script.included.push(trainer.index);
        }
        standings.push(TrainerStanding {
            index: trainer.index,
            title: trainer.title.clone(),
            not_for_this_version,
            proof,
            unsupported_reason,
            switched_on,
        });
    }
    (standings, script)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::amiga_adf_trainer::model::{
        AmigaMediaRef, AmigaTrainerMechanism, AmigaTrainerScope, AmigaTrainerSource,
        AmigaTrainerTarget,
    };

    fn trainer(index: usize, timing: AmigaTrainerTiming, original: Option<u32>) -> AmigaTrainer {
        AmigaTrainer {
            index,
            platform: "Amiga".to_string(),
            title: format!("Infinite lives {index}"),
            description: None,
            mechanism: AmigaTrainerMechanism::MemoryWrite,
            target: AmigaTrainerTarget {
                media: vec![AmigaMediaRef {
                    sha256: "a".repeat(64),
                    disk: None,
                }],
                scope: AmigaTrainerScope::Disk(1),
                release: None,
                region: None,
                revision: None,
            },
            writes: vec![AmigaMemoryWrite {
                width: AmigaMemoryWidth::Byte,
                address: 0x0001_2345,
                value: 9,
                original,
                timing,
            }],
            source: AmigaTrainerSource {
                name: "fixture".to_string(),
                reference: None,
            },
        }
    }

    #[test]
    fn the_lines_are_fixed_forms_with_numbers_only() {
        let mut next = 0;
        let lines: Vec<String> = steps_for(
            &trainer(0, AmigaTrainerTiming::AfterBoot, Some(3)),
            &mut next,
        )
        .iter()
        .map(RuntimeStep::amiberry_line)
        .collect();
        assert_eq!(
            lines,
            ["READ_MEM 0x00012345 1", "WRITE_MEM 0x00012345 1 0x9"]
        );
        let frozen: Vec<String> =
            steps_for(&trainer(1, AmigaTrainerTiming::EveryFrame, None), &mut next)
                .iter()
                .map(RuntimeStep::amiberry_line)
                .collect();
        assert_eq!(frozen, ["MONITOR w 0 0x00012345 1 W F V0x9"]);
    }

    #[test]
    fn a_trainer_the_emulator_cannot_express_is_never_applied_blind() {
        let unknown = trainer(0, AmigaTrainerTiming::Unknown, None);
        let known = trainer(1, AmigaTrainerTiming::AfterBoot, None);
        assert!(unsupported_on(&unknown, AmigaEmulator::Amiberry).is_some());
        assert!(unsupported_on(&known, AmigaEmulator::Amiberry).is_none());
        assert!(unsupported_on(&known, AmigaEmulator::FsUae).is_some());
        assert!(unsupported_on(&known, AmigaEmulator::LibretroPuae).is_some());
    }

    #[test]
    fn choices_are_kept_per_disk_and_survive_a_restart() {
        let folder = tempfile::tempdir().unwrap();
        let first = trainer(0, AmigaTrainerTiming::AfterBoot, None);
        let key = trainer_key(&first);
        let mut choices = TrainerChoices::default();
        choices.set("disk-a", &key, true);
        choices.record_tested("disk-a", AmigaEmulator::Amiberry, &key);
        choices.save(folder.path()).unwrap();
        let again = TrainerChoices::load(folder.path()).unwrap();
        assert!(again.is_on("disk-a", &key));
        assert!(
            !again.is_on("disk-b", &key),
            "another disk is not switched on"
        );
        assert!(again.is_tested("disk-a", AmigaEmulator::Amiberry, &key));
        assert!(!again.is_tested("disk-a", AmigaEmulator::FsUae, &key));
        let mut off = again;
        off.set("disk-a", &key, false);
        assert!(!off.is_on("disk-a", &key));
        // The key follows what the trainer writes, not its place in the file.
        let moved = trainer(7, AmigaTrainerTiming::AfterBoot, None);
        let mut renamed = moved.clone();
        renamed.index = 0;
        assert_eq!(trainer_key(&renamed), trainer_key(&moved));
    }

    #[test]
    fn a_damaged_or_linked_choices_file_is_refused_not_trusted() {
        let folder = tempfile::tempdir().unwrap();
        std::fs::write(folder.path().join(CHOICES_FILE), "{ not json").unwrap();
        assert!(TrainerChoices::load(folder.path()).is_err());
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(
            folder.path().join(CHOICES_FILE),
            other.path().join(CHOICES_FILE),
        )
        .unwrap();
        assert!(TrainerChoices::load(other.path()).is_err());
    }
}
