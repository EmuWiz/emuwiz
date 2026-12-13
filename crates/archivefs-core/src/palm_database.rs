//! Recognises Palm OS files by their database header.
//!
//! `.prc` and `.pdb` are both Palm databases, and both extensions belong to
//! unrelated formats too (protein models, debugger symbols, e-books). The
//! 78-byte header says what a file is: type `appl` is a program a person can
//! start, everything else is data for one.

use std::io::Read;
use std::path::Path;

pub const PLATFORM_ID: &str = "Palm OS";
pub const HEADER_BYTES: usize = 78;
/// A Palm program fits the device's memory; this is far above any.
pub const MAX_DATABASE_BYTES: u64 = 16 * 1024 * 1024;

pub type Code = [u8; 4];
pub const PROGRAM: Code = *b"appl";
pub const LIBRARY: Code = *b"libr";

/// What a person is told about a Palm file that is not a program.
pub const DATA_FILE_TEXT: &str = "Palm OS data file, no game found";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PalmDatabase {
    /// The name inside the file: Palm OS knows a program by it.
    pub name: String,
    pub kind: Code,
    pub creator: Code,
}

impl PalmDatabase {
    pub fn is_program(&self) -> bool {
        self.kind == PROGRAM
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PalmProblem {
    /// The bytes are no Palm database.
    NotPalm,
    Unavailable(String),
}

pub fn is_palm_name(path: &Path) -> bool {
    path.extension().is_some_and(|extension| {
        extension.eq_ignore_ascii_case("prc") || extension.eq_ignore_ascii_case("pdb")
    })
}

fn be16(bytes: &[u8], at: usize) -> usize {
    usize::from(bytes[at]) << 8 | usize::from(bytes[at + 1])
}

/// The header of a file of `length` bytes. The record list must fit the file,
/// and a program must be a resource database, as every real one is.
pub fn parse_header(bytes: &[u8], length: u64) -> Option<PalmDatabase> {
    if bytes.len() < HEADER_BYTES {
        return None;
    }
    let end = bytes[..32].iter().position(|b| *b == 0)?;
    // Names are Latin-1 (or Shift-JIS); control bytes never occur.
    if end == 0 || bytes[..end].iter().any(|b| *b < 0x20 || *b == 0x7f) {
        return None;
    }
    let code = |at: usize| -> Option<Code> {
        let code: Code = bytes[at..at + 4].try_into().ok()?;
        code.iter()
            .all(|b| (0x20..0x7f).contains(b))
            .then_some(code)
    };
    let (kind, creator) = (code(60)?, code(64)?);
    let resources = be16(bytes, 32) & 1 == 1;
    let count = be16(bytes, 76);
    let entry = if resources { 10 } else { 8 };
    if (HEADER_BYTES + count * entry) as u64 > length
        || (kind == PROGRAM && (!resources || count == 0))
    {
        return None;
    }
    Some(PalmDatabase {
        name: bytes[..end].iter().map(|b| char::from(*b)).collect(),
        kind,
        creator,
    })
}

/// Reads only the header of `path`.
pub fn inspect(path: &Path) -> Result<PalmDatabase, PalmProblem> {
    let file = crate::scan_links::open_scanned_row(path)
        .map_err(|error| PalmProblem::Unavailable(error.detail()))?;
    let length = file.len();
    let mut bytes = Vec::with_capacity(HEADER_BYTES);
    file.into_file()
        .take(HEADER_BYTES as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| PalmProblem::Unavailable(error.to_string()))?;
    parse_header(&bytes, length).ok_or(PalmProblem::NotPalm)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn database(name: &str, kind: &Code, creator: &Code, body: &[u8]) -> Vec<u8> {
        let mut bytes = vec![0u8; HEADER_BYTES];
        bytes[..name.len()].copy_from_slice(name.as_bytes());
        let resources = kind == &PROGRAM || kind == &LIBRARY;
        bytes[33] = u8::from(resources);
        bytes[60..64].copy_from_slice(kind);
        bytes[64..68].copy_from_slice(creator);
        bytes[77] = 1;
        bytes.extend_from_slice(if resources { &[0u8; 10] } else { &[0u8; 8] });
        bytes.extend_from_slice(body);
        bytes
    }

    fn parsed(bytes: &[u8]) -> Option<PalmDatabase> {
        parse_header(bytes, bytes.len() as u64)
    }

    #[test]
    fn type_appl_is_a_program_and_other_types_are_data() {
        let program = parsed(&database("MiniGolf", b"appl", b"CGLF", b"code")).unwrap();
        assert!(program.is_program());
        assert_eq!(program.name, "MiniGolf");
        assert_eq!(&program.creator, b"CGLF");
        for kind in [b"DATA", b"libr", b"BOOK", b"TEXt"] {
            let data = parsed(&database("Levels", kind, b"CGLF", b"")).unwrap();
            assert!(!data.is_program(), "{kind:?}");
        }
    }

    #[test]
    fn unrelated_pdb_files_are_not_palm_files() {
        // A protein model is text, debugger symbols start with their own name.
        let protein = format!("HEADER    OXYGEN TRANSPORT{}", " ".repeat(80));
        assert_eq!(parsed(protein.as_bytes()), None);
        let mut symbols = b"Microsoft C/C++ MSF 7.00\r\n\x1aDS\0\0\0".to_vec();
        symbols.resize(512, 0);
        assert_eq!(parsed(&symbols), None);
        assert_eq!(parsed(b"short"), None);
    }

    #[test]
    fn a_header_whose_record_list_does_not_fit_is_refused() {
        let mut cut = database("Cut", b"appl", b"CUTT", b"");
        cut[76] = 0x40;
        assert_eq!(parsed(&cut), None);
        // A program without any resource cannot be one.
        let mut empty = database("Empty", b"appl", b"EMPT", b"");
        empty[77] = 0;
        assert_eq!(parsed(&empty), None);
    }
}
