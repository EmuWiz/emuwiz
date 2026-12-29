//! "Multi-disc games": a read-only review of multi-disc / multi-media
//! releases. Completeness, ordinals, conflicts and swap order come only from
//! the core `media_set` topology engine over the already-loaded catalogue;
//! this file groups and presents them. It never opens files, never writes,
//! and offers navigation only.
use super::{App, Route, Section, backend::Command, library::SharedLibrary};
use crate::media_sets_page::{ordinal_label, record_from_catalogue};
use crate::ui::theme;
use archivefs_core::media_set::MediaFamily;
use archivefs_core::media_set::player_confirmed;
use archivefs_core::media_set::{
    ConflictKind, MediaSet, MediaSetState, OrdinalUnit, SwapSemantics, TransitionKind, index_media,
    media_swap_plan, resolve_index,
};
use eframe::egui::{self, RichText};
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Bucket {
    MissingDisc,
    Conflicting,
    CantTell,
    Ready,
}

impl Bucket {
    pub(super) const ALL: [Bucket; 4] = [
        Bucket::MissingDisc,
        Bucket::Conflicting,
        Bucket::CantTell,
        Bucket::Ready,
    ];
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::MissingDisc => "Missing a disc",
            Self::Conflicting => "Two files claim the same disc, or releases are mixed",
            Self::CantTell => "Can't tell",
            Self::Ready => "Ready",
        }
    }
    pub(super) fn meaning(self) -> &'static str {
        match self {
            Self::MissingDisc => {
                "EmuWiz found some discs of these games but not all of them. It never guesses a missing disc from the title."
            }
            Self::Conflicting => {
                "The evidence contradicts itself, so EmuWiz offers no action here. Review the files involved."
            }
            Self::CantTell => {
                "Nothing in the files confirms these belong together or that the set is complete. Where only file names suggest it, that is said below."
            }
            Self::Ready => {
                "Every expected disc was found, in order, verified by a catalogue or confirmed by you."
            }
        }
    }
    fn needs_attention(self) -> bool {
        self != Self::Ready
    }
}

#[derive(Clone, Debug)]
pub(super) struct MemberView {
    pub label: String,
    pub paths: Vec<String>,
}

#[derive(Clone, Debug)]
pub(super) struct SetView {
    pub title: String,
    pub platform: String,
    pub media: &'static str,
    /// The engine's media family and state, unchanged (Media Sets filters).
    pub family: Option<MediaFamily>,
    pub engine_state: MediaSetState,
    pub state: &'static str,
    pub bucket: Bucket,
    pub filename_only: bool,
    pub completeness: String,
    pub present: Vec<String>,
    pub missing: Vec<String>,
    pub members: Vec<MemberView>,
    pub conflicts: Vec<String>,
    pub why: Vec<String>,
    pub swap: Vec<String>,
    pub disc_order: Vec<archivefs_core::media_set::MediaSwapStep>,
    /// Catalogue id of the lowest-ordinal member, for "Open game details".
    pub game_id: Option<i64>,
    pub search: String,
    /// The order is the player's own confirmation, never a verified one.
    pub confirmed: bool,
    /// The player may confirm this set's discs as one game.
    pub can_confirm: bool,
    /// One file per disc, in the set's order.
    pub ordered_paths: Vec<PathBuf>,
}

#[derive(Debug, Default)]
pub(super) struct MediaSetReview {
    pub key: usize,
    pub sets: Vec<SetView>,
    pub single_media: usize,
}

fn unit_name(unit: OrdinalUnit) -> &'static str {
    match unit {
        OrdinalUnit::Disc => "Disc",
        OrdinalUnit::Disk => "Disk",
        OrdinalUnit::Tape => "Tape",
        OrdinalUnit::Medium => "Medium",
        OrdinalUnit::Part => "Part",
        OrdinalUnit::Reel => "Reel",
    }
}

fn state_name(state: MediaSetState) -> &'static str {
    match state {
        MediaSetState::CompleteSet => "Complete set",
        MediaSetState::IncompleteSet => "Incomplete set",
        MediaSetState::AmbiguousSet => "Ambiguous set",
        MediaSetState::ConflictingSet => "Conflicting set",
        MediaSetState::UnverifiedSet => "Unverified set",
        MediaSetState::UnsupportedSet => "Unsupported set",
    }
}

/// Plain-language name for an engine conflict kind. Exhaustive on purpose: a
/// new engine kind must get a friendly label before it can compile.
fn conflict_label(kind: ConflictKind) -> &'static str {
    use ConflictKind::*;
    match kind {
        PlatformConflict => "These files look like they belong to different systems",
        ReleaseConflict => "These files look like different releases of the game",
        VariantConflict => "These files look like different versions or regions",
        OrdinalConflict => "Two files claim to be the same disc number",
        SideConflict => "Two files claim to be the same disk side",
        RoleConflict => "These files seem to have different jobs (for example install vs. play)",
        CountConflict => "The files disagree about how many discs the game has",
        IdentityConflict => "These files appear to be different games",
        CompetingMedia => "More than one file competes for the same disc slot",
        MissingMedium => "A disc appears to be missing",
        MissingSide => "A disk side appears to be missing",
        UnknownCount => "The number of discs could not be worked out",
        UnknownOrdinal => "The disc number of a file could not be worked out",
        UnprovenGrouping => "Nothing confirms these files belong together",
        UnsupportedFormat => "A file is in a format that can't be checked",
        InvalidEvidence => "Some information about a file could not be trusted",
        UnavailableRepresentation => "A file could not be reached",
        UnresolvedRepresentation => "A file could not be matched to a disc",
        RelationshipConflict => "The files' relationships to each other contradict one another",
    }
}

fn is_multi(set: &MediaSet) -> bool {
    set.members.len() > 1
        || set
            .expected_count
            .as_ref()
            .is_some_and(|(c, _)| c.count > 1)
}

fn title_of(set: &MediaSet) -> String {
    if player_confirmed::is_player_confirmed_set(set) {
        return player_confirmed::player_confirmed_title(set);
    }
    // A catalogue-ordered set's namespace is its catalogue's identity, which
    // is shown under Details, not in the title.
    if set.identity.key.namespace == "provisional-title"
        || archivefs_core::media_set::dat_disc_order::is_dat_disc_order_set(set)
    {
        set.identity.key.value.clone()
    } else {
        format!("{}:{}", set.identity.key.namespace, set.identity.key.value)
    }
}

/// Pure projection of one engine set. Never upgrades the engine's judgement.
pub(super) fn view_of(set: &MediaSet, ids: &HashMap<PathBuf, i64>) -> SetView {
    let verified = set.identity.verified;
    // A player-confirmed set is ready to play, and is never called verified.
    let confirmed = player_confirmed::player_confirmed_launchable(set);
    let filename_only =
        !confirmed && !verified && set.identity.provenance.iter().all(|p| !p.trusted());
    let bucket = match set.state {
        _ if confirmed => Bucket::Ready,
        MediaSetState::ConflictingSet => Bucket::Conflicting,
        MediaSetState::CompleteSet if verified => Bucket::Ready,
        MediaSetState::IncompleteSet => Bucket::MissingDisc,
        _ => Bucket::CantTell,
    };
    let present: BTreeSet<u16> = set
        .members
        .iter()
        .filter_map(|m| m.ordinal.as_ref().map(|o| o.number))
        .collect();
    let unit = set
        .expected_count
        .as_ref()
        .map(|(c, _)| c.unit)
        .or_else(|| {
            set.members
                .iter()
                .find_map(|m| m.ordinal.as_ref().map(|o| o.unit))
        })
        .unwrap_or(OrdinalUnit::Disc);
    let name = unit_name(unit);
    let missing: Vec<String> = match &set.expected_count {
        Some((count, _)) => (1..=count.count)
            .filter(|n| !present.contains(n))
            .map(|n| format!("{name} {n}"))
            .collect(),
        None => Vec::new(),
    };
    let completeness = match (&set.expected_count, set.state) {
        _ if confirmed => format!(
            "{} {}s in the order you confirmed. {}: no catalogue verified this.",
            set.members.len(),
            name.to_lowercase(),
            player_confirmed::PLAYER_CONFIRMED_LABEL
        ),
        (_, MediaSetState::ConflictingSet) => {
            "The evidence contradicts itself, so completeness can't be judged.".to_string()
        }
        (Some((count, _)), MediaSetState::CompleteSet) if filename_only => format!(
            "Looks complete from file names only ({} of {} {}s)",
            set.members.len(),
            count.count,
            name.to_lowercase()
        ),
        (Some((count, _)), _) => format!(
            "{} of {} expected {}s found{}",
            set.members.len(),
            count.count,
            name.to_lowercase(),
            if filename_only {
                " (from file names only)."
            } else {
                "."
            }
        ),
        (None, _) => {
            "How many discs there should be is unknown, so completeness can't be confirmed.".into()
        }
    };
    // Complete is not the same as playable together: no emulator is handed
    // disks out of several ZIPs.
    let zipped = set
        .members
        .iter()
        .flat_map(|member| &member.representations)
        .any(|r| r.record.source.archive_member.is_some());
    let completeness = if zipped {
        format!(
            "{completeness} Each {} is in a ZIP of its own; EmuWiz does not load them into an emulator together yet.",
            name.to_lowercase()
        )
    } else {
        completeness
    };
    let mut why = vec![format!("Engine state: {}", state_name(set.state))];
    why.push(format!("Confidence: {:?}", set.confidence));
    if let Some((count, provenance)) = &set.expected_count {
        why.push(format!(
            "Expected count {} came from {:?} ({})",
            count.count, provenance.kind, provenance.source
        ));
    }
    for p in &set.identity.provenance {
        why.push(format!(
            "Grouping evidence: {:?} — {} ({})",
            p.kind,
            p.source,
            if p.trusted() {
                "trusted"
            } else {
                "not trusted"
            }
        ));
    }
    why.extend(set.warnings.iter().cloned());
    let mut conflicts: Vec<String> = Vec::new();
    for c in &set.conflicts {
        let text = format!("{:?}: {}", c.kind, c.detail);
        // Only real contradictions are shown up front. "Unproven", unknown-count
        // and missing-medium notes are not contradictions (the engine marks some
        // of them blocking for its own gating); they are already conveyed above
        // and live under Why.
        let contradiction = matches!(
            c.kind,
            ConflictKind::PlatformConflict
                | ConflictKind::ReleaseConflict
                | ConflictKind::VariantConflict
                | ConflictKind::OrdinalConflict
                | ConflictKind::SideConflict
                | ConflictKind::RoleConflict
                | ConflictKind::CountConflict
                | ConflictKind::IdentityConflict
                | ConflictKind::CompetingMedia
                | ConflictKind::RelationshipConflict
        );
        if c.blocking && contradiction {
            conflicts.push(conflict_label(c.kind).to_string());
        }
        // The raw engine vocabulary stays available under Details.
        why.push(text);
    }
    let mut in_order: Vec<_> = set.members.iter().collect();
    in_order.sort_by_key(|m| m.ordinal.as_ref().map_or(u16::MAX, |o| o.number));
    let ordered_paths: Vec<PathBuf> = in_order
        .iter()
        .filter_map(|m| {
            m.representations
                .iter()
                .find(|r| r.record.source.archive_member.is_none())
                .map(|r| r.record.source.path.clone())
        })
        .collect();
    let can_confirm = !confirmed
        && bucket != Bucket::Ready
        && (2..=player_confirmed::MAX_CONFIRMED_DISCS).contains(&set.members.len())
        && ordered_paths.len() == set.members.len();
    let mut members: Vec<MemberView> = set
        .members
        .iter()
        .map(|m| MemberView {
            label: ordinal_label(m.ordinal.as_ref(), m.sides.iter().next(), set.family),
            paths: m
                .representations
                .iter()
                .map(|r| r.record.source.path.display().to_string())
                .collect(),
        })
        .collect();
    members.sort_by(|a, b| a.label.cmp(&b.label));
    let game_id = set
        .members
        .iter()
        .min_by_key(|m| m.ordinal.as_ref().map(|o| o.number).unwrap_or(u16::MAX))
        .and_then(|m| m.representations.first())
        .and_then(|r| ids.get(&r.record.source.path).copied());
    let swap_plan = media_swap_plan(set, None);
    let swap = swap_lines(&swap_plan);
    let disc_order = super::next_disc_guidance::order(set, &swap_plan);
    let title = title_of(set);
    let platform = set
        .platform
        .clone()
        .unwrap_or_else(|| "Unknown system".into());
    let mut search = title.to_lowercase();
    for m in &members {
        for p in &m.paths {
            search.push(' ');
            search.push_str(&p.to_lowercase());
        }
    }
    SetView {
        title,
        platform,
        media: match set.family {
            Some(MediaFamily::Optical) => "Optical",
            Some(MediaFamily::Floppy) => "Floppy",
            Some(MediaFamily::Tape) => "Tape",
            None => "Unknown media",
        },
        family: set.family,
        engine_state: set.state,
        state: if confirmed {
            player_confirmed::PLAYER_CONFIRMED_LABEL
        } else {
            state_name(set.state)
        },
        bucket,
        filename_only,
        completeness,
        present: present.iter().map(|n| format!("{name} {n}")).collect(),
        missing,
        members,
        conflicts,
        why,
        swap,
        disc_order,
        game_id,
        search,
        confirmed,
        can_confirm,
        ordered_paths,
    }
}

fn swap_lines(plan: &archivefs_core::media_set::MediaSwapPlan) -> Vec<String> {
    let family = plan.semantics.map(|s| match s {
        SwapSemantics::OpticalSequence => MediaFamily::Optical,
        SwapSemantics::FloppySwap => MediaFamily::Floppy,
        SwapSemantics::TapeLoad => MediaFamily::Tape,
    });
    let mut lines = Vec::new();
    for (index, step) in plan.ordered_media.iter().enumerate() {
        let action = if index == 0 {
            "Start with"
        } else {
            match plan.transitions.get(index - 1).map(|t| t.kind) {
                Some(TransitionKind::ChangeSide) => "Then flip to",
                Some(TransitionKind::LoaderToProgram | TransitionKind::ProgramToData) => {
                    "Then load"
                }
                _ => "When prompted, switch to",
            }
        };
        let mut line = format!(
            "{action}: {}",
            ordinal_label(step.ordinal.as_ref(), step.side.as_ref(), family)
        );
        if let Some(path) = &step.preferred_representation {
            line.push_str(&format!(" — {}", path.path.display()));
        }
        lines.push(line);
    }
    for blocker in &plan.blockers {
        lines.push(format!("Review required: {}", blocker.detail));
    }
    lines
}

/// Pure, testable analysis over catalogue rows (what the worker runs).
/// `saved` are the saved sets that still count: their files are shown as
/// those sets, and only the remaining files are grouped from their names.
pub(super) fn analyse_rows(
    rows: &[(PathBuf, i64, archivefs_core::PersistedArchive)],
    saved: &[MediaSet],
    key: usize,
) -> MediaSetReview {
    let ids: HashMap<PathBuf, i64> = rows.iter().map(|(p, id, _)| (p.clone(), *id)).collect();
    let covered: BTreeSet<&std::path::Path> = saved
        .iter()
        .flat_map(|set| &set.members)
        .flat_map(|member| &member.representations)
        .map(|representation| representation.record.source.path.as_path())
        .collect();
    let records = rows
        .iter()
        .filter(|(_, _, a)| a.last_verified_missing_at.is_none())
        .filter(|(path, _, _)| !covered.contains(path.as_path()))
        .filter_map(|(_, _, a)| record_from_catalogue(a))
        .collect();
    let report = resolve_index(index_media(records));
    let mut review = MediaSetReview {
        key,
        ..Default::default()
    };
    for set in saved.iter().chain(&report.sets) {
        if is_multi(set) {
            review.sets.push(view_of(set, &ids));
        } else {
            review.single_media += 1;
        }
    }
    review.sets.sort_by(|a, b| {
        a.bucket
            .cmp(&b.bucket)
            .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
    });
    review
}

pub(super) fn analyse(library: &SharedLibrary, key: usize) -> MediaSetReview {
    analyse_rows(&rows_of(library), &library.saved_media_sets, key)
}

fn rows_of(library: &SharedLibrary) -> Vec<(PathBuf, i64, archivefs_core::PersistedArchive)> {
    library
        .games
        .iter()
        .map(|g| {
            (
                g.archive.absolute_path.clone(),
                g.archive.id,
                g.archive.clone(),
            )
        })
        .collect()
}

/// What Blue shows after its own library load of `database`, for tests
/// elsewhere that own a real catalogue.
#[cfg(test)]
pub(crate) struct ShownAfterLoad {
    /// Each multi-disc set: (title, state, grouped from file names only,
    /// member paths in order).
    pub(crate) sets: Vec<(String, &'static str, bool, Vec<String>)>,
    /// Each game's "Discs" line in Game details.
    pub(crate) details: Vec<(PathBuf, Option<String>)>,
    /// How many sets the same files give when grouped from their names
    /// alone, as before saved sets were read.
    pub(crate) from_names_alone: usize,
    /// Why the player's confirmed orders are unavailable, if they are.
    pub(crate) confirmed_orders_problem: Option<String>,
}

#[cfg(test)]
fn library_of(
    database: &std::path::Path,
    catalogues: &HashMap<String, archivefs_core::dat::configured_catalogues::ConfiguredCatalogue>,
) -> SharedLibrary {
    Arc::new(super::backend::load_library_with_catalogues(database, catalogues).unwrap())
}

/// What a launch is told about `content` when Blue has just started: its own
/// library, loaded from the database as at start-up, has been shown, and no
/// scan or other action has loaded a library snapshot for the launch side.
#[cfg(test)]
pub(crate) fn launch_context_after_blue_start(
    database: &std::path::Path,
    catalogues: &HashMap<String, archivefs_core::dat::configured_catalogues::ConfiguredCatalogue>,
    content: &std::path::Path,
) -> Option<crate::multidisc_launch_view::MultiDiscLaunchContext> {
    // What `App::library_loaded` hands over, then the lookup every launch
    // route makes, with no snapshot loaded.
    library_of(database, catalogues).publish_launch_media();
    crate::multidisc_launch_view::launch_context(None, 0, content)
}

#[cfg(test)]
pub(crate) fn shown_after_library_load(
    database: &std::path::Path,
    catalogues: &HashMap<String, archivefs_core::dat::configured_catalogues::ConfiguredCatalogue>,
) -> ShownAfterLoad {
    let library = library_of(database, catalogues);
    let sets = analyse(&library, 0)
        .sets
        .into_iter()
        .map(|set| {
            let paths = set
                .ordered_paths
                .iter()
                .map(|path| path.display().to_string())
                .collect();
            (set.title, set.state, set.filename_only, paths)
        })
        .collect();
    let details = library
        .games
        .iter()
        .map(|game| {
            let mut state = super::game_detail_facts::State::default();
            let found = state
                .should_look_up(game, &library)
                .then(|| super::game_detail_facts::look_up(&library, game.archive.id))
                .flatten()
                .map(|found| found.guidance.headline);
            (game.archive.absolute_path.clone(), found)
        })
        .collect();
    ShownAfterLoad {
        sets,
        details,
        from_names_alone: analyse_rows(&rows_of(&library), &[], 0).sets.len(),
        confirmed_orders_problem: library.confirmed_orders_problem.clone(),
    }
}

/// The player's steps on the Multi-disc page, without the window: put
/// `discs` into a new order (as "Group discs myself" or "Confirm disc order"
/// does), then Confirm. Returns what the page would say.
#[cfg(test)]
pub(crate) fn confirm_as_the_page_does(
    database: &std::path::Path,
    catalogues: &HashMap<String, archivefs_core::dat::configured_catalogues::ConfiguredCatalogue>,
    discs: &[PathBuf],
) -> Result<String, String> {
    let library = library_of(database, catalogues);
    if let Some(problem) = &library.confirmed_orders_problem {
        // The page keeps Confirm disabled and shows this instead.
        return Err(problem.clone());
    }
    let mut draft = ConfirmDraft::of_paths(&library, discs);
    draft.refresh_found(&library);
    if let Some(taken) = draft
        .found
        .iter()
        .find(|candidate| discs.contains(&candidate.disc.path))
        .and_then(|candidate| candidate.taken)
    {
        // The picker offers no Add for such a file.
        return Err(taken.to_string());
    }
    let records = draft.records(&library)?;
    let paths: Vec<PathBuf> = draft.discs.iter().map(|disc| disc.path.clone()).collect();
    confirm_disc_order(database, &paths, &records)
}

/// The picker's rows for the system of the game at `like`: (path, why it
/// cannot be added).
#[cfg(test)]
pub(crate) fn picker_rows(
    database: &std::path::Path,
    catalogues: &HashMap<String, archivefs_core::dat::configured_catalogues::ConfiguredCatalogue>,
    like: &std::path::Path,
) -> Vec<(PathBuf, Option<&'static str>)> {
    let library = library_of(database, catalogues);
    let mut draft = ConfirmDraft {
        platform: ConfirmDraft::of_paths(&library, &[like.to_path_buf()]).platform,
        ..Default::default()
    };
    draft.refresh_found(&library);
    draft
        .found
        .into_iter()
        .map(|candidate| (candidate.disc.path, candidate.taken))
        .collect()
}

/// The page's Remove confirmation, without the window.
#[cfg(test)]
pub(crate) fn remove_as_the_page_does(
    database: &std::path::Path,
    discs: &[PathBuf],
) -> Result<String, String> {
    remove_disc_order(database, discs)
}

pub(super) fn headline(review: &MediaSetReview) -> String {
    let ready = review
        .sets
        .iter()
        .filter(|s| s.bucket == Bucket::Ready)
        .count();
    let attention = review
        .sets
        .iter()
        .filter(|s| matches!(s.bucket, Bucket::MissingDisc | Bucket::Conflicting))
        .count();
    let unsure = review
        .sets
        .iter()
        .filter(|s| s.bucket == Bucket::CantTell)
        .count();
    format!(
        "{} multi-disc games: {ready} ready · {attention} need attention · {unsure} can't be confirmed",
        review.sets.len()
    )
}

// ---- UI side -------------------------------------------------------------

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Chip {
    #[default]
    All,
    Attention,
    Ready,
}

#[derive(Default)]
pub(super) struct MultiDiscState {
    pub review: Option<Arc<MediaSetReview>>,
    pub job: Option<u64>,
    pub failed: bool,
    pub chip: Chip,
    pub query: String,
    pub show_all: BTreeSet<Bucket>,
    /// The disc order the player is putting together, if any.
    pub draft: Option<ConfirmDraft>,
    /// The Confirm or Remove confirmation being saved in the background.
    pub change_job: Option<u64>,
    /// What the last Confirm or Remove confirmation did (success, words).
    pub change_message: Option<(bool, String)>,
    /// A saved change still has to be read back into the library.
    pub reload_pending: bool,
}

/// One disc the player put into the order being confirmed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DraftDisc {
    pub game: i64,
    pub title: String,
    pub path: PathBuf,
}

/// One game the player could add: `taken` says why it cannot be.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct DraftCandidate {
    pub disc: DraftDisc,
    pub taken: Option<&'static str>,
}

/// "These files are discs 1..N of one game, in this order", while the player
/// is still choosing. Nothing is saved until Confirm.
#[derive(Default)]
pub(super) struct ConfirmDraft {
    /// The one system every disc comes from. Empty until chosen.
    pub platform: String,
    pub discs: Vec<DraftDisc>,
    pub query: String,
    pub found: Vec<DraftCandidate>,
    pub more: bool,
    found_for: Option<(String, String, usize)>,
}

/// How many games the picker lists at once.
const PICKER_ROWS: usize = 60;
/// How many picker rows always stay visible, however many discs are chosen.
pub(super) const PICKER_MIN_ROWS: f32 = 6.0;

pub(super) const CONFIRM_EXPLANATION: &str = "You are telling EmuWiz that these files are the discs of one game, in this order. The game is then shown as \"Confirmed by you\": your word, not a catalogue check. Play gives the emulator these discs as a playlist, so you can change discs while playing. No file is changed, moved or renamed. If a file is later replaced or changed, EmuWiz asks you to confirm again.";
pub(super) const CONFIRM_UNDO: &str =
    "You can undo this at any time: find the game on this page and choose Remove confirmation.";
pub(super) const TAKEN_VERIFIED: &str = "already in a catalogue-verified set";
pub(super) const TAKEN_CONFIRMED: &str =
    "already in a set confirmed by you (remove that confirmation first)";

/// Why `path` cannot go into a new confirmation, if it is already in a
/// verified set or in one the player confirmed.
fn taken_by(library: &SharedLibrary, path: &std::path::Path) -> Option<&'static str> {
    library
        .saved_media_sets
        .iter()
        .find(|set| {
            set.members
                .iter()
                .flat_map(|member| &member.representations)
                .any(|representation| representation.record.source.path == path)
        })
        .map(|set| {
            if player_confirmed::is_player_confirmed_set(set) {
                TAKEN_CONFIRMED
            } else {
                TAKEN_VERIFIED
            }
        })
}

impl ConfirmDraft {
    /// A draft holding the library's own entries for `paths`, in that order.
    pub(super) fn of_paths(library: &SharedLibrary, paths: &[PathBuf]) -> Self {
        let mut draft = Self::default();
        for path in paths {
            if let Some(game) = library
                .games
                .iter()
                .find(|game| game.archive.absolute_path == *path)
            {
                if draft.platform.is_empty() {
                    draft.platform = game.platform.clone();
                }
                draft.discs.push(DraftDisc {
                    game: game.archive.id,
                    title: game.title.clone(),
                    path: path.clone(),
                });
            }
        }
        draft
    }

    /// The games of the chosen system that are disc, disk or tape images and
    /// match the search, for the picker. Recomputed only when the system, the
    /// search or the library changed. Reads the loaded library only.
    pub(super) fn refresh_found(&mut self, library: &SharedLibrary) {
        let key = (
            self.platform.clone(),
            self.query.trim().to_lowercase(),
            Arc::as_ptr(library) as usize,
        );
        if self.found_for.as_ref() == Some(&key) {
            return;
        }
        self.found.clear();
        self.more = false;
        let games = library
            .by_platform
            .get(&self.platform)
            .into_iter()
            .flatten()
            .filter_map(|index| library.games.get(*index));
        for game in games {
            if game.archive.last_verified_missing_at.is_some()
                || !(key.1.is_empty() || game.title.to_lowercase().contains(&key.1))
                || record_from_catalogue(&game.archive).is_none()
            {
                continue;
            }
            if self.found.len() == PICKER_ROWS {
                self.more = true;
                break;
            }
            self.found.push(DraftCandidate {
                taken: taken_by(library, &game.archive.absolute_path),
                disc: DraftDisc {
                    game: game.archive.id,
                    title: game.title.clone(),
                    path: game.archive.absolute_path.clone(),
                },
            });
        }
        self.found_for = Some(key);
    }

    /// What the dialog says plainly before Confirm; the player may go on.
    pub(super) fn warnings(&self) -> Vec<String> {
        let names: Vec<String> = self
            .discs
            .iter()
            .filter_map(|disc| disc.path.file_stem())
            .map(|stem| stem.to_string_lossy().into_owned())
            .collect();
        player_confirmed::confirm_warnings(&names, None)
    }

    /// The library's own description of each chosen disc, in order: `Err`
    /// with the plain reason when they are not discs of one system.
    pub(super) fn records(
        &self,
        library: &SharedLibrary,
    ) -> Result<Vec<archivefs_core::media_set::MediaRecord>, String> {
        if self.discs.len() < 2 {
            return Err("Choose at least two discs.".into());
        }
        let records = self
            .discs
            .iter()
            .map(|disc| {
                library
                    .game(disc.game)
                    .filter(|game| game.archive.absolute_path == disc.path)
                    .and_then(|game| record_from_catalogue(&game.archive))
            })
            .collect::<Option<Vec<_>>>()
            .ok_or("One of these files is no longer in your library. Start again.")?;
        let first = &records[0];
        if first.platform.is_none()
            || records
                .iter()
                .any(|record| record.platform != first.platform || record.family != first.family)
        {
            return Err(
                "These files are not all discs of one system, so they cannot be one game.".into(),
            );
        }
        Ok(records)
    }
}

/// Saves the player's confirmation. Runs on the background worker: it reads
/// the files' facts and writes the confirmations file. Returns what to say.
pub(super) fn confirm_disc_order(
    database: &std::path::Path,
    discs: &[PathBuf],
    records: &[archivefs_core::media_set::MediaRecord],
) -> Result<String, String> {
    let order = player_confirmed::PlayerConfirmedOrder::capture(discs)?;
    if player_confirmed::player_confirmed_set(&order, records).is_none() {
        return Err(
            "These files are not all discs of one system, so they were not saved as one game."
                .into(),
        );
    }
    player_confirmed::PlayerConfirmedStore::beside_database(database).confirm(order)?;
    Ok(format!(
        "{} discs are now one game, confirmed by you. No file was changed. Remove confirmation undoes this.",
        discs.len()
    ))
}

/// Removes the confirmation naming `discs`: the undo of Confirm. Runs on the
/// background worker.
pub(super) fn remove_disc_order(
    database: &std::path::Path,
    discs: &[PathBuf],
) -> Result<String, String> {
    if player_confirmed::PlayerConfirmedStore::beside_database(database).remove(discs)? {
        Ok("The confirmation was removed. No file was changed.".into())
    } else {
        Ok("There was no confirmation to remove. Nothing was changed.".into())
    }
}

/// What a click on one listed set asks for.
enum SetAction {
    Confirm(Vec<PathBuf>),
    Remove(Vec<PathBuf>),
}

impl MultiDiscState {
    fn should_start(&self, stale: bool) -> bool {
        (self.review.is_none() || stale) && self.job.is_none() && !self.failed
    }
}

const SHOWN_PER_GROUP: usize = 50;

impl App {
    fn media_sets_key(&self) -> usize {
        Arc::as_ptr(&self.library) as usize
    }

    fn start_media_sets_review(&mut self) {
        if self.multi.job.is_some() {
            return;
        }
        self.multi.failed = false;
        let id = self.activity.queue(
            "Looking for multi-disc games",
            Route::Section(Section::MultiDisc),
            false,
        );
        self.multi.job = Some(id);
        let key = self.media_sets_key();
        self.send(
            id,
            Command::MediaSetReview {
                library: self.library.clone(),
                key,
            },
        );
    }

    /// Starts the review when there is none or it is for an older library.
    /// Returns whether the shown review is stale.
    pub(super) fn ensure_media_sets_review(&mut self) -> bool {
        let stale = self
            .multi
            .review
            .as_ref()
            .is_some_and(|r| r.key != self.media_sets_key());
        if self.multi.should_start(stale) {
            self.start_media_sets_review();
        }
        stale
    }

    pub(super) fn media_sets_done(&mut self, review: MediaSetReview) {
        self.multi.job = None;
        // A result for an older library must never replace a newer one.
        if review.key == self.media_sets_key() {
            self.multi.review = Some(Arc::new(review));
        }
    }

    pub(super) fn media_sets_failed(&mut self) {
        self.multi.job = None;
        self.multi.failed = true;
    }

    /// Reads a saved Confirm or Remove confirmation back into the library,
    /// here and in the embedded launch side, as soon as no load is running.
    pub(super) fn reload_after_disc_order_change(&mut self, context: &egui::Context) {
        if !self.multi.reload_pending || self.load_job.is_some() {
            return;
        }
        self.multi.reload_pending = false;
        self.load(false);
        if let Some(native) = &mut self.native_workflows {
            native.refresh_after_discovery_undo(context.clone());
        }
    }

    fn start_disc_order_change(&mut self, title: &str, command: Command) {
        if self.multi.change_job.is_some() {
            return;
        }
        let id = self
            .activity
            .queue(title, Route::Section(Section::MultiDisc), false);
        self.multi.change_message = None;
        if self.send(id, command) {
            self.multi.change_job = Some(id);
        }
    }

    pub(super) fn disc_order_changed(&mut self, id: u64, message: String, context: &egui::Context) {
        if self.multi.change_job != Some(id) {
            return;
        }
        self.multi.change_job = None;
        self.multi.draft = None;
        self.activity.finish(id, message.clone(), None);
        self.multi.change_message = Some((true, message));
        self.multi.reload_pending = true;
        self.reload_after_disc_order_change(context);
    }

    pub(super) fn disc_order_failed(&mut self, id: u64, error: &str) {
        if self.multi.change_job != Some(id) {
            return;
        }
        self.multi.change_job = None;
        self.multi.change_message = Some((false, format!("Nothing was saved. {error}")));
    }

    /// The disc order being put together: its discs, the picker and Confirm.
    pub(super) fn confirm_draft_panel(&mut self, ui: &mut egui::Ui) {
        let Some(mut draft) = self.multi.draft.take() else {
            return;
        };
        let library = self.library.clone();
        let busy = self.multi.change_job.is_some();
        let mut keep = true;
        let mut confirm = false;
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.heading("Confirm disc order");
            ui.label(CONFIRM_EXPLANATION);
            if let Some(problem) = &library.confirmed_orders_problem {
                ui.colored_label(theme::danger(ui), problem);
            }
            if draft.discs.is_empty() {
                ui.horizontal_wrapped(|ui| {
                    ui.label("System");
                    egui::ComboBox::from_id_salt("confirm_disc_order_system")
                        .selected_text(if draft.platform.is_empty() {
                            "Choose a system"
                        } else {
                            draft.platform.as_str()
                        })
                        .show_ui(ui, |ui| {
                            for platform in library.platforms.keys() {
                                if ui
                                    .selectable_label(draft.platform == *platform, platform)
                                    .clicked()
                                {
                                    draft.platform = platform.clone();
                                }
                            }
                        });
                });
            } else {
                ui.label(format!(
                    "System: {} (every disc of one game comes from one system)",
                    draft.platform
                ));
            }
            for warning in draft.warnings() {
                ui.colored_label(
                    theme::warning(ui),
                    format!("{warning} You can still confirm if you know they belong together."),
                );
            }
            // (from, to) of a move; `to` of the list's length takes out.
            let mut change: Option<(usize, usize)> = None;
            let count = draft.discs.len();
            for (index, disc) in draft.discs.iter().enumerate() {
                ui.push_id(("confirm_disc", index), |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label(RichText::new(format!("Disc {}", index + 1)).strong());
                        ui.label(&disc.title);
                        if ui
                            .add_enabled(index > 0, egui::Button::new("Move up"))
                            .clicked()
                        {
                            change = Some((index, index - 1));
                        }
                        if ui
                            .add_enabled(index + 1 < count, egui::Button::new("Move down"))
                            .clicked()
                        {
                            change = Some((index, index + 1));
                        }
                        if ui.button("Take out").clicked() {
                            change = Some((index, count));
                        }
                    });
                    ui.small(disc.path.display().to_string());
                });
            }
            match change {
                Some((from, to)) if to == count => {
                    draft.discs.remove(from);
                }
                Some((from, to)) => draft.discs.swap(from, to),
                None => {}
            }
            if !draft.platform.is_empty() {
                ui.separator();
                ui.label(format!("Add a disc from your {} games", draft.platform));
                ui.horizontal_wrapped(|ui| {
                    ui.label("Search");
                    ui.add(
                        egui::TextEdit::singleline(&mut draft.query)
                            .desired_width(220.0)
                            .hint_text("part of the name"),
                    );
                });
                draft.refresh_found(&library);
                let mut add: Option<DraftDisc> = None;
                let full = draft.discs.len() >= player_confirmed::MAX_CONFIRMED_DISCS;
                // Never squeezed by the discs chosen above it: at least
                // PICKER_MIN_ROWS rows stay visible (the page scrolls instead).
                let row = ui.spacing().interact_size.y + ui.spacing().item_spacing.y;
                let shown = PICKER_MIN_ROWS * row;
                egui::ScrollArea::vertical()
                    .id_salt("confirm_disc_picker")
                    .min_scrolled_height(shown)
                    .max_height(shown.max(220.0))
                    .show(ui, |ui| {
                        for candidate in &draft.found {
                            let chosen = draft
                                .discs
                                .iter()
                                .any(|disc| disc.path == candidate.disc.path);
                            ui.push_id(("confirm_disc_candidate", candidate.disc.game), |ui| {
                                ui.horizontal_wrapped(|ui| {
                                    if let Some(taken) = candidate.taken {
                                        ui.add_enabled(false, egui::Button::new("Add"));
                                        ui.label(&candidate.disc.title);
                                        ui.small(taken);
                                    } else if chosen {
                                        ui.add_enabled(false, egui::Button::new("Added"));
                                        ui.label(&candidate.disc.title);
                                    } else {
                                        if ui.add_enabled(!full, egui::Button::new("Add")).clicked()
                                        {
                                            add = Some(candidate.disc.clone());
                                        }
                                        ui.label(&candidate.disc.title);
                                    }
                                });
                            });
                        }
                        if draft.found.is_empty() {
                            ui.small("No disc, disk or tape image of this system matches.");
                        }
                        if draft.more {
                            ui.small("More games match. Type more of the name to narrow the list.");
                        }
                    });
                if let Some(disc) = add {
                    draft.discs.push(disc);
                }
            }
            ui.separator();
            ui.small(CONFIRM_UNDO);
            ui.horizontal_wrapped(|ui| {
                let ready =
                    draft.discs.len() >= 2 && !busy && library.confirmed_orders_problem.is_none();
                if ui
                    .add_enabled(
                        ready,
                        egui::Button::new(format!(
                            "Confirm these {} discs in this order",
                            draft.discs.len()
                        )),
                    )
                    .clicked()
                {
                    confirm = true;
                }
                if busy {
                    ui.spinner();
                }
                if ui.button("Cancel").clicked() {
                    keep = false;
                }
            });
        });
        if confirm {
            match draft.records(&library) {
                Ok(records) => {
                    let discs = draft.discs.iter().map(|disc| disc.path.clone()).collect();
                    self.start_disc_order_change(
                        "Saving your confirmed disc order",
                        Command::ConfirmDiscOrder { discs, records },
                    );
                }
                Err(reason) => self.multi.change_message = Some((false, reason)),
            }
        }
        if keep {
            self.multi.draft = Some(draft);
        }
    }

    pub(super) fn multi_disc_page(&mut self, ui: &mut egui::Ui) {
        ui.heading("Are my multi-disc games complete?");
        if self.library.games.is_empty() {
            ui.label("There are no games in the catalogue yet, so there is nothing to check.");
            if ui.button("Open Sources").clicked() {
                self.go(Route::Section(Section::Sources));
            }
            return;
        }
        if self.multi.failed {
            ui.colored_label(theme::warning(ui), "The multi-disc check could not finish. Nothing was changed. Retry the check, or open Activity for details.");
            ui.horizontal_wrapped(|ui| {
                if ui.button("Retry multi-disc check").clicked() {
                    self.start_media_sets_review();
                }
                if ui.button("Open Activity details").clicked() {
                    self.go(Route::Section(Section::Activity));
                }
            });
        }
        let stale = self.ensure_media_sets_review();
        ui.label("Shown from your catalogue: no files were opened or changed. For a verified set, or one you confirmed, Play gives the emulator every disc.");
        if ui
            .link("Media Sets: every set by engine state, including Floppy and Tape ›")
            .clicked()
        {
            self.go(Route::Tool(super::routes::ToolPage::MediaSets));
        }
        ui.horizontal_wrapped(|ui| {
            if self.multi.job.is_some() {
                ui.spinner();
                ui.label("Looking for multi-disc games… you can keep browsing.");
            } else if ui.button("Check again").clicked() {
                self.multi.review = None;
                self.start_media_sets_review();
            }
        });
        if let Some((ok, message)) = &self.multi.change_message {
            let colour = if *ok {
                theme::success(ui)
            } else {
                theme::danger(ui)
            };
            ui.colored_label(colour, message);
        }
        if self.multi.draft.is_some() {
            self.confirm_draft_panel(ui);
        } else {
            ui.horizontal_wrapped(|ui| {
                if ui.button("Group discs myself…").clicked() {
                    self.multi.change_message = None;
                    self.multi.draft = Some(ConfirmDraft::default());
                }
                ui.small("For a game EmuWiz did not recognise as a set: pick its discs from one system and put them in order.");
            });
        }
        let Some(review) = self.multi.review.clone() else {
            return;
        };
        if stale {
            ui.colored_label(theme::warning(ui), "These are results from an earlier library view. Wait for the new check before relying on them.");
        }
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.label(RichText::new(headline(&review)).strong());
            ui.small(format!(
                "{} single-disc item(s) are not listed.",
                review.single_media
            ));
        });
        if review.sets.is_empty() {
            ui.label("No multi-disc games found in your catalogue.");
            return;
        }
        ui.horizontal_wrapped(|ui| {
            for (chip, label) in [
                (Chip::All, "All"),
                (Chip::Attention, "Needs attention"),
                (Chip::Ready, "Ready"),
            ] {
                if ui
                    .selectable_label(self.multi.chip == chip, label)
                    .clicked()
                {
                    self.multi.chip = chip;
                }
            }
            ui.label("Search");
            ui.add(
                egui::TextEdit::singleline(&mut self.multi.query)
                    .desired_width(180.0)
                    .hint_text("title or path"),
            );
        });
        let query = self.multi.query.trim().to_lowercase();
        let chip = self.multi.chip;
        let mut go: Option<Route> = None;
        let mut action: Option<SetAction> = None;
        let changing = self.multi.change_job.is_some() || self.multi.draft.is_some();
        for bucket in Bucket::ALL {
            let visible: Vec<&SetView> = review
                .sets
                .iter()
                .filter(|s| s.bucket == bucket)
                .filter(|s| match chip {
                    Chip::All => true,
                    Chip::Attention => s.bucket.needs_attention(),
                    Chip::Ready => s.bucket == Bucket::Ready,
                })
                .filter(|s| query.is_empty() || s.search.contains(&query))
                .collect();
            if visible.is_empty() {
                continue;
            }
            let all = self.multi.show_all.contains(&bucket);
            egui::CollapsingHeader::new(
                RichText::new(format!("{} ({})", bucket.title(), visible.len())).strong(),
            )
            .id_salt(("multidisc_bucket", bucket as u8))
            .default_open(bucket.needs_attention())
            .show(ui, |ui| {
                ui.label(bucket.meaning());
                let take = if all { visible.len() } else { SHOWN_PER_GROUP };
                for set in visible.iter().take(take) {
                    show_set(ui, set, &mut go, &mut action, changing);
                }
                if visible.len() > take
                    && ui
                        .button(format!("Show {} more", visible.len() - take))
                        .clicked()
                {
                    self.multi.show_all.insert(bucket);
                }
            });
        }
        if let Some(route) = go {
            self.go(route);
        }
        match action {
            Some(SetAction::Confirm(paths)) => {
                self.multi.change_message = None;
                self.multi.draft = Some(ConfirmDraft::of_paths(&self.library, &paths));
            }
            Some(SetAction::Remove(discs)) => self.start_disc_order_change(
                "Removing your confirmed disc order",
                Command::RemoveDiscOrder { discs },
            ),
            None => {}
        }
    }
}

fn show_set(
    ui: &mut egui::Ui,
    set: &SetView,
    go: &mut Option<Route>,
    action: &mut Option<SetAction>,
    changing: bool,
) {
    ui.push_id(&set.title, |ui| {
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&set.title).strong());
                ui.small(format!("{} · {} · {}", set.platform, set.media, set.state));
            });
            ui.label(&set.completeness);
            if set.filename_only {
                ui.small("Only the file names suggest these belong together; nothing in the files confirms it.");
            }
            if set.can_confirm {
                ui.small("If you know these are the discs of one game, you can confirm their order yourself and play with disc changes.");
            }
            if !set.present.is_empty() {
                ui.small(format!("Found: {}", set.present.join(" · ")));
            }
            if !set.missing.is_empty() {
                ui.colored_label(theme::warning(ui), format!("Not found: {}", set.missing.join(" · ")));
            }
            for conflict in &set.conflicts {
                ui.colored_label(theme::danger(ui), conflict);
            }
            ui.collapsing(format!("Details — {}", set.title), |ui| {
                for member in &set.members {
                    ui.label(RichText::new(&member.label).strong());
                    for path in &member.paths {
                        ui.small(path);
                    }
                }
                ui.add_space(4.0);
                for line in &set.why {
                    ui.small(line);
                }
            });
            if !set.swap.is_empty() {
                ui.collapsing(format!("Disc swap order — {}", set.title), |ui| {
                    ui.small("A verified set, or one you confirmed, plays as one game with the discs in this order. Change discs in the emulator.");
                    for line in &set.swap {
                        ui.small(line);
                    }
                });
            }
            ui.horizontal_wrapped(|ui| {
                if let Some(id) = set.game_id
                    && ui.button("Open game details").clicked()
                {
                    *go = Some(Route::Game(id));
                }
                if matches!(set.bucket, Bucket::MissingDisc | Bucket::CantTell)
                    && ui.button("Check my sources").clicked()
                {
                    *go = Some(Route::Section(Section::Sources));
                }
                if set.bucket == Bucket::Conflicting && ui.button("Review in Duplicates").clicked() {
                    *go = Some(Route::Section(Section::Duplicates));
                }
                if set.can_confirm
                    && ui
                        .add_enabled(!changing, egui::Button::new("Confirm disc order…"))
                        .clicked()
                {
                    *action = Some(SetAction::Confirm(set.ordered_paths.clone()));
                }
                if set.confirmed
                    && ui
                        .add_enabled(!changing, egui::Button::new("Remove confirmation"))
                        .on_hover_text("Undoes your confirmation. No file is changed.")
                        .clicked()
                {
                    *action = Some(SetAction::Remove(set.ordered_paths.clone()));
                }
            });
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use ConflictKind::*;

    #[test]
    fn every_conflict_kind_has_a_friendly_primary_label() {
        let all = [
            PlatformConflict,
            ReleaseConflict,
            VariantConflict,
            OrdinalConflict,
            SideConflict,
            RoleConflict,
            CountConflict,
            IdentityConflict,
            CompetingMedia,
            MissingMedium,
            MissingSide,
            UnknownCount,
            UnknownOrdinal,
            UnprovenGrouping,
            UnsupportedFormat,
            InvalidEvidence,
            UnavailableRepresentation,
            UnresolvedRepresentation,
            RelationshipConflict,
        ];
        assert_eq!(all.len(), 19);
        for kind in all {
            let label = conflict_label(kind);
            assert_ne!(label, format!("{kind:?}"));
            assert!(label.contains(' '), "{kind:?} label should be a sentence");
        }
    }
}

#[cfg(test)]
mod retry_tests {
    use super::*;
    #[test]
    fn failed_multi_disc_check_waits_for_an_explicit_retry() {
        let mut state = MultiDiscState::default();
        assert!(state.should_start(false));
        state.failed = true;
        assert!(!state.should_start(false));
        assert!(!state.should_start(true));
        state.failed = false;
        state.job = Some(1);
        assert!(!state.should_start(true));
    }
}
