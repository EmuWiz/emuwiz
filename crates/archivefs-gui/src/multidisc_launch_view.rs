//! Multi-disc launch decision and guidance shared by Preview, Launch and Game
//! Details. The decision itself is core's [`plan_multidisc_launch`]; this
//! module only supplies the library's media sets and turns the outcome into
//! plain user-facing text. It never claims EmuWiz changes discs in a running
//! emulator: a playlist only lets the emulator offer its own disc controls.
use archivefs_core::launch::multidisc_launch::{
    MultiDiscLaunch, MultiDiscPlaylist, plan_multidisc_launch,
};
use archivefs_core::launch::{LaunchCandidate, project_media_set_for_launch};
use archivefs_core::media_set::{MediaFamily, MediaRole, MediaSet, MediaSetState, OrdinalUnit};
use eframe::egui;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Catalogue size and modification time (seconds) of each disc, as last scanned.
pub(crate) type CatalogueFingerprints = BTreeMap<PathBuf, (Option<u64>, Option<i64>)>;

/// Which loaded snapshot a cached answer was worked out from: its generation
/// and the snapshot itself. A reload keeps showing the previous snapshot
/// under the new generation until it finishes, so the generation alone would
/// keep the old sets for the new library.
type LibrarySetsKey = (u64, usize);

thread_local! {
    static LIBRARY_SETS: std::cell::RefCell<Option<(LibrarySetsKey, Arc<Vec<MediaSet>>)>> =
        const { std::cell::RefCell::new(None) };
    /// What Blue's own loaded library knows about multi-disc games, for a
    /// launch asked for while no library snapshot is loaded.
    static BLUE_LIBRARY_MEDIA: std::cell::RefCell<Option<Arc<LibraryMedia>>> =
        const { std::cell::RefCell::new(None) };
    /// Counts what Blue has handed over, so a remembered launch input can
    /// tell that the library it was built from has been replaced.
    static BLUE_LIBRARY_REVISION: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The multi-disc facts of a loaded library that a launch needs: the sets
/// that still count (verified, then confirmed by the player), what the last
/// scan recorded of each of their discs, and the verified files of each CUE
/// disc. Built where the library is loaded; nothing here reads a file.
#[derive(Debug, Default)]
pub(crate) struct LibraryMedia {
    sets: Arc<Vec<MediaSet>>,
    catalogue: CatalogueFingerprints,
    disc_members: std::collections::HashMap<PathBuf, Vec<FileFingerprint>>,
}

impl LibraryMedia {
    pub(crate) fn new<'a>(
        sets: Arc<Vec<MediaSet>>,
        archives: impl IntoIterator<Item = &'a archivefs_core::PersistedArchive>,
        disc_members: &std::collections::HashMap<PathBuf, Vec<FileFingerprint>>,
    ) -> Self {
        let named = sets
            .iter()
            .flat_map(|set| &set.members)
            .flat_map(|member| &member.representations)
            .map(|representation| representation.record.source.path.as_path())
            .collect::<std::collections::BTreeSet<_>>();
        let catalogue = archives
            .into_iter()
            .filter(|archive| named.contains(archive.absolute_path.as_path()))
            .map(|archive| {
                (
                    archive.absolute_path.clone(),
                    (archive.size_bytes, archive.modified_time_unix_seconds),
                )
            })
            .collect();
        let disc_members = disc_members
            .iter()
            .filter(|(path, _)| named.contains(path.as_path()))
            .map(|(path, members)| (path.clone(), members.clone()))
            .collect();
        Self {
            sets,
            catalogue,
            disc_members,
        }
    }

    /// The launch context of `content`, as a library snapshot would give it.
    pub(crate) fn context_for(&self, content: &Path) -> Option<MultiDiscLaunchContext> {
        let sets: Vec<MediaSet> = self
            .sets
            .iter()
            .filter(|set| {
                (set.members.len() > 1 || lone_member_of_larger_set(set)) && contains(set, content)
            })
            .cloned()
            .collect();
        if sets.is_empty() {
            return None;
        }
        let catalogue = self
            .catalogue
            .iter()
            .filter(|(path, _)| sets.iter().any(|set| contains(set, path)))
            .map(|(path, recorded)| (path.clone(), *recorded))
            .collect();
        Some(
            MultiDiscLaunchContext {
                sets: Arc::new(sets),
                playlist_root: playlist_root(),
                catalogue: Arc::new(catalogue),
                disc_members: Arc::default(),
            }
            .with_disc_members(&self.disc_members),
        )
    }
}

/// Blue hands over its loaded library's multi-disc facts each time that
/// library changes (on the UI thread, which also builds every launch).
pub(crate) fn publish_blue_library_media(media: LibraryMedia) {
    BLUE_LIBRARY_MEDIA.with(|published| *published.borrow_mut() = Some(Arc::new(media)));
    BLUE_LIBRARY_REVISION.with(|revision| revision.set(revision.get().wrapping_add(1)));
}

/// How many times Blue has handed over its library on this thread.
pub(crate) fn blue_library_revision() -> u64 {
    BLUE_LIBRARY_REVISION.with(std::cell::Cell::get)
}

fn blue_library_media() -> Option<Arc<LibraryMedia>> {
    BLUE_LIBRARY_MEDIA.with(|published| published.borrow().clone())
}

/// The launch context of `content` from Blue's loaded library, when it has
/// one. Only for a launch input that holds no library snapshot of its own.
pub(crate) fn blue_library_context(content: &Path) -> Option<MultiDiscLaunchContext> {
    blue_library_media().and_then(|media| media.context_for(content))
}

/// The set of several media `content` belongs to in Blue's loaded library.
pub(crate) fn blue_library_set_of(content: &Path) -> Option<MediaSet> {
    blue_library_media().and_then(|media| {
        media
            .sets
            .iter()
            .find(|set| contains(set, content))
            .cloned()
    })
}

/// The multi-disc launch context of `content`, for every launch route (the
/// card, Game Details, the Launch page and disc guidance). Blue starts
/// without loading the library snapshot, which only a scan or a library
/// action loads; until then, and for a set the snapshot does not hold,
/// Blue's own loaded library answers by the same rules. Without this, Play
/// after a restart gave the emulator one disc instead of the playlist.
pub(crate) fn launch_context(
    snapshot: Option<&crate::database_load::CachedLibrarySnapshot>,
    generation: u64,
    content: &Path,
) -> Option<MultiDiscLaunchContext> {
    snapshot
        .and_then(|snapshot| {
            let sets = library_sets(snapshot, generation);
            MultiDiscLaunchContext::for_content(&sets, content, &snapshot.archives)
                .map(|context| context.with_disc_members(&snapshot.disc_members))
        })
        .or_else(|| blue_library_context(content))
}

/// Saved DAT identities per library item, as the snapshot loaded them.
pub(crate) type DatIdentities = std::collections::HashMap<
    i64,
    Vec<archivefs_core::dat::library_identity_summary::LibraryDatIdentitySummary>,
>;

/// A catalogue-ordered set still counts only while, for every image: the
/// configured source's saved inventory is the claim's catalogue revision, a
/// current, verified identity names the claimed entry, and no other current,
/// content-based identity for that image is ambiguous or names a different
/// entry (filename-only results are ignored). A newer
/// catalogue, a removed source, a re-audit, conflicting evidence or a
/// changed file retires it. Other producers' sets are kept as loaded.
pub(crate) fn dat_order_still_backed(
    set: &MediaSet,
    archive_ids: &std::collections::HashMap<&Path, i64>,
    identities: &DatIdentities,
    inventory_revisions: &std::collections::HashMap<String, (Option<String>, Option<String>)>,
) -> bool {
    use archivefs_core::dat::library_identity_summary::DatProvenanceFreshness;
    use archivefs_core::media_set::dat_disc_order::{
        content_evidence, dat_disc_claim, is_dat_disc_order_set,
    };
    if !is_dat_disc_order_set(set) {
        return true;
    }
    set.members
        .iter()
        .flat_map(|m| &m.representations)
        .all(|representation| {
            let Some((source, revision, entry)) = dat_disc_claim(representation) else {
                return false;
            };
            let Some((inventory_revision, inventory_sha)) = inventory_revisions.get(&source) else {
                return false;
            };
            if inventory_revision.as_deref() != Some(revision.as_str()) {
                return false;
            }
            let Some(summaries) = archive_ids
                .get(representation.record.source.path.as_path())
                .and_then(|id| identities.get(id))
            else {
                return false;
            };
            let current = summaries
                .iter()
                .filter(|s| {
                    s.provenance_freshness == DatProvenanceFreshness::Current
                        && content_evidence(&s.verification_state)
                })
                .collect::<Vec<_>>();
            let backed = current.iter().any(|summary| {
                summary.is_verified()
                    // A title a person chose never backs a saved disk order.
                    && summary.person_choice.is_none()
                    && summary.source.source_id == source
                    && summary.source.catalogue_sha256.as_deref()
                        == archivefs_core::media_set::dat_disc_order::dat_disc_catalogue_sha256(
                            representation,
                        )
                    && (summary.source.catalogue_sha256.is_none()
                        || &summary.source.catalogue_sha256 == inventory_sha)
                    && summary.source.source_revision.as_deref() == Some(revision.as_str())
                    && summary.canonical.canonical_dat_name.as_deref() == Some(entry.as_str())
            });
            let contested = current.iter().any(|summary| {
                summary.is_ambiguous()
                    || summary
                        .canonical
                        .canonical_dat_name
                        .as_deref()
                        .is_some_and(|name| {
                            // The same list under two numberings.
                            name != entry
                                && archivefs_core::dat::release_names::plain_name(&[name, &entry])
                                    .is_none()
                        })
            });
            backed && !contested
        })
}

/// The saved sets that still count, for a reader that holds no library
/// snapshot (Blue's own library load), and with them the verified files of
/// each CUE disc those sets name (a catalogue-ordered CUE disc gets no
/// playlist without them). The rules are the snapshot load's own:
/// [`dat_order_still_backed`] for the sets, a current verified identity for
/// the files. Only the images saved sets name are examined, and each through
/// `gate` first, so storage that does not answer drops its set for now
/// instead of holding the load up.
pub(crate) fn saved_sets_and_disc_files_within(
    database: &archivefs_core::Database,
    archives: &[archivefs_core::PersistedArchive],
    catalogues: &std::collections::HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
    gate: &archivefs_core::bounded_paths::PathGate,
) -> archivefs_core::Result<(Vec<MediaSet>, DiscFiles)> {
    use archivefs_core::dat::library_identity_summary::DatProvenanceFreshness;
    let mut disc_files = DiscFiles::new();
    let mut sets = database.load_media_topology_evidence(archives)?;
    if sets.is_empty() {
        return Ok((sets, disc_files));
    }
    let named = sets
        .iter()
        .flat_map(|set| &set.members)
        .flat_map(|member| &member.representations)
        .map(|representation| representation.record.source.path.clone())
        .collect::<std::collections::BTreeSet<_>>();
    let mut archive_ids = std::collections::HashMap::new();
    let mut identities = DatIdentities::new();
    for archive in archives {
        let path = &archive.absolute_path;
        if !named.contains(path) {
            continue;
        }
        archive_ids.insert(path.as_path(), archive.id);
        let asked = path.clone();
        if gate.ask(path, move || std::fs::symlink_metadata(asked).is_ok()) != Some(true) {
            continue;
        }
        let mut summaries = Vec::new();
        for item in archivefs_core::dat::current_dat_identity::current_dat_identities(
            database, archive.id, path, catalogues,
        )? {
            let Some(summary) = item.summary else {
                continue;
            };
            if summary.is_verified()
                && summary.provenance_freshness == DatProvenanceFreshness::Current
                && !item.persisted.disc_members.is_empty()
            {
                disc_files.insert(path.clone(), item.persisted.disc_members);
            }
            summaries.push(summary);
        }
        if !summaries.is_empty() {
            identities.insert(archive.id, summaries);
        }
    }
    let mut inventory_revisions = std::collections::HashMap::new();
    for source_id in catalogues.keys() {
        if let Some(meta) = database.expected_dat_inventory_meta(source_id)? {
            let inventory_sha = database.expected_dat_inventory_sha256(source_id)?;
            inventory_revisions.insert(source_id.clone(), (meta.source_revision, inventory_sha));
        }
    }
    sets.retain(|set| dat_order_still_backed(set, &archive_ids, &identities, &inventory_revisions));
    Ok((sets, disc_files))
}

/// The verified files of each CUE disc, by the disc's own path.
pub(crate) type DiscFiles = std::collections::HashMap<PathBuf, Vec<FileFingerprint>>;

/// The player's own confirmed disc orders that count right now, as sets, and
/// the plain reason when the confirmations cannot be read at all. A
/// confirmation counts while every file it names is in the library and is
/// still the file that was confirmed, and no set in `taken` (the catalogue-
/// verified ones) names one of its discs: a verified set always wins, and the
/// confirmation is kept, unused. Reads the store and looks at files, each
/// group through `gate`: call it from a background load only.
pub(crate) fn player_confirmed_sets(
    database_path: &Path,
    archives: &[archivefs_core::PersistedArchive],
    taken: &[MediaSet],
    gate: &archivefs_core::bounded_paths::PathGate,
) -> (Vec<MediaSet>, Option<String>) {
    use archivefs_core::media_set::player_confirmed::{PlayerConfirmedStore, player_confirmed_set};
    let orders = match PlayerConfirmedStore::beside_database(database_path).load() {
        Ok(orders) => orders,
        Err(reason) => return (Vec::new(), Some(reason)),
    };
    if orders.is_empty() {
        return (Vec::new(), None);
    }
    let mut covered = taken
        .iter()
        .flat_map(|set| &set.members)
        .flat_map(|member| &member.representations)
        .map(|representation| representation.record.source.path.clone())
        .collect::<std::collections::BTreeSet<_>>();
    let wanted = orders
        .iter()
        .flat_map(|order| &order.discs)
        .map(|disc| disc.path.as_path())
        .collect::<std::collections::BTreeSet<_>>();
    let known = archives
        .iter()
        .filter(|archive| archive.last_verified_missing_at.is_none())
        .filter(|archive| wanted.contains(archive.absolute_path.as_path()))
        .map(|archive| (archive.absolute_path.as_path(), archive))
        .collect::<std::collections::HashMap<_, _>>();
    let mut sets = Vec::new();
    for order in orders {
        if order.discs.iter().any(|disc| covered.contains(&disc.path)) {
            continue;
        }
        let Some(records) = order
            .discs
            .iter()
            .map(|disc| {
                known
                    .get(disc.path.as_path())
                    .and_then(|archive| crate::media_sets_page::record_from_catalogue(archive))
            })
            .collect::<Option<Vec<_>>>()
        else {
            continue;
        };
        let Some(set) = player_confirmed_set(&order, &records) else {
            continue;
        };
        let asked = order.clone();
        if gate.ask(&order.discs[0].path, move || asked.changed_file().is_none()) != Some(true) {
            continue;
        }
        covered.extend(order.discs.iter().map(|disc| disc.path.clone()));
        sets.push(set);
    }
    (sets, None)
}

/// The library's media sets: saved topology evidence (already checked by
/// [`dat_order_still_backed`] when the library loaded), plus sets derived
/// from the catalogue for every other file. Catalogue-
/// derived sets rest on filename evidence, which the launch composer never
/// treats as a verified order.
pub(crate) fn sets_from(
    saved: &[MediaSet],
    archives: &[archivefs_core::PersistedArchive],
) -> Vec<MediaSet> {
    let mut sets = saved.to_vec();
    let covered = sets
        .iter()
        .flat_map(|set| &set.members)
        .flat_map(|member| &member.representations)
        .map(|r| r.record.source.path.clone())
        .collect::<std::collections::BTreeSet<_>>();
    let records = archives
        .iter()
        .filter(|archive| archive.last_verified_missing_at.is_none())
        .filter(|archive| !covered.contains(&archive.absolute_path))
        .filter_map(crate::media_sets_page::record_from_catalogue)
        .collect();
    sets.extend(
        archivefs_core::media_set::resolve_index(archivefs_core::media_set::index_media(records))
            .sets,
    );
    sets
}

pub(crate) fn library_sets(
    snapshot: &crate::database_load::CachedLibrarySnapshot,
    generation: u64,
) -> Arc<Vec<MediaSet>> {
    let key = (generation, std::ptr::from_ref(snapshot) as usize);
    LIBRARY_SETS.with(|cache| {
        if let Some((cached, sets)) = cache.borrow().as_ref()
            && *cached == key
        {
            return sets.clone();
        }
        let sets = Arc::new(sets_from(&snapshot.media_topology, &snapshot.archives));
        *cache.borrow_mut() = Some((key, sets.clone()));
        sets
    })
}

/// The verified media sets a launch needs, plus where managed playlists live.
pub(crate) type PlaylistHandoff = (Arc<Vec<MediaSet>>, MultiDiscPlaylist);

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MultiDiscLaunchContext {
    pub(crate) sets: Arc<Vec<MediaSet>>,
    pub(crate) playlist_root: PathBuf,
    /// Catalogue fingerprints of every disc in `sets`. A disc that differs
    /// from its last library scan never goes into a playlist.
    pub(crate) catalogue: Arc<CatalogueFingerprints>,
    /// The audited file fingerprints of each CUE disc in a catalogue-ordered
    /// set, from the library snapshot. See [`Self::with_disc_members`].
    pub(crate) disc_members: Arc<BTreeMap<PathBuf, Vec<FileFingerprint>>>,
}

type FileFingerprint = archivefs_core::identity_source::hashing::FileFingerprint;

fn contains(set: &MediaSet, path: &Path) -> bool {
    set.members.iter().any(|member| {
        member
            .representations
            .iter()
            .any(|r| r.record.source.archive_member.is_none() && r.record.source.path == path)
    })
}

/// One numbered medium of a larger set. A bare `(a-b)` range is not enough: in
/// a file name it is usually a date, so such a claim needs trusted evidence.
/// One side of a medium does not show that another medium is missing.
fn lone_member_of_larger_set(set: &MediaSet) -> bool {
    let ([member], Some((expected, _))) = (set.members.as_slice(), &set.expected_count) else {
        return false;
    };
    expected.count > 1
        && member.sides.is_empty()
        && member
            .ordinal
            .as_ref()
            .is_some_and(|ordinal| (1..=expected.count).contains(&ordinal.number))
        && member
            .representations
            .iter()
            .flat_map(|r| &r.record.evidence)
            .any(|evidence| {
                evidence.ordinal.as_ref().is_some_and(|ordinal| {
                    evidence.provenance.trusted() || ordinal.unit != OrdinalUnit::Medium
                })
            })
}

/// EmuWiz-managed playlists live under the app data directory. An unavailable
/// directory yields an empty (relative) root, which core refuses as unsafe.
pub(crate) fn playlist_root() -> PathBuf {
    archivefs_core::app_dirs::data_path("launch-playlists").unwrap_or_default()
}

impl MultiDiscLaunchContext {
    /// Only the set(s) of several media containing `content` are kept, so
    /// nothing large is copied per frame. A set that expects more media than
    /// the one found still counts, so its missing discs are shown.
    pub(crate) fn for_content(
        all: &[MediaSet],
        content: &Path,
        archives: &[archivefs_core::PersistedArchive],
    ) -> Option<Self> {
        let sets: Vec<MediaSet> = all
            .iter()
            .filter(|set| {
                (set.members.len() > 1 || lone_member_of_larger_set(set)) && contains(set, content)
            })
            .cloned()
            .collect();
        if sets.is_empty() {
            return None;
        }
        let catalogue = archives
            .iter()
            .filter(|archive| sets.iter().any(|set| contains(set, &archive.absolute_path)))
            .map(|archive| {
                (
                    archive.absolute_path.clone(),
                    (archive.size_bytes, archive.modified_time_unix_seconds),
                )
            })
            .collect();
        Some(Self {
            sets: Arc::new(sets),
            playlist_root: playlist_root(),
            catalogue: Arc::new(catalogue),
            disc_members: Arc::default(),
        })
    }

    /// Takes the audited fingerprints of this context's CUE discs from the
    /// library snapshot. Without them a catalogue-ordered CUE disc never gets
    /// a playlist.
    pub(crate) fn with_disc_members(
        mut self,
        all: &std::collections::HashMap<PathBuf, Vec<FileFingerprint>>,
    ) -> Self {
        self.disc_members = Arc::new(
            all.iter()
                .filter(|(path, _)| self.sets.iter().any(|set| contains(set, path)))
                .map(|(path, members)| (path.clone(), members.clone()))
                .collect(),
        );
        self
    }

    /// For a catalogue-ordered set, every CUE disc's files must still be the
    /// objects the catalogue verified. Returns them for Launch to recheck.
    fn audited_members(
        &self,
        playlist: &MultiDiscPlaylist,
    ) -> Result<Vec<FileFingerprint>, String> {
        let dat_ordered = self
            .sets
            .iter()
            .find(|set| set.identity.key.value == playlist.set_id)
            .is_some_and(archivefs_core::media_set::dat_disc_order::is_dat_disc_order_set);
        let mut audited = Vec::new();
        if !dat_ordered {
            return Ok(audited);
        }
        for disc in &playlist.discs {
            let is_sheet = disc
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    extension.eq_ignore_ascii_case("cue") || extension.eq_ignore_ascii_case("gdi")
                });
            if !is_sheet {
                continue;
            }
            let Some(members) = self.disc_members.get(disc) else {
                return Err(format!(
                    "{} has no current whole-disc verification; audit it again",
                    disc.display()
                ));
            };
            if let Some(reason) = members.iter().find_map(|recorded| {
                archivefs_core::dat::library_identity_summary::DiscFileState::of(recorded).reason()
            }) {
                return Err(reason);
            }
            audited.extend(members.iter().cloned());
        }
        Ok(audited)
    }

    pub(crate) fn decide(
        &self,
        candidate: &LaunchCandidate,
        retroarch_core_extensions: Option<&[String]>,
        sandboxed: bool,
    ) -> MultiDiscLaunch {
        let Some(content) = candidate.content.resolved_path.as_deref() else {
            return MultiDiscLaunch::NotMultiDisc;
        };
        // A validated PlayStation CUE/BIN release is playlist content for a
        // RetroArch core too (owner 2026-12-05): the composer below still
        // requires the core to list `cue` and `m3u` and every sheet's tracks
        // to be in place.
        let decision = plan_multidisc_launch(
            &self.sets,
            content,
            &candidate.target,
            retroarch_core_extensions,
            sandboxed,
            &self.playlist_root,
        );
        match decision {
            MultiDiscLaunch::Playlist(mut playlist) => {
                if let Some(reason) = self.changed_since_scan(&playlist) {
                    return MultiDiscLaunch::SingleDisc { reason };
                }
                match self.audited_members(&playlist) {
                    Ok(audited) => {
                        playlist.audited_members = audited;
                        MultiDiscLaunch::Playlist(playlist)
                    }
                    Err(reason) => MultiDiscLaunch::SingleDisc { reason },
                }
            }
            other => other,
        }
    }

    /// Every disc must match the size and modification time the library scan
    /// recorded; a disc changed since then is not trusted for a playlist.
    fn changed_since_scan(&self, playlist: &MultiDiscPlaylist) -> Option<String> {
        for (disc, identity) in playlist.discs.iter().zip(&playlist.disc_identities) {
            let seconds = identity.modified.and_then(|time| {
                time.duration_since(std::time::UNIX_EPOCH)
                    .ok()
                    .and_then(|d| i64::try_from(d.as_secs()).ok())
            });
            match self.catalogue.get(disc) {
                Some((Some(size), Some(modified)))
                    if *size == identity.size && Some(*modified) == seconds => {}
                _ => {
                    return Some(format!(
                        "{} differs from the last library scan (rescan the library first)",
                        disc.display()
                    ));
                }
            }
        }
        None
    }

    pub(crate) fn handoff(&self, decision: &MultiDiscLaunch) -> Option<PlaylistHandoff> {
        match decision {
            MultiDiscLaunch::Playlist(playlist) => Some((self.sets.clone(), playlist.clone())),
            _ => None,
        }
    }
}

/// Preview shows exactly the argument Launch will pass.
pub(crate) fn preview_arguments(
    arguments: &mut [OsString],
    content: Option<&Path>,
    decision: &MultiDiscLaunch,
) {
    if let (MultiDiscLaunch::Playlist(playlist), Some(content)) = (decision, content) {
        let _ = archivefs_core::launch::multidisc_launch::substitute_content_argument(
            arguments,
            content,
            &playlist.playlist_path,
        );
    }
}

/// One plain sentence about how discs are handed to the emulator.
pub(crate) fn launch_note(decision: &MultiDiscLaunch) -> Option<String> {
    match decision {
        MultiDiscLaunch::NotMultiDisc => None,
        MultiDiscLaunch::Playlist(playlist) => Some(format!(
            "{} receives an EmuWiz playlist of all {} discs in {}. Change discs with {}'s own disc controls; EmuWiz does not change discs while you play.",
            playlist.emulator,
            playlist.discs.len(),
            if playlist.player_confirmed {
                "the order you confirmed (confirmed by you, not verified)"
            } else {
                "verified order"
            },
            playlist.emulator
        )),
        MultiDiscLaunch::SingleDisc { reason } => Some(format!(
            "Only this disc is launched: {reason}. Change to another disc yourself in the emulator, if it offers that."
        )),
        MultiDiscLaunch::Refused { reason } => Some(format!(
            "Launch is not available: {reason}. EmuWiz will not start a multi-disc game as a single disc here."
        )),
    }
}

/// Per-disc row for Game Details.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscRow {
    pub(crate) label: String,
    pub(crate) path: Option<PathBuf>,
    pub(crate) this_entry: bool,
    pub(crate) start: bool,
}

/// Truthful multi-disc guidance for one game entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DiscGuidance {
    pub(crate) headline: String,
    pub(crate) order_verified: bool,
    /// The order is the player's own confirmation: usable for a playlist,
    /// never called verified.
    pub(crate) order_confirmed: bool,
    pub(crate) discs: Vec<DiscRow>,
    pub(crate) next_discs: Vec<String>,
    pub(crate) missing_media: Vec<String>,
    pub(crate) conflicts: Vec<String>,
    pub(crate) provenance: Vec<String>,
    pub(crate) selected_launch_disc: Option<String>,
    pub(crate) problems: Vec<String>,
    pub(crate) launch: Option<String>,
}

/// What one medium of this set is called ("Disc", "Disk", "Tape", "Part", "Reel").
fn medium_noun(set: &MediaSet) -> &'static str {
    let unit = set
        .expected_count
        .as_ref()
        .map(|(count, _)| count.unit)
        .or_else(|| {
            set.members
                .iter()
                .find_map(|m| Some(m.ordinal.as_ref()?.unit))
        });
    match (unit, set.family) {
        (Some(OrdinalUnit::Part), _) => "Part",
        (Some(OrdinalUnit::Reel), _) => "Reel",
        (_, Some(MediaFamily::Floppy)) => "Disk",
        (_, Some(MediaFamily::Tape)) => "Tape",
        _ => "Disc",
    }
}

/// "Disc 2 of 3" for each gap. An unnumbered game medium may be the very one a
/// gap would name, so no number is called missing until each has one. Extras
/// are never numbered.
fn missing_labels(
    set: &MediaSet,
    gaps: &[archivefs_core::launch::topology::MediaTopologyMissingMedia],
    noun: &str,
) -> Vec<String> {
    let numbered = set.members.iter().all(|member| {
        member.ordinal.is_some()
            || matches!(
                member.role,
                MediaRole::BonusMedia
                    | MediaRole::ExtrasMedia
                    | MediaRole::SaveMedia
                    | MediaRole::DemoMedia
                    | MediaRole::AudioMedia
            )
    });
    if !numbered {
        return Vec::new();
    }
    let total = set
        .expected_count
        .as_ref()
        .map_or(set.members.len(), |(count, _)| usize::from(count.count));
    gaps.iter()
        .map(|missing| format!("{noun} {} of {total}", missing.number))
        .collect()
}

/// "3 discs", or "3 discs · disc 2 of 3 isn't here": said only when the number
/// of discs is known for certain, from a catalogue or from a disc list the
/// player confirmed. A count worked out from file names alone says nothing.
pub(crate) fn certain_disc_line(set: &MediaSet) -> Option<String> {
    let count = match &set.expected_count {
        Some((count, provenance)) if provenance.trusted() => usize::from(count.count),
        _ if archivefs_core::media_set::player_confirmed::player_confirmed_launchable(set) => {
            set.members.len()
        }
        _ => return None,
    };
    let noun = medium_noun(set);
    let projection = project_media_set_for_launch(set, None);
    let missing = missing_labels(set, &projection.missing_media, noun);
    Some(disc_words(count, &noun.to_ascii_lowercase(), &missing))
}

/// The certain disc line of every file of every set that has one, by path.
/// Pure and quick: it reads no file, so a large library costs only its sets.
pub(crate) fn disc_lines_of(
    sets: &[MediaSet],
) -> std::collections::HashMap<std::path::PathBuf, String> {
    let mut lines = std::collections::HashMap::new();
    for set in sets {
        let Some(line) = certain_disc_line(set) else {
            continue;
        };
        for representation in set.members.iter().flat_map(|m| &m.representations) {
            lines.insert(representation.record.source.path.clone(), line.clone());
        }
    }
    lines
}

/// The wording of [`certain_disc_line`], from the count and the gaps.
fn disc_words(count: usize, noun: &str, missing: &[String]) -> String {
    let mut line = format!("{count} {noun}{}", if count == 1 { "" } else { "s" });
    let gaps: Vec<String> = missing
        .iter()
        .map(|gap| {
            let mut gap = gap.clone();
            gap[..1].make_ascii_lowercase();
            gap
        })
        .collect();
    match gaps.as_slice() {
        [] => {}
        [one] => line.push_str(&format!(" · {one} isn't here")),
        many => line.push_str(&format!(" · {} aren't here", many.join(", "))),
    }
    line
}

/// Built from the existing topology projection; never orders by filename.
pub(crate) fn guidance(
    set: &MediaSet,
    content: &Path,
    decision: Option<&MultiDiscLaunch>,
) -> DiscGuidance {
    let projection = project_media_set_for_launch(set, None);
    // Re-check the stored evidence instead of trusting its saved state: two
    // discs claiming the same number is never a verified order (the launch
    // composer refuses it too).
    let mut numbers = std::collections::BTreeSet::new();
    let duplicate = projection
        .media_sequence
        .iter()
        .filter_map(|step| step.ordinal.as_ref().map(|o| (o.number, step.side.clone())))
        .find(|key| !numbers.insert(key.clone()))
        .map(|(number, _)| number);
    let trusted_ordinals = projection.media_sequence.iter().all(|step| {
        let Some(ordinal) = &step.ordinal else {
            return false;
        };
        set.members
            .iter()
            .find(|member| member.id == step.member_id)
            .is_some_and(|member| {
                member.representations.iter().any(|representation| {
                    representation.record.evidence.iter().any(|evidence| {
                        evidence.provenance.trusted()
                            && evidence
                                .ordinal
                                .as_ref()
                                .is_some_and(|claim| claim.number == ordinal.number)
                    })
                })
            })
    });
    let order_verified = set.state == MediaSetState::CompleteSet
        && set.identity.verified
        && set.confidence == archivefs_core::media_set::MediaSetConfidence::Proven
        && projection.conflicts.is_empty()
        && projection.start_media.is_some()
        && trusted_ordinals
        && duplicate.is_none();
    let order_confirmed = !order_verified
        && archivefs_core::media_set::player_confirmed::player_confirmed_launchable(set)
        && projection.conflicts.is_empty()
        && projection.start_media.is_some()
        && duplicate.is_none();
    let order_usable = order_verified || order_confirmed;
    let noun = medium_noun(set);
    let mut discs = Vec::new();
    let mut this_index = None;
    for (index, step) in projection.media_sequence.iter().enumerate() {
        let label = match (&step.ordinal, order_usable) {
            (Some(ordinal), true) => format!("{noun} {}", ordinal.number),
            (Some(ordinal), false) => format!("{noun} {} (order not verified)", ordinal.number),
            (None, _) => format!("{noun} with unknown number"),
        };
        let label = match &step.side {
            Some(side) => format!("{label} · Side {}", side.number),
            None => label,
        };
        let path = step
            .preferred_representation
            .as_ref()
            .map(|s| s.path.clone());
        let this_entry = path.as_deref() == Some(content);
        if this_entry {
            this_index = Some(index);
        }
        let start = order_usable
            && projection
                .start_media
                .as_ref()
                .is_some_and(|start| start.member_id == step.member_id);
        discs.push(DiscRow {
            label,
            path,
            this_entry,
            start,
        });
    }
    let next_discs = match (order_usable, this_index) {
        (true, Some(index)) => discs[index + 1..]
            .iter()
            .filter(|disc| disc.path.is_some())
            .map(|disc| disc.label.clone())
            .collect(),
        _ => Vec::new(),
    };
    let missing_media = missing_labels(set, &projection.missing_media, noun);
    let mut conflicts = projection.conflicts.clone();
    conflicts.extend(set.conflicts.iter().map(|conflict| conflict.detail.clone()));
    if let Some(number) = duplicate {
        conflicts.push(format!(
            "More than one {} claims to be {noun} {number}; the order cannot be trusted",
            noun.to_ascii_lowercase()
        ));
    }
    // A catalogue-ordered set leads with its gap in plain words.
    if let Some(mut gap) = archivefs_core::media_set::dat_disc_order::dat_order_gap(set) {
        gap[..1].make_ascii_uppercase();
        conflicts.insert(0, gap);
    }
    if !order_usable && conflicts.is_empty() && projection.missing_media.is_empty() {
        conflicts.push(projection.explanation.clone());
    }
    // Engine wording stays under Advanced; the player reads plain words.
    let mut technical = Vec::new();
    let mut plain = Vec::new();
    for conflict in conflicts {
        match plain_conflict(&conflict) {
            Some(words) => {
                technical.push(conflict);
                plain.push(words);
            }
            None => plain.push(conflict),
        }
    }
    let mut conflicts = plain;
    conflicts.sort();
    conflicts.dedup();
    let mut problems = Vec::new();
    for disc in &discs {
        if let Some(path) = &disc.path
            && std::fs::symlink_metadata(path).map_or(true, |m| !m.is_file())
        {
            problems.push(format!(
                "{} is not available at {}",
                disc.label,
                path.display()
            ));
        }
    }
    let total = set
        .expected_count
        .as_ref()
        .map_or(set.members.len(), |(count, _)| usize::from(count.count));
    let count = total.max(set.members.len());
    let noun = noun.to_ascii_lowercase();
    let headline = if order_verified {
        format!("{count}-{noun} game · order verified")
    } else if order_confirmed {
        format!("{count}-{noun} game · order confirmed by you")
    } else {
        format!("{count}-{noun} game · order not verified")
    };
    let disc_label = |path: &Path| {
        discs
            .iter()
            .find(|disc| disc.path.as_deref() == Some(path))
            .map(|disc| disc.label.clone())
    };
    let selected_launch_disc = match decision {
        Some(MultiDiscLaunch::Playlist(playlist)) => playlist
            .discs
            .first()
            .and_then(|path| disc_label(path))
            .map(|label| format!("{label} (playlist start)")),
        Some(MultiDiscLaunch::SingleDisc { .. }) => {
            disc_label(content).map(|label| format!("{label} (launched on its own)"))
        }
        Some(MultiDiscLaunch::Refused { .. }) => None,
        Some(MultiDiscLaunch::NotMultiDisc) => None,
        None => disc_label(content).map(|label| format!("{label} (selected entry)")),
    };
    let mut provenance = projection
        .swap_plan
        .provenance
        .iter()
        .map(|source| {
            let mut label = format!("{:?}: {}", source.kind, source.source);
            if let Some(version) = &source.version {
                label.push_str(&format!(" · {version}"));
            }
            label
        })
        .collect::<Vec<_>>();
    provenance.extend(technical);
    provenance.sort();
    provenance.dedup();
    DiscGuidance {
        headline,
        order_verified,
        order_confirmed,
        discs,
        next_discs,
        missing_media,
        conflicts,
        provenance,
        selected_launch_disc,
        problems,
        launch: decision.and_then(launch_note),
    }
}

/// Plain words for the engine's own wording about a set it could not prove.
fn plain_conflict(engine: &str) -> Option<String> {
    const NOT_CONFIRMED: &str = "These discs are put together by their names, so EmuWiz has not confirmed the set is complete.";
    if engine.starts_with("Topology state is ")
        || engine.starts_with("Release grouping has supporting evidence only")
    {
        Some(NOT_CONFIRMED.into())
    } else if engine.starts_with("No expected media inventory/count is known") {
        Some("EmuWiz does not know how many discs this game has.".into())
    } else if engine.starts_with("Count or media positions rely on supporting evidence") {
        Some("The number of discs is not confirmed by a catalogue.".into())
    } else {
        None
    }
}

/// Game Details section. Read-only; no actions.
pub(crate) fn show_guidance(ui: &mut egui::Ui, guidance: &DiscGuidance) {
    ui.strong(&guidance.headline);
    if let Some(selected) = &guidance.selected_launch_disc {
        ui.label(format!("Selected launch disc: {selected}"));
    }
    for disc in &guidance.discs {
        let mut text = disc.label.clone();
        if disc.start {
            text.push_str(" · starts the game");
        }
        if disc.this_entry {
            text.push_str(" · this entry");
        }
        if disc.this_entry || disc.start {
            ui.label(egui::RichText::new(text).strong());
        } else {
            ui.label(text);
        }
    }
    if !guidance.next_discs.is_empty() {
        ui.label(format!("Next: {}", guidance.next_discs.join(", ")));
    }
    for missing in &guidance.missing_media {
        ui.colored_label(ui.visuals().warn_fg_color, format!("Missing: {missing}"));
    }
    for conflict in &guidance.conflicts {
        ui.colored_label(ui.visuals().warn_fg_color, conflict);
    }
    // Players see what the order rests on, never internal evidence labels.
    if guidance.order_confirmed {
        ui.weak("Order: confirmed by you");
    } else if guidance.order_verified {
        ui.weak("Order: verified by a catalogue");
    }
    for problem in &guidance.problems {
        ui.colored_label(ui.visuals().warn_fg_color, problem);
    }
    if let Some(launch) = &guidance.launch {
        ui.label(launch);
    }
    if !guidance.provenance.is_empty() {
        ui.collapsing("Advanced details", |ui| {
            for line in &guidance.provenance {
                ui.weak(line);
            }
        });
    }
}

/// Runs the explicit, bounded re-check of one CUE disc against the configured
/// catalogue its saved verification names, and says what happened. Called on
/// a worker thread from Game Details; never started automatically.
pub(crate) fn run_disc_recheck(
    database_path: &Path,
    dat_sources_config: &Path,
    recheck: &crate::database_load::DiscRecheck,
    cancel: &std::sync::atomic::AtomicBool,
) -> String {
    let catalogues =
        archivefs_core::dat::configured_catalogues::load_configured_catalogues(dat_sources_config);
    run_disc_recheck_with_catalogues(database_path, &catalogues, recheck, cancel)
}

pub(crate) fn run_disc_recheck_with_catalogues(
    database_path: &Path,
    catalogues: &std::collections::HashMap<
        String,
        archivefs_core::dat::configured_catalogues::ConfiguredCatalogue,
    >,
    recheck: &crate::database_load::DiscRecheck,
    cancel: &std::sync::atomic::AtomicBool,
) -> String {
    let Some(source) = catalogues.get(&recheck.source_id) else {
        return "The catalogue that verified this disc is disabled, removed or unavailable, so it cannot be re-checked.".into();
    };
    let catalogue = archivefs_core::CueDiscCatalogue {
        source_id: source.source_id.clone(),
        display_name: source.display_name.clone(),
        dat_path: source.path.clone(),
        kind: source.kind,
    };
    let outcome =
        archivefs_core::Database::open_or_create(database_path).and_then(|mut database| {
            database.revalidate_cue_disc(
                recheck.archive_id,
                &catalogue,
                &archivefs_core::safe_read::TrustedRoots::none(),
                cancel,
            )
        });
    match outcome {
        Ok(archivefs_core::CueDiscRevalidation::Verified { entry }) => {
            format!("Re-checked: every file of the disc matches {entry} again.")
        }
        Ok(archivefs_core::CueDiscRevalidation::NotVerified { reason }) => format!(
            "Re-checked, and the disc is not verified: {reason}. The earlier result was kept for reference."
        ),
        Ok(archivefs_core::CueDiscRevalidation::Refused { reason }) => {
            format!("The disc could not be re-checked: {reason}.")
        }
        Err(error) => format!("The disc could not be re-checked: {error}."),
    }
}

#[cfg(test)]
#[path = "multidisc_launch_view_tests.rs"]
pub(crate) mod tests;
