//! Saturn: one IPS/BPS/UPS/PPF3 patch on the data-track file of a complete
//! CUE set (`archivefs_core::saturn_patch_apply`).

use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};

use archivefs_core::saturn_disc_manifest::{
    SaturnDiscManifest, SaturnTrackType, inspect_saturn_disc,
};
use archivefs_core::saturn_patch_apply::{SaturnPatchBinding, review_saturn_patch_unless};
use archivefs_core::saturn_patch_readiness::SaturnPatchTarget;
use archivefs_core::saturn_zip_disc::UnpackedSaturnZip;
use archivefs_core::standalone_patch::{StandalonePatchFormat, inspect_standalone_patch};
use eframe::egui;

use super::place::Place;
use super::{Reviewed, file_name, free_destination, shared_for, show_workflow, start_review};

/// Unrelated files Core would copy along with the disc. A small sidecar
/// (notes, a playlist, artwork) is fine; another game is not.
const MAX_UNRELATED_BYTES: u64 = 16 * 1024 * 1024;
const OTHER_DISC_EXTENSIONS: &[&str] = &["cue", "gdi", "chd", "ccd", "mds", "iso", "m3u"];

/// Core patches a copy of the CUE's whole folder. Refuse a shared folder, so
/// a patched "copy of this disc" never contains other games.
fn require_own_folder(folder: &Path, manifest: &SaturnDiscManifest) -> Result<(), String> {
    let own = |path: &Path| {
        path == manifest.source_descriptor
            || manifest
                .components
                .iter()
                .any(|component| component.path == path)
    };
    let mut unrelated = 0u64;
    let mut pending = vec![folder.to_path_buf()];
    let mut seen = 0usize;
    while let Some(directory) = pending.pop() {
        for entry in std::fs::read_dir(&directory).map_err(|error| error.to_string())? {
            let path = entry.map_err(|error| error.to_string())?.path();
            seen += 1;
            if seen > 16_384 {
                return Err("This disc's folder holds too many files to copy safely.".into());
            }
            let meta = std::fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
            if meta.is_dir() {
                pending.push(path);
                continue;
            }
            if own(&path) {
                continue;
            }
            let other_disc = path.extension().is_some_and(|extension| {
                OTHER_DISC_EXTENSIONS
                    .iter()
                    .any(|known| extension.eq_ignore_ascii_case(known))
            });
            unrelated = unrelated.saturating_add(meta.len());
            if other_disc || unrelated > MAX_UNRELATED_BYTES {
                return Err(format!(
                    "This disc shares its folder with other files (for example \"{}\"). EmuWiz \
                     patches a copy of the disc's whole folder, so move this disc's .cue and its \
                     track files into a folder of their own first. Nothing was changed.",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ));
            }
        }
    }
    Ok(())
}

/// This disc's number and how many discs the game has, from its own header.
fn native_disc_number(manifest: &SaturnDiscManifest) -> Option<(u32, u32)> {
    let (disc, of) = manifest
        .system_id
        .as_ref()?
        .fact
        .device_info
        .strip_prefix("CD-")?
        .split_once('/')?;
    Some((disc.trim().parse().ok()?, of.trim().parse().ok()?))
}

fn is_zip(source: &Path) -> bool {
    source
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}

/// The library folder that receives the copy, and the path Core's undo
/// record names for this disc: the ZIP itself, or the CUE's own folder.
fn places(source: &Path) -> Option<(&Path, &Path)> {
    let bound = if is_zip(source) {
        source
    } else {
        source.parent()?
    };
    Some((bound.parent()?, bound))
}

/// Review of a patch for a disc kept as a CUE set or inside a ZIP. The disc is
/// only read; a ZIP is unpacked into a private working folder that lives as
/// long as the review. `declared_disc` is the disc number the person says the
/// patch was made for; it may be left out only when the game has one disc, and
/// is never inferred from a filename.
pub(super) fn review(
    source: &Path,
    patch: &Path,
    declared_disc: Option<u32>,
    home: &Path,
    cancel: &AtomicBool,
) -> Result<Reviewed, String> {
    let unpacked = if is_zip(source) {
        Some(
            UnpackedSaturnZip::unpack(source, home, cancel)
                .map_err(|error| format!("{error}. Nothing was changed."))?,
        )
    } else {
        None
    };
    let cue = unpacked.as_ref().map_or(source, UnpackedSaturnZip::cue);
    let manifest =
        inspect_saturn_disc(cue).map_err(|error| format!("Disc check failed: {error}"))?;
    let folder = cue.parent().ok_or("The CUE file has no folder.")?;
    require_own_folder(folder, &manifest)?;
    let (native, discs) = native_disc_number(&manifest)
        .ok_or("This disc's own header does not say which disc number it is, so a patch cannot be matched to it.")?;
    let declared_disc = match declared_disc {
        Some(disc) => disc,
        None if (native, discs) == (1, 1) => native,
        None => {
            return Err(format!(
                "This game has {discs} discs and this is disc {native}. Enter the number of the \
                 disc the patch was made for, then check again. Nothing was changed."
            ));
        }
    };
    if declared_disc != native {
        return Err(format!(
            "This is disc {native} by its own header, but you said the patch is for disc \
             {declared_disc}. Choose the matching disc. Nothing was changed."
        ));
    }
    let data: Vec<_> = manifest
        .tracks
        .iter()
        .filter(|track| track.track_type == SaturnTrackType::Data)
        .collect();
    let [track] = data.as_slice() else {
        return Err(format!(
            "This disc has {} data tracks. EmuWiz only patches a disc with exactly one, because \
             the patch does not say which track it is for.",
            data.len()
        ));
    };
    let component = manifest
        .components
        .iter()
        .find(|component| component.path == track.source_file)
        .ok_or("The data track's file is missing from the disc check.")?;
    let inspection = inspect_standalone_patch(patch).map_err(|error| error.to_string())?;
    let destination = match &unpacked {
        Some(zip) => zip.zip().file_stem(),
        None => folder.file_name(),
    };
    let destination = free_destination(home, destination.ok_or("This disc has no name.")?)?;
    let binding = SaturnPatchBinding {
        target: SaturnPatchTarget::ComponentBin {
            component: component.path.clone(),
            sha256: component.sha256.clone(),
        },
        patch_sha256: inspection.patch_sha256.clone(),
        track_number: track.number,
        disc_ordinal: native,
        patch_disc_ordinal: declared_disc,
        manifest: manifest.clone(),
    };
    let plan = review_saturn_patch_unless(cancel, patch, &destination, &binding, unpacked.as_ref())
        .map_err(|error| format!("This patch cannot be applied to this disc: {error}"))?;
    let copy_mib = plan.max_total_bytes() >> 20;
    let mut lines = vec![
        format!(
            "Patch declared for disc {declared_disc}; this is disc {native} by its own header."
        ),
        format!(
            "Needs about {} MiB free space for the copy, and about {} MiB of memory while the track file is patched.",
            copy_mib.max(1),
            (component.size_bytes.saturating_mul(2) >> 20).max(1)
        ),
        format!("Patch: {}", file_name(patch)),
        format!(
            "Changes only: track {:02}, file {} (same length afterwards)",
            track.number,
            component
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        ),
        "Audio tracks, the CUE sheet and the track layout are copied unchanged and verified."
            .to_string(),
    ];
    lines.push(match inspection.format {
        StandalonePatchFormat::Bps | StandalonePatchFormat::Ups => {
            "This patch carries a checksum of the file it was made for; Core checked it against this track file.".to_string()
        }
        StandalonePatchFormat::Ppf
            if inspection
                .warnings
                .iter()
                .any(|warning| warning.contains("carries a 1024-byte check")) =>
        {
            "This patch carries a 1024-byte check of one part of the image it was made for; Core compared it with this track file. It is not a checksum of the whole disc: confirm below that this is the disc the patch was made for.".to_string()
        }
        _ => "This patch format carries no checksum of the file it was made for. EmuWiz cannot prove it was made for this exact disc: your confirmation below is the only check, and the result is not a verified game.".to_string(),
    });
    let details = vec![
        format!(
            "Patch file: {} ({:?}, {} bytes)",
            patch.display(),
            inspection.format,
            inspection.patch_size
        ),
        format!("Patch SHA-256: {}", inspection.patch_sha256),
        format!(
            "Track file SHA-256 now: {} ({} bytes)",
            component.sha256, component.size_bytes
        ),
    ];
    let work = unpacked.as_ref().map(|zip| zip.work_folder().to_owned());
    let prepare: super::Prepare = match unpacked {
        None => Arc::new(move || plan.prepare()),
        // Used once: the working folder is removed as soon as the copy is
        // built, or when the review is dropped.
        Some(zip) => {
            let held = Mutex::new(Some((plan, zip)));
            Arc::new(move || {
                let (plan, _zip) = held.lock().unwrap().take().ok_or_else(|| {
                    std::io::Error::other("this check was already used; check the patch again")
                })?;
                plan.prepare()
            })
        }
    };
    Ok(Reviewed {
        lines,
        details,
        destination,
        work,
        prepare,
    })
}

#[derive(Default)]
struct Inputs {
    patch: String,
    disc: String,
}

/// Whether this stored form can be patched: a CUE set or a ZIP holding one.
pub(in crate::gui_v2) fn applies(source: &Path) -> bool {
    is_zip(source)
        || source
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("cue"))
}

pub(in crate::gui_v2) fn show(ui: &mut egui::Ui, cue: &Path) {
    let Some((parent, bound)) = places(cue) else {
        return;
    };
    let shared = shared_for(ui, "saturn", cue);
    let inputs_id = egui::Id::new(("optical_patch_apply_saturn_inputs", cue));
    let inputs = ui.ctx().data_mut(|data| {
        data.get_temp_mut_or_default::<Arc<Mutex<Inputs>>>(inputs_id)
            .clone()
    });
    let mut inputs = inputs.lock().unwrap();
    ui.separator();
    ui.strong("Apply a patch to a new copy");
    ui.label(
        "Choose a translation or fix for this game (an IPS, BPS, UPS or PPF file). EmuWiz makes \
         a separate patched copy. Your original is never changed.",
    );
    let place = Place {
        system: Some("Saturn"),
        chosen: super::place::chosen(ui.ctx()),
        beside: parent.to_owned(),
        bound: bound.to_owned(),
    };
    let mut changed = super::place::show(ui, &place);
    ui.horizontal_wrapped(|ui| {
        ui.label("Patch file");
        changed |= ui.text_edit_singleline(&mut inputs.patch).changed();
        let pick_clicked = ui.button("Choose…").clicked();
        if let Some(path) = crate::ui::picker::Dialog::new()
            .of(cue)
            .add_filter("Patch", &["ips", "bps", "ups", "ppf"])
            .pick_file_if(ui.ctx(), pick_clicked)
        {
            inputs.patch = path.display().to_string();
            changed = true;
        }
    });
    ui.horizontal_wrapped(|ui| {
        ui.label("Disc number the patch was made for (only for games with several discs)");
        changed |= ui
            .add(egui::TextEdit::singleline(&mut inputs.disc).desired_width(40.0))
            .changed();
    });
    if changed {
        shared.lock().unwrap().clear_review();
    }
    let typed = inputs.disc.trim();
    let disc = typed.parse::<u32>().ok().filter(|n| *n > 0);
    let patch = inputs.patch.trim();
    let busy = shared.lock().unwrap().busy;
    if ui
        .add_enabled(
            !busy && !patch.is_empty() && (typed.is_empty() || disc.is_some()),
            egui::Button::new("Check this patch"),
        )
        .on_disabled_hover_text(
            "Choose a patch file first. The disc number can be left empty or must be a number.",
        )
        .clicked()
    {
        let (cue, patch, place) = (cue.to_owned(), PathBuf::from(patch), place.clone());
        let files = vec![cue.clone(), patch.clone()];
        start_review(&shared, ui.ctx(), files, move |cancel| {
            let home = place.prepare()?;
            let mut reviewed = review(&cue, &patch, disc, &home, cancel)?;
            reviewed.lines.extend(place.preview_note(&home));
            Ok(reviewed)
        });
    }
    show_workflow(
        ui,
        &shared,
        "I confirm this patch was made for this exact disc and I want the new folder shown above",
        &place,
    );
}
