//! Privileged synthetic fixture controller. NOT a recovery API.
//! Credential location is supplied by the test parent, never a journal path.
use super::super::approval::{Approval, Context, Issuer};
use super::*;
use ring::{rand::SystemRandom, signature::Ed25519KeyPair};
thread_local! { static CONFIGS: RefCell<BTreeMap<PathBuf,PathBuf>> = RefCell::new(BTreeMap::new()); }
#[derive(serde::Serialize, serde::Deserialize)]
struct Configuration {
    original: Vec<u8>,
    ticket: Ticket,
    key: Vec<u8>,
}
pub(super) fn register(b: &Bridge, original: Vec<u8>) {
    let root = tempfile::Builder::new()
        .prefix("emuwiz-test-issuer-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir()
        .unwrap()
        .keep();
    let key = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
    let config = Configuration {
        original,
        ticket: b.store.ticket.clone(),
        key: key.as_ref().to_vec(),
    };
    let path = root.join("issuer-only.json");
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
        .unwrap();
    std::io::Write::write_all(&mut f, &serde_json::to_vec(&config).unwrap()).unwrap();
    f.sync_all().unwrap();
    File::open(&root).unwrap().sync_all().unwrap();
    CONFIGS.with(|c| c.borrow_mut().insert(b.store.ticket.root.clone(), path));
    *b.issuer.borrow_mut() = Some(issuer(&b.store.ticket.root).unwrap().verifier);
}
pub(super) fn config_path(root: &Path) -> io::Result<PathBuf> {
    if let Some(p) = CONFIGS.with(|c| c.borrow().get(root).cloned()) {
        return Ok(p);
    }
    let p = std::env::var_os("EMUWIZ_SYNTHETIC_ISSUER_CONFIG")
        .map(PathBuf::from)
        .ok_or_else(|| fail("no out-of-band fixture issuer configuration"))?;
    let c: Configuration = serde_json::from_slice(&fs::read(&p)?).map_err(fail)?;
    if c.ticket.root != root {
        return Err(fail("foreign fixture controller configuration"));
    }
    Ok(p)
}
fn issuer(root: &Path) -> io::Result<Issuer> {
    let p = config_path(root)?;
    let dir = open_dir(p.parent().unwrap())?;
    private(&dir)?;
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(&p)?;
    private(&f)?;
    use std::io::Read;
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    let c: Configuration = serde_json::from_slice(&bytes).map_err(fail)?;
    if c.ticket.root != root {
        return Err(fail("issuer configuration root differs"));
    }
    Issuer::new(p.parent().unwrap(), c.original, c.ticket, &c.key)
}
pub(super) fn context(root: &Path, base: &Authority) -> io::Result<Context> {
    let p = config_path(root)?;
    let c: Configuration = serde_json::from_slice(&fs::read(p)?).map_err(fail)?;
    let store = Store::reopen(&c.ticket, base, CAP)?;
    issuer(root)?.context(&store, base)
}
pub(super) fn grant(b: &Bridge, action: RequestedAction) -> io::Result<Approval> {
    let issuer = issuer(&b.store.ticket.root)?;
    let context = issuer.context(&b.store, &b.base)?;
    let observations = serde_json::to_vec(&b.observations()?).map_err(fail)?;
    issuer.issue(&context, action, &observations)
}
pub(super) fn open(root: &Path, base: Authority) -> io::Result<Rc<Bridge>> {
    let context = context(root, &base)?;
    Bridge::reopen_trusted(&issuer(root)?.verifier, &context, base)
}
