use super::*;
use crate::emulator_environment::retroarch::{ProfileKind, ProfileRef, ProfileScope};
use crate::persistent_state_inventory::{
    self as inventory, PersistentStateInventory, PersistentStateRoot, PersistentStateType,
    StateEmulator,
};
use std::collections::BTreeMap;

/// RetroArch's own save folder as the Native/User profile names it, which the
/// Saves page lists even when no RetroArch profile is remembered. The
/// configured folder is found whichever cores are installed (Codex on #626:
/// without a Gambatte core it went unlisted and pre-cheat protection refused
/// every save); only origin associations need the observation scope.
pub fn discovered_native_save_root() -> Option<PersistentStateRoot> {
    native_save_root_for(&native_user_scope())
}

/// The scopes records are compared against now, one for each RetroArch
/// whose launches are observed: a record is current only against the scope
/// of its own profile (the profile is part of a scope), so any of them may
/// be offered.
pub(super) trait CurrentScopes: Copy {
    /// Whether `recorded` is one of the current scopes.
    fn includes(self, recorded: &Scope) -> bool;
}
impl CurrentScopes for Option<&Scope> {
    fn includes(self, recorded: &Scope) -> bool {
        self == Some(recorded)
    }
}
impl CurrentScopes for &[Scope] {
    fn includes(self, recorded: &Scope) -> bool {
        self.iter().any(|scope| scope == recorded)
    }
}

/// The current scopes of every observed RetroArch that can be found now:
/// the native one and the user's Flatpak RetroArch (S2, Flatpak tracking).
pub(super) fn current_scopes() -> Vec<Scope> {
    [native_user_profile(), flatpak_user_profile()]
        .into_iter()
        .filter_map(|profile| discover_scope(profile, None, false).ok())
        .map(|(scope, _)| scope)
        .collect()
}

fn flatpak_user_profile() -> ProfileRef {
    ProfileRef {
        profile_kind: ProfileKind::Flatpak,
        scope: ProfileScope::User,
    }
}

/// The user's Flatpak RetroArch's own save folder, which the Saves page lists
/// beside the native one, when a Flatpak RetroArch is installed and set up.
pub(super) fn discovered_flatpak_save_root() -> Option<PersistentStateRoot> {
    let saves = discover_save_root(flatpak_user_profile()).ok()?;
    Some(PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        saves,
        Some(PersistentStateType::NativeSave),
    ))
}

pub(super) fn native_user_scope() -> Result<Scope, String> {
    discover_scope(native_user_profile(), None, false).map(|(scope, _)| scope)
}

fn native_user_profile() -> ProfileRef {
    ProfileRef {
        profile_kind: ProfileKind::Native,
        scope: ProfileScope::User,
    }
}

fn native_save_root_for(scope: &Result<Scope, String>) -> Option<PersistentStateRoot> {
    let saves = match scope {
        Ok(s) => s.saves.clone(),
        Err(_) => discover_save_root(native_user_profile()).ok()?,
    };
    Some(PersistentStateRoot::configured(
        StateEmulator::RetroArch,
        saves,
        Some(PersistentStateType::NativeSave),
    ))
}

/// `roots` plus RetroArch's discovered save folder, unless a RetroArch root
/// already names that folder: the same list the Saves page reads.
pub fn with_native_save_root(
    roots: &[PersistentStateRoot],
    discovered: Option<PersistentStateRoot>,
) -> Vec<PersistentStateRoot> {
    let mut roots = roots.to_vec();
    if let Some(found) = discovered
        && !roots
            .iter()
            .any(|r| r.path == found.path && r.emulator == StateEmulator::RetroArch)
    {
        roots.push(found);
    }
    roots
}

/// The ordinary inventory stays provider-neutral. This projection adds a
/// separate, sealed, per-artifact origin fact and never fills game_identity.
pub fn inventory_with_sram_origins(roots: &[PersistentStateRoot]) -> PersistentStateInventory {
    let scope = native_user_scope();
    let scopes = current_scopes();
    let roots = with_native_save_root(
        &with_native_save_root(roots, native_save_root_for(&scope)),
        discovered_flatpak_save_root(),
    );
    let mut result = inventory::inventory_persistent_state(&roots);
    if let Ok(d) = DIAGNOSTIC.lock()
        && let Some(reason) = d.as_ref()
    {
        result.warnings.push(format!(
            "Last SRAM capture was unavailable: {reason}. Unattested saves stay unassigned."
        ));
    }
    let Ok(root) = catalogue_root() else {
        return result;
    };
    if !root.exists() {
        return result;
    }
    if root.join("coordination-uncertain").exists() {
        result.warnings.push("SRAM coordination needs review after an unobserved session. New association capture is disabled.".into());
    }
    // S4 migration: seeing the settings file as it is now is enough to
    // upgrade every record made with exactly this file; no game is played.
    // EmuWiz's own record only; best effort.
    if let Ok(store) = store::Store::open(&root, false) {
        for scope in &scopes {
            let _ = store.remember_settings(scope);
        }
    }
    match store::Store::open(&root, false).and_then(|s| s.receipts()) {
        Ok(receipts) => {
            let put_back = PutBack::recorded();
            project_with(&mut result, receipts, scopes.as_slice(), &put_back);
            if let Ok(store) = store::Store::open(&root, false) {
                match adopt::live(&store) {
                    Ok(adopted) => {
                        project_adopted(&mut result, adopted, scopes.as_slice(), &put_back)
                    }
                    Err(e) => result.warnings.push(format!(
                        "Confirmed saves need review: {e}. No confirmation was applied."
                    )),
                }
            }
        }
        Err(e) => result.warnings.push(format!(
            "SRAM associations need review: {e}. No origin associations were applied."
        )),
    }
    // A pending entry is never an association. It remains visible after a
    // crashed/interrupted Blue session until a later inventory review.
    if fs::read_dir(&root).is_ok_and(|mut entries| {
        entries.any(|e| e.is_ok_and(|e| e.path().extension().is_some_and(|s| s == "pending")))
    }) {
        result.warnings.push(
            "SRAM capture pending or interrupted; incomplete sessions establish no association."
                .into(),
        );
    }
    result
}
pub(super) fn context_current(ctx: &Context, scope: impl CurrentScopes) -> Result<(), String> {
    if !scope.includes(&ctx.scope) {
        return Err("Selected RetroArch configuration/save scope changed or is unavailable".into());
    }
    use crate::game_identity::{IdentityKind, IdentityStatus};
    if ctx.cartridge_identity.kind != IdentityKind::LooseRomSha256
        || ctx.cartridge_identity.status != IdentityStatus::Verified
        || ctx.cartridge_identity.value.as_ref() != Some(&ctx.cartridge.sha256)
    {
        return Err("Verified Gold cartridge evidence unavailable".into());
    }
    // The settings file is covered by the scope comparison above: the same
    // file saying the same about save provenance (S4), or, for a record
    // without that value, exactly the same file.
    current_game(ctx.game_file())?;
    current(&ctx.core)?;
    current(&ctx.executable)
}
/// Shows each save the person confirmed, on a record no session's origin
/// already describes: "You confirmed…", never Associated, never a warning.
/// A confirmation whose save or context is no longer as sealed is shown as
/// that, and gives nothing.
pub(super) fn project_adopted(
    result: &mut PersistentStateInventory,
    adopted: Vec<adopt::AdoptionRecord>,
    scope: impl CurrentScopes,
    put_back: &PutBack,
) {
    for adoption in adopted {
        let valid = context_current(&adoption.context, scope)
            .and_then(|()| as_now(&adoption.artifact, put_back).map(|_| ()));
        // As for an observed origin: an inventory record that says this
        // file is another verified game's is a conflict, never answered by
        // a confirmation.
        let conflict = result
            .records
            .iter()
            .filter(|r| r.path == adoption.artifact.path && r.emulator == StateEmulator::RetroArch)
            .flat_map(|r| r.game_identity.iter())
            .any(|e| {
                e.kind == crate::game_identity::IdentityKind::LooseRomSha256
                    && e.status == crate::game_identity::IdentityStatus::Verified
                    && e.value
                        .as_ref()
                        .is_some_and(|v| v != &adoption.context.cartridge.sha256)
            });
        let valid = if conflict {
            Err("Conflicting cartridge identity metadata".to_string())
        } else {
            valid
        };
        for record in result.records.iter_mut().filter(|r| {
            r.path == adoption.artifact.path
                && r.emulator == StateEmulator::RetroArch
                && r.sram_origin
                    .as_ref()
                    .is_none_or(|o| o.state != OriginState::Associated && valid.is_ok())
                && matches!(
                    r.state_type,
                    PersistentStateType::NativeSave | PersistentStateType::Unknown
                )
        }) {
            let mut origin = adoption.origin();
            match &valid {
                Err(why) if why == super::EVIDENCE_NOT_ANSWERING => {
                    origin.adopted = None;
                    origin.explanation =
                        format!("You confirmed this save belongs to this game. {why}");
                }
                Err(_) => {
                    origin.adopted = None;
                    origin.explanation = "You confirmed this save belongs to this game, but the save, the game, RetroArch, its core or its settings changed since. It is not tracked.".into();
                }
                Ok(()) => {}
            }
            if origin.adopted.is_some() {
                // The lapsed record's warning is answered by the confirmation.
                record.warnings.retain(|w| !w.starts_with(NEEDS_REVIEW));
            }
            record.sram_origin = Some(origin);
        }
    }
}
/// How a record's warning about an origin that is not current begins.
pub(crate) const NEEDS_REVIEW: &str = "SRAM origin needs review: ";
#[cfg(test)]
pub(super) fn project(
    result: &mut PersistentStateInventory,
    receipts: Vec<Receipt>,
    scope: impl CurrentScopes,
) {
    project_with(result, receipts, scope, &PutBack::default());
}

pub(super) fn project_with(
    result: &mut PersistentStateInventory,
    receipts: Vec<Receipt>,
    scope: impl CurrentScopes,
    put_back: &PutBack,
) {
    let mut by_path: BTreeMap<PathBuf, Vec<SramOrigin>> = BTreeMap::new();
    for receipt in receipts {
        if let Some(reason) = receipt.reason {
            result
                .warnings
                .push(format!("SRAM session {}: {reason}", receipt.session));
        }
        for mut origin in receipt.origins {
            let valid = (|| {
                if origin.context != receipt.context
                    || origin.session != receipt.session
                    || origin.state != OriginState::Associated
                {
                    return Err("Inconsistent capture receipt".into());
                }
                context_current(&origin.context, scope)?;
                // Put back by a restore or its Undo: the same save.
                origin.artifact = as_now(&origin.artifact, put_back)?;
                Ok(())
            })();
            if let Err(e) = valid {
                // A withdrawn confirmation's own explanation is kept; a drive
                // that did not answer is said as that (EVIDENCE_NOT_ANSWERING).
                if origin.explanation != CONFIRMATION_WITHDRAWN {
                    origin.explanation = e;
                }
                origin.state = OriginState::NeedsReview;
            }
            by_path
                .entry(origin.artifact.path.clone())
                .or_default()
                .push(origin);
        }
    }
    for (path, origins) in by_path {
        // Multiple successful refreshes of the same context are normal. Only
        // exact current evidence can associate; different claimed contexts
        // for this artifact are an ownership conflict, including old receipts.
        // Records of the same game made under settings, a core or a
        // RetroArch that changed since are that save's history: the ones
        // no longer current are already NeedsReview, and never selected
        // over a current one.
        let conflict = origins
            .iter()
            .any(|o| o.context.cartridge.sha256 != origins[0].context.cartridge.sha256);
        let mut selected = origins
            .iter()
            .find(|o| o.state == OriginState::Associated)
            .unwrap_or(&origins[0])
            .clone();
        if conflict {
            selected.state = OriginState::NeedsReview;
            selected.explanation =
                "Conflicting cartridge/core/scope origin records; no automatic association.".into();
        }
        let represented = result
            .records
            .iter()
            .any(|r| r.path == path && r.emulator == StateEmulator::RetroArch);
        let kind_conflict = result.records.iter().any(|r| {
            r.path == path
                && r.emulator == StateEmulator::RetroArch
                && !matches!(
                    r.state_type,
                    PersistentStateType::NativeSave | PersistentStateType::Unknown
                )
        });
        let identity_conflict = result
            .records
            .iter()
            .filter(|r| r.path == path && r.emulator == StateEmulator::RetroArch)
            .flat_map(|r| r.game_identity.iter())
            .any(|e| {
                e.kind == crate::game_identity::IdentityKind::LooseRomSha256
                    && e.status == crate::game_identity::IdentityStatus::Verified
                    && e.value
                        .as_ref()
                        .is_some_and(|v| v != &selected.context.cartridge.sha256)
            });
        if kind_conflict || identity_conflict {
            selected.state = OriginState::NeedsReview;
            selected.explanation="Conflicting inventory kind or cartridge identity metadata; no automatic association.".into();
        }
        let mut found = false;
        for record in result.records.iter_mut().filter(|r| {
            r.path == path
                && r.emulator == StateEmulator::RetroArch
                && matches!(
                    r.state_type,
                    PersistentStateType::NativeSave | PersistentStateType::Unknown
                )
        }) {
            found = true;
            let mut origin = selected.clone();
            if record.sha256.as_ref() != Some(&origin.artifact.sha256)
                || record.size_bytes != origin.artifact.stamp.size
            {
                origin.state = OriginState::NeedsReview;
                origin.explanation = "Save bytes differ from the captured artifact.".into();
            }
            if origin.state == OriginState::Associated
                && record.state_type == PersistentStateType::Unknown
            {
                record.state_type = PersistentStateType::NativeSave;
                record.provenance.push_str(
                    "; this artifact's SRAM kind was witnessed during the verified session",
                );
            }
            if origin.state == OriginState::NeedsReview {
                record
                    .warnings
                    .push(format!("{NEEDS_REVIEW}{}", origin.explanation));
            }
            record.sram_origin = Some(origin);
        }
        // Generic inventory deliberately omits some unknown filenames. A
        // sealed, current SRAM witness may materialize its exact artifact;
        // neither the name nor its containing directory supplies identity.
        if !represented && selected.state == OriginState::Associated && result.records.len() < 4096
        {
            let root = PersistentStateRoot::configured(
                StateEmulator::RetroArch,
                path.clone(),
                Some(PersistentStateType::NativeSave),
            );
            let single = inventory::inventory_persistent_state(&[root]);
            if let Some(mut record) = single.records.into_iter().find(|r| {
                r.path == path
                    && r.state_type == PersistentStateType::NativeSave
                    && r.sha256.as_ref() == Some(&selected.artifact.sha256)
                    && r.size_bytes == selected.artifact.stamp.size
            }) && current(&selected.artifact).is_ok()
            {
                record.portability_class = inventory::PortabilityClass::DoNotTouch;
                record.provenance.push_str("; exact artifact materialized from a current SRAM witness; no restore authority");
                record.sram_origin = Some(selected.clone());
                result.records.push(record);
                found = true;
            }
        }
        if !found {
            result.warnings.push(format!("SRAM evidence needs review: {} is missing, moved, unreadable, or outside the selected inventory scope. No filename search was used.",path.display()));
        }
    }
}
