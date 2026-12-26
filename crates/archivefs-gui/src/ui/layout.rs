use eframe::egui;

use super::theme;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ContentWidth {
    Normal,
    Wide,
}

impl ContentWidth {
    fn maximum(self) -> f32 {
        match self {
            Self::Normal => theme::CONTENT_MAX_WIDTH,
            Self::Wide => theme::WIDE_CONTENT_MAX_WIDTH,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ResponsiveClass {
    Compact,
    Standard,
    Spacious,
}

pub(crate) fn responsive_class(available_width: f32) -> ResponsiveClass {
    if available_width < 760.0 {
        ResponsiveClass::Compact
    } else if available_width < 1240.0 {
        ResponsiveClass::Standard
    } else {
        ResponsiveClass::Spacious
    }
}

pub(crate) fn page<R>(
    ui: &mut egui::Ui,
    width: ContentWidth,
    scrollable: bool,
    scroll_id: impl std::hash::Hash,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    if scrollable {
        let viewport_height = ui.available_height();
        return egui::ScrollArea::vertical()
            .id_salt(("main_page_scroll", scroll_id))
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::VisibleWhenNeeded)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                let keyboard_scroll = !ui.ctx().wants_keyboard_input();
                let (page_up, page_down, home, end) = ui.input(|input| {
                    (
                        input.key_pressed(egui::Key::PageUp),
                        input.key_pressed(egui::Key::PageDown),
                        input.key_pressed(egui::Key::Home),
                        input.key_pressed(egui::Key::End),
                    )
                });
                if keyboard_scroll {
                    let page = ui.clip_rect().height().max(1.0) * 0.9;
                    if page_up {
                        ui.scroll_with_delta(egui::vec2(0.0, page));
                    }
                    if page_down {
                        ui.scroll_with_delta(egui::vec2(0.0, -page));
                    }
                }
                let top = ui.allocate_response(egui::Vec2::ZERO, egui::Sense::hover());
                if keyboard_scroll && home {
                    top.scroll_to_me(Some(egui::Align::TOP));
                }
                let result = page_contents(ui, width, Some(viewport_height), add_contents);
                if keyboard_scroll && end {
                    ui.scroll_to_cursor(Some(egui::Align::BOTTOM));
                }
                result
            })
            .inner;
    }
    page_contents(ui, width, None, add_contents)
}

/// The least height a list nested in a page keeps when the page leaves it no
/// room (see [`list_box_height`]).
pub(crate) const NESTED_SCROLL_FLOOR: f32 = 200.0;

/// The one rule for a scroll box inside a page. A page scrolls, and egui
/// limits what is drawn in it to the first screen, so a box lower down would
/// shrink to 64 points: one clipped line in a large empty page.
pub(crate) trait NestedScroll: Sized {
    /// At most `height` tall wherever it sits on the page, and shrunk to its
    /// rows when they are fewer (leave `auto_shrink` for height on).
    fn boxed(self, height: f32) -> Self;
    /// With no height of its own: never smaller than [`NESTED_SCROLL_FLOOR`].
    fn floored(self) -> Self;
}

impl NestedScroll for egui::ScrollArea {
    fn boxed(self, height: f32) -> Self {
        self.max_height(height).min_scrolled_height(height)
    }

    fn floored(self) -> Self {
        self.min_scrolled_height(NESTED_SCROLL_FLOOR)
    }
}

/// How tall a list box inside a page may be. A page scrolls, so the room left
/// below the point where the box starts says nothing about what the box needs:
/// further down the page it reads (nearly) nothing, and a box sized from it
/// shrinks to a few lines surrounded by empty page. Only a box that really
/// starts in the first screen is sized from the room; below that it takes the
/// middle of its range, so that it always shows a usable number of rows.
pub(crate) fn list_box_height(ui: &egui::Ui, share: f32, minimum: f32, maximum: f32) -> f32 {
    let room = ui.available_height();
    if room < minimum * 2.0 {
        (minimum + maximum) * 0.5
    } else {
        (room * share).clamp(minimum, maximum)
    }
}

fn page_contents<R>(
    ui: &mut egui::Ui,
    width: ContentWidth,
    viewport_height: Option<f32>,
    add_contents: impl FnOnce(&mut egui::Ui) -> R,
) -> R {
    let available = ui.available_width();
    let page_gutter = match responsive_class(available) {
        ResponsiveClass::Compact => 10.0,
        ResponsiveClass::Standard => theme::PAGE_GUTTER,
        ResponsiveClass::Spacious => 32.0,
    };
    let width = (available - page_gutter * 2.0)
        .max(320.0)
        .min(width.maximum());
    let gutter = ((available - width) * 0.5).max(0.0);
    let minimum_height = viewport_height.unwrap_or_else(|| ui.available_height());
    ui.horizontal_top(|ui| {
        ui.add_space(gutter);
        ui.allocate_ui_with_layout(
            egui::vec2(width, minimum_height),
            egui::Layout::top_down(egui::Align::Min),
            add_contents,
        )
        .inner
    })
    .inner
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads every non-test source file once: the rule for a nested vertical
    /// scroll area is kept by this test, so the next page cannot bring the
    /// fault back. A page-level scroller is named here, with why.
    #[test]
    fn every_nested_vertical_scroll_area_keeps_a_floor_and_shrinks_to_its_rows() {
        // (file, text in the chain, why it is exempt)
        const PAGE_LEVEL: &[(&str, &str)] = &[
            ("gui_v2/pages.rs", "id_salt(salt)"),
            ("gui_v2/pages.rs", "v2_page_notices"),
            ("gui_v2/pages.rs", "v2_library_repair_elsewhere"),
            ("gui_v2/r2_rename/view.rs", "r2-history-scroll"),
            ("gui_v2/tool_pages/arcade_shelf.rs", "v2_arcade_shelf_rows"),
            ("library_view.rs", "archive_status_vertical"),
        ];
        fn walk(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    walk(&path, found);
                } else if path.extension().is_some_and(|e| e == "rs") {
                    found.push(path);
                }
            }
        }
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut files = Vec::new();
        walk(&root, &mut files);
        let mut broken = Vec::new();
        for path in files {
            let relative = path
                .strip_prefix(&root)
                .unwrap()
                .to_string_lossy()
                .replace('\\', "/");
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            if relative.contains("tests") || name.contains("test") {
                continue;
            }
            if [
                "gui_v2/simple_shell.rs",
                "ui/layout.rs",
                "gui_v2/nav_groups.rs",
            ]
            .contains(&relative.as_str())
            {
                continue;
            }
            let text = std::fs::read_to_string(&path).unwrap();
            let end = text.find("#[cfg(test)]").unwrap_or(text.len());
            let text = &text[..end];
            let mut from = 0;
            while let Some(at) = text[from..].find("ScrollArea::vertical()") {
                let start = from + at + "ScrollArea::vertical()".len();
                from = start;
                let rest = &text[start..text.len().min(start + 600)];
                let Some(show) = rest.find(".show") else {
                    continue;
                };
                let chain = &rest[..show];
                if PAGE_LEVEL
                    .iter()
                    .any(|(file, mark)| *file == relative && chain.contains(mark))
                {
                    continue;
                }
                let line = text[..start].matches('\n').count() + 1;
                let floor = chain.contains("min_scrolled_height")
                    || chain.contains(".boxed(")
                    || chain.contains(".floored(");
                let literal_height = chain.contains(".boxed(")
                    || chain.match_indices("max_height(").any(|(i, _)| {
                        chain[i + "max_height(".len()..].starts_with(|c: char| c.is_ascii_digit())
                    });
                let fills = chain.contains("auto_shrink([false, false])")
                    || chain.contains("auto_shrink([true, false])");
                if !floor {
                    broken.push(format!("{relative}:{line}: no floor"));
                } else if fills && literal_height {
                    broken.push(format!(
                        "{relative}:{line}: a fixed-height list that does not shrink to its rows"
                    ));
                }
            }
        }
        assert!(broken.is_empty(), "nested scroll areas: {broken:#?}");
    }

    #[test]
    fn a_list_box_far_down_a_page_is_not_sized_from_the_room_left() {
        let context = egui::Context::default();
        let mut heights = Vec::new();
        let _ = context.run(egui::RawInput::default(), |context| {
            egui::CentralPanel::default().show(context, |ui| {
                heights.push(list_box_height(ui, 0.6, 60.0, 360.0));
                ui.add_space(ui.available_height() + 500.0);
                heights.push(list_box_height(ui, 0.6, 60.0, 360.0));
            });
        });
        assert!(heights[0] >= 60.0 && heights[0] <= 360.0);
        assert_eq!(
            heights[1], 210.0,
            "below the first screen: the middle of the range, never the minimum"
        );
    }

    #[test]
    fn responsive_classes_cover_laptop_and_large_desktop_widths() {
        assert_eq!(responsive_class(640.0), ResponsiveClass::Compact);
        assert_eq!(responsive_class(900.0), ResponsiveClass::Standard);
        assert_eq!(responsive_class(1600.0), ResponsiveClass::Spacious);
    }
}
