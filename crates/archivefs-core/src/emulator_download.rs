//! Curated, fail-closed emulator acquisition for the setup page.
//!
//! This is intentionally not a package manager. The catalogue contains only
//! fixed official sources, and the AppImage path accepts only a GitHub release
//! asset selected by a deterministic rule. No remote value is ever allowed
//! to choose a destination, and downloaded bytes are validated before an
//! atomic replacement in EmuWiz's own data directory.

use std::collections::HashSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{
    Arc,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

pub mod ratarmount;
pub mod side_by_side;

pub const MAX_DOWNLOAD_BYTES: usize = 1_073_741_824;
pub const MIN_APPIMAGE_BYTES: usize = 1_048_576;
pub const MAX_RELEASE_METADATA_BYTES: usize = 2 * 1024 * 1024;
pub const MAX_REDIRECTS: usize = 3;
const DOWNLOAD_CHUNK_BYTES: usize = 64 * 1024;
const MAX_PROGRESS_EVENTS: usize = 1024;
const PROGRESS_STEP_BYTES: u64 = 4 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;
const HTTP_TIMEOUT: Duration = Duration::from_secs(20 * 60);
const HTTP_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub enum EmulatorDistribution {
    GithubAppImage,
    Flatpak,
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct EmulatorDownloadSpec {
    pub id: &'static str,
    pub display_name: &'static str,
    pub profile_name: &'static str,
    pub distribution: EmulatorDistribution,
    pub official_project: &'static str,
    pub project_url: &'static str,
    pub github_api_url: Option<&'static str>,
    pub flatpak_id: Option<&'static str>,
    pub asset_prefix: Option<&'static str>,
    pub installed_binary: &'static str,
}

/// One catalogue, rather than a second set of emulator registries spread
/// through GUI code. Manual entries remain visible for an honest next step.
pub const EMULATOR_DOWNLOAD_CATALOGUE: &[EmulatorDownloadSpec] = &[
    EmulatorDownloadSpec {
        id: "retroarch",
        display_name: "RetroArch",
        profile_name: "RetroArch",
        distribution: EmulatorDistribution::Flatpak,
        official_project: "RetroArch",
        project_url: "https://www.retroarch.com/",
        github_api_url: None,
        flatpak_id: Some("org.libretro.RetroArch"),
        asset_prefix: None,
        installed_binary: "retroarch",
    },
    EmulatorDownloadSpec {
        id: "pcsx2",
        display_name: "PCSX2",
        profile_name: "PCSX2",
        distribution: EmulatorDistribution::GithubAppImage,
        official_project: "PCSX2",
        project_url: "https://github.com/PCSX2/pcsx2",
        github_api_url: Some("https://api.github.com/repos/PCSX2/pcsx2/releases/latest"),
        flatpak_id: None,
        asset_prefix: Some("pcsx2-"),
        installed_binary: "pcsx2.AppImage",
    },
    EmulatorDownloadSpec {
        id: "ppsspp",
        display_name: "PPSSPP",
        profile_name: "PPSSPP",
        distribution: EmulatorDistribution::GithubAppImage,
        official_project: "PPSSPP",
        project_url: "https://github.com/hrydgard/ppsspp",
        github_api_url: Some("https://api.github.com/repos/hrydgard/ppsspp/releases/latest"),
        flatpak_id: None,
        asset_prefix: Some("PPSSPP-"),
        installed_binary: "ppsspp.AppImage",
    },
    EmulatorDownloadSpec {
        id: "rpcs3",
        display_name: "RPCS3",
        profile_name: "RPCS3",
        distribution: EmulatorDistribution::GithubAppImage,
        official_project: "RPCS3",
        project_url: "https://github.com/RPCS3/rpcs3-binaries-linux",
        github_api_url: Some(
            "https://api.github.com/repos/RPCS3/rpcs3-binaries-linux/releases/latest",
        ),
        flatpak_id: None,
        asset_prefix: Some("rpcs3-"),
        installed_binary: "rpcs3.AppImage",
    },
    EmulatorDownloadSpec {
        id: "duckstation",
        display_name: "DuckStation",
        profile_name: "DuckStation",
        // Link only: its licence does not clearly allow automatic fetching
        // and its developer objects to third-party packaging, so EmuWiz
        // offers the official page and never downloads it. A copy the person
        // (or an earlier EmuWiz) already installed is still found, launched
        // and rolled back; only fetching stops.
        distribution: EmulatorDistribution::Manual,
        official_project: "DuckStation",
        project_url: "https://github.com/stenzek/duckstation",
        github_api_url: None,
        flatpak_id: None,
        asset_prefix: None,
        installed_binary: "duckstation.AppImage",
    },
    EmulatorDownloadSpec {
        id: "xemu",
        display_name: "xemu",
        profile_name: "xemu",
        distribution: EmulatorDistribution::GithubAppImage,
        official_project: "xemu",
        project_url: "https://github.com/xemu-project/xemu",
        github_api_url: Some("https://api.github.com/repos/xemu-project/xemu/releases/latest"),
        flatpak_id: None,
        asset_prefix: Some("xemu-"),
        installed_binary: "xemu.AppImage",
    },
    EmulatorDownloadSpec {
        id: "amiberry",
        display_name: "Amiberry",
        profile_name: "Amiberry",
        distribution: EmulatorDistribution::GithubAppImage,
        official_project: "Amiberry",
        project_url: "https://github.com/BlitterStudio/amiberry",
        github_api_url: Some("https://api.github.com/repos/BlitterStudio/amiberry/releases/latest"),
        flatpak_id: None,
        asset_prefix: Some("Amiberry-"),
        installed_binary: "amiberry.AppImage",
    },
    EmulatorDownloadSpec {
        id: "flycast",
        display_name: "Flycast",
        profile_name: "Flycast",
        distribution: EmulatorDistribution::GithubAppImage,
        official_project: "Flycast",
        project_url: "https://github.com/flyinghead/flycast",
        github_api_url: Some("https://api.github.com/repos/flyinghead/flycast/releases/latest"),
        flatpak_id: None,
        asset_prefix: Some("flycast-"),
        installed_binary: "flycast.AppImage",
    },
    EmulatorDownloadSpec {
        id: "cemu",
        display_name: "Cemu",
        profile_name: "Cemu",
        distribution: EmulatorDistribution::GithubAppImage,
        official_project: "Cemu",
        project_url: "https://github.com/cemu-project/Cemu",
        github_api_url: Some("https://api.github.com/repos/cemu-project/Cemu/releases/latest"),
        flatpak_id: None,
        asset_prefix: Some("Cemu-"),
        installed_binary: "cemu.AppImage",
    },
    EmulatorDownloadSpec {
        id: "rmg",
        display_name: "RMG",
        profile_name: "RMG",
        distribution: EmulatorDistribution::GithubAppImage,
        official_project: "Rosalie's Mupen GUI",
        project_url: "https://github.com/Rosalie241/RMG",
        github_api_url: Some("https://api.github.com/repos/Rosalie241/RMG/releases/latest"),
        flatpak_id: None,
        asset_prefix: Some("RMG-Portable-Linux64-"),
        installed_binary: "rmg.AppImage",
    },
    EmulatorDownloadSpec {
        id: "snes9x",
        display_name: "Snes9x",
        profile_name: "Snes9x",
        distribution: EmulatorDistribution::GithubAppImage,
        official_project: "Snes9x",
        project_url: "https://github.com/snes9xgit/snes9x",
        github_api_url: Some("https://api.github.com/repos/snes9xgit/snes9x/releases/latest"),
        flatpak_id: None,
        asset_prefix: Some("Snes9x-"),
        installed_binary: "snes9x.AppImage",
    },
    EmulatorDownloadSpec {
        id: "mgba",
        display_name: "mGBA",
        profile_name: "mGBA",
        distribution: EmulatorDistribution::GithubAppImage,
        official_project: "mGBA",
        project_url: "https://github.com/mgba-emu/mgba",
        github_api_url: Some("https://api.github.com/repos/mgba-emu/mgba/releases/latest"),
        flatpak_id: None,
        asset_prefix: Some("mGBA-"),
        installed_binary: "mgba.AppImage",
    },
    EmulatorDownloadSpec {
        id: "dolphin",
        display_name: "Dolphin",
        profile_name: "Dolphin",
        distribution: EmulatorDistribution::Manual,
        official_project: "Dolphin Emulator",
        project_url: "https://dolphin-emu.org/download/",
        github_api_url: None,
        flatpak_id: None,
        asset_prefix: None,
        installed_binary: "dolphin-emu",
    },
    EmulatorDownloadSpec {
        id: "scummvm",
        display_name: "ScummVM",
        profile_name: "ScummVM",
        distribution: EmulatorDistribution::Manual,
        official_project: "ScummVM",
        project_url: "https://www.scummvm.org/downloads/",
        github_api_url: None,
        flatpak_id: None,
        asset_prefix: None,
        installed_binary: "scummvm",
    },
    EmulatorDownloadSpec {
        id: "shadps4",
        display_name: "shadPS4",
        profile_name: "shadPS4",
        distribution: EmulatorDistribution::Manual,
        official_project: "shadPS4",
        project_url: "https://github.com/shadps4-emu/shadPS4",
        github_api_url: None,
        flatpak_id: None,
        asset_prefix: None,
        installed_binary: "shadps4",
    },
];

/// Emulators EmuWiz never downloads: it shows the official page instead.
/// Existing copies are still found, launched and rolled back.
pub const LINK_ONLY_EMULATORS: [&str; 1] = ["duckstation"];

/// Whether `id` (a catalogue id or a label, any case) is link-only.
#[must_use]
pub fn is_link_only(id: &str) -> bool {
    LINK_ONLY_EMULATORS
        .iter()
        .any(|link_only| link_only.eq_ignore_ascii_case(id))
}

/// The official page of a link-only emulator.
#[must_use]
pub fn official_page(id: &str) -> Option<&'static str> {
    is_link_only(id)
        .then(|| emulator_download_spec(&id.to_ascii_lowercase()))
        .flatten()
        .map(|spec| spec.project_url)
}

pub fn emulator_download_spec(id: &str) -> Option<&'static EmulatorDownloadSpec> {
    EMULATOR_DOWNLOAD_CATALOGUE
        .iter()
        .find(|spec| spec.id == id)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    pub name: String,
    #[serde(rename = "browser_download_url", alias = "download_url")]
    pub download_url: String,
    #[serde(default)]
    pub digest: Option<String>,
    /// The size in bytes the release states for this file, if it does.
    #[serde(default)]
    pub size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EmulatorRelease {
    pub tag_name: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub draft: bool,
    #[serde(default)]
    pub prerelease: bool,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub assets: Vec<ReleaseAsset>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseSelectionPolicy {
    /// Stable releases are required by default. Prereleases are never used
    /// unless a caller explicitly opts in.
    pub stable_only: bool,
}

impl Default for ReleaseSelectionPolicy {
    fn default() -> Self {
        Self { stable_only: true }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EmulatorDownloadProgressPhase {
    ResolvingRelease,
    SelectingAsset,
    Downloading,
    Validating,
    Installing,
    Complete,
    Cancelled,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmulatorDownloadProgress {
    pub phase: EmulatorDownloadProgressPhase,
    pub release_tag: Option<String>,
    pub asset_name: Option<String>,
    pub bytes_received: u64,
    pub total_bytes: Option<u64>,
}

#[derive(Debug, Clone, Default)]
pub struct EmulatorDownloadCancellation(Arc<AtomicBool>);

impl EmulatorDownloadCancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Clone)]
pub struct EmulatorDownloadProgressReporter {
    callback: Arc<dyn Fn(EmulatorDownloadProgress) + Send + Sync>,
    emitted: Arc<AtomicUsize>,
}

impl std::fmt::Debug for EmulatorDownloadProgressReporter {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("EmulatorDownloadProgressReporter")
            .field("emitted", &self.emitted.load(Ordering::Acquire))
            .finish_non_exhaustive()
    }
}

impl EmulatorDownloadProgressReporter {
    pub fn new(callback: impl Fn(EmulatorDownloadProgress) + Send + Sync + 'static) -> Self {
        Self {
            callback: Arc::new(callback),
            emitted: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn report(&self, progress: EmulatorDownloadProgress) {
        let index = self.emitted.fetch_add(1, Ordering::AcqRel);
        if index < MAX_PROGRESS_EVENTS {
            (self.callback)(progress);
        }
    }
}

#[derive(Clone, Copy)]
pub struct EmulatorTransferContext<'a> {
    pub cancellation: Option<&'a EmulatorDownloadCancellation>,
    /// Told how many bytes have arrived, and the total when the server gave
    /// one, while the transfer runs.
    pub progress: Option<&'a dyn Fn(u64, Option<u64>)>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EmulatorHttpResponse {
    pub status: u16,
    pub content_length: Option<u64>,
    pub location: Option<String>,
    pub bytes_received: u64,
}

/// Transport boundary for release metadata and asset bytes. Implementations
/// must stream successful response bodies into `destination`, enforce the
/// supplied limit while doing so, and return the actual byte count.
pub trait EmulatorDownloadTransport {
    fn get(
        &self,
        url: &str,
        maximum_bytes: u64,
        destination: &mut dyn Write,
        context: EmulatorTransferContext<'_>,
    ) -> Result<EmulatorHttpResponse, DownloadError>;
}

#[derive(Debug, Clone)]
pub struct HttpsEmulatorDownloadTransport {
    agent: ureq::Agent,
    /// Where release-feed answers are kept between looks (see `release_feed`).
    feed_cache: Option<PathBuf>,
}

impl HttpsEmulatorDownloadTransport {
    #[must_use]
    pub fn new() -> Self {
        let config = crate::http_agent::config(|builder| {
            builder
                .https_only(true)
                .max_redirects(0)
                .http_status_as_error(false)
                .timeout_global(Some(HTTP_TIMEOUT))
                .timeout_recv_body(Some(HTTP_IDLE_TIMEOUT))
        });
        Self {
            agent: config.new_agent(),
            feed_cache: crate::release_feed::default_dir(),
        }
    }
}

impl Default for HttpsEmulatorDownloadTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl EmulatorDownloadTransport for HttpsEmulatorDownloadTransport {
    fn get(
        &self,
        url: &str,
        maximum_bytes: u64,
        destination: &mut dyn Write,
        context: EmulatorTransferContext<'_>,
    ) -> Result<EmulatorHttpResponse, DownloadError> {
        if context
            .cancellation
            .is_some_and(EmulatorDownloadCancellation::is_cancelled)
        {
            return Err(DownloadError::Cancelled);
        }
        let parsed = url::Url::parse(url)
            .map_err(|error| DownloadError::InvalidAsset(format!("malformed URL: {error}")))?;
        if parsed.scheme() != "https" || parsed.username() != "" || parsed.password().is_some() {
            return Err(DownloadError::RedirectRejected(
                "emulator transport requires an HTTPS URL without credentials".into(),
            ));
        }
        if crate::release_feed::is_release_feed(url) {
            // The release feed is asked through the saved copy: the free hourly
            // allowance is shared with the update check, which just asked.
            use crate::release_feed::FeedError;
            match crate::release_feed::fetch(
                &self.agent,
                self.feed_cache.as_deref(),
                url,
                "application/vnd.github+json",
                usize::try_from(maximum_bytes).unwrap_or(usize::MAX),
            ) {
                Ok(found) => {
                    let bytes = found.bytes;
                    destination.write_all(&bytes).map_err(io_error)?;
                    return Ok(EmulatorHttpResponse {
                        status: 200,
                        content_length: Some(bytes.len() as u64),
                        location: None,
                        bytes_received: bytes.len() as u64,
                    });
                }
                // A moved project: the ordinary path below reports the redirect.
                Err(FeedError::Status(300..=399)) => {}
                Err(FeedError::RateLimited(sentence)) => return Err(DownloadError::Io(sentence)),
                Err(FeedError::Status(status)) => return Err(DownloadError::HttpStatus(status)),
                Err(FeedError::Io(message)) => return Err(DownloadError::Io(message)),
                Err(FeedError::TooLarge) => return Err(DownloadError::TooLarge),
            }
        }
        let mut response = self
            .agent
            .get(url)
            .header("Accept", "application/json, application/octet-stream")
            .header("Accept-Encoding", "identity")
            .header(
                "User-Agent",
                concat!("archivefs/", env!("CARGO_PKG_VERSION")),
            )
            .call()
            .map_err(|error| DownloadError::Io(error.to_string()))?;
        let header_bytes = response
            .headers()
            .iter()
            .map(|(name, value)| name.as_str().len() + value.as_bytes().len())
            .sum::<usize>();
        if header_bytes > MAX_HEADER_BYTES {
            return Err(DownloadError::Io(
                "response headers exceed the safety limit".into(),
            ));
        }
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_string)
        };
        if header("content-encoding").is_some_and(|value| !value.eq_ignore_ascii_case("identity")) {
            return Err(DownloadError::Io(
                "compressed transfer is not accepted".into(),
            ));
        }
        let content_length = header("content-length")
            .map(|value| {
                value
                    .parse::<u64>()
                    .map_err(|_| DownloadError::ContentLengthInvalid)
            })
            .transpose()?;
        if content_length.is_some_and(|length| length > maximum_bytes) {
            return Err(DownloadError::TooLarge);
        }
        let status = response.status().as_u16();
        let location = header("location");
        if !(200..300).contains(&status) {
            return Ok(EmulatorHttpResponse {
                status,
                content_length,
                location,
                bytes_received: 0,
            });
        }
        let mut reader = response.body_mut().as_reader();
        let received = transfer_body(
            &mut reader,
            destination,
            maximum_bytes,
            content_length,
            context,
        )?;
        if let Some(expected) = content_length
            && expected != received
        {
            return Err(DownloadError::TruncatedTransfer { expected, received });
        }
        Ok(EmulatorHttpResponse {
            status,
            content_length,
            location,
            bytes_received: received,
        })
    }
}

/// Copies one response body to `destination` within `maximum_bytes`, asking
/// for a cancel before every piece and saying how far it is: once for every
/// hundredth of a known size (never more often than every piece), otherwise
/// once for every 4 MiB, so the later phases always still fit the reporter.
fn transfer_body(
    reader: &mut dyn Read,
    destination: &mut dyn Write,
    maximum_bytes: u64,
    total: Option<u64>,
    context: EmulatorTransferContext<'_>,
) -> Result<u64, DownloadError> {
    let step = total.map_or(PROGRESS_STEP_BYTES, |total| {
        (total / 100).max(DOWNLOAD_CHUNK_BYTES as u64)
    });
    let mut buffer = [0u8; DOWNLOAD_CHUNK_BYTES];
    let mut received = 0u64;
    let mut next_report = step;
    loop {
        if context
            .cancellation
            .is_some_and(EmulatorDownloadCancellation::is_cancelled)
        {
            return Err(DownloadError::Cancelled);
        }
        let count = reader
            .read(&mut buffer)
            .map_err(|error| DownloadError::Io(error.to_string()))?;
        if count == 0 {
            return Ok(received);
        }
        received = received.saturating_add(count as u64);
        if received > maximum_bytes {
            return Err(DownloadError::TooLarge);
        }
        destination
            .write_all(&buffer[..count])
            .map_err(|error| DownloadError::Io(error.to_string()))?;
        if let Some(progress) = context.progress
            && received >= next_report
        {
            progress(received, total);
            next_report = received.saturating_add(step);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DownloadError {
    Unsupported(String),
    InvalidAsset(String),
    InvalidRelease(String),
    AmbiguousRelease(String),
    ReleaseNotFound,
    RedirectRejected(String),
    RedirectLimit,
    ContentLengthInvalid,
    TruncatedTransfer { expected: u64, received: u64 },
    InvalidDigest(String),
    TooLarge,
    TooSmall,
    InvalidImage,
    ChecksumMismatch { expected: String, actual: String },
    Cancelled,
    HttpStatus(u16),
    Io(String),
}

impl std::fmt::Display for DownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsupported(message)
            | Self::InvalidAsset(message)
            | Self::InvalidRelease(message)
            | Self::AmbiguousRelease(message)
            | Self::RedirectRejected(message)
            | Self::Io(message) => f.write_str(message),
            Self::ReleaseNotFound => f.write_str("no eligible emulator release was found"),
            Self::RedirectLimit => f.write_str("emulator download redirect limit exceeded"),
            Self::ContentLengthInvalid => f.write_str("response Content-Length is invalid"),
            Self::TruncatedTransfer { expected, received } => write!(
                f,
                "response was truncated: expected {expected} bytes, received {received}"
            ),
            Self::InvalidDigest(message) => f.write_str(message),
            Self::TooLarge => write!(
                f,
                "download exceeds the {} byte safety limit",
                MAX_DOWNLOAD_BYTES
            ),
            Self::TooSmall => f.write_str("download is too small to be an AppImage"),
            Self::InvalidImage => f.write_str("download is not a valid Linux AppImage/ELF"),
            Self::ChecksumMismatch { expected, actual } => {
                write!(f, "SHA-256 mismatch: expected {expected}, got {actual}")
            }
            Self::Cancelled => f.write_str("emulator download was cancelled"),
            Self::HttpStatus(status) => write!(f, "emulator server returned HTTP {status}"),
        }
    }
}

impl std::error::Error for DownloadError {}

pub fn select_release(
    releases: &[EmulatorRelease],
    policy: ReleaseSelectionPolicy,
) -> Result<EmulatorRelease, DownloadError> {
    let eligible: Vec<_> = releases
        .iter()
        .filter(|release| !release.draft && (!policy.stable_only || !release.prerelease))
        .cloned()
        .collect();
    match eligible.as_slice() {
        [] => Err(DownloadError::ReleaseNotFound),
        [release] => Ok(release.clone()),
        _ => Err(DownloadError::AmbiguousRelease(format!(
            "{} eligible releases remain; an explicit release is required",
            eligible.len()
        ))),
    }
}

#[derive(Debug, Clone, Default)]
pub struct EmulatorDownloadOptions {
    pub release_policy: ReleaseSelectionPolicy,
    pub cancellation: Option<EmulatorDownloadCancellation>,
    pub progress: Option<EmulatorDownloadProgressReporter>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EmulatorDownloadReceipt {
    pub emulator_id: String,
    pub release_tag: String,
    pub asset_name: String,
    pub installed_path: PathBuf,
    pub sha256: String,
    pub upstream_digest: Option<String>,
    pub digest_verified: bool,
}

/// A fully resolved, approval-bound plan for one managed AppImage install.
///
/// Produced by [`resolve_download_plan`], which performs the read-only
/// release-metadata fetch and the deterministic release/asset selection but
/// **creates nothing**. An approved plan binds the exact release tag and the
/// exact asset URL; [`download_and_install_resolved`] consumes it verbatim
/// and never re-resolves `latest` after approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct EmulatorDownloadPlan {
    pub emulator_id: String,
    pub display_name: String,
    pub distribution: EmulatorDistribution,
    /// The official project name, for the confirmation panel.
    pub official_project: String,
    /// The official project URL (source project).
    pub project_url: String,
    /// The exact selected release tag - bound, never re-resolved.
    pub release_tag: String,
    /// The release's human name, when the metadata carried one.
    pub release_name: Option<String>,
    /// The exact selected asset file name.
    pub asset_name: String,
    /// The exact selected asset download URL (an allowlisted GitHub URL).
    pub asset_url: String,
    /// The normalized (64-hex, lowercase) upstream SHA-256, when the release
    /// metadata provided one. `None` means no upstream digest was published;
    /// the downloaded bytes are still ELF/AppImage-validated and hashed.
    pub expected_sha256: Option<String>,
    /// The raw upstream digest string as published, retained for the
    /// receipt/provenance.
    pub upstream_digest: Option<String>,
    /// The download's size in bytes as the release states it (shown only).
    pub asset_size: Option<u64>,
    /// Where the validated AppImage will be installed:
    /// `<root>/emulators/<id>/<installed_binary>`. Not created here.
    pub destination_path: PathBuf,
    /// The release-selection policy this plan was resolved under.
    pub selection_policy: ReleaseSelectionPolicy,
    /// Whether an EmuWiz-managed install already exists at the destination
    /// and this plan would replace it. A caller must obtain explicit
    /// confirmation for a replacement.
    pub replaces_existing_managed: bool,
}

/// Resolve the exact release + asset for one managed emulator, **read-only**.
///
/// Fetches the official release metadata and applies the deterministic
/// release / x86_64-AppImage selection, then computes the destination path
/// and whether an EmuWiz-managed install is already there. It creates no
/// file, writes nothing, sets no permissions, and replaces nothing.
pub fn resolve_download_plan(
    root: &Path,
    spec: &EmulatorDownloadSpec,
    transport: &dyn EmulatorDownloadTransport,
    options: &EmulatorDownloadOptions,
) -> Result<EmulatorDownloadPlan, DownloadError> {
    if spec.distribution != EmulatorDistribution::GithubAppImage {
        return Err(DownloadError::Unsupported(
            "this emulator does not have an automated AppImage download lane".into(),
        ));
    }
    let release_url = spec.github_api_url.ok_or_else(|| {
        DownloadError::Unsupported("this emulator has no official release metadata URL".into())
    })?;
    if options
        .cancellation
        .as_ref()
        .is_some_and(EmulatorDownloadCancellation::is_cancelled)
    {
        report(
            options,
            EmulatorDownloadProgressPhase::Cancelled,
            None,
            None,
            0,
            None,
        );
        return Err(DownloadError::Cancelled);
    }
    report(
        options,
        EmulatorDownloadProgressPhase::ResolvingRelease,
        None,
        None,
        0,
        None,
    );
    ensure_not_cancelled(options)?;
    let release = fetch_release_metadata(release_url, spec, transport, options)?;
    let release = select_release(std::slice::from_ref(&release), options.release_policy)?;
    report(
        options,
        EmulatorDownloadProgressPhase::SelectingAsset,
        Some(&release.tag_name),
        None,
        0,
        None,
    );
    ensure_not_cancelled(options)?;
    let asset = select_x86_64_asset(spec, &release.assets)?;
    let expected_sha256 = asset
        .digest
        .as_deref()
        .map(normalize_sha256_digest)
        .transpose()?;
    let destination_path = managed_appimage_destination(root, spec);
    let replaces_existing_managed = matches!(
        fs::symlink_metadata(&destination_path),
        Ok(metadata) if metadata.is_file() && !metadata.file_type().is_symlink()
    ) && destination_path.parent().is_some_and(is_emuwiz_managed);
    Ok(EmulatorDownloadPlan {
        emulator_id: spec.id.to_string(),
        display_name: spec.display_name.to_string(),
        distribution: spec.distribution,
        official_project: spec.official_project.to_string(),
        project_url: spec.project_url.to_string(),
        release_tag: release.tag_name,
        release_name: release.name,
        asset_name: asset.name,
        asset_url: asset.download_url,
        expected_sha256,
        upstream_digest: asset.digest,
        asset_size: asset.size,
        destination_path,
        selection_policy: options.release_policy,
        replaces_existing_managed,
    })
}

/// The destination path a managed AppImage install writes to. Pure.
pub fn managed_appimage_destination(root: &Path, spec: &EmulatorDownloadSpec) -> PathBuf {
    root.join("emulators")
        .join(spec.id)
        .join(spec.installed_binary)
}

/// Download, validate, and atomically install the exact asset an approved
/// [`EmulatorDownloadPlan`] names.
///
/// This consumes the plan verbatim: it never fetches release metadata,
/// never calls `select_release`, and never re-resolves `latest`. Every
/// existing safety property is preserved - HTTPS-only allowlisted transport,
/// redirect rules, size bounds, streaming, cancellation, ELF/AppImage
/// validation, checksum verification against `plan.expected_sha256`, atomic
/// replacement, executable mode, `install.json` provenance, and temp-file
/// cleanup on any failure.
pub fn download_and_install_resolved(
    root: &Path,
    plan: &EmulatorDownloadPlan,
    transport: &dyn EmulatorDownloadTransport,
    options: &EmulatorDownloadOptions,
) -> Result<EmulatorDownloadReceipt, DownloadError> {
    if plan.distribution != EmulatorDistribution::GithubAppImage || is_link_only(&plan.emulator_id)
    {
        return Err(DownloadError::Unsupported(
            "this plan is not an automated AppImage install".into(),
        ));
    }
    let spec = emulator_download_spec(&plan.emulator_id).ok_or_else(|| {
        DownloadError::Unsupported("plan names an emulator that is not in the catalogue".into())
    })?;
    if plan.destination_path != managed_appimage_destination(root, spec) {
        return Err(DownloadError::Unsupported(
            "plan destination does not match this install root; re-resolve the plan".into(),
        ));
    }
    if options
        .cancellation
        .as_ref()
        .is_some_and(EmulatorDownloadCancellation::is_cancelled)
    {
        report(
            options,
            EmulatorDownloadProgressPhase::Cancelled,
            None,
            None,
            0,
            None,
        );
        return Err(DownloadError::Cancelled);
    }

    let release = SelectedRelease {
        tag_name: plan.release_tag.clone(),
        asset_name: plan.asset_name.clone(),
        asset_url: plan.asset_url.clone(),
        expected_digest: plan.expected_sha256.clone(),
        upstream_digest: plan.upstream_digest.clone(),
    };

    let directory = prepare_install_directory(root, spec)?;
    let temporary = create_download_temporary(&directory, spec.installed_binary)?;
    let result = (|| {
        ensure_not_cancelled(options)?;
        let mut output = OpenOptions::new()
            .append(true)
            .open(&temporary)
            .map_err(io_error)?;
        report(
            options,
            EmulatorDownloadProgressPhase::Downloading,
            Some(&release.tag_name),
            Some(&release.asset_name),
            0,
            None,
        );
        let response = download_with_redirects(
            &release.asset_url,
            spec,
            EndpointKind::Asset,
            transport,
            &mut output,
            options,
        )?;
        output.sync_all().map_err(io_error)?;
        drop(output);
        if response.bytes_received == 0 {
            return Err(DownloadError::InvalidAsset(
                "asset response contained no bytes".into(),
            ));
        }
        report(
            options,
            EmulatorDownloadProgressPhase::Validating,
            Some(&release.tag_name),
            Some(&release.asset_name),
            response.bytes_received,
            response.content_length,
        );
        ensure_not_cancelled(options)?;
        let validation = validate_appimage_file(&temporary)?;
        if validation.size_bytes != response.bytes_received {
            return Err(DownloadError::TruncatedTransfer {
                expected: response.bytes_received,
                received: validation.size_bytes,
            });
        }
        if let Some(expected) = release.expected_digest.as_deref()
            && !expected.eq_ignore_ascii_case(&validation.sha256)
        {
            return Err(DownloadError::ChecksumMismatch {
                expected: expected.to_string(),
                actual: validation.sha256,
            });
        }
        report(
            options,
            EmulatorDownloadProgressPhase::Installing,
            Some(&release.tag_name),
            Some(&release.asset_name),
            validation.size_bytes,
            Some(validation.size_bytes),
        );
        ensure_not_cancelled(options)?;
        let destination = install_validated_file(
            &directory,
            spec,
            &temporary,
            &validation.sha256,
            &release.tag_name,
            release.expected_digest.as_deref(),
        )?;
        report(
            options,
            EmulatorDownloadProgressPhase::Complete,
            Some(&release.tag_name),
            Some(&release.asset_name),
            validation.size_bytes,
            Some(validation.size_bytes),
        );
        Ok(EmulatorDownloadReceipt {
            emulator_id: spec.id.to_string(),
            release_tag: release.tag_name,
            asset_name: release.asset_name,
            installed_path: destination,
            sha256: validation.sha256,
            upstream_digest: release.upstream_digest,
            digest_verified: release.expected_digest.is_some(),
        })
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
        if matches!(result, Err(DownloadError::Cancelled)) {
            report(
                options,
                EmulatorDownloadProgressPhase::Cancelled,
                None,
                None,
                0,
                None,
            );
        }
    }
    result
}

/// Backward-compatible one-shot: [`resolve_download_plan`] then
/// [`download_and_install_resolved`]. Existing callers keep working; the
/// plan step is not separately approvable through this entry point.
pub fn download_and_install_appimage(
    root: &Path,
    spec: &EmulatorDownloadSpec,
    transport: &dyn EmulatorDownloadTransport,
    options: &EmulatorDownloadOptions,
) -> Result<EmulatorDownloadReceipt, DownloadError> {
    let plan = resolve_download_plan(root, spec, transport, options)?;
    download_and_install_resolved(root, &plan, transport, options)
}

/// The exact release/asset an approved plan (or the one-shot path) is bound
/// to, threaded through the download/validate/install closure so it can
/// never be re-resolved mid-flight.
#[derive(Debug, Clone)]
struct SelectedRelease {
    tag_name: String,
    asset_name: String,
    asset_url: String,
    expected_digest: Option<String>,
    upstream_digest: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileValidation {
    size_bytes: u64,
    sha256: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EndpointKind {
    Metadata,
    Asset,
}

fn fetch_release_metadata(
    url: &str,
    spec: &EmulatorDownloadSpec,
    transport: &dyn EmulatorDownloadTransport,
    options: &EmulatorDownloadOptions,
) -> Result<EmulatorRelease, DownloadError> {
    validate_endpoint_url(url, spec, EndpointKind::Metadata, true)?;
    let mut bytes = Vec::new();
    let response = download_with_redirects(
        url,
        spec,
        EndpointKind::Metadata,
        transport,
        &mut bytes,
        options,
    )?;
    if response.bytes_received == 0 {
        return Err(DownloadError::InvalidRelease(
            "release metadata response was empty".into(),
        ));
    }
    serde_json::from_slice(&bytes).map_err(|error| {
        DownloadError::InvalidRelease(format!("release metadata is invalid: {error}"))
    })
}

fn download_with_redirects(
    initial_url: &str,
    spec: &EmulatorDownloadSpec,
    kind: EndpointKind,
    transport: &dyn EmulatorDownloadTransport,
    destination: &mut dyn Write,
    options: &EmulatorDownloadOptions,
) -> Result<EmulatorHttpResponse, DownloadError> {
    let maximum = match kind {
        EndpointKind::Metadata => MAX_RELEASE_METADATA_BYTES as u64,
        EndpointKind::Asset => MAX_DOWNLOAD_BYTES as u64,
    };
    let arrived = |received: u64, total: Option<u64>| {
        report(
            options,
            EmulatorDownloadProgressPhase::Downloading,
            None,
            None,
            received,
            total,
        );
    };
    let mut current = initial_url.to_string();
    let mut visited = HashSet::new();
    for redirect_count in 0..=MAX_REDIRECTS {
        ensure_not_cancelled(options)?;
        validate_endpoint_url(&current, spec, kind, redirect_count == 0)?;
        if !visited.insert(current.clone()) {
            return Err(DownloadError::RedirectRejected(
                "redirect loop detected".into(),
            ));
        }
        let response = transport.get(
            &current,
            maximum,
            destination,
            EmulatorTransferContext {
                cancellation: options.cancellation.as_ref(),
                // Only the file itself: the look-up before it is not a download.
                progress: matches!(kind, EndpointKind::Asset)
                    .then_some(&arrived as &dyn Fn(u64, Option<u64>)),
            },
        )?;
        if (300..400).contains(&response.status) {
            if response.bytes_received != 0 {
                return Err(DownloadError::RedirectRejected(
                    "redirect response unexpectedly contained a body".into(),
                ));
            }
            if redirect_count == MAX_REDIRECTS {
                return Err(DownloadError::RedirectLimit);
            }
            let location = response.location.ok_or_else(|| {
                DownloadError::RedirectRejected("redirect omitted Location".into())
            })?;
            let base = url::Url::parse(&current)
                .map_err(|error| DownloadError::RedirectRejected(error.to_string()))?;
            current = base
                .join(&location)
                .map_err(|error| DownloadError::RedirectRejected(error.to_string()))?
                .to_string();
            continue;
        }
        if !(200..300).contains(&response.status) {
            return Err(DownloadError::HttpStatus(response.status));
        }
        if let Some(expected) = response.content_length
            && expected != response.bytes_received
        {
            return Err(DownloadError::TruncatedTransfer {
                expected,
                received: response.bytes_received,
            });
        }
        return Ok(response);
    }
    Err(DownloadError::RedirectLimit)
}

fn validate_endpoint_url(
    value: &str,
    spec: &EmulatorDownloadSpec,
    kind: EndpointKind,
    initial: bool,
) -> Result<(), DownloadError> {
    let url = url::Url::parse(value)
        .map_err(|error| DownloadError::RedirectRejected(format!("invalid URL: {error}")))?;
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(DownloadError::RedirectRejected(
            "emulator downloads require HTTPS URLs without credentials or fragments".into(),
        ));
    }
    let host = url.host_str().unwrap_or_default();
    match kind {
        EndpointKind::Metadata => {
            if host != "api.github.com" || (initial && spec.github_api_url != Some(value)) {
                return Err(DownloadError::RedirectRejected(
                    "release metadata URL is outside the GitHub API allowlist".into(),
                ));
            }
        }
        EndpointKind::Asset => {
            let project_path = url::Url::parse(spec.project_url)
                .ok()
                .map(|project| project.path().trim_end_matches('/').to_string());
            let initial_project = project_path
                .is_some_and(|path| url.path().starts_with(&format!("{path}/releases/")));
            let allowed_redirect_host = matches!(
                host,
                "github.com"
                    | "objects.githubusercontent.com"
                    | "release-assets.githubusercontent.com"
                    | "githubusercontent.com"
            );
            if (initial && (host != "github.com" || !initial_project))
                || (!initial && host == "github.com" && !initial_project)
                || (!initial && !allowed_redirect_host)
            {
                return Err(DownloadError::RedirectRejected(
                    "asset URL is outside the official GitHub download allowlist".into(),
                ));
            }
        }
    }
    Ok(())
}

fn report(
    options: &EmulatorDownloadOptions,
    phase: EmulatorDownloadProgressPhase,
    release_tag: Option<&str>,
    asset_name: Option<&str>,
    bytes_received: u64,
    total_bytes: Option<u64>,
) {
    if let Some(reporter) = &options.progress {
        reporter.report(EmulatorDownloadProgress {
            phase,
            release_tag: release_tag.map(str::to_string),
            asset_name: asset_name.map(str::to_string),
            bytes_received,
            total_bytes,
        });
    }
}

fn ensure_not_cancelled(options: &EmulatorDownloadOptions) -> Result<(), DownloadError> {
    if options
        .cancellation
        .as_ref()
        .is_some_and(EmulatorDownloadCancellation::is_cancelled)
    {
        Err(DownloadError::Cancelled)
    } else {
        Ok(())
    }
}

pub fn select_x86_64_asset(
    spec: &EmulatorDownloadSpec,
    assets: &[ReleaseAsset],
) -> Result<ReleaseAsset, DownloadError> {
    if spec.distribution != EmulatorDistribution::GithubAppImage {
        return Err(DownloadError::Unsupported(
            "this emulator is not distributed through the automated AppImage lane".into(),
        ));
    }
    let prefix = spec.asset_prefix.ok_or_else(|| {
        DownloadError::Unsupported("no deterministic asset rule is configured".into())
    })?;
    let matches: Vec<_> = assets
        .iter()
        .filter(|asset| {
            let lower = asset.name.to_ascii_lowercase();
            asset.name.starts_with(prefix)
                && (lower.ends_with(".appimage") || lower.ends_with(".appimage.x86_64"))
                && (lower.contains("x86_64") || lower.contains("x64"))
                && ![
                    "arm", "aarch64", "debug", "dbg", "zsync", "checksum", "sha256",
                ]
                .iter()
                .any(|bad| lower.contains(bad))
        })
        .cloned()
        .collect();
    if matches.len() != 1 {
        return Err(DownloadError::InvalidAsset(format!(
            "expected exactly one deterministic Linux x86_64 asset, found {}",
            matches.len()
        )));
    }
    let asset = matches.into_iter().next().expect("checked one match");
    let url = url::Url::parse(&asset.download_url)
        .map_err(|_| DownloadError::InvalidAsset("asset URL is malformed".into()))?;
    let project_path = url::Url::parse(spec.project_url)
        .ok()
        .map(|project| project.path().trim_end_matches('/').to_string());
    if url.scheme() != "https"
        || url.host_str() != Some("github.com")
        || project_path.is_none_or(|path| !url.path().starts_with(&format!("{path}/releases/")))
    {
        return Err(DownloadError::InvalidAsset(
            "asset URL is not an allowlisted HTTPS GitHub host".into(),
        ));
    }
    Ok(asset)
}

fn normalize_sha256_digest(value: &str) -> Result<String, DownloadError> {
    let digest = value
        .strip_prefix("sha256:")
        .or_else(|| value.strip_prefix("sha256="))
        .unwrap_or(value)
        .trim();
    if digest.len() != 64 || !digest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(DownloadError::InvalidDigest(format!(
            "upstream digest is not a valid SHA-256 value: {value}"
        )));
    }
    Ok(digest.to_ascii_lowercase())
}

fn validate_appimage_file(path: &Path) -> Result<FileValidation, DownloadError> {
    let metadata = fs::symlink_metadata(path).map_err(io_error)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(DownloadError::InvalidAsset(
            "downloaded AppImage path is not a regular file".into(),
        ));
    }
    if metadata.len() > MAX_DOWNLOAD_BYTES as u64 {
        return Err(DownloadError::TooLarge);
    }
    if metadata.len() < MIN_APPIMAGE_BYTES as u64 {
        return Err(DownloadError::TooSmall);
    }
    let mut file = File::open(path).map_err(io_error)?;
    let mut header = [0u8; 4];
    file.read_exact(&mut header).map_err(io_error)?;
    if header != *b"\x7fELF" {
        return Err(DownloadError::InvalidImage);
    }
    let mut hash = Sha256::new();
    hash.update(header);
    let mut buffer = [0u8; DOWNLOAD_CHUNK_BYTES];
    let mut read_bytes = 0u64;
    loop {
        let count = file.read(&mut buffer).map_err(io_error)?;
        if count == 0 {
            break;
        }
        read_bytes = read_bytes.saturating_add(count as u64);
        hash.update(&buffer[..count]);
    }
    Ok(FileValidation {
        size_bytes: read_bytes.saturating_add(4),
        sha256: hex_digest(hash),
    })
}

fn hex_digest(hash: Sha256) -> String {
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn prepare_install_directory(
    root: &Path,
    spec: &EmulatorDownloadSpec,
) -> Result<PathBuf, DownloadError> {
    ensure_directory(root)?;
    let emulators = root.join("emulators");
    ensure_directory(&emulators)?;
    let directory = emulators.join(spec.id);
    ensure_directory(&directory)?;
    Ok(directory)
}

fn ensure_directory(path: &Path) -> Result<(), DownloadError> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_dir() => {
            Err(DownloadError::Unsupported(format!(
                "installation path is not a real directory: {}",
                path.display()
            )))
        }
        Ok(_) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir(path).map_err(io_error)
        }
        Err(error) => Err(io_error(error)),
    }
}

fn create_download_temporary(directory: &Path, binary: &str) -> Result<PathBuf, DownloadError> {
    for nonce in 0..100u16 {
        let path = directory.join(format!(".{binary}.download-{}-{nonce}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(io_error(error)),
        }
    }
    Err(DownloadError::Io(
        "could not allocate a unique emulator download temporary file".into(),
    ))
}

/// Finishes an install that was cut short between its two renames.
///
/// `install_validated_file` renames the verified program into place and then
/// renames its provenance (`install.json`). A crash between the two leaves the
/// new program with no current `install.json`, which a later install would
/// treat as somebody else's program and refuse to touch (and "Clear this
/// note" in bulk setup must never be able to cause that). The provenance is
/// written and synced *before* the first rename, so it is still there under
/// its temporary name. It is adopted only when the program on disk really has
/// the SHA-256 it records; otherwise nothing is changed. Leftovers that do not
/// match are removed only if they are EmuWiz's own temporary names.
fn adopt_interrupted_install(directory: &Path, spec: &EmulatorDownloadSpec) -> bool {
    let prefix = format!(".install-{}.json-", spec.id);
    let Ok(entries) = fs::read_dir(directory) else {
        return false;
    };
    let leftovers: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with(&prefix))
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        // A leftover whose process (any EmuWiz, including this one) is still
        // running belongs to an install in progress: not ours to touch.
        .filter(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            !name[prefix.len()..]
                .parse::<u32>()
                .is_ok_and(|pid| Path::new(&format!("/proc/{pid}")).exists())
        })
        .map(|e| e.path())
        .collect();
    if leftovers.is_empty() {
        return false;
    }
    let destination = directory.join(spec.installed_binary);
    let on_disk = fs::symlink_metadata(&destination)
        .ok()
        .filter(|m| m.is_file() && !m.file_type().is_symlink())
        .and_then(|_| {
            let mut file = fs::File::open(&destination).ok()?;
            let mut hash = Sha256::new();
            let mut chunk = [0u8; 64 * 1024];
            loop {
                let read = file.read(&mut chunk).ok()?;
                if read == 0 {
                    break;
                }
                hash.update(&chunk[..read]);
            }
            Some(
                hash.finalize()
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>(),
            )
        });
    let mut adopted = false;
    for leftover in leftovers {
        let matches = on_disk.as_ref().is_some_and(|digest| {
            fs::read(&leftover)
                .ok()
                .and_then(|b| serde_json::from_slice::<InstallProvenance>(&b).ok())
                .is_some_and(|p| {
                    p.emulator == spec.id
                        && p.installed_path == spec.installed_binary
                        && &p.sha256 == digest
                })
        });
        if matches && !adopted {
            adopted = fs::rename(&leftover, directory.join("install.json")).is_ok();
        } else {
            let _ = fs::remove_file(&leftover);
        }
    }
    adopted
}

fn install_validated_file(
    directory: &Path,
    spec: &EmulatorDownloadSpec,
    temporary: &Path,
    sha256: &str,
    release_tag: &str,
    upstream_digest: Option<&str>,
) -> Result<PathBuf, DownloadError> {
    let destination = directory.join(spec.installed_binary);
    // A crash between the two renames below leaves the new program in place
    // and its provenance beside it, not yet renamed: finish that first.
    adopt_interrupted_install(directory, spec);
    match fs::symlink_metadata(&destination) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            return Err(DownloadError::Unsupported(
                "existing emulator destination is not a regular file".into(),
            ));
        }
        Ok(_) if !is_emuwiz_managed(directory) => {
            return Err(DownloadError::Unsupported(
                "an existing installation is not marked EmuWiz-managed; it was left untouched"
                    .into(),
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(io_error(error)),
    }
    let provenance = InstallProvenance {
        emulator: spec.id.to_string(),
        version: release_tag.to_string(),
        official_source: spec.project_url.to_string(),
        installed_path: spec.installed_binary.to_string(),
        sha256: sha256.to_string(),
        upstream_digest: upstream_digest.map(str::to_string),
    };
    let provenance_bytes = serde_json::to_vec_pretty(&provenance)
        .map_err(|error| DownloadError::Io(error.to_string()))?;
    let provenance_temporary =
        directory.join(format!(".install-{}.json-{}", spec.id, std::process::id()));
    let mut metadata_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&provenance_temporary)
        .map_err(io_error)?;
    if let Err(error) = metadata_file
        .write_all(&provenance_bytes)
        .and_then(|_| metadata_file.sync_all())
    {
        let _ = fs::remove_file(&provenance_temporary);
        return Err(io_error(error));
    }
    drop(metadata_file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(temporary, fs::Permissions::from_mode(0o755)).map_err(io_error)?;
    }
    fs::rename(temporary, &destination).map_err(|error| {
        let _ = fs::remove_file(&provenance_temporary);
        io_error(error)
    })?;
    if let Err(error) = fs::rename(&provenance_temporary, directory.join("install.json")) {
        let _ = fs::remove_file(&provenance_temporary);
        return Err(io_error(error));
    }
    Ok(destination)
}

pub fn validate_appimage(bytes: &[u8]) -> Result<String, DownloadError> {
    if bytes.len() > MAX_DOWNLOAD_BYTES {
        return Err(DownloadError::TooLarge);
    }
    if bytes.len() < MIN_APPIMAGE_BYTES {
        return Err(DownloadError::TooSmall);
    }
    if !bytes.starts_with(b"\x7fELF") {
        return Err(DownloadError::InvalidImage);
    }
    Ok(sha256_hex(bytes))
}

pub fn install_appimage_at(
    root: &Path,
    spec: &EmulatorDownloadSpec,
    bytes: &[u8],
    expected_digest: Option<&str>,
) -> Result<PathBuf, DownloadError> {
    let digest = validate_appimage(bytes)?;
    if let Some(expected) =
        expected_digest.map(|value| value.strip_prefix("sha256:").unwrap_or(value))
        && !expected.eq_ignore_ascii_case(&digest)
    {
        return Err(DownloadError::ChecksumMismatch {
            expected: expected.to_string(),
            actual: digest,
        });
    }
    let directory = prepare_install_directory(root, spec)?;
    adopt_interrupted_install(&directory, spec);
    let destination = directory.join(spec.installed_binary);
    if let Ok(metadata) = fs::symlink_metadata(&destination) {
        if metadata.file_type().is_symlink() || !metadata.is_file() {
            return Err(DownloadError::Unsupported(
                "existing emulator destination is not a regular file".into(),
            ));
        }
        if !is_emuwiz_managed(&directory) {
            return Err(DownloadError::Unsupported(
                "an existing installation is not marked EmuWiz-managed; it was left untouched"
                    .into(),
            ));
        }
    }
    let temporary = directory.join(format!(".{}.download", spec.installed_binary));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temporary)
        .map_err(io_error)?;
    if let Err(error) = file.write_all(bytes).and_then(|_| file.sync_all()) {
        let _ = fs::remove_file(&temporary);
        return Err(io_error(error));
    }
    drop(file);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o755)).map_err(io_error)?;
    }
    fs::rename(&temporary, &destination).map_err(|error| {
        let _ = fs::remove_file(&temporary);
        io_error(error)
    })?;
    let provenance = InstallProvenance {
        emulator: spec.id.to_string(),
        version: "release asset".to_string(),
        official_source: spec.project_url.to_string(),
        installed_path: spec.installed_binary.to_string(),
        sha256: digest,
        upstream_digest: None,
    };
    let provenance_bytes = serde_json::to_vec_pretty(&provenance)
        .map_err(|error| DownloadError::Io(error.to_string()))?;
    fs::write(directory.join("install.json"), provenance_bytes).map_err(io_error)?;
    Ok(destination)
}

#[derive(Debug, Serialize, Deserialize)]
struct InstallProvenance {
    emulator: String,
    version: String,
    official_source: String,
    installed_path: String,
    sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    upstream_digest: Option<String>,
}

fn is_emuwiz_managed(directory: &Path) -> bool {
    fs::symlink_metadata(directory.join("install.json"))
        .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
}

/// Bounded, read-only check for a successfully EmuWiz-managed AppImage
/// install of `spec` under `root` (`<root>/emulators/<id>/<binary>`).
///
/// Returns the binary path only when **all** of these hold, checked by a
/// fixed number of `symlink_metadata` calls with no directory traversal:
///
/// * `spec` is an automated AppImage lane emulator;
/// * `<root>/emulators/<id>/install.json` is a regular, non-symlink file
///   (the managed-install provenance marker);
/// * `<root>/emulators/<id>/<binary>` is a regular, non-symlink file;
/// * that file has an executable mode bit set (Unix).
///
/// A managed install being present does **not** by itself mean the emulator
/// is launch-ready - that remains the readiness layer's decision.
pub fn managed_appimage_install(root: &Path, spec: &EmulatorDownloadSpec) -> Option<PathBuf> {
    // A link-only emulator is never fetched, but a managed copy that is
    // already there is still found.
    if spec.distribution != EmulatorDistribution::GithubAppImage && !is_link_only(spec.id) {
        return None;
    }
    let directory = root.join("emulators").join(spec.id);
    if !is_emuwiz_managed(&directory) {
        return None;
    }
    let binary = directory.join(spec.installed_binary);
    let metadata = fs::symlink_metadata(&binary).ok()?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return None;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return None;
        }
    }
    Some(binary)
}

fn io_error(error: io::Error) -> DownloadError {
    DownloadError::Io(error.to_string())
}

pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(bytes);
    hash.finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::Mutex;

    use super::*;

    fn spec() -> &'static EmulatorDownloadSpec {
        emulator_download_spec("pcsx2").unwrap()
    }

    fn image() -> Vec<u8> {
        let mut bytes = vec![0u8; MIN_APPIMAGE_BYTES];
        bytes[..4].copy_from_slice(b"\x7fELF");
        bytes
    }

    fn release(assets: Vec<ReleaseAsset>) -> EmulatorRelease {
        EmulatorRelease {
            tag_name: "v1.2.3".into(),
            name: Some("Stable release".into()),
            draft: false,
            prerelease: false,
            published_at: Some("2026-09-01T00:00:00Z".into()),
            assets,
        }
    }

    fn asset(digest: Option<String>) -> ReleaseAsset {
        ReleaseAsset {
            size: None,
            name: "pcsx2-x86_64.AppImage".into(),
            download_url:
                "https://github.com/PCSX2/pcsx2/releases/download/v1.2.3/pcsx2-x86_64.AppImage"
                    .into(),
            digest,
        }
    }

    fn metadata_response(release: &EmulatorRelease) -> MockResponse {
        let body = serde_json::to_vec(release).unwrap();
        MockResponse {
            status: 200,
            content_length: Some(body.len() as u64),
            location: None,
            body,
        }
    }

    fn asset_response(body: Vec<u8>) -> MockResponse {
        MockResponse {
            status: 200,
            content_length: Some(body.len() as u64),
            location: None,
            body,
        }
    }

    #[derive(Debug)]
    struct MockResponse {
        status: u16,
        content_length: Option<u64>,
        location: Option<String>,
        body: Vec<u8>,
    }

    struct MockTransport {
        responses: Mutex<VecDeque<MockResponse>>,
        calls: Mutex<Vec<String>>,
    }

    impl MockTransport {
        fn new(responses: Vec<MockResponse>) -> Self {
            Self {
                responses: Mutex::new(responses.into()),
                calls: Mutex::new(Vec::new()),
            }
        }

        fn calls(&self) -> Vec<String> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl EmulatorDownloadTransport for MockTransport {
        fn get(
            &self,
            url: &str,
            maximum_bytes: u64,
            destination: &mut dyn Write,
            context: EmulatorTransferContext<'_>,
        ) -> Result<EmulatorHttpResponse, DownloadError> {
            self.calls.lock().unwrap().push(url.to_string());
            if context
                .cancellation
                .is_some_and(EmulatorDownloadCancellation::is_cancelled)
            {
                return Err(DownloadError::Cancelled);
            }
            let response = self
                .responses
                .lock()
                .unwrap()
                .pop_front()
                .expect("mock response was not configured");
            if response
                .content_length
                .is_some_and(|length| length > maximum_bytes)
            {
                return Err(DownloadError::TooLarge);
            }
            if !(200..300).contains(&response.status) {
                return Ok(EmulatorHttpResponse {
                    status: response.status,
                    content_length: response.content_length,
                    location: response.location,
                    bytes_received: 0,
                });
            }
            if response.body.len() as u64 > maximum_bytes {
                return Err(DownloadError::TooLarge);
            }
            destination.write_all(&response.body).unwrap();
            Ok(EmulatorHttpResponse {
                status: response.status,
                content_length: response.content_length,
                location: response.location,
                bytes_received: response.body.len() as u64,
            })
        }
    }

    #[test]
    fn catalogue_has_one_entry_for_each_supported_emulator() {
        for id in [
            "retroarch",
            "dolphin",
            "pcsx2",
            "ppsspp",
            "rpcs3",
            "duckstation",
            "xemu",
            "scummvm",
            "shadps4",
            "flycast",
            "cemu",
            "rmg",
            "snes9x",
            "mgba",
        ] {
            assert!(emulator_download_spec(id).is_some(), "missing {id}");
        }
    }

    #[test]
    fn the_newer_appimage_emulators_resolve_to_exactly_one_linux_asset() {
        // Asset names as these projects publish them (checked by BigBrain's
        // release survey, 2026-12-17); a source tarball or ARM build beside
        // the AppImage must not make the choice ambiguous.
        for (id, repo, names) in [
            (
                "flycast",
                "flyinghead/flycast",
                &[
                    "flycast-x86_64-2.7.AppImage",
                    "flycast-aarch64-2.7.AppImage",
                ][..],
            ),
            (
                "cemu",
                "cemu-project/Cemu",
                &["Cemu-2.6-x86_64.AppImage", "Cemu-2.6-macos.dmg"][..],
            ),
            (
                "rmg",
                "Rosalie241/RMG",
                &[
                    "RMG-Portable-Linux64-v0.9.1.AppImage",
                    "RMG-Portable-Windows64-v0.9.1.zip",
                ][..],
            ),
            (
                "snes9x",
                "snes9xgit/snes9x",
                &["Snes9x-1.63-x86_64.AppImage", "snes9x-1.63-win32-x64.zip"][..],
            ),
            (
                "mgba",
                "mgba-emu/mgba",
                &["mGBA-0.10.5-appimage-x64.appimage", "mGBA-0.10.5-win64.7z"][..],
            ),
        ] {
            let spec = emulator_download_spec(id).unwrap();
            let assets: Vec<ReleaseAsset> = names
                .iter()
                .map(|name| ReleaseAsset {
                    size: None,
                    name: (*name).into(),
                    download_url: format!("https://github.com/{repo}/releases/download/x/{name}"),
                    digest: None,
                })
                .collect();
            let chosen = select_x86_64_asset(spec, &assets)
                .unwrap_or_else(|error| panic!("{id}: {error:?}"));
            assert_eq!(chosen.name, names[0], "{id}");
        }
    }

    #[test]
    fn asset_selection_rejects_wrong_architecture_and_unexpected_names() {
        let assets = vec![
            ReleaseAsset {
                size: None,
                name: "pcsx2-arm64.AppImage".into(),
                download_url:
                    "https://github.com/PCSX2/pcsx2/releases/download/x/pcsx2-arm64.AppImage".into(),
                digest: None,
            },
            ReleaseAsset {
                size: None,
                name: "pcsx2-debug-x86_64.AppImage".into(),
                download_url:
                    "https://github.com/PCSX2/pcsx2/releases/download/x/pcsx2-debug-x86_64.AppImage"
                        .into(),
                digest: None,
            },
        ];
        assert!(matches!(
            select_x86_64_asset(spec(), &assets),
            Err(DownloadError::InvalidAsset(_))
        ));
    }

    #[test]
    fn asset_selection_prefers_one_appimage_over_archives_but_refuses_ambiguity() {
        let mut app = asset(None);
        let mut archive = app.clone();
        archive.name = "pcsx2-x86_64.tar.xz".into();
        assert_eq!(
            select_x86_64_asset(spec(), &[app.clone(), archive]).unwrap(),
            app
        );
        app.name = "pcsx2-another-x86_64.AppImage".into();
        assert!(matches!(
            select_x86_64_asset(spec(), &[asset(None), app]),
            Err(DownloadError::InvalidAsset(_))
        ));
    }

    #[test]
    fn missing_linux_asset_is_refused_instead_of_using_an_archive_or_other_architecture() {
        let assets = vec![ReleaseAsset {
            size: None,
            name: "pcsx2-arm64.tar.xz".into(),
            download_url: "https://github.com/PCSX2/pcsx2/releases/download/v1/pcsx2-arm64.tar.xz"
                .into(),
            digest: None,
        }];
        assert!(matches!(
            select_x86_64_asset(spec(), &assets),
            Err(DownloadError::InvalidAsset(_))
        ));
    }

    #[test]
    fn release_selection_ignores_prereleases_and_drafts_when_stable_is_required() {
        let stable = release(vec![asset(None)]);
        let mut prerelease = stable.clone();
        prerelease.tag_name = "v1.3.0-rc1".into();
        prerelease.prerelease = true;
        let mut draft = stable.clone();
        draft.tag_name = "v1.4.0-draft".into();
        draft.draft = true;
        assert_eq!(
            select_release(
                &[stable.clone(), prerelease, draft],
                ReleaseSelectionPolicy::default()
            )
            .unwrap(),
            stable
        );
        assert!(matches!(
            select_release(
                &[stable, release(vec![asset(None)])],
                ReleaseSelectionPolicy::default()
            ),
            Err(DownloadError::AmbiguousRelease(_))
        ));
    }

    #[test]
    fn release_selection_can_explicitly_allow_one_prerelease() {
        let mut prerelease = release(vec![asset(None)]);
        prerelease.prerelease = true;
        assert_eq!(
            select_release(
                &[prerelease.clone()],
                ReleaseSelectionPolicy { stable_only: false }
            )
            .unwrap(),
            prerelease
        );
    }

    #[test]
    fn valid_asset_is_selected_only_from_allowlisted_https_hosts() {
        let assets = vec![ReleaseAsset {
            size: None,
            name: "pcsx2-x86_64.AppImage".into(),
            download_url:
                "https://github.com/PCSX2/pcsx2/releases/download/x/pcsx2-x86_64.AppImage".into(),
            digest: None,
        }];
        assert!(select_x86_64_asset(spec(), &assets).is_ok());
        let mut bad = assets;
        bad[0].download_url = "https://example.invalid/pcsx2-x86_64.AppImage".into();
        assert!(select_x86_64_asset(spec(), &bad).is_err());
    }

    #[test]
    fn metadata_uses_github_browser_download_url_shape() {
        let json = serde_json::to_string(&asset(None)).unwrap();
        assert!(json.contains("browser_download_url"));
        assert!(!json.contains("\"download_url\""));
    }

    #[test]
    fn invalid_and_oversized_downloads_fail_before_install() {
        assert_eq!(
            validate_appimage(b"not an appimage"),
            Err(DownloadError::TooSmall)
        );
        let mut bytes = image();
        bytes[0] = b'N';
        assert_eq!(validate_appimage(&bytes), Err(DownloadError::InvalidImage));
    }

    #[test]
    fn install_is_atomic_and_records_provenance() {
        let root = tempfile::tempdir().unwrap();
        let bytes = image();
        let destination = install_appimage_at(root.path(), spec(), &bytes, None).unwrap();
        assert!(destination.is_file());
        assert!(root.path().join("emulators/pcsx2/install.json").is_file());
        assert_eq!(std::fs::read(destination).unwrap(), bytes);
    }

    #[test]
    fn unmanaged_existing_install_is_never_overwritten() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("emulators/pcsx2");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(spec().installed_binary), b"user file").unwrap();
        assert!(matches!(
            install_appimage_at(root.path(), spec(), &image(), None),
            Err(DownloadError::Unsupported(_))
        ));
        assert_eq!(
            std::fs::read(directory.join(spec().installed_binary)).unwrap(),
            b"user file"
        );
    }

    /// A crash between the two renames of an install: the new program is in
    /// place and its provenance is still under its temporary name.
    #[test]
    fn a_crash_between_the_two_renames_is_finished_by_the_next_install() {
        let root = tempfile::tempdir().unwrap();
        let first = install_appimage_at(root.path(), spec(), &image(), None).unwrap();
        let directory = first.parent().unwrap().to_path_buf();
        // Simulate the crash: provenance back under its temporary name.
        std::fs::rename(
            directory.join("install.json"),
            directory.join(format!(".install-{}.json-4294960", spec().id)),
        )
        .unwrap();
        assert!(!is_emuwiz_managed(&directory));
        // The next install does not refuse as "not ours"; it completes.
        install_appimage_at(root.path(), spec(), &image(), None).unwrap();
        assert!(directory.join("install.json").is_file());
        assert!(
            !std::fs::read_dir(&directory)
                .unwrap()
                .flatten()
                .any(|e| e.file_name().to_string_lossy().starts_with(".install-"))
        );
    }

    /// A user's own program with a stray temporary file that does not match
    /// it is still never touched.
    #[test]
    fn a_stray_temporary_provenance_does_not_make_a_users_file_ours() {
        let root = tempfile::tempdir().unwrap();
        let directory = root.path().join("emulators/pcsx2");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join(spec().installed_binary), b"user file").unwrap();
        std::fs::write(
            directory.join(format!(".install-{}.json-1", spec().id)),
            b"{}",
        )
        .unwrap();
        assert!(install_appimage_at(root.path(), spec(), &image(), None).is_err());
        assert_eq!(
            std::fs::read(directory.join(spec().installed_binary)).unwrap(),
            b"user file"
        );
    }

    #[test]
    fn streamed_transport_enforces_the_advertised_and_actual_limits() {
        let transport = MockTransport::new(vec![MockResponse {
            status: 200,
            content_length: Some(5),
            location: None,
            body: vec![1, 2, 3, 4, 5],
        }]);
        assert_eq!(
            transport
                .get(
                    "https://example.test/asset",
                    4,
                    &mut Vec::new(),
                    EmulatorTransferContext {
                        cancellation: None,
                        progress: None,
                    }
                )
                .unwrap_err(),
            DownloadError::TooLarge
        );
        let transport = MockTransport::new(vec![MockResponse {
            status: 200,
            content_length: None,
            location: None,
            body: vec![1, 2, 3, 4, 5],
        }]);
        assert_eq!(
            transport
                .get(
                    "https://example.test/asset",
                    4,
                    &mut Vec::new(),
                    EmulatorTransferContext {
                        cancellation: None,
                        progress: None,
                    }
                )
                .unwrap_err(),
            DownloadError::TooLarge
        );
    }

    #[test]
    fn successful_service_download_is_bounded_atomic_and_honest_about_missing_digest() {
        let root = tempfile::tempdir().unwrap();
        let body = image();
        let transport = MockTransport::new(vec![
            metadata_response(&release(vec![asset(None)])),
            asset_response(body.clone()),
        ]);
        let receipt = download_and_install_appimage(
            root.path(),
            spec(),
            &transport,
            &EmulatorDownloadOptions::default(),
        )
        .unwrap();
        assert_eq!(receipt.release_tag, "v1.2.3");
        assert_eq!(receipt.asset_name, "pcsx2-x86_64.AppImage");
        assert_eq!(receipt.upstream_digest, None);
        assert!(!receipt.digest_verified);
        assert_eq!(fs::read(&receipt.installed_path).unwrap(), body);
        assert!(root.path().join("emulators/pcsx2/install.json").is_file());
        assert_eq!(transport.calls().len(), 2);
        assert!(
            !root
                .path()
                .join("emulators/pcsx2")
                .read_dir()
                .unwrap()
                .any(|entry| entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("download-"))
        );
    }

    #[test]
    fn digest_mismatch_refuses_install_and_preserves_existing_file() {
        let root = tempfile::tempdir().unwrap();
        let original = image();
        let destination = install_appimage_at(root.path(), spec(), &original, None).unwrap();
        let mut different = image();
        different[42] = 1;
        let release = release(vec![asset(Some(format!(
            "sha256:{}",
            sha256_hex(&original)
        )))]);
        let transport =
            MockTransport::new(vec![metadata_response(&release), asset_response(different)]);
        assert!(matches!(
            download_and_install_appimage(
                root.path(),
                spec(),
                &transport,
                &EmulatorDownloadOptions::default()
            ),
            Err(DownloadError::ChecksumMismatch { .. })
        ));
        assert_eq!(fs::read(destination).unwrap(), original);
    }

    #[test]
    fn invalid_appimage_preserves_existing_install_and_leaves_no_partial() {
        let root = tempfile::tempdir().unwrap();
        let original = image();
        let destination = install_appimage_at(root.path(), spec(), &original, None).unwrap();
        let invalid = vec![b'N'; MIN_APPIMAGE_BYTES];
        let transport = MockTransport::new(vec![
            metadata_response(&release(vec![asset(None)])),
            asset_response(invalid),
        ]);
        assert_eq!(
            download_and_install_appimage(
                root.path(),
                spec(),
                &transport,
                &EmulatorDownloadOptions::default()
            )
            .unwrap_err(),
            DownloadError::InvalidImage
        );
        assert_eq!(fs::read(destination).unwrap(), original);
        assert!(
            !root
                .path()
                .join("emulators/pcsx2")
                .read_dir()
                .unwrap()
                .any(|entry| entry
                    .unwrap()
                    .file_name()
                    .to_string_lossy()
                    .contains("download-"))
        );
    }

    #[test]
    fn truncated_response_is_rejected_before_install() {
        let root = tempfile::tempdir().unwrap();
        let body = image();
        let mut response = asset_response(body);
        response.content_length = Some(MIN_APPIMAGE_BYTES as u64 + 1);
        let transport = MockTransport::new(vec![
            metadata_response(&release(vec![asset(None)])),
            response,
        ]);
        assert!(matches!(
            download_and_install_appimage(
                root.path(),
                spec(),
                &transport,
                &EmulatorDownloadOptions::default()
            ),
            Err(DownloadError::TruncatedTransfer { .. })
        ));
        assert!(!root.path().join("emulators/pcsx2/pcsx2.AppImage").exists());
    }

    #[test]
    fn unsafe_redirect_and_redirect_loop_are_refused() {
        let root = tempfile::tempdir().unwrap();
        let unsafe_redirect = MockTransport::new(vec![
            metadata_response(&release(vec![asset(None)])),
            MockResponse {
                status: 302,
                content_length: Some(0),
                location: Some("http://evil.test/asset".into()),
                body: Vec::new(),
            },
        ]);
        assert!(matches!(
            download_and_install_appimage(
                root.path(),
                spec(),
                &unsafe_redirect,
                &EmulatorDownloadOptions::default()
            ),
            Err(DownloadError::RedirectRejected(_))
        ));
        let loop_transport = MockTransport::new(vec![MockResponse {
            status: 302,
            content_length: Some(0),
            location: Some(spec().github_api_url.unwrap().into()),
            body: Vec::new(),
        }]);
        let mut bytes = Vec::new();
        assert!(matches!(
            download_with_redirects(
                spec().github_api_url.unwrap(),
                spec(),
                EndpointKind::Metadata,
                &loop_transport,
                &mut bytes,
                &EmulatorDownloadOptions::default()
            ),
            Err(DownloadError::RedirectRejected(_))
        ));
    }

    #[test]
    fn cancellation_emits_cancelled_and_never_creates_an_install() {
        let root = tempfile::tempdir().unwrap();
        let cancellation = EmulatorDownloadCancellation::default();
        cancellation.cancel();
        let phases = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&phases);
        let options = EmulatorDownloadOptions {
            cancellation: Some(cancellation),
            progress: Some(EmulatorDownloadProgressReporter::new(move |event| {
                observed.lock().unwrap().push(event.phase);
            })),
            ..Default::default()
        };
        assert_eq!(
            download_and_install_appimage(
                root.path(),
                spec(),
                &MockTransport::new(Vec::new()),
                &options
            )
            .unwrap_err(),
            DownloadError::Cancelled
        );
        assert_eq!(
            *phases.lock().unwrap(),
            vec![EmulatorDownloadProgressPhase::Cancelled]
        );
        assert!(!root.path().join("emulators").exists());
    }

    /// Sends its body through the same copy loop as the real transport.
    struct PiecewiseTransport(MockTransport);
    impl EmulatorDownloadTransport for PiecewiseTransport {
        fn get(
            &self,
            url: &str,
            maximum_bytes: u64,
            destination: &mut dyn Write,
            context: EmulatorTransferContext<'_>,
        ) -> Result<EmulatorHttpResponse, DownloadError> {
            let mut body = Vec::new();
            let mut response = self.0.get(url, maximum_bytes, &mut body, context)?;
            response.bytes_received = transfer_body(
                &mut body.as_slice(),
                destination,
                maximum_bytes,
                response.content_length,
                context,
            )?;
            Ok(response)
        }
    }

    /// Seen in the window on 2026-12-25: an installation said only "Working
    /// on it" for its whole length, because no byte was reported between the
    /// start of the download and its end.
    #[test]
    fn a_running_download_says_how_much_has_arrived_and_of_how_much() {
        let root = tempfile::tempdir().unwrap();
        let body = image();
        let size = body.len() as u64;
        let mut response = asset_response(body);
        response.content_length = Some(size);
        let events = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&events);
        let options = EmulatorDownloadOptions {
            progress: Some(EmulatorDownloadProgressReporter::new(move |event| {
                observed.lock().unwrap().push(event);
            })),
            ..Default::default()
        };
        download_and_install_appimage(
            root.path(),
            spec(),
            &PiecewiseTransport(MockTransport::new(vec![
                metadata_response(&release(vec![asset(None)])),
                response,
            ])),
            &options,
        )
        .unwrap();
        let events = events.lock().unwrap();
        let arrived: Vec<_> = events
            .iter()
            .filter(|event| {
                event.phase == EmulatorDownloadProgressPhase::Downloading
                    && event.bytes_received > 0
            })
            .collect();
        assert!(arrived.len() > 1, "{arrived:?}");
        assert!(arrived.len() <= 101, "{}", arrived.len());
        assert!(arrived.iter().all(|event| event.total_bytes == Some(size)));
        assert!(
            arrived
                .windows(2)
                .all(|pair| pair[0].bytes_received < pair[1].bytes_received)
        );
        assert_eq!(
            events.last().unwrap().phase,
            EmulatorDownloadProgressPhase::Complete
        );
    }

    #[test]
    fn progress_events_follow_resolution_selection_download_validation_installation() {
        let root = tempfile::tempdir().unwrap();
        let phases = Arc::new(Mutex::new(Vec::new()));
        let observed = Arc::clone(&phases);
        let options = EmulatorDownloadOptions {
            progress: Some(EmulatorDownloadProgressReporter::new(move |event| {
                observed.lock().unwrap().push(event.phase);
            })),
            ..Default::default()
        };
        download_and_install_appimage(
            root.path(),
            spec(),
            &MockTransport::new(vec![
                metadata_response(&release(vec![asset(None)])),
                asset_response(image()),
            ]),
            &options,
        )
        .unwrap();
        assert_eq!(
            *phases.lock().unwrap(),
            vec![
                EmulatorDownloadProgressPhase::ResolvingRelease,
                EmulatorDownloadProgressPhase::SelectingAsset,
                EmulatorDownloadProgressPhase::Downloading,
                EmulatorDownloadProgressPhase::Validating,
                EmulatorDownloadProgressPhase::Installing,
                EmulatorDownloadProgressPhase::Complete,
            ]
        );
    }

    #[test]
    fn duckstation_is_link_only_and_no_route_can_fetch_it() {
        let duck = emulator_download_spec("duckstation").unwrap();
        assert_eq!(duck.distribution, EmulatorDistribution::Manual);
        assert!(duck.github_api_url.is_none());
        assert!(is_link_only("DuckStation") && !is_link_only("pcsx2"));
        assert_eq!(official_page("duckstation"), Some(duck.project_url));
        let root = tempfile::tempdir().unwrap();
        // Resolving a plan, and selecting an asset, both refuse.
        let transport = MockTransport::new(Vec::new());
        assert!(
            resolve_download_plan(
                root.path(),
                duck,
                &transport,
                &EmulatorDownloadOptions::default()
            )
            .is_err()
        );
        assert!(select_x86_64_asset(duck, &[]).is_err());
        // A hand-built plan that claims to be an AppImage install still refuses.
        let mut plan = resolve_download_plan(
            root.path(),
            spec(),
            &MockTransport::new(vec![metadata_response(&release(vec![asset(None)]))]),
            &EmulatorDownloadOptions::default(),
        )
        .unwrap();
        plan.emulator_id = "duckstation".into();
        assert!(
            download_and_install_resolved(
                root.path(),
                &plan,
                &transport,
                &EmulatorDownloadOptions::default()
            )
            .is_err()
        );
        assert!(!root.path().join("emulators/duckstation").exists());
    }

    #[test]
    fn an_existing_managed_duckstation_is_still_found() {
        let root = tempfile::tempdir().unwrap();
        let duck = emulator_download_spec("duckstation").unwrap();
        let directory = root.path().join("emulators/duckstation");
        std::fs::create_dir_all(&directory).unwrap();
        let binary = directory.join(duck.installed_binary);
        std::fs::write(&binary, b"x").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        std::fs::write(directory.join("install.json"), b"{}").unwrap();
        assert_eq!(managed_appimage_install(root.path(), duck), Some(binary));
    }

    #[test]
    fn manual_emulators_have_no_automated_download_lane() {
        for id in ["dolphin", "scummvm", "shadps4", "duckstation"] {
            assert_eq!(
                emulator_download_spec(id).unwrap().distribution,
                EmulatorDistribution::Manual
            );
        }
    }

    // ------------------------------------------------------------------
    // Approval-bound plan / plan-bound executor
    // ------------------------------------------------------------------

    #[test]
    fn resolving_a_plan_performs_no_filesystem_mutation() {
        let root = tempfile::tempdir().unwrap();
        let transport = MockTransport::new(vec![metadata_response(&release(vec![asset(None)]))]);
        let plan = resolve_download_plan(
            root.path(),
            spec(),
            &transport,
            &EmulatorDownloadOptions::default(),
        )
        .unwrap();
        assert_eq!(plan.emulator_id, "pcsx2");
        assert_eq!(plan.release_tag, "v1.2.3");
        assert_eq!(plan.asset_name, "pcsx2-x86_64.AppImage");
        assert_eq!(
            plan.asset_url,
            "https://github.com/PCSX2/pcsx2/releases/download/v1.2.3/pcsx2-x86_64.AppImage"
        );
        assert_eq!(
            plan.destination_path,
            root.path().join("emulators/pcsx2/pcsx2.AppImage")
        );
        assert!(!plan.replaces_existing_managed);
        // Only the metadata call happened, and the root is still empty.
        assert_eq!(transport.calls().len(), 1);
        assert_eq!(root.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn approved_plan_binds_the_exact_release_and_asset_digest() {
        let root = tempfile::tempdir().unwrap();
        let bytes = image();
        let digest = format!("sha256:{}", sha256_hex(&bytes));
        let transport =
            MockTransport::new(vec![metadata_response(&release(vec![asset(Some(digest))]))]);
        let plan = resolve_download_plan(
            root.path(),
            spec(),
            &transport,
            &EmulatorDownloadOptions::default(),
        )
        .unwrap();
        assert_eq!(
            plan.expected_sha256.as_deref(),
            Some(sha256_hex(&bytes).as_str())
        );
        assert!(
            plan.upstream_digest
                .as_deref()
                .unwrap()
                .starts_with("sha256:")
        );

        // The executor consumes the plan verbatim: one call (asset only),
        // never a fresh metadata fetch.
        let install_transport = MockTransport::new(vec![asset_response(bytes.clone())]);
        let receipt = download_and_install_resolved(
            root.path(),
            &plan,
            &install_transport,
            &EmulatorDownloadOptions::default(),
        )
        .unwrap();
        assert_eq!(install_transport.calls(), vec![plan.asset_url.clone()]);
        assert_eq!(receipt.release_tag, "v1.2.3");
        assert_eq!(receipt.asset_name, "pcsx2-x86_64.AppImage");
        assert!(receipt.digest_verified);
        assert_eq!(fs::read(&receipt.installed_path).unwrap(), bytes);
    }

    #[test]
    fn executor_uses_the_plans_url_even_when_a_newer_release_would_resolve_differently() {
        let root = tempfile::tempdir().unwrap();
        let old_bytes = image();
        let plan = EmulatorDownloadPlan {
            asset_size: None,
            emulator_id: "pcsx2".into(),
            display_name: "PCSX2".into(),
            distribution: EmulatorDistribution::GithubAppImage,
            official_project: "PCSX2".into(),
            project_url: "https://github.com/PCSX2/pcsx2".into(),
            release_tag: "v1.2.3".into(),
            release_name: Some("Stable release".into()),
            asset_name: "pcsx2-x86_64.AppImage".into(),
            asset_url:
                "https://github.com/PCSX2/pcsx2/releases/download/v1.2.3/pcsx2-x86_64.AppImage"
                    .into(),
            expected_sha256: None,
            upstream_digest: None,
            destination_path: root.path().join("emulators/pcsx2/pcsx2.AppImage"),
            selection_policy: ReleaseSelectionPolicy::default(),
            replaces_existing_managed: false,
        };
        // Only an asset body is queued. If the executor re-resolved
        // `latest` it would try to fetch metadata first and panic on the
        // missing mock response.
        let transport = MockTransport::new(vec![asset_response(old_bytes.clone())]);
        let receipt = download_and_install_resolved(
            root.path(),
            &plan,
            &transport,
            &EmulatorDownloadOptions::default(),
        )
        .unwrap();
        assert_eq!(transport.calls(), vec![plan.asset_url]);
        assert_eq!(receipt.release_tag, "v1.2.3");
        assert_eq!(fs::read(&receipt.installed_path).unwrap(), old_bytes);
    }

    #[test]
    fn executor_rejects_a_plan_resolved_for_a_different_root() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let transport = MockTransport::new(vec![metadata_response(&release(vec![asset(None)]))]);
        let plan = resolve_download_plan(
            other.path(),
            spec(),
            &transport,
            &EmulatorDownloadOptions::default(),
        )
        .unwrap();
        assert!(matches!(
            download_and_install_resolved(
                root.path(),
                &plan,
                &MockTransport::new(Vec::new()),
                &EmulatorDownloadOptions::default(),
            ),
            Err(DownloadError::Unsupported(_))
        ));
    }

    #[test]
    fn plan_flags_an_existing_managed_install_for_replacement_confirmation() {
        let root = tempfile::tempdir().unwrap();
        install_appimage_at(root.path(), spec(), &image(), None).unwrap();
        let transport = MockTransport::new(vec![metadata_response(&release(vec![asset(None)]))]);
        let plan = resolve_download_plan(
            root.path(),
            spec(),
            &transport,
            &EmulatorDownloadOptions::default(),
        )
        .unwrap();
        assert!(plan.replaces_existing_managed);
    }

    #[test]
    fn resolved_executor_cancellation_leaves_nothing_behind() {
        let root = tempfile::tempdir().unwrap();
        let cancellation = EmulatorDownloadCancellation::default();
        cancellation.cancel();
        let options = EmulatorDownloadOptions {
            cancellation: Some(cancellation),
            ..Default::default()
        };
        let plan = EmulatorDownloadPlan {
            asset_size: None,
            emulator_id: "pcsx2".into(),
            display_name: "PCSX2".into(),
            distribution: EmulatorDistribution::GithubAppImage,
            official_project: "PCSX2".into(),
            project_url: "https://github.com/PCSX2/pcsx2".into(),
            release_tag: "v1.2.3".into(),
            release_name: None,
            asset_name: "pcsx2-x86_64.AppImage".into(),
            asset_url:
                "https://github.com/PCSX2/pcsx2/releases/download/v1.2.3/pcsx2-x86_64.AppImage"
                    .into(),
            expected_sha256: None,
            upstream_digest: None,
            destination_path: root.path().join("emulators/pcsx2/pcsx2.AppImage"),
            selection_policy: ReleaseSelectionPolicy::default(),
            replaces_existing_managed: false,
        };
        assert_eq!(
            download_and_install_resolved(
                root.path(),
                &plan,
                &MockTransport::new(Vec::new()),
                &options,
            )
            .unwrap_err(),
            DownloadError::Cancelled
        );
        assert!(!root.path().join("emulators/pcsx2/pcsx2.AppImage").exists());
    }

    #[test]
    fn managed_appimage_install_is_a_bounded_regular_file_plus_provenance_check() {
        let root = tempfile::tempdir().unwrap();
        // Nothing installed yet.
        assert!(managed_appimage_install(root.path(), spec()).is_none());
        // A real managed install is discovered.
        let destination = install_appimage_at(root.path(), spec(), &image(), None).unwrap();
        assert_eq!(
            managed_appimage_install(root.path(), spec()),
            Some(destination.clone())
        );
        // Remove the provenance marker: no longer considered managed.
        fs::remove_file(root.path().join("emulators/pcsx2/install.json")).unwrap();
        assert!(managed_appimage_install(root.path(), spec()).is_none());
        // A non-regular binary path (directory) is rejected even with the
        // marker present.
        fs::write(root.path().join("emulators/pcsx2/install.json"), b"{}").unwrap();
        fs::remove_file(&destination).unwrap();
        fs::create_dir(&destination).unwrap();
        assert!(managed_appimage_install(root.path(), spec()).is_none());
    }

    #[test]
    fn managed_appimage_install_ignores_manual_lane_emulators() {
        let root = tempfile::tempdir().unwrap();
        let dolphin = emulator_download_spec("dolphin").unwrap();
        assert!(managed_appimage_install(root.path(), dolphin).is_none());
    }
}
