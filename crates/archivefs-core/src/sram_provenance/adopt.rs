//! "Track this existing save from now on" (S1): the person's own
//! confirmation that a battery save made before EmuWiz tracked a game
//! belongs to that game.
//!
//! What may be confirmed is narrow. An observed session of the verified
//! cartridge (its whole lifecycle proved, see `capture::made_before_tracking`)
//! read exactly this file as its save and sealed what the file was when the
//! session ended (a *candidate*). The person may confirm that file, while
//! its bytes, the cartridge, the core, RetroArch and the save settings are
//! all still as sealed, no record names the file for another game, and no
//! record still tracks it. A verified backup of those bytes is made first.
//!
//! The same confirmation re-establishes tracking that lapsed (owner
//! 2026-12-04): a save recorded for this same game whose records are no
//! longer current, because a setting that decides save provenance, the
//! core or RetroArch itself genuinely changed. The observed session that
//! read it seals a candidate in the same way.
//!
//! A confirmation is the person's statement, never an observation: it is
//! shown as "You confirmed…", it is never Associated, and it makes nothing
//! verified. Its one effect is that the next observed session may read the
//! file, so that what the game then writes is observed. Undo withdraws it
//! with a second sealed record; nothing is deleted, and the backup stays.
//!
//! The records are sealed files of their own kinds beside the session
//! receipts. A version of EmuWiz that does not know them ignores them, so a
//! confirmed save is simply untracked there, as before.

use super::inventory::CurrentScopes;
use super::*;
use std::collections::{BTreeMap, BTreeSet};

const CANDIDATE: &str = "candidate";
const ADOPTION: &str = "adoption";
const WITHDRAWN: &str = "withdrawn";

/// What an observed "made before tracking" session saw: sealed at its end.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Candidate {
    pub version: u32,
    pub session: String,
    pub context: Context,
    /// Each save the game read that no record named, as it was at the end.
    pub saves: Vec<Object>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct AdoptionRecord {
    pub version: u32,
    pub id: String,
    /// The observed session whose candidate was confirmed.
    pub from_session: String,
    pub confirmed_at: i64,
    pub context: Context,
    pub artifact: Object,
    /// The verified backup of exactly these bytes made before recording.
    pub backup_snapshot: String,
}

impl AdoptionRecord {
    /// What a session or the Saves page is given for this confirmation. Its
    /// state is never Associated: only an observation is.
    pub(super) fn origin(&self) -> SramOrigin {
        SramOrigin {
            state: OriginState::NeedsReview,
            session: self.id.clone(),
            context: self.context.clone(),
            artifact: self.artifact.clone(),
            explanation: ADOPTED_EXPLANATION.into(),
            made_with_cheats: false,
            adopted: Some(Adoption {
                id: self.id.clone(),
                confirmed_at: self.confirmed_at,
            }),
            continues_adopted: None,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Withdrawal {
    version: u32,
    adoption: String,
    at: i64,
}

/// A save the person may confirm as a game's, from an observed session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdoptionOffer {
    pub session: String,
    pub game_sha256: String,
    pub cartridge_path: PathBuf,
    pub save: PathBuf,
}

/// A save the person confirmed, still in force.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdoptedSave {
    pub id: String,
    pub game_sha256: String,
    pub cartridge_path: PathBuf,
    pub save: PathBuf,
    pub confirmed_at: i64,
    pub backup_snapshot: String,
}

pub(super) const ADOPTED_EXPLANATION: &str =
    "You confirmed this save belongs to this game. Its earlier history was not observed.";

pub(super) fn publish_candidate(
    store: &store::Store,
    session: &str,
    context: &Context,
    saves: Vec<Object>,
) -> Result<(), String> {
    if saves.is_empty() {
        return Ok(());
    }
    store.publish_sealed(
        &format!("{session}.{CANDIDATE}"),
        &Candidate {
            version: 1,
            session: session.into(),
            context: context.clone(),
            saves,
        },
    )
}

/// The id of every confirmation in force.
pub(super) fn standing(store: &store::Store) -> Result<BTreeSet<String>, String> {
    Ok(live(store)?.into_iter().map(|a| a.id).collect())
}

/// Every confirmation that has not been withdrawn. Any unreadable record of
/// either kind refuses them all.
pub(super) fn live(store: &store::Store) -> Result<Vec<AdoptionRecord>, String> {
    let mut withdrawn = BTreeSet::new();
    for (withdrawal, _) in store.sealed::<Withdrawal>(WITHDRAWN)? {
        if withdrawal.version != 1 {
            return Err("Unsupported confirmation version".into());
        }
        withdrawn.insert(withdrawal.adoption);
    }
    let mut found = Vec::new();
    for (record, _) in store.sealed::<AdoptionRecord>(ADOPTION)? {
        if record.version != 1 {
            return Err("Unsupported confirmation version".into());
        }
        if !withdrawn.contains(&record.id) {
            found.push(record);
        }
    }
    Ok(found)
}

/// What the records say about each save path: every game (cartridge
/// SHA-256) a session receipt or a live confirmation names it for, and
/// whether one of them still tracks it (its context and bytes still as
/// sealed, or a confirmation in force for exactly these bytes).
pub(super) struct Claims {
    games: BTreeMap<PathBuf, BTreeSet<String>>,
    tracked: BTreeSet<PathBuf>,
}

impl Claims {
    pub(super) fn read(store: &store::Store, scope: impl CurrentScopes) -> Result<Self, String> {
        let mut claims = Self {
            games: BTreeMap::new(),
            tracked: BTreeSet::new(),
        };
        let note = |claims: &mut Self, context: &Context, artifact: &Object| {
            claims
                .games
                .entry(artifact.path.clone())
                .or_default()
                .insert(context.cartridge.sha256.clone());
            if inventory::context_current(context, scope).is_ok() && current(artifact).is_ok() {
                claims.tracked.insert(artifact.path.clone());
            }
        };
        for origin in store.receipts()?.into_iter().flat_map(|r| r.origins) {
            // A save that continued a confirmation since taken back is
            // recorded for its game, but nothing tracks it: it can be
            // confirmed again (its origin reads NeedsReview).
            if origin.continues_adopted.is_some() && origin.state == OriginState::NeedsReview {
                claims
                    .games
                    .entry(origin.artifact.path.clone())
                    .or_default()
                    .insert(origin.context.cartridge.sha256.clone());
                continue;
            }
            note(&mut claims, &origin.context, &origin.artifact);
        }
        for adopted in live(store)? {
            note(&mut claims, &adopted.context, &adopted.artifact);
        }
        Ok(claims)
    }
    /// Why `save` cannot be confirmed for the game `sha256`, if so: another
    /// game is recorded for it, or it is tracked already.
    pub(super) fn refuses(&self, save: &Path, sha256: &str) -> Option<&'static str> {
        if self
            .games
            .get(save)
            .is_some_and(|games| games.iter().any(|game| game != sha256))
        {
            return Some("This save is recorded for another game");
        }
        self.tracked
            .contains(save)
            .then_some("This save is already tracked")
    }
}

fn verified_cartridge(ctx: &Context) -> bool {
    use crate::game_identity::{IdentityKind, IdentityStatus};
    ctx.cartridge_identity.kind == IdentityKind::LooseRomSha256
        && ctx.cartridge_identity.status == IdentityStatus::Verified
        && ctx.cartridge_identity.value.as_ref() == Some(&ctx.cartridge.sha256)
}

/// Whether `candidate`'s `save` may be confirmed now: everything still as
/// sealed, and the file named by no record.
fn confirmable(
    candidate: &Candidate,
    save: &Object,
    scope: impl CurrentScopes,
    claims: &Claims,
) -> Result<(), String> {
    if candidate.version != 1 || !verified_cartridge(&candidate.context) {
        return Err("This save's session was not of a verified game".into());
    }
    if !save.path.starts_with(&candidate.context.scope.saves) {
        return Err("This save is outside the save folder its session used".into());
    }
    if let Some(why) = claims.refuses(&save.path, &candidate.context.cartridge.sha256) {
        return Err(why.into());
    }
    inventory::context_current(&candidate.context, scope).map_err(|why| {
        format!("The game, RetroArch, its core or its settings changed since that session ({why}). Play the game once more, then confirm.")
    })?;
    current(save).map_err(|_| {
        "The save changed since that session. Play the game once more, then confirm.".to_string()
    })
}

pub(super) fn offers_in(
    store: &store::Store,
    scope: impl CurrentScopes,
) -> Result<Vec<AdoptionOffer>, String> {
    let claimed = Claims::read(store, scope)?;
    let mut offers: Vec<AdoptionOffer> = Vec::new();
    let mut candidates = store.sealed::<Candidate>(CANDIDATE)?;
    // Newest first: an older session's view of the same file is stale.
    candidates.sort_by_key(|candidate| std::cmp::Reverse(candidate.1));
    for (candidate, _) in candidates {
        for save in &candidate.saves {
            if offers.iter().any(|o| o.save == save.path)
                || confirmable(&candidate, save, scope, &claimed).is_err()
            {
                continue;
            }
            offers.push(AdoptionOffer {
                session: candidate.session.clone(),
                game_sha256: candidate.context.cartridge.sha256.clone(),
                cartridge_path: candidate.context.cartridge.path.clone(),
                save: save.path.clone(),
            });
        }
    }
    Ok(offers)
}

fn open_store() -> Option<store::Store> {
    let root = catalogue_root().ok()?;
    root.exists()
        .then(|| store::Store::open(&root, false).ok())
        .flatten()
}

/// The saves that may be confirmed now. Empty when nothing is recorded or
/// the records cannot be read.
pub fn adoption_offers() -> Vec<AdoptionOffer> {
    let scopes = inventory::current_scopes();
    open_store()
        .and_then(|store| offers_in(&store, scopes.as_slice()).ok())
        .unwrap_or_default()
}

pub(super) fn adopted_in(store: &store::Store) -> Result<Vec<AdoptedSave>, String> {
    Ok(live(store)?
        .into_iter()
        .map(|a| AdoptedSave {
            id: a.id,
            game_sha256: a.context.cartridge.sha256.clone(),
            cartridge_path: a.context.cartridge.path.clone(),
            save: a.artifact.path,
            confirmed_at: a.confirmed_at,
            backup_snapshot: a.backup_snapshot,
        })
        .collect())
}

/// The confirmations in force.
pub fn adopted_saves() -> Vec<AdoptedSave> {
    open_store()
        .and_then(|store| adopted_in(&store).ok())
        .unwrap_or_default()
}

/// Confirms `save` from the observed session `session`. `backup` makes a
/// verified backup of the save for the game with this cartridge SHA-256 and
/// returns its snapshot id; nothing is recorded unless it succeeds and the
/// save is still exactly as sealed afterwards.
pub(super) fn adopt_in(
    store: &store::Store,
    scope: impl CurrentScopes,
    session: &str,
    save: &Path,
    now: i64,
    backup: &dyn Fn(&Path, &str) -> Result<String, String>,
) -> Result<AdoptedSave, String> {
    let _coordination = capture::lock(&store.root)?;
    store.revalidate_key()?;
    let candidate = store
        .sealed::<Candidate>(CANDIDATE)?
        .into_iter()
        .map(|(c, _)| c)
        .find(|c| c.session == session)
        .ok_or("That session's record is no longer available")?;
    let artifact = candidate
        .saves
        .iter()
        .find(|s| s.path == save)
        .ok_or("That session did not read this save")?
        .clone();
    confirmable(&candidate, &artifact, scope, &Claims::read(store, scope)?)?;
    let backup_snapshot =
        backup(&artifact.path, &candidate.context.cartridge.sha256).map_err(|why| {
            format!("The save was not backed up first, so nothing was recorded: {why}")
        })?;
    // The backup read the file; it must still be exactly what was sealed.
    confirmable(&candidate, &artifact, scope, &Claims::read(store, scope)?)?;
    let id = store::session_id()?;
    let record = AdoptionRecord {
        version: 1,
        id: id.clone(),
        from_session: candidate.session.clone(),
        confirmed_at: now,
        context: candidate.context.clone(),
        artifact,
        backup_snapshot,
    };
    store.publish_sealed(&format!("{id}.{ADOPTION}"), &record)?;
    REVISION.fetch_add(1, Ordering::Release);
    Ok(AdoptedSave {
        id,
        game_sha256: record.context.cartridge.sha256.clone(),
        cartridge_path: record.context.cartridge.path.clone(),
        save: record.artifact.path,
        confirmed_at: now,
        backup_snapshot: record.backup_snapshot,
    })
}

/// Undo: a confirmation in force is withdrawn by a second sealed record.
/// Nothing is deleted; the backup stays. What was observed after the
/// confirmation stays recorded as observed.
pub(super) fn withdraw_in(store: &store::Store, id: &str, now: i64) -> Result<(), String> {
    let _coordination = capture::lock(&store.root)?;
    store.revalidate_key()?;
    if !live(store)?.iter().any(|a| a.id == id) {
        return Err("That confirmation is not in force".into());
    }
    store.publish_sealed(
        &format!("{id}.{WITHDRAWN}"),
        &Withdrawal {
            version: 1,
            adoption: id.into(),
            at: now,
        },
    )?;
    REVISION.fetch_add(1, Ordering::Release);
    Ok(())
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

/// Confirms an offered save for its game ("Track this existing save from now
/// on"). A verified backup of the exact bytes is made first, as before Play
/// with cheats, with RetroArch proved closed.
pub fn adopt_existing_save(session: &str, save: &Path) -> Result<AdoptedSave, String> {
    use crate::{
        persistent_state_inventory::StateEmulator,
        save_library::{pre_cheat, storage::Guard},
        save_snapshots::SaveArtifactType,
    };
    let store = open_store().ok_or("EmuWiz's save records cannot be read")?;
    let scopes = inventory::current_scopes();
    let backup = |save: &Path, game_sha256: &str| -> Result<String, String> {
        let guard = Guard::default();
        // Named as the Saves page names it. A record whose tracking lapsed
        // carries that as a warning, which is what is being answered here;
        // any other warning still refuses the backup.
        let location = pre_cheat::location_for_path_among(
            &with_native_save_root(
                &with_native_save_root(
                    &pre_cheat::remembered_state_roots(),
                    discovered_native_save_root(),
                ),
                inventory::discovered_flatpak_save_root(),
            ),
            StateEmulator::RetroArch,
            save,
            SaveArtifactType::Sram,
            &guard,
            &|roots| {
                let mut found = inventory_with_sram_origins(roots);
                for record in &mut found.records {
                    record
                        .warnings
                        .retain(|w| !w.starts_with(inventory::NEEDS_REVIEW));
                }
                found
            },
        )?;
        let root = crate::save_snapshots::default_snapshot_root().map_err(|e| e.to_string())?;
        let protection = pre_cheat::protect_before_tracking(
            StateEmulator::RetroArch,
            &location,
            &format!("LooseRomSha256:{game_sha256}"),
            &root,
            &guard,
            &crate::save_snapshots::history::default_closure_observer(),
        )?;
        protection
            .snapshot()
            .map(|snapshot| snapshot.manifest.snapshot_id.clone())
            .ok_or_else(|| "there is no save at that place".to_string())
    };
    adopt_in(&store, scopes.as_slice(), session, save, now(), &backup)
}

/// Undo of [`adopt_existing_save`].
pub fn withdraw_adoption(id: &str) -> Result<(), String> {
    let store = open_store().ok_or("EmuWiz's save records cannot be read")?;
    withdraw_in(&store, id, now())
}
