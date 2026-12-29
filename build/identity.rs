//! Shared by the build scripts of the GUI and the command-line program, so both name the same build.
//!
//! Commit: `EMUWIZ_BUILD_COMMIT` (the bundle step may set it), else `git rev-parse HEAD`.
//! Label, first one that is set:
//!   1. `EMUWIZ_BUILD_LABEL` (the bundle step; the one value to set for a named revision),
//!   2. the first line of `DEV_REVISION` at the repository root (bumped at each cut),
//!   3. `git describe --tags --always` when it names a tag.
//! With none of them the programs say "development build" and the commit. Nothing is read at run time.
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

/// Records `EMUWIZ_BUILD_COMMIT` and `EMUWIZ_BUILD_LABEL` for the crate being built.
pub fn record() {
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
    let revision_file = Path::new(&manifest).join("../../DEV_REVISION");
    println!("cargo:rerun-if-changed={}", revision_file.display());
    let from_file = std::fs::read_to_string(&revision_file)
        .ok()
        .and_then(|text| text.lines().next().map(|l| l.trim().to_string()))
        .filter(|l| !l.is_empty());
    let label = env_nonempty("EMUWIZ_BUILD_LABEL")
        .or(from_file)
        .or_else(|| in_repo(&["describe", "--tags", "--always"]));
    if let Some(label) = label {
        println!("cargo:rustc-env=EMUWIZ_BUILD_LABEL={label}");
    }
}
