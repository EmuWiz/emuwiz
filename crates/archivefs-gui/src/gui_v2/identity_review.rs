//! One canonical answer to "is this game identified, and if not, why?".
//!
//! Verification is automatic: a game whose own evidence resolves, or whose
//! exact cryptographic hash matches one entry of an authoritative DAT (an
//! audit already recorded it), is simply **Verified** - nobody confirms it.
//! This module never verifies anything. It only reads what the identity
//! machinery already decided and explains the games that did *not* verify.
//!
//! Release class (Beta, Prototype, Demo, ...) and dump quality (known bad,
//! fixed, cracked, ...) are separate from verification: a Beta with an exact
//! authoritative match is Verified and stays a Beta; a known bad dump is
//! identified but never called a clean preservation dump.
use super::library::{Game, IdentityContext, UNKNOWN_PLATFORM};
use archivefs_core::dat::library_identity_summary::{
    DatProvenanceFreshness, DatVerificationState, LibraryDatIdentitySummary,
};
use archivefs_core::identity_attention::{
    ChoiceReason, IdentityAttention, IdentityFacts, InformationalReason, classify_identity,
    is_special_release,
};

/// What kind of release the matched (or, for an unidentified file, the
/// apparent) release is. Never an authority on its own.
pub(super) fn release_class(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    let has = |tag: &str| lower.contains(&format!("({tag}"));
    [
        ("beta", "Beta"),
        ("proto", "Prototype"),
        ("demo", "Demo"),
        ("sample", "Sample"),
        ("preview", "Preview"),
        ("kiosk", "Kiosk / store demo"),
        ("promo", "Promotional"),
        ("aftermarket", "Aftermarket"),
        ("homebrew", "Homebrew"),
        ("hack", "Hack"),
        ("unl", "Unlicensed"),
    ]
    .into_iter()
    .find(|(tag, _)| has(tag))
    .map(|(_, label)| label)
    .or_else(|| {
        // GoodTools-style bracket tags and path-level markers still say "special".
        is_special_release(std::path::Path::new(name)).then_some("Special release")
    })
}

/// How clean the matched dump is, from the trusted DAT entry's own name tags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DumpQuality {
    Clean,
    KnownBad,
    Overdump,
    Underdump,
    Fixed,
    Modified,
    Cracked,
    Trained,
    Hacked,
    Alternate,
}

impl DumpQuality {
    /// Read only from the DAT's canonical entry name (trusted metadata) -
    /// never from the file on disk.
    pub(super) fn from_dat_name(name: &str) -> Self {
        let lower = name.to_ascii_lowercase();
        if lower.contains("(bad dump)") || lower.contains("(bad)") {
            return Self::KnownBad;
        }
        let mut rest = lower.as_str();
        while let Some(start) = rest.find('[') {
            let Some(end) = rest[start..].find(']') else {
                break;
            };
            let tag = &rest[start + 1..start + end];
            let letters = tag.trim_end_matches(|ch: char| ch.is_ascii_digit());
            let found = match letters {
                "b" => Some(Self::KnownBad),
                "o" => Some(Self::Overdump),
                "u" => Some(Self::Underdump),
                "f" => Some(Self::Fixed),
                "m" => Some(Self::Modified),
                "cr" => Some(Self::Cracked),
                "t" => Some(Self::Trained),
                "h" => Some(Self::Hacked),
                "a" => Some(Self::Alternate),
                _ => None,
            };
            if let Some(found) = found {
                return found;
            }
            rest = &rest[start + end + 1..];
        }
        Self::Clean
    }

    pub(super) fn label(self) -> Option<&'static str> {
        match self {
            Self::Clean => None,
            Self::KnownBad => Some("Known bad dump"),
            Self::Overdump => Some("Overdump"),
            Self::Underdump => Some("Underdump"),
            Self::Fixed => Some("Fixed dump"),
            Self::Modified => Some("Modified dump"),
            Self::Cracked => Some("Cracked"),
            Self::Trained => Some("Trained"),
            Self::Hacked => Some("Hacked"),
            Self::Alternate => Some("Alternate dump"),
        }
    }
}

/// What a recorded DAT audit says about one game, trimmed for the screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct DatKnowledge {
    pub state: DatVerificationState,
    /// The source is a configured DAT adapter (No-Intro, Redump, TOSEC, MAME,
    /// ...). A research or website source has no adapter and is never one.
    pub trusted_source: bool,
    pub stale: bool,
    pub title: Option<String>,
    pub region: Option<String>,
    pub revision: Option<String>,
    pub source_name: String,
    pub ecosystem: Option<&'static str>,
    pub candidates: Vec<String>,
    /// CRC / SHA-1 / provenance, for the Technical details section only.
    pub technical: String,
    /// The saved catalogue header, used only to check which system the
    /// catalogue is for. Nothing stored is changed.
    pub header: CatalogueHeader,
    /// The title is the person's own choice among entries for the same bytes.
    pub chosen_by_person: bool,
    /// The saved result itself, kept only so the review page can offer a
    /// choice of title (see `archivefs_core::dat::title_choice`) and say when
    /// the title is the person's. Absent where the knowledge was not read from
    /// a saved result.
    pub saved:
        Option<Box<archivefs_core::dat::library_identity_summary::PersistedLibraryDatIdentity>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct CatalogueHeader {
    pub names: Vec<String>,
    pub ecosystem: Option<archivefs_core::dat::model::DatEcosystem>,
}

/// Whether a saved DAT result comes from a catalogue made for the game's own
/// system.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CataloguePlatformFit {
    /// The catalogue's system is the game's system (or an equivalent).
    Matches,
    /// The catalogue is for another system (the canonical id is carried).
    Different(String),
    /// Neither the catalogue's nor the game's system could be confirmed.
    Unconfirmed,
}

impl DatKnowledge {
    pub(super) fn platform_fit(&self, game_platform: Option<&str>) -> CataloguePlatformFit {
        use archivefs_core::dat::identity::{
            DatPlatformIdentity, dat_platform_from_catalogue_names, negative_dat_result_applies,
        };
        if negative_dat_result_applies(&self.header.names, self.header.ecosystem, game_platform) {
            return CataloguePlatformFit::Matches;
        }
        let game = game_platform.and_then(archivefs_core::canonical_platform_for_alias);
        match (
            dat_platform_from_catalogue_names(&self.header.names, self.header.ecosystem),
            game,
        ) {
            (DatPlatformIdentity::Resolved { platform, .. }, Some(_)) => {
                CataloguePlatformFit::Different(platform)
            }
            _ => CataloguePlatformFit::Unconfirmed,
        }
    }

    /// One plain sentence about which system the catalogue is for, relative
    /// to this game. Presentation only.
    pub(super) fn fit_note(&self, game_platform: Option<&str>) -> Option<String> {
        match self.platform_fit(game_platform) {
            CataloguePlatformFit::Matches => None,
            CataloguePlatformFit::Different(system) if self.is_negative() => Some(format!(
                "This catalogue is for {system}, not this game's system, so its \"not found\" answer is not shown as evidence."
            )),
            CataloguePlatformFit::Different(system) => Some(format!(
                "This catalogue is for {system}, which differs from this game's system. Its answer is still shown; treat it with care."
            )),
            CataloguePlatformFit::Unconfirmed => Some("Catalogue system unconfirmed.".to_string()),
        }
    }

    /// A "nothing found" style answer: it only means something when the
    /// catalogue is for the game's own system. Matches, probable matches,
    /// conflicts and ambiguity are positive-ish and are always kept.
    fn is_negative(&self) -> bool {
        matches!(
            self.state,
            DatVerificationState::NoMatch
                | DatVerificationState::NoUsableEvidence
                | DatVerificationState::FilenameOnlyNotVerified
        )
    }

    /// Drops a negative answer from a catalogue for a different system. It is
    /// not evidence about this game; the stored row is untouched.
    pub(super) fn relevant_to(&self, game_platform: Option<&str>) -> bool {
        !(self.is_negative()
            && matches!(
                self.platform_fit(game_platform),
                CataloguePlatformFit::Different(_)
            ))
    }
}

/// Keep untrusted provenance values within their labelled diagnostic row.
/// Escape controls visibly while preserving ordinary Unicode and path text.
pub(super) fn provenance_text(value: &str) -> String {
    let mut text = String::with_capacity(value.len());
    for character in value.chars() {
        if character.is_control() || matches!(character, '\u{2028}' | '\u{2029}') {
            text.extend(character.escape_default());
        } else {
            text.push(character);
        }
    }
    text
}

impl DatKnowledge {
    pub(super) fn from_summary(summary: &LibraryDatIdentitySummary) -> Self {
        let mut catalogue_provenance = String::new();
        for name in summary
            .source
            .catalogue_names
            .iter()
            .map(|name| name.trim())
            .filter(|name| !name.is_empty())
        {
            let name = provenance_text(name);
            catalogue_provenance.push_str(&format!("DAT catalogue: {name}\n"));
        }
        if let Some(author) = summary
            .source
            .author
            .as_deref()
            .map(str::trim)
            .filter(|author| !author.is_empty())
        {
            let author = provenance_text(author);
            catalogue_provenance.push_str(&format!("Catalogue author: {author}\n"));
        }
        if let Some(hash) = &summary.source.catalogue_sha256 {
            catalogue_provenance
                .push_str(&format!("Catalogue SHA-256: {}\n", provenance_text(hash)));
        }
        let technical = format!(
            "Source: {} ({})\n{catalogue_provenance}DAT file: {}\nCatalogue revision: {}\nMatched with: {} {}\nHashes held: {}\nAudit state: {}\nFreshness: {:?}",
            provenance_text(&summary.source.source_name),
            provenance_text(&summary.source.source_id),
            provenance_text(&summary.source.dat_path),
            provenance_text(
                summary
                    .source
                    .source_revision
                    .as_deref()
                    .unwrap_or("not recorded")
            ),
            provenance_text(
                summary
                    .hash_evidence
                    .matched_algorithm
                    .as_deref()
                    .unwrap_or("no hash")
            ),
            provenance_text(summary.hash_evidence.matched_value.as_deref().unwrap_or("")),
            provenance_text(&summary.hash_evidence.available_algorithms.join(", ")),
            provenance_text(&format!("{:?}", summary.verification_state)),
            summary.provenance_freshness,
        );
        Self {
            state: summary.verification_state.clone(),
            trusted_source: summary.source.ecosystem.is_some(),
            stale: summary.provenance_freshness == DatProvenanceFreshness::Stale,
            title: summary.title_name().map(str::to_string),
            region: summary.canonical.region.clone(),
            revision: summary.canonical.revision.clone(),
            source_name: summary.source.source_name.clone(),
            ecosystem: summary.source.ecosystem.map(|ecosystem| ecosystem.label()),
            candidates: summary.ambiguous_candidates.clone(),
            technical,
            header: CatalogueHeader {
                names: summary.source.catalogue_names.clone(),
                ecosystem: summary.source.ecosystem,
            },
            chosen_by_person: summary.person_choice.is_some(),
            saved: None,
        }
    }

    fn verified_as<'a>(&self, name: &'a str) -> archivefs_core::dat::release_names::VerifiedAs<'a> {
        use archivefs_core::dat::model::DatEcosystem;
        let provider = self.header.ecosystem;
        let provider = provider.unwrap_or(DatEcosystem::GenericLogiqx);
        archivefs_core::dat::release_names::VerifiedAs {
            name,
            rank: archivefs_core::dat::release_names::naming_rank(provider, &self.source_name),
            exact: self.state.exact_match(),
        }
    }

    fn rank(&self) -> u8 {
        match &self.state {
            DatVerificationState::VerifiedSingleMatch { .. } => 6,
            DatVerificationState::Conflicting { .. } => 5,
            DatVerificationState::AmbiguousMultipleCandidates { .. } => 4,
            DatVerificationState::Probable => 3,
            DatVerificationState::FilenameOnlyNotVerified => 2,
            DatVerificationState::NoMatch => 1,
            DatVerificationState::NoUsableEvidence => 0,
        }
    }

    /// The most decisive of several sources' answers for one game. Of equally
    /// trusted ones that verify it, the one whose name a rename would use too.
    /// A title the person chose goes before every catalogue's, as in a rename.
    pub(super) fn best(mut all: Vec<Self>) -> Option<Self> {
        all.retain(|knowledge| !knowledge.stale);
        let verifies =
            |one: &&Self| matches!(one.state, DatVerificationState::VerifiedSingleMatch { .. });
        let chosen = |one: &Self| verifies(&one) && one.chosen_by_person;
        if all.iter().any(chosen) {
            all.retain(chosen);
        }
        let trusted = all.iter().filter(verifies).any(|one| one.trusted_source);
        let verified: Vec<(usize, &str)> = all
            .iter()
            .enumerate()
            .filter(|(_, one)| verifies(one) && one.trusted_source == trusted)
            .filter_map(|(index, one)| Some((index, one.title.as_deref()?)))
            .collect();
        let names: Vec<_> = verified
            .iter()
            .map(|(index, name)| all[*index].verified_as(name))
            .collect();
        if names.iter().any(|one| one.name != names[0].name)
            && let Ok(chosen) = archivefs_core::dat::release_names::one_name(&names)
        {
            let index = verified[chosen].0;
            return Some(all.swap_remove(index));
        }
        all.into_iter().max_by_key(Self::rank)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NoMatchReason {
    /// The installed data was searched and the file's exact hash is not in it.
    NotInData,
    /// Only a CRC or a filename matched: not enough to verify.
    WeakEvidenceOnly,
    /// The file gave nothing to compare.
    NoUsableEvidence,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct VerifiedFacts {
    pub title: String,
    pub region: Option<String>,
    pub release: Option<&'static str>,
    pub dump: DumpQuality,
    pub source: Option<String>,
    /// Verified by the file's own evidence rather than by a DAT audit.
    pub by_file_evidence: bool,
    /// Verified as the disk inside the catalogue's DIM image.
    pub as_dim_image: bool,
}

/// The wording for a game known only from the file itself (its header,
/// contents or structure) and not from a catalogue.
pub(super) const BY_FILE_HEADLINE: &str =
    "Identified from the file itself, not checked against a catalogue";

/// Whether a conflict is only that some of the game's disks are missing.
pub(super) fn partly(detail: &str) -> bool {
    detail.starts_with(archivefs_core::dat::dim_contents::PARTLY)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum ReviewState {
    Verified(VerifiedFacts),
    /// Matched to MAME/arcade reference data by a completed or partial set audit.
    ReferenceMatched,
    Conflict {
        detail: String,
    },
    Ambiguous {
        candidates: Vec<String>,
    },
    NoSystem,
    /// No usable identification data for this system is installed.
    NoData {
        reference_source_exists: bool,
    },
    /// Data may exist, but this game was never compared with it.
    NotCompared,
    NoMatch(NoMatchReason),
}

/// The one identity state of a game, plus the release class that explains
/// unresolved special releases.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Review {
    pub state: ReviewState,
    /// For an unresolved file this is only what the file name *suggests*.
    pub apparent_release: Option<&'static str>,
}

impl Review {
    pub(super) fn is_verified(&self) -> bool {
        matches!(self.state, ReviewState::Verified(_))
    }

    /// A short word for rows and badges.
    pub(super) fn list_label(&self) -> &'static str {
        match &self.state {
            ReviewState::Verified(facts) if facts.by_file_evidence => BY_FILE_HEADLINE,
            ReviewState::Verified(_) => "Verified",
            ReviewState::ReferenceMatched => "Matched to reference data",
            ReviewState::NotCompared => "Not verified yet",
            ReviewState::Ambiguous { .. }
            | ReviewState::Conflict { .. }
            | ReviewState::NoSystem => "Needs your choice",
            ReviewState::NoMatch(NoMatchReason::NoUsableEvidence) => "Not checked",
            ReviewState::NoMatch(_) => "No match found",
            ReviewState::NoData { .. } => "Identification data missing",
        }
    }

    /// The headline the review page leads with.
    pub(super) fn headline(&self) -> &'static str {
        match &self.state {
            ReviewState::Verified(_) => "Verified",
            ReviewState::ReferenceMatched => "Matched to reference data",
            ReviewState::Conflict { detail } if partly(detail) => {
                "Only part of this game was matched"
            }
            ReviewState::Conflict { detail }
                if archivefs_core::dat::title_choice::is_known_bad_dump(detail) =>
            {
                archivefs_core::dat::title_choice::KNOWN_BAD_DUMP
            }
            ReviewState::Conflict { detail }
                if archivefs_core::dat::title_choice::is_part_of_disc(detail) =>
            {
                archivefs_core::dat::title_choice::PART_OF_DISC
            }
            ReviewState::Conflict { .. } => "The evidence disagrees",
            ReviewState::Ambiguous { .. } => "We found more than one possible match",
            ReviewState::NoSystem => "This game needs a system",
            ReviewState::NoData { .. } => {
                "Identification data for this system is not installed yet"
            }
            ReviewState::NotCompared => "This game has not been verified yet",
            ReviewState::NoMatch(NoMatchReason::NoUsableEvidence) => "Not checked",
            ReviewState::NoMatch(_) => "No trusted match was found for this file",
        }
    }

    /// Plain-language reason a game did not verify automatically.
    pub(super) fn explanation(&self) -> String {
        let special = self.apparent_release.map(|label| {
            format!(
                " This appears to be a {} release. It may not exist in the standard identification data; that is not a fault with the file.",
                label.to_ascii_lowercase()
            )
        });
        let base = match &self.state {
            ReviewState::Verified(facts) if facts.by_file_evidence => {
                format!("{BY_FILE_HEADLINE}. EmuWiz read it from the file itself; no identification list has confirmed it.")
            }
            ReviewState::Verified(facts) if facts.as_dim_image => {
                use archivefs_core::dat::dim_contents::{VERIFIED, VERIFIED_DETAIL};
                format!("{VERIFIED} {VERIFIED_DETAIL}")
            }
            ReviewState::Verified(_) => {
                "Its exact fingerprint matches one entry in trusted identification data.".to_string()
            }
            ReviewState::ReferenceMatched => {
                "This set was checked against the MAME reference data.".to_string()
            }
            ReviewState::Conflict { detail } if partly(detail) => detail.clone(),
            ReviewState::Conflict { detail } if archivefs_core::dat::title_choice::is_known_bad_dump(detail) => {
                archivefs_core::dat::title_choice::known_bad_dump_sentence(detail).to_string()
            }
            ReviewState::Conflict { detail } if archivefs_core::dat::title_choice::is_part_of_disc(detail) => {
                archivefs_core::dat::title_choice::PART_OF_DISC_SENTENCE.to_string()
            }
            ReviewState::Conflict { detail } => format!(
                "Trusted evidence disagrees about what this is ({detail}). EmuWiz will not pick one for you."
            ),
            ReviewState::Ambiguous { .. } => {
                "More than one trusted entry fits this file. EmuWiz will not guess between them."
                    .to_string()
            }
            ReviewState::NoSystem => {
                "EmuWiz does not know which system this file belongs to, so it cannot look it up. Choose the system first."
                    .to_string()
            }
            ReviewState::NoData { reference_source_exists: true } => {
                "Install identification data for this system and EmuWiz will match the game automatically."
                    .to_string()
            }
            ReviewState::NoData { reference_source_exists: false } => {
                "There is no known trusted identification database for this system, so its games cannot be verified this way."
                    .to_string()
            }
            ReviewState::NotCompared => {
                "Nothing is wrong. Run the identification check for this system and EmuWiz will compare the file with trusted data.".to_string()
            }
            ReviewState::NoMatch(NoMatchReason::NotInData) => {
                "The installed data was searched and does not contain this exact file. That does not mean the file is bad.".to_string()
            }
            ReviewState::NoMatch(NoMatchReason::WeakEvidenceOnly) => {
                "Only a weak clue matched (a short checksum or the file name). That is not enough to verify a game.".to_string()
            }
            ReviewState::NoMatch(NoMatchReason::NoUsableEvidence) => {
                "EmuWiz could not read enough of this file to compare it.".to_string()
            }
        };
        match (&self.state, special) {
            (ReviewState::Verified(_), _) => base,
            (_, Some(special)) => format!("{base}{special}"),
            (_, None) => base,
        }
    }
}

/// The single place a game's identity state is decided. Pure: the same inputs
/// give the same answer on every page. `dat` is the recorded DAT audit result
/// for this game when it has been loaded. A saved exact DAT match is also
/// carried on the game itself (`Game::dat_exact`), set when the library loads.
pub(super) fn review_for(game: &Game, ctx: &IdentityContext, dat: Option<&DatKnowledge>) -> Review {
    let platform = (game.platform != UNKNOWN_PLATFORM).then_some(game.platform.as_str());
    let facts = IdentityFacts {
        platform,
        relative_path: &game.archive.relative_path,
        report: game.archive.identity_report.as_ref(),
        matched_by_reference_data: ctx.matched.contains(&game.archive.id),
    };
    let class = classify_identity(&facts, ctx.inventory.as_ref());
    let name = game.archive.relative_path.to_string_lossy();
    let apparent_release = release_class(&name);
    let usable_dat = dat.filter(|knowledge| {
        knowledge.trusted_source && !knowledge.stale && knowledge.relevant_to(platform)
    });

    // 1. Verified: the file's own evidence, or one exact authoritative hash match.
    let dat_verified = game.dat_exact.is_some()
        || usable_dat
            .is_some_and(|k| matches!(k.state, DatVerificationState::VerifiedSingleMatch { .. }));
    if class == IdentityAttention::Identified || dat_verified {
        let canonical = usable_dat
            .filter(|k| matches!(k.state, DatVerificationState::VerifiedSingleMatch { .. }));
        let title = canonical
            .and_then(|k| k.title.clone())
            .unwrap_or_else(|| game.title.clone());
        return Review {
            state: ReviewState::Verified(VerifiedFacts {
                release: release_class(&title).or(apparent_release),
                dump: DumpQuality::from_dat_name(&title),
                region: canonical.and_then(|k| k.region.clone()),
                source: canonical
                    .map(|k| k.source_name.clone())
                    .or_else(|| game.dat_exact.flatten().map(str::to_string)),
                by_file_evidence: class == IdentityAttention::Identified
                    && game.dat_exact.is_none(),
                as_dim_image: canonical.is_some_and(|k| {
                    matches!(&k.state, DatVerificationState::VerifiedSingleMatch { algorithm }
                        if algorithm == archivefs_core::dat::dim_contents::ALGORITHM)
                }),
                title,
            }),
            apparent_release: None,
        };
    }
    let state = match (&class, usable_dat.map(|k| &k.state)) {
        (IdentityAttention::NeedsChoice(ChoiceReason::Conflict), _) => ReviewState::Conflict {
            detail: "the file's own evidence conflicts".into(),
        },
        (_, Some(DatVerificationState::Conflicting { detail })) => ReviewState::Conflict {
            detail: detail.clone(),
        },
        (IdentityAttention::NeedsChoice(ChoiceReason::Ambiguous), _) => ReviewState::Ambiguous {
            candidates: usable_dat.map(|k| k.candidates.clone()).unwrap_or_default(),
        },
        (_, Some(DatVerificationState::AmbiguousMultipleCandidates { .. })) => {
            ReviewState::Ambiguous {
                candidates: usable_dat.map(|k| k.candidates.clone()).unwrap_or_default(),
            }
        }
        (IdentityAttention::NeedsChoice(ChoiceReason::SystemUnknown), _) => ReviewState::NoSystem,
        (_, Some(DatVerificationState::NoMatch)) => ReviewState::NoMatch(NoMatchReason::NotInData),
        (
            _,
            Some(DatVerificationState::Probable | DatVerificationState::FilenameOnlyNotVerified),
        ) => ReviewState::NoMatch(NoMatchReason::WeakEvidenceOnly),
        (_, Some(DatVerificationState::NoUsableEvidence)) => {
            ReviewState::NoMatch(NoMatchReason::NoUsableEvidence)
        }
        (IdentityAttention::SetupRequired(_), _) => ReviewState::NoData {
            reference_source_exists: true,
        },
        (IdentityAttention::Informational(InformationalReason::NoReferenceSource), _) => {
            ReviewState::NoData {
                reference_source_exists: false,
            }
        }
        (IdentityAttention::Informational(InformationalReason::MatchedByReferenceData), _) => {
            ReviewState::ReferenceMatched
        }
        _ => ReviewState::NotCompared,
    };
    Review {
        state,
        apparent_release,
    }
}

#[cfg(test)]
mod tests;
