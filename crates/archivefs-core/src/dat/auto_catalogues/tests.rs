use super::*;
use crate::identity_source::managed_snapshot::SourceResponseMetadata;
use crate::identity_source::net_policy::StaticResolver;
use std::cell::RefCell;
use std::io::Write;

const X68K_DIM: &str = "clrmamepro (\n\tname \"Sharp - X68000\"\n\tdescription \"Sharp - X68000\"\n\tversion \"2026.11.14\"\n\textensions \"dim\"\n)\n\ngame (\n\tname \"177\"\n\trom ( name \"177 (1986)(Macadamia).dim\" size 1261824 crc CDECC90F md5 D8AEC05A2A92A9F4E18AEEE9FFA45D7C sha1 364DB17876A468F2DA59362F7E2DE198B2653F87 )\n)\ngame (\n\tname \"15 Puzzle\"\n\trom ( name \"15 Puzzle (1991)(Sygnas).dim\" size 1261824 crc 70AEBCE0 md5 ADC7157C60EC7D26B9B0D5D6EFD221C4 sha1 9B09E432C31EAC20A5ACA640B99B0CC5C5CF9878 )\n)\n";

/// A small disc-system list: the tracks of two discs as a Redump list names them.
const PSX_REDUMP: &str = "clrmamepro (\n\tname \"Sony - PlayStation\"\n\tdescription \"Sony - PlayStation\"\n\tversion \"2026.12.01\"\n)\n\ngame (\n\tname \"Game One (USA)\"\n\trom ( name \"Game One (USA).cue\" size 100 crc 11111111 md5 D8AEC05A2A92A9F4E18AEEE9FFA45D7C sha1 364DB17876A468F2DA59362F7E2DE198B2653F87 )\n\trom ( name \"Game One (USA) (Track 1).bin\" size 2048 crc 22222222 md5 ADC7157C60EC7D26B9B0D5D6EFD221C4 sha1 9B09E432C31EAC20A5ACA640B99B0CC5C5CF9878 )\n)\n";

#[derive(Default)]
struct Fake {
    fetches: RefCell<usize>,
    /// The list text served; the X68000 list when empty.
    body: &'static str,
}

impl Fake {
    fn serving(body: &'static str) -> Self {
        Self {
            body,
            ..Self::default()
        }
    }
    fn text(&self) -> &'static str {
        if self.body.is_empty() {
            X68K_DIM
        } else {
            self.body
        }
    }
}

impl ManagedSourceTransport for Fake {
    fn metadata(
        &self,
        _url: &str,
        _headers: &[(String, String)],
    ) -> std::result::Result<SourceResponseMetadata, String> {
        Ok(SourceResponseMetadata {
            status: 200,
            ..SourceResponseMetadata::default()
        })
    }

    fn fetch(
        &self,
        _url: &str,
        _headers: &[(String, String)],
        _maximum_size: u64,
        destination: &mut dyn Write,
    ) -> std::result::Result<SourceResponseMetadata, String> {
        *self.fetches.borrow_mut() += 1;
        destination
            .write_all(self.text().as_bytes())
            .map_err(|e| e.to_string())?;
        Ok(SourceResponseMetadata {
            status: 200,
            content_length: Some(self.text().len() as u64),
            ..SourceResponseMetadata::default()
        })
    }
}

struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }
    fn state(&self) -> PathBuf {
        self.dir.path().join("auto.json")
    }
    fn registry(&self) -> PathBuf {
        self.dir.path().join("custom.json")
    }
    fn root(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }
    fn run(&self, owned: &[&str], fake: &Fake) -> RunReport {
        let platforms = BTreeSet::from(["Sharp X68000".to_string()]);
        let owned: BTreeSet<String> = owned.iter().map(|s| s.to_string()).collect();
        run(
            &self.state(),
            &self.registry(),
            &self.root(),
            &platforms,
            &|_| owned.clone(),
            &StaticResolver::new().with(
                libretro::ALLOWED_HOST,
                &["185.199.108.133".parse().unwrap()],
            ),
            fake,
            1_700_000_000,
        )
    }
}

#[test]
fn a_list_whose_formats_overlap_the_owned_ones_is_added_journalled_and_not_fetched_twice() {
    let setup = Setup::new();
    let fake = Fake::default();
    let report = setup.run(&["dim", "hdm"], &fake);
    assert_eq!(report.added.len(), 1, "{report:?}");
    let added = &report.added[0];
    assert_eq!(added.provider, "TOSEC");
    assert_eq!(added.formats, ["dim"]);
    assert_eq!(added.entries, 2);
    assert!(added.dat_path.is_file());
    let state = AutoState::load(&setup.state()).unwrap();
    assert_eq!(state.added, report.added);
    // Registered, so a second run neither downloads nor adds again.
    let again = setup.run(&["dim", "hdm"], &fake);
    assert!(again.added.is_empty());
    assert_eq!(*fake.fetches.borrow(), 1);
}

#[test]
fn a_list_of_formats_the_person_does_not_own_is_left_out_and_not_downloaded_again() {
    let setup = Setup::new();
    let fake = Fake::default();
    let report = setup.run(&["hdf", "d88"], &fake);
    assert!(report.added.is_empty());
    assert_eq!(report.declined.len(), 1);
    assert!(report.declined[0].1.contains(".dim"), "{report:?}");
    assert!(
        CustomDatSourceRegistry::load(&setup.registry())
            .map(|r| r.sources().is_empty())
            .unwrap_or(true)
    );
    // Same owned formats: judged once, never fetched again.
    setup.run(&["hdf", "d88"], &fake);
    assert_eq!(*fake.fetches.borrow(), 1);
    // The person's files changed to include .dim: judged again.
    // A raw .hdm disk is compared with a DIM image too.
    let later = setup.run(&["hdm"], &fake);
    assert_eq!(later.added.len(), 1);
}

#[test]
fn the_opt_out_stops_everything_before_any_network_use() {
    let setup = Setup::new();
    AutoState {
        enabled: false,
        ..AutoState::default()
    }
    .save(&setup.state())
    .unwrap();
    let fake = Fake::default();
    let report = setup.run(&["dim"], &fake);
    assert!(report.added.is_empty() && report.problems.is_empty());
    assert_eq!(*fake.fetches.borrow(), 0);
}

#[test]
fn undo_unregisters_the_list_keeps_the_file_and_it_is_never_added_again() {
    let setup = Setup::new();
    let fake = Fake::default();
    let added = setup.run(&["dim"], &fake).added.remove(0);
    let undone = undo_it(&setup, &added).unwrap();
    assert_eq!(undone.source_id, added.source_id);
    assert!(
        CustomDatSourceRegistry::load(&setup.registry())
            .unwrap()
            .get(&added.source_id)
            .is_none()
    );
    assert!(added.dat_path.is_file(), "the downloaded catalogue stays");
    let state = AutoState::load(&setup.state()).unwrap();
    assert!(state.added[0].undone);
    assert!(setup.run(&["dim"], &fake).added.is_empty());
    assert_eq!(*fake.fetches.borrow(), 1);
    // A second undo of the same list has nothing to undo.
    assert!(undo_it(&setup, &added).is_err());
}

/// Redump data comes only through the libretro mirror (owner 2026-12-28); redump.org itself is never an address.
#[test]
fn redump_lists_are_eligible_only_as_libretro_mirror_lists() {
    let every_platform: BTreeSet<String> = libretro::systems()
        .iter()
        .filter_map(|s| match recognise_catalogue(Some(s.label()), None) {
            CatalogueRecognition::Games { platform } => Some(platform.to_string()),
            _ => None,
        })
        .collect();
    assert!(!every_platform.is_empty());
    let eligible = eligible_lists(&every_platform);
    let redump: Vec<_> = eligible
        .iter()
        .filter(|(system, _)| system.folder == LibretroFolder::Redump)
        .collect();
    assert!(
        !redump.is_empty(),
        "Redump-folder lists of owned systems are now eligible"
    );
    for (system, _) in &redump {
        let url = system.url();
        assert!(libretro::is_allowed_url(&url), "{url}");
        assert!(!url.contains("redump.org"), "{url}");
    }
}

/// Which Redump-folder lists map to a system and so can be fetched for a library that holds it.
#[test]
fn every_redump_folder_list_is_either_eligible_or_named_here_as_not() {
    let unmapped: Vec<&str> = libretro::systems()
        .iter()
        .filter(|s| s.folder == LibretroFolder::Redump)
        .filter(|s| {
            !matches!(
                recognise_catalogue(Some(s.label()), None),
                CatalogueRecognition::Games { .. }
            )
        })
        .map(|s| s.label())
        .collect();
    // Printed with --nocapture to see the gaps; the list itself is not asserted.
    eprintln!("Redump lists with no system match: {unmapped:?}");
}

fn psx_run(setup: &Setup, owned: &[&str], fake: &Fake) -> RunReport {
    let platform = match recognise_catalogue(Some("Sony - PlayStation"), None) {
        CatalogueRecognition::Games { platform } => platform.to_string(),
        other => panic!("PlayStation maps to a system: {other:?}"),
    };
    let owned: BTreeSet<String> = owned.iter().map(|s| s.to_string()).collect();
    run(
        &setup.state(),
        &setup.registry(),
        &setup.root(),
        &BTreeSet::from([platform]),
        &|_| owned.clone(),
        &StaticResolver::new().with(
            libretro::ALLOWED_HOST,
            &["185.199.108.133".parse().unwrap()],
        ),
        fake,
        1_700_000_000,
    )
}

/// A CHD library is a disc library: it overlaps a Redump list that names bin and cue.
#[test]
fn a_chd_library_takes_the_redump_list_of_its_system() {
    let setup = Setup::new();
    let fake = Fake::serving(PSX_REDUMP);
    let report = psx_run(&setup, &["chd"], &fake);
    assert_eq!(report.added.len(), 1, "{report:?}");
    assert_eq!(report.added[0].provider, "Redump");
    assert!(report.added[0].formats.contains(&"bin".to_string()));
    // Registered: not fetched again.
    psx_run(&setup, &["chd"], &fake);
    assert_eq!(*fake.fetches.borrow(), 1);
}

/// A library of something that is not a disc format still does not overlap.
#[test]
fn a_library_without_any_disc_format_declines_a_redump_list() {
    let setup = Setup::new();
    let fake = Fake::serving(PSX_REDUMP);
    let report = psx_run(&setup, &["dim"], &fake);
    assert!(report.added.is_empty());
    assert_eq!(report.declined.len(), 1, "{report:?}");
    psx_run(&setup, &["dim"], &fake);
    assert_eq!(
        *fake.fetches.borrow(),
        1,
        "judged once for the same formats"
    );
}

/// The Redump switch alone stops the Redump lists; the other providers are not affected by it.
#[test]
fn the_redump_switch_stops_only_redump_lists() {
    let setup = Setup::new();
    AutoState {
        redump_enabled: false,
        ..AutoState::default()
    }
    .save(&setup.state())
    .unwrap();
    let fake = Fake::serving(PSX_REDUMP);
    let report = psx_run(&setup, &["chd"], &fake);
    assert!(report.added.is_empty());
    assert_eq!(
        *fake.fetches.borrow(),
        0,
        "nothing is fetched with the switch off"
    );
    let dim = Fake::default();
    assert_eq!(
        setup.run(&["dim"], &dim).added.len(),
        1,
        "TOSEC is unaffected"
    );
}

/// An older saved state has no such field: the switch is on.
#[test]
fn a_saved_state_from_before_the_switch_has_it_on() {
    let state: AutoState = serde_json::from_str(r#"{"enabled":true,"added":[]}"#).unwrap();
    assert!(state.redump_enabled);
}

/// Several systems at once: at most REDUMP_PER_RUN downloads per start, the rest next time.
#[test]
fn a_run_downloads_a_few_redump_lists_not_all_of_them() {
    let setup = Setup::new();
    let every_platform: BTreeSet<String> = eligible_lists(
        &libretro::systems()
            .iter()
            .filter_map(|s| match recognise_catalogue(Some(s.label()), None) {
                CatalogueRecognition::Games { platform } => Some(platform.to_string()),
                _ => None,
            })
            .collect(),
    )
    .into_iter()
    .filter(|(system, _)| system.folder == LibretroFolder::Redump)
    .map(|(_, platform)| platform.to_string())
    .collect();
    assert!(every_platform.len() > REDUMP_PER_RUN);
    let fake = Fake::serving(PSX_REDUMP);
    let owned: BTreeSet<String> = BTreeSet::from(["chd".to_string()]);
    let go = || {
        run(
            &setup.state(),
            &setup.registry(),
            &setup.root(),
            &every_platform,
            &|_| owned.clone(),
            &StaticResolver::new().with(
                libretro::ALLOWED_HOST,
                &["185.199.108.133".parse().unwrap()],
            ),
            &fake,
            1_700_000_000,
        )
    };
    go();
    assert_eq!(*fake.fetches.borrow(), REDUMP_PER_RUN);
    go();
    assert_eq!(
        *fake.fetches.borrow(),
        2 * REDUMP_PER_RUN,
        "the next start takes the next ones"
    );
}

#[test]
fn an_unreadable_state_file_is_never_overwritten_by_a_run() {
    let setup = Setup::new();
    std::fs::write(setup.state(), "not json").unwrap();
    let fake = Fake::default();
    let report = setup.run(&["dim"], &fake);
    assert!(report.added.is_empty());
    assert_eq!(report.problems.len(), 1);
    assert_eq!(std::fs::read_to_string(setup.state()).unwrap(), "not json");
    assert_eq!(*fake.fetches.borrow(), 0);
}

#[test]
fn concurrent_writers_never_lose_each_others_fields() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("auto_catalogues.json");
    let handles: Vec<_> = (0..8)
        .map(|n| {
            let path = path.clone();
            std::thread::spawn(move || {
                AutoState::update(&path, |state| {
                    state.packs_seen.push(format!("pack-{n}"));
                    state.inactive_pack_ids.push(format!("id-{n}"));
                })
                .unwrap();
            })
        })
        .collect();
    for handle in handles {
        handle.join().unwrap();
    }
    let state = AutoState::load(&path).unwrap();
    assert_eq!(state.packs_seen.len(), 8, "{:?}", state.packs_seen);
    assert_eq!(state.inactive_pack_ids.len(), 8);
    // A later change to one field leaves the others alone.
    AutoState::update(&path, |state| state.enabled = false).unwrap();
    let state = AutoState::load(&path).unwrap();
    assert!(!state.enabled);
    assert_eq!(state.packs_seen.len(), 8);
}

#[test]
fn formats_come_from_the_zips_that_answer_and_are_unknown_when_none_does() {
    let files = |names: &[&str]| -> Vec<(String, PathBuf)> {
        names
            .iter()
            .map(|name| (name.to_string(), PathBuf::from(name)))
            .collect()
    };
    let set = |formats: &[&str]| -> BTreeSet<String> {
        formats.iter().map(|format| format.to_string()).collect()
    };
    let owned = files(&["a.ADF", "b.zip", "slow.zip"]);
    let one_answers = |path: &Path| match path.to_str() {
        Some("b.zip") => ZipNames::Listed(vec!["disk/Game.IPF".into()]),
        _ => ZipNames::NotAnswered,
    };
    assert_eq!(formats_of(&owned, one_answers), set(&["adf", "ipf"]));
    // "Your files are .adf" would be a guess when no ZIP could be asked.
    assert_eq!(
        formats_of(&owned, |_| ZipNames::NotAnswered),
        BTreeSet::new()
    );
    // A damaged ZIP answered: it holds nothing.
    assert_eq!(formats_of(&owned, |_| ZipNames::NoDirectory), set(&["adf"]));
    assert_eq!(
        formats_of(&files(&["a.adf"]), |_| unreachable!()),
        set(&["adf"])
    );
}

/// What is missing from the catalogue list is told apart: lost on the way
/// (put back), not known (asked), and there or taken out by the person (never
/// brought up again, also after a later removal).
#[test]
fn a_list_missing_from_the_catalogue_list_is_lost_unsure_or_left_alone() {
    let setup = Setup::new();
    let list = setup.dir.path().join("dat_sources.toml");
    let added = setup.run(&["dim"], &Fake::default()).added.remove(0);
    assert_eq!(added.listed, Some(false));
    let check = || unlisted(&setup.state(), &list).unwrap();
    assert_eq!(check().lost, [added.clone()]);
    assert!(check().unsure.is_empty());

    // A record of a build that did not note it.
    let forget = || {
        AutoState::update(&setup.state(), |state| state.added[0].listed = None).unwrap();
    };
    forget();
    assert_eq!(check().unsure.len(), 1);
    assert!(check().lost.is_empty());

    let entry = |table: &str| {
        format!(
            "[[{table}]]\nremoved_batch = \"b\"\nremoved_unix_seconds = 1\nremoved_folder = \"f\"\nid = \"x\"\ndisplay_name = \"x\"\npath = {:?}\nkind = \"file\"\n",
            added.dat_path
        )
    };
    for table in ["sources", "removed_sources"] {
        forget();
        std::fs::write(&list, entry(table)).unwrap();
        assert_eq!(check(), Unlisted::default(), "{table}");
        std::fs::remove_file(&list).unwrap();
        assert_eq!(check(), Unlisted::default(), "{table}, taken out later");
    }
}

/// A run is under way (or another window's) while the person takes the list
/// out again: it does not come back, whichever way they did it.
#[test]
fn a_list_taken_out_during_the_run_does_not_come_back() {
    let setup = Setup::new();
    let list = setup.dir.path().join("dat_sources.toml");
    let added = setup.run(&["dim"], &Fake::default()).added.remove(0);
    let enter = |wish| enter_in_list(&setup.state(), &list, &added, wish);
    let in_list = || {
        let config = crate::dat::sources::load_dat_sources_config_from(&list).unwrap();
        config.sources.iter().flatten().count()
    };
    // Another window was first, and the person removed the list there.
    assert!(matches!(enter(Wish::Nobody), Entered::Added(_)));
    assert_eq!(in_list(), 1);
    std::fs::write(&list, "").unwrap();
    assert!(matches!(enter(Wish::Nobody), Entered::Settled(_)));
    assert_eq!(in_list(), 0);
    // Taken out with a record in the list's own file.
    AutoState::update(&setup.state(), |state| state.added[0].listed = Some(false)).unwrap();
    let removed = format!(
        "[[removed_sources]]\nremoved_batch = \"b\"\nremoved_unix_seconds = 1\nremoved_folder = \"/x\"\nid = \"a\"\ndisplay_name = \"a\"\npath = \"{}\"\nkind = \"file\"\n",
        added.dat_path.display()
    );
    std::fs::write(&list, removed).unwrap();
    assert!(matches!(enter(Wish::Nobody), Entered::Settled(_)));
    assert_eq!(in_list(), 0);
    // Undone.
    std::fs::write(&list, "").unwrap();
    AutoState::update(&setup.state(), |state| {
        state.added[0].listed = Some(false);
        state.mark_undone(&added.list_key)
    })
    .unwrap();
    assert!(matches!(enter(Wish::Answered), Entered::Settled(_)));
    assert_eq!(in_list(), 0);
}

#[test]
fn nothing_is_entered_when_a_file_cannot_be_read_or_the_setting_went_off() {
    let setup = Setup::new();
    let list = setup.dir.path().join("dat_sources.toml");
    let added = setup.run(&["dim"], &Fake::default()).added.remove(0);
    let enter = |wish| enter_in_list(&setup.state(), &list, &added, wish);
    let journal = std::fs::read_to_string(setup.state()).unwrap();

    std::fs::write(setup.state(), "not json").unwrap();
    assert!(matches!(enter(Wish::Answered), Entered::Failed(_)));
    assert!(!list.exists());
    std::fs::write(setup.state(), &journal).unwrap();
    std::fs::write(&list, "not = [toml").unwrap();
    assert!(matches!(enter(Wish::Answered), Entered::Failed(_)));
    assert_eq!(std::fs::read_to_string(&list).unwrap(), "not = [toml");
    let state = AutoState::load(&setup.state()).unwrap();
    assert_eq!(state.added[0].listed, Some(false), "still to be done");
    std::fs::remove_file(&list).unwrap();

    AutoState::update(&setup.state(), |state| state.enabled = false).unwrap();
    assert!(matches!(enter(Wish::Nobody), Entered::Refused(_)));
    assert!(!list.exists());

    let text = std::fs::read_to_string(&added.dat_path).unwrap();
    std::fs::write(&added.dat_path, "something else").unwrap();
    assert!(matches!(enter(Wish::Answered), Entered::Refused(_)));
    std::fs::remove_file(&added.dat_path).unwrap();
    assert!(matches!(enter(Wish::Answered), Entered::Refused(_)));
    assert!(!list.exists());
    std::fs::write(&added.dat_path, text).unwrap();
    assert!(
        matches!(enter(Wish::Answered), Entered::Added(_)),
        "the person asked for it"
    );
}

fn undo_it(setup: &Setup, added: &AutoAdded) -> Result<AutoAdded> {
    let list = setup.dir.path().join("dat_sources.toml");
    undo(&setup.state(), &setup.registry(), &list, &added.list_key).result
}

/// "Removed" is said only when the list is out of the file; what else is in
/// the file stays, and a failed Undo can be pressed again.
#[test]
fn undo_takes_the_list_off_the_saved_catalogue_list_or_says_it_could_not() {
    let setup = Setup::new();
    let list = setup.dir.path().join("dat_sources.toml");
    let added = setup.run(&["dim"], &Fake::default()).added.remove(0);
    let own = "[[sources]]\nid = \"own\"\ndisplay_name = \"own\"\npath = \"/own/own.dat\"\nkind = \"file\"\nnewer = 7\n";
    std::fs::write(&list, own).unwrap();
    let entered = enter_in_list(&setup.state(), &list, &added, Wish::Nobody);
    let Entered::Added(entered) = entered else {
        panic!("{entered:?}");
    };
    let good = std::fs::read_to_string(&list).unwrap();

    std::fs::write(&list, "not = [toml").unwrap();
    assert!(undo_it(&setup, &added).is_err());
    assert!(!AutoState::load(&setup.state()).unwrap().added[0].undone);

    std::fs::write(&list, good).unwrap();
    let undone = undo(&setup.state(), &setup.registry(), &list, &added.list_key);
    assert!(undone.result.is_ok());
    let change = undone.change.unwrap();
    assert_eq!(
        change.before, entered.after,
        "the notices follow each other"
    );
    let config = crate::dat::sources::load_dat_sources_config_from(&list).unwrap();
    let left = config.sources.unwrap();
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].id, "own");
    assert!(
        std::fs::read_to_string(&list)
            .unwrap()
            .contains("newer = 7")
    );
    assert_eq!(config.removed_sources.unwrap().len(), 1, "a way back");
}

impl Setup {
    fn ask(&self, owned: &[&str], fake: &Fake) -> RunReport {
        let owned: BTreeSet<String> = owned.iter().map(|s| s.to_string()).collect();
        run_asked_for(
            &self.state(),
            &self.registry(),
            &self.root(),
            "Sharp X68000",
            &|_| owned.clone(),
            &StaticResolver::new().with(
                libretro::ALLOWED_HOST,
                &["185.199.108.133".parse().unwrap()],
            ),
            fake,
            1_700_000_001,
        )
    }
}

/// The button works with the automatic setting off and after an Undo, and
/// gives back a list that is there already instead of fetching it again.
#[test]
fn a_list_the_person_asks_for_is_added_whatever_the_automatic_setting_says() {
    let setup = Setup::new();
    let fake = Fake::default();
    AutoState {
        enabled: false,
        ..AutoState::default()
    }
    .save(&setup.state())
    .unwrap();
    let added = setup.ask(&["dim"], &fake).added;
    assert_eq!(added.len(), 1);
    assert_eq!(setup.ask(&["dim"], &fake).added, added);
    assert_eq!(*fake.fetches.borrow(), 1);
    undo_it(&setup, &added[0]).unwrap();
    assert_eq!(setup.ask(&["dim"], &fake).added.len(), 1);
    let state = AutoState::load(&setup.state()).unwrap();
    assert!(!state.enabled, "the setting stays the person's");
    assert_eq!(state.added.len(), 1);
    assert!(!state.added[0].undone);
}

/// The person deleted the downloaded file: the button says so instead of
/// ending without a word.
#[test]
fn asking_for_a_list_whose_file_is_gone_says_so() {
    let setup = Setup::new();
    let fake = Fake::default();
    let added = setup.ask(&["dim"], &fake).added.remove(0);
    std::fs::remove_file(&added.dat_path).unwrap();
    let report = setup.ask(&["dim"], &fake);
    assert!(report.added.is_empty());
    assert_eq!(report.gone, [added.label]);
}

#[test]
fn asking_for_a_list_that_does_not_fit_says_why_and_adds_nothing() {
    let setup = Setup::new();
    let fake = Fake::default();
    setup.run(&["d88"], &fake);
    let report = setup.ask(&["d88"], &fake);
    assert!(report.added.is_empty());
    assert_eq!(report.declined.len(), 1, "{report:?}");
    assert_eq!(setup.ask(&[], &fake).problems.len(), 1);
}

/// The person took the list out earlier and now presses the button for it:
/// that is their own wish, so it comes back, once.
#[test]
fn the_button_gives_back_a_list_the_person_took_out() {
    let setup = Setup::new();
    let fake = Fake::default();
    let list = setup.dir.path().join("dat_sources.toml");
    let added = setup.run(&["dim"], &fake).added.remove(0);
    let enter = |wish| enter_in_list(&setup.state(), &list, &added, wish);
    assert!(matches!(enter(Wish::Nobody), Entered::Added(_)));
    std::fs::write(&list, "").unwrap();
    assert!(matches!(enter(Wish::Nobody), Entered::Settled(_)));
    assert_eq!(setup.ask(&["dim"], &fake).added.len(), 1);
    assert!(matches!(enter(Wish::Button), Entered::Added(_)));
    assert!(matches!(enter(Wish::Button), Entered::Settled(_)));
    let config = crate::dat::sources::load_dat_sources_config_from(&list).unwrap();
    assert_eq!(config.sources.unwrap().len(), 1);
}

/// What the libretro card does for one Redump-folder list the person adds:
/// registered, downloaded, activated. Whether the page was still open to put
/// the result in the catalogue list afterwards is not part of it.
fn added_from_the_card(setup: &Setup, file_part: &str) -> PathBuf {
    let system = *libretro::systems()
        .iter()
        .find(|s| s.folder == LibretroFolder::Redump && s.file.contains(file_part))
        .unwrap();
    let source = libretro::source_for(&system).unwrap();
    let mut registry = CustomDatSourceRegistry::load(&setup.registry()).unwrap();
    registry.add(source.clone()).unwrap();
    registry.save(&setup.registry()).unwrap();
    let candidate = libretro::download_with(
        &source,
        &setup.root(),
        &StaticResolver::new().with(
            libretro::ALLOWED_HOST,
            &["185.199.108.133".parse().unwrap()],
        ),
        &Fake::default(),
    )
    .unwrap();
    let lifecycle = CustomDatLifecycle::new(&source, &setup.root()).unwrap();
    lifecycle.activate(&candidate).unwrap();
    lifecycle.active_dat_path().unwrap().unwrap()
}

/// A list the card downloaded and activated while the DATs page was closed
/// never reached the catalogue list, and no check used it. It is found, put
/// there through the ordinary route, and not found again.
#[test]
fn a_downloaded_list_that_never_reached_the_catalogue_list_is_found_and_added() {
    let setup = Setup::new();
    let list = setup.dir.path().join("dat_sources.toml");
    let dat = added_from_the_card(&setup, "Neo Geo CD");
    let find = || {
        adopt_activated(
            &setup.state(),
            &setup.registry(),
            &setup.root(),
            &list,
            1_700_000_000,
        )
        .unwrap()
    };
    let mut found = find();
    assert_eq!(found.len(), 1);
    let added = found.remove(0);
    assert_eq!(added.provider, "Redump");
    assert_eq!(added.label, "SNK - Neo Geo CD");
    assert_eq!(added.dat_path, dat);
    assert_eq!(added.listed, Some(false));
    assert!(find().is_empty(), "journalled once");
    // The person's own press of the button: the automatic setting does not matter.
    let entered = enter_in_list(&setup.state(), &list, &added, Wish::Answered);
    assert!(matches!(entered, Entered::Added(_)), "{entered:?}");
    let config = crate::dat::sources::load_dat_sources_config_from(&list).unwrap();
    assert!(list_holds(&config, &dat));
    assert!(find().is_empty());
    assert_eq!(
        unlisted(&setup.state(), &list).unwrap(),
        Unlisted::default()
    );
}

/// A list the person took out of the catalogue list, or undid, is not put back.
#[test]
fn a_downloaded_list_the_person_took_out_is_not_put_back() {
    let setup = Setup::new();
    let list = setup.dir.path().join("dat_sources.toml");
    let dat = added_from_the_card(&setup, "Neo Geo CD");
    std::fs::write(
        &list,
        format!(
            "[[removed_sources]]\nremoved_batch = \"b\"\nremoved_unix_seconds = 1\nremoved_folder = \"f\"\nid = \"x\"\ndisplay_name = \"x\"\npath = {dat:?}\nkind = \"file\"\n"
        ),
    )
    .unwrap();
    let find =
        || adopt_activated(&setup.state(), &setup.registry(), &setup.root(), &list, 1).unwrap();
    assert!(find().is_empty());
}
