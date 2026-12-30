//! How a build names itself: one wording for the window title, About and `--version`.
//! The label and commit are recorded by each program's build script (see `build/identity.rs`).

fn is_hex(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Only a hexadecimal commit id of 7 to 64 characters counts; anything else is unknown.
pub fn valid_commit(raw: Option<&str>) -> Option<&str> {
    let c = raw?.trim();
    ((7..=64).contains(&c.len()) && is_hex(c)).then_some(c)
}

/// A short plain label such as `dev.10.8-r10`. A bare commit id is not a label, and anything with
/// spaces or odd characters is dropped.
pub fn valid_label(raw: Option<&str>) -> Option<&str> {
    let l = raw?.trim();
    let plain = !l.is_empty()
        && l.len() <= 48
        && l.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'));
    (plain && !is_hex(l)).then_some(l)
}

/// "EmuWiz dev.10.8-r10 (commit c37d91c2)"; "EmuWiz development build (commit c37d91c2)" without a
/// label; "EmuWiz development build (commit unknown)" when nothing was recorded.
pub fn version_text(product: &str, label: Option<&str>, commit: Option<&str>) -> String {
    let label = valid_label(label).unwrap_or("development build");
    let commit = valid_commit(commit).map_or("unknown", |c| &c[..c.len().min(8)]);
    format!("{product} {label} (commit {commit})")
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = "c37d91c26cacd12ab0e919a9bb90662a9da4b715";

    #[test]
    fn the_revision_and_commit_are_shown() {
        assert_eq!(
            version_text("EmuWiz", Some("dev.10.8-r10"), Some(FULL)),
            "EmuWiz dev.10.8-r10 (commit c37d91c2)"
        );
    }

    #[test]
    fn without_a_label_it_says_development_build_never_a_stale_name() {
        for none in [None, Some(""), Some("c37d91c2"), Some("has space")] {
            assert_eq!(
                version_text("emuwiz-cli", none, Some(FULL)),
                "emuwiz-cli development build (commit c37d91c2)"
            );
        }
        assert_eq!(
            version_text("EmuWiz", None, None),
            "EmuWiz development build (commit unknown)"
        );
    }
}
