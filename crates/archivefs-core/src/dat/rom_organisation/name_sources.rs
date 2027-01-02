//! Candidate-name sources for renaming. A new file name can come from several
//! places, and a verified catalogue name is only one of them: a name the
//! person typed, a find-and-replace on the current name, a template, or a
//! clean-up of the current name. None of the others needs a verified
//! catalogue identity or a master ROM root. A later source (names derived
//! from metadata or filename analysis) is one more [`NameSource`] variant.
//!
//! A source only proposes a name (the file stem; the file's own extension
//! always stays). Applying it is the one-game rename's preview, journal and
//! Undo ([`super::game_rename`]), so every safety refusal stays in one place.

use std::collections::HashMap;
use std::path::Path;

/// Where a proposed file name comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NameSource {
    /// Exactly this name, typed by the person.
    Typed(String),
    /// Replace `find` with `replace` in the current file stem.
    FindReplace {
        find: String,
        replace: String,
        case_sensitive: bool,
    },
    /// A template over the current name: `{name}` (current stem), `{title}`
    /// (the library title), `{platform}`, `{n}` (1, 2, 3 ... in the order the
    /// games are listed, or `{n:3}` zero-padded to 3 digits).
    Template(String),
    /// Tidy the current name: underscores to spaces, runs of spaces
    /// collapsed, trimmed.
    Cleanup,
    /// The names the saved, verified catalogue check gives the game, one
    /// candidate per catalogue (see [`catalogue_candidates`]).
    Catalogue,
    /// One candidate chosen from a list shown for the game (a catalogue name,
    /// a remote-storage catalogue name, a Hasheous suggestion). Its status
    /// decides whether it can be applied.
    Candidate(CandidateName),
}

/// What the person's game looks like to a source.
#[derive(Debug, Clone)]
pub struct NameInput<'a> {
    pub path: &'a Path,
    /// The library title (never the file name).
    pub title: &'a str,
    pub platform: &'a str,
    /// 1-based position in the list being renamed.
    pub position: usize,
}

/// One proposed name and where it came from, shown beside the old name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateName {
    /// The new file stem.
    pub stem: String,
    pub label: String,
    pub status: CandidateStatus,
    /// What the audit matched, for a candidate that needs a recheck.
    pub audited: Option<crate::dat::library_identity_summary::LibraryItemHashes>,
    /// A verified loose disc (CUE/GDI): the sheet and every track with the
    /// hashes the audit found, taken from the core candidate. Empty for an
    /// ordinary single file.
    pub disc_tracks: Vec<crate::dat::current_dat_identity::DiscTrack>,
}

/// Whether a candidate may be applied as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateStatus {
    /// Backed by current evidence or typed by the person: applicable.
    Applicable,
    /// A catalogue name whose file the storage cannot prove unchanged (a
    /// remote-backed file). Shown, never applied until the file is rechecked
    /// on a worker (`recheck_candidate_content`, AUTODAT) says it matches.
    RecheckRequired,
    /// A suggestion from a lookup service (Hasheous): shown and clearly
    /// labelled, never applied automatically; the person must choose it.
    SuggestionOnly,
}

impl NameSource {
    /// The proposed stem for one game, or `None` when this source has no
    /// change to offer for it (the name stays). `Err` says in plain words why
    /// the result cannot be used.
    pub fn propose(&self, input: &NameInput<'_>) -> Result<Option<CandidateName>, String> {
        let stem = input
            .path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .ok_or("This game has no file name.")?;
        let (new, label) = match self {
            Self::Typed(text) => (text.clone(), "typed name"),
            Self::FindReplace {
                find,
                replace,
                case_sensitive,
            } => {
                if find.is_empty() {
                    return Err("Type the text to find.".into());
                }
                (
                    replace_in(&stem, find, replace, *case_sensitive),
                    "find and replace",
                )
            }
            Self::Template(template) => (expand(template, &stem, input)?, "template"),
            Self::Cleanup => (tidy(&stem), "tidied name"),
            Self::Catalogue => return Ok(None),
            Self::Candidate(candidate) => {
                return match candidate.status {
                    CandidateStatus::Applicable => {
                        check_stem(&candidate.stem)?;
                        Ok((candidate.stem != stem).then(|| candidate.clone()))
                    }
                    CandidateStatus::RecheckRequired => Err(format!(
                        "Recheck required: the name \"{}\" ({}) cannot be applied until the file is rechecked.",
                        candidate.stem, candidate.label
                    )),
                    CandidateStatus::SuggestionOnly => Err(format!(
                        "The name \"{}\" is only a suggestion ({}) and is never applied automatically. Choose it to use it.",
                        candidate.stem, candidate.label
                    )),
                };
            }
        };
        let new = new.trim().to_owned();
        // A rule over many games keeps an update or DLC recognisable; a
        // name typed for one game is used as it was typed.
        let new = if !matches!(self, Self::Typed(_))
            && (super::switch_kind::is_switch(input.platform)
                || super::switch_kind::is_wii_u(input.platform))
        {
            super::switch_kind::keep_kind(&stem, new)
        } else {
            new
        };
        if new == stem {
            return Ok(None);
        }
        check_stem(&new)?;
        Ok(Some(CandidateName {
            stem: new,
            label: label.into(),
            status: CandidateStatus::Applicable,
            audited: None,
            disc_tracks: Vec::new(),
        }))
    }
}

/// A stem is usable as a file name.
fn check_stem(stem: &str) -> Result<(), String> {
    if stem.is_empty() {
        return Err("The new name would be empty.".into());
    }
    if stem.contains(['/', '\\']) || stem.chars().any(char::is_control) {
        return Err("A file name cannot contain / or \\ or control characters.".into());
    }
    if stem.starts_with('.') {
        return Err("A file name cannot start with a dot.".into());
    }
    Ok(())
}

fn replace_in(text: &str, find: &str, replace: &str, case_sensitive: bool) -> String {
    if case_sensitive {
        return text.replace(find, replace);
    }
    let lower = text.to_lowercase();
    let needle = find.to_lowercase();
    // Lower-casing can change byte lengths; only trust positions when it did not.
    if lower.len() != text.len() || needle.len() != find.len() {
        return text.replace(find, replace);
    }
    let mut out = String::new();
    let mut at = 0;
    while let Some(hit) = lower[at..].find(&needle) {
        out.push_str(&text[at..at + hit]);
        out.push_str(replace);
        at += hit + needle.len();
    }
    out.push_str(&text[at..]);
    out
}

fn tidy(stem: &str) -> String {
    stem.replace('_', " ")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn expand(template: &str, stem: &str, input: &NameInput<'_>) -> Result<String, String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let close = after
            .find('}')
            .ok_or("The template has a { without a closing }.")?;
        let field = &after[..close];
        match field {
            "name" => out.push_str(stem),
            "title" => out.push_str(input.title),
            "platform" => out.push_str(input.platform),
            "n" => out.push_str(&input.position.to_string()),
            _ => match field
                .strip_prefix("n:")
                .and_then(|w| w.parse::<usize>().ok())
            {
                Some(width) if width <= 9 => out.push_str(&format!("{:0width$}", input.position)),
                _ => {
                    return Err(format!(
                        "The template field {{{field}}} is not known. Use {{name}}, {{title}}, {{platform}} or {{n}}."
                    ));
                }
            },
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    Ok(out)
}

/// Catalogue candidates for one game from the one shared freshness rule
/// ([`crate::dat::current_dat_identity::current_dat_identities`]): only rows
/// whose file is unchanged, whose catalogue is still configured and whose
/// summary is fresh and a verified single match. Several catalogues give
/// several candidates, each labelled with its catalogue, never picked
/// silently. No such row means no candidate: every other source still works.
pub fn catalogue_candidates(
    database: &crate::Database,
    archive_id: i64,
    path: &Path,
    configured: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
) -> Vec<CandidateName> {
    catalogue_candidates_read(database, archive_id, path, configured).unwrap_or_default()
}

/// [`catalogue_candidates`], telling a read that failed (a library another
/// job was saving to for too long, an unreadable saved row) from a game that
/// has no candidate: a busy library must never look like a missing name.
pub fn catalogue_candidates_read(
    database: &crate::Database,
    archive_id: i64,
    path: &Path,
    configured: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
) -> Result<Vec<CandidateName>, String> {
    use crate::dat::current_dat_identity::{CandidateNameStatus, current_dat_names_for_items};
    let mut found =
        current_dat_names_for_items(database, &[(archive_id, path.to_path_buf())], configured)
            .map_err(|error| error.to_string())?;
    let mut out: Vec<CandidateName> = Vec::new();
    for core in found.remove(&archive_id).unwrap_or_default() {
        if check_stem(&core.name).is_err() {
            continue;
        }
        let status = match core.status {
            CandidateNameStatus::Applicable => CandidateStatus::Applicable,
            CandidateNameStatus::RecheckRequired => CandidateStatus::RecheckRequired,
            CandidateNameStatus::SuggestionOnly => CandidateStatus::SuggestionOnly,
        };
        let candidate = CandidateName {
            stem: core.name,
            label: match core.provider.map(crate::dat::model::DatEcosystem::label) {
                Some(provider) if !core.source_label.contains(provider) => {
                    format!("catalogue {provider}, {}", core.source_label)
                }
                _ => format!("catalogue {}", core.source_label),
            },
            status,
            audited: Some(core.audited),
            disc_tracks: core.disc_tracks,
        };
        if !out.contains(&candidate) {
            out.push(candidate);
        }
    }
    Ok(out)
}

/// The offered candidate that carries the catalogues' one name, by the same
/// rule as every other rename ([`crate::database::DatNameDecision`]); or why
/// the person has to choose, or why there is none.
fn agreed_candidate(
    decision: crate::database::DatNameDecision,
    candidates: &[CandidateName],
) -> Result<CandidateName, String> {
    use crate::database::DatNameDecision as D;
    let (name, status) = match decision {
        D::Proved(name) => (name, CandidateStatus::Applicable),
        D::Recheck(name) => (name, CandidateStatus::RecheckRequired),
        D::Open(why) if !candidates.is_empty() => {
            return Err(format!("{NAME_OPEN} ({why})"));
        }
        // Checking the game again cannot give this one a name.
        D::NotUsable(why) if why == crate::database::SOFTWARE_LIST_NAMES_NO_FILE => {
            return Err(why);
        }
        D::NotUsable(why) if why == crate::dat::naming_preference::KEEPS_YOUR_NAMES => {
            return Err(why);
        }
        D::None | D::Open(_) | D::NotUsable(_) => return Err(NO_VERIFIED_NAME.into()),
    };
    let found = candidates.iter();
    let saved_stem = match &name.recorded_from {
        Some(from) => &from.saved_stem,
        None => &name.stem,
    };
    let mut found = found.filter(|one| one.stem == *saved_stem && one.status == status);
    let mut one = found.next().cloned().ok_or(NO_VERIFIED_NAME)?;
    // Another catalogue's name for the very contents this match proved.
    if let Some(from) = &name.recorded_from {
        check_stem(&name.stem).map_err(|_| NO_VERIFIED_NAME)?;
        one.label = format!("catalogue {}", from.catalogue);
        one.stem = name.stem;
    }
    if let Some(note) = name.note {
        one.label = format!("{} ({note})", one.label);
    }
    Ok(one)
}

/// Reads the file again (on a worker) and, when it is still what the
/// catalogue matched, returns the candidate as applicable. Otherwise says in
/// words why it is withdrawn. Never changes anything.
pub fn recheck_rule_candidate(
    path: &Path,
    candidate: &CandidateName,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<CandidateName, String> {
    use crate::dat::current_dat_identity::{
        CandidateName as Core, CandidateNameStatus, CandidateSource, RecheckOutcome,
        recheck_candidate_content,
    };
    let audited = candidate
        .audited
        .clone()
        .ok_or("This name has no saved fingerprint to recheck.")?;
    let core = Core {
        name: candidate.stem.clone(),
        source_label: candidate.label.clone(),
        status: CandidateNameStatus::RecheckRequired,
        source: CandidateSource::Catalogue,
        provider: None,
        audited,
        disc_tracks: candidate.disc_tracks.clone(),
    };
    // A loose disc is its sheet and every track: with no tracks the sheet
    // alone cannot vouch for it, so there is nothing to recheck.
    let is_sheet = path
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("cue") || e.eq_ignore_ascii_case("gdi"));
    if is_sheet && core.disc_tracks.is_empty() {
        return Err(
            "Recheck is unavailable: the disc's tracks were not saved, and the sheet alone cannot vouch for it"
                .into(),
        );
    }
    let parent = path.parent().ok_or("This game has no folder.")?;
    let mut roots = vec![parent.to_path_buf()];
    roots.extend(
        core.disc_tracks
            .iter()
            .filter_map(|track| track.path.parent().map(|p| p.to_path_buf())),
    );
    let trusted = crate::safe_read::TrustedRoots::from_paths(roots);
    match recheck_candidate_content(path, &core, &trusted, cancel) {
        RecheckOutcome::Matches => Ok(CandidateName {
            status: CandidateStatus::Applicable,
            ..candidate.clone()
        }),
        RecheckOutcome::Differs(why) | RecheckOutcome::Unreadable(why) => Err(why),
    }
}

/// Progress and cancel for a long preview: the worker counts games done and
/// stops between games when asked.
#[derive(Default)]
pub struct PreviewControl {
    pub done: std::sync::atomic::AtomicUsize,
    /// While an Apply runs: the batch being worked on (1-based) and how many
    /// batches there are, so the page can say what it is doing before the
    /// first batch finishes.
    pub step: std::sync::atomic::AtomicUsize,
    pub steps: std::sync::atomic::AtomicUsize,
    /// The step that ends the block under way (see `swap_groups::Progress`).
    pub block_end: std::sync::atomic::AtomicUsize,
    /// While an Apply runs: games that already have their new names, the
    /// part under way included (told at each record checkpoint).
    pub renamed_now: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// While an Apply runs: the games being renamed at this moment, by the
    /// names they had, so the page can say which system it is on.
    pub at_work: std::sync::Arc<std::sync::Mutex<Vec<std::path::PathBuf>>>,
    /// While games that trade names are renamed: what is being done, 0 when
    /// nothing of that kind (1 preparing, 2 moving to temporary names, 3 giving
    /// the final names, 4 updating the library and lists).
    pub phase: std::sync::atomic::AtomicU8,
    /// Files the step under way renames, and how many of them are checked.
    pub step_moves: std::sync::atomic::AtomicUsize,
    pub step_checked: std::sync::atomic::AtomicUsize,
    /// Files the step under way has renamed so far.
    pub step_moved: std::sync::Mutex<std::sync::Arc<std::sync::atomic::AtomicUsize>>,
    /// When the first step of games that trade names began (for a time left).
    pub swaps_began: std::sync::OnceLock<std::time::Instant>,
    pub cancel: std::sync::atomic::AtomicBool,
    /// Set while something the person waits for reads the same drives: a
    /// preview waits between two games until it is over, or it is cancelled.
    pub paused: std::sync::atomic::AtomicBool,
    /// Archive mounts whose games are never offered a file rename. Their
    /// rows still get a proposed name, without any file being read.
    pub collection_mounts: crate::dat::archive_mounts::ArchiveMounts,
    /// Each game's [`crate::Database::dat_evidence_mark`], read just before its
    /// row was made: a later look tells from it whether the row is out of date.
    pub marks: std::sync::Mutex<HashMap<std::path::PathBuf, u64>>,
    /// While a preview runs: the game being looked at and since when, so the
    /// page can say which game it is on when one takes long (the count alone
    /// stands still then and looks like a freeze).
    pub in_hand: std::sync::Mutex<Option<(std::path::PathBuf, std::time::Instant)>>,
}

/// Where an Apply is, for every place that shows it (the Rename page, the
/// Activity card): read from the same counters, worded once.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenameProgress {
    /// Games that trade names are being renamed now.
    pub active: bool,
    /// What is being done; `None` when not `active`.
    pub stage: Option<super::swap_groups::Stage>,
    pub step: usize,
    pub of: usize,
    /// Where a Stop asked now takes effect: after this step.
    pub block_end: usize,
    pub games_done: usize,
    /// Games in all; 0 while it is not known (show no bar then).
    pub games_total: usize,
    /// One sentence for the person, with a time left once it can be measured.
    pub words: String,
}

impl PreviewControl {
    /// The game a preview has been on for at least `long`, and for how long.
    pub fn long_in_hand(
        &self,
        long: std::time::Duration,
    ) -> Option<(std::path::PathBuf, std::time::Duration)> {
        let in_hand = self.in_hand.lock().ok()?;
        let (path, since) = in_hand.as_ref()?;
        let waited = since.elapsed();
        (waited >= long).then(|| (path.clone(), waited))
    }

    /// Says which games are being renamed now; none when that part is over.
    pub fn set_at_work(&self, games: &[std::path::PathBuf]) {
        if let Ok(mut now) = self.at_work.lock() {
            now.clear();
            now.extend_from_slice(games);
        }
    }

    /// The progress of the games that trade names, read now. `games_total`
    /// is the games of the Apply.
    #[must_use]
    pub fn snapshot(&self, games_total: usize) -> RenameProgress {
        use super::swap_groups::Stage;
        use std::sync::atomic::Ordering::Relaxed;
        let moves = self.step_moves.load(Relaxed);
        let checked = self.step_checked.load(Relaxed);
        let moved = (self.step_moved.lock()).map_or(0, |moved| moved.load(Relaxed));
        // Said while nothing has a new name yet, so a count that stands at 0
        // is explained: what is being looked at, and how far that is.
        let counted = |done: usize| match moves {
            0 => String::new(),
            _ => format!(" ({} of {moves})", done.min(moves)),
        };
        let (stage, what) = match self.phase.load(Relaxed) {
            1 if checked == 0 => (
                Stage::Preparing,
                "Checking the games before they are renamed (reading their folder and its saves)"
                    .to_string(),
            ),
            1 => (
                Stage::Preparing,
                format!(
                    "Checking the games before they are renamed{}",
                    counted(checked)
                ),
            ),
            2 => (
                Stage::Parking,
                format!("Moving games to free temporary names{}", counted(moved)),
            ),
            3 => (
                Stage::Renaming,
                format!("Giving the games their new names{}", counted(moved)),
            ),
            4 => (
                Stage::Updating,
                "Updating the library, lists and artwork".to_string(),
            ),
            _ => {
                return RenameProgress {
                    active: false,
                    stage: None,
                    step: 0,
                    of: 0,
                    block_end: 0,
                    games_done: 0,
                    games_total,
                    words: String::new(),
                };
            }
        };
        let step = self.step.load(Relaxed);
        let of = self.steps.load(Relaxed);
        let under_way = if stage == Stage::Renaming { moved } else { 0 };
        let games_done = (self.renamed_now.load(Relaxed) + under_way).min(games_total);
        let left = self
            .swaps_began
            .get()
            .map(std::time::Instant::elapsed)
            .filter(|spent| games_done > 0 && games_total > games_done && spent.as_secs() >= 10)
            .map(|spent| {
                let seconds =
                    spent.as_secs_f64() * (games_total - games_done) as f64 / games_done as f64;
                if seconds < 90.0 {
                    "about a minute left".to_string()
                } else {
                    format!("about {} minutes left", (seconds / 60.0).round() as u64)
                }
            });
        let words = match left {
            Some(left) => format!("{what}: step {step} of {of}, {left}."),
            None => format!("{what}: step {step} of {of}."),
        };
        RenameProgress {
            active: true,
            stage: Some(stage),
            step,
            of,
            block_end: self.block_end.load(Relaxed).max(step),
            games_done,
            games_total,
            words,
        }
    }
}

/// Why a game read in place from a collection archive is not renamed.
pub const IN_COLLECTION_ARCHIVE: &str =
    "Inside a collection archive that EmuWiz keeps read-only, so its file name can't be changed";

/// Why a 7z or RAR file is not renamed: its file name stays, its title can change.
pub const KEEPS_ITS_NAME_ROW: &str =
    "Title only: a 7z or RAR archive in several files is only found by the names of its parts.";

/// Why an arcade machine game is not renamed: the emulator finds it by its file name.
pub const ARCADE_KEEPS_ITS_NAME_ROW: &str =
    "Title only, the file keeps its name (arcade machine games are found by their file name)";

/// An arcade machine set: its file name IS the set's name and the emulator
/// finds it by it, so there is nothing to rename and nothing to check for a
/// file name. Done by design (owner 2027-01-01), never unchecked or review.
pub const ARCADE_SET_NAMED_ROW: &str =
    "Named by set: the file name is kept (arcade machine games are found by their file name)";

/// A ScummVM game ScummVM's own detector identified: title only.
pub const SCUMMVM_ITSELF_ROW: &str = "Identified by ScummVM itself. ScummVM games are folders; EmuWiz changes the title they are shown with, not the folder or its files";

/// A ScummVM game matched by its file names only: title only, never verified.
pub const SCUMMVM_NAME_MATCH_ROW: &str = "Identified by ScummVM's file-name match; exact version not confirmed. EmuWiz changes the title it is shown with, not the folder or its files";

/// Any other ScummVM game: ScummVM finds games by their file names.
pub const SCUMMVM_FILES_ROW: &str =
    "ScummVM finds its games by their file names, so EmuWiz changes the title shown, not the files";

/// A game kept as a folder (a PS3 or PS4 game folder, an Xbox 360 content
/// folder): emulators find it by its layout, and only files are renamed.
pub const FOLDER_GAME_ROW: &str = "A game kept as a folder: emulators find it by the folder's layout, so EmuWiz changes the title it is shown with, not the folder or its files";

/// One part of a package that comes in several files: none is renamed alone.
pub const SPLIT_PACKAGE_ROW: &str = "One part of a package that comes in several files: they are only found together by their names, so EmuWiz changes the title it is shown with, not the files";

/// A compressed Switch file: title only for now.
pub const COMPRESSED_SWITCH_ROW: &str =
    "Title only for now: EmuWiz does not rename NSZ and XCZ files yet.";

/// Why the file at `path` keeps its name, as a row says it, for a name the
/// naming policy holds.
#[must_use]
pub fn kept_name_row(path: &std::path::Path) -> &'static str {
    use crate::dat::rename_policy as policy;
    match policy::keeps_its_name_by_name(path) {
        Some(why) if why == policy::FIXED_NAME_WHY => FOLDER_GAME_ROW,
        Some(why) if why == policy::SPLIT_PACKAGE_WHY => SPLIT_PACKAGE_ROW,
        Some(why) if why == policy::COMPRESSED_SWITCH_WHY => COMPRESSED_SWITCH_ROW,
        _ => KEEPS_ITS_NAME_ROW,
    }
}

/// Whether a row's reason says that the file simply keeps its name: nothing is
/// wrong with it, nothing is waited for, and no check would change that.
pub fn keeps_its_file_name(why: &str) -> bool {
    [
        IN_COLLECTION_ARCHIVE,
        KEEPS_ITS_NAME_ROW,
        ARCADE_KEEPS_ITS_NAME_ROW,
        SCUMMVM_ITSELF_ROW,
        SCUMMVM_NAME_MATCH_ROW,
        SCUMMVM_FILES_ROW,
        FOLDER_GAME_ROW,
        SPLIT_PACKAGE_ROW,
        COMPRESSED_SWITCH_ROW,
        crate::database::SOFTWARE_LIST_NAMES_NO_FILE,
    ]
    .contains(&why)
}

/// One game's row in a rename by rule: what it is now, what the rule would
/// make it, and the reviewed one-game rename (or why there is none).
#[derive(Debug, Clone)]
pub struct RuleRow {
    pub source: std::path::PathBuf,
    pub title: String,
    pub current: String,
    /// `None` when the rule leaves the name alone.
    pub proposed: Option<CandidateName>,
    /// Names the saved checks offer for this game, each labelled with where
    /// it comes from. Never picked silently: the person chooses one.
    pub candidates: Vec<CandidateName>,
    /// The one of them that all catalogues agree on, if they do.
    pub agreed: Option<CandidateName>,
    /// The reviewed rename, or the plain-words reason it cannot be done.
    pub preview: Result<super::game_rename::GameRenamePreview, String>,
    /// The kind of the refusal in `preview`, when the rename itself refused
    /// (decided where the refusal was found; never read from its words).
    pub refusal: Option<super::game_rename::RefusalKind>,
}

/// The reason given for a row whose name the rule leaves alone: there is
/// nothing to do, as opposed to a rename that cannot be done.
pub const NAME_UNCHANGED: &str = "The name stays as it is.";

/// The reason for a game the catalogue source cannot name: it has no current
/// check. Checking the game again is what can fix it, so the Rename page
/// offers that (it finds these rows by this text).
pub const NO_VERIFIED_NAME: &str = "No verified catalogue name for this game yet. EmuWiz only uses a catalogue match it has proved against the file itself, and it drops that proof when the file or the catalogue changes. This game has not been checked, or something changed since. Check it and EmuWiz reads the file again.";

/// Starts the reason for a game that WAS checked and that no catalogue of its
/// system could settle. Checking it again would say the same, so it is not a
/// game "waiting for a check".
pub const CHECKED_NO_ANSWER: &str = "Checked, and no catalogue of this system could settle it";

/// The reason for such a game, with the date of the check.
pub fn checked_no_answer(date: &str) -> String {
    format!("{CHECKED_NO_ANSWER} (checked {date}).")
}

/// The reason for a game whose check is current and says no installed
/// catalogue lists it. It starts as [`CHECKED_NO_ANSWER`] does, so every page
/// that handles a checked game treats it alike.
pub fn checked_not_listed(date: &str) -> String {
    format!("{CHECKED_NO_ANSWER}{NONE_LISTS_IT} (checked {date}).")
}

/// The reason for a checked game whose lists disagree about it, or list it
/// more than once: the one unsettled result a person can settle by choosing.
pub fn checked_needs_choice(date: &str) -> String {
    format!("{CHECKED_NO_ANSWER}{NEEDS_CHOICE} (checked {date}).")
}

/// The reason for a checked file that is more than one catalogue entry: an
/// archive holding several versions of a game, or a file a list names twice.
/// Its lists do not disagree and nothing is missing: its file name is kept
/// (it cannot be named after one of them) and its title can change.
pub fn checked_several_entries(date: &str) -> String {
    format!("{CHECKED_NO_ANSWER}{SEVERAL_ENTRIES} (checked {date}).")
}

/// Follows [`CHECKED_NO_ANSWER`] in the reason of such a file.
pub const SEVERAL_ENTRIES: &str = ": it holds more than one catalogue entry (an archive with \
     several versions of the game, or a file the list names more than once), so the file keeps \
     its name and only its title can change";

/// Whether `reason` is that of a checked file holding several entries.
pub fn is_checked_several_entries(reason: &str) -> bool {
    reason
        .strip_prefix(CHECKED_NO_ANSWER)
        .is_some_and(|rest| rest.starts_with(SEVERAL_ENTRIES))
}

/// Follows [`CHECKED_NO_ANSWER`] in the reason of such a game.
pub const NEEDS_CHOICE: &str = ": its lists disagree about it, so the choice is yours";

/// Whether `reason` is that of a checked game the person can settle.
pub fn is_checked_needs_choice(reason: &str) -> bool {
    reason
        .strip_prefix(CHECKED_NO_ANSWER)
        .is_some_and(|rest| rest.starts_with(NEEDS_CHOICE))
}

/// Follows [`CHECKED_NO_ANSWER`] in the reason of a game no installed
/// catalogue lists (as against one the catalogues disagree about).
pub const NONE_LISTS_IT: &str = ": none of them lists it";

/// Whether `reason` is that of a game checked and listed by no catalogue.
pub fn is_checked_not_listed(reason: &str) -> bool {
    reason
        .strip_prefix(CHECKED_NO_ANSWER)
        .is_some_and(|rest| rest.starts_with(NONE_LISTS_IT))
}

/// Starts the reason for a game that was checked and has to be checked again:
/// its lists or its file changed since. Never a game "awaiting first check".
pub const CHECKED_BEFORE: &str = "Checked before, to be checked again";
const LISTS_CHANGED: &str = ": the catalogues have changed since. Last answer: ";
const FILE_CHANGED: &str = ": the file has changed since. Last answer: ";
const NOT_CONFIRMED: &str = ": its last answer could not be confirmed. Last answer: ";
const WAS_VERIFIED: &str = "verified";

/// Whether `reason` is that of a game checked before, to be checked again.
pub fn is_checked_before(reason: &str) -> bool {
    reason.starts_with(CHECKED_BEFORE)
}

/// Of those: whether it is the game's own file that changed.
pub fn is_checked_before_file_changed(reason: &str) -> bool {
    (reason.strip_prefix(CHECKED_BEFORE)).is_some_and(|rest| rest.starts_with(FILE_CHANGED))
}

/// Of those: whether the last answer was an exact match and the file is not
/// known to have changed.
pub fn is_checked_before_verified(reason: &str) -> bool {
    reason.strip_prefix(CHECKED_BEFORE).is_some_and(|rest| {
        [LISTS_CHANGED, NOT_CONFIRMED]
            .iter()
            .any(|why| (rest.strip_prefix(why)).is_some_and(|last| last.starts_with(WAS_VERIFIED)))
    })
}

/// Starts the reason for a game that is verified by an older revision of its
/// list. It keeps its name until the check with the list in use now: new names
/// come only from lists in use.
pub const VERIFIED_BY_OLDER: &str = "Verified by an earlier revision of its catalogue";

/// Whether `reason` is that of a game verified by an older revision.
pub fn is_verified_by_older(reason: &str) -> bool {
    reason.starts_with(VERIFIED_BY_OLDER)
}

/// Whether a check is what this game waits for: its first, or the next one.
pub fn waits_for_a_check(reason: &str) -> bool {
    reason == NO_VERIFIED_NAME || is_checked_before(reason)
}

/// What a game verified by an older revision of its list is told.
fn verified_by_older(
    saved: Option<&crate::dat::library_identity_summary::PersistedLibraryDatIdentity>,
    game: &RuleGame,
    date: &str,
) -> String {
    let named = saved.and_then(|saved| {
        let whole = saved.archive_member.is_some() || !saved.disc_members.is_empty();
        let rom = saved.canonical.canonical_rom_name.as_deref();
        let title = saved.canonical.canonical_dat_name.as_deref()?;
        Some(crate::dat::release_names::file_stem_for(
            title,
            rom.filter(|_| !whole),
        ))
    });
    // It already has the name that revision gives it.
    if named.is_some() && named.as_deref() == game.path.file_stem().and_then(|stem| stem.to_str()) {
        return NAME_UNCHANGED.into();
    }
    let list = saved.map_or_else(String::new, |saved| {
        let revision = (saved.source.source_revision.as_deref())
            .map_or_else(String::new, |revision| format!(", {revision}"));
        format!(" ({}{revision})", saved.source.source_name)
    });
    format!(
        "{VERIFIED_BY_OLDER}{list}, checked {date}. It is checked again with the catalogue in use now, and keeps its name until then."
    )
}

/// What the game's saved checks say when none of them names it: the current
/// "not in any catalogue", or the last answer from before its lists or its
/// file changed. `None` for a game never checked. `note` is its last check
/// that saved no result, when that was an answer about this very file;
/// `several_lists` says whether its system's checks ask more than one list
/// (asked only where that decides, as telling it can take a while).
fn saved_answer(
    database: &crate::Database,
    archive_id: i64,
    game: &RuleGame,
    catalogues: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    note: Option<crate::dat::reaudit::CheckedWithoutResult>,
    several_lists: impl FnOnce() -> bool,
) -> Option<String> {
    use crate::database::SavedDatEvidenceStatus as S;
    let day = |at: &str| at.chars().take(10).collect::<String>();
    let rows = database
        .saved_dat_evidence_status_for(catalogues, archive_id)
        .ok()?;
    let verified =
        |row: &crate::database::SavedDatEvidenceRow| row.saved_verdict == "verified_single_match";
    let current_match = rows
        .iter()
        .any(|row| row.status == S::Current && verified(row));
    let by_older = rows.iter().find(|row| {
        matches!(row.status, S::OlderRevision | S::OlderRevisionUnconfirmed) && verified(row)
    });
    if !current_match && let Some(row) = by_older {
        let saved = database
            .library_dat_identity_for_item(archive_id, &row.dat_source_id)
            .ok()
            .flatten();
        return Some(verified_by_older(
            saved.as_ref(),
            game,
            &day(&row.audited_at),
        ));
    }
    if !current_match
        && let Some(date) = rows
            .iter()
            .filter(|row| row.status == S::Current && row.saved_verdict == "no_match")
            .map(|row| day(&row.audited_at))
            .max()
    {
        // One list's answer, and its system has several now: the others were
        // never asked, so it is checked again. A game on network storage is
        // not read by itself, so its answer stays.
        let others_wait = !matches!(database.catalogue_set_no_match_for(archive_id), Ok(Some(_)))
            && !crate::identity_source::hashing::is_remote(&game.path)
            && several_lists();
        return Some(if others_wait {
            format!(
                "{CHECKED_BEFORE}{LISTS_CHANGED}the list there was did not have it (checked {date})."
            )
        } else {
            checked_not_listed(&date)
        });
    }
    // A current match that gives no name stays what it was: not this.
    if rows.iter().any(|row| row.status == S::Current) {
        return None;
    }
    // The match first, whichever list it came from: it is the better answer.
    let matched = rows
        .iter()
        .filter(|row| verified(row) && !matches!(row.status, S::DoesNotApply | S::FileUnavailable))
        .max_by(|a, b| a.audited_at.cmp(&b.audited_at));
    if let Some(row) = matched {
        let list = database
            .library_dat_identities_for_item(archive_id)
            .ok()
            .and_then(|saved| {
                (saved.into_iter()).find(|saved| saved.source.source_id == row.dat_source_id)
            });
        // A list that is gone is judged before its file is looked at.
        let changed = row.status == S::FileChanged
            || (row.status == S::CatalogueUnavailable
                && list.as_ref().is_some_and(|saved| {
                    matches!(
                        saved.file_state_for_path(&game.path),
                        crate::dat::library_identity_summary::DiscFileState::Changed(_)
                    )
                }));
        let why = if changed {
            FILE_CHANGED
        } else if matches!(row.status, S::CatalogueChanged | S::CatalogueUnavailable) {
            LISTS_CHANGED
        } else {
            NOT_CONFIRMED
        };
        let by = list.map_or_else(String::new, |saved| {
            let revision = (saved.source.source_revision)
                .map_or_else(String::new, |revision| format!(", {revision}"));
            format!(" by {}{revision}", saved.source.source_name)
        });
        return Some(format!(
            "{CHECKED_BEFORE}{why}{WAS_VERIFIED}{by} (checked {}).",
            day(&row.audited_at)
        ));
    }
    let none_had_it = |why: &str, date: &str| {
        Some(format!(
            "{CHECKED_BEFORE}{why}none of the lists had it (checked {date})."
        ))
    };
    // The other answers, the newest of them.
    let older = rows
        .iter()
        .filter_map(|row| {
            let why = match row.status {
                S::FileChanged => FILE_CHANGED,
                S::CatalogueChanged => LISTS_CHANGED,
                S::CatalogueUnavailable if row.about_its_system => LISTS_CHANGED,
                S::MissingProof | S::ContentUnconfirmed => NOT_CONFIRMED,
                _ => return None,
            };
            Some((day(&row.audited_at), why, row.saved_verdict == "no_match"))
        })
        .max();
    let in_no_list = database
        .catalogue_set_no_match_for(archive_id)
        .ok()
        .flatten()
        .filter(|record| {
            crate::canonical_platform_for_alias(&game.platform)
                .is_some_and(|platform| platform == record.platform)
                && record.is_of_this_file(&game.path, record.facts.audited_hashes.size_bytes)
        });
    if let Some(record) = in_no_list {
        return none_had_it(LISTS_CHANGED, &day(&record.checked_at));
    }
    if let Some(note) = note {
        return Some(format!(
            "{CHECKED_BEFORE}{LISTS_CHANGED}{} (checked {}).",
            crate::dat::collection_counts::plain_unsettled_reason(&note.reason),
            note.date
        ));
    }
    match older? {
        (date, why, true) => none_had_it(why, &date),
        (date, why, false) => Some(format!(
            "{CHECKED_BEFORE}{why}the lists could not settle it (checked {date})."
        )),
    }
}

/// Starts the reason for a game whose name the person has to choose.
pub const NAME_OPEN: &str = "The catalogues do not settle this game's name. Choose one below.";

/// Starts the reason for the second of two games that would get one name.
pub const SAME_NAME_IN_LIST: &str = "Another game in this list would also be named";

/// Why a row of the Rename page is not renamed, as a kind the page can group
/// and count ("212 already exist under the catalogue name"). Read from the
/// row's reason, which is always made from the same constants, so the kind
/// and the words cannot drift apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SkipKind {
    /// The file already has the name the rule gives it.
    AlreadyNamed,
    /// No current, proved catalogue match: never checked, or something
    /// changed since. A check (or a suggestion) is what helps.
    NoVerifiedName,
    /// Checked before; its lists or its file changed since, so it is checked
    /// again.
    CheckedBefore,
    /// Checked, and no catalogue of its system could settle it.
    NoCatalogueListsIt,
    /// The catalogues disagree about the name: the person chooses one.
    NameOpen,
    /// Another file already has the new name (often a correctly named copy
    /// of the same game: a duplicate). Nothing is overwritten.
    DestinationExists,
    /// The new name is held by a file with exactly the same bytes: an extra
    /// copy of a game already named correctly. Left as it is; not a decision.
    ExtraCopy,
    /// A file whose name differs from the new name only by case exists.
    CaseOnly,
    /// Another game in the same list would get the same name.
    SameNameInList,
    /// The renamed save would take a name another game uses for its saves.
    SaveNameTaken,
    /// A 7z or RAR file that keeps its name: only its title changes.
    ArchiveTitleOnly,
    /// An arcade set: the file name is the set's name, kept by design.
    NamedBySet,
    /// The new name is held by a file of the same size that is too big to
    /// compare in the preview: possibly an extra copy, not proved.
    PossibleExtraCopy,
    /// Any other reason.
    Other,
}

/// The four kinds of game the Rename Games page and the CLI count apart
/// (owner 2027-01-01), plus what is ready and what needs nothing. Only
/// `NeedsDecision` is for the person to look at.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum RenameGroup {
    /// Can be renamed now.
    Ready,
    /// Nothing to do: already named, an extra copy left as it is, or an
    /// arcade set named by its set.
    LeftAsIs,
    /// Never checked: waits on identification.
    NotCheckedYet,
    /// Checked before, and waits to be checked again.
    CheckedBefore,
    /// The file cannot be renamed on disk here (inside an archive mount,
    /// read-only storage, a format not renamed): only its title can change.
    CannotRenameHere,
    /// The file keeps its name by design; its library title can change.
    TitleOnly,
    /// Checked against the installed lists and not named by them (in no
    /// list, or nothing they say settles it): another list can change that,
    /// another check cannot. Nothing to decide.
    CheckedNoMatch,
    /// A real conflict, or lists that disagree: the person decides.
    NeedsDecision,
}

impl SkipKind {
    /// The group a skipped row belongs to, from its reason's words for the
    /// kinds that carry no refusal of their own.
    pub fn group(self, reason: &str) -> RenameGroup {
        match self {
            SkipKind::AlreadyNamed | SkipKind::ExtraCopy | SkipKind::NamedBySet => {
                RenameGroup::LeftAsIs
            }
            SkipKind::NoVerifiedName => RenameGroup::NotCheckedYet,
            SkipKind::CheckedBefore => RenameGroup::CheckedBefore,
            SkipKind::ArchiveTitleOnly => {
                if [
                    IN_COLLECTION_ARCHIVE,
                    SPLIT_PACKAGE_ROW,
                    COMPRESSED_SWITCH_ROW,
                ]
                .contains(&reason)
                {
                    RenameGroup::CannotRenameHere
                } else {
                    RenameGroup::TitleOnly
                }
            }
            SkipKind::NoCatalogueListsIt => {
                if is_checked_needs_choice(reason) {
                    RenameGroup::NeedsDecision
                } else if is_checked_several_entries(reason) {
                    RenameGroup::TitleOnly
                } else {
                    RenameGroup::CheckedNoMatch
                }
            }
            SkipKind::NameOpen
            | SkipKind::DestinationExists
            | SkipKind::PossibleExtraCopy
            | SkipKind::CaseOnly
            | SkipKind::SameNameInList
            | SkipKind::SaveNameTaken => RenameGroup::NeedsDecision,
            SkipKind::Other => {
                if keeps_its_file_name(reason) {
                    if [
                        IN_COLLECTION_ARCHIVE,
                        SPLIT_PACKAGE_ROW,
                        COMPRESSED_SWITCH_ROW,
                    ]
                    .contains(&reason)
                    {
                        RenameGroup::CannotRenameHere
                    } else {
                        RenameGroup::TitleOnly
                    }
                } else {
                    RenameGroup::NeedsDecision
                }
            }
        }
    }
}

impl SkipKind {
    /// The kind of a reason a row gives for not being renamed.
    pub fn of_reason(reason: &str) -> SkipKind {
        if reason == NAME_UNCHANGED {
            SkipKind::AlreadyNamed
        } else if reason == ARCADE_SET_NAMED_ROW {
            SkipKind::NamedBySet
        } else if reason.starts_with(NO_VERIFIED_NAME) {
            SkipKind::NoVerifiedName
        } else if is_checked_before(reason) {
            SkipKind::CheckedBefore
        } else if reason.starts_with(CHECKED_NO_ANSWER) {
            SkipKind::NoCatalogueListsIt
        } else if reason.starts_with(NAME_OPEN) {
            SkipKind::NameOpen
        } else if reason.starts_with(SAME_NAME_IN_LIST) {
            SkipKind::SameNameInList
        } else if is_verified_by_older(reason)
            || reason.starts_with(KEEPS_ITS_NAME_ROW)
            || reason.contains(crate::dat::rename_policy::KEEPS_ITS_NAME_WHY)
        {
            SkipKind::ArchiveTitleOnly
        } else {
            SkipKind::Other
        }
    }
}

impl RuleRow {
    /// Why this row is not renamed; `None` when it can be.
    pub fn skip_kind(&self) -> Option<SkipKind> {
        use super::game_rename::RefusalKind;
        use super::model::ConflictKind;
        let reason = self.preview.as_ref().err()?;
        Some(match self.refusal {
            Some(RefusalKind::Conflict(ConflictKind::DestinationExists)) => {
                SkipKind::DestinationExists
            }
            Some(RefusalKind::Conflict(
                ConflictKind::CaseOnlyExists | ConflictKind::CaseOnlyInPlan,
            )) => SkipKind::CaseOnly,
            Some(RefusalKind::Conflict(ConflictKind::SameNameInPlan)) => SkipKind::SameNameInList,
            Some(RefusalKind::ExtraCopy) => SkipKind::ExtraCopy,
            Some(RefusalKind::PossibleExtraCopy) => SkipKind::PossibleExtraCopy,
            Some(RefusalKind::SaveNameTaken) => SkipKind::SaveNameTaken,
            Some(RefusalKind::TitleOnly(_)) => SkipKind::ArchiveTitleOnly,
            // This page's own reasons: its own words, defined beside it.
            None => SkipKind::of_reason(reason),
        })
    }
}

/// One extra copy: `copy` holds exactly the bytes of `kept`, which already
/// has the name the rule wants. Both stay as they are.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExtraCopy {
    pub kept: std::path::PathBuf,
    pub copy: std::path::PathBuf,
    pub size: u64,
}

impl RuleRow {
    /// Which of the counted groups this row is in (the words of the reason
    /// decide only for the rows that carry no refusal of their own).
    pub fn group(&self) -> RenameGroup {
        match (&self.preview, self.skip_kind()) {
            (Ok(_), _) => RenameGroup::Ready,
            (Err(reason), Some(kind)) => kind.group(reason),
            (Err(_), None) => RenameGroup::NeedsDecision,
        }
    }

    /// The extra copy this row is, when it is one: the kept file is the one
    /// that has the wanted name, and both files are compared again now. READS
    /// FILES: call it on a worker, never while a page draws.
    pub fn extra_copy(&self) -> Option<ExtraCopy> {
        if self.refusal != Some(super::game_rename::RefusalKind::ExtraCopy) {
            return None;
        }
        let kept = self.kept_file()?;
        // The kept file is named only if it is, right now, a different file
        // with exactly these bytes: never a name nobody compared.
        if !super::game_rename::same_bytes_elsewhere(&self.source, &kept) {
            return None;
        }
        Some(ExtraCopy {
            kept,
            copy: self.source.clone(),
            size: std::fs::metadata(&self.source).map_or(0, |meta| meta.len()),
        })
    }

    /// The pair of a row whose wanted name is held by a file of the same size
    /// that is too big to compare here: a CANDIDATE for Duplicates to read,
    /// never called a copy. Reads no file contents (sizes only).
    pub fn possible_extra_copy(&self) -> Option<ExtraCopy> {
        if self.refusal != Some(super::game_rename::RefusalKind::PossibleExtraCopy) {
            return None;
        }
        let kept = self.kept_file()?;
        Some(ExtraCopy {
            kept,
            copy: self.source.clone(),
            size: std::fs::metadata(&self.source).map_or(0, |meta| meta.len()),
        })
    }

    /// The file that already has the wanted name: beside the source, the
    /// proposed name with the source's own extension.
    fn kept_file(&self) -> Option<std::path::PathBuf> {
        let proposed = self.proposed.as_ref()?;
        let mut name = std::ffi::OsString::from(&proposed.stem);
        if let Some(extension) = self.source.extension() {
            name.push(".");
            name.push(extension);
        }
        Some(self.source.with_file_name(name))
    }
}

/// Every extra copy among the rows, in row order. READS FILES: each row's two
/// files are compared byte for byte again, so call it on a worker, never while
/// a page draws. To only count the extra copies, count the rows whose
/// `refusal` is `RefusalKind::ExtraCopy`: that reads nothing.
pub fn extra_copies<'a>(rows: impl IntoIterator<Item = &'a RuleRow>) -> Vec<ExtraCopy> {
    rows.into_iter().filter_map(RuleRow::extra_copy).collect()
}

/// How many rows are not renamed, by kind, most first (then by kind). Pure:
/// call it once on the worker.
pub fn group_skips<'a>(rows: impl IntoIterator<Item = &'a RuleRow>) -> Vec<(SkipKind, usize)> {
    let mut counts: HashMap<SkipKind, usize> = HashMap::new();
    for kind in rows.into_iter().filter_map(RuleRow::skip_kind) {
        *counts.entry(kind).or_default() += 1;
    }
    let mut out: Vec<_> = counts.into_iter().collect();
    out.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    out
}

/// A game offered to a rule.
#[derive(Debug, Clone)]
pub struct RuleGame {
    pub path: std::path::PathBuf,
    pub title: String,
    pub platform: String,
}

/// Previews `source` for every game, read-only. Each row is the one-game
/// rename's own preview, so it refuses exactly what the one-game rename
/// refuses (saves that cannot be told apart, a name already taken, a disc
/// list naming the file, an arcade set); two games that would get the same
/// name are refused here too, the second one.
#[allow(clippy::too_many_arguments)]
pub fn preview_by_rule(
    database: &crate::Database,
    games: &[RuleGame],
    source: &NameSource,
    overrides: &HashMap<std::path::PathBuf, NameSource>,
    catalogues: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    generation: u64,
    save_locations: &super::game_rename::RetroArchSaveLocations,
    with_folder: bool,
) -> Vec<RuleRow> {
    preview_by_rule_with_control(
        database,
        games,
        source,
        overrides,
        catalogues,
        generation,
        save_locations,
        with_folder,
        None,
    )
}

/// [`preview_by_rule`] with progress and cancel: there is no cap on the
/// number of games. A cancelled preview returns the rows made so far.
#[allow(clippy::too_many_arguments)]
pub fn preview_by_rule_with_control(
    database: &crate::Database,
    games: &[RuleGame],
    source: &NameSource,
    overrides: &HashMap<std::path::PathBuf, NameSource>,
    catalogues: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    generation: u64,
    save_locations: &super::game_rename::RetroArchSaveLocations,
    with_folder: bool,
    control: Option<&PreviewControl>,
) -> Vec<RuleRow> {
    let mut all = Vec::with_capacity(games.len());
    preview_by_rule_streaming(
        database,
        games,
        source,
        overrides,
        catalogues,
        generation,
        save_locations,
        with_folder,
        control,
        &mut |chunk| all.extend(chunk),
    );
    all
}

/// Games previewed per chunk handed to the page.
pub const PREVIEW_CHUNK: usize = 200;

/// The preview built in chunks of [`PREVIEW_CHUNK`] rows: each full chunk is
/// handed to `sink` and dropped here, so this worker's memory stays bounded
/// whatever the number of games (no cap). Stops between games on cancel.
#[allow(clippy::too_many_arguments)]
pub fn preview_by_rule_streaming(
    database: &crate::Database,
    games: &[RuleGame],
    source: &NameSource,
    overrides: &HashMap<std::path::PathBuf, NameSource>,
    catalogues: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    generation: u64,
    save_locations: &super::game_rename::RetroArchSaveLocations,
    with_folder: bool,
    control: Option<&PreviewControl>,
    sink: &mut dyn FnMut(Vec<RuleRow>),
) {
    // A preview changes nothing, so every game's path lookup is answered from
    // one pass over the library instead of one table scan per game.
    let run = |sink: &mut dyn FnMut(Vec<RuleRow>)| {
        // A playlist-led disc set whose every disc is selected is one game,
        // named by its playlist.
        let led = super::run_cache::scoped(|| lead_disc_sets(games));
        super::run_cache::proposing();
        preview_by_rule_streaming_inner(
            database,
            &led,
            source,
            overrides,
            catalogues,
            generation,
            save_locations,
            with_folder,
            control,
            None,
            sink,
        )
    };
    if database
        .with_path_lookup(|| super::run_cache::scoped(|| run(&mut *sink)))
        .is_err()
    {
        run(sink);
    }
}

/// How long rows made again are held back at most.
const GIVE_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// Makes the rows of only the games in `wanted` again, from what is saved now.
/// `games` are all the games of the preview on show, in its order (one per
/// row), and `kept` the new places its other rows already take, so numbers in
/// a template and two games wanting one name come out as in a whole preview.
#[allow(clippy::too_many_arguments)]
pub fn preview_rows_again(
    database: &crate::Database,
    games: &[RuleGame],
    wanted: &std::collections::HashSet<std::path::PathBuf>,
    kept: std::collections::HashSet<std::path::PathBuf>,
    source: &NameSource,
    overrides: &HashMap<std::path::PathBuf, NameSource>,
    catalogues: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    generation: u64,
    save_locations: &super::game_rename::RetroArchSaveLocations,
    with_folder: bool,
    control: &PreviewControl,
    sink: &mut dyn FnMut(Vec<RuleRow>),
) {
    let run = |sink: &mut dyn FnMut(Vec<RuleRow>)| {
        super::run_cache::scoped(|| {
            super::run_cache::proposing();
            preview_by_rule_streaming_inner(
                database,
                games,
                source,
                overrides,
                catalogues,
                generation,
                save_locations,
                with_folder,
                Some(control),
                Some((wanted, kept.clone())),
                sink,
            )
        });
    };
    if database.with_path_lookup(|| run(&mut *sink)).is_err() {
        run(sink);
    }
}

/// Selected discs that a playlist (.m3u) names, when the selection holds EVERY
/// disc the playlist names, become one game: the playlist, which renames the
/// whole set (its discs, their tracks and the sheets' text) together. A disc
/// whose playlist has a disc that is not selected stays as it is and is
/// refused in words, as renaming it alone would stop the set launching.
fn lead_disc_sets(games: &[RuleGame]) -> Vec<RuleGame> {
    use super::disc_sets::{SheetKind, is_plain_reference, read_references, sheet_kind};
    let selected: std::collections::HashSet<&Path> =
        games.iter().map(|game| game.path.as_path()).collect();
    let mut taken: std::collections::HashMap<std::path::PathBuf, Option<std::path::PathBuf>> =
        Default::default();
    let mut emitted: std::collections::HashSet<std::path::PathBuf> = Default::default();
    let mut out = Vec::with_capacity(games.len());
    for game in games {
        let (Some(folder), Some(name)) = (game.path.parent(), game.path.file_name()) else {
            out.push(game.clone());
            continue;
        };
        if sheet_kind(&game.path) == Some(SheetKind::Playlist) {
            out.push(game.clone());
            continue;
        }
        let name = name.to_string_lossy().to_lowercase();
        let Ok(sidecars) = super::run_cache::sidecars(folder) else {
            out.push(game.clone());
            continue;
        };
        let playlists: Vec<&std::path::PathBuf> = sidecars
            .iter()
            .filter(|(path, text)| {
                sheet_kind(path) == Some(SheetKind::Playlist) && text.contains(&name)
            })
            .map(|(path, _)| path)
            .collect();
        let [playlist] = playlists.as_slice() else {
            out.push(game.clone());
            continue;
        };
        let covered = taken.entry((*playlist).clone()).or_insert_with(|| {
            let references = read_references(playlist, SheetKind::Playlist).ok()?;
            let mut all = !references.is_empty();
            for reference in &references {
                all &= is_plain_reference(reference)
                    && selected.contains(folder.join(reference).as_path());
            }
            all.then(|| (*playlist).clone())
        });
        match covered {
            Some(top) => {
                if emitted.insert(top.clone()) {
                    out.push(RuleGame {
                        path: top.clone(),
                        title: game.title.clone(),
                        platform: game.platform.clone(),
                    });
                }
            }
            None => out.push(game.clone()),
        }
    }
    out
}

/// Reads, ahead of the preview, the saved evidence of the games it has yet to
/// reach, so the preview's own reads find those pages already in memory. A
/// preview of thousands of games spent most of its time waiting for scattered
/// reads of a large library one at a time; a few readers wait together.
/// Results are discarded and nothing is written; a reader that cannot open the
/// library simply does nothing.
struct SavedChecksReadAhead {
    at: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    readers: Vec<std::thread::JoinHandle<()>>,
}

impl SavedChecksReadAhead {
    /// Below this many games the preview is quick without it.
    const WORTH_IT: usize = 300;
    const READERS: usize = 3;
    /// The first game read ahead is this far past the preview.
    const LEAD: usize = 20;
    /// No reader goes further ahead than this, so what it read is still in
    /// memory when the preview arrives.
    const MAX_AHEAD: usize = 600;

    fn start(database: &crate::Database, games: &[RuleGame]) -> Option<Self> {
        use std::sync::atomic::{AtomicBool, AtomicUsize};
        if games.len() < Self::WORTH_IT {
            return None;
        }
        let paths: std::sync::Arc<Vec<std::path::PathBuf>> =
            std::sync::Arc::new(games.iter().map(|game| game.path.clone()).collect());
        let at = std::sync::Arc::new(AtomicUsize::new(0));
        let stop = std::sync::Arc::new(AtomicBool::new(false));
        let cursor = std::sync::Arc::new(AtomicUsize::new(Self::LEAD));
        let readers = (0..Self::READERS)
            .map(|_| {
                let (path, paths, at, stop, cursor) = (
                    database.path().to_path_buf(),
                    paths.clone(),
                    at.clone(),
                    stop.clone(),
                    cursor.clone(),
                );
                std::thread::spawn(move || {
                    use std::sync::atomic::Ordering::Relaxed;
                    let Ok(database) = crate::Database::open_read_only(&path) else {
                        return;
                    };
                    let none = HashMap::new();
                    while !stop.load(Relaxed) {
                        let next = cursor.fetch_add(1, Relaxed);
                        if next >= paths.len() {
                            return;
                        }
                        // Not too far ahead: wait for the preview to come on.
                        while next > at.load(Relaxed) + Self::MAX_AHEAD && !stop.load(Relaxed) {
                            std::thread::sleep(std::time::Duration::from_millis(20));
                        }
                        // The preview is already past it: nothing to warm.
                        if next < at.load(Relaxed) {
                            continue;
                        }
                        if let Ok(Some(id)) =
                            database.find_archive_id_by_absolute_path(&paths[next])
                        {
                            let _ = database.library_dat_identities_for_item(id);
                            let _ = database.dat_name_decision(id, &none);
                        }
                    }
                })
            })
            .collect();
        Some(Self { at, stop, readers })
    }

    fn reached(&self, index: usize) {
        self.at.store(index, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Drop for SavedChecksReadAhead {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        for reader in self.readers.drain(..) {
            let _ = reader.join();
        }
    }
}

/// A system's present choice of catalogues, as [`current_choice_in`] gives it.
///
/// [`current_choice_in`]: crate::dat::reaudit::current_choice_in
type SystemChoice = Option<(String, String)>;
/// A system, and whether the choice is the one for its packages: those are
/// compared with more lists than its discs.
type ChoiceKey = (String, bool);
/// Works the choice out for a system and a game of it; gives up when the flag
/// is set.
type ChoiceOf = dyn Fn(&str, &Path, &std::sync::atomic::AtomicBool) -> SystemChoice + Send + Sync;

/// What each system's checks use now, each worked out once. Telling it reads
/// every catalogue of the system, seconds for a large one: for a long list it
/// is done beside the preview, in the order the systems come, so that the
/// games do not stand still for it. Asked before it is ready, the preview
/// waits for that one system only.
struct SystemChoices {
    of: std::sync::Arc<HashMap<ChoiceKey, std::sync::OnceLock<SystemChoice>>>,
    work_out: std::sync::Arc<ChoiceOf>,
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    beside: Option<std::thread::JoinHandle<()>>,
}

impl SystemChoices {
    /// `noted` are the files whose last check ended without a result: only
    /// their systems are asked for.
    fn start(
        games: &[RuleGame],
        noted: &std::collections::HashSet<&Path>,
        work_out: std::sync::Arc<ChoiceOf>,
    ) -> Self {
        let mut of = HashMap::new();
        let mut systems = Vec::new();
        for game in games {
            if !noted.contains(game.path.as_path()) {
                continue;
            }
            let key = Self::key(&game.platform, &game.path);
            if !of.contains_key(&key) {
                of.insert(key.clone(), std::sync::OnceLock::new());
                systems.push((key, game.path.clone()));
            }
        }
        let mut choices = Self {
            of: std::sync::Arc::new(of),
            work_out,
            stop: Default::default(),
            beside: None,
        };
        if games.len() >= SavedChecksReadAhead::WORTH_IT && !systems.is_empty() {
            let (of, work_out, stop) = (
                choices.of.clone(),
                choices.work_out.clone(),
                choices.stop.clone(),
            );
            choices.beside = Some(std::thread::spawn(move || {
                for (key, path) in systems {
                    if stop.load(std::sync::atomic::Ordering::Relaxed) {
                        return;
                    }
                    of[&key].get_or_init(|| work_out(&key.0, &path, &stop));
                }
            }));
        }
        choices
    }

    fn key(system: &str, path: &Path) -> ChoiceKey {
        let packages = crate::dat::reaudit::asks_package_lists(system, path);
        (system.to_owned(), packages)
    }

    fn get(&self, system: &str, path: &Path) -> SystemChoice {
        match self.of.get(&Self::key(system, path)) {
            Some(choice) => choice
                .get_or_init(|| (self.work_out)(system, path, &self.stop))
                .clone(),
            None => (self.work_out)(system, path, &self.stop),
        }
    }
}

impl Drop for SystemChoices {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Relaxed);
        if let Some(beside) = self.beside.take() {
            let _ = beside.join();
        }
    }
}

/// The name the person chose for this game, while the file is still the one
/// they chose it for. It is used like a typed name: their word, never a
/// verified identity, and under every check a typed name passes. Asked for
/// one game at a time, so no other game's file is looked at. An answer that
/// cannot be read is not used: the game is asked about as before.
fn chosen_name(database: &crate::Database, id: i64, path: &Path) -> Option<String> {
    // Returned only while the file there is the one the names were noted for.
    let saved = database.name_candidates(id).ok().flatten()?;
    if saved.path != path {
        return None;
    }
    let name = saved.chosen()?.entry_name.as_str();
    // A list that names the file itself: the rename keeps the extension.
    let extension = path.extension().and_then(|extension| extension.to_str());
    let stem = extension
        .and_then(|extension| {
            let at = name.len().checked_sub(extension.len() + 1)?;
            let (stem, end) = (name.get(..at)?, name.get(at..)?);
            (end.starts_with('.') && end[1..].eq_ignore_ascii_case(extension)).then_some(stem)
        })
        .unwrap_or(name);
    Some(stem.to_owned())
}

#[allow(clippy::too_many_arguments)]
fn preview_by_rule_streaming_inner(
    database: &crate::Database,
    games: &[RuleGame],
    source: &NameSource,
    overrides: &HashMap<std::path::PathBuf, NameSource>,
    catalogues: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    generation: u64,
    save_locations: &super::game_rename::RetroArchSaveLocations,
    with_folder: bool,
    control: Option<&PreviewControl>,
    only: Option<(
        &std::collections::HashSet<std::path::PathBuf>,
        std::collections::HashSet<std::path::PathBuf>,
    )>,
    sink: &mut dyn FnMut(Vec<RuleRow>),
) {
    use std::sync::atomic::Ordering;
    let (wanted, mut taken) = match only {
        Some((wanted, kept)) => (Some(wanted), kept),
        None => (None, Default::default()),
    };
    let mut rows = Vec::with_capacity(PREVIEW_CHUNK);
    let mut blocked: Vec<(RuleRow, std::path::PathBuf)> = Vec::new();
    let mut given_at = std::time::Instant::now();
    // Read once for the whole list. When it cannot be read, a game with no
    // verified name is simply said to be waiting for a check, as before.
    let checked = crate::dat::reaudit::CheckedWithoutResultIndex::load(database).ok();
    // What each system's checks use now, asked once per system and only for a
    // game whose last check ended without a result (never in a test build,
    // which must not read the person's catalogue list).
    let present = if cfg!(test) {
        None
    } else {
        crate::dat::reaudit::ReauditCatalogues::load_default().ok()
    };
    let noted = (checked.as_ref()).map_or_else(Default::default, |checked| checked.paths());
    let installed = catalogues.clone();
    let built = std::sync::OnceLock::new();
    let choices = SystemChoices::start(
        games,
        &noted,
        std::sync::Arc::new(move |system, path, stop| {
            let present = present.as_ref()?;
            // The caller's list of installed catalogues is the one this would
            // build again (validating and digesting each): reused, or built
            // once where the caller has none.
            let configured = if installed.is_empty() {
                built.get_or_init(|| present.configured())
            } else {
                &installed
            };
            crate::dat::reaudit::current_choice_in(present, configured, system, path, Some(stop))
        }),
    );
    let choice_now = |system: &str, path: &Path| choices.get(system, path);
    let mut several_lists: HashMap<ChoiceKey, bool> = HashMap::new();
    let read_ahead = match wanted {
        None => SavedChecksReadAhead::start(database, games),
        Some(_) => None,
    };
    // Only a template can put a title into a file name.
    let automatic = match source {
        NameSource::Catalogue => Default::default(),
        _ => crate::automatic_titles::TitleFacts::beside(database.path()),
    };
    let mut slowest = SlowestGames::default();
    super::game_rename::take_preview_times();
    super::game_rename::take_compared();
    let mut queries = database.saved_check_queries().ok();
    for (index, game) in games.iter().enumerate() {
        if let Some(ahead) = &read_ahead {
            ahead.reached(index);
        }
        if let Some(control) = control {
            while control.paused.load(Ordering::Relaxed) && !control.cancel.load(Ordering::Relaxed)
            {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            if control.cancel.load(Ordering::Relaxed) {
                break;
            }
            control.done.store(index, Ordering::Relaxed);
            if let Ok(mut in_hand) = control.in_hand.lock() {
                *in_hand = Some((game.path.clone(), std::time::Instant::now()));
            }
        }
        let mut clock = GameClock::start();
        if wanted.is_some_and(|wanted| !wanted.contains(&game.path)) {
            continue;
        }
        let current = game
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let id = database.find_archive_id_by_absolute_path(&game.path);
        let id = id.ok().flatten();
        if let (Some(control), Some(id)) = (control, id)
            && let Ok(mark) = (queries.as_mut()).map_or_else(
                || database.dat_evidence_mark(id),
                |queries| queries.mark(id),
            )
            && let Ok(mut marks) = control.marks.lock()
        {
            marks.insert(game.path.clone(), mark);
        }
        // A read that failed is said as that, never as "no candidate".
        let (mut candidates, unread) =
            match id.map(|id| catalogue_candidates_read(database, id, &game.path, catalogues)) {
                Some(Ok(candidates)) => (candidates, None),
                Some(Err(error)) => (Vec::new(), Some(error)),
                None => (Vec::new(), None),
            };
        clock.mark(Step::SavedChecks);
        // Asked without a candidate too, for the reason: only a software list
        // may have verified the game, and checking it again changes nothing.
        let asked = !candidates.is_empty() || matches!(source, NameSource::Catalogue);
        let agreed = match id.filter(|_| asked) {
            _ if unread.is_some() => Err(format!(
                "The saved check could not be read ({})",
                unread.unwrap_or_default()
            )),
            None => Err(NO_VERIFIED_NAME.to_string()),
            Some(id) => match (queries.as_mut()).map_or_else(
                || database.dat_name_decision(id, catalogues),
                |queries| queries.name_decision(id, catalogues),
            ) {
                Ok(decision) => agreed_candidate(decision, &candidates),
                Err(error) => Err(format!("The saved check could not be read ({error})")),
            },
        };
        clock.mark(Step::NameDecision);
        // The preferred list's name is offered like the others.
        if let Ok(one) = &agreed
            && !candidates.iter().any(|other| other.stem == one.stem)
        {
            candidates.push(one.clone());
        }
        // A game that was checked and could not be settled is not "waiting for
        // a check": checking it again cannot change the answer.
        let agreed = match (agreed, id) {
            (Err(why), Some(id)) if why == NO_VERIFIED_NAME => {
                let noted = checked
                    .as_ref()
                    .and_then(|checked| {
                        checked.get_now(id, &game.path, &game.platform, &mut |platform| {
                            choice_now(platform, &game.path)
                        })
                    })
                    .filter(|note| note.settled);
                match noted {
                    // Only lists that disagree (or list it twice) leave a
                    // choice to the person: the shared reading of the note.
                    Some(note) => {
                        let plain =
                            crate::dat::collection_counts::plain_unsettled_reason(&note.reason);
                        if plain == crate::dat::collection_counts::REASON_DIFFERENT_NAMES {
                            Err(checked_needs_choice(&note.date))
                        } else if plain == crate::dat::collection_counts::REASON_LISTED_TWICE {
                            // Not a disagreement: several entries in one file.
                            Err(checked_several_entries(&note.date))
                        } else {
                            Err(checked_no_answer(&note.date))
                        }
                    }
                    // A current "none of them lists it" is an answer too,
                    // not a game waiting for a check.
                    // Nor is an answer from before its lists changed: it
                    // says what that was, and that it is checked again.
                    None => {
                        let before = (checked.as_ref())
                            .and_then(|checked| checked.get(id, &game.path))
                            .filter(|note| note.settled);
                        // Worked out once for a system, not once per game.
                        let several = || {
                            *several_lists
                                .entry(SystemChoices::key(&game.platform, &game.path))
                                .or_insert_with(|| {
                                    choice_now(&game.platform, &game.path)
                                        .is_some_and(|(key, _)| key.starts_with("catalogue-set:"))
                                })
                        };
                        Err(
                            saved_answer(database, id, game, catalogues, before, several)
                                .unwrap_or(why),
                        )
                    }
                }
            }
            (agreed, _) => agreed,
        };
        clock.mark(Step::EarlierCheckNote);
        // A name chosen for this one game (typed, or one of its candidates)
        // replaces the rule's result for it.
        let resolved;
        let mut catalogue_problem: Option<String> = None;
        let source = match overrides.get(&game.path) {
            Some(chosen) => chosen,
            None if matches!(source, NameSource::Catalogue) => match &agreed {
                Ok(one) => {
                    resolved = NameSource::Candidate(one.clone());
                    &resolved
                }
                // Only here: the last check still holds for this very file,
                // and all it left open is which of the names to use.
                Err(why) if is_checked_needs_choice(why) => {
                    match id.and_then(|id| chosen_name(database, id, &game.path)) {
                        Some(name) => {
                            resolved = NameSource::Typed(name);
                            &resolved
                        }
                        None => {
                            catalogue_problem = Some(why.clone());
                            source
                        }
                    }
                }
                Err(why) => {
                    catalogue_problem = Some(why.clone());
                    source
                }
            },
            None => source,
        };
        let own_name = (game.path.file_stem())
            .map(|stem| stem.to_string_lossy().into_owned())
            .unwrap_or_default();
        let proposed = match catalogue_problem {
            Some(problem) => Err(problem),
            None => source.propose(&NameInput {
                path: &game.path,
                // A title EmuWiz set by itself is only shown: a file name is
                // never made from it.
                title: if id.is_some_and(|id| automatic.is_automatic(id, &game.title)) {
                    own_name.as_str()
                } else {
                    &game.title
                },
                platform: &game.platform,
                position: index + 1,
            }),
        };
        // The kind of the rename's own refusal, when it refuses.
        let refused = std::cell::Cell::new(None);
        let (proposed, preview) = match proposed {
            Err(reason)
                if (waits_for_a_check(&reason) || reason.starts_with(CHECKED_NO_ANSWER))
                    && crate::dat::rename_policy::system_keeps_file_names(Some(
                        &game.platform[..],
                    )) =>
            {
                (None, Err(ARCADE_SET_NAMED_ROW.into()))
            }
            Err(reason) => (None, Err(reason)),
            // One state for every arcade set, its list's own set name included.
            Ok(None)
                if crate::dat::rename_policy::system_keeps_file_names(Some(&game.platform[..])) =>
            {
                (None, Err(ARCADE_SET_NAMED_ROW.into()))
            }
            Ok(None) => (None, Err(NAME_UNCHANGED.into())),
            Ok(Some(candidate))
                if control.is_some_and(|c| c.collection_mounts.covers(&game.path)) =>
            {
                (Some(candidate), Err(IN_COLLECTION_ARCHIVE.into()))
            }
            Ok(Some(candidate))
                if crate::dat::rename_policy::name_policy_by_name_for(
                    &game.path,
                    Some(&game.platform[..]),
                ) == crate::dat::rename_policy::NamePolicy::KeepsItsName
                    // The preview below asks for the evidence of one archive.
                    && !(crate::dat::single_archive_rename::may_ask(&game.path)
                        && !crate::dat::rename_policy::system_keeps_file_names(Some(
                            &game.platform[..],
                        ))) =>
            {
                let why =
                    if crate::dat::rename_policy::system_keeps_file_names(Some(&game.platform[..]))
                    {
                        ARCADE_KEEPS_ITS_NAME_ROW
                    } else {
                        kept_name_row(&game.path)
                    };
                (Some(candidate), Err(why.into()))
            }
            Ok(Some(candidate)) => {
                let file_only = || {
                    // A playlist or cue sheet renames with its whole disc set.
                    super::game_rename::preview_rename_refusal(
                        database,
                        &game.path,
                        &candidate.stem,
                        generation,
                        save_locations,
                        super::disc_sets::sheet_kind(&game.path).is_some(),
                    )
                    .map_err(|refusal| {
                        refused.set(refusal.kind);
                        match refusal.kind {
                            Some(super::game_rename::RefusalKind::TitleOnly(why)) => why.row(),
                            _ => refusal.reason,
                        }
                    })
                };
                // With "also rename the folder": a game that has a folder of
                // its own to itself moves with it; any other keeps its folder,
                // and the preview says why in words.
                let preview = if with_folder {
                    match super::game_rename::preview_game_folder_rename(
                        database,
                        &game.path,
                        &candidate.stem,
                        generation,
                        save_locations,
                    ) {
                        Ok(preview) => Ok(preview),
                        Err(reason) => file_only().map(|mut preview| {
                            preview
                                .notes
                                .push(format!("Its folder is kept as it is: {reason}"));
                            preview
                        }),
                    }
                } else {
                    file_only()
                }
                .and_then(|preview| {
                    if taken.insert(preview.destination.clone()) {
                        Ok(preview)
                    } else {
                        Err(format!(
                            "{SAME_NAME_IN_LIST} {}. Nothing was changed.",
                            preview.new_file_name
                        ))
                    }
                });
                (Some(candidate), preview)
            }
        };
        // A game refused only because another game of this list wears the
        // name it would take may be part of a ring that trades names: kept
        // back until the whole list is known (see [`super::swap_groups`]).
        let waits_for_a_ring = if wanted.is_none() && !with_folder {
            taken_by_a_file(&game.path, proposed.as_ref(), &preview)
        } else {
            None
        };
        clock.mark(Step::RenamePreview);
        slowest.note(index, &game.path, &clock);
        let row = RuleRow {
            source: game.path.clone(),
            title: game.title.clone(),
            current,
            proposed,
            candidates,
            agreed: agreed.ok(),
            refusal: preview.is_err().then(|| refused.get()).flatten(),
            preview,
        };
        if let Some(destination) = waits_for_a_ring {
            blocked.push((row, destination));
            continue;
        }
        rows.push(row);
        // Rows someone watches change are handed over as they are made.
        let waited = wanted.is_some() && given_at.elapsed() >= GIVE_EVERY;
        if rows.len() >= PREVIEW_CHUNK || waited {
            let began = std::time::Instant::now();
            sink(std::mem::take(&mut rows));
            slowest.handing_over += began.elapsed();
            given_at = std::time::Instant::now();
        }
    }
    if !blocked.is_empty() {
        rows.extend(resolve_rings(database, blocked, generation, save_locations));
    }
    if !rows.is_empty() {
        sink(rows);
    }
    if let Some(control) = control
        && let Ok(mut in_hand) = control.in_hand.lock()
    {
        *in_hand = None;
    }
    slowest.report(games.len());
}

/// What a preview does for one game, in the order it does it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    /// The game's record, its saved catalogue results and its candidates.
    SavedChecks,
    /// Which of the saved names the lists agree on.
    NameDecision,
    /// The note of an earlier check without a result, and (once per system)
    /// what that system's checks use now.
    EarlierCheckNote,
    /// The rename itself, looked at without changing anything: the file, the
    /// place it would take, its saves and the library's record.
    RenamePreview,
}

impl Step {
    fn words(self) -> &'static str {
        match self {
            Step::SavedChecks => "reading its saved catalogue results",
            Step::NameDecision => "reading which saved name applies",
            Step::EarlierCheckNote => "reading its earlier check and the system's catalogue list",
            Step::RenamePreview => "looking at the file, its new place, its saves and its record",
        }
    }
}

/// How long each step of one game took.
struct GameClock {
    began: std::time::Instant,
    last: std::time::Instant,
    steps: Vec<(Step, std::time::Duration)>,
}

impl GameClock {
    fn start() -> Self {
        let now = std::time::Instant::now();
        Self {
            began: now,
            last: now,
            steps: Vec::with_capacity(4),
        }
    }

    fn mark(&mut self, step: Step) {
        let now = std::time::Instant::now();
        self.steps.push((step, now - self.last));
        self.last = now;
    }

    fn total(&self) -> std::time::Duration {
        self.last - self.began
    }

    fn longest(&self) -> Option<(Step, std::time::Duration)> {
        self.steps.iter().copied().max_by_key(|(_, took)| *took)
    }
}

/// A game that took this long is said at once, with the time of day the log
/// gives it, so a stall can be set beside what else was saving then.
const SLOW_GAME: std::time::Duration = std::time::Duration::from_millis(500);
const SLOWEST_KEPT: usize = 10;

/// The slowest games of one preview, by what they were doing: an average
/// hides the one game a preview appears stuck on (owner 2027-01-01).
#[derive(Default)]
struct SlowestGames {
    games: Vec<(
        std::time::Duration,
        usize,
        std::path::PathBuf,
        Step,
        std::time::Duration,
    )>,
    all: std::time::Duration,
    by_step: [std::time::Duration; 4],
    /// What the page did with each batch before the next game was begun.
    handing_over: std::time::Duration,
}

impl SlowestGames {
    fn note(&mut self, index: usize, path: &Path, clock: &GameClock) {
        let total = clock.total();
        self.all += total;
        for (step, took) in &clock.steps {
            self.by_step[*step as usize] += *took;
        }
        let Some((step, took)) = clock.longest() else {
            return;
        };
        if total >= SLOW_GAME {
            log::info!(
                "rename preview: game {} took {:.1} s, {:.1} s of it {}: {}",
                index + 1,
                total.as_secs_f32(),
                took.as_secs_f32(),
                step.words(),
                path.display()
            );
        }
        if self.games.len() < SLOWEST_KEPT || self.games.last().is_some_and(|last| total > last.0) {
            self.games
                .push((total, index, path.to_path_buf(), step, took));
            self.games.sort_by_key(|game| std::cmp::Reverse(game.0));
            self.games.truncate(SLOWEST_KEPT);
        }
    }

    fn report(&self, games: usize) {
        if games < 50 {
            return;
        }
        log::info!(
            "rename preview: {games} games in {:.1} s of work: saved catalogue results {:.1} s, \
             name decision {:.1} s, earlier check and catalogue list {:.1} s, file, place, saves \
             and record {:.1} s",
            self.all.as_secs_f32(),
            self.by_step[Step::SavedChecks as usize].as_secs_f32(),
            self.by_step[Step::NameDecision as usize].as_secs_f32(),
            self.by_step[Step::EarlierCheckNote as usize].as_secs_f32(),
            self.by_step[Step::RenamePreview as usize].as_secs_f32(),
        );
        let [library, sidecars, saves, owners, plan, record, rest] =
            super::game_rename::take_preview_times();
        log::info!(
            "rename preview: of the last step: library {library:.1} s, files naming it \
             {sidecars:.1} s, saves {saves:.1} s, owners of the saves {owners:.1} s, file and \
             new place {plan:.1} s, record {record:.1} s, up to a refusal {rest:.1} s"
        );
        let (pairs, bytes) = super::game_rename::take_compared();
        log::info!(
            "rename preview: {pairs} pairs of files read to compare them, {} MB; rows handed to \
             the page in {:.1} s",
            bytes / 1_000_000,
            self.handing_over.as_secs_f32()
        );
        for (total, index, path, step, took) in &self.games {
            log::info!(
                "rename preview: slowest: game {} took {} ms, {} ms of it {}: {}",
                index + 1,
                total.as_millis(),
                took.as_millis(),
                step.words(),
                path.display()
            );
        }
    }
}

/// The path a refused game would take, when the only thing in its way is a
/// file already there under that name.
fn taken_by_a_file(
    source: &Path,
    proposed: Option<&CandidateName>,
    preview: &Result<super::game_rename::GameRenamePreview, String>,
) -> Option<std::path::PathBuf> {
    let why = preview.as_ref().err()?;
    if keeps_its_file_name(why) || !why.contains("already exists") {
        return None;
    }
    let name = super::game_rename::normalise_new_file_name(source, &proposed?.stem).ok()?;
    let destination = source.with_file_name(name);
    (destination != source && std::fs::symlink_metadata(&destination).is_ok())
        .then_some(destination)
}

/// Why games that would trade names do not, when one is a 7z or RAR.
pub const SWAP_WITH_ARCHIVE: &str = "This game and others in the folder would have to swap names, and EmuWiz cannot do that yet when one of them is a 7z or RAR file. Nothing was changed.";

/// The games kept back, with rings that trade names made ready as a group;
/// every other game keeps the reason it was refused for.
fn resolve_rings(
    database: &crate::Database,
    blocked: Vec<(RuleRow, std::path::PathBuf)>,
    generation: u64,
    save_locations: &super::game_rename::RetroArchSaveLocations,
) -> Vec<RuleRow> {
    use super::swap_groups::{FileStamp, SwapRole, preview_in_ring, rings};
    let wishes: Vec<(std::path::PathBuf, std::path::PathBuf)> = blocked
        .iter()
        .map(|(row, destination)| (row.source.clone(), destination.clone()))
        .collect();
    let mut rows: Vec<RuleRow> = blocked.into_iter().map(|(row, _)| row).collect();
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let (mut ready, mut refused, mut first_why) = (0, 0, None);
    for (number, ring) in rings(&wishes).iter().enumerate() {
        let name = format!("ring-{stamp}-{number}");
        let made: Result<Vec<_>, String> = ring
            .iter()
            .enumerate()
            .map(|(index, &at)| {
                let (source, destination) = &wishes[at];
                let seen = FileStamp::of(source).ok_or("The file cannot be seen.")?;
                let role = SwapRole {
                    ring: name.clone(),
                    index,
                    size: ring.len(),
                    seen,
                };
                preview_in_ring(
                    database,
                    source,
                    destination,
                    role,
                    generation,
                    save_locations,
                )
                .map(|preview| (at, preview))
            })
            .collect();
        match made {
            Ok(previews) => {
                ready += ring.len();
                for (at, preview) in previews {
                    rows[at].preview = Ok(preview);
                }
            }
            Err(why) => {
                refused += ring.len();
                first_why.get_or_insert(why);
                let archive =
                    |at: &usize| crate::dat::single_archive_rename::may_ask(&wishes[*at].0);
                if ring.iter().any(archive) {
                    for &at in ring {
                        rows[at].preview = Err(SWAP_WITH_ARCHIVE.into());
                    }
                }
            }
        }
    }
    if ready + refused > 0 {
        log::info!(
            "rename preview: {ready} games that trade names with others are ready to be renamed together; \
             {refused} more could not be{}",
            first_why.map_or_else(String::new, |why| format!(
                " (first reason: {})",
                why.chars().take(120).collect::<String>()
            ))
        );
    }
    rows
}

/// The previews a rule's reviewed rows would apply, with the person's
/// library-title choice already in them. This is what the person is shown,
/// what an approval is minted for ([`super::game_rename::approve_preview`]),
/// and what [`apply_by_rule`] applies. Rows whose preview was refused are
/// left out.
pub fn rule_previews(
    rows: &[RuleRow],
    keep_library_title: bool,
) -> Vec<super::game_rename::GameRenamePreview> {
    rows.iter()
        .filter_map(|row| row.preview.as_ref().ok().cloned())
        .map(|mut preview| {
            if keep_library_title {
                preview.keep_library_title();
            }
            preview
        })
        .collect()
}

/// Applies the approved previews as ONE journalled transaction with ONE Undo
/// in History: every game and all its saves are renamed together or not at
/// all. Returns the History transaction id. The approval must be for exactly
/// these previews (see [`rule_previews`]); they must share one library folder.
pub fn apply_by_rule(
    previews: &[super::game_rename::GameRenamePreview],
    approval: &super::game_rename::RenameApproval,
    database: &crate::Database,
    journal_dir: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    save_locations: &super::game_rename::RetroArchSaveLocations,
) -> Result<String, String> {
    apply_by_rule_in_group(
        previews,
        approval,
        database,
        journal_dir,
        cancel,
        save_locations,
        None,
    )
}

/// [`apply_by_rule`] as one step of a split bulk rename.
pub fn apply_by_rule_in_group(
    previews: &[super::game_rename::GameRenamePreview],
    approval: &super::game_rename::RenameApproval,
    database: &crate::Database,
    journal_dir: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    save_locations: &super::game_rename::RetroArchSaveLocations,
    group: Option<&super::game_rename::RenameGroup>,
) -> Result<String, String> {
    let refs: Vec<&super::game_rename::GameRenamePreview> = previews.iter().collect();
    super::game_rename::apply_game_rename_batch_in_group(
        &refs,
        approval,
        database,
        journal_dir,
        cancel,
        save_locations,
        group,
    )
    .map(|outcome| outcome.transaction.transaction_id)
}

/// [`apply_by_rule_in_group`], saying per game what a step that stopped
/// part-way left (a bulk rename stops there).
pub fn apply_by_rule_detailed(
    previews: &[super::game_rename::GameRenamePreview],
    approval: &super::game_rename::RenameApproval,
    database: &crate::Database,
    journal_dir: &Path,
    cancel: &std::sync::atomic::AtomicBool,
    save_locations: &super::game_rename::RetroArchSaveLocations,
    group: Option<&super::game_rename::RenameGroup>,
) -> Result<String, super::game_rename::BatchStopped> {
    let refs: Vec<&super::game_rename::GameRenamePreview> = previews.iter().collect();
    super::game_rename::apply_game_rename_batch_detailed(
        &refs,
        approval,
        database,
        journal_dir,
        cancel,
        save_locations,
        group,
    )
    .map(|outcome| outcome.transaction.transaction_id)
}

#[cfg(test)]
mod tests {
    /// The games stood still while a large system's catalogues were read.
    #[test]
    fn a_long_list_has_its_systems_catalogues_read_beside_it_and_once_each() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        use std::sync::{Arc, Mutex};
        // A PlayStation's packages have a choice of their own.
        let game = |n: usize| {
            let (platform, kind) = [
                ("PS3", "iso"),
                ("PS3", "pkg"),
                ("NES", "nes"),
                ("Arcade", "zip"),
            ][n % 4];
            let path = std::path::PathBuf::from(format!("/g/{n}.{kind}"));
            let platform = platform.to_owned();
            (path, platform)
        };
        let games: Vec<RuleGame> = (0..SavedChecksReadAhead::WORTH_IT)
            .map(game)
            .map(|(path, platform)| RuleGame {
                title: String::new(),
                path,
                platform,
            })
            .collect();
        // No arcade game was ever checked without a result.
        let noted = (games.iter().filter(|game| game.platform != "Arcade"))
            .map(|game| game.path.as_path())
            .collect();
        let here = std::thread::current().id();
        let worked_out = Arc::new(Mutex::new(Vec::new()));
        let waits = Arc::new(AtomicUsize::new(0));
        let (seen, done) = (worked_out.clone(), waits.clone());
        let choices = SystemChoices::start(
            &games,
            &noted,
            Arc::new(move |system, path, _| {
                let beside = std::thread::current().id() != here;
                let kind = path.extension().unwrap().to_str().unwrap().to_owned();
                seen.lock().unwrap().push((kind.clone(), beside));
                done.fetch_add(1, Ordering::SeqCst);
                Some((system.to_owned(), kind))
            }),
        );
        let started = std::time::Instant::now();
        while waits.load(Ordering::SeqCst) < 3 {
            assert!(started.elapsed() < std::time::Duration::from_secs(20));
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        for _ in 0..3 {
            for (system, kind) in [("PS3", "iso"), ("PS3", "pkg"), ("NES", "nes")] {
                let choice = choices.get(system, Path::new(&format!("/g/other.{kind}")));
                assert_eq!(choice, Some((system.to_owned(), kind.to_owned())));
            }
        }
        drop(choices);
        assert_eq!(
            *worked_out.lock().unwrap(),
            ["iso", "pkg", "nes"].map(|kind| (kind.to_owned(), true))
        );
        // A short list asks when it needs to.
        let choices = SystemChoices::start(
            &games[..3],
            &noted,
            Arc::new(move |_, _, _| {
                assert_eq!(std::thread::current().id(), here);
                None
            }),
        );
        assert_eq!(choices.get("PS3", Path::new("/g/0.iso")), None);
    }

    /// Every reason the Rename page gives is grouped under its own kind, and
    /// rows that can be renamed are not counted.
    #[test]
    fn games_that_would_swap_names_with_a_7z_say_so() {
        use super::super::game_rename::RefusalKind;
        use super::super::model::ConflictKind;
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Database::open_or_create(dir.path().join("library.sqlite3")).unwrap();
        let [one, two] = ["One.7z", "Two.7z"].map(|name| dir.path().join(name));
        let blocked = [(&one, &two), (&two, &one)].map(|(from, to)| {
            std::fs::write(from, b"x").unwrap();
            let row = RuleRow {
                source: from.clone(),
                title: "a".into(),
                current: "a".into(),
                proposed: None,
                candidates: Vec::new(),
                agreed: None,
                preview: Err("taken".into()),
                refusal: Some(RefusalKind::Conflict(ConflictKind::DestinationExists)),
            };
            (row, to.clone())
        });
        let rows = resolve_rings(&db, blocked.into(), 1, &Default::default());
        assert_eq!(rows.len(), 2);
        for row in rows {
            assert_eq!(row.preview.unwrap_err(), SWAP_WITH_ARCHIVE);
        }
    }

    #[test]
    fn an_extra_copy_names_the_kept_file_it_was_compared_with_and_only_that() {
        use super::super::game_rename::RefusalKind;
        let temp = tempfile::tempdir().unwrap();
        let kept = temp.path().join("Game (USA).gb");
        let copy = temp.path().join("Game copy.gb");
        let other = temp.path().join("Other.gb");
        std::fs::write(&kept, vec![3u8; 70_000]).unwrap();
        std::fs::write(&copy, vec![3u8; 70_000]).unwrap();
        std::fs::write(&other, vec![4u8; 70_000]).unwrap();
        let row = |source: &std::path::Path, refusal: Option<RefusalKind>| RuleRow {
            source: source.to_path_buf(),
            title: "Game".into(),
            current: "x".into(),
            proposed: Some(CandidateName {
                stem: "Game (USA)".into(),
                label: "catalogue".into(),
                status: CandidateStatus::Applicable,
                audited: None,
                disc_tracks: Vec::new(),
            }),
            candidates: Vec::new(),
            agreed: None,
            preview: Err("x".into()),
            refusal,
        };
        let rows = [
            row(&copy, Some(RefusalKind::ExtraCopy)),
            row(&other, Some(RefusalKind::ExtraCopy)),
            row(&copy, Some(RefusalKind::SaveNameTaken)),
        ];
        let found = extra_copies(&rows);
        assert_eq!(found.len(), 1, "a file that differs now is not named");
        assert_eq!(found[0].kept, kept);
        assert_eq!(found[0].copy, copy);
        assert_eq!(found[0].size, 70_000);
    }

    #[test]
    fn the_four_groups_keep_unchecked_unrenameable_title_only_and_real_decisions_apart() {
        use super::super::game_rename::RefusalKind;
        use super::super::model::ConflictKind;
        let row = |reason: &str, refusal: Option<RefusalKind>| RuleRow {
            source: "/games/a.gb".into(),
            title: "A".into(),
            current: "a".into(),
            proposed: None,
            candidates: Vec::new(),
            agreed: None,
            preview: Err(reason.into()),
            refusal,
        };
        let group = |reason: &str, refusal| row(reason, refusal).group();
        assert_eq!(group(NAME_UNCHANGED, None), RenameGroup::LeftAsIs);
        assert_eq!(group(ARCADE_SET_NAMED_ROW, None), RenameGroup::LeftAsIs);
        // A file that is several catalogue entries is not a disagreement and
        // not unmatched: its file name is kept, its title can change.
        let several = checked_several_entries("2027-01-01");
        assert!(is_checked_several_entries(&several) && !is_checked_needs_choice(&several));
        assert_eq!(group(&several, None), RenameGroup::TitleOnly);
        assert_eq!(
            group(&checked_needs_choice("2027-01-01"), None),
            RenameGroup::NeedsDecision
        );
        assert_eq!(
            group("x", Some(RefusalKind::ExtraCopy)),
            RenameGroup::LeftAsIs
        );
        assert_eq!(group(NO_VERIFIED_NAME, None), RenameGroup::NotCheckedYet);
        // Checked before is a group of its own, whatever changed since.
        for (why, file, verified) in [
            (LISTS_CHANGED, false, true),
            (NOT_CONFIRMED, false, true),
            (FILE_CHANGED, true, false),
        ] {
            let reason = format!("{CHECKED_BEFORE}{why}{WAS_VERIFIED} by A list, 2027.");
            assert_eq!(group(&reason, None), RenameGroup::CheckedBefore);
            assert!(waits_for_a_check(&reason));
            assert_eq!(is_checked_before_file_changed(&reason), file);
            assert_eq!(is_checked_before_verified(&reason), verified);
        }
        assert_eq!(
            group(IN_COLLECTION_ARCHIVE, None),
            RenameGroup::CannotRenameHere
        );
        assert_eq!(
            group(COMPRESSED_SWITCH_ROW, None),
            RenameGroup::CannotRenameHere
        );
        assert_eq!(group(KEEPS_ITS_NAME_ROW, None), RenameGroup::TitleOnly);
        assert_eq!(
            group(ARCADE_KEEPS_ITS_NAME_ROW, None),
            RenameGroup::TitleOnly
        );
        assert_eq!(
            group(
                "x",
                Some(RefusalKind::Conflict(ConflictKind::DestinationExists))
            ),
            RenameGroup::NeedsDecision
        );
        assert_eq!(
            group("x", Some(RefusalKind::PossibleExtraCopy)),
            RenameGroup::NeedsDecision,
            "a big same-size file is not called a copy until it is proved"
        );
        assert_eq!(group(CHECKED_NO_ANSWER, None), RenameGroup::CheckedNoMatch);
        assert_eq!(
            group(&checked_not_listed("2026-12-26"), None),
            RenameGroup::CheckedNoMatch
        );
        assert_eq!(
            group(&checked_needs_choice("2026-12-26"), None),
            RenameGroup::NeedsDecision,
            "only lists that disagree leave a choice"
        );
    }

    #[test]
    fn each_skip_reason_has_its_kind_and_groups_count_them() {
        use super::super::game_rename::RefusalKind;
        use super::super::model::ConflictKind;
        let cases = [
            (NAME_UNCHANGED.to_string(), SkipKind::AlreadyNamed),
            (NO_VERIFIED_NAME.to_string(), SkipKind::NoVerifiedName),
            (
                checked_no_answer("2026-12-15"),
                SkipKind::NoCatalogueListsIt,
            ),
            (
                checked_not_listed("2026-12-15"),
                SkipKind::NoCatalogueListsIt,
            ),
            (format!("{NAME_OPEN} (3 names)"), SkipKind::NameOpen),
            (format!("{SAME_NAME_IN_LIST} X."), SkipKind::SameNameInList),
            (KEEPS_ITS_NAME_ROW.to_string(), SkipKind::ArchiveTitleOnly),
            ("something new".to_string(), SkipKind::Other),
        ];
        for (reason, kind) in &cases {
            assert_eq!(SkipKind::of_reason(reason), *kind, "{reason}");
        }
        let row = |reason: &str, refusal: Option<RefusalKind>| RuleRow {
            source: "/g/a.z64".into(),
            title: "a".into(),
            current: "a.z64".into(),
            proposed: None,
            candidates: Vec::new(),
            agreed: None,
            preview: Err(reason.to_string()),
            refusal,
        };
        let exists = Some(RefusalKind::Conflict(ConflictKind::DestinationExists));
        let rows = vec![
            row(NAME_UNCHANGED, None),
            row(NO_VERIFIED_NAME, None),
            row(NAME_UNCHANGED, None),
            row("This rename cannot be done: a file has that name.", exists),
            row(
                "x",
                Some(RefusalKind::Conflict(ConflictKind::CaseOnlyExists)),
            ),
            row(
                "y",
                Some(RefusalKind::Conflict(ConflictKind::CaseOnlyInPlan)),
            ),
            row("z", Some(RefusalKind::SaveNameTaken)),
        ];
        assert_eq!(
            group_skips(&rows),
            vec![
                (SkipKind::AlreadyNamed, 2),
                (SkipKind::CaseOnly, 2),
                (SkipKind::NoVerifiedName, 1),
                (SkipKind::DestinationExists, 1),
                (SkipKind::SaveNameTaken, 1),
            ]
        );
    }

    /// A refusal keeps its group whatever its words say: rewording the
    /// sentence (as happened when the reasons were made plainer) changes
    /// nothing about how it is counted.
    #[test]
    fn rewording_a_refusal_keeps_its_group() {
        use super::super::game_rename::RefusalKind;
        use super::super::model::ConflictKind;
        let row = |reason: &str| RuleRow {
            source: "/g/a.z64".into(),
            title: "a".into(),
            current: "a.z64".into(),
            proposed: None,
            candidates: Vec::new(),
            agreed: None,
            preview: Err(reason.to_string()),
            refusal: Some(RefusalKind::Conflict(ConflictKind::CaseOnlyExists)),
        };
        let before = row("a file differing from the destination only by case exists");
        let after = row("Pac-Man.zip is already here; only capital letters differ.");
        assert_eq!(before.skip_kind(), Some(SkipKind::CaseOnly));
        assert_eq!(after.skip_kind(), before.skip_kind());
    }

    use super::*;

    fn input<'a>(path: &'a Path, position: usize) -> NameInput<'a> {
        NameInput {
            path,
            title: "My Title",
            platform: "SNES",
            position,
        }
    }

    fn stem(source: &NameSource, file: &str, position: usize) -> Option<String> {
        source
            .propose(&input(Path::new(file), position))
            .unwrap()
            .map(|c| c.stem)
    }

    #[test]
    fn a_rule_keeps_a_switch_update_apart_from_its_base_game() {
        let named = |source: &NameSource, file: &str, platform: &str| {
            source
                .propose(&NameInput {
                    platform,
                    ..input(Path::new(file), 1)
                })
                .unwrap()
                .map(|candidate| candidate.stem)
        };
        let title = NameSource::Template("{title}".into());
        let base = "My Title x [0100AAAAAAAA8000][v0].nsp";
        let update = "My Title x [0100AAAAAAAA8800][v65536].nsp";
        assert_eq!(named(&title, base, "Switch").as_deref(), Some("My Title"));
        assert_eq!(
            named(&title, update, "Switch").as_deref(),
            Some("My Title [0100AAAAAAAA8800] [v65536]")
        );
        // Another system, and a name typed for this one game, are left alone.
        assert_eq!(named(&title, update, "SNES").as_deref(), Some("My Title"));
        let typed = NameSource::Typed("Typed".into());
        assert_eq!(named(&typed, update, "Switch").as_deref(), Some("Typed"));
    }

    /// A game whose file already carries its exact catalogue name has nothing
    /// to change: it is "No change needed", never a game to review.
    #[test]
    fn a_file_that_already_has_its_catalogue_name_changes_nothing() {
        let named = |name: &str| {
            NameSource::Candidate(CandidateName {
                stem: name.into(),
                label: "catalogue Made Up".into(),
                status: CandidateStatus::Applicable,
                audited: None,
                disc_tracks: Vec::new(),
            })
        };
        assert_eq!(
            stem(
                &named("Made Up Game (Europe)"),
                "/g/Made Up Game (Europe).lha",
                1
            ),
            None
        );
        assert_eq!(
            stem(&named("Made Up Game (Europe)"), "/g/made_up.lha", 1).as_deref(),
            Some("Made Up Game (Europe)")
        );
    }

    #[test]
    fn find_and_replace_needs_no_catalogue_and_ignores_case_when_asked() {
        let find = |case_sensitive| NameSource::FindReplace {
            find: "final v2".into(),
            replace: "".into(),
            case_sensitive,
        };
        assert_eq!(
            stem(&find(false), "/g/zelda_FINAL V2.sfc", 1).as_deref(),
            Some("zelda_")
        );
        assert_eq!(stem(&find(true), "/g/zelda_FINAL V2.sfc", 1), None);
        assert!(
            NameSource::FindReplace {
                find: "".into(),
                replace: "x".into(),
                case_sensitive: false
            }
            .propose(&input(Path::new("/g/a.sfc"), 1))
            .is_err()
        );
    }

    #[test]
    fn templates_cleanup_and_typed_names() {
        let t = NameSource::Template("{n:3} - {title} [{platform}]".into());
        assert_eq!(
            stem(&t, "/g/a.sfc", 7).as_deref(),
            Some("007 - My Title [SNES]")
        );
        assert!(
            NameSource::Template("{bogus}".into())
                .propose(&input(Path::new("/g/a.sfc"), 1))
                .is_err()
        );
        assert_eq!(
            stem(&NameSource::Cleanup, "/g/zelda__link_past.sfc", 1).as_deref(),
            Some("zelda link past")
        );
        assert_eq!(stem(&NameSource::Cleanup, "/g/Clean Name.sfc", 1), None);
        assert!(
            NameSource::Typed("a/b".into())
                .propose(&input(Path::new("/g/a.sfc"), 1))
                .is_err()
        );
    }

    #[test]
    fn a_recheck_required_or_suggested_candidate_is_never_applicable() {
        let path = Path::new("/g/old.sfc");
        let make = |status| {
            NameSource::Candidate(CandidateName {
                stem: "New (USA)".into(),
                label: "Hasheous".into(),
                status,
                audited: None,
                disc_tracks: Vec::new(),
            })
        };
        assert_eq!(
            make(CandidateStatus::Applicable)
                .propose(&input(path, 1))
                .unwrap()
                .map(|c| c.stem),
            Some("New (USA)".into())
        );
        let recheck = make(CandidateStatus::RecheckRequired)
            .propose(&input(path, 1))
            .unwrap_err();
        assert!(recheck.starts_with("Recheck required"), "{recheck}");
        let suggestion = make(CandidateStatus::SuggestionOnly)
            .propose(&input(path, 1))
            .unwrap_err();
        assert!(
            suggestion.contains("never applied automatically"),
            "{suggestion}"
        );
    }

    fn audited_abc(sha1: &str) -> crate::dat::library_identity_summary::LibraryItemHashes {
        crate::dat::library_identity_summary::LibraryItemHashes {
            size_bytes: Some(3),
            crc32: Some("352441c2".into()),
            md5: Some("900150983cd24fb0d6963f7d28e17f72".into()),
            sha1: Some(sha1.into()),
            sha256: None,
        }
    }

    /// A catalogue name on storage that cannot prove the file unchanged is
    /// shown but never applied; the recheck reads the file again and only a
    /// match makes it applicable, a different file withdraws it in words.
    #[test]
    fn a_recheck_required_name_applies_only_after_the_file_matches_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("game.bin");
        std::fs::write(&path, b"abc").unwrap();
        let candidate = |sha1: &str| CandidateName {
            stem: "Verified Name".into(),
            label: "catalogue Redump".into(),
            status: CandidateStatus::RecheckRequired,
            audited: Some(audited_abc(sha1)),
            disc_tracks: Vec::new(),
        };
        // Not applicable before the recheck.
        let before = NameSource::Candidate(candidate("a9993e364706816aba3e25717850c26c9cd0d89d"));
        assert!(
            before
                .propose(&input(&path, 1))
                .unwrap_err()
                .contains("Recheck required")
        );
        // Still the matched file: applicable.
        let done = recheck_rule_candidate(
            &path,
            &candidate("a9993e364706816aba3e25717850c26c9cd0d89d"),
            None,
        )
        .unwrap();
        assert_eq!(done.status, CandidateStatus::Applicable);
        assert!(
            NameSource::Candidate(done)
                .propose(&input(&path, 1))
                .unwrap()
                .is_some()
        );
        // A different file: withdrawn, with the reason.
        let why = recheck_rule_candidate(
            &path,
            &candidate("0000000000000000000000000000000000000000"),
            None,
        )
        .unwrap_err();
        assert!(why.contains("no longer"), "{why}");
    }

    /// A game in an archive mount gets its proposed name but no file rename,
    /// and its file (here absent) is never opened.
    #[test]
    fn a_collection_archive_game_is_named_but_never_offered_a_file_rename() {
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Database::open_or_create(dir.path().join("l.sqlite3")).unwrap();
        let games = [RuleGame {
            path: "/games/gba/ratarmount/Set/one__X.gba".into(),
            title: "one__X".into(),
            platform: "Game Boy Advance".into(),
        }];
        let control = PreviewControl {
            collection_mounts: crate::dat::archive_mounts::ArchiveMounts::parse(
                "51 50 0:71 / /games/gba/ratarmount rw - fuse FuseMount rw\n",
            ),
            ..Default::default()
        };
        let rows = preview_by_rule_with_control(
            &db,
            &games,
            &NameSource::Cleanup,
            &Default::default(),
            &Default::default(),
            1,
            &Default::default(),
            false,
            Some(&control),
        );
        assert_eq!(rows[0].preview.as_ref().unwrap_err(), IN_COLLECTION_ARCHIVE);
        assert!(rows[0].proposed.is_some());
    }

    /// There is no cap on a preview, and a cancel stops it between games.
    #[test]
    fn a_preview_has_no_cap_and_a_cancel_stops_it_between_games() {
        let games: Vec<RuleGame> = (0..3000)
            .map(|n| RuleGame {
                path: std::path::PathBuf::from(format!("/nowhere/game {n}.nes")),
                title: format!("game {n}"),
                platform: "NES".into(),
            })
            .collect();
        let dir = tempfile::tempdir().unwrap();
        let db = crate::Database::open_or_create(dir.path().join("l.sqlite3")).unwrap();
        let rule = NameSource::Cleanup;
        let all = preview_by_rule(
            &db,
            &games,
            &rule,
            &Default::default(),
            &Default::default(),
            1,
            &Default::default(),
            false,
        );
        assert_eq!(all.len(), 3000, "every game gets a row");
        let control = PreviewControl::default();
        control
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        let stopped = preview_by_rule_with_control(
            &db,
            &games,
            &rule,
            &Default::default(),
            &Default::default(),
            1,
            &Default::default(),
            false,
            Some(&control),
        );
        assert!(stopped.is_empty());
    }

    /// A paused preview makes no row; it goes on, complete, when let go, and a
    /// cancel ends it although it is paused.
    #[test]
    fn a_paused_preview_waits_and_then_finishes_or_is_cancelled() {
        use std::sync::atomic::Ordering::Relaxed;
        for cancel in [false, true] {
            let control = std::sync::Arc::new(PreviewControl::default());
            control.paused.store(true, Relaxed);
            let (send, receive) = std::sync::mpsc::channel();
            let held = control.clone();
            let worker = std::thread::spawn(move || {
                let dir = tempfile::tempdir().unwrap();
                let db = crate::Database::open_or_create(dir.path().join("l.sqlite3")).unwrap();
                let games: Vec<RuleGame> = (0..3)
                    .map(|n| RuleGame {
                        path: std::path::PathBuf::from(format!("/nowhere/game {n}.nes")),
                        title: format!("game {n}"),
                        platform: "NES".into(),
                    })
                    .collect();
                let rows = preview_by_rule_with_control(
                    &db,
                    &games,
                    &NameSource::Cleanup,
                    &Default::default(),
                    &Default::default(),
                    1,
                    &Default::default(),
                    false,
                    Some(&held),
                );
                send.send(rows.len()).unwrap();
            });
            let early = receive.recv_timeout(std::time::Duration::from_millis(400));
            assert!(early.is_err(), "it waits");
            if cancel {
                control.cancel.store(true, Relaxed);
            } else {
                control.paused.store(false, Relaxed);
            }
            let rows = receive.recv_timeout(std::time::Duration::from_secs(30));
            assert_eq!(rows.unwrap(), if cancel { 0 } else { 3 });
            worker.join().unwrap();
        }
    }

    /// A loose disc's candidate rechecks EVERY track: a changed second track
    /// withdraws the name and names the file; a disc candidate with no
    /// tracks is unavailable, never a match.
    #[test]
    fn a_loose_disc_candidate_rechecks_every_track_and_one_without_tracks_is_unavailable() {
        use crate::dat::current_dat_identity::DiscTrack;
        let dir = tempfile::tempdir().unwrap();
        let sheet = dir.path().join("Game.cue");
        let track = dir.path().join("Game.bin");
        std::fs::write(&sheet, b"abc").unwrap();
        std::fs::write(&track, b"abc").unwrap();
        let hashes = audited_abc("a9993e364706816aba3e25717850c26c9cd0d89d");
        let candidate = CandidateName {
            stem: "Verified Disc".into(),
            label: "catalogue Redump".into(),
            status: CandidateStatus::RecheckRequired,
            audited: Some(hashes.clone()),
            disc_tracks: vec![
                DiscTrack {
                    path: sheet.clone(),
                    audited: hashes.clone(),
                },
                DiscTrack {
                    path: track.clone(),
                    audited: hashes,
                },
            ],
        };
        let ok = recheck_rule_candidate(&sheet, &candidate, None).unwrap();
        assert_eq!(ok.status, CandidateStatus::Applicable);
        // Only the second track changes; the sheet is untouched.
        std::fs::write(&track, b"damaged").unwrap();
        let why = recheck_rule_candidate(&sheet, &candidate, None).unwrap_err();
        assert!(why.contains("Game.bin"), "{why}");
        // No saved tracks: never a match.
        let bare = CandidateName {
            disc_tracks: Vec::new(),
            ..candidate
        };
        let why = recheck_rule_candidate(&sheet, &bare, None).unwrap_err();
        assert!(why.contains("sheet alone"), "{why}");
    }

    /// Benchmark on a COPY of a big library (ignored; set EMUWIZ_BENCH_DB to
    /// the copy, EMUWIZ_BENCH_FOLDER to a source folder id, EMUWIZ_BENCH_LIMIT
    /// to a game count). Prints games per second per 500-game slice.
    #[test]
    fn bench_preview_by_rule_on_a_copied_library() {
        let Ok(db_path) = std::env::var("EMUWIZ_BENCH_DB") else {
            return;
        };
        let folders: Vec<i64> = std::env::var("EMUWIZ_BENCH_FOLDER")
            .unwrap_or_default()
            .split(',')
            .filter_map(|v| v.parse().ok())
            .collect();
        let limit: usize = std::env::var("EMUWIZ_BENCH_LIMIT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(usize::MAX);
        let connection = rusqlite::Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let mut statement = connection
            .prepare(
                "SELECT absolute_path_cached, display_name FROM archives \
                 WHERE source_folder_id IN (SELECT value FROM json_each(?1)) \
                 AND last_verified_missing_at IS NULL ORDER BY id",
            )
            .unwrap();
        let games: Vec<RuleGame> = statement
            .query_map([format!("{folders:?}")], |row| {
                let path: Vec<u8> = row.get(0)?;
                let title: String = row.get(1)?;
                Ok(RuleGame {
                    path: std::path::PathBuf::from(
                        <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&path),
                    ),
                    title,
                    platform: "bench".into(),
                })
            })
            .unwrap()
            .flatten()
            .take(limit)
            .collect();
        let db = crate::Database::open_read_only(std::path::Path::new(&db_path)).unwrap();
        let started = std::time::Instant::now();
        let mut done = 0usize;
        let mut slice_start = std::time::Instant::now();
        preview_by_rule_streaming(
            &db,
            &games,
            &NameSource::FindReplace {
                find: "(".into(),
                replace: "[".into(),
                case_sensitive: true,
            },
            &Default::default(),
            &Default::default(),
            1,
            &Default::default(),
            false,
            None,
            &mut |chunk| {
                done += chunk.len();
                if done % 500 < PREVIEW_CHUNK {
                    eprintln!(
                        "BENCH {done} games, last slice {:.1} games/s",
                        500.0 / slice_start.elapsed().as_secs_f64()
                    );
                    slice_start = std::time::Instant::now();
                }
            },
        );
        eprintln!(
            "BENCH total {} games in {:.1}s = {:.1} games/s",
            games.len(),
            started.elapsed().as_secs_f64(),
            games.len() as f64 / started.elapsed().as_secs_f64()
        );
    }

    /// Benchmark of Apply and Undo on a COPY (ignored; EMUWIZ_BENCH_DB is a
    /// copy whose paths point at a copied library, EMUWIZ_BENCH_JOURNAL an
    /// empty scratch journal folder). One batch of EMUWIZ_BENCH_LIMIT games.
    #[test]
    fn bench_apply_and_undo_on_a_copied_library() {
        use super::super::game_rename::{ApprovalSurface, approve_preview, undo_rename_by_id};
        let (Ok(db_path), Ok(journal)) = (
            std::env::var("EMUWIZ_BENCH_APPLY_DB"),
            std::env::var("EMUWIZ_BENCH_JOURNAL"),
        ) else {
            return;
        };
        let limit: usize = std::env::var("EMUWIZ_BENCH_APPLY_LIMIT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(250);
        let folder: i64 = std::env::var("EMUWIZ_BENCH_APPLY_FOLDER")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(4);
        let connection = rusqlite::Connection::open_with_flags(
            &db_path,
            rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
        )
        .unwrap();
        let games: Vec<RuleGame> = connection
            .prepare(
                "SELECT absolute_path_cached, display_name FROM archives \
                 WHERE source_folder_id=?1 AND absolute_path_cached LIKE '%(%' ORDER BY id",
            )
            .unwrap()
            .query_map([folder], |row| {
                let path: Vec<u8> = row.get(0)?;
                Ok(RuleGame {
                    path: std::path::PathBuf::from(
                        <std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&path),
                    ),
                    title: row.get(1)?,
                    platform: "bench".into(),
                })
            })
            .unwrap()
            .flatten()
            .take(limit)
            .collect();
        drop(connection);
        let db = crate::Database::open_or_create(std::path::Path::new(&db_path)).unwrap();
        let mut rows = Vec::new();
        let t = std::time::Instant::now();
        preview_by_rule_streaming(
            &db,
            &games,
            &NameSource::FindReplace {
                find: "(".into(),
                replace: "[".into(),
                case_sensitive: true,
            },
            &Default::default(),
            &Default::default(),
            1,
            &Default::default(),
            false,
            None,
            &mut |chunk| rows.extend(chunk),
        );
        eprintln!(
            "BENCH preview {} games {:.2}s",
            rows.len(),
            t.elapsed().as_secs_f64()
        );
        let previews = rule_previews(&rows, false);
        let refs: Vec<&_> = previews.iter().collect();
        let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
        let cancel = std::sync::atomic::AtomicBool::new(false);
        let t = std::time::Instant::now();
        let id = apply_by_rule(
            &previews,
            &approval,
            &db,
            std::path::Path::new(&journal),
            &cancel,
            &Default::default(),
        )
        .unwrap();
        let apply = t.elapsed().as_secs_f64();
        eprintln!(
            "BENCH apply {} files {:.2}s = {:.1} files/s",
            previews.len(),
            apply,
            previews.len() as f64 / apply
        );
        let t = std::time::Instant::now();
        let said = undo_rename_by_id(std::path::Path::new(&journal), &id, &cancel).unwrap();
        let undo = t.elapsed().as_secs_f64();
        eprintln!(
            "BENCH undo {} files {:.2}s = {:.1} files/s ({said})",
            previews.len(),
            undo,
            previews.len() as f64 / undo
        );
    }

    /// Scale benchmark of bulk Apply and Undo on disposable files (ignored;
    /// set EMUWIZ_BENCH_SCALE to an empty scratch folder). EMUWIZ_BENCH_FILES
    /// files of EMUWIZ_BENCH_KIB each, in a library that also holds
    /// EMUWIZ_BENCH_OTHERS unrelated rows, applied in batches of 250 as Blue
    /// does, then undone with one group Undo.
    #[test]
    #[ignore = "benchmark: needs a scratch folder"]
    fn bench_bulk_rename_and_undo_at_scale() {
        use super::super::game_rename::{
            ApprovalSurface, RenameGroup, approve_preview, undo_rename_group,
        };
        let root = std::path::PathBuf::from(std::env::var("EMUWIZ_BENCH_SCALE").unwrap());
        let number = |name: &str, default: usize| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let files = number("EMUWIZ_BENCH_FILES", 100);
        let kib = number("EMUWIZ_BENCH_KIB", 64);
        let others = number("EMUWIZ_BENCH_OTHERS", 96_000);
        let games_dir = root.join("games").join("nes");
        std::fs::create_dir_all(&games_dir).unwrap();
        let journal = root.join("journal");
        let database = root.join("library.sqlite3");
        let mut db = crate::Database::open_or_create(&database).unwrap();
        let source_root = root.join("games");
        db.register_source_folders(std::slice::from_ref(&source_root))
            .unwrap();
        let folder = db.list_source_folders().unwrap()[0].id;
        let body = vec![7_u8; kib * 1024];
        let t = std::time::Instant::now();
        let mut games = Vec::with_capacity(files);
        // EMUWIZ_BENCH_DISCS=k: each game is a playlist naming k disc files,
        // all selected, so the rename moves the whole set together.
        let discs = number("EMUWIZ_BENCH_DISCS", 0);
        let mut register = |path: &std::path::Path| {
            let archive =
                crate::Archive::from_path_in_root(path, &source_root).unwrap_or_else(|| {
                    let metadata = std::fs::symlink_metadata(path).unwrap();
                    crate::Archive {
                        path: path.to_path_buf(),
                        kind: crate::ArchiveKind::DirectGameImage,
                        identity: crate::ArchiveIdentity::from_path(
                            path,
                            &source_root,
                            Some(&metadata),
                        ),
                        health: crate::ArchiveHealth::Pending,
                    }
                });
            let id = db
                .upsert_archive(folder, &source_root, &archive)
                .unwrap()
                .archive_id;
            db.set_manual_platform(id, "nes").unwrap();
        };
        for index in 0..files {
            if discs == 0 {
                let path = games_dir.join(format!("game {index:06}_X.nes"));
                std::fs::write(&path, &body).unwrap();
                register(&path);
                games.push(RuleGame {
                    path,
                    title: format!("game {index:06}"),
                    platform: "NES".into(),
                });
                continue;
            }
            let mut listed = String::new();
            let mut members = Vec::new();
            for disc in 1..=discs {
                let name = format!("game {index:06}_X (Disc {disc}).chd");
                let path = games_dir.join(&name);
                std::fs::write(&path, &body).unwrap();
                register(&path);
                listed.push_str(&name);
                listed.push('\n');
                members.push(path);
            }
            let list = games_dir.join(format!("game {index:06}_X.m3u"));
            std::fs::write(&list, listed).unwrap();
            register(&list);
            for path in std::iter::once(list).chain(members) {
                games.push(RuleGame {
                    path,
                    title: format!("game {index:06}"),
                    platform: "NES".into(),
                });
            }
        }
        drop(db);
        // Unrelated rows, copies of the first one under other names.
        let raw = rusqlite::Connection::open(&database).unwrap();
        let columns: Vec<String> = raw
            .prepare("SELECT name FROM pragma_table_info('archives') WHERE name <> 'id'")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .flatten()
            .collect();
        let chosen: Vec<String> = columns
            .iter()
            .map(|name| match name.as_str() {
                "relative_path" | "absolute_path_cached" => {
                    "CAST('/nowhere/other-' || n || '.sfc' AS BLOB)".to_string()
                }
                _ => name.clone(),
            })
            .collect();
        raw.execute_batch(&format!(
            "WITH RECURSIVE c(n) AS (SELECT 1 UNION ALL SELECT n+1 FROM c WHERE n<{others}) \
             INSERT INTO archives ({}) SELECT {} FROM c, \
             (SELECT * FROM archives ORDER BY id LIMIT 1)",
            columns.join(","),
            chosen.join(",")
        ))
        .unwrap();
        // The "before" measurement: a library without schema 32's index.
        if std::env::var("EMUWIZ_BENCH_NO_INDEX").is_ok() {
            raw.execute_batch("DROP INDEX archives_absolute_path")
                .unwrap();
        }
        drop(raw);
        eprintln!("BENCH setup {:.1}s", t.elapsed().as_secs_f64());

        let db = crate::Database::open_existing(&database).unwrap();
        let t = std::time::Instant::now();
        let mut rows = Vec::new();
        preview_by_rule_streaming(
            &db,
            &games,
            &NameSource::FindReplace {
                find: "_X".into(),
                replace: "".into(),
                case_sensitive: true,
            },
            &Default::default(),
            &Default::default(),
            1,
            &Default::default(),
            false,
            None,
            &mut |chunk| rows.extend(chunk),
        );
        let previews = rule_previews(&rows, false);
        let why = rows.iter().find_map(|row| row.preview.as_ref().err());
        assert_eq!(previews.len(), files, "{why:?}");
        eprintln!("BENCH preview {:.1}s", t.elapsed().as_secs_f64());
        if std::env::var("EMUWIZ_BENCH_PREVIEW_ONLY").is_ok() {
            return;
        }

        let cancel = std::sync::atomic::AtomicBool::new(false);
        let steps = files.div_ceil(250);
        let t = std::time::Instant::now();
        let mut first = None;
        for (step, batch) in previews.chunks(250).enumerate() {
            let refs: Vec<_> = batch.iter().collect();
            let approval = approve_preview(&refs, ApprovalSurface::RenamePageButton);
            let group = (steps > 1).then(|| RenameGroup {
                id: "bulk-bench".into(),
                step: step + 1,
                of: steps,
                games: files,
                parent: None,
            });
            let started = std::time::Instant::now();
            let id = apply_by_rule_in_group(
                batch,
                &approval,
                &db,
                &journal,
                &cancel,
                &Default::default(),
                group.as_ref(),
            )
            .unwrap();
            eprintln!(
                "BENCH batch {} {:.1}s",
                step + 1,
                started.elapsed().as_secs_f64()
            );
            first.get_or_insert(id);
        }
        let apply = t.elapsed().as_secs_f64();
        eprintln!(
            "BENCH apply {files} files {apply:.1}s = {:.1} files/s",
            files as f64 / apply
        );
        drop(db);
        let t = std::time::Instant::now();
        undo_rename_group(&journal, &first.unwrap(), &cancel).unwrap();
        let undo = t.elapsed().as_secs_f64();
        eprintln!(
            "BENCH undo {files} files {undo:.1}s = {:.1} files/s",
            files as f64 / undo
        );
        assert!(games.iter().all(|game| game.path.exists()));
    }
}

#[cfg(test)]
mod slowest_games_tests {
    use super::*;

    #[test]
    fn the_slowest_games_are_kept_by_what_they_were_doing_not_as_an_average() {
        let mut slowest = SlowestGames::default();
        for index in 0..40_usize {
            let began = std::time::Instant::now();
            let long = std::time::Duration::from_millis(if index == 7 { 900 } else { 1 });
            let clock = GameClock {
                began,
                last: began + long + std::time::Duration::from_millis(1),
                steps: vec![
                    (Step::SavedChecks, std::time::Duration::from_millis(1)),
                    (Step::RenamePreview, long),
                ],
            };
            slowest.note(index, Path::new("/g/game.a26"), &clock);
        }
        assert_eq!(slowest.games.len(), SLOWEST_KEPT);
        let (total, index, _, step, took) = &slowest.games[0];
        assert_eq!((*index, *step), (7, Step::RenamePreview));
        assert!(*took >= std::time::Duration::from_millis(900) && total >= took);
        assert!(slowest.by_step[Step::RenamePreview as usize] > slowest.by_step[0]);
    }
}
