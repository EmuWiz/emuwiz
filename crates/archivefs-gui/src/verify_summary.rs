//! What the No-Intro lists and RomM's records say, for Details.
//!
//! This module deliberately consumes only state already held by the DAT page.
//! It does not parse catalogues, walk the library, contact providers, or invent
//! a denominator when the core has not produced one.
//!
use archivefs_core::dat::catalogue_overview::ProviderInUse;
use archivefs_core::identity_source::no_intro::NoIntroLifecycleHealth;
use eframe::egui;

use super::DatSourcesPageView;
use crate::romm_source::VerifyRommSummary;
use crate::ui::{components as widgets, theme};

pub(crate) fn show(ui: &mut egui::Ui, view: &DatSourcesPageView) {
    show_no_intro(ui, view);
    if let Some(summary) = view.romm_summary {
        show_romm_summary(ui, summary);
    }
}

fn show_romm_summary(ui: &mut egui::Ui, summary: VerifyRommSummary) {
    widgets::section_header(
        ui,
        "RomM identity summary",
        Some("Cached imported counts; refresh RomM to update them."),
    );
    widgets::card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            metric(ui, "Records", summary.total, None);
            metric(
                ui,
                "Verified",
                summary.confirmed + summary.strong,
                Some(summary.total),
            );
            metric(ui, "Ambiguous", summary.ambiguous, None);
            metric(ui, "Stale", summary.stale, None);
            metric(ui, "Unmatched", summary.unmatched, None);
        });
    });
}

fn metric(ui: &mut egui::Ui, label: &str, value: usize, denominator: Option<usize>) {
    ui.vertical(|ui| {
        ui.label(egui::RichText::new(label).color(theme::muted(ui)).small());
        let value = denominator
            .filter(|denominator| *denominator > 0)
            .map_or_else(
                || value.to_string(),
                |denominator| format!("{value} / {denominator}"),
            );
        ui.label(egui::RichText::new(value).strong().size(20.0));
    });
}

/// What the No-Intro catalogues are doing: a word, and lines in plain English.
/// EmuWiz has no way to ask No-Intro for its newest lists, so they are never
/// called current; their own dates are shown instead.
fn no_intro_lines(in_use: Option<&ProviderInUse>) -> (&'static str, Vec<String>) {
    let lists = |count: usize| match count {
        1 => "1 No-Intro catalogue".to_string(),
        _ => format!("{count} No-Intro catalogues"),
    };
    let how = "No-Intro has no automatic update check. To get newer lists, download the daily pack from its website and add it above.";
    let Some(have) = in_use else {
        return (
            "COUNTING",
            vec!["Counting your No-Intro catalogues\u{2026}".into()],
        );
    };
    if have.catalogues == 0 {
        return (
            "NOT ADDED",
            vec!["No-Intro lists are for cartridge and handheld games. Download the daily pack from its website and add it above.".into()],
        );
    }
    let mut lines = Vec::new();
    if have.in_use == 0 {
        lines.push(format!(
            "You have {}, but no games are checked against {} yet.",
            lists(have.catalogues),
            if have.catalogues == 1 { "it" } else { "them" },
        ));
        lines.push(if have.switched_on == 0 {
            "Switch on the ones you want in the list below.".into()
        } else {
            "They are used once they have been checked and have a system.".into()
        });
        return ("NOT IN USE", lines);
    }
    lines.push(format!(
        "{} {} your games.",
        lists(have.in_use),
        if have.in_use == 1 { "checks" } else { "check" },
    ));
    match &have.dates {
        Some((oldest, newest)) if oldest == newest => {
            lines.push(format!("Catalogue date: {newest}."));
        }
        Some((oldest, newest)) => {
            lines.push(format!("Catalogue dates: from {oldest} to {newest}."));
        }
        None => lines.push("Catalogue date unknown.".into()),
    }
    if have.dates.is_some() && !have.undated.is_empty() {
        lines.push(format!("Date unknown for {} of them.", have.undated.len()));
    }
    lines.push(how.into());
    ("IN USE", lines)
}

fn show_no_intro(ui: &mut egui::Ui, view: &DatSourcesPageView) {
    widgets::section_header(ui, "No-Intro", None);
    widgets::card(ui, |ui| {
        let (label, lines) = no_intro_lines(view.no_intro_in_use.as_ref());
        ui.horizontal_wrapped(|ui| {
            ui.strong("No-Intro catalogues");
            let tone = if label == "IN USE" {
                widgets::StatusTone::Success
            } else {
                widgets::StatusTone::Info
            };
            widgets::status_badge(ui, label, tone);
        });
        for line in lines {
            ui.label(line);
        }
        // The pack EmuWiz keeps itself is only worth a word when it is wrong.
        let wrong = match view.no_intro_status.as_ref().map(|report| report.health) {
            Some(NoIntroLifecycleHealth::Conflict) => {
                Some("Two imported No-Intro packs disagree. Import the pack again to settle it.")
            }
            Some(NoIntroLifecycleHealth::Invalid) => {
                Some("The imported No-Intro pack is damaged. Import it again.")
            }
            _ => None,
        };
        if let Some(wrong) = wrong {
            ui.colored_label(widgets::StatusTone::Warning.color(ui), wrong);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_intro_is_never_called_current_and_shows_its_dates() {
        let words = |have: Option<ProviderInUse>| {
            let (label, lines) = no_intro_lines(have.as_ref());
            assert!(!label.contains("CURRENT"));
            (label, lines.join(" "))
        };
        assert_eq!(words(None).0, "COUNTING");
        assert_eq!(words(Some(ProviderInUse::default())).0, "NOT ADDED");
        let mut have = ProviderInUse {
            catalogues: 370,
            switched_on: 370,
            ..ProviderInUse::default()
        };
        assert_eq!(words(Some(have.clone())).0, "NOT IN USE");
        have.in_use = 61;
        have.undated = vec!["x".into(); 61];
        let (label, text) = words(Some(have.clone()));
        assert_eq!(label, "IN USE");
        assert!(text.starts_with("61 No-Intro catalogues check your games."));
        assert!(text.contains("Catalogue date unknown."), "{text}");
        assert!(text.contains("add it above"), "{text}");
        have.dates = Some(("2023-10-12".into(), "2025-03-01".into()));
        have.undated.truncate(2);
        let (_, text) = words(Some(have));
        assert!(text.contains("from 2023-10-12 to 2025-03-01."), "{text}");
        assert!(text.contains("Date unknown for 2 of them."), "{text}");
    }
}
