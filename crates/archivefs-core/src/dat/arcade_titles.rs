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

use super::configured_catalogues::ConfiguredCatalogue;
use super::model::DatGameEntry;
use super::reaudit::ReauditCatalogues;
use super::rename_policy::system_keeps_file_names;
use super::rom_organisation::name_sources::{CandidateName, CandidateStatus, RuleRow};

/// Every set of one list with its full title.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ArcadeTitles {
    /// The list's name, for the words beside a title.
    pub list: String,
    by_set: HashMap<String, String>,
    /// Each set the list calls a version of another, and that other.
    original_of: std::collections::BTreeMap<String, String>,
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
        let original_of = games
            .iter()
            .filter_map(|game| {
                let original = game.clone_of.as_deref()?.trim();
                (!original.is_empty() && original != game.name)
                    .then(|| (game.name.clone(), original.to_owned()))
            })
            .collect();
        Self {
            list: list.to_owned(),
            by_set,
            original_of,
        }
    }

    /// The list's own word on which sets are versions of which other.
    pub fn original_of(&self) -> &std::collections::BTreeMap<String, String> {
        &self.original_of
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

/// The titles of an arcade system's list; none when it has no list in use, or
/// several that fit it. An arcade list is large: it is read once and kept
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
    let (titles, none_since) = match catalogues.for_platform(platform) {
        Ok(list) => (
            Arc::new(ArcadeTitles::from_games(
                &list.display_name,
                &list.parsed.games,
            )),
            None,
        ),
        Err(_) => (Arc::default(), Some(Instant::now())),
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
