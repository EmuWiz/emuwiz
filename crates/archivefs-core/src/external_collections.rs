//! Archive collections that something other than EmuWiz keeps mounted:
//! Ratarmount mounts started by a systemd unit, a script or by hand.
//!
//! They are found in the kernel's mount table and only ever looked at.
//! EmuWiz does not start, stop, remount or unmount them, and nothing here
//! can: this module has no operation that changes a mount. Health is one
//! look at the mount's own folder through
//! [`crate::source_availability`], in a child stopped at a deadline, so a
//! collection whose storage has stopped answering is reported, not waited
//! for. Nothing inside a collection is listed or read.

use crate::save_library::storage::Storage;
use crate::source_availability::{Availability, ProbeResult, SourceProber};
use std::path::{Path, PathBuf};

/// One Ratarmount mount EmuWiz did not make.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalCollection {
    pub mount_point: PathBuf,
    /// Mounted read-only, as the kernel enforces it.
    pub read_only: bool,
}

/// Whether a mount-table entry is a Ratarmount mount: its own type, or what
/// its FUSE library mounts as.
fn is_ratarmount(kind: &str, source: &str) -> bool {
    kind == "fuse.ratarmount" || (kind == "fuse" && matches!(source, "FuseMount" | "ratarmount"))
}

/// The Ratarmount mounts in `table` (the text of `/proc/self/mountinfo`)
/// that are not EmuWiz's own: neither inside one of `own_roots` (its mount
/// folder) nor one of its private Play mounts. Sorted, each place once.
pub fn external_collections_in(table: &[u8], own_roots: &[&Path]) -> Vec<ExternalCollection> {
    let mut found: Vec<ExternalCollection> = table
        .split(|byte| *byte == b'\n')
        .filter_map(|line| {
            let mut fields = line.split(|byte| *byte == b' ');
            let point = crate::mountinfo_path_for_diagnostics(fields.nth(4)?)?;
            let options = std::str::from_utf8(fields.next()?).ok()?;
            let mut rest = fields.skip_while(|field| *field != b"-").skip(1);
            let kind = std::str::from_utf8(rest.next()?).ok()?;
            let source = std::str::from_utf8(rest.next().unwrap_or_default()).unwrap_or("");
            is_ratarmount(kind, source).then(|| ExternalCollection {
                mount_point: point,
                read_only: options.split(',').any(|option| option == "ro"),
            })
        })
        .filter(|collection| {
            let private = collection
                .mount_point
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(crate::archive_mount_stage::MOUNT_PREFIX));
            !private
                && !own_roots
                    .iter()
                    .any(|root| collection.mount_point.starts_with(root))
        })
        .collect();
    found.sort_by(|a, b| a.mount_point.cmp(&b.mount_point));
    found.dedup_by(|a, b| a.mount_point == b.mount_point);
    found
}

/// The same for the live mount table. An unreadable table lists nothing.
pub fn external_collections(own_roots: &[&Path]) -> Vec<ExternalCollection> {
    std::fs::read("/proc/self/mountinfo")
        .map(|table| external_collections_in(&table, own_roots))
        .unwrap_or_default()
}

/// Whether the collection's mount answers now: one look at its folder, in a
/// child stopped at the prober's deadline. Blocks no longer than that, so
/// call it off the GUI thread.
pub fn collection_health(collection: &ExternalCollection, prober: &SourceProber) -> ProbeResult {
    prober.probe_as(&collection.mount_point, Storage::Remote)
}

/// The health in a few plain words. It is the mount's own folder that
/// answered (Ratarmount answers that from its index), not any game in it.
pub fn health_label(result: &ProbeResult) -> &'static str {
    match result.availability {
        Availability::Available => "Answering",
        Availability::Slow => "Answering slowly",
        Availability::Unavailable | Availability::AgedOut | Availability::TimedOut => {
            "Not answering"
        }
        Availability::Offline => "Not mounted",
        Availability::Denied => "Access refused",
        Availability::Missing => "Not there",
        Availability::NotChecked => "Not checked",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::time::Duration;

    fn line(id: u32, point: &str, options: &str, kind: &str, source: &str) -> String {
        format!(
            "{id} 29 0:{id} / {point} {options},relatime shared:1 - {kind} {source} rw,user_id=1000\n"
        )
    }

    fn table() -> String {
        [
            line(30, "/", "rw", "ext4", "/dev/sda1"),
            line(
                40,
                "/mnt/games/psx/ratarmount",
                "ro,nosuid",
                "fuse",
                "FuseMount",
            ),
            line(
                41,
                "/mnt/games/sega\\04032x/ratarmount",
                "rw",
                "fuse",
                "FuseMount",
            ),
            line(42, "/mnt/games/gba", "ro", "fuse.ratarmount", "ratarmount"),
            // Other FUSE storage is not an archive collection.
            line(43, "/mnt/decypharr", "rw", "fuse.decypharr", "decypharr"),
            line(44, "/mnt/remote", "rw", "fuse.rclone", "remote:"),
            line(45, "/mnt/other", "rw", "fuse", "portal"),
            // EmuWiz's own: its mount folder and a private Play mount.
            line(46, "/home/u/EmuWizMounts/a", "ro", "fuse", "FuseMount"),
            line(
                47,
                "/tmp/emuwiz-play-mount-123-abc",
                "ro",
                "fuse",
                "FuseMount",
            ),
            // The same place listed twice (a stacked parent).
            line(48, "/mnt/games/gba", "ro", "fuse.ratarmount", "ratarmount"),
            "garbage\n".to_string(),
        ]
        .concat()
    }

    #[test]
    fn only_ratarmount_mounts_emuwiz_did_not_make_are_listed() {
        let found =
            external_collections_in(table().as_bytes(), &[Path::new("/home/u/EmuWizMounts")]);
        let places: Vec<(&str, bool)> = found
            .iter()
            .map(|c| (c.mount_point.to_str().unwrap(), c.read_only))
            .collect();
        assert_eq!(
            places,
            [
                ("/mnt/games/gba", true),
                ("/mnt/games/psx/ratarmount", true),
                ("/mnt/games/sega 32x/ratarmount", false),
            ]
        );
        // Without a mount folder of its own, only private Play mounts are EmuWiz's.
        assert_eq!(external_collections_in(table().as_bytes(), &[]).len(), 4);
        assert!(external_collections_in(b"", &[]).is_empty());
    }

    #[test]
    fn health_is_one_look_at_the_folder_and_a_silent_mount_is_reported_in_time() {
        let dir = tempfile::tempdir().unwrap();
        let collection = |point: &Path| ExternalCollection {
            mount_point: point.to_path_buf(),
            read_only: true,
        };
        let says = |script: &str| {
            let mut prober = SourceProber::new(
                "/bin/sh".into(),
                vec![OsString::from("-c"), script.into(), "sh".into()],
            )
            .with_own_ledger();
            prober.deadline = Duration::from_millis(400);
            prober
        };
        // The reader is given the mount's own folder and nothing inside it.
        let mut answering =
            says("[ \"$1\" = \"$EXPECT\" ] && printf 'EMUWIZ-SOURCE-PROBE folder\\n'");
        answering
            .environment
            .push(("EXPECT".into(), dir.path().into()));
        let result = collection_health(&collection(dir.path()), &answering);
        assert_eq!(health_label(&result), "Answering");
        assert_eq!(result.bytes_read, 0);

        let pipe = dir.path().join("pipe");
        assert!(
            std::process::Command::new("mkfifo")
                .arg(&pipe)
                .status()
                .unwrap()
                .success()
        );
        let mut silent = says("exec 3< \"$PIPE\"");
        silent.environment.push(("PIPE".into(), pipe.into()));
        let started = std::time::Instant::now();
        let result = collection_health(&collection(dir.path()), &silent);
        assert_eq!(health_label(&result), "Not answering");
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(result.reader_ended);
    }
}
