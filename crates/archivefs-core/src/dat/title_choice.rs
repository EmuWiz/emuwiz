//! A person's choice of title for a file whose exact bytes match several
//! catalogue entries.
//!
//! When a cryptographic hash (SHA-256, SHA-1, MD5) of a file is listed under
//! more than one catalogue entry, the contents are certain and only the title
//! is open: two releases, or two listings, of the same disk. The person may
//! then say which title is theirs. That is saved as an ordinary identity row
//! (`verified_single_match`) that carries `person_choice`, so every page can
//! say the title is the person's choice. The row it replaced is kept by the
//! normal history of replaced rows, which is what Undo restores.
//!
//! When the entries only resemble the file (a 32-bit checksum shared by
//! several entries is as likely a collision as a real copy), nothing is
//! offered: no choice may verify anything on that evidence.

use serde::{Deserialize, Serialize};

use super::library_identity_summary::{
    DatVerificationState, DurableDatEntryRef, PersistedLibraryDatIdentity,
};

/// The title a person chose, and what they chose it from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PersonTitleChoice {
    /// The chosen entry name, exactly as the catalogue spells it.
    pub title: String,
    /// Every entry that was offered, in the order it was offered.
    pub offered: Vec<String>,
    /// When the choice was saved.
    pub chosen_at: String,
}

/// What kind of "more than one entry fits" a saved result is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MatchCase {
    /// The file's exact bytes are listed under every one of these entries.
    /// The contents are certain; only the title is open. `entries` is in the
    /// order to offer them: when the file's own name agrees with exactly one,
    /// that one is first and named in `name_agrees`.
    SameBytes {
        entries: Vec<String>,
        name_agrees: Option<String>,
    },
    /// The entries only resemble the file (a short checksum, name or size).
    /// Nothing may be verified by choosing between them.
    Resemble { entries: Vec<String> },
}

impl MatchCase {
    pub fn entries(&self) -> &[String] {
        match self {
            Self::SameBytes { entries, .. } | Self::Resemble { entries } => entries,
        }
    }

    /// Whether choosing an entry would verify the contents.
    pub fn can_choose(&self) -> bool {
        matches!(self, Self::SameBytes { .. })
    }
}

/// Why a title could not be chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChoiceRefusal {
    /// The saved result is not an exact-bytes match with several entries.
    NotSameBytes,
    /// The title is not one of the entries that fit the file.
    NotOffered,
}

impl ChoiceRefusal {
    pub fn message(self) -> &'static str {
        match self {
            Self::NotSameBytes => {
                "This file does not match several entries by its exact contents, so there is nothing to choose between."
            }
            Self::NotOffered => "That title is not one of the entries that fit this file.",
        }
    }
}

const CRYPTOGRAPHIC: [&str; 3] = ["SHA-256", "SHA-1", "MD5"];

/// The one place that decides which kind of "more than one entry" a saved
/// result is. `file_name` is the game's own file name, used only to put the
/// entry it agrees with first; it never verifies anything.
pub fn match_case(identity: &PersistedLibraryDatIdentity, file_name: &str) -> Option<MatchCase> {
    let DatVerificationState::AmbiguousMultipleCandidates { algorithm, .. } =
        &identity.verification_state
    else {
        return None;
    };
    // Short codes are no titles: choosing one would name nothing.
    if crate::database::names_games_by_short_code(identity.source.ecosystem) {
        return None;
    }
    // The same title listed twice is one title to choose, not two buttons.
    let mut entries: Vec<String> = Vec::new();
    for entry in &identity.ambiguous_candidates {
        if !entries.contains(entry) {
            entries.push(entry.clone());
        }
    }
    if identity.person_choice.is_some() || entries.len() < 2 {
        return None;
    }
    let exact = CRYPTOGRAPHIC
        .iter()
        .any(|known| known.eq_ignore_ascii_case(algorithm))
        && identity.hash_evidence.matched_value.is_some();
    if !exact {
        return Some(MatchCase::Resemble { entries });
    }
    let agreeing: Vec<&String> = entries
        .iter()
        .filter(|entry| name_agrees(file_name, entry))
        .collect();
    if let [only] = agreeing.as_slice() {
        let only = (*only).clone();
        let mut ordered = vec![only.clone()];
        ordered.extend(entries.into_iter().filter(|entry| *entry != only));
        return Some(MatchCase::SameBytes {
            entries: ordered,
            name_agrees: Some(only),
        });
    }
    Some(MatchCase::SameBytes {
        entries,
        name_agrees: None,
    })
}

/// Words that say where a release was sold, not which release it is: they are
/// spelled differently in file names and catalogues ("Japan" and "JP").
const PLACE_WORDS: [&str; 12] = [
    "japan", "jp", "usa", "us", "europe", "eu", "world", "uk", "korea", "kr", "asia", "brazil",
];

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

/// Every word of the file's name (without its extension and without place
/// words) is a word of the entry name. A strict test on purpose: when it is
/// unsure it says no, and the person simply sees the entries in catalogue
/// order.
fn name_agrees(file_name: &str, entry: &str) -> bool {
    let stem = file_name
        .rsplit_once('.')
        .map_or(file_name, |(stem, extension)| {
            if extension.len() <= 4 {
                stem
            } else {
                file_name
            }
        });
    let wanted: Vec<String> = words(stem)
        .into_iter()
        .filter(|word| !PLACE_WORDS.contains(&word.as_str()))
        .collect();
    if wanted.is_empty() {
        return false;
    }
    let have = words(entry);
    wanted.iter().all(|word| have.contains(word))
}

/// The catalogue's own file name for the chosen title: the one `<rom>` of the
/// entry named `title` whose hash is the one this file matched. Read from the
/// catalogue file the result was made from, and only if that file is still the
/// very catalogue (same digest) the result recorded; otherwise `None` and the
/// title simply has no file name (rename then says so). Never guessed from the
/// title.
pub fn catalogue_rom_name_for(saved: &PersistedLibraryDatIdentity, title: &str) -> Option<String> {
    let digest = saved.source.catalogue_sha256.as_deref()?;
    let value = saved.hash_evidence.matched_value.as_deref()?.to_lowercase();
    let algorithm = saved.hash_evidence.matched_algorithm.as_deref()?;
    let (parsed, bound) = super::parsers::parse_dat_file_bound(
        std::path::Path::new(&saved.source.dat_path),
        super::limits::DatLimits::default(),
    )
    .ok()?;
    if !bound.eq_ignore_ascii_case(digest) {
        return None;
    }
    let mut names = parsed
        .dat
        .games
        .iter()
        .filter(|game| game.name == title)
        .flat_map(|game| game.roms.iter())
        .filter(|rom| {
            let held = match algorithm {
                "SHA-256" => rom.sha256.as_deref(),
                "SHA-1" => rom.sha1.as_deref(),
                "MD5" => rom.md5.as_deref(),
                _ => return false,
            };
            held.is_some_and(|held| held.to_lowercase() == value)
        })
        .map(|rom| rom.name.clone());
    match (names.next(), names.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    }
}

/// Several entries that are one title listed again: the only case where
/// "the same title more than once" is true.
pub fn is_one_title_listed_again(identity: &PersistedLibraryDatIdentity) -> bool {
    matches!(
        identity.verification_state,
        DatVerificationState::AmbiguousMultipleCandidates { .. }
    ) && identity
        .ambiguous_candidates
        .iter()
        .collect::<std::collections::BTreeSet<_>>()
        .len()
        == 1
}

/// Why a saved "evidence disagrees" result offers nothing to choose.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoChoiceKind {
    /// The only catalogue records for the file's exact contents are ones the
    /// catalogue itself marks `baddump` or `nodump`.
    BadDump,
    /// Only `nodump` records match: the catalogue has no good dump of this
    /// content to compare with.
    NoDump,
    /// A disc whose first track matches a catalogue disc but whose other
    /// tracks do not.
    PartOfDisc,
    /// A disc that matches a catalogue entry which marks one of its tracks as
    /// a bad dump or not dumped.
    TrackBadDump,
    /// Any other disagreement: the saved detail is shown as it is.
    Other,
}

/// Which kind of "evidence disagrees" a saved result is, read from the words
/// the audit saves (the constants live beside the code that writes them).
pub fn no_choice_kind(identity: &PersistedLibraryDatIdentity) -> Option<NoChoiceKind> {
    let DatVerificationState::Conflicting { detail } = &identity.verification_state else {
        return None;
    };
    Some(no_choice_kind_of_detail(detail))
}

/// The one word for the state "the catalogue knows this exact file, but only
/// as a bad dump", shown in the Library, on the game's page and by Mr Wizzy.
pub const KNOWN_BAD_DUMP: &str = "Known bad dump";

/// The sentence that goes with [`KNOWN_BAD_DUMP`].
pub const KNOWN_BAD_DUMP_SENTENCE: &str = "The catalogue knows this exact file, but lists it as a bad dump, so EmuWiz does not mark it as verified. You can still play it.";

/// The one phrase for a disc where only part of what the catalogue lists
/// matched (the first track, or a track the catalogue marks as a bad dump).
pub const PART_OF_DISC: &str = "Only part of the disc matched";

/// The sentence that goes with [`PART_OF_DISC`].
pub const PART_OF_DISC_SENTENCE: &str = "Only the first track matches the disc in the catalogue; the others differ, so the disc is not verified. It may be another version of the game or an incomplete copy.";

/// Whether a saved disagreement (its detail text) is that state.
#[must_use]
pub fn is_part_of_disc(detail: &str) -> bool {
    no_choice_kind_of_detail(detail) == NoChoiceKind::PartOfDisc
}

/// Whether a saved disagreement (its detail text) is that state.
#[must_use]
pub fn is_known_bad_dump(detail: &str) -> bool {
    matches!(
        no_choice_kind_of_detail(detail),
        NoChoiceKind::BadDump | NoChoiceKind::TrackBadDump
    )
}

/// The sentence for [`KNOWN_BAD_DUMP`] when only the state is known (no saved
/// detail at hand): true for a file and for a disc track alike.
pub const KNOWN_BAD_DUMP_ANY_SENTENCE: &str = "The catalogue lists this game, or one of its tracks, as a bad dump, so EmuWiz does not mark it as verified. You can still play it.";

/// The sentence for a disc that matches a catalogue entry which marks one of
/// its tracks as a bad dump or not dumped.
pub const KNOWN_BAD_DUMP_TRACK_SENTENCE: &str = "This disc matches a catalogue entry, but the catalogue marks one of its tracks as a bad dump or not dumped, so EmuWiz does not mark it as verified. You can still play it.";

/// The one sentence that goes with [`KNOWN_BAD_DUMP`] for this saved detail.
#[must_use]
pub fn known_bad_dump_sentence(detail: &str) -> &'static str {
    if no_choice_kind_of_detail(detail) == NoChoiceKind::TrackBadDump {
        KNOWN_BAD_DUMP_TRACK_SENTENCE
    } else {
        KNOWN_BAD_DUMP_SENTENCE
    }
}

/// [`no_choice_kind`] from the saved detail alone, for views that hold only
/// that (the decision is made here and nowhere else).
#[must_use]
pub fn no_choice_kind_of_detail(detail: &str) -> NoChoiceKind {
    if detail.contains(super::audit::UNVERIFIABLE_MARK) {
        // Each matched record ends with its own status label, from the
        // catalogue's `status` field (never from the name).
        let bad = format!("({})", super::audit::DumpStatus::BadDump.label());
        let no = format!("({})", super::audit::DumpStatus::NoDump.label());
        if detail.contains(&no) && !detail.contains(&bad) {
            NoChoiceKind::NoDump
        } else {
            NoChoiceKind::BadDump
        }
    } else if detail == super::chd_track_audit::TRACK_BAD_DUMP {
        NoChoiceKind::TrackBadDump
    } else if detail == super::chd_track_audit::FIRST_TRACK_ONLY {
        NoChoiceKind::PartOfDisc
    } else {
        NoChoiceKind::Other
    }
}

/// Said when a MAME software list has several entries for one file.
const SEVERAL_SHORT_CODES: &str = "A MAME software list has this file under more than one short code. Those are no titles, so there is nothing to choose, and your file name is kept. You can still play it.";

/// The one sentence for a result with nothing to choose, true for the case and
/// never asking for a decision. `None` when the result is not a disagreement.
/// It promises nothing the catalogue was not asked.
pub fn no_choice_sentence(identity: &PersistedLibraryDatIdentity) -> Option<String> {
    if crate::database::names_games_by_short_code(identity.source.ecosystem)
        && matches!(
            identity.verification_state,
            DatVerificationState::AmbiguousMultipleCandidates { .. }
        )
    {
        return Some(SEVERAL_SHORT_CODES.into());
    }
    Some(match no_choice_kind(identity)? {
        NoChoiceKind::BadDump => KNOWN_BAD_DUMP_SENTENCE.to_string(),
        NoChoiceKind::NoDump => "The catalogue lists this file only as a placeholder: it has no good dump to compare with, so EmuWiz does not mark it as verified. You can still play it.".to_string(),
        NoChoiceKind::PartOfDisc => PART_OF_DISC_SENTENCE.to_string(),
        NoChoiceKind::TrackBadDump => KNOWN_BAD_DUMP_TRACK_SENTENCE.to_string(),
        NoChoiceKind::Other => match &identity.verification_state {
            DatVerificationState::Conflicting { detail } => {
                format!("The evidence disagrees: {detail}.")
            }
            _ => return None,
        },
    })
}

impl PersistedLibraryDatIdentity {
    /// This result with `title` chosen by the person. Only an exact-bytes match
    /// with several entries can be settled this way. The result is the same
    /// kind of row an automatic single match is, with the person's choice
    /// recorded in it; nothing else about the audit changes, so a changed file
    /// still makes it stale.
    pub fn with_title_chosen(&self, title: &str, now: &str) -> Result<Self, ChoiceRefusal> {
        let Some(MatchCase::SameBytes { entries, .. }) = match_case(self, "") else {
            return Err(ChoiceRefusal::NotSameBytes);
        };
        if !entries.iter().any(|entry| entry == title) {
            return Err(ChoiceRefusal::NotOffered);
        }
        let DatVerificationState::AmbiguousMultipleCandidates { algorithm, .. } =
            &self.verification_state
        else {
            return Err(ChoiceRefusal::NotSameBytes);
        };
        let mut chosen = self.clone();
        chosen.verification_state = DatVerificationState::VerifiedSingleMatch {
            algorithm: algorithm.clone(),
        };
        chosen
            .matched_entries
            .retain(|entry| entry.game_name == title);
        if chosen.matched_entries.is_empty() {
            chosen.matched_entries.push(DurableDatEntryRef {
                source_id: self.source.source_id.clone(),
                game_name: title.to_string(),
                rom_name: None,
                checksums: Vec::new(),
            });
        }
        chosen
            .candidate_provenance
            .retain(|entry| entry.game_name == title);
        let (region, revision) = super::library_identity_summary::region_revision_from_name(title);
        chosen.canonical = super::library_identity_summary::DatCanonicalIdentity {
            canonical_dat_name: Some(title.to_string()),
            // A loose file's entries carry no ROM name; the candidate the
            // audit kept for this title does, when exactly one belongs to it.
            canonical_rom_name: chosen.matched_entries[0].rom_name.clone().or_else(|| {
                let mut names = chosen
                    .candidate_provenance
                    .iter()
                    .filter_map(|candidate| candidate.rom_name.clone());
                match (names.next(), names.next()) {
                    (Some(only), None) => Some(only),
                    _ => None,
                }
            }),
            region,
            revision,
        };
        chosen.ambiguous_candidates = Vec::new();
        chosen.person_choice = Some(PersonTitleChoice {
            title: title.to_string(),
            offered: entries,
            chosen_at: now.to_string(),
        });
        Ok(chosen)
    }

    /// A later automatic check found the same bytes under the same entries
    /// again. The person's choice still holds, so that result must not
    /// replace it. A different result (the file changed, the catalogue no
    /// longer lists the chosen entry) does replace it, and the choice is kept
    /// in history like any replaced result.
    pub fn keeps_choice_over(&self, incoming: &PersistedLibraryDatIdentity) -> bool {
        let Some(choice) = &self.person_choice else {
            return false;
        };
        matches!(
            incoming.verification_state,
            DatVerificationState::AmbiguousMultipleCandidates { .. }
        ) && incoming.hash_evidence.matched_value == self.hash_evidence.matched_value
            && incoming.hash_evidence.matched_value.is_some()
            && incoming.ambiguous_candidates.contains(&choice.title)
    }

    /// Whether this earlier result is the several-entries result a person's
    /// choice (`choice`) was made from, so Undo may put it back.
    pub fn is_what_choice_replaced(&self, choice: &PersonTitleChoice) -> bool {
        self.person_choice.is_none()
            && matches!(
                self.verification_state,
                DatVerificationState::AmbiguousMultipleCandidates { .. }
            )
            && self.ambiguous_candidates.contains(&choice.title)
    }
}

#[cfg(test)]
mod tests;
