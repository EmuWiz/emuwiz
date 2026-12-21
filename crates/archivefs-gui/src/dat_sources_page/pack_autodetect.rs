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
        let (sender, receiver) = std::sync::mpsc::channel();
        let spawned = std::thread::Builder::new()
            .name("catalogue-pack-detect".to_string())
            .spawn(move || {
                let _ = sender.send(detect_packs(&folder));
            });
        if spawned.is_ok() {
            self.pack_detect = Some(receiver);
        }
    }

    pub(super) fn poll_pack_detect(&mut self) -> bool {
        let Some(receiver) = self.pack_detect.as_ref() else {
            return false;
        };
        let found = match receiver.try_recv() {
            Ok(found) => found,
            Err(std::sync::mpsc::TryRecvError::Empty) => return false,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                self.pack_detect = None;
                return false;
            }
        };
        if self.is_busy() {
            // Try again on the next poll with the same answer.
            self.pack_detect_pending = found;
            self.pack_detect = None;
            return false;
        }
        self.pack_detect = None;
        self.act_on_detected_packs(found)
    }

    /// Acts on one TOSEC and one No-Intro pack at most, newest first, and
    /// remembers them so they are never acted on twice.
    pub(super) fn act_on_detected_packs(&mut self, found: Vec<DetectedPack>) -> bool {
        let Ok(state_path) = auto_catalogues::default_state_path() else {
            return false;
        };
        let Ok(mut state) = AutoState::load(&state_path) else {
            return false;
        };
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
            state.packs_seen.push(key);
            acted = true;
        }
        if acted {
            state.packs_seen.truncate(200);
            if let Err(error) = state.save(&state_path) {
                self.tosec_action_error = Some(error.to_string());
            }
        }
        acted
    }
}
