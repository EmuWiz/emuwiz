//! A loose disc sheet (CUE or GDI) as one library entry, per disc system.
//!
//! The sheet is the entry and its tracks are companions, never games of their
//! own. The folder names the system; the sheet and every file it needs must
//! pass the strict parsers the launchers already use: each reference beside
//! the sheet, present, a regular file, whole sectors, and named by no other
//! sheet. Nothing is modified and no track content is read.
use super::gdi::{GdiError, GdiTrackType, parse_gdi_descriptor};
use super::ps1_cue_disc::{
    DiscLayout, Ps1CueRefusal, inspect_cue_layout, is_gdi, reject_shared_companions, sheets_naming,
};
use std::path::{Path, PathBuf};

/// The layout of `platform`'s discs, when loose CUE sheets of it are listed.
fn cue_layout(platform: &str) -> Option<DiscLayout> {
    match platform {
        "PSX" => Some(DiscLayout::PlayStation),
        "Saturn" | "Sega CD" => Some(DiscLayout::DataFirst),
        "PC Engine CD" => Some(DiscLayout::AnyData),
        "Dreamcast" => Some(DiscLayout::GdRom),
        _ => None,
    }
}

/// Whether `platform` lists loose sheets with this (lowercase) extension.
pub(crate) fn lists_sheet(platform: &str, extension: &str) -> bool {
    match extension {
        "cue" => cue_layout(platform).is_some(),
        "gdi" => platform == "Dreamcast",
        _ => false,
    }
}

/// The disc system the nearest named folder above `path` says, for callers
/// that have no library root at hand.
pub(crate) fn platform_above(path: &Path) -> Option<&'static str> {
    let folders: Vec<String> = path
        .parent()?
        .components()
        .rev()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    crate::platform::detect::nearest_platform_folder(&folders).map(|(platform, _)| platform.id)
}

/// The files the sheet at `path` needs, in order, or why it is not one whole
/// disc of `platform`.
pub(crate) fn inspect_disc_sheet(
    path: &Path,
    platform: &str,
) -> Result<Vec<PathBuf>, Ps1CueRefusal> {
    if is_gdi(path) {
        return inspect_gdi(path);
    }
    // A folder that names no listed system keeps the strictest rule.
    let layout = cue_layout(platform).unwrap_or(DiscLayout::PlayStation);
    let files = inspect_cue_layout(path, layout)?.companions;
    if layout == DiscLayout::GdRom {
        gd_rom_areas(path)?;
    }
    Ok(files)
}

/// Why a sheet that may be listed must not be handed to an emulator yet.
/// Flycast's readiness check proves a GDI's tracks, not a CUE's, so a
/// Dreamcast CUE is listed and checked but not offered for Play. The folder
/// or the sheet's own GD-ROM areas say so, wherever the sheet is kept. Asked
/// on every redraw, so a sheet is read again only when it changed.
pub(crate) fn launch_withheld(path: &Path) -> Option<&'static str> {
    (!is_gdi(path) && (platform_above(path) == Some("Dreamcast") || states_gd_rom_areas(path)))
        .then_some(CUE_WITHHELD)
}

fn states_gd_rom_areas(path: &Path) -> bool {
    use crate::identity_source::hashing::FileFingerprint;
    type Answers = std::collections::HashMap<PathBuf, (FileFingerprint, bool)>;
    thread_local! {
        static ANSWERS: std::cell::RefCell<Answers> = std::cell::RefCell::new(Answers::new());
    }
    if !std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() <= 1 << 20) {
        return false;
    }
    let Some(seen) = FileFingerprint::observe(path) else {
        return false;
    };
    let known = ANSWERS.with(|answers| {
        answers
            .borrow()
            .get(path)
            .filter(|(then, _)| *then == seen)
            .map(|(_, answer)| *answer)
    });
    known.unwrap_or_else(|| {
        let answer = gd_rom_areas(path).is_ok();
        if FileFingerprint::observe(path).as_ref() == Some(&seen) {
            ANSWERS.with(|answers| {
                let mut answers = answers.borrow_mut();
                if answers.len() >= 256 {
                    answers.clear();
                }
                answers.insert(path.to_path_buf(), (seen, answer));
            });
        }
        answer
    })
}

pub(crate) const CUE_WITHHELD: &str = "Dreamcast CUE discs can be listed and checked but not played yet: \
     Flycast's track check covers GDI only";

/// Why a loose sheet must not be started as a disc of `platform`, checked
/// again as Play begins and whatever folder the sheet is in. Sheets EmuWiz
/// prepared, or opened in its own private archive mount, have checks of their
/// own; PlayStation sheets are started by DuckStation's route only.
pub(crate) fn launch_refusal(path: &Path, platform: &str) -> Option<String> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    if platform == "PSX"
        || !lists_sheet(platform, &extension)
        || crate::recovery::prepared_media::is_prepared_launch(path)
        || in_private_mount(path)
    {
        return None;
    }
    if platform == "Dreamcast" && extension == "cue" {
        return Some(CUE_WITHHELD.into());
    }
    inspect_disc_sheet(path, platform)
        .err()
        .map(|why| format!("the disc cannot be launched: {why}"))
}

/// Whether `path` lies in a mount Play made for a game inside an archive. A
/// library that is itself on FUSE is not one.
fn in_private_mount(path: &Path) -> bool {
    let Ok(real) = std::fs::canonicalize(path) else {
        return false;
    };
    std::fs::canonicalize(crate::archive_mount_stage::mount_base())
        .is_ok_and(|base| real.starts_with(base))
        && real.parent().is_some_and(|folder| {
            crate::transform::fscompat::inspect(folder)
                .is_ok_and(|facts| facts.fstype.starts_with("fuse"))
        })
}

/// A GD-ROM's two areas, which a CUE states only in comments: tracks 1 and 2
/// in the single-density area, every later track in the high-density area.
/// Without them the sheet could be a CD-R copy, which is laid out differently.
fn gd_rom_areas(path: &Path) -> Result<(), Ps1CueRefusal> {
    let text = std::fs::read_to_string(path)
        .map_err(|error| Ps1CueRefusal::Malformed(error.to_string()))?;
    let mut tracks = [0u32; 2];
    let mut marks = [0u32; 2];
    let mut high = false;
    let mut misplaced = false;
    for line in text.lines().map(str::trim) {
        match line {
            "REM SINGLE-DENSITY AREA" => {
                marks[0] += 1;
                misplaced |= high || tracks != [0, 0];
            }
            "REM HIGH-DENSITY AREA" => {
                marks[1] += 1;
                high = true;
            }
            _ if line.starts_with("REM SESSION") => misplaced = true,
            _ if line
                .get(..6)
                .is_some_and(|h| h.eq_ignore_ascii_case("TRACK ")) =>
            {
                tracks[usize::from(high)] += 1;
            }
            _ => {}
        }
    }
    if marks != [1, 1] || misplaced || tracks[0] != 2 || tracks[1] == 0 {
        return Err(Ps1CueRefusal::UnsupportedLayout(
            "it does not mark a Dreamcast GD-ROM's single- and high-density areas, so it may be \
             another kind of disc"
                .into(),
        ));
    }
    Ok(())
}

/// Whether a scan must not add `path` as a new entry, because a sheet beside
/// it already is (`listed`) or will be the entry for the same files. An entry
/// the library has is never dropped for a twin: both then stay.
///
/// - An ISO named by a sheet in the library is that disc's track, even while
///   the disc is incomplete.
/// - The same Dreamcast tracks kept as GDI and CUE are one game: whichever is
///   in the library, or the GDI, which states where every track lies.
///
/// `listed` answers for a path that has a row: whether the row is present.
pub(crate) fn twin_of_listed(
    path: &Path,
    platform: &str,
    listed: &dyn Fn(&Path) -> Option<bool>,
) -> bool {
    let is = |kind: &str| {
        path.extension()
            .is_some_and(|e| e.eq_ignore_ascii_case(kind))
    };
    if listed(path).is_some() {
        return false;
    }
    if is("iso") {
        let lists = |kind: &str| lists_sheet(platform, kind);
        return (lists("cue") || lists("gdi"))
            && sheets_naming(path).iter().any(|sheet| {
                lists(if is_gdi(sheet) { "gdi" } else { "cue" }) && listed(sheet) == Some(true)
            });
    }
    if platform != "Dreamcast" || !(is("cue") || is_gdi(path)) {
        return false;
    }
    let Ok(files) = inspect_disc_sheet(path, platform) else {
        return false;
    };
    files.first().is_some_and(|first| {
        sheets_naming(first).iter().any(|other| {
            is_gdi(other) != is_gdi(path)
                && (is_gdi(other) || listed(other).is_some())
                && inspect_disc_sheet(other, platform).is_ok_and(|named| named == files)
        })
    })
}

/// Whether `path` is a track of a sheet beside it that `platform` lists as a
/// whole disc. A sheet that is not accepted claims nothing: hiding a file for
/// it would hide the game altogether.
pub(crate) fn is_listed_discs_track(path: &Path, platform: &str) -> bool {
    sheets_naming(path).into_iter().any(|sheet| {
        sheet
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| lists_sheet(platform, &e.to_ascii_lowercase()))
            && inspect_disc_sheet(&sheet, platform)
                .is_ok_and(|files| files.iter().any(|file| file == path))
    })
}

/// As [`inspect_disc_sheet`], for the system the folders above say.
pub fn inspect_listed_sheet(path: &Path) -> Result<Vec<PathBuf>, Ps1CueRefusal> {
    inspect_disc_sheet(path, platform_above(path).unwrap_or("PSX"))
}

/// Whether the folders above say this sheet is a PlayStation disc's (or say
/// nothing), which only DuckStation's own route launches.
pub(crate) fn play_station_rules(path: &Path) -> bool {
    !is_gdi(path)
        && platform_above(path)
            .and_then(cue_layout)
            .unwrap_or(DiscLayout::PlayStation)
            == DiscLayout::PlayStation
}

/// A GD-ROM as its GDI states it: tracks numbered in order, data then audio in
/// the single-density area, data at exactly the start of the high-density
/// area, then audio or data (a game with CD audio often ends in a second data
/// track). Each track is a whole file, and none runs into the next.
fn gdi_layout(tracks: &[super::gdi::GdiTrack]) -> Result<(), Ps1CueRefusal> {
    let refuse = |why: String| Err(Ps1CueRefusal::UnsupportedLayout(why));
    if tracks.len() < 3 {
        return refuse("a Dreamcast GD-ROM has at least three tracks".into());
    }
    for (index, track) in tracks.iter().enumerate() {
        let number = track.number;
        let frames = track.source_length_bytes / u64::from(track.sector_size.bytes());
        let in_place = match index {
            0 => track.track_type == GdiTrackType::Data && track.start_lba == 0,
            1 => track.track_type == GdiTrackType::Audio,
            2 => {
                track.track_type == GdiTrackType::Data
                    && track.start_lba == crate::chd_identity::GDROM_HIGH_DENSITY_START_FRAME
            }
            _ => true,
        };
        if number as usize != index + 1 || !in_place || track.file_offset != 0 {
            return refuse(format!(
                "track {number} is not where a Dreamcast GD-ROM keeps that kind of track"
            ));
        }
        if tracks
            .get(index + 1)
            .is_some_and(|next| u64::from(track.start_lba) + frames > u64::from(next.start_lba))
        {
            return refuse(format!("track {number} overlaps the next track"));
        }
    }
    Ok(())
}

fn inspect_gdi(path: &Path) -> Result<Vec<PathBuf>, Ps1CueRefusal> {
    match std::fs::symlink_metadata(path) {
        Ok(m) if m.is_file() => {}
        _ => {
            return Err(Ps1CueRefusal::Malformed(
                "the sheet is not a regular file".into(),
            ));
        }
    }
    let refuse = |e: GdiError| Ps1CueRefusal::Malformed(e.to_string());
    let disc = parse_gdi_descriptor(path).map_err(refuse)?;
    gdi_layout(&disc.tracks)?;
    let parent = path.parent().unwrap_or(Path::new(""));
    let mut files: Vec<PathBuf> = Vec::new();
    for track in &disc.tracks {
        let file = parent.join(&track.source_filename);
        if file.parent() != Some(parent) {
            return Err(Ps1CueRefusal::UnsafeCompanion(format!(
                "{} is not in the sheet's own folder",
                file.display()
            )));
        }
        if !std::fs::symlink_metadata(&file).is_ok_and(|m| m.is_file())
            || std::fs::canonicalize(&file).ok().as_deref() != Some(track.source_path.as_path())
        {
            return Err(Ps1CueRefusal::UnsafeCompanion(format!(
                "{} is not a regular file of its own",
                file.display()
            )));
        }
        let sector = u64::from(track.sector_size.bytes());
        if track.source_length_bytes == 0 || !track.source_length_bytes.is_multiple_of(sector) {
            return Err(Ps1CueRefusal::UnsupportedLayout(format!(
                "track {} is truncated or empty",
                track.number
            )));
        }
        if files.contains(&file) {
            return Err(Ps1CueRefusal::SharedCompanion(file));
        }
        files.push(file);
    }
    reject_shared_companions(path, &files)?;
    Ok(files)
}
