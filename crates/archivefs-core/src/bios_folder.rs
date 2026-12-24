//! The folder with the player's own BIOS and firmware files.
//!
//! One small file (`bios_folder.json`) in the EmuWiz config folder, written
//! only when the player picks or clears the folder on the Firmware page. It is
//! not a field of the general preferences file: an older EmuWiz rewrites that
//! file whole and would drop a field it does not know. The folder is only ever
//! read, and it is remembered while its drive is not connected.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "bios_folder.json";
/// It holds one path; a longer file is not EmuWiz's.
const MAX_BYTES: u64 = 64 * 1024;

#[derive(Serialize, Deserialize)]
struct Saved {
    folder: Option<PathBuf>,
}

/// `None` when nothing was picked yet; an error when the file is there and
/// cannot be read.
pub fn load_at(file: &Path) -> Result<Option<PathBuf>, String> {
    let text = match read_small(file) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "EmuWiz could not read which BIOS folder you picked ({error}). Pick it again on \
                 the Firmware page."
            ));
        }
    };
    serde_json::from_str::<Saved>(&text)
        .map(|saved| saved.folder.filter(|folder| folder.is_absolute()))
        .map_err(|_| {
            "EmuWiz could not read which BIOS folder you picked. Pick it again on the Firmware \
             page."
                .into()
        })
}

/// The text of an ordinary, small file; anything else is refused unread.
fn read_small(file: &Path) -> std::io::Result<String> {
    use std::io::{Error, Read};
    // Not opened when it is something other than a file, which could block.
    if !std::fs::metadata(file)?.is_file() {
        return Err(Error::other("it is not an ordinary file"));
    }
    let mut text = String::new();
    std::fs::File::open(file)?
        .take(MAX_BYTES + 1)
        .read_to_string(&mut text)?;
    if text.len() as u64 > MAX_BYTES {
        return Err(Error::other("it is too large"));
    }
    Ok(text)
}

/// Replaces the file whole, flushed first, so a crash leaves the old one or
/// the new one. A file that cannot be read is copied aside before that.
pub fn save_at(file: &Path, folder: Option<&Path>) -> Result<(), String> {
    use std::io::Write;
    let failed =
        |error: std::io::Error| format!("EmuWiz could not remember this BIOS folder: {error}.");
    // Something other than a file could block, and no copy of it can be kept.
    if std::fs::metadata(file).is_ok_and(|facts| !facts.is_file()) {
        return Err(failed(std::io::Error::other(format!(
            "{} is not an ordinary file",
            file.display()
        ))));
    }
    if load_at(file).is_err()
        && crate::emulator_install_choice::keep_unreadable_copy(file).is_none()
    {
        return Err(
            "EmuWiz could not keep a copy of its old BIOS folder file, so it did not save over it."
                .into(),
        );
    }
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent).map_err(failed)?;
    }
    let text = serde_json::to_string_pretty(&Saved {
        folder: folder.map(Path::to_path_buf),
    })
    .map_err(|error| failed(std::io::Error::other(error)))?;
    let temporary = file.with_extension("json.part");
    let mut part = std::fs::File::create(&temporary).map_err(failed)?;
    part.write_all(text.as_bytes()).map_err(failed)?;
    part.sync_all().map_err(failed)?;
    drop(part);
    std::fs::rename(&temporary, file).map_err(failed)
}

/// The folder the player picked, whether or not it is there now.
pub fn remembered() -> Result<Option<PathBuf>, String> {
    #[cfg(any(test, feature = "test-support"))]
    {
        Ok(TEST_FOLDER.with(|folder| folder.borrow().clone()))
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        load_at(&crate::app_dirs::config_path(FILE_NAME).map_err(|error| error.to_string())?)
    }
}

/// Remembers the folder the player picked, or forgets it.
pub fn remember(folder: Option<&Path>) -> Result<(), String> {
    #[cfg(any(test, feature = "test-support"))]
    {
        TEST_FOLDER.with(|held| *held.borrow_mut() = folder.map(Path::to_path_buf));
        let _ = FILE_NAME;
        Ok(())
    }
    #[cfg(not(any(test, feature = "test-support")))]
    {
        save_at(
            &crate::app_dirs::config_path(FILE_NAME).map_err(|error| error.to_string())?,
            folder,
        )
    }
}

// Tests never read or write the player's own choice.
#[cfg(any(test, feature = "test-support"))]
thread_local! {
    static TEST_FOLDER: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_folder_is_remembered_even_while_its_drive_is_not_connected() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join("emuwiz").join(FILE_NAME);
        assert_eq!(load_at(&file), Ok(None));
        let gone = root.path().join("a drive (gone)").join("[BIOS]");
        save_at(&file, Some(&gone)).unwrap();
        assert_eq!(load_at(&file), Ok(Some(gone)));
        save_at(&file, None).unwrap();
        assert_eq!(load_at(&file), Ok(None));
    }

    #[test]
    fn only_a_small_ordinary_file_is_read() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join(FILE_NAME);
        std::fs::create_dir(&file).unwrap();
        assert!(load_at(&file).unwrap_err().contains("ordinary file"));
        assert!(save_at(&file, Some(root.path())).is_err());
        std::fs::remove_dir(&file).unwrap();
        std::fs::write(&file, vec![b' '; MAX_BYTES as usize + 1]).unwrap();
        assert!(load_at(&file).unwrap_err().contains("too large"));
    }

    #[test]
    fn a_damaged_file_is_said_and_kept_aside_before_a_new_pick() {
        let root = tempfile::tempdir().unwrap();
        let file = root.path().join(FILE_NAME);
        std::fs::write(&file, b"{ not json").unwrap();
        assert!(load_at(&file).unwrap_err().contains("Pick it again"));
        save_at(&file, Some(root.path())).unwrap();
        assert_eq!(load_at(&file), Ok(Some(root.path().to_path_buf())));
        let kept = std::fs::read_dir(root.path())
            .unwrap()
            .filter_map(Result::ok)
            .any(|entry| {
                entry.file_name().to_string_lossy().contains("unreadable")
                    && std::fs::read(entry.path()).unwrap() == b"{ not json"
            });
        assert!(kept);
    }
}
