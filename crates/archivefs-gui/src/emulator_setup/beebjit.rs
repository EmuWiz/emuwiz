//! Read-only BBC Micro readiness for beebjit: one disc, one installation.
//! The disc is read on a worker thread; launch repeats every check.
use archivefs_core::launch::{
    self, CanonicalIdentityStatus, LaunchContentRef, LaunchPlan, beebjit,
};
use eframe::egui;

use super::unverified_media::{SystemBasis, folder_hint_caution, warning_text_with_header};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::{Duration, Instant},
};

const CHECKING: &str = "Checking this BBC Micro disc…";
/// Typing lists longer than this help nobody.
const MAX_COMMANDS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Checked {
    sha256: String,
    title: String,
    /// Empty when the disc starts itself.
    commands: Vec<String>,
}

#[derive(Clone, Default)]
pub(crate) struct Snapshot {
    path: Option<PathBuf>,
    disc: Option<Checked>,
    installed: bool,
    /// Why the BBC Micro is trusted as the machine; kept apart from identity.
    basis: Option<SystemBasis>,
    /// Why Play is not offered.
    problem: Option<String>,
}

impl Snapshot {
    fn pending(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            problem: Some(CHECKING.into()),
            ..Default::default()
        }
    }

    pub(crate) fn launch_request(&self) -> Option<crate::launch_readiness_page::beebjit::Request> {
        if self.problem.is_some() || !self.installed {
            return None;
        }
        Some(crate::launch_readiness_page::beebjit::Request::new(
            self.path.clone()?,
            self.disc.as_ref()?.sha256.clone(),
            self.is_verified(),
        ))
    }

    /// A catalogue match, as opposed to the person's choice of machine.
    pub(crate) fn is_verified(&self) -> bool {
        self.basis == Some(SystemBasis::Verified)
    }

    /// What is, and is not, known about the machine and the game.
    pub(crate) fn identity_warning(&self) -> Option<String> {
        let basis = self.basis?;
        let caution = self
            .path
            .as_deref()
            .filter(|_| basis == SystemBasis::Trial)
            .and_then(|path| folder_hint_caution(path, beebjit::PLATFORM_ID))
            .unwrap_or_default();
        Some(warning_text_with_header(beebjit::PLATFORM_ID, basis, false) + &caution)
    }

    /// Still reading: neither ready nor refused.
    pub(crate) fn is_checking(&self) -> bool {
        self.problem.as_deref() == Some(CHECKING)
    }

    pub(crate) fn reason(&self) -> String {
        if let Some(problem) = &self.problem {
            return problem.clone();
        }
        match self.manual_start() {
            Some(how) => format!("Ready in beebjit, but this disc does not start by itself. {how}"),
            None => "Ready: beebjit starts this disc by itself on a BBC Model B. Your game file is never written.".into(),
        }
    }

    /// What to type, for a disc that does not start itself.
    pub(crate) fn manual_start(&self) -> Option<String> {
        let commands = &self.disc.as_ref()?.commands;
        (!commands.is_empty()).then(|| {
            format!(
                "When the BBC prompt (>) appears, type one of these and press Return: {}. The keys are in BBC positions: Shift+2 types \" and Shift+' types *.",
                commands.join("  ·  ")
            )
        })
    }

    pub(crate) fn plan(&self) -> LaunchPlan {
        let identity = match &self.disc {
            Some(disc) => CanonicalIdentityStatus::Resolved(launch::ResolvedIdentity {
                platform_id: beebjit::PLATFORM_ID.into(),
                game_key: format!("media-sha256:{}", disc.sha256),
            }),
            None => CanonicalIdentityStatus::Unknown,
        };
        let content = LaunchContentRef {
            kind: Some(launch::LaunchContentKind::Unknown),
            container: Some(launch::LaunchContainerKind::PlainFile),
            resolved_path: self.path.clone(),
            requires_mount: false,
            provenance: "Acorn DFS disc; the structure alone does not identify a game".into(),
        };
        let inputs: Vec<_> = self
            .installed
            .then(|| launch::StandaloneProfileInput {
                adapter_id: beebjit::ADAPTER_ID,
                profile_id: beebjit::ADAPTER_ID.into(),
                profile_path: None,
                eligible: true,
                firmware: launch::FirmwareReadiness::PresentUnverified,
            })
            .into_iter()
            .collect();
        let env = archivefs_core::emulator_environment::retroarch::RetroArchEnvironmentReport {
            format_version: 2,
            profiles: vec![],
            diagnostics: vec![],
        };
        let mut plan = launch::build_launch_plan(&identity, &content, &inputs, &env, &[]);
        let ready = self.launch_request().is_some();
        for candidate in &mut plan.candidates {
            if ready {
                if let Some(warning) = self.identity_warning() {
                    candidate.warnings.push(launch::LaunchWarning::new(
                        launch::LaunchWarningKind::IdentityUnverified,
                        warning,
                    ));
                }
                if let Some(how) = self.manual_start() {
                    candidate.warnings.push(launch::LaunchWarning::new(
                        launch::LaunchWarningKind::IdentityUnverified,
                        format!("This disc does not start by itself. {how}"),
                    ));
                }
                if candidate.readiness == launch::LaunchReadiness::Ready {
                    candidate.readiness = launch::LaunchReadiness::ReadyWithWarnings;
                }
            } else {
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

    pub(crate) fn details(&self) -> Vec<String> {
        let mut details = Vec::new();
        if let Some(disc) = &self.disc {
            if !disc.title.is_empty() {
                details.push(format!("Disc title: {}", disc.title));
            }
            details.push("Machine: BBC Model B with 16K sideways RAM.".into());
            details.push("Saving to disc works: it goes onto a private copy of this disc that EmuWiz keeps between plays.".into());
        }
        details
    }

    pub(crate) fn show(&self, ui: &mut egui::Ui) {
        crate::ui::components::card(ui, |ui| {
            ui.strong("BBC Micro / beebjit");
            ui.label(self.reason());
            if self.launch_request().is_some()
                && let Some(warning) = self.identity_warning()
            {
                ui.label(warning);
            }
            for detail in self.details() {
                ui.label(detail);
            }
        });
    }
}

/// Whether a try as `system` could start `path` here: an installed beebjit and
/// a disc it reads. Asked while drawing, so the installation is kept briefly.
pub(crate) fn has_route(path: &std::path::Path, system: &str) -> bool {
    system == beebjit::PLATFORM_ID
        && beebjit::is_candidate_path(path)
        && what_is_missing().is_none()
}

/// What has to be installed before any BBC Micro disc can start, with where
/// it comes from and where it goes. `None` when beebjit is ready.
pub(crate) fn what_is_missing() -> Option<String> {
    static MISSING: Mutex<Option<(Instant, Option<String>)>> = Mutex::new(None);
    let mut known = MISSING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, answer)) = known.as_ref()
        && at.elapsed() < Duration::from_secs(5)
    {
        return answer.clone();
    }
    let answer = beebjit::discover().err().map(|error| error.explanation());
    *known = Some((Instant::now(), answer.clone()));
    answer
}

fn gather(
    path: PathBuf,
    installation: Result<beebjit::Installation, beebjit::InstallationError>,
) -> Snapshot {
    let mut snapshot = Snapshot {
        path: Some(path.clone()),
        ..Default::default()
    };
    match beebjit::read_disc(&path) {
        Ok(disc) => {
            snapshot.disc = Some(Checked {
                commands: disc
                    .manual_commands()
                    .into_iter()
                    .take(MAX_COMMANDS)
                    .collect(),
                sha256: disc.sha256,
                title: disc.title,
            });
        }
        Err(error) => snapshot.problem = Some(error),
    }
    match installation {
        Ok(_) => snapshot.installed = true,
        Err(error) => {
            snapshot.problem.get_or_insert(error.explanation());
        }
    }
    snapshot
}

#[derive(Default)]
pub(crate) struct Controller {
    path: Option<PathBuf>,
    pending: Option<(PathBuf, Receiver<Snapshot>)>,
    current: Snapshot,
    checked: Option<Instant>,
    repaint: Option<egui::Context>,
}

impl Controller {
    pub(crate) fn set_repaint_context(&mut self, ctx: &egui::Context) {
        self.repaint = Some(ctx.clone());
    }

    pub(crate) fn snapshot(
        state: &Arc<Mutex<Self>>,
        path: PathBuf,
        basis: SystemBasis,
    ) -> Snapshot {
        let Ok(mut state) = state.lock() else {
            return Snapshot {
                path: Some(path),
                problem: Some("The BBC Micro check is unavailable; restart EmuWiz.".into()),
                ..Default::default()
            };
        };
        if state.path.as_ref() != Some(&path) {
            state.path = Some(path.clone());
            state.current = Snapshot::pending(path.clone());
            state.checked = None;
        }
        if let Some((job, rx)) = state.pending.take() {
            match rx.try_recv() {
                Ok(value) if job == path => {
                    state.current = value;
                    state.checked = Some(Instant::now());
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => state.pending = Some((job, rx)),
                Err(TryRecvError::Disconnected) => {
                    state.current.problem =
                        Some("The BBC Micro check stopped; re-check this game.".into());
                    state.checked = Some(Instant::now());
                }
            }
        }
        // The reader is counted against the storage's budget, and is not
        // started while the storage is not answering.
        if state.pending.is_none()
            && state
                .checked
                .is_none_or(|at| at.elapsed() > Duration::from_secs(5))
            && let Some(permit) = crate::storage_gate::permit(&path)
        {
            let (tx, rx) = mpsc::channel();
            state.pending = Some((path.clone(), rx));
            let repaint = state.repaint.clone();
            std::thread::spawn(move || {
                let _permit = permit;
                let _ = tx.send(gather(path, beebjit::discover()));
                if let Some(ctx) = repaint {
                    crate::emulator_setup::answers::arrived(&ctx);
                    ctx.request_repaint();
                }
            });
        }
        Snapshot {
            basis: Some(basis),
            ..state.current.clone()
        }
    }
}

#[cfg(test)]
mod tests;
