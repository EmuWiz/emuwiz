//! Which build this is, shown in About and Settings next to (not instead of) the release version.
//!
//! Every development build of a release line carries the same package version (for example 0.10.2),
//! so the version alone cannot say which build is installed. The build label and source commit can.
//!
//! Both come from the build process, not from a constant kept by hand: `build.rs` records
//! `EMUWIZ_BUILD_LABEL` (set by the packager from the release tag or pipeline, else
//! `git describe --tags --always` when it names a tag) and `EMUWIZ_BUILD_COMMIT` (else
//! `git rev-parse HEAD`). Nothing is read from disk at run time.

/// The published release version (the package version shared by every build of the line).
pub(crate) const RELEASE_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The full source commit recorded at build time, if one was available and well-formed.
pub(crate) fn build_commit() -> Option<&'static str> {
    valid_commit(option_env!("EMUWIZ_BUILD_COMMIT"))
}

/// The build label recorded at build time (for example `dev.10.8-r10`), if any.
pub(crate) fn build_label() -> Option<&'static str> {
    valid_label(option_env!("EMUWIZ_BUILD_LABEL"))
}

fn valid_commit(raw: Option<&str>) -> Option<&str> {
    archivefs_core::build_identity::valid_commit(raw)
}

fn valid_label(raw: Option<&str>) -> Option<&str> {
    archivefs_core::build_identity::valid_label(raw)
}

/// "EmuWiz dev.10.8-r10 (commit c37d91c2)": the one line the window title, `--version` and About share.
pub(crate) fn version_line() -> String {
    archivefs_core::build_identity::version_text("EmuWiz", build_label(), build_commit())
}

pub(crate) fn window_title() -> String {
    version_line()
}

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(8)]
}

/// "dev.10.4 · commit c37d91c2"; "development build · commit c37d91c2" without a label;
/// "development build (commit unknown)" when nothing was recorded.
pub(crate) fn build_summary_for(label: Option<&str>, commit: Option<&str>) -> String {
    let label = valid_label(label).unwrap_or("development build");
    match valid_commit(commit) {
        Some(c) => format!("{label} · commit {}", short(c)),
        None if valid_label(Some(label)).is_some() => format!("{label} · commit unknown"),
        None => format!("{label} (commit unknown)"),
    }
}

pub(crate) fn build_summary() -> String {
    build_summary_for(build_label(), build_commit())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = "c37d91c26cacd12ab0e919a9bb90662a9da4b715";

    #[test]
    fn a_label_and_commit_are_shown_together() {
        assert_eq!(
            build_summary_for(Some("dev.10.4"), Some(FULL)),
            "dev.10.4 · commit c37d91c2"
        );
        assert_eq!(
            build_summary_for(Some("v0.10.3-12-gc37d91c2"), Some(FULL)),
            "v0.10.3-12-gc37d91c2 · commit c37d91c2"
        );
    }

    #[test]
    fn no_label_falls_back_to_development_build() {
        for none in [
            None,
            Some(""),
            Some("  "),
            Some("c37d91c2"),
            Some("has space"),
            Some("semi;colon"),
        ] {
            assert_eq!(
                build_summary_for(none, Some(FULL)),
                "development build · commit c37d91c2",
                "{none:?}"
            );
        }
    }

    #[test]
    fn nothing_recorded_says_unknown_never_a_guess() {
        assert_eq!(
            build_summary_for(None, None),
            "development build (commit unknown)"
        );
        for bad in [
            Some(""),
            Some("not-a-commit"),
            Some("abc12"),
            Some("g37d91c2f"),
        ] {
            let text = build_summary_for(Some("dev.10.4"), bad);
            assert_eq!(text, "dev.10.4 · commit unknown", "{bad:?}");
        }
    }

    #[test]
    fn an_over_long_label_is_dropped() {
        let long = "x".repeat(49);
        assert!(valid_label(Some(&long)).is_none());
        assert!(valid_label(Some(&"x".repeat(48))).is_some());
    }

    #[test]
    fn the_shown_version_contains_the_build_commit() {
        let line = version_line();
        assert!(line.starts_with("EmuWiz "), "{line}");
        match build_commit() {
            Some(commit) => assert!(line.contains(&commit[..8.min(commit.len())]), "{line}"),
            None => assert!(line.contains("commit unknown"), "{line}"),
        }
        assert_eq!(window_title(), line);
    }

    #[test]
    fn release_version_stays_separate_from_the_build_summary() {
        let summary = build_summary();
        assert!(
            !summary.contains(RELEASE_VERSION)
                || build_label().is_some_and(|l| l.contains(RELEASE_VERSION))
        );
        assert_eq!(RELEASE_VERSION, env!("CARGO_PKG_VERSION"));
    }
}
