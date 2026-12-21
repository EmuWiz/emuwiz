//! Which build this is, shown in About and Settings next to (not instead of) the release version.
//!
//! Every development build of a release line carries the same package version (for example 0.10.2),
//! so the version alone cannot say which build is installed. The build label and source commit can.
//!
//! WHERE TO BUMP: `DEV_BUILD_LABEL` below is the single place a release owner changes when cutting the
//! next development build (for example "dev.10.4"). The commit is taken at build time by `build.rs`
//! (`EMUWIZ_BUILD_COMMIT`, else `git rev-parse HEAD`); nothing is read from disk at run time.

/// The development build label. Bump this one constant for each development build.
pub(crate) const DEV_BUILD_LABEL: &str = "dev.10.4";

/// The published release version (the package version shared by every build of the line).
pub(crate) const RELEASE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The full source commit recorded at build time, if one was available and well-formed.
pub(crate) fn build_commit() -> Option<&'static str> {
    valid_commit(option_env!("EMUWIZ_BUILD_COMMIT"))
}

/// Accepts only a hexadecimal commit id (7 to 64 characters); anything else is treated as unknown so a
/// malformed value is never shown as if it were a real commit.
fn valid_commit(raw: Option<&str>) -> Option<&str> {
    let c = raw?.trim();
    ((7..=64).contains(&c.len()) && c.bytes().all(|b| b.is_ascii_hexdigit())).then_some(c)
}

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(8)]
}

/// "dev.10.4 · commit c37d91c2", or a plain fallback when the commit is unknown.
pub(crate) fn build_summary_for(label: &str, commit: Option<&str>) -> String {
    match valid_commit(commit) {
        Some(c) => format!("{label} · commit {}", short(c)),
        None => format!("{label} · development build (commit unknown)"),
    }
}

pub(crate) fn build_summary() -> String {
    build_summary_for(DEV_BUILD_LABEL, build_commit())
}

/// One line for the About card and the copied system information.
pub(crate) fn identity_line() -> String {
    format!("Release {RELEASE_VERSION} · build {}", build_summary())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_known_commit_is_shown_short_with_the_build_label() {
        let full = "c37d91c26cacd12ab0e919a9bb90662a9da4b715";
        assert_eq!(
            build_summary_for("dev.10.4", Some(full)),
            "dev.10.4 · commit c37d91c2"
        );
    }

    #[test]
    fn a_missing_or_malformed_commit_says_unknown_never_a_guess() {
        for bad in [
            None,
            Some(""),
            Some("  "),
            Some("not-a-commit"),
            Some("abc12"),
            Some("g37d91c2f"),
        ] {
            let text = build_summary_for("dev.10.4", bad);
            assert!(text.contains("commit unknown"), "{bad:?} -> {text}");
            assert!(!text.contains("commit c"), "{bad:?} -> {text}");
        }
    }

    #[test]
    fn the_identity_line_keeps_release_and_build_separate() {
        let line = identity_line();
        assert!(line.starts_with(&format!("Release {}", env!("CARGO_PKG_VERSION"))));
        assert!(line.contains(&format!("build {DEV_BUILD_LABEL}")));
    }

    #[test]
    fn the_build_label_is_a_development_label_not_the_release_version() {
        assert!(DEV_BUILD_LABEL.starts_with("dev."));
        assert_ne!(DEV_BUILD_LABEL, RELEASE_VERSION);
    }
}
