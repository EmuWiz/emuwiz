//! Which of the player's game systems have a working emulator, and which
//! emulators are genuinely missing.
//!
//! Coverage and planning are pure and read-only (only `bulk_resolve`/`bulk_install` reach the network or disk): callers pass what is installed and what the library
//! holds; nothing here touches disk, a network or an emulator. The preference
//! table is data (one row per system, best first) so it can grow without new
//! logic. It never changes a launch choice: it only describes coverage and
//! proposes which missing emulators a one-click setup could add.

use std::collections::{BTreeMap, BTreeSet};

use crate::emulator_download::{EmulatorDistribution, emulator_download_spec};

/// One system's emulator preferences. `standalone` ids are the lifecycle ids
/// used by the Emulators page (compared case-insensitively), best first.
/// `cores` are libretro core names (without `_libretro.so`) played through
/// RetroArch, best first.
#[derive(Clone, Copy, Debug)]
pub struct SystemPreference {
    pub system: &'static str,
    pub standalone: &'static [&'static str],
    pub cores: &'static [&'static str],
}

const fn row(
    system: &'static str,
    standalone: &'static [&'static str],
    cores: &'static [&'static str],
) -> SystemPreference {
    SystemPreference {
        system,
        standalone,
        cores,
    }
}

/// Reviewed preferences, using the platform names the library stores.
pub const SYSTEM_PREFERENCES: &[SystemPreference] = &[
    row("Arcade", &["MAME", "FBNeo"], &["mame", "fbneo"]),
    row("NES", &["Mesen"], &["mesen", "nestopia", "fceumm"]),
    row("SNES", &["Mesen"], &["mesen-s", "snes9x", "bsnes"]),
    row("Game Boy", &["mGBA"], &["mgba", "gambatte"]),
    row("Game Boy Color", &["mGBA"], &["mgba", "gambatte"]),
    row("Game Boy Advance", &["mGBA"], &["mgba"]),
    row("Nintendo DS", &["melonDS"], &["melonds", "desmume"]),
    row("Nintendo 3DS", &["Azahar"], &["azahar", "citra"]),
    row("N64", &["RMG"], &["mupen64plus_next", "parallel_n64"]),
    row("GameCube", &["Dolphin"], &["dolphin"]),
    row("Wii", &["Dolphin"], &["dolphin"]),
    row("PSX", &["DuckStation"], &["swanstation", "mednafen_psx"]),
    row("PS2", &["PCSX2"], &["pcsx2", "play"]),
    row("PS3", &["RPCS3"], &[]),
    row("PSP", &["PPSSPP"], &["ppsspp"]),
    row("PlayStation Vita", &["Vita3K"], &[]),
    row("Xbox", &["xemu"], &[]),
    row("Xbox360", &["Xenia"], &[]),
    row("Dreamcast", &["Flycast"], &["flycast"]),
    row(
        "Saturn",
        &[],
        &["mednafen_saturn", "kronos", "yabasanshiro"],
    ),
    row("MegaDrive", &[], &["genesis_plus_gx", "picodrive"]),
    row("MasterSystem", &[], &["genesis_plus_gx", "smsplus"]),
    row("GameGear", &[], &["genesis_plus_gx", "smsplus"]),
    row("Sega 32X", &[], &["picodrive"]),
    row("Sega Pico", &[], &["picodrive"]),
    row(
        "PC Engine",
        &["Mesen"],
        &["mednafen_pce_fast", "mednafen_pce"],
    ),
    row("PC Engine CD", &[], &["mednafen_pce_fast", "mednafen_pce"]),
    row("TurboGrafx-16", &[], &["mednafen_pce_fast", "mednafen_pce"]),
    row("Neo Geo CD", &[], &["neocd"]),
    row("Neo Geo Pocket Color", &[], &["mednafen_ngp"]),
    row("Amiga", &["Amiberry", "FS-UAE"], &["puae", "puae2021"]),
    row("AmigaCD32", &["Amiberry", "FS-UAE"], &["puae", "puae2021"]),
    row("AtariST", &["Hatari"], &["hatari"]),
    row("Atari2600", &["Stella"], &["stella", "stella2014"]),
    row("Atari5200", &["Atari800"], &["a5200", "atari800"]),
    row("Atari7800", &[], &["prosystem"]),
    row("Atari 8-bit", &["Atari800"], &["atari800"]),
    row("Atari Lynx", &[], &["handy", "mednafen_lynx"]),
    row("Atari Jaguar", &[], &["virtualjaguar"]),
    row("Virtual Boy", &[], &["mednafen_vb"]),
    row("ColecoVision", &[], &["gearcoleco", "bluemsx"]),
    row("Commodore 64", &["VICE"], &["vice_x64sc", "vice_x64"]),
    row("Commodore 128", &["VICE"], &["vice_x128"]),
    row("VIC-20", &["VICE"], &["vice_xvic"]),
    row("Amstrad CPC", &["Caprice32"], &["cap32"]),
    row("AmstradGX4000", &["Caprice32"], &["cap32"]),
    row("BBC Micro", &["beebjit"], &["b2"]),
    row("MSX", &["openMSX"], &["bluemsx", "fmsx"]),
    row("MSX2", &["openMSX"], &["bluemsx", "fmsx"]),
    row("ZX Spectrum", &["Fuse"], &["fuse", "vaporspec"]),
    row("Apple II", &[], &["applewin"]),
    row("NEC PC-8801", &[], &["quasi88"]),
    row("Sharp X68000", &[], &["px68k"]),
    row("ScummVM", &["ScummVM"], &["scummvm"]),
    row("Videopac", &[], &["o2em"]),
    row("Philips CD-i", &[], &["same_cdi", "cdi2015"]),
    // No emulator other than MAME plays these, and EmuWiz has no adapter.
    row("Acorn Archimedes", &["MAME"], &[]),
    row("Acorn Electron", &["MAME"], &[]),
    row("CasioLoopy", &["MAME"], &[]),
];

/// How well one system is served right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CoverageState {
    /// The preferred option is installed.
    Working { via: String },
    /// Playable, but only through a lesser option; a preferred emulator exists.
    Alternative { via: String, preferred: String },
    /// Nothing installed. `emulator` can be fetched automatically when
    /// `automatic`, otherwise it is a manual download.
    Available { emulator: String, automatic: bool },
    /// The emulator is installed but the system's ROM zip is not in any of its
    /// ROM folders, so the system cannot start yet.
    NeedsBios { via: String, file: String },
    /// No emulator or core is known for this system.
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SystemCoverage {
    pub system: String,
    pub items: usize,
    pub state: CoverageState,
}

/// What is on the machine, as simple names. Standalone ids are compared
/// case-insensitively; `retroarch` says cores are actually runnable.
#[derive(Clone, Debug, Default)]
pub struct InstalledSet {
    pub standalone: BTreeSet<String>,
    pub retroarch: bool,
    pub cores: BTreeSet<String>,
    /// Systems (lower-case names) whose required ROM zip is missing, with the
    /// zip's file name, as found by the MAME setup check.
    pub missing_rom_zip: BTreeMap<String, String>,
}

impl InstalledSet {
    fn has_standalone(&self, id: &str) -> bool {
        self.standalone.iter().any(|s| s.eq_ignore_ascii_case(id))
    }

    fn first_core(&self, cores: &[&str]) -> Option<String> {
        if !self.retroarch {
            return None;
        }
        cores
            .iter()
            .find(|core| self.cores.contains(**core))
            .map(|core| format!("RetroArch ({core})"))
    }
}

/// Whether EmuWiz can fetch this emulator itself (an official AppImage with
/// a published checksum). Everything else is a manual download.
#[must_use]
pub fn is_automatic(emulator: &str) -> bool {
    emulator_download_spec(&emulator.to_ascii_lowercase())
        .is_some_and(|spec| spec.distribution == EmulatorDistribution::GithubAppImage)
}

/// Coverage for every library system, most games first. Systems with no
/// preference row are reported `Unsupported` rather than hidden.
#[must_use]
pub fn coverage(
    library: &BTreeMap<String, usize>,
    installed: &InstalledSet,
) -> Vec<SystemCoverage> {
    let mut out: Vec<SystemCoverage> = library
        .iter()
        .filter(|(_, items)| **items > 0)
        .map(|(system, items)| {
            let state = SYSTEM_PREFERENCES
                .iter()
                .find(|row| row.system.eq_ignore_ascii_case(system))
                .map_or(CoverageState::Unsupported, |row| state_for(row, installed));
            SystemCoverage {
                system: system.clone(),
                items: *items,
                state,
            }
        })
        .collect();
    out.sort_by(|a, b| b.items.cmp(&a.items).then_with(|| a.system.cmp(&b.system)));
    out
}

fn state_for(row: &SystemPreference, installed: &InstalledSet) -> CoverageState {
    let first_standalone = row.standalone.first().copied();
    if let Some(found) = row
        .standalone
        .iter()
        .find(|id| installed.has_standalone(id))
    {
        if let Some(file) = installed
            .missing_rom_zip
            .get(&row.system.to_ascii_lowercase())
        {
            return CoverageState::NeedsBios {
                via: (*found).to_string(),
                file: file.clone(),
            };
        }
        return if Some(*found) == first_standalone {
            CoverageState::Working {
                via: (*found).to_string(),
            }
        } else {
            CoverageState::Alternative {
                via: (*found).to_string(),
                preferred: first_standalone.unwrap_or_default().to_string(),
            }
        };
    }
    if let Some(via) = installed.first_core(row.cores) {
        return match first_standalone {
            Some(preferred) => CoverageState::Alternative {
                via,
                preferred: preferred.to_string(),
            },
            None => CoverageState::Working { via },
        };
    }
    match first_standalone {
        Some(emulator) => CoverageState::Available {
            emulator: emulator.to_string(),
            automatic: is_automatic(emulator),
        },
        None if row.cores.is_empty() => CoverageState::Unsupported,
        None => CoverageState::Available {
            emulator: "RetroArch".into(),
            automatic: false,
        },
    }
}

/// One emulator a one-click setup could add.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BulkSetupItem {
    pub emulator: String,
    /// Systems (and their game counts) that would be served by it.
    pub systems: Vec<(String, usize)>,
    /// True when the system has no working option at all today.
    pub fills_a_gap: bool,
}

/// One emulator's outcome in a bulk setup.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct BulkOutcome {
    pub emulator: String,
    /// `Ok` carries what was installed; `Err` says why nothing changed.
    pub result: Result<String, String>,
}

/// Read-only: the exact release for each planned emulator, so the player
/// sees the sources and versions before anything is downloaded.
pub fn bulk_resolve(
    root: &std::path::Path,
    items: &[BulkSetupItem],
    transport: &dyn crate::emulator_download::EmulatorDownloadTransport,
) -> Vec<(
    String,
    Result<crate::emulator_download::EmulatorDownloadPlan, String>,
)> {
    use crate::emulator_download::{
        EmulatorDownloadOptions, emulator_download_spec, resolve_download_plan,
    };
    items
        .iter()
        .map(|item| {
            let plan = emulator_download_spec(&item.emulator)
                .ok_or_else(|| "no verified download recipe".to_string())
                .and_then(|spec| {
                    resolve_download_plan(
                        root,
                        spec,
                        transport,
                        &EmulatorDownloadOptions::default(),
                    )
                    .map_err(|e| e.to_string())
                });
            (item.emulator.clone(), plan)
        })
        .collect()
}

/// Installs each approved plan through the existing verified download path.
/// A plan that would replace an existing managed install is skipped, never
/// replaced. Every step is appended to `journal` (one JSON line each).
pub fn bulk_install(
    root: &std::path::Path,
    plans: &[crate::emulator_download::EmulatorDownloadPlan],
    transport: &dyn crate::emulator_download::EmulatorDownloadTransport,
    journal: &std::path::Path,
) -> Vec<BulkOutcome> {
    use std::io::Write;
    let mut note = |line: serde_json::Value| {
        if let Some(parent) = journal.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut f) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(journal)
        {
            let _ = writeln!(f, "{line}");
            let _ = f.sync_all();
        }
    };
    plans
        .iter()
        .map(|plan| {
            let emulator = plan.emulator_id.clone();
            if plan.replaces_existing_managed {
                note(serde_json::json!({"emulator": emulator, "step": "skipped", "why": "would replace an existing install"}));
                return BulkOutcome {
                    emulator,
                    result: Err("already installed by EmuWiz; not replaced".into()),
                };
            }
            note(serde_json::json!({"emulator": emulator, "step": "start", "release": plan.release_tag, "asset": plan.asset_name}));
            let outcome = crate::emulator_download::download_and_install_resolved(
                root,
                plan,
                transport,
                &crate::emulator_download::EmulatorDownloadOptions::default(),
            );
            match outcome {
                Ok(receipt) => {
                    note(serde_json::json!({"emulator": emulator, "step": "installed", "path": receipt.installed_path, "sha256": receipt.sha256, "digest_verified": receipt.digest_verified}));
                    BulkOutcome {
                        emulator,
                        result: Ok(format!("{} installed", receipt.release_tag)),
                    }
                }
                Err(e) => {
                    note(serde_json::json!({"emulator": emulator, "step": "failed", "error": e.to_string()}));
                    BulkOutcome { emulator, result: Err(e.to_string()) }
                }
            }
        })
        .collect()
}

/// Emulators EmuWiz can fetch itself that are not installed and would serve
/// systems in the library. Only emulators absent from `installed` appear:
/// a working install is never in the plan, so it is never reinstalled.
/// Manual-download emulators are left out (see [`manual_suggestions`]).
#[must_use]
pub fn bulk_setup_plan(
    coverage: &[SystemCoverage],
    installed: &InstalledSet,
) -> Vec<BulkSetupItem> {
    let mut plan: BTreeMap<String, BulkSetupItem> = BTreeMap::new();
    for entry in coverage {
        let Some(row) = SYSTEM_PREFERENCES
            .iter()
            .find(|row| row.system.eq_ignore_ascii_case(&entry.system))
        else {
            continue;
        };
        let gap = matches!(entry.state, CoverageState::Available { .. });
        if matches!(
            entry.state,
            CoverageState::Working { .. } | CoverageState::Unsupported
        ) {
            continue;
        }
        let Some(wanted) = row
            .standalone
            .iter()
            .find(|id| is_automatic(id) && !installed.has_standalone(id))
        else {
            continue;
        };
        // An alternative is already installed ahead of it: no point adding
        // an emulator the player already has.
        if row.standalone.iter().any(|id| installed.has_standalone(id)) && !gap {
            // A lesser standalone is installed; leave it alone.
            continue;
        }
        let item = plan
            .entry((*wanted).to_string())
            .or_insert_with(|| BulkSetupItem {
                emulator: (*wanted).to_string(),
                systems: Vec::new(),
                fills_a_gap: false,
            });
        item.systems.push((entry.system.clone(), entry.items));
        item.fills_a_gap |= gap;
    }
    let mut items: Vec<BulkSetupItem> = plan.into_values().collect();
    items.sort_by(|a, b| {
        let weight = |i: &BulkSetupItem| i.systems.iter().map(|s| s.1).sum::<usize>();
        weight(b)
            .cmp(&weight(a))
            .then_with(|| a.emulator.cmp(&b.emulator))
    });
    items
}

/// Preferred emulators that need a manual download, with the systems they
/// would improve. Informational only; EmuWiz does not fetch them.
#[must_use]
pub fn manual_suggestions(
    coverage: &[SystemCoverage],
    installed: &InstalledSet,
) -> Vec<(String, usize)> {
    let mut out: BTreeMap<String, usize> = BTreeMap::new();
    for entry in coverage {
        if let CoverageState::Available {
            emulator,
            automatic: false,
        }
        | CoverageState::Alternative {
            preferred: emulator,
            ..
        } = &entry.state
            && !emulator.is_empty()
            && emulator != "RetroArch"
            && !is_automatic(emulator)
            && !installed.has_standalone(emulator)
        {
            *out.entry(emulator.clone()).or_default() += entry.items;
        }
    }
    let mut v: Vec<_> = out.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

/// Plain-English line for one system.
#[must_use]
pub fn describe(state: &CoverageState) -> String {
    match state {
        CoverageState::Working { via } => format!("Ready with {via}"),
        CoverageState::NeedsBios { via, file } => {
            format!(
                "Needs BIOS: {file} ({via} is installed but cannot start this system without it)"
            )
        }
        CoverageState::Alternative { via, preferred } => {
            format!("Plays with {via}; {preferred} would be the recommended emulator")
        }
        CoverageState::Available {
            emulator,
            automatic: true,
        } => {
            format!("No emulator yet; {emulator} can be set up for you")
        }
        CoverageState::Available {
            emulator,
            automatic: false,
        } => {
            format!("No emulator yet; {emulator} is a manual download")
        }
        CoverageState::Unsupported => "EmuWiz cannot play this system yet".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn installed(standalone: &[&str], retroarch: bool, cores: &[&str]) -> InstalledSet {
        InstalledSet {
            standalone: standalone.iter().map(|s| s.to_string()).collect(),
            retroarch,
            cores: cores.iter().map(|s| s.to_string()).collect(),
            ..InstalledSet::default()
        }
    }

    fn library(rows: &[(&str, usize)]) -> BTreeMap<String, usize> {
        rows.iter().map(|(s, n)| (s.to_string(), *n)).collect()
    }

    #[test]
    fn a_preferred_standalone_is_working() {
        let c = coverage(&library(&[("PS3", 83)]), &installed(&["rpcs3"], false, &[]));
        assert_eq!(
            c[0].state,
            CoverageState::Working {
                via: "RPCS3".into()
            }
        );
    }

    #[test]
    fn a_core_only_system_is_working_when_it_has_no_standalone_preference() {
        let c = coverage(
            &library(&[("NEC PC-8801", 15622)]),
            &installed(&[], true, &["quasi88"]),
        );
        assert!(matches!(c[0].state, CoverageState::Working { .. }));
    }

    #[test]
    fn a_core_without_the_preferred_standalone_is_an_alternative() {
        let c = coverage(
            &library(&[("Amiga", 3856)]),
            &installed(&[], true, &["puae"]),
        );
        assert_eq!(
            c[0].state,
            CoverageState::Alternative {
                via: "RetroArch (puae)".into(),
                preferred: "Amiberry".into()
            }
        );
    }

    #[test]
    fn cores_do_not_count_without_retroarch() {
        let c = coverage(
            &library(&[("NEC PC-8801", 5)]),
            &installed(&[], false, &["quasi88"]),
        );
        assert!(matches!(c[0].state, CoverageState::Available { .. }));
    }

    #[test]
    fn systems_nobody_plays_are_reported_not_hidden() {
        let c = coverage(
            &library(&[("Totally New System", 3), ("Another New System", 882)]),
            &installed(&[], true, &[]),
        );
        assert!(c.iter().all(|s| s.state == CoverageState::Unsupported));
        assert_eq!(c.len(), 2);
    }

    #[test]
    fn the_rom_zip_fact_comes_from_the_real_folder_check() {
        use crate::launch::mame_software::{machine_for_platform, missing_bios};
        let dir = tempfile::tempdir().unwrap();
        let folders = vec![dir.path().to_path_buf()];
        let machine = machine_for_platform("Acorn Electron").unwrap();
        let facts = |folders: &[std::path::PathBuf]| {
            let mut have = installed(&["MAME"], false, &[]);
            if let Some(zip) = missing_bios(machine, folders) {
                have.missing_rom_zip.insert("acorn electron".into(), zip);
            }
            coverage(&library(&[("Acorn Electron", 1)]), &have)[0]
                .state
                .clone()
        };
        assert!(matches!(facts(&folders), CoverageState::NeedsBios { .. }));
        std::fs::write(dir.path().join("electron.zip"), b"fixture").unwrap();
        assert!(matches!(facts(&folders), CoverageState::Working { .. }));
    }

    #[test]
    fn a_machine_system_is_working_only_when_its_rom_zip_exists() {
        let lib = library(&[("Acorn Electron", 40)]);
        let mut have = installed(&["MAME"], false, &[]);
        have.missing_rom_zip
            .insert("acorn electron".into(), "electron.zip".into());
        let c = coverage(&lib, &have);
        assert_eq!(
            c[0].state,
            CoverageState::NeedsBios {
                via: "MAME".into(),
                file: "electron.zip".into()
            }
        );
        assert!(describe(&c[0].state).starts_with("Needs BIOS: electron.zip"));
        have.missing_rom_zip.clear();
        let c = coverage(&lib, &have);
        assert!(matches!(c[0].state, CoverageState::Working { .. }));
        // Without MAME nothing changes: it is simply not set up.
        let c = coverage(&lib, &installed(&[], false, &[]));
        assert!(matches!(c[0].state, CoverageState::Available { .. }));
    }

    #[test]
    fn bulk_plan_offers_only_missing_emulators_never_a_working_one() {
        let lib = library(&[("Amiga", 3856), ("PS3", 83), ("Game Boy Advance", 7958)]);
        let have = installed(&["rpcs3", "mgba"], true, &["puae"]);
        let c = coverage(&lib, &have);
        let plan = bulk_setup_plan(&c, &have);
        let names: Vec<_> = plan.iter().map(|p| p.emulator.as_str()).collect();
        assert!(!names.contains(&"RPCS3"));
        assert!(!names.contains(&"mGBA"));
        // Amiberry is only in the plan once the download catalogue lists it.
        assert_eq!(names.contains(&"Amiberry"), is_automatic("Amiberry"));
    }

    #[test]
    fn an_installed_lesser_standalone_is_left_alone() {
        let lib = library(&[("Amiga", 10)]);
        let have = installed(&["fs-uae"], false, &[]);
        let c = coverage(&lib, &have);
        assert!(matches!(c[0].state, CoverageState::Alternative { .. }));
        assert!(bulk_setup_plan(&c, &have).is_empty());
    }

    #[test]
    fn manual_suggestions_exclude_installed_and_automatic_ones() {
        let lib = library(&[("Atari2600", 909), ("NES", 4386)]);
        let have = installed(&["stella"], true, &["nestopia"]);
        let c = coverage(&lib, &have);
        let manual = manual_suggestions(&c, &have);
        assert!(manual.iter().any(|(e, _)| e == "Mesen"));
        assert!(!manual.iter().any(|(e, _)| e == "Stella"));
    }

    #[test]
    fn every_row_names_a_system_once() {
        let mut seen = BTreeSet::new();
        for row in SYSTEM_PREFERENCES {
            assert!(seen.insert(row.system), "duplicate row {}", row.system);
        }
    }

    #[test]
    fn descriptions_are_plain_words() {
        let text = describe(&CoverageState::Available {
            emulator: "Amiberry".into(),
            automatic: true,
        });
        assert!(text.contains("can be set up for you"));
    }
}
