//! One rule for "is this saved DAT match still current", shared by Blue's
//! library load and by every non-GUI reader (CLI, background reports).
//!
//! Moved, unchanged, out of `archivefs-gui`'s `database_load`: for each saved
//! `library_dat_identities` row of an archive it checks the outer file
//! against the audit's proof, uses the configured source's current revision,
//! marks a changed or missing file `Stale`, and applies the configured
//! catalogue's own saved-identity check. Read-only: it reads the database
//! and stats the file, and writes nothing.

use std::collections::HashMap;
use std::path::Path;

use super::configured_catalogues::ConfiguredCatalogue;
use super::library_identity_summary::{
    DatProvenanceFreshness, DiscFileState, LibraryDatIdentitySummary, LibraryItemHashes,
    PersistedLibraryDatIdentity,
};
use crate::database::Database;

/// One saved DAT row of an archive, judged against the file and source now.
#[derive(Debug, Clone)]
pub struct CurrentDatIdentity {
    /// The saved row as stored.
    pub persisted: PersistedLibraryDatIdentity,
    /// How the outer file compares with the one the audit hashed.
    pub file_state: DiscFileState,
    /// Whether the row's source is configured now.
    pub source_configured: bool,
    /// The row's summary with freshness decided, or `None` when the database
    /// has no summary for it.
    pub summary: Option<LibraryDatIdentitySummary>,
}

/// Every saved DAT row of one archive, with its freshness decided by the one
/// shared rule. `absolute_path` is the archive's path now.
pub fn current_dat_identities(
    database: &Database,
    archive_id: i64,
    absolute_path: &Path,
    configured_sources: &HashMap<String, ConfiguredCatalogue>,
) -> crate::Result<Vec<CurrentDatIdentity>> {
    let mut out = Vec::new();
    let revision_of = |persisted: &PersistedLibraryDatIdentity| {
        configured_sources
            .get(&persisted.source.source_id)
            .map(|source| source.revision.clone())
    };
    let rows = database.library_dat_identities_and_summaries(archive_id, &|persisted| {
        let unchanged = persisted.file_state_for_path(absolute_path) == DiscFileState::Unchanged;
        let revision = revision_of(persisted);
        (
            unchanged.then(|| persisted.audited_hashes.clone()),
            revision.clone().flatten(),
            revision.is_some(),
        )
    })?;
    for (persisted, mut summary) in rows {
        let file_state = persisted.file_state_for_path(absolute_path);
        let configured_source = configured_sources.get(&persisted.source.source_id);
        if let Some(summary) = summary.as_mut() {
            if matches!(
                file_state,
                DiscFileState::Changed(_) | DiscFileState::Missing(_)
            ) {
                summary.provenance_freshness = DatProvenanceFreshness::Stale;
            }
            if let Some(source) = configured_source {
                source.check_saved_identity(summary);
            }
        }
        out.push(CurrentDatIdentity {
            persisted,
            file_state,
            source_configured: configured_source.is_some(),
            summary,
        });
    }
    Ok(out)
}

/// How sure a catalogue name is for one library item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateNameStatus {
    /// The file is proven unchanged since the audit that matched it: the name
    /// can be applied.
    Applicable,
    /// The game was verified, but this storage (network, FUSE, ratarmount)
    /// cannot prove the file is unchanged. The name is a suggestion that
    /// needs [`recheck_candidate_content`] before a rename is applied.
    /// Shown, but not applicable until the recheck has passed.
    RecheckRequired,
    /// An outside suggestion (Hasheous): shown for the person to choose,
    /// never applied automatically and never a verified catalogue identity.
    SuggestionOnly,
}

/// Where a candidate name comes from, so the preview can label it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CandidateSource {
    /// A catalogue the game was verified against.
    Catalogue,
    /// Hasheous, an online service: a suggestion only.
    Hasheous,
}

/// One catalogue's name for a library item, for Rename (and any other
/// catalogue consumer) to offer as a candidate. Only a verified single match
/// from a still-configured catalogue ever becomes one, and a file known to
/// have changed or gone never does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CandidateName {
    /// The new name without its extension, as
    /// [`crate::database::DatName::stem`].
    pub name: String,
    /// The catalogue that said so, as the person knows it.
    pub source_label: String,
    /// Who publishes that catalogue, when known (No-Intro, TOSEC, ...).
    pub provider: Option<super::model::DatEcosystem>,
    pub status: CandidateNameStatus,
    pub source: CandidateSource,
    /// The hashes the audit compared: what a recheck must find again.
    pub audited: LibraryItemHashes,
    /// For a loose disc (CUE/GDI): every file of the disc with the hashes the
    /// audit found, sheet first. A recheck reads every one of them.
    pub disc_tracks: Vec<DiscTrack>,
}

/// One file of a verified loose disc and what the audit found in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscTrack {
    pub path: std::path::PathBuf,
    pub audited: LibraryItemHashes,
}

impl CandidateName {
    /// A Hasheous suggestion as a preview row: labelled with its source,
    /// shown for the person to choose, never applicable on its own and never
    /// a verified identity. Carries no audit hashes, so there is nothing to
    /// recheck against.
    pub fn hasheous_suggestion(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            source_label: "Hasheous".to_string(),
            provider: None,
            status: CandidateNameStatus::SuggestionOnly,
            source: CandidateSource::Hasheous,
            audited: LibraryItemHashes {
                size_bytes: None,
                crc32: None,
                md5: None,
                sha1: None,
                sha256: None,
            },
            disc_tracks: Vec::new(),
        }
    }
}

/// The catalogue names of many library items in one pass: `items` pairs each
/// archive id with its path now. An item with no verified match, a changed or
/// missing file, or a catalogue that moved on is simply absent: that is an
/// empty slot, never a guess. Several catalogues for one item give several
/// separate candidates, in a stable order. Read-only.
pub fn current_dat_names_for_items(
    database: &Database,
    items: &[(i64, std::path::PathBuf)],
    configured_sources: &HashMap<String, ConfiguredCatalogue>,
) -> crate::Result<HashMap<i64, Vec<CandidateName>>> {
    let mut out: HashMap<i64, Vec<CandidateName>> = HashMap::new();
    for (archive_id, path) in items {
        let mut names: Vec<CandidateName> = Vec::new();
        for identity in current_dat_identities(database, *archive_id, path, configured_sources)? {
            let Some(summary) = identity.summary.as_ref() else {
                continue;
            };
            if !identity.source_configured || !summary.is_verified() {
                continue;
            }
            // A MAME software list verifies the file, but its entries are
            // short codes, not file names: it offers no name to rename to.
            if crate::database::names_games_by_short_code(summary.source.ecosystem) {
                continue;
            }
            let freshness = match (&identity.file_state, summary.provenance_freshness) {
                (DiscFileState::Unchanged, DatProvenanceFreshness::Current) => {
                    CandidateNameStatus::Applicable
                }
                // The file's identity cannot be proven here (weak storage),
                // but nothing says it, or its catalogue, changed.
                (DiscFileState::IdentityUncertain(_), DatProvenanceFreshness::Unknown) => {
                    CandidateNameStatus::RecheckRequired
                }
                _ => continue,
            };
            let Some(name) = summary.canonical.canonical_dat_name.clone() else {
                continue;
            };
            // A loose disc is judged by its sheet and every track. A recheck
            // must read each of them, so a disc saved without per-file
            // hashes cannot be rechecked and is withheld on weak storage.
            let persisted = &identity.persisted;
            let whole = persisted.archive_member.is_some() || !persisted.disc_members.is_empty();
            let rom = persisted.canonical.canonical_rom_name.as_deref();
            let name = super::release_names::proposed_stem(
                name.trim(),
                rom,
                whole,
                persisted.hash_evidence.matched_algorithm.as_deref(),
            );
            let disc_tracks: Vec<DiscTrack> = persisted
                .disc_members
                .iter()
                .zip(&persisted.disc_member_hashes)
                .map(|(member, hashes)| DiscTrack {
                    path: member.path.clone(),
                    audited: hashes.clone(),
                })
                .collect();
            if freshness == CandidateNameStatus::RecheckRequired
                && disc_tracks.len() != persisted.disc_members.len()
            {
                continue;
            }
            let candidate = CandidateName {
                name,
                source_label: summary.source.source_name.clone(),
                provider: summary.source.ecosystem,
                status: freshness,
                source: CandidateSource::Catalogue,
                audited: persisted.audited_hashes.clone(),
                disc_tracks,
            };
            if !names.contains(&candidate) {
                names.push(candidate);
            }
        }
        if !names.is_empty() {
            names.sort_by(|a, b| {
                a.source_label
                    .cmp(&b.source_label)
                    .then_with(|| a.name.cmp(&b.name))
            });
            out.insert(*archive_id, names);
        }
    }
    Ok(out)
}

/// What reading the file again found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RecheckOutcome {
    /// The content is still what the catalogue matched: the suggestion stands.
    Matches,
    /// The content differs now: withdraw the suggestion, and say why.
    Differs(String),
    /// The file could not be read (gone, unavailable, not allowed): nothing
    /// is applied, and the reason is shown.
    Unreadable(String),
}

/// Reads the file again and compares it with the hashes the audit matched.
/// Rename calls this before applying a catalogue-based name to a
/// [`CandidateNameStatus::RecheckRequired`] candidate. Reads the file only.
pub fn recheck_candidate_content(
    path: &Path,
    candidate: &CandidateName,
    trusted: &crate::safe_read::TrustedRoots,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> RecheckOutcome {
    // A disc is its sheet and every track: each is read again, and one
    // changed file withdraws the name.
    if !candidate.disc_tracks.is_empty() {
        for track in &candidate.disc_tracks {
            match recheck_file(&track.path, &track.audited, candidate, trusted, cancel) {
                RecheckOutcome::Matches => {}
                other => return other,
            }
        }
        return RecheckOutcome::Matches;
    }
    // A disc sheet alone is not the disc. A candidate for a CUE/GDI that
    // carries no tracks (built without the audit's disc record) fails closed
    // instead of passing on the sheet's hash.
    let is_sheet = path
        .extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            extension.eq_ignore_ascii_case("cue") || extension.eq_ignore_ascii_case("gdi")
        });
    if is_sheet {
        return RecheckOutcome::Unreadable(
            "this disc's track files are not known here, so the sheet alone cannot vouch for it"
                .to_string(),
        );
    }
    recheck_file(path, &candidate.audited, candidate, trusted, cancel)
}

fn recheck_file(
    path: &Path,
    audited: &LibraryItemHashes,
    candidate: &CandidateName,
    trusted: &crate::safe_read::TrustedRoots,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> RecheckOutcome {
    let hashes = match crate::identity_source::hashing::hash_file(path, trusted, cancel) {
        Ok(hashes) => hashes,
        Err(refusal) => return RecheckOutcome::Unreadable(format!("{refusal:?}")),
    };
    let file = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let checks = [
        ("SHA-256", audited.sha256.as_deref(), None),
        ("SHA-1", audited.sha1.as_deref(), Some(hashes.sha1.as_str())),
        ("MD5", audited.md5.as_deref(), Some(hashes.md5.as_str())),
        (
            "CRC32",
            audited.crc32.as_deref(),
            Some(hashes.crc32.as_str()),
        ),
    ];
    let mut compared = false;
    for (label, saved, now) in checks {
        if let (Some(saved), Some(now)) = (saved, now) {
            compared = true;
            if !saved.trim().eq_ignore_ascii_case(now.trim()) {
                return RecheckOutcome::Differs(format!(
                    "the {label} of {file} is no longer the one {} matched, so the catalogue \
                     name is withdrawn",
                    candidate.source_label
                ));
            }
        }
    }
    if compared {
        RecheckOutcome::Matches
    } else {
        RecheckOutcome::Unreadable(format!(
            "no saved fingerprint can be compared with {file} now"
        ))
    }
}

#[cfg(test)]
mod candidate_name_tests {
    use super::*;
    use crate::Archive;
    use crate::dat::catalogue_selection::CatalogueRef;
    use crate::dat::library_identity_summary::{
        DatCanonicalIdentity, DatHashEvidenceSummary, DatSourceProvenance, DatVerificationState,
        DurableDatEntryRef, LibraryItemHashes,
    };
    use crate::dat::model::DatEcosystem;
    use crate::dat::sources::DatSourceKind;
    use crate::identity_source::hashing::FileFingerprint;

    const SHA1: &str = "a94a8fe5ccb19ba61c4c0873d391e987982fbbd3";

    /// Some CI hosts report no filesystem identity for temporary folders,
    /// which the freshness rule (correctly) treats as weak storage. The
    /// fixture says its folder is on an ordinary disk; the weak case has its
    /// own test.
    struct OrdinaryDisk;

    impl OrdinaryDisk {
        fn pretend(weak: bool) -> Self {
            use crate::recovery::prepared_media::{FILESYSTEM_OVERRIDE, Filesystem};
            FILESYSTEM_OVERRIDE.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move |_| {
                    Some(Filesystem {
                        device: 1,
                        // FUSE, network and ratarmount report no identity.
                        id: (!weak).then_some(42),
                    })
                }));
            });
            Self
        }
    }

    impl Drop for OrdinaryDisk {
        fn drop(&mut self) {
            crate::recovery::prepared_media::FILESYSTEM_OVERRIDE
                .with(|hook| *hook.borrow_mut() = None);
        }
    }

    struct Fixture {
        _disk: OrdinaryDisk,
        dir: tempfile::TempDir,
        database: Database,
        path: std::path::PathBuf,
        archive_id: i64,
    }

    /// A real file registered as a library item, with a verified single
    /// match saved for source `src` as the audit would have stored it.
    fn verified_item(source_name: &str) -> Fixture {
        verified_item_on(source_name, false)
    }

    fn verified_item_on(source_name: &str, weak_storage: bool) -> Fixture {
        verified_item_with(source_name, weak_storage, Disc::None)
    }

    /// How the fixture's saved row describes a loose disc.
    #[derive(Clone, Copy, PartialEq)]
    enum Disc {
        /// An ordinary single-file item.
        None,
        /// Sheet plus a track, each with the hashes the audit found.
        WithHashes,
        /// Sheet plus a track, saved before per-file hashes were kept.
        Legacy,
    }

    /// `loose_disc`: the saved row also records the disc's track files (a
    /// loose CUE/GDI), as the audit of such a disc does.
    fn verified_item_with(source_name: &str, weak_storage: bool, loose_disc: Disc) -> Fixture {
        verified_item_of_kind(source_name, weak_storage, loose_disc, DatEcosystem::NoIntro)
    }

    fn verified_item_of_kind(
        source_name: &str,
        weak_storage: bool,
        loose_disc: Disc,
        ecosystem: DatEcosystem,
    ) -> Fixture {
        let disk = OrdinaryDisk::pretend(weak_storage);
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().to_path_buf();
        let mut database = Database::open_or_create(root.join("library.sqlite3")).unwrap();
        let folder = database
            .register_source_folders(std::slice::from_ref(&root))
            .unwrap()[0]
            .id;
        let path = root.join("Game.zip");
        std::fs::write(&path, b"test").unwrap();
        let archive = Archive::from_path_in_root(&path, root.clone()).unwrap();
        let archive_id = database
            .upsert_archive(folder, &root, &archive)
            .unwrap()
            .archive_id;
        database
            .assign_platform(archive_id, Some("PSX"), "folder_alias")
            .unwrap();
        let persisted = PersistedLibraryDatIdentity {
            verification_state: DatVerificationState::VerifiedSingleMatch {
                algorithm: "SHA-1".into(),
            },
            source: DatSourceProvenance {
                source_id: "src".into(),
                source_name: source_name.into(),
                ecosystem: Some(ecosystem),
                variant: None,
                source_revision: Some("v1".into()),
                catalogue_sha256: Some("aa11".into()),
                author: None,
                configured_platform: Some("PSX".into()),
                catalogue_names: vec!["cat".into()],
                dat_path: "/dats/src.dat".into(),
            },
            canonical: DatCanonicalIdentity {
                canonical_dat_name: Some("Super Game (USA)".into()),
                canonical_rom_name: Some("Super Game (USA).rom".into()),
                region: None,
                revision: None,
            },
            hash_evidence: DatHashEvidenceSummary {
                matched_algorithm: Some("SHA-1".into()),
                matched_value: Some(SHA1.into()),
                available_algorithms: vec!["SHA-1".into()],
            },
            ambiguous_candidates: Vec::new(),
            candidate_provenance: Vec::new(),
            matched_entries: vec![DurableDatEntryRef {
                source_id: "src".into(),
                game_name: "Super Game (USA)".into(),
                rom_name: Some("Super Game (USA).rom".into()),
                checksums: vec![("SHA-1".into(), SHA1.into())],
            }],
            audited_hashes: LibraryItemHashes {
                // The audit records the size it hashed; the saved-file proof
                // compares it with the library row's size.
                size_bytes: Some(4),
                crc32: None,
                md5: None,
                sha1: Some(SHA1.into()),
                sha256: None,
            },
            audited_at: "2026-06-01T00:00:00Z".into(),
            completeness: crate::dat::library_identity_summary::DatAuditCompleteness::Exhaustive,
            archive_member: None,
            disc_members: if loose_disc == Disc::None {
                Vec::new()
            } else {
                std::fs::write(root.join("Game.bin"), b"track").unwrap();
                vec![
                    FileFingerprint::observe(&path).expect("fingerprint"),
                    FileFingerprint::observe(&root.join("Game.bin")).expect("fingerprint"),
                ]
            },
            disc_member_hashes: if loose_disc == Disc::WithHashes {
                let sha1 = |value: &str| LibraryItemHashes {
                    size_bytes: None,
                    crc32: None,
                    md5: None,
                    sha1: Some(value.into()),
                    sha256: None,
                };
                vec![sha1(SHA1), sha1("42aef171c1c0accaeee38c605d98ab5db51a13f5")]
            } else {
                Vec::new()
            },
            audit_file: Some(FileFingerprint::observe(&path).expect("fingerprint")),
            raw_disks_as_dim: false,
            saved_without_read_at: None,
            also_listed_as: Vec::new(),
            person_choice: None,
        };
        database
            .persist_library_dat_identity(archive_id, &persisted)
            .unwrap();
        Fixture {
            _disk: disk,
            dir,
            database,
            path,
            archive_id,
        }
    }

    fn configured(revision: &str) -> HashMap<String, ConfiguredCatalogue> {
        configured_with("aa11", revision)
    }

    fn configured_with(sha256: &str, revision: &str) -> HashMap<String, ConfiguredCatalogue> {
        HashMap::from([(
            "src".to_string(),
            ConfiguredCatalogue {
                reference: CatalogueRef::local("src"),
                source_id: "src".into(),
                display_name: "No-Intro: Sony - PlayStation".into(),
                path: "/dats/src.dat".into(),
                kind: DatSourceKind::File,
                sha256: Some(sha256.into()),
                revision: Some(revision.into()),
                needs_system: false,
                older_part: false,
                naming: Default::default(),
            },
        )])
    }

    fn names(fx: &Fixture, sources: &HashMap<String, ConfiguredCatalogue>) -> Vec<CandidateName> {
        current_dat_names_for_items(&fx.database, &[(fx.archive_id, fx.path.clone())], sources)
            .unwrap()
            .remove(&fx.archive_id)
            .unwrap_or_default()
    }

    /// A MAME software list verifies the game but offers no name to rename
    /// to (Rename by rule and Bulk Rename read these candidates); an arcade
    /// catalogue still does, and the saved match's title is not a short code.
    #[test]
    fn a_software_list_match_offers_no_candidate_name_and_an_arcade_one_does() {
        let list = verified_item_of_kind(
            "MAME gx4000",
            false,
            Disc::None,
            DatEcosystem::MAMESoftwareList,
        );
        assert!(names(&list, &configured("v1")).is_empty());
        let arcade =
            verified_item_of_kind("MAME arcade", false, Disc::None, DatEcosystem::MAMEArcade);
        assert_eq!(names(&arcade, &configured("v1")).len(), 1);
    }

    #[test]
    fn an_item_with_no_saved_match_has_no_candidate_name() {
        let dir = tempfile::tempdir().unwrap();
        let database = Database::open_or_create(dir.path().join("library.db")).unwrap();
        let names = current_dat_names_for_items(
            &database,
            &[(1, dir.path().join("Game.zip"))],
            &HashMap::new(),
        )
        .unwrap();
        // An empty slot, never a guess: Rename must work without it.
        assert!(names.is_empty());
    }

    #[test]
    fn an_unchanged_verified_game_returns_its_catalogue_name() {
        let fx = verified_item("Sony - PlayStation");
        let seen: Vec<String> =
            current_dat_identities(&fx.database, fx.archive_id, &fx.path, &configured("v1"))
                .unwrap()
                .iter()
                .map(|row| {
                    format!(
                        "persisted_sha={:?} summary_sha={:?} file_state={:?} configured={} freshness={:?} verified={:?}",
                        row.persisted.source.catalogue_sha256,
                        row.summary.as_ref().map(|s| s.source.catalogue_sha256.clone()),
                        row.file_state,
                        row.source_configured,
                        row.summary.as_ref().map(|s| s.provenance_freshness),
                        row.summary.as_ref().map(|s| s.is_verified()),
                    )
                })
                .collect();
        assert_eq!(
            names(&fx, &configured("v1")),
            vec![CandidateName {
                name: "Super Game (USA)".into(),
                source_label: "Sony - PlayStation".into(),
                provider: names(&fx, &configured("v1"))[0].provider,
                status: CandidateNameStatus::Applicable,
                source: CandidateSource::Catalogue,
                audited: names(&fx, &configured("v1"))
                    .first()
                    .map(|n| n.audited.clone())
                    .unwrap_or_else(|| panic!("no name returned: {seen:?}")),
                disc_tracks: Vec::new(),
            }],
            "{seen:?}"
        );
        let _ = &fx.dir;
    }

    #[test]
    fn a_changed_file_never_returns_a_stale_name() {
        let fx = verified_item("Sony - PlayStation");
        assert_eq!(names(&fx, &configured("v1")).len(), 1);
        // The file is replaced after the audit: the saved name describes a
        // file that is gone, so it is not offered.
        std::fs::write(&fx.path, b"a different, longer file").unwrap();
        assert!(names(&fx, &configured("v1")).is_empty());
        // Missing is the same.
        std::fs::remove_file(&fx.path).unwrap();
        assert!(names(&fx, &configured("v1")).is_empty());
    }

    #[test]
    fn a_hasheous_suggestion_is_labelled_and_never_applicable() {
        let row = CandidateName::hasheous_suggestion("Some Game (USA)");
        assert_eq!(row.source_label, "Hasheous");
        assert_eq!(row.source, CandidateSource::Hasheous);
        assert_eq!(row.status, CandidateNameStatus::SuggestionOnly);
    }

    #[test]
    fn remote_storage_gets_the_name_labelled_recheck_required() {
        let fx = verified_item_on("Sony - PlayStation", true);
        let found = names(&fx, &configured("v1"));
        assert_eq!(
            found.len(),
            1,
            "a verified game is not hidden on weak storage"
        );
        assert_eq!(found[0].name, "Super Game (USA)");
        assert_eq!(found[0].status, CandidateNameStatus::RecheckRequired);
        // A changed catalogue still withdraws it, even on weak storage.
        assert!(names(&fx, &configured_with("bb22", "v1")).is_empty());
        assert!(names(&fx, &configured("v2")).is_empty());
        assert!(names(&fx, &HashMap::new()).is_empty());
    }

    #[test]
    fn a_loose_disc_saved_without_per_file_hashes_is_withheld_on_remote_storage() {
        let fx = verified_item_with("Sony - PlayStation", true, Disc::Legacy);
        assert!(
            names(&fx, &configured("v1")).is_empty(),
            "a disc that cannot be rechecked file by file must not be offered"
        );
        // On storage that can prove the files unchanged the disc is unaffected.
        let local = verified_item_with("Sony - PlayStation", false, Disc::Legacy);
        assert_eq!(names(&local, &configured("v1")).len(), 1);
    }

    #[test]
    fn a_remote_loose_disc_is_rechecked_track_by_track() {
        use crate::safe_read::TrustedRoots;
        let fx = verified_item_with("Sony - PlayStation", true, Disc::WithHashes);
        let seen: Vec<_> =
            current_dat_identities(&fx.database, fx.archive_id, &fx.path, &configured("v1"))
                .unwrap()
                .iter()
                .map(|i| {
                    (
                        format!("{:?}", i.file_state),
                        i.summary
                            .as_ref()
                            .map(|s| (format!("{:?}", s.provenance_freshness), s.is_verified())),
                        i.source_configured,
                    )
                })
                .collect();
        let candidate = names(&fx, &configured("v1"))
            .into_iter()
            .next()
            .unwrap_or_else(|| panic!("no candidate: {seen:?}"));
        assert_eq!(candidate.status, CandidateNameStatus::RecheckRequired);
        assert_eq!(candidate.disc_tracks.len(), 2, "sheet and track");
        let trusted = TrustedRoots::from_paths([fx.dir.path()]);
        assert_eq!(
            recheck_candidate_content(&fx.path, &candidate, &trusted, None),
            RecheckOutcome::Matches
        );
        // The sheet is untouched; only a track changes. The old sheet-only
        // recheck passed this.
        std::fs::write(fx.dir.path().join("Game.bin"), b"damaged").unwrap();
        match recheck_candidate_content(&fx.path, &candidate, &trusted, None) {
            RecheckOutcome::Differs(why) => {
                assert!(why.contains("Game.bin"), "{why}");
                assert!(why.contains("withdrawn"), "{why}");
            }
            other => panic!("a changed track must withdraw the name, got {other:?}"),
        }
        // A missing track is not a pass either.
        std::fs::remove_file(fx.dir.path().join("Game.bin")).unwrap();
        assert!(matches!(
            recheck_candidate_content(&fx.path, &candidate, &trusted, None),
            RecheckOutcome::Unreadable(_)
        ));
    }

    #[test]
    fn a_disc_sheet_candidate_without_its_tracks_fails_closed() {
        use crate::safe_read::TrustedRoots;
        let fx = verified_item_on("Sony - PlayStation", true);
        let mut candidate = names(&fx, &configured("v1")).remove(0);
        candidate.disc_tracks.clear();
        let sheet = fx.dir.path().join("Game.cue");
        std::fs::write(&sheet, b"FILE \"Game.bin\" BINARY").unwrap();
        let trusted = TrustedRoots::from_paths([fx.dir.path()]);
        assert!(matches!(
            recheck_candidate_content(&sheet, &candidate, &trusted, None),
            RecheckOutcome::Unreadable(_)
        ));
    }

    #[test]
    fn a_recheck_keeps_a_matching_file_and_withdraws_a_changed_one() {
        use crate::safe_read::TrustedRoots;
        let fx = verified_item_on("Sony - PlayStation", true);
        let candidate = names(&fx, &configured("v1")).remove(0);
        let trusted = TrustedRoots::from_paths([fx.dir.path()]);
        assert_eq!(
            recheck_candidate_content(&fx.path, &candidate, &trusted, None),
            RecheckOutcome::Matches
        );
        std::fs::write(&fx.path, b"other").unwrap();
        match recheck_candidate_content(&fx.path, &candidate, &trusted, None) {
            RecheckOutcome::Differs(why) => {
                assert!(why.contains("withdrawn"), "{why}");
                assert!(why.contains("Sony - PlayStation"), "{why}");
            }
            other => panic!("expected the name to be withdrawn, got {other:?}"),
        }
        std::fs::remove_file(&fx.path).unwrap();
        assert!(matches!(
            recheck_candidate_content(&fx.path, &candidate, &trusted, None),
            RecheckOutcome::Unreadable(_)
        ));
    }

    #[test]
    fn a_catalogue_that_is_no_longer_configured_gives_no_name() {
        let fx = verified_item("Sony - PlayStation");
        assert!(names(&fx, &HashMap::new()).is_empty());
    }

    #[test]
    fn a_catalogue_whose_content_changed_gives_no_name() {
        let fx = verified_item("Sony - PlayStation");
        assert!(
            names(&fx, &configured_with("bb22", "v1")).is_empty(),
            "the catalogue file is not the one that matched"
        );
    }

    #[test]
    fn a_newer_catalogue_revision_makes_the_saved_name_stale() {
        let fx = verified_item("Sony - PlayStation");
        assert!(
            names(&fx, &configured("v2")).is_empty(),
            "the catalogue moved on since the audit: not current"
        );
    }
}
