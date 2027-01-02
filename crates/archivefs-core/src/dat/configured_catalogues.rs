//! Current configured game catalogues across the local and managed stores.
//! Reads DAT bytes only to establish content identity; never scans a library or
//! infers a verification. Call once on a worker, not once per library row.
use std::collections::{HashMap, HashSet};
use std::path::Path;

use super::catalogue_selection::{
    CatalogueInventoryInputs, CatalogueRef, ManagedRowState, bounded_sha256, load_managed_row,
    managed_dat_audit_source_id, resolve_catalogue,
};
use super::managed_sources::load_managed_dat_sources_default;
use super::sources::{DatSourceKind, DatSourceRegistry, load_dat_sources_config_from};
use super::updates::{ManagedDatProvider, managed_dat_root};

#[derive(Debug, Clone)]
pub struct ConfiguredCatalogue {
    pub reference: CatalogueRef,
    pub source_id: String,
    pub display_name: String,
    pub path: std::path::PathBuf,
    pub kind: DatSourceKind,
    pub sha256: Option<String>,
    pub revision: Option<String>,
    /// Not an ordinary game list, and the person has set no system for it: a
    /// check with it is refused before any game is read.
    pub needs_system: bool,
    /// What is left of an older revision beside a newer list
    /// ([`super::older_entries`]).
    pub older_part: bool,
    /// Whose names the person wants; the same for every list.
    pub naming: std::sync::Arc<super::naming_preference::NamingPreference>,
}

/// The same lists, with the person's choice of names.
pub(crate) fn named_as_chosen(
    mut rows: HashMap<String, ConfiguredCatalogue>,
    naming: super::naming_preference::NamingPreference,
) -> HashMap<String, ConfiguredCatalogue> {
    let naming = std::sync::Arc::new(naming);
    for row in rows.values_mut() {
        row.naming = std::sync::Arc::clone(&naming);
    }
    rows
}

impl ConfiguredCatalogue {
    /// Applies current catalogue content identity to an already reconstructed
    /// item summary. This can only lower freshness, never grant verification.
    pub fn check_saved_identity(
        &self,
        summary: &mut super::library_identity_summary::LibraryDatIdentitySummary,
    ) {
        use super::library_identity_summary::DatProvenanceFreshness;
        match (
            summary.source.catalogue_sha256.as_deref(),
            self.sha256.as_deref(),
        ) {
            (Some(saved), Some(current)) if saved != current => {
                summary.provenance_freshness = DatProvenanceFreshness::Stale;
            }
            (Some(_), Some(_)) => {}
            _ if summary.provenance_freshness != DatProvenanceFreshness::Stale => {
                summary.provenance_freshness = DatProvenanceFreshness::Unknown;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
thread_local! {
    /// How often this thread built a list of the installed catalogues.
    pub(super) static LISTS_BUILT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// What the last look at the file recorded; without one nothing is held back.
fn needs_system(entry: &super::sources::DatSourceEntry) -> bool {
    use super::catalogue_recognition::{CatalogueRecognition, recognise_catalogue};
    entry.platform.is_none()
        && entry.health.current_header().is_some_and(|header| {
            !matches!(
                recognise_catalogue(header.name.as_deref(), header.ecosystem),
                CatalogueRecognition::Games { .. } | CatalogueRecognition::NoName
            )
        })
}

/// Ambiguous IDs (including collisions between stores) are withheld, never
/// resolved by map insertion order. Disabled and missing sources are absent.
pub fn configured_catalogues(
    inputs: CatalogueInventoryInputs<'_>,
) -> HashMap<String, ConfiguredCatalogue> {
    configured_catalogues_among(inputs, None)
}

/// [`configured_catalogues`] restricted to `wanted` audit IDs: exactly the
/// same rows for those IDs, without reading any other catalogue's bytes.
/// Sources sharing an ID are all wanted or all skipped, so the ambiguity
/// rule is unchanged.
pub fn configured_catalogues_among(
    inputs: CatalogueInventoryInputs<'_>,
    wanted: Option<&HashSet<String>>,
) -> HashMap<String, ConfiguredCatalogue> {
    #[cfg(test)]
    LISTS_BUILT.with(|built| built.set(built.get() + 1));
    let is_wanted = |id: &str| wanted.is_none_or(|wanted| wanted.contains(id));
    let mut rows = HashMap::new();
    let mut seen = HashSet::new();
    let mut insert = |row: ConfiguredCatalogue| {
        if !seen.insert(row.source_id.clone()) {
            rows.remove(&row.source_id);
        } else {
            rows.insert(row.source_id.clone(), row);
        }
    };
    // Reserve managed IDs even while disabled or uninstalled: a local source
    // must never impersonate saved managed evidence by taking its audit ID.
    let managed_ids: HashSet<_> = inputs
        .managed_sources
        .descriptors()
        .unwrap_or_default()
        .iter()
        .map(|descriptor| managed_dat_audit_source_id(descriptor.source_id()))
        .collect();
    for entry in inputs.local_registry.entries() {
        if !is_wanted(&entry.id) {
            continue;
        }
        if !entry.enabled
            || super::sources::validation::validate_dat_path(&entry.path, entry.kind).is_err()
            || managed_ids.contains(&entry.id)
            || ["mame:", "redump-games:", "redump-bios:", "fbneo:"]
                .iter()
                .any(|prefix| entry.id.starts_with(prefix))
        {
            continue;
        }
        let sha256 = if entry.kind == DatSourceKind::File {
            let Ok(sha) = bounded_sha256(&entry.path, inputs.limits.max_file_size) else {
                continue;
            };
            Some(sha)
        } else {
            None
        };
        let revisions = &entry.health.arcade_catalogue_revisions;
        // Validation health is historical metadata, not the current file's
        // version. Exact single-file digest identity supersedes that cache.
        let revision = (sha256.is_none() && revisions.len() == 1)
            .then(|| revisions[0].version.clone())
            .flatten();
        insert(ConfiguredCatalogue {
            reference: CatalogueRef::local(&entry.id),
            source_id: entry.id.clone(),
            display_name: entry.display_name.clone(),
            path: entry.path.clone(),
            kind: entry.kind,
            sha256,
            revision,
            needs_system: needs_system(entry),
            older_part: super::older_entries::is_older_part(entry.origin.as_deref()),
            naming: Default::default(),
        });
    }
    crate::phase_log::mark("  lists: own catalogues looked at and hashed");
    for descriptor in inputs.managed_sources.descriptors().unwrap_or_default() {
        if descriptor.source_id().provider == ManagedDatProvider::RedumpBios {
            continue;
        }
        let ManagedRowState::Installed {
            state,
            current_path,
        } = load_managed_row(inputs.managed_root, &descriptor)
        else {
            continue;
        };
        if !is_wanted(&managed_dat_audit_source_id(&state.source_id)) {
            continue;
        }
        if descriptor.update_policy() == super::updates::ManagedDatUpdatePolicy::Disabled {
            continue;
        }
        let Ok(actual) = bounded_sha256(&current_path, inputs.limits.max_file_size) else {
            continue;
        };
        if actual != state.sha256 {
            continue;
        }
        insert(ConfiguredCatalogue {
            reference: CatalogueRef::managed_current(state.source_id.clone(), &state.sha256),
            source_id: managed_dat_audit_source_id(&state.source_id),
            display_name: state.authoritative_name.clone(),
            path: current_path,
            kind: DatSourceKind::File,
            sha256: Some(state.sha256.clone()),
            // Transport revision (e.g. a git SHA) is not the DAT's <version>.
            revision: None,
            needs_system: false,
            older_part: false,
            naming: Default::default(),
        });
    }
    crate::phase_log::mark("  lists: managed catalogues looked at and hashed");
    if let Some(line) = super::catalogue_selection::take_list_reads() {
        log::info!("    lists: {line}");
    }
    super::catalogue_selection::save_digests();
    rows
}

pub fn load_configured_catalogues(local_config: &Path) -> HashMap<String, ConfiguredCatalogue> {
    load_configured_catalogues_among(local_config, None)
}

/// [`load_configured_catalogues`] reading only the `wanted` catalogues.
pub fn load_configured_catalogues_among(
    local_config: &Path,
    wanted: Option<&HashSet<String>>,
) -> HashMap<String, ConfiguredCatalogue> {
    let config = load_dat_sources_config_from(local_config).unwrap_or_default();
    let (local, _) = DatSourceRegistry::from_config(&config);
    let managed = load_managed_dat_sources_default().unwrap_or_default();
    let Ok(root) = managed_dat_root() else {
        return HashMap::new();
    };
    let rows = configured_catalogues_among(
        CatalogueInventoryInputs {
            local_registry: &local,
            managed_sources: &managed,
            managed_root: &root,
            limits: super::limits::DatLimits::default(),
        },
        wanted,
    );
    let naming = super::naming_preference::NamingPreference::beside(local_config);
    named_as_chosen(rows, naming)
}

/// The files a load of these sources reads or would read: each wanted local
/// source's DAT path and each wanted managed source's state file, whether or
/// not they exist or loaded. A holder watches them so a source that was
/// missing or unreadable is retried once it changes.
pub fn configured_catalogue_inputs_among(
    local_config: &Path,
    wanted: &HashSet<String>,
) -> Vec<std::path::PathBuf> {
    let mut paths = Vec::new();
    let config = load_dat_sources_config_from(local_config).unwrap_or_default();
    let (local, _) = DatSourceRegistry::from_config(&config);
    for entry in local.entries() {
        if wanted.contains(&entry.id) {
            paths.push(entry.path.clone());
        }
    }
    let managed = load_managed_dat_sources_default().unwrap_or_default();
    if let Ok(root) = managed_dat_root() {
        for descriptor in managed.descriptors().unwrap_or_default() {
            if wanted.contains(&managed_dat_audit_source_id(descriptor.source_id()))
                && let Ok(state) =
                    super::updates::managed_dat_state_path(&root, descriptor.source_id())
            {
                paths.push(state);
            }
        }
    }
    paths
}

/// Resolves the exact current source by its durable audit ID. Managed resolution
/// revalidates its descriptor, policy and content-addressed snapshot.
pub fn resolve_configured_catalogue(
    source_id: &str,
    inputs: CatalogueInventoryInputs<'_>,
) -> Result<super::catalogue_selection::ResolvedCatalogue, String> {
    resolve_row(&configured_catalogues(inputs), source_id, inputs)
}

/// [`resolve_configured_catalogue`] against an already computed set of
/// configured catalogues. Building that set opens and checks every installed
/// catalogue file, so a run that looks up many catalogues builds it once and
/// passes it here. A catalogue whose file is no longer the one `rows` was
/// built from (an update arrived meanwhile) is looked up afresh, as if no list
/// had been passed; [`same_catalogues`] tells the caller its list is old.
pub fn resolve_configured_catalogue_in(
    rows: &HashMap<String, ConfiguredCatalogue>,
    source_id: &str,
    inputs: CatalogueInventoryInputs<'_>,
) -> Result<super::catalogue_selection::ResolvedCatalogue, String> {
    let resolved = resolve_row(rows, source_id, inputs);
    // Looked at after reading, so a file replaced before or during it is seen.
    let as_listed = resolved.is_ok()
        && rows.get(source_id).is_some_and(|row| {
            row.sha256.as_ref().is_none_or(|listed| {
                bounded_sha256(&row.path, inputs.limits.max_file_size)
                    .is_ok_and(|now| now == *listed)
            })
        });
    if as_listed {
        resolved
    } else {
        resolve_configured_catalogue(source_id, inputs)
    }
}

fn resolve_row(
    rows: &HashMap<String, ConfiguredCatalogue>,
    source_id: &str,
    inputs: CatalogueInventoryInputs<'_>,
) -> Result<super::catalogue_selection::ResolvedCatalogue, String> {
    let row = rows.get(source_id).ok_or_else(|| {
        "the catalogue is disabled, removed, unavailable or ambiguous".to_string()
    })?;
    resolve_catalogue(&row.reference, inputs).map_err(|error| error.to_string())
}

/// Whether two lists of the installed catalogues name the same files with the
/// same contents. A run that built one at its start compares it with a new one
/// at its end, to notice an update that arrived meanwhile.
pub fn same_catalogues(
    one: &HashMap<String, ConfiguredCatalogue>,
    other: &HashMap<String, ConfiguredCatalogue>,
) -> bool {
    one.len() == other.len()
        && one.iter().all(|(id, row)| {
            other
                .get(id)
                .is_some_and(|now| now.sha256 == row.sha256 && now.path == row.path)
        })
}
