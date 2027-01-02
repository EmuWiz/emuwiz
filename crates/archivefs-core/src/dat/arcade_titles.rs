//! The full titles of arcade sets, from the installed arcade list.
//!
//! An arcade file keeps its short set name (the emulator finds it by that),
//! so the full title of the list is only ever the title EmuWiz shows. Found
//! by the set's name alone it is a suggestion: it proves nothing about the
//! file's contents. Reads the installed list; changes nothing.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::catalogue_selection::{
    CatalogueInventoryInputs, CatalogueRef, CatalogueResolveError, InstalledCatalogueSummary,
    resolve_catalogue, resolve_catalogue_for_platform,
};
use super::configured_catalogues::ConfiguredCatalogue;
use super::model::{DatEcosystem, DatGameEntry};
use super::reaudit::ReauditCatalogues;
use super::rename_policy::system_keeps_file_names;
use super::rom_organisation::name_sources::{CandidateName, CandidateStatus, RuleRow};

/// Every set of one list with its full title.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ArcadeTitles {
    /// The list's name, for the words beside a title.
    pub list: String,
    by_set: HashMap<String, String>,
}

impl ArcadeTitles {
    pub fn from_games(list: &str, games: &[DatGameEntry]) -> Self {
        let by_set = games
            .iter()
            .filter_map(|game| {
                let title = game.description.as_deref()?.trim();
                // A list that repeats the short name gives no better title.
                (!title.is_empty() && title != game.name)
                    .then(|| (game.name.clone(), title.to_owned()))
            })
            .collect();
        Self {
            list: list.to_owned(),
            by_set,
        }
    }

    pub fn title_of(&self, set: &str) -> Option<&str> {
        self.by_set.get(set).map(String::as_str)
    }

    /// Gives an arcade row its full title. A row whose contents were verified
    /// as this very set keeps that proof; any other gets a suggestion. A
    /// short set name is never left as a title to change to.
    pub fn name_row(&self, row: &mut RuleRow) {
        let Some(set) = row.source.file_stem().and_then(|stem| stem.to_str()) else {
            return;
        };
        let title = self.title_of(set);
        // A name from the catalogue is the short set name again. What the
        // person's own rule or answer made stays.
        if row.proposed == row.agreed {
            row.proposed = None;
        }
        let verified = row
            .agreed
            .take()
            .filter(|found| found.stem == set && found.status == CandidateStatus::Applicable);
        row.agreed = title.map(|title| match verified {
            Some(found) => CandidateName {
                stem: title.to_owned(),
                ..found
            },
            None => CandidateName {
                stem: title.to_owned(),
                label: format!("catalogue {}, by the set's name", self.list),
                status: CandidateStatus::SuggestionOnly,
                audited: None,
                disc_tracks: Vec::new(),
            },
        });
    }
}

/// What the lists in use are, so that a list is read again only when one of
/// them changed.
fn lists_mark(configured: &HashMap<String, ConfiguredCatalogue>) -> Vec<(String, Option<String>)> {
    let mut mark: Vec<_> = configured
        .values()
        .map(|list| (list.source_id.clone(), list.sha256.clone()))
        .collect();
    mark.sort();
    mark
}

/// What the lists in use are, as text to keep.
pub fn lists_key(configured: &HashMap<String, ConfiguredCatalogue>) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for (list, sha256) in lists_mark(configured) {
        digest.update(format!("{list}\0{}\n", sha256.unwrap_or_default()));
    }
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What was read for one system: the lists in use then, its titles, and for a
/// system with no one usable list, when that was found.
type Kept = HashMap<
    String,
    (
        Vec<(String, Option<String>)>,
        Arc<ArcadeTitles>,
        Option<Instant>,
    ),
>;

/// How long "no usable list" is believed while the lists in use are the same.
const NONE_KEPT_FOR: Duration = Duration::from_secs(60);

/// Why a system's sets have no full titles to show, as last found. Apart from
/// what was read, so that a page never waits for a list being read.
static WHY_NONE: Mutex<Option<HashMap<String, String>>> = Mutex::new(None);

/// Why no full titles are known for this arcade system, for the person;
/// `None` while its list gives them or was not asked yet.
pub fn why_no_titles(platform: &str) -> Option<String> {
    let why = WHY_NONE.lock().unwrap_or_else(|e| e.into_inner());
    why.as_ref()?.get(platform).cloned()
}

fn note_why(platform: &str, why: Option<String>) {
    let mut kept = WHY_NONE.lock().unwrap_or_else(|e| e.into_inner());
    let kept = kept.get_or_insert_with(Default::default);
    match why {
        Some(why) => kept.insert(platform.to_owned(), why),
        None => kept.remove(platform),
    };
}

/// The settings that say which lists are in use could not be read.
pub fn lists_not_read<'a>(platforms: impl IntoIterator<Item = &'a String>) {
    for platform in platforms {
        let why = "EmuWiz could not read which catalogues are in use. Open DAT Catalogues to see \
                   what is wrong.";
        note_why(platform, Some(why.to_owned()));
    }
}

/// Which of several lists for an arcade system names its sets: the list of
/// the machines. Lists of one maker's discs fit the system too, but name
/// discs. Of several machine lists the one the person set counts, then MAME's;
/// two that are equally good are for the person to choose between.
fn machine_list<'a>(
    candidates: &[(&'a InstalledCatalogueSummary, Option<DatEcosystem>)],
) -> Option<&'a CatalogueRef> {
    let of = |wanted: &[DatEcosystem], mine: bool| -> Vec<&'a CatalogueRef> {
        candidates
            .iter()
            .filter(|(_, from)| from.is_some_and(|from| wanted.contains(&from)))
            .filter(|(list, _)| {
                !mine || list.platform_origin == super::sources::PlatformProvenance::ChosenByPerson
            })
            .map(|(list, _)| &list.reference)
            .collect()
    };
    let machines = [DatEcosystem::MAMEArcade, DatEcosystem::FBNeo];
    [
        of(&machines, false),
        of(&machines, true),
        of(&machines[..1], false),
    ]
    .into_iter()
    .find_map(|lists| match lists.as_slice() {
        [one] => Some(*one),
        _ => None,
    })
}

/// Whose list this is. A list the person added does not say so in its
/// summary: its checked header does, or the list itself.
fn ecosystem_of(
    list: &InstalledCatalogueSummary,
    lists: CatalogueInventoryInputs<'_>,
) -> Option<DatEcosystem> {
    let header = || {
        let CatalogueRef::Local { source_id } = &list.reference else {
            return None;
        };
        let entries = lists.local_registry.entries();
        let entry = entries.iter().find(|entry| entry.id == *source_id)?;
        entry.health.current_header()?.ecosystem
    };
    list.ecosystem
        .confirmed()
        .copied()
        .or_else(header)
        .or_else(|| Some(resolve_catalogue(&list.reference, lists).ok()?.ecosystem))
}

/// The titles of a system's one list, or why there are none.
pub(super) fn read_titles(
    platform: &str,
    lists: CatalogueInventoryInputs<'_>,
) -> Result<ArcadeTitles, String> {
    let list = match resolve_catalogue_for_platform(platform, lists) {
        Err(CatalogueResolveError::MultipleCandidates { candidates, .. }) => {
            let known: Vec<_> = candidates
                .iter()
                .map(|list| (list, ecosystem_of(list, lists)))
                .collect();
            let Some(list) = machine_list(&known) else {
                return Err(format!(
                    "{} {platform} lists are in use and none of them is the one list of its \
                     machines. Under DAT Catalogues, keep one MAME or FBNeo list for {platform}.",
                    candidates.len()
                ));
            };
            resolve_catalogue(list, lists)
        }
        other => other,
    };
    match list {
        Ok(list) => Ok(ArcadeTitles::from_games(
            &list.display_name,
            &list.parsed.games,
        )),
        Err(CatalogueResolveError::NoCatalogueForPlatform { .. }) => Err(format!(
            "no {platform} list is in use. Add a MAME or FBNeo list under DAT Catalogues."
        )),
        Err(error) => {
            log::warn!("arcade titles: {platform}: {error}");
            Err(format!(
                "the {platform} list could not be read. Open DAT Catalogues to see what is wrong."
            ))
        }
    }
}

/// The titles of an arcade system's list; none when it has no usable list,
/// which [`why_no_titles`] then says. An arcade list is large: it is read once and kept
/// until the lists in use change. Call it on a worker.
pub fn titles_for(
    platform: &str,
    catalogues: &ReauditCatalogues,
    configured: &HashMap<String, ConfiguredCatalogue>,
) -> Arc<ArcadeTitles> {
    static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
    if !system_keeps_file_names(Some(platform)) {
        return Arc::default();
    }
    let mark = lists_mark(configured);
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let kept = kept.get_or_insert_with(Default::default);
    if let Some((of, titles, none_since)) = kept.get(platform)
        && *of == mark
        && none_since.is_none_or(|since| since.elapsed() < NONE_KEPT_FOR)
    {
        return Arc::clone(titles);
    }
    let (titles, none_since) = match read_titles(platform, catalogues.inputs()) {
        Ok(titles) => {
            note_why(platform, None);
            (Arc::new(titles), None)
        }
        Err(why) => {
            log::info!("arcade titles: none for {platform}: {why}");
            note_why(platform, Some(why));
            (Arc::default(), Some(Instant::now()))
        }
    };
    kept.insert(platform.to_owned(), (mark, Arc::clone(&titles), none_since));
    titles
}

/// Whether `path`'s row is one [`ArcadeTitles::name_row`] is for.
pub fn is_arcade_row(row: &RuleRow) -> bool {
    use super::rom_organisation::name_sources::{ARCADE_KEEPS_ITS_NAME_ROW, ARCADE_SET_NAMED_ROW};
    row.preview
        .as_ref()
        .err()
        .is_some_and(|why| why == ARCADE_SET_NAMED_ROW || why == ARCADE_KEEPS_ITS_NAME_ROW)
}

/// Gives the arcade rows of a preview their full titles. `platform_of` says
/// which system a game is in. Every arcade row goes through here, also with no
/// list to ask: the short set name its check proved is never a title to
/// change to, and would otherwise be offered in place of a better one.
pub fn name_rows<'a>(
    rows: &mut [RuleRow],
    platform_of: impl Fn(&Path) -> Option<&'a str>,
    catalogues: Option<&ReauditCatalogues>,
    configured: &HashMap<String, ConfiguredCatalogue>,
) {
    // Asked once per system: what the lists in use are is worked out from all
    // of them, far too much to do again for every game.
    let mut titles: HashMap<&str, Arc<ArcadeTitles>> = HashMap::new();
    for row in rows.iter_mut().filter(|row| is_arcade_row(row)) {
        match platform_of(&row.source).zip(catalogues) {
            Some((platform, lists)) => titles
                .entry(platform)
                .or_insert_with(|| titles_for(platform, lists, configured))
                .name_row(row),
            None => ArcadeTitles::default().name_row(row),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dat::rom_organisation::name_sources::ARCADE_SET_NAMED_ROW;

    /// Lists of arcade discs beside the list of the machines never mean "no
    /// titles": the machine list counts, and the person's own before others.
    #[test]
    fn of_several_arcade_lists_the_machine_list_names_the_sets() {
        use crate::dat::catalogue_selection::{
            CatalogueAvailability, CatalogueCapabilities, CatalogueProvenance, CatalogueStore,
            EvidenceValue,
        };
        use crate::dat::sources::PlatformProvenance;
        let list = |id: &str, from: DatEcosystem, mine: bool| InstalledCatalogueSummary {
            reference: CatalogueRef::local(id.to_owned()),
            store: CatalogueStore::LocalRegistry,
            display_name: id.to_owned(),
            platform: EvidenceValue::Assigned("Arcade".into()),
            platform_origin: if mine {
                PlatformProvenance::ChosenByPerson
            } else {
                PlatformProvenance::NotSet
            },
            ecosystem: EvidenceValue::Confirmed(from),
            variant: EvidenceValue::Unknown,
            revision: None,
            imported_or_retrieved_at: None,
            content_sha256: None,
            provenance: CatalogueProvenance::UserRegistered,
            availability: CatalogueAvailability::Ready,
            enabled: true,
            capabilities: CatalogueCapabilities::NONE,
            technical_path: None,
        };
        let discs = || {
            vec![
                list("discs a", DatEcosystem::Redump, false),
                list("discs b", DatEcosystem::Redump, true),
            ]
        };
        let with = |more: Vec<InstalledCatalogueSummary>| {
            let mut all = discs();
            all.extend(more);
            let known: Vec<_> = all
                .iter()
                .map(|list| (list, list.ecosystem.confirmed().copied()))
                .collect();
            machine_list(&known).cloned()
        };
        let mame = |id: &str, mine| list(id, DatEcosystem::MAMEArcade, mine);
        let fbneo = |id: &str, mine| list(id, DatEcosystem::FBNeo, mine);
        let is = |id: &str| Some(CatalogueRef::local(id.to_owned()));
        assert_eq!(with(vec![mame("m", false)]), is("m"));
        assert_eq!(with(vec![mame("m", false), fbneo("f", true)]), is("f"));
        assert_eq!(with(vec![mame("m", false), fbneo("f", false)]), is("m"));
        assert_eq!(with(vec![mame("m", false), mame("n", true)]), is("n"));
        // Nothing tells these apart: the person is told, nothing is guessed.
        assert_eq!(with(vec![mame("m", false), mame("n", false)]), None);
        assert_eq!(with(Vec::new()), None);
    }

    #[test]
    fn why_there_are_no_titles_is_kept_until_there_are() {
        let system = "Made-up arcade system".to_owned();
        assert_eq!(why_no_titles(&system), None);
        lists_not_read([&system]);
        assert!(why_no_titles(&system).is_some_and(|why| why.contains("DAT Catalogues")));
        note_why(&system, None);
        assert_eq!(why_no_titles(&system), None);
    }

    fn list() -> ArcadeTitles {
        let game = |name: &str, title: Option<&str>| DatGameEntry {
            name: name.into(),
            description: title.map(str::to_owned),
            ..Default::default()
        };
        ArcadeTitles::from_games(
            "Test arcade list",
            &[
                game("madeup", Some("Made Up Machine (World, set 1)")),
                game("madeupa", Some("Made Up Machine (World, set 2)")),
                game("plain", Some("plain")),
                game("silent", None),
            ],
        )
    }

    fn row(set: &str, agreed: Option<CandidateName>) -> RuleRow {
        RuleRow {
            source: format!("/g/arcade/{set}.zip").into(),
            title: set.into(),
            current: format!("{set}.zip"),
            proposed: agreed.clone(),
            candidates: Vec::new(),
            agreed,
            refusal: None,
            preview: Err(ARCADE_SET_NAMED_ROW.into()),
        }
    }

    #[test]
    fn a_set_gets_its_own_full_title_as_a_suggestion_and_its_file_name_stays() {
        let mut first = row("madeup", None);
        let mut second = row("madeupa", None);
        list().name_row(&mut first);
        list().name_row(&mut second);
        let title = |row: &RuleRow| row.agreed.as_ref().map(|c| (c.stem.clone(), c.status));
        assert_eq!(
            title(&first),
            Some((
                "Made Up Machine (World, set 1)".into(),
                CandidateStatus::SuggestionOnly
            ))
        );
        // Two versions of one machine stay two different titles.
        assert_ne!(title(&first), title(&second));
        assert_eq!(first.current, "madeup.zip");
        assert!(first.preview.is_err() && first.proposed.is_none());
    }

    #[test]
    fn a_verified_set_keeps_its_proof_and_a_short_name_is_never_a_title() {
        let proved = |stem: &str| CandidateName {
            stem: stem.into(),
            label: "catalogue Test arcade list".into(),
            status: CandidateStatus::Applicable,
            audited: None,
            disc_tracks: Vec::new(),
        };
        let mut verified = row("madeup", Some(proved("madeup")));
        list().name_row(&mut verified);
        let agreed = verified.agreed.expect("title");
        assert_eq!(agreed.status, CandidateStatus::Applicable);
        assert_eq!(agreed.stem, "Made Up Machine (World, set 1)");
        // Verified as ANOTHER set: nothing proves this set's own title.
        let mut other = row("madeup", Some(proved("madeupa")));
        list().name_row(&mut other);
        assert_eq!(
            other.agreed.expect("title").status,
            CandidateStatus::SuggestionOnly
        );
        // No usable list at all: a better title is not offered back to the
        // short name, and what the person's own rule made is left alone.
        let mut rows = [
            row("madeup", Some(proved("madeup"))),
            row("madeup", Some(proved("madeup"))),
        ];
        rows[1].proposed = Some(proved("My own title"));
        name_rows(&mut rows, |_| None, None, &HashMap::new());
        assert!(rows.iter().all(|row| row.agreed.is_none()));
        assert!(rows[0].proposed.is_none());
        assert_eq!(rows[1].proposed, Some(proved("My own title")));
        for set in ["plain", "silent", "unknown"] {
            let mut none = row(set, Some(proved(set)));
            list().name_row(&mut none);
            assert!(none.agreed.is_none() && none.proposed.is_none(), "{set}");
        }
    }
}
