//! Saturn: one IPS/BPS/UPS/PPF3 patch on the data-track file of a complete
//! CUE set (`archivefs_core::saturn_patch_apply`).

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use archivefs_core::saturn_disc_manifest::{
    SaturnDiscManifest, SaturnTrackType, inspect_saturn_disc,
};
use archivefs_core::saturn_patch_apply::{SaturnPatchBinding, review_saturn_patch};
use archivefs_core::saturn_patch_readiness::SaturnPatchTarget;
use archivefs_core::standalone_patch::{StandalonePatchFormat, inspect_standalone_patch};
use eframe::egui;

use super::{Reviewed, shared_for, show_workflow, sibling_destination, start_review};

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

fn native_disc_number(manifest: &SaturnDiscManifest) -> Option<u32> {
    manifest
        .system_id
        .as_ref()?
        .fact
        .device_info
        .strip_prefix("CD-")?
        .split_once('/')?
        .0
        .parse()
        .ok()
}

/// Read-only review. `declared_disc` is the disc number the person says the
/// patch was made for; it is never inferred from a filename.
pub(super) fn review(cue: &Path, patch: &Path, declared_disc: u32) -> Result<Reviewed, String> {
    let manifest =
        inspect_saturn_disc(cue).map_err(|error| format!("Disc check failed: {error}"))?;
    let folder = cue.parent().ok_or("The CUE file has no folder.")?;
    require_own_folder(folder, &manifest)?;
    let native = native_disc_number(&manifest)
        .ok_or("This disc's own header does not say which disc number it is, so a patch cannot be matched to it.")?;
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
    let destination = sibling_destination(folder)?;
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
    let plan = review_saturn_patch(patch, &destination, &binding)
        .map_err(|error| format!("This patch cannot be applied to this disc: {error}"))?;
    let copy_mib = plan.max_total_bytes() >> 20;
    let mut lines = vec![
        format!(
            "Patch declared for disc {declared_disc}; this is disc {native} by its own header."
        ),
        format!(
            "Needs about {} MiB free beside the disc for the copy, and about {} MiB of memory while the track file is patched.",
            copy_mib.max(1),
            (component.size_bytes.saturating_mul(2) >> 20).max(1)
        ),
        format!(
            "Patch: {} ({:?}, {} bytes)",
            patch.display(),
            inspection.format,
            inspection.patch_size
        ),
        format!("Patch SHA-256: {}", inspection.patch_sha256),
        format!(
            "Changes only: track {:02} file {} ({} bytes, same length afterwards)",
            track.number,
            component
                .path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy(),
            component.size_bytes
        ),
        format!("Track file SHA-256 now: {}", component.sha256),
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
    Ok(Reviewed {
        lines,
        destination,
        prepare: Arc::new(move || plan.prepare()),
    })
}

#[derive(Default)]
struct Inputs {
    patch: String,
    disc: String,
}

pub(in crate::gui_v2) fn show(ui: &mut egui::Ui, cue: &Path) {
    let Some(folder) = cue.parent() else { return };
    let Some(parent) = folder.parent() else {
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
        "For IPS, BPS, UPS and PPF3 patches that change this disc's data track file. EmuWiz \
         copies the whole disc folder to a new folder beside it and patches only the copy. \
         This disc is never changed. SSP packages are not supported.",
    );
    let mut changed = false;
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
        ui.label("The patch was made for disc number");
        changed |= ui
            .add(egui::TextEdit::singleline(&mut inputs.disc).desired_width(40.0))
            .changed();
    });
    if changed {
        shared.lock().unwrap().clear_review();
    }
    let disc = inputs.disc.trim().parse::<u32>().ok().filter(|n| *n > 0);
    let patch = inputs.patch.trim();
    let busy = shared.lock().unwrap().busy;
    if ui
        .add_enabled(
            !busy && !patch.is_empty() && disc.is_some(),
            egui::Button::new("Preview patch"),
        )
        .on_disabled_hover_text("Choose the patch and say which disc number it was made for.")
        .clicked()
        && let Some(disc) = disc
    {
        let (cue, patch) = (cue.to_owned(), PathBuf::from(patch));
        start_review(&shared, ui.ctx(), move || review(&cue, &patch, disc));
    }
    show_workflow(
        ui,
        &shared,
        "I confirm this patch was made for this exact disc and I want the new folder shown above",
        parent,
        folder,
    );
}
