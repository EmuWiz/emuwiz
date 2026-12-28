//! One real exercise of the automatic Redump fetch against the public libretro mirror.
//! Ignored by default: the CI job that names `netproof_` tests runs it with network access.
//! It uses a temporary folder only, the product's own `run()` with the real HTTPS transport and
//! its own pause, and prints `NETPROOF:` lines. Nothing from any person's library is involved
//! (the owned file formats are the made-up set "chd").
use super::*;
use crate::identity_source::managed_snapshot::{
    HttpsManagedSourceTransport, SourceResponseMetadata,
};
use crate::identity_source::net_policy::SystemResolver;
use std::cell::RefCell;
use std::io::Write;
use std::time::Instant;

/// The real transport, noting every download: file, bytes, seconds.
struct Noting {
    inner: HttpsManagedSourceTransport,
    seen: RefCell<Vec<(String, u64, f64)>>,
}

struct Counting<'a> {
    inner: &'a mut dyn Write,
    bytes: u64,
}

impl Write for Counting<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.inner.write(buf)?;
        self.bytes += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

impl ManagedSourceTransport for Noting {
    fn metadata(
        &self,
        url: &str,
        headers: &[(String, String)],
    ) -> std::result::Result<SourceResponseMetadata, String> {
        self.inner.metadata(url, headers)
    }

    fn fetch(
        &self,
        url: &str,
        headers: &[(String, String)],
        maximum_size: u64,
        destination: &mut dyn Write,
    ) -> std::result::Result<SourceResponseMetadata, String> {
        let started = Instant::now();
        let mut counting = Counting {
            inner: destination,
            bytes: 0,
        };
        let result = self.inner.fetch(url, headers, maximum_size, &mut counting);
        let file = url.rsplit('/').next().unwrap_or("?").replace("%20", " ");
        self.seen
            .borrow_mut()
            .push((file, counting.bytes, started.elapsed().as_secs_f64()));
        result
    }
}

#[test]
#[ignore = "needs the network: run by the CI job for netproof_ tests"]
fn netproof_redump_lists_come_from_the_mirror() {
    // Neo Geo CD and PC Engine CD first (never checked before), then the smallest of the others.
    let wanted = [
        "SNK - Neo Geo CD",
        "NEC - PC Engine CD - TurboGrafx-CD",
        "Commodore - CDTV",
    ];
    let mut platforms = BTreeSet::new();
    for label in wanted {
        match recognise_catalogue(Some(label), None) {
            CatalogueRecognition::Games { platform } => {
                println!("NETPROOF: {label} maps to the system {platform}");
                platforms.insert(platform.to_string());
            }
            _ => println!("NETPROOF: {label} maps to no system"),
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (state, registry, root) = (
        dir.path().join("auto.json"),
        dir.path().join("custom.json"),
        dir.path().to_path_buf(),
    );
    PAUSE_MILLIS.store(REDUMP_PAUSE_MILLIS, std::sync::atomic::Ordering::Relaxed);
    println!("NETPROOF: host {}", libretro::ALLOWED_HOST);
    println!(
        "NETPROOF: the pause between lists is {REDUMP_PAUSE_MILLIS} ms, at most {REDUMP_PER_RUN} lists per run"
    );
    let owned: BTreeSet<String> = BTreeSet::from(["chd".to_string()]);
    let go = |label: &str| {
        let transport = Noting {
            inner: HttpsManagedSourceTransport::default(),
            seen: RefCell::default(),
        };
        let started = Instant::now();
        let report = run(
            &state,
            &registry,
            &root,
            &platforms,
            &|_| owned.clone(),
            &SystemResolver,
            &transport,
            1_700_000_000,
        );
        println!(
            "NETPROOF: {label} run took {:.1} s; downloads {}; registered {}; declined {}; problems {}",
            started.elapsed().as_secs_f64(),
            transport.seen.borrow().len(),
            report.added.len(),
            report.declined.len(),
            report.problems.len()
        );
        for (file, bytes, seconds) in transport.seen.borrow().iter() {
            println!("NETPROOF: {label} fetched {file}: {bytes} bytes in {seconds:.1} s");
        }
        for added in &report.added {
            println!(
                "NETPROOF: {label} registered {} ({}): {} entries, formats {}",
                added.label,
                added.provider,
                added.entries,
                added.formats.join(" ")
            );
        }
        for (name, why) in &report.declined {
            println!("NETPROOF: {label} declined {name}: {why}");
        }
        for problem in &report.problems {
            println!("NETPROOF: {label} problem: {problem}");
        }
        let fetched = transport.seen.borrow().len();
        (report, fetched)
    };
    let (first, first_fetches) = go("first");
    let (_, second_fetches) = go("second");
    println!("NETPROOF: second run fetched {second_fetches}");
    assert!(
        first_fetches >= 1 && first_fetches <= REDUMP_PER_RUN,
        "{first_fetches}"
    );
    assert_eq!(second_fetches, 0, "a registered list is not fetched again");
    assert!(!first.added.is_empty(), "at least one list registered");
}
