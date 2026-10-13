use super::super::approval::Approval;
use super::*;
use std::process::Stdio;

fn pending() -> Rc<Bridge> {
    let b = fixture(1);
    b.apply(&b.load().unwrap()).unwrap();
    let root = b.store.ticket.root.clone();
    let original = b.base.original_bytes().to_vec();
    drop(b);
    issuer_fixture::open(
        &root,
        Authority::decode_legacy(&original, usize::MAX).unwrap(),
    )
    .unwrap()
}
fn grant(b: &Bridge) -> Approval {
    issuer_fixture::grant(b, RequestedAction::Undo).unwrap()
}
fn request(b: &Bridge) -> Vec<u8> {
    serde_json::to_vec(&b.observations().unwrap()).unwrap()
}
fn public_input(b: &Bridge, a: &Approval) -> PathBuf {
    let p = b.store.ticket.root.join(format!("public-{}.json", a.nonce));
    fs::write(&p, serde_json::to_vec(&(a, request(b))).unwrap()).unwrap();
    p
}
fn worker(path: &Path, crash: bool) -> std::process::Child {
    Command::new(std::env::current_exe().unwrap()).args(["--exact","dat::rename_apply::compact_recovery::storage::integration::tests::durable::consumer_process","--nocapture"])
        .env("EMUWIZ_PUBLIC_GRANT",path).env("EMUWIZ_CRASH_CONSUMER",if crash {"yes"} else {"no"})
        .env_remove("EMUWIZ_SYNTHETIC_ISSUER_CONFIG").stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap()
}
#[test]
fn consumer_process() {
    let Some(p) = std::env::var_os("EMUWIZ_PUBLIC_GRANT") else {
        return;
    };
    let (approval, observations): (Approval, Vec<u8>) =
        serde_json::from_slice(&fs::read(p).unwrap()).unwrap();
    let result = approval.consume(
        &approval.context.verifier,
        RequestedAction::Undo,
        &observations,
    );
    if result.is_ok() && std::env::var("EMUWIZ_CRASH_CONSUMER").unwrap() == "yes" {
        unsafe { libc::_exit(79) }
    }
    unsafe { libc::_exit(if result.is_ok() { 0 } else { 80 }) }
}
#[test]
fn one_grant_cannot_be_reused_in_memory_or_after_restart() {
    let b = pending();
    let a = grant(&b);
    let input = public_input(&b, &a);
    a.consume(&a.context.verifier, RequestedAction::Undo, &request(&b))
        .unwrap();
    assert!(
        a.consume(&a.context.verifier, RequestedAction::Undo, &request(&b))
            .is_err()
    );
    assert_eq!(worker(&input, false).wait().unwrap().code(), Some(80));
    assert!(!b.base.transaction.entries[0].source_path.exists());
}
#[test]
fn independent_processes_have_exactly_one_durable_winner() {
    let b = pending();
    let a = grant(&b);
    let input = public_input(&b, &a);
    let mut first = worker(&input, false);
    let mut second = worker(&input, false);
    let mut outcomes = [
        first.wait().unwrap().code().unwrap(),
        second.wait().unwrap().code().unwrap(),
    ];
    outcomes.sort();
    assert_eq!(outcomes, [0, 80]);
    let used = a
        .context
        .verifier
        .directory
        .join(format!("used-{}", a.nonce));
    assert_eq!(fs::read(used).unwrap().len(), 32);
}
#[test]
fn death_after_durable_consumption_cannot_revive_a_grant() {
    let b = pending();
    let a = grant(&b);
    let input = public_input(&b, &a);
    assert_eq!(worker(&input, true).wait().unwrap().code(), Some(79));
    assert_eq!(worker(&input, false).wait().unwrap().code(), Some(80));
    assert!(b.accept_approval(&a, RequestedAction::Undo).is_err());
    assert!(!b.base.transaction.entries[0].source_path.exists());
}
#[test]
fn modified_evidence_burns_grant_without_mutating_roms() {
    let b = pending();
    let a = grant(&b);
    b.store
        .publish(&b.base, &[(0, Fact::UndoIntent)], &mut Real)
        .unwrap();
    let before = fs::read(b.store.ticket.root.join(NAMESPACE).join(LEAF)).unwrap();
    assert!(b.accept_approval(&a, RequestedAction::Undo).is_err());
    assert!(
        a.consume(&a.context.verifier, RequestedAction::Undo, &request(&b))
            .is_err()
    );
    assert_eq!(
        fs::read(b.store.ticket.root.join(NAMESPACE).join(LEAF)).unwrap(),
        before
    );
    assert!(!b.base.transaction.entries[0].source_path.exists());
}
#[test]
fn journal_data_cannot_manufacture_issuer_signature_or_approval() {
    let b = pending();
    let a = grant(&b);
    let mut forged = a.clone();
    forged.nonce = "00".repeat(32);
    let dir = &a.context.verifier.directory;
    let path = dir.join(format!("grant-{}", forged.nonce));
    // Even the stronger injected-store case cannot turn journal bytes into a signature.
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(&mut f, b.base.original_bytes()).unwrap();
    assert!(
        forged
            .consume(
                &b.issuer.borrow().clone().unwrap(),
                RequestedAction::Undo,
                &request(&b)
            )
            .is_err()
    );
    assert!(
        b.confirm_restart(
            b.base.transaction_id(),
            b.base.binding(),
            &b.load().unwrap(),
            &b.base
                .transaction
                .entries
                .iter()
                .map(|e| e.source_path.to_string_lossy().into_owned())
                .collect(),
            RequestedAction::Undo
        )
        .is_err()
    );
    assert!(b.undo(&b.load().unwrap(), &AtomicBool::new(false)).is_err());
}
#[test]
fn journal_substitution_and_issuer_directory_symlink_are_refused() {
    use std::os::unix::fs::symlink;
    let b = pending();
    let a = grant(&b);
    let path = b.store.ticket.root.join(NAMESPACE).join(LEAF);
    let kept = path.with_extension("kept");
    fs::rename(&path, &kept).unwrap();
    symlink(&kept, &path).unwrap();
    assert!(b.accept_approval(&a, RequestedAction::Undo).is_err());
    assert!(!b.base.transaction.entries[0].source_path.exists());
    let b = pending();
    let a = grant(&b);
    let path = &a.context.verifier.directory;
    let kept = path.with_extension("kept");
    fs::rename(path, &kept).unwrap();
    symlink(&kept, path).unwrap();
    assert!(
        a.consume(&a.context.verifier, RequestedAction::Undo, &request(&b))
            .is_err()
    );
    assert!(!kept.join(format!("used-{}", a.nonce)).exists());
}
#[test]
fn missing_corrupt_and_partial_approval_storage_fail_closed() {
    for case in 0..4 {
        let b = pending();
        let a = grant(&b);
        let path = a
            .context
            .verifier
            .directory
            .join(format!("grant-{}", a.nonce));
        match case {
            0 => {
                fs::rename(&path, path.with_extension("retained")).unwrap();
            }
            1 => {
                fs::write(&path, b"corrupt").unwrap();
            }
            2 => {
                fs::write(
                    a.context
                        .verifier
                        .directory
                        .join(format!("used-{}", a.nonce)),
                    b"partial",
                )
                .unwrap();
            }
            _ => {
                let dir = &a.context.verifier.directory;
                fs::rename(dir, dir.with_extension("retained")).unwrap();
            }
        }
        assert!(b.accept_approval(&a, RequestedAction::Undo).is_err());
        assert!(!b.base.transaction.entries[0].source_path.exists());
    }
}
#[test]
fn failure_after_consumption_requires_new_issuer_decision() {
    let b = pending();
    let a = grant(&b);
    let destination = b.base.transaction.entries[0].destination_path.clone();
    let before = fs::read(b.store.ticket.root.join(NAMESPACE).join(LEAF)).unwrap();
    assert!(
        b.accept_approval_with(&a, RequestedAction::Undo, &mut Real, || {
            fs::write(&destination, b"changed during consumption")?;
            Ok(())
        })
        .is_err()
    );
    assert!(b.accept_approval(&a, RequestedAction::Undo).is_err());
    assert!(b.undo(&b.load().unwrap(), &AtomicBool::new(false)).is_err());
    assert_eq!(
        fs::read(destination).unwrap(),
        b"changed during consumption"
    );
    assert_eq!(
        fs::read(b.store.ticket.root.join(NAMESPACE).join(LEAF)).unwrap(),
        before
    );
}
#[test]
fn approval_consumption_precedes_pending_record_repair() {
    let b = fixture(1);
    let record = encoded(&frame(&b.base, 0, Fact::ApplyIntent, [0; 32]));
    b.store
        .file
        .write_all_at(&record[..75], b.store.layout.base_end)
        .unwrap();
    b.store.file.sync_all().unwrap();
    let root = b.store.ticket.root.clone();
    let original = b.base.original_bytes().to_vec();
    drop(b);
    let b = issuer_fixture::open(
        &root,
        Authority::decode_legacy(&original, usize::MAX).unwrap(),
    )
    .unwrap();
    assert!(b.load().is_err());
    let a = grant(&b);
    b.accept_approval(&a, RequestedAction::Undo).unwrap();
    let result = b.undo(&b.load().unwrap(), &AtomicBool::new(false)).unwrap();
    restored(&result.transaction);
    assert!(b.accept_approval(&a, RequestedAction::Undo).is_err());
}

#[test]
fn a_self_signed_issuer_cannot_replace_the_configured_issuer() {
    use super::super::approval::Issuer;
    let b = pending();
    let dir = tempfile::Builder::new()
        .prefix("emuwiz-foreign-issuer-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
        .keep();
    let key =
        ring::signature::Ed25519KeyPair::generate_pkcs8(&ring::rand::SystemRandom::new()).unwrap();
    // Stronger than a copied checksum: valid signature from an attacker key,
    // exact original plan and journal image, but not the selected issuer.
    let foreign = Issuer::new(
        &dir,
        b.base.original_bytes().to_vec(),
        b.store.ticket.clone(),
        key.as_ref(),
    )
    .unwrap();
    let context = foreign.context(&b.store, &b.base).unwrap();
    let forged = foreign
        .issue(&context, RequestedAction::Undo, &request(&b))
        .unwrap();
    assert!(
        b.accept_approval(&forged, RequestedAction::Undo).is_err(),
        "self-signed grant replaced configured issuer"
    );
    assert!(!b.base.transaction.entries[0].source_path.exists());
}

#[test]
fn failed_execution_cannot_reuse_the_consumed_handoff() {
    let b = pending();
    let a = grant(&b);
    b.accept_approval(&a, RequestedAction::Undo).unwrap();
    let receipt = b.load().unwrap();
    let root = b.store.ticket.root.clone();
    let retained = root.with_extension("temporarily-moved");
    fs::rename(&root, &retained).unwrap();
    assert!(b.undo(&receipt, &AtomicBool::new(false)).is_err());
    fs::rename(&retained, &root).unwrap();
    assert!(
        b.undo(&receipt, &AtomicBool::new(false)).is_err(),
        "failed operation retained in-memory authority"
    );
    assert!(b.accept_approval(&a, RequestedAction::Undo).is_err());
    assert!(!receipt.transaction.entries[0].source_path.exists());
    assert_eq!(
        fs::read(&receipt.transaction.entries[0].destination_path).unwrap(),
        b"synthetic original bytes 0"
    );
}
