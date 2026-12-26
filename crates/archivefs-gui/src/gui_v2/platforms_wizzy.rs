//! Mr Wizzy on the Platforms page: which of your systems have games but cannot
//! be played yet, and why. Reuses the emulator coverage engine and the
//! installed-emulator and installed-core lists the Emulators page reads; it
//! never treats "RetroArch is installed" as "the core is installed".
use super::App;
use super::emulator_coverage_panel::{installed_set, library_counts};
use super::routes::{Route, Section};
use crate::ui::platform_artwork::canonical_platform_for_artwork;
use archivefs_core::emulator_coverage::{CoverageState, InstalledSet, SystemCoverage, coverage};
use archivefs_core::launch::launch_compatibility_for_platform;

/// Why a system with games cannot be played yet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Gap {
    /// No emulator for this system is installed.
    NoEmulator { system: String },
    /// RetroArch is installed, but the core this system needs is not.
    CoreMissing { system: String, core: String },
}

/// The gaps among the systems the library holds. A system EmuWiz has no
/// emulator row for is never listed (no guess); a system already playable,
/// even through a lesser option, is not a gap.
pub(super) fn gaps(rows: &[SystemCoverage], installed: &InstalledSet) -> Vec<Gap> {
    let mut found = Vec::new();
    for row in rows {
        let CoverageState::Available { .. } = row.state else {
            continue;
        };
        let core = installed
            .retroarch
            .then(|| first_core_hint(&row.system))
            .flatten();
        found.push(match core {
            Some(core) => Gap::CoreMissing {
                system: row.system.clone(),
                core,
            },
            None => Gap::NoEmulator {
                system: row.system.clone(),
            },
        });
    }
    found
}

fn first_core_hint(system: &str) -> Option<String> {
    let platform = canonical_platform_for_artwork(system)?;
    launch_compatibility_for_platform(platform.id)?
        .retroarch_core_hints
        .first()
        .map(|core| (*core).to_owned())
}

/// The sentence Mr Wizzy says, or `None` when nothing is missing.
pub(super) fn advice(gaps: &[Gap]) -> Option<String> {
    let names = |wanted: fn(&Gap) -> Option<&str>| -> Vec<&str> {
        gaps.iter().filter_map(wanted).collect()
    };
    let none = names(|gap| match gap {
        Gap::NoEmulator { system } => Some(system.as_str()),
        Gap::CoreMissing { .. } => None,
    });
    let cores: Vec<(&str, &str)> = gaps
        .iter()
        .filter_map(|gap| match gap {
            Gap::CoreMissing { system, core } => Some((system.as_str(), core.as_str())),
            Gap::NoEmulator { .. } => None,
        })
        .collect();
    let mut parts = Vec::new();
    if let Some((system, core)) = cores.first() {
        parts.push(if cores.len() == 1 {
            format!("RetroArch is installed, but it is missing the {core} core that {system} needs.")
        } else {
            format!(
                "RetroArch is installed, but {} systems need cores it does not have yet, such as {core} for {system}.",
                cores.len()
            )
        });
    }
    if !none.is_empty() {
        let shown: Vec<&str> = none.iter().take(3).copied().collect();
        let more = none.len().saturating_sub(3);
        let tail = if more > 0 {
            format!(" and {more} more")
        } else {
            String::new()
        };
        parts.push(if none.len() == 1 {
            format!(
                "You have games for {} but no emulator for it yet.",
                shown[0]
            )
        } else {
            format!(
                "You have games for {} systems with no emulator yet: {}{tail}.",
                none.len(),
                shown.join(", ")
            )
        });
    }
    (!parts.is_empty()).then(|| parts.join(" "))
}

impl App {
    pub(super) fn platforms_wizzy(&mut self, ui: &mut eframe::egui::Ui) {
        let Some(environment) = &self.environment else {
            return;
        };
        super::emulator_coverage_panel::look_at_fetched_copies(ui.ctx());
        if super::emulator_coverage_panel::fetched_copies().is_none() {
            return;
        }
        let installed = installed_set(environment);
        let counts = library_counts(self.library.games.iter().map(|g| g.platform.as_str()));
        let rows = coverage(&counts, &installed);
        let Some(words) = advice(&gaps(&rows, &installed)) else {
            return;
        };
        if super::wizzy_line::wizzy_line(ui, &words, Some("Open Emulator Setup")) {
            self.go(Route::Section(Section::Emulators));
        }
        ui.add_space(6.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(system: &str) -> SystemCoverage {
        SystemCoverage {
            system: system.into(),
            items: 5,
            state: CoverageState::Available {
                emulator: "X".into(),
                automatic: false,
            },
        }
    }

    #[test]
    fn no_emulator_at_all_is_said_plainly() {
        let installed = InstalledSet::default();
        let found = gaps(&[row("Dreamcast")], &installed);
        assert_eq!(
            found,
            vec![Gap::NoEmulator {
                system: "Dreamcast".into()
            }]
        );
        let words = advice(&found).unwrap();
        assert!(words.contains("no emulator for it yet"), "{words}");
    }

    #[test]
    fn retroarch_installed_without_its_core_names_the_core() {
        let installed = InstalledSet {
            retroarch: true,
            ..Default::default()
        };
        let found = gaps(&[row("PlayStation")], &installed);
        let Gap::CoreMissing { core, .. } = &found[0] else {
            panic!("expected a missing core, got {found:?}");
        };
        let words = advice(&found).unwrap();
        assert!(words.starts_with("RetroArch is installed, but it is missing the"));
        assert!(words.contains(core.as_str()), "{words}");
    }

    #[test]
    fn a_playable_system_and_an_unknown_one_are_never_gaps() {
        let working = SystemCoverage {
            system: "SNES".into(),
            items: 3,
            state: CoverageState::Working {
                via: "bsnes".into(),
            },
        };
        let unknown = SystemCoverage {
            system: "Mystery".into(),
            items: 1,
            state: CoverageState::Unsupported,
        };
        let found = gaps(&[working, unknown], &InstalledSet::default());
        assert!(found.is_empty());
        assert!(advice(&found).is_none());
    }
}
