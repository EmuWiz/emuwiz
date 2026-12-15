//! What a text-mode copy leaves behind, and the choices it leaves open.
//!
//! Such a copy writes every line ending (`0A`, `0D` or `0D 0A`) as `0D 0A`.
//! In a file that is not text those bytes were ordinary data, so each pair
//! found afterwards stands for one of three originals.

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;

/// Most bytes read of one file for the check.
pub(super) const HEAD_BYTES: u64 = 256 * 1024;
/// Most files looked at in one game folder, and most entries listed.
const MAX_FILES: usize = 256;
const MAX_ENTRIES: usize = 4_096;
/// Fewer line endings than this say nothing either way.
const ENOUGH: usize = 3;

/// What one file's bytes say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// Every line ending is `0D 0A`, in a file that is not text.
    Damaged,
    /// A line ending such a copy would have changed is still there.
    Healthy,
    /// Too few line endings to judge.
    CannotTell,
    /// Text, where `0D 0A` is normal.
    Text,
}

fn is_text(bytes: &[u8]) -> bool {
    let control = bytes
        .iter()
        .filter(|byte| **byte < 32 && !matches!(**byte, 9 | 10 | 12 | 13 | 26 | 27))
        .count();
    control * 200 < bytes.len().max(1)
}

/// Judges the first bytes of a file.
pub fn judge(bytes: &[u8]) -> Verdict {
    // A pair cut in half at the end of what was read is not a lone `0D`.
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    if is_text(bytes) {
        return Verdict::Text;
    }
    match symbols(bytes) {
        None => Verdict::Healthy,
        Some(found) if pairs(&found) >= ENOUGH => Verdict::Damaged,
        Some(_) => Verdict::CannotTell,
    }
}

/// A byte, or `None` for a `0D 0A` whose original is open.
pub(super) type Symbol = Option<u8>;

/// `None` when a lone `0A` or `0D` shows the file was not copied as text.
pub(super) fn symbols(bytes: &[u8]) -> Option<Vec<Symbol>> {
    let mut found = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while let Some(byte) = bytes.get(at) {
        match byte {
            b'\r' if bytes.get(at + 1) == Some(&b'\n') => {
                found.push(None);
                at += 2;
            }
            b'\r' | b'\n' => return None,
            other => {
                found.push(Some(*other));
                at += 1;
            }
        }
    }
    Some(found)
}

pub(super) fn pairs(symbols: &[Symbol]) -> usize {
    symbols.iter().filter(|symbol| symbol.is_none()).count()
}

/// The copy's effect on a healthy file.
pub(super) fn copied_as_text(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + bytes.len() / 64);
    let mut at = 0;
    while let Some(byte) = bytes.get(at) {
        at += 1;
        match byte {
            b'\r' | b'\n' => {
                if *byte == b'\r' && bytes.get(at) == Some(&b'\n') {
                    at += 1;
                }
                out.extend_from_slice(b"\r\n");
            }
            other => out.push(*other),
        }
    }
    out
}

/// What a game folder's files say. Names as they are on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderCheck {
    pub damaged: Vec<String>,
    pub cannot_tell: Vec<String>,
}

/// Files such a copy treats as text: no extension, or a text one.
fn treated_as_text(name: &str) -> bool {
    match name.rsplit_once('.') {
        None => true,
        Some((_, extension)) => extension.eq_ignore_ascii_case("txt"),
    }
}

/// Reads at most [`HEAD_BYTES`] of each file directly in `folder` that a
/// text-mode copy would have changed. Links are not followed.
pub fn check_folder(folder: &Path) -> std::io::Result<FolderCheck> {
    let mut names = BTreeMap::new();
    for entry in std::fs::read_dir(folder)?.take(MAX_ENTRIES) {
        let entry = entry?;
        if entry.file_type()?.is_file()
            && let Some(name) = entry.file_name().to_str()
            && treated_as_text(name)
        {
            names.insert(name.to_owned(), entry.path());
        }
    }
    let mut check = FolderCheck::default();
    for (name, path) in names.into_iter().take(MAX_FILES) {
        let mut head = Vec::new();
        std::fs::File::open(path)?
            .take(HEAD_BYTES)
            .read_to_end(&mut head)?;
        match judge(&head) {
            Verdict::Damaged => check.damaged.push(name),
            Verdict::CannotTell => check.cannot_tell.push(name),
            Verdict::Healthy | Verdict::Text => {}
        }
    }
    Ok(check)
}
