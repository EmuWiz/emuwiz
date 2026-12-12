//! A disc set's playlist or cue sheet text, rewritten with the set's new file
//! names inside the same journalled transaction as the renames.
//!
//! The sheet's entry in the journal carries [`SHEET_REWRITE_KEY`]: the
//! ORIGINAL bytes (hex) with their SHA-256 and the SHA-256 of the rewritten
//! text, recorded before anything moves. The rewrite is atomic (a temporary
//! file in the same folder, then a rename over the sheet) and only happens
//! when the sheet is still byte-identical to what the preview read. Undo puts
//! the original bytes back before the sheet's file name goes back, and
//! refuses when the sheet was changed by someone else since.

use std::path::Path;

use sha2::{Digest, Sha256};

/// Journal marker on a sheet's entry (value: [`marker`]).
pub const SHEET_REWRITE_KEY: &str = "emuwiz_sheet_rewrite_v1";

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|index| u8::from_str_radix(text.get(index..index + 2)?, 16).ok())
        .collect()
}

/// What the journal records for one rewritten sheet.
pub fn marker(original: &[u8], rewritten: &[u8]) -> serde_json::Value {
    serde_json::json!({
        "original_hex": to_hex(original),
        "original_sha256": sha256_hex(original),
        "rewritten_hex": to_hex(rewritten),
        "rewritten_sha256": sha256_hex(rewritten),
    })
}

/// SHA-256 of a sheet's bytes (what the preview recorded).
pub fn digest(bytes: &[u8]) -> String {
    sha256_hex(bytes)
}

/// The temporary file a sheet is written through (same folder, so the final
/// rename is atomic).
pub(crate) fn temporary_for(path: &Path) -> std::path::PathBuf {
    let name = sha256_hex(path.as_os_str().as_encoded_bytes());
    path.parent().unwrap_or(Path::new(".")).join(format!(
        ".emuwiz-sheet-{}.tmp",
        name.get(..16).unwrap_or("x")
    ))
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    path.parent().ok_or("the sheet has no folder")?;
    let temporary = temporary_for(path);
    // Only a temporary THIS call created is ever removed: when create_new
    // fails, the file in the way belongs to someone else.
    let mut created = false;
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        created = true;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if let Err(error) = result {
        if created {
            let _ = std::fs::remove_file(&temporary);
        }
        return Err(format!("could not rewrite {}: {error}", path.display()));
    }
    Ok(())
}

fn read_plain_file(path: &Path) -> Result<Vec<u8>, String> {
    let metadata = std::fs::symlink_metadata(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    if !metadata.is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    std::fs::read(path).map_err(|error| format!("could not read {}: {error}", path.display()))
}

/// Writes `rewritten` over the sheet at `path`, only if it is still exactly
/// the bytes the journal recorded.
pub fn write_rewritten(
    path: &Path,
    recorded: &serde_json::Value,
    rewritten: &[u8],
) -> Result<(), String> {
    let current = read_plain_file(path)?;
    let original = recorded.get("original_sha256").and_then(|v| v.as_str());
    if original != Some(sha256_hex(&current).as_str()) {
        return Err(format!(
            "{} changed since the preview, so its text was not rewritten",
            path.display()
        ));
    }
    if recorded.get("rewritten_sha256").and_then(|v| v.as_str())
        != Some(sha256_hex(rewritten).as_str())
    {
        return Err("the rewritten sheet is not the one that was approved".into());
    }
    write_atomically(path, rewritten)
}

/// Whether the sheet at `path` still holds the recorded ORIGINAL text although
/// the rename that should have rewritten it is recorded as applied (a crash
/// between the renames and the rewrite left it so).
pub fn rewrite_pending(path: &Path, recorded: &serde_json::Value) -> bool {
    let original = recorded.get("original_sha256").and_then(|v| v.as_str());
    let rewritten = recorded.get("rewritten_sha256").and_then(|v| v.as_str());
    if original.is_none() || original == rewritten {
        return false;
    }
    read_plain_file(path).is_ok_and(|bytes| Some(sha256_hex(&bytes).as_str()) == original)
}

/// Forward recovery: a sheet still holding the recorded original text is
/// rewritten; one already holding the rewritten text is done; anything else
/// refuses (someone changed it).
pub fn finish_rewrite(path: &Path, recorded: &serde_json::Value) -> Result<(), String> {
    let current = read_plain_file(path)?;
    let now = sha256_hex(&current);
    if recorded.get("rewritten_sha256").and_then(|v| v.as_str()) == Some(now.as_str()) {
        return Ok(());
    }
    let rewritten = recorded
        .get("rewritten_hex")
        .and_then(|v| v.as_str())
        .and_then(from_hex)
        .ok_or("the journal has no copy of the rewritten sheet")?;
    write_rewritten(path, recorded, &rewritten)
}

/// Undo: puts the original sheet bytes back. A sheet already holding them is
/// fine; one holding anything else (changed by someone since) refuses.
pub fn restore_original(path: &Path, recorded: &serde_json::Value) -> Result<(), String> {
    let current = read_plain_file(path)?;
    let now = sha256_hex(&current);
    let original_hash = recorded.get("original_sha256").and_then(|v| v.as_str());
    if original_hash == Some(now.as_str()) {
        return Ok(());
    }
    if recorded.get("rewritten_sha256").and_then(|v| v.as_str()) != Some(now.as_str()) {
        return Err(format!(
            "{} was changed after the rename, so its text was not put back",
            path.display()
        ));
    }
    let original = recorded
        .get("original_hex")
        .and_then(|v| v.as_str())
        .and_then(from_hex)
        .ok_or("the journal has no readable copy of the original sheet")?;
    if Some(sha256_hex(&original).as_str()) != original_hash {
        return Err("the journal's copy of the original sheet does not match its hash".into());
    }
    write_atomically(path, &original)
}

/// Whether the sheet at `path` holds the original or the rewritten bytes the
/// journal recorded (a rewrite replaces the file, so its inode cannot say
/// where the sheet is; its content, within the 1 MiB sheet limit, does).
pub fn is_here(path: &Path, recorded: &serde_json::Value) -> bool {
    let Ok(bytes) = read_plain_file(path) else {
        return false;
    };
    let now = sha256_hex(&bytes);
    ["original_sha256", "rewritten_sha256"]
        .iter()
        .any(|key| recorded.get(*key).and_then(|v| v.as_str()) == Some(now.as_str()))
}

/// Whether `current` (a file just put back at the sheet's original path) is
/// the original sheet: same bytes as the journal recorded. Its inode and
/// time are new (the rewrite replaced the file), so this stands in for the
/// identity comparison, and only for an entry carrying the sheet marker.
pub fn is_original(recorded: &serde_json::Value, current: &super::model::ObjectIdentity) -> bool {
    let Some(expected) = recorded
        .get("original_sha256")
        .and_then(|value| value.as_str())
        .and_then(from_hex)
    else {
        return false;
    };
    current.kind == super::model::ObjectKind::RegularFile
        && current
            .freshness
            .as_ref()
            .is_some_and(|freshness| freshness.sha256.as_slice() == expected.as_slice())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn restore_puts_the_original_back_only_when_the_sheet_is_what_the_rewrite_made() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.m3u");
        let original = b"Old.cue\n";
        let rewritten = b"New.cue\n";
        let recorded = marker(original, rewritten);
        std::fs::write(&path, original).unwrap();
        // Not rewritten yet (an interrupted apply): nothing to put back.
        restore_original(&path, &recorded).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), original);
        // Rewritten: put back byte for byte.
        write_rewritten(&path, &recorded, rewritten).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), rewritten);
        restore_original(&path, &recorded).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), original);
        // Changed by someone else since: refused, never overwritten.
        std::fs::write(&path, b"someone's edit\n").unwrap();
        assert!(restore_original(&path, &recorded).is_err());
        assert!(write_rewritten(&path, &recorded, rewritten).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"someone's edit\n");
    }

    #[test]
    fn a_temporary_that_someone_else_made_is_never_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.m3u");
        std::fs::write(&path, b"Old.cue\n").unwrap();
        // Someone else's file sits where this call's temporary would go.
        let theirs = temporary_for(&path);
        std::fs::write(&theirs, b"not ours").unwrap();
        assert!(write_atomically(&path, b"New.cue\n").is_err());
        assert_eq!(std::fs::read(&theirs).unwrap(), b"not ours");
        assert_eq!(std::fs::read(&path).unwrap(), b"Old.cue\n");
    }
}
