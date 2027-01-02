use super::*;
use std::fs;
use zip::ZipWriter;
use zip::write::SimpleFileOptions;

fn list(name: &str, version: &str, author: &str, games: usize) -> String {
    let games: String = (0..games)
        .map(|n| {
            format!(
                "<game name=\"G{n}\"><rom name=\"g{n}.bin\" size=\"4\" crc=\"0000000{n}\"/></game>"
            )
        })
        .collect();
    format!(
        "<?xml version=\"1.0\"?><datafile><header><name>{name}</name><version>{version}</version>\
         <author>{author}</author></header>{games}</datafile>"
    )
}

fn redump(name: &str, version: &str) -> String {
    list(name, version, "redump.info", 2)
}

struct Bench {
    folder: tempfile::TempDir,
    registry: DatSourceRegistry,
    owned: BTreeSet<String>,
}

impl Bench {
    fn new() -> Self {
        Self {
            folder: tempfile::tempdir().unwrap(),
            registry: DatSourceRegistry::default(),
            owned: BTreeSet::new(),
        }
    }

    fn folder_of(&self, name: &str, files: &[(&str, String)]) -> PathBuf {
        let folder = self.folder.path().join(name);
        for (file, text) in files {
            let path = folder.join(file);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        }
        folder
    }

    fn zip_of(&self, name: &str, files: &[(&str, String)]) -> PathBuf {
        let path = self.folder.path().join(name);
        let mut zip = ZipWriter::new(fs::File::create(&path).unwrap());
        for (file, text) in files {
            zip.start_file(*file, SimpleFileOptions::default()).unwrap();
            zip.write_all(text.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
        path
    }

    fn read(&self, source: &Path) -> ListsRead {
        let root = self.folder.path().join("store");
        read_lists(source, &root, &self.registry, &self.owned).unwrap()
    }

    fn import(&mut self, batch: &str, source: &Path) -> ListsRead {
        let read = self.read(source);
        enter(&mut self.registry, &read.lists, batch, 1, source).unwrap();
        read
    }
}

#[test]
fn a_folder_and_a_zip_give_each_list_its_own_entry() {
    let files = [
        (
            "Discs/a.dat",
            redump("Sony - PlayStation", "2026-12-01 01-02-03"),
        ),
        ("b.dat", redump("Sega - Dreamcast", "2026-12-01 01-02-03")),
        ("notes.txt", "nothing".to_string()),
    ];
    for zipped in [false, true] {
        let mut bench = Bench::new();
        let source = if zipped {
            bench.zip_of("Some other name.zip", &files)
        } else {
            bench.folder_of("Some other name", &files)
        };
        let read = bench.import("1", &source);
        assert_eq!(read.report.imported.len(), 2, "{:?}", read.report);
        assert_eq!(bench.registry.entries().len(), 2);
        for entry in bench.registry.entries() {
            assert_eq!(entry.kind, DatSourceKind::File);
            assert!(entry.enabled && entry.path.is_file());
            assert!(entry.display_name.starts_with("Redump: S"));
            assert!(!entry.display_name.contains("other name"));
        }
        let origins: Vec<_> = bench
            .registry
            .entries()
            .iter()
            .filter_map(|entry| entry.origin.clone())
            .collect();
        assert!(
            origins.iter().any(|from| from.ends_with("Discs/a.dat")),
            "{origins:?}"
        );
        // What was chosen is as it was.
        assert!(source.exists());
    }
}

#[test]
fn the_same_again_is_unchanged_and_a_newer_one_takes_over_with_a_way_back() {
    let mut bench = Bench::new();
    let old = bench.folder_of(
        "old",
        &[("a.dat", redump("Sony - PlayStation", "2026-12-01 01-02-03"))],
    );
    bench.import("1", &old);
    let id = bench.registry.entries()[0].id.clone();
    let before = bench.registry.entries()[0].path.clone();
    let again = bench.import("2", &old);
    assert_eq!(again.report.unchanged, ["Sony - PlayStation"]);
    assert!(again.lists.is_empty());

    let entry = bench.registry.get_mut(&id).unwrap();
    entry.enabled = false;
    entry.set_platform_by_person(Some("psx".into()));
    let new = bench.zip_of(
        "new.zip",
        &[("x.dat", redump("Sony - PlayStation", "2027-01-01 21-40-57"))],
    );
    let read = bench.import("3", &new);
    assert_eq!(read.report.updated, ["Sony - PlayStation"]);
    assert_eq!(bench.registry.entries().len(), 1);
    let entry = &bench.registry.entries()[0];
    assert_ne!(entry.path, before);
    assert!(!entry.enabled, "switched off by the person, and stays so");
    assert!(entry.platform_chosen_by_person);
    assert!(before.is_file(), "the earlier revision is kept");

    let older = bench.import("4", &old);
    assert_eq!(older.report.kept.len(), 1, "{:?}", older.report);

    let removals = bench.registry.removals();
    assert!(removals[0].is_replacement());
    assert_eq!(bench.registry.undo_removal(&removals[0].batch), 1);
    assert_eq!(bench.registry.entries().len(), 1);
    assert_eq!(bench.registry.entries()[0].path, before);
}

#[test]
fn a_damaged_an_empty_and_an_unknown_list_are_named_and_the_rest_goes_in() {
    let mut bench = Bench::new();
    let good = redump("Sony - PlayStation", "2026-12-01 01-02-03");
    let files = [
        ("broken.dat", good[..good.len() / 2].to_string()),
        ("text.dat", "not a catalogue".to_string()),
        ("empty.dat", list("Sega - Dreamcast", "1", "redump.info", 0)),
        ("odd.dat", redump("Quibblefax Z9", "2026-12-01 01-02-03")),
        ("good.dat", good.clone()),
        ("other.xml", "<settings/>".to_string()),
    ];
    let source = bench.zip_of("mixed.zip", &files);
    let report = bench.import("1", &source).report;
    assert_eq!(report.imported, ["Quibblefax Z9", "Sony - PlayStation"]);
    assert_eq!(report.invalid.len(), 3, "{report:?}");
}

#[test]
fn a_list_of_a_system_the_library_lacks_is_left_off() {
    let mut bench = Bench::new();
    bench.owned = ["psx".to_string()].into();
    let source = bench.folder_of(
        "lists",
        &[
            ("a.dat", redump("Sony - PlayStation", "2026-12-01 01-02-03")),
            ("b.dat", redump("Sega - Dreamcast", "2026-12-01 01-02-03")),
        ],
    );
    let read = bench.import("1", &source);
    let on: Vec<_> = read
        .lists
        .iter()
        .map(|one| (&*one.name, one.wanted))
        .collect();
    assert_eq!(
        on,
        [
            ("Redump: Sega - Dreamcast", false),
            ("Redump: Sony - PlayStation", true)
        ]
    );
    assert!(wanted_by_name(
        "Redump: Sega - Dreamcast",
        &["dreamcast".to_string()].into()
    ));
}

#[test]
fn no_intro_lists_are_left_to_their_own_import() {
    let bench = Bench::new();
    let source = bench.folder_of(
        "lists",
        &[
            (
                "a.dat",
                list("Nintendo - Game Boy", "20260101-000000", "No-Intro", 1),
            ),
            ("b.dat", redump("Sony - PlayStation", "2026-12-01 01-02-03")),
        ],
    );
    let read = bench.read(&source);
    assert_eq!(
        (read.no_intro, read.lists.len()),
        (1, 1),
        "{:?}",
        read.report
    );
}

#[test]
fn a_path_that_leads_out_of_the_zip_refuses_it() {
    let bench = Bench::new();
    let source = bench.zip_of(
        "bad.zip",
        &[(
            "../a.dat",
            redump("Sony - PlayStation", "2026-12-01 01-02-03"),
        )],
    );
    let root = bench.folder.path().join("store");
    assert!(read_lists(&source, &root, &bench.registry, &bench.owned).is_err());
    assert!(!root.exists());
}

#[test]
fn dates_are_compared_with_dates_only() {
    use Ordering::*;
    for (one, other, is) in [
        ("2027-01-01 21-40-57", "2026.11.14", Some(Greater)),
        ("2026.11.14", "2026-11-14 01-02-03", Some(Equal)),
        ("20261231-024217", "20261230-024217", Some(Greater)),
        ("20261231-024217", "#408 + x002", None),
        ("0.9", "0.10", Some(Less)),
        ("final", "draft", None),
    ] {
        assert_eq!(compare_revisions(one, other), is, "{one} / {other}");
    }
}

/// The mirror's copy does not say it is Redump's. The person's own list takes
/// its place, and the mirror's only comes back when it is really newer.
#[test]
fn the_mirrors_list_is_replaced_and_returns_only_when_newer() {
    let mut bench = Bench::new();
    let mirror = |name: &str, version: &str| {
        let text = format!(
            "clrmamepro (\n\tname \"Sony - PlayStation\"\n\tversion \"{version}\"\n)\n\ngame (\n\
             \tname \"One\"\n\trom ( name \"one.bin\" size 4 crc 11111111 )\n)\n"
        );
        let path = bench.folder.path().join(name);
        fs::write(&path, text).unwrap();
        path
    };
    let (old, newer) = (
        mirror("old.dat", "2026.11.14"),
        mirror("new.dat", "2027.02.01"),
    );
    let mut entry = DatSourceEntry::new(
        "mirror".into(),
        "Sony - PlayStation".into(),
        old.clone(),
        DatSourceKind::File,
    );
    entry.origin = Some("Redump, from libretro-database".into());
    let (report, _) = validate_dat_source(&entry, DatLimits::default());
    entry.set_health(report.to_health(&old, DatSourceKind::File));
    bench.registry.add(entry).unwrap();
    let source = bench.folder_of(
        "lists",
        &[("a.dat", redump("Sony - PlayStation", "2027-01-01 21-40-57"))],
    );
    let read = bench.import("1", &source);
    assert_eq!(read.report.updated.len(), 1, "{:?}", read.report);
    // Its one game is in none of the newer list, and stays by its own date.
    assert_eq!(bench.registry.entries().len(), 2);
    assert_eq!(read.report.older.len(), 1, "{:?}", read.report);
    assert!(read.report.older[0].1.starts_with("2026.11.14"));
    assert!(has_it_as_new(&bench.registry, &old));
    assert!(!has_it_as_new(&bench.registry, &newer));
}

/// The names of all the lists Redump publishes, and the ones no system is
/// known for: they are reported by name.
#[test]
fn redumps_lists_are_recognised_by_their_names() {
    let unknown: Vec<_> = include_str!("redump_names.txt")
        .lines()
        .filter(|name| !name.starts_with("Arcade - "))
        .filter(|name| {
            let known = recognise_catalogue(Some(name), Some(DatEcosystem::Redump));
            matches!(known, CatalogueRecognition::NotRecognised { .. })
        })
        .collect();
    assert_eq!(
        unknown,
        [
            "Apple - Pippin",
            "Atari - Jaguar CD Interactive Multimedia System",
            "Bandai - Playdia Quick Interactive System",
            "Commodore - Amiga CD",
            "Handheld - Apple - Newton",
            "Handheld - Cybiko",
            "Handheld - Mattel - Fisher-Price iXL",
            "Handheld - Microsoft - Pocket PC",
            "Handheld - Psion",
            "Handheld - Sharp - Zaurus",
            "Handheld - Symbian",
            "Handheld - Texas Instruments - TI series",
            "Hasbro - VideoNow",
            "Hasbro - VideoNow Color",
            "Hasbro - VideoNow Jr.",
            "Hasbro - VideoNow XP",
            "Hasbro - iON Educational Gaming System",
            "Mattel - HyperScan",
            "Memorex - Visual Information System",
            "Microsoft - Xbox One",
            "Microsoft - Xbox Series X",
            "Navisoft - Naviken",
            "Panasonic - M2",
            "Playmaji - Polymega",
            "SGI - Indigo series",
            "Sega - Prologue 21 Multimedia Karaoke System",
            "Sony - Electronic Book",
            "Sony - PlayStation 5",
            "Sun Microsystems - Ultra",
            "Tomy - Kiss-Site",
            "VTech - V.Flash & V.Smile Pro",
            "ZAPiT Games - Game Wave Family Entertainment System",
        ]
    );
    let of_no_use: Vec<_> = include_str!("redump_names.txt")
        .lines()
        .filter(|name| why_not_supported(name, Some(DatEcosystem::Redump)).is_some())
        .collect();
    assert_eq!(
        of_no_use,
        [
            "Audio CD",
            "BD-Video",
            "DVD-Video",
            "Datel - PlayStation Cheat Device Updates",
            "Enhanced CD",
            "HD DVD-Video",
            "MP3 Audio Disc",
            "Photo CD",
            "Video CD",
        ]
    );
}

/// Redump's discs of arcade boards never stand beside MAME's list, which
/// names the games of Arcade.
#[test]
fn mames_list_stays_the_only_one_for_arcade() {
    use crate::dat::catalogue_selection::resolve_catalogue_for_platform;
    use crate::dat::managed_sources::ManagedDatSources;
    let boards: Vec<_> = include_str!("redump_names.txt")
        .lines()
        .filter(|name| name.starts_with("Arcade - "))
        .collect();
    assert_eq!(boards.len(), 36);
    let mut bench = Bench::new();
    let path = bench.folder.path().join("mame.dat");
    let mame = "<?xml version=\"1.0\"?><mame build=\"0.174\"><machine name=\"pacman\">\
                <description>Pac-Man</description><rom name=\"a\" size=\"4\" \
                crc=\"00000001\" sha1=\"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\"/></machine></mame>";
    fs::write(&path, mame).unwrap();
    let mut entry = DatSourceEntry::new("mame".into(), "MAME".into(), path, DatSourceKind::File);
    entry.platform = Some("Arcade".into());
    bench.registry.add(entry).unwrap();
    let files: Vec<_> = boards
        .iter()
        .map(|name| (*name, redump(name, "2026-12-01 01-02-03")))
        .collect();
    let files: Vec<_> = files
        .iter()
        .enumerate()
        .map(|(n, (_, text))| (format!("{n}.dat"), text.clone()))
        .collect();
    let files: Vec<_> = files.iter().map(|(n, text)| (&**n, text.clone())).collect();
    let source = bench.folder_of("boards", &files);
    let read = bench.import("1", &source);
    assert_eq!(read.report.imported.len(), 36);
    let entry = bench.registry.get_mut("mame").unwrap();
    let (report, _) = validate_dat_source(entry, DatLimits::default());
    let health = report.to_health(&entry.path, DatSourceKind::File);
    entry.set_health(health);
    let resolved = resolve_catalogue_for_platform(
        "Arcade",
        CatalogueInventoryInputs {
            local_registry: &bench.registry,
            managed_sources: &ManagedDatSources::default(),
            managed_root: Path::new("/nonexistent"),
            limits: DatLimits::default(),
        },
    );
    let shown = format!("{resolved:?}");
    assert!(resolved.is_ok(), "{shown}");
    assert!(!shown.contains("Redump"), "{shown}");
}

fn used(bench: &Bench) -> Use {
    let ids = bench.registry.entries().iter().map(|e| e.id.clone());
    how_used(
        CatalogueInventoryInputs {
            local_registry: &bench.registry,
            managed_sources: &crate::dat::managed_sources::ManagedDatSources::default(),
            managed_root: Path::new("/nonexistent"),
            limits: DatLimits::default(),
        },
        &ids.collect(),
    )
}

/// EmuWiz's own list and the person's often have the same name. Both are asked,
/// so the import must not say that one of them is not used.
#[test]
fn a_list_with_the_name_of_another_is_said_to_be_used() {
    use crate::dat::managed_sources::ManagedDatSources;
    use crate::dat::updates::{
        ManagedDatSnapshot, ManagedDatSourceDescriptor, ManagedDatState, ManagedDatUpdatePolicy,
        RedumpGameSystem, save_managed_dat_state,
    };
    let mut bench = Bench::new();
    let text = redump("Sony - PlayStation", "2026-12-01 01-02-03")
        .replace("crc=", &format!("sha1=\"{}\" crc=", "a".repeat(40)));
    let source = bench.folder_of("redump", &[("list.dat", text.clone())]);
    bench.import("1", &source);

    // EmuWiz's own.
    let own = ManagedDatSourceDescriptor::redump_games(RedumpGameSystem::PlayStation).unwrap();
    let sha: String = Sha256::digest(text.as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let state = ManagedDatState::new(&own, ManagedDatSnapshot::new(sha.clone()).unwrap()).unwrap();
    let root = bench.folder.path().join("managed");
    let objects = root
        .join(state.source_id.storage_relative_path())
        .join("objects");
    fs::create_dir_all(&objects).unwrap();
    fs::write(objects.join(&sha), &text).unwrap();
    save_managed_dat_state(&root, &state).unwrap();
    let mut managed = ManagedDatSources::default();
    managed
        .add_redump_games(
            RedumpGameSystem::PlayStation,
            ManagedDatUpdatePolicy::Manual,
        )
        .unwrap();

    let id = bench.registry.entries()[0].id.clone();
    bench.registry.get_mut(&id).unwrap().display_name = state.authoritative_name.clone();
    // And a second one of the person's with that name.
    let mut twin = bench.registry.get(&id).unwrap().clone();
    twin.id = "twin".into();
    let file = bench.folder.path().join("twin.dat");
    fs::write(&file, &text).unwrap();
    twin.path = file;
    let (report, _) = validate_dat_source(&twin, DatLimits::default());
    twin.set_health(report.to_health(&twin.path, DatSourceKind::File));
    bench.registry.add(twin).unwrap();

    let inputs = CatalogueInventoryInputs {
        local_registry: &bench.registry,
        managed_sources: &managed,
        managed_root: &root,
        limits: DatLimits::default(),
    };
    let asked = &consulted_lists(inputs).systems["PSX"].asked;
    assert_eq!(asked.len(), 3, "{asked:?}");
    let found = how_used(inputs, &[id, "twin".to_string()].into());
    assert_eq!(found.used, 2, "{found:?}");
    assert!(found.not_used.is_empty(), "{found:?}");
}

/// As Redump hands them out: one ZIP per list, all in one folder. They are in
/// the set identification asks as soon as they are entered.
#[test]
fn a_folder_of_zips_with_one_list_each_is_used_at_once() {
    let mut bench = Bench::new();
    let folder = bench.folder.path().join("redump");
    fs::create_dir_all(&folder).unwrap();
    for (n, name) in [
        "Sony - PlayStation",
        "Sega - Mega CD & Sega CD",
        "Hasbro - VideoNow",
        "IBM - PC compatible",
    ]
    .iter()
    .enumerate()
    {
        // With SHA-1, as Redump's are: lists without are not asked alone.
        let name = name.replace('&', "&amp;");
        let text = redump(&name, "2026-12-01 01-02-03")
            .replace("crc=", &format!("sha1=\"{}\" crc=", "a".repeat(40)));
        bench.zip_of(&format!("redump/{n}.zip"), &[("list.dat", text)]);
    }
    fs::write(folder.join("broken.zip"), "no zip").unwrap();
    let read = bench.import("1", &folder);
    assert_eq!(read.report.imported.len(), 4, "{:?}", read.report);
    assert_eq!(read.report.invalid.len(), 1, "{:?}", read.report);
    let found = used(&bench);
    assert_eq!(found.used, 2, "{found:?}");
    assert_eq!(found.waiting.len(), 1, "{found:?}");
    assert_eq!(found.not_used.len(), 1, "{found:?}");
    assert!(found.not_used[0].1.starts_with("No system known"));
    let systems: BTreeSet<_> = bench
        .registry
        .entries()
        .iter()
        .filter_map(|entry| entry.platform.as_deref())
        .collect();
    assert_eq!(systems, ["PSX", "Sega CD"].into());

    // The same again changes nothing at all.
    let before = bench.registry.clone();
    let again = bench.import("2", &folder);
    assert_eq!(again.report.unchanged.len(), 4, "{:?}", again.report);
    assert!(again.lists.is_empty());
    assert_eq!(bench.registry, before);
}

#[test]
fn equal_dates_are_settled_by_what_the_lists_name() {
    let date = "2026-12-01 01-02-03";
    let of = |games| list("Sony - PlayStation", date, "redump.info", games);
    for (first, second, updated, unchanged, kept) in [
        (of(2), of(3), 1, 0, 0),
        (of(3), of(2), 0, 1, 0),
        (of(2), format!("{}\n", of(2)), 0, 1, 0),
        (of(2), of(2).replace("00000001", "000000ff"), 0, 0, 1),
    ] {
        let mut bench = Bench::new();
        let one = bench.folder_of("one", &[("a.dat", first)]);
        let two = bench.folder_of("two", &[("a.dat", second)]);
        bench.import("1", &one);
        let report = bench.import("2", &two).report;
        assert_eq!(
            (
                report.updated.len(),
                report.unchanged.len(),
                report.kept.len()
            ),
            (updated, unchanged, kept),
            "{report:?}"
        );
    }
}

/// Cut off right after a game, a list reads without an error.
#[test]
fn a_newer_list_that_was_cut_off_never_replaces_a_whole_one() {
    let mut bench = Bench::new();
    let old = bench.folder_of(
        "old",
        &[("a.dat", redump("Sony - PlayStation", "2026-12-01"))],
    );
    bench.import("1", &old);
    let before = bench.registry.clone();
    let whole = redump("Sony - PlayStation", "2027-01-01");
    let cut = whole.find("</game>").unwrap() + "</game>".len();
    let new = bench.folder_of("new", &[("a.dat", whole[..cut].to_string())]);
    let report = bench.import("2", &new).report;
    assert_eq!(report.invalid.len(), 1, "{report:?}");
    assert_eq!(bench.registry, before);
}

/// A drive that is away proves nothing about the list on it.
#[test]
fn a_list_that_cannot_be_read_just_now_is_not_replaced() {
    let mut bench = Bench::new();
    let old = bench.folder_of(
        "old",
        &[("a.dat", redump("Sony - PlayStation", "2027-01-01"))],
    );
    bench.import("1", &old);
    let id = bench.registry.entries()[0].id.clone();
    let here = bench.registry.entries()[0].path.clone();
    let older = bench.folder_of(
        "older",
        &[("a.dat", redump("Sony - PlayStation", "2026-12-01"))],
    );

    let away = bench.folder.path().join("away/a.dat");
    bench.registry.get_mut(&id).unwrap().path = away.clone();
    let report = bench.import("2", &older).report;
    assert_eq!(
        (report.kept.len(), report.updated.len()),
        (1, 0),
        "{report:?}"
    );
    assert_eq!(bench.registry.get(&id).unwrap().path, away);

    // Its folder is there and the file is not: it is gone.
    bench.registry.get_mut(&id).unwrap().path = here.with_file_name("gone");
    let report = bench.import("3", &older).report;
    assert_eq!(report.updated.len(), 1, "{report:?}");
}

/// What a newer list dropped stays in use by the older revision's date; the
/// same again changes nothing, a still newer list leaves what was left
/// before, and Undo puts the earlier list back alone.
#[test]
fn what_a_newer_list_dropped_stays_beside_it() {
    let text = |version: &str, games: &[&str]| {
        let games: String = games
            .iter()
            .map(|game| {
                let sum = game.repeat(40);
                format!("<game name=\"{game}\"><rom name=\"{game}.bin\" size=\"4\" sha1=\"{sum}\"/></game>\n")
            })
            .collect();
        format!(
            "<?xml version=\"1.0\"?><datafile><header><name>Sony - PlayStation</name>\
             <version>{version}</version><author>redump.info</author></header>\n{games}</datafile>"
        )
    };
    let mut bench = Bench::new();
    let import = |bench: &mut Bench, batch: &str, list: String| {
        let source = bench.folder_of(batch, &[("a.dat", list)]);
        bench.import(batch, &source)
    };
    let in_use = |bench: &Bench| -> Vec<(String, Vec<String>)> {
        bench
            .registry
            .entries()
            .iter()
            .map(|entry| {
                assert!(entry.enabled);
                assert_eq!(
                    entry.platform.as_deref(),
                    bench.registry.entries()[0].platform.as_deref()
                );
                let parsed = crate::dat::parsers::parse_dat_file(&entry.path, DatLimits::default());
                let parsed = parsed.unwrap().dat;
                let games = parsed.games.into_iter().map(|game| game.name).collect();
                (parsed.source.version.unwrap(), games)
            })
            .collect()
    };
    let list = |version: &str, games: &[&str]| {
        let games = games
            .iter()
            .map(|game| game.to_string())
            .collect::<Vec<_>>();
        (version.to_string(), games)
    };
    bench.owned.insert("PlayStation".into());
    import(&mut bench, "1", text("2026-12-01", &["a", "b", "c"]));
    let id = bench.registry.entries()[0].id.clone();
    let entry = bench.registry.get_mut(&id).unwrap();
    entry.enabled = true;
    entry.set_platform_by_person(Some("PlayStation".into()));
    let first = in_use(&bench);

    let read = import(&mut bench, "2", text("2026-12-02", &["a", "c"]));
    assert_eq!(read.report.older.len(), 1, "{:?}", read.report);
    let second = [list("2026-12-02", &["a", "c"]), list("2026-12-01", &["b"])];
    assert_eq!(in_use(&bench), second);
    let again = import(&mut bench, "3", text("2026-12-02", &["a", "c"]));
    assert_eq!(again.report.unchanged.len(), 1, "{:?}", again.report);
    assert_eq!(in_use(&bench), second);

    import(&mut bench, "4", text("2026-12-04", &["c"]));
    let mut fourth = in_use(&bench);
    fourth.sort();
    assert_eq!(
        fourth,
        [
            list("2026-12-01", &["b"]),
            list("2026-12-02", &["a"]),
            list("2026-12-04", &["c"]),
        ]
    );
    // One that has them all again needs no older one.
    import(&mut bench, "5", text("2026-12-05", &["a", "b", "c"]));
    assert_eq!(in_use(&bench), [list("2026-12-05", &["a", "b", "c"])]);

    assert_eq!(bench.registry.undo_removal("replaced-5"), 3);
    let mut undone = in_use(&bench);
    undone.sort();
    assert_eq!(undone, fourth);
    bench.registry.undo_removal("replaced-4");
    assert_eq!(in_use(&bench), second);
    bench.registry.undo_removal("replaced-2");
    assert_eq!(in_use(&bench), first);
}
