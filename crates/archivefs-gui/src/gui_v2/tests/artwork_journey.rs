//! Synthetic provider-to-Blue regressions for Job 36. No network or real profile.
use super::*;
use archivefs_core::metadata_aggregation::{self as aggregation, *};

fn evidence() -> ResolvedMetadata {
    let candidate = |value: &str, provider| MetadataCandidate {
        field: MetadataField::Developer,
        value: value.into(),
        provenance: Provenance {
            provider,
            source_class: SourceClass::ProviderCache,
            retrieved_at_unix_seconds: 0,
            detail: "synthetic saved source".into(),
            cache_path: None,
        },
    };
    aggregation::resolve(AggregationInput {
        metadata: vec![
            candidate("ES-DE Studio", Provider::EsDe),
            candidate("Alternative Studio", Provider::Romm),
        ],
        ..Default::default()
    })
}

#[test]
fn job36_blue_information_uses_resolved_values_and_explains_alternatives() {
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.simple.enabled = true;
    app.library = Arc::new(Library::new(vec![archive(
        36,
        "Synthetic artwork",
        Some("NES"),
    )]));
    let mut index = MediaIndex::default();
    index.resolved.insert(36, evidence());
    app.artwork.index = Some(Arc::new(index));
    app.router.current = Route::Game(36);
    let size = [1024.0, 600.0];
    scroll_to_text(&context, &mut app, size, "Game information");
    click_label(&context, &mut app, size, "Game information");
    let output = scroll_to_text(&context, &mut app, size, "ES-DE Studio");
    assert!(visible_text(&output, "ES-DE Studio"));
    scroll_to_text(&context, &mut app, size, "Metadata sources & alternatives");
    click_label(&context, &mut app, size, "Metadata sources & alternatives");
    let output = scroll_to_text(&context, &mut app, size, "Alternative Studio");
    assert!(visible_text(&output, "RomM"));
}

#[test]
fn job36_all_screenshots_from_selected_local_source_are_scheduled() {
    // A separate test process owns all discovery settings. Other tests keep
    // their own private HOME, even when the full suite runs concurrently.
    const CHILD: &str = "EMUWIZ_JOB36_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "gui_v2::tests::artwork_journey::job36_all_screenshots_from_selected_local_source_are_scheduled", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let home = archivefs_core::test_environment::private_home_for_fixtures();
    let root = home.join("local-provider");
    fs::create_dir_all(root.join("Data/Platforms")).unwrap();
    let shots = root.join("Images/Nintendo 64/Screenshot - Gameplay");
    fs::create_dir_all(&shots).unwrap();
    for n in 1..=3 {
        image::RgbaImage::from_pixel(16, 12, image::Rgba([n * 50, 20, 30, 255]))
            .save(shots.join(format!("Example-0{n}.png")))
            .unwrap();
    }
    let game_path = home.join("Example.z64");
    fs::write(&game_path, b"synthetic game sentinel").unwrap();
    fs::write(root.join("Data/Platforms/Nintendo 64.xml"), format!("<LaunchBox><Game><ID>lb36</ID><Platform>Nintendo 64</Platform><Title>Example</Title><ApplicationPath>{}</ApplicationPath></Game></LaunchBox>", game_path.display())).unwrap();
    let settings = archivefs_core::app_dirs::config_path("local-artwork-folders.json").unwrap();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    fs::write(
        &settings,
        serde_json::to_vec(
            &serde_json::json!({"folders":[{"path":root,"layout":"launch_box","enabled":true}]}),
        )
        .unwrap(),
    )
    .unwrap();
    let mut row = archive(36, "Example", Some("N64"));
    row.absolute_path = game_path.clone();
    let library = Library::new(vec![row]);
    let index = MediaIndex::discover(&library);
    assert_eq!(index.screenshots.get(&36).map(Vec::len), Some(3));
    assert!(
        index
            .diagnostic_for(library.game(36).unwrap())
            .unwrap()
            .contains("Local screenshot candidates: 3")
    );
    let names: Vec<_> = index.screenshots[&36]
        .iter()
        .map(|source| match source {
            Source::Local(path) => path.file_name().unwrap().to_string_lossy().into_owned(),
            Source::Remote { .. } => panic!("local gallery became remote"),
        })
        .collect();
    assert_eq!(
        names,
        ["Example-01.png", "Example-02.png", "Example-03.png"]
    );
    let original_settings = fs::read(&settings).unwrap();
    let mut disabled: serde_json::Value = serde_json::from_slice(&original_settings).unwrap();
    disabled["folders"][0]["enabled"] = false.into();
    fs::write(&settings, serde_json::to_vec(&disabled).unwrap()).unwrap();
    let disabled_index = MediaIndex::discover(&library);
    assert!(!disabled_index.screenshots.contains_key(&36));
    fs::write(&settings, original_settings).unwrap();
    assert_eq!(MediaIndex::discover(&library).screenshots[&36].len(), 3);
    assert_eq!(fs::read(game_path).unwrap(), b"synthetic game sentinel");
}

#[test]
fn a_chosen_cover_stays_while_the_same_picture_goes_from_the_other_games() {
    // A process of its own, as above: a full index build reads the profile.
    const CHILD: &str = "EMUWIZ_SHARED_COVER_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "gui_v2::tests::artwork_journey::a_chosen_cover_stays_while_the_same_picture_goes_from_the_other_games", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    use archivefs_core::metadata_engine::{
        default_engine_root, evidence::GameKey, store::MetadataStore,
    };
    let home = archivefs_core::test_environment::private_home_for_fixtures();
    let system = home.join("shared-cover/nes");
    let covers = system.join("covers");
    let shots = system.join("screenshots");
    fs::create_dir_all(&covers).unwrap();
    fs::create_dir_all(&shots).unwrap();
    let titles = ["Diveman", "Five Kids", "Gardman", "Wonder Rabbit"];
    let mut rows = Vec::new();
    for (id, title) in (1..).zip(titles) {
        let name = format!("{title} (Asia)");
        let mut row = archive(id, &name, Some("NES"));
        row.absolute_path = system.join(format!("{name}.nes"));
        fs::write(&row.absolute_path, title).unwrap();
        for (folder, red) in [(&covers, 50), (&shots, 90)] {
            image::RgbaImage::from_pixel(16, 12, image::Rgba([red, 20, 30, 255]))
                .save(folder.join(format!("{name}.png")))
                .unwrap();
        }
        rows.push(row);
    }
    let chosen = covers.join("Gardman (Asia).png");
    let game = rows[2].absolute_path.clone();
    let library = Library::new(rows);
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let build = || {
        let index = MediaIndex::discover(&library);
        let before = [1, 2, 3, 4].map(|id| index.source(id, Kind::Cover).is_some());
        let late = super::super::media_sources::late_beside_games(&index, &library, &stop);
        assert!(index.late.set(late).is_ok());
        let after = [1, 2, 3, 4].map(|id| index.source(id, Kind::Cover).is_some());
        (index, before, after)
    };
    // The folder is listed and compared by the later look.
    assert_eq!(build().2, [false; 4]);
    // The kept listing as an older version leaves it: not compared.
    let data = archivefs_core::default_database_path().unwrap();
    let kept = data.parent().unwrap().join("cache/artwork-beside-games");
    let mut made_old = 0;
    for entry in fs::read_dir(&kept).unwrap() {
        let path = entry.unwrap().path();
        let mut value: serde_json::Value =
            serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        let removed = (value.as_object_mut()).and_then(|all| all.remove("of_other_games"));
        if removed.is_some() {
            fs::write(&path, serde_json::to_vec(&value).unwrap()).unwrap();
            made_old += 1;
        }
    }
    assert_eq!(made_old, 2);
    // What "Use it anyway" stores, and the same for a screenshot.
    let store = MetadataStore::new(&default_engine_root().unwrap());
    let key = GameKey::from_path(&game);
    store
        .update(&key, |record| {
            record.set_manual_asset(AssetKind::CoverFront, &chosen, 1);
            let shot = shots.join("Gardman (Asia).png");
            record.set_manual_asset(AssetKind::Screenshot, &shot, 1);
            Ok(())
        })
        .unwrap();
    store.link_path(&game, &key).unwrap();
    // Shown by the quick index, and gone after the later look: all but the
    // chosen one. The next start has it right from the beginning.
    for before in [[true; 4], [false, false, true, false]] {
        let (index, first, after) = build();
        assert_eq!(first, before);
        assert_eq!(after, [false, false, true, false]);
        let screenshots = [1, 2, 3, 4].map(|id| index.screenshots_of(id).len());
        assert_eq!(screenshots, [0, 0, 1, 0]);
        let chosen_shot = shots.join("Gardman (Asia).png");
        assert_eq!(
            index.picture_set_aside(3, AssetKind::Screenshot),
            Some((chosen_shot.as_path(), true))
        );
        assert_eq!(
            index.picture_set_aside(3, AssetKind::CoverFront),
            Some((chosen.as_path(), true)),
            "offered for giving up"
        );
        let other = covers.join("Diveman (Asia).png");
        assert_eq!(
            index.picture_set_aside(1, AssetKind::CoverFront),
            Some((other.as_path(), false))
        );
    }
}

#[test]
fn job36_thumbnail_survives_process_restart_and_source_replacement() {
    const ROOT: &str = "EMUWIZ_JOB36_CACHE_FIXTURE";
    if let Some(root) = std::env::var_os(ROOT) {
        let root = std::path::PathBuf::from(root);
        let pixels = thumbnail::load_local(&root.join("source.png"), &root.join("cache")).unwrap();
        fs::write(
            root.join("result.json"),
            serde_json::to_vec(&serde_json::json!({
                "hit": pixels.timings.cache_hit,
                "color": pixels.image.pixels[0].to_array(),
            }))
            .unwrap(),
        )
        .unwrap();
        return;
    }
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    let source = root.join("source.png");
    let save = |color| {
        image::RgbaImage::from_pixel(24, 32, image::Rgba(color))
            .save(&source)
            .unwrap()
    };
    save([200, 30, 40, 255]);
    let original = fs::read(&source).unwrap();
    let run = || {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "gui_v2::tests::artwork_journey::job36_thumbnail_survives_process_restart_and_source_replacement"])
            .env(ROOT, root).output().unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice::<serde_json::Value>(&fs::read(root.join("result.json")).unwrap())
            .unwrap()
    };
    assert_eq!(run()["hit"], false);
    let second = run();
    assert_eq!(second["hit"], true);
    assert_eq!(second["color"], serde_json::json!([200, 30, 40, 255]));
    assert_eq!(fs::read(&source).unwrap(), original);
    save([20, 210, 40, 255]);
    let changed = run();
    assert_eq!(changed["hit"], false);
    assert_eq!(changed["color"], serde_json::json!([20, 210, 40, 255]));
    assert_eq!(run()["hit"], true);
    fs::remove_file(source).unwrap();
    assert!(thumbnail::load_local(&root.join("source.png"), &root.join("cache")).is_err());
}

#[test]
fn job36_source_controls_cannot_save_a_change_that_misses_an_active_refresh() {
    const CHILD: &str = "EMUWIZ_JOB36_SOURCE_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "gui_v2::tests::artwork_journey::job36_source_controls_cannot_save_a_change_that_misses_an_active_refresh", "--nocapture"])
            .env(CHILD, "1").output().unwrap();
        assert!(
            output.status.success(),
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    }
    let home = archivefs_core::test_environment::private_home_for_fixtures();
    let source = home.join("esde-source");
    fs::create_dir_all(source.join("gamelists/n64")).unwrap();
    fs::create_dir_all(source.join("downloaded_media")).unwrap();
    let settings = archivefs_core::app_dirs::config_path("local-artwork-folders.json").unwrap();
    fs::create_dir_all(settings.parent().unwrap()).unwrap();
    let original = serde_json::to_vec(
        &serde_json::json!({"folders":[{"path":source,"layout":"es_de","enabled":true}]}),
    )
    .unwrap();
    fs::write(&settings, &original).unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.simple.enabled = true;
    app.artwork.index_loading = true;
    app.router.current = Route::Section(Section::Artwork);
    let size = [1024.0, 600.0];
    scroll_to_text(&context, &mut app, size, "Enabled");
    click_label(&context, &mut app, size, "Enabled");
    assert_eq!(
        fs::read(settings).unwrap(),
        original,
        "busy controls must not persist an unrefreshed source change"
    );
}

#[test]
fn job36_numbered_image_never_overrides_an_exact_sibling_title() {
    use archivefs_core::identity_source::launchbox_local::discover_launchbox_local;
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path();
    fs::create_dir_all(root.join("Data/Platforms")).unwrap();
    let shots = root.join("Images/Nintendo 64/Screenshot - Gameplay");
    fs::create_dir_all(&shots).unwrap();
    let image = shots.join("Example-02.png");
    image::RgbaImage::from_pixel(8, 8, image::Rgba([40, 80, 120, 255]))
        .save(&image)
        .unwrap();
    fs::write(root.join("Data/Platforms/Nintendo 64.xml"), br#"<LaunchBox>
        <Game><ID>a</ID><Platform>Nintendo 64</Platform><Title>Example</Title><ApplicationPath>/games/a.z64</ApplicationPath></Game>
        <Game><ID>b</ID><Platform>Nintendo 64</Platform><Title>Example-02</Title><ApplicationPath>/games/b.z64</ApplicationPath></Game>
        </LaunchBox>"#).unwrap();
    let index = discover_launchbox_local(root, 1).unwrap();
    let first = index
        .lookup(None, Some(Path::new("/games/a.z64")), Some("N64"), None)
        .unwrap();
    let second = index
        .lookup(None, Some(Path::new("/games/b.z64")), Some("N64"), None)
        .unwrap();
    assert!(!first.game.media.iter().any(|media| media.path == image));
    assert!(second.game.media.iter().any(|media| media.path == image));
}

#[test]
fn job36_complete_gallery_keeps_the_details_side_column_inside_the_viewport() {
    let directory = tempfile::tempdir().unwrap();
    let context = egui::Context::default();
    let mut app = fixture(&context);
    app.simple.enabled = true;
    context.style_mut(|style| style.debug.warn_if_rect_changes_id = false);
    app.library = Arc::new(Library::new(vec![archive(
        36,
        "Synthetic gallery",
        Some("N64"),
    )]));
    app.artwork = Artwork::with_indexer(
        context.clone(),
        Some(directory.path().join("cache")),
        Arc::new(|_| MediaIndex::default()),
    );
    let mut index = MediaIndex::default();
    let mut gallery = Vec::new();
    for ordinal in 0..3 {
        let path = directory.path().join(format!("shot{ordinal}.png"));
        image::RgbaImage::from_pixel(24, 18, image::Rgba([30, 60, 90, 255]))
            .save(&path)
            .unwrap();
        gallery.push(Source::Local(path));
    }
    index.screenshots.insert(36, gallery);
    app.artwork.index = Some(Arc::new(index));
    app.screenshots = true;
    app.router.current = Route::Game(36);
    let size = [1440.0, 1000.0];
    frame(&context, &mut app, size);
    let output = frame(&context, &mut app, size);
    let heading = text_bounds(&output, "Can I play it?")[0];
    assert!(
        heading.min.x <= size[0] - 340.0,
        "gallery pushed the 360px side card out of the viewport: {heading:?}"
    );
}

#[test]
fn job36_details_entry_remains_visible_in_a_compact_selected_game_card() {
    use super::super::launch_readiness_summary as readiness;
    let context = egui::Context::default();
    readable_style(&context);
    let view = readiness::CompactReadiness {
        badge: "Emulator needed",
        tone: readiness::ReadinessPresentationState::NeedsEmulator,
        spinner: false,
        reason: "Synthetic local game has no configured emulator.".into(),
        headline: "Emulator needed".into(),
        play_enabled: false,
        fix: Some(readiness::ReadinessAction::SetUpEmulator),
        pending: false,
        more_findings: 0,
        held_actions: Vec::new(),
    };
    let output = context.run(
        egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(620.0, 480.0),
            )),
            ..Default::default()
        },
        |context| {
            egui::CentralPanel::default().show(context, |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(320.0, 400.0),
                    egui::Layout::top_down(egui::Align::Min),
                    |ui| {
                        ui.set_clip_rect(ui.max_rect().intersect(ui.clip_rect()));
                        readiness::show_compact(ui, &view, 320.0, 3, Some("Game details"));
                    },
                );
            });
        },
    );
    assert!(
        visible_text(&output, "Game details"),
        "the entry to artwork details is clipped in the compact card"
    );
    assert!(visible_text(&output, "Set up emulator"));
}

#[test]
fn job36_narrow_browse_filters_do_not_overlap_the_entry_controls() {
    for query in ["", "Example"] {
        let context = egui::Context::default();
        let mut app = fixture(&context);
        app.simple.enabled = true;
        app.library = Arc::new(Library::new(vec![archive(36, "Example", Some("N64"))]));
        app.artwork.index = Some(Arc::new(MediaIndex::default()));
        app.filter.search = query.into();
        app.router.current = Route::BrowsePlay;
        context.style_mut(|style| style.debug.warn_if_rect_changes_id = false);
        let size = [620.0, 480.0];
        frame(&context, &mut app, size);
        let output = frame(&context, &mut app, size);
        // At this width the four readiness views are one dropdown.
        let attention = text_bounds(&output, "All")[0];
        let grid = text_bounds(&output, "Grid")[0];
        assert!(
            visible_text(&output, "All"),
            "readiness filter clipped for {query:?}"
        );
        assert!(
            !attention.intersects(grid),
            "readiness filter overlaps Grid for {query:?}: {attention:?} {grid:?}"
        );
    }
}

/// #303 follow-up: when the artwork index worker has stopped for good, every
/// surface that prepares artwork on demand asks once. It must not re-queue
/// the index on every frame (advancing the generation and clearing every
/// held picture), add an activity job each frame, or report the dead worker
/// as "Artwork locations checked".
#[test]
fn a_stopped_artwork_indexer_is_asked_once_from_every_artwork_surface() {
    use super::super::activity::Phase;
    let surfaces = [
        ("Game Library", Route::BrowsePlay, false),
        ("Surprise Me", Route::BrowsePlay, true),
        ("Game Details", Route::Game(1), false),
        ("Museum", Route::Section(Section::Museum), false),
        ("Artwork", Route::Section(Section::Artwork), false),
    ];
    let size = [1280.0, 820.0];
    for (name, route, surprise) in surfaces {
        let context = egui::Context::default();
        let directory = tempfile::tempdir().unwrap();
        let (mut app, calls) = startup_fixture(&context, directory.path(), Duration::ZERO);
        app.artwork.stop_index_worker_for_test();
        app.router.current = route;
        if surprise {
            app.simple.enabled = true;
            app.browse_play.surprise = crate::gui_v2::surprise_me::SurpriseState::with_seed(7);
            app.open_surprise_me();
        }
        let generation = app.artwork.generation;
        app.poll(&context);
        frame(&context, &mut app, size);
        assert_eq!(
            app.artwork.generation,
            generation + 1,
            "{name}: showing artwork asks for the index once"
        );

        // A picture already on show must survive the following frames.
        let held = app.artwork.key(2, Kind::Cover);
        app.artwork.pictures.insert(held, Picture::Missing);
        let mut output = frame(&context, &mut app, size);
        for _ in 0..5 {
            app.poll(&context);
            output = frame(&context, &mut app, size);
        }
        assert_eq!(
            app.artwork.generation,
            generation + 1,
            "{name}: the index was re-queued on every frame"
        );
        // Nothing claims artwork is still being prepared or looked for.
        let shown = text(&output);
        for stale in ["Preparing artwork…", "Looking for screenshots…"] {
            assert!(
                !shown.iter().any(|value| value == stale),
                "{name}: {stale:?} in {shown:?}"
            );
        }
        if matches!(name, "Game Library" | "Surprise Me") {
            assert!(
                shown.iter().any(|value| value == "Pictures unavailable"),
                "{name}: {shown:?}"
            );
        }
        // The pages about artwork say why nothing is shown.
        if matches!(name, "Museum" | "Artwork" | "Game Details") {
            assert!(
                text(&output)
                    .iter()
                    .any(|value| value == super::super::ARTWORK_STOPPED),
                "{name}: {:?}",
                text(&output)
            );
        }
        assert!(
            app.artwork.pictures.contains_key(&held),
            "{name}: re-queuing cleared pictures"
        );
        assert!(!app.artwork.index_loading, "{name}");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "{name}: no index was built"
        );
        // Only artwork-index entries: a page may add its own unrelated job.
        let artwork_jobs: Vec<_> = app
            .activity
            .jobs
            .values()
            .filter(|job| {
                matches!(
                    job.title.as_str(),
                    "Preparing artwork" | "Refreshing metadata and artwork"
                )
            })
            .collect();
        assert_eq!(
            artwork_jobs.len(),
            1,
            "{name}: one activity entry, not one per frame"
        );
        assert_eq!(
            artwork_jobs[0].phase,
            Phase::Failed,
            "{name}: a stopped worker is not 'Artwork locations checked': {:?}",
            artwork_jobs[0].summary
        );
    }
}

/// Ordinary preparing, refresh and library reload still build the index,
/// each once, and finish their activity entry as checked.
#[test]
fn a_healthy_artwork_indexer_still_prepares_refreshes_and_reloads() {
    use super::super::activity::Phase;
    let context = egui::Context::default();
    let directory = tempfile::tempdir().unwrap();
    let (mut app, calls) = startup_fixture(&context, directory.path(), Duration::ZERO);
    app.router.current = Route::BrowsePlay;
    let size = [1280.0, 820.0];
    let settle = |app: &mut App| {
        pump_until(&context, app, size, |app| {
            app.artwork.index.is_some() && app.index_job.is_none()
        });
        assert!(app.artwork.index.is_some(), "the index was never built");
    };
    frame(&context, &mut app, size);
    settle(&mut app);
    assert_eq!(calls.load(Ordering::SeqCst), 1);

    app.refresh_artwork_index();
    settle(&mut app);
    assert_eq!(calls.load(Ordering::SeqCst), 2);

    // What a completed library load does to the artwork state.
    app.artwork.index = None;
    app.artwork.index_loading = false;
    app.index_job = None;
    frame(&context, &mut app, size);
    settle(&mut app);
    assert_eq!(calls.load(Ordering::SeqCst), 3);
    assert!(!app.artwork.index_unavailable());
    assert_eq!(app.activity.jobs.len(), 3);
    assert!(
        app.activity
            .jobs
            .values()
            .all(|job| job.phase == Phase::Complete)
    );
}
