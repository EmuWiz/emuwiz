//! A copy installed beside with its OWN settings and saves, proven from the
//! outside: Play puts everything into the copy's folder, and while that copy
//! is the one Play uses no writer changes the ordinary folder by one byte.
//! Every refusal is shown to be about the choice: the same write succeeds
//! while the player's existing version is the chosen one.
//!
//! The writers ask for EmuWiz's data folder themselves, so each case runs in
//! a child of this test program. The child gets a private HOME from the test
//! environment, which also clears EmuWiz's own folder settings before `main`;
//! the child then names a data folder beside that HOME, never inside it, so
//! "the ordinary home did not change" can be asked of the whole HOME.

use super::*;
use crate::bios_projection::{
    BiosProjectionAction, BiosProjectionApplyError, apply_confirmation, apply_plan,
    inspect_master_root, plan_for_emulator, rollback_plan,
};
use crate::emulator_download::{EmulatorHttpResponse, EmulatorTransferContext, sha256_hex};
use crate::emulator_install_choice::{Choice, set};
use crate::patch_manager::{
    PreviewAdapter, PreviewIdentity, PreviewIdentityKind, PreviewIdentityState,
    PreviewMatchStrength, PreviewSourceItem, SharedApplyConfirmation, SharedApplyOptions,
    SharedApplyStatus, SharedPreviewRequest, SharedRollbackConfirmation, SharedRollbackOptions,
    build_shared_preview, build_shared_transaction_plan, execute_shared_apply,
    execute_shared_rollback, preview_shared_rollback,
};
use crate::save_snapshots::tree_restore::TreeRestoreOptions;
use crate::save_snapshots::tree_restore::safety::{
    DirectorySaveBinding, EmulatorQuiescence, QuiescenceProvider, ResolvedSaveGame,
    RestoreSpaceProvider, apply_directory_restore, preview_directory_restore,
    undo_directory_restore,
};
use crate::save_snapshots::{
    EmulatorUseStatus, SaveArtifactType, SaveLocation, SaveProvenance, SaveQuiescenceRequirement,
    SaveRestoreApplyOptions, SaveSnapshot, SaveSnapshotRequest, SaveTargetBinding,
    apply_single_file_restore, build_single_file_restore_preflight, create_snapshot,
    undo_single_file_restore,
};
use std::collections::BTreeMap;
use std::process::Command;
use std::time::{Duration, Instant};

const CASE: &str = "EMUWIZ_SEPARATE_PROOF_CASE";
const CHILD: &str =
    "managed_emulator_install::beside::separate_proof_tests::separate_proof_child_entry";
const NEW_VERSION: &str = "9.9.9";

struct Feed(Vec<u8>);
impl EmulatorDownloadTransport for Feed {
    fn get(
        &self,
        _url: &str,
        _max: u64,
        destination: &mut dyn Write,
        _context: EmulatorTransferContext<'_>,
    ) -> Result<EmulatorHttpResponse, crate::emulator_download::DownloadError> {
        destination.write_all(&self.0).unwrap();
        Ok(EmulatorHttpResponse {
            status: 200,
            content_length: Some(self.0.len() as u64),
            location: None,
            bytes_received: self.0.len() as u64,
        })
    }
}

struct Closed;
impl QuiescenceProvider for Closed {
    fn observe(&self, _: &DirectorySaveBinding) -> EmulatorQuiescence {
        EmulatorQuiescence::Closed
    }
}
struct Plenty;
impl RestoreSpaceProvider for Plenty {
    fn available_bytes(&self, _: &Path) -> std::io::Result<u64> {
        Ok(u64::MAX)
    }
}

/// Every folder and file below `root`, with the files' bytes.
fn contents(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut found = BTreeMap::new();
    let mut open = vec![root.to_path_buf()];
    while let Some(dir) = open.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let bytes = if path.is_dir() {
                open.push(path.clone());
                None
            } else {
                Some(fs::read(&path).unwrap())
            };
            found.insert(path, bytes);
        }
    }
    found
}

/// One player: an ordinary folder with settings and saves, the existing
/// version, and a separate copy installed beside it.
struct Player {
    emulator: &'static str,
    work: PathBuf,
    data: PathBuf,
    ordinary: PathBuf,
    existing: PathBuf,
    install_id: String,
    beside: PathBuf,
}

impl Player {
    fn new(emulator: &'static str) -> Self {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        let data = PathBuf::from(std::env::var_os("EMUWIZ_DATA_HOME").unwrap());
        let ordinary = home.join(".config").join(emulator);
        fs::create_dir_all(ordinary.join("saves/GAME1")).unwrap();
        fs::create_dir_all(ordinary.join("mods/GAME1")).unwrap();
        fs::write(ordinary.join("settings.ini"), b"ordinary settings").unwrap();
        fs::write(ordinary.join("saves/GAME1/slot.bin"), b"ordinary progress").unwrap();
        fs::write(ordinary.join("saves/single.srm"), b"single progress").unwrap();

        let work = home.parent().unwrap().join("work");
        fs::create_dir_all(&work).unwrap();
        let existing = work.join("existing").join(emulator);
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        write_program(&existing, &work.join("seen-existing"));

        let spec = emulator_download_spec(emulator).unwrap();
        let mut bytes = vec![7u8; crate::emulator_download::MIN_APPIMAGE_BYTES + 16];
        bytes[..4].copy_from_slice(b"\x7fELF");
        let asset = format!(
            "{}{NEW_VERSION}-x86_64.AppImage",
            spec.asset_prefix.unwrap()
        );
        let plan = EmulatorDownloadPlan {
            asset_size: None,
            emulator_id: emulator.into(),
            display_name: spec.display_name.into(),
            distribution: spec.distribution,
            official_project: spec.official_project.into(),
            project_url: spec.project_url.into(),
            release_tag: NEW_VERSION.into(),
            release_name: None,
            asset_url: format!(
                "{}/releases/download/{NEW_VERSION}/{asset}",
                spec.project_url
            ),
            asset_name: asset,
            expected_sha256: Some(sha256_hex(&bytes)),
            upstream_digest: None,
            destination_path: PathBuf::new(),
            selection_policy: crate::emulator_download::ReleaseSelectionPolicy::default(),
            replaces_existing_managed: false,
        };
        let manifest = install_beside_unchecked(
            &data,
            &plan,
            &Feed(bytes),
            &EmulatorDownloadOptions::default(),
            None,
            BesideProfile::Separate,
        )
        .unwrap();
        // The installed program is replaced by a script that shows where it
        // was sent: this is about the start, not about the download.
        write_program(&manifest.executable_path, &work.join("seen-beside"));

        let player = Self {
            emulator,
            work,
            data,
            ordinary,
            existing,
            install_id: manifest.install_id.0.clone(),
            beside: manifest.executable_path,
        };
        player.choose_existing();
        player
    }

    fn choose_existing(&self) {
        set(
            self.emulator,
            Some(Choice::Path {
                path: self.existing.clone(),
            }),
        );
        assert!(!separate_copy_chosen(self.emulator));
    }

    fn choose_beside(&self) {
        choose_beside(&self.data, self.emulator, &self.install_id).unwrap();
        assert!(separate_copy_chosen(self.emulator));
    }

    fn own_folder(&self) -> PathBuf {
        profile_dir(&self.data, self.emulator, &self.install_id)
    }

    /// Runs `write` while the separate copy is chosen: it must refuse in the
    /// one sentence and leave the ordinary folder as it was.
    fn refused(&self, what: &str, write: impl FnOnce() -> Result<(), String>) {
        self.choose_beside();
        let before = contents(&self.ordinary);
        let answer = write();
        assert_eq!(
            contents(&self.ordinary),
            before,
            "{what}: the ordinary folder changed"
        );
        let said = answer.expect_err(what);
        assert!(said.contains(SEPARATE_CHOSEN_SENTENCE), "{what}: {said}");
        self.choose_existing();
    }

    fn start(&self, program: &Path) -> Result<(), String> {
        let content = self.work.join("game.bin");
        fs::write(&content, b"game").unwrap();
        let limit = Instant::now() + Duration::from_secs(20);
        macro_rules! wait {
            ($process:expr) => {{
                let mut process = $process.map_err(|e| format!("{e:?}"))?;
                while process.poll().is_none() {
                    assert!(Instant::now() < limit, "the stand-in program did not end");
                    std::thread::sleep(Duration::from_millis(10));
                }
                assert!(process.poll().unwrap().status.as_ref().unwrap().success());
            }};
        }
        match self.emulator {
            "ppsspp" => wait!(crate::launch::spawn_ppsspp(
                crate::launch::ppsspp_command::PpssppCommand {
                    executable: program.to_path_buf(),
                    arguments: vec![content.clone().into_os_string()],
                    working_directory: None,
                    selection: crate::launch::ppsspp_command::PpssppCommandSelection {
                        profile_id: "test".into(),
                        platform_id: "PSP".into(),
                        verified_psp_disc_id: "ULUS10000".into(),
                        content_path: content,
                    },
                }
            )),
            "cemu" => wait!(crate::launch::spawn_cemu(
                crate::launch::cemu_command::CemuCommand {
                    executable: program.to_path_buf(),
                    arguments: vec![content.clone().into_os_string()],
                    working_directory: None,
                    selection: crate::launch::cemu_command::CemuCommandSelection {
                        profile_id: "test".into(),
                        platform_id: "WiiU".into(),
                        content_path: content.clone(),
                        rpx_path: content,
                        title_id: None,
                    },
                }
            )),
            other => panic!("no start for {other}"),
        }
        Ok(())
    }

    fn snapshot(&self, path: PathBuf, kind: SaveArtifactType, id: &str) -> SaveSnapshot {
        create_snapshot(&SaveSnapshotRequest {
            location: SaveLocation {
                path,
                // As EmuWiz writes it: the emulator's shown name.
                emulator: Some(
                    emulator_download_spec(self.emulator)
                        .unwrap()
                        .display_name
                        .into(),
                ),
                profile: Some("ordinary".into()),
                artifact_type: kind,
                provenance: SaveProvenance::UserSpecified,
            },
            game_identity: Some("game-1".into()),
            platform: None,
            storage_root: self.work.join("snapshots"),
            available_space_bytes: None,
            snapshot_id: Some(id.into()),
            now_unix_seconds: Some(100),
            emulator_use: EmulatorUseStatus::NotDetected,
        })
        .unwrap()
    }
}

/// A program that writes a save into the folder it is given and notes which
/// folders those were.
fn write_program(path: &Path, seen: &Path) {
    fs::write(
        path,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$HOME\" \"$XDG_CONFIG_HOME\" \"$XDG_DATA_HOME\" \"$XDG_CACHE_HOME\" \"$XDG_STATE_HOME\" > '{}'\nmkdir -p \"$HOME/.config/played\" && printf progress > \"$HOME/.config/played/save\"\n",
            seen.display()
        ),
    )
    .unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

fn play(emulator: &'static str) {
    let player = Player::new(emulator);
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let own = player.own_folder();

    player.choose_beside();
    let before = contents(&home);
    player.start(&player.beside).unwrap();
    assert_eq!(contents(&home), before, "the ordinary home changed");
    assert_eq!(
        fs::read(own.join(".config/played/save")).unwrap(),
        b"progress"
    );
    let seen = fs::read_to_string(player.work.join("seen-beside")).unwrap();
    assert_eq!(seen.lines().count(), 5);
    assert!(
        seen.lines().all(|line| Path::new(line).starts_with(&own)),
        "{seen}"
    );

    // The existing version is started as always.
    player.choose_existing();
    player.start(&player.existing).unwrap();
    let seen = fs::read_to_string(player.work.join("seen-existing")).unwrap();
    assert_eq!(Path::new(seen.lines().next().unwrap()), home);
    assert!(home.join(".config/played/save").is_file());

    // Without its own folder the copy is not started at all.
    fs::remove_file(player.work.join("seen-beside")).unwrap();
    fs::rename(&own, player.work.join("moved-away")).unwrap();
    let before = contents(&home);
    assert!(player.start(&player.beside).is_err());
    assert!(!player.work.join("seen-beside").exists());
    assert_eq!(contents(&home), before);
}

fn cheats_and_mods(emulator: &'static str) {
    let player = Player::new(emulator);
    let (adapter, kind, value, platform) = match emulator {
        "ppsspp" => (
            PreviewAdapter::Ppsspp,
            PreviewIdentityKind::PpssppDiscId,
            "ULUS10000",
            "PSP",
        ),
        _ => (
            PreviewAdapter::CemuGraphicPack,
            PreviewIdentityKind::CemuTitleId,
            "0005000010101010",
            "WiiU",
        ),
    };
    let sources = player.work.join("sources");
    fs::create_dir_all(&sources).unwrap();
    let source = sources.join("new.ini");
    fs::write(&source, b"new cheat").unwrap();
    let archive = player.work.join("game.bin");
    let destination = player.ordinary.join("mods");
    let report = build_shared_preview(&SharedPreviewRequest {
        adapter,
        selected_archive: archive.clone(),
        platform: Some(platform.into()),
        identity: PreviewIdentity {
            kind,
            state: PreviewIdentityState::Verified,
            value: Some(value.into()),
            archive_path: archive,
            revision: None,
        },
        destination_root: destination.clone(),
        source_items: vec![PreviewSourceItem {
            adapter,
            source_path: source,
            expected_source_digest: None,
            // As every cheat is written: one folder, one file.
            destination_relative_paths: vec![PathBuf::from("GAME1/new.ini")],
            match_strength: PreviewMatchStrength::VerifiedExact,
        }],
    })
    .unwrap();
    let plan = build_shared_transaction_plan(&report, "ordinary", "test", &sources).unwrap();
    let (history, backups) = (player.work.join("history"), player.work.join("backups"));
    let apply = |operation: &str| {
        execute_shared_apply(
            &plan,
            &SharedApplyOptions {
                dry_run: false,
                confirmation: Some(SharedApplyConfirmation {
                    plan_id: plan.plan_id.clone(),
                    general_approved: true,
                    replacement_approved: true,
                }),
                operation_id: operation.into(),
                timestamp_unix_seconds: 1_700_000_000,
                current_context: plan.context.clone(),
                history_root: history.clone(),
                backup_root: backups.clone(),
            },
        )
    };
    player.refused("adding", || {
        let result = apply("refused");
        assert_eq!(result.journal.status, SharedApplyStatus::Failed);
        Err(format!("{:?}", result.journal.entries))
    });

    let done = apply("done");
    assert_eq!(
        done.journal.status,
        SharedApplyStatus::Success,
        "{:?} {:?}",
        done.journal
            .entries
            .iter()
            .map(|entry| &entry.failures)
            .collect::<Vec<_>>(),
        done.journal_failure
    );
    assert_eq!(
        fs::read(destination.join("GAME1/new.ini")).unwrap(),
        b"new cheat"
    );
    let journal = done.journal_path.unwrap();

    let undo = |operation: &str, preview: &crate::patch_manager::SharedRollbackPreview| {
        execute_shared_rollback(
            preview,
            &SharedRollbackOptions {
                confirmation: SharedRollbackConfirmation {
                    preview_id: preview.preview_id.clone(),
                    approved: true,
                },
                rollback_operation_id: operation.into(),
                timestamp_unix_seconds: 1_700_000_100,
                history_root: history.clone(),
                backup_root: backups.clone(),
            },
        )
    };
    let reviewed_before = preview_shared_rollback(&journal, &destination, &backups);
    assert!(reviewed_before.available);
    player.refused("undoing", || {
        let preview = preview_shared_rollback(&journal, &destination, &backups);
        assert!(!preview.available);
        // Also for a review opened before the other version was chosen.
        let late = undo("late", &reviewed_before);
        assert_eq!(late.status, SharedApplyStatus::Failed);
        Err(format!("{:?}", preview.entries))
    });
    let undone = undo("undone", &reviewed_before);
    assert_eq!(undone.status, SharedApplyStatus::Success, "{undone:?}");
    assert!(!destination.join("GAME1/new.ini").exists());
}

fn single_save(emulator: &'static str) {
    let player = Player::new(emulator);
    let save = player.ordinary.join("saves/single.srm");
    let snapshot = player.snapshot(save.clone(), SaveArtifactType::Sram, "single");
    fs::write(&save, b"played on").unwrap();
    let closed = SaveQuiescenceRequirement::ConfirmedClosed;
    let options = SaveRestoreApplyOptions {
        backup_root: player.work.join("backups"),
        receipt_root: player.work.join("receipts"),
        now_unix_seconds: 200,
    };
    let binding = SaveTargetBinding::from_snapshot(&snapshot);
    let preflight = build_single_file_restore_preflight(&snapshot, &binding, closed);
    assert!(preflight.ready());
    player.refused("restoring one save", || {
        apply_single_file_restore(&snapshot, &preflight, &options)
            .map(drop)
            .map_err(|e| e.to_string())
    });
    let done = apply_single_file_restore(&snapshot, &preflight, &options).unwrap();
    assert_eq!(fs::read(&save).unwrap(), b"single progress");
    player.refused("undoing one save", || {
        undo_single_file_restore(&done.receipt, closed).map_err(|e| e.to_string())
    });
    undo_single_file_restore(&done.receipt, closed).unwrap();
    assert_eq!(fs::read(&save).unwrap(), b"played on");
}

fn save_folder(emulator: &'static str) {
    let player = Player::new(emulator);
    let folder = player.ordinary.join("saves/GAME1");
    let snapshot = player.snapshot(folder.clone(), SaveArtifactType::SaveDirectory, "folder");
    fs::write(folder.join("slot.bin"), b"played on").unwrap();
    let binding = DirectorySaveBinding {
        game: ResolvedSaveGame::Unique("game-1".into()),
        emulator: snapshot.manifest.emulator.clone().unwrap(),
        profile: "ordinary".into(),
        artifact_type: SaveArtifactType::SaveDirectory,
    };
    let options = TreeRestoreOptions {
        journal_root: player.work.join("tree-history"),
        now_unix_seconds: 200,
    };
    let preview =
        preview_directory_restore(&snapshot, Some(&binding), &folder, &Closed, &Plenty).unwrap();
    assert!(preview.ready());
    player.refused("restoring a save folder", || {
        apply_directory_restore(&snapshot, &preview, &Closed, &Plenty, &options)
            .map(drop)
            .map_err(|e| e.to_string())
    });
    let done = apply_directory_restore(&snapshot, &preview, &Closed, &Plenty, &options).unwrap();
    assert_eq!(
        fs::read(folder.join("slot.bin")).unwrap(),
        b"ordinary progress"
    );
    player.refused("undoing a save folder", || {
        undo_directory_restore(&done.journal_path, &Closed, 300)
            .map(drop)
            .map_err(|e| e.to_string())
    });
    undo_directory_restore(&done.journal_path, &Closed, 300).unwrap();
    assert_eq!(fs::read(folder.join("slot.bin")).unwrap(), b"played on");
}

/// One real BIOS file linked into the ordinary folder, and taken out again.
fn bios_files(emulator: &'static str) {
    let player = Player::new(emulator);
    let master = player.work.join("bios");
    fs::create_dir_all(&master).unwrap();
    fs::write(master.join("mcpx_1.0.bin"), b"bios").unwrap();
    // Neither emulator has a BIOS row of its own to link today, so a plan
    // that does write is given this emulator's name.
    let mut plan = plan_for_emulator(&inspect_master_root(&master).unwrap(), "xemu");
    plan.requirements.truncate(1);
    plan.matches.truncate(1);
    plan.actions.truncate(1);
    plan.emulator = emulator_download_spec(emulator)
        .unwrap()
        .display_name
        .into();
    let linked = player.ordinary.join("mcpx_1.0.bin");
    plan.requirements[0].target.path = Some(linked.clone());
    let BiosProjectionAction::CreateFileLink { target, .. } = &mut plan.actions[0] else {
        panic!("the plan must write");
    };
    target.path = Some(linked.clone());
    let said = |error| match error {
        BiosProjectionApplyError::Io(text) => text,
        other => format!("{other:?}"),
    };
    let confirmation = apply_confirmation(1);
    player.refused("linking a BIOS file", || {
        apply_plan(&plan, &player.ordinary, &confirmation)
            .map(drop)
            .map_err(said)
    });
    let done = apply_plan(&plan, &player.ordinary, &confirmation).unwrap();
    assert!(linked.is_symlink());
    player.refused("removing a linked BIOS file", || {
        rollback_plan(&done).map_err(said)
    });
    rollback_plan(&done).unwrap();
    assert!(!linked.is_symlink());
}

/// Does nothing in an ordinary run; the tests below start it with a case.
#[test]
fn separate_proof_child_entry() {
    let Ok(case) = std::env::var(CASE) else {
        return;
    };
    own_emuwiz_folders();
    let (family, emulator) = case.split_once(' ').unwrap();
    let emulator = match emulator {
        "ppsspp" => "ppsspp",
        "cemu" => "cemu",
        other => panic!("unknown emulator {other}"),
    };
    match family {
        "play" => play(emulator),
        "cheats" => cheats_and_mods(emulator),
        "single" => single_save(emulator),
        "folder" => save_folder(emulator),
        "bios" => bios_files(emulator),
        other => panic!("unknown case {other}"),
    }
    println!("proof finished: {case}");
}

/// Gives this child EmuWiz folders of its own beside its private HOME.
fn own_emuwiz_folders() {
    let root = crate::test_environment::isolated_root().expect("a private HOME");
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    assert!(home.starts_with(root), "not the private HOME");
    for (variable, name) in [
        (crate::app_dirs::DATA_ROOT_OVERRIDE_ENV, "data"),
        (crate::app_dirs::CONFIG_ROOT_OVERRIDE_ENV, "config"),
    ] {
        let folder = root.join(name);
        fs::create_dir(&folder).unwrap();
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700)).unwrap();
        // SAFETY: this child runs this one test only (`--exact`, one test
        // thread) and has started nothing else yet that reads variables.
        unsafe { std::env::set_var(variable, &folder) };
    }
}

fn in_a_home_of_its_own(family: &str) {
    let mut wrong = Vec::new();
    for emulator in SEPARATE_MEASURED {
        let case = format!("{family} {emulator}");
        let output = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", CHILD, "--nocapture", "--test-threads=1"])
            .env(CASE, &case)
            .output()
            .unwrap();
        let said = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        if !output.status.success() || !said.contains(&format!("proof finished: {case}")) {
            // On one line: a list of failures keeps only the first lines.
            let said: Vec<&str> = said
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect();
            wrong.push(format!("{case}: {}", said.join(" | ")));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join(" || "));
}

#[test]
fn play_keeps_everything_of_a_separate_copy_in_its_own_folder() {
    in_a_home_of_its_own("play");
}

#[test]
fn cheats_and_mods_leave_the_ordinary_folder_alone_while_a_separate_copy_is_chosen() {
    in_a_home_of_its_own("cheats");
}

#[test]
fn a_single_save_is_not_restored_or_undone_while_a_separate_copy_is_chosen() {
    in_a_home_of_its_own("single");
}

#[test]
fn a_save_folder_is_not_restored_or_undone_while_a_separate_copy_is_chosen() {
    in_a_home_of_its_own("folder");
}

#[test]
fn bios_files_are_not_linked_or_removed_while_a_separate_copy_is_chosen() {
    in_a_home_of_its_own("bios");
}
