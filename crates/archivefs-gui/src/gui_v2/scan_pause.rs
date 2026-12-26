//! Pause and Resume for a folder scan.
//!
//! Pause is the scan's own safe stop (the job's cancel flag): the engine
//! stops at its next checkpoint (before the next file or folder, or between
//! arcade sets) and saves every game it reached. A folder stopped part-way
//! keeps the rest of its games exactly as they were. What Pause adds is remembering where
//! the scan stopped, so Resume scans only what is left. Stop forgets it.
//! The remembered place lasts for this session; a later full scan reads
//! unchanged files quickly, so losing it on exit costs little.
use archivefs_core::ScanStoppedAt;
use eframe::egui;

#[derive(Default)]
pub(super) struct ScanPause {
    /// A scan was started and its result has not arrived yet.
    awaiting: bool,
    /// The person pressed Pause on that scan.
    requested: bool,
    /// Where the paused scan carries on from.
    paused: Option<ScanStoppedAt>,
    /// How many files the scan in flight has looked at, by its last word on
    /// it. The scan only says so while it reads a folder, so the number is
    /// kept for the time it saves one.
    files_looked_at: u64,
}

impl ScanPause {
    /// A scan (new or resumed) was started: any earlier pause is used up.
    pub(super) fn scan_started(&mut self) {
        *self = Self {
            awaiting: true,
            ..Self::default()
        };
    }

    pub(super) fn request(&mut self) {
        self.requested = self.awaiting;
    }

    /// The scan in flight said how far it is.
    pub(super) fn scan_said(&mut self, progress: &super::activity::JobProgress) {
        if let Some((_, files)) = progress.reading_folder_now() {
            self.files_looked_at = self.files_looked_at.max(files);
        }
    }

    /// How many files the scan in flight has looked at so far.
    pub(super) fn files_looked_at(&self) -> u64 {
        self.files_looked_at
    }

    pub(super) fn requested(&self) -> bool {
        self.requested
    }

    /// The library arrived. Only a scan's own result counts, and only a
    /// scan the person paused keeps its place: Stop drops it, and a scan
    /// that finished before it noticed the request has nothing left.
    pub(super) fn library_arrived(&mut self, stopped_at: Option<&ScanStoppedAt>) {
        if !std::mem::take(&mut self.awaiting) {
            return;
        }
        self.paused = std::mem::take(&mut self.requested)
            .then(|| stopped_at.cloned())
            .flatten();
    }

    /// The scan failed: nothing is remembered.
    pub(super) fn scan_failed(&mut self) {
        *self = Self::default();
    }

    pub(super) fn paused(&self) -> Option<&ScanStoppedAt> {
        self.paused.as_ref()
    }

    pub(super) fn forget(&mut self) {
        self.paused = None;
    }

    /// The longer explanation, shown when the pointer rests on the line.
    fn paused_detail(&self) -> Option<String> {
        match self.paused.as_ref()? {
            ScanStoppedAt::WithinSource { source, .. } => Some(format!(
                "{}\nGames reached before the pause are saved. Resume lists this folder again \
                 but does not read those files again.",
                source.display()
            )),
            _ => None,
        }
    }

    pub(super) fn status_line(&self) -> Option<String> {
        Some(match self.paused.as_ref()? {
            ScanStoppedAt::Sources(left) => format!(
                "Scan paused: {} still to scan. Everything scanned so far is saved.",
                if left.len() == 1 {
                    "1 game folder".to_string()
                } else {
                    format!("{} game folders", left.len())
                }
            ),
            ScanStoppedAt::WithinSource {
                source,
                entries_checked,
                later,
            } => format!(
                "Scan paused part-way through {} ({} checked){}. Nothing scanned is lost.",
                // The folder's own name: the full path is in `paused_detail`.
                source
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_else(|| source.display().to_string()),
                if *entries_checked == 1 {
                    "1 item".to_string()
                } else {
                    format!("{entries_checked} items")
                },
                match later.len() {
                    0 => String::new(),
                    1 => "; 1 more folder to scan".to_string(),
                    more => format!("; {more} more folders to scan"),
                }
            ),
            ScanStoppedAt::ArcadeCheck => "Scan paused: every game folder is scanned and saved. \
                 The arcade check is still to run."
                .to_string(),
        })
    }
}

pub(super) const PAUSE: &str = "Pause scan";
pub(super) const RESUME: &str = "Resume scan";
pub(super) const PAUSING: &str = "Pausing after the current file…";

impl super::App {
    /// Asks the running scan to stop at its next checkpoint and remembers
    /// that this was a pause.
    pub(super) fn pause_scan(&mut self) {
        let Some(job) = self.scan_job.and_then(|id| self.activity.jobs.get(&id)) else {
            return;
        };
        if job.can_cancel() {
            job.request_cancel();
            self.scan_pause.request();
        }
    }

    /// Scans only what the paused scan left. Refused (and the place kept)
    /// while anything else holds the library, exactly as a new scan is.
    pub(super) fn resume_scan(&mut self) {
        if let Some(stopped_at) = self.scan_pause.paused().cloned() {
            self.load_from(true, Some(stopped_at));
        }
    }

    /// Pause for the running scan, or the paused scan's line with Resume.
    /// Draws nothing when no scan is running or paused.
    pub(super) fn show_scan_pause(&mut self, ui: &mut egui::Ui, beside_job_card: bool) {
        let running = self
            .scan_job
            .and_then(|id| self.activity.jobs.get(&id))
            .filter(|job| job.active());
        if let Some(job) = running {
            if self.scan_pause.requested() {
                // Beside the job's own card, which already says it is
                // stopping, saying it twice wraps the bar.
                if !beside_job_card {
                    ui.weak(PAUSING);
                }
            } else if job.can_cancel() && ui.button(PAUSE).clicked() {
                self.pause_scan();
            }
            return;
        }
        let Some(line) = self.scan_pause.status_line() else {
            return;
        };
        let label = ui.label(line);
        if let Some(detail) = self.scan_pause.paused_detail() {
            label.on_hover_text(detail);
        }
        if ui.button(RESUME).clicked() {
            self.resume_scan();
        } else if ui
            .button("Discard")
            .on_hover_text(
                "Forget where the scan paused. Nothing scanned is lost; the next scan looks at every folder.",
            )
            .clicked()
        {
            self.scan_pause.forget();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn the_files_a_scan_has_looked_at_are_remembered_while_it_saves_a_folder() {
        use crate::gui_v2::activity::JobProgress;
        let mut state = ScanPause::default();
        state.scan_started();
        assert_eq!(state.files_looked_at(), 0);
        state.scan_said(&JobProgress::reading_folder(1, 2, "a", 1_240));
        // While it saves the folder the scan counts games, not files.
        state.scan_said(&JobProgress::saving_folder(1, 2, "a", 3, 900));
        assert_eq!(state.files_looked_at(), 1_240);
        state.scan_said(&JobProgress::reading_folder(2, 2, "b", 1_300));
        assert_eq!(state.files_looked_at(), 1_300);
        // The next scan starts from nothing.
        state.scan_started();
        assert_eq!(state.files_looked_at(), 0);
    }

    #[test]
    fn a_scan_paused_inside_a_folder_names_it_and_what_is_left() {
        let mut state = ScanPause::default();
        state.scan_started();
        state.request();
        let part = ScanStoppedAt::WithinSource {
            source: PathBuf::from("/games/a"),
            entries_checked: 1240,
            later: vec![PathBuf::from("/games/b")],
        };
        state.library_arrived(Some(&part));
        assert_eq!(state.paused(), Some(&part));
        let line = state.status_line().unwrap();
        for wanted in [
            "part-way through a (",
            "1240 items checked",
            "1 more folder to scan",
            "Nothing scanned is lost",
        ] {
            assert!(line.contains(wanted), "{wanted:?} missing from {line:?}");
        }
        // Short enough for one row of the status bar; the path is in the hover.
        assert!(line.len() < 110, "{line}");
        assert!(state.paused_detail().unwrap().contains("/games/a"));
        // Resume walks the part-scanned folder first, then the rest.
        assert_eq!(
            part.sources_left(),
            [PathBuf::from("/games/a"), PathBuf::from("/games/b")]
        );
    }

    fn left() -> ScanStoppedAt {
        ScanStoppedAt::Sources(vec![PathBuf::from("/games/b"), PathBuf::from("/games/c")])
    }

    #[test]
    fn pause_keeps_the_place_and_stop_does_not() {
        let mut state = ScanPause::default();
        state.scan_started();
        state.request();
        state.library_arrived(Some(&left()));
        assert_eq!(state.paused(), Some(&left()));
        assert!(state.status_line().unwrap().contains("2 game folders"));

        // The same stopped scan without a Pause press is a Stop.
        let mut state = ScanPause::default();
        state.scan_started();
        state.library_arrived(Some(&left()));
        assert_eq!(state.paused(), None);
        assert_eq!(state.status_line(), None);
    }

    #[test]
    fn a_scan_that_finished_first_or_failed_leaves_nothing_paused() {
        let mut state = ScanPause::default();
        state.scan_started();
        state.request();
        state.library_arrived(None);
        assert_eq!(state.paused(), None);

        state.scan_started();
        state.request();
        state.scan_failed();
        state.library_arrived(Some(&left()));
        assert_eq!(state.paused(), None, "a later plain load is not that scan");
    }

    #[test]
    fn an_ordinary_load_never_disturbs_a_paused_scan_and_a_new_scan_uses_it_up() {
        let mut state = ScanPause::default();
        state.request();
        assert!(!state.requested(), "nothing to pause without a scan");
        state.scan_started();
        state.request();
        state.library_arrived(Some(&ScanStoppedAt::ArcadeCheck));
        assert!(state.status_line().unwrap().contains("arcade check"));
        // A reload after, say, a rename is not a scan result.
        state.library_arrived(None);
        assert_eq!(state.paused(), Some(&ScanStoppedAt::ArcadeCheck));
        state.scan_started();
        assert_eq!(state.paused(), None);
    }
}
