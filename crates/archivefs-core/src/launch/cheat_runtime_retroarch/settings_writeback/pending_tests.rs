use super::super::{kept_aside, lock_settings_file, write_back, write_back_checked};
use super::*;
use crate::launch::cheat_runtime::{
    MARKER_SCHEMA_VERSION, MarkerState, WORKSPACE_MARKER_NAME, WorkspaceMarker, start_ticks,
};
use crate::save_snapshots::tree_restore::safety::EmulatorQuiescence;
use std::cell::Cell;
use std::os::unix::fs::PermissionsExt;

const REAL: &str = "video_fullscreen = \"false\"\naudio_volume = \"0.000000\"\n";

/// A launch folder as a cheat launch leaves it when its EmuWiz is gone.
struct Launch {
    approved: PathBuf,
    root: PathBuf,
    real: PathBuf,
    data: PathBuf,
}

fn folder(base: &Path) -> PathBuf {
    let approved = base.join("retroarch-launches");
    fs::create_dir_all(&approved).unwrap();
    fs::set_permissions(&approved, fs::Permissions::from_mode(0o700)).unwrap();
    approved
}

/// `owner`: the EmuWiz that made it (pid, start ticks). The default is a
/// process that is gone.
fn launch(base: &Path, id: &str, created: u64, owner: (u32, Option<u64>)) -> Launch {
    let approved = folder(base);
    let root = approved.join(format!("{WORKSPACE_DIR_PREFIX}{id}"));
    fs::create_dir_all(root.join("profile")).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let real = base.join("retroarch.cfg");
    if !real.exists() {
        fs::write(&real, REAL).unwrap();
    }
    let data = base.join("data");
    let launched = fs::read_to_string(&real).unwrap();
    fs::write(root.join(AT_LAUNCH_FILE), &launched).unwrap();
    fs::write(root.join("profile/retroarch.cfg"), &launched).unwrap();
    let marker = WorkspaceMarker {
        schema_version: MARKER_SCHEMA_VERSION,
        created_by: "emuwiz".into(),
        launch_id: id.into(),
        game_identity: "abcdef0123456789".into(),
        adapter_id: "retroarch".into(),
        plan_digest: format!("digest-{id}"),
        cheat_ids: vec![],
        created_unix: created,
        owner_pid: owner.0,
        owner_start_ticks: owner.1,
        state: MarkerState::EmulatorStarted,
        emulator_pid: Some(gone_pid()),
        settings_waiting: Some(SettingsWaiting {
            game: format!("Game {id}"),
            copy: root.join("profile/retroarch.cfg"),
            real: real.clone(),
            owned: vec!["cheat_database_path".into()],
            launch_root: root.clone(),
            backup_dir: data.join("backups"),
            kept_dir: data.join("kept"),
            home: None,
            boot_id: Some("boot-then".into()),
            launched_at_ms: Some(1000),
            program: None,
            state: WaitingState::Waiting,
            handed_over: false,
            reason: None,
            kept_file: None,
            override_paths: None,
            absent_at_launch: false,
        }),
    };
    fs::write(
        root.join(WORKSPACE_MARKER_NAME),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    Launch {
        approved,
        root,
        real,
        data,
    }
}

/// A process id that is not running.
fn gone_pid() -> u32 {
    (4_000_000..4_100_000)
        .find(|pid| !Path::new("/proc").join(pid.to_string()).exists())
        .unwrap()
}

/// RetroArch saves the copy on exit with these values changed.
fn played(l: &Launch, edits: &[(&str, &str)]) {
    let mut text = fs::read_to_string(l.root.join(AT_LAUNCH_FILE)).unwrap();
    for (k, v) in edits {
        text = text
            .lines()
            .map(|line| {
                if line.starts_with(&format!("{k} ")) {
                    format!("{k} = \"{v}\"\n")
                } else {
                    format!("{line}\n")
                }
            })
            .collect();
    }
    fs::write(l.root.join("profile/retroarch.cfg"), text).unwrap();
}

fn state(l: &Launch) -> SettingsWaiting {
    read_journal(&l.approved, &l.root)
        .unwrap()
        .settings_waiting
        .unwrap()
}

fn free(_: &Path) -> Result<(), String> {
    Ok(())
}

fn closed(_: &SettingsWaiting) -> Result<(), &'static str> {
    Ok(())
}

fn running(_: &SettingsWaiting) -> Result<(), &'static str> {
    Err(STILL_OPEN)
}

/// EmuWiz ends while RetroArch runs; RetroArch closes; EmuWiz starts: the
/// settings from play are in the player's file, once.
#[test]
fn settings_from_play_are_saved_at_the_next_start_once_retroarch_has_closed() {
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "a", 10, (gone_pid(), None));
    played(&l, &[("video_fullscreen", "true")]);
    // Still running at the next start: nothing written, everything kept.
    let first = resume_with(std::slice::from_ref(&l.approved), &[], &free, &running);
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].state, WaitingState::Waiting);
    assert!(!first[0].closed_proven_now);
    assert!(
        first[0]
            .words()
            .contains("Settings from Game a are waiting to be saved")
    );
    assert_eq!(fs::read_to_string(&l.real).unwrap(), REAL);
    assert!(state(&l).waiting());
    // The launch folder is never removed while they wait.
    let roots = crate::launch::cheat_runtime::CheatRuntimeRoots {
        approved_root: l.approved.clone(),
    };
    assert!(
        crate::launch::cheat_runtime::cleanup_stale_workspace(&roots, &l.root, u64::MAX / 2, 0)
            .is_err()
    );
    assert!(l.root.exists());
    // Closed now.
    let second = resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed);
    assert_eq!(second[0].state, WaitingState::Saved);
    assert!(second[0].closed_proven_now);
    assert_eq!(second[0].words(), "Settings from Game a were saved.");
    assert!(
        fs::read_to_string(&l.real)
            .unwrap()
            .contains("video_fullscreen = \"true\"")
    );
    assert_eq!(state(&l).state, WaitingState::Saved);
    // Running it again changes nothing and says nothing.
    let after = fs::read(&l.real).unwrap();
    assert!(resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed).is_empty());
    assert_eq!(fs::read(&l.real).unwrap(), after);
}

/// "Cannot tell" is never taken for closed; another computer start is
/// proof; the same start needs the launch's own check to say closed.
#[test]
fn only_a_proven_close_or_another_computer_start_counts() {
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "b", 10, (gone_pid(), None));
    let part = state(&l);
    let asked = Cell::new(0);
    let still = || {
        asked.set(asked.get() + 1);
        EmulatorQuiescence::Running
    };
    assert_eq!(
        proven_closed_with(&part, Some("boot-later".into()), &still),
        Ok(())
    );
    assert_eq!(asked.get(), 0, "another start needs no process look");
    assert_eq!(
        proven_closed_with(&part, Some("boot-then".into()), &still),
        Err(STILL_OPEN)
    );
    assert_eq!(
        proven_closed_with(&part, Some("boot-then".into()), &|| {
            EmulatorQuiescence::Unknown
        }),
        Err(CANNOT_TELL)
    );
    // The start unknown: the process look decides, and unknown stays unknown.
    assert_eq!(
        proven_closed_with(&part, None, &|| EmulatorQuiescence::Unknown),
        Err(CANNOT_TELL)
    );
    assert_eq!(
        proven_closed_with(&part, Some("boot-then".into()), &|| {
            EmulatorQuiescence::Closed
        }),
        Ok(())
    );
}

/// A process id used again by another program is not the EmuWiz that made
/// the launch; a running EmuWiz finishes its own launch itself.
#[test]
fn a_reused_process_number_is_not_the_launchs_emuwiz_and_a_live_one_is_left_alone() {
    let me = std::process::id();
    let ticks = start_ticks(me);
    assert!(ticks.is_some());
    let d = tempfile::tempdir().unwrap();
    let mine = launch(d.path(), "live", 10, (me, ticks));
    let reused = launch(d.path(), "reused", 20, (me, ticks.map(|t| t + 1)));
    played(&mine, &[("video_fullscreen", "true")]);
    played(&reused, &[("audio_volume", "-3.000000")]);
    let done = resume_with(std::slice::from_ref(&mine.approved), &[], &free, &closed);
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].launch_root, reused.root);
    assert!(state(&mine).waiting(), "left to the EmuWiz that runs it");
    let now = fs::read_to_string(&mine.real).unwrap();
    assert!(now.contains("audio_volume = \"-3.000000\""));
    assert!(now.contains("video_fullscreen = \"false\""));
    // Handed over by its EmuWiz: finished by the look.
    crate::launch::cheat_runtime::update_settings_waiting(&mine.approved, &mine.root, |slot| {
        slot.as_mut().unwrap().handed_over = true;
    })
    .unwrap();
    let done = resume_with(std::slice::from_ref(&mine.approved), &[], &free, &closed);
    assert_eq!(done[0].state, WaitingState::Saved);
}

/// While a RetroArch may be open on the player's own settings nothing is
/// written (it writes them itself on exit).
#[test]
fn nothing_is_written_while_retroarch_is_open_on_the_players_own_settings() {
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "c", 10, (gone_pid(), None));
    played(&l, &[("video_fullscreen", "true")]);
    let busy = |_: &Path| -> Result<(), String> {
        Err(crate::cheat_finder::running_guard::OWN_SETTINGS_IN_USE.into())
    };
    let r = resume_with(std::slice::from_ref(&l.approved), &[], &busy, &closed);
    assert_eq!(r[0].state, WaitingState::Waiting);
    assert!(
        r[0].reason
            .as_deref()
            .unwrap()
            .contains("they are saved after it closes")
    );
    assert_eq!(fs::read_to_string(&l.real).unwrap(), REAL);
    assert!(state(&l).waiting());
}

/// A setting changed meanwhile keeps its newer value; the one from play is
/// kept for the player, never lost.
#[test]
fn a_setting_changed_meanwhile_is_kept_aside_not_overwritten() {
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "e", 10, (gone_pid(), None));
    played(
        &l,
        &[("audio_volume", "-3.000000"), ("video_fullscreen", "true")],
    );
    fs::write(&l.real, REAL.replace("0.000000", "-9.000000")).unwrap();
    let r = resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed);
    assert_eq!(r[0].state, WaitingState::KeptAside);
    let now = fs::read_to_string(&l.real).unwrap();
    assert!(now.contains("audio_volume = \"-9.000000\""));
    assert!(now.contains("video_fullscreen = \"true\""));
    let kept = kept_aside::list(&l.data.join("kept"));
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].settings, vec!["audio_volume".to_string()]);
    assert_eq!(kept[0].game, "Game e");
    // The player's choice, then Undo.
    kept_aside::use_the_games(&kept[0].file, &l.data.join("backups"), &free).unwrap();
    assert!(
        fs::read_to_string(&l.real)
            .unwrap()
            .contains("audio_volume = \"-3.000000\"")
    );
    kept_aside::undo(&kept[0].file, &l.data.join("backups"), &free).unwrap();
    assert_eq!(fs::read_to_string(&l.real).unwrap(), now);
    kept_aside::keep_the_current(&kept[0].file).unwrap();
    assert_eq!(fs::read_to_string(&l.real).unwrap(), now);
    assert!(kept_aside::use_the_games(&kept[0].file, &l.data.join("backups"), &free).is_err());
}

/// A write that fails keeps everything and is tried again.
#[test]
fn a_failed_write_keeps_everything_and_is_tried_again() {
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "f", 10, (gone_pid(), None));
    played(&l, &[("video_fullscreen", "true")]);
    // The folder of the player's settings cannot be written to.
    let parent = l.real.parent().unwrap().to_path_buf();
    let kept_mode = fs::metadata(&parent).unwrap().permissions().mode();
    fs::create_dir_all(l.data.join("backups")).unwrap();
    fs::create_dir_all(l.data.join("kept")).unwrap();
    fs::set_permissions(&parent, fs::Permissions::from_mode(0o500)).unwrap();
    let r = resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed);
    fs::set_permissions(&parent, fs::Permissions::from_mode(kept_mode)).unwrap();
    if r[0].state == WaitingState::Saved {
        // Run with rights that ignore folder permissions: nothing to prove.
        return;
    }
    assert_eq!(r[0].state, WaitingState::Waiting);
    assert!(
        r[0].reason
            .as_deref()
            .unwrap()
            .contains("could not be written")
    );
    assert_eq!(fs::read_to_string(&l.real).unwrap(), REAL);
    assert!(l.root.join("profile/retroarch.cfg").exists());
    let again = resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed);
    assert_eq!(again[0].state, WaitingState::Saved);
}

/// A program being started at that moment holds a copy of every open file
/// until it runs. A lock let go is free all the same: the next look finds
/// the launch, and the settings file is not taken for busy.
#[test]
fn a_lock_let_go_is_free_although_a_starting_program_still_has_a_copy() {
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "copy", 10, (gone_pid(), None));
    let held = hold(&l.root).unwrap();
    let copy = held.file.try_clone().unwrap();
    assert!(hold(&l.root).is_none(), "held until it is let go");
    drop(held);
    assert_eq!(
        resume_with(std::slice::from_ref(&l.approved), &[], &free, &running).len(),
        1
    );
    drop(copy);

    let held = lock_settings_file(&l.data, &l.real).unwrap();
    let copy = held.file.try_clone().unwrap();
    drop(held);
    assert!(lock_settings_file(&l.data, &l.real).is_ok());
    drop(copy);
}

/// EmuWiz stopped after the replace but before the journal said so: the
/// next look finds the values already there and changes nothing.
#[test]
fn a_crash_after_the_write_is_finished_without_writing_again() {
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "g", 10, (gone_pid(), None));
    played(&l, &[("video_fullscreen", "true")]);
    let written = REAL.replace("\"false\"", "\"true\"");
    fs::write(&l.real, &written).unwrap();
    let r = resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed);
    assert_eq!(r[0].state, WaitingState::NothingChanged);
    assert_eq!(fs::read_to_string(&l.real).unwrap(), written);
    assert!(
        !l.data.join("backups").exists(),
        "nothing written, no backup"
    );
}

/// Two launches wait: they are finished in the order they were played; the
/// later one's own changes are saved, and its value for a setting the first
/// one changed meanwhile is kept for the player.
#[test]
fn two_waiting_launches_are_finished_in_the_order_they_were_played() {
    let d = tempfile::tempdir().unwrap();
    let first = launch(d.path(), "first", 10, (gone_pid(), None));
    let second = launch(d.path(), "second", 20, (gone_pid(), None));
    played(&first, &[("audio_volume", "-3.000000")]);
    played(
        &second,
        &[("audio_volume", "-6.000000"), ("video_fullscreen", "true")],
    );
    let r = resume_with(std::slice::from_ref(&first.approved), &[], &free, &closed);
    let order: Vec<_> = r.iter().map(|i| i.game.as_str()).collect();
    assert_eq!(order, ["Game first", "Game second"]);
    assert_eq!(r[0].state, WaitingState::Saved);
    assert_eq!(r[1].state, WaitingState::KeptAside);
    let now = fs::read_to_string(&first.real).unwrap();
    assert!(now.contains("audio_volume = \"-3.000000\""));
    assert!(now.contains("video_fullscreen = \"true\""));
    assert_eq!(
        kept_aside::list(&second.data.join("kept"))[0].settings,
        vec!["audio_volume".to_string()]
    );
}

/// A journal from before this change has no settings part: nothing is
/// promised, nothing changed, nothing said.
#[test]
fn an_older_journal_without_a_settings_part_is_left_alone() {
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "old", 10, (gone_pid(), None));
    let mut marker = read_journal(&l.approved, &l.root).unwrap();
    marker.settings_waiting = None;
    let mut json: serde_json::Value = serde_json::to_value(&marker).unwrap();
    json.as_object_mut().unwrap().remove("settings_waiting");
    fs::write(
        l.root.join(WORKSPACE_MARKER_NAME),
        serde_json::to_vec(&json).unwrap(),
    )
    .unwrap();
    played(&l, &[("video_fullscreen", "true")]);
    assert!(read_journal(&l.approved, &l.root).is_ok(), "still read");
    assert!(resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed).is_empty());
    assert_eq!(fs::read_to_string(&l.real).unwrap(), REAL);
}

/// The journal never holds a settings value; the copies are private.
#[test]
fn the_journal_holds_no_value_and_the_copies_are_private() {
    let d = tempfile::tempdir().unwrap();
    let approved = folder(d.path());
    let root = approved.join(format!("{WORKSPACE_DIR_PREFIX}rec"));
    fs::create_dir_all(root.join("profile")).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let l = launch(d.path(), "rec", 10, (gone_pid(), None));
    fs::remove_file(root.join(AT_LAUNCH_FILE)).unwrap();
    let account = "cheevos_username = \"player-name\"\n";
    let w = SettingsWriteback {
        copy: root.join("profile/retroarch.cfg"),
        real: l.real.clone(),
        launched: format!("{REAL}{account}"),
        real_sha256: [0; 32],
        owned: vec![],
        launch_root: root.clone(),
        backup_dir: l.data.join("backups"),
        home: None,
        kept_dir: l.data.join("kept"),
        game: "Game rec".into(),
        override_paths: None,
        absent_at_launch: false,
        template: String::new(),
    };
    record(&w, None, None).unwrap();
    let journal = fs::read_to_string(root.join(WORKSPACE_MARKER_NAME)).unwrap();
    assert!(!journal.contains("player-name"));
    assert!(state(&l).waiting());
    let at_launch = root.join(AT_LAUNCH_FILE);
    assert_eq!(
        fs::metadata(&at_launch).unwrap().permissions().mode() & 0o777,
        0o600
    );
    // The settings as launched hold no account value, only the named gap.
    let kept = fs::read_to_string(at_launch).unwrap();
    assert!(!kept.contains("player-name"), "{kept}");
    assert!(kept.contains("# cheevos_username: left out"), "{kept}");
    assert!(kept.contains("video_fullscreen"), "{kept}");
}

/// A picture-style start (APOLLO) as it is left when EmuWiz closes while
/// RetroArch runs: its own private folder with the copy and the journal.
fn style_launch(base: &Path, name: &str) -> (PathBuf, PathBuf, SettingsWriteback) {
    let style_root = base.join("apollo");
    fs::create_dir_all(&style_root).unwrap();
    let root = style_root.join(format!("session-{name}"));
    fs::create_dir_all(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let real = base.join("retroarch.cfg");
    fs::write(&real, REAL).unwrap();
    fs::write(root.join("retroarch.cfg"), REAL).unwrap();
    let w = SettingsWriteback {
        copy: root.join("retroarch.cfg"),
        real: real.clone(),
        launched: REAL.into(),
        real_sha256: [0; 32],
        owned: vec!["video_shader".into()],
        launch_root: root.clone(),
        backup_dir: base.join("data/retroarch-settings-backups"),
        home: None,
        kept_dir: base.join("data/retroarch-settings-kept"),
        game: format!("Style {name}"),
        override_paths: None,
        absent_at_launch: false,
        template: String::new(),
    };
    record_style(&w, None, None).unwrap();
    (style_root, root, w)
}

/// The journal names an EmuWiz that is gone (as after it was closed).
fn owner_gone(root: &Path) {
    let path = root.join(STYLE_JOURNAL);
    let mut journal: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    journal["owner_pid"] = gone_pid().into();
    fs::write(&path, serde_json::to_vec(&journal).unwrap()).unwrap();
}

/// EmuWiz closed during a picture-style start: the settings are saved at
/// the next start once RetroArch is proven closed, and the style folder
/// goes only then.
#[test]
fn a_picture_style_start_also_survives_an_emuwiz_restart() {
    let d = tempfile::tempdir().unwrap();
    let (style_root, root, w) = style_launch(d.path(), "1");
    assert_eq!(
        fs::metadata(root.join(STYLE_JOURNAL))
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o600
    );
    let styles = std::slice::from_ref(&style_root);
    // Its own EmuWiz still runs: it finishes the start itself.
    assert!(resume_with(&[], styles, &free, &closed).is_empty());
    owner_gone(&root);
    fs::write(&w.copy, REAL.replace("\"false\"", "\"true\"")).unwrap();
    // Still running: nothing written, everything kept.
    let r = resume_with(&[], styles, &free, &running);
    assert_eq!(r[0].state, WaitingState::Waiting);
    assert_eq!(r[0].game, "Style 1");
    assert_eq!(fs::read_to_string(&w.real).unwrap(), REAL);
    assert!(root.join("retroarch.cfg").exists());
    // Closed: saved, and the folder has done its work.
    let r = resume_with(&[], styles, &free, &closed);
    assert_eq!(r[0].state, WaitingState::Saved);
    assert!(
        fs::read_to_string(&w.real)
            .unwrap()
            .contains("video_fullscreen = \"true\"")
    );
    assert!(!root.exists());
    assert!(resume_with(&[], styles, &free, &closed).is_empty());
}

/// The style start's own EmuWiz could not save: everything stays, handed
/// over to the next look, which finishes it.
#[test]
fn a_picture_style_save_that_fails_in_session_is_kept_and_finished_later() {
    let d = tempfile::tempdir().unwrap();
    let (style_root, root, w) = style_launch(d.path(), "2");
    fs::write(&w.copy, REAL.replace("\"false\"", "\"true\"")).unwrap();
    assert!(!finish_style_in_session(
        &root,
        &Writeback::NotSaved("the file could not be written".into())
    ));
    assert!(root.join(AT_LAUNCH_FILE).exists());
    let r = resume_with(&[], std::slice::from_ref(&style_root), &free, &closed);
    assert_eq!(r[0].state, WaitingState::Saved);
    assert!(!root.exists());
    // A finished one in session: the folder may go.
    let (_, root, _) = style_launch(d.path(), "3");
    assert!(finish_style_in_session(&root, &Writeback::NothingChanged));
}

/// Only a style folder provably EmuWiz's is read: never a link, never one
/// others can write to.
#[test]
fn a_style_folder_that_is_not_provably_ours_is_left_alone() {
    let d = tempfile::tempdir().unwrap();
    let (style_root, root, w) = style_launch(d.path(), "4");
    owner_gone(&root);
    fs::write(&w.copy, REAL.replace("\"false\"", "\"true\"")).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(resume_with(&[], std::slice::from_ref(&style_root), &free, &closed).is_empty());
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let link = style_root.join("session-link");
    std::os::unix::fs::symlink(&root, &link).unwrap();
    let r = resume_with(&[], std::slice::from_ref(&style_root), &free, &closed);
    assert_eq!(r.len(), 1, "the real folder only, never through the link");
    assert_eq!(r[0].launch_root, root);
    assert_eq!(
        fs::read_to_string(&w.real).unwrap(),
        REAL.replace("\"false\"", "\"true\"")
    );
}

/// The start failed (RetroArch never ran): no settings can have changed, so
/// the journal's settings part goes, and nothing is ever reported saved for
/// a game that did not run.
#[test]
fn a_failed_start_clears_the_waiting_settings() {
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "s2", 10, (gone_pid(), None));
    assert!(state(&l).waiting());
    discard_cheat_settings(&l.root);
    let journal = read_journal(&l.approved, &l.root).unwrap();
    assert!(journal.settings_waiting.is_none());
    assert!(resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed).is_empty());
}

/// A picture-style launcher (the AppImage runtime) ends before RetroArch:
/// its own EmuWiz writes nothing and removes nothing, the launch is handed
/// over, and only the look that proves RetroArch closed (and the player's
/// own one is not open) saves the settings and removes the folder.
#[test]
fn a_style_launcher_ending_before_retroarch_writes_and_removes_nothing() {
    let d = tempfile::tempdir().unwrap();
    let (style_root, root, w) = style_launch(d.path(), "s1");
    fs::write(&w.copy, REAL.replace("\"false\"", "\"true\"")).unwrap();
    hand_over_style(&root).unwrap();
    // Nothing written, nothing removed.
    assert_eq!(fs::read_to_string(&w.real).unwrap(), REAL);
    assert!(root.join("retroarch.cfg").exists());
    let styles = std::slice::from_ref(&style_root);
    // RetroArch still open on this launch's copy: it waits.
    let r = resume_with(&[], styles, &free, &running);
    assert_eq!(r[0].state, WaitingState::Waiting);
    assert_eq!(fs::read_to_string(&w.real).unwrap(), REAL);
    assert!(root.exists());
    // Closed, but the player's own RetroArch is open: still waits.
    let own_open = |_: &Path| Err("RetroArch is open with your own settings".to_string());
    let r = resume_with(&[], styles, &own_open, &closed);
    assert_eq!(r[0].state, WaitingState::Waiting);
    assert_eq!(fs::read_to_string(&w.real).unwrap(), REAL);
    assert!(root.exists());
    // Both proven: saved, the folder goes.
    let r = resume_with(&[], styles, &free, &closed);
    assert_eq!(r[0].state, WaitingState::Saved);
    assert!(
        fs::read_to_string(&w.real)
            .unwrap()
            .contains("video_fullscreen = \"true\"")
    );
    assert!(!root.exists());
}

/// One lock per settings file: while another pass holds it, a write waits
/// and changes nothing; once released it completes. Two passes on the same
/// file at once lose neither change.
#[test]
fn two_passes_on_one_settings_file_never_overlap() {
    let d = tempfile::tempdir().unwrap();
    let (_, _, w) = style_launch(d.path(), "lock");
    fs::write(&w.copy, REAL.replace("\"false\"", "\"true\"")).unwrap();
    let data = d.path().join("data");
    let held = lock_settings_file(&data, &w.real).unwrap();
    let writer = {
        let w = w.clone();
        std::thread::spawn(move || write_back(&w))
    };
    std::thread::sleep(std::time::Duration::from_millis(400));
    assert_eq!(
        fs::read_to_string(&w.real).unwrap(),
        REAL,
        "nothing is written while another pass holds the file"
    );
    drop(held);
    let outcome = writer.join().unwrap();
    assert!(matches!(outcome, Writeback::Saved { .. }), "{outcome:?}");

    // Two launches changing different settings of the same file, at once.
    let a = launch(d.path(), "pa", 10, (gone_pid(), None));
    let b = launch(d.path(), "pb", 11, (gone_pid(), None));
    fs::write(&a.real, REAL).unwrap();
    for l in [&a, &b] {
        fs::write(l.root.join(AT_LAUNCH_FILE), REAL).unwrap();
    }
    played(&a, &[("video_fullscreen", "true")]);
    played(&b, &[("audio_volume", "0.500000")]);
    let approved = a.approved.clone();
    let threads: Vec<_> = (0..2)
        .map(|_| {
            let approved = approved.clone();
            std::thread::spawn(move || resume_with(&[approved], &[], &free, &closed))
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let text = fs::read_to_string(&a.real).unwrap();
    assert!(text.contains("video_fullscreen = \"true\""), "{text}");
    assert!(text.contains("audio_volume = \"0.500000\""), "{text}");
}

/// A value kept aside, a write that fails, another setting changed before
/// the next try: the second is added to the launch's record, not lost.
#[test]
fn a_second_kept_value_is_added_to_the_launchs_record() {
    let d = tempfile::tempdir().unwrap();
    let (_, _, w) = style_launch(d.path(), "kept2");
    let value = |key: &str| kept_aside::KeptValue {
        key: key.into(),
        value_from_game: "x".into(),
        value_at_launch: "y".into(),
    };
    let first = kept_aside::keep_aside(&w, vec![value("audio_volume")]).unwrap();
    let second =
        kept_aside::keep_aside(&w, vec![value("audio_volume"), value("video_vsync")]).unwrap();
    assert_eq!(first, second, "one record per launch");
    let kept = kept_aside::list(&w.kept_dir);
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].settings.len(), 2);
    assert!(kept[0].settings.contains(&"video_vsync".to_string()));
}

/// "Nothing changed" is said in its own words, and a settled cheat launch
/// no longer keeps the copy of the settings as launched.
#[test]
fn nothing_changed_has_its_own_words_and_the_launch_copy_goes_once_settled() {
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "w", 10, (gone_pid(), None));
    // Nothing changed during play.
    let r = resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed);
    assert_eq!(r[0].state, WaitingState::NothingChanged);
    assert!(
        r[0].words().contains("Nothing more needed saving"),
        "{}",
        r[0].words()
    );
    assert!(!r[0].words().contains("were saved"));
    assert!(!l.root.join(AT_LAUNCH_FILE).exists());
}

/// The check made again once the lock is held: RetroArch opened while the
/// pass waited, so nothing is written.
#[test]
fn a_write_is_refused_when_the_recheck_under_the_lock_fails() {
    let d = tempfile::tempdir().unwrap();
    let (_, _, w) = style_launch(d.path(), "r2");
    fs::write(&w.copy, REAL.replace("\"false\"", "\"true\"")).unwrap();
    let outcome = write_back_checked(&w, &|| Err("RetroArch is open again".into()));
    assert!(matches!(outcome, Writeback::NotSaved(_)), "{outcome:?}");
    assert_eq!(fs::read_to_string(&w.real).unwrap(), REAL);
}

/// Two windows choosing "Use the values" for the same kept settings: the
/// second reads the record again under the lock and is told a choice was
/// made; its backup is never the already changed file.
#[test]
fn a_second_window_cannot_choose_again_or_back_up_the_changed_file() {
    let d = tempfile::tempdir().unwrap();
    let (_, _, w) = style_launch(d.path(), "r1");
    let kept = kept_aside::keep_aside(
        &w,
        vec![kept_aside::KeptValue {
            key: "video_fullscreen".into(),
            value_from_game: "true".into(),
            value_at_launch: "false".into(),
        }],
    )
    .unwrap();
    let backups = d.path().join("data/backups");
    kept_aside::use_the_games(&kept, &backups, &free).unwrap();
    let after_first = fs::read_to_string(&w.real).unwrap();
    assert!(after_first.contains("video_fullscreen = \"true\""));
    let second = kept_aside::use_the_games(&kept, &backups, &free);
    assert!(second.is_err(), "the second window must not choose again");
    assert_eq!(fs::read_to_string(&w.real).unwrap(), after_first);
    // One backup only: the file as it was before the first choice.
    assert_eq!(fs::read_dir(&backups).unwrap().count(), 1);
    kept_aside::undo(&kept, &backups, &free).unwrap();
    assert_eq!(fs::read_to_string(&w.real).unwrap(), REAL);
    assert!(kept_aside::undo(&kept, &backups, &free).is_err());
    // The time of a choice is kept for the page (not the time it was kept).
    let listed = kept_aside::list(&w.kept_dir);
    assert!(listed[0].chosen_unix.is_none());
}

/// A recovered save removes the launch folder (ordinary-run rule); a launch
/// still waiting, or a choice still open, keeps it.
#[test]
fn a_recovered_save_clears_its_launch_folder_but_a_waiting_one_stays() {
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "a", 10, (gone_pid(), None));
    played(&l, &[("video_fullscreen", "true")]);
    let roots = std::slice::from_ref(&l.approved);
    let first = resume_with(roots, &[], &free, &running);
    assert_eq!(first[0].state, WaitingState::Waiting);
    assert!(!clear_settled_launch(roots, &first[0]));
    assert!(l.root.exists());
    let second = resume_with(roots, &[], &free, &closed);
    assert_eq!(second[0].state, WaitingState::Saved);
    // An item that says a choice is open is never cleared.
    let mut open = second[0].clone();
    open.state = WaitingState::KeptAside;
    assert!(!clear_settled_launch(roots, &open));
    assert!(l.root.exists());
    assert!(clear_settled_launch(roots, &second[0]));
    assert!(!l.root.exists());
}

#[test]
fn a_refused_write_is_said_in_plain_words_with_the_error_kept_for_details() {
    let item = WaitingItem {
        launch_root: PathBuf::from("/x"),
        game: "Game".into(),
        created_unix: 1,
        state: WaitingState::Waiting,
        reason: Some(
            "your settings file could not be written (Permission denied (os error 13))".into(),
        ),
        kept_file: None,
        closed_proven_now: false,
    };
    assert_eq!(
        item.words(),
        "Settings from Game are waiting to be saved: your settings file or its folder is \
         write-protected. EmuWiz tries again by itself."
    );
    assert!(!item.words().contains("os error"));
    assert!(item.technical().contains("os error 13"));
}

/// A journal as the version before this one wrote it (a short file, state
/// Waiting) is finished at the next start under the new rule: the setting
/// RetroArch added is kept, once.
#[test]
fn an_older_waiting_entry_for_a_short_file_is_finished_with_the_added_setting() {
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "s", 10, (gone_pid(), None));
    let copy = l.root.join("profile/retroarch.cfg");
    let mut text = fs::read_to_string(&copy).unwrap();
    text.push_str("fps_show = \"true\"\nnetplay_nickname = \"\"\n");
    fs::write(&copy, text).unwrap();
    let done = resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed);
    assert_eq!(done[0].state, WaitingState::Saved);
    let now = fs::read_to_string(&l.real).unwrap();
    assert!(now.ends_with("fps_show = \"true\"\n"), "{now}");
    assert!(!now.contains("netplay_nickname"));
    // Again: nothing more.
    assert!(resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed).is_empty());
}

/// A file with an include: nothing is added, the journal says so (its own
/// state, which survives a restart), and the words are not "nothing changed".
#[test]
fn a_file_with_an_include_is_said_so_after_a_restart() {
    let d = tempfile::tempdir().unwrap();
    fs::write(
        d.path().join("retroarch.cfg"),
        format!("#include \"more.cfg\"\n{REAL}"),
    )
    .unwrap();
    let l = launch(d.path(), "i", 10, (gone_pid(), None));
    let copy = l.root.join("profile/retroarch.cfg");
    let mut text = fs::read_to_string(&copy).unwrap();
    text.push_str("fps_show = \"true\"\n");
    fs::write(&copy, text).unwrap();
    let done = resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed);
    assert_eq!(done[0].state, WaitingState::NotAdded);
    assert!(done[0].words().contains("#include"), "{}", done[0].words());
    assert!(!fs::read_to_string(&l.real).unwrap().contains("fps_show"));
    assert_eq!(state(&l).state, WaitingState::NotAdded);
}

/// After a restart, a sign-in whose value in the file is another one than at
/// launch stays as it is, and it is SAID (name only), not "nothing more
/// needed saving"; its value is nowhere in the words.
#[test]
fn a_dropped_account_setting_is_said_after_a_restart_by_name() {
    let d = tempfile::tempdir().unwrap();
    fs::write(
        d.path().join("retroarch.cfg"),
        format!("{REAL}cheevos_token = \"tok-at-launch\"\n"),
    )
    .unwrap();
    let l = launch(d.path(), "t", 10, (gone_pid(), None));
    let copy = l.root.join("profile/retroarch.cfg");
    let text = fs::read_to_string(&copy)
        .unwrap()
        .replace("tok-at-launch", "tok-from-play");
    fs::write(&copy, text).unwrap();
    // Another session typed a different one meanwhile.
    fs::write(&l.real, format!("{REAL}cheevos_token = \"tok-other\"\n")).unwrap();
    let done = resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed);
    let said = done[0].words();
    assert!(
        said.contains("cheevos_token") && said.contains("not copied into your settings"),
        "{said}"
    );
    assert!(
        !said.contains("tok-") && !said.contains("Nothing more needed"),
        "{said}"
    );
    assert!(fs::read_to_string(&l.real).unwrap().contains("tok-other"));
    // It is in the journal, so the next look says the same.
    assert!(state(&l).reason.unwrap().contains("cheevos_token"));
}

/// The launch copy holds the player's whole settings, sign-ins included: it
/// goes as soon as the result is saved or put aside, and never while the
/// change still waits.
#[test]
fn a_cheat_launchs_copy_goes_once_the_result_is_saved_or_put_aside_and_never_before() {
    let d = tempfile::tempdir().unwrap();
    // Saved.
    let l = launch(d.path(), "s", 10, (gone_pid(), None));
    let copy = l.root.join("profile/retroarch.cfg");
    played(&l, &[("video_fullscreen", "true")]);
    let r = resume_with(std::slice::from_ref(&l.approved), &[], &free, &running);
    assert_eq!(r[0].state, WaitingState::Waiting);
    assert!(copy.exists(), "kept while the change waits");
    let r = resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed);
    assert_eq!(r[0].state, WaitingState::Saved);
    assert!(!copy.exists(), "gone once saved");
    // Put aside (a newer value in the player's file, kept for their choice).
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "k", 10, (gone_pid(), None));
    let copy = l.root.join("profile/retroarch.cfg");
    played(&l, &[("audio_volume", "-3.000000")]);
    fs::write(&l.real, REAL.replace("0.000000", "-9.000000")).unwrap();
    let r = resume_with(std::slice::from_ref(&l.approved), &[], &free, &closed);
    assert_eq!(r[0].state, WaitingState::KeptAside);
    assert!(!copy.exists(), "gone once put aside");
    // The put-aside value is still there for the player's choice.
    assert_eq!(kept_aside::list(&l.data.join("kept")).len(), 1);
    // A link in its place is never followed or removed.
    let d = tempfile::tempdir().unwrap();
    let l = launch(d.path(), "l", 10, (gone_pid(), None));
    let copy = l.root.join("profile/retroarch.cfg");
    let outside = d.path().join("outside.cfg");
    fs::write(&outside, "x").unwrap();
    super::remove_launch_copy(&copy, &l.root);
    assert!(!copy.exists());
    fs::create_dir_all(copy.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, &copy).unwrap();
    super::remove_launch_copy(&copy, &l.root);
    assert!(fs::symlink_metadata(&copy).is_ok(), "a link is left alone");
    assert_eq!(fs::read_to_string(&outside).unwrap(), "x");
}

/// A picture-style launch put aside ends with its whole folder, copy included,
/// gone.
#[test]
fn a_picture_style_start_put_aside_ends_with_its_launch_folder_gone() {
    let d = tempfile::tempdir().unwrap();
    let (style_root, root, w) = style_launch(d.path(), "ka");
    fs::write(&w.copy, REAL.replace("0.000000", "-3.000000")).unwrap();
    fs::write(&w.real, REAL.replace("0.000000", "-9.000000")).unwrap();
    owner_gone(&root);
    let r = resume_with(&[], std::slice::from_ref(&style_root), &free, &closed);
    assert_eq!(r[0].state, WaitingState::KeptAside);
    assert!(!root.exists(), "the folder with the copy is gone");
    assert_eq!(kept_aside::list(&w.kept_dir).len(), 1);
}
