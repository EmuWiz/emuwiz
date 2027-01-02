//! What EmuWiz knows about a game, and how strong a provider match is.
//!
//! A provider answer is only as good as the question that produced it. A
//! lookup by hash, by serial, or by a provider id that itself came from a
//! hash lookup names one game. A lookup by title names whatever the provider
//! thinks is closest. The first kind is accepted; the second is kept as a
//! suggestion for the user to confirm, unless the title is the verified
//! catalogue name and the platform agrees.

use std::path::Path;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// A stable, file-name-safe key for one game's stored metadata.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct GameKey(String);

impl GameKey {
    /// Keyed by content: the same game keeps its metadata when it is renamed
    /// or moved.
    pub fn from_sha1(sha1_hex: &str) -> Option<Self> {
        let value = sha1_hex.trim().to_ascii_lowercase();
        (value.len() == 40 && value.bytes().all(|byte| byte.is_ascii_hexdigit()))
            .then(|| Self(format!("sha1-{value}")))
    }

    /// Keyed by location, for a game whose content hash is not known.
    pub fn from_path(path: &Path) -> Self {
        let mut digest = Sha256::new();
        digest.update(path.as_os_str().as_encoded_bytes());
        let hex: String = digest
            .finalize()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Self(format!("path-{}", &hex[..40]))
    }

    pub fn is_by_path(&self) -> bool {
        self.0.starts_with("path-")
    }

    /// The key of this place for a game that came after `left` others whose
    /// records stay under the keys before it. The same key for none.
    pub fn after(&self, left: u32) -> Self {
        if left == 0 {
            return self.clone();
        }
        Self::from_path(Path::new(&format!("{}\n{left}", self.0)))
    }

    pub fn parse(value: &str) -> Option<Self> {
        let (kind, hex) = value.split_once('-')?;
        (matches!(kind, "sha1" | "path")
            && hex.len() == 40
            && hex
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)))
        .then(|| Self(value.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A name established by a catalogue (DAT) match on the file's content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedName {
    /// The catalogue's game name, e.g. `Super Mario World (USA)`.
    pub name: String,
    /// The catalogue family, e.g. `No-Intro`.
    pub source: String,
}

/// Everything a provider may be asked with. Paths never leave this machine:
/// only hashes, the serial, the platform and names are sent to a provider,
/// and an unverified name (the file name) only when
/// [`GameEvidence::send_unverified_name`] says so.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameEvidence {
    pub key: GameKey,
    /// Canonical EmuWiz platform id, e.g. `SNES`.
    pub platform: Option<String>,
    /// The system the game was made for, where a verified match says it is
    /// another than `platform`: a PlayStation package converted or released
    /// again for the one it is played on. Providers list the game there.
    pub made_for: Option<String>,
    pub verified: Option<VerifiedName>,
    /// A title that is not verified (file name, local catalogue). Used
    /// locally to compare with a provider's answer; sent to a provider only
    /// with [`Self::send_unverified_name`].
    pub title_hint: Option<String>,
    /// Whether [`Self::title_hint`] may be sent to a provider as a search
    /// term or as part of a picture address. Off unless the caller turns it
    /// on for this game: a file name can say more about a private library
    /// than a catalogue name does.
    pub send_unverified_name: bool,
    pub crc32: Option<String>,
    pub md5: Option<String>,
    pub sha1: Option<String>,
    pub serial: Option<String>,
    /// Where the file is on this machine. Read only by providers that
    /// answer from a local cache (RomM); never sent anywhere.
    pub local_path: Option<std::path::PathBuf>,
}

impl GameEvidence {
    pub fn new(key: GameKey) -> Self {
        Self {
            key,
            platform: None,
            made_for: None,
            verified: None,
            title_hint: None,
            send_unverified_name: false,
            crc32: None,
            md5: None,
            sha1: None,
            serial: None,
            local_path: None,
        }
    }

    /// The system a provider is asked about: the one the game was made for.
    pub fn lookup_platform(&self) -> Option<&str> {
        self.made_for.as_deref().or(self.platform.as_deref())
    }

    pub fn has_hash(&self) -> bool {
        self.crc32.is_some() || self.md5.is_some() || self.sha1.is_some()
    }

    /// The unverified name, when it may be sent to a provider.
    pub fn sendable_hint(&self) -> Option<&str> {
        self.title_hint
            .as_deref()
            .filter(|_| self.send_unverified_name)
    }

    /// The name to search a provider with: the verified name without its
    /// catalogue tags. The unverified hint is used only when
    /// [`Self::send_unverified_name`] is on.
    pub fn search_title(&self) -> Option<String> {
        self.verified
            .as_ref()
            .map(|verified| strip_catalogue_tags(&verified.name))
            .or_else(|| self.sendable_hint().map(strip_catalogue_tags))
            .filter(|title| !title.is_empty())
    }
}

/// Builds the engine's evidence for a catalogued game from the shared
/// identity view ([`crate::game_identity_view::GameIdentityView`]): the one
/// place that decides what is verified. Nothing is inferred here.
///
/// - The verified name is the first current DAT match's catalogue name.
/// - Hashes are offered only when they describe the game's content (the
///   whole file or an archive member). The hashes of a compressed container
///   are that file's own and would never match a provider's catalogue.
/// - The key is the content SHA-1 when known, so metadata follows the game
///   through a rename or move; otherwise the path.
pub fn evidence_from_view(
    archive: &crate::database::PersistedArchive,
    view: &crate::game_identity_view::GameIdentityView,
) -> GameEvidence {
    use crate::game_identity_view::{LookupScope, RELEASE_SERIAL_KINDS};

    let content_hashes = view
        .lookup_hashes()
        .filter(|hashes| !matches!(hashes.scope, LookupScope::ContainerFile));
    let hash = |algorithm: &str| {
        content_hashes
            .and_then(|hashes| hashes.value(algorithm))
            .map(str::to_ascii_lowercase)
    };
    let sha1 = hash("SHA-1");
    let key = sha1
        .as_deref()
        .and_then(GameKey::from_sha1)
        .unwrap_or_else(|| GameKey::from_path(&archive.absolute_path));
    let serials = view.verified_values(RELEASE_SERIAL_KINDS);
    let named: Vec<(&str, &crate::game_identity_view::ViewDatMatch)> = view
        .dat_matches
        .iter()
        .filter_map(|matched| {
            let name = matched.canonical_name.as_deref()?.trim();
            (!name.is_empty()).then_some((name, matched))
        })
        .collect();
    // Providers know a game without the release number that some catalogues
    // put in front of its name.
    let names: Vec<&str> = named.iter().map(|(name, _)| *name).collect();
    let plain = crate::dat::release_names::plain_name(&names).unwrap_or(0);
    let named = named.get(plain);
    let platform = archive
        .platform
        .clone()
        .filter(|platform| !platform.is_empty());
    GameEvidence {
        key,
        made_for: named.and_then(|(_, matched)| {
            crate::dat::catalogue_recognition::package_made_for(
                platform.as_deref(),
                matched.lists.iter().map(String::as_str),
            )
            .map(str::to_string)
        }),
        platform,
        verified: named.map(|(name, matched)| VerifiedName {
            name: name.to_string(),
            source: matched.source_id.clone(),
        }),
        title_hint: archive
            .absolute_path
            .file_stem()
            .map(|stem| stem.to_string_lossy().into_owned())
            .filter(|stem| !stem.is_empty()),
        send_unverified_name: false,
        crc32: hash("CRC32"),
        md5: hash("MD5"),
        sha1,
        // One serial names one release; two different ones name none.
        serial: (serials.len() == 1).then(|| serials[0].clone()),
        local_path: Some(archive.absolute_path.clone()),
    }
}

/// Both keys a game's record may be stored under, strongest first: readers
/// that do not have the identity view at hand try each.
pub fn candidate_keys(sha1: Option<&str>, path: &Path) -> Vec<GameKey> {
    sha1.and_then(GameKey::from_sha1)
        .into_iter()
        .chain(std::iter::once(GameKey::from_path(path)))
        .collect()
}

/// How a provider record was tied to the game.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchBasis {
    /// The provider answered a lookup by content hash.
    Hash,
    /// The provider answered a lookup by the game's serial.
    Serial,
    /// The provider was asked by its own game id, and that id came from a
    /// hash lookup.
    ProviderIdFromHash,
    /// The provider is keyed by the exact catalogue name on this platform.
    VerifiedNamePlatform,
    /// A record in a library the user runs (RomM), linked to this file.
    LinkedLibraryRecord,
    /// A title search restricted to the platform.
    TitlePlatform,
    /// A title search the provider could not restrict to a platform.
    TitleOnly,
}

impl MatchBasis {
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hash => "file hash",
            Self::Serial => "serial",
            Self::ProviderIdFromHash => "provider id from a hash lookup",
            Self::VerifiedNamePlatform => "verified catalogue name and platform",
            Self::LinkedLibraryRecord => "linked library record",
            Self::TitlePlatform => "title and platform search",
            Self::TitleOnly => "title search",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchDecision {
    /// Use the provider's descriptive fields and artwork.
    Accepted,
    /// Keep for review; nothing is shown as fact until the user confirms.
    Suggestion { reason: String },
    /// Do not keep.
    Rejected { reason: String },
}

/// What the provider says the record is.
#[derive(Debug, Clone, Copy)]
pub struct CandidateIdentity<'a> {
    pub title: Option<&'a str>,
    /// Canonical EmuWiz platform id when the provider's platform is known.
    pub platform: Option<&'a str>,
    pub basis: MatchBasis,
}

/// Decides how far one provider candidate is trusted for this game.
pub fn decide(evidence: &GameEvidence, candidate: &CandidateIdentity<'_>) -> MatchDecision {
    if let (Some(ours), Some(theirs)) = (evidence.platform.as_deref(), candidate.platform)
        && !same_platform(ours, theirs)
        && !evidence
            .made_for
            .as_deref()
            .is_some_and(|made_for| same_platform(made_for, theirs))
    {
        return MatchDecision::Rejected {
            reason: format!("the provider record is for {theirs}, this game is {ours}"),
        };
    }
    match candidate.basis {
        MatchBasis::Hash
        | MatchBasis::Serial
        | MatchBasis::ProviderIdFromHash
        | MatchBasis::LinkedLibraryRecord => MatchDecision::Accepted,
        MatchBasis::VerifiedNamePlatform => {
            if evidence.verified.is_some() && evidence.platform.is_some() {
                MatchDecision::Accepted
            } else {
                MatchDecision::Suggestion {
                    reason: HELD_FILE_NAME.to_string(),
                }
            }
        }
        MatchBasis::TitlePlatform => {
            let Some(theirs) = candidate.title.map(title_key).filter(|key| !key.is_empty()) else {
                return MatchDecision::Suggestion {
                    reason: "the provider record has no title to compare".to_string(),
                };
            };
            let verified = evidence
                .verified
                .as_ref()
                .map(|verified| title_key(&verified.name));
            let hint = evidence.title_hint.as_deref().map(title_key);
            if verified.as_deref() == Some(theirs.as_str())
                && candidate.platform.is_some()
                && evidence.platform.is_some()
            {
                MatchDecision::Accepted
            } else if verified.as_deref() == Some(theirs.as_str())
                || hint.as_deref() == Some(theirs.as_str())
            {
                MatchDecision::Suggestion {
                    reason: if evidence.verified.is_some() {
                        "same title, but the provider did not confirm the platform".to_string()
                    } else {
                        "same title; the game is not verified against a catalogue".to_string()
                    },
                }
            } else {
                MatchDecision::Suggestion {
                    reason: "the provider's closest title is different".to_string(),
                }
            }
        }
        MatchBasis::TitleOnly => MatchDecision::Suggestion {
            reason: HELD_TITLE_ONLY.to_string(),
        },
    }
}

/// Why a match found by title alone is held.
pub const HELD_TITLE_ONLY: &str = "found by title only; it is not clear which game this is";

/// Suggestion reasons written before an exact, single title match was used
/// by itself. A record held for one of these is asked about once more; the
/// reasons written now are different, so it is not asked about again.
pub const HELD_BEFORE_AUTOMATIC: [&str; 2] = [
    "same title, but the game is not verified against a catalogue",
    "found by title only; the provider cannot tell platforms apart",
];

/// Why a libretro picture name built from an unverified file name was held.
/// It is asked about again once that name may be used: the game is verified,
/// or the person asked for the search by file name.
pub const HELD_FILE_NAME: &str =
    "matched by file name; the game is not verified against a catalogue";

/// Whether `title` is this game's own title, by [`title_key`]: its verified
/// name or, without one, its local title.
pub fn same_title(evidence: &GameEvidence, title: &str) -> bool {
    let theirs = title_key(title);
    !theirs.is_empty()
        && (evidence
            .verified
            .as_ref()
            .is_some_and(|verified| title_key(&verified.name) == theirs)
            || evidence.title_hint.as_deref().map(title_key) == Some(theirs))
}

fn same_platform(left: &str, right: &str) -> bool {
    left == right || crate::platform::equivalent_platform_ids(left).contains(&right)
}

/// `Super Mario World (USA) (Rev 1) [!]` -> `Super Mario World`.
pub fn strip_catalogue_tags(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut depth = 0usize;
    for character in name.chars() {
        match character {
            '(' | '[' => depth += 1,
            ')' | ']' => depth = depth.saturating_sub(1),
            _ if depth == 0 => out.push(character),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// A comparison key for titles: catalogue tags removed, a trailing
/// `, The`/`, A`/`, An` moved to the front, `&` read as `and`, then letters
/// and digits only, lower-cased. Two titles with the same key are the same
/// title for matching; nothing else is.
pub fn title_key(title: &str) -> String {
    let stripped = strip_catalogue_tags(title);
    let mut reordered = stripped.clone();
    for article in ["The", "A", "An"] {
        let needle = format!(", {article}");
        if let Some(position) = stripped.find(&needle) {
            let after = &stripped[position + needle.len()..];
            // `Legend of Zelda, The - A Link to the Past` keeps its subtitle.
            if after.is_empty() || after.starts_with(' ') {
                reordered = format!("{article} {}{after}", &stripped[..position]);
                break;
            }
        }
    }
    reordered
        .replace('&', " and ")
        .chars()
        .filter(|character| character.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn evidence(
        verified: Option<&str>,
        hint: Option<&str>,
        platform: Option<&str>,
    ) -> GameEvidence {
        let mut evidence = GameEvidence::new(GameKey::from_path(Path::new("/games/a.sfc")));
        evidence.verified = verified.map(|name| VerifiedName {
            name: name.to_string(),
            source: "No-Intro".to_string(),
        });
        evidence.title_hint = hint.map(str::to_string);
        evidence.platform = platform.map(str::to_string);
        evidence
    }

    fn candidate<'a>(
        title: Option<&'a str>,
        platform: Option<&'a str>,
        basis: MatchBasis,
    ) -> CandidateIdentity<'a> {
        CandidateIdentity {
            title,
            platform,
            basis,
        }
    }

    #[test]
    fn a_package_is_looked_up_on_the_system_its_game_was_made_for() {
        let mut archive = crate::database::PersistedArchive {
            id: 7,
            source_folder_id: 1,
            relative_path: "a.pkg".into(),
            absolute_path: "/library/a.pkg".into(),
            archive_kind: "file".to_string(),
            display_name: "a".to_string(),
            normalized_name: "a".to_string(),
            size_bytes: Some(1),
            modified_time_unix_seconds: None,
            platform: Some("PS3".into()),
            platform_source: None,
            last_known_health: "ok".to_string(),
            last_seen_at: String::new(),
            last_verified_missing_at: None,
            identity_report: None,
        };
        let mut view = crate::game_identity_view::GameIdentityView::default();
        view.dat_matches = vec![crate::game_identity_view::ViewDatMatch {
            source_id: "1".into(),
            canonical_name: Some("Fighter, The (Europe)".into()),
            rom_name: None,
            region: None,
            revision: None,
            matched_hash: None,
            lists: vec!["Sony - PlayStation Portable (PSN) (Encrypted)".into()],
        }];
        let candidate = |platform| CandidateIdentity {
            title: Some("The Fighter"),
            platform: Some(platform),
            basis: MatchBasis::TitlePlatform,
        };
        let refused = |evidence: &GameEvidence, platform| {
            matches!(
                decide(evidence, &candidate(platform)),
                MatchDecision::Rejected { .. }
            )
        };
        let evidence = evidence_from_view(&archive, &view);
        assert_eq!(evidence.platform.as_deref(), Some("PS3"), "played there");
        assert_eq!(evidence.lookup_platform(), Some("PSP"));
        assert!(!refused(&evidence, "PSP"));
        assert!(!refused(&evidence, "PS3"));
        assert!(refused(&evidence, "PS4"));
        // Kept under its own system, or matched in an ordinary list: as ever.
        archive.platform = Some("PSP".into());
        assert_eq!(evidence_from_view(&archive, &view).made_for, None);
        archive.platform = Some("PS3".into());
        view.dat_matches[0].lists = vec!["Sony - PlayStation 3".into()];
        let evidence = evidence_from_view(&archive, &view);
        assert_eq!(evidence.made_for, None);
        assert!(refused(&evidence, "PSP"));
    }

    #[test]
    fn metadata_is_looked_up_by_the_name_without_a_release_number() {
        let matched = |source: &str, name: &str| crate::game_identity_view::ViewDatMatch {
            source_id: source.into(),
            canonical_name: Some(name.into()),
            rom_name: None,
            region: None,
            revision: None,
            matched_hash: None,
            lists: Vec::new(),
        };
        let archive = crate::database::PersistedArchive {
            id: 7,
            source_folder_id: 1,
            relative_path: "a.nds".into(),
            absolute_path: "/library/a.nds".into(),
            archive_kind: "file".to_string(),
            display_name: "a".to_string(),
            normalized_name: "a".to_string(),
            size_bytes: Some(1),
            modified_time_unix_seconds: None,
            platform: None,
            platform_source: None,
            last_known_health: "ok".to_string(),
            last_seen_at: String::new(),
            last_verified_missing_at: None,
            identity_report: None,
        };
        let mut view = crate::game_identity_view::GameIdentityView::default();
        view.dat_matches = vec![
            matched("numbered", "z017 - MySims (World) (Proto)"),
            matched("plain", "MySims (World) (Proto)"),
        ];
        for _ in 0..2 {
            let verified = evidence_from_view(&archive, &view).verified.unwrap();
            assert_eq!(verified.name, "MySims (World) (Proto)");
            assert_eq!(verified.source, "plain");
            view.dat_matches.reverse();
        }
        // Any other difference: the first, as before.
        view.dat_matches[1].canonical_name = Some("Other".into());
        let first = view.dat_matches[0].canonical_name.clone();
        let verified = evidence_from_view(&archive, &view).verified;
        assert_eq!(verified.map(|found| found.name), first);
    }

    #[test]
    fn an_unverified_archive_gets_a_path_key_a_name_hint_and_nothing_claimed_as_verified() {
        let archive = crate::database::PersistedArchive {
            id: 7,
            source_folder_id: 1,
            relative_path: "snes/Super Mario World (USA).sfc".into(),
            absolute_path: "/library/snes/Super Mario World (USA).sfc".into(),
            archive_kind: "file".to_string(),
            display_name: "Super Mario World (USA)".to_string(),
            normalized_name: "super mario world usa".to_string(),
            size_bytes: Some(524_288),
            modified_time_unix_seconds: None,
            platform: Some("SNES".to_string()),
            platform_source: None,
            last_known_health: "ok".to_string(),
            last_seen_at: String::new(),
            last_verified_missing_at: None,
            identity_report: None,
        };
        let view = crate::game_identity_view::GameIdentityView::default();
        let evidence = evidence_from_view(&archive, &view);
        assert_eq!(evidence.key, GameKey::from_path(&archive.absolute_path));
        assert_eq!(evidence.platform.as_deref(), Some("SNES"));
        assert!(evidence.verified.is_none());
        assert!(!evidence.has_hash());
        assert!(evidence.serial.is_none());
        assert_eq!(
            evidence.title_hint.as_deref(),
            Some("Super Mario World (USA)")
        );
        // The file name is not a search term unless the caller allows it.
        assert!(!evidence.send_unverified_name);
        assert_eq!(evidence.search_title(), None);
        assert_eq!(evidence.sendable_hint(), None);
        let mut allowed = evidence.clone();
        allowed.send_unverified_name = true;
        assert_eq!(allowed.search_title().as_deref(), Some("Super Mario World"));
        assert_eq!(
            evidence.local_path.as_deref(),
            Some(archive.absolute_path.as_path())
        );
        assert_eq!(
            candidate_keys(
                Some("6b47bb75d16514b6a476aa0c73a683a2a4c18765"),
                &archive.absolute_path
            )
            .len(),
            2
        );
        assert_eq!(
            candidate_keys(None, &archive.absolute_path),
            vec![evidence.key]
        );
    }

    #[test]
    fn keys_are_stable_file_safe_and_parse_back() {
        let by_hash = GameKey::from_sha1("6B47BB75D16514B6A476AA0C73A683A2A4C18765").unwrap();
        assert_eq!(
            by_hash.as_str(),
            "sha1-6b47bb75d16514b6a476aa0c73a683a2a4c18765"
        );
        assert_eq!(GameKey::parse(by_hash.as_str()), Some(by_hash));
        let by_path = GameKey::from_path(Path::new("/games/a.sfc"));
        assert_eq!(by_path, GameKey::from_path(Path::new("/games/a.sfc")));
        assert_ne!(by_path, GameKey::from_path(Path::new("/games/b.sfc")));
        assert!(GameKey::parse(by_path.as_str()).is_some());
        assert!(GameKey::from_sha1("abc").is_none());
        assert!(GameKey::parse("sha1-../../etc/passwd").is_none());
        assert!(GameKey::parse("other-6b47bb75d16514b6a476aa0c73a683a2a4c18765").is_none());
    }

    #[test]
    fn title_keys_fold_tags_articles_and_punctuation() {
        assert_eq!(
            strip_catalogue_tags("Super Mario World (USA) (Rev 1) [!]"),
            "Super Mario World"
        );
        assert_eq!(
            title_key("Legend of Zelda, The - A Link to the Past (USA)"),
            title_key("The Legend of Zelda: A Link to the Past")
        );
        assert_eq!(
            title_key("Sonic & Knuckles"),
            title_key("Sonic and Knuckles")
        );
        assert_ne!(
            title_key("Super Mario World"),
            title_key("Super Mario World 2")
        );
    }

    #[test]
    fn hash_serial_and_hash_derived_ids_are_accepted() {
        let game = evidence(None, Some("whatever"), Some("SNES"));
        for basis in [
            MatchBasis::Hash,
            MatchBasis::Serial,
            MatchBasis::ProviderIdFromHash,
            MatchBasis::LinkedLibraryRecord,
        ] {
            assert_eq!(
                decide(&game, &candidate(Some("Other Name"), Some("SNES"), basis)),
                MatchDecision::Accepted,
                "{basis:?}"
            );
        }
    }

    #[test]
    fn a_record_for_another_platform_is_rejected_whatever_the_basis() {
        let game = evidence(Some("Aladdin (USA)"), None, Some("SNES"));
        assert!(matches!(
            decide(
                &game,
                &candidate(Some("Aladdin"), Some("MegaDrive"), MatchBasis::Hash)
            ),
            MatchDecision::Rejected { .. }
        ));
    }

    #[test]
    fn an_exact_verified_name_on_the_same_platform_is_accepted() {
        let game = evidence(Some("Super Mario World (USA)"), None, Some("SNES"));
        assert_eq!(
            decide(
                &game,
                &candidate(
                    Some("Super Mario World"),
                    Some("SNES"),
                    MatchBasis::TitlePlatform
                )
            ),
            MatchDecision::Accepted
        );
        assert_eq!(
            decide(
                &game,
                &candidate(None, Some("SNES"), MatchBasis::VerifiedNamePlatform)
            ),
            MatchDecision::Accepted
        );
    }

    #[test]
    fn an_unverified_name_match_is_only_a_suggestion() {
        let game = evidence(None, Some("Super Mario World"), Some("SNES"));
        assert!(matches!(
            decide(
                &game,
                &candidate(
                    Some("Super Mario World"),
                    Some("SNES"),
                    MatchBasis::TitlePlatform
                )
            ),
            MatchDecision::Suggestion { .. }
        ));
        assert!(matches!(
            decide(
                &game,
                &candidate(None, Some("SNES"), MatchBasis::VerifiedNamePlatform)
            ),
            MatchDecision::Suggestion { .. }
        ));
    }

    #[test]
    fn a_different_title_or_a_title_only_search_is_a_suggestion_even_when_verified() {
        let game = evidence(Some("Super Mario World (USA)"), None, Some("SNES"));
        assert!(matches!(
            decide(
                &game,
                &candidate(
                    Some("Super Mario World 2"),
                    Some("SNES"),
                    MatchBasis::TitlePlatform
                )
            ),
            MatchDecision::Suggestion { .. }
        ));
        assert!(matches!(
            decide(
                &game,
                &candidate(Some("Super Mario World"), None, MatchBasis::TitleOnly)
            ),
            MatchDecision::Suggestion { .. }
        ));
        // Same title but the provider did not say which platform.
        assert!(matches!(
            decide(
                &game,
                &candidate(Some("Super Mario World"), None, MatchBasis::TitlePlatform)
            ),
            MatchDecision::Suggestion { .. }
        ));
    }

    #[test]
    fn equivalent_platform_ids_are_the_same_platform() {
        let game = evidence(Some("Game (Europe)"), None, Some("Commodore 16"));
        assert_eq!(
            decide(
                &game,
                &candidate(Some("Game"), Some("Commodore Plus-4"), MatchBasis::Hash)
            ),
            MatchDecision::Accepted
        );
    }
}
