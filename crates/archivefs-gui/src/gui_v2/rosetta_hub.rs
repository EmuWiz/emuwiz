//! Shared state for the ROSETTA pages (Research Centre, Settings > AI Providers).
//!
//! Every call to the research backend runs on its own short-lived thread and answers through one
//! channel that the page drains each frame, so nothing here ever blocks the GUI thread. The
//! research itself runs in a separate detached worker process started by the bridge; closing
//! Blue does not interrupt or freeze it, and nothing starts until a person presses Start.
use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::{Duration, Instant};

use archivefs_core::rosetta_bridge::{
    BridgeError, Capability, JobRequest, JobStatus, Profile, RosettaBridge,
};
use eframe::egui;

/// Lines of live activity kept for display.
const KEEP_LINES: usize = 400;
/// How often a running job's status is read.
const POLL_EVERY: Duration = Duration::from_millis(1500);

/// A screen picture, why it is not shown, or `None` while it is being read.
pub(super) type ShownPicture = Option<Result<egui::TextureHandle, String>>;

/// Most screen pictures kept at once.
const MAX_PICTURES: usize = 40;

/// Decodes an emulator screen; anything of an unexpected size is refused before it is unpacked.
fn screen_picture(bytes: &[u8]) -> Result<egui::ColorImage, String> {
    let why = "the picture cannot be read";
    let mut reader =
        image::ImageReader::with_format(std::io::Cursor::new(bytes), image::ImageFormat::Png);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    let image = reader.decode().map_err(|_| why.to_string())?.to_rgba8();
    let size = [image.width() as usize, image.height() as usize];
    Ok(egui::ColorImage::from_rgba_unmultiplied(size, &image))
}

#[derive(Debug)]
pub(super) enum Reply {
    Profiles(Vec<Profile>),
    Models(Vec<String>),
    Test(bool, String),
    Capabilities(Vec<(String, Capability)>),
    Systems(Vec<(String, bool, String)>),
    Saved,
    Started(String),
    Status(JobStatus),
    Done(&'static str),
    Compare(Vec<serde_json::Value>),
    /// Earlier runs of one system, read from the collection's run folders: (system, what was found).
    Results(String, archivefs_core::research_results::ResultsScan),
    /// The job records of one system (resumable investigations).
    Jobs(String, archivefs_core::research_job::RecordsScan),
    /// One screen picture beside a record: (job key, file name, the picture or why it is not shown).
    Picture(String, String, Result<egui::ColorImage, String>),
    /// The person's own word on a finding: (job key, finding id, the date now on record or why it was not saved).
    Confirmed(String, String, Result<Option<String>, String>),
    /// The research helper's version was checked; `Err` carries what to tell the person.
    HelperChecked(Result<(), String>),
    /// The shipped helper was written into the collection's tools folder (names written).
    HelperUpdated(archivefs_core::rosetta_bridge::HelperUpdate),
}

pub(super) struct Rosetta {
    /// The person's ROSETTA collection folder (editable; the research tools live there).
    pub folder: String,
    pub bridge: Result<RosettaBridge, String>,
    tx: Sender<Result<Reply, BridgeError>>,
    rx: Receiver<Result<Reply, BridgeError>>,
    pub profiles: Vec<Profile>,
    pub profiles_loaded: bool,
    /// Settings > AI Providers was opened from the Research Centre: it opens expanded and offers a way back. The research
    /// choices (games, mode, models) live in `research`, so they are still there on return.
    pub setup_from_research: bool,
    /// Shows the way back to the Research Centre on the Settings page until it is used.
    pub back_to_research: bool,
    pub systems: Vec<(String, bool, String)>,
    pub models: Vec<String>,
    pub capabilities: Vec<(String, Capability)>,
    /// One-line messages for the person (connection test results, errors); newest last.
    pub notes: VecDeque<String>,
    pub busy: u32,
    // Research
    pub status: JobStatus,
    pub activity: VecDeque<String>,
    pub compare: Vec<serde_json::Value>,
    /// Earlier results of `results_for`, and whether a look at them is under way or done.
    pub results: Option<archivefs_core::research_results::ResultsScan>,
    pub results_for: String,
    pub results_loaded: bool,
    /// The Museum's look at every system's earlier results.
    pub museum: super::museum_research::MuseumResearch,
    pub jobs: Option<archivefs_core::research_job::RecordsScan>,
    pub jobs_for: String,
    pub jobs_loaded: bool,
    /// What became of the last press of "I have seen this work": (job key, finding id, text), shown beside that finding.
    pub confirm_answer: Option<(String, String, String)>,
    /// The screen pictures on show, by (job key, file name); `None` while one is being read.
    pub pictures:
        std::collections::BTreeMap<(String, String), Option<Result<egui::TextureHandle, String>>>,
    /// What this page last saw of the shared selected game.
    pub(super) seen_game: super::selected_game::Seen,
    status_in_flight: bool,
    last_status: Option<Instant>,
    /// A job was started from this window and has not been seen finishing yet.
    pub watching: bool,
    seen_running: bool,
    /// The first look for a job that is already running (started before this window opened) has been made.
    job_checked: bool,
    started_at: Option<Instant>,
    pub compare_loaded: bool,
    pub form: super::ai_providers::Form,
    pub research: super::research_centre::Form,
}

impl Default for Rosetta {
    fn default() -> Self {
        let (tx, rx) = channel();
        let folder = default_folder();
        Self {
            bridge: RosettaBridge::locate(std::path::Path::new(&folder)).map_err(|e| e.to_string()),
            folder,
            tx,
            rx,
            profiles: Vec::new(),
            profiles_loaded: false,
            systems: Vec::new(),
            models: Vec::new(),
            capabilities: Vec::new(),
            notes: VecDeque::new(),
            busy: 0,
            status: JobStatus::default(),
            activity: VecDeque::new(),
            compare: Vec::new(),
            results: None,
            results_for: String::new(),
            results_loaded: false,
            museum: Default::default(),
            jobs: None,
            jobs_for: String::new(),
            jobs_loaded: false,
            confirm_answer: None,
            pictures: Default::default(),
            seen_game: Default::default(),
            status_in_flight: false,
            last_status: None,
            watching: false,
            seen_running: false,
            job_checked: false,
            started_at: None,
            compare_loaded: false,
            form: Default::default(),
            research: Default::default(),
            setup_from_research: false,
            back_to_research: false,
        }
    }
}

impl std::fmt::Debug for Rosetta {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Rosetta")
    }
}

/// `~/rosetta-collection` unless the person changes it on the AI Providers page.
fn default_folder() -> String {
    // Tests never reach for the real collection folder.
    if cfg!(test) {
        return String::new();
    }
    std::env::var_os("HOME")
        .map(|h| {
            PathBuf::from(h)
                .join("rosetta-collection")
                .display()
                .to_string()
        })
        .unwrap_or_default()
}

/// The helper's short refusals in words a person can act on.
pub(super) fn plain_refusal(text: &str) -> String {
    if text.contains("research is already running") {
        "Research is already running (another research job or the Rosetta discovery loop is using it). Wait for it to finish, or press Stop on the Research Centre if it is a job you started here.".into()
    } else {
        text.to_string()
    }
}

impl Rosetta {
    pub fn note(&mut self, text: impl Into<String>) {
        self.notes.push_back(text.into());
        while self.notes.len() > 8 {
            self.notes.pop_front();
        }
    }

    /// The collection folder has a tools folder but its helper is missing or out of date, so the shipped one can be installed.
    pub fn can_update_helper(&self) -> bool {
        self.bridge.is_err()
            && std::path::Path::new(self.folder.trim())
                .join("tools")
                .is_dir()
    }

    /// Writes the helper that ships with this EmuWiz into the collection's tools folder (only on the person's click).
    pub fn update_helper(&mut self, ctx: &egui::Context) {
        let folder = std::path::PathBuf::from(self.folder.trim());
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        self.busy += 1;
        std::thread::spawn(move || {
            let _ = tx.send(
                archivefs_core::rosetta_bridge::install_helper(&folder).map(Reply::HelperUpdated),
            );
            ctx.request_repaint();
        });
    }

    /// Re-reads the folder box (after an edit) and forgets everything loaded from the old one.
    pub fn relocate(&mut self) {
        self.bridge = RosettaBridge::locate(std::path::Path::new(self.folder.trim()))
            .map_err(|e| e.to_string());
        self.profiles_loaded = false;
        self.results_loaded = false;
        self.jobs_loaded = false;
        self.pictures.clear();
        self.systems.clear();
    }

    /// Runs `work` on its own thread; the answer arrives through `drain`.
    pub fn spawn(
        &mut self,
        ctx: &egui::Context,
        work: impl FnOnce(RosettaBridge) -> Result<Reply, BridgeError> + Send + 'static,
    ) {
        let bridge = match self.bridge.clone() {
            Ok(bridge) => bridge,
            Err(why) => {
                // Never a silent return: the click that got here must be answered.
                self.note(format!("Research is not available: {why}"));
                return;
            }
        };
        let (tx, ctx) = (self.tx.clone(), ctx.clone());
        self.busy += 1;
        std::thread::spawn(move || {
            let _ = tx.send(work(bridge));
            ctx.request_repaint();
        });
    }

    /// Reads the answers that have arrived. Call once per frame from the page.
    pub fn drain(&mut self, ctx: &egui::Context) {
        while let Ok(answer) = self.rx.try_recv() {
            self.busy = self.busy.saturating_sub(1);
            match answer {
                Err(e) => {
                    self.status_in_flight = false;
                    self.note(plain_refusal(&e.to_string()));
                }
                Ok(Reply::Profiles(p)) => {
                    self.profiles = p;
                    self.profiles_loaded = true;
                }
                Ok(Reply::Models(m)) => {
                    self.note(format!("{} model(s) found", m.len()));
                    self.models = m;
                }
                Ok(Reply::Test(ok, text)) => self.note(format!(
                    "{}: {text}",
                    if ok { "Connected" } else { "Not connected" }
                )),
                Ok(Reply::Capabilities(c)) => self.capabilities = c,
                Ok(Reply::Systems(s)) => self.systems = s,
                Ok(Reply::Saved) => self.profiles_loaded = false,
                Ok(Reply::Done(what)) => self.note(what),
                Ok(Reply::Picture(key, name, answer)) => {
                    let shown = answer.map(|image| {
                        ctx.load_texture(
                            format!("research-{key}-{name}"),
                            image,
                            egui::TextureOptions::NEAREST,
                        )
                    });
                    self.pictures.insert((key, name), Some(shown));
                }
                Ok(Reply::Confirmed(key, finding, answer)) => {
                    let text = match answer {
                        Ok(Some(_)) => "Saved as your own confirmation.".to_string(),
                        Ok(None) => "Your confirmation was taken back.".to_string(),
                        Err(why) => format!("Not saved: {why}"),
                    };
                    self.confirm_answer = Some((key, finding, text));
                    self.jobs_loaded = false;
                }
                Ok(Reply::Compare(c)) => self.compare = c,
                Ok(Reply::Jobs(system, scan)) => {
                    if system == self.research.system {
                        self.jobs = Some(scan);
                        self.jobs_for = system;
                    } else {
                        self.jobs_loaded = false;
                    }
                }
                Ok(Reply::Results(system, scan)) => {
                    // An answer for a system the person has since left is dropped, not shown under the wrong one.
                    if system == self.research.system {
                        self.results = Some(scan);
                        self.results_for = system;
                    } else {
                        self.results_loaded = false;
                    }
                }
                Ok(Reply::HelperChecked(Err(message))) => {
                    self.watching = false;
                    self.bridge = Err(message);
                }
                Ok(Reply::HelperChecked(Ok(()))) => {}
                Ok(Reply::HelperUpdated(update)) => {
                    use archivefs_core::rosetta_bridge::HelperUpdate;
                    self.relocate();
                    self.job_checked = false;
                    self.note(match update {
                        HelperUpdate::Installed(names) => {
                            format!("Research tools updated: {}", names.join(", "))
                        }
                        HelperUpdate::AlreadyCurrent => {
                            "The research tools were already current".to_string()
                        }
                        HelperUpdate::KeptNewer(v) => format!(
                            "Your research tools (version {v}) are newer than the ones in this EmuWiz, so they were kept"
                        ),
                    });
                }
                Ok(Reply::Started(id)) => {
                    self.activity.clear();
                    self.status = JobStatus::default();
                    self.watching = true;
                    self.seen_running = false;
                    self.started_at = Some(Instant::now());
                    self.last_status = None;
                    self.note(format!("Research started ({id})"));
                }
                Ok(Reply::Status(s)) => {
                    self.status_in_flight = false;
                    self.activity.extend(s.lines.iter().cloned());
                    while self.activity.len() > KEEP_LINES {
                        self.activity.pop_front();
                    }
                    self.seen_running |= matches!(s.state.as_str(), "running" | "paused");
                    // The worker takes a moment to start: "idle" right after Start is not "finished".
                    let settled = self.seen_running
                        || self
                            .started_at
                            .is_none_or(|t| t.elapsed() > Duration::from_secs(10));
                    let finished = s.state == "finished" || s.state == "idle";
                    if finished && settled && self.watching {
                        self.watching = false;
                        self.compare_loaded = false;
                        self.results_loaded = false;
                        self.jobs_loaded = false;
                        if self.seen_running {
                            // The job may have taken its pictures again.
                            self.pictures.clear();
                            self.note("Research finished");
                        }
                    }
                    self.status = JobStatus {
                        lines: Vec::new(),
                        ..s
                    };
                }
            }
        }
        // Keep the list of profiles and systems fresh without a button.
        if self.bridge.is_ok() && !self.profiles_loaded && self.busy == 0 {
            self.profiles_loaded = true; // set now so a failure does not retry every frame
            self.spawn(ctx, |b| b.providers().map(Reply::Profiles));
        }
        if self.bridge.is_ok() && self.systems.is_empty() && self.busy == 0 {
            self.spawn(ctx, |b| b.systems().map(Reply::Systems));
        }
        // A job started earlier (before this window was opened or after it was restarted) keeps running in its own
        // process: look once, and if it is running, follow it instead of showing a Start button that would be refused.
        if self.bridge.is_ok() && !self.job_checked {
            self.job_checked = true;
            self.watching = true;
            self.started_at = None;
            // A stale helper outside this repository must not be used silently.
            self.spawn(ctx, |b| {
                Ok(Reply::HelperChecked(
                    b.check_version().map_err(|e| e.to_string()),
                ))
            });
        }
        // Follow a running job.
        if self.watching && !self.status_in_flight {
            let due = self.last_status.is_none_or(|t| t.elapsed() >= POLL_EVERY);
            if due {
                self.last_status = Some(Instant::now());
                self.status_in_flight = true;
                let from = self.status.next_line;
                self.spawn(ctx, move |b| b.job_status(from).map(Reply::Status));
            }
        }
        if self.watching {
            ctx.request_repaint_after(POLL_EVERY);
        }
    }

    pub fn start(&mut self, ctx: &egui::Context, request: JobRequest) {
        self.spawn(ctx, move |b| b.job_start(&request).map(Reply::Started));
    }
    pub fn pause(&mut self, ctx: &egui::Context) {
        self.spawn(ctx, |b| {
            b.job_pause()
                .map(|_| Reply::Done("Pausing after the current step"))
        });
    }
    pub fn resume(&mut self, ctx: &egui::Context) {
        self.spawn(ctx, |b| b.job_resume().map(|_| Reply::Done("Resumed")));
    }
    pub fn stop(&mut self, ctx: &egui::Context) {
        self.spawn(ctx, |b| {
            b.job_stop()
                .map(|_| Reply::Done("Stopping after the current step"))
        });
    }
    /// Reads one picture beside a record, once, away from the window's thread.
    pub fn want_picture(&mut self, ctx: &egui::Context, key: &str, name: &str) {
        let id = (key.to_string(), name.to_string());
        if self.bridge.is_err() || self.pictures.contains_key(&id) {
            return;
        }
        // A long list scrolled through does not keep every picture for ever.
        if self.pictures.len() >= MAX_PICTURES {
            self.pictures.retain(|_, p| p.is_none());
        }
        self.pictures.insert(id.clone(), None);
        self.spawn(ctx, move |b| {
            let image = b
                .collection_root()
                .ok_or_else(|| "the research folder could not be found".to_string())
                .and_then(|root| archivefs_core::research_job::read_picture(&root, &id.0, &id.1))
                .and_then(|bytes| screen_picture(&bytes));
            Ok(Reply::Picture(id.0, id.1, image))
        });
    }
    /// Records or takes back the person's own confirmation; the answer, also a refusal, comes back to that finding.
    pub fn confirm_finding(&mut self, ctx: &egui::Context, key: String, id: String, yes: bool) {
        self.confirm_answer = Some((key.clone(), id.clone(), "Saving…".into()));
        self.spawn(ctx, move |b| {
            let answer = b.finding_confirm(&key, &id, yes).map_err(|e| e.to_string());
            Ok(Reply::Confirmed(key, id, answer))
        });
    }
    pub fn running(&self) -> bool {
        matches!(self.status.state.as_str(), "running" | "paused") || self.watching
    }
}
