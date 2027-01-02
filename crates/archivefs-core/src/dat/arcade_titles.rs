//! The full titles of arcade sets, from the installed arcade list.
//!
//! An arcade file keeps its short set name (the emulator finds it by that),
//! so the full title of the list is only ever the title EmuWiz shows. Found
//! by the set's name alone it is a suggestion: it proves nothing about the
//! file's contents. Reads the installed list; changes nothing.

use crate::emulator_environment::es_de_title_match::title_parts;
use std::cmp::Ordering;
use std::collections::{BTreeMap, HashMap, btree_map::Entry};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::catalogue_selection::{
    CatalogueInventoryInputs, FittingList, TogetherSaid, by_standing, fitting_lists,
    lists_out_of_reach, resolve_catalogue,
};
use super::configured_catalogues::ConfiguredCatalogue;
use super::model::{DatEcosystem, DatGameEntry};
use super::reaudit::ReauditCatalogues;
use super::rename_policy::system_keeps_file_names;
use super::rom_organisation::name_sources::{CandidateName, CandidateStatus, RuleRow};

/// The full titles of arcade sets, from every list that fits the system. Each
/// list adds the sets the ones before it do not know.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct ArcadeTitles {
    /// The lists' names, for the words beside a title.
    lists: Vec<String>,
    /// A set's title, the list it is from, and whether another list trusted
    /// alike gives the set another title.
    by_set: HashMap<String, (String, usize, bool)>,
    /// Lists that fit but could not be read now, by name.
    not_read: Vec<String>,
    /// Each set the lists call a version of another of the same name, and that
    /// other.
    original_of: BTreeMap<String, String>,
}

/// What the best list so far says a set is a version of, and its rank.
type Ranked<R> = (R, Option<String>);

/// A list to take titles from: its rank, name and games.
type RankedList<R> = (R, String, Vec<DatGameEntry>);

/// What the lists say of one set: each list's rank, its title and its place.
type Said<R> = Vec<(R, (String, usize))>;

impl ArcadeTitles {
    pub fn from_games(list: &str, games: &[DatGameEntry]) -> Self {
        Self::from_lists(vec![((), list.to_owned(), games.to_vec())])
    }

    fn from_lists<R: Ord + Copy>(lists: Vec<RankedList<R>>) -> Self {
        let mut names = Vec::new();
        let mut versions: BTreeMap<String, Ranked<R>> = BTreeMap::new();
        let mut said: HashMap<String, Said<R>> = HashMap::new();
        for (at, (rank, name, games)) in lists.into_iter().enumerate() {
            names.push(name);
            for game in games {
                let original = (game.clone_of.as_deref().map(str::trim))
                    .filter(|original| !original.is_empty() && *original != game.name)
                    .map(str::to_owned);
                match versions.entry(game.name.clone()) {
                    Entry::Vacant(new) => {
                        new.insert((rank, original));
                    }
                    Entry::Occupied(mut known) => {
                        let (best, said) = known.get_mut();
                        match rank.cmp(best) {
                            Ordering::Less => (*best, *said) = (rank, original),
                            Ordering::Equal if *said != original => *said = None,
                            _ => {}
                        }
                    }
                }
                let title = game.description.as_deref().unwrap_or_default().trim();
                // A list that repeats the short name gives no better title.
                if !title.is_empty() && title != game.name {
                    let title = (title.to_owned(), at);
                    said.entry(game.name).or_default().push((rank, title));
                }
            }
        }
        let letters = |title: &str| -> String {
            title
                .chars()
                .filter(|c| c.is_alphanumeric())
                .flat_map(char::to_lowercase)
                .collect()
        };
        let by_set: HashMap<String, (String, usize, bool)> = said
            .into_iter()
            .filter_map(|(set, answers)| {
                let together = by_standing(answers, |(a, _), (b, _)| letters(a) == letters(b));
                match together {
                    TogetherSaid::Nothing => None,
                    TogetherSaid::One((title, list)) => Some((set, (title, list, false))),
                    TogetherSaid::Contradict((title, list)) => Some((set, (title, list, true))),
                }
            })
            .collect();
        let original_of = versions
            .into_iter()
            .filter_map(|(set, (_, original))| Some((set, original?)))
            .filter(|(set, original)| {
                // A copy sold under another name has that name on its cover.
                let name = |set: &String| by_set.get(set).map(|(title, ..)| title_parts(title));
                matches!((name(set), name(original)), (Some(a), Some(b)) if a.title == b.title)
            })
            .collect();
        Self {
            lists: names,
            by_set,
            not_read: Vec::new(),
            original_of,
        }
    }

    /// The lists' own word on which sets are versions of which other, where
    /// they also give both the same name before any brackets. For
    /// each set the best list that has it is believed, and nothing where
    /// another one trusted alike says otherwise.
    pub fn original_of(&self) -> &BTreeMap<String, String> {
        &self.original_of
    }

    /// Whether every list that fits was read. If not, what is missing here
    /// says nothing about a set: ask again later.
    pub fn all_read(&self) -> bool {
        self.not_read.is_empty()
    }

    /// What the person should know about the lists, and whether it is why
    /// there are no titles at all.
    fn note(&self, platform: &str) -> Option<(String, bool)> {
        let none = self.by_set.is_empty();
        let not_read = self.not_read.join(", ");
        let words = match (none, self.all_read()) {
            (false, true) => return None,
            (false, false) => format!(
                "Not used for titles, because it could not be read: {not_read}. Open DAT \
                 Catalogues to see what is wrong."
            ),
            (true, false) => format!(
                "the {platform} list could not be read: {not_read}. Open DAT Catalogues to see \
                 what is wrong."
            ),
            (true, true) if self.lists.is_empty() => format!(
                "no {platform} list is in use. Add a MAME or FBNeo list under DAT Catalogues."
            ),
            (true, true) => format!("the {platform} list in use gives no full titles."),
        };
        Some((words, none))
    }

    /// The set's full title, to offer: [`ArcadeTitles::said_of`] says whether
    /// it may be set without asking.
    pub fn title_of(&self, set: &str) -> Option<&str> {
        self.said_of(set).map(|(title, _, _)| title)
    }

    /// The set's title, the list it is from, and whether another list trusted
    /// alike gives it another one.
    pub fn said_of(&self, set: &str) -> Option<(&str, &str, bool)> {
        let (title, list, doubt) = self.by_set.get(set)?;
        Some((title.as_str(), self.lists[*list].as_str(), *doubt))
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
                label: format!(
                    "catalogue {}, by the set's name",
                    self.said_of(set).map_or("", |(_, list, _)| list)
                ),
                status: CandidateStatus::SuggestionOnly,
                audited: None,
                disc_tracks: Vec::new(),
            },
        });
    }
}

/// What the lists in use are, and which system each was set to by whom, so
/// that they are read again only when one of these changed.
fn lists_mark(
    catalogues: &ReauditCatalogues,
    configured: &HashMap<String, ConfiguredCatalogue>,
) -> Vec<String> {
    let used = configured
        .values()
        .map(|list| format!("{}\0{:?}", list.source_id, list.sha256));
    let inputs = catalogues.inputs();
    let set = inputs.local_registry.entries().iter().map(|list| {
        let by = list.platform_provenance();
        format!("{}\0{:?}\0{by:?}\0{}", list.id, list.platform, list.enabled)
    });
    let mut mark: Vec<_> = used.chain(set).collect();
    mark.sort();
    mark
}

/// What the lists in use are, as text to keep.
pub fn lists_key(
    catalogues: &ReauditCatalogues,
    configured: &HashMap<String, ConfiguredCatalogue>,
) -> String {
    use sha2::{Digest, Sha256};
    let mut digest = Sha256::new();
    for list in lists_mark(catalogues, configured) {
        digest.update(format!("{list}\n"));
    }
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// What was read for one system: the lists in use then, its titles, and when
/// that was, if there are none or a list could not be read.
type Kept = HashMap<String, (Vec<String>, Arc<ArcadeTitles>, Option<Instant>)>;

/// How long "no usable list" is believed while the lists in use are the same.
const NONE_KEPT_FOR: Duration = Duration::from_secs(60);

/// Per system the words for the person, and whether they are why there are no
/// titles.
type Notes = HashMap<String, (String, bool)>;

/// What there is to say about a system's lists, as last found, and whether it
/// is why there are no titles. Apart from what was read, so that a page never
/// waits for a list being read.
static NOTES: Mutex<Option<Notes>> = Mutex::new(None);

fn note_of(platform: &str) -> Option<(String, bool)> {
    let notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    notes.as_ref()?.get(platform).cloned()
}

/// Why no full titles are known for this arcade system, for the person;
/// `None` while its lists give them or were not asked yet.
pub fn why_no_titles(platform: &str) -> Option<String> {
    note_of(platform)
        .filter(|(_, none)| *none)
        .map(|(why, _)| why)
}

/// Lists left out while others give this system's titles, for the person.
pub fn lists_left_out(platform: &str) -> Option<String> {
    note_of(platform)
        .filter(|(_, none)| !none)
        .map(|(why, _)| why)
}

fn take_note(platform: &str, note: Option<(String, bool)>) {
    let mut notes = NOTES.lock().unwrap_or_else(|e| e.into_inner());
    let notes = notes.get_or_insert_with(Default::default);
    match note {
        Some(note) => notes.insert(platform.to_owned(), note),
        None => notes.remove(platform),
    };
}

/// The settings that say which lists are in use could not be read.
pub fn lists_not_read<'a>(platforms: impl IntoIterator<Item = &'a String>) {
    for platform in platforms {
        let why = "EmuWiz could not read which catalogues are in use. Open DAT Catalogues to see \
                   what is wrong.";
        take_note(platform, Some((why.to_owned(), true)));
    }
}

/// The titles of a system's lists together. One that cannot be read never
/// takes away the titles of the others.
pub(super) fn read_titles(platform: &str, inputs: CatalogueInventoryInputs<'_>) -> ArcadeTitles {
    use super::catalogue_recognition::same_platform;
    let mut platform = platform;
    let mut lists = fitting_lists(platform, inputs);
    // The arcade lists name these systems' sets too. Laserdisc games are not
    // among them: theirs go by other short names, some of which are another
    // machine's in MAME.
    if lists.is_empty()
        && ["NeoGeo", "NeoGeo64"]
            .iter()
            .any(|own| same_platform(own, platform))
    {
        platform = "Arcade";
        lists = fitting_lists(platform, inputs);
    }
    // A list of one maker's discs fits the system too, but names discs, not
    // sets: it is not read for a set's title beside a list of the machines.
    let machines =
        |kind: DatEcosystem| matches!(kind, DatEcosystem::MAMEArcade | DatEcosystem::FBNeo);
    let of_machines = |list: &FittingList| {
        let kind = list.summary.ecosystem.confirmed();
        kind.is_some_and(|kind| machines(*kind))
    };
    if lists.iter().any(of_machines) {
        // One whose kind nobody knows cannot be read: it is named below.
        let unknown = |list: &FittingList| list.summary.ecosystem.confirmed().is_none();
        lists.retain(|list| of_machines(list) || unknown(list));
    }
    let mut not_read: Vec<String> = lists_out_of_reach(platform, inputs)
        .into_iter()
        .filter(|(_, kind)| kind.is_none_or(machines))
        .map(|(name, _)| name)
        .collect();
    let mut read = Vec::new();
    for list in &lists {
        match resolve_catalogue(&list.summary.reference, inputs) {
            Ok(found) => read.push((list.rank(), found.display_name, found.parsed.games)),
            Err(error) => {
                log::warn!("arcade titles: {platform}: a list was left out: {error}");
                not_read.push(list.summary.display_name.clone());
            }
        }
    }
    ArcadeTitles {
        not_read,
        ..ArcadeTitles::from_lists(read)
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
    let mark = lists_mark(catalogues, configured);
    let mut kept = KEPT.lock().unwrap_or_else(|e| e.into_inner());
    let kept = kept.get_or_insert_with(Default::default);
    if let Some((of, titles, none_since)) = kept.get(platform)
        && *of == mark
        && none_since.is_none_or(|since| since.elapsed() < NONE_KEPT_FOR)
    {
        return Arc::clone(titles);
    }
    let titles = Arc::new(read_titles(platform, catalogues.inputs()));
    let note = titles.note(platform);
    if let Some((why, _)) = &note {
        log::info!("arcade titles: {platform}: {why}");
    }
    let none_since = note.is_some().then(Instant::now);
    take_note(platform, note);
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

    /// Lists go together: each adds what the ones before it do not know, and
    /// only lists trusted alike can contradict each other, about one set.
    #[test]
    fn several_lists_add_to_each_other_and_only_equals_contradict() {
        let games = |titles: &[(&str, &str)]| -> Vec<DatGameEntry> {
            titles
                .iter()
                .map(|(name, title)| DatGameEntry {
                    name: (*name).into(),
                    description: Some((*title).into()),
                    ..Default::default()
                })
                .collect()
        };
        let first = || games(&[("both", "Both (World)"), ("mine", "Mine"), ("bare", "bare")]);
        let second = || {
            games(&[
                ("both", "Both - other words"),
                ("new", "New"),
                ("bare", "Bear"),
            ])
        };
        let merged = ArcadeTitles::from_lists(vec![
            (1, "second".to_owned(), second()),
            (0, "first".to_owned(), first()),
        ]);
        assert_eq!(
            merged.said_of("both"),
            Some(("Both (World)", "first", false))
        );
        assert_eq!(merged.said_of("mine"), Some(("Mine", "first", false)));
        assert_eq!(merged.said_of("new"), Some(("New", "second", false)));
        assert_eq!(merged.said_of("bare"), Some(("Bear", "second", false)));

        let equals = ArcadeTitles::from_lists(vec![
            (0, "first".to_owned(), first()),
            (0, "second".to_owned(), second()),
            (0, "third".to_owned(), games(&[("mine", "MINE!")])),
        ]);
        assert_eq!(
            equals.said_of("both"),
            Some(("Both (World)", "first", true))
        );
        assert_eq!(
            equals.said_of("mine"),
            Some(("Mine", "first", false)),
            "the same words"
        );
        assert_eq!(equals.said_of("new"), Some(("New", "second", false)));
    }

    #[test]
    fn of_several_lists_the_best_that_has_a_set_says_what_it_is_a_version_of() {
        let games = |sets: &[(&str, Option<&str>)]| -> Vec<DatGameEntry> {
            sets.iter()
                .map(|(name, original)| DatGameEntry {
                    name: (*name).into(),
                    clone_of: original.map(str::to_owned),
                    description: Some(match *name {
                        "renamed" => "Another Name (set 1)".into(),
                        set => format!("Made Up Machine (set {set})"),
                    }),
                    ..Default::default()
                })
                .collect()
        };
        let best = || games(&[("a", None), ("a2", Some("a")), ("own", None)]);
        let other = || {
            games(&[
                ("a2", Some("x")),
                ("own", Some("a")),
                ("new", Some("a")),
                ("renamed", Some("a")),
            ])
        };
        let of = |list: &ArcadeTitles, set: &str| list.original_of().get(set).cloned();
        for lists in [
            vec![
                (0, "best".to_owned(), best()),
                (1, "other".to_owned(), other()),
            ],
            vec![
                (1, "other".to_owned(), other()),
                (0, "best".to_owned(), best()),
            ],
        ] {
            let joined = ArcadeTitles::from_lists(lists);
            assert_eq!(of(&joined, "a2").as_deref(), Some("a"));
            assert_eq!(
                of(&joined, "own"),
                None,
                "the best list knows it as its own game"
            );
            assert_eq!(of(&joined, "new").as_deref(), Some("a"), "filled in");
            assert_eq!(of(&joined, "renamed"), None, "sold under another name");
        }
        let equals = ArcadeTitles::from_lists(vec![
            (0, "one".to_owned(), best()),
            (0, "two".to_owned(), other()),
        ]);
        assert_eq!(of(&equals, "a2"), None, "they contradict each other");
        assert_eq!(of(&equals, "new").as_deref(), Some("a"));
    }

    #[test]
    fn why_there_are_no_titles_is_kept_until_there_are() {
        let system = "Made-up arcade system".to_owned();
        assert_eq!(why_no_titles(&system), None);
        lists_not_read([&system]);
        assert!(why_no_titles(&system).is_some_and(|why| why.contains("DAT Catalogues")));
        take_note(&system, Some(("a list was left out".into(), false)));
        assert_eq!(why_no_titles(&system), None);
        assert!(lists_left_out(&system).is_some());
        take_note(&system, None);
        assert_eq!(lists_left_out(&system), None);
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
