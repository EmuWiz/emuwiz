//! Glue to the promoted core browser. Runs only on the existing GUI worker.
use super::{PAGE_SIZE, Problem, Reply, Request};
use archivefs_core::identity_source::{
    artwork::{ArtworkCache, ArtworkRequest},
    model::IdentityProvider,
    net_policy::{EndpointRefusal, HostResolver, SystemResolver},
    romm::{
        browser::{
            DETAIL_PATIENT_TIMEOUT, DETAIL_QUICK_TIMEOUT, RommBrowseError, RommBrowser,
            RommServerInfo, RommServerStatus,
        },
        client::{RommTransport, UreqTransport},
        config::ConfigRefusal,
    },
    settings::{SettingsLocation, load_token_file},
};
use std::{
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};

pub(super) fn run(
    request: Request,
    roots: &[PathBuf],
    cancel: &AtomicBool,
) -> Result<Reply, Problem> {
    let root = archivefs_core::identity_source::settings::default_identity_root()
        .map_err(|_| Problem::Settings)?;
    run_with_endpoints(
        &root,
        request,
        roots,
        &SystemResolver,
        &UreqTransport::new(),
        cancel,
        Some(archivefs_core::identity_source::romm::local_discovery::shared_session()),
    )
}

pub(super) fn run_with<T: RommTransport>(
    root: &Path,
    request: Request,
    roots: &[PathBuf],
    resolver: &impl HostResolver,
    transport: &T,
    cancel: &AtomicBool,
) -> Result<Reply, Problem> {
    run_with_endpoints(root, request, roots, resolver, transport, cancel, None)
}

pub(super) fn run_with_endpoints<T: RommTransport>(
    root: &Path,
    request: Request,
    roots: &[PathBuf],
    resolver: &impl HostResolver,
    transport: &T,
    cancel: &AtomicBool,
    endpoints: Option<&archivefs_core::identity_source::romm::local_discovery::EndpointSession>,
) -> Result<Reply, Problem> {
    use archivefs_core::identity_source::romm::{
        connectivity::RommConnectivity, local_discovery::verify_romm,
    };
    let retry = request.clone();
    let label = request.label();
    let started = std::time::Instant::now();
    let first =
        attempt_with_endpoints(root, request, roots, resolver, transport, cancel, endpoints);
    log::info!(
        target: "romm_timing",
        "romm worker request=\"{label}\" ms={} outcome={}",
        started.elapsed().as_millis(),
        if first.is_ok() { "ok" } else { "failed" }
    );
    let Some(session) = endpoints else {
        return first;
    };
    // One slow record is not a dead server: asking another address for the same
    // record would only double the wait.
    let one_record = matches!(
        retry,
        Request::Detail(_)
            | Request::DetailPatient(_)
            | Request::Cover(_)
            | Request::DetailCover(_)
    );
    // Only a connectivity-class failure may start (or refresh) a local Docker
    // route, and the request is retried at most once against it.
    let cause = match &first {
        Err(Problem::Backend(RommBrowseError::Unreachable)) => RommConnectivity::ConnectionFailed,
        Err(Problem::Backend(RommBrowseError::Timeout)) if !one_record => RommConnectivity::Timeout,
        Ok(Reply::Connection { info, .. }) => match info.error {
            Some(RommBrowseError::Unreachable) => RommConnectivity::ConnectionFailed,
            Some(RommBrowseError::Timeout) => RommConnectivity::Timeout,
            _ => return first,
        },
        _ => return first,
    };
    let location = SettingsLocation::new(root, IdentityProvider::Romm);
    let Ok(settings) = location.load() else {
        return first;
    };
    let Ok(token) = load_token_file(settings.source.token_path.as_deref()) else {
        return first;
    };
    let configured = settings.source.url.trim().to_string();
    let recovered = session.recover_after_failure(&configured, cause, &mut |url| {
        verify_romm(url, &token, roots, resolver, transport)
    });
    if recovered.is_none() {
        return first;
    }
    attempt_with_endpoints(root, retry, roots, resolver, transport, cancel, endpoints)
}

fn attempt_with_endpoints<T: RommTransport>(
    root: &Path,
    request: Request,
    roots: &[PathBuf],
    resolver: &impl HostResolver,
    transport: &T,
    cancel: &AtomicBool,
    endpoints: Option<&archivefs_core::identity_source::romm::local_discovery::EndpointSession>,
) -> Result<Reply, Problem> {
    if cancel.load(Ordering::Acquire) {
        return Err(Problem::Backend(RommBrowseError::Cancelled));
    }
    let location = SettingsLocation::new(root, IdentityProvider::Romm);
    if std::fs::metadata(location.config_path()).is_ok_and(|m| m.len() > 1024 * 1024) {
        return Err(Problem::Settings);
    }
    let settings = location.load().map_err(|_| Problem::Settings)?;
    if matches!(request, Request::Settings) {
        let token = load_token_file(settings.source.token_path.as_deref()).ok();
        return Ok(Reply::Settings(Box::new(settings), token));
    }
    if settings.source.url.trim().is_empty() {
        return Err(Problem::NotConfigured);
    }
    if !settings.source.enabled {
        return Err(Problem::Disabled);
    }
    let token =
        load_token_file(settings.source.token_path.as_deref()).map_err(|_| Problem::Credentials)?;
    let source =
        archivefs_core::identity_source::romm::local_discovery::validate_with_local_fallback(
            endpoints,
            &settings.source,
            &token,
            roots,
            resolver,
            transport,
        )
        .map_err(config_problem)?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |t| i64::try_from(t.as_secs()).unwrap_or(i64::MAX));
    if let Request::Cover(game) | Request::DetailCover(game) = &request {
        let detail = matches!(request, Request::DetailCover(_));
        // The established core cache owns fetch policy, byte/image bounds and storage.
        let cache = ArtworkCache::new(root, IdentityProvider::Romm);
        let mut request = ArtworkRequest::from_record(&game.identity);
        if !detail && request.small_reference.is_some() {
            request.large_reference = None;
        }
        let image = cache
            .fetch(&source, transport, &request, now, Some(cancel))
            .ok()
            .and_then(|thumbnail| crate::romm_game::decode_thumbnail(&thumbnail, true).ok())
            .map(|cover| cover.image);
        let id = game.id;
        return Ok(if detail {
            Reply::DetailCover { id, image }
        } else {
            Reply::Cover { id, image }
        });
    }
    // A click or a page change reuses what the last connection learned about the
    // server (ten minutes, same server, real connections only). Connect always
    // asks again. A failure forgets it, so the next request starts clean.
    let known = if endpoints.is_some() && !matches!(request, Request::Connect) {
        session_info::recall(source.server_id())
    } else {
        None
    };
    let reused = known.is_some();
    let mut browser = match known {
        Some(info) => RommBrowser::with_info(&source, transport, now, info),
        None => RommBrowser::new(&source, transport, now),
    };
    let info = if let Some(info) = browser.server_info().cloned() {
        info
    } else {
        browser.discover(Some(cancel))
    };
    if endpoints.is_some() {
        if matches!(
            info.status,
            RommServerStatus::Supported | RommServerStatus::PartiallySupported
        ) {
            session_info::remember(source.server_id(), &info);
        } else {
            session_info::forget();
        }
    }
    if matches!(request, Request::Connect) {
        if !matches!(
            info.status,
            RommServerStatus::Supported | RommServerStatus::PartiallySupported
        ) {
            return Ok(Reply::Connection {
                info,
                platforms: vec![],
                page: None,
                platform_warning: false,
                collections: vec![],
                collection_warning: false,
                token: source.token().clone(),
            });
        }
        let (platforms, platform_warning) = if info.capabilities.platforms {
            match browser.platforms(Some(cancel)) {
                Ok(platforms) => (platforms, false),
                Err(RommBrowseError::Cancelled) => {
                    return Err(Problem::Backend(RommBrowseError::Cancelled));
                }
                Err(_) => (vec![], true),
            }
        } else {
            (vec![], false)
        };
        let (collections, collection_warning) = if info.capabilities.collections {
            match browser.collections(Some(cancel)) {
                Ok(collections) => (collections, false),
                Err(RommBrowseError::Cancelled) => {
                    return Err(Problem::Backend(RommBrowseError::Cancelled));
                }
                Err(_) => (vec![], true),
            }
        } else {
            (vec![], false)
        };
        let page = if info.capabilities.games {
            Some(
                browser
                    .games(0, PAGE_SIZE, &Default::default(), Some(cancel))
                    .map_err(Problem::Backend)?,
            )
        } else {
            None
        };
        return Ok(Reply::Connection {
            info,
            platforms,
            page,
            platform_warning,
            collections,
            collection_warning,
            token: source.token().clone(),
        });
    }
    if !matches!(
        info.status,
        RommServerStatus::Supported | RommServerStatus::PartiallySupported
    ) {
        return Err(Problem::Backend(
            info.error.unwrap_or(RommBrowseError::UnsupportedCapability),
        ));
    }
    let outcome = match request {
        Request::Games { offset, filter } => browser
            .games(offset, PAGE_SIZE, &filter, Some(cancel))
            .map(|page| Reply::Page(page, source.token().clone()))
            .map_err(Problem::Backend),
        Request::Detail(id) | Request::DetailPatient(id) => {
            let patient = matches!(request, Request::DetailPatient(_));
            browser
                .game_detail_within(
                    id,
                    if patient {
                        DETAIL_PATIENT_TIMEOUT
                    } else {
                        DETAIL_QUICK_TIMEOUT
                    },
                    Some(cancel),
                )
                .map(|detail| Reply::Detail(detail, source.token().clone()))
                .map_err(Problem::Backend)
        }
        Request::Settings | Request::Connect | Request::Cover(_) | Request::DetailCover(_) => {
            unreachable!()
        }
    };
    if reused && outcome.is_err() {
        session_info::forget();
    }
    outcome
}

/// What the last real connection learned about the server, kept in memory for
/// ten minutes so one click is one request, not a handshake plus a request.
mod session_info {
    use super::RommServerInfo;
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    const KEEP: Duration = Duration::from_secs(600);
    static LAST: Mutex<Option<(String, Instant, RommServerInfo)>> = Mutex::new(None);

    pub(super) fn recall(server_id: &str) -> Option<RommServerInfo> {
        let held = LAST.lock().ok()?;
        let (id, at, info) = held.as_ref()?;
        (id == server_id && at.elapsed() < KEEP).then(|| info.clone())
    }

    pub(super) fn remember(server_id: &str, info: &RommServerInfo) {
        if let Ok(mut held) = LAST.lock() {
            *held = Some((server_id.to_owned(), Instant::now(), info.clone()));
        }
    }

    pub(super) fn forget() {
        if let Ok(mut held) = LAST.lock() {
            *held = None;
        }
    }
}

pub(super) fn config_problem(error: ConfigRefusal) -> Problem {
    match error {
        ConfigRefusal::Endpoint(
            EndpointRefusal::UnresolvableHost { .. } | EndpointRefusal::NoAddresses,
        ) => Problem::NameLookup,
        ConfigRefusal::Endpoint(_) => Problem::Backend(RommBrowseError::EndpointRefused),
        ConfigRefusal::Token(_) => Problem::Credentials,
        ConfigRefusal::Disabled => Problem::Disabled,
        _ => Problem::Settings,
    }
}
