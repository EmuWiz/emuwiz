//! "Open it once": the step between an emulator EmuWiz downloaded and Play.
//!
//! A downloaded emulator has no settings until it was opened once, and Play
//! needs them. Such a copy has no card of its own yet, so the step stands at
//! the top of the Emulators page and of Emulator Setup. It is there only while
//! Play's own check finds no settings, and never for an emulator the person
//! installed or chose.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use archivefs_core::emulator_coverage::{FetchedCopy, is_bulk_fetchable, startup_software_note};
use archivefs_core::emulator_install_choice::same_program;
use archivefs_core::emulator_lifecycle::EmulatorLifecycleProjection;
use archivefs_core::launch::process_spawn::WatchedProcess;
use eframe::egui;

use super::App;
use super::routes::{Route, Section};
use crate::ui::page_kit;

/// One emulator being opened once: held here until it is closed (EmuWiz
/// neither waits for it nor stops it).
enum Opened {
    Opening,
    Open(WatchedProcess),
    Closed,
    Failed(String),
}

type OpenedMap = BTreeMap<String, Opened>;

static OPENED: Mutex<OpenedMap> = Mutex::new(BTreeMap::new());

thread_local! {
    // Counted and read by the window's own thread only.
    static CHANGES: Cell<u64> = const { Cell::new(0) };
}

/// How often a downloaded emulator was closed, or its settings came or went:
/// part of what the Library's remembered Play answers depend on. Opening an
/// emulator changes no choice and no setting of EmuWiz, so nothing else tells
/// the Library to ask again.
pub(super) fn change_count() -> u64 {
    CHANGES.with(Cell::get)
}

pub(super) fn count_change() {
    CHANGES.with(|count| count.set(count.get() + 1));
}

/// The emulators closed since the last call. Asked on every frame of every
/// page, so it does not matter where the person went meanwhile.
pub(super) fn closed_now(context: &egui::Context) -> Vec<String> {
    let Ok(mut opened) = OPENED.lock() else {
        return Vec::new();
    };
    let closed = settle(&mut opened);
    if opened.values().any(|one| matches!(one, Opened::Open(_))) {
        context.request_repaint_after(Duration::from_millis(500));
    }
    closed
}

fn settle(opened: &mut OpenedMap) -> Vec<String> {
    let mut closed = Vec::new();
    for (emulator, one) in opened.iter_mut() {
        if let Opened::Open(process) = one
            && process.poll().is_some()
        {
            *one = Opened::Closed;
            closed.push(emulator.clone());
        }
    }
    closed
}

/// Whether the step is for this copy: EmuWiz downloaded it, Play finds no
/// settings, and the person neither has nor chose another copy.
fn offered(
    copy: &FetchedCopy,
    lifecycle: &[EmulatorLifecycleProjection],
    chosen: Option<&Path>,
) -> bool {
    let program = Path::new(&copy.program);
    let another = lifecycle
        .iter()
        .filter(|projection| projection.emulator_id.eq_ignore_ascii_case(&copy.emulator))
        .flat_map(|projection| &projection.installations)
        .any(|installation| {
            super::native_workflows::lifecycle_executable_path(&installation.exact_binding)
                .is_none_or(|path| !same_program(path, program))
        });
    !copy.has_settings
        && !copy.settings_refused
        && is_bulk_fetchable(&copy.emulator)
        && !another
        && chosen.is_none_or(|path| same_program(path, program))
}

#[derive(Debug, PartialEq, Eq)]
enum Pressed {
    Open(String),
    BiosSetup,
}

fn show_copies(
    ui: &mut egui::Ui,
    copies: &[FetchedCopy],
    lifecycle: &[EmulatorLifecycleProjection],
    chosen: &BTreeMap<String, PathBuf>,
    opened: &OpenedMap,
    in_doubt: bool,
) -> Option<Pressed> {
    let mut pressed = None;
    for copy in copies {
        let name = &copy.emulator;
        if super::setup_target::hides(ui.ctx(), name) {
            continue;
        }
        let id = name.to_ascii_lowercase();
        let state = opened.get(&id);
        let running = matches!(state, Some(Opened::Opening | Opened::Open(_)));
        let done = matches!(state, Some(Opened::Closed)) && copy.has_settings;
        if !running && !done && !offered(copy, lifecycle, chosen.get(&id).map(PathBuf::as_path)) {
            continue;
        }
        let card = egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            if done {
                ui.strong(format!("{name} has made its settings"));
                if let Some(note) = startup_software_note(name) {
                    ui.label(note);
                    if page_kit::secondary_button(ui, "Open BIOS Setup").clicked() {
                        pressed = Some(Pressed::BiosSetup);
                    }
                } else {
                    ui.label("Play can use it now.");
                }
                return;
            }
            ui.strong(format!("{name}: one more step before you can play"));
            if in_doubt && matches!(state, Some(Opened::Closed)) {
                ui.label("It was closed. Checking its settings…");
                return;
            }
            if running {
                if matches!(state, Some(Opened::Opening)) {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label("Opening it…");
                    });
                } else if copy.has_settings {
                    ui.label(format!(
                        "{name} is open and has made its settings. Close it when you are done."
                    ));
                } else {
                    ui.label(format!(
                        "{name} is open. Finish its own first questions, if it asks any, then close it."
                    ));
                }
                return;
            }
            let label = match state {
                Some(Opened::Closed) => {
                    ui.label(format!(
                        "{name} was closed before it had made its settings. Open it again, finish its first questions, then close it."
                    ));
                    format!("Open {name} again")
                }
                Some(Opened::Failed(reason)) => {
                    ui.colored_label(
                        ui.visuals().error_fg_color,
                        format!("{name} did not open: {reason}"),
                    );
                    "Try again".to_owned()
                }
                _ => {
                    ui.label(format!(
                        "EmuWiz downloaded {name}, but it has never been opened. Open it once so it can make its settings, then close it."
                    ));
                    format!("Open {name} once to set it up")
                }
            };
            if page_kit::primary_button(ui, &label).clicked() {
                pressed = Some(Pressed::Open(id.clone()));
            }
            ui.label(
                egui::RichText::new(format!("Its program: {}", copy.program)).size(page_kit::SMALL),
            );
        });
        // "Set up emulator" on a game leads here when this is what is missing.
        super::setup_target::reveal(ui, name, card.response.rect);
        ui.add_space(page_kit::GAP);
    }
    pressed
}

fn open(emulator: String, context: egui::Context) {
    if let Ok(mut opened) = OPENED.lock() {
        opened.insert(emulator.clone(), Opened::Opening);
    }
    std::thread::spawn(move || {
        let result = archivefs_core::app_dirs::data_dir()
            .map_err(|error| error.to_string())
            .and_then(|root| {
                archivefs_core::managed_emulator_install::first_start::open_fetched_once(
                    &root, &emulator,
                )
            });
        if let Ok(mut opened) = OPENED.lock() {
            opened.insert(
                emulator,
                match result {
                    Ok(process) => Opened::Open(process),
                    Err(reason) => Opened::Failed(reason),
                },
            );
        }
        context.request_repaint();
    });
}

impl App {
    /// Nothing is shown before the first setup check answered: whether the
    /// person has another copy is not known until then.
    pub(super) fn fetched_first_start_section(&self, ui: &mut egui::Ui) -> Option<Route> {
        let environment = self.environment.as_ref()?;
        super::emulator_coverage_panel::look_at_fetched_copies(ui.ctx());
        let copies = super::emulator_coverage_panel::fetched_copies()?;
        let in_doubt = super::emulator_coverage_panel::fetched_copies_in_doubt();
        let chosen: BTreeMap<String, PathBuf> = copies
            .iter()
            .filter(|copy| !copy.has_settings)
            .map(|copy| copy.emulator.to_ascii_lowercase())
            .filter_map(|id| {
                super::native_workflows::chosen_program_cached(ui, &id).map(|path| (id, path))
            })
            .collect();
        let pressed = {
            let opened = OPENED.lock().ok()?;
            show_copies(
                ui,
                &copies,
                &environment.lifecycle,
                &chosen,
                &opened,
                in_doubt,
            )
        };
        match pressed? {
            Pressed::Open(emulator) => {
                open(emulator, ui.ctx().clone());
                None
            }
            Pressed::BiosSetup => Some(Route::Section(Section::Firmware)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PROGRAM: &str = "/data/emulators/x/x.AppImage";

    fn copy(emulator: &str, has_settings: bool) -> FetchedCopy {
        FetchedCopy {
            emulator: emulator.into(),
            program: PROGRAM.into(),
            has_settings,
            settings_refused: false,
        }
    }

    fn drawn(copies: &[FetchedCopy], chosen: Option<&str>, opened: &OpenedMap) -> String {
        let context = egui::Context::default();
        let chosen: BTreeMap<String, PathBuf> = chosen
            .map(|path| ("ppsspp".to_owned(), PathBuf::from(path)))
            .into_iter()
            .collect();
        let output = context.run(egui::RawInput::default(), |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_copies(ui, copies, &[], &chosen, opened, false);
            });
        });
        crate::transaction_outcome::test_support::rendered_text(&output)
    }

    #[test]
    fn a_downloaded_emulator_without_settings_gets_the_step() {
        for name in ["PPSSPP", "PCSX2", "RPCS3", "xemu"] {
            let text = drawn(&[copy(name, false)], None, &BTreeMap::new());
            assert!(
                text.contains(&format!("Open {name} once to set it up")),
                "{text}"
            );
            assert!(text.contains(PROGRAM), "{text}");
        }
    }

    #[test]
    fn the_step_is_not_shown_once_settings_exist_or_for_the_persons_own_copy() {
        let none = BTreeMap::new();
        assert_eq!(drawn(&[copy("PPSSPP", true)], None, &none).trim(), "");
        // The person chose another program.
        let own = Some("/usr/bin/PPSSPPSDL");
        assert_eq!(drawn(&[copy("PPSSPP", false)], own, &none).trim(), "");
        // The person chose this very copy: still offered.
        assert!(drawn(&[copy("PPSSPP", false)], Some(PROGRAM), &none).contains("once"));
        // A settings folder EmuWiz will not use is not "no settings".
        let mut refused = copy("PPSSPP", false);
        refused.settings_refused = true;
        assert_eq!(drawn(&[refused], None, &none).trim(), "");
        // Downloaded, but Play would not start this copy.
        assert_eq!(drawn(&[copy("Flycast", false)], None, &none).trim(), "");
    }

    #[test]
    fn closing_it_half_way_offers_the_step_again() {
        let opened = BTreeMap::from([("ppsspp".to_owned(), Opened::Closed)]);
        let text = drawn(&[copy("PPSSPP", false)], None, &opened);
        assert!(text.contains("before it had made its settings"), "{text}");
        assert!(text.contains("Open PPSSPP again"), "{text}");
    }

    #[test]
    fn afterwards_it_names_what_is_still_missing_and_only_then() {
        let opened = BTreeMap::from([
            ("ppsspp".to_owned(), Opened::Closed),
            ("pcsx2".to_owned(), Opened::Closed),
        ]);
        let psp = drawn(&[copy("PPSSPP", true)], None, &opened);
        assert!(psp.contains("Play can use it now."), "{psp}");
        assert!(!psp.contains("BIOS"), "{psp}");
        let ps2 = drawn(&[copy("PCSX2", true)], None, &opened);
        assert!(ps2.contains("Open BIOS Setup"), "{ps2}");
        assert!(!ps2.contains("Play can use it now."), "{ps2}");
    }

    #[cfg(unix)]
    #[test]
    fn a_closed_emulator_is_reported_once() {
        use archivefs_core::launch::process_spawn::{
            PreparedProcessCommand, spawn_watched_process,
        };
        let process = spawn_watched_process(&PreparedProcessCommand {
            executable: "/bin/true".into(),
            arguments: Vec::new(),
            working_directory: None,
        })
        .unwrap();
        let mut opened = BTreeMap::from([("xemu".to_owned(), Opened::Open(process))]);
        let start = std::time::Instant::now();
        let closed = loop {
            let closed = settle(&mut opened);
            if !closed.is_empty() {
                break closed;
            }
            assert!(start.elapsed() < Duration::from_secs(20));
            std::thread::sleep(Duration::from_millis(20));
        };
        assert_eq!(closed, ["xemu"]);
        assert!(settle(&mut opened).is_empty());
    }
}
