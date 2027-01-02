//! Reads the saved No-Intro pack state on a worker. Trusting that state means
//! checksumming every catalogue in the pack (hundreds of megabytes), which froze
//! the window the first time Identify Games or DAT Catalogues was opened.
//! Until the answer arrives the page says it is checking, never "not installed".

use super::*;
use std::sync::mpsc::{Receiver, TryRecvError, channel};

pub(crate) const CHECKING: &str = "Checking the No-Intro pack\u{2026}";
const STOPPED: &str =
    "The No-Intro pack check stopped before it finished. Reopen EmuWiz to try again.";

/// What the pack folder holds.
#[derive(Default)]
pub(super) struct Saved {
    pub(super) installed: Option<NoIntroPackInspection>,
    pub(super) staged: Option<NoIntroPackInspection>,
    pub(super) staged_comparison: Option<NoIntroPackComparison>,
    pub(super) status:
        Option<archivefs_core::identity_source::no_intro::ManagedNoIntroStatusReport>,
    pub(super) status_error: Option<String>,
}

#[cfg(test)]
pub(super) static READ_ON: std::sync::Mutex<Vec<std::thread::ThreadId>> =
    std::sync::Mutex::new(Vec::new());

fn read() -> Saved {
    #[cfg(test)]
    READ_ON.lock().unwrap().push(std::thread::current().id());
    let root = archivefs_core::app_dirs::data_path("no_intro_pack").ok();
    let (status, status_error) = load_no_intro_lifecycle_status();
    Saved {
        installed: load_current_no_intro_pack_summary().ok().flatten(),
        staged: root
            .as_deref()
            .and_then(|root| load_staged_no_intro_pack_summary_at(root).ok().flatten()),
        staged_comparison: root
            .as_deref()
            .and_then(|root| compare_staged_no_intro_pack_at(root).ok().flatten()),
        status,
        status_error,
    }
}

impl DatSourcesPageState {
    pub(crate) fn no_intro_checking(&self) -> bool {
        self.no_intro_check.is_some()
    }

    /// Reads the pack again. An unfinished earlier read is dropped, so its
    /// answer can never replace this newer one. Nothing ever waits for it.
    pub(super) fn start_no_intro_check(&mut self) {
        self.start_no_intro_check_with(read);
    }

    pub(super) fn start_no_intro_check_with(
        &mut self,
        read: impl FnOnce() -> Saved + Send + 'static,
    ) {
        self.no_intro_installed = None;
        self.no_intro_status = None;
        self.no_intro_status_error = None;
        let (sender, receiver): (_, Receiver<Saved>) = channel();
        self.no_intro_check = Some(receiver);
        let started = std::thread::Builder::new()
            .name("no-intro-check".into())
            .spawn(move || {
                let _ = sender.send(read());
            });
        if started.is_err() {
            self.no_intro_check = None;
            self.no_intro_status_error = Some(STOPPED.into());
        }
    }

    /// Takes up a finished read. `true` when the page changed.
    pub(super) fn poll_no_intro_check(&mut self) -> bool {
        let Some(receiver) = &self.no_intro_check else {
            return false;
        };
        let saved = match receiver.try_recv() {
            Err(TryRecvError::Empty) => return false,
            Ok(saved) => saved,
            Err(TryRecvError::Disconnected) => Saved {
                status_error: Some(STOPPED.into()),
                ..Saved::default()
            },
        };
        self.no_intro_check = None;
        self.no_intro_installed = saved.installed;
        self.no_intro_status = saved.status.map(std::sync::Arc::new);
        self.no_intro_status_error = saved.status_error;
        self.date_no_intro();
        // A pack staged while the read ran is newer than what it saw.
        if self.no_intro_staged.is_none() {
            self.no_intro_staged = saved.staged;
            self.no_intro_staged_comparison = saved.staged_comparison;
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::{Duration, Instant};

    fn page() -> (tempfile::TempDir, DatSourcesPageState) {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join("journal");
        std::fs::create_dir_all(&journal).unwrap();
        let page = DatSourcesPageState::load_with_transaction_dir(
            root.path().join("dat_sources.toml"),
            Vec::new(),
            TrustedRoots::none(),
            journal,
        );
        (root, page)
    }

    fn collect(shape: &egui::Shape, texts: &mut Vec<String>) {
        match shape {
            egui::Shape::Text(text) => texts.push(text.galley.text().to_string()),
            egui::Shape::Vec(shapes) => shapes.iter().for_each(|shape| collect(shape, texts)),
            _ => {}
        }
    }

    fn found(text: &str) -> Saved {
        Saved {
            status_error: Some(text.into()),
            ..Saved::default()
        }
    }

    fn finish(page: &mut DatSourcesPageState) {
        let limit = Instant::now() + Duration::from_secs(30);
        while page.no_intro_checking() {
            page.poll_no_intro_check();
            assert!(Instant::now() < limit, "the pack check never finished");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn opening_the_page_never_reads_the_pack_on_the_window_thread() {
        let root = tempfile::tempdir().unwrap();
        let journal = root.path().join("journal");
        std::fs::create_dir_all(&journal).unwrap();
        READ_ON.lock().unwrap().clear();
        let mut page = DatSourcesPageState::load_with_journal_resolver(
            root.path().join("dat_sources.toml"),
            Vec::new(),
            TrustedRoots::none(),
            || Ok::<_, String>(journal),
        );
        assert!(page.view().no_intro_checking);
        finish(&mut page);
        let threads = READ_ON.lock().unwrap().clone();
        assert!(!threads.is_empty(), "the pack was never read");
        assert!(!threads.contains(&std::thread::current().id()));
    }

    #[test]
    fn a_pack_still_being_read_is_checking_and_never_missing() {
        let (_root, mut page) = page();
        let (release, wait) = mpsc::channel::<()>();
        page.start_no_intro_check_with(move || {
            let _ = wait.recv();
            found("read")
        });
        let view = page.view();
        assert!(view.no_intro_checking);
        let ctx = egui::Context::default();
        let mut texts = Vec::new();
        for _ in 0..2 {
            let output = ctx.run(egui::RawInput::default(), |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    front::show(ui, &view, &mut DatSourcesPageUi::default());
                    show_no_intro_lifecycle_status(ui, &view);
                });
            });
            texts.clear();
            for clipped in &output.shapes {
                collect(&clipped.shape, &mut texts);
            }
        }
        assert_eq!(
            texts.iter().filter(|text| *text == CHECKING).count(),
            2,
            "{texts:?}"
        );
        assert!(
            !texts
                .iter()
                .any(|text| text.starts_with("Not there yet. Download the pack"))
        );
        // The window goes on without waiting for it.
        assert!(!page.poll_no_intro_check());
        assert!(!page.is_busy());
        release.send(()).unwrap();
        finish(&mut page);
        assert_eq!(page.view().no_intro_status_error.as_deref(), Some("read"));
    }

    #[test]
    fn a_late_read_never_replaces_a_newer_one() {
        let (_root, mut page) = page();
        let (release, wait) = mpsc::channel::<()>();
        let (done, late) = mpsc::channel::<()>();
        page.start_no_intro_check_with(move || {
            let _ = wait.recv();
            let _done = done;
            found("before the import")
        });
        page.start_no_intro_check_with(|| found("after the import"));
        finish(&mut page);
        release.send(()).unwrap();
        assert!(late.recv_timeout(Duration::from_secs(30)).is_err());
        assert!(!page.poll_no_intro_check());
        assert_eq!(
            page.no_intro_status_error.as_deref(),
            Some("after the import")
        );
    }

    /// A pack read before it is known what is in use waits for that, instead
    /// of asking the person.
    #[test]
    fn a_pack_read_early_waits_until_it_is_known_what_is_in_use() {
        let (_root, mut page) = page();
        let (go, wait) = mpsc::channel::<()>();
        page.start_no_intro_check_with(move || {
            let _ = wait.recv();
            Saved {
                staged_comparison: Some(NoIntroPackComparison::SameSnapshot),
                ..Saved::default()
            }
        });
        page.no_intro_one_press = true;
        page.no_intro_pack_read();
        page.poll();
        assert!(page.no_intro_one_press);
        go.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while page.no_intro_one_press {
            assert!(Instant::now() < deadline);
            page.poll();
            std::thread::yield_now();
        }
        assert_eq!(page.no_intro_question, None);
    }
}
