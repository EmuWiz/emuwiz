//! Read-only Game Details guidance. Catalogue readiness is never game identity.
//! Selection, catalogue resolution, format eligibility and persistence remain
//! owned by the existing verification workflow.
use super::game_dat_check::{CHECKED_NO_CERTAIN_MATCH, NO_CERTAIN_ENTRY};
use super::library::Game;
use archivefs_core::dat::catalogue_selection::{
    CatalogueAvailability, CatalogueRef, InstalledCatalogueSummary, list_installed_catalogues,
};
use archivefs_core::dat::library_identity_summary::DatProvenanceFreshness;
use archivefs_core::dat::other_version::{OtherVersion, other_version_of_game};
use archivefs_core::dat::reaudit::{AnsweredBefore, answered_before, checked_without_result};
use archivefs_core::{Database, LibraryDatState};
use std::sync::mpsc::{self, Receiver};

#[cfg(test)]
mod tests;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Action {
    SelectDat,
    Validate,
    Audit,
    Recheck,
    /// Checked, and nothing changed since: only another catalogue can tell more.
    AddCatalogue,
    Review,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Self::SelectDat | Self::Validate => "Set up verification",
            Self::Audit => "Verify this game",
            Self::Recheck => "Re-check this game",
            Self::AddCatalogue => "Add a catalogue",
            Self::Review => "View verification result",
        }
    }

    /// Game Details' always-visible per-game action: "Re-check" once any DAT
    /// result is saved for this game (or its saved proof was invalidated, or
    /// this panel's guidance already asks for a re-check), otherwise
    /// "Verify". The label names the action only; the result shown stays the
    /// engine's saved state.
    ///
    /// A current match from a list without file names is no reason to check
    /// again: that would find the same, so the way on is the guidance's own.
    pub(super) fn one_game_check(game: &Game, guidance: Option<&Guidance>) -> Self {
        if let Some(guidance) = guidance.filter(|guidance| guidance.has_no_name()) {
            guidance.action
        } else if game.dat_exact.is_some()
            || game.dat_state.is_some()
            || game.dat_proof_invalidated
            || game.weak_storage.is_some()
            || guidance.is_some_and(|guidance| {
                matches!(guidance.action, Self::Recheck | Self::AddCatalogue)
            })
        {
            Self::Recheck
        } else {
            Self::Audit
        }
    }

    pub(super) fn route(self, game: &Game) -> super::routes::Route {
        use super::routes::{Route, Section};
        match self {
            Self::Validate | Self::AddCatalogue => Route::Section(Section::Dat),
            Self::Review => Route::ReviewIdentity(game.archive.id),
            // Both read and save only this game; see `game_dat_check`. A
            // game with no known system must have one chosen first.
            Self::Audit | Self::Recheck
                if archivefs_core::canonical_platform_for_alias(&game.platform).is_some() =>
            {
                Route::GameCheck(game.archive.id)
            }
            Self::Audit | Self::Recheck => {
                super::identity_review_page::setup_verification_route(None)
            }
            Self::SelectDat => {
                super::identity_review_page::setup_verification_route(Some(&game.platform))
            }
        }
    }
}

/// The plain-language state a normal user sees first. It is derived only from
/// the existing guidance reason; it never adds a verification conclusion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outcome {
    Verified,
    NotRecognised,
    NeedsSetup,
    /// A compatible catalogue is ready but this game has not been checked yet.
    NotCheckedYet,
    /// Checked, and the check settled nothing: see [`checked_already`].
    CheckedWithoutMatch,
    CheckNotFinished,
    /// See `Game::title_without_read_note`.
    TitleKnown,
    NeedsAttention,
    /// On storage that cannot show every change; see `Game::weak_storage`.
    VerifiedThisSession,
    PreviouslyMatched,
}

impl Outcome {
    pub(super) fn of(reason: &str) -> Self {
        match reason {
            "Verified" => Self::Verified,
            super::library::VERIFIED_THIS_SESSION => Self::VerifiedThisSession,
            super::library::PREVIOUSLY_MATCHED => Self::PreviouslyMatched,
            "No catalogue match" | super::library::NOT_MATCHED => Self::NotRecognised,
            "Audit not yet performed" => Self::NotCheckedYet,
            CHECKED_WITHOUT_MATCH => Self::CheckedWithoutMatch,
            CHECK_NOT_FINISHED => Self::CheckNotFinished,
            TITLE_KNOWN => Self::TitleKnown,
            "No trusted DAT configured"
            | "Configured DAT unavailable or disabled"
            | "Catalogue does not cover this system"
            | "Catalogue system coverage unresolved"
            | "Catalogue selection required"
            | "Catalogue not validated or unavailable"
            | "Catalogue status unavailable" => Self::NeedsSetup,
            _ => Self::NeedsAttention,
        }
    }

    pub(super) fn headline(self) -> &'static str {
        match self {
            Self::Verified => "Verified",
            Self::VerifiedThisSession => super::library::VERIFIED_THIS_SESSION,
            Self::PreviouslyMatched => super::library::PREVIOUSLY_MATCHED,
            Self::NotRecognised => "Not recognised",
            Self::NeedsSetup => "No game list for this system yet",
            Self::NotCheckedYet => "Not checked yet",
            Self::CheckedWithoutMatch => CHECKED_NO_CERTAIN_MATCH,
            Self::CheckNotFinished => "The last check could not finish",
            Self::TitleKnown => TITLE_KNOWN,
            Self::NeedsAttention => "Needs attention",
        }
    }

    pub(super) fn next_step(self) -> &'static str {
        match self {
            Self::VerifiedThisSession => {
                "This game's content was read and matched since EmuWiz started."
            }
            Self::PreviouslyMatched => {
                "This game matched a trusted catalogue before. Re-check it to confirm its content now."
            }
            Self::Verified => "This game's identity matched a trusted catalogue.",
            Self::NotRecognised => {
                "The trusted catalogue for this system did not list this file. That does not mean the file is damaged."
            }
            Self::NeedsSetup => {
                "EmuWiz needs a trusted catalogue for this system before it can check this game."
            }
            Self::NotCheckedYet => {
                "A trusted catalogue is ready. You can preview and then confirm a read-only check."
            }
            // `show` puts "The catalogue" before it.
            Self::CheckedWithoutMatch => NO_CERTAIN_ENTRY,
            Self::CheckNotFinished => {
                "Nothing was found out about this file. You can check it again."
            }
            Self::TitleKnown => {
                "The title comes from a checksum EmuWiz saved earlier. EmuWiz reads the file once, when it gets to it, and can only then call the game verified."
            }
            Self::NeedsAttention => {
                "Something about this game's saved check needs a second look before it can be relied on."
            }
        }
    }
}

const CHECKED_WITHOUT_MATCH: &str = "Checked without a certain match";
const TITLE_KNOWN: &str = "Title known, not verified";
const CHECK_NOT_FINISHED: &str = "Last check did not finish";
const NO_USABLE_RESULT: &str = "Audit has no usable exact result";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Guidance {
    /// What was checked, when and with what, for a game whose last check
    /// saved no result. For a verified game: when the file was last read, and
    /// whether the result was saved without reading it ([`last_read`]).
    pub checked: Option<String>,
    pub reason: &'static str,
    pub explanation: String,
    pub action: Action,
}

impl Guidance {
    /// Verified now, by a catalogue that has no file name to give.
    fn has_no_name(&self) -> bool {
        self.reason == "Verified" && self.explanation == verified_by_short_code()
    }
}

/// The core's own words for it, as a sentence.
fn verified_by_short_code() -> String {
    let mut said = archivefs_core::SOFTWARE_LIST_NAMES_NO_FILE.to_string();
    if let Some(first) = said.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    said + "."
}

#[derive(Default)]
pub(super) struct State {
    game: Option<i64>,
    receiver: Option<Receiver<Guidance>>,
    result: Option<Guidance>,
    /// Whether the catalogue lists another version, going by the file name.
    /// Arrives after the result, because catalogues are read for it.
    version_receiver: Option<Receiver<OtherVersion>>,
    other_version: Option<OtherVersion>,
}

impl State {
    /// Reuse the existing read-only worker; no separate evidence lookup or audit.
    pub(super) fn current(
        &mut self,
        game: &Game,
        context: &eframe::egui::Context,
    ) -> Option<&Guidance> {
        self.poll(game, context);
        self.result.as_ref()
    }

    pub fn invalidate(&mut self) {
        *self = Self::default();
    }

    /// Test-only: put the panel in a chosen state without starting the
    /// worker, which would read the real default database.
    #[cfg(test)]
    pub(super) fn set_for_test(
        &mut self,
        game: i64,
        receiver: Option<Receiver<Guidance>>,
        result: Option<Guidance>,
    ) {
        self.game = Some(game);
        self.receiver = receiver;
        self.result = result;
    }

    /// Test-only: wait for the running worker's answer and take it, exactly
    /// as `poll` would once it arrives. Bounded by the worker itself, which
    /// always either sends its result or hangs up (then: unavailable). No
    /// sleeping, no timeout.
    #[cfg(test)]
    pub(super) fn finish_for_test(&mut self) {
        assert!(
            self.receiver.is_some() || self.result.is_some(),
            "no verification guidance was started for this frame"
        );
        if let Some(receiver) = self.receiver.take() {
            self.result = Some(receiver.recv().unwrap_or_else(|_| unavailable()));
        }
    }

    #[cfg(test)]
    pub(super) fn set_result(&mut self, game: i64, result: Guidance) {
        self.game = Some(game);
        self.result = Some(result);
    }

    /// This panel's finished result for `game`, if it has one.
    pub(super) fn result_for(&self, game: i64) -> Option<&Guidance> {
        (self.game == Some(game))
            .then_some(self.result.as_ref())
            .flatten()
    }

    pub(super) fn poll(&mut self, game: &Game, context: &eframe::egui::Context) {
        if self.game != Some(game.archive.id) {
            self.invalidate();
            self.game = Some(game.archive.id);
            let game = game.clone();
            let context = context.clone();
            let (sender, receiver) = mpsc::channel();
            self.receiver = Some(receiver);
            let (version_sender, version_receiver) = mpsc::channel();
            self.version_receiver = Some(version_receiver);
            crate::gui_v2::backend::spawn_worker(move || {
                // Counted against the storage's reader budget; a game whose
                // storage is not answering is not looked at.
                let permit =
                    crate::storage_gate::permit_waiting(&game.archive.absolute_path, 0).ok();
                let result = read_game(&game, permit.is_some());
                drop(permit);
                let verified = dat_verified_now(&game, Some(&result));
                let _ = sender.send(result);
                context.request_repaint();
                if !verified && let Some(found) = read_other_version(&game) {
                    let _ = version_sender.send(found);
                    context.request_repaint();
                }
            });
        }
        if let Some(found) = self
            .version_receiver
            .as_ref()
            .and_then(|receiver| receiver.try_recv().ok())
        {
            self.other_version = Some(found);
            self.version_receiver = None;
        }
        if let Some(receiver) = &self.receiver {
            match receiver.try_recv() {
                Ok(result) => {
                    self.result = Some(result);
                    self.receiver = None;
                }
                Err(mpsc::TryRecvError::Empty) => (),
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.result = Some(unavailable());
                    self.receiver = None;
                }
            }
        }
    }
}

fn unavailable() -> Guidance {
    guidance(
        "Verification evidence unavailable",
        "Saved evidence or catalogue status could not be read. Open the existing verification workflow to check its status; no verification was concluded.",
        Action::SelectDat,
    )
}

/// Whether the file is there and still agrees with the scan's size/mtime.
#[cfg(test)]
pub(super) fn file_state(game: &Game) -> (Option<std::fs::Metadata>, bool) {
    file_state_if(game, true)
}

/// `look`: false when the game's storage is not answering, and the file is
/// then not looked at (it reads as not there now, never as changed). A game
/// kept as a link is the file it leads to, as for the scan and the check; the
/// drive that file is on is asked, and not waited on when it does not answer.
fn file_state_if(game: &Game, look: bool) -> (Option<std::fs::Metadata>, bool) {
    let path = &game.archive.absolute_path;
    let metadata = look
        .then(|| std::fs::symlink_metadata(path).ok())
        .flatten()
        .and_then(|own| {
            if !own.is_symlink() {
                return Some(own);
            }
            let leads_to = path.parent()?.join(std::fs::read_link(path).ok()?);
            let asked = path.clone();
            archivefs_core::look_through_a_gate(&leads_to, move || std::fs::metadata(asked).ok())
                .flatten()
        });
    let unchanged = metadata.as_ref().is_some_and(|m| {
        Some(m.len()) == game.archive.size_bytes
            && m.modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .and_then(|d| i64::try_from(d.as_secs()).ok())
                == game.archive.modified_time_unix_seconds
    });
    (metadata, unchanged)
}

/// Reads the catalogues of the game's system, never the game: for the worker.
fn read_other_version(game: &Game) -> Option<OtherVersion> {
    let file_name = game.archive.absolute_path.file_name()?.to_str()?;
    let database = Database::open_read_only(&archivefs_core::default_database_path().ok()?).ok()?;
    let snapshot = crate::dat_catalogue_picker::load_inventory_snapshot().ok()?;
    let id = game.archive.id;
    other_version_of_game(&database, id, file_name, &game.platform, snapshot.inputs())
        .ok()
        .flatten()
}

/// Structural refusals already documented by the bounded verifier;
/// catalogue-specific format exclusions remain with the preview owner.
pub(super) fn cannot_be_checked(
    path: &std::path::Path,
    metadata: Option<&std::fs::Metadata>,
) -> Option<&'static str> {
    if metadata.is_some_and(|m| !m.is_file()) {
        Some("the bounded verifier requires a regular file, not a directory or special file")
    } else if path.to_str().is_none() {
        Some("the current audit engine cannot represent this non-Unicode path")
    } else {
        None
    }
}

fn read_game(game: &Game, look: bool) -> Guidance {
    let result = (|| -> Result<_, String> {
        let (metadata, unchanged) = file_state_if(game, look);
        let database = Database::open_read_only(
            &archivefs_core::default_database_path().map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        let unsupported = cannot_be_checked(&game.archive.absolute_path, metadata.as_ref());
        Ok(load(
            game,
            &database,
            metadata.is_some(),
            unchanged,
            unsupported,
        ))
    })();
    result.unwrap_or_else(|_| unavailable())
}

fn guidance(reason: &'static str, explanation: impl Into<String>, action: Action) -> Guidance {
    Guidance {
        checked: None,
        reason,
        explanation: explanation.into(),
        action,
    }
}

/// Called only by the guidance worker. No ROM reads, DAT parsing,
/// resolution, scan, database write or background audit is started here.
fn load(
    game: &Game,
    database: &Database,
    present: bool,
    unchanged: bool,
    format_exclusion: Option<&str>,
) -> Guidance {
    let result = (|| -> Result<_, String> {
        let (checks, stale) = saved_evidence(game, database)?;
        let freshness = freshness(game, stale);
        let snapshot =
            crate::dat_catalogue_picker::load_inventory_snapshot().map_err(|e| e.to_string())?;
        // An unreadable answer is no answer: the check is offered as before.
        let answered = present
            .then(|| answered_before(database, snapshot.inputs(), &game.archive).ok())
            .flatten()
            .flatten();
        Ok((
            list_installed_catalogues(snapshot.inputs()),
            checks,
            freshness,
            answered,
        ))
    })();
    // A session verification holds only while no change is detectable.
    let game = &game.with_session_check_now();
    match result {
        Ok((catalogues, checks, freshness, answered)) => {
            let found = explain(
                game,
                present,
                unchanged,
                checks,
                freshness,
                Ok(&catalogues),
                format_exclusion,
            );
            let found = unless_answered(found, answered.as_ref());
            let found = about_the_disc(found, &game.archive.absolute_path);
            if found.reason == "Verified" {
                let found = if only_short_codes(game, database) {
                    without_a_name(&game.platform, &catalogues)
                } else {
                    found
                };
                return Guidance {
                    checked: last_read(game, database),
                    ..found
                };
            }
            if Outcome::of(found.reason) == Outcome::NotCheckedYet {
                checked_already(game, database, &catalogues).unwrap_or(found)
            } else {
                found
            }
        }
        Err(error) => explain(
            game,
            present,
            unchanged,
            0,
            DatProvenanceFreshness::Unknown,
            Err(&error),
            None,
        ),
    }
}

/// When the file of a verified game was last read, in a person's words. A
/// result saved from an earlier checksum says so: it knows the game, but only
/// reading the file checks what is in it now.
pub(super) fn last_read(game: &Game, database: &Database) -> Option<String> {
    use archivefs_core::dat::library_identity_summary::DatVerificationState as State;
    let saved = database
        .library_dat_identities_for_item(game.archive.id)
        .ok()?;
    let verified: Vec<_> = saved
        .iter()
        .filter(|row| matches!(row.verification_state, State::VerifiedSingleMatch { .. }))
        .collect();
    let read = verified.iter().map(|row| row.audited_at.as_str()).max()?;
    let day = read.get(..10)?;
    // A read after a result was saved without one makes up for it, whichever
    // catalogue the read was for.
    let reused = verified
        .iter()
        .filter_map(|row| row.saved_without_read_at.as_deref())
        .max();
    Some(if reused.is_some_and(|saved| saved > read) {
        format!(
            "EmuWiz last read this file on {day}. It was not read again for the newest result, because its size and dates show no change since. To read it again, use Re-check this game."
        )
    } else {
        format!("EmuWiz read this file on {day}.")
    })
}

/// Whether every catalogue that verified the game names games by short codes
/// (a MAME software list).
fn only_short_codes(game: &Game, database: &Database) -> bool {
    use archivefs_core::dat::library_identity_summary::DatVerificationState as State;
    let saved = database.library_dat_identities_for_item(game.archive.id);
    let mut verified = saved
        .unwrap_or_default()
        .into_iter()
        .filter(|row| matches!(row.verification_state, State::VerifiedSingleMatch { .. }))
        .peekable();
    verified.peek().is_some()
        && verified.all(|row| archivefs_core::names_games_by_short_code(row.source.ecosystem))
}

/// Verified, and no file name to be had from it. The way on is a catalogue
/// with file names, where this system has one that is not in use here.
fn without_a_name(platform: &str, catalogues: &[InstalledCatalogueSummary]) -> Guidance {
    use archivefs_core::canonical_platform_for_alias as system_of;
    use archivefs_core::dat::coverage_expectations::{
        ExpectedAuthoritativeSource::Dat, PlatformCoverageExpectation as Expected,
        expected_authoritative_coverage,
    };
    use archivefs_core::dat::model::DatEcosystem::{NoIntro, Redump};
    let there_is_one = matches!(
        expected_authoritative_coverage(Some(platform)),
        Expected::ExpectedAuthoritativeSource { source, .. }
            if matches!(source.source, Dat(NoIntro | Redump))
    );
    let in_use = catalogues.iter().any(|row| {
        row.enabled
            && row.platform.confirmed().and_then(|of| system_of(of)) == system_of(platform)
            && !archivefs_core::names_games_by_short_code(row.ecosystem.confirmed().copied())
    });
    let action = if there_is_one && !in_use {
        Action::AddCatalogue
    } else {
        Action::Review
    };
    guidance("Verified", verified_by_short_code(), action)
}

/// `found`, unless it sends the person to a check that would only repeat what
/// `answered` says.
pub(super) fn unless_answered(found: Guidance, answered: Option<&AnsweredBefore>) -> Guidance {
    let could_repeat = matches!(
        Outcome::of(found.reason),
        Outcome::NotRecognised | Outcome::NotCheckedYet
    ) || found.reason == NO_USABLE_RESULT;
    match answered {
        Some(answered) if could_repeat => nothing_new(answered),
        _ => found,
    }
}

/// Of an `.rvz` file the disc inside was compared: "do not list this file" and
/// "may not cover this kind of file" would both be wrong about it.
fn about_the_disc(found: Guidance, path: &std::path::Path) -> Guidance {
    let asked = found.checked.is_some() && found.reason == "No catalogue match";
    if !(asked && archivefs_core::dat::rvz_disc::is_rvz(path)) {
        return found;
    }
    Guidance {
        explanation: "EmuWiz read the whole disc in this file: this disc is in none of the lists installed for its system. This does not prove that the disc is bad. EmuWiz checks it again by itself when a list is added or updated.".into(),
        ..found
    }
}

/// Neither the file nor a catalogue changed since the check that `answered`
/// describes: checking again is not offered as the way forward.
fn nothing_new(answered: &AnsweredBefore) -> Guidance {
    let with = match &answered.only_list {
        Some(name) => format!("\u{201c}{name}\u{201d}"),
        None if answered.lists == 1 => "1 catalogue".into(),
        None => format!("{} catalogues", answered.lists),
    };
    Guidance {
        checked: Some(format!("Checked on {} with {with}.", answered.date)),
        ..match &answered.undecided {
            None => guidance(
                "No catalogue match",
                "The catalogues installed for this game's system do not list this file. This does not prove the file is corrupt: they may simply not cover this kind of file. EmuWiz checks it again by itself when a catalogue is added or updated.",
                Action::AddCatalogue,
            ),
            Some(reason) => guidance(CHECKED_WITHOUT_MATCH, reason, Action::AddCatalogue),
        }
    }
}

/// A check that settled nothing saves no result, but it was a check: "Not
/// checked yet" would send the person round in circles.
pub(super) fn checked_already(
    game: &Game,
    database: &Database,
    catalogues: &[InstalledCatalogueSummary],
) -> Option<Guidance> {
    let path = &game.archive.absolute_path;
    let last = checked_without_result(database, game.archive.id, path).ok()??;
    let with = catalogues
        .iter()
        .find(|row| {
            matches!(&row.reference, CatalogueRef::Local { source_id, .. } if *source_id == last.source_id)
        })
        .map(|row| format!(" with \u{201c}{}\u{201d}", row.display_name))
        .unwrap_or_default();
    Some(Guidance {
        checked: Some(format!("Checked on {}{with}.", last.date)),
        ..guidance(
            if last.settled {
                CHECKED_WITHOUT_MATCH
            } else {
                CHECK_NOT_FINISHED
            },
            last.reason,
            Action::Recheck,
        )
    })
}

/// Whether Game Details may call this game's DAT match current anywhere on
/// the page (the Region note included): only the panel's own answer, once
/// its worker has re-read this game's saved rows. Before that nothing says
/// Verified, whatever the Library decided at load.
pub(super) fn dat_verified_now(_game: &Game, panel: Option<&Guidance>) -> bool {
    panel.is_some_and(|guidance| guidance.reason == "Verified")
}

/// Current only when the Library's strict current-evidence decision
/// (`dat_exact`, set only from `current_library_dat_evidence`) holds and no
/// saved row is stale; Stale when one is; otherwise Unknown. A saved
/// exact-match row alone never makes evidence current.
pub(super) fn freshness(game: &Game, stale: bool) -> DatProvenanceFreshness {
    if stale {
        DatProvenanceFreshness::Stale
    } else if game.dat_exact.is_some() {
        DatProvenanceFreshness::Current
    } else {
        DatProvenanceFreshness::Unknown
    }
}

/// How many saved checks exist for this game, and whether its evidence is
/// stale now: a row is marked stale, or the Library loaded current proof
/// that no saved row still confirms when re-read here (the file changed,
/// moved or became another file-system object since the Library loaded).
pub(super) fn saved_evidence(game: &Game, database: &Database) -> Result<(usize, bool), String> {
    let checks = database
        .library_dat_identities_for_item(game.archive.id)
        .map_err(|e| e.to_string())?;
    let mut stale = false;
    let mut confirmed = false;
    for check in &checks {
        let summary = database
            .library_dat_identity_summary_for_item(
                game.archive.id,
                &check.source.source_id,
                None,
                None,
                true,
            )
            .map_err(|e| e.to_string())?;
        match summary.map(|s| s.provenance_freshness) {
            Some(DatProvenanceFreshness::Stale) => stale = true,
            Some(DatProvenanceFreshness::Current) => confirmed = true,
            _ => (),
        }
    }
    Ok((
        checks.len(),
        stale || (game.dat_exact.is_some() && !confirmed),
    ))
}

/// `format_exclusion` is reserved for a reason supplied by the owning audit
/// preview. Do not infer catalogue compatibility or exact format support from
/// file extensions, catalogue counts, a provider title or scan identification.
pub(super) fn explain(
    game: &Game,
    present: bool,
    unchanged: bool,
    saved_checks: usize,
    freshness: DatProvenanceFreshness,
    catalogues: Result<&[InstalledCatalogueSummary], &str>,
    format_exclusion: Option<&str>,
) -> Guidance {
    // Current evidence already proved the audited file object is unchanged,
    // which is stronger than the scan's size/mtime baseline; a re-checked
    // file whose scan row is older must not be called changed. A file that
    // is gone now is reported whatever the evidence said at load.
    let current = freshness == DatProvenanceFreshness::Current;
    if !present || (!unchanged && !current) || freshness == DatProvenanceFreshness::Stale {
        return guidance(
            "File evidence stale or changed",
            if !present {
                "The game file is unavailable. Reconnect its location, then re-check it against a DAT."
            } else if !unchanged {
                "The current file metadata does not agree with the saved scan, or the scan has no comparison baseline. Re-check before relying on a saved content result."
            } else {
                "The saved audit needs a re-check because its file evidence or catalogue revision is stale."
            },
            Action::Recheck,
        );
    }
    let catalogues = match catalogues {
        Ok(rows) => rows,
        Err(_) => {
            return guidance(
                "Catalogue status unavailable",
                "The catalogue inventory could not be read. Open DATs & Verification to check its status; no verification was concluded.",
                Action::SelectDat,
            );
        }
    };
    let platform = archivefs_core::canonical_platform_for_alias(&game.platform);
    let compatible: Vec<_> = catalogues
        .iter()
        .filter(|row| {
            row.enabled
                && platform.is_some()
                && row
                    .platform
                    .confirmed()
                    .and_then(|p| archivefs_core::canonical_platform_for_alias(p))
                    == platform
        })
        .collect();
    if compatible.is_empty() {
        let enabled: Vec<_> = catalogues.iter().filter(|row| row.enabled).collect();
        let (reason, explanation) = if catalogues.is_empty() {
            (
                "No trusted DAT configured",
                "No enabled DAT is configured. Explicitly import or enable compatible local game identification data, then Preview and confirm a check. No game verification has been attempted by opening this page.",
            )
        } else if enabled.is_empty() {
            (
                "Configured DAT unavailable or disabled",
                "DAT sources are registered, but none is enabled and available in the catalogue inventory. Restore or enable compatible local data before checking content; no mismatch was concluded.",
            )
        } else if platform.is_some()
            && enabled.iter().all(|row| {
                row.platform
                    .confirmed()
                    .and_then(|p| archivefs_core::canonical_platform_for_alias(p))
                    .is_some()
            })
        {
            (
                "Catalogue does not cover this system",
                "The enabled catalogues are assigned to other systems. This is a coverage gap, not a mismatch with this game. Import or select compatible data explicitly; no game check starts here.",
            )
        } else {
            (
                "Catalogue system coverage unresolved",
                "An enabled catalogue has unknown or ambiguous system coverage, or this game's system is unresolved. Review its system assignment before checking content. This does not establish a match or a mismatch.",
            )
        };
        return guidance(reason, explanation, Action::SelectDat);
    }
    if !compatible
        .iter()
        .any(|row| row.availability == CatalogueAvailability::Ready && row.capabilities.verify)
    {
        if compatible.iter().any(|row| {
            matches!(
                row.availability,
                CatalogueAvailability::AggregateFolder { .. } | CatalogueAvailability::Ready
            )
        }) {
            return guidance(
                "Catalogue selection required",
                "The assigned source is a folder of catalogues, or does not support game verification. Select an individual game DAT in the existing verification workflow; validating the same source alone will not select one.",
                Action::SelectDat,
            );
        }
        let reason = compatible
            .first()
            .map(|row| row.availability.reason())
            .unwrap_or("");
        return guidance(
            "Catalogue not validated or unavailable",
            format!(
                "A catalogue is assigned to this system, but none is ready for exact verification. {reason} Open DATs & Verification to validate it or restore an available catalogue."
            ),
            Action::Validate,
        );
    }
    if let Some(reason) = format_exclusion {
        return guidance(
            "File format unsupported for exact verification",
            format!(
                "This representation cannot be verified exactly: {reason}. Review the supported content and catalogue in the existing verification workflow."
            ),
            Action::SelectDat,
        );
    }
    // Only the existing library projection can supply this exact-match flag.
    if game.dat_exact.is_some() && freshness == DatProvenanceFreshness::Current {
        return guidance(
            "Verified",
            "A saved exact DAT match stands behind this. This is separate from whether the game is ready to play.",
            Action::Review,
        );
    }
    // The current-evidence integration belongs to the persistence owner. A
    // scan comparison or Unknown summary must never stand in for that proof.
    if game.dat_exact.is_some() {
        return guidance(
            "Saved exact match; freshness needs checking",
            "An exact DAT match was saved, but current file and catalogue freshness has not been established here. Re-check before relying on it as current verification. Catalogue installation and a later library scan cannot renew an earlier audit.",
            Action::Recheck,
        );
    }
    if let Some(note) = game.weak_storage_note() {
        return guidance(game.dat_identity_summary(), note, Action::Recheck);
    }
    if let Some(note) = game.title_without_read_note() {
        return guidance(TITLE_KNOWN, note, Action::Recheck);
    }
    match game.dat_state {
        Some(LibraryDatState::NoMatch) => guidance(
            "No catalogue match",
            "An earlier check found this file in none of the catalogues it asked. This does not prove the file is corrupt. Since then the file or a catalogue changed, or there is a catalogue it was not compared with, so checking it again can find it now.",
            Action::Recheck,
        ),
        // The catalogue already knows this exact file, and only as a bad dump:
        // another check would find the same, so the person is shown the
        // evidence, never sent to check again.
        Some(LibraryDatState::KnownBadDump) => guidance(
            archivefs_core::dat::title_choice::KNOWN_BAD_DUMP,
            archivefs_core::dat::title_choice::KNOWN_BAD_DUMP_ANY_SENTENCE,
            Action::Review,
        ),
        Some(LibraryDatState::PartOfDisc) => guidance(
            archivefs_core::dat::title_choice::PART_OF_DISC,
            archivefs_core::dat::title_choice::PART_OF_DISC_SENTENCE,
            Action::Review,
        ),
        Some(
            LibraryDatState::Verified | LibraryDatState::Probable | LibraryDatState::Ambiguous,
        ) => guidance(
            "Audit needs review",
            "The saved evidence is weak, ambiguous or conflicting; it does not establish one exact game identity. Review the evidence before choosing the next audit.",
            Action::Review,
        ),
        None if saved_checks > 0 => guidance(
            NO_USABLE_RESULT,
            "A saved audit exists but did not establish an applicable exact match or a reliable no-match result. Review its evidence and re-check; this is not a new no-match verdict.",
            Action::Recheck,
        ),
        None => guidance(
            "Audit not yet performed",
            "A compatible catalogue is ready, but no applicable DAT audit result is saved for this game. Catalogue installation and validation do not check game content. Open Audit to select the catalogue and preview eligible files; nothing starts from this page.",
            Action::Audit,
        ),
    }
}

impl super::App {
    pub(super) fn detail_verification_guidance(&mut self, ui: &mut eframe::egui::Ui, game: &Game) {
        // Preserve already-loaded non-exact audit outcomes on the first frame,
        // while the read-only guidance worker loads. These are saved results,
        // not assertions that the file or catalogue is current.
        if game.dat_exact.is_none() && game.dat_state.is_some() {
            ui.small("Saved DAT audit result (not a current freshness check)");
            ui.label(format!("DAT: {}", game.dat_identity_summary()));
        }
        self.review.verification_guidance.poll(game, ui.ctx());
        let guidance = self.review.verification_guidance.result.clone();
        let Some(guidance) = guidance else {
            ui.strong("DAT: checking verification guidance…");
            ui.label("Reading saved evidence and catalogue status; no content audit is running.");
            return;
        };
        let one_game = Action::one_game_check(game, Some(&guidance));
        // A game the page already calls verified (by a saved or earlier proof)
        // is never asked to set up a catalogue.
        let identity_verified = self
            .detail_identity_wording(game)
            .is_some_and(|identity| identity.is_verified());
        use archivefs_core::dat::game_check::CheckFix;
        let other = (!dat_verified_now(game, Some(&guidance)))
            .then(|| self.review.verification_guidance.other_version.clone())
            .flatten();
        let check = self
            .auto_identify
            .counts
            .as_ref()
            .and_then(|counts| counts.by_game.get(&game.archive.id))
            .cloned();
        // The card already says what the last check found. A count that still
        // says "not checked" is older than an answer that holds.
        let said = guidance.checked.is_some() && !dat_verified_now(game, Some(&guidance));
        let answered_since = (guidance.action == Action::AddCatalogue
            && check
                .as_ref()
                .is_some_and(|check| check.fix() == Some(CheckFix::CheckNow)))
            || check
                .as_ref()
                .is_some_and(|check| verified_since_the_count(&guidance, &check.why));
        let mut route = None;
        let mut more = false;
        match check.filter(|check| check.fix().is_some() && !answered_since) {
            // One problem, one button: the step that really helps. The older
            // card, with its own button, stays one click away.
            Some(check) => {
                let view = self.choice_card_for(game, &check);
                let can_choose = match &view {
                    Some(ChoiceCard::Choose) => Some(true),
                    Some(ChoiceCard::SeePossible) => Some(false),
                    _ => None,
                };
                let (headline, sentence, button) = match view {
                    // Nothing to choose: say why, with the way to see why.
                    Some(ChoiceCard::Explained(why)) => (
                        "Checked, not settled",
                        why,
                        Some((
                            "See why",
                            super::routes::Route::ReviewIdentity(game.archive.id),
                        )),
                    ),
                    // Verified by other proof: no list is needed, none is asked for.
                    _ if verified_needs_no_catalogue(&check.why, identity_verified) => {
                        (NOT_NEEDED, NOT_NEEDED_SENTENCE.to_string(), None)
                    }
                    _ => {
                        let button = check
                            .fix()
                            .and_then(|fix| card_button(fix, game, one_game, can_choose));
                        match worth_another_check(&guidance) {
                            Some((headline, sentence))
                                if check.why
                                    == archivefs_core::dat::game_check::CheckWhy::Ready =>
                            {
                                (headline, sentence, button)
                            }
                            _ => (card_headline(&check.why), card_sentence(&check), button),
                        }
                    }
                };
                route = show_one_problem(ui, headline, &sentence, button);
                // A read of what is recorded that failed: said, and read again
                // only when asked (otherwise this card stays without an answer).
                if self.review.knowledge_failed == Some(game.archive.id) {
                    ui.label("EmuWiz could not read what it has recorded for this game.");
                    if ui.button("Read again").clicked() {
                        self.read_identity_again(game.archive.id);
                    }
                }
                show_other_version(ui, other.as_ref());
                ui.collapsing("More for this game", |ui| {
                    more = show(ui, &guidance, one_game, None, identity_verified);
                });
            }
            None => {
                more = show(ui, &guidance, one_game, other.as_ref(), identity_verified);
                let check = self
                    .auto_identify
                    .counts
                    .as_ref()
                    .and_then(|counts| counts.by_game.get(&game.archive.id));
                match check {
                    // The card already says what the last check found.
                    // A count from before it was verified says nothing now.
                    _ if said || answered_since => {}
                    // A reason with nothing to press (old location, no match).
                    Some(check) => {
                        ui.add(eframe::egui::Label::new(no_match_or(check, game)).wrap());
                    }
                    // The reason is not known yet. If a running game is why,
                    // say so here, where the player is looking.
                    None => {
                        if let Some(running) = self.auto_identify.held_by_game() {
                            ui.add(
                                eframe::egui::Label::new(format!(
                                    "Identification is paused while {running} is running. It continues when you stop playing."
                                ))
                                .wrap(),
                            );
                        }
                    }
                }
            }
        }
        if more {
            // Navigation only: the existing workflow owns selection,
            // population preview and explicit audit confirmation.
            route = Some(guidance.action.route(game));
        }
        if let Some(route) = route {
            // The catalogues page opens for this game's system, not as the
            // general page: the right catalogue is named there, one click away.
            if opens_catalogues_for(&route, game) {
                self.review.dat_context = Some((game.archive.id, game.platform.clone()));
                self.review.dat_back = None;
            }
            self.go_verification(route);
        }
    }

    /// What the card offers for a game that fits several entries, read from
    /// the saved result the review page reads (once). `None` until it is read
    /// and for every other reason.
    fn choice_card_for(
        &mut self,
        game: &Game,
        check: &archivefs_core::dat::game_check::GameCheck,
    ) -> Option<ChoiceCard> {
        use archivefs_core::dat::game_check::CheckFix;
        if check.fix() != Some(CheckFix::ChooseMatch) {
            return None;
        }
        let id = game.archive.id;
        self.ensure_identity_knowledge(id);
        if self.review.knowledge_for != Some(id) {
            return None;
        }
        let saved = self
            .review
            .knowledge
            .as_ref()
            .and_then(|known| known.saved.as_deref());
        Some(choice_card(
            saved,
            &game.archive.relative_path.to_string_lossy(),
        ))
    }

    /// Opens a verification route for a game. Check Games without a system
    /// (where a game whose system is unknown is sent) opens on its system
    /// list, never on a system chosen there earlier.
    pub(super) fn go_verification(&mut self, route: super::routes::Route) {
        use super::routes::{Route, Section};
        if route == Route::Section(Section::Check) {
            self.check_platform = None;
            self.verification = None;
        }
        self.go(route);
    }
}

/// The catalogues page, reached from a game whose system is known: it opens
/// for that system. A game with no known system has none to open it for.
pub(super) fn opens_catalogues_for(route: &super::routes::Route, game: &Game) -> bool {
    *route == super::routes::Route::Section(super::routes::Section::Dat)
        && archivefs_core::canonical_platform_for_alias(&game.platform).is_some()
}

/// A count that calls a game not checked is older than its verification.
fn verified_since_the_count(
    guidance: &Guidance,
    why: &archivefs_core::dat::game_check::CheckWhy,
) -> bool {
    guidance.reason == "Verified" && *why == archivefs_core::dat::game_check::CheckWhy::Ready
}

/// The heading and sentence for a game that a count calls not checked, though
/// it was, without a result. For a verified game `checked` says when its file
/// was read: that check did settle it.
fn worth_another_check(guidance: &Guidance) -> Option<(&'static str, String)> {
    if guidance.reason == "Verified" {
        return None;
    }
    let checked = guidance.checked.as_ref()?;
    let outcome = Outcome::of(guidance.reason);
    Some(match outcome {
        Outcome::CheckNotFinished => (
            outcome.headline(),
            format!("{checked} {}", outcome.next_step()),
        ),
        _ => (
            "Worth checking again",
            format!(
                "{checked} That check settled nothing. The file or a catalogue may have changed since, so another check can find something new."
            ),
        ),
    })
}

/// The card's heading for each reason: it says what the player needs to do,
/// never "needs setup" for a game whose system is not even known.
fn card_headline(why: &archivefs_core::dat::game_check::CheckWhy) -> &'static str {
    use archivefs_core::dat::collection_counts::WaitingFor;
    use archivefs_core::dat::game_check::CheckWhy;
    match why {
        CheckWhy::Ready | CheckWhy::TriedAgainLater => "Not checked yet",
        CheckWhy::NoMatch => "Not recognised",
        CheckWhy::Unsettled(_) => "Checked, not settled",
        CheckWhy::NeedsChoice => "Needs your choice",
        CheckWhy::FileMoved => "Old location",
        CheckWhy::NeedsCheckingAgain | CheckWhy::CheckedAgainLater => {
            "Checked before, to be checked again"
        }
        CheckWhy::Waiting(WaitingFor::SystemKnown) => "Needs a system",
        CheckWhy::Waiting(WaitingFor::Catalogue) => "No catalogue yet",
        CheckWhy::Waiting(WaitingFor::KindNotListed) => "No catalogue for this kind of file",
        CheckWhy::Waiting(WaitingFor::FileAccess) => "File not reachable",
        CheckWhy::Waiting(WaitingFor::NetworkStorage) => "On network storage",
    }
}

/// The sentence under the card's heading. The heading already says "Not
/// checked yet" or "No catalogue yet", so the sentence adds what the heading
/// does not and says what to do, instead of repeating it.
fn card_sentence(check: &archivefs_core::dat::game_check::GameCheck) -> String {
    use archivefs_core::dat::collection_counts::WaitingFor;
    use archivefs_core::dat::game_check::CheckWhy;
    match &check.why {
        CheckWhy::Ready => "A catalogue is ready, so it can be checked now.".into(),
        CheckWhy::Waiting(WaitingFor::Catalogue) => {
            "None of your catalogues covers this system yet.".into()
        }
        _ => check.sentence(),
    }
}

/// [`card_sentence`], of an `.rvz` file about the disc inside it.
fn no_match_or(check: &archivefs_core::dat::game_check::GameCheck, game: &Game) -> String {
    match check.why {
        archivefs_core::dat::game_check::CheckWhy::NoMatch => {
            check.sentence_for(&game.archive.absolute_path)
        }
        _ => card_sentence(check),
    }
}

/// A game the page already calls verified whose only problem is that no
/// catalogue is in use: nothing to set up, so the card must not ask.
fn verified_needs_no_catalogue(
    why: &archivefs_core::dat::game_check::CheckWhy,
    identity_verified: bool,
) -> bool {
    use archivefs_core::dat::collection_counts::WaitingFor;
    use archivefs_core::dat::game_check::CheckWhy;
    identity_verified
        && matches!(
            why,
            CheckWhy::Waiting(WaitingFor::Catalogue | WaitingFor::KindNotListed)
        )
}

/// What the card offers for a game that fits several entries.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ChoiceCard {
    /// The same bytes under several titles: the person can choose.
    Choose,
    /// Entries that only resemble the file: the page lists them.
    SeePossible,
    /// Nothing to choose; this sentence says why.
    Explained(String),
}

/// Decides the card from the saved result (the same decision the review page
/// makes with `match_case`).
fn choice_card(
    saved: Option<&archivefs_core::dat::library_identity_summary::PersistedLibraryDatIdentity>,
    file_name: &str,
) -> ChoiceCard {
    use archivefs_core::dat::title_choice::{match_case, no_choice_sentence};
    let Some(saved) = saved else {
        return ChoiceCard::Explained(nothing_to_choose_sentence(file_name).into());
    };
    let name = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    match match_case(saved, name) {
        Some(case) if case.can_choose() => ChoiceCard::Choose,
        Some(_) => ChoiceCard::SeePossible,
        // Only when the several entries are one title listed again.
        None if archivefs_core::dat::title_choice::is_one_title_listed_again(saved) => {
            ChoiceCard::Explained(
                "The catalogue lists the same title more than once, so there is nothing to choose between."
                    .into(),
            )
        }
        None => ChoiceCard::Explained(
            no_choice_sentence(saved)
                .unwrap_or_else(|| nothing_to_choose_sentence(file_name).to_string()),
        ),
    }
}

/// Said on the card where a game fits several entries but EmuWiz has nothing
/// saved to choose from, so the missing button is explained, not just absent.
/// Only the reason that applies: an archive file, or else several catalogues
/// (read from the file ending, so a 7z named .zip gets the other sentence).
fn nothing_to_choose_sentence(file_name: &str) -> &'static str {
    let lower = file_name.to_ascii_lowercase();
    if [".zip", ".7z", ".rar"]
        .iter()
        .any(|end| lower.ends_with(end))
    {
        "EmuWiz cannot offer a choice for games inside an archive yet."
    } else {
        "Several catalogues cover this system, so EmuWiz cannot offer a choice yet."
    }
}

/// The card's heading: it is about the catalogue check, so it never reads as a
/// second answer to "is this game verified?".
pub(super) const CARD_NAME: &str = "Catalogue check";
/// Said for a game that is already verified when no catalogue is in use now.
pub(super) const NOT_NEEDED: &str = "not needed";
pub(super) const NOT_NEEDED_SENTENCE: &str =
    "This game is already verified, so no catalogue has to be set up for it.";

/// The card for one problem: its heading, the one sentence and the one button
/// (if any). Returns where the button leads when it was pressed.
fn show_one_problem(
    ui: &mut eframe::egui::Ui,
    headline: &str,
    sentence: &str,
    button: Option<(&'static str, super::routes::Route)>,
) -> Option<super::routes::Route> {
    let mut route = None;
    ui.strong(format!("{CARD_NAME}: {headline}"));
    ui.add(eframe::egui::Label::new(sentence).wrap());
    if let Some((label, to)) = button
        && ui.button(label).clicked()
    {
        route = Some(to);
    }
    route
}

/// The card's one button: the next step that really helps. "Check now" is the
/// game's own one-game check; a choice of match says so only when choosing
/// would verify the game.
fn card_button(
    fix: archivefs_core::dat::game_check::CheckFix,
    game: &Game,
    one_game: Action,
    can_choose: Option<bool>,
) -> Option<(&'static str, super::routes::Route)> {
    use archivefs_core::dat::game_check::CheckFix;
    match fix {
        CheckFix::CheckNow => Some(("Check now", one_game.route(game))),
        // Nothing saved to show (several catalogues, a member inside an
        // archive, not read yet): a button would lead to an empty page.
        CheckFix::ChooseMatch if can_choose.is_none() => None,
        CheckFix::ChooseMatch if can_choose == Some(false) => Some((
            "See the possible matches",
            super::routes::Route::ReviewIdentity(game.archive.id),
        )),
        other => why_unchecked_button(other, game),
    }
}

/// The existing page for each fix. `None` for the one-game check: the card above
/// already points to its one button, so it is not repeated.
fn why_unchecked_button(
    fix: archivefs_core::dat::game_check::CheckFix,
    game: &Game,
) -> Option<(&'static str, super::routes::Route)> {
    use super::routes::{Route, Section};
    use archivefs_core::dat::game_check::CheckFix;
    Some(match fix {
        CheckFix::CheckNow => return None,
        CheckFix::ChooseMatch => ("Choose the match", Route::ReviewIdentity(game.archive.id)),
        // This game's own review page holds "Choose system": the player does
        // not have to find the game again on a general page.
        CheckFix::SetSystem => ("Choose the system", Route::ReviewIdentity(game.archive.id)),
        CheckFix::SeeEvidence => ("See why", Route::ReviewIdentity(game.archive.id)),
        CheckFix::AddCatalogue => ("Get a catalogue", Route::Section(Section::Dat)),
        CheckFix::ReconnectStorage => ("Open game folders", Route::LibraryFolders),
    })
}

fn show_other_version(ui: &mut eframe::egui::Ui, other_version: Option<&OtherVersion>) {
    if let Some(found) = other_version {
        for line in [found.sentence().as_str(), found.next_step()] {
            ui.add(eframe::egui::Label::new(line).wrap());
        }
    }
}

/// The card states the result and its evidence. Its own button is kept for
/// setup and for opening a saved result; the one-game check itself has one
/// button, `one_game`, under "More for this game", so the card points there
/// instead of repeating it.
fn show(
    ui: &mut eframe::egui::Ui,
    guidance: &Guidance,
    one_game: Action,
    other_version: Option<&OtherVersion>,
    identity_verified: bool,
) -> bool {
    let outcome = Outcome::of(guidance.reason);
    if outcome == Outcome::NeedsSetup && identity_verified {
        // Verified by other proof: nothing to set up, nothing to press.
        ui.strong(format!("{CARD_NAME}: {NOT_NEEDED}"));
        ui.add(eframe::egui::Label::new(NOT_NEEDED_SENTENCE).wrap());
        return false;
    }
    ui.strong(format!("{CARD_NAME}: {}", outcome.headline()));
    if let Some(checked) = &guidance.checked {
        ui.add(eframe::egui::Label::new(checked).wrap());
    }
    if outcome == Outcome::CheckedWithoutMatch {
        ui.label(format!("The catalogue {}", outcome.next_step()));
    } else {
        ui.label(outcome.next_step());
    }
    if guidance.has_no_name() {
        ui.add(eframe::egui::Label::new(&guidance.explanation).wrap());
    }
    show_other_version(ui, other_version);
    let clicked = if matches!(guidance.action, Action::Audit | Action::Recheck) {
        ui.label(format!(
            "To check it{}, use {} under More for this game.",
            if guidance.checked.is_some() {
                " again"
            } else {
                ""
            },
            one_game.label()
        ));
        false
    } else {
        if guidance.has_no_name() && guidance.action == Action::AddCatalogue {
            ui.label("A catalogue with file names for this system can name it.");
        } else if guidance.action == Action::AddCatalogue {
            ui.label("Neither the file nor a catalogue has changed since, so checking it again now would find the same. EmuWiz checks it again by itself when you add or update a catalogue.");
        }
        ui.button(guidance.action.label()).clicked()
    };
    let notes = |ui: &mut eframe::egui::Ui| {
        ui.small(match guidance.action {
            Action::Review => "Opens this game's saved result.",
            Action::AddCatalogue => "Opens your catalogues. Nothing is changed by opening them.",
            _ => "You will see a preview first. Nothing is checked until you confirm.",
        });
        ui.small(
            "Verification is about this game's identity. Whether it can launch is shown separately under Launch readiness.",
        );
    };
    let blue = crate::ui::theme::blue_profile(ui);
    if !blue {
        notes(ui);
    }
    ui.collapsing("Technical details", |ui| {
        if blue {
            notes(ui);
        }
        ui.strong(format!("DAT: {}", guidance.reason));
        ui.label(&guidance.explanation);
    });
    clicked
}
