//! Single-save files from other PS2 save tools that EmuWiz does not import
//! yet: recognised by their published header and explained in plain words,
//! instead of a bare "not supported".
//!
//! Nothing here reads past the header and nothing is converted. The layouts
//! are the publicly documented ones; no real file of any of these has been
//! available to check them against, so every explanation says so.

/// A recognised, not-yet-importable save file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ForeignSave {
    /// For example `Action Replay MAX (.max)`.
    pub format: &'static str,
    /// The save's folder name when the header holds it (MAX does).
    pub folder: Option<String>,
    /// The game's disc code taken from that folder name, such as `SLES-50009`.
    pub serial: Option<String>,
}

const MAX_MAGIC: &[u8; 12] = b"Ps2PowerSave";
const CBS_MAGIC: &[u8; 4] = b"CFU\0";
const SHARKPORT_MAGIC: &[u8; 17] = b"\x0d\0\0\0SharkPortSave";

/// What `bytes` is, when it is one of these formats. `extension` (without the
/// dot, any case) only tells `.sps` from `.xps`, which share a header.
pub fn identify(bytes: &[u8], extension: Option<&str>) -> Option<ForeignSave> {
    let plain = |format| {
        Some(ForeignSave {
            format,
            folder: None,
            serial: None,
        })
    };
    if bytes.starts_with(MAX_MAGIC) {
        // Published layout: magic (12), CRC (4), then the 32-byte folder name.
        let folder = bytes
            .get(0x10..0x30)
            .map(|raw| {
                raw.iter()
                    .take_while(|b| **b != 0)
                    .copied()
                    .collect::<Vec<u8>>()
            })
            .filter(|name| !name.is_empty() && name.iter().all(|b| (0x20..0x7f).contains(b)))
            .map(|name| String::from_utf8_lossy(&name).into_owned());
        let serial = folder.as_deref().and_then(serial_of_folder);
        return Some(ForeignSave {
            format: "Action Replay MAX (.max)",
            folder,
            serial,
        });
    }
    if bytes.starts_with(CBS_MAGIC) {
        return plain("CodeBreaker (.cbs)");
    }
    if bytes.starts_with(SHARKPORT_MAGIC) {
        return plain(match extension.map(str::to_ascii_lowercase).as_deref() {
            Some("xps") => "Xploder (.xps)",
            Some("sps") => "SharkPort (.sps)",
            _ => "SharkPort or Xploder (.sps / .xps)",
        });
    }
    // The PS3 save container: a NUL, "VSP", and the console type at 0x3C
    // (1 PlayStation, 2 PlayStation 2). The PlayStation kind is imported
    // elsewhere, so only the PS2 kind is named here.
    if bytes.len() >= 0x40
        && bytes[..4] == [0, b'V', b'S', b'P']
        && bytes[0x3C..0x40] == 2u32.to_le_bytes()
    {
        return plain("PlayStation 2 save from a PS3 (.psv)");
    }
    None
}

/// `BESLES-50009GAME` → `SLES-50009`: two region letters then the disc code
/// (`[A-Z]{4}-[0-9]{5}`).
fn serial_of_folder(folder: &str) -> Option<String> {
    let code = folder.get(2..12)?;
    let (letters, number) = code.split_at(4);
    let ok = letters.bytes().all(|b| b.is_ascii_uppercase())
        && number.starts_with('-')
        && number[1..].bytes().all(|b| b.is_ascii_digit());
    ok.then(|| code.to_string())
}

/// The words shown instead of a bare refusal.
pub fn explain(found: &ForeignSave) -> String {
    let game = match (&found.serial, &found.folder) {
        (Some(serial), Some(folder)) => {
            format!(" It is a save for the PlayStation 2 game {serial} (folder {folder}).")
        }
        (None, Some(folder)) => format!(" Its folder is named {folder}."),
        _ => String::new(),
    };
    format!(
        "This file is in the {} save format.{game} EmuWiz recognises it from its published \
         layout, which has not been checked against a real file yet, and cannot add it to a \
         card yet. Use a .psu save, or convert this one with your save tool first. Nothing was \
         changed.",
        found.format,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn max_file(folder: &str) -> Vec<u8> {
        let mut bytes = b"Ps2PowerSave".to_vec();
        bytes.extend_from_slice(&[0; 4]);
        let mut name = folder.as_bytes().to_vec();
        name.resize(32, 0);
        bytes.extend_from_slice(&name);
        bytes.extend_from_slice(&[0; 64]);
        bytes
    }

    #[test]
    fn a_max_header_names_its_folder_and_game() {
        let found = identify(&max_file("BESLES-50009GAME"), Some("max")).unwrap();
        assert_eq!(found.format, "Action Replay MAX (.max)");
        assert_eq!(found.folder.as_deref(), Some("BESLES-50009GAME"));
        assert_eq!(found.serial.as_deref(), Some("SLES-50009"));
        let words = explain(&found);
        assert!(words.contains("SLES-50009") && words.contains("not been checked"));
        assert!(words.contains("Nothing was changed"));
    }

    #[test]
    fn a_max_file_with_an_unreadable_folder_is_still_named_but_not_guessed() {
        let mut bytes = max_file("");
        bytes[0x10] = 0xff;
        let found = identify(&bytes, None).unwrap();
        assert_eq!((found.folder, found.serial), (None, None));
        // Too short to hold a folder name at all.
        let short = identify(b"Ps2PowerSave and then compressed data", None).unwrap();
        assert_eq!(short.format, "Action Replay MAX (.max)");
    }

    #[test]
    fn the_other_formats_are_told_by_their_headers() {
        assert_eq!(
            identify(b"CFU\0rest", None).unwrap().format,
            "CodeBreaker (.cbs)"
        );
        let mut shark = b"\x0d\0\0\0SharkPortSave".to_vec();
        shark.extend_from_slice(&[0; 8]);
        assert_eq!(
            identify(&shark, Some("XPS")).unwrap().format,
            "Xploder (.xps)"
        );
        assert_eq!(
            identify(&shark, Some("sps")).unwrap().format,
            "SharkPort (.sps)"
        );
        assert_eq!(
            identify(&shark, None).unwrap().format,
            "SharkPort or Xploder (.sps / .xps)"
        );
        let mut psv = vec![0u8; 0x80];
        psv[1..4].copy_from_slice(b"VSP");
        psv[0x3C..0x40].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(
            identify(&psv, Some("psv")).unwrap().format,
            "PlayStation 2 save from a PS3 (.psv)"
        );
    }

    #[test]
    fn a_playstation_psv_and_ordinary_files_are_left_alone() {
        let mut psv = vec![0u8; 0x80];
        psv[1..4].copy_from_slice(b"VSP");
        psv[0x3C..0x40].copy_from_slice(&1u32.to_le_bytes());
        assert_eq!(identify(&psv, Some("psv")), None);
        assert_eq!(identify(b"", None), None);
        assert_eq!(identify(b"just some text", Some("txt")), None);
        assert_eq!(identify(&[0u8; 0x200], None), None);
    }
}
