//! Background form of the TOSEC pack import and staging.
//!
//! Unpacking a pack ZIP, listing and hashing thousands of catalogue files, and
//! staging the selected ones are all slow disk work. They run on one worker
//! thread; the window only starts the job and later applies its result, so a
//! multi-gigabyte pack never freezes the page. Nothing here reads or changes a
//! game file; the staged snapshot still needs an explicit activation.
use super::*;
use archivefs_core::dat::tosec_release_pack as tosec;

/// What a finished unpack + inventory hands back to the window thread.
pub(super) struct Prepared {
    extracted: Option<PathBuf>,
    inventory: tosec::TosecPackInventory,
    owned: BTreeSet<String>,
}

type Staged = Result<(TosecManagedCandidate, tosec::TosecSnapshotPreview), String>;

pub(super) enum TosecJobResult {
    Prepared(Result<Prepared, String>),
    Staged { from_import: bool, result: Staged },
}

pub(super) struct RunningTosecJob {
    pub(super) detail: String,
    messages: Receiver<TosecJobResult>,
}

/// Unpacks (for a ZIP), lists and checks a pack. Removes what it unpacked
/// when it fails, so a retry is not refused as "already imported".
fn prepare_pack(
    source: PathBuf,
    unpack_into: Option<PathBuf>,
    database_path: Option<PathBuf>,
) -> Result<Prepared, String> {
    let (root, extracted) = match unpack_into {
        Some(parent) => {
            let root = tosec::suggest::extract_pack_zip(&source, &parent)
                .map_err(|error| error.to_string())?;
            (root.clone(), Some(root))
        }
        None => (source, None),
    };
    let fail = |message: String, extracted: &Option<PathBuf>| {
        if let Some(folder) = extracted {
            let _ = std::fs::remove_dir_all(folder);
        }
        Err(message)
    };
    let inventory = match tosec::inventory_release_pack(&root) {
        Ok(inventory) => inventory,
        Err(error) => return fail(error.to_string(), &extracted),
    };
    let owned = super::update_all::owned_platforms(database_path.as_deref());
    Ok(Prepared {
        extracted,
        inventory,
        owned,
    })
}

impl DatSourcesPage {
    /// Starts a one-step pack import (a ZIP or an extracted folder) off the
    /// window thread.
    pub(super) fn start_pack_import(&mut self, source: PathBuf) {
        self.tosec_action_error = None;
        if self.tosec_load_error.is_some() {
            self.tosec_action_error = Some(
                "Not changing TOSEC release packs: existing pack configuration could not be read."
                    .to_string(),
            );
            return;
        }
        if self.is_busy() {
            self.tosec_action_error =
                Some("Wait for the running catalogue operation to finish first.".to_string());
            return;
        }
        let parent = if source.is_file() {
            match archivefs_core::app_dirs::data_path("tosec_pack_zips").and_then(|dir| {
                std::fs::create_dir_all(&dir)
                    .map(|_| dir)
                    .map_err(Into::into)
            }) {
                Ok(parent) => Some(parent),
                Err(error) => {
                    self.tosec_action_error = Some(error.to_string());
                    return;
                }
            }
        } else {
            None
        };
        let database_path = self.database_path.clone();
        let (sender, messages) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("tosec-pack-import".to_string())
            .spawn(move || {
                let _ = sender.send(TosecJobResult::Prepared(prepare_pack(
                    source,
                    parent,
                    database_path,
                )));
            });
        if spawned.is_err() {
            self.tosec_action_error = Some("Could not start the import.".to_string());
            return;
        }
        self.tosec_job = Some(RunningTosecJob {
            detail: "Unpacking and reading the catalogue pack. The window stays usable."
                .to_string(),
            messages,
        });
    }

    /// Stages a pack's ticked groups off the window thread. `skip_verify` is
    /// for a pack whose listing was made moments ago by the same job.
    pub(super) fn start_tosec_stage(
        &mut self,
        pack_id: &str,
        skip_verify: bool,
        from_import: bool,
    ) {
        self.tosec_action_error = None;
        self.tosec_last_apply = None;
        self.tosec_managed_error = None;
        self.tosec_managed_preview = None;
        self.tosec_managed_staged = None;
        if self.is_busy() || self.tosec_load_error.is_some() || self.load_error.is_some() {
            self.tosec_action_error = Some(
                "Cannot stage TOSEC selections while a catalogue operation is running or the local catalogue list could not be read."
                    .to_string(),
            );
            return;
        }
        if self.is_dirty() {
            self.tosec_action_error = Some(
                "Save or revert local DAT source edits before applying TOSEC selections, so no local changes are lost."
                    .to_string(),
            );
            return;
        }
        let Some(pack) = self
            .tosec_packs
            .iter()
            .find(|pack| pack.pack_id == pack_id)
            .cloned()
        else {
            return;
        };
        if pack.selections.is_empty() {
            return;
        }
        let store = match self.tosec_managed_store() {
            Ok(store) => store,
            Err(error) => {
                self.tosec_managed_error = Some(error.clone());
                self.tosec_action_error = Some(error);
                return;
            }
        };
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_secs())
            .unwrap_or(0);
        let (sender, messages) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("tosec-pack-stage".to_string())
            .spawn(move || {
                let result = (|| -> Staged {
                    if !skip_verify {
                        tosec::verify_persisted_pack_is_complete(&pack)?;
                    }
                    let inventory = tosec::TosecPackInventory {
                        pack_root: pack.root_path.clone(),
                        pack_id: pack.pack_id.clone(),
                        dats: pack.dats.clone(),
                        skipped: Vec::new(),
                        scan_complete: true,
                    };
                    let candidate = store
                        .stage_release_pack(&inventory, &pack.selections, now)
                        .map_err(|error| error.to_string())?;
                    let preview = store
                        .preview_activation(&candidate)
                        .map_err(|error| error.to_string())?;
                    Ok((candidate, preview))
                })();
                let _ = sender.send(TosecJobResult::Staged {
                    from_import,
                    result,
                });
            });
        if spawned.is_err() {
            self.tosec_action_error = Some("Could not start preparing the catalogues.".to_string());
            return;
        }
        self.tosec_job = Some(RunningTosecJob {
            detail: "Preparing the selected catalogues. The window stays usable.".to_string(),
            messages,
        });
    }

    pub(super) fn poll_tosec_job(&mut self) -> bool {
        let Some(job) = self.tosec_job.as_ref() else {
            return false;
        };
        let result = match job.messages.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.tosec_job = None;
                self.tosec_action_error =
                    Some("The catalogue import stopped before it finished.".to_string());
                return true;
            }
        };
        self.tosec_job = None;
        self.apply_tosec_job_result(result);
        true
    }

    fn apply_tosec_job_result(&mut self, result: TosecJobResult) {
        match result {
            TosecJobResult::Prepared(Err(error)) => self.tosec_action_error = Some(error),
            TosecJobResult::Prepared(Ok(prepared)) => {
                let before: BTreeSet<String> =
                    self.tosec_packs.iter().map(|p| p.pack_id.clone()).collect();
                self.register_inventory(prepared.inventory);
                let new_id = self
                    .tosec_packs
                    .iter()
                    .map(|p| p.pack_id.clone())
                    .find(|id| !before.contains(id));
                match new_id {
                    Some(pack_id) => self.finish_pack_import(pack_id, prepared.owned, true),
                    None => {
                        if let Some(folder) = prepared.extracted {
                            let _ = std::fs::remove_dir_all(folder);
                        }
                    }
                }
            }
            TosecJobResult::Staged {
                from_import,
                result,
            } => {
                match result {
                    Ok((candidate, preview)) => {
                        self.tosec_managed_preview = Some(TosecManagedPreviewView {
                            release_identifier: preview.release_identifier,
                            release_version: preview.release_version,
                            dat_count: preview.dat_count,
                            selected_group_count: preview.selected_group_count,
                            total_snapshot_bytes: preview.total_snapshot_bytes,
                            differs_from_active: preview.differs_from_active,
                            revision_comparison: preview.revision_comparison,
                        });
                        self.tosec_managed_staged = Some(candidate);
                        if from_import {
                            if let Some(notice) = self.update_all.pack_notice.as_mut() {
                                notice.push_str(" They are staged and ready to activate.");
                            }
                        }
                    }
                    Err(error) => {
                        self.tosec_managed_error = Some(error);
                        self.tosec_action_error = self.tosec_managed_error.clone();
                    }
                }
                self.refresh_tosec_managed_view();
            }
        }
    }

    /// Tests only: waits for the running job and applies its result.
    #[cfg(test)]
    pub(super) fn wait_tosec_job(&mut self) {
        while let Some(job) = self.tosec_job.take() {
            if let Ok(result) = job.messages.recv() {
                self.apply_tosec_job_result(result);
            }
        }
    }
}
