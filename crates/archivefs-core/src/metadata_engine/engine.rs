//! Single-game and bulk scraping.
//!
//! For one game the engine works out what is still missing, then walks the
//! enabled providers in priority order. A provider is asked only if it can
//! supply something missing, has not already been asked about this game, and
//! is not paused by a rate limit. After each answer the missing list is
//! recomputed, so the next provider is a fallback for what remains. Artwork
//! is downloaded as part of the same step: a picture the provider turns out
//! not to have leaves that kind missing, and the next provider is tried.
//!
//! A bulk run is the same thing over many games with a saved position, so it
//! can be stopped and continued. A library larger than one batch is worked
//! through batch by batch ([`batches`]); a provider's rate-limit pause can be
//! saved so it holds across batches and runs ([`Scraper::with_saved_pauses`]).

pub mod batches;

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::assets::{
    AssetCache, AssetDownloader, DownloadError, DownloadQueue, DownloadQueueState,
};
use super::evidence::{
    CandidateIdentity, GameEvidence, GameKey, HELD_BEFORE_AUTOMATIC, HELD_FILE_NAME,
    HELD_TITLE_ONLY, MatchBasis, MatchDecision, decide, same_title, title_key,
};
use super::policy::{ProviderPolicy, ScrapeMode};
use super::provider::{
    Capabilities, ProviderCandidate, ScrapeOutcome, ScrapeProvider, ScrapeQuery,
};
use super::providers::libretro_thumbnails::thumbnail_name;
use super::store::{
    AskedFor, GameRecord, IDENTITY_FIELDS, MetadataStore, ProviderRecord, RecordState,
};
use crate::metadata_aggregation::{AssetKind, MetadataField, Provider};

pub const BULK_JOB_FILE_NAME: &str = "bulk-job.json";
/// Providers paused by a rate limit, with the time each may be asked again.
pub const PAUSES_FILE_NAME: &str = "provider-pauses.json";
const MAX_PAUSES_BYTES: u64 = 16 * 1024;
/// Screenshots kept per provider per game.
pub const MAX_SCREENSHOTS: usize = 4;
const DEFAULT_PAUSE_SECONDS: u64 = 60 * 60;

/// What EmuWiz already has for the game from sources stronger than any
/// provider (verified catalogue facts, the local catalogue, artwork already
/// on disk). The engine never asks a provider for these.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KnownFacts {
    pub fields: BTreeSet<MetadataField>,
    pub assets: BTreeSet<AssetKind>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrapeRequest {
    pub want_fields: Vec<MetadataField>,
    pub want_assets: Vec<AssetKind>,
}

impl Default for ScrapeRequest {
    fn default() -> Self {
        Self {
            want_fields: vec![
                MetadataField::Description,
                MetadataField::ReleaseDate,
                MetadataField::Developer,
                MetadataField::Publisher,
                MetadataField::Genre,
                MetadataField::Players,
                MetadataField::Rating,
            ],
            want_assets: vec![
                AssetKind::CoverFront,
                AssetKind::Screenshot,
                AssetKind::TitleScreen,
                AssetKind::Logo,
                AssetKind::HeroBackground,
                AssetKind::Icon,
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProviderStep {
    /// The provider's record is used.
    Used {
        new_lookup: bool,
        downloaded: usize,
        queued: usize,
    },
    /// The provider's best record is kept for review.
    Suggested {
        reason: String,
    },
    NotFound,
    /// Nothing still missing is something this provider offers.
    NothingToAdd,
    /// Asked before; the stored answer (a suggestion or a dismissal) stands.
    AlreadyAsked,
    /// Answered "not found" recently.
    NotFoundRecently,
    /// Rate limited earlier in this run.
    Paused,
    /// The provider is in the priority list but not set up in this build or
    /// session.
    NoClient,
    NotApplicable {
        detail: String,
    },
    NotConfigured {
        detail: String,
    },
    RateLimited {
        detail: String,
    },
    Unavailable {
        detail: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScrapeReport {
    pub key: GameKey,
    pub steps: Vec<(Provider, ProviderStep)>,
    pub missing_fields: Vec<MetadataField>,
    pub missing_assets: Vec<AssetKind>,
    pub lookups: usize,
    pub downloaded: usize,
    pub queued: usize,
    /// Pictures not fetched only because of a pause or a passing failure.
    pub deferred: usize,
    pub suggestions: usize,
    pub cancelled: bool,
}

/// What a picture waiting to be downloaded counts as.
#[derive(Clone, Copy)]
enum Waiting {
    /// On its way: not missing.
    Counts,
    /// Missing once its time has come.
    UntilDue(u64),
    IsMissing,
}

pub struct Scraper<'a> {
    pub store: &'a MetadataStore,
    pub assets: &'a AssetCache,
    pub policy: &'a ProviderPolicy,
    pub providers: Vec<&'a dyn ScrapeProvider>,
    /// Downloads artwork as part of the scrape. Without it, artwork is only
    /// queued (when `queue` is set) for a later [`DownloadQueue::run`].
    pub downloader: Option<&'a AssetDownloader<'a>>,
    pub queue: Option<&'a DownloadQueue>,
    paused_until: RefCell<BTreeMap<Provider, u64>>,
    /// Where pauses are saved, so the next batch or run keeps them.
    pauses_file: Option<PathBuf>,
    /// Nobody else is asked, whatever the policy allows.
    only: RefCell<Option<Vec<Provider>>>,
}

impl<'a> Scraper<'a> {
    pub fn new(
        store: &'a MetadataStore,
        assets: &'a AssetCache,
        policy: &'a ProviderPolicy,
        providers: Vec<&'a dyn ScrapeProvider>,
    ) -> Self {
        Self {
            store,
            assets,
            policy,
            providers,
            downloader: None,
            queue: None,
            paused_until: RefCell::new(BTreeMap::new()),
            pauses_file: None,
            only: RefCell::new(None),
        }
    }

    /// Asks only these providers, of those the policy allows.
    pub fn ask_only(&self, providers: Vec<Provider>) {
        *self.only.borrow_mut() = Some(providers);
    }

    pub fn asks_only(&self) -> Option<Vec<Provider>> {
        self.only.borrow().clone()
    }

    /// Keeps rate-limit pauses in the engine folder: pauses saved by an
    /// earlier run are honoured, and pauses met in this run are saved, so a
    /// provider that asked EmuWiz to wait is not asked again by the next
    /// batch or run before its time.
    pub fn with_saved_pauses(mut self, engine_root: &Path) -> Result<Self, String> {
        let path = engine_root.join(PAUSES_FILE_NAME);
        let saved = super::read_json::<BTreeMap<Provider, u64>>(&path, MAX_PAUSES_BYTES)?
            .unwrap_or_default();
        self.paused_until.borrow_mut().extend(saved);
        self.pauses_file = Some(path);
        Ok(self)
    }

    /// When `provider` may be asked again, if it is paused at `now`.
    pub fn paused_until(&self, provider: Provider, now_unix_seconds: u64) -> Option<u64> {
        self.paused_until
            .borrow()
            .get(&provider)
            .copied()
            .filter(|until| *until > now_unix_seconds)
    }

    fn save_pauses(&self, now_unix_seconds: u64) -> Result<(), String> {
        let Some(path) = self.pauses_file.as_deref() else {
            return Ok(());
        };
        let current: BTreeMap<Provider, u64> = self
            .paused_until
            .borrow()
            .iter()
            .filter(|(_, until)| **until > now_unix_seconds)
            .map(|(provider, until)| (*provider, *until))
            .collect();
        super::write_json(path, &current)
    }

    pub fn with_downloads(
        mut self,
        downloader: Option<&'a AssetDownloader<'a>>,
        queue: Option<&'a DownloadQueue>,
    ) -> Self {
        self.downloader = downloader;
        self.queue = queue;
        self
    }

    fn client(&self, provider: Provider) -> Option<&'a dyn ScrapeProvider> {
        self.providers
            .iter()
            .copied()
            .find(|client| client.id() == provider)
    }

    /// What is still missing for the game after everything already stored.
    ///
    /// With `ask_again` (a refresh), a field a provider already supplied
    /// still counts as wanted, so providers are asked again. What the user
    /// corrected, what is already known locally and verified identity never
    /// count as wanted, and a picture already downloaded is not fetched
    /// twice.
    fn missing(
        &self,
        record: &GameRecord,
        evidence: &GameEvidence,
        known: &KnownFacts,
        request: &ScrapeRequest,
        queue_state: &DownloadQueueState,
        ask_again: bool,
        waiting: Waiting,
    ) -> (Vec<MetadataField>, Vec<AssetKind>) {
        // A disabled provider's stored record is not shown, so what it
        // supplied still counts as missing and the next provider is asked.
        let used = || {
            record
                .providers
                .iter()
                .filter(|(provider, provider_record)| {
                    provider_record.state.is_used() && !self.policy.disabled.contains(*provider)
                })
        };
        let fields = request
            .want_fields
            .iter()
            .copied()
            .filter(|field| {
                !known.fields.contains(field)
                    && !record.manual_fields.contains_key(field)
                    && !(evidence.verified.is_some() && IDENTITY_FIELDS.contains(field))
                    && !(!ask_again
                        && used().any(|(_, provider_record)| {
                            provider_record
                                .fields
                                .get(field)
                                .is_some_and(|value| !value.trim().is_empty())
                        }))
            })
            .collect();
        let assets = request
            .want_assets
            .iter()
            .copied()
            .filter(|kind| {
                !known.assets.contains(kind)
                    && !record
                        .manual_assets
                        .get(kind)
                        .is_some_and(|manual| manual.path.is_file())
                    // A picture the cache already holds from a local source
                    // (the front-end's own artwork, a RomM copy, one the person
                    // picked) is used before any provider is asked for that kind.
                    && !self
                        .assets
                        .get(&record.key, *kind, &[], &[])
                        .is_some_and(|held| held.origin == super::cache_index::AssetSource::LocalReference)
                    && !used().any(|(provider, provider_record)| {
                        provider_record
                            .assets
                            .iter()
                            .filter(|reference| reference.kind == *kind)
                            .any(|reference| {
                                (match waiting {
                                    Waiting::Counts => queue_state.is_pending(
                                        &record.key,
                                        *provider,
                                        reference,
                                    ),
                                    Waiting::UntilDue(now) => queue_state.is_held_back(
                                        &record.key,
                                        *provider,
                                        reference,
                                        now,
                                    ),
                                    Waiting::IsMissing => false,
                                })
                                    || self
                                        .assets
                                        .cached(&record.key, *provider, reference)
                                        .is_some()
                            })
                    })
            })
            .collect();
        (fields, assets)
    }

    /// Scrapes one game. Corrections, verified facts and reviewed
    /// suggestions are never changed.
    pub fn scrape_game(
        &self,
        evidence: &GameEvidence,
        known: &KnownFacts,
        request: &ScrapeRequest,
        now_unix_seconds: u64,
        cancel: Option<&AtomicBool>,
    ) -> Result<ScrapeReport, String> {
        // A game that has gained a content hash brings along what was stored
        // under its path (corrections, chosen pictures, reviews).
        if let Some(path) = evidence.local_path.as_deref() {
            self.store.reconcile(path, &evidence.key)?;
        }
        let mut record = self.store.load(&evidence.key)?;
        if reconsider(&mut record, evidence) && !record.is_empty() {
            self.store.save_merged(&mut record)?;
        }
        let pauses_before = self.paused_until.borrow().clone();
        let mut queue_state = match self.queue {
            Some(queue) => queue.load()?,
            None => DownloadQueueState::default(),
        };
        let queue_before = queue_state.clone();
        // What was not there is looked for again after the same time as a
        // "not found".
        let long_ago = now_unix_seconds.saturating_sub(self.policy.not_found_seconds());
        if long_ago > 0 {
            queue_state.forget_failures_before(&evidence.key, long_ago);
        }
        let mut report = ScrapeReport {
            key: evidence.key.clone(),
            steps: Vec::new(),
            missing_fields: Vec::new(),
            missing_assets: Vec::new(),
            lookups: 0,
            downloaded: 0,
            queued: 0,
            deferred: 0,
            suggestions: 0,
            cancelled: false,
        };
        let refresh = self.policy.mode == ScrapeMode::Refresh;
        // The one place every online provider is asked from. Nothing about a
        // linked game whose real place is outside the game folders is sent
        // (no fingerprint, serial, title or name) unless its link is
        // authorised for online lookups. RomM answers from a local cache.
        let not_online = evidence
            .local_path
            .as_deref()
            .and_then(|path| crate::scan_links::online_lookup_allowed(path).err());
        // Kinds a provider has but could not deliver just now: another
        // provider is not asked for the same picture meanwhile.
        let mut put_off = BTreeSet::new();
        for provider in self.policy.askable_order() {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                report.cancelled = true;
                break;
            }
            if self
                .only
                .borrow()
                .as_ref()
                .is_some_and(|only| !only.contains(&provider))
            {
                continue;
            }
            if provider != Provider::Romm
                && let Some(reason) = &not_online
            {
                report.steps.push((
                    provider,
                    ProviderStep::NotApplicable {
                        detail: reason.clone(),
                    },
                ));
                continue;
            }
            // A picture that failed before for a passing reason is tried
            // again here; without a downloader it goes on waiting.
            let waiting = if self.downloader.is_some() {
                Waiting::UntilDue(now_unix_seconds)
            } else {
                Waiting::Counts
            };
            let (missing_fields, mut missing_assets) = self.missing(
                &record,
                evidence,
                known,
                request,
                &queue_state,
                refresh,
                waiting,
            );
            missing_assets.retain(|kind| !put_off.contains(kind));
            if missing_fields.is_empty() && missing_assets.is_empty() {
                break;
            }
            let Some(client) = self.client(provider) else {
                report.steps.push((provider, ProviderStep::NoClient));
                continue;
            };
            let capabilities = client.capabilities();
            let wants_ids = capabilities.provider_ids && record.provider_ids.is_empty();
            if !capabilities.offers_any(&missing_fields, &missing_assets) && !wants_ids {
                report.steps.push((provider, ProviderStep::NothingToAdd));
                continue;
            }
            let stored_state = record
                .providers
                .get(&provider)
                .map(|stored| stored.state.clone());
            let mut new_lookup = false;
            // The stored answer came from a search for less than is wanted
            // now: what it has is used, and the rest is asked for.
            let unasked = record.was_not_asked(
                provider,
                missing_fields
                    .iter()
                    .copied()
                    .filter(|field| capabilities.fields.contains(field)),
                missing_assets
                    .iter()
                    .copied()
                    .filter(|kind| capabilities.assets.contains(kind)),
            );
            // It left something out long ago, and may have it now.
            let outdated = capabilities.offers_any(&missing_fields, &missing_assets)
                && record.providers.get(&provider).is_some_and(|stored| {
                    long_ago > 0 && stored.fetched_at_unix_seconds <= long_ago
                });
            let widens = (unasked || outdated)
                && !refresh
                && stored_state.as_ref().is_some_and(RecordState::is_used);
            let needs_lookup = match &stored_state {
                Some(state) if state.is_used() => refresh || unasked || outdated,
                Some(RecordState::Suggested { reason }) if held_is_outdated(reason, evidence) => {
                    true
                }
                Some(_) => {
                    if !refresh {
                        report.steps.push((provider, ProviderStep::AlreadyAsked));
                        continue;
                    }
                    true
                }
                None => {
                    let recently_not_found = record.not_found.get(&provider).is_some_and(|at| {
                        now_unix_seconds < at.saturating_add(self.policy.not_found_seconds())
                    });
                    if recently_not_found && !refresh && !unasked {
                        report
                            .steps
                            .push((provider, ProviderStep::NotFoundRecently));
                        continue;
                    }
                    true
                }
            };
            let paused = needs_lookup && self.paused_until(provider, now_unix_seconds).is_some();
            if paused {
                report.steps.push((provider, ProviderStep::Paused));
                if !widens {
                    continue;
                }
            }
            if needs_lookup && !paused {
                // An answer replaces the details held from this provider, so
                // those are asked for again along with the new ones.
                let mut want_fields = missing_fields.clone();
                if widens && let Some(stored) = record.providers.get(&provider) {
                    want_fields.extend(
                        stored
                            .fields
                            .keys()
                            .filter(|field| !missing_fields.contains(field)),
                    );
                }
                let before = AnsweredBefore::of(&record, provider, unasked);
                let in_use = record.providers.get(&provider).filter(|_| widens).cloned();
                report.lookups += 1;
                new_lookup = true;
                let outcome = client.lookup(
                    &ScrapeQuery {
                        evidence,
                        provider_ids: &record.provider_ids,
                        want_fields: &want_fields,
                        want_assets: &missing_assets,
                    },
                    now_unix_seconds,
                );
                let answered = matches!(outcome, ScrapeOutcome::Found(_) | ScrapeOutcome::NotFound);
                let step = match outcome {
                    ScrapeOutcome::Found(candidates) => self.keep_best(
                        &mut record,
                        provider,
                        evidence,
                        candidates,
                        now_unix_seconds,
                    ),
                    ScrapeOutcome::NotFound => {
                        record.mark_not_found(provider, now_unix_seconds);
                        Some(ProviderStep::NotFound)
                    }
                    ScrapeOutcome::NotApplicable { detail } => {
                        Some(ProviderStep::NotApplicable { detail })
                    }
                    ScrapeOutcome::NotConfigured { detail } => {
                        Some(ProviderStep::NotConfigured { detail })
                    }
                    ScrapeOutcome::RateLimited {
                        retry_after_seconds,
                        detail,
                    } => {
                        self.paused_until.borrow_mut().insert(
                            provider,
                            now_unix_seconds + retry_after_seconds.unwrap_or(DEFAULT_PAUSE_SECONDS),
                        );
                        Some(ProviderStep::RateLimited { detail })
                    }
                    ScrapeOutcome::Unavailable { detail } => {
                        Some(ProviderStep::Unavailable { detail })
                    }
                };
                // Asked only for more: another game's answer does not push out
                // the one in use, nor its pictures.
                let another = in_use.filter(|in_use| {
                    record
                        .providers
                        .get(&provider)
                        .is_some_and(|now| now.provider_game_id != in_use.provider_game_id)
                });
                if let Some(in_use) = another {
                    record.providers.insert(provider, in_use);
                }
                if answered {
                    // Also when it had nothing new: the next look is due only
                    // after the same time again.
                    if widens && let Some(stored) = record.providers.get_mut(&provider) {
                        stored.fetched_at_unix_seconds = now_unix_seconds;
                    }
                    before.note(
                        &mut record,
                        provider,
                        &capabilities,
                        &want_fields,
                        &missing_assets,
                    );
                }
                self.store.save_merged(&mut record)?;
                // Nothing more was found: what was held is still used.
                let step = step.filter(|step| !(widens && *step == ProviderStep::NotFound));
                if let Some(step) = step {
                    if matches!(step, ProviderStep::Suggested { .. }) {
                        report.suggestions += 1;
                    }
                    report.steps.push((provider, step));
                    if !widens {
                        continue;
                    }
                }
            }
            // The provider's record is used: fetch the artwork still missing.
            let (downloaded, queued, cancelled) = self.fetch_assets(
                &mut report.deferred,
                &record,
                provider,
                &missing_assets,
                &mut queue_state,
                now_unix_seconds,
                cancel,
            );
            report.downloaded += downloaded;
            report.queued += queued;
            if let Some(stored) = record.providers.get(&provider) {
                put_off.extend(
                    stored
                        .assets
                        .iter()
                        .filter(|reference| {
                            missing_assets.contains(&reference.kind)
                                && queue_state.is_pending(&record.key, provider, reference)
                        })
                        .map(|reference| reference.kind),
                );
            }
            report.steps.push((
                provider,
                ProviderStep::Used {
                    new_lookup,
                    downloaded,
                    queued,
                },
            ));
            if cancelled {
                report.cancelled = true;
                break;
            }
        }
        if let Some(queue) = self.queue
            && queue_state != queue_before
        {
            queue.save(&queue_state)?;
        }
        if *self.paused_until.borrow() != pauses_before {
            self.save_pauses(now_unix_seconds)?;
        }
        if let Some(path) = evidence.local_path.as_deref()
            && !record.is_empty()
        {
            self.store.link_path(path, &evidence.key)?;
        }
        let (missing_fields, missing_assets) = self.missing(
            &record,
            evidence,
            known,
            request,
            &queue_state,
            false,
            Waiting::Counts,
        );
        // A picture still waiting from an earlier run was put off as well:
        // without this the game would count as finished.
        if report.deferred == 0 && self.downloader.is_some() {
            let (_, with_waiting) = self.missing(
                &record,
                evidence,
                known,
                request,
                &queue_state,
                false,
                Waiting::IsMissing,
            );
            report.deferred = with_waiting.len() - missing_assets.len();
        }
        // Stopped with nothing left to do is finished, not interrupted.
        if missing_fields.is_empty() && missing_assets.is_empty() {
            report.cancelled = false;
        }
        report.missing_fields = missing_fields;
        report.missing_assets = missing_assets;
        Ok(report)
    }

    /// Stores the first accepted candidate, else the first suggestion, else
    /// "not found". Returns `None` when a record is now in use.
    fn keep_best(
        &self,
        record: &mut GameRecord,
        provider: Provider,
        evidence: &GameEvidence,
        candidates: Vec<ProviderCandidate>,
        now_unix_seconds: u64,
    ) -> Option<ProviderStep> {
        let mut first_suggestion: Option<(ProviderCandidate, String)> = None;
        // Two different provider records that both match by title (for
        // example two releases both called "Tetris") prove nothing about
        // which one this game is: neither is accepted.
        let title_matches: std::collections::BTreeSet<Option<&str>> = candidates
            .iter()
            .filter(|candidate| candidate.basis == Some(MatchBasis::TitlePlatform))
            .filter(|candidate| {
                decide(
                    evidence,
                    &CandidateIdentity {
                        title: candidate.title.as_deref(),
                        platform: candidate.platform.as_deref(),
                        basis: MatchBasis::TitlePlatform,
                    },
                ) == MatchDecision::Accepted
            })
            .map(|candidate| candidate.provider_game_id.as_deref())
            .collect();
        let several_title_matches = title_matches.len() > 1;
        drop(title_matches);
        // Every record of this title on the provider, to tell one from many.
        let namesakes: std::collections::BTreeSet<Option<String>> = candidates
            .iter()
            .filter(|candidate| {
                candidate
                    .title
                    .as_deref()
                    .is_some_and(|title| same_title(evidence, title))
                    && candidate.platform == evidence.platform
            })
            .map(|candidate| candidate.provider_game_id.clone())
            .collect();
        let one_namesake = namesakes.len() == 1;
        for candidate in candidates {
            let basis = candidate.basis.unwrap_or(MatchBasis::TitleOnly);
            let ambiguous_title = several_title_matches && basis == MatchBasis::TitlePlatform;
            let mut decision = decide(
                evidence,
                &CandidateIdentity {
                    title: candidate.title.as_deref(),
                    platform: candidate.platform.as_deref(),
                    basis,
                },
            );
            // Good enough for pictures and descriptions, which is all a
            // provider record ever supplies: never a title, a platform or
            // verification. IGDB confirms the platform and must have one
            // record of the title; SteamGridDB has no platforms and offers a
            // title only when exactly one of its games has it.
            let titled = candidate
                .title
                .as_deref()
                .is_some_and(|title| same_title(evidence, title));
            if matches!(decision, MatchDecision::Suggestion { .. })
                && match (provider, basis) {
                    (Provider::Igdb | Provider::TheGamesDb, MatchBasis::TitlePlatform) => {
                        titled
                            && one_namesake
                            && evidence.platform.is_some()
                            && candidate.platform == evidence.platform
                    }
                    (Provider::SteamGridDb, MatchBasis::TitleOnly) => titled,
                    // The picture address is the file's own name in the
                    // platform's folder, and the person asked for that.
                    (Provider::LibretroThumbnails, MatchBasis::VerifiedNamePlatform) => {
                        evidence.send_unverified_name && evidence.platform.is_some()
                    }
                    _ => false,
                }
            {
                decision = MatchDecision::Accepted;
            }
            match decision {
                MatchDecision::Accepted if ambiguous_title => {
                    if first_suggestion.is_none() {
                        first_suggestion = Some((
                            candidate,
                            "more than one of the provider's records has this title".to_string(),
                        ));
                    }
                }
                MatchDecision::Accepted => {
                    let provider_ids = candidate.provider_ids.clone();
                    record.put_provider_record(
                        provider,
                        to_record(candidate, basis, RecordState::Accepted, now_unix_seconds),
                    );
                    // What the user confirmed or dismissed stays as it was.
                    let used = record
                        .providers
                        .get(&provider)
                        .is_some_and(|kept| kept.state.is_used());
                    if !used {
                        return Some(ProviderStep::AlreadyAsked);
                    }
                    if matches!(
                        basis,
                        MatchBasis::Hash | MatchBasis::Serial | MatchBasis::ProviderIdFromHash
                    ) {
                        for (other, id) in provider_ids {
                            // An id the user rejected is not learned again.
                            if record.may_learn_provider_id(other, &id) {
                                record.provider_ids.entry(other).or_insert(id);
                            }
                        }
                    }
                    return None;
                }
                MatchDecision::Suggestion { reason } => {
                    if first_suggestion.is_none() {
                        first_suggestion = Some((candidate, reason));
                    }
                }
                MatchDecision::Rejected { .. } => {}
            }
        }
        match first_suggestion {
            Some((candidate, reason)) => {
                let basis = candidate.basis.unwrap_or(MatchBasis::TitleOnly);
                let stored = record.put_provider_record(
                    provider,
                    to_record(
                        candidate,
                        basis,
                        RecordState::Suggested {
                            reason: reason.clone(),
                        },
                        now_unix_seconds,
                    ),
                );
                if stored {
                    Some(ProviderStep::Suggested { reason })
                } else if record
                    .providers
                    .get(&provider)
                    .is_some_and(|kept| kept.state.is_used())
                {
                    // A refresh that only suggests leaves the used record.
                    None
                } else {
                    Some(ProviderStep::AlreadyAsked)
                }
            }
            None => {
                record.mark_not_found(provider, now_unix_seconds);
                if record
                    .providers
                    .get(&provider)
                    .is_some_and(|kept| kept.state.is_used())
                {
                    None
                } else {
                    Some(ProviderStep::NotFound)
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fetch_assets(
        &self,
        deferred: &mut usize,
        record: &GameRecord,
        provider: Provider,
        missing_assets: &[AssetKind],
        queue_state: &mut DownloadQueueState,
        now_unix_seconds: u64,
        cancel: Option<&AtomicBool>,
    ) -> (usize, usize, bool) {
        let Some(provider_record) = record.providers.get(&provider) else {
            return (0, 0, false);
        };
        let (mut downloaded, mut queued) = (0, 0);
        for kind in missing_assets {
            let limit = if *kind == AssetKind::Screenshot {
                MAX_SCREENSHOTS
            } else {
                1
            };
            let mut have = 0;
            for reference in provider_record
                .assets
                .iter()
                .filter(|reference| reference.kind == *kind)
            {
                if have >= limit {
                    break;
                }
                if queue_state.has_failed(&record.key, provider, reference) {
                    continue;
                }
                let waits = if self.downloader.is_some() {
                    queue_state.is_held_back(&record.key, provider, reference, now_unix_seconds)
                } else {
                    queue_state.is_pending(&record.key, provider, reference)
                };
                if waits {
                    have += 1;
                    continue;
                }
                // The provider asked for a pause (here or in a lookup):
                // nothing more is requested from it until then.
                if let Some(until) = self.paused_until(provider, now_unix_seconds) {
                    *deferred += 1;
                    if self.queue.is_some()
                        && queue_state.enqueue_not_before(&record.key, provider, reference, until)
                    {
                        queued += 1;
                        have += 1;
                    }
                    continue;
                }
                let Some(downloader) = self.downloader else {
                    if self.queue.is_some() && queue_state.enqueue(&record.key, provider, reference)
                    {
                        queued += 1;
                        have += 1;
                    }
                    continue;
                };
                match downloader.download(&record.key, provider, reference, cancel) {
                    Ok(_) => {
                        queue_state.no_longer_pending(&record.key, provider, reference);
                        downloaded += 1;
                        have += 1;
                    }
                    Err(DownloadError::Cancelled) => return (downloaded, queued, true),
                    Err(error) if error.is_permanent() => {
                        queue_state.no_longer_pending(&record.key, provider, reference);
                        queue_state.remember_failure(
                            &record.key,
                            provider,
                            reference,
                            error.detail(),
                            now_unix_seconds,
                        );
                    }
                    Err(DownloadError::RateLimited {
                        retry_after_seconds,
                    }) => {
                        // Keep the provider's own wait, pause it for the
                        // rest of this run, and queue the picture for then.
                        let until =
                            now_unix_seconds + retry_after_seconds.unwrap_or(DEFAULT_PAUSE_SECONDS);
                        self.paused_until.borrow_mut().insert(provider, until);
                        *deferred += 1;
                        if self.queue.is_some()
                            && queue_state.enqueue_not_before(
                                &record.key,
                                provider,
                                reference,
                                until,
                            )
                        {
                            queued += 1;
                            have += 1;
                        }
                    }
                    Err(_) => {
                        // Temporary: keep it for a later run, and do not
                        // fetch the same kind from another provider meanwhile.
                        *deferred += 1;
                        if self.queue.is_some()
                            && queue_state.enqueue(&record.key, provider, reference)
                        {
                            queued += 1;
                            have += 1;
                        }
                    }
                }
            }
        }
        (downloaded, queued, false)
    }
}

/// What was known of a provider before it was asked again.
struct AnsweredBefore {
    answered: bool,
    game: Option<Option<String>>,
}

impl AnsweredBefore {
    /// An old "not found" asked again as a whole says nothing any more.
    fn of(record: &GameRecord, provider: Provider, unasked: bool) -> Self {
        let stored = record.providers.get(&provider);
        Self {
            answered: stored.is_some() || unasked,
            game: stored.map(|stored| stored.provider_game_id.clone()),
        }
    }

    /// Notes what the answer now held was asked for, unless that is all the
    /// provider offers. Whatever it gave unasked counts as asked for.
    fn note(
        self,
        record: &mut GameRecord,
        provider: Provider,
        offers: &Capabilities,
        fields: &[MetadataField],
        assets: &[AssetKind],
    ) {
        let stored = record.providers.get(&provider);
        let same_answer = match (&self.game, stored) {
            (Some(before), Some(now)) => *before == now.provider_game_id,
            _ => true,
        };
        let mut asked = AskedFor::default();
        if self.answered && same_answer {
            match record.asked_for.get(&provider) {
                Some(note) => asked = note.clone(),
                // Asked for everything already.
                None => return,
            }
        }
        asked.fields.extend(fields);
        asked.assets.extend(assets);
        if let Some(stored) = stored {
            asked.fields.extend(stored.fields.keys());
            asked
                .assets
                .extend(stored.assets.iter().map(|asset| asset.kind));
        }
        asked.fields.retain(|field| offers.fields.contains(field));
        asked.assets.retain(|kind| offers.assets.contains(kind));
        let everything = offers
            .fields
            .iter()
            .all(|field| asked.fields.contains(field))
            && offers.assets.iter().all(|kind| asked.assets.contains(kind));
        if everything {
            record.asked_for.remove(&provider);
        } else {
            record.asked_for.insert(provider, asked);
        }
    }
}

fn to_record(
    candidate: ProviderCandidate,
    basis: MatchBasis,
    state: RecordState,
    now_unix_seconds: u64,
) -> ProviderRecord {
    let mut fields = candidate.fields;
    fields.retain(|_, value| !value.trim().is_empty());
    if let Some(title) = candidate
        .title
        .as_deref()
        .filter(|title| !title.trim().is_empty())
    {
        fields
            .entry(MetadataField::Title)
            .or_insert_with(|| title.trim().to_string());
    }
    ProviderRecord {
        provider_game_id: candidate.provider_game_id,
        title: candidate.title,
        fetched_at_unix_seconds: now_unix_seconds,
        basis,
        state,
        fields,
        assets: candidate.assets,
    }
}

/// What a verified game is looked up as. `None` while it is not verified.
fn identity_of(evidence: &GameEvidence) -> Option<String> {
    let verified = evidence.verified.as_ref()?;
    Some(format!(
        "{}|{}",
        evidence.platform.as_deref().unwrap_or_default(),
        title_key(&verified.name)
    ))
}

/// Judges a stored record again against what is known about the game now,
/// from the stored answers alone: no request is made. A held match that now
/// holds is used; when the game has a new verified identity, answers that do
/// not fit it and "not found" results are dropped so they are asked again.
/// What the person confirmed or dismissed is never touched. `true` when the
/// record changed.
pub fn reconsider(record: &mut GameRecord, evidence: &GameEvidence) -> bool {
    let identity = identity_of(evidence);
    let newly_identified = identity.is_some() && record.looked_up_as != identity;
    let file_name = evidence
        .verified
        .as_ref()
        .map(|verified| verified.name.as_str())
        .or(evidence.sendable_hint())
        .map(|name| thumbnail_name(name.trim()));
    let mut changed = false;
    let mut ask_again = Vec::new();
    for (provider, held) in &mut record.providers {
        let RecordState::Suggested { reason } = &held.state else {
            continue;
        };
        let titled = held
            .title
            .as_deref()
            .is_some_and(|title| same_title(evidence, title));
        let holds = match (*provider, held.basis) {
            (Provider::LibretroThumbnails, MatchBasis::VerifiedNamePlatform) => {
                evidence.platform.is_some()
                    && held
                        .provider_game_id
                        .as_deref()
                        .and_then(|id| id.split_once('/'))
                        .is_some_and(|(_, name)| Some(name) == file_name.as_deref())
            }
            // The title is passed on only when one game has it.
            (Provider::SteamGridDb, MatchBasis::TitleOnly) => titled && reason == HELD_TITLE_ONLY,
            _ => false,
        };
        if holds {
            held.state = RecordState::Accepted;
            changed = true;
        } else if newly_identified && !titled {
            ask_again.push(*provider);
        }
    }
    for provider in ask_again {
        record.providers.remove(&provider);
        changed = true;
    }
    if newly_identified {
        record.not_found.clear();
        record.looked_up_as = identity;
        changed = true;
    }
    changed
}

/// Whether a game that already has answers is worth another run.
pub fn needs_another_look(record: &GameRecord, evidence: &GameEvidence) -> bool {
    reconsider(&mut record.clone(), evidence)
        || record.providers.values().any(|held| match &held.state {
            RecordState::Suggested { reason } => held_is_outdated(reason, evidence),
            _ => false,
        })
}

/// Whether a match held for `reason` would be asked about again.
fn held_is_outdated(reason: &str, evidence: &GameEvidence) -> bool {
    HELD_BEFORE_AUTOMATIC.contains(&reason)
        || (reason == HELD_FILE_NAME
            && (evidence.verified.is_some() || evidence.send_unverified_name))
}

/// One game of a bulk run.
#[derive(Debug, Clone)]
pub struct BulkItem {
    pub evidence: GameEvidence,
    pub known: KnownFacts,
}

/// The saved position and totals of a bulk run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BulkJobState {
    /// Identifies the list of games: a run only continues the same list.
    pub fingerprint: String,
    pub started_at_unix_seconds: u64,
    pub total: usize,
    pub next_index: usize,
    pub lookups: usize,
    pub downloaded: usize,
    pub queued: usize,
    pub suggestions: usize,
    pub errors: usize,
    pub finished: bool,
}

pub fn bulk_job_path(engine_root: &Path) -> PathBuf {
    engine_root.join(BULK_JOB_FILE_NAME)
}

fn fingerprint(items: &[BulkItem], request: &ScrapeRequest) -> String {
    let mut digest = Sha256::new();
    for item in items {
        digest.update(item.evidence.key.as_str().as_bytes());
        digest.update([0]);
    }
    digest.update(format!("{:?}{:?}", request.want_fields, request.want_assets).as_bytes());
    digest
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Scraper<'_> {
    /// Scrapes many games, saving its position after each one. Calling it
    /// again with the same list continues where the last call stopped
    /// (cancelled, interrupted or crashed); a different list starts afresh.
    pub fn run_bulk(
        &self,
        items: &[BulkItem],
        request: &ScrapeRequest,
        job_path: &Path,
        now: &dyn Fn() -> u64,
        cancel: Option<&AtomicBool>,
        progress: &mut dyn FnMut(&BulkJobState),
    ) -> Result<BulkJobState, String> {
        let fingerprint = fingerprint(items, request);
        let mut state = match super::read_json::<BulkJobState>(job_path, 64 * 1024)? {
            Some(saved)
                if saved.fingerprint == fingerprint
                    && !saved.finished
                    && saved.next_index <= items.len() =>
            {
                saved
            }
            _ => BulkJobState {
                fingerprint,
                started_at_unix_seconds: now(),
                total: items.len(),
                next_index: 0,
                lookups: 0,
                downloaded: 0,
                queued: 0,
                suggestions: 0,
                errors: 0,
                finished: false,
            },
        };
        while state.next_index < items.len() {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                super::write_json(job_path, &state)?;
                return Ok(state);
            }
            let item = &items[state.next_index];
            match self.scrape_game(&item.evidence, &item.known, request, now(), cancel) {
                Ok(report) => {
                    state.lookups += report.lookups;
                    state.downloaded += report.downloaded;
                    state.queued += report.queued;
                    state.suggestions += report.suggestions;
                    if report.cancelled {
                        // Not counted as done: the game is scraped again on
                        // resume, and missing-only makes that cheap.
                        super::write_json(job_path, &state)?;
                        return Ok(state);
                    }
                }
                Err(_) => state.errors += 1,
            }
            state.next_index += 1;
            super::write_json(job_path, &state)?;
            progress(&state);
        }
        state.finished = true;
        super::write_json(job_path, &state)?;
        progress(&state);
        Ok(state)
    }
}

#[cfg(test)]
mod tests;
