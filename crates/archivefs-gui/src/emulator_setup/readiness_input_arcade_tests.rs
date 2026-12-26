//! An arcade set folder through the real launch-input builder, with the
//! test's own stand-in program for MAME (nothing here starts a real MAME).
use super::*;
use archivefs_core::launch::{LaunchBlockerKind, LaunchTarget};
use std::time::{Duration, Instant};

pub(super) struct ArcadeFixture {
    pub(super) _directory: tempfile::TempDir,
    pub(super) set: PathBuf,
    evidence: selected_evidence_page::SelectedEvidenceState,
    pub(super) readiness: EmulatorReadinessState,
}

impl ArcadeFixture {
    /// A set folder `arcade/gam` and a MAME that is the script `mame_body`.
    pub(super) fn new(mame_body: &str) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let set = directory.path().join("arcade").join("gam");
        std::fs::create_dir_all(&set).unwrap();
        std::fs::write(set.join("gam.rom"), vec![7_u8; 64]).unwrap();
        let mame = directory.path().join("mame");
        crate::arcade_mame_probe::tests::write_script(&mame, &format!("#!/bin/sh\n{mame_body}\n"));
        let report = selected_evidence_page::gather_selected_evidence_fast(&set, None).unwrap();
        let mut readiness = EmulatorReadinessState::default();
        readiness.emulator_setup_overrides.set_executable_for_test(
            crate::emulator_setup_overrides::OverridableEmulator::Mame,
            mame,
        );
        Self {
            _directory: directory,
            set,
            evidence: selected_evidence_page::SelectedEvidenceState::Ready {
                generation: 1,
                report: Box::new(report),
                hasheous: selected_evidence_page::HasheousState::Idle,
            },
            readiness,
        }
    }

    /// The input as the Play press and the card build it: one try.
    pub(super) fn input_now(&self) -> launch_readiness_page::LaunchReadinessInput {
        let set = self.set.clone();
        let is_set = move |p: &Path| p == set;
        let set = self.set.clone();
        let hint = move |p: &Path| (p == set).then(|| "Arcade".to_string());
        ReadinessSources {
            readiness: &self.readiness,
            evidence: &self.evidence,
            focused: Some(&self.set),
            cheat_workflow: &None,
            database_snapshot: None,
            database_generation: 0,
            freshness_for: &|_, _| archivefs_core::launch::EvidenceFreshness::Current,
            member_path: &|_| None,
            is_scummvm_folder: &|_| false,
            loose_ref: &|_| Checked::Known(None),
            is_arcade_set_directory: &is_set,
            platform_hint: &hint,
            platform_source: &|_| None,
            verified_system: &|_| Checked::Known(None),
            verified_then_changed: &|_| Checked::Known(None),
            system_trial: &|_| None,
            remembered_system: &|_| None,
            system_unknown: &|_| false,
            firmware_use: crate::emulator_setup::firmware_answers::FirmwareUse::Fresh,
        }
        .build(None)
    }

    /// Asks again until the file's checks and MAME's check have answered.
    pub(super) fn input_when_answered(&self) -> launch_readiness_page::LaunchReadinessInput {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            crate::emulator_setup::media_checks::poll(&egui::Context::default());
            let input = self.input_now();
            if !matches!(
                input,
                launch_readiness_page::LaunchReadinessInput::EvidenceNotLoaded
            ) {
                return input;
            }
            assert!(Instant::now() < deadline, "no answer for the arcade set");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

/// The MAME candidate's blocker kinds in a plan, or None without a candidate.
pub(super) fn mame_blockers(
    input: &launch_readiness_page::LaunchReadinessInput,
) -> Option<Vec<LaunchBlockerKind>> {
    let launch_readiness_page::LaunchReadinessInput::Plan { plan, .. } = input else {
        return None;
    };
    plan.candidates
        .iter()
        .find(|candidate| {
            matches!(
                candidate.target,
                LaunchTarget::Standalone {
                    adapter_id: "mame",
                    ..
                }
            )
        })
        .map(|candidate| candidate.blockers.iter().map(|b| b.kind).collect())
}

/// A set the catalogue has no record of, whose MAME gives no answer: the MAME
/// route stays, and says MAME could not run. (It used to vanish, and the card
/// said "Emulator needed" for an emulator that was installed.)
#[test]
fn a_set_without_a_catalogue_record_keeps_its_mame_route_when_mame_gives_no_answer() {
    let fixture = ArcadeFixture::new("exit 3");
    let input = fixture.input_when_answered();
    let blockers = mame_blockers(&input);
    assert!(
        blockers
            .as_ref()
            .is_some_and(|kinds| kinds.contains(&LaunchBlockerKind::MameCouldNotRun)),
        "the MAME route was lost or not explained: {blockers:?}"
    );
}

/// A MAME that ends with an error (a missing library, exit 127) is "couldn't
/// start MAME", never "your MAME does not know this game".
#[test]
fn a_mame_that_ends_with_an_error_is_reported_as_one_that_could_not_start() {
    let fixture =
        ArcadeFixture::new("echo 'error while loading shared libraries: libSDL2.so' >&2\nexit 127");
    let input = fixture.input_when_answered();
    let blockers = mame_blockers(&input);
    assert!(
        blockers.as_ref().is_some_and(|kinds| {
            kinds.contains(&LaunchBlockerKind::MameCouldNotRun)
                && !kinds.contains(&LaunchBlockerKind::MameSetUnknown)
        }),
        "{blockers:?}"
    );
}
