//! Blue usability repairs from the October 20 hands-on smoke (D3-D7),
//! rendered through the real `App::show`. Presentation and navigation only:
//! nothing here may start work, change files or launch an emulator.
use super::*;
use crate::gui_v2::simple_shell::simple_breadcrumb_labels;

const DESKTOP: [f32; 2] = [1440.0, 900.0];

fn blue_app(context: &egui::Context, games: Vec<PersistedArchive>) -> App {
    let mut app = fixture(context);
    app.simple.enabled = true;
    app.library = Arc::new(Library::new(games));
    app.loaded = true;
    app
}

fn shown(context: &egui::Context, app: &mut App, size: [f32; 2]) -> Vec<String> {
    frame(context, app, size);
    text(&frame(context, app, size))
}

fn input(
    context: &egui::Context,
    app: &mut App,
    size: [f32; 2],
    events: Vec<egui::Event>,
) -> egui::FullOutput {
    context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(size[0], size[1]),
            )),
            events,
            ..Default::default()
        },
        |context| app.show(context),
    )
}

fn key(key: egui::Key) -> egui::Event {
    egui::Event::Key {
        key,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: egui::Modifiers::NONE,
    }
}

fn click(context: &egui::Context, app: &mut App, size: [f32; 2], point: egui::Pos2) {
    for pressed in [true, false] {
        input(
            context,
            app,
            size,
            vec![
                egui::Event::PointerMoved(point),
                egui::Event::PointerButton {
                    pos: point,
                    button: egui::PointerButton::Primary,
                    pressed,
                    modifiers: egui::Modifiers::NONE,
                },
            ],
        );
    }
    frame(context, app, size);
}

/// On a slow computer one picture can hold a movement and the press after it.
/// The page must not go by that movement, but by what is dragged later.
#[test]
fn a_press_does_not_move_the_page_by_the_movement_before_it() {
    let context = egui::Context::default();
    let top = std::cell::Cell::new(0.0);
    let draw = |events: Vec<egui::Event>| {
        let raw = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(400.0, 300.0),
            )),
            events,
            ..Default::default()
        };
        let _ = context.run(raw, |context| {
            egui::CentralPanel::default().show(context, |ui| {
                crate::gui_v2::simple_shell::show_page_scroll(ui, Section::Setup, false, |ui| {
                    top.set(ui.max_rect().top());
                    ui.allocate_space(egui::vec2(300.0, 3000.0));
                });
            });
        });
        top.get()
    };
    let to = |y: f32| egui::Event::PointerMoved(egui::pos2(100.0, y));
    for _ in 0..3 {
        draw(Vec::new());
    }
    draw(vec![to(250.0)]);
    let press = egui::Event::PointerButton {
        pos: egui::pos2(100.0, 150.0),
        button: egui::PointerButton::Primary,
        pressed: true,
        modifiers: egui::Modifiers::NONE,
    };
    let at = draw(Vec::new());
    draw(vec![to(150.0), press]);
    assert_eq!(draw(Vec::new()), at, "only pressed, not dragged");
    draw(vec![to(100.0)]);
    assert!(
        (draw(Vec::new()) - (at - 50.0)).abs() < 1.0,
        "dragged by 50"
    );
}

fn top_of(output: &egui::FullOutput, label: &str) -> Option<f32> {
    text_bounds(output, label).first().map(|rect| rect.min.y)
}

// ------------------------------------------------------------- D7 trail

#[test]
fn simple_breadcrumbs_start_with_the_highlighted_sidebar_row() {
    let crumbs = |route: &Route, title: Option<&str>| simple_breadcrumb_labels(route, title);
    assert_eq!(
        crumbs(&Route::Section(Section::Setup), None),
        ["Setup", "Setup & Doctor"]
    );
    assert_eq!(
        crumbs(
            &Route::Task {
                section: Section::Launch,
                game: 7
            },
            Some("Pac-Man")
        ),
        ["Library", "Launch", "Pac-Man"]
    );
    assert_eq!(
        crumbs(&Route::ReviewIdentity(7), Some("Pac-Man")),
        ["Library", "Pac-Man", "Review identity"]
    );
    // A page whose own name is not a family parent keeps its trail.
    assert_eq!(
        crumbs(&Route::BrowsePlayGame(7), Some("Pac-Man")),
        ["Game Library", "Pac-Man"]
    );
    // Every simple trail starts with the row the sidebar highlights.
    for route in [
        Route::Section(Section::Setup),
        Route::Section(Section::Romm),
        Route::Section(Section::Dat),
        Route::Section(Section::History),
        Route::Section(Section::Converter),
        Route::Section(Section::Emulators),
        Route::Game(7),
        Route::MameWorkflow,
    ] {
        let labels = crumbs(&route, Some("Pac-Man"));
        // The six destinations the redesigned sidebar names carry that name;
        // every other page starts with the row the rail highlights.
        let destination = crate::gui_v2::routes::sidebar_name(&route).unwrap_or_else(|| {
            crate::gui_v2::simple_shell::destination_for(&route)
                .expect("highlighted row")
                .label()
        });
        assert_eq!(labels[0], destination, "{route:?}: {labels:?}");
    }
    // The Classic trail is unchanged.
    assert_eq!(
        crate::gui_v2::routes::breadcrumb_labels(&Route::Section(Section::Setup), None)[0],
        "Advanced / Diagnostics"
    );
}

#[test]
fn the_setup_page_trail_reads_setup_in_the_blue_view() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, Vec::new());
    app.router.go(Route::Section(Section::Setup));
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(!strings.iter().any(|s| s == "Advanced / Diagnostics"));
    assert!(strings.iter().any(|s| s == "Setup & Doctor"));
}

// ------------------------------------------------------- D7 Home tiles

#[test]
fn home_tiles_show_every_explanation_whole_at_small_window_sizes() {
    // Widths of small windows; tall enough that both rows of the roomy tiles
    // are inside the viewport (a tile below the fold is not painted at all).
    for size in [[1440.0, 1800.0], [1280.0, 1700.0]] {
        let context = egui::Context::default();
        let mut app = blue_app(&context, Vec::new());
        app.router.current = Route::Home;
        frame(&context, &mut app, size);
        let output = frame(&context, &mut app, size);
        for tile in &crate::gui_v2::home_blue::HOME_TILES {
            let galley = output
                .shapes
                .iter()
                .find_map(|shape| match &shape.shape {
                    egui::Shape::Text(text) if text.galley.text() == tile.explanation => {
                        Some((text.pos, text.galley.clone()))
                    }
                    _ => None,
                })
                .unwrap_or_else(|| panic!("{size:?}: {} not shown whole", tile.title));
            assert!(!galley.1.elided, "{size:?}: {} elided", tile.title);
            // Painted inside the window, not cut off by the tile's clip.
            assert!(galley.0.y + galley.1.size().y < size[1] * 2.0);
        }
    }
}

// ------------------------------------------------------------ D4 MAME

#[test]
fn a_restored_mame_route_never_paints_the_generic_organise_hub() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, Vec::new());
    // Restored from preferences: `go` never ran, the view is the default.
    app.router.current = Route::MameWorkflow;
    app.organisation.view = crate::gui_v2::organisation::OrganisationView::Landing;
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(
        strings.iter().any(|s| s == "Fix my MAME library"),
        "{strings:?}"
    );
    assert!(
        !strings
            .iter()
            .any(|s| s == "Choose what you want to organise")
    );
    assert!(!strings.iter().any(|s| s == "Preview Playing Library"));
    // Back reads MAME and leads to the MAME hub, not Organise.
    assert!(strings.iter().any(|s| s == "‹ MAME"));
    assert!(!strings.iter().any(|s| s == "‹ Organisation"));
    let output = frame(&context, &mut app, DESKTOP);
    let back = text_bounds(&output, "‹ MAME")[0].center();
    click(&context, &mut app, DESKTOP, back);
    assert_eq!(app.router.current, Route::Section(Section::Mame));
}

#[test]
fn the_organise_hub_keeps_its_organisation_back_label() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, Vec::new());
    app.router.current = Route::Section(Section::Build);
    app.organisation.view = crate::gui_v2::organisation::OrganisationView::MameNormalizer;
    let strings = shown(&context, &mut app, DESKTOP);
    assert!(strings.iter().any(|s| s == "‹ Organisation"));
    assert!(!strings.iter().any(|s| s == "‹ MAME"));
}

// ------------------------------------------------------- D5 PageDown

/// The heading of the catalogues on their page.
const DAT_PAGE_INTRO: &str = "Your catalogues";

/// A long page outside Check (DATs & Verification, the smoke's D5 page) pages
/// with PageDown and PageUp, even while a button has keyboard focus.
#[test]
fn page_down_and_page_up_scroll_ordinary_pages() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, Vec::new());
    app.router.current = Route::Section(Section::Dat);
    let size = [1024.0, 600.0];
    frame(&context, &mut app, size);
    let start = frame(&context, &mut app, size);
    let before = top_of(&start, DAT_PAGE_INTRO).expect("DAT page content");
    // Text outside the window is not painted, so what is only there after the
    // key was below the fold.
    let at_first = text(&start);
    input(&context, &mut app, size, vec![key(egui::Key::PageDown)]);
    let paged = frame(&context, &mut app, size);
    assert_ne!(
        top_of(&paged, DAT_PAGE_INTRO),
        Some(before),
        "PageDown scrolled"
    );
    let revealed = text(&paged)
        .into_iter()
        .find(|one| !at_first.contains(one))
        .expect("PageDown revealed content below the fold");
    for _ in 0..3 {
        input(&context, &mut app, size, vec![key(egui::Key::PageUp)]);
    }
    let back = frame(&context, &mut app, size);
    assert_eq!(
        top_of(&back, DAT_PAGE_INTRO),
        Some(before),
        "PageUp returned"
    );
    assert_eq!(top_of(&back, &revealed), None);
    // Button focus (keyboard users) must not disable paging.
    input(&context, &mut app, size, vec![key(egui::Key::Tab)]);
    assert!(!context.text_edit_focused());
    input(&context, &mut app, size, vec![key(egui::Key::PageDown)]);
    let focused_paged = frame(&context, &mut app, size);
    assert_ne!(top_of(&focused_paged, DAT_PAGE_INTRO), Some(before));
    assert!(top_of(&focused_paged, &revealed).is_some());
}

/// The technical parts of the catalogue page are behind the entry at its end,
/// each under a name of its own.
#[test]
fn the_technical_parts_of_the_catalogue_page_are_behind_one_entry_with_names() {
    const PARTS: [&str; 3] = [
        "Which catalogue each system should have",
        "Game lists from your MAME and ScummVM programs",
        "What you have and what is missing, by system",
    ];
    let context = egui::Context::default();
    let mut app = blue_app(&context, Vec::new());
    app.router.current = Route::Section(Section::Dat);
    let size = [1280.0, 16000.0];
    frame(&context, &mut app, size);
    let closed = frame(&context, &mut app, size);
    for part in PARTS {
        assert!(text_bounds(&closed, part).is_empty(), "{part}");
    }
    // Single catalogues further up have their own.
    let entry = text_bounds(&closed, "Technical details")
        .into_iter()
        .max_by(|a, b| a.top().total_cmp(&b.top()))
        .expect("the entry");
    click(&context, &mut app, size, entry.center());
    for _ in 0..30 {
        frame(&context, &mut app, size);
    }
    let open = frame(&context, &mut app, size);
    for part in PARTS {
        assert_eq!(text_bounds(&open, part).len(), 1, "{part}");
    }
}

/// A focused text field keeps PageUp/PageDown for itself.
#[test]
fn page_keys_are_left_to_a_focused_text_field() {
    let context = egui::Context::default();
    let mut app = blue_app(&context, Vec::new());
    app.router.current = Route::Section(Section::Dat);
    let size = [1024.0, 600.0];
    frame(&context, &mut app, size);
    let start = frame(&context, &mut app, size);
    let before = top_of(&start, DAT_PAGE_INTRO).expect("DAT page content");
    let search = text_bounds(&start, "Search your games or systems…")[0].center();
    click(&context, &mut app, size, search);
    assert!(context.text_edit_focused(), "the header search is focused");
    input(&context, &mut app, size, vec![key(egui::Key::PageDown)]);
    let after = frame(&context, &mut app, size);
    assert_eq!(
        top_of(&after, DAT_PAGE_INTRO),
        Some(before),
        "the page did not scroll"
    );
}

const DAT_WINDOW: [f32; 2] = [1280.0, 720.0];

/// Sixty catalogues in a page whose Details are closed, as a person finds it
/// (page tests start with them open). Number 40 has the wrong system, number
/// 50 has none and is for a system whose games wait.
fn long_dat_page(context: &egui::Context) -> (tempfile::TempDir, App) {
    let lists: Vec<_> = (0..60)
        .map(|number| match number {
            40 => ("Nintendo - Virtual Boy", "platform = \"Sega Pico\""),
            50 => ("Nintendo - Game Boy (Private)", ""),
            _ => ("Nintendo - Virtual Boy", "platform = \"Virtual Boy\""),
        })
        .collect();
    dat_page(context, &lists, &["Game Boy"])
}

/// A page with one read catalogue for each header name and setting, closed
/// Details, and games of `waiting` systems without a catalogue.
fn dat_page(
    context: &egui::Context,
    lists: &[(&str, &str)],
    waiting: &[&str],
) -> (tempfile::TempDir, App) {
    use std::fmt::Write as _;
    let folder = tempfile::tempdir().unwrap();
    let mut registry = String::new();
    for (number, (header, setting)) in lists.iter().enumerate() {
        let file = folder.path().join(format!("{number}.dat"));
        std::fs::write(
            &file,
            format!(
                "<datafile><header><name>{header}</name></header><game name=\"A\">\
                 <rom name=\"a.bin\" size=\"4\" crc=\"00000001\"/></game></datafile>"
            ),
        )
        .unwrap();
        let enabled = !setting.contains("enabled");
        let setting = if enabled { setting } else { "" };
        write!(
            registry,
            "[[sources]]\nid = \"{number}\"\ndisplay_name = \"Catalogue {number}\"\n\
             path = \"{}\"\nkind = \"file\"\nenabled = {enabled}\npriority = 100\n{setting}\n\n",
            file.display()
        )
        .unwrap();
    }
    let path = folder.path().join("dat_sources.toml");
    std::fs::write(&path, registry).unwrap();
    // What a catalogue is for is known once it has been read.
    let read = archivefs_core::dat::sources::auto_validate::check_catalogues(
        &path,
        archivefs_core::dat::limits::DatLimits::default(),
        &std::sync::atomic::AtomicBool::new(false),
        &mut |_, _, _| {},
    )
    .unwrap();
    assert_eq!(read.failed.len(), 0);
    let mut app = blue_app(context, Vec::new());
    app.router.current = Route::Section(Section::Dat);
    frame(context, &mut app, DAT_WINDOW);
    app.auto_identify
        .games_wait_for_a_catalogue_for_test(waiting);
    app.native_workflows
        .as_mut()
        .unwrap()
        .app
        .load_dat_sources_page(path);
    press(context, &mut app, "Details");
    for _ in 0..30 {
        input(context, &mut app, DAT_WINDOW, vec![key(egui::Key::PageUp)]);
    }
    (folder, app)
}

/// Where `label` is, when all of it can be seen.
fn seen(output: &egui::FullOutput, label: &str) -> Option<egui::Rect> {
    output
        .shapes
        .iter()
        .find_map(|clipped| match &clipped.shape {
            egui::Shape::Text(text) if text.galley.text() == label => {
                let bounds = egui::Rect::from_min_size(text.pos, text.galley.size());
                clipped.clip_rect.contains_rect(bounds).then_some(bounds)
            }
            _ => None,
        })
}

/// Goes down the page from its top until `label` is in view, and clicks it.
fn press(context: &egui::Context, app: &mut App, label: &str) {
    let bounds = bring_into_view(context, app, label);
    click(context, app, DAT_WINDOW, bounds.center());
}

/// Goes down the page, as a person does, until `label` rests in view.
fn bring_into_view(context: &egui::Context, app: &mut App, label: &str) -> egui::Rect {
    if seen(&frame(context, app, DAT_WINDOW), label).is_none() {
        for _ in 0..30 {
            input(context, app, DAT_WINDOW, vec![key(egui::Key::PageUp)]);
        }
    }
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let output = frame(context, app, DAT_WINDOW);
        if let Some(bounds) = seen(&output, label) {
            // Where it comes to rest: a page that still rolls moves it away
            // from under the pointer.
            let next = frame(context, app, DAT_WINDOW);
            if seen(&next, label) == Some(bounds) {
                return bounds;
            }
            assert!(std::time::Instant::now() < deadline, "{label} never rests");
            continue;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no {label}: {:#?}",
            text(&output)
        );
        input(context, app, DAT_WINDOW, vec![key(egui::Key::PageDown)]);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn settled(context: &egui::Context, app: &mut App) -> egui::FullOutput {
    for _ in 0..90 {
        frame(context, app, DAT_WINDOW);
    }
    frame(context, app, DAT_WINDOW)
}

/// High enough for the whole page, wherever it was scrolled to: for what the
/// page says, not for what is in view.
const WHOLE_PAGE: [f32; 2] = [1280.0, 24000.0];

fn whole_page(context: &egui::Context, app: &mut App) -> egui::FullOutput {
    for _ in 0..90 {
        frame(context, app, WHOLE_PAGE);
    }
    frame(context, app, WHOLE_PAGE)
}

/// Draws until a worker has brought about what `done` looks for.
fn draw_until(context: &egui::Context, app: &mut App, what: &str, done: impl Fn(&App) -> bool) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !done(app) {
        assert!(std::time::Instant::now() < deadline, "never: {what}");
        frame(context, app, DAT_WINDOW);
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

fn still_jumps(app: &mut App) -> bool {
    *app.native_workflows.as_mut().unwrap().jump_to_catalogues()
}

/// While Details slides open there is no page to go down yet.
#[test]
fn a_catalogue_opened_from_the_status_is_in_view_when_details_was_closed() {
    let context = egui::Context::default();
    let (_folder, mut app) = long_dat_page(&context);
    press(&context, &mut app, "Show and repair them");
    press(&context, &mut app, "Open it");
    let output = settled(&context, &mut app);
    assert!(
        seen(&output, "Catalogue 40 · DAT file").is_some(),
        "in view: {:#?}",
        text(&output)
    );
    assert!(!still_jumps(&mut app));
}

#[test]
fn choose_the_system_goes_to_the_list_when_details_was_closed() {
    let context = egui::Context::default();
    let (_folder, mut app) = long_dat_page(&context);
    press(&context, &mut app, "Review these lists");
    let output = settled(&context, &mut app);
    assert!(
        seen(&output, "Catalogue 50 · DAT file · no system set yet").is_some(),
        "in view: {:#?}",
        text(&output)
    );
    assert!(!still_jumps(&mut app));
}

/// The list is short when one button stands for all, and still slides open
/// when the page goes to it: the button is in view without scrolling.
#[test]
fn the_button_for_all_is_in_view_after_the_jump() {
    let context = egui::Context::default();
    let lists = [("Nintendo - Game Boy (Private)", ""); 60];
    let (_folder, mut app) = dat_page(&context, &lists, &["Game Boy"]);
    press(&context, &mut app, "Review these lists");
    let output = settled(&context, &mut app);
    let all = seen(&output, "Set the system for all 60").expect("in view");
    assert!(all.max.y < DAT_WINDOW[1], "{all:?}");
    let page = text(&whole_page(&context, &mut app));
    let rows = page.iter().filter(|one| one.ends_with("no system set yet"));
    assert_eq!(rows.count(), 0, "folded: {page:#?}");
}

/// From the top of the page, without scrolling: one press uses them all, says
/// so there, and takes them back there.
#[test]
fn all_that_wait_for_a_system_are_used_from_the_top_of_the_page() {
    let context = egui::Context::default();
    let lists = [("Nintendo - Game Boy (Private)", ""); 60];
    let (_folder, mut app) = dat_page(&context, &lists, &["Game Boy"]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let click_at_the_top = |app: &mut App, label: &str| {
        // It counts on a worker.
        while seen(&frame(&context, app, DAT_WINDOW), label).is_none() {
            assert!(std::time::Instant::now() < deadline, "no {label}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let output = settled(&context, app);
        assert!(seen(&output, "DAT Catalogues").is_some(), "not scrolled");
        let button = seen(&output, label).expect("stays in view");
        click(&context, app, DAT_WINDOW, button.center());
        settled(&context, app)
    };
    let said = |output: &egui::FullOutput, words: &str| {
        let page = text(output);
        page.iter().filter(|one| one.contains(words)).count()
    };
    while seen(&frame(&context, &mut app, DAT_WINDOW), "Use all 60").is_none() {
        assert!(std::time::Instant::now() < deadline, "no button");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // What the press does is said beside it, not only when pointed at.
    let output = settled(&context, &mut app);
    let does = "No game is moved, renamed or changed, and Undo takes it back.";
    assert_eq!(said(&output, does), 1, "{:#?}", text(&output));
    let output = click_at_the_top(&mut app, "Use all 60");
    let used = "60 catalogues are now used for the system named in them.";
    assert_eq!(said(&output, used), 1, "{:#?}", text(&output));
    let page = whole_page(&context, &mut app);
    assert_eq!(said(&page, used), 1, "said once: {:#?}", text(&page));
    let output = click_at_the_top(&mut app, "Undo");
    let back = "60 catalogues are without a system again.";
    assert_eq!(said(&output, back), 1, "{:#?}", text(&output));
    assert_eq!(said(&output, used), 0);
}

/// Until the count that fits the catalogues is there, no old number is shown
/// and none can be pressed.
#[test]
fn an_old_number_of_catalogues_is_neither_shown_nor_pressed() {
    let context = egui::Context::default();
    let lists = [("Nintendo - Game Boy (Private)", ""); 3];
    let (_folder, mut app) = dat_page(&context, &lists, &["Game Boy"]);
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while seen(&frame(&context, &mut app, DAT_WINDOW), "Use all 3").is_none() {
        assert!(std::time::Instant::now() < deadline, "no button");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    // Other catalogues: already in the next picture.
    app.auto_identify.count_is_old_for_test(true);
    let output = frame(&context, &mut app, DAT_WINDOW);
    let page = text(&output);
    let mut old = page.iter();
    let old = old.any(|one| one.contains("Use all") || one.contains("3 catalogues for games"));
    assert!(!old, "{page:#?}");
    let counting = "EmuWiz is counting which ones\u{2026}";
    assert!(page.iter().any(|one| one.contains(counting)), "{page:#?}");
    assert!(seen(&output, "Review these lists").is_some(), "{page:#?}");
    app.auto_identify
        .games_wait_for_a_catalogue_for_test(&["Game Boy"]);
    let output = settled(&context, &mut app);
    let back = seen(&output, "Use all 3");
    assert!(back.is_some(), "{:#?}", text(&output));
}

/// After a start the games were counted before, the catalogues are the same:
/// the press sets exactly the lists it names, and Undo takes exactly those
/// back.
#[test]
fn a_press_with_an_older_count_sets_exactly_the_lists_it_names() {
    let context = egui::Context::default();
    let one = ("Nintendo - Game Boy (Private)", "");
    let set = ("Nintendo - Game Boy (Private)", "platform = \"Game Boy\"");
    let other = ("Sega - Mega Drive - Genesis (Private)", "");
    let lists = [one, other, one, set, one];
    let (folder, mut app) = dat_page(&context, &lists, &["Game Boy"]);
    let with_system = || {
        let file = folder.path().join("dat_sources.toml");
        let read = archivefs_core::dat::sources::load_dat_sources_config_from(&file);
        let all = read.unwrap().sources.unwrap();
        let all = all.into_iter().filter(|one| one.platform.is_some());
        all.map(|one| one.id).collect::<Vec<_>>()
    };
    assert_eq!(with_system(), ["3"]);
    count_gets_old(&context, &mut app);
    press(&context, &mut app, "Use all 3");
    let output = settled(&context, &mut app);
    let used = "3 catalogues are now used for the system named in them.";
    assert!(
        text(&output).iter().any(|one| one.contains(used)),
        "{:#?}",
        text(&output)
    );
    assert_eq!(with_system(), ["0", "2", "3", "4"]);
    press(&context, &mut app, "Undo");
    settled(&context, &mut app);
    assert_eq!(with_system(), ["3"]);
}

/// Beside such a number stands that it is an older one.
#[test]
fn an_older_count_is_marked_and_its_button_stays() {
    let context = egui::Context::default();
    let lists = [("Nintendo - Game Boy (Private)", ""); 3];
    let (_folder, mut app) = dat_page(&context, &lists, &["Game Boy"]);
    let output = count_gets_old(&context, &mut app);
    assert!(seen(&output, "Use all 3").is_some(), "{:#?}", text(&output));
}

/// The library is loaded again after the count of three catalogues: from then
/// on the page says that the number is an older one, and not before.
fn count_gets_old(context: &egui::Context, app: &mut App) -> egui::FullOutput {
    draw_until(context, app, "the count", |app| {
        let shown = app.native_workflows.as_ref().unwrap();
        shown.lists_without_system().is_some()
    });
    let marked = |output: &egui::FullOutput| {
        let page = text(output);
        let mut count = page
            .iter()
            .filter(|one| one.contains("3 catalogues for games"));
        let count = count.next().unwrap_or_else(|| panic!("{page:#?}"));
        count.contains("(updating\u{2026})") || count.contains("(last known)")
    };
    assert!(!marked(&settled(context, app)));
    app.auto_identify.count_is_old_for_test(false);
    let output = settled(context, app);
    assert!(marked(&output), "{:#?}", text(&output));
    output
}

/// Far down in a long list: what became of a choice, and Undo, are where the
/// button was, and the page keeps its place.
#[test]
fn a_system_chosen_far_down_is_confirmed_where_the_row_was() {
    let context = egui::Context::default();
    let lists = [("Nintendo - Game Boy (Private)", ""); 60];
    let (_folder, mut app) = dat_page(&context, &lists, &["Game Boy"]);
    press(&context, &mut app, "Review these lists");
    press(&context, &mut app, "Choose one by one");
    settled(&context, &mut app);
    const ROW: &str = "Catalogue 40 · DAT file · no system set yet";
    const CHOSEN: &str = "\u{201c}Catalogue 40\u{201d} is now used for Nintendo Game Boy.";
    let below = |output: &egui::FullOutput, top: f32, label: &str| {
        text_bounds(output, label)
            .into_iter()
            .filter(|bounds| bounds.min.y >= top)
            .min_by(|a, b| a.min.y.total_cmp(&b.min.y))
    };
    // Down until the row and its button are well inside the window.
    let both = |output: &egui::FullOutput| {
        let row = seen(output, ROW)?;
        let button = below(output, row.min.y, "Use it for Nintendo Game Boy")?;
        (button.max.y < DAT_WINDOW[1] - 120.0).then_some((row, button))
    };
    let mut turns = 0;
    let (row, button) = loop {
        // Enough pictures for one turn of the wheel to roll out.
        for _ in 0..12 {
            frame(&context, &mut app, DAT_WINDOW);
        }
        let output = frame(&context, &mut app, DAT_WINDOW);
        if both(&output).is_some()
            && let Some(found) = both(&settled(&context, &mut app))
        {
            break found;
        }
        turns += 1;
        assert!(turns < 100, "{:#?}", text(&output));
        let middle = egui::pos2(DAT_WINDOW[0] / 2.0, DAT_WINDOW[1] / 2.0);
        let down = egui::Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: egui::vec2(0.0, -300.0),
            phase: egui::TouchPhase::Move,
            modifiers: egui::Modifiers::NONE,
        };
        let events = vec![egui::Event::PointerMoved(middle), down];
        input(&context, &mut app, DAT_WINDOW, events);
    };
    // Go there first, press then: a pointer that is far away and presses in one
    // picture drags the page by the way it came.
    let there = vec![egui::Event::PointerMoved(button.center())];
    input(&context, &mut app, DAT_WINDOW, there);
    click(&context, &mut app, DAT_WINDOW, button.center());
    let output = settled(&context, &mut app);
    let line = seen(&output, CHOSEN).unwrap_or_else(|| panic!("{:#?}", text(&output)));
    assert!(
        (line.center().y - row.center().y).abs() < 20.0,
        "{line:?} {row:?}"
    );
    assert_eq!(seen(&output, ROW), None);

    // Its games are found to have a catalogue now, so the others are no longer
    // asked about: a long list becomes one row, which stays where it was.
    app.auto_identify.games_wait_for_a_catalogue_for_test(&[]);
    let output = settled(&context, &mut app);
    let alone = seen(&output, CHOSEN).unwrap_or_else(|| panic!("{:#?}", text(&output)));
    assert!((alone.min.y - line.min.y).abs() < 1.0, "{line:?} {alone:?}");

    // Another change starts to wait while the pointer is on Undo: that adds
    // lines above the list, and the button stays under the pointer.
    let undo = below(&output, line.min.y - 10.0, "Undo").unwrap();
    let over = vec![egui::Event::PointerMoved(undo.center())];
    input(&context, &mut app, DAT_WINDOW, over);
    app.catalogue_page().unwrap().apply(
        crate::dat_sources_page::DatSourcesPageAction::SetEnabled {
            id: "3".into(),
            enabled: false,
        },
    );
    let output = settled(&context, &mut app);
    assert!(app.catalogue_page().unwrap().is_dirty());
    let after = below(&output, undo.min.y - 10.0, "Undo").unwrap();
    assert!((after.min.y - undo.min.y).abs() < 1.0, "{undo:?} {after:?}");
    click(&context, &mut app, DAT_WINDOW, undo.center());
    let output = settled(&context, &mut app);
    let back = seen(&output, ROW).unwrap_or_else(|| panic!("{:#?}", text(&output)));
    assert!((back.min.y - row.min.y).abs() < 20.0, "{back:?} {row:?}");
    assert_eq!(seen(&output, CHOSEN), None);
}

/// The button speaks of a number, and the list shows exactly those. One of
/// each kind: only the first three can be settled by a choice.
#[test]
fn choose_the_system_shows_only_the_catalogues_it_speaks_of() {
    let context = egui::Context::default();
    let lists = [
        ("Nintendo - Game Boy (Private)", ""),
        ("Non-Redump - Sega - Dreamcast", ""),
        ("IBM - PC and Compatibles", ""),
        // Certain, so EmuWiz sets it itself.
        ("Nintendo - Game Boy", ""),
        ("Nobody - Never Heard Of It", ""),
        ("Nintendo - Wallpapers", ""),
        ("", ""),
        // None of its games waits.
        ("Nintendo - Virtual Boy (Private)", ""),
        ("Nintendo - Game Boy (Private)", "platform = \"Game Boy\""),
        ("Nintendo - Game Boy (Private)", "enabled = false"),
    ];
    let (folder, mut app) = dat_page(&context, &lists, &["Game Boy", "Dreamcast", "DOS"]);
    let saved = || std::fs::read_to_string(folder.path().join("dat_sources.toml")).unwrap();
    let listed = |output: &egui::FullOutput| {
        let texts = text(output);
        let rows = texts
            .iter()
            .filter_map(|one| one.strip_suffix(" · DAT file · no system set yet"));
        rows.map(str::to_string).collect::<Vec<_>>()
    };
    // It counts on a worker.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    loop {
        let top = text(&frame(&context, &mut app, DAT_WINDOW));
        if top
            .iter()
            .any(|one| one.starts_with("3 catalogues for games you have are not in use yet"))
        {
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{top:#?}");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }

    press(&context, &mut app, "Review these lists");
    let output = settled(&context, &mut app);
    // The two that one button sets come as that button, the third asks.
    let line = "3 catalogues need a system.";
    assert!(seen(&output, line).is_some(), "{:#?}", text(&output));
    assert!(seen(&output, "Set the system for all 2").is_some());
    assert_eq!(listed(&output), ["Catalogue 2"]);
    press(&context, &mut app, "Choose one by one");
    let output = settled(&context, &mut app);
    let line = "Showing the 3 catalogues that need a system.";
    assert!(seen(&output, line).is_some(), "{:#?}", text(&output));
    let three = ["Catalogue 0", "Catalogue 1", "Catalogue 2"];
    assert_eq!(listed(&whole_page(&context, &mut app)), three);

    // A choice is saved at once. The status counts anew, and its list, which
    // the page takes over in each frame, has lost the catalogue too.
    press(&context, &mut app, "Use it for Sega Dreamcast");
    let asked = |app: &App| {
        let ui = &app.native_workflows.as_ref().unwrap().app.sources_ui;
        ui.dat_sources_ui
            .needs_system
            .iter()
            .flat_map(|asked| asked.keys().cloned())
            .collect::<Vec<_>>()
    };
    draw_until(&context, &mut app, "2 left to ask", |app| {
        asked(app) == ["0", "2"]
    });
    let output = settled(&context, &mut app);
    let texts = text(&output);
    assert!(
        texts
            .iter()
            .any(|one| one == "Showing the 2 catalogues that need a system."),
        "{texts:#?}"
    );
    assert_eq!(
        listed(&whole_page(&context, &mut app)),
        ["Catalogue 0", "Catalogue 2"]
    );

    // A wrong choice is taken back where it was made.
    assert!(
        seen(
            &output,
            "\u{201c}Catalogue 1\u{201d} is now used for Sega Dreamcast."
        )
        .is_some(),
        "{texts:#?}"
    );
    press(&context, &mut app, "Undo");
    draw_until(&context, &mut app, "all three asked again", |app| {
        asked(app).len() == 3
    });
    assert_eq!(listed(&whole_page(&context, &mut app)), three);

    assert!(!saved().contains("platform = \"Dreamcast\""));
    assert!(
        !saved().contains("platform_automatic_declined"),
        "EmuWiz may still set it by itself"
    );

    // The switches of the whole list do not hide those that need a system,
    // whichever way it was opened.
    fn list(app: &mut App) -> &mut crate::dat_sources_page::DatSourcesPageUi {
        let native = app.native_workflows.as_mut().unwrap();
        &mut native.app.sources_ui.dat_sources_ui
    }
    list(&mut app).show_all_local_dat_sources = false;
    list(&mut app).show_unassigned_local_dat_sources = false;
    assert_eq!(listed(&whole_page(&context, &mut app)), three);
    list(&mut app).needs_system = None;
    assert_eq!(listed(&whole_page(&context, &mut app)), three);
    list(&mut app).local_source_query = "Catalogue 2".into();
    let output = whole_page(&context, &mut app);
    assert_eq!(listed(&output), ["Catalogue 2"]);
    let texts = text(&output);
    let line = "Showing 1 of the 3 catalogues that need a system.";
    assert!(texts.iter().any(|one| one == line), "{texts:#?}");
    list(&mut app).local_source_query.clear();

    // Those that name one system can be set at once, after a look at what that
    // does; the one that names two stays. One Undo takes all back, also after
    // a restart.
    let from_top = |app: &mut App, label: &str| {
        for _ in 0..30 {
            input(&context, app, DAT_WINDOW, vec![key(egui::Key::PageUp)]);
        }
        press(&context, app, label);
    };
    let heading = "What this does, system by system";
    from_top(&mut app, heading);
    // Opened where it was pressed, and its lines can be reached from there.
    let output = settled(&context, &mut app);
    assert!(seen(&output, heading).is_some(), "{:#?}", text(&output));
    for line in ["Sega Dreamcast: 1", "Nintendo Game Boy: 1"] {
        bring_into_view(&context, &mut app, line);
    }
    let texts = text(&whole_page(&context, &mut app));
    assert!(
        texts.iter().any(|one| one == "Your systems"),
        "the whole page, from its top: {texts:#?}"
    );
    for line in ["Nintendo Game Boy: 1", "Sega Dreamcast: 1"] {
        assert!(texts.iter().any(|one| one == line), "{line}: {texts:#?}");
    }
    assert!(!saved().contains("platform = \"Dreamcast\""), "only shown");
    press(&context, &mut app, "Set the system for all 2");
    draw_until(&context, &mut app, "1 left to ask", |app| {
        asked(app) == ["2"]
    });
    assert!(saved().contains("platform = \"Dreamcast\""));
    app.native_workflows
        .as_mut()
        .unwrap()
        .app
        .load_dat_sources_page(folder.path().join("dat_sources.toml"));
    whole_page(&context, &mut app);
    // The button names the minute of the press; the press may have been the
    // minute before.
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let undo_label = [now, now - 60]
        .into_iter()
        .map(|at| {
            format!(
                "Undo the 2 assignments made at {}",
                crate::dat_sources_page::suggested_clock_time(at)
            )
        })
        .find(|label| {
            let page = text(&whole_page(&context, &mut app));
            page.iter().any(|one| one == label)
        })
        .expect("the Undo button names when the catalogues were set");
    from_top(&mut app, &undo_label);
    draw_until(&context, &mut app, "all three asked again", |app| {
        asked(app).len() == 3
    });
    assert!(!saved().contains("platform = \"Dreamcast\""));
    assert!(!saved().contains("platform_automatic_declined"));
    assert_eq!(listed(&whole_page(&context, &mut app)), three);

    // Saved before another edit: only the choice is taken back, at once.
    press(&context, &mut app, "Use it for Sega Dreamcast");
    whole_page(&context, &mut app);
    assert!(saved().contains("platform = \"Dreamcast\""));
    app.catalogue_page().unwrap().apply(
        crate::dat_sources_page::DatSourcesPageAction::SetEnabled {
            id: "6".into(),
            enabled: false,
        },
    );
    whole_page(&context, &mut app);
    let undo = |app: &mut App| {
        press(&context, app, "Undo");
        draw_until(&context, app, "all three asked again", |app| {
            asked(app).len() == 3
        });
        assert_eq!(listed(&whole_page(&context, app)), three);
        assert!(!saved().contains("platform = \"Dreamcast\""));
        assert!(!saved().contains("platform_automatic_declined"));
        let page = app.catalogue_page().unwrap();
        assert!(page.is_dirty(), "the other edit still waits");
        let rows = page.view().rows;
        assert!(!rows.iter().find(|row| row.id == "6").unwrap().enabled);
    };
    undo(&mut app);

    // Chosen beside the edit: not saved, and taken back the same way.
    press(&context, &mut app, "Use it for Sega Dreamcast");
    assert_eq!(
        listed(&whole_page(&context, &mut app)),
        ["Catalogue 0", "Catalogue 2"]
    );
    undo(&mut app);

    // Or both are saved where the line says so.
    press(&context, &mut app, "Use it for Sega Dreamcast");
    whole_page(&context, &mut app);
    assert!(app.catalogue_page().unwrap().is_dirty());
    press(&context, &mut app, "Save now");
    whole_page(&context, &mut app);
    let page = app.catalogue_page().unwrap();
    assert!(!page.is_dirty());
    let rows = page.view().rows;
    let row = |id: &str| rows.iter().find(|row| row.id == id).unwrap();
    assert_eq!(row("1").platform_id.as_deref(), Some("Dreamcast"));
    assert!(!row("6").enabled);

    press(&context, &mut app, "Show all");
    let output = whole_page(&context, &mut app);
    assert_eq!(listed(&output), Vec::<String>::new());
    let ui = &app.native_workflows.as_ref().unwrap().app.sources_ui;
    let ui = &ui.dat_sources_ui;
    assert!(ui.show_all_local_dat_sources);
    assert!(ui.local_source_status == crate::dat_sources_page::LocalDatStatusFilter::All);
}

// ------------------------------------------------- D3 Review identity

/// Play on an unverified game leads on to the existing Review identity route
/// instead of a dead end; other readiness states keep their own actions.
/// (The full Play journey on a scanned profile is exercised under Xvfb.)
#[test]
fn only_unresolved_identity_offers_review_identity_on_launch() {
    use crate::gui_v2::native_workflows::offers_review_identity;
    use crate::launch_readiness_page::LaunchReadinessInput;
    assert!(offers_review_identity(
        &LaunchReadinessInput::IdentityUnknown(
            crate::launch_readiness_page::IdentityUnknownReason::NotConfirmed
        )
    ));
    assert!(offers_review_identity(
        &LaunchReadinessInput::IdentityConflicting
    ));
    assert!(!offers_review_identity(
        &LaunchReadinessInput::EvidenceNotLoaded
    ));
    assert!(!offers_review_identity(
        &LaunchReadinessInput::RetroArchNotScanned
    ));
}
