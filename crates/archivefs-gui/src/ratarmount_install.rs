//! "Install Ratarmount": the one question, the install on a worker, the
//! harmless look whether it starts, and Undo. Ratarmount is the tool that lets
//! EmuWiz play straight from ZIP, 7z and RAR files; it is not an emulator and
//! is kept apart from them (EmuWiz's own `tools` folder).
//!
//! Nothing is downloaded before the person presses Install, and nothing here
//! runs on the window's thread except drawing.
use archivefs_core::emulator_download::ratarmount as tool;
use archivefs_core::emulator_download::{EmulatorDownloadOptions, HttpsEmulatorDownloadTransport};
use eframe::egui;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// The look whether the installed program starts at all.
const LOOK_LIMIT: Duration = Duration::from_secs(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Outcome {
    /// Installed, checked, and it answers with this version line.
    Ready(String),
    /// Installed and checked, but it does not start here: Undo is offered.
    DoesNotStart(String),
    Failed(String),
    Removed,
    RemoveRefused(String),
}

enum Stage {
    Idle,
    Looking(Receiver<Result<tool::Offer, String>>),
    Asking(Box<tool::Offer>),
    Installing(Receiver<Outcome>),
    Removing(Receiver<Outcome>),
    Told(Outcome),
}

pub(crate) struct Flow {
    stage: Stage,
    installed: bool,
}

std::thread_local! {
    static FLOW: std::cell::RefCell<Flow> = std::cell::RefCell::new(Flow::default());
    static STATUS: std::cell::RefCell<Status> = const { std::cell::RefCell::new(Status::Unknown) };
}

/// Whether, and which version of, the Ratarmount EmuWiz installed is there:
/// read on a worker, never on the window's thread.
enum Status {
    Unknown,
    Reading(Receiver<Option<String>>),
    Known(Option<String>),
}

/// "Install Ratarmount" was pressed.
pub(crate) fn start(context: &egui::Context) {
    FLOW.with_borrow_mut(|flow| flow.start(context));
}

/// Draws the open step; call it every frame.
pub(crate) fn show(context: &egui::Context) {
    FLOW.with_borrow_mut(|flow| flow.show(context));
}

/// True once after an install that started: the game is checked again.
pub(crate) fn take_installed() -> bool {
    FLOW.with_borrow_mut(Flow::take_installed)
}

/// The one line in Setup where Ratarmount's state is shown: what EmuWiz
/// installed, its version, and Remove (with the same checks as Undo).
pub(crate) fn show_entry(ui: &mut egui::Ui) {
    let context = ui.ctx().clone();
    let known = STATUS.with_borrow_mut(|status| {
        if let Status::Reading(receiver) = status
            && let Ok(version) = receiver.try_recv()
        {
            *status = Status::Known(version);
        }
        if matches!(status, Status::Unknown) {
            let (sender, receiver) = channel();
            let wake = context.clone();
            std::thread::spawn(move || {
                let version = archivefs_core::app_dirs::data_dir()
                    .ok()
                    .and_then(|data| tool::installed_version(&tool::install_root(&data)));
                let _ = sender.send(version);
                wake.request_repaint();
            });
            *status = Status::Reading(receiver);
        }
        match status {
            Status::Known(version) => version.clone(),
            _ => None,
        }
    });
    if let Some(version) = known {
        ui.horizontal(|ui| {
            ui.label(format!("Installed by EmuWiz, version {version}."));
            if ui.button("Remove").clicked() {
                FLOW.with_borrow_mut(|flow| flow.remove(&context));
            }
        });
    }
}

/// The state shown above is read again after anything that changed it.
fn state_changed() {
    STATUS.with_borrow_mut(|status| *status = Status::Unknown);
}

impl Default for Flow {
    fn default() -> Self {
        Self {
            stage: Stage::Idle,
            installed: false,
        }
    }
}

/// The question, in plain words. It names what the program is for, its size,
/// where it comes from, where it goes and that no administrator rights are
/// needed.
pub(crate) fn question(offer: &tool::Offer, folder: &str) -> String {
    let size = offer.size_bytes.map_or_else(
        || "its size is shown while it downloads".to_string(),
        |bytes| format!("about {} MB", bytes.div_ceil(1_000_000)),
    );
    format!(
        "Ratarmount is a free program that lets EmuWiz play games straight from ZIP, 7z and RAR files without unpacking them.\n\n\
         EmuWiz will download {} ({size}) from the Ratarmount project's own page, {}, check it against the SHA-256 checksum the project publishes, and keep it in EmuWiz's own folder, {folder}. No administrator rights are needed. A Ratarmount you already have is never changed, and you can remove this one again.",
        offer.plan.asset_name, offer.plan.project_url
    )
}

impl Flow {
    /// "Install Ratarmount" was pressed: look at the release (read-only).
    pub(crate) fn start(&mut self, context: &egui::Context) {
        if !matches!(self.stage, Stage::Idle | Stage::Told(_)) {
            return;
        }
        let (sender, receiver) = channel();
        let context = context.clone();
        std::thread::spawn(move || {
            let answer = archivefs_core::app_dirs::data_dir()
                .map_err(|error| error.to_string())
                .and_then(|data| {
                    tool::resolve_plan(
                        &tool::install_root(&data),
                        &HttpsEmulatorDownloadTransport::new(),
                        &EmulatorDownloadOptions::default(),
                    )
                    .map_err(|error| error.to_string())
                });
            let _ = sender.send(answer);
            context.request_repaint();
        });
        self.stage = Stage::Looking(receiver);
    }

    /// True once, after Ratarmount was installed and starts: the game is checked again.
    pub(crate) fn take_installed(&mut self) -> bool {
        std::mem::take(&mut self.installed)
    }

    fn install(&mut self, context: &egui::Context, offer: &tool::Offer) {
        let plan = offer.plan.clone();
        let (sender, receiver) = channel();
        let context = context.clone();
        std::thread::spawn(move || {
            let outcome = match archivefs_core::app_dirs::data_dir() {
                Err(error) => Outcome::Failed(error.to_string()),
                Ok(data) => {
                    let root = tool::install_root(&data);
                    match tool::install(
                        &root,
                        &plan,
                        &HttpsEmulatorDownloadTransport::new(),
                        &EmulatorDownloadOptions::default(),
                    ) {
                        Err(error) => Outcome::Failed(error.to_string()),
                        Ok(receipt) => {
                            match tool::start_look(&receipt.installed_path, LOOK_LIMIT) {
                                tool::StartLook::Starts(version) => Outcome::Ready(version),
                                tool::StartLook::DoesNotStart(why) => Outcome::DoesNotStart(why),
                            }
                        }
                    }
                }
            };
            let _ = sender.send(outcome);
            context.request_repaint();
        });
        self.stage = Stage::Installing(receiver);
    }

    pub(crate) fn remove(&mut self, context: &egui::Context) {
        let (sender, receiver) = channel();
        let context = context.clone();
        std::thread::spawn(move || {
            let outcome = match archivefs_core::app_dirs::data_dir() {
                Err(error) => Outcome::RemoveRefused(error.to_string()),
                Ok(data) => {
                    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
                    match tool::remove(&tool::install_root(&data), &mounts) {
                        Ok(()) => Outcome::Removed,
                        Err(refusal) => Outcome::RemoveRefused(refusal.sentence()),
                    }
                }
            };
            archivefs_core::archive_mount_stage::look_for_ratarmount_again();
            let _ = sender.send(outcome);
            context.request_repaint();
        });
        self.stage = Stage::Removing(receiver);
    }

    /// Draws whatever step is open; call it every frame.
    pub(crate) fn show(&mut self, context: &egui::Context) {
        match &self.stage {
            Stage::Looking(receiver) => match receiver.try_recv() {
                Ok(Ok(offer)) => self.stage = Stage::Asking(Box::new(offer)),
                Ok(Err(why)) => {
                    self.stage = Stage::Told(Outcome::Failed(format!(
                        "EmuWiz could not find a Ratarmount it can install safely: {why}. Nothing was downloaded."
                    )));
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(_) => self.stage = Stage::Idle,
            },
            Stage::Installing(receiver) | Stage::Removing(receiver) => match receiver.try_recv() {
                Ok(outcome) => {
                    state_changed();
                    if matches!(outcome, Outcome::Ready(_)) {
                        archivefs_core::archive_mount_stage::look_for_ratarmount_again();
                        self.installed = true;
                    }
                    self.stage = Stage::Told(outcome);
                }
                Err(std::sync::mpsc::TryRecvError::Empty) => {}
                Err(_) => self.stage = Stage::Idle,
            },
            _ => {}
        }
        let mut next = None;
        let mut install = None;
        let mut remove = false;
        let window = |title: &str| {
            egui::Window::new(title)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, egui::Vec2::ZERO)
                .max_width(520.0)
        };
        match &self.stage {
            Stage::Idle => {}
            Stage::Looking(_) => {
                window("Install Ratarmount").show(context, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Looking at the official release…");
                    });
                });
            }
            Stage::Asking(offer) => {
                let folder = archivefs_core::app_dirs::data_dir()
                    .map(|data| tool::install_root(&data).display().to_string())
                    .unwrap_or_else(|_| "its own data folder".into());
                window("Install Ratarmount?").show(context, |ui| {
                    ui.label(question(offer, &folder));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if ui.button("Install Ratarmount").clicked() {
                            install = Some(offer.clone());
                        }
                        if ui.button("Not now").clicked() {
                            next = Some(Stage::Idle);
                        }
                    });
                });
            }
            Stage::Installing(_) => {
                window("Install Ratarmount").show(context, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Downloading, checking and trying it…");
                    });
                });
            }
            Stage::Removing(_) => {
                window("Remove Ratarmount").show(context, |ui| {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Removing what EmuWiz installed…");
                    });
                });
            }
            Stage::Told(outcome) => {
                window("Ratarmount").show(context, |ui| {
                    ui.label(told(outcome));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        if matches!(outcome, Outcome::DoesNotStart(_))
                            && ui.button("Undo: remove it again").clicked()
                        {
                            remove = true;
                        }
                        if ui.button("Close").clicked() {
                            next = Some(Stage::Idle);
                        }
                    });
                });
            }
        }
        if let Some(offer) = install {
            self.install(context, &offer);
        } else if remove {
            self.remove(context);
        } else if let Some(stage) = next {
            self.stage = stage;
        }
    }
}

/// What the person is told when a step has ended.
pub(crate) fn told(outcome: &Outcome) -> String {
    match outcome {
        Outcome::Ready(version) => format!(
            "Ratarmount is installed and starts ({version}). EmuWiz can now play from archives; this game is being checked again."
        ),
        Outcome::DoesNotStart(why) => format!(
            "Ratarmount was downloaded and checked, but it does not start on this computer: {why}. Nothing else was changed. You can remove it again."
        ),
        Outcome::Failed(why) => format!("Ratarmount was not installed: {why}"),
        Outcome::Removed => {
            "Ratarmount was removed. Only what EmuWiz installed was taken away.".into()
        }
        Outcome::RemoveRefused(why) => why.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::emulator_download::{
        EmulatorDistribution, EmulatorDownloadPlan, ReleaseSelectionPolicy,
    };

    fn offer(size: Option<u64>) -> tool::Offer {
        tool::Offer {
            plan: EmulatorDownloadPlan {
                asset_size: None,
                emulator_id: "ratarmount".into(),
                display_name: "Ratarmount".into(),
                distribution: EmulatorDistribution::GithubAppImage,
                official_project: "Ratarmount".into(),
                project_url: tool::PROJECT_URL.into(),
                release_tag: "v1.3.0".into(),
                release_name: None,
                asset_name: "ratarmount-1.3.0-x86_64.AppImage".into(),
                asset_url: "https://github.com/mxmlnkn/ratarmount/releases/download/v1.3.0/ratarmount-1.3.0-x86_64.AppImage".into(),
                expected_sha256: Some("0".repeat(64)),
                upstream_digest: None,
                destination_path: "/data/tools/emulators/ratarmount/ratarmount.AppImage".into(),
                selection_policy: ReleaseSelectionPolicy::default(),
                replaces_existing_managed: false,
            },
            size_bytes: size,
        }
    }

    #[test]
    fn the_question_names_the_purpose_size_source_place_and_that_no_administrator_is_needed() {
        let text = question(
            &offer(Some(95_988_216)),
            "/home/user/.local/share/emuwiz/tools",
        );
        for part in [
            "play games straight from ZIP, 7z and RAR files",
            "ratarmount-1.3.0-x86_64.AppImage",
            "about 96 MB",
            "https://github.com/mxmlnkn/ratarmount",
            "SHA-256",
            "/home/user/.local/share/emuwiz/tools",
            "No administrator rights are needed",
            "A Ratarmount you already have is never changed",
        ] {
            assert!(text.contains(part), "{part}: {text}");
        }
        assert!(question(&offer(None), "/x").contains("shown while it downloads"));
    }

    #[test]
    fn a_program_that_does_not_start_is_said_plainly_with_undo_and_no_green() {
        let told = told(&Outcome::DoesNotStart(
            "it needs FUSE (libfuse2), which this computer does not have".into(),
        ));
        assert!(told.contains("does not start"), "{told}");
        assert!(told.contains("FUSE"), "{told}");
        assert!(told.contains("remove it again"), "{told}");
        // Only a program that answered turns the card green: the flag is set
        // for Ready alone.
        let mut flow = Flow {
            stage: Stage::Told(Outcome::DoesNotStart("x".into())),
            installed: false,
        };
        assert!(!flow.take_installed());
    }
}
