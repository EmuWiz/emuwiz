//! Synthetic privileged service boundary. Never compiled into the normal library.
//! The administrator pins the issuer, original plan and one grant OUTSIDE the
//! journal. This service has no issue-grant request and receives no signing key.
//! Kernel peer credentials authenticate the configured client; they do not mean
//! that the client has approval. Only the independently registered grant does.
use super::*;
use std::io::{Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};

const FRAME_LIMIT: usize = 16 * 1024;
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Registration {
    original: Vec<u8>,
    issuer: approval::Verifier,
    approval: approval::Approval,
    client_uid: u32,
}
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    action: String,
    transaction_id: String,
    nonce: String,
}
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Response {
    complete: bool,
    diagnostic: String,
}
fn frame<T: Serialize>(stream: &mut UnixStream, value: &T) -> io::Result<()> {
    let bytes = serde_json::to_vec(value).map_err(fail)?;
    if bytes.len() > FRAME_LIMIT {
        return Err(fail("service request/response limit"));
    }
    stream.write_all(&(bytes.len() as u32).to_le_bytes())?;
    stream.write_all(&bytes)
}
fn receive<T: serde::de::DeserializeOwned>(stream: &mut UnixStream) -> io::Result<T> {
    let mut size = [0; 4];
    stream.read_exact(&mut size)?;
    let size = u32::from_le_bytes(size) as usize;
    if size == 0 || size > FRAME_LIMIT {
        return Err(fail("invalid service frame size"));
    }
    let mut bytes = vec![0; size];
    stream.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(fail)
}
fn peer(stream: &UnixStream) -> io::Result<libc::ucred> {
    let mut value = libc::ucred {
        pid: 0,
        uid: 0,
        gid: 0,
    };
    let mut size = std::mem::size_of_val(&value) as libc::socklen_t;
    let result = unsafe {
        libc::getsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            &mut value as *mut _ as *mut libc::c_void,
            &mut size,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    if size as usize != std::mem::size_of_val(&value) || value.pid <= 0 {
        return Err(fail("invalid kernel peer credentials"));
    }
    Ok(value)
}
fn administrator_directory(path: &Path, private: bool) -> io::Result<File> {
    if unsafe { libc::geteuid() } != 0 || fs::canonicalize(path)? != path {
        return Err(fail(
            "service requires administrator-owned canonical directory",
        ));
    }
    let dir = open_dir(path)?;
    let m = dir.metadata()?;
    if m.uid() != 0 || m.mode() & if private { 0o077 } else { 0o022 } != 0 {
        return Err(fail("service directory ownership/permissions invalid"));
    }
    Ok(dir)
}
fn registration(path: &Path) -> io::Result<Registration> {
    let directory = path
        .parent()
        .ok_or_else(|| fail("registration parent missing"))?;
    let dir = administrator_directory(directory, true)?;
    let name = path
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(|| fail("registration name"))?;
    let bytes = approval::read_record(&dir, name)?;
    serde_json::from_slice(&bytes).map_err(fail)
}
// The compact materializer intentionally omits per-attempt timestamps and
// diagnostic/preflight observations. Compare the complete remaining record,
// including every state and unknown authority field; never ignore operation
// authority, directory cleanup authority, identity or completion state.
fn completion_agrees(reported: &RenameTransaction, persisted: &RenameTransaction) -> bool {
    if reported.entries.len() != persisted.entries.len()
        || persisted.state != TransactionState::RolledBack
        || persisted
            .entries
            .iter()
            .any(|e| !matches!(e.state, EntryState::RolledBack | EntryState::Skipped))
    {
        return false;
    }
    let mut normalized = reported.clone();
    for (entry, durable) in normalized.entries.iter_mut().zip(&persisted.entries) {
        entry.preflight_passed = durable.preflight_passed;
        entry.preflight_failures = durable.preflight_failures.clone();
        entry.failure_reason = durable.failure_reason.clone();
        entry.applied_at_unix = durable.applied_at_unix;
        entry.rolled_back_at_unix = durable.rolled_back_at_unix;
    }
    normalized == *persisted
}
fn execute(reg: &Registration, req: &Request, crash: bool) -> io::Result<()> {
    // No caller-supplied plan, issuer, digest, path or permission is admitted.
    let base = Authority::decode_legacy(&reg.original, usize::MAX).map_err(protocol)?;
    if req.action != "undo"
        || req.transaction_id != base.transaction_id()
        || req.nonce != reg.approval.nonce
    {
        return Err(fail(
            "request differs from administrator-approved transaction/grant",
        ));
    }
    let b = Bridge::reopen_trusted(&reg.issuer, &reg.approval.context, base)?;
    b.accept_approval_with(&reg.approval, RequestedAction::Undo, &mut Real, || {
        if crash {
            unsafe { libc::_exit(73) }
        }
        Ok(())
    })?;
    let result = b.undo(&b.load()?, &AtomicBool::new(false))?;
    if result.result != RollbackResult::FullyRolledBack {
        return Err(fail(format!("recovery incomplete: {:?}", result.result)));
    }
    let recovered = b.load()?;
    if !completion_agrees(&result.transaction, &recovered.transaction) {
        return Err(fail("recovered state and receipt disagree"));
    }
    Ok(())
}
/// One bounded request. The controller starts another process for another
/// request. No grant issuance, migration or automatic recovery is available.
fn serve(config: &Path, socket: &Path, crash: bool) -> io::Result<()> {
    let reg = registration(config)?;
    let parent = socket
        .parent()
        .ok_or_else(|| fail("socket parent missing"))?;
    let held = administrator_directory(parent, false)?;
    let original = identity(&held)?;
    let listener = UnixListener::bind(socket)?; // Refuse preexisting socket/leaf.
    fs::set_permissions(socket, fs::Permissions::from_mode(0o666))?;
    held.sync_all()?;
    listener.set_nonblocking(true)?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if std::time::Instant::now() >= deadline {
                    return Err(fail("bounded service accept timeout"));
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            Err(e) => return Err(e),
        }
    };
    stream.set_read_timeout(Some(std::time::Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(std::time::Duration::from_secs(5)))?;
    let result = (|| {
        if original != identity(&administrator_directory(parent, false)?)? {
            return Err(fail("service endpoint parent rebound"));
        }
        if peer(&stream)?.uid != reg.client_uid {
            return Err(fail(
                "client identity not authorised by service configuration",
            ));
        }
        let request: Request = receive(&mut stream)?;
        execute(&reg, &request, crash)
    })();
    let response = match result {
        Ok(()) => Response {
            complete: true,
            diagnostic: "verified complete rollback".into(),
        },
        Err(e) => Response {
            complete: false,
            diagnostic: e.to_string(),
        },
    };
    frame(&mut stream, &response)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command};
    use std::time::{Duration, Instant};
    const DRIVER: &str = "dat::rename_apply::compact_recovery::storage::integration::tests::protected_service::tests::process_driver";
    #[test]
    fn process_driver() {
        let Some(role) = std::env::var_os("EMUWIZ_PROTECTED_ROLE") else {
            return;
        };
        let public = PathBuf::from(std::env::var_os("EMUWIZ_PROTECTED_PUBLIC").unwrap());
        let socket = public.join(std::env::var("EMUWIZ_PROTECTED_SOCKET").unwrap());
        if role == "server" {
            let config = PathBuf::from(std::env::var_os("EMUWIZ_PROTECTED_REGISTRATION").unwrap());
            serve(
                &config,
                &socket,
                std::env::var_os("EMUWIZ_PROTECTED_CRASH").is_some(),
            )
            .unwrap();
        } else {
            assert_eq!(unsafe { libc::geteuid() }, 65534);
            let elevation = Command::new("/usr/bin/sudo")
                .args(["-n", "true"])
                .output()
                .unwrap();
            assert!(
                !elevation.status.success(),
                "fixture client must not have a sudo elevation route"
            );
            let mut stream = UnixStream::connect(&socket).unwrap();
            assert_eq!(
                peer(&stream).unwrap().uid,
                0,
                "endpoint must be a real privileged peer"
            );
            let request: Request =
                serde_json::from_str(&std::env::var("EMUWIZ_PROTECTED_REQUEST").unwrap()).unwrap();
            frame(&mut stream, &request).unwrap();
            let response = receive::<Response>(&mut stream);
            println!(
                "CLIENT_RESULT {}",
                match response {
                    Ok(v) => serde_json::to_string(&v).unwrap(),
                    Err(_) => "{\"complete\":false,\"diagnostic\":\"service disconnected\"}".into(),
                }
            );
            if let Some(path) = std::env::var_os("EMUWIZ_PROTECTED_PROBE") {
                let path = PathBuf::from(path);
                for name in ["delete", "replace", "read", "rename"] {
                    let result = match name {
                        "delete" => fs::remove_file(&path),
                        "replace" => fs::write(&path, b"foreign rollback/replacement"),
                        "read" => fs::read(&path).map(|_| ()),
                        _ => fs::rename(&path, path.with_extension("foreign")),
                    };
                    assert_eq!(
                        result.unwrap_err().kind(),
                        io::ErrorKind::PermissionDenied,
                        "{name}"
                    );
                }
                println!("CLIENT_PROTECTION delete/replace/read/rename refused");
            }
        }
    }
    fn command(public: &Path, socket: &str) -> Command {
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", DRIVER, "--nocapture"])
            .env_remove("LD_PRELOAD")
            .env_remove("LD_LIBRARY_PATH")
            .env("EMUWIZ_PROTECTED_PUBLIC", public)
            .env("EMUWIZ_PROTECTED_SOCKET", socket);
        c
    }
    fn start(public: &Path, socket: &str, config: &Path, crash: bool) -> Child {
        let mut c = command(public, socket);
        c.env("EMUWIZ_PROTECTED_ROLE", "server")
            .env("EMUWIZ_PROTECTED_REGISTRATION", config);
        if crash {
            c.env("EMUWIZ_PROTECTED_CRASH", "1");
        }
        let mut server = c.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !public.join(socket).exists() {
            assert!(
                server.try_wait().unwrap().is_none(),
                "service failed during startup"
            );
            assert!(Instant::now() < deadline, "bounded service startup");
            std::thread::sleep(Duration::from_millis(10));
        }
        server
    }
    fn client(public: &Path, socket: &str, request: &Request, probe: Option<&Path>) -> Child {
        let mut c = {
            let mut client = Command::new(public.join("client/debug/deps/test-driver"));
            client
                .args(["--exact", DRIVER, "--nocapture"])
                .env_remove("LD_PRELOAD")
                .env_remove("LD_LIBRARY_PATH")
                .env("EMUWIZ_PROTECTED_PUBLIC", public)
                .env("EMUWIZ_PROTECTED_SOCKET", socket)
                .env("TMPDIR", public.join("client/debug/emuwiz-test-env"));
            client
        };
        c.uid(65534)
            .gid(65534)
            .env("EMUWIZ_PROTECTED_ROLE", "client")
            .env(
                "EMUWIZ_PROTECTED_REQUEST",
                serde_json::to_string(request).unwrap(),
            )
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());
        if let Some(p) = probe {
            c.env("EMUWIZ_PROTECTED_PROBE", p);
        }
        c.spawn().unwrap()
    }
    fn response(client: Child) -> Response {
        let output = client.wait_with_output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8(output.stdout).unwrap();
        print!("{stdout}");
        let line = stdout
            .lines()
            .find_map(|l| l.strip_prefix("CLIENT_RESULT "))
            .unwrap();
        serde_json::from_str(line).unwrap()
    }
    fn register(public: &Path, b: &Bridge, name: &str) -> (PathBuf, Request) {
        let grant = super::super::issuer_fixture::grant(b, RequestedAction::Undo).unwrap();
        let reg = Registration {
            original: b.base.original_bytes().to_vec(),
            issuer: b.issuer.borrow().clone().unwrap(),
            approval: grant.clone(),
            client_uid: 65534,
        };
        let controller = public.join("controller");
        let dir = administrator_directory(&controller, true).unwrap();
        let bytes = serde_json::to_vec(&reg).unwrap();
        approval::publish(&dir, name, &bytes).unwrap();
        (
            controller.join(name),
            Request {
                action: "undo".into(),
                transaction_id: b.base.transaction_id().into(),
                nonce: grant.nonce,
            },
        )
    }
    /// Run only through the explicitly authorised, root-owned fixture binary.
    #[test]
    #[ignore = "requires isolated root-owned service and real unprivileged UID-65534 client; no production access"]
    fn protected_service_client_cannot_rollback_consumption_or_issue_authority() {
        assert_eq!(unsafe { libc::geteuid() }, 0);
        unsafe {
            libc::umask(0o077);
        }
        let public = tempfile::Builder::new()
            .prefix("emuwiz-r2-protected-boundary-")
            .tempdir_in("/tmp")
            .unwrap()
            .keep();
        fs::set_permissions(&public, fs::Permissions::from_mode(0o755)).unwrap();
        fs::create_dir(public.join("controller")).unwrap();
        let profile = public.join("client/debug");
        fs::create_dir_all(profile.join("deps")).unwrap();
        for p in [public.join("client"), profile.clone(), profile.join("deps")] {
            fs::set_permissions(p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        fs::copy(
            std::env::current_exe().unwrap(),
            profile.join("deps/test-driver"),
        )
        .unwrap();
        fs::set_permissions(
            profile.join("deps/test-driver"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        let client_env = profile.join("emuwiz-test-env");
        fs::create_dir(&client_env).unwrap();
        let path = std::ffi::CString::new(client_env.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::chown(path.as_ptr(), 65534, 65534) }, 0);
        let b = super::super::fixture(1);
        let tx = b.apply(&b.load().unwrap()).unwrap().transaction;
        let original = b.base.original_bytes().to_vec();
        let root = b.store.ticket.root.clone();
        let allocation = b.store.allocation().unwrap();
        let (config, req) = register(&public, &b, "registration-1");
        let marker = b
            .issuer
            .borrow()
            .as_ref()
            .unwrap()
            .directory
            .join(format!("used-{}", req.nonce));
        let key = super::super::issuer_fixture::config_path(&root).unwrap();
        let old_dir = public.join("old-publisher");
        fs::create_dir(&old_dir).unwrap();
        fs::set_permissions(&old_dir, fs::Permissions::from_mode(0o755)).unwrap();
        let mut old_tx = tx.clone();
        old_tx.transaction_id = "synthetic".into();
        let old_bytes = serde_json::to_vec(&old_tx).unwrap();
        let old_path = old_dir.join("synthetic.json");
        fs::write(&old_path, &old_bytes).unwrap();
        fs::set_permissions(&old_path, fs::Permissions::from_mode(0o644)).unwrap();
        let publisher =
            std::env::var_os("EMUWIZ_V2_OLD_PUBLISHER").expect("preserved old publisher required");
        let preserved = public.join("pre-r2-publisher");
        fs::copy(&publisher, &preserved).unwrap();
        fs::set_permissions(&preserved, fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(
            Sha256::digest(fs::read(&publisher).unwrap()),
            Sha256::digest(fs::read(&preserved).unwrap())
        );
        let output = Command::new(&preserved)
            .arg(&old_dir)
            .uid(65534)
            .gid(65534)
            .output()
            .unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("PermissionDenied"),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert_eq!(fs::read(&old_path).unwrap(), old_bytes);
        assert_eq!(
            fs::read_dir(&old_dir).unwrap().count(),
            1,
            "no old-publisher stage created"
        );
        println!("OLD_PUBLISHER denied by real root-owned namespace; original journal unchanged");
        let container = root.join(NAMESPACE).join(LEAF);
        let container_before = fs::read(&container).unwrap();
        drop(b);
        let mut rejected = req.clone_request();
        rejected.action = "issue".into();
        let mut s = start(&public, "issue.sock", &config, false);
        let result = response(client(&public, "issue.sock", &rejected, Some(&key)));
        assert!(!result.complete && result.diagnostic.contains("administrator-approved"));
        assert!(s.wait().unwrap().success());
        for (socket, protected) in [
            ("registration.sock", config.as_path()),
            ("journal.sock", container.as_path()),
            ("rom.sock", tx.entries[0].destination_path.as_path()),
        ] {
            let mut s = start(&public, socket, &config, false);
            assert!(!response(client(&public, socket, &rejected, Some(protected))).complete);
            assert!(s.wait().unwrap().success());
        }
        assert_eq!(fs::read(&container).unwrap(), container_before);
        assert!(
            !marker.exists(),
            "client issuance refusal must not consume real approval"
        );
        let mut s = start(&public, "death.sock", &config, true);
        assert!(!response(client(&public, "death.sock", &req, None)).complete);
        assert_eq!(s.wait().unwrap().code(), Some(73));
        assert!(marker.exists(), "crash must leave persistent consumption");
        assert!(!tx.entries[0].source_path.exists());
        assert_eq!(
            fs::read(&tx.entries[0].destination_path).unwrap(),
            b"synthetic original bytes 0"
        );
        let marker_bytes = fs::read(&marker).unwrap();
        let mut s = start(&public, "restart.sock", &config, false);
        let result = response(client(&public, "restart.sock", &req, Some(&marker)));
        assert!(!result.complete, "restart must not restore spent authority");
        assert!(s.wait().unwrap().success());
        assert_eq!(fs::read(&marker).unwrap(), marker_bytes);
        let base = Authority::decode_legacy(&original, usize::MAX).unwrap();
        let b = super::super::issuer_fixture::open(&root, base).unwrap();
        let (config2, req2) = register(&public, &b, "registration-2");
        drop(b); // New explicit administrator approval, never automatic retry.
        let mut s1 = start(&public, "concurrent-1.sock", &config2, false);
        let mut s2 = start(&public, "concurrent-2.sock", &config2, false);
        let c1 = client(&public, "concurrent-1.sock", &req2, None);
        let c2 = client(&public, "concurrent-2.sock", &req2, None);
        let results = [response(c1), response(c2)];
        assert!(s1.wait().unwrap().success() && s2.wait().unwrap().success());
        assert_eq!(results.iter().filter(|r| r.complete).count(), 1);
        assert_eq!(
            fs::read(&tx.entries[0].source_path).unwrap(),
            b"synthetic original bytes 0"
        );
        assert!(!tx.entries[0].destination_path.exists());
        assert_eq!(
            crate::dat::rename_apply::identity::capture_identity(&tx.entries[0].source_path)
                .unwrap(),
            tx.entries[0].identity
        );
        let base = Authority::decode_legacy(&original, usize::MAX).unwrap();
        let b = super::super::issuer_fixture::open(&root, base).unwrap();
        assert_eq!(
            b.load().unwrap().transaction.state,
            TransactionState::RolledBack
        );
        assert_eq!(b.store.allocation().unwrap(), allocation);
        println!(
            "PROTECTED_SERVICE fixture={} root={} allocated={} checks=issuance-refused,key-protected,registration-protected,journal-protected,rom-protected,old-publisher-denied,crash-spent,restart-refused,marker-protected,concurrent-one-winner,bytes-and-identity-restored,state-agrees,growth-zero",
            public.display(),
            root.display(),
            allocation
        );
    }
    #[test]
    fn bounded_frames_refuse_empty_and_oversized_payloads() {
        for size in [0u32, FRAME_LIMIT as u32 + 1, u32::MAX] {
            let (mut a, mut b) = UnixStream::pair().unwrap();
            a.write_all(&size.to_le_bytes()).unwrap();
            assert!(receive::<Request>(&mut b).is_err());
        }
    }
    #[test]
    fn requests_cannot_supply_an_issuer_or_authority() {
        for extra in ["issuer", "original", "path", "approval", "public_key"] {
            let mut value =
                serde_json::json!({"action":"undo", "transaction_id":"selected", "nonce":"nonce"});
            value[extra] = serde_json::json!("caller-controlled");
            assert!(serde_json::from_value::<Request>(value).is_err());
        }
    }
    #[test]
    fn requests_cannot_retarget_the_registered_plan_or_grant() {
        let b = super::super::fixture(1);
        let tx = b.apply(&b.load().unwrap()).unwrap().transaction;
        let grant = super::super::issuer_fixture::grant(&b, RequestedAction::Undo).unwrap();
        let reg = Registration {
            original: b.base.original_bytes().to_vec(),
            issuer: b.issuer.borrow().clone().unwrap(),
            approval: grant,
            client_uid: 65534,
        };
        let marker = reg
            .issuer
            .directory
            .join(format!("used-{}", reg.approval.nonce));
        let before = b.prefix.borrow().clone();
        for req in [
            Request {
                action: "undo".into(),
                transaction_id: "foreign".into(),
                nonce: reg.approval.nonce.clone(),
            },
            Request {
                action: "undo".into(),
                transaction_id: b.base.transaction_id().into(),
                nonce: "foreign".into(),
            },
            Request {
                action: "apply".into(),
                transaction_id: b.base.transaction_id().into(),
                nonce: reg.approval.nonce.clone(),
            },
        ] {
            assert!(
                execute(&reg, &req, false)
                    .unwrap_err()
                    .to_string()
                    .contains("administrator-approved")
            );
        }
        assert!(!marker.exists());
        assert_eq!(*b.prefix.borrow(), before);
        assert!(!tx.entries[0].source_path.exists());
        assert_eq!(
            fs::read(&tx.entries[0].destination_path).unwrap(),
            b"synthetic original bytes 0"
        );
    }
    #[test]
    fn completion_checks_preserve_full_authority_and_every_operation_state() {
        let b = super::super::fixture(1);
        let mut durable = b.load().unwrap().transaction;
        durable.state = TransactionState::RolledBack;
        durable.entries[0].state = EntryState::RolledBack;
        let mut in_memory = durable.clone();
        in_memory.entries[0].preflight_passed = true;
        in_memory.entries[0].rolled_back_at_unix = Some(123);
        assert!(completion_agrees(&in_memory, &durable));
        for kind in 0..6 {
            let mut wrong = in_memory.clone();
            match kind {
                0 => wrong.transaction_id = "foreign".into(),
                1 => wrong.entries[0].source_path = PathBuf::from("foreign"),
                2 => wrong.created_directories.push(PathBuf::from("foreign")),
                3 => wrong
                    .unknown
                    .insert("foreign".into(), serde_json::json!(true))
                    .map(|_| ())
                    .unwrap_or(()),
                4 => wrong.entries[0].state = EntryState::RollingBack,
                _ => wrong.entries[0].identity.size_bytes += 1,
            }
            assert!(!completion_agrees(&wrong, &durable));
        }
        durable.state = TransactionState::RollingBack;
        assert!(!completion_agrees(&in_memory, &durable));
    }
    impl Request {
        fn clone_request(&self) -> Self {
            Self {
                action: self.action.clone(),
                transaction_id: self.transaction_id.clone(),
                nonce: self.nonce.clone(),
            }
        }
    }
}
