//! Per-game provider results, suggestions and the user's corrections.
//!
//! One JSON file per game under `<engine root>/games/`. Each provider's
//! answer is kept separately with where it came from, when, and how it was
//! matched; nothing is merged on disk. What a screen shows is computed from
//! these records by [`resolve_game`], so changing the provider priority
//! changes the result without fetching anything again.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::assets::AssetCache;
use super::evidence::{GameKey, MatchBasis, VerifiedName, title_key};
use super::policy::ProviderPolicy;
use super::provider::AssetReference;
use crate::metadata_aggregation::{
    AggregationInput, ArtworkCandidate, AssetKind, MetadataCandidate, MetadataField, Provenance,
    Provider, ProviderStatus, ResolvedMetadata, SourceClass, resolve_with_priority,
};

pub const GAMES_DIRECTORY_NAME: &str = "games";
pub const RECORD_FORMAT_VERSION: u32 = 1;
const MAX_RECORD_BYTES: u64 = 4 * 1024 * 1024;
/// Fields a provider may never supply over a verified catalogue identity.
pub const IDENTITY_FIELDS: [MetadataField; 3] = [
    MetadataField::Title,
    MetadataField::Platform,
    MetadataField::Region,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum RecordState {
    /// Matched by proven evidence; used.
    Accepted,
    /// Not proven; shown for review, not used.
    Suggested { reason: String },
    /// A suggestion the user confirmed; used, and kept across refreshes.
    Confirmed { at_unix_seconds: u64 },
    /// A suggestion the user dismissed; never used and not offered again.
    Dismissed { at_unix_seconds: u64 },
}

impl RecordState {
    pub fn is_used(&self) -> bool {
        matches!(self, Self::Accepted | Self::Confirmed { .. })
    }
}

/// One provider's answer for one game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderRecord {
    pub provider_game_id: Option<String>,
    /// The provider's own title, kept for comparison and review. It is only
    /// ever shown as the game's title when nothing stronger names the game.
    pub title: Option<String>,
    pub fetched_at_unix_seconds: u64,
    pub basis: MatchBasis,
    #[serde(flatten)]
    pub state: RecordState,
    #[serde(default)]
    pub fields: BTreeMap<MetadataField, String>,
    #[serde(default)]
    pub assets: Vec<AssetReference>,
}

/// What a provider was asked for.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AskedFor {
    #[serde(default)]
    pub fields: BTreeSet<MetadataField>,
    #[serde(default)]
    pub assets: BTreeSet<AssetKind>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualField {
    pub value: String,
    pub set_at_unix_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManualAsset {
    /// A picture or document the user chose. Read in place, never copied,
    /// moved or changed.
    pub path: PathBuf,
    pub set_at_unix_seconds: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameRecord {
    pub format_version: u32,
    pub key: GameKey,
    #[serde(default)]
    pub providers: BTreeMap<Provider, ProviderRecord>,
    /// When each provider last answered "not found".
    #[serde(default)]
    pub not_found: BTreeMap<Provider, u64>,
    /// What a provider was asked for when its answer (or "not found") came
    /// from a search for less than it offers. An answer without an entry was
    /// asked for everything.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub asked_for: BTreeMap<Provider, AskedFor>,
    /// The verified identity the providers were last asked about. When it
    /// changes, what was held or not found is looked at again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub looked_up_as: Option<String>,
    /// Other providers' ids for this game, learned from a hash lookup.
    #[serde(default)]
    pub provider_ids: BTreeMap<Provider, String>,
    /// Ids the user rejected by dismissing the result they led to. They are
    /// never learned again from a hash lookup. See [`GameRecord::dismiss`].
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub dismissed_provider_ids: BTreeMap<Provider, BTreeSet<String>>,
    #[serde(default)]
    pub manual_fields: BTreeMap<MetadataField, ManualField>,
    #[serde(default)]
    pub manual_assets: BTreeMap<AssetKind, ManualAsset>,
    /// Corrections that met a different correction of the same field when
    /// two records of one game were reconciled ([`GameRecord::absorb`]).
    /// Kept, never applied, and shown for the user to choose between.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub manual_field_conflicts: BTreeMap<MetadataField, Vec<ManualField>>,
    /// Chosen pictures that met a different choice of the same kind.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub manual_asset_conflicts: BTreeMap<AssetKind, Vec<ManualAsset>>,
    /// Confirmed or dismissed results that met a different review of the
    /// same provider.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub review_conflicts: BTreeMap<Provider, Vec<ProviderRecord>>,
}

/// What reconciling a game's path record into its hash record did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reconciled {
    /// A record stored under the game's path was merged in and retired.
    pub merged: bool,
    /// User choices now waiting to be resolved (fields, artwork kinds and
    /// provider reviews that both records chose differently).
    pub conflicts: usize,
}

fn is_reviewed(state: &RecordState) -> bool {
    matches!(
        state,
        RecordState::Confirmed { .. } | RecordState::Dismissed { .. }
    )
}

/// The same review: same provider game, and both confirmed or both
/// dismissed (when it happened does not matter).
fn same_review(a: &ProviderRecord, b: &ProviderRecord) -> bool {
    a.provider_game_id == b.provider_game_id
        && std::mem::discriminant(&a.state) == std::mem::discriminant(&b.state)
}

/// Adds `theirs` as the choice for `key` when there is none; otherwise keeps
/// the current choice and, when `theirs` differs, keeps it as a conflict
/// (once). Never overwrites either.
fn merge_choice<K: Ord + Copy, V>(
    active: &mut BTreeMap<K, V>,
    conflicts: &mut BTreeMap<K, Vec<V>>,
    key: K,
    theirs: V,
    same: impl Fn(&V, &V) -> bool,
) {
    match active.get(&key) {
        None => {
            active.insert(key, theirs);
        }
        Some(mine) if same(mine, &theirs) => {}
        Some(_) => {
            let list = conflicts.entry(key).or_default();
            if !list.iter().any(|kept| same(kept, &theirs)) {
                list.push(theirs);
            }
        }
    }
}

impl GameRecord {
    pub fn new(key: GameKey) -> Self {
        Self {
            format_version: RECORD_FORMAT_VERSION,
            key,
            providers: BTreeMap::new(),
            not_found: BTreeMap::new(),
            asked_for: BTreeMap::new(),
            looked_up_as: None,
            provider_ids: BTreeMap::new(),
            dismissed_provider_ids: BTreeMap::new(),
            manual_fields: BTreeMap::new(),
            manual_assets: BTreeMap::new(),
            manual_field_conflicts: BTreeMap::new(),
            manual_asset_conflicts: BTreeMap::new(),
            review_conflicts: BTreeMap::new(),
        }
    }

    /// Choices waiting for the user: conflicting corrections, pictures and
    /// reviews.
    pub fn conflict_count(&self) -> usize {
        self.manual_field_conflicts.len()
            + self.manual_asset_conflicts.len()
            + self.review_conflicts.len()
    }

    /// Merges another record of the same game into this one (the game's
    /// record under its path, when the game has since gained a content
    /// hash). Everything the user decided in either is kept: corrections,
    /// chosen pictures, confirmed and dismissed results, rejected ids. Where
    /// both chose differently for the same field, kind or provider, this
    /// record's choice stays in use and the other is kept as a conflict for
    /// the user to resolve; neither is lost. Provider answers and ids from
    /// `other` only fill gaps. Merging the same record again changes
    /// nothing.
    pub fn absorb(&mut self, other: GameRecord) {
        let GameRecord {
            providers,
            not_found,
            mut asked_for,
            provider_ids,
            dismissed_provider_ids,
            manual_fields,
            manual_assets,
            manual_field_conflicts,
            manual_asset_conflicts,
            review_conflicts,
            ..
        } = other;
        let same_field = |a: &ManualField, b: &ManualField| a.value == b.value;
        for (field, theirs) in manual_fields.into_iter().chain(
            manual_field_conflicts
                .into_iter()
                .flat_map(|(field, list)| list.into_iter().map(move |value| (field, value))),
        ) {
            merge_choice(
                &mut self.manual_fields,
                &mut self.manual_field_conflicts,
                field,
                theirs,
                same_field,
            );
        }
        let same_asset = |a: &ManualAsset, b: &ManualAsset| a.path == b.path;
        for (kind, theirs) in manual_assets.into_iter().chain(
            manual_asset_conflicts
                .into_iter()
                .flat_map(|(kind, list)| list.into_iter().map(move |value| (kind, value))),
        ) {
            merge_choice(
                &mut self.manual_assets,
                &mut self.manual_asset_conflicts,
                kind,
                theirs,
                same_asset,
            );
        }
        for (provider, ids) in dismissed_provider_ids {
            self.dismissed_provider_ids
                .entry(provider)
                .or_default()
                .extend(ids);
        }
        for (provider, theirs) in
            providers
                .into_iter()
                .chain(review_conflicts.into_iter().flat_map(|(provider, list)| {
                    list.into_iter().map(move |record| (provider, record))
                }))
        {
            let Some(mine) = self.providers.get_mut(&provider) else {
                self.not_found.remove(&provider);
                self.take_note(provider, &mut asked_for);
                self.providers.insert(provider, theirs);
                continue;
            };
            match (is_reviewed(&mine.state), is_reviewed(&theirs.state)) {
                // The user's review outranks an automatic answer.
                (false, true) => {
                    if mine.provider_game_id.is_some()
                        && mine.provider_game_id == theirs.provider_game_id
                    {
                        mine.state = theirs.state;
                    } else {
                        *mine = theirs;
                        self.take_note(provider, &mut asked_for);
                    }
                }
                (true, true) if !same_review(mine, &theirs) => {
                    let list = self.review_conflicts.entry(provider).or_default();
                    if !list.iter().any(|kept| same_review(kept, &theirs)) {
                        list.push(theirs);
                    }
                }
                _ => {}
            }
        }
        for (provider, at) in not_found {
            if !self.providers.contains_key(&provider) && !self.not_found.contains_key(&provider) {
                self.not_found.insert(provider, at);
                self.take_note(provider, &mut asked_for);
            }
        }
        for (provider, id) in provider_ids {
            if self.may_learn_provider_id(provider, &id) {
                self.provider_ids.entry(provider).or_insert(id);
            }
        }
        let dismissed = &self.dismissed_provider_ids;
        self.provider_ids
            .retain(|provider, id| !dismissed.get(provider).is_some_and(|ids| ids.contains(id)));
    }

    pub fn is_empty(&self) -> bool {
        self.providers.is_empty()
            && self.not_found.is_empty()
            && self.provider_ids.is_empty()
            && self.dismissed_provider_ids.is_empty()
            && self.manual_fields.is_empty()
            && self.manual_assets.is_empty()
            && self.conflict_count() == 0
    }

    /// True when a provider has answered for this game (a result, a
    /// suggestion or "not found"): a missing-only bulk run treats the game
    /// as done. A record holding only the user's corrections, or written
    /// after a lookup that was rate limited or failed, is not done.
    pub fn has_provider_answers(&self) -> bool {
        !self.providers.is_empty() || !self.not_found.is_empty()
    }

    /// Stores a provider's new answer without weakening what is there:
    /// - what the user reviewed (confirmed or dismissed) keeps its state
    ///   against every new answer. When the new answer is for the same
    ///   provider game its details are refreshed; an answer for a different
    ///   game changes nothing;
    /// - an accepted record is never replaced by a mere suggestion.
    ///
    /// A new answer for the same provider game keeps the artwork references
    /// of kinds it does not mention.
    ///
    /// Returns whether the new answer was stored with its own state.
    pub fn put_provider_record(&mut self, provider: Provider, mut record: ProviderRecord) -> bool {
        if let Some(current) = self.providers.get_mut(&provider) {
            let incoming_is_suggestion = matches!(record.state, RecordState::Suggested { .. });
            let same_game = current.provider_game_id.is_some()
                && current.provider_game_id == record.provider_game_id;
            if same_game {
                // A provider may be asked for only what is still missing, so
                // its answer can leave out kinds of artwork it gave before.
                // Those references are kept: an answer about the logo says
                // nothing about the cover.
                let answered: BTreeSet<AssetKind> =
                    record.assets.iter().map(|asset| asset.kind).collect();
                record.assets.extend(
                    current
                        .assets
                        .iter()
                        .filter(|asset| !answered.contains(&asset.kind))
                        .cloned(),
                );
            }
            match &current.state {
                RecordState::Confirmed { .. } | RecordState::Dismissed { .. } => {
                    if same_game {
                        current.title = record.title;
                        current.fetched_at_unix_seconds = record.fetched_at_unix_seconds;
                        current.fields = record.fields;
                        current.assets = record.assets;
                    }
                    return false;
                }
                RecordState::Accepted if incoming_is_suggestion => return false,
                RecordState::Accepted | RecordState::Suggested { .. } => {}
            }
        }
        self.not_found.remove(&provider);
        self.providers.insert(provider, record);
        true
    }

    /// Takes over what the user decided in `newer` (the record as it is on
    /// disk now): corrections and chosen pictures as they are, and each
    /// confirmed or dismissed provider result. See
    /// [`MetadataStore::save_merged`].
    pub fn keep_user_state_of(&mut self, mut newer: GameRecord) {
        self.manual_fields = newer.manual_fields;
        self.manual_assets = newer.manual_assets;
        self.manual_field_conflicts = newer.manual_field_conflicts;
        self.manual_asset_conflicts = newer.manual_asset_conflicts;
        self.review_conflicts = newer.review_conflicts;
        self.dismissed_provider_ids = newer.dismissed_provider_ids;
        let dismissed = &self.dismissed_provider_ids;
        self.provider_ids
            .retain(|provider, id| !dismissed.get(provider).is_some_and(|ids| ids.contains(id)));
        for (provider, reviewed) in newer.providers {
            if !matches!(
                reviewed.state,
                RecordState::Confirmed { .. } | RecordState::Dismissed { .. }
            ) {
                continue;
            }
            match self.providers.get_mut(&provider) {
                Some(mine)
                    if mine.provider_game_id.is_some()
                        && mine.provider_game_id == reviewed.provider_game_id =>
                {
                    mine.state = reviewed.state;
                }
                _ => {
                    self.take_note(provider, &mut newer.asked_for);
                    self.providers.insert(provider, reviewed);
                }
            }
        }
    }

    /// Takes over the note that belongs to an answer taken from another
    /// record.
    fn take_note(&mut self, provider: Provider, notes: &mut BTreeMap<Provider, AskedFor>) {
        match notes.remove(&provider) {
            Some(note) => self.asked_for.insert(provider, note),
            None => self.asked_for.remove(&provider),
        };
    }

    /// Whether any of these was not asked for when the provider answered.
    pub fn was_not_asked(
        &self,
        provider: Provider,
        mut fields: impl Iterator<Item = MetadataField>,
        mut assets: impl Iterator<Item = AssetKind>,
    ) -> bool {
        self.asked_for.get(&provider).is_some_and(|asked| {
            fields.any(|field| !asked.fields.contains(&field))
                || assets.any(|kind| !asked.assets.contains(&kind))
        })
    }

    /// Records "not found", unless a used or reviewed record exists: a
    /// provider outage or a changed search must not erase what was accepted.
    pub fn mark_not_found(&mut self, provider: Provider, now_unix_seconds: u64) {
        if self
            .providers
            .get(&provider)
            .is_some_and(|record| !matches!(record.state, RecordState::Suggested { .. }))
        {
            return;
        }
        self.providers.remove(&provider);
        self.not_found.insert(provider, now_unix_seconds);
    }

    /// Sets a correction. It also settles a conflict on that field: the
    /// user has now chosen.
    pub fn set_manual_field(&mut self, field: MetadataField, value: &str, now_unix_seconds: u64) {
        self.manual_field_conflicts.remove(&field);
        self.manual_fields.insert(
            field,
            ManualField {
                value: value.trim().to_string(),
                set_at_unix_seconds: now_unix_seconds,
            },
        );
    }

    /// Removes the correction, and any conflicting one kept beside it.
    pub fn clear_manual_field(&mut self, field: MetadataField) -> bool {
        let conflicts = self.manual_field_conflicts.remove(&field).is_some();
        self.manual_fields.remove(&field).is_some() || conflicts
    }

    pub fn set_manual_asset(&mut self, kind: AssetKind, path: &Path, now_unix_seconds: u64) {
        self.manual_asset_conflicts.remove(&kind);
        self.manual_assets.insert(
            kind,
            ManualAsset {
                path: path.to_path_buf(),
                set_at_unix_seconds: now_unix_seconds,
            },
        );
    }

    pub fn clear_manual_asset(&mut self, kind: AssetKind) -> bool {
        let conflicts = self.manual_asset_conflicts.remove(&kind).is_some();
        self.manual_assets.remove(&kind).is_some() || conflicts
    }

    /// Confirms a suggestion so its fields and artwork are used.
    pub fn confirm(&mut self, provider: Provider, now_unix_seconds: u64) -> Result<(), String> {
        self.review_conflicts.remove(&provider);
        let record = self
            .providers
            .get_mut(&provider)
            .ok_or_else(|| format!("there is no {} result for this game", provider.label()))?;
        match record.state {
            RecordState::Suggested { .. } | RecordState::Dismissed { .. } => {
                record.state = RecordState::Confirmed {
                    at_unix_seconds: now_unix_seconds,
                };
                Ok(())
            }
            RecordState::Accepted | RecordState::Confirmed { .. } => Ok(()),
        }
    }

    /// Whether a hash lookup may (still) teach this record that `provider`
    /// knows the game as `id`.
    pub fn may_learn_provider_id(&self, provider: Provider, id: &str) -> bool {
        !self
            .dismissed_provider_ids
            .get(&provider)
            .is_some_and(|ids| ids.contains(id))
    }

    /// Dismisses a suggestion (or a result the user disagrees with) so it is
    /// not used and not offered again.
    ///
    /// The ids that led to it stop being trusted too, and are remembered so
    /// the same hash lookup cannot bring them back:
    /// - dismissing the Hasheous result drops every id it supplied;
    /// - dismissing a result that was found by such an id drops that id.
    pub fn dismiss(&mut self, provider: Provider, now_unix_seconds: u64) -> Result<(), String> {
        self.review_conflicts.remove(&provider);
        let record = self
            .providers
            .get_mut(&provider)
            .ok_or_else(|| format!("there is no {} result for this game", provider.label()))?;
        record.state = RecordState::Dismissed {
            at_unix_seconds: now_unix_seconds,
        };
        let found_by_id = record.basis == MatchBasis::ProviderIdFromHash;
        let its_id = record.provider_game_id.clone();
        if provider == Provider::Hasheous {
            for (other, id) in std::mem::take(&mut self.provider_ids) {
                self.dismissed_provider_ids
                    .entry(other)
                    .or_default()
                    .insert(id);
            }
        } else if found_by_id {
            let rejected = self.dismissed_provider_ids.entry(provider).or_default();
            rejected.extend(self.provider_ids.remove(&provider));
            rejected.extend(its_id);
        }
        Ok(())
    }
}

/// The detail of a picture the person chose for the game.
pub const CHOSEN_BY_HAND: &str = "your choice";

#[derive(Debug, Clone)]
pub struct MetadataStore {
    root: PathBuf,
}

/// Where the records of renamed games are, beside the records themselves.
const RENAMED: &str = "renamed-games.json";
/// The same, written first.
const RENAMED_TOO: &str = "renamed-games-copy.json";
const MAX_RENAMED_BYTES: u64 = 64 * 1024 * 1024;

/// What is known of one place since a game was renamed from or to it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Place {
    /// How many games with something stored under this place have left it. A
    /// later game here gets a key of its own ([`GameKey::after`]), never the
    /// records of one before it.
    #[serde(default)]
    left: u32,
    /// The records the game standing here brought along, the first counts.
    #[serde(default)]
    records: Vec<GameKey>,
    /// The renames and Undos that made this so ([`Places::done`]): doing one
    /// of them again, as a catch-up may, changes nothing.
    #[serde(default)]
    by: BTreeSet<usize>,
}

/// What is known of renamed games.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Places {
    /// By the key of the place's path.
    games: BTreeMap<GameKey, Place>,
    /// The renames and Undos done together, each group written once: a bulk
    /// rename has thousands of games and many History ids.
    #[serde(default)]
    done: Vec<BTreeSet<String>>,
}

impl Places {
    fn get(&self, key: &GameKey) -> Option<&Place> {
        self.games.get(key)
    }

    fn contains_key(&self, key: &GameKey) -> bool {
        self.games.contains_key(key)
    }
}

/// A file's time and length.
type Mark = Option<(std::time::SystemTime, u64)>;

/// What was read, by file, and how the file looked then.
static PLACES_READ: std::sync::Mutex<BTreeMap<PathBuf, (Mark, std::sync::Arc<Places>)>> =
    std::sync::Mutex::new(BTreeMap::new());

/// Some renames done as one, with the History ids they are known by.
pub type RenameStep<'a> = (&'a [&'a str], &'a BTreeMap<PathBuf, PathBuf>);

impl MetadataStore {
    pub fn new(engine_root: &Path) -> Self {
        Self {
            root: engine_root.join(GAMES_DIRECTORY_NAME),
        }
    }

    /// What is known of renamed games; read again only when the file changed.
    /// Kept twice: with one of them damaged or gone the other counts, so that
    /// no picture is hidden or shown for the wrong game.
    fn places(&self) -> Result<std::sync::Arc<Places>, String> {
        let first = self.places_in(RENAMED);
        if let Ok(Some(places)) = &first {
            return Ok(places.clone());
        }
        match (first, self.places_in(RENAMED_TOO)) {
            (_, Ok(Some(places))) => Ok(places),
            (Ok(_), Ok(_)) => Ok(Default::default()),
            (Err(error), _) | (_, Err(error)) => Err(error),
        }
    }

    fn places_in(&self, name: &str) -> Result<Option<std::sync::Arc<Places>>, String> {
        let file = self.root.join(name);
        let mark = std::fs::metadata(&file)
            .ok()
            .and_then(|data| Some((data.modified().ok()?, data.len())));
        if mark.is_none() && !file.exists() {
            return Ok(None);
        }
        let mut read = PLACES_READ.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, places)) = read.get(&file)
            && *at == mark
        {
            return Ok(Some(places.clone()));
        }
        let Some(places) = super::read_json::<Places>(&file, MAX_RENAMED_BYTES)? else {
            return Ok(None);
        };
        let places = std::sync::Arc::new(places);
        read.insert(file, (mark, places.clone()));
        Ok(Some(places))
    }

    /// [`Self::places`] for a look: what cannot be read is as if no game had
    /// been renamed.
    fn places_or_none(&self) -> std::sync::Arc<Places> {
        self.places().unwrap_or_else(|error| {
            log::warn!("where the pictures of renamed games are: {error}");
            Default::default()
        })
    }

    /// The key for what is stored for the game at `path` by its place.
    fn own_key(places: &Places, path: &Path) -> GameKey {
        let base = GameKey::from_path(path);
        let left = places.get(&base).map_or(0, |place| place.left);
        base.after(left)
    }

    /// The keys the records of the game at `path` may be under, the one that
    /// counts first: the place's own, then those it brought along.
    fn keys_at(places: &Places, path: &Path) -> Vec<GameKey> {
        let brought = places
            .get(&GameKey::from_path(path))
            .map(|place| place.records.clone())
            .unwrap_or_default();
        std::iter::once(Self::own_key(places, path))
            .chain(brought)
            .collect()
    }

    /// The key to store something under for the game at `path`, where `key`
    /// was made from that path: the one its records are under when it was
    /// renamed, and never one of a game that stood there before. Any other
    /// key is returned as it is.
    pub fn key_since_renames(&self, key: GameKey, path: &Path) -> GameKey {
        if key != GameKey::from_path(path) {
            return key;
        }
        let places = self.places_or_none();
        if !places.contains_key(&key) {
            return key;
        }
        Self::keys_at(&places, path)
            .into_iter()
            .find(|key| self.record_path(key).is_file())
            .unwrap_or_else(|| Self::own_key(&places, path))
    }

    /// Notes where renamed games stand now, so that what is stored for them
    /// by their place, a downloaded picture or one chosen by hand, is still
    /// found, and by no other game. Called after the files have moved, for a
    /// rename and (`undo`) for putting it back. One write for all `steps`,
    /// which are given oldest first, and none when nothing stored is
    /// concerned. No record or picture is changed.
    ///
    /// `when` says at what time the game left a place, if that is known: what
    /// was chosen by hand there at that time or later stays there, as it was
    /// chosen for the game that came.
    pub fn note_renames(
        &self,
        steps: &[RenameStep<'_>],
        undo: bool,
        when: &dyn Fn(&Path) -> Option<u64>,
    ) -> Result<(), String> {
        let stored = self.names_of_files();
        if stored.is_empty() || steps.iter().all(|(_, moves)| moves.is_empty()) {
            return Ok(());
        }
        let _lock = self.lock()?;
        let before = self.places()?;
        let word = |id: &str| format!("{} {id}", if undo { "undo" } else { "rename" });
        // What was noted already is left out, then the rest is taken as one:
        // where each game was before all of it and where it is after.
        let moves = crate::dat::rom_organisation::playlist_follow::compose_moves(steps.iter().map(
            |(ids, moves)| {
                moves
                    .iter()
                    .filter(|(from, to)| {
                        ![from, to].iter().any(|path| {
                            before.get(&GameKey::from_path(path)).is_some_and(|place| {
                                ids.iter().any(|id| {
                                    let id = word(id);
                                    (place.by.iter().filter_map(|group| before.done.get(*group)))
                                        .any(|group| group.contains(&id))
                                })
                            })
                        })
                    })
                    .map(|(from, to)| (from.clone(), to.clone()))
                    .collect()
            },
        ));
        let moves: Vec<(&PathBuf, &PathBuf)> =
            moves.iter().filter(|(from, to)| from != to).collect();
        let arriving: BTreeSet<&PathBuf> = moves.iter().map(|(_, to)| *to).collect();
        let leaving: BTreeSet<&PathBuf> = moves.iter().map(|(from, _)| *from).collect();
        let there =
            |key: &GameKey| stored.contains(key.as_str()) && self.record_path(key).is_file();
        let mut after = (*before).clone();
        let mut brought = Vec::new();
        let mut staying: BTreeMap<GameKey, Vec<GameKey>> = BTreeMap::new();
        for (from, to) in &moves {
            let (old, new) = (GameKey::from_path(from), GameKey::from_path(to));
            // Names traded before such notes were kept, put back: what is
            // stored under each place is its game's own again by itself.
            if undo && arriving.contains(from) && !before.contains_key(&old) {
                continue;
            }
            let own = Self::own_key(&before, from);
            let mut records: Vec<GameKey> = Self::keys_at(&before, from);
            records.retain(there);
            if records.is_empty() && stored.contains(own.as_str()) {
                records.extend(self.noted_key(&own));
            }
            let (stay, records): (Vec<GameKey>, Vec<GameKey>) = records
                .into_iter()
                .partition(|key| key.is_by_path() && self.chosen_since(key, from, when));
            let leaves_something = stored.contains(own.as_str()) && !stay.contains(&own);
            if leaves_something || before.contains_key(&old) {
                let place = after.games.entry(old).or_default();
                place.left += u32::from(leaves_something);
                place.records = stay.iter().filter(|key| **key != own).cloned().collect();
            }
            if !stay.is_empty() {
                staying.insert(GameKey::from_path(from), stay);
            }
            // Names that were traded are always noted: a picture stored later
            // is then known to be of the game that stands there now.
            let traded = arriving.contains(from) || leaving.contains(to);
            brought.push((from, new, records, traded));
        }
        for (from, new, records, traded) in brought {
            // Something stored here that did not leave just now is another
            // game's. Not where nothing was noted yet and it may be this
            // game's: after an Undo, when the game brings nothing, or when it
            // was chosen by hand since the rename (or that is not known).
            let left = after.get(&new).map_or(0, |place| place.left);
            let here = new.after(left);
            let may_be_its_own = stored.contains(here.as_str())
                && !traded
                && !after.contains_key(&new)
                && (undo
                    || records.is_empty()
                    || match when(from) {
                        Some(_) => self.chosen_since(&here, from, when),
                        None => self.has_choices(&here),
                    });
            let stay = staying.remove(&new).unwrap_or_default();
            let taken = stored.contains(here.as_str()) && !may_be_its_own && !stay.contains(&here);
            if !records.is_empty() || taken || traded || after.contains_key(&new) {
                let place = after.games.entry(new).or_default();
                place.left += u32::from(taken);
                place.records = stay
                    .into_iter()
                    .filter(|key| *key != here)
                    .chain(records)
                    .collect();
            }
        }
        if after == *before {
            return Ok(());
        }
        let group: BTreeSet<String> = steps
            .iter()
            .flat_map(|(ids, _)| ids.iter().map(|id| word(id)))
            .collect();
        let known = after.done.iter().position(|one| *one == group);
        let group = known.unwrap_or_else(|| {
            after.done.push(group);
            after.done.len() - 1
        });
        for (from, to) in &moves {
            for path in [from, to] {
                if let Some(place) = after.games.get_mut(&GameKey::from_path(path)) {
                    place.by.insert(group);
                }
            }
        }
        // Never more than can be read again: what is there stays then.
        let size = serde_json::to_vec_pretty(&after).map_err(|error| error.to_string())?;
        if size.len() as u64 > MAX_RENAMED_BYTES {
            return Err("too many renamed games to note".to_string());
        }
        for name in [RENAMED_TOO, RENAMED] {
            let file = self.root.join(name);
            super::write_json(&file, &after)?;
            // Two writes in one moment can look the same.
            let mut read = PLACES_READ.lock().unwrap_or_else(|e| e.into_inner());
            read.remove(&file);
        }
        Ok(())
    }

    /// Whether something in this record was chosen by hand when the game had
    /// left `from` already.
    fn chosen_since(
        &self,
        key: &GameKey,
        from: &Path,
        when: &dyn Fn(&Path) -> Option<u64>,
    ) -> bool {
        self.load(key).is_ok_and(|record| {
            let pictures = record
                .manual_assets
                .values()
                .map(|one| one.set_at_unix_seconds);
            let fields = record
                .manual_fields
                .values()
                .map(|one| one.set_at_unix_seconds);
            pictures
                .chain(fields)
                .max()
                .is_some_and(|chosen| when(from).is_some_and(|left| chosen >= left))
        })
    }

    /// Whether the person chose or wrote something in this record; also when
    /// it cannot be read.
    fn has_choices(&self, key: &GameKey) -> bool {
        self.record_path(key).is_file()
            && self.load(key).map_or(true, |record| {
                !record.manual_assets.is_empty() || !record.manual_fields.is_empty()
            })
    }

    /// The key that a note left by [`Self::link_path`] names, when its record
    /// is there.
    fn noted_key(&self, own: &GameKey) -> Option<GameKey> {
        let text = std::fs::read_to_string(self.alias_path(own)).ok()?;
        GameKey::parse(text.trim()).filter(|key| self.record_path(key).is_file())
    }

    pub fn record_path(&self, key: &GameKey) -> PathBuf {
        let name = key.as_str();
        // `sha1-ab...` / `path-ab...`: shard on the first two hex digits.
        let shard = &name[5..7];
        self.root.join(shard).join(format!("{name}.json"))
    }

    /// The stored record, or an empty one when the game has none yet.
    pub fn load(&self, key: &GameKey) -> Result<GameRecord, String> {
        let Some(record) =
            super::read_json::<GameRecord>(&self.record_path(key), MAX_RECORD_BYTES)?
        else {
            return Ok(GameRecord::new(key.clone()));
        };
        if record.format_version != RECORD_FORMAT_VERSION {
            return Err(format!(
                "{} was written by a different EmuWiz version (format {})",
                self.record_path(key).display(),
                record.format_version
            ));
        }
        if record.key != *key {
            return Err(format!(
                "{} holds a record for a different game",
                self.record_path(key).display()
            ));
        }
        Ok(record)
    }

    pub fn save(&self, record: &GameRecord) -> Result<(), String> {
        super::write_json(&self.record_path(&record.key), record)
    }

    fn lock(&self) -> Result<super::EngineLock, String> {
        super::EngineLock::wait(&self.root.join("records.lock"))
    }

    /// Saves a record that was held in memory while something slow ran (a
    /// provider lookup). What the user did meanwhile, here or in another
    /// EmuWiz process, is read back first and kept: corrections, chosen
    /// pictures, and every confirmed or dismissed result.
    pub fn save_merged(&self, record: &mut GameRecord) -> Result<(), String> {
        let _lock = self.lock()?;
        let on_disk = self.load(&record.key)?;
        record.keep_user_state_of(on_disk);
        self.save(record)
    }

    fn alias_path(&self, own: &GameKey) -> PathBuf {
        self.record_path(own).with_extension("alias")
    }

    /// Notes that the game at `path` is stored under `key`, so a reader that
    /// knows only the path (and not the content hash) still finds the
    /// record. Nothing is written when the record is keyed by that path.
    pub fn link_path(&self, path: &Path, key: &GameKey) -> Result<(), String> {
        let places = self.places_or_none();
        let own = Self::own_key(&places, path);
        if Self::keys_at(&places, path).contains(key) {
            return Ok(());
        }
        let alias = self.alias_path(&own);
        if std::fs::read_to_string(&alias).is_ok_and(|current| current.trim() == key.as_str()) {
            return Ok(());
        }
        if let Some(parent) = alias.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("could not create {}: {error}", parent.display()))?;
        }
        crate::atomic_write_text(&alias, key.as_str())
            .map_err(|error| format!("could not write {}: {error}", alias.display()))
    }

    /// The stored record for a game known by its content hash and/or its
    /// path: by hash, then by path, then through a path note left by
    /// [`Self::link_path`]. `None` when the game has no record.
    ///
    /// A record still under the path of a game that now has a hash record
    /// (one [`Self::reconcile`] has not merged yet) is merged in for the
    /// answer, without writing anything.
    pub fn find(&self, sha1: Option<&str>, path: &Path) -> Result<Option<GameRecord>, String> {
        let places = self.places_or_none();
        let keys: Vec<GameKey> = sha1
            .and_then(GameKey::from_sha1)
            .into_iter()
            .chain(Self::keys_at(&places, path))
            .collect();
        for (index, key) in keys.iter().enumerate() {
            if self.record_path(key).is_file() {
                let mut record = self.load(key)?;
                for weaker in &keys[index + 1..] {
                    if weaker != key && self.record_path(weaker).is_file() {
                        record.absorb(self.load(weaker)?);
                    }
                }
                return Ok(Some(record));
            }
        }
        self.noted_key(&Self::own_key(&places, path))
            .map(|key| self.load(&key))
            .transpose()
    }

    /// The names (record keys and path notes) of everything stored, for a
    /// reader that wants to skip games with no record without touching the
    /// disk once per game.
    pub fn stored_names(&self) -> std::collections::HashSet<String> {
        let mut names = self.names_of_files();
        if !names.is_empty() {
            // A renamed game is asked for by its place.
            let places = self.places_or_none();
            names.extend(places.games.keys().map(|place| place.as_str().to_owned()));
        }
        names
    }

    fn names_of_files(&self) -> std::collections::HashSet<String> {
        let mut names = std::collections::HashSet::new();
        let Ok(shards) = std::fs::read_dir(&self.root) else {
            return names;
        };
        for shard in shards.flatten() {
            let Ok(entries) = std::fs::read_dir(shard.path()) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if matches!(
                    path.extension().and_then(|extension| extension.to_str()),
                    Some("json" | "alias")
                ) && let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
                {
                    names.insert(stem.to_string());
                }
            }
        }
        names
    }

    /// Which of `paths` something is stored for: a correction, a chosen
    /// picture, a provider's answer. An error when any of the store cannot be
    /// read, as then nothing can be said of the others either.
    pub(crate) fn paths_stored<'p>(
        &self,
        paths: impl IntoIterator<Item = &'p Path>,
    ) -> std::io::Result<std::collections::HashSet<&'p Path>> {
        let mut names = std::collections::HashSet::new();
        let shards = match std::fs::read_dir(&self.root) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(std::collections::HashSet::new());
            }
            shards => shards?,
        };
        for shard in shards {
            let shard = shard?;
            if !shard.file_type()?.is_dir() {
                continue;
            }
            for entry in std::fs::read_dir(shard.path())? {
                let name = entry?.file_name();
                if let Some((name, _)) = name.to_str().and_then(|name| name.split_once('.')) {
                    names.insert(name.to_string());
                }
            }
        }
        let places = self.places().map_err(std::io::Error::other)?;
        Ok(paths
            .into_iter()
            .filter(|path| {
                Self::keys_at(&places, path)
                    .iter()
                    .any(|key| names.contains(key.as_str()))
            })
            .collect())
    }

    /// Brings the record a game had under its path into its record under
    /// `key`, once the game is known by its content hash. Corrections, chosen
    /// pictures and reviews from both are kept; where both chose differently
    /// the choice under `key` stays in use and the other is kept as a
    /// conflict ([`GameRecord::absorb`]).
    ///
    /// The merged record is written in one atomic replace, then the path
    /// record is retired: renamed (never overwriting anything) to
    /// `<name>.reconciled-<n>`, so it is kept for recovery and no longer
    /// read. Stopped at any point, the old records stay readable and
    /// running it again finishes the job; once done, running it again
    /// changes nothing.
    pub fn reconcile(&self, path: &Path, key: &GameKey) -> Result<Reconciled, String> {
        let by_place = || -> Result<Vec<GameKey>, String> {
            Ok(Self::keys_at(&self.places_or_none(), path)
                .into_iter()
                .filter(|one| one.is_by_path() && one != key && self.record_path(one).is_file())
                .collect())
        };
        if key.is_by_path() || by_place()?.is_empty() {
            return Ok(Reconciled::default());
        }
        let _lock = self.lock()?;
        let sources = by_place()?;
        if sources.is_empty() {
            return Ok(Reconciled::default());
        }
        let mut record = self.load(key)?;
        let before = record.clone();
        for source in &sources {
            record.absorb(self.load(source)?);
        }
        if record != before {
            self.save(&record)?;
        }
        self.link_path(path, key)?;
        for source in &sources {
            retire_without_replacing(&self.record_path(source))?;
        }
        Ok(Reconciled {
            merged: true,
            conflicts: record.conflict_count(),
        })
    }

    /// Loads, changes and saves one record.
    pub fn update<T>(
        &self,
        key: &GameKey,
        change: impl FnOnce(&mut GameRecord) -> Result<T, String>,
    ) -> Result<T, String> {
        let _lock = self.lock()?;
        let mut record = self.load(key)?;
        let result = change(&mut record)?;
        self.save(&record)?;
        Ok(result)
    }
}

/// Moves `file` aside to `<name>.reconciled-<n>` without replacing any
/// existing file: a hard link to the first free name, then the original name
/// is removed. Where hard links are not available, a rename to a name that
/// was checked to be free (the records lock is held).
fn retire_without_replacing(file: &Path) -> Result<(), String> {
    let name = file
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| format!("{} has no usable name", file.display()))?;
    for number in 1..=1000 {
        let aside = file.with_file_name(format!("{name}.reconciled-{number}"));
        match std::fs::hard_link(file, &aside) {
            Ok(()) => {
                return std::fs::remove_file(file)
                    .map_err(|error| format!("could not retire {}: {error}", file.display()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) if !aside.exists() => {
                return std::fs::rename(file, &aside)
                    .map_err(|error| format!("could not retire {}: {error}", file.display()));
            }
            Err(error) => {
                return Err(format!("could not retire {}: {error}", file.display()));
            }
        }
    }
    Err(format!(
        "could not retire {}: too many earlier copies beside it",
        file.display()
    ))
}

/// Something for the user to look at; never applied by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Suggestion {
    /// A provider record that was not matched by proven evidence.
    UnconfirmedMatch {
        provider: Provider,
        provider_game_id: Option<String>,
        title: Option<String>,
        basis: MatchBasis,
        reason: String,
    },
    /// A used provider record whose title differs from the verified
    /// catalogue name. Informational: nothing is renamed or blocked.
    TitleDiffers {
        provider: Provider,
        provider_title: String,
        verified_name: String,
    },
}

/// Everything awaiting review for one game.
pub fn suggestions(record: &GameRecord, verified: Option<&VerifiedName>) -> Vec<Suggestion> {
    let mut out = Vec::new();
    for (provider, provider_record) in &record.providers {
        match &provider_record.state {
            RecordState::Suggested { reason } => out.push(Suggestion::UnconfirmedMatch {
                provider: *provider,
                provider_game_id: provider_record.provider_game_id.clone(),
                title: provider_record.title.clone(),
                basis: provider_record.basis,
                reason: reason.clone(),
            }),
            state if state.is_used() => {
                if let (Some(title), Some(verified)) = (&provider_record.title, verified)
                    && title_key(title) != title_key(&verified.name)
                {
                    out.push(Suggestion::TitleDiffers {
                        provider: *provider,
                        provider_title: title.clone(),
                        verified_name: verified.name.clone(),
                    });
                }
            }
            _ => {}
        }
    }
    out
}

/// The candidates this record contributes to the shared resolver: the user's
/// corrections as overrides, and every used record of an enabled provider
/// as provider data, in the user's provider order. Suggestions, dismissed
/// records and disabled providers contribute nothing. A provider never
/// contributes a title, platform or region ([`IDENTITY_FIELDS`]): those
/// come from the catalogue, the library or the user. Artwork is only
/// offered when the file is in the cache (or, for a correction, still
/// exists).
pub fn add_candidates(
    record: &GameRecord,
    assets: &AssetCache,
    policy: &ProviderPolicy,
    input: &mut AggregationInput,
) {
    for (field, manual) in &record.manual_fields {
        input.metadata.push(MetadataCandidate {
            field: *field,
            value: manual.value.clone(),
            provenance: Provenance {
                provider: Provider::Manual,
                source_class: SourceClass::LocalOverride,
                retrieved_at_unix_seconds: manual.set_at_unix_seconds,
                detail: "your correction".to_string(),
                cache_path: None,
            },
        });
    }
    for (kind, manual) in &record.manual_assets {
        if manual.path.is_file() {
            input.artwork.push(ArtworkCandidate {
                kind: *kind,
                path: manual.path.clone(),
                provenance: Provenance {
                    provider: Provider::Manual,
                    source_class: SourceClass::LocalOverride,
                    retrieved_at_unix_seconds: manual.set_at_unix_seconds,
                    detail: CHOSEN_BY_HAND.to_string(),
                    cache_path: Some(manual.path.clone()),
                },
                cached: true,
            });
        }
    }
    for provider in &policy.enabled_order() {
        let Some(provider_record) = record
            .providers
            .get(provider)
            .filter(|provider_record| provider_record.state.is_used())
        else {
            continue;
        };
        let detail = format!(
            "matched by {}{}",
            provider_record.basis.label(),
            provider_record
                .provider_game_id
                .as_deref()
                .map(|id| format!(" · record {id}"))
                .unwrap_or_default()
        );
        let provenance = |cache_path: Option<PathBuf>| Provenance {
            provider: *provider,
            source_class: SourceClass::ProviderCache,
            retrieved_at_unix_seconds: provider_record.fetched_at_unix_seconds,
            detail: detail.clone(),
            cache_path,
        };
        for (field, value) in &provider_record.fields {
            if !value.trim().is_empty() && !IDENTITY_FIELDS.contains(field) {
                input.metadata.push(MetadataCandidate {
                    field: *field,
                    value: value.clone(),
                    provenance: provenance(None),
                });
            }
        }
        for reference in &provider_record.assets {
            if let Some(path) = assets.cached(&record.key, *provider, reference) {
                input.artwork.push(ArtworkCandidate {
                    kind: reference.kind,
                    path: path.clone(),
                    provenance: provenance(Some(path)),
                    cached: true,
                });
            }
        }
        input.provider_status.push(ProviderStatus {
            provider: *provider,
            active: true,
            detail: detail.clone(),
        });
    }
}

/// Resolves one game: `base` carries what EmuWiz already knows (verified
/// catalogue facts as [`SourceClass::VerifiedIdentity`], local evidence,
/// local artwork); this record adds corrections and provider data; `policy`
/// orders the providers.
pub fn resolve_game(
    record: &GameRecord,
    assets: &AssetCache,
    mut base: AggregationInput,
    policy: &ProviderPolicy,
) -> ResolvedMetadata {
    add_candidates(record, assets, policy, &mut base);
    resolve_with_priority(base, &policy.enabled_order())
}

#[cfg(test)]
mod reconcile_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn key() -> GameKey {
        GameKey::from_path(Path::new("/games/a.sfc"))
    }

    fn provider_record(
        state: RecordState,
        id: &str,
        fields: &[(MetadataField, &str)],
    ) -> ProviderRecord {
        ProviderRecord {
            provider_game_id: Some(id.to_string()),
            title: Some("Provider Title".to_string()),
            fetched_at_unix_seconds: 100,
            basis: MatchBasis::Hash,
            state,
            fields: fields
                .iter()
                .map(|(field, value)| (*field, value.to_string()))
                .collect(),
            assets: Vec::new(),
        }
    }

    fn verified(field: MetadataField, value: &str) -> MetadataCandidate {
        MetadataCandidate {
            field,
            value: value.to_string(),
            provenance: Provenance {
                provider: Provider::Local,
                source_class: SourceClass::VerifiedIdentity,
                retrieved_at_unix_seconds: 0,
                detail: "No-Intro".to_string(),
                cache_path: None,
            },
        }
    }

    #[test]
    fn a_record_round_trips_and_a_missing_one_is_empty() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        assert!(store.load(&key()).unwrap().is_empty());
        let mut record = GameRecord::new(key());
        record.put_provider_record(
            Provider::TheGamesDb,
            provider_record(
                RecordState::Suggested {
                    reason: "title".to_string(),
                },
                "42",
                &[(MetadataField::Genre, "Platform")],
            ),
        );
        record.set_manual_field(MetadataField::Developer, " Nintendo EAD ", 5);
        record
            .provider_ids
            .insert(Provider::SteamGridDb, "9".to_string());
        store.save(&record).unwrap();
        assert_eq!(store.load(&key()).unwrap(), record);
        assert_eq!(
            record.manual_fields[&MetadataField::Developer].value,
            "Nintendo EAD"
        );
        assert!(
            store
                .record_path(&key())
                .starts_with(root.path().join("games"))
        );
    }

    #[test]
    fn a_record_keyed_by_hash_is_found_by_hash_or_by_a_path_it_was_linked_to() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        let sha1 = "6b47bb75d16514b6a476aa0c73a683a2a4c18765";
        let by_hash = GameKey::from_sha1(sha1).unwrap();
        let mut record = GameRecord::new(by_hash.clone());
        record.set_manual_field(MetadataField::Genre, "Mine", 1);
        store.save(&record).unwrap();
        let old = Path::new("/library/snes/old name.sfc");
        let new = Path::new("/library/snes/new name.sfc");
        assert_eq!(store.find(None, old).unwrap(), None);
        store.link_path(old, &by_hash).unwrap();
        store.link_path(old, &by_hash).unwrap();
        assert_eq!(store.find(None, old).unwrap(), Some(record.clone()));
        // After a rename the hash still finds it; the path alone does not.
        assert_eq!(store.find(Some(sha1), new).unwrap(), Some(record.clone()));
        assert_eq!(store.find(None, new).unwrap(), None);
        // A path-keyed record needs no note.
        let by_path = GameKey::from_path(new);
        store.link_path(new, &by_path).unwrap();
        let names = store.stored_names();
        assert!(names.contains(by_hash.as_str()));
        assert!(names.contains(GameKey::from_path(old).as_str()));
        assert!(!names.contains(by_path.as_str()));
    }

    /// A record with a picture chosen by hand for the game at `path`.
    fn chosen(store: &MetadataStore, path: &str) {
        let key = store.key_since_renames(GameKey::from_path(Path::new(path)), Path::new(path));
        let mut record = store.load(&key).unwrap();
        record.set_manual_asset(
            crate::metadata_aggregation::AssetKind::CoverFront,
            Path::new(&format!("{path}.png")),
            1,
        );
        store.save(&record).unwrap();
    }

    /// For which game the picture shown at `path` was chosen.
    fn shown(store: &MetadataStore, sha1: Option<&str>, path: &str) -> String {
        store
            .find(sha1, Path::new(path))
            .unwrap()
            .and_then(|record| {
                let kind = crate::metadata_aggregation::AssetKind::CoverFront;
                let picture = record.manual_assets.get(&kind)?;
                Some(picture.path.display().to_string())
            })
            .unwrap_or_default()
    }

    fn step(store: &MetadataStore, id: &str, undo: bool, moves: &[(&str, &str)]) {
        let moves: BTreeMap<PathBuf, PathBuf> = moves
            .iter()
            .map(|(from, to)| (PathBuf::from(from), PathBuf::from(to)))
            .collect();
        store
            .note_renames(&[(&[id], &moves)], undo, &|_| None)
            .unwrap();
    }

    #[test]
    fn what_is_stored_follows_a_rename_and_its_undo_and_no_later_file_gets_it() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        step(&store, "0", false, &[("/g/a", "/g/b")]);
        assert!(!store.root.join(RENAMED).exists());
        chosen(&store, "/g/a");
        for _ in 0..2 {
            step(&store, "1", false, &[("/g/a", "/g/b")]);
            assert_eq!(shown(&store, None, "/g/b"), "/g/a.png");
            // Another file that takes the free name is another game.
            assert_eq!(shown(&store, None, "/g/a"), "");
        }
        assert!(
            store
                .stored_names()
                .contains(GameKey::from_path(Path::new("/g/b")).as_str())
        );
        // And once more: a game is followed through every rename.
        step(&store, "2", false, &[("/g/b", "/g/c")]);
        assert_eq!(shown(&store, None, "/g/c"), "/g/a.png");
        chosen(&store, "/g/a");
        assert_eq!(shown(&store, None, "/g/c"), "/g/a.png");
        step(&store, "2", true, &[("/g/c", "/g/b")]);
        for _ in 0..2 {
            step(&store, "1", true, &[("/g/b", "/g/a")]);
            assert_eq!(shown(&store, None, "/g/a"), "/g/a.png");
            assert_eq!(shown(&store, None, "/g/b"), "");
        }
    }

    #[test]
    fn games_that_trade_names_keep_their_own_pictures_also_when_done_twice() {
        let pair = [("/g/a", "/g/b"), ("/g/b", "/g/a")];
        let ring = [("/g/a", "/g/b"), ("/g/b", "/g/c"), ("/g/c", "/g/a")];
        for moves in [&pair[..], &ring[..]] {
            for without in ["", "/g/a", "/g/b"] {
                let root = tempfile::tempdir().unwrap();
                let store = MetadataStore::new(root.path());
                let picture = |game: &str| match game == without {
                    true => String::new(),
                    false => format!("{game}.png"),
                };
                for (game, _) in moves.iter().filter(|(game, _)| *game != without) {
                    chosen(&store, game);
                }
                for _ in 0..2 {
                    step(&store, "1", false, moves);
                    for (from, to) in moves {
                        assert_eq!(
                            shown(&store, None, to),
                            picture(from),
                            "{moves:?} {without}"
                        );
                    }
                }
                let back: Vec<_> = moves.iter().map(|(from, to)| (*to, *from)).collect();
                for _ in 0..2 {
                    step(&store, "1", true, &back);
                    for (game, _) in moves {
                        assert_eq!(
                            shown(&store, None, game),
                            picture(game),
                            "{moves:?} {without}"
                        );
                    }
                }
            }
        }
    }

    /// The pair goes through a free name in three renames of their own, and a
    /// catch-up does each of them again.
    #[test]
    fn a_trade_made_in_steps_is_noted_as_one_and_not_again_by_its_steps() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        chosen(&store, "/g/a");
        chosen(&store, "/g/b");
        let steps = [("/g/a", "/g/t"), ("/g/b", "/g/a"), ("/g/t", "/g/b")]
            .map(|(a, b)| BTreeMap::from([(PathBuf::from(a), PathBuf::from(b))]));
        let ids: [&[&str]; 3] = [&["1"], &["2"], &["3"]];
        let all: Vec<RenameStep> = ids.into_iter().zip(&steps).collect();
        for again in [&all[..], &all[..1], &all[1..2], &all[2..]] {
            store.note_renames(again, false, &|_| None).unwrap();
            assert_eq!(shown(&store, None, "/g/a"), "/g/b.png");
            assert_eq!(shown(&store, None, "/g/b"), "/g/a.png");
        }
    }

    #[test]
    fn a_game_known_by_its_checksum_keeps_its_picture_when_names_are_traded() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        let games = [("/g/a", "a".repeat(40)), ("/g/b", "b".repeat(40))];
        for (path, sha1) in &games {
            let key = GameKey::from_sha1(sha1).unwrap();
            let mut record = GameRecord::new(key.clone());
            record.set_manual_asset(
                crate::metadata_aggregation::AssetKind::CoverFront,
                Path::new(&format!("{path}.png")),
                1,
            );
            store.save(&record).unwrap();
            store.link_path(Path::new(path), &key).unwrap();
        }
        let right = || {
            assert_eq!(shown(&store, Some(&games[0].1), "/g/b"), "/g/a.png");
            assert_eq!(shown(&store, Some(&games[1].1), "/g/a"), "/g/b.png");
        };
        // By the checksum alone, as before renames were noted, and after.
        right();
        step(&store, "1", false, &[("/g/a", "/g/b"), ("/g/b", "/g/a")]);
        right();
        // By the place alone as well.
        assert_eq!(shown(&store, None, "/g/b"), "/g/a.png");
        assert_eq!(shown(&store, None, "/g/a"), "/g/b.png");
    }

    #[test]
    fn undo_of_a_rename_from_before_it_was_noted_moves_nothing() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        chosen(&store, "/g/a");
        chosen(&store, "/g/b");
        step(&store, "1", true, &[("/g/a", "/g/b"), ("/g/b", "/g/a")]);
        step(&store, "2", true, &[("/g/x", "/g/a")]);
        assert_eq!(shown(&store, None, "/g/a"), "/g/a.png");
        assert_eq!(shown(&store, None, "/g/b"), "/g/b.png");
    }

    #[test]
    fn a_picture_chosen_by_hand_since_the_rename_is_never_hidden() {
        for before_it in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let store = MetadataStore::new(root.path());
            if before_it {
                chosen(&store, "/g/a");
            }
            // The note is made up for only after the choice.
            chosen(&store, "/g/b");
            for _ in 0..2 {
                step(&store, "1", false, &[("/g/a", "/g/b")]);
                assert_eq!(shown(&store, None, "/g/b"), "/g/b.png");
            }
        }
        // Undo of a rename that was never noted: the later choice comes back
        // with the game.
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        chosen(&store, "/g/b");
        step(&store, "1", true, &[("/g/b", "/g/a")]);
        assert_eq!(shown(&store, None, "/g/a"), "/g/b.png");
    }

    /// The pictures of [`chosen`] are from second 1.
    #[test]
    fn after_a_trade_a_picture_chosen_since_stays_where_it_was_put() {
        let moves =
            [("/g/a", "/g/b"), ("/g/b", "/g/a")].map(|(a, b)| (PathBuf::from(a), PathBuf::from(b)));
        let moves = BTreeMap::from(moves);
        let left_a_first = |path: &Path| Some(if path.ends_with("a") { 1 } else { 2 });
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        chosen(&store, "/g/a");
        chosen(&store, "/g/b");
        for _ in 0..2 {
            store
                .note_renames(&[(&["1"], &moves)], false, &left_a_first)
                .unwrap();
            // Chosen at `a` when its game had gone; the one at `b` before.
            assert_eq!(shown(&store, None, "/g/a"), "/g/a.png");
            assert_eq!(shown(&store, None, "/g/b"), "");
        }
    }

    /// A bulk rename has a History id for every few hundred games and hands
    /// all of them over at once.
    #[test]
    fn the_note_of_a_bulk_rename_grows_with_its_games_only() {
        let size = |games: usize| {
            let root = tempfile::tempdir().unwrap();
            let store = MetadataStore::new(root.path());
            let old = |n: usize| format!("/g/old {n}");
            let moves: BTreeMap<PathBuf, PathBuf> = (0..games)
                .map(|n| (old(n).into(), format!("/g/new {n}").into()))
                .collect();
            for n in 0..games {
                chosen(&store, &old(n));
            }
            let ids: Vec<String> = (0..games / 2).map(|n| format!("rename-{n:020}")).collect();
            let ids: Vec<&str> = ids.iter().map(String::as_str).collect();
            for _ in 0..2 {
                store
                    .note_renames(&[(&ids, &moves)], false, &|_| None)
                    .unwrap();
            }
            assert_eq!(shown(&store, None, "/g/new 3"), "/g/old 3.png");
            std::fs::metadata(store.root.join(RENAMED)).unwrap().len()
        };
        let (some, more) = (size(50), size(400));
        assert!(more < some * 9, "{some} {more}");
    }

    /// The old picture at the new name was there before the rename.
    #[test]
    fn a_picture_left_by_a_game_long_gone_is_not_shown_for_the_renamed_one() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        chosen(&store, "/g/a");
        chosen(&store, "/g/b");
        let moves = BTreeMap::from([(PathBuf::from("/g/a"), PathBuf::from("/g/b"))]);
        store
            .note_renames(&[(&["1"], &moves)], false, &|_| Some(2))
            .unwrap();
        assert_eq!(shown(&store, None, "/g/b"), "/g/a.png");
    }

    #[test]
    fn one_damaged_note_of_renamed_games_changes_nothing() {
        for (damaged, gone) in [(RENAMED, false), (RENAMED_TOO, false), (RENAMED, true)] {
            let root = tempfile::tempdir().unwrap();
            let store = MetadataStore::new(root.path());
            chosen(&store, "/g/a");
            chosen(&store, "/g/b");
            let trade = [("/g/a", "/g/b"), ("/g/b", "/g/a")];
            step(&store, "1", false, &trade);
            let file = store.root.join(damaged);
            match gone {
                true => std::fs::remove_file(&file).unwrap(),
                false => std::fs::write(&file, b"{ damaged").unwrap(),
            }
            assert_eq!(shown(&store, None, "/g/a"), "/g/b.png");
            assert_eq!(shown(&store, None, "/g/b"), "/g/a.png");
            // The next one puts both right again.
            step(&store, "1", true, &trade);
            assert_eq!(shown(&store, None, "/g/a"), "/g/a.png");
            assert!(store.places_in(damaged).unwrap().is_some());
        }
    }

    /// Both damaged: as if nothing had been renamed, and never an error for
    /// a look; nothing is written over what could not be read.
    #[test]
    fn with_both_notes_damaged_the_stored_records_are_still_read() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        chosen(&store, "/g/a");
        for name in [RENAMED, RENAMED_TOO] {
            std::fs::write(store.root.join(name), b"{ damaged").unwrap();
        }
        assert_eq!(shown(&store, None, "/g/a"), "/g/a.png");
        let moves = BTreeMap::from([(PathBuf::from("/g/a"), PathBuf::from("/g/b"))]);
        let noted = store.note_renames(&[(&["1"], &moves)], false, &|_| None);
        assert!(noted.is_err());
        assert_eq!(
            std::fs::read(store.root.join(RENAMED)).unwrap(),
            b"{ damaged"
        );
    }

    #[test]
    fn a_renamed_game_that_gains_a_checksum_brings_its_picture() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        chosen(&store, "/g/a");
        step(&store, "1", false, &[("/g/a", "/g/b")]);
        let sha1 = "c".repeat(40);
        let key = GameKey::from_sha1(&sha1).unwrap();
        assert!(store.reconcile(Path::new("/g/b"), &key).unwrap().merged);
        assert_eq!(shown(&store, Some(&sha1), "/g/b"), "/g/a.png");
        assert_eq!(shown(&store, None, "/g/b"), "/g/a.png");
    }

    #[test]
    fn a_damaged_or_foreign_record_is_an_error_so_a_save_cannot_erase_corrections() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        let path = store.record_path(&key());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, b"{ damaged").unwrap();
        assert!(store.load(&key()).is_err());
        assert!(
            store
                .update(&key(), |record| {
                    record.set_manual_field(MetadataField::Genre, "x", 1);
                    Ok(())
                })
                .is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"{ damaged");

        let other = GameRecord::new(GameKey::from_path(Path::new("/games/b.sfc")));
        std::fs::write(&path, serde_json::to_vec(&other).unwrap()).unwrap();
        assert!(store.load(&key()).is_err());
    }

    #[test]
    fn a_correction_beats_a_verified_fact_which_beats_every_provider() {
        let root = tempfile::tempdir().unwrap();
        let assets = AssetCache::new(root.path());
        let mut record = GameRecord::new(key());
        record.put_provider_record(
            Provider::TheGamesDb,
            provider_record(
                RecordState::Accepted,
                "42",
                &[
                    (MetadataField::Title, "Wrong Provider Title"),
                    (MetadataField::Genre, "Platform"),
                    (MetadataField::Developer, "Provider Dev"),
                ],
            ),
        );
        record.set_manual_field(MetadataField::Developer, "My Dev", 5);
        let base = AggregationInput {
            metadata: vec![verified(MetadataField::Title, "Super Mario World (USA)")],
            ..Default::default()
        };
        let resolved = resolve_game(&record, &assets, base, &ProviderPolicy::default());
        assert_eq!(
            resolved.fields[&MetadataField::Title].value,
            "Super Mario World (USA)"
        );
        assert_eq!(resolved.fields[&MetadataField::Developer].value, "My Dev");
        assert_eq!(
            resolved.fields[&MetadataField::Developer]
                .provenance
                .provider,
            Provider::Manual
        );
        assert_eq!(resolved.fields[&MetadataField::Genre].value, "Platform");
        assert_eq!(
            resolved.fields[&MetadataField::Genre].provenance.provider,
            Provider::TheGamesDb
        );
        assert!(
            resolved.fields[&MetadataField::Genre]
                .provenance
                .detail
                .contains("matched by file hash · record 42")
        );
        // A provider never supplies the title, with or without a verified
        // name: it is neither used nor offered as a competing value.
        assert!(
            !resolved
                .conflicts
                .iter()
                .any(|conflict| conflict.value == "Wrong Provider Title")
        );
        let unverified = resolve_game(
            &record,
            &assets,
            AggregationInput::default(),
            &ProviderPolicy::default(),
        );
        assert!(!unverified.fields.contains_key(&MetadataField::Title));
        assert_eq!(unverified.fields[&MetadataField::Genre].value, "Platform");
    }

    #[test]
    fn what_the_user_reviewed_survives_every_later_answer() {
        let accepted = |id: &str, genre: &str| {
            let mut record =
                provider_record(RecordState::Accepted, id, &[(MetadataField::Genre, genre)]);
            record.assets = vec![AssetReference {
                kind: AssetKind::CoverFront,
                url: format!("https://cdn.thegamesdb.net/images/original/{id}.jpg"),
                region: None,
            }];
            record
        };
        // Dismissed: the same answer again, accepted by id, stays dismissed.
        let mut record = GameRecord::new(key());
        assert!(record.put_provider_record(Provider::TheGamesDb, accepted("1", "old")));
        record.dismiss(Provider::TheGamesDb, 5).unwrap();
        assert!(!record.put_provider_record(Provider::TheGamesDb, accepted("1", "new")));
        let kept = &record.providers[&Provider::TheGamesDb];
        assert_eq!(kept.state, RecordState::Dismissed { at_unix_seconds: 5 });
        assert!(!kept.state.is_used());
        // A different game does not get past the dismissal either.
        assert!(!record.put_provider_record(Provider::TheGamesDb, accepted("2", "other")));
        assert_eq!(
            record.providers[&Provider::TheGamesDb]
                .provider_game_id
                .as_deref(),
            Some("1")
        );

        // Confirmed game A: an accepted answer for game B changes nothing;
        // a fresh answer for A updates its details and keeps the state.
        let mut record = GameRecord::new(key());
        let mut game_a = accepted("A", "a genre");
        game_a.state = RecordState::Suggested {
            reason: "title only".to_string(),
        };
        record.put_provider_record(Provider::TheGamesDb, game_a.clone());
        record.confirm(Provider::TheGamesDb, 7).unwrap();
        assert!(!record.put_provider_record(Provider::TheGamesDb, accepted("B", "b genre")));
        let kept = &record.providers[&Provider::TheGamesDb];
        assert_eq!(kept.provider_game_id.as_deref(), Some("A"));
        assert_eq!(kept.fields[&MetadataField::Genre], "a genre");
        assert_eq!(kept.assets, game_a.assets);
        assert_eq!(kept.state, RecordState::Confirmed { at_unix_seconds: 7 });
        assert!(!record.put_provider_record(Provider::TheGamesDb, accepted("A", "newer genre")));
        let kept = &record.providers[&Provider::TheGamesDb];
        assert_eq!(kept.fields[&MetadataField::Genre], "newer genre");
        assert_eq!(kept.state, RecordState::Confirmed { at_unix_seconds: 7 });
    }

    #[test]
    fn a_save_after_a_slow_lookup_keeps_what_the_user_did_meanwhile() {
        let root = tempfile::tempdir().unwrap();
        let store = MetadataStore::new(root.path());
        let suggestion = |id: &str| {
            provider_record(
                RecordState::Suggested {
                    reason: "title only".to_string(),
                },
                id,
                &[(MetadataField::Genre, "Guess")],
            )
        };
        let mut seed = GameRecord::new(key());
        seed.put_provider_record(Provider::SteamGridDb, suggestion("7"));
        seed.put_provider_record(
            Provider::Romm,
            provider_record(RecordState::Accepted, "3", &[]),
        );
        seed.set_manual_field(MetadataField::Publisher, "Old correction", 1);
        store.save(&seed).unwrap();

        // A scrape loads the record and is busy with a provider...
        let mut in_memory = store.load(&key()).unwrap();
        // ...while the user, in another process, corrects and reviews.
        store
            .update(&key(), |record| {
                record.set_manual_field(MetadataField::Developer, "My Dev", 2);
                record.clear_manual_field(MetadataField::Publisher);
                record.confirm(Provider::SteamGridDb, 2)?;
                record.dismiss(Provider::Romm, 2)
            })
            .unwrap();
        // The scrape comes back with a different guess and a new answer.
        in_memory.put_provider_record(Provider::SteamGridDb, suggestion("8"));
        in_memory.put_provider_record(
            Provider::TheGamesDb,
            provider_record(RecordState::Accepted, "42", &[]),
        );
        store.save_merged(&mut in_memory).unwrap();

        let saved = store.load(&key()).unwrap();
        assert_eq!(saved, in_memory);
        assert_eq!(
            saved.manual_fields[&MetadataField::Developer].value,
            "My Dev"
        );
        assert!(!saved.manual_fields.contains_key(&MetadataField::Publisher));
        let confirmed = &saved.providers[&Provider::SteamGridDb];
        assert_eq!(confirmed.provider_game_id.as_deref(), Some("7"));
        assert_eq!(
            confirmed.state,
            RecordState::Confirmed { at_unix_seconds: 2 }
        );
        assert_eq!(
            saved.providers[&Provider::Romm].state,
            RecordState::Dismissed { at_unix_seconds: 2 }
        );
        assert!(saved.providers.contains_key(&Provider::TheGamesDb));
    }

    #[test]
    fn a_disabled_provider_contributes_nothing_from_its_stored_record() {
        let root = tempfile::tempdir().unwrap();
        let assets = AssetCache::new(root.path());
        let mut record = GameRecord::new(key());
        record.put_provider_record(
            Provider::TheGamesDb,
            provider_record(
                RecordState::Accepted,
                "1",
                &[(MetadataField::Genre, "Platform")],
            ),
        );
        let mut policy = ProviderPolicy::default();
        let enabled = resolve_game(&record, &assets, AggregationInput::default(), &policy);
        assert_eq!(enabled.fields[&MetadataField::Genre].value, "Platform");
        policy.disabled.insert(Provider::TheGamesDb);
        let disabled = resolve_game(&record, &assets, AggregationInput::default(), &policy);
        assert!(disabled.fields.is_empty());
        assert!(disabled.provider_status.is_empty());
    }

    #[test]
    fn provider_priority_decides_between_providers_and_can_be_changed_without_refetching() {
        let root = tempfile::tempdir().unwrap();
        let assets = AssetCache::new(root.path());
        let mut record = GameRecord::new(key());
        record.put_provider_record(
            Provider::TheGamesDb,
            provider_record(
                RecordState::Accepted,
                "1",
                &[(MetadataField::Genre, "From TGDB")],
            ),
        );
        record.put_provider_record(
            Provider::Romm,
            provider_record(
                RecordState::Accepted,
                "2",
                &[
                    (MetadataField::Genre, "From RomM"),
                    (MetadataField::Description, "Only RomM has this"),
                ],
            ),
        );
        let mut policy = ProviderPolicy::default();
        policy
            .set_order_from_slugs(&["thegamesdb", "romm"])
            .unwrap();
        let resolved = resolve_game(&record, &assets, AggregationInput::default(), &policy);
        assert_eq!(resolved.fields[&MetadataField::Genre].value, "From TGDB");
        // Fallback: the lower provider still fills what the higher one lacks.
        assert_eq!(
            resolved.fields[&MetadataField::Description].value,
            "Only RomM has this"
        );
        policy
            .set_order_from_slugs(&["romm", "thegamesdb"])
            .unwrap();
        let resolved = resolve_game(&record, &assets, AggregationInput::default(), &policy);
        assert_eq!(resolved.fields[&MetadataField::Genre].value, "From RomM");
    }

    #[test]
    fn a_suggestion_is_not_used_until_confirmed_and_a_dismissed_one_stays_dismissed() {
        let root = tempfile::tempdir().unwrap();
        let assets = AssetCache::new(root.path());
        let mut record = GameRecord::new(key());
        let suggested = || {
            provider_record(
                RecordState::Suggested {
                    reason: "found by title only".to_string(),
                },
                "7",
                &[(MetadataField::Genre, "Guess")],
            )
        };
        assert!(record.put_provider_record(Provider::SteamGridDb, suggested()));
        let resolve = |record: &GameRecord| {
            resolve_game(
                record,
                &assets,
                AggregationInput::default(),
                &ProviderPolicy::default(),
            )
        };
        assert!(resolve(&record).fields.is_empty());
        assert_eq!(suggestions(&record, None).len(), 1);

        record.confirm(Provider::SteamGridDb, 9).unwrap();
        assert_eq!(
            resolve(&record).fields[&MetadataField::Genre].value,
            "Guess"
        );
        assert!(suggestions(&record, None).is_empty());
        // A refresh that only suggests again does not undo the confirmation.
        assert!(!record.put_provider_record(Provider::SteamGridDb, suggested()));
        assert!(record.providers[&Provider::SteamGridDb].state.is_used());

        record.dismiss(Provider::SteamGridDb, 10).unwrap();
        assert!(resolve(&record).fields.is_empty());
        assert!(!record.put_provider_record(Provider::SteamGridDb, suggested()));
        assert!(suggestions(&record, None).is_empty());
        // Nothing a provider says later gets past a dismissal; only the
        // user can change it (by confirming).
        let mut other = suggested();
        other.provider_game_id = Some("8".to_string());
        assert!(!record.put_provider_record(Provider::SteamGridDb, other));
        assert!(suggestions(&record, None).is_empty());
        assert!(record.confirm(Provider::TheGamesDb, 1).is_err());
    }

    #[test]
    fn not_found_never_erases_a_used_record() {
        let mut record = GameRecord::new(key());
        record.put_provider_record(
            Provider::TheGamesDb,
            provider_record(RecordState::Accepted, "1", &[]),
        );
        record.mark_not_found(Provider::TheGamesDb, 50);
        assert!(record.providers.contains_key(&Provider::TheGamesDb));
        assert!(record.not_found.is_empty());
        record.mark_not_found(Provider::SteamGridDb, 50);
        assert_eq!(record.not_found[&Provider::SteamGridDb], 50);
        // A later answer clears the mark.
        record.put_provider_record(
            Provider::SteamGridDb,
            provider_record(RecordState::Accepted, "3", &[]),
        );
        assert!(record.not_found.is_empty());
    }

    #[test]
    fn a_differing_provider_title_is_a_reviewable_note_and_changes_nothing() {
        let mut record = GameRecord::new(key());
        record.put_provider_record(
            Provider::Romm,
            provider_record(RecordState::Accepted, "1", &[]),
        );
        let name = VerifiedName {
            name: "Super Mario World (USA)".to_string(),
            source: "No-Intro".to_string(),
        };
        assert_eq!(
            suggestions(&record, Some(&name)),
            vec![Suggestion::TitleDiffers {
                provider: Provider::Romm,
                provider_title: "Provider Title".to_string(),
                verified_name: "Super Mario World (USA)".to_string(),
            }]
        );
        let same = VerifiedName {
            name: "Provider Title (Europe)".to_string(),
            source: "No-Intro".to_string(),
        };
        assert!(suggestions(&record, Some(&same)).is_empty());
    }

    #[test]
    fn artwork_is_offered_only_when_cached_and_a_chosen_picture_wins() {
        let root = tempfile::tempdir().unwrap();
        let assets = AssetCache::new(root.path());
        let mut record = GameRecord::new(key());
        let reference = AssetReference {
            kind: AssetKind::CoverFront,
            url: "https://cdn.thegamesdb.net/images/original/boxart/front/1-1.jpg".to_string(),
            region: None,
        };
        let mut with_asset = provider_record(RecordState::Accepted, "1", &[]);
        with_asset.assets.push(reference.clone());
        record.put_provider_record(Provider::TheGamesDb, with_asset);
        let resolve = |record: &GameRecord| {
            resolve_game(
                record,
                &assets,
                AggregationInput::default(),
                &ProviderPolicy::default(),
            )
        };
        assert!(resolve(&record).artwork.is_empty(), "not downloaded yet");

        // Put a file where the cache would have it.
        let name = crate::metadata_aggregation::artwork_cache_key(
            key().as_str(),
            Provider::TheGamesDb,
            AssetKind::CoverFront,
            &reference.url,
        );
        let cached = root
            .path()
            .join("assets/thegamesdb")
            .join(&name[..2])
            .join(format!("{name}.jpg"));
        std::fs::create_dir_all(cached.parent().unwrap()).unwrap();
        std::fs::write(&cached, b"\xff\xd8\xff").unwrap();
        let resolved = resolve(&record);
        assert_eq!(resolved.artwork[&AssetKind::CoverFront].path, cached);

        let mine = root.path().join("my-cover.png");
        std::fs::write(&mine, b"x").unwrap();
        record.set_manual_asset(AssetKind::CoverFront, &mine, 3);
        let resolved = resolve(&record);
        assert_eq!(resolved.artwork[&AssetKind::CoverFront].path, mine);
        assert_eq!(
            resolved.artwork[&AssetKind::CoverFront].provenance.provider,
            Provider::Manual
        );
        assert!(record.clear_manual_asset(AssetKind::CoverFront));
        assert_eq!(
            resolve(&record).artwork[&AssetKind::CoverFront].path,
            cached
        );
    }
}
