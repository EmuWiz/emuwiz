//! Dreamcast: replace one file inside a GDI with a file of exactly the same
//! length, keeping every extent, track and audio byte
//! (`archivefs_core::dreamcast_extent_patch`). This is not DCP Apply, which
//! stays refused until a reviewed package-to-source binding exists.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use archivefs_core::dreamcast_extent_patch::{
    ExtentCoordinates, FileReplacement, VerifiedGdiSource, inspect_gdi_for_extent_patching,
    review_gdi_extent_patch,
};
use eframe::egui;

use super::place::Place;
use super::{Reviewed, file_name, free_destination, shared_for, show_workflow, start_review};

pub(super) fn inspect(
    descriptor: &Path,
    coordinates: ExtentCoordinates,
) -> Result<VerifiedGdiSource, String> {
    inspect_gdi_for_extent_patching(descriptor, coordinates).map_err(|error| {
        format!("This GDI cannot be patched this way: {error}. Nothing was changed.")
    })
}

/// Read-only review of one same-length replacement. The file inside the disc
/// is bound by the bytes seen at inspection, never by its name alone.
pub(super) fn review(
    source: &VerifiedGdiSource,
    inside: &str,
    replacement: &Path,
    home: &Path,
) -> Result<Reviewed, String> {
    let extent = source
        .extents()
        .find(|extent| extent.path == inside)
        .ok_or_else(|| format!("\"{inside}\" is not a file on this disc."))?
        .clone();
    let folder = source
        .descriptor()
        .descriptor_path
        .parent()
        .ok_or("The GDI file has no folder.")?;
    let name = folder
        .file_name()
        .ok_or("This disc's folder has no name.")?;
    let destination = free_destination(home, name)?;
    let plan = review_gdi_extent_patch(
        source,
        source.sha256(),
        &[FileReplacement {
            filesystem_path: extent.path.clone(),
            expected_source_sha256: extent.source_sha256.clone(),
            replacement: replacement.to_owned(),
        }],
        &[],
        &destination,
    )
    .map_err(|error| format!("This replacement cannot be applied: {error}"))?;
    let lines = vec![
        format!(
            "File positions counted from: {}",
            match source.coordinates() {
                ExtentCoordinates::DiscLba => "the start of the disc",
                ExtentCoordinates::TrackRelativeLba => "the start of the data track",
            }
        ),
        format!(
            "Replaces: {} on the disc (track {})",
            extent.path, extent.source_track
        ),
        format!("With: {}", file_name(replacement)),
        format!(
            "{} disc sector(s) change. Every other sector, the audio tracks and the track layout are copied unchanged and verified.",
            plan.changed_sector_count()
        ),
        "The result is a byte-and-layout verified copy, not a verified game identity.".to_string(),
    ];
    let details = vec![
        format!("Replacement file: {}", replacement.display()),
        format!(
            "File on the disc now, SHA-256: {} ({} bytes)",
            extent.source_sha256, extent.byte_length
        ),
        format!("Disc set fingerprint: {}", source.sha256()),
    ];
    Ok(Reviewed {
        lines,
        details,
        destination,
        work: None,
        prepare: Arc::new(move || plan.prepare()),
    })
}

const CONFIRM: &str = "I confirm this replacement file and the new GDI folder shown above";

#[derive(Default)]
pub(super) struct Inputs {
    pub(super) coordinates: Option<ExtentCoordinates>,
    pub(super) source: Option<Arc<VerifiedGdiSource>>,
    pub(super) inspecting: bool,
    pub(super) error: Option<String>,
    pub(super) inside: String,
    pub(super) replacement: String,
    /// Moves whenever the coordinates choice changes or a new read starts.
    pub(super) generation: u64,
}

impl Inputs {
    /// The coordinates choice changed or the disc is being read again: what
    /// was read before, and any read still running, no longer applies.
    pub(super) fn invalidate(&mut self) -> u64 {
        self.generation = self.generation.wrapping_add(1);
        self.source = None;
        self.error = None;
        self.generation
    }

    /// A disc read finished. It is kept only if nothing was invalidated since
    /// it started, so the file list always matches the coordinates on screen.
    pub(super) fn finish_inspect(
        &mut self,
        generation: u64,
        result: Result<VerifiedGdiSource, String>,
    ) {
        if self.generation != generation {
            return;
        }
        self.inspecting = false;
        match result {
            Ok(source) => self.source = Some(Arc::new(source)),
            Err(error) => self.error = Some(error),
        }
    }
}

pub(in crate::gui_v2) fn applies(media: &Path) -> bool {
    media
        .extension()
        .is_some_and(|extension| extension.eq_ignore_ascii_case("gdi"))
}

pub(in crate::gui_v2) fn show(ui: &mut egui::Ui, descriptor: &Path) {
    if !applies(descriptor) {
        return;
    }
    let Some(folder) = descriptor.parent() else {
        return;
    };
    let Some(parent) = folder.parent() else {
        return;
    };
    let shared = shared_for(ui, "gdi", descriptor);
    let inputs_id = egui::Id::new(("optical_patch_apply_gdi_inputs", descriptor));
    let inputs_shared = ui.ctx().data_mut(|data| {
        data.get_temp_mut_or_default::<Arc<Mutex<Inputs>>>(inputs_id)
            .clone()
    });
    ui.separator();
    egui::CollapsingHeader::new("Replace a file inside this GDI (new copy)")
        .id_salt(("optical_patch_apply_gdi", descriptor))
        .show(ui, |ui| {
            let mut inputs = inputs_shared.lock().unwrap();
            let place = Place {
                system: Some("Dreamcast"),
                chosen: super::place::chosen(ui.ctx()),
                beside: parent.to_owned(),
                bound: descriptor.to_owned(),
            };
            if super::place::show(ui, &place) {
                shared.lock().unwrap().clear_review();
            }
            ui.label(
                "Swap one file on the disc for a file of exactly the same length, for example a \
                 translated or fixed game file. EmuWiz writes a new GDI folder \
                 and patches only that copy. This disc is never changed. DCP packages are not \
                 applied here.",
            );
            let before = inputs.coordinates;
            ui.horizontal_wrapped(|ui| {
                ui.label("File positions on this disc are");
                ui.radio_value(
                    &mut inputs.coordinates,
                    Some(ExtentCoordinates::DiscLba),
                    "counted from the start of the disc (usual for GD-ROM dumps)",
                );
                ui.radio_value(
                    &mut inputs.coordinates,
                    Some(ExtentCoordinates::TrackRelativeLba),
                    "counted from the start of the data track",
                );
            });
            if inputs.coordinates != before {
                // A read still running was for the other choice: its result
                // is dropped, and the disc can be read again straight away.
                inputs.invalidate();
                inputs.inspecting = false;
                shared.lock().unwrap().clear_review();
            }
            let busy = shared.lock().unwrap().busy || inputs.inspecting;
            if ui
                .add_enabled(
                    !busy && inputs.coordinates.is_some(),
                    egui::Button::new("Read the files on this disc"),
                )
                .on_disabled_hover_text("Choose how file positions are counted first. EmuWiz checks the choice against the disc and refuses a wrong one.")
                .clicked()
                && let Some(coordinates) = inputs.coordinates
            {
                inputs.inspecting = true;
                let generation = inputs.invalidate();
                shared.lock().unwrap().clear_review();
                let (state, path, ctx) =
                    (inputs_shared.clone(), descriptor.to_owned(), ui.ctx().clone());
                crate::gui_v2::backend::spawn_worker(move || {
                    let result = inspect(&path, coordinates);
                    state.lock().unwrap().finish_inspect(generation, result);
                    ctx.request_repaint();
                });
            }
            if inputs.inspecting {
                ui.horizontal(|ui| {
                    ui.spinner();
                    ui.label("Reading and hashing the whole disc…");
                });
            }
            if let Some(error) = &inputs.error {
                ui.colored_label(ui.visuals().warn_fg_color, error);
            }
            let Some(source) = inputs.source.clone() else {
                drop(inputs);
                show_workflow(ui, &shared, CONFIRM, &place);
                return;
            };
            let mut changed = false;
            let current = inputs.inside.clone();
            egui::ComboBox::from_id_salt(("optical_patch_apply_gdi_file", descriptor))
                .selected_text(if current.is_empty() {
                    "Choose the file on the disc"
                } else {
                    current.as_str()
                })
                .show_ui(ui, |ui| {
                    for extent in source.extents() {
                        changed |= ui
                            .selectable_value(
                                &mut inputs.inside,
                                extent.path.clone(),
                                format!("{} ({} bytes)", extent.path, extent.byte_length),
                            )
                            .changed();
                    }
                });
            ui.horizontal_wrapped(|ui| {
                ui.label("Replacement file");
                changed |= ui.text_edit_singleline(&mut inputs.replacement).changed();
                let pick_clicked = ui.button("Choose…").clicked();
if let Some(path) = crate::ui::picker::Dialog::new().of((descriptor, &inputs.inside)).pick_file_if(ui.ctx(), pick_clicked)
                {
                    inputs.replacement = path.display().to_string();
                    changed = true;
                }
            });
            if changed {
                shared.lock().unwrap().clear_review();
            }
            let replacement = inputs.replacement.trim().to_string();
            if ui
                .add_enabled(
                    !busy && !inputs.inside.is_empty() && !replacement.is_empty(),
                    egui::Button::new("Preview replacement"),
                )
                .clicked()
            {
                let inside = inputs.inside.clone();
                let place = place.clone();
                let files = vec![descriptor.to_owned(), PathBuf::from(&replacement)];
                start_review(&shared, ui.ctx(), files, move |_| {
                    let home = place.prepare()?;
                    let mut reviewed =
                        review(&source, &inside, &PathBuf::from(replacement), &home)?;
                    reviewed.lines.extend(place.preview_note(&home));
                    Ok(reviewed)
                });
            }
            drop(inputs);
            show_workflow(ui, &shared, CONFIRM, &place);
        });
}
