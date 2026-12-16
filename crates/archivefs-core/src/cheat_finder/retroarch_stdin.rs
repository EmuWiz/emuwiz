//! Read-only Cheat Finder backend over RetroArch's stdin command channel.
//!
//! Tier A (transport and process control). Pieces:
//! - [`protocol`]: strict parsing of RetroArch 1.21.0's reply formats.
//! - [`link`]: the request/reply channel; stdout is drained continuously.
//! - [`backend`]: the [`MemoryBackend`](archivefs_memscan::MemoryBackend) implementation:
//!   discovery, exact-length reads, pause, counted and checked frame steps.
//! - [`child`]: the finder's own RetroArch child and its local safe stop
//!   (QUIT, then one SIGTERM to this child only; see there for the one case,
//!   a sandbox launcher, where the kernel then SIGKILLs RetroArch).
//! - [`bus`]: the session's own private D-Bus session bus (`dbus-daemon`).
//! - [`registrations`]: RetroArch's log, read live (Stage A).
//! - [`session`]: scratch config, exact environment, start and stop.
//!
//! No UDP or network port is used; no memory is written; no save state is
//! saved or loaded.

pub mod backend;
mod banks;
pub mod build_check;
pub mod bus;
pub mod child;
pub mod flatpak;
pub mod link;
pub mod live;
pub mod profiles;
pub mod protocol;
pub mod registrations;
pub mod session;

#[cfg(test)]
mod mock;
#[cfg(test)]
mod ram_tests;
#[cfg(test)]
mod tests;

pub use backend::{
    DiscoveryPlan, FrameWitness, InputPolling, MAX_REQUEST, RetroArchStdinBackend, StdinOptions,
    StepVerdict, TRUST_AFTER, UnverifiedReason, WitnessSearch, WitnessSource, WitnessState,
};
pub use child::{
    CLOSED_NOTICE, CRASH_SIGNALS, CRASHED_NOTICE, FORCE_CLOSED_NOTICE, FinderChild,
    NOT_CLOSED_NOTICE, QUIT_WAIT, STOPPED_UNEXPECTEDLY_NOTICE, SpawnError, StopOutcome, TERM_WAIT,
};
pub use session::{
    COPY_LIMIT, CoreInfo, CoreOption, FinderEnvironment, FinderLaunch, FinderSession,
    FinderStartError, FuseMachine, SEED_KEYS, SEED_LIMIT, SEED_PLAYER_KEYS, SEED_PLAYERS,
    SYSTEM_CORE_INFO_DIRS, SeedCheck, SeedFilter, SeedRead, SessionStop, allowlisted_seed,
    core_info_config, core_options_text, is_credential_key, is_seed_key, read_seed_once,
    resolve_core_info, resolve_core_info_in, seed_fingerprint,
};
