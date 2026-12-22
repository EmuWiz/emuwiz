//! Deterministic, local Mr Wiz guidance for native v2.
//!
//! Guidance is a projection of evidence already held by the page. It never
//! probes the network, invents a state, or opens a modal interaction.
//!
//! There is exactly one engine, in the `guidance/` submodules:
//!
//! * [`model`]: the typed vocabulary (categories, levels, topics, the six mascot
//!   states, pages, offered actions, typed facts and evidence);
//! * [`script`]: the authored-script schema and its message templates;
//! * [`catalogue`]: the authored scripts (the 42 designed scripts, and the 35
//!   messages the pre-engine implementation shipped, unchanged);
//! * [`select`]: pure, deterministic selection and provenance;
//! * [`exposure`]: the in-memory repeat/suppression model.
//!
//! This file keeps the page-facing surface (`GuidanceContext`, `GuidancePage`,
//! `GuidanceState`, [`show`]) and the egui rendering. It does not choose
//! anything itself. Phase 1 is backend-only: placement, layout, actions and
//! exposure are not wired into any page yet, so what a page shows is exactly what
//! it showed before, now selected by the engine.

use crate::ui::theme;
use eframe::egui;

#[cfg(test)]
mod audit;
mod catalogue;
mod evidence;
#[cfg(test)]
mod evidence_coverage;
#[cfg(test)]
mod evidence_tests;
mod exposure;
mod model;
mod script;
mod select;
#[cfg(test)]
mod tests;

pub(super) use model::{GuidanceCategory, GuidanceContext, GuidancePage, MascotState};

/// Project the selected catalogue row without probing a file during rendering.
pub(super) fn add_selected_game(context: &mut GuidanceContext, game: &super::library::Game) {
    use archivefs_core::launch::{
        CanonicalIdentityStatus, EvidenceFreshness, canonical_identity_for_saved_report,
    };
    context.evidence.launch_identity_verified = Some(game.identified);
    let identity = game.dat_exact.is_none().then(|| {
        game.archive
            .identity_report
            .as_ref()
            .map(|report| {
                canonical_identity_for_saved_report(
                    report,
                    EvidenceFreshness::from_stored_health(&game.archive.last_known_health),
                )
                .0
            })
            .unwrap_or(CanonicalIdentityStatus::Unknown)
    });
    context.evidence.facts.extend(
        evidence::GameGuidanceEvidence {
            game_selected: Some(true),
            identity,
            ..Default::default()
        }
        .facts(),
    );
    if game.known_missing() {
        context.evidence.blocker = Some("The last scan could not find this game file.".into());
    } else if let Some(why) = game.not_here() {
        context.evidence.blocker = Some(format!("{why}. The game may still be there."));
    }
}

/// The Cheat Finder page is shown: its read-only explanation applies.
pub(super) fn add_cheat_finder(context: &mut GuidanceContext) {
    context.evidence.facts.extend(
        evidence::CheatGuidanceEvidence {
            finder_open: true,
            ..Default::default()
        }
        .facts(),
    );
}

impl GuidanceCategory {
    fn label(self) -> &'static str {
        match self {
            Self::Tip => "Tip",
            Self::Explain => "Explain",
            Self::WhyBlocked => "Why this is blocked",
            Self::Success => "Ready",
            Self::Warning => "Warning",
            Self::EmptyState => "Nothing here yet",
        }
    }

    fn colour(self, blue: bool) -> egui::Color32 {
        if blue {
            return match self {
                Self::Tip | Self::Explain => theme::blue::ACCENT,
                Self::Success => theme::blue::OK,
                Self::WhyBlocked | Self::Warning => theme::blue::WARN,
                Self::EmptyState => theme::blue::DIM_TEXT,
            };
        }
        match self {
            Self::Tip | Self::Explain => theme::TEAL,
            Self::Success => theme::SUCCESS,
            Self::WhyBlocked | Self::Warning => theme::WARNING,
            Self::EmptyState => theme::SECONDARY_TEXT,
        }
    }
}

/// The guidance a page currently shows: the selected script's Quick message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct GuidanceTip {
    pub(super) key: &'static str,
    pub(super) category: GuidanceCategory,
    pub(super) mascot: MascotState,
    pub(super) message: String,
}

/// Session state for guidance. Selection itself is stateless; the exposure model
/// (repeat suppression) is held here for the Phase 2 wiring and is not consulted
/// yet, so pages behave exactly as before.
#[derive(Debug, Default)]
pub(super) struct GuidanceState {
    #[allow(dead_code)]
    exposure: exposure::ExposureState,
}

impl GuidanceState {
    /// The one message for this context, or `None` when no script applies (a hub,
    /// or a page with nothing to say, shows nothing). Pure: the same context gives
    /// the same answer regardless of what was shown before.
    pub(super) fn select(&mut self, context: &GuidanceContext) -> Option<GuidanceTip> {
        let facts = context.evidence.facts();
        let selection = select::select(context.page, &facts)?;
        let item = selection.item(model::GuidanceLevel::Quick);
        Some(GuidanceTip {
            key: item.id,
            category: item.category,
            mascot: item.mascot,
            message: item.message,
        })
    }
}

impl GuidanceCategory {
    /// Whether this kind of message stays at the top of the page. A blocker, a
    /// warning or an empty page must be seen where the problem is; a general
    /// tip or explanation lives in the "?" helper instead.
    fn stays_on_page(self) -> bool {
        matches!(self, Self::WhyBlocked | Self::Warning | Self::EmptyState)
    }
}

fn about_id() -> egui::Id {
    egui::Id::new("guidance_about_this_page")
}

/// The message to draw at the top of the page, if any. A general tip or
/// explanation is kept for the "?" helper ([`about_this_page`]) instead, and
/// the helper's copy is cleared whenever the page has none.
pub(super) fn page_tip(
    ctx: &egui::Context,
    state: &mut GuidanceState,
    context: Option<GuidanceContext>,
) -> Option<GuidanceTip> {
    let tip = context.and_then(|context| state.select(&context));
    let (page, helper) = match tip {
        Some(tip) if !tip.category.stays_on_page() => (None, Some(tip)),
        other => (other, None),
    };
    ctx.data_mut(|data| data.insert_temp(about_id(), helper));
    page
}

/// The current page's tip or explanation, shown in the "?" helper.
pub(super) fn about_this_page(ctx: &egui::Context) -> Option<GuidanceTip> {
    ctx.data(|data| data.get_temp::<Option<GuidanceTip>>(about_id()))
        .flatten()
}

/// Page-authored explanation using the same approved Blue Mr Wiz presentation.
/// The owning workflow supplies its own explicit-choice context, never an authority claim.
pub(super) fn show_tip(ui: &mut egui::Ui, selected: &GuidanceTip) {
    let blue = theme::blue_profile(ui);
    let colour = selected.category.colour(blue);
    // In Blue this is the same look as Mr Wizzy's other lines (a cyan-edged
    // rounded card, his name in violet); the wording and size are unchanged.
    let (fill, edge, radius) = if blue {
        (
            theme::blue::CARD_SURFACE_TOP,
            theme::blue::CYAN.gamma_multiply(0.6),
            12,
        )
    } else {
        (colour.gamma_multiply(0.10), colour.gamma_multiply(0.55), 6)
    };
    egui::Frame::new()
        .fill(fill)
        .stroke(egui::Stroke::new(1.0_f32, edge))
        .corner_radius(radius)
        .inner_margin(egui::Margin::symmetric(10, 6))
        .show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                // Without this the first row keeps a button's height, leaving
                // a wider gap under it than between the other wrapped rows.
                ui.spacing_mut().interact_size.y = 0.0;
                let name = egui::RichText::new(format!("Mr Wizzy · {}", selected.category.label()))
                    .strong();
                ui.label(if blue {
                    name.color(theme::blue::VIOLET)
                } else {
                    name
                });
                ui.label(&selected.message);
            });
        });
}
