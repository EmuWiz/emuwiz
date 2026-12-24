//! One plain-English summary plus copyable "Technical details" for every
//! error the app shows. Raw errors (schema numbers, paths, SQL text) stay
//! available behind the disclosure; the first thing a person reads says what
//! happened and what to do, in a sentence or two.
use eframe::egui;

/// What a person reads first, and whether the fix is the library upgrade.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PlainError {
    pub summary: String,
    pub needs_upgrade: bool,
}

/// Longest summary shown when no known pattern matched.
const SUMMARY_LIMIT: usize = 180;

/// What a person reads when the library file holds nothing at all, the same on
/// every page. The next scan fills it.
pub(super) const EMPTY_LIBRARY: &str = "Your library file is empty. If EmuWiz was closed while it made the library, choose Search for Games. If you had a library here before, restore a backup of it first.";

/// Whether this error says that the library file is empty.
pub(super) fn is_empty_library(raw: &str) -> bool {
    raw.contains("is empty: it was never set up")
}

/// Turns a raw error into a short plain summary. Known causes get their own
/// wording; anything else keeps its first sentence, shortened.
pub(super) fn plain_error(raw: &str) -> PlainError {
    let lower = raw.to_ascii_lowercase();
    let known = |summary: &str, needs_upgrade: bool| PlainError {
        summary: summary.into(),
        needs_upgrade,
    };
    if (lower.contains("uses schema") && lower.contains("requires schema"))
        || lower.contains("not at the current schema")
        || lower.contains("upgrade-required")
        || lower.contains("not the required current version")
    {
        return known(
            "Your library needs the upgrade before EmuWiz can do this. Your games and files were not changed.",
            true,
        );
    }
    if is_empty_library(raw) {
        return known(EMPTY_LIBRARY, false);
    }
    if lower.contains("database is locked") || lower.contains("database is busy") {
        return known(
            "Another EmuWiz window or task is using your library. Wait a moment and try again.",
            false,
        );
    }
    if lower.contains("permission denied") {
        return known(
            "EmuWiz was not allowed to read or write there. Check the folder's permissions and try again.",
            false,
        );
    }
    if lower.contains("no such file or directory") || lower.contains("not found") {
        return known(
            "A file or folder EmuWiz needed could not be found. It may have moved or its drive may be disconnected.",
            false,
        );
    }
    PlainError {
        summary: shorten(raw),
        needs_upgrade: false,
    }
}

/// The first sentence of `raw`, on one line, cut at a word near the limit.
fn shorten(raw: &str) -> String {
    let cleaned = raw
        .trim()
        .trim_start_matches("database error: ")
        .lines()
        .next()
        .unwrap_or("")
        .trim();
    let first = match cleaned.find(". ") {
        Some(end) => &cleaned[..=end],
        None => cleaned,
    };
    if first.chars().count() <= SUMMARY_LIMIT {
        return first.to_string();
    }
    let cut: String = first.chars().take(SUMMARY_LIMIT).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(head, _)| head);
    format!("{}…", cut.trim_end_matches([',', ';', ':']))
}

/// What the person asked for from the widget this frame.
#[derive(Default)]
pub(super) struct ErrorAction {
    pub upgrade: bool,
}

/// Draws the summary (with the Upgrade button when that is the fix) and the
/// collapsed, copyable technical details. `raw` is shown unchanged.
pub(super) fn show(
    ui: &mut egui::Ui,
    id_salt: impl std::hash::Hash,
    raw: &str,
    upgrade_ready: bool,
) -> ErrorAction {
    let plain = plain_error(raw);
    let mut action = ErrorAction::default();
    ui.add(
        egui::Label::new(egui::RichText::new(&plain.summary).color(ui.visuals().error_fg_color))
            .wrap(),
    );
    if plain.needs_upgrade
        && ui
            .add_enabled(upgrade_ready, egui::Button::new("Upgrade library"))
            .clicked()
    {
        action.upgrade = true;
    }
    details(ui, id_salt, raw);
    action
}

/// The shared collapsed "Technical details" with a Copy button.
pub(super) fn details(ui: &mut egui::Ui, id_salt: impl std::hash::Hash, raw: &str) {
    if raw.trim().is_empty() {
        return;
    }
    crate::ui::components::technical_details(ui, id_salt, |ui| {
        ui.add(egui::Label::new(egui::RichText::new(raw).monospace()).wrap());
        if ui.button("Copy technical details").clicked() {
            ui.ctx().copy_text(raw.to_string());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    const SCHEMA: &str = "The library database at /home/x/.local/share/archivefs/library.sqlite3 uses schema 31, but this build requires schema 33. It has not been changed. Upgrade it with \"Scan and upgrade library\", or with `emuwiz-cli library-upgrade --confirm`, which does not scan (both are the protected upgrade that takes a verified backup first); ordinary opens never migrate.";

    #[test]
    fn a_schema_refusal_becomes_a_plain_upgrade_message() {
        let plain = plain_error(SCHEMA);
        assert!(plain.needs_upgrade);
        assert!(plain.summary.contains("needs the upgrade"));
        assert!(!plain.summary.contains("schema"));
        assert!(!plain.summary.contains('/'));
    }

    #[test]
    fn an_empty_library_file_is_never_offered_the_upgrade() {
        let plain = plain_error("the library database at /x/y is empty: it was never set up");
        assert!(!plain.needs_upgrade);
        assert!(plain.summary.contains("choose Search for Games"));
        assert!(!plain.summary.contains('/'));
    }

    #[test]
    fn an_unknown_long_error_is_cut_to_one_short_sentence() {
        let raw = format!(
            "{} {}\nsecond line",
            "word".repeat(10),
            "more words ".repeat(60)
        );
        let plain = plain_error(&raw);
        assert!(!plain.needs_upgrade);
        assert!(
            plain.summary.chars().count() <= SUMMARY_LIMIT + 1,
            "{}",
            plain.summary
        );
        assert!(!plain.summary.contains('\n'));
    }

    #[test]
    fn a_short_error_is_kept_and_a_prefix_removed() {
        assert_eq!(
            plain_error("database error: Folder is empty.").summary,
            "Folder is empty."
        );
    }

    #[test]
    fn a_busy_library_is_not_called_an_upgrade() {
        let plain = plain_error("database is locked");
        assert!(!plain.needs_upgrade);
        assert!(plain.summary.contains("try again"));
    }
}
