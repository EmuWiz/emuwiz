//! One request limiter for every provider.
//!
//! Every network request any provider makes (a lookup, a picture download, a
//! background job, a test of the connection) asks this limiter first. It
//! enforces, before the request is made:
//!
//! - how many requests may be running at once,
//! - how many may start in any minute,
//! - how many may start in a day (UTC),
//! - how many unsuccessful requests (not found and similar) a day allows,
//! - a pause after a provider asked EmuWiz to slow down,
//! - and that background work gives way while the person is present.
//!
//! The counters and pauses are saved in `limiter.json` in the engine folder
//! and read back before every decision, so a restart does not reset a daily
//! allowance and a second EmuWiz process sees the first one's use. An
//! unreadable state file holds every provider (fail closed) instead of
//! starting a fresh allowance.
//!
//! The limiter makes no request itself and holds no credential.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::http::{EngineTransport, HttpPostRequest, HttpReply, HttpRequest};
use crate::identity_source::hasheous::client::{
    HasheousHttpResponse, HasheousRequestError, HasheousTransport, HasheousWireResponse,
};
use crate::metadata_aggregation::Provider;

pub const STATE_FILE_NAME: &str = "limiter.json";
const MAX_STATE_BYTES: u64 = 256 * 1024;
const DAY_SECONDS: u64 = 24 * 60 * 60;
const MINUTE_SECONDS: u64 = 60;
const DEFAULT_PAUSE_SECONDS: u64 = 60;
const AUTOMATIC_LIMIT: &str = "the daily limit for automatic artwork is reached";
const UNREADABLE_STATE_HOLD_SECONDS: u64 = 60;
/// What a held request without a known time is told to wait: short, because
/// the hold is ours (a slot, the person) and not the provider's.
const HELD_RETRY_SECONDS: u64 = 5;
/// The longest `acquire` waits for a slot or the minute window to free up.
pub const MAX_WAIT_SECONDS: u64 = 30;
const POLL: Duration = Duration::from_millis(50);
/// How long an interactive request waits for the one running request of a
/// provider (a search can run for two minutes) before giving up.
pub const INTERACTIVE_WAIT_SECONDS: u64 = 150;

pub trait Clock: Send + Sync {
    fn now(&self) -> u64;
    fn sleep(&self, duration: Duration);
}

#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> u64 {
        super::now_unix()
    }

    fn sleep(&self, duration: Duration) {
        std::thread::sleep(duration);
    }
}

/// What a provider allows. `None` means "no such limit known".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderLimits {
    pub max_concurrent: u32,
    pub per_minute: Option<u32>,
    pub per_day: Option<u32>,
    pub unsuccessful_per_day: Option<u32>,
}

impl Default for ProviderLimits {
    /// The safe floor used until a provider's real allowance is known.
    fn default() -> Self {
        Self {
            max_concurrent: 1,
            per_minute: Some(20),
            per_day: None,
            unsuccessful_per_day: None,
        }
    }
}

/// What each provider is registered with until its own account answer or the
/// owner's settings say otherwise. IGDB publishes four requests a second and
/// eight open at once; we use four and four. SteamGridDB, TheGamesDB and
/// Hasheous publish no figure: a conservative two at once and thirty a
/// minute (SteamGridDB sixty). ScreenScraper starts at the safe floor of one
/// at a time and its account answer replaces it.
pub const fn default_limits(provider: Provider) -> ProviderLimits {
    let (max_concurrent, per_minute) = match provider {
        Provider::Igdb => (4, 240),
        Provider::SteamGridDb => (2, 60),
        Provider::TheGamesDb
        | Provider::MobyGames
        | Provider::OpenRetro
        | Provider::RetroAchievements => (2, 30),
        Provider::Hasheous => (2, 60),
        Provider::LibretroThumbnails => (4, 120),
        Provider::Romm | Provider::Local | Provider::EsDe => (2, 120),
        Provider::ScreenScraper | Provider::Bundled | Provider::Manual => (1, 20),
    };
    ProviderLimits {
        max_concurrent,
        per_minute: Some(per_minute),
        per_day: None,
        unsuccessful_per_day: None,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Priority {
    /// The person asked for it and is waiting.
    Foreground,
    /// Background work: never takes the last slot and stops while the person
    /// is present.
    Background,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RequestOutcome {
    Success,
    /// The provider answered and did not have it (counts toward the
    /// unsuccessful-request limit).
    Unsuccessful,
    /// The provider asked EmuWiz to slow down.
    RateLimited {
        retry_after: Option<Duration>,
    },
    /// A network or server failure.
    Failed,
    /// The provider was never reached: nothing of its allowance was used.
    NotReached,
    /// The provider refused the key or the sign-in (401, 403).
    SignInRefused,
}

/// Why a request was not allowed to start, and when it may.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Held {
    Concurrency,
    PerMinute {
        resume_at: u64,
    },
    PerDay {
        resume_at: u64,
    },
    Unsuccessful {
        resume_at: u64,
    },
    Paused {
        resume_at: u64,
    },
    PersonPresent,
    /// An interactive request is waiting for its turn: background requests
    /// let it go first.
    InteractiveWaiting,
    Cancelled,
}

impl Held {
    pub fn resume_at(self) -> Option<u64> {
        match self {
            Self::PerMinute { resume_at }
            | Self::PerDay { resume_at }
            | Self::Unsuccessful { resume_at }
            | Self::Paused { resume_at } => Some(resume_at),
            Self::Concurrency
            | Self::PersonPresent
            | Self::InteractiveWaiting
            | Self::Cancelled => None,
        }
    }

    /// Plain-English reason, never containing an address or a credential.
    pub fn describe(self) -> &'static str {
        match self {
            Self::Concurrency => "the provider's limit on requests at the same time is reached",
            Self::PerMinute { .. } => "the provider's limit per minute is reached",
            Self::PerDay { .. } => "the provider's limit for today is reached",
            Self::Unsuccessful { .. } => {
                "the provider's limit on unsuccessful requests for today is reached"
            }
            Self::Paused { .. } => "the provider asked EmuWiz to wait",
            Self::PersonPresent => "background work waits while you are using EmuWiz",
            Self::InteractiveWaiting => "background work lets your request go first",
            Self::Cancelled => "cancelled",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LimiterStatus {
    pub limits: ProviderLimits,
    pub in_flight: u32,
    /// Interactive requests waiting for their turn.
    pub waiting_interactive: u32,
    pub used_minute: u32,
    pub used_today: u32,
    pub unsuccessful_today: u32,
    /// When an answer last came back usable (Unix seconds).
    pub last_success: Option<u64>,
    /// When the provider last refused the key (Unix seconds).
    pub last_refused: Option<u64>,
    /// Why a foreground request would be held right now, if it would.
    pub held: Option<Held>,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    /// Days since the Unix epoch (UTC) the counters belong to.
    day: u64,
    used_today: u32,
    unsuccessful_today: u32,
    paused_until: u64,
    /// When an answer last came back readable and usable (Unix seconds).
    #[serde(default)]
    last_success: u64,
    /// When the provider last refused the key or sign-in (401/403).
    #[serde(default)]
    last_refused: u64,
    /// Start times of requests in the last minute, ascending.
    recent: Vec<u64>,
}

impl Saved {
    fn merge(&mut self, other: Saved) {
        if other.day > self.day {
            *self = other;
        } else if other.day == self.day {
            self.used_today = self.used_today.max(other.used_today);
            self.unsuccessful_today = self.unsuccessful_today.max(other.unsuccessful_today);
            self.paused_until = self.paused_until.max(other.paused_until);
            self.last_success = self.last_success.max(other.last_success);
            self.last_refused = self.last_refused.max(other.last_refused);
            self.recent.extend(other.recent);
            self.recent.sort_unstable();
            self.recent.dedup();
        }
    }

    fn roll(&mut self, now: u64) {
        let today = now / DAY_SECONDS;
        if self.day != today {
            self.day = today;
            self.used_today = 0;
            self.unsuccessful_today = 0;
        }
        self.recent.retain(|started| now < started + MINUTE_SECONDS);
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct SavedFile {
    #[serde(default)]
    providers: BTreeMap<Provider, Saved>,
}

#[derive(Debug, Default)]
struct Entry {
    saved: Saved,
    limits: ProviderLimits,
    in_flight: u32,
    waiting_interactive: u32,
}

impl Entry {
    fn new(provider: Provider) -> Self {
        Self {
            limits: default_limits(provider),
            ..Self::default()
        }
    }

    fn check(&self, priority: Priority, person_present: bool, now: u64) -> Result<(), Held> {
        let limits = self.limits;
        if self.saved.paused_until > now {
            return Err(Held::Paused {
                resume_at: self.saved.paused_until,
            });
        }
        if priority == Priority::Background {
            if person_present {
                return Err(Held::PersonPresent);
            }
            if self.waiting_interactive > 0 {
                return Err(Held::InteractiveWaiting);
            }
        }
        let day_end = (self.saved.day + 1) * DAY_SECONDS;
        if let Some(per_day) = limits.per_day
            && self.saved.used_today >= per_day
        {
            return Err(Held::PerDay { resume_at: day_end });
        }
        if let Some(allowed) = limits.unsuccessful_per_day {
            if self.saved.unsuccessful_today >= allowed {
                return Err(Held::Unsuccessful { resume_at: day_end });
            }
            // Requests still running might all turn out unsuccessful: do not
            // start more than the remaining unsuccessful allowance.
            if self.saved.unsuccessful_today + self.in_flight >= allowed {
                return Err(Held::Concurrency);
            }
        }
        let slots = limits.max_concurrent.max(1);
        let slots = match priority {
            Priority::Foreground => slots,
            // With several slots one stays free for the person; with a single
            // slot background may use it while nobody is present or waiting.
            Priority::Background => slots.saturating_sub(1).max(1),
        };
        if self.in_flight >= slots {
            return Err(Held::Concurrency);
        }
        if let Some(per_minute) = limits.per_minute {
            let per_minute = per_minute.max(1) as usize;
            if self.saved.recent.len() >= per_minute {
                let oldest_counted = self.saved.recent[self.saved.recent.len() - per_minute];
                return Err(Held::PerMinute {
                    resume_at: oldest_counted + MINUTE_SECONDS,
                });
            }
        }
        Ok(())
    }
}

struct Inner {
    clock: Arc<dyn Clock>,
    path: Option<PathBuf>,
    person_present: bool,
    state_unreadable: bool,
    entries: BTreeMap<Provider, Entry>,
}

impl Inner {
    fn merge_from_disk(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        match super::read_json::<SavedFile>(&path, MAX_STATE_BYTES) {
            Ok(Some(file)) => {
                self.state_unreadable = false;
                for (provider, saved) in file.providers {
                    self.entries
                        .entry(provider)
                        .or_insert_with(|| Entry::new(provider))
                        .saved
                        .merge(saved);
                }
            }
            Ok(None) => self.state_unreadable = false,
            Err(_) => self.state_unreadable = true,
        }
    }

    fn save(&self) {
        let Some(path) = &self.path else {
            return;
        };
        let file = SavedFile {
            providers: self
                .entries
                .iter()
                .map(|(provider, entry)| (*provider, entry.saved.clone()))
                .collect(),
        };
        // A write that fails is not fatal: the in-memory counters still hold
        // for this run, and the next write tries again.
        let _ = super::write_json(path, &file);
    }

    fn evaluate(&mut self, provider: Provider, priority: Priority) -> Result<u64, Held> {
        let now = self.clock.now();
        self.merge_from_disk();
        if self.state_unreadable {
            return Err(Held::Paused {
                resume_at: now + UNREADABLE_STATE_HOLD_SECONDS,
            });
        }
        let person_present = self.person_present;
        let entry = self
            .entries
            .entry(provider)
            .or_insert_with(|| Entry::new(provider));
        entry.saved.roll(now);
        entry.check(priority, person_present, now).map(|()| now)
    }
}

struct Shared {
    inner: Mutex<Inner>,
}

impl Shared {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn settle(&self, provider: Provider, outcome: RequestOutcome) {
        let mut inner = self.lock();
        let now = inner.clock.now();
        let entry = inner
            .entries
            .entry(provider)
            .or_insert_with(|| Entry::new(provider));
        entry.in_flight = entry.in_flight.saturating_sub(1);
        match outcome {
            RequestOutcome::Failed => {}
            RequestOutcome::NotReached => {
                entry.saved.used_today = entry.saved.used_today.saturating_sub(1);
            }
            RequestOutcome::Success => {
                // A usable answer from a key-based provider. ScreenScraper
                // can answer 200 with an error in the body, so it is marked
                // only where the answer has been read (note_success).
                if provider != Provider::ScreenScraper {
                    entry.saved.last_success = entry.saved.last_success.max(now);
                }
            }
            RequestOutcome::SignInRefused => {
                entry.saved.unsuccessful_today = entry.saved.unsuccessful_today.saturating_add(1);
                entry.saved.last_refused = entry.saved.last_refused.max(now);
            }
            RequestOutcome::Unsuccessful => {
                entry.saved.unsuccessful_today = entry.saved.unsuccessful_today.saturating_add(1);
            }
            RequestOutcome::RateLimited { retry_after } => {
                let seconds = retry_after
                    .map(|wait| wait.as_secs().max(1))
                    .unwrap_or(DEFAULT_PAUSE_SECONDS)
                    .min(DAY_SECONDS);
                entry.saved.paused_until = entry.saved.paused_until.max(now + seconds);
            }
        }
        inner.save();
    }
}

/// One running request's slot. Give it back with [`Permit::finish`]; a permit
/// dropped without finishing counts as a failed request.
pub struct Permit {
    shared: Arc<Shared>,
    provider: Provider,
    done: bool,
    refused: Option<Refused>,
}

impl Permit {
    pub fn finish(mut self, outcome: RequestOutcome) {
        self.done = true;
        if outcome == RequestOutcome::SignInRefused
            && let Some(refused) = &self.refused
        {
            refused
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .insert(self.provider);
        }
        self.shared.settle(self.provider, outcome);
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        if !self.done {
            self.shared.settle(self.provider, RequestOutcome::Failed);
        }
    }
}

/// Marks an interactive request as waiting for its turn for as long as it
/// lives, so background requests step aside.
struct WaitingInteractive {
    shared: Arc<Shared>,
    provider: Provider,
}

impl WaitingInteractive {
    fn register(shared: &Arc<Shared>, provider: Provider) -> Self {
        shared
            .lock()
            .entries
            .entry(provider)
            .or_insert_with(|| Entry::new(provider))
            .waiting_interactive += 1;
        Self {
            shared: Arc::clone(shared),
            provider,
        }
    }
}

impl Drop for WaitingInteractive {
    fn drop(&mut self) {
        let mut inner = self.shared.lock();
        let entry = inner
            .entries
            .entry(self.provider)
            .or_insert_with(|| Entry::new(self.provider));
        entry.waiting_interactive = entry.waiting_interactive.saturating_sub(1);
    }
}

/// A cheap handle: clones share one set of counters.
#[derive(Clone)]
pub struct RequestLimiter {
    shared: Arc<Shared>,
    /// For one run only: the providers that refused the key or sign-in in it.
    refused: Option<Refused>,
    /// For one run only: the person's daily limits for automatic work.
    background_limits: Arc<BTreeMap<Provider, u32>>,
    /// For one run only: the same for all providers together.
    background_total: Option<u32>,
}

type Refused = Arc<Mutex<BTreeSet<Provider>>>;

static SHARED: OnceLock<RequestLimiter> = OnceLock::new();

impl RequestLimiter {
    /// The process-wide limiter, with its state in `engine_root`. The first
    /// call decides the folder; every operation in the process, background
    /// jobs included, uses this one.
    pub fn shared(engine_root: &Path) -> RequestLimiter {
        SHARED
            .get_or_init(|| {
                Self::with_clock(
                    Arc::new(SystemClock),
                    Some(engine_root.join(STATE_FILE_NAME)),
                )
            })
            .clone()
    }

    /// The process-wide limiter for callers that do not have the engine
    /// folder at hand: state in the default engine folder, or kept in memory
    /// only when that folder cannot be resolved.
    pub fn shared_default() -> RequestLimiter {
        if let Some(limiter) = SHARED.get() {
            return limiter.clone();
        }
        match super::default_engine_root() {
            Ok(root) => Self::shared(&root),
            Err(_) => SHARED
                .get_or_init(|| Self::with_clock(Arc::new(SystemClock), None))
                .clone(),
        }
    }

    pub fn with_clock(clock: Arc<dyn Clock>, state_file: Option<PathBuf>) -> Self {
        Self {
            refused: None,
            background_limits: Arc::default(),
            background_total: None,
            shared: Arc::new(Shared {
                inner: Mutex::new(Inner {
                    clock,
                    path: state_file,
                    person_present: false,
                    state_unreadable: false,
                    entries: BTreeMap::new(),
                }),
            }),
        }
    }

    /// The same counters, for one run: once a provider refuses the key or
    /// sign-in (401, 403), nothing more is sent to it through this handle or
    /// its clones.
    pub fn for_one_run(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
            refused: Some(Refused::default()),
            background_limits: Arc::clone(&self.background_limits),
            background_total: self.background_total,
        }
    }

    /// The same counters, with daily limits that hold background requests
    /// made through this handle. The person's own requests are not affected.
    pub fn with_background_limits(mut self, limits: BTreeMap<Provider, u32>) -> Self {
        self.background_limits = Arc::new(limits);
        self
    }

    /// The same for all providers together: today's requests, whoever asked.
    pub fn with_background_total(mut self, total: Option<u32>) -> Self {
        self.background_total = total;
        self
    }

    /// Requests sent today (UTC) to all providers together.
    pub fn used_today_in_all(&self) -> u32 {
        super::policy::SCRAPE_PROVIDERS
            .iter()
            .map(|provider| self.status(*provider).used_today)
            .fold(0, u32::saturating_add)
    }

    fn over_background_limit(&self, provider: Provider, priority: Priority) -> bool {
        priority == Priority::Background
            && (self
                .background_limits
                .get(&provider)
                .is_some_and(|limit| self.status(provider).used_today >= *limit)
                || self
                    .background_total
                    .is_some_and(|total| self.used_today_in_all() >= total))
    }

    /// Sets what the provider allows (from its own account answer or from
    /// settings). Counters already kept are not reset.
    pub fn set_limits(&self, provider: Provider, mut limits: ProviderLimits) {
        limits.max_concurrent = limits.max_concurrent.max(1);
        self.shared
            .lock()
            .entries
            .entry(provider)
            .or_insert_with(|| Entry::new(provider))
            .limits = limits;
    }

    /// The person-present rule (CALIBURN's) calls this: while set, background
    /// requests are held and foreground ones are not.
    /// An answer from `provider` was read and used (not just a 2xx): the
    /// last-success time every status display shares.
    pub fn note_success(&self, provider: Provider) {
        let mut inner = self.shared.lock();
        let now = inner.clock.now();
        let entry = inner
            .entries
            .entry(provider)
            .or_insert_with(|| Entry::new(provider));
        entry.saved.last_success = entry.saved.last_success.max(now);
        inner.save();
    }

    /// The last success this process knows of (in memory only; reads no file).
    pub fn last_success_cached(&self, provider: Provider) -> Option<u64> {
        self.shared
            .lock()
            .entries
            .get(&provider)
            .map(|entry| entry.saved.last_success)
            .filter(|at| *at > 0)
    }

    pub fn set_person_present(&self, present: bool) {
        self.shared.lock().person_present = present;
    }

    /// Takes a slot if every limit allows it right now. Never waits.
    pub fn try_acquire(&self, provider: Provider, priority: Priority) -> Result<Permit, Held> {
        let refused = self.refused.as_ref().is_some_and(|refused| {
            refused
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .contains(&provider)
        });
        if refused {
            // Held like a slow-down, so every caller already handles it.
            return Err(Held::Paused {
                resume_at: self.now() + DEFAULT_PAUSE_SECONDS,
            });
        }
        let mut inner = self.shared.lock();
        let now = inner.evaluate(provider, priority)?;
        let entry = inner
            .entries
            .entry(provider)
            .or_insert_with(|| Entry::new(provider));
        entry.in_flight += 1;
        entry.saved.used_today = entry.saved.used_today.saturating_add(1);
        entry.saved.recent.push(now);
        inner.save();
        drop(inner);
        Ok(Permit {
            shared: Arc::clone(&self.shared),
            provider,
            done: false,
            refused: self.refused.clone(),
        })
    }

    /// Like [`try_acquire`], but waits for a free slot, for the end of the
    /// minute window, for the person to leave (background) or for an
    /// interactive request to be served first (background). An interactive
    /// request waits up to [`INTERACTIVE_WAIT_SECONDS`] and, while it waits,
    /// no new background request starts; background waits up to
    /// [`MAX_WAIT_SECONDS`] and a worker simply asks again. A hold that lasts
    /// longer (the day's allowance, a pause) comes back at once so the caller
    /// can queue the work for later.
    pub fn acquire(
        &self,
        provider: Provider,
        priority: Priority,
        cancel: Option<&AtomicBool>,
    ) -> Result<Permit, Held> {
        let clock = Arc::clone(&self.shared.lock().clock);
        let patience = match priority {
            Priority::Foreground => INTERACTIVE_WAIT_SECONDS,
            Priority::Background => MAX_WAIT_SECONDS,
        };
        let deadline = clock.now() + patience;
        let mut waiting = None;
        loop {
            if cancel.is_some_and(|flag| flag.load(Ordering::Relaxed)) {
                return Err(Held::Cancelled);
            }
            let held = match self.try_acquire(provider, priority) {
                Ok(permit) => return Ok(permit),
                Err(held) => held,
            };
            let now = clock.now();
            let waitable = match held {
                Held::Concurrency | Held::PersonPresent | Held::InteractiveWaiting => true,
                Held::PerMinute { resume_at } => resume_at <= deadline,
                _ => false,
            };
            if !waitable || now >= deadline {
                return Err(held);
            }
            if priority == Priority::Foreground && waiting.is_none() {
                waiting = Some(WaitingInteractive::register(&self.shared, provider));
            }
            let wait = match held {
                Held::PerMinute { resume_at } => {
                    Duration::from_secs(resume_at.saturating_sub(now).max(1))
                }
                _ => POLL,
            };
            clock.sleep(wait);
        }
    }

    pub fn status(&self, provider: Provider) -> LimiterStatus {
        let mut inner = self.shared.lock();
        let held = inner.evaluate(provider, Priority::Foreground).err();
        let now = inner.clock.now();
        let entry = inner
            .entries
            .entry(provider)
            .or_insert_with(|| Entry::new(provider));
        entry.saved.roll(now);
        LimiterStatus {
            limits: entry.limits,
            in_flight: entry.in_flight,
            waiting_interactive: entry.waiting_interactive,
            used_minute: entry.saved.recent.len() as u32,
            used_today: entry.saved.used_today,
            unsuccessful_today: entry.saved.unsuccessful_today,
            last_success: Some(entry.saved.last_success).filter(|at| *at > 0),
            last_refused: Some(entry.saved.last_refused).filter(|at| *at > 0),
            held,
        }
    }

    fn now(&self) -> u64 {
        self.shared.lock().clock.now()
    }
}

impl ProviderLimits {
    /// The allowance a ScreenScraper account answer reports. Anything the
    /// answer does not say keeps the safe default.
    pub fn from_screenscraper(
        quota: &crate::identity_source::screenscraper::QuotaSnapshot,
    ) -> Self {
        let narrow =
            |value: Option<u64>| value.map(|figure| figure.min(u64::from(u32::MAX)) as u32);
        let default = Self::default();
        Self {
            max_concurrent: narrow(quota.max_threads)
                .filter(|threads| *threads > 0)
                .unwrap_or(default.max_concurrent),
            per_minute: narrow(quota.max_requests_per_minute).or(default.per_minute),
            per_day: narrow(quota.max_requests_per_day),
            unsuccessful_per_day: narrow(quota.max_negative_requests_per_day),
        }
    }
}

impl RequestLimiter {
    /// Takes the provider's own count of today's requests when it is higher
    /// than ours (use from another program, or before EmuWiz kept a count).
    /// Never lowers a count.
    pub fn note_provider_counts(
        &self,
        provider: Provider,
        used_today: Option<u64>,
        unsuccessful_today: Option<u64>,
    ) {
        let mut inner = self.shared.lock();
        let now = inner.clock.now();
        let entry = inner
            .entries
            .entry(provider)
            .or_insert_with(|| Entry::new(provider));
        entry.saved.roll(now);
        let narrow = |value: u64| value.min(u64::from(u32::MAX)) as u32;
        if let Some(used) = used_today {
            entry.saved.used_today = entry.saved.used_today.max(narrow(used));
        }
        if let Some(unsuccessful) = unsuccessful_today {
            entry.saved.unsuccessful_today =
                entry.saved.unsuccessful_today.max(narrow(unsuccessful));
        }
        inner.save();
    }

    /// Applies a ScreenScraper account answer: its limits (including how
    /// many requests may run at once) and its own count of today's use.
    pub fn apply_screenscraper_quota(
        &self,
        quota: &crate::identity_source::screenscraper::QuotaSnapshot,
    ) {
        self.set_limits(
            Provider::ScreenScraper,
            ProviderLimits::from_screenscraper(quota),
        );
        self.note_provider_counts(
            Provider::ScreenScraper,
            quota.requests_today,
            quota.negative_requests_today,
        );
    }
}

/// Hasheous's own transport trait, under the same limiter as every other
/// provider. A held request is answered with the client's own "rate limited"
/// error and the wait, so its existing handling applies; no request is sent.
pub struct LimitedHasheousTransport<T> {
    inner: T,
    limiter: RequestLimiter,
    priority: Priority,
}

impl<T> LimitedHasheousTransport<T> {
    pub fn new(inner: T, limiter: RequestLimiter, priority: Priority) -> Self {
        Self {
            inner,
            limiter,
            priority,
        }
    }

    fn limited<R>(
        &self,
        call: impl FnOnce() -> Result<R, HasheousRequestError>,
        status_of: impl FnOnce(&Result<R, HasheousRequestError>) -> RequestOutcome,
    ) -> Result<R, HasheousRequestError> {
        if self
            .limiter
            .over_background_limit(Provider::Hasheous, self.priority)
        {
            return Err(HasheousRequestError::Network {
                detail: AUTOMATIC_LIMIT.to_string(),
            });
        }
        let permit = match self
            .limiter
            .acquire(Provider::Hasheous, self.priority, None)
        {
            Ok(permit) => permit,
            Err(held) => {
                let wait = held
                    .resume_at()
                    .map(|at| at.saturating_sub(self.limiter.now()).max(1))
                    .unwrap_or(HELD_RETRY_SECONDS);
                return Err(HasheousRequestError::RateLimited {
                    status: 429,
                    retry_after_secs: Some(wait),
                });
            }
        };
        let result = call();
        permit.finish(status_of(&result));
        result
    }
}

fn hasheous_outcome<R>(
    result: &Result<R, HasheousRequestError>,
    status: impl Fn(&R) -> u16,
) -> RequestOutcome {
    match result {
        Ok(reply) => outcome_for_status(status(reply), None),
        Err(HasheousRequestError::RateLimited {
            retry_after_secs, ..
        }) => RequestOutcome::RateLimited {
            retry_after: retry_after_secs.map(Duration::from_secs),
        },
        Err(HasheousRequestError::Authentication { .. })
        | Err(HasheousRequestError::PermissionDenied { .. }) => RequestOutcome::SignInRefused,
        Err(HasheousRequestError::HttpStatus { .. }) => RequestOutcome::Unsuccessful,
        // A detail that begins with the status is an answer that broke off.
        Err(HasheousRequestError::Network { detail }) if !detail.starts_with("HTTP ") => {
            RequestOutcome::NotReached
        }
        Err(_) => RequestOutcome::Failed,
    }
}

impl<T: HasheousTransport> HasheousTransport for LimitedHasheousTransport<T> {
    fn post_json(
        &self,
        url: &str,
        body: &[u8],
    ) -> Result<HasheousHttpResponse, HasheousRequestError> {
        self.limited(
            || self.inner.post_json(url, body),
            |result| hasheous_outcome(result, |reply| reply.status),
        )
    }

    fn post_json_with_metadata(
        &self,
        url: &str,
        body: &[u8],
    ) -> Result<HasheousWireResponse, HasheousRequestError> {
        self.limited(
            || self.inner.post_json_with_metadata(url, body),
            |result| hasheous_outcome(result, |reply| reply.status),
        )
    }

    fn post_json_with_client_key(
        &self,
        url: &str,
        body: &[u8],
        client_api_key: Option<&str>,
    ) -> Result<HasheousWireResponse, HasheousRequestError> {
        self.limited(
            || {
                self.inner
                    .post_json_with_client_key(url, body, client_api_key)
            },
            |result| hasheous_outcome(result, |reply| reply.status),
        )
    }
}

/// A [`ScreenScraperTransport`] that asks the limiter before every request.
/// A held request is answered as `429` with the wait, which the client turns
/// into its "allowance" answer; no request is made. The service's 429, 430
/// and 431 and an answer that says the allowance is used up pause the
/// provider (430 and 431 until the next UTC midnight).
pub struct LimitedScreenScraperTransport<T> {
    inner: T,
    limiter: RequestLimiter,
    priority: Priority,
}

impl<T> LimitedScreenScraperTransport<T> {
    pub fn new(inner: T, limiter: RequestLimiter, priority: Priority) -> Self {
        Self {
            inner,
            limiter,
            priority,
        }
    }
}

impl<T: crate::identity_source::screenscraper::ScreenScraperTransport>
    crate::identity_source::screenscraper::ScreenScraperTransport
    for LimitedScreenScraperTransport<T>
{
    fn get(
        &self,
        url: &str,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<
        crate::identity_source::screenscraper::ProviderResponse,
        crate::identity_source::screenscraper::ScreenScraperError,
    > {
        use crate::identity_source::screenscraper::{
            ProviderResponse, body_says_allowance_used_up,
        };
        let provider = Provider::ScreenScraper;
        let permit = match self.limiter.acquire(provider, self.priority, None) {
            Ok(permit) => permit,
            Err(held) => {
                let wait = held
                    .resume_at()
                    .map(|at| at.saturating_sub(self.limiter.now()).max(1))
                    .unwrap_or(HELD_RETRY_SECONDS);
                return Ok(ProviderResponse {
                    status: 429,
                    headers: BTreeMap::new(),
                    body: Vec::new(),
                    retry_after: Some(Duration::from_secs(wait)),
                });
            }
        };
        match self.inner.get(url, max_bytes, timeout) {
            Err(error) => {
                permit.finish(RequestOutcome::Failed);
                Err(error)
            }
            Ok(response) => {
                let now = self.limiter.now();
                let outcome = match response.status {
                    430 | 431 => RequestOutcome::RateLimited {
                        retry_after: Some(Duration::from_secs(seconds_until_day_end(now))),
                    },
                    200..=299 if body_says_allowance_used_up(&response.body) => {
                        RequestOutcome::RateLimited {
                            retry_after: response
                                .retry_after
                                .or(Some(Duration::from_secs(DEFAULT_PAUSE_SECONDS))),
                        }
                    }
                    status => {
                        outcome_for_status(status, response.retry_after.map(|wait| wait.as_secs()))
                    }
                };
                permit.finish(outcome);
                Ok(response)
            }
        }
    }
}

/// The production ScreenScraper transport behind the shared limiter. Every
/// ScreenScraper request in EmuWiz is made through this.
pub fn limited_screenscraper_transport(
    priority: Priority,
) -> LimitedScreenScraperTransport<crate::identity_source::screenscraper::UreqTransport> {
    LimitedScreenScraperTransport::new(
        crate::identity_source::screenscraper::UreqTransport::default(),
        RequestLimiter::shared_default(),
        priority,
    )
}

/// Feeds an answer's account figures (threads, limits, the service's count
/// of today's use) to the shared limiter.
pub fn note_screenscraper_answer(
    result: &Result<
        crate::identity_source::screenscraper::LookupOutcome,
        crate::identity_source::screenscraper::ScreenScraperError,
    >,
) {
    use crate::identity_source::screenscraper::LookupOutcome;
    if let Ok(
        LookupOutcome::Candidates {
            quota: Some(quota), ..
        }
        | LookupOutcome::NoResult { quota: Some(quota) },
    ) = result
    {
        RequestLimiter::shared_default().apply_screenscraper_quota(quota);
    }
    if result.is_ok() {
        RequestLimiter::shared_default().note_success(Provider::ScreenScraper);
    }
}

/// What a provider's settings and the library's scraping status show about
/// the limiter: plain data, every figure one the limiter enforces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuotaView {
    pub provider: Provider,
    pub in_flight: u32,
    pub max_concurrent: u32,
    pub used_today: u32,
    pub per_day: Option<u32>,
    pub used_minute: u32,
    pub per_minute: Option<u32>,
    pub unsuccessful_today: u32,
    pub unsuccessful_limit: Option<u32>,
    /// When requests may start again, if they are held until a known time.
    pub held_until: Option<u64>,
    /// Why requests are held right now, in plain English.
    pub held_reason: Option<&'static str>,
    pub last_success: Option<u64>,
}

fn with_commas(figure: u32) -> String {
    let digits = figure.to_string();
    let mut out = String::new();
    for (index, digit) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

impl QuotaView {
    /// Plain English, one line per figure; no raw time stamps (the caller
    /// formats `held_until` and `last_success` as local date and time).
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        let of = |used: u32, limit: Option<u32>| match limit {
            Some(limit) => format!("{} of {}", with_commas(used), with_commas(limit)),
            None => with_commas(used),
        };
        lines.push(format!(
            "Requests today: {}",
            of(self.used_today, self.per_day)
        ));
        lines.push(format!(
            "Requests this minute: {}",
            of(self.used_minute, self.per_minute)
        ));
        lines.push(format!(
            "Requests at the same time: {} running, up to {}",
            self.in_flight, self.max_concurrent
        ));
        if let Some(limit) = self.unsuccessful_limit {
            lines.push(format!(
                "Unsuccessful requests today: {}",
                of(self.unsuccessful_today, Some(limit))
            ));
        }
        if let Some(reason) = self.held_reason {
            lines.push(format!("Waiting: {reason}"));
        }
        lines
    }
}

impl RequestLimiter {
    pub fn quota_view(&self, provider: Provider) -> QuotaView {
        let status = self.status(provider);
        QuotaView {
            provider,
            in_flight: status.in_flight,
            max_concurrent: status.limits.max_concurrent,
            used_today: status.used_today,
            per_day: status.limits.per_day,
            used_minute: status.used_minute,
            per_minute: status.limits.per_minute,
            unsuccessful_today: status.unsuccessful_today,
            unsuccessful_limit: status.limits.unsuccessful_per_day,
            held_until: status.held.and_then(Held::resume_at),
            held_reason: status.held.map(Held::describe),
            last_success: status.last_success,
        }
    }
}

/// Seconds from `now` to the next UTC midnight.
pub fn seconds_until_day_end(now: u64) -> u64 {
    (now / DAY_SECONDS + 1) * DAY_SECONDS - now
}

/// What an HTTP status means for the allowance.
pub fn outcome_for_status(status: u16, retry_after_seconds: Option<u64>) -> RequestOutcome {
    match status {
        200..=299 => RequestOutcome::Success,
        429 => RequestOutcome::RateLimited {
            retry_after: retry_after_seconds.map(Duration::from_secs),
        },
        401 | 403 => RequestOutcome::SignInRefused,
        500..=599 => RequestOutcome::Failed,
        _ => RequestOutcome::Unsuccessful,
    }
}

/// Finishes the permit when the body has been read (or dropped), so a
/// download counts as running until its last byte.
struct PermitBody {
    inner: Box<dyn Read + Send>,
    permit: Option<Permit>,
}

impl Read for PermitBody {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buffer)
    }
}

impl Drop for PermitBody {
    fn drop(&mut self) {
        if let Some(permit) = self.permit.take() {
            permit.finish(RequestOutcome::Success);
        }
    }
}

/// An [`EngineTransport`] that asks the limiter before every request. A
/// request the limiter holds is answered as `429` with the wait, so every
/// provider's existing rate-limit handling (pause, queue for later) applies
/// unchanged. **Every provider is built over this, never over the HTTP
/// client directly.**
pub struct LimitedEngineTransport<T> {
    inner: T,
    limiter: RequestLimiter,
    provider: Provider,
    priority: Priority,
}

impl<T> LimitedEngineTransport<T> {
    pub fn new(inner: T, limiter: RequestLimiter, provider: Provider, priority: Priority) -> Self {
        Self {
            inner,
            limiter,
            provider,
            priority,
        }
    }
}

/// Runs one request under the limiter: asks first, answers `429` with the
/// wait when held, settles the permit from the finished call.
fn limited_call(
    limiter: &RequestLimiter,
    provider: Provider,
    priority: Priority,
    call: impl FnOnce() -> Result<HttpReply, String>,
) -> Result<HttpReply, String> {
    if limiter.over_background_limit(provider, priority) {
        // Not answered as a slow-down: that would pause the provider for the
        // person's own requests too.
        return Err(AUTOMATIC_LIMIT.to_string());
    }
    match limiter.acquire(provider, priority, None) {
        Ok(permit) => settle_reply(permit, call()),
        Err(held) => {
            let wait = held
                .resume_at()
                .map(|at| at.saturating_sub(limiter.now()).max(1))
                .unwrap_or(HELD_RETRY_SECONDS);
            Ok(HttpReply {
                status: 429,
                retry_after_seconds: Some(wait),
                validator: None,
                content_range_start: None,
                body: Box::new(std::io::empty()),
            })
        }
    }
}

/// Settles the permit from the finished call: the body keeps a successful
/// reply counted as running until it is read or dropped.
fn settle_reply(permit: Permit, result: Result<HttpReply, String>) -> Result<HttpReply, String> {
    match result {
        Err(error) => {
            permit.finish(if error == super::http::NO_CONNECTION {
                RequestOutcome::NotReached
            } else {
                RequestOutcome::Failed
            });
            Err(error)
        }
        Ok(mut reply) => {
            let outcome = outcome_for_status(reply.status, reply.retry_after_seconds);
            if outcome == RequestOutcome::Success {
                let body = std::mem::replace(&mut reply.body, Box::new(std::io::empty()));
                reply.body = Box::new(PermitBody {
                    inner: body,
                    permit: Some(permit),
                });
            } else {
                permit.finish(outcome);
            }
            Ok(reply)
        }
    }
}

impl<T: EngineTransport> EngineTransport for LimitedEngineTransport<T> {
    fn get(&self, request: &HttpRequest<'_>) -> Result<HttpReply, String> {
        limited_call(&self.limiter, self.provider, self.priority, || {
            self.inner.get(request)
        })
    }

    /// A POST (IGDB queries, a token sign-in) takes a permit and counts
    /// against the same limits as a GET.
    fn post(&self, request: &HttpPostRequest<'_>) -> Result<HttpReply, String> {
        limited_call(&self.limiter, self.provider, self.priority, || {
            self.inner.post(request)
        })
    }
}

/// The provider whose approved host `url` is on, if any.
pub fn provider_for_url(url: &str) -> Option<Provider> {
    let parsed = url::Url::parse(url).ok()?;
    let host = parsed.host_str()?;
    Provider::ALL
        .into_iter()
        .find(|provider| super::assets::approved_hosts(*provider).contains(&host))
}

/// One transport for a downloader that fetches files from several
/// providers: each request is limited by the provider its host belongs to
/// (`assets::approved_hosts`). An address on no provider's host is refused.
pub struct RoutedEngineTransport<T> {
    inner: T,
    limiter: RequestLimiter,
    priority: Priority,
}

impl<T> RoutedEngineTransport<T> {
    pub fn new(inner: T, limiter: RequestLimiter, priority: Priority) -> Self {
        Self {
            inner,
            limiter,
            priority,
        }
    }
}

impl<T: EngineTransport> EngineTransport for RoutedEngineTransport<T> {
    fn get(&self, request: &HttpRequest<'_>) -> Result<HttpReply, String> {
        let provider = provider_for_url(request.url)
            .ok_or_else(|| "the address is not on a provider's approved host".to_string())?;
        limited_call(&self.limiter, provider, self.priority, || {
            self.inner.get(request)
        })
    }

    fn post(&self, request: &HttpPostRequest<'_>) -> Result<HttpReply, String> {
        let provider = provider_for_url(request.url)
            .ok_or_else(|| "the address is not on a provider's approved host".to_string())?;
        limited_call(&self.limiter, provider, self.priority, || {
            self.inner.post(request)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicU64};

    /// A clock the test moves by hand. Starts 6400 s before a UTC midnight.
    struct FakeClock(AtomicU64);

    impl FakeClock {
        fn new() -> Arc<Self> {
            Arc::new(Self(AtomicU64::new((20_000 * DAY_SECONDS + 80_000) * 1000)))
        }

        fn advance(&self, seconds: u64) {
            self.0.fetch_add(seconds * 1000, Ordering::SeqCst);
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> u64 {
            self.0.load(Ordering::SeqCst) / 1000
        }

        fn sleep(&self, duration: Duration) {
            self.0
                .fetch_add(duration.as_millis() as u64, Ordering::SeqCst);
        }
    }

    const P: Provider = Provider::ScreenScraper;

    fn limiter(limits: ProviderLimits) -> (RequestLimiter, Arc<FakeClock>) {
        let clock = FakeClock::new();
        let limiter = RequestLimiter::with_clock(clock.clone(), None);
        limiter.set_limits(P, limits);
        (limiter, clock)
    }

    fn limits(max_concurrent: u32) -> ProviderLimits {
        ProviderLimits {
            max_concurrent,
            per_minute: None,
            per_day: None,
            unsuccessful_per_day: None,
        }
    }

    #[test]
    fn more_requests_at_once_than_allowed_are_held_back() {
        let (limiter, _) = limiter(limits(2));
        let first = limiter.try_acquire(P, Priority::Foreground).unwrap();
        let second = limiter.try_acquire(P, Priority::Foreground).unwrap();
        assert_eq!(
            limiter.try_acquire(P, Priority::Foreground).err(),
            Some(Held::Concurrency)
        );
        assert_eq!(limiter.status(P).in_flight, 2);
        first.finish(RequestOutcome::Success);
        let third = limiter.try_acquire(P, Priority::Foreground).unwrap();
        drop(second);
        drop(third);
        assert_eq!(
            limiter.status(P).in_flight,
            0,
            "dropped permits are given back"
        );
    }

    #[test]
    fn many_threads_never_run_more_requests_at_once_than_allowed() {
        let limiter = RequestLimiter::with_clock(Arc::new(SystemClock), None);
        limiter.set_limits(P, limits(2));
        let running = Arc::new(AtomicU32::new(0));
        let highest = Arc::new(AtomicU32::new(0));
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let (limiter, running, highest) =
                    (limiter.clone(), running.clone(), highest.clone());
                std::thread::spawn(move || {
                    let permit = limiter.acquire(P, Priority::Foreground, None).unwrap();
                    let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                    highest.fetch_max(now, Ordering::SeqCst);
                    std::thread::sleep(Duration::from_millis(30));
                    running.fetch_sub(1, Ordering::SeqCst);
                    permit.finish(RequestOutcome::Success);
                })
            })
            .collect();
        for handle in handles {
            handle.join().unwrap();
        }
        assert!(highest.load(Ordering::SeqCst) <= 2);
        assert_eq!(limiter.status(P).used_today, 8, "all eight were served");
    }

    #[test]
    fn requests_over_the_minute_limit_are_held_until_the_window_moves() {
        let (limiter, clock) = limiter(ProviderLimits {
            per_minute: Some(3),
            ..limits(4)
        });
        let start = clock.now();
        for _ in 0..3 {
            limiter
                .try_acquire(P, Priority::Foreground)
                .unwrap()
                .finish(RequestOutcome::Success);
        }
        assert_eq!(
            limiter.try_acquire(P, Priority::Foreground).err(),
            Some(Held::PerMinute {
                resume_at: start + 60
            })
        );
        clock.advance(61);
        assert!(limiter.try_acquire(P, Priority::Foreground).is_ok());
    }

    #[test]
    fn acquire_waits_for_the_minute_window_but_not_for_the_next_day() {
        let (limiter, clock) = limiter(ProviderLimits {
            per_minute: Some(1),
            per_day: Some(2),
            ..limits(4)
        });
        limiter
            .acquire(P, Priority::Foreground, None)
            .unwrap()
            .finish(RequestOutcome::Success);
        let first_started = clock.now();
        clock.advance(40);
        limiter
            .acquire(P, Priority::Foreground, None)
            .unwrap()
            .finish(RequestOutcome::Success);
        assert!(
            clock.now() >= first_started + 60,
            "it waited for the minute"
        );
        clock.advance(61);
        let held = limiter.acquire(P, Priority::Foreground, None).err();
        assert!(matches!(held, Some(Held::PerDay { .. })), "{held:?}");
    }

    #[test]
    fn requests_over_the_daily_limit_are_held_until_midnight_utc() {
        let (limiter, clock) = limiter(ProviderLimits {
            per_day: Some(5),
            ..limits(1)
        });
        let midnight = (clock.now() / DAY_SECONDS + 1) * DAY_SECONDS;
        for _ in 0..5 {
            limiter
                .try_acquire(P, Priority::Foreground)
                .unwrap()
                .finish(RequestOutcome::Success);
        }
        assert_eq!(
            limiter.try_acquire(P, Priority::Foreground).err(),
            Some(Held::PerDay {
                resume_at: midnight
            })
        );
        assert_eq!(limiter.status(P).used_today, 5);
        clock.advance(midnight - clock.now() + 1);
        assert!(limiter.try_acquire(P, Priority::Foreground).is_ok());
        assert_eq!(limiter.status(P).used_today, 1, "a new day starts again");
    }

    #[test]
    fn unsuccessful_requests_over_the_limit_are_held_and_running_ones_are_counted() {
        let (limiter, _) = limiter(ProviderLimits {
            unsuccessful_per_day: Some(2),
            ..limits(4)
        });
        limiter
            .try_acquire(P, Priority::Foreground)
            .unwrap()
            .finish(RequestOutcome::Unsuccessful);
        let running = limiter.try_acquire(P, Priority::Foreground).unwrap();
        // One unsuccessful so far plus one still running: no third may start.
        assert_eq!(
            limiter.try_acquire(P, Priority::Foreground).err(),
            Some(Held::Concurrency)
        );
        running.finish(RequestOutcome::Unsuccessful);
        assert!(matches!(
            limiter.try_acquire(P, Priority::Foreground).err(),
            Some(Held::Unsuccessful { .. })
        ));
        assert_eq!(limiter.status(P).unsuccessful_today, 2);
    }

    #[test]
    fn a_provider_asking_for_a_wait_pauses_every_request_until_then() {
        let (limiter, clock) = limiter(limits(2));
        let now = clock.now();
        limiter
            .try_acquire(P, Priority::Foreground)
            .unwrap()
            .finish(RequestOutcome::RateLimited {
                retry_after: Some(Duration::from_secs(120)),
            });
        assert_eq!(
            limiter.try_acquire(P, Priority::Foreground).err(),
            Some(Held::Paused {
                resume_at: now + 120
            })
        );
        clock.advance(121);
        assert!(limiter.try_acquire(P, Priority::Foreground).is_ok());
        // No wait given: the default pause.
        limiter
            .try_acquire(P, Priority::Foreground)
            .unwrap()
            .finish(RequestOutcome::RateLimited { retry_after: None });
        clock.advance(59);
        assert!(limiter.try_acquire(P, Priority::Foreground).is_err());
        clock.advance(2);
        assert!(limiter.try_acquire(P, Priority::Foreground).is_ok());
    }

    #[test]
    fn a_restart_does_not_reset_the_daily_allowance_or_a_pause() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(STATE_FILE_NAME);
        let clock = FakeClock::new();
        let settings = ProviderLimits {
            per_day: Some(5),
            ..limits(1)
        };
        {
            let first = RequestLimiter::with_clock(clock.clone(), Some(path.clone()));
            first.set_limits(P, settings);
            for _ in 0..4 {
                first
                    .try_acquire(P, Priority::Foreground)
                    .unwrap()
                    .finish(RequestOutcome::Success);
            }
        }
        // "Restart": a new limiter over the same file.
        let second = RequestLimiter::with_clock(clock.clone(), Some(path.clone()));
        second.set_limits(P, settings);
        assert_eq!(second.status(P).used_today, 4);
        second
            .try_acquire(P, Priority::Foreground)
            .unwrap()
            .finish(RequestOutcome::RateLimited {
                retry_after: Some(Duration::from_secs(600)),
            });
        let third = RequestLimiter::with_clock(clock.clone(), Some(path));
        third.set_limits(P, settings);
        assert_eq!(third.status(P).used_today, 5);
        assert!(matches!(
            third.try_acquire(P, Priority::Foreground).err(),
            Some(Held::Paused { .. })
        ));
        clock.advance(601);
        assert!(
            matches!(
                third.try_acquire(P, Priority::Foreground).err(),
                Some(Held::PerDay { .. })
            ),
            "the sixth request of the day is still refused after the pause"
        );
    }

    #[test]
    fn two_limiters_on_one_file_share_the_allowance() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(STATE_FILE_NAME);
        let clock = FakeClock::new();
        let settings = ProviderLimits {
            per_day: Some(3),
            ..limits(2)
        };
        let one = RequestLimiter::with_clock(clock.clone(), Some(path.clone()));
        let two = RequestLimiter::with_clock(clock.clone(), Some(path));
        one.set_limits(P, settings);
        two.set_limits(P, settings);
        one.try_acquire(P, Priority::Foreground)
            .unwrap()
            .finish(RequestOutcome::Success);
        two.try_acquire(P, Priority::Foreground)
            .unwrap()
            .finish(RequestOutcome::Success);
        one.try_acquire(P, Priority::Foreground)
            .unwrap()
            .finish(RequestOutcome::Success);
        assert!(matches!(
            two.try_acquire(P, Priority::Foreground).err(),
            Some(Held::PerDay { .. })
        ));
    }

    #[test]
    fn an_unreadable_state_file_holds_requests_instead_of_resetting_the_allowance() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join(STATE_FILE_NAME);
        std::fs::write(&path, b"{ not json").unwrap();
        let limiter = RequestLimiter::with_clock(FakeClock::new(), Some(path));
        limiter.set_limits(P, limits(2));
        assert!(matches!(
            limiter.try_acquire(P, Priority::Foreground).err(),
            Some(Held::Paused { .. })
        ));
    }

    #[test]
    fn background_work_stops_while_the_person_is_present_and_leaves_a_slot_free() {
        let (limiter, _) = limiter(limits(2));
        let background = limiter.try_acquire(P, Priority::Background).unwrap();
        assert_eq!(
            limiter.try_acquire(P, Priority::Background).err(),
            Some(Held::Concurrency),
            "background never takes the last slot"
        );
        let foreground = limiter.try_acquire(P, Priority::Foreground).unwrap();
        drop((background, foreground));
        limiter.set_person_present(true);
        assert_eq!(
            limiter.try_acquire(P, Priority::Background).err(),
            Some(Held::PersonPresent)
        );
        assert!(limiter.try_acquire(P, Priority::Foreground).is_ok());
    }

    #[test]
    fn a_cancelled_wait_returns_at_once() {
        let (limiter, _) = limiter(limits(1));
        let _held = limiter.try_acquire(P, Priority::Foreground).unwrap();
        let cancel = AtomicBool::new(true);
        assert_eq!(
            limiter
                .acquire(P, Priority::Foreground, Some(&cancel))
                .err(),
            Some(Held::Cancelled)
        );
    }

    struct CountingTransport(Arc<AtomicU32>);

    impl EngineTransport for CountingTransport {
        fn get(&self, _request: &HttpRequest<'_>) -> Result<HttpReply, String> {
            self.reply()
        }

        fn post(&self, _request: &HttpPostRequest<'_>) -> Result<HttpReply, String> {
            self.reply()
        }
    }

    #[test]
    fn the_limited_transport_makes_no_request_the_limiter_holds_and_answers_429() {
        let (limiter, _) = limiter(ProviderLimits {
            per_day: Some(2),
            ..limits(4)
        });
        let calls = Arc::new(AtomicU32::new(0));
        let transport = LimitedEngineTransport::new(
            CountingTransport(calls.clone()),
            limiter.clone(),
            P,
            Priority::Foreground,
        );
        for _ in 0..2 {
            let reply = transport
                .get(&HttpRequest::get("https://example.invalid/a"))
                .unwrap();
            assert_eq!(reply.status, 200);
            let mut text = String::new();
            let mut body = reply.body;
            body.read_to_string(&mut text).unwrap();
        }
        let held = transport
            .get(&HttpRequest::get("https://example.invalid/a"))
            .unwrap();
        assert_eq!(held.status, 429);
        assert!(held.retry_after_seconds.is_some_and(|wait| wait > 0));
        assert_eq!(calls.load(Ordering::SeqCst), 2, "the third never left");
        assert_eq!(limiter.status(P).in_flight, 0);
    }

    impl CountingTransport {
        fn reply(&self) -> Result<HttpReply, String> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(HttpReply {
                status: 200,
                retry_after_seconds: None,
                validator: None,
                content_range_start: None,
                body: Box::new(std::io::Cursor::new(b"ok".to_vec())),
            })
        }
    }

    #[test]
    fn a_post_is_held_back_at_the_limit_exactly_like_a_get() {
        let (limiter, _) = limiter(ProviderLimits {
            per_day: Some(2),
            ..limits(4)
        });
        let calls = Arc::new(AtomicU32::new(0));
        let transport = LimitedEngineTransport::new(
            CountingTransport(calls.clone()),
            limiter.clone(),
            P,
            Priority::Foreground,
        );
        let post = HttpPostRequest {
            url: "https://example.invalid/query",
            bearer: None,
            headers: &[],
            content_type: "text/plain",
            body: b"fields name;",
        };
        // One GET and one POST use the day's two requests together.
        drop(
            transport
                .get(&HttpRequest::get("https://example.invalid/a"))
                .unwrap(),
        );
        drop(transport.post(&post).unwrap());
        let held = transport.post(&post).unwrap();
        assert_eq!(held.status, 429);
        assert!(held.retry_after_seconds.is_some_and(|wait| wait > 0));
        let held_get = transport
            .get(&HttpRequest::get("https://example.invalid/a"))
            .unwrap();
        assert_eq!(held_get.status, 429);
        assert_eq!(calls.load(Ordering::SeqCst), 2, "neither held request left");
        assert_eq!(limiter.status(P).in_flight, 0);
    }

    #[test]
    fn a_transport_that_cannot_post_still_refuses_through_the_wrapper() {
        struct GetOnly;
        impl EngineTransport for GetOnly {
            fn get(&self, _request: &HttpRequest<'_>) -> Result<HttpReply, String> {
                Err("not used".to_string())
            }
        }
        let (limiter, _) = limiter(limits(1));
        let transport =
            LimitedEngineTransport::new(GetOnly, limiter.clone(), P, Priority::Foreground);
        let post = HttpPostRequest {
            url: "https://example.invalid/query",
            bearer: None,
            headers: &[],
            content_type: "text/plain",
            body: b"",
        };
        assert!(transport.post(&post).is_err());
        assert_eq!(limiter.status(P).in_flight, 0, "the slot was given back");
    }

    #[test]
    fn a_download_counts_as_running_until_its_body_is_finished() {
        let (limiter, _) = limiter(limits(1));
        let transport = LimitedEngineTransport::new(
            CountingTransport(Arc::new(AtomicU32::new(0))),
            limiter.clone(),
            P,
            Priority::Foreground,
        );
        let reply = transport
            .get(&HttpRequest::get("https://example.invalid/a"))
            .unwrap();
        assert_eq!(limiter.status(P).in_flight, 1);
        drop(reply);
        assert_eq!(limiter.status(P).in_flight, 0);
    }

    struct SsFake {
        calls: Arc<AtomicU32>,
        status: u16,
        body: &'static [u8],
    }

    impl crate::identity_source::screenscraper::ScreenScraperTransport for SsFake {
        fn get(
            &self,
            _url: &str,
            _max_bytes: usize,
            _timeout: Duration,
        ) -> Result<
            crate::identity_source::screenscraper::ProviderResponse,
            crate::identity_source::screenscraper::ScreenScraperError,
        > {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(crate::identity_source::screenscraper::ProviderResponse {
                status: self.status,
                headers: BTreeMap::new(),
                body: self.body.to_vec(),
                retry_after: None,
            })
        }
    }

    fn ss_get(
        transport: &LimitedScreenScraperTransport<SsFake>,
    ) -> crate::identity_source::screenscraper::ProviderResponse {
        use crate::identity_source::screenscraper::ScreenScraperTransport;
        transport
            .get("https://example.invalid/x", 1024, Duration::from_secs(1))
            .unwrap()
    }

    #[test]
    fn the_account_answer_sets_threads_minute_day_and_unsuccessful_limits() {
        use crate::identity_source::screenscraper::QuotaSnapshot;
        let (limiter, _) = limiter(ProviderLimits::default());
        limiter.apply_screenscraper_quota(&QuotaSnapshot {
            requests_today: Some(7),
            negative_requests_today: Some(2),
            max_requests_per_minute: Some(30),
            max_requests_per_day: Some(20_000),
            max_negative_requests_per_day: Some(2_000),
            max_threads: Some(2),
        });
        let status = limiter.status(Provider::ScreenScraper);
        assert_eq!(
            status.limits,
            ProviderLimits {
                max_concurrent: 2,
                per_minute: Some(30),
                per_day: Some(20_000),
                unsuccessful_per_day: Some(2_000),
            }
        );
        assert_eq!(status.used_today, 7, "the service's own count is taken");
        assert_eq!(status.unsuccessful_today, 2);
        // A lower count from the service never lowers ours.
        limiter.note_provider_counts(Provider::ScreenScraper, Some(3), Some(0));
        assert_eq!(limiter.status(Provider::ScreenScraper).used_today, 7);
    }

    #[test]
    fn screenscraper_requests_are_held_at_each_limit_and_never_sent() {
        let (limiter, _) = limiter(limits(4));
        limiter.set_limits(
            Provider::ScreenScraper,
            ProviderLimits {
                per_day: Some(2),
                ..limits(4)
            },
        );
        let calls = Arc::new(AtomicU32::new(0));
        let transport = LimitedScreenScraperTransport::new(
            SsFake {
                calls: calls.clone(),
                status: 200,
                body: b"{}",
            },
            limiter.clone(),
            Priority::Foreground,
        );
        assert_eq!(ss_get(&transport).status, 200);
        assert_eq!(ss_get(&transport).status, 200);
        let held = ss_get(&transport);
        assert_eq!(held.status, 429);
        assert!(held.retry_after.is_some_and(|wait| wait.as_secs() > 0));
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_daily_quota_answer_pauses_screenscraper_until_the_next_utc_midnight() {
        let (limiter, clock) = limiter(limits(4));
        limiter.set_limits(Provider::ScreenScraper, limits(4));
        let midnight = (clock.now() / DAY_SECONDS + 1) * DAY_SECONDS;
        let transport = LimitedScreenScraperTransport::new(
            SsFake {
                calls: Arc::new(AtomicU32::new(0)),
                status: 430,
                body: b"",
            },
            limiter.clone(),
            Priority::Foreground,
        );
        assert_eq!(ss_get(&transport).status, 430);
        assert_eq!(
            limiter
                .try_acquire(Provider::ScreenScraper, Priority::Foreground)
                .err(),
            Some(Held::Paused {
                resume_at: midnight
            })
        );
    }

    #[test]
    fn an_answer_that_says_the_allowance_is_used_up_pauses_screenscraper() {
        let (limiter, _) = limiter(limits(4));
        limiter.set_limits(Provider::ScreenScraper, limits(4));
        let transport = LimitedScreenScraperTransport::new(
            SsFake {
                calls: Arc::new(AtomicU32::new(0)),
                status: 200,
                body: br#"{"header":{"success":"false","error":"Quota de requetes depasse"}}"#,
            },
            limiter.clone(),
            Priority::Foreground,
        );
        assert_eq!(ss_get(&transport).status, 200);
        assert!(matches!(
            limiter
                .try_acquire(Provider::ScreenScraper, Priority::Foreground)
                .err(),
            Some(Held::Paused { .. })
        ));
    }

    /// One slot, a real clock: the owner's single-request account.
    fn one_slot() -> RequestLimiter {
        let limiter = RequestLimiter::with_clock(Arc::new(SystemClock), None);
        limiter.set_limits(P, limits(1));
        limiter
    }

    fn wait_until(mut condition: impl FnMut() -> bool) {
        for _ in 0..200 {
            if condition() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("the condition was not reached in time");
    }

    #[test]
    fn with_one_slot_background_requests_run_one_at_a_time_when_idle() {
        let limiter = one_slot();
        let first = limiter.try_acquire(P, Priority::Background).unwrap();
        assert!(
            limiter.try_acquire(P, Priority::Background).is_err(),
            "never two at once"
        );
        first.finish(RequestOutcome::Success);
        let second = limiter.try_acquire(P, Priority::Background).unwrap();
        second.finish(RequestOutcome::Success);
        assert!(limiter.try_acquire(P, Priority::Background).is_ok());
    }

    #[test]
    fn with_one_slot_no_background_request_starts_while_a_person_is_present() {
        let limiter = one_slot();
        limiter.set_person_present(true);
        assert_eq!(
            limiter.try_acquire(P, Priority::Background).err(),
            Some(Held::PersonPresent)
        );
        // The person's own request takes the slot.
        assert!(limiter.try_acquire(P, Priority::Foreground).is_ok());
    }

    #[test]
    fn with_one_slot_an_interactive_request_is_served_next_and_never_alongside() {
        let limiter = one_slot();
        let running = Arc::new(AtomicU32::new(0));
        let highest = Arc::new(AtomicU32::new(0));
        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        let serve = |priority: Priority, name: &'static str| {
            let (limiter, running, highest, order) = (
                limiter.clone(),
                running.clone(),
                highest.clone(),
                order.clone(),
            );
            std::thread::spawn(move || {
                let permit = limiter.acquire(P, priority, None).unwrap();
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                highest.fetch_max(now, Ordering::SeqCst);
                order.lock().unwrap().push(name);
                std::thread::sleep(Duration::from_millis(40));
                running.fetch_sub(1, Ordering::SeqCst);
                permit.finish(RequestOutcome::Success);
            })
        };
        // A background request is running.
        let current = limiter.try_acquire(P, Priority::Background).unwrap();
        running.fetch_add(1, Ordering::SeqCst);
        // Another background request and then an interactive one queue up.
        let queued_background = serve(Priority::Background, "background");
        wait_until(|| limiter.status(P).in_flight == 1);
        let interactive = serve(Priority::Foreground, "interactive");
        wait_until(|| limiter.status(P).waiting_interactive == 1);
        // While the person's request waits, no new background request starts.
        assert_eq!(
            limiter.try_acquire(P, Priority::Background).err(),
            Some(Held::InteractiveWaiting)
        );
        running.fetch_sub(1, Ordering::SeqCst);
        current.finish(RequestOutcome::Success);
        interactive.join().unwrap();
        queued_background.join().unwrap();
        assert_eq!(*order.lock().unwrap(), vec!["interactive", "background"]);
        assert_eq!(highest.load(Ordering::SeqCst), 1, "never two at once");
        assert_eq!(limiter.status(P).waiting_interactive, 0);
    }

    #[test]
    fn with_one_slot_background_resumes_by_itself_after_the_person_leaves() {
        let limiter = one_slot();
        limiter.set_person_present(true);
        let started = Arc::new(AtomicBool::new(false));
        let worker = {
            let (limiter, started) = (limiter.clone(), started.clone());
            std::thread::spawn(move || {
                let permit = limiter.acquire(P, Priority::Background, None).unwrap();
                started.store(true, Ordering::SeqCst);
                permit.finish(RequestOutcome::Success);
            })
        };
        std::thread::sleep(Duration::from_millis(300));
        assert!(
            !started.load(Ordering::SeqCst),
            "held while the person is present"
        );
        limiter.set_person_present(false);
        worker.join().unwrap();
        assert!(started.load(Ordering::SeqCst), "resumed without a restart");
    }

    #[test]
    fn the_quota_view_shows_only_figures_the_limiter_enforces() {
        // The owner's ScreenScraper account: one request at a time,
        // 3,072 a minute, 20,000 a day.
        let (limiter, _) = limiter(ProviderLimits {
            max_concurrent: 1,
            per_minute: Some(3_072),
            per_day: Some(20_000),
            unsuccessful_per_day: None,
        });
        let running = limiter.try_acquire(P, Priority::Foreground).unwrap();
        let view = limiter.quota_view(P);
        assert_eq!(
            (
                view.in_flight,
                view.max_concurrent,
                view.used_today,
                view.per_day
            ),
            (1, 1, 1, Some(20_000))
        );
        assert_eq!(
            view.lines(),
            vec![
                "Requests today: 1 of 20,000".to_string(),
                "Requests this minute: 1 of 3,072".to_string(),
                "Requests at the same time: 1 running, up to 1".to_string(),
                "Waiting: the provider's limit on requests at the same time is reached".to_string(),
            ]
        );
        running.finish(RequestOutcome::RateLimited {
            retry_after: Some(Duration::from_secs(90)),
        });
        let held = limiter.quota_view(P);
        assert!(held.held_until.is_some());
        assert_eq!(held.held_reason, Some("the provider asked EmuWiz to wait"));
        limiter.note_success(P);
        assert!(limiter.quota_view(P).last_success.is_some());
    }

    #[test]
    fn a_routed_transport_limits_each_request_by_the_provider_its_host_belongs_to() {
        let (limiter, _) = limiter(limits(4));
        limiter.set_limits(
            Provider::SteamGridDb,
            ProviderLimits {
                per_day: Some(1),
                ..limits(4)
            },
        );
        limiter.set_limits(Provider::TheGamesDb, limits(4));
        let calls = Arc::new(AtomicU32::new(0));
        let transport = RoutedEngineTransport::new(
            CountingTransport(calls.clone()),
            limiter.clone(),
            Priority::Background,
        );
        let ask = |url: &str| transport.get(&HttpRequest::get(url));
        assert_eq!(
            ask("https://cdn2.steamgriddb.com/grid/a.png")
                .unwrap()
                .status,
            200
        );
        assert_eq!(
            ask("https://cdn2.steamgriddb.com/grid/b.png")
                .unwrap()
                .status,
            429,
            "SteamGridDB's own limit holds"
        );
        assert_eq!(
            ask("https://cdn.thegamesdb.net/images/a.jpg")
                .unwrap()
                .status,
            200,
            "another provider is not held by it"
        );
        assert!(
            ask("https://example.invalid/a.png").is_err(),
            "an unknown host is refused"
        );
        assert_eq!(calls.load(Ordering::SeqCst), 2);
    }

    struct CountingHasheous(Arc<AtomicU32>);

    impl HasheousTransport for CountingHasheous {
        fn post_json(
            &self,
            _url: &str,
            _body: &[u8],
        ) -> Result<HasheousHttpResponse, HasheousRequestError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(HasheousHttpResponse {
                status: 200,
                body: b"{}".to_vec(),
                retry_after_secs: None,
            })
        }
    }

    #[test]
    fn hasheous_goes_through_the_limiter_like_every_other_provider() {
        let clock = FakeClock::new();
        let limiter = RequestLimiter::with_clock(clock.clone(), None);
        limiter.set_limits(
            Provider::Hasheous,
            ProviderLimits {
                per_minute: Some(2),
                ..limits(4)
            },
        );
        let calls = Arc::new(AtomicU32::new(0));
        let transport = LimitedHasheousTransport::new(
            CountingHasheous(calls.clone()),
            limiter.clone(),
            Priority::Background,
        );
        // Every entry point is counted once: the default chain through
        // post_json_with_client_key does not take a second permit.
        assert!(transport.post_json("https://x.invalid", b"{}").is_ok());
        assert!(
            transport
                .post_json_with_client_key("https://x.invalid", b"{}", None)
                .is_ok()
        );
        match transport.post_json_with_metadata("https://x.invalid", b"{}") {
            Err(HasheousRequestError::RateLimited {
                retry_after_secs: Some(wait),
                ..
            }) => assert!((1..=60).contains(&wait)),
            other => panic!("expected the limiter to hold the request: {other:?}"),
        }
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "a held request is never sent"
        );
        clock.advance(61);
        assert!(transport.post_json("https://x.invalid", b"{}").is_ok());
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn seconds_until_day_end_counts_to_utc_midnight() {
        assert_eq!(seconds_until_day_end(DAY_SECONDS * 3), DAY_SECONDS);
        assert_eq!(seconds_until_day_end(DAY_SECONDS * 3 + 86_399), 1);
    }

    #[test]
    fn a_request_that_never_reached_the_provider_is_not_counted() {
        let (limiter, _) = limiter(limits(2));
        let permit = limiter.try_acquire(P, Priority::Background).unwrap();
        permit.finish(RequestOutcome::NotReached);
        assert_eq!(limiter.status(P).used_today, 0);
        let permit = limiter.try_acquire(P, Priority::Background).unwrap();
        permit.finish(RequestOutcome::Failed);
        assert_eq!(limiter.status(P).used_today, 1);
    }

    #[test]
    fn a_provider_that_refused_the_key_is_asked_no_more_in_that_run() {
        let (limiter, _) = limiter(limits(2));
        let run = limiter.for_one_run();
        for status in [401, 403] {
            let run = limiter.for_one_run();
            let permit = run.try_acquire(P, Priority::Background).unwrap();
            permit.finish(outcome_for_status(status, None));
            assert!(run.clone().try_acquire(P, Priority::Background).is_err());
        }
        // Another provider, and another run, are not affected.
        let permit = run.try_acquire(P, Priority::Background).unwrap();
        permit.finish(RequestOutcome::SignInRefused);
        assert!(
            run.try_acquire(Provider::Hasheous, Priority::Background)
                .is_ok()
        );
        assert!(limiter.try_acquire(P, Priority::Background).is_ok());
    }

    #[test]
    fn a_daily_limit_holds_automatic_requests_and_not_the_persons() {
        let (limiter, _) = limiter(limits(2));
        let run = limiter
            .for_one_run()
            .with_background_limits(BTreeMap::from([(P, 1)]));
        assert!(!run.over_background_limit(P, Priority::Background));
        run.try_acquire(P, Priority::Background)
            .unwrap()
            .finish(RequestOutcome::Success);
        assert!(run.over_background_limit(P, Priority::Background));
        assert!(!run.over_background_limit(P, Priority::Foreground));
        assert!(!limiter.over_background_limit(P, Priority::Background));
        let none = limiter
            .clone()
            .with_background_limits(BTreeMap::from([(P, 0)]));
        assert!(none.over_background_limit(P, Priority::Background));
        // The total counts every provider's requests, and holds them all.
        let total = limiter.clone().with_background_total(Some(1));
        assert!(total.over_background_limit(Provider::Hasheous, Priority::Background));
        assert!(!total.over_background_limit(Provider::Hasheous, Priority::Foreground));
        let more = limiter.clone().with_background_total(Some(2));
        assert!(!more.over_background_limit(Provider::Hasheous, Priority::Background));
        // Nothing is paused for anyone.
        assert!(limiter.try_acquire(P, Priority::Foreground).is_ok());
    }
}
