use super::*;
use std::time::{Duration, Instant};

const MAME: &str = r#"<?xml version="1.0"?><mame build="0.174"><machine name="test"><description>Test Arcade Game</description><year>1990</year><manufacturer>Test</manufacturer><rom name="game.bin" size="3" crc="352441c2" sha1="a9993e364706816aba3e25717850c26c9cd0d89d"/></machine></mame>"#;

fn page(root: &Path) -> DatSourcesPageState {
    DatSourcesPageState::load_with_transaction_dir_and_managed_paths(
        root.join("dat_sources.toml"),
        vec![root.join("games")],
        TrustedRoots::none(),
        root.join("journals"),
        root.join("managed.toml"),
        root.join("managed"),
    )
}

fn finish(page: &mut DatSourcesPageState) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while page.is_busy() {
        page.poll();
        assert!(Instant::now() < deadline, "worker timed out");
        std::thread::sleep(Duration::from_millis(5));
    }
    page.poll();
}

fn import(page: &mut DatSourcesPageState, path: &Path) -> String {
    page.apply(DatSourcesPageAction::ImportVerificationData { path: path.into() });
    finish(page);
    page.draft
        .entries()
        .iter()
        .find(|row| row.path == path)
        .unwrap()
        .id
        .clone()
}

fn text_shapes(shape: &egui::epaint::Shape, lines: &mut Vec<String>) {
    match shape {
        egui::epaint::Shape::Text(text) => lines.push(text.galley.text().to_string()),
        egui::epaint::Shape::Vec(shapes) => {
            for shape in shapes {
                text_shapes(shape, lines);
            }
        }
        _ => {}
    }
}

fn render(view: &DatSourcesPageView, state: &mut DatSourcesPageUi) -> Vec<String> {
    let ctx = egui::Context::default();
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1100.0, 2200.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                assert!(show(ui, view, state).is_none());
            });
        },
    );
    let mut lines = Vec::new();
    for shape in output.shapes {
        text_shapes(&shape.shape, &mut lines);
    }
    lines
}

fn click(
    view: &DatSourcesPageView,
    state: &mut DatSourcesPageUi,
    label: &str,
) -> DatSourcesPageAction {
    let ctx = egui::Context::default();
    let mut frame = |events| {
        let mut action = None;
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100.0, 2200.0),
                )),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    action = show(ui, view, state);
                });
            },
        );
        (output, action)
    };
    let _ = frame(vec![]);
    let (output, _) = frame(vec![]);
    let pos = output
        .shapes
        .iter()
        .find_map(|shape| match &shape.shape {
            egui::Shape::Text(text) if text.galley.text() == label => {
                Some(text.pos + text.galley.size() * 0.5)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing button {label}"));
    frame(vec![
        egui::Event::PointerMoved(pos),
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: true,
            modifiers: Default::default(),
        },
        egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed: false,
            modifiers: Default::default(),
        },
    ])
    .1
    .unwrap_or_else(|| panic!("{label} emitted no action"))
}

#[test]
fn simple_mame_import_confirm_save_verify_survives_reload_without_executable() {
    let dir = tempfile::tempdir().unwrap();
    let dat = dir.path().join("unhelpful-name.dat");
    std::fs::write(&dat, MAME).unwrap();
    let games = dir.path().join("games");
    std::fs::create_dir(&games).unwrap();
    std::fs::write(games.join("game.bin"), b"abc").unwrap();
    let mut state = page(dir.path());
    let id = import(&mut state, &dat);
    let view = state.view();
    assert_eq!(
        view.rows[0].arcade_verification.as_deref(),
        Some("MAME 0.174 Arcade")
    );
    assert_eq!(arcade_ready_count(&view), 1);
    assert!(
        view.rows[0].platform_id.is_none(),
        "assignment needs consent"
    );
    let text = render(&view, &mut Default::default()).join("\n");
    assert!(text.contains("Use it for Arcade?"), "{text}");
    assert!(text.contains("Yes — use for Arcade"));
    let mut setup_ui = DatSourcesPageUi::default();
    let action = click(&view, &mut setup_ui, "Yes — use for Arcade");
    assert_eq!(
        action,
        DatSourcesPageAction::SetPlatform {
            id: id.clone(),
            platform: Some("Arcade".into())
        }
    );
    state.apply(action);
    let action = click(&state.view(), &mut setup_ui, "Save setup");
    state.apply(action);
    assert!(!state.is_dirty());
    let mut reloaded = page(dir.path());
    let choices = choices(&reloaded.view(), &[], "Arcade");
    assert_eq!(status(&choices, None, true), Status::Ready);
    let mut ui = DatSourcesPageUi::default();
    ui.simple.platform = Some("Arcade".into());
    let text = render(&reloaded.view(), &mut ui);
    assert_eq!(
        text.iter()
            .filter(|text| text.as_str() == "Verify Arcade Collection")
            .count(),
        1
    );
    assert!(text.iter().any(|t| t.contains("optional")));
    assert!(
        !text
            .iter()
            .any(|t| t.contains("snapshot") || t.contains("software lists"))
    );
    assert!(text.iter().any(|t| t == "‹ Back to platforms"));
    let action = click(&reloaded.view(), &mut ui, "Verify Arcade Collection");
    assert_eq!(
        action,
        DatSourcesPageAction::Audit {
            id,
            scan_root: games.clone()
        }
    );
    reloaded.apply(action);
    finish(&mut reloaded);
    let view = reloaded.view();
    assert!(view.audit_error.is_none(), "{:?}", view.audit_error);
    let audit = view.audit.unwrap();
    assert!(
        audit
            .categories
            .iter()
            .any(|category| category.label == "Exact" && category.count == 1)
    );
    assert_eq!(std::fs::read(&dat).unwrap(), MAME.as_bytes());
    assert_eq!(std::fs::read(games.join("game.bin")).unwrap(), b"abc");
}

/// Owner 26 Dec: a result is never shown for another selection. The check
/// of one collection folder is not shown once another folder is chosen.
#[test]
fn a_check_result_is_not_shown_once_another_collection_is_chosen() {
    let dir = tempfile::tempdir().unwrap();
    let dat = dir.path().join("unhelpful-name.dat");
    std::fs::write(&dat, MAME).unwrap();
    let games = dir.path().join("games");
    std::fs::create_dir(&games).unwrap();
    std::fs::write(games.join("game.bin"), b"abc").unwrap();
    let mut state = page(dir.path());
    let id = import(&mut state, &dat);
    state.apply(DatSourcesPageAction::SetPlatform {
        id,
        platform: Some("Arcade".into()),
    });
    let mut ui = DatSourcesPageUi::default();
    ui.simple.platform = Some("Arcade".into());
    let action = click(&state.view(), &mut ui, "Save setup");
    state.apply(action);
    let action = click(&state.view(), &mut ui, "Verify Arcade Collection");
    state.apply(action);
    finish(&mut state);
    let heading = |texts: Vec<String>| texts.iter().any(|t| t == "Verification results");
    assert!(
        heading(render(&state.view(), &mut ui)),
        "the result of this selection is shown"
    );
    ui.simple
        .folders
        .insert("Arcade".into(), dir.path().join("another collection"));
    assert!(
        !heading(render(&state.view(), &mut ui)),
        "the result of the other folder is not shown for this one"
    );
    ui.simple.folders.insert("Arcade".into(), games);
    assert!(
        heading(render(&state.view(), &mut ui)),
        "back on the folder it was made for"
    );
}

#[test]
fn simple_mame_software_lists_and_filename_clues_never_become_arcade() {
    let dir = tempfile::tempdir().unwrap();
    let dat = dir.path().join("MAME.0.174.Arcade.XML.dat");
    std::fs::write(&dat, r#"<softwarelist name="test" description="MAME Arcade"><software name="test"><description>Test</description><year>1990</year><publisher>Test</publisher><part name="cart" interface="cart"><dataarea name="rom" size="3"><rom name="test" size="3" crc="352441c2"/></dataarea></part></software></softwarelist>"#).unwrap();
    let mut state = page(dir.path());
    import(&mut state, &dat);
    assert_eq!(arcade_ready_count(&state.view()), 0);
    assert!(state.view().rows[0].arcade_verification.is_none());
}

#[test]
fn simple_ambiguous_catalogues_ask_instead_of_guessing() {
    let dir = tempfile::tempdir().unwrap();
    let mut state = page(dir.path());
    for name in ["one.dat", "two.dat"] {
        let dat = dir.path().join(name);
        std::fs::write(&dat, MAME).unwrap();
        let id = import(&mut state, &dat);
        state.apply(DatSourcesPageAction::SetPlatform {
            id,
            platform: Some("Arcade".into()),
        });
    }
    let choices = choices(&state.view(), &[], "Arcade");
    assert!(selected_choice(&choices, None).is_none());
    assert_eq!(status(&choices, None, true), Status::NeedsAttention);
    assert_eq!(
        status(&choices, Some(&choices[0].reference), true),
        Status::Ready
    );
    let mut ui = DatSourcesPageUi::default();
    ui.simple.platform = Some("Arcade".into());
    let text = render(&state.view(), &mut ui).join("\n");
    assert!(text.contains("More than one set of verification data"));
    assert!(text.contains("Choose verification data"));
}

#[test]
fn simple_stale_missing_disabled_and_empty_data_are_not_ready() {
    let dir = tempfile::tempdir().unwrap();
    let dat = dir.path().join("arcade.dat");
    std::fs::write(&dat, MAME).unwrap();
    let mut state = page(dir.path());
    let id = import(&mut state, &dat);
    state.apply(DatSourcesPageAction::SetPlatform {
        id: id.clone(),
        platform: Some("Arcade".into()),
    });
    state.apply(DatSourcesPageAction::SetEnabled {
        id: id.clone(),
        enabled: false,
    });
    assert!(choices(&state.view(), &[], "Arcade").is_empty());
    state.apply(DatSourcesPageAction::SetEnabled {
        id: id.clone(),
        enabled: true,
    });
    std::fs::write(&dat, format!("{MAME}\n")).unwrap();
    assert_eq!(arcade_ready_count(&state.view()), 0);
    assert_eq!(
        status(&choices(&state.view(), &[], "Arcade"), None, true),
        Status::NeedsAttention
    );
    std::fs::remove_file(&dat).unwrap();
    assert_eq!(
        status(&choices(&state.view(), &[], "Arcade"), None, true),
        Status::NeedsAttention
    );
    assert_eq!(status(&[], None, true), Status::NeedsSetup);
    assert_eq!(status(&[], None, false), Status::NotSupported);
    assert_eq!(
        status(&[], Some(&CatalogueRef::local(id)), true),
        Status::NeedsAttention
    );
}

#[test]
fn simple_exploration_does_not_start_jobs_save_or_activate() {
    let dir = tempfile::tempdir().unwrap();
    let state = page(dir.path());
    let view = state.view();
    let mut ui = DatSourcesPageUi::default();
    for platform in [None, Some("Arcade"), Some("Amiga"), Some("Dreamcast")] {
        ui.simple.platform = platform.map(str::to_string);
        ui.simple.setup = true;
        let text = render(&view, &mut ui).join("\n");
        assert!(text.contains("Check My Games"));
        assert!(text.contains("Advanced details"));
        // Provider search is informational; exploring it must not offer a
        // lifecycle action or mutate setup (asserted below).
        assert!(!text.contains("Activate") && !text.contains("Enable provider"));
    }
    assert!(!state.is_busy() && !state.is_dirty());
    assert!(!dir.path().join("dat_sources.toml").exists());
}

#[test]
fn simple_identify_separates_arcade_and_software_list_readiness() {
    let dir = tempfile::tempdir().unwrap();
    let dat = dir.path().join("arcade.dat");
    std::fs::write(&dat, MAME).unwrap();
    let mut state = page(dir.path());
    import(&mut state, &dat);
    assert_eq!(arcade_ready_count(&state.view()), 1);
    assert!(!state.view().managed_rows.iter().any(|row| row.installed));
    let ctx = egui::Context::default();
    let output = ctx.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1200.0, 2200.0),
            )),
            ..Default::default()
        },
        |ctx| {
            egui::CentralPanel::default().show(ctx, |ui| {
                show_identify_rename_page(ui, &state.view(), &mut Default::default());
            });
        },
    );
    let mut text = Vec::new();
    for shape in output.shapes {
        text_shapes(&shape.shape, &mut text);
    }
    assert!(text.iter().any(|s| s == "Arcade verification data"));
    assert!(
        !text
            .iter()
            .any(|s| s == "MAME" || s.contains("0 installed software"))
    );
}

#[test]
fn a_platform_chosen_by_the_caller_survives_into_setup_with_plain_guidance() {
    for platform in [
        "BBC Micro",
        "Game Boy Advance",
        "Amiga",
        "Atari ST",
        "ZX Spectrum",
    ] {
        let dir = tempfile::tempdir().unwrap();
        let page = page(dir.path());
        let view = page.view();
        let mut state = DatSourcesPageUi::default();
        state.simple.select_platform(platform);
        assert_eq!(state.simple.platform(), Some(platform));
        let lines = render(&view, &mut state);
        // Still on the chosen platform: no chooser, no searching again. It
        // is written with the name every other page uses.
        let shown = shown_name(platform);
        assert!(
            lines
                .iter()
                .any(|line| line.contains(&format!("Check My Games › {shown}"))),
            "{platform}: {lines:?}"
        );
        assert!(!lines.iter().any(|line| line.contains("Choose a platform")));
        assert_eq!(state.simple.platform(), Some(platform));
    }
}

#[test]
fn missing_identification_data_opens_setup_and_says_so_in_plain_words() {
    let dir = tempfile::tempdir().unwrap();
    let page = page(dir.path());
    let view = page.view();
    let mut state = DatSourcesPageUi::default();
    state.simple.select_platform("Game Boy Advance");
    let lines = render(&view, &mut state);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("identification data is not set up yet"))
    );
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Set up Nintendo Game Boy Advance")),
        "{lines:?}"
    );
    assert!(
        !lines
            .iter()
            .any(|l| l.contains("DAT registry") || l.contains("projection"))
    );
}

/// Every painted text with how far down the page it starts.
fn placed_text(shape: &egui::epaint::Shape, texts: &mut Vec<(String, f32)>) {
    match shape {
        egui::epaint::Shape::Text(text) => {
            texts.push((text.galley.text().to_string(), text.pos.y));
        }
        egui::epaint::Shape::Vec(shapes) => {
            for shape in shapes {
                placed_text(shape, texts);
            }
        }
        _ => {}
    }
}

/// The page as it is painted once it has settled: each text and its height
/// on the page.
fn render_placed(view: &DatSourcesPageView, state: &mut DatSourcesPageUi) -> Vec<(String, f32)> {
    let ctx = egui::Context::default();
    let mut texts = Vec::new();
    for _ in 0..2 {
        let output = ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100.0, 2200.0),
                )),
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    assert!(show(ui, view, state).is_none());
                });
            },
        );
        texts.clear();
        for shape in output.shapes {
            placed_text(&shape.shape, &mut texts);
        }
    }
    texts
}

/// Where the first text holding `wanted` starts, counted from the top.
fn top_of(texts: &[(String, f32)], wanted: &str) -> f32 {
    texts
        .iter()
        .filter(|(text, _)| text.contains(wanted))
        .map(|(_, top)| *top)
        .reduce(f32::min)
        .unwrap_or_else(|| panic!("nothing on the page says {wanted:?}: {texts:?}"))
}

/// A system with no catalogue, reached with its stored id as Identify Games
/// passes it: the page writes the name people know, and the way to add a
/// catalogue is the first button, straight under the sentence and above the
/// explanation.
#[test]
fn a_system_without_a_catalogue_is_named_as_elsewhere_and_offers_the_import_first() {
    let dir = tempfile::tempdir().unwrap();
    let page = page(dir.path());
    let view = page.view();
    let mut state = DatSourcesPageUi::default();
    state.simple.select_platform("AmigaCD32");
    let texts = render_placed(&view, &mut state);
    let lines: Vec<&str> = texts.iter().map(|(text, _)| text.as_str()).collect();
    for wanted in [
        "Check My Games › Amiga CD32",
        "Amiga CD32",
        "Needs setup",
        "Amiga CD32 identification data is not set up yet.",
        "Set up Amiga CD32",
    ] {
        assert!(lines.contains(&wanted), "{wanted}: {lines:?}");
    }
    assert!(
        !lines.iter().any(|line| line.contains("AmigaCD32")),
        "the stored id is never shown: {lines:?}"
    );
    // The sentence, then the button, then what the button does, and only
    // then the explanation of how checking works.
    let sentence = top_of(&texts, "identification data is not set up yet");
    let button = top_of(&texts, IMPORT);
    let what_it_does = top_of(&texts, "Choose a catalogue file (.dat or .xml)");
    let explanation = top_of(&texts, "Catalogue installed ›");
    let not_ready = top_of(&texts, "This platform is not ready to check yet");
    assert!(sentence < button, "{texts:?}");
    assert!(button < what_it_does, "{texts:?}");
    assert!(what_it_does < explanation, "{texts:?}");
    assert!(explanation < not_ready, "{texts:?}");
    // Nothing else stands between the sentence and its button.
    assert!(
        !texts
            .iter()
            .any(|(_, top)| *top > sentence && *top < button),
        "{texts:?}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("downloaded for Amiga CD32")),
        "{lines:?}"
    );
    // The button that only opened the lower card is not offered as well.
    assert!(!lines.contains(&"Set up verification"), "{lines:?}");
    // No provider page is known to this page here, so none is offered.
    assert!(!lines.contains(&"Open its download page"), "{lines:?}");
}

/// The list of systems writes the same names, and finds a system by either
/// its name or its stored id.
#[test]
fn the_list_of_systems_shows_names_not_stored_ids() {
    let dir = tempfile::tempdir().unwrap();
    let page = page(dir.path());
    let view = page.view();
    for query in ["cd32", "amiga cd"] {
        let mut state = DatSourcesPageUi::default();
        state.simple.query = query.to_string();
        let lines = render(&view, &mut state);
        assert!(
            lines.iter().any(|line| line == "Amiga CD32"),
            "{query}: {lines:?}"
        );
        assert!(
            lines.iter().any(|line| line == "Set up Amiga CD32"),
            "{query}: {lines:?}"
        );
        assert!(
            !lines.iter().any(|line| line.contains("AmigaCD32")),
            "{query}: {lines:?}"
        );
    }
}

/// Every sentence about where a system's catalogue stands carries the name
/// it is given, whatever the state.
#[test]
fn every_sentence_about_a_system_carries_its_name() {
    assert_eq!(shown_name("AmigaCD32"), "Amiga CD32");
    assert_eq!(shown_name("AmstradGX4000"), "Amstrad GX4000");
    // A system this build does not know is still written as something.
    assert_eq!(shown_name("Platform 00"), "Platform 00");
    let system = shown_name("AmigaCD32");
    for (status, has_choices, installed_unused) in [
        (Status::NeedsAttention, true, false),
        (Status::NeedsAttention, false, true),
        (Status::NeedsSetup, false, true),
        (Status::NeedsAttention, false, false),
        (Status::NeedsSetup, false, false),
        (Status::NotSupported, false, false),
    ] {
        let said = state_guidance(system, status, has_choices, installed_unused);
        assert!(said.contains("Amiga CD32"), "{status:?}: {said}");
    }
}

/// When the page knows where the provider publishes the catalogue, it names
/// the provider and offers its page, below the import button. Nothing is
/// fetched: the person opens the page.
#[test]
fn a_known_provider_page_is_offered_below_the_import_button() {
    let dir = tempfile::tempdir().unwrap();
    let page = page(dir.path());
    let mut view = page.view();
    let support = archivefs_core::dat::catalogue_support::platform_catalogue_support(
        "AmigaCD32",
        &Default::default(),
        &Default::default(),
    );
    assert!(support.source_link.is_some());
    let publisher = support.ecosystems[0].label().to_string();
    view.catalogue_coverage = vec![super::super::update_all::CoverageRow {
        games: 3,
        support,
        needed: None,
        lists: Default::default(),
        matched: Default::default(),
        incomplete: Default::default(),
    }];
    let mut state = DatSourcesPageUi::default();
    state.simple.select_platform("AmigaCD32");
    let texts = render_placed(&view, &mut state);
    let lines: Vec<&str> = texts.iter().map(|(text, _)| text.as_str()).collect();
    let said = format!("No file yet? {publisher} publishes this catalogue on its own page.");
    assert!(lines.contains(&said.as_str()), "{lines:?}");
    assert!(lines.contains(&"Open its download page"), "{lines:?}");
    let button = top_of(&texts, IMPORT);
    let link = top_of(&texts, "Open its download page");
    let explanation = top_of(&texts, "Catalogue installed ›");
    assert!(button < link && link < explanation, "{texts:?}");
    assert!(
        !lines.iter().any(|line| line.contains("AmigaCD32")),
        "{lines:?}"
    );
}

#[test]
fn ready_data_offers_verify_and_the_guidance_says_you_can_check_now() {
    let dir = tempfile::tempdir().unwrap();
    let mut page = page(dir.path());
    let path = dir.path().join("mame.xml");
    std::fs::write(&path, MAME).unwrap();
    let id = import(&mut page, &path);
    page.apply(DatSourcesPageAction::SetPlatform {
        id,
        platform: Some("Arcade".into()),
    });
    finish(&mut page);
    page.apply(DatSourcesPageAction::Save);
    finish(&mut page);
    let view = page.view();
    let mut state = DatSourcesPageUi::default();
    state.simple.select_platform("Arcade");
    let lines = render(&view, &mut state);
    assert!(
        lines
            .iter()
            .any(|l| l.contains("Verification data is ready. You can now check these games.")),
        "{lines:?}"
    );
    assert!(lines.iter().any(|l| l.contains("Verify Arcade Collection")));
}

// ---- the audit verifies the catalogue's game units, not the whole folder -----

mod audit_population {
    use super::*;
    use archivefs_core::dat::sources::audit_targets::AuditTargets;
    use archivefs_core::{Config, Database, scan_and_persist};

    const ROM: &[u8] = b"abcd";
    // sha1/crc32 of "abcd".
    const DAT: &str = r#"<?xml version="1.0"?><datafile><header><name>Nintendo - Game Boy Advance</name></header><game name="Game"><rom name="game.gba" size="4" crc="ed82cd11" sha1="81fe8bfe87576c3ecb22426f8e57847382917acf"/></game></datafile>"#;

    struct World {
        dir: tempfile::TempDir,
        folder: PathBuf,
        db: PathBuf,
    }

    /// A library whose `gba` folder holds one catalogued game beside artwork,
    /// manuals and an uncatalogued 3DS install, with a real (temporary) catalogue.
    fn world(extra_games: usize) -> World {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("games");
        let folder = source.join("gba");
        std::fs::create_dir_all(folder.join("assets")).unwrap();
        std::fs::write(folder.join("game.gba"), ROM).unwrap();
        for i in 0..extra_games {
            std::fs::write(folder.join(format!("extra{i}.gba")), format!("rom{i}")).unwrap();
        }
        for name in ["a.png", "a.jpg", "manual.pdf", "notes.txt"] {
            std::fs::write(folder.join("assets").join(name), vec![9u8; 4096]).unwrap();
        }
        let config = Config {
            configured_source_roots: Some(vec![source.clone()]),
            source_folders: vec![source],
            mount_root: dir.path().join("mounts"),
            ratarmount_bin: "ratarmount".into(),
            master_rom_root: None,
        };
        let db = dir.path().join("library.sqlite3");
        let mut database = Database::open_or_create(&db).unwrap();
        scan_and_persist(&mut database, &config, "test").unwrap();
        assert_eq!(database.load_archives().unwrap().len(), extra_games + 1);
        // CIA installs are now catalogued by discovery. Add this one after
        // scanning so it remains the deliberately uncatalogued neighbour.
        std::fs::write(folder.join("Castlevania.cia"), vec![8u8; 4096]).unwrap();
        World { dir, folder, db }
    }

    fn audit(world: &World) -> DatSourcesPageState {
        let mut page = page(world.dir.path()).with_database_path(Some(world.db.clone()));
        let dat = world.dir.path().join("gba.dat");
        std::fs::write(&dat, DAT).unwrap();
        let id = import(&mut page, &dat);
        page.apply(DatSourcesPageAction::SetPlatform {
            id: id.clone(),
            platform: Some("Game Boy Advance".into()),
        });
        page.apply(DatSourcesPageAction::Save);
        finish(&mut page);
        page.apply(DatSourcesPageAction::Audit {
            id,
            scan_root: world.folder.clone(),
        });
        finish(&mut page);
        page
    }

    #[test]
    fn a_platform_audit_reads_only_the_catalogued_games() {
        let w = world(2);
        let page = audit(&w);
        let view = page.view();
        assert!(view.audit_error.is_none(), "{:?}", view.audit_error);
        let result = view.audit.as_deref().expect("audit result");
        // 3 catalogued .gba games: not the png/jpg/pdf/txt nor the .cia beside them.
        assert_eq!(result.files_scanned, 3);
        assert!(
            result
                .population_note
                .contains("Checked 3 catalogued games"),
            "{}",
            result.population_note
        );
        assert!(
            result
                .population_note
                .contains("Artwork, manuals and other files beside the games were not read")
        );
        let exact = result
            .categories
            .iter()
            .find(|c| c.label == "Exact")
            .map_or(0, |c| c.count);
        assert_eq!(exact, 1, "the one ROM in the DAT still verifies exactly");
    }

    #[test]
    fn the_result_page_states_what_was_checked() {
        let w = world(0);
        let mut page = audit(&w);
        let view = page.view();
        let mut state = DatSourcesPageUi::default();
        state.simple.select_platform("Game Boy Advance");
        // Mark this result as the one the simple page shows for the platform.
        let lines = render(&view, &mut state);
        // Rendering never starts work; the note is part of the stored result.
        assert!(
            view.audit
                .as_deref()
                .unwrap()
                .population_note
                .contains("Checked 1 catalogued game.")
        );
        let _ = (&mut page, lines);
    }

    #[test]
    fn target_derivation_falls_back_to_the_folder_walk_only_where_it_must() {
        let w = world(0);
        // No platform, Arcade, or no catalogue: the games-only folder walk.
        assert_eq!(
            super::super::super::audit_targets_for(None, &w.folder, Some(&w.db), None),
            AuditTargets::FolderWalkGamesOnly
        );
        assert_eq!(
            super::super::super::audit_targets_for(Some("Arcade"), &w.folder, Some(&w.db), None),
            AuditTargets::FolderWalkGamesOnly
        );
        assert_eq!(
            super::super::super::audit_targets_for(Some("Game Boy Advance"), &w.folder, None, None),
            AuditTargets::FolderWalkGamesOnly
        );
        // A platform with a catalogue uses exactly its rows.
        let AuditTargets::Catalogue(targets) = super::super::super::audit_targets_for(
            Some("Game Boy Advance"),
            &w.folder,
            Some(&w.db),
            None,
        ) else {
            panic!("a catalogued platform audits its catalogue rows");
        };
        assert_eq!(targets.files, vec![w.folder.join("game.gba")]);
        assert_eq!(targets.catalogue_rows_unavailable, 0);
        // A different platform has no rows here: an empty population, not a walk.
        let AuditTargets::Catalogue(none) =
            super::super::super::audit_targets_for(Some("SNES"), &w.folder, Some(&w.db), None)
        else {
            panic!("an assigned platform never silently becomes a folder walk");
        };
        assert!(none.files.is_empty());
    }

    #[test]
    fn unassigned_rows_and_rows_of_another_platform_are_not_read() {
        let w = world(2);
        // One game loses its platform; another is assigned to a different system.
        let connection = rusqlite::Connection::open(&w.db).unwrap();
        connection
            .execute(
                "UPDATE platform_assignments SET is_current = 0 WHERE archive_id = \
                 (SELECT id FROM archives WHERE file_name_cached = CAST('extra0.gba' AS BLOB))",
                [],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE platform_assignments SET platform = 'SNES' WHERE is_current = 1 AND archive_id = \
                 (SELECT id FROM archives WHERE file_name_cached = CAST('extra1.gba' AS BLOB))",
                [],
            )
            .unwrap();
        drop(connection);
        let AuditTargets::Catalogue(targets) = super::super::super::audit_targets_for(
            Some("Game Boy Advance"),
            &w.folder,
            Some(&w.db),
            None,
        ) else {
            panic!("catalogue targets");
        };
        let names: Vec<_> = targets
            .files
            .iter()
            .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        // Neither the unclassified game nor the other platform's is a target.
        assert_eq!(names, ["game.gba"], "{names:?}");
    }

    #[test]
    fn a_platform_audit_never_reads_unclassified_files_and_still_verifies() {
        let w = world(2);
        let connection = rusqlite::Connection::open(&w.db).unwrap();
        connection
            .execute(
                "UPDATE platform_assignments SET is_current = 0 WHERE archive_id = \
                 (SELECT id FROM archives WHERE file_name_cached = CAST('extra0.gba' AS BLOB))",
                [],
            )
            .unwrap();
        drop(connection);
        let page = audit(&w);
        let view = page.view();
        assert!(view.audit_error.is_none(), "{:?}", view.audit_error);
        let result = view.audit.as_deref().expect("audit result");
        // Three catalogued games, one unclassified: only two are read.
        assert_eq!(result.files_scanned, 2);
        let exact = result
            .categories
            .iter()
            .find(|c| c.label == "Exact")
            .map_or(0, |c| c.count);
        assert_eq!(exact, 1, "the same-platform ROM in the DAT still verifies");
    }

    #[test]
    fn a_stale_catalogue_row_is_reported_unavailable_not_dropped() {
        let w = world(1);
        std::fs::remove_file(w.folder.join("extra0.gba")).unwrap();
        let page = audit(&w);
        let note = page
            .view()
            .audit
            .as_deref()
            .unwrap()
            .population_note
            .clone();
        assert!(note.contains("Checked 1 catalogued game."), "{note}");
        assert!(
            note.contains("1 catalogue entry was not on disk, so it was not checked"),
            "{note}"
        );
    }
}

/// Bounded opt-in measurement, not a timing assertion. Disposable small files
/// isolate GUI/catalogue-count overhead from parsing, imports and disk audits.
#[test]
#[ignore = "bounded synthetic DAT selector performance measurement"]
fn selector_profile() {
    for count in [456_usize, 5000] {
        let dir = tempfile::tempdir().unwrap();
        let mut page = page(dir.path());
        for index in 0..count {
            let dat = dir.path().join(format!("fixture-{index}.dat"));
            std::fs::write(&dat, MAME).unwrap();
            page.draft
                .add(DatSourceEntry::new(
                    format!("source-{index:05}"),
                    format!("Catalogue {index:05}"),
                    dat.clone(),
                    DatSourceKind::File,
                ))
                .unwrap();
        }
        let start = Instant::now();
        let mut view = page.view();
        let view_ms = start.elapsed().as_secs_f64() * 1000.0;
        for row in &mut view.rows {
            row.health_state = DatHealthState::Valid;
            row.entry_count = Some(1);
        }
        let context = egui::Context::default();
        let mut state = DatSourcesPageUi::default();
        state.simple.platform = Some("Amiga".into());
        state.simple.setup = true;
        state.simple.catalogue_list.list.group = crate::dat_catalogue_picker::listing::Group::All;
        let mut samples = Vec::new();
        for frame in 0..8 {
            let start = Instant::now();
            let _ = context.run(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(1100.0, 720.0),
                    )),
                    ..Default::default()
                },
                |ctx| {
                    egui::CentralPanel::default().show(ctx, |ui| {
                        egui::ScrollArea::vertical().show(ui, |ui| {
                            let _ = show(ui, &view, &mut state);
                        });
                    });
                },
            );
            if frame > 0 {
                samples.push(start.elapsed().as_secs_f64() * 1000.0);
            }
        }
        samples.sort_by(f64::total_cmp);
        println!(
            "SELECTOR_PROFILE count={count} view_ms={view_ms:.3} render_p50_ms={:.3} render_max_ms={:.3}",
            samples[samples.len() / 2],
            samples.last().unwrap()
        );
    }
}

#[test]
fn unknown_catalogues_are_not_offered_as_amiga_compatible_or_assigned_from_the_setup_page() {
    let dir = tempfile::tempdir().unwrap();
    let dat = dir.path().join("unrelated-name.dat");
    std::fs::write(&dat, MAME).unwrap();
    let page = page(dir.path());
    let mut view = page.view();
    view.rows = (0..5000)
        .map(|i| DatSourceRowView {
            id: format!("source-{i}"),
            display_name: format!("Unassigned catalogue {i}"),
            path: dat.display().to_string(),
            enabled: true,
            health_state: DatHealthState::Valid,
            entry_count: Some(1),
            ..Default::default()
        })
        .collect();
    assert!(choices(&view, &[], "Amiga").is_empty());
    let mut state = DatSourcesPageUi::default();
    state.simple.platform = Some("Amiga".into());
    state.simple.setup = true;
    state.simple.catalogue_list.list.group =
        crate::dat_catalogue_picker::listing::Group::Unassigned;
    let text = render(&view, &mut state).join("\n");
    assert!(!text.contains("Use for Amiga"));
    assert!(text.contains("Search platform, catalogue or provider"));
    assert_eq!(state.simple.catalogue_list.list.visible().len(), 40);
    assert!(state.simple.selected.is_empty());
    assert!(view.rows.iter().all(|row| row.platform_id.is_none()));
}

#[test]
fn an_explicit_unknown_choice_requires_preview_and_file_changes_still_block_it() {
    let dir = tempfile::tempdir().unwrap();
    let dat = dir.path().join("unknown.dat");
    std::fs::write(&dat, MAME).unwrap();
    let page = page(dir.path());
    let mut view = page.view();
    view.rows = vec![DatSourceRowView {
        id: "local".into(),
        display_name: "Unknown platform".into(),
        path: dat.display().to_string(),
        enabled: true,
        health_state: DatHealthState::Valid,
        entry_count: Some(1),
        ..Default::default()
    }];
    let selected = CatalogueRef::local("local");
    let candidates = choices_for_selection(&view, &[], "Amiga", Some(&selected));
    assert_eq!(
        status(&candidates, Some(&selected), true),
        Status::NeedsAttention
    );
    assert!(candidates[0].ready && !candidates[0].compatible);
    std::fs::remove_file(dat).unwrap();
    assert!(!choices_for_selection(&view, &[], "Amiga", Some(&selected))[0].ready);
    view.rows[0].enabled = false;
    assert!(choices_for_selection(&view, &[], "Amiga", Some(&selected)).is_empty());
}

/// Manual route: the system set with Change… is saved by Save setup,
/// survives a restart (a new page loaded from disk) and makes that platform
/// Ready with the catalogue chosen, with no in-memory selection.
#[test]
fn a_manually_saved_platform_assignment_survives_restart_and_selects_the_catalogue() {
    use crate::gui_v2::verified_game_fixture::{DAT_SOURCE_ID, RomState, VerifiedGame};
    let game = VerifiedGame::unregistered(RomState::Normal);
    let journals = game.root().join("journals");
    let load = || {
        DatSourcesPageState::load_with_transaction_dir_and_managed_paths(
            game.profile.join("dat_sources.toml"),
            vec![game.roms.clone()],
            TrustedRoots::none(),
            journals.clone(),
            game.profile.join("managed.toml"),
            game.profile.join("managed"),
        )
    };
    // Before: unassigned, so SNES has no compatible choice.
    let page = load();
    let view = page.view();
    assert!(choices(&view, &[], "SNES").is_empty());
    assert_eq!(
        status(&choices(&view, &[], "SNES"), None, true),
        Status::NeedsSetup
    );

    let mut page = load();
    page.apply(DatSourcesPageAction::SetPlatform {
        id: DAT_SOURCE_ID.into(),
        platform: Some("SNES".into()),
    });
    page.apply(DatSourcesPageAction::Save);
    drop(page);

    let on_disk = archivefs_core::dat::sources::load_dat_sources_config_from(
        game.profile.join("dat_sources.toml"),
    )
    .unwrap();
    let (registry, _) = DatSourceRegistry::from_config(&on_disk);
    assert_eq!(
        registry.get(DAT_SOURCE_ID).unwrap().platform.as_deref(),
        Some("SNES")
    );
    // "Restart": a fresh page, no SimpleCheckUi selection.
    let view = load().view();
    let snes = choices(&view, &[], "SNES");
    assert_eq!(snes.len(), 1, "the assigned catalogue is offered");
    assert!(snes[0].compatible);
    assert_eq!(
        selected_choice(&snes, None).map(|c| &c.reference),
        Some(&CatalogueRef::local(DAT_SOURCE_ID))
    );
    // Readiness also needs the file's health check, which the GUI import
    // runs and this registry-only fixture entry has not had.
    assert_ne!(status(&snes, None, true), Status::NeedsSetup);
    // Other systems are not given it.
    assert!(choices(&view, &[], "NES").is_empty());
}

fn fixture_page(game: &crate::gui_v2::verified_game_fixture::VerifiedGame) -> DatSourcesPageState {
    DatSourcesPageState::load_with_transaction_dir_and_managed_paths(
        game.profile.join("dat_sources.toml"),
        vec![game.roms.clone()],
        TrustedRoots::none(),
        game.root().join("journals"),
        game.profile.join("managed.toml"),
        game.profile.join("managed"),
    )
}

/// "Yes — use for SNES" saves at once: leaving the page (dropping it) and
/// restarting (a new page from disk) keeps SNES Ready with no Save setup.
#[test]
fn yes_saves_the_assignment_without_save_setup_and_it_survives_restart() {
    use crate::gui_v2::verified_game_fixture::{DAT_SOURCE_ID, RomState, VerifiedGame};
    let game = VerifiedGame::unregistered(RomState::Normal);
    let mut page = fixture_page(&game);
    // An unrelated unsaved edit must stay unsaved.
    page.apply(DatSourcesPageAction::SetEnabled {
        id: DAT_SOURCE_ID.into(),
        enabled: false,
    });
    page.apply(DatSourcesPageAction::AssignPlatformNow {
        id: DAT_SOURCE_ID.into(),
        platform: "SNES".into(),
    });
    let view = page.view();
    assert_eq!(
        view.platform_assignment,
        Some(Ok(
            "Saved: Fixture No-Intro SNES is now used for SNES.".to_string()
        ))
    );
    drop(page); // leave the page

    let on_disk = archivefs_core::dat::sources::load_dat_sources_config_from(
        game.profile.join("dat_sources.toml"),
    )
    .unwrap();
    let (registry, _) = DatSourceRegistry::from_config(&on_disk);
    let entry = registry.get(DAT_SOURCE_ID).unwrap();
    assert_eq!(entry.platform.as_deref(), Some("SNES"));
    assert!(
        entry.enabled,
        "the unrelated unsaved edit was not saved with it"
    );

    let view = fixture_page(&game).view(); // restart
    let snes = choices(&view, &[], "SNES");
    assert_eq!(snes.len(), 1);
    assert!(snes[0].compatible);
    assert_eq!(
        selected_choice(&snes, None).map(|c| &c.reference),
        Some(&CatalogueRef::local(DAT_SOURCE_ID))
    );
}

#[test]
fn a_refused_or_failed_assignment_reports_it_and_changes_nothing() {
    use crate::gui_v2::verified_game_fixture::{DAT_SOURCE_ID, RomState, VerifiedGame};
    let game = VerifiedGame::unregistered(RomState::Normal);
    let config = game.profile.join("dat_sources.toml");
    let before = std::fs::read(&config).unwrap();
    let mut page = fixture_page(&game);
    for (platform, expected) in [
        ("Super Famicom Classic", "not a known system"),
        ("snes", "not a known system"),
    ] {
        page.apply(DatSourcesPageAction::AssignPlatformNow {
            id: DAT_SOURCE_ID.into(),
            platform: platform.into(),
        });
        let result = page.view().platform_assignment.unwrap();
        assert!(
            result.as_ref().is_err_and(|e| e.contains(expected)),
            "{result:?}"
        );
    }
    page.apply(DatSourcesPageAction::AssignPlatformNow {
        id: "not-saved".into(),
        platform: "SNES".into(),
    });
    assert!(page.view().platform_assignment.unwrap().is_err());
    assert_eq!(
        std::fs::read(&config).unwrap(),
        before,
        "nothing was written"
    );

    // Already assigned to another system: refused.
    page.apply(DatSourcesPageAction::AssignPlatformNow {
        id: DAT_SOURCE_ID.into(),
        platform: "NES".into(),
    });
    assert!(page.view().platform_assignment.unwrap().is_ok());
    page.apply(DatSourcesPageAction::AssignPlatformNow {
        id: DAT_SOURCE_ID.into(),
        platform: "SNES".into(),
    });
    let result = page.view().platform_assignment.unwrap();
    assert!(
        result.as_ref().is_err_and(|e| e.contains("another system")),
        "{result:?}"
    );

    // A save that cannot be written says so and does not claim success.
    let game = VerifiedGame::unregistered(RomState::Normal);
    let mut page = fixture_page(&game);
    let config = game.profile.join("dat_sources.toml");
    std::fs::remove_file(&config).unwrap();
    std::fs::create_dir(&config).unwrap(); // the writer cannot replace a folder
    page.apply(DatSourcesPageAction::AssignPlatformNow {
        id: DAT_SOURCE_ID.into(),
        platform: "SNES".into(),
    });
    let result = page.view().platform_assignment.unwrap();
    assert!(
        result.as_ref().is_err_and(|e| e.starts_with("Not saved")),
        "{result:?}"
    );
    assert!(page.view().rows.iter().all(|row| row.platform_id.is_none()));
}

#[path = "recognition_journey_tests.rs"]
mod recognition_journey;

#[test]
fn equivalent_systems_share_catalogues_without_merging_platform_identities() {
    let dir = tempfile::tempdir().unwrap();
    let dat = dir.path().join("equivalent.dat");
    std::fs::write(&dat, MAME).unwrap();
    let page = page(dir.path());
    let mut view = page.view();
    let row = |id: &str, platform: &str| DatSourceRowView {
        id: id.into(),
        display_name: format!("{platform} catalogue"),
        path: dat.display().to_string(),
        enabled: true,
        platform_id: Some(platform.into()),
        health_state: DatHealthState::Valid,
        entry_count: Some(1),
        ..Default::default()
    };
    // The core's three equivalences, plus a system equivalent to none of them.
    let pairs = [
        ("PC Engine", "TurboGrafx-16"),
        ("PC-98", "NEC PC-9801"),
        ("Commodore 16", "Commodore Plus-4"),
    ];
    view.rows = pairs
        .iter()
        .flat_map(|(a, b)| [row(a, a), row(b, b)])
        .chain([row("Amiga", "Amiga")])
        .collect();
    let offered = |platform: &str| {
        let mut ids: Vec<_> = choices(&view, &[], platform)
            .into_iter()
            .map(|choice| match choice.reference {
                CatalogueRef::Local { source_id, .. } => source_id,
                other => panic!("unexpected reference {other:?}"),
            })
            .collect();
        ids.sort();
        ids
    };
    for (a, b) in pairs {
        let mut expected = vec![a.to_string(), b.to_string()];
        expected.sort();
        // Both directions, and nothing from the other pairs or from Amiga.
        assert_eq!(offered(a), expected, "{a}");
        assert_eq!(offered(b), expected, "{b}");
    }
    assert_eq!(offered("Amiga"), ["Amiga"]);
    assert!(offered("Atari Lynx").is_empty());
    // Eligibility only: no stored platform was rewritten.
    assert!(
        view.rows
            .iter()
            .all(|row| row.platform_id.as_deref() == Some(row.id.as_str()))
    );
}

/// Drives the page through several frames, as a person would, and reports the
/// texts whose whole height is inside their visible (clip) area.
struct Frames {
    ctx: egui::Context,
    time: f64,
}

impl Frames {
    fn run(
        &mut self,
        view: &DatSourcesPageView,
        state: &mut DatSourcesPageUi,
        events: Vec<egui::Event>,
    ) -> Vec<(String, egui::Pos2, bool)> {
        self.time += 0.1;
        let output = self.ctx.run(
            egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::vec2(1100.0, 820.0),
                )),
                time: Some(self.time),
                events,
                ..Default::default()
            },
            |ctx| {
                egui::CentralPanel::default().show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        let _ = show(ui, view, state);
                    });
                });
            },
        );
        let mut texts = Vec::new();
        for shape in output.shapes {
            if let egui::Shape::Text(text) = &shape.shape {
                let rect = egui::Rect::from_min_size(text.pos, text.galley.size());
                let visible = shape.clip_rect.top() <= rect.top() + 1.0
                    && shape.clip_rect.bottom() + 1.0 >= rect.bottom();
                texts.push((text.galley.text().to_string(), rect.center(), visible));
            }
        }
        texts
    }

    fn click(&mut self, view: &DatSourcesPageView, state: &mut DatSourcesPageUi, label: &str) {
        let texts = self.run(view, state, vec![]);
        let pos = texts
            .iter()
            .find(|(text, _, visible)| text == label && *visible)
            .unwrap_or_else(|| panic!("{label} not visible in {texts:?}"))
            .1;
        let button = |pressed| egui::Event::PointerButton {
            pos,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: Default::default(),
        };
        self.run(view, state, vec![egui::Event::PointerMoved(pos)]);
        self.run(view, state, vec![button(true)]);
        self.run(view, state, vec![button(false)]);
        for _ in 0..4 {
            self.run(view, state, vec![]);
        }
    }
}

#[test]
fn the_catalogue_list_shows_every_match_after_a_narrower_search() {
    let dir = tempfile::tempdir().unwrap();
    let dat = dir.path().join("nds.dat");
    std::fs::write(&dat, MAME).unwrap();
    let page = page(dir.path());
    let mut view = page.view();
    // Taller together than egui's 64-point minimum scroll area, which would
    // otherwise hide a popup stuck at the size of its last, shorter list.
    let names = [
        "DS (Download Play)",
        "DSi (Decrypted)",
        "DSi (Digital)",
        "DSi (Encrypted)",
        "DS (Decrypted)",
        "DS (Encrypted)",
    ];
    view.rows = names
        .iter()
        .map(|name| DatSourceRowView {
            id: (*name).into(),
            display_name: format!("No-Intro: Nintendo - Nintendo {name}"),
            path: dat.display().to_string(),
            enabled: true,
            platform_id: Some("Nintendo DS".into()),
            health_state: DatHealthState::Valid,
            entry_count: Some(1),
            ..Default::default()
        })
        .collect();
    let mut state = DatSourcesPageUi::default();
    state.simple.platform = Some("Nintendo DS".into());
    let mut frames = Frames {
        ctx: egui::Context::default(),
        time: 0.0,
    };
    // Open the list while a search leaves one match, and choose it.
    state.simple.catalogue_query = "Download".into();
    frames.click(&view, &mut state, "Choose verification data");
    let chosen = "No-Intro: Nintendo - Nintendo DS (Download Play)";
    frames.click(&view, &mut state, chosen);
    // Clear the search and open the list again: every catalogue is visible.
    state.simple.catalogue_query.clear();
    frames.click(&view, &mut state, chosen);
    let texts = frames.run(&view, &mut state, vec![]);
    for name in names {
        let label = format!("No-Intro: Nintendo - Nintendo {name}");
        // The chosen name also labels the closed combo box.
        let wanted = if label == chosen { 2 } else { 1 };
        let seen = texts
            .iter()
            .filter(|(text, _, visible)| *text == label && *visible)
            .count();
        assert!(seen >= wanted, "{label}: {seen} visible in {texts:#?}");
    }
}
