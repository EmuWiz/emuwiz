//! Identify Unknown Games, slice 1: a read-only inventory of games EmuWiz
//! cannot yet name, and an opt-in batch lookup on Hasheous whose answers are
//! shown as proposals only.
//!
//! Everything is reused from Game Details' "Check Hasheous"
//! ([`super::hasheous_check`]): which games can be looked up and why not
//! ([`hasheous_check::availability`]), the saved-or-worked-out SHA-1 with its
//! file-identity, trusted-root and ZIP rules ([`hasheous_check::work_out_sha1`]),
//! the privacy-tested request and the answer summary. Only SHA-1 values
//! leave the machine.
//!
//! For a loose NES ROM whose iNES / NES 2.0 header validates structurally
//! (core [`archivefs_core::dat::header_match::hash_nes_payload`]: magic, no
//! competing signature, declared sizes equal to the file), a second lookup
//! sends the SHA-1 of its PRG + CHR data alone, after the whole-file lookup.
//! Which hash matched is recorded with every answer; nothing is stripped on a
//! guess, and a payload match is never DAT verification.
//!
//! Requests go one at a time, at most one per [`MIN_REQUEST_INTERVAL`]; a
//! repeated SHA-1 is answered from this session's cache; a rate limit,
//! time-out or other provider failure stops the batch so no further hashes
//! are sent. Results stay in memory. Nothing here writes the database, moves
//! or changes files, touches launch settings or downloads anything.
use super::hasheous_check::{self, Availability, Lookup, Refusal, Roots, ScannedFile, summarise};
use super::library::{Game, UNKNOWN_PLATFORM};
use crate::selected_evidence_page::HasheousCheckOutcome;
use archivefs_core::dat::header_match::{
    HeaderHashOutcome, NesHeaderRevision, NesPayloadLayout, extension_fits_kind, hash_nes_payload,
};
use archivefs_core::header_normalization::HeaderNormalizationKind;
use archivefs_core::identity_source::hashing::FileFingerprint;
use archivefs_core::platform_evidence_fusion::evidence_lineage::{ClaimType, IdentityScope};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod page;
pub(super) use page::InventoryCache;
#[cfg(test)]
mod tests;

/// The most games one batch looks up.
pub(super) const BATCH_CAP: usize = 100;
/// The batch sizes a person can choose. The default is [`BATCH_CAP`]; the
/// one-request-per-interval pace and the stop on a provider refusal apply to
/// every size.
pub(super) const BATCH_SIZES: [usize; 6] = [10, 25, 50, 100, 250, 500];
/// At most one Hasheous request per interval, one request at a time.
pub(super) const MIN_REQUEST_INTERVAL: Duration = Duration::from_secs(1);

/// Why a game is in the inventory. One kind per game. Missing ROM
/// verification never makes a title, system or cover "unknown".
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(super) enum Kind {
    /// No known system, or the game's own system's catalogue was checked and
    /// lists nothing for it: genuinely unidentified.
    Unidentified,
    /// The saved identity evidence conflicts (two incompatible conclusions).
    SystemConflict,
    /// A known system and a title, but the ROM identity was never verified
    /// and nothing says it is wrong.
    UnverifiedIdentity,
    /// Verified, but no saved descriptive metadata (ScreenScraper). Cover
    /// artwork is a separate index and is not checked here.
    MissingMetadata,
    /// Not verified, and its content cannot be read for a lookup here.
    Unreadable,
}

impl Kind {
    pub(super) const ALL: [Self; 5] = [
        Self::Unidentified,
        Self::SystemConflict,
        Self::UnverifiedIdentity,
        Self::MissingMetadata,
        Self::Unreadable,
    ];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Unidentified => "Unknown title or system",
            Self::SystemConflict => "Conflicting system identification",
            Self::UnverifiedIdentity => "Known title and system, identity not verified",
            Self::MissingMetadata => "Verified, metadata missing (covers not checked here)",
            Self::Unreadable => "Unreadable or unsupported content",
        }
    }
}

/// Which games one batch looks up. Genuinely unidentified games come first;
/// checking the wider unverified library is a separate, optional choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Scope {
    Unidentified,
    Unverified,
}

impl Scope {
    fn includes(self, kind: Kind) -> bool {
        match self {
            Self::Unidentified => matches!(kind, Kind::Unidentified | Kind::SystemConflict),
            Self::Unverified => kind == Kind::UnverifiedIdentity,
        }
    }
}

pub(super) const ZIP_UNKNOWN_SYSTEM: &str = "A ZIP is read only for a known cartridge system, and this game's system is unknown, so nothing is read or sent.";
pub(super) const METADATA_ONLY: &str =
    "Already identified; only descriptive metadata is missing, so it is not looked up.";

/// One inventory entry, with what a lookup would use.
#[derive(Clone, Debug)]
pub(super) struct Row {
    pub archive_id: i64,
    pub title: String,
    pub platform: String,
    pub kind: Kind,
    /// The SHA-1 basis, exactly as Game Details' check would use it.
    pub basis: Availability,
    /// Set for a loose `.nes`-type file the Library scanned: the file whose
    /// payload-only SHA-1 is also looked up when its header validates.
    pub nes_file: Option<ScannedFile>,
    /// Why this row is not looked up, when it is not.
    pub skip: Option<&'static str>,
    /// Where the Library's system came from (scan, manual choice, ...).
    pub platform_source: Option<String>,
}

fn verified(game: &Game) -> bool {
    game.identified || game.dat_exact.is_some()
}

/// The same "Mismatch" rule the Library's identity line uses.
fn conflicting(game: &Game) -> bool {
    use archivefs_core::launch::{
        CanonicalIdentityStatus, EvidenceFreshness, canonical_identity_for_saved_report,
    };
    !game.inspection_incomplete
        && game.archive.identity_report.as_ref().is_some_and(|report| {
            matches!(
                canonical_identity_for_saved_report(report, EvidenceFreshness::Current).0,
                CanonicalIdentityStatus::Conflicting
            )
        })
}

pub(super) fn classify(game: &Game, basis: &Availability) -> Option<Kind> {
    if verified(game) {
        return game
            .screenscraper
            .is_none()
            .then_some(Kind::MissingMetadata);
    }
    if unreadable_reason(game, basis).is_some() {
        return Some(Kind::Unreadable);
    }
    if conflicting(game) {
        return Some(Kind::SystemConflict);
    }
    let catalogue_lists_nothing = !game.dat_proof_invalidated
        && game.dat_state == Some(archivefs_core::LibraryDatState::NoMatch);
    if game.platform == UNKNOWN_PLATFORM || catalogue_lists_nothing {
        return Some(Kind::Unidentified);
    }
    Some(Kind::UnverifiedIdentity)
}

fn unreadable_reason(game: &Game, basis: &Availability) -> Option<&'static str> {
    match basis {
        Availability::Unavailable(reason) => Some(reason),
        Availability::HashOnClick(ScannedFile {
            zip_platform: Some(platform),
            ..
        }) => {
            if game.platform == UNKNOWN_PLATFORM {
                Some(ZIP_UNKNOWN_SYSTEM)
            } else {
                hasheous_check::zip_refusal(platform)
            }
        }
        _ => None,
    }
}

/// A loose file the Library scanned whose extension is an NES one. The
/// header itself is checked only when the lookup runs.
fn nes_file(game: &Game) -> Option<ScannedFile> {
    let path = &game.archive.absolute_path;
    // Only an iNES-style `.nes` file carries the header read here: a ZIP,
    // or a Famicom Disk System image (also an NES extension), does not.
    let ines_file = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("nes"));
    if !ines_file || !extension_fits_kind(path, HeaderNormalizationKind::INes16) || game.attention {
        return None;
    }
    Some(ScannedFile {
        path: path.clone(),
        size_bytes: game.archive.size_bytes?,
        modified_unix_seconds: game.archive.modified_time_unix_seconds,
        zip_platform: None,
    })
}

/// Every game EmuWiz cannot yet fully name, in Library order.
pub(super) fn inventory(games: &[Game]) -> Vec<Row> {
    games
        .iter()
        .filter_map(|game| {
            let basis = hasheous_check::availability(game);
            let kind = classify(game, &basis)?;
            let skip = if kind == Kind::MissingMetadata {
                Some(METADATA_ONLY)
            } else {
                unreadable_reason(game, &basis)
            };
            Some(Row {
                archive_id: game.archive.id,
                title: game.title.clone(),
                platform: game.platform.clone(),
                kind,
                nes_file: nes_file(game),
                basis,
                skip,
                platform_source: game.archive.platform_source.clone(),
            })
        })
        .collect()
}

pub(super) fn counts(rows: &[Row]) -> BTreeMap<Kind, usize> {
    let mut counts = BTreeMap::new();
    for row in rows {
        *counts.entry(row.kind).or_insert(0) += 1;
    }
    counts
}

/// The rows one batch looks up: eligible only, at most `cap`, taken in turn
/// from each system (titles in order within one) so a capped batch covers
/// every system rather than the first one alone.
pub(super) fn batch(rows: &[Row], scope: Scope, cap: usize) -> Vec<Row> {
    let mut by_platform: BTreeMap<&str, Vec<&Row>> = BTreeMap::new();
    for row in rows
        .iter()
        .filter(|row| scope.includes(row.kind) && row.skip.is_none())
    {
        by_platform.entry(&row.platform).or_default().push(row);
    }
    for list in by_platform.values_mut() {
        list.sort_by(|a, b| a.title.cmp(&b.title).then(a.archive_id.cmp(&b.archive_id)));
    }
    let mut queues: Vec<std::collections::VecDeque<&Row>> =
        by_platform.into_values().map(Into::into).collect();
    let mut out = Vec::new();
    while out.len() < cap && queues.iter().any(|queue| !queue.is_empty()) {
        for queue in &mut queues {
            if out.len() == cap {
                break;
            }
            if let Some(row) = queue.pop_front() {
                out.push(row.clone());
            }
        }
    }
    out
}

/// Which bytes a submitted SHA-1 describes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum HashBasis {
    /// The SHA-1 EmuWiz saved from this game's current catalogue check.
    Saved,
    /// The whole file as stored, worked out for this batch.
    WholeFile,
    /// The one ROM inside a ZIP, as stored.
    ZipMember(String),
    /// A loose NES ROM's PRG + CHR data, after a validated header (and
    /// declared trainer) was left out.
    NesPayload {
        revision: NesHeaderRevision,
        trainer: bool,
    },
}

impl HashBasis {
    pub(super) fn label(&self) -> String {
        match self {
            Self::Saved => "saved whole-file SHA-1".to_string(),
            Self::WholeFile => "whole-file SHA-1".to_string(),
            Self::ZipMember(member) => {
                format!("SHA-1 of {} in the ZIP", hasheous_check::clean(member))
            }
            Self::NesPayload { revision, trainer } => format!(
                "SHA-1 of the ROM data without its {} header{}",
                match revision {
                    NesHeaderRevision::INes => "iNES",
                    NesHeaderRevision::Nes20 => "NES 2.0",
                },
                if *trainer { " and trainer" } else { "" }
            ),
        }
    }

    fn is_payload(&self) -> bool {
        matches!(self, Self::NesPayload { .. })
    }
}

/// One request (or cache answer) for one game.
#[derive(Clone, Debug)]
pub(super) struct Answer {
    pub basis: HashBasis,
    pub sha1: String,
    pub outcome: HasheousCheckOutcome,
    pub cached: bool,
}

/// One catalogue entry Hasheous named, with the hash that found it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Candidate {
    pub title: String,
    pub source: String,
    pub platform: Option<String>,
    pub basis: HashBasis,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    /// Every named entry agrees on one title and at most one system, and
    /// that system agrees with the Library's or cannot be compared (see
    /// [`ItemResult::system`]).
    Matched,
    /// Every named entry agrees, but on a system the Library's recorded
    /// system contradicts. Review only; never applied as a reassignment.
    SystemDisagrees,
    /// Hasheous named no entry for any submitted hash.
    Unmatched,
    /// Named entries disagree on the title or system.
    Ambiguous,
    /// Not sent: cancelled, or stopped after a provider refusal.
    Skipped(String),
    /// The file could not be read, or Hasheous could not answer.
    Failed(String),
}

impl Outcome {
    pub(super) fn label(&self) -> &'static str {
        match self {
            Self::Matched => "Matched",
            Self::SystemDisagrees => "System disagrees",
            Self::Unmatched => "Unmatched",
            Self::Ambiguous => "Ambiguous",
            Self::Skipped(_) => "Skipped",
            Self::Failed(_) => "Failed",
        }
    }
}

/// What a match suggests. A proposal only: nothing is applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Proposal {
    pub title: String,
    pub platform: Option<String>,
    pub sources: Vec<String>,
    pub matched_by: Vec<HashBasis>,
}

#[derive(Clone, Debug)]
pub(super) struct ItemResult {
    pub archive_id: i64,
    pub title: String,
    pub platform: String,
    pub kind: Kind,
    pub answers: Vec<Answer>,
    pub candidates: Vec<Candidate>,
    pub outcome: Outcome,
    pub proposal: Option<Proposal>,
    /// Why the NES payload lookup was not made, for an NES-type file.
    pub nes_note: Option<String>,
    /// True when only the payload hash found a match.
    pub recovered_by_payload: bool,
    /// How the proposal's system compares with the Library's, for a match.
    pub system: Option<SystemCheck>,
    /// Where the Library's system came from, when recorded.
    pub platform_source: Option<String>,
}

/// The proposal's system against the Library's recorded system, both as
/// canonical platform identities (never display strings).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum SystemCheck {
    /// The same canonical system, or one core lists as equivalent.
    Agrees { system: &'static str },
    /// Two different canonical systems.
    Disagrees {
        library: &'static str,
        hasheous: &'static str,
    },
    /// No comparison is possible; says which side is missing.
    CannotCompare(&'static str),
}

pub(super) const NO_LIBRARY_SYSTEM: &str = "the Library records no system for this game";
pub(super) const LIBRARY_SYSTEM_UNRECOGNISED: &str =
    "the Library's system is not one EmuWiz recognises";
pub(super) const NO_HASHEOUS_SYSTEM: &str = "Hasheous named no system";
pub(super) const HASHEOUS_SYSTEM_UNRECOGNISED: &str =
    "Hasheous's system name is not one EmuWiz recognises";

/// A canonical platform identity for a name: an exact id, a known alias, or
/// exactly one platform's own display name (case aside). Never a guess.
pub(super) fn canonical_system(name: &str) -> Option<&'static str> {
    let name = name.trim();
    if let Some(id) = archivefs_core::canonical_platform_for_alias(name) {
        return Some(id);
    }
    let mut named = archivefs_core::platform::PLATFORMS
        .iter()
        .filter(|platform| platform.display_name.eq_ignore_ascii_case(name));
    let first = named.next()?;
    named.next().is_none().then_some(first.id)
}

pub(super) fn check_system(library: &str, hasheous: Option<&str>) -> SystemCheck {
    if library == UNKNOWN_PLATFORM || library.trim().is_empty() {
        return SystemCheck::CannotCompare(NO_LIBRARY_SYSTEM);
    }
    let Some(library) = canonical_system(library) else {
        return SystemCheck::CannotCompare(LIBRARY_SYSTEM_UNRECOGNISED);
    };
    let Some(hasheous) = hasheous else {
        return SystemCheck::CannotCompare(NO_HASHEOUS_SYSTEM);
    };
    let Some(hasheous) = canonical_system(hasheous) else {
        return SystemCheck::CannotCompare(HASHEOUS_SYSTEM_UNRECOGNISED);
    };
    if library == hasheous
        || archivefs_core::platform::equivalent_platform_ids(library).contains(&hasheous)
    {
        SystemCheck::Agrees { system: library }
    } else {
        SystemCheck::Disagrees { library, hasheous }
    }
}

impl SystemCheck {
    pub(super) fn label(&self) -> String {
        use archivefs_core::platform::display_name_for;
        match self {
            Self::Agrees { system } => {
                format!(
                    "Hasheous agrees with the Library's system ({})",
                    display_name_for(system)
                )
            }
            Self::Disagrees { library, hasheous } => format!(
                "Hasheous says {}, but the Library records {}. Review only; the system is not changed.",
                display_name_for(hasheous),
                display_name_for(library)
            ),
            Self::CannotCompare(why) => format!("System not compared: {why}"),
        }
    }
}

/// Comparison key for a title: the name before any "(...)" / "[...]" tag,
/// letters and digits only, so catalogue naming styles agree.
fn title_key(title: &str) -> String {
    let base = title
        .split(['(', '['])
        .next()
        .unwrap_or(title)
        .to_lowercase();
    base.chars().filter(|c| c.is_alphanumeric()).collect()
}

fn candidates(answer: &Answer) -> Vec<Candidate> {
    let HasheousCheckOutcome::Found(observations) = &answer.outcome else {
        return Vec::new();
    };
    let platforms: BTreeSet<String> = observations
        .iter()
        .filter(|o| {
            o.claim == ClaimType::PlatformCandidate
                && o.identity_scope == IdentityScope::PlatformIdentity
        })
        .filter_map(|o| o.platform_candidate.as_deref().map(hasheous_check::clean))
        .collect();
    // One platform for the answer, when it names exactly one.
    let platform = (platforms.len() == 1)
        .then(|| platforms.iter().next().cloned())
        .flatten();
    let mut out: Vec<Candidate> = summarise(observations)
        .matches
        .into_iter()
        .filter_map(|found| {
            Some(Candidate {
                title: found.title?,
                source: found.source,
                platform: platform.clone(),
                basis: answer.basis.clone(),
            })
        })
        .collect();
    if platforms.len() > 1 {
        // Disagreeing systems in one answer: keep each as its own candidate.
        for other in platforms {
            if let Some(first) = out.first().cloned() {
                out.push(Candidate {
                    platform: Some(other),
                    ..first
                });
            }
        }
    }
    out
}

fn failure(outcome: &HasheousCheckOutcome) -> Option<String> {
    match outcome {
        HasheousCheckOutcome::Found(_) | HasheousCheckOutcome::NoMatch => None,
        other => Some(hasheous_check::status_line(other)),
    }
}

/// Settles one game's outcome from its answers.
pub(super) fn decide(answers: &[Answer]) -> (Vec<Candidate>, Outcome, Option<Proposal>, bool) {
    let found: Vec<Candidate> = answers.iter().flat_map(candidates).collect();
    if found.is_empty() {
        if let Some(reason) = answers.iter().find_map(|answer| failure(&answer.outcome)) {
            return (found, Outcome::Failed(reason), None, false);
        }
        return (found, Outcome::Unmatched, None, false);
    }
    let titles: BTreeSet<String> = found.iter().map(|c| title_key(&c.title)).collect();
    let platforms: BTreeSet<&str> = found.iter().filter_map(|c| c.platform.as_deref()).collect();
    if titles.len() > 1 || platforms.len() > 1 {
        return (found, Outcome::Ambiguous, None, false);
    }
    let mut sources: Vec<String> = found.iter().map(|c| c.source.clone()).collect();
    sources.sort();
    sources.dedup();
    let mut matched_by: Vec<HashBasis> = Vec::new();
    for candidate in &found {
        if !matched_by.contains(&candidate.basis) {
            matched_by.push(candidate.basis.clone());
        }
    }
    let recovered = matched_by.iter().all(HashBasis::is_payload);
    let proposal = Proposal {
        title: found[0].title.clone(),
        platform: platforms.into_iter().next().map(str::to_string),
        sources,
        matched_by,
    };
    (found, Outcome::Matched, Some(proposal), recovered)
}

/// Answers kept for this session, by SHA-1. Only a definite answer (found or
/// no match) is kept; a failure is asked again next time.
pub(super) type Cache = Arc<Mutex<HashMap<String, HasheousCheckOutcome>>>;

/// Hasheous's name for one game, as a labelled suggestion for Rename and other
/// consumers. Only a settled match (every named entry agrees on one title and
/// the Library's system) yields one; it is never a verified catalogue name and
/// never applied without the person choosing it.
#[allow(dead_code)] // Used through State::suggestion_for and by tests.
pub(super) fn hasheous_suggestion_for(
    results: &[ItemResult],
    archive_id: i64,
) -> Option<archivefs_core::dat::current_dat_identity::CandidateName> {
    let result = results.iter().find(|r| r.archive_id == archive_id)?;
    if result.outcome != Outcome::Matched {
        return None;
    }
    let proposal = result.proposal.as_ref()?;
    let mut suggestion =
        archivefs_core::dat::current_dat_identity::CandidateName::hasheous_suggestion(
            proposal.title.clone(),
        );
    // Hash evidence and the name it points to are different things: the hash
    // matched a record, and the title is that record's metadata, relayed by
    // Hasheous. Both are said, and neither is EmuWiz's own verification.
    let hashes: Vec<String> = proposal.matched_by.iter().map(HashBasis::label).collect();
    suggestion.source_label = format!(
        "Hasheous suggestion (matched on {}; title relayed from {}; not verified)",
        hashes.join(" and "),
        proposal.sources.join(", ")
    );
    Some(suggestion)
}

/// What one batch needs; tests pass fakes and a zero interval.
#[derive(Clone)]
pub(super) struct Deps {
    pub lookup: Lookup,
    pub roots: Roots,
    pub cache: Cache,
    pub interval: Duration,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Totals {
    pub requests: usize,
    pub cache_hits: usize,
    /// Why the batch stopped sending, when it did.
    pub stopped: Option<String>,
    /// Hasheous's Retry-After, when it rate limited the batch and said so.
    pub retry_after_secs: Option<u64>,
}

/// One batch, run in order on the calling thread. Calls `report` once per
/// row, in order, and returns the request totals.
pub(super) fn run_batch(
    rows: &[Row],
    deps: &Deps,
    cancel: &AtomicBool,
    report: &mut dyn FnMut(ItemResult),
) -> Totals {
    let mut runner = Runner {
        deps,
        cancel,
        last_request: None,
        totals: Totals::default(),
    };
    for row in rows {
        let result = runner.one(row);
        report(result);
    }
    runner.totals
}

struct Runner<'a> {
    deps: &'a Deps,
    cancel: &'a AtomicBool,
    last_request: Option<Instant>,
    totals: Totals,
}

impl Runner<'_> {
    fn one(&mut self, row: &Row) -> ItemResult {
        let mut result = ItemResult {
            archive_id: row.archive_id,
            title: row.title.clone(),
            platform: row.platform.clone(),
            kind: row.kind,
            answers: Vec::new(),
            candidates: Vec::new(),
            outcome: Outcome::Unmatched,
            proposal: None,
            nes_note: None,
            recovered_by_payload: false,
            system: None,
            platform_source: row.platform_source.clone(),
        };
        if let Some(reason) = self.not_sending() {
            result.outcome = Outcome::Skipped(reason);
            return result;
        }

        let worked = match hasheous_check::work_out_sha1(
            &row.basis,
            &*self.deps.roots,
            self.cancel,
            &|_| {},
        ) {
            Ok(worked) => worked,
            Err(Refusal::Cancelled) => {
                result.outcome = Outcome::Skipped(CANCELLED.to_string());
                return result;
            }
            Err(Refusal::Reason(reason)) => {
                result.outcome = Outcome::Failed(reason);
                return result;
            }
        };
        let basis = match (&row.basis, worked.member) {
            (Availability::Saved { .. }, _) => HashBasis::Saved,
            (_, Some(member)) => HashBasis::ZipMember(member),
            (_, None) => HashBasis::WholeFile,
        };
        result.answers.extend(self.ask(basis, worked.sha1));
        // The payload lookup comes second, and only while sending is allowed.
        if let Some(file) = &row.nes_file
            && self.not_sending().is_none()
        {
            match nes_payload_sha1(file, &(self.deps.roots)(), self.cancel) {
                Ok((sha1, layout)) => {
                    let basis = HashBasis::NesPayload {
                        revision: layout.revision,
                        trainer: layout.trainer_bytes > 0,
                    };
                    // Asked by the header-free bytes on purpose, and said so.
                    match archivefs_core::content_checksum::ContentSha1::header_free_payload(&sha1)
                    {
                        Ok(content) => result.answers.extend(self.ask(basis, content)),
                        Err(_) => {
                            result.nes_note =
                                Some("The payload could not be fingerprinted.".to_string())
                        }
                    }
                }
                Err(note) => result.nes_note = Some(note),
            }
        }
        if result.answers.is_empty() && self.cancel.load(Ordering::SeqCst) {
            result.outcome = Outcome::Skipped(CANCELLED.to_string());
            return result;
        }
        let (candidates, outcome, proposal, recovered) = decide(&result.answers);
        result.candidates = candidates;
        result.outcome = outcome;
        result.recovered_by_payload = recovered;
        if let Some(proposal) = &proposal {
            let system = check_system(&row.platform, proposal.platform.as_deref());
            if matches!(system, SystemCheck::Disagrees { .. }) {
                result.outcome = Outcome::SystemDisagrees;
            }
            result.system = Some(system);
        }
        result.proposal = proposal;
        result
    }

    fn not_sending(&self) -> Option<String> {
        if self.cancel.load(Ordering::SeqCst) {
            return Some(CANCELLED.to_string());
        }
        self.totals
            .stopped
            .as_ref()
            .map(|why| format!("Not sent: the batch stopped after {why}"))
    }

    /// The cached answer, or one paced request. A failure stops the batch.
    fn ask(
        &mut self,
        basis: HashBasis,
        content: archivefs_core::content_checksum::ContentSha1,
    ) -> Option<Answer> {
        let sha1 = content.as_str().to_string();
        let cached = self
            .deps
            .cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&sha1)
            .cloned();
        if let Some(outcome) = cached {
            self.totals.cache_hits += 1;
            return Some(Answer {
                basis,
                sha1,
                outcome,
                cached: true,
            });
        }
        if let Some(last) = self.last_request {
            let wait = self.deps.interval.saturating_sub(last.elapsed());
            if !wait.is_zero() {
                std::thread::sleep(wait);
            }
        }
        // Cancel may have been pressed while waiting: send nothing more.
        if self.cancel.load(Ordering::SeqCst) {
            return None;
        }
        self.last_request = Some(Instant::now());
        self.totals.requests += 1;
        let outcome = (self.deps.lookup)(&content);
        match &outcome {
            HasheousCheckOutcome::Found(_) | HasheousCheckOutcome::NoMatch => {
                self.deps
                    .cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(sha1.clone(), outcome.clone());
            }
            other => {
                if let HasheousCheckOutcome::RateLimited(seconds) = other {
                    self.totals.retry_after_secs = *seconds;
                }
                self.totals.stopped = Some(
                    hasheous_check::status_line(other)
                        .trim_end_matches('.')
                        .to_lowercase(),
                );
            }
        }
        Some(Answer {
            basis,
            sha1,
            outcome,
            cached: false,
        })
    }
}

pub(super) const CANCELLED: &str = "Cancelled before it was looked up";

/// The payload-only SHA-1 of the exact file the Library scanned, or why none
/// was made.
fn nes_payload_sha1(
    file: &ScannedFile,
    roots: &archivefs_core::safe_read::TrustedRoots,
    cancel: &AtomicBool,
) -> Result<(String, NesPayloadLayout), String> {
    let seen = FileFingerprint::observe(&file.path)
        .filter(|seen| file.matches(seen))
        .ok_or_else(|| hasheous_check::CHANGED_SINCE_SCAN.to_string())?;
    match hash_nes_payload(&file.path, roots, cancel, &seen) {
        (HeaderHashOutcome::Hashed(found), Some(layout)) => Ok((found.headerless_sha1, layout)),
        (HeaderHashOutcome::Rejected(rejection), _) => {
            Err(format!("No header-free lookup: {}.", rejection.detail()))
        }
        _ => Err("No header-free lookup: the file could not be read safely.".to_string()),
    }
}

/// Per-system tallies for a finished batch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct SystemTally {
    pub looked_up: usize,
    /// Matches whose system agrees with the Library's.
    pub matched: usize,
    /// Matches whose system could not be compared.
    pub matched_not_compared: usize,
    pub system_disagrees: usize,
    pub unmatched: usize,
    pub ambiguous: usize,
    pub skipped: usize,
    pub failed: usize,
    pub recovered_by_payload: usize,
    pub payload_lookups: usize,
}

impl SystemTally {
    /// Unmatched as a share of games that got a definite answer.
    pub(super) fn unmatched_percent(&self) -> Option<u32> {
        let answered = self.matched
            + self.matched_not_compared
            + self.system_disagrees
            + self.unmatched
            + self.ambiguous;
        (answered > 0).then(|| ((self.unmatched * 100) as f64 / answered as f64).round() as u32)
    }
}

pub(super) fn tally(results: &[ItemResult]) -> BTreeMap<String, SystemTally> {
    let mut out: BTreeMap<String, SystemTally> = BTreeMap::new();
    for result in results {
        let entry = out.entry(result.platform.clone()).or_default();
        entry.looked_up += 1;
        match result.outcome {
            Outcome::Matched => match result.system {
                Some(SystemCheck::Agrees { .. }) => entry.matched += 1,
                _ => entry.matched_not_compared += 1,
            },
            Outcome::SystemDisagrees => entry.system_disagrees += 1,
            Outcome::Unmatched => entry.unmatched += 1,
            Outcome::Ambiguous => entry.ambiguous += 1,
            Outcome::Skipped(_) => entry.skipped += 1,
            Outcome::Failed(_) => entry.failed += 1,
        }
        if result.recovered_by_payload {
            entry.recovered_by_payload += 1;
        }
        if result
            .answers
            .iter()
            .any(|answer| answer.basis.is_payload())
        {
            entry.payload_lookups += 1;
        }
    }
    out
}

/// One background batch and what it has reported so far.
pub(super) struct Run {
    pub total: usize,
    pub results: Vec<ItemResult>,
    pub totals: Option<Totals>,
    receiver: Option<Receiver<Message>>,
    cancel: Arc<AtomicBool>,
}

enum Message {
    Item(Box<ItemResult>),
    Finished(Totals),
}

/// The page's state for this session. Nothing is persisted.
pub(super) struct State {
    deps: Deps,
    pub run: Option<Run>,
    /// The person must tick this before a batch can start.
    pub consent: bool,
    pub scope: Scope,
    /// How many games one batch looks up; the person's choice among
    /// [`BATCH_SIZES`].
    pub batch_size: usize,
    /// When Hasheous said to wait (Retry-After), until which time no new
    /// batch starts.
    wait_until: Option<Instant>,
    /// Games a batch already settled this session; the next batch moves on to
    /// the games after them. A failed or skipped game is asked again.
    looked_up: BTreeSet<i64>,
    /// Settled results of earlier batches, kept so Rename can still read
    /// their suggestions after a later batch replaces `run`.
    earlier: Vec<ItemResult>,
}

impl Default for State {
    fn default() -> Self {
        Self::with(Deps {
            lookup: hasheous_check::live_lookup(),
            roots: hasheous_check::configured_roots(),
            cache: Cache::default(),
            interval: MIN_REQUEST_INTERVAL,
        })
    }
}

impl State {
    pub(super) fn with(deps: Deps) -> Self {
        Self {
            deps,
            run: None,
            consent: false,
            scope: Scope::Unidentified,
            batch_size: BATCH_CAP,
            wait_until: None,
            looked_up: BTreeSet::new(),
            earlier: Vec::new(),
        }
    }

    /// Seconds left of a wait Hasheous asked for, so a new batch is not
    /// started before then.
    pub(super) fn waiting_secs(&self) -> Option<u64> {
        let left = self.wait_until?.checked_duration_since(Instant::now())?;
        Some(left.as_secs().max(1))
    }

    /// This session's Hasheous suggestion for `archive_id`, if its lookup
    /// settled on a match. Consumed by Rename's candidate names.
    #[allow(dead_code)] // Rename's candidate names (MERCURY) consume this.
    pub(super) fn suggestion_for(
        &self,
        archive_id: i64,
    ) -> Option<archivefs_core::dat::current_dat_identity::CandidateName> {
        let current = self
            .run
            .as_ref()
            .and_then(|run| hasheous_suggestion_for(&run.results, archive_id));
        current.or_else(|| hasheous_suggestion_for(&self.earlier, archive_id))
    }

    pub(super) fn running(&self) -> bool {
        self.run.as_ref().is_some_and(|run| run.receiver.is_some())
    }

    /// Starts one batch over `rows` (already capped) off the UI thread.
    pub(super) fn start(&mut self, rows: Vec<Row>, context: Option<eframe::egui::Context>) {
        if self.running() || rows.is_empty() || !self.consent || self.waiting_secs().is_some() {
            return;
        }
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let deps = self.deps.clone();
        let flag = Arc::clone(&cancel);
        let total = rows.len();
        std::thread::spawn(move || {
            let repaint = || {
                if let Some(context) = &context {
                    context.request_repaint();
                }
            };
            let totals = run_batch(&rows, &deps, &flag, &mut |item| {
                let _ = sender.send(Message::Item(Box::new(item)));
                repaint();
            });
            let _ = sender.send(Message::Finished(totals));
            repaint();
        });
        self.run = Some(Run {
            total,
            results: Vec::new(),
            totals: None,
            receiver: Some(receiver),
            cancel,
        });
    }

    /// Records the finished run's settled answers (found, no match,
    /// ambiguous, system disagreement) in the session, so the next batch
    /// moves on to other games and these suggestions stay readable after a
    /// later batch replaces the run. Failed and skipped games are not
    /// recorded: they are asked again.
    fn record_settled(&mut self) {
        let Some(run) = &self.run else {
            return;
        };
        for item in &run.results {
            if matches!(item.outcome, Outcome::Failed(_) | Outcome::Skipped(_)) {
                continue;
            }
            self.looked_up.insert(item.archive_id);
            self.earlier.retain(|old| old.archive_id != item.archive_id);
            self.earlier.push(item.clone());
        }
    }

    /// The rows not yet settled by an earlier batch this session.
    pub(super) fn unsettled(&self, rows: &[Row]) -> Vec<Row> {
        rows.iter()
            .filter(|row| !self.looked_up.contains(&row.archive_id))
            .cloned()
            .collect()
    }

    pub(super) fn cancel(&mut self) {
        if let Some(run) = &self.run {
            run.cancel.store(true, Ordering::SeqCst);
        }
    }

    pub(super) fn poll(&mut self) {
        let Some(run) = &mut self.run else {
            return;
        };
        let Some(receiver) = &run.receiver else {
            return;
        };
        let mut finished = false;
        loop {
            match receiver.try_recv() {
                Ok(Message::Item(item)) => run.results.push(*item),
                Ok(Message::Finished(totals)) => {
                    finished = true;
                    if let Some(seconds) = totals.retry_after_secs {
                        self.wait_until = Some(Instant::now() + Duration::from_secs(seconds));
                    }
                    run.totals = Some(totals);
                    run.receiver = None;
                    break;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    run.totals.get_or_insert_with(|| Totals {
                        stopped: Some("the lookup stopped unexpectedly".to_string()),
                        ..Totals::default()
                    });
                    run.receiver = None;
                    break;
                }
            }
        }
        if finished {
            self.record_settled();
        }
    }
}

/// Plain attribution for one candidate.
pub(super) fn attribution(candidate: &Candidate) -> String {
    format!(
        "{} — reported by Hasheous from {}{}, found by {}",
        candidate.title,
        candidate.source,
        candidate
            .platform
            .as_deref()
            .map(|platform| format!(" ({platform})"))
            .unwrap_or_default(),
        candidate.basis.label()
    )
}
