//! A Cheat Finder run on a standalone emulator: the same search and the
//! same workshop as a RetroArch run ([`FinderRun`]), on a
//! [`StandaloneSession`].
//!
//! Nothing here is specific to one emulator. The emulator's backend is
//! both its memory ([`MemoryBackend`]) and its checked writes
//! ([`WorkSession`]); the search and the workshop are the existing ones.
//!
//! [`FinderRun`]: crate::cheat_finder::finder::FinderRun

use std::path::{Path, PathBuf};
use std::time::Duration;

use archivefs_memscan::MemoryBackend;
use serde_json::json;

use super::{Environment, SaveChoice, StandaloneEmulator, StandaloneSession, Waits};
use crate::cheat_finder::cheat_store::CheatStore;
use crate::cheat_finder::finder::{
    ProfiledBackend, Reply, Search, StartFailure, apply_profile, describe, frames_reply,
};
use crate::cheat_finder::lane::LaneSession;
use crate::cheat_finder::profiles::Profile;
use crate::cheat_finder::scratch_cleanup::Discard;
use crate::cheat_finder::script::Command;
use crate::cheat_finder::work_session::WorkSession;
use crate::cheat_finder::workshop::Workshop;
use archivefs_memscan::Region;

/// What a standalone run needs to start.
pub struct StandaloneArgs {
    pub profile: &'static Profile,
    /// Where the session folder is made (the owner's alone).
    pub scratch_parent: PathBuf,
    /// The game. Only read.
    pub content: PathBuf,
    pub saves: SaveChoice,
    pub environment: Environment,
    pub waits: Waits,
    /// Where evidence of a stopped change is kept.
    pub kept_logs: Result<PathBuf, String>,
    /// Where saved cheats live.
    pub store_root: Result<PathBuf, String>,
    pub blind: bool,
}

/// What the player chose when starting a session on a standalone emulator,
/// whichever emulator it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PlayerStart {
    /// Copies of the player's own saves, or a fresh game.
    pub saves: SaveChoice,
    /// Keep the session's progress at close (the emulator's own verified
    /// save route; backed up first, undoable).
    pub keep_progress: bool,
    /// Diagnostic: use no frame counter, so steps are unverified.
    pub blind: bool,
}

impl Default for PlayerStart {
    fn default() -> Self {
        Self {
            saves: SaveChoice::PlayersCopies,
            keep_progress: false,
            blind: false,
        }
    }
}

/// Keeps one save the session played on, through an existing verified
/// save mechanism, and says what it did.
pub type KeepProgress = Box<dyn FnMut(&super::Progress) -> Result<String, String> + Send>;

pub struct StandaloneRun<E: StandaloneEmulator>
where
    E::Backend: WorkSession,
{
    /// The player chose to keep the session's progress: used at close.
    keeper: Option<KeepProgress>,
    session: StandaloneSession<E>,
    regions: Vec<Region>,
    search: Search,
    started: Reply,
    workshop: Workshop,
}

fn closing(closed: &super::Closed) -> Reply {
    let (text, state) = match &closed.scratch {
        Discard::Removed { .. } => (
            "Closed. The session's own folder was removed.".to_string(),
            "removed",
        ),
        Discard::Kept { folder, reason } => (
            format!(
                "Closed. The session's folder was kept at {} ({reason}).",
                folder.display()
            ),
            "kept",
        ),
        other => (
            format!("Closed. The session's folder could not be removed cleanly ({other:?})."),
            "partial",
        ),
    };
    Reply {
        text,
        // `scratch_removed` is what Blue reads (as for a RetroArch run).
        json: json!({
            "event": "closed",
            "scratch": state,
            "scratch_removed": state == "removed",
            "forced": closed.forced,
        }),
    }
}

impl<E: StandaloneEmulator> StandaloneRun<E>
where
    E::Backend: WorkSession,
{
    pub fn start(emulator: E, args: StandaloneArgs) -> Result<Self, StartFailure> {
        let fail = |reason: String, closing: Option<Reply>| StartFailure {
            reason,
            closing,
            diagnostics: None,
            kept_log: None,
        };
        let mut session = StandaloneSession::start(
            emulator,
            &args.scratch_parent,
            &args.content,
            args.saves,
            &args.environment,
            args.waits,
        )
        .map_err(|why| fail(why, None))?;
        let regions = match apply_profile(args.profile, session.backend()) {
            Ok(regions) => regions,
            Err(why) => {
                let closed = session.close();
                return Err(fail(why, Some(closing(&closed))));
            }
        };
        let report = match session.backend().probe() {
            Ok(report) => report,
            Err(e) => {
                let closed = session.close();
                return Err(fail(
                    format!("the emulator did not describe the running game ({e:?})"),
                    Some(closing(&closed)),
                ));
            }
        };
        let count = session.backend().frame_count().ok().flatten();
        let mut started = describe(
            args.profile,
            &regions,
            &report,
            frames_reply(count, None, args.blind),
        );
        let search = Search::new(args.profile, report.identity.clone(), args.blind);
        let session_id = session
            .folder()
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        // A disc game's key for saved cheats is its own identity (serial
        // and executable), read from the game file within a small budget.
        let workshop = Workshop::start(
            session.backend(),
            args.profile.id,
            session_id,
            args.content.clone(),
            args.kept_logs,
            args.store_root,
        );
        started.text = format!("{}\n{}", started.text, workshop.availability_line());
        let start_notes = session.emulator().start_notes();
        if !start_notes.is_empty() {
            started.text = format!("{}\n{}", started.text, start_notes.join("\n"));
            if let Some(map) = started.json.as_object_mut() {
                map.insert("notes".into(), json!(start_notes));
            }
        }
        if let Some(map) = started.json.as_object_mut() {
            map.insert("writing".into(), workshop.availability());
            map.insert(
                "held_still_by".into(),
                json!(if session.backend().holds_still_by_capture() {
                    "capture"
                } else {
                    "pause"
                }),
            );
        }
        Ok(Self {
            keeper: None,
            session,
            regions,
            search,
            started,
            workshop,
        })
    }

    /// The player's explicit choice to keep this session's progress: at
    /// close, after the emulator has stopped, every save it played on goes
    /// to `keeper`; if any cannot be kept, the session folder is kept too.
    pub fn keep_progress_at_close(&mut self, keeper: KeepProgress) {
        self.keeper = Some(keeper);
    }

    /// Adds a line the player reads when the session has started.
    pub fn note(&mut self, text: &str) {
        self.started.text = format!("{}\n{text}", self.started.text);
    }

    pub fn session(&mut self) -> &mut StandaloneSession<E> {
        &mut self.session
    }

    /// Where saved cheats live by default.
    pub fn default_store() -> Result<PathBuf, String> {
        CheatStore::default_root()
    }
}

impl<E: StandaloneEmulator> LaneSession for StandaloneRun<E>
where
    E::Backend: WorkSession,
{
    fn started(&self) -> Reply {
        self.started.clone()
    }

    fn owned_paths(&self) -> Vec<PathBuf> {
        vec![Path::to_path_buf(self.session.folder())]
    }

    fn run(&mut self, cmd: &Command) -> Result<Reply, String> {
        if Workshop::is_workshop(cmd) {
            return self.workshop.run(self.session.backend(), cmd);
        }
        let mut backend = ProfiledBackend::new(self.session.backend(), &self.regions);
        self.search.run(&mut backend, cmd)
    }

    fn child_exited(&mut self) -> bool {
        self.session.child_exited()
    }

    fn close(mut self) -> Reply {
        // Stop holding first; nothing is written back (as a RetroArch run).
        let restored = self.workshop.release_at_close(self.session.backend());
        let mut kept = Vec::new();
        let closed = match self.keeper.take() {
            Some(mut keep) => self
                .session
                .close_keeping(&mut |progress| keep(progress).map(|said| kept.push(said))),
            None => self.session.close(),
        };
        let mut reply = closing(&closed);
        if !closed.notes.is_empty() {
            reply.text = format!("{} {}", closed.notes.join(" "), reply.text);
            if let Some(map) = reply.json.as_object_mut() {
                map.insert("notes".into(), json!(closed.notes));
            }
        }
        if !kept.is_empty() {
            reply.text = format!("{} {}", kept.join(" "), reply.text);
            if let Some(map) = reply.json.as_object_mut() {
                map.insert("kept".into(), json!(kept));
            }
        }
        if let Some(r) = restored {
            reply.text = format!("{r} {}", reply.text);
            if let Some(map) = reply.json.as_object_mut() {
                map.insert("restored".into(), json!(r));
            }
        }
        reply
    }

    fn tick_due(&self) -> Option<Duration> {
        self.workshop.tick_due()
    }

    fn tick(&mut self) -> Option<Reply> {
        self.workshop.tick(self.session.backend())
    }
}
