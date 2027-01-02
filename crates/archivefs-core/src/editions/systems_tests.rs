//! Synthetic libraries only: no RomM, no network, no real library.
use super::*;
use crate::editions::{Evidence, GameInput, Options, build_index};

fn input(id: i64, platform: &str, stem: &str) -> GameInput {
    GameInput {
        id,
        file_stem: stem.into(),
        path: format!("/games/{id}-{stem}.bin").into(),
        platform: Some(platform.into()),
        missing: false,
        unavailable: false,
        size: None,
        virtual_path: false,
        verified: Vec::new(),
        verified_serials: Vec::new(),
        release_qualifiers: Vec::new(),
    }
}

/// A library: (id, system, title, verified).
struct Library {
    index: EditionIndex,
    files: Vec<SystemFile>,
    romm: HashMap<i64, RommFile>,
}

impl Library {
    fn new(games: &[(i64, &str, &str, bool)]) -> Self {
        let inputs: Vec<GameInput> = games
            .iter()
            .map(|(id, platform, title, _)| input(*id, platform, title))
            .collect();
        let index = build_index(&inputs, &Evidence::default(), Options::default(), &[]);
        let files = games
            .iter()
            .map(|(id, platform, title, verified)| SystemFile {
                id: *id,
                platform: Some(platform.to_string()),
                title: title.to_string(),
                verified: *verified,
                content: vec![format!("{id:040x}")],
                catalogue_names: Vec::new(),
            })
            .collect();
        Self {
            index,
            files,
            romm: HashMap::new(),
        }
    }

    fn romm(mut self, id: i64, igdb: &str, matched: RommMatch) -> Self {
        self.romm.insert(
            id,
            RommFile {
                igdb: Some(igdb.into()),
                matched,
                conflict: false,
                title: None,
            },
        );
        self
    }

    fn conflict(mut self, id: i64) -> Self {
        self.romm.get_mut(&id).unwrap().conflict = true;
        self
    }

    fn view(&self, decisions: &Decisions) -> SystemsView {
        build(&self.index, &self.files, &self.romm, decisions)
    }

    fn entry(&self, id: i64) -> Entry {
        entry_of(&self.index, id)
    }

    fn new_group(&self, suggestion: &Suggestion) -> NewGroup {
        NewGroup::from_suggestion(suggestion, &self.index, &self.files, &self.romm)
    }
}

fn platforms(members: &[Member]) -> Vec<&str> {
    members.iter().map(|m| m.platform.as_str()).collect()
}

fn prefs() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("edition_preferences.json");
    (dir, path)
}

fn saved(path: &Path) -> Decisions {
    crate::editions::preferences::load_at(path).unwrap().systems
}

const HASH: RommMatch = RommMatch::HashConfirmed;

/// Two systems' files with one IGDB id, both checked, are one strong
/// suggestion. Two different games with one title are never suggested, and
/// are named as kept apart.
#[test]
fn a_shared_id_is_a_suggestion_and_a_shared_title_never_is() {
    let lib = Library::new(&[
        (1, "Mega Drive", "Sonic", true),
        (2, "Game Gear", "Sonic", true),
        (3, "NES", "Tetris", true),
        (4, "Game Boy", "Tetris", true),
    ])
    .romm(1, "100", HASH)
    .romm(2, "100", HASH)
    .romm(3, "200", HASH)
    .romm(4, "201", HASH);
    let view = lib.view(&Decisions::default());
    assert!(view.groups.is_empty(), "nothing is grouped unasked");
    assert_eq!(view.suggestions.len(), 1, "{:#?}", view.suggestions);
    let sonic = &view.suggestions[0];
    assert_eq!((sonic.igdb.as_str(), sonic.tier), ("100", Tier::Strong));
    assert_eq!(
        platforms(&sonic.members),
        ["Game Gear", "Mega Drive"],
        "both checked: by system name"
    );
    assert!(
        view.blocked
            .iter()
            .any(|b| b.reason == SAME_TITLE && b.title == "Tetris"),
        "{:#?}",
        view.blocked
    );
}

/// A file RomM tied by path only makes a suggestion "likely", which a batch
/// confirms only when the person turned that on. A known conflict is never
/// a suggestion at all.
#[test]
fn likely_matches_need_the_option_and_conflicts_stay_blocked() {
    let lib = Library::new(&[
        (1, "SNES", "Zelda", true),
        (2, "Game Boy Advance", "Zelda", false),
        (3, "PlayStation", "Doom", true),
        (4, "Saturn", "Doom", true),
        (5, "Arcade", "Galaga", true),
        (6, "NES", "Galaga", true),
    ])
    .romm(1, "1", HASH)
    .romm(2, "1", RommMatch::PathOnly)
    .romm(3, "2", HASH)
    .romm(4, "2", HASH)
    .romm(5, "3", HASH)
    .romm(6, "3", HASH)
    .conflict(6);
    let view = lib.view(&Decisions::default());
    let tiers: Vec<(&str, Tier)> = view
        .suggestions
        .iter()
        .map(|s| (s.title.as_str(), s.tier))
        .collect();
    assert_eq!(tiers, [("Doom", Tier::Strong), ("Zelda", Tier::Likely)]);
    let titles = |include| -> Vec<&str> {
        batch_candidates(&view, include)
            .into_iter()
            .map(|s| s.title.as_str())
            .collect()
    };
    assert_eq!(titles(false), ["Doom"], "likely ones are off by default");
    assert_eq!(titles(true), ["Doom", "Zelda"]);
    assert!(view.suggestions.iter().all(|s| s.title != "Galaga"));
    assert!(
        view.blocked
            .iter()
            .any(|b| b.reason == CONFLICT && b.title == "Galaga")
    );
}

/// A confirmed group stays exactly as confirmed when RomM refreshes; a new
/// system RomM finds later is offered as an addition, not merged in.
#[test]
fn a_refresh_only_adds_suggestions_and_never_changes_a_confirmed_group() {
    let (_dir, path) = prefs();
    let lib = Library::new(&[
        (1, "Mega Drive", "Sonic", true),
        (2, "Game Gear", "Sonic", true),
        (3, "Master System", "Sonic", true),
    ])
    .romm(1, "100", HASH)
    .romm(2, "100", HASH);
    let first = lib.view(&Decisions::default());
    confirm_at(&path, &[lib.new_group(&first.suggestions[0])], false).unwrap();
    let decisions = saved(&path);
    assert_eq!(decisions.groups.len(), 1);
    assert!(decisions.batches.is_empty(), "one group is not a batch");
    let view = lib.view(&decisions);
    assert_eq!(view.groups.len(), 1);
    assert!(view.suggestions.is_empty());
    assert_eq!(view.group_index(lib.entry(1)), Some(0));
    assert_eq!(view.group_index(lib.entry(3)), None);

    // RomM now knows the Master System version too.
    let refreshed = lib.romm(3, "100", HASH);
    let view = refreshed.view(&decisions);
    assert_eq!(platforms(&view.groups[0].members).len(), 2, "unchanged");
    assert_eq!(view.suggestions.len(), 1);
    let more = &view.suggestions[0];
    assert_eq!(
        more.extends.as_deref(),
        Some(decisions.groups[0].id.as_str())
    );
    assert_eq!(platforms(&more.members), ["Master System"]);
    confirm_at(&path, &[refreshed.new_group(more)], false).unwrap();
    let view = refreshed.view(&saved(&path));
    assert_eq!(view.groups.len(), 1);
    assert_eq!(view.groups[0].members.len(), 3);
    assert!(view.suggestions.is_empty());
}

/// Ungrouping, or taking one system out, is remembered across refreshes:
/// that game, or that system for it, is never suggested again.
#[test]
fn ungrouping_and_removing_a_system_survive_a_refresh() {
    let (_dir, path) = prefs();
    let lib = Library::new(&[
        (1, "SNES", "Mario Kart", true),
        (2, "N64", "Mario Kart", true),
        (3, "Game Boy Advance", "Mario Kart", true),
        (4, "PlayStation", "Ridge Racer", true),
        (5, "PSP", "Ridge Racer", true),
    ])
    .romm(1, "7", HASH)
    .romm(2, "7", HASH)
    .romm(3, "7", HASH)
    .romm(4, "8", HASH)
    .romm(5, "8", HASH);
    let view = lib.view(&Decisions::default());
    let groups: Vec<NewGroup> = view.suggestions.iter().map(|s| lib.new_group(s)).collect();
    confirm_at(&path, &groups, false).unwrap();
    let decisions = saved(&path);
    let kart = decisions
        .groups
        .iter()
        .find(|g| g.igdb.as_deref() == Some("7"))
        .unwrap();
    let ridge = decisions
        .groups
        .iter()
        .find(|g| g.igdb.as_deref() == Some("8"))
        .unwrap();
    let gba = kart
        .members
        .iter()
        .find(|m| m.platform == "Game Boy Advance")
        .unwrap()
        .clone();
    remove_member_at(&path, &kart.id.clone(), &gba).unwrap();
    ungroup_at(&path, &ridge.id.clone()).unwrap();

    // The same RomM data again, as after a refresh.
    let view = lib.view(&saved(&path));
    assert_eq!(view.groups.len(), 1);
    assert_eq!(platforms(&view.groups[0].members).len(), 2);
    assert!(
        view.suggestions.is_empty(),
        "neither comes back: {:#?}",
        view.suggestions
    );
    assert_eq!(view.group_index(lib.entry(3)), None);
    assert_eq!(view.group_index(lib.entry(4)), None);
}

/// One batch, one Undo: the batch's groups and the systems it added go;
/// groups confirmed on their own, and the person's other choices, stay.
#[test]
fn undoing_a_batch_takes_out_exactly_what_it_added() {
    let (_dir, path) = prefs();
    let lib = Library::new(&[
        (1, "NES", "Contra", true),
        (2, "Arcade", "Contra", true),
        (3, "PlayStation", "Tekken", true),
        (4, "Arcade", "Tekken", true),
        (5, "Saturn", "Bomberman", true),
        (6, "PC Engine", "Bomberman", true),
    ])
    .romm(1, "10", HASH)
    .romm(2, "10", HASH)
    .romm(3, "11", HASH)
    .romm(4, "11", HASH)
    .romm(5, "12", HASH)
    .romm(6, "12", HASH);
    let view = lib.view(&Decisions::default());
    let by_title =
        |title: &str| lib.new_group(view.suggestions.iter().find(|s| s.title == title).unwrap());
    confirm_at(&path, &[by_title("Bomberman")], false).unwrap();
    confirm_at(&path, &[by_title("Contra"), by_title("Tekken")], false).unwrap();
    let decisions = saved(&path);
    assert_eq!(decisions.groups.len(), 3);
    let batch = decisions.batches.last().unwrap().clone();
    assert_eq!((batch.groups, batch.members_added), (2, 4));
    set_system_order_at(&path, &["Saturn".into()]).unwrap();

    undo_batch_at(&path, &batch.id).unwrap();
    let after = saved(&path);
    assert_eq!(after.groups.len(), 1);
    assert_eq!(after.groups[0].title, "Bomberman");
    assert!(after.batches.is_empty());
    assert_eq!(after.preferred_systems, ["Saturn"]);
    assert!(undo_batch_at(&path, &batch.id).is_err(), "undone once only");
    // The undone games are suggestions again, not rejected.
    assert_eq!(lib.view(&after).suggestions.len(), 2);
}

/// A batch is saved exactly as its suggestions would be one by one, from
/// one look at the library (it once took minutes on a real library).
#[test]
fn a_batch_is_saved_as_each_suggestion_would_be() {
    let lib = Library::new(&[
        (1, "NES", "Contra", true),
        (2, "Arcade", "Contra", true),
        (3, "PlayStation", "Tekken", true),
        (4, "Arcade", "Tekken", true),
        (5, "Saturn", "Bomberman", true),
        (6, "PC Engine", "Bomberman", true),
    ])
    .romm(1, "10", HASH)
    .romm(2, "10", HASH)
    .romm(3, "11", HASH)
    .romm(4, "11", HASH)
    .romm(5, "12", HASH)
    .romm(6, "12", HASH);
    let view = lib.view(&Decisions::default());
    let candidates = batch_candidates(&view, true);
    assert_eq!(candidates.len(), 3);
    let batch = NewGroup::from_suggestions(&candidates, &lib.index, &lib.files, &lib.romm);
    let one_by_one: Vec<NewGroup> = candidates.iter().map(|s| lib.new_group(s)).collect();
    assert_eq!(batch, one_by_one);
    assert!(batch.iter().all(|group| group.members.len() == 2));
}

/// The person's order of systems decides which system a game opens on; a
/// choice for one game wins over it; without either, a checked file and
/// then the system's name do. Which release was the original is not known,
/// so no year ever decides.
#[test]
fn a_game_opens_on_its_own_choice_then_your_order_then_by_name() {
    let (_dir, path) = prefs();
    let lib = Library::new(&[
        (1, "SNES", "Street Fighter II", true),
        (2, "Mega Drive", "Street Fighter II", true),
        (3, "Arcade", "Street Fighter II", true),
    ])
    .romm(1, "5", HASH)
    .romm(2, "5", HASH)
    .romm(3, "5", HASH);
    let view = lib.view(&Decisions::default());
    confirm_at(&path, &[lib.new_group(&view.suggestions[0])], false).unwrap();
    let group = |path: &Path| lib.view(&saved(path)).groups[0].clone();
    let first = group(&path);
    assert_eq!(platforms(&first.members), ["Arcade", "Mega Drive", "SNES"]);
    assert_eq!(first.preferred, Preferred::Automatic);

    set_system_order_at(&path, &["Mega Drive".into(), "SNES".into()]).unwrap();
    let ordered = group(&path);
    assert_eq!(
        platforms(&ordered.members),
        ["Mega Drive", "SNES", "Arcade"]
    );
    assert_eq!(ordered.preferred, Preferred::YourOrder);

    let id = saved(&path).groups[0].id.clone();
    set_preferred_at(&path, &id, Some("SNES")).unwrap();
    let chosen = group(&path);
    assert_eq!(chosen.members[0].platform, "SNES");
    assert_eq!(chosen.preferred, Preferred::Chosen);
    assert!(set_preferred_at(&path, &id, Some("Dreamcast")).is_err());
    set_preferred_at(&path, &id, None).unwrap();
    assert_eq!(group(&path).preferred, Preferred::YourOrder);
}

/// A saved member is found again by its checked content after its file is
/// renamed; it is never moved to another game because a name looks alike.
#[test]
fn a_renamed_member_stays_in_its_group() {
    let (_dir, path) = prefs();
    let lib = Library::new(&[
        (1, "NES", "Metroid", true),
        (2, "Game Boy", "Metroid II", true),
    ])
    .romm(1, "30", HASH)
    .romm(2, "30", HASH);
    let view = lib.view(&Decisions::default());
    confirm_at(&path, &[lib.new_group(&view.suggestions[0])], false).unwrap();
    let decisions = saved(&path);

    // Renamed on disk, same content; RomM no longer has an id for it.
    let mut renamed = Library::new(&[
        (1, "NES", "Metroid (USA)", true),
        (2, "Game Boy", "Metroid II - Return of Samus", true),
    ])
    .romm(1, "30", HASH);
    renamed.romm.remove(&2);
    let view = renamed.view(&decisions);
    assert_eq!(view.groups.len(), 1);
    assert_eq!(view.groups[0].members.len(), 2, "{:#?}", view.problems);
    assert_eq!(view.groups[0].absent, 0);

    // A different file with a similar name is not taken for it.
    let other = Library::new(&[
        (1, "NES", "Metroid", true),
        (9, "Game Boy", "Metroid II", true),
    ])
    .romm(1, "30", HASH);
    let view = other.view(&decisions);
    assert_eq!(view.groups[0].members.len(), 1);
    assert_eq!(view.groups[0].absent, 1, "kept, never forgotten");
}

/// Groups are saved beside the version choices without touching them, keep
/// fields a later EmuWiz wrote, and keep the previous file as a backup.
#[test]
fn groups_share_the_preferences_file_without_disturbing_anything_in_it() {
    let (dir, path) = prefs();
    std::fs::write(
        &path,
        r#"{"format":"emuwiz-edition-preferences","version":1,"generation":3,
            "pins":[{"id":"pin-1","work":{"platform":"NES","kind":"catalogue","catalogue":"C","root":"Metroid"},
                     "edition":{"name":"Metroid (USA)","content":["aa"]},"created_at":"x","future":1}],
            "from_a_later_build":{"keep":true},
            "system_groups":{"groups":[],"later_field":[1,2]}}"#,
    )
    .unwrap();
    set_system_order_at(&path, &["NES".into()]).unwrap();
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    assert_eq!(written["pins"][0]["future"], 1, "the choice is untouched");
    assert_eq!(written["from_a_later_build"]["keep"], true);
    assert_eq!(
        written["system_groups"]["later_field"],
        serde_json::json!([1, 2])
    );
    assert_eq!(
        written["system_groups"]["preferred_systems"],
        serde_json::json!(["NES"])
    );
    let loaded = crate::editions::preferences::load_at(&path).unwrap();
    assert_eq!(loaded.pins.len(), 1);
    let backups = std::fs::read_dir(dir.path().join("edition_preferences.backups"))
        .unwrap()
        .count();
    assert_eq!(backups, 1);
    // No change, no write.
    set_system_order_at(&path, &["NES".into()]).unwrap();
    let backups_after = std::fs::read_dir(dir.path().join("edition_preferences.backups"))
        .unwrap()
        .count();
    assert_eq!(backups_after, 1);
}

/// A member in one group is refused for a second one.
#[test]
fn a_system_is_in_one_group_only() {
    let (_dir, path) = prefs();
    let lib = Library::new(&[
        (1, "NES", "Castlevania", true),
        (2, "MSX", "Castlevania", true),
    ])
    .romm(1, "40", HASH)
    .romm(2, "40", HASH);
    let view = lib.view(&Decisions::default());
    let group = lib.new_group(&view.suggestions[0]);
    confirm_at(&path, std::slice::from_ref(&group), false).unwrap();
    let error = confirm_at(&path, &[group], false).unwrap_err();
    assert!(error.contains("already in a group"), "{error}");
    assert_eq!(saved(&path).groups.len(), 1);
}

/// Ungroup and "Not this game" are reversible: Undo puts back exactly what
/// was there, "Suggest again" only forgets the decision, and until either
/// the games stay apart through refreshes and restarts.
#[test]
fn ungrouping_and_not_this_game_can_be_undone_or_suggested_again() {
    let (_dir, path) = prefs();
    let lib = Library::new(&[
        (1, "SNES", "Mario Kart", true),
        (2, "N64", "Mario Kart", true),
        (3, "Game Boy Advance", "Mario Kart", true),
        (4, "PlayStation", "Ridge Racer", true),
        (5, "PSP", "Ridge Racer", true),
    ])
    .romm(1, "7", HASH)
    .romm(2, "7", HASH)
    .romm(3, "7", HASH)
    .romm(4, "8", HASH)
    .romm(5, "8", HASH);
    let view = lib.view(&Decisions::default());
    let groups: Vec<NewGroup> = view.suggestions.iter().map(|s| lib.new_group(s)).collect();
    confirm_at(&path, &groups, false).unwrap();
    let confirmed = saved(&path).groups;
    let kart = confirmed
        .iter()
        .find(|g| g.igdb.as_deref() == Some("7"))
        .unwrap()
        .clone();
    let ridge = confirmed
        .iter()
        .find(|g| g.igdb.as_deref() == Some("8"))
        .unwrap()
        .clone();
    set_preferred_at(&path, &ridge.id, Some("PSP")).unwrap();
    let ridge = saved(&path)
        .groups
        .into_iter()
        .find(|g| g.id == ridge.id)
        .unwrap();
    let gba = kart
        .members
        .iter()
        .find(|m| m.platform == "Game Boy Advance")
        .unwrap()
        .clone();
    remove_member_at(&path, &kart.id, &gba).unwrap();
    ungroup_at(&path, &ridge.id).unwrap();

    // Apart, and said so, after a restart (read again from the file).
    let view = lib.view(&saved(&path));
    assert!(view.suggestions.is_empty());
    assert_eq!(view.separated.len(), 2);
    let separated_ridge = view
        .separated
        .iter()
        .find(|s| s.igdb == "8")
        .unwrap()
        .clone();
    let separated_gba = view
        .separated
        .iter()
        .find(|s| s.igdb == "7")
        .unwrap()
        .clone();
    assert!(separated_ridge.can_undo && separated_gba.can_undo);
    assert_eq!(separated_ridge.platforms, ["PSP", "PlayStation"]);
    assert_eq!(separated_gba.entries, [lib.entry(3)]);

    // Undo: exactly as it was, preferred system and all.
    undo_separation_at(&path, &separated_ridge.id).unwrap();
    let back = saved(&path);
    assert_eq!(back.groups.iter().find(|g| g.id == ridge.id), Some(&ridge));
    undo_separation_at(&path, &separated_gba.id).unwrap();
    let back = saved(&path);
    assert_eq!(
        back.groups
            .iter()
            .find(|g| g.id == kart.id)
            .unwrap()
            .members
            .len(),
        3
    );
    assert!(back.rejections.is_empty());
    assert!(
        undo_separation_at(&path, &separated_gba.id).is_err(),
        "once only"
    );

    // Suggest again: nothing is grouped, the suggestion simply returns.
    ungroup_at(&path, &ridge.id).unwrap();
    let id = lib.view(&saved(&path)).separated[0].id.clone();
    suggest_again_at(&path, &id, "8").unwrap();
    let view = lib.view(&saved(&path));
    assert_eq!(view.groups.len(), 1, "only Mario Kart is grouped");
    assert_eq!(view.suggestions.len(), 1);
    assert_eq!(view.suggestions[0].igdb, "8");
}

/// Undo never puts a system in two groups: if it was grouped again since,
/// Undo says so and changes nothing.
#[test]
fn undo_refuses_a_system_that_is_in_another_group_now() {
    let (_dir, path) = prefs();
    let lib = Library::new(&[(1, "NES", "Contra", true), (2, "Arcade", "Contra", true)])
        .romm(1, "10", HASH)
        .romm(2, "10", HASH);
    let view = lib.view(&Decisions::default());
    let group = lib.new_group(&view.suggestions[0]);
    confirm_at(&path, std::slice::from_ref(&group), false).unwrap();
    let id = saved(&path).groups[0].id.clone();
    ungroup_at(&path, &id).unwrap();
    let separation = lib.view(&saved(&path)).separated[0].id.clone();
    // Grouped again by hand in the meantime.
    confirm_at(
        &path,
        &[NewGroup {
            tier: Tier::Manual,
            ..group
        }],
        false,
    )
    .unwrap();
    let before = saved(&path);
    let error = undo_separation_at(&path, &separation).unwrap_err();
    assert!(error.contains("another group"), "{error}");
    assert_eq!(saved(&path), before);
}

/// A decision an older EmuWiz saved (no id, nothing to restore) can still be
/// forgotten, so its games can be suggested again.
#[test]
fn an_older_decision_can_be_forgotten_to_suggest_again() {
    let (_dir, path) = prefs();
    std::fs::write(
        &path,
        r#"{"format":"emuwiz-edition-preferences","version":1,
            "system_groups":{"rejections":[{"igdb":"10","created_at":"x"}]}}"#,
    )
    .unwrap();
    let lib = Library::new(&[(1, "NES", "Contra", true), (2, "Arcade", "Contra", true)])
        .romm(1, "10", HASH)
        .romm(2, "10", HASH);
    let view = lib.view(&saved(&path));
    assert!(view.suggestions.is_empty());
    assert_eq!(view.separated.len(), 1);
    assert!(!view.separated[0].can_undo);
    assert_eq!(view.separated[0].entries.len(), 2);
    suggest_again_at(&path, "", "10").unwrap();
    assert_eq!(lib.view(&saved(&path)).suggestions.len(), 1);
}

/// A RomM conflict on any file of a member blocks the suggestion, also when
/// that record carries no IGDB id (one system's game with two files: one
/// record names the game, the other conflicts and names nothing).
#[test]
fn a_conflict_without_an_igdb_id_still_blocks_the_member() {
    let mut lib = Library::new(&[
        (1, "SNES", "Zed (Europe)", true),
        (2, "SNES", "Zed (USA)", true),
        (3, "Game Boy Advance", "Zed", true),
    ])
    .romm(1, "50", HASH)
    .romm(3, "50", HASH);
    // A catalogue makes the two SNES files one game.
    let verified = |id: i64, name: &str| {
        let mut file = input(id, "SNES", name);
        file.verified = vec![crate::editions::VerifiedEntry {
            source_id: "c".into(),
            game_name: name.into(),
            rom_name: Some(format!("{name}.bin")),
            sha1: Some(format!("{id:040x}")),
        }];
        file
    };
    let entry = |name: &str, parent: Option<&str>| crate::dat::model::DatGameEntry {
        name: name.into(),
        clone_of: parent.map(str::to_string),
        roms: vec![crate::dat::model::DatRomEntry {
            name: format!("{name}.bin"),
            ..Default::default()
        }],
        ..Default::default()
    };
    let evidence = Evidence {
        catalogues: [(
            "c".to_string(),
            crate::editions::Catalogue::from_games(
                "C".into(),
                &[
                    entry("Zed (Europe)", None),
                    entry("Zed (USA)", Some("Zed (Europe)")),
                ],
            ),
        )]
        .into_iter()
        .collect(),
        ..Evidence::default()
    };
    let inputs = [
        verified(1, "Zed (Europe)"),
        verified(2, "Zed (USA)"),
        input(3, "Game Boy Advance", "Zed"),
    ];
    lib.index = build_index(&inputs, &evidence, Options::default(), &[]);
    assert_eq!(lib.entry(1), lib.entry(2), "one SNES game, two files");
    lib.romm.insert(
        2,
        RommFile {
            igdb: None,
            matched: HASH,
            conflict: true,
            title: None,
        },
    );
    let view = lib.view(&Decisions::default());
    assert!(view.suggestions.is_empty(), "{:#?}", view.suggestions);
    assert!(
        view.blocked.iter().any(|b| b.reason == CONFLICT),
        "{:#?}",
        view.blocked
    );
}

/// Two unchecked, separate files on one system with one IGDB id cannot be
/// told apart once saved (no game, no checked content), so they are never
/// offered; the checked system alone is not a suggestion either.
#[test]
fn unchecked_files_sharing_an_id_on_one_system_are_not_suggested() {
    let lib = Library::new(&[
        (1, "SNES", "Zed", true),
        (2, "Game Boy Advance", "Zed Advance", false),
        (3, "Game Boy Advance", "Zed Advance Deluxe", false),
    ])
    .romm(1, "50", HASH)
    .romm(2, "50", RommMatch::PathOnly)
    .romm(3, "50", RommMatch::PathOnly);
    let mut lib = lib;
    unchecked(&mut lib);
    assert_ne!(lib.entry(2), lib.entry(3), "two separate GBA entries");
    let view = lib.view(&Decisions::default());
    assert!(view.suggestions.is_empty(), "{:#?}", view.suggestions);
    assert!(
        view.blocked
            .iter()
            .any(|b| b.reason == AMBIGUOUS && b.platforms == ["Game Boy Advance"]),
        "{:#?}",
        view.blocked
    );

    // With a third system, the two that can be found again are offered,
    // and every member of the suggestion resolves to itself once saved.
    let lib = Library::new(&[
        (1, "SNES", "Zed", true),
        (2, "Game Boy Advance", "Zed Advance", false),
        (3, "Game Boy Advance", "Zed Advance Deluxe", false),
        (4, "Mega Drive", "Zed", true),
    ])
    .romm(1, "50", HASH)
    .romm(2, "50", RommMatch::PathOnly)
    .romm(3, "50", RommMatch::PathOnly)
    .romm(4, "50", HASH);
    let mut lib = lib;
    unchecked(&mut lib);
    let view = lib.view(&Decisions::default());
    assert_eq!(view.suggestions.len(), 1);
    assert_eq!(
        platforms(&view.suggestions[0].members),
        ["Mega Drive", "SNES"]
    );
    let (_dir, path) = prefs();
    confirm_at(&path, &[lib.new_group(&view.suggestions[0])], false).unwrap();
    let after = lib.view(&saved(&path));
    assert_eq!(after.groups.len(), 1);
    assert_eq!(after.groups[0].members.len(), 2);
    assert_eq!(after.groups[0].absent, 0);
}

/// As the app gives them: no checked content for an unverified file.
fn unchecked(lib: &mut Library) {
    for file in &mut lib.files {
        if !file.verified {
            file.content.clear();
        }
    }
}

impl Library {
    /// Marks a file as verified against a catalogue entry with this name.
    fn catalogue(mut self, id: i64, name: &str) -> Self {
        let file = self.files.iter_mut().find(|f| f.id == id).unwrap();
        file.verified = true;
        file.catalogue_names = vec![name.into()];
        self
    }
}

/// A verified catalogue identity outranks RomM, without blocking: files
/// verified under titles that do not match are a suggestion to check one
/// game at a time (a port under another name, or RomM's mistake), never in
/// a batch; confirmed, it is the person's own group, and names never change.
/// Spacing and subtitles still match.
#[test]
fn differing_catalogue_titles_are_checked_one_game_at_a_time() {
    let lib = Library::new(&[
        (1, "ZX Spectrum", "Desperado", true),
        (2, "Master System", "Gun.Smoke", true),
    ])
    .catalogue(1, "Desperado (1987)(Topo Soft)")
    .catalogue(2, "Gun.Smoke (Europe)")
    .romm(1, "1", HASH)
    .romm(2, "1", HASH);
    let view = lib.view(&Decisions::default());
    assert_eq!(view.suggestions.len(), 1, "{:#?}", view.blocked);
    assert_eq!(view.suggestions[0].tier, Tier::Review);
    assert!(view.blocked.is_empty(), "not blocked: {:#?}", view.blocked);
    assert!(batch_candidates(&view, true).is_empty(), "never in a batch");

    // Confirmed on its own, it is the person's grouping; titles stay.
    let (_dir, path) = prefs();
    confirm_at(&path, &[lib.new_group(&view.suggestions[0])], false).unwrap();
    let after = lib.view(&saved(&path));
    assert_eq!(after.groups[0].saved.tier, Tier::Manual);
    let mut titles: Vec<&str> = after.groups[0]
        .members
        .iter()
        .map(|m| m.title.as_str())
        .collect();
    titles.sort();
    assert_eq!(titles, ["Desperado", "Gun.Smoke"]);
    assert!(
        !std::fs::read_to_string(&path)
            .unwrap()
            .contains("\"review\""),
        "the check tier is never saved"
    );

    // Rejected (ungrouped), it does not come back.
    let id = saved(&path).groups[0].id.clone();
    ungroup_at(&path, &id).unwrap();
    assert!(lib.view(&saved(&path)).suggestions.is_empty());

    // Spacing and a subtitle match: ordinary suggestions.
    let lib = Library::new(&[
        (1, "Atari Lynx", "Blockout", true),
        (2, "Mega Drive", "Block Out", true),
        (3, "SNES", "Street Fighter II", true),
        (4, "Mega Drive", "Street Fighter II", true),
    ])
    .catalogue(1, "Block Out (USA, Europe)")
    .catalogue(2, "Blockout (World)")
    .catalogue(3, "Street Fighter II (USA)")
    .catalogue(4, "Street Fighter II - Special Champion Edition (Europe)")
    .romm(1, "2", HASH)
    .romm(2, "2", HASH)
    .romm(3, "3", HASH)
    .romm(4, "3", HASH);
    let view = lib.view(&Decisions::default());
    let tiers: BTreeMap<&str, Tier> = view
        .suggestions
        .iter()
        .map(|s| (s.igdb.as_str(), s.tier))
        .collect();
    assert_eq!(tiers.get("2"), Some(&Tier::Strong), "spacing only");
    assert_eq!(tiers.get("3"), Some(&Tier::Review), "a subtitle only");

    // A confirmed group is offered a differently verified system only as a
    // check.
    let lib = Library::new(&[
        (1, "Amiga", "Forgotten Worlds", true),
        (2, "Mega Drive", "Forgotten Worlds", true),
        (3, "ZX Spectrum", "Forgotten Village", true),
    ])
    .catalogue(1, "Forgotten Worlds (1989)(U.S. Gold)")
    .catalogue(2, "Forgotten Worlds (World) (Rev A)")
    .romm(1, "7", HASH)
    .romm(2, "7", HASH);
    let first = lib.view(&Decisions::default());
    let (_dir, path) = prefs();
    confirm_at(&path, &[lib.new_group(&first.suggestions[0])], false).unwrap();
    let grown = lib
        .catalogue(3, "Forgotten Village (1990)(Mastertronic)")
        .romm(3, "7", HASH);
    let view = grown.view(&saved(&path));
    assert_eq!(view.suggestions.len(), 1, "{:#?}", view.suggestions);
    assert_eq!(view.suggestions[0].tier, Tier::Review);
    assert!(view.suggestions[0].extends.is_some());
    assert!(batch_candidates(&view, true).is_empty());
}

/// "Not the same game" turns a suggestion down without grouping anything.
/// It holds through a reload and a RomM refresh; Undo and Suggest again
/// both let the suggestion come back, still without grouping.
#[test]
fn not_the_same_game_rejects_a_suggestion_without_grouping() {
    let lib = Library::new(&[
        (1, "ZX Spectrum", "Desperado", true),
        (2, "Master System", "Gun.Smoke", true),
    ])
    .catalogue(1, "Desperado (1987)(Topo Soft)")
    .catalogue(2, "Gun.Smoke (Europe)")
    .romm(1, "1", HASH)
    .romm(2, "1", HASH);
    let (_dir, path) = prefs();
    let view = lib.view(&saved(&path));
    assert_eq!(view.suggestions.len(), 1);
    reject_at(&path, &lib.new_group(&view.suggestions[0])).unwrap();

    // Gone, nothing grouped, and said so; the file holds it (a restart).
    let decisions = saved(&path);
    assert!(decisions.groups.is_empty());
    let after = lib.view(&decisions);
    assert!(after.suggestions.is_empty(), "{:#?}", after.suggestions);
    assert_eq!(after.separated.len(), 1);
    assert!(after.separated[0].can_undo);
    assert!(after.separated[0].entries.contains(&lib.entry(1)));

    // A RomM refresh (a stronger match, a third system) does not bring the
    // turned-down systems back; only the new system is offered on its own.
    let refreshed = lib.romm(1, "1", HASH).romm(2, "1", RommMatch::PathOnly);
    assert!(refreshed.view(&saved(&path)).suggestions.is_empty());

    // Undo: the suggestion comes back; still nothing grouped.
    let id = refreshed.view(&saved(&path)).separated[0].id.clone();
    undo_separation_at(&path, &id).unwrap();
    let back = refreshed.view(&saved(&path));
    assert_eq!(back.suggestions.len(), 1);
    assert!(back.groups.is_empty() && back.separated.is_empty());

    // Turned down again, then Suggest again: the same.
    reject_at(&path, &refreshed.new_group(&back.suggestions[0])).unwrap();
    let separated = refreshed.view(&saved(&path)).separated[0].clone();
    suggest_again_at(&path, &separated.id, &separated.igdb).unwrap();
    let again = refreshed.view(&saved(&path));
    assert_eq!(again.suggestions.len(), 1);
    assert!(again.groups.is_empty() && again.separated.is_empty());
}

/// Turning down a system offered to a confirmed group keeps only that
/// system out; the group stays as it is.
#[test]
fn not_the_same_game_for_an_addition_leaves_the_group_alone() {
    let lib = Library::new(&[
        (1, "Amiga", "Forgotten Worlds", true),
        (2, "Mega Drive", "Forgotten Worlds", true),
        (3, "ZX Spectrum", "Forgotten Village", true),
    ])
    .romm(1, "7", HASH)
    .romm(2, "7", HASH);
    let (_dir, path) = prefs();
    let first = lib.view(&saved(&path));
    confirm_at(&path, &[lib.new_group(&first.suggestions[0])], false).unwrap();
    let grown = lib.romm(3, "7", HASH);
    let offered = grown.view(&saved(&path));
    assert!(offered.suggestions[0].extends.is_some());
    reject_at(&path, &grown.new_group(&offered.suggestions[0])).unwrap();
    let after = grown.view(&saved(&path));
    assert!(after.suggestions.is_empty());
    assert_eq!(after.groups.len(), 1);
    assert_eq!(platforms(&after.groups[0].members).len(), 2);
}

/// A sequel is not a subtitle: "Sonic the Hedgehog 2" and "Sonic the
/// Hedgehog" share a start but name different games, so a shared IGDB id
/// from RomM is only a check. A title matching only up to a marked subtitle
/// is a check too, since it is also how a subtitled sequel looks ("The
/// Legend of Zelda - Link's Awakening", "Star Wars: Rogue Squadron"): never
/// in a batch, even with likely ones included, and always open to confirm
/// one game at a time.
#[test]
fn sequels_and_subtitle_only_matches_are_checked_one_game_at_a_time() {
    let lib = Library::new(&[
        (1, "Mega Drive", "Sonic the Hedgehog 2", true),
        (2, "Master System", "Sonic the Hedgehog", true),
        (3, "SNES", "Final Fight", true),
        (4, "Mega Drive", "Final Fight II", true),
        (5, "Game Boy", "Zelda", true),
        (6, "NES", "Zelda", true),
        (7, "Nintendo 64", "Star Wars", true),
        (8, "Atari 2600", "Star Wars", true),
        (9, "Game Boy", "Street Fighter II", true),
        (10, "SNES", "Street Fighter II", true),
        (11, "Mega Drive", "Columns", true),
        (12, "Game Gear", "Columns", true),
    ])
    .catalogue(1, "Sonic the Hedgehog 2 (World)")
    .catalogue(2, "Sonic The Hedgehog (USA, Europe)")
    .catalogue(3, "Final Fight (USA)")
    .catalogue(4, "Final Fight II (Europe)")
    .catalogue(5, "Legend of Zelda, The - Link's Awakening (USA, Europe)")
    .catalogue(6, "Legend of Zelda, The (USA)")
    .catalogue(7, "Star Wars: Rogue Squadron (USA)")
    .catalogue(8, "Star Wars (1983)(Parker Brothers)")
    .catalogue(9, "Street Fighter II (USA, Europe) (SGB Enhanced)")
    .catalogue(10, "Street Fighter II: The World Warrior (Japan)")
    .catalogue(11, "Columns (World)")
    .catalogue(12, "Columns (USA, Europe)");
    let pairs = [(1, "1"), (2, "1"), (3, "2"), (4, "2"), (5, "3"), (6, "3")]
        .into_iter()
        .chain([
            (7, "4"),
            (8, "4"),
            (9, "5"),
            (10, "5"),
            (11, "6"),
            (12, "6"),
        ]);
    let lib = pairs.fold(lib, |lib, (id, igdb)| lib.romm(id, igdb, HASH));
    let view = lib.view(&Decisions::default());
    let tiers: BTreeMap<&str, Tier> = view
        .suggestions
        .iter()
        .map(|s| (s.igdb.as_str(), s.tier))
        .collect();
    assert_eq!(
        tiers.get("1"),
        Some(&Tier::Review),
        "Sonic: {:#?}",
        view.suggestions
    );
    assert_eq!(tiers.get("2"), Some(&Tier::Review), "Final Fight");
    assert_eq!(tiers.get("3"), Some(&Tier::Review), "Zelda");
    assert_eq!(tiers.get("4"), Some(&Tier::Review), "Star Wars");
    assert_eq!(tiers.get("5"), Some(&Tier::Review), "Street Fighter II");
    assert_eq!(tiers.get("6"), Some(&Tier::Strong), "the same title");
    let batch = |include| -> Vec<&str> {
        batch_candidates(&view, include)
            .iter()
            .map(|s| s.igdb.as_str())
            .collect()
    };
    assert_eq!(batch(false), ["6"], "only the same title");
    assert_eq!(batch(true), ["6"], "not even with likely ones included");
}

/// Two systems' files verified under one title are offered without RomM, in
/// full catalogue names, apart from the suggestions a batch confirms. An
/// unverified file with that title, a BIOS file, a sequel and a title RomM
/// gives different games are not.
#[test]
fn the_same_verified_title_on_other_systems_is_offered_without_romm() {
    let lib = Library::new(&[
        (1, "Mega Drive", "Zed", true),
        (2, "Game Gear", "Zed", true),
        (3, "NES", "Zed", false),
        (4, "Mega Drive", "Zed 2", true),
        (5, "NES", "Boot", true),
        (6, "SNES", "Boot", true),
        (7, "NES", "Tetris", true),
        (8, "Game Boy", "Tetris", true),
        (9, "SNES", "Tetris", true),
    ])
    .catalogue(1, "Zed (Europe) (Rev 1)")
    .catalogue(2, "Zed (Japan)")
    .catalogue(4, "Zed 2 (Europe)")
    .catalogue(5, "[BIOS] Boot (USA)")
    .catalogue(6, "[BIOS] Boot (USA)")
    .catalogue(7, "Tetris (USA)")
    .catalogue(8, "Tetris (World)")
    .catalogue(9, "Tetris (Japan)")
    .romm(7, "200", HASH)
    .romm(8, "201", HASH);
    let view = lib.view(&Decisions::default());
    assert!(view.suggestions.is_empty(), "{:#?}", view.suggestions);
    assert!(batch_candidates(&view, true).is_empty(), "never in a batch");
    assert!(view.groups.is_empty(), "nothing is grouped unasked");
    let found: Vec<&SameTitle> = view.same_title(lib.entry(1)).collect();
    assert_eq!(found.len(), 1);
    let shown: Vec<(&str, &str)> = found[0]
        .members
        .iter()
        .map(|m| (m.member.platform.as_str(), m.names[0].as_str()))
        .collect();
    assert_eq!(
        shown,
        [
            ("Game Gear", "Zed (Japan)"),
            ("Mega Drive", "Zed (Europe) (Rev 1)")
        ]
    );
    assert!(found[0].group.is_some());
    assert!(!found[0].romm_differs);
    for id in [3, 4, 5, 6] {
        assert_eq!(view.same_title(lib.entry(id)).count(), 0, "file {id}");
    }
    // RomM's id differs for each system's version of many games: said, and
    // still only for the person to decide.
    let tetris: Vec<&SameTitle> = view.same_title(lib.entry(9)).collect();
    assert_eq!(tetris[0].members.len(), 3);
    assert!(tetris[0].romm_differs && tetris[0].group.is_some());
}

/// Grouping the same title is the person's own group: kept through a
/// rebuild, then a third system is offered as an addition, and Ungroup
/// keeps it apart until undone.
#[test]
fn a_same_title_group_is_saved_extended_and_ungrouped_like_any_other() {
    let (_dir, path) = prefs();
    let lib = Library::new(&[
        (1, "Mega Drive", "Zed", true),
        (2, "Game Gear", "Zed", true),
        (3, "Master System", "Zed", true),
    ])
    .catalogue(1, "Zed (Europe)")
    .catalogue(2, "Zed (Japan)");
    let offer = |lib: &Library, decisions: &Decisions| {
        let view = lib.view(decisions);
        let group = view
            .same_title(lib.entry(1))
            .next()
            .and_then(|same| same.group.clone());
        group.map(|group| {
            NewGroup::from_same_title(&group, &lib.index, &lib.files, &lib.romm).unwrap()
        })
    };
    let first = offer(&lib, &Decisions::default()).unwrap();
    assert!(first.members.iter().all(|m| m.igdb.is_none()), "{first:?}");
    confirm_at(&path, &[first], false).unwrap();
    let decisions = saved(&path);
    let view = lib.view(&decisions);
    assert_eq!(view.groups[0].saved.tier, Tier::Manual);
    assert_eq!(platforms(&view.groups[0].members).len(), 2);
    assert!(offer(&lib, &decisions).is_none(), "nothing left to group");

    let lib = lib.catalogue(3, "Zed (Brazil)");
    let more = offer(&lib, &decisions).expect("the third system");
    assert_eq!(more.extends.as_ref(), Some(&decisions.groups[0].id));
    confirm_at(&path, &[more], false).unwrap();
    let decisions = saved(&path);
    assert_eq!(platforms(&lib.view(&decisions).groups[0].members).len(), 3);

    ungroup_at(&path, &decisions.groups[0].id).unwrap();
    let view = lib.view(&saved(&path));
    assert!(view.groups.is_empty());
    assert_eq!(view.same_title(lib.entry(1)).count(), 0, "kept apart");
    assert!(view.separated[0].can_undo);
    undo_separation_at(&path, &view.separated[0].id).unwrap();
    assert_eq!(saved(&path).groups, decisions.groups);
}

/// "Not the same game" holds for the title and for RomM's id of the same
/// files, until the person undoes it.
#[test]
fn not_the_same_game_holds_for_a_title_and_for_romms_id() {
    let (_dir, path) = prefs();
    let lib = Library::new(&[(1, "Arcade", "Zed", true), (2, "NES", "Zed", true)])
        .catalogue(1, "Zed")
        .catalogue(2, "Zed (USA)")
        .romm(1, "9", HASH)
        .romm(2, "9", HASH);
    let view = lib.view(&Decisions::default());
    assert_eq!(view.suggestions.len(), 1);
    let group = view
        .same_title(lib.entry(1))
        .next()
        .and_then(|same| same.group.clone())
        .unwrap();
    let new = NewGroup::from_same_title(&group, &lib.index, &lib.files, &lib.romm).unwrap();
    reject_at(&path, &new).unwrap();
    let view = lib.view(&saved(&path));
    assert_eq!(view.same_title(lib.entry(1)).count(), 0);
    assert!(view.suggestions.is_empty(), "{:#?}", view.suggestions);
    undo_separation_at(&path, &view.separated[0].id).unwrap();
    let view = lib.view(&saved(&path));
    assert_eq!(view.same_title(lib.entry(1)).count(), 1);
    assert_eq!(view.suggestions.len(), 1);
}

/// Each saved member is looked up, not searched for: with thousands of
/// suggestions in a large library a search for each took over a minute.
#[test]
fn a_large_library_with_many_suggestions_is_grouped_quickly() {
    let titles: Vec<String> = (0..20_000).map(|n| format!("Game {n}")).collect();
    let games: Vec<(i64, &str, &str, bool)> = titles
        .iter()
        .enumerate()
        .flat_map(|(n, title)| {
            let id = n as i64 * 2;
            [
                (id, "NES", title.as_str(), true),
                (id + 1, "SNES", title.as_str(), true),
            ]
        })
        .collect();
    let mut lib = Library::new(&games);
    for (id, ..) in &games {
        lib = lib.romm(*id, &(id / 2).to_string(), HASH);
    }
    let started = std::time::Instant::now();
    let view = lib.view(&Decisions::default());
    assert_eq!(view.suggestions.len(), titles.len());
    // Searching needed 40,000 times 40,000 comparisons, minutes in a test build.
    assert!(started.elapsed().as_secs() < 30, "{:?}", started.elapsed());
}
