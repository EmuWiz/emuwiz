//! The compact, decision-first front of Verify.
//!
//! This module deliberately consumes only state already held by the DAT page.
//! It does not parse catalogues, walk the library, contact providers, or invent
//! a denominator when the core has not produced one.
//!
use archivefs_core::dat::catalogue_overview::ProviderInUse;
use archivefs_core::identity_source::no_intro::{
    ManagedNoIntroStatusReport, NoIntroLifecycleHealth,
};
use eframe::egui;

use super::{DatHealthState, DatSourcesPageView};
use crate::dat_coverage_panel::{CoverageLoad, CoverageUnitView, ExpectedStatusView};
use crate::romm_source::VerifyRommSummary;
use crate::ui::{components as widgets, theme};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct VerifyHealthView {
    pub(crate) catalogue_count: usize,
    pub(crate) checked_count: usize,
    pub(crate) healthy_count: usize,
    pub(crate) attention_count: usize,
    pub(crate) coverage_count: usize,
    pub(crate) coverage_loaded: usize,
    pub(crate) no_intro: NoIntroHealthView,
    pub(crate) romm: Option<VerifyRommSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NoIntroHealthView {
    Current { platforms: usize, rollback: usize },
    Stale,
    Unknown,
    Conflict,
    Invalid,
    NoCurrent,
    Unavailable,
}

/// One that is switched off and gone is an old entry, not a fault.
fn wants_attention(row: &super::DatSourceRowView) -> bool {
    row.health_stale
        || row.health_state == DatHealthState::Invalid
        || (row.enabled && row.health_state == DatHealthState::Unreadable)
}

pub(crate) fn build(view: &DatSourcesPageView) -> VerifyHealthView {
    let checked_count = view
        .rows
        .iter()
        .filter(|row| row.health_state.is_checked())
        .count();
    let healthy_count = view
        .rows
        .iter()
        .filter(|row| matches!(row.health_state, DatHealthState::Valid))
        .count();
    let attention_count = view.rows.iter().filter(|row| wants_attention(row)).count()
        + view.load_problems.len()
        + view.unresolved.len();
    let coverage_loaded = view
        .coverage_sources
        .iter()
        .filter(|source| matches!(source.load, CoverageLoad::Ready(_)))
        .count();
    VerifyHealthView {
        catalogue_count: view.rows.len(),
        checked_count,
        healthy_count,
        attention_count,
        coverage_count: view.coverage_sources.len(),
        coverage_loaded,
        no_intro: no_intro_health(
            view.no_intro_status.as_deref(),
            // Still being read counts as not known, never as "no pack".
            view.no_intro_status_error.is_some() || view.no_intro_checking,
        ),
        romm: view.romm_summary,
    }
}

fn no_intro_health(
    report: Option<&ManagedNoIntroStatusReport>,
    unavailable: bool,
) -> NoIntroHealthView {
    let Some(report) = report else {
        return if unavailable {
            NoIntroHealthView::Unavailable
        } else {
            NoIntroHealthView::NoCurrent
        };
    };
    match report.health {
        NoIntroLifecycleHealth::Healthy => NoIntroHealthView::Current {
            platforms: report.summary.platforms_covered,
            rollback: report.summary.rollback_available,
        },
        NoIntroLifecycleHealth::Stale => NoIntroHealthView::Stale,
        NoIntroLifecycleHealth::Unknown => NoIntroHealthView::Unknown,
        NoIntroLifecycleHealth::Conflict => NoIntroHealthView::Conflict,
        NoIntroLifecycleHealth::Invalid => NoIntroHealthView::Invalid,
        NoIntroLifecycleHealth::NoCurrent => NoIntroHealthView::NoCurrent,
    }
}

pub(crate) fn show(ui: &mut egui::Ui, view: &DatSourcesPageView) {
    let health = build(view);
    widgets::full_width_card(ui, |ui| {
        ui.horizontal_wrapped(|ui| {
            ui.heading("Verify your collection");
            if health.catalogue_count == 0 {
                widgets::status_badge(ui, "Not set up", widgets::StatusTone::Info);
            } else if health.attention_count == 0 && health.checked_count > 0 {
                widgets::status_badge(ui, "Healthy", widgets::StatusTone::Success);
            } else if health.attention_count > 0 {
                widgets::status_badge(ui, "Needs attention", widgets::StatusTone::Warning);
            } else {
                widgets::status_badge(ui, "Not checked", widgets::StatusTone::Info);
            }
        });
        ui.label(
            "Trusted catalogues help EmuWiz identify games and show what still needs review. Verification is read-only.",
        );
        if health.catalogue_count == 0 {
            ui.strong("No DATs added");
            ui.label("Add trusted catalogue data to check game names, versions, and known-good identities.");
        }
        ui.add_space(theme::SECTION_GAP / 2.0);
        ui.columns(4, |columns| {
            metric(
                &mut columns[0],
                "Catalogue lists known",
                health.catalogue_count,
                None,
            );
            metric(
                &mut columns[1],
                "Checked",
                health.checked_count,
                Some(health.catalogue_count),
            );
            metric(
                &mut columns[2],
                "Healthy",
                health.healthy_count,
                Some(health.catalogue_count),
            );
            metric(
                &mut columns[3],
                "Needs attention",
                health.attention_count,
                None,
            );
        });
        ui.add_space(theme::SECTION_GAP / 2.0);
        ui.label(
            "Use the catalogue controls below to validate sources, then open a platform row for coverage details.",
        );
    });

    if health.attention_count > 0 {
        widgets::section_header(
            ui,
            "What needs attention",
            Some("Only current catalogue evidence is listed here."),
        );
        widgets::card(ui, |ui| {
            for row in view.rows.iter().filter(|row| wants_attention(row)) {
                if row.health_stale {
                    ui.label(format!(
                        "{} — catalogue changed; validate it again",
                        row.display_name
                    ));
                } else if matches!(
                    row.health_state,
                    DatHealthState::Invalid | DatHealthState::Unreadable
                ) {
                    ui.label(format!(
                        "{} — {}",
                        row.display_name,
                        row.health_state.label()
                    ));
                }
            }
            if !view.load_problems.is_empty() {
                ui.label(format!(
                    "{} catalogue load issue(s) need review",
                    view.load_problems.len()
                ));
            }
            if !view.unresolved.is_empty() {
                ui.label(format!(
                    "{} saved setting(s) are not understood by this build",
                    view.unresolved.len()
                ));
            }
        });
    }

    show_catalogue_status(ui, view);
    show_no_intro(ui, view);
    if let Some(summary) = health.romm {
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

fn show_catalogue_status(ui: &mut egui::Ui, view: &DatSourcesPageView) {
    widgets::section_header(
        ui,
        "Collection coverage",
        Some("Open a catalogue below to see how much of its list you own."),
    );
    if view.coverage_sources.is_empty() {
        widgets::card(ui, |ui| {
            ui.strong("No catalogue coverage yet");
            ui.label("Add trusted catalogue data to compare owned games with expected identities.");
        });
        return;
    }
    let read = view
        .coverage_sources
        .iter()
        .filter(|source| matches!(source.load, CoverageLoad::Ready(_)))
        .count();
    if read > 0 {
        ui.label(format!(
            "{read} of {} catalogues opened so far",
            view.coverage_sources.len()
        ));
    }
    for source in view
        .coverage_sources
        .iter()
        .filter(|source| matches!(source.load, CoverageLoad::Ready(_)))
    {
        let Some((platform, owned, checked, verified, expected)) = coverage_line(&source.load)
        else {
            continue;
        };
        widgets::card(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong(platform);
                widgets::status_badge(
                    ui,
                    format!("{verified} verified"),
                    widgets::StatusTone::Success,
                );
            });
            ui.label(format!("Owned {owned} · Checked {checked}"));
            match expected {
                Some(expected) => ui.label(format!(
                    "Expected {expected} · Coverage {}%",
                    percentage(verified, expected)
                )),
                None => ui.label("Expected count unavailable — coverage cannot be determined yet."),
            };
        });
    }
}

fn coverage_line(load: &CoverageLoad) -> Option<(&str, usize, usize, usize, Option<u64>)> {
    let CoverageLoad::Ready(unit) = load else {
        return None;
    };
    match unit {
        CoverageUnitView::Canonical(view) => Some((
            view.platform.as_str(),
            view.owned,
            view.checked,
            view.verified_current,
            match view.expected {
                ExpectedStatusView::Available { unique_count } => Some(unique_count),
                ExpectedStatusView::Unavailable { .. } => None,
            },
        )),
        CoverageUnitView::Arcade(view) => Some((
            view.platform.as_str(),
            view.checked_sets,
            view.checked_sets,
            view.complete_sets,
            match view.expected {
                ExpectedStatusView::Available { unique_count } => Some(unique_count),
                ExpectedStatusView::Unavailable { .. } => None,
            },
        )),
    }
}

fn percentage(numerator: usize, denominator: u64) -> String {
    if denominator == 0 {
        return "—".to_string();
    }
    format!("{:.1}", numerator as f64 * 100.0 / denominator as f64)
}

/// What the No-Intro catalogues are doing: a word, and lines in plain English.
/// EmuWiz has no way to ask No-Intro for its newest lists, so they are never
/// called current; their own dates are shown instead.
fn no_intro_lines(in_use: Option<&ProviderInUse>) -> (&'static str, Vec<String>) {
    let lists = |count: usize| match count {
        1 => "1 No-Intro catalogue".to_string(),
        _ => format!("{count} No-Intro catalogues"),
    };
    let how = "No-Intro has no automatic update check. To get newer lists, download the daily pack from its website and import it here.";
    let Some(have) = in_use else {
        return (
            "COUNTING",
            vec!["Counting your No-Intro catalogues\u{2026}".into()],
        );
    };
    if have.catalogues == 0 {
        return (
            "NOT ADDED",
            vec!["No-Intro lists are for cartridge and handheld games. Download the daily pack from its website and import it here.".into()],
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
    fn no_current_is_neutral_and_does_not_fabricate_counts() {
        let health = no_intro_health(None, false);
        assert_eq!(health, NoIntroHealthView::NoCurrent);
    }

    #[test]
    fn unavailable_is_distinct_from_no_current() {
        assert_eq!(no_intro_health(None, true), NoIntroHealthView::Unavailable);
    }

    #[test]
    fn zero_denominator_never_becomes_zero_percent() {
        assert_eq!(percentage(0, 0), "—");
    }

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
        assert!(text.contains("import it here"), "{text}");
        have.dates = Some(("2023-10-12".into(), "2025-03-01".into()));
        have.undated.truncate(2);
        let (_, text) = words(Some(have));
        assert!(text.contains("from 2023-10-12 to 2025-03-01."), "{text}");
        assert!(text.contains("Date unknown for 2 of them."), "{text}");
    }
}
