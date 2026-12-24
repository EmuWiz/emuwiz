//! Checks catalogues that have never been checked, or changed since, so
//! nobody has to press "Validate all" before a catalogue can be used.
//!
//! A catalogue with no current verdict is shown as needing validation and is
//! left out of the one-game check. This module gives every such enabled file
//! its verdict through the same `validate_dat_source` the page uses, then
//! saves the verdicts. It reads the DATs and writes only the catalogue list's
//! health fields, under the registry's own lock and revision check, so an
//! edit made elsewhere in the meantime is never overwritten.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

use super::{
    DatHealthState, DatSourceKind, DatSourceRegistry, DatSourcesSaveError,
    load_dat_sources_config_with_revision, save_dat_sources_config_if_unchanged,
    validate_dat_source,
};
use crate::ArchiveFsError;
use crate::dat::limits::DatLimits;

/// What one automatic pass did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct AutoValidation {
    /// Catalogues that were checked and are now usable.
    pub now_ready: usize,
    /// Catalogues that were checked and failed: `(display name, reason)`.
    /// They stay on their row for a person to look at.
    pub failed: Vec<(String, String)>,
    /// The list was changed elsewhere while checking; nothing was saved and
    /// the next pass starts again.
    pub not_saved: bool,
}

impl AutoValidation {
    pub fn checked_any(&self) -> bool {
        self.now_ready > 0 || !self.failed.is_empty()
    }
}

fn needs_check(entry: &super::DatSourceEntry) -> bool {
    entry.enabled
        && entry.kind == DatSourceKind::File
        && entry.path.exists()
        && (entry.health.current_header().is_none()
            || entry.health.is_stale_for(&entry.path, entry.kind))
        || claims_valid_but_is_missing(entry)
}

/// A catalogue whose file or folder is gone but whose saved verdict still says
/// it is valid. That verdict can no longer be true, so it is checked again
/// (whether or not the source is switched on) and recorded as unreadable with
/// the reason, instead of staying "valid" until someone presses Validate all.
fn claims_valid_but_is_missing(entry: &super::DatSourceEntry) -> bool {
    matches!(
        entry.health.state(),
        DatHealthState::Valid | DatHealthState::ValidWithWarnings
    ) && std::fs::symlink_metadata(&entry.path)
        .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
}

/// As [`check_catalogues`], told only by name which one is being read.
pub fn validate_unchecked_catalogues(
    config_path: &Path,
    limits: DatLimits,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&str),
) -> Result<AutoValidation, ArchiveFsError> {
    check_catalogues(config_path, limits, cancel, &mut |name, _, _| {
        progress(&format!("Checking {name}…"));
    })
}

/// Validates every enabled, present file catalogue in the list at
/// `config_path` that has no current verdict, then saves the verdicts.
/// `cancel` is checked between catalogues, and what was read until then is
/// saved; `progress` is told which one is being read, how many were read and
/// how many there are. A missing or empty list is a no-op.
pub fn check_catalogues(
    config_path: &Path,
    limits: DatLimits,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(&str, usize, usize),
) -> Result<AutoValidation, ArchiveFsError> {
    let mut outcome = AutoValidation::default();
    if !config_path.exists() {
        return Ok(outcome);
    }
    let (config, revision) = load_dat_sources_config_with_revision(config_path)?;
    let (mut registry, _problems) = DatSourceRegistry::from_config(&config);
    let todo: Vec<String> = registry
        .entries()
        .iter()
        .filter(|entry| needs_check(entry))
        .map(|entry| entry.id.clone())
        .collect();
    if todo.is_empty() {
        return Ok(outcome);
    }
    let total = todo.len();
    for (done, id) in todo.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            break;
        }
        let Some(entry) = registry.get(&id).cloned() else {
            continue;
        };
        progress(&entry.display_name, done, total);
        let (report, _expected) = validate_dat_source(&entry, limits);
        let health = report.to_health(&entry.path, entry.kind);
        match health.state() {
            DatHealthState::Valid | DatHealthState::ValidWithWarnings => outcome.now_ready += 1,
            _ => outcome
                .failed
                .push((entry.display_name.clone(), report.summary.clone())),
        }
        if let Some(target) = registry.get_mut(&id) {
            target.set_health(health);
        }
    }
    if !outcome.checked_any() {
        return Ok(outcome);
    }
    match save_dat_sources_config_if_unchanged(config_path, &revision, &registry.to_config()) {
        Ok(_) => {}
        Err(DatSourcesSaveError::ChangedElsewhere | DatSourcesSaveError::Busy) => {
            outcome.not_saved = true
        }
        Err(DatSourcesSaveError::Failed(error)) => return Err(error),
    }
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::sources::{DatSourceEntry, save_dat_sources_config_to, suggest_display_name};

    const GOOD: &str = r#"<?xml version="1.0"?>
<datafile><header><name>Fixture</name></header>
<game name="A"><rom name="a.bin" size="1" crc="00000001"/></game></datafile>"#;

    fn setup(files: &[(&str, &str)]) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let mut registry = DatSourceRegistry::new();
        for (name, body) in files {
            let path = dir.path().join(name);
            std::fs::write(&path, body).unwrap();
            let entry = DatSourceEntry::new(
                registry.suggest_id(&path),
                suggest_display_name(&path),
                path,
                DatSourceKind::File,
            );
            registry.add(entry).unwrap();
        }
        let config = dir.path().join("dat_sources.toml");
        save_dat_sources_config_to(&config, &registry.to_config()).unwrap();
        (dir, config)
    }

    fn reload(config: &Path) -> DatSourceRegistry {
        let (config, _) = load_dat_sources_config_with_revision(config).unwrap();
        DatSourceRegistry::from_config(&config).0
    }

    #[test]
    fn a_catalogue_whose_file_vanished_no_longer_claims_to_be_valid() {
        let (dir, config) = setup(&[("a.dat", GOOD)]);
        assert_eq!(run(&config).now_ready, 1);
        assert_eq!(
            reload(&config).entries()[0].health.state(),
            DatHealthState::Valid
        );
        std::fs::remove_file(dir.path().join("a.dat")).unwrap();
        let outcome = run(&config);
        assert_eq!(outcome.failed.len(), 1, "{outcome:?}");
        assert_ne!(
            reload(&config).entries()[0].health.state(),
            DatHealthState::Valid,
            "a missing file must not keep a stale valid verdict"
        );
        // Checked once: the next pass has nothing left to do.
        assert!(!run(&config).checked_any());
    }

    fn run(config: &Path) -> AutoValidation {
        validate_unchecked_catalogues(
            config,
            DatLimits::default(),
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap()
    }

    #[test]
    fn an_unchecked_catalogue_becomes_checked_and_stays_checked() {
        let (_dir, config) = setup(&[("good.dat", GOOD)]);
        assert!(
            reload(&config).entries()[0]
                .health
                .current_header()
                .is_none()
        );
        let first = run(&config);
        assert_eq!(first.now_ready, 1);
        assert!(first.failed.is_empty() && !first.not_saved);
        let entry = reload(&config).entries()[0].clone();
        assert!(entry.health.current_header().is_some());
        assert!(!entry.health.is_stale_for(&entry.path, entry.kind));
        // Nothing left to do the second time.
        assert!(!run(&config).checked_any());
    }

    #[test]
    fn a_catalogue_that_cannot_be_read_is_recorded_with_its_reason() {
        let (_dir, config) = setup(&[("good.dat", GOOD), ("bad.dat", "not a dat at all")]);
        let outcome = run(&config);
        assert_eq!(outcome.now_ready, 1);
        assert_eq!(outcome.failed.len(), 1);
        assert!(!outcome.failed[0].1.is_empty());
        let registry = reload(&config);
        let bad = registry
            .entries()
            .iter()
            .find(|entry| entry.display_name.contains("bad"))
            .unwrap();
        assert!(matches!(
            bad.health.state(),
            DatHealthState::Invalid | DatHealthState::Unreadable
        ));
    }

    #[test]
    fn a_changed_file_is_checked_again() {
        let (dir, config) = setup(&[("good.dat", GOOD)]);
        run(&config);
        std::fs::write(
            dir.path().join("good.dat"),
            GOOD.replace("Fixture", "Fixture Two Longer Name"),
        )
        .unwrap();
        assert_eq!(run(&config).now_ready, 1);
    }

    #[test]
    fn a_cancelled_pass_checks_nothing() {
        let (_dir, config) = setup(&[("good.dat", GOOD)]);
        let outcome = validate_unchecked_catalogues(
            &config,
            DatLimits::default(),
            &AtomicBool::new(true),
            &mut |_| {},
        )
        .unwrap();
        assert!(!outcome.checked_any());
    }
}
