//! Plain-English information about disk and disc formats, in one place.
//!
//! The facts are a data file (`format_info.json`) so entries can be added
//! without code: what a format is, why it exists, what it keeps, whether it
//! plays directly, which emulators read it (each marked as tested here or from
//! documentation), the alternatives and the conversion routes. At run time
//! [`explain`] combines those static facts with what is actually INSTALLED
//! and which dependency is missing, so Game Details, emulator readiness,
//! Storage and Ask Mr Wizzy all say the same thing.
//!
//! Nothing here reads a game, converts anything or contacts a site.

use serde::Deserialize;

const DATA: &str = include_str!("format_info.json");

/// What a conversion keeps. Exactly one per route.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConversionKind {
    /// Nothing is lost and the original can be made again exactly.
    LosslessReversible,
    /// The game still plays but preservation information is lost.
    PlayableLosesPreservation,
    /// No supported route.
    Unsupported,
}

impl ConversionKind {
    pub fn plain(self) -> &'static str {
        match self {
            Self::LosslessReversible => "lossless and reversible",
            Self::PlayableLosesPreservation => {
                "keeps the playable game but loses preservation information"
            }
            Self::Unsupported => "not supported",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct EmulatorFact {
    pub emulator: String,
    /// "yes", "no" or "unknown".
    pub reads: String,
    /// The dependency it needs ("capsimg"), empty when none.
    pub needs: String,
    /// Where that dependency goes.
    pub r#where: String,
    pub evidence: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Conversion {
    pub to: String,
    pub kind: ConversionKind,
    pub note: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct FormatInfo {
    pub id: String,
    pub name: String,
    pub extensions: Vec<String>,
    pub what: String,
    pub why: String,
    pub preserves: String,
    pub playable: String,
    pub emulators: Vec<EmulatorFact>,
    pub alternatives: Vec<String>,
    pub conversions: Vec<Conversion>,
}

/// What is installed on this computer, per emulator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledEmulator {
    /// The name used in the data file ("FS-UAE").
    pub emulator: String,
    pub installed: bool,
    /// The dependency named in the data file is known to be present.
    pub dependency_present: bool,
}

pub fn all() -> Vec<FormatInfo> {
    serde_json::from_str(DATA).unwrap_or_default()
}

/// The entry for a format id ("ipf").
pub fn by_id(id: &str) -> Option<FormatInfo> {
    all().into_iter().find(|f| f.id == id)
}

/// The entry for a file name's extension. A `.raw` file is ambiguous
/// (KryoFlux stream or CAPS raw): pass its first bytes via [`for_raw_header`].
pub fn for_extension(extension: &str) -> Option<FormatInfo> {
    let extension = extension.trim_start_matches('.').to_ascii_lowercase();
    if extension == "raw" {
        return None;
    }
    all()
        .into_iter()
        .find(|f| f.extensions.contains(&extension))
}

/// A `.raw` file is a CAPS raw image when its first four bytes are "CAPS",
/// otherwise a KryoFlux stream.
pub fn for_raw_header(first_bytes: &[u8]) -> Option<FormatInfo> {
    by_id(if first_bytes.starts_with(b"CAPS") {
        "caps-raw"
    } else {
        "kryoflux"
    })
}

/// The plain-English block for one format on this computer.
pub fn explain(info: &FormatInfo, installed: &[InstalledEmulator]) -> String {
    let mut out = format!(
        "{}\nWhat it is: {}\nWhy it exists: {}\nWhat it keeps: {}\nPlayable: {}\n",
        info.name, info.what, info.why, info.preserves, info.playable
    );
    if !info.emulators.is_empty() {
        out.push_str("Emulators:\n");
        for fact in &info.emulators {
            let seen = installed.iter().find(|i| i.emulator == fact.emulator);
            let here = match seen {
                None => "not checked on this computer",
                Some(i) if !i.installed => "not found on this computer",
                Some(i)
                    if fact.reads == "yes" && !fact.needs.is_empty() && !i.dependency_present =>
                {
                    "installed, but missing its decoder"
                }
                Some(_) => "installed",
            };
            let reads = match fact.reads.as_str() {
                "yes" => "reads it",
                "no" => "does not read it",
                _ => "not known to read it",
            };
            out.push_str(&format!(
                "  {}: {reads} ({here}; {}).",
                fact.emulator, fact.evidence
            ));
            if fact.reads == "yes"
                && !fact.needs.is_empty()
                && matches!(seen, Some(i) if i.installed && !i.dependency_present)
            {
                out.push_str(&format!(
                    " Missing: {}. It goes in {}.",
                    fact.needs, fact.r#where
                ));
            }
            out.push('\n');
        }
    }
    if !info.alternatives.is_empty() {
        out.push_str(&format!(
            "Other formats: {}.\n",
            info.alternatives.join("; ")
        ));
    }
    for c in &info.conversions {
        out.push_str(&format!(
            "Copy to {}: {} ({})\n",
            c.to,
            c.kind.plain(),
            c.note
        ));
    }
    out
}

/// What is installed here, for [`explain`]. READS the disk (the emulator
/// folders on `PATH`, RetroArch's and FS-UAE's settings and plugin folders):
/// call it on a worker, never while drawing. Read only; runs nothing.
///
/// Scope, stated so no page over-claims: installed programs are the ones the
/// read-only inventory finds on `PATH`; a program kept elsewhere (an AppImage
/// in a home folder) shows as "not found on this computer" here until the inventory learns
/// it. Amiberry counts as having its decoder only when its version is known
/// to be 8 or later (the 8.x AppImage carries the library inside; measured).
pub fn installed_here() -> Vec<InstalledEmulator> {
    use crate::emulator_inventory::{InventoryEmulator, discover_installed_emulators_read_only};
    use crate::launch::amiga_caps_plugin as caps;
    let inventory = discover_installed_emulators_read_only();
    let find = |wanted: InventoryEmulator| {
        inventory
            .installations
            .iter()
            .find(|i| i.emulator == wanted)
    };
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    let mut out = Vec::new();

    let fsuae = find(InventoryEmulator::FsUae);
    let fsuae_plugin = fsuae.is_some()
        && home.as_ref().is_some_and(|home| {
            let config = home.join(".config/fs-uae/fs-uae.conf");
            caps::require_fsuae_caps_plugin(&caps::fsuae_plugins_dir(&config, home)).is_ok()
        });
    out.push(InstalledEmulator {
        emulator: "FS-UAE".into(),
        installed: fsuae.is_some(),
        dependency_present: fsuae_plugin,
    });

    let amiberry = find(InventoryEmulator::Amiberry);
    out.push(InstalledEmulator {
        emulator: "Amiberry".into(),
        installed: amiberry.is_some(),
        dependency_present: amiberry
            .and_then(|a| a.version.as_deref())
            .is_some_and(carries_its_own_decoder),
    });

    let folders = caps::retroarch_system_folders();
    out.push(InstalledEmulator {
        emulator: "RetroArch (PUAE core)".into(),
        installed: !folders.is_empty(),
        dependency_present: folders
            .iter()
            .any(|folder| caps::require_caps_plugin(Some(folder)).is_ok()),
    });
    out
}

/// Amiberry 8 and later carry the IPF decoder inside (measured on 8.x).
fn carries_its_own_decoder(version: &str) -> bool {
    version
        .trim_start_matches('v')
        .split('.')
        .next()
        .and_then(|major| major.parse::<u32>().ok())
        .is_some_and(|major| major >= 8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seen(emulator: &str, installed: bool, dependency: bool) -> InstalledEmulator {
        InstalledEmulator {
            emulator: emulator.into(),
            installed,
            dependency_present: dependency,
        }
    }

    #[test]
    fn the_data_file_parses_and_every_entry_is_complete() {
        let all = all();
        assert!(all.len() >= 8, "the data file must parse");
        for f in &all {
            assert!(!f.what.is_empty() && !f.why.is_empty() && !f.preserves.is_empty());
            assert!(!f.playable.is_empty() && !f.extensions.is_empty());
            for e in &f.emulators {
                assert!(["yes", "no", "unknown"].contains(&e.reads.as_str()));
                assert!(!e.evidence.is_empty());
                if !e.needs.is_empty() && e.reads == "yes" {
                    assert!(!e.r#where.is_empty(), "{} must say where it goes", f.id);
                }
            }
        }
        let ids: std::collections::BTreeSet<_> = all.iter().map(|f| &f.id).collect();
        assert_eq!(ids.len(), all.len(), "ids are distinct");
    }

    #[test]
    fn the_measured_amiga_results_are_stated_as_they_were_found() {
        let reads = |id: &str, emu: &str| {
            by_id(id)
                .unwrap()
                .emulators
                .into_iter()
                .find(|e| e.emulator == emu)
                .unwrap()
                .reads
        };
        assert_eq!(reads("ipf", "FS-UAE"), "yes");
        assert_eq!(reads("caps-raw", "FS-UAE"), "yes");
        assert_eq!(reads("kryoflux", "FS-UAE"), "no");
        assert_eq!(reads("kryoflux", "Amiberry"), "no");
        let ipf = by_id("ipf").unwrap();
        let fs = ipf
            .emulators
            .iter()
            .find(|e| e.emulator == "FS-UAE")
            .unwrap();
        assert!(fs.evidence.starts_with("tested"));
        assert!(fs.r#where.contains("capsimg.so"));
    }

    #[test]
    fn a_missing_decoder_is_named_with_the_place_it_goes() {
        let ipf = by_id("ipf").unwrap();
        let text = explain(
            &ipf,
            &[seen("FS-UAE", true, false), seen("Amiberry", true, true)],
        );
        assert!(
            text.contains("installed, but missing its decoder"),
            "{text}"
        );
        assert!(
            text.contains("Missing: capsimg. It goes in <FS-UAE data folder>/Plugins/CAPSImg"),
            "{text}"
        );
        let fine = explain(&ipf, &[seen("FS-UAE", true, true)]);
        assert!(!fine.contains("Missing:"), "{fine}");
        let none = explain(&ipf, &[seen("FS-UAE", false, false)]);
        assert!(
            none.contains("FS-UAE: reads it (not found on this computer"),
            "{none}"
        );
    }

    #[test]
    fn every_conversion_is_marked_with_exactly_one_kind_and_flux_never_claims_lossless() {
        for f in all() {
            for c in f.conversions {
                assert!(!c.note.is_empty());
            }
        }
        let flux = by_id("kryoflux").unwrap();
        assert!(
            flux.conversions
                .iter()
                .all(|c| c.kind != ConversionKind::LosslessReversible)
        );
        let chd = by_id("chd").unwrap();
        assert_eq!(chd.conversions[0].kind, ConversionKind::LosslessReversible);
    }

    #[test]
    fn amiberry_counts_as_carrying_its_decoder_only_from_version_8_and_only_when_known() {
        assert!(carries_its_own_decoder("8.5.0"));
        assert!(carries_its_own_decoder("v8.6.0"));
        assert!(carries_its_own_decoder("10.1"));
        assert!(!carries_its_own_decoder("7.3.1"));
        assert!(!carries_its_own_decoder("unknown"));
        assert!(!carries_its_own_decoder(""));
    }

    #[test]
    fn the_installed_list_names_the_three_amiga_emulators_the_data_file_uses() {
        let names: Vec<String> = installed_here().into_iter().map(|i| i.emulator).collect();
        for fact in by_id("ipf").unwrap().emulators {
            assert!(names.contains(&fact.emulator), "{}", fact.emulator);
        }
    }

    #[test]
    fn raw_files_are_told_apart_by_their_first_bytes_and_extensions_resolve() {
        assert_eq!(for_raw_header(b"CAPS\0\0").unwrap().id, "caps-raw");
        assert_eq!(for_raw_header(b"\x0d\x00\x00\x00").unwrap().id, "kryoflux");
        assert!(for_extension("raw").is_none());
        assert_eq!(for_extension(".IPF").unwrap().id, "ipf");
        assert_eq!(for_extension("adz").unwrap().id, "adf");
        assert_eq!(for_extension("chd").unwrap().id, "chd");
        assert!(for_extension("xyz").is_none());
    }
}
