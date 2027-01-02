//! Game Details "At a glance": saved facts about one catalogue entry, plus
//! links between the entries of one disc set.
//!
//! Presentation only. Each value comes from existing saved or checked
//! evidence and carries its limits; anything else reads "Not recorded". The
//! one inference is a region hint from the file name, labelled as a hint on
//! screen and never stored. No row here says a game can be played: that answer
//! belongs to the readiness card alone.

use super::{
    launch_readiness_summary::{
        GameReadinessSummary, ReadinessAction, ReadinessFreshness, ReadinessPresentationState,
    },
    library::{Detail, Game, SharedLibrary, media_kind_label},
};
use crate::{
    media_sets_page::record_from_catalogue,
    multidisc_launch_view::{DiscGuidance, MultiDiscLaunchContext},
    ui::theme,
};
use archivefs_core::identity_source::whdload::names::{NAMED_FROM_WHDLOAD_DATA, WhdloadName};
use archivefs_core::{
    ArchiveKind, MANUAL_PLATFORM_SOURCE,
    media_set::{MediaRecord, index_media, resolve_index},
};
use eframe::egui::{self, RichText};

const NOT_RECORDED: &str = "Not recorded";
const CHECKING: &str = "Checking…";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Tone {
    Plain,
    Good,
    Warning,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct Fact {
    pub label: &'static str,
    pub value: String,
    pub note: Option<String>,
    pub tone: Tone,
    /// The shared explanation of the format, shown when asked for.
    pub about: Option<String>,
}

/// The evidence available right now. `None` means "not known yet".
#[derive(Clone, Copy, Default)]
pub(super) struct Sources<'a> {
    pub detail: Option<&'a Detail>,
    pub detail_failed: bool,
    pub readiness: Option<&'a GameReadinessSummary>,
    /// The selected value and its source, from the shared metadata resolver.
    pub region: Option<(&'a str, &'a str)>,
    pub region_checked: bool,
    /// The region and catalogue of a saved exact DAT match of this file.
    pub dat_region: Option<(&'a str, &'a str)>,
    /// That match still holds against the current catalogue.
    pub dat_current: bool,
    /// What the WHDLoad name list says this install is called, when it has an
    /// entry for exactly this name. A name from a list, never verification.
    pub whdload: Option<&'a WhdloadName>,
    pub discs: Option<&'a str>,
    /// The copy the launch check names, when known exactly (else the row
    /// names the copy and says nothing about who chose it).
    pub shown_copy: Option<ShownCopy>,
}

/// The disc set of one entry, worked out away from the UI thread.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct DiscLookup {
    pub game: i64,
    pub library: usize,
    pub guidance: DiscGuidance,
    /// "3 discs" / "3 discs · disc 2 of 3 isn't here", only when the number of
    /// discs is certain (a catalogue or a confirmed list), never from names.
    pub certain: Option<String>,
    /// Label and game of each other disc that has its own library entry.
    pub links: Vec<(String, i64)>,
}

/// The current game's lookup, and which game and library it was asked for.
#[derive(Default)]
pub(super) struct State {
    asked: Option<(i64, usize)>,
    found: Option<DiscLookup>,
}

impl State {
    /// True once per game and library, when a lookup is worth starting.
    pub(super) fn should_look_up(&mut self, game: &Game, library: &SharedLibrary) -> bool {
        let key = (game.archive.id, library_key(library));
        if self.asked == Some(key) {
            return false;
        }
        self.asked = Some(key);
        self.found = None;
        names_a_disc(game) || saved_set_of(library, &game.archive.absolute_path).is_some()
    }

    /// A late answer for a game or library no longer on screen is dropped.
    pub(super) fn finish(&mut self, found: DiscLookup) {
        if self.asked == Some((found.game, found.library)) {
            self.found = Some(found);
        }
    }

    pub(super) fn discs_for(&self, game: i64, library: &SharedLibrary) -> Option<&DiscLookup> {
        self.found
            .as_ref()
            .filter(|found| found.game == game && found.library == library_key(library))
    }
}

fn library_key(library: &SharedLibrary) -> usize {
    std::sync::Arc::as_ptr(library) as usize
}

/// Filename evidence only, and only a hint: most games stop here, so opening
/// them does no catalogue work at all.
fn names_a_disc(game: &Game) -> bool {
    record_from_catalogue(&game.archive).is_some_and(|record| carries_disc_number(&record))
}

fn carries_disc_number(record: &MediaRecord) -> bool {
    record
        .evidence
        .iter()
        .any(|evidence| evidence.ordinal.is_some() || evidence.expected_count.is_some())
}

/// The saved set of several media this file belongs to, if one still counts.
fn saved_set_of<'a>(
    library: &'a SharedLibrary,
    path: &std::path::Path,
) -> Option<&'a archivefs_core::media_set::MediaSet> {
    library.saved_media_sets.iter().find(|set| {
        set.members.len() > 1
            && set
                .members
                .iter()
                .flat_map(|member| &member.representations)
                .any(|representation| representation.record.source.path == path)
    })
}

/// The set around one entry: its saved set when one still counts, otherwise
/// resolved by the core engine from that entry's folder alone. Runs on the
/// background worker: it checks disc files, which can stall on a slow or
/// disconnected drive.
pub(super) fn look_up(library: &SharedLibrary, id: i64) -> Option<DiscLookup> {
    let started = std::time::Instant::now();
    let game = library.game(id)?;
    let path = &game.archive.absolute_path;
    if let Some(set) = saved_set_of(library, path) {
        let guidance = crate::multidisc_launch_view::guidance(set, path, None);
        let members: Vec<&Game> = library
            .games
            .iter()
            .filter(|other| {
                guidance
                    .discs
                    .iter()
                    .any(|disc| disc.path.as_deref() == Some(other.archive.absolute_path.as_path()))
            })
            .collect();
        let links = disc_links(&members, id, &guidance);
        let certain = crate::multidisc_launch_view::certain_disc_line(set);
        return Some(DiscLookup {
            game: id,
            library: library_key(library),
            guidance,
            certain,
            links,
        });
    }
    let folder = path.parent()?;
    let neighbours: Vec<&Game> = library
        .games
        .iter()
        .filter(|other| {
            other.archive.last_verified_missing_at.is_none()
                && other.archive.absolute_path.parent() == Some(folder)
        })
        .collect();
    let records = neighbours
        .iter()
        .filter_map(|other| record_from_catalogue(&other.archive))
        .filter(carries_disc_number)
        .collect();
    let sets = resolve_index(index_media(records)).sets;
    let context = MultiDiscLaunchContext::for_content(&sets, path, &[]);
    let found = context
        .as_ref()
        .and_then(|context| context.sets.first())
        .map(|set| {
            let guidance = crate::multidisc_launch_view::guidance(set, path, None);
            let links = disc_links(&neighbours, id, &guidance);
            let certain = crate::multidisc_launch_view::certain_disc_line(set);
            DiscLookup {
                game: id,
                library: library_key(library),
                guidance,
                certain,
                links,
            }
        });
    log::debug!(
        "gui_v2 disc lookup: {} of {} entries in the folder, {} ms",
        neighbours.len(),
        library.games.len(),
        started.elapsed().as_millis()
    );
    found
}

fn disc_links(neighbours: &[&Game], game: i64, guidance: &DiscGuidance) -> Vec<(String, i64)> {
    guidance
        .discs
        .iter()
        .filter(|disc| !disc.this_entry)
        .filter_map(|disc| {
            let path = disc.path.as_deref()?;
            let found = neighbours
                .iter()
                .find(|other| other.archive.absolute_path == path)?;
            (found.archive.id != game).then(|| (disc.label.clone(), found.archive.id))
        })
        .collect()
}

pub(super) fn facts(game: &Game, sources: Sources<'_>) -> Vec<Fact> {
    let mut rows = vec![
        with_other_systems(system(game, sources), sources),
        region(game, sources),
        format(game, sources),
        size(game),
    ];
    if let Some(package) = sources.detail.and_then(|detail| detail.package.as_ref()) {
        rows.push(ps4_package(package));
    }
    rows.push(availability(game, sources));
    if !game.is_preservation_only() {
        rows.push(emulator(sources));
    }
    if let Some(discs) = sources.discs {
        rows.push(plain("Discs", discs.to_string(), None));
    }
    if let Some(named) = sources.whdload {
        rows.push(plain(
            "Named as",
            named.line(),
            Some(format!(
                "{NAMED_FROM_WHDLOAD_DATA}. EmuWiz did not compare the file's contents, and \
                 this does not change the game's system or file name."
            )),
        ));
    }
    rows
}

fn plain(label: &'static str, value: String, note: Option<String>) -> Fact {
    Fact {
        label,
        value,
        note,
        tone: Tone::Plain,
        about: None,
    }
}

/// Names the other systems a disk says it is for. Information only: the
/// game's system and where that came from stay as they are.
fn with_other_systems(mut row: Fact, sources: Sources<'_>) -> Fact {
    let Some(others) = sources
        .detail
        .and_then(|detail| detail.other_systems.as_ref())
    else {
        return row;
    };
    let names = others
        .named
        .iter()
        .map(|id| archivefs_core::platform::display_name_for(id))
        .collect::<Vec<_>>()
        .join(" and ");
    let says = if others.this_too {
        format!("The disk is also for {names}")
    } else {
        format!("The disk itself says it is for {names}")
    };
    row.note = Some(match row.note.take() {
        Some(note) => format!("{}. {says}.", note.trim_end_matches('.')),
        None => format!("{says}."),
    });
    row
}

fn system(game: &Game, sources: Sources<'_>) -> Fact {
    let confirmed = game.system_confirmed_note().filter(|_| sources.dat_current);
    if confirmed.is_some() {
        return plain("System", game.platform.clone(), confirmed);
    }
    let note = game.archive.platform_source.as_deref().map(|source| {
        match source {
            MANUAL_PLATFORM_SOURCE => "Set by you",
            archivefs_core::DISC_LAYOUT_PLATFORM_SOURCE => {
                "The disc image in the ZIP is an Xbox 360 one"
            }
            "header_identity" => "Worked out from the file's own header",
            "archive_member_structure" => "Worked out from the files in the ZIP",
            archivefs_core::ROMM_PLATFORM_SOURCE => "From RomM",
            _ => "Worked out from the file's location",
        }
        .to_string()
    });
    plain("System", game.platform.clone(), note)
}

/// Saved metadata first, then a saved DAT match, then a labelled hint.
fn region(game: &Game, sources: Sources<'_>) -> Fact {
    if let Some((value, source)) = sources.region {
        return plain("Region", value.to_string(), Some(format!("From {source}")));
    }
    if let Some((value, catalogue)) = sources.dat_region {
        let note = if sources.dat_current {
            format!("From the verified match in {catalogue}")
        } else {
            // Not "needs a recheck": while it is still being re-read the
            // Identity line says "Checking verification".
            format!("From a saved match in {catalogue}. Not confirmed as current.")
        };
        return plain("Region", value.to_string(), Some(note));
    }
    if !sources.region_checked || (sources.detail.is_none() && !sources.detail_failed) {
        return plain("Region", CHECKING.into(), None);
    }
    // The disc's own header carries a region letter (Wii and GameCube): read
    // from the file itself, so better than a file-name hint.
    if let Some(code) = game.archive.identity_report.as_ref().and_then(|report| {
        report.verified_value(archivefs_core::game_identity::IdentityKind::DolphinRegion)
    }) {
        return plain(
            "Region",
            format!("{code} (region letter in the disc's header)"),
            Some("Read from the disc's own header. Not checked against a catalogue.".into()),
        );
    }
    match (!is_folder(game))
        .then(|| filename_region_hint(&game.archive.absolute_path))
        .flatten()
    {
        Some(hint) => plain(
            "Region",
            format!("{hint} (filename hint)"),
            Some("Read from the file name. Not verified.".into()),
        ),
        None => plain("Region", NOT_RECORDED.into(), None),
    }
}

/// Whole tags only. Abbreviations such as `U`, `E`, `JP` or `UK` stay out:
/// the same letters mean other things in other naming schemes.
const FILENAME_REGION_TAGS: &[&str] = &[
    "Argentina",
    "Asia",
    "Australia",
    "Austria",
    "Belgium",
    "Brazil",
    "Canada",
    "Chile",
    "China",
    "Croatia",
    "Denmark",
    "Europe",
    "Finland",
    "France",
    "Germany",
    "Greece",
    "Hong Kong",
    "Hungary",
    "India",
    "Ireland",
    "Italy",
    "Japan",
    "Korea",
    "Latin America",
    "Mexico",
    "Netherlands",
    "New Zealand",
    "Norway",
    "Poland",
    "Portugal",
    "Russia",
    "Scandinavia",
    "Spain",
    "Sweden",
    "Switzerland",
    "Taiwan",
    "Turkey",
    "United Kingdom",
    "USA",
    "World",
];

/// A display hint from the file's own name, never its folders, and never
/// stored. It needs one bracketed tag, after a title, made only of whole
/// region names: `Game (USA, Europe)`. Two different tags are ambiguous.
pub(super) fn filename_region_hint(path: &std::path::Path) -> Option<String> {
    let name = path.file_stem()?.to_str()?;
    let mut tags = Vec::new();
    let mut rest = name;
    let mut title_seen = false;
    while let Some(open) = rest.find('(') {
        title_seen |= !rest[..open].trim().is_empty();
        let after = &rest[open + 1..];
        let close = after.find(')')?;
        let group = &after[..close];
        let parts: Vec<&str> = group.split(',').map(str::trim).collect();
        if parts.iter().all(|part| FILENAME_REGION_TAGS.contains(part)) {
            if !title_seen {
                return None;
            }
            tags.push(parts.join(", "));
        }
        rest = &after[close + 1..];
    }
    tags.dedup();
    match tags.as_slice() {
        [only] => Some(only.clone()),
        _ => None,
    }
}

fn is_folder(game: &Game) -> bool {
    matches!(
        ArchiveKind::from_storage(&game.archive.archive_kind),
        Some(
            ArchiveKind::ArcadeSetDirectory
                | ArchiveKind::ScummVmDirectory
                | ArchiveKind::GameDirectory
        )
    )
}

/// A printable file extension, or none at all for a folder or an odd name.
fn extension(game: &Game) -> Option<String> {
    if is_folder(game) {
        return None;
    }
    let extension = game.archive.absolute_path.extension()?.to_str()?;
    (!extension.is_empty()
        && extension.len() <= 8
        && extension.bytes().all(|byte| byte.is_ascii_alphanumeric()))
    .then(|| extension.to_ascii_uppercase())
}

/// An index file names the disc's other files without holding their data.
fn is_index_file(game: &Game) -> bool {
    extension(game).is_some_and(|extension| matches!(extension.as_str(), "CUE" | "GDI" | "M3U"))
}

fn format(game: &Game, sources: Sources<'_>) -> Fact {
    if let Some(detail) = sources.detail
        && let Some(found) = &detail.disk_format
    {
        return Fact {
            about: detail.format_about.clone(),
            ..plain("File format", found.line(), None)
        };
    }
    let kind = media_kind_label(&game.archive.archive_kind);
    let value = match (extension(game), kind) {
        (Some(extension), "ZIP" | "7z" | "RAR" | "LHA" | "Media") => extension,
        (Some(extension), kind) => format!("{extension} · {kind}"),
        (None, "Media") => NOT_RECORDED.to_string(),
        (None, kind) => kind.to_string(),
    };
    plain("File format", value, None)
}

fn size(game: &Game) -> Fact {
    let Some(bytes) = game.archive.size_bytes else {
        return plain("Size", NOT_RECORDED.into(), None);
    };
    let note = if is_index_file(game) {
        "This index file only, not the disc data it lists"
    } else {
        "At the last scan"
    };
    plain(
        "Size",
        super::library_reconciliation::human_bytes(bytes),
        Some(note.into()),
    )
}

/// What a PlayStation 4 package says about itself.
fn ps4_package(package: &archivefs_core::ps4_package::Ps4PackageFacts) -> Fact {
    let mut parts: Vec<String> = package.title.iter().cloned().collect();
    parts.extend(package.version.iter().map(|v| format!("version {v}")));
    parts.extend(package.title_id.iter().cloned());
    let value = if parts.is_empty() {
        "The package does not name its game".to_owned()
    } else {
        parts.join(" · ")
    };
    let system = package.needs_system.as_ref();
    let system = system.map(|v| format!(". Made for system software {v} or later"));
    plain(
        "Package",
        value,
        Some(format!(
            "{}{}",
            package.kind.words(),
            system.unwrap_or_default()
        )),
    )
}

fn availability(game: &Game, sources: Sources<'_>) -> Fact {
    let scope = is_index_file(game)
        .then(|| "This index file only. Can I play it? checks the files it lists.".to_string());
    let warning = |value: &str, note: Option<String>| Fact {
        label: "File",
        value: value.to_string(),
        note,
        tone: Tone::Warning,
        about: None,
    };
    let Some(detail) = sources.detail else {
        return if sources.detail_failed {
            warning("Could not be checked", None)
        } else {
            plain("File", CHECKING.into(), None)
        };
    };
    if !detail.file_present {
        return warning(
            "Not found",
            Some("The file was moved or removed, or its drive is disconnected.".into()),
        );
    }
    if game.attention {
        return warning(
            "Found, needs attention",
            Some(format!(
                "Saved status: {}. The file exists, but a scan flagged a problem.",
                game.archive.last_known_health
            )),
        );
    }
    if !detail.missing_files.is_empty() {
        return warning(
            "Incomplete game folder",
            Some(format!(
                "Missing or empty: {}. Install the game again from its package.",
                detail.missing_files.join("; ")
            )),
        );
    }
    if is_folder(game) {
        // A folder's own size and date say nothing about the files inside.
        return plain("File", "Folder found".into(), None);
    }
    if !detail.unchanged {
        return warning("Found, changed since the last scan", scope);
    }
    Fact {
        label: "File",
        value: "Found, unchanged since the last scan".to_string(),
        note: scope,
        tone: Tone::Good,
        about: None,
    }
}

/// What stands under the emulator's name, built here and nowhere else: which
/// copy it is and who picked it, then the settings folder where the check
/// names one ("Amiberry:/folder"). Any other profile id is internal and stays
/// in the technical details.
fn copy_and_settings(
    name: &str,
    profile: &str,
    saved: Option<&archivefs_core::emulator_install_choice::Choice>,
    shown: Option<ShownCopy>,
) -> Option<String> {
    let Some(settings) = settings_note(profile) else {
        return copy_in_words(name, profile, saved, shown);
    };
    // A folder's name does not say which kind of copy uses it, so without a
    // comparison nothing is said against a saved choice.
    let copy = (saved.is_none() || shown.is_some())
        .then(|| copy_in_words(name, "", saved, shown))
        .flatten();
    Some(match copy {
        Some(copy) => format!("{copy} · {settings}"),
        None => settings,
    })
}

/// The settings folder the emulator would use, where the check names it:
/// with the emulator in front ("Amiberry:/folder") or by itself.
fn settings_note(profile: &str) -> Option<String> {
    let profile = profile.trim();
    let folder = profile
        .find(":/")
        .map(|colon| &profile[colon + 1..])
        .or_else(|| profile.starts_with('/').then_some(profile))?;
    Some(format!("Settings folder: {folder}"))
}

/// Whether the copy the launch check really names (worked out on a worker
/// from the shared answer, `installation_for_play`) is the player's saved
/// choice. Absent where it could not be compared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ShownCopy {
    /// The copy shown is the saved choice.
    Saved,
    /// A choice is saved, but another copy is the one shown.
    NotSaved,
}

/// Compares the installation Play starts with the saved choice: the program
/// path (both sides resolved, so a link to the same file counts) or the
/// Flatpak app id. Reads the file system: call it on a worker.
pub(super) fn compare_with_saved(
    saved: &archivefs_core::emulator_install_choice::Choice,
    play: &archivefs_core::launch::play_installation::PlayInstallation,
) -> Option<ShownCopy> {
    use archivefs_core::emulator_install_choice::Choice;
    use archivefs_core::launch::play_installation::{InstallKind, PlayInstallation};
    let PlayInstallation::Exact(facts) = play else {
        return None;
    };
    let same = match (saved, &facts.kind) {
        (Choice::Flatpak { app_id }, InstallKind::Flatpak { app_id: shown, .. }) => app_id == shown,
        (Choice::Flatpak { .. }, _) | (Choice::Path { .. }, InstallKind::Flatpak { .. }) => false,
        (Choice::Path { path }, _) => {
            path == &facts.program
                || matches!(
                    (path.canonicalize(), facts.program.canonicalize()),
                    (Ok(a), Ok(b)) if a == b
                )
        }
    };
    Some(if same {
        ShownCopy::Saved
    } else {
        ShownCopy::NotSaved
    })
}

/// Which copy of the emulator this is and who picked it, in words the
/// player knows; the internal profile id stays in the technical details.
/// "Your choice" only when the copy shown is compared with, and is, the saved
/// one; where it can't be compared the copy is named and nothing is said
/// about who chose it.
fn copy_in_words(
    name: &str,
    profile: &str,
    saved: Option<&archivefs_core::emulator_install_choice::Choice>,
    shown: Option<ShownCopy>,
) -> Option<String> {
    use archivefs_core::emulator_install_choice::Choice;
    let id = profile.to_ascii_lowercase();
    let flatpak = id.contains("flatpak");
    let kind = if flatpak {
        Some("Flatpak")
    } else if id.contains("portable") {
        Some("portable copy")
    } else {
        None
    };
    let who = match (saved, shown) {
        (None, _) => Some("chosen automatically"),
        (Some(_), Some(ShownCopy::Saved)) => Some("your choice"),
        (Some(_), Some(ShownCopy::NotSaved)) => Some("not your saved choice"),
        // Not compared: only the kind can speak, and only against it.
        (Some(Choice::Flatpak { .. }), None) if !flatpak => Some("not your saved choice"),
        (Some(Choice::Path { .. }), None) if flatpak => Some("not your saved choice"),
        (Some(_), None) => None,
    };
    // The value above the note already names the emulator; the note adds the
    // kind of copy and who chose it, and never repeats the bare name.
    match (kind, who) {
        (Some(kind), Some(who)) => Some(format!("{name} ({kind}) · {who}")),
        (Some(kind), None) => Some(format!("{name} ({kind})")),
        (None, Some(who)) => Some(capitalised(who)),
        (None, None) => None,
    }
}

fn capitalised(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().collect::<String>() + chars.as_str())
        .unwrap_or_default()
}

/// The saved choice for the emulator whose copy is shown (an in-memory
/// answer after the first read; no file is read per frame).
fn saved_choice_for(
    name: &str,
    profile: &str,
) -> Option<archivefs_core::emulator_install_choice::Choice> {
    #[cfg(test)]
    {
        let _ = (name, profile);
        None
    }
    #[cfg(not(test))]
    {
        let id = crate::emulator_setup::chosen_copy::choice_id_for(name, profile)?;
        archivefs_core::emulator_install_choice::get(id)
    }
}

fn emulator(sources: Sources<'_>) -> Fact {
    let Some(summary) = sources.readiness else {
        return plain("Emulator", CHECKING.into(), None);
    };
    if summary.freshness == ReadinessFreshness::Stale {
        return plain("Emulator", "Needs a recheck".into(), None);
    }
    // With nothing installed the launch check names a placeholder, "none".
    if let Some(emulator) = summary
        .emulator
        .as_ref()
        .filter(|emulator| !emulator.name.eq_ignore_ascii_case("none"))
    {
        return plain(
            "Emulator",
            emulator.name.clone(),
            copy_and_settings(
                &emulator.name,
                &emulator.profile,
                saved_choice_for(&emulator.name, &emulator.profile).as_ref(),
                sources.shown_copy,
            ),
        );
    }
    if summary.status == ReadinessPresentationState::Checking {
        return plain("Emulator", CHECKING.into(), None);
    }
    if summary.primary_action == Some(ReadinessAction::ChooseEmulator) {
        return plain("Emulator", "Choose one in Can I play it?".into(), None);
    }
    match sources.detail.map(|detail| detail.installed.as_slice()) {
        Some([]) => plain("Emulator", "None found".into(), None),
        Some(installed) => plain(
            "Emulator",
            "None chosen for this game".into(),
            Some(format!("On this computer: {}", installed.join(", "))),
        ),
        None => plain("Emulator", CHECKING.into(), None),
    }
}

/// The facts as a two-column list, then the one read-only quick action.
pub(super) fn show(ui: &mut egui::Ui, game: &Game, rows: &[Fact]) {
    ui.label(RichText::new("At a glance").color(theme::muted(ui)));
    let width = ui.available_width();
    egui::Grid::new(("v2_detail_facts", game.archive.id))
        .num_columns(2)
        .spacing(egui::vec2(16.0, 8.0))
        // A row is as tall as its words in Blue, not as tall as a button.
        .min_row_height(if theme::blue_profile(ui) {
            0.0
        } else {
            ui.spacing().interact_size.y
        })
        .min_col_width(88.0)
        .max_col_width((width - 104.0).max(88.0))
        .show(ui, |ui| {
            for row in rows {
                // Both cells start at the top, or a two-line value would
                // leave its label beside the row above.
                ui.vertical(|ui| {
                    ui.label(RichText::new(row.label).color(theme::muted(ui)));
                });
                ui.vertical(|ui| {
                    let color = match row.tone {
                        Tone::Plain => ui.visuals().text_color(),
                        Tone::Good => theme::success(ui),
                        Tone::Warning => theme::warning(ui),
                    };
                    ui.add(egui::Label::new(RichText::new(&row.value).color(color)).wrap());
                    if let Some(note) = &row.note {
                        ui.add(
                            egui::Label::new(RichText::new(note).small().color(theme::muted(ui)))
                                .wrap(),
                        );
                    }
                    if let Some(about) = &row.about {
                        egui::CollapsingHeader::new("About this format")
                            .id_salt(("v2_format_about", game.archive.id))
                            .show(ui, |ui| {
                                ui.add(egui::Label::new(about.trim_end()).wrap());
                            });
                    }
                });
                ui.end_row();
            }
        });
    if let Some(path) = game.archive.absolute_path.to_str()
        && ui
            .button("Copy file path")
            .on_hover_text("Copies the path as text. Your files are not touched.")
            .clicked()
    {
        ui.ctx().copy_text(path.to_string());
    }
}

/// Buttons to the set's other discs. Going there only opens that game's page.
pub(super) fn show_disc_links(ui: &mut egui::Ui, links: &[(String, i64)]) -> Option<i64> {
    let mut chosen = None;
    if !links.is_empty() {
        ui.horizontal_wrapped(|ui| {
            for (label, id) in links {
                if ui.button(format!("Go to {label}")).clicked() {
                    chosen = Some(*id);
                }
            }
        });
    }
    chosen
}

#[cfg(test)]
#[path = "game_detail_facts/tests.rs"]
mod tests;

#[cfg(test)]
mod copy_words_tests {
    use super::{ShownCopy, compare_with_saved, copy_in_words};
    use archivefs_core::emulator_install_choice::Choice;
    use archivefs_core::launch::installation::LaunchInstallation;
    use archivefs_core::launch::play_installation::{
        FlatpakScope, InstallKind, PlayInstallation, PlayInstallationFacts, SaveFoldersState,
    };

    fn flatpak() -> Choice {
        Choice::Flatpak {
            app_id: "net.pcsx2.PCSX2".into(),
        }
    }
    fn program(path: &std::path::Path) -> Choice {
        Choice::Path { path: path.into() }
    }
    fn playing(kind: InstallKind, program: &std::path::Path) -> PlayInstallation {
        PlayInstallation::Exact(Box::new(PlayInstallationFacts {
            emulator: "pcsx2".into(),
            profile_id: "pcsx2-test".into(),
            display_name: "PCSX2".into(),
            kind,
            program: program.to_path_buf(),
            launch: LaunchInstallation::Native,
            settings_folder: "/settings".into(),
            config_file: None,
            overrides: vec![],
            save_folders: vec![],
            save_folders_state: SaveFoldersState::Known,
            core: None,
            core_library: None,
            shared_with: vec![],
        }))
    }

    #[test]
    fn the_copy_is_named_in_words_and_never_by_its_id() {
        let line = copy_in_words("PCSX2", "pcsx2-flatpak-user-3cbb80dc77e52892", None, None);
        assert_eq!(line, Some("PCSX2 (Flatpak) · chosen automatically".into()));
        assert!(!line.as_deref().unwrap_or("").contains("3cbb"), "{line:?}");
        assert_eq!(
            copy_in_words("PCSX2", "pcsx2-native-1a2b", None, None),
            Some("Chosen automatically".into())
        );
        assert_eq!(
            copy_in_words("PCSX2", "", None, None),
            Some("Chosen automatically".into())
        );
    }

    #[test]
    fn the_comparison_decides_the_words() {
        let saved = flatpak();
        assert_eq!(
            copy_in_words(
                "PCSX2",
                "pcsx2-flatpak-user-1",
                Some(&saved),
                Some(ShownCopy::Saved)
            ),
            Some("PCSX2 (Flatpak) · your choice".into())
        );
        assert_eq!(
            copy_in_words(
                "PCSX2",
                "pcsx2-native-1",
                Some(&saved),
                Some(ShownCopy::NotSaved)
            ),
            Some("Not your saved choice".into())
        );
    }

    #[test]
    fn two_programs_a_saved_b_shown_is_not_your_saved_choice_by_the_real_comparison() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("A.AppImage"), dir.path().join("B.AppImage"));
        std::fs::write(&a, b"a").unwrap();
        std::fs::write(&b, b"b").unwrap();
        let shown = compare_with_saved(&program(&a), &playing(InstallKind::AppImage, &b));
        assert_eq!(shown, Some(ShownCopy::NotSaved));
        assert_eq!(
            copy_in_words("PCSX2", "pcsx2-native-1", Some(&program(&a)), shown),
            Some("Not your saved choice".into())
        );
    }

    #[test]
    fn the_saved_program_shown_even_through_a_link_is_your_choice() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("A.AppImage");
        std::fs::write(&a, b"a").unwrap();
        let link = dir.path().join("PCSX2");
        std::os::unix::fs::symlink(&a, &link).unwrap();
        let shown = compare_with_saved(&program(&link), &playing(InstallKind::AppImage, &a));
        assert_eq!(shown, Some(ShownCopy::Saved));
        assert_eq!(
            copy_in_words("PCSX2", "pcsx2-native-1", Some(&program(&link)), shown),
            Some("Your choice".into())
        );
    }

    #[test]
    fn a_flatpak_is_compared_by_its_app_id_and_the_kind_must_match() {
        let on = |id: &str| {
            playing(
                InstallKind::Flatpak {
                    app_id: id.into(),
                    scope: FlatpakScope::User,
                },
                std::path::Path::new("/usr/bin/flatpak"),
            )
        };
        assert_eq!(
            compare_with_saved(&flatpak(), &on("net.pcsx2.PCSX2")),
            Some(ShownCopy::Saved)
        );
        assert_eq!(
            compare_with_saved(&flatpak(), &on("org.other.PCSX2")),
            Some(ShownCopy::NotSaved)
        );
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("A.AppImage");
        std::fs::write(&a, b"a").unwrap();
        assert_eq!(
            compare_with_saved(&program(&a), &on("net.pcsx2.PCSX2")),
            Some(ShownCopy::NotSaved)
        );
        assert_eq!(
            compare_with_saved(&flatpak(), &playing(InstallKind::AppImage, &a)),
            Some(ShownCopy::NotSaved)
        );
    }

    #[test]
    fn where_the_copy_cannot_be_compared_it_is_named_and_nothing_is_said_about_who_chose_it() {
        assert_eq!(
            copy_in_words(
                "PCSX2",
                "pcsx2-native-1a2b",
                Some(&program(std::path::Path::new("/a"))),
                None
            ),
            None
        );
        assert_eq!(
            copy_in_words("PCSX2", "pcsx2-flatpak-user-1", Some(&flatpak()), None),
            Some("PCSX2 (Flatpak)".into())
        );
        // The kind alone can still say it is another copy.
        assert_eq!(
            copy_in_words("PCSX2", "pcsx2-native-1a2b", Some(&flatpak()), None),
            Some("Not your saved choice".into())
        );
        let gone = PlayInstallation::Gone {
            emulator: "pcsx2".into(),
            what: "x".into(),
        };
        assert_eq!(compare_with_saved(&flatpak(), &gone), None);
    }

    #[test]
    fn the_saved_id_comes_from_the_profile_when_the_name_differs() {
        use crate::emulator_setup::chosen_copy::choice_id_for;
        assert_eq!(
            choice_id_for("PCSX2 emulator", "pcsx2-flatpak-user-1"),
            Some("PCSX2")
        );
        assert_eq!(choice_id_for("DuckStation", ""), Some("DuckStation"));
        assert_eq!(choice_id_for("Something else", "unknown-1"), None);
    }
}
