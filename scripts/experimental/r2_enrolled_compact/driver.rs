//! Test CLI inside the existing 4ab8 bridge module. No recovery algorithms here.
use super::*;
use ring::{
    rand::SystemRandom,
    signature::{Ed25519KeyPair, KeyPair},
};
use serde_json::{Value, json};
use std::io::{Read, Write};

fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(fail("fixture input is not regular"));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(bytes)
}
fn write_new(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    File::open(path.parent().unwrap())?.sync_all()
}
fn decode<T: serde::de::DeserializeOwned>(value: Value) -> io::Result<T> {
    serde_json::from_value(value).map_err(fail)
}
fn json_file<T: serde::de::DeserializeOwned>(path: &Path) -> io::Result<T> {
    serde_json::from_slice(&read(path)?).map_err(fail)
}
fn path<'a>(v: &'a Value, field: &str) -> io::Result<&'a Path> {
    v[field]
        .as_str()
        .map(Path::new)
        .ok_or_else(|| fail(format!("missing {field}")))
}
fn receipt(value: Value) -> io::Result<Receipt> {
    Ok(Receipt {
        transaction: decode(value["transaction"].clone())?,
        prefix: decode(value["prefix"].clone())?,
    })
}
fn wire(r: &Receipt) -> Value {
    json!({"transaction":r.transaction,"prefix":r.prefix})
}
fn image(store: &Store) -> io::Result<String> {
    store.bound()?;
    store.allocation()?;
    let mut bytes = vec![0; usize::try_from(store.layout.length).map_err(fail)?];
    store.file.read_exact_at(&mut bytes, 0)?;
    store.bound()?;
    Ok(Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}
fn observed(store: &Store, base: &Authority) -> io::Result<Value> {
    let snapshot = store.scan(base)?;
    let view = materialize(base, &snapshot.stream, usize::MAX).map_err(protocol)?;
    Ok(
        json!({"container_sha":image(store)?,"rollback_recorded":view.rollback_recorded,
        "entries":view.entries.iter().map(|e|format!("{e:?}")).collect::<Vec<_>>(),
        "pending_checkpoint":snapshot.pending.is_some(),"committed_prefix":snapshot.stream,
        "report":format!("{:?}",runtime::project(base,&snapshot.stream,usize::MAX))}),
    )
}
fn restored(base: &Authority) -> io::Result<()> {
    for e in &base.transaction.entries {
        let actual = crate::dat::rename_apply::identity::capture_identity(&e.source_path)?;
        if actual != e.identity {
            return Err(fail("original source identity not restored"));
        }
        match std::fs::symlink_metadata(&e.destination_path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            _ => return Err(fail("destination is not verified absent")),
        }
    }
    Ok(())
}
fn independently_registered(dir: &Path, bytes: &[u8]) -> io::Result<(Authority, Ticket)> {
    let original = read(&dir.join("approved-original.json"))?;
    if original != bytes {
        return Err(fail(
            "issuer original plan differs from requested transaction",
        ));
    }
    let base = Authority::decode_legacy(&original, 1024 * 1024).map_err(protocol)?;
    let ticket: Ticket = json_file(&dir.join("registered-ticket.json"))?;
    Ok((base, ticket))
}

pub(crate) fn run(args: &[String]) -> io::Result<Value> {
    if args.len() != 4 {
        return Err(fail("synthetic CLI: mode original.json request.json"));
    }
    let mode = args[1].as_str();
    let original = read(Path::new(&args[2]))?;
    let request: Value = json_file(Path::new(&args[3]))?;
    let base = Authority::decode_legacy(&original, 1024 * 1024).map_err(protocol)?;
    let root = PathBuf::from(&base.transaction.source_scan_root);
    if mode == "provision-issuer" {
        let dir = path(&request, "issuer_directory")?;
        private(&open_dir(dir)?)?;
        let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).map_err(fail)?;
        let pair = Ed25519KeyPair::from_pkcs8(key.as_ref()).map_err(fail)?;
        let verifier = approval::Verifier {
            directory: dir.into(),
            identity: identity(&open_dir(dir)?)?,
            public_key: pair.public_key().as_ref().to_vec(),
        };
        // Only this separate fixture-controller process receives key material.
        write_new(&dir.join("signing-key.der"), key.as_ref())?;
        write_new(&dir.join("approved-original.json"), &original)?;
        write_new(
            &dir.join("approved-root.json"),
            &serde_json::to_vec(&identity(&open_dir(&root)?)?).map_err(fail)?,
        )?;
        write_new(
            &dir.join("public-verifier.json"),
            &serde_json::to_vec(&verifier).map_err(fail)?,
        )?;
        return Ok(json!({"ok":true,"provisioned":true}));
    }
    if mode == "register-issuer" {
        let dir = path(&request, "issuer_directory")?;
        if read(&dir.join("approved-original.json"))? != original {
            return Err(fail("unapproved original"));
        }
        let approved_root: (u64, u64) = json_file(&dir.join("approved-root.json"))?;
        if identity(&open_dir(&root)?)? != approved_root {
            return Err(fail("issuer root changed"));
        }
        // Controller derives identities from the original approved root, not a
        // worker-selected ticket or a journal's claimed paths.
        let directory = open_dir(&root.join(NAMESPACE))?;
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(root.join(NAMESPACE).join(LEAF))?;
        let ticket = Ticket {
            root: root.clone(),
            root_id: approved_root,
            directory_id: identity(&directory)?,
            file_id: identity(&file)?,
            binding: base.binding(),
        };
        let store = Store::reopen(&ticket, &base, CAP)?;
        let snapshot = store.scan(&base)?;
        if !snapshot.stream.is_empty() || snapshot.pending.is_some() {
            return Err(fail("initial registration is no longer fresh"));
        }
        write_new(
            &dir.join("registered-ticket.json"),
            &serde_json::to_vec(&ticket).map_err(fail)?,
        )?;
        return Ok(json!({"ok":true,"registered":true}));
    }
    if mode == "issue" {
        let dir = path(&request, "issuer_directory")?;
        let (base, ticket) = independently_registered(dir, &original)?;
        let issuer = approval::Issuer::new(
            dir,
            original,
            ticket.clone(),
            &read(&dir.join("signing-key.der"))?,
        )?;
        let store = Store::reopen(&ticket, &base, CAP)?;
        let context = issuer.context(&store, &base)?;
        drop(store);
        let b = Bridge::reopen_trusted(&issuer.verifier, &context, base)?;
        let action = match request["action"].as_str() {
            Some("Apply") => RequestedAction::Apply,
            Some("Undo") => RequestedAction::Undo,
            _ => return Err(fail("issuer action")),
        };
        let observations = serde_json::to_vec(&b.observations()?).map_err(fail)?;
        let grant = issuer.issue(&context, action, &observations)?;
        return Ok(json!({"ok":true,"approval":grant}));
    }
    if mode == "initialize" {
        let b = Bridge::create(&root, base)?;
        return Ok(
            json!({"ok":true,"ticket":b.store.ticket,"receipt":wire(&b.load()?),"container_sha":image(&b.store)?}),
        );
    }
    if mode == "inspect" || mode == "verify-release" {
        let ticket: Ticket = decode(request["ticket"].clone())?;
        if ticket.root != root {
            return Err(fail("foreign inspection root"));
        }
        let store = Store::reopen(&ticket, &base, CAP)?;
        let view = observed(&store, &base)?;
        if mode == "verify-release" {
            let s = store.scan(&base)?;
            let obs = materialize(&base, &s.stream, usize::MAX).map_err(protocol)?;
            if s.pending.is_some()
                || !obs.rollback_recorded
                || obs
                    .entries
                    .iter()
                    .any(|e| !matches!(e, ObservedEntry::Undone | ObservedEntry::Unchanged))
            {
                return Err(fail("compact rollback is not verified terminal"));
            }
            restored(&base)?;
            store.bound()?;
        }
        return Ok(json!({"ok":true,"view":view}));
    }
    let trusted: approval::Verifier = json_file(path(&request, "verifier_path")?)?;
    let grant: approval::Approval = decode(
        request
            .get("approval")
            .cloned()
            .ok_or_else(|| fail("genuine signed restart approval required"))?,
    )?;
    let b = Bridge::reopen_trusted(&trusted, &grant.context, base)?;
    let requested = request.get("receipt").cloned().map(receipt).transpose()?;
    // Explicitly supplied stale/foreign complete receipts cannot trigger even
    // approved checkpoint repair before their identity mismatch is refused.
    if let Some(r) = &requested {
        b.verify(r)?;
    }
    let action = if mode == "apply" {
        RequestedAction::Apply
    } else {
        RequestedAction::Undo
    };
    b.accept_approval(&grant, action)?;
    let r = match requested {
        Some(r) => r,
        None => b.load()?,
    };
    if let Some(index) = request["crash_before_applied"].as_u64() {
        if index as usize >= r.transaction.entries.len() {
            return Err(fail("fault index"));
        }
        *b.fault.borrow_mut() = Some((EntryState::Applied, index as usize, false));
    }
    let (success, core_transaction, core_message) = match mode {
        "apply" => {
            let outcome = b.apply(&r)?;
            (
                outcome.transaction.state == TransactionState::Applied,
                Some(outcome.transaction),
                "Apply completed".to_string(),
            )
        }
        "undo" => {
            let outcome = b.undo(&r, &AtomicBool::new(false))?;
            (
                matches!(outcome.result, RollbackResult::FullyRolledBack),
                Some(outcome.transaction),
                format!("{:?}", outcome.result),
            )
        }
        "verify-checkpoint" => {
            let _lease = b.consume_confirmation(&r, RequestedAction::Undo)?;
            b.verify(&r)?;
            (
                true,
                None,
                "Complete checkpoint verified; no publication requested".into(),
            )
        }
        _ => return Err(fail("unsupported worker mode")),
    };
    let complete = b.load()?;
    if let Some(tx) = &core_transaction {
        if tx.transaction_id != complete.transaction.transaction_id
            || tx.state != complete.transaction.state
            || tx.entries.len() != complete.transaction.entries.len()
            || tx
                .entries
                .iter()
                .zip(&complete.transaction.entries)
                .any(|(a, b)| {
                    a.state != b.state
                        || a.identity != b.identity
                        || a.operation != b.operation
                        || a.source_path != b.source_path
                        || a.destination_path != b.destination_path
                })
        {
            return Err(fail("core outcome and complete compact receipt disagree"));
        }
    }
    if success && mode == "undo" {
        restored(&b.base)?;
    }
    Ok(
        json!({"ok":true,"operation_success":success,"receipt":wire(&complete),"ticket":b.store.ticket,
        "container_sha":image(&b.store)?,"core_message":core_message,"verify_only":mode=="verify-checkpoint"}),
    )
}
