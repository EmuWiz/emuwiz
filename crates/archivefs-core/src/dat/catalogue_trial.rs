//! Trying installed catalogues against one system's games that have no
//! catalogue match yet, from what EmuWiz already knows about them.
//!
//! One engine for the catalogue selector on Activity, Identify Games and
//! Rename Games (owner, r11): per system, which installed catalogues fit
//! it, which of them were already tried on each game and with what result,
//! and trying chosen ones against only the unmatched or unchecked games.
//!
//! Rules this module keeps:
//! * no library rescan: a game is compared from the hashes an earlier check
//!   stored; only a game with none is read, through the existing bounded
//!   check, and is counted as [`TrialCounts::needs_reading`] until then;
//! * nothing here writes a name, and nothing here makes a game verified
//!   other than an exact catalogue match by the existing check; a
//!   [`LikelyMatch`] is a suggestion and says why it is not verification;
//! * a trial asked for while a rename is running waits behind it
//!   ([`TrialState::Queued`]) instead of starting;
//! * pages show these answers as they are and interpret nothing themselves.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::{Deserialize, Serialize};

use crate::dat::library_verification::{NOT_IN_CATALOGUE_FORMATS, UNSUPPORTED_FORMAT};
use crate::database::{DatRecheckAttempt, SavedDatEvidenceRow, SavedDatEvidenceStatus};

/// One installed catalogue the selector can offer for a system.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogueChoice {
    /// The catalogue's stable source ID, as stored with its results.
    pub source_id: String,
    /// The name shown to the person.
    pub label: String,
    /// Every catalogue that fits the system is chosen unless the person
    /// unticks it (owner: "Default to all compatible catalogues").
    pub selected_by_default: bool,
    pub state: TrialState,
    pub counts: TrialCounts,
    /// When this catalogue was last tried on any of the system's games,
    /// RFC 3339; `None` when never.
    pub last_tried: Option<String>,
}

/// Where trying one catalogue on a system stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrialState {
    NotTried,
    Tried,
    /// Asked for, waiting; nothing has been read yet.
    Queued(QueueReason),
    Running {
        done: usize,
        total: usize,
    },
}

/// Why an asked-for trial has not started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum QueueReason {
    /// A rename is running; trials start when it has finished.
    RenameRunning,
    /// Another check is reading these games.
    CheckRunning,
}

/// What one catalogue said about a system's games, counted per game.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialCounts {
    /// Games this catalogue lists exactly.
    pub matched: usize,
    /// Games for which it has likely, not exact, entries.
    pub alternative_matches: usize,
    /// Games compared with it and found in none of its entries.
    pub unmatched: usize,
    /// Games stored in a form this catalogue's entries cannot be compared
    /// with (for example a compressed disc image against a list of raw
    /// tracks).
    pub unsupported_format: usize,
    /// Games whose saved result no longer holds (the file or the catalogue
    /// changed since): tried again from what is stored where it still
    /// applies, otherwise read again.
    pub stale: usize,
    /// Games with no stored hash yet: trying them reads those files only.
    pub needs_reading: usize,
    /// Why `unsupported_format` games cannot be compared, in plain English.
    pub unsupported_reason: Option<String>,
}

/// Which of a system's games to try.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum TrialScope {
    /// Games checked before and listed in no catalogue tried.
    Unmatched,
    /// Games never checked against a catalogue.
    Unchecked,
    #[default]
    Both,
}

/// A request from the selector.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrialRequest {
    pub platform: String,
    pub source_ids: Vec<String>,
    pub scope: TrialScope,
}

/// How strongly the evidence points at one catalogue entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Strength {
    Possible,
    Strong,
}

/// One piece of evidence behind a likely match, in the person's words.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum MatchEvidence {
    /// The game's own internal identifier (header serial, product code).
    InternalId {
        value: String,
    },
    /// The title, compared after the usual tidying.
    Title {
        ours: String,
        theirs: String,
    },
    Region {
        value: String,
    },
    Revision {
        value: String,
    },
    /// A file inside the archive matches an entry's file.
    ArchiveMember {
        name: String,
    },
    /// What the library already held about the game.
    ExistingMetadata {
        field: String,
        value: String,
    },
}

/// A catalogue entry that is likely, not proven, to be this game. Never
/// stored as verification; the naming decision belongs to Rename Games.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LikelyMatch {
    pub source_id: String,
    /// The catalogue entry's own name.
    pub entry_name: String,
    /// The file name the entry suggests, the game's own extension kept.
    pub proposed_name: String,
    pub evidence: Vec<MatchEvidence>,
    pub strength: Strength,
    /// Why the catalogue could not verify the contents, in plain English.
    pub why_not_verified: String,
}

/// Where a game's name stands. Three states that no page may merge
/// (owner, 2026-12-30): a suggestion, a name the person accepted or edited,
/// and an identity a catalogue verified from the file's contents. Accepting
/// or editing a name never makes the contents verified; only an exact
/// catalogue match by a check does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NameStanding {
    /// Offered by EmuWiz from evidence; nothing has been decided.
    Suggested(LikelyMatch),
    /// The person decided the name. `edited` when they changed what was
    /// suggested or typed their own; `from` the suggestion it began with.
    OwnerAccepted {
        name: String,
        edited: bool,
        from: Option<LikelyMatch>,
    },
    /// The person turned the suggestion down and left the file as it is.
    /// The same suggestion is not offered again until its evidence changes
    /// (kept by Rename Games, schema 34 `library_name_approvals`).
    OwnerRejected { suggested_name: String },
    /// A catalogue lists the file's contents exactly.
    CatalogueVerified {
        source_id: String,
        entry_name: String,
    },
}

impl NameStanding {
    /// Whether the game's contents are proven: true only for a catalogue
    /// match, whatever the person decided about the name.
    pub fn contents_verified(&self) -> bool {
        matches!(self, Self::CatalogueVerified { .. })
    }
}

/// One catalogue that fits the system, as the selector names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Compatible {
    pub source_id: String,
    pub label: String,
}

/// What a saved verdict says, for counting.
fn verdict_kind(verdict: &str) -> Option<Kind> {
    Some(match verdict {
        "verified_single_match" => Kind::Matched,
        "probable"
        | "ambiguous_multiple_candidates"
        | "filename_only_not_verified"
        | "conflicting" => Kind::Alternative,
        "no_match" => Kind::Unmatched,
        "no_usable_evidence" => Kind::Unsupported,
        _ => return None,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    // Ordered so that, for one game and one catalogue, the most telling
    // answer wins: an exact match over anything else, a current answer over
    // one that no longer holds.
    Unsupported,
    Stale,
    Unmatched,
    Alternative,
    Matched,
}

fn says_unsupported(reason: &str) -> bool {
    reason.starts_with(NOT_IN_CATALOGUE_FORMATS) || reason.starts_with(UNSUPPORTED_FORMAT)
}

/// The selector's rows for one system, from what is already saved: every
/// catalogue in `compatible` (in that order), counted over `games` (the
/// system's games). Reads nothing; the saved rows and re-check notes of
/// other systems' games are ignored. `not_listed`: the games saved as
/// listed in none of the system's catalogues, `true` while that was the
/// set of catalogues installed now ([`not_listed_by_set`]).
pub fn tally(
    compatible: &[Compatible],
    games: &BTreeSet<i64>,
    rows: &[SavedDatEvidenceRow],
    attempts: &[DatRecheckAttempt],
    not_listed: &HashMap<i64, bool>,
) -> Vec<CatalogueChoice> {
    let wanted: HashMap<&str, usize> = compatible
        .iter()
        .enumerate()
        .map(|(at, one)| (one.source_id.as_str(), at))
        .collect();
    // (catalogue, game) -> the answer counted.
    let mut answers: BTreeMap<(usize, i64), Kind> = BTreeMap::new();
    let mut last: Vec<Option<String>> = vec![None; compatible.len()];
    let mut reasons: Vec<Option<String>> = vec![None; compatible.len()];
    // Games some catalogue of this system holds a result for: their hashes
    // are stored, so trying another catalogue reads nothing.
    let mut hashed: BTreeSet<i64> = BTreeSet::new();
    let later = |slot: &mut Option<String>, at: &str| {
        if slot.as_deref().is_none_or(|seen| seen < at) {
            *slot = Some(at.to_string());
        }
    };
    for row in rows {
        if !games.contains(&row.archive_id) {
            continue;
        }
        let Some(&at) = wanted.get(row.dat_source_id.as_str()) else {
            continue;
        };
        let Some(kind) = verdict_kind(&row.saved_verdict) else {
            continue;
        };
        let kind = match row.status {
            SavedDatEvidenceStatus::Current | SavedDatEvidenceStatus::ContentUnconfirmed => kind,
            SavedDatEvidenceStatus::DoesNotApply => continue,
            _ => Kind::Stale,
        };
        if kind != Kind::Unsupported {
            hashed.insert(row.archive_id);
        }
        later(&mut last[at], &row.audited_at);
        let slot = answers.entry((at, row.archive_id)).or_insert(kind);
        *slot = (*slot).max(kind);
    }
    for (game, current) in not_listed {
        if !games.contains(game) {
            continue;
        }
        // Read and compared with every list of the set: its hashes are known.
        hashed.insert(*game);
        let kind = if *current {
            Kind::Unmatched
        } else {
            Kind::Stale
        };
        for at in 0..compatible.len() {
            let slot = answers.entry((at, *game)).or_insert(kind);
            *slot = (*slot).max(kind);
        }
    }
    for attempt in attempts {
        if !games.contains(&attempt.archive_id) {
            continue;
        }
        let Some(&at) = wanted.get(attempt.dat_source_id.as_str()) else {
            continue;
        };
        later(&mut last[at], &attempt.attempted_at);
        if attempt.reason == crate::dat::reaudit::TRIED_NOT_LISTED {
            // Compared from what was read for it: its hashes are known.
            hashed.insert(attempt.archive_id);
            let slot = answers
                .entry((at, attempt.archive_id))
                .or_insert(Kind::Unmatched);
            *slot = (*slot).max(Kind::Unmatched);
        } else if says_unsupported(&attempt.reason) {
            reasons[at].get_or_insert_with(|| attempt.reason.clone());
            answers
                .entry((at, attempt.archive_id))
                .or_insert(Kind::Unsupported);
        }
    }
    compatible
        .iter()
        .enumerate()
        .map(|(at, one)| {
            let mut counts = TrialCounts::default();
            let mut tried = 0;
            for game in games {
                match answers.get(&(at, *game)) {
                    Some(kind) => {
                        tried += 1;
                        match kind {
                            Kind::Matched => counts.matched += 1,
                            Kind::Alternative => counts.alternative_matches += 1,
                            Kind::Unmatched => counts.unmatched += 1,
                            Kind::Unsupported => counts.unsupported_format += 1,
                            Kind::Stale => counts.stale += 1,
                        }
                    }
                    None if !hashed.contains(game) => counts.needs_reading += 1,
                    None => {}
                }
            }
            if counts.unsupported_format > 0 {
                counts.unsupported_reason = reasons[at].clone().or_else(|| {
                    Some("Its entries cannot be compared with how these games are stored.".into())
                });
            }
            CatalogueChoice {
                source_id: one.source_id.clone(),
                label: one.label.clone(),
                selected_by_default: true,
                state: if tried == 0 {
                    TrialState::NotTried
                } else {
                    TrialState::Tried
                },
                counts,
                last_tried: last[at].clone(),
            }
        })
        .collect()
}

/// The system's games saved as listed in none of its catalogues, each
/// `true` while that set of catalogues is the one installed now (same
/// lists, same bytes) and `false` once the set has changed.
pub fn not_listed_by_set(
    db: &crate::Database,
    configured: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    compatible: &[Compatible],
    platform: &str,
) -> crate::Result<HashMap<i64, bool>> {
    let platform = crate::canonical_platform_for_alias(platform).unwrap_or(platform);
    let now = crate::database::CatalogueSet::new(
        platform,
        compatible
            .iter()
            .filter_map(|one| {
                let sha = configured.get(&one.source_id)?.sha256.clone()?;
                Some((one.source_id.clone(), sha))
            })
            .collect(),
    )
    .sha256();
    Ok(db
        .catalogue_set_no_matches()?
        .into_values()
        .filter(|record| {
            crate::dat::catalogue_selection::platform_matches(&record.platform, platform)
        })
        .map(|record| (record.archive_id, record.set_sha256 == now))
        .collect())
}

/// The installed catalogues that fit `platform`, in the order checks try
/// them, named by the source ID their results are stored under. The same
/// rule the check itself finds a system's lists by: enabled, and made for
/// that system.
pub fn compatible_catalogues(
    inputs: crate::dat::catalogue_selection::CatalogueInventoryInputs<'_>,
    platform: &str,
) -> Vec<Compatible> {
    use crate::dat::catalogue_selection::{
        CatalogueRef, list_installed_catalogues, managed_dat_audit_source_id, platform_matches,
        ranked_catalogues,
    };
    let rows: Vec<_> = list_installed_catalogues(inputs)
        .into_iter()
        .filter(|row| {
            row.enabled
                && row
                    .platform
                    .confirmed()
                    .is_some_and(|name| platform_matches(name, platform))
        })
        .collect();
    ranked_catalogues(platform, &rows)
        .into_iter()
        .map(|at| {
            let row = &rows[at];
            Compatible {
                source_id: match &row.reference {
                    CatalogueRef::Local { source_id, .. } => source_id.clone(),
                    CatalogueRef::ManagedCurrent { source_id, .. } => {
                        managed_dat_audit_source_id(source_id)
                    }
                },
                label: row.display_name.clone(),
            }
        })
        .collect()
}

/// The selector's rows for `platform` from the library database: one
/// read-only pass over the saved results and re-check notes. Reads no game.
pub fn catalogue_choices(
    db: &crate::Database,
    inputs: crate::dat::catalogue_selection::CatalogueInventoryInputs<'_>,
    configured: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    platform: &str,
) -> crate::Result<Vec<CatalogueChoice>> {
    let compatible = compatible_catalogues(inputs, platform);
    if compatible.is_empty() {
        return Ok(Vec::new());
    }
    // Current games only: never records of a removed folder or an old
    // location (one rule for every page: crate::record_standing).
    let games: BTreeSet<i64> = crate::record_standing::load_current_archives(db, db.path())?
        .into_iter()
        .filter(|game| {
            game.platform.as_deref().is_some_and(|name| {
                crate::dat::catalogue_selection::platform_matches(name, platform)
            })
        })
        .map(|game| game.id)
        .collect();
    let rows = db.saved_dat_evidence_status(configured)?;
    let attempts = db.dat_recheck_attempts()?;
    let not_listed = not_listed_by_set(db, configured, &compatible, platform)?;
    Ok(tally(&compatible, &games, &rows, &attempts, &not_listed))
}

/// What asking for a trial gives.
#[derive(Debug)]
pub enum TrialPlan {
    /// Not started; ask again when the reason has gone. Nothing was read.
    Queued(QueueReason),
    /// No game in the scope, or no chosen catalogue fits the system.
    Nothing,
    /// Ready for [`crate::dat::reaudit::run_reaudit`]: only the chosen
    /// catalogues, only the games in the scope, hashes an earlier check
    /// stored are used where they still hold.
    Ready(Box<crate::dat::reaudit::FirstMatchPlan>),
}

/// The system's games, the ones some compatible catalogue lists exactly,
/// and the ones any of them gave an answer for.
fn games_of(
    db: &crate::Database,
    configured: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    compatible: &[Compatible],
    platform: &str,
) -> crate::Result<(BTreeSet<i64>, BTreeSet<i64>, BTreeSet<i64>)> {
    // Current games only: never records of a removed folder or an old
    // location (one rule for every page: crate::record_standing).
    let games: BTreeSet<i64> = crate::record_standing::load_current_archives(db, db.path())?
        .into_iter()
        .filter(|game| {
            game.platform.as_deref().is_some_and(|name| {
                crate::dat::catalogue_selection::platform_matches(name, platform)
            })
        })
        .map(|game| game.id)
        .collect();
    let wanted: BTreeSet<&str> = compatible.iter().map(|c| c.source_id.as_str()).collect();
    let mut matched = BTreeSet::new();
    let mut answered = BTreeSet::new();
    for row in db.saved_dat_evidence_status(configured)? {
        if !games.contains(&row.archive_id) || !wanted.contains(row.dat_source_id.as_str()) {
            continue;
        }
        answered.insert(row.archive_id);
        if row.saved_verdict == "verified_single_match"
            && matches!(
                row.status,
                SavedDatEvidenceStatus::Current | SavedDatEvidenceStatus::ContentUnconfirmed
            )
        {
            matched.insert(row.archive_id);
        }
    }
    for attempt in db.dat_recheck_attempts()? {
        if games.contains(&attempt.archive_id) && wanted.contains(attempt.dat_source_id.as_str()) {
            answered.insert(attempt.archive_id);
        }
    }
    for game in not_listed_by_set(db, configured, compatible, platform)?.into_keys() {
        if games.contains(&game) {
            answered.insert(game);
        }
    }
    Ok((games, matched, answered))
}

/// Plans trying the catalogues in `request` on the system's games in its
/// scope. Writes nothing; while a rename runs (`rename_running`, from the
/// caller, who knows), it answers [`TrialPlan::Queued`] and reads nothing.
/// No source ID in the request means every compatible catalogue.
pub fn plan_trial(
    database_path: &std::path::Path,
    configured: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    inputs: crate::dat::catalogue_selection::CatalogueInventoryInputs<'_>,
    request: &TrialRequest,
    rename_running: bool,
) -> Result<TrialPlan, String> {
    if rename_running {
        return Ok(TrialPlan::Queued(QueueReason::RenameRunning));
    }
    let compatible = compatible_catalogues(inputs, &request.platform);
    let chosen: BTreeSet<String> = compatible
        .iter()
        .map(|c| c.source_id.clone())
        .filter(|id| request.source_ids.is_empty() || request.source_ids.contains(id))
        .collect();
    if chosen.is_empty() {
        return Ok(TrialPlan::Nothing);
    }
    let db = crate::Database::open_read_only(database_path).map_err(|e| e.to_string())?;
    let (games, matched, answered) =
        games_of(&db, configured, &compatible, &request.platform).map_err(|e| e.to_string())?;
    drop(db);
    let games: BTreeSet<i64> = games
        .into_iter()
        .filter(|game| !matched.contains(game))
        .filter(|game| match request.scope {
            TrialScope::Unmatched => answered.contains(game),
            TrialScope::Unchecked => !answered.contains(game),
            TrialScope::Both => true,
        })
        .collect();
    if games.is_empty() {
        return Ok(TrialPlan::Nothing);
    }
    let platform = crate::canonical_platform_for_alias(&request.platform)
        .map(str::to_string)
        .unwrap_or_else(|| request.platform.clone());
    let subset = chosen.len() < compatible.len();
    let mut plan = crate::dat::reaudit::plan_first_matching_in(
        database_path,
        configured,
        &|name| crate::dat::catalogue_selection::resolve_catalogue_for_platform(name, inputs),
        &|id| {
            crate::dat::configured_catalogues::resolve_configured_catalogue_in(
                configured, id, inputs,
            )
        },
        crate::dat::reaudit::FirstMatchScope {
            platform: Some(&platform),
            games: Some(&games),
            archive_mounts: true,
            sources: subset.then_some(&chosen),
            ..Default::default()
        },
    )?;
    if subset {
        for group in &mut plan.plan.groups {
            if !group.pool.is_empty() {
                group.chosen_only = true;
            }
        }
    }
    Ok(TrialPlan::Ready(Box::new(plan)))
}

/// The `(...)` and `[...]` tags of a name, lowercased and trimmed, in order.
fn tags_of(name: &str) -> Vec<String> {
    let mut tags = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    for ch in name.chars() {
        match ch {
            '(' | '[' => {
                if depth == 0 {
                    current.clear();
                }
                depth += 1;
            }
            ')' | ']' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    let tag = current.trim().to_lowercase();
                    if !tag.is_empty() {
                        tags.push(tag);
                    }
                }
            }
            _ if depth > 0 => current.push(ch),
            _ => {}
        }
    }
    tags
}

/// A catalogue entry name's title key, as [`crate::loose_cartridge::title_key`]
/// gives a file name's (an entry name has no extension to drop).
fn entry_title_key(entry_name: &str) -> Option<String> {
    // A `/` in a description is part of the title, not a folder.
    crate::loose_cartridge::title_key(&format!("{}.entry", as_file_stem(entry_name)))
}

/// Whether a tag names a region or language (`JP`, `USA`, `Europe`, `En,Fr`).
fn is_region(tag: &str) -> bool {
    const REGIONS: &[&str] = &[
        "jp",
        "japan",
        "us",
        "usa",
        "eu",
        "europe",
        "world",
        "uk",
        "de",
        "germany",
        "fr",
        "france",
        "es",
        "spain",
        "it",
        "italy",
        "nl",
        "se",
        "au",
        "australia",
        "kr",
        "korea",
        "cn",
        "china",
        "tw",
        "br",
        "brazil",
        "asia",
        "en",
        "ja",
        "sv",
        "pt",
        "ko",
        "zh",
        "da",
        "fi",
        "pl",
        "ru",
    ];
    tag.split([',', '-', ' '])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .all(|part| REGIONS.contains(&part))
}

/// Whether a tag names a revision or version (`Rev 1`, `v1.1`, `Rev A`).
fn is_revision(tag: &str) -> bool {
    tag.starts_with("rev ")
        || (tag.starts_with('v') && tag[1..].starts_with(|c: char| c.is_ascii_digit()))
}

/// The words that number one part of a set (`Disk 1 of 2`, `Side B`).
const PART_WORDS: [&str; 6] = ["disk", "disc", "side", "tape", "cart", "part"];

/// Two-letter language codes, as No-Intro writes them in a list.
const LANGUAGES: &[&str] = &[
    "en", "ja", "fr", "de", "es", "it", "nl", "sv", "pt", "ko", "zh", "da", "fi", "pl", "ru",
];

/// One country written the same way whatever the naming style (`JP` and
/// `Japan`, `US` and `USA`, `EU` and `Europe`).
fn country(code: &str) -> &str {
    match code {
        "jp" => "japan",
        "us" => "usa",
        "eu" => "europe",
        "de" => "germany",
        "fr" => "france",
        "es" => "spain",
        "it" => "italy",
        "au" => "australia",
        "kr" => "korea",
        "cn" => "china",
        "br" => "brazil",
        other => other,
    }
}

/// What a name says, kind by kind: its countries, its languages, its
/// revision, and each part word on its own (`disk`, `side`, …), so that one
/// shared value of a kind never hides a clash in another.
fn what_it_says(tags: &[String]) -> BTreeMap<String, BTreeSet<String>> {
    let mut said: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut add = |kind: &str, value: String| {
        said.entry(kind.to_string()).or_default().insert(value);
    };
    for tag in tags {
        if is_region(tag) {
            let parts = tag
                .split([',', '-', ' '])
                .map(str::trim)
                .filter(|part| !part.is_empty());
            // Languages only when every part is a language code: a list
            // ("En,Fr,De") or a lone code that is no country ("En", "Ja").
            // "(USA, Europe)" and "(De)" (Germany, in TOSEC) name countries.
            let parts = parts.collect::<Vec<_>>();
            let languages = parts.iter().all(|part| LANGUAGES.contains(part))
                && (tag.contains(',') || matches!(tag.as_str(), "en" | "ja"));
            let parts = parts.into_iter();
            for part in parts {
                if languages {
                    add("language", part.to_string());
                } else {
                    add("country", country(part).to_string());
                }
            }
        } else if is_revision(tag) {
            add("revision", tag.clone());
        } else if let Some(word) = PART_WORDS
            .iter()
            .find(|word| tag.starts_with(*word) && tag[word.len()..].starts_with(' '))
        {
            add(
                &format!("part {word}"),
                tag[word.len()..].trim().to_string(),
            );
        }
    }
    said
}

/// Whether an entry says something the file contradicts: for some kind
/// (country, language, revision, or one part word), both say something and
/// they have nothing in common. Such an entry is a different game (another
/// country's release, the other disk or side), never a likely match.
fn contradicts(ours: &[String], theirs: &[String]) -> bool {
    let (ours, theirs) = (what_it_says(ours), what_it_says(theirs));
    ours.iter().any(|(kind, values)| {
        theirs
            .get(kind)
            .is_some_and(|other| values.is_disjoint(other))
    })
}

/// A catalogue entry's name as a file name: descriptions may hold `/`, `\`,
/// `:` or control characters, which no file name may have (Rename refuses
/// them), and may start with a dot.
fn as_file_stem(entry_name: &str) -> String {
    let mut stem: String = entry_name
        .chars()
        .filter(|ch| !ch.is_control())
        .map(|ch| match ch {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '-',
            other => other,
        })
        .collect();
    while stem.starts_with('.') {
        stem.remove(0);
    }
    stem.trim().to_string()
}

/// The game's extension as it stands (`.zip`, `.d88`), kept on any name
/// suggested for it.
fn extension_of(file_name: &str) -> &str {
    let stem_end = file_name.rfind('.').filter(|at| {
        let ext = &file_name[at + 1..];
        !ext.is_empty() && ext.len() <= 5 && !ext.contains([' ', ')', ']'])
    });
    stem_end.map_or("", |at| &file_name[at..])
}

/// How many suggestions one game is shown at most.
const MOST_SUGGESTIONS: usize = 3;

/// Catalogue entries indexed by title key, for [`suggest`].
#[derive(Debug, Default)]
pub struct EntryIndex {
    by_title: HashMap<String, Vec<(String, String)>>,
}

impl EntryIndex {
    /// Adds one catalogue's entry names under `source_id`.
    pub fn add(&mut self, source_id: &str, names: impl IntoIterator<Item = String>) {
        for name in names {
            if let Some(key) = entry_title_key(&name) {
                self.by_title
                    .entry(key)
                    .or_default()
                    .push((source_id.to_string(), name));
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.by_title.is_empty()
    }
}

/// Likely catalogue entries for one game, from its file name alone: entries
/// whose title is the game's, ranked by how many of the game's tags (region,
/// revision, disk, year, publisher) they share. [`Strength::Strong`] only
/// when exactly one entry has the game's tags and no others; everything
/// else is [`Strength::Possible`]. Never more than
/// a suggestion: `why_not_verified` says why the catalogue could not
/// confirm the contents.
pub fn suggest(file_name: &str, index: &EntryIndex, why_not_verified: &str) -> Vec<LikelyMatch> {
    let Some(key) = crate::loose_cartridge::title_key(file_name) else {
        return Vec::new();
    };
    let Some(candidates) = index.by_title.get(&key) else {
        return Vec::new();
    };
    let ours = tags_of(file_name);
    let extension = extension_of(file_name);
    let ours_title = file_name
        .split(['(', '['])
        .next()
        .unwrap_or(file_name)
        .trim()
        .trim_end_matches(extension)
        .trim()
        .to_string();
    let mut scored: Vec<(usize, bool, &(String, String))> = candidates
        .iter()
        .filter(|candidate| !contradicts(&ours, &tags_of(&candidate.1)))
        .map(|candidate| {
            let theirs = tags_of(&candidate.1);
            let shared = ours.iter().filter(|tag| theirs.contains(tag)).count();
            // Exactly the game's tags, none missing and none more (an
            // alternative dump `[a]` or another disk has more).
            (
                shared,
                shared == ours.len() && theirs.len() == ours.len(),
                candidate,
            )
        })
        .collect();
    scored.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then(b.1.cmp(&a.1))
            .then_with(|| a.2.1.len().cmp(&b.2.1.len()))
            .then_with(|| a.2.cmp(b.2))
    });
    let full = scored.iter().filter(|(_, all, _)| *all).count();
    scored
        .into_iter()
        .take(MOST_SUGGESTIONS)
        .enumerate()
        .map(|(rank, (_, all, (source_id, entry_name)))| {
            let theirs = tags_of(entry_name);
            let mut evidence = vec![MatchEvidence::Title {
                ours: ours_title.clone(),
                theirs: entry_name
                    .split(['(', '['])
                    .next()
                    .unwrap_or(entry_name)
                    .trim()
                    .to_string(),
            }];
            for tag in ours.iter().filter(|tag| theirs.contains(tag)) {
                if is_region(tag) {
                    evidence.push(MatchEvidence::Region { value: tag.clone() });
                } else if is_revision(tag) {
                    evidence.push(MatchEvidence::Revision { value: tag.clone() });
                }
            }
            LikelyMatch {
                source_id: source_id.clone(),
                entry_name: entry_name.clone(),
                proposed_name: format!("{}{extension}", as_file_stem(entry_name)),
                evidence,
                strength: if rank == 0 && all && full == 1 {
                    Strength::Strong
                } else {
                    Strength::Possible
                },
                why_not_verified: why_not_verified.to_string(),
            }
        })
        .collect()
}

/// Why a game has no exact catalogue match, from what checks saved about
/// it: the newest re-check note for it, or the plain reason.
/// `checked`: some compatible catalogue has a saved answer for it.
fn why_not_verified(notes: &[&DatRecheckAttempt], checked: bool) -> String {
    notes
        .iter()
        .max_by(|a, b| a.attempted_at.cmp(&b.attempted_at))
        .map_or_else(
            || {
                if checked {
                    "No catalogue confirmed this file's contents when it was last checked (that result may be out of date), so the name is a suggestion from the title, not a verified identity.".to_string()
                } else {
                    "Not checked against the catalogues yet, so the name is a suggestion from the title, not a verified identity.".to_string()
                }
            },
            |note| {
                format!(
                    "Not verified by the catalogue: {}. The name is a suggestion from the title.",
                    note.reason
                )
            },
        )
}

/// Likely catalogue entries for every game of `platform` that no compatible
/// catalogue matches exactly, from the entry names the catalogues' last
/// validation stored and each game's file name. Reads no game file and
/// writes nothing. Games with no likely entry are left out.
pub fn likely_matches(
    db: &crate::Database,
    inputs: crate::dat::catalogue_selection::CatalogueInventoryInputs<'_>,
    configured: &HashMap<String, crate::dat::configured_catalogues::ConfiguredCatalogue>,
    platform: &str,
) -> crate::Result<BTreeMap<i64, Vec<LikelyMatch>>> {
    let compatible = compatible_catalogues(inputs, platform);
    let mut index = EntryIndex::default();
    for catalogue in &compatible {
        index.add(
            &catalogue.source_id,
            db.expected_dat_entry_names(&catalogue.source_id)?,
        );
    }
    if index.is_empty() {
        return Ok(BTreeMap::new());
    }
    let (games, matched, answered) = games_of(db, configured, &compatible, platform)?;
    let wanted: BTreeSet<&str> = compatible.iter().map(|c| c.source_id.as_str()).collect();
    let attempts = db.dat_recheck_attempts()?;
    let mut notes: HashMap<i64, Vec<&DatRecheckAttempt>> = HashMap::new();
    for attempt in &attempts {
        if wanted.contains(attempt.dat_source_id.as_str()) {
            notes.entry(attempt.archive_id).or_default().push(attempt);
        }
    }
    let mut found = BTreeMap::new();
    for game in db.load_archives()? {
        if !games.contains(&game.id) || matched.contains(&game.id) {
            continue;
        }
        let Some(file_name) = game
            .absolute_path
            .file_name()
            .and_then(|name| name.to_str())
        else {
            continue;
        };
        let why = why_not_verified(
            notes.get(&game.id).map_or(&[][..], Vec::as_slice),
            answered.contains(&game.id),
        );
        let likely = suggest(file_name, &index, &why);
        if !likely.is_empty() {
            found.insert(game.id, likely);
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    use std::path::PathBuf;

    fn row(
        game: i64,
        source: &str,
        verdict: &str,
        status: SavedDatEvidenceStatus,
    ) -> SavedDatEvidenceRow {
        SavedDatEvidenceRow {
            archive_id: game,
            dat_source_id: source.into(),
            path: PathBuf::from(format!("/games/{game}.zip")),
            platform: Some("Sega Saturn".into()),
            size_bytes: Some(1),
            saved_verdict: verdict.into(),
            audited_at: format!("2026-12-30T00:00:0{game}Z"),
            status,
            about_its_system: true,
        }
    }

    fn attempt(game: i64, source: &str, reason: &str) -> DatRecheckAttempt {
        DatRecheckAttempt {
            archive_id: game,
            dat_source_id: source.into(),
            path: PathBuf::from(format!("/games/{game}.zip")),
            attempted_at: "2026-12-30T01:00:00Z".into(),
            reason: reason.into(),
            catalogue_sha256: None,
        }
    }

    fn lists() -> Vec<Compatible> {
        ["a", "b"]
            .into_iter()
            .map(|id| Compatible {
                source_id: id.into(),
                label: format!("List {id}"),
            })
            .collect()
    }

    #[test]
    fn each_catalogue_says_what_it_found_for_the_systems_games() {
        use SavedDatEvidenceStatus::*;
        let games: BTreeSet<i64> = (1..=6).collect();
        let rows = [
            row(1, "a", "verified_single_match", Current),
            row(2, "a", "no_match", Current),
            row(3, "a", "probable", Current),
            row(4, "a", "verified_single_match", CatalogueChanged),
            // Another system's game is not counted.
            row(9, "a", "verified_single_match", Current),
            row(2, "b", "no_match", Current),
        ];
        let attempts = [
            attempt(5, "a", UNSUPPORTED_FORMAT),
            attempt(1, "b", crate::dat::reaudit::TRIED_NOT_LISTED),
        ];
        let choices = tally(&lists(), &games, &rows, &attempts, &HashMap::new());
        let a = &choices[0];
        assert_eq!(a.state, TrialState::Tried);
        assert!(a.selected_by_default);
        assert_eq!(
            (
                a.counts.matched,
                a.counts.unmatched,
                a.counts.alternative_matches,
                a.counts.stale
            ),
            (1, 1, 1, 1)
        );
        assert_eq!(a.counts.unsupported_format, 1);
        assert_eq!(
            a.counts.unsupported_reason.as_deref(),
            Some(UNSUPPORTED_FORMAT)
        );
        // Game 6 has nothing stored anywhere: it has to be read.
        assert_eq!(a.counts.needs_reading, 1);
        assert_eq!(a.last_tried.as_deref(), Some("2026-12-30T01:00:00Z"));
        let b = &choices[1];
        // Game 2 from its saved row, game 1 from a trial of b alone.
        assert_eq!(b.counts.unmatched, 2);
        // Games 1, 3 and 4 have hashes stored by list a: trying b reads
        // nothing for them; 5 and 6 have none.
        assert_eq!(b.counts.needs_reading, 2);
    }

    #[test]
    fn a_game_no_list_holds_and_a_list_never_tried_are_told_apart() {
        let games: BTreeSet<i64> = [1].into();
        let not_listed = HashMap::from([(1, true)]);
        let choices = tally(&lists(), &games, &[], &[], &not_listed);
        // Listed in none of the system's lists: each says so.
        assert!(choices.iter().all(|c| c.state == TrialState::Tried));
        assert!(choices.iter().all(|c| c.counts.unmatched == 1));
        let choices = tally(&lists(), &games, &[], &[], &HashMap::new());
        assert!(choices.iter().all(|c| c.state == TrialState::NotTried));
        assert!(choices.iter().all(|c| c.last_tried.is_none()));
    }

    #[test]
    fn a_trial_tries_every_kind_of_game_unless_told_otherwise() {
        assert_eq!(TrialScope::default(), TrialScope::Both);
    }

    #[test]
    fn an_accepted_or_edited_name_never_counts_as_verified_contents() {
        let suggestion = LikelyMatch {
            source_id: "a".into(),
            entry_name: "Game (Europe)".into(),
            proposed_name: "Game (Europe).zip".into(),
            evidence: vec![MatchEvidence::Title {
                ours: "game".into(),
                theirs: "Game".into(),
            }],
            strength: Strength::Strong,
            why_not_verified: "The catalogue lists the disc's tracks, not this archive.".into(),
        };
        assert!(!NameStanding::Suggested(suggestion.clone()).contents_verified());
        for edited in [false, true] {
            let accepted = NameStanding::OwnerAccepted {
                name: "Game (Europe).zip".into(),
                edited,
                from: Some(suggestion.clone()),
            };
            assert!(!accepted.contents_verified());
        }
        assert!(
            !NameStanding::OwnerRejected {
                suggested_name: "Game (Europe).zip".into()
            }
            .contents_verified()
        );
        assert!(
            NameStanding::CatalogueVerified {
                source_id: "a".into(),
                entry_name: "Game (Europe)".into(),
            }
            .contents_verified()
        );
    }

    #[test]
    fn strong_suggestions_rank_before_possible_ones() {
        assert!(Strength::Strong > Strength::Possible);
    }

    fn index(names: &[&str]) -> EntryIndex {
        let mut index = EntryIndex::default();
        index.add("tosec-x68000", names.iter().map(|name| name.to_string()));
        index
    }

    #[test]
    fn the_entry_sharing_every_tag_is_a_strong_suggestion_with_the_extension_kept() {
        let index = index(&[
            "Bosconian (1988)(Namco)(JP)(Disk 1 of 2)",
            "Bosconian (1988)(Namco)(JP)(Disk 2 of 2)",
            "Bosconian (1988)(Namco)(JP)(Disk 1 of 2)[a]",
            "Galaga (1988)(Namco)(JP)",
        ]);
        let likely = suggest(
            "Bosconian (1988)(Namco)(JP)(Disk 1 of 2).zip",
            &index,
            "checksums differ",
        );
        // The other disk is another part of the set, never offered.
        assert_eq!(likely.len(), 2, "{likely:#?}");
        assert!(likely.iter().all(|one| !one.entry_name.contains("Disk 2")));
        assert_eq!(likely[0].strength, Strength::Strong, "{likely:#?}");
        assert_eq!(
            likely[0].proposed_name,
            "Bosconian (1988)(Namco)(JP)(Disk 1 of 2).zip"
        );
        assert!(
            likely[0]
                .evidence
                .contains(&MatchEvidence::Region { value: "jp".into() })
        );
        assert_eq!(likely[0].why_not_verified, "checksums differ");
        // The alternative dump also has every tag: still offered, never strong.
        assert!(
            likely[1..]
                .iter()
                .all(|other| other.strength == Strength::Possible)
        );
        assert!(
            likely
                .iter()
                .all(|one| !one.entry_name.starts_with("Galaga"))
        );
    }

    #[test]
    fn a_title_alone_that_fits_several_entries_is_only_possible() {
        let index = index(&[
            "Daimakaimura (1994)(Capcom)(JP)",
            "Daimakaimura (1994)(Capcom)(JP)(Rev 1)",
        ]);
        let likely = suggest("Daimakaimura.dim", &index, "why");
        assert_eq!(likely.len(), 2);
        assert!(likely.iter().all(|one| one.strength == Strength::Possible));
        assert!(likely.iter().all(|one| one.proposed_name.ends_with(".dim")));
    }

    #[test]
    fn no_entry_with_the_title_gives_no_suggestion() {
        let index = index(&["Galaga (1988)(Namco)(JP)"]);
        assert!(suggest("Bosconian (1988).zip", &index, "why").is_empty());
        assert!(suggest("(JP).zip", &index, "why").is_empty());
    }

    #[test]
    fn an_entry_whose_region_revision_or_part_contradicts_the_file_is_not_offered() {
        let index = index(&[
            "Gradius (1987)(Konami)(US)(Rev 1)(Side A)",
            "Gradius (1987)(Konami)(JP)(Rev 2)(Side A)",
            "Gradius (1987)(Konami)(JP)(Rev 1)(Side B)",
            "Gradius (1987)(Konami)(JP)(Rev 1)(Side A)",
        ]);
        let likely = suggest(
            "Gradius (1987)(Konami)(JP)(Rev 1)(Side A).zip",
            &index,
            "why",
        );
        assert_eq!(likely.len(), 1, "{likely:#?}");
        assert_eq!(
            likely[0].entry_name,
            "Gradius (1987)(Konami)(JP)(Rev 1)(Side A)"
        );
        // A list of countries is countries, not languages.
        let index_lists = self::index(&[
            "Gradius (1987)(Konami)(Japan)",
            "Gradius (1987)(Konami)(Europe)",
        ]);
        let lists = suggest(
            "Gradius (1987)(Konami)(USA, Europe).zip",
            &index_lists,
            "why",
        );
        assert_eq!(lists.len(), 1, "{lists:#?}");
        assert_eq!(lists[0].entry_name, "Gradius (1987)(Konami)(Europe)");
        // A shared language never hides another country, a shared disk
        // never hides another side, and one naming style matches another.
        let index_mixed = self::index(&[
            "Gradius (1987)(Konami)(USA)(En)",
            "Gradius (1987)(Konami)(Disk 1 of 2)(Side B)",
            "Gradius (1987)(Konami)(JP)(Disk 1 of 2)(Side A)",
        ]);
        assert!(
            suggest("Gradius (1987)(Konami)(Japan)(En).zip", &index_mixed, "why")
                .iter()
                .all(|one| !one.entry_name.contains("USA"))
        );
        let sides = suggest(
            "Gradius (1987)(Konami)(Japan)(Disk 1 of 2)(Side A).zip",
            &index_mixed,
            "why",
        );
        assert_eq!(sides.len(), 1, "{sides:#?}");
        assert_eq!(
            sides[0].entry_name,
            "Gradius (1987)(Konami)(JP)(Disk 1 of 2)(Side A)"
        );
        // Languages beside the same region are no contradiction.
        let index_eu = self::index(&["Gradius (1987)(Konami)(Europe)"]);
        assert_eq!(
            suggest(
                "Gradius (1987)(Konami)(Europe)(En,Fr,De).zip",
                &index_eu,
                "why"
            )
            .len(),
            1
        );
        // A file that names no region, revision or part is contradicted by none.
        assert_eq!(suggest("Gradius.zip", &index, "why").len(), 3);
    }

    #[test]
    fn a_proposed_name_is_always_a_usable_file_name() {
        let index = index(&[
            "Ys: Ancient Ys Vanished (1988)(Falcom)(JP)",
            "Ys I/II (1989)(Falcom)(JP)",
        ]);
        let likely = suggest(
            "Ys - Ancient Ys Vanished (1988)(Falcom)(JP).d88",
            &index,
            "why",
        );
        assert_eq!(likely.len(), 1, "{likely:#?}");
        assert_eq!(
            likely[0].proposed_name,
            "Ys- Ancient Ys Vanished (1988)(Falcom)(JP).d88"
        );
        let likely = suggest("Ys I-II (1989)(Falcom)(JP).d88", &index, "why");
        assert_eq!(likely.len(), 1, "{likely:#?}");
        assert_eq!(likely[0].proposed_name, "Ys I-II (1989)(Falcom)(JP).d88");
        assert_eq!(as_file_stem("..hidden"), "hidden");
    }

    #[test]
    fn a_game_never_checked_is_not_said_to_have_different_checksums() {
        let never = why_not_verified(&[], false);
        assert!(never.contains("Not checked"), "{never}");
        assert!(!never.contains("checksum"), "{never}");
        let earlier = why_not_verified(&[], true);
        assert!(earlier.contains("last checked"), "{earlier}");
    }

    #[test]
    fn a_suggestion_is_never_verification() {
        let index = index(&["Galaga (1988)(Namco)(JP)"]);
        let likely = suggest("Galaga (1988)(Namco)(JP).zip", &index, "why").remove(0);
        assert_eq!(likely.strength, Strength::Strong);
        assert!(!NameStanding::Suggested(likely).contents_verified());
    }
}
