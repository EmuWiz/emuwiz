//! Single source of truth for which file extensions EmuWiz recognises as
//! library media, and how each is persisted as an [`ArchiveKind`].
//!
//! Before this module existed, "which extensions does EmuWiz support" was
//! answered independently in at least two places - [`crate::archive_kind`]
//! (directory scanning) and the filesystem watcher's own extension list -
//! and the two had already drifted apart (the watcher never learned about
//! `.gcz`/`.rvz`/`.wbfs`/`.ciso`). This module is now the only place that
//! answer is written down; scanning, rescanning, and watching all consult
//! it, so a new format is added in one place and every caller sees it.
//!
//! # What this is not
//!
//! This registry never assigns a platform. It answers "does EmuWiz
//! recognise this extension as media, and if so how is it persisted" -
//! nothing about *which game system* a file belongs to. Extension-based
//! platform evidence (strong/weak extensions per platform, e.g. `.d64`
//! being weak evidence for both Commodore 64 and Commodore 128) stays
//! entirely in [`crate::platform::PLATFORMS`]. A file can be recognised
//! here and still end up with no platform, or an ambiguous one - that is
//! the platform registry's decision to make, not this one's.
//!
//! It also never decides grouping (multi-disc `.cue`/`.bin` pairs,
//! `.m3u` playlists) - every entry here is a single independent file.
//!
//! # Scope: this is v1
//!
//! This is deliberately the v1 centralized media-extension/[`ArchiveKind`]
//! compatibility registry, and nothing more. It intentionally does not yet
//! model a richer `MediaKind`, a `StandalonePolicy`, or a `CatalogPolicy` -
//! those concepts (multi-file disc images, grouping/merge rules, per-format
//! cataloguing behaviour beyond "recognised or not") are planned for a
//! later descriptor/playlist/grouping slice, not this one. In particular,
//! CUE/BIN pairing, M3U playlists, and GDI multi-track sets are not
//! implemented here - every [`MediaFormat`] entry is still exactly one
//! independent file mapped to one [`ArchiveKind`], and that stays true
//! until that later slice deliberately changes it.

use crate::ArchiveKind;

/// One file extension EmuWiz recognises as library media on its own,
/// without needing corroboration from folder, source-root, or header
/// evidence, and how it is persisted for backward compatibility.
#[derive(Debug, Clone, Copy)]
pub struct MediaFormat {
    /// Lowercase, no leading dot.
    pub extension: &'static str,
    /// The persisted [`ArchiveKind`] this extension maps to. Multiple
    /// extensions may share a kind (every direct-image format persists as
    /// `ArchiveKind::DirectGameImage`) - `ArchiveKind` is a small,
    /// backward-compatible projection of a much larger set of recognised
    /// formats, never a one-to-one encoding of them.
    pub kind: ArchiveKind,
}

/// The whole media registry. Adding a new self-evidencing format is a
/// one-line addition here; nothing else needs to change for it to be
/// discovered by scanning, rescanning, and watching alike.
pub const MEDIA_FORMATS: &[MediaFormat] = &[
    MediaFormat {
        extension: "zip",
        kind: ArchiveKind::Zip,
    },
    MediaFormat {
        extension: "7z",
        kind: ArchiveKind::SevenZip,
    },
    MediaFormat {
        extension: "rar",
        kind: ArchiveKind::Rar,
    },
    // `.lha`/`.lzh` are one format, so one kind. Registration is a cheap
    // library row only: no members are read here, no mount backend exists,
    // and a row grants no identity (see `ArchiveKind::Lha`).
    MediaFormat {
        extension: "lha",
        kind: ArchiveKind::Lha,
    },
    MediaFormat {
        extension: "lzh",
        kind: ArchiveKind::Lha,
    },
    // `.smd` (Super Magic Drive dump) is Mega Drive specific and needs no
    // corroboration, unlike `.md`/`.bin`/`.gen` - see
    // `crate::archive_kind_in_root` for the extensions that still require
    // folder/source/header corroboration before they resolve at all.
    MediaFormat {
        extension: "smd",
        kind: ArchiveKind::MegaDriveRom,
    },
    // Dispatch candidates only: catalogue inclusion additionally requires the
    // existing Spectrum ingestion inspector. A suffix never validates media.
    MediaFormat {
        extension: "z80",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "sna",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "szx",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "trd",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "scl",
        kind: ArchiveKind::DirectGameImage,
    },
    // Spectrum-only formats; still dispatch candidates that need the
    // structural inspector. An `.rzx` recording becomes a preservation-only
    // row, never a game image.
    MediaFormat {
        extension: "pzx",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "rzx",
        kind: ArchiveKind::PreservationRecording,
    },
    MediaFormat {
        extension: "nex",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "udi",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "mdr",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "iso",
        kind: ArchiveKind::DirectGameImage,
    },
    // PS3 digital packages are recognised as media, but platform identity is
    // granted only by the bounded PKG header observer.
    MediaFormat {
        extension: "pkg",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "pbp",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "gcm",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "gcz",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "rvz",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "wbfs",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "ciso",
        kind: ArchiveKind::DirectGameImage,
    },
    // Wii U disc containers. Recognised as media worth inspecting only: the
    // bounded `wiiu_disc` inspector, not the extension, decides whether a
    // file is a structurally valid disc, and the platform registry (folder
    // alias / strong-extension evidence) assigns the platform, never verified
    // identity.
    MediaFormat {
        extension: "wud",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "wux",
        kind: ArchiveKind::DirectGameImage,
    },
    // A Wii U game packed into one file for Cemu: listed, not started from
    // here yet, and its page says so.
    MediaFormat {
        extension: "wua",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "xiso",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "xbe",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "xex",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "ngp",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "ngc",
        kind: ArchiveKind::DirectGameImage,
    },
    // Loose Commodore floppy-disk images. Neither is a container format
    // EmuWiz can mount or unwrap - catalogued directly, like every other
    // `DirectGameImage` entry. Which Commodore platform a given file
    // belongs to is entirely the platform registry's decision (`.d64`/
    // `.g64` are shared, weak evidence there) - this registry only
    // recognises the file as media at all.
    MediaFormat {
        extension: "d64",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "g64",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "d71",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "d81",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "crt",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "ssd",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "dsd",
        kind: ArchiveKind::DirectGameImage,
    },
    // Computer disks and cassette images are recognised media families, but
    // their extensions are deliberately not platform authority. A `.dsk`,
    // `.img`, `.tap`, or `.cdt` remains platform-unresolved until evidence
    // elsewhere proves it.
    MediaFormat {
        extension: "dsk",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "adf",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "ima",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "img",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "hdi",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "nhd",
        kind: ArchiveKind::DirectGameImage,
    },
    // Shared cassette container: library inclusion grants no system identity.
    // Dragon/CoCo launch still requires exact registered TOSEC evidence.
    MediaFormat {
        extension: "cas",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "cdt",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "tap",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "t64",
        kind: ArchiveKind::DirectGameImage,
    },
    // A loose Commodore program file (`.prg`): not a disk or tape image and
    // never unwrapped as one. Catalogued so it can be identified and matched
    // like any other file; which Commodore machine it is for comes only from
    // folder, catalogue or person evidence (`prg` is a shared extension).
    MediaFormat {
        extension: "prg",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "tzx",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "d88",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "xdf",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "dim",
        kind: ArchiveKind::DirectGameImage,
    },
    // --- Atari ---
    MediaFormat {
        extension: "a26",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "a52",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "a78",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "atr",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "atx",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "xfd",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "lnx",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "lyx",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "j64",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "jag",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "stx",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "st",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "msa",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "ipf",
        kind: ArchiveKind::DirectGameImage,
    },
    // Apple II disk images. The platform registry supplies the Apple II
    // identity; this registry only records the media projection.
    MediaFormat {
        extension: "do",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "po",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "woz",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "2mg",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "nib",
        kind: ArchiveKind::DirectGameImage,
    },
    // Macintosh disk images and StuffIt archives are media registrations;
    // `.sit` retains its Archive content classification in ingestion.
    MediaFormat {
        extension: "hfv",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "dc42",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "sit",
        kind: ArchiveKind::DirectGameImage,
    },
    // CHD (MAME Compressed Hunks of Data). Shared by many disc-based
    // platforms (Neo Geo CD, Sega CD, arcade sets, redump CD/DVD sets...);
    // resolving *which* platform a `.chd` belongs to is, again, the
    // platform registry's job, driven by folder/source evidence - `.chd`
    // is deliberately never strong extension evidence for any platform.
    MediaFormat {
        extension: "chd",
        kind: ArchiveKind::DirectGameImage,
    },
    // DiscJuggler CDI is a single-file optical image. The extension only
    // makes it discoverable; Dreamcast identity still requires the bounded
    // CDI descriptor and IP.BIN checks in `game_identity`.
    MediaFormat {
        extension: "cdi",
        kind: ArchiveKind::DirectGameImage,
    },
    // --- Loose cartridge ROMs ---
    //
    // Every entry below is a self-evidencing cartridge-ROM extension whose
    // platform (e.g. Nintendo 64, Game Boy Advance) needs no corroboration
    // from folder/source/header evidence to decide *what kind of file* it
    // is. Which *specific game system* it belongs to remains the platform
    // registry's decision via strong/weak extension evidence, exactly as
    // for `.iso`/`.d64`/`.chd` above. These extensions are already
    // recognised by the ingestion content registry
    // (`ContentKind::RomCartridge`) and by the per-platform strong-extension
    // tables in `crate::platform::PLATFORMS`; adding them here lets the
    // archive scanner persist them as `DirectGameImage` rows so the
    // existing Library Organisation pipeline can obtain an `archive_id` and
    // resolve a platform identity.
    //
    // Extensions that need corroboration (`.md`, `.bin`, `.gen`) are
    // deliberately excluded — they stay in `CORROBORATION_CANDIDATE_EXTENSIONS`.
    // Likewise, `.hdf` and `.smd` are already handled elsewhere and are not
    // duplicated here.
    // --- Nintendo 64 ---
    MediaFormat {
        extension: "z64",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "n64",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "v64",
        kind: ArchiveKind::DirectGameImage,
    },
    // --- Game Boy Advance ---
    MediaFormat {
        extension: "gba",
        kind: ArchiveKind::DirectGameImage,
    },
    // --- Game Boy / Game Boy Color ---
    MediaFormat {
        extension: "gb",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "gbc",
        kind: ArchiveKind::DirectGameImage,
    },
    // --- Nintendo Virtual Boy ---
    // Virtual Boy has no standardized header detector in this crate. These
    // extensions identify the media family only; exact identity remains
    // DAT/hash-driven and `.bin` stays a shared corroboration candidate.
    MediaFormat {
        extension: "vb",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "vboy",
        kind: ArchiveKind::DirectGameImage,
    },
    // --- Super Nintendo / Super Famicom ---
    MediaFormat {
        extension: "sfc",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "smc",
        kind: ArchiveKind::DirectGameImage,
    },
    // Satellaview broadcast.
    MediaFormat {
        extension: "bs",
        kind: ArchiveKind::DirectGameImage,
    },
    // --- Nintendo Entertainment System ---
    MediaFormat {
        extension: "nes",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "unf",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "fds",
        kind: ArchiveKind::DirectGameImage,
    },
    // --- Nintendo DS ---
    MediaFormat {
        extension: "nds",
        kind: ArchiveKind::DirectGameImage,
    },
    // --- Sega Master System ---
    MediaFormat {
        extension: "sms",
        kind: ArchiveKind::DirectGameImage,
    },
    // --- Sega Game Gear ---
    MediaFormat {
        extension: "gg",
        kind: ArchiveKind::DirectGameImage,
    },
    // Bandai WonderSwan cartridge images. `.ws` and `.wsc` are distinct
    // platform-specific extensions; shared `.bin` remains a corroboration
    // candidate and is deliberately not registered here.
    MediaFormat {
        extension: "ws",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "wsc",
        kind: ArchiveKind::DirectGameImage,
    },
    // --- MSX cartridge images ---
    // `.mx1` and `.mx2` are generation-specific cartridge formats. The
    // platform registry decides whether they are MSX or MSX2; `.rom`/`.bin`
    // remain shared and corroboration-only.
    MediaFormat {
        extension: "mx1",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "mx2",
        kind: ArchiveKind::DirectGameImage,
    },
    // --- Registry parity (platform × format coverage matrix) ---
    // Each extension below is advertised by `crate::platform::PLATFORMS` and
    // recognised by the ingestion content registry, but the Library scan
    // never stored it: a real collection's `.pce`, `.3ds`, `.cso` or `.adz`
    // files were counted as "unsupported" and silently left out of the
    // Library. Registering them stores the file as a `DirectGameImage` on the
    // same terms as `.gba`: the platform comes from the registry's evidence
    // rules (folder, signature, strong/weak extension - never decisive on an
    // extension alone) and exact identity still needs a catalogue match.
    // `crate::format_coverage_matrix` tests keep this table and the platform
    // registry in step.
    MediaFormat {
        extension: "col",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "vec",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "int",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "itv",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "neo",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "pce",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "sgx",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "32x",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "68k",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "dsi",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "xci",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "3ds",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "cci",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "cxi",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "min",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "sv",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "fig",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "swc",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "jfd",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "mfm",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "fdi",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "thd",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "d88x",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "ndd",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "dms",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "adz",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "cso",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "wia",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "uef",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "cia",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "nsp",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "nca",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "nsz",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "xcz",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "vpk",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "sap",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "k7",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "m5",
        kind: ArchiveKind::DirectGameImage,
    },
    MediaFormat {
        extension: "m7",
        kind: ArchiveKind::DirectGameImage,
    },
];

/// Extensions that never resolve to an [`ArchiveKind`] on their own - they
/// need folder, source-root, or cartridge-header corroboration first (see
/// `crate::archive_kind_in_root`) - but that a filesystem watcher should
/// still treat as worth a rescan, since a rescan is what re-evaluates that
/// corroboration. Recognising a corroboration candidate here is never a
/// claim that the file *is* library media, only that it might become media
/// once evidence elsewhere confirms it.
const CORROBORATION_CANDIDATE_EXTENSIONS: &[&str] = &["md", "bin", "gen"];

/// Dispatch candidates that require the shared structural inspector before
/// catalogue inclusion. Extensions alone are never validation.
pub fn requires_spectrum_structure(extension: &str) -> bool {
    matches!(
        extension,
        "z80" | "sna" | "szx" | "trd" | "scl" | "pzx" | "rzx" | "nex" | "udi" | "mdr"
    )
}

/// Phone and Palm files: stored only when the JAR manifest has `MIDlet-` lines
/// (`crate::midlet`) or the Palm header says program (`crate::palm_database`).
pub fn is_pocket_program(extension: &str) -> bool {
    matches!(extension, "jar" | "prc" | "pdb")
}

/// The one list of extensions the Library scan stores only after a bounded
/// structural check of the bytes (`crate::archive_kind_in_root`): a Wii U
/// `.rpx` inside an extracted title, an Amiga `.hdf`/`.hdfx` RDB image, a
/// disc `.cue` or `.gdi` whose sheet and tracks validate, a phone game's
/// `.jar`, a Palm OS program's `.prc`/`.pdb`, and the Sinclair formats above. The scanner reaches its structural branches only through
/// this predicate, the fingerprint cache refuses to reuse a verdict for these
/// extensions through it, and `crate::format_coverage_matrix` reads it, so a
/// new gate cannot be added in one place and forgotten in the others.
pub fn requires_structural_gate(extension: &str) -> bool {
    matches!(extension, "rpx" | "hdf" | "hdfx" | "cue" | "gdi")
        || is_pocket_program(extension)
        || requires_spectrum_structure(extension)
}

/// Storage kind for a recognised dispatch extension. Spectrum candidates still
/// require structural inspection before becoming library records.
pub fn kind_for_extension(extension: &str) -> Option<ArchiveKind> {
    MEDIA_FORMATS
        .iter()
        .find(|format| format.extension == extension)
        .map(|format| format.kind)
}

/// Whether `extension` (lowercase, no dot) is recognised as media on its
/// own, without corroboration.
pub fn is_recognized_extension(extension: &str) -> bool {
    kind_for_extension(extension).is_some()
}

/// Whether `extension` (lowercase, no dot) is a Mega Drive corroboration
/// candidate - see [`CORROBORATION_CANDIDATE_EXTENSIONS`]. This is the one
/// authoritative list; `crate::archive_kind_in_root` must consult it rather
/// than hardcoding its own copy of `"md" | "bin" | "gen"`.
pub fn is_corroboration_candidate(extension: &str) -> bool {
    CORROBORATION_CANDIDATE_EXTENSIONS.contains(&extension)
}

/// Whether a filesystem-watcher event on a file with `extension` (lowercase,
/// no dot) is worth a rescan: either the extension is recognised outright,
/// or it is a corroboration candidate whose eventual kind depends on
/// evidence a rescan re-evaluates, or a disc sheet. This is the single source of truth the
/// watcher consults - it must never maintain its own extension list.
pub fn is_watch_relevant_extension(extension: &str) -> bool {
    is_recognized_extension(extension)
        || is_corroboration_candidate(extension)
        || matches!(extension, "cue" | "gdi")
        || is_pocket_program(extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_registered_extension_is_lowercase_without_a_dot() {
        for format in MEDIA_FORMATS {
            assert!(!format.extension.starts_with('.'), "{}", format.extension);
            assert_eq!(format.extension, format.extension.to_ascii_lowercase());
        }
    }

    #[test]
    fn no_extension_is_registered_twice() {
        let mut seen = std::collections::HashSet::new();
        for format in MEDIA_FORMATS {
            assert!(
                seen.insert(format.extension),
                "`{}` is registered more than once",
                format.extension
            );
        }
    }

    #[test]
    fn watch_relevant_extensions_include_every_registered_extension() {
        for format in MEDIA_FORMATS {
            assert!(is_watch_relevant_extension(format.extension));
        }
    }

    #[test]
    fn watch_relevant_extensions_include_corroboration_candidates() {
        for extension in CORROBORATION_CANDIDATE_EXTENSIONS {
            assert!(is_watch_relevant_extension(extension));
        }
    }

    #[test]
    fn structural_gates_are_the_documented_set_and_never_stored_on_extension_alone() {
        for extension in [
            "rpx", "hdf", "hdfx", "cue", "gdi", "jar", "prc", "pdb", "z80", "sna", "szx", "trd",
            "scl",
        ] {
            assert!(requires_structural_gate(extension), ".{extension}");
        }
        for extension in ["gba", "iso", "zip", "pce", "adz", "md", "xyz"] {
            assert!(!requires_structural_gate(extension), ".{extension}");
        }
        // Sinclair formats are also media rows (dispatch candidates); the other
        // gates are deliberately not, so a junk file is never stored by name.
        for extension in ["rpx", "hdf", "hdfx", "cue", "gdi", "jar", "prc", "pdb"] {
            assert_eq!(kind_for_extension(extension), None, ".{extension}");
        }
    }

    #[test]
    fn an_unrecognised_extension_is_neither_a_kind_nor_watch_relevant() {
        assert_eq!(kind_for_extension("nfo"), None);
        assert!(!is_watch_relevant_extension("nfo"));
        for sheet in ["cue", "gdi", "jar", "prc", "pdb"] {
            assert!(is_watch_relevant_extension(sheet));
        }
    }

    // --- Loose cartridge-ROM recognition (added for Library Organisation gap) ---

    #[test]
    fn z64_is_recognized_as_direct_game_image() {
        assert_eq!(
            kind_for_extension("z64"),
            Some(ArchiveKind::DirectGameImage)
        );
    }

    #[test]
    fn gba_is_recognized_as_direct_game_image() {
        assert_eq!(
            kind_for_extension("gba"),
            Some(ArchiveKind::DirectGameImage)
        );
    }

    #[test]
    fn neo_geo_pocket_extensions_are_direct_game_images() {
        assert_eq!(
            kind_for_extension("ngp"),
            Some(ArchiveKind::DirectGameImage)
        );
        assert_eq!(
            kind_for_extension("ngc"),
            Some(ArchiveKind::DirectGameImage)
        );
    }

    #[test]
    fn compressed_switch_files_are_listed_as_switch_games() {
        for extension in ["nsz", "xcz"] {
            assert_eq!(
                kind_for_extension(extension),
                Some(ArchiveKind::DirectGameImage),
                ".{extension}"
            );
            assert!(is_watch_relevant_extension(extension));
            let claims = crate::platform::platforms_with_strong_extension(extension);
            assert_eq!(claims.len(), 1, ".{extension}");
            assert_eq!(claims[0].id, "Switch");
        }
    }

    #[test]
    fn wii_u_disc_containers_are_direct_game_images_and_siblings_are_unchanged() {
        for extension in ["wud", "wux", "wua"] {
            assert_eq!(
                kind_for_extension(extension),
                Some(ArchiveKind::DirectGameImage),
                ".{extension} must be recognised media"
            );
            assert!(is_watch_relevant_extension(extension));
        }
        // Registration is per extension: companions and other Wii U files are not swept in.
        for extension in ["rpx", "key", "wup"] {
            assert_eq!(kind_for_extension(extension), None, ".{extension}");
        }
    }

    #[test]
    fn commodore_program_files_are_direct_media_but_never_platform_proof() {
        assert_eq!(
            kind_for_extension("prg"),
            Some(ArchiveKind::DirectGameImage)
        );
        assert!(is_watch_relevant_extension("prg"));
        assert!(!requires_structural_gate("prg"));
        assert!(crate::platform::is_shared_extension("prg"));
        assert!(crate::platform::platforms_with_strong_extension("prg").is_empty());
    }

    #[test]
    fn a_prg_in_an_arcade_or_console_folder_is_a_rom_chip_not_a_commodore_program() {
        use std::path::Path;
        let root = Path::new("/roms");
        for refused in [
            "/roms/arcade/intrepidb2/1intrepid.prg",
            "/roms/arcade/famibox/0.prg",
            "/roms/nes/game.prg",
        ] {
            assert_eq!(
                crate::archive_kind_in_root(Path::new(refused), root),
                None,
                "{refused}"
            );
        }
        assert_eq!(
            crate::archive_kind_in_root(Path::new("/arcade/set/1game.prg"), Path::new("/arcade")),
            None
        );
        for stored in [
            "/roms/c64/game.prg",
            "/roms/c16/game.prg",
            "/roms/plus4/game.prg",
            "/roms/vic20/game.prg",
            "/roms/unsorted/game.prg",
        ] {
            assert_eq!(
                crate::archive_kind_in_root(Path::new(stored), root),
                Some(ArchiveKind::DirectGameImage),
                "{stored}"
            );
        }
    }

    #[test]
    fn commodore_disk_extensions_are_recognized_as_direct_game_images() {
        for extension in ["d64", "g64", "d71", "d81"] {
            assert_eq!(
                kind_for_extension(extension),
                Some(ArchiveKind::DirectGameImage),
                ".{extension} must be a direct game image"
            );
        }
    }

    #[test]
    fn snes_extensions_are_recognized() {
        assert_eq!(
            kind_for_extension("sfc"),
            Some(ArchiveKind::DirectGameImage)
        );
        assert_eq!(
            kind_for_extension("smc"),
            Some(ArchiveKind::DirectGameImage)
        );
    }

    #[test]
    fn gb_and_gbc_are_recognized() {
        assert_eq!(kind_for_extension("gb"), Some(ArchiveKind::DirectGameImage));
        assert_eq!(
            kind_for_extension("gbc"),
            Some(ArchiveKind::DirectGameImage)
        );
    }

    #[test]
    fn virtual_boy_extensions_are_recognized_as_direct_game_images() {
        for extension in ["vb", "vboy"] {
            assert_eq!(
                kind_for_extension(extension),
                Some(ArchiveKind::DirectGameImage),
                ".{extension} must be a direct game image"
            );
        }
    }

    #[test]
    fn nes_extensions_are_recognized() {
        assert_eq!(
            kind_for_extension("nes"),
            Some(ArchiveKind::DirectGameImage)
        );
        assert_eq!(
            kind_for_extension("unf"),
            Some(ArchiveKind::DirectGameImage)
        );
    }

    #[test]
    fn fds_is_recognized_as_a_direct_game_image() {
        assert_eq!(
            kind_for_extension("fds"),
            Some(ArchiveKind::DirectGameImage)
        );
    }

    #[test]
    fn nds_is_recognized_as_direct_game_image() {
        assert_eq!(
            kind_for_extension("nds"),
            Some(ArchiveKind::DirectGameImage)
        );
    }

    #[test]
    fn sega_cartridge_extensions_are_recognized() {
        assert_eq!(
            kind_for_extension("sms"),
            Some(ArchiveKind::DirectGameImage)
        );
        assert_eq!(kind_for_extension("gg"), Some(ArchiveKind::DirectGameImage));
    }

    #[test]
    fn wonderswan_cartridge_extensions_are_direct_game_images() {
        assert_eq!(kind_for_extension("ws"), Some(ArchiveKind::DirectGameImage));
        assert_eq!(
            kind_for_extension("wsc"),
            Some(ArchiveKind::DirectGameImage)
        );
        assert_eq!(kind_for_extension("bin"), None);
    }

    #[test]
    fn xbox_executables_and_xiso_are_direct_media() {
        for extension in ["xbe", "xex", "xiso"] {
            assert_eq!(
                kind_for_extension(extension),
                Some(ArchiveKind::DirectGameImage),
                ".{extension} must be a direct game image"
            );
        }
        assert_eq!(kind_for_extension("god"), None);
    }

    #[test]
    fn msx_cartridge_extensions_are_recognized() {
        assert_eq!(
            kind_for_extension("mx1"),
            Some(ArchiveKind::DirectGameImage)
        );
        assert_eq!(
            kind_for_extension("mx2"),
            Some(ArchiveKind::DirectGameImage)
        );
    }

    #[test]
    fn pc98_hard_disk_extensions_are_direct_game_images() {
        for extension in ["hdi", "nhd"] {
            assert_eq!(
                kind_for_extension(extension),
                Some(ArchiveKind::DirectGameImage),
                ".{extension} must be a direct game image"
            );
        }
    }

    #[test]
    fn atari_media_extensions_are_direct_game_images() {
        for extension in [
            "a26", "a52", "a78", "atr", "atx", "xex", "xfd", "lnx", "lyx", "j64", "jag", "stx",
            "st", "msa", "ipf",
        ] {
            assert_eq!(
                kind_for_extension(extension),
                Some(ArchiveKind::DirectGameImage),
                ".{extension} must be a direct Atari media registration"
            );
        }
        // Shared tapes can be catalogued without assigning an Atari identity.
        assert_eq!(
            kind_for_extension("cas"),
            Some(ArchiveKind::DirectGameImage)
        );
    }

    #[test]
    fn apple_media_extensions_are_recognized_as_direct_game_images() {
        for extension in ["do", "po", "woz", "2mg", "nib", "hfv", "dc42", "sit"] {
            assert_eq!(
                kind_for_extension(extension),
                Some(ArchiveKind::DirectGameImage),
                ".{extension} must be a direct media registration"
            );
        }
    }

    #[test]
    fn n64_variants_are_all_recognized() {
        assert_eq!(
            kind_for_extension("n64"),
            Some(ArchiveKind::DirectGameImage)
        );
        assert_eq!(
            kind_for_extension("v64"),
            Some(ArchiveKind::DirectGameImage)
        );
    }

    #[test]
    fn still_unrecognized_extensions_fail_closed() {
        // Extensions that are not in MEDIA_FORMATS and not corroboration
        // candidates must still return None.
        assert_eq!(kind_for_extension("exe"), None);
        assert_eq!(kind_for_extension("pdf"), None);
        assert_eq!(kind_for_extension("txt"), None);
    }

    #[test]
    fn corroboration_candidates_are_still_not_self_evidencing() {
        // `.md`, `.bin`, `.gen` need folder/source/header corroboration and
        // must never resolve from `kind_for_extension` alone.
        assert_eq!(kind_for_extension("md"), None);
        assert_eq!(kind_for_extension("bin"), None);
        assert_eq!(kind_for_extension("gen"), None);
        assert_eq!(kind_for_extension("rom"), None);
        // They are still watch-relevant though.
        assert!(is_watch_relevant_extension("md"));
        assert!(is_watch_relevant_extension("bin"));
        assert!(is_watch_relevant_extension("gen"));
    }

    #[test]
    fn d88_is_a_direct_game_image() {
        assert_eq!(
            kind_for_extension("d88"),
            Some(ArchiveKind::DirectGameImage)
        );
    }

    #[test]
    fn cdi_is_a_direct_game_image_but_extension_is_not_platform_identity() {
        assert_eq!(
            kind_for_extension("cdi"),
            Some(ArchiveKind::DirectGameImage)
        );
    }
}
