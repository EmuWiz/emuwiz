//! Ask Mr Wizzy: a small, always-available helper. It lists plain questions for
//! the page you are on (then a few general ones), answers instantly from built-in
//! text and offers a button to the page that does the work. It only advises: it
//! never changes games, saves or settings, and needs no AI or network.
use super::App;
use super::nav_groups;
use super::routes::{Route, Section};
use crate::ui::theme::blue;
use archivefs_core::ask_ai::{self, Ask, OpenAiChat, Provider};
use archivefs_core::daedalus::redact_ai::AiRedactor;
use archivefs_core::facts;
use eframe::egui::{self, RichText};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// A button label and where it goes.
pub(super) type Button = (&'static str, fn() -> Route);

/// One built-in answer.
pub(super) struct Answer {
    /// Navigation ids (see `nav_groups`) of the pages it belongs to; empty
    /// means it applies everywhere.
    pub pages: &'static [&'static str],
    pub question: &'static str,
    pub answer: &'static str,
    /// A button to the page that does the work.
    pub button: Option<Button>,
}

fn nav(id: &str) -> Route {
    nav_groups::entry(id)
        .and_then(|entry| entry.route())
        .unwrap_or(Route::Home)
}

pub(super) const ANSWERS: &[Answer] = &[
    Answer {
        pages: &["home"],
        question: "Where do I start?",
        answer: "Press Launch Game Library to browse and play. Identify Games checks your games against trusted catalogues, and Rename Games tidies names. Nothing changes until you preview and apply it.",
        button: Some(("Open Identify Games", || nav("identify-games"))),
    },
    Answer {
        pages: &["game-library", "recently-played"],
        question: "How do I play a game?",
        answer: "Select a game and press Play. If it will not start, the launch check says what is missing, such as an emulator or a BIOS, and offers a fix.",
        button: Some(("Open Emulators", || nav("emulators"))),
    },
    Answer {
        pages: &["detect-systems"],
        question: "What am I confirming on Detect Systems?",
        answer: "You are telling EmuWiz that every game in that folder is for the system shown. Games added there later follow the same choice. Only EmuWiz's own records change: no game file is moved, renamed or changed, and Undo is on each confirmed folder.",
        button: None,
    },
    Answer {
        pages: &["detect-systems"],
        question: "Why do some games stay as they are?",
        answer: "A game keeps its system when it already has a better one from its own content, a catalogue match or your own choice for that game. A file in a format that system does not use is left out too. Confirming the folder never overrides them.",
        button: None,
    },
    Answer {
        pages: &["detect-systems"],
        question: "What does \"No conflicts\" mean?",
        answer: "Every game in that folder can be used by the suggested system and none of them already has a different system. It is safe to confirm all such folders at once.",
        button: None,
    },
    Answer {
        pages: &["rosetta-museum"],
        question: "What is the Museum?",
        answer: "The Museum lists hidden menus, debug features and unused content found in games. Browsing is read-only. You can load your own discoveries list with Choose discoveries file.",
        button: None,
    },
    Answer {
        pages: &["duplicates"],
        question: "What is a duplicate?",
        answer: "Duplicates finds more than one copy of the same game. You review them first, so you decide what to keep.",
        button: None,
    },
    Answer {
        pages: &["game-collections"],
        question: "What are collections?",
        answer: "Collections group games your way, such as favourites or a theme. Your game files stay where they are.",
        button: Some(("Open Game Library", || nav("game-library"))),
    },
    Answer {
        pages: &["rename-games"],
        question: "Will renaming break my game?",
        answer: "Renaming only changes file names. You see a preview first, nothing changes until you apply it, and every rename can be undone from History & Undo.",
        button: Some(("Open History & Undo", || nav("history"))),
    },
    Answer {
        pages: &["rename-games", "history"],
        question: "How do I undo a rename?",
        answer: "Open History & Undo, find the rename and press Undo. The files go back to their old names.",
        button: Some(("Open History & Undo", || nav("history"))),
    },
    Answer {
        pages: &["organise-library"],
        question: "How do I tidy my library?",
        answer: "Organise Library shows a plan first, and nothing moves until you accept it. The exception is Organise newly confirmed games automatically: it is off unless you tick it, and then confirmed games move without a plan. Undo this organisation puts the last run back.",
        button: Some(("Open Organise Library", || nav("organise-library"))),
    },
    Answer {
        pages: &["identify-games", "detect-systems", "dat-catalogues"],
        question: "Why is my game unknown?",
        answer: "Games are matched against catalogue lists (DATs). A game can be unknown for three reasons. It is awaiting its first check: press Identify on its system. No suitable catalogue is available for its system or file format: add a list under DAT Catalogues, and it then gets its first check. Or it was checked and no catalogue lists it: checking again will not change that, another list can. A game you cannot identify can still be played.",
        button: Some(("Open DAT Catalogues", || nav("dat-catalogues"))),
    },
    Answer {
        pages: &["identify-games"],
        question: "What does verified mean?",
        answer: "Verified means the file matches a known good copy in a catalogue. Anything unconfirmed is only a guess, and EmuWiz will not rename from a guess.",
        button: None,
    },
    Answer {
        pages: &["save-centre"],
        question: "Where are my saves?",
        answer: "Save Centre lists the saves EmuWiz knows about, per emulator. Back up or restore there instead of copying files by hand. EmuWiz never deletes saves.",
        button: Some(("Open Save Centre", || nav("save-centre"))),
    },
    Answer {
        pages: &["memory-cards"],
        question: "How do memory cards work?",
        answer: "Memory Cards shows the cards for PlayStation-style systems. Make a backup before you change a card; restores can be undone.",
        button: Some(("Open Memory Cards", || nav("memory-cards"))),
    },
    Answer {
        pages: &["save-centre", "emulators"],
        question: "My save is missing after changing emulator",
        answer: "Emulators keep saves in different places and formats, so a save may be under another emulator. Open Save Centre and review all saves, including unassigned ones, before assuming it is lost.",
        button: Some(("Open Save Centre", || nav("save-centre"))),
    },
    Answer {
        pages: &["cheats"],
        question: "How do cheats work?",
        answer: "Find a cheat, save it for the game, then use Play with saved cheats. Play without cheats starts the game normally. Not every emulator supports cheats.",
        button: Some(("Open Cheats Centre", || nav("cheats"))),
    },
    Answer {
        pages: &["mods"],
        question: "Are mods safe?",
        answer: "Mods and patches are applied to a copy where possible, and you can review and undo what was installed. Your original game file is not changed.",
        button: Some(("Open Mods & Patches", || nav("mods"))),
    },
    Answer {
        pages: &["graphics", "emulators"],
        question: "The game looks wrong or runs slowly",
        answer: "Start from the recommended graphics settings for the system. A slower computer may need a lower resolution. Change one setting at a time so you can go back.",
        button: Some(("Open Graphics & Enhancements", || nav("graphics"))),
    },
    Answer {
        pages: &["emulators"],
        question: "My controller is not working",
        answer: "Plug the controller in before starting the game, then check the controller setting in the emulator. EmuWiz does not change controller settings by itself.",
        button: Some(("Open Emulators", || nav("emulators"))),
    },
    Answer {
        pages: &["emulators", "game-library"],
        question: "How do I set up an emulator?",
        answer: "Open Emulators, pick the system and use Set up. EmuWiz checks it after setup. Setting up adds what is missing; it replaces a copy only where EmuWiz installed that copy itself, and warns you first. An update does replace the version you have: after you confirm it, or by itself if you switched on automatic updates.",
        button: Some(("Open Emulators", || nav("emulators"))),
    },
    Answer {
        pages: &["emulators", "game-library"],
        question: "A game says a BIOS is missing",
        answer: "Add your own BIOS files with Preview BIOS setup on the emulator's page. You see what will happen first, and Undo BIOS setup reverses it. EmuWiz does not supply BIOS files.",
        button: Some(("Open Emulators", || nav("emulators"))),
    },
    Answer {
        pages: &["game-library", "identify-games"],
        question: "My games are missing (drive not connected)",
        answer: "Connect or mount the drive, then open Sources and refresh. Your list, notes and saves are kept while the drive is away.",
        button: Some(("Open Sources", || Route::Section(Section::Sources))),
    },
    Answer {
        pages: &["home"],
        question: "Is it safe to try things?",
        answer: "Yes. Browsing never changes your game files. A change to your game files shows a preview first, unless you ticked Organise newly confirmed games automatically. Most changes can be undone from History & Undo; a replacement you finalise and a backup you delete cannot.",
        button: Some(("Open History & Undo", || nav("history"))),
    },
    Answer {
        pages: &["home"],
        question: "I cannot find a feature",
        answer: "Press All Tools at the top right. It lists every page in EmuWiz, grouped by what they do, so you can open one without hunting through the menu.",
        button: None,
    },
    Answer {
        pages: &["whats-new"],
        question: "What is this page?",
        answer: "A short list, in plain words, of what changed in this version of EmuWiz. It only shows information; nothing here changes your games.",
        button: None,
    },
    Answer {
        pages: &["dat-catalogues"],
        question: "What is a DAT catalogue?",
        answer: "A DAT is a trusted list of exact game names and fingerprints. EmuWiz compares your files with it to know which game and version each one is. No-Intro and TOSEC packs must be downloaded by you in a browser; add the pack here. The one exception is libretro's copy of the TOSEC list for Sharp X68000 disks: EmuWiz adds it by itself when it fits your games, unless you switch off Add compatible catalogues automatically.",
        button: None,
    },
    Answer {
        pages: &["identify-games", "game-library"],
        question: "Do I have to identify my games first?",
        answer: "No. You can play a game whether or not it is identified. Identifying gives it its proper name and lets cheats and discoveries match the exact version of your copy.",
        button: Some(("Open Identify Games", || nav("identify-games"))),
    },
    Answer {
        pages: &["game-library", "identify-games", "cheats"],
        question: "Why does the version of my game matter?",
        answer: "A game can come in several versions, such as USA, Europe or Japan. A cheat or discovery is only offered for the exact version it was found on, because a code for one version can break another.",
        button: None,
    },
    Answer {
        pages: &["emulators"],
        question: "Which emulators do I need?",
        answer: "Each system needs an emulator that can play it. This page shows what is ready and what is missing. Under What your emulators cover, Set up what my library is missing lists the exact releases first; only emulators you do not have yet are added, nothing already installed is replaced, your settings are not touched, and nothing downloads until you confirm.",
        button: None,
    },
    Answer {
        pages: &["history"],
        question: "What can be undone?",
        answer: "History lists the changes EmuWiz made. Select an entry to see whether it can be undone, then follow the Undo option shown for it.",
        button: None,
    },
    Answer {
        pages: &["rosetta-museum"],
        question: "Do I need AI for the Museum?",
        answer: "No. Enjoying a discovery never needs AI, credits or a subscription. The Museum is for browsing, and browsing is read-only.",
        button: None,
    },
    Answer {
        pages: &["research-centre"],
        question: "What is the Research Centre?",
        answer: "An optional place for research that uses an AI model you run yourself on your own computer. EmuWiz does not start, install or choose a model server for you, and nothing runs until you press Start.",
        button: None,
    },
    Answer {
        pages: &[],
        question: "What can Ask Mr Wizzy do?",
        answer: "I can explain this page, what a problem means and where to press next. I only advise. I never change your games, saves or settings.",
        button: None,
    },
];

/// The answers for a page first, then the general ones. `page` is a
/// navigation id, or `None` when the page has no sidebar entry.
pub(super) fn answers_for(page: Option<&str>) -> Vec<&'static Answer> {
    let here = |answer: &&Answer| page.is_some_and(|id| answer.pages.contains(&id));
    let mut list: Vec<&Answer> = ANSWERS.iter().filter(here).collect();
    list.extend(ANSWERS.iter().filter(|answer| answer.pages.is_empty()));
    list
}

fn open_id() -> egui::Id {
    egui::Id::new("ask_wizzy_open")
}

fn page_id() -> egui::Id {
    egui::Id::new("ask_wizzy_page")
}

/// How far above the bottom edge the round icon sits: above the status bar on a
/// tall window, inside its corner on a short one so it covers no page content.
fn icon_lift(screen_height: f32) -> f32 {
    if screen_height < 800.0 { -6.0 } else { -44.0 }
}

/// The height the questions and the answer may use before they scroll.
fn scroll_height(screen_height: f32) -> f32 {
    (screen_height - 160.0).clamp(160.0, 700.0)
}

/// The question to show: the stored one, unless the page changed (then the
/// first), and never past the end of the list.
fn choice_after(seen: Option<&str>, page: Option<&str>, stored: usize, len: usize) -> usize {
    if seen.is_some_and(|seen| seen != page.unwrap_or("")) {
        return 0;
    }
    stored.min(len.saturating_sub(1))
}

fn choice_id() -> egui::Id {
    egui::Id::new("ask_wizzy_choice")
}

/// Where the optional AI question has got to.
#[derive(Default)]
enum Phase {
    #[default]
    Idle,
    /// The redacted text the person is about to send.
    Review(String),
    Waiting(Arc<AtomicBool>),
    Done(String),
    Failed(String),
}

/// Which of his faces he wears now: thinking while a question is answered,
/// sorry when it failed, otherwise welcoming. Never waits for the lock.
fn face_now(shared: &AiBox) -> super::wizzy_faces::Face {
    use super::wizzy_faces::Face;
    match shared
        .0
        .try_lock()
        .ok()
        .as_deref()
        .map(|state| &state.phase)
    {
        Some(Phase::Waiting(_)) => Face::Thinking,
        Some(Phase::Failed(_)) => Face::Sorry,
        _ => Face::Welcome,
    }
}

/// Whether the saved address was looked at since the drawer opened.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Look {
    #[default]
    NotYet,
    Looking,
    Done(ask_ai::Reach),
}

#[derive(Default)]
struct AiState {
    input: String,
    phase: Phase,
    look: Look,
}

#[derive(Clone, Default)]
struct AiBox(Arc<Mutex<AiState>>);

/// The shared installation answer for one game, worked out on a worker from
/// the exact candidate Play picks and held for drawing. The key holds the
/// game, the candidate and a stamp of the emulator environment and its
/// choices, so a different game, candidate, emulator or choice starts a new
/// look; closing the drawer forgets the answer, so reopening looks again.
#[derive(Default)]
struct EmuState {
    key: Option<EmuKey>,
    result: Option<archivefs_core::launch::play_installation::PlayInstallation>,
    /// The save folders of the exact copy, each as named and as resolved on
    /// the worker (a symlinked folder is found under either), for the saves
    /// answer. Never read while drawing.
    play_folders: Vec<std::path::PathBuf>,
    /// When the current look began, for the "taking longer" note.
    since: Option<std::time::Instant>,
    /// A look is running; only one at a time, so hung looks never pile up.
    busy: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct EmuKey {
    game: i64,
    candidate: archivefs_core::launch::LaunchCandidate,
    stamp: Option<u64>,
}

#[derive(Clone, Default)]
struct EmuBox(Arc<Mutex<EmuState>>);

impl EmuBox {
    /// What is held about the copy Play starts for `game`, and its save
    /// folders as a label for the saves answer. Only the copy's own save
    /// folders are used, never its settings folder, and only while Play's
    /// current route is still a candidate (`current`). No folders named
    /// means no label: every place then says it cannot tell.
    fn play_copy(
        &self,
        game: i64,
        current: bool,
    ) -> (
        archivefs_core::wizzy_saves::PlayCopy,
        Vec<archivefs_core::save_library::by_game::InstallationLabel>,
    ) {
        use archivefs_core::launch::play_installation::PlayInstallation;
        use archivefs_core::wizzy_saves::PlayCopy;
        let state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if !current || state.key.as_ref().map(|key| key.game) != Some(game) {
            return (PlayCopy::Unknown, Vec::new());
        }
        match &state.result {
            Some(PlayInstallation::Exact(facts)) => copy_from(
                &facts.emulator,
                archivefs_core::wizzy_emulator::short_name(facts),
                &facts.save_folders_state,
                &state.play_folders,
            ),
            _ => (PlayCopy::Unknown, Vec::new()),
        }
    }

    /// Forget the held answer (the drawer closed). A running look finishes
    /// and is dropped because its key no longer matches.
    fn forget(&self) {
        let mut state = self.0.lock().unwrap_or_else(|e| e.into_inner());
        state.key = None;
        state.result = None;
        state.play_folders.clear();
        state.since = None;
    }
}

/// Clears `busy` when the look ends, even if it panics.
struct LookGuard(EmuBox);

impl Drop for LookGuard {
    fn drop(&mut self) {
        let mut state = (self.0).0.lock().unwrap_or_else(|e| e.into_inner());
        state.busy = false;
    }
}

/// What the saves answer may say about the copy Play starts, from its exact
/// answer: a label (so places can be called "the copy Play starts") only when
/// the copy names its save folders AND is sure they are the whole truth.
/// No folders named, or folders it cannot be sure of, means the copy is not
/// known well enough to say "none found" with certainty.
fn copy_from(
    emulator: &str,
    display_name: String,
    state: &archivefs_core::launch::play_installation::SaveFoldersState,
    folders: &[std::path::PathBuf],
) -> (
    archivefs_core::wizzy_saves::PlayCopy,
    Vec<archivefs_core::save_library::by_game::InstallationLabel>,
) {
    use archivefs_core::launch::play_installation::SaveFoldersState;
    use archivefs_core::wizzy_saves::PlayCopy;
    match state {
        SaveFoldersState::CannotTell(reason) => {
            (PlayCopy::FoldersUnsure(reason.clone()), Vec::new())
        }
        SaveFoldersState::Known if folders.is_empty() => (
            PlayCopy::FoldersUnsure(
                "this emulator's save folder is not one EmuWiz can name yet".into(),
            ),
            Vec::new(),
        ),
        SaveFoldersState::Known => (
            PlayCopy::Known,
            vec![archivefs_core::save_library::by_game::InstallationLabel {
                emulator: emulator.to_string(),
                display_name,
                folders: folders.to_vec(),
                play_uses: true,
            }],
        ),
    }
}

/// Each save folder as named and, when it differs, as resolved (a symlinked
/// folder is found under either). Blocking: worker threads only.
fn resolved_save_folders(
    folders: &[archivefs_core::launch::play_installation::SaveFolder],
) -> Vec<std::path::PathBuf> {
    let mut all = Vec::new();
    for folder in folders {
        all.push(folder.path.clone());
        if let Ok(real) = std::fs::canonicalize(&folder.path)
            && real != folder.path
        {
            all.push(real);
        }
    }
    all
}

fn emu_id() -> egui::Id {
    egui::Id::new("ask_wizzy_emulator")
}

/// How long a look may take before the page says it is slow.
const EMULATOR_SLOW_AFTER: std::time::Duration = std::time::Duration::from_secs(4);

/// The words for "Which emulator should I use?" for `game`, and the launch
/// card action its button follows. Reads only held data; the filesystem work
/// of the shared answer runs on its own thread, one at a time, and a late
/// answer still replaces the "taking longer" note.
fn emulator_for(
    ctx: &egui::Context,
    held: &EmuBox,
    game: i64,
    source: &super::native_workflows::PlaySource,
) -> (
    archivefs_core::wizzy_emulator::EmulatorText,
    Option<super::launch_readiness_summary::ReadinessAction>,
) {
    use super::launch_readiness_summary::ReadinessAction;
    use super::native_workflows::PlaySource;
    use archivefs_core::launch::play_installation::{PlayInstallation, installation_for_play};
    use archivefs_core::wizzy_emulator::{Button, Held, emulator_text, route_of};
    let action_of = |button: Option<Button>| match button {
        Some(Button::Choose) => Some(ReadinessAction::ChooseEmulator),
        Some(Button::SetUp) => Some(ReadinessAction::SetUpEmulator),
        None => None,
    };
    let plain = |held: Held<'_>| {
        let text = emulator_text(&held, super::launch_readiness_summary::human_emulator_name);
        let action = action_of(text.button);
        (text, action)
    };
    match source {
        PlaySource::Waiting => plain(Held::NotChecked),
        PlaySource::WillAsk => plain(Held::PlayWillAsk),
        PlaySource::NotCovered => plain(Held::NotCovered),
        PlaySource::Card {
            headline,
            explanation,
            action,
        } => {
            let button = match action {
                Some(ReadinessAction::ChooseEmulator) => Some(Button::Choose),
                Some(
                    ReadinessAction::SetUpEmulator | ReadinessAction::SetUpEmulatorOnLaunchPage,
                ) => Some(Button::SetUp),
                _ => None,
            };
            let text = emulator_text(
                &Held::Card {
                    headline,
                    explanation,
                    button,
                },
                super::launch_readiness_summary::human_emulator_name,
            );
            (text, *action)
        }
        PlaySource::Candidate { candidate, stamp } => {
            let mut state = held.0.lock().unwrap_or_else(|e| e.into_inner());
            let want = EmuKey {
                game,
                candidate: (**candidate).clone(),
                stamp: *stamp,
            };
            if state.key.as_ref() != Some(&want) {
                state.key = Some(want);
                state.result = None;
                state.play_folders.clear();
                state.since = Some(std::time::Instant::now());
            }
            if state.result.is_none() && !state.busy {
                state.busy = true;
                let (shared, ctx) = (held.clone(), ctx.clone());
                let asked = state.key.clone();
                std::thread::spawn(move || {
                    let _guard = LookGuard(shared.clone());
                    let answer = asked.as_ref().map(|key| {
                        // xemu: the copy Play starts (older setting and managed
                        // copies included), never a program found another way.
                        if matches!(
                            &key.candidate.target,
                            archivefs_core::launch::LaunchTarget::Standalone {
                                adapter_id: "xemu",
                                ..
                            }
                        ) {
                            let mut inputs =
                                crate::emulator_setup::play_copy::XemuPlayInputs::load();
                            // The game's card already decided (its own choice
                            // above the system's): Mr Wizzy says the same.
                            if let archivefs_core::launch::LaunchTarget::Standalone {
                                profile_id,
                                ..
                            } = &key.candidate.target
                                && profile_id.starts_with("xemu:")
                            {
                                inputs.choice = Some(profile_id.clone());
                            }
                            if let Some(roots) = inputs.roots() {
                                return inputs.play_uses(&roots);
                            }
                        }
                        installation_for_play(&key.candidate)
                    });
                    // Resolve the save folders here, on the worker, never while drawing.
                    let folders = match &answer {
                        Some(PlayInstallation::Exact(facts)) => {
                            resolved_save_folders(&facts.save_folders)
                        }
                        _ => Vec::new(),
                    };
                    let mut state = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                    if state.key == asked {
                        state.result = answer;
                        state.play_folders = folders;
                    }
                    drop(state);
                    ctx.request_repaint();
                });
            }
            match &state.result {
                Some(PlayInstallation::NotYetShared { .. }) => {
                    let route = route_of(&candidate.target, |id| {
                        super::launch_readiness_summary::human_emulator_name(id)
                    });
                    plain(Held::Route(&route))
                }
                Some(answer) => plain(Held::Answer(answer)),
                None => {
                    let slow = state
                        .since
                        .is_some_and(|since| since.elapsed() >= EMULATOR_SLOW_AFTER);
                    if slow {
                        plain(Held::Slow)
                    } else {
                        // Look again when the note is due, even if nothing else repaints.
                        ctx.request_repaint_after(EMULATOR_SLOW_AFTER);
                        plain(Held::NotChecked)
                    }
                }
            }
        }
    }
}

fn ai_id() -> egui::Id {
    egui::Id::new("ask_wizzy_ai")
}

/// The first saved provider that needs no key (keys are kept by the research
/// tools and never read back here).
fn usable(
    profiles: &[archivefs_core::rosetta_bridge::Profile],
    local_only: bool,
) -> Option<Provider> {
    profiles
        .iter()
        .filter(|p| !local_only || ask_ai::is_local_address(&p.base_url))
        .find(|p| !p.has_key && !p.model.trim().is_empty() && !p.base_url.trim().is_empty())
        .map(|p| Provider {
            base_url: p.base_url.clone(),
            model: p.model.clone(),
        })
}

/// The prompt the person reviews: the question plus Mr Wizzy's verified facts
/// that fit it, so the model answers from them or says it does not know. Pure
/// and offline; the person still sees exactly this text before anything is sent.
fn grounded_prompt(
    redactor: &AiRedactor,
    page: &str,
    page_id: &str,
    question: &str,
    held: &[String],
) -> String {
    let ctx = facts::PageContext {
        page_id,
        ..Default::default()
    };
    let mut known = facts::grounding(&ctx, question, 4);
    // What EmuWiz found for the open game (why it will not start): the model
    // may word it, and is told to answer only from the facts it is given.
    known.extend(held.iter().cloned());
    ask_ai::redacted_prompt_with_facts(redactor, page, question, &known)
}

/// The most the quiet look at the saved address waits.
const LOOK_WAIT: std::time::Duration = std::time::Duration::from_millis(1500);

/// The local AI could not be reached: say why in plain words, say that the
/// ordinary help works without it, and offer the two buttons. Returns what was
/// pressed.
fn unreachable_block(ui: &mut egui::Ui, message: &str, address: &str) -> (bool, bool) {
    let (mut again, mut settings) = (false, false);
    ui.label(message);
    ui.label(
        RichText::new("The answers above are Mr Wizzy's ordinary help: they work without AI.")
            .small()
            .color(blue::DIM_TEXT),
    );
    ui.horizontal(|ui| {
        again = ui.button("Try again").clicked();
        settings = ui.button("AI settings").clicked();
    });
    if !address.is_empty() {
        ui.collapsing("Details", |ui| {
            ui.label(format!("Saved address: {address}"));
        });
    }
    (again, settings)
}

/// The optional AI part of the window. Nothing is sent until the person has
/// seen the redacted text and pressed Send; it is advice only and can be
/// cancelled. Returns true when the person asked for the AI settings.
fn ai_section(
    ui: &mut egui::Ui,
    provider: &Provider,
    page: &str,
    page_id: &str,
    shared: &AiBox,
    held: &[String],
) -> bool {
    let ctx = ui.ctx().clone();
    let mut guard = shared.0.lock().unwrap_or_else(|e| e.into_inner());
    let state = &mut *guard;
    let mut next: Option<Phase> = None;
    let mut open_settings = false;
    let address = ask_ai::display_address(&provider.base_url);
    ui.separator();
    ui.label(RichText::new("Or ask in your own words (local AI)").strong());
    // One quiet look when the drawer opens, off the window thread, with a short
    // limit; never repeated until the drawer is closed and opened again, or
    // Try again is pressed.
    if state.look == Look::NotYet {
        state.look = Look::Looking;
        let (url, shared, ctx) = (provider.base_url.clone(), shared.clone(), ctx.clone());
        std::thread::spawn(move || {
            let reach = ask_ai::probe(&url, LOOK_WAIT);
            shared.0.lock().unwrap_or_else(|e| e.into_inner()).look = Look::Done(reach);
            ctx.request_repaint();
        });
    }
    let down = match state.look {
        Look::Done(ask_ai::Reach::Off) => Some(ask_ai::SWITCHED_OFF),
        Look::Done(ask_ai::Reach::NoAnswer) => Some(ask_ai::NO_REPLY),
        _ => None,
    };
    // The look never hides anything: it adds a note while the person is
    // writing or reviewing a question, and the question box stays usable
    // whatever the look says (the real request tries every address itself). A
    // running or finished answer, or its failure, is shown as it is.
    if let Some(message) = down
        && matches!(state.phase, Phase::Idle | Phase::Review(_))
    {
        let (again, settings) = unreachable_block(ui, message, &address);
        if again {
            // Looks again only; nothing the person wrote or received is dropped.
            state.look = Look::NotYet;
        }
        open_settings = settings;
    }
    match &state.phase {
        Phase::Idle => {
            let mut text = std::mem::take(&mut state.input);
            ui.add(
                egui::TextEdit::singleline(&mut text)
                    .hint_text("What do you need help with?")
                    .desired_width(f32::INFINITY),
            );
            let ready = !text.trim().is_empty();
            state.input = text;
            if ui
                .add_enabled(ready, egui::Button::new("Show what will be sent"))
                .clicked()
            {
                let redactor = AiRedactor::for_current_user();
                next = Some(Phase::Review(grounded_prompt(
                    &redactor,
                    page,
                    page_id,
                    &state.input,
                    held,
                )));
            }
        }
        Phase::Review(text) => {
            ui.label(
                "This is what will be sent to your AI (the fixed instruction is under Details):",
            );
            // Buttons first, so Send and Edit never need a scroll to reach.
            ui.horizontal(|ui| {
                if ui.button("Send").clicked() {
                    let cancel = Arc::new(AtomicBool::new(false));
                    let (prompt, worker_cancel, provider, shared) = (
                        text.clone(),
                        cancel.clone(),
                        provider.clone(),
                        shared.clone(),
                    );
                    let ctx = ctx.clone();
                    std::thread::spawn(move || {
                        let chat = OpenAiChat(provider);
                        let result = ask_ai::run(&chat as &dyn Ask, &prompt, &worker_cancel);
                        if let Some(result) = result {
                            let mut state = shared.0.lock().unwrap_or_else(|e| e.into_inner());
                            if matches!(&state.phase, Phase::Waiting(c) if Arc::ptr_eq(c, &worker_cancel))
                            {
                                state.phase = match result {
                                    Ok(answer) => Phase::Done(answer),
                                    Err(message) => Phase::Failed(message),
                                };
                            }
                        }
                        ctx.request_repaint();
                    });
                    next = Some(Phase::Waiting(cancel));
                }
                if ui.button("Edit").clicked() {
                    next = Some(Phase::Idle);
                }
            });
            ui.group(|ui| ui.label(text));
            ui.collapsing("Details: the fixed instruction sent with it", |ui| {
                ui.label(ask_ai::SYSTEM_INSTRUCTION);
            });
        }
        Phase::Waiting(cancel) => {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Asking… this can take a while.");
                if ui.button("Cancel").clicked() {
                    cancel.store(true, Ordering::SeqCst);
                    next = Some(Phase::Idle);
                }
            });
        }
        Phase::Done(answer) => {
            ui.label(
                RichText::new(ask_ai::LABEL)
                    .small()
                    .color(blue::DIM_TEXT)
                    .italics(),
            );
            ui.label(answer);
            if ui.button("Ask something else").clicked() {
                state.input.clear();
                next = Some(Phase::Idle);
            }
        }
        Phase::Failed(message) => {
            let (again, settings) = unreachable_block(ui, message, &address);
            if again {
                next = Some(Phase::Idle);
                state.look = Look::NotYet;
            }
            open_settings = settings;
        }
    }
    if let Some(phase) = next {
        state.phase = phase;
    }
    open_settings
}

/// Ways to try again, shown one per line: each is a separate thing to do.
const SEARCH_FALLBACK: &str = "cheat-assistant.search-fallback";

/// The topics of Mr Wizzy's sourced facts that fit a page, with their
/// plain labels. Pages with none show no such section.
fn topics_for(page: Option<&str>) -> &'static [(&'static str, &'static str)] {
    match page {
        Some("emulators") => &[
            ("emulator-setup", "Setting up emulators"),
            ("best-emulator", "Which emulator suits a game"),
            ("nes-core", "NES emulators"),
            ("gameboy-core", "Game Boy emulators"),
        ],
        Some("cheats" | "mods") => &[
            ("cheat-finder", "Finding cheats yourself"),
            (SEARCH_FALLBACK, "My search found nothing"),
            ("cheats-safety", "Are cheats safe?"),
            ("cheats-install", "Installing cheats"),
        ],
        Some("dat-catalogues" | "identify-games" | "detect-systems") => {
            &[("catalogues", "How catalogues work")]
        }
        Some("save-centre" | "memory-cards") => &[("saves-and-cards", "Saves and memory cards")],
        Some("rosetta-museum") => &[("museum", "The Museum")],
        _ => &[],
    }
}

/// "Why won't this game start?" for the open game: the card's own refusal,
/// said plainly with where it came from and the existing buttons that fix it.
/// A game Play can start has nothing to explain.
pub(super) fn why_wont_start_for(
    action: &crate::launch_readiness_page::GamerPlayAction,
) -> Option<crate::why_wont_start::WhyWontStart> {
    match action {
        crate::launch_readiness_page::GamerPlayAction::BlockedTyped(blocker) => {
            Some(crate::why_wont_start::why_wont_start(blocker))
        }
        crate::launch_readiness_page::GamerPlayAction::Launch(_) => None,
    }
}

/// The facts that go with a question on this page: only the open game's own,
/// and none on any other page.
fn facts_for_page(
    current: &Route,
    answer: Option<&crate::why_wont_start::WhyWontStart>,
) -> Vec<String> {
    match (open_game(current), answer) {
        (Some(_), Some(answer)) => crate::why_wont_start::known_facts(answer),
        _ => Vec::new(),
    }
}

/// The buttons of an answer: only existing pages, none for the page already open.
fn why_buttons(
    answer: &crate::why_wont_start::WhyWontStart,
    current: &Route,
) -> Vec<(String, Route)> {
    answer
        .next
        .iter()
        .filter_map(|next| {
            let route = match &next.target {
                facts::Target::Nav(id) => nav_groups::entry(id).and_then(|entry| entry.route()),
                facts::Target::Action(id) => super::cheat_assistant_kit::action_route(id, None),
            }?;
            (route != *current).then(|| (next.label.clone(), route))
        })
        .collect()
}

/// The game whose page is open, if any. Ask Mr Wizzy answers "why won't this
/// game start?" for that game only.
fn open_game(route: &Route) -> Option<i64> {
    match route {
        Route::Game(id) | Route::BrowsePlayGame(id) => Some(*id),
        _ => None,
    }
}

fn facts_topic_id() -> egui::Id {
    egui::Id::new("ask_wizzy_fact_topic")
}

/// Sourced answers for this page. Unknown says so and offers next steps; the
/// buttons only open pages.
fn facts_section(ui: &mut egui::Ui, page: Option<&str>, current: &Route) -> Option<Route> {
    let topics = topics_for(page);
    if topics.is_empty() {
        return None;
    }
    let mut go = None;
    ui.separator();
    ui.strong("What I know about this");
    let chosen: Option<String> = ui.ctx().data(|d| d.get_temp(facts_topic_id()));
    for (topic, label) in topics {
        if ui
            .selectable_label(chosen.as_deref() == Some(*topic), *label)
            .clicked()
        {
            ui.ctx()
                .data_mut(|d| d.insert_temp(facts_topic_id(), topic.to_string()));
        }
    }
    let topic = chosen.filter(|t| topics.iter().any(|(id, _)| id == t))?;
    let ctx = facts::PageContext {
        page_id: page.unwrap_or(""),
        ..Default::default()
    };
    let answer = facts::answer(&topic, &ctx);
    if topic == SEARCH_FALLBACK {
        for fact in &answer.facts {
            ui.label(format!("• {}", fact.statement));
        }
    } else {
        ui.label(&answer.text);
    }
    if !answer.facts.is_empty() {
        ui.collapsing("Where this comes from", |ui| {
            for fact in &answer.facts {
                ui.label(format!("{} ({})", fact.statement, fact.source));
            }
        });
    }
    for next in &answer.next {
        let route = match &next.target {
            facts::Target::Nav(id) => nav_groups::entry(id).and_then(|entry| entry.route()),
            facts::Target::Action(id) => super::cheat_assistant_kit::action_route(id, None),
        };
        if let Some(route) = route
            && route != *current
            && ui.button(&next.label).clicked()
        {
            go = Some(route);
        }
    }
    go
}

fn greeting_id() -> egui::Id {
    egui::Id::new("ask_wizzy_greeting_count")
}

/// "Right now": next steps worked out from the person's own library. Each
/// button only opens a page, and none is offered for the page already open.
fn suggestions_section(
    ui: &mut egui::Ui,
    suggestions: &[archivefs_core::situation::Suggestion],
    current: &Route,
) -> Option<Route> {
    if suggestions.is_empty() {
        return None;
    }
    let mut go = None;
    ui.strong("Right now");
    for suggestion in suggestions {
        ui.label(&suggestion.text);
        for next in &suggestion.next {
            let route = match &next.target {
                facts::Target::Nav(id) => nav_groups::entry(id).and_then(|entry| entry.route()),
                facts::Target::Action(id) => super::cheat_assistant_kit::action_route(id, None),
            };
            if let Some(route) = route
                && route != *current
                && ui.button(&next.label).clicked()
            {
                go = Some(route);
            }
        }
        ui.add_space(4.0);
    }
    ui.separator();
    go
}

impl App {
    /// The floating helper: a small button, and its window when open.
    pub(super) fn ask_wizzy(&mut self, ctx: &egui::Context) {
        let open: bool = ctx.data(|data| data.get_temp(open_id())).unwrap_or(false);
        if open {
            // Saved AI providers are read once the helper opens, not only after
            // a visit to the research page.
            self.rosetta.drain(ctx);
        }
        let page = nav_groups::entry_for(&self.router.current).map(|entry| entry.id);
        let screen_height = ctx.content_rect().height();
        let current = self.router.current.clone();
        let page_label = nav_groups::entry_for(&self.router.current)
            .map(|entry| entry.label)
            .unwrap_or("EmuWiz");
        let provider = usable(&self.rosetta.profiles, true);
        let not_local = provider.is_none() && usable(&self.rosetta.profiles, false).is_some();
        let ai_known_missing =
            provider.is_none() && (self.rosetta.profiles_loaded || self.rosetta.bridge.is_err());
        let ai_box: AiBox =
            ctx.data_mut(|data| data.get_temp_mut_or_default::<AiBox>(ai_id()).clone());
        let emu_box: EmuBox =
            ctx.data_mut(|data| data.get_temp_mut_or_default::<EmuBox>(emu_id()).clone());
        if !open {
            // Closed: the next opening looks again at the emulator answer too.
            emu_box.forget();
            // The next opening looks at the saved address once more.
            let mut state = ai_box.0.lock().unwrap_or_else(|e| e.into_inner());
            if state.look != Look::Looking {
                state.look = Look::NotYet;
            }
        }
        let mut go = None;
        let mut set_up_ai = false;
        let mut emulator_button: Option<(i64, super::launch_readiness_summary::ReadinessAction)> =
            None;
        let mut open_saves = false;
        let mut now_open = open;
        // Closed, it is a small round "?" in the corner so it never covers page
        // content; open, the same spot reads "Close".
        egui::Area::new(egui::Id::new("ask_wizzy_button"))
            .anchor(
                egui::Align2::RIGHT_BOTTOM,
                egui::vec2(-8.0, icon_lift(screen_height)),
            )
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                // A clear accent fill with light text; the words themselves on a
                // wide window, a round "?" when space is short.
                let wide = ctx.content_rect().width() >= 1500.0;
                let text = if open {
                    "Close"
                } else if wide {
                    "Ask Mr Wizzy"
                } else {
                    "?"
                };
                let label = RichText::new(text).strong().color(egui::Color32::WHITE);
                let mut button = egui::Button::new(label)
                    .fill(blue::VIOLET)
                    .corner_radius(14)
                    .wrap_mode(egui::TextWrapMode::Extend);
                if !open && !wide {
                    button = button.min_size(egui::vec2(30.0, 30.0));
                }
                if ui
                    .add(button)
                    .on_hover_text("Ask Mr Wizzy: plain answers about this page. I only advise.")
                    .clicked()
                {
                    now_open = !open;
                    if now_open {
                        ctx.data_mut(|d| {
                            *d.get_temp_mut_or_insert_with(greeting_id(), || 0usize) += 1
                        });
                    }
                }
            });
        // What Mr Wizzy knows about this library right now: counts the loaded
        // library already holds, no scan or disk access.
        let suggestions = if open {
            archivefs_core::situation::suggestions(
                &super::ask_wizzy_state::collection_summary(&self.library),
                page.unwrap_or(""),
            )
        } else {
            Vec::new()
        };
        let greeting_count: usize = ctx.data(|d| d.get_temp(greeting_id())).unwrap_or(0);
        if open {
            let list = answers_for(page);
            // A new page starts at its own first question.
            let seen: Option<String> = ctx.data(|data| data.get_temp(page_id()));
            let stored: usize = ctx.data(|data| data.get_temp(choice_id())).unwrap_or(0);
            let chosen = choice_after(seen.as_deref(), page, stored, list.len());
            ctx.data_mut(|data| data.insert_temp(page_id(), page.unwrap_or("").to_string()));
            let mut next = chosen;
            egui::Window::new(
                RichText::new("Ask Mr Wizzy")
                    .size(crate::ui::theme::SECTION_TITLE_SIZE)
                    .strong(),
            )
            .anchor(
                egui::Align2::RIGHT_BOTTOM,
                egui::vec2(-8.0, icon_lift(screen_height) - 32.0),
            )
            .collapsible(false)
            .resizable(true)
            .constrain(true)
            .default_size([460.0, 480.0])
            .min_width(360.0)
            .min_height(200.0)
            .show(ctx, |ui| {
                // The whole body scrolls, so the answer, its button and the AI
                // controls are always reachable however small the window is.
                egui::ScrollArea::vertical()
                    .min_scrolled_height(200.0)
                    .id_salt("ask_wizzy_scroll")
                    .max_height(scroll_height(screen_height))
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.horizontal_top(|ui| {
                            super::wizzy_faces::show(ui, face_now(&ai_box), 48.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(archivefs_core::wizzy_voice::line(
                                        archivefs_core::wizzy_voice::Moment::Greeting,
                                        greeting_count,
                                        None,
                                    ))
                                    .color(blue::BODY_TEXT),
                                )
                                .wrap(),
                            );
                        });
                        if let Some(route) = suggestions_section(ui, &suggestions, &current) {
                            go = Some(route);
                        }
                        ui.label(
                            RichText::new(
                                "I explain things and point you to the right page. I only advise.",
                            )
                            .color(blue::SECONDARY_TEXT),
                        );
                        ui.add_space(4.0);
                        for (index, answer) in list.iter().enumerate() {
                            if ui
                                .selectable_label(index == chosen, answer.question)
                                .clicked()
                            {
                                next = index;
                            }
                        }
                        if let Some(answer) = list.get(chosen) {
                            ui.separator();
                            ui.label(answer.answer);
                            // Never offer a button to the page you are already on.
                            if let Some((label, route)) = answer.button {
                                if route() != current {
                                    if ui.button(label).clicked() {
                                        go = Some(route());
                                    }
                                } else {
                                    ui.label(
                                        RichText::new("You are already on this page.")
                                            .small()
                                            .color(blue::DIM_TEXT),
                                    );
                                }
                            }
                            ui.add_space(6.0);
                        }
                        if let Some(route) = facts_section(ui, page, &current) {
                            go = Some(route);
                        }
                        let mut why_facts: Vec<String> = Vec::new();
                        if let Some(game) = open_game(&current) {
                            ui.separator();
                            ui.strong("Why won't this game start?");
                            ui.small("This is what EmuWiz already knows about this game.");
                            let answer = self.library.game(game).and_then(|found| {
                                self.native_workflows.as_ref().and_then(|workflows| {
                                    workflows
                                        .why_wont_start_answer(game, &found.archive.absolute_path)
                                })
                            });
                            // Only this open game's facts ever reach the question.
                            why_facts = facts_for_page(&current, answer.as_ref());
                            if let Some(answer) = &answer {
                                ui.label(&answer.reason);
                                ui.small(format!("Source: {}", answer.source));
                                for (label, route) in why_buttons(answer, &current) {
                                    if ui.button(label).clicked() {
                                        go = Some(route);
                                    }
                                }
                                ui.add_space(4.0);
                            }
                            self.show_game_doctor_open(ui, game);
                            if let Some(found) = self.library.game(game) {
                                ui.separator();
                                ui.strong("Which emulator should I use?");
                                let source = self.native_workflows.as_ref().map_or(
                                    super::native_workflows::PlaySource::Waiting,
                                    |workflows| {
                                        workflows.play_source(game, &found.archive.absolute_path)
                                    },
                                );
                                let (text, action) = emulator_for(ctx, &emu_box, game, &source);
                                ui.label(&text.headline);
                                for line in &text.lines {
                                    ui.small(line);
                                }
                                if !text.details.is_empty() {
                                    egui::CollapsingHeader::new("Details")
                                        .id_salt(("ask_wizzy_emulator_details", game))
                                        .show(ui, |ui| {
                                            for line in &text.details {
                                                ui.small(line);
                                            }
                                        });
                                }
                                if let (Some(button), Some(action)) = (text.button, action) {
                                    let label = match button {
                                        archivefs_core::wizzy_emulator::Button::Choose => {
                                            "Choose emulator"
                                        }
                                        archivefs_core::wizzy_emulator::Button::SetUp => {
                                            "Set up emulator"
                                        }
                                    };
                                    if ui.button(label).clicked() {
                                        emulator_button = Some((game, action));
                                    }
                                }
                                ui.separator();
                                ui.strong("Where are my saves?");
                                // Held data only: nothing is read from the Ask page.
                                let (copy, labels) = emu_box.play_copy(
                                    game,
                                    matches!(
                                        source,
                                        super::native_workflows::PlaySource::Candidate { .. }
                                    ),
                                );
                                let held_saves =
                                    self.tools.save_manager.where_are_saves(game, &labels);
                                let saves = archivefs_core::wizzy_saves::saves_text(
                                    held_saves.as_ref(),
                                    &copy,
                                );
                                ui.label(&saves.headline);
                                for line in &saves.lines {
                                    ui.small(line);
                                }
                                if !saves.details.is_empty() {
                                    egui::CollapsingHeader::new("Details")
                                        .id_salt(("ask_wizzy_saves_details", game))
                                        .show(ui, |ui| {
                                            for line in &saves.details {
                                                ui.small(line);
                                            }
                                        });
                                }
                                if saves.offer_saves_page && ui.button("Open Saves").clicked() {
                                    open_saves = true;
                                }
                            }
                        }
                        if let Some(provider) = &provider {
                            if ai_section(
                                ui,
                                provider,
                                page_label,
                                page.unwrap_or(""),
                                &ai_box,
                                &why_facts,
                            ) {
                                set_up_ai = true;
                            }
                        } else if ai_known_missing {
                            ui.separator();
                            ui.label(if not_local {
                                ask_ai::NOT_LOCAL
                            } else {
                                "No local AI is set up yet. Built-in answers always work."
                            });
                            if ui.button("Set up a local AI").clicked() {
                                set_up_ai = true;
                            }
                        }
                    });
            });
            ctx.data_mut(|data| data.insert_temp(choice_id(), next));
        }
        ctx.data_mut(|data| data.insert_temp(open_id(), now_open && go.is_none()));
        if set_up_ai {
            // The existing provider settings, opened without a visit to ROSETTA.
            self.rosetta.setup_from_research = true;
            ctx.data_mut(|data| data.insert_temp(open_id(), false));
            self.go(Route::Section(Section::Settings));
        }
        if open_saves {
            ctx.data_mut(|data| data.insert_temp(open_id(), false));
            self.go(Route::Section(Section::Saves));
        }
        if let Some((game, action)) = emulator_button {
            let route = self
                .native_workflows
                .as_mut()
                .and_then(|workflows| workflows.readiness_action_route(ctx, action, game));
            if let Some(route) = route {
                self.go(route);
            }
        }
        if let Some(route) = go {
            self.go(route);
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn his_face_follows_where_the_question_has_got_to() {
        use super::super::wizzy_faces::Face;
        let shared = AiBox::default();
        assert_eq!(face_now(&shared), Face::Welcome);
        shared.0.lock().unwrap().phase = Phase::Waiting(Arc::new(AtomicBool::new(false)));
        assert_eq!(face_now(&shared), Face::Thinking);
        shared.0.lock().unwrap().phase = Phase::Failed("x".into());
        assert_eq!(face_now(&shared), Face::Sorry);
        shared.0.lock().unwrap().phase = Phase::Done("an answer".into());
        assert_eq!(face_now(&shared), Face::Welcome);
        // A busy lock never stalls the window: the welcoming face stays.
        let held = shared.0.lock().unwrap();
        assert_eq!(face_now(&shared), Face::Welcome);
        drop(held);
    }

    use super::*;
    use crate::gui_v2::launch_readiness_summary::{
        ReadinessAction, ReadinessFreshness, project, tests as fixtures,
    };
    use crate::gui_v2::native_workflows::{PlaySource, play_source_from};
    use archivefs_core::launch::{
        CandidatePreference, FirmwareReadiness, LaunchBlocker, LaunchReadiness, LaunchWarning,
        LaunchWarningKind,
    };

    fn source_of(candidates: Vec<archivefs_core::launch::LaunchCandidate>) -> PlaySource {
        let input = fixtures::plan(candidates);
        let summary = project(&input, ReadinessFreshness::Current);
        play_source_from(&summary, &input, Some(1))
    }

    fn gone() -> archivefs_core::launch::LaunchCandidate {
        fixtures::candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::NotRequired,
            vec![],
            vec![LaunchWarning::new(
                LaunchWarningKind::PreferredLaunchChoiceUnavailable,
                "The emulator you saved is no longer available.",
            )],
            CandidatePreference::Undetermined,
            Some("/game.chd"),
        )
    }

    #[test]
    fn a_ready_single_choice_names_its_candidate() {
        let source = source_of(vec![fixtures::candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::NotRequired,
            vec![],
            vec![],
            CandidatePreference::SoleEligible,
            Some("/game.chd"),
        )]);
        assert!(matches!(source, PlaySource::Candidate { .. }));
    }

    #[test]
    fn nothing_installed_never_says_play_will_ask() {
        let source = source_of(vec![]);
        assert!(!matches!(
            source,
            PlaySource::WillAsk | PlaySource::Candidate { .. }
        ));
    }

    #[test]
    fn a_choice_that_is_gone_with_two_left_repeats_the_card_and_points_to_choosing() {
        let source = source_of(vec![gone(), gone()]);
        let PlaySource::Card { action, .. } = source else {
            panic!("expected the card's own words");
        };
        assert_eq!(action, Some(ReadinessAction::ChooseEmulator));
    }

    #[test]
    fn a_refused_route_never_says_play_uses_an_emulator() {
        let blocked = fixtures::candidate(
            LaunchReadiness::Blocked,
            FirmwareReadiness::NotRequired,
            vec![LaunchBlocker::new(
                archivefs_core::launch::LaunchBlockerKind::RetroArchArcadeSetNeedsArchive,
                "fixture",
            )],
            vec![],
            CandidatePreference::SoleEligible,
            Some("/game.chd"),
        );
        let source = source_of(vec![blocked]);
        assert!(
            matches!(source, PlaySource::Card { .. }),
            "a refused route must repeat the card, not name an emulator"
        );
    }

    #[test]
    fn a_source_gone_offline_stops_naming_an_emulator() {
        let input = fixtures::plan(vec![fixtures::candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::NotRequired,
            vec![],
            vec![],
            CandidatePreference::SoleEligible,
            Some("/game.chd"),
        )]);
        let mut summary = project(&input, ReadinessFreshness::Current);
        assert!(matches!(
            play_source_from(&summary, &input, None),
            PlaySource::Candidate { .. }
        ));
        // The drive went away: the current answer is the card's refusal.
        summary.status =
            crate::gui_v2::launch_readiness_summary::ReadinessPresentationState::SourceUnavailable;
        summary.primary_action = Some(ReadinessAction::CheckGamesFolder);
        assert!(matches!(
            play_source_from(&summary, &input, None),
            PlaySource::Card { .. }
        ));
    }

    #[test]
    fn a_copy_that_names_no_save_folder_is_never_certain_there_are_none() {
        use archivefs_core::launch::play_installation::SaveFoldersState;
        use archivefs_core::wizzy_saves::PlayCopy;
        // PCSX2 today: Known, but an empty list.
        let (copy, labels) = copy_from("pcsx2", "PCSX2".into(), &SaveFoldersState::Known, &[]);
        assert!(matches!(copy, PlayCopy::FoldersUnsure(_)));
        assert!(labels.is_empty());
    }

    #[test]
    fn a_copy_unsure_of_its_folders_gets_no_label_even_when_it_lists_some() {
        use archivefs_core::launch::play_installation::SaveFoldersState;
        use archivefs_core::wizzy_saves::PlayCopy;
        let folders = [std::path::PathBuf::from("/saves")];
        let (copy, labels) = copy_from(
            "retroarch",
            "RetroArch".into(),
            &SaveFoldersState::CannotTell("sorting is on".into()),
            &folders,
        );
        assert_eq!(copy, PlayCopy::FoldersUnsure("sorting is on".into()));
        assert!(
            labels.is_empty(),
            "no 'the copy Play starts' next to 'can't tell'"
        );
        // A sure copy with folders is labelled.
        let (copy, labels) = copy_from(
            "retroarch",
            "RetroArch".into(),
            &SaveFoldersState::Known,
            &folders,
        );
        assert_eq!(copy, PlayCopy::Known);
        assert_eq!(labels.len(), 1);
    }

    #[test]
    fn a_symlinked_save_folder_is_found_under_its_name_and_its_target() {
        use archivefs_core::launch::play_installation::{SaveFolder, SaveFolderKind};
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        let all = resolved_save_folders(&[SaveFolder {
            kind: SaveFolderKind::MemoryCards,
            path: link.clone(),
        }]);
        assert!(all.contains(&link));
        assert!(all.contains(&std::fs::canonicalize(&real).unwrap()));
        // No folders named (PCSX2 today): nothing to label with.
        assert!(resolved_save_folders(&[]).is_empty());
    }

    #[test]
    fn the_same_candidate_with_a_changed_environment_is_a_new_question() {
        let candidate = fixtures::candidate(
            LaunchReadiness::Ready,
            FirmwareReadiness::NotRequired,
            vec![],
            vec![],
            CandidatePreference::SoleEligible,
            Some("/game.chd"),
        );
        let key = |stamp| EmuKey {
            game: 7,
            candidate: candidate.clone(),
            stamp,
        };
        assert_eq!(key(Some(1)), key(Some(1)));
        assert_ne!(
            key(Some(1)),
            key(Some(2)),
            "a new choice must not keep the old answer"
        );
    }

    #[test]
    fn closing_the_drawer_forgets_the_answer_and_a_dropped_look_frees_the_slot() {
        let held = EmuBox::default();
        {
            let mut state = held.0.lock().unwrap();
            state.busy = true;
            state.since = Some(std::time::Instant::now());
        }
        drop(LookGuard(held.clone()));
        assert!(!held.0.lock().unwrap().busy);
        held.forget();
        let state = held.0.lock().unwrap();
        assert!(state.key.is_none() && state.result.is_none() && state.since.is_none());
    }

    #[test]
    fn a_question_with_no_matching_fact_is_told_to_say_it_does_not_know() {
        let redactor = AiRedactor::for_current_user();
        let prompt = grounded_prompt(&redactor, "Cheats", "cheats", "zxqv plorf wibble", &[]);
        assert!(prompt.contains("I don't know that yet"), "{prompt}");
        assert!(prompt.contains("zxqv plorf wibble"));
        // A question the facts cover carries a fact and the same rule.
        let known = grounded_prompt(
            &redactor,
            "Cheats",
            "cheats",
            "Are cheats safe to use?",
            &[],
        );
        assert!(known.contains("I don't know that yet"));
        assert!(known.contains("- "), "{known}");
    }

    #[test]
    fn the_start_question_is_offered_only_on_a_game_page() {
        assert_eq!(open_game(&Route::Game(7)), Some(7));
        assert_eq!(open_game(&Route::BrowsePlayGame(9)), Some(9));
        assert_eq!(open_game(&Route::Home), None);
        assert_eq!(open_game(&Route::RenameGames), None);
    }

    #[test]
    fn every_button_lands_on_a_real_page() {
        for answer in ANSWERS {
            for id in answer.pages {
                assert!(nav_groups::entry(id).is_some(), "{id} is not a nav id");
            }
            if let Some((label, route)) = answer.button {
                assert!(!label.is_empty());
                // A nav id that does not exist would silently open Home.
                let _ = route();
            }
        }
        for id in [
            "history",
            "dat-catalogues",
            "organise-library",
            "save-centre",
            "memory-cards",
            "cheats",
            "mods",
            "graphics",
            "emulators",
        ] {
            assert!(
                nav_groups::entry(id)
                    .and_then(|entry| entry.route())
                    .is_some(),
                "{id} has no page"
            );
        }
    }

    #[test]
    fn a_page_sees_its_own_answers_first_then_the_general_ones() {
        let list = answers_for(Some("rename-games"));
        assert!(list[0].question.starts_with("Will renaming"));
        assert!(
            list.last()
                .unwrap()
                .question
                .starts_with("What can Ask Mr Wizzy")
        );
        // A page with nothing of its own still gets the general answer.
        assert_eq!(answers_for(None).len(), 1);
    }

    #[test]
    fn a_long_answer_scrolls_and_a_new_page_starts_at_its_first_question() {
        // Short and tall windows both give the answer a bounded, scrollable area.
        assert_eq!(scroll_height(720.0), 560.0);
        assert_eq!(scroll_height(1080.0), 700.0);
        assert!(scroll_height(300.0) >= 150.0);
        // The icon moves into the status-bar corner on a short window.
        assert!(icon_lift(720.0) > icon_lift(1080.0));
        // The longest built-in answer is the case the scroll area exists for.
        assert!(ANSWERS.iter().any(|a| a.answer.len() > 200));
        // Changing page resets the choice; staying keeps it, within the list.
        assert_eq!(choice_after(Some("save-centre"), Some("history"), 3, 5), 0);
        assert_eq!(choice_after(Some("history"), Some("history"), 3, 5), 3);
        assert_eq!(choice_after(Some("history"), Some("history"), 9, 5), 4);
        assert_eq!(choice_after(None, Some("history"), 2, 5), 2);
    }

    #[test]
    fn every_fact_topic_answers_and_every_button_opens_a_real_page() {
        for page in [
            "emulators",
            "cheats",
            "mods",
            "dat-catalogues",
            "save-centre",
            "rosetta-museum",
        ] {
            assert!(nav_groups::entry(page).is_some(), "{page}");
            for (topic, label) in topics_for(Some(page)) {
                assert!(!label.is_empty());
                let ctx = facts::PageContext {
                    page_id: page,
                    ..Default::default()
                };
                let answer = facts::answer(topic, &ctx);
                assert!(!answer.text.is_empty(), "{topic}");
                // Nothing is claimed without a source.
                assert!(answer.facts.iter().all(|f| !f.source.is_empty()));
                // A step button runs a Finder search, which is not wired yet; the
                // page shows no button for it.
                for next in answer.next.iter().filter(|next| next.op.is_none()) {
                    let route = match &next.target {
                        facts::Target::Nav(id) => {
                            nav_groups::entry(id).and_then(|entry| entry.route())
                        }
                        facts::Target::Action(id) => {
                            super::super::cheat_assistant_kit::action_route(id, None)
                        }
                    };
                    assert!(route.is_some(), "{topic}: {:?}", next.target);
                }
            }
        }
        assert!(topics_for(Some("rename-games")).is_empty());
    }

    #[test]
    fn answers_only_advise() {
        for answer in ANSWERS {
            let text = answer.answer.to_lowercase();
            assert!(!text.contains("i will delete") && !text.contains("i will change"));
        }
    }
    fn blocked(
        kind: crate::launch_readiness_page::GamerBlockerKind,
        emulator: Option<&str>,
    ) -> crate::launch_readiness_page::GamerPlayAction {
        crate::launch_readiness_page::GamerPlayAction::BlockedTyped(
            crate::launch_readiness_page::GamerBlocker {
                kind,
                emulator: emulator.map(str::to_string),
                detail: "no emulator found".to_string(),
            },
        )
    }

    fn ready() -> crate::launch_readiness_page::GamerPlayAction {
        let request = archivefs_core::launch::RetroArchLaunchRequest {
            launch_choice: None,
            selected_content_path: std::path::PathBuf::from("/games/a.sfc"),
            expected_platform_id: "SNES".to_string(),
            expected_game_key: "game".to_string(),
            profile: archivefs_core::emulator_environment::retroarch::ProfileRef {
                profile_kind: archivefs_core::emulator_environment::retroarch::ProfileKind::Native,
                scope: archivefs_core::emulator_environment::retroarch::ProfileScope::User,
            },
            core_stem: "snes9x".to_string(),
            saturn_core_selection: None,
            expected_snapshot_evidence: None,
            expected_appimage_executable: None,
            expected_executable_binding: None,
            expected_configuration_file: None,
        };
        crate::launch_readiness_page::GamerPlayAction::Launch(Box::new(
            crate::launch_readiness_page::TypedLaunchRequest::RetroArch(request, None),
        ))
    }

    #[test]
    fn a_blocked_game_shows_the_answer_its_source_and_the_existing_button() {
        let action = blocked(
            crate::launch_readiness_page::GamerBlockerKind::EmulatorNotInstalled,
            Some("PCSX2"),
        );
        let answer = why_wont_start_for(&action).expect("a blocked game has an answer");
        assert!(answer.reason.contains("PCSX2"), "{}", answer.reason);
        assert!(!answer.source.is_empty());
        // From a game page the fix is one existing page away, with a label.
        let buttons = why_buttons(&answer, &Route::Game(7));
        assert!(!buttons.is_empty() && buttons.iter().all(|(label, _)| !label.is_empty()));
        // The page already open gets no button for itself.
        let (_, route) = buttons[0].clone();
        assert!(
            why_buttons(&answer, &route)
                .iter()
                .all(|(_, to)| *to != route)
        );
    }

    #[test]
    fn a_game_play_can_start_shows_nothing() {
        assert!(why_wont_start_for(&ready()).is_none());
    }

    #[test]
    fn the_found_facts_go_to_the_optional_ai_and_add_no_cause() {
        let action = blocked(
            crate::launch_readiness_page::GamerBlockerKind::EmulatorNotInstalled,
            Some("PCSX2"),
        );
        let answer = why_wont_start_for(&action).expect("answer");
        let held = crate::why_wont_start::known_facts(&answer);
        let redactor = AiRedactor::for_current_user();
        let with = grounded_prompt(&redactor, "Game", "game-details", "why", &held);
        assert!(with.contains(&answer.reason), "{with}");
        let without = grounded_prompt(&redactor, "Game", "game-details", "why", &[]);
        assert!(!without.contains(&answer.reason));
    }
    #[test]
    fn a_blocked_games_facts_never_reach_a_question_on_another_page() {
        let action = blocked(
            crate::launch_readiness_page::GamerBlockerKind::EmulatorNotInstalled,
            Some("PCSX2"),
        );
        let answer = why_wont_start_for(&action).expect("answer");
        assert!(!facts_for_page(&Route::Game(7), Some(&answer)).is_empty());
        assert!(facts_for_page(&Route::Section(Section::CheatsMods), Some(&answer)).is_empty());
        assert!(facts_for_page(&Route::Home, Some(&answer)).is_empty());
    }

    #[test]
    fn a_path_in_the_planners_detail_is_redacted_before_the_ai_sees_it() {
        let home = std::env::var("HOME").unwrap_or_default();
        let action = crate::launch_readiness_page::GamerPlayAction::BlockedTyped(
            crate::launch_readiness_page::GamerBlocker {
                kind: crate::launch_readiness_page::GamerBlockerKind::ContentNeedsPreparation,
                emulator: None,
                detail: format!("cannot read {home}/games/secret.iso for me@example.com"),
            },
        );
        let answer = why_wont_start_for(&action).expect("answer");
        let held = crate::why_wont_start::known_facts(&answer);
        let redactor = AiRedactor::for_current_user();
        let prompt = grounded_prompt(&redactor, "Game", "game-details", "why", &held);
        if home.len() > 3 {
            assert!(!prompt.contains(&home), "{prompt}");
        }
        assert!(!prompt.contains("me@example.com"), "{prompt}");
        assert!(prompt.contains("cannot read"), "{prompt}");
    }
}
