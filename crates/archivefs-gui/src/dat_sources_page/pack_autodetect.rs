//! Notices a catalogue pack the person has just downloaded by hand and carries
//! on from there, so nobody has to find the file again in a chooser.
//!
//! Once per session, and only while "Add compatible catalogues automatically"
//! is on, a worker looks at the ZIP files in Downloads (directory only). A
//! TOSEC pack is imported and staged by the normal background import: an
//! already-installed release is recognised by content and changes nothing, and
//! activation still waits for the person. A No-Intro pack is selected and
//! offered, because activating it replaces the registered No-Intro list. Each
//! download is acted on once. Redump is never detected or fetched.
use super::*;
use archivefs_core::dat::auto_catalogues::{self, AutoState};
use archivefs_core::dat::pack_detect::{DetectedPack, DetectedPackKind, detect_packs};

impl DatSourcesPageState {
    /// Starts the one look at Downloads, when allowed and nothing else runs.
    pub(super) fn start_pack_detect_once(&mut self) {
        // Page tests must never read the real Downloads or the real settings.
        if cfg!(test) || self.pack_detect_started || self.is_busy() || self.is_dirty() {
            return;
        }
        self.pack_detect_started = true;
        let Ok(state_path) = auto_catalogues::default_state_path() else {
            return;
        };
        match AutoState::load(&state_path) {
            Ok(state) if state.enabled => {}
            _ => return,
        }
        let Some(home) = std::env::var_os("HOME") else {
            return;
        };
        let folder = PathBuf::from(home).join("Downloads");
        let database_path = self.database_path.clone();
        let registry_path = self.config_path.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("catalogue-pack-detect".to_string())
            .spawn(move || {
                let packs = detect_packs(&folder);
                // Catalogues left off for want of a system switch on now that
                // the library holds it.
                let switched_on =
                    reactivate_for_library(&state_path, &registry_path, database_path.as_deref());
                let _ = sender.send((packs, switched_on));
            });
        if spawned.is_ok() {
            self.pack_detect = Some(receiver);
        }
    }

    /// Whenever the library changes (a scan finished, a system was assigned),
    /// switches on the catalogues that were left off for a system the library
    /// now holds. The work runs on its own thread; only the result is applied.
    pub(super) fn poll_pack_reconcile(&mut self) -> bool {
        if let Some(receiver) = self.pack_reconcile.as_ref() {
            return match receiver.try_recv() {
                Err(std::sync::mpsc::TryRecvError::Empty) => false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.pack_reconcile = None;
                    false
                }
                Ok(switched_on) => {
                    self.pack_reconcile = None;
                    if switched_on > 0 && !self.is_dirty() && !self.is_busy() {
                        self.reload_setup();
                        self.identity_enrichment_generation += 1;
                        self.pack_reconcile_seen = self.identity_enrichment_generation;
                        self.update_all.pack_notice = Some(format!(
                            "{switched_on} catalogue(s) were switched on because your library now holds their system."
                        ));
                        true
                    } else {
                        false
                    }
                }
            };
        }
        if cfg!(test)
            || self.identity_enrichment_generation == self.pack_reconcile_seen
            || self.is_busy()
            || self.is_dirty()
        {
            return false;
        }
        self.pack_reconcile_seen = self.identity_enrichment_generation;
        let Ok(state_path) = auto_catalogues::default_state_path() else {
            return false;
        };
        let database_path = self.database_path.clone();
        let registry_path = self.config_path.clone();
        let (sender, receiver) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("catalogue-pack-reconcile".to_string())
            .spawn(move || {
                let _ = sender.send(reactivate_for_library(
                    &state_path,
                    &registry_path,
                    database_path.as_deref(),
                ));
            });
        if spawned.is_ok() {
            self.pack_reconcile = Some(receiver);
        }
        false
    }

    /// Records catalogues left off for a system the library lacks, and says so.
    pub(super) fn remember_left_off_pack_catalogues(&mut self, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        if let Ok(path) = auto_catalogues::default_state_path() {
            let _ = AutoState::update(&path, |state| {
                state.inactive_pack_ids.extend(ids.iter().cloned());
                state.inactive_pack_ids.sort();
                state.inactive_pack_ids.dedup();
            });
        }
        self.update_all.pack_notice = Some(format!(
            "{} catalogues are for systems your library does not have yet. They are registered but left off, and switch on by themselves when you add those systems. Each one can also be switched on by hand in the catalogue list.",
            ids.len()
        ));
    }

    pub(super) fn poll_pack_detect(&mut self) -> bool {
        let Some(receiver) = self.pack_detect.as_ref() else {
            return false;
        };
        let (found, switched_on) = match receiver.try_recv() {
            Ok(found) => found,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.pack_detect = None;
                return false;
            }
        };
        self.pack_detect = None;
        if switched_on > 0 && !self.is_dirty() && !self.is_busy() {
            self.reload_setup();
            self.identity_enrichment_generation += 1;
            self.update_all.pack_notice = Some(format!(
                "{switched_on} catalogue(s) were switched on because your library now holds their system."
            ));
        }
        if self.is_busy() {
            // Try again on the next poll with the same answer.
            self.pack_detect_pending = found;
            return switched_on > 0;
        }
        self.act_on_detected_packs(found) || switched_on > 0
    }

    /// Acts on one TOSEC and one No-Intro pack at most, newest first, and
    /// remembers them so they are never acted on twice.
    pub(super) fn act_on_detected_packs(&mut self, found: Vec<DetectedPack>) -> bool {
        let Ok(state_path) = auto_catalogues::default_state_path() else {
            return false;
        };
        let Ok(state) = AutoState::load(&state_path) else {
            return false;
        };
        let mut seen_now = Vec::new();
        let mut acted = false;
        let (mut did_tosec, mut did_no_intro) = (false, false);
        for pack in found {
            let key = pack.seen_key();
            if state.packs_seen.contains(&key) {
                continue;
            }
            match pack.kind {
                DetectedPackKind::Tosec if !did_tosec => {
                    did_tosec = true;
                    self.update_all.pack_notice = Some(format!(
                        "Found a TOSEC catalogue pack in Downloads ({} catalogues). Importing it now.",
                        pack.dat_count
                    ));
                    self.start_pack_import(pack.path.clone());
                }
                DetectedPackKind::NoIntro if !did_no_intro => {
                    did_no_intro = true;
                    if self.no_intro_selected_pack.is_none() {
                        self.no_intro_selected_pack = Some(pack.path.clone());
                    }
                    self.update_all.pack_notice = Some(format!(
                        "Found a No-Intro catalogue pack in Downloads ({} catalogues). It is selected under No-Intro below; press Inspect to compare it with the one you have.",
                        pack.dat_count
                    ));
                }
                _ => continue,
            }
            seen_now.push(key);
            acted = true;
        }
        if acted
            && let Err(error) = AutoState::update(&state_path, |fresh| {
                fresh.packs_seen.extend(seen_now);
                fresh.packs_seen.dedup();
                let excess = fresh.packs_seen.len().saturating_sub(200);
                fresh.packs_seen.drain(..excess);
            })
        {
            self.tosec_action_error = Some(error.to_string());
        }
        acted
    }
}

/// Runs the reconcile for the saved state; returns how many were switched on.
fn reactivate_for_library(
    state_path: &Path,
    registry_path: &Path,
    database_path: Option<&Path>,
) -> usize {
    let Ok(state) = AutoState::load(state_path) else {
        return 0;
    };
    if state.inactive_pack_ids.is_empty() {
        return 0;
    }
    let owned = super::update_all::owned_platforms(database_path);
    let mut inactive: std::collections::BTreeSet<String> =
        state.inactive_pack_ids.iter().cloned().collect();
    let Ok(switched) = archivefs_core::identity_source::no_intro::reactivate_owned_pack_catalogues(
        registry_path,
        &mut inactive,
        &owned,
    ) else {
        return 0;
    };
    let _ = AutoState::update(state_path, |fresh| {
        // Keep ids another writer added meanwhile; drop only those switched on.
        let mut merged: std::collections::BTreeSet<String> =
            fresh.inactive_pack_ids.iter().cloned().collect();
        merged.retain(|id| inactive.contains(id) || !state.inactive_pack_ids.contains(id));
        fresh.inactive_pack_ids = merged.into_iter().collect();
    });
    switched
}
