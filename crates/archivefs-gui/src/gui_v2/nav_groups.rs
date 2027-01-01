//! The Blue sidebar: collapsible, labelled groups of destinations with
//! pinning. This table is the one place that lists where each destination
//! opens; owners wire their page by changing the `route` of their entry
//! (never by adding a second copy of a page), and every shortcut elsewhere
//! (the quick-action panel on Home and Library, Game Details) opens the same
//! entry through [`entry`] and [`NavEntry::route`].
use std::collections::BTreeSet;

use eframe::egui;

use super::routes::{Route, Section, ToolPage};
use super::simple_shell::{
    NAV_LABEL_SIZE, NAV_TARGET_HEIGHT, nav_metrics, palette, show_reveal_scroll,
};

/// The groups, in sidebar order. `Pinned` is built from the saved pins and is
/// shown first, only when something is pinned.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) enum NavGroup {
    Pinned,
    Home,
    Collection,
    PlayCustomise,
    ManageMaintain,
}

impl NavGroup {
    pub fn label(self) -> &'static str {
        match self {
            Self::Pinned => "Pinned",
            Self::Home => "Home",
            Self::Collection => "Your collection",
            Self::PlayCustomise => "Play & customise",
            Self::ManageMaintain => "Manage & maintain",
        }
    }

    pub fn key(self) -> &'static str {
        match self {
            Self::Pinned => "pinned",
            Self::Home => "home",
            Self::Collection => "collection",
            Self::PlayCustomise => "play",
            Self::ManageMaintain => "manage",
        }
    }
}

const GROUPS: [NavGroup; 4] = [
    NavGroup::Home,
    NavGroup::Collection,
    NavGroup::PlayCustomise,
    NavGroup::ManageMaintain,
];

/// Meaningful vector icons, painted by [`paint_icon`] (no font dependency).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NavIcon {
    Home,
    Bell,
    Clock,
    Grid,
    Magnifier,
    Tag,
    Pencil,
    Folder,
    Copies,
    Stack,
    Picture,
    Controller,
    Sparkle,
    Disk,
    Card,
    Puzzle,
    Palette,
    Book,
    Box,
    Swap,
    Refresh,
    Wrench,
    Undo,
    Gear,
    Tools,
    Plus,
}

/// Where an entry opens. `Tools` opens the All Tools browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NavTarget {
    Route(Route),
    Tools,
    /// Opens the Clean Up Library window over the page being shown.
    CleanUp,
    /// Not wired yet: shown, disabled, with the reason as its tooltip.
    /// No entry is pending now that every page exists; kept for the next one.
    #[allow(dead_code)]
    Pending(&'static str),
}

pub(super) struct NavEntry {
    /// Stable, saved with the pins. Never reuse or rename an id.
    pub id: &'static str,
    pub label: &'static str,
    pub purpose: &'static str,
    pub group: NavGroup,
    pub icon: NavIcon,
    pub target: fn() -> NavTarget,
}

impl NavEntry {
    #[cfg(test)]
    pub fn label(&self) -> &'static str {
        self.label
    }

    /// The sidebar row of this entry in its own group (tests).
    #[cfg(test)]
    pub fn row_id(&self) -> egui::Id {
        row_id(self.group, self.id)
    }

    pub fn route(&self) -> Option<Route> {
        match (self.target)() {
            NavTarget::Route(route) => Some(route),
            _ => None,
        }
    }
}

macro_rules! route {
    ($route:expr) => {
        || NavTarget::Route($route)
    };
}

/// The destinations. One row each; owners: see the redesign ledger.
pub(super) const ENTRIES: &[NavEntry] = &[
    // ---- Home
    NavEntry {
        id: "home",
        label: "Home",
        purpose: "Pick up where you left off.",
        group: NavGroup::Home,
        icon: NavIcon::Home,
        target: route!(Route::Home),
    },
    NavEntry {
        id: "whats-new",
        label: "What's New",
        purpose: "What changed, with a direct link to each new feature.",
        group: NavGroup::Home,
        icon: NavIcon::Bell,
        target: route!(Route::Tool(ToolPage::WhatsNew)),
    },
    NavEntry {
        id: "recently-played",
        label: "Recently Played",
        purpose: "Your latest play sessions and save history.",
        group: NavGroup::Home,
        icon: NavIcon::Clock,
        target: route!(Route::Tool(ToolPage::RecentlyPlayed)),
    },
    // ---- Your collection
    NavEntry {
        id: "game-library",
        label: "Game Library",
        purpose: "Browse, search and open your games.",
        group: NavGroup::Collection,
        icon: NavIcon::Grid,
        target: route!(Route::BrowsePlay),
    },
    NavEntry {
        id: "identify-games",
        label: "Identify Games",
        purpose: "Check games against trusted catalogues.",
        group: NavGroup::Collection,
        icon: NavIcon::Magnifier,
        target: route!(Route::Section(Section::Check)),
    },
    NavEntry {
        id: "detect-systems",
        label: "Detect Systems",
        purpose: "Work out which system each game belongs to.",
        group: NavGroup::Collection,
        icon: NavIcon::Tag,
        target: route!(Route::FolderSystems),
    },
    NavEntry {
        id: "rename-games",
        label: "Rename Games",
        purpose: "Preview verified filenames and rename, with Undo.",
        group: NavGroup::Collection,
        icon: NavIcon::Pencil,
        target: route!(Route::RenameGames),
    },
    NavEntry {
        id: "organise-library",
        label: "Organise Library",
        purpose: "Arrange your collection into tidy folders.",
        group: NavGroup::Collection,
        icon: NavIcon::Folder,
        target: route!(Route::Tool(ToolPage::FolderCheck)),
    },
    NavEntry {
        id: "duplicates",
        label: "Duplicates",
        purpose: "Review exact copies without collapsing different releases.",
        group: NavGroup::Collection,
        icon: NavIcon::Copies,
        target: route!(Route::Section(Section::Duplicates)),
    },
    NavEntry {
        id: "game-collections",
        label: "Game Collections",
        purpose: "Hand-picked sets of games, such as favourites.",
        group: NavGroup::Collection,
        icon: NavIcon::Stack,
        target: route!(Route::Tool(ToolPage::GameCollections)),
    },
    NavEntry {
        id: "collections",
        label: "Library Views",
        purpose: "Show your library as folders of links. Your games are not moved.",
        group: NavGroup::Collection,
        icon: NavIcon::Stack,
        target: route!(Route::Tool(ToolPage::LibraryViews)),
    },
    NavEntry {
        id: "artwork",
        label: "Artwork",
        purpose: "Covers, screenshots and information for your games.",
        group: NavGroup::Collection,
        icon: NavIcon::Picture,
        target: route!(Route::Section(Section::Artwork)),
    },
    // ---- Play & customise
    NavEntry {
        id: "emulators",
        label: "Emulators",
        purpose: "Installed emulators and what they need to play your games.",
        group: NavGroup::PlayCustomise,
        icon: NavIcon::Controller,
        target: route!(Route::Section(Section::EmulatorsFamily)),
    },
    NavEntry {
        id: "cheats",
        label: "Cheats Centre",
        purpose: "Cheat codes, the live Cheat Finder and saved cheats.",
        group: NavGroup::PlayCustomise,
        icon: NavIcon::Sparkle,
        target: route!(Route::Section(Section::CheatsMods)),
    },
    NavEntry {
        id: "save-centre",
        label: "Save Centre",
        purpose: "Saves, save states and the Save Editor.",
        group: NavGroup::PlayCustomise,
        icon: NavIcon::Disk,
        target: route!(Route::Section(Section::Saves)),
    },
    NavEntry {
        id: "memory-cards",
        label: "Memory Cards",
        purpose: "Memory cards and the games saved on them.",
        group: NavGroup::PlayCustomise,
        icon: NavIcon::Card,
        target: route!(Route::Tool(ToolPage::MemoryCards)),
    },
    NavEntry {
        id: "mods",
        label: "Mods & Patches",
        purpose: "Game modifications, patches and translations, with Undo.",
        group: NavGroup::PlayCustomise,
        icon: NavIcon::Puzzle,
        target: route!(Route::Tool(ToolPage::ModsPatches)),
    },
    NavEntry {
        id: "rosetta-museum",
        label: "ROSETTA Museum",
        purpose: "Hidden menus, debug features and unused content in games.",
        group: NavGroup::PlayCustomise,
        icon: NavIcon::Book,
        target: route!(Route::Tool(ToolPage::RosettaMuseum)),
    },
    NavEntry {
        id: "research-centre",
        label: "Research Centre",
        purpose: "Investigate your games for hidden features with an AI model you run yourself.",
        group: NavGroup::PlayCustomise,
        icon: NavIcon::Magnifier,
        target: route!(Route::Tool(ToolPage::ResearchCentre)),
    },
    NavEntry {
        id: "graphics",
        label: "Graphics",
        purpose: "Picture styles, shaders and display options.",
        group: NavGroup::PlayCustomise,
        icon: NavIcon::Palette,
        target: route!(Route::Tool(ToolPage::Graphics)),
    },
    // ---- Manage & maintain
    NavEntry {
        id: "dat-catalogues",
        label: "DAT Catalogues",
        purpose: "The trusted catalogues EmuWiz checks your games against.",
        group: NavGroup::ManageMaintain,
        icon: NavIcon::Book,
        target: route!(Route::Section(Section::Dat)),
    },
    NavEntry {
        id: "sources-providers",
        label: "Sources & Providers",
        purpose: "Where your game information and artwork come from, and your keys.",
        group: NavGroup::ManageMaintain,
        icon: NavIcon::Sparkle,
        target: route!(Route::Section(Section::SourcesProviders)),
    },
    NavEntry {
        id: "storage",
        label: "Storage",
        purpose: "Space used, and verified conversions that shrink it.",
        group: NavGroup::ManageMaintain,
        icon: NavIcon::Box,
        target: route!(Route::Section(Section::Storage)),
    },
    NavEntry {
        id: "library-cleanup",
        label: "Clean Up Library",
        purpose: "Clean up moved, missing and old library entries and empty folders, with Undo.",
        group: NavGroup::ManageMaintain,
        icon: NavIcon::Refresh,
        target: || NavTarget::CleanUp,
    },
    NavEntry {
        id: "import-export",
        label: "Import & Export",
        purpose: "Publish your library to a frontend, or bring one in.",
        group: NavGroup::ManageMaintain,
        icon: NavIcon::Swap,
        target: route!(Route::Section(Section::Build)),
    },
    NavEntry {
        id: "repair",
        label: "Repair & Recovery",
        purpose: "Problems, safe fixes and recovery.",
        group: NavGroup::ManageMaintain,
        icon: NavIcon::Wrench,
        target: route!(Route::Section(Section::ProblemsRepair)),
    },
    NavEntry {
        id: "history",
        label: "History & Undo",
        purpose: "Review previous changes and undo them.",
        group: NavGroup::ManageMaintain,
        icon: NavIcon::Undo,
        target: route!(Route::Section(Section::History)),
    },
    NavEntry {
        id: "settings",
        label: "Settings",
        purpose: "Appearance, scaling and everyday preferences.",
        group: NavGroup::ManageMaintain,
        icon: NavIcon::Gear,
        target: route!(Route::Section(Section::Settings)),
    },
    NavEntry {
        id: "all-tools",
        label: "All Tools",
        purpose: "Search every tool and page.",
        group: NavGroup::ManageMaintain,
        icon: NavIcon::Tools,
        target: || NavTarget::Tools,
    },
];

pub(super) fn entry(id: &str) -> Option<&'static NavEntry> {
    ENTRIES.iter().find(|entry| entry.id == id)
}

/// The entry that a location belongs to (highlighted in the sidebar): the one
/// that opens exactly this route, else the first of the same section.
pub(super) fn entry_for(route: &Route) -> Option<&'static NavEntry> {
    // Emulator Setup is its own section but belongs to the Emulators row, not
    // to Graphics (which shares the section and used to win the fallback).
    if matches!(route, Route::Section(Section::Emulators)) {
        return entry("emulators");
    }
    ENTRIES
        .iter()
        .find(|entry| entry.route().as_ref() == Some(route))
        .or_else(|| {
            let section = route.section();
            ENTRIES
                .iter()
                .find(|entry| entry.route().is_some_and(|r| r.section() == section))
        })
}

/// Entries the controller steps through with Y and X: sidebar order (groups
/// as drawn, not the pinned copies), skipping disabled ones.
fn steppable() -> Vec<&'static NavEntry> {
    GROUPS
        .iter()
        .flat_map(|group| ENTRIES.iter().filter(move |entry| entry.group == *group))
        // Library Cleanup is a window, not a page to step onto.
        .filter(|entry| !matches!((entry.target)(), NavTarget::Pending(_) | NavTarget::CleanUp))
        .collect()
}

/// The entry `step` places from `current` (an entry id), wrapping; the first
/// (forward) or last (back) when the page belongs to none.
pub(super) fn neighbour_entry(current: Option<&str>, step: isize) -> &'static NavEntry {
    let list = steppable();
    let at = current
        .and_then(|id| list.iter().position(|entry| entry.id == id))
        .map_or(if step > 0 { -1 } else { 0 }, |i| i as isize);
    list[(at + step).rem_euclid(list.len() as isize) as usize]
}

/// The entry whose sidebar row (in its group or in Pinned) has this id.
pub(super) fn entry_for_row(id: egui::Id) -> Option<&'static NavEntry> {
    ENTRIES.iter().find(|entry| {
        row_id(entry.group, entry.id) == id || row_id(NavGroup::Pinned, entry.id) == id
    })
}

/// What the person chose in the sidebar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NavChoice {
    Open(Route),
    OpenTools,
    OpenCleanUp,
}

/// Saved with the GUI preferences: pins and collapsed groups.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(super) struct NavState {
    pub pinned: Vec<String>,
    pub collapsed: BTreeSet<String>,
}

impl NavState {
    pub fn toggle_pin(&mut self, id: &str) {
        if let Some(at) = self.pinned.iter().position(|pinned| pinned == id) {
            self.pinned.remove(at);
        } else if entry(id).is_some() {
            self.pinned.push(id.to_string());
        }
    }

    pub fn is_pinned(&self, id: &str) -> bool {
        self.pinned.iter().any(|pinned| pinned == id)
    }

    /// Pinned entries that still exist, in the order they were pinned.
    pub fn pinned_entries(&self) -> Vec<&'static NavEntry> {
        self.pinned.iter().filter_map(|id| entry(id)).collect()
    }

    /// Opens the group an entry lives in, so a controller step never lands
    /// on a hidden row.
    pub fn reveal(&mut self, entry: &NavEntry) {
        self.collapsed.remove(entry.group.key());
    }

    fn toggle_group(&mut self, group: NavGroup) {
        let key = group.key().to_string();
        if !self.collapsed.remove(&key) {
            self.collapsed.insert(key);
        }
    }
}

const ICON_SIDE: f32 = 24.0;
/// The pin-star strip at the right of a row (inside the sidebar, outside the
/// row's own click area).
const STAR_WIDTH: f32 = 28.0;
const GROUP_LABEL_SIZE: f32 = 14.0;

/// The sidebar row for the page being shown (focus, controller shell).
pub(super) fn current_row_id(route: &Route) -> Option<egui::Id> {
    entry_for(route).map(|entry| row_id(entry.group, entry.id))
}

/// Where the sidebar column ends, read from last frame's rows. `None`
/// before the first frame.
pub(super) fn sidebar_edge(context: &egui::Context) -> Option<f32> {
    let edge = ENTRIES
        .iter()
        .filter_map(|entry| context.read_response(row_id(entry.group, entry.id)))
        .map(|response| response.rect.right() + STAR_WIDTH)
        .fold(f32::NEG_INFINITY, f32::max);
    edge.is_finite().then_some(edge)
}

/// The sidebar row of `entry` as drawn now: under PINNED when it is pinned,
/// in its own group otherwise. A row that moves between the two keeps the
/// controller's focus by being focused under this id.
pub(super) fn drawn_row_id(state: &NavState, entry: &NavEntry) -> egui::Id {
    let group = if state.is_pinned(entry.id) {
        NavGroup::Pinned
    } else {
        entry.group
    };
    row_id(group, entry.id)
}

fn row_id(group: NavGroup, id: &str) -> egui::Id {
    egui::Id::new(("v2_nav_entry", group.key(), id))
}

/// Library Cleanup is lit while its window is open over the page it was opened
/// on. Going to another page lights that page, even with the window still open.
fn with_cleanup_window(
    ctx: &egui::Context,
    page: Option<&'static NavEntry>,
) -> Option<&'static NavEntry> {
    let id = egui::Id::new("library-cleanup-opened-over");
    let here = page.map(|page| page.id);
    if !super::library_cleanup_ui::is_open() {
        ctx.data_mut(|data| data.remove::<Option<&'static str>>(id));
        return page;
    }
    let over = ctx.data_mut(|data| *data.get_temp_mut_or_insert_with(id, || here));
    if over == here {
        entry("library-cleanup")
    } else {
        page
    }
}

/// The grouped sidebar. Scrolls on its own (the footer stays put); a group
/// header collapses its group; the star on a row pins it to the top. In the
/// narrow rail only the icons show.
pub(super) fn show_grouped_sidebar(
    ui: &mut egui::Ui,
    current: &Route,
    mascot: Option<&egui::TextureHandle>,
    browser_open: bool,
    rail: bool,
    state: &mut NavState,
) -> Option<NavChoice> {
    let page = if browser_open {
        entry("all-tools")
    } else {
        entry_for(current)
    };
    let selected = with_cleanup_window(ui.ctx(), page);
    let mut chosen = None;
    if rail {
        ui.vertical_centered(|ui| match mascot {
            Some(texture) => {
                ui.add(
                    egui::Image::new((texture.id(), egui::vec2(36.0, 36.0)))
                        .sense(egui::Sense::hover()),
                )
                .on_hover_text("EmuWiz");
            }
            None => {
                ui.label(egui::RichText::new("EW").size(18.0).strong());
            }
        });
        ui.add_space(10.0);
    } else {
        ui.horizontal(|ui| {
            if let Some(texture) = mascot {
                ui.add(
                    egui::Image::new((texture.id(), egui::vec2(44.0, 44.0)))
                        .sense(egui::Sense::hover()),
                );
            }
            ui.label(egui::RichText::new("EmuWiz").size(26.0).strong());
        });
        ui.add_space(12.0);
    }
    let footer = if rail { 0.0 } else { 40.0 };
    let height = (ui.available_height() - footer).max(NAV_TARGET_HEIGHT);
    let controls: Vec<egui::Id> = ENTRIES
        .iter()
        .map(|entry| {
            let group = if state.is_pinned(entry.id) {
                NavGroup::Pinned
            } else {
                entry.group
            };
            row_id(group, entry.id)
        })
        .collect();
    show_reveal_scroll(
        ui,
        std::any::TypeId::of::<NavScroll>(),
        height,
        &controls,
        selected.map(|entry| {
            let group = if state.is_pinned(entry.id) {
                NavGroup::Pinned
            } else {
                entry.group
            };
            row_id(group, entry.id)
        }),
        |ui| {
            #[cfg(test)]
            {
                let clip = ui.clip_rect();
                ui.ctx().data_mut(|data| {
                    data.insert_temp(super::simple_shell::sidebar_list_clip_id(), clip)
                });
            }
            ui.spacing_mut().item_spacing.y = 4.0;
            let pinned = state.pinned_entries();
            if !pinned.is_empty() {
                nav_group(
                    ui,
                    NavGroup::Pinned,
                    &pinned,
                    selected,
                    rail,
                    state,
                    &mut chosen,
                );
            }
            for group in GROUPS {
                // A pinned page is shown once, under PINNED, not again in its
                // own group; unpinning puts it back where it was.
                let entries = group_entries(group, state);
                if entries.is_empty() {
                    continue;
                }
                nav_group(ui, group, &entries, selected, rail, state, &mut chosen);
            }
        },
    );
    if !rail {
        ui.add_space(4.0);
        ui.label(
            egui::RichText::new("Local-first.\nRead-only by default.")
                .size(13.0)
                .color(palette::DIM_TEXT),
        )
        .on_hover_text(concat!("EmuWiz v", env!("CARGO_PKG_VERSION")));
    }
    chosen
}

/// What a group draws: its pages, except the ones pinned (they are drawn
/// once, under PINNED).
fn group_entries(group: NavGroup, state: &NavState) -> Vec<&'static NavEntry> {
    ENTRIES
        .iter()
        .filter(|entry| entry.group == group && !state.is_pinned(entry.id))
        .collect()
}

fn nav_group(
    ui: &mut egui::Ui,
    group: NavGroup,
    entries: &[&'static NavEntry],
    selected: Option<&'static NavEntry>,
    rail: bool,
    state: &mut NavState,
    chosen: &mut Option<NavChoice>,
) {
    let collapsed = !rail && state.collapsed.contains(group.key());
    if rail {
        ui.add_space(4.0);
        ui.separator();
    } else {
        ui.add_space(8.0);
        let (rect, response) =
            ui.allocate_exact_size(egui::vec2(ui.available_width(), 30.0), egui::Sense::click());
        response.widget_info(|| {
            egui::WidgetInfo::labeled(
                egui::WidgetType::Button,
                ui.is_enabled(),
                format!(
                    "{} group, {}",
                    group.label(),
                    if collapsed { "collapsed" } else { "expanded" }
                ),
            )
        });
        let painter = ui.painter();
        let colour = if response.hovered() {
            palette::PRIMARY_TEXT
        } else {
            palette::DIM_TEXT
        };
        let c = egui::pos2(rect.left() + 10.0, rect.center().y);
        let chevron = if collapsed {
            vec![
                egui::pos2(c.x - 2.5, c.y - 4.5),
                egui::pos2(c.x + 2.5, c.y),
                egui::pos2(c.x - 2.5, c.y + 4.5),
            ]
        } else {
            vec![
                egui::pos2(c.x - 4.5, c.y - 2.5),
                egui::pos2(c.x, c.y + 2.5),
                egui::pos2(c.x + 4.5, c.y - 2.5),
            ]
        };
        painter.add(egui::Shape::line(
            chevron,
            egui::Stroke::new(1.8_f32, colour),
        ));
        painter.text(
            egui::pos2(rect.left() + 26.0, rect.center().y),
            egui::Align2::LEFT_CENTER,
            group.label().to_uppercase(),
            egui::FontId::proportional(GROUP_LABEL_SIZE),
            colour,
        );
        if response.clicked() {
            state.toggle_group(group);
        }
    }
    if collapsed {
        return;
    }
    for entry in entries {
        nav_row(ui, group, entry, selected, rail, state, chosen);
    }
}

fn nav_row(
    ui: &mut egui::Ui,
    group: NavGroup,
    entry: &'static NavEntry,
    selected: Option<&'static NavEntry>,
    rail: bool,
    state: &mut NavState,
    chosen: &mut Option<NavChoice>,
) {
    // A pinned entry appears twice; only the pinned copy lights up, so the
    // sidebar never shows two selected rows.
    let is_selected = selected.is_some_and(|s| s.id == entry.id)
        && (matches!(group, NavGroup::Pinned) || !state.is_pinned(entry.id));
    let target = (entry.target)();
    let enabled = !matches!(target, NavTarget::Pending(_));
    let (_, rect) = ui.allocate_space(egui::vec2(ui.available_width(), NAV_TARGET_HEIGHT));
    let star_width = if rail { 0.0 } else { STAR_WIDTH };
    let main = egui::Rect::from_min_max(rect.min, egui::pos2(rect.max.x - star_width, rect.max.y));
    let response = ui.interact(
        main,
        row_id(group, entry.id),
        if enabled {
            egui::Sense::click()
        } else {
            egui::Sense::hover()
        },
    );
    response.widget_info(|| {
        egui::WidgetInfo::selected(egui::WidgetType::Button, enabled, is_selected, entry.label)
    });
    let pinned = state.is_pinned(entry.id);
    let star = (!rail).then(|| {
        let star_rect = egui::Rect::from_min_max(egui::pos2(main.max.x, rect.min.y), rect.max);
        ui.interact(
            star_rect,
            row_id(group, entry.id).with("pin"),
            // Mouse and touch only: a focusable star next to every row would
            // catch Right (and Tab) from the row before the page content.
            egui::Sense::CLICK,
        )
    });
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        if is_selected {
            painter.add(
                crate::ui::page_kit::glow(crate::ui::theme::blue::VIOLET).as_shape(rect, 10.0),
            );
            crate::ui::neon::paint_pill(
                painter,
                rect,
                palette::PRIMARY_ACTION,
                egui::Color32::from_rgb(0x6f, 0x3f, 0xd8),
            );
        } else if response.hovered() || star.as_ref().is_some_and(|s| s.hovered()) {
            painter.rect_filled(rect, 10.0, palette::HOVER);
        }
        let colour = if !enabled {
            palette::DIM_TEXT
        } else if is_selected || response.hovered() {
            palette::PRIMARY_TEXT
        } else {
            palette::SECONDARY_TEXT
        };
        let full_width = painter
            .layout_no_wrap(
                entry.label.to_owned(),
                egui::FontId::proportional(NAV_LABEL_SIZE),
                colour,
            )
            .size()
            .x;
        let (icon_left, text_x, label_size) = nav_metrics(main.width(), full_width);
        let icon_x = if rail {
            rect.center().x
        } else {
            rect.left() + icon_left
        };
        let icon_rect = egui::Rect::from_center_size(
            egui::pos2(icon_x, rect.center().y),
            egui::vec2(ICON_SIDE, ICON_SIDE),
        );
        paint_icon(painter, entry.icon, icon_rect, colour);
        if !rail {
            painter.text(
                egui::pos2(rect.left() + text_x, rect.center().y),
                egui::Align2::LEFT_CENTER,
                entry.label,
                egui::FontId::proportional(label_size),
                colour,
            );
            if let Some(star) = &star
                && (pinned || response.hovered() || star.hovered())
            {
                let c = egui::pos2(rect.right() - 20.0, rect.center().y);
                paint_star(
                    painter,
                    c,
                    8.0,
                    if pinned {
                        palette::ACCENT
                    } else {
                        palette::DIM_TEXT
                    },
                    pinned,
                );
            }
        }
    }
    crate::ui::theme::paint_focus_ring(ui, &response, rect, 10.0);
    if let Some(star) = star {
        let star = star.on_hover_text(if pinned {
            "Unpin from the top of the sidebar"
        } else {
            "Pin to the top of the sidebar"
        });
        if star.clicked() {
            state.toggle_pin(entry.id);
        }
    }
    let response = match &target {
        NavTarget::Pending(reason) => response.on_hover_text(*reason),
        _ => response.on_hover_text(entry.purpose),
    };
    if response.clicked() {
        match target {
            NavTarget::Route(route) => *chosen = Some(NavChoice::Open(route)),
            NavTarget::Tools => *chosen = Some(NavChoice::OpenTools),
            NavTarget::CleanUp => *chosen = Some(NavChoice::OpenCleanUp),
            NavTarget::Pending(_) => {}
        }
    }
}

fn paint_star(painter: &egui::Painter, c: egui::Pos2, r: f32, colour: egui::Color32, fill: bool) {
    let points: Vec<egui::Pos2> = (0..10)
        .map(|i| {
            let angle = -std::f32::consts::FRAC_PI_2 + i as f32 * std::f32::consts::PI / 5.0;
            let radius = if i % 2 == 0 { r } else { r * 0.42 };
            egui::pos2(c.x + radius * angle.cos(), c.y + radius * angle.sin())
        })
        .collect();
    if fill {
        painter.add(egui::Shape::convex_polygon(
            points,
            colour,
            egui::Stroke::NONE,
        ));
    } else {
        painter.add(egui::Shape::closed_line(
            points,
            egui::Stroke::new(1.5_f32, colour),
        ));
    }
}

/// Simple monochrome vector icons on a 22-unit grid centred in `rect`.
pub(super) fn paint_icon(
    painter: &egui::Painter,
    icon: NavIcon,
    rect: egui::Rect,
    color: egui::Color32,
) {
    use egui::{Shape, pos2, vec2};
    let stroke = egui::Stroke::new(1.8_f32, color);
    let c = rect.center();
    let unit = rect.width() / 22.0;
    let at = |x: f32, y: f32| pos2(c.x + x * unit, c.y + y * unit);
    let boxed = |x: f32, y: f32, w: f32, h: f32, radius: f32| {
        painter.rect_stroke(
            egui::Rect::from_center_size(at(x, y), vec2(w, h) * unit),
            radius,
            stroke,
            egui::StrokeKind::Middle,
        );
    };
    match icon {
        NavIcon::Home => {
            painter.add(Shape::line(
                vec![at(-9.0, 0.0), at(0.0, -8.5), at(9.0, 0.0)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![at(-6.5, -1.5), at(-6.5, 8.0), at(6.5, 8.0), at(6.5, -1.5)],
                stroke,
            ));
        }
        NavIcon::Bell => {
            painter.add(Shape::line(
                vec![
                    at(-7.0, 5.0),
                    at(-5.0, 3.0),
                    at(-5.0, -2.0),
                    at(0.0, -7.0),
                    at(5.0, -2.0),
                    at(5.0, 3.0),
                    at(7.0, 5.0),
                    at(-7.0, 5.0),
                ],
                stroke,
            ));
            painter.circle_filled(at(0.0, 8.0), 1.6 * unit, color);
        }
        NavIcon::Clock => {
            painter.circle_stroke(c, 8.5 * unit, stroke);
            painter.line_segment([c, at(0.0, -5.0)], stroke);
            painter.line_segment([c, at(4.0, 2.0)], stroke);
        }
        NavIcon::Grid => {
            for (x, y) in [(-5.0, -5.0), (5.0, -5.0), (-5.0, 5.0), (5.0, 5.0)] {
                boxed(x, y, 7.0, 7.0, 2.0);
            }
        }
        NavIcon::Magnifier => {
            painter.circle_stroke(at(-2.0, -2.0), 6.0 * unit, stroke);
            painter.line_segment(
                [at(2.5, 2.5), at(8.5, 8.5)],
                egui::Stroke::new(2.4_f32, color),
            );
        }
        NavIcon::Tag => {
            painter.add(Shape::closed_line(
                vec![
                    at(-8.0, -2.0),
                    at(-2.0, -8.0),
                    at(8.0, -8.0),
                    at(8.0, 2.0),
                    at(2.0, 8.0),
                ],
                stroke,
            ));
            painter.circle_filled(at(3.5, -3.5), 1.5 * unit, color);
        }
        NavIcon::Pencil => {
            painter.add(Shape::closed_line(
                vec![
                    at(-7.0, 7.0),
                    at(-6.0, 2.5),
                    at(4.0, -7.5),
                    at(7.5, -4.0),
                    at(-2.5, 6.0),
                ],
                stroke,
            ));
            painter.line_segment([at(1.5, -5.0), at(5.0, -1.5)], stroke);
        }
        NavIcon::Folder => {
            painter.add(Shape::closed_line(
                vec![
                    at(-9.0, -6.5),
                    at(-3.0, -6.5),
                    at(-1.0, -4.0),
                    at(9.0, -4.0),
                    at(9.0, 7.0),
                    at(-9.0, 7.0),
                ],
                stroke,
            ));
        }
        NavIcon::Copies => {
            boxed(-2.5, -2.5, 11.0, 11.0, 2.0);
            boxed(2.5, 2.5, 11.0, 11.0, 2.0);
        }
        NavIcon::Stack => {
            for dy in [-5.5, 0.0, 5.5] {
                painter.line_segment(
                    [at(-8.0, dy), at(8.0, dy)],
                    egui::Stroke::new(2.4_f32, color),
                );
            }
        }
        NavIcon::Picture => {
            boxed(0.0, 0.0, 18.0, 14.0, 2.5);
            painter.add(Shape::line(
                vec![
                    at(-8.0, 5.0),
                    at(-3.0, -1.0),
                    at(1.0, 3.0),
                    at(4.0, 0.0),
                    at(8.0, 5.0),
                ],
                stroke,
            ));
            painter.circle_filled(at(4.0, -3.5), 1.6 * unit, color);
        }
        NavIcon::Controller => {
            boxed(0.0, 0.0, 20.0, 12.0, 5.0 * unit);
            painter.line_segment([at(-7.0, 0.0), at(-3.0, 0.0)], stroke);
            painter.line_segment([at(-5.0, -2.0), at(-5.0, 2.0)], stroke);
            painter.circle_filled(at(4.0, 1.5), 1.3 * unit, color);
            painter.circle_filled(at(6.5, -1.5), 1.3 * unit, color);
        }
        NavIcon::Sparkle => {
            for index in 0..8 {
                let angle = index as f32 * std::f32::consts::FRAC_PI_4;
                let (sin, cos) = angle.sin_cos();
                let (inner, outer) = if index % 2 == 0 {
                    (3.0, 9.5)
                } else {
                    (3.0, 6.0)
                };
                painter.line_segment(
                    [at(cos * inner, sin * inner), at(cos * outer, sin * outer)],
                    stroke,
                );
            }
        }
        NavIcon::Disk => {
            boxed(0.0, 0.0, 18.0, 18.0, 3.0);
            boxed(0.0, -4.5, 10.0, 6.0, 1.0);
            boxed(0.0, 5.0, 10.0, 5.0, 1.0);
        }
        NavIcon::Card => {
            boxed(0.0, 1.0, 14.0, 18.0, 2.5);
            for x in [-3.5, 0.0, 3.5] {
                painter.line_segment([at(x, -8.0), at(x, -5.0)], stroke);
            }
        }
        NavIcon::Puzzle => {
            boxed(0.0, 1.0, 16.0, 14.0, 2.0);
            painter.circle_stroke(at(0.0, -7.0), 2.6 * unit, stroke);
            painter.circle_stroke(at(8.5, 1.0), 2.6 * unit, stroke);
        }
        NavIcon::Palette => {
            painter.circle_stroke(c, 8.5 * unit, stroke);
            for (x, y) in [(-3.5, -3.0), (2.0, -4.5), (5.0, 0.5), (-4.5, 3.0)] {
                painter.circle_filled(at(x, y), 1.5 * unit, color);
            }
        }
        NavIcon::Book => {
            boxed(0.0, 0.0, 16.0, 18.0, 2.0);
            painter.line_segment([at(-4.0, -3.0), at(4.0, -3.0)], stroke);
            painter.line_segment([at(-4.0, 1.0), at(4.0, 1.0)], stroke);
        }
        NavIcon::Box => {
            boxed(0.0, 2.0, 17.0, 12.0, 2.0);
            painter.line_segment([at(-8.5, -4.0), at(8.5, -4.0)], stroke);
            painter.line_segment([at(-6.0, -8.0), at(6.0, -8.0)], stroke);
        }
        NavIcon::Swap => {
            painter.line_segment([at(-8.0, -3.5), at(8.0, -3.5)], stroke);
            painter.add(Shape::line(
                vec![at(4.0, -7.0), at(8.0, -3.5), at(4.0, 0.0)],
                stroke,
            ));
            painter.line_segment([at(8.0, 3.5), at(-8.0, 3.5)], stroke);
            painter.add(Shape::line(
                vec![at(-4.0, 0.0), at(-8.0, 3.5), at(-4.0, 7.0)],
                stroke,
            ));
        }
        NavIcon::Refresh => {
            // Nearly a full circle with an arrow head: "look again".
            let points: Vec<_> = (0..=22)
                .map(|step| {
                    let angle = (35.0_f32 + step as f32 * 13.0).to_radians();
                    at(6.5 * angle.cos(), -6.5 * angle.sin())
                })
                .collect();
            painter.add(Shape::line(points, stroke));
            let tip = {
                let angle = 35.0_f32.to_radians();
                (6.5 * angle.cos(), -6.5 * angle.sin())
            };
            painter.add(Shape::line(
                vec![
                    at(tip.0 - 1.0, tip.1 - 5.0),
                    at(tip.0, tip.1),
                    at(tip.0 + 5.0, tip.1 - 1.5),
                ],
                stroke,
            ));
        }
        NavIcon::Wrench => {
            painter.line_segment(
                [at(-7.5, 7.5), at(2.0, -2.0)],
                egui::Stroke::new(2.4_f32, color),
            );
            painter.circle_stroke(at(4.5, -4.5), 4.2 * unit, stroke);
        }
        NavIcon::Undo => {
            painter.add(Shape::line(
                vec![at(-3.0, -7.0), at(-8.0, -3.0), at(-3.0, 1.0)],
                stroke,
            ));
            painter.add(Shape::line(
                vec![
                    at(-7.5, -3.0),
                    at(3.0, -3.0),
                    at(8.0, 1.0),
                    at(3.0, 6.0),
                    at(-4.0, 6.0),
                ],
                stroke,
            ));
        }
        NavIcon::Gear => {
            painter.circle_stroke(c, 3.5 * unit, stroke);
            for index in 0..8 {
                let angle = index as f32 * std::f32::consts::FRAC_PI_4;
                let (sin, cos) = angle.sin_cos();
                painter.line_segment(
                    [at(cos * 6.5, sin * 6.5), at(cos * 9.0, sin * 9.0)],
                    egui::Stroke::new(2.6_f32, color),
                );
            }
            painter.circle_stroke(c, 6.5 * unit, stroke);
        }
        NavIcon::Tools => {
            for (x, y) in [(-5.0, -5.0), (5.0, -5.0), (-5.0, 5.0), (5.0, 5.0)] {
                painter.circle_filled(at(x, y), 3.0 * unit, color);
            }
        }
        NavIcon::Plus => {
            painter.line_segment(
                [at(-8.0, 0.0), at(8.0, 0.0)],
                egui::Stroke::new(2.4_f32, color),
            );
            painter.line_segment(
                [at(0.0, -8.0), at(0.0, 8.0)],
                egui::Stroke::new(2.4_f32, color),
            );
        }
    }
}

/// Identifies the sidebar list's scroll area (a type, not a text key, so it can never collide
/// with another area's id).
struct NavScroll;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_every_group_has_entries() {
        let mut seen = BTreeSet::new();
        for entry in ENTRIES {
            assert!(seen.insert(entry.id), "duplicate id {}", entry.id);
        }
        for group in GROUPS {
            assert!(ENTRIES.iter().any(|entry| entry.group == group));
        }
    }

    /// A pinned page is drawn once, under PINNED; unpinning puts it back in
    /// its own group (owner: the double entry counted as duplicated function).
    #[test]
    fn a_pinned_page_is_shown_once_and_comes_back_when_unpinned() {
        let mut state = NavState::default();
        let page = &ENTRIES[0];
        let shown = |state: &NavState| {
            let in_groups = GROUPS
                .iter()
                .flat_map(|group| group_entries(*group, state))
                .filter(|entry| entry.id == page.id)
                .count();
            in_groups
                + state
                    .pinned_entries()
                    .iter()
                    .filter(|e| e.id == page.id)
                    .count()
        };
        assert_eq!(shown(&state), 1, "unpinned: in its group only");
        state.toggle_pin(page.id);
        assert_eq!(shown(&state), 1, "pinned: under PINNED only");
        assert!(
            !group_entries(page.group, &state)
                .iter()
                .any(|e| e.id == page.id)
        );
        state.toggle_pin(page.id);
        assert_eq!(shown(&state), 1, "unpinned again: back in its group");
    }

    #[test]
    fn pinning_keeps_order_and_ignores_unknown_ids() {
        let mut state = NavState::default();
        state.toggle_pin("settings");
        state.toggle_pin("rename-games");
        state.toggle_pin("not-an-entry");
        assert_eq!(state.pinned, ["settings", "rename-games"]);
        state.toggle_pin("settings");
        assert_eq!(state.pinned, ["rename-games"]);
        assert_eq!(state.pinned_entries()[0].label, "Rename Games");
    }

    #[test]
    fn a_page_highlights_its_own_entry() {
        assert_eq!(entry_for(&Route::BrowsePlay).unwrap().id, "game-library");
        assert_eq!(entry_for(&Route::RenameGames).unwrap().id, "rename-games");
        assert_eq!(entry_for(&Route::Home).unwrap().id, "home");
    }

    #[test]
    fn organise_library_opens_the_organise_page_and_the_hub_stays_reachable() {
        let entry = entry("organise-library").unwrap();
        assert_eq!(entry.route(), Some(Route::Tool(ToolPage::FolderCheck)));
        assert_eq!(
            entry_for(&Route::Tool(ToolPage::FolderCheck)).unwrap().id,
            "organise-library"
        );
        // The old Manage Library hub is no longer a sidebar entry, but its
        // route still exists and the Organise page links to it.
        assert!(
            ENTRIES
                .iter()
                .all(|e| e.route() != Some(Route::Section(Section::OrganisationFamily)))
        );
    }

    #[test]
    fn emulator_setup_highlights_emulators_not_graphics() {
        let entry = entry_for(&Route::Section(Section::Emulators)).expect("entry");
        assert_eq!(entry.id, "emulators");
        let saves = super::super::routes::sidebar_name(&Route::Section(Section::Saves));
        assert_eq!(saves, Some("Save Centre"));
    }

    #[test]
    fn eight_destinations_carry_their_sidebar_name_as_title_and_breadcrumb() {
        for (id, name) in [
            ("duplicates", "Duplicates"),
            ("dat-catalogues", "DAT Catalogues"),
            ("sources-providers", "Sources & Providers"),
            ("storage", "Storage"),
            ("import-export", "Import & Export"),
            ("repair", "Repair & Recovery"),
            ("history", "History & Undo"),
            ("save-centre", "Save Centre"),
            ("memory-cards", "Memory Cards"),
            ("cheats", "Cheats Centre"),
        ] {
            let route = entry(id).unwrap().route().unwrap();
            assert_eq!(super::super::routes::sidebar_name(&route), Some(name));
            assert_eq!(
                super::super::routes::breadcrumb_labels(&route, None),
                vec![name.to_string()]
            );
        }
    }
}
