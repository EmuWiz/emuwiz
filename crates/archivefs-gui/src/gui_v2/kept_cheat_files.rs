//! At start: files a game stored during an earlier Play with cheats that
//! are still in the temporary launch folder (EmuWiz closed while copying
//! them to its data folder). A restart empties that folder, so they are
//! looked for when EmuWiz starts, not only at the next cheat launch.
//!
//! Core does the work and every check (`recover_kept_folders`: only
//! `kept-cheats-*` folders owned by this user, the verified copy that never
//! replaces anything, the temporary folder removed only after it). This
//! module runs it once on a background worker and says what it found on the
//! page-wide notice, once.
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, TryRecvError};

use archivefs_core::launch::cheat_runtime::{
    CheatRuntimeRoots, KeptRecovery, recover_kept_folders,
};
use eframe::egui;

use super::Notice;

#[derive(Default)]
pub(super) struct StartupCheck {
    job: Option<Receiver<KeptRecovery>>,
}

impl StartupCheck {
    /// One listing of each launch root a cheat launch uses (the same roots
    /// the launch-time look uses), on a worker.
    pub(super) fn start(&mut self, context: &egui::Context) {
        let Ok(data_root) = archivefs_core::app_dirs::data_dir() else {
            return;
        };
        let roots = CheatRuntimeRoots::all_known()
            .into_iter()
            .map(|roots| roots.approved_root)
            .collect();
        self.start_with(context, roots, data_root);
    }

    pub(super) fn start_with(
        &mut self,
        context: &egui::Context,
        approved_roots: Vec<PathBuf>,
        data_root: PathBuf,
    ) {
        if self.job.is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        self.job = Some(receiver);
        let context = context.clone();
        super::backend::spawn_worker(move || {
            let _ = sender.send(recover_kept_folders(&approved_roots, &data_root));
            context.request_repaint();
        });
    }

    /// Non-blocking. The notice to show once the worker has answered and
    /// found something.
    pub(super) fn poll(&mut self) -> Option<Notice> {
        let receiver = self.job.as_ref()?;
        let found = match receiver.try_recv() {
            Ok(found) => found,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => KeptRecovery::default(),
        };
        self.job = None;
        notice_for(&found)
    }
}

/// What the player is told, or `None` when nothing was found.
pub(super) fn notice_for(found: &KeptRecovery) -> Option<Notice> {
    if found.notes.is_empty() {
        return None;
    }
    Some(Notice {
        message: found.notes.join("\n"),
        done: found.failures.is_empty(),
        technical: found.failures.join("\n"),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::launch::cheat_runtime::{
        DURABLE_KEPT_DIR, KEPT_FOLDER_PREFIX, WORKSPACE_DIR_PREFIX, is_kept_folder_note,
    };
    use std::fs;

    #[test]
    fn a_leftover_found_at_start_is_copied_and_said_once() {
        let dir = tempfile::TempDir::new().unwrap();
        let temp_root = dir.path().join("retroarch-launches");
        let data = dir.path().join("data");
        let leftover = temp_root.join(format!(
            "{KEPT_FOLDER_PREFIX}{WORKSPACE_DIR_PREFIX}old-system"
        ));
        fs::create_dir_all(&leftover).unwrap();
        fs::write(leftover.join("game.srm"), b"progress").unwrap();
        // Not a kept folder: never touched.
        let other = temp_root.join("something-else");
        fs::create_dir_all(&other).unwrap();

        let context = egui::Context::default();
        let mut check = StartupCheck::default();
        check.start_with(&context, vec![temp_root.clone()], data.clone());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let notice = loop {
            if let Some(notice) = check.poll() {
                break notice;
            }
            assert!(std::time::Instant::now() < deadline, "no answer");
            std::thread::sleep(std::time::Duration::from_millis(10));
        };

        let durable = data.join(DURABLE_KEPT_DIR).join("old-system");
        assert_eq!(fs::read(durable.join("game.srm")).unwrap(), b"progress");
        assert!(!leftover.exists());
        assert!(other.exists());
        assert!(notice.done);
        assert!(is_kept_folder_note(&notice.message));
        assert!(notice.message.contains(&durable.display().to_string()));
        // Said once: nothing more after the answer.
        assert!(check.poll().is_none());
    }

    #[test]
    fn nothing_found_says_nothing() {
        assert!(notice_for(&KeptRecovery::default()).is_none());
    }

    /// A kept-files notice added to one already showing keeps its failure
    /// details and is not shown as "Done".
    #[test]
    fn a_notice_already_showing_keeps_the_failure_details() {
        let mut shown = Some(super::super::Notice {
            message: "Renamed.".into(),
            done: true,
            technical: String::new(),
        });
        super::super::add_to_notice(
            &mut shown,
            super::super::Notice {
                message: "Files were found.".into(),
                done: false,
                technical: "copy failed: disk full".into(),
            },
        );
        let shown = shown.unwrap();
        assert!(shown.message.contains("Renamed.") && shown.message.contains("Files were found."));
        assert_eq!(shown.technical, "copy failed: disk full");
        assert!(!shown.done);
    }
}
