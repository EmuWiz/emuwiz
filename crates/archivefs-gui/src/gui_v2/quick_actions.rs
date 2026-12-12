//! The everyday-journey panel shown on Home and Library: large, labelled
//! buttons that each open the same page as the matching sidebar destination
//! (never a second copy). Owners re-point an action by changing
//! [`QuickAction::target`]; the panel itself stays the same on both pages.
use eframe::egui;

use super::nav_groups::{self, NavIcon};
use super::routes::Route;
use super::simple_shell::palette;

/// Minimum width of one button; the grid fits as many columns as the page
/// allows (and so reflows to one column at large scale instead of clipping).
const BUTTON_MIN_WIDTH: f32 = 250.0;
const BUTTON_HEIGHT: f32 = 64.0;
const GAP: f32 = 12.0;
/// Window height (points) from which Home shows the open section: 1080p at
/// 100% scale. Below that the title-row menu is used.
const HOME_OPEN_HEIGHT: f32 = 1000.0;
const ROW_BUTTON_HEIGHT: f32 = 46.0;
/// The one-row variant needs this much width per button.
const ROW_BUTTON_MIN_WIDTH: f32 = 168.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum QuickAction {
    RescanLibrary,
    AddFolder,
    AddFiles,
    ManageFolders,
    Identify,
    DetectSystems,
    Rename,
    Duplicates,
    Artwork,
    CheckLibrary,
}

pub(super) const QUICK_ACTIONS: [QuickAction; 10] = [
    QuickAction::RescanLibrary,
    QuickAction::AddFolder,
    QuickAction::AddFiles,
    QuickAction::ManageFolders,
    QuickAction::Identify,
    QuickAction::DetectSystems,
    QuickAction::Rename,
    QuickAction::Duplicates,
    QuickAction::Artwork,
    QuickAction::CheckLibrary,
];

/// What a click does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum QuickTarget {
    Route(Route),
    /// Scan every enabled game folder now.
    Rescan,
    /// Open the folder picker and add the chosen folder.
    AddFolder,
    /// Shown disabled with the reason as its tooltip.
    Pending(&'static str),
}

impl QuickAction {
    pub fn label(self) -> &'static str {
        match self {
            Self::RescanLibrary => "Rescan Library",
            Self::AddFolder => "Add New Folder",
            Self::AddFiles => "Add Individual Game Files",
            Self::ManageFolders => "Manage Existing Folders",
            Self::Identify => "Identify Games",
            Self::DetectSystems => "Detect Game Systems",
            Self::Rename => "Rename Games",
            Self::Duplicates => "Find Duplicates",
            Self::Artwork => "Artwork & Metadata",
            Self::CheckLibrary => "Check Library",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Self::RescanLibrary => "Look for new and changed games in your folders",
            Self::AddFolder => "Pick a folder; EmuWiz detects the systems",
            Self::AddFiles => "Coming soon",
            Self::ManageFolders => "See each folder, its games and last scan",
            Self::Identify => "Check games against trusted catalogues",
            Self::DetectSystems => "Work out which system each game is for",
            Self::Rename => "Preview verified names, then rename with Undo",
            Self::Duplicates => "Review exact copies safely",
            Self::Artwork => "Covers and information for your games",
            Self::CheckLibrary => "Find and fix problems",
        }
    }

    fn icon(self) -> NavIcon {
        match self {
            Self::RescanLibrary => NavIcon::Undo,
            Self::AddFolder => NavIcon::Plus,
            Self::AddFiles => NavIcon::Plus,
            Self::ManageFolders => NavIcon::Folder,
            Self::Identify => NavIcon::Magnifier,
            Self::DetectSystems => NavIcon::Tag,
            Self::Rename => NavIcon::Pencil,
            Self::Duplicates => NavIcon::Copies,
            Self::Artwork => NavIcon::Picture,
            Self::CheckLibrary => NavIcon::Wrench,
        }
    }

    /// The sidebar entry whose page this opens, so a shortcut can never
    /// drift from its destination.
    fn nav_id(self) -> Option<&'static str> {
        Some(match self {
            Self::Identify => "identify-games",
            Self::DetectSystems => "detect-systems",
            Self::Rename => "rename-games",
            Self::Duplicates => "duplicates",
            Self::Artwork => "artwork",
            Self::CheckLibrary => "repair",
            _ => return None,
        })
    }

    pub fn target(self) -> QuickTarget {
        // The read-only library check: files never catalogued and entries
        // whose files are gone.
        if self == Self::CheckLibrary {
            return QuickTarget::Route(Route::LibraryFiles);
        }
        if let Some(entry) = self.nav_id().and_then(nav_groups::entry)
            && let Some(route) = entry.route()
        {
            return QuickTarget::Route(route);
        }
        match self {
            Self::RescanLibrary => QuickTarget::Rescan,
            Self::AddFolder => QuickTarget::AddFolder,
            Self::ManageFolders => QuickTarget::Route(Route::LibraryFolders),
            _ => QuickTarget::Pending(
                "Adding single game files is coming soon: it needs a way to import one file safely.",
            ),
        }
    }
}

/// Lays the ten buttons out in `width`, as many columns as fit, and returns
/// the route chosen. `full` is the large Home style with a hint line.
fn button_grid(ui: &mut egui::Ui, width: f32, full: bool) -> Option<QuickTarget> {
    let mut chosen = None;
    let (min_width, gap, max_columns) = if full {
        (BUTTON_MIN_WIDTH, GAP, 5)
    } else {
        (ROW_BUTTON_MIN_WIDTH, 8.0, QUICK_ACTIONS.len())
    };
    let columns = (((width + gap) / (min_width + gap)).floor() as usize).clamp(1, max_columns);
    let button_width = (width - gap * (columns as f32 - 1.0)) / columns as f32;
    for row in QUICK_ACTIONS.chunks(columns) {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for action in row {
                if let Some(route) = quick_button(ui, *action, button_width, !full) {
                    chosen = Some(route);
                }
            }
        });
        ui.add_space(gap - 4.0);
    }
    chosen
}

/// Home's open "Quick actions" section (large buttons with a hint line),
/// collapsible, wrapping to fewer columns at large scale. Returns the route
/// chosen. Windows without room use [`quick_actions_menu`] on the title row.
pub(super) fn quick_actions_section(ui: &mut egui::Ui) -> Option<QuickTarget> {
    let mut chosen = None;
    egui::CollapsingHeader::new(
        egui::RichText::new("Quick actions")
            .size(22.0)
            .strong()
            .color(palette::PRIMARY_TEXT),
    )
    .id_salt("v2_quick_actions_home")
    .default_open(true)
    .show(ui, |ui| {
        ui.add_space(4.0);
        // Leave room for the page's scroll bar so the last column is not cut off.
        chosen = button_grid(ui, ui.available_width() - 20.0, true);
    });
    chosen
}

/// Whether Home has the height for the open section beside its own content
/// (1080p at 100% scale does).
pub(super) fn home_has_room(ui: &egui::Ui) -> bool {
    ui.ctx().content_rect().height() >= HOME_OPEN_HEIGHT && !crate::ui::components::blue_compact(ui)
}

/// The Library's title-row actions: Rescan Library, Add New Folder and
/// Identify Games as visible labelled buttons, then the menu with all ten.
/// Draws left to right and wraps with the title when the row is narrow.
pub(super) fn title_row_actions(ui: &mut egui::Ui) -> Option<QuickTarget> {
    let mut chosen = None;
    // A compact window (the narrow rail layout, very large scale) has no
    // height to spare for wrapped buttons: the menu alone carries all ten.
    let visible: &[QuickAction] = if crate::ui::components::blue_compact(ui) {
        &[]
    } else {
        &[
            QuickAction::RescanLibrary,
            QuickAction::AddFolder,
            QuickAction::Identify,
        ]
    };
    for &action in visible {
        let label_width =
            super::title_fit::text_width(ui, action.label(), &egui::FontId::proportional(16.0));
        if let Some(route) = quick_button(ui, action, label_width + 64.0, true) {
            chosen = Some(route);
        }
    }
    if let Some(route) = quick_actions_menu(ui, "Quick actions") {
        chosen = Some(route);
    }
    chosen
}

/// A "Quick actions" menu button for a title row: costs no height, works at
/// every scale. The popup is the same wrapped grid of ten buttons.
pub(super) fn quick_actions_menu(ui: &mut egui::Ui, label: &str) -> Option<QuickTarget> {
    let mut chosen = None;
    let width = (ui.ctx().content_rect().width() - 96.0).clamp(220.0, 960.0);
    let button = egui::Button::new(egui::RichText::new(label).size(18.0))
        .fill(palette::PRIMARY_ACTION)
        .corner_radius(10)
        .min_size(egui::vec2(170.0, 44.0));
    egui::containers::menu::MenuButton::from_button(button).ui(ui, |ui| {
        ui.set_width(width);
        chosen = button_grid(ui, width, false);
    });
    chosen
}

fn quick_button(
    ui: &mut egui::Ui,
    action: QuickAction,
    width: f32,
    compact: bool,
) -> Option<QuickTarget> {
    let target = action.target();
    let enabled = !matches!(target, QuickTarget::Pending(_));
    let (rect, response) = ui.allocate_exact_size(
        egui::vec2(
            width,
            if compact {
                ROW_BUTTON_HEIGHT
            } else {
                BUTTON_HEIGHT
            },
        ),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    response.widget_info(|| {
        egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, action.label())
    });
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let fill = if !enabled {
            palette::CARD_SURFACE
        } else if response.hovered() {
            palette::SELECTED
        } else {
            palette::RAISED_SURFACE
        };
        painter.rect(
            rect,
            12.0,
            fill,
            egui::Stroke::new(
                1.0_f32,
                if response.hovered() && enabled {
                    palette::ACCENT
                } else {
                    palette::BORDER_SUBTLE
                },
            ),
            egui::StrokeKind::Inside,
        );
        let colour = if enabled {
            palette::PRIMARY_TEXT
        } else {
            palette::DIM_TEXT
        };
        nav_groups::paint_icon(
            painter,
            action.icon(),
            egui::Rect::from_center_size(
                egui::pos2(
                    rect.left() + if compact { 24.0 } else { 32.0 },
                    rect.center().y,
                ),
                egui::vec2(28.0, 28.0),
            ),
            if enabled { palette::ACCENT } else { colour },
        );
        if compact {
            let label = painter.layout(
                action.label().to_owned(),
                egui::FontId::proportional(16.0),
                colour,
                width - 48.0,
            );
            let top = rect.center().y - label.size().y / 2.0;
            painter.galley(egui::pos2(rect.left() + 42.0, top), label, colour);
        } else {
            let text_x = rect.left() + 62.0;
            let room = rect.right() - text_x - 8.0;
            let title = painter.layout(
                action.label().to_owned(),
                egui::FontId::proportional(18.0),
                colour,
                room,
            );
            let hint = painter.layout(
                action.hint().to_owned(),
                egui::FontId::proportional(13.0),
                palette::SECONDARY_TEXT,
                room,
            );
            let total = title.size().y + hint.size().y + 2.0;
            let top = rect.center().y - total / 2.0;
            let title_height = title.size().y;
            painter.galley(egui::pos2(text_x, top), title, colour);
            painter.galley(
                egui::pos2(text_x, top + title_height + 2.0),
                hint,
                palette::SECONDARY_TEXT,
            );
        }
    }
    crate::ui::theme::paint_focus_ring(ui, &response, rect, 12.0);
    let clicked = response.clicked();
    if let QuickTarget::Pending(reason) = &target {
        response.on_hover_text(*reason);
    }
    match target {
        QuickTarget::Pending(_) => None,
        target if clicked => Some(target),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcuts_open_the_same_page_as_their_sidebar_entry() {
        for (action, id) in [
            (QuickAction::Identify, "identify-games"),
            (QuickAction::Rename, "rename-games"),
            (QuickAction::Duplicates, "duplicates"),
        ] {
            let entry = nav_groups::entry(id).unwrap();
            assert_eq!(
                action.target(),
                QuickTarget::Route(entry.route().unwrap()),
                "{}",
                action.label()
            );
        }
    }

    #[test]
    fn the_folder_buttons_start_the_work_or_open_the_game_folders_page() {
        assert_eq!(QuickAction::RescanLibrary.target(), QuickTarget::Rescan);
        assert_eq!(QuickAction::AddFolder.target(), QuickTarget::AddFolder);
        assert_eq!(
            QuickAction::ManageFolders.target(),
            QuickTarget::Route(Route::LibraryFolders)
        );
    }

    #[test]
    fn check_library_opens_the_read_only_library_files_check() {
        assert_eq!(
            QuickAction::CheckLibrary.target(),
            QuickTarget::Route(Route::LibraryFiles)
        );
    }

    #[test]
    fn single_file_import_is_shown_disabled() {
        assert!(matches!(
            QuickAction::AddFiles.target(),
            QuickTarget::Pending(_)
        ));
    }
}
