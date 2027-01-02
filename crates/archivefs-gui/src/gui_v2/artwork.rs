//! Three bounded lanes: two local decoders and one remote/cache writer. UI work
//! is map lookups, queueing and bounded texture uploads, never image/file I/O.
use super::{
    library::SharedLibrary,
    media_sources::{Kind, MediaIndex, Source},
    thumbnail::{self, Pixels, Timings},
};
use archivefs_core::identity_source::romm::connectivity::RommConnectivity;
use archivefs_core::identity_source::romm::local_discovery::{
    validate_with_local_fallback, verify_romm,
};
use eframe::egui;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    time::{Duration, Instant, UNIX_EPOCH},
};

pub(super) const LOCAL_WORKERS: usize = 2;
pub(super) const REMOTE_WORKERS: usize = 1;
const MAX_QUEUE: usize = 96;
/// A failed picture (for example an unreachable provider) is asked for again
/// after this long, instead of staying failed until the library is reloaded.
const FAILURE_RETRY: Duration = Duration::from_secs(120);
const MAX_TEXTURES: usize = 192;
/// After a provider proves unreachable, further remote pictures fail fast for
/// this long without touching the network; then exactly one probe is allowed.
/// Shorter than [`FAILURE_RETRY`] so a picture's own retry finds a fresh probe.
pub(super) const PROVIDER_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct Key {
    pub game: i64,
    pub kind: Kind,
    pub generation: u64,
    /// Local artwork and covers already in the disk cache only, read-only: a
    /// cache miss ends as `Missing` and is never handed to the remote lane, and
    /// nothing is written (no thumbnail published, no cache entry repaired). A
    /// separate key, so a local-only miss never hides a picture elsewhere.
    pub local_only: bool,
}

/// Why a picture could not be produced. `connectivity` is set only when the
/// cause is the provider's state (unreachable, unauthorised, switched off), so
/// the interface never mistakes an offline server for a missing picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ResolveFailure {
    pub message: String,
    pub connectivity: Option<RommConnectivity>,
}
/// Message of the failure a local-only request ends with on a cache miss.
const NOT_CACHED_LOCALLY: &str = "This cover is not stored on this computer.";

impl ResolveFailure {
    fn not_cached_locally() -> Self {
        NOT_CACHED_LOCALLY.into()
    }
    fn is_not_cached_locally(&self) -> bool {
        self.connectivity.is_none() && self.message == NOT_CACHED_LOCALLY
    }
    fn provider(state: RommConnectivity) -> Self {
        Self {
            message: state.plain_message().into(),
            connectivity: Some(state),
        }
    }
}
impl From<String> for ResolveFailure {
    fn from(message: String) -> Self {
        Self {
            message,
            connectivity: None,
        }
    }
}
impl From<&str> for ResolveFailure {
    fn from(message: &str) -> Self {
        message.to_string().into()
    }
}

/// What the last remote attempts showed about the RomM provider. Shared by the
/// picture workers so one unreachable provider costs one attempt per backoff
/// window, not one per visible cover, and never holds up other providers.
pub(super) struct ProviderHealth {
    backoff: Duration,
    last: Mutex<Option<(RommConnectivity, Instant)>>,
    /// Local Docker fallback for the session; `None` where discovery is not
    /// wanted (tests), so nothing ever runs `docker` by accident.
    endpoints:
        Option<&'static archivefs_core::identity_source::romm::local_discovery::EndpointSession>,
}
impl ProviderHealth {
    pub(super) fn new(backoff: Duration) -> Self {
        Self {
            backoff,
            last: Mutex::new(None),
            endpoints: None,
        }
    }
    pub(super) fn with_local_discovery(mut self) -> Self {
        self.endpoints =
            Some(archivefs_core::identity_source::romm::local_discovery::shared_session());
        self
    }
    /// `Some(state)` when a request should fail fast without any network use.
    /// When the window has passed, the caller becomes the single probe: the
    /// window restarts so everything else keeps failing fast until it reports.
    fn gate(&self) -> Option<RommConnectivity> {
        let mut last = self.last.lock().ok()?;
        let (state, since) = (*last)?;
        let waits =
            state.is_recoverable_by_waiting() || state == RommConnectivity::AuthenticationFailed;
        if !waits {
            return None;
        }
        if since.elapsed() < self.backoff {
            return Some(state);
        }
        *last = Some((state, Instant::now()));
        None
    }
    fn record(&self, state: RommConnectivity) {
        if let Ok(mut last) = self.last.lock() {
            *last = Some((state, Instant::now()));
        }
    }
    /// A person asked to retry: the next request is allowed through.
    pub(super) fn reset(&self) {
        if let Ok(mut last) = self.last.lock() {
            *last = None;
        }
    }
    pub(super) fn snapshot(&self) -> Option<(RommConnectivity, Duration)> {
        self.last
            .lock()
            .ok()
            .and_then(|last| last.map(|(state, at)| (state, at.elapsed())))
    }
}

struct Request {
    key: Key,
    index: Arc<MediaIndex>,
    remote: bool,
    cancel: Arc<AtomicBool>,
    cache: Option<std::path::PathBuf>,
}
/// A provider-state failure is `Unavailable` (the picture may well exist); any
/// other failure is `Failed`. Neither is ever `Missing`.
pub(super) fn picture_for_failure(failure: ResolveFailure) -> Picture {
    match failure.connectivity {
        Some(issue) if issue != RommConnectivity::Reachable => Picture::Unavailable {
            issue,
            message: failure.message,
        },
        _ => Picture::Failed(failure.message),
    }
}

/// What to say in a picture's place. Pure, so every state is unit-testable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PictureLabel {
    pub headline: &'static str,
    pub detail: Option<String>,
}
impl PictureLabel {
    fn new(headline: &'static str) -> Self {
        Self {
            headline,
            detail: None,
        }
    }
}
/// A: index not ready · B: ready (no label) · C: loading · D: provider
/// unavailable · E: no picture · F: failed, will retry.
pub(super) fn picture_label(
    preparing: bool,
    paused: bool,
    picture: Option<&Picture>,
) -> PictureLabel {
    match picture {
        Some(Picture::Ready { .. }) => PictureLabel::new(""),
        _ if preparing => PictureLabel::new("Preparing artwork…"),
        Some(Picture::Missing) => PictureLabel::new("No picture yet"),
        Some(Picture::Unavailable { issue, .. }) => PictureLabel {
            headline: "Picture unavailable",
            detail: Some(issue.plain_message().to_string()),
        },
        Some(Picture::Failed(_)) => PictureLabel {
            headline: "Picture temporarily unavailable",
            detail: Some("Will try again soon.".into()),
        },
        _ if paused => PictureLabel::new("Pictures paused"),
        _ => PictureLabel::new("Loading picture…"),
    }
}

#[derive(Default)]
struct Queue {
    jobs: VecDeque<Request>,
    stopped: bool,
}
type SharedQueue = Arc<(Mutex<Queue>, Condvar)>;
#[cfg(test)]
pub(super) type Indexer = Arc<dyn Fn(&SharedLibrary) -> MediaIndex + Send + Sync>;
/// Builds the index; ends early once the flag is set.
/// The flag asks for every picture folder, also those on slow storage.
type StoppableIndexer = Arc<dyn Fn(&SharedLibrary, &AtomicBool, bool) -> MediaIndex + Send + Sync>;

/// One index to build.
struct IndexRequest {
    generation: u64,
    library: SharedLibrary,
    /// Run the thumbnail-cache eviction after the build; a read-only build
    /// never does.
    trim: bool,
    /// Set when a newer request replaced this one.
    stop: Arc<AtomicBool>,
}

enum Reply {
    Index {
        generation: u64,
        index: Arc<MediaIndex>,
    },
    Picture {
        key: Key,
        /// Boxed: decoded pixels are far larger than the index reply.
        result: Box<Result<Pixels, ResolveFailure>>,
        completed: Instant,
    },
}

pub(super) enum Picture {
    Loading,
    Missing,
    /// The picture is known to exist (or may exist) but the provider cannot
    /// serve it right now. Not the same as `Missing`.
    Unavailable {
        issue: RommConnectivity,
        message: String,
    },
    Failed(String),
    Ready {
        texture: egui::TextureHandle,
        timings: Timings,
    },
}

pub(super) struct Artwork {
    queue: SharedQueue,
    index_requests: Option<Sender<IndexRequest>>,
    /// Stops the index build asked for last.
    index_stop: Arc<AtomicBool>,
    index_replies: Receiver<Reply>,
    replies: Receiver<Reply>,
    pub index: Option<Arc<MediaIndex>>,
    pub generation: u64,
    pub pictures: HashMap<Key, Picture>,
    failed_at: HashMap<Key, Instant>,
    failure_retry: Duration,
    pending: HashMap<Key, Arc<AtomicBool>>,
    wanted: HashSet<Key>,
    last_seen: HashMap<Key, u64>,
    frame: u64,
    pub requested: u64,
    pub completed: u64,
    pub failures: u64,
    pub cancelled: u64,
    pub index_loading: bool,
    /// The pictures found after the index was shown have been taken up.
    late_taken: bool,
    /// The index was built read-only; the thumbnail-cache eviction is owed.
    trim_pending: bool,
    pub paused: bool,
    cache: Option<std::path::PathBuf>,
    pub health: Arc<ProviderHealth>,
}

impl Artwork {
    pub fn start(context: egui::Context) -> Self {
        Self::with_cache(context, None)
    }
    pub fn with_cache(context: egui::Context, cache: Option<std::path::PathBuf>) -> Self {
        Self::with_stoppable_indexer(
            context,
            cache,
            Arc::new(
                |library: &SharedLibrary, stop: &AtomicBool, everything: bool| {
                    if everything {
                        MediaIndex::discover_everything_until(library, stop)
                    } else {
                        MediaIndex::discover_until(library, stop)
                    }
                },
            ),
        )
    }
    /// The index builder is injected so tests never read a developer's real
    /// provider data; production always uses [`MediaIndex::discover`].
    #[cfg(test)]
    pub fn with_indexer(
        context: egui::Context,
        cache: Option<std::path::PathBuf>,
        indexer: Indexer,
    ) -> Self {
        Self::with_stoppable_indexer(
            context,
            cache,
            Arc::new(move |library: &SharedLibrary, _: &AtomicBool, _: bool| indexer(library)),
        )
    }
    fn with_stoppable_indexer(
        context: egui::Context,
        cache: Option<std::path::PathBuf>,
        indexer: StoppableIndexer,
    ) -> Self {
        let queue: SharedQueue = Arc::default();
        let health = Arc::new(ProviderHealth::new(PROVIDER_BACKOFF).with_local_discovery());
        let (answers, replies) = mpsc::sync_channel(32);
        let (index_answers, index_replies) = mpsc::sync_channel(1);
        let (index_requests, index_rx) = mpsc::channel::<IndexRequest>();
        {
            let index_answers = index_answers.clone();
            let context = context.clone();
            let trim_root = cache.clone();
            crate::gui_v2::backend::spawn_worker(move || {
                // Preparing artwork is background work: the window's own reads
                // and drawing come first.
                archivefs_core::dat::auto_identify::lower_this_thread_priority();
                let mut trim_owed = false;
                while let Ok(mut request) = index_rx.recv() {
                    // A rescan can supersede a queued index. Only build the newest.
                    // A superseded request's trim is kept, never dropped.
                    while let Ok(newer) = index_rx.try_recv() {
                        trim_owed |= request.trim;
                        request = newer;
                    }
                    trim_owed |= request.trim;
                    let index = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        indexer(&request.library, &request.stop, false)
                    }))
                    .unwrap_or_else(|_| MediaIndex {
                        warnings: vec![
                            "Artwork discovery stopped unexpectedly. Reload the library to retry."
                                .into(),
                        ],
                        ..MediaIndex::default()
                    });
                    // Replaced while it was being built: nobody waits for it.
                    if request.stop.load(Ordering::Relaxed) {
                        continue;
                    }
                    if std::mem::take(&mut trim_owed)
                        && let Ok(root) = trim_root
                            .clone()
                            .map(Ok)
                            .unwrap_or_else(thumbnail::cache_root)
                    {
                        // Tidying the cache never costs the index just built.
                        let _ = std::panic::catch_unwind(|| thumbnail::trim_cache(&root));
                    }
                    let index = Arc::new(index);
                    if index_answers
                        .send(Reply::Index {
                            generation: request.generation,
                            index: index.clone(),
                        })
                        .is_err()
                    {
                        break;
                    }
                    log::debug!(
                        "gui_v2 artwork indexing finished: generation {}",
                        request.generation
                    );
                    context.request_repaint();
                    // The index is in use now. Folders beside the games that
                    // still have to be listed are read after it, so a slow
                    // drive never holds the index back.
                    let add_late = |index: &MediaIndex| {
                        let Ok(late) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                                crate::gui_v2::media_sources::late_beside_games(
                                    index,
                                    &request.library,
                                    &request.stop,
                                )
                            }))
                        else {
                            return false;
                        };
                        if !request.stop.load(Ordering::Relaxed)
                            && !late.is_empty()
                            && index.late.set(late).is_ok()
                        {
                            context.request_repaint();
                        }
                        true
                    };
                    let looked_through = add_late(&index);
                    if request.stop.load(Ordering::Relaxed) {
                        continue;
                    }
                    if !index.left_for_later {
                        index.complete.store(looked_through, Ordering::Release);
                        context.request_repaint();
                        continue;
                    }
                    // Last, the folders on a network share or the like: the
                    // index is built again with them and takes the place of
                    // the one in use. Failing leaves that one as it is.
                    let Ok(full) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        indexer(&request.library, &request.stop, true)
                    })) else {
                        continue;
                    };
                    if request.stop.load(Ordering::Relaxed) {
                        continue;
                    }
                    let full = Arc::new(full);
                    if index_answers
                        .send(Reply::Index {
                            generation: request.generation,
                            index: full.clone(),
                        })
                        .is_err()
                    {
                        break;
                    }
                    context.request_repaint();
                    let looked_through = add_late(&full);
                    if !request.stop.load(Ordering::Relaxed) {
                        full.complete.store(looked_through, Ordering::Release);
                        context.request_repaint();
                    }
                }
            });
        }
        for worker in 0..LOCAL_WORKERS + REMOTE_WORKERS {
            let remote = worker >= LOCAL_WORKERS;
            let queue = queue.clone();
            let answers = answers.clone();
            let context = context.clone();
            let health = health.clone();
            crate::gui_v2::backend::spawn_worker(move || {
                let transport = TimedTransport::default();
                loop {
                    let request = {
                        let (lock, ready) = &*queue;
                        let Ok(mut state) = lock.lock() else {
                            break;
                        };
                        loop {
                            if state.stopped {
                                return;
                            }
                            if let Some(position) =
                                state.jobs.iter().position(|job| job.remote == remote)
                            {
                                break state.jobs.remove(position);
                            }
                            state = match ready.wait(state) {
                                Ok(state) => state,
                                Err(_) => return,
                            };
                        }
                    };
                    let Some(mut request) = request else {
                        continue;
                    };
                    let result = if request.cancel.load(Ordering::Relaxed) {
                        Err("Cancelled".into())
                    } else {
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| resolve(&request, &transport, &health)))
                            .unwrap_or_else(|_| Err("The picture could not be decoded safely. Retry or choose another picture.".into()))
                    };
                    let result = match after_resolve(&request, result) {
                        Next::Reply(result) => result,
                        Next::Promote => {
                            // Probe disk caches on a local lane first. A slow
                            // online request cannot queue ahead of cached covers.
                            request.remote = true;
                            if let Ok(mut state) = queue.0.lock() {
                                state.jobs.push_back(request);
                                queue.1.notify_all();
                            }
                            continue;
                        }
                    };
                    if answers
                        .send(Reply::Picture {
                            key: request.key,
                            result: Box::new(result),
                            completed: Instant::now(),
                        })
                        .is_err()
                    {
                        break;
                    }
                    context.request_repaint();
                }
            });
        }
        Self {
            queue,
            index_requests: Some(index_requests),
            index_stop: Arc::default(),
            index_replies,
            replies,
            index: None,
            generation: 0,
            cache,
            pictures: HashMap::new(),
            late_taken: false,
            failed_at: HashMap::new(),
            failure_retry: FAILURE_RETRY,
            pending: HashMap::new(),
            wanted: HashSet::new(),
            last_seen: HashMap::new(),
            frame: 0,
            requested: 0,
            completed: 0,
            failures: 0,
            cancelled: 0,
            index_loading: false,
            trim_pending: false,
            paused: false,
            health,
        }
    }

    /// Covers were added to the index in use: a game answered "no picture"
    /// before is asked again.
    pub(super) fn ask_missing_again(&mut self) {
        self.pictures
            .retain(|_, picture| !matches!(picture, Picture::Missing));
    }

    pub fn reload(&mut self, library: SharedLibrary) {
        self.trim_pending = false;
        self.reload_with(library, true);
    }
    /// Builds the index read-only: discovery only, never the thumbnail-cache
    /// eviction. The eviction then runs once, before the first ordinary
    /// picture request, so other surfaces keep their cache behaviour.
    pub fn reload_read_only(&mut self, library: SharedLibrary) {
        self.trim_pending = true;
        self.reload_with(library, false);
    }
    fn reload_with(&mut self, library: SharedLibrary, trim: bool) {
        self.cancel();
        self.paused = false;
        self.generation += 1;
        // The build under way is for the old rows: it ends now, so the new
        // one does not wait for it.
        self.index_stop.store(true, Ordering::Relaxed);
        self.index_stop = Arc::default();
        self.pending.clear();
        self.index = None;
        self.late_taken = false;
        self.index_loading = true;
        self.pictures.clear();
        self.last_seen.clear();
        self.requested = 0;
        self.completed = 0;
        self.failures = 0;
        self.cancelled = 0;
        log::debug!(
            "gui_v2 artwork indexing queued: generation {}, {} library games",
            self.generation,
            library.games.len()
        );
        if self.index_requests.as_ref().is_none_or(|sender| {
            sender
                .send(IndexRequest {
                    generation: self.generation,
                    library,
                    trim,
                    stop: self.index_stop.clone(),
                })
                .is_err()
        }) {
            // The index worker has stopped and cannot restart, so drop its
            // channel: callers can see that no index is coming this session
            // instead of asking again on every frame.
            self.index_requests = None;
            self.index_loading = false;
        }
    }
    /// The index worker has stopped, so no index will be built this session.
    /// A surface that prepares the index on demand checks this before asking.
    pub fn index_unavailable(&self) -> bool {
        self.index_requests.is_none()
    }
    pub fn begin_frame(&mut self, context: &egui::Context) {
        self.frame += 1;
        self.wanted.clear();
        match self.index_replies.try_recv() {
            Ok(Reply::Index { generation, index }) if generation == self.generation => {
                // A fuller index of the same library: "no picture" is asked
                // again, pictures already shown stay.
                if self.index.is_some() {
                    self.late_taken = false;
                    self.pictures
                        .retain(|_, picture| !matches!(picture, Picture::Missing));
                }
                self.index = Some(index);
                self.index_loading = false;
                context.request_repaint();
            }
            // The index worker is gone and will never answer: nothing is
            // under way any more.
            Err(mpsc::TryRecvError::Disconnected) if self.index_loading => {
                self.index_requests = None;
                self.index_loading = false;
                context.request_repaint();
            }
            _ => {}
        }
        // Pictures found beside the games after the index was shown: a game
        // answered "no picture" before is asked again, once.
        if !self.late_taken
            && self
                .index
                .as_ref()
                .is_some_and(|index| index.late.get().is_some())
        {
            self.late_taken = true;
            // One that is not to be shown by itself goes from the window too.
            let held_back = (self.index.as_ref())
                .map(|index| index.games_held_back())
                .unwrap_or_default();
            self.pictures.retain(|key, picture| {
                !matches!(picture, Picture::Missing) && !held_back.contains(&key.game)
            });
            self.pending.retain(|key, cancel| {
                let held_back = held_back.contains(&key.game);
                if held_back {
                    cancel.store(true, Ordering::Relaxed);
                }
                !held_back
            });
            context.request_repaint();
        }
        // Bound uploads per frame; the bounded reply channel supplies backpressure.
        for _ in 0..4 {
            let Ok(reply) = self.replies.try_recv() else {
                break;
            };
            match reply {
                Reply::Index { generation, index } if generation == self.generation => {
                    self.index = Some(index);
                    self.index_loading = false;
                }
                Reply::Picture {
                    key,
                    result,
                    completed,
                } if key.generation == self.generation => {
                    self.completed += 1;
                    let cancelled = self
                        .pending
                        .remove(&key)
                        .is_none_or(|cancel| cancel.load(Ordering::Relaxed));
                    if !cancelled {
                        let picture = match *result {
                            Ok(mut pixels) => {
                                pixels.timings.delivery = completed.elapsed();
                                log::debug!("gui_v2 artwork {:?}: {:?}", key, pixels.timings);
                                let texture = context.load_texture(
                                    format!("v2-{}-{:?}-{}", key.game, key.kind, key.generation),
                                    pixels.image,
                                    egui::TextureOptions::LINEAR,
                                );
                                Picture::Ready {
                                    texture,
                                    timings: pixels.timings,
                                }
                            }
                            Err(failure) if key.local_only && failure.is_not_cached_locally() => {
                                Picture::Missing
                            }
                            Err(failure) => {
                                self.failures += 1;
                                self.failed_at.insert(key, Instant::now());
                                picture_for_failure(failure)
                            }
                        };
                        self.pictures.insert(key, picture);
                    } else {
                        self.cancelled += 1;
                        self.pictures.remove(&key);
                    }
                }
                _ => {}
            }
            context.request_repaint();
        }
    }
    pub fn key(&self, game: i64, kind: Kind) -> Key {
        Key {
            game,
            kind,
            generation: self.generation,
            local_only: false,
        }
    }
    pub fn local_key(&self, game: i64, kind: Kind) -> Key {
        Key {
            local_only: true,
            ..self.key(game, kind)
        }
    }
    pub fn request(&mut self, game: i64, kind: Kind) -> Key {
        if self.trim_pending && self.index.is_some() {
            self.trim_pending = false;
            let root = self.cache.clone();
            crate::gui_v2::backend::spawn_worker(move || {
                if let Ok(root) = root.map(Ok).unwrap_or_else(thumbnail::cache_root) {
                    thumbnail::trim_cache(&root);
                }
            });
        }
        let key = self.key(game, kind);
        self.request_key(key)
    }
    /// Like [`Self::request`], but only local artwork and covers already in
    /// the disk cache: never a provider request, never a new cache entry.
    pub fn request_local(&mut self, game: i64, kind: Kind) -> Key {
        let key = self.local_key(game, kind);
        self.request_key(key)
    }
    fn request_key(&mut self, key: Key) -> Key {
        let (game, kind) = (key.game, key.kind);
        self.wanted.insert(key);
        self.last_seen.insert(key, self.frame);
        // A failure is not permanent: once it is old enough, forget it so the
        // picture is requested again.
        if matches!(
            self.pictures.get(&key),
            Some(Picture::Failed(_) | Picture::Unavailable { .. })
        ) && self
            .failed_at
            .get(&key)
            .is_some_and(|at| at.elapsed() >= self.failure_retry)
        {
            self.pictures.remove(&key);
            self.failed_at.remove(&key);
        }
        if self.paused || self.pictures.contains_key(&key) || self.pending.contains_key(&key) {
            return key;
        }
        let Some(index) = self.index.as_ref() else {
            return key;
        };
        let Some(source) = index.source(game, kind) else {
            self.pictures.insert(key, Picture::Missing);
            return key;
        };
        let _ = source;
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut state) = self.queue.0.lock()
            && state.jobs.len() < MAX_QUEUE
        {
            state.jobs.push_back(Request {
                key,
                index: index.clone(),
                remote: false,
                cancel: cancel.clone(),
                cache: self.cache.clone(),
            });
            self.pending.insert(key, cancel);
            self.pictures.insert(key, Picture::Loading);
            self.requested += 1;
            self.queue.1.notify_all();
        }
        key
    }
    pub fn end_frame(&mut self) {
        for (key, cancel) in &self.pending {
            if !self.wanted.contains(key) {
                cancel.store(true, Ordering::Relaxed);
            }
        }
        if self.pictures.len() > MAX_TEXTURES {
            let mut old: Vec<_> = self
                .last_seen
                .iter()
                .filter(|(key, _)| !self.wanted.contains(key) && !self.pending.contains_key(key))
                .map(|(key, frame)| (*key, *frame))
                .collect();
            old.sort_by_key(|(_, frame)| *frame);
            for (key, _) in old.into_iter().take(self.pictures.len() - MAX_TEXTURES) {
                self.pictures.remove(&key);
                self.last_seen.remove(&key);
            }
        }
    }
    pub fn retry(&mut self, key: Key) {
        // A person's explicit retry is allowed to probe the provider again.
        self.health.reset();
        if !self.pending.contains_key(&key) {
            self.pictures.remove(&key);
            self.failed_at.remove(&key);
        }
        self.paused = false;
    }
    pub fn cancel(&mut self) {
        self.paused = true;
        for cancel in self.pending.values() {
            cancel.store(true, Ordering::Relaxed);
        }
    }
    /// The picture list is not ready to answer yet: covers cannot be looked up
    /// until the artwork index exists.
    pub fn preparing(&self) -> bool {
        self.index.is_none()
    }
    /// [`picture_label`] for this pipeline's current state. With the index
    /// worker stopped, a picture that is not already known is unavailable,
    /// never "Preparing artwork…" for the rest of the session.
    pub fn label(&self, key: Key) -> PictureLabel {
        let picture = self.pictures.get(&key);
        if picture.is_none() && self.index.is_none() && self.index_unavailable() {
            return PictureLabel {
                headline: "Pictures unavailable",
                detail: Some(super::ARTWORK_STOPPED.into()),
            };
        }
        // A stopped worker is not preparing: a known picture keeps its label.
        let preparing = self.preparing() && !self.index_unavailable();
        picture_label(preparing, self.paused, picture)
    }
    /// How long until a failed picture is asked for again (only while it stays
    /// on screen). `None` when the picture is not in a retryable state.
    pub fn retry_in(&self, key: Key) -> Option<Duration> {
        matches!(
            self.pictures.get(&key),
            Some(Picture::Failed(_) | Picture::Unavailable { .. })
        )
        .then(|| {
            self.failed_at.get(&key).map_or(Duration::ZERO, |at| {
                self.failure_retry.saturating_sub(at.elapsed())
            })
        })
    }
    pub fn active(&self) -> usize {
        self.pending.len()
    }
    /// Stands in for an index worker thread that has died: the next index
    /// request finds its channel closed, as it would in production.
    #[cfg(test)]
    pub(super) fn stop_index_worker_for_test(&mut self) {
        let (sender, _) = mpsc::channel();
        self.index_requests = Some(sender);
    }
}

impl Drop for Artwork {
    fn drop(&mut self) {
        self.cancel();
        self.index_stop.store(true, Ordering::Relaxed);
        self.index_requests.take();
        if let Ok(mut state) = self.queue.0.lock() {
            state.stopped = true;
            state.jobs.clear();
            self.queue.1.notify_all();
        }
    }
}

fn resolve(
    request: &Request,
    transport: &TimedTransport,
    health: &ProviderHealth,
) -> Result<Option<Pixels>, ResolveFailure> {
    resolve_with(
        request,
        transport,
        &archivefs_core::identity_source::net_policy::SystemResolver,
        health,
    )
}

/// A RomM picture read from the media folder the person mapped, before RomM's
/// address, token or reachability matter: what is on this computer is shown
/// while RomM is off or down. Nothing in that folder is changed.
fn from_mapped_folder(
    request: &Request,
    cache: &archivefs_core::identity_source::artwork::ArtworkCache,
    picture: &archivefs_core::identity_source::artwork::ArtworkRequest<'_>,
) -> Option<archivefs_core::identity_source::artwork::CachedThumbnail> {
    use archivefs_core::identity_source::romm::media_mapping::validate_romm_media_mapping;
    let mapping = request.index.settings.source.media_mapping.as_ref()?;
    let mapping = validate_romm_media_mapping(mapping).ok()?;
    let now = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    cache
        .fetch_mapped(
            &mapping,
            &request.index.server,
            picture,
            now,
            Some(&request.cancel),
        )
        .ok()
        .flatten()
}

/// The resolver with its network seams injected: name resolution and the HTTP
/// transport. Production passes the system resolver and `ureq`; tests pass
/// fakes, so no test depends on a developer's DNS or on a real RomM.
fn resolve_with<R, T>(
    request: &Request,
    transport: &TimedTransport<T>,
    resolver: &R,
    health: &ProviderHealth,
) -> Result<Option<Pixels>, ResolveFailure>
where
    R: archivefs_core::identity_source::net_policy::HostResolver,
    T: archivefs_core::identity_source::romm::client::RommTransport,
{
    let start = Instant::now();
    let source = request
        .index
        .source(request.key.game, request.key.kind)
        .ok_or("No picture is available.")?;
    let metadata_time = start.elapsed();
    let mut pixels = match source {
        Source::Local(path) => {
            let root = request
                .cache
                .clone()
                .map(Ok)
                .unwrap_or_else(thumbnail::cache_root)?;
            if request.key.local_only {
                thumbnail::load_local_read_only(path, &root)?
            } else {
                thumbnail::load_local(path, &root)?
            }
        }
        Source::Remote { record, kind } => {
            use archivefs_core::identity_source::{
                artwork::{ArtworkCache, ArtworkRequest},
                model::IdentityProvider,
                romm::config::ConfigRefusal,
                settings::load_token_file,
            };
            let request_art = match kind {
                Kind::Cover => ArtworkRequest::from_record(record),
                Kind::Screenshot(index) => ArtworkRequest::from_media(
                    &record.provider_game_id,
                    record
                        .artwork
                        .as_ref()
                        .and_then(|art| art.screenshots.get(*index))
                        .ok_or("This screenshot is no longer available.")?,
                ),
            };
            let cache = ArtworkCache::new(&request.index.identity_root, IdentityProvider::Romm);
            let mut timings = Timings::default();
            let start = Instant::now();
            // Cache first: a cached picture never needs the provider, so it is
            // shown whether or not RomM can be reached.
            let configured = request.index.settings.source.url.trim().to_string();
            // A cover fetched through a session-only local route is stored under the
            // configured server's id, so one lookup serves every route.
            let cached = if request.key.local_only {
                cache.peek(&request.index.server, &request_art)
            } else {
                cache.lookup(&request.index.server, &request_art)
            };
            timings.lookup = start.elapsed();
            timings.cache_hit = cached.is_some();
            let thumbnail = if let Some(cached) = cached {
                cached
            } else if !request.remote {
                return Ok(None);
            } else if let Some(mapped) = from_mapped_folder(request, &cache, &request_art) {
                mapped
            } else {
                let settings = &request.index.settings.source;
                if !settings.enabled {
                    return Err(ResolveFailure {
                        message:
                            "Online artwork is switched off. Existing pictures remain available."
                                .into(),
                        connectivity: Some(RommConnectivity::Disabled),
                    });
                }
                if settings.url.trim().is_empty() {
                    return Err(ResolveFailure::provider(RommConnectivity::NotConfigured));
                }
                // A provider that just proved unreachable is not asked again for
                // every visible cover: fail fast, no DNS, no socket.
                if let Some(state) = health.gate() {
                    return Err(ResolveFailure::provider(state));
                }
                let start = Instant::now();
                let token = load_token_file(settings.token_path.as_deref()).map_err(|_| ResolveFailure {
                    message: "Artwork access needs attention. Open Sources & Providers to check the connection.".into(),
                    connectivity: Some(RommConnectivity::AuthenticationFailed),
                })?;
                let source = validate_with_local_fallback(
                    health.endpoints,
                    settings,
                    &token,
                    &request.index.trusted_roots,
                    resolver,
                    transport,
                )
                .map_err(|refusal| {
                    let state = match &refusal {
                        ConfigRefusal::Endpoint(endpoint) => {
                            Some(RommConnectivity::from_endpoint_refusal(endpoint))
                        }
                        _ => None,
                    };
                    if let Some(state) = state.filter(|state| state.is_unreachable()) {
                        health.record(state);
                    }
                    match state {
                        Some(state) => ResolveFailure::provider(state),
                        None => ResolveFailure::from(
                            "The artwork connection could not be approved. Check its setup in Sources & Providers.",
                        ),
                    }
                })?;
                transport.reset();
                let now = std::time::SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap_or_default()
                    .as_secs() as i64;
                let fetch = |source: &archivefs_core::identity_source::romm::config::ValidatedRommSource| {
                    cache.fetch(source, transport, &request_art, now, Some(&request.cancel))
                };
                let mut result = fetch(&source);
                // The endpoint answered nothing: if a local Docker route is (or was)
                // in use, rediscover it once, verify RomM again and retry this
                // picture once. Never more than once, and never for auth/API errors.
                if let (Err(refusal), Some(session)) = (&result, health.endpoints)
                    && let Some(state) = RommConnectivity::from_artwork_refusal(refusal)
                    && state.is_unreachable()
                    && let Some(_next) =
                        session.recover_after_failure(&configured, state, &mut |url| {
                            verify_romm(
                                url,
                                &token,
                                &request.index.trusted_roots,
                                resolver,
                                transport,
                            )
                        })
                    && let Ok(fresh) = validate_with_local_fallback(
                        health.endpoints,
                        settings,
                        &token,
                        &request.index.trusted_roots,
                        resolver,
                        transport,
                    )
                {
                    health.reset();
                    result = fetch(&fresh);
                }
                let answer = result.map_err(|refusal| {
                    let state = RommConnectivity::from_artwork_refusal(&refusal);
                    if let Some(state) = state.filter(|state| {
                        state.is_unreachable()
                            || state.is_recoverable_by_waiting()
                            || *state == RommConnectivity::AuthenticationFailed
                    }) {
                        health.record(state);
                    }
                    ResolveFailure {
                        message: match state {
                            Some(state) => state.plain_message().to_string(),
                            None => refusal.detail(),
                        },
                        connectivity: state,
                    }
                })?;
                timings.network = transport.elapsed();
                if transport.contacted() {
                    health.record(RommConnectivity::Reachable);
                }
                timings.provider_processing = start.elapsed().saturating_sub(timings.network);
                answer
            };
            // Core already writes bounded PNGs. Decode/resize the grid-sized copy
            // here, never upload or retain the provider's full-size source.
            let image = thumbnail::decode(&thumbnail.path, false, &mut timings)?;
            Pixels { image, timings }
        }
    };
    pixels.timings.metadata = metadata_time;
    Ok(Some(pixels))
}

struct TimedTransport<T = archivefs_core::identity_source::romm::client::UreqTransport> {
    inner: T,
    time: Mutex<Duration>,
    calls: std::sync::atomic::AtomicUsize,
}
impl Default for TimedTransport {
    fn default() -> Self {
        Self::new(archivefs_core::identity_source::romm::client::UreqTransport::default())
    }
}
impl<T> TimedTransport<T> {
    fn new(inner: T) -> Self {
        Self {
            inner,
            time: Mutex::new(Duration::ZERO),
            calls: std::sync::atomic::AtomicUsize::new(0),
        }
    }
    fn reset(&self) {
        self.calls.store(0, Ordering::Relaxed);
        if let Ok(mut time) = self.time.lock() {
            *time = Duration::ZERO;
        }
    }
    /// The provider was actually contacted (a cached or locally-mapped picture
    /// proves nothing about the server).
    fn contacted(&self) -> bool {
        self.calls.load(Ordering::Relaxed) > 0
    }
    fn elapsed(&self) -> Duration {
        self.time.lock().map(|time| *time).unwrap_or_default()
    }
}
impl<T: archivefs_core::identity_source::romm::client::RommTransport>
    archivefs_core::identity_source::romm::client::RommTransport for TimedTransport<T>
{
    fn get(
        &self,
        url: &str,
        authorization: Option<&str>,
        max_bytes: usize,
        timeout: Duration,
    ) -> Result<
        archivefs_core::identity_source::romm::client::RommHttpResponse,
        archivefs_core::identity_source::romm::client::RommRequestError,
    > {
        self.calls.fetch_add(1, Ordering::Relaxed);
        let start = Instant::now();
        let result = self.inner.get(url, authorization, max_bytes, timeout);
        if let Ok(mut time) = self.time.lock() {
            *time += start.elapsed();
        }
        result
    }
}

/// What a picture worker does with a resolved request.
enum Next {
    Reply(Result<Pixels, ResolveFailure>),
    /// Not in any local cache: ask the remote lane.
    Promote,
}

fn after_resolve(request: &Request, result: Result<Option<Pixels>, ResolveFailure>) -> Next {
    match result {
        Ok(Some(pixels)) => Next::Reply(Ok(pixels)),
        Ok(None) if request.key.local_only => {
            Next::Reply(Err(ResolveFailure::not_cached_locally()))
        }
        Ok(None) => Next::Promote,
        Err(error) => Next::Reply(Err(error)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gui_v2_local_cache_probe_defers_remote_work_to_the_network_lane() {
        let directory = tempfile::tempdir().unwrap();
        let record = serde_json::from_value(serde_json::json!({
            "provider": "romm", "server_id": "fixture", "provider_game_id": "game", "provider_path": "/game",
            "regions": [], "hashes": [], "metadata_provider_ids": [], "related_files": [], "sibling_game_ids": [],
            "imported_at_unix_seconds": 0, "verification": "strong_external", "conflicts": [], "evidence": [],
            "artwork": { "reference": "/cover.png", "small_reference": "/cover.png" }
        })).unwrap();
        let mut index = MediaIndex {
            identity_root: directory.path().to_path_buf(),
            server: "fixture".into(),
            ..MediaIndex::default()
        };
        index.covers.insert(
            1,
            Source::Remote {
                record: Arc::new(record),
                kind: Kind::Cover,
            },
        );
        let mut request = Request {
            key: Key {
                game: 1,
                kind: Kind::Cover,
                generation: 1,
                local_only: false,
            },
            index: Arc::new(index),
            remote: false,
            cancel: Arc::new(AtomicBool::new(false)),
            cache: None,
        };
        let transport = TimedTransport::default();
        assert!(matches!(resolve(&request, &transport, &health()), Ok(None)));
        assert_eq!(transport.elapsed(), Duration::ZERO);
        request.remote = true;
        assert!(resolve(&request, &transport, &health()).is_err()); // disabled provider, never a request
        assert_eq!(transport.elapsed(), Duration::ZERO);
    }

    #[test]
    fn a_failed_picture_is_requested_again_after_the_retry_delay_not_never() {
        let context = egui::Context::default();
        let mut artwork = Artwork::start(context);
        let mut index = MediaIndex::default();
        index.covers.insert(
            1,
            Source::Local(std::path::PathBuf::from("/definitely/not/here.png")),
        );
        artwork.index = Some(Arc::new(index));
        artwork.paused = false;
        let key = artwork.key(1, Kind::Cover);
        artwork
            .pictures
            .insert(key, Picture::Failed("provider unreachable".into()));
        artwork.failed_at.insert(key, Instant::now());
        // Fresh failure: not re-requested yet.
        artwork.request(1, Kind::Cover);
        assert!(matches!(
            artwork.pictures.get(&key),
            Some(Picture::Failed(_))
        ));
        // Old failure: forgotten and queued again.
        artwork.failed_at.insert(
            key,
            Instant::now() - artwork.failure_retry - Duration::from_secs(1),
        );
        artwork.request(1, Kind::Cover);
        assert!(matches!(artwork.pictures.get(&key), Some(Picture::Loading)));
        assert_eq!(artwork.active(), 1);
    }

    fn write_png(path: &std::path::Path) {
        image::RgbaImage::from_pixel(8, 8, image::Rgba([200, 30, 30, 255]))
            .save(path)
            .unwrap();
    }

    fn wait_for(artwork: &mut Artwork, context: &egui::Context, key: Key) -> bool {
        for _ in 0..400 {
            artwork.begin_frame(context);
            if matches!(artwork.pictures.get(&key), Some(Picture::Ready { .. })) {
                return true;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        false
    }

    #[test]
    fn a_resolved_local_cover_reaches_the_gui_as_a_ready_texture() {
        let directory = tempfile::tempdir().unwrap();
        let cover = directory.path().join("cover.png");
        write_png(&cover);
        let context = egui::Context::default();
        let mut artwork =
            Artwork::with_cache(context.clone(), Some(directory.path().join("cache")));
        let mut index = MediaIndex::default();
        index.covers.insert(7, Source::Local(cover));
        artwork.index = Some(Arc::new(index));
        let key = artwork.request(7, Kind::Cover);
        assert!(matches!(artwork.pictures.get(&key), Some(Picture::Loading)));
        assert!(
            wait_for(&mut artwork, &context, key),
            "cover never became ready"
        );
        // A game with no resolved source is Missing, not a wrong picture.
        let other = artwork.request(8, Kind::Cover);
        assert!(matches!(
            artwork.pictures.get(&other),
            Some(Picture::Missing)
        ));
    }

    #[test]
    fn a_historical_no_cover_recovers_when_a_refreshed_index_has_the_cover() {
        let directory = tempfile::tempdir().unwrap();
        let cover = directory.path().join("cover.png");
        write_png(&cover);
        let context = egui::Context::default();
        let mut artwork =
            Artwork::with_cache(context.clone(), Some(directory.path().join("cache")));
        artwork.index = Some(Arc::new(MediaIndex::default()));
        let first = artwork.request(3, Kind::Cover);
        assert!(matches!(
            artwork.pictures.get(&first),
            Some(Picture::Missing)
        ));
        // What `reload` does when providers/assets become available: a new
        // generation, dropped pictures, and the new index.
        artwork.generation += 1;
        artwork.pictures.clear();
        let mut refreshed = MediaIndex::default();
        refreshed.covers.insert(3, Source::Local(cover));
        artwork.index = Some(Arc::new(refreshed));
        let second = artwork.request(3, Kind::Cover);
        assert_ne!(first.generation, second.generation);
        assert!(
            wait_for(&mut artwork, &context, second),
            "recovered cover never became ready"
        );
    }

    #[test]
    fn a_cover_on_screen_goes_once_it_is_known_to_be_shared() {
        let directory = tempfile::tempdir().unwrap();
        let cover = directory.path().join("cover.png");
        write_png(&cover);
        let context = egui::Context::default();
        let mut artwork =
            Artwork::with_cache(context.clone(), Some(directory.path().join("cache")));
        let mut index = MediaIndex::default();
        for game in [3, 4] {
            (index.covers).insert(game, Source::Local(cover.clone()));
            index.by_name.insert(game);
        }
        artwork.index = Some(Arc::new(index));
        for game in [3, 4] {
            let key = artwork.request(game, Kind::Cover);
            assert!(wait_for(&mut artwork, &context, key));
        }
        let mut late = crate::gui_v2::media_sources::Late::default();
        late.set_aside.insert(3, cover);
        assert!(artwork.index.as_ref().unwrap().late.set(late).is_ok());
        artwork.begin_frame(&context);
        let [gone, stays] = [3, 4].map(|game| artwork.request(game, Kind::Cover));
        assert!(matches!(
            artwork.pictures.get(&gone),
            Some(Picture::Missing)
        ));
        assert!(matches!(
            artwork.pictures.get(&stays),
            Some(Picture::Ready { .. })
        ));
    }

    #[test]
    fn a_retry_that_fails_again_waits_a_full_delay_and_a_later_success_replaces_failure() {
        let directory = tempfile::tempdir().unwrap();
        let cover = directory.path().join("late.png");
        let context = egui::Context::default();
        let mut artwork =
            Artwork::with_cache(context.clone(), Some(directory.path().join("cache")));
        let mut index = MediaIndex::default();
        index.covers.insert(5, Source::Local(cover.clone()));
        artwork.index = Some(Arc::new(index));
        let key = artwork.key(5, Kind::Cover);
        artwork
            .pictures
            .insert(key, Picture::Failed("earlier".into()));
        let old = Instant::now() - artwork.failure_retry - Duration::from_secs(1);
        artwork.failed_at.insert(key, old);
        // Retry #1: the file is still absent, so it fails again...
        artwork.request(5, Kind::Cover);
        for _ in 0..400 {
            artwork.begin_frame(&context);
            if matches!(artwork.pictures.get(&key), Some(Picture::Failed(_))) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(
            artwork.pictures.get(&key),
            Some(Picture::Failed(_))
        ));
        // ...and is stamped anew, so repeated requests do not busy-loop.
        assert!(artwork.failed_at[&key] > old);
        artwork.request(5, Kind::Cover);
        artwork.request(5, Kind::Cover);
        assert_eq!(artwork.active(), 0);
        assert!(matches!(
            artwork.pictures.get(&key),
            Some(Picture::Failed(_))
        ));
        // The cover appears later; once the delay passes the retry succeeds and
        // replaces the failed state.
        write_png(&cover);
        artwork.failed_at.insert(
            key,
            Instant::now() - artwork.failure_retry - Duration::from_secs(1),
        );
        artwork.request(5, Kind::Cover);
        assert!(wait_for(&mut artwork, &context, key));
        assert!(!artwork.failed_at.contains_key(&key));
    }

    // ---- RomM connectivity: deterministic, no DNS, no sockets ----

    use archivefs_core::identity_source::{
        net_policy::HostResolver,
        romm::client::{RommHttpResponse, RommRequestError, RommTransport},
        settings::ProviderSettings,
    };
    use std::net::{IpAddr, Ipv4Addr};
    use std::sync::atomic::AtomicUsize;

    struct FakeResolver {
        answer: Result<Vec<IpAddr>, String>,
        calls: AtomicUsize,
    }
    impl FakeResolver {
        fn resolving() -> Self {
            Self {
                answer: Ok(vec![IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50))]),
                calls: AtomicUsize::new(0),
            }
        }
        fn failing() -> Self {
            Self {
                answer: Err("failed to lookup address information".into()),
                calls: AtomicUsize::new(0),
            }
        }
        fn calls(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
    }
    impl HostResolver for FakeResolver {
        fn resolve(&self, _host: &str, _port: u16) -> Result<Vec<IpAddr>, String> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            self.answer.clone()
        }
    }

    struct FakeServer {
        script: Mutex<Vec<Result<RommHttpResponse, RommRequestError>>>,
        calls: AtomicUsize,
    }
    impl FakeServer {
        fn new(script: Vec<Result<RommHttpResponse, RommRequestError>>) -> Self {
            Self {
                script: Mutex::new(script),
                calls: AtomicUsize::new(0),
            }
        }
        fn serving_png() -> Self {
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 200, 30, 255]))
                .write_to(&mut bytes, image::ImageFormat::Png)
                .unwrap();
            let body = bytes.into_inner();
            Self::new(
                (0..8)
                    .map(|_| {
                        Ok(RommHttpResponse {
                            status: 200,
                            body: body.clone(),
                            location: None,
                        })
                    })
                    .collect(),
            )
        }
        fn failing(error: RommRequestError) -> Self {
            Self::new((0..8).map(|_| Err(error.clone())).collect())
        }
        fn calls(&self) -> usize {
            self.calls.load(Ordering::Relaxed)
        }
    }
    impl RommTransport for FakeServer {
        fn get(
            &self,
            _url: &str,
            _authorization: Option<&str>,
            _max_bytes: usize,
            _timeout: Duration,
        ) -> Result<RommHttpResponse, RommRequestError> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            let mut script = self.script.lock().unwrap();
            if script.is_empty() {
                return Err(RommRequestError::Timeout);
            }
            script.remove(0)
        }
    }

    /// A remote-cover request against a configured (or not) RomM endpoint.
    fn remote_request(directory: &std::path::Path, url: &str, enabled: bool) -> Request {
        use std::os::unix::fs::PermissionsExt;
        let token = directory.join("token");
        std::fs::write(&token, "rk_test_abcdef0123456789\n").unwrap();
        std::fs::set_permissions(&token, std::fs::Permissions::from_mode(0o600)).unwrap();
        let record = serde_json::from_value(serde_json::json!({
            "provider": "romm", "server_id": "fixture", "provider_game_id": "game", "provider_path": "/game",
            "regions": [], "hashes": [], "metadata_provider_ids": [], "related_files": [], "sibling_game_ids": [],
            "imported_at_unix_seconds": 0, "verification": "strong_external", "conflicts": [], "evidence": [],
            "artwork": { "reference": "/cover.png", "small_reference": "/cover.png" }
        })).unwrap();
        let mut settings = ProviderSettings::default();
        settings.source.enabled = enabled;
        settings.source.url = url.into();
        settings.source.token_path = Some(token);
        let mut index = MediaIndex {
            identity_root: directory.join("identity"),
            server: url.trim_end_matches('/').to_string(),
            settings,
            ..MediaIndex::default()
        };
        index.covers.insert(
            1,
            Source::Remote {
                record: Arc::new(record),
                kind: Kind::Cover,
            },
        );
        Request {
            key: Key {
                game: 1,
                kind: Kind::Cover,
                generation: 1,
                local_only: false,
            },
            index: Arc::new(index),
            remote: true,
            cancel: Arc::new(AtomicBool::new(false)),
            cache: Some(directory.join("thumbs")),
        }
    }
    fn health() -> ProviderHealth {
        ProviderHealth::new(Duration::from_secs(60))
    }
    fn state_of(result: &Result<Option<Pixels>, ResolveFailure>) -> Option<RommConnectivity> {
        result
            .as_ref()
            .err()
            .and_then(|failure| failure.connectivity)
    }

    #[test]
    fn any_configured_endpoint_form_works_and_none_names_a_machine() {
        // Host name, IP + port, and HTTPS: whatever the person configured is
        // used as-is; the resolver is injected, so no real DNS is involved.
        for url in [
            "http://romm.local:8080",
            "http://192.168.1.50:8080",
            "https://romm.example.com",
            "http://my-nas",
        ] {
            let directory = tempfile::tempdir().unwrap();
            let request = remote_request(directory.path(), url, true);
            let transport = TimedTransport::new(FakeServer::serving_png());
            let resolver = FakeResolver::resolving();
            let health = health();
            let result = resolve_with(&request, &transport, &resolver, &health);
            assert!(
                matches!(result, Ok(Some(_))),
                "{url}: {:?}",
                state_of(&result)
            );
            assert_eq!(resolver.calls(), 1, "{url}");
            assert_eq!(health.snapshot().unwrap().0, RommConnectivity::Reachable);
        }
    }

    #[test]
    fn a_base_path_is_refused_by_the_endpoint_policy_not_called_a_dns_failure() {
        let directory = tempfile::tempdir().unwrap();
        let request = remote_request(directory.path(), "http://192.168.1.50:8080/romm", true);
        let transport = TimedTransport::new(FakeServer::serving_png());
        let result = resolve_with(&request, &transport, &FakeResolver::resolving(), &health());
        assert_eq!(state_of(&result), Some(RommConnectivity::EndpointRefused));
        assert_eq!(transport.inner.calls(), 0);
    }

    #[test]
    fn no_romm_configuration_is_not_configured_and_makes_no_request() {
        let directory = tempfile::tempdir().unwrap();
        let request = remote_request(directory.path(), "", true);
        let transport = TimedTransport::new(FakeServer::serving_png());
        let resolver = FakeResolver::resolving();
        let result = resolve_with(&request, &transport, &resolver, &health());
        assert_eq!(state_of(&result), Some(RommConnectivity::NotConfigured));
        assert_eq!((resolver.calls(), transport.inner.calls()), (0, 0));
        let request = remote_request(directory.path(), "http://192.168.1.50:8080", false);
        let result = resolve_with(&request, &transport, &resolver, &health());
        assert_eq!(state_of(&result), Some(RommConnectivity::Disabled));
        assert_eq!((resolver.calls(), transport.inner.calls()), (0, 0));
    }

    #[test]
    fn a_dns_failure_is_reported_once_and_then_fails_fast_without_more_lookups() {
        let directory = tempfile::tempdir().unwrap();
        let request = remote_request(directory.path(), "http://romm.example.invalid:8080", true);
        let transport = TimedTransport::new(FakeServer::serving_png());
        let resolver = FakeResolver::failing();
        let health = health();
        let first = resolve_with(&request, &transport, &resolver, &health);
        assert_eq!(state_of(&first), Some(RommConnectivity::DnsFailure));
        assert_eq!(resolver.calls(), 1);
        // Many more covers ask: no request storm, no lookups, same honest state.
        for _ in 0..50 {
            let again = resolve_with(&request, &transport, &resolver, &health);
            assert_eq!(state_of(&again), Some(RommConnectivity::DnsFailure));
        }
        assert_eq!(resolver.calls(), 1);
        assert_eq!(transport.inner.calls(), 0);
    }

    /// A local engine whose RomM is published on host port 8080.
    struct PublishedRomm;
    impl archivefs_core::identity_source::romm::local_discovery::DockerCli for PublishedRomm {
        fn run(
            &self,
            args: &[&str],
        ) -> Result<String, archivefs_core::identity_source::romm::local_discovery::DockerFailure>
        {
            Ok(match args[0] {
                "context" => "unix:///var/run/docker.sock".into(),
                "ps" => "abc123".into(),
                _ => serde_json::json!([{
                    "Name": "/romm", "State": {"Running": true},
                    "Config": {"Image": "rommapp/romm:5", "Labels": {}, "Env": []},
                    "HostConfig": {"NetworkMode": "bridge"},
                    "NetworkSettings": {"Ports": {"8080/tcp": [{"HostIp": "0.0.0.0", "HostPort": "8080"}]}}
                }])
                .to_string(),
            })
        }
    }

    #[test]
    fn a_cover_is_fetched_through_a_verified_local_romm_when_the_configured_host_does_not_resolve()
    {
        use archivefs_core::identity_source::romm::local_discovery::EndpointSession;
        let directory = tempfile::tempdir().unwrap();
        let request = remote_request(directory.path(), "http://romm.saltbox:8080", true);
        let session: &'static EndpointSession = Box::leak(Box::new(EndpointSession::new(
            Box::new(PublishedRomm),
            None,
        )));
        let mut health = health();
        health.endpoints = Some(session);
        let server = FakeServer::serving_png();
        server.script.lock().unwrap().insert(
            0,
            Ok(RommHttpResponse {
                status: 200,
                body: br#"{"SYSTEM":{"VERSION":"5.3.1"}}"#.to_vec(),
                location: None,
            }),
        );
        let transport = TimedTransport::new(server);
        // names do not resolve (like romm.saltbox); address literals do
        struct NamesFail;
        impl HostResolver for NamesFail {
            fn resolve(&self, host: &str, _port: u16) -> Result<Vec<IpAddr>, String> {
                host.parse::<IpAddr>()
                    .map(|address| vec![address])
                    .map_err(|_| "failed to lookup address information".to_string())
            }
        }
        let result = resolve_with(&request, &transport, &NamesFail, &health);
        assert!(matches!(result, Ok(Some(_))), "{:?}", state_of(&result));
        // the saved endpoint is untouched; only the session knows the fallback
        assert_eq!(
            request.index.settings.source.url,
            "http://romm.saltbox:8080"
        );
        assert_eq!(
            session
                .effective("http://romm.saltbox:8080")
                .effective_endpoint,
            "http://127.0.0.1:8080"
        );
    }

    /// A local engine whose only RomM container is on a bridge network and has
    /// no published port. The address can be changed between calls.
    struct BridgeRomm(Mutex<String>, AtomicUsize);
    struct SharedBridge(std::sync::Arc<BridgeRomm>);
    impl archivefs_core::identity_source::romm::local_discovery::DockerCli for SharedBridge {
        fn run(
            &self,
            args: &[&str],
        ) -> Result<String, archivefs_core::identity_source::romm::local_discovery::DockerFailure>
        {
            self.0.1.fetch_add(1, Ordering::Relaxed);
            Ok(match args[0] {
                "context" => "unix:///var/run/docker.sock".into(),
                "ps" => "abc123".into(),
                "network" => "bridge".into(),
                _ => serde_json::json!([{
                    "Name": "/romm", "State": {"Running": true},
                    "Config": {"Image": "rommapp/romm:5", "Labels": {}, "Env": []},
                    "HostConfig": {"NetworkMode": "saltbox"},
                    "NetworkSettings": {
                        "Ports": {"8080/tcp": null},
                        "Networks": {"saltbox": {"IPAddress": self.0 .0.lock().unwrap().clone(), "NetworkID": "8a87"}}
                    }
                }])
                .to_string(),
            })
        }
    }

    struct NamesFail;
    impl HostResolver for NamesFail {
        fn resolve(&self, host: &str, _port: u16) -> Result<Vec<IpAddr>, String> {
            host.parse::<IpAddr>()
                .map(|address| vec![address])
                .map_err(|_| "failed to lookup address information".to_string())
        }
    }

    fn heartbeat_ok() -> Result<RommHttpResponse, RommRequestError> {
        Ok(RommHttpResponse {
            status: 200,
            body: br#"{"SYSTEM":{"VERSION":"5.3.1"}}"#.to_vec(),
            location: None,
        })
    }

    #[test]
    fn a_cover_is_fetched_through_the_verified_local_bridge_when_nothing_is_published() {
        use archivefs_core::identity_source::romm::local_discovery::{
            EndpointSession, EndpointSource,
        };
        let directory = tempfile::tempdir().unwrap();
        let request = remote_request(directory.path(), "http://romm.saltbox:8080", true);
        let docker = std::sync::Arc::new(BridgeRomm(
            Mutex::new("172.19.0.24".into()),
            AtomicUsize::new(0),
        ));
        let session: &'static EndpointSession = Box::leak(Box::new(EndpointSession::new(
            Box::new(SharedBridge(docker)),
            None,
        )));
        let mut health = health();
        health.endpoints = Some(session);
        let server = FakeServer::serving_png();
        server.script.lock().unwrap().insert(0, heartbeat_ok());
        let transport = TimedTransport::new(server);
        let result = resolve_with(&request, &transport, &NamesFail, &health);
        assert!(matches!(result, Ok(Some(_))), "{:?}", state_of(&result));
        let effective = session.effective("http://romm.saltbox:8080");
        assert_eq!(effective.endpoint_source, EndpointSource::LocalDockerBridge);
        assert_eq!(effective.effective_endpoint, "http://172.19.0.24:8080");
        // the saved endpoint is untouched and the cache still names the configured server
        assert_eq!(
            request.index.settings.source.url,
            "http://romm.saltbox:8080"
        );
    }

    #[test]
    fn a_stale_bridge_address_is_rediscovered_once_and_this_cover_is_retried_once() {
        use archivefs_core::identity_source::romm::local_discovery::{
            EndpointSession, EndpointSource, Verification,
        };
        let directory = tempfile::tempdir().unwrap();
        let configured = "http://romm.saltbox:8080";
        let request = remote_request(directory.path(), configured, true);
        let docker = std::sync::Arc::new(BridgeRomm(
            Mutex::new("172.19.0.24".into()),
            AtomicUsize::new(0),
        ));
        let session: &'static EndpointSession = Box::leak(Box::new(EndpointSession::new(
            Box::new(SharedBridge(docker.clone())),
            None,
        )));
        // the session already holds the old bridge address ...
        session.recover(configured, RommConnectivity::DnsFailure, &mut |_| {
            Verification::Romm
        });
        assert_eq!(
            session.effective(configured).endpoint_source,
            EndpointSource::LocalDockerBridge
        );
        // ... then the container is recreated with a new one
        *docker.0.lock().unwrap() = "172.19.0.31".into();
        let mut health = health();
        health.endpoints = Some(session);
        let server = FakeServer::serving_png();
        {
            let mut script = server.script.lock().unwrap();
            script.insert(
                0,
                Err(RommRequestError::Transport {
                    detail: "an I/O error occurred (connection refused)".into(),
                }),
            );
            script.insert(1, heartbeat_ok());
        }
        let transport = TimedTransport::new(server);
        let result = resolve_with(&request, &transport, &NamesFail, &health);
        assert!(matches!(result, Ok(Some(_))), "{:?}", state_of(&result));
        assert_eq!(
            session.effective(configured).effective_endpoint,
            "http://172.19.0.31:8080"
        );
        // stale attempt, one heartbeat to verify the new address, one retry: three requests
        assert_eq!(transport.inner.calls(), 3);
    }

    #[test]
    fn an_authentication_failure_through_the_bridge_is_reported_and_never_rediscovered() {
        use archivefs_core::identity_source::romm::local_discovery::{
            EndpointSession, Verification,
        };
        let directory = tempfile::tempdir().unwrap();
        let configured = "http://romm.saltbox:8080";
        let request = remote_request(directory.path(), configured, true);
        let docker = std::sync::Arc::new(BridgeRomm(
            Mutex::new("172.19.0.24".into()),
            AtomicUsize::new(0),
        ));
        let session: &'static EndpointSession = Box::leak(Box::new(EndpointSession::new(
            Box::new(SharedBridge(docker.clone())),
            None,
        )));
        session.recover(configured, RommConnectivity::DnsFailure, &mut |_| {
            Verification::Romm
        });
        *docker.0.lock().unwrap() = "172.19.0.31".into();
        let mut health = health();
        health.endpoints = Some(session);
        let transport = TimedTransport::new(FakeServer::failing(RommRequestError::Unauthorised {
            status: 401,
        }));
        let docker_calls = docker.1.load(Ordering::Relaxed);
        let result = resolve_with(&request, &transport, &NamesFail, &health);
        assert_eq!(
            state_of(&result),
            Some(RommConnectivity::AuthenticationFailed)
        );
        assert_eq!(
            docker.1.load(Ordering::Relaxed),
            docker_calls,
            "Docker was not asked again after an authentication failure"
        );
        assert_eq!(
            session.effective(configured).effective_endpoint,
            "http://172.19.0.24:8080",
            "the endpoint was not rediscovered"
        );
    }

    /// Real, read-only-on-the-user's-data probe of the production path:
    /// the configured host fails, local Docker is discovered, RomM is verified,
    /// and exactly one cover is fetched through the shipped resolver into a
    /// scratch directory that is deleted afterwards.
    /// `EMUWIZ_PROBE_COVER_RECORD=<json file with one identity record>
    ///  cargo test -p archivefs-gui --lib -- --ignored real_bridge_artwork_probe --nocapture`
    #[test]
    #[ignore = "talks to the real local Docker engine and the real RomM"]
    fn real_bridge_artwork_probe() {
        use archivefs_core::identity_source::{
            model::IdentityProvider,
            net_policy::SystemResolver,
            romm::local_discovery::{shared_session, verify_romm},
            settings::{SettingsLocation, default_identity_root, load_token_file},
        };
        let record_path = std::env::var("EMUWIZ_PROBE_COVER_RECORD").expect("record file");
        let record: archivefs_core::identity_source::model::ExternalIdentityRecord =
            serde_json::from_slice(&std::fs::read(record_path).unwrap()).unwrap();
        let real_root = default_identity_root().unwrap();
        let settings = SettingsLocation::new(&real_root, IdentityProvider::Romm)
            .load()
            .unwrap();
        let configured = settings.source.url.trim().to_string();
        let token = load_token_file(settings.source.token_path.as_deref()).unwrap();
        let scratch = tempfile::tempdir().unwrap();
        let mut index = MediaIndex {
            identity_root: scratch.path().join("identity"),
            server: configured.trim_end_matches('/').to_string(),
            settings,
            ..MediaIndex::default()
        };
        index.covers.insert(
            1,
            Source::Remote {
                record: Arc::new(record),
                kind: Kind::Cover,
            },
        );
        let request = Request {
            key: Key {
                game: 1,
                kind: Kind::Cover,
                generation: 1,
                local_only: false,
            },
            index: Arc::new(index),
            remote: true,
            cancel: Arc::new(AtomicBool::new(false)),
            cache: Some(scratch.path().join("thumbs")),
        };
        let health = ProviderHealth::new(Duration::from_secs(60)).with_local_discovery();
        let transport = TimedTransport::default();
        let started = Instant::now();
        let result = resolve_with(&request, &transport, &SystemResolver, &health);
        let total = started.elapsed();
        let pixels = match result {
            Ok(Some(pixels)) => pixels,
            other => panic!("artwork request failed: {:?}", state_of(&other)),
        };
        let effective = shared_session().effective(&configured);
        println!("configured          = {configured}");
        println!("effective source    = {:?}", effective.endpoint_source);
        println!(
            "effective endpoint  = {} (session only)",
            effective.effective_endpoint
        );
        println!(
            "image               = {}x{} px decoded",
            pixels.image.size[0], pixels.image.size[1]
        );
        println!(
            "artwork request     = network {:?}, total incl. configured-fail + Docker discovery + RomM verify {:?}",
            pixels.timings.network, total
        );
        // heartbeat latency through the same effective endpoint
        let beat = Instant::now();
        let verdict = verify_romm(
            &effective.effective_endpoint,
            &token,
            &[],
            &SystemResolver,
            &archivefs_core::identity_source::romm::client::UreqTransport::new(),
        );
        println!("heartbeat           = {verdict:?} in {:?}", beat.elapsed());
        assert!(effective.endpoint_source.is_fallback());
        assert_eq!(request.index.settings.source.url, configured);
        drop(scratch);
    }

    /// Read-only count of how many library covers come from RomM and how many of
    /// those are already in the artwork cache (the index file is read, never
    /// opened through the cache, so nothing is touched):
    /// `cargo test -p archivefs-gui --lib -- --ignored real_artwork_availability --nocapture`.
    #[test]
    #[ignore = "reads the real library database and artwork index read-only"]
    fn real_artwork_availability() {
        use archivefs_core::identity_source::artwork::{ArtworkCache, ArtworkRequest};
        let database = archivefs_core::default_database_path().unwrap();
        let library = super::super::backend::load_library(&database).unwrap();
        let index = super::super::media_sources::MediaIndex::discover(&library);
        let (cached_keys, cached_game_ids): (HashSet<String>, HashSet<String>) = {
            let path = archivefs_core::identity_source::settings::default_identity_root()
                .unwrap()
                .join("romm")
                .join("artwork")
                .join("index.json");
            let value: serde_json::Value =
                serde_json::from_slice(&std::fs::read(path).unwrap_or_default())
                    .unwrap_or_default();
            let entries = value["entries"].as_array().cloned().unwrap_or_default();
            (
                entries
                    .iter()
                    .filter_map(|entry| entry["key"].as_str().map(str::to_string))
                    .collect(),
                entries
                    .iter()
                    .filter_map(|entry| entry["provider_game_id"].as_str().map(str::to_string))
                    .collect(),
            )
        };
        let mut remote_with_any_entry = 0usize;
        let (mut local, mut remote, mut remote_cached) = (0usize, 0usize, 0usize);
        for source in index.covers.values() {
            match source {
                Source::Local(_) => local += 1,
                Source::Remote { record, .. } => {
                    remote += 1;
                    let request = ArtworkRequest::from_record(record);
                    let exact = cached_keys
                        .contains(&ArtworkCache::key_for(&index.server, &request))
                        || cached_keys.contains(&ArtworkCache::key_for(
                            &index.server,
                            &request.without_large(),
                        ));
                    if exact {
                        remote_cached += 1;
                    }
                    if cached_game_ids.contains(request.provider_game_id) {
                        remote_with_any_entry += 1;
                    }
                }
            }
        }
        println!("covers total          = {}", index.covers.len());
        println!("covers already local  = {local} (mapped files)");
        println!("covers from RomM      = {remote}");
        println!("  already cached      = {remote_cached}");
        println!("  not cached          = {}", remote - remote_cached);
        println!(
            "  cache entries (any identity) = {} total, {remote_with_any_entry} for these games",
            cached_game_ids.len()
        );
    }

    #[test]
    fn without_a_local_romm_the_dns_failure_is_still_reported_honestly() {
        use archivefs_core::identity_source::romm::local_discovery::{
            DockerCli, DockerFailure, EndpointSession,
        };
        struct NoDocker;
        impl DockerCli for NoDocker {
            fn run(&self, _: &[&str]) -> Result<String, DockerFailure> {
                Err(DockerFailure::NotInstalled)
            }
        }
        let directory = tempfile::tempdir().unwrap();
        let request = remote_request(directory.path(), "http://romm.saltbox:8080", true);
        let session: &'static EndpointSession =
            Box::leak(Box::new(EndpointSession::new(Box::new(NoDocker), None)));
        let mut health = health();
        health.endpoints = Some(session);
        let transport = TimedTransport::new(FakeServer::serving_png());
        let result = resolve_with(&request, &transport, &FakeResolver::failing(), &health);
        assert_eq!(state_of(&result), Some(RommConnectivity::DnsFailure));
    }

    #[test]
    fn refused_timeout_http_and_auth_failures_are_told_apart() {
        for (error, expected) in [
            (
                RommRequestError::Transport {
                    detail: "an I/O error occurred (connection refused)".into(),
                },
                RommConnectivity::ConnectionRefused,
            ),
            (RommRequestError::Timeout, RommConnectivity::Timeout),
            (
                RommRequestError::HttpStatus { status: 503 },
                RommConnectivity::HttpError(503),
            ),
            (
                RommRequestError::Unauthorised { status: 401 },
                RommConnectivity::AuthenticationFailed,
            ),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let request = remote_request(directory.path(), "http://192.168.1.50:8080", true);
            let transport = TimedTransport::new(FakeServer::failing(error));
            let result = resolve_with(&request, &transport, &FakeResolver::resolving(), &health());
            assert_eq!(state_of(&result), Some(expected));
            assert!(transport.inner.calls() >= 1);
        }
    }

    #[test]
    fn a_cached_cover_is_shown_while_romm_is_offline_and_touches_no_network() {
        let directory = tempfile::tempdir().unwrap();
        let request = remote_request(directory.path(), "http://192.168.1.50:8080", true);
        // Online once: the picture is fetched and cached.
        let online = TimedTransport::new(FakeServer::serving_png());
        let first = resolve_with(&request, &online, &FakeResolver::resolving(), &health());
        assert!(matches!(first, Ok(Some(_))));
        // Now RomM is unreachable, DNS is broken and the provider is marked bad.
        let offline = TimedTransport::new(FakeServer::failing(RommRequestError::Timeout));
        let resolver = FakeResolver::failing();
        let health = health();
        health.record(RommConnectivity::DnsFailure);
        let second = resolve_with(&request, &offline, &resolver, &health);
        match second {
            Ok(Some(pixels)) => assert!(pixels.timings.cache_hit),
            other => panic!("cached cover must still show: {:?}", state_of(&other)),
        }
        assert_eq!((resolver.calls(), offline.inner.calls()), (0, 0));
    }

    /// A cover in the mapped RomM folder is on this computer: it is shown with
    /// RomM switched off, its token gone or the server down, without a request
    /// and without touching the folder.
    #[test]
    fn a_cover_in_the_mapped_romm_folder_is_shown_while_romm_is_off_or_down() {
        use archivefs_core::identity_source::romm::media_mapping::RommMediaMapping;
        for (enabled, token_kept, down) in [
            (false, true, false),
            (true, false, false),
            (true, true, true),
        ] {
            let directory = tempfile::tempdir().unwrap();
            let media = directory.path().join("media");
            std::fs::create_dir(&media).unwrap();
            let cover = media.join("cover.png");
            image::RgbaImage::from_pixel(8, 8, image::Rgba([10, 200, 30, 255]))
                .save(&cover)
                .unwrap();
            let before = std::fs::read(&cover).unwrap();
            let mut request = remote_request(directory.path(), "http://192.168.1.50:8080", enabled);
            Arc::get_mut(&mut request.index)
                .unwrap()
                .settings
                .source
                .media_mapping = Some(RommMediaMapping {
                provider_prefix: "/".into(),
                local_root: media.clone(),
            });
            if !token_kept {
                std::fs::remove_file(directory.path().join("token")).unwrap();
            }
            let health = health();
            if down {
                health.record(RommConnectivity::DnsFailure);
            }
            let transport = TimedTransport::new(FakeServer::failing(RommRequestError::Timeout));
            let resolver = FakeResolver::failing();
            let shown = resolve_with(&request, &transport, &resolver, &health);
            assert!(
                matches!(shown, Ok(Some(_))),
                "{enabled} {token_kept} {down}: {:?}",
                state_of(&shown)
            );
            assert_eq!((resolver.calls(), transport.inner.calls()), (0, 0));
            assert_eq!(std::fs::read(&cover).unwrap(), before);
            assert_eq!(std::fs::read_dir(&media).unwrap().count(), 1);
            // Not in the folder and never fetched: still the honest failure.
            std::fs::remove_file(&cover).unwrap();
            std::fs::remove_dir_all(directory.path().join("identity")).unwrap();
            let gone = resolve_with(&request, &transport, &resolver, &health);
            assert!(gone.is_err(), "{enabled} {token_kept} {down}");
        }
    }

    #[test]
    fn an_uncached_known_cover_while_offline_is_unavailable_not_missing() {
        let failure = ResolveFailure::provider(RommConnectivity::DnsFailure);
        let picture = picture_for_failure(failure);
        assert!(matches!(picture, Picture::Unavailable { .. }));
        let label = picture_label(false, false, Some(&picture));
        assert_eq!(label.headline, "Picture unavailable");
        assert_eq!(
            label.detail.as_deref(),
            Some("RomM cannot currently be reached.")
        );
        assert_ne!(label.headline, "No picture yet");
    }

    #[test]
    fn a_game_with_no_romm_record_is_still_a_truthful_no_picture_when_romm_is_offline() {
        let context = egui::Context::default();
        let mut artwork = Artwork::start(context);
        artwork.health.record(RommConnectivity::DnsFailure);
        artwork.index = Some(Arc::new(MediaIndex::default()));
        let key = artwork.request(99, Kind::Cover);
        assert!(matches!(artwork.pictures.get(&key), Some(Picture::Missing)));
        assert_eq!(
            picture_label(false, false, artwork.pictures.get(&key)).headline,
            "No picture yet"
        );
    }

    #[test]
    fn the_provider_recovers_after_the_backoff_and_a_success_replaces_the_failure() {
        let directory = tempfile::tempdir().unwrap();
        let request = remote_request(directory.path(), "http://192.168.1.50:8080", true);
        let health = ProviderHealth::new(Duration::from_millis(30));
        let transport = TimedTransport::new(FakeServer::serving_png());
        let down = FakeResolver::failing();
        let first = resolve_with(&request, &transport, &down, &health);
        assert_eq!(state_of(&first), Some(RommConnectivity::DnsFailure));
        // Inside the window: still failing fast.
        assert_eq!(
            state_of(&resolve_with(&request, &transport, &down, &health)),
            Some(RommConnectivity::DnsFailure)
        );
        assert_eq!(down.calls(), 1);
        // After the window one probe goes out; DNS is back, the cover loads.
        std::thread::sleep(Duration::from_millis(40));
        let up = FakeResolver::resolving();
        let recovered = resolve_with(&request, &transport, &up, &health);
        assert!(matches!(recovered, Ok(Some(_))));
        assert_eq!(health.snapshot().unwrap().0, RommConnectivity::Reachable);
    }

    #[test]
    fn a_person_pressing_retry_is_allowed_to_probe_again_immediately() {
        let context = egui::Context::default();
        let mut artwork = Artwork::start(context);
        artwork.health.record(RommConnectivity::DnsFailure);
        assert!(artwork.health.gate().is_some());
        let key = artwork.key(1, Kind::Cover);
        artwork.retry(key);
        assert!(artwork.health.gate().is_none());
    }

    #[test]
    fn one_offline_provider_does_not_stop_local_pictures() {
        let directory = tempfile::tempdir().unwrap();
        let cover = directory.path().join("local.png");
        write_png(&cover);
        let context = egui::Context::default();
        let mut artwork =
            Artwork::with_cache(context.clone(), Some(directory.path().join("cache")));
        artwork.health.record(RommConnectivity::DnsFailure);
        let mut index = MediaIndex::default();
        index.covers.insert(4, Source::Local(cover));
        artwork.index = Some(Arc::new(index));
        let key = artwork.request(4, Kind::Cover);
        assert!(wait_for(&mut artwork, &context, key));
    }

    #[test]
    fn every_normal_artwork_state_has_its_own_honest_words() {
        let unavailable = Picture::Unavailable {
            issue: RommConnectivity::Timeout,
            message: String::new(),
        };
        let failed = Picture::Failed("x".into());
        // A: index not ready
        assert_eq!(
            picture_label(true, false, None).headline,
            "Preparing artwork…"
        );
        // C: loading
        assert_eq!(
            picture_label(false, false, Some(&Picture::Loading)).headline,
            "Loading picture…"
        );
        assert_eq!(
            picture_label(false, false, None).headline,
            "Loading picture…"
        );
        // D: provider unavailable
        let d = picture_label(false, false, Some(&unavailable));
        assert_eq!(d.headline, "Picture unavailable");
        assert_eq!(
            d.detail.as_deref(),
            Some("RomM cannot currently be reached.")
        );
        // E: nothing anywhere
        assert_eq!(
            picture_label(false, false, Some(&Picture::Missing)).headline,
            "No picture yet"
        );
        // F: failed, will retry
        let f = picture_label(false, false, Some(&failed));
        assert_eq!(f.headline, "Picture temporarily unavailable");
        assert!(f.detail.is_some());
        // Paused is only shown when nothing more specific is known.
        assert_eq!(picture_label(false, true, None).headline, "Pictures paused");
    }

    #[test]
    fn a_replaced_index_build_stops_and_the_newest_is_built_at_once() {
        let context = egui::Context::default();
        let (began, builds) = mpsc::channel();
        let count = std::sync::atomic::AtomicUsize::new(0);
        let mut artwork = Artwork::with_stoppable_indexer(
            context.clone(),
            None,
            Arc::new(move |_: &SharedLibrary, stop: &AtomicBool, _: bool| {
                let first = count.fetch_add(1, Ordering::SeqCst) == 0;
                began.send(first).unwrap();
                // The first build never ends by itself.
                while first && !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(Duration::from_millis(5));
                }
                MediaIndex::default()
            }),
        );
        artwork.reload_read_only(Arc::default());
        assert_eq!(builds.recv_timeout(Duration::from_secs(20)), Ok(true));
        artwork.reload_read_only(Arc::default());
        assert_eq!(builds.recv_timeout(Duration::from_secs(20)), Ok(false));
        let asked = Instant::now();
        while artwork.index_loading {
            assert!(asked.elapsed() < Duration::from_secs(20), "it arrives");
            std::thread::sleep(Duration::from_millis(5));
            artwork.begin_frame(&context);
        }
        assert!(artwork.index.is_some());
    }

    #[test]
    fn folders_on_slow_storage_are_added_by_a_second_build() {
        let context = egui::Context::default();
        let (began, builds) = mpsc::channel();
        let (let_go, held) = mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let mut artwork = Artwork::with_stoppable_indexer(
            context.clone(),
            None,
            Arc::new(move |_: &SharedLibrary, _: &AtomicBool, everything: bool| {
                began.send(everything).unwrap();
                if everything {
                    // The slow storage answers only when the test says so.
                    let _ = held.lock().unwrap().recv_timeout(Duration::from_secs(20));
                }
                MediaIndex {
                    left_for_later: !everything,
                    ..MediaIndex::default()
                }
            }),
        );
        artwork.reload_read_only(Arc::default());
        let wait_for = |artwork: &mut Artwork, done: &dyn Fn(&Artwork) -> bool| {
            let asked = Instant::now();
            while !done(artwork) {
                assert!(asked.elapsed() < Duration::from_secs(20), "it arrives");
                std::thread::sleep(Duration::from_millis(5));
                artwork.begin_frame(&context);
            }
        };
        // The first index is in use while the slow storage is still waited for.
        wait_for(&mut artwork, &|artwork| artwork.index.is_some());
        assert!(!artwork.index_loading);
        assert!(artwork.index.as_ref().unwrap().left_for_later);
        assert_eq!(builds.recv_timeout(Duration::from_secs(20)), Ok(false));
        assert_eq!(builds.recv_timeout(Duration::from_secs(20)), Ok(true));
        let_go.send(()).unwrap();
        wait_for(&mut artwork, &|artwork| {
            !artwork.index.as_ref().unwrap().left_for_later
        });
        // Nothing was left out of that one: it is not built a third time.
        assert!(builds.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn a_worker_that_is_gone_ends_the_index_under_way() {
        let context = egui::Context::default();
        let mut artwork =
            Artwork::with_indexer(context.clone(), None, Arc::new(|_| MediaIndex::default()));
        artwork.index_loading = true;
        let (_, gone) = mpsc::sync_channel(1);
        artwork.index_replies = gone;
        artwork.begin_frame(&context);
        assert!(!artwork.index_loading && artwork.index_unavailable());
    }

    #[test]
    fn a_stopped_index_worker_labels_pictures_unavailable_not_preparing() {
        let context = egui::Context::default();
        let mut artwork = Artwork::with_indexer(
            context,
            None,
            Arc::new(|_: &SharedLibrary| MediaIndex::default()),
        );
        let key = artwork.key(1, Kind::Cover);
        assert_eq!(artwork.label(key).headline, "Preparing artwork…");
        artwork.stop_index_worker_for_test();
        artwork.reload(Arc::new(super::super::library::Library::default()));
        assert!(artwork.index_unavailable() && !artwork.index_loading);
        let label = artwork.label(key);
        assert_eq!(label.headline, "Pictures unavailable");
        assert_eq!(label.detail.as_deref(), Some(super::super::ARTWORK_STOPPED));
        // A picture already known keeps its own label.
        artwork.pictures.insert(key, Picture::Missing);
        assert_eq!(artwork.label(key).headline, "No picture yet");
    }

    #[test]
    fn a_stale_result_for_another_game_cannot_land_on_the_current_game() {
        // Pictures are keyed by game and generation, so a late answer for game 1
        // is stored under game 1 and never shown for game 2.
        let context = egui::Context::default();
        let mut artwork = Artwork::start(context);
        artwork.index = Some(Arc::new(MediaIndex::default()));
        let first = artwork.key(1, Kind::Cover);
        let second = artwork.key(2, Kind::Cover);
        assert_ne!(first, second);
        artwork
            .pictures
            .insert(first, Picture::Failed("late answer".into()));
        artwork.request(2, Kind::Cover);
        assert!(matches!(
            artwork.pictures.get(&second),
            Some(Picture::Missing)
        ));
        // A reload (new generation) drops every old-generation picture's key.
        artwork.generation += 1;
        assert_ne!(artwork.key(1, Kind::Cover), first);
    }

    /// Arcade Shelf regression: with Online artwork switched on and a server
    /// configured, a local-only cover that no local cache holds ends as a
    /// miss. It is never handed to the remote lane, so nothing is resolved,
    /// requested or cached.
    #[test]
    fn a_local_only_cache_miss_ends_missing_with_zero_network_requests() {
        let directory = tempfile::tempdir().unwrap();
        let mut request = remote_request(directory.path(), "http://192.168.1.50:8080", true);
        request.remote = false; // every request starts on a local lane
        request.key.local_only = true;
        let transport = TimedTransport::new(FakeServer::serving_png());
        let resolver = FakeResolver::resolving();
        let health = health();
        let result = resolve_with(&request, &transport, &resolver, &health);
        assert!(matches!(result, Ok(None)));
        assert!(matches!(
            after_resolve(&request, result),
            Next::Reply(Err(failure)) if failure.is_not_cached_locally()
        ));
        assert_eq!((resolver.calls(), transport.inner.calls()), (0, 0));
        assert!(health.snapshot().is_none());
        assert!(!directory.path().join("identity").exists());

        // Control: the same miss on an ordinary key is promoted, and the
        // remote lane would then ask RomM. The test can see a request.
        request.key.local_only = false;
        let result = resolve_with(&request, &transport, &resolver, &health);
        assert!(matches!(after_resolve(&request, result), Next::Promote));
        request.remote = true;
        let result = resolve_with(&request, &transport, &resolver, &health);
        assert!(matches!(result, Ok(Some(_))));
        assert!(transport.inner.calls() > 0);
    }

    /// The same, end to end through the real picture workers: RomM is
    /// configured at a local listener that must never see a connection.
    #[test]
    fn local_only_requests_never_contact_romm_through_the_real_workers() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let url = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let directory = tempfile::tempdir().unwrap();
        let context = egui::Context::default();
        let mut artwork = Artwork::with_indexer(
            context.clone(),
            Some(directory.path().join("thumbs")),
            Arc::new(|_| MediaIndex::default()),
        );
        // Installed directly: building it would trim the real thumbnail cache.
        artwork.index = Some(remote_request(directory.path(), &url, true).index);
        let key = artwork.request_local(1, Kind::Cover);
        for _ in 0..400 {
            artwork.begin_frame(&context);
            artwork.request_local(1, Kind::Cover);
            if !matches!(artwork.pictures.get(&key), Some(Picture::Loading)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(matches!(artwork.pictures.get(&key), Some(Picture::Missing)));
        // Give a wrongly promoted request time to reach the listener.
        std::thread::sleep(Duration::from_millis(300));
        assert!(matches!(
            listener.accept(),
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock
        ));
        assert!(artwork.health.snapshot().is_none());
        assert_eq!(artwork.failures, 0);
        assert!(!directory.path().join("identity").exists());
        // The ordinary picture for this game is untouched, so Browse & Play
        // still loads it exactly as before.
        assert!(!artwork.pictures.contains_key(&artwork.key(1, Kind::Cover)));
    }

    /// Every file under `root` with its size and modification time.
    fn tree(root: &std::path::Path) -> Vec<(std::path::PathBuf, u64, std::time::SystemTime)> {
        let mut found = Vec::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(directory) = pending.pop() {
            let Ok(entries) = std::fs::read_dir(&directory) else {
                continue;
            };
            for entry in entries.flatten() {
                let metadata = std::fs::symlink_metadata(entry.path()).unwrap();
                if metadata.is_dir() {
                    pending.push(entry.path());
                }
                found.push((entry.path(), metadata.len(), metadata.modified().unwrap()));
            }
        }
        found.sort();
        found
    }

    fn settle(artwork: &mut Artwork, context: &egui::Context, keys: &[Key]) {
        for _ in 0..400 {
            artwork.begin_frame(context);
            for key in keys {
                if key.local_only {
                    artwork.request_local(key.game, key.kind);
                } else {
                    artwork.request(key.game, key.kind);
                }
            }
            if keys
                .iter()
                .all(|key| !matches!(artwork.pictures.get(key), Some(Picture::Loading) | None))
            {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("pictures never settled");
    }

    /// Arcade Shelf regression: local-only (shelf) pictures read local files
    /// and existing caches but write nothing: no thumbnail cache directory,
    /// no thumbnail, no RomM cache entry or index. Ordinary requests on the
    /// same setup still publish a thumbnail, so the test can see a write and
    /// other surfaces are unchanged.
    #[test]
    fn local_only_pictures_write_no_thumbnail_cache_or_artwork_metadata() {
        let directory = tempfile::tempdir().unwrap();
        let sources = directory.path().join("covers");
        std::fs::create_dir(&sources).unwrap();
        write_png(&sources.join("one.png"));
        let cache = directory.path().join("thumbs");
        // Game 1: a local cover. Game 2: a RomM cover that is not cached, with
        // Online artwork switched on.
        let mut index = Arc::try_unwrap(
            remote_request(directory.path(), "http://192.168.1.50:8080", true).index,
        )
        .unwrap_or_default();
        let remote = index.covers.remove(&1).unwrap();
        index.covers.insert(2, remote);
        index
            .covers
            .insert(1, Source::Local(sources.join("one.png")));
        let context = egui::Context::default();
        let mut artwork = Artwork::with_indexer(
            context.clone(),
            Some(cache.clone()),
            Arc::new(|_| MediaIndex::default()),
        );
        artwork.index = Some(Arc::new(index));
        let before = tree(directory.path());

        let local = [
            artwork.local_key(1, Kind::Cover),
            artwork.local_key(2, Kind::Cover),
        ];
        settle(&mut artwork, &context, &local);
        assert!(matches!(
            artwork.pictures.get(&local[0]),
            Some(Picture::Ready { .. })
        ));
        assert!(matches!(
            artwork.pictures.get(&local[1]),
            Some(Picture::Missing)
        ));
        // Scrolling away and back asks again; still nothing is written.
        artwork.pictures.clear();
        settle(&mut artwork, &context, &local);
        assert_eq!(tree(directory.path()), before);
        assert!(!cache.exists());

        // Control: an ordinary request publishes a thumbnail, as before.
        let ordinary = [artwork.key(1, Kind::Cover)];
        settle(&mut artwork, &context, &ordinary);
        assert!(matches!(
            artwork.pictures.get(&ordinary[0]),
            Some(Picture::Ready { .. })
        ));
        assert_eq!(std::fs::read_dir(&cache).unwrap().count(), 1);

        // That existing thumbnail is read by the shelf without any change.
        let cached = tree(directory.path());
        artwork.pictures.remove(&local[0]);
        settle(&mut artwork, &context, &local[..1]);
        assert!(matches!(
            artwork.pictures.get(&local[0]),
            Some(Picture::Ready { .. })
        ));
        assert_eq!(tree(directory.path()), cached);
    }

    /// Arcade Shelf first open: a read-only index build discovers covers but
    /// never runs the thumbnail-cache eviction, even over the size limit; the
    /// first ordinary request (Browse & Play and every other surface) still
    /// does, so their cache behaviour is unchanged.
    #[test]
    fn a_read_only_index_build_never_evicts_and_the_first_ordinary_request_does() {
        let directory = tempfile::tempdir().unwrap();
        let cache = directory.path().join("thumbs");
        std::fs::create_dir(&cache).unwrap();
        // Two sparse 300 MB thumbnails: over the 512 MB budget, so an eviction
        // would delete the older one. Sparse, so the test uses no real space.
        let old = cache.join(format!("{}.png", "a".repeat(64)));
        let new = cache.join(format!("{}.png", "b".repeat(64)));
        for path in [&old, &new] {
            std::fs::File::create(path)
                .unwrap()
                .set_len(300 * 1024 * 1024)
                .unwrap();
            std::thread::sleep(Duration::from_millis(20));
        }
        let covers = directory.path().join("covers");
        std::fs::create_dir(&covers).unwrap();
        write_png(&covers.join("one.png"));
        let cover = covers.join("one.png");
        let context = egui::Context::default();
        let mut artwork = Artwork::with_indexer(
            context.clone(),
            Some(cache.clone()),
            Arc::new(move |_| {
                let mut index = MediaIndex::default();
                index.covers.insert(1, Source::Local(cover.clone()));
                index
            }),
        );
        let before = tree(directory.path());

        artwork.reload_read_only(Arc::new(super::super::library::Library::default()));
        for _ in 0..400 {
            artwork.begin_frame(&context);
            if artwork.index.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            artwork.index.is_some(),
            "the read-only build produced no index"
        );
        let local = [artwork.local_key(1, Kind::Cover)];
        settle(&mut artwork, &context, &local);
        assert!(matches!(
            artwork.pictures.get(&local[0]),
            Some(Picture::Ready { .. })
        ));
        std::thread::sleep(Duration::from_millis(200));
        assert_eq!(
            tree(directory.path()),
            before,
            "the read-only path changed files"
        );

        // The first ordinary request runs the owed eviction exactly as before.
        artwork.request(1, Kind::Cover);
        for _ in 0..200 {
            if !old.exists() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!old.exists(), "the owed eviction never ran");
        assert!(new.exists());
    }
}
