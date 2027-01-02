//! Whether checking one game again can say anything new.
use super::*;
use crate::PersistedArchive;
use crate::dat::catalogue_selection::{
    CatalogueInventoryInputs, CatalogueRef, list_installed_catalogues, managed_dat_audit_source_id,
    resolve_catalogue_for_platform,
};

/// What every list of the game's system already answered about the file as it
/// is now. Checking it again would give the same answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AnsweredBefore {
    /// `YYYY-MM-DD` of the latest of these checks.
    pub date: String,
    /// How many lists were asked, and the name of the only one.
    pub lists: usize,
    pub only_list: Option<String>,
    /// The saved reason when a list left it undecided; `None`: in no list.
    pub undecided: Option<String>,
}

/// `Some` only when neither the file nor the lists of its system changed since
/// the last check, by the rules an automatic run has for reading a game again.
/// Looks at the file's metadata and reads lists, never the game's content.
pub fn answered_before(
    database: &Database,
    inputs: CatalogueInventoryInputs<'_>,
    game: &PersistedArchive,
) -> crate::Result<Option<AnsweredBefore>> {
    AnsweredLookup::new(database, inputs)?.get(game)
}

type KnownLists = Option<std::rc::Rc<SystemLists>>;

/// The usable lists of one system, and every configured list of it.
struct SystemLists {
    catalogues: HashMap<String, ConfiguredCatalogue>,
    choice: Choice,
}

/// [`answered_before`] for many games: the notes, and the lists of each
/// system, are read once.
pub struct AnsweredLookup<'a> {
    database: &'a Database,
    inputs: CatalogueInventoryInputs<'a>,
    notes: HashMap<i64, Vec<crate::database::DatRecheckAttempt>>,
    /// By system, and whether for its packages. `None`: no usable list.
    systems: std::cell::RefCell<HashMap<(&'static str, bool), KnownLists>>,
    before_dim: std::cell::OnceCell<std::collections::HashSet<(i64, String, String)>>,
    rules: RuleDates,
}

impl<'a> AnsweredLookup<'a> {
    pub fn new(
        database: &'a Database,
        inputs: CatalogueInventoryInputs<'a>,
    ) -> crate::Result<Self> {
        let mut notes: HashMap<i64, Vec<_>> = HashMap::new();
        for note in database.dat_recheck_attempts()? {
            notes.entry(note.archive_id).or_default().push(note);
        }
        Ok(Self {
            database,
            inputs,
            notes,
            systems: Default::default(),
            before_dim: Default::default(),
            rules: RuleDates::read(database.path()),
        })
    }

    fn lists_of(&self, platform: &'static str, packages: bool) -> Option<std::rc::Rc<SystemLists>> {
        let key = (platform, packages);
        if let Some(known) = self.systems.borrow().get(&key) {
            return known.clone();
        }
        let found = system_lists(self.inputs, platform, packages).map(std::rc::Rc::new);
        self.systems.borrow_mut().insert(key, found.clone());
        found
    }

    /// What was already answered about this game (see [`answered_before`]).
    pub fn get(&self, game: &PersistedArchive) -> crate::Result<Option<AnsweredBefore>> {
        let database = self.database;
        let Some(platform) = game
            .platform
            .as_deref()
            .and_then(crate::canonical_platform_for_alias)
            .filter(|_| game.last_verified_missing_at.is_none())
        else {
            return Ok(None);
        };
        let saved = database.library_dat_identities_for_item(game.id)?;
        let of_the_set = database.catalogue_set_no_match_for(game.id)?;
        let notes: Vec<_> = self
            .notes
            .get(&game.id)
            .into_iter()
            .flatten()
            .filter(|note| note.path == game.absolute_path)
            .filter(|note| !self.rules.outdated_note(platform, note))
            .collect();
        if saved.is_empty() && of_the_set.is_none() && notes.is_empty() {
            return Ok(None);
        }

        let packages = super::asks_package_lists(platform, &game.absolute_path);
        let Some(lists) = self.lists_of(platform, packages) else {
            return Ok(None);
        };
        let SystemLists { catalogues, choice } = &*lists;

        let day = |time: &str| time.chars().take(10).collect::<String>();
        let now_unix = crate::retroachievements::now_unix_seconds();
        let settled = |source: &str, digest: &str| {
            notes
                .iter()
                .find(|note| note.dat_source_id == source)
                .filter(|note| {
                    prior_attempt(note, Some(digest), &game.absolute_path, now_unix)
                        == Some(PriorAttempt::Settled)
                })
        };
        if !choice.pool.is_empty() {
            let answer = |date: &str, undecided| AnsweredBefore {
                date: day(date),
                lists: choice.pool.len(),
                only_list: None,
                undecided,
            };
            if let Some(record) = of_the_set.filter(|record| {
                record.holds(
                    &game.absolute_path,
                    game.size_bytes,
                    platform,
                    &choice.sha256,
                    false,
                ) && !self.rules.outdated(
                    &Earlier {
                        platform,
                        path: &game.absolute_path,
                        answer: Answer::InNoList,
                    },
                    &record.checked_at,
                )
            }) {
                return Ok(Some(answer(&record.checked_at, None)));
            }
            if let Some(note) = settled(&choice.source_id, &choice.sha256) {
                return Ok(Some(answer(&note.attempted_at, Some(note.reason.clone()))));
            }
        }

        // List by list, as a check of this one game asks them.
        let before_dim = match self.before_dim.get() {
            Some(known) => known,
            None => {
                let read = database.unlisted_before_raw_disks_as_dim()?;
                self.before_dim.get_or_init(|| read)
            }
        };
        let rows = database.saved_dat_evidence_status_for(catalogues, game.id)?;
        let one = [(
            &choice.source_id,
            &choice.name,
            &choice.sha256,
            &choice.kinds,
        )];
        let lists: Vec<_> = if choice.pool.is_empty() {
            one.to_vec()
        } else {
            let pool = choice.pool.iter();
            pool.map(|c| (&c.source_id, &c.display_name, &c.sha256, &c.kinds))
                .collect()
        };
        let mut asked = Vec::new();
        let mut undecided = None;
        for (source, name, sha256, kinds) in lists {
            let digest = crate::dat::dim_contents::answer_digest(platform, sha256);
            if let Some(row) = rows.iter().find(|row| row.dat_source_id == *source) {
                if row.status != SavedDatEvidenceStatus::Current
                    || before_dim.contains(&(game.id, source.clone(), sha256.clone()))
                {
                    return Ok(None);
                }
                match row.saved_verdict.as_str() {
                    "no_match" => {}
                    "no_usable_evidence" => undecided = Some(NO_USABLE_EVIDENCE.to_string()),
                    _ => return Ok(None),
                }
                asked.push((day(&row.audited_at), name));
            } else if let Some(note) = settled(source, &digest) {
                undecided = Some(note.reason.clone());
                asked.push((day(&note.attempted_at), name));
            } else if !no_catalogue_lists_kind(&game.absolute_path, kinds, None) {
                return Ok(None);
            }
        }
        let Some(date) = asked.iter().map(|(date, _)| date.clone()).max() else {
            return Ok(None);
        };
        Ok(Some(AnsweredBefore {
            date,
            lists: asked.len(),
            only_list: match &asked[..] {
                [(_, name)] => Some(name.to_string()),
                _ => None,
            },
            undecided,
        }))
    }
}

/// Reads the lists of `platform` (or those its packages are compared with),
/// never all of them.
fn system_lists(
    inputs: CatalogueInventoryInputs<'_>,
    platform: &str,
    packages: bool,
) -> Option<SystemLists> {
    let here = |system: &crate::dat::catalogue_selection::EvidenceValue<String>| {
        // The rule the check itself finds a system's lists by.
        system
            .confirmed()
            .is_some_and(|name| crate::dat::catalogue_selection::platform_matches(name, platform))
    };
    let wanted: std::collections::HashSet<String> = list_installed_catalogues(inputs)
        .iter()
        .filter(|row| {
            row.enabled
                && (here(&row.platform)
                    // A package may be in another PlayStation's list too.
                    || (packages
                        && crate::dat::catalogue_recognition::playstation_package_list(
                            &row.display_name,
                        )
                        .is_some()))
        })
        .map(|row| match &row.reference {
            CatalogueRef::Local { source_id, .. } => source_id.clone(),
            CatalogueRef::ManagedCurrent { source_id, .. } => {
                managed_dat_audit_source_id(source_id)
            }
        })
        .collect();
    let catalogues =
        crate::dat::configured_catalogues::configured_catalogues_among(inputs, Some(&wanted));
    let resolve = |source: &str| {
        crate::dat::configured_catalogues::resolve_configured_catalogue_in(
            &catalogues,
            source,
            inputs,
        )
    };
    let for_platform = |name: &str| resolve_catalogue_for_platform(name, inputs);
    let mut choice = catalogues_for(
        platform,
        &catalogues,
        &for_platform,
        &resolve,
        &mut Vec::new(),
        None,
        None,
    );
    if packages {
        choice = super::with_package_lists(platform, choice, &catalogues, &resolve, None, None);
    }
    let choice = choice.ok()?;
    Some(SystemLists { catalogues, choice })
}
