use crate::*;

impl ArchiveFsApp {
    /// GUI Batch A: starts (or restarts, on a new selection) the real,
    /// off-UI-thread evidence gather for the Selected page's identity
    /// panel - see `selected_evidence_page::gather_selected_evidence`.
    /// Started automatically when the selected game changes so identity
    /// evidence is available in the selected-game details surface and to
    /// the launch planner. The worker remains generation-guarded and
    /// read-only.
    pub(crate) fn start_selected_evidence_load(&mut self, context: egui::Context, path: PathBuf) {
        self.cancel_selected_evidence_work();
        self.selected_evidence_ui.selected_evidence_generation += 1;
        let generation = self.selected_evidence_ui.selected_evidence_generation;
        let cancel = Arc::new(AtomicBool::new(false));
        self.selected_evidence_ui.selected_evidence_cancel = Some(Arc::clone(&cancel));
        let (sender, receiver) = mpsc::channel();
        self.selected_evidence_ui.selected_evidence =
            selected_evidence_page::SelectedEvidenceState::Loading {
                generation,
                path: path.clone(),
                receiver,
            };
        // A new selection invalidates any in-flight or completed enrichment
        // pass for the previous file.
        self.selected_evidence_ui.selected_evidence_enrichment =
            SelectedEvidenceEnrichmentState::Idle;
        let persisted_hint = self
            .persisted_scummvm_folder(&path)
            .and_then(|archive| archive.platform.clone())
            .or_else(|| {
                // A hint only: the inspector still requires the format to
                // belong to that system and hashes the exact bytes.
                self.catalogued_platform_hint
                    .as_ref()
                    .filter(|(hinted, _)| *hinted == path)
                    .map(|(_, platform)| platform.clone())
            });
        let platform_hint = match &self.state {
            LoadState::Ready(data) => data
                .records
                .iter()
                .find(|record| record.mount_plan.archive.path == path)
                .and_then(|record| {
                    record
                        .metadata
                        .platform
                        .as_deref()
                        .or(record.identity.platform.as_deref())
                })
                .map(str::to_owned),
            LoadState::Loading { .. } | LoadState::Error(_) => None,
        }
        .or(persisted_hint);
        thread::spawn(move || {
            // The reader is counted against the storage's budget, and is
            // not started while the storage is not answering.
            let _permit = match crate::storage_gate::permit_waiting(&path, 0) {
                Ok(permit) => permit,
                Err(refused) => {
                    let _ = sender.send((generation, Err(refused.sentence().to_string())));
                    context.request_repaint();
                    return;
                }
            };
            // Fast pass only: bounded header read + the bounded per-platform
            // identity inspector. For loose files, the whole-file checksum
            // and No-Intro DAT resolution are the deferred enrichment pass
            // (`start_selected_evidence_enrichment`). Compressed archives
            // terminate after bounded member evidence, so neither path can
            // hold back the visible identity.
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // Read once for an unchanged file: selecting the same game
                // again reads nothing of it (held against its size, time
                // and, on local disks, inode). A failure is not held.
                crate::storage_gate::watch()
                    .found_waiting_ok(
                        "selected-evidence-fast",
                        &path,
                        crate::storage_gate::also(&(
                            &platform_hint,
                            archivefs_core::scummvm_detection::chosen_game_in_folder(&path),
                        )),
                        |path| {
                            selected_evidence_page::gather_selected_evidence_fast(
                                path,
                                platform_hint.as_deref(),
                            )
                        },
                        |report| !report.game_identity_report.read_out_of_turn(),
                    )
                    .map(|report| (*report).clone())
                    .map_err(|error| {
                        error.unwrap_or_else(|| "its storage did not answer".to_string())
                    })
            }))
            .unwrap_or_else(|_| {
                Err(
                    "the identity worker stopped unexpectedly while inspecting this file"
                        .to_string(),
                )
            });
            let result = if cancel.load(Ordering::Relaxed) {
                Err("identity inspection was cancelled after the selection changed".to_string())
            } else {
                result
            };
            let _ = sender.send((generation, result));
            context.request_repaint();
        });
    }

    pub(crate) fn cancel_selected_evidence_work(&mut self) {
        if let Some(cancel) = self.selected_evidence_ui.selected_evidence_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Cancels and detaches evidence work as soon as Library focus no longer
    /// names the path represented by the state machine. Generation checks
    /// still guard every reply; cancellation additionally stops the costly
    /// hash instead of allowing stale I/O to continue in the background.
    pub(crate) fn reconcile_selected_evidence_selection(&mut self) {
        let state_path = match &self.selected_evidence_ui.selected_evidence {
            selected_evidence_page::SelectedEvidenceState::Loading { path, .. }
            | selected_evidence_page::SelectedEvidenceState::Error { path, .. } => Some(path),
            selected_evidence_page::SelectedEvidenceState::Ready { report, .. } => {
                Some(&report.path)
            }
            selected_evidence_page::SelectedEvidenceState::Idle => None,
        };
        if state_path.map(PathBuf::as_path) != self.archive_context.focused.as_deref()
            && state_path.is_some()
        {
            self.cancel_selected_evidence_work();
            self.selected_evidence_ui.selected_evidence =
                selected_evidence_page::SelectedEvidenceState::Idle;
            self.selected_evidence_ui.selected_evidence_enrichment =
                SelectedEvidenceEnrichmentState::Idle;
            // The plan preview was gathered for the old file; its destination
            // must never be shown under the new selection, and a load still in
            // flight for the old file is discarded by the generation bump
            // (Night Watch S06-01).
            self.selected_evidence_ui.plan_preview_generation += 1;
            self.selected_evidence_ui.plan_preview = plan_preview_page::PlanPreviewState::Idle;
        }
    }

    /// Starts the deferred enrichment pass for an already-visible `Ready`
    /// loose-file report whose `hashes` are not yet filled in: the whole-file
    /// checksum and the No-Intro DAT lookup, both resolved entirely off the UI
    /// thread. Generation-guarded like every other background loader; a new
    /// selection (which bumps `selected_evidence_generation` and resets the
    /// enrichment state to `Idle`) makes a late result be discarded. Archive
    /// reports never call this method.
    pub(crate) fn start_selected_evidence_enrichment(
        &mut self,
        context: egui::Context,
        path: PathBuf,
        generation: u64,
        platform: Option<String>,
    ) {
        let (sender, receiver) = mpsc::channel();
        self.selected_evidence_ui.selected_evidence_enrichment =
            SelectedEvidenceEnrichmentState::Loading {
                generation,
                path: path.clone(),
                receiver,
            };
        let cancel = Arc::clone(
            self.selected_evidence_ui
                .selected_evidence_cancel
                .get_or_insert_with(|| Arc::new(AtomicBool::new(false))),
        );
        let no_intro_source_cache = Arc::clone(&self.selected_evidence_ui.no_intro_source_cache);
        thread::spawn(move || {
            // The whole file is read: counted against the storage's budget
            // for as long as its size allows, and not started while the
            // storage is not answering.
            let size = crate::storage_gate::waiting(|| crate::storage_gate::facts_followed(&path))
                .map_or(0, |facts| facts.size);
            let _permit = match crate::storage_gate::permit_waiting(&path, size) {
                Ok(permit) => permit,
                Err(refused) => {
                    let _ = sender.send((generation, Err(refused.sentence().to_string())));
                    context.request_repaint();
                    return;
                }
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                if cancel.load(Ordering::Relaxed) {
                    return Err(
                        "additional evidence was cancelled after the selection changed".to_string(),
                    );
                }
                let config_path = archivefs_core::dat::sources::default_dat_sources_config_path();
                let resolved_sources = config_path
                    .as_deref()
                    .ok()
                    .and_then(|config_path| {
                        archivefs_core::dat::sources::load_dat_sources_config_from(config_path).ok()
                    })
                    .map(|config| {
                        archivefs_core::dat::sources::DatSourceRegistry::from_config(&config).0
                    })
                    .map(|registry| {
                        no_intro_source_cache
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner())
                            .resolve_all(&registry, platform.as_deref())
                            .to_vec()
                    })
                    .unwrap_or_default();
                if cancel.load(Ordering::Relaxed) {
                    return Err(
                        "additional evidence was cancelled after the selection changed".to_string(),
                    );
                }
                let source_refs: Vec<_> = resolved_sources
                    .iter()
                    .map(|(label, source)| (Some(label), source.as_ref()))
                    .collect();
                selected_evidence_page::compute_selected_evidence_enrichment_from_sources(
                    &path,
                    &source_refs,
                    Some(&cancel),
                )
            }))
            .unwrap_or_else(|_| {
                Err("the additional-evidence worker stopped unexpectedly".to_string())
            });
            let _ = sender.send((generation, result));
            context.request_repaint();
        });
    }

    /// If the fast pass has produced a `Ready` report for the current
    /// selection whose whole-file `hashes` are still unset, and no
    /// enrichment pass has been started or finished for it, start one. Kept
    /// out of `poll_selected_evidence` so it can read the freshly-settled
    /// `Ready` state and the live record set in the same frame.
    pub(crate) fn maybe_start_selected_evidence_enrichment(&mut self, context: &egui::Context) {
        let selected_evidence_page::SelectedEvidenceState::Ready {
            generation, report, ..
        } = &self.selected_evidence_ui.selected_evidence
        else {
            return;
        };
        if !matches!(
            report.enrichment,
            selected_evidence_page::SelectedEvidenceEnrichmentStatus::Pending
        ) {
            return;
        }
        let generation = *generation;
        let path = report.path.clone();
        let already = match &self.selected_evidence_ui.selected_evidence_enrichment {
            SelectedEvidenceEnrichmentState::Idle => false,
            SelectedEvidenceEnrichmentState::Loading {
                generation: g,
                path: p,
                ..
            }
            | SelectedEvidenceEnrichmentState::Done {
                generation: g,
                path: p,
            } => *g == generation && *p == path,
        };
        if already {
            return;
        }
        let platform = report
            .identity
            .platform
            .map(str::to_owned)
            .or_else(|| Some(report.game_identity_report.platform.label().to_string()));
        self.start_selected_evidence_enrichment(context.clone(), path, generation, platform);
    }

    /// GUI Batch A: the explicit "Check Hasheous" action - a real network
    /// call, always off the UI thread, never started automatically. Uses
    /// the adapter's own default host/timeout constants; clicking the
    /// button is itself the opt-in this batch requires.
    pub(crate) fn start_selected_hasheous_check(&mut self, context: egui::Context) {
        let selected_evidence_page::SelectedEvidenceState::Ready {
            generation, report, ..
        } = &mut self.selected_evidence_ui.selected_evidence
        else {
            return;
        };
        let Some(sha1) = selected_hasheous_sha1(
            &report.path,
            report.hashes.as_ref().map(|hashes| hashes.sha1.as_str()),
            crate::online_permission::online_allowed,
        ) else {
            return;
        };
        let generation = *generation;
        let (sender, receiver) = mpsc::channel();
        if let selected_evidence_page::SelectedEvidenceState::Ready { hasheous, .. } =
            &mut self.selected_evidence_ui.selected_evidence
        {
            *hasheous = selected_evidence_page::HasheousState::Loading {
                generation,
                receiver,
            };
        }
        thread::spawn(move || {
            use archivefs_core::identity_source::hasheous::client::{
                HASHEOUS_DEFAULT_BASE_URL, HasheousConfig, REQUEST_TIMEOUT,
            };
            let config = HasheousConfig {
                enabled: true,
                base_url: HASHEOUS_DEFAULT_BASE_URL.to_string(),
                timeout: REQUEST_TIMEOUT,
            };
            let outcome = selected_evidence_page::run_hasheous_check_live(&config, &sha1);
            let _ = sender.send((generation, outcome));
            context.request_repaint();
        });
    }

    /// GUI Batch A: applies the pure [`selected_evidence_page::SelectedEvidenceAction`]
    /// the panel returned this frame - the only two things it can ever ask
    /// for, both read-only.
    pub(crate) fn handle_selected_evidence_action(
        &mut self,
        context: &egui::Context,
        action: Option<selected_evidence_page::SelectedEvidenceAction>,
    ) {
        match action {
            Some(selected_evidence_page::SelectedEvidenceAction::Load(path)) => {
                self.start_selected_evidence_load(context.clone(), path);
            }
            Some(selected_evidence_page::SelectedEvidenceAction::CheckHasheous) => {
                self.start_selected_hasheous_check(context.clone());
            }
            None => {}
        }
    }

    /// GUI Batch A: drains a completed evidence-load or Hasheous-check
    /// message, discarding anything whose generation is no longer current
    /// (the same stale-result guard every other background loader in this
    /// app uses).
    pub(crate) fn poll_selected_evidence(&mut self) {
        let base_result = match &self.selected_evidence_ui.selected_evidence {
            selected_evidence_page::SelectedEvidenceState::Loading {
                generation,
                receiver,
                ..
            } => match receiver.try_recv() {
                Ok((message_generation, result)) => Some((*generation, message_generation, result)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some((
                    *generation,
                    *generation,
                    Err("the identity worker stopped without returning a result".to_string()),
                )),
            },
            _ => None,
        };
        if let Some((state_generation, message_generation, result)) = base_result
            && state_generation == self.selected_evidence_ui.selected_evidence_generation
            && message_generation == state_generation
        {
            let path = match &self.selected_evidence_ui.selected_evidence {
                selected_evidence_page::SelectedEvidenceState::Loading { path, .. } => path.clone(),
                _ => return,
            };
            self.selected_evidence_ui.selected_evidence = match result {
                Ok(report) => selected_evidence_page::SelectedEvidenceState::Ready {
                    generation: message_generation,
                    report: Box::new(report),
                    hasheous: selected_evidence_page::HasheousState::Idle,
                },
                Err(message) => selected_evidence_page::SelectedEvidenceState::Error {
                    generation: message_generation,
                    path,
                    message,
                },
            };
        }
        // Two separate borrows of `self.selected_evidence_ui.selected_evidence` (read to poll the
        // channel, then a fresh mutable one to write the result) rather than
        // one collapsed condition - the write must start after the read
        // borrow above has already ended.
        #[allow(clippy::collapsible_if)]
        if let selected_evidence_page::SelectedEvidenceState::Ready { hasheous, .. } =
            &self.selected_evidence_ui.selected_evidence
            && let selected_evidence_page::HasheousState::Loading {
                generation,
                receiver,
            } = hasheous
            && let Ok((message_generation, outcome)) = receiver.try_recv()
            && message_generation == *generation
        {
            if let selected_evidence_page::SelectedEvidenceState::Ready { hasheous, .. } =
                &mut self.selected_evidence_ui.selected_evidence
            {
                *hasheous = selected_evidence_page::HasheousState::Done {
                    generation: message_generation,
                    outcome,
                };
            }
        }

        // Drain a completed deferred enrichment pass (whole-file checksum +
        // No-Intro lookup) and merge it into the `Ready` report the panel is
        // already showing, if the selection has not moved on since.
        let enrichment_result = match &self.selected_evidence_ui.selected_evidence_enrichment {
            SelectedEvidenceEnrichmentState::Loading {
                generation,
                receiver,
                ..
            } => match receiver.try_recv() {
                Ok((message_generation, result)) => Some((*generation, message_generation, result)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some((
                    *generation,
                    *generation,
                    Err(
                        "the additional-evidence worker stopped without returning a result"
                            .to_string(),
                    ),
                )),
            },
            SelectedEvidenceEnrichmentState::Idle
            | SelectedEvidenceEnrichmentState::Done { .. } => None,
        };
        if let Some((state_generation, message_generation, result)) = enrichment_result
            && state_generation == self.selected_evidence_ui.selected_evidence_generation
            && message_generation == state_generation
        {
            let (generation, path) = match &self.selected_evidence_ui.selected_evidence_enrichment {
                SelectedEvidenceEnrichmentState::Loading {
                    generation, path, ..
                } => (*generation, path.clone()),
                SelectedEvidenceEnrichmentState::Idle
                | SelectedEvidenceEnrichmentState::Done { .. } => return,
            };
            if let selected_evidence_page::SelectedEvidenceState::Ready {
                generation: ready_generation,
                report,
                ..
            } = &mut self.selected_evidence_ui.selected_evidence
                && *ready_generation == generation
                && report.path == path
            {
                match result {
                    Ok(enrichment) => {
                        selected_evidence_page::apply_selected_evidence_enrichment(
                            report, enrichment,
                        );
                    }
                    Err(message) => {
                        selected_evidence_page::apply_selected_evidence_enrichment_error(
                            report, message,
                        );
                    }
                }
            }
            self.selected_evidence_ui.selected_evidence_enrichment =
                SelectedEvidenceEnrichmentState::Done { generation, path };
        }
    }

    /// GUI Batch B: starts (or refreshes) the read-only "Sources &
    /// Providers" status load - see `identity_sources_page`'s own module
    /// doc. Explicit only (a button press); never called automatically.
    pub(crate) fn start_identity_sources_load(&mut self, context: egui::Context) {
        self.selected_evidence_ui.identity_sources_generation += 1;
        let generation = self.selected_evidence_ui.identity_sources_generation;
        let (sender, receiver) = mpsc::channel();
        self.selected_evidence_ui.identity_sources =
            identity_sources_page::IdentitySourcesState::Loading {
                generation,
                receiver,
            };
        thread::spawn(move || {
            let config_path = archivefs_core::dat::sources::default_dat_sources_config_path();
            let status =
                identity_sources_page::gather_no_intro_sources_status(config_path.as_deref().ok());
            let _ = sender.send((generation, status));
            context.request_repaint();
        });
    }

    /// GUI Batch B: applies the pure
    /// [`identity_sources_page::IdentitySourcesAction`] the panel returned
    /// this frame - the only thing it can ever ask for, and read-only.
    pub(crate) fn handle_identity_sources_action(
        &mut self,
        context: &egui::Context,
        action: Option<identity_sources_page::IdentitySourcesAction>,
    ) {
        if let Some(identity_sources_page::IdentitySourcesAction::Load) = action {
            self.start_identity_sources_load(context.clone());
        }
    }

    /// GUI Batch B: drains a completed sources-status load, discarding
    /// anything whose generation is no longer current - the same
    /// stale-result guard `poll_selected_evidence` already uses.
    pub(crate) fn poll_identity_sources(&mut self) {
        if let identity_sources_page::IdentitySourcesState::Loading {
            generation,
            receiver,
        } = &self.selected_evidence_ui.identity_sources
            && let Ok((message_generation, status)) = receiver.try_recv()
            && message_generation == *generation
        {
            self.selected_evidence_ui.identity_sources =
                identity_sources_page::IdentitySourcesState::Ready {
                    generation: message_generation,
                    status,
                };
        }
    }
}

/// GUI Batch A closeout: wires the persisted DAT source registry
/// (`archivefs_core::dat::sources::DatSourceRegistry`) into
/// [`selected_evidence_page::gather_selected_evidence`]'s No-Intro lookup,
/// so the Selected page's evidence panel can use whatever No-Intro DAT the
/// user has already registered - not just a hardcoded `None`.
///
/// Runs entirely off the UI thread (called from inside the same
/// `thread::spawn` `start_selected_evidence_load` already uses). Order of
/// operations:
///
/// 1. Read the file once and run the real structural detectors to learn the
///    candidate platform - cheap header parsing, not hashing.
/// 2. Load the registry (the same on-disk file `DatSourcesPageState::load`
///    reads; this is not a second persistent registry, just another read of
///    the same one) and resolve it through `no_intro_source_cache`, which
///    only re-parses a DAT file when the registry's relevant, platform-
///    scoped fingerprint has actually changed since the last resolve - see
///    `selected_evidence_no_intro::NoIntroSourceCache`.
/// 3. Hand the resolved source (if exactly one) to the existing, unchanged
///    `gather_selected_evidence`, which does the real hashing and lookup.
///    Ambiguity is never resolved to a first pick: when more than one
///    enabled, platform-relevant source qualifies, the report's
///    `no_intro` field is patched to `NoIntroLookupResult::Ambiguous`
///    instead, naming every competing source.
#[allow(dead_code)]
pub(crate) fn gather_selected_evidence_with_registry(
    path: &Path,
    no_intro_source_cache: &Mutex<selected_evidence_no_intro::NoIntroSourceCache>,
) -> Result<selected_evidence_page::SelectedEvidenceReport, String> {
    gather_selected_evidence_with_registry_and_platform(path, None, no_intro_source_cache)
}

pub(crate) fn gather_selected_evidence_with_registry_and_platform(
    path: &Path,
    platform_hint: Option<&str>,
    no_intro_source_cache: &Mutex<selected_evidence_no_intro::NoIntroSourceCache>,
) -> Result<selected_evidence_page::SelectedEvidenceReport, String> {
    let dat_sources_config_path = archivefs_core::dat::sources::default_dat_sources_config_path();
    gather_selected_evidence_with_registry_at_and_platform(
        path,
        platform_hint,
        no_intro_source_cache,
        dat_sources_config_path.as_deref().ok(),
    )
}

/// [`gather_selected_evidence_with_registry`] with the DAT sources config
/// path injected, so a test never reads or depends on the real home
/// directory's registry file. `None` (no resolvable path, e.g. `HOME`
/// unset) behaves exactly like an empty registry - `NotImported` - the same
/// honest fallback `DatSourcesPageState` itself uses when the path cannot be
/// resolved.
#[allow(dead_code)]
pub(crate) fn gather_selected_evidence_with_registry_at(
    path: &Path,
    no_intro_source_cache: &Mutex<selected_evidence_no_intro::NoIntroSourceCache>,
    dat_sources_config_path: Option<&std::path::Path>,
) -> Result<selected_evidence_page::SelectedEvidenceReport, String> {
    gather_selected_evidence_with_registry_at_and_platform(
        path,
        None,
        no_intro_source_cache,
        dat_sources_config_path,
    )
}

pub(crate) fn gather_selected_evidence_with_registry_at_and_platform(
    path: &Path,
    platform_hint: Option<&str>,
    no_intro_source_cache: &Mutex<selected_evidence_no_intro::NoIntroSourceCache>,
    dat_sources_config_path: Option<&std::path::Path>,
) -> Result<selected_evidence_page::SelectedEvidenceReport, String> {
    let platform = std::fs::read(path)
        .ok()
        .map(|bytes| selected_evidence_page::gather_structural_evidence(path, &bytes))
        .and_then(|structural_facts| {
            archivefs_core::platform_evidence_fusion::fuse_platform_evidence(structural_facts)
                .resolved_platform
        })
        .or(platform_hint);

    let registry = dat_sources_config_path
        .and_then(|config_path| {
            archivefs_core::dat::sources::load_dat_sources_config_from(config_path).ok()
        })
        .map(|config| archivefs_core::dat::sources::DatSourceRegistry::from_config(&config).0)
        .unwrap_or_default();

    let no_intro_state = no_intro_source_cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .resolve(&registry, platform)
        .clone();

    let ambiguity_note =
        selected_evidence_no_intro::no_intro_source_note(&no_intro_state).filter(|_| {
            matches!(
                no_intro_state,
                selected_evidence_no_intro::NoIntroSourceState::Ambiguous(_)
            )
        });
    let resolved_source = match &no_intro_state {
        selected_evidence_no_intro::NoIntroSourceState::Selected(imported) => {
            Some(imported.as_ref())
        }
        _ => None,
    };

    let mut result = selected_evidence_page::gather_selected_evidence_with_platform(
        path,
        platform_hint,
        resolved_source,
    );
    if let (Ok(report), Some(note)) = (&mut result, ambiguity_note) {
        report.no_intro = selected_evidence_page::NoIntroLookupResult::Ambiguous { note };
    }
    result
}

/// The fingerprint the selected-game "Check Hasheous" action sends, if any.
/// `cached` was worked out when the game was selected; whether it may be
/// sent is decided NOW (`allowed`, in production
/// [`archivefs_core::scan_links::online_lookup_allowed`]), so a fingerprint
/// cached earlier is not sent for a linked game outside the game folders
/// whose link is not, or is no longer, authorised for online lookups.
pub(crate) fn selected_hasheous_sha1(
    path: &std::path::Path,
    cached: Option<&str>,
    allowed: impl Fn(&std::path::Path) -> Result<(), String>,
) -> Option<archivefs_core::content_checksum::ContentSha1> {
    // The cached SHA-1 is of the file as stored: for a ZIP, another archive
    // or a compressed image that is the container, never sent as the game's.
    let sha1 =
        archivefs_core::content_checksum::ContentSha1::of_file_as_stored(path, cached?).ok()?;
    if crate::gui_v2::hasheous_check::unsupported_format(path).is_some() {
        return None;
    }
    allowed(path).ok()?;
    Some(sha1)
}

#[cfg(test)]
mod selected_hasheous_tests {
    use super::selected_hasheous_sha1;

    #[test]
    fn a_compressed_images_own_fingerprint_is_never_sent() {
        for name in ["Disc.chd", "Disc.rvz", "Set.7z", "Game.zip"] {
            let sent = selected_hasheous_sha1(
                std::path::Path::new(name),
                Some("0123456789abcdef0123456789abcdef01234567"),
                |_| Ok(()),
            );
            assert_eq!(sent, None, "{name}");
        }
    }
    use archivefs_core::scan_links::{OnlineLinkGrants, may_go_online_with};
    use std::cell::RefCell;
    use std::os::unix::fs::symlink;

    /// The selected-game action with a fingerprint already cached: sent for
    /// an ordinary game and for an authorised link; not sent for an
    /// unauthorised link, after the authorisation is withdrawn, or after the
    /// link is pointed somewhere else.
    #[test]
    fn a_cached_fingerprint_is_not_sent_once_the_link_s_authorisation_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (library, elsewhere) = (root.join("library"), root.join("elsewhere"));
        std::fs::create_dir_all(&library).unwrap();
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::write(library.join("Plain.gb"), b"in the library").unwrap();
        std::fs::write(elsewhere.join("Game.gb"), b"outside").unwrap();
        std::fs::write(elsewhere.join("Other.gb"), b"another file").unwrap();
        let link = library.join("Linked.gb");
        symlink(elsewhere.join("Game.gb"), &link).unwrap();
        let sources = [library.clone()];
        let grants = RefCell::new(OnlineLinkGrants::default());
        // The real decision, against the authorisations as they are now.
        let allowed = |path: &std::path::Path| {
            may_go_online_with(path, &sources, &grants.borrow())
                .then_some(())
                .ok_or_else(|| "not allowed".to_string())
        };
        const CACHED: &str = "6b47bb75d16514b6a476aa0c73a683a2a4c18765";
        let send = |path: &std::path::Path| selected_hasheous_sha1(path, Some(CACHED), allowed);

        let sent = |path: &std::path::Path| send(path).map(|sha1| sha1.to_string());
        assert_eq!(sent(&library.join("Plain.gb")).as_deref(), Some(CACHED));
        assert_eq!(send(&link), None, "an unauthorised link was looked up");
        // Nothing cached: nothing to send, authorised or not.
        assert_eq!(selected_hasheous_sha1(&link, None, allowed), None);

        grants.borrow_mut().authorise(&link).unwrap();
        assert_eq!(sent(&link).as_deref(), Some(CACHED));

        // Withdrawn after the fingerprint was cached: no longer sent.
        assert!(grants.borrow_mut().withdraw(&link));
        assert_eq!(
            send(&link),
            None,
            "sent after the authorisation was withdrawn"
        );

        // Authorised again, then the link is pointed at another file: the
        // old authorisation does not cover it.
        grants.borrow_mut().authorise(&link).unwrap();
        std::fs::remove_file(&link).unwrap();
        symlink(elsewhere.join("Other.gb"), &link).unwrap();
        assert_eq!(send(&link), None, "sent after the link was retargeted");
    }
}
