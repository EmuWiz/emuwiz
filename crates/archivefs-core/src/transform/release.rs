//! Permanent removal of the originals a Complete move to another drive kept,
//! as its own journalled transaction ("Free up space").
//!
//! Nothing is removed on EmuWiz's own initiative: a person approves one exact
//! release plan, which lists every file it removes. A release can start only
//! while the move is Complete and neither undone nor released, every file of
//! the game at its current place is read from the drive and holds exactly the
//! content that was moved, the library names that place, the kept
//! originals are the ones the move kept, and no unfinished or unreadable
//! move or rename could still need them.
//!
//! The current place is where the move put the game, or wherever EmuWiz
//! moved or renamed it since: the library row the move bound keeps its id
//! through all of those, so it says where the game is, and content decides
//! whether that is true. Files without a row of their own (tracks) are found
//! by content among the files the game's own sheets name there. A game whose
//! row no longer leads to it (it was moved outside EmuWiz) can be pointed at
//! by the person; the same proofs apply to what they point at, and the
//! library must know that file. Anything else refuses. Each original is proved again, and its
//! copy at the new place read again, immediately before that one is removed.
//!
//! Removal cannot be reversed, so once the first original may be gone a
//! release only goes forward: after a crash it is finished, or stopped with
//! the remaining originals kept. Undo of that move ends when the release
//! begins; moving the game back as a new move stays possible.
//!
//! Saved progress that changed after the move (the game was played) is kept:
//! the earlier copy is not a duplicate of anything.

use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use super::engine::{self, Context, Loaded, TxnState};
use super::journal;
use super::model::*;
use super::shape;
use crate::dat::rename_apply::identity::{
    capture_identity, content_identity_matches, identity_matches,
};
use crate::database::organisation_paths;

/// One completed move whose originals are still kept.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct Retained {
    pub txn_id: String,
    /// The game's file name when it was moved.
    pub name: String,
    /// Where the library says the game is now; `None` when it no longer
    /// knows, so the person has to point at it.
    pub game: Option<PathBuf>,
    /// The kept originals that are still there, and the space each takes.
    pub files: Vec<(PathBuf, u64)>,
    /// Space a release of this move could free.
    pub reclaimable: u64,
}

/// The space removing this file frees: nothing while another name for the
/// same file exists.
fn allocated(path: &Path) -> Option<u64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    meta.file_type().is_file().then(|| {
        if meta.nlink() == 1 {
            meta.blocks() * 512
        } else {
            0
        }
    })
}

/// Every completed move whose originals are still kept, with their sizes.
/// Metadata only.
pub fn retained(ctx: &Context<'_>) -> Vec<Retained> {
    let all = engine::list(ctx);
    all.iter()
        .filter_map(|(id, state, plan)| {
            let plan = plan.as_ref()?;
            if *state != TxnState::Complete
                || plan.kind != PlanKind::Relocate
                || plan.strategy != Strategy::CopyVerifyRetire
            {
                return None;
            }
            let files: Vec<(PathBuf, u64)> = plan
                .members()
                .filter_map(|m| {
                    let path = m.retired_path?;
                    Some((path.clone(), allocated(path)?))
                })
                .collect();
            (!files.is_empty()).then(|| Retained {
                txn_id: id.clone(),
                name: plan
                    .destination_path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                game: organisation_paths::bound_row_place(&plan.catalogue_binding)
                    .ok()
                    .flatten()
                    .filter(|p| std::fs::symlink_metadata(p).is_ok()),
                reclaimable: files.iter().map(|(_, n)| n).sum(),
                files,
            })
        })
        .collect()
}

/// Refuses unless `of_txn` is a Complete move that nothing has undone or
/// released, and no other unfinished (or unreadable) transaction could need
/// its files.
pub(crate) fn still_releasable(
    ctx: &Context<'_>,
    of_txn: &str,
    release: Option<&Plan>,
) -> Result<Loaded, String> {
    let loaded = engine::load(ctx, of_txn)?;
    let (state, _) = engine::status(ctx, of_txn);
    if state != TxnState::Complete
        || loaded.plan.kind != PlanKind::Relocate
        || loaded.plan.strategy != Strategy::CopyVerifyRetire
    {
        return Err("only a Complete move to another drive has originals to remove".into());
    }
    let own = release.map_or("", |p| p.txn_id.as_str());
    let mut ours = engine::resources(&loaded.plan);
    if let Some(plan) = release {
        ours.extend(engine::resources(plan));
    }
    unfinished_renames(&loaded.plan.catalogue, &ours)?;
    for (id, state, plan) in engine::list(ctx) {
        if id == own || id == of_txn {
            continue;
        }
        let Some(plan) = plan else {
            // A crash while a transaction folder was being made, before it
            // could have started, leaves one without a log.
            if journal::valid_txn_id(&id)
                && std::fs::symlink_metadata(ctx.journal_root.join(&id).join(journal::LOG_FILE))
                    .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
            {
                continue;
            }
            return Err(format!(
                "transaction {id} cannot be read, so whether it still needs these originals is unknown"
            ));
        };
        match &plan.kind {
            PlanKind::Undo { of_txn: target, .. } if target == of_txn => match state {
                TxnState::Compensated { .. } => {}
                TxnState::Complete => return Err("this move was undone".into()),
                _ => return Err("an Undo of this move is unfinished; recover it first".into()),
            },
            PlanKind::Release { of_txn: target, .. } if target == of_txn => match state {
                TxnState::Compensated { .. } => {}
                TxnState::Complete => {
                    return Err("the originals of this move were already removed".into());
                }
                _ => {
                    return Err(
                        "a removal of these originals is unfinished; recover it first".into(),
                    );
                }
            },
            _ if !state.is_terminal()
                && engine::resources(&plan).iter().any(|p| {
                    ours.iter()
                        .any(|o| p == o || p.starts_with(o) || o.starts_with(p))
                }) =>
            {
                return Err(format!(
                    "transaction {id} is unfinished and uses these files; recover it first"
                ));
            }
            _ => {}
        }
    }
    Ok(loaded)
}

/// Refuses while a rename, an Organise move or an Organise folder move that
/// did not finish (or cannot be read) could involve these paths.
pub(super) fn unfinished_renames(catalogue: &Path, ours: &[PathBuf]) -> Result<(), String> {
    use crate::dat::rename_apply::journal as renames;
    use crate::dat::rom_organisation::game_rename::{is_unfinished_rename, names_an_undo_needs};
    use crate::folder_platform_check::organise::folder_move;
    let profile = catalogue.parent().ok_or("the catalogue has no folder")?;
    let overlaps = |p: &Path| ours.iter().any(|o| p.starts_with(o) || o.starts_with(p));
    let dir = profile.join(renames::RENAME_TRANSACTIONS_DIRECTORY);
    let (journals, problems) = renames::list_journals(&dir);
    if let Some(problem) = problems.first() {
        return Err(format!(
            "History could not be read completely ({problem}), so an unfinished operation on this game cannot be ruled out"
        ));
    }
    if let Some(t) = journals.iter().find(|t| {
        is_unfinished_rename(t)
            && t.entries
                .iter()
                .any(|e| overlaps(&e.source_path) || overlaps(&e.destination_path))
    }) {
        return Err(format!(
            "an earlier rename or move of this game did not finish (History: {}); settle it first",
            t.transaction_id
        ));
    }
    // An Undo that did not finish, or held a game back: only that game's own
    // files (its old name and where it is now) are kept from this removal.
    for t in journals.iter() {
        if let Some((old, _)) = names_an_undo_needs(t)
            .into_iter()
            .find(|(old, now)| overlaps(old) || overlaps(now))
        {
            return Err(format!(
                "an earlier Undo still needs {} (History: {}); nothing was removed. Finish that Undo first in History. If it cannot finish because the game was moved since, undo the move first; if the move can no longer be undone, the originals stay kept",
                old.display(),
                t.transaction_id
            ));
        }
    }
    if let Some((path, why)) = folder_move::unreadable(&dir).first() {
        return Err(format!(
            "the folder move record {} cannot be read ({why}), so whether it involves this game is unknown",
            path.display()
        ));
    }
    if let Some(r) = folder_move::records(&dir).iter().find(|r| {
        !matches!(
            r.state,
            folder_move::FolderMoveState::Committed
                | folder_move::FolderMoveState::Undone
                | folder_move::FolderMoveState::RolledBack
        ) && (overlaps(&r.source) || overlaps(&r.destination))
    }) {
        return Err(format!(
            "a move of the folder {} did not finish; settle it in Organise first",
            r.source.display()
        ));
    }
    Ok(())
}

/// The library leads to every file where the plan says the game is, and no
/// row names a kept original. Asked again before every removal.
pub(crate) fn library_names_game(plan: &Plan) -> Result<(), String> {
    let PlanKind::Release { reconnected, .. } = plan.kind else {
        return Err("not a removal of kept originals".into());
    };
    let db = crate::Database::open_read_only(&plan.catalogue).map_err(|e| e.to_string())?;
    let known = |path: &Path| {
        db.find_archive_id_by_absolute_path(path)
            .map(|id| id.is_some())
            .map_err(|e| e.to_string())
    };
    for m in plan.members() {
        if let Some(path) = m.retired_path
            && known(path)?
        {
            return Err(format!(
                "the library has an entry for the kept original {}",
                path.display()
            ));
        }
        let Some(binding) = m.catalogue_binding else {
            continue;
        };
        let here = organisation_paths::bound_row_place(binding)?;
        let led = if reconnected {
            // Pointing elsewhere is only for a row that leads nowhere.
            here.is_none_or(|p| p == *m.destination_path || std::fs::symlink_metadata(&p).is_err())
                && known(m.destination_path)?
        } else {
            here.as_ref() == Some(m.destination_path)
        };
        if !led {
            return Err(format!(
                "the library does not name {} for this game",
                m.destination_path.display()
            ));
        }
    }
    if game_root(plan)?.path != plan.destination_root.path {
        return Err("the game is not in the library folder the plan names".into());
    }
    let wanted = current_set(plan)?;
    for (i, m) in plan.members().enumerate() {
        let media = i == 0 || plan.companions[i - 1].role == CompanionRole::Media;
        if media && !wanted.contains(m.destination_path) {
            return Err(format!(
                "{} is no longer part of this game",
                m.destination_path.display()
            ));
        }
    }
    Ok(())
}

/// The one games library folder holding every file of the game where it is
/// now; each must be at its own real place, outside EmuWiz's private folders.
fn game_root(plan: &Plan) -> Result<RootBinding, String> {
    let db = crate::Database::open_read_only(&plan.catalogue).map_err(|e| e.to_string())?;
    let mut root: Option<RootBinding> = None;
    for (i, m) in plan.members().enumerate() {
        if i > 0 && plan.companions[i - 1].role == CompanionRole::Save {
            continue;
        }
        let real = std::fs::canonicalize(m.destination_path).map_err(|e| {
            format!(
                "{} cannot be read ({e}); the originals are kept",
                m.destination_path.display()
            )
        })?;
        let private = m
            .destination_path
            .components()
            .any(|c| c.as_os_str().to_string_lossy().starts_with(".emuwiz-"));
        if real != *m.destination_path || private {
            return Err(format!(
                "{} is not the game's own place; the originals are kept",
                m.destination_path.display()
            ));
        }
        let (source_folder_id, path, binding, role) =
            organisation_paths::catalogue_root(&db, m.destination_path)?;
        if role != "games" {
            return Err("the game is no longer in a game library folder".into());
        }
        if root.as_ref().is_some_and(|r| r.path != path) {
            return Err(
                "the game's files are in different library folders; the originals are kept".into(),
            );
        }
        root = Some(RootBinding {
            path,
            binding,
            source_folder_id,
        });
    }
    root.ok_or_else(|| "the move has no file".into())
}

/// Every file the moved files' own sheets say the game consists of, where it
/// is now. See [`files_of`].
fn current_set(plan: &Plan) -> Result<Vec<PathBuf>, String> {
    let leads: Vec<PathBuf> = plan
        .members()
        .filter(|m| m.catalogue_binding.is_some())
        .map(|m| m.destination_path.clone())
        .collect();
    files_of(&leads)
}

/// `leads` and everything they name, and the playlist or sheet that names
/// them, itself only. What such an owner names besides is another game's
/// file (another disc's identical track must never stand in for this one's).
fn files_of(leads: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    fn add(path: &Path, depth: usize, out: &mut Vec<PathBuf>) -> Result<(), String> {
        let meta = std::fs::symlink_metadata(path)
            .map_err(|e| format!("{} cannot be read ({e})", path.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a plain file", path.display()));
        }
        if out.iter().any(|p| p == path) {
            return Ok(());
        }
        out.push(path.to_path_buf());
        if depth > 0 && crate::game_package::is_descriptor(path) {
            for named in crate::game_package::descriptor_references(path)? {
                add(&named, depth - 1, out)?;
            }
        }
        Ok(())
    }
    let mut resolver = crate::game_package::PackageResolver::new();
    let mut out = Vec::new();
    for lead in leads {
        add(lead, 2, &mut out)?;
    }
    for lead in leads {
        let mut owned = lead.clone();
        for _ in 0..4 {
            let Some(owner) = resolver.owner_of(&owned)? else {
                break;
            };
            if !out.contains(&owner) {
                out.push(owner.clone());
            }
            owned = owner;
        }
    }
    Ok(out)
}

/// Files with the content each wanted member must have, by one read each.
struct Candidates(Vec<(PathBuf, crate::dat::rename_apply::model::ObjectIdentity)>);

impl Candidates {
    fn read(paths: Vec<PathBuf>, wanted: &[Member<'_>]) -> Self {
        Self(
            paths
                .into_iter()
                .filter_map(|p| {
                    let size = std::fs::symlink_metadata(&p).ok()?.len();
                    if !wanted.iter().any(|m| m.source_identity.size_bytes == size) {
                        return None;
                    }
                    let identity = read_from_drive(&p).ok()?;
                    Some((p, identity))
                })
                .collect(),
        )
    }

    /// Takes one file holding `m`'s content, the same name first. `unique`
    /// refuses when more than one file could be it.
    fn take(&mut self, m: &Member<'_>, unique: bool) -> Result<PathBuf, String> {
        let mut found: Vec<usize> = (0..self.0.len())
            .filter(|i| content_identity_matches(m.source_identity, &self.0[*i].1))
            .collect();
        let name = m.destination_path.file_name();
        found.sort_by_key(|i| self.0[*i].0.file_name() != name);
        match found.as_slice() {
            [] => Err(format!(
                "no file with the content of {} was found where the game is now; the originals are kept",
                name.unwrap_or_default().to_string_lossy()
            )),
            [_, _, ..] if unique => Err(format!(
                "more than one file could be {}; point at exactly the game",
                name.unwrap_or_default().to_string_lossy()
            )),
            [first, ..] => Ok(self.0.remove(*first).0),
        }
    }
}

/// Points `plan` (a copy of the relocation) at where each file is now.
fn locate(plan: &mut Plan, at: &[PathBuf]) -> Result<(), String> {
    let members: Vec<Member<'_>> = plan.members().collect();
    let mut now: Vec<Option<PathBuf>> = vec![None; members.len()];
    if at.is_empty() {
        for (i, m) in members.iter().enumerate() {
            let Some(binding) = m.catalogue_binding else {
                continue;
            };
            let place = organisation_paths::bound_row_place(binding)?
                .filter(|p| std::fs::symlink_metadata(p).is_ok())
                .ok_or_else(|| {
                    format!(
                        "the library no longer knows where {} is; point at the game to verify it. The originals are kept",
                        m.destination_path.file_name().unwrap_or_default().to_string_lossy()
                    )
                })?;
            now[i] = Some(place);
        }
    } else {
        let mut candidates = Candidates::read(files_of(at)?, &members);
        for (i, m) in members.iter().enumerate() {
            if m.catalogue_binding.is_some() {
                now[i] = Some(candidates.take(m, true)?);
            }
        }
    }
    let leads: Vec<PathBuf> = now.iter().flatten().cloned().collect();
    let rest: Vec<PathBuf> = files_of(&leads)?
        .into_iter()
        .filter(|p| !leads.contains(p))
        .collect();
    let save = |i: usize| i > 0 && plan.companions[i - 1].role == CompanionRole::Save;
    let mut candidates = Candidates::read(rest, &members);
    for (i, m) in members.iter().enumerate() {
        if now[i].is_none() && !save(i) {
            now[i] = Some(candidates.take(m, false)?);
        }
    }
    for (i, m) in members.iter().enumerate() {
        if now[i].is_none() {
            now[i] = Some(save_now(m.destination_path, &members, &now));
        }
    }
    let now: Vec<PathBuf> = now.into_iter().flatten().collect();
    plan.destination_path.clone_from(&now[0]);
    for (c, path) in plan.companions.iter_mut().zip(&now[1..]) {
        c.destination_path.clone_from(path);
    }
    Ok(())
}

/// Where progress named after a game file is, after that file was renamed:
/// beside it, under its new name.
fn save_now(save: &Path, members: &[Member<'_>], now: &[Option<PathBuf>]) -> PathBuf {
    let text = |p: &Path| {
        p.file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    let name = text(save);
    let stem = |p: &Path| p.file_stem().map(|s| s.to_string_lossy().into_owned());
    members
        .iter()
        .zip(now)
        .filter_map(|(m, here)| {
            let here = here.as_ref()?;
            let old = stem(m.destination_path)?;
            let rest = name.strip_prefix(&old)?.to_string();
            Some((old.len(), here.with_file_name(stem(here)? + &rest)))
        })
        .max_by_key(|(len, _)| *len)
        .map_or_else(|| save.to_path_buf(), |(_, path)| path)
}

/// The file at its current place, read from the drive (not from memory).
pub(crate) fn read_from_drive(
    path: &Path,
) -> std::io::Result<crate::dat::rename_apply::model::ObjectIdentity> {
    if !std::fs::symlink_metadata(path)?.file_type().is_file() {
        return Err(std::io::Error::other("not a plain file"));
    }
    super::fsops::drop_cache(&std::fs::File::open(path)?);
    capture_identity(path)
}

/// The kept original is the one the move kept, and the file at the new
/// place is another object with exactly its content. Re-proved before
/// planning, at the start and before each removal.
pub(crate) fn duplicate_is_proved(m: &Member<'_>) -> Result<(), String> {
    let retired = m.retired_path.ok_or("the plan names no kept original")?;
    let published = m
        .published_identity
        .ok_or("the plan does not release this file")?;
    let original = capture_identity(retired).map_err(|e| format!("{}: {e}", retired.display()))?;
    if !identity_matches(m.source_identity, &original) {
        return Err(format!(
            "{} is no longer the original this move kept",
            retired.display()
        ));
    }
    let here = read_from_drive(m.destination_path)
        .map_err(|e| format!("{}: {e}", m.destination_path.display()))?;
    if !identity_matches(published, &here)
        || !content_identity_matches(m.source_identity, &here)
        || (here.dev, here.ino) == (original.dev, original.ino)
    {
        return Err(format!(
            "{} does not hold the content that was moved; the originals are kept",
            m.destination_path.display()
        ));
    }
    let proof = m
        .source_identity
        .freshness
        .as_ref()
        .ok_or("the move recorded no content proof")?;
    match super::fsops::device_sha256(m.destination_path) {
        Ok(hash) if hash == proof.sha256 => Ok(()),
        Ok(_) => Err(format!(
            "the drive does not return the content of {}; the originals are kept",
            m.destination_path.display()
        )),
        Err(e) => Err(format!(
            "{} cannot be read back from its drive ({e}); the originals are kept",
            m.destination_path.display()
        )),
    }
}

/// Binds a release plan to the move whose originals it removes: every field
/// except the identities observed now must be that move's own.
pub(crate) fn matches_relocation(ctx: &Context<'_>, plan: &Plan) -> Result<(), String> {
    let PlanKind::Release {
        of_txn,
        of_plan_digest,
        ..
    } = &plan.kind
    else {
        return Ok(());
    };
    let loaded = engine::load(ctx, of_txn)?;
    let mut expected = loaded.plan.clone();
    let same_digest = *of_plan_digest == journal::hex(&loaded.journal.plan_digest);
    expected.txn_id.clone_from(&plan.txn_id);
    expected.kind = plan.kind.clone();
    expected.created_at_unix = plan.created_at_unix;
    expected.steps.clone_from(&plan.steps);
    expected.point_of_no_return = plan.point_of_no_return;
    expected.effects.clone_from(&plan.effects);
    expected.filesystems.clone_from(&plan.filesystems);
    // Where the game is now is not the move's to say: it is proved against
    // the library and by content (`library_names_game`, `duplicate_is_proved`).
    expected.destination_path.clone_from(&plan.destination_path);
    expected.destination_root = plan.destination_root.clone();
    expected
        .published_identity
        .clone_from(&plan.published_identity);
    if expected.companions.len() == plan.companions.len() {
        for (e, p) in expected.companions.iter_mut().zip(&plan.companions) {
            e.published_identity.clone_from(&p.published_identity);
            e.destination_path.clone_from(&p.destination_path);
        }
    }
    let media_complete = plan.published_identity.is_some()
        && plan
            .companions
            .iter()
            .all(|c| c.role == CompanionRole::Save || c.published_identity.is_some());
    if loaded.plan.kind != PlanKind::Relocate
        || !same_digest
        || !media_complete
        || expected != *plan
    {
        return Err(
            "the plan does not match the move whose originals it removes; nothing was changed"
                .into(),
        );
    }
    Ok(())
}

/// Plans the permanent removal of the originals `txn_id` kept, or explains
/// why it is not available now. Read-only; reads every file involved.
pub fn plan_release(ctx: &Context<'_>, txn_id: &str) -> Result<Plan, String> {
    plan_release_at(ctx, txn_id, &[])
}

/// As [`plan_release`], for a game the library no longer leads to: `at` is
/// the game (its sheet, or every disc) where the person says it is now.
pub fn plan_release_at(ctx: &Context<'_>, txn_id: &str, at: &[PathBuf]) -> Result<Plan, String> {
    let id = journal::new_txn_id().map_err(|e| e.to_string())?;
    let loaded = still_releasable(ctx, txn_id, None)?;
    let fwd = &loaded.plan;
    let mut plan = fwd.clone();
    plan.txn_id = id;
    plan.kind = PlanKind::Release {
        of_txn: txn_id.into(),
        of_plan_digest: journal::hex(&loaded.journal.plan_digest),
        reconnected: !at.is_empty(),
    };
    locate(&mut plan, at)?;
    plan.destination_root = game_root(&plan)?;
    still_releasable(ctx, txn_id, Some(&plan))?;
    plan.created_at_unix = super::plan::now_unix();
    plan.effects = vec![
        "permanently deletes the kept originals listed here; this cannot be undone".into(),
        "Undo of this move ends. Moving the game back as a new move stays possible while its drives have room".into(),
    ];
    let mut reclaimable = 0;
    let mut effects = Vec::new();
    let mut published = Vec::new();
    for (i, m) in plan.members().enumerate() {
        let retired = m.retired_path.ok_or("the move kept no original")?;
        let save = i > 0 && plan.companions[i - 1].role == CompanionRole::Save;
        let here = read_from_drive(m.destination_path);
        if save
            && !here
                .as_ref()
                .is_ok_and(|h| content_identity_matches(m.source_identity, h))
        {
            effects.push(format!(
                "keeps {}: the progress at the new place differs, so this is not a duplicate",
                retired.display()
            ));
            published.push(None);
            continue;
        }
        let here = here.map_err(|e| {
            format!(
                "{} cannot be read ({e}); the originals are kept",
                m.destination_path.display()
            )
        })?;
        duplicate_is_proved(&Member {
            published_identity: Some(&here),
            ..m
        })?;
        let bytes = allocated(retired).ok_or("a kept original cannot be read")?;
        reclaimable += bytes;
        effects.push(format!(
            "deletes {} ({bytes} bytes on the drive); {} is verified byte-identical",
            retired.display(),
            m.destination_path.display()
        ));
        published.push(Some(here));
    }
    if plan.destination_path != fwd.destination_path {
        plan.effects.push(format!(
            "the game has moved since: it is now {}",
            plan.destination_path.display()
        ));
    }
    plan.effects.extend(effects);
    plan.effects
        .push(format!("frees {reclaimable} bytes on the original drive"));
    let mut published = published.into_iter();
    plan.published_identity = published.next().flatten();
    for (c, p) in plan.companions.iter_mut().zip(published) {
        c.published_identity = p;
    }
    only_ours(&plan)?;
    let (steps, pnr) = shape::release(
        &shape::moving(&plan),
        &plan
            .members()
            .map(|m| m.retired_path.cloned())
            .collect::<Vec<_>>(),
        &plan.source_root.path,
    )?;
    plan.steps = steps;
    plan.point_of_no_return = pnr;
    plan.filesystems = super::undo::filesystems(&plan)?;
    library_names_game(&plan)?;
    Ok(plan)
}

/// The retention folder holds nothing but this move's originals.
pub(crate) fn only_ours(plan: &Plan) -> Result<(), String> {
    let ours: Vec<&PathBuf> = plan.members().filter_map(|m| m.retired_path).collect();
    let dir = ours
        .first()
        .and_then(|p| p.parent())
        .ok_or("the move kept no original")?;
    for entry in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let path = entry.map_err(|e| e.to_string())?.path();
        if !ours.contains(&&path) {
            return Err(format!(
                "{} is not something EmuWiz put there; look at it first",
                path.display()
            ));
        }
    }
    Ok(())
}

/// Evidence of the space the originals take, recorded before any removal.
pub(crate) fn measure(plan: &Plan) -> StepEvidence {
    StepEvidence::Reclaimable {
        bytes: plan
            .members()
            .map(|m| {
                m.published_identity
                    .and(m.retired_path)
                    .and_then(|p| allocated(p))
                    .unwrap_or(0)
            })
            .collect(),
    }
}

/// The space a release freed so far, from its own journal: what each removal
/// measured, and for a removal that a crash interrupted after the file was
/// gone, what was measured before it.
pub fn reclaimed(ctx: &Context<'_>, txn_id: &str) -> Option<u64> {
    let loaded = engine::load(ctx, txn_id).ok()?;
    if !matches!(loaded.plan.kind, PlanKind::Release { .. }) {
        return None;
    }
    let mut measured: Vec<u64> = Vec::new();
    let mut tries = vec![0u32; loaded.plan.steps.len()];
    let mut total = 0;
    for event in loaded.journal.events() {
        match event {
            Event::Intent {
                step,
                direction: Direction::Forward,
            } => *tries.get_mut(*step)? += 1,
            Event::Done {
                step,
                direction: Direction::Forward,
                evidence,
            } => match (loaded.plan.steps.get(*step)?, evidence) {
                (_, StepEvidence::Reclaimable { bytes }) => measured.clone_from(bytes),
                (_, StepEvidence::Freed { bytes }) => total += bytes,
                (Step::DiscardDuplicate { member, .. }, StepEvidence::AlreadyDone { .. })
                    if tries[*step] > 1 =>
                {
                    total += measured.get(*member).copied().unwrap_or(0);
                }
                _ => {}
            },
            _ => {}
        }
    }
    Some(total)
}

/// The completed release of a move's originals, if there is one.
pub fn released_by(ctx: &Context<'_>, txn_id: &str) -> Option<String> {
    engine::list(ctx)
        .into_iter()
        .find_map(|(id, state, plan)| match plan?.kind {
            PlanKind::Release { of_txn, .. } if of_txn == txn_id && state == TxnState::Complete => {
                Some(id)
            }
            _ => None,
        })
}
