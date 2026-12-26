//! PCSX2's own game patches (widescreen, frame rate and others) found on the
//! computer and switched on in the game's settings file, with Preview, Apply
//! and Undo.
//!
//! PCSX2 ships patches as text files named `<SERIAL>_<CRC>.pnach`, in its
//! `patches.zip` and in a loose `patches` folder. EmuWiz only reads them: it
//! lists the named patch groups for one verified game and writes one line,
//! `Enable = <group name>`, under `[Patches]` in
//! `gamesettings/<SERIAL>_<CRC>.ini`. A patch file for another version of the
//! game is only ever mentioned, never offered.

use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{IniText, Pcsx2Stores, current_text, now, read_text, write_atomic};
use crate::enhancements::{
    Confidence, Enhancement, EnhancementKind, EnhancementList, EnhancementState, caution, classify,
    plain_title,
};

const PATCHES: &str = "Patches";
const ENABLE: &str = "Enable";
const DISABLE: &str = "Disable";
const GS: &str = "EmuCore/GS";
const MAX_PNACH_BYTES: u64 = 2 * 1024 * 1024;
const JOURNAL_VERSION: u32 = 1;
const MAX_JOURNAL_ENTRIES: usize = 32;
const FLATPAK_APP: &str = "net.pcsx2.PCSX2";

/// One named patch group of a game's patch file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchEntry {
    pub label: String,
    pub description: Option<String>,
}

/// The groups of a `.pnach` text, in file order. Lines before the first
/// `[group]` (the game's title) are not patches.
pub fn parse_pnach_labels(text: &str) -> Vec<PatchEntry> {
    let mut entries: Vec<PatchEntry> = Vec::new();
    let mut current: Option<usize> = None;
    for line in text.lines() {
        let line = line.trim();
        if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
            let name = name.trim();
            current = (!name.is_empty() && !name.contains(['\\', '\n'])).then(|| {
                entries.push(PatchEntry {
                    label: name.to_string(),
                    description: None,
                });
                entries.len() - 1
            });
        } else if let (Some(i), Some((key, value))) = (current, line.split_once('='))
            && key.trim().eq_ignore_ascii_case("description")
            && !value.trim().is_empty()
        {
            entries[i]
                .description
                .get_or_insert_with(|| value.trim().chars().take(240).collect());
        }
    }
    entries
}

/// What the patch files hold for one game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundPatches {
    pub confidence: Confidence,
    pub entries: Vec<PatchEntry>,
    /// Which files the groups came from, for the technical details.
    pub source: String,
    /// Checksums of other versions of this serial that have patches.
    pub other_versions: Vec<String>,
}

fn name_matches(file: &str, wanted: &str) -> bool {
    file.eq_ignore_ascii_case(&format!("{wanted}.pnach"))
}

fn merge(into: &mut Vec<PatchEntry>, more: Vec<PatchEntry>) {
    for entry in more {
        if !into.iter().any(|e| e.label == entry.label) {
            into.push(entry);
        }
    }
}

fn read_limited(mut reader: impl Read) -> Option<String> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(MAX_PNACH_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_PNACH_BYTES)
        .then(|| String::from_utf8(bytes).ok())
        .flatten()
}

/// A patch file's text and every checksum this serial has patches for, from
/// one place (the loose folder or one `patches.zip`).
struct Place {
    exact: Option<String>,
    crc_only: Option<String>,
    versions: Vec<String>,
}

fn crc_of_serial_file(name: &str, serial: &str) -> Option<String> {
    let stem = name
        .strip_suffix(".pnach")
        .or_else(|| name.strip_suffix(".PNACH"))?;
    let (s, crc) = stem.rsplit_once('_')?;
    (s.eq_ignore_ascii_case(serial) && crc.len() == 8 && crc.chars().all(|c| c.is_ascii_hexdigit()))
        .then(|| crc.to_ascii_uppercase())
}

fn look_in_folder(folder: &Path, serial: &str, crc: &str) -> Place {
    let exact_name = format!("{serial}_{crc}");
    let mut place = Place {
        exact: None,
        crc_only: None,
        versions: Vec::new(),
    };
    let Ok(entries) = fs::read_dir(folder) else {
        return place;
    };
    for entry in entries.flatten() {
        let Some(name) = entry.file_name().to_str().map(str::to_string) else {
            continue;
        };
        let is_file = fs::symlink_metadata(entry.path()).is_ok_and(|m| m.is_file());
        if !is_file {
            continue;
        }
        let read = || fs::File::open(entry.path()).ok().and_then(read_limited);
        if name_matches(&name, &exact_name) {
            place.exact = read();
        } else if name_matches(&name, crc) {
            place.crc_only = read();
        } else if let Some(other) = crc_of_serial_file(&name, serial) {
            place.versions.push(other);
        }
    }
    place
}

fn look_in_zip(zip_path: &Path, serial: &str, crc: &str) -> Place {
    let exact_name = format!("{serial}_{crc}");
    let mut place = Place {
        exact: None,
        crc_only: None,
        versions: Vec::new(),
    };
    let Ok(file) = fs::File::open(zip_path) else {
        return place;
    };
    let Ok(mut archive) = zip::ZipArchive::new(file) else {
        return place;
    };
    let names: Vec<String> = archive
        .file_names()
        .flatten()
        .map(|n| n.into_owned())
        .collect();
    for name in &names {
        if name_matches(name, &exact_name) {
            place.exact = archive.by_name(name).ok().and_then(read_limited);
        } else if name_matches(name, crc) {
            place.crc_only = archive.by_name(name).ok().and_then(read_limited);
        } else if let Some(other) = crc_of_serial_file(name, serial) {
            place.versions.push(other);
        }
    }
    place
}

/// Finds the patch groups for the game with this verified serial and checksum
/// in PCSX2's loose `patches` folder and the given `patches.zip` files.
/// Read-only. The loose folder wins where both name the same group.
pub fn find_patches(data_dir: &Path, bundles: &[PathBuf], serial: &str, crc: &str) -> FoundPatches {
    let crc = crc.to_ascii_uppercase();
    let mut places = vec![(
        data_dir.join("patches").display().to_string(),
        look_in_folder(&data_dir.join("patches"), serial, &crc),
    )];
    for zip in bundles {
        places.push((zip.display().to_string(), look_in_zip(zip, serial, &crc)));
    }
    let mut entries = Vec::new();
    let mut sources = Vec::new();
    for (name, place) in &places {
        if let Some(text) = &place.exact {
            let found = parse_pnach_labels(text);
            if !found.is_empty() {
                sources.push(format!("{name}: {serial}_{crc}.pnach"));
                merge(&mut entries, found);
            }
        }
    }
    let mut other_versions: Vec<String> = places
        .iter()
        .flat_map(|(_, p)| p.versions.iter().cloned())
        .collect();
    other_versions.sort();
    other_versions.dedup();
    if !entries.is_empty() {
        return FoundPatches {
            confidence: Confidence::Exact,
            entries,
            source: sources.join("; "),
            other_versions,
        };
    }
    // Only a file named by the checksum alone: PCSX2 may use it, but EmuWiz
    // cannot show it belongs to this serial.
    for (name, place) in &places {
        if let Some(text) = &place.crc_only {
            let found = parse_pnach_labels(text);
            if !found.is_empty() {
                sources.push(format!("{name}: {crc}.pnach"));
                merge(&mut entries, found);
            }
        }
    }
    let confidence = if entries.is_empty() {
        Confidence::Suggestion(String::new())
    } else {
        Confidence::Suggestion(
            "the patch file is named only by the game's checksum, not its serial".into(),
        )
    };
    FoundPatches {
        confidence,
        entries,
        source: sources.join("; "),
        other_versions,
    }
}

/// Where the patch bundle of this PCSX2 lives: the Flatpak's own copy, or
/// `resources/patches.zip` beside a normal or portable program. A bundle
/// inside an AppImage is not read.
pub fn bundle_paths(executable: &Path, installations: &[PathBuf]) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let resolved = fs::canonicalize(executable).unwrap_or_else(|_| executable.to_path_buf());
    if super::launches_flatpak(&resolved) || resolved.to_string_lossy().contains("flatpak") {
        for root in installations {
            let zip = root
                .join("app")
                .join(FLATPAK_APP)
                .join("current/active/files/bin/resources/patches.zip");
            if zip.is_file() && !found.contains(&zip) {
                found.push(zip);
            }
        }
    }
    if let Some(folder) = resolved.parent() {
        let zip = folder.join("resources/patches.zip");
        if zip.is_file() && !found.contains(&zip) {
            found.push(zip);
        }
    }
    found
}

fn aspect_note(game: &IniText, global: Option<&IniText>) -> Option<String> {
    let value = game
        .get(GS, "AspectRatio")
        .ok()
        .flatten()
        .or_else(|| global.and_then(|g| g.get(GS, "AspectRatio").ok().flatten()))?;
    (!value.to_ascii_lowercase().starts_with("auto")).then(|| {
        format!(
            "PCSX2's picture shape is set to \"{value}\". A widescreen patch only widens the picture when it is set to Auto, so change that in PCSX2 too."
        )
    })
}

/// The list of enhancements to show for one game, with each one's state read
/// from the game's settings file (`game_text`) and PCSX2's global file.
pub fn enhancement_list(
    found: &FoundPatches,
    game_text: Option<&str>,
    global_text: Option<&str>,
) -> Result<EnhancementList, String> {
    let game = IniText::parse(game_text.unwrap_or_default());
    let global = global_text.map(IniText::parse);
    let on = game.values(PATCHES, ENABLE)?;
    let off = game.values(PATCHES, DISABLE)?;
    let items: Vec<Enhancement> = found
        .entries
        .iter()
        .map(|entry| {
            let kind = classify(&entry.label);
            let state = if off.contains(&entry.label) {
                EnhancementState::TurnedOffByYou
            } else if on.contains(&entry.label) {
                EnhancementState::On
            } else {
                EnhancementState::Off
            };
            Enhancement {
                id: entry.label.clone(),
                title: plain_title(&entry.label),
                details: entry.description.clone(),
                kind,
                state,
                warning: caution(kind).map(str::to_string),
            }
        })
        .collect();
    let mut notes = Vec::new();
    if items.iter().any(|i| i.kind == EnhancementKind::Widescreen)
        && let Some(note) = aspect_note(&game, global.as_ref())
    {
        notes.push(note);
    }
    if items.is_empty() && !found.other_versions.is_empty() {
        notes.push(format!(
            "Patches exist for other versions of this game ({}), but not for the one you have, so none is offered.",
            found.other_versions.join(", ")
        ));
    }
    if let Confidence::Suggestion(why) = &found.confidence
        && !why.is_empty()
    {
        notes.push(format!("These are only a suggestion: {why}."));
    }
    Ok(EnhancementList {
        emulator: "pcsx2",
        source: found.source.clone(),
        confidence: found.confidence.clone(),
        items,
        notes,
    })
}

// ------------------------------------------------------------ apply / undo

/// What turning some patches on would do to the game's file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchPreview {
    /// The `Enable = …` lines that would be added, in order.
    pub add: Vec<String>,
    /// Of those, ones copied from PCSX2's global list, which a game's own
    /// list would otherwise hide.
    pub copied_from_global: Vec<String>,
    pub already_on: Vec<String>,
    pub creates_file: bool,
}

struct Computed {
    ini: IniText,
    preview: PatchPreview,
    section_created: bool,
}

fn compute(
    game_text: Option<&str>,
    global_text: Option<&str>,
    labels: &[String],
) -> Result<Computed, String> {
    if labels.is_empty() {
        return Err("no patch was chosen".into());
    }
    if let Some(bad) = labels.iter().find(|l| {
        l.trim() != l.as_str() || l.is_empty() || l.len() > 120 || l.contains(['\n', '\r'])
    }) {
        return Err(format!("\"{bad}\" is not a patch name EmuWiz can save"));
    }
    let mut ini = IniText::parse(game_text.unwrap_or_default());
    let on = ini.values(PATCHES, ENABLE)?;
    let off = ini.values(PATCHES, DISABLE)?;
    for label in labels {
        if off.contains(label) {
            return Err(format!(
                "\"{label}\" is switched off for this game in PCSX2's own settings (a Disable line). EmuWiz leaves that as you set it."
            ));
        }
    }
    let mut add = Vec::new();
    let mut copied = Vec::new();
    let mut already = Vec::new();
    if on.is_empty() {
        // A game's own list replaces PCSX2's global one: keep the global ones.
        let global = global_text
            .map(|t| IniText::parse(t).values(PATCHES, ENABLE))
            .transpose()?
            .unwrap_or_default();
        for label in global {
            if !off.contains(&label) && !add.contains(&label) {
                copied.push(label.clone());
                add.push(label);
            }
        }
    }
    for label in labels {
        if on.contains(label) {
            already.push(label.clone());
        } else if !add.contains(label) {
            add.push(label.clone());
        }
    }
    let mut section_created = false;
    for label in &add {
        section_created |= ini.push_value(PATCHES, ENABLE, label)?;
    }
    // Only the first push can create the section.
    Ok(Computed {
        ini,
        preview: PatchPreview {
            add,
            copied_from_global: copied,
            already_on: already,
            creates_file: game_text.is_none(),
        },
        section_created,
    })
}

/// What Apply would do. Read-only.
pub fn preview(
    game_ini: &Path,
    global_ini: Option<&Path>,
    labels: &[String],
) -> Result<PatchPreview, String> {
    let game = current_text(game_ini)?;
    let global = global_ini.and_then(|p| current_text(p).ok().flatten());
    compute(game.as_deref(), global.as_deref(), labels).map(|c| c.preview)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Record {
    ini_path: PathBuf,
    created_file: bool,
    section_created: bool,
    backup: Option<PathBuf>,
    added: Vec<String>,
    /// The file exactly as Apply left it: while it still is, Undo puts the
    /// backup back byte for byte.
    written: String,
    at_unix: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Journal {
    version: u32,
    entries: Vec<Record>,
}

fn journal_path(stores: &Pcsx2Stores) -> PathBuf {
    stores.journal.with_file_name("pcsx2-patches-journal.json")
}

fn load_journal(path: &Path) -> Result<Journal, String> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            let journal: Journal = serde_json::from_str(&read_text(path)?)
                .map_err(|e| format!("PCSX2 patches journal: {e}"))?;
            if journal.version != JOURNAL_VERSION {
                return Err("PCSX2 patches journal is from a different EmuWiz version".into());
            }
            Ok(journal)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Journal {
            version: JOURNAL_VERSION,
            entries: Vec::new(),
        }),
        Err(e) => Err(e.to_string()),
    }
}

fn save_journal(path: &Path, journal: &Journal) -> Result<(), String> {
    write_atomic(
        path,
        &serde_json::to_string_pretty(journal).map_err(|e| e.to_string())?,
    )
}

/// What Apply did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchApplyReport {
    pub enabled: Vec<String>,
    pub already_on: Vec<String>,
    pub backup: Option<PathBuf>,
}

/// Writes a backup under a name no earlier backup has: a second Apply in the
/// same second must not replace the first one's original.
pub(super) fn new_backup(folder: &Path, stem: &str, text: &str) -> Result<PathBuf, String> {
    for n in 0..1000 {
        let path = folder.join(format!("{stem}.{n}"));
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
        {
            Ok(mut file) => {
                file.write_all(text.as_bytes())
                    .and_then(|()| file.sync_all())
                    .map_err(|e| e.to_string())?;
                return Ok(path);
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
    }
    Err("no free backup name".into())
}

/// Switches the named patches on for this game. Backs the file up first,
/// journals exactly the lines added, writes atomically, and puts the file
/// back if the journal cannot be saved.
pub fn apply(
    stores: &Pcsx2Stores,
    game_ini: &Path,
    global_ini: Option<&Path>,
    labels: &[String],
) -> Result<PatchApplyReport, String> {
    let original = current_text(game_ini)?;
    let global = global_ini.and_then(|p| current_text(p).ok().flatten());
    let computed = compute(original.as_deref(), global.as_deref(), labels)?;
    if computed.preview.add.is_empty() {
        return Ok(PatchApplyReport {
            enabled: Vec::new(),
            already_on: computed.preview.already_on,
            backup: None,
        });
    }
    let jpath = journal_path(stores);
    let mut journal = load_journal(&jpath)?;
    let backup = match &original {
        Some(text) => {
            fs::create_dir_all(&stores.backups).map_err(|e| e.to_string())?;
            let name = game_ini
                .file_name()
                .and_then(|n| n.to_str())
                .ok_or("bad file name")?;
            Some(new_backup(
                &stores.backups,
                &format!("{name}.patches.{}", now()),
                text,
            )?)
        }
        None => None,
    };
    let written = computed.ini.text();
    write_atomic(game_ini, &written)?;
    journal.entries.push(Record {
        ini_path: game_ini.to_path_buf(),
        created_file: original.is_none(),
        section_created: computed.section_created,
        backup: backup.clone(),
        added: computed.preview.add.clone(),
        written,
        at_unix: now(),
    });
    if journal.entries.len() > MAX_JOURNAL_ENTRIES {
        let drop = journal.entries.len() - MAX_JOURNAL_ENTRIES;
        journal.entries.drain(..drop);
    }
    if let Err(error) = save_journal(&jpath, &journal) {
        match &original {
            Some(text) => {
                let _ = write_atomic(game_ini, text);
            }
            None => {
                let _ = fs::remove_file(game_ini);
            }
        }
        return Err(error);
    }
    Ok(PatchApplyReport {
        enabled: computed.preview.add,
        already_on: computed.preview.already_on,
        backup,
    })
}

/// Whether this game has an Apply that can be undone.
pub fn can_undo(stores: &Pcsx2Stores, game_ini: &Path) -> bool {
    load_journal(&journal_path(stores))
        .map(|j| j.entries.iter().any(|e| e.ini_path == game_ini))
        .unwrap_or(false)
}

/// The settings file Undo should act on for this game: the one in the
/// journal (possibly a different PCSX2 than today's lookup finds), else none.
pub fn undo_target(stores: &Pcsx2Stores, game_ini: &Path) -> Option<PathBuf> {
    let journal = load_journal(&journal_path(stores)).ok()?;
    let name = game_ini.file_name()?;
    journal
        .entries
        .iter()
        .rev()
        .find(|e| e.ini_path == game_ini)
        .or_else(|| {
            journal
                .entries
                .iter()
                .rev()
                .find(|e| e.ini_path.file_name() == Some(name))
        })
        .map(|e| e.ini_path.clone())
}

/// What Undo did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PatchUndoReport {
    pub removed: Vec<String>,
    /// Lines the person had removed themselves since: nothing to do for them.
    pub already_gone: Vec<String>,
    /// The file was put back exactly as it was before Apply.
    pub restored_exactly: bool,
}

/// Undoes the latest Apply for this game. While the file is still exactly as
/// Apply left it, the backed-up original is put back byte for byte; if the
/// person has changed it since, only the lines Apply added are removed.
pub fn undo(stores: &Pcsx2Stores, game_ini: &Path) -> Result<Option<PatchUndoReport>, String> {
    let jpath = journal_path(stores);
    let mut journal = load_journal(&jpath)?;
    let Some(index) = journal.entries.iter().rposition(|e| e.ini_path == game_ini) else {
        return Ok(None);
    };
    let record = journal.entries[index].clone();
    let current = current_text(game_ini)?;
    let mut report = PatchUndoReport {
        removed: Vec::new(),
        already_gone: Vec::new(),
        restored_exactly: false,
    };
    if current.as_deref() == Some(record.written.as_str()) {
        if record.created_file {
            fs::remove_file(game_ini).map_err(|e| e.to_string())?;
        } else {
            let backup = record.backup.as_ref().ok_or("the backup is not recorded")?;
            let original = read_text(backup)?;
            write_atomic(game_ini, &original)?;
        }
        report.removed = record.added.clone();
        report.restored_exactly = true;
    } else {
        let mut ini = IniText::parse(current.as_deref().unwrap_or_default());
        for label in record.added.iter().rev() {
            if ini.pop_value(PATCHES, ENABLE, label)? {
                report.removed.push(label.clone());
            } else {
                report.already_gone.push(label.clone());
            }
        }
        if record.section_created {
            ini.drop_section_if_empty(PATCHES)?;
        }
        if record.created_file && ini.is_effectively_empty() {
            fs::remove_file(game_ini).map_err(|e| e.to_string())?;
        } else if current.is_some() {
            write_atomic(game_ini, &ini.text())?;
        }
    }
    journal.entries.remove(index);
    save_journal(&jpath, &journal)?;
    Ok(Some(report))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDE: &str = "gametitle=Test Game (SLUS-12345) AABBCCDD\n\n[Widescreen 16:9]\ngsaspectratio=16:9\nauthor=someone\ndescription=Widens the view.\npatch=1,EE,00100000,word,3c013f11\n\n[60 FPS]\npatch=1,EE,00100004,word,00000000\n";

    struct Fixture {
        dir: tempfile::TempDir,
        data: PathBuf,
        stores: Pcsx2Stores,
        ini: PathBuf,
    }

    fn fixture(game_ini: Option<&str>) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("pcsx2");
        fs::create_dir_all(data.join("patches")).unwrap();
        fs::create_dir_all(data.join("gamesettings")).unwrap();
        let ini = data.join("gamesettings/SLUS-12345_AABBCCDD.ini");
        if let Some(text) = game_ini {
            fs::write(&ini, text).unwrap();
        }
        let stores = Pcsx2Stores {
            journal: dir.path().join("journal.json"),
            backups: dir.path().join("backups"),
        };
        Fixture {
            dir,
            data,
            stores,
            ini,
        }
    }

    fn zip_with(path: &Path, files: &[(&str, &str)]) {
        let mut writer = zip::ZipWriter::new(fs::File::create(path).unwrap());
        for (name, text) in files {
            writer
                .start_file(*name, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(text.as_bytes()).unwrap();
        }
        writer.finish().unwrap();
    }

    fn labels(names: &[&str]) -> Vec<String> {
        names.iter().map(|n| n.to_string()).collect()
    }

    #[test]
    fn groups_are_read_with_their_descriptions() {
        let entries = parse_pnach_labels(WIDE);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].label, "Widescreen 16:9");
        assert_eq!(entries[0].description.as_deref(), Some("Widens the view."));
        assert_eq!(entries[1].label, "60 FPS");
    }

    #[test]
    fn the_exact_serial_and_checksum_is_found_in_the_bundle_and_nothing_near_it() {
        let f = fixture(None);
        let zip = f.dir.path().join("patches.zip");
        zip_with(
            &zip,
            &[
                ("SLUS-12345_AABBCCDD.pnach", WIDE),
                (
                    "SLUS-12345_11111111.pnach",
                    "[Other Version]\npatch=1,EE,0,word,0\n",
                ),
                (
                    "SLUS-99999_AABBCCDD.pnach",
                    "[Another Game]\npatch=1,EE,0,word,0\n",
                ),
            ],
        );
        let found = find_patches(
            &f.data,
            std::slice::from_ref(&zip),
            "SLUS-12345",
            "aabbccdd",
        );
        assert_eq!(found.confidence, Confidence::Exact);
        assert_eq!(found.entries.len(), 2);
        assert_eq!(found.other_versions, ["11111111"]);

        // Another revision of the same serial is never offered.
        let other = find_patches(&f.data, &[zip], "SLUS-12345", "22222222");
        assert!(other.entries.is_empty());
        assert_eq!(other.other_versions, ["11111111", "AABBCCDD"]);
        let list = enhancement_list(&other, None, None).unwrap();
        assert!(!list.can_apply());
        assert!(list.notes.iter().any(|n| n.contains("other versions")));
    }

    #[test]
    fn a_checksum_only_file_is_a_suggestion_that_cannot_be_applied() {
        let f = fixture(None);
        fs::write(f.data.join("patches/AABBCCDD.pnach"), WIDE).unwrap();
        let found = find_patches(&f.data, &[], "SLUS-12345", "AABBCCDD");
        assert!(matches!(found.confidence, Confidence::Suggestion(_)));
        let list = enhancement_list(&found, None, None).unwrap();
        assert!(!list.can_apply());
    }

    #[test]
    fn loose_files_win_and_states_come_from_the_games_file() {
        let f = fixture(Some(
            "[Patches]\nEnable = Widescreen 16:9\nDisable = 60 FPS\n",
        ));
        fs::write(
            f.data.join("patches/SLUS-12345_AABBCCDD.pnach"),
            "[Widescreen 16:9]\ndescription=Mine.\npatch=1,EE,0,word,0\n",
        )
        .unwrap();
        let zip = f.dir.path().join("patches.zip");
        zip_with(&zip, &[("SLUS-12345_AABBCCDD.pnach", WIDE)]);
        let found = find_patches(&f.data, &[zip], "SLUS-12345", "AABBCCDD");
        assert_eq!(found.entries[0].description.as_deref(), Some("Mine."));
        let text = fs::read_to_string(&f.ini).unwrap();
        let list = enhancement_list(&found, Some(&text), None).unwrap();
        assert_eq!(list.items[0].state, EnhancementState::On);
        assert_eq!(list.items[1].state, EnhancementState::TurnedOffByYou);
        assert!(list.items[1].warning.is_some());
    }

    #[test]
    fn a_forced_picture_shape_is_explained_next_to_a_widescreen_patch() {
        let found = FoundPatches {
            confidence: Confidence::Exact,
            entries: parse_pnach_labels(WIDE),
            source: String::new(),
            other_versions: vec![],
        };
        let global = "[EmuCore/GS]\nAspectRatio = 4:3\n";
        let list = enhancement_list(&found, None, Some(global)).unwrap();
        assert!(list.notes.iter().any(|n| n.contains("4:3")));
        let auto = "[EmuCore/GS]\nAspectRatio = Auto 4:3/3:2\n";
        assert!(
            enhancement_list(&found, None, Some(auto))
                .unwrap()
                .notes
                .is_empty()
        );
    }

    #[test]
    fn apply_adds_one_line_and_undo_restores_the_file_byte_for_byte() {
        let original = "[EmuCore/GS]\nupscale_multiplier = 3\n\n[SPU2/Output]\nBackend = Cubeb\n";
        let f = fixture(Some(original));
        let report = apply(&f.stores, &f.ini, None, &labels(&["Widescreen 16:9"])).unwrap();
        assert_eq!(report.enabled, ["Widescreen 16:9"]);
        let after = fs::read_to_string(&f.ini).unwrap();
        assert!(after.contains("[Patches]\nEnable = Widescreen 16:9\n"));
        assert!(after.starts_with(original.trim_end()));
        assert!(can_undo(&f.stores, &f.ini));

        let undone = undo(&f.stores, &f.ini).unwrap().unwrap();
        assert!(undone.restored_exactly);
        assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
        assert!(!can_undo(&f.stores, &f.ini));
    }

    #[test]
    fn two_applies_in_one_second_undo_back_to_the_true_original() {
        let original = "[EmuCore/GS]\nfxaa = true\n";
        let f = fixture(Some(original));
        apply(&f.stores, &f.ini, None, &labels(&["Widescreen 16:9"])).unwrap();
        apply(&f.stores, &f.ini, None, &labels(&["60 FPS"])).unwrap();
        undo(&f.stores, &f.ini).unwrap().unwrap();
        undo(&f.stores, &f.ini).unwrap().unwrap();
        assert_eq!(fs::read_to_string(&f.ini).unwrap(), original);
    }

    #[test]
    fn a_game_with_no_settings_file_gets_one_and_undo_removes_it() {
        let f = fixture(None);
        apply(&f.stores, &f.ini, None, &labels(&["Widescreen 16:9"])).unwrap();
        assert_eq!(
            fs::read_to_string(&f.ini).unwrap(),
            "[Patches]\nEnable = Widescreen 16:9\n"
        );
        undo(&f.stores, &f.ini).unwrap().unwrap();
        assert!(!f.ini.exists());
    }

    #[test]
    fn several_enable_lines_are_kept_and_globals_are_copied_not_lost() {
        let f = fixture(Some(
            "[Patches]\nEnable = Skip Videos\nEnable = No-Interlacing\n",
        ));
        let report = apply(&f.stores, &f.ini, None, &labels(&["Widescreen 16:9"])).unwrap();
        assert_eq!(report.enabled, ["Widescreen 16:9"]);
        assert_eq!(
            IniText::parse(&fs::read_to_string(&f.ini).unwrap())
                .values(PATCHES, ENABLE)
                .unwrap(),
            ["Skip Videos", "No-Interlacing", "Widescreen 16:9"]
        );

        // A game with no list of its own would hide PCSX2's global one.
        let g = fixture(Some("[EmuCore/GS]\nfxaa = true\n"));
        let global = g.dir.path().join("PCSX2.ini");
        fs::write(&global, "[Patches]\nEnable = Skip Videos\n").unwrap();
        let p = preview(&g.ini, Some(&global), &labels(&["Widescreen 16:9"])).unwrap();
        assert_eq!(p.add, ["Skip Videos", "Widescreen 16:9"]);
        assert_eq!(p.copied_from_global, ["Skip Videos"]);
    }

    #[test]
    fn a_patch_the_person_switched_off_is_never_overridden() {
        let f = fixture(Some("[Patches]\nDisable = Widescreen 16:9\n"));
        let error = apply(&f.stores, &f.ini, None, &labels(&["Widescreen 16:9"])).unwrap_err();
        assert!(error.contains("Disable"));
        assert_eq!(
            fs::read_to_string(&f.ini).unwrap(),
            "[Patches]\nDisable = Widescreen 16:9\n"
        );
    }

    #[test]
    fn undo_after_the_person_edited_the_file_removes_only_the_added_line() {
        let f = fixture(Some("[EmuCore/GS]\nfxaa = true\n"));
        apply(&f.stores, &f.ini, None, &labels(&["Widescreen 16:9"])).unwrap();
        let mut text = fs::read_to_string(&f.ini).unwrap();
        text.push_str("\n[SPU2/Output]\nBackend = Cubeb\n");
        fs::write(&f.ini, &text).unwrap();
        let undone = undo(&f.stores, &f.ini).unwrap().unwrap();
        assert!(!undone.restored_exactly);
        assert_eq!(undone.removed, ["Widescreen 16:9"]);
        let after = fs::read_to_string(&f.ini).unwrap();
        assert!(after.contains("fxaa = true") && after.contains("Backend = Cubeb"));
        assert!(!after.contains("Patches"));
    }

    #[test]
    fn the_flatpak_bundle_and_a_flatpak_launcher_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let launcher = dir.path().join("pcsx2-qt");
        fs::write(
            &launcher,
            "#!/usr/bin/env bash\nexec flatpak run \"net.pcsx2.PCSX2\" \"$@\"\n",
        )
        .unwrap();
        assert!(super::super::launches_flatpak(&launcher));
        let root = dir.path().join("flatpak");
        let zip =
            root.join("app/net.pcsx2.PCSX2/x86_64/stable/abc/files/bin/resources/patches.zip");
        fs::create_dir_all(zip.parent().unwrap()).unwrap();
        fs::write(&zip, b"x").unwrap();
        let active = root.join("app/net.pcsx2.PCSX2/x86_64/stable/active");
        std::os::unix::fs::symlink("abc", &active).unwrap();
        std::os::unix::fs::symlink("x86_64/stable", root.join("app/net.pcsx2.PCSX2/current"))
            .unwrap();
        assert_eq!(bundle_paths(&launcher, &[root]).len(), 1);
    }
}
