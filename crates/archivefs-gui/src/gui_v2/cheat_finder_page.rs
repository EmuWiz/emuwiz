//! The Cheat Finder page for one game: its state machine (this file, no
//! window) and its screens (`screens.rs`).
//!
//! The page never talks to RetroArch. It turns a click into at most one
//! [`Effect`] (start a session, send one command, close), and an event from
//! the session's lane into the next screen. The finder slot that owns the
//! session is in `mods.rs` (Tier A): one session at a time, always closed
//! through the finder's normal quit path.
//!
//! Phase 1 searches only read memory. Phase 2 W2 (Spectrum 48K only) can
//! change one value at a time while the game is paused, through the
//! finder's own checked write path; the page only sends finder commands
//! (`set`, `restore`, `undo-write`, `seen`, `save`, `saved`, `apply`) and
//! shows the finder's own replies. Saved cheats are never applied by
//! themselves. Nothing is written to the game's files, saves or settings.

use archivefs_core::cheat_finder::cheat_store::NOT_OFFERED;
use std::path::{Path, PathBuf};

use archivefs_core::cheat_finder::finder::{Mode, Reply};
use archivefs_core::cheat_finder::lane::{EndReason, LaneEvent};
use archivefs_core::cheat_finder::profiles::{self, Basis, CoreProfiles, Profile, Support};
use archivefs_core::cheat_finder::script::{CheatId, ChtStep, Command, Seen, parse_line};
use archivefs_core::cheat_finder::workshop::Workshop;
use serde_json::Value as Json;

#[path = "cheat_finder_page/launch.rs"]
pub(super) mod launch;
#[path = "cheat_finder_page/ps3.rs"]
pub(super) mod ps3;
#[path = "cheat_finder_page/screens.rs"]
pub(super) mod screens;
#[cfg(test)]
#[path = "cheat_finder_page/tests.rs"]
mod tests;
#[path = "cheat_finder_page/xemu.rs"]
pub(super) mod xemu;

/// The candidates screen opens at or below this many places.
pub(super) const CANDIDATES_AT: u64 = 20;

/// Shown after "Undo my last answer" (owner, G3 note).
pub(super) const UNDO_NOTE: &str = "Your last answer was taken back. Your next answer covers \
                                    everything since the check before it.";

/// Shown on the candidates screen.
pub(super) const LIKELY_MATCH: &str = "This is a likely match, not a proven cheat. It is proven \
                                       only when changing its value visibly changes the game.";

/// Shown with the workshop panel (W2, Spectrum 48K).
pub(super) const WORKSHOP_NOTE: &str = "To prove a place, pause the game, set a new value, \
     resume and watch. Every change is checked before it is sent and read back after. Anything \
     you changed is put back before the game closes. Saved cheats are never applied by \
     themselves.";

/// W4, the scratch state section (design rev 3 §7).
pub(super) const STATE_NOTE: &str = "Save the game's state here to come back to it in this \
     session (Spectrum 48K, game paused). The state is saved exactly where you paused. While the \
     game plays, EmuWiz quietly watches its memory to pick the bytes that prove a restore later, \
     so let it play a few seconds first. Every byte you changed is checked, at most 144 at once: \
     with more, nothing is saved or restored until you restore some originals. A restore is \
     checked, and after it changing values turns off for this session (searching still works).";

/// W3, shown before the first freeze (design rev 3 §5.1, §11).
pub(super) const FREEZE_NOTE: &str = "Freeze keeps writing the value while the game runs, up to \
     20 times a second. It is best effort: the game can still change it between writes. Every \
     write is checked and read back; any problem stops all freezes and turns changing values \
     off for this session.";

/// Shown when no place is left.
pub(super) const NONE_LEFT: &str = "No place matched all your answers. Usually one answer came \
                                    too early. Undo the last answer, or start again.";

/// Optional troubleshooting, never a required step (owner, G4 2026-11-26):
/// sessions use automatic Game Focus "detect", so most games need nothing.
pub(super) const GAME_FOCUS_HINT: &str = "If the game ignores some keys, you can press Scroll Lock to \
     turn on RetroArch's Game Focus. It sends every key to the game, but it also holds the mouse \
     in the game window and can stop the usual keyboard controls (arrow keys, Z, X) from working. \
     Press Scroll Lock again to turn it off.";

/// The numbered setup steps. RetroArch's own shortcuts are switched off in
/// the session (keyboard and controller), so no warning about them is needed.
pub(super) const SETUP_STEPS: [&str; 2] = [
    "1. Click the game window.",
    "2. Start playing until you can see the thing you want to find.",
];

/// Asked before leaving the page while the game runs.
pub(super) const LEAVE_QUESTION: &str =
    "Close the game window? (Your progress in this search will be lost.)";

/// What the launch check found for this game, read only (nothing started).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct LaunchPaths {
    pub retroarch: PathBuf,
    pub core: PathBuf,
    pub content: PathBuf,
    /// The user's RetroArch config, used read-only as the seed.
    pub seed_config: Option<PathBuf>,
    /// The player's own RetroArch folders (saves, states, core names), for
    /// the start from progress; `Err`: why they could not be found.
    pub folders:
        Result<archivefs_core::launch::cheat_runtime_retroarch::RealRetroArchFolders, String>,
}

/// A session on the player's own standalone emulator (PCSX2), not on a
/// RetroArch core: what the page found and what the player chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Standalone {
    /// The game file. Only read.
    pub content: PathBuf,
    pub readiness: archivefs_core::cheat_finder::pine::player::Readiness,
    /// Every PCSX2 installation with settings here, and the one whose
    /// memory cards this session uses. With several, none is chosen until
    /// the player chooses: one installation's saves are never used for
    /// another by EmuWiz's own choice.
    pub installs: Vec<archivefs_core::cheat_finder::pine::player::PlayersInstall>,
    pub install: Option<usize>,
    /// Start a fresh game: none of the player's saves are read.
    pub fresh: bool,
    /// Keep this session's progress when the game closes.
    pub keep_progress: bool,
    /// The next start is the compatibility check of the installed build.
    pub checking: bool,
    /// The look at what is installed is still running on its own thread;
    /// until it answers nothing can be started.
    pub looking: Option<Looking>,
    /// The PCSX2 that would run is the system-wide Flatpak installation
    /// (supported, but only unit-tested so far: the page says so).
    pub system_wide: bool,
}

/// What a look at the player's PCSX2 found.
type Looked = (
    archivefs_core::cheat_finder::pine::player::Readiness,
    Vec<archivefs_core::cheat_finder::pine::player::PlayersInstall>,
    // The PCSX2 that would run is the system-wide Flatpak installation.
    bool,
);

/// A look at the player's PCSX2 running on its own thread (it reads files,
/// so never on the interface thread), and the installation the player had
/// chosen before it began.
#[derive(Debug, Clone)]
pub(super) struct Looking {
    answer: std::sync::Arc<std::sync::OnceLock<Looked>>,
    chosen: Option<PathBuf>,
}

impl PartialEq for Looking {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.answer, &other.answer)
    }
}

impl Eq for Looking {}

impl Standalone {
    /// Starts looking at the player's PCSX2 with `look`, on its own thread.
    /// `chosen`: the installation the player chose before, kept if it is
    /// still there. `wake` is called when the answer is in.
    pub(super) fn look(
        content: PathBuf,
        chosen: Option<PathBuf>,
        look: impl FnOnce() -> Looked + Send + 'static,
        wake: impl FnOnce() + Send + 'static,
    ) -> Self {
        let answer = std::sync::Arc::new(std::sync::OnceLock::new());
        let slot = std::sync::Arc::clone(&answer);
        let started = std::thread::Builder::new()
            .name("cheat-finder-pcsx2-look".into())
            .spawn(move || {
                let _ = slot.set(look());
                wake();
            });
        let mut page = Self::new(
            content,
            archivefs_core::cheat_finder::pine::player::Readiness::NotInstalled(
                "EmuWiz could not look at what is installed".into(),
            ),
            Vec::new(),
        );
        // No thread: the page says so, and "Check again" asks once more.
        page.looking = started.is_ok().then_some(Looking { answer, chosen });
        page
    }

    /// The look at the real PCSX2 ([`Self::look`]).
    pub(super) fn look_at_players(content: PathBuf, chosen: Option<PathBuf>) -> Self {
        use archivefs_core::cheat_finder::pine::player::{
            players_installs, readiness, uses_system_wide_flatpak,
        };
        Self::look(
            content,
            chosen,
            || (readiness(), players_installs(), uses_system_wide_flatpak()),
            || {},
        )
    }

    /// Takes the look's answer once it is in. Never waits.
    pub(super) fn poll(&mut self) {
        let Some(looking) = &self.looking else {
            return;
        };
        let Some((readiness, installs, system_wide)) = looking.answer.get().cloned() else {
            return;
        };
        let chosen = looking.chosen.clone();
        let (fresh, keep_progress) = (self.fresh, self.keep_progress);
        *self = Self::new(self.content.clone(), readiness, installs);
        self.system_wide = system_wide;
        // The player's choices stay theirs.
        self.fresh = fresh;
        self.keep_progress = keep_progress;
        if let Some(chosen) = chosen {
            self.install = self
                .installs
                .iter()
                .position(|i| i.config == chosen)
                .or(self.install);
        }
    }

    /// The installation the player has chosen, by its settings folder.
    fn chosen_config(&self) -> Option<PathBuf> {
        self.install
            .and_then(|i| self.installs.get(i))
            .map(|i| i.config.clone())
            .or_else(|| self.looking.as_ref().and_then(|l| l.chosen.clone()))
    }

    pub(super) fn new(
        content: PathBuf,
        readiness: archivefs_core::cheat_finder::pine::player::Readiness,
        installs: Vec<archivefs_core::cheat_finder::pine::player::PlayersInstall>,
    ) -> Self {
        Self {
            content,
            readiness,
            install: (installs.len() == 1).then_some(0),
            installs,
            fresh: false,
            keep_progress: false,
            checking: false,
            looking: None,
            system_wide: false,
        }
    }

    /// The start the player chose, for the emulator's own start.
    pub(super) fn start(&self) -> archivefs_core::cheat_finder::pine::player::Pcsx2Start {
        use archivefs_core::cheat_finder::standalone::SaveChoice;
        use archivefs_core::cheat_finder::standalone::run::PlayerStart;
        archivefs_core::cheat_finder::pine::player::Pcsx2Start {
            player: PlayerStart {
                saves: if self.fresh || self.checking {
                    SaveChoice::Fresh
                } else {
                    SaveChoice::PlayersCopies
                },
                keep_progress: self.keep_progress && !self.fresh && !self.checking,
                blind: false,
            },
            check_version: self.checking,
            // A fresh session reads none of the player's saves, but still
            // needs settings for the BIOS: the chosen one, else the first.
            config: self
                .install
                .or((self.fresh || self.checking).then_some(0))
                .and_then(|i| self.installs.get(i))
                .map(|install| install.config.clone()),
            how_to_check: format!("press \"{CHECK_VERSION}\" on this page"),
            ..Default::default()
        }
    }
}

/// The button that runs the emulator build's compatibility check.
pub(super) const CHECK_VERSION: &str = "Check this PCSX2 version";

/// What the page may offer for this game, decided by the launched core
/// only, never by the system name. Never better than the profile says.
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Availability {
    /// Supported or partly usable: the search. `limits` is the yellow note
    /// for partly usable; `other` is the 128K profile when the core is
    /// shared (Fuse), offered as "use 128K instead".
    Search {
        profile: &'static Profile,
        limits: Option<String>,
        other: Option<&'static Profile>,
    },
    /// Only the memory check, no search.
    ProbeOnly { profile: &'static Profile },
    /// A real test showed this core does not work yet: no search and no
    /// probe. `alternative` is another core this game suits (gambatte),
    /// when it is installed next to this one.
    NotWorkingYet {
        profile: &'static Profile,
        alternative: Option<(&'static Profile, PathBuf)>,
    },
    /// Refused before anything starts.
    NotSupported {
        profile: &'static Profile,
        reason: String,
    },
    /// No finder profile for the launched core.
    NoProfile,
    /// The launch check could not say how this game starts.
    CannotLaunch(String),
}

impl Availability {
    /// From the launched core alone.
    #[cfg(test)]
    pub(super) fn for_launch(core: &Path, head: &[u8]) -> Self {
        Self::for_game(core, Path::new(""), head)
    }

    /// From the launched core and game. `head` is the start of the game file,
    /// read only to decide which machine it is for (where one core runs
    /// several) and whether another core suits it.
    pub(super) fn for_game(core: &Path, content: &Path, head: &[u8]) -> Self {
        match profiles::for_game(core, content, head) {
            CoreProfiles::NoProfile => Self::NoProfile,
            CoreProfiles::One(p) => Self::for_profile(p, core, head, None),
            // Fuse: 48K first, with a link to 128K (owner rule).
            CoreProfiles::Ambiguous(list) => {
                let first = list
                    .iter()
                    .copied()
                    .find(|p| p.id.contains("48k"))
                    .unwrap_or(list[0]);
                let other = list.iter().copied().find(|p| p.id != first.id);
                Self::for_profile(first, core, head, other)
            }
        }
    }

    /// A standalone emulator's profile: what the profile says, no more.
    pub(super) fn for_standalone(p: &'static Profile) -> Self {
        Self::for_profile(p, Path::new(""), &[], None)
    }

    /// The person chose this profile's core instead (gambatte for an mgba
    /// game). Only a profile that may search is offered.
    fn chosen(p: &'static Profile) -> Self {
        Self::Search {
            profile: p,
            limits: (p.support == Support::PartlyUsable).then(|| limits(p)),
            other: None,
        }
    }

    fn for_profile(
        p: &'static Profile,
        core: &Path,
        head: &[u8],
        other: Option<&'static Profile>,
    ) -> Self {
        if p.not_working_yet {
            let alternative = p.alternative_for(head).and_then(|alt| {
                let path = core.with_file_name(format!("{}.so", alt.core_file));
                path.is_file().then_some((alt, path))
            });
            return Self::NotWorkingYet {
                profile: p,
                alternative,
            };
        }
        match p.support {
            Support::Supported => Self::Search {
                profile: p,
                limits: None,
                other,
            },
            Support::PartlyUsable => Self::Search {
                profile: p,
                limits: Some(limits(p)),
                other,
            },
            Support::ProbeOnly => Self::ProbeOnly { profile: p },
            Support::NotSupported => Self::NotSupported {
                profile: p,
                reason: p
                    .find_refusal
                    .unwrap_or("This core cannot be used by the finder.")
                    .into(),
            },
        }
    }
}

/// The profile's limits in plain words, for the yellow "Works, with
/// limits" note.
fn limits(p: &Profile) -> String {
    if p.notes.is_empty() {
        "some checks are not measured.".into()
    } else {
        p.notes.join(" ")
    }
}

/// What the person is looking for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LookingFor {
    /// A number on screen: the search starts with `exact N`.
    Number,
    /// Pictures (ships, hearts) or not sure: the search starts `unknown`.
    Pictures,
}

/// How a number above 255 is stored, when the profile does not know. Chosen
/// by the person, never assumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NumberOrder {
    Little,
    Big,
}

impl NumberOrder {
    fn command_line(self) -> &'static str {
        match self {
            Self::Little => "order little",
            Self::Big => "order big",
        }
    }
}

/// The person's answer after "Pause and answer".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Answer {
    WentDown,
    WentDownByOne,
    NothingChanged,
    WentUp,
}

impl Answer {
    fn command_word(self) -> &'static str {
        match self {
            Self::WentDown => "decreased",
            Self::WentDownByOne => "decreased-by 1",
            Self::NothingChanged => "same",
            Self::WentUp => "increased",
        }
    }
}

/// The game's pause state as the finder last confirmed it. Only a reply
/// that succeeded sets `Running` or `Paused`; anything else is `Unknown`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum GameState {
    /// Not confirmed: before the session started, or a command failed.
    Unknown,
    Running,
    Paused,
}

/// A click on the page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Action {
    /// "Start the game" (search), or "Check that EmuWiz can read this
    /// game's memory" (probe only).
    Start,
    /// Where the next session starts: my save, a state, or a new game.
    ChooseStart(archivefs_core::cheat_finder::progress::StartPick),
    /// Standalone emulator: which installation's memory cards to use.
    ChooseInstall(usize),
    /// Standalone emulator: a fresh game, or copies of my memory cards.
    SetFresh(bool),
    /// Standalone emulator: keep this session's progress at close.
    SetKeepProgress(bool),
    /// Standalone emulator: run the installed build's compatibility check.
    CheckVersion,
    /// "use 128K instead" (or back to 48K).
    UseOtherProfile,
    /// "Use <gambatte> instead" for a core that is not working yet.
    UseAlternative,
    LookFor(LookingFor),
    SetNumber(String),
    /// Which byte of a number above 255 comes first.
    SetOrder(NumberOrder),
    /// "I'm playing. Take the first snapshot."
    FirstSnapshot,
    /// "Pause and answer".
    PauseAndAnswer,
    /// "Pause game" (Setup and Playing): pauses, the screen stays.
    PauseGame,
    /// "Resume game" (Setup and Playing): resumes, the screen stays.
    ResumeGame,
    Answer(Answer),
    /// "I'm not sure: skip this one": resume with no scan.
    Skip,
    /// "Keep playing".
    KeepPlaying,
    Undo,
    /// "Finish and close the game", or "Stop".
    Close,
    /// "Start again" after the session closed.
    StartAgain,
    // ---- W2 workshop (shown only when the session says writing is on) ----
    /// The value typed for "Set value".
    SetValueText(String),
    /// "Set value" on one place (its address as shown, e.g. `0x85cc`).
    SetAt(String),
    /// "Read again" on one place.
    ReadAt(String),
    /// "Restore original" on one changed place.
    RestoreAt(String),
    /// "Undo my last change".
    UndoWrite,
    /// "Did the game change?" for the last place set.
    Seen(Seen),
    SetCheatName(String),
    /// "Save as a cheat" for the last place set.
    SaveCheat,
    /// "Show saved cheats for this game".
    ShowSaved,
    /// "Apply now" on saved cheat n (1-based): the person's own click. For
    /// an imported cheat it is "Try it": the same protected write, and the
    /// usual question afterwards; only a yes verifies it.
    ApplySaved(CheatId),
    // ---- W5: managing saved cheats ----
    /// "Rename…" on saved cheat n: shows a name field.
    RenameSaved(CheatId),
    SetRenameText(String),
    /// "Rename" in that field.
    ConfirmRename,
    CancelRename,
    /// "Delete…" on saved cheat n: asks first.
    DeleteSaved(CheatId),
    /// "Delete" in that question.
    ConfirmDelete,
    CancelDelete,
    /// The file typed (or chosen) for export or import.
    SetFileText(String),
    /// "Export" (one cheat, or all with `None`) to that file.
    ExportSaved(Option<CheatId>),
    /// "Import" from that file.
    ImportFile,
    /// W8 "Prepare RetroArch cheat file…": the plan only.
    PrepareCht,
    /// W8 "Write it": write that plan (made again by the finder).
    WriteCht,
    /// W8.1: ask before the previewed update.
    AskUpdateCht,
    CancelUpdateCht,
    UpdateCht,
    // ---- W3: holding a value (best effort, the game may run) ----
    /// "Freeze" one place at the typed value.
    FreezeAt(String),
    /// "Unfreeze" one held place.
    UnfreezeAt(String),
    // ---- W4: one scratch state ----
    /// "Save scratch state".
    SaveState,
    /// "Restore scratch state…": asks first.
    RestoreState,
    /// "Restore" in that question.
    ConfirmRestore,
    /// "Cancel" in that question.
    CancelRestore,
    // ---- W6: play with saved cheats (this session only) ----
    /// "Play with saved cheats": the same isolated session, no search.
    PlayWithCheats,
    /// A tick box on saved cheat n: chosen for this session, or not.
    PickSaved(CheatId, bool),
    /// "Allow freezes this session" (best-effort consent).
    AllowFreezes,
    /// "Apply cheats now" (game paused).
    ApplyPicked,
    /// "Re-verify on this version" on saved cheat n.
    ReverifySaved(CheatId),
}

/// One place this session changed, as the finder's `writes` reply says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChangedRow {
    pub address: String,
    pub original: String,
    pub set: Option<u64>,
    /// W3: the finder holds it now.
    pub held: bool,
}

/// One saved cheat, as the finder's `saved` reply says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SavedRow {
    /// Only what is shown; every action goes by `id`.
    pub n: usize,
    pub id: CheatId,
    pub name: String,
    pub label: String,
    pub seen_to_work: bool,
    /// W5: the finder's words for its stage.
    pub stage_words: String,
    /// W5: imported, not verified here (a candidate).
    pub imported: bool,
    /// W5: what an imported cheat's file claimed (shown, never trusted).
    pub carried: Option<String>,
    /// §9.3: recorded with the running emulator core (or one measured
    /// compatible); otherwise Apply and Try it are not offered.
    pub offered: bool,
    /// W6: may be chosen for play here, and is chosen this session.
    pub playable: bool,
    pub picked: bool,
    /// W6: recorded for another emulator version; may be re-verified here.
    pub reverify: bool,
    pub freeze: bool,
}

/// What the page asks the finder slot to do; at most one per click or
/// event.
// One effect at a time; a command keeps its (W5) file path inline so it
// stays `Copy`, which makes `Send` large on purpose.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub(super) enum Effect {
    Start {
        profile: &'static Profile,
        mode: Mode,
    },
    Send(Command),
    Close,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Screen {
    /// 1. Before you start.
    Before,
    /// 2. Starting…
    Starting,
    /// 3. The game is running. Set it up.
    Setup,
    /// 4. Keep playing.
    Playing,
    /// 5. What happened since the last check? (paused)
    Answer,
    /// The result of an answer, still paused: "Keep playing".
    Result,
    /// W6: playing with saved cheats (no search).
    Play,
    /// The probe's report (probe only), closing afterwards.
    Probed(String),
    /// 8. Closed. `probe` keeps the probe's report on screen.
    Closed {
        notice: String,
        scratch: Scratch,
        probe: Option<String>,
    },
}

/// What became of the session's temporary folder, as the engine said.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Scratch {
    /// The engine reported it removed (`scratch_removed` true).
    Removed,
    /// Kept, or the engine did not say it was removed: never shown as
    /// removed.
    Kept,
    /// The start failed before any folder was made.
    NothingStarted,
}

impl Scratch {
    fn from_closing(closing: &Reply) -> Self {
        if closing.json["scratch_removed"] == true {
            Self::Removed
        } else {
            Self::Kept
        }
    }
}

/// One row of the rounds table, as the finder reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct RoundRow {
    pub round: u64,
    pub answer: String,
    pub places: u64,
}

/// One candidate place, as the finder reported it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CandidateRow {
    pub address: String,
    /// Its value after every round it was seen in, `?` when unknown.
    pub history: Vec<String>,
    pub down_by_one_each_time: bool,
    pub bank_known: bool,
    /// Whether this session can change it, or only read it. `None`: not
    /// known.
    pub can_change: Option<bool>,
}

/// The page for one game.
#[derive(Debug)]
pub(super) struct FinderPage {
    pub game: i64,
    /// Where the next session starts (owner 2026-12-02): the player's save,
    /// a state, or a new game. Read once when the page opens.
    pub start: archivefs_core::cheat_finder::progress::StartChoices,
    pub pick: archivefs_core::cheat_finder::progress::StartPick,
    pub availability: Availability,
    /// Set when the session runs on the player's standalone emulator.
    pub standalone: Option<Standalone>,
    /// Set when the session runs on the player's own xemu (original Xbox).
    pub xemu: Option<xemu::XemuStandalone>,
    /// Set when the session runs on the player's own RPCS3 (PlayStation 3).
    pub ps3: Option<ps3::Ps3Standalone>,
    /// The profile the next start uses (48K or 128K for Fuse).
    pub profile: Option<&'static Profile>,
    pub screen: Screen,
    /// The session this page drives; events of any other are ignored.
    pub session: Option<u64>,
    pub mode: Mode,
    pub looking_for: LookingFor,
    pub number: String,
    /// Only used (and asked for) when [`FinderPage::needs_order`].
    pub order: Option<NumberOrder>,
    /// The command that started this search; its value type is used to
    /// read "went down by exactly 1".
    search: Option<Command>,
    /// True while a request is out; the buttons wait for its reply.
    pub waiting: bool,
    /// Stop was asked: every reply still on its way is ignored, and only
    /// the session's end changes the screen.
    pub closing: bool,
    pub rounds: Vec<RoundRow>,
    pub places: Option<u64>,
    pub result_line: Option<String>,
    pub candidates: Vec<CandidateRow>,
    pub undo_available: bool,
    /// Set after an undo, until the next answer.
    pub undone: bool,
    pub error: Option<String>,
    /// The start reply (limits, frame counting) for the advanced details.
    pub details: Option<String>,
    /// The last command sent, so its reply is read correctly.
    sent: Option<Command>,
    /// The game's confirmed pause state (see [`GameState`]).
    pub game_state: GameState,
    /// The `pause` or `play` on its way came from Pause game / Resume game
    /// (or the resume after the start): its reply keeps the screen.
    toggling: bool,
    /// W2: `Ok` when the finder said values can be changed, `Err(why)`
    /// when it said they cannot; `None` before the start reply.
    pub writing: Option<Result<(), String>>,
    /// What the start has to say to the player (a leftover folder, a missing
    /// licence): shown on the session page, not only in Advanced details.
    pub start_notes: Vec<String>,
    pub set_value: String,
    /// The finder's last workshop reply, and whether it was a refusal or a
    /// stop (shown as a warning).
    pub workshop_line: Option<(String, bool)>,
    /// True once the finder stopped a change: writing is off.
    pub writing_stopped: bool,
    pub changed: Vec<ChangedRow>,
    /// The place last set, for "Did the game change?" and "Save".
    pub last_set: Option<String>,
    pub seen: Option<Seen>,
    /// W3: the place last set was frozen (its own question, §8).
    pub last_freeze: bool,
    /// W3 nit: the finder says its last change can be undone (not held).
    pub undo_ready: bool,
    /// W4: the finder's words for the saved scratch state, once saved.
    pub state_saved: Option<String>,
    /// W4: "Restore scratch state…" was clicked; the question is shown.
    pub confirm_restore: bool,
    /// W4 §7: a restore was not confirmed; only Stop or one more restore.
    pub restore_retry: bool,
    pub cheat_name: String,
    pub saved: Option<Vec<SavedRow>>,
    /// W5: the cheat being renamed and the name typed.
    pub renaming: Option<(CheatId, String)>,
    /// W5: the cheat whose delete question is shown.
    pub deleting: Option<CheatId>,
    /// W5: the file for export and import.
    pub file_text: String,
    /// W6: this session plays with saved cheats (no search).
    pub play: bool,
    /// W6: the finder confirmed freeze consent for this session.
    pub freeze_consent: bool,
    /// W8: the last RetroArch cheat file plan or result, in the finder's
    /// words.
    pub cht: Option<ChtView>,
}

/// W8: what the finder said about RetroArch's cheat file for this game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ChtView {
    pub text: String,
    /// The plan can be written: a new file with at least one cheat. Only a
    /// plan (never a result) enables "Write it".
    pub can_write: bool,
    /// W8.1: a plan that adds to the file already there, as typed for the
    /// finder: `<file sha256> <result sha256>`.
    pub update: Option<String>,
    /// W8.1: the update waits for its confirmation.
    pub confirming: bool,
    /// A refusal or a write that did not happen.
    pub warn: bool,
}

/// W8: why a set-once cheat is not in RetroArch's file (shown before the
/// plan; the finder's own reason is in the plan too).
pub(super) const CHT_NOTE: &str = "Make RetroArch's own cheat file for this game, for playing it \
     in RetroArch without EmuWiz. Only verified freeze cheats go in, all turned off: you turn one \
     on in RetroArch (Quick Menu > Cheats). A cheat that changes a value once cannot go in: \
     RetroArch's cheat files have no \"once\"; a RetroArch cheat writes its value every frame \
     while it is on, so it would become a freeze nobody tested. Those cheats stay usable here. \
     An existing cheat file is never replaced: new cheats are added to it only after you have \
     seen and confirmed the update, with a backup, and everything in it is kept. RetroArch must \
     be closed: it rewrites the file itself when it closes and remembers a cheat you turned on, \
     so it is on next time too. Undo is in History & Undo, also after you have played.";

impl FinderPage {
    /// W7: the scratch state section is drawn only for a search session
    /// whose machine may save scratch states (Spectrum 48K; never the Game
    /// Boy, owner 2026-11-28). The finder refuses them anyway; this keeps
    /// the page from offering a button that can only be refused.
    pub(super) fn states_offered(&self) -> bool {
        !self.play
            && matches!(&self.availability, Availability::Search { profile, .. }
                if archivefs_core::cheat_finder::write::profile_may_savestate(profile.id))
    }

    pub(super) fn new(game: i64, availability: Availability) -> Self {
        let profile = match &availability {
            Availability::Search { profile, .. } | Availability::ProbeOnly { profile } => {
                Some(*profile)
            }
            _ => None,
        };
        let mode = match availability {
            Availability::ProbeOnly { .. } => Mode::Probe,
            _ => Mode::Find,
        };
        Self {
            game,
            start: Default::default(),
            pick: Default::default(),
            availability,
            standalone: None,
            xemu: None,
            ps3: None,
            profile,
            screen: Screen::Before,
            session: None,
            mode,
            looking_for: LookingFor::Pictures,
            number: String::new(),
            order: None,
            search: None,
            waiting: false,
            closing: false,
            rounds: Vec::new(),
            places: None,
            result_line: None,
            candidates: Vec::new(),
            undo_available: false,
            undone: false,
            error: None,
            details: None,
            sent: None,
            game_state: GameState::Unknown,
            toggling: false,
            writing: None,
            start_notes: Vec::new(),
            set_value: String::new(),
            workshop_line: None,
            writing_stopped: false,
            changed: Vec::new(),
            last_set: None,
            seen: None,
            last_freeze: false,
            undo_ready: false,
            state_saved: None,
            confirm_restore: false,
            restore_retry: false,
            cheat_name: String::new(),
            saved: None,
            renaming: None,
            deleting: None,
            file_text: String::new(),
            play: false,
            freeze_consent: false,
            cht: None,
        }
    }

    /// W8: RetroArch cheat files are offered where the export is measured.
    pub(super) fn cht_offered(&self) -> bool {
        self.profile
            .is_some_and(|p| archivefs_core::cheat_finder::native_export::rule_for(p.id).is_some())
    }

    /// The game window is open (from start until the session closed).
    pub(super) fn running(&self) -> bool {
        !matches!(self.screen, Screen::Before | Screen::Closed { .. })
    }

    /// Stop was asked for this page's session (here or elsewhere): from now
    /// on only its end changes the screen.
    pub(super) fn stopping(&mut self) {
        if self.running() {
            self.waiting = true;
            self.closing = true;
            // A start that is still waiting for the emulator ends now.
            if self.screen == Screen::Starting {
                archivefs_core::cheat_finder::standalone::cancel_start();
            }
        }
    }

    /// The slot accepted a start for `session`.
    pub(super) fn started_as(&mut self, session: u64) {
        self.session = Some(session);
        self.screen = Screen::Starting;
        self.waiting = true;
    }

    /// The slot refused a start or a command: shown, nothing else changes.
    pub(super) fn refused(&mut self, why: impl Into<String>) {
        if self.closing {
            // Still closing: keep waiting for the end.
            return;
        }
        self.waiting = false;
        self.sent = None;
        self.toggling = false;
        if self.screen == Screen::Starting {
            self.screen = Screen::Before;
            self.session = None;
        }
        self.error = Some(why.into());
    }

    /// A click. Returns what the slot must do, if anything.
    pub(super) fn act(&mut self, action: Action) -> Option<Effect> {
        if self.waiting && !matches!(action, Action::Close) {
            return None;
        }
        self.error = None;
        match (action, &self.screen) {
            (Action::UseOtherProfile, Screen::Before) => {
                if let Availability::Search { profile, other, .. } = &mut self.availability
                    && let Some(o) = other.take()
                {
                    *other = Some(*profile);
                    *profile = o;
                    self.profile = Some(o);
                }
                None
            }
            (Action::UseAlternative, Screen::Before) => {
                if let Availability::NotWorkingYet {
                    alternative: Some((alt, _)),
                    ..
                } = &self.availability
                {
                    let alt = *alt;
                    self.availability = Availability::chosen(alt);
                    self.profile = Some(alt);
                    self.mode = Mode::Find;
                }
                None
            }
            (Action::LookFor(l), Screen::Setup | Screen::Before) => {
                self.looking_for = l;
                None
            }
            (Action::SetNumber(n), _) => {
                self.number = n;
                None
            }
            (Action::SetValueText(v), _) => {
                self.set_value = v;
                None
            }
            (Action::SetCheatName(n), _) => {
                self.cheat_name = n;
                None
            }
            (Action::SetRenameText(t), _) => {
                if let Some((_, name)) = &mut self.renaming {
                    *name = t;
                }
                None
            }
            (Action::SetFileText(t), _) => {
                self.file_text = t;
                None
            }
            (a, Screen::Result | Screen::Play) if self.workshop_shown() => self.workshop_act(a),
            // The same for xemu; and nothing starts on an installation
            // the player has not chosen.
            (Action::Start | Action::PlayWithCheats, Screen::Before)
                if self.xemu.as_ref().is_some_and(|x| !x.may_start()) =>
            {
                None
            }
            (Action::Start | Action::PlayWithCheats, Screen::Before)
                if self.ps3.as_ref().is_some_and(|p| !p.may_start()) =>
            {
                None
            }
            (Action::PlayWithCheats, Screen::Before) => {
                let profile = self.profile?;
                self.play = true;
                Some(Effect::Start {
                    profile,
                    mode: Mode::Find,
                })
            }
            (Action::SetOrder(o), Screen::Setup) => {
                self.order = Some(o);
                None
            }
            // Nothing starts while the look at the emulator is running.
            (Action::Start | Action::CheckVersion, Screen::Before)
                if self
                    .standalone
                    .as_ref()
                    .is_some_and(|s| s.looking.is_some()) =>
            {
                None
            }
            (Action::Start, Screen::Before) => {
                let profile = self.profile?;
                if let Some(standalone) = &mut self.standalone {
                    standalone.checking = false;
                }
                Some(Effect::Start {
                    profile,
                    mode: self.mode,
                })
            }
            (Action::ChooseInstall(index), Screen::Before) => {
                if let Some(standalone) = &mut self.standalone
                    && index < standalone.installs.len()
                {
                    standalone.install = Some(index);
                }
                if let Some(xemu) = &mut self.xemu {
                    xemu.choose(index);
                }
                None
            }
            (Action::SetFresh(fresh), Screen::Before) => {
                if let Some(standalone) = &mut self.standalone {
                    standalone.fresh = fresh;
                }
                if let Some(xemu) = &mut self.xemu {
                    xemu.fresh = fresh;
                }
                if let Some(ps3) = &mut self.ps3 {
                    ps3.fresh = fresh || !ps3.has_saves;
                }
                None
            }
            (Action::SetKeepProgress(keep), Screen::Before) => {
                if let Some(standalone) = &mut self.standalone {
                    standalone.keep_progress = keep;
                }
                None
            }
            (Action::CheckVersion, Screen::Before) => {
                let profile = self.profile?;
                let standalone = self.standalone.as_mut()?;
                standalone.checking = true;
                // The check starts, reports and closes, like a probe.
                self.mode = Mode::Probe;
                Some(Effect::Start {
                    profile,
                    mode: Mode::Probe,
                })
            }
            // "Check again" before a session: look at the emulator again.
            (Action::StartAgain, Screen::Before) if self.standalone.is_some() => {
                self.standalone = self.standalone.take().map(|s| {
                    let chosen = s.chosen_config();
                    let (fresh, keep_progress) = (s.fresh, s.keep_progress);
                    let mut again = Standalone::look_at_players(s.content, chosen);
                    again.fresh = fresh;
                    again.keep_progress = keep_progress;
                    again
                });
                None
            }
            (Action::StartAgain, Screen::Before) if self.ps3.is_some() => {
                self.ps3 = self.ps3.take().map(ps3::Ps3Standalone::look_again);
                None
            }
            // "Check again" before an xemu session: look at xemu again.
            (Action::StartAgain, Screen::Before) if self.xemu.is_some() => {
                self.xemu = self.xemu.take().map(xemu::XemuStandalone::look_again);
                None
            }
            (Action::StartAgain, Screen::Closed { .. }) if self.xemu.is_some() => {
                let availability = self.availability.clone();
                let xemu = self.xemu.take().map(xemu::XemuStandalone::look_again);
                *self = Self::new(self.game, availability);
                self.xemu = xemu;
                None
            }
            (Action::StartAgain, Screen::Closed { .. }) => {
                let availability = self.availability.clone();
                // The check may have passed: look at the emulator again.
                // On its own thread; the player's choice of installation
                // stays theirs.
                let standalone = self.standalone.take().map(|s| {
                    let chosen = s.chosen_config();
                    Standalone::look_at_players(s.content, chosen)
                });
                *self = Self::new(self.game, availability);
                self.standalone = standalone;
                None
            }
            (Action::FirstSnapshot, Screen::Setup) => {
                let line = match self.looking_for {
                    LookingFor::Pictures => "start u8 unknown".to_string(),
                    LookingFor::Number => match self.number.trim().parse::<u32>() {
                        Ok(n) if n <= 255 => format!("start u8 exact {n}"),
                        Ok(n) if n <= 65_535 => format!("start u16 exact {n}"),
                        _ => {
                            self.error =
                                Some("Type the number you can see, from 0 to 65535.".into());
                            return None;
                        }
                    },
                };
                let order = match (self.needs_order(), self.order) {
                    (false, _) => None,
                    (true, Some(order)) => Some(order),
                    (true, None) => {
                        self.error = Some("Choose how the number is stored first.".into());
                        return None;
                    }
                };
                let effect = self.command(&line);
                if let Some(Effect::Send(cmd)) = effect {
                    self.search = Some(cmd);
                }
                match order {
                    // First the order; its reply sends the start.
                    Some(order) => self.command(order.command_line()),
                    None => effect,
                }
            }
            (Action::PauseAndAnswer, Screen::Playing) => self.command("pause"),
            // Only on Setup and Playing: Answer and Result keep the game
            // paused so the snapshot stays valid ("Keep playing" resumes).
            (Action::PauseGame, Screen::Setup | Screen::Playing)
                if self.game_state != GameState::Paused =>
            {
                self.toggle("pause")
            }
            (Action::ResumeGame, Screen::Setup | Screen::Playing)
                if self.game_state != GameState::Running =>
            {
                self.toggle("play")
            }
            (Action::Answer(a), Screen::Answer) => self.command(a.command_word()),
            (Action::Skip, Screen::Answer) => self.command("play"),
            (Action::KeepPlaying, Screen::Result) => self.command("play"),
            (Action::Undo, Screen::Result | Screen::Answer) if self.undo_available => {
                self.command("undo")
            }
            (Action::Close, _) if self.running() => {
                self.stopping();
                Some(Effect::Close)
            }
            _ => None,
        }
    }

    /// The workshop panel is offered: the finder said writing is on, and
    /// the search is down to the candidates.
    /// The change panel is drawn only where its clicks are handled: on
    /// the Result screen and when playing with saved cheats. (Found live:
    /// after "Keep playing" it was still drawn, and "Yes, it changed" did
    /// nothing.)
    pub(super) fn workshop_shown(&self) -> bool {
        self.workshop_open() && matches!(self.screen, Screen::Result | Screen::Play)
    }

    pub(super) fn workshop_open(&self) -> bool {
        matches!(self.writing, Some(Ok(())))
            && self.running()
            && (self.play || matches!(self.places, Some(n) if n > 0 && n <= CANDIDATES_AT))
    }

    fn width(&self) -> &'static str {
        self.search
            .as_ref()
            .and_then(Command::search_width)
            .unwrap_or("u8")
    }

    /// A workshop click, on the Result screen. Changes need the game
    /// paused (the finder checks it again before every change).
    fn workshop_act(&mut self, action: Action) -> Option<Effect> {
        let paused = self.game_state == GameState::Paused;
        let need_pause = |page: &mut Self| {
            page.error = Some("Pause the game first (Pause game), then try again.".into());
            None
        };
        match action {
            Action::SetAt(address) => {
                if !paused {
                    return need_pause(self);
                }
                let value = self.set_value.trim().to_string();
                if value.is_empty() {
                    self.error = Some("Type the value to set.".into());
                    return None;
                }
                self.command(&format!("set {address} {value} {}", self.width()))
            }
            Action::ReadAt(address) => self.command(&format!("read {address} {}", self.width())),
            Action::FreezeAt(address) => {
                let value = self.set_value.trim().to_string();
                if value.is_empty() {
                    self.error = Some("Type the value to freeze at.".into());
                    return None;
                }
                self.command(&format!("freeze {address} {value} {}", self.width()))
            }
            Action::UnfreezeAt(address) => self.command(&format!("unfreeze {address}")),
            Action::SaveState => {
                if !paused {
                    return need_pause(self);
                }
                self.command("save-state")
            }
            Action::RestoreState => {
                self.confirm_restore = self.state_saved.is_some();
                None
            }
            Action::CancelRestore => {
                self.confirm_restore = false;
                None
            }
            Action::ConfirmRestore => {
                self.confirm_restore = false;
                if !paused && !self.restore_retry {
                    return need_pause(self);
                }
                self.command("restore-state")
            }
            Action::RestoreAt(address) => {
                if !paused {
                    return need_pause(self);
                }
                self.command(&format!("restore {address}"))
            }
            Action::UndoWrite => {
                if !paused {
                    return need_pause(self);
                }
                self.command("undo-write")
            }
            Action::Seen(seen) => {
                let address = self.last_set.clone()?;
                let word = match seen {
                    Seen::Yes => "yes",
                    Seen::No => "no",
                    Seen::Unsure => "unsure",
                };
                self.command(&format!("seen {address} {word}"))
            }
            Action::SaveCheat => {
                let address = self.last_set.clone()?;
                if self.seen != Some(Seen::Yes) {
                    self.error = Some(if self.last_freeze {
                        "Save is for a freeze that held: answer \"Yes, it stayed fixed\" first, \
                         after the game tried to change it."
                            .into()
                    } else {
                        "Save is for a change you saw in the game: answer \"Yes, it changed\" \
                         first."
                            .into()
                    });
                    return None;
                }
                let name = self.cheat_name.trim().to_string();
                if name.is_empty() {
                    self.error = Some("Give the cheat a name first.".into());
                    return None;
                }
                self.command(&format!("save {address} {name}"))
            }
            Action::ShowSaved => self.command("saved"),
            Action::RenameSaved(id) => {
                let name = self.saved_row(id)?.name.clone();
                self.deleting = None;
                self.renaming = Some((id, name));
                None
            }
            Action::CancelRename => {
                self.renaming = None;
                None
            }
            Action::ConfirmRename => {
                let (id, name) = self.renaming.clone()?;
                let name = name.trim().to_string();
                if name.is_empty() {
                    self.error = Some("Give the cheat a name first.".into());
                    return None;
                }
                self.renaming = None;
                self.command(&format!("rename id:{} {name}", id.as_str()))
            }
            Action::DeleteSaved(id) => {
                self.saved_row(id)?;
                self.renaming = None;
                self.deleting = Some(id);
                None
            }
            Action::CancelDelete => {
                self.deleting = None;
                None
            }
            Action::ConfirmDelete => {
                let id = self.deleting.take()?;
                self.command(&format!("delete id:{}", id.as_str()))
            }
            Action::ExportSaved(which) => {
                let file = self.file_line()?;
                let which =
                    which.map_or_else(|| "all".to_string(), |id| format!("id:{}", id.as_str()));
                self.command(&format!("export {which} {file}"))
            }
            Action::ImportFile => {
                let file = self.file_line()?;
                self.command(&format!("import {file}"))
            }
            Action::PrepareCht => {
                if !self.cht_offered() {
                    return None;
                }
                self.command("retroarch-cht")
            }
            Action::WriteCht => {
                if !self.cht.as_ref().is_some_and(|c| c.can_write) {
                    return None;
                }
                self.command("retroarch-cht write")
            }
            Action::AskUpdateCht => {
                let c = self.cht.as_mut()?;
                c.confirming = c.update.is_some();
                None
            }
            Action::CancelUpdateCht => {
                self.cht.as_mut()?.confirming = false;
                None
            }
            Action::UpdateCht => {
                let c = self.cht.as_mut().filter(|c| c.confirming)?;
                c.confirming = false;
                let update = c.update.take()?;
                self.command(&format!("retroarch-cht update {update}"))
            }
            Action::PickSaved(id, on) => {
                self.saved_row(id)?;
                let word = if on { "pick" } else { "unpick" };
                self.command(&format!("{word} id:{}", id.as_str()))
            }
            Action::AllowFreezes => self.command("allow-freezes"),
            Action::ApplyPicked => {
                if !self.saved.iter().flatten().any(|r| r.picked) {
                    self.error = Some("Tick the cheats to use first.".into());
                    return None;
                }
                if !paused {
                    return need_pause(self);
                }
                self.command("apply-picked")
            }
            Action::ReverifySaved(id) => {
                if !self.saved_row(id).is_some_and(|r| r.reverify) {
                    return None;
                }
                if !paused {
                    return need_pause(self);
                }
                self.command(&format!("reverify id:{}", id.as_str()))
            }
            Action::ApplySaved(id) => {
                if !self.saved_row(id).is_some_and(|r| r.offered) {
                    self.error = Some(NOT_OFFERED.into());
                    return None;
                }
                if !paused {
                    return need_pause(self);
                }
                self.command(&format!("apply id:{}", id.as_str()))
            }
            other => {
                // Not a workshop click: the Result screen's own handling.
                self.workshop_fallthrough(other)
            }
        }
    }

    /// The Result screen's non-workshop clicks, as before W2.
    fn workshop_fallthrough(&mut self, action: Action) -> Option<Effect> {
        match action {
            Action::KeepPlaying => self.command("play"),
            Action::Undo if self.undo_available => self.command("undo"),
            Action::PauseGame if self.game_state != GameState::Paused => self.toggle("pause"),
            Action::ResumeGame if self.game_state != GameState::Running => self.toggle("play"),
            Action::Close if self.running() => {
                self.stopping();
                Some(Effect::Close)
            }
            _ => None,
        }
    }

    /// A workshop reply: the finder's own words; after any change the page
    /// asks for `writes` so the table is the finder's record.
    fn on_workshop_reply(&mut self, sent: Command, reply: &Reply) -> Option<Effect> {
        let j = &reply.json;
        // A refusal is a reason in words; an import's "refused" is its list
        // of rows not imported (F-w5-import-refresh).
        let refusal = j["refused"].is_string();
        let warn = refusal || j.get("stopped").is_some();
        if j.get("stopped").is_some() {
            self.writing_stopped = true;
        }
        match sent {
            Command::RetroArchCht(step) => {
                let write = step != ChtStep::Plan;
                let closed = j["retroarch_closed"] != false;
                let included = j["included"].as_array().is_some_and(|a| !a.is_empty());
                self.cht = Some(ChtView {
                    text: reply.text.clone(),
                    can_write: !write && !refusal && closed && j["file"] == "absent" && included,
                    update: match (j["file_sha256"].as_str(), j["result_sha256"].as_str()) {
                        (Some(file), Some(result))
                            if !write && !refusal && closed && j["file"] == "update" =>
                        {
                            Some(format!("{file} {result}"))
                        }
                        _ => None,
                    },
                    confirming: false,
                    warn: refusal || !closed || (write && j["written"] != true),
                });
                return None;
            }
            Command::SaveState if j["saved"] == true => {
                self.state_saved = Some(reply.text.clone());
            }
            Command::RestoreState => {
                if j["restored"] == true {
                    self.restore_retry = false;
                    self.last_set = None;
                    self.seen = None;
                    self.game_state = GameState::Paused;
                } else if j["game"] == "unknown" {
                    // Never report a state it may not be in.
                    self.restore_retry = true;
                    self.game_state = GameState::Unknown;
                }
            }
            Command::Writes => {
                self.undo_ready = j["undo_ready"] != false;
                self.changed = j["changes"]
                    .as_array()
                    .map(|rows| {
                        rows.iter()
                            .map(|r| ChangedRow {
                                address: r["address"].as_str().unwrap_or("?").to_string(),
                                original: r["original"].as_str().unwrap_or("?").to_string(),
                                set: r["set"].as_u64(),
                                held: r["held"] == true,
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                return None;
            }
            Command::Saved => {
                // The panel lists them itself; the finder's own text is
                // worded for the command line ("use apply <n>").
                self.workshop_line = None;
                self.saved = Some(
                    j["cheats"]
                        .as_array()
                        .map(|rows| {
                            rows.iter()
                                .filter_map(|r| {
                                    Some(SavedRow {
                                        n: r["n"].as_u64().unwrap_or(0) as usize,
                                        id: CheatId::parse(r["id"].as_str()?)?,
                                        name: r["name"].as_str().unwrap_or("?").to_string(),
                                        label: r["label"].as_str().unwrap_or("").to_string(),
                                        seen_to_work: r["stage"] == 3,
                                        stage_words: r["stage_words"]
                                            .as_str()
                                            .unwrap_or("")
                                            .to_string(),
                                        imported: r["imported"] == true,
                                        carried: r["carried"].as_str().map(str::to_string),
                                        offered: r["offered"] == true,
                                        playable: r["playable"] == true,
                                        picked: r["picked"] == true,
                                        reverify: r["reverify"] == true,
                                        freeze: r["kind"] == "freeze",
                                    })
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                );
                // A question about a cheat that is no longer listed is over.
                if self.deleting.is_some_and(|id| self.saved_row(id).is_none()) {
                    self.deleting = None;
                }
                if self
                    .renaming
                    .as_ref()
                    .is_some_and(|(id, _)| self.saved_row(*id).is_none())
                {
                    self.renaming = None;
                }
                return None;
            }
            // Deleted since the list was shown, in another window say: show
            // the list again, and why nothing was done.
            Command::Rename { .. }
            | Command::Delete(_)
            | Command::Export { .. }
            | Command::Pick { .. }
            | Command::Apply(_)
            | Command::Reverify(_)
                if j["gone"] == true =>
            {
                self.workshop_line = Some((reply.text.clone(), true));
                return self.command("saved");
            }
            // W5: a change to the saved list: show it again, with the
            // finder's own words.
            Command::Rename { .. }
            | Command::Delete(_)
            | Command::Import(_)
            | Command::Pick { .. }
                if !refusal =>
            {
                self.workshop_line = Some((reply.text.clone(), false));
                return self.command("saved");
            }
            Command::Seen { seen, .. } if j["verified"] == true => {
                self.seen = Some(seen);
                self.workshop_line = Some((reply.text.clone(), false));
                return self.command("saved");
            }
            Command::AllowFreezes if j["freeze_consent"] == true => {
                self.freeze_consent = true;
            }
            Command::SetValue { .. }
            | Command::Freeze { .. }
            | Command::Apply(_)
            | Command::Reverify(_)
                if j["written"] == true =>
            {
                self.last_set = j["address"].as_str().map(str::to_string);
                self.last_freeze = j["held"] == true;
                self.seen = None;
                self.cheat_name.clear();
            }
            Command::RestoreOriginal { .. } | Command::UndoWrite if j["written"] == true => {
                if self.last_set.as_deref() == j["address"].as_str() {
                    self.last_set = None;
                }
            }
            // A refused answer (a freeze Yes before the game tried to
            // change the value) is not an answer.
            Command::Seen { seen, .. } if !refusal => self.seen = Some(seen),
            _ => {}
        }
        self.workshop_line = Some((reply.text.clone(), warn));
        let changed = j["written"] == true
            || j["restored"] == true
            || j.get("stopped").is_some()
            || j["event"] == "unfreeze"
            || j["held"] == false
            || j["released"].as_u64().is_some_and(|n| n > 0);
        if changed {
            self.command("writes")
        } else {
            None
        }
    }

    /// The typed number needs two bytes and this game's profile does not
    /// know their order, so the finder would refuse the search without one.
    pub(super) fn needs_order(&self) -> bool {
        self.looking_for == LookingFor::Number
            && self
                .profile
                .is_some_and(|p| p.byte_order.1 == Basis::NotMeasured)
            && self
                .number
                .trim()
                .parse::<u32>()
                .is_ok_and(|n| (256..=65_535).contains(&n))
    }

    /// `pause` or `play` whose reply keeps the screen.
    fn toggle(&mut self, line: &str) -> Option<Effect> {
        let effect = self.command(line);
        self.toggling = effect.is_some();
        effect
    }

    /// The game line for the live screens: what is on its way, else the
    /// last confirmed state. Never claims a state before its reply.
    pub(super) fn game_line(&self) -> String {
        if self.closing {
            return "Game: closing…".into();
        }
        if self.waiting {
            return match self.sent {
                Some(Command::Pause) => "Game: pausing…".into(),
                Some(Command::Play) => "Game: resuming…".into(),
                _ => "Game: the finder is taking a snapshot (it pauses the game)…".into(),
            };
        }
        match (self.game_state, &self.screen) {
            (GameState::Running, _) => "Game: running".into(),
            (GameState::Paused, Screen::Answer) => "Game: paused by Cheat Finder. It stays \
                paused until you answer, so the snapshot stays valid."
                .into(),
            (GameState::Paused, Screen::Result) => "Game: paused by Cheat Finder. It stays \
                paused until you press Keep playing."
                .into(),
            (GameState::Paused, _) => "Game: paused by Cheat Finder".into(),
            (GameState::Unknown, _) => {
                "Game: not known (the last command did not confirm it)".into()
            }
        }
    }

    fn saved_row(&self, id: CheatId) -> Option<&SavedRow> {
        self.saved.as_ref()?.iter().find(|r| r.id == id)
    }

    /// W5: the file typed for export or import, checked for what the
    /// command line cannot carry (`#` starts a comment there).
    /// `None`: refused, with the reason shown.
    fn file_line(&mut self) -> Option<String> {
        let file = self.file_text.trim().to_string();
        if file.is_empty() {
            self.error = Some("Type or choose the file first.".into());
            return None;
        }
        if file.contains('#') {
            self.error = Some("A file name with # cannot be used here; choose another.".into());
            return None;
        }
        Some(file)
    }

    /// One finder command through the finder's own parser.
    fn command(&mut self, line: &str) -> Option<Effect> {
        let ty = match self.search {
            Some(Command::Start { ty, .. }) => Some(ty),
            _ => None,
        };
        match parse_line(line, ty) {
            Ok(Some(cmd)) => {
                self.waiting = true;
                self.sent = Some(cmd);
                Some(Effect::Send(cmd))
            }
            Ok(None) => None,
            Err(e) => {
                self.error = Some(format!("{e:?}"));
                None
            }
        }
    }

    /// An event from the lane. Returns a follow-up, if any (after the first
    /// snapshot the game resumes by itself).
    pub(super) fn on_event(&mut self, event: LaneEvent) -> Option<Effect> {
        if Some(event.session()) != self.session {
            // Another (older) session: never enters this search.
            return None;
        }
        if (self.closing || matches!(self.screen, Screen::Closed { .. }))
            && matches!(event, LaneEvent::Started { .. } | LaneEvent::Answer { .. })
        {
            // A late reply after Stop, Back or the end: never brings a
            // button (or the session) back.
            return None;
        }
        match event {
            LaneEvent::Started { reply, .. } => {
                self.waiting = false;
                self.details = Some(reply.text.clone());
                self.start_notes = reply.json["notes"]
                    .as_array()
                    .map(|a| {
                        a.iter()
                            .filter_map(|n| n.as_str().map(str::to_string))
                            .collect()
                    })
                    .unwrap_or_default();
                self.writing = Some(match &reply.json["writing"] {
                    w if w["available"] == true => Ok(()),
                    w => Err(w["reason"]
                        .as_str()
                        .unwrap_or("this session cannot change values")
                        .to_string()),
                });
                if self.mode == Mode::Probe {
                    self.screen = Screen::Probed(reply.text);
                    self.waiting = true;
                    self.closing = true;
                    return Some(Effect::Close);
                }
                // The start leaves the game paused (the adapter measured
                // pausing); resume it so Setup is what it says.
                self.game_state = GameState::Paused;
                if self.play {
                    // W6: stays paused; the saved cheats are listed and
                    // nothing is applied until the person chooses.
                    self.screen = Screen::Play;
                    return self.command("saved");
                }
                self.screen = Screen::Setup;
                self.toggle("play")
            }
            LaneEvent::StartFailed { failure, .. } => {
                self.waiting = false;
                self.closing = false;
                // RetroArch's last output, under "Advanced details" (where
                // it can be selected and copied); also kept on disk.
                if let Some(output) = &failure.diagnostics {
                    self.details = Some(format!(
                        "What RetroArch reported before it stopped:\n{output}"
                    ));
                }
                let mut notice = failure.reason;
                let scratch = match &failure.closing {
                    Some(closing) => {
                        notice.push('\n');
                        notice.push_str(&closing.text);
                        Scratch::from_closing(closing)
                    }
                    None => Scratch::NothingStarted,
                };
                self.screen = Screen::Closed {
                    notice,
                    scratch,
                    probe: None,
                };
                None
            }
            LaneEvent::Answer { result, .. } => {
                self.waiting = false;
                let sent = self.sent.take();
                let toggling = std::mem::take(&mut self.toggling);
                match result {
                    Err(e) => {
                        // Not confirmed: never report a state it may not be in.
                        self.game_state = GameState::Unknown;
                        self.error = Some(format!(
                            "{e} The game's state is not known; use Pause game or \
                             Resume game to try again."
                        ));
                        None
                    }
                    Ok(reply) => self.on_reply(sent, toggling, &reply),
                }
            }
            LaneEvent::Notice { reply, .. } => {
                // W3: holding stopped by itself; the finder released every
                // held value. Shown as a warning; the table says so at once.
                if reply.json.get("stopped").is_some() {
                    self.writing_stopped = true;
                }
                for row in &mut self.changed {
                    row.held = false;
                }
                self.workshop_line = Some((reply.text, true));
                None
            }
            LaneEvent::Ended { why, closing, .. } => {
                self.waiting = false;
                self.closing = false;
                let mut notice = String::new();
                if why == EndReason::ChildExited {
                    notice.push_str("The game window was closed. ");
                }
                notice.push_str(&closing.text);
                let probe = match &self.screen {
                    Screen::Probed(report) => Some(report.clone()),
                    _ => None,
                };
                self.screen = Screen::Closed {
                    notice,
                    scratch: Scratch::from_closing(&closing),
                    probe,
                };
                None
            }
        }
    }

    fn on_reply(&mut self, sent: Option<Command>, toggling: bool, reply: &Reply) -> Option<Effect> {
        match sent {
            // Only FirstSnapshot sends an order: now the search it was for.
            Some(Command::Order(_)) => {
                let start = self.search?;
                self.waiting = true;
                self.sent = Some(start);
                Some(Effect::Send(start))
            }
            Some(Command::Start { .. }) => {
                self.read_scan(reply);
                // The snapshot paused the game: let it run again.
                self.game_state = GameState::Paused;
                self.screen = Screen::Playing;
                self.command("play")
            }
            Some(Command::Pause) => {
                self.game_state = GameState::Paused;
                if !toggling {
                    self.screen = Screen::Answer;
                }
                None
            }
            Some(Command::Play) => {
                self.game_state = GameState::Running;
                if !toggling {
                    self.screen = Screen::Playing;
                    self.result_line = None;
                }
                None
            }
            Some(Command::Compare(_)) => {
                // A compare runs paused and leaves the game paused.
                self.game_state = GameState::Paused;
                let before = self.places;
                self.read_scan(reply);
                self.undone = false;
                self.result_line = self.places.map(|n| match before {
                    Some(b) => format!("{} left (was {})", places(n), thousands(b)),
                    None => format!("{} left", places(n)),
                });
                self.screen = Screen::Result;
                None
            }
            Some(cmd) if Workshop::is_workshop(&cmd) => self.on_workshop_reply(cmd, reply),
            Some(Command::Undo) => {
                // Undo does not touch the game: the state stays as it was
                // confirmed (never "paused" after a failed resume).
                self.read_scan(reply);
                self.undone = true;
                self.result_line = None;
                self.screen = Screen::Result;
                None
            }
            _ => None,
        }
    }

    /// Rounds, places and candidates exactly as the finder reported them.
    fn read_scan(&mut self, reply: &Reply) {
        let json = &reply.json;
        self.places = json["survivors"].as_u64();
        self.undo_available = json["undo_available"] == true;
        self.rounds = json["rounds"]
            .as_array()
            .map(|rows| {
                rows.iter()
                    .map(|r| RoundRow {
                        round: r["round"].as_u64().unwrap_or(0),
                        answer: answer_words(r["command"].as_str().unwrap_or("")),
                        places: r["survivors"].as_u64().unwrap_or(0),
                    })
                    .collect()
            })
            .unwrap_or_default();
        self.candidates = match self.places {
            Some(n) if n <= CANDIDATES_AT => candidates(&json["candidates"]),
            _ => Vec::new(),
        };
    }
}

fn candidates(json: &Json) -> Vec<CandidateRow> {
    let mut rows: Vec<CandidateRow> = json
        .as_array()
        .map(|list| {
            list.iter()
                .map(|c| CandidateRow {
                    address: c["address"].as_str().unwrap_or("?").to_string(),
                    history: c["history"]
                        .as_array()
                        .map(|h| {
                            h.iter()
                                .map(|v| match v {
                                    Json::Null => "?".to_string(),
                                    v => v.to_string(),
                                })
                                .collect()
                        })
                        .unwrap_or_default(),
                    down_by_one_each_time: c["down_by_one_each_time"] == true,
                    bank_known: c["bank_known"] != false,
                    can_change: c["can_change"].as_bool(),
                })
                .collect()
        })
        .unwrap_or_default();
    // "Went down by exactly 1 each time" first; otherwise the finder's order.
    rows.sort_by_key(|r| !r.down_by_one_each_time);
    rows
}

/// The person's answer in their words, from the finder's command text.
fn answer_words(command: &str) -> String {
    let c = command.trim();
    if c.starts_with("start") {
        "First snapshot".into()
    } else if c.starts_with("decreased-by") {
        "Went down by exactly 1".into()
    } else if c.starts_with("decreased") {
        "Went down".into()
    } else if c.starts_with("increased") {
        "Went up".into()
    } else if c.starts_with("same") || c.starts_with("unchanged") {
        "Nothing changed".into()
    } else {
        c.to_string()
    }
}

fn places(n: u64) -> String {
    if n == 1 {
        "1 place".into()
    } else {
        format!("{} places", thousands(n))
    }
}

/// 48769 -> "48,769".
pub(super) fn thousands(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}
