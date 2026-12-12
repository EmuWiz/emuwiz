//! What Play shows a Flatpak RetroArch because of where its own settings keep
//! saves, for the launch command preview.
//!
//! When RetroArch is set to keep saves beside the game, Play shows the game's
//! folder read-write (`archivefs_core::launch::execution::flatpak_play_save_grants`).
//! Finding that out reads RetroArch's settings files, the mount table and the
//! game's folder, which may be on slow storage, so it is done here on a worker
//! thread for the focused game and handed to the preview, which runs every
//! frame. Until the answer is known the preview says so instead of showing a
//! command that may not be the one Play runs.
use archivefs_core::{emulator_environment::retroarch::RetroArchProfile, launch};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant, SystemTime},
};

/// How often the settings file is looked at again (a single `stat` of a file
/// on the account's own disk).
const SETTINGS_LOOK: Duration = Duration::from_secs(5);
/// How often an answer that is a refusal is asked for again: the game's folder
/// may have been unavailable, and asking reads that folder.
const REFUSAL_RETRY: Duration = Duration::from_secs(30);

/// What a worker found: the settings file as it was when the answer was
/// worked out, and the answer, or that nothing changed since the last one.
enum Fresh {
    Unchanged,
    Gathered(Snapshot, Option<SystemTime>),
}

fn settings_stamp(selection: &Selection) -> Option<SystemTime> {
    std::fs::metadata(&selection.settings)
        .and_then(|m| m.modified())
        .ok()
}

/// The last answer worked out, as far as deciding on a new one needs.
struct Last {
    stamp: Option<SystemTime>,
    refused: bool,
    age: Duration,
}

/// Whether the answer is worked out again: never worked out yet, the settings
/// file changed, or a refusal old enough to be asked for again.
fn needs_gather(last: Option<&Last>, stamp: Option<SystemTime>) -> bool {
    match last {
        None => true,
        Some(last) => last.stamp != stamp || (last.refused && last.age >= REFUSAL_RETRY),
    }
}

/// Whether any core's answer is a refusal.
fn has_refusal(snapshot: &Snapshot) -> bool {
    snapshot
        .0
        .as_ref()
        .is_some_and(|answers| answers.values().any(Result::is_err))
}

/// What Play adds for one core, or why Play refuses.
pub(crate) type Grants = Result<Vec<launch::installation::VisibilityGrant>, String>;

/// The focused game and the Flatpak RetroArch cores that may start it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Selection {
    pub path: PathBuf,
    pub platform_id: String,
    pub core_stems: Vec<String>,
    /// The Flatpak profile's settings file, so a different profile is a
    /// different selection.
    pub settings: String,
}

/// The answer for the current selection, per core; `None` while not known.
#[derive(Clone, Debug, Default)]
pub(crate) struct Snapshot(Option<BTreeMap<String, Grants>>);

impl Snapshot {
    pub(crate) fn known(answers: BTreeMap<String, Grants>) -> Self {
        Self(Some(answers))
    }
    /// What Play adds for `core_stem`: `None` while it is not known yet.
    pub(crate) fn for_core(&self, core_stem: &str) -> Option<&Grants> {
        self.0.as_ref().and_then(|answers| answers.get(core_stem))
    }
}

fn gather(selection: &Selection, profile: &RetroArchProfile) -> Snapshot {
    Snapshot::known(
        selection
            .core_stems
            .iter()
            .map(|core| {
                (
                    core.clone(),
                    launch::execution::flatpak_play_save_grants(
                        profile,
                        core,
                        &selection.platform_id,
                        &selection.path,
                    ),
                )
            })
            .collect(),
    )
}

#[derive(Default)]
pub(crate) struct Controller {
    selection: Option<Selection>,
    pending: Option<(Selection, Receiver<Fresh>)>,
    current: Snapshot,
    checked: Option<Instant>,
    /// The settings file's modification time when `current` was worked out.
    stamp: Option<SystemTime>,
    /// When `current` was last worked out (not merely confirmed unchanged).
    gathered: Option<Instant>,
    repaint: Option<eframe::egui::Context>,
}

impl Controller {
    pub(crate) fn set_repaint_context(&mut self, context: &eframe::egui::Context) {
        self.repaint = Some(context.clone());
    }

    /// The current answer for `selection`, starting (or refreshing, every
    /// few seconds, so a settings change is seen) the worker as needed.
    /// Never reads anything on the calling thread.
    pub(crate) fn snapshot(
        state: &Arc<Mutex<Self>>,
        selection: Selection,
        profile: &RetroArchProfile,
    ) -> Snapshot {
        let Ok(mut state) = state.lock() else {
            return Snapshot::default();
        };
        if state.selection.as_ref() != Some(&selection) {
            state.selection = Some(selection.clone());
            state.current = Snapshot::default();
            state.checked = None;
            state.stamp = None;
            state.gathered = None;
        }
        if let Some((job, receiver)) = state.pending.take() {
            match receiver.try_recv() {
                Ok(Fresh::Gathered(snapshot, stamp)) if job == selection => {
                    state.current = snapshot;
                    state.stamp = stamp;
                    state.gathered = Some(Instant::now());
                    state.checked = Some(Instant::now());
                }
                Ok(Fresh::Unchanged) if job == selection => {
                    state.checked = Some(Instant::now());
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => state.pending = Some((job, receiver)),
                Err(TryRecvError::Disconnected) => {
                    state.checked = Some(Instant::now());
                }
            }
        }
        if state.pending.is_none() && state.checked.is_none_or(|t| t.elapsed() >= SETTINGS_LOOK) {
            let (tx, rx) = mpsc::channel();
            state.pending = Some((selection.clone(), rx));
            let repaint = state.repaint.clone();
            let profile = profile.clone();
            // Work the game's folder out again only when the settings file
            // changed, or to retry a refusal now and then: reading a game's
            // folder can be slow (remote storage) and must not repeat.
            let last = state.gathered.map(|at| Last {
                stamp: state.stamp,
                refused: has_refusal(&state.current),
                age: at.elapsed(),
            });
            std::thread::spawn(move || {
                let stamp = settings_stamp(&selection);
                let fresh = if needs_gather(last.as_ref(), stamp) {
                    Fresh::Gathered(gather(&selection, &profile), stamp)
                } else {
                    Fresh::Unchanged
                };
                let _ = tx.send(fresh);
                if let Some(context) = repaint {
                    context.request_repaint();
                }
            });
        }
        if let Some(context) = &state.repaint {
            context.request_repaint_after(SETTINGS_LOOK);
        }
        state.current.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn last(stamp: Option<SystemTime>, refused: bool, secs: u64) -> Last {
        Last {
            stamp,
            refused,
            age: Duration::from_secs(secs),
        }
    }

    #[test]
    fn an_unchanged_settings_file_is_not_asked_about_again() {
        let t = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(10));
        assert!(needs_gather(None, t));
        assert!(!needs_gather(Some(&last(t, false, 3600)), t));
    }

    #[test]
    fn a_changed_settings_file_is_asked_about_again() {
        let before = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(10));
        let after = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(11));
        assert!(needs_gather(Some(&last(before, false, 1)), after));
        assert!(needs_gather(Some(&last(before, false, 1)), None));
    }

    #[test]
    fn a_refusal_is_retried_slowly_not_every_look() {
        let t = Some(SystemTime::UNIX_EPOCH);
        assert!(!needs_gather(Some(&last(t, true, 5)), t));
        assert!(needs_gather(Some(&last(t, true, 30)), t));
    }

    #[test]
    fn the_answer_is_read_from_the_settings_file_that_was_looked_at() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("retroarch.cfg");
        let selection = Selection {
            path: PathBuf::from("/g/a.gb"),
            platform_id: "Game Boy".into(),
            core_stems: vec![],
            settings: file.display().to_string(),
        };
        assert_eq!(settings_stamp(&selection), None);
        std::fs::write(&file, b"x").unwrap();
        assert!(settings_stamp(&selection).is_some());
    }
}
