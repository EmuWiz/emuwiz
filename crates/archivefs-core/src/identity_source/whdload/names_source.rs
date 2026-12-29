//! The one file behind the WHDLoad names: where it comes from, how it is kept.
//!
//! The file is the Amiberry project's WHDLoad game database. It is fetched
//! only when the person presses "Get WHDLoad names" (or "Update"), through the
//! shared managed-source store: a conditional request (an unchanged file is not
//! downloaded again), a size ceiling, the JSON read and counted BEFORE it
//! replaces the old copy (the old copy stays when the new one is refused) and a
//! history to go back to. Nothing runs by itself on a schedule.
//!
//! The data's own licence is not stated by its project, so EmuWiz keeps a local
//! copy for the owner's use and never ships or exports it.

use std::path::Path;

use super::names::WhdloadNameIndex;
use crate::Result;
use crate::identity_source::managed_snapshot::{
    ManagedSourceDescriptor, ManagedSourceKind, ManagedSourceReference, ManagedSourceSnapshot,
    ManagedSourceStore, ManagedSourceTransport, ManagedSourceTrust, UpdateCheck, ValidationReport,
};

/// The project's own place for the file (served by its GitHub Pages site).
pub const SOURCE_URL: &str = "https://db.amiberry.com/whdload_db.json";
/// Where its project lives.
pub const PROJECT_URL: &str = "https://github.com/BlitterStudio/amiberry-game-db";
const PROVIDER_ID: &str = "whdload_names";
/// The real list names about eleven thousand installs; a file with a handful is
/// not it and never replaces a good copy.
pub const MIN_INSTALLS: usize = 1_000;
const MAX_BYTES: u64 = 32 * 1024 * 1024;

/// What the licence situation is, in the words shown beside the button.
pub const LICENCE_LINE: &str = "The project does not state a licence for this data, so EmuWiz keeps a local copy for your own use and never ships or exports it.";

pub fn descriptor() -> ManagedSourceDescriptor {
    ManagedSourceDescriptor {
        provider_id: PROVIDER_ID.into(),
        display_name: "WHDLoad names (Amiberry WHDLoad game database)".into(),
        source_kind: ManagedSourceKind::Remote,
        source: ManagedSourceReference::RemoteUrl(SOURCE_URL.into()),
        expected_media_type: "application/json".into(),
        maximum_size_bytes: MAX_BYTES,
        attribution_url: Some(PROJECT_URL.into()),
        parser_schema_version: "amiberry-whdload-db-2".into(),
        trust: ManagedSourceTrust::Community,
    }
}

/// The store under the data folder's `whdload` folder.
pub fn store_in(data_root: &Path) -> Result<ManagedSourceStore> {
    ManagedSourceStore::new(data_root.join("whdload").join("store"), descriptor())
}

/// How many installs the file lists, or why it is not the list.
pub fn validate(bytes: &[u8], minimum: usize) -> ValidationReport {
    match WhdloadNameIndex::from_json(bytes) {
        Err(why) => ValidationReport {
            valid: false,
            summary: why,
            record_count: None,
            warnings: Vec::new(),
        },
        Ok(index) if index.len() < minimum => ValidationReport {
            valid: false,
            summary: format!(
                "the file names only {} WHDLoad installs, so it is not the list",
                index.len()
            ),
            record_count: Some(index.len() as u64),
            warnings: Vec::new(),
        },
        Ok(index) => ValidationReport {
            valid: true,
            summary: format!("{} WHDLoad installs named", index.len()),
            record_count: Some(index.len() as u64),
            warnings: Vec::new(),
        },
    }
}

/// What a press of the button came to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UpdateOutcome {
    /// The project's file is the one already kept; nothing was downloaded.
    Unchanged(ManagedSourceSnapshot),
    /// A new file was read, counted and kept.
    Updated(ManagedSourceSnapshot),
}

/// Checks the project's file and, when it differs, fetches, validates and
/// activates it. Any failure leaves the copy already kept as it was.
pub fn update(
    store: &ManagedSourceStore,
    transport: &dyn ManagedSourceTransport,
    minimum: usize,
) -> Result<UpdateOutcome> {
    let active = store.active_snapshot()?;
    if let (Some(active), UpdateCheck::Unchanged { .. }) =
        (&active, store.check_for_update(false, transport)?)
    {
        return Ok(UpdateOutcome::Unchanged(active.clone()));
    }
    let staged = store.fetch_candidate(transport)?;
    let bytes = match std::fs::read(&staged.path) {
        Ok(bytes) => bytes,
        Err(error) => {
            store.discard_staged(staged);
            return Err(crate::ArchiveFsError::io(std::path::PathBuf::new(), error));
        }
    };
    let candidate = store.validate_candidate(staged, validate(&bytes, minimum))?;
    let expected = active.as_ref().map(|s| s.sha256.as_str());
    let done = store.activate_snapshot(&candidate, expected)?;
    Ok(UpdateOutcome::Updated(done.active))
}

/// The index of the copy now kept, or `None` when none was fetched yet (or the
/// kept copy no longer reads).
pub fn load_index(store: &ManagedSourceStore) -> Option<WhdloadNameIndex> {
    let bytes = store.active_snapshot_bytes().ok()??;
    WhdloadNameIndex::from_json(&bytes).ok()
}

/// "11,041 installs named · fetched 29 Dec 2026 · 1.9 MB" for the panel.
pub fn kept_line(snapshot: &ManagedSourceSnapshot) -> String {
    let installs = snapshot
        .record_count
        .map_or_else(String::new, |n| format!("{n} installs named · "));
    format!(
        "{installs}fetched {} · {}",
        date_of(snapshot.retrieved_at_unix_seconds),
        size_of(snapshot.size_bytes)
    )
}

fn size_of(bytes: u64) -> String {
    if bytes >= 1_048_576 {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// A civil date (UTC) from Unix seconds, without a date library.
fn date_of(seconds: u64) -> String {
    let days = (seconds / 86_400) as i64;
    // Howard Hinnant's days-to-civil conversion.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    format!("{d} {} {year}", MONTHS[(m - 1) as usize])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity_source::managed_snapshot::SourceResponseMetadata;
    use std::io::Write;
    use std::sync::Mutex;

    fn list(n: usize) -> Vec<u8> {
        let games: Vec<String> = (0..n)
            .map(|i| {
                format!(
                    r#"{{"filename":"Game{i}_v1.0","name":"Game {i}","slave_default":"G{i}.slave"}}"#
                )
            })
            .collect();
        format!(r#"{{"games":[{}]}}"#, games.join(",")).into_bytes()
    }

    /// A pretend project site: a body, an ETag, and a count of body downloads.
    struct Site {
        body: Mutex<Vec<u8>>,
        etag: Mutex<String>,
        downloads: Mutex<usize>,
    }

    impl Site {
        fn new(body: Vec<u8>, etag: &str) -> Self {
            Self {
                body: Mutex::new(body),
                etag: Mutex::new(etag.into()),
                downloads: Mutex::new(0),
            }
        }
        fn meta(&self, status: u16, len: usize) -> SourceResponseMetadata {
            SourceResponseMetadata {
                status,
                etag: Some(self.etag.lock().unwrap().clone()),
                content_length: Some(len as u64),
                content_type: Some("application/json".into()),
                ..Default::default()
            }
        }
    }

    impl ManagedSourceTransport for Site {
        fn metadata(
            &self,
            _url: &str,
            headers: &[(String, String)],
        ) -> std::result::Result<SourceResponseMetadata, String> {
            let etag = self.etag.lock().unwrap().clone();
            let asked = headers
                .iter()
                .any(|(name, value)| name == "If-None-Match" && *value == etag);
            let len = self.body.lock().unwrap().len();
            Ok(self.meta(if asked { 304 } else { 200 }, len))
        }
        fn fetch(
            &self,
            _url: &str,
            _headers: &[(String, String)],
            maximum_size: u64,
            destination: &mut dyn Write,
        ) -> std::result::Result<SourceResponseMetadata, String> {
            *self.downloads.lock().unwrap() += 1;
            let body = self.body.lock().unwrap().clone();
            if body.len() as u64 > maximum_size {
                return Err("too large".into());
            }
            destination.write_all(&body).map_err(|e| e.to_string())?;
            Ok(self.meta(200, body.len()))
        }
    }

    fn store() -> (tempfile::TempDir, ManagedSourceStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = store_in(dir.path()).unwrap();
        (dir, store)
    }

    #[test]
    fn the_first_press_keeps_the_list_and_the_second_downloads_nothing() {
        let (_dir, store) = store();
        let site = Site::new(list(30), "\"v1\"");
        let first = update(&store, &site, 20).unwrap();
        let UpdateOutcome::Updated(kept) = first else {
            panic!("first press must keep a copy");
        };
        assert_eq!(kept.record_count, Some(30));
        assert_eq!(load_index(&store).unwrap().len(), 30);
        assert_eq!(*site.downloads.lock().unwrap(), 1);
        let second = update(&store, &site, 20).unwrap();
        assert!(matches!(second, UpdateOutcome::Unchanged(_)));
        assert_eq!(
            *site.downloads.lock().unwrap(),
            1,
            "an unchanged file is not fetched again"
        );
    }

    #[test]
    fn a_changed_file_replaces_the_copy_and_a_bad_one_never_does() {
        let (_dir, store) = store();
        let site = Site::new(list(30), "\"v1\"");
        update(&store, &site, 20).unwrap();
        *site.body.lock().unwrap() = list(40);
        *site.etag.lock().unwrap() = "\"v2\"".into();
        assert!(matches!(
            update(&store, &site, 20).unwrap(),
            UpdateOutcome::Updated(_)
        ));
        assert_eq!(load_index(&store).unwrap().len(), 40);
        // Garbage, then a file that is far too small to be the list.
        for (body, etag) in [
            (b"<html>moved</html>".to_vec(), "\"v3\""),
            (list(3), "\"v4\""),
        ] {
            *site.body.lock().unwrap() = body;
            *site.etag.lock().unwrap() = etag.into();
            assert!(update(&store, &site, 20).is_err());
            assert_eq!(load_index(&store).unwrap().len(), 40, "the kept copy stays");
        }
    }

    #[test]
    fn a_file_above_the_size_ceiling_is_refused() {
        let (_dir, store) = store();
        let big = vec![b' '; (MAX_BYTES + 1) as usize];
        let site = Site::new(big, "\"big\"");
        assert!(update(&store, &site, 1).is_err());
        assert!(load_index(&store).is_none());
    }

    #[test]
    fn the_panel_line_gives_the_date_the_size_and_the_count() {
        let (_dir, store) = store();
        let site = Site::new(list(30), "\"v1\"");
        let UpdateOutcome::Updated(kept) = update(&store, &site, 20).unwrap() else {
            panic!("kept");
        };
        let line = kept_line(&kept);
        assert!(line.starts_with("30 installs named · fetched "), "{line}");
        assert!(line.ends_with(" KB"), "{line}");
        assert_eq!(date_of(0), "1 Jan 1970");
        assert_eq!(date_of(1_798_502_400), "29 Dec 2026");
    }

    #[test]
    fn the_source_is_the_projects_own_https_host_and_the_licence_line_is_honest() {
        assert!(SOURCE_URL.starts_with("https://db.amiberry.com/"));
        descriptor().validate().unwrap();
        assert!(LICENCE_LINE.contains("does not state a licence"));
        assert!(LICENCE_LINE.contains("never ships or exports"));
    }
}
