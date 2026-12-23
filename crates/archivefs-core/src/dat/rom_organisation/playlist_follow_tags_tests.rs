//! A stop after each step of "tag, then picture" ends in a whole state.
//! Scratch folders only.

use super::*;
use crate::dat::rom_organisation::playlist_follow::{
    FollowKind, Target, events_of, record_planned_steps,
};
use crate::es_de_media_follow::{plan, prepare_following_tags};

struct World {
    _temp: tempfile::TempDir,
    journal: PathBuf,
    roms: PathBuf,
    media: PathBuf,
    gamelists: PathBuf,
    moves: BTreeMap<PathBuf, PathBuf>,
    step: TagStep,
}

fn world() -> World {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().to_path_buf();
    let roms = root.join("ROMs");
    let media = root.join("ES-DE/downloaded_media");
    let gamelists = root.join("ES-DE/gamelists");
    let journal = root.join("journal");
    std::fs::create_dir_all(roms.join("snes")).unwrap();
    std::fs::create_dir_all(gamelists.join("snes")).unwrap();
    std::fs::create_dir_all(&journal).unwrap();
    for name in ["Old", "Two"] {
        let file = media.join(format!("snes/covers/{name}.png"));
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, name.as_bytes()).unwrap();
    }
    let tag = |n: &str| {
        media
            .join(format!("snes/covers/{n}.png"))
            .to_string_lossy()
            .into_owned()
    };
    std::fs::write(
        gamelists.join("snes/gamelist.xml"),
        format!(
            "<gameList>\n<game><path>./Old.sfc</path><image>{}</image></game>\n<game><path>./Two.sfc</path><image>{}</image></game>\n</gameList>\n",
            tag("Old"),
            tag("Two")
        ),
    )
    .unwrap();
    let moves = BTreeMap::from([
        (roms.join("snes/Old.sfc"), roms.join("snes/New.sfc")),
        (roms.join("snes/Two.sfc"), roms.join("snes/Three.sfc")),
    ]);
    let roots = vec![roms.clone()];
    let planned = plan(&media, &gamelists, &roots, &moves);
    let prep = prepare_following_tags(&planned, &media, &gamelists, &roots);
    assert_eq!(prep.steps.len(), 1, "{prep:?}");
    assert_eq!(prep.steps[0].pictures.len(), 2);
    assert!(
        record_planned_steps(
            Target::EsDeMedia,
            &journal,
            &["h1"],
            FollowKind::Follow,
            &moves,
            &prep.plan.renames,
            &prep.plan.identities,
            &prep.steps,
        )
        .is_none()
    );
    let step = prep.steps[0].clone();
    World {
        _temp: temp,
        journal,
        roms,
        media,
        gamelists,
        moves,
        step,
    }
}

impl World {
    fn gamelist(&self) -> String {
        std::fs::read_to_string(self.gamelists.join("snes/gamelist.xml")).unwrap()
    }
    fn cover(&self, name: &str) -> bool {
        self.media.join(format!("snes/covers/{name}.png")).exists()
    }
    /// The tag written (the first step of the change).
    fn write_tags(&self) {
        let text = self.gamelist();
        let new = swap_tags(&text, &self.step.tags).unwrap().unwrap();
        std::fs::write(self.gamelists.join("snes/gamelist.xml"), new).unwrap();
    }
    fn rename(&self, from: &str, to: &str) {
        std::fs::rename(
            self.media.join(format!("snes/covers/{from}.png")),
            self.media.join(format!("snes/covers/{to}.png")),
        )
        .unwrap();
    }
    fn settle(&self, kind: FollowKind) -> Vec<String> {
        settle_open_steps(&self.journal, &["h1"], kind, false)
    }
    fn open(&self) -> usize {
        open_steps(&self.journal, &["h1"])
    }
}

#[test]
fn stop_before_the_first_tag_changes_nothing_and_stays_for_the_normal_follow() {
    let w = world();
    let before = w.gamelist();
    assert_eq!(w.open(), 1);
    w.settle(FollowKind::Follow);
    assert_eq!(w.gamelist(), before);
    assert!(w.cover("Old") && w.cover("Two"));
    assert_eq!(w.open(), 1, "the normal follow still has to run");
}

#[test]
fn stop_after_the_tags_finishes_both_pictures() {
    let w = world();
    w.write_tags();
    w.settle(FollowKind::Follow);
    assert!(w.cover("New") && w.cover("Three"));
    assert!(!w.cover("Old") && !w.cover("Two"));
    assert!(w.gamelist().contains("covers/New.png") && w.gamelist().contains("covers/Three.png"));
    assert_eq!(w.open(), 0);
}

#[test]
fn stop_after_one_picture_finishes_the_other() {
    let w = world();
    w.write_tags();
    w.rename("Old", "New");
    w.settle(FollowKind::Follow);
    assert!(w.cover("New") && w.cover("Three"));
    assert_eq!(w.open(), 0);
}

#[test]
fn stop_after_the_last_picture_only_closes_the_record() {
    let w = world();
    w.write_tags();
    w.rename("Old", "New");
    w.rename("Two", "Three");
    let before = w.gamelist();
    w.settle(FollowKind::Follow);
    assert_eq!(w.gamelist(), before);
    assert_eq!(w.open(), 0);
}

#[test]
fn a_taken_new_name_puts_that_tag_back() {
    let w = world();
    w.write_tags();
    std::fs::write(w.media.join("snes/covers/New.png"), b"someone else's").unwrap();
    w.settle(FollowKind::Follow);
    assert_eq!(
        std::fs::read(w.media.join("snes/covers/New.png")).unwrap(),
        b"someone else's"
    );
    assert!(w.cover("Old"), "the picture keeps its name");
    assert!(w.gamelist().contains("covers/Old.png"), "{}", w.gamelist());
    assert!(w.cover("Three"), "the other picture finished");
    assert!(w.gamelist().contains("covers/Three.png"));
}

#[test]
fn a_gamelist_es_de_changed_since_is_left_alone_and_the_record_stays_open() {
    let w = world();
    w.write_tags();
    let edited = format!("{}<!-- ES-DE wrote this -->\n", w.gamelist());
    std::fs::write(w.gamelists.join("snes/gamelist.xml"), &edited).unwrap();
    let lines = w.settle(FollowKind::Follow);
    assert_eq!(w.gamelist(), edited);
    assert!(w.cover("Old") && w.cover("Two"));
    assert_eq!(w.open(), 1);
    assert!(
        lines.iter().any(|l| l.contains("has changed since")),
        "{lines:?}"
    );
    // Not repeated in History on every start.
    let notes = events_of(&w.journal, "h1")
        .iter()
        .filter(|e| e.planned && !e.skipped.is_empty())
        .count();
    w.settle(FollowKind::Follow);
    let again = events_of(&w.journal, "h1")
        .iter()
        .filter(|e| e.planned && !e.skipped.is_empty())
        .count();
    assert_eq!(notes, again);
}

#[test]
fn es_de_open_waits_and_changes_nothing() {
    let w = world();
    w.write_tags();
    let before = w.gamelist();
    settle_open_steps(&w.journal, &["h1"], FollowKind::Follow, true);
    assert_eq!(w.gamelist(), before);
    assert!(w.cover("Old"));
    assert_eq!(w.open(), 1);
}

#[test]
fn an_undo_after_a_half_step_ends_in_the_whole_old_state() {
    let w = world();
    let before = w.gamelist();
    w.write_tags();
    w.rename("Old", "New"); // one picture ahead, one behind
    w.settle(FollowKind::Undo);
    assert!(w.cover("Old") && w.cover("Two"));
    assert!(!w.cover("New"));
    assert_eq!(w.gamelist(), before);
    assert_eq!(w.open(), 0);
    let _ = (&w.roms, &w.moves);
}
