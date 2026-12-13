//! Readiness of Java phone games (FreeJ2ME-Plus) and Palm OS programs
//! (PumpkinOS). The game file and the installation are read on a worker
//! thread; launch repeats every check.
use archivefs_core::launch::{
    self, CanonicalIdentityStatus, LaunchContentRef, LaunchPlan,
    pocket::{self, PocketGame, PocketSystem},
};
use eframe::egui;
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

const CHECKING: &str = "Checking this game…";
const RECHECK: Duration = Duration::from_secs(10);

#[derive(Clone)]
pub(crate) struct Snapshot {
    system: PocketSystem,
    path: PathBuf,
    game: Option<PocketGame>,
    /// Why Play is not offered.
    problem: Option<String>,
    /// The problem is the emulator (or Java), not the game.
    emulator_missing: bool,
    screen_height: Option<u32>,
}

impl Snapshot {
    fn with_problem(system: PocketSystem, path: PathBuf, problem: &str) -> Self {
        Self {
            system,
            path,
            game: None,
            problem: Some(problem.into()),
            emulator_missing: false,
            screen_height: None,
        }
    }

    pub(crate) fn system(&self) -> PocketSystem {
        self.system
    }

    pub(crate) fn launch_request(&self) -> Option<crate::launch_readiness_page::pocket::Request> {
        if self.problem.is_some() {
            return None;
        }
        Some(crate::launch_readiness_page::pocket::Request::new(
            self.system,
            self.path.clone(),
            self.game.as_ref()?.sha256.clone(),
            self.screen_height,
        ))
    }

    /// Still reading: neither ready nor refused.
    pub(crate) fn is_checking(&self) -> bool {
        self.problem.as_deref() == Some(CHECKING)
    }

    pub(crate) fn emulator_missing(&self) -> bool {
        self.emulator_missing
    }

    pub(crate) fn reason(&self) -> String {
        match (&self.problem, &self.game) {
            (Some(problem), _) => problem.clone(),
            (None, Some(game)) => format!(
                "Ready: \"{}\" starts in {}. Your game file is never written.",
                game.title,
                self.system.emulator()
            ),
            (None, None) => CHECKING.into(),
        }
    }

    pub(crate) fn details(&self) -> Vec<String> {
        self.game
            .as_ref()
            .map(|game| game.details.clone())
            .unwrap_or_default()
    }

    pub(crate) fn plan(&self) -> LaunchPlan {
        let identity = match &self.game {
            Some(game) => CanonicalIdentityStatus::Resolved(launch::ResolvedIdentity {
                platform_id: self.system.platform_id().into(),
                game_key: format!("media-sha256:{}", game.sha256),
            }),
            None => CanonicalIdentityStatus::Unknown,
        };
        let content = LaunchContentRef {
            kind: Some(launch::LaunchContentKind::Unknown),
            container: Some(launch::LaunchContainerKind::PlainFile),
            resolved_path: Some(self.path.clone()),
            requires_mount: false,
            provenance: "the system and the title are named inside the game file".into(),
        };
        let inputs: Vec<_> = (!self.emulator_missing)
            .then(|| launch::StandaloneProfileInput {
                adapter_id: self.system.adapter_id(),
                profile_id: self.system.adapter_id().into(),
                profile_path: None,
                eligible: true,
                firmware: launch::FirmwareReadiness::NotRequired,
            })
            .into_iter()
            .collect();
        let env = archivefs_core::emulator_environment::retroarch::RetroArchEnvironmentReport {
            format_version: 2,
            profiles: vec![],
            diagnostics: vec![],
        };
        let mut plan = launch::build_launch_plan(&identity, &content, &inputs, &env, &[]);
        if self.launch_request().is_none() {
            for candidate in &mut plan.candidates {
                candidate.blockers.insert(
                    0,
                    launch::LaunchBlocker::new(
                        launch::LaunchBlockerKind::CandidateBlocked,
                        self.reason(),
                    ),
                );
                candidate.readiness = launch::LaunchReadiness::Blocked;
            }
        }
        let count = |wanted| {
            plan.candidates
                .iter()
                .filter(|c| c.readiness == wanted)
                .count()
        };
        plan.summary = launch::LaunchPlanSummary {
            candidates: plan.candidates.len(),
            ready: count(launch::LaunchReadiness::Ready),
            ready_with_warnings: count(launch::LaunchReadiness::ReadyWithWarnings),
            blocked: count(launch::LaunchReadiness::Blocked),
        };
        plan
    }

    pub(crate) fn show(&self, ui: &mut egui::Ui) {
        crate::ui::components::card(ui, |ui| {
            ui.strong(format!(
                "{} / {}",
                archivefs_core::platform::display_name_for(self.system.platform_id()),
                self.system.emulator()
            ));
            ui.label(self.reason());
            if self.emulator_missing {
                ui.hyperlink_to(
                    format!("Download page of {}", self.system.emulator()),
                    self.system.download_page(),
                );
            }
            for detail in self.details() {
                ui.label(detail);
            }
        });
    }
}

fn gather(system: PocketSystem, path: PathBuf) -> Snapshot {
    let missing = pocket::missing_emulator(system);
    let (game, refused) = match pocket::check_game(&path, system) {
        Ok(game) => (Some(game), None),
        Err(error) => (None, Some(error)),
    };
    Snapshot {
        system,
        path,
        game,
        // A file that is no game stays one whatever is installed.
        emulator_missing: refused.is_none() && missing.is_some(),
        problem: refused.or(missing),
        screen_height: None,
    }
}

#[derive(Default)]
pub(crate) struct Controller {
    selected: Option<(PocketSystem, PathBuf)>,
    pending: Option<((PocketSystem, PathBuf), Receiver<Snapshot>)>,
    current: Option<Snapshot>,
    checked: Option<Instant>,
    repaint: Option<egui::Context>,
    /// Height of the screen in pixels, to choose the game's window size.
    screen_height: Option<u32>,
}

impl Controller {
    pub(crate) fn set_repaint_context(&mut self, ctx: &egui::Context) {
        self.repaint = Some(ctx.clone());
        self.screen_height = ctx.input(|input| {
            let size = input.viewport().monitor_size?;
            Some((size.y * input.pixels_per_point) as u32)
        });
    }

    pub(crate) fn snapshot(
        state: &Arc<Mutex<Self>>,
        system: PocketSystem,
        path: PathBuf,
    ) -> Snapshot {
        let Ok(mut state) = state.lock() else {
            return Snapshot::with_problem(
                system,
                path,
                "The check of this game is unavailable; restart EmuWiz.",
            );
        };
        let wanted = (system, path);
        if state.selected.as_ref() != Some(&wanted) {
            state.selected = Some(wanted.clone());
            state.current = None;
            state.checked = None;
        }
        if let Some((job, rx)) = state.pending.take() {
            match rx.try_recv() {
                Ok(value) if job == wanted => {
                    state.current = Some(value);
                    state.checked = Some(Instant::now());
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => state.pending = Some((job, rx)),
                Err(TryRecvError::Disconnected) if job == wanted => {
                    state.current = Some(Snapshot::with_problem(
                        system,
                        wanted.1.clone(),
                        "The check stopped; re-check this game.",
                    ));
                    state.checked = Some(Instant::now());
                }
                Err(TryRecvError::Disconnected) => {}
            }
        }
        // The reader is counted against the storage's budget, and is not
        // started while the storage is not answering.
        if state.pending.is_none()
            && state.checked.is_none_or(|at| at.elapsed() > RECHECK)
            && let Some(permit) = crate::storage_gate::permit(&wanted.1)
        {
            let (tx, rx) = mpsc::channel();
            state.pending = Some((wanted.clone(), rx));
            let repaint = state.repaint.clone();
            let path = wanted.1.clone();
            std::thread::spawn(move || {
                let _permit = permit;
                let _ = tx.send(gather(system, path));
                if let Some(ctx) = repaint {
                    crate::emulator_setup::answers::arrived(&ctx);
                    ctx.request_repaint();
                }
            });
        }
        Snapshot {
            screen_height: state.screen_height,
            ..state
                .current
                .clone()
                .unwrap_or_else(|| Snapshot::with_problem(system, wanted.1, CHECKING))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ready() -> Snapshot {
        Snapshot {
            system: PocketSystem::Phone,
            path: "/games/Snake.jar".into(),
            game: Some(PocketGame {
                title: "Snake".into(),
                details: vec!["Made by: Example".into()],
                sha256: "a".repeat(64),
            }),
            problem: None,
            emulator_missing: false,
            screen_height: None,
        }
    }

    #[test]
    fn a_phone_game_with_its_emulator_gets_play() {
        let snapshot = ready();
        assert!(snapshot.launch_request().is_some());
        assert!(snapshot.reason().contains("Snake"));
        let plan = snapshot.plan();
        assert_eq!(plan.summary.candidates, 1);
        assert_eq!(plan.summary.blocked, 0);
    }

    #[test]
    fn a_missing_emulator_blocks_play_and_keeps_its_own_words() {
        let snapshot = Snapshot {
            problem: Some("Java is not installed".into()),
            emulator_missing: true,
            ..ready()
        };
        assert!(snapshot.launch_request().is_none());
        assert_eq!(snapshot.reason(), "Java is not installed");
        assert_eq!(snapshot.plan().summary.ready, 0);
    }

    #[test]
    fn a_file_that_is_no_game_is_not_blamed_on_the_emulator() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("library.jar");
        std::fs::write(&path, b"not a jar").unwrap();
        let snapshot = gather(PocketSystem::Phone, path);
        assert!(!snapshot.emulator_missing());
        assert!(snapshot.launch_request().is_none());
        assert!(snapshot.reason().contains("JAR"), "{}", snapshot.reason());
    }
}
