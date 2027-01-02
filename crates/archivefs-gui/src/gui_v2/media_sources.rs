//! Read-only discovery over existing providers. No title/filename matching.
use super::library::Library;
use archivefs_core::emulator_environment::es_de_title_match::{TitleIndex, TitleMatch};
use archivefs_core::metadata_engine::arcade_versions::ArcadeVersions;
mod engine;
mod sparse;
use archivefs_core::identity_source::{
    model::{ExternalIdentityRecord, IdentityProvider},
    settings::{ProviderSettings, SettingsLocation, default_identity_root},
    status::IdentitySourceApi,
};
use archivefs_core::metadata_aggregation::{
    self, AggregationInput, ArtworkCandidate, AssetKind, MetadataCandidate, MetadataField,
    Provenance, Provider, ProviderStatus, SourceClass,
};
use sparse::{base_metadata, provider_status};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicBool},
    time::Instant,
};

pub(super) fn screenshot_diagnostic(
    path: &std::path::Path,
    local: usize,
    romm: Option<(&str, usize)>,
    sources: &str,
    incomplete: bool,
) -> String {
    let mut message = format!(
        "Identity key: exact original archive path `{}`. {sources}\nLocal screenshot candidates: {local}. ",
        path.display()
    );
    let remote = if let Some((id, count)) = romm {
        message.push_str(&format!("RomM provider record `{id}`. "));
        if count == 0 {
            message.push_str("RomM matched this game, but that record has no screenshots. ");
        } else {
            message.push_str(&format!("RomM screenshot candidates: {count}. "));
        }
        count
    } else {
        message.push_str("No unambiguous exact-path RomM record matched. ");
        0
    };
    if incomplete {
        message.push_str("Some sources could not be checked; the screenshot search is incomplete.");
    } else {
        message.push_str(&format!("Screenshot candidates: {}.", local + remote));
    }
    message.push_str(" Filename/title guessing is not used.");
    message
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum Kind {
    Cover,
    Screenshot(usize),
}

#[derive(Clone)]
pub(super) enum Source {
    Local(PathBuf),
    Remote {
        record: Arc<ExternalIdentityRecord>,
        kind: Kind,
    },
}

/// Developer-facing counters answering "which provider had what, and did it
/// line up with the catalogue?". Never shown on the normal screens.
#[derive(Default, Clone, Debug)]
pub(super) struct ProviderStats {
    pub esde_entries: usize,
    pub esde_cover_refs: usize,
    pub esde_cover_files_present: usize,
    pub esde_matched_games: usize,
    pub esde_matched_missing_cover_file: usize,
    /// (system, platform, path, same-file-name catalogue rows)
    pub esde_unmatched_samples: Vec<String>,
    pub esde_unmatched_total: usize,
    pub esde_unmatched_near_miss: usize,
    pub romm_records: usize,
    pub romm_with_path: usize,
    pub romm_matched_games: usize,
    pub romm_unmatched_samples: Vec<String>,
    pub romm_unmatched_total: usize,
    pub romm_unmatched_near_miss: usize,
    pub launchbox_matched_games: usize,
    /// Games given pictures from RetroArch's own thumbnail folders.
    pub retroarch_thumbnail_games: usize,
    /// Games with a picture in a folder beside them, found by file name.
    pub beside_games: usize,
    /// Catalogue rows associated with a RomM record only through the
    /// game-folder wrapper rule (no exact path record).
    pub romm_wrapper_matches: usize,
    /// Whether the RomM source (and so remote picture fetches) is enabled.
    pub romm_source_enabled: bool,
    /// RomM records per provider platform: (records, matched a catalogue row,
    /// has artwork).
    pub romm_by_platform: std::collections::BTreeMap<String, (usize, usize, usize)>,
    /// Unmatched RomM records per platform with a same-name catalogue row:
    /// (near misses, exactly one same-platform row, of those size equal,
    /// with artwork).
    pub romm_near_miss_by_platform:
        std::collections::BTreeMap<String, (usize, usize, usize, usize)>,
    pub esde_near_miss_by_platform: std::collections::BTreeMap<String, usize>,
}

/// The answer to "Find missing artwork". Nothing here was downloaded or
/// written.
#[derive(Default, Clone, Debug, PartialEq, Eq)]
pub(super) struct MissingArtwork {
    pub indexed: bool,
    pub total: usize,
    pub have: usize,
    pub missing: usize,
    /// RomM lists the game, but has no picture for it.
    pub romm_lists_without_picture: usize,
    /// ES-DE lists the game, but its picture file is absent.
    pub esde_lists_without_picture: usize,
    /// RomM found competing records and EmuWiz refused to guess.
    pub romm_refused: usize,
    /// No configured provider knows the game.
    pub nobody_knows: usize,
    /// `(games, missing)` per system.
    pub by_platform: std::collections::BTreeMap<String, (usize, usize)>,
}

impl MissingArtwork {
    /// Plain-English lines for the page.
    pub fn lines(&self) -> Vec<String> {
        if !self.indexed {
            return vec!["Artwork has not been looked up yet. Try again in a moment.".into()];
        }
        let mut lines = vec![format!(
            "{} of {} games have artwork. {} do not.",
            self.have, self.total, self.missing
        )];
        let mut push = |count: usize, text: &str| {
            if count > 0 {
                lines.push(format!("{count} {text}"));
            }
        };
        push(
            self.romm_lists_without_picture,
            "are on your RomM server, but RomM has no picture for them.",
        );
        push(
            self.esde_lists_without_picture,
            "are in ES-DE, but their picture files are missing.",
        );
        push(
            self.romm_refused,
            "match more than one RomM game, so EmuWiz left them alone.",
        );
        push(
            self.nobody_knows,
            "are not known to RomM or ES-DE. Their artwork can be added by hand on Game Details.",
        );
        lines.push(
            "Nothing was downloaded or changed. Pictures from RomM or ES-DE appear on their own once those providers have them."
                .into(),
        );
        lines
    }
}

/// Provider data kept so "why does this game have no cover?" can be answered
/// for one game on demand, instead of building text for every game up front.
pub(super) struct ProviderData {
    esde_collections:
        Vec<archivefs_core::emulator_environment::es_de_metadata::EsDeProviderCollection>,
    esde_root_count: usize,
    records: HashMap<PathBuf, Arc<ExternalIdentityRecord>>,
    wrapper_matches: HashMap<PathBuf, PathBuf>,
    ambiguous: HashSet<PathBuf>,
}

#[derive(Default)]
pub(super) struct MediaIndex {
    pub providers: Option<Arc<ProviderData>>,
    pub stats: ProviderStats,
    pub covers: HashMap<i64, Source>,
    pub screenshots: HashMap<i64, Vec<Source>>,
    pub identity_root: PathBuf,
    pub server: String,
    pub settings: ProviderSettings,
    pub trusted_roots: Vec<PathBuf>,
    pub elapsed_ms: u128,
    pub warnings: Vec<String>,
    pub descriptions: HashMap<i64, String>,
    /// The provider-neutral result used by every GUI-v2 presentation surface.
    /// `covers`/`screenshots` below are delivery schedules derived from this
    /// result, not an independent precedence table.
    pub resolved: HashMap<i64, metadata_aggregation::ResolvedMetadata>,
    pub diagnostics: HashMap<i64, String>,
    /// Games without an exact ES-DE entry whose title fits one: whether its
    /// picture was used, or why none was.
    pub esde_title_notes: HashMap<i64, &'static str>,
    pub(super) fallback_sources: String,
    /// Pictures from folders beside the games that had to be listed first:
    /// filled in once, after the index is in use, for games with none.
    pub(super) late: std::sync::OnceLock<Late>,
    /// A picture folder on a network share or the like was left out, so that
    /// the index did not wait for it. A build that takes everything follows.
    pub(super) left_for_later: bool,
    /// Every picture folder, beside the games and on slow storage too, has
    /// been looked through: a game without a cover now has none on hand.
    pub(super) complete: AtomicBool,
    /// A picture folder the person set up is not there now (an unplugged
    /// drive): what is missing may be in it.
    pub(super) folder_away: bool,
    pub(super) romm_list: RommList,
    /// Games whose cover was matched by a file name or a title alone.
    pub(super) by_name: HashSet<i64>,
    /// Covers named with the known title of a game that has none otherwise.
    /// Asked last, so none of them ever stands in another one's place, in
    /// whatever order the folders were read.
    pub(super) titled: HashMap<i64, Source>,
    /// Covers found since, a link for each batch.
    pub(super) found: std::sync::OnceLock<Box<FoundCovers>>,
}

/// Whether RomM's saved list on this computer could be used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RommList {
    /// There is none.
    #[default]
    Absent,
    Read,
    /// There is one, and it could not be read or checked.
    Unreadable,
}

pub(super) struct FoundCovers {
    covers: HashMap<i64, Source>,
    next: std::sync::OnceLock<Box<FoundCovers>>,
}

/// Whether reading `path` means waiting for something other than this
/// computer's own disks, by the mount table alone. What cannot be told is read
/// as it always was. A link is followed to the folder it names.
fn waits_on(
    mounts: &archivefs_core::dat::archive_mounts::ArchiveMounts,
    links: &mut archivefs_core::scan_links::LinkResolver,
    path: &Path,
) -> bool {
    use archivefs_core::dat::archive_mounts::StorageKind;
    use archivefs_core::scan_links::BrokenLinkCause;
    let far = |path: &Path| {
        let kind = mounts.kind(path);
        kind != StorageKind::NotKnown && !kind.is_local()
    };
    // Each part is judged before it is looked at, so a link that leads to
    // storage that stopped answering is never followed into it.
    let mut real = PathBuf::new();
    for part in path.components() {
        real.push(part);
        if far(&real) {
            return true;
        }
        match std::fs::symlink_metadata(&real) {
            Ok(found) if found.file_type().is_symlink() => match links.resolve(&real) {
                Ok(end) => real = end.target,
                Err(BrokenLinkCause::NotChecked { mount }) => return far(&mount),
                Err(_) => return false,
            },
            Ok(_) => {}
            Err(_) => return false,
        }
    }
    far(&real)
}

/// See [`MediaIndex::late`].
#[derive(Default)]
pub(super) struct Late {
    pub covers: HashMap<i64, Source>,
    pub screenshots: HashMap<i64, Vec<Source>>,
    /// Games without a cover whose own folders could not be looked into now.
    pub not_looked: HashSet<i64>,
}

impl Late {
    pub fn is_empty(&self) -> bool {
        self.covers.is_empty() && self.screenshots.is_empty() && self.not_looked.is_empty()
    }

    /// Developer report: what the folders beside the games added to `index`.
    pub(super) fn diagnostic_report(
        &self,
        index: &MediaIndex,
        library: &Library,
        took_ms: u128,
    ) -> String {
        use std::collections::BTreeMap;
        let mounts = archivefs_core::dat::archive_mounts::ArchiveMounts::load();
        // Per platform: games, covers in the index, covers added here, and of
        // those in a mounted archive and of verified games.
        let mut rows: BTreeMap<&str, [usize; 5]> = BTreeMap::new();
        let mut examples = String::new();
        for game in &library.games {
            let id = game.archive.id;
            let row = rows.entry(game.platform.as_str()).or_default();
            row[0] += 1;
            row[1] += usize::from(index.covers.contains_key(&id));
            let Some(cover) = self.covers.get(&id) else {
                continue;
            };
            row[2] += 1;
            let path = &game.archive.absolute_path;
            row[3] += usize::from(matches!(
                mounts.kind(path),
                archivefs_core::dat::archive_mounts::StorageKind::ArchiveCollection { .. }
            ));
            row[4] += usize::from(game.dat_exact.is_some());
            if row[2] <= 3
                && let Source::Local(picture) = cover
            {
                examples.push_str(&format!("{}\n  {}\n", path.display(), picture.display()));
            }
        }
        let mut out = format!(
            "folders beside the games: {} covers, {} screenshots added, {} games not looked at now, {took_ms} ms\n\
             platform | games | covers before | covers added | in a mounted archive | of verified games\n",
            self.covers.len(),
            self.screenshots.len(),
            self.not_looked.len(),
        );
        for (platform, [games, before, added, mounted, verified]) in &rows {
            out.push_str(&format!(
                "{platform} | {games} | {before} | {added} | {mounted} | {verified}\n"
            ));
        }
        out.push_str("examples (game, then its picture):\n");
        out.push_str(&examples);
        out
    }
}

/// The second pass: folders beside the games are listed (or their kept
/// listing reused) and games the index has no cover or screenshot for get the
/// picture named after them. Slow drives are waited for here, never by the
/// index itself; a person at the window comes first.
pub(super) fn late_beside_games(
    index: &MediaIndex,
    library: &Library,
    stop: &Arc<AtomicBool>,
) -> Late {
    use archivefs_core::metadata_aggregation::AssetKind;
    let mut late = Late::default();
    let mut beside = archivefs_core::metadata_engine::beside_games::BesideGames::open()
        .stopped_by(stop.clone())
        .among((library.games.iter()).map(|game| game.archive.absolute_path.as_path()));
    let versions = arcade_versions_now(library);
    let mut since = Instant::now();
    for (position, game) in library.games.iter().enumerate() {
        if position % PACE_EVERY == 0 {
            archivefs_core::dat::auto_identify::pace_for_a_person(&mut since, stop);
            if stop.load(std::sync::atomic::Ordering::Relaxed) {
                return Late::default();
            }
        }
        let id = game.archive.id;
        let (cover, screenshot) = (
            index.covers.contains_key(&id),
            index.screenshots.contains_key(&id),
        );
        for picture in beside.for_game(&game.archive.absolute_path) {
            match picture.kind {
                AssetKind::CoverFront if !cover => {
                    late.covers.insert(id, Source::Local(picture.path));
                }
                AssetKind::Screenshot if !screenshot => {
                    late.screenshots
                        .insert(id, vec![Source::Local(picture.path)]);
                }
                _ => {}
            }
        }
        if !cover
            && !late.covers.contains_key(&id)
            && let Some(picture) = beside_by_more_than_its_name(&mut beside, &versions, game)
                .into_iter()
                .find(|picture| picture.kind == AssetKind::CoverFront)
        {
            late.covers.insert(id, Source::Local(picture.path));
        }
        if !cover
            && !late.covers.contains_key(&id)
            && !beside.looked_beside(&game.archive.absolute_path)
        {
            late.not_looked.insert(id);
        }
    }
    if stop.load(std::sync::atomic::Ordering::Relaxed) {
        return Late::default();
    }
    beside.remember_folders();
    late
}

/// Which arcade sets are versions of one game. The arcade list is read again
/// only when the lists in use changed since this was kept.
fn arcade_versions_now(library: &Library) -> ArcadeVersions {
    use archivefs_core::dat::{arcade_titles, reaudit::ReauditCatalogues, rename_policy};
    let kept = ArcadeVersions::kept();
    let Some(sources) = library.edition_sources.as_ref() else {
        return kept;
    };
    let systems: std::collections::BTreeSet<&str> = (library.games.iter())
        .map(|game| game.platform.as_str())
        .filter(|system| rename_policy::system_keeps_file_names(Some(system)))
        .collect();
    if systems.is_empty() {
        return kept;
    }
    let Ok(catalogues) = ReauditCatalogues::load_default() else {
        return kept;
    };
    // A system that gets its first games is asked for, though no list changed.
    let lists = format!(
        "{}\n{}",
        arcade_titles::lists_key(&catalogues, &sources.catalogues),
        systems.iter().copied().collect::<Vec<_>>().join("\n")
    );
    if !kept.is_older_than(&lists) {
        return kept;
    }
    let mut all_read = true;
    let by_system: std::collections::BTreeMap<_, _> = (systems.into_iter())
        .map(|system| {
            let list = arcade_titles::titles_for(system, &catalogues, &sources.catalogues);
            all_read &= list.all_read();
            (system.to_owned(), list.original_of().clone())
        })
        .filter(|(_, sets)| !sets.is_empty())
        .collect();
    // A list may only be out of reach now: what was known stays, and it is
    // asked again at the next start.
    if by_system.is_empty() || (!all_read && !kept.is_empty()) {
        return kept;
    }
    let made = ArcadeVersions::new(lists, by_system);
    if all_read {
        made.keep();
    }
    made
}

/// Pictures beside a game that has none under its own name. An arcade game
/// gets those of another version of it, by the arcade list's own word: there
/// a title proves nothing, unrelated machines share it. Any other game gets
/// those named with its known title.
fn beside_by_more_than_its_name(
    beside: &mut archivefs_core::metadata_engine::beside_games::BesideGames,
    versions: &ArcadeVersions,
    game: &super::library::Game,
) -> Vec<archivefs_core::metadata_engine::beside_games::BesidePicture> {
    let path = &game.archive.absolute_path;
    if archivefs_core::dat::rename_policy::system_keeps_file_names(Some(&game.platform)) {
        let set = path.file_stem().and_then(|stem| stem.to_str());
        let others = set.map(|set| versions.others(&game.platform, set));
        return beside.for_other_version(path, &others.unwrap_or_default());
    }
    (game.title_for_matching())
        .map(|title| beside.for_title(path, title))
        .unwrap_or_default()
}

/// Where a RomM on this computer usually keeps its pictures.
fn romm_folders(home: Option<&Path>) -> Vec<PathBuf> {
    let mut folders: Vec<PathBuf> = ["/opt", "/srv", "/mnt/user/appdata"]
        .iter()
        .map(|parent| Path::new(parent).join("romm/resources"))
        .collect();
    folders.extend(home.map(|home| home.join("romm/resources")));
    folders
}

/// Ends the detail of a picture that only the title speaks for.
const BY_TITLE: &str = "; matched by title";

/// Games between two looks at whether a person is waiting on the window.
const PACE_EVERY: usize = 256;

impl MediaIndex {
    /// Manuals require an unambiguous exact path AND canonical platform.
    /// Artwork-only wrapper matching never establishes a document association.
    pub(super) fn manual_reference(
        &self,
        game: &super::library::Game,
    ) -> Option<(
        &str,
        &archivefs_core::identity_source::model::MediaReference,
    )> {
        self.manual_reference_checked(game).ok().flatten()
    }

    /// Like [`Self::manual_reference`], but explains why a manual that the
    /// provider does list is being withheld, so the panel can refuse clearly
    /// instead of silently showing nothing. `Ok(None)` means the provider
    /// lists no manual for this game.
    pub(super) fn manual_reference_checked(
        &self,
        game: &super::library::Game,
    ) -> Result<
        Option<(
            &str,
            &archivefs_core::identity_source::model::MediaReference,
        )>,
        &'static str,
    > {
        use archivefs_core::identity_source::model::ExternalVerification;
        let Some(data) = self.providers.as_ref() else {
            return Ok(None);
        };
        let path = &game.archive.absolute_path;
        let Some(record) = data.records.get(path) else {
            return Ok(None);
        };
        let Some(manual) = record.artwork.as_ref().and_then(|a| a.manual.as_ref()) else {
            return Ok(None);
        };
        if data.ambiguous.contains(path)
            || matches!(record.verification, ExternalVerification::Ambiguous)
        {
            return Err(
                "RomM lists a manual, but more than one RomM record matches this game, so it is not shown.",
            );
        }
        if matches!(record.verification, ExternalVerification::Stale) {
            return Err(
                "RomM lists a manual, but its record for this game is out of date. Refresh the RomM index to use it.",
            );
        }
        if matches!(record.verification, ExternalVerification::Unmatched) {
            return Err("RomM lists a manual, but its record is not matched to this game.");
        }
        if !record.conflicts.is_empty() {
            return Err(
                "RomM lists a manual, but its record conflicts with this game, so it is not shown.",
            );
        }
        let platform_matches = record
            .platform_candidate
            .as_deref()
            .and_then(archivefs_core::canonical_platform_for_alias)
            .is_some_and(|platform| {
                Some(platform) == archivefs_core::canonical_platform_for_alias(&game.platform)
            });
        if !platform_matches {
            return Err("RomM lists a manual, but its platform does not match this game.");
        }
        Ok(Some((&record.provider_game_id, manual)))
    }

    /// Structured answer to "why does this game have (no) cover?": what each
    /// provider had, why a candidate was or was not usable, and what was chosen.
    /// Developer/Advanced diagnostics only; computed for one game on demand.
    pub fn explain_cover(&self, game: &super::library::Game) -> String {
        let Some(data) = &self.providers else {
            return "Providers have not been indexed yet.".into();
        };
        let path = &game.archive.absolute_path;
        let mut notes: Vec<String> = Vec::new();
        if data.esde_collections.is_empty() {
            notes.push("ES-DE: not available at the default location".into());
        } else if let Some(entry) = data
            .esde_collections
            .iter()
            .find_map(|provider| provider.lookup_path(&game.platform, path))
        {
            let usable = entry
                .media
                .cover
                .is_some_and(|media| media.exists && media.readable);
            notes.push(match (&entry.entry.media.cover, usable) {
                (Some(_), true) => format!(
                    "ES-DE: matched exact platform+path; cover file present ({})",
                    entry.entry.provenance
                ),
                (Some(missing), false) => format!(
                    "ES-DE: matched, but the referenced cover file is missing or unreadable ({}); not used",
                    missing.display()
                ),
                (None, _) => "ES-DE: matched, but it has no cover reference and no downloaded_media file named after the ROM".into(),
            });
        } else {
            notes.push(format!(
                "ES-DE: no gamelist entry for platform {:?} and this exact path under {} candidate ROM root(s)",
                game.platform, data.esde_root_count
            ));
        }
        if let Some(note) = self.esde_title_notes.get(&game.archive.id) {
            notes.push((*note).into());
        }
        if data.ambiguous.contains(path) {
            notes.push("RomM: competing records for this exact path were refused".into());
        } else if let Some(record) = data.records.get(path) {
            notes.push(format!(
                "RomM: record {} matched by exact path; {}",
                record.provider_game_id,
                if record.artwork.is_some() {
                    "it has artwork (fetched on demand)"
                } else {
                    "the record has no artwork"
                }
            ));
        } else if let Some(record) = data
            .wrapper_matches
            .get(path)
            .and_then(|key| data.records.get(key))
        {
            notes.push(format!(
                "RomM: record {} matched through the game-folder wrapper rule; {}",
                record.provider_game_id,
                if record.artwork.is_some() {
                    "it has artwork (fetched on demand)"
                } else {
                    "the record has no artwork"
                }
            ));
        } else {
            notes.push("RomM: no cached record for this exact path and no unique game-folder wrapper match".into());
        }
        notes.push(
            self.resolved
                .get(&game.archive.id)
                .and_then(|resolved| resolved.artwork.get(&AssetKind::CoverFront))
                .map(|candidate| {
                    format!(
                        "Result: selected {} ({})",
                        candidate.provenance.provider.label(),
                        candidate.path.display()
                    )
                })
                .unwrap_or_else(|| "Result: no cover candidate from any provider".into()),
        );
        notes.join(" | ")
    }

    /// "Find missing artwork": how many games have a picture, and for each
    /// one without, which configured provider knows the game. Reads only what
    /// the index already holds; downloads and writes nothing.
    pub fn missing_artwork(&self, library: &Library) -> MissingArtwork {
        let mut report = MissingArtwork {
            indexed: self.providers.is_some(),
            ..MissingArtwork::default()
        };
        for game in &library.games {
            report.total += 1;
            let row = report.by_platform.entry(game.platform.clone()).or_default();
            row.0 += 1;
            if self.covers.contains_key(&game.archive.id)
                || self.titled.contains_key(&game.archive.id)
            {
                report.have += 1;
                continue;
            }
            row.1 += 1;
            report.missing += 1;
            let Some(data) = &self.providers else {
                report.nobody_knows += 1;
                continue;
            };
            let path = &game.archive.absolute_path;
            if data.ambiguous.contains(path) {
                report.romm_refused += 1;
            } else if data.records.contains_key(path)
                || data
                    .wrapper_matches
                    .get(path)
                    .is_some_and(|key| data.records.contains_key(key))
            {
                report.romm_lists_without_picture += 1;
            } else if data
                .esde_collections
                .iter()
                .any(|provider| provider.lookup_path(&game.platform, path).is_some())
            {
                report.esde_lists_without_picture += 1;
            } else {
                report.nobody_knows += 1;
            }
        }
        report
    }

    /// Developer report: one line per game with a cover, to set two versions
    /// side by side: id, platform, verified or not, where the picture is
    /// ("local", "romm-folder" in RomM's own folder here, "romm-kept" for a
    /// small copy on this computer, "romm-server"), its
    /// path or reference, and the game.
    pub fn cover_lines(&self, library: &Library, more: &HashMap<i64, Source>) -> String {
        use archivefs_core::identity_source::artwork::{ArtworkCache, ArtworkRequest};
        let kept: HashSet<String> = ArtworkCache::new(&self.identity_root, IdentityProvider::Romm)
            .keys(&self.server)
            .into_iter()
            .collect();
        let folder = self
            .settings
            .source
            .media_mapping
            .as_ref()
            .and_then(|mapping| {
                archivefs_core::identity_source::romm::media_mapping::validate_romm_media_mapping(
                    mapping,
                )
                .ok()
            });
        let mut out = String::new();
        for game in &library.games {
            let id = game.archive.id;
            let Some(source) = (self.covers.get(&id))
                .or_else(|| more.get(&id))
                .or_else(|| self.titled.get(&id))
            else {
                continue;
            };
            let (place, what) = match source {
                Source::Local(path) => ("local", path.display().to_string()),
                Source::Remote { record, .. } => {
                    let request = ArtworkRequest::from_record(record);
                    let here = [request, request.without_large()].iter().any(|request| {
                        kept.contains(&ArtworkCache::key_for(&self.server, request))
                    });
                    let reference = request
                        .large_reference
                        .or(request.small_reference)
                        .or(request.public_reference)
                        .unwrap_or_default();
                    (
                        if folder.as_ref().is_some_and(|folder| {
                            let file = reference.split(['?', '#']).next().unwrap_or_default();
                            matches!(folder.resolve(file), Ok(Some(_)))
                        }) {
                            "romm-folder"
                        } else if here {
                            "romm-kept"
                        } else {
                            "romm-server"
                        },
                        reference.to_string(),
                    )
                }
            };
            out.push_str(&format!(
                "COVER\t{id}\t{}\t{}\t{place}\t{what}\t{}\n",
                game.platform,
                if game.dat_exact.is_some() {
                    "verified"
                } else {
                    "-"
                },
                game.archive.absolute_path.display()
            ));
        }
        out
    }

    /// RomM covers chosen for games: (already in the local artwork cache, needing
    /// a network fetch). Reads the cache index; used by the developer report only.
    fn romm_cover_cache_split(&self) -> (usize, usize) {
        if self.server.is_empty() {
            return (0, 0);
        }
        let cache = archivefs_core::identity_source::artwork::ArtworkCache::new(
            &self.identity_root,
            IdentityProvider::Romm,
        );
        // The list of kept pictures is read once, not for every cover.
        let kept: HashSet<String> = cache.keys(&self.server).into_iter().collect();
        let (mut cached, mut need_network) = (0, 0);
        for source in self.covers.values() {
            if let Source::Remote { record, .. } = source {
                let request =
                    archivefs_core::identity_source::artwork::ArtworkRequest::from_record(record);
                let here = [request, request.without_large()].iter().any(|request| {
                    kept.contains(
                        &archivefs_core::identity_source::artwork::ArtworkCache::key_for(
                            &self.server,
                            request,
                        ),
                    )
                });
                if here {
                    cached += 1;
                } else {
                    need_network += 1;
                }
            }
        }
        (cached, need_network)
    }

    /// Developer report: covers by winning provider and per platform, plus the
    /// provider-side match statistics. Used by `--diagnose-artwork`.
    pub fn diagnostic_report(&self, library: &Library) -> String {
        use std::collections::BTreeMap;
        let mut by_platform: BTreeMap<&str, [usize; 4]> = BTreeMap::new(); // games, covers, screenshots, metadata
        let mut winners: BTreeMap<String, usize> = BTreeMap::new();
        for game in &library.games {
            let row = by_platform.entry(game.platform.as_str()).or_default();
            row[0] += 1;
            if self.covers.contains_key(&game.archive.id) {
                row[1] += 1;
            }
            if self.screenshots.contains_key(&game.archive.id) {
                row[2] += 1;
            }
            if self.descriptions.contains_key(&game.archive.id) {
                row[3] += 1;
            }
            if let Some(cover) = self
                .resolved
                .get(&game.archive.id)
                .and_then(|resolved| resolved.artwork.get(&AssetKind::CoverFront))
            {
                *winners
                    .entry(cover.provenance.provider.label().to_string())
                    .or_default() += 1;
            }
        }
        let (cached, need_network) = self.romm_cover_cache_split();
        let mut out = String::new();
        out.push_str(&format!(
            "games={} covers={} by_title={} screenshot_groups={} descriptions={}\n",
            library.games.len(),
            self.covers.len(),
            self.titled.len(),
            self.screenshots.len(),
            self.descriptions.len()
        ));
        out.push_str(&format!("cover winners by provider: {winners:?}\n"));
        out.push_str("platform | games | covers | screenshots | metadata\n");
        for (platform, row) in &by_platform {
            out.push_str(&format!(
                "{platform} | {} | {} | {} | {}\n",
                row[0], row[1], row[2], row[3]
            ));
        }
        out.push_str(&format!(
            "RomM covers already in the local artwork cache: {cached}; needing a network fetch: {need_network}; RomM source enabled: {}\n",
            self.stats.romm_source_enabled
        ));
        out.push_str(&format!("{:#?}\n", self.stats));
        out
    }

    pub fn source(&self, game: i64, kind: Kind) -> Option<&Source> {
        match kind {
            Kind::Cover => self
                .covers
                .get(&game)
                .or_else(|| self.late.get()?.covers.get(&game))
                .or_else(|| self.found_cover(game))
                .or_else(|| self.titled.get(&game)),
            Kind::Screenshot(index) => match self.screenshots.get(&game) {
                Some(found) => found.get(index),
                None => self.late.get()?.screenshots.get(&game)?.get(index),
            },
        }
    }
    /// The game's cover was matched by a file name or a title alone: likely,
    /// but nothing about the game itself was checked.
    pub(super) fn cover_by_name(&self, game: i64) -> bool {
        self.by_name.contains(&game)
            || (!self.covers.contains_key(&game)
                && self
                    .late
                    .get()
                    .is_some_and(|late| late.covers.contains_key(&game)))
            || (self.titled.contains_key(&game)
                && !self.covers.contains_key(&game)
                && self.found_cover(game).is_none())
    }

    /// Adds covers to an index in use, without making it again.
    pub(super) fn add_found_covers(&self, covers: HashMap<i64, PathBuf>) {
        let mut end = &self.found;
        while let Some(batch) = end.get() {
            end = &batch.next;
        }
        let _ = end.set(Box::new(FoundCovers {
            covers: covers
                .into_iter()
                .map(|(game, path)| (game, Source::Local(path)))
                .collect(),
            next: std::sync::OnceLock::new(),
        }));
    }

    fn found_cover(&self, game: i64) -> Option<&Source> {
        let mut batch = self.found.get();
        while let Some(found) = batch {
            if let Some(cover) = found.covers.get(&game) {
                return Some(cover);
            }
            batch = found.next.get();
        }
        None
    }

    pub fn discover(library: &Library) -> Self {
        Self::discover_everything_until(library, &AtomicBool::new(false))
    }

    /// [`Self::discover`] that ends early, incomplete, once `stop` is set:
    /// the library was read again and this answer is no longer wanted.
    pub(super) fn discover_until(library: &Library, stop: &AtomicBool) -> Self {
        Self::discover_impl(library, false, stop, true)
    }

    /// The build that follows when [`Self::left_for_later`] is set: every
    /// picture folder, however long its storage takes.
    pub(super) fn discover_everything_until(library: &Library, stop: &AtomicBool) -> Self {
        Self::discover_impl(library, false, stop, false)
    }

    /// Same result as [`Self::discover`], plus the provider-side near-miss
    /// statistics used by the developer report (extra work, never on the GUI's
    /// normal indexing path).
    pub fn discover_with_stats(library: &Library) -> Self {
        Self::discover_impl(library, true, &AtomicBool::new(false), false)
    }

    fn discover_impl(
        library: &Library,
        collect_stats: bool,
        stop: &AtomicBool,
        only_near: bool,
    ) -> Self {
        let start = Instant::now();
        let mut index = Self::default();
        log::debug!(
            "gui_v2 artwork indexing started: {} library games",
            library.games.len()
        );
        let config = archivefs_core::Config::load_default().ok();
        index.trusted_roots = config
            .as_ref()
            .map(|config| config.source_folders.clone())
            .unwrap_or_default();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        // ES-DE gamelist paths are relative to ES-DE's own ROM directory, so that
        // is the root that makes them comparable with catalogue paths. The
        // EmuWiz `master_rom_root` stays as a second candidate (it is what
        // EmuWiz's own ES-DE export is relative to). A gamelist entry is only
        // ever matched by an exact platform + full-path key under one of them.
        let mounts = archivefs_core::dat::archive_mounts::ArchiveMounts::load();
        let links = std::cell::RefCell::new(archivefs_core::scan_links::LinkResolver::live(None));
        let waits = |path: &Path| waits_on(&mounts, &mut links.borrow_mut(), path);
        let left_for_later = std::cell::Cell::new(false);
        let take = |root: &Path| {
            let now = !(only_near
                && (waits(root)
                    || ["downloaded_media", "gamelists", "Images"]
                        .iter()
                        .any(|inside| waits(&root.join(inside)))));
            if !now {
                left_for_later.set(true);
            }
            now
        };
        let es_de_root = home
            .as_ref()
            .map(|home| home.join("ES-DE"))
            .filter(|root| take(root))
            .filter(|root| root.is_dir());
        let local_folders = super::local_artwork_folders::configured();
        index.folder_away = local_folders.iter().any(|folder| {
            folder.enabled
                && !(only_near && waits(&folder.path))
                && !super::local_artwork_folders::safe_existing(folder)
        });
        let custom_esde: Vec<_> = local_folders
            .iter()
            .filter(|folder| {
                folder.enabled
                    && folder.layout == super::local_artwork_folders::Layout::EsDe
                    && take(&folder.path)
                    && super::local_artwork_folders::safe_existing(folder)
            })
            .map(|folder| (folder.path.clone(), folder.rom_root.clone()))
            .collect();
        let mut esde_root_specs: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
        if let Some(root) = &es_de_root
            && !custom_esde_overrides_default(root, &local_folders)
        {
            let mut roots = Vec::new();
            for candidate in [
                archivefs_core::emulator_environment::es_de_metadata::configured_rom_directory(
                    root,
                ),
                config
                    .as_ref()
                    .and_then(|config| config.master_rom_root.clone()),
            ] {
                if candidate.is_some() && !roots.contains(&candidate) {
                    roots.push(candidate);
                }
            }
            if roots.is_empty() {
                roots.push(None);
            }
            esde_root_specs.extend(roots.into_iter().map(|rom_root| (root.clone(), rom_root)));
        }
        for (root, explicit_rom_root) in custom_esde {
            esde_root_specs.extend(
                custom_esde_rom_roots(
                    &root,
                    explicit_rom_root.as_deref(),
                    config
                        .as_ref()
                        .and_then(|config| config.master_rom_root.as_deref()),
                )
                .into_iter()
                .map(|rom_root| (root.clone(), rom_root)),
            );
        }
        let esde_collections: Vec<_> = esde_root_specs.iter()
            .map(|(root, rom_root)| archivefs_core::emulator_environment::es_de_metadata::discover_provider_snapshot_with_rom_root(root, 1, rom_root.as_deref()))
            .collect();
        let esde_present = !esde_collections.is_empty();
        // ES-DE indexes are per system, and a lookup key starts with the
        // platform, so a game only needs the indexes of its own platform.
        let mut esde_by_platform: HashMap<
            &str,
            Vec<&archivefs_core::emulator_environment::es_de_metadata::EsDeProviderIndex>,
        > = HashMap::new();
        for provider in &esde_collections {
            for provider_index in &provider.indexes {
                if let Some(platform) = provider_index
                    .entries
                    .iter()
                    .find_map(|entry| entry.canonical_platform.as_deref())
                {
                    esde_by_platform
                        .entry(platform)
                        .or_default()
                        .push(provider_index);
                }
            }
        }
        let esde_titles: HashMap<&str, TitleIndex> = esde_by_platform
            .iter()
            .map(|(platform, indexes)| (*platform, TitleIndex::new(platform, indexes)))
            .collect();
        if config.is_none() {
            index
                .warnings
                .push("Game-folder configuration could not be read.".into());
        }
        if let Some(provider) = esde_collections.first() {
            index.warnings.extend(provider.warnings.clone());
        }
        // Same environment/default discovery roots as the legacy local provider.
        let launchbox_root = std::env::var_os("LAUNCHBOX_ROOT")
            .map(PathBuf::from)
            .or_else(|| {
                home.as_ref().map(|home| {
                    home.join(".wine/drive_c/users")
                        .join(std::env::var_os("USER").unwrap_or_else(|| "user".into()))
                        .join("LaunchBox")
                })
            });
        let mut launchbox_roots: Vec<PathBuf> = launchbox_root.into_iter().collect();
        launchbox_roots.extend(
            local_folders
                .iter()
                .filter(|folder| {
                    folder.enabled
                        && folder.layout == super::local_artwork_folders::Layout::LaunchBox
                        && take(&folder.path)
                        && super::local_artwork_folders::safe_existing(folder)
                })
                .map(|folder| folder.path.clone()),
        );
        let mut seen_launchbox_roots = HashSet::new();
        launchbox_roots.retain(|root| seen_launchbox_roots.insert(root.clone()));
        let launchbox: Vec<_> = launchbox_roots
            .into_iter()
            .filter(|root| take(root) && root.is_dir())
            .filter_map(|root| {
                match archivefs_core::identity_source::launchbox_local::discover_launchbox_local(
                    &root, 1,
                ) {
                    Ok(snapshot) => Some(snapshot),
                    Err(error) => {
                        index.warnings.push(error);
                        None
                    }
                }
            })
            .collect();
        // Thumbnails the libretro front end already keeps, used in place by
        // the verified catalogue name only.
        let (local_thumbnails, thumbnails_left) =
            archivefs_core::metadata_engine::local_thumbnails::LocalThumbnails::discover_where(
                |root| !(only_near && waits(root)),
            );
        index.left_for_later = left_for_later.get() || thumbnails_left;
        if local_thumbnails.truncated {
            index.warnings.push(
                "RetroArch's thumbnail folder holds more pictures than were read; some may not be shown."
                    .into(),
            );
        }
        index.fallback_sources = format!(
            "ES-DE: {}. LaunchBox: {}. RetroArch thumbnails: {}.",
            if esde_present {
                "local index checked"
            } else {
                "not available at the configured/default location"
            },
            if !launchbox.is_empty() {
                "local index checked"
            } else {
                "not available at the configured/default location"
            },
            if !local_thumbnails.is_empty() {
                "local folder checked"
            } else {
                "not available at the configured/default location"
            }
        );
        let mut records = HashMap::new();
        let mut ambiguous = HashSet::new();
        if let Ok(root) = default_identity_root() {
            index.identity_root = root.clone();
            index.settings = SettingsLocation::new(&root, IdentityProvider::Romm)
                .load()
                .unwrap_or_default();
            match IdentitySourceApi::new(&root, IdentityProvider::Romm).open_cache(None) {
                Ok(cache) => {
                    index.romm_list = RommList::Read;
                    index.server = cache.server_id.clone();
                    for record in cache.records {
                        if let Some(path) = record.archivefs_path.clone()
                            && records.insert(path.clone(), Arc::new(record)).is_some()
                        {
                            ambiguous.insert(path);
                        }
                    }
                    for path in &ambiguous {
                        records.remove(path);
                    }
                    if index.settings.source.media_mapping.is_none() {
                        let folders: Vec<PathBuf> = romm_folders(home.as_deref())
                            .into_iter()
                            .filter(|folder| take(folder))
                            .collect();
                        let some: Vec<&ExternalIdentityRecord> =
                            records.values().map(Arc::as_ref).collect();
                        // For this index only; the settings file stays as it is.
                        index.settings.source.media_mapping =
                            archivefs_core::identity_source::artwork::ArtworkCache::new(
                                &root,
                                IdentityProvider::Romm,
                            )
                            .find_media_folder(
                                &index.server,
                                &some,
                                &folders,
                            );
                        if let Some(found) = &index.settings.source.media_mapping {
                            index.fallback_sources.push_str(&format!(
                                " RomM: its pictures are read from {}.",
                                found.local_root.display()
                            ));
                        }
                    }
                }
                Err(error) => {
                    if error != archivefs_core::identity_source::cache::CacheRefusal::Missing {
                        index.romm_list = RommList::Unreadable;
                    }
                    index.warnings.push(super::plain_words::with_technical(
                        "RomM's saved list could not be checked, so its pictures are not used for now.",
                        &format!("{error:?}"),
                    ));
                }
            }
        } else {
            index
                .warnings
                .push("RomM cache location could not be resolved.".into());
        }
        log::debug!(
            "gui_v2 artwork indexing provider snapshots ready: {} cached identity records",
            records.len()
        );
        // Diagnostics only: which catalogue rows share a file name, so an
        // unmatched provider entry can be classed as a near miss (same file,
        // different path/platform) versus genuinely absent from the catalogue.
        let mut rows_by_file_name: HashMap<std::ffi::OsString, Vec<(String, PathBuf)>> =
            HashMap::new();
        let mut size_by_path: HashMap<PathBuf, Option<u64>> = HashMap::new();
        for game in library.games.iter().filter(|_| collect_stats) {
            if let Some(name) = game.archive.absolute_path.file_name() {
                rows_by_file_name
                    .entry(name.to_os_string())
                    .or_default()
                    .push((game.platform.clone(), game.archive.absolute_path.clone()));
                size_by_path.insert(
                    game.archive.absolute_path.clone(),
                    game.archive.size_bytes.map(|size| size as u64),
                );
            }
        }
        let mut esde_matched_keys = HashSet::<String>::new();
        let mut esde_matched_entries = HashSet::<String>::new();
        let mut romm_matched_paths = HashSet::<PathBuf>::new();
        index.stats.romm_records = records.len();
        index.stats.romm_with_path = records.len();
        let wrapper_matches = wrapper_record_matches(library, &records);
        index.stats.romm_wrapper_matches = wrapper_matches.len();
        // Stored results of the metadata engine: corrections, provider
        // answers and downloaded pictures. Read-only here.
        let engine = engine::EngineOverlay::open();
        // Preparing artwork goes through every game of the library: while a
        // person is at the window it works at a quarter of its pace, in the
        // gaps between small steps, and at full pace by itself otherwise.
        let mut since = Instant::now();
        // Pictures the collection keeps in folders beside its games, used
        // where they are and found by the game's file name.
        // Only listings kept from before are used here: a folder that has to
        // be listed is left to [`late_beside_games`], after the index is shown.
        let mut beside_games =
            archivefs_core::metadata_engine::beside_games::BesideGames::open_kept_only()
                .among((library.games.iter()).map(|game| game.archive.absolute_path.as_path()));
        let mut beside_covers: HashMap<i64, Source> = HashMap::new();
        let mut beside_screenshots: HashMap<i64, Vec<Source>> = HashMap::new();
        for (position, game) in library.games.iter().enumerate() {
            if position % PACE_EVERY == 0 {
                archivefs_core::dat::auto_identify::pace_for_a_person(&mut since, stop);
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    return index;
                }
            }
            let id = game.archive.id;
            let path = &game.archive.absolute_path;
            let engine_input = engine.as_ref().and_then(|engine| {
                let sha1 = game
                    .dat_exact_hashes
                    .as_ref()
                    .and_then(|hashes| hashes.sha1.as_deref());
                engine.candidates(sha1, path)
            });
            // Exact archive-path record first; otherwise the strictly
            // path-anchored game-folder wrapper rule (see the function).
            let matched_record_path = if records.contains_key(path) {
                Some(path)
            } else {
                wrapper_matches.get(path)
            };
            let matched_record = matched_record_path.and_then(|key| records.get(key));
            // Only an exact catalogue match has a verified name; a title or a
            // file name is never looked up in the thumbnail folders.
            let thumbnails_found = match game.verified_content.as_deref() {
                Some(content) if game.dat_exact.is_some() && !content.names.is_empty() => {
                    local_thumbnails.find(game.made_for.unwrap_or(&game.platform), &content.names)
                }
                _ => Vec::new(),
            };
            let beside_found = beside_games.for_game(path);
            // No provider can contribute to this row. Its neutral local-only
            // projection and generic diagnostic are generated for selection,
            // rather than retaining identical scaffolding for every game.
            if matched_record.is_none()
                && !ambiguous.contains(path)
                && !esde_by_platform.contains_key(game.platform.as_str())
                && launchbox.is_empty()
                && thumbnails_found.is_empty()
                && beside_found.is_empty()
                && game.screenscraper.is_none()
                && engine_input.is_none()
            {
                continue;
            }
            let mut external_match = matched_record.is_some()
                || ambiguous.contains(path)
                || game.screenscraper.is_some()
                || engine_input.is_some();
            let mut metadata = base_metadata(game);
            let mut artwork_candidates = Vec::<(ArtworkCandidate, Source)>::new();
            let add_metadata = |metadata: &mut Vec<MetadataCandidate>,
                                field,
                                value: Option<String>,
                                provider,
                                detail: &str| {
                if let Some(value) = value.filter(|value| !value.trim().is_empty()) {
                    metadata.push(MetadataCandidate {
                        field,
                        value,
                        provenance: Provenance {
                            provider,
                            source_class: SourceClass::ProviderCache,
                            retrieved_at_unix_seconds: 0,
                            detail: detail.into(),
                            cache_path: None,
                        },
                    });
                }
            };
            let mut sources = index.fallback_sources.clone();
            // Prefer already-local pictures; a remote server must never hold them up.
            if let Some(entry) = esde_by_platform
                .get(game.platform.as_str())
                .and_then(|indexes| {
                    indexes
                        .iter()
                        .find_map(|provider| provider.lookup_path(&game.platform, path))
                })
            {
                external_match = true;
                sources.push_str(" ES-DE matched this game.");
                index.stats.esde_matched_games += 1;
                esde_matched_entries.insert(entry.entry.provenance.clone());
                esde_matched_keys.insert(
                    archivefs_core::emulator_environment::es_de_metadata::provider_path_key(
                        &game.platform,
                        path,
                    ),
                );
                if entry.entry.media.cover.is_some()
                    && !entry.media.cover.is_some_and(|media| media.exists)
                {
                    index.stats.esde_matched_missing_cover_file += 1;
                }
                artwork_candidates.extend(esde_artwork_candidates(&entry));
                add_metadata(
                    &mut metadata,
                    MetadataField::Title,
                    entry.entry.name.clone(),
                    Provider::EsDe,
                    "ES-DE gamelist cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Description,
                    entry.entry.description.clone(),
                    Provider::EsDe,
                    "ES-DE gamelist cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::ReleaseDate,
                    entry.entry.release_date.clone(),
                    Provider::EsDe,
                    "ES-DE gamelist cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Developer,
                    entry.entry.developer.clone(),
                    Provider::EsDe,
                    "ES-DE gamelist cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Publisher,
                    entry.entry.publisher.clone(),
                    Provider::EsDe,
                    "ES-DE gamelist cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Genre,
                    entry.entry.genre.clone(),
                    Provider::EsDe,
                    "ES-DE gamelist cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Players,
                    entry.entry.players.clone(),
                    Provider::EsDe,
                    "ES-DE gamelist cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Rating,
                    entry.entry.rating.clone(),
                    Provider::EsDe,
                    "ES-DE gamelist cache",
                );
            }
            // No exact entry with a cover: the same title on the same system,
            // only when one picture fits. It lends the picture and nothing
            // else: no metadata, and no claim about which game this is.
            if !artwork_candidates
                .iter()
                .any(|(candidate, _)| candidate.kind == AssetKind::CoverFront)
                && let Some(titles) = esde_titles.get(game.platform.as_str())
            {
                match titles.lookup(path) {
                    TitleMatch::One(entry) => {
                        external_match = true;
                        sources.push_str(" ES-DE has artwork for this title.");
                        index
                            .esde_title_notes
                            .insert(id, "ES-DE: artwork matched by title on the same system");
                        for (mut candidate, source) in esde_artwork_candidates(&entry) {
                            candidate.provenance.detail.push_str(BY_TITLE);
                            artwork_candidates.push((candidate, source));
                        }
                    }
                    TitleMatch::Ambiguous => {
                        index.esde_title_notes.insert(
                            id,
                            "ES-DE: several different pictures fit this title, so none was chosen",
                        );
                    }
                    TitleMatch::None => {}
                }
            }
            if let Some((provider, found)) = launchbox.iter().find_map(|provider| {
                provider
                    .lookup(None, Some(path), Some(&game.platform), None)
                    .map(|found| (provider, found))
            }) {
                external_match = true;
                sources.push_str(" LaunchBox matched this game.");
                index.stats.launchbox_matched_games += 1;
                let snapshot = provider.media_snapshot(&found);
                if let Some(path) = snapshot
                    .cover
                    .and_then(|reference| reference.hosted_reference)
                    .map(PathBuf::from)
                    .filter(|path| path.is_file())
                {
                    artwork_candidates.push((
                        ArtworkCandidate {
                            kind: AssetKind::CoverFront,
                            path: path.clone(),
                            cached: true,
                            provenance: Provenance {
                                provider: Provider::Local,
                                source_class: SourceClass::LocalEvidence,
                                retrieved_at_unix_seconds: 0,
                                detail: found.game.provenance.clone(),
                                cache_path: Some(path.clone()),
                            },
                        },
                        Source::Local(path),
                    ));
                }
                for reference in snapshot.screenshots.into_iter().take(8) {
                    if let Some(path) = reference
                        .hosted_reference
                        .map(PathBuf::from)
                        .filter(|path| path.is_file())
                    {
                        artwork_candidates.push((
                            ArtworkCandidate {
                                kind: AssetKind::Screenshot,
                                path: path.clone(),
                                cached: true,
                                provenance: Provenance {
                                    provider: Provider::Local,
                                    source_class: SourceClass::LocalEvidence,
                                    retrieved_at_unix_seconds: 0,
                                    detail: found.game.provenance.clone(),
                                    cache_path: Some(path.clone()),
                                },
                            },
                            Source::Local(path),
                        ));
                    }
                }
            }
            if !thumbnails_found.is_empty() {
                external_match = true;
                sources.push_str(" RetroArch's thumbnail folder has pictures for this game.");
                index.stats.retroarch_thumbnail_games += 1;
                artwork_candidates.extend(local_thumbnail_candidates(thumbnails_found));
            }
            if !beside_found.is_empty() {
                // Added after every other source, see below.
                external_match = true;
                sources.push_str(" A folder beside the game has pictures named after it.");
                index.stats.beside_games += 1;
            }
            if let Some(record) = matched_record {
                index.stats.romm_matched_games += 1;
                if let Some(key) = matched_record_path {
                    romm_matched_paths.insert(key.clone());
                }
                add_metadata(
                    &mut metadata,
                    MetadataField::Description,
                    record.synopsis.clone(),
                    Provider::Romm,
                    "RomM identity cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Genre,
                    (!record.genres.is_empty()).then(|| record.genres.join(" · ")),
                    Provider::Romm,
                    "RomM identity cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Players,
                    record.players.clone(),
                    Provider::Romm,
                    "RomM identity cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Rating,
                    record.rating.map(|value| value.to_string()),
                    Provider::Romm,
                    "RomM identity cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::ReleaseDate,
                    record.release_year.map(|value| value.to_string()),
                    Provider::Romm,
                    "RomM identity cache",
                );
            }
            if let Some(record) = matched_record
                && record.artwork.is_some()
            {
                artwork_candidates.push((
                    ArtworkCandidate {
                        kind: AssetKind::CoverFront,
                        path: PathBuf::from(format!("romm://{}/cover", record.provider_game_id)),
                        cached: false,
                        provenance: Provenance {
                            provider: Provider::Romm,
                            source_class: SourceClass::ProviderCache,
                            retrieved_at_unix_seconds: record.imported_at_unix_seconds.max(0)
                                as u64,
                            detail: "RomM identity cache".into(),
                            cache_path: None,
                        },
                    },
                    Source::Remote {
                        record: record.clone(),
                        kind: Kind::Cover,
                    },
                ));
                for ordinal in 0..record
                    .artwork
                    .as_ref()
                    .map_or(0, |art| art.screenshots.len())
                    .min(8)
                {
                    artwork_candidates.push((
                        ArtworkCandidate {
                            kind: AssetKind::Screenshot,
                            path: PathBuf::from(format!(
                                "romm://{}/screenshot/{ordinal}",
                                record.provider_game_id
                            )),
                            cached: false,
                            provenance: Provenance {
                                provider: Provider::Romm,
                                source_class: SourceClass::ProviderCache,
                                retrieved_at_unix_seconds: record.imported_at_unix_seconds.max(0)
                                    as u64,
                                detail: "RomM identity cache".into(),
                                cache_path: None,
                            },
                        },
                        Source::Remote {
                            record: record.clone(),
                            kind: Kind::Screenshot(ordinal),
                        },
                    ));
                }
            }
            if let Some(saved) = &game.screenscraper {
                let values = &saved.values;
                add_metadata(
                    &mut metadata,
                    MetadataField::Title,
                    values.title.clone(),
                    Provider::ScreenScraper,
                    "accepted ScreenScraper cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Description,
                    values.synopsis.clone(),
                    Provider::ScreenScraper,
                    "accepted ScreenScraper cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Developer,
                    values.developer.clone(),
                    Provider::ScreenScraper,
                    "accepted ScreenScraper cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Publisher,
                    values.publisher.clone(),
                    Provider::ScreenScraper,
                    "accepted ScreenScraper cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Genre,
                    values.genre.clone(),
                    Provider::ScreenScraper,
                    "accepted ScreenScraper cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::Players,
                    values.players.clone(),
                    Provider::ScreenScraper,
                    "accepted ScreenScraper cache",
                );
                add_metadata(
                    &mut metadata,
                    MetadataField::ReleaseDate,
                    values.release_year.map(|value| value.to_string()),
                    Provider::ScreenScraper,
                    "accepted ScreenScraper cache",
                );
            }
            if !external_match {
                continue;
            }
            let mut status = provider_status(
                esde_present,
                matched_record.is_some(),
                game.screenscraper.is_some(),
            );
            // Engine results go last: every source that was here before
            // keeps the precedence it had, and the engine fills what is
            // still missing. Only the user's own corrections outrank them.
            let engine_priority = engine_input
                .as_ref()
                .and(engine.as_ref())
                .and_then(|engine| engine.priority());
            engine::append(
                engine_input,
                &mut metadata,
                &mut artwork_candidates,
                &mut status,
            );
            add_beside(beside_found, &mut artwork_candidates);
            let local_count = artwork_candidates
                .iter()
                .filter(|(candidate, source)| {
                    candidate.kind == AssetKind::Screenshot && matches!(source, Source::Local(_))
                })
                .count();
            let input = AggregationInput {
                metadata,
                artwork: artwork_candidates
                    .iter()
                    .map(|(candidate, _)| candidate.clone())
                    .collect(),
                provider_status: status,
            };
            let resolved = engine::resolve(input, engine_priority);
            if let Some(candidate) = resolved.artwork.get(&AssetKind::CoverFront) {
                let detail = &candidate.provenance.detail;
                let beside =
                    detail.contains(archivefs_core::metadata_engine::beside_games::BY_NAME);
                if beside || detail.ends_with(BY_TITLE) {
                    index.by_name.insert(id);
                }
                if let Some((_, source)) = artwork_candidates
                    .iter()
                    .find(|(item, _)| item.kind == candidate.kind && item.path == candidate.path)
                {
                    let covers = if beside {
                        &mut beside_covers
                    } else {
                        &mut index.covers
                    };
                    covers.insert(id, source.clone());
                }
            }
            // The neutral resolver chooses a representative per artwork kind.
            // Keep the full screenshot gallery belonging to that selected source,
            // in provider order, instead of treating the representative as the
            // entire gallery. Other providers' screenshots cannot enter it.
            if let Some(winner) = resolved.artwork.get(&AssetKind::Screenshot) {
                let mut seen = HashSet::new();
                let gallery: Vec<_> = artwork_candidates
                    .iter()
                    .filter(|(candidate, _)| {
                        candidate.kind == AssetKind::Screenshot
                            && candidate.provenance.provider == winner.provenance.provider
                            && candidate.provenance.source_class == winner.provenance.source_class
                            && candidate.provenance.detail == winner.provenance.detail
                            && seen.insert(candidate.path.clone())
                    })
                    .take(8)
                    .map(|(_, source)| source.clone())
                    .collect();
                if !gallery.is_empty() {
                    let beside = (winner.provenance.detail)
                        .contains(archivefs_core::metadata_engine::beside_games::BY_NAME);
                    let screenshots = if beside {
                        &mut beside_screenshots
                    } else {
                        &mut index.screenshots
                    };
                    screenshots.insert(id, gallery);
                }
            }
            if let Some(description) = resolved.fields.get(&MetadataField::Description) {
                index.descriptions.insert(id, description.value.clone());
            }
            index.resolved.insert(id, resolved);
            if ambiguous.contains(path) {
                sources.push_str(" Competing RomM records were refused.");
            }
            sources.push_str(&index.warnings.join("\n"));
            index.diagnostics.insert(id, {
                screenshot_diagnostic(
                    path,
                    local_count,
                    matched_record.map(|record| {
                        (
                            record.provider_game_id.as_str(),
                            record
                                .artwork
                                .as_ref()
                                .map_or(0, |artwork| artwork.screenshots.len()),
                        )
                    }),
                    &sources,
                    !index.warnings.is_empty() || ambiguous.contains(path),
                )
            });
        }
        // The same file in two places (loose, and inside a mounted collection) is two
        // records but one picture: a record with no cover borrows the cover of a
        // record proven to be the same file. Nothing is requested or overwritten.
        share_covers_between_identical_files(
            library
                .games
                .iter()
                .map(|game| (game.archive.id, super::library::copy_key(game))),
            &mut index.covers,
        );
        // A copy in quarantine may have no current match left to go by: what
        // is known of it is shown with the copy that stayed.
        let stands_for = super::duplicate_undo::shown_with_the_copy_that_stayed(
            archivefs_core::default_database_path().ok().as_deref(),
        );
        // Pictures found by name in a folder beside the game come last, so what
        // was shown until then stays, and is the same at every start.
        for id in lend_then_fill(&stands_for, &mut index.covers, beside_covers) {
            index.by_name.remove(&id);
        }
        lend_then_fill(&stands_for, &mut index.screenshots, beside_screenshots);
        // Last of all, and only for a game that still has no cover: a picture
        // named with its known title, see `titled`. So a title that came or
        // changed never takes away or replaces a cover.
        let versions = ArcadeVersions::kept();
        for (position, game) in library.games.iter().enumerate() {
            if position % PACE_EVERY == 0 {
                archivefs_core::dat::auto_identify::pace_for_a_person(&mut since, stop);
                if stop.load(std::sync::atomic::Ordering::Relaxed) {
                    return index;
                }
            }
            let id = game.archive.id;
            if index.covers.contains_key(&id) {
                continue;
            }
            let arcade =
                archivefs_core::dat::rename_policy::system_keeps_file_names(Some(&game.platform));
            // Never by title for an arcade game, see `beside_by_more_than_its_name`.
            let Some(title) = (if arcade {
                Some("")
            } else {
                game.title_for_matching()
            }) else {
                continue;
            };
            let found = cover_by_title(
                title,
                (esde_titles.get(game.platform.as_str())).filter(|_| !arcade),
                || beside_by_more_than_its_name(&mut beside_games, &versions, game),
                || {
                    if arcade {
                        return Vec::new();
                    }
                    local_thumbnails.find(
                        game.made_for.unwrap_or(&game.platform),
                        std::slice::from_ref(&title.to_string()),
                    )
                },
            );
            if let Some(path) = found {
                index.titled.insert(id, Source::Local(path));
            }
        }
        lend_to_the_copy_that_stayed(&stands_for, &mut index.descriptions);
        let mut counted_entries = HashSet::<String>::new();
        for provider in esde_collections.iter().filter(|_| collect_stats) {
            for provider_index in &provider.indexes {
                for entry in &provider_index.entries {
                    // The same entry is indexed once per candidate root.
                    if !counted_entries.insert(entry.provenance.clone()) {
                        continue;
                    }
                    index.stats.esde_entries += 1;
                    if let Some(cover) = &entry.media.cover {
                        index.stats.esde_cover_refs += 1;
                        if provider_index
                            .media
                            .get(cover)
                            .is_some_and(|media| media.exists)
                        {
                            index.stats.esde_cover_files_present += 1;
                        }
                    }
                    let Some(platform) = entry.canonical_platform.as_deref() else {
                        continue;
                    };
                    let source = entry.canonical_path.as_deref().unwrap_or(&entry.path);
                    let key =
                        archivefs_core::emulator_environment::es_de_metadata::provider_path_key(
                            platform, source,
                        );
                    if esde_matched_keys.contains(&key)
                        || esde_matched_entries.contains(&entry.provenance)
                    {
                        continue;
                    }
                    index.stats.esde_unmatched_total += 1;
                    let same_name = source
                        .file_name()
                        .and_then(|name| rows_by_file_name.get(name));
                    if same_name.is_some() {
                        index.stats.esde_unmatched_near_miss += 1;
                        *index
                            .stats
                            .esde_near_miss_by_platform
                            .entry(platform.to_string())
                            .or_default() += 1;
                    }
                    if index.stats.esde_unmatched_samples.len() < 12 {
                        index.stats.esde_unmatched_samples.push(format!(
                            "[{}] platform={platform} path={} cover_ref={} same-file-name catalogue rows: {:?}",
                            entry.system,
                            source.display(),
                            entry.media.cover.is_some(),
                            same_name.map(|rows| rows.iter().take(3).cloned().collect::<Vec<_>>())
                        ));
                    }
                }
            }
        }
        for (path, record) in records.iter().filter(|_| collect_stats) {
            let platform = record
                .platform_candidate
                .clone()
                .or_else(|| record.provider_platform_name.clone())
                .unwrap_or_else(|| "(none)".into());
            let entry = index.stats.romm_by_platform.entry(platform).or_default();
            entry.0 += 1;
            entry.1 += usize::from(romm_matched_paths.contains(path));
            entry.2 += usize::from(record.artwork.is_some());
            if romm_matched_paths.contains(path) {
                continue;
            }
            index.stats.romm_unmatched_total += 1;
            let same_name = path
                .file_name()
                .and_then(|name| rows_by_file_name.get(name));
            if let Some(rows) = same_name {
                index.stats.romm_unmatched_near_miss += 1;
                let same_platform: Vec<_> = rows
                    .iter()
                    .filter(|(row_platform, _)| {
                        record.platform_candidate.as_deref() == Some(row_platform.as_str())
                    })
                    .collect();
                let entry = index
                    .stats
                    .romm_near_miss_by_platform
                    .entry(
                        record
                            .platform_candidate
                            .clone()
                            .unwrap_or_else(|| "(none)".into()),
                    )
                    .or_default();
                entry.0 += 1;
                if same_platform.len() == 1 {
                    entry.1 += 1;
                    let size = size_by_path.get(&same_platform[0].1).copied().flatten();
                    if size.is_some() && size == record.file_size_bytes {
                        entry.2 += 1;
                    }
                }
                entry.3 += usize::from(record.artwork.is_some());
            }
            if index.stats.romm_unmatched_samples.len() < 12 {
                index.stats.romm_unmatched_samples.push(format!(
                    "romm id={} platform={:?} path={} same-file-name catalogue rows: {:?}",
                    record.provider_game_id,
                    record.platform_candidate,
                    path.display(),
                    same_name.map(|rows| rows.iter().take(3).cloned().collect::<Vec<_>>())
                ));
            }
        }
        index.stats.romm_source_enabled = index.settings.source.enabled;
        index.providers = Some(Arc::new(ProviderData {
            esde_root_count: esde_root_specs.len(),
            esde_collections,
            records,
            wrapper_matches,
            ambiguous,
        }));
        index.elapsed_ms = start.elapsed().as_millis();
        log::debug!(
            "gui_v2 artwork indexing: {} covers, {} ms",
            index.covers.len(),
            index.elapsed_ms
        );
        index
    }
}

/// Associates a catalogue row with a RomM record when RomM's path and the
/// catalogue path differ only by ONE wrapper folder: RomM knows
/// `<dir>/<file>` while the catalogue holds `<dir>/<game folder>/<file>` (a
/// multi-file/"set" layout). This is anchored on the record's own mapped path
/// (same directory, same file name) and the same platform, so it is not title
/// or file-name guessing across the library, and it grants only artwork and
/// display metadata; it never changes game identity.
///
/// It is refused whenever the association is not one-to-one: a record with
/// several possible wrapper folders, or a wrapper row that several records
/// (or a record that several rows) could claim.
/// Everything the index reads from the library's own rows, as one number.
/// Two libraries with the same number give the same index, as far as the
/// library goes; what the providers hold is not part of it.
pub(super) fn inputs_of(library: &Library) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    library.games.len().hash(&mut hasher);
    for game in &library.games {
        game.archive.id.hash(&mut hasher);
        game.archive.absolute_path.hash(&mut hasher);
        game.archive.size_bytes.hash(&mut hasher);
        game.title.hash(&mut hasher);
        game.title_for_matching().hash(&mut hasher);
        game.platform.hash(&mut hasher);
        game.dat_exact.is_some().hash(&mut hasher);
        if let Some(hashes) = &game.dat_exact_hashes {
            hashes.sha1.hash(&mut hasher);
        }
        if let Some(content) = game.verified_content.as_deref() {
            content.names.hash(&mut hasher);
            content.sha1.hash(&mut hasher);
            content.sha256.hash(&mut hasher);
        }
        if let Some(found) = &game.screenscraper {
            format!("{found:?}").hash(&mut hasher);
        }
    }
    hasher.finish()
}

pub(super) fn wrapper_record_matches(
    library: &Library,
    records: &HashMap<PathBuf, Arc<ExternalIdentityRecord>>,
) -> HashMap<PathBuf, PathBuf> {
    if records.is_empty() {
        return HashMap::new();
    }
    let mut by_dir_and_name: HashMap<(PathBuf, std::ffi::OsString), Vec<&PathBuf>> = HashMap::new();
    for record_path in records.keys() {
        if let (Some(dir), Some(name)) = (record_path.parent(), record_path.file_name()) {
            by_dir_and_name
                .entry((dir.to_path_buf(), name.to_os_string()))
                .or_default()
                .push(record_path);
        }
    }
    let mut claims: HashMap<&PathBuf, Vec<&PathBuf>> = HashMap::new();
    for game in &library.games {
        let path = &game.archive.absolute_path;
        if records.contains_key(path) {
            continue;
        }
        let (Some(grandparent), Some(name)) = (
            path.parent().and_then(|parent| parent.parent()),
            path.file_name(),
        ) else {
            continue;
        };
        let Some(bucket) = by_dir_and_name.get(&(grandparent.to_path_buf(), name.to_os_string()))
        else {
            continue;
        };
        if let [record_path] = bucket.as_slice() {
            let same_platform = records
                .get(*record_path)
                .and_then(|record| record.platform_candidate.as_deref())
                .is_some_and(|platform| platform == game.platform);
            if same_platform {
                claims.entry(*record_path).or_default().push(path);
            }
        }
    }
    // A record already matched exactly by a catalogue row is not re-used.
    let exact: HashSet<&PathBuf> = library
        .games
        .iter()
        .map(|game| &game.archive.absolute_path)
        .filter(|path| records.contains_key(*path))
        .collect();
    claims
        .into_iter()
        .filter(|(record_path, rows)| rows.len() == 1 && !exact.contains(*record_path))
        .map(|(record_path, rows)| (rows[0].clone(), record_path.clone()))
        .collect()
}

/// Artwork candidates for an ES-DE entry that was matched by exact platform and
/// path. A gamelist reference to a file that is not on disk (or unreadable) is
/// not a candidate at all: an unusable higher-priority reference must never win
/// a tie against a usable lower-priority one.
/// The thumbnail folders of every RetroArch installation the existing
/// environment discovery finds, indexed by file name. Read-only; a failed
/// discovery simply means no such pictures.
/// Pictures from RetroArch's thumbnail folders, shown where they are.
/// A folder beside the game only fills what nothing else has, as
/// [`late_beside_games`] does: a picture shown so far stays, and it is the
/// same one at every start.
fn add_beside(
    found: Vec<archivefs_core::metadata_engine::beside_games::BesidePicture>,
    candidates: &mut Vec<(ArtworkCandidate, Source)>,
) {
    let had: Vec<_> = candidates.iter().map(|(one, _)| one.kind).collect();
    for picture in found {
        if had.contains(&picture.kind) {
            continue;
        }
        candidates.push((
            ArtworkCandidate {
                kind: picture.kind,
                path: picture.path.clone(),
                cached: true,
                provenance: Provenance {
                    provider: Provider::Local,
                    source_class: SourceClass::LocalEvidence,
                    retrieved_at_unix_seconds: 0,
                    detail: picture.detail,
                    cache_path: Some(picture.path.clone()),
                },
            },
            Source::Local(picture.path),
        ));
    }
}

pub(super) fn local_thumbnail_candidates(
    found: Vec<archivefs_core::metadata_engine::local_thumbnails::LocalThumbnail>,
) -> Vec<(ArtworkCandidate, Source)> {
    found
        .into_iter()
        .map(|thumbnail| {
            (
                ArtworkCandidate {
                    kind: thumbnail.kind,
                    path: thumbnail.path.clone(),
                    cached: true,
                    provenance: Provenance {
                        provider: Provider::Local,
                        source_class: SourceClass::LocalEvidence,
                        retrieved_at_unix_seconds: 0,
                        detail: thumbnail.detail,
                        cache_path: Some(thumbnail.path.clone()),
                    },
                },
                Source::Local(thumbnail.path),
            )
        })
        .collect()
}

pub(super) fn esde_artwork_candidates(
    entry: &archivefs_core::emulator_environment::es_de_metadata::EsDeResolvedEntry,
) -> Vec<(ArtworkCandidate, Source)> {
    let usable = |availability: Option<
        archivefs_core::emulator_environment::es_de_metadata::EsDeMediaAvailability,
    >| availability.is_some_and(|media| media.exists && media.readable);
    // Found by ES-DE's own naming convention, which only takes real files;
    // checked again here because the index may be older than the disk.
    let still_a_file = |path: &Option<PathBuf>| {
        path.as_deref().is_some_and(|path| {
            std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
        })
    };
    let media = &entry.entry.media;
    let mut out = Vec::new();
    for (kind, reference, available) in [
        (
            AssetKind::CoverFront,
            &media.cover,
            usable(entry.media.cover),
        ),
        (
            AssetKind::Screenshot,
            &media.screenshot,
            usable(entry.media.screenshot),
        ),
        (
            AssetKind::Logo,
            &media.marquee,
            still_a_file(&media.marquee),
        ),
        (
            AssetKind::TitleScreen,
            &media.title_screen,
            still_a_file(&media.title_screen),
        ),
        (
            AssetKind::CoverBack,
            &media.back_cover,
            still_a_file(&media.back_cover),
        ),
        (
            AssetKind::HeroBackground,
            &media.fanart,
            still_a_file(&media.fanart),
        ),
    ] {
        if let (true, Some(path)) = (available, reference) {
            out.push((
                ArtworkCandidate {
                    kind,
                    path: path.clone(),
                    cached: true,
                    provenance: Provenance {
                        provider: Provider::EsDe,
                        source_class: SourceClass::ProviderCache,
                        retrieved_at_unix_seconds: 0,
                        detail: entry.entry.provenance.clone(),
                        cache_path: Some(path.clone()),
                    },
                },
                Source::Local(path.clone()),
            ));
        }
    }
    out
}

// Suppress automatic discovery for the same provider root even if its
// explicitly chosen ROM tree became unavailable: absence is not fallback consent.
fn custom_esde_overrides_default(
    root: &std::path::Path,
    folders: &[super::local_artwork_folders::Folder],
) -> bool {
    let canonical = std::fs::canonicalize(root).ok();
    folders.iter().any(|folder| {
        folder.enabled
            && folder.layout == super::local_artwork_folders::Layout::EsDe
            && folder.rom_root.is_some()
            && (folder.path == root || canonical.as_ref() == Some(&folder.path))
    })
}

/// An explicit root is authoritative for this provider's path mapping; never
/// mix it with older roots and accidentally associate the same relative name.
fn custom_esde_rom_roots(
    root: &std::path::Path,
    explicit: Option<&std::path::Path>,
    master: Option<&std::path::Path>,
) -> Vec<Option<PathBuf>> {
    if let Some(explicit) = explicit {
        return vec![Some(explicit.to_path_buf())];
    }
    let mut roots = Vec::new();
    for candidate in [
        archivefs_core::emulator_environment::es_de_metadata::configured_rom_directory(root),
        master.map(std::path::Path::to_path_buf),
    ] {
        if candidate.is_some() && !roots.contains(&candidate) {
            roots.push(candidate);
        }
    }
    if roots.is_empty() {
        roots.push(None);
    }
    roots
}

#[cfg(test)]
mod storage_tests {
    use super::*;

    #[test]
    fn only_storage_that_is_not_this_computers_own_is_waited_for() {
        let mounts = archivefs_core::dat::archive_mounts::ArchiveMounts::parse(
            "20 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
             21 20 0:50 / /remote-pictures rw - nfs4 server:/pictures rw\n",
        );
        let links = &mut archivefs_core::scan_links::LinkResolver::live(None);
        assert!(!waits_on(&mounts, links, Path::new("/home/user/ES-DE")));
        assert!(waits_on(
            &mounts,
            links,
            Path::new("/remote-pictures/ES-DE")
        ));
        // Also where a link on a local disk leads.
        let folder = tempfile::tempdir().unwrap();
        let pictures = folder.path().canonicalize().unwrap().join("pictures");
        std::fs::create_dir(&pictures).unwrap();
        let link = folder.path().join("ES-DE");
        std::os::unix::fs::symlink(&pictures, &link).unwrap();
        assert!(!waits_on(&mounts, links, &link));
        let shared = archivefs_core::dat::archive_mounts::ArchiveMounts::parse(&format!(
            "20 1 8:1 / / rw - ext4 /dev/sda1 rw\n\
             21 20 0:50 / {} rw - nfs4 server:/pictures rw\n",
            pictures.display()
        ));
        assert!(waits_on(&shared, links, &link));
        // A folder that is only called "remote" is an ordinary folder.
        assert!(!waits_on(&mounts, links, Path::new("/remote/ES-DE")));
        // An unreadable mount table changes nothing.
        let unknown = archivefs_core::dat::archive_mounts::ArchiveMounts::parse("");
        assert!(!waits_on(
            &unknown,
            links,
            Path::new("/remote-pictures/ES-DE")
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::PersistedArchive;
    use archivefs_core::emulator_environment::es_de_metadata::parse_and_index_gamelist_with_roots;
    use std::path::Path;

    fn row(id: i64, platform: &str, path: &str) -> PersistedArchive {
        PersistedArchive {
            id,
            source_folder_id: 1,
            relative_path: path.into(),
            absolute_path: path.into(),
            archive_kind: "zip".into(),
            display_name: Path::new(path)
                .file_stem()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            normalized_name: String::new(),
            size_bytes: Some(1),
            modified_time_unix_seconds: Some(1),
            platform: Some(platform.into()),
            platform_source: Some("test".into()),
            last_known_health: "pending".into(),
            last_seen_at: "now".into(),
            last_verified_missing_at: None,
            identity_report: None,
        }
    }

    fn record(id: &str, path: &str, platform: &str, artwork: bool) -> Arc<ExternalIdentityRecord> {
        let mut value = serde_json::json!({
            "provider": "romm", "server_id": "fixture", "provider_game_id": id,
            "provider_path": "roms/x", "archivefs_path": path,
            "platform_candidate": platform,
            "regions": [], "hashes": [], "metadata_provider_ids": [], "related_files": [],
            "sibling_game_ids": [], "imported_at_unix_seconds": 0,
            "verification": "strong_external", "conflicts": [], "evidence": [],
        });
        if artwork {
            value["artwork"] =
                serde_json::json!({"reference": "/c.png", "small_reference": "/c.png"});
        }
        Arc::new(serde_json::from_value(value).unwrap())
    }

    fn library(rows: Vec<PersistedArchive>) -> Library {
        Library::new(rows)
    }

    fn records(
        items: Vec<Arc<ExternalIdentityRecord>>,
    ) -> HashMap<PathBuf, Arc<ExternalIdentityRecord>> {
        items
            .into_iter()
            .map(|record| (record.archivefs_path.clone().unwrap(), record))
            .collect()
    }

    // --- game-folder wrapper rule -------------------------------------

    #[test]
    fn wrapper_rule_links_a_set_folder_layout_to_its_record() {
        let library = library(vec![row(
            1,
            "Sharp X68000",
            "/g/x68/Set 3 (Alice Soft)/Set 3 [FD].zip",
        )]);
        let records = records(vec![record(
            "9",
            "/g/x68/Set 3 [FD].zip",
            "Sharp X68000",
            true,
        )]);
        let matches = wrapper_record_matches(&library, &records);
        assert_eq!(
            matches.get(Path::new("/g/x68/Set 3 (Alice Soft)/Set 3 [FD].zip")),
            Some(&PathBuf::from("/g/x68/Set 3 [FD].zip"))
        );
    }

    #[test]
    fn wrapper_rule_never_crosses_platforms_or_directories() {
        let records = records(vec![record("9", "/g/x68/Game.zip", "Sharp X68000", true)]);
        // Same title and file name, different platform.
        let other_platform = library(vec![row(1, "MegaDrive", "/g/x68/Wrap/Game.zip")]);
        assert!(wrapper_record_matches(&other_platform, &records).is_empty());
        // Same file name under an unrelated directory.
        let other_dir = library(vec![row(1, "Sharp X68000", "/elsewhere/Wrap/Game.zip")]);
        assert!(wrapper_record_matches(&other_dir, &records).is_empty());
        // Two levels of wrapper is not "one wrapper folder".
        let deep = library(vec![row(1, "Sharp X68000", "/g/x68/A/B/Game.zip")]);
        assert!(wrapper_record_matches(&deep, &records).is_empty());
        // A similar but different file name is never matched.
        let renamed = library(vec![row(1, "Sharp X68000", "/g/x68/Wrap/Game (Rev 1).zip")]);
        assert!(wrapper_record_matches(&renamed, &records).is_empty());
    }

    #[test]
    fn wrapper_rule_refuses_ambiguity_and_never_overrides_an_exact_match() {
        let records = records(vec![record("9", "/g/x68/Disk.zip", "Sharp X68000", true)]);
        // Two set folders both claim the one record: neither gets it.
        let ambiguous = library(vec![
            row(1, "Sharp X68000", "/g/x68/Game A/Disk.zip"),
            row(2, "Sharp X68000", "/g/x68/Game B/Disk.zip"),
        ]);
        assert!(wrapper_record_matches(&ambiguous, &records).is_empty());
        // A row that already matches the record exactly keeps it; a wrapper
        // row does not also take it.
        let exact_too = library(vec![
            row(1, "Sharp X68000", "/g/x68/Disk.zip"),
            row(2, "Sharp X68000", "/g/x68/Game A/Disk.zip"),
        ]);
        assert!(wrapper_record_matches(&exact_too, &records).is_empty());
    }

    #[test]
    fn provider_matching_never_creates_verified_identity() {
        let library = library(vec![row(1, "Sharp X68000", "/g/x68/Wrap/Game.zip")]);
        let records = records(vec![record("9", "/g/x68/Game.zip", "Sharp X68000", true)]);
        let matches = wrapper_record_matches(&library, &records);
        assert_eq!(matches.len(), 1);
        let game = &library.games[0];
        assert!(!game.identified);
        assert_ne!(game.identity_summary(), "Verified");
    }

    // --- ES-DE candidates ---------------------------------------------

    fn esde_entry(
        media_root: &Path,
        platform_dir: &str,
        xml: &[u8],
        platform: &str,
        path: &str,
    ) -> Option<archivefs_core::emulator_environment::es_de_metadata::EsDeResolvedEntry> {
        let index = parse_and_index_gamelist_with_roots(
            Path::new("/es/gamelists/x/gamelist.xml"),
            xml,
            platform_dir,
            1,
            media_root,
            Some(Path::new("/roms")),
        );
        index.lookup_path(platform, Path::new(path))
    }

    #[test]
    fn esde_candidates_skip_references_to_files_that_are_not_on_disk() {
        let directory = tempfile::tempdir().unwrap();
        let media = directory.path().join("downloaded_media");
        std::fs::create_dir_all(media.join("snes/miximages")).unwrap();
        std::fs::write(media.join("snes/miximages/Present.png"), b"png").unwrap();
        let xml = b"<gameList>\
            <game><path>./Present.sfc</path><image>./images/Present-image.png</image></game>\
            <game><path>./Gone.sfc</path><image>./images/Gone-image.png</image></game>\
            </gameList>";
        let present = esde_entry(&media, "snes", xml, "SNES", "/roms/snes/Present.sfc").unwrap();
        let candidates = esde_artwork_candidates(&present);
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].0.kind, AssetKind::CoverFront);
        let gone = esde_entry(&media, "snes", xml, "SNES", "/roms/snes/Gone.sfc").unwrap();
        assert!(gone.entry.media.cover.is_some());
        assert!(esde_artwork_candidates(&gone).is_empty());
    }

    #[test]
    fn an_unusable_esde_reference_does_not_suppress_a_usable_lower_priority_cover() {
        let directory = tempfile::tempdir().unwrap();
        let media = directory.path().join("downloaded_media");
        std::fs::create_dir_all(&media).unwrap();
        let xml = b"<gameList><game><path>./Gone.sfc</path><image>./images/Gone-image.png</image></game></gameList>";
        let gone = esde_entry(&media, "snes", xml, "SNES", "/roms/snes/Gone.sfc").unwrap();
        let romm = ArtworkCandidate {
            kind: AssetKind::CoverFront,
            path: PathBuf::from("romm://9/cover"),
            cached: false,
            provenance: Provenance {
                provider: Provider::Romm,
                source_class: SourceClass::ProviderCache,
                retrieved_at_unix_seconds: 0,
                detail: "RomM identity cache".into(),
                cache_path: None,
            },
        };
        let mut artwork: Vec<_> = esde_artwork_candidates(&gone)
            .into_iter()
            .map(|(candidate, _)| candidate)
            .collect();
        artwork.push(romm);
        let resolved = metadata_aggregation::resolve(AggregationInput {
            artwork,
            ..Default::default()
        });
        assert_eq!(
            resolved.artwork[&AssetKind::CoverFront].provenance.provider,
            Provider::Romm
        );
    }

    #[test]
    fn a_usable_local_esde_cover_is_preferred_over_a_remote_one() {
        let directory = tempfile::tempdir().unwrap();
        let media = directory.path().join("downloaded_media");
        std::fs::create_dir_all(media.join("snes/miximages")).unwrap();
        std::fs::write(media.join("snes/miximages/Game.png"), b"png").unwrap();
        let xml = b"<gameList><game><path>./Game.sfc</path><image>./images/Game-image.png</image></game></gameList>";
        let entry = esde_entry(&media, "snes", xml, "SNES", "/roms/snes/Game.sfc").unwrap();
        let mut artwork: Vec<_> = esde_artwork_candidates(&entry)
            .into_iter()
            .map(|(candidate, _)| candidate)
            .collect();
        artwork.push(ArtworkCandidate {
            kind: AssetKind::CoverFront,
            path: PathBuf::from("romm://9/cover"),
            cached: false,
            provenance: Provenance {
                provider: Provider::Romm,
                source_class: SourceClass::ProviderCache,
                retrieved_at_unix_seconds: 0,
                detail: "RomM".into(),
                cache_path: None,
            },
        });
        let resolved = metadata_aggregation::resolve(AggregationInput {
            artwork,
            ..Default::default()
        });
        assert_eq!(
            resolved.artwork[&AssetKind::CoverFront].provenance.provider,
            Provider::EsDe
        );
    }

    #[test]
    fn the_same_file_on_two_platforms_never_cross_matches() {
        let directory = tempfile::tempdir().unwrap();
        let media = directory.path().join("downloaded_media");
        std::fs::create_dir_all(&media).unwrap();
        let xml = b"<gameList><game><path>./Sonic.zip</path><name>Sonic</name></game></gameList>";
        assert!(
            esde_entry(
                &media,
                "genesis",
                xml,
                "MegaDrive",
                "/roms/genesis/Sonic.zip"
            )
            .is_some()
        );
        // The identical path under another platform is a different key.
        assert!(
            esde_entry(
                &media,
                "genesis",
                xml,
                "MasterSystem",
                "/roms/genesis/Sonic.zip"
            )
            .is_none()
        );
        assert!(
            esde_entry(
                &media,
                "genesis",
                xml,
                "MegaDrive",
                "/roms/genesis/Sonic (Rev A).zip"
            )
            .is_none()
        );
    }

    #[test]
    fn same_title_on_two_platforms_resolves_only_its_own_artwork() {
        let directory = tempfile::tempdir().unwrap();
        let media = directory.path().join("downloaded_media");
        for dir in ["apple2", "bbcmicro"] {
            std::fs::create_dir_all(media.join(dir).join("covers")).unwrap();
            std::fs::write(media.join(dir).join("covers/Adventure.png"), dir.as_bytes()).unwrap();
        }
        let xml =
            b"<gameList><game><path>./Adventure.zip</path><name>Adventure</name></game></gameList>";
        let index_for = |dir: &str| {
            parse_and_index_gamelist_with_roots(
                Path::new("/es/gamelists/x/gamelist.xml"),
                xml,
                dir,
                1,
                &media,
                Some(Path::new("/roms")),
            )
        };
        let apple = index_for("apple2");
        let bbc = index_for("bbcmicro");
        // Each platform resolves exactly its own file, via its own index.
        let apple_hit = apple
            .lookup_path("Apple II", Path::new("/roms/apple2/Adventure.zip"))
            .unwrap();
        let bbc_hit = bbc
            .lookup_path("BBC Micro", Path::new("/roms/bbcmicro/Adventure.zip"))
            .unwrap();
        assert_eq!(
            apple_hit.entry.media.cover,
            Some(media.join("apple2/covers/Adventure.png"))
        );
        assert_eq!(
            bbc_hit.entry.media.cover,
            Some(media.join("bbcmicro/covers/Adventure.png"))
        );
        // Same title AND same file name, asked under the other platform: no hit
        // from either index, so nothing can fall back to the wrong cover.
        assert!(
            apple
                .lookup_path("BBC Micro", Path::new("/roms/apple2/Adventure.zip"))
                .is_none()
        );
        assert!(
            bbc.lookup_path("Apple II", Path::new("/roms/bbcmicro/Adventure.zip"))
                .is_none()
        );
        assert!(
            apple
                .lookup_path("Apple II", Path::new("/roms/bbcmicro/Adventure.zip"))
                .is_none()
        );
        // The resolver only ever sees the candidates of the matched index.
        let apple_candidates = esde_artwork_candidates(&apple_hit);
        assert!(
            apple_candidates
                .iter()
                .all(|(candidate, _)| candidate.path.starts_with(media.join("apple2")))
        );
    }

    #[test]
    fn wrapper_rule_same_file_name_on_two_platforms_claims_only_its_own_platform() {
        let records = records(vec![
            record("1", "/g/a/Game.zip", "Sharp X68000", true),
            record("2", "/g/b/Game.zip", "MegaDrive", true),
        ]);
        let rows = vec![
            row(1, "Sharp X68000", "/g/a/Wrap/Game.zip"),
            row(2, "MegaDrive", "/g/b/Wrap/Game.zip"),
            // Right directory, wrong platform for that record.
            row(3, "MegaDrive", "/g/a/Wrap2/Game.zip"),
        ];
        let forward = wrapper_record_matches(&library(rows.clone()), &records);
        let mut reversed_rows = rows;
        reversed_rows.reverse();
        let reversed = wrapper_record_matches(&library(reversed_rows), &records);
        // Row order never changes the outcome.
        assert_eq!(forward, reversed);
        assert_eq!(forward.len(), 2);
        assert_eq!(
            forward[Path::new("/g/a/Wrap/Game.zip")],
            PathBuf::from("/g/a/Game.zip")
        );
        assert_eq!(
            forward[Path::new("/g/b/Wrap/Game.zip")],
            PathBuf::from("/g/b/Game.zip")
        );
        assert!(!forward.contains_key(Path::new("/g/a/Wrap2/Game.zip")));
    }

    // --- diagnostics ----------------------------------------------------

    #[test]
    fn missing_artwork_counts_what_each_provider_knows_and_changes_nothing() {
        let library = library(vec![
            row(1, "SNES", "/g/snes/Has.zip"),
            row(2, "SNES", "/g/snes/ListedNoPicture.zip"),
            row(3, "SNES", "/g/snes/Unknown.zip"),
        ]);
        let mut index = MediaIndex::default();
        assert!(!index.missing_artwork(&library).indexed);
        index.providers = Some(Arc::new(ProviderData {
            esde_collections: Vec::new(),
            esde_root_count: 0,
            records: records(vec![record(
                "9",
                "/g/snes/ListedNoPicture.zip",
                "SNES",
                false,
            )]),
            wrapper_matches: HashMap::new(),
            ambiguous: HashSet::new(),
        }));
        index
            .covers
            .insert(1, Source::Local(PathBuf::from("/art/has.png")));
        let report = index.missing_artwork(&library);
        assert_eq!((report.total, report.have, report.missing), (3, 1, 2));
        assert_eq!(report.romm_lists_without_picture, 1);
        assert_eq!(report.nobody_knows, 1);
        assert_eq!(report.by_platform["SNES"], (3, 2));
        assert!(
            report
                .lines()
                .iter()
                .any(|line| line.contains("1 of 3") || line.contains("1 of 3 games"))
        );
    }

    #[test]
    fn explain_cover_says_what_each_provider_had_without_guessing() {
        let library = library(vec![
            row(1, "SNES", "/g/snes/Known.zip"),
            row(2, "SNES", "/g/snes/Unknown.zip"),
        ]);
        let mut index = MediaIndex::default();
        index.providers = Some(Arc::new(ProviderData {
            esde_collections: Vec::new(),
            esde_root_count: 0,
            records: records(vec![record("9", "/g/snes/Known.zip", "SNES", false)]),
            wrapper_matches: HashMap::new(),
            ambiguous: HashSet::new(),
        }));
        let known = index.explain_cover(&library.games[0]);
        assert!(known.contains("RomM: record 9 matched by exact path"));
        assert!(known.contains("the record has no artwork"));
        assert!(known.contains("Result: no cover candidate from any provider"));
        let unknown = index.explain_cover(&library.games[1]);
        assert!(unknown.contains("no cached record for this exact path"));
        assert!(unknown.contains("ES-DE: not available"));
        assert_eq!(
            MediaIndex::default().explain_cover(&library.games[0]),
            "Providers have not been indexed yet."
        );
    }
    fn manual_fixture_index(game_path: &Path, root: &Path) -> MediaIndex {
        let mut record = serde_json::to_value(
            record("manual-7", game_path.to_str().unwrap(), "Saturn", false).as_ref(),
        )
        .unwrap();
        record["artwork"] = serde_json::json!({
            "reference": "", "small_reference": null,
            "manual": { "hosted_reference": "/manuals/guide.cbz", "public_reference": null }
        });
        let record = Arc::new(serde_json::from_value(record).unwrap());
        let mut index = MediaIndex::default();
        index.settings.source.media_mapping = Some(
            archivefs_core::identity_source::romm::media_mapping::RommMediaMapping {
                provider_prefix: "/manuals".into(),
                local_root: root.to_path_buf(),
            },
        );
        index.providers = Some(Arc::new(ProviderData {
            esde_collections: Vec::new(),
            esde_root_count: 0,
            records: records(vec![record]),
            wrapper_matches: HashMap::new(),
            ambiguous: HashSet::new(),
        }));
        index
    }

    #[test]
    fn selected_game_romm_manual_uses_existing_mapping_model_and_provenance() {
        use super::super::{
            documents::{DocumentPreferences, GameDocumentAssociation, GameDocumentSource},
            game_documents::discover_game_documents,
            library::Game,
        };
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("guide.cbz");
        super::super::manual_viewer::tests::cbz(&path);
        let before = std::fs::read(&path).unwrap();
        let game_path = root.path().join("game.bin");
        let game = Game::from_archive(row(7, "Saturn", game_path.to_str().unwrap()));
        let index = manual_fixture_index(&game_path, root.path());
        let mut prefs = DocumentPreferences::default();
        let (docs, issue) = discover_game_documents(&game, &prefs, Some(&index));
        assert!(issue.is_none());
        assert_eq!(docs.len(), 1, "nearby and RomM paths deduplicate");
        assert_eq!(docs[0].association, GameDocumentAssociation::RommRecord);
        assert!(matches!(docs[0].source, GameDocumentSource::Romm(_)));
        assert!(docs[0].association_reason.contains("manual-7"));
        assert!(
            docs[0]
                .association_reason
                .contains("not document-content verification")
        );
        assert_eq!(docs[0].page_count, Some(3));
        prefs.associations.insert(path.clone(), 7);
        let (docs, _) = discover_game_documents(&game, &prefs, Some(&index));
        assert_eq!(docs[0].association, GameDocumentAssociation::Explicit);
        prefs.associations.insert(path.clone(), 99);
        assert!(
            discover_game_documents(&game, &prefs, Some(&index))
                .0
                .is_empty()
        );
        assert_eq!(std::fs::read(path).unwrap(), before);
    }

    #[test]
    fn romm_manual_requires_exact_path_platform_and_unambiguous_current_record() {
        use super::super::library::Game;
        use archivefs_core::identity_source::model::ExternalVerification;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("game.bin");
        let game = Game::from_archive(row(7, "Saturn", path.to_str().unwrap()));
        for state in [
            ExternalVerification::Stale,
            ExternalVerification::Unmatched,
            ExternalVerification::Ambiguous,
        ] {
            let mut index = manual_fixture_index(&path, root.path());
            let data = Arc::get_mut(index.providers.as_mut().unwrap()).unwrap();
            Arc::get_mut(data.records.get_mut(&path).unwrap())
                .unwrap()
                .verification = state;
            assert!(index.manual_reference(&game).is_none());
        }
        let mut index = manual_fixture_index(&path, root.path());
        let data = Arc::get_mut(index.providers.as_mut().unwrap()).unwrap();
        data.ambiguous.insert(path.clone());
        assert!(index.manual_reference(&game).is_none());
        let wrong_platform = Game::from_archive(row(7, "NES", path.to_str().unwrap()));
        let mut index = manual_fixture_index(&path, root.path());
        assert!(index.manual_reference(&wrong_platform).is_none());
        let wrapper = root.path().join("wrapper/game.bin");
        Arc::get_mut(index.providers.as_mut().unwrap())
            .unwrap()
            .wrapper_matches
            .insert(wrapper.clone(), path.clone());
        let wrapper_game = Game::from_archive(row(8, "Saturn", wrapper.to_str().unwrap()));
        assert!(index.manual_reference(&wrapper_game).is_none());
    }

    #[test]
    fn romm_manual_mapping_and_missing_file_explain_unavailability() {
        use super::super::{
            documents::DocumentPreferences, game_documents::discover_game_documents, library::Game,
        };
        let root = tempfile::tempdir().unwrap();
        let games = root.path().join("games");
        std::fs::create_dir(&games).unwrap();
        let path = games.join("game.bin");
        let game = Game::from_archive(row(7, "Saturn", path.to_str().unwrap()));
        let mut index = manual_fixture_index(&path, root.path());
        let prefs = DocumentPreferences::default();
        let (docs, issue) = discover_game_documents(&game, &prefs, Some(&index));
        assert!(docs.is_empty());
        assert!(issue.unwrap().contains("no longer available"));
        index.settings.source.media_mapping = None;
        let (_, issue) = discover_game_documents(&game, &prefs, Some(&index));
        assert!(issue.unwrap().contains("safely map"));
    }

    #[test]
    fn romm_manual_withheld_states_give_clear_refusals() {
        use super::super::{
            documents::DocumentPreferences, game_documents::discover_game_documents, library::Game,
        };
        use archivefs_core::identity_source::model::ExternalVerification;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("game.bin");
        let game = Game::from_archive(row(7, "Saturn", path.to_str().unwrap()));
        let prefs = DocumentPreferences::default();
        for (state, expected) in [
            (ExternalVerification::Stale, "out of date"),
            (ExternalVerification::Unmatched, "not matched"),
            (ExternalVerification::Ambiguous, "more than one"),
        ] {
            let mut index = manual_fixture_index(&path, root.path());
            let data = Arc::get_mut(index.providers.as_mut().unwrap()).unwrap();
            Arc::get_mut(data.records.get_mut(&path).unwrap())
                .unwrap()
                .verification = state;
            let (docs, issue) = discover_game_documents(&game, &prefs, Some(&index));
            assert!(docs.is_empty());
            assert!(issue.unwrap().contains(expected));
        }
        let mut index = manual_fixture_index(&path, root.path());
        Arc::get_mut(index.providers.as_mut().unwrap())
            .unwrap()
            .ambiguous
            .insert(path.clone());
        assert!(
            discover_game_documents(&game, &prefs, Some(&index))
                .1
                .unwrap()
                .contains("more than one")
        );
        let wrong = Game::from_archive(row(7, "NES", path.to_str().unwrap()));
        let index = manual_fixture_index(&path, root.path());
        assert!(
            discover_game_documents(&wrong, &prefs, Some(&index))
                .1
                .unwrap()
                .contains("platform")
        );
    }

    #[test]
    fn game_without_romm_manual_is_not_an_error() {
        use super::super::{
            documents::DocumentPreferences, game_documents::discover_game_documents, library::Game,
        };
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("game.bin");
        let game = Game::from_archive(row(7, "Saturn", path.to_str().unwrap()));
        let mut index = manual_fixture_index(&path, root.path());
        let data = Arc::get_mut(index.providers.as_mut().unwrap()).unwrap();
        Arc::get_mut(data.records.get_mut(&path).unwrap())
            .unwrap()
            .artwork = None;
        let (docs, issue) =
            discover_game_documents(&game, &DocumentPreferences::default(), Some(&index));
        assert!(docs.is_empty() && issue.is_none());
    }

    #[test]
    fn romm_manual_remote_only_and_unsupported_are_refused_locally() {
        use super::super::{
            documents::DocumentPreferences, game_documents::discover_game_documents, library::Game,
        };
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("game.bin");
        let game = Game::from_archive(row(7, "Saturn", path.to_str().unwrap()));
        let prefs = DocumentPreferences::default();
        // Remote-only reference: never fetched, refused as unmappable.
        let mut index = manual_fixture_index(&path, root.path());
        let data = Arc::get_mut(index.providers.as_mut().unwrap()).unwrap();
        let record = Arc::get_mut(data.records.get_mut(&path).unwrap()).unwrap();
        let manual = record.artwork.as_mut().unwrap().manual.as_mut().unwrap();
        manual.hosted_reference = None;
        manual.public_reference = Some("https://example.invalid/guide.pdf".into());
        let (docs, issue) = discover_game_documents(&game, &prefs, Some(&index));
        assert!(docs.is_empty());
        assert!(issue.unwrap().contains("safely map"));
        // Unsupported content behind an allowed name is listed but not openable.
        std::fs::write(root.path().join("guide.cbz"), b"not an archive").unwrap();
        let index = manual_fixture_index(&path, root.path());
        let (docs, _) = discover_game_documents(&game, &prefs, Some(&index));
        assert_eq!(docs.len(), 1);
        assert_ne!(
            docs[0].viewer,
            super::super::documents::DocumentOpenCapability::Supported
        );
        assert!(docs[0].refusal_reason.is_some());
    }

    #[test]
    fn romm_manual_with_identity_conflict_is_refused_distinctly() {
        use super::super::{
            documents::DocumentPreferences, game_documents::discover_game_documents, library::Game,
        };
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("game.bin");
        let game = Game::from_archive(row(7, "Saturn", path.to_str().unwrap()));
        let mut index = manual_fixture_index(&path, root.path());
        let data = Arc::get_mut(index.providers.as_mut().unwrap()).unwrap();
        let record = Arc::get_mut(data.records.get_mut(&path).unwrap()).unwrap();
        record
            .conflicts
            .push(archivefs_core::identity_source::model::IdentityConflict {
                field: archivefs_core::identity_source::model::ConflictField::Platform,
                external: "a".into(),
                local: "b".into(),
                detail: "d".into(),
            });
        let (docs, issue) =
            discover_game_documents(&game, &DocumentPreferences::default(), Some(&index));
        assert!(docs.is_empty());
        assert!(issue.unwrap().contains("conflicts"));
    }
}

#[cfg(test)]
mod separate_rom_root_tests {
    use super::super::local_artwork_folders::{Folder, Layout, safe_existing};
    use super::*;
    #[test]
    fn explicit_rom_tree_uses_existing_parser_without_old_root_fallback_or_writes() {
        let dir = tempfile::tempdir().unwrap();
        let provider = dir.path().join("ES DE art");
        let roms = dir.path().join("separate ROMs");
        let previous = dir.path().join("old ROMs");
        std::fs::create_dir_all(provider.join("gamelists/nes")).unwrap();
        std::fs::create_dir_all(provider.join("downloaded_media")).unwrap();
        for root in [&roms, &previous] {
            std::fs::create_dir_all(root.join("nes")).unwrap();
            std::fs::write(root.join("nes/game.zip"), b"original").unwrap();
        }
        let gamelist = provider.join("gamelists/nes/gamelist.xml");
        let xml = b"<gameList><game><path>./game.zip</path><name>Exact path game</name></game></gameList>";
        std::fs::write(&gamelist, xml).unwrap();
        let roots = custom_esde_rom_roots(&provider, Some(&roms), Some(&previous));
        assert_eq!(roots, vec![Some(roms.clone())]);
        let collection = archivefs_core::emulator_environment::es_de_metadata::discover_provider_snapshot_with_rom_root(&provider, 1, roots[0].as_deref());
        assert!(
            collection
                .lookup_path("NES", &roms.join("nes/game.zip"))
                .is_some()
        );
        assert!(
            collection
                .lookup_path("NES", &previous.join("nes/game.zip"))
                .is_none()
        );
        assert_eq!(std::fs::read(&gamelist).unwrap(), xml);
        for root in [&roms, &previous] {
            assert_eq!(
                std::fs::read(root.join("nes/game.zip")).unwrap(),
                b"original"
            );
        }
    }
    #[test]
    fn missing_or_linked_explicit_tree_never_enables_automatic_default_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let provider = dir.path().join("ES-DE");
        std::fs::create_dir_all(provider.join("gamelists")).unwrap();
        std::fs::create_dir_all(provider.join("downloaded_media")).unwrap();
        let mut folder = Folder {
            path: provider.clone(),
            layout: Layout::EsDe,
            enabled: true,
            rom_root: Some(dir.path().join("missing")),
        };
        assert!(!safe_existing(&folder));
        assert!(custom_esde_overrides_default(&provider, &[folder.clone()]));
        #[cfg(unix)]
        {
            let alias = dir.path().join("linked-roms");
            std::os::unix::fs::symlink(&provider, &alias).unwrap();
            folder.rom_root = Some(alias);
            assert!(!safe_existing(&folder));
        }
        folder.rom_root = None;
        assert!(safe_existing(&folder));
        assert!(!custom_esde_overrides_default(&provider, &[folder]));
        assert_eq!(custom_esde_rom_roots(&provider, None, None), vec![None]);
    }
}

/// What proves two records are the same file: the SHA-1 of an exact catalogue match and the file's
/// size. A title, a file name or a platform label is never enough.
pub(super) fn exact_file_key(
    hashes: Option<&archivefs_core::dat::library_identity_summary::LibraryItemHashes>,
) -> Option<(String, u64)> {
    let hashes = hashes?;
    let sha1 = hashes.sha1.as_deref()?.trim().to_ascii_lowercase();
    (sha1.len() == 40 && sha1.bytes().all(|b| b.is_ascii_hexdigit()))
        .then_some((sha1, hashes.size_bytes?))
}

/// A record without a cover takes the cover of the lowest-numbered record that has one and is the
/// same file (same key). Covers a record already has are never replaced, records with different
/// keys never share, and nothing is read from disk or requested. Returns how many were shared.
pub(super) fn share_covers_between_identical_files(
    records: impl Iterator<Item = (i64, Option<(String, u64)>)>,
    covers: &mut HashMap<i64, Source>,
) -> usize {
    let mut by_file: HashMap<(String, u64), Vec<i64>> = HashMap::new();
    for (id, key) in records {
        if let Some(key) = key {
            by_file.entry(key).or_default().push(id);
        }
    }
    let mut shared = 0;
    for mut ids in by_file.into_values().filter(|ids| ids.len() > 1) {
        ids.sort_unstable();
        let Some(donor) = ids.iter().find_map(|id| covers.get(id).cloned()) else {
            continue;
        };
        for id in ids {
            if let std::collections::hash_map::Entry::Vacant(slot) = covers.entry(id) {
                slot.insert(donor.clone());
                shared += 1;
            }
        }
    }
    shared
}

/// Gives each copy that stayed what it lacks and its quarantined copy has.
fn lend_to_the_copy_that_stayed<T: Clone>(
    stands_for: &HashMap<i64, i64>,
    known: &mut HashMap<i64, T>,
) {
    let mut pairs: Vec<_> = stands_for.iter().collect();
    pairs.sort_unstable();
    for (from, _) in pairs {
        let to = archivefs_core::repair::quarantine_handover::shown_as(stands_for, *from);
        if let Some(value) = known.get(from).cloned() {
            known.entry(to).or_insert(value);
        }
    }
}

/// A cover on this computer that is named with a game's known title: from a
/// folder beside the game (first here and in [`late_beside_games`], so every
/// start gives the same), then from ES-DE, then from RetroArch's thumbnails.
/// Where ES-DE has different pictures for the title, none.
fn cover_by_title(
    title: &str,
    esde: Option<&TitleIndex>,
    beside: impl FnOnce() -> Vec<archivefs_core::metadata_engine::beside_games::BesidePicture>,
    thumbnails: impl FnOnce() -> Vec<archivefs_core::metadata_engine::local_thumbnails::LocalThumbnail>,
) -> Option<PathBuf> {
    let beside = (beside().into_iter())
        .find(|picture| picture.kind == AssetKind::CoverFront)
        .map(|picture| picture.path);
    if beside.is_some() {
        return beside;
    }
    match esde.map_or(TitleMatch::None, |titles| titles.lookup_title(title)) {
        TitleMatch::One(entry) => {
            if let Some(cover) = entry.entry.media.cover {
                return Some(cover);
            }
        }
        TitleMatch::Ambiguous => return None,
        TitleMatch::None => {}
    }
    (thumbnails().into_iter())
        .find(|picture| picture.kind == AssetKind::CoverFront)
        .map(|picture| picture.path)
}

/// Lends as [`lend_to_the_copy_that_stayed`] does, then gives what was found
/// beside a game to those that still have nothing. Returns the others.
fn lend_then_fill<T: Clone>(
    stands_for: &HashMap<i64, i64>,
    known: &mut HashMap<i64, T>,
    beside: HashMap<i64, T>,
) -> Vec<i64> {
    lend_to_the_copy_that_stayed(stands_for, known);
    let mut not_needed = Vec::new();
    for (id, value) in beside {
        if let std::collections::hash_map::Entry::Vacant(slot) = known.entry(id) {
            slot.insert(value);
        } else {
            not_needed.push(id);
        }
    }
    not_needed
}

#[cfg(test)]
mod same_file_cover_tests {
    use super::*;

    #[test]
    fn an_arcade_game_never_gets_the_picture_of_a_machine_that_shares_its_title() {
        use std::collections::BTreeMap;
        let folder = tempfile::tempdir().unwrap();
        let system = folder.path().join("arcade");
        std::fs::create_dir_all(system.join("covers")).unwrap();
        for file in ["m4madeup.zip", "covers/madeup.png"] {
            std::fs::write(system.join(file), b"x").unwrap();
        }
        let mut archive = crate::gui_v2::tests::archive(1, "m4madeup", Some("Arcade"));
        archive.absolute_path = system.join("m4madeup.zip");
        let game = &mut crate::gui_v2::library::Game::from_archive(archive);
        game.title = "Made Up (Another Maker) (set 1)".into();
        let found = |game: &crate::gui_v2::library::Game, sets: &[(&str, &str)]| {
            let sets = (sets.iter())
                .map(|(set, original)| (set.to_string(), original.to_string()))
                .collect();
            let versions =
                ArcadeVersions::new("one".into(), BTreeMap::from([("Arcade".into(), sets)]));
            let mut beside =
                archivefs_core::metadata_engine::beside_games::BesideGames::with_store(None);
            beside_by_more_than_its_name(&mut beside, &versions, game).len()
        };
        assert_eq!(found(game, &[]), 0);
        // The arcade list's own word is what joins two sets.
        assert_eq!(found(game, &[("m4madeup", "madeup")]), 1);
        // On any other system the title finds it.
        game.platform = "Super Nintendo".into();
        assert_eq!(found(game, &[]), 1);
    }

    #[test]
    fn a_title_finds_a_cover_beside_first_then_in_the_thumbnails() {
        use archivefs_core::metadata_engine::beside_games::BesidePicture;
        use archivefs_core::metadata_engine::local_thumbnails::LocalThumbnail;
        let beside = |kind| BesidePicture {
            kind,
            path: "beside.png".into(),
            detail: String::new(),
        };
        let thumbnail = || LocalThumbnail {
            kind: AssetKind::CoverFront,
            path: "thumbnail.png".into(),
            detail: String::new(),
        };
        let path = |found: Option<PathBuf>| found.map(|path| path.display().to_string());
        let cover = || vec![beside(AssetKind::CoverFront)];
        assert_eq!(
            path(cover_by_title("A Game", None, cover, || vec![thumbnail()])).as_deref(),
            Some("beside.png")
        );
        // A screenshot is no cover.
        let screenshot = || vec![beside(AssetKind::Screenshot)];
        assert_eq!(
            path(cover_by_title("A Game", None, screenshot, || vec![
                thumbnail()
            ]))
            .as_deref(),
            Some("thumbnail.png")
        );
        assert_eq!(cover_by_title("A Game", None, Vec::new, Vec::new), None);
    }

    #[test]
    fn the_copy_that_stayed_shows_the_quarantined_copys_picture_only_without_its_own() {
        // 2 and 3 are in quarantine for 1, and 5 for 4, which has its own.
        let stands_for = HashMap::from([(2, 1), (3, 1), (5, 4)]);
        let mut covers = HashMap::from([(2, "two"), (3, "three"), (4, "four"), (5, "five")]);
        lend_to_the_copy_that_stayed(&stands_for, &mut covers);
        assert_eq!(covers.get(&1), Some(&"two"));
        assert_eq!(covers.get(&4), Some(&"four"));
        // Put back: nothing is lent.
        let mut covers = HashMap::from([(2, "two")]);
        lend_to_the_copy_that_stayed(&HashMap::new(), &mut covers);
        assert_eq!(covers.get(&1), None);
    }

    #[test]
    fn a_quarantined_copys_picture_goes_before_one_beside_the_copy_that_stayed() {
        // 2 is in quarantine for 1. Both 1 and 3 have a picture beside them.
        let stands_for = HashMap::from([(2, 1)]);
        let mut covers = HashMap::from([(2, "shown until now")]);
        let beside = HashMap::from([(1, "beside one"), (3, "beside three")]);
        assert_eq!(lend_then_fill(&stands_for, &mut covers, beside), [1]);
        assert_eq!(covers.get(&1), Some(&"shown until now"));
        assert_eq!(covers.get(&3), Some(&"beside three"));
    }

    fn key(sha: &str, size: u64) -> Option<(String, u64)> {
        Some((sha.repeat(40)[..40].to_string(), size))
    }

    /// The shapes of "007 - NightFire (NA)" on GBA: the loose file and the same ROM inside a
    /// mounted collection (same exact match), a stale old-path record, and a ZIP pack of a
    /// different file. Fixture data only.
    #[test]
    fn a_record_without_a_cover_borrows_one_from_the_same_file_and_only_from_it() {
        let mut covers = HashMap::new();
        covers.insert(10, Source::Local("loose.png".into()));
        covers.insert(40, Source::Local("other-game.png".into()));
        let records = vec![
            (10, key("a", 8_388_608)),
            (20, key("a", 8_388_608)),
            (30, key("b", 8_388_608)),
            (40, key("c", 8_388_608)),
            (50, None),
        ];
        let shared = share_covers_between_identical_files(records.into_iter(), &mut covers);
        assert_eq!(shared, 1);
        assert!(matches!(covers.get(&20), Some(Source::Local(p)) if p.ends_with("loose.png")));
        assert!(!covers.contains_key(&30), "a different file never borrows");
        assert!(!covers.contains_key(&50), "no proof, no sharing");
        assert!(matches!(covers.get(&40), Some(Source::Local(p)) if p.ends_with("other-game.png")));
    }

    #[test]
    fn an_existing_cover_is_never_replaced() {
        let mut covers = HashMap::new();
        covers.insert(1, Source::Local("one.png".into()));
        covers.insert(2, Source::Local("two.png".into()));
        let records = vec![(1, key("d", 4)), (2, key("d", 4))];
        assert_eq!(
            share_covers_between_identical_files(records.into_iter(), &mut covers),
            0
        );
        assert!(matches!(covers.get(&2), Some(Source::Local(p)) if p.ends_with("two.png")));
    }

    #[test]
    fn only_an_exact_forty_digit_sha1_with_a_size_is_a_key() {
        use archivefs_core::dat::library_identity_summary::LibraryItemHashes;
        let good = LibraryItemHashes {
            size_bytes: Some(8),
            sha1: Some("F4363923181B71448DDD6E28AC72D30B3ECFC019".into()),
            ..Default::default()
        };
        assert_eq!(
            exact_file_key(Some(&good)),
            Some(("f4363923181b71448ddd6e28ac72d30b3ecfc019".to_string(), 8))
        );
        let no_size = LibraryItemHashes {
            sha1: good.sha1.clone(),
            ..Default::default()
        };
        assert_eq!(exact_file_key(Some(&no_size)), None);
        let short = LibraryItemHashes {
            size_bytes: Some(8),
            sha1: Some("abc".into()),
            ..Default::default()
        };
        assert_eq!(exact_file_key(Some(&short)), None);
        assert_eq!(exact_file_key(None), None);
    }

    #[test]
    fn a_folder_beside_the_game_never_replaces_a_picture() {
        use archivefs_core::metadata_aggregation::AssetKind;
        use archivefs_core::metadata_engine::beside_games::BesidePicture;
        let picture = |kind, path: &str| BesidePicture {
            kind,
            path: path.into(),
            detail: String::new(),
        };
        let mut candidates = Vec::new();
        let shown = picture(AssetKind::CoverFront, "/shown/cover.png");
        add_beside(vec![shown], &mut candidates);
        let found = vec![
            picture(AssetKind::CoverFront, "/beside/cover.png"),
            picture(AssetKind::Screenshot, "/beside/screenshot.png"),
        ];
        add_beside(found, &mut candidates);
        let paths: Vec<_> = candidates.iter().map(|(one, _)| one.path.clone()).collect();
        assert_eq!(
            paths,
            ["/shown/cover.png", "/beside/screenshot.png"].map(PathBuf::from)
        );
    }

    #[test]
    fn a_cover_matched_by_name_says_so_and_others_do_not() {
        let mut index = MediaIndex::default();
        index
            .covers
            .insert(1, Source::Local("/media/one.png".into()));
        index
            .covers
            .insert(2, Source::Local("/media/two.png".into()));
        index.by_name.insert(2);
        // 1 and 5 have one named with their title: shown for 5 only.
        for game in [1, 5] {
            index
                .titled
                .insert(game, Source::Local("/titled/picture.png".into()));
        }
        let mut late = Late::default();
        for game in [1, 3] {
            late.covers
                .insert(game, Source::Local("/beside/picture.png".into()));
        }
        assert!(index.late.set(late).is_ok());
        // 1 has its own cover, so the later one is not the one shown.
        assert_eq!(
            [1, 2, 3, 4, 5].map(|game| index.cover_by_name(game)),
            [false, true, true, false, true]
        );
        let shown = |game| match index.source(game, Kind::Cover) {
            Some(Source::Local(path)) => path.display().to_string(),
            _ => "none".into(),
        };
        assert_eq!(shown(1), "/media/one.png");
        assert_eq!(shown(5), "/titled/picture.png");
    }
}
