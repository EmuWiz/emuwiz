//! "RetroArch playlists": entries of RetroArch's playlists whose game file is
//! gone, matched to where the game is now. A preview first, a tick for each
//! kind of match, and one History entry for each repair with its own Undo.
//! Every step runs off the window thread; only paths in the lists change, and
//! the list is copied beside itself first.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, TryRecvError};

use archivefs_core::playlist_repair::Proof;
use archivefs_core::playlist_repair::apply::{Applied, Record, Undone};
use archivefs_core::playlist_repair::page::{self, Page};
use archivefs_core::playlist_repair::session::{self, Loaded, Sources};
use eframe::egui;

enum Msg {
    Loaded(Result<Loaded, String>),
    Applied(Result<Applied, String>),
    Undone(Result<Undone, String>),
    History(Vec<Record>),
    /// The work ended without an answer.
    Interrupted,
}

#[derive(PartialEq)]
enum Stage {
    Idle,
    Working(&'static str),
    Ready,
}

struct Card {
    stage: Stage,
    loaded: Option<Loaded>,
    unticked: BTreeSet<Proof>,
    job: Option<Receiver<Msg>>,
    said: Option<String>,
    history: Option<Vec<Record>>,
    /// The repair whose Undo was pressed last: what it said stands with it.
    taken_back: Option<String>,
}

thread_local! {
    /// Only the interface thread draws the card.
    static CARD: RefCell<Option<Card>> = const { RefCell::new(None) };
}

fn with_card<T>(work: impl FnOnce(&mut Card) -> T) -> T {
    CARD.with_borrow_mut(|card| {
        work(card.get_or_insert_with(|| Card {
            stage: Stage::Idle,
            loaded: None,
            unticked: page::default_unticked(),
            job: None,
            said: None,
            history: None,
            taken_back: None,
        }))
    })
}

fn sources() -> Result<Sources, String> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or("EmuWiz does not know your home folder")?;
    Sources::current(&home)
}

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |age| age.as_secs())
}

/// How many entries of `proof` are in the whole page.
pub(super) fn tier_total(shown: &Page, proof: Proof) -> usize {
    shown
        .lists
        .iter()
        .flat_map(|list| &list.tiers)
        .filter(|tier| tier.proof == proof)
        .map(|tier| tier.count)
        .sum()
}

/// How many distinct files are behind the entries of `proof`.
pub(super) fn tier_files(shown: &Page, proof: Proof) -> usize {
    shown
        .lists
        .iter()
        .flat_map(|list| &list.tiers)
        .filter(|tier| tier.proof == proof)
        .map(|tier| tier.files)
        .sum()
}

/// One tick's words: the entries a repair changes, and the files when a file
/// is listed more than once.
pub(super) fn tier_words(entries: usize, files: usize, label: &str) -> String {
    if files == entries {
        format!("{entries} · {label}")
    } else {
        format!("{entries} entries ({files} files) · {label}")
    }
}

/// What an apply would repair with these tiers unticked: entries, lists.
pub(super) fn ticked_total(shown: &Page, unticked: &BTreeSet<Proof>) -> (usize, usize) {
    let mut entries = 0;
    let mut lists = 0;
    for list in &shown.lists {
        let here: usize = list
            .tiers
            .iter()
            .filter(|tier| !unticked.contains(&tier.proof))
            .map(|tier| tier.count)
            .sum();
        entries += here;
        lists += usize::from(here > 0);
    }
    (entries, lists)
}

/// Why the repair cannot be pressed now, when it cannot.
pub(super) fn cannot_repair_because(entries: usize, running: bool) -> Option<&'static str> {
    if running {
        Some("RetroArch is open. It rewrites its playlists when it closes, so close it first.")
    } else if entries == 0 {
        Some("Nothing is ticked.")
    } else {
        None
    }
}

/// One line of History for a repair.
pub(super) fn record_line(record: &Record) -> String {
    use archivefs_core::playlist_repair::apply::State;
    // What the repair did, also after it was taken back: its line stays.
    let done = |list: &&archivefs_core::playlist_repair::apply::ListRecord| {
        matches!(list.state, State::Written | State::Undone)
    };
    let written = record.lists.iter().filter(done).count();
    let entries: usize = record
        .lists
        .iter()
        .filter(done)
        .map(|list| list.entries)
        .sum();
    let unfinished = record
        .lists
        .iter()
        .filter(|list| list.state == State::Started)
        .count();
    let when = super::played_page::when_local(i64::try_from(record.at_unix).unwrap_or(0));
    let stopped = format!(
        "stopped before it was done, {unfinished} playlist{} not finished",
        if unfinished == 1 { "" } else { "s" },
    );
    if written == 0 {
        return if unfinished == 0 {
            format!("{when} · no playlist was changed")
        } else {
            format!("{when} · a playlist repair {stopped}")
        };
    }
    let line = format!(
        "{when} · {entries} playlist entr{} re-pointed in {written} playlist{}",
        if entries == 1 { "y" } else { "ies" },
        if written == 1 { "" } else { "s" },
    );
    if unfinished == 0 {
        line
    } else {
        format!("{line}; {stopped}")
    }
}

/// Whether a repair can still be taken back: something it wrote, or may have
/// written before it was stopped, is not yet undone.
pub(super) fn can_undo(record: &Record) -> bool {
    use archivefs_core::playlist_repair::apply::State;
    !record.logs.is_empty()
        || record
            .lists
            .iter()
            .any(|list| matches!(list.state, State::Written | State::Started))
}

/// Whether a repair that cannot be taken back (any more) once changed a list.
fn was_taken_back(record: &Record) -> bool {
    use archivefs_core::playlist_repair::apply::State;
    record.lists.iter().any(|list| list.state == State::Undone)
}

/// What a repair says when it ends.
pub(super) fn applied_words(done: &Applied) -> String {
    let left = if done.skipped.is_empty() {
        String::new()
    } else {
        format!(" {} playlists were left as they are.", done.skipped.len())
    };
    let did = format!(
        "{} entries re-pointed in {} playlists; {} play-time logs followed their games.",
        done.entries,
        done.written.len(),
        done.logs_moved,
    );
    match &done.stopped {
        Some(why) => format!(
            "The repair stopped before it was done: {why}. Until then: {did}{left} The repair is in the list below; Undo takes back what it changed."
        ),
        None => format!(
            "Done: {did} A copy of each playlist is beside it, and the repair is in the list below with Undo.{left}"
        ),
    }
}

/// What an Undo says when it ends.
pub(super) fn undone_words(done: &Undone) -> String {
    let mut words = format!(
        "Undone: {} playlists put back exactly as they were, {} by path (they had been written to since), {} play-time logs back under their names.",
        done.restored.len(),
        done.by_path.len(),
        done.logs_back
    );
    for (what, why) in &done.left {
        let name = what
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        words.push_str(&format!(" Not put back: {name}: {why}."));
    }
    words
}

fn start(
    card: &mut Card,
    ctx: &egui::Context,
    what: &'static str,
    job: impl FnOnce() -> Msg + Send + 'static,
) {
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let _ = tx.send(job());
        ctx.request_repaint();
    });
    card.job = Some(rx);
    card.stage = Stage::Working(what);
}

fn look(card: &mut Card, ctx: &egui::Context) {
    card.said = None;
    card.taken_back = None;
    start(card, ctx, "Looking at your playlists…", || {
        Msg::Loaded(sources().and_then(|sources| session::load(&sources)))
    });
}

/// Said when the work ended without an answer: what it did is not known here.
const INTERRUPTED: &str = "EmuWiz was interrupted while it worked on your playlists. If a repair had begun, it is in the list below; Undo takes back what it changed.";

fn poll(card: &mut Card) {
    let Some(rx) = &card.job else {
        return;
    };
    let message = match rx.try_recv() {
        Err(TryRecvError::Empty) => return,
        Ok(message) => message,
        Err(TryRecvError::Disconnected) => Msg::Interrupted,
    };
    card.job = None;
    if !matches!(message, Msg::History(_)) {
        card.stage = Stage::Idle;
    }
    match message {
        Msg::Loaded(Ok(loaded)) => {
            card.loaded = Some(loaded);
            card.stage = Stage::Ready;
        }
        Msg::Loaded(Err(why)) => {
            card.said = Some(format!(
                "The playlists could not be looked at: {why} Nothing was changed."
            ));
        }
        Msg::Applied(Ok(done)) => {
            card.said = Some(applied_words(&done));
            card.loaded = None;
            card.history = None;
        }
        Msg::Applied(Err(why)) => card.said = Some(format!("Nothing was changed: {why}")),
        Msg::Undone(Ok(done)) => {
            card.said = Some(undone_words(&done));
            card.loaded = None;
            card.history = None;
        }
        Msg::Undone(Err(why)) => card.said = Some(format!("Nothing was undone: {why}")),
        Msg::History(records) => card.history = Some(records),
        Msg::Interrupted => {
            card.said = Some(INTERRUPTED.into());
            card.loaded = None;
            // Read again: what was changed is in the records.
            card.history = None;
        }
    }
}

fn load_history(card: &mut Card, ctx: &egui::Context) {
    if card.history.is_some() || card.job.is_some() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::channel();
    let ctx = ctx.clone();
    std::thread::spawn(move || {
        let records = sources()
            .map(|sources| session::history(&sources))
            .unwrap_or_default();
        let _ = tx.send(Msg::History(records));
        ctx.request_repaint();
    });
    card.job = Some(rx);
}

/// The repairs made so far, with their Undo, as a section of the History
/// page: one entry for each repair, the same list as under the Clean Up card.
pub(super) fn history_section(ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    with_card(|card| {
        poll(card);
        load_history(card, &ctx);
        if let Some(said) = &card.said
            && card
                .history
                .as_ref()
                .is_some_and(|records| !records.is_empty())
        {
            ui.label(said);
        }
        history(ui, card, &ctx);
    });
}

/// The card, in the Clean Up window.
pub(super) fn card(ui: &mut egui::Ui) {
    let ctx = ui.ctx().clone();
    with_card(|card| {
        poll(card);
        load_history(card, &ctx);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.strong("RetroArch playlists with games that moved");
            ui.label(
                "Playlist entries whose game file is gone are matched to where the game is now, from what EmuWiz already knows: no scan. \
                 Only the game's path in the entry changes. Titles, favourites, play history and emulator settings stay as they are, \
                 and a copy of each playlist is kept beside it.",
            );
            if let Some(said) = &card.said {
                ui.label(said);
            }
            match card.stage {
                Stage::Idle => {
                    if ui.button("Look at my playlists").clicked() {
                        look(card, &ctx);
                    }
                }
                Stage::Working(what) => {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(what);
                    });
                }
                Stage::Ready => ready(ui, card, &ctx),
            }
            history(ui, card, &ctx);
        });
    });
}

fn ready(ui: &mut egui::Ui, card: &mut Card, ctx: &egui::Context) {
    let Some(loaded) = card.loaded.as_ref() else {
        return;
    };
    let shown = loaded.page.clone();
    ui.label("Nothing has been changed yet. Tick what to repair:");
    for proof in [
        Proof::Journal,
        Proof::Checksum,
        Proof::Catalogue,
        Proof::Size,
    ] {
        let total = tier_total(&shown, proof);
        let files = tier_files(&shown, proof);
        if total == 0 {
            continue;
        }
        let mut ticked = !card.unticked.contains(&proof);
        if ui
            .checkbox(&mut ticked, tier_words(total, files, proof.label()))
            .changed()
        {
            if ticked {
                card.unticked.remove(&proof);
            } else {
                card.unticked.insert(proof);
            }
        }
    }
    let name_only: usize = shown.lists.iter().map(|list| list.name_only).sum();
    if name_only > 0 {
        ui.weak(format!(
            "{name_only} more have only the same name in that system's folder: shown per playlist, never ticked."
        ));
    }
    egui::CollapsingHeader::new("Each playlist")
        .id_salt("playlist-repair-lists")
        .show(ui, |ui| {
            for list in &shown.lists {
                ui.strong(&list.name);
                for tier in &list.tiers {
                    ui.label(tier_words(tier.count, tier.files, tier.label));
                }
                for line in &list.left {
                    ui.weak(line);
                }
            }
        });
    if !shown.not_read.is_empty() {
        egui::CollapsingHeader::new(format!(
            "{} ({})",
            page::NOT_READ_HEADING,
            shown.not_read.len()
        ))
        .id_salt("playlist-repair-not-read")
        .show(ui, |ui| {
            for one in &shown.not_read {
                ui.strong(&one.name);
                ui.label(&one.why);
                ui.weak(one.what_to_do);
            }
        });
    }
    let (entries, lists) = ticked_total(&shown, &card.unticked);
    let running = archivefs_core::retroarch_playlist_relink::retroarch_is_running();
    let blocked = cannot_repair_because(entries, running);
    ui.horizontal(|ui| {
        let mut button = ui.add_enabled(
            blocked.is_none(),
            egui::Button::new(format!("Repair {entries} entries in {lists} playlists")),
        );
        if let Some(why) = blocked {
            button = button.on_disabled_hover_text(why);
        }
        if button.clicked() {
            let (loaded, unticked) = (card.loaded.clone(), card.unticked.clone());
            card.taken_back = None;
            start(card, ctx, "Repairing…", move || {
                let done = loaded
                    .ok_or_else(|| "the preview is gone".to_string())
                    .and_then(|loaded| {
                        let sources = sources()?;
                        session::apply_chosen(
                            &sources,
                            &loaded,
                            &unticked,
                            &format!("pr-{}", now()),
                            now(),
                        )
                    });
                Msg::Applied(done)
            });
        }
        if ui.button("Look again").clicked() {
            look(card, ctx);
        }
    });
    if let Some(why) = blocked {
        ui.weak(why);
    }
}

fn history(ui: &mut egui::Ui, card: &mut Card, ctx: &egui::Context) {
    let Some(records) = card.history.clone() else {
        return;
    };
    if records.is_empty() {
        return;
    }
    ui.separator();
    ui.strong("Playlist repairs done");
    for record in records {
        repair_row(ui, card, ctx, &record);
    }
}

/// One repair with its Undo.
fn repair_row(ui: &mut egui::Ui, card: &mut Card, ctx: &egui::Context, record: &Record) {
    ui.horizontal(|ui| {
        ui.label(record_line(record));
        if can_undo(record) {
            let running = archivefs_core::retroarch_playlist_relink::retroarch_is_running();
            let mut undo = ui.add_enabled(!running && card.job.is_none(), egui::Button::new("Undo"));
            if running {
                undo = undo.on_disabled_hover_text(
                    "RetroArch is open. It rewrites its playlists when it closes, so close it first.",
                );
            }
            if undo.clicked() {
                let operation = record.operation.clone();
                card.taken_back = Some(operation.clone());
                card.said = None;
                start(card, ctx, "Taking it back…", move || {
                    Msg::Undone(
                        sources().and_then(|sources| session::undo(&sources, &operation, now())),
                    )
                });
            }
        } else if was_taken_back(record) {
            ui.weak("taken back");
        }
    });
}

/// When each repair was made, for the newest changes at the top of History.
pub(super) fn repair_times(ctx: &egui::Context) -> Vec<(u64, String)> {
    with_card(|card| {
        poll(card);
        load_history(card, ctx);
        card.history
            .iter()
            .flatten()
            .map(|record| (record.at_unix, record.operation.clone()))
            .collect()
    })
}

/// One repair among the newest changes: its own line and Undo, and what its
/// Undo said.
pub(super) fn show_one(ui: &mut egui::Ui, operation: &str) {
    let ctx = ui.ctx().clone();
    with_card(|card| {
        let Some(record) = card
            .history
            .iter()
            .flatten()
            .find(|record| record.operation == operation)
            .cloned()
        else {
            return;
        };
        repair_row(ui, card, &ctx, &record);
        if card.taken_back.as_deref() == Some(operation)
            && let Some(said) = &card.said
        {
            ui.label(said);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use archivefs_core::playlist_repair::apply::{ListRecord, State};
    use archivefs_core::playlist_repair::page::{ListLine, TierLine};

    fn tier(proof: Proof, count: usize) -> TierLine {
        TierLine {
            files: count,
            proof,
            label: proof.label(),
            count,
            ticked_by_default: proof.ticked_by_default(),
        }
    }

    fn shown() -> Page {
        Page {
            lists: vec![
                ListLine {
                    playlist: "/p/a.lpl".into(),
                    name: "a".into(),
                    tiers: vec![tier(Proof::Checksum, 4), tier(Proof::Size, 3)],
                    name_only: 1,
                    left: Vec::new(),
                    fine: 0,
                },
                ListLine {
                    playlist: "/p/b.lpl".into(),
                    name: "b".into(),
                    tiers: vec![tier(Proof::Size, 5)],
                    name_only: 0,
                    left: Vec::new(),
                    fine: 0,
                },
            ],
            not_read: Vec::new(),
        }
    }

    #[test]
    fn a_size_match_is_not_ticked_until_the_person_ticks_it_and_counts_follow_the_ticks() {
        let page = shown();
        let start = page::default_unticked();
        assert_eq!(tier_total(&page, Proof::Size), 8);
        assert_eq!(ticked_total(&page, &start), (4, 1));
        assert_eq!(ticked_total(&page, &BTreeSet::new()), (12, 2));
    }

    #[test]
    fn the_repair_button_says_why_it_cannot_be_pressed() {
        assert!(
            cannot_repair_because(5, true).is_some_and(|why| why.contains("RetroArch is open"))
        );
        assert_eq!(cannot_repair_because(0, false), Some("Nothing is ticked."));
        assert_eq!(cannot_repair_because(5, false), None);
    }

    #[test]
    fn a_repair_is_one_line_and_can_be_undone_until_it_is() {
        let list = |state| ListRecord {
            playlist: "/p/a.lpl".into(),
            before_sha256: String::new(),
            after_sha256: String::new(),
            backup: PathBuf::new(),
            moves: Default::default(),
            entries: 4,
            state,
        };
        let mut record = Record {
            version: 1,
            operation: "pr-1".into(),
            at_unix: 1_700_000_000,
            lists: vec![list(State::Written), list(State::Skipped)],
            logs: Vec::new(),
        };
        assert!(record_line(&record).contains("4 playlist entries re-pointed in 1 playlist"));
        assert!(can_undo(&record));
        record.lists[0].state = State::Undone;
        assert!(!can_undo(&record));
        assert!(was_taken_back(&record));
        // Taken back, its line still says what it did.
        assert!(record_line(&record).contains("4 playlist entries re-pointed in 1 playlist"));
    }

    #[test]
    fn a_repair_stopped_in_the_middle_keeps_its_undo_and_never_says_nothing_changed() {
        let list = |state| ListRecord {
            playlist: "/p/a.lpl".into(),
            before_sha256: String::new(),
            after_sha256: String::new(),
            backup: PathBuf::new(),
            moves: Default::default(),
            entries: 4,
            state,
        };
        let mut record = Record {
            version: 1,
            operation: "pr-1".into(),
            at_unix: 1_700_000_000,
            lists: vec![list(State::Started)],
            logs: Vec::new(),
        };
        assert!(can_undo(&record));
        let line = record_line(&record);
        assert!(line.contains("stopped before it was done"), "{line}");
        assert!(!line.contains("0 playlist"), "{line}");
        // Never reached after all: nothing was changed, nothing taken back.
        record.lists[0].state = State::Skipped;
        assert!(!can_undo(&record) && !was_taken_back(&record));
        assert!(record_line(&record).contains("no playlist was changed"));
        // A play-time log still to go back keeps the Undo.
        record.lists[0].state = State::Undone;
        record.logs = vec![archivefs_core::playlist_repair::logs::LogMove {
            from: "/l/A.lrtl".into(),
            to: "/l/B.lrtl".into(),
            list: None,
        }];
        assert!(can_undo(&record));

        let words = applied_words(&Applied {
            written: vec!["/p/a.lpl".into()],
            entries: 4,
            stopped: Some("the record could not be written".into()),
            ..Applied::default()
        });
        assert!(
            words.contains("4 entries re-pointed in 1 playlists"),
            "{words}"
        );
        assert!(words.contains("Undo"), "{words}");
        assert!(!words.contains("Nothing was changed"), "{words}");
    }
}
