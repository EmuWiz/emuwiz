use super::*;
use crate::save_snapshots::list_single_file_restore_receipts;
use std::os::unix::fs::symlink;
use tempfile::{TempDir, tempdir};

/// SHA-256 of 64 MiB + 4096 zero bytes (`head -c 67112960 /dev/zero | sha256sum`).
const ZEROS_OVER_64_MIB: &str = "0d624470852b72c8d56e8d6aa96d5d9f7105c40ae8d812c32d7596cc2912f3ea";
const OVER_64_MIB: u64 = 64 * 1024 * 1024 + 4096;

struct Space(u64);
impl RestoreSpaceProvider for Space {
    fn available_bytes(&self, _directory: &Path) -> io::Result<u64> {
        Ok(self.0)
    }
}
const PLENTY: Space = Space(u64::MAX);

fn sha(bytes: &[u8]) -> String {
    let mut digest = Sha256::new();
    digest.update(bytes);
    hex_digest(digest)
}

struct Fixture {
    dir: TempDir,
    request: ImageSwapRequest,
}

impl Fixture {
    fn new(old: &[u8], new: &[u8]) -> Self {
        let dir = tempdir().unwrap();
        fs::create_dir(dir.path().join("xemu")).unwrap();
        fs::create_dir(dir.path().join("session")).unwrap();
        let player_image = dir.path().join("xemu/xbox_hdd.qcow2");
        let staged_image = dir.path().join("session/merged.qcow2");
        fs::write(&player_image, old).unwrap();
        fs::write(&staged_image, new).unwrap();
        Self {
            request: ImageSwapRequest {
                staged_image,
                staged_sha256: sha(new),
                player_image,
                player_sha256: sha(old),
                emulator: "xemu".into(),
                profile: None,
                game_identity: Some("xbox-4343000C".into()),
            },
            dir,
        }
    }

    fn backups(&self) -> PathBuf {
        self.dir.path().join("data/restore-backups")
    }

    fn receipts(&self) -> PathBuf {
        self.dir.path().join("data/restore-receipts")
    }

    fn options<'a>(
        &self,
        space: &'a dyn RestoreSpaceProvider,
        still_safe: &'a dyn Fn() -> bool,
    ) -> ImageSwapOptions<'a> {
        ImageSwapOptions {
            backup_root: self.backups(),
            receipt_root: self.receipts(),
            now_unix_seconds: 1_800_000_000,
            quiescence: SaveQuiescenceRequirement::ConfirmedClosed,
            space,
            still_safe,
            after_place_safe: &|| true,
            link_backup: true,
        }
    }

    fn swap(&self) -> Result<ImageSwap, ImageSwapError> {
        swap_in(
            &self.request,
            &ReplaceDecision::player_confirmed(&self.request),
            &self.options(&PLENTY, &|| true),
        )
    }

    fn player(&self) -> Vec<u8> {
        fs::read(&self.request.player_image).unwrap()
    }

    fn place(&self) -> BackupPlace {
        backup_place(
            &self.request,
            &self.backups(),
            &transaction_id(&self.request),
        )
        .unwrap()
    }
}

fn refusal(result: Result<ImageSwap, ImageSwapError>) -> SaveRestoreRefusal {
    match result {
        Err(ImageSwapError::Restore(SaveRestoreError::Refused(refusal))) => refusal,
        other => panic!("expected a refusal, got {other:?}"),
    }
}

fn sparse(path: &Path, head: &[u8]) {
    let mut file = File::create(path).unwrap();
    file.write_all(head).unwrap();
    file.set_len(OVER_64_MIB).unwrap();
}

#[test]
fn streamed_hash_of_a_sparse_file_over_64_mib_equals_the_known_hash() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("zeros.img");
    sparse(&path, b"");
    const { assert!(OVER_64_MIB > crate::persistent_state_inventory::MAX_HASH_BYTES) };
    let hash = hash_large_file(&path).unwrap();
    assert_eq!(hash.size_bytes, OVER_64_MIB);
    assert_eq!(hash.sha256, ZEROS_OVER_64_MIB);
    // A link at the name is refused, not followed.
    let link = dir.path().join("link.img");
    symlink(&path, &link).unwrap();
    assert!(hash_large_file(&link).is_err());
}

#[test]
fn images_over_64_mib_are_exchanged_without_copying_and_undone() {
    let mut fixture = Fixture::new(b"", b"");
    sparse(&fixture.request.player_image, b"");
    sparse(&fixture.request.staged_image, b"progress kept");
    fixture.request.player_sha256 = ZEROS_OVER_64_MIB.into();
    fixture.request.staged_sha256 = hash_large_file(&fixture.request.staged_image)
        .unwrap()
        .sha256;
    let old_inode = fs::metadata(&fixture.request.player_image).unwrap().ino();
    let done = fixture.swap().unwrap();
    assert_eq!(done.backup_method, BackupMethod::Linked);
    assert!(!done.resumed);
    // The staged image was moved into place; the old image's very inode is the backup.
    assert!(!fixture.request.staged_image.exists());
    let backup_file = fixture.place().file;
    assert_eq!(fs::metadata(&backup_file).unwrap().ino(), old_inode);
    assert_eq!(
        hash_large_file(&fixture.request.player_image)
            .unwrap()
            .sha256,
        fixture.request.staged_sha256
    );
    undo_swap(
        &done.receipt,
        SaveQuiescenceRequirement::ConfirmedClosed,
        &PLENTY,
        &|| true,
    )
    .unwrap();
    let restored = hash_large_file(&fixture.request.player_image).unwrap();
    assert_eq!(restored.sha256, ZEROS_OVER_64_MIB);
    assert_eq!(restored.size_bytes, OVER_64_MIB);
    assert!(backup_file.is_file());
}

#[test]
fn swap_puts_the_new_image_in_place_behind_a_verified_backup_and_receipt() {
    let fixture = Fixture::new(b"player image", b"merged image");
    fs::set_permissions(
        &fixture.request.player_image,
        fs::Permissions::from_mode(0o640),
    )
    .unwrap();
    let done = fixture.swap().unwrap();
    assert_eq!(fixture.player(), b"merged image");
    assert_eq!(
        fs::metadata(&fixture.request.player_image).unwrap().mode() & 0o777,
        0o640
    );
    let place = fixture.place();
    assert_eq!(fs::read(&place.file).unwrap(), b"player image");
    assert_eq!(done.backup.storage_path, place.folder);
    crate::save_snapshots::verify_snapshot(&done.backup).unwrap();
    assert_eq!(
        fs::metadata(&place.file).unwrap().mode() & 0o222,
        0,
        "the backup is read-only"
    );
    let receipt = &done.receipt;
    assert!(receipt.receipt_path.is_file());
    assert_eq!(
        receipt.pre_restore_target_sha256.as_deref(),
        Some(fixture.request.player_sha256.as_str())
    );
    assert_eq!(
        receipt.post_restore_actual_sha256,
        fixture.request.staged_sha256
    );
    // Listed here, and not offered by the Saves page's SRAM/state lister.
    let listed = list_swaps(&fixture.receipts(), &fixture.backups());
    assert_eq!(listed, vec![receipt.clone()]);
    assert!(list_single_file_restore_receipts(&fixture.receipts(), &fixture.backups()).is_empty());
}

#[test]
fn nothing_happens_without_the_decision_for_these_exact_images() {
    let fixture = Fixture::new(b"player image", b"merged image");
    for decision in [
        ReplaceDecision {
            replace_sha256: fixture.request.player_sha256.clone(),
            with_sha256: sha(b"another image"),
        },
        ReplaceDecision {
            replace_sha256: sha(b"another image"),
            with_sha256: fixture.request.staged_sha256.clone(),
        },
    ] {
        let result = swap_in(
            &fixture.request,
            &decision,
            &fixture.options(&PLENTY, &|| true),
        );
        assert!(matches!(result, Err(ImageSwapError::NotConfirmed)));
    }
    assert_eq!(fixture.player(), b"player image");
    assert!(fixture.request.staged_image.is_file());
    assert!(!fixture.dir.path().join("data").exists());
}

#[test]
fn a_staged_image_with_the_wrong_hash_is_refused() {
    let fixture = Fixture::new(b"player image", b"merged image");
    fs::write(&fixture.request.staged_image, b"merged imagE").unwrap();
    assert_eq!(
        refusal(fixture.swap()),
        SaveRestoreRefusal::StagedHashMismatch
    );
    assert_eq!(fixture.player(), b"player image");
    assert!(!fixture.backups().exists());
}

#[test]
fn a_player_image_changed_since_the_session_started_is_refused() {
    let fixture = Fixture::new(b"player image", b"merged image");
    fs::write(&fixture.request.player_image, b"played elsewhere").unwrap();
    assert_eq!(
        refusal(fixture.swap()),
        SaveRestoreRefusal::DestinationChanged
    );
    assert_eq!(fixture.player(), b"played elsewhere");
    assert!(fixture.request.staged_image.is_file());
    assert!(!fixture.backups().exists());
}

#[test]
fn symbolic_links_are_refused_for_either_image() {
    let fixture = Fixture::new(b"player image", b"merged image");
    let real = fixture.dir.path().join("xemu/real.qcow2");
    fs::rename(&fixture.request.player_image, &real).unwrap();
    symlink(&real, &fixture.request.player_image).unwrap();
    assert_eq!(
        refusal(fixture.swap()),
        SaveRestoreRefusal::TargetSymlinkOrSpecial
    );
    assert_eq!(fs::read(&real).unwrap(), b"player image");

    let fixture = Fixture::new(b"player image", b"merged image");
    let real = fixture.dir.path().join("session/real.qcow2");
    fs::rename(&fixture.request.staged_image, &real).unwrap();
    symlink(&real, &fixture.request.staged_image).unwrap();
    assert!(matches!(
        fixture.swap(),
        Err(ImageSwapError::StagedImageUnsafe(_))
    ));
    assert_eq!(fixture.player(), b"player image");

    // A link in the folders above the player's image is refused too.
    let fixture = Fixture::new(b"player image", b"merged image");
    let mut request = fixture.request.clone();
    symlink(
        fixture.dir.path().join("xemu"),
        fixture.dir.path().join("alias"),
    )
    .unwrap();
    request.player_image = fixture.dir.path().join("alias/xbox_hdd.qcow2");
    let result = swap_in(
        &request,
        &ReplaceDecision::player_confirmed(&request),
        &fixture.options(&PLENTY, &|| true),
    );
    assert_eq!(refusal(result), SaveRestoreRefusal::TargetPathUnsafe);
    assert_eq!(fixture.player(), b"player image");
}

#[test]
fn too_little_free_space_for_a_needed_copy_is_refused_before_anything_is_made() {
    let fixture = Fixture::new(b"player image", b"merged image");
    OTHER_FILESYSTEM.set(true);
    let short = Space(FREE_SPACE_MARGIN_BYTES + 5);
    let result = swap_in(
        &fixture.request,
        &ReplaceDecision::player_confirmed(&fixture.request),
        &fixture.options(&short, &|| true),
    );
    assert!(matches!(
        result,
        Err(ImageSwapError::Restore(SaveRestoreError::Snapshot(
            SaveSnapshotError::InsufficientSpace { .. }
        )))
    ));
    assert_eq!(fixture.player(), b"player image");
    assert!(!fixture.backups().exists());
    // With room, the same exchange is made by verified copies and the
    // staged image stays where it was.
    let done = fixture.swap().unwrap();
    assert_eq!(done.backup_method, BackupMethod::Copied);
    assert_eq!(fixture.player(), b"merged image");
    assert_eq!(
        fs::read(&fixture.request.staged_image).unwrap(),
        b"merged image"
    );
    assert_eq!(fs::read(fixture.place().file).unwrap(), b"player image");
    // Undo checks the room for its copy as well.
    let undo = |space: &dyn RestoreSpaceProvider| {
        undo_swap(
            &done.receipt,
            SaveQuiescenceRequirement::ConfirmedClosed,
            space,
            &|| true,
        )
    };
    assert!(matches!(
        undo(&short),
        Err(SaveRestoreError::Snapshot(
            SaveSnapshotError::InsufficientSpace { .. }
        ))
    ));
    assert_eq!(fixture.player(), b"merged image");
    undo(&PLENTY).unwrap();
    assert_eq!(fixture.player(), b"player image");
    OTHER_FILESYSTEM.set(false);
}

#[test]
fn a_crash_after_the_backup_is_recognised_and_the_backup_reused() {
    let fixture = Fixture::new(b"player image", b"merged image");
    STOP.set(Some(Stop::AfterBackup));
    assert!(fixture.swap().is_err());
    // As a crash leaves it: the player's image untouched and still in
    // place, the backup complete, the staged image waiting.
    assert_eq!(fixture.player(), b"player image");
    let place = fixture.place();
    let backup_inode = fs::metadata(&place.file).unwrap().ino();
    assert!(fixture.request.staged_image.is_file());

    let done = fixture.swap().unwrap();
    assert_eq!(done.backup_method, BackupMethod::Reused);
    assert!(!done.resumed);
    assert_eq!(fixture.player(), b"merged image");
    assert_eq!(fs::metadata(&place.file).unwrap().ino(), backup_inode);
    assert_eq!(fs::read(&place.file).unwrap(), b"player image");
}

#[test]
fn a_crash_after_the_new_image_is_in_place_is_completed_and_can_be_undone() {
    let fixture = Fixture::new(b"player image", b"merged image");
    STOP.set(Some(Stop::AfterPlace));
    assert!(fixture.swap().is_err());
    assert_eq!(fixture.player(), b"merged image");
    assert!(!fixture.request.staged_image.exists());
    // The receipt was durable before the image changed: Undo already works
    // from the listing alone.
    assert_eq!(list_swaps(&fixture.receipts(), &fixture.backups()).len(), 1);

    let done = fixture.swap().unwrap();
    assert!(done.resumed);
    assert_eq!(done.backup_method, BackupMethod::Reused);
    assert_eq!(fixture.player(), b"merged image");
    undo_swap(
        &done.receipt,
        SaveQuiescenceRequirement::ConfirmedClosed,
        &PLENTY,
        &|| true,
    )
    .unwrap();
    assert_eq!(fixture.player(), b"player image");
}

#[test]
fn the_new_image_already_in_place_without_this_requests_record_is_refused() {
    // Not an interrupted exchange of ours: no receipt, no backup.
    let fixture = Fixture::new(b"merged image", b"merged image");
    let mut request = fixture.request.clone();
    request.player_sha256 = sha(b"player image");
    let result = swap_in(
        &request,
        &ReplaceDecision::player_confirmed(&request),
        &fixture.options(&PLENTY, &|| true),
    );
    assert_eq!(refusal(result), SaveRestoreRefusal::DestinationChanged);
    assert!(!fixture.backups().exists());
    // And identical images are not an exchange at all.
    assert!(matches!(fixture.swap(), Err(ImageSwapError::NothingToSwap)));
}

#[test]
fn undo_restores_the_exact_bytes_and_refuses_a_changed_image_or_backup() {
    let old: Vec<u8> = (0..300_000u32).flat_map(u32::to_le_bytes).collect();
    let fixture = Fixture::new(&old, b"merged image");
    let done = fixture.swap().unwrap();
    let undo = || {
        undo_swap(
            &done.receipt,
            SaveQuiescenceRequirement::ConfirmedClosed,
            &PLENTY,
            &|| true,
        )
    };
    // Unknown emulator state and a late "not safe" both refuse.
    assert!(matches!(
        undo_swap(
            &done.receipt,
            SaveQuiescenceRequirement::Unknown,
            &PLENTY,
            &|| true
        ),
        Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::EmulatorStateUnknown
        ))
    ));
    assert!(matches!(
        undo_swap(
            &done.receipt,
            SaveQuiescenceRequirement::ConfirmedClosed,
            &PLENTY,
            &|| false
        ),
        Err(SaveRestoreError::Refused(SaveRestoreRefusal::SaveInUse))
    ));
    assert_eq!(fixture.player(), b"merged image");

    // Played on since the exchange: Undo would lose that, so it refuses.
    fs::write(&fixture.request.player_image, b"played on").unwrap();
    assert!(matches!(
        undo(),
        Err(SaveRestoreError::Refused(
            SaveRestoreRefusal::DestinationChanged
        ))
    ));
    fs::write(&fixture.request.player_image, b"merged image").unwrap();

    undo().unwrap();
    assert_eq!(fixture.player(), old);
    assert_eq!(
        hash_large_file(&fixture.request.player_image)
            .unwrap()
            .sha256,
        fixture.request.player_sha256
    );
    // The backup stays, complete.
    assert_eq!(fs::read(fixture.place().file).unwrap(), old);

    // A damaged backup is never put back.
    let fixture = Fixture::new(b"player image", b"merged image");
    let done = fixture.swap().unwrap();
    let file = fixture.place().file;
    fs::set_permissions(&file, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&file, b"player imagE").unwrap();
    assert!(matches!(
        undo_swap(
            &done.receipt,
            SaveQuiescenceRequirement::ConfirmedClosed,
            &PLENTY,
            &|| true
        ),
        Err(SaveRestoreError::Refused(SaveRestoreRefusal::BackupFailed))
    ));
    assert_eq!(fixture.player(), b"merged image");
}

#[test]
fn an_existing_backup_folder_is_never_overwritten() {
    let fixture = Fixture::new(b"player image", b"merged image");
    let place = fixture.place();
    fs::create_dir_all(place.folder.join("files")).unwrap();
    fs::write(&place.file, b"something else kept here").unwrap();
    assert_eq!(refusal(fixture.swap()), SaveRestoreRefusal::BackupFailed);
    assert_eq!(fs::read(&place.file).unwrap(), b"something else kept here");
    assert!(!place.folder.join("manifest.json").exists());
    assert_eq!(fixture.player(), b"player image");
    assert!(fixture.request.staged_image.is_file());

    // The same exchange made again after an Undo reuses its verified backup.
    let fixture = Fixture::new(b"player image", b"merged image");
    let first = fixture.swap().unwrap();
    undo_swap(
        &first.receipt,
        SaveQuiescenceRequirement::ConfirmedClosed,
        &PLENTY,
        &|| true,
    )
    .unwrap();
    fs::write(&fixture.request.staged_image, b"merged image").unwrap();
    let inode = fs::metadata(fixture.place().file).unwrap().ino();
    let second = fixture.swap().unwrap();
    assert_eq!(second.backup_method, BackupMethod::Reused);
    assert_eq!(fs::metadata(fixture.place().file).unwrap().ino(), inode);
    assert_eq!(fixture.player(), b"merged image");
}

#[test]
fn an_unproved_closed_emulator_or_a_late_not_safe_leaves_everything_as_it_was() {
    let fixture = Fixture::new(b"player image", b"merged image");
    let mut options = fixture.options(&PLENTY, &|| true);
    options.quiescence = SaveQuiescenceRequirement::Unknown;
    let decision = ReplaceDecision::player_confirmed(&fixture.request);
    assert_eq!(
        refusal(swap_in(&fixture.request, &decision, &options)),
        SaveRestoreRefusal::EmulatorStateUnknown
    );
    assert!(!fixture.backups().exists());

    let result = swap_in(
        &fixture.request,
        &decision,
        &fixture.options(&PLENTY, &|| false),
    );
    assert_eq!(refusal(result), SaveRestoreRefusal::SaveInUse);
    assert_eq!(fixture.player(), b"player image");
    assert!(fixture.request.staged_image.is_file());
    // No receipt is left for an exchange that did not happen.
    assert!(list_swaps(&fixture.receipts(), &fixture.backups()).is_empty());
}

#[test]
fn an_emulator_that_starts_during_a_cross_filesystem_copy_stops_the_swap() {
    // The copy of a large image takes time: the last safety look must be
    // after it, immediately before the image is published.
    OTHER_FILESYSTEM.set(true);
    let calls = std::cell::Cell::new(0_u32);
    let counting = Fixture::new(b"player image", b"merged image");
    swap_in(
        &counting.request,
        &ReplaceDecision::player_confirmed(&counting.request),
        &counting.options(&PLENTY, &|| {
            calls.set(calls.get() + 1);
            true
        }),
    )
    .unwrap();
    let total = calls.get();
    assert!(total >= 2, "the swap looks more than once ({total})");

    let fixture = Fixture::new(b"player image", b"merged image");
    let seen = std::cell::Cell::new(0_u32);
    let result = swap_in(
        &fixture.request,
        &ReplaceDecision::player_confirmed(&fixture.request),
        &fixture.options(&PLENTY, &|| {
            seen.set(seen.get() + 1);
            // Safe until the very last look, which comes after the copy.
            seen.get() < total
        }),
    );
    OTHER_FILESYSTEM.set(false);
    assert_eq!(refusal(result), SaveRestoreRefusal::SaveInUse);
    assert_eq!(
        fixture.player(),
        b"player image",
        "the player's image is untouched"
    );
    assert_eq!(
        fs::read(&fixture.request.staged_image).unwrap(),
        b"merged image"
    );
}

/// A refusal after a hard-link backup was made removes that link again, so
/// the player's image is left with one name (a kernel lease can be taken on
/// it again). Without this, one refused swap locked the image out of every
/// later lease-backed step.
#[test]
fn a_refused_swap_leaves_the_image_with_one_name() {
    use std::os::unix::fs::MetadataExt;
    let s = Fixture::new(b"old drive", b"new drive");
    let refused = swap_in(
        &s.request,
        &ReplaceDecision::player_confirmed(&s.request),
        &s.options(&PLENTY, &|| false),
    );
    assert!(refused.is_err());
    assert!(!refused.unwrap_err().may_have_replaced());
    assert_eq!(fs::metadata(&s.request.player_image).unwrap().nlink(), 1);
}

/// Without permission to link, the backup is a verified copy and the image
/// never gets a second name, even for a moment.
#[test]
fn without_links_the_backup_is_a_copy() {
    use std::os::unix::fs::MetadataExt;
    let s = Fixture::new(b"old drive", b"new drive");
    let options = ImageSwapOptions {
        link_backup: false,
        ..s.options(&PLENTY, &|| true)
    };
    let done = swap_in(
        &s.request,
        &ReplaceDecision::player_confirmed(&s.request),
        &options,
    )
    .unwrap();
    assert_eq!(done.backup_method, BackupMethod::Copied);
    assert_eq!(fs::metadata(&s.request.player_image).unwrap().nlink(), 1);
}

/// After the new image is in place, a failure never claims "nothing
/// changed", and the old image is never put back over one a program may
/// have opened: only with closure proved again.
#[test]
fn after_the_exchange_errors_say_the_image_was_replaced() {
    let s = Fixture::new(b"old drive", b"new drive");
    STOP.set(Some(Stop::AfterPlace));
    let error = s.swap().unwrap_err();
    assert!(
        matches!(error, ImageSwapError::ReplacedNotRecorded(_)),
        "{error}"
    );
    assert!(error.may_have_replaced());
    assert_eq!(
        hash_large_file(&s.request.player_image).unwrap().sha256,
        s.request.staged_sha256
    );
}
