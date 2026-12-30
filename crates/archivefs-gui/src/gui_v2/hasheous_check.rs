//! Game Details "Check Hasheous": one optional online lookup for the selected
//! game, started only by the person clicking the button.
//!
//! The request is the existing, privacy-tested
//! [`crate::selected_evidence_page::run_hasheous_check`]: only a SHA-1 leaves
//! the machine, never a path or file name. The SHA-1 is, in order:
//!
//! 1. the one EmuWiz saved from this game's own current catalogue check
//!    ([`Game::saved_hashes`], the same current-file rules as DAT evidence);
//! 2. otherwise, after the same click, the whole file's SHA-1 worked out on a
//!    worker by the verification engine's own reader
//!    ([`archivefs_core::identity_source::hashing::hash_file_reporting`]:
//!    trusted roots only, bounded, refuses a file that changes while read,
//!    cancellable). The file must still be the one the Library last scanned
//!    (size and modification time), and a container, compressed disc image
//!    or disc descriptor is refused: its own bytes are not what a catalogue
//!    lists, and no member or track hash is substituted.
//!
//! What Hasheous answers is a remote service saying that the hash appears in
//! another project's catalogue (No-Intro, Redump, ...). It is shown as such and
//! kept in memory for this session only, bound to the game and the exact file
//! it was worked out from. It never becomes DAT verification, never changes the
//! Library, the database, identity evidence or launch checks, and never
//! downloads anything. A worked-out SHA-1 is not saved either.
use super::library::Game;
use crate::selected_evidence_page::HasheousCheckOutcome;
use archivefs_core::content_checksum::ContentSha1;
use archivefs_core::identity_source::hashing::{FileFingerprint, HashRefusal, hash_file_reporting};
use archivefs_core::platform_evidence_fusion::evidence_lineage::{
    ClaimType, EvidenceObservation, IdentityScope, SourceFamily,
};
use archivefs_core::safe_read::TrustedRoots;
use eframe::egui;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};

#[cfg(test)]
mod tests;
mod zip_rom;

pub(super) const CHECK_LABEL: &str = "Check Hasheous";
/// The Identity line's shortcut to the "Look up online" section.
pub(super) const SHORTCUT_LABEL: &str = "Check Hasheous…";
pub(super) const SHORTCUT_HINT: &str =
    "Go to Look up online below. Nothing is read or sent until you press Check Hasheous there.";
pub(super) const CHECK_AGAIN_LABEL: &str = "Check Hasheous again";
pub(super) const CANCEL_LABEL: &str = "Cancel";
pub(super) const NOT_VERIFICATION: &str = "Hasheous is an online service. A match means it lists this hash in another project's catalogue; it is not checked against your catalogues and does not verify the game or change launch checks. Nothing is saved.";
pub(super) const HASH_FIRST: &str = "EmuWiz will first read this file on this computer to work out its SHA-1, then send only the SHA-1 to hasheous.org.";
/// What a ZIP result says about where its SHA-1 came from.
pub(super) fn zip_worked_out(member: &str) -> String {
    format!(
        "SHA-1 of {} inside this ZIP, as stored (no header removed), worked out just now. It is not saved.",
        clean(member)
    )
}

/// The one short line under the idle button; the full wording is on hover.
pub(super) const IDLE_HASH_FIRST: &str =
    "Optional: reads this file here, then sends only its SHA-1. Not verification.";
pub(super) const IDLE_SAVED: &str =
    "Optional: sends only this game's saved SHA-1. Not verification.";
pub(super) const SAVED_SHA1: &str = "Sends only this game's saved SHA-1 to hasheous.org.";
pub(super) const WORKED_OUT_HERE: &str =
    "SHA-1 worked out from this file just now. It is not saved.";
pub(super) const FILE_CHANGED: &str =
    "This game's saved hashes no longer match its file. Check this game again first.";
pub(super) const CHANGED_SINCE_SCAN: &str =
    "This file has changed since the Library last scanned it. Rescan it first; nothing was sent.";
pub(super) const UNAVAILABLE_FILE: &str =
    "The game file is missing or damaged, so it cannot be checked.";
pub(super) const INCOMPLETE_SCAN: &str =
    "The last scan could not finish reading this file. Rescan it first.";
pub(super) const NO_SCAN_SIZE: &str =
    "The Library has no recorded size for this file. Rescan it first.";
pub(super) const ARCHIVE: &str = "This archive type is not read here. Only a ZIP holding one cartridge ROM can be checked, and no other file's hash is substituted.";
pub(super) const COMPRESSED_DISC: &str =
    "This is a compressed disc image. Its own hash is not the disc's, so it is not sent.";
pub(super) const DESCRIPTOR: &str = "This file lists a disc's track files. Catalogues list the tracks, so this file's own hash is not sent.";
pub(super) const NOT_GAME_FILE: &str =
    "This file is not a game file type EmuWiz recognises, so it is not read or sent.";
pub(super) const NO_MATCH: &str =
    "No Hasheous entry matched the submitted SHA-1. This does not mean the game is unknown.";
/// Shown with a no-match: Hasheous's header convention is not established, so
/// a headered ROM may be listed only under its headerless hash.
pub(super) const WHOLE_FILE_NOTE: &str = "The SHA-1 covers the whole file as stored, including any ROM header (such as an NES header). A catalogue that lists the game without its header has a different SHA-1.";
pub(super) const CANCELLED: &str = "Cancelled. Nothing was sent.";

/// Whose SHA-1 a lookup uses, and the file it is bound to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Availability {
    /// The saved, current catalogue-check SHA-1.
    Saved {
        sha1: ContentSha1,
    },
    /// No saved SHA-1: a click works it out from this exact scanned file.
    HashOnClick(ScannedFile),
    Unavailable(&'static str),
}

/// The file as the Library last scanned it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ScannedFile {
    pub path: PathBuf,
    pub size_bytes: u64,
    pub modified_unix_seconds: Option<i64>,
    /// Set for a ZIP: the system whose single ROM inside it is hashed.
    pub zip_platform: Option<String>,
}

impl ScannedFile {
    /// True when `seen` is still the file the Library scanned.
    pub(super) fn matches(&self, seen: &FileFingerprint) -> bool {
        seen.size_bytes == self.size_bytes
            && (self.modified_unix_seconds.is_none()
                || seen.modified_unix_seconds == self.modified_unix_seconds)
    }
}

pub(super) fn availability(game: &Game) -> Availability {
    if game.dat_proof_invalidated {
        return Availability::Unavailable(FILE_CHANGED);
    }
    // For an archive or a compressed image the saved hashes are the file's
    // own, which is not the game's: only the checksum of the game itself,
    // from its current verified match, may be sent for one.
    let path = &game.archive.absolute_path;
    let saved = if is_zip(path) || unsupported_format(path).is_some() {
        game.verified_content
            .as_deref()
            .and_then(|content| content.sha1.as_deref())
    } else {
        game.saved_hashes
            .as_ref()
            .and_then(|hashes| hashes.sha1.as_deref())
    };
    // The shared type refuses a container's checksum on its own as well.
    let saved = saved.and_then(|sha1| {
        if is_zip(path) || unsupported_format(path).is_some() {
            ContentSha1::of_archive_member(sha1).ok()
        } else {
            ContentSha1::of_file_as_stored(path, sha1).ok()
        }
    });
    if let Some(sha1) = saved {
        return Availability::Saved { sha1 };
    }
    if game.attention {
        return Availability::Unavailable(UNAVAILABLE_FILE);
    }
    if game.inspection_incomplete {
        return Availability::Unavailable(INCOMPLETE_SCAN);
    }
    if let Some(reason) = unsupported_format(&game.archive.absolute_path) {
        return Availability::Unavailable(reason);
    }
    if !is_game_file(&game.archive.absolute_path) {
        return Availability::Unavailable(NOT_GAME_FILE);
    }
    let Some(size_bytes) = game.archive.size_bytes else {
        return Availability::Unavailable(NO_SCAN_SIZE);
    };
    Availability::HashOnClick(ScannedFile {
        path: game.archive.absolute_path.clone(),
        size_bytes,
        modified_unix_seconds: game.archive.modified_time_unix_seconds,
        zip_platform: is_zip(&game.archive.absolute_path).then(|| game.platform.clone()),
    })
}

/// Why a ZIP of `platform` would be refused before it is read, if it would.
pub(super) fn zip_refusal(platform: &str) -> Option<&'static str> {
    (!zip_rom::platform_supported(platform)).then_some(zip_rom::NOT_CARTRIDGE)
}

/// Files whose own bytes are not what a catalogue lists.
pub(crate) fn unsupported_format(path: &Path) -> Option<&'static str> {
    let extension = path.extension()?.to_str()?.to_ascii_lowercase();
    match extension.as_str() {
        "7z" | "rar" | "gz" | "tgz" | "xz" | "bz2" | "zst" | "lha" | "lzh" | "tar" => Some(ARCHIVE),
        "chd" | "rvz" | "wia" | "cso" | "zso" | "pbp" | "gcz" | "wbfs" => Some(COMPRESSED_DISC),
        "cue" | "gdi" | "m3u" | "ccd" | "mds" | "toc" => Some(DESCRIPTOR),
        _ => None,
    }
}

/// Only file types the Library scanner itself treats as game media are read,
/// so a stale or wrong Library row can never send an unrelated file's hash.
fn is_game_file(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .map(str::to_ascii_lowercase)
        .is_some_and(|extension| {
            archivefs_core::media_registry::is_watch_relevant_extension(&extension)
        })
}

fn is_zip(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("zip"))
}

/// The lookup itself; the real one goes to Hasheous, tests pass a fake.
/// It takes only a game's own SHA-1 ([`ContentSha1`]), never an archive's.
pub(super) type Lookup = Arc<dyn Fn(&ContentSha1) -> HasheousCheckOutcome + Send + Sync>;
/// The folders a click may read from; the real one is the configured game folders.
pub(super) type Roots = Arc<dyn Fn() -> TrustedRoots + Send + Sync>;

pub(super) fn live_lookup() -> Lookup {
    Arc::new(|sha1| {
        use archivefs_core::identity_source::hasheous::client::{
            HASHEOUS_DEFAULT_BASE_URL, HasheousConfig, REQUEST_TIMEOUT,
        };
        // Clicking the button is the opt-in; Hasheous has no stored setting.
        let config = HasheousConfig {
            enabled: true,
            base_url: HASHEOUS_DEFAULT_BASE_URL.to_string(),
            timeout: REQUEST_TIMEOUT,
        };
        crate::selected_evidence_page::run_hasheous_check_live(&config, sha1)
    })
}

pub(super) fn configured_roots() -> Roots {
    Arc::new(|| {
        archivefs_core::Config::load_default()
            .ok()
            .as_ref()
            .map(TrustedRoots::from_config)
            .unwrap_or_else(TrustedRoots::none)
    })
}

enum Message {
    Progress(f32),
    /// The SHA-1 is known; for a ZIP, the member it came from.
    Hashed(Option<String>),
    Refused(String),
    Cancelled,
    Answer(HasheousCheckOutcome),
}

#[derive(Debug)]
enum Phase {
    Hashing(Option<f32>),
    LookingUp,
    Done(HasheousCheckOutcome),
    Refused(String),
    Cancelled,
}

struct Entry {
    /// What the lookup was bound to when it was clicked.
    basis: Availability,
    phase: Phase,
    receiver: Option<Receiver<Message>>,
    cancel: Arc<AtomicBool>,
    /// The ZIP member the SHA-1 was worked out from.
    member: Option<String>,
}

/// Per-game results for this session, keyed by library row and bound to the
/// saved SHA-1 or scanned file they came from, so a result only ever shows on
/// its own game and file.
pub(super) struct State {
    entries: HashMap<i64, Entry>,
    /// The game whose "Look up online" section should come into view and
    /// take focus on the next frame. Navigation only; never starts a lookup.
    reveal: Option<i64>,
    lookup: Lookup,
    roots: Roots,
}

impl Default for State {
    fn default() -> Self {
        Self::with(live_lookup(), configured_roots())
    }
}

/// What the panel shows for one game.
#[derive(Debug)]
pub(super) enum View<'a> {
    Unavailable(&'static str),
    Idle {
        hash_first: bool,
    },
    Hashing(Option<f32>),
    LookingUp,
    Done {
        outcome: &'a HasheousCheckOutcome,
        worked_out_here: bool,
        /// The ZIP member whose SHA-1 was sent.
        member: Option<&'a str>,
    },
    Refused(&'a str),
    Cancelled,
}

/// What the person asked for this frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Request {
    Check,
    Cancel,
}

impl State {
    pub(super) fn with(lookup: Lookup, roots: Roots) -> Self {
        Self {
            entries: HashMap::new(),
            reveal: None,
            lookup,
            roots,
        }
    }

    /// Asks the section for `id` to scroll into view and take focus.
    pub(super) fn reveal(&mut self, id: i64) {
        self.reveal = Some(id);
    }

    /// True once, on the frame the section for `id` should be revealed.
    pub(super) fn take_reveal(&mut self, id: i64) -> bool {
        if self.reveal == Some(id) {
            self.reveal = None;
            true
        } else {
            false
        }
    }

    /// Starts one lookup off the UI thread (hashing first when needed). Does
    /// nothing when the game cannot be checked or a lookup is running.
    pub(super) fn start(&mut self, game: &Game, context: Option<egui::Context>) -> bool {
        let basis = availability(game);
        if matches!(basis, Availability::Unavailable(_)) {
            return false;
        }
        let id = game.archive.id;
        if self
            .entries
            .get(&id)
            .is_some_and(|entry| entry.receiver.is_some())
        {
            return false;
        }
        let (sender, receiver) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let phase = match &basis {
            Availability::Saved { .. } => Phase::LookingUp,
            _ => Phase::Hashing(None),
        };
        let job = Job {
            row_path: game.archive.absolute_path.clone(),
            basis: basis.clone(),
            lookup: Arc::clone(&self.lookup),
            roots: Arc::clone(&self.roots),
            cancel: Arc::clone(&cancel),
            sender,
            context,
        };
        crate::gui_v2::backend::spawn_worker(move || job.run());
        self.entries.insert(
            id,
            Entry {
                basis,
                phase,
                receiver: Some(receiver),
                cancel,
                member: None,
            },
        );
        true
    }

    /// Stops a lookup that is still working out its SHA-1. Once Hasheous has
    /// been asked, the answer is shown as usual.
    pub(super) fn cancel(&mut self, game: &Game) {
        if let Some(entry) = self.entries.get(&game.archive.id)
            && matches!(entry.phase, Phase::Hashing(_))
        {
            entry.cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Settles worker messages. Each lands only on the game it was started
    /// for, whichever page is showing.
    pub(super) fn poll(&mut self) {
        for entry in self.entries.values_mut() {
            let Some(receiver) = &entry.receiver else {
                continue;
            };
            let mut finished = false;
            loop {
                match receiver.try_recv() {
                    Ok(Message::Progress(fraction)) => entry.phase = Phase::Hashing(Some(fraction)),
                    Ok(Message::Hashed(member)) => {
                        entry.member = member;
                        entry.phase = Phase::LookingUp;
                    }
                    Ok(Message::Refused(reason)) => {
                        entry.phase = Phase::Refused(reason);
                        finished = true;
                    }
                    Ok(Message::Cancelled) => {
                        entry.phase = Phase::Cancelled;
                        finished = true;
                    }
                    Ok(Message::Answer(outcome)) => {
                        entry.phase = Phase::Done(outcome);
                        finished = true;
                    }
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        if !finished {
                            entry.phase = Phase::Done(HasheousCheckOutcome::NetworkError(
                                "the lookup stopped before it answered".to_string(),
                            ));
                        }
                        finished = true;
                        break;
                    }
                }
                if finished {
                    break;
                }
            }
            if finished {
                entry.receiver = None;
            }
        }
    }

    pub(super) fn view(&self, game: &Game) -> View<'_> {
        let basis = availability(game);
        if let Availability::Unavailable(reason) = basis {
            return View::Unavailable(reason);
        }
        // A result for other hashes or another version of the file is not this file's.
        let Some(entry) = self
            .entries
            .get(&game.archive.id)
            .filter(|entry| entry.basis == basis)
        else {
            return View::Idle {
                hash_first: matches!(basis, Availability::HashOnClick(_)),
            };
        };
        match &entry.phase {
            Phase::Hashing(fraction) => View::Hashing(*fraction),
            Phase::LookingUp => View::LookingUp,
            Phase::Done(outcome) => View::Done {
                outcome,
                worked_out_here: matches!(basis, Availability::HashOnClick(_)),
                member: entry.member.as_deref(),
            },
            Phase::Refused(reason) => View::Refused(reason),
            Phase::Cancelled => View::Cancelled,
        }
    }
}

/// One click's background work.
struct Job {
    /// The game's library path: decides whether anything about it may be
    /// sent at all (a linked game outside the game folders is not).
    row_path: PathBuf,
    basis: Availability,
    lookup: Lookup,
    roots: Roots,
    cancel: Arc<AtomicBool>,
    sender: Sender<Message>,
    context: Option<egui::Context>,
}

impl Job {
    fn run(self) {
        // A fingerprint SAVED earlier is sent without reading the file, so
        // the check the reading path makes (in `sha1`, after the file is
        // known to be an ordinary unchanged file) is made here for it:
        // nothing about a linked game whose real place is outside the game
        // folders is sent, unless its link is authorised for online lookups.
        if matches!(self.basis, Availability::Saved { .. })
            && let Err(reason) = archivefs_core::scan_links::online_lookup_allowed(&self.row_path)
        {
            self.send(Message::Refused(reason));
            return;
        }
        let message = match self.sha1() {
            Ok(sha1) if !self.cancel.load(Ordering::SeqCst) => {
                Message::Answer((self.lookup)(&sha1))
            }
            Ok(_) => Message::Cancelled,
            Err(message) => message,
        };
        self.send(message);
    }

    fn send(&self, message: Message) {
        let _ = self.sender.send(message);
        if let Some(context) = &self.context {
            context.request_repaint();
        }
    }

    fn sha1(&self) -> Result<ContentSha1, Message> {
        let progress = |fraction: f32| self.send(Message::Progress(fraction));
        match work_out_sha1(&self.basis, &*self.roots, &self.cancel, &progress) {
            Ok(worked) => {
                if matches!(self.basis, Availability::HashOnClick(_)) {
                    self.send(Message::Hashed(worked.member));
                }
                Ok(worked.sha1)
            }
            Err(Refusal::Cancelled) => Err(Message::Cancelled),
            Err(Refusal::Reason(reason)) => Err(Message::Refused(reason)),
        }
    }
}

/// The SHA-1 one lookup sends, and the ZIP member it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct WorkedOut {
    pub sha1: ContentSha1,
    pub member: Option<String>,
}

/// Why no SHA-1 was produced. Nothing is sent in either case.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Refusal {
    Cancelled,
    Reason(String),
}

/// The SHA-1 for `basis`: the saved one, or worked out from the exact scanned
/// file by the verification engine's reader (or the single ROM in a ZIP).
/// Shared by Game Details and the Unknown Games batch so both apply the same
/// file-identity, trusted-root and format rules. `progress` gets whole-percent
/// steps while a plain file is read. `roots` is asked only after the file's
/// identity has been taken, as the Game Details check always did.
pub(super) fn work_out_sha1(
    basis: &Availability,
    roots: &(dyn Fn() -> TrustedRoots + Send + Sync),
    cancel: &AtomicBool,
    progress: &dyn Fn(f32),
) -> Result<WorkedOut, Refusal> {
    let file = match basis {
        Availability::Saved { sha1 } => {
            return Ok(WorkedOut {
                sha1: sha1.clone(),
                member: None,
            });
        }
        Availability::HashOnClick(file) => file,
        Availability::Unavailable(reason) => return Err(Refusal::Reason((*reason).into())),
    };
    // The Library's change detection: only the file it scanned is read,
    // and it must be the very same file object (device, inode, change
    // time) after reading as before, so a replacement is never hashed.
    let before = match FileFingerprint::observe(&file.path) {
        Some(seen) if file.matches(&seen) => seen,
        Some(_) => return Err(Refusal::Reason(CHANGED_SINCE_SCAN.into())),
        None => return Err(Refusal::Reason(UNAVAILABLE_FILE.into())),
    };
    let unchanged = || FileFingerprint::observe(&file.path).as_ref() == Some(&before);
    let mut roots = roots();
    // A linked game: nothing is fingerprinted for the lookup unless its real
    // place is in a game folder or its link is authorised.
    if archivefs_core::scan_links::runs_through_link(&file.path) {
        if let Err(reason) = archivefs_core::scan_links::online_lookup_allowed(&file.path) {
            return Err(Refusal::Reason(reason));
        }
        // Allowed by its real place or by an authorisation: read through the
        // link gate.
        roots = archivefs_core::scan_links::library_link_roots(&file.path);
    }
    if let Some(platform) = &file.zip_platform {
        let rom = zip_rom::sole_rom_sha1(&file.path, platform, &roots, cancel);
        return match rom {
            Ok(rom) if unchanged() => match ContentSha1::of_archive_member(&rom.sha1) {
                Ok(sha1) => Ok(WorkedOut {
                    sha1,
                    member: Some(rom.member),
                }),
                Err(_) => Err(Refusal::Reason(CHANGED_SINCE_SCAN.into())),
            },
            Ok(_) | Err(zip_rom::ZipRefusal::Changed) => {
                Err(Refusal::Reason(CHANGED_SINCE_SCAN.into()))
            }
            Err(zip_rom::ZipRefusal::Cancelled) => Err(Refusal::Cancelled),
            Err(zip_rom::ZipRefusal::Refused(reason)) => Err(Refusal::Reason(reason)),
        };
    }
    let last = std::sync::Mutex::new(-1_i32);
    let hashed = hash_file_reporting(&file.path, &roots, Some(cancel), &|reported| {
        if let Some(fraction) = reported.fraction() {
            let step = (fraction * 100.0) as i32;
            let mut last = last.lock().unwrap_or_else(|e| e.into_inner());
            if step != *last {
                *last = step;
                progress(fraction);
            }
        }
    });
    match hashed {
        Ok(hashes) if hashes.fingerprint == before && unchanged() => {
            match ContentSha1::of_file_as_stored(&file.path, &hashes.sha1) {
                Ok(sha1) => Ok(WorkedOut { sha1, member: None }),
                // A container's own bytes: never sent as the game's.
                Err(_) => Err(Refusal::Reason(ARCHIVE.into())),
            }
        }
        Ok(_) => Err(Refusal::Reason(CHANGED_SINCE_SCAN.into())),
        Err(HashRefusal::Cancelled) => Err(Refusal::Cancelled),
        Err(refusal) => Err(Refusal::Reason(format!(
            "This file could not be read, so nothing was sent: {}",
            clean(&refusal.detail())
        ))),
    }
}

/// One catalogue entry Hasheous reported for the hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ReportedMatch {
    pub source: String,
    pub title: Option<String>,
}

/// The parts of a found answer the panel shows, read from the untrusted
/// response only as display text.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct Summary {
    pub matches: Vec<ReportedMatch>,
    pub platform: Option<String>,
    pub publisher: Option<String>,
}

pub(super) fn summarise(observations: &[EvidenceObservation]) -> Summary {
    let mut summary = Summary::default();
    for observation in observations {
        match observation.claim {
            ClaimType::PlatformCandidate
                if observation.identity_scope == IdentityScope::PlatformIdentity =>
            {
                summary.platform = observation.platform_candidate.as_deref().map(clean);
            }
            ClaimType::DisplayMetadata => {
                summary.publisher = observation.release_candidate.as_deref().map(clean);
            }
            _ if observation.identity_scope == IdentityScope::DumpIdentity => {
                let found = ReportedMatch {
                    source: source_label(observation.provenance.upstream_source).to_string(),
                    title: observation.release_candidate.as_deref().map(clean),
                };
                if !summary.matches.contains(&found) {
                    summary.matches.push(found);
                }
            }
            _ => {}
        }
    }
    summary
}

/// Provider text is shown as plain, bounded, single-line text.
pub(super) fn clean(text: &str) -> String {
    let flat: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = flat.trim();
    match trimmed.char_indices().nth(120) {
        Some((cut, _)) => format!("{}…", &trimmed[..cut]),
        None => trimmed.to_string(),
    }
}

pub(super) fn source_label(family: SourceFamily) -> &'static str {
    match family {
        SourceFamily::NoIntro => "No-Intro",
        SourceFamily::TOSEC => "TOSEC",
        SourceFamily::Redump => "Redump",
        SourceFamily::MAMEArcade => "MAME",
        SourceFamily::MAMESoftwareList => "MAME software list",
        SourceFamily::MAMERedump => "MAME (Redump)",
        SourceFamily::WHDLoad => "WHDLoad",
        SourceFamily::Retroplay => "Retroplay",
        SourceFamily::PureDOS => "eXoDOS/PureDOS",
        SourceFamily::TotalDOSCollection => "Total DOS Collection",
        SourceFamily::FBNeo => "FinalBurn Neo",
        SourceFamily::RetroAchievements => "RetroAchievements",
        SourceFamily::ScreenScraper => "ScreenScraper",
        SourceFamily::GenericMetadata => "Hasheous",
        SourceFamily::Unknown => "an unrecognised source",
    }
}

/// The one-line status for an answer: no match, failure and match never
/// share wording.
pub(super) fn status_line(outcome: &HasheousCheckOutcome) -> String {
    match outcome {
        HasheousCheckOutcome::Found(observations) => {
            let count = summarise(observations).matches.len();
            if count == 0 {
                "Hasheous answered but named no catalogue entry".to_string()
            } else if count == 1 {
                "Hasheous lists this SHA-1 in 1 catalogue entry".to_string()
            } else {
                format!("Hasheous lists this SHA-1 in {count} catalogue entries")
            }
        }
        HasheousCheckOutcome::NoMatch => NO_MATCH.to_string(),
        HasheousCheckOutcome::Disabled => "Hasheous lookups are turned off".to_string(),
        HasheousCheckOutcome::Timeout => {
            "Hasheous did not answer in time. Try again later.".to_string()
        }
        HasheousCheckOutcome::RateLimited(Some(seconds)) => format!(
            "Hasheous asked EmuWiz to wait {seconds} seconds before asking again. Nothing more was sent."
        ),
        HasheousCheckOutcome::RateLimited(None) => {
            "Hasheous is busy and asked EmuWiz to slow down. Nothing more was sent; try again later."
                .to_string()
        }
        HasheousCheckOutcome::AuthRefused => {
            "Hasheous did not accept the key. Nothing more was sent.".to_string()
        }
        HasheousCheckOutcome::KeyProblem(why) => format!("Your Hasheous key: {}", clean(why)),
        HasheousCheckOutcome::NetworkError(detail) => {
            format!("Hasheous could not be checked: {}", clean(detail))
        }
    }
}

/// Draws the Hasheous section. Returns what the person asked for; drawing
/// never starts or stops anything itself.
/// `reveal` scrolls the section into view and focuses its first control, so
/// the Identity shortcut works with mouse, keyboard and controller alike.
pub(super) fn show(ui: &mut egui::Ui, view: &View<'_>, reveal: bool) -> Option<Request> {
    let mut request = None;
    ui.horizontal_wrapped(|ui| {
        let heading = ui.strong("Hasheous (online)");
        if reveal {
            heading.scroll_to_me(Some(egui::Align::Center));
        }
        // Focus only; pressing it is still the person's own choice.
        let focus = |response: egui::Response| {
            if reveal {
                response.request_focus();
            }
            response
        };
        match view {
            View::Unavailable(reason) => {
                ui.add_enabled(false, egui::Button::new(CHECK_LABEL))
                    .on_disabled_hover_text(*reason);
            }
            View::Idle { hash_first } => {
                let hint = if *hash_first { HASH_FIRST } else { SAVED_SHA1 };
                if focus(ui.button(CHECK_LABEL))
                    .on_hover_text(format!("{hint}\n\n{NOT_VERIFICATION}"))
                    .clicked()
                {
                    request = Some(Request::Check);
                }
            }
            View::Hashing(fraction) => {
                ui.spinner();
                ui.label(match fraction {
                    Some(fraction) => format!(
                        "Working out this file's SHA-1… {}%",
                        (fraction * 100.0).round() as u32
                    ),
                    None => "Working out this file's SHA-1…".to_string(),
                });
                if focus(ui.small_button(CANCEL_LABEL)).clicked() {
                    request = Some(Request::Cancel);
                }
            }
            View::LookingUp => {
                ui.spinner();
                ui.label("Checking Hasheous…");
            }
            View::Done { .. } | View::Refused(_) | View::Cancelled => {
                if focus(ui.small_button(CHECK_AGAIN_LABEL)).clicked() {
                    request = Some(Request::Check);
                }
            }
        }
    });
    match view {
        View::Unavailable(reason) => {
            ui.small(*reason);
        }
        View::Idle { hash_first } => {
            ui.small(if *hash_first {
                IDLE_HASH_FIRST
            } else {
                IDLE_SAVED
            });
        }
        View::Done {
            outcome,
            worked_out_here,
            member,
        } => {
            ui.label(status_line(outcome));
            if matches!(outcome, HasheousCheckOutcome::NoMatch) {
                ui.small(WHOLE_FILE_NOTE);
            }
            if let HasheousCheckOutcome::Found(observations) = outcome {
                let summary = summarise(observations);
                for found in &summary.matches {
                    ui.label(format!(
                        "· {} — reported by Hasheous from {}",
                        found.title.as_deref().unwrap_or("(no title given)"),
                        found.source
                    ));
                }
                if let Some(platform) = &summary.platform {
                    ui.small(format!("Hasheous platform: {platform}"));
                }
                if let Some(publisher) = &summary.publisher {
                    ui.small(format!("Hasheous publisher: {publisher}"));
                }
            }
            match member {
                Some(member) => {
                    ui.small(zip_worked_out(member));
                }
                None if *worked_out_here => {
                    ui.small(WORKED_OUT_HERE);
                }
                None => {}
            }
            ui.small(NOT_VERIFICATION);
        }
        View::Refused(reason) => {
            ui.label(*reason);
        }
        View::Cancelled => {
            ui.label(CANCELLED);
        }
        View::Hashing(_) | View::LookingUp => {}
    }
    request
}
