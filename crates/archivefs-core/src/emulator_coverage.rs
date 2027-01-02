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
    // EmuWiz starts these four with their own emulator only.
    row("Commodore CDTV", &["Amiberry"], &[]),
    row("WiiU", &["Cemu"], &[]),
    row("Switch", &["Ryujinx"], &[]),
    row("PS4", &["shadPS4"], &[]),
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
    // openMSX and blueMSX know the turbo R, but only with that computer's own
    // system files; EmuWiz has no way to start it yet, and never offers the
    // MSX2 one for it.
    row("MSX turboR", &[], &[]),
    // Its games need a laserdisc emulator EmuWiz cannot start yet.
    row("Daphne", &[], &[]),
    row("NEC PC-8801", &[], &["quasi88"]),
    row("Sharp X68000", &[], &["px68k"]),
    row("ScummVM", &["ScummVM"], &["scummvm"]),
    row("Videopac", &[], &["o2em"]),
    row("Philips CD-i", &[], &["same_cdi", "cdi2015"]),
    // No emulator other than MAME plays these, and EmuWiz has no adapter.
    row("Acorn Archimedes", &["MAME"], &[]),
    row("Acorn Electron", &["MAME"], &[]),
    row("CasioLoopy", &["MAME"], &[]),
    row("Apple IIGS", &["MAME"], &[]),
    row("VC 4000", &["MAME"], &[]),
    row("Sega Beena", &["MAME"], &[]),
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
    /// EmuWiz fetched the emulator but it has never been opened, so it has
    /// not created the settings Play needs; until then Play cannot use it.
    NotStarted { emulator: String, program: String },
    /// EmuWiz fetched the emulator, but its settings folder is one EmuWiz
    /// refuses (a link, for example), so Play cannot use it.
    SettingsRefused { emulator: String },
    /// No emulator or core is known for this system at all.
    Unsupported,
    /// The system is known, but EmuWiz has no emulator it can start for it
    /// yet (nothing to install: EmuWiz needs the support added).
    NoLaunchSupport,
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
    /// EmuWiz-fetched emulators (lower-case names) whose own settings do not
    /// exist yet, with the program's path: installed, but Play cannot use them.
    pub unstarted: BTreeMap<String, String>,
    /// EmuWiz-fetched emulators (lower-case names) whose settings folder
    /// EmuWiz refuses: opening them would not help.
    pub settings_refused: BTreeSet<String>,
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

/// The emulators the one-click plan may fetch. Narrower than
/// [`is_automatic`] on purpose: EmuWiz's own managed copy is found, and
/// started by Play, only for these (read 2026-12-25):
/// * PCSX2, PPSSPP, RPCS3 and xemu: `launch::play_installation::managed_appimages`
///   feeds the managed AppImage into Play's discovery (`emulator_setup/play_copy.rs`),
///   and Play starts an AppImage of each.
/// * Flycast, RMG, mGBA and Amiberry have a download recipe, but no launch
///   code looks at the managed copy (their discovery reads PATH, the home
///   Applications folder and the program the person chose), so a one-click
///   download would sit unused. They are offered as "get it yourself" instead.
const BULK_FETCHABLE: &[&str] = &["pcsx2", "ppsspp", "rpcs3", "xemu"];

/// True when the one-click plan may fetch `emulator` (a preference-table
/// name such as "PCSX2"; case does not matter).
#[must_use]
pub fn is_bulk_fetchable(emulator: &str) -> bool {
    let id = emulator.to_ascii_lowercase();
    BULK_FETCHABLE.contains(&id.as_str()) && is_automatic(&id)
}

/// One copy EmuWiz fetched itself, as the managed-install scan found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchedCopy {
    /// The catalogue's display name, such as "PCSX2".
    pub emulator: String,
    /// The program's path, for the sentence that says where it is.
    pub program: String,
    /// Whether the emulator's own settings exist (it has been started once):
    /// the same test Play's finder applies, see [`first_start_settings_exist`].
    pub has_settings: bool,
    /// There is a settings folder Play's finder refuses (a link, for example):
    /// opening the emulator would not help, so that is not offered.
    pub settings_refused: bool,
}

/// Adds EmuWiz's own fetched copies to what counts as installed, for the
/// emulators the one-click plan may fetch. Only a copy whose settings exist
/// is playable (Play's finder needs them); one that was never opened is
/// listed as `unstarted` and is not counted, but is not offered again either.
#[must_use]
pub fn with_fetched_copies(mut installed: InstalledSet, fetched: &[FetchedCopy]) -> InstalledSet {
    for copy in fetched {
        if !is_bulk_fetchable(&copy.emulator) || installed.has_standalone(&copy.emulator) {
            continue;
        }
        if copy.has_settings {
            installed.standalone.insert(copy.emulator.clone());
        } else if copy.settings_refused {
            installed
                .settings_refused
                .insert(copy.emulator.to_ascii_lowercase());
        } else {
            installed
                .unstarted
                .insert(copy.emulator.to_ascii_lowercase(), copy.program.clone());
        }
    }
    installed
}

/// Whether the settings Play's finder requires for `emulator` exist, see
/// [`first_start_settings`](crate::managed_emulator_install::first_start::first_start_settings).
#[must_use]
pub fn first_start_settings_exist(emulator: &str) -> bool {
    use crate::managed_emulator_install::first_start::{FirstStartSettings, first_start_settings};
    first_start_settings(emulator) == FirstStartSettings::Exist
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
    if let Some((id, program)) = row.standalone.iter().find_map(|id| {
        installed
            .unstarted
            .get(&id.to_ascii_lowercase())
            .map(|p| (*id, p))
    }) {
        return CoverageState::NotStarted {
            emulator: id.to_string(),
            program: program.clone(),
        };
    }
    if let Some(id) = row.standalone.iter().find(|id| {
        installed
            .settings_refused
            .contains(&id.to_ascii_lowercase())
    }) {
        return CoverageState::SettingsRefused {
            emulator: id.to_string(),
        };
    }
    match first_standalone {
        Some(emulator) => CoverageState::Available {
            emulator: emulator.to_string(),
            automatic: is_bulk_fetchable(emulator),
        },
        None if row.cores.is_empty() => CoverageState::NoLaunchSupport,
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
            // The preference table spells names with capitals ("PCSX2"); the
            // catalogue ids are lower case.
            let plan = emulator_download_spec(&item.emulator.to_ascii_lowercase())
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

/// Appends one JSON line (fsynced). False when it could not be saved.
fn journal_line(journal: &std::path::Path, line: &serde_json::Value) -> bool {
    use std::io::Write;
    if let Some(parent) = journal.parent()
        && std::fs::create_dir_all(parent).is_err()
    {
        return false;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(journal)
        .and_then(|mut f| {
            writeln!(f, "{line}")?;
            f.sync_all()
        })
        .is_ok()
}

/// Emulators whose bulk install started but never recorded an end (a crash
/// or a closed window), with the file it was writing. The program file, if
/// it exists, is not trusted until the install is finished or cleared.
#[must_use]
pub fn bulk_unfinished(journal: &std::path::Path) -> Vec<(String, String)> {
    let mut last: BTreeMap<String, (String, String)> = BTreeMap::new();
    for line in std::fs::read_to_string(journal).unwrap_or_default().lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        let (Some(e), Some(step)) = (v["emulator"].as_str(), v["step"].as_str()) else {
            continue;
        };
        last.insert(
            e.to_string(),
            (
                step.to_string(),
                v["destination"].as_str().unwrap_or("").to_string(),
            ),
        );
    }
    last.into_iter()
        .filter(|(_, (step, _))| step == "start")
        .map(|(e, (_, d))| (e, d))
        .collect()
}

/// "Clear" for unfinished entries: the journal says they were looked at.
pub fn bulk_clear_unfinished(journal: &std::path::Path) -> bool {
    bulk_unfinished(journal).iter().all(|(e, _)| {
        journal_line(
            journal,
            &serde_json::json!({"emulator": e, "step": "cleared"}),
        )
    })
}

/// Installs each approved plan through the existing verified download path.
/// Only downloads with a published SHA-256 are installed here. A plan that
/// would replace an existing managed install is skipped, never replaced
/// (except the half-written file of an unfinished earlier bulk install).
/// Every step is appended to `journal`; if the start line cannot be saved,
/// that emulator is not touched.
pub fn bulk_install(
    root: &std::path::Path,
    plans: &[crate::emulator_download::EmulatorDownloadPlan],
    transport: &dyn crate::emulator_download::EmulatorDownloadTransport,
    journal: &std::path::Path,
) -> Vec<BulkOutcome> {
    let unfinished: BTreeSet<String> = bulk_unfinished(journal)
        .into_iter()
        .map(|(e, _)| e)
        .collect();
    plans
        .iter()
        .map(|plan| {
            let emulator = plan.emulator_id.clone();
            let fail = |why: &str| BulkOutcome {
                emulator: emulator.clone(),
                result: Err(why.to_string()),
            };
            if crate::emulator_download::is_link_only(&plan.emulator_id) {
                journal_line(journal, &serde_json::json!({"emulator": emulator, "step": "skipped", "why": "offered from its official page only"}));
                return fail("offered from its official page only; EmuWiz does not download it");
            }
            if plan.expected_sha256.is_none() {
                journal_line(journal, &serde_json::json!({"emulator": emulator, "step": "skipped", "why": "no published checksum"}));
                return fail("no published checksum, so it is not installed by one click");
            }
            if plan.replaces_existing_managed && !unfinished.contains(&emulator) {
                journal_line(journal, &serde_json::json!({"emulator": emulator, "step": "skipped", "why": "would replace an existing install"}));
                return fail("already installed by EmuWiz; not replaced");
            }
            let started = journal_line(
                journal,
                &serde_json::json!({"emulator": emulator, "step": "start", "release": plan.release_tag, "asset": plan.asset_name, "destination": plan.destination_path}),
            );
            if !started {
                return fail("the setup journal cannot be written, so nothing was installed");
            }
            let outcome = crate::emulator_download::download_and_install_resolved(
                root,
                plan,
                transport,
                &crate::emulator_download::EmulatorDownloadOptions::default(),
            );
            match outcome {
                Ok(receipt) => {
                    journal_line(journal, &serde_json::json!({"emulator": emulator, "step": "installed", "path": receipt.installed_path, "sha256": receipt.sha256, "digest_verified": receipt.digest_verified}));
                    let name = emulator_download_spec(&emulator)
                        .map_or(emulator.as_str(), |spec| spec.display_name);
                    let settings =
                        crate::managed_emulator_install::first_start::first_start_settings(
                            &emulator,
                        );
                    let line = installed_line(name, &receipt.release_tag, settings);
                    BulkOutcome {
                        emulator,
                        result: Ok(line),
                    }
                }
                Err(e) => {
                    journal_line(journal, &serde_json::json!({"emulator": emulator, "step": "failed", "error": e.to_string()}));
                    fail(&e.to_string())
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
            CoverageState::Working { .. }
                | CoverageState::Unsupported
                | CoverageState::NoLaunchSupport
                | CoverageState::NotStarted { .. }
                | CoverageState::SettingsRefused { .. }
        ) {
            continue;
        }
        let Some(wanted) = row
            .standalone
            .iter()
            .find(|id| is_bulk_fetchable(id) && !installed.has_standalone(id))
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
            && !is_bulk_fetchable(emulator)
            && !installed.has_standalone(emulator)
        {
            *out.entry(emulator.clone()).or_default() += entry.items;
        }
    }
    let mut v: Vec<_> = out.into_iter().collect();
    v.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    v
}

/// One entry of the "download these yourself" list. A link-only emulator
/// (DuckStation) names its official page; "Set up everything" never claims it.
#[must_use]
pub fn manual_line(name: &str, games: usize) -> String {
    match crate::emulator_download::official_page(name) {
        Some(url) => format!("{name}: get it from its official page, {url} ({games} games)"),
        None => format!("{name} ({games} games)"),
    }
}

/// Plain-English line for one system.
#[must_use]
pub fn describe(state: &CoverageState) -> String {
    match state {
        CoverageState::Working { via } => format!("{via} is installed for it"),
        CoverageState::NeedsBios { via, file } => {
            format!(
                "Needs BIOS: {file} ({via} is installed but cannot start this system without it)"
            )
        }
        CoverageState::Alternative { via, preferred } => {
            format!("{via} is installed for it; {preferred} would be the recommended emulator")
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
            if crate::emulator_download::is_link_only(emulator) {
                format!("No emulator yet; {emulator}: get it from its official page")
            } else {
                format!("No emulator yet; {emulator} is a manual download")
            }
        }
        CoverageState::NotStarted { emulator, program } => not_started_line(emulator, program),
        CoverageState::SettingsRefused { emulator } => settings_refused_line(emulator),
        CoverageState::Unsupported => UNSUPPORTED_LINE.into(),
        CoverageState::NoLaunchSupport => NO_LAUNCH_SUPPORT_LINE.into(),
    }
}

/// No emulator is known for the system. What to do: add one of your own.
pub const UNSUPPORTED_LINE: &str = "No emulator is known for this system. If you have one, add it yourself on the Emulators page (Add your own emulator).";

/// The system is known, but EmuWiz cannot start an emulator for it yet.
pub const NO_LAUNCH_SUPPORT_LINE: &str = "EmuWiz has no way to start this system yet, so there is nothing to install. You can add an emulator of your own on the Emulators page.";

/// The one sentence for a fetched emulator that has never been opened.
#[must_use]
pub fn not_started_line(emulator: &str, program: &str) -> String {
    let mut line = format!(
        "{emulator} was fetched but has never been opened. Its program is at {program}. Open it once and close it so it can create its settings; after that Play can use it."
    );
    if let Some(note) = startup_software_note(emulator) {
        line.push(' ');
        line.push_str(&note);
    }
    line
}

/// The sentence for a fetched emulator whose settings folder EmuWiz refuses.
/// Neither opening the emulator nor choosing its program changes that folder,
/// so it promises neither.
#[must_use]
pub fn settings_refused_line(emulator: &str) -> String {
    format!(
        "{emulator} was fetched, but EmuWiz cannot use the settings folder that is already there (it may be a link to another folder, or not readable), so Play cannot start it yet. Nothing in that folder was changed."
    )
}

/// What a one-click install says when it is done, by what the emulator's
/// ordinary settings are at that moment.
fn installed_line(
    emulator: &str,
    release: &str,
    settings: crate::managed_emulator_install::first_start::FirstStartSettings,
) -> String {
    use crate::managed_emulator_install::first_start::FirstStartSettings;
    match settings {
        FirstStartSettings::Exist => {
            format!("{release} installed. It uses the {emulator} settings you already have.")
        }
        FirstStartSettings::Missing => format!(
            "{release} installed. One step is left: press \"Open {emulator} once to set it up\" at the top of the Emulators page."
        ),
        FirstStartSettings::CannotTell => {
            format!("{release} installed. {}", settings_refused_line(emulator))
        }
    }
}

/// What an emulator needs besides its settings: the console's own startup
/// software. `None` for PPSSPP, which needs none.
#[must_use]
pub fn startup_software_note(emulator: &str) -> Option<String> {
    ["pcsx2", "rpcs3", "xemu"]
        .contains(&emulator.to_ascii_lowercase().as_str())
        .then(|| format!(
            "{emulator} also needs the console's own startup software (BIOS / firmware): add your own legally obtained files in BIOS Setup."
        ))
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
    fn a_known_system_with_no_startable_emulator_is_not_called_unknown() {
        let c = coverage(
            &library(&[("Daphne", 2), ("Totally New System", 1)]),
            &installed(&[], true, &[]),
        );
        let state_of = |name: &str| c.iter().find(|s| s.system == name).unwrap().state.clone();
        assert_eq!(state_of("Daphne"), CoverageState::NoLaunchSupport);
        assert_eq!(state_of("Totally New System"), CoverageState::Unsupported);
        assert_ne!(UNSUPPORTED_LINE, NO_LAUNCH_SUPPORT_LINE);
        assert!(UNSUPPORTED_LINE.contains("add it yourself"));
        assert!(NO_LAUNCH_SUPPORT_LINE.contains("nothing to install"));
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
        // Amiberry has a recipe but nothing starts EmuWiz's own copy, so the
        // one-click plan leaves it out and the page lists it as "get it yourself".
        assert!(!names.contains(&"Amiberry"));
        let manual = manual_suggestions(&c, &have);
        assert!(manual.iter().any(|(e, _)| e == "Amiberry"));
    }

    #[test]
    fn duckstation_is_never_in_the_bulk_plan_and_the_wording_points_to_its_page() {
        let lib = library(&[("PSX", 1200)]);
        let have = installed(&[], false, &[]);
        let c = coverage(&lib, &have);
        assert!(!is_automatic("DuckStation"));
        let plan = bulk_setup_plan(&c, &have);
        assert!(plan.iter().all(|p| p.emulator != "DuckStation"));
        let manual = manual_suggestions(&c, &have);
        let (name, games) = manual
            .iter()
            .find(|(e, _)| e == "DuckStation")
            .expect("PS1 lists DuckStation as an official-page download");
        let line = manual_line(name, *games);
        assert!(line.contains("get it from its official page"), "{line}");
        assert!(line.contains("https://"), "{line}");
        assert!(describe(&c[0].state).contains("official page"));
        // And the bulk installer itself refuses it, whatever it is handed.
        let dir = tempfile::tempdir().unwrap();
        let mut duck = plan_for_test(Some(&"a".repeat(64)), false);
        duck.emulator_id = "duckstation".into();
        let out = bulk_install(dir.path(), &[duck], &NoNetwork, &dir.path().join("j.jsonl"));
        assert!(out[0].result.clone().unwrap_err().contains("official page"));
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

    /// Systems EmuWiz has a launcher for were "no emulator known" although
    /// their emulator was installed.
    #[test]
    fn systems_with_their_own_launcher_are_ready_once_that_emulator_is_there() {
        for (system, emulator) in [
            ("Commodore CDTV", "Amiberry"),
            ("WiiU", "Cemu"),
            ("Switch", "Ryujinx"),
            ("PS4", "shadPS4"),
        ] {
            let lib = library(&[(system, 3)]);
            let ready = coverage(&lib, &installed(&[emulator], false, &[]));
            assert_eq!(
                ready[0].state,
                CoverageState::Working {
                    via: emulator.into()
                },
                "{system}"
            );
            let missing = coverage(&lib, &installed(&[], true, &[]));
            assert!(
                matches!(&missing[0].state, CoverageState::Available { emulator: e, .. } if e == emulator),
                "{system}"
            );
            assert!(
                crate::launch::launch_compatibility_for_platform(system)
                    .unwrap()
                    .standalone_adapters
                    .contains(&emulator.to_ascii_lowercase().as_str()),
                "{system}"
            );
        }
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

    #[test]
    fn a_fetched_copy_counts_as_installed_so_it_is_not_offered_again() {
        let lib = library(&[("Xbox", 1), ("PS2", 1)]);
        let none = installed(&[], false, &[]);
        let before = bulk_setup_plan(&coverage(&lib, &none), &none);
        assert!(before.iter().any(|p| p.emulator == "xemu"));
        let copy = |name: &str, has_settings: bool| FetchedCopy {
            emulator: name.to_string(),
            program: "/data/emulators/x/x.AppImage".to_string(),
            has_settings,
            settings_refused: false,
        };
        let have = with_fetched_copies(none, &[copy("xemu", true), copy("Flycast", true)]);
        let c = coverage(&lib, &have);
        let plan = bulk_setup_plan(&c, &have);
        assert!(plan.iter().all(|p| p.emulator != "xemu"));
        assert!(plan.iter().any(|p| p.emulator == "PCSX2"));
        let xbox = c.iter().find(|r| r.system == "Xbox").unwrap();
        assert!(matches!(&xbox.state, CoverageState::Working { via } if via == "xemu"));
        // A fetched copy of an emulator the plan may not fetch is not counted.
        assert!(!have.standalone.contains("Flycast"));
    }

    #[test]
    fn a_fetched_copy_that_was_never_opened_is_not_counted_as_playable() {
        let lib = library(&[("Xbox", 1), ("PSP", 1)]);
        let copy = |name: &str, has_settings: bool| FetchedCopy {
            emulator: name.to_string(),
            program: "/data/emulators/x/x.AppImage".to_string(),
            has_settings,
            settings_refused: false,
        };
        let start = installed(&[], false, &[]);
        let have = with_fetched_copies(start, &[copy("xemu", false), copy("PPSSPP", true)]);
        let c = coverage(&lib, &have);
        let xbox = c.iter().find(|r| r.system == "Xbox").unwrap();
        assert!(
            matches!(&xbox.state, CoverageState::NotStarted { emulator, .. } if emulator == "xemu"),
            "{:?}",
            xbox.state
        );
        let psp = c.iter().find(|r| r.system == "PSP").unwrap();
        assert!(matches!(&psp.state, CoverageState::Working { via } if via == "PPSSPP"));
        // Not playable, and not offered again.
        let plan = bulk_setup_plan(&c, &have);
        assert!(plan.iter().all(|p| p.emulator != "xemu"));
        let words = describe(&xbox.state);
        assert!(
            words.starts_with("xemu was fetched but has never been opened."),
            "{words}"
        );
        assert!(words.contains("/data/emulators/x/x.AppImage"), "{words}");
        assert!(words.contains("Open it once and close it"), "{words}");
        assert!(words.contains("BIOS / firmware"), "{words}");
        assert!(!not_started_line("PPSSPP", "p").contains("BIOS"));
    }

    #[test]
    fn a_refused_settings_folder_is_never_called_not_opened_yet() {
        let mut copy = FetchedCopy {
            emulator: "PPSSPP".into(),
            program: "/data/emulators/x/x.AppImage".into(),
            has_settings: false,
            settings_refused: true,
        };
        let have = with_fetched_copies(installed(&[], false, &[]), &[copy.clone()]);
        let c = coverage(&library(&[("PSP", 1)]), &have);
        let words = describe(&c[0].state);
        assert!(words.contains("cannot use the settings folder"), "{words}");
        assert!(!words.to_lowercase().contains("opened"), "{words}");
        assert!(!words.contains("Open it once"), "{words}");
        assert!(bulk_setup_plan(&c, &have).is_empty(), "not offered again");
        copy.settings_refused = false;
        let have = with_fetched_copies(installed(&[], false, &[]), &[copy]);
        let c = coverage(&library(&[("PSP", 1)]), &have);
        assert!(matches!(c[0].state, CoverageState::NotStarted { .. }));
    }

    #[test]
    fn the_install_result_names_the_step_only_when_it_is_needed() {
        use crate::managed_emulator_install::first_start::FirstStartSettings as S;
        let line = |settings| installed_line("PPSSPP", "v1.20", settings);
        assert!(line(S::Missing).contains("Open PPSSPP once to set it up"));
        assert!(line(S::Exist).contains("settings you already have"));
        assert!(!line(S::Exist).contains("once"));
        assert!(!line(S::CannotTell).contains("once"));
    }

    struct Offline;
    impl crate::emulator_download::EmulatorDownloadTransport for Offline {
        fn get(
            &self,
            _url: &str,
            _maximum_bytes: u64,
            _destination: &mut dyn std::io::Write,
            _context: crate::emulator_download::EmulatorTransferContext<'_>,
        ) -> Result<
            crate::emulator_download::EmulatorHttpResponse,
            crate::emulator_download::DownloadError,
        > {
            Err(crate::emulator_download::DownloadError::Io(
                "offline".into(),
            ))
        }
    }

    #[test]
    fn a_name_spelled_as_the_table_spells_it_is_looked_up_in_the_catalogue() {
        // Regression: the lookup used the table's capitals and answered
        // "no verified download recipe" for every emulator but one.
        let dir = tempfile::tempdir().unwrap();
        for name in ["PCSX2", "PPSSPP", "RPCS3", "xemu"] {
            let item = BulkSetupItem {
                emulator: name.to_string(),
                systems: Vec::new(),
                fills_a_gap: true,
            };
            let answer = bulk_resolve(dir.path(), &[item], &Offline);
            let error = answer[0].1.clone().unwrap_err();
            assert!(
                !error.contains("no verified download recipe"),
                "{name}: {error}"
            );
        }
    }

    #[test]
    fn the_plan_offers_only_emulators_whose_own_copy_play_starts() {
        let lib = library(&[
            ("PS2", 10),
            ("PSP", 10),
            ("PS3", 10),
            ("N64", 10),
            ("Game Boy", 10),
            ("Dreamcast", 10),
            ("Amiga", 10),
            ("Xbox", 10),
        ]);
        let have = installed(&[], false, &[]);
        let c = coverage(&lib, &have);
        let plan = bulk_setup_plan(&c, &have);
        let mut names: Vec<_> = plan.iter().map(|p| p.emulator.as_str()).collect();
        names.sort_unstable();
        assert_eq!(names, ["PCSX2", "PPSSPP", "RPCS3", "xemu"]);
        // The four left out are named for the person to get themselves.
        let manual = manual_suggestions(&c, &have);
        for name in ["RMG", "mGBA", "Flycast", "Amiberry"] {
            assert!(manual.iter().any(|(e, _)| e == name), "{name}");
        }
    }

    struct NoNetwork;
    impl crate::emulator_download::EmulatorDownloadTransport for NoNetwork {
        fn get(
            &self,
            _url: &str,
            _maximum_bytes: u64,
            _destination: &mut dyn std::io::Write,
            _context: crate::emulator_download::EmulatorTransferContext<'_>,
        ) -> Result<
            crate::emulator_download::EmulatorHttpResponse,
            crate::emulator_download::DownloadError,
        > {
            panic!("the network must not be touched")
        }
    }

    fn plan_for_test(
        sha: Option<&str>,
        replaces: bool,
    ) -> crate::emulator_download::EmulatorDownloadPlan {
        crate::emulator_download::EmulatorDownloadPlan {
            asset_size: None,
            emulator_id: "Demo".into(),
            display_name: "Demo".into(),
            distribution: EmulatorDistribution::GithubAppImage,
            official_project: "p".into(),
            project_url: "https://example.invalid".into(),
            release_tag: "v1".into(),
            release_name: None,
            asset_name: "a.AppImage".into(),
            asset_url: "https://example.invalid/a".into(),
            expected_sha256: sha.map(String::from),
            upstream_digest: None,
            destination_path: "/nonexistent/x".into(),
            selection_policy: Default::default(),
            replaces_existing_managed: replaces,
        }
    }

    #[test]
    fn bulk_install_skips_unchecked_and_replacing_plans_and_journals_it() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("j.jsonl");
        let out = bulk_install(
            dir.path(),
            &[
                plan_for_test(None, false),
                plan_for_test(Some(&"a".repeat(64)), true),
            ],
            &NoNetwork,
            &journal,
        );
        assert!(out.iter().all(|o| o.result.is_err()));
        assert!(out[0].result.clone().unwrap_err().contains("checksum"));
        assert!(out[1].result.clone().unwrap_err().contains("not replaced"));
        assert!(bulk_unfinished(&journal).is_empty());
    }

    #[test]
    fn an_unwritable_journal_stops_the_install_before_it_starts() {
        let dir = tempfile::tempdir().unwrap();
        let blocker = dir.path().join("file");
        std::fs::write(&blocker, b"x").unwrap();
        let out = bulk_install(
            dir.path(),
            &[plan_for_test(Some(&"a".repeat(64)), false)],
            &NoNetwork,
            &blocker.join("j.jsonl"),
        );
        assert!(out[0].result.clone().unwrap_err().contains("journal"));
    }

    #[test]
    fn a_start_without_an_end_is_unfinished_until_cleared() {
        let dir = tempfile::tempdir().unwrap();
        let journal = dir.path().join("j.jsonl");
        journal_line(
            &journal,
            &serde_json::json!({"emulator":"A","step":"start","destination":"/x/A"}),
        );
        journal_line(
            &journal,
            &serde_json::json!({"emulator":"B","step":"start","destination":"/x/B"}),
        );
        journal_line(
            &journal,
            &serde_json::json!({"emulator":"B","step":"installed"}),
        );
        assert_eq!(
            bulk_unfinished(&journal),
            vec![("A".to_string(), "/x/A".to_string())]
        );
        assert!(bulk_clear_unfinished(&journal));
        assert!(bulk_unfinished(&journal).is_empty());
    }
}
