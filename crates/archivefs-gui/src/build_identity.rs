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

#[cfg(test)]
mod tests {
    use super::*;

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
    fn release_version_stays_separate_from_the_build_line() {
        assert_eq!(RELEASE_VERSION, env!("CARGO_PKG_VERSION"));
    }
}
