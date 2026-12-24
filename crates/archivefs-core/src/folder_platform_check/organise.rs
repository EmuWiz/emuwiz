//! "Organise my games": turns platform-check results into organisation plans
//! and applies them through the shared journalled organiser.
//!
//! Only [`Tier::is_movable`] findings move to a platform folder, and (when the
//! person asks) checked games with no platform evidence move to
//! [`UNKNOWN_FOLDER`]. Ambiguous and Probable results never move. Each plan is
//! per registered source folder, so a move never leaves its source root (the
//! organiser refuses cross-filesystem moves anyway). The destination is the
//! source root's existing folder for the platform (`nes`, `snes`, ...) or the
//! canonical registry folder, created on apply. Platform corrections commit in
//! the same SQLite transaction as each move; History/Undo reverses both.

use super::{Finding, Tier};
use crate::dat::rename_apply::{ApplyError, ApplyOutcome};
use crate::dat::rom_organisation::{
    OrganisationCandidate, OrganisationMode, OrganisationPlan, OrganisationPlanRequest,
    PlatformCorrection, build_organisation_plan, build_organisation_transaction,
};
use crate::platform::identity::{
    PlatformIdentityConfidence, PlatformIdentityEvidence, PlatformIdentityResolution,
    PlatformIdentitySource,
};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

pub mod folder_move;
mod save_guard;
pub use save_guard::RETROARCH_UNSURE;

/// Literal destination for checked games with no identifiable platform.
pub const UNKNOWN_FOLDER: &str = "Unnamed/Unknown";

/// A checked game with no platform evidence at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownGame {
    pub archive_id: i64,
    pub path: PathBuf,
}

/// A game the person assigned to a system themselves, sitting outside that
/// system's folder. It moves with its manual choice unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChosenGame {
    pub archive_id: i64,
    pub path: PathBuf,
    pub platform: String,
}

/// A file that moves with its set's lead (a CUE/GDI track, an M3U disc).
#[derive(Debug, Clone)]
pub struct SetMember {
    pub path: PathBuf,
    pub destination: PathBuf,
    /// Captured at preview; apply refuses if the file changed since.
    pub identity: Option<crate::dat::rename_apply::model::ObjectIdentity>,
    /// The member's own library binding, when it has a library row.
    pub binding: Option<serde_json::Value>,
}

/// One source folder's plan plus the corrections sealed into it.
#[derive(Debug, Clone)]
pub struct RootPlan {
    pub root: PathBuf,
    pub plan: OrganisationPlan,
    pub corrections: BTreeMap<PathBuf, PlatformCorrection>,
    /// Plain reason for every finding that was not offered for a move.
    pub left_alone: Vec<(PathBuf, String)>,
    /// Set leads -> the files that move with them, as one unit.
    pub sets: BTreeMap<PathBuf, Vec<SetMember>>,
    /// Picked games the library has no row for.
    pub uncatalogued: BTreeSet<PathBuf>,
    /// Game (set lead) -> the saves beside it that move with it, sealed by
    /// [`hold_for_saves`]. Apply journals them with the game and holds the
    /// game when they changed since.
    pub saves: BTreeMap<PathBuf, Vec<SaveAlong>>,
    /// RetroArch was open and EmuWiz could not tell whether it has one of
    /// the games that move ([`save_guard::RETROARCH_UNSURE`]).
    pub retroarch_unsure: bool,
}

/// A save beside a game that moves with it, keeping its name.
#[derive(Debug, Clone)]
pub struct SaveAlong {
    pub path: PathBuf,
    pub destination: PathBuf,
    /// Captured at preview; Apply holds the game if the save changed since.
    pub identity: crate::dat::rename_apply::model::ObjectIdentity,
}

fn correction_for(finding: &Finding) -> Option<PlatformCorrection> {
    match finding.tier {
        Tier::Confirmed => Some(PlatformCorrection {
            platform: finding.detected.clone(),
            source: crate::database::VERIFIED_DAT_PLATFORM_SOURCE,
        }),
        Tier::PlatformConfirmed => Some(PlatformCorrection {
            platform: finding.detected.clone(),
            source: "header_identity",
        }),
        Tier::Probable | Tier::Ambiguous => None,
    }
}

fn resolution(
    correction: &PlatformCorrection,
    generation: u64,
    finding: &Finding,
) -> PlatformIdentityResolution {
    let (source, confidence) = if correction.source == "header_identity" {
        (
            PlatformIdentitySource::ExistingStrongIdentity,
            PlatformIdentityConfidence::Strong,
        )
    } else {
        (
            PlatformIdentitySource::VerifiedDat,
            PlatformIdentityConfidence::Verified,
        )
    };
    PlatformIdentityResolution::Resolved {
        generation,
        platform: correction.platform.clone(),
        display_name: crate::platform::display_name_for(&correction.platform).to_string(),
        confidence,
        evidence: vec![PlatformIdentityEvidence {
            platform: correction.platform.clone(),
            source,
            confidence,
            generation,
            detail: finding.lines.join(" "),
        }],
    }
}

/// The registered source root holding `path` (longest match).
pub fn root_of<'a>(path: &Path, roots: &'a [PathBuf]) -> Option<&'a PathBuf> {
    roots
        .iter()
        .filter(|root| path.starts_with(root))
        .max_by_key(|root| root.components().count())
}

fn why_left(tier: Tier) -> &'static str {
    match tier {
        Tier::Probable => {
            "Only a structural heuristic points at another system; nothing was moved. Use Choose system if you know it."
        }
        Tier::Ambiguous => {
            "The evidence points at more than one system; nothing was moved. Review it and choose the system."
        }
        _ => "",
    }
}

/// Builds the read-only plans, one per source root. Never touches the disk
/// beyond reading object kinds and destination occupancy.
pub fn plan_organisation(
    findings: &[&Finding],
    unknown: &[UnknownGame],
    roots: &[PathBuf],
    generation: u64,
) -> Vec<RootPlan> {
    plan_organisation_with_choices(findings, &[], unknown, roots, generation)
}

/// [`plan_organisation`] plus games whose system the person chose.
/// One root's planning inputs: candidates, platform corrections, and the
/// games left alone with their reasons.
type RootParts = (
    Vec<OrganisationCandidate>,
    BTreeMap<PathBuf, PlatformCorrection>,
    Vec<(PathBuf, String)>,
);

pub fn plan_organisation_with_choices(
    findings: &[&Finding],
    chosen: &[ChosenGame],
    unknown: &[UnknownGame],
    roots: &[PathBuf],
    generation: u64,
) -> Vec<RootPlan> {
    let (mut plans, outside) =
        plan_organisation_with_exclusions(findings, chosen, unknown, roots, generation);
    if let Some(first) = plans.first_mut() {
        first.left_alone.extend(outside);
    }
    plans
}

/// Plain reason shown for a game that is not inside any registered source
/// folder. Organise never moves such a file.
pub const OUTSIDE_SOURCES_REASON: &str = "Outside every library source folder, so EmuWiz cannot keep its records and will not move it. To organise it, add its folder in Sources & Providers and scan it, or move it into a source folder yourself.";

/// [`plan_organisation_with_choices`], but games outside every registered
/// source folder come back separately (path, reason) instead of riding on the
/// first plan, so they are reported even when no plan exists at all.
pub fn plan_organisation_with_exclusions(
    findings: &[&Finding],
    chosen: &[ChosenGame],
    unknown: &[UnknownGame],
    roots: &[PathBuf],
    generation: u64,
) -> (Vec<RootPlan>, Vec<(PathBuf, String)>) {
    let mut by_root: BTreeMap<PathBuf, RootParts> = BTreeMap::new();
    let mut orphans = Vec::new();
    // Package boundaries first: a set moves whole, a member never alone, and
    // anything that cannot be bounded stays put with the reason.
    let mut resolver = crate::game_package::PackageResolver::new();
    let all_paths: Vec<&Path> = findings
        .iter()
        .map(|f| f.path.as_path())
        .chain(chosen.iter().map(|g| g.path.as_path()))
        .chain(unknown.iter().map(|g| g.path.as_path()))
        .collect();
    let mut packages: BTreeMap<PathBuf, Result<crate::game_package::GamePackage, String>> =
        BTreeMap::new();
    for path in &all_paths {
        packages.insert(path.to_path_buf(), resolver.package_of(path));
    }
    let members_of_leads: BTreeSet<PathBuf> = packages
        .values()
        .flatten()
        .flat_map(|p| p.paths().into_iter().skip(1))
        .collect();
    let mut refused: Vec<(PathBuf, PathBuf, String)> = Vec::new();
    let mut unrooted: Vec<PathBuf> = Vec::new();
    let mut usable = |path: &Path| -> bool {
        match packages.get(path) {
            Some(Ok(p)) if p.shape == crate::game_package::PackageShape::GameFolder => {
                match root_of(path, roots) {
                    Some(root) => refused.push((
                        root.clone(),
                        path.to_path_buf(),
                        "This game is a folder; it is offered under Game folders.".into(),
                    )),
                    None => unrooted.push(path.to_path_buf()),
                }
                false
            }
            Some(Ok(_)) => true,
            // Moves with a set that is itself being organised.
            Some(Err(_)) if members_of_leads.contains(path) => false,
            Some(Err(why)) => {
                match root_of(path, roots) {
                    Some(root) => refused.push((
                        root.clone(),
                        path.to_path_buf(),
                        format!("Not moved: {why}."),
                    )),
                    None => unrooted.push(path.to_path_buf()),
                }
                false
            }
            None => false,
        }
    };
    let findings: Vec<&Finding> = findings
        .iter()
        .copied()
        .filter(|f| usable(&f.path))
        .collect();
    let chosen: Vec<&ChosenGame> = chosen.iter().filter(|g| usable(&g.path)).collect();
    let unknown: Vec<&UnknownGame> = unknown.iter().filter(|g| usable(&g.path)).collect();
    orphans.extend(unrooted);
    for finding in &findings {
        let Some(root) = root_of(&finding.path, roots) else {
            orphans.push(finding.path.clone());
            continue;
        };
        let slot = by_root.entry(root.clone()).or_default();
        match correction_for(finding) {
            Some(correction) => {
                slot.0.push(OrganisationCandidate {
                    source_path: finding.path.clone(),
                    resolution: resolution(&correction, generation, finding),
                    canonical_name: None,
                    content_classification: None,
                    original_metadata: Default::default(),
                });
                slot.1.insert(finding.path.clone(), correction);
            }
            None => slot
                .2
                .push((finding.path.clone(), why_left(finding.tier).to_string())),
        }
    }
    for game in &chosen {
        let Some(root) = root_of(&game.path, roots) else {
            orphans.push(game.path.clone());
            continue;
        };
        by_root
            .entry(root.clone())
            .or_default()
            .0
            .push(OrganisationCandidate {
                source_path: game.path.clone(),
                resolution: PlatformIdentityResolution::Resolved {
                    generation,
                    platform: game.platform.clone(),
                    display_name: crate::platform::display_name_for(&game.platform).to_string(),
                    confidence: PlatformIdentityConfidence::High,
                    evidence: vec![PlatformIdentityEvidence {
                        platform: game.platform.clone(),
                        source: PlatformIdentitySource::Manual,
                        confidence: PlatformIdentityConfidence::High,
                        generation,
                        detail: "your system choice".into(),
                    }],
                },
                canonical_name: None,
                content_classification: None,
                original_metadata: Default::default(),
            });
    }
    let mut unknown_roots = BTreeSet::new();
    for game in &unknown {
        let Some(root) = root_of(&game.path, roots) else {
            orphans.push(game.path.clone());
            continue;
        };
        unknown_roots.insert(root.clone());
        by_root
            .entry(root.clone())
            .or_default()
            .0
            .push(OrganisationCandidate {
                source_path: game.path.clone(),
                resolution: PlatformIdentityResolution::Unknown { generation },
                canonical_name: None,
                content_classification: None,
                original_metadata: Default::default(),
            });
    }
    for (root, path, why) in refused {
        by_root.entry(root).or_default().2.push((path, why));
    }
    // Chosen games without an archive id were picked from disk.
    let picked_files: BTreeSet<PathBuf> = chosen
        .iter()
        .filter(|g| g.archive_id == 0)
        .map(|g| g.path.clone())
        .collect();
    let unknown_folder = Path::new(UNKNOWN_FOLDER);
    let plans: Vec<RootPlan> = by_root
        .into_iter()
        .map(|(root, (candidates, corrections, left_alone))| {
            let mut plan = build_organisation_plan(&OrganisationPlanRequest {
                master_root: &root,
                mode: OrganisationMode::MoveRealFile,
                content_policy: crate::dat::classification::ContentSelectionPolicy::AllEntries,
                candidates: &candidates,
                generation,
                unknown_folder: unknown_roots.contains(&root).then_some(unknown_folder),
                preferred_folders: None,
                link_target_roots: None,
            });
            let sets = attach_sets(&mut plan, &packages);
            let uncatalogued = picked_files
                .iter()
                .filter(|p| p.starts_with(&root))
                .cloned()
                .collect();
            RootPlan {
                root,
                plan,
                corrections,
                left_alone,
                sets,
                uncatalogued,
                saves: BTreeMap::new(),
                retroarch_unsure: false,
            }
        })
        .collect();
    orphans.sort();
    orphans.dedup();
    let outside = orphans
        .into_iter()
        .map(|p| (p, OUTSIDE_SOURCES_REASON.to_string()))
        .collect();
    (plans, outside)
}

/// Gives every Suggested set lead its members' destinations (beside the
/// lead's). A member destination that is taken, or claimed twice, turns the
/// whole set into a collision: nothing in it moves.
fn attach_sets(
    plan: &mut OrganisationPlan,
    packages: &BTreeMap<PathBuf, Result<crate::game_package::GamePackage, String>>,
) -> BTreeMap<PathBuf, Vec<SetMember>> {
    use crate::dat::rom_organisation::OrganisationStatus;
    let mut sets = BTreeMap::new();
    let mut claimed: BTreeSet<PathBuf> = plan
        .suggested()
        .map(|e| e.destination_path.clone())
        .collect();
    for entry in &mut plan.entries {
        let Some(Ok(package)) = packages.get(&entry.source_path) else {
            continue;
        };
        let crate::game_package::PackageShape::FileSet { members } = &package.shape else {
            continue;
        };
        if entry.status != OrganisationStatus::Suggested {
            continue;
        }
        let Some(folder) = entry.destination_path.parent() else {
            continue;
        };
        let mut list = Vec::new();
        let mut clash = None;
        for member in members {
            let Some(file) = member.file_name() else {
                clash = Some(format!("{} has no file name", member.display()));
                break;
            };
            let destination = folder.join(file);
            if std::fs::symlink_metadata(&destination).is_ok()
                || !claimed.insert(destination.clone())
            {
                clash = Some(format!(
                    "{} already exists at the destination; nothing is ever overwritten",
                    file.to_string_lossy()
                ));
                break;
            }
            list.push(SetMember {
                path: member.clone(),
                destination,
                identity: None,
                binding: None,
            });
        }
        match clash {
            Some(why) => {
                entry.status = OrganisationStatus::Conflict;
                entry.reason = Some(format!("The set cannot move complete: {why}."));
            }
            None => {
                sets.insert(entry.source_path.clone(), list);
            }
        }
    }
    sets
}

fn member_entry(
    lead: &Path,
    member: &SetMember,
    identity: crate::dat::rename_apply::model::ObjectIdentity,
) -> crate::dat::rename_apply::model::TransactionEntry {
    use crate::dat::rename_apply::model::{EntryState, TransactionEntry, TransactionOperation};
    let mut unknown = BTreeMap::from([(
        crate::database::organisation_paths::COMPANION_KEY.to_string(),
        serde_json::json!({"lead": lead.to_string_lossy()}),
    )]);
    if let Some(binding) = &member.binding {
        unknown.insert("organisation_catalogue_v1".into(), binding.clone());
    }
    let base = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    TransactionEntry {
        source_path: member.path.clone(),
        destination_path: member.destination.clone(),
        original_basename: base(&member.path),
        proposed_basename: base(&member.destination),
        identity,
        operation: TransactionOperation::RenameMove,
        preflight_passed: false,
        preflight_failures: Vec::new(),
        state: EntryState::Planned,
        failure_reason: None,
        applied_at_unix: None,
        rolled_back_at_unix: None,
        unknown,
    }
}

/// A picked game the library has no row for moves unbound; one that does
/// have a row (it was catalogued after all) keeps its binding.
fn mark_uncatalogued(
    entry: &mut crate::dat::rename_apply::model::TransactionEntry,
    uncatalogued: &BTreeSet<PathBuf>,
    database: &crate::Database,
) -> Result<(), String> {
    if uncatalogued.contains(&entry.source_path)
        && database
            .find_archive_id_by_absolute_path(&entry.source_path)
            .map_err(|e| e.to_string())?
            .is_none()
    {
        entry.unknown.insert(
            crate::database::organisation_paths::UNCATALOGUED_KEY.into(),
            serde_json::json!(true),
        );
    }
    Ok(())
}

/// Seals the catalogue bindings (paths + platform corrections) into the plan,
/// and captures every set member's identity and binding.
/// A failure means the preview is stale or unsafe and must be rebuilt.
pub fn prepare(root_plan: &mut RootPlan, database: &crate::Database) -> Result<(), String> {
    let plan = &mut root_plan.plan;
    if plan.suggested().next().is_none() {
        return Ok(());
    }
    let approved: BTreeSet<String> = plan
        .suggested()
        .map(|e| e.source_path.to_string_lossy().into_owned())
        .collect();
    let mut transaction = build_organisation_transaction(plan, &approved, plan.generation)?;
    for entry in &mut transaction.entries {
        if let Some(correction) = root_plan.corrections.get(&entry.source_path) {
            entry.unknown.insert(
                crate::database::organisation_paths::PLATFORM_CHANGE_KEY.into(),
                serde_json::json!({"platform": correction.platform, "source": correction.source}),
            );
        }
        mark_uncatalogued(entry, &root_plan.uncatalogued, database)?;
    }
    for (lead, members) in &mut root_plan.sets {
        for member in members.iter_mut() {
            let identity = crate::dat::rename_apply::identity::capture_identity(&member.path)
                .map_err(|e| format!("{}: {e}", member.path.display()))?;
            member.identity = Some(identity.clone());
            transaction
                .entries
                .push(member_entry(lead, member, identity));
        }
    }
    crate::database::organisation_paths::bind(&mut transaction, database)?;
    for entry in &mut plan.entries {
        if let Some(bound) = transaction
            .entries
            .iter()
            .find(|e| e.source_path == entry.source_path)
        {
            entry.catalogue_binding = bound.unknown.get("organisation_catalogue_v1").cloned();
        }
    }
    for members in root_plan.sets.values_mut() {
        for member in members.iter_mut() {
            member.binding = transaction
                .entries
                .iter()
                .find(|e| e.source_path == member.path)
                .and_then(|e| e.unknown.get("organisation_catalogue_v1").cloned());
        }
    }
    Ok(())
}

/// Applies the approved entries with the shared journalled executor. The
/// journal lands in `journal_dir` (the History folder), so Undo is the
/// ordinary organisation Undo.
pub fn apply(
    root_plan: &RootPlan,
    approved: &BTreeSet<String>,
    database: &crate::Database,
    journal_dir: &Path,
    cancel: &AtomicBool,
) -> Result<
    ApplyOutcome,
    (
        ApplyError,
        Option<Box<crate::dat::rename_apply::RenameTransaction>>,
    ),
> {
    let plan = &root_plan.plan;
    // A file of a disc set an earlier operation left in two places never
    // moves, nor does anything move onto one of its places; History that
    // cannot be read refuses (nothing has changed yet).
    let mut touched: Vec<&Path> = Vec::new();
    for entry in &plan.entries {
        if approved.contains(&*entry.source_path.to_string_lossy()) {
            touched.extend([
                entry.source_path.as_path(),
                entry.destination_path.as_path(),
            ]);
            if let Some(members) = root_plan.sets.get(&entry.source_path) {
                for member in members {
                    touched.extend([member.path.as_path(), member.destination.as_path()]);
                }
            }
        }
    }
    crate::dat::rom_organisation::rename_guard::refuse_split_disc_set_paths(touched, journal_dir)
        .map_err(|e| (ApplyError::Journal(e), None))?;
    let mut transaction = build_organisation_transaction(plan, approved, plan.generation)
        .map_err(|e| (ApplyError::Journal(e), None))?;
    for entry in &mut transaction.entries {
        if !entry.unknown.contains_key("organisation_catalogue_v1")
            && root_plan.uncatalogued.contains(&entry.source_path)
        {
            entry.unknown.insert(
                crate::database::organisation_paths::UNCATALOGUED_KEY.into(),
                serde_json::json!(true),
            );
        }
    }
    for (lead, members) in &root_plan.sets {
        if !approved.contains(&*lead.to_string_lossy()) {
            continue;
        }
        for member in members {
            let identity = member.identity.clone().ok_or_else(|| {
                (
                    ApplyError::Journal("the set preview was not sealed; preview again".into()),
                    None,
                )
            })?;
            transaction
                .entries
                .push(member_entry(lead, member, identity));
        }
    }
    // Saves beside a game move with it, in this same transaction: Undo and
    // Recover treat them as the rename's saves (organisation_paths SAVE_KEY).
    for (game, saves) in &root_plan.saves {
        if !approved.contains(&*game.to_string_lossy()) {
            continue;
        }
        for save in saves {
            transaction
                .entries
                .push(crate::dat::rom_organisation::game_rename::save_entry(
                    game,
                    &crate::dat::rom_organisation::game_rename::SaveRename {
                        source: save.path.clone(),
                        destination: save.destination.clone(),
                        identity: save.identity.clone(),
                    },
                ));
        }
    }
    // Each game's saves directly after it (and after its set): a Stop or a
    // crash between a game and its saves leaves the shortest gap, and the
    // executor finishes the saves of a game that already moved.
    if !root_plan.saves.is_empty() {
        saves_after_their_games(&mut transaction.entries);
    }
    let has_sets = !root_plan.sets.is_empty() || !root_plan.saves.is_empty();
    // Approving a set approves exactly the files it names.
    let mut approved = approved.clone();
    for (game, saves) in &root_plan.saves {
        if approved.contains(&*game.to_string_lossy()) {
            approved.extend(saves.iter().map(|s| s.path.to_string_lossy().into_owned()));
        }
    }
    for (lead, members) in &root_plan.sets {
        if approved.contains(&*lead.to_string_lossy()) {
            approved.extend(
                members
                    .iter()
                    .map(|m| m.path.to_string_lossy().into_owned()),
            );
        }
    }
    let approved = &approved;
    // Directly before the writes: a game (with its set) that would take a
    // name an Undo that did not finish still needs is held back with the
    // reason; the rest go on. Organise stays strict: History it cannot read
    // completely refuses (checked above as well).
    let watch = crate::dat::rom_organisation::game_rename::ReservedWatch::open(
        journal_dir,
        &transaction.transaction_id,
        true,
    )
    .map_err(|e| (ApplyError::Journal(e), None))?;
    // And a game whose saves the move would now leave behind (played since
    // the preview, RetroArch opened it, a save drive went away) is held with
    // the reason too.
    APPLY_UNSURE.with(|u| u.set(false));
    let saves = saves_gate(
        root_plan,
        Box::new(crate::transform::plan::save_locations),
        SAVE_STATE_FRESH_FOR,
    );
    let _hold_back = crate::dat::rename_apply::executor::HoldBack::enter(
        crate::dat::rom_organisation::rename_guard::reserved_names_gate(
            watch,
            &transaction.entries,
            Some(saves),
        ),
    );
    std::fs::create_dir_all(journal_dir).map_err(|e| (ApplyError::Journal(e.to_string()), None))?;
    let trusted =
        crate::safe_read::TrustedRoots::from_paths([
            std::fs::canonicalize(&root_plan.root).unwrap_or_else(|_| root_plan.root.clone())
        ]);
    let applied = crate::dat::rom_organisation::apply_organisation_transaction(
        &mut transaction,
        approved,
        plan.generation,
        trusted,
        journal_dir,
        cancel,
        plan.mode,
        &plan.master_root,
        database,
    );
    match applied {
        // A save that did not move with its game (not writable, or changed
        // between the check and its move): the executor stops there and
        // reports the run, so the game would be in its new folder and the
        // save in the old one. Everything this run moved is put back.
        Ok(outcome) => match separated_from_saves(&transaction) {
            None => Ok(outcome),
            Some(why) => {
                let said = put_back(&mut transaction, journal_dir, &plan.master_root);
                Err((
                    ApplyError::Journal(format!("{why} {said}")),
                    Some(Box::new(transaction)),
                ))
            }
        },
        // A set (or a game with its saves) moves whole or not at all: a
        // failure part-way puts back what this run already moved, and says
        // whether that worked.
        Err(error) if has_sets && transaction.applied_count() > 0 => {
            let said = put_back(&mut transaction, journal_dir, &plan.master_root);
            Err((
                ApplyError::Journal(format!("{error} {said}")),
                Some(Box::new(transaction)),
            ))
        }
        Err(error) => Err((error, Some(Box::new(transaction)))),
    }
}

/// Reorders `entries` so each save entry (SAVE_KEY, naming its game) comes
/// right after its game's last entry (the game, or the last file of its
/// set); everything else keeps its order.
fn saves_after_their_games(entries: &mut Vec<crate::dat::rename_apply::model::TransactionEntry>) {
    let game_of = |entry: &crate::dat::rename_apply::model::TransactionEntry| {
        entry
            .unknown
            .get(crate::database::organisation_paths::SAVE_KEY)
            .and_then(|v| v.get("game"))
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
    };
    let lead_of = |entry: &crate::dat::rename_apply::model::TransactionEntry| {
        entry
            .unknown
            .get(crate::database::organisation_paths::COMPANION_KEY)
            .and_then(|v| v.get("lead"))
            .and_then(|v| v.as_str())
            .map(PathBuf::from)
            .unwrap_or_else(|| entry.source_path.clone())
    };
    let (saves, rest): (Vec<_>, Vec<_>) = std::mem::take(entries)
        .into_iter()
        .partition(|entry| game_of(entry).is_some());
    // The last entry of each game (its lead, or its set's last member).
    let mut last: BTreeMap<PathBuf, usize> = BTreeMap::new();
    for (index, entry) in rest.iter().enumerate() {
        last.insert(lead_of(entry), index);
    }
    let mut after: BTreeMap<usize, Vec<_>> = BTreeMap::new();
    let mut unplaced = Vec::new();
    for save in saves {
        match game_of(&save).and_then(|game| last.get(&game).copied()) {
            Some(index) => after.entry(index).or_default().push(save),
            None => unplaced.push(save),
        }
    }
    for (index, entry) in rest.into_iter().enumerate() {
        entries.push(entry);
        entries.extend(after.remove(&index).unwrap_or_default());
    }
    entries.extend(unplaced);
}

/// A save entry and its game that did not end on the same side: the first
/// such save, with why it did not move.
fn separated_from_saves(
    transaction: &crate::dat::rename_apply::RenameTransaction,
) -> Option<String> {
    use crate::dat::rename_apply::model::EntryState;
    for save in &transaction.entries {
        let Some(game) = save
            .unknown
            .get(crate::database::organisation_paths::SAVE_KEY)
            .and_then(|v| v.get("game"))
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let Some(game) = transaction
            .entries
            .iter()
            .find(|e| e.source_path.as_os_str() == std::ffi::OsStr::new(game))
        else {
            continue;
        };
        if (game.state == EntryState::Applied) != (save.state == EntryState::Applied) {
            return Some(format!(
                "The save {} did not move with its game {} ({}).",
                save.source_path.display(),
                game.source_path.display(),
                save.failure_reason
                    .as_deref()
                    .or(game.failure_reason.as_deref())
                    .unwrap_or("it was not moved")
            ));
        }
    }
    None
}

/// Puts back everything this run moved; says what happened, never silently.
fn put_back(
    transaction: &mut crate::dat::rename_apply::RenameTransaction,
    journal_dir: &Path,
    master_root: &Path,
) -> String {
    use crate::dat::rename_apply::RollbackResult;
    match crate::dat::rom_organisation::rollback_organisation_transaction(
        transaction,
        journal_dir,
        &AtomicBool::new(false),
        master_root,
    ) {
        Ok(undo) => match undo.rollback.result {
            RollbackResult::FullyRolledBack => {
                "Everything this run had moved in this folder was put back where it was.".into()
            }
            RollbackResult::PartiallyRolledBack { failed, .. }
            | RollbackResult::RollbackFailed { failed } => {
                let first = failed
                    .first()
                    .map(|(path, why)| format!(": {} ({why})", path.display()))
                    .unwrap_or_default();
                format!(
                    "Putting this run back did not finish for {} file(s){first}. Nothing was deleted; History lists this run with Undo to finish it.",
                    failed.len()
                )
            }
        },
        Err(e) => format!(
            "Putting this run back failed ({e}). Nothing was deleted; History lists this run with Undo to finish it."
        ),
    }
}

/// A game folder offered for a move: found by its layout (a PS3 disc
/// folder) or picked by the person with a system they chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderCandidate {
    pub path: PathBuf,
    pub platform: String,
    pub evidence: String,
    /// The person chose this folder's system (not detected).
    pub chosen: bool,
}

/// Read-only previews for game folders.
pub fn preview_folders(
    database: &crate::Database,
    roots: &[PathBuf],
    candidates: &[FolderCandidate],
) -> Vec<(FolderCandidate, folder_move::FolderPreview)> {
    candidates
        .iter()
        .map(|c| {
            (
                c.clone(),
                folder_move::preview(database, roots, &c.path, &c.platform, &c.evidence),
            )
        })
        .collect()
}

/// In the preview: every game or folder that would take a name an Undo that
/// did not finish still needs is held with the reason; the rest go on.
/// [`apply`] and [`folder_move::apply`] ask again directly before the move.
pub fn hold_reserved_names(
    plans: &mut [RootPlan],
    folders: &mut [(FolderCandidate, folder_move::FolderPreview)],
    journal_dir: &Path,
) -> Result<(), String> {
    use crate::dat::rom_organisation::OrganisationStatus;
    let reserved =
        crate::dat::rom_organisation::game_rename::ReservedNames::read_whole(journal_dir)?;
    for root_plan in plans {
        let sets = &root_plan.sets;
        for entry in &mut root_plan.plan.entries {
            if entry.status != OrganisationStatus::Suggested {
                continue;
            }
            let why = reserved
                .conflict(&entry.source_path, &entry.destination_path)
                .or_else(|| {
                    sets.get(&entry.source_path)?
                        .iter()
                        .find_map(|member| reserved.conflict(&member.path, &member.destination))
                });
            if let Some(why) = why {
                entry.status = OrganisationStatus::Blocked;
                entry.reason = Some(why);
            }
        }
    }
    for (_, preview) in folders {
        let folder_move::FolderPreview::Move(plan) = &*preview else {
            continue;
        };
        if let Some(why) = reserved.conflict_in_folders(&plan.source, &plan.destination) {
            *preview = folder_move::FolderPreview::Refused(why);
        }
    }
    Ok(())
}

/// In the preview: every game whose saves the move would leave behind (see
/// [`save_guard`]) is held with the reason; the rest go on. [`apply`] asks
/// again directly before each game moves. Reads RetroArch's settings once;
/// run it off the window thread. Game folders keep every name, so none is
/// held for its saves.
pub fn hold_for_saves(plans: &mut [RootPlan], database: &crate::Database) {
    let locations = crate::transform::plan::save_locations();
    hold_for_saves_with(plans, &locations, Some(database));
}

fn hold_for_saves_with(
    plans: &mut [RootPlan],
    locations: &crate::dat::rom_organisation::game_rename::RetroArchSaveLocations,
    database: Option<&crate::Database>,
) {
    use crate::dat::rom_organisation::OrganisationStatus;
    // Two games of this run never put a save on the same name.
    let mut taken: BTreeSet<PathBuf> = BTreeSet::new();
    for root_plan in plans {
        root_plan.saves.clear();
        root_plan.retroarch_unsure = false;
        let sets = &root_plan.sets;
        for entry in &mut root_plan.plan.entries {
            if entry.status != OrganisationStatus::Suggested {
                continue;
            }
            let members: Vec<&Path> = sets
                .get(&entry.source_path)
                .map(|m| m.iter().map(|m| m.path.as_path()).collect())
                .unwrap_or_default();
            let along = match save_guard::judge(
                &entry.source_path,
                &entry.destination_path,
                &members,
                locations,
                database,
            ) {
                save_guard::Verdict::Held(why) => Err(why),
                save_guard::Verdict::Moves(along) => {
                    if save_guard::cannot_tell(
                        &entry.source_path,
                        &members,
                        !along.is_empty(),
                        locations,
                    ) {
                        root_plan.retroarch_unsure = true;
                    }
                    seal_saves(along, &mut taken)
                }
            };
            match along {
                Err(why) => {
                    entry.status = OrganisationStatus::Blocked;
                    entry.reason = Some(why);
                }
                Ok(along) if along.is_empty() => {}
                Ok(along) => {
                    root_plan.saves.insert(entry.source_path.clone(), along);
                }
            }
        }
    }
}

/// The saves that go along, with their identities read now; `Err` holds the
/// game (a save that cannot be read, or a name another game of this run
/// already puts a save on).
fn seal_saves(
    along: Vec<(PathBuf, PathBuf)>,
    taken: &mut BTreeSet<PathBuf>,
) -> Result<Vec<SaveAlong>, String> {
    let mut sealed = Vec::new();
    for (path, destination) in &along {
        if taken.contains(destination) {
            return Err(format!(
                "Another game in this run puts a save on {} as well, so this game stays where it is.",
                destination.display()
            ));
        }
        let identity = crate::dat::rename_apply::identity::capture_identity(path).map_err(|e| {
            format!(
                "{} could not be read ({e}), so this game stays where it is.",
                path.display()
            )
        })?;
        sealed.push(SaveAlong {
            path: path.clone(),
            destination: destination.clone(),
            identity,
        });
    }
    taken.extend(along.into_iter().map(|(_, destination)| destination));
    Ok(sealed)
}

/// Apply's recheck: the game played since the preview.
pub(crate) const SAVES_CHANGED: &str = "This game's saves beside it changed since the preview (it was played, or a save was added or removed), so it stays where it is. Preview again.";

/// How long [`apply`] trusts what it read of RetroArch (running, the game it
/// has open, a save drive away) before reading it again. Each game's own
/// folder is looked at fresh every time (no run cache is open in Organise).
const SAVE_STATE_FRESH_FOR: std::time::Duration = std::time::Duration::from_secs(3);

thread_local! {
    /// Set by [`apply`]'s save check when RetroArch was open and EmuWiz could
    /// not tell which game it has; read with [`take_apply_notice`].
    static APPLY_UNSURE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// The notice the last [`apply`] on this thread has for the result screen
/// (RetroArch open, which game unknown), once.
pub fn take_apply_notice() -> Option<&'static str> {
    APPLY_UNSURE
        .with(|u| u.replace(false))
        .then_some(save_guard::RETROARCH_UNSURE)
}

/// What RetroArch's save settings and state say now.
type ReadSaveState =
    Box<dyn FnMut() -> crate::dat::rom_organisation::game_rename::RetroArchSaveLocations>;

/// The gate [`apply`] asks directly before each entry: a game (with its
/// set) whose saves the move would now leave behind is held with the reason.
/// Decided once per game, so a set is never split. RetroArch's state is read
/// again when it is older than `fresh_for`, so a long run sees RetroArch
/// opened part-way.
fn saves_gate(
    root_plan: &RootPlan,
    mut read: ReadSaveState,
    fresh_for: std::time::Duration,
) -> crate::dat::rename_apply::executor::HoldBackGate {
    let mut lead_of: BTreeMap<PathBuf, PathBuf> = BTreeMap::new();
    let mut games: BTreeMap<PathBuf, (PathBuf, Vec<PathBuf>)> = BTreeMap::new();
    for entry in &root_plan.plan.entries {
        let members: Vec<PathBuf> = root_plan
            .sets
            .get(&entry.source_path)
            .map(|m| m.iter().map(|m| m.path.clone()).collect())
            .unwrap_or_default();
        for member in &members {
            lead_of.insert(member.clone(), entry.source_path.clone());
        }
        lead_of.insert(entry.source_path.clone(), entry.source_path.clone());
        for save in root_plan
            .saves
            .get(&entry.source_path)
            .into_iter()
            .flatten()
        {
            lead_of.insert(save.path.clone(), entry.source_path.clone());
        }
        games.insert(
            entry.source_path.clone(),
            (entry.destination_path.clone(), members),
        );
    }
    let sealed = root_plan.saves.clone();
    let mut claimed: BTreeSet<PathBuf> = BTreeSet::new();
    let mut decided: BTreeMap<PathBuf, Option<String>> = BTreeMap::new();
    let mut locations = read();
    let mut read_at = std::time::Instant::now();
    Box::new(move |entry| {
        let lead = lead_of.get(&entry.source_path)?.clone();
        if let Some(why) = decided.get(&lead) {
            return why.clone();
        }
        if read_at.elapsed() >= fresh_for {
            locations = read();
            read_at = std::time::Instant::now();
        }
        let why = games.get(&lead).and_then(|(destination, members)| {
            let members: Vec<&Path> = members.iter().map(PathBuf::as_path).collect();
            let along = match save_guard::judge(&lead, destination, &members, &locations, None) {
                save_guard::Verdict::Held(why) => return Some(why),
                save_guard::Verdict::Moves(along) => along,
            };
            let previewed: &[SaveAlong] = sealed.get(&lead).map(Vec::as_slice).unwrap_or(&[]);
            let unchanged = along.len() == previewed.len()
                && along.iter().zip(previewed).all(|((path, there), save)| {
                    *path == save.path
                        && *there == save.destination
                        && crate::dat::rename_apply::identity::capture_identity(path).is_ok_and(
                            |now| {
                                crate::dat::rename_apply::identity::identity_matches(
                                    &save.identity,
                                    &now,
                                )
                            },
                        )
                });
            if !unchanged {
                return Some(SAVES_CHANGED.into());
            }
            if let Some(there) = along.iter().map(|(_, there)| there).find(|t| claimed.contains(*t)) {
                return Some(format!(
                    "Another game of this run moved a save onto {} first, so this game stays where it is.",
                    there.display()
                ));
            }
            if save_guard::cannot_tell(&lead, &members, !along.is_empty(), &locations) {
                APPLY_UNSURE.with(|u| u.set(true));
            }
            claimed.extend(along.into_iter().map(|(_, there)| there));
            None
        });
        decided.insert(lead, why.clone());
        why
    })
}

/// PS3 disc folders found by layout in the library roots (read-only).
pub fn found_game_folders(roots: &[PathBuf]) -> Vec<FolderCandidate> {
    let start = std::time::Instant::now();
    let (found, cost) = crate::game_package::find_game_folders_measured(roots, 3);
    log::info!(
        "organise: PS3 folder search listed {} folders, made {} layout checks, found {} in {} ms",
        cost.directories_read,
        cost.layout_checks,
        found.len(),
        start.elapsed().as_millis()
    );
    found
        .into_iter()
        .map(|f| FolderCandidate {
            path: f.path,
            platform: f.platform,
            evidence: f.evidence,
            chosen: false,
        })
        .collect()
}

/// Counts for the result screen.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    pub to_move: usize,
    pub to_unknown: usize,
    pub already_correct: usize,
    pub collisions: usize,
    pub blocked: usize,
    pub left_alone: usize,
    /// Saves beside games that move with them.
    pub saves_along: usize,
    /// Say [`save_guard::RETROARCH_UNSURE`] once.
    pub retroarch_unsure: bool,
}

pub fn summarise(plans: &[RootPlan]) -> Summary {
    use crate::dat::rom_organisation::OrganisationStatus as S;
    let mut s = Summary::default();
    for p in plans {
        s.left_alone += p.left_alone.len();
        s.saves_along += p.saves.values().map(Vec::len).sum::<usize>();
        s.retroarch_unsure |= p.retroarch_unsure;
        for e in &p.plan.entries {
            match e.status {
                S::Suggested if e.platform.is_none() => s.to_unknown += 1,
                S::Suggested => s.to_move += 1,
                S::AlreadyOrganised => s.already_correct += 1,
                S::Conflict => s.collisions += 1,
                S::Blocked | S::Unsupported => s.blocked += 1,
            }
        }
    }
    s
}

#[cfg(test)]
mod tests;
