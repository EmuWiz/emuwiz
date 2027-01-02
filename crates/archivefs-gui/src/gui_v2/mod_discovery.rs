//! Read-only ModDB page lookup for the Mods page.
//!
//! This only calls Core's `ModDbProvider` metadata path. It never follows a
//! download route, fetches a payload, extracts, installs or activates anything.
//! The page contacts moddb.com only when the user presses the explicit lookup
//! button; "Saved copy" never uses the network. Any package the user downloads
//! themselves goes through the existing "Add a mod you have" workflow.
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, TryRecvError},
    time::{SystemTime, UNIX_EPOCH},
};

use archivefs_core::{
    game_identity::GameIdentityReport,
    mod_provider::{
        ModAcquisitionMode, ModCompatibilityAssessment, ModCompatibilityLevel, ModProviderError,
    },
    moddb::{ModDbCacheState, ModDbPageRecord, ModDbProvider, ModDbTransport},
};
use eframe::egui;

use crate::ui::components as widgets;
use crate::ui::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Lookup {
    /// Contacts moddb.com (falls back to the saved copy, and says so).
    Network,
    /// Saved copy only; no network.
    SavedCopy,
}

type Outcome = Result<ModDbPageRecord, String>;

#[derive(Default)]
pub(super) struct State {
    url: String,
    task: Option<Receiver<Outcome>>,
    result: Option<Outcome>,
    /// The text-box value the shown result was requested with.
    result_url: String,
    requested: String,
    requested_mode: Option<Lookup>,
    result_mode: Option<Lookup>,
}

impl State {
    pub(super) fn poll(&mut self) -> bool {
        let Some(task) = &self.task else { return false };
        let outcome = match task.try_recv() {
            Ok(outcome) => outcome,
            Err(TryRecvError::Empty) => return false,
            Err(TryRecvError::Disconnected) => {
                Err("The ModDB lookup stopped before finishing. Nothing was changed.".into())
            }
        };
        self.task = None;
        self.result = Some(outcome);
        self.result_url = self.requested.clone();
        self.result_mode = self.requested_mode;
        true
    }

    fn start(&mut self, context: &egui::Context, mode: Lookup) {
        if self.task.is_some() {
            return;
        }
        let url = self.url.trim().to_string();
        self.requested = url.clone();
        self.requested_mode = Some(mode);
        let (sender, receiver) = mpsc::channel();
        self.task = Some(receiver);
        self.result = None;
        let context = context.clone();
        crate::gui_v2::backend::spawn_worker(move || {
            let outcome = cache_path().and_then(|path| {
                let provider = ModDbProvider::new()
                    .with_cache_path(path)
                    .map_err(|e| e.to_string())?;
                lookup(&provider, &url, mode)
            });
            let _ = sender.send(outcome);
            context.request_repaint();
        });
    }
}

fn cache_path() -> Result<PathBuf, String> {
    archivefs_core::app_dirs::data_dir()
        .map(|dir| dir.join("mod_discovery").join("moddb-cache.json"))
        .map_err(|e| format!("Could not locate EmuWiz's data folder: {e}"))
}

/// One lookup against the provided provider. Generic so tests use a fake
/// transport and never touch the network.
pub(super) fn lookup<T: ModDbTransport>(
    provider: &ModDbProvider<T>,
    url: &str,
    mode: Lookup,
) -> Outcome {
    let result = match mode {
        Lookup::Network => provider.inspect_url(url),
        Lookup::SavedCopy => provider.inspect_cached(url),
    };
    result.map_err(|e| match (mode, e) {
        (Lookup::SavedCopy, ModProviderError::ProviderUnavailable(_)) => {
            "There is no saved copy of this page yet.".to_string()
        }
        (_, e) => e.to_string(),
    })
}

/// Compatibility is only assessed against a game whose saved identity is
/// currently trustworthy; otherwise the caller passes `None`.
pub(super) fn assess(
    record: &ModDbPageRecord,
    identity: Option<(&GameIdentityReport, &str)>,
) -> Option<ModCompatibilityAssessment> {
    identity.map(|(report, title)| {
        record
            .result
            .game_evidence
            .assess_against(report, Some(title))
    })
}

/// What the Compatibility line says. A page that states no game and no
/// identity fact can never produce a positive result, whatever its tags say.
pub(super) fn compatibility_line(
    record: &ModDbPageRecord,
    identity: Option<(&GameIdentityReport, &str)>,
) -> String {
    let evidence = &record.result.game_evidence;
    if record.result.game_claim.is_none()
        && evidence.title_claim.is_none()
        && evidence.identity_facts.is_empty()
    {
        return "Not established: the page does not say which game it is for.".into();
    }
    compatibility_text(assess(record, identity).as_ref())
}

pub(super) fn compatibility_text(assessment: Option<&ModCompatibilityAssessment>) -> String {
    match assessment {
        None => "Not assessed: choose a game with a verified identity to compare against.".into(),
        Some(a) => {
            let head = match a.level {
                ModCompatibilityLevel::Verified => {
                    "Verified: the page's identity matches this game exactly"
                }
                ModCompatibilityLevel::Likely => {
                    "Possible: the platform matches, but nothing proves the game"
                }
                ModCompatibilityLevel::TitleOnly => {
                    "Title only: the page's title matches; this is not proof"
                }
                ModCompatibilityLevel::Unknown => "Unknown: no usable evidence either way",
                ModCompatibilityLevel::Conflicting => {
                    "Conflict: the page's identity does not match this game"
                }
            };
            if a.reasons.is_empty() {
                head.into()
            } else {
                format!("{head} ({})", a.reasons.join("; "))
            }
        }
    }
}

pub(super) fn acquisition_text(mode: ModAcquisitionMode) -> &'static str {
    match mode {
        ModAcquisitionMode::BrowserRequired => {
            "Download it yourself in your browser from ModDB. EmuWiz will not download it."
        }
        ModAcquisitionMode::ExternalHost => {
            "Hosted on another site. EmuWiz will not download it; check the host yourself."
        }
        ModAcquisitionMode::DirectPermitted => {
            "A direct link was reported, but EmuWiz does not download from this page."
        }
        ModAcquisitionMode::Unavailable => "No download is available from this page.",
        ModAcquisitionMode::Unsupported => "This kind of download is not supported.",
    }
}

pub(super) fn freshness_text(state: ModDbCacheState, age_secs: u64) -> String {
    let age = match age_secs {
        s if s < 120 => "just now".to_string(),
        s if s < 7200 => format!("{} minutes ago", s / 60),
        s if s < 172_800 => format!("{} hours ago", s / 3600),
        s => format!("{} days ago", s / 86_400),
    };
    match state {
        ModDbCacheState::Fresh => format!("Fetched from ModDB {age}."),
        ModDbCacheState::Stale => format!("Saved copy from {age}; it may be out of date."),
        ModDbCacheState::Offline => {
            format!("ModDB could not be reached. Showing the saved copy from {age}.")
        }
    }
}

/// A deliberate saved-copy request is not an outage: Core's "offline lookup
/// requested" warning is not shown for it.
pub(super) fn saved_copy_text(age_secs: u64) -> String {
    let fetched = freshness_text(ModDbCacheState::Stale, age_secs);
    let age = fetched
        .trim_start_matches("Saved copy from ")
        .split(';')
        .next()
        .unwrap_or_default();
    format!("Saved copy from {age} (no network was used); it may be out of date.")
}

fn size_text(bytes: u64) -> String {
    format!("{:.1} MiB ({bytes} bytes)", bytes as f64 / 1_048_576.0)
}

pub(super) fn show(
    ui: &mut egui::Ui,
    state: &mut State,
    identity: Option<(&GameIdentityReport, &str)>,
) {
    state.poll();
    widgets::card(ui, |ui| {
        ui.heading("Read about a mod on ModDB");
        ui.label("Paste a ModDB page address to read its details. Nothing is downloaded, installed or changed. EmuWiz contacts moddb.com only when you press \"Look up on ModDB\".");
        ui.horizontal_wrapped(|ui| {
            ui.add(
                egui::TextEdit::singleline(&mut state.url)
                    .hint_text("https://www.moddb.com/mods/…")
                    .desired_width(420.0),
            );
            let ready = state.task.is_none() && !state.url.trim().is_empty();
            if ui
                .add_enabled(ready, egui::Button::new("Look up on ModDB"))
                .on_hover_text("Contacts moddb.com to read this one page.")
                .clicked()
            {
                state.start(ui.ctx(), Lookup::Network);
            }
            if ui
                .add_enabled(ready, egui::Button::new("Saved copy (no network)"))
                .clicked()
            {
                state.start(ui.ctx(), Lookup::SavedCopy);
            }
        });
        if state.task.is_some() {
            ui.spinner();
            ui.label("Reading the page…");
        }
        let current = state.result_url == state.url.trim();
        if state.result.is_some() && !current && state.task.is_none() {
            ui.label(
                "The address changed since the last lookup. Look it up again to see its details.",
            );
        }
        match state.result.as_ref().filter(|_| current) {
            None => {}
            Some(Err(error)) => {
                ui.colored_label(
                    theme::warning(ui),
                    format!("Lookup did not complete: {error}"),
                );
                ui.label("Nothing was changed.");
            }
            Some(Ok(record)) => show_record(ui, record, identity, state.result_mode),
        }
    });
}

fn show_record(
    ui: &mut egui::Ui,
    record: &ModDbPageRecord,
    identity: Option<(&GameIdentityReport, &str)>,
    mode: Option<Lookup>,
) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    let result = &record.result;
    ui.separator();
    ui.strong(&result.title);
    let age = now.saturating_sub(record.retrieved_at_unix_secs);
    if mode == Some(Lookup::SavedCopy) {
        ui.label(saved_copy_text(age));
    } else {
        ui.label(freshness_text(record.cache_state, age));
        if let Some(warning) = &record.warning {
            ui.colored_label(theme::warning(ui), warning);
        }
    }
    if let Some(author) = &result.author_or_team {
        ui.label(format!("Author: {author}"));
    }
    if let Some(game) = &result.game_claim {
        ui.label(format!(
            "Says it is for: {game} (the page's claim, not verified)"
        ));
    }
    if !result.platform_claims.is_empty() {
        let names: Vec<String> = result
            .platform_claims
            .iter()
            .map(|p| format!("{p:?}"))
            .collect();
        ui.label(format!("Platform claims: {}", names.join(", ")));
    }
    if let Some(summary) = &result.summary {
        ui.label(summary);
    }
    ui.label(format!(
        "Compatibility: {}",
        compatibility_line(record, identity)
    ));
    ui.label("Licence and redistribution terms are not read by EmuWiz. Check them on the ModDB page before using or sharing this mod.");
    ui.horizontal_wrapped(|ui| {
        ui.label("Source:");
        // A link is opened only by the user clicking it.
        ui.hyperlink_to("Open on ModDB in your browser", &record.canonical_url);
    });

    for release in &record.releases {
        for file in &release.files {
            ui.add_space(theme::SPACE_SM);
            ui.label(format!(
                "File: {}",
                file.reported_filename
                    .as_deref()
                    .unwrap_or("name not reported")
            ));
            if let Some(size) = file.size_bytes {
                ui.label(format!("Size reported by ModDB: {}", size_text(size)));
            }
            if let Some(hash) = &file.reported_checksum {
                ui.label(format!(
                    "Checksum reported by ModDB ({:?}): {} — EmuWiz will compare it after you download and inspect the file.",
                    hash.algorithm, hash.value
                ));
            }
            ui.label(acquisition_text(file.download.mode));
        }
    }
    ui.label("After downloading it yourself, add it under \"Add a mod you have\" above. That is the only way a mod is previewed or applied.");
    widgets::technical_details(ui, "moddb_lookup_details", |ui| {
        ui.label(format!("Requested: {}", record.original_url));
        ui.label(format!("Canonical: {}", record.canonical_url));
        ui.label(format!(
            "Page fingerprint (SHA-256): {}",
            record.source_fingerprint_sha256
        ));
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::moddb::ModDbHttpResponse;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    const PAGE: &str = r#"<html><head><title>SLES 53564 addon - Darkwatch Texture Pack</title></head>
      <body><h1>SLES 53564 addon - Darkwatch Texture Pack</h1>
      <a href="/games/darkwatch">Darkwatch</a><a href="/tags/ps2">ps2</a>
      <div>Filename SLES-53564.rar Category Texture Licence Proprietary Uploader fixture Added Jan 1st, 2026 Size 3.12gb (3,353,127,342 bytes) MD5 Hash a2789929816064d679306c62d53a3823 Embed Button Description</div>
      </body></html>"#;
    const URL: &str = "https://www.moddb.com/mods/darkwatch/addons/sles-53564";

    struct Fake {
        calls: Arc<AtomicUsize>,
        ok: bool,
        body: &'static str,
    }
    impl Fake {
        fn serving(body: &'static str) -> Self {
            Self {
                calls: Arc::new(AtomicUsize::new(0)),
                ok: true,
                body,
            }
        }
    }
    impl ModDbTransport for Fake {
        fn get(&self, url: &str) -> Result<ModDbHttpResponse, ModProviderError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if !self.ok {
                return Err(ModProviderError::ProviderUnavailable("offline".into()));
            }
            Ok(ModDbHttpResponse {
                status: 200,
                location: None,
                content_type: Some("text/html".into()),
                body: self.body.as_bytes().to_vec(),
                retrieved_url: url.into(),
            })
        }
    }

    fn provider(ok: bool) -> ModDbProvider<Fake> {
        counted(ok).0
    }

    fn counted(ok: bool) -> (ModDbProvider<Fake>, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        (
            ModDbProvider::with_transport(Fake {
                calls: calls.clone(),
                ok,
                body: PAGE,
            }),
            calls,
        )
    }

    #[test]
    fn network_lookup_returns_metadata_without_a_download_route() {
        let p = provider(true);
        let record = lookup(&p, URL, Lookup::Network).unwrap();
        assert_eq!(record.cache_state, ModDbCacheState::Fresh);
        let file = &record.releases[0].files[0];
        assert!(file.download.acquisition_url.is_none());
        assert_eq!(file.download.mode, ModAcquisitionMode::BrowserRequired);
        assert!(acquisition_text(file.download.mode).contains("will not download"));
    }

    #[test]
    fn saved_copy_never_uses_the_network() {
        let (p, calls) = counted(true);
        assert!(lookup(&p, URL, Lookup::SavedCopy).is_err());
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn saved_copy_is_served_offline_and_labelled() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("moddb-cache.json");
        let online = provider(true).with_cache_path(path.clone()).unwrap();
        lookup(&online, URL, Lookup::Network).unwrap();
        let down = provider(false).with_cache_path(path.clone()).unwrap();
        let fallback = lookup(&down, URL, Lookup::Network).unwrap();
        assert_eq!(fallback.cache_state, ModDbCacheState::Offline);
        assert!(freshness_text(fallback.cache_state, 10).contains("could not be reached"));
        let saved = provider(true).with_cache_path(path).unwrap();
        assert!(lookup(&saved, URL, Lookup::SavedCopy).is_ok());
    }

    #[test]
    fn non_moddb_or_non_https_urls_are_refused_before_any_request() {
        let (p, calls) = counted(true);
        for bad in [
            "http://www.moddb.com/mods/x",
            "https://example.com/mods/x",
            "file:///etc/passwd",
            "",
        ] {
            assert!(lookup(&p, bad, Lookup::Network).is_err(), "{bad}");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn compatibility_is_not_assessed_without_a_verified_game() {
        let record = lookup(&provider(true), URL, Lookup::Network).unwrap();
        assert!(assess(&record, None).is_none());
        assert!(compatibility_text(None).contains("Not assessed"));
    }

    #[test]
    fn saved_copy_wording_does_not_blame_moddb() {
        let text = saved_copy_text(3 * 86_400);
        assert_eq!(
            text,
            "Saved copy from 3 days ago (no network was used); it may be out of date."
        );
        assert!(!text.contains("unavailable"));
    }

    #[test]
    fn page_without_game_metadata_is_never_a_positive_match() {
        // Platform tag present, but no game claim and no identity fact.
        let body = r#"<html><head><title>Texture Pack</title></head><body>
          <a href="/members/register">register</a><a href="/games/top">popular</a>
          <div data-moddb-platform="PS2" data-moddb-tag="ps2"></div></body></html>"#;
        let record = ModDbProvider::with_transport(Fake::serving(body))
            .inspect_url("https://www.moddb.com/mods/texture-pack")
            .unwrap();
        assert_eq!(record.result.author_or_team, None);
        assert_eq!(record.result.game_claim, None);
        assert!(!record.result.platform_claims.is_empty());
        let line = compatibility_line(&record, None);
        assert!(line.starts_with("Not established"), "{line}");
    }

    #[test]
    fn age_text_is_honest_about_stale_copies() {
        assert!(freshness_text(ModDbCacheState::Stale, 3 * 86_400).contains("out of date"));
        assert!(freshness_text(ModDbCacheState::Fresh, 5).contains("just now"));
    }
}
