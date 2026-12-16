//! Daedalus: evidence-driven diagnosis of emulator launch problems.
//!
//! The launch subsystem already decides, before Play, whether a game *can*
//! be launched ([`crate::launch::readiness`]). Nothing explained what
//! happened *after* a launch went wrong: the exit status and the first part
//! of stderr were shown as text and the cause was guessed from rendered
//! error strings. Daedalus fills that gap without replacing any of it.
//!
//! # Contract
//!
//! - **Evidence first.** Every conclusion names the observations that
//!   support it ([`evidence::EvidenceId`]) and what limits confidence in it.
//!   A conclusion without supporting evidence cannot be constructed.
//! - **Unknown stays unknown.** A failure no rule can explain is reported as
//!   unexplained, with the evidence areas that were missing. No rule guesses
//!   a cause from a generic error message.
//! - **Text is data.** Emulator logs, stderr and anything a game or third
//!   party can influence are matched against fixed signatures and otherwise
//!   only displayed, sanitised and bounded. They are never interpreted as
//!   instructions, and on their own they never raise a cause above
//!   [`rules::Confidence::Possible`]. An error a program states outright is
//!   restated as a reported symptom: established as a report (marked
//!   `reported`), never as a cause.
//! - **Supplied is not observed.** What whoever asked for a diagnosis states
//!   about a launch (how it ended, what it ran in) is a premise. Nothing
//!   that rests on it alone is more than possible, and the report says who
//!   stated it.
//! - **Outcome and explanation are separate.** What happened to the launch
//!   ([`rules::LaunchOutcome`]) is reported apart from why
//!   ([`rules::Verdict`]): a launch that did not fail can still have a
//!   serious problem.
//! - **Deterministic.** The same evidence and rule set always produce the
//!   same report. Rules are versioned; a report records the digest of the
//!   rule set that produced it.
//! - **Read-only.** Nothing in this module writes a file, changes a setting
//!   or starts a process. A diagnosis is advice: it grants no permission and
//!   bypasses no existing safety check.
//!
//! # Layout
//!
//! - [`evidence`]: the evidence model and its coverage report.
//! - [`collect`]: assembles evidence from what a finished launch left behind.
//! - [`text`]: bounded, sanitised handling of untrusted text.
//! - [`signatures`]: fixed log signatures and the scanner that applies them.
//! - [`process`]: evidence from a finished process.
//! - [`redact`]: removes the private details it recognises before a report is
//!   shown or exported. Best effort, and described as such.
//! - [`render`]: a report as plain text.
//! - [`history`]: the private, bounded record of failed launches. Structured
//!   summaries only; no emulator output.
//! - [`export`]: detailed diagnostics as text, for a person who asks.
//! - [`saves`]: whether a save write was seen to fail, and which kinds of
//!   save were being watched at all.
//! - [`notice`]: what an interface shows about a finished launch, as plain
//!   values: a prominent failure or save warning, or one quiet line.
//! - [`session`]: one call for a launch that has just finished: diagnose,
//!   assess saves, record when it is one to keep.
//! - [`retroarch`]: RetroArch log signatures and settings evidence.
//! - [`limitations`]: the built-in table of known compatibility limits.
//! - [`rules`]: the versioned rule set and the diagnostic engine.

pub mod collect;
pub mod evidence;
pub mod export;
pub mod history;
pub mod limitations;
pub mod notice;
pub mod process;
pub mod redact;
pub mod redact_ai;
pub mod render;
pub mod retroarch;
pub mod rules;
pub mod saves;
pub mod session;
pub mod signatures;
pub mod text;

#[cfg(test)]
mod test_fixtures;

pub use evidence::{
    AreaCoverage, Evidence, EvidenceArea, EvidenceId, EvidenceSet, EvidenceState, Fact,
    FingerprintCheck, SourceFingerprint, Trust,
};
pub use rules::{
    Confidence, Diagnosis, DiagnosisCategory, DiagnosisReport, LaunchOutcome, Verdict, diagnose,
    rule_set,
};
