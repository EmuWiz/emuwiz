//! How a computer game takes its keys and shows its picture, on its Launch
//! page. What is chosen is kept with the game's private copy and is set up in
//! RetroArch for that copy alone when it is played.

use super::{App, library::Game};
use crate::ui::theme;
use archivefs_core::emulator_environment::retroarch::ProfileRef;
use archivefs_core::launch::computer_play::{
    CHANGING_DISKS, Choice, Controls, FileState, GameOptions, PORTS, Play, applies,
    game_options_before_play, has_80_columns, has_joystick_ports, saves_kept_with_copy,
};
use archivefs_core::save_snapshots::kept_copies::{self, Folders};
use eframe::egui;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

#[derive(Default)]
pub(super) struct State {
    shown: Option<PathBuf>,
    /// Launches finished when it was read: a launch can find the game's own
    /// RetroArch options, so it is read again after one.
    launches: u64,
    doing: Option<(PathBuf, Receiver<Result<Play, String>>)>,
    play: Option<Result<Play, String>>,
    /// The RetroArch settings and core Play would use, when it was read.
    core: Option<(ProfileRef, String)>,
    /// When it was last read while a launch was being prepared.
    read_in_launch: Option<std::time::Instant>,
    /// To be read again, keeping what is shown until then.
    again_quietly: bool,
}

/// How often what the game is played with is read again while a launch is
/// being prepared, so the game's own options show once they are found.
const WHILE_LAUNCHING: std::time::Duration = std::time::Duration::from_secs(2);

/// Reads what the game is played with, after keeping `choice` if there is one.
/// On a thread: the disk may be on a drive that is slow to answer.
/// Before the game is first played, its own RetroArch options are looked
/// for with the settings and core Play would use (`core`), where the launch
/// planner has settled them.
fn start(
    state: &mut State,
    context: &egui::Context,
    game: &Path,
    choice: Option<Choice>,
    core: Option<(ProfileRef, String)>,
) {
    let (sender, receiver) = channel();
    let (path, context) = (game.to_path_buf(), context.clone());
    let started = std::thread::Builder::new()
        .name("computer-play".into())
        .spawn(move || {
            let play = Folders::in_use().and_then(|folders| {
                if let Some(choice) = choice {
                    kept_copies::choose_play(&folders, &path, choice)?;
                }
                let mut play = kept_copies::play_of(&folders, &path)?;
                if play.game_options.is_none()
                    && let Some((profile, core)) = &core
                {
                    play.game_options = game_options_before_play(&path, profile, core);
                }
                Ok(play)
            });
            drop(sender.send(play));
            context.request_repaint();
        });
    // A thread that could not start leaves the receiver disconnected.
    drop(started);
    state.doing = Some((game.to_path_buf(), receiver));
}

/// After a launch has finished, what the game is played with is read again:
/// the launch can have found the game's own RetroArch options.
fn read_again_after_launches(state: &mut State, launches: u64) {
    if state.launches != launches {
        state.launches = launches;
        state.shown = None;
    }
}

/// Read again when the settings or core Play would use change, and every
/// [`WHILE_LAUNCHING`] while a launch is prepared and none have been found:
/// the warning then shows during it, not only at the next visit.
fn read_again_while_launching(
    state: &mut State,
    core: &Option<(ProfileRef, String)>,
    launching: bool,
    now: std::time::Instant,
) {
    if state.core != *core {
        state.core.clone_from(core);
        state.shown = None;
    }
    let found = matches!(&state.play, Some(Ok(play)) if play.game_options.is_some());
    if !launching || found {
        state.read_in_launch = None;
        return;
    }
    match state.read_in_launch {
        Some(when) if now.duration_since(when) < WHILE_LAUNCHING => {}
        _ => {
            state.read_in_launch = Some(now);
            state.again_quietly = true;
        }
    }
}

pub(super) fn show(app: &mut App, ui: &mut egui::Ui, game: &Game) {
    let path = game.archive.absolute_path.clone();
    if cfg!(test) || !applies(&game.platform, &path) {
        return;
    }
    let workflows = app.native_workflows.as_ref();
    let launches = workflows.map_or(0, |workflows| workflows.launches_finished());
    let launching = workflows.is_some_and(|workflows| workflows.launch_active());
    let core =
        workflows.and_then(|workflows| workflows.selected_retroarch_core(game.archive.id, &path));
    let state = &mut *app.saves_states.play;
    read_again_after_launches(state, launches);
    read_again_while_launching(state, &core, launching, std::time::Instant::now());
    if launching {
        ui.ctx().request_repaint_after(WHILE_LAUNCHING);
    }
    if let Some((of, receiver)) = &state.doing {
        let done = match receiver.try_recv() {
            Ok(play) => Some(play),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err("the step did not finish".into())),
        };
        if let Some(play) = done {
            state.play = (*of == path).then_some(play);
            state.doing = None;
        }
    }
    let other = state.shown.as_ref() != Some(&path);
    if (other || state.again_quietly) && state.doing.is_none() {
        state.again_quietly = false;
        if other {
            state.shown = Some(path.clone());
            state.play = None;
        }
        start(state, ui.ctx(), &path, None, core.clone());
    }
    if state.shown.as_ref() != Some(&path) {
        return;
    }
    let mut again = false;
    let chosen = bounded_box(ui, &path, |ui| match &state.play {
        None => {
            ui.weak("Checking how this game is played…");
            None
        }
        Some(Err(error)) => {
            ui.colored_label(
                theme::warning(ui),
                format!("How this game is played could not be read or kept: {error}"),
            );
            again = ui.button("Try again").clicked();
            None
        }
        Some(Ok(play)) => {
            ui.add_enabled_ui(state.doing.is_none(), |ui| {
                choices(ui, play, &game.platform)
            })
            .inner
        }
    });
    ui.add_space(theme::SPACE_SM);
    if again {
        state.shown = None;
    }
    if let Some(choice) = chosen {
        start(state, ui.ctx(), &path, Some(choice), core);
    }
}

/// The most of the Launch page's remaining height this box may take. The
/// readiness list below it scrolls in what is left, so an unbounded box (an
/// unknown game's full explanation) squeezed that list to nothing at
/// 1600x1000 (#753 acceptance).
const BOX_SHARE: f32 = 0.4;
/// Below this the box would be too short to read; it then scrolls.
const BOX_MIN_HEIGHT: f32 = 120.0;

/// The box, scrolling inside at most [`BOX_SHARE`] of the height left.
fn bounded_box<R>(ui: &mut egui::Ui, path: &Path, content: impl FnOnce(&mut egui::Ui) -> R) -> R {
    let max_height = (ui.available_height() * BOX_SHARE).max(BOX_MIN_HEIGHT);
    egui::Frame::group(ui.style())
        .show(ui, |ui| {
            egui::ScrollArea::vertical()
                .min_scrolled_height(200.0)
                .id_salt(("computer-play-box", path))
                .max_height(max_height)
                .auto_shrink([false, true])
                .show(ui, content)
                .inner
        })
        .inner
}

/// Said for a game whose saves are kept with its private copy.
const SAVES_WITH_COPY: &str = "What the game saves to its disks is kept with its private copy, \
    for this game alone, and backed up with it. Your original disks are never written to. It is \
    played with RetroArch's Caprice32 (cap32) core, which keeps saves this way.";

fn choices(ui: &mut egui::Ui, play: &Play, platform: &str) -> Option<Choice> {
    let screens = has_80_columns(platform);
    let ports = has_joystick_ports(platform);
    let mut choice = play.choice;
    match &play.known {
        Some((name, _)) => {
            ui.strong(format!("EmuWiz knows this game: {name}"));
            ui.label("Played in RetroArch, it is set up by itself, for this game alone. You can choose otherwise here.");
        }
        None if play.controls().is_none() => {
            ui.strong("How do you play this game?");
            ui.label("EmuWiz does not know this game, so it is played with a joystick until you choose otherwise. Your choice is remembered for this game alone.");
        }
        None => {
            ui.strong("How this game is played");
        }
    }
    let unset = "EmuWiz's choice";
    ui.horizontal_wrapped(|ui| {
        ui.label("Controls:");
        ui.radio_value(&mut choice.controls, None, unset);
        ui.radio_value(&mut choice.controls, Some(Controls::Keyboard), "Keyboard");
        ui.radio_value(&mut choice.controls, Some(Controls::Joystick), "Joystick");
    });
    if ports {
        ui.horizontal_wrapped(|ui| {
            ui.label("Joystick port:");
            ui.radio_value(&mut choice.port, None, unset);
            for port in PORTS {
                ui.radio_value(&mut choice.port, Some(port), format!("Port {port}"));
            }
        });
    }
    if screens {
        ui.horizontal_wrapped(|ui| {
            ui.label("Screen:");
            ui.radio_value(&mut choice.columns_80, None, unset);
            ui.radio_value(&mut choice.columns_80, Some(false), "40 columns");
            ui.radio_value(&mut choice.columns_80, Some(true), "80 columns");
        });
    }
    let mut shown = play.clone();
    shown.choice = choice;
    ui.weak(match shown.controls() {
        Some(Controls::Keyboard) => "Every key goes to the game. RetroArch's Game Focus key (Scroll Lock unless you changed it) gives RetroArch its keys back, for its menu, changing disks or quitting. Closing the menu, or inserting a disk there, returns you to typing.",
        _ => "A controller is the joystick: its D-pad and its left stick both move it in eight directions, and a slight push or a stick resting off-centre does nothing. Keys RetroArch uses as a controller work too. Some other keys are RetroArch's own commands. Its Game Focus key (Scroll Lock unless you changed it) switches to typing while you play. If a port is set to paddles or a mouse in RetroArch's options, the stick is left to them.",
    });
    if ports {
        ui.weak(match shown.port() {
            Some(port) => format!("The controller is plugged into port {port} for this game."),
            None => "The controller is plugged into the port set in RetroArch's options for VICE (port 2 unless changed), which most games use. If the joystick does nothing in a game, try Port 1.".into(),
        });
    }
    if saves_kept_with_copy(platform) {
        ui.weak(SAVES_WITH_COPY);
    }
    // The note names VICE's port and screen: only where they are chosen.
    if let Some(own) = play.game_options.as_ref().filter(|_| ports) {
        ui.colored_label(theme::warning(ui), game_options_note(own, screens));
    }
    ui.colored_label(theme::warning(ui), CHANGING_DISKS);
    if let Some(when) = play.changing_disks {
        ui.colored_label(theme::warning(ui), when);
    }
    ui.weak("This also applies when the private copy is started in RetroArch itself. The Cheat Finder and launches with cheats do not use it.");
    for (path, state) in &play.made {
        let path = path.display();
        let screen = path.to_string().ends_with(".opt");
        ui.weak(match (screen, state) {
            (_, FileState::Gone) => continue,
            (true, _) => format!("The screen and joystick port are kept in {path}. That file stays: RetroArch keeps this game's other options in it too."),
            (false, FileState::AsMade) => format!("Set up by {path}. EmuWiz changes it at the next launch when you choose otherwise."),
            (false, FileState::Changed) => format!("{path} has been changed since EmuWiz made it, so it is left as it is."),
        });
    }
    (choice != play.choice).then_some(choice)
}

/// The game's own RetroArch options come first: what they set, and that the
/// choices here then do not apply.
fn game_options_note(own: &GameOptions, screens: bool) -> String {
    let chosen = if screens {
        "the joystick port and screen chosen here do"
    } else {
        "the joystick port chosen here does"
    };
    let port = match own.port.filter(|port| PORTS.contains(port)) {
        Some(port) => format!("port {port}"),
        None => "VICE's own port (port 2 unless changed)".into(),
    };
    let screen = match (screens, own.columns_80) {
        (false, _) => String::new(),
        (true, Some(true)) => ", and the screen is 80 columns".into(),
        (true, Some(false)) => ", and the screen is 40 columns".into(),
        (true, None) => ", and the screen is VICE's own".into(),
    };
    format!(
        "This game has its own options in RetroArch ({}). RetroArch reads those instead of any \
         other, so {chosen} not apply. In that file the controller is plugged into {port}{screen}. \
         EmuWiz does not change that file: to use the choices here, delete those game options in \
         RetroArch (Quick Menu > Core Options > Manage Core Options), or change them there.",
        own.path.display()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(play: &Play, platform: &str) -> String {
        let context = egui::Context::default();
        let output = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                assert_eq!(choices(ui, play, platform), None, "nothing was clicked");
            });
        });
        fn add(shape: &egui::Shape, found: &mut String) {
            match shape {
                egui::Shape::Text(text) => found.push_str(text.galley.text()),
                egui::Shape::Vec(shapes) => shapes.iter().for_each(|s| add(s, found)),
                _ => {}
            }
        }
        let mut found = String::new();
        for shape in &output.shapes {
            add(&shape.shape, &mut found);
        }
        found
    }

    #[test]
    fn a_cpc_game_has_no_joystick_port_and_says_its_saves_stay_with_its_copy() {
        let cpc = texts(&Play::default(), "Amstrad CPC");
        assert!(cpc.contains("kept with its private copy"), "{cpc}");
        assert!(cpc.contains("Caprice32"), "{cpc}");
        assert!(!cpc.contains("Joystick port"), "{cpc}");
        assert!(!cpc.contains("VICE"), "{cpc}");
        let c64 = texts(&Play::default(), "Commodore 64");
        assert!(c64.contains("Joystick port") && !c64.contains("kept with its private copy"));
    }

    #[test]
    fn what_a_game_is_played_with_is_read_again_after_each_launch() {
        let game = PathBuf::from("/games/C64/Game.d64");
        let mut state = State {
            shown: Some(game.clone()),
            ..State::default()
        };
        read_again_after_launches(&mut state, 0);
        assert_eq!(state.shown.as_ref(), Some(&game), "nothing launched since");
        read_again_after_launches(&mut state, 1);
        assert_eq!(state.shown, None, "a launch finished: read again");
        state.shown = Some(game.clone());
        read_again_after_launches(&mut state, 1);
        assert_eq!(state.shown, Some(game), "read once per launch");
    }

    #[test]
    fn a_games_own_retroarch_options_are_shown_as_coming_first() {
        assert!(!texts(&Play::default(), "Commodore 128").contains("its own options in RetroArch"));
        let play = Play {
            game_options: Some(GameOptions {
                path: PathBuf::from("/ra/config/VICE x128/Game.opt"),
                columns_80: Some(true),
                port: Some(1),
            }),
            ..Play::default()
        };
        let c128 = texts(&play, "Commodore 128");
        assert!(c128.contains("This game has its own options in RetroArch"));
        assert!(c128.contains("/ra/config/VICE x128/Game.opt"));
        assert!(c128.contains("joystick port and screen chosen here do not apply"));
        assert!(c128.contains("plugged into port 1, and the screen is 80 columns"));
        assert!(c128.contains("EmuWiz does not change that file"));
        let c64 = texts(
            &Play {
                game_options: Some(GameOptions {
                    port: None,
                    ..play.game_options.clone().unwrap()
                }),
                ..Play::default()
            },
            "Commodore 64",
        );
        assert!(c64.contains("joystick port chosen here does not apply"));
        assert!(c64.contains("VICE's own port (port 2 unless changed)."));
        assert!(!c64.contains("screen is"));
    }

    /// #753 acceptance: with this box shown, the Launch readiness list
    /// below it (which scrolls in the remaining height) was squeezed to about
    /// 0 px at 1600x1000.
    #[test]
    fn the_box_leaves_most_of_the_page_to_the_readiness_list() {
        let context = egui::Context::default();
        let mut left_below = 0.0;
        let mut box_height = 0.0;
        let _ = context.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1600.0, 1000.0),
                )),
                ..Default::default()
            },
            |context| {
                egui::CentralPanel::default().show(context, |ui| {
                    let before = ui.available_height();
                    let top = ui.cursor().min.y;
                    bounded_box(ui, Path::new("/games/Game.dsk"), |ui| {
                        // Far taller than the page, like the full explanation.
                        ui.allocate_space(egui::vec2(400.0, 3000.0));
                    });
                    box_height = ui.cursor().min.y - top;
                    left_below = ui.available_height();
                    assert!(before > 900.0);
                });
            },
        );
        assert!(box_height <= 1000.0 * BOX_SHARE + 40.0, "{box_height}");
        assert!(left_below >= 500.0, "{left_below}");
    }

    #[test]
    fn an_unknown_game_is_asked_about_and_a_known_one_is_not() {
        let unknown = texts(&Play::default(), "Commodore 64");
        assert!(unknown.contains("How do you play this game?"));
        assert!(!unknown.contains("Screen:"));
        assert!(unknown.contains("Change disks only when the game asks"));
        assert!(!unknown.contains("Trinity"));
        let choice = Choice {
            controls: Some(Controls::Keyboard),
            columns_80: Some(true),
            port: None,
        };
        let known = Play {
            choice: Choice::default(),
            known: Some(("Trinity (C128)", choice)),
            changing_disks: Some("Trinity: wait for Side 2."),
            made: vec![
                ("/ra/1.cfg".into(), FileState::Changed),
                ("/ra/1.opt".into(), FileState::Changed),
            ],
            game_options: None,
        };
        let known = texts(&known, "Commodore 128");
        assert!(known.contains("EmuWiz knows this game: Trinity (C128)"));
        assert!(known.contains("80 columns") && known.contains("Every key goes to the game"));
        assert!(known.contains("Change disks only when the game asks"));
        assert!(known.contains("Trinity: wait for Side 2."));
        assert!(known.contains("/ra/1.cfg has been changed") && known.contains("stays"));
        let chosen = Play {
            choice,
            ..Play::default()
        };
        assert!(!texts(&chosen, "Commodore 64").contains("How do you play"));
    }

    #[test]
    fn a_joystick_game_says_the_stick_and_d_pad_both_work_and_which_port() {
        let unknown = texts(&Play::default(), "Commodore 64");
        assert!(unknown.contains("played with a joystick until you choose otherwise"));
        assert!(unknown.contains("D-pad and its left stick both move it"));
        assert!(unknown.contains("Joystick port:") && unknown.contains("Port 1"));
        assert!(unknown.contains("try Port 1"));
        let port_1 = Play {
            choice: Choice {
                port: Some(1),
                ..Choice::default()
            },
            ..Play::default()
        };
        assert!(texts(&port_1, "Commodore 64").contains("plugged into port 1 for this game"));
    }
}

#[cfg(test)]
mod launch_tests {
    use super::*;
    use archivefs_core::emulator_environment::retroarch::{ProfileKind, ProfileScope};
    use std::time::{Duration, Instant};

    fn found(state: &mut State, options: bool) {
        state.play = Some(Ok(Play {
            game_options: options.then(|| GameOptions {
                path: "/config/VICE x64sc/Game.opt".into(),
                columns_80: None,
                port: Some(1),
            }),
            ..Play::default()
        }));
    }

    /// Owner decision 2026-12-03 (B17): what the game is played with is read
    /// with the core Play would use, again when that changes, and every few
    /// seconds while a launch is prepared until its own options are found,
    /// without clearing what is shown.
    #[test]
    fn the_games_own_options_are_looked_for_again_while_a_launch_is_prepared() {
        let mut state = State::default();
        let game = PathBuf::from("/games/Game.d64");
        state.shown = Some(game.clone());
        found(&mut state, false);
        let core = Some((
            ProfileRef {
                profile_kind: ProfileKind::Native,
                scope: ProfileScope::User,
            },
            "vice_x64sc".to_string(),
        ));
        let now = Instant::now();
        // The planner settles on a core: read again with it.
        read_again_while_launching(&mut state, &core, false, now);
        assert_eq!(state.shown, None);
        assert_eq!(state.core, core);
        state.shown = Some(game.clone());
        read_again_while_launching(&mut state, &core, false, now);
        assert!(!state.again_quietly, "nothing changed, no launch");
        // Launching: read again at once, then every few seconds, quietly.
        read_again_while_launching(&mut state, &core, true, now);
        assert!(state.again_quietly);
        assert_eq!(state.shown.as_ref(), Some(&game), "what is shown stays");
        assert!(state.play.is_some());
        state.again_quietly = false;
        read_again_while_launching(&mut state, &core, true, now + Duration::from_secs(1));
        assert!(!state.again_quietly);
        read_again_while_launching(&mut state, &core, true, now + WHILE_LAUNCHING);
        assert!(state.again_quietly);
        // Found: no more reading.
        state.again_quietly = false;
        found(&mut state, true);
        read_again_while_launching(&mut state, &core, true, now + WHILE_LAUNCHING * 3);
        assert!(!state.again_quietly);
        assert_eq!(state.read_in_launch, None);
    }
}
