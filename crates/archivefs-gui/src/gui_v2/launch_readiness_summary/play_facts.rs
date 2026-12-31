//! Four separate answers about one game, which "ready" used to run together:
//! is an emulator there, is the game's identity verified, may Play be pressed,
//! and has it been seen to play. None is ever inferred from another.
//!
//! They are worked out from the finished summary each time, never stored:
//! later steps still correct the summary, and a kept answer would go stale.

use super::diagnosis::{Attempt, Cause, StartFailure};
use super::{
    GameReadinessSummary, IdentitySummary, ReadinessFreshness, ReadinessPresentationState as State,
};
use archivefs_core::launch::stop_cause::StopCause;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum EmulatorFact {
    Installed,
    /// Found, but not usable as it is set up.
    NeedsSetup,
    NotFound,
    NotKnown,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IdentityFact {
    /// Matched trusted identification data.
    Verified,
    /// Read from the game's own data; no catalogue has confirmed it.
    ReadFromGame,
    NotVerified,
    Checking,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ReadyFact {
    /// Every check before starting passed. It does not say the game plays.
    Ready,
    NotReady,
    Checking,
}

/// EmuWiz keeps no record that a game was seen working, so there is no such
/// answer here: an emulator that opened is not a game that played.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PlayedFact {
    NotTested,
    /// The emulator ran at the last try and closed at once or with an error.
    LastTryStopped,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PlayFacts {
    pub(crate) emulator: EmulatorFact,
    pub(crate) identity: IdentityFact,
    pub(crate) ready: ReadyFact,
    pub(crate) played: PlayedFact,
}

impl PlayFacts {
    pub(crate) fn of(summary: &GameReadinessSummary) -> Self {
        let stopped = match &summary.attempt {
            Some(Attempt::CouldNotStart {
                cause: StartFailure::Stopped(stop),
                ..
            }) => Some(*stop),
            _ => None,
        };
        let found = |cause| {
            summary
                .findings
                .iter()
                .any(|finding| finding.cause == cause)
        };
        let checking =
            summary.status == State::Checking || summary.freshness == ReadinessFreshness::Stale;
        let emulator =
            if stopped == Some(StopCause::EmulatorMissing) || found(Cause::EmulatorMissing) {
                EmulatorFact::NotFound
            } else if stopped == Some(StopCause::EmulatorSettings)
                || found(Cause::EmulatorSetupIncomplete)
            {
                EmulatorFact::NeedsSetup
            } else if summary.status == State::NeedsEmulator
                || checking
                || summary
                    .emulator
                    .as_ref()
                    // With nothing installed the plan holds a placeholder.
                    .is_none_or(|emulator| emulator.name.eq_ignore_ascii_case("none"))
            {
                EmulatorFact::NotKnown
            } else {
                EmulatorFact::Installed
            };
        let identity = if stopped == Some(StopCause::IdentityChanged) {
            IdentityFact::NotVerified
        } else {
            match summary.identity {
                IdentitySummary::Verified | IdentitySummary::CatalogueVerified => {
                    IdentityFact::Verified
                }
                IdentitySummary::StrongLocal => IdentityFact::ReadFromGame,
                IdentitySummary::VerificationPending => IdentityFact::Checking,
                IdentitySummary::NeedsReview if checking => IdentityFact::Checking,
                IdentitySummary::NeedsReview
                | IdentitySummary::LaunchableWithWarning
                | IdentitySummary::VerificationNotConfirmed
                | IdentitySummary::RecheckNeeded
                | IdentitySummary::Mismatch => IdentityFact::NotVerified,
            }
        };
        let ready = if checking {
            ReadyFact::Checking
        } else if summary
            .attempt
            .as_ref()
            .is_some_and(|attempt| attempt.never_started())
            || !matches!(summary.status, State::Ready | State::ReadyWithWarnings)
        {
            ReadyFact::NotReady
        } else {
            ReadyFact::Ready
        };
        let played = match &summary.attempt {
            Some(
                Attempt::EndedQuickly { .. }
                | Attempt::CouldNotStart {
                    cause: StartFailure::EmulatorStopped,
                    ..
                },
            ) => PlayedFact::LastTryStopped,
            _ => PlayedFact::NotTested,
        };
        Self {
            emulator,
            identity,
            ready,
            played,
        }
    }

    pub(crate) fn lines(self) -> [(&'static str, &'static str); 4] {
        [
            (
                "Emulator",
                match self.emulator {
                    EmulatorFact::Installed => "Installed",
                    EmulatorFact::NeedsSetup => "Found, but needs setting up",
                    EmulatorFact::NotFound => "Not found",
                    EmulatorFact::NotKnown => "Not known yet",
                },
            ),
            (
                "Game identity",
                match self.identity {
                    IdentityFact::Verified => "Verified",
                    IdentityFact::ReadFromGame => "Read from the game itself, not verified",
                    IdentityFact::NotVerified => "Not verified",
                    IdentityFact::Checking => "Checking",
                },
            ),
            (
                "Ready to start",
                match self.ready {
                    ReadyFact::Ready => "Yes, the checks before starting passed",
                    ReadyFact::NotReady => "No",
                    ReadyFact::Checking => "Checking",
                },
            ),
            (
                "Seen playing",
                match self.played {
                    PlayedFact::NotTested => "Not tested yet",
                    PlayedFact::LastTryStopped => "The emulator stopped at the last try",
                },
            ),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::super::{EmulatorSummary, not_started_summary};
    use super::*;

    fn ready() -> GameReadinessSummary {
        GameReadinessSummary {
            status: State::Ready,
            identity: IdentitySummary::Verified,
            emulator: Some(EmulatorSummary {
                name: "DuckStation".into(),
                profile: "default".into(),
            }),
            ..not_started_summary()
        }
    }

    #[test]
    fn installed_verified_and_ready_never_adds_up_to_seen_playing() {
        assert_eq!(
            PlayFacts::of(&ready()),
            PlayFacts {
                emulator: EmulatorFact::Installed,
                identity: IdentityFact::Verified,
                ready: ReadyFact::Ready,
                played: PlayedFact::NotTested,
            }
        );
    }

    #[test]
    fn a_refused_identity_leaves_the_emulator_installed() {
        let mut summary = ready();
        summary.attempt = Some(Attempt::CouldNotStart {
            cause: StartFailure::Stopped(StopCause::IdentityChanged),
            reason: String::new(),
            technical: String::new(),
        });
        let facts = PlayFacts::of(&summary);
        assert_eq!(facts.emulator, EmulatorFact::Installed);
        assert_eq!(facts.identity, IdentityFact::NotVerified);
        assert_eq!(facts.ready, ReadyFact::NotReady);
    }

    #[test]
    fn nothing_is_claimed_while_checking_and_local_identity_is_not_verified() {
        let facts = PlayFacts::of(&not_started_summary());
        assert_eq!(facts.emulator, EmulatorFact::NotKnown);
        assert_eq!(facts.identity, IdentityFact::Checking);
        assert_eq!(facts.ready, ReadyFact::Checking);
        let mut local = ready();
        local.identity = IdentitySummary::StrongLocal;
        assert_eq!(PlayFacts::of(&local).identity, IdentityFact::ReadFromGame);
        local.attempt = Some(Attempt::EndedQuickly { seconds: 2 });
        assert_eq!(PlayFacts::of(&local).played, PlayedFact::LastTryStopped);
    }
}
