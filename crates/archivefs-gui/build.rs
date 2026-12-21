//! Records which source commit this binary was built from, so About and Settings can show it.
//!
//! Order: `EMUWIZ_BUILD_COMMIT` (a packager or CI step may set it), then `git rev-parse HEAD` of the
//! source tree. If neither works (a source tarball with no git), nothing is recorded and the GUI says
//! "commit unknown". Only the GUI crate depends on this, so a new commit rebuilds one crate, not the core.
use std::{env, path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn main() {
    println!("cargo:rerun-if-env-changed=EMUWIZ_BUILD_COMMIT");
    let manifest = env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let in_repo = |a: &[&str]| -> Option<String> {
        let mut full = vec!["-C", manifest.as_str()];
        full.extend_from_slice(a);
        git(&full)
    };
    // A moving branch ref or HEAD means a new commit: rebuild this crate's identity then.
    if let Some(p) = in_repo(&["rev-parse", "--git-path", "HEAD"]) {
        let p = if Path::new(&p).is_absolute() {
            p
        } else {
            format!("{manifest}/{p}")
        };
        println!("cargo:rerun-if-changed={p}");
    }
    if let Some(r) = in_repo(&["symbolic-ref", "-q", "HEAD"])
        && let Some(p) = in_repo(&["rev-parse", "--git-path", &r])
    {
        let p = if Path::new(&p).is_absolute() {
            p
        } else {
            format!("{manifest}/{p}")
        };
        println!("cargo:rerun-if-changed={p}");
    }
    let commit = env::var("EMUWIZ_BUILD_COMMIT")
        .ok()
        .filter(|c| !c.trim().is_empty())
        .or_else(|| in_repo(&["rev-parse", "HEAD"]));
    if let Some(commit) = commit {
        println!("cargo:rustc-env=EMUWIZ_BUILD_COMMIT={}", commit.trim());
    }
}
