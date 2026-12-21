//! Records which build this is, so About and Settings can show it.
//!
//! Commit: `EMUWIZ_BUILD_COMMIT` (a packager or CI step may set it), else `git rev-parse HEAD`.
//! Label:  `EMUWIZ_BUILD_LABEL` (the packager sets it from the release tag or pipeline), else
//!         `git describe --tags --always` when that names a tag (a bare commit id is not a label).
//! With neither available (a source tarball with no git) nothing is recorded and the GUI says
//! "development build". Only the GUI crate depends on this, so a new commit rebuilds one crate.
use std::{env, path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

fn env_nonempty(name: &str) -> Option<String> {
    env::var(name)
        .ok()
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

fn main() {
    println!("cargo:rerun-if-env-changed=EMUWIZ_BUILD_COMMIT");
    println!("cargo:rerun-if-env-changed=EMUWIZ_BUILD_LABEL");
    let manifest = env::var("CARGO_MANIFEST_DIR").unwrap_or_default();
    let in_repo = |a: &[&str]| -> Option<String> {
        let mut full = vec!["-C", manifest.as_str()];
        full.extend_from_slice(a);
        git(&full)
    };
    let watch = |p: String| {
        let p = if Path::new(&p).is_absolute() {
            p
        } else {
            format!("{manifest}/{p}")
        };
        println!("cargo:rerun-if-changed={p}");
    };
    // A moved HEAD or branch ref means a new commit: rebuild this crate's identity then.
    if let Some(p) = in_repo(&["rev-parse", "--git-path", "HEAD"]) {
        watch(p);
    }
    if let Some(r) = in_repo(&["symbolic-ref", "-q", "HEAD"])
        && let Some(p) = in_repo(&["rev-parse", "--git-path", &r])
    {
        watch(p);
    }
    if let Some(commit) =
        env_nonempty("EMUWIZ_BUILD_COMMIT").or_else(|| in_repo(&["rev-parse", "HEAD"]))
    {
        println!("cargo:rustc-env=EMUWIZ_BUILD_COMMIT={commit}");
    }
    let label =
        env_nonempty("EMUWIZ_BUILD_LABEL").or_else(|| in_repo(&["describe", "--tags", "--always"]));
    if let Some(label) = label {
        println!("cargo:rustc-env=EMUWIZ_BUILD_LABEL={label}");
    }
}
